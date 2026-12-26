//! Small windows Foxlite draws itself, inside a browser window and above its
//! web views: a page can't draw one, cover one or see that one is there.
//! None takes the keyboard by itself. Main thread.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::Wide;

/// What a pane does with a message; `None` leaves it to Windows.
type OnMessage = Rc<dyn Fn(HWND, u32, WPARAM, LPARAM) -> Option<LRESULT>>;

const CLASS: PCWSTR = w!("FoxlitePane");

thread_local! {
    static PANES: RefCell<HashMap<isize, OnMessage>> = RefCell::new(HashMap::new());
}

/// Gone from the screen with this.
pub struct Pane(HWND);

impl Pane {
    /// A hidden pane in window `parent`, read out as `name`.
    pub fn new(
        parent: HWND,
        name: &str,
        ex: WINDOW_EX_STYLE,
        on: impl Fn(HWND, u32, WPARAM, LPARAM) -> Option<LRESULT> + 'static,
    ) -> Option<Pane> {
        thread_local! {
            static CLASS_MADE: u16 = unsafe {
                RegisterClassW(&WNDCLASSW {
                    style: CS_DBLCLKS,
                    lpfnWndProc: Some(on_message),
                    hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
                    hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                    lpszClassName: CLASS,
                    ..Default::default()
                })
            };
        }
        CLASS_MADE.with(|_| ());
        let hwnd = unsafe {
            CreateWindowExW(
                ex | WS_EX_NOPARENTNOTIFY,
                CLASS,
                Wide::new(name).p(),
                WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
                0,
                0,
                0,
                0,
                Some(parent),
                None,
                None,
                None,
            )
        }
        .ok()?;
        PANES.with(|p| p.borrow_mut().insert(hwnd.0 as isize, Rc::new(on)));
        Some(Pane(hwnd))
    }

    pub fn hwnd(&self) -> HWND {
        self.0
    }

    pub fn visible(&self) -> bool {
        unsafe { IsWindowVisible(self.0) }.as_bool()
    }

    pub fn hide(&self) {
        let _ = unsafe { ShowWindow(self.0, SW_HIDE) };
    }

    /// Show it at `at` (the parent's pixels), above everything in its window
    /// or right below `under`.
    pub fn show(&self, at: RECT, under: Option<HWND>) {
        let _ = unsafe {
            SetWindowPos(
                self.0,
                Some(under.unwrap_or(HWND_TOP)),
                at.left,
                at.top,
                at.right - at.left,
                at.bottom - at.top,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        };
    }

    /// Only this much of it is there, for the eye and the mouse. (`region`
    /// belongs to Windows from here on.)
    pub fn shape(&self, region: HRGN) {
        unsafe { SetWindowRgn(self.0, Some(region), true) };
    }

    pub fn redraw(&self) {
        redraw(self.0);
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        let on = PANES.with(|p| p.borrow_mut().remove(&(self.0 .0 as isize)));
        drop(on);
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

pub fn redraw(hwnd: HWND) {
    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
}

unsafe extern "system" fn on_message(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let on = PANES.with(|p| p.borrow().get(&(hwnd.0 as isize)).cloned());
    if let Some(done) = on.and_then(|on| on(hwnd, message, wparam, lparam)) {
        return done;
    }
    match message {
        // Drawn whole, off the screen.
        WM_ERASEBKGND => LRESULT(1),
        // A click leaves the keyboard where it is.
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

// ---- drawing ---------------------------------------------------------------------

/// Answer `WM_PAINT`: `draw` gets the whole pane, which appears at once.
pub fn paint(hwnd: HWND, draw: impl FnOnce(HDC, RECT)) -> Option<LRESULT> {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let to = BeginPaint(hwnd, &mut ps);
        let r = client(hwnd);
        let dc = CreateCompatibleDC(Some(to));
        let map = CreateCompatibleBitmap(to, r.right.max(1), r.bottom.max(1));
        let before = SelectObject(dc, map.into());
        SetBkMode(dc, TRANSPARENT);
        draw(dc, r);
        let _ = BitBlt(to, 0, 0, r.right, r.bottom, Some(dc), 0, 0, SRCCOPY);
        SelectObject(dc, before);
        let _ = DeleteObject(map.into());
        let _ = DeleteDC(dc);
        let _ = EndPaint(hwnd, &ps);
    }
    Some(LRESULT(0))
}

pub fn client(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut r) };
    r
}

pub fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16)
}

/// `a` with `part` (0…1) of `b` in it.
pub fn mix(a: COLORREF, b: COLORREF, part: f64) -> COLORREF {
    let c = |shift: u32| {
        let (a, b) = (a.0 >> shift & 0xff, b.0 >> shift & 0xff);
        (f64::from(a) + (f64::from(b) - f64::from(a)) * part).round() as u8
    };
    rgb(c(0), c(8), c(16))
}

pub fn fill(dc: HDC, r: RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(dc, &r, brush);
        let _ = DeleteObject(brush.into());
    }
}

