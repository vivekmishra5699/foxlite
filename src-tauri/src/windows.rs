//! Browser windows: create (startup / ⌘N / a tab dragged out), close, and
//! remember where they were.
//!
//! Every window is the same thing: an overlay-title-bar `Window` holding one
//! chrome webview (tab strip + toolbar) and the webviews of its tabs. The
//! first window keeps the historical labels `main` / `chrome`; later ones are
//! `win-N` / `chrome-N`.
//!
//! Closing a window tears its tabs down the same careful way closing a tab
//! does (`tabs::teardown_window_tabs`) — wry would otherwise leak each page's
//! WebContent process — and only then destroys the window.

use std::sync::Mutex;

use tauri::{
    webview::WebviewBuilder, AppHandle, LogicalPosition, LogicalSize, Manager, WebviewUrl, Window,
};

use crate::state::{self, Tab};
use crate::store::{self, SessionWindow, Settings, WindowFrame};
use crate::{layout, native, profiles, tabs};

/// Default inner size of a new window (logical px).
const DEFAULT_SIZE: (f64, f64) = (1200.0, 800.0);

/// Offset of a new window from the one it was opened from.
const CASCADE: f64 = 26.0;

/// Window appearance: frosted vs opaque is decided once at startup (the
/// vibrancy material can't be swapped on a live window); `dark` is the theme
/// as resolved, kept current by `set_frame_dark`.
#[derive(Clone, Copy)]
pub struct Look {
    pub opaque: bool,
    pub dark: bool,
}

/// Is the window drawn as a plain opaque frame: the "Reduce transparency"
/// setting, macOS's own accessibility preference, or a platform without
/// vibrancy?
pub fn reduce_transparency(settings: &Settings) -> bool {
    !cfg!(target_os = "macos")
        || settings.reduce_transparency
        || native::system_reduce_transparency()
}

/// Whether the theme setting comes out dark. "system" asks macOS for its
/// appearance right now; later flips reach us from the chrome, which sees
/// them as `prefers-color-scheme` (`set_frame_dark`).
pub fn theme_dark(theme: &str) -> bool {
    match theme {
        "light" => false,
        "system" => native::system_dark(),
        _ => true,
    }
}

/// Windows: pages are told Foxlite's theme (`prefers-color-scheme`), like in
/// other browsers, and WebView2's own menus and scroll bars follow it. (On a
/// Mac pages get the system's.)
#[cfg(windows)]
pub fn tell_theme(app: &AppHandle, theme: &str) {
    app.set_theme((theme != "system").then(|| {
        if theme_dark(theme) {
            tauri::Theme::Dark
        } else {
            tauri::Theme::Light
        }
    }));
}

/// The theme as last resolved (the startup look until a chrome reports).
pub fn look_dark(app: &AppHandle) -> bool {
    match app.try_state::<Mutex<Look>>() {
        Some(l) => l.lock().unwrap_or_else(|e| e.into_inner()).dark,
        None => theme_dark(&store::lock(app).settings.theme),
    }
}

/// A chrome resolved the theme as `dark` (`set_chrome_style`: the theme
/// setting changed, or macOS switched appearance under "system"). Remember
/// it and repaint what is painted in the solid frame colour: with reduced
/// transparency, every window and its chrome; and the frosted internal
/// pages, which use that colour under their content when transparency is
/// reduced. (Every window's chrome reports; only the first change acts.)
pub fn set_frame_dark(app: &AppHandle, dark: bool) {
    let Some(look) = app.try_state::<Mutex<Look>>() else {
        return;
    };
    let opaque = {
        let mut l = look.lock().unwrap_or_else(|e| e.into_inner());
        if l.dark == dark {
            return;
        }
        l.dark = dark;
        l.opaque
    };
    let pages_opaque = reduce_transparency(&store::lock(app).settings);
    if !opaque && !pages_opaque {
        return;
    }
    let (frames, pages) = {
        let state = state::lock(app);
        let frames: Vec<(String, String)> = state
            .windows
            .iter()
            .map(|w| (w.label.clone(), w.chrome.clone()))
            .collect();
        let pages: Vec<String> = state
            .all_tabs()
            .filter(|t| tabs::is_frosted_page(&t.url, &t.page))
            .map(Tab::label)
            .collect();
        (frames, pages)
    };
    let color = Some(tabs::frame_color(dark));
    if opaque {
        for (window, chrome) in &frames {
            if let Some(w) = app.get_window(window) {
                let _ = w.set_background_color(color);
                paint_title_bar(&w, dark);
            }
            // (Windows: see-through, see `add_chrome`.)
            if let Some(v) = app.get_webview(chrome).filter(|_| !cfg!(windows)) {
                let _ = v.set_background_color(color);
            }
        }
    }
    // (Windows: see-through as well.)
    if pages_opaque && !cfg!(windows) {
        for label in &pages {
            if let Some(v) = app.get_webview(label) {
                let _ = v.set_background_color(color);
            }
        }
    }
}

/// `create_window_in` the focused window's profile (the built-in one when
/// there is no window).
pub fn create_window(app: &AppHandle, frame: Option<WindowFrame>) -> Option<String> {
    let profile = state::lock(app).focused().map(|w| w.profile);
    create_window_in(app, frame, profile.unwrap_or(profiles::DEFAULT))
}

