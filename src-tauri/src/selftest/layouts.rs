//! `FOXLITE_SELFTEST=layouts` (debug builds): the four layouts on the real
//! engine — where the chrome and page webviews really are in each, the
//! collapsed sidebar's rail and its reveal (by the pointer; by ⌘L and ⌘F,
//! which must then focus their field), zen's hidden chrome (revealed by
//! ⌘L, by the pointer on its edge, tucked away again by itself), its
//! navigation notice, the traffic lights hiding with tucked chrome, ⇧⌘S /
//! Toggle Toolbar, native full screen, and a toolbar with every button in a
//! narrow window (what doesn't fit goes into ☰). Logs `CHECK <name>:
//! OK|FAIL (…)`.
//!
//! It changes the layout and toolbar settings while it runs and puts them
//! back at the end; run it with a scratch profile anyway
//! (`HOME=<s> CFFIXED_USER_HOME=<s>`). The pointer is simulated with DOM
//! events in the chrome (macOS only tracks the mouse for the frontmost app).

use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};

use super::{check, chrome_probe, fw, Step};
use crate::layout::{self, Layout, Prefs, Rect};
use crate::{commands, menu, native, state, store, tabs};

const WIN: &str = state::MAIN_WINDOW;
const CHROME: &str = state::MAIN_CHROME;

/// Where a webview really is (logical px).
fn frame_of(app: &AppHandle, label: &str) -> Option<Rect> {
    let scale = app.get_window(WIN)?.scale_factor().ok()?;
    let v = app.get_webview(label)?;
    let (p, s) = (v.position().ok()?, v.size().ok()?);
    Some(Rect::new(
        p.x as f64 / scale,
        p.y as f64 / scale,
        s.width as f64 / scale,
        s.height as f64 / scale,
    ))
}

fn near(a: Rect, b: Rect) -> bool {
    (a.x - b.x).abs() < 1.0
        && (a.y - b.y).abs() < 1.0
        && (a.w - b.w).abs() < 1.0
        && (a.h - b.h).abs() < 1.0
}

/// The geometry `layout.rs` wants for the main window right now.
fn wanted(app: &AppHandle) -> Option<layout::Geometry> {
    let window = app.get_window(WIN)?;
    let (w, h) = layout::window_size(&window)?;
    let st = state::lock(app);
    Some(layout::geometry(st.layout, st.win(WIN)?, w, h))
}

/// The chrome and active tab webviews are where `geometry` says, and the
/// traffic lights as it says.
fn check_frames(app: &AppHandle, what: &str) -> Option<layout::Geometry> {
    let g = wanted(app)?;
    let page_label = state::lock(app)
        .win(WIN)
        .and_then(|w| w.active_tab().map(|t| t.label()))
        .unwrap_or_default();
    let (chrome, page) = (frame_of(app, CHROME), frame_of(app, &page_label));
    check(
        &format!("{what}: chrome webview where layout.rs puts it"),
        chrome.is_some_and(|c| near(c, g.chrome)),
        format!("{chrome:?} want {:?}", g.chrome),
    );
    check(
        &format!("{what}: page in the page area"),
        page.is_some_and(|p| near(p, g.page)),
        format!("{page:?} want {:?}", g.page),
    );
    #[cfg(windows)]
    check_edges(app, what, &g);
    let window = app.get_window(WIN);
    if let Some(window) = window {
        let lights = native::traffic_lights_visible(&window);
        check(
            &format!(
                "{what}: the window's own buttons {}",
                if g.lights { "shown" } else { "hidden" }
            ),
            lights == g.lights,
            format!("visible = {lights}"),
        );
    }
    Some(g)
}

