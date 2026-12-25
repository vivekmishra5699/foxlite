//! How the page area is divided among the tab webviews on screen: one tab,
//! or the two panes of a split view with the divider between them. The page
//! area itself — whatever rectangle the chrome leaves, in any layout — is
//! `layout::Geometry::page` (layout.rs); everything here starts from it.
//! Pure and unit-tested; `layout::apply_win` puts the webviews where this
//! says, and `native_split` the divider and the focused pane's ring.
//!
//! The panes are split by a `GAP`-wide divider — the same gap that frames
//! the page — so a split looks like two of the usual page cards. The divider
//! is that gap; the ring hugs the focused pane inside the gap round it.

use crate::layout::{Rect, GAP};
use crate::state::WinState;
use crate::strip::{clamp_ratio, DEFAULT_RATIO};

/// Narrowest a split pane gets while the window has room for two of them
/// (logical px). A narrower window splits evenly.
pub const MIN_PANE: f64 = 240.0;

/// How far the focus ring sits out from the focused pane (logical px). It
/// is drawn inside this band, in the gap, so it never covers the page.
pub const RING_OUT: f64 = 2.0;

/// The panes of a split view in page area `page`, for `ratio` (the left
/// pane's share): (left pane, divider, right pane). The panes share the
/// page area minus the divider; each is at least `MIN_PANE` wide (or half
/// the room, in a window too narrow for two). Whole pixels, so neither the
/// pages nor the divider sit on a half pixel.
pub fn split_frames(page: Rect, ratio: f64) -> (Rect, Rect, Rect) {
    let room = (page.w - GAP).max(0.0);
    let min = MIN_PANE.min(room / 2.0);
    let left_w = (room * clamp_ratio(ratio)).clamp(min, room - min).round();
    let right_w = (room - left_w).max(0.0);
    let left = Rect::new(page.x, page.y, left_w, page.h);
    let divider = Rect::new(page.x + left_w, page.y, GAP.min(page.w), page.h);
    let right = Rect::new(page.x + left_w + GAP, page.y, right_w, page.h);
    (left, divider, right)
}

/// The ratio that puts the divider's centre at window x `x` — the inverse
/// of `split_frames`, kept to the same limits.
pub fn ratio_at(page: Rect, x: f64) -> f64 {
    let room = page.w - GAP;
    if room <= 0.0 {
        return DEFAULT_RATIO;
    }
    let min = MIN_PANE.min(room / 2.0);
    let left_w = (x - page.x - GAP / 2.0).clamp(min, room - min);
    clamp_ratio(left_w / room)
}

/// What goes where in a window's page area.
#[derive(Clone, Debug, PartialEq)]
pub struct Panes {
    /// The tabs on screen and their frames, left to right.
    pub tabs: Vec<(usize, Rect)>,
    /// The divider, while a split is on screen.
    pub divider: Option<Rect>,
    /// The focus ring's frame (the focused pane, `RING_OUT` larger), while
    /// a split is on screen.
    pub ring: Option<Rect>,
}

/// Divide `page` among `win`'s visible tabs. (A web app's window never
/// splits.)
pub fn panes(win: &WinState, page: Rect) -> Panes {
    match win.shown_split().filter(|_| !win.app_mode) {
        Some(s) => {
            let (l, d, r) = split_frames(page, s.ratio);
            let focused = if win.active_tab().is_some_and(|t| t.id == s.right) {
                r
            } else {
                l
            };
            Panes {
                tabs: vec![(s.left, l), (s.right, r)],
                divider: Some(d),
                ring: Some(Rect::new(
                    focused.x - RING_OUT,
                    focused.y - RING_OUT,
                    focused.w + 2.0 * RING_OUT,
                    focused.h + 2.0 * RING_OUT,
                )),
            }
        }
        None => Panes {
            tabs: win
                .active_tab()
                .map(|t| vec![(t.id, page)])
                .unwrap_or_default(),
            divider: None,
            ring: None,
        },
    }
}

