//! The file with the pages of one profile: records one after the other, each
//! with its text compressed. There is no index beside it and nothing of it
//! stays in memory: a search reads the file from start to end, which takes a
//! fraction of a second at its full size (`search.rs`).
//!
//! A page read again gets a new record; the older one counts no longer (the
//! last of an address does) and goes with the next [`compact`]. Removing a
//! page writes zeros over it at once.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// The first bytes of the file: what it is, and the version of its format.
const FILE: &[u8; 8] = b"FLXPAGE1";
/// The first bytes of a record…
const HERE: u32 = u32::from_le_bytes(*b"page");
/// …and of one that was removed.
const GONE: u32 = u32::from_le_bytes(*b"gone");
/// Those bytes, and how many follow.
const LEAD: usize = 8;
/// What a record begins with after them: when, whose, and three lengths.
const HEAD: usize = 24;
/// Longer than any record can be: the file is damaged there.
const MAX_RECORD: usize = 1 << 20;

/// Most text kept of a page, in bytes.
pub const MAX_TEXT: usize = 200 * 1024;
const MAX_URL: usize = 4096;
const MAX_TITLE: usize = 1024;

/// How hard to compress: more takes much longer for little.
const QUALITY: u32 = 5;
/// The window (2^18 bytes: more than nearly every page).
const WINDOW: u32 = 18;

pub struct Page {
    /// When it was read (seconds since 1970).
    pub ts: u64,
    pub url: String,
    pub title: String,
    pub text: String,
}

/// A record, its text still compressed.
pub struct Record<'a> {
    pub ts: u64,
    /// Its address, as a number ([`key_of`]).
    pub key: u64,
    pub url: &'a str,
    pub title: &'a str,
    text: &'a [u8],
    text_len: usize,
}

/// `url` without the part after "#", which is a place in the page — unless a
/// web app keeps its own addresses there.
pub fn page_address(url: &str) -> &str {
    match url.split_once('#') {
        Some((page, at)) if !at.starts_with(['/', '!']) => page,
        _ => url,
    }
}

/// The address `url` as a number (FNV-1a), for comparing.
pub fn key_of(url: &str) -> u64 {
    page_address(url)
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
}