/// To the pixel: the gap is the same on every side of the page that has one,
/// each of its corners is round, and the window's buttons are in its corner.
#[cfg(windows)]
fn check_edges(app: &AppHandle, what: &str, g: &layout::Geometry) {
    use crate::win::{corners, frame};
    let Some(window) = app.get_window(WIN) else {
        return;
    };
    let (Ok(scale), Ok(size), Ok(hwnd)) =
        (window.scale_factor(), window.inner_size(), window.hwnd())
    else {
        return;
    };
    let (w, h) = (size.width as i32, size.height as i32);
    let page = corners::pixels(g.page, scale);
    let gap = (layout::GAP * scale).round() as i32;
    let sides = [w - page.right, h - page.bottom];
    check(
        &format!("{what}: the same gap at the page's edges"),
        sides == [gap; 2] && (page.left == gap || g.page.x > 40.0),
        format!("left {}, right and bottom {sides:?}, want {gap}", page.left),
    );
    check(
        &format!("{what}: the page's corners are round"),
        corners::shown(WIN) == 4,
        format!("{} of 4", corners::shown(WIN)),
    );
    if g.title_row > 0.0 {
        let at = frame::buttons_at(hwnd);
        check(
            &format!("{what}: minimise, maximise and close in the corner"),
            at.is_some_and(|b| b.right == w && b.top == 0),
            format!("{at:?} in a window {w} wide"),
        );
    }
}

/// Run JS in the chrome and check its (JSON) answer.
fn probe(app: &AppHandle, name: &'static str, js: &str, ok: fn(&serde_json::Value) -> bool) {
    chrome_probe(app, CHROME, js, move |r| {
        let v: serde_json::Value = serde_json::from_str(&r).unwrap_or_default();
        check(name, ok(&v), &r);
    });
}

/// Full screen couldn't be entered (the window wasn't frontmost).
static FULLSCREEN_SKIPPED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// The chrome's page is hidden (the window is covered, or not on screen):
/// WebKit then runs no animation frames, so what waits for one — the
/// revealed chrome's `.shown`, the focus that follows it, the toolbar's
/// fit — doesn't happen, and those checks are skipped. (Read at the start.)
static COVERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn covered() -> bool {
    COVERED.load(std::sync::atomic::Ordering::SeqCst)
}

/// `probe`, or a SKIP when the window is covered (see `COVERED`).
fn probe_framed(app: &AppHandle, name: &'static str, js: &str, ok: fn(&serde_json::Value) -> bool) {
    if covered() {
        crate::dbg_log!("CHECK {name}: SKIP (window covered: no animation frames)");
        return;
    }
    probe(app, name, js, ok);
}

/// The chrome webview holds the keyboard (AppKit's first responder, as in
/// the basics test — `document.hasFocus()` is false whenever Foxlite isn't
/// the frontmost app) and the element focused in it is `#id`.
fn check_chrome_focus(app: &AppHandle, name: &'static str, id: &'static str) {
    if covered() {
        crate::dbg_log!("CHECK {name}: SKIP (window covered: no animation frames)");
        return;
    }
    let responder = app
        .get_webview(CHROME)
        .is_some_and(|v| native::is_first_responder(&v));
    chrome_probe(
        app,
        CHROME,
        "document.activeElement && document.activeElement.id",
        move |r| {
            let el: String = serde_json::from_str(&r).unwrap_or(r);
            check(
                name,
                responder && el == id,
                format!("first responder {responder}, focused #{el}"),
            );
        },
    );
}

fn eval(app: &AppHandle, js: &str) {
    if let Some(v) = app.get_webview(CHROME) {
        let _ = v.eval(js);
    }
}

fn layout_now(app: &AppHandle) -> layout::Prefs {
    state::lock(app).layout
}

fn set_size(app: &AppHandle, w: f64, h: f64) {
    if let Some(window) = app.get_window(WIN) {
        crate::layout::set_inner_size(&window, w, h);
    }
}

/// The layout settings, the toolbar and the window size (logical px) as
/// they were before the test.
type Before = (layout::Prefs, Vec<String>, Option<(f64, f64)>);

/// …noted at the start, put back at the end.
static BEFORE: std::sync::Mutex<Option<Before>> = std::sync::Mutex::new(None);

