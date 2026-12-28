//! Filter lists → WebKit content-blocker rules, on the user's Mac: the Rust
//! twin of `tools/blocklist/build.mjs`, which makes the rules a build ships
//! with. The two must stay in step — same rules, same order, byte for byte
//! (see the tests) — so what a refresh produces is what a new build would.
//! Lines the script gets "wrong" are therefore wrong the same way here.
//!
//! One thing is stricter. The script's output is looked at before it is
//! committed; here nobody looks, and the lists are other people's files. So
//! a rule that isn't about any site or ad — one that would hit the front
//! pages of unrelated sites, or blank whole pages — is dropped (`too_broad`,
//! `hides_pages`), and so is a pattern WebKit can't read (it would refuse
//! the whole list it is in). None of the real lists have either.
//!
//! Lists are read a line at a time and there is no JSON tree: rules are
//! written as text straight into one buffer per category. Converting ~180k
//! rules so takes little more memory than the result, and well under a
//! second.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, Write};
use std::ops::Range;

use super::text::Text;
use super::{CategoryCount, ChunkMeta, Fnv, Meta, Source, CATEGORIES};

/// Rules per compiled list (WebKit refuses more than 150 000).
const CHUNK: usize = 50_000;
/// More rules than this and something is wrong with a list (three times what
/// the lists hold today); also bounds the memory a conversion can take.
const MAX_RULES: usize = 600_000;

/// Collects rules list by list (`add`), then puts them together (`finish`).
pub struct Converter {
    categories: [Category; CATEGORIES.len()],
    /// Global: every chunk that `takes_exceptions` ends with all of them,
    /// because WebKit's `ignore-previous-rules` only sees rules of its own
    /// compiled list.
    exceptions: Rules,
    /// Global, too: the pages where nothing is hidden by a rule for every
    /// site (`$generichide`). They come right after those rules, so that
    /// they don't reach the others.
    unhidden: Rules,
    /// Rules per chunk (`CHUNK`; smaller in tests).
    chunk: usize,
    /// `MAX_RULES` reached: the rest was not read.
    full: bool,
}

#[derive(Default)]
struct Category {
    rules: Rules,
    /// Block rules seen, duplicates included.
    blocks: usize,
    hides: Vec<Hide>,
    /// Selector → its place in `hides`.
    by_selector: HashMap<String, usize>,
}

/// Everything the lists say about hiding one selector.
#[derive(Default)]
struct Hide {
    selector: String,
    /// Hidden everywhere (but on `except`), not only on `only`.
    generic: bool,
    only: Vec<String>,
    except: Vec<String>,
}

/// The finished rules: `meta` describes them, `write_to` writes the rules
/// file, `chunk` one compiled list's worth of JSON.
pub struct Converted {
    pub meta: Meta,
    rules: Vec<Rules>,
    exceptions: Rules,
    /// (category, which of its rules) per chunk.
    chunks: Vec<(usize, Range<usize>)>,
}

impl Converter {
    pub fn new() -> Self {
        Converter {
            categories: Default::default(),
            exceptions: Rules::default(),
            unhidden: Rules::default(),
            chunk: CHUNK,
            full: false,
        }
    }

    /// Read one list into `category` (`hosts`: a hosts file or a plain list
    /// of host names, rather than Adblock Plus filters).
    pub fn add(&mut self, category: &str, hosts: bool, mut list: impl BufRead) -> io::Result<()> {
        let Some(at) = CATEGORIES.iter().position(|c| *c == category) else {
            return Ok(());
        };
        let mut line = Vec::new();
        loop {
            line.clear();
            if list.read_until(b'\n', &mut line)? == 0 {
                return Ok(());
            }
            if self.rules_so_far() >= MAX_RULES {
                self.full = true;
                return Ok(());
            }
            let line = String::from_utf8_lossy(&line);
            let line = js_trim(&line);
            if hosts {
                self.host_line(at, line);
            } else {
                self.filter_line(at, line);
            }
        }
    }

    fn rules_so_far(&self) -> usize {
        self.categories
            .iter()
            .map(|c| c.rules.len() + c.hides.len())
            .sum::<usize>()
            + self.exceptions.len()
            + self.unhidden.len()
    }

    /// `0.0.0.0 host` / `host` → block that host.
    fn host_line(&mut self, category: usize, line: &str) {
        if line.is_empty() || line.starts_with('#') {
            return;
        }
        let mut words = line.split(is_js_space).filter(|w| !w.is_empty());
        let first = words.next().unwrap_or_default();
        let host = lower(words.next().unwrap_or(first));
        let own = ["localhost", "localhost.localdomain", "broadcasthost"];
        if domain_ok(&host) && !own.contains(&&*host) {
            self.network(category, &format!("||{host}^"));
        }
    }

    fn filter_line(&mut self, category: usize, line: &str) {
        // Comments, `[Adblock Plus 2.0]`. (`##selector` hides everywhere.)
        let hides = line.starts_with("##") || line.starts_with("#@#");
        if line.is_empty() || line.starts_with(['!', '[', '#']) && !hides {
            return;
        }
        // Scriptlets, HTML filters, style injection: nothing in WebKit.
        if ["$$", "##+js", "#%#", "#$#"]
            .iter()
            .any(|x| line.contains(x))
        {
            return;
        }
        // Element hiding: `domains##selector`, `domains#@#selector`. (A line
        // break inside the line — JavaScript's `.` stops at it — is none.)
        let hiding = |mark: &str| {
            let at = line.find('#')?;
            let selector = line[at..].strip_prefix(mark)?;
            let ok = !selector.is_empty() && !selector.contains(['\r', '\u{2028}', '\u{2029}']);
            ok.then_some((&line[..at], selector))
        };
        if let Some((domains, selector)) = hiding("#@#") {
            self.hide(category, domains, selector, true);
        } else if line.contains("#?#") {
            // Extended selectors.
        } else if let Some((domains, selector)) = hiding("##") {
            self.hide(category, domains, selector, false);
        } else {
            self.network(category, line);
        }
    }

