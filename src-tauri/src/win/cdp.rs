//! The DevTools protocol, for what WebView2 has no call of its own for.

use std::rc::Rc;

use serde_json::Value;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2CallDevToolsProtocolMethodCompletedHandler, ICoreWebView2_11,
};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, DevToolsProtocolEventReceivedEventHandler,
};

use super::{text, View, Wide};

/// Call `method`; `done` gets its result, or `None` if it failed.
pub fn call(view: &View, method: &str, args: Value, done: impl FnOnce(Option<Value>) + 'static) {
    ask(view, method, args, move |r| done(r.ok()));
}

/// [`call`], with what went wrong. (`done` is dropped unasked if the web
/// view goes meanwhile.)
pub fn ask(
    view: &View,
    method: &str,
    args: Value,
    done: impl FnOnce(Result<Value, String>) + 'static,
) {
    super::memory::wake(view);
    let (name, args) = (Wide::new(method), Wide::new(&args.to_string()));
    let handler = answered(method, done);
    let _ = unsafe {
        view.core
            .CallDevToolsProtocolMethod(name.p(), args.p(), &handler)
    };
}

fn answered(
    method: &str,
    done: impl FnOnce(Result<Value, String>) + 'static,
) -> ICoreWebView2CallDevToolsProtocolMethodCompletedHandler {
    let what = method.to_string();
    CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, json| {
        let said = serde_json::from_str::<Value>(&json);
        done(match (result, said) {
            (Ok(()), Ok(said)) => Ok(said),
            (Ok(()), Err(e)) => Err(format!("{what}: {e}")),
            (Err(e), said) => {
                crate::dbg_log!("{what}: {e} {json}");
                let why = said
                    .ok()
                    .and_then(|s| s["message"].as_str().map(str::to_string));
                Err(why.unwrap_or_else(|| format!("{what}: {e}")))
            }
        });
        Ok(())
    }))
}

/// Call `method` and take no notice of what comes of it.
pub fn tell(view: &View, method: &str, args: Value) {
    call(view, method, args, |_| {});
}

/// [`tell`], to a worker or frame the protocol has attached to.
pub fn tell_target(view: &View, session: &str, method: &str, args: Value) {
    let Some(core) = view.as_::<ICoreWebView2_11>() else {
        return;
    };
    let (session, name) = (Wide::new(session), Wide::new(method));
    let args = Wide::new(&args.to_string());
    let _ = unsafe {
        core.CallDevToolsProtocolMethodForSession(
            session.p(),
            name.p(),
            args.p(),
            &answered(method, |_| {}),
        )
    };
}

/// Have `f` hear of `event` (once per view and event: a second listener for
/// the same event is ignored).
pub fn on(view: &Rc<View>, event: &'static str, f: impl Fn(&Value) + 'static) {
    if !view.cdp.borrow_mut().insert(event) {
        return;
    }
    let name = Wide::new(event);
    let Ok(receiver) = (unsafe { view.core.GetDevToolsProtocolEventReceiver(name.p()) }) else {
        return;
    };
    let handler = DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
        if let Some(args) = args {
            let json = text(|p| unsafe { args.ParameterObjectAsJson(p) });
            if let Ok(v) = serde_json::from_str(&json) {
                f(&v);
            }
        }
        Ok(())
    }));
    let mut token = 0;
    let _ = unsafe { receiver.add_DevToolsProtocolEventReceived(&handler, &mut token) };
}
