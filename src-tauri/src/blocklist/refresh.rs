//! Keeping the blocklists fresh between builds: every few days, on Windows every day (and on
//! "Update now" in Settings) the lists are downloaded straight from their
//! publishers, converted (`convert.rs`), compiled by WebKit and swapped in.
//!
//! The lists are other people's files and decide what loads, so nothing
//! about the current rules changes until everything worked: every list looks
//! like a list, every category has a plausible number of rules, WebKit has
//! compiled every chunk. A list that fails is replaced by its last good
//! copy; without one the whole refresh is dropped.
//!
//! In the browser's data folder, `blocklist/`:
//! - `rules.jsonl.br` — the rules of the last refresh, in the format of the
//!   embedded ones. It gets there only after WebKit has compiled it.
//! - `state.json` — this module's bookkeeping, and which compiled lists are
//!   in use (`InUse`), for installed web apps to find.
//! - `lists/` — the last good copy of each list.
//!
//! `*.new` files are work in progress; a refresh that was cut short leaves
//! them behind and the next one overwrites them.
//!
//! Light: it rides on the housekeeping tick, runs on one short-lived
//! low-priority thread, handles one list and one chunk at a time and gives
//! its memory back at the end. Never in an installed web app, never while
//! only private tabs are open.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

#[cfg(not(windows))]
use super::convert::{Converted, Converter};
use super::fetch::{self, Reply, Validators};
#[cfg(windows)]
use super::filters::{Converted, Converter};
use super::{Meta, Origin, RuleSet, Source, CATEGORIES};
use crate::{native, store, tabs, update};

const HOUR: u64 = 60 * 60;
const DAY: u64 = 24 * HOUR;
/// Refresh this often. (On Windows there are lists that follow what YouTube
/// and others change from one day to the next.)
const EVERY: u64 = if cfg!(windows) { DAY } else { 3 * DAY };
/// Wait this long after a failure (twice as long after each further one, up
/// to two days).
const RETRY: u64 = 6 * HOUR;

/// No list is this large (the largest is 34 MB, most are under 3).
const MAX_LIST: u64 = 80 * 1024 * 1024;

/// A filter list: where it comes from and what a real one looks like.
pub struct List {
    pub(super) category: &'static str,
    name: &'static str,
    url: &'static str,
    /// Its own page, when `url` isn't one to show ("" = it is).
    home: &'static str,
    license: &'static str,
    /// A list of host names, not of Adblock Plus filters.
    pub(super) hosts: bool,
    /// Anything smaller is not the list (they are at least 3 times this).
    min_bytes: u64,
    /// No part of a build (Windows), for it comes under the GPL; a refresh
    /// that can't get it goes on without it. The filters among these are
    /// uBlock Origin's own, and only they may use the strongest scripts
    /// (`page::TRUSTED`). The hosts are for what pages ask of other sites:
    /// nobody is kept from opening one (`Converter::add_names`).
    pub(super) extra: bool,
}

/// The same lists, in the same order, as `SOURCES` in
/// `tools/blocklist/build.mjs` — but for "URLhaus malware hosts": since
/// October 2026 abuse.ch wants a personal key for that file. Most of its few
/// hundred hosts are in the malware-filter list, made from the same data —
/// and, on Windows, uBlock Origin's own.
pub const LISTS: &[List] = &[
    List {
        category: super::CATEGORY_ADS,
        name: "EasyList",
        url: "https://easylist.to/easylist/easylist.txt",
        home: "",
        license: "CC BY-SA 3.0 / GPLv3",
        hosts: false,
        min_bytes: 500_000,
        extra: false,
    },
    List {
        category: super::CATEGORY_PRIVACY,
        name: "EasyPrivacy",
        url: "https://easylist.to/easylist/easyprivacy.txt",
        home: "",
        license: "CC BY-SA 3.0 / GPLv3",
        hosts: false,
        min_bytes: 400_000,
        extra: false,
    },
    List {
        category: super::CATEGORY_PRIVACY,
        name: "Peter Lowe's list",
        url: "https://pgl.yoyo.org/adservers/serverlist.php?hostformat=adblockplus&showintro=0&mimetype=plaintext",
        home: "https://pgl.yoyo.org/adservers/",
        license: "McRae General Public License",
        hosts: false,
        min_bytes: 20_000,
        extra: false,
    },
    List {
        category: super::CATEGORY_PRIVACY,
        name: "NoCoin",
        url: "https://raw.githubusercontent.com/hoshsadiq/adblock-nocoin-list/master/nocoin.txt",
        home: "https://github.com/hoshsadiq/adblock-nocoin-list",
        license: "MIT",
        hosts: false,
        min_bytes: 4_000,
        extra: false,
    },
    List {
        category: super::CATEGORY_SECURITY,
        name: "Malicious URL Blocklist (URLhaus)",
        url: "https://malware-filter.gitlab.io/malware-filter/urlhaus-filter.txt",
        home: "",
        license: "CC0",
        hosts: true,
        min_bytes: 100_000,
        extra: false,
    },
    List {
        category: super::CATEGORY_SECURITY,
        name: "Phishing URL Blocklist (OpenPhish/PhishTank)",
        url: "https://malware-filter.gitlab.io/malware-filter/phishing-filter.txt",
        home: "",
        license: "CC0",
        hosts: true,
        min_bytes: 200_000,
        extra: false,
    },
    List {
        category: super::CATEGORY_ANNOYANCES,
        name: "EasyList Cookie List",
        url: "https://secure.fanboy.co.nz/fanboy-cookiemonster.txt",
        home: "",
        license: "CC BY-SA 3.0 / GPLv3",
        hosts: false,
        min_bytes: 200_000,
        extra: false,
    },
    #[cfg(windows)]
    ublock(
        super::CATEGORY_ADS,
        "uBlock filters",
        "https://ublockorigin.github.io/uAssets/filters/filters.min.txt",
        600_000,
    ),
    #[cfg(windows)]
    ublock(
        super::CATEGORY_ADS,
        "uBlock filters – Quick fixes",
        "https://ublockorigin.github.io/uAssets/filters/quick-fixes.min.txt",
        8_000,
    ),
    #[cfg(windows)]
    ublock(
        super::CATEGORY_ADS,
        "uBlock filters – Unbreak",
        "https://ublockorigin.github.io/uAssets/filters/unbreak.min.txt",
        50_000,
    ),
    #[cfg(windows)]
    ublock(
        super::CATEGORY_PRIVACY,
        "uBlock filters – Privacy",
        "https://ublockorigin.github.io/uAssets/filters/privacy.min.txt",
        40_000,
    ),
    #[cfg(windows)]
    ublock(
        super::CATEGORY_SECURITY,
        "uBlock filters – Badware risks",
        "https://ublockorigin.github.io/uAssets/filters/badware.min.txt",
        40_000,
    ),
    // The hosts that apps and devices report to, which the lists for web
    // pages know little of. (The "light" one is made not to break anything.)
    #[cfg(windows)]
    List {
        category: super::CATEGORY_PRIVACY,
        name: "HaGeZi's Light list",
        url: "https://cdn.jsdelivr.net/gh/hagezi/dns-blocklists@latest/wildcard/light-onlydomains.txt",
        home: "https://github.com/hagezi/dns-blocklists",
        license: "GPLv3",
        hosts: true,
        min_bytes: 600_000,
        extra: true,
    },
];

