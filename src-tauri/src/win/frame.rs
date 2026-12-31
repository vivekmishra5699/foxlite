//! The frame of a browser window: Windows' own — its shadow and corners, the
//! edges that resize it, snapping, the animations — but without the title
//! bar. The tabs have that row (as in other browsers), and at its right end
//! are the buttons to minimise, maximise and close: a small window above the
//! web views (`pane`), which tells Windows what each of them is. So Windows 11
//! shows its snap layouts over the middle one.
//!
//! Windows 11 gives a window corners of 8 pixels and no say in it. Ours are
//! rounder: the window is see-through outside the arc (`shape`). What lies in
//! a corner has to leave it out as well: the chrome does (`--radius-win`,
//! styles.css), and the buttons. The shadow Windows draws begins at its own
//! corners, so the piece between those and ours is painted here (`Shade`):
//! without it a bright desktop shines through as a white sliver.
//!
//! What is painted inside of that is the business of `sheet`.
//!
//! tao still takes the window for one with a title bar, and adds one to every
//! size it is asked for: `set_inner_size` is for that. Main thread.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use windows::core::{s, w, BOOL};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmEnableBlurBehindWindow, DwmExtendFrameIntoClientArea, DwmGetWindowAttribute,
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_VISIBLE_FRAME_BORDER_THICKNESS,
    DWM_BB_BLURREGION, DWM_BB_ENABLE, DWM_BLURBEHIND,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, RemoveWindowSubclass, SHAppBarMessage, SetWindowSubclass, ABE_BOTTOM,
    ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAREX, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::pane::{self, Font, Pane};
use super::scale_of;
use super::sheet::Sheet;
use crate::layout::WINDOW_BUTTONS;

/// How much of the top edge resizes the window (logical pixels). The chrome
/// has the same over its part (`#top-edge`, styles.css).
const GRIP: f64 = 4.0;
/// How far from a corner an edge resizes both ways.
const CORNER: f64 = 12.0;
/// What is left for a taskbar that hides itself, so the pointer can call it.
const TASKBAR: i32 = 2;
const SYMBOL: f64 = 10.0;
/// How round the window is (logical pixels). The page in it is as round
/// (`corners`), and so is the chrome (`--radius-win`).
pub const ROUND: f64 = 14.0;
/// How round Windows 11 would have it.
const WINDOWS_ROUND: f64 = 8.0;

const SUBCLASS: usize = 0xF0C5;
const WM_NCMOUSELEAVE: u32 = 0x02A2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Button {
    Minimise,
    Maximise,
    Close,
}

impl Button {
    const ALL: [Button; 3] = [Button::Minimise, Button::Maximise, Button::Close];

    /// What Windows calls it.
    fn place(self) -> u32 {
        match self {
            Button::Minimise => HTMINBUTTON,
            Button::Maximise => HTMAXBUTTON,
            Button::Close => HTCLOSE,
        }
    }

    fn at(place: WPARAM) -> Option<Button> {
        let mut all = Button::ALL.into_iter();
        all.find(|b| b.place() as usize == place.0)
    }

    fn symbol(self, maximised: bool) -> &'static str {
        match self {
            Button::Minimise => "\u{E921}",
            Button::Maximise if maximised => "\u{E923}",
            Button::Maximise => "\u{E922}",
            Button::Close => "\u{E8BB}",
        }
    }

    fn press(self, window: HWND) {
        let command = match self {
            Button::Minimise => SC_MINIMIZE,
            Button::Maximise if maximised(window) => SC_RESTORE,
            Button::Maximise => SC_MAXIMIZE,
            Button::Close => SC_CLOSE,
        };
        tell(window, command);
    }
}

fn tell(window: HWND, command: u32) {
    let command = WPARAM(command as usize);
    let _ = unsafe { PostMessageW(Some(window), WM_SYSCOMMAND, command, LPARAM(0)) };
}

struct Frame {
    buttons: Option<Pane>,
    /// How high the layout wants the buttons, and the row they are in
    /// (logical pixels; 0: it doesn't).
    row: Cell<f64>,
    /// The layout leaves the corners to the frame. (A web app's page reaches
    /// into them.)
    round: Cell<bool>,
    /// The corners as they are: how round (physical pixels), and the size of
    /// the window then.
    cut: Cell<Option<(i32, i32, i32)>>,
    /// Its title bar would be that of the active window: the shadow is darker.
    active: Cell<bool>,
}

