//! `FOXLITE_SELFTEST=tabs2` (debug builds): split view and tab groups on the
//! real engine. Logs `CHECK <name>: OK|FAIL (…)`. Run with a scratch HOME
//! (`HOME=<s> CFFIXED_USER_HOME=<s>`); it opens a few example.com /
//! example.org tabs and a second window, and quits by itself.
//!
//! What it covers: pairing two tabs and the frames of both panes (and of the
//! native divider / focus ring) against `panes.rs`; a pane taking the focus
//! through the first-responder hook (the address bar follows); dragging and
//! double-clicking the divider; swapping; per-pane navigation; the memory
//! saver leaving both panes alone; closing a pane; the strip in the chrome
//! (joined chip, group chip, folded tabs); groups — new tab from a grouped
//! opener joins it, collapsing around the active tab, the session, moving a
//! group to a new window, reopening a closed tab into its group. On Windows
//! also: less memory for tabs nobody sees, and tabs that stand still.
//!
//! Things a scripted run can't do: real mouse drags on the divider (the
//! divider's own mouse handlers are AppKit; `native_split::simulate` calls
//! the same hooks), and a click in a page (`set_focus` stands in — it goes
//! through the same `becomeFirstResponder`).

use std::sync::Mutex;

use tauri::{AppHandle, Manager};

use super::{check, fw, Step};
use crate::layout::{self, Rect};
use crate::{groups, native_split, panes, split, state, store, tabs};

/// Ids the steps hand each other.
static IDS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

fn ids() -> Vec<usize> {
    IDS.lock().unwrap().clone()
}

fn set_ids(v: Vec<usize>) {
    *IDS.lock().unwrap() = v;
}

/// The focused window's page area right now.
fn page(app: &AppHandle) -> Option<Rect> {
    let label = state::lock(app).focused_label()?;
    let window = app.get_window(&label)?;
    let (w, h) = layout::window_size(&window)?;
    let st = state::lock(app);
    Some(layout::geometry(st.layout, st.win(&label)?, w, h).page)
}

/// A tab webview's frame (logical px), if it has one.
fn frame_of(app: &AppHandle, id: usize) -> Option<Rect> {
    let v = app.get_webview(&state::label_for(id))?;
    let scale = v.window().scale_factor().ok()?;
    let (p, s) = (v.position().ok()?, v.size().ok()?);
    Some(Rect::new(
        p.x as f64 / scale,
        p.y as f64 / scale,
        s.width as f64 / scale,
        s.height as f64 / scale,
    ))
}

fn near(a: Rect, b: Rect) -> bool {
    (a.x - b.x).abs() < 1.5
        && (a.y - b.y).abs() < 1.5
        && (a.w - b.w).abs() < 1.5
        && (a.h - b.h).abs() < 1.5
}

/// Run `js` in the focused window's chrome and check its (JSON) result.
fn probe(
    app: &AppHandle,
    name: &'static str,
    js: &str,
    want: impl Fn(&str) -> bool + Send + 'static,
) {
    let chrome = tabs::focused_chrome_label(app);
    if let Some(v) = app.get_webview(&chrome) {
        let _ = v.eval_with_callback(js, move |r| check(name, want(&r), &r));
    }
}

/// Every window's strip keeps its rules.
fn invariants(app: &AppHandle, when: &str) {
    let st = state::lock(app);
    for w in &st.windows {
        let r = w.check();
        check(
            "strip invariants hold",
            r.is_ok(),
            format!("{when}, {}: {r:?}", w.label),
        );
    }
}