/// Open a new window of `profile` — at `frame` if given (and still on a
/// screen), else cascaded from the focused window. Returns its label. The
/// window has no tabs yet: the caller adds them. `None` also when that
/// profile can't be used (deleted, or macOS is too old for its data store):
/// never a window with another profile's logins instead.
pub fn create_window_in(
    app: &AppHandle,
    frame: Option<WindowFrame>,
    profile: u64,
) -> Option<String> {
    let store_id = profiles::resolve(app, profile)?;
    let look = *app
        .state::<Mutex<Look>>()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // An installed web app has exactly one window.
    if crate::webapp::active() && !state::lock(app).windows.is_empty() {
        return None;
    }
    let frame = frame
        .filter(|f| on_screen(app, f))
        .or_else(|| cascaded(app));
    let (label, chrome) = state::lock(app).add_window();
    let bookmarks_bar = crate::bookmarks::bar_shown(&store::lock(app));
    {
        let mut state = state::lock(app);
        let prefs = state.layout;
        if let Some(w) = state.win_mut(&label) {
            // Before any webview of it is built.
            w.profile = profile;
            w.store_id = store_id;
            if crate::webapp::active() {
                w.app_mode = true;
                w.chrome_height = crate::webapp::APP_CHROME_HEIGHT;
            } else {
                // The layout's strip height until the chrome measures its
                // own (a compact window must not start at the standard one).
                w.chrome_height = layout::initial_strip_height(prefs, bookmarks_bar);
            }
        }
    }
    if let Some(w) = state::lock(app).win_mut(&label) {
        w.frame = frame;
    }
    let window = match build_window(app, &label, frame, look) {
        Ok(w) => w,
        Err(e) => {
            crate::dbg_log!("could not create window {label}: {e}");
            state::lock(app).windows.retain(|w| w.label != label);
            return None;
        }
    };
    if let Err(e) = add_chrome(app, &window, &chrome, look) {
        crate::dbg_log!("could not create chrome for {label}: {e}");
    }
    // JS dialogs, ⌘/middle-click → new tab, window.close() for pop-ups.
    // Once, here: after the first chrome (whose delegates show us wry's
    // classes) and before the first tab (which must see the new methods).
    crate::install_page_hooks(app, &chrome);
    note_frame(app, &window);
    watch_window(app, &window);
    state::lock(app).note_focus(&label);
    Some(label)
}

/// The one window of a headless Foxlite (`headless`): never shown, and with
/// nothing in it but the pages.
pub fn open_unseen(app: &AppHandle) {
    let (label, chrome) = state::lock(app).add_window();
    let (w, h) = crate::headless::SIZE;
    let window = tauri::window::WindowBuilder::new(app, &label)
        .title("Foxlite")
        .inner_size(w, h)
        .visible(false)
        .focused(false)
        .skip_taskbar(true)
        .build();
    let window = match window {
        Ok(window) => window,
        Err(e) => {
            crate::dbg_log!("no window for the pages: {e}");
            state::lock(app).windows.clear();
            return;
        }
    };
    // (A Mac's page hooks are learned from a web view that is there before
    // the first page: an empty one, where a window has its tab bar.)
    if !cfg!(windows) {
        let empty = WebviewUrl::External("about:blank".parse().expect("about:blank parses"));
        let view = WebviewBuilder::new(&chrome, empty).incognito(true);
        let (at, size) = (LogicalPosition::new(0.0, 0.0), LogicalSize::new(1.0, 1.0));
        if let Err(e) = window.add_child(view, at, size) {
            crate::dbg_log!("no web view for the page hooks: {e}");
        }
    }
    crate::install_page_hooks(app, &chrome);
}

/// A window of `profile` to open something in: the focused one if it is
/// that profile's, else its most recently used one, else a new one (without
/// tabs yet).
pub fn window_for(app: &AppHandle, profile: u64) -> Option<String> {
    let open = state::lock(app)
        .window_in_profile(profile)
        .map(|w| w.label.clone());
    open.or_else(|| create_window_in(app, None, profile))
}

/// ⌘N: a new window with a home tab, in the focused window's profile.
pub fn new_window(app: &AppHandle) {
    if let Some(label) = create_window(app, None) {
        tabs::open_home_in(app, &label, false);
    }
}

/// File ▸ New Window in Profile: a new window of `profile` with a home tab.
pub fn new_window_in(app: &AppHandle, profile: u64) -> Option<String> {
    let label = create_window_in(app, None, profile)?;
    tabs::open_home_in(app, &label, false);
    Some(label)
}

/// Recreate a window of the last session (tabs lazily, see
/// `tabs::open_restored`), in its profile — or not at all when that is gone.
pub fn restore_window(app: &AppHandle, session: SessionWindow) {
    if let Some(label) = create_window_in(app, session.frame, session.profile) {
        tabs::open_restored(app, &label, session);
    }
}

/// Close window `label` (its tabs are torn down first). Deferred to the next
/// run-loop turn: callers are often inside an IPC or menu callout.
pub fn close_window(app: &AppHandle, label: &str) {
    let label = label.to_string();
    tabs::defer_main(app, move |app| {
        if let Some(window) = app.get_window(&label) {
            let _ = window.close(); // → CloseRequested → `on_close`
        }
    });
}

/// What moves between windows: a tab with its split partner (the pair goes
/// together, split and ratio included), or a whole tab group.
#[derive(Clone, Copy)]
enum Moving {
    Unit(usize),
    Group(u64),
}

/// "Move Tab to New Window" (tab menu) — the new window opens cascaded.
pub fn move_tab_to_new_window(app: &AppHandle, id: usize) {
    move_to(app, Moving::Unit(id), None, None, None, None);
}

