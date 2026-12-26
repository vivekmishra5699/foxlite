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
//!
//! There are some 200,000 of them, in memory for as long as Foxlite runs: so
//! no rule has an allocation of its own. A list is a few long arrays.

use std::borrow::Cow;
use std::collections::HashMap;

use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};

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

/// Which rules to look at for a key: pairs, sorted once all are in.
///
/// The key is 32 bits of whatever is looked for. Two may share them, so what
/// is found is a rule that *may* be meant; whoever asks compares.
#[derive(Default)]
struct Index {
    pairs: Vec<(u32, u32)>,
    /// A bit for the keys there are: most of those asked for aren't.
    known: Vec<u64>,
}

/// Bits in `Index::known` (8 KB).
const KNOWN: u32 = 1 << 16;

impl Index {
    fn add(&mut self, key: u32, id: u32) {
        self.pairs.push((key, id));
    }

    fn bit(key: u32) -> (usize, u64) {
        let bit = key.wrapping_mul(0x9e37_79b1) >> (32 - KNOWN.ilog2());
        ((bit / 64) as usize, 1 << (bit % 64))
    }

    fn finish(&mut self) {
        self.pairs.sort_unstable();
        self.pairs.dedup();
        self.pairs.shrink_to_fit();
        if self.pairs.is_empty() {
            return;
        }
        self.known = vec![0; KNOWN as usize / 64];
        for (key, _) in &self.pairs {
            let (at, bit) = Self::bit(*key);
            self.known[at] |= bit;
        }
    }

    fn get(&self, key: u32) -> impl Iterator<Item = u32> + '_ {
        let (at, bit) = Self::bit(key);
        let from = match self.known.get(at) {
            Some(known) if known & bit != 0 => self.pairs.partition_point(|(k, _)| *k < key),
            _ => self.pairs.len(),
        };
        let found = self.pairs[from..].iter();
        found.take_while(move |(k, _)| *k == key).map(|(_, id)| *id)
    }
}

/// A hash as the key of an `Index`.
fn short(hash: u64) -> u32 {
    (hash ^ (hash >> 32)) as u32
}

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
    /// Its pattern in `List::text`: where, how long.
    at: u32,
    len: u16,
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

/// Host names, as hashes in `List::hosts`: from `at` on those that stand for
/// everything below them, too; from `exact` to `end` those that don't.
#[derive(Clone, Copy)]
struct Domains {
    at: u32,
    exact: u32,
    end: u32,
    /// Not on these, rather than only on these.
    unless: bool,
}

/// A rule that hides what a selector finds.
struct Hide {
    order: u32,
    /// In `List::selectors`: where, how long.
    at: u32,
    len: u32,
    domains: u32,
}

/// The rules of one list.
#[derive(Default)]
pub struct List {
    pub category: String,
    rules: Vec<Rule>,
    text: Vec<u8>,
    domains: Vec<Domains>,
    hosts: Vec<u64>,
    /// By the host their filter starts with.
    by_host: Index,
    /// By four characters of their filter.
    by_text: Index,
    /// By neither: always looked at.
    rest: Vec<u32>,
    hide: Vec<Hide>,
    selectors: String,
    /// Hiding rules of one site, by host.
    hide_at: Index,
    /// For every site: by the class (`.x`) or id (`#x`) the selector is,
    hide_simple: Index,
    /// and those that are more than that.
    hide_other: Vec<u32>,
    /// Rules that couldn't be read.
    pub skipped: usize,
}

/// What is only needed while a list is read.
#[derive(Default)]
struct Reading {
    list: List,
    /// How many rules `by_text` has for these four characters.
    grams: HashMap<u32, u32>,
    /// The sets of hosts so far: a site's rules share one.
    sets: HashMap<(bool, Vec<u64>, Vec<u64>), u32>,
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
        let mut from = serde_json::Deserializer::from_str(json);
        let mut list = from
            .deserialize_seq(Reading::default())
            .and_then(|list| from.end().map(|()| list))
            .map_err(|e| e.to_string())?;
        list.category = category.to_string();
        Ok(list)
    }
}