pub const STEPS: &[Step] = &[
    Step {
        at_ms: 2500,
        name: "open two pages",
        run: |app| {
            tabs::open_external(app, "https://example.com/".parse().unwrap());
            tabs::open_external(app, "https://example.org/".parse().unwrap());
        },
    },
    Step {
        at_ms: 6000,
        name: "split: example.org beside example.com",
        run: |app| {
            let w = fw(app);
            let n = w.tabs.len();
            let (a, b) = (w.tabs[n - 2].id, w.tabs[n - 1].id);
            set_ids(vec![a, b]);
            tabs::select_tab(app, a);
            split::with_active(app, b);
        },
    },
    Step {
        at_ms: 7500,
        name: "check the pair and its frames",
        run: |app| {
            let [a, b] = ids()[..] else { return };
            let w = fw(app);
            check(
                "the pair is one split, left = the active tab",
                w.splits.len() == 1 && w.splits[0].left == a && w.splits[0].right == b,
                format!("{:?}", w.splits),
            );
            check(
                "focus stays on the active tab",
                w.active_tab().is_some_and(|t| t.id == a),
                w.active,
            );
            check(
                "both panes are on screen",
                w.visible_ids() == vec![a, b],
                format!("{:?}", w.visible_ids()),
            );
            let Some(page) = page(app) else { return };
            let want = panes::panes(&w, page);
            let fa = frame_of(app, a);
            let fb = frame_of(app, b);
            check(
                "left pane at its frame",
                fa.is_some_and(|f| near(f, want.tabs[0].1)),
                format!("{fa:?} want {:?}", want.tabs[0].1),
            );
            check(
                "right pane at its frame",
                fb.is_some_and(|f| near(f, want.tabs[1].1)),
                format!("{fb:?} want {:?}", want.tabs[1].1),
            );
            let report = native_split::report(&w.label);
            check(
                "divider and focus ring are shown",
                report.is_some_and(|(d, df, r, _)| d && r && (df[2] - layout::GAP).abs() < 0.5),
                format!("{report:?}"),
            );
            probe(
                app,
                "the strip draws one joined chip, left half focused",
                "[document.querySelectorAll('.tab.split-l').length, document.querySelectorAll('.tab.split-r').length, !!document.querySelector('.tab.split-l.active'), !!document.querySelector('.tab.split-r.shown')].join()",
                |r| r.contains("1,1,true,true"),
            );
            invariants(app, "after split");
        },
    },
    Step {
        at_ms: 8500,
        name: "a click in the right pane (first responder) focuses it",
        run: |app| {
            let [_, b] = ids()[..] else { return };
            if let Some(v) = app.get_webview(&state::label_for(b)) {
                let _ = v.set_focus();
            }
        },
    },
    Step {
        at_ms: 9500,
        name: "check the focused pane moved",
        run: |app| {
            let [_, b] = ids()[..] else { return };
            let w = fw(app);
            check(
                "the right pane is now the active tab",
                w.active_tab().is_some_and(|t| t.id == b),
                w.active,
            );
            probe(
                app,
                "the address bar shows the right pane",
                "document.getElementById('address').value",
                |r| r.contains("example.org"),
            );
            let Some(page) = page(app) else { return };
            let right = panes::panes(&w, page).tabs[1].1;
            let ring = native_split::report(&w.label).map(|r| r.3);
            check(
                "the ring hugs the right pane",
                ring.is_some_and(|r| (r[0] - (right.x - panes::RING_OUT)).abs() < 1.0),
                format!("{ring:?} vs pane x {}", right.x),
            );
        },
    },
    Step {
        at_ms: 10000,
        name: "drag the divider to 30%, then double-click",
        run: |app| {
            let Some(page) = page(app) else { return };
            let label = fw(app).label;
            let x = page.x + (page.w - layout::GAP) * 0.3 + layout::GAP / 2.0;
            native_split::simulate(&label, Some(x));
            let w = fw(app);
            let r = w.splits.first().map(|s| s.ratio).unwrap_or(0.0);
            check("dragging sets the ratio", (r - 0.3).abs() < 0.02, r);
            let [a, _] = ids()[..] else { return };
            let fa = frame_of(app, a);
            let want = panes::split_frames(page, r).0;
            check(
                "the left pane follows the divider",
                fa.is_some_and(|f| near(f, want)),
                format!("{fa:?} want {want:?}"),
            );
            native_split::simulate(&label, None);
            let r = fw(app).splits.first().map(|s| s.ratio).unwrap_or(0.0);
            check("double-click resets to 50/50", (r - 0.5).abs() < 1e-6, r);
        },
    },
    Step {
        at_ms: 10500,
        name: "swap sides",
        run: |app| {
            let [a, b] = ids()[..] else { return };
            split::swap(app, a);
            let w = fw(app);
            let s = w.splits.first().copied();
            check(
                "swapped: b left, a right, b still focused",
                s.is_some_and(|s| s.left == b && s.right == a)
                    && w.active_tab().is_some_and(|t| t.id == b),
                format!("{s:?}"),
            );
            split::swap(app, a);
        },
    },
    Step {
        at_ms: 11000,
        name: "navigate the focused pane only",
        run: |app| {
            tabs::navigate_active(app, "https://example.net/".parse().unwrap());
        },
    },
    Step {
        at_ms: 14000,
        name: "check per-pane navigation, then sleep background tabs",
        run: |app| {
            let [a, b] = ids()[..] else { return };
            let st = state::lock(app);
            let (ua, ub) = (
                st.tab(a).map(|t| t.url.clone()).unwrap_or_default(),
                st.tab(b).map(|t| t.url.clone()).unwrap_or_default(),
            );
            drop(st);
            check(
                "only the focused pane navigated",
                ua.contains("example.com") && ub.contains("example.net"),
                format!("{ua} | {ub}"),
            );
            tabs::discard_all_background(app);
            let w = fw(app);
            let awake = |id| w.tab(id).is_some_and(|t| !t.discarded);
            check(
                "the memory saver leaves both panes awake",
                awake(a) && awake(b),
                "",
            );
            check(
                "…and sleeps the rest",
                w.tabs
                    .iter()
                    .filter(|t| t.id != a && t.id != b)
                    .all(|t| t.discarded),
                "",
            );
        },
    },
    Step {
        at_ms: 15000,
        name: "close the focused pane",
        run: |app| {
            let [_, b] = ids()[..] else { return };
            tabs::close_tab_now(app, b);
        },
    },
    Step {
        at_ms: 16000,
        name: "check the other pane fills the page",
        run: |app| {
            let [a, _] = ids()[..] else { return };
            let w = fw(app);
            check(
                "no split left",
                w.splits.is_empty(),
                format!("{:?}", w.splits),
            );
            check(
                "the left pane is the active tab",
                w.active_tab().is_some_and(|t| t.id == a),
                w.active,
            );
            let fa = frame_of(app, a);
            let pg = page(app);
            check(
                "…at the whole page area",
                fa.zip(pg).is_some_and(|(f, p)| near(f, p)),
                format!("{fa:?} vs {pg:?}"),
            );
            check(
                "divider and ring hidden",
                native_split::report(&w.label).is_some_and(|(d, _, r, _)| !d && !r),
                format!("{:?}", native_split::report(&w.label)),
            );
            invariants(app, "after closing a pane");
        },
    },
    // ---- groups ----
    Step {
        at_ms: 16500,
        name: "group the page, open a link from it",
        run: |app| {
            let [a, _] = ids()[..] else { return };
            groups::new_group(app, a);
            let label = state::label_for(a);
            tabs::open_link_from(app, &label, "https://example.org/".parse().unwrap(), false);
        },
    },
    Step {
        at_ms: 18500,
        name: "check the group and its new tab",
        run: |app| {
            let [a, _] = ids()[..] else { return };
            let w = fw(app);
            let g = w.tab(a).and_then(|t| t.group);
            let members = g.map(|g| w.group_members(g)).unwrap_or_default();
            check(
                "a group with the page and its link",
                members.len() == 2 && members[0] == a,
                format!("{members:?}"),
            );
            set_ids(vec![a, members.get(1).copied().unwrap_or(a)]);
            // The name editor opened; type a name and press ↵ in it.
            probe(
                app,
                "the chip shows its name editor",
                "(function(){var i=document.querySelector('.gchip-input');var n=document.querySelectorAll('.gchip').length;if(i){i.value='Reading';i.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter'}));}return n+','+!!i})()",
                |r| r.contains("1,true"),
            );
            invariants(app, "after grouping");
        },
    },
    Step {
        at_ms: 19000,
        name: "collapse the group around the active tab",
        run: |app| {
            let [a, _] = ids()[..] else { return };
            tabs::select_tab(app, a);
            let g = fw(app).tab(a).and_then(|t| t.group).unwrap_or_default();
            groups::toggle_collapsed(app, g);
        },
    },
    Step {
        at_ms: 20000,
        name: "check the fold",
        run: |app| {
            let [a, _] = ids()[..] else { return };
            let w = fw(app);
            let g = w.tab(a).and_then(|t| t.group);
            let folded = g.and_then(|g| w.group(g)).is_some_and(|g| g.collapsed);
            check("the group folded", folded, format!("{:?}", w.groups));
            check(
                "the active tab moved out of it",
                w.active_tab().is_some_and(|t| t.group != g),
                format!("{:?}", w.active_tab().map(|t| t.id)),
            );
            probe(
                app,
                "the chip shows a count, its tabs are folded away",
                "[document.querySelector('.gchip.collapsed .gchip-count')?.textContent, document.querySelectorAll('.tab.folded').length].join()",
                |r| r.contains("2,2"),
            );
            // Session: the group is saved.
            tabs::sync_session(app);
            let saved = store::lock(app).session.iter().any(|s| {
                s.groups.iter().any(|g| g.name == "Reading" && g.collapsed)
                    && s.tabs.iter().filter(|t| t.group.is_some()).count() == 2
            });
            check("the session keeps the group", saved, "");
            // Picking a folded tab opens the group.
            tabs::select_tab(app, a);
            let open = fw(app).groups.iter().all(|g| !g.collapsed);
            check("picking a folded tab opens its group", open, "");
        },
    },
    Step {
        at_ms: 21000,
        name: "close a grouped tab, reopen it",
        run: |app| {
            let [_, b] = ids()[..] else { return };
            tabs::close_tab_now(app, b);
            tabs::reopen_closed(app);
        },
    },
    Step {
        at_ms: 23000,
        name: "check it went back into its group",
        run: |app| {
            let [a, _] = ids()[..] else { return };
            let w = fw(app);
            let g = w.tab(a).and_then(|t| t.group);
            let n = g.map(|g| w.group_members(g).len()).unwrap_or(0);
            check("the reopened tab is in the group again", n == 2, n);
            invariants(app, "after reopen");
        },
    },
    Step {
        at_ms: 23500,
        name: "move the group to a new window",
        run: |app| {
            let [a, _] = ids()[..] else { return };
            let g = fw(app).tab(a).and_then(|t| t.group).unwrap_or_default();
            crate::windows::move_group_to_new_window(app, g);
        },
    },
    Step {
        at_ms: 25500,
        name: "check the group moved",
        run: |app| {
            let [a, _] = ids()[..] else { return };
            let st = state::lock(app);
            let home = st.window_of(a);
            let w = home.as_deref().and_then(|l| st.win(l));
            check(
                "the group lives in another window now, name kept",
                st.windows.len() == 2
                    && home.as_deref() != Some(state::MAIN_WINDOW)
                    && w.is_some_and(|w| {
                        w.groups.iter().any(|g| g.name == "Reading") && w.tabs.len() == 2
                    }),
                format!("{home:?}"),
            );
            check(
                "the old window has no group left",
                st.win(state::MAIN_WINDOW)
                    .is_some_and(|w| w.groups.is_empty()),
                "",
            );
            drop(st);
            invariants(app, "after moving the group");
        },
    },
    Step {
        at_ms: 26000,
        name: "minimise the first window",
        run: |app| memory::minimise(app, true),
    },
    Step {
        at_ms: 37500,
        name: "check what nobody sees makes do with less memory",
        run: memory::check_spared,
    },
    Step {
        at_ms: 39000,
        name: "check it has its memory back",
        run: memory::check_restored,
    },
    Step {
        at_ms: 39500,
        name: "have the tab behind another stand still",
        run: memory::stand_still,
    },
    Step {
        at_ms: 44500,
        name: "check it does, and look at it again",
        run: memory::check_still,
    },
    Step {
        at_ms: 46000,
        name: "check it is as it was; then the other one",
        run: memory::check_awake,
    },
    Step {
        at_ms: 48000,
        name: "close one that stands still",
        run: memory::close_still,
    },
    Step {
        at_ms: 50000,
        name: "quit",
        run: |app| {
            crate::dbg_log!("TABS2 SELFTEST FINISHED");
            app.exit(0);
        },
    },
];

