//! An agent's tab with the owner's logins stays off this computer and the
//! local network (`agent::policy::may_load`). `requests.rs` stops its
//! requests; here is what WebView2 doesn't tell of: sockets. A script of ours
//! refuses those, in every frame — and in every worker, which the DevTools
//! protocol holds back until it has the script.

use std::rc::Rc;

use serde_json::{json, Value};
use webview2_com::AddScriptToExecuteOnDocumentCreatedCompletedHandler;

use super::{cdp, View, Wide};

const SCRIPT: &str = include_str!("local_sockets.js");

/// Keep `v` off it, from its next document on.
pub(super) fn keep_out(v: &Rc<View>) {
    let script = Wide::new(SCRIPT);
    let added =
        AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|_, _| Ok(())));
    let _ = unsafe {
        v.core
            .AddScriptToExecuteOnDocumentCreated(script.p(), &added)
    };
    let label = v.label.clone();
    cdp::on(v, "Target.attachedToTarget", move |what| {
        if let Some(v) = super::view(&label) {
            attached(&v, what);
        }
    });
    cdp::tell(v, "Target.setAutoAttach", attach());
}

fn attach() -> Value {
    json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true })
}

/// A worker, or a frame with a process of its own (whose workers it tells
/// of): it waits for us.
fn attached(v: &View, what: &Value) {
    let Some(session) = what["sessionId"].as_str() else {
        return;
    };
    let tell = |method: &str, args: Value| cdp::tell_target(v, session, method, args);
    let kind = what["targetInfo"]["type"].as_str().unwrap_or_default();
    if kind.ends_with("worker") {
        tell("Runtime.evaluate", json!({ "expression": SCRIPT }));
    }
    tell("Target.setAutoAttach", attach());
    tell("Runtime.runIfWaitingForDebugger", json!({}));
}
