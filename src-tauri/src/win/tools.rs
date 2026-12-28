//! The developer tools, beside the page they are about or below it.
//!
//! WebView2 only opens them in a window of their own, which belongs to its
//! browser process. Foxlite takes that window in: it becomes part of the
//! browser window, as the web views are, inside a small one that cuts off
//! its title bar. A bar of Foxlite's lies above it, and the gap to the page
//! can be dragged. The layout asks `make_room` where everything goes.
//!
//! WebView2 doesn't say when such a window opens (a page's menu has "Inspect",
//! too), so Windows is asked to, for as long as one may come (`expect`).
//! Main thread.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::Webview;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, ReleaseCapture, SetCapture, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::corners::{self, pixels, Ends};
use super::pane::{self, Font, Pane};
use super::tool_keys::{self, Typing};
use super::{
    after, later, scale_of, set_window_long, split, top_window, value, view, window_long, Kind,
    View,
};
use crate::layout::{Rect, GAP};
use crate::panes::{Panes, RING_OUT};
use crate::store::{self, Dirty};

/// The bar above the tools (logical pixels, as all of these).
const BAR: f64 = 36.0;
const BUTTON: f64 = 28.0;
/// What page and tools keep of the room at least: beside each other…
const LEAST_W: (f64, f64) = (240.0, 320.0);
/// …and above each other.
const LEAST_H: (f64, f64) = (120.0, 160.0);

/// Physical pixels more than fit: at 125 % or 150 % Chromium leaves the last
/// one of a side empty.
const SPARE: i32 = 2;

/// The tools show once they have something to show, or after this.
const PATIENCE: Duration = Duration::from_millis(1500);
/// Until then they are below the page, where they paint already. This long
/// after they have come up they have done so.
const PAINTED: Duration = Duration::from_millis(80);
/// How long a window with the tools may take to come…
const SOON: Duration = Duration::from_secs(15);
/// …after a page's menu opened, too, which has "Inspect". (It may stay open
/// for as long as one likes.)
const FROM_MENU: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Right,
    Below,
}

/// How the room of a page is divided.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Place {
    pub side: Side,
    pub page: Rect,
    pub gap: Rect,
    pub tools: Rect,
}

/// What the layout has to know, from wherever it runs.
struct Dock {
    side: Side,
    /// Width beside the page, height below it; 0: as Foxlite sees fit.
    size: (f64, f64),
    /// The tabs whose tools are to be seen.
    shown: Vec<String>,
}

static DOCK: Mutex<Dock> = Mutex::new(Dock {
    side: Side::Right,
    size: (0.0, 0.0),
    shown: Vec::new(),
});

fn dock() -> std::sync::MutexGuard<'static, Dock> {
    DOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Divide `all`. Where there is no room for the tools beside the page they
/// go below it.
fn share(all: Rect, side: Side, size: (f64, f64)) -> Place {
    let side = if all.w < LEAST_W.0 + GAP + LEAST_W.1 {
        Side::Below
    } else {
        side
    };
    let ((page, tools), room, want, usual) = match side {
        Side::Right => (LEAST_W, all.w, size.0, (all.w * 0.42).clamp(400.0, 680.0)),
        Side::Below => (LEAST_H, all.h, size.1, (all.h * 0.45).clamp(240.0, 420.0)),
    };
    let want = if want > 0.0 { want } else { usual };
    // (In a tiny window: half each.)
    let most = (room - GAP - page).max((room - GAP) / 2.0).max(0.0);
    let n = want.max(tools).min(most).round();
    let (page, gap, tools) = match side {
        Side::Right => {
            let x = all.right() - n;
            (
                Rect::new(all.x, all.y, (x - GAP - all.x).max(0.0), all.h),
                Rect::new(x - GAP, all.y, GAP, all.h),
                Rect::new(x, all.y, n, all.h),
            )
        }
        Side::Below => {
            let y = all.bottom() - n;
            (
                Rect::new(all.x, all.y, all.w, (y - GAP - all.y).max(0.0)),
                Rect::new(all.x, y - GAP, all.w, GAP),
                Rect::new(all.x, y, all.w, n),
            )
        }
    };
    Place {
        side,
        page,
        gap,
        tools,
    }
}

/// Take the room for the tools from the pages on the screen: whose, and what
/// goes where.
pub fn make_room(panes: &mut Panes) -> Vec<(String, Place)> {
    let dock = dock();
    if dock.shown.is_empty() {
        return Vec::new();
    }
    let mut all = Vec::new();
    for (id, frame) in &mut panes.tabs {
        let label = crate::state::label_for(*id);
        if !dock.shown.contains(&label) {
            continue;
        }
        let place = share(*frame, dock.side, dock.size);
        // The ring goes round the page alone.
        if let Some(ring) = panes.ring.as_mut().filter(|r| r.overlaps(*frame)) {
            let p = place.page;
            let (w, h) = (p.w + 2.0 * RING_OUT, p.h + 2.0 * RING_OUT);
            *ring = Rect::new(p.x - RING_OUT, p.y - RING_OUT, w, h);
        }
        *frame = place.page;
        all.push((label, place));
    }
    all
}

