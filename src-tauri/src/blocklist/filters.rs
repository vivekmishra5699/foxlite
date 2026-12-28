//! `convert.rs` for a system whose blocker reads filters as the lists have
//! them (Windows: `win/engine.rs`): nothing is turned into anything else, so
//! nothing the lists can say is lost. What is for other browsers goes, and
//! what is a comment.
//!
//! The file has the shape of the other one: a line about it, then a line for
//! each chunk. Here a chunk is `["filters", "filters", "hosts"]`: those of
//! most lists, those of the lists that may do more, and (where there are any)
//! names of hosts that pages of other sites are not to reach.

use std::io::{self, BufRead, Write};

use super::{
    CategoryCount, ChunkMeta, Fnv, Meta, Source, CATEGORIES, CATEGORY_ADS, CATEGORY_ANNOYANCES,
    CATEGORY_PRIVACY, CATEGORY_SECURITY,
};

/// More than all lists together have; whatever this is, it is no filter list.
const MAX_FILTERS: usize = 1_500_000;

/// The chunks, and what is in each. Ads and trackers are switched on and off
/// together, so they are one: a page is looked up once for both.
const CHUNKS: [(&str, &[&str]); 3] = [
    (CATEGORY_ADS, &[CATEGORY_ADS, CATEGORY_PRIVACY]),
    (CATEGORY_SECURITY, &[CATEGORY_SECURITY]),
    (CATEGORY_ANNOYANCES, &[CATEGORY_ANNOYANCES]),
];

/// Until the first refresh there is nothing but what the build ships with.
const OWN: &str = include_str!("page/own.txt");

#[derive(Default)]
pub struct Converter {
    /// By chunk: the filters of most lists, of those we trust, and names.
    text: [[String; 3]; 3],
    counts: [CategoryCount; 4],
    exceptions: usize,
}

pub struct Converted {
    pub meta: Meta,
    chunks: Vec<String>,
}

/// What a line `!#if …` asks for: is it so here?
fn holds(condition: &str) -> bool {
    let one = |c: &str| {
        let c = c.trim();
        let (not, name) = match c.strip_prefix('!') {
            Some(name) => (true, name.trim()),
            None => (false, c),
        };
        // Everything else is another browser, or what only an extension can.
        matches!(name, "env_chromium" | "cap_user_stylesheet" | "true") != not
    };
    let condition = condition.trim().trim_matches(['(', ')']);
    condition.split("||").any(|all| all.split("&&").all(&one))
}

/// The host in `0.0.0.0 host` or `host`.
fn host(line: &str) -> Option<String> {
    if line.starts_with('#') || line.starts_with('!') {
        return None;
    }
    let mut words = line.split_whitespace();
    let first = words.next()?;
    let host = words.next().unwrap_or(first).to_ascii_lowercase();
    let good = host.contains('.')
        && !host.starts_with('.')
        && !host.ends_with('.')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'));
    (good && host != "localhost.localdomain").then_some(host)
}

/// The chunk a category goes to, and its place in `CATEGORIES`.
fn place(category: &str) -> Option<(usize, usize)> {
    let chunk = CHUNKS.iter().position(|(_, of)| of.contains(&category))?;
    let at = CATEGORIES.iter().position(|c| *c == category)?;
    Some((chunk, at))
}

