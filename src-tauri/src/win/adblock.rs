//! Ad and tracker blocking: the lists (`blocklist`), read into
//! [`engine::List`]s off the main thread, asked about every request
//! (`requests.rs`), about the scripts a page is to have (`page_scripts.rs`)
//! and about what to hide in it (`hide.js`).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tauri::AppHandle;
use url::Url;

use super::engine::{self, kind, List, Page, Verdict};
use super::{after, cdp, in_background, Kind, View};
use crate::blocklist::{refresh, RuleSet, CATEGORY_SECURITY};
use crate::native::BlockerStatus;

/// What a web view has switched on.
#[derive(Default)]
pub struct Attached {
    categories: RefCell<HashSet<String>>,
    /// What the last frame that asked is to have: names it finds later are
    /// looked up with it.
    page: RefCell<Option<(String, Rc<Page>)>>,
    /// Where `hide.js` runs in the page that is there, frame by frame.
    contexts: RefCell<Vec<i64>>,
}

/// Frames of a page that hear of a refused one in them.
const FRAMES_TOLD: usize = 32;

type Lists = Arc<Vec<List>>;

thread_local! {
    static LISTS: RefCell<Option<Lists>> = const { RefCell::new(None) };
    static STATUS: Cell<BlockerStatus> = const { Cell::new(BlockerStatus::Compiling) };
    /// Requests that wait for the lists.
    static WAITING: RefCell<Vec<Box<dyn FnOnce()>>> = const { RefCell::new(Vec::new()) };
    /// Chunks of a refreshed set, read but not in use yet: by identifier.
    static READ: RefCell<HashMap<String, List>> = RefCell::new(HashMap::new());
}

pub fn status() -> BlockerStatus {
    STATUS.with(Cell::get)
}

/// All chunks of `set`, or of the one behind it, and which it was.
fn read(set: &RuleSet) -> Option<(RuleSet, Vec<List>)> {
    let mut set = Some(set);
    while let Some(s) = set {
        let chunks = s.chunks();
        let lists: Result<Vec<List>, String> = chunks
            .iter()
            .zip(&s.categories)
            .map(|(json, category)| List::read(category, json))
            .collect();
        match lists {
            Ok(lists) if !lists.is_empty() => return Some((s.clone(), lists)),
            Ok(_) => {}
            Err(e) => crate::dbg_log!("blocklist {}: {e}", s.identifier),
        }
        refresh::unusable(s);
        set = s.otherwise.as_deref();
    }
    None
}

/// Load the rules. `ready` runs once they are in use.
pub fn init(app: &AppHandle, set: RuleSet, ready: fn(&AppHandle)) {
    STATUS.with(|s| s.set(BlockerStatus::Compiling));
    let app = app.clone();
    let start = std::time::Instant::now();
    in_background(
        move || {
            if let Some((used, lists)) = read(&set) {
                return Some((Some(used), lists));
            }
            // The last resort: the few rules that come with the program.
            let json = (set.fallback_json)();
            let few = List::read(crate::blocklist::CATEGORY_ADS, &json).ok()?;
            Some((None, vec![few]))
        },
        move |lists| {
            let status = match lists {
                Some((used, lists)) => {
                    crate::dbg_log!(
                        "blocklist: {} rules in use after {} ms",
                        lists.iter().map(List::len).sum::<usize>(),
                        start.elapsed().as_millis()
                    );
                    LISTS.with(|l| *l.borrow_mut() = Some(Arc::new(lists)));
                    match &used {
                        Some(set) => refresh::installed(&app, set),
                        None => refresh::fell_back(&app),
                    }
                    BlockerStatus::Ready
                }
                None => BlockerStatus::Failed,
            };
            STATUS.with(|s| s.set(status));
            ready(&app);
            go_on();
        },
    );
}

/// The first pages of a launch are there before the lists are read (a
/// quarter of a second): they wait, but not for ever.
const PATIENCE: Duration = Duration::from_secs(4);

/// Must `v` wait for the lists?
pub fn loading(v: &View) -> bool {
    status() == BlockerStatus::Compiling
        && LISTS.with(|l| l.borrow().is_none())
        && !v.blocker.categories.borrow().is_empty()
}

/// Run `f` when they are read, or won't be.
pub fn when_loaded(f: Box<dyn FnOnce()>) {
    if status() != BlockerStatus::Compiling {
        return f();
    }
    let first = WAITING.with(|w| {
        w.borrow_mut().push(f);
        w.borrow().len() == 1
    });
    if first {
        after(PATIENCE, || {
            if status() == BlockerStatus::Compiling {
                crate::dbg_log!("blocklist: pages go on without it");
                STATUS.with(|s| s.set(BlockerStatus::Failed));
                go_on();
            }
        });
    }
}