/// "Move Group to New Window" (group chip menu).
pub fn move_group_to_new_window(app: &AppHandle, gid: u64) {
    move_to(app, Moving::Group(gid), None, None, None, None);
}

/// A frame for a window torn off at screen point (`x`, `y`), as big as the
/// window `source` it came from.
fn torn_frame(app: &AppHandle, source: Option<String>, x: f64, y: f64) -> WindowFrame {
    let size = {
        let state = state::lock(app);
        source
            .and_then(|w| state.win(&w).and_then(|w| w.frame))
            .map(|f| (f.w, f.h))
            .unwrap_or(DEFAULT_SIZE)
    };
    WindowFrame {
        x: (x - 80.0).max(0.0),
        y: (y - 20.0).max(0.0),
        w: size.0,
        h: size.1,
        maximized: false,
    }
}

/// Was the tab drag that just ended cancelled (Esc) rather than dropped?
/// WebKit reports both the same way — "taken by nothing" — and the chrome
/// tears a tab off for that. A drop is a mouse-up, so a button still held
/// (or Esc still down) when the chrome asks means it was Esc.
#[cfg(target_os = "macos")]
fn drag_cancelled() -> bool {
    use objc2::{class, msg_send};
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
    }
    const COMBINED_SESSION_STATE: i32 = 0;
    const VK_ESCAPE: u16 = 0x35;
    // SAFETY: class methods / a C function reading global input state.
    let buttons: usize = unsafe { msg_send![class!(NSEvent), pressedMouseButtons] };
    buttons & 1 != 0 || unsafe { CGEventSourceKeyState(COMBINED_SESSION_STATE, VK_ESCAPE) }
}

#[cfg(windows)]
use crate::win::system::drag_cancelled;

#[cfg(not(any(target_os = "macos", windows)))]
fn drag_cancelled() -> bool {
    false
}

/// A tab was dragged out of the strip and dropped outside any window: give
/// it a window of its own whose top-left is near the drop point (screen
/// logical px).
pub fn tear_off(app: &AppHandle, id: usize, x: f64, y: f64) {
    if drag_cancelled() {
        return;
    }
    let source = state::lock(app).window_of(id);
    let frame = torn_frame(app, source, x, y);
    move_to(app, Moving::Unit(id), None, Some(frame), None, None);
}

/// A group chip was dragged out of every window.
pub fn tear_off_group(app: &AppHandle, gid: u64, x: f64, y: f64) {
    if drag_cancelled() {
        return;
    }
    let source = group_window(app, gid);
    let frame = torn_frame(app, source, x, y);
    move_to(app, Moving::Group(gid), None, Some(frame), None, None);
}

/// A tab from another window was dropped on window `target`'s strip before
/// tab `before` (`None` = the end), into group `group` of that window.
pub fn adopt_unit(
    app: &AppHandle,
    id: usize,
    target: &str,
    before: Option<usize>,
    group: Option<u64>,
) {
    move_to(
        app,
        Moving::Unit(id),
        Some(target.to_string()),
        None,
        before,
        group,
    );
}

/// A group chip from another window was dropped on window `target`'s strip.
pub fn adopt_group(app: &AppHandle, gid: u64, target: &str, before: Option<usize>) {
    move_to(
        app,
        Moving::Group(gid),
        Some(target.to_string()),
        None,
        before,
        None,
    );
}

/// The window holding group `gid`.
fn group_window(app: &AppHandle, gid: u64) -> Option<String> {
    state::lock(app)
        .windows
        .iter()
        .find(|w| w.group(gid).is_some())
        .map(|w| w.label.clone())
}

/// Move a tab unit or a group into window `target` (a new window when
/// `None`, placed at `frame`), before tab `before` there, a unit into group
/// `into` there. The pages keep running: their webviews are re-parented,
/// not reloaded. A window left without tabs closes.
///
/// Every move between windows comes through here, so this is where tabs are
/// kept in their profile: a new window is one of the same profile, and a
/// window of another one refuses them (they stay where they are).
fn move_to(
    app: &AppHandle,
    what: Moving,
    target: Option<String>,
    frame: Option<WindowFrame>,
    before: Option<usize>,
    into: Option<u64>,
) {
    let source = match what {
        Moving::Unit(id) => state::lock(app).window_of(id),
        Moving::Group(gid) => group_window(app, gid),
    };
    let Some(source) = source else {
        return;
    };
    if target.as_deref() == Some(source.as_str()) {
        return;
    }
    let (from, to) = {
        let state = state::lock(app);
        let profile = |label: &str| state.win(label).map(|w| w.profile);
        (profile(&source), target.as_deref().map(profile))
    };
    let Some(from) = from else {
        return;
    };
    if let Some(to) = to {
        if !to.is_some_and(|to| profiles::may_move(from, to)) {
            crate::dbg_log!("move refused: {source} and {target:?} are different profiles");
            if let Some(target) = &target {
                profiles::notice(app, target, "Tabs stay in the profile they were opened in");
            }
            return;
        }
    }
    // A new window for everything a window has is pointless.
    let everything = state::lock(app).win(&source).is_some_and(|w| {
        let n = match what {
            Moving::Unit(id) => w.unit_of(id).len(),
            Moving::Group(gid) => w.group_members(gid).len(),
        };
        n == w.tabs.len()
    });
    if target.is_none() && everything {
        return;
    }
    let Some(target) = target.or_else(|| create_window_in(app, frame, from)) else {
        return;
    };
    let (moved, focus, source_empty, source_visible) = {
        let mut state = state::lock(app);
        let Some(w) = state.win_mut(&source) else {
            return;
        };
        let was_active = w.active_tab().map(|t| t.id);
        let (tabs, splits, group, focus) = match what {
            Moving::Unit(id) => {
                let Some((tabs, split)) = w.take_unit(id) else {
                    return;
                };
                (tabs, split.into_iter().collect(), None, id)
            }
            Moving::Group(gid) => {
                let Some((g, tabs, splits)) = w.take_group(gid) else {
                    return;
                };
                // The group's tab that was in front, else its first.
                let focus = was_active
                    .filter(|a| tabs.iter().any(|t| t.id == *a))
                    .or_else(|| tabs.first().map(|t| t.id))
                    .unwrap_or_default();
                (tabs, splits, Some(g), focus)
            }
        };
        let info = (w.tabs.is_empty(), w.visible_ids());
        let moved: Vec<(String, bool)> = tabs.iter().map(|t| (t.label(), t.discarded)).collect();
        let Some(t) = state.win_mut(&target) else {
            return;
        };
        t.deactivate_current();
        t.adopt(tabs, splits, group, before, into);
        (moved, focus, info.0, info.1)
    };
    for (label, discarded) in moved {
        if discarded {
            continue;
        }
        if let (Some(view), Some(window)) = (app.get_webview(&label), app.get_window(&target)) {
            let _ = view.reparent(&window);
            native::inspector_dock_reparent(&view);
            // Its frame belongs to the old window: lay it out afresh.
            layout::forget(app, &label);
        }
    }
    if let Some(window) = app.get_window(&target) {
        to_front(&window);
    }
    state::lock(app).focused = target;
    layout::relayout(app);
    tabs::select_tab(app, focus);
    if source_empty {
        close_window(app, &source);
    } else {
        for id in source_visible {
            tabs::wake(app, id);
        }
    }
    tabs::emit_current(app);
}