thread_local! {
    static FRAMES: RefCell<HashMap<isize, Rc<Frame>>> = RefCell::new(HashMap::new());
}

fn frame(window: HWND) -> Option<Rc<Frame>> {
    FRAMES.with(|f| f.borrow().get(&(window.0 as isize)).cloned())
}

/// Take the title bar off `window`, which was just made. The room inside it
/// stays as large as it was asked for.
pub fn take_title_bar(window: HWND) {
    if !super::is_main() {
        let window = window.0 as isize;
        super::post(move || take_title_bar(HWND(window as *mut _)));
        return;
    }
    if frame(window).is_some() || !has_title(window) {
        return;
    }
    if !unsafe { SetWindowSubclass(window, Some(on_message), SUBCLASS, 0) }.as_bool() {
        return;
    }
    let mine = Rc::new(Frame {
        buttons: new_buttons(window),
        row: Cell::new(crate::layout::TAB_ROW),
        round: Cell::new(false),
        cut: Cell::new(None),
        active: Cell::new(unsafe { GetForegroundWindow() } == window),
    });
    FRAMES.with(|f| f.borrow_mut().insert(window.0 as isize, mine));
    shrink(window);
    place(window);
}

/// The window opened with room for a title bar: that much less, please.
fn shrink(window: HWND) {
    let title = title_height(window);
    let again = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE | SWP_FRAMECHANGED;
    unsafe {
        if maximised(window) || IsIconic(window).as_bool() {
            // Where it will be once it is a normal window again.
            let mut later = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            if GetWindowPlacement(window, &mut later).is_ok() {
                later.rcNormalPosition.bottom -= title;
                let _ = SetWindowPlacement(window, &later);
            }
            let _ = SetWindowPos(window, None, 0, 0, 0, 0, again | SWP_NOSIZE);
            return;
        }
        let mut r = RECT::default();
        if GetWindowRect(window, &mut r).is_ok() {
            let (w, h) = (r.right - r.left, r.bottom - r.top - title);
            let _ = SetWindowPos(window, None, 0, 0, w, h, again);
        }
    }
}

/// Make the room inside `window` this large (physical pixels). `false`: it
/// has its title bar still, and tao knows how. For self-tests.
#[cfg(debug_assertions)]
pub fn set_inner_size(window: HWND, w: i32, h: i32) -> bool {
    if !is_ours(window) || !has_title(window) {
        return false;
    }
    let b = borders(window);
    let (w, h) = (w + b.right - b.left, h + b.bottom);
    let how = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE;
    unsafe { SetWindowPos(window, None, 0, 0, w, h, how) }.is_ok()
}

/// Is its title bar gone?
pub fn is_ours(window: HWND) -> bool {
    frame(window).is_some()
}

/// What Windows draws around a window like this one: the rectangle inside
/// grows by that. (`top` counts the title bar.)
pub fn borders(window: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        let style = WINDOW_STYLE(GetWindowLongW(window, GWL_STYLE) as u32);
        let ex = WINDOW_EX_STYLE(GetWindowLongW(window, GWL_EXSTYLE) as u32);
        let _ = AdjustWindowRectExForDpi(&mut r, style, false, ex, GetDpiForWindow(window));
    }
    r
}

/// The title bar and the edge above it: all of it is the window's now.
fn title_height(window: HWND) -> i32 {
    -borders(window).top
}

/// In full screen a window has no frame at all.
fn has_title(window: HWND) -> bool {
    let style = unsafe { GetWindowLongW(window, GWL_STYLE) } as u32;
    style & WS_CAPTION.0 == WS_CAPTION.0
}

fn maximised(window: HWND) -> bool {
    unsafe { IsZoomed(window) }.as_bool()
}

/// The buttons are so high now (logical pixels), or not there at all: 0 (zen
/// hides them with the tabs). `round`: no page reaches into the corners.
pub fn show(window: HWND, row: f64, round: bool) {
    if !super::is_main() {
        let window = window.0 as isize;
        super::post(move || show(HWND(window as *mut _), row, round));
        return;
    }
    if let Some(f) = frame(window) {
        f.row.set(row);
        f.round.set(round);
        place(window);
        shape(window);
    }
}

