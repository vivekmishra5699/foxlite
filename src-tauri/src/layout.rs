//! Positioning + visibility of the chrome strip and the per-tab page webviews.
//!
//! The chrome height is dynamic: the chrome UI measures its real height (which
//! grows when the bookmarks/find bar is shown) and reports it via
//! `set_chrome_height`; we size the chrome webview + offset the tabs to match.
//!
//! Background tabs are **hidden** (`setHidden:` on the NSView), not parked
//! off-screen: WebKit treats an off-screen-but-unhidden view as visible, so its
//! timers, rAF, media and compositing keep running at full rate. A hidden view
//! gets `document.hidden = true`, throttled timers, paused rendering, and
//! background memory-pressure handling — the same thing Safari does with its
//! background tabs.
//!
//! Four layouts (`Layout`: standard, compact, sidebar, zen — see "chrome
//! geometry" below): the chrome is a strip across the top, a column down the
//! left (or its collapsed rail), or — in zen — only the frame's edge. Either
//! way the chrome is one rectangle, so page and chrome never overlap — except
//! while the chrome shows an **overlay** (address-bar dropdown, ⌃⇥ switcher,
//! revealed zen / rail chrome): then the chrome webview temporarily grows
//! over the page and is raised above the tab views
//! (`native::bring_to_front`), shrinking back when the overlay closes.
//!
//! `geometry` (pure) decides the chrome's rectangle and the **page area**;
//! `apply_win` puts the webviews there. Whatever divides the page area among
//! tab webviews (split view) starts from `Geometry::page`.
//!
//! Frames/visibility are only pushed to a webview when they actually change:
//! every `setFrame` on a (transparent) WKWebView is a repaint, and on macOS a
//! repaint of a layer whose contents aren't ready yet can composite as a black
//! flash. Skipping no-op updates removes most of those triggers.

use std::collections::HashMap;
use std::sync::Mutex;

use tauri::{AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, Window};

use crate::native;
use crate::state::{self, BrowserState, WinState, DEFAULT_CHROME_HEIGHT};

/// Logical (width, height) of the window.
pub fn window_size(window: &Window) -> Option<(f64, f64)> {
    #[allow(unused_mut)]
    let mut size = window.inner_size().ok()?;
    // Windows gives a minimised window no size at all: its pages stay as
    // they are.
    #[cfg(windows)]
    if size.width == 0 || size.height == 0 {
        (size.width, size.height) = crate::win::system::size_when_back(window.hwnd().ok()?)?;
    }
    let scale = window.scale_factor().ok()?;
    Some((size.width as f64 / scale, size.height as f64 / scale))
}

// ---- chrome geometry (pure) -------------------------------------------------
//
// Four layouts (Settings ▸ Tabs & layout, View menu):
//   Standard  tab strip + toolbar across the top: the chrome is a strip of
//             its measured `chrome_height`, the page below it.
//   Compact   one row — navigation, a narrow address field and the tabs share
//             it — so the strip is just shorter.
//   Sidebar   the chrome is a SIDEBAR_WIDTH column down the left, the page to
//             its right; collapsed, a RAIL_WIDTH column of icons.
//   Zen       no chrome while browsing: the page fills the window (inside the
//             same GAP frame as every other layout) and the chrome webview is
//             only the frame's edge strip — the top, or the left when zen
//             reveals the sidebar — where it draws the load-progress line and
//             notices the pointer arriving (no timer, no polling: WebKit only
//             hears about the pointer while it is over those 8px).
// "Tucked" chrome (zen, the collapsed sidebar's rail) is *revealed* as a
// floating overlay: the webview grows over the page and is raised above it
// (the same mechanism as the address dropdown), so the page never moves or
// reflows. The traffic lights hide with tucked chrome and come back with it
// (they need 78px; the rail is 52).
//
// Everything here is a pure function of (layout prefs, window state, window
// size) and unit-tested for every layout below. `Geometry::page` is the page
// area: what the tab webviews divide among themselves (one tab, or a split
// pair). The chrome only overlaps it while `Geometry::raised`.

/// Gap (logical px) left around the page so it floats as an inset "card" on
/// the window frame. The frame colour (frosted or opaque) shows through this
/// margin in every layout, zen included — its top / left side is where the
/// pointer reveals zen's hidden chrome. Sent to the chrome as `--gap`.
pub const GAP: f64 = 8.0;

/// Width (logical px) of the sidebar. The chrome gets this number at launch
/// (`chrome_query`: `--sidebar-w`), so CSS and Rust can't disagree; the
/// same value in styles.css is only a fallback (checked by a test).
pub const SIDEBAR_WIDTH: f64 = 256.0;

/// Width of the collapsed sidebar — a rail of icons (`--rail-w`).
pub const RAIL_WIDTH: f64 = 52.0;

/// Room kept round revealed (floating) chrome for its shadow — the
/// `--float-shadow` in styles.css reaches at most this far.
pub const FLOAT_MARGIN: f64 = 16.0;

/// Arrangement of the browser chrome.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    #[default]
    Standard,
    Compact,
    Sidebar,
    Zen,
}

impl Layout {
    pub const ALL: [Layout; 4] = [
        Layout::Standard,
        Layout::Compact,
        Layout::Sidebar,
        Layout::Zen,
    ];

    /// Settings value ("standard" …).
    pub fn id(self) -> &'static str {
        match self {
            Layout::Standard => "standard",
            Layout::Compact => "compact",
            Layout::Sidebar => "sidebar",
            Layout::Zen => "zen",
        }
    }

    pub fn from_id(s: &str) -> Option<Layout> {
        Layout::ALL.into_iter().find(|l| l.id() == s)
    }

    /// Its menu item / rebindable action id ("layout-zen").
    pub fn action(self) -> &'static str {
        match self {
            Layout::Standard => "layout-standard",
            Layout::Compact => "layout-compact",
            Layout::Sidebar => "layout-sidebar",
            Layout::Zen => "layout-zen",
        }
    }

    pub fn from_action(id: &str) -> Option<Layout> {
        Layout::ALL.into_iter().find(|l| l.action() == id)
    }

    /// serde `deserialize_with`: an unknown or mistyped value (hand-edited
    /// file) reads as the default instead of failing — which would reset
    /// every other setting with it.
    pub fn lenient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Layout, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Text(String),
            Other(serde::de::IgnoredAny),
        }
        Ok(match <Raw as serde::Deserialize>::deserialize(d)? {
            Raw::Text(s) => Layout::from_id(&s).unwrap_or_default(),
            Raw::Other(_) => Layout::default(),
        })
    }
}