/// Settings to what a fresh profile has (start), after noting what they
/// were.
fn reset_settings(app: &AppHandle) {
    {
        let mut s = store::lock(app);
        let size = app.get_window(WIN).and_then(|w| layout::window_size(&w));
        *BEFORE.lock().unwrap() = Some((
            layout::Prefs::of(&s.settings),
            s.settings.toolbar.clone(),
            size,
        ));
        s.settings.layout = Layout::Standard;
        s.settings.zen_from = Layout::Standard;
        s.settings.sidebar_collapsed = false;
        s.settings.toolbar = crate::toolbar::default_items();
    }
    store::touch(app, store::Dirty::Settings);
    layout::set_prefs(app, layout::Prefs::default());
    menu::sync_layout(app);
    tabs::emit_chrome_data(app);
}

/// The layout, toolbar and window size back to what they were (end).
fn restore_settings(app: &AppHandle) {
    let Some((prefs, toolbar, size)) = BEFORE.lock().unwrap().take() else {
        return;
    };
    {
        let mut s = store::lock(app);
        prefs.store(&mut s.settings);
        s.settings.toolbar = toolbar;
    }
    store::touch(app, store::Dirty::Settings);
    let prefs = layout::Prefs::of(&store::lock(app).settings);
    layout::set_prefs(app, prefs);
    menu::sync_layout(app);
    tabs::emit_chrome_data(app);
    if let Some((w, h)) = size {
        set_size(app, w, h);
    }
    store::flush(app);
}