    /// A network filter: `||host^$script,third-party`, `@@…` exceptions.
    fn network(&mut self, category: usize, line: &str) {
        let (exception, line) = match line.strip_prefix("@@") {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        let (pattern, options) = match line.rfind('$') {
            Some(at) if at > 0 && !line.starts_with('/') => (&line[..at], &line[at + 1..]),
            _ => (line, ""),
        };
        let Some(filter) = url_filter(pattern) else {
            return;
        };
        if exception && ["generichide", "ghide", "elemhide", "ehide"].contains(&options) {
            if filter.is_ascii() {
                self.unhidden.push(|out| {
                    out.push_str("{\"trigger\":{\"url-filter\":");
                    json_string(out, &filter);
                    out.push_str(",\"resource-type\":[\"document\"]},");
                    out.push_str("\"action\":{\"type\":\"ignore-previous-rules\"}}");
                });
            }
            return;
        }
        let Some(options) = Options::parse(options) else {
            return;
        };
        if !filter.is_ascii() || (!options.names_sites() && too_broad(pattern)) {
            return;
        }
        let (rules, action) = if exception {
            (&mut self.exceptions, "ignore-previous-rules")
        } else {
            let c = &mut self.categories[category];
            c.blocks += 1;
            (&mut c.rules, "block")
        };
        rules.push(|out| {
            out.push_str("{\"trigger\":{");
            options.write(out);
            out.push_str("\"url-filter\":");
            json_string(out, &filter);
            out.push_str("},\"action\":{\"type\":\"");
            out.push_str(action);
            out.push_str("\"}}");
        });
    }

    /// An element-hiding filter; `exception`: `#@#`, don't hide there.
    fn hide(&mut self, category: usize, domains: &str, selector: &str, exception: bool) {
        let selector = js_trim(selector);
        if !selector_ok(selector) {
            return;
        }
        let Category {
            hides, by_selector, ..
        } = &mut self.categories[category];
        let at = *by_selector.entry(selector.to_string()).or_insert_with(|| {
            hides.push(Hide {
                selector: selector.to_string(),
                ..Default::default()
            });
            hides.len() - 1
        });
        let hide = &mut hides[at];
        let mut anywhere = true;
        for d in domains.split(',').map(|d| lower(js_trim(d))) {
            if d.is_empty() {
                continue;
            }
            anywhere = false;
            let (not, name) = match d.strip_prefix('~') {
                Some(rest) if !exception => (true, rest),
                _ => (false, &*d),
            };
            // "Everywhere except" is a generic rule with exclusions.
            hide.generic |= not;
            if domain_ok(name) {
                let list = if not || exception {
                    &mut hide.except
                } else {
                    &mut hide.only
                };
                list.push(format!("*{name}"));
            }
        }
        hide.generic |= anywhere && !exception;
    }

    /// Put the chunks together: per category what it hides on every site and
    /// the pages without that, its block rules, its other hiding rules, then
    /// — in every chunk that `takes_exceptions` — all of those.
    pub fn finish(self, generated: &str, sources: Vec<Source>) -> Result<Converted, String> {
        let Converter {
            categories,
            mut exceptions,
            unhidden,
            chunk,
            full,
        } = self;
        if full {
            return Err("too many rules".into());
        }
        exceptions.seen = HashMap::new();
        if exceptions.len().max(unhidden.len()) > chunk / 2 {
            return Err(format!("too many exceptions ({})", exceptions.len()));
        }
        let mut meta = Meta {
            generated: generated.to_string(),
            exceptions: exceptions.len(),
            sources,
            ..Default::default()
        };
        let mut all = Vec::with_capacity(categories.len());
        let mut chunks = Vec::new();
        for (i, c) in categories.into_iter().enumerate() {
            let (everywhere, some): (Vec<_>, Vec<_>) = c.hides.into_iter().partition(|h| h.generic);
            let (mut rules, blocks) = (Rules::default(), c.blocks);
            let mut hidden = everywhere.iter().filter(|h| rules.push_hide(h)).count();
            if hidden > 0 {
                rules.append(&unhidden);
                rules.append(&c.rules);
            } else {
                rules = c.rules;
            }
            hidden += some.iter().filter(|h| rules.push_hide(h)).count();
            rules.seen = HashMap::new();
            meta.network += blocks;
            meta.hide += hidden;
            meta.rules += rules.len();
            meta.categories.insert(
                CATEGORIES[i].to_string(),
                CategoryCount {
                    block: blocks,
                    hide: hidden,
                    rules: rules.len(),
                    ..Default::default()
                },
            );
            let after = if takes_exceptions(i) {
                exceptions.len()
            } else {
                0
            };
            let per = chunk - after;
            for start in (0..rules.len()).step_by(per) {
                let end = rules.len().min(start + per);
                meta.chunks.push(ChunkMeta {
                    category: CATEGORIES[i].to_string(),
                    rules: end - start + after,
                });
                chunks.push((i, start..end));
            }
            all.push(rules);
        }
        let mut converted = Converted {
            meta,
            rules: all,
            exceptions,
            chunks,
        };
        converted.meta.content = converted.content_id();
        Ok(converted)
    }
}

/// Do the lists' exceptions count in this category? Not among the malware
/// and phishing hosts: an ad list saying `@@||phish.example^` has no say in
/// which hosts are dangerous.
fn takes_exceptions(category: usize) -> bool {
    CATEGORIES[category] != super::CATEGORY_SECURITY
}

impl Converted {
    /// Chunk `i` as a JSON array.
    pub fn write_chunk(&self, i: usize, out: &mut dyn Write) -> io::Result<()> {
        let (category, range) = &self.chunks[i];
        out.write_all(b"[")?;
        out.write_all(self.rules[*category].slice(range.clone()).as_bytes())?;
        if takes_exceptions(*category) && self.exceptions.len() > 0 {
            out.write_all(b",")?;
            out.write_all(self.exceptions.slice(0..self.exceptions.len()).as_bytes())?;
        }
        out.write_all(b"]")
    }

    /// The rules file, uncompressed: the meta line, then a line per chunk.
    pub fn write_to(&self, out: &mut dyn Write) -> io::Result<()> {
        serde_json::to_writer(&mut *out, &self.meta)?;
        out.write_all(b"\n")?;
        for i in 0..self.chunks.len() {
            self.write_chunk(i, out)?;
            out.write_all(b"\n")?;
        }
        Ok(())
    }

