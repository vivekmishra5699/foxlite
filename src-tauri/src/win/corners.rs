//! Round corners for the pages. WebView2 only has square ones, so they are cut
//! off (`round`), and the window is seen there. Windows can only cut whole
//! pixels. So a small window lies over each
//! corner that has the window's colour where a pixel is but partly the page's:
//! that makes the arc smooth. (Not over a page of Foxlite's own: the window is
//! seen through it, so it has no edge.) They are as round as the window
//! itself. Of the focused pane of a split they also draw the bends of its
//! ring. Main thread.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use tauri::Webview;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    ExtCreateRegion, GetWindowRgnBox, SetWindowRgn, COMPLEXREGION, RDH_RECTANGLES, RGNDATAHEADER,
};

use super::pane::{self, Pane};
use super::scale_of;
use crate::layout::Rect;
use crate::panes::RING_OUT;

/// Logical pixels.
pub const RADIUS: f64 = super::frame::ROUND;
/// How wide the ring's line is.
pub const RING_LINE: f64 = 1.5;

/// What a corner looks like: how long it is, how far the page is from its
/// edges, the scale (in thousandths), the window's colour there (`None`: the
/// window is seen through the page) and that of the ring.
#[derive(Clone, Copy, PartialEq)]
struct Look {
    side: i32,
    out: i32,
    scale: i32,
    window: Option<(u8, u8, u8)>,
    ring: Option<(u8, u8, u8)>,
}

struct Page {
    /// The tab it is of, unless it is another thing.
    tab: Option<String>,
    corners: Vec<Pane>,
    /// What each of them shows.
    looks: [Option<Look>; 4],
    at: RECT,
    ring: bool,
    /// What they are below, if not above everything (the chrome).
    under: Option<HWND>,
}

struct Window {
    hwnd: HWND,
    pages: Vec<Page>,
}

thread_local! {
    static WINDOWS: RefCell<HashMap<String, Window>> = RefCell::new(HashMap::new());
}

/// Where something is on the screen, for `layout` too. Its edges are rounded,
/// not its size: so the gaps around it are as wide as they should be, and
/// what lies along it (corners, ring, divider) meets it to the pixel.
pub fn pixels(r: Rect, scale: f64) -> RECT {
    // (Half a pixel is the same way up after an addition or two.)
    let px = |v: f64| (v * scale + 1e-6).round() as i32;
    RECT {
        left: px(r.x),
        top: px(r.y),
        right: px(r.right()),
        bottom: px(r.bottom()),
    }
}

/// How far the ring is from the page.
pub fn ring_out(scale: f64) -> i32 {
    (RING_OUT * scale).round() as i32
}

/// After a layout pass (the state is locked: nothing here may ask for it).
/// `pages`: what is on the screen, where, and whether it has the ring.
pub fn sync(chrome: &Webview, win: &str, pages: Vec<(Option<String>, Rect, bool)>) {
    let Some(v) = super::of(chrome) else { return };
    let (chrome, window) = (v.container(), super::top_window(&v));
    let mut mine = WINDOWS
        .with(|w| w.borrow_mut().remove(win))
        .unwrap_or(Window {
            hwnd: window,
            pages: Vec::new(),
        });
    let scale = scale_of(window);
    mine.pages.truncate(pages.len());
    while mine.pages.len() < pages.len() {
        let corners = (0..4).filter_map(|_| Pane::picture(window)).collect();
        mine.pages.push(Page {
            tab: None,
            corners,
            looks: [None; 4],
            at: RECT::default(),
            ring: false,
            under: None,
        });
    }
    let under = pane::floats(chrome).then_some(chrome);
    for (page, (tab, r, ring)) in mine.pages.iter_mut().zip(pages) {
        page.tab = tab;
        page.at = pixels(r, scale);
        page.ring = ring;
        page.under = under;
        page.show(window, scale);
    }
    WINDOWS.with(|w| w.borrow_mut().insert(win.to_string(), mine));
}

