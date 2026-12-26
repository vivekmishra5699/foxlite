//! What a page asks to use: a decision saved for the site answers, else the
//! owner does. (Without this wry would have WebView2 ask, which keeps the
//! answers to itself, out of Foxlite's site settings.)

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use url::Url;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::PermissionRequestedEventHandler;
use windows::core::Interface;

use super::{after, dialogs, flag, native, text, top_window, value, view, View};
use crate::native::Permission;

struct Asked {
    host: String,
    what: Permission,
    args: ICoreWebView2PermissionRequestedEventArgs,
    deferral: ICoreWebView2Deferral,
}

thread_local! {
    /// Tab → what its page asked for in this moment. (Camera and microphone
    /// come one after the other: one question for both.)
    static WAITING: RefCell<HashMap<String, Vec<Asked>>> = RefCell::new(HashMap::new());
    /// Tab → the page that may use the camera or microphone.
    static CAPTURING: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

/// Foxlite quits.
pub(super) fn leave() {
    drop(WAITING.take());
}

pub fn attach(v: &Rc<View>) {
    let label = v.label.clone();
    let handler = PermissionRequestedEventHandler::create(Box::new(move |_, args| {
        if let (Some(v), Some(args)) = (view(&label), args) {
            requested(&v, args)?;
        }
        Ok(())
    }));
    let mut token = 0;
    let _ = unsafe { v.core.add_PermissionRequested(&handler, &mut token) };
}

fn requested(
    v: &Rc<View>,
    args: ICoreWebView2PermissionRequestedEventArgs,
) -> windows::core::Result<()> {
    unsafe {
        // Foxlite keeps the decisions.
        if let Ok(a) = args.cast::<ICoreWebView2PermissionRequestedEventArgs3>() {
            a.SetSavesInProfile(false)?;
        }
        // An agent's page gets none, whatever it is.
        if v.is_agents() {
            return args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY);
        }
        let what = match value(|p| args.PermissionKind(p)) {
            COREWEBVIEW2_PERMISSION_KIND_CAMERA => Permission::Camera,
            COREWEBVIEW2_PERMISSION_KIND_MICROPHONE => Permission::Microphone,
            COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION => Permission::Location,
            // Foxlite has no notifications; a site hears no at once.
            COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS => {
                return args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY);
            }
            // The rest is between WebView2 and the owner. (wry has let every
            // page read the clipboard by now.)
            _ => return args.SetState(COREWEBVIEW2_PERMISSION_STATE_DEFAULT),
        };
        let host = Url::parse(&text(|p| args.Uri(p)))
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_default();
        if host.is_empty() {
            return args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY);
        }
        let asked = Asked {
            host,
            what,
            deferral: args.GetDeferral()?,
            args,
        };
        let first = WAITING.with(|w| {
            let mut w = w.borrow_mut();
            let list = w.entry(v.label.clone()).or_default();
            list.push(asked);
            list.len() == 1
        });
        if first {
            let label = v.label.clone();
            after(Duration::from_millis(60), move || next(&label));
        }
        Ok(())
    }
}

/// Deal with what `label` waits for: the first, and what goes with it.
fn next(label: &str) {
    let list = WAITING
        .with(|w| w.borrow_mut().remove(label))
        .unwrap_or_default();
    let Some(v) = view(label) else {
        list.into_iter().for_each(|a| answer(a, false));
        return;
    };
    let mut rest = list.into_iter();
    let Some(first) = rest.next() else {
        return;
    };
    let device = |p| matches!(p, Permission::Camera | Permission::Microphone);
    let (with_it, later): (Vec<Asked>, Vec<Asked>) = rest.partition(|a| {
        a.host == first.host && (a.what == first.what || (device(a.what) && device(first.what)))
    });
    let what = if with_it.iter().any(|a| a.what != first.what) {
        Permission::CameraAndMicrophone
    } else {
        first.what
    };
    let host = first.host.clone();
    let mut these = vec![first];
    these.extend(with_it);
    let label = label.to_string();
    let done = move |yes: bool| {
        these.into_iter().for_each(|a| answer(a, yes));
        if !later.is_empty() {
            WAITING.with(|w| {
                w.borrow_mut()
                    .entry(label.clone())
                    .or_default()
                    .extend(later)
            });
            next(&label);
        }
    };
    decide(&v, host, what, done);
}

fn answer(a: Asked, yes: bool) {
    let state = if yes {
        COREWEBVIEW2_PERMISSION_STATE_ALLOW
    } else {
        COREWEBVIEW2_PERMISSION_STATE_DENY
    };
    unsafe {
        let _ = a.args.SetState(state);
        let _ = a.deferral.Complete();
    }
}

fn decide(v: &Rc<View>, host: String, what: Permission, done: impl FnOnce(bool) + 'static) {
    let label = v.label.clone();
    let page = v.nav.page();
    let done = {
        let label = label.clone();
        move |yes: bool| {
            if yes && what != Permission::Location {
                CAPTURING.with(|c| c.borrow_mut().insert(label, page));
            }
            done(yes);
        }
    };
    let Some(hk) = native::hooks() else {
        return done(false);
    };
    crate::dbg_log!(
        "permission request: {what:?} for {host} ({label}, private {})",
        v.private
    );
    if let Some(saved) = (hk.permission)(&label, &host, what, v.private) {
        return done(saved);
    }
    // A background tab doesn't get to put a prompt over another page.
    if !flag(|p| unsafe { v.controller.IsVisible(p) }) {
        return done(false);
    }
    let private = v.private;
    dialogs::ask(
        top_window(v),
        dialogs::Question {
            label: label.clone(),
            title: format!("Allow “{host}” to use {}?", what.describe()),
            text: "You can change this later from the padlock in the address bar.".into(),
            yes: "Allow".into(),
            no: "Don’t Allow".into(),
            tick: Some(("Remember for this site".into(), true)),
        },
        move |said| {
            if said.ticked && !said.put_away {
                (hk.remember_permission)(&label, &host, what, said.yes, private);
            }
            done(said.yes);
        },
    );
}

/// Was the page `label` shows let use the camera or microphone? (WebView2
/// doesn't say whether it does.)
pub fn capturing(label: &str) -> bool {
    let page = CAPTURING.with(|c| c.borrow().get(label).cloned());
    page.is_some_and(|p| view(label).is_some_and(|v| v.nav.page() == p))
}

pub fn forget(label: &str) {
    CAPTURING.with(|c| c.borrow_mut().remove(label));
    let left = WAITING.with(|w| w.borrow_mut().remove(label));
    left.into_iter().flatten().for_each(|a| answer(a, false));
}
