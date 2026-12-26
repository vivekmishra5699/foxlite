//! Fingerprinting protection. Chromium has nothing like WebKit's, so it is a
//! script of ours in every page (`fingerprint.js`), with a secret of its own
//! for every tab.
//!
//! It is handed over in two ways. WebView2's own reaches every frame, those of
//! other sites too, but not the page that a new tab is loading already; the
//! DevTools protocol's reaches that one. Where both do, the second one to run
//! sees the first and leaves it at that.
//!
//! Neither reaches workers: what a page's background scripts see is the real
//! thing.

use std::cell::RefCell;

use serde_json::json;
use webview2_com::AddScriptToExecuteOnDocumentCreatedCompletedHandler;

use super::{cdp, later, view, View, Wide};

#[derive(Default)]
pub struct Protection(RefCell<State>);

#[derive(Default)]
struct State {
    on: bool,
    /// With this tab's secret, once it was needed.
    source: String,
    ways: [Script; 2],
}

const WAYS: [Way; 2] = [Way::DevTools, Way::WebView];

#[derive(Clone, Copy, PartialEq)]
enum Way {
    DevTools,
    WebView,
}

#[derive(Default)]
enum Script {
    #[default]
    None,
    /// The engine hasn't said its name yet.
    Coming,
    There(String),
}

/// From the next page on.
pub fn set(v: &View, on: bool) {
    v.protection.0.borrow_mut().on = on;
    for way in WAYS {
        settle(v, way);
    }
}

fn settle(v: &View, way: Way) {
    let (script, source) = {
        let mut p = v.protection.0.borrow_mut();
        if p.on && p.source.is_empty() {
            p.source = source();
        }
        let (on, source) = (p.on, p.source.clone());
        let now = &mut p.ways[way as usize];
        match (on, &now) {
            (true, Script::None) => (std::mem::replace(now, Script::Coming), source),
            (false, Script::There(_)) => (std::mem::take(now), source),
            _ => return,
        }
    };
    match script {
        Script::There(id) => take_away(v, way, &id),
        _ => add(v, way, &source),
    }
}

/// The engine has the script, under this name, or won't have it.
fn added(label: &str, way: Way, id: Option<String>) {
    let (Some(v), Some(id)) = (view(label), id) else {
        crate::dbg_log!("{label}: no fingerprinting protection");
        return;
    };
    v.protection.0.borrow_mut().ways[way as usize] = Script::There(id);
    settle(&v, way);
}

fn add(v: &View, way: Way, source: &str) {
    let label = v.label.clone();
    if way == Way::DevTools {
        return cdp::call(
            v,
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": source }),
            move |r| {
                let id = r.and_then(|r| Some(r["identifier"].as_str()?.to_string()));
                later(move || added(&label, way, id));
            },
        );
    }
    let source = Wide::new(source);
    let done =
        AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(move |r, id| {
            later(move || added(&label, way, r.is_ok().then_some(id)));
            Ok(())
        }));
    let _ = unsafe {
        v.core
            .AddScriptToExecuteOnDocumentCreated(source.p(), &done)
    };
}

fn take_away(v: &View, way: Way, id: &str) {
    if way == Way::DevTools {
        let method = "Page.removeScriptToEvaluateOnNewDocument";
        return cdp::tell(v, method, json!({ "identifier": id }));
    }
    let id = Wide::new(id);
    let _ = unsafe { v.core.RemoveScriptToExecuteOnDocumentCreated(id.p()) };
}

fn source() -> String {
    let mut secret = [[0u8; 4]; 4];
    let _ = getrandom::fill(secret.as_flattened_mut());
    let numbers = secret.map(|c| i32::from_ne_bytes(c).to_string());
    let script = include_str!("fingerprint.js").trim_end();
    format!("{script}({});", numbers.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tab_has_its_own_secret() {
        let (a, b) = (source(), source());
        assert_ne!(a, b);
        let call = a.rsplit_once("})(").map(|(_, c)| c.to_string());
        let numbers = call.unwrap_or_default();
        assert!(numbers.ends_with(");"), "{numbers}");
        assert_eq!(numbers.split(", ").count(), 4);
    }
}
