//! Split view on Windows: the divider between the panes and the ring around
//! the focused one, two small windows in the gaps between the web views; and
//! which pane was clicked, which WebView2 tells by the focus.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use tauri::Webview;
use webview2_com::FocusChangedEventHandler;
use windows::Win32::Foundation::{HWND, LRESULT, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::corners::{self, RADIUS, RING_LINE};
use super::pane::{self, Pane};
use super::{scale_of, top_window, Kind, View};
use crate::layout::Rect;
use crate::native_split::{Hooks, Style};
use crate::panes::RING_OUT;

/// As on a Mac (logical pixels).
const GRIP_W: f64 = 2.0;
const GRIP_H: f64 = 28.0;
const GRIP_H_HOT: f64 = 44.0;

struct Pieces {
    divider: Option<Pane>,
    ring: Option<Pane>,
    /// Where they are (logical), to do nothing when nothing changed.
    at: (Option<Rect>, Option<Rect>, f64),
}

thread_local! {
    static HOOKS: RefCell<Option<Rc<Hooks>>> = const { RefCell::new(None) };
    static STYLE: Cell<Option<Style>> = const { Cell::new(None) };
    static WINDOWS: RefCell<HashMap<String, Pieces>> = RefCell::new(HashMap::new());
    /// The divider is under the pointer or being dragged.
    static HOT: Cell<bool> = const { Cell::new(false) };
}

fn call(f: impl FnOnce(&Hooks)) {
    let hooks = HOOKS.with(|h| h.borrow().clone());
    if let Some(h) = hooks {
        f(&h);
    }
}

pub fn install(_chrome: &Webview, hooks: Hooks) {
    HOOKS.with(|h| *h.borrow_mut() = Some(Rc::new(hooks)));
}

pub fn style() -> Style {
    STYLE.with(Cell::get).unwrap_or_default()
}

pub fn set_style(style: Style) {
    STYLE.with(|s| s.set(Some(style)));
    WINDOWS.with(|w| {
        for p in w.borrow().values() {
            for pane in p.divider.iter().chain(p.ring.iter()) {
                pane.redraw();
            }
        }
    });
    corners::repaint();
}

/// Tabs say when a click (or Tab) brings the keyboard to them.
pub(super) fn attach(v: &Rc<View>) {
    if v.kind != Kind::Tab {
        return;
    }
    let label = v.label.clone();
    let mut token = 0i64;
    let _ = unsafe {
        v.controller.add_GotFocus(
            &FocusChangedEventHandler::create(Box::new(move |_, _| {
                call(|h| (h.focused)(&label));
                Ok(())
            })),
            &mut token,
        )
    };
}

/// …and the developer tools of tab `label` have it.
pub(super) fn focused(label: &str) {
    call(|h| (h.focused)(label));
}

/// Foxlite quits.
pub(super) fn leave() {
    drop(WINDOWS.with(|w| std::mem::take(&mut *w.borrow_mut())));
}

/// After a layout pass (the state is locked: nothing here may ask for it).
pub fn sync(chrome: &Webview, win: &str, divider: Option<Rect>, ring: Option<Rect>) {
    let known = WINDOWS.with(|w| w.borrow().contains_key(win));
    if !known && divider.is_none() && ring.is_none() {
        return;
    }
    let Some(v) = super::of(chrome) else { return };
    let top = top_window(&v);
    let scale = scale_of(top);
    let mut mine = WINDOWS
        .with(|w| w.borrow_mut().remove(win))
        .unwrap_or(Pieces {
            divider: None,
            ring: None,
            at: (None, None, 0.0),
        });
    let same = mine.at == (divider, ring, scale);
    mine.at = (divider, ring, scale);

    if divider.is_some() && mine.divider.is_none() {
        mine.divider = new_divider(top, win);
    }
    if ring.is_some() && mine.ring.is_none() {
        mine.ring = new_ring(top);
    }
    // Above the pages, but below the chrome when that floats over them.
    let chrome_at = v.container();
    if let Some(p) = &mine.divider {
        place(
            p,
            divider.map(|r| corners::pixels(r, scale)),
            same,
            chrome_at,
        );
    }
    if let Some(p) = &mine.ring {
        // (Around the page as it is in whole pixels.)
        let at = ring.map(|r| {
            let (x, y) = (r.x + RING_OUT, r.y + RING_OUT);
            let page = Rect::new(x, y, r.w - 2.0 * RING_OUT, r.h - 2.0 * RING_OUT);
            let (p, out) = (corners::pixels(page, scale), corners::ring_out(scale));
            RECT {
                left: p.left - out,
                top: p.top - out,
                right: p.right + out,
                bottom: p.bottom + out,
            }
        });
        if let (Some(r), false) = (at, same) {
            p.shape(outline(r.right - r.left, r.bottom - r.top, scale));
        }
        place(p, at, same, chrome_at);
    }
    WINDOWS.with(|w| w.borrow_mut().insert(win.to_string(), mine));
}

fn place(p: &Pane, at: Option<RECT>, same: bool, chrome: HWND) {
    match at {
        None => p.hide(),
        Some(at) => {
            // At the bottom of the pile the chrome would hide them.
            p.show(at, pane::floats(chrome).then_some(chrome));
            if !same {
                p.redraw();
            }
        }
    }
}

/// Only the line of the ring is there. (Its bends are `corners`'.)
fn outline(w: i32, h: i32, scale: f64) -> HRGN {
    let line = (RING_LINE * scale).round().max(1.0) as i32;
    let r = (RADIUS * scale).round() as i32 + corners::ring_out(scale);
    unsafe {
        let all = CreateRoundRectRgn(0, 0, w + 1, h + 1, 2 * r, 2 * r);
        let inner = (r - line).max(0);
        let hole = CreateRoundRectRgn(line, line, w - line + 1, h - line + 1, 2 * inner, 2 * inner);
        CombineRgn(Some(all), Some(all), Some(hole), RGN_DIFF);
        let _ = DeleteObject(hole.into());
        all
    }
}

fn new_ring(parent: HWND) -> Option<Pane> {
    Pane::new(parent, "", WS_EX_TRANSPARENT, |hwnd, message, _, _| {
        match message {
            // The mouse goes through it.
            WM_NCHITTEST => Some(LRESULT(HTTRANSPARENT as isize)),
            WM_PAINT => pane::paint(hwnd, |dc, r| pane::fill(dc, r, pane::look().accent)),
            _ => None,
        }
    })
}

fn new_divider(parent: HWND, win: &str) -> Option<Pane> {
    let win = win.to_string();
    let dragging = Cell::new(false);
    let watched = Cell::new(false);
    Pane::new(
        parent,
        "Split view divider",
        WINDOW_EX_STYLE(0),
        move |hwnd, message, _, lparam| match message {
            WM_PAINT => pane::paint(hwnd, |dc, r| draw_grip(dc, r, HOT.with(Cell::get))),
            WM_SETCURSOR => unsafe {
                SetCursor(LoadCursorW(None, IDC_SIZEWE).ok());
                Some(LRESULT(1))
            },
            WM_LBUTTONDOWN => {
                dragging.set(true);
                unsafe { SetCapture(hwnd) };
                hot(hwnd, true);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                if !watched.replace(true) {
                    watch_leave(hwnd);
                }
                hot(hwnd, true);
                if dragging.get() {
                    let (x, _) = pane::point(lparam);
                    if let Some((top, at)) = pane::frame_in_parent(hwnd) {
                        let x = f64::from(at.left + x) / scale_of(top);
                        let win = win.clone();
                        super::later(move || call(|h| (h.drag)(&win, x)));
                    }
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP | WM_CAPTURECHANGED => {
                if dragging.replace(false) {
                    if message == WM_LBUTTONUP {
                        let _ = unsafe { ReleaseCapture() };
                    }
                    let win = win.clone();
                    super::later(move || call(|h| (h.drag_end)(&win)));
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDBLCLK => {
                let win = win.clone();
                super::later(move || call(|h| (h.reset)(&win)));
                Some(LRESULT(0))
            }
            windows::Win32::UI::Controls::WM_MOUSELEAVE => {
                watched.set(false);
                hot(hwnd, false);
                Some(LRESULT(0))
            }
            _ => None,
        },
    )
}

/// Ask for `WM_MOUSELEAVE`.
pub(super) fn watch_leave(hwnd: HWND) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    };
    let mut ask = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    let _ = unsafe { TrackMouseEvent(&mut ask) };
}

fn hot(hwnd: HWND, on: bool) {
    if HOT.with(|h| h.replace(on)) != on {
        pane::redraw(hwnd);
    }
}

/// A gap that can be dragged, upright or lying. `on`: the pointer has it.
pub(super) fn draw_grip(dc: HDC, r: RECT, on: bool) {
    let dark = style().dark;
    let frame = crate::tabs::frame_color(dark);
    let back = pane::rgb(frame.0, frame.1, frame.2);
    pane::fill(dc, r, back);
    // (Logical pixels: `GAP` is the divider's width.)
    let lying = r.right > r.bottom;
    let scale = f64::from(r.right.min(r.bottom)) / crate::layout::GAP;
    let (thick, long) = (
        (GRIP_W * scale).round().max(2.0) as i32,
        ((if on { GRIP_H_HOT } else { GRIP_H }) * scale) as i32,
    );
    let look = pane::look();
    let color = if on {
        look.accent
    } else {
        pane::mix(back, look.text, 0.28)
    };
    let (gw, gh) = if lying { (long, thick) } else { (thick, long) };
    let left = (r.right - gw) / 2;
    let top = (r.bottom - gh) / 2;
    pane::fill(
        dc,
        RECT {
            left,
            top,
            right: left + gw,
            bottom: top + gh,
        },
        color,
    );
}

/// The window is closing.
pub fn forget(win: &str) {
    let gone = WINDOWS.with(|w| w.borrow_mut().remove(win));
    drop(gone);
}

/// Self-tests: (divider shown, where, ring shown, where), logical pixels.
#[cfg(debug_assertions)]
pub fn report(win: &str) -> Option<(bool, [f64; 4], bool, [f64; 4])> {
    WINDOWS.with(|w| {
        let w = w.borrow();
        let p = w.get(win)?;
        let one = |p: &Option<Pane>| {
            let Some(p) = p else { return (false, [0.0; 4]) };
            let Some((top, r)) = pane::frame_in_parent(p.hwnd()) else {
                return (false, [0.0; 4]);
            };
            let s = scale_of(top);
            let l = |v: i32| f64::from(v) / s;
            (
                p.visible(),
                [
                    l(r.left),
                    l(r.top),
                    l(r.right - r.left),
                    l(r.bottom - r.top),
                ],
            )
        };
        let (d, r) = (one(&p.divider), one(&p.ring));
        Some((d.0, d.1, r.0, r.1))
    })
}

#[cfg(debug_assertions)]
pub fn simulate(win: &str, drag_to: Option<f64>) {
    match drag_to {
        Some(x) => {
            call(|h| (h.drag)(win, x));
            call(|h| (h.drag_end)(win));
        }
        None => call(|h| (h.reset)(win)),
    }
}
