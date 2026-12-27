//! A new page takes the place of the one on screen without a flash.
//!
//! A web view that was just made shows nothing for a while: it has a process
//! to start, a page to load and to paint. So it is made beside the window,
//! goes *under* the page that is there, and that one stays until the new one
//! has painted — or until it takes too long: then an empty page in the
//! window's colour says that something is coming. The same goes for a tab
//! that was opened behind and is looked at for the first time: WebView2 paints
//! nothing nobody sees. Main thread.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use serde_json::json;
use tauri::{AppHandle, Webview};
use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2Controller2, COREWEBVIEW2_COLOR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::Interface;

use super::{after, cdp, later, top_window, view, views, Kind, View};

/// How long the page before stays at most: for a page of Foxlite's own…
const OWN: Duration = Duration::from_millis(700);
/// …and for a site, which may be slow.
const SITE: Duration = Duration::from_millis(300);

/// Settles once the page shows something. (`foxliteReady`: a page of
/// Foxlite's own knows best when it is complete.)
const PAINTED: &str = "(async () => {
  const own = location.hostname === 'tauri.localhost';
  const frame = () => new Promise((r) => requestAnimationFrame(r));
  await new Promise((r) => {
    if (document.readyState === 'complete') return r();
    document.addEventListener('DOMContentLoaded', r, { once: true });
    if (!own) new PerformanceObserver((_, o) => (o.disconnect(), r())).observe({ type: 'paint', buffered: true });
  });
  if (own) await window.foxliteReady;
  await frame();
  await frame();
})()";

/// Something to do once a page is out of sight.
type Then = Box<dyn FnOnce(&AppHandle)>;

struct Handover {
    id: u64,
    coming: String,
    /// What stays on the screen meanwhile.
    before: Vec<String>,
    then: Vec<Then>,
}

/// How far a tab's view has come.
#[derive(Default)]
pub struct Stage {
    /// It shows the window's colour where its page says nothing about its own:
    /// until its first page is there. A site's counts on white.
    tinted: Cell<bool>,
    /// It has a page.
    loaded: Cell<bool>,
    /// The layout has shown it.
    seen: Cell<bool>,
    /// Its page is one of Foxlite's own.
    own: Cell<bool>,
}

impl Handover {
    /// Another tab came to the front before the page had painted: it is still
    /// to be seen for the first time. What is left to do.
    fn cut_short(self) -> Vec<Then> {
        if let Some(v) = view(&self.coming) {
            v.stage.seen.set(false);
        }
        self.then
    }
}

thread_local! {
    /// By window.
    static NOW: RefCell<HashMap<isize, Handover>> = RefCell::new(HashMap::new());
    static LAST: Cell<u64> = const { Cell::new(0) };
}

/// Foxlite quits.
pub(super) fn leave() {
    drop(NOW.take());
}

fn on_screen(window: HWND) -> Vec<String> {
    let tabs = views().into_iter().filter(|v| v.kind == Kind::Tab);
    tabs.filter(|v| v.stage.seen.get() && v.is_laid_out() && top_window(v) == window)
        .map(|v| v.label.clone())
        .collect()
}

/// `webview` was just made for a tab, in the window's colour. `own`: it opens
/// on a page of Foxlite's own.
pub fn made(webview: &Webview, own: bool) {
    if let Some(v) = super::of(webview) {
        v.stage.tinted.set(true);
        v.stage.own.set(own);
    }
}

/// The layout is about to show `shown` in `window`. One that was never seen
/// goes under what is there, until it has painted.
pub fn begin(window: HWND, shown: &[String]) {
    for v in shown.iter().filter_map(|l| view(l)) {
        if v.kind == Kind::Tab && !v.stage.seen.get() {
            begin_with(window, &v);
        }
    }
}