fn go_on() {
    for f in WAITING.take() {
        f();
    }
}

pub fn leave() {
    drop(WAITING.take());
}

/// Read one chunk of a refreshed set, using nothing of it yet.
pub fn compile(identifier: &str, json: &str, done: Box<dyn FnOnce(Result<(), String>)>) {
    let (id, json) = (identifier.to_string(), json.to_string());
    in_background(
        move || List::read("", &json),
        move |list| {
            done(list.map(|l| {
                READ.with(|r| r.borrow_mut().insert(id, l));
            }))
        },
    );
}

/// Use `set`, all of whose chunks [`compile`] has read.
pub fn swap(app: &AppHandle, set: &RuleSet, ready: fn(&AppHandle)) -> bool {
    let lists: Option<Vec<List>> = READ.with(|r| {
        let mut r = r.borrow_mut();
        let ids: Vec<String> = (0..set.categories.len())
            .map(|i| format!("{}-{i}", set.identifier))
            .collect();
        if ids.is_empty() || !ids.iter().all(|id| r.contains_key(id)) {
            return None;
        }
        ids.iter()
            .zip(&set.categories)
            .map(|(id, category)| {
                let mut list = r.remove(id)?;
                list.category.clone_from(category);
                Some(list)
            })
            .collect()
    });
    READ.with(|r| r.borrow_mut().clear());
    let Some(lists) = lists else {
        return false;
    };
    LISTS.with(|l| *l.borrow_mut() = Some(Arc::new(lists)));
    STATUS.with(|s| s.set(BlockerStatus::Ready));
    refresh::installed(app, set);
    ready(app);
    true
}

pub fn remove(identifier: &str, n: usize) {
    READ.with(|r| {
        let mut r = r.borrow_mut();
        for i in 0..n {
            r.remove(&format!("{identifier}-{i}"));
        }
    });
}

pub fn apply(v: &View, enabled: HashSet<String>) {
    *v.blocker.categories.borrow_mut() = enabled;
}

/// Is `list` in use on pages of `host` in this view? (Where the owner lets
/// ads through, malware still isn't.)
fn in_use(v: &View, list: &List, ads_blocked: bool) -> bool {
    (ads_blocked || list.category == CATEGORY_SECURITY)
        && v.blocker.categories.borrow().contains(&list.category)
}

pub fn host_of(url: &str) -> String {
    Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default()
}

/// The page that is there, or (`own`: it's about that one) on its way.
fn page_of(v: &View, own: Option<&str>) -> String {
    own.map_or_else(|| v.nav.page(), str::to_string)
}

/// What becomes of a request of a page in `v`? `from`: the address of the
/// frame that asks, if the request says so; `what`: see [`engine::kind`].
/// `own`: it is the page itself.
pub fn check(v: &View, url: &str, from: Option<&str>, what: &str, own: bool) -> Verdict {
    let Some(lists) = LISTS.with(|l| l.borrow().clone()) else {
        return Verdict::Pass;
    };
    let page = page_of(v, own.then_some(url));
    let from = from.unwrap_or(&page);
    let ads = super::privacy::blocking_on(&host_of(&page), v.private);
    let ask = |lists: &[&List]| {
        let said = engine::check(lists, url, from, what);
        // A window that a page opened is for ads in ways a page isn't.
        match said {
            Verdict::Pass if own && v.kind == Kind::Popup => {
                engine::check(lists, url, from, kind::POPUP)
            }
            said => said,
        }
    };
    // An ad list's exception is not one for malware.
    let (security, others): (Vec<&List>, Vec<&List>) = lists
        .iter()
        .filter(|l| in_use(v, l, ads))
        .partition(|l| l.category == CATEGORY_SECURITY);
    match ask(&security) {
        Verdict::Pass => ask(&others),
        refused => refused,
    }
}

/// Is the window for `url` that the page in `v` asks for an ad's?
pub fn refuses_window(v: &View, url: &str) -> bool {
    let refused = check(v, url, None, kind::POPUP, false) != Verdict::Pass;
    if refused {
        crate::dbg_log!("{}: refused a window for {url}", v.label);
    }
    refused
}