/// The start of `s`, at most `max` bytes of it.
fn cut(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn u16_at(b: &[u8], at: usize) -> usize {
    u16::from_le_bytes([b[at], b[at + 1]]).into()
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    let mut n = [0; 8];
    n.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(n)
}

impl<'a> Record<'a> {
    /// The record in `b` (without its [`LEAD`]).
    fn read(b: &'a [u8]) -> Option<Record<'a>> {
        if b.len() < HEAD {
            return None;
        }
        let (url_len, title_len) = (u16_at(b, 16), u16_at(b, 18));
        let title = HEAD + url_len;
        let text = title + title_len;
        Some(Record {
            ts: u64_at(b, 0),
            key: u64_at(b, 8),
            text_len: u32_at(b, 20) as usize,
            url: std::str::from_utf8(b.get(HEAD..title)?).ok()?,
            title: std::str::from_utf8(b.get(title..text)?).ok()?,
            text: b.get(text..)?,
        })
    }

    /// Its text into `out`, whose room is used again; false if it is damaged.
    pub fn text_into(&self, out: &mut String) -> bool {
        let mut bytes = std::mem::take(out).into_bytes();
        bytes.clear();
        if self.text_len > MAX_TEXT {
            return false;
        }
        bytes.reserve(self.text_len);
        let all = brotli::Decompressor::new(self.text, 16 * 1024)
            .take(MAX_TEXT as u64 + 1)
            .read_to_end(&mut bytes);
        match String::from_utf8(bytes) {
            Ok(text) if all.is_ok() && text.len() == self.text_len => {
                *out = text;
                true
            }
            _ => false,
        }
    }
}

/// `page` as a record, with its lead.
fn record_of(page: &Page) -> io::Result<Vec<u8>> {
    let url = cut(&page.url, MAX_URL);
    let title = cut(&page.title, MAX_TITLE);
    let text = cut(&page.text, MAX_TEXT);
    let mut out = Vec::with_capacity(LEAD + HEAD + url.len() + title.len() + text.len() / 2);
    out.extend_from_slice(&HERE.to_le_bytes());
    out.extend_from_slice(&[0; 4]); // the length, once it is known
    out.extend_from_slice(&page.ts.to_le_bytes());
    out.extend_from_slice(&key_of(&page.url).to_le_bytes());
    out.extend_from_slice(&(url.len() as u16).to_le_bytes());
    out.extend_from_slice(&(title.len() as u16).to_le_bytes());
    out.extend_from_slice(&(text.len() as u32).to_le_bytes());
    out.extend_from_slice(url.as_bytes());
    out.extend_from_slice(title.as_bytes());
    {
        let mut z = brotli::CompressorWriter::new(&mut out, 16 * 1024, QUALITY, WINDOW);
        z.write_all(text.as_bytes())?;
    }
    let len = (out.len() - LEAD) as u32;
    out[4..LEAD].copy_from_slice(&len.to_le_bytes());
    Ok(out)
}

/// The next record's lead: (still there?, how long it is). `None` at the end,
/// or where the file is damaged (it was cut off while being written).
fn lead(from: &mut impl Read) -> Option<(bool, usize)> {
    let mut b = [0; LEAD];
    from.read_exact(&mut b).ok()?;
    let len = u32_at(&b, 4) as usize;
    match u32_at(&b, 0) {
        HERE | GONE if len > MAX_RECORD => None,
        HERE => Some((true, len)),
        GONE => Some((false, len)),
        _ => None,
    }
}

/// Open the file at its first record; `None` if there is none (yet).
fn open(path: &Path) -> Option<BufReader<File>> {
    let mut file = BufReader::with_capacity(256 * 1024, File::open(path).ok()?);
    let mut first = [0; FILE.len()];
    file.read_exact(&mut first).ok()?;
    (&first == FILE).then_some(file)
}

/// Whole records in a row, as they are in the file.
pub struct Chunk {
    /// Where in the file it begins.
    pub at: u64,
    bytes: Vec<u8>,
}

pub struct Found<'a> {
    /// Where in the file it begins, for [`page_at`].
    pub at: u64,
    /// All of its bytes.
    size: usize,
    pub record: Record<'a>,
}

impl Chunk {
    /// Its records that are still there.
    pub fn records(&self) -> impl Iterator<Item = Found<'_>> {
        let mut at = 0;
        std::iter::from_fn(move || {
            let mut rest = self.bytes.get(at..)?;
            let (here, len) = lead(&mut rest)?;
            let from = at;
            at += LEAD + len;
            Some(here.then_some((from, len)))
        })
        .filter_map(|r| {
            let (from, len) = r?;
            Some(Found {
                at: self.at + from as u64,
                size: LEAD + len,
                record: Record::read(self.bytes.get(from + LEAD..from + LEAD + len)?)?,
            })
        })
    }
}

/// Go through the file in chunks of about `size` bytes, until `each` says no.
pub fn chunks(path: &Path, size: usize, mut each: impl FnMut(Chunk) -> bool) {
    let Some(mut file) = open(path) else {
        return;
    };
    let mut at = FILE.len() as u64;
    let mut bytes = Vec::new();
    loop {
        let next = lead(&mut file);
        if let Some((here, len)) = next {
            let from = bytes.len();
            bytes.extend_from_slice(&if here { HERE } else { GONE }.to_le_bytes());
            bytes.extend_from_slice(&(len as u32).to_le_bytes());
            bytes.resize(from + LEAD + len, 0);
            if file.read_exact(&mut bytes[from + LEAD..]).is_err() {
                bytes.truncate(from);
                each(Chunk { at, bytes });
                return;
            }
        }
        if next.is_none() || bytes.len() >= size {
            let chunk = Chunk {
                at,
                bytes: std::mem::take(&mut bytes),
            };
            at += chunk.bytes.len() as u64;
            if !each(chunk) || next.is_none() {
                return;
            }
        }
    }
}