/// Self-tests: are they on the screen?
#[cfg(debug_assertions)]
pub fn buttons_shown(window: HWND) -> bool {
    frame(window).is_some_and(|f| f.buttons.as_ref().is_some_and(Pane::visible))
}

/// Self-tests: where they are in the window, in physical pixels.
#[cfg(debug_assertions)]
pub fn buttons_at(window: HWND) -> Option<RECT> {
    let f = frame(window)?;
    pane::frame_in_parent(f.buttons.as_ref()?.hwnd()).map(|(_, r)| r)
}

/// The look changed: dark or light, or the colour theme.
pub fn repaint() {
    let all: Vec<isize> = FRAMES.with(|f| f.borrow().keys().copied().collect());
    for window in all.into_iter().map(|w| HWND(w as *mut _)) {
        paint_window(window, None);
        if let Some(b) = frame(window).as_ref().and_then(|f| f.buttons.as_ref()) {
            b.redraw();
        }
    }
    super::corners::repaint();
    super::tools::repaint();
}

/// A setting changed that says what windows look like (or Windows' contrast
/// theme).
pub fn dress(app: &tauri::AppHandle) {
    if super::sheet::choose(app) {
        super::post(repaint);
    }
}

/// …or somebody is making a theme (`custom_theme::try_theme`).
pub fn try_on(theme: &crate::custom_theme::CustomTheme) {
    if super::sheet::try_on(theme) {
        super::post(repaint);
    }
}

/// Foxlite quits.
pub(super) fn leave() {
    drop(FRAMES.with(|f| std::mem::take(&mut *f.borrow_mut())));
}

/// Put the buttons where they belong: top right, above everything.
fn place(window: HWND) {
    let Some(f) = frame(window) else { return };
    let Some(b) = &f.buttons else { return };
    if f.row.get() <= 0.0 || !has_title(window) {
        if b.visible() {
            b.hide();
        }
        return;
    }
    let s = scale_of(window);
    let inside = pane::client(window);
    if inside.right == 0 {
        return;
    }
    let (w, h) = ((WINDOW_BUTTONS * s).round(), (f.row.get() * s).round());
    let want = RECT {
        left: inside.right - w as i32,
        top: 0,
        right: inside.right,
        bottom: h as i32,
    };
    let there = pane::frame_in_parent(b.hwnd()).is_some_and(|(_, r)| r == want);
    if !(there && pane::floats(b.hwnd()) && b.visible()) {
        b.show(want, None);
        b.redraw();
    }
}

// ---- its corners -------------------------------------------------------------------

/// Is this a Windows that rounds windows, and would it round this one? (Not
/// one that fills the screen or lies along its edges.)
fn may_be_round(window: HWND) -> bool {
    type IsArranged = unsafe extern "system" fn(HWND) -> i32;
    thread_local! {
        // Safety: that is what it looks like (Windows 10 1903 and later).
        static ARRANGED: Option<IsArranged> = unsafe {
            GetModuleHandleW(w!("user32.dll"))
                .ok()
                .and_then(|m| GetProcAddress(m, s!("IsWindowArranged")))
                .map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, IsArranged>(f))
        };
    }
    let arranged = || ARRANGED.with(|f| f.is_some_and(|f| unsafe { f(window) } != 0));
    super::system::windows_11() && has_title(window) && !maximised(window) && !arranged()
}

/// How round `window` is, in physical pixels.
fn radius(window: HWND, f: &Frame) -> i32 {
    if f.round.get() && may_be_round(window) {
        (ROUND * scale_of(window)).round() as i32
    } else {
        0
    }
}

/// Give the window its corners. A window with round ones is see-through
/// wherever nothing opaque is painted: `paint_window` sees to that.
fn shape(window: HWND) {
    let Some(f) = frame(window) else { return };
    if unsafe { IsIconic(window) }.as_bool() {
        return;
    }
    let (inside, r) = (pane::client(window), radius(window, &f));
    let cut = (r, inside.right, inside.bottom);
    let before = f.cut.replace(Some(cut));
    if before == Some(cut) {
        return;
    }
    if before.map_or(0, |b| b.0).min(1) != r.min(1) {
        see_through(window, r > 0);
    }
    paint_window(window, None);
    if before.is_none_or(|b| b.0 != r) {
        if let Some(b) = &f.buttons {
            b.redraw();
        }
    }
}