// ---- window construction ----------------------------------------------------

/// Overlay title bar: the webviews fill the whole window (no native title
/// bar stealing height); the traffic lights float over our tab bar,
/// Arc/Helium-style, and so do the window's buttons on Windows
/// (`win::frame`). On a Mac, by default the window is transparent with a macOS
/// vibrancy material, so the chrome strip and the margins around the
/// floating page become frosted glass (the Zen look). With "reduce
/// transparency" (our setting or the OS accessibility preference) the window
/// is a plain opaque frame — no continuous blur/compositing work.
fn build_window(
    app: &AppHandle,
    label: &str,
    frame: Option<WindowFrame>,
    look: Look,
) -> tauri::Result<Window> {
    let (w, h) = frame.map_or(DEFAULT_SIZE, |f| (f.w, f.h));
    // A web app's window is titled with its name (Window menu, Mission
    // Control); the page title replaces it as pages load.
    let title = crate::webapp::app_name().unwrap_or_else(|| "Foxlite".into());
    #[allow(unused_mut)]
    let mut b = tauri::window::WindowBuilder::new(app, label)
        .title(title)
        .inner_size(w, h)
        .min_inner_size(480.0, 320.0);
    b = match frame {
        Some(f) => b.position(f.x, f.y),
        None => b.center(),
    };
    #[cfg(windows)]
    if frame.is_some_and(|f| f.maximized) {
        b = b.maximized(true);
    }
    #[cfg(target_os = "macos")]
    {
        b = b
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true);
        if !look.opaque {
            use tauri::window::{Effect, EffectState, EffectsBuilder};
            b = b.transparent(true).effects(
                EffectsBuilder::new()
                    .effect(Effect::HudWindow)
                    .state(EffectState::Active)
                    .build(),
            );
        }
    }
    if look.opaque {
        b = b.background_color(tabs::frame_color(look.dark));
    }
    let window = b.build()?;
    #[cfg(windows)]
    if let Ok(hwnd) = window.hwnd() {
        crate::win::apps::dress(hwnd);
        crate::win::frame::take_title_bar(hwnd);
        crate::win::system::fit_on_screen(hwnd);
    }
    paint_title_bar(&window, look.dark);
    Ok(window)
}

/// Bring `window` to the front. (Tauri's own way types an Alt key when
/// Windows says no, and the program in front gets it.)
pub fn to_front(window: &Window) {
    #[cfg(windows)]
    if let Ok(hwnd) = window.hwnd() {
        crate::win::system::to_front(hwnd);
    }
    #[cfg(not(windows))]
    let _ = window.set_focus();
}

/// What Windows still draws of the title bar (its edge, and all of it for a
/// moment as the window opens): in the frame's colour.
#[cfg_attr(not(windows), allow(unused_variables))]
fn paint_title_bar(window: &Window, dark: bool) {
    #[cfg(windows)]
    if let Ok(hwnd) = window.hwnd() {
        crate::win::system::paint_title_bar(hwnd, crate::win::sheet::plain(dark), dark);
        crate::win::frame::repaint();
    }
}