#[cfg(windows)]
const fn ublock(
    category: &'static str,
    name: &'static str,
    url: &'static str,
    min_bytes: u64,
) -> List {
    List {
        category,
        name,
        url,
        home: "https://github.com/uBlockOrigin/uAssets",
        license: "GPLv3",
        hosts: false,
        min_bytes,
        extra: true,
    }
}

impl List {
    /// File name of its copy ("Peter_Lowe_s_list"), as the build script's
    /// cache names it.
    pub(super) fn slug(&self) -> String {
        let mut slug = String::new();
        for c in self.name.chars() {
            if c.is_ascii_alphanumeric() {
                slug.push(c);
            } else if !slug.ends_with('_') {
                slug.push('_');
            }
        }
        slug
    }

    pub(super) fn source(&self) -> Source {
        Source {
            category: self.category.into(),
            name: self.name.into(),
            url: self.url.into(),
            home: self.home.into(),
            license: self.license.into(),
        }
    }
}

// ---- state.json ---------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Debug)]
#[serde(default)]
pub struct State {
    /// The lists were last brought up to date (epoch seconds; 0 = never).
    checked_at: u64,
    /// The last try began. Later than `checked_at`: it failed, or never got
    /// to an end.
    tried_at: u64,
    /// Failures in a row.
    failures: u32,
    /// Why the last try failed ("" = it didn't).
    error: String,
    /// What the last successful one had to do without ("" = nothing).
    note: String,
    /// How many lists there were then: a new version may have more.
    lists: usize,
    /// The last good copy of each list, by `List::slug`.
    copies: BTreeMap<String, Saved>,
    in_use: InUse,
}

/// A list in `lists/`.
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Debug)]
#[serde(default)]
struct Saved {
    /// The day it was known to be current.
    date: String,
    #[serde(flatten)]
    validators: Validators,
}

/// The compiled lists the browser runs on, wherever their rules came from.
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Debug)]
#[serde(default)]
struct InUse {
    identifier: String,
    categories: Vec<String>,
}