fn see_through(window: HWND, on: bool) {
    unsafe {
        // (No place where Windows should blur what is behind it.)
        let nowhere = CreateRectRgn(0, 0, -1, -1);
        // (The two don't go together when it is switched off.)
        let where_ = if on { DWM_BB_BLURREGION } else { 0 };
        let how = DWM_BLURBEHIND {
            dwFlags: DWM_BB_ENABLE | where_,
            fEnable: on.into(),
            hRgnBlur: nowhere,
            ..Default::default()
        };
        if let Err(e) = DwmEnableBlurBehindWindow(window, &how) {
            crate::dbg_log!("the window keeps Windows' corners: {e}");
        }
        let _ = DeleteObject(nowhere.into());
        // The line Windows draws round a window has Windows' corners.
        const NONE: u32 = 0xFFFF_FFFE;
        const USUAL: u32 = 0xFFFF_FFFF;
        let line = if on { NONE } else { USUAL };
        let line = std::ptr::from_ref(&line).cast();
        let _ = DwmSetWindowAttribute(window, DWMWA_BORDER_COLOR, line, 4);
        // (`Sheet` has one of its own.)
        // Where that line was at the top, Windows paints the window's colour
        // up to its own corners, unless the frame reaches in there.
        let edge = MARGINS {
            cyTopHeight: if on { top_line(window) } else { 0 },
            ..Default::default()
        };
        let _ = DwmExtendFrameIntoClientArea(window, &edge);
    }
}

/// How thick the line is that Windows draws round `window` (physical pixels).
fn top_line(window: HWND) -> i32 {
    let mut thick = 0u32;
    let to = std::ptr::from_mut(&mut thick).cast();
    let _ = unsafe { DwmGetWindowAttribute(window, DWMWA_VISIBLE_FRAME_BORDER_THICKNESS, to, 4) };
    thick.clamp(1, 4) as i32
}

/// How dark Windows' shadow is right outside the window, 0…1, along the arc
/// of a corner: where it meets the side of the window, in the middle, and
/// where it meets the top (or bottom) edge.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Shade([f64; 3]);

impl Shade {
    /// As measured on Windows 11, for the upper and the lower corners.
    fn of(dark: bool, active: bool, low: bool) -> Shade {
        Shade(match (dark, active, low) {
            (true, true, false) => [0.23, 0.17, 0.20],
            (true, true, true) => [0.40, 0.41, 0.49],
            (true, false, false) => [0.18, 0.125, 0.13],
            (true, false, true) => [0.30, 0.31, 0.38],
            (false, true, false) => [0.10, 0.07, 0.08],
            (false, true, true) => [0.19, 0.20, 0.24],
            (false, false, false) => [0.08, 0.045, 0.05],
            (false, false, true) => [0.15, 0.15, 0.18],
        })
    }

    /// At a pixel of the top left corner (`part_inside`).
    fn at(self, x: i32, y: i32, r: i32) -> f64 {
        let from = |v: i32| f64::from(r - v) - 0.5;
        let [side, middle, end] = self.0;
        // 0: at the side; 1: in the middle; 2: at the top.
        let way = from(y).atan2(from(x)) / std::f64::consts::FRAC_PI_4;
        if way < 1.0 {
            side + (middle - side) * way.max(0.0)
        } else {
            middle + (end - middle) * (way - 1.0).min(1.0)
        }
    }
}

/// "Show shadows under windows", in Windows' settings.
fn has_shadow() -> bool {
    let mut on = BOOL(1);
    let to = std::ptr::from_mut(&mut on).cast();
    let how = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
    let _ = unsafe { SystemParametersInfoW(SPI_GETDROPSHADOW, 0, Some(to), how) };
    on.as_bool()
}

/// Where the squares of `r` pixels in the corners of `inside` are.
fn corners_of(inside: RECT, r: i32) -> [(i32, i32); 4] {
    let (right, low) = (inside.right - r, inside.bottom - r);
    [(0, 0), (right, 0), (0, low), (right, low)]
}

/// How much of each pixel in the top left corner is inside an arc of `r`
/// pixels, row by row. (Worked out once: a window that is being sized needs
/// them each time.)
fn arc(r: i32) -> Rc<Vec<f64>> {
    arc_in(r, 0)
}