    /// See `Meta::content`.
    fn content_id(&self) -> String {
        let mut hash = Fnv::default();
        for i in 0..self.chunks.len() {
            let _ = self.write_chunk(i, &mut hash);
            let _ = hash.write_all(b"\n");
        }
        hash.hex()
    }
}

// ---- rule text ----------------------------------------------------------------

/// Rules as JSON text, each followed by a comma, without duplicates.
#[derive(Default)]
struct Rules {
    json: Text,
    /// The rule being written.
    rule: String,
    /// Where each rule ends (behind its comma).
    ends: Vec<usize>,
    /// Hash of a rule's text → the first rule that had it.
    seen: HashMap<u64, usize>,
}

impl Rules {
    fn len(&self) -> usize {
        self.ends.len()
    }

    /// Add the rule `write` writes, unless it is there already.
    fn push(&mut self, write: impl FnOnce(&mut String)) {
        self.rule.clear();
        write(&mut self.rule);
        let hash = Fnv::of(self.rule.as_bytes());
        match self.seen.get(&hash) {
            // (Two rules with one hash, should it ever happen, both stay.)
            Some(&i) if *self.slice(i..i + 1) == *self.rule => return,
            Some(_) => {}
            None => {
                self.seen.insert(hash, self.ends.len());
            }
        }
        self.rule.push(',');
        self.json.push_str(&self.rule);
        self.ends.push(self.json.len());
    }

    /// Add all of `others`, none of which is there yet.
    fn append(&mut self, others: &Rules) {
        let start = self.json.len();
        self.json.push_str(&others.json);
        self.ends.extend(others.ends.iter().map(|end| start + end));
    }

    /// Rules `range`, separated by commas.
    fn slice(&self, range: Range<usize>) -> &str {
        if range.is_empty() {
            return "";
        }
        let start = range.start.checked_sub(1).map_or(0, |i| self.ends[i]);
        &self.json[start..self.ends[range.end - 1] - 1]
    }

    /// Add what the lists say about one selector; returns whether that
    /// leaves a rule at all.
    fn push_hide(&mut self, hide: &Hide) -> bool {
        let mut only: Vec<&str> = Vec::new();
        let mut except: Vec<&str> = Vec::new();
        if hide.generic {
            except = distinct(&hide.except);
        } else {
            // WebKit can't combine the two: take the exceptions off the list.
            let not: HashSet<&String> = hide.except.iter().collect();
            only = distinct(hide.only.iter().filter(|d| !not.contains(d)));
            if only.is_empty() {
                return false;
            }
        }
        let on_sites = !only.is_empty() && only.iter().all(|d| d.contains('.'));
        if !on_sites && hides_pages(&hide.selector) {
            return false;
        }
        self.push(|out| {
            out.push_str("{\"trigger\":{\"url-filter\":\".*\"");
            for (key, domains) in [("if-domain", &only), ("unless-domain", &except)] {
                if !domains.is_empty() {
                    out.push(',');
                    json_list(out, key, domains);
                }
            }
            out.push_str("},\"action\":{\"type\":\"css-display-none\",\"selector\":");
            json_string(out, &hide.selector);
            out.push_str("}}");
        });
        true
    }
}

/// `items` without repeats, first ones first.
fn distinct<'a>(items: impl IntoIterator<Item = &'a String>) -> Vec<&'a str> {
    let mut seen = HashSet::new();
    items
        .into_iter()
        .map(String::as_str)
        .filter(|d| seen.insert(*d))
        .collect()
}

/// `s` as a JSON string, escaped like JavaScript's `JSON.stringify`.
fn json_string(out: &mut String, s: &str) {
    use std::fmt::Write;
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if c < ' ' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `"key":["a","b"]`
fn json_list(out: &mut String, key: &str, items: &[impl AsRef<str>]) {
    json_string(out, key);
    out.push_str(":[");
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        json_string(out, item.as_ref());
    }
    out.push(']');
}

// ---- text, the way JavaScript sees it -----------------------------------------

/// What `trim()` and `\s` count as white space (Rust's own idea differs in
/// U+0085 and the byte-order mark).
fn is_js_space(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

fn lower(s: &str) -> Cow<'_, str> {
    if s.is_ascii() && !s.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Borrowed(s)
    } else {
        Cow::Owned(s.to_lowercase())
    }
}

/// A plain host name — no `google.*`.
fn domain_ok(d: &str) -> bool {
    !d.is_empty()
        && !d.starts_with('.')
        && !d.ends_with('.')
        && d.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

// ---- network filters ----------------------------------------------------------

/// Adblock Plus URL pattern → WebKit `url-filter` regex (`None`: nothing
/// WebKit can do, or no pattern at all).
fn url_filter(pattern: &str) -> Option<String> {
    if pattern.len() > 2 && pattern.starts_with('/') && pattern.ends_with('/') {
        return None; // a regex already, in a richer dialect
    }
    let mut re = String::with_capacity(pattern.len() + 32);
    let start = if pattern.starts_with("||") {
        re.push_str("^https?://([^/]+\\.)?");
        2
    } else if pattern.starts_with('|') {
        re.push('^');
        1
    } else {
        0
    };
    let end = pattern.len() - usize::from(pattern.ends_with('|'));
    // (`|` alone: the same character is start and end.)
    for c in pattern.get(start..end).unwrap_or_default().chars() {
        match c {
            '*' if re.ends_with(".*") => {}
            '*' => re.push_str(".*"),
            '^' => re.push_str("[^a-zA-Z0-9_.%-]"),
            '|' => return None, // an anchor in the middle
            _ => {
                if ".?+[]{}()\\$/".contains(c) {
                    re.push('\\');
                }
                re.push(c);
            }
        }
    }
    if end < pattern.len() {
        re.push('$');
    }
    (!matches!(&*re, "" | ".*" | "^")).then_some(re)
}

/// Resource types, in the order `$~script` ("all but") lists the others.
const TYPES: [&str; 10] = [
    "script",
    "image",
    "style-sheet",
    "font",
    "media",
    "raw",
    "ping",
    "other",
    "popup",
    "document",
];

fn resource_type(option: &str) -> Option<&'static str> {
    Some(match option {
        "script" => "script",
        "image" => "image",
        "stylesheet" | "css" => "style-sheet",
        "font" => "font",
        "media" => "media",
        "xmlhttprequest" | "xhr" | "fetch" | "websocket" => "raw",
        "ping" | "beacon" => "ping",
        "other" => "other",
        "popup" => "popup",
        "subdocument" | "frame" => "document",
        _ => return None,
    })
}