#[cfg(not(windows))]
impl InUse {
    /// (Another process wrote this down: take nothing but our own names.)
    fn valid(&self) -> bool {
        let id = self.identifier.strip_prefix("foxlite-rules-");
        id.is_some_and(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            && known_categories(self.categories.iter())
    }
}

fn known_categories<'a>(mut chunks: impl ExactSizeIterator<Item = &'a String>) -> bool {
    (1..=64).contains(&chunks.len()) && chunks.all(|c| CATEGORIES.contains(&c.as_str()))
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// What the rules in use are made of (`None`: the embedded ones).
static CURRENT: Mutex<Option<Meta>> = Mutex::new(None);
/// The launch is over and done with: some proper rule set is attached.
static READY: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn read_state(dir: &Path) -> State {
    fs::read(dir.join("state.json"))
        .ok()
        .and_then(|json| serde_json::from_slice(&json).ok())
        .unwrap_or_default()
}

fn state() -> State {
    lock(&STATE).clone().unwrap_or_default()
}

/// Change the bookkeeping and write it down.
fn update_state(dir: &Path, change: impl FnOnce(&mut State)) {
    let mut guard = lock(&STATE);
    let state = guard.get_or_insert_with(|| read_state(dir));
    let before = state.clone();
    change(state);
    if *state != before {
        if let Ok(json) = serde_json::to_vec(state) {
            let _ = write_atomic(&dir.join("state.json"), &json);
        }
    }
}

// ---- files ----------------------------------------------------------------------

/// The browser's `blocklist` folder — in an installed web app and a headless
/// Foxlite too, which only read there.
fn folder(app: &AppHandle) -> Option<PathBuf> {
    Some(crate::store::owners_dir(app)?.join("blocklist"))
}

/// Does this Foxlite use the browser's lists without looking after them?
fn borrows() -> bool {
    crate::webapp::active() || crate::headless::active()
}

fn rules_file(dir: &Path) -> PathBuf {
    dir.join(if cfg!(windows) {
        "filters.jsonl.br"
    } else {
        "rules.jsonl.br"
    })
}

fn new_rules_file(dir: &Path) -> PathBuf {
    dir.join("rules.new")
}

fn copy_file(dir: &Path, list: &List) -> PathBuf {
    dir.join("lists").join(list.slug() + ".txt")
}

fn new_copy_file(dir: &Path, list: &List) -> PathBuf {
    dir.join("lists").join(list.slug() + ".new")
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}

/// Drop whatever a refresh didn't finish.
fn clean_up(dir: &Path) {
    let _ = fs::remove_file(new_rules_file(dir));
    for list in LISTS {
        let _ = fs::remove_file(new_copy_file(dir, list));
    }
}

// ---- dates ------------------------------------------------------------------------

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// "2026-08-20" (UTC), as the build script dates its rules.
fn date_of(secs: u64) -> String {
    // Days since 1 March of year 0, so that leap days come last.
    let days = secs / DAY + 719_468;
    let era = days / 146_097;
    let doe = days % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let month = (5 * doy + 2) / 153;
    let day = doy - (153 * month + 2) / 5 + 1;
    let (year, month) = if month < 10 {
        (era * 400 + yoe, month + 3)
    } else {
        (era * 400 + yoe + 1, month - 9)
    };
    format!("{year:04}-{month:02}-{day:02}")
}

/// Midnight (UTC) of "2026-08-20"; `None`: not a date.
fn secs_of(date: &str) -> Option<u64> {
    let mut parts = date.split('-').map(|p| p.parse::<u64>().ok());
    let (y, m, d) = (parts.next()??, parts.next()??, parts.next()??);
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let (y, m) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    let days = y * 365 + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + d - 1 - 719_468;
    let secs = days * DAY;
    // (Turned back into the same text: also catches "2026-02-31".)
    (date_of(secs) == date).then_some(secs)
}

/// Is a refresh due? `shipped`: when the lists of this build were downloaded.
fn due(auto: bool, state: &State, shipped: u64, now: u64) -> bool {
    let next = if state.tried_at > state.checked_at {
        let doublings = state.failures.saturating_sub(1).min(3);
        state.tried_at.saturating_add(RETRY << doublings)
    } else {
        state.checked_at.max(shipped.min(now)).saturating_add(EVERY)
    };
    // (`tried_at` in the future: the clock was moved back.)
    auto && (now >= next || state.tried_at > now.saturating_add(HOUR))
}

// ---- which rules to use ------------------------------------------------------------

/// The meta line of a refreshed rules file, if it is one to use: made by
/// `prepare`, dated no later than today (a wrong clock must not beat every
/// future build) and not older than what this build has (`embedded`).
fn usable_rules(path: &Path, embedded: &Meta, today: &str) -> Option<Meta> {
    let meta = super::read_meta(fs::File::open(path).ok()?)?;
    let sound = meta.content.len() == 16
        && meta.content.bytes().all(|b| b.is_ascii_hexdigit())
        && known_categories(meta.chunks.iter().map(|c| &c.category));
    let tomorrow = date_of(secs_of(today)? + DAY);
    // Dates in this form sort as text.
    let dated = secs_of(&meta.generated).is_some()
        && meta.generated <= tomorrow
        && meta.generated >= embedded.generated;
    (sound && dated).then_some(meta)
}

fn stored_set(path: PathBuf, meta: &Meta) -> RuleSet {
    let id = format!("foxlite-rules-{}", meta.content);
    let mut set = RuleSet::new(id, meta, Origin::File(path));
    set.otherwise = Some(Box::new(RuleSet::embedded()));
    set
}

/// The rule set to start with; whatever is wrong with it, `otherwise` leads
/// to the embedded one. Reads one line of a file at most.
pub fn startup_set(app: &AppHandle) -> RuleSet {
    let Some(dir) = folder(app) else {
        return RuleSet::embedded();
    };
    // (There are no compiled lists to borrow on Windows: a web app reads the
    // browser's file.)
    #[cfg(not(windows))]
    if borrows() {
        return browsers_set(&read_state(&dir));
    }
    let path = rules_file(&dir);
    let meta = usable_rules(&path, super::meta(), &date_of(now_secs()));
    if !borrows() {
        let state = read_state(&dir);
        #[cfg(windows)]
        let state = with_the_build_alone(&dir, state, meta.is_none());
        *lock(&STATE) = Some(state);
    }
    match meta {
        Some(meta) => {
            let set = stored_set(path, &meta);
            *lock(&CURRENT) = Some(meta);
            set
        }
        None => RuleSet::embedded(),
    }
}

/// On Windows a build's own lists (`alone`) are not enough: the others are to
/// be had at once, however long ago the last refresh was. So is one that this
/// version is the first to have.
#[cfg(windows)]
fn with_the_build_alone(dir: &Path, mut state: State, alone: bool) -> State {
    // (What there was before `filters.rs`.)
    let _ = fs::remove_file(dir.join("rules.jsonl.br"));
    let new = state.lists != LISTS.len();
    if (alone || new) && state.tried_at <= state.checked_at {
        (state.checked_at, state.tried_at) = (0, 0);
    }
    state
}

/// An installed web app borrows whatever lists the browser runs on now —
/// its own build may be older or newer than the browser's refresh.
#[cfg(not(windows))]
fn browsers_set(browser: &State) -> RuleSet {
    let mut embedded = RuleSet::embedded();
    let current = &browser.in_use;
    if !current.valid() || current.identifier == embedded.identifier {
        return embedded;
    }
    let otherwise = Some(Box::new(embedded.clone()));
    embedded.identifier.clone_from(&current.identifier);
    embedded.categories.clone_from(&current.categories);
    embedded.origin = Origin::Browser;
    embedded.otherwise = otherwise;
    embedded
}

/// `native`: these lists are attached now (main thread).
pub fn installed(app: &AppHandle, set: &RuleSet) {
    if set.origin == Origin::Embedded {
        *lock(&CURRENT) = None;
    }
    READY.store(true, Ordering::Release);
    if crate::webapp::active() {
        return;
    }
    if let Some(dir) = folder(app) {
        update_state(&dir, |s| {
            s.in_use = InUse {
                identifier: set.identifier.clone(),
                categories: set.categories.clone(),
            }
        });
    }
    emit_status(app);
    // The first lists beyond the build's: not only at the next tick.
    #[cfg(windows)]
    if state().checked_at == 0 {
        let app = app.clone();
        let _ = std::thread::Builder::new()
            .name("foxlite-blocklists".into())
            .spawn(move || tick(&app));
    }
}

/// `native`: only the small fallback list is attached. Whatever was wrong
/// with the real ones, a refresh may bring good ones.
pub fn fell_back(app: &AppHandle) {
    *lock(&CURRENT) = None;
    READY.store(true, Ordering::Release);
    if !crate::webapp::active() {
        emit_status(app);
    }
}

/// `native`: this set can't be used — its file is damaged, or WebKit won't
/// have it. Don't try it again at every launch.
pub fn unusable(set: &RuleSet) {
    // (The browser's file is not a web app's to delete.)
    if crate::webapp::active() {
        return;
    }
    if let Origin::File(path) = &set.origin {
        crate::dbg_log!("blocklist: dropping {}", path.display());
        let _ = fs::remove_file(path);
    }
}

/// What the rules in use are made of.
pub fn current_meta() -> Meta {
    lock(&CURRENT)
        .clone()
        .unwrap_or_else(|| super::meta().clone())
}

// ---- a refresh, without WebKit -------------------------------------------------------

/// Does this look like a filter list — not an error page, a sign-in page or
/// half a file?
fn plausible(list: &List, path: &Path) -> Result<(), String> {
    let read = |e: std::io::Error| e.to_string();
    let file = fs::File::open(path).map_err(read)?;
    let len = file.metadata().map_err(read)?.len();
    if len < list.min_bytes {
        return Err(format!("only {len} bytes"));
    }
    let mut head = Vec::new();
    file.take(4096).read_to_end(&mut head).map_err(read)?;
    let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
    let head = head.trim_start_matches(|c: char| c == '\u{feff}' || c.is_whitespace());
    // They all start with `[Adblock Plus 2.0]` or a comment.
    let starts = head.starts_with(['[', '!', '#']);
    if !starts || head.contains("<html") || head.contains("<!doctype") || head.contains('\0') {
        return Err("the answer is not a filter list".into());
    }
    Ok(())
}

/// The host lists also name single pages (`||host/page^$all`), which a list
/// of hosts has no use for — nine tenths of one of them. Our copy does
/// without; the converter would skip those lines anyway.
fn drop_pages(path: &Path) -> std::io::Result<()> {
    let slim = path.with_extension("tmp");
    let mut out = BufWriter::new(fs::File::create(&slim)?);
    let mut list = BufReader::new(fs::File::open(path)?);
    let mut line = Vec::new();
    while list.read_until(b'\n', &mut line)? > 0 {
        // (One word: a second one would be the host.)
        let one_word = line.trim_ascii_end().iter().all(u8::is_ascii_graphic);
        let page = line.starts_with(b"||") && one_word;
        if !page {
            out.write_all(&line)?;
        }
        line.clear();
    }
    out.into_inner()?;
    fs::rename(slim, path)
}

/// Does each category have about as many rules as it should (`embedded`:
/// what this build ships with)? Returns the ones that don't.
fn odd_categories(meta: &Meta, embedded: &Meta) -> Vec<&'static str> {
    let within = |n: usize, usual: usize, floor: usize| n * 100 >= usual * floor && n <= usual * 4;
    let rules = |m: &Meta, c: &str| m.categories.get(c).map_or(0, |n| n.rules);
    // Without the exceptions sites break; they come from the big lists.
    if !within(meta.exceptions, embedded.exceptions, 60) {
        return CATEGORIES.to_vec();
    }
    CATEGORIES
        .into_iter()
        .filter(|c| {
            // Malware and phishing hosts come and go by the ten thousand.
            let floor = if *c == super::CATEGORY_SECURITY {
                20
            } else {
                60
            };
            !within(rules(meta, c), rules(embedded, c), floor)
        })
        .collect()
}

/// What to use of one list.
#[derive(Clone, PartialEq, Debug)]
enum Pick {
    /// What was just downloaded (`*.new`).
    New(Validators),
    /// The copy we have, and it is current.
    Current,
    /// The copy we have, for want of anything better.
    Old,
    /// None: it's one to do without.
    Missing,
}