/// The lists' scripts for a page (`top`) or frame at `url`, each list's by
/// themselves ("": none).
pub fn scripts(v: &View, url: &str, top: bool) -> String {
    let Some(lists) = LISTS.with(|l| l.borrow().clone()) else {
        return String::new();
    };
    let page = page_of(v, top.then_some(url));
    let ads = super::privacy::blocking_on(&host_of(&page), v.private);
    let mut all = String::new();
    for l in lists.iter().filter(|l| in_use(v, l, ads)) {
        let code = l.scripts(url);
        if !code.is_empty() {
            all.push_str(&format!("(() => {{\n{code}}})();\n"));
        }
    }
    all
}

// ---- hiding -----------------------------------------------------------------------

/// The world `hide.js` runs in, and the function it tells us with.
pub const WORLD: &str = "foxlite-hide";
pub const TELLS: &str = "foxliteSeen";

pub fn attach(v: &Rc<View>) {
    cdp::tell(
        v,
        "Page.addScriptToEvaluateOnNewDocument",
        json!({ "source": super::world::with_channel(&[include_str!("hide.js")]), "worldName": WORLD }),
    );
}

/// The frame `context` says (`hide.js`) where it is and which names it has
/// come across (`null`: it just started).
pub fn seen(v: &Rc<View>, payload: &str, context: i64) {
    let Some(lists) = LISTS.with(|l| l.borrow().clone()) else {
        return;
    };
    let Ok((url, names)) = serde_json::from_str::<(String, Option<Vec<String>>)>(payload) else {
        return;
    };
    if names.is_none() {
        let mut contexts = v.blocker.contexts.borrow_mut();
        if contexts.len() < FRAMES_TOLD {
            contexts.push(context);
        }
    }
    // (The page's own may be a moment ahead of the news that it is there.)
    let page = v.nav.heading().unwrap_or_else(|| v.nav.page());
    let ads = super::privacy::blocking_on(&host_of(&page), v.private);
    let lists: Vec<&List> = lists.iter().filter(|l| in_use(v, l, ads)).collect();
    let known = {
        let last = v.blocker.page.borrow();
        last.as_ref()
            .filter(|(at, _)| names.is_some() && *at == url)
            .map(|(_, p)| p.clone())
    };
    let page = known.unwrap_or_else(|| {
        let mut p = Page::default();
        for l in &lists {
            l.look_up(&url, &mut p);
        }
        let p = Rc::new(p);
        *v.blocker.page.borrow_mut() = Some((url, p.clone()));
        p
    });
    let hide = match &names {
        None => {
            if !page.procedures.is_empty() {
                in_world(
                    v,
                    context,
                    PROCEDURES,
                    json!([{ "value": page.procedures }]),
                );
            }
            page.hide.clone()
        }
        Some(names) => {
            let of = |mark: char| -> Vec<&str> {
                names.iter().filter_map(|n| n.strip_prefix(mark)).collect()
            };
            let (classes, ids) = (of('.'), of('#'));
            lists
                .iter()
                .flat_map(|l| l.hide_named(&page, &classes, &ids))
                .map(|s| escaped(&s))
                .collect()
        }
    };
    let more = !page.no_generic && !lists.is_empty();
    if !hide.is_empty() || (names.is_none() && !more) {
        in_world(
            v,
            context,
            "function (s, more) { foxliteHide(s, more) }",
            json!([{ "value": hide }, { "value": more }]),
        );
    }
}

/// The tab goes to another page.
pub fn next_page(v: &View) {
    v.blocker.contexts.borrow_mut().clear();
}

/// The frame at `url` was refused and stays empty (`requests.rs`). Other
/// browsers say `load` then, and some pages wait for it.
pub fn refused_frame(v: &View, url: &str) {
    for context in v.blocker.contexts.borrow().iter() {
        in_world(
            v,
            *context,
            "function (url) { foxliteRefused(url) }",
            json!([{ "value": url }]),
        );
    }
}

const PROCEDURES: &str = include_str!("procedures.js");

fn in_world(v: &View, context: i64, function: &str, args: serde_json::Value) {
    cdp::tell(
        v,
        "Runtime.callFunctionOn",
        json!({
            "functionDeclaration": function.trim_end().trim_end_matches(';'),
            "arguments": args,
            "executionContextId": context,
            "silent": true,
        }),
    );
}

/// `.name` or `#name` as a selector. (A name can't start with a digit.)
fn escaped(name: &str) -> String {
    let (mark, rest) = name.split_at(1);
    match rest.chars().next() {
        Some(c) if c.is_ascii_digit() => {
            format!("{mark}\\{:x} {}", c as u32, &rest[1..])
        }
        _ => name.to_string(),
    }
}
