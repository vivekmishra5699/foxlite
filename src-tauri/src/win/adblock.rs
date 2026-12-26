//! Ad and tracker blocking: the lists (`blocklist`), read into
//! [`matcher::List`]s off the main thread, asked about every request
//! (`requests.rs`) and about what to hide in every page (`hide.js`).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use serde_json::json;
use tauri::AppHandle;
use url::Url;

use super::matcher::{kind, List, Request};
use super::{cdp, in_background, Kind, View};
use crate::blocklist::{refresh, RuleSet, CATEGORY_SECURITY};
use crate::native::BlockerStatus;

/// What a web view has switched on.
#[derive(Default)]
pub struct Attached {
    categories: RefCell<HashSet<String>>,
}

type Lists = Arc<Vec<List>>;

thread_local! {
    static LISTS: RefCell<Option<Lists>> = const { RefCell::new(None) };
    static STATUS: Cell<BlockerStatus> = const { Cell::new(BlockerStatus::Compiling) };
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
        },
    );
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

fn host_of(url: &str) -> String {
    Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default()
}

/// Is this request of a page in `v` to be blocked? `kind`: see
/// [`matcher::kind`](kind).
pub fn blocks(v: &View, url: &str, kind: u16) -> bool {
    let Some(lists) = LISTS.with(|l| l.borrow().clone()) else {
        return false;
    };
    // The page's own document, or something for the page that is there.
    let heading = v.nav.heading();
    let own = kind == kind::DOCUMENT && heading.as_deref().is_some_and(|h| h == url);
    let page = if own {
        host_of(url)
    } else {
        host_of(&v.nav.page())
    };
    let kind = match (own, v.kind) {
        (true, Kind::Popup) => kind::DOCUMENT | kind::POPUP,
        _ => kind,
    };
    let Some(request) = Request::new(url, &page, kind) else {
        return false;
    };
    let ads = super::privacy::blocking_on(&page, v.private);
    lists
        .iter()
        .any(|l| in_use(v, l, ads) && l.blocks(&request))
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

/// `hide.js` in the frame `context` reports names (none: it just started).
pub fn seen(v: &Rc<View>, payload: &str, context: i64) {
    let Some(lists) = LISTS.with(|l| l.borrow().clone()) else {
        return;
    };
    let Ok(names) = serde_json::from_str::<Vec<String>>(payload) else {
        return;
    };
    // (A frame's own document starts when the page's is long there; the
    // page's own may be a moment ahead of the news that it is.)
    let url = v.nav.heading().unwrap_or_else(|| v.nav.page());
    let host = host_of(&url);
    let Some(page) = Request::new(&url, &host, kind::DOCUMENT) else {
        return;
    };
    let ads = super::privacy::blocking_on(&host, v.private);
    let mut hide: Vec<&str> = Vec::new();
    for l in lists.iter().filter(|l| in_use(v, l, ads)) {
        if names.is_empty() {
            l.hide_on(&page, &mut hide);
        } else {
            l.hide_named(&page, &names, &mut hide);
        }
    }
    if hide.is_empty() {
        return;
    }
    // Class names and ids may hold what CSS has a meaning for.
    let hide: Vec<String> = if names.is_empty() {
        hide.into_iter().map(str::to_string).collect()
    } else {
        hide.into_iter().map(escaped).collect()
    };
    cdp::tell(
        v,
        "Runtime.callFunctionOn",
        json!({
            "functionDeclaration": "function (s) { foxliteHide(s) }",
            "arguments": [{ "value": hide }],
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