impl Converter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Read one list into `category` (`hosts`: a list of host names, rather
    /// than of filters).
    pub fn add(&mut self, category: &str, hosts: bool, list: impl BufRead) -> io::Result<()> {
        self.read(category, hosts, false, list)
    }

    /// The same for a list that may do more (`refresh::List::extra`).
    pub fn add_trusted(&mut self, category: &str, list: impl BufRead) -> io::Result<()> {
        self.read(category, false, true, list)
    }

    /// A list of hosts that pages of other sites are not to reach. A hundred
    /// thousand of them: as filters they would cost ten times the memory
    /// (`win/engine.rs`).
    pub fn add_names(&mut self, category: &str, list: impl BufRead) -> io::Result<()> {
        let Some((chunk, at)) = place(category) else {
            return Ok(());
        };
        for line in list.lines() {
            let Some(host) = host(line?.trim()) else {
                continue;
            };
            let count = &mut self.counts[at].names;
            if *count >= MAX_FILTERS {
                return Err(io::Error::other("this is no list of hosts"));
            }
            *count += 1;
            self.text[chunk][2].push_str(&host);
            self.text[chunk][2].push('\n');
        }
        Ok(())
    }

    fn read(
        &mut self,
        category: &str,
        hosts: bool,
        trusted: bool,
        mut list: impl BufRead,
    ) -> io::Result<()> {
        let Some((chunk, at)) = place(category) else {
            return Ok(());
        };
        let text = &mut self.text[chunk][usize::from(trusted)];
        let count = &mut self.counts[at];
        // The `!#if`s we are in, and whether what they ask for is so.
        let mut within: Vec<bool> = Vec::new();
        let mut line = Vec::new();
        loop {
            line.clear();
            if list.read_until(b'\n', &mut line)? == 0 {
                return Ok(());
            }
            let line = String::from_utf8_lossy(&line);
            // (What JavaScript trims: the build script does the same.)
            let blank = |c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}';
            let line = line.trim_matches(blank);
            if hosts {
                // For everything, pages too.
                if let Some(host) = host(line) {
                    count.block += 1;
                    count.rules += 1;
                    text.push_str(&format!("||{host}^$all\n"));
                }
                continue;
            }
            if let Some(directive) = line.strip_prefix("!#") {
                if let Some(condition) = directive.strip_prefix("if ") {
                    within.push(holds(condition));
                } else if directive.starts_with("else") {
                    if let Some(last) = within.last_mut() {
                        *last = !*last;
                    }
                } else if directive.starts_with("endif") {
                    within.pop();
                }
                continue;
            }
            let hides = line.contains("##") || line.contains("#@#") || line.contains("#?#");
            let comment =
                line.starts_with('!') || line.starts_with('[') || (line.starts_with('#') && !hides);
            if line.is_empty() || comment || !within.iter().all(|w| *w) {
                continue;
            }
            if count.rules + self.exceptions >= MAX_FILTERS {
                return Err(io::Error::other("this is no filter list"));
            }
            if line.starts_with("@@") {
                self.exceptions += 1;
            } else {
                count.rules += 1;
                match hides {
                    true => count.hide += 1,
                    false => count.block += 1,
                }
            }
            text.push_str(line);
            text.push('\n');
        }
    }

    pub fn finish(mut self, generated: &str, sources: Vec<Source>) -> Result<Converted, String> {
        // Without the lists that know YouTube: our own few filters for it.
        if self.text[0][1].is_empty() {
            // (By line: git may have given the file Windows' line ends.)
            for line in OWN.lines() {
                self.text[0][1].push_str(line);
                self.text[0][1].push('\n');
            }
        }
        let mut meta = Meta {
            generated: generated.into(),
            exceptions: self.exceptions,
            sources,
            ..Default::default()
        };
        let mut chunks = Vec::new();
        for ((name, of), text) in CHUNKS.iter().zip(&self.text) {
            let mut rules = 0;
            for category in *of {
                let at = CATEGORIES.iter().position(|c| c == category).unwrap_or(0);
                let count = &self.counts[at];
                rules += count.rules + count.names;
                meta.network += count.block + count.names;
                meta.hide += count.hide;
                meta.rules += count.rules + count.names;
                meta.categories.insert((*category).into(), count.clone());
            }
            if rules == 0 {
                continue;
            }
            meta.chunks.push(ChunkMeta {
                category: (*name).into(),
                rules,
            });
            let parts = if text[2].is_empty() { 2 } else { 3 };
            chunks.push(serde_json::to_string(&text[..parts]).map_err(|e| e.to_string())?);
        }
        if chunks.is_empty() {
            return Err("the lists are empty".into());
        }
        let mut hash = Fnv::default();
        for chunk in &chunks {
            let _ = hash.write_all(chunk.as_bytes());
            let _ = hash.write_all(b"\n");
        }
        meta.content = hash.hex();
        Ok(Converted { meta, chunks })
    }
}