/// …of an arc that is `line` pixels further in.
fn arc_in(r: i32, line: i32) -> Rc<Vec<f64>> {
    type Arcs = HashMap<(i32, i32), Rc<Vec<f64>>>;
    thread_local! {
        static ARCS: RefCell<Arcs> = RefCell::new(HashMap::new());
    }
    ARCS.with(|a| {
        let mut all = a.borrow_mut();
        let part = |i| part_inside(i % r, i / r, r, r - line);
        let new = || Rc::new((0..r * r).map(part).collect());
        all.entry((r, line)).or_insert_with(new).clone()
    })
}

fn part_inside(x: i32, y: i32, r: i32, arc: i32) -> f64 {
    const PARTS: i32 = 8;
    let at = |v: i32, n: i32| f64::from(r - v) - (f64::from(n) + 0.5) / f64::from(PARTS);
    let all = (0..PARTS * PARTS).filter(|i| at(x, i % PARTS).hypot(at(y, i / PARTS)) <= arc.into());
    all.count() as f64 / f64::from(PARTS * PARTS)
}

/// The window as it is to look now.
pub(super) fn sheet(window: HWND) -> Sheet {
    let inside = pane::client(window);
    let size = (inside.right, inside.bottom);
    Sheet::new(size, scale_of(window), is_dark())
}

/// How wide the line at its edge is, in physical pixels.
fn edge(window: HWND) -> i32 {
    (scale_of(window) + 0.25).floor().max(1.0) as i32
}

/// Paint the window itself (`only`: no more than that of it), which is seen
/// where no web view is and through Foxlite's own pages; and nothing outside
/// the arcs but the shadow. Also what is below the web views: one that shows
/// nothing yet must not be a hole.
fn paint_window(window: HWND, only: Option<RECT>) {
    let Some(f) = frame(window) else { return };
    let r = f.cut.get().map_or(0, |c| c.0);
    let inside = pane::client(window);
    // (One that fills the screen has no edge.)
    let line = if r > 0 { edge(window) } else { 0 };
    unsafe {
        let to = GetDCEx(Some(window), None, DCX_CACHE);
        for (x, y) in corners_of(inside, r).into_iter().filter(|_| r > 0) {
            ExcludeClipRect(to, x, y, x + r, y + r);
        }
        sheet(window).paint(to, only.unwrap_or(inside), line);
        ReleaseDC(Some(window), to);
    }
    paint_corners(window, &f);
}

pub(super) fn is_dark() -> bool {
    super::app().is_none_or(crate::windows::look_dark)
}

fn paint_corners(window: HWND, f: &Frame) {
    let r = f.cut.get().map_or(0, |c| c.0);
    if r > 0 {
        let dark = is_dark();
        let (sheet, inside) = (sheet(window), pane::client(window));
        let (all, within) = (arc(r), arc_in(r, edge(window)));
        let shadow = has_shadow();
        // Windows' shadow begins at its arc, inside the line round the window.
        // That line is outside but for the top one.
        let line = top_line(window);
        let theirs = (WINDOWS_ROUND * scale_of(window)).round() as i32 - line;
        let their_arc = arc(theirs);
        let to = unsafe { GetDCEx(Some(window), None, DCX_CACHE) };
        for (i, (left, top)) in (0..).zip(corners_of(inside, r)) {
            let low = i >= 2;
            let shade = Shade::of(dark, f.active.get(), low);
            pane::blit(to, left, top, r, r, |x, y| {
                let (at_x, at_y) = (left + x, top + y);
                let x = if i % 2 == 1 { r - 1 - x } else { x };
                let y = if low { r - 1 - y } else { y };
                let shadow = match if low { y } else { y - line } {
                    _ if !shadow => 0.0,
                    ..0 => 0.0,
                    y if x < theirs && y < theirs => their_arc[(y * theirs + x) as usize],
                    _ => 1.0,
                };
                let i = (y * r + x) as usize;
                let part = all[i];
                if part == 0.0 {
                    return corner_pixel(0.0, (0, 0, 0), shadow * shade.at(x, y, r));
                }
                // The line goes round the bend, as bright as the straight
                // ones it comes from.
                let up = match f64::from(x - y) / f64::from(r) {
                    _ if low => 0.0,
                    way => (way + 1.0) / 2.0,
                };
                let c = sheet.edge_at(at_x, at_y, up, 1.0 - within[i] / part);
                corner_pixel(part, c, shadow * shade.at(x, y, r))
            });
        }
        unsafe { ReleaseDC(Some(window), to) };
    }
    let _ = unsafe { GdiFlush() };
}