/// Are its tools open, in Foxlite's window? (Then it doesn't sleep.)
pub fn shown(label: &str) -> bool {
    dock().shown.iter().any(|l| l == label)
}

struct Tools {
    /// The tab they are about.
    label: String,
    /// WebView2's window, and what it was like.
    hwnd: HWND,
    was: (isize, isize),
    /// It is in here, but for its title bar.
    holder: HWND,
    bar: Pane,
    grip: Pane,
    place: Cell<Option<Place>>,
    ready: Cell<bool>,
    /// In a window of its own again.
    apart: Cell<bool>,
    closing: Cell<bool>,
    /// They had the keyboard when Foxlite was in front last.
    keyboard: Cell<bool>,
}

impl Drop for Tools {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.holder) };
    }
}

struct Watch {
    hooks: Vec<HWINEVENTHOOK>,
    process: u32,
    /// Whose tools would come.
    label: String,
    until: Instant,
}

impl Drop for Watch {
    fn drop(&mut self) {
        for h in &self.hooks {
            let _ = unsafe { UnhookWinEvent(*h) };
        }
    }
}

thread_local! {
    static TOOLS: RefCell<Vec<Rc<Tools>>> = const { RefCell::new(Vec::new()) };
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

fn all() -> Vec<Rc<Tools>> {
    TOOLS.with(|t| t.borrow().clone())
}

fn of_tab(label: &str) -> Option<Rc<Tools>> {
    let mut all = all().into_iter();
    all.find(|t| t.label == label && !t.closing.get())
}

/// Foxlite quits.
pub(super) fn leave() {
    drop(WATCH.take());
    tool_keys::stop();
    // (Their windows go with WebView2.)
    TOOLS.take().into_iter().for_each(std::mem::forget);
}

// ---- opening and closing ---------------------------------------------------------

/// F12.
pub fn toggle(webview: &Webview) {
    super::with(webview, |v| {
        if let Some(t) = of_tab(&v.label) {
            if unsafe { IsWindow(Some(t.hwnd)) }.as_bool() {
                close(&t);
                return;
            }
            forget_window(t.hwnd); // (closed while it was apart)
        }
        expect(v, SOON);
        if let Err(e) = unsafe { v.core.OpenDevToolsWindow() } {
            crate::dbg_log!("no developer tools for {}: {e}", v.label);
        }
    });
}

/// `v` may not have any (Settings).
pub fn forbid(v: &View) {
    if let Some(t) = of_tab(&v.label) {
        close(&t);
    }
}

fn close(t: &Rc<Tools>) {
    t.closing.set(true);
    let _ = unsafe { PostMessageW(Some(t.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    out_of_sight(&t.label);
}

/// The page has its room back, and the keyboard.
fn out_of_sight(label: &str) {
    dock().shown.retain(|l| l != label);
    let label = label.to_string();
    later(move || {
        relayout();
        if let Some(v) = view(&label).filter(|v| v.on_screen()) {
            super::keys::give(&v);
        }
    });
}

fn relayout() {
    if let Some(app) = super::app() {
        crate::layout::relayout(app);
    }
}

/// The window with the tools is gone, whoever closed it.
pub(super) fn forget_window(hwnd: HWND) {
    let gone = TOOLS.with(|t| {
        let mut t = t.borrow_mut();
        let at = t.iter().position(|t| t.hwnd == hwnd)?;
        Some(t.remove(at))
    });
    if gone.is_none() {
        return;
    }
    if all().is_empty() {
        tool_keys::stop();
    }
    if let Some(t) = gone.filter(|t| !t.closing.get() && !t.apart.get()) {
        out_of_sight(&t.label);
    }
}

/// Which tools have the keyboard, if any do.
pub(super) fn with_keyboard() -> Option<Typing> {
    let (front, focus) = unsafe { (GetForegroundWindow(), GetFocus()) };
    let mut found = None;
    for t in all().iter().filter(|t| !t.closing.get()) {
        let (window, apart) = (t.holder, t.apart.get());
        let has = if apart {
            front == t.hwnd
        } else if t.top() == front {
            let has = unsafe { IsChild(t.holder, focus) }.as_bool();
            // (Between two of its parts, the window itself has it.)
            if focus != front && t.keyboard.replace(has) != has && has {
                // Their page is the active one of a split view.
                split::focused(&t.label);
            }
            has
        } else {
            false
        };
        if has {
            found = Some(Typing { window, apart });
        }
    }
    found
}

/// F12 in the tools that `holder` is for.
pub(super) fn close_in(holder: HWND) {
    if let Some(t) = all().iter().find(|t| t.holder == holder) {
        close(t);
    }
}

/// Window `top` has come to the front: the tools in it get the keyboard, if
/// they had it before.
pub(super) fn take_keyboard_back(top: HWND) -> bool {
    let had = |t: &Rc<Tools>| {
        let seen = unsafe { IsWindowVisible(t.hwnd) }.as_bool();
        t.keyboard.get() && seen && !t.apart.get() && !t.closing.get() && t.top() == top
    };
    let Some(t) = all().into_iter().find(had) else {
        return false;
    };
    unsafe { SetFocus(Some(t.hwnd)) }.is_ok()
}

/// The menu of page `v` opens: it has "Inspect".
pub fn menu_opens(v: &Rc<View>) {
    if v.kind == Kind::Tab && of_tab(&v.label).is_none() {
        expect(v, FROM_MENU);
    }
}

/// Look out for a window with the tools for `v`.
fn expect(v: &Rc<View>, how_long: Duration) {
    if v.kind != Kind::Tab {
        return;
    }
    if dock().shown.is_empty() {
        load();
    }
    let process = value(|p| unsafe { v.core.BrowserProcessId(p) });
    let until = Instant::now() + how_long;
    WATCH.with(|w| {
        let mut w = w.borrow_mut();
        if let Some(w) = w.as_mut().filter(|w| w.process == process) {
            w.label.clone_from(&v.label);
            w.until = until;
            return;
        }
        let hook = |from, to| unsafe {
            let how = WINEVENT_OUTOFCONTEXT;
            SetWinEventHook(from, to, None, Some(on_event), process, 0, how)
        };
        *w = Some(Watch {
            hooks: vec![
                hook(EVENT_OBJECT_CREATE, EVENT_OBJECT_SHOW),
                hook(EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE),
            ],
            process,
            label: v.label.clone(),
            until,
        });
    });
    after(how_long + Duration::from_secs(1), || {
        let over = |w: &Watch| w.until <= Instant::now();
        drop(WATCH.with(|w| w.borrow_mut().take_if(|w| over(w))));
    });
}

unsafe extern "system" fn on_event(
    _: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object: i32,
    child: i32,
    _: u32,
    _: u32,
) {
    if object != OBJID_WINDOW.0 || child != 0 || hwnd.is_invalid() {
        return;
    }
    if let Some(t) = all().into_iter().find(|t| t.hwnd == hwnd) {
        if event == EVENT_OBJECT_NAMECHANGE && title(hwnd).contains(" - ") {
            ready(&t);
        } else if !t.apart.get() {
            // (It places itself as it shows.)
            t.fit();
        }
    } else if event != EVENT_OBJECT_NAMECHANGE && has_tools(hwnd) {
        take(hwnd);
    }
}

fn title(hwnd: HWND) -> String {
    let mut text = [0u16; 128];
    let n = unsafe { InternalGetWindowText(hwnd, &mut text) }.max(0) as usize;
    String::from_utf16_lossy(&text[..n])
}

fn class_of(hwnd: HWND) -> String {
    let mut name = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut name) }.max(0) as usize;
    String::from_utf16_lossy(&name[..n])
}

fn style_of(hwnd: HWND) -> (isize, isize) {
    (window_long(hwnd, GWL_STYLE), window_long(hwnd, GWL_EXSTYLE))
}

/// Of WebView2's windows, only that one is like any program's: with a title
/// bar, and nobody's. (A video in a small window stays above all others.)
fn has_tools(hwnd: HWND) -> bool {
    let (style, ex) = style_of(hwnd);
    let framed = (WS_CAPTION | WS_THICKFRAME).0;
    let alone = unsafe {
        GetAncestor(hwnd, GA_PARENT) == GetDesktopWindow() && GetWindow(hwnd, GW_OWNER).is_err()
    };
    alone
        && style as u32 & framed == framed
        && ex as u32 & WS_EX_TOPMOST.0 == 0
        && class_of(hwnd) == "Chrome_WidgetWin_1"
}

/// Take the window in, out of sight for now.
fn take(hwnd: HWND) {
    let label = WATCH.with(|w| w.borrow().as_ref().map(|w| w.label.clone()));
    let Some(v) = label.and_then(|l| view(&l)) else {
        return;
    };
    let top = top_window(&v);
    let Some(t) = Tools::new(&v.label, hwnd, top) else {
        return;
    };
    let t = Rc::new(t);
    TOOLS.with(|all| all.borrow_mut().push(t.clone()));
    tool_keys::follow(value(|p| unsafe { v.core.BrowserProcessId(p) }));
    t.go_below(&v);
    t.bring_in();
    // It came to the front, as windows do.
    let _ = unsafe { SetForegroundWindow(top) };
    after(PATIENCE, move || ready(&t));
}

/// The tools have something to show.
fn ready(t: &Rc<Tools>) {
    let gone = !unsafe { IsWindow(Some(t.hwnd)) }.as_bool();
    if gone || t.closing.get() || t.ready.replace(true) {
        return;
    }
    let t = t.clone();
    after(PAINTED, move || {
        if t.closing.get() || t.apart.get() {
            return;
        }
        dock().shown.push(t.label.clone());
        relayout();
        if !t.closing.get() && view(&t.label).is_some_and(|v| v.on_screen()) {
            let _ = unsafe { SetFocus(Some(t.hwnd)) };
        }
    });
}

// ---- how the owner likes them ------------------------------------------------------

fn load() {
    let Some(app) = super::app() else { return };
    let s = store::lock(app);
    let mut dock = dock();
    dock.side = if s.settings.tools_below {
        Side::Below
    } else {
        Side::Right
    };
    dock.size = (s.settings.tools_width, s.settings.tools_height);
}

fn save() {
    let Some(app) = super::app() else { return };
    let (side, size) = {
        let dock = dock();
        (dock.side, dock.size)
    };
    {
        let mut s = store::lock(app);
        s.settings.tools_below = side == Side::Below;
        (s.settings.tools_width, s.settings.tools_height) = size;
    }
    store::touch(app, Dirty::Settings);
}

fn set_size(side: Side, to: f64) {
    let mut dock = dock();
    match side {
        Side::Right => dock.size.0 = to,
        Side::Below => dock.size.1 = to,
    }
}

// ---- the panel ---------------------------------------------------------------------

/// After a layout pass (the state is locked: nothing here may ask for it).
/// `kept`: tabs that stay on the screen for now without a place in it.
pub fn sync(chrome: &Webview, docked: &[(String, Place)], kept: &[String]) {
    let all = all();
    if all.is_empty() {
        return;
    }
    let Some(v) = super::of(chrome) else { return };
    let (chrome, top) = (v.container(), top_window(&v));
    for t in all.iter().filter(|t| !t.apart.get()) {
        let place = docked.iter().find(|(l, _)| *l == t.label);
        if let Some((_, place)) = place.filter(|_| !t.closing.get()) {
            t.show(top, chrome, *place);
        } else if t.top() == top && !kept.contains(&t.label) && t.ready.get() {
            t.hide();
        }
    }
}

const CLASS: PCWSTR = w!("FoxliteTools");

fn new_holder(top: HWND) -> Option<HWND> {
    thread_local! {
        static CLASS_MADE: u16 = unsafe {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(on_message),
                hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            })
        };
    }
    CLASS_MADE.with(|_| ());
    let how = WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("Developer tools"),
            how,
            0,
            0,
            0,
            0,
            Some(top),
            None,
            None,
            None,
        )
    }
    .ok()
}