/// Chrome UI across the top. Disable Tauri's native drag-drop handler so HTML5
/// drop events fire in the chrome (lets you drag a link from a page onto the
/// tab bar to open it in a new tab, and tabs between windows).
fn add_chrome(app: &AppHandle, window: &Window, chrome: &str, look: Look) -> tauri::Result<()> {
    let (w, h) = layout::window_size(window).unwrap_or(DEFAULT_SIZE);
    let bookmarks_bar = crate::bookmarks::bar_shown(&store::lock(app));
    let (chrome_pos, chrome_size, prefs, store_id) = {
        let state = state::lock(app);
        let Some(win) = state.win(window.label()) else {
            return Ok(());
        };
        let g = layout::geometry(state.layout, win, w, h).chrome;
        (g.pos(), g.size(), state.layout, win.store_id)
    };
    // The chrome learns the platform (room for the window's own buttons,
    // shortcut glyphs),
    // whether it runs opaque, the dimensions it shares with `layout.rs`
    // (sidebar / rail width, the frame gap), the layout it opens in (so its
    // first measured height is right) and — for an installed web app — that
    // it is the app's title bar, from the query string.
    let query = format!(
        "index.html?os={}{}{}{}{}",
        std::env::consts::OS,
        // (Windows: the window itself is painted: `win::sheet`.)
        if look.opaque && !cfg!(windows) {
            "&opaque=1"
        } else {
            ""
        },
        layout::chrome_query(),
        layout::chrome_prefs_query(prefs, bookmarks_bar),
        crate::webapp::chrome_query()
    );
    let mut builder = WebviewBuilder::new(chrome, WebviewUrl::App(query.into()))
        .disable_drag_drop_handler()
        // Foxlite's own page (`native::INSPECT_OURS`).
        .devtools(cfg!(debug_assertions));
    if let Some(store) = store_id {
        // The chrome fetches site icons: with its own profile's cookies.
        builder = builder.data_store_identifier(store);
    }
    #[cfg(windows)]
    {
        // Profiles are folders here (`win::data_folder`).
        builder = builder
            .data_directory(crate::win::data_folder(app, store_id))
            .additional_browser_args(crate::win::browser_args(app))
            .scroll_bar_style(crate::win::SCROLL_BARS)
            // (In a window that starts minimised it can't take the keyboard,
            // and wouldn't be made at all.)
            .focused(crate::win::system::takes_keyboard(window));
    }
    if cfg!(windows) {
        // The strip paints itself; where the chrome reaches over the page
        // (dropdowns, notices, the switcher) the page must show through.
        builder = builder.transparent(true);
    } else if look.opaque {
        builder = builder.background_color(tabs::frame_color(look.dark));
    } else {
        // Transparent so the window's vibrancy shows through the chrome
        // (frosted-glass tab bar + toolbar); translucent under-page tint.
        builder = builder.transparent(true).background_color(tabs::FRAME_TINT);
    }
    window.add_child(builder, chrome_pos, chrome_size)?;
    layout::note_created(app, chrome, chrome_pos, chrome_size);
    Ok(())
}

/// Window events: keep the layout right on resize, remember the frame,
/// track which window menu commands act on, drop the ⌃⇥ switcher when focus
/// leaves, and close tabs properly when the window closes.
fn watch_window(app: &AppHandle, window: &Window) {
    let h = app.clone();
    let w = window.clone();
    window.on_window_event(move |event| match event {
        tauri::WindowEvent::Resized(_) => {
            #[cfg(windows)]
            crate::win::memory::check_all();
            // Entering / leaving native full screen arrives as a resize.
            layout::note_fullscreen(&h, &w);
            layout::relayout(&h);
            note_frame(&h, &w);
        }
        tauri::WindowEvent::Moved(_) => note_frame(&h, &w),
        tauri::WindowEvent::Focused(true) => {
            state::lock(&h).note_focus(w.label());
            crate::translate::sync_menu(&h);
            crate::webapp::on_focus(&h);
            crate::reopen::sync_menu(&h);
            #[cfg(windows)]
            if let Ok(hwnd) = w.hwnd() {
                crate::win::keys::window_in_front(hwnd);
            }
        }
        tauri::WindowEvent::Focused(false) => {
            tabs::switcher_cancel(&h);
        }
        // Its pages are asked first ("Leave this page?"), then closed
        // properly, then it goes. The last window takes the app with it (its
        // session is kept for "restore tabs"): that is a quit, which asks
        // too (`quit`).
        tauri::WindowEvent::CloseRequested { api, .. } => {
            if state::lock(&h).windows.len() > 1 {
                api.prevent_close();
                request_close(&h, w.label());
            } else if crate::native_privacy::quit_hook_installed() {
                api.prevent_close();
                crate::native_privacy::request_quit();
            }
        }
        tauri::WindowEvent::Destroyed => {
            asking().retain(|a| a.win != w.label());
        }
        _ => {}
    });
}

// ---- closing a window: its pages may object -----------------------------------
// Closing a tab asks its page first (`tabs::close_tab`: WebKit runs
// `beforeunload`, which may put up "Leave this page?"). Closing a window asks
// each of its live web pages the same way, one at a time — so at most one
// question is on screen — and closes the window once every page has agreed
// or not answered in time. "Stay on Page" on any of them keeps the window
// (and every tab in it) open. Quitting asks the pages of all windows the
// same way (`quit`).

/// How long one page may take to answer before it counts as agreeing (a
/// hung page must not keep its window open); a question on screen extends
/// it. As for closing a tab.
const ASK_GRACE: std::time::Duration = std::time::Duration::from_millis(1500);

/// The `Asking::win` of a quit: every window's pages.
const QUIT: &str = "";

/// How many pages may leave a quit without an answer before the rest isn't
/// waited for either: a system in trouble must not take minutes to quit.
const QUIT_GIVES_UP: u32 = 3;

/// A window whose pages are being asked, or the quit.
struct Asking {
    win: String,
    /// Tabs still to ask, in strip order.
    queue: Vec<usize>,
    /// The tab being asked now.
    current: Option<usize>,
    /// Bumped per question, so a stale grace timer does nothing.
    seq: u64,
    /// Pages that didn't answer.
    silent: u32,
}

