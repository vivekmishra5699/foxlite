//! Find in page: Chromium's own, with Foxlite's find bar instead of its.

use std::cell::RefCell;
use std::rc::Rc;

use tauri::Webview;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    FindActiveMatchIndexChangedEventHandler, FindMatchCountChangedEventHandler,
    FindStartCompletedHandler,
};
use windows::core::Interface;

use super::{of, value, view, View, Wide};
use crate::native::FindHook;

#[derive(Default)]
pub struct Find(RefCell<State>);

#[derive(Default)]
struct State {
    session: Option<ICoreWebView2Find>,
    query: String,
}

thread_local! {
    static HOOK: RefCell<Option<Rc<FindHook>>> = const { RefCell::new(None) };
}

pub fn set_hook(hook: FindHook) {
    HOOK.with(|h| *h.borrow_mut() = Some(Rc::new(hook)));
}

/// Tell the find bar.
fn tell(label: &str) {
    let Some(session) = view(label).and_then(|v| v.find.0.borrow().session.clone()) else {
        return;
    };
    let count = value(|p| unsafe { session.MatchCount(p) }).max(0) as usize;
    let at = value(|p| unsafe { session.ActiveMatchIndex(p) });
    // (Counted from 1.)
    let index = if count == 0 { -1 } else { at as isize - 1 };
    if let Some(hook) = HOOK.with(|h| h.borrow().clone()) {
        hook(label, count, index);
    }
}

fn session(v: &Rc<View>) -> Option<ICoreWebView2Find> {
    if let Some(s) = v.find.0.borrow().session.clone() {
        return Some(s);
    }
    let session = unsafe { v.as_::<ICoreWebView2_28>()?.Find() }.ok()?;
    let mut token = 0;
    let label = v.label.clone();
    let count = FindMatchCountChangedEventHandler::create(Box::new(move |_, _| {
        tell(&label);
        Ok(())
    }));
    let label = v.label.clone();
    let index = FindActiveMatchIndexChangedEventHandler::create(Box::new(move |_, _| {
        tell(&label);
        Ok(())
    }));
    unsafe {
        session.add_MatchCountChanged(&count, &mut token).ok()?;
        session
            .add_ActiveMatchIndexChanged(&index, &mut token)
            .ok()?;
    }
    v.find.0.borrow_mut().session = Some(session.clone());
    Some(session)
}

/// Find `query`, or the next (last) one of it. False: this WebView2 can't.
pub fn find(webview: &Webview, query: &str, backwards: bool) -> bool {
    let Some(v) = of(webview) else {
        return false;
    };
    if query.is_empty() {
        done(webview);
        return true;
    }
    let Some(session) = session(&v) else {
        return false;
    };
    let again = v.find.0.borrow().query == query;
    let result = unsafe {
        if again && backwards {
            session.FindPrevious()
        } else if again {
            session.FindNext()
        } else {
            start(&v, &session, query)
        }
    };
    if result.is_ok() {
        v.find.0.borrow_mut().query = query.to_string();
    }
    result.is_ok()
}

unsafe fn start(
    v: &Rc<View>,
    session: &ICoreWebView2Find,
    query: &str,
) -> windows::core::Result<()> {
    let options = v
        .env
        .cast::<ICoreWebView2Environment15>()?
        .CreateFindOptions()?;
    options.SetFindTerm(Wide::new(query).p())?;
    options.SetShouldHighlightAllMatches(true)?;
    options.SetSuppressDefaultFindDialog(true)?;
    let label = v.label.clone();
    session.Start(
        &options,
        &FindStartCompletedHandler::create(Box::new(move |_| {
            tell(&label);
            Ok(())
        })),
    )
}

pub fn done(webview: &Webview) {
    if let Some(v) = of(webview) {
        let session = v.find.0.borrow().session.clone();
        v.find.0.borrow_mut().query.clear();
        if let Some(s) = session {
            let _ = unsafe { s.Stop() };
        }
    }
}

/// Another page came up: a query starts over on it.
pub fn moved(v: &View) {
    v.find.0.borrow_mut().query.clear();
}
