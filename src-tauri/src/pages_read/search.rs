//! Finding words in the pages that were read: every page is looked at, on a
//! few threads, each time. That needs no index — no memory between searches,
//! nothing to keep in step — and is quick enough to do while typing.
//!
//! A word matches where a word of the page begins like it ("batter" finds
//! "batteries"), capitals and accents don't matter, "words in quotes" have
//! to stand together. Pages with all of the words are shown; if there are
//! none, those with most of them: one remembers a page roughly.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};

use memchr::memmem::Finder;
use serde::Serialize;

use super::fold::{fold, fold_into, unspaced};
use super::store::{self, Chunk, Page};

/// More words than this don't count.
const MAX_TERMS: usize = 8;
/// Places looked at per word and page.
const MAX_PLACES: usize = 64;
/// Words this close together (in bytes) belong together.
const NEAR: usize = 200;
/// Bytes of the file handed to a thread at once.
const CHUNK: usize = 512 * 1024;

/// Too common to look for, next to other words.
const COMMON: [&str; 40] = [
    "a", "about", "an", "and", "are", "as", "at", "be", "by", "can", "do", "for", "from", "how",
    "i", "in", "is", "it", "my", "of", "on", "or", "that", "the", "this", "to", "was", "what",
    "when", "where", "which", "who", "why", "will", "with", "you", "your", "article", "page",
    "website",
];

struct Term {
    finder: Finder<'static>,
    /// It can begin in the middle of what looks like a word.
    anywhere: bool,
}

pub struct Query {
    terms: Vec<Term>,
}

/// The word that finds the others of its kind: "recipes" → "recipe".
fn singular(word: &str) -> &str {
    if word.len() < 5 || !word.bytes().all(|b| b.is_ascii_lowercase()) {
        return word;
    }
    for (end, off) in [
        ("ies", 3),
        ("sses", 2),
        ("shes", 2),
        ("ches", 2),
        ("xes", 2),
    ] {
        if word.ends_with(end) {
            return &word[..word.len() - off];
        }
    }
    let kept = ["ss", "us", "is"].iter().any(|e| word.ends_with(e));
    match word.strip_suffix('s') {
        Some(one) if !kept => one,
        _ => word,
    }
}

impl Query {
    /// What is typed; `None` if there is nothing in it to look for.
    pub fn new(typed: &str) -> Option<Query> {
        let typed = fold(typed);
        let mut words: Vec<String> = Vec::new();
        for (i, part) in typed.split('"').enumerate() {
            if i % 2 == 1 {
                words.push(part.split_whitespace().collect::<Vec<_>>().join(" "));
            } else {
                words.extend(part.split_whitespace().map(|w| {
                    let w = w.trim_matches(|c: char| ",.;:!?()[]{}'…".contains(c));
                    singular(w).to_string()
                }));
            }
        }
        words.retain(|w| !w.is_empty());
        let common = |w: &String| COMMON.contains(&w.as_str());
        if !words.iter().all(common) {
            words.retain(|w| !common(w));
        }
        let mut seen: Vec<&String> = Vec::new();
        let terms: Vec<Term> = words
            .iter()
            .filter(|w| {
                let new = !seen.contains(w);
                seen.push(w);
                new
            })
            .take(MAX_TERMS)
            .map(|w| Term {
                finder: Finder::new(w.as_bytes()).into_owned(),
                anywhere: !w
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() && !unspaced(c)),
            })
            .collect();
        (!terms.is_empty()).then_some(Query { terms })
    }

    /// Words a page must have to be shown at all.
    fn enough(&self) -> usize {
        match self.terms.len() {
            n @ 0..=2 => n,
            n => (n * 3).div_ceil(5),
        }
    }
}

impl Term {
    /// Where it is in `text` (folded), at most [`MAX_PLACES`].
    fn places<'a>(&'a self, text: &'a str) -> impl Iterator<Item = usize> + 'a {
        self.finder
            .find_iter(text.as_bytes())
            .filter(|&at| {
                self.anywhere
                    || !text[..at]
                        .chars()
                        .next_back()
                        .is_some_and(|c| c.is_alphanumeric() && !unspaced(c))
            })
            .take(MAX_PLACES)
    }

    fn is_in(&self, text: &str) -> bool {
        self.places(text).next().is_some()
    }

    fn len(&self) -> usize {
        self.finder.needle().len()
    }
}

/// The stretch of a page where most of the words stand close together.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Stretch {
    words: usize,
    from: usize,
    to: usize,
}

