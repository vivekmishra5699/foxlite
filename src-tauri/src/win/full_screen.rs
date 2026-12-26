//! A page that takes the whole screen on Windows: its tab gets the whole
//! window (`layout` asks `element_in`), and a notice at the top says whose
//! page it is, for a moment and again when another site's page comes.
//!
//! Tauri makes the window itself full screen and brings it back.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Mutex;
use std::time::Duration;

use tauri::Webview;
use webview2_com::ContainsFullScreenElementChangedEventHandler;
use windows::Win32::Foundation::{LRESULT, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::pane::{self, Font, Pane};
use super::{scale_of, View};
use crate::full_screen::{wording, STAYS};

/// Tabs and pop-ups with a page element in full screen. (Not a thread-local:
/// the layout asks, from wherever it runs.)
static FULL: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Notice {
    pane: Pane,
    /// Whose page it named.
    who: String,
    turn: u32,
}

thread_local! {
    static WATCHED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static NOTICES: RefCell<HashMap<String, Notice>> = RefCell::new(HashMap::new());
}

/// Foxlite quits.
pub(super) fn leave() {
    drop(NOTICES.take());
}

/// An element of `label`'s page has the whole screen.
pub fn element_in(label: &str) -> bool {
    let full = FULL.lock().unwrap_or_else(|e| e.into_inner());
    full.iter().any(|l| l == label)
}

pub fn watch(webview: &Webview) {
    // (An agent's page can't: `agent_page.js`.)
    let Some(v) = super::of(webview).filter(|v| !v.is_agents()) else {
        return;
    };
    if WATCHED.with(|w| w.borrow().contains(&v.label)) {
        return;
    }
    WATCHED.with(|w| w.borrow_mut().push(v.label.clone()));
    let label = v.label.clone();
    let mut token = 0i64;
    let _ = unsafe {
        v.core.add_ContainsFullScreenElementChanged(
            &ContainsFullScreenElementChangedEventHandler::create(Box::new(move |core, _| {
                let on = core.is_some_and(|c| super::flag(|p| c.ContainsFullScreenElement(p)));
                set(&label, on);
                let label = label.clone();
                super::later(move || {
                    if let Some(app) = super::app() {
                        crate::layout::relayout(app);
                    }
                    if on {
                        tell(&label);
                    } else {
                        put_away(&label);
                    }
                });
                Ok(())
            })),
            &mut token,
        )
    };
}

fn set(label: &str, on: bool) {
    let mut full = FULL.lock().unwrap_or_else(|e| e.into_inner());
    full.retain(|l| l != label);
    if on {
        full.push(label.to_string());
    }
}

/// Another page may be there now.
pub fn moved(label: &str) {
    if element_in(label) {
        let label = label.to_string();
        super::later(move || tell(&label));
    }
}

pub fn forget(label: &str) {
    set(label, false);
    WATCHED.with(|w| w.borrow_mut().retain(|l| l != label));
    put_away(label);
}

fn put_away(label: &str) {
    let gone = NOTICES.with(|n| n.borrow_mut().remove(label));
    drop(gone);
}

fn tell(label: &str) {
    let Some(v) = super::view(label) else { return };
    let (who, rest) = wording(&v.nav.page());
    let before = NOTICES.with(|n| n.borrow().get(label).map(|n| (n.who == who, n.turn)));
    if matches!(before, Some((true, _))) || !element_in(label) {
        return;
    }
    let turn = before.map_or(0, |(_, t)| t) + 1;
    put_away(label);
    let Some(pane) = notice(&v, &who, rest) else {
        return;
    };
    let mine = Notice { pane, who, turn };
    NOTICES.with(|n| n.borrow_mut().insert(label.to_string(), mine));
    let label = label.to_string();
    super::after(Duration::from_secs_f64(STAYS), move || {
        // It stays known, so the same page isn't named twice.
        NOTICES.with(|n| {
            if let Some(n) = n.borrow().get(&label).filter(|n| n.turn == turn) {
                n.pane.hide();
            }
        });
    });
}

fn notice(v: &Rc<View>, who: &str, rest: &str) -> Option<Pane> {
    let (top, page) = pane::frame_in_parent(v.container())?;
    let s = scale_of(top);
    let px = move |x: f64| (x * s).round() as i32;
    let bold = Font::new(14.0 * s, FW_SEMIBOLD, pane::TEXT);
    let plain = Font::new(14.0 * s, FW_NORMAL, pane::TEXT);
    let room = page.right - page.left - px(80.0);
    let (who_w, _) = pane::measure(&bold, who, 1 << 14);
    let (rest_w, _) = pane::measure(&plain, rest, 1 << 14);
    let gap = px(5.0);
    // (The end of an address says whose it is: `whose` keeps it short.)
    let who_w = who_w.min((room - rest_w - gap).max(px(60.0)));
    let (w, h) = (who_w + gap + rest_w + 2 * px(18.0), px(38.0));
    let (name, rest) = (format!("{who} {rest}"), rest.to_string());
    let who = who.to_string();
    let pane = Pane::new(
        top,
        &name,
        WS_EX_TRANSPARENT,
        move |hwnd, message, _, _| match message {
            WM_NCHITTEST => Some(LRESULT(HTTRANSPARENT as isize)),
            WM_PAINT => pane::paint(hwnd, |dc, r| {
                let look = pane::look();
                pane::fill(dc, r, look.back);
                pane::round(dc, r, r.bottom / 2, look.back, look.line);
                let at = |left, w| RECT {
                    left,
                    right: left + w,
                    ..r
                };
                let how = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS;
                let left = px(18.0);
                pane::write(dc, &bold, look.text, &who, at(left, who_w), how);
                let left = left + who_w + gap;
                pane::write(dc, &plain, look.faint, &rest, at(left, rest_w + 2), how);
            }),
            _ => None,
        },
    )?;
    pane.shape(pane::rounded(w, h, h / 2));
    let left = page.left + (page.right - page.left - w) / 2;
    let from_top = page.top + px(28.0);
    pane.show(
        RECT {
            left,
            top: from_top,
            right: left + w,
            bottom: from_top + h,
        },
        None,
    );
    Some(pane)
}
