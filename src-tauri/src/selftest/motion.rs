//! `FOXLITE_SELFTEST=motion` (debug builds, Windows): opens, switches and
//! closes tabs while it films its own window, picture by picture as Windows
//! puts them on the screen. Between the page before and the page after no
//! other picture may appear: a white or empty one is what the eye takes for a
//! flash. Logs `CHECK <name>: OK|FAIL (…)`.
//!
//! The window has to be on the screen: it is put above all others meanwhile
//! (without the keyboard). `FOXLITE_FILM=<folder>` keeps the tab bar's
//! pictures, to look at the animations one by one.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::{check, fw};
use crate::{layout, state, tabs};

/// One in this many pixels of the page is compared.
const EVERY: usize = 8;
/// How far a colour may be off (0…255) and still be the same.
const SAME: f32 = 24.0;
/// This much of the page may show something else (a caret, a spinner).
const SOME: f64 = 0.02;

/// The window, smaller than usual: more pictures in a second.
const SIZE: (f64, f64) = (1000.0, 620.0);

/// Dark pages, so a white one between them stands out…
pub(super) const GREEN: &str = "/green";
pub(super) const PLUM: &str = "/plum";
/// …one that says nothing about its background: it is white…
const PLAIN: &str = "/plain";
/// …and one that takes its time.
const SLOW: &str = "/slow";

fn page(path: &str) -> &'static str {
    match path {
        GREEN => "<title>Green</title><body style='background:#0c4a3a;color:#fff'><h1>Green</h1>",
        PLUM => "<title>Plum</title><body style='background:#471b45;color:#fff'><h1>Plum</h1>",
        SLOW => "<title>Slow</title><body style='background:#5a3a10;color:#fff'><h1>Slow</h1>",
        _ => "<title>Plain</title><h1>Plain</h1>",
    }
}

static PORT: AtomicU16 = AtomicU16::new(0);

/// A site on this PC with these pages.
pub(super) fn serve() {
    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else {
        return;
    };
    let port = listener.local_addr().map_or(0, |a| a.port());
    PORT.store(port, Ordering::SeqCst);
    std::thread::spawn(move || {
        for mut conn in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut said = [0u8; 4096];
                let n = conn.read(&mut said).unwrap_or(0);
                let said = String::from_utf8_lossy(&said[..n]).into_owned();
                let path = said.split_whitespace().nth(1).unwrap_or("/");
                if path == SLOW {
                    std::thread::sleep(Duration::from_millis(900));
                }
                let body = page(path);
                let _ = write!(
                    conn,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
}

pub(super) fn address(path: &str) -> tauri::Url {
    let port = PORT.load(Ordering::SeqCst);
    let url = format!("http://127.0.0.1:{port}{path}");
    url.parse().expect("the address parses")
}

struct Picture {
    at: Duration,
    page: Vec<[u8; 3]>,
}

struct Film {
    pictures: Vec<Picture>,
}

/// What comes of an act.
#[derive(Clone, Copy, PartialEq, Eq)]
enum After {
    /// The page that was there.
    Same,
    Another,
    /// Another, late: an empty page may come first.
    Late,
    /// Another, without a background of its own: that is white.
    White,
}
use After::*;

/// The screen where the window is.
struct Camera {
    screen: HDC,
    dc: HDC,
    map: HBITMAP,
    bits: *mut u8,
    at: RECT,
    page: RECT,
    /// So much of the top is kept.
    bar: usize,
}

impl Camera {
    fn new(at: RECT, page: RECT, bar: usize) -> Option<Camera> {
        let (w, h) = (at.right - at.left, at.bottom - at.top);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let mut bits = std::ptr::null_mut();
            let map = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            SelectObject(dc, map.into());
            let bits = bits.cast();
            Some(Camera {
                screen,
                dc,
                map,
                bits,
                at,
                page,
                bar,
            })
        }
    }

    fn width(&self) -> usize {
        (self.at.right - self.at.left) as usize
    }

    /// What is on the screen now.
    fn take(&self) -> &[u8] {
        let (w, h) = (self.width(), (self.at.bottom - self.at.top) as usize);
        unsafe {
            let (from, to) = (Some(self.screen), self.dc);
            let (x, y) = (self.at.left, self.at.top);
            let _ = BitBlt(to, 0, 0, w as i32, h as i32, from, x, y, SRCCOPY);
            let _ = GdiFlush();
            std::slice::from_raw_parts(self.bits, w * h * 4)
        }
    }

    fn page_of(&self, all: &[u8]) -> Vec<[u8; 3]> {
        let w = self.width();
        let (ys, xs) = (
            self.page.top as usize..self.page.bottom as usize,
            self.page.left as usize..self.page.right as usize,
        );
        let mut out = Vec::new();
        for y in ys.step_by(EVERY) {
            for x in xs.clone().step_by(EVERY) {
                let i = (y * w + x) * 4;
                out.push([all[i], all[i + 1], all[i + 2]]);
            }
        }
        out
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.map.into());
            ReleaseDC(None, self.screen);
        }
    }
}