/// `places`: (where, which word), in order.
fn best_stretch(places: &[(usize, usize)], len_of: impl Fn(usize) -> usize) -> Stretch {
    let mut best = Stretch::default();
    let mut count = [0u16; MAX_TERMS];
    let (mut words, mut first) = (0, 0);
    for &(at, term) in places {
        count[term] += 1;
        words += usize::from(count[term] == 1);
        // Drop what is too far back, or stands again further on.
        while places[first].0 + NEAR < at || count[places[first].1] > 1 {
            count[places[first].1] -= 1;
            words -= usize::from(count[places[first].1] == 0);
            first += 1;
        }
        let from = places[first].0;
        let to = at + len_of(term);
        if words > best.words || (words == best.words && to - from < best.to - best.from) {
            best = Stretch { words, from, to };
        }
    }
    best
}

/// A page with enough of the words, before its place in the list is known.
struct Match {
    at: u64,
    key: u64,
    ts: u64,
    /// How often each word is in its text.
    counts: [u8; MAX_TERMS],
    /// Which words are in its title, its address (a bit each).
    title: u8,
    url: u8,
    stretch: Stretch,
    len: usize,
}

impl Match {
    fn words(&self) -> usize {
        let text = (0..MAX_TERMS)
            .filter(|&i| self.counts[i] > 0)
            .fold(0u8, |bits, i| bits | 1 << i);
        (text | self.title | self.url).count_ones() as usize
    }
}

/// What a thread found.
#[derive(Default)]
struct Part {
    matches: Vec<Match>,
    /// Every page's address and where it is: only the last of each counts.
    last: Vec<(u64, u64)>,
    /// How many pages have each word.
    with: [u32; MAX_TERMS],
    bytes: u64,
}

/// Room that is used again from page to page.
#[derive(Default)]
struct Room {
    text: String,
    low: String,
    title: String,
    places: Vec<(usize, usize)>,
}

impl Part {
    fn look(&mut self, q: &Query, chunk: &Chunk, room: &mut Room, stop: &AtomicBool) {
        for f in chunk.records() {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let r = &f.record;
            self.last.push((r.key, f.at));
            if !r.text_into(&mut room.text) {
                room.text.clear();
            }
            fold_into(&room.text, &mut room.low);
            fold_into(r.title, &mut room.title);
            self.bytes += room.low.len() as u64;
            let url = r.url.to_ascii_lowercase();
            let mut m = Match {
                at: f.at,
                key: r.key,
                ts: r.ts,
                counts: [0; MAX_TERMS],
                title: 0,
                url: 0,
                stretch: Stretch::default(),
                len: room.low.len(),
            };
            room.places.clear();
            for (i, term) in q.terms.iter().enumerate() {
                let before = room.places.len();
                room.places.extend(term.places(&room.low).map(|at| (at, i)));
                m.counts[i] = (room.places.len() - before) as u8;
                m.title |= u8::from(term.is_in(&room.title)) << i;
                m.url |= u8::from(term.is_in(&url)) << i;
                if m.counts[i] > 0 || m.title & 1 << i != 0 {
                    self.with[i] += 1;
                }
            }
            if m.words() >= q.enough() {
                room.places.sort_unstable();
                m.stretch = best_stretch(&room.places, |i| q.terms[i].len());
                self.matches.push(m);
            }
        }
    }

    fn add(&mut self, other: Part) {
        self.matches.extend(other.matches);
        self.last.extend(other.last);
        self.bytes += other.bytes;
        for (n, more) in self.with.iter_mut().zip(other.with) {
            *n += more;
        }
    }
}

/// A piece of a page's text; `hit`: a word that was looked for.
#[derive(Debug, Serialize, PartialEq)]
pub struct Piece {
    pub text: String,
    pub hit: bool,
}

#[derive(Debug, Serialize)]
pub struct Hit {
    pub url: String,
    /// `url`, opened where the words are.
    pub open: String,
    pub title: String,
    pub ts: u64,
    pub snippet: Vec<Piece>,
}

#[derive(Debug, Default, Serialize)]
pub struct Hits {
    pub total: usize,
    pub hits: Vec<Hit>,
}