/// The outcome of `prepare`.
#[derive(Debug)]
struct Prepared {
    /// Describes the new rules file, waiting in `new_rules_file`. `None`:
    /// nothing has changed since the last refresh.
    meta: Option<Meta>,
    picks: Vec<Pick>,
    note: String,
}

/// Download a list into a file.
type Fetch<'a> = &'a mut dyn FnMut(&List, Option<&Validators>, &Path) -> Result<Reply, String>;

/// Everything up to the point where WebKit is needed: download, check,
/// convert, write the new rules file. Touches nothing that is in use.
fn prepare(
    dir: &Path,
    lists: &[List],
    copies: &BTreeMap<String, Saved>,
    embedded: &Meta,
    today: &str,
    fetch: Fetch,
) -> Result<Prepared, String> {
    let failed = |e: std::io::Error| format!("can't write to disk: {e}");
    fs::create_dir_all(dir.join("lists")).map_err(failed)?;
    // A copy older than the lists in this build would be a step back.
    let copy_of = |list: &List| {
        copies
            .get(&list.slug())
            .filter(|c| c.date >= embedded.generated && copy_file(dir, list).is_file())
    };

    let mut picks = Vec::with_capacity(lists.len());
    let mut troubles: Vec<String> = Vec::new();
    for list in lists {
        let copy = copy_of(list);
        let new = new_copy_file(dir, list);
        let reply = fetch(list, copy.map(|c| &c.validators), &new).and_then(|reply| match reply {
            Reply::NotModified => Ok(Pick::Current),
            Reply::List(validators) => {
                plausible(list, &new)?;
                if list.hosts {
                    drop_pages(&new).map_err(failed)?;
                }
                Ok(Pick::New(validators))
            }
        });
        picks.push(match reply {
            Ok(pick) => pick,
            Err(e) => {
                crate::dbg_log!("blocklist: {}: {e}", list.name);
                if copy.is_none() && !list.extra {
                    return Err(format!("{}: {e}", list.name));
                }
                troubles.push(format!("{}: {e}", list.name));
                match copy {
                    Some(_) => Pick::Old,
                    None => Pick::Missing,
                }
            }
        });
    }
    if troubles.len() == lists.len() {
        return Err(troubles.swap_remove(0));
    }

    let mut done = Prepared {
        meta: None,
        picks,
        note: String::new(),
    };
    let is_new = |p: &Pick| matches!(p, Pick::New(_));
    let mut fixed = false;
    while done.picks.iter().any(is_new) || !rules_file(dir).is_file() {
        let converted = convert(dir, lists, &done.picks, today)?;
        let odd = odd_categories(&converted.meta, embedded);
        if odd.is_empty() {
            write_rules(&new_rules_file(dir), &converted).map_err(failed)?;
            done.meta = Some(converted.meta);
            break;
        }
        // Too many or too few rules: go back to the copies we had, once.
        let mut undone = false;
        for (list, pick) in lists.iter().zip(&mut done.picks) {
            if is_new(pick) && odd.contains(&list.category) && copy_of(list).is_some() {
                troubles.push(format!("{}: doesn't look complete", list.name));
                *pick = Pick::Old;
                undone = true;
            }
        }
        if fixed || !undone {
            return Err(format!("the {} lists don't look complete", odd.join(", ")));
        }
        fixed = true;
    }
    done.note = troubles.join("; ");
    Ok(done)
}

/// Convert the picked lists.
fn convert(dir: &Path, lists: &[List], picks: &[Pick], today: &str) -> Result<Converted, String> {
    let mut converter = Converter::new();
    let mut sources = Vec::with_capacity(lists.len());
    for (list, pick) in lists.iter().zip(picks) {
        let path = match pick {
            Pick::New(_) => new_copy_file(dir, list),
            Pick::Current | Pick::Old => copy_file(dir, list),
            Pick::Missing => continue,
        };
        fs::File::open(path)
            .and_then(|f| read_into(&mut converter, list, BufReader::new(f)))
            .map_err(|e| format!("{}: {e}", list.name))?;
        sources.push(list.source());
    }
    converter.finish(today, sources)
}

fn read_into(to: &mut Converter, list: &List, text: impl BufRead) -> std::io::Result<()> {
    #[cfg(windows)]
    if list.extra {
        return match list.hosts {
            true => to.add_names(list.category, text),
            false => to.add_trusted(list.category, text),
        };
    }
    to.add(list.category, list.hosts, text)
}

/// Write the compressed rules file and read it back once: from here on it
/// is only trusted, not looked at.
fn write_rules(path: &Path, rules: &Converted) -> std::io::Result<()> {
    // Quality 4 of 11: ~2.5 MB instead of 1.7, but in a fraction of a second,
    // and with a small window in 4 MB of memory instead of 30.
    let file = fs::File::create(path)?;
    let mut out = brotli::CompressorWriter::new(file, 64 * 1024, 4, 18);
    rules.write_to(&mut out)?;
    out.flush()?;
    out.into_inner().sync_all()?;
    super::read_rules(fs::File::open(path)?, &mut |_, _| Ok(()))
        .map(drop)
        .map_err(std::io::Error::other)
}

/// The new rules are compiled: make them, and the lists they came from, the
/// ones we have.
fn commit(
    dir: &Path,
    lists: &[List],
    done: &Prepared,
    now: u64,
    state: &mut State,
) -> std::io::Result<()> {
    if done.meta.is_some() {
        fs::rename(new_rules_file(dir), rules_file(dir))?;
    }
    for (list, pick) in lists.iter().zip(&done.picks) {
        match pick {
            Pick::New(validators) => {
                if fs::rename(new_copy_file(dir, list), copy_file(dir, list)).is_ok() {
                    let saved = Saved {
                        date: date_of(now),
                        validators: validators.clone(),
                    };
                    state.copies.insert(list.slug(), saved);
                }
            }
            Pick::Current => {
                if let Some(copy) = state.copies.get_mut(&list.slug()) {
                    copy.date = date_of(now);
                }
            }
            Pick::Old | Pick::Missing => {}
        }
    }
    state.checked_at = now;
    state.lists = lists.len();
    state.tried_at = state.tried_at.min(now);
    state.failures = 0;
    state.error.clear();
    state.note.clone_from(&done.note);
    Ok(())
}

// ---- a refresh, in the app -----------------------------------------------------------

/// Housekeeping tick (every 30 s, off the main thread): refresh if due.
pub fn tick(app: &AppHandle) {
    // Scripted self-tests don't download the real lists.
    #[cfg(debug_assertions)]
    if std::env::var_os("FOXLITE_SELFTEST").is_some() {
        return;
    }
    if RUNNING.load(Ordering::Acquire) {
        return;
    }
    let auto = {
        let s = store::lock(app);
        let s = &s.settings;
        // With all blocking off there is nothing to keep fresh.
        s.update_blocklists && (s.block_ads || s.block_malware || s.block_annoyances)
    };
    // (On Windows the build is without some that matter.)
    let shipped = if cfg!(windows) {
        0
    } else {
        secs_of(&super::meta().generated).unwrap_or(0)
    };
    if due(auto, &state(), shipped, now_secs()) && update::may_ask(app) {
        start(app);
    }
}