impl Page {
    fn show(&mut self, window: HWND, scale: f64) {
        let tab = self.tab.as_deref().and_then(super::view);
        let clear = tab.is_some_and(|v| super::handover::is_clear(&v));
        let accent = pane::look().accent.0;
        let out = if self.ring { ring_out(scale) } else { 0 };
        let look = Look {
            side: (RADIUS * scale).ceil() as i32 + out,
            out,
            scale: (scale * 1000.0) as i32,
            window: None,
            ring: self
                .ring
                .then_some((accent as u8, (accent >> 8) as u8, (accent >> 16) as u8)),
        };
        let (r, n) = (self.at, look.side);
        let small = r.right - r.left < 2 * n || r.bottom - r.top < 2 * n;
        let nothing = clear && !self.ring;
        let sheet = super::frame::sheet(window);
        for (i, corner) in self.corners.iter().enumerate() {
            if small || nothing {
                corner.hide();
                continue;
            }
            let (right, low) = (i % 2 == 1, i >= 2);
            let left = if right {
                r.right + out - n
            } else {
                r.left - out
            };
            let top = if low { r.bottom + out - n } else { r.top - out };
            let at = RECT {
                left,
                top,
                right: left + n,
                bottom: top + n,
            };
            // (The window isn't of one colour, and has another there once it is
            // as wide as that.)
            let look = Look {
                window: (!clear).then(|| sheet.at(left + n / 2, top + n / 2)),
                ..look
            };
            if self.looks[i].replace(look) != Some(look) {
                let parts = look.parts();
                corner.set_picture(n, n, |x, y| {
                    let x = if right { n - 1 - x } else { x };
                    let y = if low { n - 1 - y } else { y };
                    look.pixel(parts[(y * n + x) as usize])
                });
            }
            corner.show(at, self.under);
        }
    }
}

impl Look {
    /// How much of every pixel of the top left corner is outside the arc, and
    /// how much of it on the ring, row by row. (Worked out once: a window
    /// that is being moved needs them each time.)
    fn parts(&self) -> Rc<Vec<(f64, f64)>> {
        type Known = HashMap<(i32, i32, i32, bool), Rc<Vec<(f64, f64)>>>;
        thread_local! {
            static KNOWN: RefCell<Known> = RefCell::new(HashMap::new());
        }
        let n = self.side;
        let what = (n, self.out, self.scale, self.ring.is_some());
        let new = || Rc::new((0..n * n).map(|i| self.part(i % n, i / n)).collect());
        KNOWN.with(|k| k.borrow_mut().entry(what).or_insert_with(new).clone())
    }

    fn part(&self, x: i32, y: i32) -> (f64, f64) {
        const PARTS: i32 = 6;
        let scale = f64::from(self.scale) / 1000.0;
        let radius = RADIUS * scale;
        let middle = f64::from(self.out) + radius;
        // The ring is at the outer edge of its band, as its straight lines are.
        let line = (RING_LINE * scale).round().max(1.0);
        let (from, to) = (middle - line, middle);
        let (mut outside, mut ring) = (0, 0);
        for i in 0..PARTS * PARTS {
            let part = |n: i32| (f64::from(n) + 0.5) / f64::from(PARTS);
            let dx = (middle - f64::from(x) - part(i % PARTS)).max(0.0);
            let dy = (middle - f64::from(y) - part(i / PARTS)).max(0.0);
            let d = dx.hypot(dy);
            if self.ring.is_some() && (from..to).contains(&d) {
                ring += 1;
            } else if d > radius {
                outside += 1;
            }
        }
        let all = f64::from(PARTS * PARTS);
        (f64::from(outside) / all, f64::from(ring) / all)
    }