/// The layout settings, app-wide (`Settings::layout` / `zen_from` /
/// `sidebar_collapsed`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Prefs {
    pub layout: Layout,
    /// What zen reveals (never `Zen`).
    pub zen_from: Layout,
    /// The sidebar is collapsed to its rail.
    pub collapsed: bool,
}

impl Prefs {
    pub fn of(s: &crate::store::Settings) -> Prefs {
        Prefs {
            layout: s.layout,
            zen_from: s.zen_from,
            collapsed: s.sidebar_collapsed,
        }
        .normalized()
    }

    /// Write back into settings.
    pub fn store(self, s: &mut crate::store::Settings) {
        let p = self.normalized();
        s.layout = p.layout;
        s.zen_from = p.zen_from;
        s.sidebar_collapsed = p.collapsed;
    }

    fn normalized(mut self) -> Prefs {
        if self.zen_from == Layout::Zen {
            self.zen_from = Layout::Standard;
        }
        self
    }

    /// The arrangement the chrome has when it is on screen (zen: the one it
    /// reveals).
    pub fn shape(self) -> Layout {
        if self.layout == Layout::Zen {
            self.normalized().zen_from
        } else {
            self.layout
        }
    }

    /// Tabs down the left: the sidebar, or zen revealing it.
    pub fn vertical(self) -> bool {
        self.shape() == Layout::Sidebar
    }

    /// The chrome is tucked away until revealed: zen, or the collapsed
    /// sidebar (its rail stays; the full sidebar floats out of it).
    pub fn tucked(self) -> bool {
        self.layout == Layout::Zen || (self.layout == Layout::Sidebar && self.collapsed)
    }

    /// Pick `layout` (menu, settings, shortcut). Zen picked from another
    /// layout reveals that one.
    pub fn with_layout(self, layout: Layout) -> Prefs {
        let mut p = self;
        if layout == Layout::Zen && self.layout != Layout::Zen {
            p.zen_from = self.layout;
        }
        p.layout = layout;
        p.normalized()
    }

    /// View ▸ Toggle Toolbar: into zen (revealing the current layout), and
    /// back out to that layout.
    pub fn toggled_toolbar(self) -> Prefs {
        if self.layout == Layout::Zen {
            Prefs {
                layout: self.shape(),
                ..self
            }
        } else {
            self.with_layout(Layout::Zen)
        }
    }

    /// ⇧⌘S: tabs into the sidebar, or back into the strip — `strip` is the
    /// strip layout to return to (the last one used). In zen it flips what
    /// zen reveals.
    pub fn toggled_vertical(self, strip: Layout) -> Prefs {
        let flip = |l: Layout| match l {
            Layout::Sidebar if strip == Layout::Compact => Layout::Compact,
            Layout::Sidebar => Layout::Standard,
            _ => Layout::Sidebar,
        };
        let p = self.normalized();
        if p.layout == Layout::Zen {
            Prefs {
                zen_from: flip(p.zen_from),
                ..p
            }
        } else {
            Prefs {
                layout: flip(p.layout),
                ..p
            }
        }
    }
}

/// A rectangle in window logical px.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect { x, y, w, h }
    }

    pub fn pos(self) -> LogicalPosition<f64> {
        LogicalPosition::new(self.x, self.y)
    }

    pub fn size(self) -> LogicalSize<f64> {
        LogicalSize::new(self.w, self.h)
    }

    pub fn right(self) -> f64 {
        self.x + self.w
    }

    pub fn bottom(self) -> f64 {
        self.y + self.h
    }

    /// Never a negative size.
    fn sane(self) -> Rect {
        Rect::new(self.x, self.y, self.w.max(0.0), self.h.max(0.0))
    }

    /// Clamped into a `w`×`h` window.
    fn within(self, w: f64, h: f64) -> Rect {
        let x = self.x.clamp(0.0, w);
        let y = self.y.clamp(0.0, h);
        Rect::new(x, y, self.w.min(w - x).max(0.0), self.h.min(h - y).max(0.0))
    }

    fn overlaps(self, o: Rect) -> bool {
        self.w > 0.0
            && self.h > 0.0
            && o.w > 0.0
            && o.h > 0.0
            && self.x < o.right()
            && o.x < self.right()
            && self.y < o.bottom()
            && o.y < self.bottom()
    }
}

/// Where everything goes in one window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    /// The chrome webview right now: its own frame, or grown for an overlay
    /// (dropdown, panel, ⌃⇥ switcher), a reveal, or a zen notice.
    pub chrome: Rect,
    /// The page area. Never depends on overlays or reveals, so the page
    /// doesn't move when chrome floats over it.
    pub page: Rect,
    /// The chrome overlaps the page and has to be above the tab views.
    pub raised: bool,
    /// The macOS traffic lights are shown.
    pub lights: bool,
    /// The chrome is tucked away (zen's edge strip, the sidebar's rail) and
    /// not revealed.
    pub tucked: bool,
}

/// The strip's measured height (the default until the chrome reports one).
fn strip_height(win: &WinState) -> f64 {
    if win.chrome_height > 0.0 {
        win.chrome_height
    } else {
        DEFAULT_CHROME_HEIGHT
    }
}