/// A pixel in a corner, of which `part` is inside the arc: there it has the
/// window's colour `c`, outside it is as dark as the shadow. (Blue, green,
/// red, how much of it.)
fn corner_pixel(part: f64, c: (u8, u8, u8), shadow: f64) -> [u8; 4] {
    let v = |c: u8| (f64::from(c) * part).round() as u8;
    let all = part + (1.0 - part) * shadow;
    [v(c.2), v(c.1), v(c.0), (255.0 * all).round() as u8]
}

// ---- the window --------------------------------------------------------------------

unsafe extern "system" fn on_message(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    let as_usual = || DefSubclassProc(window, message, wparam, lparam);
    match message {
        WM_NCCALCSIZE if wparam.0 != 0 && has_title(window) => {
            let inside = &mut (*(lparam.0 as *mut NCCALCSIZE_PARAMS)).rgrc[0];
            let top = inside.top;
            let done = as_usual();
            if done.0 != 0 {
                return done;
            }
            let inside = &mut (*(lparam.0 as *mut NCCALCSIZE_PARAMS)).rgrc[0];
            inside.top = top;
            if maximised(window) {
                // Its edges are off the screen then.
                let dpi = GetDpiForWindow(window);
                inside.top += GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi)
                    + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                leave_taskbar(window, inside);
            }
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let hit = as_usual();
            if hit.0 != HTCLIENT as isize || !has_title(window) {
                return hit;
            }
            // Where no web view is: the gaps around the page, and the row
            // beside the sidebar.
            let (x, y) = inside_of(window, lparam);
            let s = scale_of(window);
            if let Some(edge) = top_edge(window, x, y) {
                return LRESULT(edge as isize);
            }
            let row = frame(window).map_or(0.0, |f| f.row.get());
            if f64::from(y) < row * s {
                return LRESULT(HTCAPTION as isize);
            }
            hit
        }
        WM_GETMINMAXINFO => {
            let done = as_usual();
            if has_title(window) {
                (*(lparam.0 as *mut MINMAXINFO)).ptMinTrackSize.y -= title_height(window);
            }
            done
        }
        WM_ERASEBKGND => {
            // (No more than what Windows asks for: often a gap that a pane has
            // left.)
            let mut only = RECT::default();
            if GetClipBox(HDC(wparam.0 as *mut _), &mut only) != NULLREGION {
                paint_window(window, Some(only));
            }
            LRESULT(1)
        }
        // First of all: what is new of the window is a hole until then.
        WM_WINDOWPOSCHANGED => {
            shape(window);
            as_usual()
        }
        WM_SETTINGCHANGE => {
            let done = as_usual();
            super::later(|| super::app().into_iter().for_each(dress));
            done
        }
        // (Dragged to the edge of the screen, or away from it.)
        WM_EXITSIZEMOVE => {
            let done = as_usual();
            shape(window);
            done
        }
        WM_DPICHANGED => {
            // tao makes it a title bar higher on every other screen: what
            // Windows suggests is right.
            let want = *(lparam.0 as *const RECT);
            let done = as_usual();
            if has_title(window) && !maximised(window) {
                let _ = SetWindowPos(
                    window,
                    None,
                    want.left,
                    want.top,
                    want.right - want.left,
                    want.bottom - want.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            place(window);
            done
        }
        WM_SIZE | WM_STYLECHANGED => {
            let done = as_usual();
            place(window);
            if let Some(b) = frame(window).as_ref().and_then(|f| f.buttons.as_ref()) {
                b.redraw();
            }
            done
        }
        WM_NCACTIVATE => {
            let done = as_usual();
            if let Some(f) = frame(window) {
                let active = wparam.0 != 0;
                if f.active.replace(active) != active {
                    paint_corners(window, &f);
                }
                if let Some(b) = &f.buttons {
                    b.redraw();
                }
            }
            done
        }
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(window, Some(on_message), SUBCLASS);
            let gone = FRAMES.with(|f| f.borrow_mut().remove(&(window.0 as isize)));
            drop(gone);
            as_usual()
        }
        _ => as_usual(),
    }
}