/// The pages in the file at `path` that fit `q`, best first: `limit` of them
/// after the first `skip`. `None` if it was told to `stop`.
pub fn search(
    path: &Path,
    q: &Query,
    skip: usize,
    limit: usize,
    now: u64,
    stop: &AtomicBool,
) -> Option<Hits> {
    let size = std::fs::metadata(path).map_or(0, |m| m.len());
    let mut all = Part::default();
    if size < 2 * CHUNK as u64 {
        let mut room = Room::default();
        store::chunks(path, CHUNK, |chunk| {
            all.look(q, &chunk, &mut room, stop);
            !stop.load(Ordering::Relaxed)
        });
    } else {
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 4));
        let (tx, rx) = mpsc::sync_channel::<Chunk>(threads);
        let rx = Mutex::new(rx);
        let parts = Mutex::new(&mut all);
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    let (mut part, mut room) = (Part::default(), Room::default());
                    loop {
                        let next = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                        let Ok(chunk) = next else { break };
                        part.look(q, &chunk, &mut room, stop);
                    }
                    parts.lock().unwrap_or_else(|e| e.into_inner()).add(part);
                });
            }
            store::chunks(path, CHUNK, |chunk| {
                !stop.load(Ordering::Relaxed) && tx.send(chunk).is_ok()
            });
            drop(tx);
        });
    }
    if stop.load(Ordering::Relaxed) {
        return None;
    }
    let ranked = rank(all, q, now);
    let hits = ranked
        .iter()
        .skip(skip)
        .take(limit)
        .filter_map(|&at| Some(hit(store::page_at(path, at)?, q)))
        .collect();
    Some(Hits {
        total: ranked.len(),
        hits,
    })
}

/// Where the pages are that are shown, best first.
fn rank(mut all: Part, q: &Query, now: u64) -> Vec<u64> {
    let mut last: HashMap<u64, u64> = HashMap::with_capacity(all.last.len());
    for &(key, at) in &all.last {
        let place = last.entry(key).or_insert(at);
        *place = at.max(*place);
    }
    all.matches.retain(|m| last.get(&m.key) == Some(&m.at));
    let most = all.matches.iter().map(Match::words).max().unwrap_or(0);
    all.matches.retain(|m| m.words() == most);

    let pages = all.last.len().max(1) as f64;
    let usual = (all.bytes as f64 / pages).max(1.0);
    // A word that few pages have says more (BM25).
    let weight: Vec<f64> = (0..q.terms.len())
        .map(|i| {
            let with = f64::from(all.with[i]);
            (1.0 + (pages - with + 0.5).max(0.0) / (with + 0.5))
                .ln()
                .max(0.1)
        })
        .collect();
    let score = |m: &Match| {
        let long = 0.25 + 0.75 * m.len as f64 / usual;
        let mut sum = 0.0;
        for (i, w) in weight.iter().enumerate() {
            let n = f64::from(m.counts[i]);
            let is = |bits: u8| f64::from(bits >> i & 1);
            sum += w * (n * 2.2 / (n + 1.2 * long) + 2.0 * is(m.title) + 0.6 * is(m.url));
        }
        // Words that stand together were meant together.
        if q.terms.len() > 1 && m.stretch.words > 1 {
            let share = (m.stretch.words - 1) as f64 / (q.terms.len() - 1) as f64;
            let tight = 1.0 - (m.stretch.to - m.stretch.from) as f64 / (2 * NEAR) as f64;
            sum *= 1.0 + 0.8 * share * tight.max(0.2);
        }
        // And lately read is likelier meant than long ago.
        let days = now.saturating_sub(m.ts) as f64 / 86_400.0;
        sum * (1.0 + 0.2 / (1.0 + days / 14.0))
    };
    let mut scored: Vec<(f64, u64, u64)> =
        all.matches.iter().map(|m| (score(m), m.ts, m.at)).collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)));
    scored.into_iter().map(|(_, _, at)| at).collect()
}

/// Longest snippet, and how much of it stands before the first word found
/// (in characters).
const SNIPPET: usize = 220;
const LEADING: usize = 60;

