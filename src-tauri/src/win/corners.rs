//! Round corners for the pages. WebView2 only has square ones, so a small
//! window lies over each: in the window's colour outside the arc, with
//! nothing inside it. They are as round as the window itself. Of the focused
//! pane of a split they also draw the bends of its ring. Main thread.

use std::cell::RefCell;
use std::collections::HashMap;

use tauri::Webview;
use windows::Win32::Foundation::{HWND, RECT};

use super::pane::{self, Pane};
use super::scale_of;
use crate::layout::Rect;
use crate::panes::RING_OUT;

/// Logical pixels.
pub const RADIUS: f64 = super::frame::ROUND;
/// How wide the ring's line is.
pub const RING_LINE: f64 = 1.5;

/// What a corner looks like: how long it is, how far the page is from its
/// edges, the scale (in thousandths), the colours outside and of the ring.
#[derive(Clone, Copy, PartialEq)]
struct Look {
    side: i32,
    out: i32,
    scale: i32,
    outside: (u8, u8, u8),
    ring: Option<(u8, u8, u8)>,
}

struct Page {
    corners: Vec<Pane>,
    look: Option<Look>,
    at: RECT,
    ring: bool,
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
/// `pages`: what is on the screen, and whether it has the ring.
pub fn sync(chrome: &Webview, win: &str, pages: &[(Rect, bool)]) {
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
            corners,
            look: None,
            at: RECT::default(),
            ring: false,
        });
    }
    let under = pane::floats(chrome).then_some(chrome);
    for (page, (r, ring)) in mine.pages.iter_mut().zip(pages) {
        page.at = pixels(*r, scale);
        page.ring = *ring;
        page.show(scale, under);
    }
    WINDOWS.with(|w| w.borrow_mut().insert(win.to_string(), mine));
}

impl Page {
    fn show(&mut self, scale: f64, under: Option<HWND>) {
        let dark = super::split::style().dark;
        let c = crate::tabs::frame_color(dark);
        let accent = pane::look().accent.0;
        let out = if self.ring { ring_out(scale) } else { 0 };
        let look = Look {
            side: (RADIUS * scale).ceil() as i32 + out,
            out,
            scale: (scale * 1000.0) as i32,
            outside: (c.0, c.1, c.2),
            ring: self
                .ring
                .then_some((accent as u8, (accent >> 8) as u8, (accent >> 16) as u8)),
        };
        let fresh = self.look != Some(look);
        self.look = Some(look);
        let (r, n) = (self.at, look.side);
        let small = r.right - r.left < 2 * n || r.bottom - r.top < 2 * n;
        for (i, corner) in self.corners.iter().enumerate() {
            if small {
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
            if fresh {
                corner.set_picture(n, n, |x, y| {
                    let x = if right { n - 1 - x } else { x };
                    let y = if low { n - 1 - y } else { y };
                    look.pixel(x, y)
                });
            }
            corner.show(at, under);
        }
    }
}

impl Look {
    /// The colour of a pixel of the top left corner, and how much of it.
    fn pixel(&self, x: i32, y: i32) -> [u8; 4] {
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
        let (o, on) = (f64::from(outside) / all, f64::from(ring) / all);
        let (a, b) = (self.outside, self.ring.unwrap_or_default());
        let mixed = |a: u8, b: u8| (f64::from(a) * o + f64::from(b) * on).round() as u8;
        let alpha = ((o + on) * 255.0).round() as u8;
        [mixed(a.2, b.2), mixed(a.1, b.1), mixed(a.0, b.0), alpha]
    }
}

/// The colours changed.
pub fn repaint() {
    WINDOWS.with(|w| {
        for w in w.borrow_mut().values_mut() {
            let scale = scale_of(w.hwnd);
            for page in &mut w.pages {
                page.repaint(scale);
            }
        }
    });
}

impl Page {
    /// …where it is already.
    fn repaint(&mut self, scale: f64) {
        let first = self.corners.first().filter(|c| c.visible());
        let above = first.and_then(|c| pane::above(c.hwnd()));
        self.show(scale, above);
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
            outside: (10, 20, 30),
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
    fn a_corner_covers_only_what_is_outside_the_arc() {
        let l = look(false);
        assert_eq!(l.pixel(0, 0), [30, 20, 10, 255]);
        // The arc meets the edges at the far ends; the page shows inside it.
        let end = l.side - 1;
        assert!(l.pixel(end, 0)[3] < 40 && l.pixel(0, end)[3] < 40);
        assert_eq!(l.pixel(end, end), [0, 0, 0, 0]);
        // The same both ways, and soft where it bends.
        let half = (0..l.side).filter(|x| (1..255).contains(&l.pixel(*x, 1)[3]));
        assert!(half.count() >= 1);
        for (x, y) in [(1, 4), (2, 7), (0, 5)] {
            assert_eq!(l.pixel(x, y), l.pixel(y, x));
        }
    }

    #[test]
    fn the_ring_bends_round_the_corner() {
        let l = look(true);
        // On the straight ends its line is at the edge, then the gap.
        let end = l.side - 1;
        assert_eq!(l.pixel(end, 0)[3], 255);
        assert_eq!(l.pixel(end, 0)[2], 250);
        assert_eq!(l.pixel(end, 2), [30, 20, 10, 255]);
        assert!(l.pixel(end, 5)[3] == 0);
    }
}