/// A maximised window that covers its whole screen keeps a taskbar that
/// hides itself from coming back.
fn leave_taskbar(window: HWND, inside: &mut RECT) {
    let mut screen = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(monitor, &mut screen).as_bool() {
            return;
        }
    }
    let hides = |edge: u32| {
        let mut ask = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            uEdge: edge,
            rc: screen.rcMonitor,
            ..Default::default()
        };
        unsafe { SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut ask) != 0 }
    };
    if hides(ABE_BOTTOM) {
        inside.bottom = inside.bottom.min(screen.rcMonitor.bottom - TASKBAR);
    }
    if hides(ABE_TOP) {
        inside.top = inside.top.max(screen.rcMonitor.top + TASKBAR);
    }
    if hides(ABE_LEFT) {
        inside.left = inside.left.max(screen.rcMonitor.left + TASKBAR);
    }
    if hides(ABE_RIGHT) {
        inside.right = inside.right.min(screen.rcMonitor.right - TASKBAR);
    }
}

/// Where a `WM_NCHITTEST` was, inside `window`.
fn inside_of(window: HWND, lparam: LPARAM) -> (i32, i32) {
    let (x, y) = pane::point(lparam);
    let mut at = POINT { x, y };
    let _ = unsafe { ScreenToClient(window, &mut at) };
    (at.x, at.y)
}

/// The edge at the top of `window`, which isn't outside it like the others.
fn top_edge(window: HWND, x: i32, y: i32) -> Option<u32> {
    let s = scale_of(window);
    if maximised(window) || f64::from(y) >= GRIP * s {
        return None;
    }
    let corner = (CORNER * s) as i32;
    Some(if x < corner {
        HTTOPLEFT
    } else if x >= pane::client(window).right - corner {
        HTTOPRIGHT
    } else {
        HTTOP
    })
}

/// The menu of the window (Restore, Move, Size…), where the pointer is.
/// Waits until it is closed.
pub fn show_menu(window: HWND) {
    unsafe {
        let menu = GetSystemMenu(window, false);
        if menu.is_invalid() {
            return;
        }
        let big = maximised(window);
        for (item, on) in [
            (SC_RESTORE, big),
            (SC_MOVE, !big),
            (SC_SIZE, !big),
            (SC_MINIMIZE, true),
            (SC_MAXIMIZE, !big),
            (SC_CLOSE, true),
        ] {
            let how = if on { MF_ENABLED } else { MF_GRAYED };
            let _ = EnableMenuItem(menu, item, MF_BYCOMMAND | how);
        }
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        let how = TPM_RETURNCMD | TPM_RIGHTBUTTON;
        let chosen = TrackPopupMenu(menu, how, at.x, at.y, None, window, None);
        if chosen.0 != 0 {
            tell(window, chosen.0 as u32);
        }
    }
}

// ---- its buttons -------------------------------------------------------------------

#[derive(Default)]
struct Mouse {
    over: Cell<Option<Button>>,
    down: Cell<Option<Button>>,
    watched: Cell<bool>,
}

