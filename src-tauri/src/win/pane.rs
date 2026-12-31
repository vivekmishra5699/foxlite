//! Small windows Foxlite draws itself, inside a browser window and above its
//! web views: a page can't draw one, cover one or see that one is there.
//! None takes the keyboard by itself. Main thread.
//!
//! WebView2 has its pages composed by Windows, above anything that is drawn
//! into the browser window, however the windows in it are piled up. A layered
//! window is composed the same way, so it keeps its place in the pile
//! (`windows/app.manifest`: only for programs made for Windows 8 or later).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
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

/// The window right above `hwnd`.
pub fn above(hwnd: HWND) -> Option<HWND> {
    unsafe { GetWindow(hwnd, GW_HWNDPREV) }.ok()
}

/// Is `hwnd` above every web view (but itself)?
pub fn floats(hwnd: HWND) -> bool {
    let mut next = above(hwnd);
    while let Some(w) = next {
        let mut name = [0u16; 16];
        let n = unsafe { GetClassNameW(w, &mut name) } as usize;
        if name[..n] != *unsafe { CLASS.as_wide() } {
            return false;
        }
        next = above(w);
    }
    true
}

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
                ex | WS_EX_NOPARENTNOTIFY | WS_EX_LAYERED,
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
        if ex & WS_EX_LAYERED == WINDOW_EX_STYLE(0) {
            // (Nothing of it shows before this.)
            let _ = unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA) };
        }
        PANES.with(|p| p.borrow_mut().insert(hwnd.0 as isize, Rc::new(on)));
        Some(Pane(hwnd))
    }

    /// A hidden pane that is but a picture (`set_picture`): the mouse
    /// doesn't notice it.
    pub fn picture(parent: HWND) -> Option<Pane> {
        Pane::new(
            parent,
            "",
            WS_EX_LAYERED | WS_EX_TRANSPARENT,
            |_, m, _, _| (m == WM_NCHITTEST).then_some(LRESULT(HTTRANSPARENT as isize)),
        )
    }

    /// `pixel`: blue, green, red and how opaque, the colours already as
    /// strong as that.
    pub fn set_picture(&self, w: i32, h: i32, pixel: impl Fn(i32, i32) -> [u8; 4]) {
        with_picture(w, h, pixel, |dc| look_like(self.0, w, h, dc));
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

    /// A hidden pane one can see through where it draws nothing: it draws
    /// itself (`sheer`) when it is sent `DRAW` (`redraw`). The mouse notices
    /// all of it.
    pub fn sheer(
        parent: HWND,
        name: &str,
        on: impl Fn(HWND, u32, WPARAM, LPARAM) -> Option<LRESULT> + 'static,
    ) -> Option<Pane> {
        Pane::new(parent, name, WS_EX_LAYERED, on)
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

/// What is in `dc` is what `hwnd` looks like from here on.
fn look_like(hwnd: HWND, w: i32, h: i32, dc: HDC) {
    let how = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
        ..Default::default()
    };
    let (size, from) = (SIZE { cx: w, cy: h }, POINT::default());
    let r = unsafe {
        UpdateLayeredWindow(
            hwnd,
            None,
            None,
            Some(&size),
            Some(dc),
            Some(&from),
            COLORREF(0),
            Some(&how),
            ULW_ALPHA,
        )
    };
    if let Err(e) = r {
        crate::dbg_log!("a pane has no picture: {e}");
    }
}

/// A sheer pane is to draw itself. (Windows has no `WM_PAINT` for those.)
pub const DRAW: u32 = WM_APP + 0x51;

pub fn redraw(hwnd: HWND) {
    unsafe {
        SendMessageW(hwnd, DRAW, None, None);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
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

/// A picture of `w`×`h` pixels (`Pane::set_picture` says what they are), in a
/// device context for `f` to take it from.
fn with_picture(w: i32, h: i32, pixel: impl Fn(i32, i32) -> [u8; 4], f: impl FnOnce(HDC)) {
    let all = |all: &mut [[u8; 4]]| {
        for (i, p) in (0..).zip(all) {
            *p = pixel(i % w, i / w);
        }
    };
    with_bits(w, h, all, f);
}

/// Four bytes a pixel, the top row first.
fn picture_of(w: i32, h: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// …all of whose pixels `draw` sets, row by row from the top.
fn with_bits(w: i32, h: i32, draw: impl FnOnce(&mut [[u8; 4]]), f: impl FnOnce(HDC)) {
    if w <= 0 || h <= 0 {
        return; // a minimised window has no inside
    }
    let info = picture_of(w, h);
    unsafe {
        let dc = CreateCompatibleDC(None);
        let mut bits = std::ptr::null_mut();
        if let Ok(map) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            let all = std::slice::from_raw_parts_mut(bits.cast::<[u8; 4]>(), (w * h) as usize);
            draw(all);
            let before = SelectObject(dc, map.into());
            f(dc);
            SelectObject(dc, before);
            let _ = DeleteObject(map.into());
        }
        let _ = DeleteDC(dc);
    }
}

/// Put a picture of `w` by `h` pixels there, which `draw` makes, row by row
/// from the top (blue, green, red, how much of it).
pub fn paint_bits(
    to: HDC,
    (x, y): (i32, i32),
    (w, h): (i32, i32),
    draw: impl FnOnce(&mut [[u8; 4]]),
) {
    with_bits(w, h, draw, |from| {
        let _ = unsafe { BitBlt(to, x, y, w, h, Some(from), 0, 0, SRCCOPY) };
    });
}

/// Fill `r` and say that it is opaque. (What Windows fills itself counts as
/// see-through where that matters.)
pub fn cover(to: HDC, r: RECT, color: COLORREF) {
    let [red, green, blue, _] = color.0.to_le_bytes();
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let one = |to: &mut [[u8; 4]]| to.fill([blue, green, red, 255]);
    with_bits(1, 1, one, |from| {
        let _ = unsafe { StretchBlt(to, r.left, r.top, w, h, Some(from), 0, 0, 1, 1, SRCCOPY) };
    });
}

/// Put such a picture at `x`, `y`, in place of what is there, see-through
/// parts and all.
pub fn blit(to: HDC, x: i32, y: i32, w: i32, h: i32, pixel: impl Fn(i32, i32) -> [u8; 4]) {
    with_picture(w, h, pixel, |from| {
        let _ = unsafe { BitBlt(to, x, y, w, h, Some(from), 0, 0, SRCCOPY) };
    });
}

/// Answer `DRAW`: `draw` gets the whole pane, with nothing on it.
pub fn sheer(hwnd: HWND, draw: impl FnOnce(&mut Sheer)) -> Option<LRESULT> {
    let r = client(hwnd);
    if r.right > 0 && r.bottom > 0 {
        // (Where a pane has nothing at all the mouse goes through it.)
        let mut all = Sheer {
            w: r.right,
            h: r.bottom,
            pixels: vec![[0, 0, 0, 1]; (r.right * r.bottom) as usize],
        };
        draw(&mut all);
        let Sheer { w, h, pixels } = all;
        let copy = |to: &mut [[u8; 4]]| to.copy_from_slice(&pixels);
        with_bits(w, h, copy, |dc| look_like(hwnd, w, h, dc));
    }
    Some(LRESULT(0))
}

/// What a sheer pane draws on. The colours in it are as strong as they are
/// opaque.
pub struct Sheer {
    pub w: i32,
    pub h: i32,
    pixels: Vec<[u8; 4]>,
}

impl Sheer {
    /// Lay `color` over `r`, on each pixel as much of it as `part` says.
    pub fn lay(&mut self, r: RECT, color: COLORREF, part: impl Fn(i32, i32) -> f64) {
        let [red, green, blue, _] = color.0.to_le_bytes();
        for y in r.top.max(0)..r.bottom.min(self.h) {
            for x in r.left.max(0)..r.right.min(self.w) {
                let part = part(x, y).clamp(0.0, 1.0);
                if part > 0.0 {
                    let p = &mut self.pixels[(y * self.w + x) as usize];
                    let new = [blue, green, red, 255];
                    *p = std::array::from_fn(|i| {
                        (f64::from(new[i]) * part + f64::from(p[i]) * (1.0 - part)).round() as u8
                    });
                }
            }
        }
    }

    /// A shape with round ends and soft edges.
    pub fn pill(&mut self, r: RECT, color: COLORREF, part: f64) {
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let shape = round_part(w, h, w.min(h) / 2);
        self.lay(r, color, |x, y| part * shape(x - r.left, y - r.top));
    }

    /// `text` in the middle of `r`, in one line.
    pub fn write(&mut self, r: RECT, font: &Font, color: COLORREF, part: f64, text: &str) {
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let mut ink = Vec::new();
        // White on black: as bright as a pixel is, so much of it is ink.
        let info = picture_of(w, h);
        unsafe {
            let dc = CreateCompatibleDC(None);
            let mut bits = std::ptr::null_mut();
            if let Ok(map) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                let before = SelectObject(dc, map.into());
                SetBkMode(dc, TRANSPARENT);
                let all = RECT {
                    right: w,
                    bottom: h,
                    ..Default::default()
                };
                let how = DT_SINGLELINE | DT_CENTER | DT_VCENTER;
                write(dc, font, rgb(255, 255, 255), text, all, how);
                let _ = GdiFlush();
                let drawn = std::slice::from_raw_parts(bits.cast::<[u8; 4]>(), (w * h) as usize);
                ink.extend(drawn.iter().map(|p| p[1]));
                SelectObject(dc, before);
                let _ = DeleteObject(map.into());
            }
            let _ = DeleteDC(dc);
        }
        self.lay(r, color, |x, y| {
            let at = (y - r.top) * w + x - r.left;
            part * f64::from(ink.get(at as usize).copied().unwrap_or(0)) / 255.0
        });
    }

    /// Only so much of each pixel in `r` is there at all.
    pub fn keep(&mut self, r: RECT, part: impl Fn(i32, i32) -> f64) {
        for y in r.top.max(0)..r.bottom.min(self.h) {
            for x in r.left.max(0)..r.right.min(self.w) {
                let part = part(x, y).clamp(0.0, 1.0);
                let p = &mut self.pixels[(y * self.w + x) as usize];
                *p = p.map(|v| (f64::from(v) * part).round() as u8);
            }
        }
    }
}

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

/// How much of a pixel is in a rectangle of `w` by `h` with round corners.
fn round_part(w: i32, h: i32, radius: i32) -> impl Fn(i32, i32) -> f64 {
    move |x, y| {
        let from = |v: i32, n: i32| {
            let v = f64::from(v) + 0.5;
            (f64::from(radius) - v)
                .max(v - f64::from(n - radius))
                .max(0.0)
        };
        // (How far it is from the edge, in pixels. Outside: below 0.)
        let inside = f64::from(radius) - from(x, w).hypot(from(y, h));
        (inside + 0.5).clamp(0.0, 1.0)
    }
}

/// A filled shape with round ends and soft edges.
pub fn pill(dc: HDC, r: RECT, radius: i32, color: COLORREF) {
    let [red, green, blue, _] = color.0.to_le_bytes();
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let part = round_part(w, h, radius);
    let pixel = |x, y| [blue, green, red, 255].map(|c| (f64::from(c) * part(x, y)).round() as u8);
    with_picture(w, h, pixel, |from| {
        let how = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
            ..Default::default()
        };
        let _ = unsafe { AlphaBlend(dc, r.left, r.top, w, h, from, 0, 0, w, h, how) };
    });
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
                ANTIALIASED_QUALITY, // (as the text beside it: no coloured edges)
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
    // In the colours of the theme, as the menus are.
    let (r, g, b) = super::sheet::panel(style.dark);
    let back = rgb(r, g, b);
    let with = |ink: COLORREF, part| mix(back, ink, part);
    if style.dark {
        let white = rgb(255, 255, 255);
        Look {
            back,
            line: with(white, 0.14),
            text: rgb(242, 240, 246),
            faint: rgb(184, 180, 194),
            hover: with(white, 0.09),
            accent,
            on_accent,
            dark: true,
        }
    } else {
        Look {
            back,
            line: with(rgb(30, 25, 50), 0.14),
            text: rgb(30, 26, 38),
            faint: rgb(84, 79, 97),
            hover: with(rgb(30, 25, 50), 0.06),
            accent,
            on_accent,
            dark: false,
        }
    }
}