/// What is shown of `page`.
fn hit(page: Page, q: &Query) -> Hit {
    let low = fold(&page.text);
    let mut places: Vec<(usize, usize)> = Vec::new();
    for (i, term) in q.terms.iter().enumerate() {
        places.extend(term.places(&low).map(|at| (at, i)));
    }
    places.sort_unstable();
    let best = best_stretch(&places, |i| q.terms[i].len());
    // From here on in characters: the same in the folded text and in the
    // text itself.
    let chars: Vec<char> = page.text.chars().collect();
    let mut marks = vec![false; chars.len()];
    {
        // (Byte → character, for places in ascending order.)
        let mut at_byte = low.char_indices().map(|(b, _)| b).enumerate().peekable();
        for &(from, term) in &places {
            let to = from + q.terms[term].len();
            while at_byte.next_if(|&(_, b)| b < from).is_some() {}
            let Some(&(first, _)) = at_byte.peek() else {
                break;
            };
            let mut i = first;
            let mut b = from;
            // (To the end of the word that begins like it.)
            while i < chars.len() && (b < to || chars[i].is_alphanumeric() && !unspaced(chars[i])) {
                marks[i] = true;
                b += low[b..].chars().next().map_or(1, char::len_utf8);
                i += 1;
            }
        }
    }
    let first = low[..best.from].chars().count();
    let from = snippet_start(&chars, first);
    let mut to = (from + SNIPPET).min(chars.len());
    if to < chars.len() {
        // Not in the middle of a word.
        if let Some(space) = (from + SNIPPET * 3 / 4..to)
            .rev()
            .find(|&i| chars[i].is_whitespace())
        {
            to = space;
        }
    }
    let mut snippet: Vec<Piece> = Vec::new();
    let mut put = |c: char, hit: bool| match snippet.last_mut() {
        Some(p) if p.hit == hit => p.text.push(c),
        _ => snippet.push(Piece {
            text: c.to_string(),
            hit,
        }),
    };
    if from > 0 {
        put('…', false);
    }
    for i in from..to {
        put(
            if chars[i].is_whitespace() {
                ' '
            } else {
                chars[i]
            },
            marks[i],
        );
    }
    if to < chars.len() {
        put('…', false);
    }
    let open = match (best.words > 0).then(|| words_at(&chars, first)).flatten() {
        Some(words) => at_text(&page.url, &words),
        None => page.url.clone(),
    };
    Hit {
        url: page.url,
        open,
        title: page.title,
        ts: page.ts,
        snippet,
    }
}

/// Where a snippet around the character `at` begins: at its line or
/// sentence, if that isn't far back, else at a word.
fn snippet_start(chars: &[char], at: usize) -> usize {
    let back = at.saturating_sub(LEADING);
    if back == 0 {
        return 0;
    }
    let begins = |&i: &usize| {
        chars[i - 1] == '\n' || (chars[i - 1].is_whitespace() && ".!?".contains(chars[i - 2]))
    };
    (back.max(2)..=at)
        .rev()
        .find(begins)
        .or_else(|| (back..at).find(|&i| chars[i - 1].is_whitespace()))
        .unwrap_or(back)
}

/// A few words in a row around the character `at`, from one line: enough for
/// the page to be scrolled there.
fn words_at(chars: &[char], at: usize) -> Option<String> {
    const WORDS: usize = 8;
    if chars.get(at).is_some_and(|&c| unspaced(c)) {
        // No spaces to tell words by: what stands between two marks.
        let part = |c: &char| c.is_alphanumeric() || *c == 'ー';
        let from = chars[..at]
            .iter()
            .rposition(|c| !part(c))
            .map_or(0, |i| i + 1);
        let found: String = chars[from..].iter().take_while(|c| part(c)).collect();
        return Some(found);
    }
    let from = chars[..at]
        .iter()
        .rposition(|&c| c == '\n')
        .map_or(0, |i| i + 1);
    let to = chars[at..]
        .iter()
        .position(|&c| c == '\n')
        .map_or(chars.len(), |i| at + i);
    let line: String = chars[from..to].iter().collect();
    let words: Vec<&str> = line.split_whitespace().collect();
    let before: String = chars[from..at].iter().collect();
    // (A word it is in the middle of counts from its start.)
    let nth = before.split_whitespace().count()
        - usize::from(!before.is_empty() && !before.ends_with(char::is_whitespace));
    let first = nth.min(words.len().saturating_sub(WORDS));
    let found = words
        .get(first..(first + WORDS).min(words.len()))?
        .join(" ");
    (!found.is_empty()).then_some(found)
}