/// How far `c` is from the way between `a` and `b`: a picture that fades
/// from one page to the other is on it.
fn off(c: [u8; 3], a: [u8; 3], b: [u8; 3]) -> f32 {
    let v = |p: [u8; 3]| p.map(f32::from);
    let (c, a, b) = (v(c), v(a), v(b));
    let dot = |p: [f32; 3], q: [f32; 3]| p.iter().zip(q).map(|(p, q)| p * q).sum::<f32>();
    let less = |p: [f32; 3], q: [f32; 3]| [p[0] - q[0], p[1] - q[1], p[2] - q[2]];
    let way = less(b, a);
    let t = (dot(less(c, a), way) / dot(way, way).max(1.0)).clamp(0.0, 1.0);
    let near = [a[0] + way[0] * t, a[1] + way[1] * t, a[2] + way[2] * t];
    let d = less(c, near);
    dot(d, d).sqrt()
}

impl Film {
    /// The most of the page that showed something of neither, and when.
    /// (`empty`: a page of one colour is all right.)
    fn worst(&self, empty: bool) -> (f64, Duration) {
        let (Some(first), Some(last)) = (self.pictures.first(), self.pictures.last()) else {
            return (1.0, Duration::ZERO);
        };
        let mut worst = (0.0, Duration::ZERO);
        for p in &self.pictures {
            if empty && p.page.iter().all(|c| off(*c, p.page[0], p.page[0]) <= SAME) {
                continue;
            }
            let ends = first.page.iter().zip(&last.page);
            let odd = p.page.iter().zip(ends);
            let odd = odd.filter(|(c, (a, b))| off(**c, **a, **b) > SAME).count();
            let part = odd as f64 / p.page.len().max(1) as f64;
            if part > worst.0 {
                worst = (part, p.at);
            }
        }
        worst
    }

    /// When the page after was there (nearly all of it), for good.
    fn done(&self) -> Duration {
        let Some(last) = self.pictures.last() else {
            return Duration::ZERO;
        };
        let differs = |p: &Picture| {
            let n = p.page.iter().zip(&last.page);
            let n = n.filter(|(a, b)| off(**a, **b, **b) > SAME).count();
            n as f64 / p.page.len().max(1) as f64 > SOME
        };
        let until = self.pictures.iter().rposition(differs);
        until
            .and_then(|i| self.pictures.get(i + 1))
            .map_or(Duration::ZERO, |p| p.at)
    }
}

pub(super) fn on_main<T: Send + 'static>(
    app: &AppHandle,
    f: impl FnOnce(&AppHandle) -> T + Send + 'static,
) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    let h = app.clone();
    app.run_on_main_thread(move || {
        let _ = tx.send(f(&h));
    })
    .ok()?;
    rx.recv_timeout(Duration::from_secs(10)).ok()
}

/// Where the window is on the screen, and its page in it (all in pixels).
fn stage(app: &AppHandle) -> Option<(RECT, RECT, f64)> {
    on_main(app, |app| {
        let window = app.get_window(state::MAIN_WINDOW)?;
        let hwnd = window.hwnd().ok()?;
        let scale = window.scale_factor().ok()?;
        let (w, h) = layout::window_size(&window)?;
        let page = {
            let st = state::lock(app);
            layout::geometry(st.layout, st.win(state::MAIN_WINDOW)?, w, h).page
        };
        let (mut seen, mut inside) = (RECT::default(), POINT::default());
        unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&raw mut seen).cast(),
                size_of::<RECT>() as u32,
            )
            .ok()?;
            let _ = ClientToScreen(hwnd, &mut inside);
        }
        let (dx, dy) = (inside.x - seen.left, inside.y - seen.top);
        let px = |v: f64, d: i32| (v * scale).round() as i32 + d;
        let page = RECT {
            left: px(page.x, dx) + 1,
            top: px(page.y, dy) + 1,
            right: px(page.right(), dx) - 1,
            bottom: px(page.bottom(), dy) - 1,
        };
        Some((seen, page, scale))
    })?
}