/// A filter's `$options` as WebKit trigger fields.
#[derive(Default)]
struct Options {
    /// `load-type`, and whether it came before `match-case` (the fields are
    /// written in the order the filter names them).
    load: Option<&'static str>,
    load_first: bool,
    match_case: bool,
    only: Vec<String>,
    except: Vec<String>,
    types: Vec<&'static str>,
}

impl Options {
    /// `None`: an option WebKit has no equivalent for (or nobody knows) —
    /// better no rule than a wrong one.
    fn parse(options: &str) -> Option<Options> {
        let mut o = Options::default();
        let mut not_types = Vec::new();
        for option in options.split(',').filter(|s| !s.is_empty()) {
            let (name, value) = match option.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (option, None),
            };
            let (not, name) = match name.strip_prefix('~') {
                Some(n) => (true, n),
                None => (false, name),
            };
            match (&*lower(name), value) {
                ("third-party" | "3p", _) => o.load_type(!not),
                ("first-party" | "1p", _) => o.load_type(not),
                ("match-case", _) => o.match_case = true,
                // No such thing in WebKit; still a block.
                ("important", _) => {}
                ("domain", Some(value)) => {
                    for d in value.split('|').filter(|d| !d.is_empty()) {
                        match d.strip_prefix('~') {
                            Some(d) => {
                                let d = lower(d);
                                if domain_ok(&d) {
                                    o.except.push(format!("*{d}"));
                                }
                            }
                            None => {
                                let d = lower(d);
                                if !domain_ok(&d) {
                                    return None;
                                }
                                o.only.push(format!("*{d}"));
                            }
                        }
                    }
                }
                (name, _) => {
                    let kind = resource_type(name)?;
                    let list = if not { &mut not_types } else { &mut o.types };
                    if !list.contains(&kind) {
                        list.push(kind);
                    }
                }
            }
        }
        if !o.only.is_empty() && !o.except.is_empty() {
            return None; // WebKit can't mix them
        }
        if o.types.is_empty() && !not_types.is_empty() {
            o.types = TYPES
                .into_iter()
                .filter(|t| !not_types.contains(t))
                .collect();
        }
        Some(o)
    }

    fn load_type(&mut self, third: bool) {
        if self.load.is_none() {
            self.load_first = !self.match_case;
        }
        self.load = Some(if third { "third-party" } else { "first-party" });
    }

    /// Only for named sites (`$domain=example.com`; a bare `com` isn't one).
    fn names_sites(&self) -> bool {
        !self.only.is_empty() && self.only.iter().all(|d| d.contains('.'))
    }

    /// The trigger's fields, each followed by a comma.
    fn write(&self, out: &mut String) {
        let match_case = |out: &mut String| {
            if self.match_case {
                out.push_str("\"url-filter-is-case-sensitive\":true,");
            }
        };
        if !self.load_first {
            match_case(out);
        }
        if let Some(load) = self.load {
            json_list(out, "load-type", &[load]);
            out.push(',');
        }
        if self.load_first {
            match_case(out);
        }
        for (key, list) in [("if-domain", &self.only), ("unless-domain", &self.except)] {
            if !list.is_empty() {
                json_list(out, key, list);
                out.push(',');
            }
        }
        if !self.types.is_empty() {
            json_list(out, "resource-type", &self.types);
            out.push(',');
        }
    }
}

// ---- rules that would match everything ------------------------------------------

/// Everyday addresses of unrelated sites: front pages under the big top-level
/// domains, and one script, style sheet, picture… each from two of them.
const PROBES: [&str; 24] = [
    "https://www.wikipedia.org/",
    "https://www.python.org/",
    "https://github.com/",
    "https://www.apple.com/",
    "http://www.bbc.co.uk/",
    "https://www.gov.uk/",
    "https://www.theguardian.co.uk/",
    "https://www.php.net/",
    "https://www.speedtest.net/",
    "https://www.spiegel.de/",
    "https://www.heise.de/",
    "https://www.lemonde.fr/",
    "https://www.sncf.fr/",
    "https://www.india.gov.in/",
    "https://www.irctc.co.in/",
    "https://crates.io/",
    "https://www.notion.io/",
    "https://www.nytimes.com/2026/08/20/world/europe/story-title.html?page=2",
    "https://static.mozilla.org/js/main.min.js?v=3",
    "https://www.debian.org/assets/app.js?ver=6.1",
    "https://www.nasa.gov/css/main.min.css?v=3",
    "https://www.whitehouse.gov/styles/site.css",
    "https://www.mit.edu/images/photo-1.jpg",
    "https://www.stanford.edu/images/photo-2.jpg",
];

/// Would this pattern hit two unrelated, ordinary addresses? Then it is not
/// about a site or an ad (`||com^`, `|http`, `/`): blocking with it would
/// break the web, and excepting with it would switch blocking off.
fn too_broad(pattern: &str) -> bool {
    let pattern = pattern.to_ascii_lowercase();
    PROBES
        .iter()
        .filter(|url| matches(&pattern, url))
        .nth(1)
        .is_some()
}

/// Does an Adblock Plus pattern match `url`, the way `url_filter`'s regex
/// would? (Both lower case.)
fn matches(pattern: &str, url: &str) -> bool {
    let end = pattern.ends_with('|');
    let body = |start: usize| {
        pattern
            .get(start..pattern.len() - usize::from(end))
            .unwrap_or_default()
            .as_bytes()
    };
    let url = url.as_bytes();
    if pattern.starts_with("||") {
        let host = url
            .windows(3)
            .position(|w| w == b"://")
            .map_or(0, |i| i + 3);
        let path = url[host..].iter().position(|b| *b == b'/');
        let path = path.map_or(url.len(), |i| host + i);
        // The host itself, or behind any of its dots.
        (host..path)
            .filter(|&i| i == host || (url[i - 1] == b'.' && i - 1 > host))
            .any(|i| matches_at(body(2), &url[i..], end))
    } else if pattern.starts_with('|') {
        matches_at(body(1), url, end)
    } else {
        (0..=url.len()).any(|i| matches_at(body(0), &url[i..], end))
    }
}