static ASKING: Mutex<Vec<Asking>> = Mutex::new(Vec::new());

fn asking() -> std::sync::MutexGuard<'static, Vec<Asking>> {
    ASKING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Close window `label` now, without asking its pages (its profile is being
/// deleted, which the owner confirmed). A dialog on it counts as dismissed.
pub fn close_now(app: &AppHandle, label: &str) {
    asking().retain(|a| a.win != label);
    let chrome = state::lock(app).win(label).map(|w| w.chrome.clone());
    if let Some(view) = chrome.and_then(|c| app.get_webview(&c)) {
        native::abort_sheets(&view);
    }
    on_close(app, label);
}

/// The tabs of window `win` whose pages must be asked: live web pages.
fn pages_to_ask(app: &AppHandle, win: &str) -> Vec<usize> {
    let ids: Vec<usize> = state::lock(app)
        .win(win)
        .map(|w| {
            w.tabs
                .iter()
                .filter(|t| !t.discarded && !t.url.is_empty())
                .map(|t| t.id)
                .collect()
        })
        .unwrap_or_default();
    ids.into_iter()
        .filter(|id| app.get_webview(&state::label_for(*id)).is_some())
        .collect()
}

/// Close window `label` (red button, File ▸ Close Window, its last tab
/// gone): ask its pages, then `on_close`.
fn request_close(app: &AppHandle, label: &str) {
    let already = asking().iter().any(|a| a.win == label);
    if already {
        // Asked again while a page is deciding: unless a question is on
        // screen, stop waiting (as for a tab).
        let current = asking()
            .iter()
            .find(|a| a.win == label)
            .and_then(|a| a.current);
        let question = current
            .and_then(|id| app.get_webview(&state::label_for(id)))
            .is_some_and(|v| native::sheet_showing(&v));
        if !question {
            asking().retain(|a| a.win != label);
            on_close(app, label);
        }
        return;
    }
    let queue = pages_to_ask(app, label);
    if queue.is_empty() {
        on_close(app, label);
        return;
    }
    asking().push(Asking {
        win: label.to_string(),
        queue,
        current: None,
        seq: 0,
        silent: 0,
    });
    ask_next(app, label);
}

/// The live web pages of every window, in the order a quit asks them. (An
/// agent's page has no say in it.)
fn pages_to_ask_for_quit(app: &AppHandle) -> Vec<usize> {
    let wins: Vec<String> = {
        let state = state::lock(app);
        state.windows.iter().map(|w| w.label.clone()).collect()
    };
    let mut pages: Vec<usize> = wins.iter().flat_map(|w| pages_to_ask(app, w)).collect();
    let state = state::lock(app);
    pages.retain(|id| state.tab(*id).is_some_and(|t| t.agent.is_none()));
    pages
}

/// Is there a page to ask before Foxlite quits?
pub fn pages_may_object(app: &AppHandle) -> bool {
    !pages_to_ask_for_quit(app).is_empty()
}

/// Ask every page; `quit::pages_agreed` or `quit::stay` hears the outcome.
/// (A window that was closing is part of it now.)
pub fn ask_for_quit(app: &AppHandle) {
    let queue = pages_to_ask_for_quit(app);
    *asking() = vec![Asking {
        win: QUIT.to_string(),
        queue,
        current: None,
        seq: 0,
        silent: 0,
    }];
    ask_next(app, QUIT);
}

/// Every page of `label` was asked and none objects.
fn all_agreed(app: &AppHandle, label: &str) {
    asking().retain(|a| a.win != label);
    if label == QUIT {
        crate::quit::pages_agreed(app);
    } else {
        on_close(app, label);
    }
}

/// Ask the window's next page, or — none left — close the window.
fn ask_next(app: &AppHandle, label: &str) {
    loop {
        let next = {
            let mut all = asking();
            let Some(a) = all.iter_mut().find(|a| a.win == label) else {
                return; // cancelled ("Stay on Page") or already closed
            };
            if a.queue.is_empty() || (label == QUIT && a.silent >= QUIT_GIVES_UP) {
                None
            } else {
                let id = a.queue.remove(0);
                a.current = Some(id);
                a.seq += 1;
                Some((id, a.seq))
            }
        };
        let Some((id, seq)) = next else {
            all_agreed(app, label);
            return;
        };
        // Still in this window, still live? (It may have been moved or put
        // to sleep meanwhile: then there is nothing to ask.)
        let here = state::lock(app)
            .windows
            .iter()
            .filter(|w| label == QUIT || w.label == label)
            .any(|w| w.tabs.iter().any(|t| t.id == id && !t.discarded));
        let Some(view) = app.get_webview(&state::label_for(id)).filter(|_| here) else {
            continue;
        };
        if native::try_close(&view) {
            continue; // nothing running to ask
        }
        arm_ask_grace(app, label.to_string(), id, seq);
        return;
    }
}

fn arm_ask_grace(app: &AppHandle, win: String, id: usize, seq: u64) {
    let h = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(ASK_GRACE);
        let inner = h.clone();
        let _ = h.run_on_main_thread(move || {
            let waiting = asking()
                .iter()
                .any(|a| a.win == win && a.current == Some(id) && a.seq == seq);
            if !waiting {
                return;
            }
            let question = inner
                .get_webview(&state::label_for(id))
                .is_some_and(|v| native::sheet_showing(&v));
            if question {
                arm_ask_grace(&inner, win, id, seq);
            } else {
                crate::dbg_log!("window {win:?}: tab {id} did not answer — closing anyway");
                if let Some(a) = asking().iter_mut().find(|a| a.win == win) {
                    a.silent += 1;
                }
                ask_next(&inner, &win);
            }
        });
    });
}