fn new_buttons(window: HWND) -> Option<Pane> {
    let mouse = Mouse::default();
    // (A screen reader has the window's own buttons.)
    let on = move |hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM| {
        let done = Some(LRESULT(0));
        // The edges resize the window: its business.
        let edge = || Button::at(wparam).is_none();
        let pass = || Some(unsafe { SendMessageW(window, message, Some(wparam), Some(lparam)) });
        match message {
            WM_NCHITTEST => {
                let (x, y) = inside_of(window, lparam);
                let hit = top_edge(window, x, y).unwrap_or_else(|| {
                    let r = pane::client(hwnd);
                    let (x, _) = inside_of(hwnd, lparam);
                    let n = (x * 3 / r.right.max(1)).clamp(0, 2);
                    Button::ALL[n as usize].place()
                });
                Some(LRESULT(hit as isize))
            }
            WM_NCMOUSEMOVE => {
                if !mouse.watched.replace(true) {
                    watch_leave(hwnd);
                }
                let now = Button::at(wparam);
                if mouse.over.replace(now) != now {
                    pane::redraw(hwnd);
                }
                // (Windows shows the snap layouts.)
                None
            }
            WM_NCMOUSELEAVE => {
                mouse.watched.set(false);
                mouse.over.set(None);
                mouse.down.set(None);
                pane::redraw(hwnd);
                done
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK => {
                if edge() {
                    return pass();
                }
                mouse.down.set(Button::at(wparam));
                pane::redraw(hwnd);
                done
            }
            WM_NCLBUTTONUP => {
                if edge() {
                    return pass();
                }
                let was = mouse.down.take();
                pane::redraw(hwnd);
                if let Some(b) = Button::at(wparam).filter(|b| was == Some(*b)) {
                    b.press(window);
                }
                done
            }
            WM_NCRBUTTONDOWN | WM_NCRBUTTONDBLCLK | WM_NCRBUTTONUP => done,
            pane::DRAW => pane::sheer(hwnd, |to| draw(to, window, &mouse)),
            _ => None,
        }
    };
    Pane::sheer(window, "", on)
}

/// Ask for `WM_NCMOUSELEAVE`.
fn watch_leave(hwnd: HWND) {
    let mut ask = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE | TME_NONCLIENT,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    let _ = unsafe { TrackMouseEvent(&mut ask) };
}

fn draw(to: &mut pane::Sheer, window: HWND, mouse: &Mouse) {
    let Some(f) = frame(window) else { return };
    let white = pane::rgb(255, 255, 255);
    let ink = if is_dark() {
        white
    } else {
        pane::rgb(24, 22, 30)
    };
    let active = unsafe { GetForegroundWindow() } == window;
    let big = maximised(window);
    let font = Font::new(SYMBOL * scale_of(window), FW_NORMAL, pane::SYMBOLS);
    let (w, h) = (to.w, to.h);
    for (n, b) in (0..).zip(Button::ALL) {
        let at = RECT {
            left: w * n / 3,
            top: 0,
            right: w * (n + 1) / 3,
            bottom: h,
        };
        let over = mouse.over.get() == Some(b);
        let down = over && mouse.down.get() == Some(b);
        // As Windows has them: what is under the symbol, and how strong both
        // are.
        let (under, on) = match b {
            Button::Close if over => {
                let part = if down { 0.88 } else { 1.0 };
                (Some((pane::rgb(196, 43, 28), part)), (white, 1.0))
            }
            _ if down => (Some((ink, 0.06)), (ink, 0.75)),
            _ if over => (Some((ink, 0.1)), (ink, 1.0)),
            _ if active => (None, (ink, 0.88)),
            _ => (None, (ink, 0.45)),
        };
        if let Some((colour, part)) = under {
            to.lay(at, colour, |_, _| part);
        }
        to.write(at, &font, on.0, on.1, b.symbol(big));
    }
    // (They end where the window does: top right. Its corner is left out.)
    let r = f.cut.get().map_or(0, |c| c.0);
    let (all, corner) = (arc(r), (w - r, 0));
    let at = RECT {
        left: corner.0,
        top: 0,
        right: w,
        bottom: r,
    };
    to.keep(at, |x, y| all[(y * r + w - 1 - x) as usize]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_corner_is_the_window_inside_and_its_shadow_outside() {
        let c = (30, 28, 36);
        assert_eq!(corner_pixel(1.0, c, 0.4), [36, 28, 30, 255]);
        assert_eq!(corner_pixel(0.0, c, 0.4), [0, 0, 0, 102]);
        assert_eq!(corner_pixel(0.0, c, 0.0), [0; 4]);
        // Never more colour than there is of the pixel.
        for part in (0..=64).map(|n| f64::from(n) / 64.0) {
            let [blue, green, red, all] = corner_pixel(part, (255, 255, 255), 0.0);
            assert!(blue <= all && green <= all && red <= all);
        }
    }

    #[test]
    fn the_shadow_goes_evenly_from_the_side_to_the_edge() {
        let shade = Shade([0.1, 0.2, 0.4]);
        let r = 100;
        assert!((shade.at(0, r - 1, r) - 0.1).abs() < 0.01);
        assert!((shade.at(10, 10, r) - 0.2).abs() < 0.01);
        assert!((shade.at(r - 1, 0, r) - 0.4).abs() < 0.01);
    }
}