/// Lay out one `w`×`h` window (logical px) for `prefs` and its state.
pub fn geometry(prefs: Prefs, win: &WinState, w: f64, h: f64) -> Geometry {
    let (w, h) = (w.max(0.0), h.max(0.0));
    let ch = strip_height(win);
    // The page as an inset card right of `left` / below `top`.
    let card = |left: f64, top: f64| {
        Rect::new(
            left + GAP,
            top + GAP,
            w - left - 2.0 * GAP,
            h - top - 2.0 * GAP,
        )
        .sane()
    };

    // (own frame, page, tucked away)
    let (base, page, tucked) = if win.app_mode {
        // A web app's window ignores the layout: its title bar across the
        // top, the page edge to edge below it (no card, never a sidebar).
        let ch = ch.min(h);
        (
            Rect::new(0.0, 0.0, w, ch),
            Rect::new(0.0, ch, w, h - ch).sane(),
            false,
        )
    } else {
        match prefs.layout {
            Layout::Standard | Layout::Compact => {
                (Rect::new(0.0, 0.0, w, ch), card(0.0, ch), false)
            }
            Layout::Sidebar if prefs.collapsed => (
                Rect::new(0.0, 0.0, RAIL_WIDTH, h),
                card(RAIL_WIDTH, 0.0),
                true,
            ),
            Layout::Sidebar => (
                Rect::new(0.0, 0.0, SIDEBAR_WIDTH, h),
                card(SIDEBAR_WIDTH, 0.0),
                false,
            ),
            Layout::Zen => {
                let edge = if prefs.vertical() {
                    Rect::new(0.0, 0.0, GAP, h)
                } else {
                    Rect::new(0.0, 0.0, w, GAP)
                };
                (edge, card(0.0, 0.0), true)
            }
        }
    };
    let revealed = tucked && win.reveal;

    let mut chrome = if revealed {
        // The whole chrome, floating over the page, with room for its shadow.
        if prefs.vertical() {
            Rect::new(0.0, 0.0, SIDEBAR_WIDTH + FLOAT_MARGIN, h)
        } else {
            Rect::new(0.0, 0.0, w, ch + FLOAT_MARGIN)
        }
    } else {
        match (tucked, prefs.layout, win.toast) {
            // A notice while zen hides the chrome: just the toast, top centre
            // (the edge strip gives way to it for its few seconds). The
            // rail shows its notices inside itself.
            (true, Layout::Zen, Some((tw, th))) if !win.app_mode => {
                Rect::new(((w - tw) / 2.0).round(), 0.0, tw, th)
            }
            _ => base,
        }
    };
    if let Some((ow, oh)) = win.dropdown_overlay {
        // Grows from the window's top-left; never smaller than it was.
        chrome = Rect::new(0.0, 0.0, ow.max(chrome.right()), oh.max(chrome.bottom()));
    }
    if win.switcher.is_some() {
        chrome = Rect::new(0.0, 0.0, w, h);
    }
    let chrome = chrome.within(w, h);
    Geometry {
        chrome,
        page,
        raised: chrome.overlaps(page),
        // In native full screen macOS owns the lights (they come with the
        // menu bar): leave them be.
        lights: !tucked || revealed || win.fullscreen,
        tucked: tucked && !revealed,
    }
}

/// Launch query for the chrome page: the dimensions it shares with this
/// file (`--sidebar-w`, `--rail-w`, `--gap`).
pub fn chrome_query() -> String {
    format!("&sidebar={SIDEBAR_WIDTH}&rail={RAIL_WIDTH}&gap={GAP}")
}

/// The layout a new chrome page opens in, for its query string: it takes
/// that shape before its first paint, so the first height it measures and
/// reports is already right (`chrome-data` confirms it later).
pub fn chrome_prefs_query(prefs: Prefs, bookmarks_bar: bool) -> String {
    let p = prefs.normalized();
    format!(
        "&layout={}&zen_from={}&collapsed={}&bookmarks={}",
        p.layout.id(),
        p.zen_from.id(),
        u8::from(p.collapsed),
        u8::from(bookmarks_bar)
    )
}

/// The strip's height before its chrome has measured itself, from the CSS
/// (`src/styles.css`): the tab row (`--tabbar-h`, 32) over the toolbar
/// (`--toolbar-h`, 40) — compact: the one row — and the bookmarks bar
/// (`--bmbar-h`, 30) when it is shown. A new window starts there instead of
/// at the standard layout's height, so its page doesn't jump when the chrome
/// reports.
pub fn initial_strip_height(prefs: Prefs, bookmarks_bar: bool) -> f64 {
    const TAB_ROW: f64 = 32.0;
    const TOOLBAR: f64 = 40.0;
    const BOOKMARKS_BAR: f64 = 30.0;
    let rows = if prefs.shape() == Layout::Compact {
        TAB_ROW
    } else {
        TAB_ROW + TOOLBAR
    };
    rows + if bookmarks_bar { BOOKMARKS_BAR } else { 0.0 }
}

/// Last state applied to a webview.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Frame {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    visible: bool,
}

/// Frame cache keyed by webview label.
#[derive(Default)]
pub struct Applied(HashMap<String, Frame>);

/// Register the frame cache. Call once from `setup`.
pub fn init(app: &AppHandle) {
    app.manage(Mutex::new(Applied::default()));
}

fn applied(app: &AppHandle) -> tauri::State<'_, Mutex<Applied>> {
    app.state::<Mutex<Applied>>()
}

/// Forget a webview's cached frame (call when its webview is closed, so a
/// recreated one with the same label is positioned afresh).
pub fn forget(app: &AppHandle, label: &str) {
    applied(app)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .0
        .remove(label);
}

/// Record the frame a webview was *created* with (visible), so the following
/// relayout doesn't re-set (and repaint) an identical frame on the new view.
pub fn note_created(
    app: &AppHandle,
    label: &str,
    pos: LogicalPosition<f64>,
    size: LogicalSize<f64>,
) {
    applied(app)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .0
        .insert(
            label.to_string(),
            Frame {
                x: pos.x,
                y: pos.y,
                w: size.width,
                h: size.height,
                visible: true,
            },
        );
}