    /// The colour of a pixel, and how much of it: `o` of it is outside the
    /// arc, `on` of it on the ring, and the page has the rest. One without
    /// any page in it has been cut off: the window is seen there.
    fn pixel(&self, (o, on): (f64, f64)) -> [u8; 4] {
        let o = match self.window {
            Some(_) if has_page((o, on)) => o,
            _ => 0.0,
        };
        let a = self.window.unwrap_or_default();
        let b = self.ring.unwrap_or_default();
        let mixed = |a: u8, b: u8| (f64::from(a) * o + f64::from(b) * on).round() as u8;
        let alpha = ((o + on) * 255.0).round() as u8;
        [mixed(a.2, b.2), mixed(a.1, b.1), mixed(a.0, b.0), alpha]
    }
}

/// Is there any page in a pixel with these `Look::parts`?
fn has_page((outside, ring): (f64, f64)) -> bool {
    outside + ring < 1.0 - 1e-6
}

/// Which corners of a window are round.
#[derive(Clone, Copy, PartialEq)]
pub enum Ends {
    All,
    Upper,
    Lower,
}

/// `view` is about to be shown at `r`: with round corners, or (a page that
/// reaches the edges of the window) without.
pub fn round_page(view: &Webview, r: Rect, on: bool) {
    if let Some(v) = super::of(view) {
        let hwnd = v.container();
        let r = pixels(r, scale_of(hwnd));
        round(hwnd, (r.right - r.left, r.bottom - r.top), on, Ends::All);
    }
}

/// Cut the corners off `hwnd`, which has a page (or part of one) in it and is
/// of this size, or about to be. `on`: or give it back those it had.
pub fn round(hwnd: HWND, (w, h): (i32, i32), on: bool, ends: Ends) {
    let look = Look {
        side: (RADIUS * scale_of(hwnd)).ceil() as i32,
        out: 0,
        scale: (scale_of(hwnd) * 1000.0) as i32,
        window: None,
        ring: None,
    };
    let mut is = RECT::default();
    let cut = unsafe { GetWindowRgnBox(hwnd, &mut is) } == COMPLEXREGION;
    let n = look.side;
    if !on || w < 2 * n || h < 2 * n {
        if cut {
            unsafe { SetWindowRgn(hwnd, None, false) };
        }
        return;
    }
    if cut && (is.right, is.bottom) == (w, h) {
        return;
    }
    let parts = look.parts();
    // How many pixels of a row aren't the page's, from the edge.
    let gone = |y: i32| {
        let row = &parts[(y * n) as usize..((y + 1) * n) as usize];
        row.iter().take_while(|p| !has_page(**p)).count() as i32
    };
    let row = |top: i32, bottom: i32, gone: i32| RECT {
        left: gone,
        top,
        right: w - gone,
        bottom,
    };
    let (upper, lower) = (ends != Ends::Lower, ends != Ends::Upper);
    let mut rows = Vec::with_capacity(2 * n as usize + 1);
    rows.extend((0..n).map(|y| row(y, y + 1, if upper { gone(y) } else { 0 })));
    rows.push(row(n, h - n, 0));
    let low = (0..n).rev();
    rows.extend(low.map(|y| row(h - 1 - y, h - y, if lower { gone(y) } else { 0 })));
    unsafe {
        if let Some(region) = region(&rows, row(0, h, 0)) {
            SetWindowRgn(hwnd, Some(region), false);
        }
    }
}

/// `rows`, all of them in `whole`, as Windows wants to have it.
unsafe fn region(rows: &[RECT], whole: RECT) -> Option<windows::Win32::Graphics::Gdi::HRGN> {
    let head = RGNDATAHEADER {
        dwSize: size_of::<RGNDATAHEADER>() as u32,
        iType: RDH_RECTANGLES,
        nCount: rows.len() as u32,
        nRgnSize: size_of_val(rows) as u32,
        rcBound: whole,
    };
    // (Both are made of numbers of four bytes.)
    let words = |from: *const u32, bytes: usize| std::slice::from_raw_parts(from, bytes / 4);
    let mut all = words(std::ptr::from_ref(&head).cast(), size_of_val(&head)).to_vec();
    all.extend(words(rows.as_ptr().cast(), size_of_val(rows)));
    let made = ExtCreateRegion(None, size_of_val(&all[..]) as u32, all.as_ptr().cast());
    (!made.is_invalid()).then_some(made)
}