/// A filled rounded rectangle with a line around it.
pub fn round(dc: HDC, r: RECT, radius: i32, inside: COLORREF, line: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(inside);
        let pen = CreatePen(PS_SOLID, 1, line);
        let (b, p) = (SelectObject(dc, brush.into()), SelectObject(dc, pen.into()));
        let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, radius * 2, radius * 2);
        SelectObject(dc, b);
        SelectObject(dc, p);
        let _ = DeleteObject(brush.into());
        let _ = DeleteObject(pen.into());
    }
}

/// The shape of a `w`×`h` pane with round corners.
pub fn rounded(w: i32, h: i32, radius: i32) -> HRGN {
    unsafe { CreateRoundRectRgn(0, 0, w + 1, h + 1, radius * 2, radius * 2) }
}

pub struct Font(HFONT);

pub const TEXT: PCWSTR = w!("Segoe UI");
/// Windows' own symbols (10 and 11 both have this one).
pub const SYMBOLS: PCWSTR = w!("Segoe MDL2 Assets");

impl Font {
    /// `px`: physical pixels.
    pub fn new(px: f64, weight: FONT_WEIGHT, face: PCWSTR) -> Font {
        Font(unsafe {
            CreateFontW(
                -(px.round() as i32),
                0,
                0,
                0,
                weight.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                face,
            )
        })
    }

    pub fn handle(&self) -> HFONT {
        self.0
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        let _ = unsafe { DeleteObject(self.0.into()) };
    }
}

pub fn write(dc: HDC, font: &Font, color: COLORREF, text: &str, r: RECT, how: DRAW_TEXT_FORMAT) {
    if text.is_empty() {
        return;
    }
    let mut units: Vec<u16> = text.encode_utf16().collect();
    let mut r = r;
    unsafe {
        let before = SelectObject(dc, font.0.into());
        SetTextColor(dc, color);
        DrawTextW(dc, &mut units, &mut r, how | DT_NOPREFIX);
        SelectObject(dc, before);
    }
}

/// How high `text` is in lines of at most `w` pixels, and how wide.
pub fn measure(font: &Font, text: &str, w: i32) -> (i32, i32) {
    if text.is_empty() {
        return (0, 0);
    }
    let mut units: Vec<u16> = text.encode_utf16().collect();
    let mut r = RECT {
        right: w,
        ..Default::default()
    };
    unsafe {
        let dc = GetDC(None);
        let before = SelectObject(dc, font.0.into());
        DrawTextW(
            dc,
            &mut units,
            &mut r,
            DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX,
        );
        SelectObject(dc, before);
        ReleaseDC(None, dc);
    }
    (r.right - r.left, r.bottom - r.top)
}

/// Is the pointer over `hwnd`?
pub fn under_pointer(hwnd: HWND) -> bool {
    let (mut at, mut r) = (POINT::default(), RECT::default());
    unsafe {
        GetCursorPos(&mut at).is_ok()
            && GetWindowRect(hwnd, &mut r).is_ok()
            && PtInRect(&r, at).as_bool()
    }
}

/// Where a mouse message was, in the pane.
pub fn point(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xffff) as i16;
    let y = (lparam.0 >> 16 & 0xffff) as i16;
    (i32::from(x), i32::from(y))
}

/// The window `hwnd` is in and where it is there: left, top, width, height.
pub fn frame_in_parent(hwnd: HWND) -> Option<(HWND, RECT)> {
    unsafe {
        let parent = GetAncestor(hwnd, GA_ROOT);
        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r).ok()?;
        let mut corners = [
            POINT {
                x: r.left,
                y: r.top,
            },
            POINT {
                x: r.right,
                y: r.bottom,
            },
        ];
        MapWindowPoints(None, Some(parent), &mut corners);
        Some((
            parent,
            RECT {
                left: corners[0].x,
                top: corners[0].y,
                right: corners[1].x,
                bottom: corners[1].y,
            },
        ))
    }
}

/// The colours of a pane, after the chrome's.
pub struct Look {
    pub back: COLORREF,
    pub line: COLORREF,
    pub text: COLORREF,
    pub faint: COLORREF,
    pub hover: COLORREF,
    pub accent: COLORREF,
    pub on_accent: COLORREF,
    pub dark: bool,
}

pub fn look() -> Look {
    let style = super::split::style();
    let c = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let (r, g, b) = style.accent;
    let accent = rgb(c(r), c(g), c(b));
    // Black or white, whichever reads better on the accent.
    let bright = 0.2126 * r + 0.7152 * g + 0.0722 * b > 0.45;
    let on_accent = if bright {
        rgb(24, 18, 12)
    } else {
        rgb(255, 255, 255)
    };
    if style.dark {
        Look {
            back: rgb(38, 36, 44),
            line: rgb(66, 63, 75),
            text: rgb(242, 240, 246),
            faint: rgb(172, 167, 184),
            hover: rgb(56, 53, 64),
            accent,
            on_accent,
            dark: true,
        }
    } else {
        Look {
            back: rgb(255, 255, 255),
            line: rgb(214, 210, 222),
            text: rgb(30, 26, 38),
            faint: rgb(98, 92, 112),
            hover: rgb(240, 238, 244),
            accent,
            on_accent,
            dark: false,
        }
    }
}