/// Show `view` at `pos`/`size`, touching only what changed.
fn place_visible(
    app: &AppHandle,
    view: &tauri::Webview,
    pos: LogicalPosition<f64>,
    size: LogicalSize<f64>,
) {
    let binding = applied(app);
    let mut cache = binding.lock().unwrap_or_else(|e| e.into_inner());
    let prev = cache.0.get(view.label()).copied();
    let want = Frame {
        x: pos.x,
        y: pos.y,
        w: size.width,
        h: size.height,
        visible: true,
    };
    if prev == Some(want) {
        return;
    }
    let same_frame = prev.is_some_and(|p| (p.x, p.y, p.w, p.h) == (want.x, want.y, want.w, want.h));
    if !same_frame {
        let _ = view.set_position(pos);
        let _ = view.set_size(size);
        // A docked Web Inspector shares the page's frame (native.rs).
        native::inspector_dock_follow(view);
    }
    if prev.is_none_or(|p| !p.visible) {
        let _ = view.show();
        native::inspector_dock_set_hidden(view, false);
        #[cfg(windows)]
        crate::win::memory::shown_or_hidden(view);
    }
    cache.0.insert(view.label().to_string(), want);
}

/// Hide `view` (keeps its last frame so re-showing needs no resize).
fn hide(app: &AppHandle, view: &tauri::Webview) {
    #[cfg(windows)]
    let go = || crate::win::native::let_go(view);
    #[cfg(not(windows))]
    let go = || {};
    let binding = applied(app);
    let mut cache = binding.lock().unwrap_or_else(|e| e.into_inner());
    match cache.0.get_mut(view.label()) {
        Some(f) if !f.visible => {}
        Some(f) => {
            f.visible = false;
            go();
            let _ = view.hide();
            native::inspector_dock_set_hidden(view, true);
            #[cfg(windows)]
            {
                crate::win::agent::hidden(view);
                crate::win::memory::shown_or_hidden(view);
            }
        }
        None => {
            let _ = view.hide();
            native::inspector_dock_set_hidden(view, true);
            #[cfg(windows)]
            crate::win::memory::shown_or_hidden(view);
            cache.0.insert(
                view.label().to_string(),
                Frame {
                    x: 0.0,
                    y: 0.0,
                    w: 0.0,
                    h: 0.0,
                    visible: false,
                },
            );
        }
    }
}

/// Give a hidden webview the size `w`×`h` (logical px), where it is.
fn resize_hidden(app: &AppHandle, view: &tauri::Webview, w: f64, h: f64) {
    let binding = applied(app);
    let mut cache = binding.lock().unwrap_or_else(|e| e.into_inner());
    let Some(f) = cache.0.get_mut(view.label()) else {
        return;
    };
    if f.visible || ((f.w - w).abs() < 0.5 && (f.h - h).abs() < 0.5) {
        return;
    }
    f.w = w;
    f.h = h;
    // (Whole pixels of the screen, rounded down: Chromium rounds a page's
    // size up again, so at 125 % a page of 375 is one of 375, not 376.)
    #[cfg(windows)]
    if let Ok(k) = view.window().scale_factor() {
        let px = |v: f64| (v * k + 1e-6).floor() as u32;
        let _ = view.set_size(tauri::PhysicalSize::new(px(w), px(h)));
        return;
    }
    let _ = view.set_size(LogicalSize::new(w, h));
}

/// Lay out every window for the given state.
/// (Caller must NOT hold the state lock.)
pub fn apply(app: &AppHandle, state: &BrowserState) {
    for win in &state.windows {
        apply_win(app, state, win);
    }
    // Panels over a page follow it (nothing to do while there are none).
    crate::native_panel::sync();
    crate::http_auth::sync();
}

/// Resize one window's chrome and reposition/show/hide its tabs.
fn apply_win(app: &AppHandle, state: &BrowserState, win: &WinState) {
    let Some(window) = app.get_window(&win.label) else {
        return;
    };
    let Some((w, h)) = window_size(&window) else {
        return;
    };

    #[cfg(windows)]
    if apply_full_screen(app, win, w, h) {
        return;
    }
    let g = geometry(state.layout, win, w, h);
    // How the page area is divided: the active tab, or a split pair
    // (`panes.rs`).
    let panes = crate::panes::panes(win, g.page);

    if let Some(chrome) = app.get_webview(&win.chrome) {
        // Newer tab webviews sit above the chrome in the view hierarchy; an
        // overlay has to paint over the page, so raise the chrome first
        // (no-op when it already is on top).
        if g.raised {
            native::bring_to_front(&chrome);
        }
        place_visible(app, &chrome, g.chrome.pos(), g.chrome.size());
    }
    // Hidden with tucked-away chrome, back with it (no-op when unchanged).
    native::set_traffic_lights(&window, g.lights);

    // Show the tabs on screen first (the active tab, or both panes of its
    // split), then hide the rest, so there is never a moment with no page
    // visible.
    for (id, frame) in &panes.tabs {
        if let Some(view) = app.get_webview(&state::label_for(*id)) {
            place_visible(app, &view, frame.pos(), frame.size());
        }
    }
    for tab in &win.tabs {
        if tab.discarded || panes.tabs.iter().any(|(id, _)| *id == tab.id) {
            continue;
        }
        if let Some(view) = app.get_webview(&tab.label()) {
            hide(app, &view);
            // An agent's viewport (`set_viewport`): its hidden page lays out
            // at that size; on screen it has the page area like any tab.
            // (Reset, it goes back to the page area's size.)
            if let Some((vw, vh)) = tab.viewport {
                resize_hidden(app, &view, vw, vh);
            } else if tab.agent.is_some() {
                resize_hidden(app, &view, g.page.w, g.page.h);
            }
        }
    }
    // The divider between split panes and the focused pane's ring live in
    // the window's own view, in the gaps (`native_split.rs`).
    if let Some(chrome) = app.get_webview(&win.chrome) {
        crate::native_split::sync(&chrome, &win.label, panes.divider, panes.ring);
    }
}