/// `pattern` at the start of `url` (`end`: up to its end). Goes back to the
/// last `*` only, which is all a glob needs — no exponential blow-up.
fn matches_at(pattern: &[u8], url: &[u8], end: bool) -> bool {
    let (mut p, mut u) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    loop {
        let hit = match pattern.get(p) {
            None if !end || u == url.len() => return true,
            None => false,
            Some(b'*') => {
                star = Some((p, u));
                p += 1;
                continue;
            }
            Some(b'^') => url
                .get(u)
                .is_some_and(|b| !b.is_ascii_alphanumeric() && !b"_.%-".contains(b)),
            Some(c) => url.get(u) == Some(c),
        };
        if hit {
            p += 1;
            u += 1;
            continue;
        }
        match star {
            Some((at, from)) if from < url.len() => {
                star = Some((at, from + 1));
                p = at + 1;
                u = from + 1;
            }
            _ => return false,
        }
    }
}

/// A selector made of HTML's own element names alone (`*`, `body`,
/// `html > body`, `div:not(.x)`): fine on a named site, but everywhere it
/// would blank pages. (`amp-ad`, `topadblock` are names somebody made up.)
fn hides_pages(selector: &str) -> bool {
    let mut rest = selector;
    while let Some(at) = rest.find(":not(") {
        if rest[..at].contains(['.', '#', '[']) {
            return false;
        }
        rest = rest[at..].split_once(')').map_or("", |(_, r)| r);
    }
    !rest.contains(['.', '#', '[']) && !names_its_own(selector)
}

/// Does a selector without classes, ids and attributes name an element that
/// isn't HTML's?
fn names_its_own(selector: &str) -> bool {
    let mut inside = 0;
    let outside = selector.replace(
        |c: char| {
            inside += i32::from(c == '(');
            let in_brackets = inside > 0;
            inside -= i32::from(c == ')');
            in_brackets
        },
        "",
    );
    outside
        .split([' ', '>', '+', '~'])
        .filter_map(|part| part.split(':').next())
        .any(|name| !name.is_empty() && name != "*" && !HTML.contains(&&*lower(name)))
}

/// The elements of HTML that pages are made of.
const HTML: &[&str] = &[
    "a",
    "abbr",
    "address",
    "area",
    "article",
    "aside",
    "audio",
    "b",
    "base",
    "bdi",
    "bdo",
    "blockquote",
    "body",
    "br",
    "button",
    "canvas",
    "caption",
    "center",
    "cite",
    "code",
    "col",
    "colgroup",
    "data",
    "datalist",
    "dd",
    "del",
    "details",
    "dfn",
    "dialog",
    "div",
    "dl",
    "dt",
    "em",
    "embed",
    "fieldset",
    "figcaption",
    "figure",
    "font",
    "footer",
    "form",
    "frame",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hgroup",
    "hr",
    "html",
    "i",
    "iframe",
    "img",
    "input",
    "ins",
    "kbd",
    "label",
    "legend",
    "li",
    "link",
    "main",
    "map",
    "mark",
    "menu",
    "meta",
    "meter",
    "nav",
    "noscript",
    "object",
    "ol",
    "optgroup",
    "option",
    "output",
    "p",
    "param",
    "picture",
    "pre",
    "progress",
    "q",
    "rp",
    "rt",
    "ruby",
    "s",
    "samp",
    "script",
    "search",
    "section",
    "select",
    "slot",
    "small",
    "source",
    "span",
    "strong",
    "style",
    "sub",
    "summary",
    "sup",
    "svg",
    "table",
    "tbody",
    "td",
    "template",
    "textarea",
    "tfoot",
    "th",
    "thead",
    "time",
    "title",
    "tr",
    "track",
    "u",
    "ul",
    "var",
    "video",
    "wbr",
];

// ---- selectors ------------------------------------------------------------------

/// Is `selector` plain CSS that WebKit is sure to read? Compound selectors of
/// a type or `*`, `.class`, `#id`, `[attr op "value"]` and a few simple
/// pseudo-classes, joined by combinators. Everything else — procedural
/// filters, escapes, namespaces, selector lists — is dropped.
fn selector_ok(selector: &str) -> bool {
    // (Length as JavaScript counts it.)
    if selector.is_empty()
        || selector.encode_utf16().count() > 400
        || selector.contains(['\\', '|'])
    {
        return false;
    }
    let mut p = SelectorParser {
        text: selector,
        at: 0,
    };
    p.selector().is_some()
}

struct SelectorParser<'a> {
    text: &'a str,
    at: usize,
}