impl Converted {
    pub fn write_to(&self, out: &mut dyn Write) -> io::Result<()> {
        serde_json::to_writer(&mut *out, &self.meta)?;
        out.write_all(b"\n")?;
        for chunk in &self.chunks {
            out.write_all(chunk.as_bytes())?;
            out.write_all(b"\n")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::refresh::LISTS;
    use super::*;

    fn read(category: &str, hosts: bool, trusted: bool, text: &str) -> Converted {
        let mut c = Converter::new();
        c.read(category, hosts, trusted, text.as_bytes()).unwrap();
        c.finish("2026-12-28", Vec::new()).unwrap()
    }

    #[test]
    fn conditions() {
        for yes in [
            "env_chromium",
            "!env_firefox",
            "env_chromium && !env_mobile",
            "ext_ubol || !env_safari",
        ] {
            assert!(holds(yes), "{yes}");
        }
        for no in [
            "env_firefox",
            "cap_html_filtering",
            "!env_chromium",
            "env_chromium && ext_ubol",
        ] {
            assert!(!holds(no), "{no}");
        }
    }

    #[test]
    fn what_is_for_us() {
        let text = "[Adblock Plus 2.0]\n! Title: x\n# text\n||a.example^\r\n@@||b.example^\n##.ad\nc.example##+js(aopr, x)\n\
                    !#if env_firefox\n||firefox.example^\n!#else\n||others.example^\n!#endif\n!#if !env_chromium\n!#if env_chromium\n||never.example^\n!#endif\n!#endif\n||last.example^";
        let c = read(CATEGORY_PRIVACY, false, true, text);
        let [plain, trusted]: [String; 2] = serde_json::from_str(&c.chunks[0]).unwrap();
        assert_eq!(plain, "");
        assert_eq!(
            trusted,
            "||a.example^\n@@||b.example^\n##.ad\nc.example##+js(aopr, x)\n||others.example^\n||last.example^\n"
        );
        assert_eq!(c.meta.chunks[0].category, CATEGORY_ADS);
        let count = &c.meta.categories[CATEGORY_PRIVACY];
        assert_eq!((count.block, count.hide, count.rules), (3, 2, 5));
        assert_eq!(c.meta.exceptions, 1);
    }

    /// Made-up lists (see the test of the same name in `convert.rs`), or
    /// (`FOXLITE_LISTS=…/tools/blocklist/cache`) the real ones.
    fn like_the_build_script(dir: &std::path::Path, expected: &str) {
        let mut c = Converter::new();
        let lists = || LISTS.iter().filter(|l| !l.extra);
        for list in lists() {
            let file = std::fs::File::open(dir.join(list.slug() + ".txt")).unwrap();
            c.add(list.category, list.hosts, io::BufReader::new(file))
                .unwrap();
        }
        let c = c.finish("", lists().map(|l| l.source()).collect()).unwrap();
        let mut theirs = expected.lines();
        let mut meta: Meta = serde_json::from_str(theirs.next().unwrap()).unwrap();
        meta.generated.clear();
        meta.content.clone_from(&c.meta.content);
        assert_eq!(c.meta, meta);
        for (ours, theirs) in c.chunks.iter().zip(theirs.by_ref()) {
            let read = |c: &str| serde_json::from_str::<[String; 2]>(c).unwrap().concat();
            let (a, b) = (read(ours), read(theirs));
            for (a, b) in a.lines().zip(b.lines()) {
                assert_eq!(a, b);
            }
            assert!(ours == theirs, "not the same bytes");
        }
        assert_eq!(theirs.next(), None);
    }

    #[test]
    fn reads_like_the_build_script() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/blocklist");
        let expected = std::fs::read_to_string(dir.join("expected-windows.jsonl")).unwrap();
        like_the_build_script(&dir, &expected);
    }

    #[test]
    #[ignore = "needs the downloaded lists"]
    fn reads_the_real_lists_like_the_build_script() {
        let dir = std::env::var("FOXLITE_LISTS").unwrap_or("../tools/blocklist/cache".into());
        let mut expected = String::new();
        let file = brotli::Decompressor::new(super::super::RULES_BR, 64 * 1024);
        io::Read::read_to_string(&mut { file }, &mut expected).unwrap();
        like_the_build_script(dir.as_ref(), &expected);
    }

    #[test]
    fn hosts() {
        let c = read(
            CATEGORY_SECURITY,
            true,
            false,
            "# x\n127.0.0.1 localhost\n0.0.0.0 bad.example\nWorse.Example\n||c.example/page^$all\n",
        );
        let [plain, _]: [String; 2] = serde_json::from_str(&c.chunks[0]).unwrap();
        assert_eq!(plain, "||bad.example^$all\n||worse.example^$all\n");
    }

    #[test]
    fn names() {
        let mut c = Converter::new();
        c.add(CATEGORY_ADS, false, "||ads.example^".as_bytes())
            .unwrap();
        c.add_names(
            CATEGORY_PRIVACY,
            "# Title: x\nTell.example\r\n\nnot a host\nm.tell.example".as_bytes(),
        )
        .unwrap();
        let c = c.finish("2026-12-28", Vec::new()).unwrap();
        let [plain, _, names]: [String; 3] = serde_json::from_str(&c.chunks[0]).unwrap();
        assert_eq!(plain, "||ads.example^\n");
        assert_eq!(names, "tell.example\nm.tell.example\n");
        let count = &c.meta.categories[CATEGORY_PRIVACY];
        assert_eq!((count.rules, count.names, c.meta.rules), (0, 2, 3));
    }

    #[test]
    fn nothing_is_an_error() {
        assert!(Converter::new().finish("2026-12-28", Vec::new()).is_err());
    }
}