/// A page's element has the whole screen (a video, a game): its tab gets the
/// whole window, above everything. (On a Mac WebKit makes a window for it.)
#[cfg(windows)]
fn apply_full_screen(app: &AppHandle, win: &WinState, w: f64, h: f64) -> bool {
    let whole = Rect::new(0.0, 0.0, w, h);
    let shown = crate::panes::panes(win, whole).tabs;
    let mut labels = shown.iter().map(|(id, _)| state::label_for(*id));
    let Some(full) = labels.find(|l| crate::win::full_screen::element_in(l)) else {
        return false;
    };
    let Some(view) = app.get_webview(&full) else {
        return false;
    };
    place_visible(app, &view, whole.pos(), whole.size());
    native::bring_to_front(&view);
    for (id, _) in &shown {
        let label = state::label_for(*id);
        if let Some(other) = app.get_webview(&label).filter(|_| label != full) {
            hide(app, &other);
        }
    }
    if let Some(chrome) = app.get_webview(&win.chrome) {
        crate::native_split::sync(&chrome, &win.label, None, None);
    }
    true
}

/// Lock the state and re-apply layout. Use from event handlers (e.g. resize).
pub fn relayout(app: &AppHandle) {
    let state = state::lock(app);
    apply(app, &state);
}

// ---- layout changes ----------------------------------------------------------

/// Per-window facts the chrome styles itself by (`chrome-window` event):
/// native full screen (no traffic-light inset) and whether tucked-away
/// chrome is revealed.
#[derive(Clone, serde::Serialize)]
struct ChromeWindow {
    fullscreen: bool,
    reveal: bool,
}

/// Tell window `chrome`'s chrome UI its window state (on change, and when
/// it asks for the state at load).
pub fn emit_window_state(app: &AppHandle, chrome: &str) {
    let payload = state::lock(app)
        .windows
        .iter()
        .find(|w| w.chrome == chrome)
        .map(|w| ChromeWindow {
            fullscreen: w.fullscreen,
            reveal: w.reveal,
        });
    if let Some(p) = payload {
        let _ = app.emit_to(chrome, "chrome-window", p);
    }
}

/// The layout settings changed: relayout every window (tucked chrome that
/// no longer is tucked stops being "revealed").
pub fn set_prefs(app: &AppHandle, prefs: Prefs) {
    let cleared: Vec<String> = {
        let mut state = state::lock(app);
        if state.layout == prefs {
            return;
        }
        state.layout = prefs;
        if matches!(prefs.layout, Layout::Standard | Layout::Compact) {
            state.strip_layout = prefs.layout;
        }
        let tucked = prefs.tucked();
        state
            .windows
            .iter_mut()
            .filter_map(|w| {
                let was = w.reveal || w.toast.is_some();
                if !tucked {
                    w.reveal = false;
                }
                w.toast = None;
                (was && !w.reveal).then(|| w.chrome.clone())
            })
            .collect()
    };
    relayout(app);
    for chrome in cleared {
        emit_window_state(app, &chrome);
    }
}

/// Reveal tucked-away chrome as a floating overlay (or tuck it away again);
/// `chrome` is the window's chrome webview. A no-op unless the layout tucks
/// the chrome away.
pub fn set_reveal(app: &AppHandle, chrome: &str, on: bool) {
    let changed = {
        let mut state = state::lock(app);
        let tucked = state.layout.tucked();
        let Some(w) = state.windows.iter_mut().find(|w| w.chrome == chrome) else {
            return;
        };
        let on = on && tucked && !w.app_mode;
        if w.reveal == on {
            false
        } else {
            w.reveal = on;
            w.toast = None;
            true
        }
    };
    if changed {
        relayout(app);
        emit_window_state(app, chrome);
    }
}

/// ⌘L / ⌘F / ⇧⌘A / ⌘T while the chrome is tucked away: reveal the focused
/// window's chrome (it tucks itself away again once the pointer and the
/// keyboard have left it — chrome.js).
pub fn reveal_focused(app: &AppHandle) {
    let chrome = {
        let state = state::lock(app);
        if !state.layout.tucked() {
            return;
        }
        state.focused().map(|w| w.chrome.clone())
    };
    if let Some(chrome) = chrome {
        set_reveal(app, &chrome, true);
    }
}

/// Zen's notice (the page's host after a navigation, "Link copied"…) needs
/// a `width`×`height` box over the page while the chrome is hidden; `None`
/// when it is gone.
pub fn set_toast(app: &AppHandle, chrome: &str, size: Option<(f64, f64)>) {
    {
        let mut state = state::lock(app);
        let Some(w) = state.windows.iter_mut().find(|w| w.chrome == chrome) else {
            return;
        };
        if w.toast == size {
            return;
        }
        w.toast = size;
    }
    relayout(app);
}