unsafe extern "system" fn on_message(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_HOTKEY => {
            tool_keys::pressed(hwnd, wparam, lparam);
            LRESULT(0)
        }
        WM_TIMER => {
            tool_keys::timer(hwnd, wparam);
            LRESULT(0)
        }
        WM_ERASEBKGND => {
            pane::cover(
                HDC(wparam.0 as *mut _),
                pane::client(hwnd),
                pane::look().back,
            );
            LRESULT(1)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

impl Tools {
    fn new(label: &str, hwnd: HWND, top: HWND) -> Option<Tools> {
        Some(Tools {
            label: label.to_string(),
            hwnd,
            was: style_of(hwnd),
            holder: new_holder(top)?,
            bar: new_bar(top, hwnd)?,
            grip: new_grip(top, hwnd)?,
            place: Cell::new(None),
            ready: Cell::new(false),
            apart: Cell::new(false),
            closing: Cell::new(false),
            keyboard: Cell::new(false),
        })
    }

    fn top(&self) -> HWND {
        unsafe { GetAncestor(self.holder, GA_ROOT) }
    }

    fn bring_in(&self) {
        let frame = WS_POPUP | WS_CAPTION | WS_THICKFRAME | WS_SYSMENU;
        let frame = frame | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_MAXIMIZE;
        let style = self.was.0 & !(frame.0 as isize) | WS_CHILD.0 as isize;
        let ex = self.was.1 & !(WS_EX_APPWINDOW.0 as isize);
        unsafe {
            set_window_long(self.hwnd, GWL_STYLE, style);
            set_window_long(self.hwnd, GWL_EXSTYLE, ex);
            if let Err(e) = SetParent(self.hwnd, Some(self.holder)) {
                crate::dbg_log!("the developer tools stay outside: {e}");
            }
        }
        self.fit();
    }

    /// Where it will be, but below the page `v`, which covers it.
    fn go_below(&self, v: &View) {
        let Some((top, r)) = pane::frame_in_parent(v.container()).filter(|_| v.on_screen()) else {
            return;
        };
        let s = scale_of(top);
        let l = |v: i32| f64::from(v) / s;
        let page = Rect::new(
            l(r.left),
            l(r.top),
            l(r.right - r.left),
            l(r.bottom - r.top),
        );
        let place = {
            let dock = dock();
            share(page, dock.side, dock.size)
        };
        self.hold(v.container(), place, s);
    }

    /// Put the holder where `place` has it, right below `page` in the pile.
    fn hold(&self, page: HWND, place: Place, s: f64) {
        let t = place.tools;
        let r = pixels(Rect::new(t.x, t.y + BAR, t.w, (t.h - BAR).max(0.0)), s);
        let _ = unsafe {
            SetWindowPos(
                self.holder,
                Some(page),
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        };
        let size = (r.right - r.left, r.bottom - r.top);
        corners::round(self.holder, size, true, Ends::Lower);
        self.cover();
        self.fit();
    }

    /// Paint all of the holder, also below the tools: they take a moment to
    /// follow it, and the desktop would be seen where they are not yet.
    fn cover(&self) {
        unsafe {
            let to = GetDCEx(Some(self.holder), None, DCX_CACHE);
            pane::cover(to, pane::client(self.holder), pane::look().back);
            ReleaseDC(Some(self.holder), to);
            let _ = GdiFlush();
        }
    }

    /// The window with the tools fills its holder, its title bar above it.
    fn fit(&self) {
        let room = pane::client(self.holder);
        let r = self.edges();
        let how = SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_ASYNCWINDOWPOS;
        let (w, h) = (room.right.max(320), room.bottom.max(200));
        let _ = unsafe {
            SetWindowPos(
                self.hwnd,
                None,
                -r.left,
                -r.top,
                w + r.left + r.right + SPARE,
                h + r.top + r.bottom + SPARE,
                how,
            )
        };
    }

    /// How much of the window is around its page, which Chromium has a
    /// window for.
    fn edges(&self) -> RECT {
        unsafe extern "system" fn look(hwnd: HWND, found: LPARAM) -> windows::core::BOOL {
            let page = class_of(hwnd) == "Chrome_RenderWidgetHostHWND";
            if page {
                *(found.0 as *mut HWND) = hwnd;
            }
            (!page).into()
        }
        let mut page = HWND::default();
        let (mut out, mut inside) = (RECT::default(), RECT::default());
        unsafe {
            let to = LPARAM(std::ptr::from_mut(&mut page) as isize);
            let _ = EnumChildWindows(Some(self.hwnd), Some(look), to);
            if page.is_invalid()
                || GetWindowRect(self.hwnd, &mut out).is_err()
                || GetWindowRect(page, &mut inside).is_err()
            {
                return RECT::default();
            }
        }
        // (Not laid out yet: no telling.)
        let most = (64.0 * scale_of(self.hwnd)) as i32;
        let sane = |v: i32| if (0..=most).contains(&v) { v } else { 0 };
        RECT {
            left: sane(inside.left - out.left),
            top: sane(inside.top - out.top),
            right: sane(out.right - inside.right),
            bottom: sane(out.bottom - inside.bottom),
        }
    }

    fn show(&self, top: HWND, chrome: HWND, place: Place) {
        // (Its tab went to another window.)
        if self.top() != top {
            for w in [self.holder, self.bar.hwnd(), self.grip.hwnd()] {
                let _ = unsafe { SetParent(w, Some(top)) };
            }
        }
        let same = self.place.replace(Some(place)) == Some(place);
        let s = scale_of(top);
        let t = place.tools;
        let under = pane::floats(chrome).then_some(chrome);
        self.grip.show(pixels(place.gap, s), under);
        self.bar
            .show(pixels(Rect::new(t.x, t.y, t.w, BAR), s), under);
        let size = |hwnd| {
            let r = pane::client(hwnd);
            (r.right, r.bottom)
        };
        let bar = self.bar.hwnd();
        corners::round(bar, size(bar), true, Ends::Upper);
        if !same {
            self.grip.redraw();
            self.bar.redraw();
        }
        // (Beside the page in the pile, too: the chrome floats over both.)
        if let Some(v) = view(&self.label) {
            self.hold(v.container(), place, s);
        }
    }

    fn hide(&self) {
        unsafe {
            // Not with the keyboard.
            let focus = GetFocus();
            if IsChild(self.holder, focus).as_bool() {
                let _ = SetFocus(Some(self.top()));
            }
            let _ = ShowWindow(self.holder, SW_HIDE);
        }
        self.bar.hide();
        self.grip.hide();
    }

    /// A window of its own, near where it was.
    fn set_apart(&self) {
        self.apart.set(true);
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.holder, &mut r);
            self.hide();
            let _ = SetParent(self.hwnd, None);
            set_window_long(self.hwnd, GWL_STYLE, self.was.0);
            set_window_long(self.hwnd, GWL_EXSTYLE, self.was.1);
            let s = scale_of(self.top());
            let (w, h) = ((900.0 * s) as i32, (640.0 * s) as i32);
            let step = (48.0 * s) as i32;
            let (x, y) = ((r.left - step).max(0), (r.top - step).max(0));
            let how = SWP_FRAMECHANGED | SWP_SHOWWINDOW;
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOP), x, y, w, h, how);
            let _ = SetForegroundWindow(self.hwnd);
        }
        dock().shown.retain(|l| *l != self.label);
        later(relayout);
    }
}