/// Windows: `win::memory`, on the two windows the steps above leave: the first
/// one, and one with the group's two tabs.
#[cfg(windows)]
mod memory {
    use super::*;

    pub fn minimise(app: &AppHandle, on: bool) {
        let Some(w) = app.get_window(state::MAIN_WINDOW) else {
            return;
        };
        let _ = if on { w.minimize() } else { w.unminimize() };
    }

    /// The tab on screen in the first window; the one in the other window, and
    /// the one behind it.
    fn three(app: &AppHandle) -> Option<[usize; 3]> {
        let st = state::lock(app);
        let first = st.win(state::MAIN_WINDOW)?.active_tab()?.id;
        let other = st.windows.iter().find(|w| w.label != state::MAIN_WINDOW)?;
        let front = other.active_tab()?.id;
        let behind = other.tabs.iter().find(|t| t.id != front)?.id;
        Some([first, front, behind])
    }

    fn low(ids: [usize; 3]) -> [Option<bool>; 3] {
        ids.map(|id| crate::win::memory::is_low(&state::label_for(id)))
    }

    pub fn check_spared(app: &AppHandle) {
        let found = three(app).map(low);
        check(
            "less memory for a minimised window's tab and one behind another",
            found == Some([Some(true), Some(false), Some(true)]),
            format!("{found:?}"),
        );
        // (Every page here has long settled.)
        let handed = crate::win::memory::HANDED_OVER.with(|h| h.borrow().clone());
        let tabs = crate::win::native::engine();
        let of = |page: bool| {
            let its = tabs.iter().filter(|(_, t)| t.is_empty() != page);
            its.map(|(pid, _)| *pid).any(|pid| handed.contains(&pid))
        };
        check(
            "what the pages and the browser needed only to load went back to Windows",
            of(true) && of(false) && handed.contains(&crate::win::system::own_pid()),
            format!("{handed:?}"),
        );
        minimise(app, false);
        if let Some([_, front, behind]) = three(app) {
            set_ids(vec![front, behind]);
            tabs::select_tab(app, behind);
        }
    }