/// Tab `id`'s page agreed to close (`webViewDidClose:`): if its window is
/// closing and asked it, go on with the next page (true: handled here, the
/// tab is torn down with its window).
pub fn page_agreed(app: &AppHandle, id: usize) -> bool {
    let win = asking()
        .iter()
        .find(|a| a.current == Some(id))
        .map(|a| a.win.clone());
    let Some(win) = win else {
        return false;
    };
    // (Inside WebKit's delegate callout: carry on from the next turn.)
    tabs::defer_main(app, move |app| ask_next(app, &win));
    true
}

/// "Stay on Page" on tab `id`: if its window was closing, it stays open; if
/// Foxlite was quitting, it goes on.
pub fn page_stayed(id: usize) {
    let quitting = {
        let mut all = asking();
        let of_it = |a: &Asking| a.current == Some(id);
        let quitting = all.iter().any(|a| of_it(a) && a.win == QUIT);
        all.retain(|a| !of_it(a));
        quitting
    };
    if quitting {
        crate::quit::stay();
    }
}

/// Tear down a (non-last) window: its tabs, its chrome, its state, then the
/// window.
fn on_close(app: &AppHandle, label: &str) {
    let chrome = state::lock(app).win(label).map(|w| w.chrome.clone());
    crate::reopen::window_closes(app, label);
    tabs::teardown_window_tabs(app, label);
    // Its split divider / focus ring (native views of its own).
    crate::native_split::forget(label);
    #[cfg(windows)]
    crate::win::corners::forget(label);
    // Its chrome page: wry would leak it running (see `retire_page`).
    let chrome_page = chrome.as_deref().and_then(|c| retire_webview(app, c));
    if let Some(window) = app.get_window(label) {
        native::forget_window(&window, &[]);
    }
    let focus_next = {
        let mut state = state::lock(app);
        state.windows.retain(|w| w.label != label);
        if state.focused == label {
            state.focused = state
                .windows
                .last()
                .map(|w| w.label.clone())
                .unwrap_or_default();
        }
        state.focused.clone()
    };
    tabs::sync_session(app);
    let label = label.to_string();
    tabs::defer_main(app, move |app| {
        #[cfg(windows)]
        native::move_parked(app, &label, &focus_next);
        if let Some(window) = app.get_window(&label) {
            let _ = window.destroy();
        }
        if let Some(page) = chrome_page {
            retire_page(app, page);
        }
        if let Some(window) = app.get_window(&focus_next) {
            to_front(&window);
        }
    });
}

// ---- pages of closed windows ----------------------------------------------------
// wry leaks every WKWebView when its webview closes, page and all: a closed
// window's chrome page, or a closed pop-up's page, would go on running in
// its WebContent process (a pop-up's opener would never see
// `popup.closed`). So they get the tab-teardown treatment: hidden, the Tauri
// webview closed, then — on a later run-loop turn, never inside an IPC or
// menu callout — the page closed through WebKit on a retained reference,
// and its process terminated when no other web view uses it.

/// The first half for webview `label` (still open): hide it, forget what
/// we keep for it, retain its page, close the Tauri webview. Returns the
/// page for `retire_page`.
fn retire_webview(app: &AppHandle, label: &str) -> Option<native::PageHandle> {
    let view = app.get_webview(label)?;
    let _ = view.hide();
    native::forget(label);
    layout::forget(app, label);
    let page = native::retain_page(&view);
    let _ = view.close();
    page
}

/// The second half (from a deferred closure): close the page, and
/// terminate its process if no other web view shares it.
fn retire_page(app: &AppHandle, page: native::PageHandle) {
    let pid = page.pid();
    let shared = pid.is_some_and(|pid| {
        app.webviews()
            .values()
            .any(|v| native::web_process_pid(v) == Some(pid))
    });
    if pid.is_some() && !shared {
        page.terminate_process();
    }
    page.close();
}

/// A pop-up window opened (`tabs::open_popup`): when it goes — red button,
/// ⌘W, the page's own `window.close()` — its page goes with it, so the
/// opener sees `popup.closed` and the page stops running.
pub fn watch_popup(app: &AppHandle, window: &tauri::WebviewWindow) {
    let label = window.label().to_string();
    let page = Mutex::new(native::retain_page(window.as_ref()));
    let h = app.clone();
    window.on_window_event(move |event| {
        // It has a download running: out of sight until that is over.
        #[cfg(windows)]
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            if let Some(w) = h.get_webview_window(&label) {
                if native::park(w.as_ref()) {
                    api.prevent_close();
                    let _ = w.hide();
                    return;
                }
            }
        }
        if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
            // Its status bubble (the window is still there to find it by).
            if let Some(w) = h.get_window(&label) {
                native::forget_window(&w, &[]);
            }
        }
        if !matches!(event, tauri::WindowEvent::Destroyed) {
            return;
        }
        native::forget(&label);
        let page = page.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(page) = page {
            tabs::defer_main(&h, move |app| retire_page(app, page));
        }
    });
}

// ---- frames -----------------------------------------------------------------