/// The colours changed.
pub fn repaint() {
    WINDOWS.with(|w| w.borrow_mut().values_mut().for_each(Window::repaint));
}

impl Window {
    fn repaint(&mut self) {
        let scale = scale_of(self.hwnd);
        for page in &mut self.pages {
            page.show(self.hwnd, scale);
        }
    }
}

/// The window is closing.
pub fn forget(win: &str) {
    drop(WINDOWS.with(|w| w.borrow_mut().remove(win)));
}

/// Foxlite quits.
pub(super) fn leave() {
    drop(WINDOWS.with(|w| std::mem::take(&mut *w.borrow_mut())));
}

/// Self-tests: how many corners are on the screen.
#[cfg(debug_assertions)]
pub fn shown(win: &str) -> usize {
    WINDOWS.with(|w| {
        let w = w.borrow();
        let pages = w.get(win).map(|w| w.pages.iter());
        let all = pages.into_iter().flatten().flat_map(|p| &p.corners);
        all.filter(|c| c.visible()).count()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (As `Page::show` has it, at 125 %.)
    fn look(ring: bool) -> Look {
        let out = if ring { 3 } else { 0 };
        Look {
            side: (RADIUS * 1.25).ceil() as i32 + out,
            out,
            scale: 1250,
            window: Some((10, 20, 30)),
            ring: ring.then_some((250, 128, 60)),
        }
    }

    #[test]
    fn gaps_are_the_same_on_all_sides() {
        // At every scale Windows offers, whatever the window's size.
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            for px in [1201, 1467, 1536, 1920] {
                let w = f64::from(px) / scale;
                let at = pixels(Rect::new(8.0, 76.0, w - 16.0, 300.0), scale);
                assert_eq!(at.left, px - at.right, "{scale} {px}");
                // Two panes: what is between them doesn't depend on which.
                let half = (w - 24.0) / 2.0;
                let (l, r) = (
                    pixels(Rect::new(8.0, 0.0, half, 9.0), scale),
                    pixels(Rect::new(16.0 + half, 0.0, half, 9.0), scale),
                );
                assert!((r.left - l.right - at.left).abs() <= 1);
                assert_eq!(r.right, at.right);
            }
        }
    }

    #[test]
    fn a_corner_covers_only_the_edge_of_the_arc() {
        let l = look(false);
        // The page is cut off outside it.
        assert_eq!(l.pixel(l.part(0, 0)), [0; 4]);
        assert!(!has_page(l.part(0, 0)) && has_page(l.part(l.side - 1, 0)));
        // The arc meets the edges at the far ends; the page shows inside it.
        let end = l.side - 1;
        assert!(l.pixel(l.part(end, 0))[3] < 40 && l.pixel(l.part(0, end))[3] < 40);
        assert_eq!(l.pixel(l.part(end, end)), [0, 0, 0, 0]);
        // The same both ways, and soft where it bends.
        let half = (0..l.side).filter(|x| (1..255).contains(&l.pixel(l.part(*x, 1))[3]));
        assert!(half.count() >= 1);
        for (x, y) in [(1, 4), (2, 7), (0, 5)] {
            assert_eq!(l.pixel(l.part(x, y)), l.pixel(l.part(y, x)));
        }
    }

    #[test]
    fn the_ring_bends_round_the_corner() {
        let l = look(true);
        // On the straight ends its line is at the edge, then the gap.
        let end = l.side - 1;
        assert_eq!(l.pixel(l.part(end, 0))[3], 255);
        assert_eq!(l.pixel(l.part(end, 0))[2], 250);
        assert_eq!(l.pixel(l.part(end, 2)), [0; 4]);
        assert!(l.pixel(l.part(end, 5))[3] == 0);
    }
}