/// Refresh now (unless one is running). Returns at once; the Settings page
/// hears of it through `blocklist-status` events.
fn start(app: &AppHandle) {
    if borrows() || !READY.load(Ordering::Acquire) {
        return;
    }
    let Some(dir) = folder(app) else {
        return;
    };
    if RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    // Stamped up front: quitting halfway through counts as a failed try.
    update_state(&dir, |s| s.tried_at = now_secs());
    emit_status(app);
    let handle = app.clone();
    let spawned = std::thread::Builder::new()
        .name("foxlite-blocklists".into())
        .spawn(move || {
            low_priority();
            let result = refresh(&handle, &dir);
            crate::dbg_log!("blocklist refresh: {result:?}");
            clean_up(&dir);
            if let Err(e) = result {
                update_state(&dir, |s| {
                    s.failures = s.failures.saturating_add(1);
                    s.error = e;
                });
            }
            RUNNING.store(false, Ordering::Release);
            emit_status(&handle);
        });
    if spawned.is_err() {
        RUNNING.store(false, Ordering::Release);
    }
}

/// The whole refresh (its own thread).
fn refresh(app: &AppHandle, dir: &Path) -> Result<(), String> {
    let today = date_of(now_secs());
    let before = state();
    let mut get = |list: &List, have: Option<&Validators>, to: &Path| {
        fetch::get(list.url, have, to, MAX_LIST)
    };
    let done = prepare(dir, LISTS, &before.copies, super::meta(), &today, &mut get)?;
    let set = done
        .meta
        .as_ref()
        .map(|meta| stored_set(rules_file(dir), meta))
        .filter(|set| set.identifier != before.in_use.identifier);
    if let Some(set) = &set {
        compile(app, dir, set).inspect_err(|_| {
            let (identifier, n) = (set.identifier.clone(), set.categories.len());
            on_main(app, move || native::blocker_remove(&identifier, n));
        })?;
    }
    let mut written = Ok(());
    update_state(dir, |s| written = commit(dir, LISTS, &done, now_secs(), s));
    written.map_err(|e| format!("can't write to disk: {e}"))?;
    if let Some(set) = set {
        swap(app, set)?;
    }
    if done.meta.is_some() {
        *lock(&CURRENT) = done.meta;
    }
    Ok(())
}

fn on_main(app: &AppHandle, f: impl FnOnce() + Send + 'static) {
    let _ = app.run_on_main_thread(f);
}

/// Have WebKit compile the new rules file into its store, a chunk at a time
/// (it doesn't work on two at once anyway). Attaches nothing yet.
fn compile(app: &AppHandle, dir: &Path, set: &RuleSet) -> Result<(), String> {
    let file = fs::File::open(new_rules_file(dir)).map_err(|e| e.to_string())?;
    super::read_rules(file, &mut |i, json| {
        let (tx, rx) = mpsc::sync_channel(1);
        let identifier = format!("{}-{i}", set.identifier);
        on_main(app, move || {
            native::blocker_compile(
                &identifier,
                &json,
                Box::new(move |result| {
                    let _ = tx.send(result);
                }),
            )
        });
        rx.recv_timeout(Duration::from_secs(180))
            .unwrap_or_else(|_| Err("WebKit did not compile the rules".into()))
    })
    .map(drop)
}

/// Attach the compiled set in place of the old one, everywhere; the old
/// lists are deleted after that.
fn swap(app: &AppHandle, set: RuleSet) -> Result<(), String> {
    let (tx, rx) = mpsc::sync_channel(1);
    let handle = app.clone();
    on_main(app, move || {
        native::blocker_swap(
            &handle,
            set,
            tabs::on_blocker_ready,
            Box::new(move |swapped| {
                let _ = tx.send(swapped);
            }),
        )
    });
    match rx.recv_timeout(Duration::from_secs(60)) {
        Ok(true) => Ok(()),
        _ => Err("WebKit could not load the new rules".into()),
    }
}

/// Behind whatever the user is doing (efficiency cores, throttled disk).
fn low_priority() {
    #[cfg(target_os = "macos")]
    // SAFETY: changes the calling thread's scheduling class only.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
    #[cfg(windows)]
    crate::win::system::low_priority();
}

// ---- IPC: Settings -----------------------------------------------------------------

/// For the Settings page (also pushed as the `blocklist-status` event).
#[derive(Serialize, Clone)]
pub struct Status {
    auto: bool,
    updating: bool,
    /// The day the lists in use were downloaded.
    generated: String,
    /// Epoch seconds: last brought up to date, last tried (0 = never).
    checked_at: u64,
    tried_at: u64,
    error: String,
    note: String,
}

fn status(app: &AppHandle) -> Status {
    let auto = store::lock(app).settings.update_blocklists;
    let s = state();
    Status {
        auto,
        updating: RUNNING.load(Ordering::Acquire),
        generated: current_meta().generated,
        checked_at: s.checked_at,
        tried_at: s.tried_at,
        error: s.error,
        note: s.note,
    }
}

fn emit_status(app: &AppHandle) {
    let _ = app.emit("blocklist-status", status(app));
}

#[tauri::command]
pub fn blocklist_status(app: AppHandle) -> Status {
    status(&app)
}

