//! Scripts that are in a page before its own run: how they get there, and the
//! ones the block lists have for a site (`engine::List::scripts`).
//!
//! There are two ways to hand one over, and neither reaches every page.
//! WebView2's own reaches all frames, those of other sites too, but not the
//! page that a new tab is loading already; the DevTools protocol's reaches
//! that one, but no frame of another site.
//!
//! Both take a script for every page to come, not for one. So a site's comes
//! just before its page does ([`prepare`]), looks first where it is, and goes
//! again after the page. The page itself gets it one way, its frames the
//! other: never twice.
//!
//! It is in time if it is handed over while the load is starting, and only
//! then: the engine says that it has it when the page is on its way, but by
//! then takes none for that page any more. And if the very first load of a
//! web view is called off, the next one gets nothing that was added since:
//! the engine keeps what it made ready. An empty page in between clears that
//! up (`nav::starting`, `history::go_through`).

use std::cell::RefCell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use serde_json::json;
use webview2_com::AddScriptToExecuteOnDocumentCreatedCompletedHandler;

use super::{adblock, cdp, later, view, View, Wide};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Way {
    DevTools,
    WebView,
}

/// Have `source` run in every page from the next one on. `done` gets the
/// view and the name to take it away by (`None`: the engine won't have it),
/// or isn't called if the view is gone.
pub fn add(
    v: &View,
    way: Way,
    source: &str,
    done: impl FnOnce(&Rc<View>, Option<String>) + 'static,
) {
    let label = v.label.clone();
    let done = move |id: Option<String>| {
        later(move || {
            if let Some(v) = view(&label) {
                done(&v, id);
            }
        });
    };
    if way == Way::DevTools {
        return cdp::call(
            v,
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": source }),
            move |r| done(r.and_then(|r| Some(r["identifier"].as_str()?.to_string()))),
        );
    }
    let source = Wide::new(source);
    let done =
        AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(move |r, id| {
            done(r.is_ok().then_some(id));
            Ok(())
        }));
    let _ = unsafe {
        v.core
            .AddScriptToExecuteOnDocumentCreated(source.p(), &done)
    };
}

pub fn take_away(v: &View, way: Way, id: &str) {
    if way == Way::DevTools {
        let method = "Page.removeScriptToEvaluateOnNewDocument";
        return cdp::tell(v, method, json!({ "identifier": id }));
    }
    let id = Wide::new(id);
    let _ = unsafe { v.core.RemoveScriptToExecuteOnDocumentCreated(id.p()) };
}

// ---- the block lists' ---------------------------------------------------------------

#[derive(Default)]
pub struct Planted(RefCell<State>);

#[derive(Default)]
struct State {
    scripts: Vec<Script>,
    last: u64,
    /// Grows with every page the tab goes to.
    page: u64,
}

struct Script {
    number: u64,
    way: Way,
    host: String,
    /// Of its source's lines.
    hash: u64,
    /// The last page that had a use for it.
    page: u64,
    /// `None`: the engine hasn't said its name yet.
    id: Option<String>,
}

/// The tab goes to another page.
pub fn next_page(v: &View) {
    v.scripts.0.borrow_mut().page += 1;
}

/// A page (`top`) or a frame at `url` is about to load.
pub fn prepare(v: &Rc<View>, url: &str, top: bool) {
    let host = super::adblock::host_of(url);
    if host.is_empty() || !url.starts_with("http") {
        return;
    }
    let code = adblock::scripts(v, url, top);
    // (The engine puts the same scripts in another order each time.)
    let hash = {
        let mut lines: Vec<&str> = code.lines().collect();
        lines.sort_unstable();
        let mut h = DefaultHasher::new();
        lines.hash(&mut h);
        h.finish()
    };
    // (A page's empty frames count as the site's own.)
    let ways = [Way::DevTools, Way::WebView];
    for way in ways.into_iter().filter(|w| top || *w == Way::WebView) {
        let (old, number) = {
            let mut s = v.scripts.0.borrow_mut();
            let page = s.page;
            let at = s
                .scripts
                .iter()
                .position(|x| x.way == way && x.host == host);
            if let Some(same) = at.map(|i| &mut s.scripts[i]).filter(|x| x.hash == hash) {
                same.page = page;
                continue;
            }
            // (One without a name yet goes when it has one: `added`.)
            let old = at.and_then(|i| s.scripts.remove(i).id);
            s.last += 1;
            let number = s.last;
            if !code.is_empty() {
                s.scripts.push(Script {
                    number,
                    way,
                    host: host.clone(),
                    hash,
                    page,
                    id: None,
                });
            }
            (old, number)
        };
        if let Some(id) = old {
            take_away(v, way, &id);
        }
        if !code.is_empty() {
            let source = only_at(&host, way, &code);
            add(v, way, &source, move |v, id| added(v, way, number, id));
        }
    }
}

fn added(v: &Rc<View>, way: Way, number: u64, id: Option<String>) {
    let unwanted = {
        let mut s = v.scripts.0.borrow_mut();
        let at = s.scripts.iter().position(|x| x.number == number);
        match (at, id) {
            (Some(i), Some(id)) => {
                s.scripts[i].id = Some(id);
                None
            }
            (Some(i), None) => {
                crate::dbg_log!("{}: a site's script was refused", v.label);
                s.scripts.remove(i);
                None
            }
            (None, id) => id,
        }
    };
    if let Some(id) = unwanted {
        take_away(v, way, &id);
    }
}

/// A page is there: what only the ones before it needed can go.
pub fn tidy(v: &View) {
    let old: Vec<Script> = {
        let mut s = v.scripts.0.borrow_mut();
        let page = s.page;
        let (keep, old) = std::mem::take(&mut s.scripts)
            .into_iter()
            .partition(|x| x.page == page || x.id.is_none());
        s.scripts = keep;
        old
    };
    for x in old {
        if let Some(id) = x.id {
            take_away(v, x.way, &id);
        }
    }
}

/// `code`, but only in pages (or, the other way, frames) of `host`.
fn only_at(host: &str, way: Way, code: &str) -> String {
    let host = serde_json::Value::from(host);
    let here = match way {
        Way::DevTools => format!("if (window !== top || location.hostname !== {host}) return;"),
        // (An empty frame is its parent's.)
        Way::WebView => format!(
            "if (window === top) return;\n\
             let host = location.hostname;\n\
             try {{\n\
             for (let w = window; !host && w !== top; host = w.location.hostname) w = w.parent;\n\
             }} catch {{}}\n\
             if (host !== {host}) return;"
        ),
    };
    format!("(() => {{\n{here}\n{code}\n}})();")
}
