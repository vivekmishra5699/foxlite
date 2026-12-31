//! A new page takes the place of the one on screen without a flash.
//!
//! A web view that was just made shows nothing for a while: it has a process
//! to start, a page to load and to paint. So it is made beside the window,
//! goes *under* the page that is there, and that one stays until the new one
//! has painted — or until it takes too long: then an empty page in the
//! window's colour says that something is coming. The same goes for a tab
//! that was opened behind and is looked at for the first time: WebView2 paints
//! nothing nobody sees.
//!
//! Under a page one can see through (Foxlite's own are glass) it would be
//! seen, and so would the old one for a moment under the new. So whatever
//! follows such a page waits beside the window, and the two change places in
//! one go. Main thread.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use serde_json::json;
use tauri::{AppHandle, Webview};
use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2Controller2, COREWEBVIEW2_COLOR};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::Interface;

use super::{after, cdp, later, top_window, view, views, Kind, View};

/// How long the page before stays at most: for a page of Foxlite's own…
const OWN: Duration = Duration::from_millis(700);
/// …and for a site, which may be slow.
const SITE: Duration = Duration::from_millis(300);

/// Settles once the page shows something. (`foxliteReady`: a page of
/// Foxlite's own knows best when it is complete. What it painted before that
/// may be on the screen for a frame longer.)
const PAINTED: &str = "(async () => {
  const own = location.hostname === 'tauri.localhost';
  const frame = () => new Promise((r) => requestAnimationFrame(r));
  await new Promise((r) => {
    if (document.readyState === 'complete') return r();
    document.addEventListener('DOMContentLoaded', r, { once: true });
    if (!own) new PerformanceObserver((_, o) => (o.disconnect(), r())).observe({ type: 'paint', buffered: true });
  });
  if (own) {
    await window.foxliteReady;
    await frame();
  }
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
    /// One can see through what goes: where the new page is to be then, in
    /// the window's pixels, and which go.
    clear: bool,
    place: Option<RECT>,
    going: Vec<String>,
    then: Vec<Then>,
}

/// How far a tab's view has come.
#[derive(Default)]
pub struct Stage {
    /// The window is seen where its page says nothing about its own colour:
    /// until its first page is there, and in pages of Foxlite's own. A site's
    /// counts on white.
    clear: Cell<bool>,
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

/// `webview` was just made for a tab, with nothing behind its page. `own`: it
/// opens on a page of Foxlite's own.
pub fn made(webview: &Webview, own: bool) {
    if let Some(v) = super::of(webview) {
        v.stage.clear.set(true);
        v.stage.own.set(own);
    }
}

/// The layout is about to show `shown` in `window`. One that was never seen
/// goes under what is there, until it has painted; one that follows glass
/// waits aside.
pub fn begin(window: HWND, shown: &[String]) {
    let going = || on_screen(window).into_iter().filter(|l| !shown.contains(l));
    let clear = going().any(|l| view(&l).is_some_and(|v| v.stage.clear.get()));
    for v in shown.iter().filter_map(|l| view(l)) {
        // (A page that was here before shows what it did at once, nearly
        // always. On glass one sees when it doesn't.)
        let glass = clear || v.stage.clear.get();
        if v.kind == Kind::Tab && (!v.stage.seen.get() || (glass && !v.is_laid_out())) {
            begin_with(window, &v, clear);
        }
    }
}

fn begin_with(window: HWND, v: &Rc<View>, clear: bool) {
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
            clear,
            place: None,
            going: Vec::new(),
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

/// Has `label` to stay out of the window until it has painted? Then it is to
/// be at `place`.
pub fn waits_aside(label: &str, place: RECT) -> bool {
    NOW.with(|n| {
        let mut n = n.borrow_mut();
        let coming = n.values_mut().find(|h| h.clear && h.coming == label);
        coming.map(|h| h.place = Some(place)).is_some()
    })
}

/// What stays in `window` although the layout has no place for it, while
/// `shown` is what it has. (Another tab came to the front: it is over.)
pub fn kept(window: HWND, shown: &[String]) -> Vec<String> {
    let over = NOW.with(|n| {
        let mut n = n.borrow_mut();
        let window = window.0 as isize;
        match n.get_mut(&window) {
            Some(h) if shown.contains(&h.coming) => {
                let going = h.before.iter().filter(|l| !shown.contains(l));
                h.going = going.cloned().collect();
                Ok(h.before.clone())
            }
            Some(_) => Err(n.remove(&window).map(Handover::cut_short)),
            None => Ok(Vec::new()),
        }
    });
    match over {
        Ok(before) => before,
        Err(gone) => {
            // (Not now: the state is locked.)
            later(move || run(gone.unwrap_or_default()));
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

/// Is the window seen through `v`, where its page paints nothing?
pub(super) fn is_clear(v: &View) -> bool {
    v.stage.clear.get()
}

/// A page has come up in `v`.
pub(super) fn came(v: &Rc<View>, own: bool) {
    v.stage.loaded.set(true);
    v.stage.own.set(own);
    if v.kind == Kind::Tab && v.stage.clear.replace(own) != own {
        let behind = COREWEBVIEW2_COLOR {
            A: if own { 0 } else { 255 },
            R: 255,
            G: 255,
            B: 255,
        };
        if let Ok(c) = v.controller.cast::<ICoreWebView2Controller2>() {
            let _ = unsafe { c.SetDefaultBackgroundColor(behind) };
        }
        later(super::corners::repaint);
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
    if let (true, Some(place)) = (done.clear, done.place) {
        change_places(&done.coming, place, &done.going);
    }
    if let Some(app) = super::app() {
        crate::layout::relayout(app);
    }
    run(done.then);
}

/// `coming` moves to `place` in the moment `going` go: one after the other,
/// a picture in between would show both.
fn change_places(coming: &str, place: RECT, going: &[String]) {
    let Some(coming) = view(coming) else { return };
    let going: Vec<_> = going.iter().filter_map(|l| view(l)).collect();
    let stay = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
    unsafe {
        let Ok(mut all) = BeginDeferWindowPos(going.len() as i32 + 1) else {
            return;
        };
        let (new, x, y) = (coming.container(), place.left, place.top);
        match DeferWindowPos(all, new, None, x, y, 0, 0, stay) {
            Ok(more) => all = more,
            Err(_) => return,
        }
        for v in going {
            let how = stay | SWP_NOMOVE | SWP_HIDEWINDOW;
            match DeferWindowPos(all, v.container(), None, 0, 0, 0, 0, how) {
                Ok(more) => all = more,
                Err(_) => return,
            }
        }
        let _ = EndDeferWindowPos(all);
        // The page still believes it is where it waited, and its lists would
        // open there. (Nobody else tells it: the window hasn't moved.)
        let _ = coming.controller.NotifyParentWindowPositionChanged();
    }
}

fn run(then: Vec<Then>) {
    if let Some(app) = super::app() {
        then.into_iter().for_each(|f| f(app));
    }
}