/// Wait (off the main thread) up to `within` for `cond`, then check it.
fn eventually(app: &AppHandle, name: &'static str, within: Duration, cond: fn(&AppHandle) -> bool) {
    let h = app.clone();
    std::thread::spawn(move || {
        let start = Instant::now();
        while start.elapsed() < within {
            if cond(&h) {
                check(name, true, format!("after {:?}", start.elapsed()));
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        check(name, false, format!("not within {within:?}"));
    });
}

pub const STEPS: &[Step] = &[
    Step {
        at_ms: 2500,
        name: "open example.com, settings to defaults, a known window size",
        run: |app| {
            chrome_probe(app, CHROME, "document.visibilityState", |r| {
                let hidden = r.contains("hidden");
                COVERED.store(hidden, std::sync::atomic::Ordering::SeqCst);
                if hidden {
                    crate::dbg_log!(
                        "selftest: the window is covered — frame-driven checks will SKIP"
                    );
                }
            });
            reset_settings(app);
            set_size(app, 1100.0, 760.0);
            tabs::open_external(app, "https://example.com/".parse().unwrap());
        },
    },
    Step {
        at_ms: 5000,
        name: "standard",
        run: |app| {
            if let Some(g) = check_frames(app, "standard") {
                check(
                    "standard: page below the strip, inset by the gap",
                    (g.page.y - (g.chrome.h + layout::GAP)).abs() < 1.0 && g.page.x == layout::GAP,
                    format!("{g:?}"),
                );
            }
            commands::set_layout(app.clone(), "compact".into());
        },
    },
    Step {
        at_ms: 6500,
        name: "compact",
        run: |app| {
            let h = fw(app).chrome_height;
            check(
                "compact: one row (+ the bookmarks bar)",
                [false, true].iter().any(|bar| {
                    let p = Prefs {
                        layout: Layout::Compact,
                        ..Default::default()
                    };
                    (h - layout::initial_strip_height(p, *bar)).abs() < 1.0
                }),
                h,
            );
            check_frames(app, "compact");
            probe(
                app,
                "compact: tabs, address and buttons share one row",
                "(() => { const t = document.getElementById('tabbar').getBoundingClientRect(), a = document.getElementById('address-box').getBoundingClientRect(), b = document.getElementById('back').getBoundingClientRect(); return document.body.classList.contains('compact') && Math.abs((t.top + t.bottom) / 2 - (a.top + a.bottom) / 2) < 2 && Math.abs((b.top + b.bottom) / 2 - (t.top + t.bottom) / 2) < 2 })()",
                |v| *v == true,
            );
            commands::set_layout(app.clone(), "sidebar".into());
        },
    },
    Step {
        at_ms: 8000,
        name: "sidebar",
        run: |app| {
            if let Some(g) = check_frames(app, "sidebar") {
                check(
                    "sidebar: a 256px column, the page right of it",
                    g.chrome.w == layout::SIDEBAR_WIDTH
                        && g.page.x == layout::SIDEBAR_WIDTH + layout::BESIDE_SIDEBAR,
                    format!("{g:?}"),
                );
            }
            probe(
                app,
                "sidebar: the column is as wide as Rust says (--sidebar-w)",
                "document.getElementById('chrome').offsetWidth",
                |v| v.as_f64() == Some(layout::SIDEBAR_WIDTH),
            );
            commands::toggle_sidebar_collapsed(app.clone());
        },
    },
    Step {
        at_ms: 9500,
        name: "the rail",
        run: |app| {
            if let Some(g) = check_frames(app, "rail") {
                check(
                    "rail: 52px of icons, lights hidden",
                    // (Windows' buttons aren't in its way.)
                    g.chrome.w == layout::RAIL_WIDTH && g.lights == cfg!(windows),
                    format!("{g:?}"),
                );
            }
            probe(
                app,
                "rail: icons only (no address field, no titles)",
                "(() => { const t = document.querySelector('.tab .tab-title'); return document.body.classList.contains('collapsed') && getComputedStyle(document.getElementById('address-box')).display === 'none' && (!t || getComputedStyle(t).display === 'none') && document.getElementById('chrome').offsetWidth === 52 })()",
                |v| *v == true,
            );
            // The pointer arrives on the rail and rests there.
            eval(
                app,
                "document.getElementById('chrome').dispatchEvent(new MouseEvent('mouseenter'))",
            );
        },
    },
    Step {
        at_ms: 10500,
        name: "the rail, revealed",
        run: |app| {
            check(
                "rail: resting the pointer reveals the sidebar",
                fw(app).reveal,
                "",
            );
            if let Some(g) = check_frames(app, "rail revealed") {
                check(
                    "rail revealed: the sidebar floats over the page, which stays put",
                    g.chrome.w == layout::SIDEBAR_WIDTH + layout::FLOAT_MARGIN
                        && g.raised
                        && g.page.x == layout::RAIL_WIDTH + layout::BESIDE_SIDEBAR,
                    format!("{g:?}"),
                );
            }
            probe_framed(
                app,
                "rail revealed: the whole sidebar is shown",
                "document.body.classList.contains('shown') && document.getElementById('chrome').offsetWidth === 256",
                |v| *v == true,
            );
            // …and leaves.
            eval(
                app,
                "document.getElementById('chrome').dispatchEvent(new MouseEvent('mouseleave'))",
            );
        },
    },
    Step {
        at_ms: 12000,
        name: "the rail, tucked away again",
        run: |app| {
            check("rail: back once the pointer left", !fw(app).reveal, "");
            check_frames(app, "rail again");
            // ⌘L on the rail: the address field is hidden (display: none)
            // until the sidebar is out.
            menu::handle(app, "focus-address");
        },
    },
    Step {
        at_ms: 13000,
        name: "rail: ⌘L",
        run: |app| {
            check("rail: ⌘L brings the sidebar out", fw(app).reveal, "");
            check_chrome_focus(app, "rail: ⌘L focuses the address field", "address");
            eval(
                app,
                "document.getElementById('address').dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true,cancelable:true}))",
            );
            eval(
                app,
                "document.getElementById('address').dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true,cancelable:true}))",
            );
        },
    },
    Step {
        at_ms: 14000,
        name: "rail: ⌘F",
        run: |app| {
            // (Revealed or tucked away again by now: ⌘F must work either way.)
            menu::handle(app, "find");
        },
    },
    Step {
        at_ms: 14800,
        name: "rail: ⌘F focuses the find field",
        run: |app| {
            check("rail: ⌘F brings the sidebar out", fw(app).reveal, "");
            check_chrome_focus(app, "rail: ⌘F focuses the find field", "find-input");
            eval(
                app,
                "document.getElementById('find-input').dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}))",
            );
        },
    },
    Step {
        at_ms: 15300,
        name: "out of the rail, into zen",
        run: |app| {
            commands::toggle_sidebar_collapsed(app.clone());
            commands::set_layout(app.clone(), "standard".into());
            commands::set_layout(app.clone(), "zen".into());
        },
    },
    Step {
        at_ms: 16500,
        name: "zen",
        run: |app| {
            let p = layout_now(app);
            check(
                "zen: picked from standard reveals standard",
                p.layout == Layout::Zen && p.zen_from == Layout::Standard,
                format!("{p:?}"),
            );
            if let Some(g) = check_frames(app, "zen") {
                check(
                    "zen: the page fills the frame, the chrome is its top edge",
                    g.page.x == layout::GAP
                        && g.page.y == layout::GAP
                        && g.chrome.h == layout::GAP
                        && !g.raised
                        && !g.lights,
                    format!("{g:?}"),
                );
            }
            probe(
                app,
                "zen: the edge strip is there, the chrome tucked away",
                "document.body.classList.contains('zen') && getComputedStyle(document.getElementById('zen-edge')).display === 'block' && !document.body.classList.contains('revealed')",
                |v| *v == true,
            );
            // ⌘L
            menu::handle(app, "focus-address");
        },
    },
    Step {
        at_ms: 17500,
        name: "zen: ⌘L reveals",
        run: |app| {
            check("zen: ⌘L reveals the chrome", fw(app).reveal, "");
            if let Some(g) = check_frames(app, "zen revealed") {
                check(
                    "zen revealed: floats over a page that didn't move",
                    g.raised && g.lights && g.page.y == layout::GAP,
                    format!("{g:?}"),
                );
            }
            check_chrome_focus(
                app,
                "zen revealed: the address field has the keyboard",
                "address",
            );
        },
    },
    Step {
        at_ms: 18500,
        name: "zen: the keyboard goes back to the page",
        run: |app| {
            eval(app, "document.getElementById('address').blur()");
            tabs::focus_page(app);
            eventually(
                app,
                "zen: tucks itself away when nothing holds it",
                Duration::from_millis(3000),
                |app| !fw(app).reveal,
            );
        },
    },
    Step {
        at_ms: 22000,
        name: "zen: the pointer rests on the top edge",
        run: |app| {
            eval(
                app,
                "document.getElementById('zen-edge').dispatchEvent(new MouseEvent('mouseenter'))",
            );
            eventually(
                app,
                "zen: resting on the edge reveals",
                Duration::from_millis(1500),
                |app| fw(app).reveal,
            );
        },
    },
    Step {
        at_ms: 24000,
        name: "zen: …and it goes away again by itself",
        run: |app| {
            eventually(
                app,
                "zen: a reveal the pointer never entered tucks away",
                Duration::from_millis(4000),
                |app| !fw(app).reveal,
            );
        },
    },
    Step {
        at_ms: 28500,
        name: "zen: a navigation to another site",
        run: |app| {
            tabs::navigate_active(app, "https://www.wikipedia.org/".parse().unwrap());
            eventually(
                app,
                "zen: the new host shows in a notice box over the page",
                Duration::from_millis(5000),
                |app| fw(app).toast.is_some(),
            );
        },
    },
    Step {
        at_ms: 34000,
        name: "zen: the notice has gone",
        run: |app| {
            check(
                "zen: the notice box is given back",
                fw(app).toast.is_none(),
                "",
            );
            check_frames(app, "zen after the notice");
            // ⇧⌘S in zen: what zen reveals moves to the sidebar.
            menu::handle(app, "toggle-vertical-tabs");
        },
    },
    Step {
        at_ms: 35000,
        name: "zen over the sidebar",
        run: |app| {
            let p = layout_now(app);
            check(
                "zen: ⇧⌘S switches what it reveals",
                p.layout == Layout::Zen && p.zen_from == Layout::Sidebar,
                format!("{p:?}"),
            );
            if let Some(g) = check_frames(app, "zen over the sidebar") {
                check(
                    "zen over the sidebar: the left edge",
                    g.chrome.w == layout::GAP && g.chrome.x == 0.0,
                    format!("{g:?}"),
                );
            }
            // Toggle Toolbar: out of zen, into what it revealed.
            menu::handle(app, "toggle-toolbar");
        },
    },
    Step {
        at_ms: 36000,
        name: "out of zen",
        run: |app| {
            check(
                "Toggle Toolbar leaves zen for the layout it hid",
                layout_now(app).layout == Layout::Sidebar,
                format!("{:?}", layout_now(app)),
            );
            check_frames(app, "back to the sidebar");
            // ⇧⌘S from compact and back: compact is remembered.
            commands::set_layout(app.clone(), "compact".into());
            menu::handle(app, "toggle-vertical-tabs");
            menu::handle(app, "toggle-vertical-tabs");
        },
    },
    Step {
        at_ms: 37000,
        name: "⇧⌘S twice from compact",
        run: |app| {
            check(
                "⇧⌘S goes back to compact, not standard",
                layout_now(app).layout == Layout::Compact,
                format!("{:?}", layout_now(app)),
            );
            if let Some(window) = app.get_window(WIN) {
                let _ = window.set_fullscreen(true);
            }
        },
    },
    Step {
        at_ms: 41000,
        name: "full screen",
        run: |app| {
            // macOS may not take a window that isn't frontmost into full
            // screen (its own Space): then there is nothing to check.
            let front = app
                .get_window(WIN)
                .is_some_and(|w| w.is_focused().unwrap_or(false));
            if !fw(app).fullscreen && !front {
                crate::dbg_log!("CHECK full screen noticed: SKIP (window not frontmost)");
                FULLSCREEN_SKIPPED.store(true, std::sync::atomic::Ordering::SeqCst);
                return;
            }
            check("full screen noticed", fw(app).fullscreen, "");
            check_frames(app, "full screen");
            probe(
                app,
                "full screen: no room kept for the window's own buttons",
                "document.body.classList.contains('fullscreen') && ['paddingLeft', 'paddingRight'].every((side) => parseFloat(getComputedStyle(document.getElementById('bars'))[side]) < 20)",
                |v| *v == true,
            );
            if let Some(window) = app.get_window(WIN) {
                let _ = window.set_fullscreen(false);
            }
        },
    },
    Step {
        at_ms: 45000,
        name: "out of full screen; every toolbar button in a narrow window",
        run: |app| {
            if !FULLSCREEN_SKIPPED.load(std::sync::atomic::Ordering::SeqCst) {
                check("full screen left", !fw(app).fullscreen, "");
            }
            {
                let mut s = store::lock(app);
                s.settings.toolbar = crate::toolbar::ITEMS
                    .iter()
                    .map(|s| s.to_string())
                    .collect();
            }
            commands::set_layout(app.clone(), "standard".into());
            tabs::emit_chrome_data(app);
            set_size(app, 600.0, 600.0);
        },
    },
    Step {
        at_ms: 46500,
        name: "the toolbar fits",
        run: |app| {
            check_frames(app, "narrow standard");
            probe_framed(
                app,
                "toolbar: buttons that don't fit go into ☰, the row doesn't overflow, the field keeps its width",
                "(() => { const t = document.getElementById('toolbar'); return document.querySelectorAll('#toolbar .overflowed').length > 0 && t.scrollWidth <= t.clientWidth + 1 && document.getElementById('address-box').offsetWidth >= 239 })()",
                |v| *v == true,
            );
            // A collapsed button picked in ☰ runs in the chrome.
            menu::handle(app, "tb-home");
        },
    },
    Step {
        at_ms: 48500,
        name: "Home from ☰",
        run: |app| {
            let t = fw(app).active_tab().cloned();
            check(
                "an overflowed Home button, picked in ☰, goes home",
                t.as_ref()
                    .is_some_and(|t| t.is_internal() && t.page == crate::url_util::NEW_TAB_PAGE),
                t.map(|t| format!("{} {}", t.url, t.page))
                    .unwrap_or_default(),
            );
        },
    },
    Step {
        at_ms: 49500,
        name: "settings back, quit",
        run: |app| {
            restore_settings(app);
            crate::dbg_log!("LAYOUTS SELFTEST FINISHED");
            app.exit(0);
        },
    },
];