    pub fn check_restored(app: &AppHandle) {
        let found = three(app).map(|[first, front, _]| {
            assert_eq!(ids().get(1), Some(&front), "the other tab is in front");
            low([first, front, front])
        });
        check(
            "as much as they need once they are on screen",
            found == Some([Some(false); 3]),
            format!("{found:?}"),
        );
    }

    /// The other window's two tabs show the same site: `ids()` has the one
    /// behind first, then the one in front.
    fn eval(app: &AppHandle, id: usize, js: &str, f: impl Fn(String) + Send + 'static) {
        if let Some(v) = app.get_webview(&state::label_for(id)) {
            let _ = v.eval_with_callback(js, f);
        }
    }

    pub fn stand_still(app: &AppHandle) {
        // The longest time between two of its timer's calls.
        const WATCH: &str = "window.gap=0;window.last=Date.now();setInterval(()=>{\
             const t=Date.now();gap=Math.max(gap,t-last);last=t},100);1";
        for id in ids() {
            eval(app, id, WATCH, |_| ());
        }
        crate::win::memory::still_those_idle_for(app, std::time::Duration::ZERO);
    }

    pub fn check_still(app: &AppHandle) {
        let [behind, front] = ids()[..] else { return };
        let still = [behind, front].map(|id| crate::win::memory::is_still(&state::label_for(id)));
        check(
            "only the tab behind another stands still",
            still == [true, false],
            format!("{still:?}"),
        );
        eval(app, front, "gap", |gap| {
            let ran = gap.parse::<u32>().is_ok_and(|g| g < 1500);
            check("the one of the same site in front goes on", ran, &gap);
        });
        tabs::select_tab(app, behind);
    }