/// Rule by rule: all of them at once would take many times the room of the
/// list they become.
impl<'a> Visitor<'a> for Reading {
    type Value = List;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a list of rules")
    }

    fn visit_seq<A: SeqAccess<'a>>(mut self, mut rules: A) -> Result<List, A::Error> {
        let mut order = 0;
        while let Some(rule) = rules.next_element::<RawRule>()? {
            if self.add(order, rule).is_none() {
                self.list.skipped += 1;
            }
            order += 1;
        }
        let mut l = self.list;
        for index in [
            &mut l.by_host,
            &mut l.by_text,
            &mut l.hide_at,
            &mut l.hide_simple,
        ] {
            index.finish();
        }
        l.rules.shrink_to_fit();
        l.text.shrink_to_fit();
        l.domains.shrink_to_fit();
        l.hosts.shrink_to_fit();
        l.hide.shrink_to_fit();
        l.selectors.shrink_to_fit();
        l.hide_other.shrink_to_fit();
        Ok(l)
    }
}

impl Reading {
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
        let len = u16::try_from(p.text.len()).ok()?;
        self.index(&p, t.url_filter_is_case_sensitive);
        let at = self.list.text.len() as u32;
        self.list.text.extend(&p.text);
        self.list.rules.push(Rule {
            order,
            at,
            len,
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
        let (mut all, mut exact) = (Vec::new(), Vec::new());
        for name in names {
            match name.strip_prefix('*') {
                Some(n) => all.push(hash(n.trim_start_matches('.').as_bytes())),
                None => exact.push(hash(name.as_bytes())),
            }
        }
        let l = &mut self.list;
        *self
            .sets
            .entry((unless, all, exact))
            .or_insert_with_key(|(_, all, exact)| {
                let at = l.hosts.len() as u32;
                l.hosts.extend(all);
                let middle = l.hosts.len() as u32;
                l.hosts.extend(exact);
                l.domains.push(Domains {
                    at,
                    exact: middle,
                    end: l.hosts.len() as u32,
                    unless,
                });
                l.domains.len() as u32 - 1
            })
    }

    /// Where to find the rule that comes next.
    fn index(&mut self, p: &Pattern, exact_case: bool) {
        let id = self.list.rules.len() as u32;
        if p.anchor == Anchor::Host {
            let host = p
                .text
                .iter()
                .position(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')));
            // (Without an end the name may go on: `ads.` fits `ads.x.org`.)
            let ends = host.filter(|i| matches!(p.text[*i], BREAK | b'/' | b':') && *i > 0);
            if let Some(i) = ends {
                self.list.by_host.add(short(hash(&p.text[..i])), id);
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
            .map(gram)
            .min_by_key(|g| self.grams.get(g).copied().unwrap_or(0));
        match best {
            Some(g) => {
                *self.grams.entry(g).or_default() += 1;
                self.list.by_text.add(g, id);
            }
            None => self.list.rest.push(id),
        }
    }

    fn add_hide(&mut self, order: u32, selector: &str, domains: u32, at_sites: bool) {
        let l = &mut self.list;
        let id = l.hide.len() as u32;
        l.hide.push(Hide {
            order,
            at: l.selectors.len() as u32,
            len: selector.len() as u32,
            domains,
        });
        l.selectors.push_str(selector);
        if at_sites {
            let d = l.domains[domains as usize];
            for h in &l.hosts[d.at as usize..d.end as usize] {
                l.hide_at.add(short(*h), id);
            }
            return;
        }
        // One with several selectors is several to look up.
        let simple = |s: &str| {
            let name = s.strip_prefix(['.', '#'])?;
            let plain =
                |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_') || !c.is_ascii();
            (!name.is_empty() && name.chars().all(plain)).then(|| short(hash(s.as_bytes())))
        };
        let all: Option<Vec<_>> = parts_of(selector).map(simple).collect();
        match all {
            Some(names) => {
                for n in names {
                    l.hide_simple.add(n, id);
                }
            }
            None => l.hide_other.push(id),
        }
    }
}

/// The selectors in one with commas.
fn parts_of(selector: &str) -> impl Iterator<Item = &str> {
    selector.split(',').map(str::trim)
}

impl List {
    /// Do rules for these domains count on a page there?
    fn allows(&self, domains: u32, page: &[u64]) -> bool {
        if domains == NOWHERE {
            return true;
        }
        let d = self.domains[domains as usize];
        let all = &self.hosts[d.at as usize..d.exact as usize];
        let exact = &self.hosts[d.exact as usize..d.end as usize];
        let on =
            page.iter().any(|h| all.contains(h)) || page.first().is_some_and(|h| exact.contains(h));
        on != d.unless
    }

    fn rule_fits(&self, rule: &Rule, r: &Request) -> bool {
        if rule.kinds & r.kind == 0
            || (rule.flags & ONLY_THIRD != 0 && !r.third)
            || (rule.flags & ONLY_FIRST != 0 && r.third)
            || !self.allows(rule.domains, &r.page)
        {
            return false;
        }
        let at = rule.at as usize;
        let text = &self.text[at..at + usize::from(rule.len)];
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

    /// Every rule that may fit (some more than once).
    fn candidates<'a>(&'a self, r: &'a Request) -> impl Iterator<Item = &'a Rule> {
        let hosts = r
            .hosts
            .iter()
            .flat_map(|(_, h)| self.by_host.get(short(*h)));
        let texts = r.lower.as_bytes().windows(4);
        let texts = texts.flat_map(|w| self.by_text.get(gram(w)));
        let ids = hosts.chain(texts).chain(self.rest.iter().copied());
        ids.map(|id| &self.rules[id as usize])
    }

    /// The last rule that fits: (its place, does it excuse?).
    fn last(&self, r: &Request) -> Option<(u32, bool)> {
        let mut best: Option<&Rule> = None;
        for rule in self.candidates(r) {
            if best.is_none_or(|b| rule.order > b.order) && self.rule_fits(rule, r) {
                best = Some(rule);
            }
        }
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
        self.candidates(page)
            .filter(|r| r.flags & EXCUSES != 0 && self.rule_fits(r, page))
            .map(|r| r.order + 1)
            .max()
            .unwrap_or(0)
    }

    fn selector(&self, h: &Hide) -> &str {
        &self.selectors[h.at as usize..(h.at + h.len) as usize]
    }

    /// The selectors to hide on this page whatever is in it.
    pub fn hide_on<'a>(&'a self, page: &Request, into: &mut Vec<&'a str>) {
        if self.hide.is_empty() {
            return;
        }
        let from = self.hides_from(page);
        let sites = page.page.iter().flat_map(|h| self.hide_at.get(short(*h)));
        for id in sites.chain(self.hide_other.iter().copied()) {
            let h = &self.hide[id as usize];
            if h.order >= from && self.allows(h.domains, &page.page) {
                into.push(self.selector(h));
            }
        }
    }

    /// Those of the names (`.class`, `#id`) in the page that are to be
    /// hidden on it.
    pub fn hide_named<'a>(&'a self, page: &Request, names: &[String], into: &mut Vec<&'a str>) {
        let mut from = None;
        for name in names {
            let rules = self.hide_simple.get(short(hash(name.as_bytes())));
            into.extend(rules.map(|id| &self.hide[id as usize]).find_map(|h| {
                let name = parts_of(self.selector(h)).find(|s| s == name)?;
                let from = *from.get_or_insert_with(|| self.hides_from(page));
                (h.order >= from && self.allows(h.domains, &page.page)).then_some(name)
            }));
        }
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
    fn an_index_finds_what_was_added() {
        let mut index = Index::default();
        assert_eq!(index.get(1).count(), 0);
        for (key, id) in [(7, 3), (0, 1), (7, 2), (u32::MAX, 5), (7, 3)] {
            index.add(key, id);
        }
        index.finish();
        let found = |key| index.get(key).collect::<Vec<_>>();
        assert_eq!(found(7), [2, 3]);
        assert_eq!(found(0), [1]);
        assert_eq!(found(u32::MAX), [5]);
        assert!((1..7).all(|key| found(key).is_empty()));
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