/// "Update now". `false`: not now — only private tabs are open, or the
/// blocker isn't up (yet).
#[tauri::command]
pub fn update_blocklists_now(app: AppHandle) -> bool {
    if !update::may_ask(&app) || !READY.load(Ordering::Acquire) {
        return false;
    }
    start(&app);
    true
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    const TODAY: &str = "2026-12-25";

    fn now() -> u64 {
        secs_of(TODAY).unwrap() + 10 * HOUR
    }

    #[test]
    fn dates() {
        for (secs, date) in [
            (0, "1970-01-01"),
            (951_782_399, "2000-02-28"),
            (951_782_400, "2000-02-29"),
            (1_709_251_199, "2024-02-29"),
            (1_798_156_800, "2026-12-25"),
            (4_107_542_399, "2100-02-28"),
            (4_107_542_400, "2100-03-01"),
        ] {
            assert_eq!(date_of(secs), date);
            assert_eq!(secs_of(date), Some(secs / DAY * DAY));
        }
        for bad in [
            "",
            "2026",
            "2026-02-30",
            "2026-13-01",
            "2026-1-1",
            "x-y-z",
            "0-0-0",
        ] {
            assert_eq!(secs_of(bad), None, "{bad}");
        }
        assert!(secs_of(&super::super::meta().generated).is_some());
    }

    #[test]
    fn now_and_then_and_sooner_after_a_failure() {
        let now = now();
        let state = |checked_at, tried_at, failures| State {
            checked_at,
            tried_at,
            failures,
            ..Default::default()
        };
        let old = now - 100 * DAY;
        assert!(due(true, &state(0, 0, 0), old, now), "an old build's lists");
        assert!(!due(false, &state(0, 0, 0), old, now), "turned off");
        assert!(
            !due(true, &state(0, 0, 0), now - EVERY / 2, now),
            "a new build's"
        );
        assert!(!due(true, &state(0, 0, 0), now + DAY, now + HOUR));
        let checked = |ago| state(now - ago, now - ago - 30, 0);
        assert!(!due(true, &checked(EVERY - 1), old, now));
        assert!(due(true, &checked(EVERY), old, now));
        // Failed (or cut short: no failure counted) — 6, 6, 12, 24, 48 h.
        for (failures, wait) in [(0, 6), (1, 6), (2, 12), (3, 24), (4, 48), (40, 48)] {
            let tried = |ago| state(now - 90 * DAY, now - ago, failures);
            assert!(!due(true, &tried(wait * HOUR - 1), old, now), "{failures}");
            assert!(due(true, &tried(wait * HOUR), old, now), "{failures}");
        }
        // The clock was moved back.
        assert!(due(true, &state(now + 9 * DAY, now + 9 * DAY, 0), old, now));
    }

    #[test]
    fn same_lists_as_the_build_script() {
        let base = LISTS.iter().filter(|l| !l.extra);
        let ours: Vec<Source> = base.map(List::source).collect();
        assert_eq!(ours, super::super::meta().sources);
        assert!(LISTS.iter().all(|l| l.url.starts_with("https://")));
        assert_eq!(LISTS[2].slug(), "Peter_Lowe_s_list");
        assert_eq!(LISTS[4].slug(), "Malicious_URL_Blocklist_URLhaus_");
    }

    #[test]
    fn only_filter_lists_pass_for_filter_lists() {
        let path = std::env::temp_dir().join(format!("foxlite-plausible-{}", std::process::id()));
        let check = |head: &str| {
            fs::write(&path, format!("{head}\n{:200}", "")).unwrap();
            plausible(&TEST_LISTS[0], &path)
        };
        assert!(check("[Adblock Plus 2.0]\n! Title: x").is_ok());
        assert!(check("! Title: x").is_ok());
        assert!(check("\u{feff}\r\n################\n# abuse.ch").is_ok());
        assert!(check("<!DOCTYPE html><html>").is_err());
        assert!(check("# Sorry\n<html><body>").is_err());
        assert!(check("{\"error\": \"quota\"}").is_err());
        assert!(check("Too many requests").is_err());
        assert!(check("! a\0b").is_err());
        assert!(check("").is_err());
        fs::write(&path, "! short").unwrap();
        assert!(plausible(&TEST_LISTS[0], &path).is_err());
        let _ = fs::remove_file(&path);
        assert!(plausible(&TEST_LISTS[0], &path).is_err());
    }

    #[test]
    fn copies_of_host_lists_leave_out_what_the_converter_skips() {
        let path = std::env::temp_dir().join(format!("foxlite-pages-{}.new", std::process::id()));
        let text = "! Title: x\na.example\n||b.example/page^$all\r\n127.0.0.1 c.example\n||x\td.example\ne.example";
        fs::write(&path, text).unwrap();
        drop_pages(&path).unwrap();
        let slim = fs::read_to_string(&path).unwrap();
        assert_eq!(slim, text.replace("||b.example/page^$all\r\n", ""));
        let rules = |text: &str| {
            let mut c = Converter::new();
            c.add("security", true, text.as_bytes()).unwrap();
            c.finish(TODAY, Vec::new()).unwrap().meta
        };
        assert_eq!(rules(text), rules(&slim));
        assert_eq!(rules(text).rules, 4);
        let _ = fs::remove_file(&path);
    }

    const fn test_list(category: &'static str, name: &'static str, hosts: bool) -> List {
        List {
            category,
            name,
            url: "https://lists.example/",
            home: "",
            license: "",
            hosts,
            min_bytes: 20,
            extra: false,
        }
    }
    #[cfg(not(windows))]
    const CHUNKS: &[&str] = &["ads", "privacy", "security", "annoyances"];
    #[cfg(windows)]
    const CHUNKS: &[&str] = &["ads", "security", "annoyances"];
    const TEST_LISTS: [List; 5] = [
        test_list("ads", "Ads", false),
        test_list("privacy", "Privacy", false),
        test_list("security", "Hosts A", true),
        test_list("security", "Hosts B", true),
        test_list("annoyances", "Banners", false),
    ];

    /// `n` rules (and, for the first list, the exceptions).
    fn body(list: &List, version: &str, n: usize) -> Vec<u8> {
        let slug = list.slug().to_lowercase().replace('_', "-");
        let mut text = "! Title: made up\n".to_string();
        for i in 0..n {
            text += &match list.hosts {
                true => format!("{slug}{i}{version}.example\n"),
                false => format!("||{slug}{i}{version}.example^\n"),
            };
        }
        if list.category == "ads" {
            text += "@@||ok1.example^\n@@||ok2.example^\n@@||ok3.example^\n";
        }
        text.into_bytes()
    }

    fn valid(tag: &str) -> Validators {
        Validators {
            etag: tag.into(),
            modified: String::new(),
        }
    }

    /// What a server says: a list and its ETag, or nothing new.
    type Answer = Result<Option<(Vec<u8>, &'static str)>, String>;

    /// A data folder, a build's rules, and servers that answer as told.
    struct Setup {
        dir: PathBuf,
        embedded: Meta,
        state: State,
        /// Which validators the servers were asked with.
        asked: RefCell<Vec<Option<String>>>,
    }

    impl Setup {
        fn new(name: &str) -> Setup {
            let dir = std::env::temp_dir().join(format!("foxlite-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            let mut converter = Converter::new();
            for list in &TEST_LISTS {
                let body = body(list, "", 10);
                converter.add(list.category, list.hosts, &body[..]).unwrap();
            }
            let embedded = converter.finish("2026-12-01", Vec::new()).unwrap().meta;
            Setup {
                dir,
                embedded,
                state: State::default(),
                asked: RefCell::default(),
            }
        }

        fn prepare(
            &self,
            today: &str,
            answer: impl Fn(usize) -> Answer,
        ) -> Result<Prepared, String> {
            self.asked.borrow_mut().clear();
            let mut fetch = |list: &List, have: Option<&Validators>, to: &Path| {
                let i = TEST_LISTS.iter().position(|l| l.name == list.name).unwrap();
                self.asked.borrow_mut().push(have.map(|v| v.etag.clone()));
                match answer(i)? {
                    None => Ok(Reply::NotModified),
                    Some((body, etag)) => {
                        fs::write(to, body).unwrap();
                        Ok(Reply::List(valid(etag)))
                    }
                }
            };
            let (copies, embedded) = (&self.state.copies, &self.embedded);
            prepare(&self.dir, &TEST_LISTS, copies, embedded, today, &mut fetch)
        }

        fn commit(&mut self, done: &Prepared, now: u64) {
            commit(&self.dir, &TEST_LISTS, done, now, &mut self.state).unwrap();
        }

        fn rules(&self) -> Option<String> {
            let mut all = String::new();
            let file = fs::File::open(rules_file(&self.dir)).ok()?;
            super::super::read_rules(file, &mut |_, json| {
                all += &json;
                Ok(())
            })
            .unwrap();
            Some(all)
        }
    }

    impl Drop for Setup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn list(i: usize, version: &'static str, n: usize) -> Answer {
        Ok(Some((body(&TEST_LISTS[i], version, n), version)))
    }

    #[test]
    fn a_refresh_from_start_to_finish() {
        let mut s = Setup::new("refresh");
        // First time: everything is new, and nothing is in place before the
        // commit.
        let done = s.prepare(TODAY, |i| list(i, "v1", 10)).unwrap();
        assert_eq!(*s.asked.borrow(), vec![None; 5]);
        let meta = done.meta.clone().unwrap();
        assert_eq!(
            (meta.rules, meta.exceptions, &*meta.generated),
            (50, 3, TODAY)
        );
        assert_eq!(meta.sources.len(), 5);
        assert!(s.rules().is_none());
        s.state.tried_at = now() - 60;
        s.state.failures = 2;
        s.state.error = "offline".into();
        s.commit(&done, now());
        assert!(s.rules().unwrap().contains("ads3v1"));
        assert_eq!((s.state.checked_at, s.state.failures), (now(), 0));
        assert!(s.state.error.is_empty() && s.state.note.is_empty());
        assert_eq!(s.state.copies.len(), 5);
        let path = rules_file(&s.dir);
        assert_eq!(usable_rules(&path, &s.embedded, TODAY), Some(meta.clone()));
        let set = stored_set(path, &meta);
        assert_eq!(set.chunks().len(), CHUNKS.len());
        assert_eq!(set.categories, CHUNKS);
        assert!(set.otherwise.is_some());

        // Nothing newer: nothing to do.
        let day = |n| date_of(now() + n * DAY);
        let done = s.prepare(&day(3), |_| Ok(None)).unwrap();
        assert_eq!(*s.asked.borrow(), vec![Some("v1".to_string()); 5]);
        assert_eq!((done.meta.is_none(), &*done.note), (true, ""));
        s.commit(&done, now() + 3 * DAY);
        assert_eq!(s.state.copies["Ads"].date, day(3));

        // One list changed, one server is down: its last copy is used.
        let done = s.prepare(&day(6), |i| match i {
            0 => list(0, "v2", 12),
            1 => Err("offline".into()),
            _ => Ok(None),
        });
        let done = done.unwrap();
        assert_eq!(done.meta.as_ref().unwrap().rules, 52);
        assert_eq!(done.note, "Privacy: offline");
        s.commit(&done, now() + 6 * DAY);
        let rules = s.rules().unwrap();
        assert!(rules.contains("ads11v2") && rules.contains("privacy9v1"));
        assert_eq!(s.state.note, "Privacy: offline");
        assert_eq!(s.state.copies["Privacy"].date, day(3), "not current");
        assert_eq!(s.state.copies["Ads"].validators, valid("v2"));

        // The same rules again have the same name: nothing to compile.
        let again = s.prepare(&day(7), |i| {
            list(
                i,
                ["v2", "v1", "v1", "v1", "v1"][i],
                [12, 10, 10, 10, 10][i],
            )
        });
        let again = again.unwrap().meta.unwrap();
        assert_eq!(again.content, done.meta.unwrap().content);
        assert_ne!(again.content, meta.content);
    }

    #[cfg(windows)]
    #[test]
    fn some_lists_can_be_done_without() {
        let mut s = Setup::new("refresh-without");
        let lists = [
            test_list("ads", "Ads", false),
            List {
                extra: true,
                ..test_list("ads", "Fixes", false)
            },
            test_list("privacy", "Privacy", false),
            test_list("security", "Hosts A", true),
            test_list("security", "Hosts B", true),
            test_list("annoyances", "Banners", false),
        ];
        let refresh = |s: &Setup, there: bool| {
            let mut fetch = |list: &List, _: Option<&Validators>, to: &Path| {
                if list.extra && !there {
                    return Err("offline".to_string());
                }
                fs::write(to, body(list, "v1", 10)).unwrap();
                Ok(Reply::List(valid("v1")))
            };
            let (copies, build) = (&s.state.copies, &s.embedded);
            prepare(&s.dir, &lists, copies, build, TODAY, &mut fetch).unwrap()
        };
        let done = refresh(&s, false);
        assert_eq!(
            (&done.picks[1], &*done.note),
            (&Pick::Missing, "Fixes: offline")
        );
        let meta = done.meta.as_ref().unwrap();
        assert_eq!((meta.rules, meta.sources.len()), (50, 5));
        commit(&s.dir, &lists, &done, now(), &mut s.state).unwrap();
        assert_eq!(s.state.copies.len(), 5);
        // Our own filters stand in for them, and go when they come.
        assert!(s.rules().unwrap().contains("ytInitialPlayerResponse"));
        let done = refresh(&s, true);
        assert_eq!(done.meta.as_ref().unwrap().rules, 60);
        commit(&s.dir, &lists, &done, now(), &mut s.state).unwrap();
        let rules = s.rules().unwrap();
        assert!(rules.contains("fixes9v1") && !rules.contains("ytInitialPlayerResponse"));
    }

    #[cfg(windows)]
    #[test]
    fn the_build_alone_is_refreshed_at_once() {
        let dir = std::env::temp_dir().join(format!("foxlite-alone-{}", std::process::id()));
        let state = |checked_at, tried_at| State {
            checked_at,
            tried_at,
            lists: LISTS.len(),
            ..Default::default()
        };
        let now = now();
        let checked = state(now - HOUR, now - HOUR - 30);
        let is_due = |s: &State| due(true, s, 0, now);
        assert!(!is_due(&with_the_build_alone(&dir, checked.clone(), false)));
        assert!(is_due(&with_the_build_alone(&dir, checked.clone(), true)));
        // An update that brings another list.
        let fewer = State {
            lists: LISTS.len() - 1,
            ..checked
        };
        assert!(is_due(&with_the_build_alone(&dir, fewer, false)));
        // (But not again and again.)
        let failed = state(0, now - HOUR);
        assert!(!is_due(&with_the_build_alone(&dir, failed, true)));
    }

    #[test]
    fn malware_hosts_may_halve_and_ads_may_not() {
        let mut s = Setup::new("refresh-halves");
        let half = |s: &mut Setup, which: usize| {
            s.prepare(TODAY, |i| list(i, "v1", if i == which { 1 } else { 10 }))
        };
        assert!(half(&mut s, 0).is_err());
        assert!(half(&mut s, 3).is_ok(), "11 of 20 security rules");
    }

    #[test]
    fn a_refresh_that_fails_changes_nothing() {
        let mut s = Setup::new("refresh-fails");
        // No copy to fall back on: the whole refresh is off.
        let error = s.prepare(TODAY, |i| match i {
            3 => Err("offline".into()),
            i => list(i, "v1", 10),
        });
        assert_eq!(error.unwrap_err(), "Hosts B: offline");
        // An error page counts as a failure.
        let error = s.prepare(TODAY, |i| match i {
            4 => Ok(Some((b"<!DOCTYPE html><html>Sorry</html>".to_vec(), ""))),
            i => list(i, "v1", 10),
        });
        assert!(error.unwrap_err().starts_with("Banners: "));
        // Too few rules, or far too many.
        for n in [5, 50] {
            let error = s.prepare(TODAY, |i| list(i, "v1", if i == 1 { n } else { 10 }));
            assert_eq!(error.unwrap_err(), "the privacy lists don't look complete");
        }
        assert!(s.rules().is_none() && s.state.copies.is_empty());

        // With copies, a list that lost most of its rules is passed over.
        let done = s.prepare(TODAY, |i| list(i, "v1", 10)).unwrap();
        s.commit(&done, now());
        let done = s
            .prepare(TODAY, |i| {
                list(i, "v2", if matches!(i, 2 | 3) { 1 } else { 10 })
            })
            .unwrap();
        assert!(done.meta.is_some());
        assert!(
            done.note.contains("Hosts B: doesn't look complete"),
            "{}",
            done.note
        );
        assert_eq!(
            done.picks[2..4],
            [Pick::Old, Pick::Old],
            "the category's lists"
        );
        assert_eq!(done.picks[0], Pick::New(valid("v2")));
        // All of them failing is a failure, copies or not.
        assert!(s.prepare(TODAY, |_| Err("offline".into())).is_err());
        assert!(s.rules().unwrap().contains("ads3v1"));

        // Copies older than this build's own lists are no use.
        s.embedded.generated = "2026-12-26".into();
        assert!(s
            .prepare("2026-12-27", |i| match i {
                0 => Err("offline".into()),
                i => list(i, "v3", 10),
            })
            .is_err());
        assert_eq!(*s.asked.borrow(), vec![None], "nor asked with");
    }

    #[test]
    fn a_stored_rules_file_must_be_sound_and_newer() {
        let mut s = Setup::new("stored");
        let done = s.prepare(TODAY, |i| list(i, "v1", 10)).unwrap();
        s.commit(&done, now());
        let path = rules_file(&s.dir);
        let ok = |embedded: &str, today: &str| {
            let embedded = Meta {
                generated: embedded.into(),
                ..Default::default()
            };
            usable_rules(&path, &embedded, today).is_some()
        };
        assert!(ok("2026-08-20", TODAY));
        assert!(ok(TODAY, TODAY));
        assert!(!ok("2026-12-26", "2026-12-27"), "the build is newer");
        assert!(ok("2026-08-20", "2026-12-24"), "(another time zone)");
        assert!(!ok("2026-08-20", "2026-12-20"), "from the future");

        // Damage: seen at once, or when the rules are read — and then the
        // file goes, so that the next launch doesn't try again.
        let meta = done.meta.unwrap();
        let whole = fs::read(&path).unwrap();
        let set = stored_set(path.clone(), &meta);
        assert_eq!(set.chunks().len(), CHUNKS.len());
        for keep in [0, 1, 40, whole.len() / 2, whole.len() * 9 / 10] {
            fs::write(&path, &whole[..keep]).unwrap();
            assert!(set.chunks().is_empty(), "{keep} of {} bytes", whole.len());
        }
        let mut flipped = whole.clone();
        let at = whole.len() * 3 / 4;
        flipped[at] ^= 0x10;
        fs::write(&path, &flipped).unwrap();
        assert!(set.chunks().is_empty());
        unusable(&set);
        assert!(!path.exists() && set.chunks().is_empty());
        assert!(usable_rules(&path, &s.embedded, TODAY).is_none());
        unusable(&RuleSet::embedded());
        // The embedded file is no refreshed one (no `content`).
        fs::write(&path, super::super::RULES_BR).unwrap();
        assert!(usable_rules(&path, &Meta::default(), TODAY).is_none());
    }

    #[cfg(not(windows))]
    #[test]
    fn web_apps_look_for_the_browsers_lists() {
        let embedded = RuleSet::embedded();
        let with = |identifier: &str, categories: &[&str]| {
            browsers_set(&State {
                in_use: InUse {
                    identifier: identifier.into(),
                    categories: categories.iter().map(ToString::to_string).collect(),
                },
                ..Default::default()
            })
        };
        let set = with("foxlite-rules-0123456789abcdef", &["ads", "security"]);
        assert_eq!(set.identifier, "foxlite-rules-0123456789abcdef");
        assert_eq!(set.categories, ["ads", "security"]);
        assert!(set.chunks().is_empty(), "looked up, never compiled");
        assert_eq!(set.otherwise.unwrap().identifier, embedded.identifier);
        // Nothing written down, or nonsense: this build's lists.
        for set in [
            browsers_set(&State::default()),
            with("foxlite-rules-../../../etc/pass", &["ads"]),
            with("something-else", &["ads"]),
            with("foxlite-rules-0123456789abcdef", &[]),
            with("foxlite-rules-0123456789abcdef", &["ads", "other"]),
            with(&embedded.identifier, &["ads"]),
        ] {
            assert_eq!(set.identifier, embedded.identifier);
            assert_eq!(set.categories, embedded.categories);
            assert!(set.otherwise.is_none());
        }
    }

    #[test]
    fn the_state_file_survives_a_round_trip_and_nonsense() {
        let mut s = Setup::new("state");
        let done = s.prepare(TODAY, |i| list(i, "v1", 10)).unwrap();
        s.commit(&done, now());
        s.state.in_use.identifier = "foxlite-rules-0123456789abcdef".into();
        let path = s.dir.join("state.json");
        write_atomic(&path, &serde_json::to_vec(&s.state).unwrap()).unwrap();
        assert_eq!(read_state(&s.dir), s.state);
        for text in ["", "{", "[]", "{\"copies\": 1}"] {
            fs::write(&path, text).unwrap();
            assert_eq!(read_state(&s.dir), State::default(), "{text}");
        }
        fs::write(&path, "{\"checked_at\": 5, \"later\": true}").unwrap();
        assert_eq!(read_state(&s.dir).checked_at, 5);
    }

    /// The real thing up to WebKit: download all lists from their publishers,
    /// convert, store — then ask again, which should cost next to nothing.
    /// `FOXLITE_REFRESH_DIR=… cargo test real_refresh -- --ignored --nocapture`
    /// (the folder is kept; its `rules.jsonl.br` is what WebKit would get).
    #[test]
    #[ignore = "downloads the real lists"]
    fn real_refresh() {
        let dir = std::env::var_os("FOXLITE_REFRESH_DIR").expect("FOXLITE_REFRESH_DIR");
        let dir = PathBuf::from(dir);
        let mut state = State::default();
        for round in 1..=2 {
            let now = now_secs();
            let mut get = |list: &List, have: Option<&Validators>, to: &Path| {
                let start = std::time::Instant::now();
                let reply = fetch::get(list.url, have, to, MAX_LIST);
                let len = fs::metadata(to).map_or(0, |m| m.len());
                let took = start.elapsed();
                eprintln!(
                    "{round}. {}: {reply:?}, {len} bytes in {took:.1?}",
                    list.name
                );
                reply
            };
            let embedded = super::super::meta();
            let done = prepare(
                &dir,
                LISTS,
                &state.copies,
                embedded,
                &date_of(now),
                &mut get,
            );
            let done = done.unwrap();
            eprintln!("note: {:?}, picks: {:?}", done.note, done.picks);
            if let Some(meta) = &done.meta {
                for c in CATEGORIES {
                    let (new, old) = (&meta.categories[c], &embedded.categories[c]);
                    eprintln!("{c}: {} rules (this build: {})", new.rules, old.rules);
                }
                eprintln!(
                    "{} exceptions, {} chunks",
                    meta.exceptions,
                    meta.chunks.len()
                );
            }
            commit(&dir, LISTS, &done, now, &mut state).unwrap();
        }
        let path = rules_file(&dir);
        let meta = usable_rules(&path, super::super::meta(), &date_of(now_secs())).unwrap();
        assert_eq!(stored_set(path, &meta).chunks().len(), meta.chunks.len());
    }
}