/// `url`, scrolled to where it says `words` (a text fragment: the web
/// engine finds and marks them; the site doesn't get to know).
fn at_text(url: &str, words: &str) -> String {
    let mut out = store::page_address(url).to_string();
    out.push_str(if out.contains('#') {
        ":~:text="
    } else {
        "#:~:text="
    });
    for b in words.bytes() {
        if b.is_ascii_alphanumeric() || b == b'.' || b == b'_' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::store::tests::Scratch;
    use super::*;

    const DAY: u64 = 86_400;
    const NOW: u64 = 1000 * DAY;

    fn find(s: &Scratch, typed: &str) -> Vec<Hit> {
        let q = Query::new(typed).unwrap();
        let go = AtomicBool::new(false);
        search(&s.0, &q, 0, 20, NOW, &go).unwrap().hits
    }

    fn urls(hits: &[Hit]) -> Vec<&str> {
        hits.iter()
            .map(|h| h.url.trim_start_matches("https://"))
            .collect()
    }

    fn marked(h: &Hit) -> Vec<&str> {
        let hits = h.snippet.iter().filter(|p| p.hit);
        hits.map(|p| &*p.text).collect()
    }

    #[test]
    fn what_was_read_is_found_by_its_words() {
        let s = Scratch::new("find");
        s.add(
            NOW - 9 * DAY,
            "https://a.example/solar",
            "Home power",
            "Choosing batteries\nLithium batteries last longer than lead. A 5 kWh battery \
             runs a fridge for two days.\nPrices fell last year.",
        );
        s.add(
            NOW - DAY,
            "https://b.example/recipes",
            "Dinner",
            "Beat the batter until smooth, then fry it for two minutes.",
        );
        // By the start of a word, whatever its case or number.
        assert_eq!(urls(&find(&s, "LITHIUM battery")), ["a.example/solar"]);
        assert_eq!(urls(&find(&s, "fridges")), ["a.example/solar"]);
        assert_eq!(find(&s, "batter").len(), 2);
        // Not in the middle of one.
        assert!(find(&s, "ridge").is_empty());
        // Common words don't have to be there.
        assert_eq!(
            urls(&find(&s, "the article about lithium")),
            ["a.example/solar"]
        );
        // The title and the site count too.
        assert_eq!(urls(&find(&s, "dinner fry")), ["b.example/recipes"]);
        assert_eq!(urls(&find(&s, "a.example prices")), ["a.example/solar"]);
        // In quotes: together, in this order.
        assert_eq!(find(&s, "\"two days\"").len(), 1);
        assert!(find(&s, "\"days two\"").is_empty());
        assert!(Query::new("  \"\" ,, ").is_none());
        // Only common words: then they are what is meant.
        assert_eq!(find(&s, "until it").len(), 1);
        assert!(Query::new("how to").is_some());
    }

    #[test]
    fn most_of_the_words_do_when_no_page_has_all() {
        let s = Scratch::new("most");
        s.add(1, "https://a.example/", "", "cheap inverter battery tested");
        s.add(2, "https://b.example/", "", "cheap flights");
        assert_eq!(
            urls(&find(&s, "cheap inverter battery review")),
            ["a.example/"]
        );
        // Two words: both.
        assert!(find(&s, "cheap holidays").is_empty());
        s.add(
            3,
            "https://c.example/",
            "",
            "review of a cheap battery inverter",
        );
        assert_eq!(
            urls(&find(&s, "cheap inverter battery review")),
            ["c.example/"]
        );
    }

    #[test]
    fn the_likelier_page_comes_first() {
        let s = Scratch::new("rank");
        let filler = "words about other things entirely ".repeat(60);
        let old = NOW - 90 * DAY;
        s.add(
            old,
            "https://far.example/",
            "",
            &format!("garden {filler} shed"),
        );
        s.add(
            old,
            "https://near.example/",
            "",
            &format!("{filler} a garden shed {filler}"),
        );
        s.add(
            old,
            "https://title.example/",
            "Garden shed plans",
            "How to build one: garden, shed.",
        );
        assert_eq!(
            urls(&find(&s, "garden shed")),
            ["title.example/", "near.example/", "far.example/"]
        );
        // Of two alike, the one read last.
        s.add(
            NOW,
            "https://new.example/",
            "",
            &format!("garden {filler} shed"),
        );
        let found = find(&s, "garden shed");
        let at = |u: &str| urls(&found).iter().position(|x| x.starts_with(u)).unwrap();
        assert!(at("new") < at("far"));
    }

    #[test]
    fn a_page_read_again_counts_as_it_was_last() {
        let s = Scratch::new("again");
        s.add(1, "https://a.example/#one", "", "the old wording");
        s.add(2, "https://a.example/#two", "", "the new wording");
        assert!(find(&s, "old wording").is_empty());
        let found = find(&s, "new wording");
        assert_eq!((found.len(), found[0].ts), (1, 2));
    }

    #[test]
    fn the_snippet_shows_the_words_and_leads_to_them() {
        let s = Scratch::new("snippet");
        let before = "Nothing to see in this line at all. ".repeat(30);
        s.add(
            1,
            "https://a.example/x?y=1#top",
            "",
            &format!("{before}\nDer Akku hält länger. Größere Akkus kosten 20 % mehr – im Schnitt.\n{before}"),
        );
        let h = &find(&s, "grossere akku")[..];
        assert!(h.is_empty()); // (ß is a letter of its own)
        let h = &find(&s, "größere akku")[0];
        assert_eq!(marked(h), ["Größere", "Akkus"]);
        let text: String = h.snippet.iter().map(|p| &*p.text).collect();
        assert!(
            text.starts_with("…Größere Akkus kosten 20 % mehr"),
            "{text}"
        );
        assert!(
            text.ends_with('…') && text.chars().count() <= SNIPPET + 2,
            "{text}"
        );
        assert_eq!(
            h.open,
            "https://a.example/x?y=1#:~:text=Gr%C3%B6%C3%9Fere%20Akkus%20kosten%2020%20%25%20mehr%20%E2%80%93%20im"
        );
        // Found by its address only: the start of the page.
        let h = &find(&s, "a.example")[0];
        assert!(h.snippet[0].text.starts_with("Nothing to see"));
        assert_eq!(h.open, h.url);
    }

    #[test]
    fn a_language_without_spaces() {
        let s = Scratch::new("cjk");
        s.add(
            1,
            "https://a.example/",
            "",
            "東京の天気は晴れです。明日は雨が降ります。",
        );
        let h = &find(&s, "天気")[0];
        assert_eq!(marked(h), ["天気"]);
        let words = "東京の天気は晴れです";
        assert_eq!(h.open, at_text("https://a.example/", words));
        assert!(find(&s, "大阪").is_empty());
    }

    #[test]
    fn a_search_can_be_stopped() {
        let s = Scratch::new("stop");
        s.add(1, "https://a.example/", "", "text");
        let q = Query::new("text").unwrap();
        assert!(search(&s.0, &q, 0, 5, NOW, &AtomicBool::new(true)).is_none());
    }

    #[test]
    fn no_file_no_pages() {
        let s = Scratch::new("none");
        assert!(find(&s, "anything").is_empty());
    }

    /// How long it takes with a full file (`cargo test --release -- --ignored
    /// speed_of --nocapture`).
    #[test]
    #[ignore = "a measurement"]
    fn speed_of_a_full_file() {
        let s = Scratch::new("speed");
        // Made-up words, some much more common than others, as in any language.
        let mut n = 42u64;
        let mut next = move || {
            n ^= n << 13;
            n ^= n >> 7;
            n ^= n << 17;
            n
        };
        let words: Vec<String> = (0..30_000)
            .map(|_| {
                let len = 2 + next() % 9;
                (0..len)
                    .map(|_| (b'a' + (next() % 26) as u8) as char)
                    .collect()
            })
            .collect();
        let mut end = 0;
        let started = std::time::Instant::now();
        let (mut pages, mut text_bytes) = (0u64, 0);
        while end < 48 << 20 {
            let mut text = String::new();
            for i in 0..400 + next() % 2400 {
                let r = (next() % 1_000_000) as f64 / 1e6;
                text.push_str(&words[(30_000f64.powf(r)) as usize - 1]);
                text.push(if i % 60 == 59 { '\n' } else { ' ' });
            }
            text_bytes += text.len();
            let page = Page {
                ts: pages,
                url: format!("https://site{}.example/{pages}", pages % 90),
                title: "A page".into(),
                text,
            };
            end = store::append(&s.0, end, &page).unwrap().1;
            pages += 1;
        }
        println!(
            "{pages} pages, {} MB of text in {} MB; writing {:.2} ms a page",
            text_bytes >> 20,
            end >> 20,
            started.elapsed().as_secs_f64() * 1000.0 / pages as f64
        );
        let go = AtomicBool::new(false);
        for typed in [
            &words[9000][..],
            &format!("{} {}", words[300], words[2000]),
            &words[0],
        ] {
            let q = Query::new(typed).unwrap();
            let t = std::time::Instant::now();
            let found = search(&s.0, &q, 0, 20, NOW, &go).unwrap();
            println!("{typed}: {} pages in {:?}", found.total, t.elapsed());
        }
        let t = std::time::Instant::now();
        store::compact(&s.0, 40 << 20).unwrap();
        println!("compacting: {:?}", t.elapsed());
    }
}