/// Film `length` of what comes of `act`.
fn film(
    app: &AppHandle,
    name: &str,
    length: Duration,
    act: impl FnOnce(&AppHandle) + Send + 'static,
) -> Option<Film> {
    let (at, page, scale) = stage(app)?;
    let camera = Camera::new(at, page, (92.0 * scale) as usize)?;
    let folder = std::env::var_os("FOXLITE_FILM").map(PathBuf::from);
    let mut bars = Vec::new();
    let mut pictures = Vec::new();
    let keep = camera.width() * camera.bar * 4;
    let mut shoot = |at: Duration| {
        let all = camera.take();
        pictures.push(Picture {
            at,
            page: camera.page_of(all),
        });
        if folder.is_some() {
            bars.push((at, all[..keep.min(all.len())].to_vec()));
        }
    };
    shoot(Duration::ZERO);
    let start = Instant::now();
    let h = app.clone();
    let _ = app.run_on_main_thread(move || act(&h));
    while start.elapsed() < length {
        // (It waits until Windows has put the next picture together.)
        shoot(start.elapsed());
    }
    if let Some(folder) = folder {
        let folder = folder.join(name.replace(' ', "-"));
        let _ = std::fs::create_dir_all(&folder);
        // (…and small ones of the page.)
        let across = ((page.right - page.left) as usize).div_ceil(EVERY);
        for p in &pictures {
            let size = format!("{across}x{}", p.page.len() / across.max(1));
            let file = format!("page-{:04}-{size}.bgr", p.at.as_millis());
            let _ = std::fs::write(folder.join(file), p.page.as_flattened());
        }
        for (at, bar) in bars {
            let file = format!(
                "{:04}-{}x{}.bgra",
                at.as_millis(),
                camera.width(),
                camera.bar
            );
            let _ = std::fs::write(folder.join(file), bar);
        }
    }
    Some(Film { pictures })
}

fn look(
    app: &AppHandle,
    name: &str,
    length: u64,
    after: After,
    act: impl FnOnce(&AppHandle) + Send + 'static,
) {
    // (Let what came before settle.)
    std::thread::sleep(Duration::from_millis(700));
    if !in_view(app) {
        crate::dbg_log!("CHECK {name}: SKIP (another window is in front)");
        return;
    }
    let Some(film) = film(app, name, Duration::from_millis(length), act) else {
        check(&format!("{name}: filmed"), false, "no window");
        return;
    };
    let (odd, at) = film.worst(after == Late);
    let changes = film.done() > Duration::ZERO;
    let last = film.pictures.last().map_or(&[][..], |p| &p.page);
    let white = last.iter().filter(|c| c.iter().all(|v| *v > 250)).count() * 10 > last.len() * 9;
    check(
        &format!("{name}: only the page before and the page after"),
        odd <= SOME && changes == (after != Same) && white == (after == White),
        format!(
            "{:.1} % something else at {} ms; there after {} ms; {} pictures",
            odd * 100.0,
            at.as_millis(),
            film.done().as_millis(),
            film.pictures.len()
        ),
    );
}

/// Above everything, and deaf to whoever sits at the PC: a click meant for
/// something else would be part of the film.
fn on_top(app: &AppHandle, on: bool) {
    let _ = on_main(app, move |app| {
        let window = app.get_window(state::MAIN_WINDOW)?;
        let hwnd: HWND = window.hwnd().ok()?;
        let _ = unsafe { EnableWindow(hwnd, !on) };
        let after = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
        let how = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        unsafe { SetWindowPos(hwnd, Some(after), 0, 0, 0, 0, how) }.ok()
    });
}

/// Is it the window one sees there? (Nothing else on the screen is anybody's
/// business.)
fn in_view(app: &AppHandle) -> bool {
    let Some((at, _, _)) = stage(app) else {
        return false;
    };
    on_main(app, move |app| {
        let hwnd = app.get_window(state::MAIN_WINDOW)?.hwnd().ok()?;
        let (w, h) = (at.right - at.left, at.bottom - at.top);
        // (One that takes no input isn't found.)
        let deaf = unsafe { EnableWindow(hwnd, true) }.as_bool();
        let all = (1..8).all(|n| {
            let (x, y) = (at.left + w * n / 8, at.top + h * n / 8);
            unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) == hwnd }
        });
        let _ = unsafe { EnableWindow(hwnd, !deaf) };
        Some(all)
    })
    .flatten()
    .unwrap_or(false)
}