/// The theme changed.
pub fn repaint() {
    for t in all() {
        t.bar.redraw();
        t.grip.redraw();
        let _ = unsafe { InvalidateRect(Some(t.holder), None, true) };
    }
}

// ---- the gap -----------------------------------------------------------------------

fn by_window(hwnd: HWND) -> Option<Rc<Tools>> {
    all().into_iter().find(|t| t.hwnd == hwnd)
}

fn new_grip(top: HWND, tools: HWND) -> Option<Pane> {
    // Where in the gap it was taken hold of.
    let held: Cell<Option<(i32, i32)>> = Cell::new(None);
    let (hot, watched) = (Cell::new(false), Cell::new(false));
    let light = |hwnd: HWND, hot: &Cell<bool>, on: bool| {
        if hot.replace(on) != on {
            pane::redraw(hwnd);
        }
    };
    Pane::sheer(
        top,
        "Size of the developer tools",
        move |hwnd, message, _, lparam| match message {
            pane::DRAW => split::draw_grip(hwnd, hot.get()),
            WM_SETCURSOR => unsafe {
                let place = by_window(tools).and_then(|t| t.place.get());
                let below = place.is_some_and(|p| p.side == Side::Below);
                let which = if below { IDC_SIZENS } else { IDC_SIZEWE };
                SetCursor(LoadCursorW(None, which).ok());
                Some(LRESULT(1))
            },
            WM_LBUTTONDOWN => {
                held.set(Some(pane::point(lparam)));
                unsafe { SetCapture(hwnd) };
                light(hwnd, &hot, true);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                if !watched.replace(true) {
                    split::watch_leave(hwnd);
                }
                light(hwnd, &hot, true);
                if let Some(from) = held.get() {
                    drag(hwnd, tools, from, pane::point(lparam));
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP | WM_CAPTURECHANGED => {
                if held.take().is_some() {
                    if message == WM_LBUTTONUP {
                        let _ = unsafe { ReleaseCapture() };
                    }
                    later(save);
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDBLCLK => {
                if let Some(p) = by_window(tools).and_then(|t| t.place.get()) {
                    set_size(p.side, 0.0);
                    later(|| {
                        relayout();
                        save();
                    });
                }
                Some(LRESULT(0))
            }
            windows::Win32::UI::Controls::WM_MOUSELEAVE => {
                watched.set(false);
                light(hwnd, &hot, false);
                Some(LRESULT(0))
            }
            _ => None,
        },
    )
}

/// The gap was taken at `from` (its own pixels) and is dragged to `to`.
fn drag(grip: HWND, tools: HWND, from: (i32, i32), to: (i32, i32)) {
    let Some(place) = by_window(tools).and_then(|t| t.place.get()) else {
        return;
    };
    let Some((top, at)) = pane::frame_in_parent(grip) else {
        return;
    };
    let s = scale_of(top);
    let size = match place.side {
        Side::Right => place.tools.right() - f64::from(at.left + to.0 - from.0) / s,
        Side::Below => place.tools.bottom() - f64::from(at.top + to.1 - from.1) / s,
    } - GAP;
    // What it comes to in the end is what counts for the next step.
    let all = match place.side {
        Side::Right => Rect::new(
            place.page.x,
            place.page.y,
            place.tools.right() - place.page.x,
            place.page.h,
        ),
        Side::Below => Rect::new(
            place.page.x,
            place.page.y,
            place.page.w,
            place.tools.bottom() - place.page.y,
        ),
    };
    let next = share(all, place.side, (size.max(1.0), size.max(1.0)));
    if next != place {
        let size = match place.side {
            Side::Right => next.tools.w,
            Side::Below => next.tools.h,
        };
        set_size(place.side, size);
        later(relayout);
    }
}

// ---- the bar -----------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Button {
    Turn,
    Apart,
    Close,
}

impl Button {
    const ALL: [Button; 3] = [Button::Turn, Button::Apart, Button::Close];

    /// Its symbol, and what the bar says while the pointer is on it.
    fn look(self, side: Side) -> (&'static str, &'static str) {
        match (self, side) {
            (Button::Turn, Side::Right) => ("\u{E90E}", "Move below the page"),
            (Button::Turn, Side::Below) => ("\u{E90D}", "Move beside the page"),
            (Button::Apart, _) => ("\u{E8A7}", "Open in a window of their own"),
            (Button::Close, _) => ("\u{E8BB}", "Close (F12)"),
        }
    }

    fn at(bar: RECT, s: f64, i: i32) -> RECT {
        let px = |v: f64| (v * s).round() as i32;
        let (n, edge) = (px(BUTTON), px((BAR - BUTTON) / 2.0));
        let left = bar.right - edge - (3 - i) * n - (2 - i) * px(2.0);
        RECT {
            left,
            top: edge,
            right: left + n,
            bottom: edge + n,
        }
    }

    fn under(bar: HWND, (x, y): (i32, i32)) -> Option<Button> {
        let (r, s) = (pane::client(bar), scale_of(bar));
        (0..).zip(Button::ALL).find_map(|(i, b)| {
            let at = Button::at(r, s, i);
            let inside = unsafe { PtInRect(&at, POINT { x, y }) };
            inside.as_bool().then_some(b)
        })
    }

    fn press(self, t: &Rc<Tools>) {
        match self {
            Button::Close => close(t),
            Button::Apart => t.set_apart(),
            Button::Turn => {
                let now = t.place.get().map(|p| p.side);
                dock().side = match now {
                    Some(Side::Right) => Side::Below,
                    _ => Side::Right,
                };
                relayout();
                save();
            }
        }
    }
}

fn new_bar(top: HWND, tools: HWND) -> Option<Pane> {
    let over: Cell<Option<Button>> = Cell::new(None);
    let down: Cell<Option<Button>> = Cell::new(None);
    let watched = Cell::new(false);
    Pane::new(
        top,
        "Developer tools",
        WINDOW_EX_STYLE(0),
        move |hwnd, message, _, lparam| {
            let on = || Button::under(hwnd, pane::point(lparam));
            match message {
                WM_PAINT => {
                    let place = by_window(tools).and_then(|t| t.place.get());
                    let side = place.map_or(Side::Right, |p| p.side);
                    pane::paint(hwnd, |dc, r| {
                        draw_bar(dc, r, scale_of(hwnd), side, over.get(), down.get());
                    })
                }
                WM_MOUSEMOVE => {
                    if !watched.replace(true) {
                        split::watch_leave(hwnd);
                    }
                    if over.replace(on()) != over.get() {
                        pane::redraw(hwnd);
                    }
                    Some(LRESULT(0))
                }
                windows::Win32::UI::Controls::WM_MOUSELEAVE => {
                    watched.set(false);
                    over.set(None);
                    down.set(None);
                    pane::redraw(hwnd);
                    Some(LRESULT(0))
                }
                WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                    down.set(on());
                    pane::redraw(hwnd);
                    Some(LRESULT(0))
                }
                WM_LBUTTONUP => {
                    let was = down.take();
                    pane::redraw(hwnd);
                    if let Some(b) = on().filter(|b| was == Some(*b)) {
                        // (The bar may be gone after that.)
                        later(move || {
                            if let Some(t) = by_window(tools) {
                                b.press(&t);
                            }
                        });
                    }
                    Some(LRESULT(0))
                }
                _ => None,
            }
        },
    )
}

fn draw_bar(dc: HDC, r: RECT, s: f64, side: Side, over: Option<Button>, down: Option<Button>) {
    let look = pane::look();
    pane::fill(dc, r, look.back);
    let px = |v: f64| (v * s).round() as i32;
    let symbols = Font::new(12.0 * s, FW_NORMAL, pane::SYMBOLS);
    let cross = Font::new(9.0 * s, FW_NORMAL, pane::SYMBOLS);
    for (i, b) in (0..).zip(Button::ALL) {
        let at = Button::at(r, s, i);
        let hot = over == Some(b);
        if hot {
            let part = if down == Some(b) { 0.18 } else { 0.1 };
            let under = pane::mix(look.back, look.text, part);
            pane::pill(dc, at, (at.bottom - at.top) / 2, under);
        }
        let font = if b == Button::Close { &cross } else { &symbols };
        let ink = if hot { look.text } else { look.faint };
        let how = DT_SINGLELINE | DT_CENTER | DT_VCENTER;
        pane::write(dc, font, ink, b.look(side).0, at, how);
    }
    let text = over.map_or("Developer tools", |b| b.look(side).1);
    let font = Font::new(12.0 * s, FW_SEMIBOLD, pane::TEXT);
    let at = RECT {
        left: px(14.0),
        right: Button::at(r, s, 0).left - px(8.0),
        ..r
    };
    let ink = if over.is_some() {
        look.faint
    } else {
        look.text
    };
    let how = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS;
    pane::write(dc, &font, ink, text, at, how);
}

// ---- for the self-tests --------------------------------------------------------------

/// The tools of a tab: (on the screen, their window's title, where they are,
/// where the page inside them is), logical pixels.
#[cfg(debug_assertions)]
pub fn report(label: &str) -> Option<(bool, String, [f64; 4], [f64; 4])> {
    let t = of_tab(label)?;
    let s = scale_of(t.top());
    let logical =
        |r: RECT| [r.left, r.top, r.right - r.left, r.bottom - r.top].map(|v| f64::from(v) / s);
    let e = t.edges();
    let (_, bar) = pane::frame_in_parent(t.bar.hwnd())?;
    let (_, holder) = pane::frame_in_parent(t.holder)?;
    let (_, w) = pane::frame_in_parent(t.hwnd)?;
    let whole = RECT {
        bottom: holder.bottom,
        ..bar
    };
    let page = RECT {
        left: w.left + e.left,
        top: w.top + e.top,
        right: w.right - e.right,
        bottom: w.bottom - e.bottom,
    };
    let seen = unsafe { IsWindowVisible(t.hwnd) }.as_bool();
    Some((seen, title(t.hwnd), logical(whole), logical(page)))
}

/// Where a page is in its window, logical pixels.
#[cfg(debug_assertions)]
pub fn page_frame(webview: &Webview) -> Option<[f64; 4]> {
    let v = super::of(webview)?;
    let (top, r) = pane::frame_in_parent(v.container())?;
    let s = scale_of(top);
    Some([r.left, r.top, r.right - r.left, r.bottom - r.top].map(|v| f64::from(v) / s))
}

/// Press one of the bar's buttons: 0 turn, 1 apart, 2 close.
#[cfg(debug_assertions)]
pub fn press(label: &str, button: usize) {
    if let Some(t) = of_tab(label) {
        Button::ALL[button].press(&t);
    }
}

/// Drag the gap by so many logical pixels.
#[cfg(debug_assertions)]
pub fn pull(label: &str, by: f64) {
    if let Some(t) = of_tab(label) {
        let by = (by * scale_of(t.top())).round() as i32;
        drag(t.grip.hwnd(), t.hwnd, (0, 0), (by, 0));
        later(save);
    }
}

/// How many there are, closing ones too.
#[cfg(debug_assertions)]
pub fn count() -> usize {
    all().len()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: Rect = Rect {
        x: 8.0,
        y: 84.0,
        w: 1200.0,
        h: 700.0,
    };

    #[test]
    fn page_and_tools_share_the_room() {
        for side in [Side::Right, Side::Below] {
            for size in [(0.0, 0.0), (500.0, 300.0), (1.0, 1.0), (9999.0, 9999.0)] {
                let p = share(ALL, side, size);
                assert_eq!(p.side, side);
                // Nothing is left over, and the gap is as wide as any.
                match side {
                    Side::Right => {
                        assert_eq!(p.page.w + GAP + p.tools.w, ALL.w);
                        assert_eq!((p.gap.x, p.tools.right()), (p.page.right(), ALL.right()));
                        assert!(p.page.w >= LEAST_W.0 && p.tools.w >= LEAST_W.1);
                    }
                    Side::Below => {
                        assert_eq!(p.page.h + GAP + p.tools.h, ALL.h);
                        assert_eq!((p.gap.y, p.tools.bottom()), (p.page.bottom(), ALL.bottom()));
                        assert!(p.page.h >= LEAST_H.0 && p.tools.h >= LEAST_H.1);
                    }
                }
            }
        }
        assert_eq!(share(ALL, Side::Right, (500.0, 0.0)).tools.w, 500.0);
    }

    #[test]
    fn a_narrow_page_has_them_below() {
        let narrow = Rect { w: 500.0, ..ALL };
        assert_eq!(share(narrow, Side::Right, (0.0, 0.0)).side, Side::Below);
        // However small the window: nothing has a negative size.
        for (w, h) in [(300.0, 200.0), (100.0, 60.0), (10.0, 4.0)] {
            let p = share(Rect { w, h, ..ALL }, Side::Right, (0.0, 0.0));
            assert!(p.tools.h >= 0.0 && p.page.h >= 0.0, "{p:?}");
        }
    }
}