fn begin_with(window: HWND, v: &Rc<View>) {
    let key = window.0 as isize;
    let before: Vec<String> = {
        // Two in a row: the first of them hasn't painted yet.
        let unseen = NOW.with(|n| n.borrow().get(&key).map(|h| h.coming.clone()));
        let all = on_screen(window).into_iter();
        all.filter(|l| *l != v.label && Some(l) != unseen.as_ref())
            .collect()
    };
    v.stage.seen.set(true);
    if before.is_empty() {
        return;
    }
    let how = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    let _ = unsafe { SetWindowPos(v.container(), Some(HWND_BOTTOM), 0, 0, 0, 0, how) };
    let id = LAST.with(|l| {
        l.set(l.get() + 1);
        l.get()
    });
    NOW.with(|n| {
        let mut n = n.borrow_mut();
        let then = n.remove(&key).map(Handover::cut_short);
        let mine = Handover {
            id,
            coming: v.label.clone(),
            before,
            then: then.unwrap_or_default(),
        };
        n.insert(key, mine);
    });
    let longest = if v.stage.own.get() { OWN } else { SITE };
    after(longest, move || finish(id));
    if v.stage.loaded.get() {
        when_painted(v, id);
    }
}

/// `id` is over as soon as `v` shows its page.
fn when_painted(v: &Rc<View>, id: u64) {
    let how = json!({ "expression": PAINTED, "awaitPromise": true, "silent": true });
    cdp::call(v, "Runtime.evaluate", how, move |_| {
        later(move || finish(id))
    });
}

/// What stays in `window` although the layout has no place for it, while
/// `shown` is what it has. (Another tab came to the front: it is over.)
pub fn kept(window: HWND, shown: &[String]) -> Vec<String> {
    let over = NOW.with(|n| {
        let mut n = n.borrow_mut();
        let window = window.0 as isize;
        match n.get(&window) {
            Some(h) if shown.contains(&h.coming) => Ok(h.before.clone()),
            Some(_) => Err(n.remove(&window)),
            None => Ok(Vec::new()),
        }
    });
    match over {
        Ok(before) => before,
        Err(gone) => {
            // (Not now: the state is locked.)
            let then = gone.map(Handover::cut_short).unwrap_or_default();
            later(move || run(then));
            Vec::new()
        }
    }
}

/// Do `then` when `label` is out of sight: at once, unless it is what stays
/// until another page has painted.
pub fn when_gone(app: &AppHandle, label: &str, then: impl FnOnce(&AppHandle) + 'static) {
    let then: Then = Box::new(then);
    let now = NOW.with(|n| {
        let mut n = n.borrow_mut();
        match n.values_mut().find(|h| h.before.iter().any(|l| l == label)) {
            Some(h) => {
                h.then.push(then);
                None
            }
            None => Some(then),
        }
    });
    if let Some(then) = now {
        then(app);
    }
}

/// A page has come up in `v`.
pub(super) fn came(v: &Rc<View>, own: bool) {
    v.stage.loaded.set(true);
    v.stage.own.set(own);
    if !own && v.stage.tinted.replace(false) {
        let white = COREWEBVIEW2_COLOR {
            A: 255,
            R: 255,
            G: 255,
            B: 255,
        };
        if let Ok(c) = v.controller.cast::<ICoreWebView2Controller2>() {
            let _ = unsafe { c.SetDefaultBackgroundColor(white) };
        }
    }
    let id = NOW.with(|n| {
        let n = n.borrow();
        let mut all = n.values();
        all.find(|h| h.coming == v.label).map(|h| h.id)
    });
    if let Some(id) = id {
        when_painted(v, id);
    }
}

/// The new page is there: the one before can go.
fn finish(id: u64) {
    let done = NOW.with(|n| {
        let mut n = n.borrow_mut();
        let window = n.iter().find(|(_, h)| h.id == id).map(|(w, _)| *w);
        window.and_then(|w| n.remove(&w))
    });
    let Some(done) = done else { return };
    if let Some(app) = super::app() {
        crate::layout::relayout(app);
    }
    run(done.then);
}

fn run(then: Vec<Then>) {
    if let Some(app) = super::app() {
        then.into_iter().for_each(|f| f(app));
    }
}