/// The frame tab `id` should have: its pane while on screen in a split, the
/// whole page area otherwise (where it shows when selected).
pub fn tab_frame(win: &WinState, page: Rect, id: usize) -> Rect {
    panes(win, page)
        .tabs
        .into_iter()
        .find(|(t, _)| *t == id)
        .map_or(page, |(_, r)| r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{geometry, Layout, Prefs};
    use crate::state::Tab;

    fn win(n: usize) -> WinState {
        let mut w = WinState {
            chrome_height: 72.0,
            ..Default::default()
        };
        for id in 0..n {
            w.tabs.push(Tab::for_test(id));
        }
        w
    }

    fn prefs(layout: Layout) -> Prefs {
        Prefs {
            layout,
            ..Default::default()
        }
    }

    fn inside(a: Rect, b: Rect) -> bool {
        a.x >= b.x - 1e-9
            && a.y >= b.y - 1e-9
            && a.right() <= b.right() + 1e-9
            && a.bottom() <= b.bottom() + 1e-9
    }

    fn disjoint(a: Rect, b: Rect) -> bool {
        a.right() <= b.x + 1e-9 || b.right() <= a.x + 1e-9
    }

    /// Both panes and the divider exactly tile the page area.
    #[track_caller]
    fn tiles(page: Rect, (l, d, r): (Rect, Rect, Rect)) {
        assert_eq!((l.x, l.y, l.h), (page.x, page.y, page.h));
        assert_eq!((d.x, d.w), (l.right(), GAP.min(page.w)));
        assert_eq!(r.x, d.right());
        assert!((r.right() - page.right()).abs() < 1e-9 || page.w < GAP);
        assert!(disjoint(l, r) && disjoint(l, d) && disjoint(d, r));
        assert_eq!(l.w.fract(), 0.0, "whole pixels");
    }

    #[test]
    fn splits_the_page_area_of_every_layout() {
        let mut w = win(3);
        w.split_with(0, 1);
        for layout in [
            Layout::Standard,
            Layout::Compact,
            Layout::Sidebar,
            Layout::Zen,
        ] {
            let page = geometry(prefs(layout), &w, 1440.0, 900.0).page;
            let p = panes(&w, page);
            assert_eq!(p.tabs.len(), 2, "{layout:?}");
            let (l, r) = (p.tabs[0].1, p.tabs[1].1);
            tiles(page, split_frames(page, 0.5));
            assert!(inside(l, page) && inside(r, page));
            assert!((l.w - r.w).abs() <= 1.0, "50/50");
            assert_eq!(p.divider.unwrap().w, GAP, "the frame's own gap");
        }
        // Tabs down the left: the panes start right of the sidebar.
        let page = geometry(prefs(Layout::Sidebar), &w, 1440.0, 900.0).page;
        let p = panes(&w, page);
        assert!(p.tabs[0].1.x >= crate::layout::SIDEBAR_WIDTH);
        // The strip: the panes start below it.
        let page = geometry(prefs(Layout::Standard), &w, 1440.0, 900.0).page;
        assert!(panes(&w, page).tabs[0].1.y >= 72.0);
    }

    #[test]
    fn ratio_limits_and_min_pane() {
        let page = Rect::new(8.0, 80.0, 1400.0, 800.0);
        let room = page.w - GAP;
        // At the limits: never narrower than MIN_PANE.
        for r in [
            0.0,
            crate::strip::MIN_RATIO,
            0.5,
            crate::strip::MAX_RATIO,
            1.0,
            f64::NAN,
        ] {
            let (l, d, rt) = split_frames(page, r);
            tiles(page, (l, d, rt));
            assert!(
                l.w >= MIN_PANE && rt.w >= MIN_PANE,
                "ratio {r}: {} / {}",
                l.w,
                rt.w
            );
            assert!((l.w + rt.w - room).abs() < 1e-9);
        }
        let (l, _, _) = split_frames(page, 0.3);
        assert_eq!(l.w, (room * 0.3).round());
        // Dragging: the divider follows the pointer, inside the limits.
        let x = page.x + 500.0 + GAP / 2.0;
        assert!((ratio_at(page, x) - 500.0 / room).abs() < 1e-9);
        let (l, _, _) = split_frames(page, ratio_at(page, x));
        assert_eq!(l.w, 500.0);
        assert_eq!(split_frames(page, ratio_at(page, -1e6)).0.w, MIN_PANE);
        assert_eq!(split_frames(page, ratio_at(page, 1e6)).2.w, MIN_PANE);
    }

    #[test]
    fn resizing_keeps_the_ratio() {
        let mut w = win(2);
        w.split_with(0, 1);
        w.set_split_ratio(0, 0.3);
        for width in [900.0, 1440.0, 2560.0] {
            let page = geometry(prefs(Layout::Standard), &w, width, 800.0).page;
            let p = panes(&w, page);
            let share = p.tabs[0].1.w / (page.w - GAP);
            assert!(
                (share - 0.3).abs() < 0.01 || p.tabs[0].1.w == MIN_PANE,
                "{width}: {share}"
            );
        }
    }

    #[test]
    fn tiny_windows_split_evenly_and_never_go_negative() {
        for (pw, expect) in [
            (400.0, 196.0),
            (100.0, 46.0),
            (9.0, 0.5),
            (8.0, 0.0),
            (0.0, 0.0),
        ] {
            let page = Rect::new(8.0, 8.0, pw, 300.0);
            for r in [0.1, 0.5, 0.9] {
                let (l, d, rt) = split_frames(page, r);
                assert!(l.w >= 0.0 && rt.w >= 0.0 && d.w >= 0.0);
                assert!((l.w - rt.w).abs() <= 1.0, "{pw}@{r}: {} / {}", l.w, rt.w);
                assert!((l.w - expect).abs() <= 0.5, "{pw}@{r}: {}", l.w);
            }
            assert!(ratio_at(page, 50.0).is_finite());
        }
    }

    #[test]
    fn only_the_shown_pair_gets_panes_and_the_ring_marks_focus() {
        let mut w = win(4);
        w.split_with(0, 1);
        w.split_with(2, 3);
        let page = Rect::new(8.0, 80.0, 1000.0, 700.0);
        w.activate(3);
        let p = panes(&w, page);
        assert_eq!(p.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), [2, 3]);
        let right = p.tabs[1].1;
        let ring = p.ring.unwrap();
        assert_eq!(
            (ring.x, ring.w),
            (right.x - RING_OUT, right.w + 2.0 * RING_OUT)
        );
        // The ring stays in the gaps: clear of the other pane.
        assert!(disjoint(ring, p.tabs[0].1));
        // Focus moves: so does the ring.
        w.activate(2);
        let p = panes(&w, page);
        assert_eq!(p.ring.unwrap().x, p.tabs[0].1.x - RING_OUT);
        // A tab alone: the whole page, no divider, no ring.
        let mut solo = win(2);
        solo.activate(1);
        let p = panes(&solo, page);
        assert_eq!(p.tabs, vec![(1, page)]);
        assert!(p.divider.is_none() && p.ring.is_none());
        // Where a background tab is built: the whole page; a pane: its pane.
        assert_eq!(tab_frame(&w, page, 0), page);
        assert_eq!(tab_frame(&w, page, 3), panes(&w, page).tabs[1].1);
        // A web app's window never splits.
        w.app_mode = true;
        assert_eq!(panes(&w, page).tabs.len(), 1);
    }

    /// A docked Web Inspector lives in its tab's own container, which layout
    /// puts on exactly the pane's frame (`native::inspector_dock_follow`
    /// after every frame change): WebKit then splits that container between
    /// page and inspector. So with or without an inspector open, each pane's
    /// container — the only space either can use — stays inside its pane,
    /// clear of the other pane and of the divider.
    #[test]
    fn inspector_containers_stay_in_their_pane() {
        let mut w = win(2);
        w.split_with(0, 1);
        for layout in [Layout::Standard, Layout::Sidebar] {
            let page = geometry(prefs(layout), &w, 1200.0, 800.0).page;
            let p = panes(&w, page);
            let containers: Vec<Rect> = p.tabs.iter().map(|(_, r)| *r).collect();
            let d = p.divider.unwrap();
            for c in &containers {
                assert!(inside(*c, page));
                assert!(disjoint(*c, d));
            }
            assert!(disjoint(containers[0], containers[1]));
            // A bottom-docked inspector of 300px in the left pane: the left
            // page shrinks inside its own container only.
            let docked = Rect::new(
                containers[0].x,
                containers[0].y,
                containers[0].w,
                containers[0].h - 300.0,
            );
            assert!(inside(docked, containers[0]) && disjoint(docked, containers[1]));
        }
    }
}
