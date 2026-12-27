//! `FOXLITE_SELFTEST=devtools` on Windows (debug builds): the developer tools
//! beside the page. They are WebView2's window, taken into Foxlite's: page,
//! gap and tools share the room of the page exactly, wherever that is, and
//! the page has all of it back once they are gone.
//! Logs `CHECK <name>: OK|FAIL (…)`.

use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};

use super::motion::{address, on_main, serve, GREEN, PLUM};
use super::{check, fw};
use crate::layout::{self, Rect, GAP};
use crate::win::tools;
use crate::{state, tabs};

/// Longer than they may take.
const LONG: Duration = Duration::from_secs(8);

/// The active tab of the window in front: its page and its tools.
#[derive(Clone, Debug)]
struct Seen {
    label: String,
    /// The room for page and tools (a pane's, in a split view).
    room: Rect,
    page: Rect,
    /// Are they on the screen, their window's title, bar and all, and the
    /// page inside of them?
    tools: Option<(bool, String, Rect, Rect)>,
}

fn seen(app: &AppHandle) -> Option<Seen> {
    on_main(app, |app| {
        let label = fw(app).active_tab()?.label();
        let view = app.get_webview(&label)?;
        let window = view.window();
        let rect = |r: [f64; 4]| Rect::new(r[0], r[1], r[2], r[3]);
        let page = rect(tools::page_frame(&view)?);
        let (w, h) = layout::window_size(&window)?;
        let room = {
            let st = state::lock(app);
            let win = st.focused()?;
            let all = layout::geometry(st.layout, win, w, h).page;
            let id = win.active_tab()?.id;
            let panes = crate::panes::panes(win, all);
            panes.tabs.iter().find(|(t, _)| *t == id)?.1
        };
        let tools = tools::report(&label).map(|(on, t, all, page)| (on, t, rect(all), rect(page)));
        Some(Seen {
            label,
            room,
            page,
            tools,
        })
    })?
}

/// To half a pixel at 125 %, and one for rounding twice.
fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 1.3
}

fn same(a: Rect, b: Rect) -> bool {
    near(a.x, b.x) && near(a.y, b.y) && near(a.w, b.w) && near(a.h, b.h)
}

/// Page, gap and tools fill the room, side by side or one above the other.
fn shared(s: &Seen, beside: bool) -> bool {
    let Some((true, title, tools, inner)) = &s.tools else {
        return false;
    };
    let (room, page) = (s.room, s.page);
    let fits = if beside {
        near(page.right() + GAP, tools.x)
            && near(page.h, room.h)
            && near(tools.h, room.h)
            && near(tools.y, room.y)
    } else {
        near(page.bottom() + GAP, tools.y)
            && near(page.w, room.w)
            && near(tools.w, room.w)
            && near(tools.x, room.x)
    };
    // Their page fills them, and its window's title bar isn't to be seen.
    let filled = inner.x <= tools.x + 1.0
        && inner.y > tools.y + 20.0
        && inner.y < tools.y + 48.0
        && inner.right() >= tools.right() - 1.0
        && inner.bottom() >= tools.bottom() - 1.0;
    let edges = near(page.x, room.x)
        && near(page.y, room.y)
        && near(tools.right(), room.right())
        && near(tools.bottom(), room.bottom());
    fits && edges && filled && title.contains(" - ")
}

fn alone(s: &Seen) -> bool {
    same(s.page, s.room) && !s.tools.as_ref().is_some_and(|t| t.0)
}

/// Do `act`, and wait until the window looks as it should.
fn expect(
    app: &AppHandle,
    what: &str,
    act: impl FnOnce(&AppHandle) + Send + 'static,
    good: impl Fn(&Seen) -> bool,
) -> Option<Seen> {
    let start = Instant::now();
    let _ = on_main(app, act);
    let mut last = None;
    while start.elapsed() < LONG {
        std::thread::sleep(Duration::from_millis(60));
        last = seen(app);
        if last.as_ref().is_some_and(&good) {
            // …and that it stays so.
            std::thread::sleep(Duration::from_millis(250));
            last = seen(app);
            if last.as_ref().is_some_and(&good) {
                break;
            }
        }
    }
    let ok = last.as_ref().is_some_and(good);
    let after = start.elapsed().as_millis();
    check(what, ok, format!("after {after} ms: {last:?}"));
    last
}