    pub fn check_awake(app: &AppHandle) {
        let [behind, front] = ids()[..] else { return };
        let still = crate::win::memory::is_still(&state::label_for(behind));
        eval(app, behind, "gap", move |gap| {
            let stood = gap.parse::<u32>().is_ok_and(|g| g > 3000);
            check(
                "it had stood still, and goes on as it was",
                stood && !still,
                &gap,
            );
        });
        tabs::select_tab(app, front);
        crate::win::memory::still_those_idle_for(app, std::time::Duration::ZERO);
    }

    pub fn close_still(app: &AppHandle) {
        let [behind, _] = ids()[..] else { return };
        let label = state::label_for(behind);
        let still = crate::win::memory::is_still(&label);
        tabs::close_tab(app, behind);
        let h = app.clone();
        crate::win::after(std::time::Duration::from_millis(1200), move || {
            check(
                "a tab that stands still closes",
                still && h.get_webview(&label).is_none(),
                still,
            );
        });
    }
}

#[cfg(not(windows))]
mod memory {
    use super::AppHandle;

    pub fn minimise(_: &AppHandle, _: bool) {}
    pub fn check_spared(_: &AppHandle) {}
    pub fn check_restored(_: &AppHandle) {}
    pub fn stand_still(_: &AppHandle) {}
    pub fn check_still(_: &AppHandle) {}
    pub fn check_awake(_: &AppHandle) {}
    pub fn close_still(_: &AppHandle) {}
}