/// Each step returns `None` for "not a selector we take".
impl<'a> SelectorParser<'a> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn eat(&mut self, c: u8) -> Option<()> {
        (self.peek() == Some(c)).then(|| self.at += 1)
    }

    fn eat_while(&mut self, ok: impl Fn(u8) -> bool) -> &'a str {
        let start = self.at;
        while self.peek().is_some_and(&ok) {
            self.at += 1;
        }
        // Only ASCII bytes are ever eaten: both ends are char boundaries.
        &self.text[start..self.at]
    }

    fn spaces(&mut self) -> bool {
        !self.eat_while(|b| b == b' ').is_empty()
    }

    fn ident(&mut self) -> Option<&'a str> {
        let id = self.eat_while(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        let name = id.strip_prefix('-').unwrap_or(id);
        name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            .then_some(id)
    }

    fn selector(&mut self) -> Option<()> {
        loop {
            self.compound()?;
            let space = self.spaces();
            match self.peek() {
                None => return Some(()),
                Some(b'>' | b'+' | b'~') => {
                    self.at += 1;
                    self.spaces();
                    self.peek()?;
                }
                Some(_) if space => {}
                Some(_) => return None,
            }
        }
    }

    fn compound(&mut self) -> Option<()> {
        let start = self.at;
        match self.peek()? {
            b'*' => self.at += 1,
            c if c.is_ascii_alphabetic() => {
                self.ident()?;
            }
            _ => {}
        }
        loop {
            match self.peek() {
                Some(b'.' | b'#') => {
                    self.at += 1;
                    self.ident()?;
                }
                Some(b'[') => self.attribute()?,
                Some(b':') => self.pseudo_class()?,
                _ => return (self.at > start).then_some(()),
            }
        }
    }

    /// `[name]`, `[name="value"]`, `[name^=value]`
    fn attribute(&mut self) -> Option<()> {
        self.eat(b'[')?;
        self.ident()?;
        self.spaces();
        if self.eat(b']').is_some() {
            return Some(());
        }
        if matches!(self.peek(), Some(b'~' | b'^' | b'$' | b'*')) {
            self.at += 1;
        }
        self.eat(b'=')?;
        self.spaces();
        match self.peek() {
            Some(q @ (b'"' | b'\'')) => {
                let value = &self.text[self.at + 1..];
                self.at += value.find(q as char)? + 2;
            }
            _ => {
                let value = self.eat_while(|b| b.is_ascii_alphanumeric() || b"_./:%-".contains(&b));
                if value.is_empty() {
                    return None;
                }
            }
        }
        self.spaces();
        self.eat(b']')
    }

    fn pseudo_class(&mut self) -> Option<()> {
        self.eat(b':')?;
        let name = self.ident()?;
        if self.peek() != Some(b'(') {
            let plain = [
                "first-child",
                "last-child",
                "only-child",
                "empty",
                "first-of-type",
                "last-of-type",
            ];
            return plain.contains(&name).then_some(());
        }
        let argument = &self.text[self.at + 1..];
        let argument = &argument[..argument.find(')')?];
        let ok = match name {
            "not" => !argument.contains('(') && selector_ok(js_trim(argument)),
            "nth-child" | "nth-of-type" | "nth-last-child" => {
                let formula = |b: u8| b.is_ascii_digit() || b"n+ -".contains(&b);
                (!argument.is_empty() && argument.bytes().all(formula))
                    || ["odd", "even"].contains(&js_trim(argument))
            }
            _ => false,
        };
        self.at += argument.len() + 2;
        ok.then_some(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::path::Path;

    use super::super::refresh::LISTS;
    use super::*;

    fn convert(lists: &[(&str, bool, &str)]) -> Converted {
        let mut c = Converter::new();
        for (category, hosts, text) in lists {
            c.add(category, *hosts, text.as_bytes()).unwrap();
        }
        c.finish("2026-08-20", Vec::new()).unwrap()
    }

    /// The first chunk of EasyList-style `text`, a rule per entry.
    fn rules(text: &str) -> Vec<serde_json::Value> {
        let converted = convert(&[("ads", false, text)]);
        if converted.chunks.is_empty() {
            return Vec::new();
        }
        let mut json = Vec::new();
        converted.write_chunk(0, &mut json).unwrap();
        serde_json::from_slice(&json).unwrap()
    }

    /// Convert the real or made-up lists in `dir`, named like the build
    /// script's cache.
    fn convert_dir(dir: &Path) -> Converted {
        let mut c = Converter::new();
        let lists = || LISTS.iter().filter(|l| !l.extra);
        for list in lists() {
            let path = dir.join(list.slug() + ".txt");
            let file = File::open(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let file = io::BufReader::new(file);
            c.add(list.category, list.hosts, file).unwrap();
        }
        let sources = lists().map(|l| l.source()).collect();
        c.finish("2026-08-20", sources).unwrap()
    }

    /// Same rules, same order, same bytes as the build script's output
    /// (`expected`: its lines).
    fn assert_same(converted: &Converted, expected: &str) {
        let mut out = Vec::new();
        converted.write_to(&mut out).unwrap();
        let out = String::from_utf8(out).unwrap();
        let ours: Vec<&str> = out.lines().collect();
        let theirs: Vec<&str> = expected.lines().collect();
        let meta = |line: &str| {
            let mut m: Meta = serde_json::from_str(line).unwrap();
            m.generated.clear();
            m.content.clear();
            m
        };
        assert_eq!(meta(ours[0]), meta(theirs[0]));
        for (i, (a, b)) in ours.iter().zip(&theirs).enumerate().skip(1) {
            if a != b {
                let rules = |l: &str| serde_json::from_str::<Vec<serde_json::Value>>(l).unwrap();
                let (a, b) = (rules(a), rules(b));
                let at = a.iter().zip(&b).position(|(a, b)| a != b);
                let at = at.unwrap_or(a.len().min(b.len()));
                panic!(
                    "chunk {}: rule {at} of {}/{}:\n  here   {:?}\n  script {:?}",
                    i - 1,
                    a.len(),
                    b.len(),
                    a.get(at).map(ToString::to_string),
                    b.get(at).map(ToString::to_string)
                );
            }
        }
        assert_eq!(ours.len(), theirs.len());
    }

    /// Made-up lists with a line for every branch of the converter, against
    /// what the build script makes of them. After changing either, in
    /// `src-tauri/tests/blocklist`:
    /// `node ../../../tools/blocklist/build.mjs --offline --cache . --out expected.jsonl --windows expected-windows.jsonl`
    #[test]
    fn converts_like_the_build_script() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/blocklist");
        let expected = std::fs::read_to_string(dir.join("expected.jsonl")).unwrap();
        assert_same(&convert_dir(&dir), &expected);
    }

    /// The real lists: what this makes of the build script's cache is, byte
    /// for byte, what the script made of it and committed. Needs the cache
    /// (`npm run blocklist` fills it):
    /// `FOXLITE_LISTS=…/tools/blocklist/cache cargo test real_lists -- --ignored`
    #[test]
    #[ignore = "needs the downloaded lists"]
    fn converts_the_real_lists_like_the_build_script() {
        let dir = std::env::var("FOXLITE_LISTS").unwrap_or("../tools/blocklist/cache".into());
        let mut expected = String::new();
        io::Read::read_to_string(
            &mut brotli::Decompressor::new(
                &include_bytes!("../../blocklist/rules.jsonl.br")[..],
                64 * 1024,
            ),
            &mut expected,
        )
        .unwrap();
        assert_same(&convert_dir(Path::new(&dir)), &expected);
    }

    #[test]
    fn long_categories_are_split_and_every_chunk_has_the_exceptions() {
        let mut c = Converter::new();
        c.chunk = 10;
        let ads: String = (0..20).map(|i| format!("||ad{i}.example^\n")).collect();
        c.add("ads", false, ads.as_bytes()).unwrap();
        c.add(
            "privacy",
            false,
            "||t.example^\n@@||a.example^\n@@||b.example^\n".as_bytes(),
        )
        .unwrap();
        let converted = c.finish("2026-08-20", Vec::new()).unwrap();
        let meta = &converted.meta;
        // 8 + 2, 8 + 2, 4 + 2; then privacy: 1 + 2.
        let sizes: Vec<_> = meta
            .chunks
            .iter()
            .map(|c| (&*c.category, c.rules))
            .collect();
        assert_eq!(
            sizes,
            [("ads", 10), ("ads", 10), ("ads", 6), ("privacy", 3)]
        );
        assert_eq!((meta.rules, meta.network, meta.exceptions), (21, 21, 2));
        for (i, chunk) in meta.chunks.iter().enumerate() {
            let mut json = Vec::new();
            converted.write_chunk(i, &mut json).unwrap();
            let rules: Vec<serde_json::Value> = serde_json::from_slice(&json).unwrap();
            assert_eq!(rules.len(), chunk.rules);
            let (blocks, last) = rules.split_at(rules.len() - 2);
            assert!(blocks.iter().all(|r| r["action"]["type"] == "block"));
            assert!(last
                .iter()
                .all(|r| r["action"]["type"] == "ignore-previous-rules"));
        }
        // A list that is mostly exceptions is refused, not multiplied.
        let mut c = Converter::new();
        c.chunk = 10;
        let exceptions: String = (0..6).map(|i| format!("@@||ok{i}.example^\n")).collect();
        c.add("ads", false, exceptions.as_bytes()).unwrap();
        assert!(c.finish("2026-08-20", Vec::new()).is_err());
    }

    #[test]
    fn what_is_hidden_everywhere_comes_first_then_the_pages_without_it() {
        let list = "||ad.example^\n@@||good.example^\n@@||broken.example^$generichide\n\
                    ##.box\nsite.example##.own\nkept.example#@#.box\n###top\n# ##.comment\n";
        let kinds: Vec<String> = rules(list)
            .iter()
            .map(|r| {
                let what = &r["action"]["selector"];
                let what = what
                    .as_str()
                    .unwrap_or(r["action"]["type"].as_str().unwrap());
                format!(
                    "{what} {}",
                    r["trigger"]["url-filter"].as_str().unwrap().len() > 2
                )
            })
            .collect();
        assert_eq!(
            kinds,
            [
                ".box false",
                "#top false",
                "ignore-previous-rules true",
                "block true",
                ".own false",
                "ignore-previous-rules true"
            ]
        );
        assert_eq!(
            rules(list)[0]["trigger"]["unless-domain"][0],
            "*kept.example"
        );
        // No rule for every site: no pages without them.
        let none = rules("||ad.example^\n@@||broken.example^$generichide\n");
        assert_eq!(none.len(), 1);
    }

    #[test]
    fn nothing_hides_whole_pages() {
        for s in [
            "*",
            "body",
            "HTML > BODY",
            "div:not(.x)",
            "div:nth-child(2n + 1)",
            "main ~ section:first-child",
            "p:not(:first-child)",
        ] {
            assert!(hides_pages(s), "{s}");
            assert!(rules(&format!("##{s}")).is_empty(), "{s}");
        }
        for s in [
            "amp-ad",
            "COOKIE-HEADER",
            "topadblock",
            "div > ad-slot:first-child",
            "div.ad",
            "#ad",
            "[ad]",
            "body > .ad",
        ] {
            assert!(!hides_pages(s), "{s}");
            assert_eq!(rules(&format!("##{s}")).len(), 1, "{s}");
        }
    }

    #[test]
    fn no_exception_excuses_a_dangerous_host() {
        let hosts = "phish.example\nmalware.example\nbad.example\nd.example\ne.example\n\
                     @@||bad.example^\n";
        let excuse = "||ad.example^\n@@||phish.example^\n@@||malware.example^$document\n\
                      @@||malware.example^$script\n@@||bad.example^$domain=a.example\n";
        let mut c = Converter::new();
        // (Room for three rules and the exceptions, or for six hosts.)
        c.chunk = 6;
        for category in ["ads", "privacy", "annoyances"] {
            c.add(category, false, excuse.as_bytes()).unwrap();
        }
        c.add("security", true, hosts.as_bytes()).unwrap();
        let converted = c.finish("2026-08-20", Vec::new()).unwrap();
        assert_eq!(converted.meta.exceptions, 3);
        for (i, chunk) in converted.meta.chunks.iter().enumerate() {
            let mut json = Vec::new();
            converted.write_chunk(i, &mut json).unwrap();
            let rules: Vec<serde_json::Value> = serde_json::from_slice(&json).unwrap();
            assert_eq!(rules.len(), chunk.rules);
            let blocks = |r: &&serde_json::Value| r["action"]["type"] == "block";
            let blocked = rules.iter().filter(blocks).count();
            match &*chunk.category {
                "security" => assert_eq!((blocked, rules.len()), (5, 5)),
                _ => assert_eq!((blocked, rules.len()), (1, 4)),
            }
        }
        assert_eq!(converted.meta.chunks.len(), 4);
    }

    #[test]
    fn nothing_matches_everything() {
        // Blocks and exceptions for the whole web, or a whole top-level
        // domain, in the forms a broken (or hostile) list could have them.
        for pattern in [
            "/",
            "//",
            "^",
            ".",
            "*/",
            "http",
            "https:",
            "|http",
            "|https://",
            "://",
            "|*",
            "||*",
            "||*^",
            "||com^",
            "||org/",
            "||co.uk^",
            "||www.",
            ".com",
            ".com/",
            ".js",
            ".js?",
            "a",
            "e*",
            "|http*/",
            "||*.*/",
            "https://*",
            "|http*|",
            "www.",
        ] {
            for options in ["", "$third-party", "$script,image", "$domain=~a.example"] {
                for exception in ["", "@@"] {
                    let line = format!("{exception}{pattern}{options}");
                    // (With a leading `/` the options are part of the
                    // pattern, which then matches nothing real.)
                    if !pattern.starts_with('/') || options.is_empty() {
                        assert!(rules(&format!("||x.example^\n{line}")).len() == 1, "{line}");
                    }
                }
            }
            // On a named site it is that site's business; "com" isn't one.
            if !pattern.starts_with('/') {
                let on = |sites: &str| rules(&format!("{pattern}$domain={sites}")).len();
                assert_eq!((on("a.example"), on("com"), on("a.example|com")), (1, 0, 0));
            }
        }
        assert_eq!(
            convert(&[("security", true, "com\n0.0.0.0 org\nco.uk")])
                .meta
                .rules,
            0
        );
        // Hiding whole pages everywhere.
        for selector in [
            "*",
            "body",
            "html",
            "html > body",
            "div",
            "body:not(.ad)",
            ":not([x])",
        ] {
            assert!(
                rules(&format!("~a.example##{selector}")).is_empty(),
                "{selector}"
            );
            assert!(rules(&format!("com##{selector}")).is_empty(), "{selector}");
            assert_eq!(
                rules(&format!("a.example##{selector}")).len(),
                1,
                "{selector}"
            );
        }
        assert_eq!(rules("~a.example##body > .ad:not(div)").len(), 1);
        // What real lists do have.
        for line in [
            "||wikipedia.org^",
            "/ads.js?",
            "-ad-banner.",
            "||google.*/pagead/lvz?",
            "||get-me-wow.",
            "@@||apple.com^",
            "||[::]^$third-party",
            ".com/ads/",
            "/px?t=",
        ] {
            let rules = rules(&format!("||x.example^\n{line}"));
            assert_eq!(rules.len(), 2, "{line}");
        }
    }

    #[test]
    fn a_pattern_webkit_cannot_read_is_dropped() {
        // One of these would make WebKit refuse the whole chunk.
        assert!(rules("||münchen.example^\nsite.example##.a\u{2028}.b").is_empty());
        // In a selector it is fine.
        assert_eq!(rules("a.example##[title=\"Größe\"]").len(), 1);
    }

    /// The matcher behind `too_broad` agrees with the regex we hand WebKit
    /// on what the parts of a pattern mean.
    #[test]
    fn pattern_matching() {
        let hit = |p, u| matches(p, u);
        assert!(hit("||example.com^", "https://example.com/"));
        assert!(hit("||example.com^", "http://a.b.example.com:80/"));
        assert!(!hit("||example.com^", "https://notexample.com/"));
        assert!(!hit("||example.com^", "https://example.com.evil.org/"));
        assert!(!hit("||example.com^", "https://a.org/example.com/"));
        assert!(hit("||example.com/a*c|", "https://example.com/abcbc"));
        assert!(!hit("||example.com/a*c|", "https://example.com/abcd"));
        assert!(hit("|https://", "https://a.org/"));
        assert!(!hit("|a.org", "https://a.org/"));
        assert!(hit("a.org/|", "https://a.org/"));
        assert!(hit("a*b*c", "xxaxxbxxbxxcxx"));
        assert!(!hit("a*b*c^", "xxaxxbxxc"));
        // No exponential blow-up.
        let long = "a".repeat(5000);
        assert!(!hit(&"a*".repeat(200).replace("a*a*", "a*b*"), &long));
    }

    /// Whatever is in a list: no panic, valid JSON, the three known actions,
    /// a pattern WebKit can read in every rule.
    #[test]
    fn garbage_in_sound_rules_out() {
        let pieces = [
            "||",
            "|",
            "@@",
            "$",
            "*",
            "^",
            "/",
            "##",
            "#@#",
            "#?#",
            ",",
            "~",
            "=",
            "domain=",
            "script",
            "third-party",
            "match-case",
            ".",
            "ads",
            "example.com",
            "com",
            "\"",
            "\\",
            "'",
            "[",
            "]",
            "(",
            ")",
            ":not(",
            ":nth-child(",
            ":",
            ">",
            " ",
            "+",
            "é",
            "\u{1}",
            "\r",
            "\t",
            "\u{2028}",
            "😀",
            "-",
            "_",
            "a",
            "#",
            "!",
            "\u{feff}",
            "|~",
            "http",
        ];
        // A small fixed-seed generator: the same lines every run.
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let mut text = String::new();
        for _ in 0..60_000 {
            for _ in 0..=next(9) {
                text.push_str(pieces[next(pieces.len())]);
            }
            text.push('\n');
        }
        for hosts in [false, true] {
            let mut c = Converter::new();
            // (Far more exceptions than a real list has.)
            c.chunk = 100_000;
            c.add("ads", hosts, text.as_bytes()).unwrap();
            let converted = c.finish("2026-08-20", Vec::new()).unwrap();
            assert!(converted.meta.rules > if hosts { 0 } else { 1000 });
            for i in 0..converted.chunks.len() {
                let mut json = Vec::new();
                converted.write_chunk(i, &mut json).unwrap();
                let rules: Vec<serde_json::Value> = serde_json::from_slice(&json).unwrap();
                assert_eq!(rules.len(), converted.meta.chunks[i].rules);
                for r in rules {
                    let filter = r["trigger"]["url-filter"].as_str().unwrap();
                    assert!(filter.is_ascii() && !filter.is_empty(), "{r}");
                    let action = r["action"]["type"].as_str().unwrap();
                    let known = ["block", "css-display-none", "ignore-previous-rules"];
                    assert!(known.contains(&action), "{r}");
                    let everything = [".*", "^", "^.*", "http", "\\/", "\\/\\/"].contains(&filter);
                    let limited =
                        action == "css-display-none" || r["trigger"]["if-domain"].is_array();
                    assert!(!everything || limited, "{r}");
                }
            }
        }
    }
}