fn size(app: &AppHandle, w: f64, h: f64) {
    let label = fw(app).label;
    if let Some(window) = app.get_window(&label) {
        layout::set_inner_size(&window, w, h);
    }
}

/// To the page with the tools (`with`), or to the other one.
fn select(app: &AppHandle, with: &str, itself: bool) {
    let tabs = fw(app).tabs;
    let page = |t: &&state::Tab| !t.is_internal() && (t.label() == with) == itself;
    if let Some(t) = tabs.iter().find(page) {
        tabs::select_tab(app, t.id);
    }
}

fn active(app: &AppHandle) -> String {
    fw(app).active_tab().map(|t| t.label()).unwrap_or_default()
}

fn press(app: &AppHandle, button: usize) {
    tools::press(&active(app), button);
}

const TURN: usize = 0;
const APART: usize = 1;
const CLOSE: usize = 2;

fn run(app: &AppHandle) {
    let beside = |s: &Seen| shared(s, true);
    let below = |s: &Seen| shared(s, false);
    let open = |app: &AppHandle, what: &str| expect(app, what, tabs::toggle_devtools, beside);

    let _ = on_main(app, |app| size(app, 1240.0, 760.0));
    let _ = on_main(app, |app| tabs::open_external(app, address(PLUM)));
    std::thread::sleep(Duration::from_millis(1200));
    expect(
        app,
        "without tools the page has all of its room",
        |app| tabs::open_external(app, address(GREEN)),
        alone,
    );
    std::thread::sleep(Duration::from_millis(1200));
    let first = open(app, "F12: the tools open beside the page");

    // Other sizes, and a window too narrow for both.
    expect(
        app,
        "a smaller window: both still fill it",
        |app| size(app, 1010.0, 640.0),
        beside,
    );
    expect(
        app,
        "a narrow window has them below",
        |app| size(app, 560.0, 640.0),
        below,
    );
    expect(
        app,
        "a wide one beside the page again",
        |app| size(app, 1240.0, 760.0),
        beside,
    );
    expect(app, "moved below the page", |app| press(app, TURN), below);
    expect(app, "…and back beside it", |app| press(app, TURN), beside);

    // The gap is dragged; that is kept.
    let width = |s: &Seen| s.tools.as_ref().map_or(0.0, |t| t.2.w);
    let before = first.as_ref().map_or(0.0, width);
    expect(
        app,
        "the gap dragged 90 to the left makes them wider",
        |app| tools::pull(&active(app), -90.0),
        move |s| shared(s, true) && near(width(s), before + 90.0),
    );
    let kept = on_main(app, |app| crate::store::lock(app).settings.tools_width);
    check(
        "their size is kept",
        kept.is_some_and(|k| near(k, before + 90.0)),
        format!("{before} → {kept:?}"),
    );

    // Each layout has the page somewhere else.
    for name in ["sidebar", "compact", "zen", "standard"] {
        expect(
            app,
            &format!("{name} layout"),
            move |app| crate::commands::set_layout(app.clone(), name.into()),
            beside,
        );
    }

    // They belong to their tab.
    let with = on_main(app, active).unwrap_or_default();
    expect(
        app,
        "another tab has none",
        {
            let with = with.clone();
            move |app| select(app, &with, false)
        },
        {
            let with = with.clone();
            move |s| alone(s) && s.label != with
        },
    );
    expect(
        app,
        "their own has them",
        {
            let with = with.clone();
            move |app| select(app, &with, true)
        },
        {
            let with = with.clone();
            move |s| shared(s, true) && s.label == with
        },
    );
    expect(
        app,
        "in a split view they share their page's half",
        {
            let with = with.clone();
            move |app| {
                let other = |t: &&state::Tab| !t.is_internal() && t.label() != with;
                if let Some(t) = fw(app).tabs.iter().find(other) {
                    crate::split::with_active(app, t.id);
                }
            }
        },
        // (Too narrow for both beside each other.)
        |s| s.room.w < 700.0 && (shared(s, true) || shared(s, false)),
    );
    expect(
        app,
        "the split view over: the whole room again",
        |app| {
            if let Some(t) = fw(app).active_tab() {
                crate::split::separate(app, t.id);
            }
        },
        |s| s.room.w > 1000.0 && shared(s, true),
    );

    // Tools for two tabs.
    let _ = on_main(app, {
        let with = with.clone();
        move |app| select(app, &with, false)
    });
    std::thread::sleep(Duration::from_millis(500));
    open(app, "a second tab's tools");
    expect(
        app,
        "closed with their button",
        |app| press(app, CLOSE),
        |s| alone(s) && s.tools.is_none(),
    );
    expect(
        app,
        "the first tab's are still there",
        move |app| select(app, &with, true),
        beside,
    );

    // Out of the window, and closed there.
    expect(
        app,
        "in a window of their own: the page has its room back",
        |app| press(app, APART),
        |s| same(s.page, s.room) && s.tools.as_ref().is_some_and(|t| t.0),
    );
    expect(app, "F12 closes that window", tabs::toggle_devtools, |s| {
        alone(s) && s.tools.is_none()
    });

    // Closing: tools with F12, then a tab with them.
    open(app, "open again");
    expect(app, "F12 again: they close", tabs::toggle_devtools, |s| {
        alone(s) && s.tools.is_none()
    });
    open(app, "open once more");
    let gone = on_main(app, active).unwrap_or_default();
    expect(
        app,
        "a tab closed with its tools",
        |app| {
            if let Some(t) = fw(app).active_tab() {
                tabs::close_tab(app, t.id);
            }
        },
        move |s| alone(s) && s.label != gone,
    );
    let left = on_main(app, |_| tools::count());
    check(
        "nothing of them is left",
        left == Some(0),
        format!("{left:?}"),
    );

    // To another window, with the tab.
    let _ = on_main(app, |app| tabs::open_external(app, address(GREEN)));
    std::thread::sleep(Duration::from_millis(1200));
    open(app, "a new tab's tools");
    let home = on_main(app, |app| fw(app).label).unwrap_or_default();
    expect(
        app,
        "their tab moved to a new window",
        |app| {
            if let Some(t) = fw(app).active_tab() {
                crate::windows::move_tab_to_new_window(app, t.id);
            }
        },
        {
            let with = on_main(app, active);
            move |s| Some(&s.label) == with.as_ref() && (shared(s, true) || shared(s, false))
        },
    );
    let now = on_main(app, |app| fw(app).label).unwrap_or_default();
    check(
        "…which is another one",
        now != home,
        format!("{home} → {now}"),
    );
    let _ = on_main(app, move |app| crate::windows::close_window(app, &now));
    std::thread::sleep(Duration::from_millis(1200));
    let left = on_main(app, |_| tools::count());
    check(
        "that window closed: they are gone",
        left == Some(0),
        format!("{left:?}"),
    );

    // Foxlite's own pages have none.
    let _ = on_main(app, |app| tabs::open_external(app, address(GREEN)));
    std::thread::sleep(Duration::from_millis(1200));
    open(app, "one more tab's tools");
    // (As in a release.)
    crate::native::INSPECT_OURS.store(false, std::sync::atomic::Ordering::Relaxed);
    expect(
        app,
        "they close when one of Foxlite's own pages comes",
        crate::tabs::go_home,
        |s| alone(s) && s.tools.is_none(),
    );
    expect(app, "…which gets none", tabs::toggle_devtools, |s| {
        alone(s) && s.tools.is_none()
    });

    // A private tab, and Foxlite quits with its tools open.
    let _ = on_main(app, |app| tabs::open_external_as(app, address(PLUM), true));
    std::thread::sleep(Duration::from_millis(1800));
    open(app, "a private tab's tools");
}

pub fn start(app: &AppHandle) {
    let app = app.clone();
    let go = move || {
        serve();
        std::thread::sleep(Duration::from_millis(2500));
        run(&app);
        crate::dbg_log!("selftest: devtools done");
        let h = app.clone();
        let _ = app.run_on_main_thread(move || h.exit(0));
    };
    let _ = std::thread::Builder::new()
        .name("foxlite-selftest".into())
        .spawn(go);
}
