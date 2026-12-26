//! The block lists' rules (`blocklist`: WebKit's content-blocker JSON) for a
//! system without WebKit: what `WKContentRuleList` does inside its network
//! process is done here for every request WebView2 asks about
//! (`requests.rs`), so it has to be quick: a few microseconds for one.
//!
//! The meaning is WebKit's. In a list the rules are gone through from the
//! last to the first until one says `ignore-previous-rules`; so of the rules
//! that fit, the last one decides. Lists don't excuse each other.
//!
//! The filters `tools/blocklist` and `blocklist::convert` write are a small
//! part of what WebKit takes: a host prefix or `^`, then text, `.*`, "a
//! character that ends a word" and `$`. They are kept in that form, and
//! found by the host they name (most of them) or by four characters that
//! have to be in the address.

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use serde::Deserialize;

// ---- what a request is ------------------------------------------------------------

pub mod kind {
    pub const DOCUMENT: u16 = 1;
    pub const SCRIPT: u16 = 1 << 1;
    pub const IMAGE: u16 = 1 << 2;
    pub const STYLE: u16 = 1 << 3;
    pub const FONT: u16 = 1 << 4;
    pub const MEDIA: u16 = 1 << 5;
    pub const RAW: u16 = 1 << 6;
    pub const PING: u16 = 1 << 7;
    pub const OTHER: u16 = 1 << 8;
    pub const POPUP: u16 = 1 << 9;
    pub const ALL: u16 = u16::MAX;
}

/// A request, looked at once for all lists.
pub struct Request {
    url: String,
    lower: String,
    /// Every ending of the host at a dot, and the whole: (where, hash).
    hosts: Vec<(usize, u64)>,
    /// The same of the page's host, hash only; the first is the whole.
    page: Vec<u64>,
    third: bool,
    kind: u16,
}

impl Request {
    /// `page`: the host of the page (tab) it is for.
    pub fn new(url: &str, page: &str, kind: u16) -> Option<Request> {
        let lower = url.to_ascii_lowercase();
        let start = lower.find("://")? + 3;
        if !matches!(&lower[..start], "http://" | "https://" | "ws://" | "wss://") {
            return None;
        }
        let rest = &lower[start..];
        let end = start + rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let start = lower[start..end]
            .rfind('@')
            .map_or(start, |i| start + i + 1);
        let name = &lower[start..end];
        // (Not the last colon of an IPv6 address.)
        let end = match name.rfind(':') {
            Some(i) if !name.ends_with(']') => start + i,
            _ => end,
        };
        let host = &lower[start..end];
        if host.is_empty() {
            return None;
        }
        let page = page.to_ascii_lowercase();
        let third = crate::webapp::scope::site_of(host) != crate::webapp::scope::site_of(&page);
        Some(Request {
            hosts: endings(host).map(|(i, h)| (start + i, h)).collect(),
            page: endings(&page).map(|(_, h)| h).collect(),
            url: url.to_string(),
            third,
            kind,
            lower,
        })
    }
}

/// `a.b.c` → itself, `b.c` and `c`, each with where it starts.
fn endings(host: &str) -> impl Iterator<Item = (usize, u64)> + '_ {
    let dots = host.bytes().enumerate().filter(|(_, b)| *b == b'.');
    std::iter::once(0)
        .chain(dots.map(|(i, _)| i + 1))
        .filter(|i| *i < host.len())
        .map(|i| (i, hash(&host.as_bytes()[i..])))
}