fn open(app: &AppHandle, path: &str) {
    tabs::open_external(app, address(path));
}

fn select(app: &AppHandle, index: usize) {
    if let Some(t) = fw(app).tabs.get(index) {
        tabs::select_tab(app, t.id);
    }
}

fn close(app: &AppHandle, index: usize) {
    if let Some(t) = fw(app).tabs.get(index) {
        tabs::close_tab(app, t.id);
    }
}

type Act = fn(&AppHandle);

/// What is filmed, for how long (ms), and what comes of it?
const SCENES: &[(&str, u64, After, Act)] = &[
    ("a new tab", 1000, Same, |app| {
        tabs::open_home(app, false);
    }),
    ("a page in a new tab", 1000, Another, |app| open(app, GREEN)),
    ("another one", 1000, Another, |app| open(app, PLUM)),
    ("a page without a background", 1000, White, |app| {
        open(app, PLAIN)
    }),
    ("to a dark page", 600, Another, |app| select(app, 2)),
    ("to another dark page", 600, Another, |app| select(app, 3)),
    ("to a new tab page", 600, Another, |app| select(app, 0)),
    ("back again", 600, Another, |app| select(app, 3)),
    ("a new tab over a page", 1000, Another, |app| {
        tabs::open_home(app, false);
    }),
    ("closing the last tab", 900, White, |app| close(app, 5)),
    ("to the one before", 600, Another, |app| select(app, 2)),
    ("closing a tab in the middle", 900, Another, |app| {
        close(app, 2)
    }),
    ("closing a tab behind", 900, Same, |app| close(app, 1)),
    ("a page in a tab behind", 900, Same, |app| {
        if let Some(t) = fw(app).active_tab() {
            tabs::open_link_from(app, &t.label(), address(PLUM), false);
        }
    }),
    ("a page in the same tab", 1000, Another, |app| {
        tabs::navigate_active(app, address(GREEN));
    }),
    ("a slow page in a new tab", 1900, Late, |app| {
        open(app, SLOW)
    }),
    ("a plain page in a tab behind", 900, Same, |app| {
        if let Some(t) = fw(app).active_tab() {
            tabs::open_link_from(app, &t.label(), address(PLAIN), false);
        }
    }),
    // (WebView2 hasn't painted anything of it yet.)
    ("to it for the first time", 900, White, |app| {
        select(app, fw(app).tabs.len() - 1);
    }),
];

/// …and with many tabs, which share the row and make room for each other.
const CROWDED: &[(&str, u64, After, Act)] = &[
    ("a new tab in a full row", 1000, Another, |app| {
        tabs::open_home(app, false);
    }),
    ("closing one in a full row", 900, Same, |app| close(app, 5)),
    // Faster than they come up.
    ("three new tabs at once", 1200, Same, |app| {
        for _ in 0..3 {
            tabs::open_home(app, false);
        }
    }),
    // (Back to the one in the full row.)
    ("closing all three", 1000, Same, |app| {
        for t in fw(app).tabs.iter().rev().take(3) {
            tabs::close_tab(app, t.id);
        }
    }),
    // (Out of sight for so long that it was told to use less memory.)
    ("to a page not seen for a while", 700, Another, |app| {
        select(app, 0)
    }),
];

pub fn start(app: &AppHandle) {
    let app = app.clone();
    let go = move || {
        serve();
        std::thread::sleep(Duration::from_millis(2500));
        let _ = on_main(&app, |app| {
            let window = app.get_window(state::MAIN_WINDOW)?;
            crate::layout::set_inner_size(&window, SIZE.0, SIZE.1);
            Some(())
        });
        on_top(&app, true);
        std::thread::sleep(Duration::from_millis(600));
        for (name, length, after, act) in SCENES {
            look(&app, name, *length, *after, *act);
        }
        for n in 0..9 {
            let path = if n % 2 == 0 { GREEN } else { PLUM };
            let _ = on_main(&app, move |app| open(app, path));
            std::thread::sleep(Duration::from_millis(350));
        }
        for (name, length, after, act) in CROWDED {
            look(&app, name, *length, *after, *act);
        }
        on_top(&app, false);
        crate::dbg_log!("selftest: motion done");
        let h = app.clone();
        let _ = app.run_on_main_thread(move || h.exit(0));
    };
    let _ = std::thread::Builder::new()
        .name("foxlite-selftest".into())
        .spawn(go);
}
