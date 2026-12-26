//! Closing a tab: its page may object first ("Leave this page?").
//!
//! `Page.close` has Chromium run the page's `beforeunload`. It agrees by
//! `WindowCloseRequested`; an objection is a dialog of WebView2's own, whose
//! coming and going the DevTools protocol tells of.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use serde_json::json;
use tauri::{Manager, Webview};
use webview2_com::WindowCloseRequestedEventHandler;

use super::{cdp, dialogs, flag, later, native, view, Kind, View};

/// (More than any view has handlers.)
const NUMBERED: i64 = 1000;

#[derive(Default)]
pub struct Closing {
    /// The page was asked and hasn't answered.
    asked: Cell<bool>,
    /// A dialog of the page's is up (`alert`, "Leave this page?", …): what
    /// its text field starts with.
    dialog: RefCell<Option<String>>,
}

pub fn attach(v: &Rc<View>) {
    let label = v.label.clone();
    let handler = WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
        // It agreed, or closed itself.
        let Some(v) = view(&label) else {
            return Ok(());
        };
        v.closing.asked.set(false);
        let (label, kind) = (label.clone(), v.kind);
        later(move || {
            if kind == Kind::Popup {
                let popup = super::app().and_then(|app| app.get_webview_window(&label));
                if let Some(w) = popup {
                    let _ = w.close();
                }
            } else if let Some(h) = native::hooks() {
                (h.close_tab)(&label);
            }
        });
        Ok(())
    }));
    let mut token = 0;
    let _ = unsafe { v.core.add_WindowCloseRequested(&handler, &mut token) };
    // wry takes the web view away at once then, with the downloads that
    // started in it (`downloads::park`). Handlers are numbered as they come,
    // so its own is one of those before ours.
    for before in 1..token.min(NUMBERED) {
        let _ = unsafe { v.core.remove_WindowCloseRequested(before) };
    }

    cdp::tell(v, "Page.enable", json!({}));
    let label = v.label.clone();
    cdp::on(v, "Page.javascriptDialogOpening", move |e| {
        // (An agent's page asks the agent: `agent.rs`.)
        let Some(v) = view(&label).filter(|v| !v.is_agents()) else {
            return;
        };
        let leaving = e["type"] == "beforeunload";
        if !leaving && !flag(|p| unsafe { v.controller.IsVisible(p) }) {
            // Nobody sees it: a tab in the background doesn't get to ask.
            return cdp::tell(
                &v,
                "Page.handleJavaScriptDialog",
                json!({ "accept": false }),
            );
        }
        let text = e["defaultPrompt"].as_str().unwrap_or_default();
        *v.closing.dialog.borrow_mut() = Some(text.to_string());
        if leaving && v.closing.asked.get() {
            let label = label.clone();
            later(move || {
                if let Some(h) = native::hooks() {
                    (h.reveal_tab)(&label);
                }
            });
        }
    });
    let label = v.label.clone();
    cdp::on(v, "Page.javascriptDialogClosed", move |e| {
        let Some(v) = view(&label) else {
            return;
        };
        v.closing.dialog.take();
        if e["result"] == false && v.closing.asked.replace(false) {
            let label = label.clone();
            later(move || {
                if let Some(h) = native::hooks() {
                    (h.close_cancelled)(&label);
                }
            });
        }
    });
}

/// Ask the page to close. False: its answer comes later.
pub fn try_close(webview: &Webview) -> bool {
    let Some(v) = super::of(webview) else {
        return true;
    };
    if v.nav.is_blank() || v.nav.own().is_some() {
        return true;
    }
    v.closing.asked.set(true);
    cdp::tell(&v, "Page.close", json!({}));
    false
}

/// Is a question up that belongs to this view?
pub fn asking(webview: &Webview) -> bool {
    let page = super::of(webview).is_some_and(|v| v.closing.dialog.borrow().is_some());
    page || dialogs::up_for(webview.label())
}

/// It is about to be closed whatever is up: nobody is waiting for answers.
pub fn abort(webview: &Webview) {
    dialogs::put_away(webview.label());
    answer(webview, false);
}

/// Press a button of the page's dialog, if there is one.
pub fn answer(webview: &Webview, ok: bool) {
    let Some(v) = super::of(webview) else {
        return;
    };
    let text = v.closing.dialog.borrow().clone();
    if let Some(text) = text {
        cdp::tell(
            &v,
            "Page.handleJavaScriptDialog",
            json!({ "accept": ok, "promptText": text }),
        );
    }
}