/// A window resized: did it enter or leave native full screen? (macOS
/// hides the traffic lights there, so the chrome drops their inset.)
pub fn note_fullscreen(app: &AppHandle, window: &Window) {
    let fullscreen = window.is_fullscreen().unwrap_or(false);
    let chrome = {
        let mut state = state::lock(app);
        let Some(w) = state.win_mut(window.label()) else {
            return;
        };
        if w.fullscreen == fullscreen {
            return;
        }
        w.fullscreen = fullscreen;
        w.chrome.clone()
    };
    emit_window_state(app, &chrome);
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: fn(f64, f64, f64, f64) -> Rect = Rect::new;

    fn prefs(layout: Layout) -> Prefs {
        Prefs {
            layout,
            ..Default::default()
        }
    }

    #[test]
    fn a_new_window_starts_at_its_layouts_strip_height() {
        assert_eq!(initial_strip_height(prefs(Layout::Standard), false), 72.0);
        assert_eq!(initial_strip_height(prefs(Layout::Standard), true), 102.0);
        assert_eq!(initial_strip_height(prefs(Layout::Compact), false), 32.0);
        assert_eq!(initial_strip_height(prefs(Layout::Compact), true), 62.0);
        // Zen: the strip it reveals.
        let zen_compact = Prefs {
            layout: Layout::Zen,
            zen_from: Layout::Compact,
            collapsed: false,
        };
        assert_eq!(initial_strip_height(zen_compact, true), 62.0);
        assert_eq!(initial_strip_height(prefs(Layout::Zen), false), 72.0);
        // The standard strip without the bar is the old default.
        assert_eq!(
            initial_strip_height(prefs(Layout::Standard), false),
            DEFAULT_CHROME_HEIGHT
        );
    }

    #[test]
    fn the_chrome_page_is_told_its_layout() {
        let p = Prefs {
            layout: Layout::Sidebar,
            zen_from: Layout::Zen,
            collapsed: true,
        };
        assert_eq!(
            chrome_prefs_query(p, false),
            "&layout=sidebar&zen_from=standard&collapsed=1&bookmarks=0"
        );
        assert_eq!(
            chrome_prefs_query(prefs(Layout::Compact), true),
            "&layout=compact&zen_from=standard&collapsed=0&bookmarks=1"
        );
    }

    fn win(chrome_height: f64) -> WinState {
        WinState {
            chrome_height,
            ..Default::default()
        }
    }

    fn switcher() -> Option<crate::state::Switcher> {
        Some(crate::state::Switcher {
            ids: vec![0, 1],
            selected: 1,
        })
    }

    /// Everything a layout must keep whatever the state: the chrome inside
    /// the window, no negative sizes, and the page area never moved by an
    /// overlay, a reveal or a notice.
    fn invariants(p: Prefs, s: &WinState, w: f64, h: f64) {
        let g = geometry(p, s, w, h);
        for r in [g.chrome, g.page] {
            assert!(r.w >= 0.0 && r.h >= 0.0, "{p:?} {w}x{h}: {r:?}");
        }
        assert!(g.chrome.x >= 0.0 && g.chrome.y >= 0.0, "{g:?}");
        assert!(
            g.chrome.right() <= w && g.chrome.bottom() <= h,
            "{p:?} {w}x{h}: {g:?}"
        );
        let mut plain = s.clone();
        plain.reveal = false;
        plain.toast = None;
        plain.dropdown_overlay = None;
        plain.switcher = None;
        assert_eq!(
            geometry(p, &plain, w, h).page,
            g.page,
            "{p:?}: the page moved"
        );
        if !g.raised {
            assert!(!g.chrome.overlaps(g.page), "{p:?}: overlap without raising");
        }
    }

    #[test]
    fn standard_strip_over_an_inset_page() {
        let mut s = win(80.0);
        let g = geometry(prefs(Layout::Standard), &s, 1000.0, 700.0);
        assert_eq!(g.chrome, R(0.0, 0.0, 1000.0, 80.0));
        assert_eq!(
            g.page,
            R(
                GAP,
                80.0 + GAP,
                1000.0 - 2.0 * GAP,
                700.0 - 80.0 - 2.0 * GAP
            )
        );
        assert!(!g.raised && g.lights && !g.tucked);
        // Before the chrome reports a height: the default two rows.
        s.chrome_height = 0.0;
        let g = geometry(prefs(Layout::Standard), &s, 1000.0, 700.0);
        assert_eq!(g.chrome.h, DEFAULT_CHROME_HEIGHT);
        // Revealing means nothing when nothing is tucked away.
        s.reveal = true;
        s.toast = Some((200.0, 40.0));
        assert_eq!(geometry(prefs(Layout::Standard), &s, 1000.0, 700.0), g);
    }

    #[test]
    fn compact_is_a_shorter_strip() {
        let s = win(32.0);
        let g = geometry(prefs(Layout::Compact), &s, 1000.0, 700.0);
        assert_eq!(g.chrome, R(0.0, 0.0, 1000.0, 32.0));
        assert_eq!(g.page, R(GAP, 40.0, 984.0, 652.0));
        assert!(!g.raised && g.lights);
    }

    #[test]
    fn overlays_grow_the_chrome_over_the_page() {
        for p in [prefs(Layout::Standard), prefs(Layout::Compact)] {
            let mut s = win(80.0);
            s.dropdown_overlay = Some((600.0, 500.0));
            let g = geometry(p, &s, 1000.0, 700.0);
            // Never narrower than the strip; raised above the page.
            assert_eq!(g.chrome, R(0.0, 0.0, 1000.0, 500.0));
            assert!(g.raised);
            s.dropdown_overlay = Some((2000.0, 5000.0));
            assert_eq!(
                geometry(p, &s, 1000.0, 700.0).chrome,
                R(0.0, 0.0, 1000.0, 700.0)
            );
            s.dropdown_overlay = None;
            s.switcher = switcher();
            let g = geometry(p, &s, 1000.0, 700.0);
            assert_eq!(g.chrome, R(0.0, 0.0, 1000.0, 700.0));
            assert!(g.raised && g.lights);
        }
    }

    #[test]
    fn sidebar_column_and_its_overlays() {
        let mut s = win(80.0);
        let p = prefs(Layout::Sidebar);
        let g = geometry(p, &s, 1000.0, 700.0);
        assert_eq!(g.chrome, R(0.0, 0.0, SIDEBAR_WIDTH, 700.0));
        assert_eq!(
            g.page,
            R(
                SIDEBAR_WIDTH + GAP,
                GAP,
                1000.0 - SIDEBAR_WIDTH - 2.0 * GAP,
                700.0 - 2.0 * GAP
            )
        );
        assert!(!g.raised && g.lights && !g.tucked);
        // The dropdown grows it in width only.
        s.dropdown_overlay = Some((600.0, 300.0));
        let g = geometry(p, &s, 1000.0, 700.0);
        assert_eq!(g.chrome, R(0.0, 0.0, 600.0, 700.0));
        assert!(g.raised);
    }

    #[test]
    fn collapsed_sidebar_is_a_rail_that_floats_out() {
        let mut s = win(80.0);
        let p = Prefs {
            layout: Layout::Sidebar,
            collapsed: true,
            ..Default::default()
        };
        let g = geometry(p, &s, 1000.0, 700.0);
        assert_eq!(g.chrome, R(0.0, 0.0, RAIL_WIDTH, 700.0));
        assert_eq!(
            g.page,
            R(
                RAIL_WIDTH + GAP,
                GAP,
                1000.0 - RAIL_WIDTH - 2.0 * GAP,
                684.0
            )
        );
        // The lights need 78px: hidden with the rail.
        assert!(g.tucked && !g.lights && !g.raised);
        // Hover: the whole sidebar floats over the page, lights back.
        s.reveal = true;
        let r = geometry(p, &s, 1000.0, 700.0);
        assert_eq!(r.chrome, R(0.0, 0.0, SIDEBAR_WIDTH + FLOAT_MARGIN, 700.0));
        assert_eq!(r.page, g.page, "the page doesn't move");
        assert!(r.raised && r.lights && !r.tucked);
        // Notices stay inside the rail (no zen toast box).
        s.reveal = false;
        s.toast = Some((240.0, 52.0));
        assert_eq!(geometry(p, &s, 1000.0, 700.0).chrome, g.chrome);
    }

    #[test]
    fn zen_hides_the_chrome_in_the_frame_edge() {
        let mut s = win(80.0);
        let p = prefs(Layout::Zen);
        let g = geometry(p, &s, 1000.0, 700.0);
        // The page fills the window inside the frame; the chrome is the
        // top edge of the frame, touching nothing.
        assert_eq!(g.page, R(GAP, GAP, 1000.0 - 2.0 * GAP, 700.0 - 2.0 * GAP));
        assert_eq!(g.chrome, R(0.0, 0.0, 1000.0, GAP));
        assert!(g.tucked && !g.lights && !g.raised);
        // Revealed: the strip's full height floats over the page.
        s.reveal = true;
        let r = geometry(p, &s, 1000.0, 700.0);
        assert_eq!(r.chrome, R(0.0, 0.0, 1000.0, 80.0 + FLOAT_MARGIN));
        assert_eq!(r.page, g.page, "the page doesn't move or reflow");
        assert!(r.raised && r.lights && !r.tucked);
        // …and the dropdown / switcher grow from there.
        s.dropdown_overlay = Some((700.0, 420.0));
        assert_eq!(
            geometry(p, &s, 1000.0, 700.0).chrome,
            R(0.0, 0.0, 1000.0, 420.0)
        );
        s.dropdown_overlay = None;
        s.switcher = switcher();
        assert_eq!(
            geometry(p, &s, 1000.0, 700.0).chrome,
            R(0.0, 0.0, 1000.0, 700.0)
        );
        // The switcher alone (⌃⇥ while hidden) doesn't bring the lights.
        s.reveal = false;
        let sw = geometry(p, &s, 1000.0, 700.0);
        assert!(sw.raised && !sw.lights);
    }

    #[test]
    fn zen_notice_is_a_box_top_centre() {
        let mut s = win(80.0);
        let p = prefs(Layout::Zen);
        s.toast = Some((240.0, 52.0));
        let g = geometry(p, &s, 1000.0, 700.0);
        assert_eq!(g.chrome, R(380.0, 0.0, 240.0, 52.0));
        assert!(g.raised && !g.lights && g.tucked);
        // Revealed chrome shows notices itself.
        s.reveal = true;
        assert_eq!(
            geometry(p, &s, 1000.0, 700.0).chrome,
            R(0.0, 0.0, 1000.0, 96.0)
        );
        // A notice wider than the window is clamped into it.
        s.reveal = false;
        s.toast = Some((900.0, 52.0));
        assert_eq!(
            geometry(p, &s, 600.0, 400.0).chrome,
            R(0.0, 0.0, 600.0, 52.0)
        );
    }

    #[test]
    fn zen_over_the_sidebar_uses_the_left_edge() {
        let mut s = win(80.0);
        let p = Prefs {
            layout: Layout::Zen,
            zen_from: Layout::Sidebar,
            collapsed: true, // zen reveals the full sidebar regardless
        };
        let g = geometry(p, &s, 1000.0, 700.0);
        assert_eq!(g.chrome, R(0.0, 0.0, GAP, 700.0));
        assert_eq!(g.page, R(GAP, GAP, 984.0, 684.0));
        assert!(g.tucked && !g.lights && !g.raised);
        s.reveal = true;
        let r = geometry(p, &s, 1000.0, 700.0);
        assert_eq!(r.chrome, R(0.0, 0.0, SIDEBAR_WIDTH + FLOAT_MARGIN, 700.0));
        assert_eq!(r.page, g.page);
        assert!(r.raised && r.lights);
        // Zen from compact: a top edge, revealing the one-row strip.
        let c = Prefs {
            zen_from: Layout::Compact,
            ..p
        };
        let mut s = win(32.0);
        assert_eq!(
            geometry(c, &s, 1000.0, 700.0).chrome,
            R(0.0, 0.0, 1000.0, GAP)
        );
        s.reveal = true;
        assert_eq!(
            geometry(c, &s, 1000.0, 700.0).chrome,
            R(0.0, 0.0, 1000.0, 48.0)
        );
    }

    #[test]
    fn full_screen_keeps_the_frame_and_leaves_the_lights_to_macos() {
        for layout in Layout::ALL {
            for collapsed in [false, true] {
                let p = Prefs {
                    layout,
                    collapsed,
                    ..Default::default()
                };
                let windowed = win(80.0);
                let mut full = win(80.0);
                full.fullscreen = true;
                let (a, b) = (
                    geometry(p, &windowed, 1440.0, 900.0),
                    geometry(p, &full, 1440.0, 900.0),
                );
                assert_eq!((a.chrome, a.page, a.raised), (b.chrome, b.page, b.raised));
                // macOS shows them with the menu bar in full screen.
                assert!(b.lights, "{p:?}");
            }
        }
    }

    #[test]
    fn tiny_windows_never_go_negative() {
        let sizes = [
            (480.0, 320.0),
            (300.0, 50.0),
            (200.0, 120.0),
            (0.0, 0.0),
            (8.0, 8.0),
        ];
        for layout in Layout::ALL {
            for zen_from in [Layout::Standard, Layout::Compact, Layout::Sidebar] {
                for collapsed in [false, true] {
                    let p = Prefs {
                        layout,
                        zen_from,
                        collapsed,
                    };
                    for (w, h) in sizes {
                        for app_mode in [false, true] {
                            let mut s = win(102.0);
                            s.app_mode = app_mode;
                            invariants(p, &s, w, h);
                            s.reveal = true;
                            invariants(p, &s, w, h);
                            s.toast = Some((300.0, 52.0));
                            s.reveal = false;
                            invariants(p, &s, w, h);
                            s.dropdown_overlay = Some((640.0, 480.0));
                            invariants(p, &s, w, h);
                            s.switcher = switcher();
                            invariants(p, &s, w, h);
                        }
                    }
                }
            }
        }
        // The 480px minimum window with the sidebar still has a page.
        let g = geometry(prefs(Layout::Sidebar), &win(80.0), 480.0, 320.0);
        assert_eq!(g.page.w, 480.0 - SIDEBAR_WIDTH - 2.0 * GAP);
    }

    #[test]
    fn app_mode_ignores_the_layout() {
        let mut s = WinState {
            chrome_height: 32.0,
            app_mode: true,
            ..Default::default()
        };
        for layout in Layout::ALL {
            for collapsed in [false, true] {
                let p = Prefs {
                    layout,
                    collapsed,
                    ..Default::default()
                };
                s.reveal = true;
                s.toast = Some((200.0, 40.0));
                let g = geometry(p, &s, 1000.0, 700.0);
                assert_eq!(g.chrome, R(0.0, 0.0, 1000.0, 32.0));
                assert_eq!(g.page, R(0.0, 32.0, 1000.0, 668.0));
                assert!(g.lights && !g.tucked && !g.raised);
            }
        }
        s.reveal = false;
        s.toast = None;
        // The find bar makes the chrome taller; the page moves down.
        s.chrome_height = 70.0;
        let g = geometry(Prefs::default(), &s, 1000.0, 700.0);
        assert_eq!((g.page.y, g.page.h), (70.0, 630.0));
        // A tiny window never gets a negative page.
        let g = geometry(Prefs::default(), &s, 300.0, 50.0);
        assert_eq!((g.chrome.h, g.page.h), (50.0, 0.0));
    }

    #[test]
    fn layout_changes() {
        let std = prefs(Layout::Standard);
        // Toggle Toolbar: into zen revealing the current layout, and back.
        for from in [Layout::Standard, Layout::Compact, Layout::Sidebar] {
            let p = Prefs {
                collapsed: true,
                ..prefs(from)
            };
            let z = p.toggled_toolbar();
            assert_eq!(
                (z.layout, z.zen_from, z.collapsed),
                (Layout::Zen, from, true)
            );
            assert_eq!(z.shape(), from);
            // Back out to the same layout; zen remembers what it revealed.
            assert_eq!(
                z.toggled_toolbar(),
                Prefs {
                    zen_from: from,
                    ..p
                }
            );
        }
        // Picking zen again keeps what it reveals.
        let z = prefs(Layout::Sidebar).with_layout(Layout::Zen);
        assert_eq!(z.with_layout(Layout::Zen).zen_from, Layout::Sidebar);
        assert!(z.vertical() && z.tucked());
        // ⇧⌘S: to the sidebar and back to the strip layout last used.
        let v = std.toggled_vertical(Layout::Standard);
        assert_eq!(v.layout, Layout::Sidebar);
        assert_eq!(v.toggled_vertical(Layout::Compact).layout, Layout::Compact);
        assert_eq!(
            v.toggled_vertical(Layout::Standard).layout,
            Layout::Standard
        );
        // …in zen it flips what zen reveals.
        let zv = std
            .with_layout(Layout::Zen)
            .toggled_vertical(Layout::Standard);
        assert_eq!((zv.layout, zv.zen_from), (Layout::Zen, Layout::Sidebar));
        // Only zen and the collapsed sidebar tuck the chrome away.
        assert!(!std.tucked() && !prefs(Layout::Compact).tucked());
        assert!(!prefs(Layout::Sidebar).tucked());
        assert!(Prefs {
            collapsed: true,
            ..prefs(Layout::Sidebar)
        }
        .tucked());
        // A zen_from of zen (hand-edited file) means standard.
        let bad = Prefs {
            layout: Layout::Zen,
            zen_from: Layout::Zen,
            collapsed: false,
        };
        assert_eq!(bad.shape(), Layout::Standard);
    }

    #[test]
    fn layout_ids_round_trip_and_read_leniently() {
        for l in Layout::ALL {
            assert_eq!(Layout::from_id(l.id()), Some(l));
            assert_eq!(Layout::from_action(l.action()), Some(l));
            assert_eq!(
                serde_json::to_string(&l).unwrap(),
                format!("\"{}\"", l.id())
            );
        }
        #[derive(serde::Deserialize)]
        struct T {
            #[serde(deserialize_with = "Layout::lenient")]
            l: Layout,
        }
        let read = |j: &str| serde_json::from_str::<T>(j).unwrap().l;
        assert_eq!(read(r#"{"l":"zen"}"#), Layout::Zen);
        assert_eq!(read(r#"{"l":"floating"}"#), Layout::Standard);
        assert_eq!(read(r#"{"l":3}"#), Layout::Standard);
        assert_eq!(read(r#"{"l":null}"#), Layout::Standard);
    }

    /// The chrome is told these numbers at launch; styles.css keeps the same
    /// ones as fallbacks for the first paint.
    #[test]
    fn css_fallbacks_match() {
        let css = include_str!("../../src/styles.css");
        assert!(css.contains(&format!("--sidebar-w: {SIDEBAR_WIDTH}px;")));
        assert!(css.contains(&format!("--rail-w: {RAIL_WIDTH}px;")));
        assert!(css.contains(&format!("--gap: {GAP}px;")));
        let q = chrome_query();
        assert!(q.contains("sidebar=256") && q.contains("rail=52") && q.contains("gap=8"));
    }
}