fn hash(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in bytes {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// The keys are hashes already.
#[derive(Default)]
struct Same(u64);

impl Hasher for Same {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        self.0 = hash(bytes);
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = n;
    }
    fn write_u32(&mut self, n: u32) {
        self.0 = u64::from(n).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

type Map<K, V> = HashMap<K, V, BuildHasherDefault<Same>>;

// ---- filters ----------------------------------------------------------------------

/// In a pattern: any number of characters,
const ANY: u8 = 1;
/// and one that isn't part of a word.
const BREAK: u8 = 2;

const HOST: &str = r"^https?://([^/]+\.)?";
const BREAK_CLASS: &str = "[^a-zA-Z0-9_.%-]";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Anchor {
    /// Anywhere.
    None,
    Start,
    /// Where a part of the host name starts.
    Host,
}

#[derive(Debug, PartialEq, Eq)]
struct Pattern {
    anchor: Anchor,
    /// Up to the end of the address.
    end: bool,
    text: Vec<u8>,
}

/// A `url-filter`; `None` for one that isn't of the kind described above.
fn parse(filter: &str) -> Option<Pattern> {
    let (anchor, mut rest) = if let Some(rest) = filter.strip_prefix(HOST) {
        (Anchor::Host, rest)
    } else if let Some(rest) = filter.strip_prefix('^') {
        (Anchor::Start, rest)
    } else {
        (Anchor::None, filter)
    };
    let mut text = Vec::with_capacity(rest.len());
    let mut end = false;
    while let Some(c) = rest.chars().next() {
        if let Some(r) = rest.strip_prefix(".*") {
            if text.last() != Some(&ANY) {
                text.push(ANY);
            }
            rest = r;
        } else if let Some(r) = rest.strip_prefix(BREAK_CLASS) {
            text.push(BREAK);
            rest = r;
        } else if rest == "$" {
            end = true;
            rest = "";
        } else if let Some(r) = rest.strip_prefix('\\') {
            let c = r.chars().next().filter(|c| c.is_ascii_punctuation())?;
            text.push(c as u8);
            rest = &r[1..];
        } else if c.is_ascii()
            && !matches!(
                c,
                '.' | '[' | ']' | '(' | ')' | '*' | '+' | '?' | '|' | '{' | '}' | '^' | '$'
            )
        {
            text.push(c as u8);
            rest = &rest[1..];
        } else {
            return None;
        }
    }
    if anchor == Anchor::None && text.first() == Some(&ANY) {
        text.remove(0);
    }
    Some(Pattern { anchor, end, text })
}

fn is_break(b: u8) -> bool {
    !(b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'%' | b'-'))
}

/// Does `pattern` fit `url` from `at` on (`end`: to its end)?
fn fits(pattern: &[u8], end: bool, url: &[u8], at: usize) -> bool {
    let (mut p, mut u) = (0, at);
    // The last `ANY`, and where the text after it was tried.
    let mut star: Option<(usize, usize)> = None;
    loop {
        if p == pattern.len() {
            if !end || u == url.len() {
                return true;
            }
        } else if pattern[p] == ANY {
            star = Some((p + 1, u));
            p += 1;
            continue;
        } else if u < url.len()
            && (pattern[p] == url[u] || (pattern[p] == BREAK && is_break(url[u])))
        {
            p += 1;
            u += 1;
            continue;
        }
        match &mut star {
            Some((after, from)) if *from < url.len() => {
                *from += 1;
                (p, u) = (*after, *from);
            }
            _ => return false,
        }
    }
}

// ---- rules ------------------------------------------------------------------------

#[derive(Deserialize)]
struct RawRule<'a> {
    #[serde(borrow)]
    trigger: RawTrigger<'a>,
    #[serde(borrow)]
    action: RawAction<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct RawTrigger<'a> {
    #[serde(borrow)]
    url_filter: Cow<'a, str>,
    #[serde(default)]
    url_filter_is_case_sensitive: bool,
    #[serde(default, borrow)]
    resource_type: Vec<Cow<'a, str>>,
    #[serde(default, borrow)]
    load_type: Vec<Cow<'a, str>>,
    #[serde(default, borrow)]
    if_domain: Vec<Cow<'a, str>>,
    #[serde(default, borrow)]
    unless_domain: Vec<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct RawAction<'a> {
    #[serde(borrow, rename = "type")]
    what: Cow<'a, str>,
    #[serde(default, borrow)]
    selector: Cow<'a, str>,
}

const NOWHERE: u32 = u32::MAX;

/// One that blocks or excuses.
struct Rule {
    /// Its place in the list.
    order: u32,
    text: (u32, u16),
    kinds: u16,
    /// Into `List::domains`.
    domains: u32,
    flags: u8,
}

const EXCUSES: u8 = 1;
const AT_START: u8 = 2;
const AT_HOST: u8 = 4;
const TO_END: u8 = 8;
const EXACT_CASE: u8 = 16;
const ONLY_FIRST: u8 = 32;
const ONLY_THIRD: u8 = 64;

/// Hashes of host names.
struct Domains {
    /// Not on these, rather than only on these.
    unless: bool,
    /// These and everything below them.
    all: Vec<u64>,
    /// These alone.
    exact: Vec<u64>,
}

impl Domains {
    fn allow(&self, page: &[u64]) -> bool {
        let on = page.iter().any(|h| self.all.contains(h))
            || page.first().is_some_and(|h| self.exact.contains(h));
        on != self.unless
    }
}

/// A rule that hides what a selector finds.
struct Hide {
    order: u32,
    selector: Box<str>,
    domains: u32,
}

/// The rules of one list.
pub struct List {
    pub category: String,
    rules: Vec<Rule>,
    text: Vec<u8>,
    domains: Vec<Domains>,
    /// By the host their filter starts with.
    by_host: Map<u64, Vec<u32>>,
    /// By four characters of their filter.
    by_text: Map<u32, Vec<u32>>,
    /// By neither: always looked at.
    rest: Vec<u32>,
    hide: Vec<Hide>,
    /// Hiding rules of one site, by host.
    hide_at: Map<u64, Vec<u32>>,
    /// For every site: by the class (`.x`) or id (`#x`) the selector is,
    hide_simple: HashMap<Box<str>, u32>,
    /// and those that are more than that.
    hide_other: Vec<u32>,
    /// Rules that couldn't be read.
    pub skipped: usize,
}

/// Four characters as a number.
fn gram(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// In nearly every address.
const COMMON: [&[u8; 4]; 7] = [
    b"http", b"ttps", b"tps:", b"ps:/", b"s://", b"://w", b"www.",
];

fn kinds_of(names: &[Cow<str>]) -> Option<u16> {
    if names.is_empty() {
        return Some(kind::ALL);
    }
    names.iter().try_fold(0, |all, name| {
        Some(
            all | match &**name {
                "document" => kind::DOCUMENT,
                "script" => kind::SCRIPT,
                "image" | "svg-document" => kind::IMAGE,
                "style-sheet" => kind::STYLE,
                "font" => kind::FONT,
                "media" => kind::MEDIA,
                "raw" | "fetch" | "websocket" => kind::RAW,
                "ping" => kind::PING,
                "other" => kind::OTHER,
                "popup" => kind::POPUP,
                _ => return None,
            },
        )
    })
}

impl List {
    /// From a chunk of a rules file.
    pub fn read(category: &str, json: &str) -> Result<List, String> {
        let raw: Vec<RawRule> = serde_json::from_str(json).map_err(|e| e.to_string())?;
        let mut list = List {
            category: category.to_string(),
            rules: Vec::new(),
            text: Vec::new(),
            domains: Vec::new(),
            by_host: Map::default(),
            by_text: Map::default(),
            rest: Vec::new(),
            hide: Vec::new(),
            hide_at: Map::default(),
            hide_simple: HashMap::new(),
            hide_other: Vec::new(),
            skipped: 0,
        };
        for (order, rule) in raw.into_iter().enumerate() {
            if list.add(order as u32, rule).is_none() {
                list.skipped += 1;
            }
        }
        list.text.shrink_to_fit();
        list.rules.shrink_to_fit();
        list.hide.shrink_to_fit();
        Ok(list)
    }

    fn add(&mut self, order: u32, rule: RawRule) -> Option<()> {
        let t = &rule.trigger;
        let domains = self.domains_of(t);
        match &*rule.action.what {
            "css-display-none" => {
                if t.url_filter != ".*" || rule.action.selector.is_empty() {
                    return None;
                }
                self.add_hide(
                    order,
                    &rule.action.selector,
                    domains,
                    !t.if_domain.is_empty(),
                );
                return Some(());
            }
            "block" | "ignore-previous-rules" => {}
            _ => return None,
        }
        let kinds = kinds_of(&t.resource_type)?;
        let mut p = parse(&t.url_filter)?;
        if !t.url_filter_is_case_sensitive {
            p.text.make_ascii_lowercase();
        }
        let mut flags = 0;
        for (on, flag) in [
            (rule.action.what != "block", EXCUSES),
            (p.anchor == Anchor::Start, AT_START),
            (p.anchor == Anchor::Host, AT_HOST),
            (p.end, TO_END),
            (t.url_filter_is_case_sensitive, EXACT_CASE),
            (t.load_type.iter().any(|l| l == "first-party"), ONLY_FIRST),
            (t.load_type.iter().any(|l| l == "third-party"), ONLY_THIRD),
        ] {
            if on {
                flags |= flag;
            }
        }
        if flags & (ONLY_FIRST | ONLY_THIRD) == ONLY_FIRST | ONLY_THIRD {
            flags &= !(ONLY_FIRST | ONLY_THIRD);
        }
        let id = self.rules.len() as u32;
        self.index(id, &p, t.url_filter_is_case_sensitive);
        let at = self.text.len() as u32;
        self.text.extend(&p.text);
        self.rules.push(Rule {
            order,
            text: (at, u16::try_from(p.text.len()).ok()?),
            kinds,
            domains,
            flags,
        });
        Some(())
    }

    fn domains_of(&mut self, t: &RawTrigger) -> u32 {
        let (names, unless) = match (t.if_domain.is_empty(), t.unless_domain.is_empty()) {
            (true, true) => return NOWHERE,
            (false, _) => (&t.if_domain, false),
            (true, false) => (&t.unless_domain, true),
        };
        let mut d = Domains {
            unless,
            all: Vec::new(),
            exact: Vec::new(),
        };
        for name in names {
            match name.strip_prefix('*') {
                Some(n) => d.all.push(hash(n.trim_start_matches('.').as_bytes())),
                None => d.exact.push(hash(name.as_bytes())),
            }
        }
        self.domains.push(d);
        self.domains.len() as u32 - 1
    }

    fn index(&mut self, id: u32, p: &Pattern, exact_case: bool) {
        if p.anchor == Anchor::Host {
            let host = p
                .text
                .iter()
                .position(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')));
            // (Without an end the name may go on: `ads.` fits `ads.x.org`.)
            let ends = host.filter(|i| matches!(p.text[*i], BREAK | b'/' | b':') && *i > 0);
            if let Some(i) = ends {
                self.by_host.entry(hash(&p.text[..i])).or_default().push(id);
                return;
            }
        }
        // (Addresses are looked up in lower case.)
        let text = if exact_case {
            p.text.to_ascii_lowercase()
        } else {
            p.text.clone()
        };
        let best = text
            .windows(4)
            .filter(|w| w.iter().all(|b| *b > BREAK) && !COMMON.iter().any(|c| *w == *c))
            .min_by_key(|w| self.by_text.get(&gram(w)).map_or(0, Vec::len));
        match best {
            Some(w) => self.by_text.entry(gram(w)).or_default().push(id),
            None => self.rest.push(id),
        }
    }

    fn add_hide(&mut self, order: u32, selector: &str, domains: u32, at_sites: bool) {
        let id = self.hide.len() as u32;
        self.hide.push(Hide {
            order,
            selector: selector.into(),
            domains,
        });
        if at_sites {
            let d = &self.domains[domains as usize];
            for h in d.all.iter().chain(&d.exact) {
                self.hide_at.entry(*h).or_default().push(id);
            }
            return;
        }
        // One with several selectors is several to look up.
        let simple = |s: &str| {
            let s = s.trim();
            let name = s.strip_prefix(['.', '#'])?;
            let plain =
                |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_') || !c.is_ascii();
            (!name.is_empty() && name.chars().all(plain)).then(|| Box::<str>::from(s))
        };
        let all: Option<Vec<_>> = selector.split(',').map(simple).collect();
        match all {
            // (The same twice: rare, and then the first will do.)
            Some(names) => {
                for n in names {
                    self.hide_simple.entry(n).or_insert(id);
                }
            }
            None => self.hide_other.push(id),
        }
    }

    fn rule_fits(&self, rule: &Rule, r: &Request) -> bool {
        if rule.kinds & r.kind == 0
            || (rule.flags & ONLY_THIRD != 0 && !r.third)
            || (rule.flags & ONLY_FIRST != 0 && r.third)
        {
            return false;
        }
        if rule.domains != NOWHERE && !self.domains[rule.domains as usize].allow(&r.page) {
            return false;
        }
        let (at, len) = rule.text;
        let text = &self.text[at as usize..at as usize + usize::from(len)];
        let url = if rule.flags & EXACT_CASE != 0 {
            r.url.as_bytes()
        } else {
            r.lower.as_bytes()
        };
        let end = rule.flags & TO_END != 0;
        if rule.flags & AT_HOST != 0 {
            r.hosts.iter().any(|(i, _)| fits(text, end, url, *i))
        } else if rule.flags & AT_START != 0 {
            fits(text, end, url, 0)
        } else {
            let first = text.first().copied();
            (0..=url.len()).any(|i| {
                let may = first.is_none_or(|f| f <= BREAK || url.get(i) == Some(&f));
                may && fits(text, end, url, i)
            })
        }
    }

    /// The last rule that fits: (its place, does it excuse?).
    fn last(&self, r: &Request) -> Option<(u32, bool)> {
        let mut best: Option<&Rule> = None;
        let mut try_all = |ids: &[u32]| {
            for id in ids {
                let rule = &self.rules[*id as usize];
                if best.is_none_or(|b| rule.order > b.order) && self.rule_fits(rule, r) {
                    best = Some(rule);
                }
            }
        };
        for (_, h) in &r.hosts {
            if let Some(ids) = self.by_host.get(h) {
                try_all(ids);
            }
        }
        if !self.by_text.is_empty() {
            for w in r.lower.as_bytes().windows(4) {
                if let Some(ids) = self.by_text.get(&gram(w)) {
                    try_all(ids);
                }
            }
        }
        try_all(&self.rest);
        best.map(|b| (b.order, b.flags & EXCUSES != 0))
    }

    /// Is this request blocked?
    pub fn blocks(&self, r: &Request) -> bool {
        self.last(r).is_some_and(|(_, excused)| !excused)
    }

    /// The first hiding rule that still counts on this page: the place of
    /// the last rule that excuses it.
    fn hides_from(&self, page: &Request) -> u32 {
        // (Only excuses matter here, not the last rule of any kind.)
        let excuses = |ids: &[u32]| {
            ids.iter()
                .map(|id| &self.rules[*id as usize])
                .filter(|r| r.flags & EXCUSES != 0 && self.rule_fits(r, page))
                .map(|r| r.order + 1)
                .max()
                .unwrap_or(0)
        };
        let hosts = page.hosts.iter().filter_map(|(_, h)| self.by_host.get(h));
        let texts = page.lower.as_bytes().windows(4);
        let texts = texts.filter_map(|w| self.by_text.get(&gram(w)));
        hosts
            .chain(texts)
            .chain([&self.rest])
            .map(|ids| excuses(ids))
            .max()
            .unwrap_or(0)
    }

    /// The selectors to hide on this page whatever is in it.
    pub fn hide_on<'a>(&'a self, page: &Request, into: &mut Vec<&'a str>) {
        if self.hide.is_empty() {
            return;
        }
        let from = self.hides_from(page);
        let sites = page.page.iter().filter_map(|h| self.hide_at.get(h));
        for id in sites.flatten().chain(&self.hide_other) {
            let h = &self.hide[*id as usize];
            if h.order >= from && self.hide_fits(h, page) {
                into.push(&h.selector);
            }
        }
    }

    /// Those of the names (`.class`, `#id`) in the page that are to be
    /// hidden on it.
    pub fn hide_named<'a>(&'a self, page: &Request, names: &[String], into: &mut Vec<&'a str>) {
        if self.hide_simple.is_empty() {
            return;
        }
        let mut from = None;
        for name in names {
            let Some((name, id)) = self.hide_simple.get_key_value(name.as_str()) else {
                continue;
            };
            let h = &self.hide[*id as usize];
            let from = *from.get_or_insert_with(|| self.hides_from(page));
            if h.order >= from && self.hide_fits(h, page) {
                into.push(name);
            }
        }
    }

    fn hide_fits(&self, h: &Hide, page: &Request) -> bool {
        h.domains == NOWHERE || self.domains[h.domains as usize].allow(&page.page)
    }

    pub fn len(&self) -> usize {
        self.rules.len() + self.hide.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(rules: serde_json::Value) -> List {
        let l = List::read("ads", &rules.to_string()).unwrap();
        assert_eq!(l.skipped, 0);
        l
    }

    fn blocked(l: &List, url: &str, page: &str, kind: u16) -> bool {
        l.blocks(&Request::new(url, page, kind).unwrap())
    }

    #[test]
    fn filters_are_read() {
        let p = parse(r"^https?://([^/]+\.)?ads\.example\.com[^a-zA-Z0-9_.%-]").unwrap();
        assert_eq!(p.anchor, Anchor::Host);
        assert_eq!(p.text, b"ads.example.com\x02");
        let p = parse(r"/banner\.gif\?.*size=$").unwrap();
        assert_eq!((p.anchor, p.end), (Anchor::None, true));
        assert_eq!(p.text, b"/banner.gif?\x01size=");
        assert_eq!(parse(r"^https://x").unwrap().anchor, Anchor::Start);
        // Not of the kind the lists are made of: left out, never guessed.
        for odd in ["a|b", "(x)", "x+", "a?", "[abc]", "a.b"] {
            assert_eq!(parse(odd), None, "{odd}");
        }
    }

    #[test]
    fn hosts_match_at_a_dot() {
        let l = list(serde_json::json!([{
            "trigger": { "url-filter": r"^https?://([^/]+\.)?ads\.com[^a-zA-Z0-9_.%-]" },
            "action": { "type": "block" }
        }]));
        let b = |u: &str| blocked(&l, u, "site.org", kind::SCRIPT);
        assert!(b("https://ads.com/x.js"));
        assert!(b("http://cdn.ads.com:8080/x.js"));
        assert!(b("https://CDN.Ads.com/"));
        assert!(!b("https://loads.com/x.js"));
        assert!(!b("https://ads.com.evil.org/x.js"));
        assert!(!b("https://site.org/?u=https://ads.com/"));
        assert!(!b("https://ads.com@site.org/"), "a login, not a host");
    }

    #[test]
    fn the_last_rule_that_fits_decides() {
        let l = list(serde_json::json!([
            { "trigger": { "url-filter": "/track/" }, "action": { "type": "block" } },
            { "trigger": { "url-filter": r"/track/ok\.js" }, "action": { "type": "ignore-previous-rules" } },
            { "trigger": { "url-filter": r"/track/ok\.js", "if-domain": ["*strict.org"] },
              "action": { "type": "block" } },
        ]));
        let b = |u: &str, page: &str| blocked(&l, u, page, kind::SCRIPT);
        assert!(b("https://a.com/track/x.js", "b.org"));
        assert!(!b("https://a.com/track/ok.js", "b.org"));
        assert!(b("https://a.com/track/ok.js", "www.strict.org"));
        assert!(!b("https://a.com/track/ok.js", "notstrict.org"));
    }

    #[test]
    fn kinds_parties_and_sites() {
        let l = list(serde_json::json!([
            { "trigger": { "url-filter": "/a-thing", "resource-type": ["script", "image"] },
              "action": { "type": "block" } },
            { "trigger": { "url-filter": "/b-thing", "load-type": ["third-party"] },
              "action": { "type": "block" } },
            { "trigger": { "url-filter": "/c-thing", "unless-domain": ["*good.org"] },
              "action": { "type": "block" } },
            { "trigger": { "url-filter": "/D-Thing", "url-filter-is-case-sensitive": true },
              "action": { "type": "block" } },
        ]));
        assert!(blocked(&l, "https://x.org/a-thing", "x.org", kind::IMAGE));
        assert!(!blocked(&l, "https://x.org/a-thing", "x.org", kind::RAW));
        assert!(blocked(&l, "https://x.org/b-thing", "y.org", kind::RAW));
        assert!(!blocked(
            &l,
            "https://cdn.x.org/b-thing",
            "www.x.org",
            kind::RAW
        ));
        assert!(blocked(&l, "https://x.org/c-thing", "bad.org", kind::RAW));
        assert!(!blocked(
            &l,
            "https://x.org/c-thing",
            "a.good.org",
            kind::RAW
        ));
        assert!(blocked(&l, "https://x.org/D-Thing", "x.org", kind::RAW));
        assert!(!blocked(&l, "https://x.org/d-thing", "x.org", kind::RAW));
    }

    #[test]
    fn text_with_gaps() {
        for (pattern, end, url, want) in [
            (&b"a\x01c"[..], false, "abbbc", true),
            (b"a\x01c", true, "abcbc", true),
            (b"a\x01c", true, "abcb", false),
            (b"a\x02", false, "a/", true),
            (b"a\x02", false, "a", false),
            (b"a\x01b\x01c", false, "axxbxxc", true),
            (b"a\x01b\x01c", false, "axxcxxb", false),
            (b"", false, "x", true),
        ] {
            assert_eq!(fits(pattern, end, url.as_bytes(), 0), want, "{url}");
        }
    }

    #[test]
    fn what_is_hidden() {
        let l = list(serde_json::json!([
            { "trigger": { "url-filter": ".*" },
              "action": { "type": "css-display-none", "selector": ".ad-box" } },
            { "trigger": { "url-filter": ".*", "unless-domain": ["*fine.org"] },
              "action": { "type": "css-display-none", "selector": "#ad" } },
            { "trigger": { "url-filter": ".*" },
              "action": { "type": "css-display-none", "selector": "div[data-ad]" } },
            { "trigger": { "url-filter": r"^https?://([^/]+\.)?plain\.org[^a-zA-Z0-9_.%-]",
                           "resource-type": ["document"] },
              "action": { "type": "ignore-previous-rules" } },
            { "trigger": { "url-filter": ".*", "if-domain": ["*plain.org"] },
              "action": { "type": "css-display-none", "selector": ".promo" } },
        ]));
        let see = |host: &str, names: &[&str]| {
            let page = Request::new(&format!("https://{host}/"), host, kind::DOCUMENT).unwrap();
            let names: Vec<String> = names.iter().map(|s| s.to_string()).collect();
            let mut out = Vec::new();
            l.hide_on(&page, &mut out);
            l.hide_named(&page, &names, &mut out);
            out
        };
        assert_eq!(
            see("a.org", &[".ad-box", "#ad", ".x"]),
            ["div[data-ad]", ".ad-box", "#ad"]
        );
        assert_eq!(see("www.fine.org", &["#ad"]), ["div[data-ad]"]);
        assert_eq!(see("plain.org", &[".ad-box"]), [".promo"]);
    }

    /// All rules of this build are understood, and a request is judged fast
    /// enough not to be noticed.
    #[test]
    fn the_real_lists() {
        let set = crate::blocklist::RuleSet::embedded();
        let lists: Vec<List> = set
            .chunks()
            .iter()
            .zip(&set.categories)
            .map(|(json, category)| List::read(category, json).unwrap())
            .collect();
        for l in &lists {
            assert_eq!(l.skipped, 0, "{}", l.category);
            assert!(l.len() > 1000);
            assert!(l.rest.len() < 200, "{}: {}", l.category, l.rest.len());
        }
        let judged = |url: &str, page: &str, k: u16| {
            let r = Request::new(url, page, k).unwrap();
            lists.iter().any(|l| l.blocks(&r))
        };
        assert!(judged(
            "https://securepubads.g.doubleclick.net/tag/js/gpt.js",
            "www.example.org",
            kind::SCRIPT
        ));
        assert!(judged(
            "https://www.google-analytics.com/analytics.js",
            "www.example.org",
            kind::SCRIPT
        ));
        for (url, page) in [
            ("https://www.wikipedia.org/", "www.wikipedia.org"),
            ("https://github.com/tauri-apps/tauri", "github.com"),
            ("https://www.youtube.com/watch?v=x", "www.youtube.com"),
        ] {
            assert!(!judged(url, page, kind::DOCUMENT), "{url}");
        }
        let url = "https://cdn.some-site.example/assets/js/vendor/app.3f2a91.min.js?version=20260101&lang=en-US&theme=dark";
        let start = std::time::Instant::now();
        let n = 2000;
        for _ in 0..n {
            assert!(!judged(url, "www.some-site.example", kind::SCRIPT));
        }
        let each = start.elapsed() / n;
        println!("one request: {each:?}");
        assert!(each.as_micros() < 2000, "{each:?}");
    }
}