/// The page at `at`, as [`Chunk::records`] told it.
pub fn page_at(path: &Path, at: u64) -> Option<Page> {
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(at)).ok()?;
    let (true, len) = lead(&mut file)? else {
        return None;
    };
    let mut bytes = vec![0; len];
    file.read_exact(&mut bytes).ok()?;
    let r = Record::read(&bytes)?;
    let mut text = String::new();
    r.text_into(&mut text).then(|| Page {
        ts: r.ts,
        url: r.url.to_string(),
        title: r.title.to_string(),
        text,
    })
}

/// What is in the file.
#[derive(Debug, Default, PartialEq)]
pub struct Survey {
    /// Pages (each address once).
    pub pages: usize,
    /// Bytes of records that count no longer.
    pub stale: u64,
    /// Where the last whole record ends: the next one goes there.
    pub end: u64,
}

pub fn survey(path: &Path) -> Survey {
    let mut last: HashMap<u64, u64> = HashMap::new();
    let mut s = Survey::default();
    let Some(mut file) = open(path) else {
        return s;
    };
    let size = file.get_ref().metadata().map_or(0, |m| m.len());
    s.end = FILE.len() as u64;
    while let Some((here, len)) = lead(&mut file) {
        let whole = (LEAD + len) as u64;
        if s.end + whole > size {
            break;
        }
        let mut head = [0; HEAD];
        if len < HEAD || file.read_exact(&mut head).is_err() {
            break;
        }
        if !here {
            s.stale += whole;
        } else if let Some(older) = last.insert(u64_at(&head, 8), whole) {
            s.stale += older;
        }
        if file.seek_relative((len - HEAD) as i64).is_err() {
            break;
        }
        s.end += whole;
    }
    s.pages = last.len();
    s
}

/// A page without its text.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub ts: u64,
    pub key: u64,
    pub url: String,
    pub title: String,
}

impl Entry {
    pub fn of(page: &Page) -> Entry {
        Entry {
            ts: page.ts,
            key: key_of(&page.url),
            url: page.url.clone(),
            title: page.title.clone(),
        }
    }
}

/// The last `n` pages that were put there, the newest first.
pub fn latest(path: &Path, n: usize) -> Vec<Entry> {
    // Where the last few records are. (Some pages may be there twice.)
    let mut places = std::collections::VecDeque::new();
    let Some(mut file) = open(path) else {
        return Vec::new();
    };
    let mut at = FILE.len() as u64;
    while let Some((here, len)) = lead(&mut file) {
        if here {
            places.push_back(at);
            if places.len() > 4 * n {
                places.pop_front();
            }
        }
        at += (LEAD + len) as u64;
        if file.seek_relative(len as i64).is_err() {
            break;
        }
    }
    let mut out: Vec<Entry> = Vec::new();
    for at in places.into_iter().rev() {
        if out.len() >= n {
            break;
        }
        let Some(page) = page_at(path, at) else {
            continue;
        };
        let page = Entry::of(&page);
        if out.iter().all(|e| e.key != page.key) {
            out.push(page);
        }
    }
    out
}

/// Put `page` at the end of the file, which is at `end` ([`survey`]: a
/// record cut off by a crash is written over). Returns where it was put and
/// where the file ends now.
pub fn append(path: &Path, end: u64, page: &Page) -> io::Result<(u64, u64)> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    let mut at = end;
    if at < FILE.len() as u64 {
        // A new file, or one that isn't ours to read.
        file.set_len(0)?;
        file.write_all(FILE)?;
        at = FILE.len() as u64;
    } else {
        file.set_len(at)?;
        file.seek(SeekFrom::Start(at))?;
    }
    let bytes = record_of(page)?;
    file.write_all(&bytes)?;
    Ok((at, at + bytes.len() as u64))
}

/// Remove the pages `gone` picks, writing zeros over them. How many?
pub fn wipe(path: &Path, gone: impl Fn(&Record) -> bool) -> io::Result<usize> {
    let mut places = Vec::new();
    chunks(path, 1 << 20, |chunk| {
        places.extend(chunk.records().filter(|f| gone(&f.record)).map(|f| f.at));
        true
    });
    if places.is_empty() {
        return Ok(0);
    }
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    for &at in &places {
        file.seek(SeekFrom::Start(at))?;
        let Some((_, len)) = lead(&mut file) else {
            continue;
        };
        file.seek(SeekFrom::Start(at))?;
        file.write_all(&GONE.to_le_bytes())?;
        file.write_all(&(len as u32).to_le_bytes())?;
        file.write_all(&vec![0; len])?;
    }
    file.sync_data()?;
    Ok(places.len())
}