/// Record where `window` is (logical outer position + inner size).
fn note_frame(app: &AppHandle, window: &Window) {
    let Some(frame) = frame_of(window) else {
        return;
    };
    // A minimised or full-screen window will be back where it was; so will a
    // maximised one, and it is to be maximised the next time.
    #[cfg(windows)]
    let maximized = {
        let (minimized, maximized) = window
            .hwnd()
            .map(crate::win::system::shown_as)
            .unwrap_or_default();
        if minimized || window.is_fullscreen().unwrap_or(false) {
            return;
        }
        maximized
    };
    #[cfg(not(windows))]
    let maximized = false;
    let changed = {
        let mut state = state::lock(app);
        let before = state.win(window.label()).and_then(|w| w.frame);
        let frame = WindowFrame {
            maximized,
            ..before.filter(|_| maximized).unwrap_or(frame)
        };
        match state.win_mut(window.label()) {
            Some(w) if w.frame != Some(frame) => {
                w.frame = Some(frame);
                true
            }
            _ => false,
        }
    };
    if changed {
        tabs::sync_session(app);
    }
}

fn frame_of(window: &Window) -> Option<WindowFrame> {
    let scale = window.scale_factor().ok()?;
    let pos = window.outer_position().ok()?;
    let size = window.inner_size().ok()?;
    Some(WindowFrame {
        x: pos.x as f64 / scale,
        y: pos.y as f64 / scale,
        w: size.width as f64 / scale,
        h: size.height as f64 / scale,
        maximized: false,
    })
}

/// A new window opened from the focused one sits a little down-right of it.
fn cascaded(app: &AppHandle) -> Option<WindowFrame> {
    let f = state::lock(app).focused().and_then(|w| w.frame)?;
    let next = WindowFrame {
        x: f.x + CASCADE,
        y: f.y + CASCADE,
        ..f
    };
    on_screen(app, &next).then_some(next)
}

/// Is enough of `frame` on some connected screen to grab it (the display it
/// was on may be unplugged)?
fn on_screen(app: &AppHandle, frame: &WindowFrame) -> bool {
    let Ok(monitors) = app.available_monitors() else {
        return true;
    };
    monitors.iter().any(|m| {
        let s = m.scale_factor();
        let (mx, my) = (m.position().x as f64 / s, m.position().y as f64 / s);
        let (mw, mh) = (m.size().width as f64 / s, m.size().height as f64 / s);
        frame_visible(frame, (mx, my, mw, mh))
    })
}

/// At least 100×50 px of the frame's top part overlaps the screen rect
/// (x, y, w, h) — enough to reach the title bar.
fn frame_visible(f: &WindowFrame, (mx, my, mw, mh): (f64, f64, f64, f64)) -> bool {
    let ox = (f.x + f.w).min(mx + mw) - f.x.max(mx);
    let top = f.y.max(my);
    let oy = (f.y + 50.0).min(my + mh) - top;
    ox >= 100.0 && oy >= 40.0 && f.w >= 200.0 && f.h >= 150.0
}

/// Startup: recreate the last session's windows (or one window with a home
/// tab, where the last first window was). A window whose profile is gone
/// stays gone: its tabs were signed in there, not in another profile.
pub fn open_startup_windows(app: &AppHandle, startup: &str, mut session: Vec<SessionWindow>) {
    let first_frame = session.first().and_then(|w| w.frame);
    session.retain(|w| profiles::resolve(app, w.profile).is_some());
    let restore = startup == "restore" && session.iter().any(|w| !w.tabs.is_empty());
    crate::reopen::at_launch(app, &session, restore);
    if restore {
        for w in session.into_iter().filter(|w| !w.tabs.is_empty()) {
            restore_window(app, w);
        }
    } else {
        if let Some(label) = create_window_in(app, first_frame, profiles::DEFAULT) {
            tabs::open_home_in(app, &label, false);
        }
    }
    if state::lock(app).windows.is_empty() {
        // Nothing could be restored: one plain window.
        if let Some(label) = create_window(app, None) {
            tabs::open_home_in(app, &label, false);
        }
    }
    // The first window is the one the user looks at — unless an agent
    // started Foxlite in the background: then nothing comes forward.
    if crate::agent::BACKGROUND_LAUNCH.load(std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let first = state::lock(app).windows.first().map(|w| w.label.clone());
    if let Some(window) = first.and_then(|l| app.get_window(&l)) {
        to_front(&window);
    }
}

/// The window a command came from (the caller's webview's window), made the
/// focused one so the command acts there.
pub fn focus_from(app: &AppHandle, webview: &tauri::Webview) {
    let label = webview.window().label().to_string();
    let mut state = state::lock(app);
    if state.win(&label).is_some() {
        state.focused = label;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_off_screen_are_rejected() {
        let screen = (0.0, 0.0, 1440.0, 900.0);
        let f = |x, y| WindowFrame {
            x,
            y,
            w: 1200.0,
            h: 800.0,
            ..Default::default()
        };
        assert!(frame_visible(&f(100.0, 50.0), screen));
        assert!(
            frame_visible(&f(-1000.0, 50.0), screen),
            "mostly off left, title bar reachable"
        );
        assert!(
            !frame_visible(&f(-1150.0, 50.0), screen),
            "only 50 px on screen"
        );
        assert!(
            !frame_visible(&f(100.0, 1000.0), screen),
            "below the screen"
        );
        assert!(
            !frame_visible(&f(2000.0, 50.0), screen),
            "on an unplugged display"
        );
        let tiny = WindowFrame {
            x: 0.0,
            y: 0.0,
            w: 10.0,
            h: 10.0,
            ..Default::default()
        };
        assert!(!frame_visible(&tiny, screen));
    }
}