/// Write the file anew with what counts, at most `cap` bytes of it: the
/// pages read last. Returns where it ends.
pub fn compact(path: &Path, cap: u64) -> io::Result<u64> {
    // (key → where its last record is)
    let mut last: HashMap<u64, u64> = HashMap::new();
    let mut order: Vec<(u64, u64, u64)> = Vec::new(); // (when, where, how long)
    chunks(path, 1 << 20, |chunk| {
        for f in chunk.records() {
            last.insert(f.record.key, f.at);
            order.push((f.record.ts, f.at, f.size as u64));
        }
        true
    });
    let counts: HashSet<u64> = last.into_values().collect();
    order.retain(|(_, at, _)| counts.contains(at));
    order.sort_unstable_by(|a, b| b.cmp(a));
    let mut size = FILE.len() as u64;
    let keep: HashSet<u64> = order
        .iter()
        .take_while(|(_, _, len)| {
            size += len;
            size <= cap
        })
        .map(|(_, at, _)| *at)
        .collect();
    let tmp = path.with_extension("tmp");
    let mut out = BufWriter::new(File::create(&tmp)?);
    out.write_all(FILE)?;
    let mut end = FILE.len() as u64;
    let mut failed = None;
    chunks(path, 1 << 20, |chunk| {
        for f in chunk.records().filter(|f| keep.contains(&f.at)) {
            let from = (f.at - chunk.at) as usize;
            if let Err(e) = out.write_all(&chunk.bytes[from..from + f.size]) {
                failed = Some(e);
                return false;
            }
            end += f.size as u64;
        }
        true
    });
    let done = match failed {
        Some(e) => Err(e),
        None => out.into_inner().map_err(io::Error::from),
    };
    match done.and_then(|_| std::fs::rename(&tmp, path)) {
        Ok(()) => Ok(end),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A file of its own for a test, gone afterwards.
    pub struct Scratch(pub PathBuf);

    impl Scratch {
        pub fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("foxlite-pages-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Scratch(dir.join("0.pages"))
        }
        pub fn add(&self, ts: u64, url: &str, title: &str, text: &str) {
            let page = Page {
                ts,
                url: url.into(),
                title: title.into(),
                text: text.into(),
            };
            append(&self.0, survey(&self.0).end, &page).unwrap();
        }
        fn all(&self) -> Vec<(u64, String)> {
            let mut out = Vec::new();
            chunks(&self.0, 64, |c| {
                out.extend(c.records().map(|f| (f.record.ts, f.record.url.to_string())));
                true
            });
            out
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    #[test]
    fn a_page_comes_back_as_it_was() {
        let s = Scratch::new("same");
        assert_eq!(survey(&s.0), Survey::default());
        let text = "Größe und Gewicht\n日本語 ".repeat(500);
        s.add(7, "https://a.example/x#part", "Título", &text);
        s.add(8, "https://b.example/", "", "short");
        let mut at = Vec::new();
        chunks(&s.0, 1 << 20, |c| {
            at.extend(c.records().map(|f| f.at));
            true
        });
        let page = page_at(&s.0, at[0]).unwrap();
        assert_eq!(
            (page.ts, &*page.url, &*page.title),
            (7, "https://a.example/x#part", "Título")
        );
        assert!(page.text == text);
        assert_eq!(page_at(&s.0, at[1]).unwrap().text, "short");
        assert_eq!(survey(&s.0).pages, 2);
    }

    #[test]
    fn a_place_in_a_page_is_the_same_page() {
        assert_eq!(
            key_of("https://a.example/x#part"),
            key_of("https://a.example/x")
        );
        assert_ne!(
            key_of("https://a.example/#/one"),
            key_of("https://a.example/#/two")
        );
        assert_ne!(
            key_of("https://a.example/?q=1"),
            key_of("https://a.example/?q=2")
        );
    }

    #[test]
    fn a_removed_page_leaves_nothing_behind() {
        let s = Scratch::new("wipe");
        for i in 0..5 {
            s.add(
                i,
                &format!("https://site{i}.example/"),
                "Title",
                &format!("secret{i} words"),
            );
        }
        assert_eq!(
            wipe(&s.0, |r| r.ts >= 3 || r.url.contains("site1")).unwrap(),
            3
        );
        assert_eq!(s.all().iter().map(|p| p.0).collect::<Vec<_>>(), [0, 2]);
        let raw = std::fs::read(&s.0).unwrap();
        let has = |w: &str| raw.windows(w.len()).any(|b| b == w.as_bytes());
        assert!(has("site0") && has("site2"));
        assert!(!has("site1") && !has("site3") && !has("site4"));
        assert_eq!(wipe(&s.0, |r| r.ts == 1).unwrap(), 0);
        // Writing goes on after it.
        s.add(9, "https://new.example/", "", "more");
        assert_eq!(survey(&s.0).pages, 3);
        assert_eq!(s.all().len(), 3);
    }

    #[test]
    fn the_latest_come_first_and_once() {
        let s = Scratch::new("latest");
        assert!(latest(&s.0, 3).is_empty());
        for (ts, url) in [(1, "a"), (2, "b"), (3, "c"), (4, "b"), (5, "d")] {
            s.add(ts, &format!("https://{url}.example/"), url, "some text");
        }
        wipe(&s.0, |r| r.ts == 3).unwrap();
        let ts = |n| latest(&s.0, n).iter().map(|e| e.ts).collect::<Vec<_>>();
        assert_eq!(ts(2), [5, 4]);
        assert_eq!(ts(9), [5, 4, 1]);
        assert_eq!(latest(&s.0, 1)[0].title, "d");
    }

    #[test]
    fn a_record_cut_off_is_written_over() {
        let s = Scratch::new("torn");
        s.add(1, "https://a.example/", "A", "first page");
        s.add(2, "https://b.example/", "B", &"second page ".repeat(50));
        let len = std::fs::metadata(&s.0).unwrap().len();
        OpenOptions::new()
            .write(true)
            .open(&s.0)
            .unwrap()
            .set_len(len - 9)
            .unwrap();
        assert_eq!(s.all().len(), 1);
        assert_eq!(survey(&s.0).pages, 1);
        s.add(3, "https://c.example/", "C", "third page");
        assert_eq!(s.all().iter().map(|p| p.0).collect::<Vec<_>>(), [1, 3]);
    }

    #[test]
    fn a_file_that_is_not_ours_is_started_again() {
        let s = Scratch::new("alien");
        std::fs::create_dir_all(s.0.parent().unwrap()).unwrap();
        std::fs::write(&s.0, b"something else entirely").unwrap();
        assert_eq!(survey(&s.0), Survey::default());
        s.add(1, "https://a.example/", "A", "text");
        assert_eq!(s.all().len(), 1);
    }

    #[test]
    fn compacting_keeps_the_newest_of_each_and_what_was_read_last() {
        let s = Scratch::new("compact");
        for (ts, url) in [(1, "a"), (2, "b"), (3, "a"), (4, "c"), (5, "d")] {
            s.add(ts, &format!("https://{url}.example/"), "", "some text");
        }
        wipe(&s.0, |r| r.ts == 4).unwrap();
        let before = survey(&s.0);
        assert_eq!(before.pages, 3);
        assert!(before.stale > 0);
        let end = compact(&s.0, u64::MAX).unwrap();
        assert_eq!(
            survey(&s.0),
            Survey {
                pages: 3,
                stale: 0,
                end
            }
        );
        assert_eq!(s.all().iter().map(|p| p.0).collect::<Vec<_>>(), [2, 3, 5]);
        // No room for all: the oldest goes.
        compact(&s.0, end - 1).unwrap();
        assert_eq!(s.all().iter().map(|p| p.0).collect::<Vec<_>>(), [3, 5]);
    }
}
