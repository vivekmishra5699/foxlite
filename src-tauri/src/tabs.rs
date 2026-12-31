//! Tab controller: creates/destroys/positions the per-tab page webviews and
//! keeps the chrome UI in sync via `state` events.
//!
//! Each public function takes only the `AppHandle` and locks the shared state
//! internally for short critical sections — it never holds a lock across
//! webview creation, a native call, or an `emit`, so there's no risk of
//! re-entrant deadlock (native callbacks such as KVO fire on the main thread).
//!
//! UI pushes are coalesced: `emit_current` marks the state dirty and one
//! `state` event goes out on the next main-loop turn, however many changes
//! (KVO URL/back/forward, title, load start/finish, favicon…) landed in the
//! meantime.

use std::cell::Cell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[cfg(not(windows))]
use tauri::webview::PageLoadEvent;
use tauri::{
    webview::{NewWindowFeatures, NewWindowResponse, WebviewBuilder},
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, WebviewUrl,
};
use url::Url;

use crate::blocklist;
use crate::layout;
use crate::menu;
use crate::native::{self, NavState};
use crate::native_page;
use crate::page_world;
use crate::state::{self, label_for, Tab, SOURCE_CAP};
use crate::store::{
    self, BookmarkView, Dirty, SessionGroup, SessionSplit, SessionTab, SessionWindow, Settings,
};
use crate::url_util;

/// Under-page tint for transparent (frosted) webviews: what WebKit paints where
/// the page hasn't yet, e.g. freshly exposed area on resize. Translucent frame
/// colour instead of the default black.
pub const FRAME_TINT: tauri::utils::config::Color = tauri::utils::config::Color(22, 21, 25, 110);

/// Opaque frame colours used when transparency is reduced (dark / light).
pub const FRAME_DARK: tauri::utils::config::Color = tauri::utils::config::Color(22, 21, 25, 255);
pub const FRAME_LIGHT: tauri::utils::config::Color =
    tauri::utils::config::Color(236, 235, 241, 255);

/// Solid frame colour for the current theme setting.
pub fn frame_color(dark: bool) -> tauri::utils::config::Color {
    if dark {
        FRAME_DARK
    } else {
        FRAME_LIGHT
    }
}

/// Largest `data:` favicon we keep per tab (bigger ones are ignored — they
/// would be cloned into every `state` event).
const FAVICON_DATA_CAP: usize = 8 * 1024;

/// Snapshot pushed to the chrome UI on every tab change.
#[derive(serde::Serialize, Clone)]
struct UiState {
    tabs: Vec<Tab>,
    active: usize,
    /// Split-view pairs (the strip draws each as one joined chip).
    splits: Vec<state::Split>,
    /// Tab groups (their chips; `Tab::group` says who is in which).
    groups: Vec<state::Group>,
    /// The address the ★ is about ("" = none): the page's, or what it is
    /// bookmarked as (`again`).
    star: String,
    /// The window's profile, for its badge — only when there are several.
    profile: Option<crate::profiles::ProfileView>,
}

/// Settings + bookmarks pushed to the chrome UI (drives theme, the ★ and
/// the bookmarks bar).
#[derive(serde::Serialize, Clone)]
struct ChromeData {
    settings: Settings,
    /// Every bookmark (the ★ shows whether the page is one).
    bookmarks: Vec<BookmarkView>,
    /// What the bookmarks bar shows: its folders, then its bookmarks.
    bar: Vec<crate::bookmarks::Node>,
    /// Menu action id → its current shortcut ("⇧⌘T"), for tooltips.
    keys: std::collections::BTreeMap<&'static str, String>,
    /// Version of a newer release ("" = none): the ☰ button's dot.
    update: String,
}

// ---- deferral / coalescing ---------------------------------------------------

/// Run `f` on the main thread on a *later* run-loop turn (never synchronously),
/// e.g. to hop off a WebKit delegate callout. Uses Tauri's existing async
/// runtime instead of spawning an OS thread.
pub fn defer_main(app: &AppHandle, f: impl FnOnce(&AppHandle) + Send + 'static) {
    let h = app.clone();
    tauri::async_runtime::spawn(async move {
        let inner = h.clone();
        let _ = h.run_on_main_thread(move || f(&inner));
    });
}

static EMIT_PENDING: AtomicBool = AtomicBool::new(false);

/// Schedule a `state` push to the chrome UI (coalesced: many calls in one
/// run-loop turn produce one event). Also keeps the persisted session in step.
pub fn emit_current(app: &AppHandle) {
    if EMIT_PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    defer_main(app, |app| {
        EMIT_PENDING.store(false, Ordering::Release);
        emit_now(app);
    });
}

/// Push each window's tab list to its chrome UI right now.
pub fn emit_now(app: &AppHandle) {
    let profiles = crate::profiles::views_if_several(app);
    let uis: Vec<(String, UiState)> = {
        let state = state::lock(app);
        state
            .windows
            .iter()
            .map(|w| {
                // Debug builds: say so if the strip's rules ever break.
                #[cfg(debug_assertions)]
                if let Err(e) = w.check() {
                    crate::dbg_log!("STRIP INVARIANT BROKEN in {}: {e}", w.label);
                }
                (
                    w.chrome.clone(),
                    UiState {
                        tabs: w.tabs.clone(),
                        active: w.active,
                        splits: w.splits.clone(),
                        groups: w.groups.clone(),
                        star: w.active_tab().and_then(again).unwrap_or_default().0,
                        profile: profiles.iter().find(|p| p.id == w.profile).cloned(),
                    },
                )
            })
            .collect()
    };
    for (chrome, ui) in uis {
        let _ = app.emit_to(chrome.as_str(), "state", ui);
    }
    sync_session(app);
    // View ▸ Translate Page follows the front page.
    crate::translate::sync_menu(app);
    // File ▸ Install Page as App… / Open in App (a web app: its title).
    crate::webapp::sync(app);
    crate::reopen::sync_menu(app);
}

/// The session as it should be persisted: every window with its non-private
/// tabs and its frame.
fn session_of(state: &state::BrowserState) -> Vec<SessionWindow> {
    state
        .windows
        .iter()
        .map(|w| {
            let mut active = 0;
            let mut tabs = Vec::new();
            // Tab id → its index in the saved list (private tabs are left out).
            let mut saved = std::collections::HashMap::new();
            for (i, t) in w.tabs.iter().enumerate() {
                // Private and agent tabs aren't part of the session.
                if !t.owners() {
                    continue;
                }
                // (Nor is a page that can't be loaded again.)
                let Some((url, title)) = t.lasting() else {
                    continue;
                };
                // (Or the nearest one before it, when that one is left out.)
                if i <= w.active {
                    active = tabs.len();
                }
                saved.insert(t.id, tabs.len());
                tabs.push(SessionTab {
                    url,
                    title,
                    page: t.page.clone(),
                    pinned: t.pinned,
                    group: t.group,
                });
            }
            // A pair comes back only when both of its tabs do.
            let splits = w
                .splits
                .iter()
                .filter_map(|s| {
                    Some(SessionSplit {
                        left: *saved.get(&s.left)?,
                        right: *saved.get(&s.right)?,
                        ratio: s.ratio,
                    })
                })
                .collect();
            let groups = w
                .groups
                .iter()
                .filter(|g| tabs.iter().any(|t| t.group == Some(g.id)))
                .map(|g| SessionGroup {
                    id: g.id,
                    name: g.name.clone(),
                    color: g.color.clone(),
                    collapsed: g.collapsed,
                })
                .collect();
            SessionWindow {
                tabs,
                active,
                frame: w.frame,
                profile: w.profile,
                splits,
                groups,
            }
        })
        .collect()
}

/// Keep the persisted session (windows, tabs, frames) equal to what is open.
pub fn sync_session(app: &AppHandle) {
    let session = session_of(&state::lock(app));
    {
        let mut store = store::lock(app);
        if store.session == session {
            return;
        }
        store.session = session;
    }
    store::touch(app, Dirty::Session);
}

/// Push settings + bookmarks to every window's chrome UI.
pub fn emit_chrome_data(app: &AppHandle) {
    let update = crate::update::available(app)
        .map(|r| r.version)
        .unwrap_or_default();
    let data = {
        let s = store::lock(app);
        ChromeData {
            settings: s.settings.clone(),
            bookmarks: s.bookmarks_view(),
            bar: crate::bookmarks::bar_items(&s),
            keys: crate::shortcuts::display_map(&s.settings.shortcuts),
            update,
        }
    };
    for chrome in chrome_labels(app) {
        let _ = app.emit_to(chrome.as_str(), "chrome-data", data.clone());
    }
}

/// Labels of every window's chrome webview.
pub fn chrome_labels(app: &AppHandle) -> Vec<String> {
    state::lock(app)
        .windows
        .iter()
        .map(|w| w.chrome.clone())
        .collect()
}

/// The chrome webview of the focused window (menu-driven UI actions).
pub fn focused_chrome_label(app: &AppHandle) -> String {
    state::lock(app)
        .focused()
        .map(|w| w.chrome.clone())
        .unwrap_or_else(|| state::MAIN_CHROME.to_string())
}

// ---- tab records ------------------------------------------------------------

fn new_tab_record(default_zoom: f64, id: usize, url: String, page: String, incognito: bool) -> Tab {
    let shown = url_util::plain(&url).into_owned();
    Tab {
        id,
        first_load: (shown != url).then_some(url),
        url: shown,
        title: String::new(),
        loading: false,
        incognito,
        zoom: default_zoom,
        discarded: false,
        page,
        favicon: String::new(),
        can_back: false,
        can_forward: false,
        pinned: false,
        progress: 0.0,
        security: "",
        reader: "",
        failed: false,
        audible: false,
        muted: false,
        last_active: Some(Instant::now()),
        opener: None,
        group: None,
        agent: None,
        viewport: None,
        slept: None,
        behind: None,
    }
}

/// Where a new tab goes in the strip and whether it takes over.
#[derive(Clone, Copy)]
struct Placement {
    /// Strip index to insert at (`None` = the end).
    at: Option<usize>,
    /// The tab whose link opened it (see `Tab::opener`).
    opener: Option<usize>,
    /// Make it the active tab (and give it keyboard focus).
    activate: bool,
    /// Join this tab's group (when it has one) without being its link —
    /// "New Tab in Group", a reopened tab going back into its group.
    group_of: Option<usize>,
}

impl Placement {
    /// End of the strip, in front — new tab, bookmark, reopened tab…
    const FRONT: Placement = Placement {
        at: None,
        opener: None,
        activate: true,
        group_of: None,
    };
}

/// Register a new tab at the end of window `win` and make it active.
fn register_tab(
    app: &AppHandle,
    win: &str,
    url: String,
    page: String,
    incognito: bool,
) -> Option<usize> {
    register_tab_with(app, win, url, page, incognito, Placement::FRONT)
}

/// Register a new tab in window `win` at `place`; returns its id (None if
/// the window is gone).
fn register_tab_with(
    app: &AppHandle,
    win: &str,
    url: String,
    page: String,
    incognito: bool,
    place: Placement,
) -> Option<usize> {
    let default_zoom = store::lock(app).settings.default_zoom;
    let zoom = crate::sites::zoom_for(app, &url, incognito).unwrap_or(default_zoom);
    let icon = store::lock(app).favicon_for(&url).filter(|_| !incognito);
    // (One that was closed comes back: no visit.)
    let reopened = REOPENING.with(Cell::take);
    let record = !url.is_empty() && !incognito && reopened.is_none();
    let mut state = state::lock(app);
    let id = state.allocate_id();
    let w = state.win_mut(win)?;
    let profile = w.profile;
    let mut tab = new_tab_record(zoom, id, url, page, incognito);
    tab.favicon = icon.unwrap_or_default();
    if let Some(slept) = reopened {
        native::comes_back(&tab.label(), &tab.url);
        tab.slept = slept;
    }
    tab.opener = place.opener;
    if place.activate {
        w.deactivate_current(); // the tab being backgrounded starts its idle clock
    }
    // After the pinned tabs, never between split panes; into its opener's
    // group (`strip.rs`).
    let (at, group) = w.new_tab_slot(place.at, place.opener.or(place.group_of));
    tab.group = group;
    let url_for_history = tab.url.clone();
    let index = w.insert_tab(at, tab);
    if place.activate {
        w.active = index;
        w.expand_group_of(id);
        w.note_active();
    }
    drop(state);
    // A tab opened straight on a URL (link in new tab, bookmark middle-click,
    // reopen, dropped link) is a visit too — `apply_url` only records URL
    // *changes*, so record the starting page here.
    if record {
        store::lock(app).record_visit(profile, &url_for_history, "");
        store::touch(app, Dirty::History);
    }
    Some(id)
}

/// Drop a tab record whose webview could not be built, and re-select a
/// sensible neighbour.
fn unregister_failed(app: &AppHandle, id: usize) {
    crate::dbg_log!("could not create webview for tab {id}");
    let empty_win = {
        let mut state = state::lock(app);
        let win = state.window_of(id);
        match win.as_deref().and_then(|w| state.win_mut(w)) {
            Some(w) => {
                w.remove(id);
                w.tabs.is_empty().then(|| w.label.clone())
            }
            None => None,
        }
    };
    if let Some(win) = empty_win {
        // Nothing left to show; try the home page once more (if that also
        // fails we still emit so the chrome shows an empty tab bar).
        if let Some(id) = register_tab(
            app,
            &win,
            String::new(),
            url_util::NEW_TAB_PAGE.into(),
            false,
        ) {
            if !build_tab(app, id) {
                if let Some(w) = state::lock(app).win_mut(&win) {
                    w.remove(id);
                }
            }
        }
    }
    layout::relayout(app);
    emit_current(app);
}

/// The webview target a tab should (re)load: its external URL, or the bundled
/// internal page it was showing.
fn target_for(url: &str, page: &str, incognito: bool) -> WebviewUrl {
    if url.is_empty() {
        let page = if page.is_empty() {
            url_util::NEW_TAB_PAGE
        } else {
            page
        };
        let path = if incognito && page == url_util::NEW_TAB_PAGE {
            format!("{page}?incognito=1")
        } else {
            page.to_string()
        };
        return WebviewUrl::App(path.into());
    }
    match Url::parse(url) {
        Ok(u) => WebviewUrl::External(u),
        Err(_) => WebviewUrl::App(url_util::NEW_TAB_PAGE.into()),
    }
}

/// Internal pages other than the home page render frosted (transparent
/// webview) to match the chrome; the wallpapered home page and web content
/// stay opaque.
pub(crate) fn is_frosted_page(url: &str, page: &str) -> bool {
    url.is_empty() && !page.is_empty() && page != url_util::NEW_TAB_PAGE
}

// ---- webview construction ---------------------------------------------------

/// Build the webview for a registered tab (reading its URL/page/private flag
/// from state), wiring up navigation / title / loading / new-window / download
/// callbacks, and position it. Returns `false` if the webview could not be
/// created (the tab record is left to the caller to roll back).
fn build_tab(app: &AppHandle, id: usize) -> bool {
    let Some(win_label) = state::lock(app).window_of(id) else {
        return false;
    };
    let Some(window) = app.get_window(&win_label) else {
        return false;
    };
    let Some((w, h)) = layout::window_size(&window) else {
        return false;
    };
    #[cfg(windows)]
    let (in_front, own);
    let (pos, size, target, incognito, transparent, agent, profile, store_id) = {
        let mut state = state::lock(app);
        let with_login = state.tab_mut(id).and_then(|t| t.first_load.take());
        let (Some(tab), Some(win)) = (state.tab(id), state.win(&win_label)) else {
            return false;
        };
        let page = layout::geometry(state.layout, win, w, h).page;
        // A split pane is built at its pane's frame (no resize right after).
        let frame = crate::panes::tab_frame(win, page, id);
        let (pos, mut size) = (frame.pos(), frame.size());
        if crate::headless::active() {
            let (w, h) = tab.viewport.unwrap_or(crate::headless::SIZE);
            size = LogicalSize::new(w, h);
        }
        // An agent tab starts blank: its capture scripts must be in place
        // before its first document (`agent::prepare_view`), then it loads.
        let agent = tab.agent.is_some();
        let target = if agent {
            WebviewUrl::External("about:blank".parse().expect("about:blank parses"))
        } else if tab.slept.is_some() {
            // Its history first, which brings the page (`tab_wakes`).
            WebviewUrl::External(native_page::WAKE.parse().expect("WAKE parses"))
        } else {
            let url = with_login.as_ref().unwrap_or(&tab.url);
            target_for(url, &tab.page, tab.incognito)
        };
        #[cfg(windows)]
        {
            in_front = !crate::headless::active() && win.active_tab().is_some_and(|t| t.id == id);
            own = tab.url.is_empty();
        }
        (
            pos,
            size,
            target,
            // A temporary data store: a private tab, or an agent's own.
            tab.ephemeral(),
            is_frosted_page(&tab.url, &tab.page),
            agent.then(|| tab.url.clone()),
            win.profile,
            win.store_id,
        )
    };
    let (devtools, user_agent, reduce_transparency) = {
        let s = store::lock(app);
        (
            s.settings.devtools,
            crate::user_agent::or_default(&s.settings.user_agent),
            crate::windows::reduce_transparency(&s.settings),
        )
    };
    let dark = crate::windows::look_dark(app);
    let label = label_for(id);

    let title_app = app.clone();
    let load_app = app.clone();
    let nw_app = app.clone();
    let agent_tab = agent.is_some();

    // NB: no `on_navigation` hook — wry fires it for *every* frame (ad/embed
    // iframes included), so it can't tell us the page URL. Main-frame URL
    // changes arrive via `on_page_load` (start/finish) and the native KVO
    // observer, both of which are main-frame only.
    let mut builder = WebviewBuilder::new(&label, target)
        .on_document_title_changed(move |_webview, title| on_title(&title_app, id, title))
        // A script asking for a *sized* window (`window.open(url, name,
        // "width=…,height=…")`) wants a pop-up — "Sign in with Google /
        // Apple / GitHub", payment and OAuth windows — which only works if
        // it keeps its `window.opener` link back to the page. That gets a
        // real pop-up window sharing this tab's session. Everything else
        // (`target="_blank"` links, plain `window.open`) opens a new tab:
        // deny the request and load the URL on the next run-loop turn, not
        // from inside WebKit's callout.
        .on_new_window(move |url, features| {
            // The pop-up blocker (on a Mac WebKit's own, before this).
            #[cfg(windows)]
            if crate::win::links::unwanted(&label_for(id), url.as_str()) {
                return NewWindowResponse::Deny;
            }
            // An agent tab's page opening a window or tab: another tab of
            // that agent, in the background (never a window on screen).
            if agent_tab {
                if matches!(url.scheme(), "http" | "https") {
                    defer_main(&nw_app, move |app| crate::agent::page_opened(app, id, url));
                }
                return NewWindowResponse::Deny;
            }
            // (So does a blank one or a `blob:` that the owner's click
            // opened. Foxlite's own pages open no windows: one would be
            // on their address.)
            let (sized, by_owner) = (features.size().is_some(), native_page::opened_by_owner());
            let ours = crate::own_pages::shown(&label_for(id)).is_some();
            if !ours && native_page::keeps_opener(&url, sized, by_owner) {
                return match open_popup(&nw_app, &url, features, incognito, id, profile) {
                    Some(window) => NewWindowResponse::Create { window },
                    None => NewWindowResponse::Deny,
                };
            }
            if matches!(url.scheme(), "http" | "https") {
                // A private tab's pop-ups/links stay private.
                defer_main(&nw_app, move |app| {
                    open_from_tab(app, id, url, incognito, profile)
                });
            }
            NewWindowResponse::Deny
        })
        // Downloads: wry turns responses it can't show into downloads only
        // when a handler is set; the downloads themselves are taken over by
        // our manager (`downloads.rs` / `native.rs`), so this never runs.
        .on_download(|_webview, _event| true)
        .devtools(devtools);
    #[cfg(not(windows))]
    {
        builder = builder.on_page_load(move |_webview, payload| {
            let finished = matches!(payload.event(), PageLoadEvent::Finished);
            on_page_loaded(&load_app, id, finished, payload.url().to_string());
        });
    }
    #[cfg(windows)]
    {
        // Profiles are folders here (`win::data_folder`), and so are
        // agents' sessions.
        let mark = state::lock(app).tab(id).and_then(|t| t.agent.clone());
        let folder = match &mark {
            Some(mark) => crate::win::agent::data_folder(app, mark),
            None => crate::win::data_folder(app, store_id),
        };
        builder = builder
            .data_directory(folder)
            .additional_browser_args(crate::win::browser_args(app))
            .scroll_bar_style(crate::win::SCROLL_BARS)
            // A web view takes the keyboard as it is made: not from the page
            // the owner is typing in, and in a minimised window, or behind a
            // dialog, it can't (there would be no tab at all).
            .focused(in_front && crate::win::system::takes_keyboard(&window));
    }
    if !agent_tab {
        // Files, text and links dropped on a page are the page's (Tauri's
        // own handler takes every drop, and nothing here uses it).
        builder = builder.disable_drag_drop_handler();
    }
    if incognito {
        builder = builder.incognito(true);
    } else if let (Some(store), false) = (store_id, agent_tab) {
        // The window's profile: its own cookies, logins and cache. (An agent
        // allowed to use the owner's session gets the built-in profile's,
        // whatever window its tab is in — never another one's logins.)
        builder = builder.data_store_identifier(store);
    }
    if cfg!(windows) {
        // The window's glass is seen through a page of Foxlite's own, and
        // until its first page is there through any (`win::handover`).
        if !agent_tab {
            builder = builder.transparent(true);
        }
    } else if transparent {
        // Frosted internal page: same translucent under-page tint as the chrome
        // so exposed areas never flash black — or the solid frame colour when
        // transparency is reduced.
        builder = if reduce_transparency {
            builder.background_color(frame_color(dark))
        } else {
            builder.transparent(true).background_color(FRAME_TINT)
        };
    }
    if !user_agent.is_empty() {
        builder = builder.user_agent(&user_agent);
    }

    // Windows shows a web view as soon as it is made, with nothing in it yet:
    // it is made out of sight, beside the window (`win::handover`). That takes
    // a moment, so the tab bar shows the tab already.
    #[cfg(windows)]
    let made_at = {
        if in_front {
            emit_now(app);
        }
        layout::aside(pos, size)
    };
    #[cfg(not(windows))]
    let made_at = pos;
    // (As many whole pixels as it will have: it isn't laid out twice.)
    #[cfg(windows)]
    let made_size = layout::on_screen(
        layout::Rect::new(pos.x, pos.y, size.width, size.height),
        window.scale_factor().unwrap_or(1.0),
    )
    .size;
    #[cfg(not(windows))]
    let made_size = size;
    if let Err(e) = window.add_child(builder, made_at, made_size) {
        crate::dbg_log!("tab {id} can't be made: {e}");
        return false;
    }
    // (Windows waits for it, and meanwhile the owner goes on: the tab may be
    // closed again, or have another one in front.)
    #[cfg(windows)]
    let shown = {
        let state = state::lock(app);
        state
            .windows
            .iter()
            .find(|w| w.index_of(id).is_some())
            .map(|w| {
                let page =
                    layout::geometry(state.layout, w, f64::from(1 << 12), f64::from(1 << 12)).page;
                let panes = crate::panes::panes(w, page);
                !crate::headless::active() && panes.tabs.iter().any(|(t, _)| *t == id)
            })
    };
    #[cfg(windows)]
    if shown.is_none() {
        if let Some(view) = app.get_webview(&label) {
            native::forget(&label);
            let _ = view.close();
        }
        return true;
    }
    layout::note_created(app, &label, pos, size);

    if let Some(view) = app.get_webview(&label) {
        #[cfg(windows)]
        {
            crate::win::handover::made(&view, own);
            if let (Some(true), Ok(hwnd)) = (shown, window.hwnd()) {
                crate::win::handover::begin(hwnd, std::slice::from_ref(&label));
                if layout::waits_aside(&view, pos, size) {
                    layout::note_created(app, &label, made_at, size);
                } else {
                    layout::put(&view, pos, size);
                }
            }
        }
        // Loads, as WebView2 tells of them: before the first one starts.
        #[cfg(windows)]
        if let Some(v) = crate::win::of(&view) {
            crate::win::nav::on_page(
                &v,
                Box::new(move |finished, url| {
                    on_page_loaded(&load_app, id, finished, url.to_string())
                }),
            );
        }
        // Ad/tracker/malware blocking (whatever has compiled so far) + pop-up
        // blocking and fraud warnings, per the user's settings.
        apply_protections(app, &view);
        // Two-finger swipe back/forward + pinch to zoom.
        native::enable_page_gestures(&view);
        // A docked Web Inspector stays inside the page area.
        native::install_inspector_dock(&view);
        // Zero-polling URL / back-forward tracking (macOS).
        let kvo_app = app.clone();
        native::observe_nav(&view, Box::new(move |nav| on_nav_state(&kvo_app, id, nav)));
        // Full screen has no address bar: a notice says whose page it is.
        crate::full_screen::watch(&view);
        // The owner's tab: Foxlite's isolated world (saved passwords).
        if agent.is_none() {
            crate::passwords::attach(app, &view);
        }
        // Agent tab: capture scripts, message handlers, then its page.
        if let Some(url) = &agent {
            crate::agent::prepare_view(app, &view, id);
            if let Ok(u) = Url::parse(url) {
                if matches!(u.scheme(), "http" | "https") {
                    let _ = view.navigate(u);
                }
            }
        }
    }

    layout::relayout(app);
    // (Out of sight now: it may go where it belongs.)
    #[cfg(windows)]
    if let (Some(false), Some(view)) = (shown, app.get_webview(&label)) {
        layout::put(&view, pos, size);
    }
    emit_current(app);
    true
}

/// Label of the focused browser window (where menu commands and new tabs go).
pub fn focused_win(app: &AppHandle) -> String {
    state::lock(app)
        .focused_label()
        .unwrap_or_else(|| state::MAIN_WINDOW.to_string())
}

/// Saved zoom for `url`'s site, if the user zoomed it before.
fn site_zoom(app: &AppHandle, url: &str) -> Option<f64> {
    store::lock(app).site_zoom(url)
}

/// Register + build a brand-new tab at the end of the focused window's strip
/// and bring it to the front; rolls back on failure. Returns the id.
fn open_new(app: &AppHandle, url: String, page: String, incognito: bool) -> Option<usize> {
    let win = focused_win(app);
    open_new_with(app, &win, url, page, incognito, Placement::FRONT)
}

/// Register + build a brand-new tab in window `win` at `place`; rolls back
/// on failure.
fn open_new_with(
    app: &AppHandle,
    win: &str,
    url: String,
    page: String,
    incognito: bool,
    place: Placement,
) -> Option<usize> {
    // An installed web app keeps its one page: other tabs' links are routed
    // (its own site into the window, the rest to Foxlite).
    if crate::webapp::intercept_new_tab(app, win, &url) {
        return None;
    }
    let id = register_tab_with(app, win, url, page, incognito, place)?;
    if build_tab(app, id) {
        // A child webview never takes keyboard focus by itself: without this,
        // typing (or ⌘V) right after ⌘T went to the previous — now hidden —
        // tab instead of the new page's search box.
        if place.activate {
            focus_tab(app, id);
        }
        Some(id)
    } else {
        unregister_failed(app, id);
        None
    }
}

/// A link in tab `opener_label` was ⌘-/middle-clicked: open it in a new tab
/// right of its opener — in the background unless `foreground` (⇧⌘-click).
/// Private tabs' links stay private.
pub fn open_link_from(app: &AppHandle, opener_label: &str, url: Url, foreground: bool) {
    let found = {
        let state = state::lock(app);
        state.windows.iter().find_map(|w| {
            let tab = w.tabs.iter().find(|t| t.label() == opener_label)?;
            Some((
                w.label.clone(),
                tab.id,
                tab.incognito,
                w.child_insert_index(tab.id),
            ))
        })
    };
    let Some((win, opener, incognito, at)) = found else {
        return;
    };
    // Backstop: one real click is a "user gesture" for the whole click
    // handler, so a page could dispatch ⌘-clicks in a loop inside it.
    if !LINK_BURST
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .allow(Instant::now())
    {
        crate::dbg_log!("⌘-click: too many new tabs at once — dropped {url}");
        return;
    }
    let place = Placement {
        at: Some(at),
        opener: Some(opener),
        activate: foreground,
        group_of: None,
    };
    if let Some(id) = open_new_with(app, &win, url.to_string(), String::new(), incognito, place) {
        crate::https_first::inherit(opener_label, &label_for(id));
    }
}

/// Search for `text`, selected in the page of `opener_label`, with the
/// owner's engine: in a new tab in front (private if that one is).
pub fn search_from(app: &AppHandle, opener_label: &str, text: &str) {
    // (Nobody searches for a whole chapter.)
    const LONGEST: usize = 1000;
    let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let text: String = text.chars().take(LONGEST).collect();
    let engine = store::lock(app).settings.search_engine.clone();
    if let Some(url) = url_util::search_url(&engine, &text) {
        open_link_from(app, opener_label, url, true);
    }
}

/// At most `max` events within `window` (a sliding window): a backstop
/// against pages turning one user action into a flood of new tabs or
/// launched apps.
pub(crate) struct Burst {
    max: usize,
    window: Duration,
    times: Vec<Instant>,
}

impl Burst {
    pub(crate) const fn new(max: usize, window: Duration) -> Self {
        Burst {
            max,
            window,
            times: Vec::new(),
        }
    }

    /// Count an event at `now`; false = over the limit (not counted).
    pub(crate) fn allow(&mut self, now: Instant) -> bool {
        let window = self.window;
        self.times
            .retain(|t| now.saturating_duration_since(*t) < window);
        if self.times.len() >= self.max {
            return false;
        }
        self.times.push(now);
        true
    }
}

/// ⌘-/middle-clicked links opened as tabs: no person clicks faster.
static LINK_BURST: std::sync::Mutex<Burst> =
    std::sync::Mutex::new(Burst::new(8, Duration::from_secs(2)));

/// Open a new tab as the right pane of a split with tab `of` (in `of`'s
/// window, right of it, in its group; private when `of` is). `focus` makes
/// it the focused pane, else `of` keeps the focus. Returns its id.
pub fn open_split_pane(
    app: &AppHandle,
    of: usize,
    url: String,
    page: String,
    focus: bool,
) -> Option<usize> {
    let (win, incognito, at) = {
        let state = state::lock(app);
        let w = state.windows.iter().find(|w| w.index_of(of).is_some())?;
        let unit = w.unit_of(of);
        let last = w.index_of(*unit.last()?)?;
        (w.label.clone(), w.tab(of)?.incognito, last + 1)
    };
    let place = Placement {
        at: Some(at),
        opener: None,
        activate: focus,
        group_of: Some(of),
    };
    let id = register_tab_with(app, &win, url, page, incognito, place)?;
    // Paired before the webview is built, so it is made at its pane's frame.
    {
        let mut state = state::lock(app);
        if let Some(w) = state.win_mut(&win) {
            w.split_with(of, id);
            if !focus {
                w.activate(of);
            }
        }
    }
    if build_tab(app, id) {
        // Its partner may have been asleep (a background tab split).
        wake(app, of);
        focus_tab(app, if focus { id } else { of });
        Some(id)
    } else {
        unregister_failed(app, id);
        None
    }
}

/// Open a tab for an AI agent (`agent::exec`): in the background of the
/// focused window, at the end of that agent's tab group (made the first
/// time — named after the agent), on `url` once its capture scripts are in
/// (`build_tab`). Never takes focus or changes the tab in front. Returns
/// its id.
pub fn open_agent_tab(app: &AppHandle, mark: state::AgentMark, url: &Url) -> Option<usize> {
    let win = focused_win(app);
    let (gid, last) = {
        let state = state::lock(app);
        let w = state.win(&win)?;
        if w.app_mode {
            return None;
        }
        // This agent's group in this window: the one it made, if the owner
        // hasn't ungrouped it.
        let gid = crate::agent::group_of(&mark.client, &win).filter(|g| w.group(*g).is_some());
        let last = gid.and_then(|g| w.group_members(g).last().copied());
        (gid, last)
    };
    let place = Placement {
        at: last.and_then(|l| {
            state::lock(app)
                .win(&win)
                .and_then(|w| w.index_of(l))
                .map(|i| i + 1)
        }),
        opener: None,
        activate: false,
        group_of: last,
    };
    // Registered blank (no history entry, default zoom), then marked — its
    // webview label becomes `agent-{id}` before the webview exists.
    let id = register_tab_with(app, &win, String::new(), String::new(), false, place)?;
    state::mark_agent_id(id);
    {
        let mut state = state::lock(app);
        let gid_new = gid.is_none().then(|| state.allocate_group_id());
        let w = state.win_mut(&win)?;
        if let Some(t) = w.tab_mut(id) {
            t.url = url.to_string();
            t.zoom = 1.0;
            t.loading = true;
            t.agent = Some(mark.clone());
        }
        if let Some(g) = gid_new {
            let color = w.next_group_color();
            if w.create_group(g, id, &mark.name, color) {
                crate::agent::set_group(&mark.client, &win, g);
            }
        }
    }
    if build_tab(app, id) {
        Some(id)
    } else {
        unregister_failed(app, id);
        None
    }
}

/// Wake an asleep tab without selecting it or moving focus (an agent
/// working in its background tab). Returns whether it has a live page.
pub fn wake_in_background(app: &AppHandle, id: usize) -> bool {
    revive_tab(app, id);
    layout::relayout(app);
    emit_current(app);
    state::lock(app).tab(id).is_some_and(|t| !t.discarded)
}

/// Open a new tab right after tab `of` (after its split pair), in `of`'s
/// group and window — "New Tab in Group". Returns its id.
pub fn open_after(
    app: &AppHandle,
    of: usize,
    url: String,
    page: String,
    activate: bool,
) -> Option<usize> {
    let (win, at) = {
        let state = state::lock(app);
        let w = state.windows.iter().find(|w| w.index_of(of).is_some())?;
        let last = w.index_of(*w.unit_of(of).last()?)?;
        (w.label.clone(), last + 1)
    };
    let place = Placement {
        at: Some(at),
        opener: None,
        activate,
        group_of: Some(of),
    };
    open_new_with(app, &win, url, page, false, place)
}

/// A page asked for a new tab (`target="_blank"`, `window.open`): open it in
/// front, in the same window as `opener`, right of it (closed meanwhile: in
/// a window of its `profile`).
fn open_from_tab(app: &AppHandle, opener: usize, url: Url, incognito: bool, profile: u64) {
    let found = {
        let state = state::lock(app);
        state.windows.iter().find_map(|w| {
            w.index_of(opener)?;
            Some((w.label.clone(), w.child_insert_index(opener)))
        })
    };
    let fallback = || Some((crate::windows::window_for(app, profile)?, usize::MAX));
    let Some((win, at)) = found.or_else(fallback) else {
        return;
    };
    let place = Placement {
        at: Some(at),
        opener: Some(opener),
        activate: true,
        group_of: None,
    };
    if let Some(id) = open_new_with(app, &win, url.to_string(), String::new(), incognito, place) {
        crate::https_first::inherit(&label_for(opener), &label_for(id));
    }
}

/// Give keyboard focus to tab `id`'s page.
fn focus_tab(app: &AppHandle, id: usize) {
    if let Some(view) = app.get_webview(&label_for(id)) {
        give_keyboard(&view);
    }
}

/// Make `view` the one its window's keys go to. The window stays where it
/// is: behind another one, if it was.
pub fn give_keyboard(view: &tauri::Webview) {
    #[cfg(windows)]
    crate::win::native::give_keyboard(view);
    #[cfg(not(windows))]
    let _ = view.set_focus();
}

/// Give keyboard focus to the focused window's active page (after the
/// address bar is done with it: ↵, Esc, a toolbar click…).
pub fn focus_page(app: &AppHandle) {
    let id = state::lock(app)
        .active_tab()
        .filter(|t| !t.discarded)
        .map(|t| t.id);
    if let Some(id) = id {
        focus_tab(app, id);
    }
}

/// Give keyboard focus to the focused window's chrome UI (before it focuses
/// the address bar or the find field — a DOM `focus()` alone leaves the keys
/// going to the page).
pub fn focus_chrome(app: &AppHandle) {
    if let Some(chrome) = app.get_webview(&focused_chrome_label(app)) {
        give_keyboard(&chrome);
    }
}

/// Open a new tab on the bundled home page (private if `incognito`).
pub fn open_home(app: &AppHandle, incognito: bool) {
    open_new(
        app,
        String::new(),
        url_util::NEW_TAB_PAGE.to_string(),
        incognito,
    );
}

/// Open a home tab in window `win` (a new window's first tab).
pub fn open_home_in(app: &AppHandle, win: &str, incognito: bool) {
    open_new_with(
        app,
        win,
        String::new(),
        url_util::NEW_TAB_PAGE.to_string(),
        incognito,
        Placement::FRONT,
    );
}

/// Open a new tab on a bundled internal page (e.g. settings.html, history.html).
/// If that page is already open in a tab (in any window of the focused
/// one's profile: the history page shows its window's), switch to it.
pub fn open_internal(app: &AppHandle, page: &str) {
    let existing = {
        let state = state::lock(app);
        let profile = state.focused().map(|w| w.profile);
        state
            .windows
            .iter()
            .filter(|w| Some(w.profile) == profile)
            .flat_map(|w| &w.tabs)
            .find(|t| t.is_internal() && t.page == page && !t.incognito)
            .map(|t| t.id)
    };
    match existing {
        Some(id) => select_tab(app, id),
        None => {
            open_new(app, String::new(), page.to_string(), false);
        }
    }
}

/// Open `url` in a new front tab of window `win`.
pub fn open_url_in(app: &AppHandle, win: &str, url: Url, incognito: bool) {
    open_new_with(
        app,
        win,
        url.to_string(),
        String::new(),
        incognito,
        Placement::FRONT,
    );
}

/// Open a new tab on an external URL and make it active.
pub fn open_external(app: &AppHandle, url: Url) {
    open_external_as(app, url, false);
}

/// Is a tab that an action opens private? An action taken from a private
/// tab opens a private tab (its links, its searches, its address bar):
/// `page` — the action came from a tab's own page (its home page's search
/// box, an internal page's link): that tab; `aimed` — from the chrome, at a
/// particular tab (a link dropped on it): that tab; otherwise the chrome's
/// own controls (⌘↵ in the address bar, a bookmark middle-clicked or opened
/// from its menu) act for the tab in front of their window: `active`.
pub fn opens_private(page: Option<bool>, aimed: Option<bool>, active: Option<bool>) -> bool {
    page.or(aimed).or(active).unwrap_or(false)
}

/// `opens_private` for an action from webview `caller` (a chrome or a tab),
/// aimed at tab `aimed` if any.
pub fn private_for(app: &AppHandle, caller: &str, aimed: Option<usize>) -> bool {
    let state = state::lock(app);
    let page = state
        .all_tabs()
        .find(|t| t.label() == caller)
        .map(|t| t.incognito);
    let aimed = aimed.and_then(|id| state.tab(id)).map(|t| t.incognito);
    let active = state
        .windows
        .iter()
        .find(|w| w.chrome == caller)
        .or_else(|| state.focused())
        .and_then(|w| w.active_tab())
        .map(|t| t.incognito);
    opens_private(page, aimed, active)
}

/// Whether the focused window's tab in front is private (chrome-level
/// actions from menus: they act for it).
pub fn active_private(app: &AppHandle) -> bool {
    state::lock(app).active_tab().is_some_and(|t| t.incognito)
}

/// Open a new (optionally private) tab on an external URL and make it active.
pub fn open_external_as(app: &AppHandle, url: Url, incognito: bool) {
    open_new(app, url.to_string(), String::new(), incognito);
}

/// Recreate a window of the last session in window `win`. Only the active
/// tab is actually loaded; the rest are created *discarded* (title only, no
/// webview/process) and load on first click — so restoring 30 tabs costs the
/// memory of one.
pub fn open_restored(app: &AppHandle, win: &str, session: SessionWindow) {
    if session.tabs.is_empty() {
        open_home_in(app, win, false);
        return;
    }
    let active = session.active.min(session.tabs.len() - 1);
    let default_zoom = store::lock(app).settings.default_zoom;
    let zooms: Vec<f64> = session
        .tabs
        .iter()
        .map(|t| site_zoom(app, &t.url).unwrap_or(default_zoom))
        .collect();
    // (Asleep or not, one finds a tab by its site's icon.)
    let mut icons: Vec<String> = {
        let store = store::lock(app);
        let known = session.tabs.iter().map(|t| store.favicon_for(&t.url));
        known.map(Option::unwrap_or_default).collect()
    };
    let (active_id, partner) = {
        let mut state = state::lock(app);
        // Saved group ids → fresh ones (ids are unique across windows).
        let groups: Vec<(u64, state::Group)> = session
            .groups
            .iter()
            .map(|g| {
                (
                    g.id,
                    state::Group {
                        id: state.allocate_group_id(),
                        name: g.name.clone(),
                        color: g.color.clone(),
                        collapsed: g.collapsed,
                    },
                )
            })
            .collect();
        let mut tabs = Vec::new();
        let mut active_id = 0;
        for (i, s) in session.tabs.into_iter().enumerate() {
            let id = state.allocate_id();
            let mut tab = new_tab_record(zooms[i], id, s.url, s.page, false);
            tab.title = s.title;
            tab.favicon = std::mem::take(&mut icons[i]);
            tab.pinned = s.pinned;
            tab.discarded = i != active;
            tab.group = s
                .group
                .and_then(|g| groups.iter().find(|(old, _)| *old == g))
                .map(|(_, new)| new.id);
            if i == active {
                active_id = id;
            }
            tabs.push(tab);
        }
        // Saved indices → the new ids (before pinned tabs are moved first).
        let splits: Vec<state::Split> = session
            .splits
            .iter()
            .filter_map(|s| {
                Some(state::Split {
                    left: tabs.get(s.left)?.id,
                    right: tabs.get(s.right)?.id,
                    ratio: s.ratio,
                })
            })
            .collect();
        let Some(w) = state.win_mut(win) else {
            return;
        };
        // Pinned first, keeping their order.
        tabs.sort_by_key(|t| !t.pinned);
        w.tabs = tabs;
        w.groups = groups.into_iter().map(|(_, g)| g).collect();
        w.splits = splits;
        w.active = w.index_of(active_id).unwrap_or(0);
        // Whatever a hand-edited or older file says, the strip is sound.
        w.normalize();
        w.note_active();
        // The other pane of a split on screen is on screen too: it loads.
        let partner = w.partner_of(active_id);
        if let Some(t) = partner.and_then(|p| w.tab_mut(p)) {
            t.discarded = false;
        }
        (active_id, partner)
    };
    if let Some(p) = partner {
        if !build_tab(app, p) {
            if let Some(t) = state::lock(app).tab_mut(p) {
                t.discarded = true;
            }
        }
    }
    if build_tab(app, active_id) {
        focus_tab(app, active_id);
    } else {
        // Leave it asleep; it will be rebuilt on click.
        if let Some(t) = state::lock(app).tab_mut(active_id) {
            t.discarded = true;
        }
        emit_current(app);
    }
}

// ---- per-tab webview callbacks ----------------------------------------------

/// Longest made-up address kept (a `data:` page is its own address).
const MADE_UP_CAP: usize = 2048;

/// `tab` shows a page a site made up (`url_util::made_up`). Any page can put
/// one in its tab, an ad's frame or a pop-up in another one's: it gets its
/// own address, or it would stand under the site's that was there before —
/// which is remembered (`Tab::behind`). Not a visit: nothing leads back to
/// it. Returns whether that changed.
fn show_made_up(tab: &mut Tab, url: &str) -> bool {
    // (Agents' tabs start blank and are kept off anything but the web; a
    // new tab may say it is blank before its first page is there.)
    if tab.agent.is_some() || (tab.url.is_empty() && url.starts_with("about:")) {
        return false;
    }
    let url: String = url.chars().take(MADE_UP_CAP).collect();
    if tab.discarded || tab.url == url {
        return false;
    }
    if tab.behind.is_none() && !tab.url.is_empty() && !url_util::made_up(&tab.url) {
        tab.behind = Some((tab.url.clone(), tab.title.clone()));
    }
    tab.url = url;
    tab.page.clear();
    tab.favicon.clear();
    true
}

/// Apply a main-frame URL to the tab: internal pages keep the address bar
/// blank (and remember which page they are); web pages update `url`, drop the
/// favicon when the site changes, and get recorded in history (if it is a
/// visit — it `came` —, and not incognito). Returns whether the tab's URL changed.
fn apply_url(app: &AppHandle, id: usize, url: &str, came: bool) -> bool {
    if url_util::made_up(url) {
        return state::lock(app)
            .tab_mut(id)
            .is_some_and(|tab| show_made_up(tab, url));
    }
    let url = &*url_util::plain(url);
    let internal = url_util::is_internal(url);
    // The site's zoom for a normal tab and for a private one (which may
    // have its own, kept in memory — `sites::zoom_for`).
    let default_zoom = store::lock(app).settings.default_zoom;
    let site_zoom = crate::sites::zoom_for(app, url, false).unwrap_or(default_zoom);
    let private_zoom = crate::sites::zoom_for(app, url, true).unwrap_or(default_zoom);
    // The site's icon as it was last time, until the page says which it is.
    let icon = store::lock(app).favicon_for(url).unwrap_or_default();
    let mut visit: Option<(u64, String)> = None;
    let changed = {
        let mut state = state::lock(app);
        let profile = state.profile_of_tab(id);
        let Some(tab) = state.tab_mut(id) else {
            return false;
        };
        if tab.discarded {
            return false;
        }
        if internal {
            let page = url_util::page_of(url).unwrap_or(url_util::NEW_TAB_PAGE);
            let changed = !tab.url.is_empty() || tab.page != page;
            tab.url.clear();
            tab.page = page.to_string();
            tab.favicon.clear();
            changed
        } else if tab.url != url {
            if store::host_of(&tab.url) != store::host_of(url) {
                tab.favicon = if tab.owners() { icon } else { String::new() };
                // Another site: its own zoom (applied when the load
                // finishes). An agent's tab stays at 100 %.
                tab.zoom = if tab.agent.is_some() {
                    1.0
                } else if tab.incognito {
                    private_zoom
                } else {
                    site_zoom
                };
            }
            tab.url = url.to_string();
            tab.page.clear();
            if tab.owners() && came {
                visit = profile.map(|p| (p, tab.url.clone()));
            }
            true
        } else {
            false
        }
    };
    if let Some((profile, u)) = visit {
        store::lock(app).record_address(profile, &u, "");
        store::touch(app, Dirty::History);
    }
    changed
}

/// Tab `id` shows the page about `url`, which failed: typed, it went into the
/// history when it was opened, and a mistyped name would be suggested from
/// then on.
fn never_opened(app: &AppHandle, id: usize, url: &str) {
    let profile = {
        let state = state::lock(app);
        let owners = state.tab(id).is_some_and(|t| t.owners());
        owners.then(|| state.profile_of_tab(id)).flatten()
    };
    let gone = profile.is_some_and(|p| store::lock(app).never_opened(p, url));
    if gone {
        store::touch(app, Dirty::History);
    }
}

/// Tab `id` has a new page, and the owner took it there: `apply_url`'s visit
/// counts for suggestions. (What a page does to its own address doesn't.)
fn count_visit(app: &AppHandle, id: usize) {
    let visit = {
        let state = state::lock(app);
        let tab = state.tab(id).filter(|t| t.owners() && !t.url.is_empty());
        tab.map(|t| t.url.clone()).zip(state.profile_of_tab(id))
    };
    if let Some((url, profile)) = visit {
        if store::lock(app).owner_visit(profile, &url) {
            store::touch(app, Dirty::History);
        }
    }
}

fn on_title(app: &AppHandle, id: usize, title: String) {
    // (Of an old address the waking tab goes through.)
    #[cfg(windows)]
    if crate::win::history::busy(&label_for(id)) {
        return;
    }
    let mut visit: Option<(u64, String)> = None;
    {
        let mut state = state::lock(app);
        let profile = state.profile_of_tab(id);
        let Some(tab) = state.tab_mut(id) else {
            return;
        };
        if tab.discarded || tab.title == title {
            return;
        }
        tab.title = title.clone();
        // ("You're offline" is no page's title.)
        if !tab.url.is_empty() && tab.owners() && !tab.failed {
            visit = profile.map(|p| (p, tab.url.clone()));
        }
    }
    if let Some((profile, u)) = visit {
        if store::lock(app).set_title_for(profile, &u, &title) {
            store::touch(app, Dirty::History);
        }
    }
    emit_current(app);
}

/// Native (KVO) navigation-state update — on the main thread: catches single-page-app URL changes
/// (`history.pushState`) that never trigger a page load, plus back/forward
/// availability. Only emits when something actually changed.
fn on_nav_state(app: &AppHandle, id: usize, nav: NavState) {
    let mut changed = {
        let mut state = state::lock(app);
        match state.tab_mut(id) {
            Some(tab) if !tab.discarded => {
                // Progress in 5 % steps: smooth enough for a 2 px bar,
                // without a state push per network event.
                let progress = (nav.progress * 20.0).round() / 20.0;
                // (Nothing came from an address that failed.)
                let security = match nav.failed {
                    true => "",
                    false => security_of(&nav.url, nav.secure_content),
                };
                // (Agents wait for their pages as `on_page_loaded` tells. On
                // Windows that only hears of a page once its answer is here,
                // and this from the start.)
                let loading = match tab.agent {
                    Some(_) if !cfg!(windows) => tab.loading,
                    _ => nav.loading,
                };
                let changed = tab.can_back != nav.can_back
                    || tab.can_forward != nav.can_forward
                    || tab.loading != loading
                    || (tab.progress - progress).abs() > f64::EPSILON
                    || tab.security != security
                    || tab.audible != nav.audible;
                tab.can_back = nav.can_back;
                tab.can_forward = nav.can_forward;
                tab.loading = loading;
                tab.failed = nav.failed;
                tab.progress = progress;
                tab.security = security;
                tab.audible = nav.audible;
                changed
            }
            _ => false,
        }
    };
    if !nav.url.is_empty() {
        // (Nor is it a visit when the bar goes back to the page on screen,
        // because the load it told of was stopped or failed.)
        let came = nav.page_before.is_some() || nav.url != nav.page;
        let url_changed = apply_url(app, id, &nav.url, came && !nav.failed);
        if url_changed {
            crate::agent::on_url_changed(id);
        }
        changed |= url_changed;
    }
    if let Some(before) = nav.page_before.filter(|p| !p.is_empty()) {
        crate::reader::moved(app, id, &before, &nav.page);
        crate::pages_read::moved(app, id, &before, &nav.page);
    }
    if changed {
        emit_current(app);
    }
}

/// What the address bar's padlock shows for a page.
fn security_of(url: &str, secure_content: bool) -> &'static str {
    // (On Windows Foxlite's own pages have an http address.)
    if url_util::is_internal(url) {
        ""
    } else if url.starts_with("https://") {
        if secure_content {
            "secure"
        } else {
            "mixed"
        }
    } else if url.starts_with("http://") {
        "insecure"
    } else {
        ""
    }
}

/// Fallback for platforms without a native URL observer: poll the active tab's
/// `location.href` (see `lib.rs`).
#[cfg(not(any(target_os = "macos", windows)))]
pub fn poll_active_url(app: &AppHandle) {
    let (id, label) = {
        let state = state::lock(app);
        match state.active_tab() {
            Some(t) if !t.discarded => (t.id, t.label()),
            _ => return,
        }
    };
    let Some(view) = app.get_webview(&label) else {
        return;
    };
    let cb_app = app.clone();
    let _ = view.eval_with_callback("location.href", move |result| {
        if let Ok(url) = serde_json::from_str::<String>(&result) {
            on_nav_state(
                &cb_app,
                id,
                NavState {
                    url,
                    can_back: true,
                    can_forward: true,
                    ..Default::default()
                },
            );
        }
    });
}

/// JS that resolves the page's favicon URL (absolute) — `<link rel=icon>` or
/// the conventional `/favicon.ico`. Run once per finished main-frame load.
const FAVICON_JS: &str = r#"(function(){try{var l=document.querySelector('link[rel~="icon"]')||document.querySelector('link[rel="apple-touch-icon"]');return l&&l.href?l.href:(location.origin+'/favicon.ico')}catch(e){return ''}})()"#;

fn on_page_loaded(app: &AppHandle, id: usize, finished: bool, url: String) {
    if !finished {
        // Committed: an HTTPS-first upgrade of this tab is over.
        crate::https_first::committed(&label_for(id), &url);
        crate::full_screen::moved(&label_for(id));
        let devtools = store::lock(app).settings.devtools;
        if let Some(view) = app.get_webview(&label_for(id)) {
            // Which page of ours it is, before it can ask the app for anything.
            crate::own_pages::committed(&view, &url);
            native::allow_inspector(&view, devtools);
        }
    }
    let failed = native::error_page_in(&label_for(id));
    // Main-frame URL: "started" is WebKit's commit, the page is there.
    apply_url(app, id, &url, !failed);
    let owners_doing = !finished && native::owner_arrived(&label_for(id));
    if failed && !finished {
        never_opened(app, id, &url);
        crate::passwords::not_taken(&label_for(id));
    } else if owners_doing {
        count_visit(app, id);
    }
    // Was a login sent from this tab accepted? (Free while none was.)
    crate::passwords::on_load(app, &label_for(id), finished);
    // An agent waiting for this tab to load.
    crate::agent::on_load_event(id, finished, &url);
    let mut apply_zoom: Option<(String, f64)> = None;
    let mut fetch_favicon: Option<String> = None;
    {
        let mut state = state::lock(app);
        let Some(tab) = state.tab_mut(id) else {
            return;
        };
        if tab.discarded {
            return;
        }
        // (WebKit and WebView2 say so themselves, and sooner: `on_nav_state`.)
        if cfg!(not(any(target_os = "macos", windows))) || tab.agent.is_some() {
            tab.loading = !finished;
        }
        if !finished {
            tab.reader = ""; // until `reader::check` below says otherwise
            if !url_util::made_up(&url) {
                tab.behind = None; // a real page is there
            }
        }
        if finished && !tab.url.is_empty() && !failed {
            fetch_favicon = Some(tab.label());
        }
        // Re-apply this tab's zoom on every finished load: the site's zoom
        // (or the default) — WebKit's page zoom otherwise carries over from
        // the previous site.
        if finished {
            apply_zoom = Some((tab.label(), tab.zoom));
        }
    }
    if let Some((label, factor)) = apply_zoom {
        if let Some(view) = app.get_webview(&label) {
            let _ = view.set_zoom(factor);
        }
    }
    if finished && !failed {
        crate::reader::check(app, id);
        crate::pages_read::check(app, id);
    }
    if let Some(label) = fetch_favicon {
        if let Some(view) = app.get_webview(&label) {
            let fav_app = app.clone();
            let _ = view.eval_with_callback(FAVICON_JS, move |result| {
                if let Ok(href) = serde_json::from_str::<String>(&result) {
                    set_favicon(&fav_app, id, href);
                }
            });
        }
    }
    emit_current(app);
}

fn set_favicon(app: &AppHandle, id: usize, href: String) {
    let is_http = href.starts_with("http://") || href.starts_with("https://");
    let is_data = href.starts_with("data:image") && href.len() <= FAVICON_DATA_CAP;
    if !(is_http || is_data) {
        return;
    }
    // (A page's own address, with a login in it, is part of its links.)
    let href = url_util::without_login(&href).into_owned();
    let mut remember: Option<String> = None;
    let changed = {
        let mut state = state::lock(app);
        // (An agent's tab never uses another profile's store than the
        // built-in one; see `build_tab`.)
        let other_store = state.profile_of_tab(id) != Some(crate::profiles::DEFAULT);
        match state.tab_mut(id) {
            // A private tab's remote icon would be fetched by the chrome —
            // the window's own data store (its cookies, its disk cache).
            // Only an inline `data:` icon is shown; else the generic one.
            Some(tab) if !is_data && (tab.ephemeral() || (tab.agent.is_some() && other_store)) => {
                false
            }
            Some(tab) if !tab.discarded && tab.favicon != href => {
                tab.favicon = href.clone();
                if tab.owners() {
                    remember = Some(tab.url.clone());
                }
                true
            }
            _ => false,
        }
    };
    if let Some(page_url) = remember {
        // Cache by host so bookmarks/history can show real icons without a
        // third-party favicon service.
        if store::lock(app).set_favicon(&page_url, &href) {
            store::touch(app, Dirty::Favicons);
            emit_chrome_data(app);
        }
    }
    if changed {
        emit_current(app);
    }
}

// ---- hamburger menu (native popup) -----------------------------------------

/// Pop the ☰ menu as a native context menu whose top-RIGHT corner sits at
/// (`right`, `y`) in window logical coordinates — i.e. right-aligned under the
/// button, so it stays inside the window. Native menus cost no webview/process
/// and support keyboard navigation for free.
pub fn show_menu(app: &AppHandle, right: f64, y: f64, overflow: &[crate::toolbar::Overflow]) {
    let Some(window) = app.get_window(&focused_win(app)) else {
        return;
    };
    if let Ok(menu) = menu::build_popup(app, overflow) {
        #[cfg(not(windows))]
        let width = menu::POPUP_WIDTH;
        #[cfg(windows)]
        let width = crate::win::menus::width(&window, &menu);
        let x = (right - width).max(4.0);
        let _ = window.popup_menu_at(&menu, LogicalPosition::new(x, y));
    }
}

/// Right-click on a tab: its context menu at (`x`, `y`) (window logical px).
pub fn show_tab_menu(app: &AppHandle, id: usize, x: f64, y: f64) {
    let info = {
        let state = state::lock(app);
        state.windows.iter().find_map(|w| {
            let i = w.index_of(id)?;
            let t = &w.tabs[i];
            let unit = w.unit_of(id);
            let last = unit.last().and_then(|u| w.index_of(*u)).unwrap_or(i);
            let active_pinned = w.active_tab().is_some_and(|a| a.pinned && a.id != id);
            Some((
                w.label.clone(),
                menu::TabMenuInfo {
                    has_right: last + 1 < w.tabs.len(),
                    has_others: w.tabs.len() > unit.len(),
                    has_url: !t.url.is_empty(),
                    pinned: t.pinned,
                    muted: t.muted,
                    split: w.split_of(id).is_some(),
                    can_split: !w.app_mode && !t.pinned && !active_pinned,
                    grouped: t.group.is_some(),
                    groups: w
                        .groups
                        .iter()
                        .filter(|g| Some(g.id) != t.group && !t.pinned)
                        .map(|g| (g.id, g.name.clone(), g.color.clone()))
                        .collect(),
                    can_group: !w.app_mode && !t.pinned,
                },
            ))
        })
    };
    let Some((win, info)) = info else {
        return;
    };
    let Some(window) = app.get_window(&win) else {
        return;
    };
    if let Ok(menu) = menu::build_tab_menu(app, id, &info) {
        let _ = window.popup_menu_at(&menu, LogicalPosition::new(x, y));
    }
}

/// Right-click in the address bar: Cut / Copy / Paste / Paste and Go / …
/// The chrome takes keyboard focus first so the standard edit items act on
/// the address field rather than on the page.
pub fn show_address_menu(app: &AppHandle, x: f64, y: f64) {
    let Some(window) = app.get_window(&focused_win(app)) else {
        return;
    };
    focus_chrome(app);
    let has_url = active_url_title(app).is_some();
    if let Ok(menu) = menu::build_address_menu(app, has_url) {
        let _ = window.popup_menu_at(&menu, LogicalPosition::new(x, y));
    }
}

/// Short notice in the chrome's toast ("Link copied").
pub fn notice(app: &AppHandle, text: &str) {
    let _ = app.emit_to(focused_chrome_label(app).as_str(), "notice", text);
}

/// Copy the URL of tab `id` (or of the active tab) to the clipboard.
pub fn copy_link(app: &AppHandle, id: Option<usize>) {
    let url = {
        let state = state::lock(app);
        match id {
            Some(id) => state.tab(id).map(|t| t.url.clone()),
            None => state.active_tab().map(|t| t.url.clone()),
        }
    };
    let Some(url) = url.filter(|u| !u.is_empty()) else {
        return;
    };
    if native::set_clipboard_text(&url) {
        notice(app, "Link copied");
    }
}

/// "Paste and Go": open the clipboard text (an address or a search) in the
/// active tab. Line breaks are dropped first — a long link pasted from an
/// email or a chat often arrives wrapped.
pub fn paste_and_go(app: &AppHandle) {
    let Some(text) = native::clipboard_text() else {
        return;
    };
    let text = text.replace(['\r', '\n'], "");
    if crate::external_links::open_typed(app, &text) {
        return;
    }
    // Pasted, not typed: an `http://` in it is no choice of plain http.
    if let Some(url) = url_util::from_address_bar(app, &text, crate::https_first::Source::Other) {
        navigate_active(app, url);
        focus_page(app);
    }
}

/// Reload tab `id` (tab context menu). An asleep tab has nothing to reload —
/// it loads fresh when selected anyway.
pub fn reload_tab(app: &AppHandle, id: usize) {
    if let Some(view) = app.get_webview(&label_for(id)) {
        native::reload(&view);
    }
}

/// Open a copy of tab `id` right next to it, in front.
pub fn duplicate_tab(app: &AppHandle, id: usize) {
    let found = {
        let state = state::lock(app);
        state.windows.iter().find_map(|w| {
            let i = w.index_of(id)?;
            let t = &w.tabs[i];
            Some((
                w.label.clone(),
                again(t).unwrap_or_default().0,
                t.page.clone(),
                t.incognito,
                i + 1,
            ))
        })
    };
    let Some((win, url, mut page, incognito, at)) = found else {
        return;
    };
    if url.is_empty() && page.is_empty() {
        page = url_util::NEW_TAB_PAGE.to_string();
    }
    // Next to it (after its split pair), in its group.
    let place = Placement {
        at: Some(at),
        opener: None,
        activate: true,
        group_of: Some(id),
    };
    open_new_with(app, &win, url, page, incognito, place);
}

/// Close every tab of `keep`'s window except `keep` (which becomes the
/// active one) — and the other pane of its split. Pinned tabs stay, as in
/// every browser.
pub fn close_other_tabs(app: &AppHandle, keep: usize) {
    let ids: Vec<usize> = {
        let mut state = state::lock(app);
        state
            .win_of_tab_mut(keep)
            .map(|w| {
                let unit = w.unit_of(keep);
                w.tabs
                    .iter()
                    .filter(|t| !unit.contains(&t.id) && !t.pinned)
                    .map(|t| t.id)
                    .collect()
            })
            .unwrap_or_default()
    };
    if ids.is_empty() {
        return;
    }
    select_tab(app, keep);
    for id in ids {
        close_tab(app, id);
    }
}

/// Close the tabs right of `of` — of its split pair — (keeping `of` active
/// if one of them was).
pub fn close_tabs_right(app: &AppHandle, of: usize) {
    let (ids, active_closes) = {
        let mut state = state::lock(app);
        let Some(w) = state.win_of_tab_mut(of) else {
            return;
        };
        let Some(i) = w.unit_of(of).last().and_then(|u| w.index_of(*u)) else {
            return;
        };
        let ids: Vec<usize> = w.tabs[i + 1..]
            .iter()
            .filter(|t| !t.pinned)
            .map(|t| t.id)
            .collect();
        (ids, w.active > i)
    };
    if ids.is_empty() {
        return;
    }
    if active_closes {
        select_tab(app, of);
    }
    for id in ids {
        close_tab(app, id);
    }
}

// ---- pop-up windows ---------------------------------------------------------

/// Label prefix of pop-up windows. WebKit gives a pop-up its opener's
/// configuration, so what a page in it asks of `ipc:` is answered as the
/// opener's tab: only web pages may ever load in one, never one of ours
/// (`url_util::AppNav::popup`).
pub const POPUP_PREFIX: &str = "popup-";

/// Smallest page area of a pop-up: its title bar has to have room.
const POPUP_MIN: (f64, f64) = (380.0, 160.0);

/// Page area of one whose page asked for no size.
const POPUP_SIZE: (f64, f64) = (960.0, 720.0);

static POPUP_SEQ: AtomicUsize = AtomicUsize::new(0);

/// Build the pop-up window WebKit asked for (see `build_tab`'s new-window
/// hook). It reuses the opener's WebKit configuration — same cookies and
/// session (private stays private), same content blocker — which is what
/// keeps `window.opener` working. WebKit then loads the request into it.
fn open_popup(
    app: &AppHandle,
    url: &Url,
    features: NewWindowFeatures,
    incognito: bool,
    opener: usize,
    profile: u64,
) -> Option<tauri::WebviewWindow> {
    let label = format!(
        "{POPUP_PREFIX}{}",
        POPUP_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let user_agent = crate::user_agent::or_default(&store::lock(app).settings.user_agent);
    let link_app = app.clone();
    let commit_label = label.clone();
    let load_app = app.clone();
    // Whose page it shows, for its title bar: what WebKit committed, not
    // what was asked for (until then the opener can write into it).
    let shows: std::sync::Arc<std::sync::Mutex<String>> = Default::default();
    let commits = shows.clone();
    let size = features.size();
    // HTTPS-first works in pop-ups too: it needs to know what committed.
    let on_page = move |window: &tauri::WebviewWindow, finished: bool, url: &str| {
        if !finished {
            crate::https_first::committed(&commit_label, url);
            crate::full_screen::moved(&commit_label);
            *commits.lock().unwrap_or_else(|e| e.into_inner()) = url.to_string();
            let _ = window.set_title(&url_util::popup_title(url, ""));
            if native::error_page_in(&commit_label) {
                crate::passwords::not_taken(&commit_label);
            }
        }
        crate::passwords::on_load(&load_app, &commit_label, finished);
    };
    let mut builder = tauri::WebviewWindowBuilder::new(
        app,
        &label,
        WebviewUrl::External("about:blank".parse().ok()?),
    )
    .title("Pop-up")
    .center()
    .window_features(features)
    .on_document_title_changed(move |window, title| {
        let url = shows.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let _ = window.set_title(&url_util::popup_title(&url, &title));
    })
    // As in tabs (`build_tab`): downloads are our manager's, drops the page's.
    .on_download(|_webview, _event| true)
    .disable_drag_drop_handler()
    // Links a pop-up opens in turn become tabs in a window of its profile.
    .on_new_window(move |url, _features| {
        if matches!(url.scheme(), "http" | "https") {
            defer_main(&link_app, move |app| {
                if let Some(win) = crate::windows::window_for(app, profile) {
                    open_url_in(app, &win, url, incognito);
                }
            });
        }
        NewWindowResponse::Deny
    });
    #[cfg(not(windows))]
    {
        builder = builder.on_page_load(move |window, payload| {
            let finished = matches!(payload.event(), PageLoadEvent::Finished);
            on_page(&window, finished, payload.url().as_str());
        });
    }
    #[cfg(windows)]
    {
        // (Its data folder comes with its opener's environment.)
        builder = builder.incognito(incognito);
    }
    // Never too small to read there whose page it is.
    let (min_w, min_h) = POPUP_MIN;
    builder = builder.min_inner_size(min_w, min_h);
    let (w, h) = size.map_or(POPUP_SIZE, |s| (s.width, s.height));
    builder = builder.inner_size(w.max(min_w), h.max(min_h));
    if !user_agent.is_empty() {
        builder = builder.user_agent(&user_agent);
    }
    match native_page::making_popup(|| builder.build()) {
        Ok(window) => {
            crate::dbg_log!("opened pop-up {label} for {url}");
            #[cfg(windows)]
            if let Some(v) = crate::win::of(window.as_ref()) {
                let window = window.clone();
                crate::win::nav::on_page(
                    &v,
                    Box::new(move |finished, url| on_page(&window, finished, url)),
                );
            }
            #[cfg(windows)]
            crate::privacy::apply_to_view(app, window.as_ref());
            state::lock(app).popups.insert(
                label.clone(),
                state::Popup {
                    profile,
                    private: incognito,
                    zoom: 1.0,
                },
            );
            // Hooks that work per web view (HTTPS-first, permissions) know
            // it by its label from now on — before WebKit loads the request
            // into it. It keeps its opener's typed `http://` choices.
            native::register_popup(window.as_ref(), &label);
            crate::full_screen::watch(window.as_ref());
            crate::https_first::inherit(&label_for(opener), &label);
            // Closed, its page is closed in WebKit too (wry leaks it).
            crate::windows::watch_popup(app, &window);
            let gone = label.clone();
            let gone_app = app.clone();
            window.on_window_event(move |event| {
                if matches!(event, tauri::WindowEvent::Destroyed) {
                    crate::https_first::forget(&gone);
                    let label = gone.clone();
                    defer_main(&gone_app, move |app| {
                        crate::passwords::popup_closed(app, &label)
                    });
                    state::lock(&gone_app).popups.remove(&gone);
                }
            });
            Some(window)
        }
        Err(e) => {
            crate::dbg_log!("could not open pop-up for {url}: {e}");
            None
        }
    }
}

/// The pop-up that is the front window.
fn focused_popup(app: &AppHandle) -> Option<(String, tauri::WebviewWindow)> {
    app.webview_windows().into_iter().find(|(label, window)| {
        label.starts_with(POPUP_PREFIX) && window.is_focused().unwrap_or(false)
    })
}

pub fn popup_in_front(app: &AppHandle) -> bool {
    focused_popup(app).is_some()
}

/// ⌘W while a pop-up is the front window closes the pop-up, not a tab.
pub fn close_focused_popup(app: &AppHandle) -> bool {
    let popup = focused_popup(app);
    if let Some((_, window)) = &popup {
        let _ = window.close();
    }
    popup.is_some()
}

/// The label of the page the owner has in front, and whether it is private:
/// the front pop-up's, else the active tab's (not an agent's or a sleeping
/// one's).
pub fn front_page(app: &AppHandle) -> Option<(String, bool)> {
    let popup = focused_popup(app);
    let state = state::lock(app);
    if let Some((label, _)) = popup {
        let private = state.popups.get(&label)?.private;
        return Some((label, private));
    }
    state
        .active_tab()
        .filter(|t| t.agent.is_none() && !t.discarded)
        .map(|t| (t.label(), t.incognito))
}

/// Close the pop-ups opened from windows of `profile` (it is being deleted).
pub fn close_popups_of(app: &AppHandle, profile: u64) {
    let labels: Vec<String> = state::lock(app)
        .popups
        .iter()
        .filter(|(_, p)| p.profile == profile)
        .map(|(label, _)| label.clone())
        .collect();
    for label in labels {
        if let Some(window) = app.get_webview_window(&label) {
            native::abort_sheets(window.as_ref());
            let _ = window.close();
        }
    }
}

/// A pop-up's page called `window.close()` — `ns_window` is the address of
/// its NSWindow (its HWND). Only pop-ups are ever closed this way, never the browser.
pub fn close_popup_window(app: &AppHandle, ns_window: usize) {
    defer_main(app, move |app| {
        for (label, window) in app.webview_windows() {
            #[cfg(target_os = "macos")]
            let same = window.ns_window().is_ok_and(|p| p as usize == ns_window);
            #[cfg(windows)]
            let same = window.hwnd().is_ok_and(|p| p.0 as usize == ns_window);
            #[cfg(not(any(target_os = "macos", windows)))]
            let same = false;
            if label.starts_with(POPUP_PREFIX) && same {
                let _ = window.close();
            }
        }
    });
}

// ---- tab management ---------------------------------------------------------

/// Switch to the tab with the given id. If it was discarded (memory saver), its
/// webview is recreated first — reloading the page it was showing.
pub fn select_tab(app: &AppHandle, id: usize) {
    let (revive, win, other_window) = {
        let mut state = state::lock(app);
        let focused = state.focused_label();
        let Some(w) = state.win_of_tab_mut(id) else {
            return;
        };
        let Some(i) = w.activate(id) else {
            return;
        };
        let win = w.label.clone();
        let tab = &mut w.tabs[i];
        let revive = if tab.discarded {
            tab.discarded = false;
            tab.loading = true;
            true
        } else {
            false
        };
        (
            revive,
            win.clone(),
            focused.as_deref() != Some(win.as_str()),
        )
    };
    // A tab in another window (e.g. picked from tab search): bring that
    // window forward too.
    if other_window {
        if let Some(window) = app.get_window(&win) {
            crate::windows::to_front(&window);
        }
        state::lock(app).focused = win.clone();
    }
    // `active` already points at the tab, so the new webview is created in
    // place (no create → hide → show round trip).
    if revive && !build_tab(app, id) {
        if let Some(tab) = state::lock(app).tab_mut(id) {
            tab.discarded = true;
            tab.loading = false;
        }
    }
    // The other pane of its split shows too: it may have been asleep.
    let partner = {
        let state = state::lock(app);
        state
            .win(&win)
            .and_then(|w| w.partner_of(id))
            .filter(|p| state.tab(*p).is_some_and(|t| t.discarded))
    };
    if let Some(p) = partner {
        revive_tab(app, p);
    }
    layout::relayout(app);
    emit_current(app);
    // The link bubble belonged to the page that was showing.
    if let Some(v) = app.get_webview(&label_for(id)) {
        native::hide_status_bubble(&v);
    }
    // Give keyboard focus to the page.
    focus_tab(app, id);
}

/// Select the tab at `index` (⌘1…⌘8; ⌘9 = last).
pub fn select_index(app: &AppHandle, index: usize, last: bool) {
    let id = {
        let state = state::lock(app);
        state.focused().and_then(|w| {
            if last {
                w.tabs.last().map(|t| t.id)
            } else {
                w.tabs.get(index).map(|t| t.id)
            }
        })
    };
    if let Some(id) = id {
        select_tab(app, id);
    }
}

/// Cycle to the next/previous tab in strip order (passing over tabs folded
/// away in collapsed groups).
pub fn select_relative(app: &AppHandle, delta: isize) {
    let id = state::lock(app)
        .focused()
        .and_then(|w| w.relative_tab(delta));
    if let Some(id) = id {
        select_tab(app, id);
    }
}

/// Menu "Show Next/Previous Tab": by recent use when the MRU switcher is on
/// (one step, applied immediately — there is no modifier to release), else in
/// strip order.
pub fn cycle(app: &AppHandle, delta: isize) {
    if store::lock(app).settings.mru_tab_switching {
        switcher_step(app, delta);
        switcher_commit(app);
    } else {
        select_relative(app, delta);
    }
}

// ---- ⌃⇥ tab switcher (most recently used) -----------------------------------

/// What the chrome renders for the switcher (`null` when it closes).
#[derive(serde::Serialize, Clone)]
struct SwitcherView {
    tabs: Vec<Tab>,
    selected: usize,
}

fn emit_switcher(app: &AppHandle, chrome: &str, view: Option<SwitcherView>) {
    let _ = app.emit_to(chrome, "switcher", view);
}

/// Key monitor callback: ⌃⇥ steps the switcher (opening it on the first
/// press), Esc cancels it, releasing ⌃ commits. Returns whether the key was
/// consumed — ⌃⇥ only when MRU switching is on (else the menu's strip-order
/// accelerator handles it), Esc only while the switcher is open.
pub fn on_key(app: &AppHandle, action: native::KeyAction) -> bool {
    match action {
        native::KeyAction::Cycle(delta) => {
            if !store::lock(app).settings.mru_tab_switching {
                return false;
            }
            switcher_step(app, delta);
            true
        }
        native::KeyAction::Escape => switcher_cancel(app),
        native::KeyAction::ControlReleased => {
            switcher_commit(app);
            false
        }
    }
}

/// Open the switcher (previous tab pre-selected) or move its highlight by
/// `delta`. Grows the chrome over the whole window so the overlay can paint
/// above the page. No-op with fewer than two tabs.
pub fn switcher_step(app: &AppHandle, delta: isize) {
    let (view, opened, chrome) = {
        let mut state = state::lock(app);
        let Some(w) = state.focused_mut() else {
            return;
        };
        let was_open = w.switcher.is_some();
        let Some(sw) = w.switcher_step(delta).cloned() else {
            return;
        };
        let tabs = sw.ids.iter().filter_map(|id| w.tab(*id).cloned()).collect();
        let chrome = w.chrome.clone();
        if !was_open {
            crate::dbg_log!("switcher open: {:?} selected {}", sw.ids, sw.selected);
        }
        (
            SwitcherView {
                tabs,
                selected: sw.selected,
            },
            !was_open,
            chrome,
        )
    };
    if opened {
        layout::relayout(app);
    }
    emit_switcher(app, &chrome, Some(view));
}

/// Close the switcher and switch to the highlighted tab (or `pick`).
fn switcher_close(app: &AppHandle, pick: Option<usize>) -> bool {
    let (target, chrome) = {
        let mut state = state::lock(app);
        let Some(w) = state.windows.iter_mut().find(|w| w.switcher.is_some()) else {
            return false;
        };
        let sw = w.switcher.take().unwrap_or_else(|| unreachable!());
        (pick.or_else(|| sw.selected_id()), w.chrome.clone())
    };
    layout::relayout(app);
    emit_switcher(app, &chrome, None);
    if let Some(id) = target {
        crate::dbg_log!("switcher commit → tab {id}");
        select_tab(app, id);
    }
    true
}

/// Switch to the highlighted tab (⌃ released). Returns whether it was open.
pub fn switcher_commit(app: &AppHandle) -> bool {
    switcher_close(app, None)
}

/// Switch to `id` (a card was clicked).
pub fn switcher_pick(app: &AppHandle, id: usize) {
    switcher_close(app, Some(id));
}

/// Close the switcher without switching (Esc, click outside, focus lost).
pub fn switcher_cancel(app: &AppHandle) -> bool {
    let closed: Vec<String> = {
        let mut state = state::lock(app);
        state
            .windows
            .iter_mut()
            .filter_map(|w| w.switcher.take().map(|_| w.chrome.clone()))
            .collect()
    };
    if closed.is_empty() {
        return false;
    }
    layout::relayout(app);
    for chrome in closed {
        emit_switcher(app, &chrome, None);
    }
    true
}

/// The chrome asks for room over the page for its address-bar dropdown
/// (`None` when it closes). Coordinates are the chrome webview's size.
pub fn set_dropdown_overlay(app: &AppHandle, chrome: &str, size: Option<(f64, f64)>) {
    {
        let mut state = state::lock(app);
        let Some(w) = state.windows.iter_mut().find(|w| w.chrome == chrome) else {
            return;
        };
        if w.dropdown_overlay == size {
            return;
        }
        w.dropdown_overlay = size;
    }
    layout::relayout(app);
}

/// Close the tab's webview and free the page's memory.
///
/// wry leaks the WKWebView object on close, so the page would otherwise live
/// on inside its WebContent process. We always close the page (`_close`), and
/// when nothing else uses the process — the tab shows external content
/// (internal pages may share the chrome UI's process) and no other live tab or
/// the chrome runs in the same process (WebKit co-hosts same-site tabs) — we
/// have WebKit terminate the process outright. Must be called with no state
/// lock held.
fn teardown_webview(app: &AppHandle, id: usize, external: bool, incognito: bool) {
    let label = label_for(id);
    let others: Vec<String> = state::lock(app)
        .all_tabs()
        .filter(|t| t.id != id && !t.discarded)
        .map(Tab::label)
        .collect();
    let Some(view) = app.get_webview(&label) else {
        crate::agent::on_teardown(app, id, None);
        return;
    };
    // Take it off screen first so nothing paints/focuses it while it goes.
    let _ = view.hide();
    // An agent tab: answer a dialog it left open, drop its capture.
    crate::agent::on_teardown(app, id, Some(&view));
    // Private (or agent) tab: its cookies/cache/storage live in an ephemeral data store
    // that wry's leaked WKWebView would otherwise keep alive in the Networking
    // process until quit — wipe it now, while we still have the handle.
    // (On Windows it may have it in common with others that stay.)
    #[cfg(windows)]
    let incognito = incognito && crate::win::last_of_session(&view);
    if incognito {
        let _ = view.clear_all_browsing_data();
    }
    let mut terminate = external;
    if terminate {
        if let Some(pid) = native::web_process_pid(&view) {
            let mut protected: HashSet<i32> = HashSet::new();
            for chrome in chrome_labels(app) {
                if let Some(chrome) = app.get_webview(&chrome) {
                    protected.extend(native::web_process_pid(&chrome));
                }
            }
            for other in others {
                if let Some(v) = app.get_webview(&other) {
                    protected.extend(native::web_process_pid(&v));
                }
            }
            terminate = !protected.contains(&pid);
        } else {
            terminate = false;
        }
    }
    // Its downloads would end with it: WebView2 has them.
    #[cfg(windows)]
    let parked = native::park(&view);
    // Drop our KVO observer (it retains the WKWebView) before closing.
    native::forget(&label);
    crate::passwords::forget(&label);
    layout::forget(app, &label);
    #[cfg(windows)]
    if parked {
        return;
    }
    // Close the Tauri webview FIRST (drops wry's delegates and Tauri's
    // reload-on-terminate handler), then tear the page down on the retained
    // WKWebView with nothing left to call back into us — and do that on the
    // next run-loop turn, never inside the IPC/menu callout that asked for the
    // close, so WebKit is not re-entered from one of its own callbacks.
    let page = native::retain_page(&view);
    let _ = view.close();
    if let Some(page) = page {
        defer_main(app, move |_| {
            if terminate {
                page.terminate_process();
            }
            page.close();
        });
    }
}

/// May the memory saver take tab `t` at all? Not a private one (its session
/// would be lost), nor a pinned one (kept open on purpose), nor a page a
/// site made up (it couldn't be loaded again). What only its page knows is
/// asked right before (`discard_tabs`).
fn may_sleep(t: &Tab) -> bool {
    #[cfg(windows)]
    if crate::win::tools::shown(&t.label()) {
        return false;
    }
    !t.incognito && !t.discarded && !t.pinned && !url_util::made_up(&t.url)
}

/// Memory saver: free background tabs idle longer than the configured threshold
/// by closing their webview (and terminating its WebContent process when
/// safe). The tab comes back as it was when re-selected: page, history and
/// scroll position.
pub fn discard_idle(app: &AppHandle) {
    let threshold_min = store::lock(app).settings.discard_after_min;
    if threshold_min == 0 {
        return;
    }
    let now = Instant::now();
    let ids: Vec<usize> = {
        let state = state::lock(app);
        let mut behind: Vec<(Instant, &Tab)> = state
            .all_tabs()
            .filter(|t| !state.is_shown(t.id) && may_sleep(t) && !t.audible)
            .filter_map(|t| Some((t.last_active?, t)))
            .collect();
        behind.sort_by_key(|(last, _)| std::cmp::Reverse(*last));
        behind
            .into_iter()
            .enumerate()
            .filter(|(_newer, (last, t))| {
                #[cfg(windows)]
                let threshold_min = crate::win::memory::sleep_after(threshold_min, *_newer);
                let threshold = Duration::from_secs(threshold_min * 60);
                // An agent tab sleeps like any other — idle since the agent
                // last used it, and never while a call is working in it.
                now.duration_since(*last) >= threshold
                    && (t.agent.is_none() || crate::agent::idle_for(t.id, threshold))
            })
            .map(|(_, (_, t))| t.id)
            .collect()
    };
    discard_tabs(app, &ids);
}

/// Discard every background tab right now (Settings ▸ Performance ▸ "Sleep background tabs").
pub fn discard_all_background(app: &AppHandle) {
    let ids: Vec<usize> = {
        let state = state::lock(app);
        state
            .all_tabs()
            .filter(|t| !state.is_shown(t.id) && may_sleep(t))
            .filter(|t| t.agent.is_none() || !crate::agent::busy(t.id))
            .map(|t| t.id)
            .collect()
    };
    discard_tabs(app, &ids);
}

/// Tabs whose page was asked `page_world::unsent` and hasn't answered.
static ASKED: std::sync::Mutex<Option<HashSet<usize>>> = std::sync::Mutex::new(None);

fn asked() -> std::sync::MutexGuard<'static, Option<HashSet<usize>>> {
    ASKED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Put background tabs to sleep — not one that is in a call, has a download
/// running, or has something typed in it that wasn't sent.
fn discard_tabs(app: &AppHandle, ids: &[usize]) {
    for id in ids.iter().copied() {
        let label = label_for(id);
        let view = app.get_webview(&label);
        let (Some(view), false) = (view, label.starts_with(state::AGENT_LABEL_PREFIX)) else {
            sleep(app, id); // (an agent's pages hold nothing of the owner's)
            continue;
        };
        if native::downloading(&label) || native_page::capturing(&view) {
            continue;
        }
        if !asked().get_or_insert_with(HashSet::new).insert(id) {
            continue; // still waiting for its answer
        }
        // Nothing typed: the answer is there before this returns.
        let now = std::sync::Arc::new(AtomicBool::new(true));
        let (h, at_once) = (app.clone(), now.clone());
        page_world::unsent(
            &view,
            Box::new(move |unsent| {
                asked().as_mut().map(|s| s.remove(&id));
                if unsent {
                    crate::dbg_log!("tab {id} stays awake: something typed wasn't sent");
                } else if at_once.load(Ordering::SeqCst) {
                    sleep(&h, id);
                } else {
                    // Inside WebKit's callout, and time has passed.
                    defer_main(&h, move |app| {
                        let still = {
                            let state = state::lock(app);
                            state
                                .tab(id)
                                .is_some_and(|t| !state.is_shown(id) && may_sleep(t))
                        };
                        if still {
                            sleep(app, id);
                        }
                    });
                }
            }),
        );
        now.store(false, Ordering::SeqCst);
    }
}

/// Free tab `id`'s page, keeping what it takes to bring it back.
fn sleep(app: &AppHandle, id: usize) {
    let slept = keep_state(app, id);
    // Mark first so a concurrent process-sharing check sees it as gone.
    let (external, ephemeral) = {
        let mut state = state::lock(app);
        let Some(tab) = state.tab_mut(id) else {
            return;
        };
        tab.discarded = true;
        tab.slept = slept;
        tab.loading = false;
        tab.can_back = false;
        tab.can_forward = false;
        tab.audible = false;
        tab.progress = 0.0;
        tab.reader = "";
        (!tab.is_internal(), tab.ephemeral())
    };
    // (Private tabs are never discarded — see `may_sleep`; an agent's
    // temporary store is wiped like theirs.)
    teardown_webview(app, id, external, ephemeral);
    emit_current(app);
}

/// History and scroll position of the owner's tab `id`, about to lose its
/// web view. A private tab's are never kept, nor a made-up page's (it is
/// gone with its site's tab).
pub(crate) fn keep_state(app: &AppHandle, id: usize) -> Option<Vec<u8>> {
    let wanted = state::lock(app)
        .tab(id)
        .is_some_and(|t| t.owners() && !t.discarded && !url_util::made_up(&t.url));
    let view = app.get_webview(&label_for(id)).filter(|_| wanted)?;
    native_page::page_state(&view)
}

/// The web view of tab `label`, which was asleep, is there (`WAKE`): it
/// takes its history back, which loads the page it was on. Without one — or
/// when that page can only be had by sending a form again — it loads the
/// address.
pub fn tab_wakes(app: &AppHandle, label: &str) {
    let Some(id) = id_of_label(app, label) else {
        return;
    };
    defer_main(app, move |app| {
        let Some(view) = app.get_webview(&label_for(id)) else {
            return;
        };
        let (slept, url, page) = {
            let mut state = state::lock(app);
            let Some(t) = state.tab_mut(id) else {
                return;
            };
            (t.slept.take(), t.url.clone(), t.page.clone())
        };
        if slept.is_some_and(|s| native_page::restore(&view, s)) {
            return;
        }
        let url = if url.is_empty() {
            let base = app
                .get_webview(&focused_chrome_label(app))
                .and_then(|c| native::page_url(&c));
            let page = if page.is_empty() {
                url_util::NEW_TAB_PAGE
            } else {
                &page
            };
            base.and_then(|b| b.join(page).ok())
        } else {
            Url::parse(&url).ok()
        };
        if let Some(url) = url {
            if url_util::is_internal(url.as_str()) {
                native::expect_app_load(view.label(), &url);
            }
            native::comes_back(view.label(), url.as_str());
            let _ = view.navigate(url);
        }
    });
}

/// Close the active tab (used by the menu's Close Tab item).
pub fn close_active(app: &AppHandle) {
    let id = state::lock(app).active_tab().map(|t| t.id);
    if let Some(id) = id {
        close_tab(app, id);
    }
}

/// Tabs asked to close whose page hasn't answered yet (`beforeunload`).
static CLOSING: std::sync::Mutex<Option<HashSet<usize>>> = std::sync::Mutex::new(None);

fn closing() -> std::sync::MutexGuard<'static, Option<HashSet<usize>>> {
    CLOSING.lock().unwrap_or_else(|e| e.into_inner())
}

/// How long a page may take to answer "may I close you?" before the tab is
/// closed anyway (a hung page must not keep its tab open). A "Leave this
/// page?" sheet that is showing extends it.
const CLOSE_GRACE: Duration = Duration::from_millis(1500);

/// The user closes tab `id` (⌘W, ×, menus). A live web page is asked first:
/// WebKit runs its `beforeunload`, which may put up "Leave this page?" —
/// the tab then closes when the page agrees (`page_closed`), or stays
/// ("Stay on Page"). Internal and sleeping tabs close at once.
pub fn close_tab(app: &AppHandle, id: usize) {
    // An agent's tab never asks "Leave this page?".
    let live_web_page = state::lock(app)
        .tab(id)
        .is_some_and(|t| !t.discarded && !t.url.is_empty() && t.agent.is_none());
    let view = app.get_webview(&label_for(id));
    let (true, Some(view)) = (live_web_page, view) else {
        close_tab_now(app, id);
        return;
    };
    {
        let mut c = closing();
        let set = c.get_or_insert_with(HashSet::new);
        if !set.insert(id) {
            // Asked again while the page is deciding: unless it is showing
            // its question, stop waiting.
            drop(c);
            if !native::sheet_showing(&view) {
                closing().as_mut().map(|s| s.remove(&id));
                close_tab_now(app, id);
            }
            return;
        }
    }
    if native::try_close(&view) {
        closing().as_mut().map(|s| s.remove(&id));
        close_tab_now(app, id);
        return;
    }
    arm_close_grace(app, id);
}

fn arm_close_grace(app: &AppHandle, id: usize) {
    let h = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(CLOSE_GRACE);
        let inner = h.clone();
        let _ = h.run_on_main_thread(move || {
            let pending = closing().as_ref().is_some_and(|s| s.contains(&id));
            if !pending {
                return;
            }
            let asking = inner
                .get_webview(&label_for(id))
                .is_some_and(|v| native::sheet_showing(&v));
            if asking {
                arm_close_grace(&inner, id);
            } else {
                crate::dbg_log!("tab {id}: page did not answer the close request — closing");
                closing().as_mut().map(|s| s.remove(&id));
                close_tab_now(&inner, id);
            }
        });
    });
}

fn id_of_label(app: &AppHandle, label: &str) -> Option<usize> {
    state::lock(app)
        .all_tabs()
        .find(|t| t.label() == label)
        .map(|t| t.id)
}

/// The page of tab `label` agreed to close (WebKit's `webViewDidClose:`).
pub fn page_closed(app: &AppHandle, label: &str) {
    let Some(id) = id_of_label(app, label) else {
        return;
    };
    let was_pending = closing().as_mut().is_some_and(|s| s.remove(&id));
    // Its window is closing and asked it: the window goes on with its next
    // page and tears this one down with the rest.
    if crate::windows::page_agreed(app, id) {
        return;
    }
    // (On Windows its web view is gone by now, whoever asked for it.)
    if was_pending || cfg!(windows) {
        defer_main(app, move |app| close_tab_now(app, id));
    }
}

/// "Stay on Page": the tab stays (and so does its window, if it was
/// closing).
pub fn close_cancelled(app: &AppHandle, label: &str) {
    if let Some(id) = id_of_label(app, label) {
        closing().as_mut().map(|s| s.remove(&id));
        crate::windows::page_stayed(id);
    }
}

/// Bring tab `label` forward, and its window (one behind the others, or in
/// the Dock, asking "Leave this page?").
pub fn reveal(app: &AppHandle, label: &str) {
    if let Some(id) = id_of_label(app, label) {
        defer_main(app, move |app| {
            select_tab(app, id);
            let win = state::lock(app).window_of(id);
            if let Some(win) = win {
                crate::incoming::bring_forward(app, &win);
            }
        });
    }
}

/// Context menu "Open Link in New Window" / "Open Link in Private Tab".
pub fn open_link_elsewhere(app: &AppHandle, opener_label: &str, url: Url, private: bool) {
    if crate::webapp::active() {
        // A web app has no other windows or private tabs: route the link.
        crate::webapp::route_link(app, url.as_str());
        return;
    }
    // Where it was clicked: a tab's window, or a pop-up of a profile.
    let (win, profile, was_private) = {
        let state = state::lock(app);
        let tab = state.windows.iter().find_map(|w| {
            let t = w.tabs.iter().find(|t| t.label() == opener_label)?;
            Some((Some(w.label.clone()), w.profile, t.incognito))
        });
        let popup = || {
            let p = state.popups.get(opener_label)?;
            Some((None, p.profile, p.private))
        };
        match tab.or_else(popup) {
            Some(found) => found,
            None => return, // closed meanwhile
        }
    };
    let win = if private {
        win.or_else(|| crate::windows::window_for(app, profile))
    } else {
        crate::windows::create_window_in(app, None, profile)
    };
    if let Some(win) = win {
        open_url_in(app, &win, url, private || was_private);
    }
}

/// Close tab `id` right away (no `beforeunload`). Frees the page's RAM (see
/// `teardown_webview`). A window that loses its last tab closes — unless it
/// is the only window, which gets a fresh home tab instead.
pub fn close_tab_now(app: &AppHandle, id: usize) {
    close_tab_as(app, id, true);
}

/// The tab or pop-up `label` was opened for a file only (`native::
/// did_become_download`): it never had a page, so it goes, and the page the
/// link was on is back in front.
pub fn close_empty(app: &AppHandle, label: &str) {
    let label = label.to_string();
    defer_main(app, move |app| {
        if label.starts_with(POPUP_PREFIX) {
            if let Some(window) = app.get_webview_window(&label) {
                let _ = window.close();
            }
            return;
        }
        let Some(id) = id_of_label(app, &label) else {
            return;
        };
        // An installed web app's only page: closing it would end the app.
        let (opener, last) = {
            let state = state::lock(app);
            let Some(w) = state.windows.iter().find(|w| w.index_of(id).is_some()) else {
                return;
            };
            let front = w.active_tab().is_some_and(|t| t.id == id);
            let opener = w.tab(id).and_then(|t| t.opener);
            (
                opener.filter(|o| front && w.index_of(*o).is_some()),
                w.tabs.len() == 1,
            )
        };
        if last && crate::webapp::active() {
            return;
        }
        if let Some(opener) = opener {
            select_tab(app, opener);
        }
        close_tab_as(app, id, false);
    });
}

/// `remember`: Reopen Closed Tab can bring it back.
fn close_tab_as(app: &AppHandle, id: usize, remember: bool) {
    let slept = if remember { keep_state(app, id) } else { None };
    let closed = {
        let mut state = state::lock(app);
        let windows = state.windows.len();
        let Some(w) = state.win_of_tab_mut(id) else {
            return;
        };
        let profile = w.profile;
        let was_active = w.active_tab().is_some_and(|t| t.id == id);
        let tab = w.remove(id);
        let info = (
            w.label.clone(),
            w.tabs.is_empty(),
            w.active_tab().map(|t| t.id),
            was_active,
            windows > 1,
        );
        tab.map(|mut tab| {
            if slept.is_some() {
                tab.slept = slept; // (one closed asleep has its own)
            }
            if remember {
                state.remember_closed(&tab, profile);
            }
            (tab.discarded, !tab.is_internal(), tab.ephemeral(), info)
        })
    };
    let Some((
        was_discarded,
        external,
        incognito,
        (win, now_empty, active_id, was_active, other_windows),
    )) = closed
    else {
        return;
    };
    // Its HTTPS-first choices (a typed `http://` site) go with it.
    crate::https_first::forget(&label_for(id));
    // Last tab of a secondary window — or a web app's page: the window goes
    // with it (for a web app, the app quits).
    if now_empty && (other_windows || crate::webapp::active()) {
        if !was_discarded {
            teardown_webview(app, id, external, incognito);
        }
        crate::windows::close_window(app, &win);
        return;
    }
    // Bring the neighbour (or a fresh home tab) forward — it takes focus and
    // covers the closing view — then tear the old page down.
    if now_empty {
        open_home_in(app, &win, false);
    } else if was_active {
        // The newly active tab may be asleep — wake it. (Closing the focused
        // pane of a split: the other pane fills the page area.)
        if let Some(aid) = active_id {
            select_tab(app, aid);
        }
    } else {
        // A background tab: the page on screen stays as it is — or, for the
        // unfocused pane of the split on screen, the focused pane takes the
        // whole page area.
        layout::relayout(app);
        emit_current(app);
    }
    if was_discarded {
        return;
    }
    // (Windows: it may have to cover the next one until that is painted.)
    #[cfg(windows)]
    crate::win::handover::when_gone(app, &label_for(id), move |app| {
        teardown_webview(app, id, external, incognito);
    });
    #[cfg(not(windows))]
    teardown_webview(app, id, external, incognito);
}

/// A window is closing: tear down every live tab in it (the same careful way
/// closing a tab does). Its records go with the window's state.
pub fn teardown_window_tabs(app: &AppHandle, win: &str) {
    let tabs: Vec<(usize, bool, bool, bool)> = state::lock(app)
        .win(win)
        .map(|w| {
            w.tabs
                .iter()
                .map(|t| (t.id, t.discarded, !t.is_internal(), t.ephemeral()))
                .collect()
        })
        .unwrap_or_default();
    // Mark them gone first so the process-sharing checks don't count them.
    if let Some(w) = state::lock(app).win_mut(win) {
        for t in &mut w.tabs {
            t.discarded = true;
        }
    }
    for (id, discarded, external, incognito) in tabs {
        crate::https_first::forget(&label_for(id));
        if !discarded {
            teardown_webview(app, id, external, incognito);
        }
    }
}

/// Make sure tab `id` (its window's active tab) has a live webview — a tab
/// woken without switching windows or moving keyboard focus — and the
/// other pane of its split, which shows with it.
pub fn wake(app: &AppHandle, id: usize) {
    let asleep: Vec<usize> = {
        let state = state::lock(app);
        let partner = state
            .windows
            .iter()
            .find(|w| w.index_of(id).is_some())
            .and_then(|w| w.partner_of(id).filter(|_| w.is_visible(id)));
        std::iter::once(id)
            .chain(partner)
            .filter(|t| state.tab(*t).is_some_and(|t| t.discarded))
            .collect()
    };
    for t in asleep {
        revive_tab(app, t);
    }
    layout::relayout(app);
    emit_current(app);
}

/// Rebuild an asleep tab's webview (it goes back to its page). Leaves it asleep
/// when that fails.
fn revive_tab(app: &AppHandle, id: usize) {
    let revive = {
        let mut state = state::lock(app);
        match state.tab_mut(id) {
            Some(t) if t.discarded => {
                t.discarded = false;
                t.loading = true;
                if t.agent.is_none() {
                    native::comes_back(&t.label(), &t.url);
                }
                true
            }
            _ => false,
        }
    };
    if revive && !build_tab(app, id) {
        if let Some(t) = state::lock(app).tab_mut(id) {
            t.discarded = true;
            t.loading = false;
        }
    }
}

/// Pin / unpin tab `id`: pinned tabs sit, icon-only, at the start of the
/// strip (in pin order) and come back with the session. Pinning ends its
/// split and takes it out of its group (`strip.rs`).
pub fn toggle_pinned(app: &AppHandle, id: usize) {
    {
        let mut state = state::lock(app);
        let Some(w) = state.win_of_tab_mut(id) else {
            return;
        };
        let Some(pinned) = w.tab(id).map(|t| !t.pinned) else {
            return;
        };
        w.set_pinned(id, pinned);
    }
    // A pane that left its split may change what shows.
    layout::relayout(app);
    emit_current(app);
}

/// Mute / unmute tab `id`.
pub fn toggle_muted(app: &AppHandle, id: usize) {
    let muted = {
        let mut state = state::lock(app);
        let Some(t) = state.tab_mut(id) else {
            return;
        };
        t.muted = !t.muted;
        t.muted
    };
    if let Some(view) = app.get_webview(&label_for(id)) {
        native::set_muted(&view, muted);
    }
    emit_current(app);
}

thread_local! {
    /// The next tab registered is one being reopened, with this history.
    static REOPENING: Cell<Option<Option<Vec<u8>>>> = const { Cell::new(None) };
}

/// `REOPENING` for as long as this lives (it may switch to a tab instead).
struct Reopening;

impl Reopening {
    fn new(slept: Option<Vec<u8>>) -> Self {
        REOPENING.with(|r| r.set(Some(slept)));
        Reopening
    }
}

impl Drop for Reopening {
    fn drop(&mut self) {
        REOPENING.with(|r| r.set(None));
    }
}

/// Reopen the tab most recently closed in the focused window's profile
/// (⌘⇧T) — back into its group when that group is still open in the focused
/// window (at its end).
pub fn reopen_closed(app: &AppHandle) {
    let closed = {
        let mut state = state::lock(app);
        let profile = state.focused().map(|w| w.profile);
        profile.and_then(|p| state.take_closed(p))
    };
    if let Some(closed) = closed {
        open_closed(app, closed);
    }
}

/// One of History ▸ Recently Closed.
pub fn reopen_closed_tab(app: &AppHandle, id: usize) {
    let closed = {
        let mut state = state::lock(app);
        let profile = state.focused().map(|w| w.profile);
        profile.and_then(|p| state.take_closed_tab(id, p))
    };
    if let Some(closed) = closed {
        open_closed(app, closed);
    }
}

fn open_closed(app: &AppHandle, closed: state::ClosedTab) {
    let last_of_group = closed.group.and_then(|g| {
        state::lock(app)
            .focused()
            .and_then(|w| w.group_members(g).last().copied())
    });
    let _reopening = Reopening::new(closed.slept);
    if let Some(last) = last_of_group {
        let url = Url::parse(&closed.url)
            .map(|u| u.to_string())
            .unwrap_or_default();
        let page = if url.is_empty() && closed.page.is_empty() {
            url_util::NEW_TAB_PAGE.to_string()
        } else {
            closed.page
        };
        open_after(app, last, url, page, true);
        return;
    }
    if closed.url.is_empty() {
        if closed.page.is_empty() || closed.page == url_util::NEW_TAB_PAGE {
            open_home(app, false);
        } else {
            open_internal(app, &closed.page);
        }
    } else if let Ok(u) = Url::parse(&closed.url) {
        open_external(app, u);
    }
}

/// ↵ on the unchanged address of a page a site made up: it can't be opened
/// (it would be searched for), only loaded again. Was `input` that?
pub fn reload_made_up(app: &AppHandle, input: &str) -> bool {
    let unchanged = state::lock(app)
        .active_tab()
        .is_some_and(|t| url_util::made_up(&t.url) && t.url.trim() == input.trim());
    if unchanged {
        reload(app);
        focus_page(app);
    }
    unchanged
}

/// Navigate the active tab to `url` — Foxlite's own doing (the address
/// bar, Home, a bookmark), so one of its own pages may load there
/// (`native::expect_app_load`; a page asking for one is refused).
pub fn navigate_active(app: &AppHandle, url: Url) {
    with_active(app, |v| {
        if url_util::is_internal(url.as_str()) {
            native::expect_app_load(v.label(), &url);
        }
        native::owner_goes(v.label(), url.as_str());
        let _ = v.navigate(url);
    });
}

/// Toolbar ▸ Home: the home page in the focused window's active tab (the
/// bundled page, on the app's own origin — taken from the chrome's address,
/// so it is right on every platform).
pub fn go_home(app: &AppHandle) {
    let (incognito, home) = {
        let state = state::lock(app);
        match state.active_tab() {
            Some(t) => (
                t.incognito,
                t.is_internal() && t.page == url_util::NEW_TAB_PAGE,
            ),
            None => return,
        }
    };
    if home {
        return;
    }
    let Some(base) = app
        .get_webview(&focused_chrome_label(app))
        .and_then(|c| native::page_url(&c))
    else {
        return;
    };
    let page = if incognito {
        format!("{}?incognito=1", url_util::NEW_TAB_PAGE)
    } else {
        url_util::NEW_TAB_PAGE.to_string()
    };
    if let Ok(url) = base.join(&page) {
        navigate_active(app, url);
        focus_page(app);
    }
}

/// Run a snippet of JS in the active tab.
pub fn run_js_active(app: &AppHandle, js: &str) {
    with_active(app, |v| {
        let _ = v.eval(js);
    });
}

pub fn go_back(app: &AppHandle) {
    with_front(app, |v| {
        if !native::go_back(v) {
            let _ = v.eval("history.back()");
        }
    });
}

pub fn go_forward(app: &AppHandle) {
    with_front(app, |v| {
        if !native::go_forward(v) {
            let _ = v.eval("history.forward()");
        }
    });
}

pub fn reload(app: &AppHandle) {
    with_front(app, native::reload);
}

pub fn stop_loading(app: &AppHandle) {
    with_front(app, |v| {
        if !native::stop_loading(v) {
            let _ = v.eval("window.stop()");
        }
    });
}

pub fn print_active(app: &AppHandle) {
    with_front(app, |v| {
        let _ = v.print();
    });
}

pub fn reload_ignoring_cache(app: &AppHandle) {
    with_front(app, |v| {
        if !native::reload_from_origin(v) {
            let _ = v.eval("location.reload(true)");
        }
    });
}

// ---- developer tools --------------------------------------------------------

/// Open/close the Web Inspector for the active tab (⌥⌘I).
pub fn toggle_devtools(app: &AppHandle) {
    with_active(app, |v| {
        if !native::can_inspect(v) {
            notice(app, "The Web Inspector is off for this page");
            return;
        }
        #[cfg(windows)]
        crate::win::tools::toggle(v);
        #[cfg(not(windows))]
        if v.is_devtools_open() {
            v.close_devtools();
        } else {
            v.open_devtools();
        }
    });
}

/// Capture the active page's live DOM and show it in a "View Source" tab.
pub fn view_source(app: &AppHandle) {
    let (label, url) = {
        let state = state::lock(app);
        match state.active_tab() {
            Some(t) if !t.discarded => (t.label(), t.url.clone()),
            _ => return,
        }
    };
    let Some(view) = app.get_webview(&label) else {
        return;
    };
    let cb_app = app.clone();
    let _ = view.eval_with_callback(
        "(function(){try{return document.documentElement.outerHTML}catch(e){return ''}})()",
        move |result| {
            let mut html = serde_json::from_str::<String>(&result).unwrap_or_default();
            if html.len() > SOURCE_CAP {
                let mut cut = SOURCE_CAP;
                while !html.is_char_boundary(cut) {
                    cut -= 1;
                }
                html.truncate(cut);
                html.push_str("\n<!-- … truncated by Foxlite (page source larger than 8 MB) -->\n");
            }
            state::lock(&cb_app).pending_source = Some((url.clone(), html));
            open_new(&cb_app, String::new(), "source.html".into(), false);
        },
    );
}

/// The (url, html) captured by `view_source`, handed to the source page once.
pub fn take_view_source(app: &AppHandle) -> Option<(String, String)> {
    state::lock(app).pending_source.take()
}

/// Apply a new User-Agent to every open tab (new tabs pick it up on creation).
pub fn set_user_agent_all(app: &AppHandle, ua: &str) {
    for view in tab_webviews(app) {
        native::set_user_agent(&view, ua.to_string());
    }
}

/// Wipe cookies, caches, storage and the logins given to login prompts of the
/// focused window's profile (never private tabs', nor another profile's). Its
/// chrome UI uses the same data store as its tabs, so clearing through that
/// clears it for all of them — even when every tab is private or asleep.
pub fn clear_site_data(app: &AppHandle) {
    if let Some(chrome) = app.get_webview(&focused_chrome_label(app)) {
        let _ = chrome.clear_all_browsing_data();
        crate::native_privacy::clear_logins_of(&chrome);
    }
}

/// All live tab webviews (`tab-*`, and agents' `agent-*`).
pub(crate) fn tab_webviews(app: &AppHandle) -> Vec<tauri::Webview> {
    app.webviews()
        .into_iter()
        .filter(|(label, _)| state::is_tab_label(label))
        .map(|(_, v)| v)
        .collect()
}

/// The page the keys go to: the front pop-up's, else the active tab's.
fn with_front(app: &AppHandle, f: impl FnOnce(&tauri::Webview)) {
    match focused_popup(app) {
        Some((_, window)) => f(window.as_ref()),
        None => with_active(app, f),
    }
}

fn with_active(app: &AppHandle, f: impl FnOnce(&tauri::Webview)) {
    let label = state::lock(app).active_tab().map(Tab::label);
    if let Some(view) = label.and_then(|l| app.get_webview(&l)) {
        f(&view);
    }
}

/// JS for `window.find` with `query` safely embedded. A JSON string literal
/// is a valid JS string literal (quotes, backslashes, newlines and U+2028/9
/// are all escaped), so no query can break out of the call.
fn find_js(query: &str, forward: bool) -> String {
    // (U+2028/9 are legal in JSON and, since ES2019, in JS literals too — but
    // escape them anyway so the snippet is safe on any engine.)
    let literal = serde_json::to_string(query)
        .unwrap_or_else(|_| "\"\"".into())
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let backwards = !forward;
    format!("window.find({literal}, false, {backwards}, true, false, true, false)")
}

/// Find `query` in the focused window's page: WebKit's find (all matches
/// highlighted, "i of n" reported to the find bar), else `window.find`.
pub fn find_in_page(app: &AppHandle, query: &str, forward: bool) {
    let native = active_view(app).is_some_and(|v| native::find(&v, query.to_string(), !forward));
    if !native {
        run_js_active(app, &find_js(query, forward));
    }
}

/// Remove find's highlights from the focused window's active page, or from
/// its tab `tab` (a split pane the focus just left).
pub fn find_clear(app: &AppHandle, tab: Option<usize>) {
    let view = match tab {
        Some(id) => {
            let ours = state::lock(app)
                .focused()
                .is_some_and(|w| w.index_of(id).is_some());
            if ours {
                app.get_webview(&label_for(id))
            } else {
                None
            }
        }
        None => active_view(app),
    };
    match view {
        Some(v) => native::find_done(&v),
        None if tab.is_none() => run_js_active(app, "window.getSelection().removeAllRanges()"),
        None => {}
    }
}

/// Find results from WebKit → the find bar of that tab's window.
#[derive(serde::Serialize, Clone)]
struct FindResult {
    matches: usize,
    /// 0-based index of the current match, -1 if none.
    index: isize,
}

/// Route WebKit's find results to the right window's find bar (setup).
pub fn install_find_hook(app: &AppHandle) {
    let h = app.clone();
    native::set_find_hook(Box::new(move |label, matches, index| {
        let chrome = {
            let state = state::lock(&h);
            state
                .windows
                .iter()
                .find(|w| w.tabs.iter().any(|t| t.label() == label))
                .map(|w| w.chrome.clone())
        };
        if let Some(chrome) = chrome {
            let _ = h.emit_to(
                chrome.as_str(),
                "find-result",
                FindResult { matches, index },
            );
        }
    }));
}

/// The focused window's active tab webview.
fn active_view(app: &AppHandle) -> Option<tauri::Webview> {
    let label = state::lock(app).active_tab().map(Tab::label)?;
    app.get_webview(&label)
}

/// A zoom level as it is kept: whole percents, within what WebKit does well.
fn zoom_step(zoom: f64) -> f64 {
    ((zoom * 100.0).round() / 100.0).clamp(0.3, 3.0)
}

/// Zoom the focused window's active page: `reset` goes back to the default
/// zoom, otherwise add `delta` (clamped). The level is remembered for the
/// site and applied to every open tab of that site, like other browsers.
pub fn zoom_active(app: &AppHandle, delta: f64, reset: bool) {
    // A pop-up in front has its own level, for as long as it is open.
    if let Some((label, window)) = focused_popup(app) {
        let zoom = state::lock(app).popups.get_mut(&label).map(|p| {
            p.zoom = zoom_step(if reset { 1.0 } else { p.zoom + delta });
            p.zoom
        });
        if let Some(zoom) = zoom {
            let _ = window.set_zoom(zoom);
        }
        return;
    }
    let default_zoom = store::lock(app).settings.default_zoom;
    let found = {
        let mut state = state::lock(app);
        state.focused_mut().and_then(|w| {
            let i = w.active;
            w.tabs.get_mut(i).map(|tab| {
                tab.zoom = zoom_step(if reset {
                    default_zoom
                } else {
                    tab.zoom + delta
                });
                (tab.id, tab.url.clone(), tab.zoom, tab.incognito)
            })
        })
    };
    let Some((id, url, zoom, private)) = found else {
        return;
    };
    let mut targets = vec![label_for(id)];
    if let Some(host) = store::host_of(&url) {
        // A private tab's level stays in memory and with private tabs; a
        // normal tab's is saved and goes to normal tabs.
        crate::sites::remember_zoom(app, &host, zoom, private);
        let mut state = state::lock(app);
        for w in &mut state.windows {
            for t in &mut w.tabs {
                if t.id != id
                    && !t.discarded
                    && t.agent.is_none()
                    && t.incognito == private
                    && store::host_of(&t.url).as_deref() == Some(host.as_str())
                {
                    t.zoom = zoom;
                    targets.push(t.label());
                }
            }
        }
    }
    for label in targets {
        if let Some(view) = app.get_webview(&label) {
            let _ = view.set_zoom(zoom);
        }
    }
    emit_current(app);
}

/// May a tab be offered ("Switch to tab") in the dropdown shown for the
/// tab in front (`viewer`)? Private tabs never show up for a normal tab or
/// page — their titles and addresses stay in the private session — but a
/// private tab is offered the other private tabs of its own window. Every
/// normal tab is offered to everyone in its own profile, and no tab outside
/// it. (The strip and the ⌃⇥ switcher show a window's tabs as they are.)
/// Args: (private, profile, window) of each.
pub fn offers_tab(viewer: (bool, u64, &str), tab: (bool, u64, &str)) -> bool {
    viewer.1 == tab.1 && (!tab.0 || (viewer.0 && viewer.2 == tab.2))
}

/// Open tabs (any window, not the one in front) whose title or address
/// contains every word of `query`, as "Switch to tab" suggestions for the
/// address bar of the window whose chrome is `chrome` (also ⇧⌘A's tab
/// search) — the ones `offers_tab` allows its tab in front.
pub fn matching_tabs(
    app: &AppHandle,
    chrome: &str,
    query: &str,
    limit: usize,
) -> Vec<store::Suggestion> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let state = state::lock(app);
    let Some(win) = state
        .windows
        .iter()
        .find(|w| w.chrome == chrome)
        .or_else(|| state.focused())
    else {
        return Vec::new();
    };
    let front = win.active_tab().map(|t| t.id);
    let viewer = (
        win.active_tab().is_some_and(|t| t.incognito),
        win.profile,
        win.label.as_str(),
    );
    let offered: HashSet<usize> = state
        .windows
        .iter()
        .flat_map(|w| {
            w.tabs
                .iter()
                .filter(move |t| offers_tab(viewer, (t.incognito, w.profile, w.label.as_str())))
                .map(|t| t.id)
        })
        .collect();
    // A tab's group (name, colour): the row shows it, and its name matches.
    let group_of = |t: &Tab| {
        let g = t.group?;
        state
            .windows
            .iter()
            .find_map(|w| w.group(g))
            .map(|g| (g.name.clone(), g.color.clone()))
    };
    state
        .all_tabs()
        .filter(|t| Some(t.id) != front && !t.url.is_empty() && offered.contains(&t.id))
        .filter(|t| {
            let (u, ti) = (t.url.to_lowercase(), t.title.to_lowercase());
            let g = group_of(t).map(|g| g.0.to_lowercase()).unwrap_or_default();
            words.iter().all(|w| {
                u.contains(w.as_str()) || ti.contains(w.as_str()) || g.contains(w.as_str())
            })
        })
        .take(limit)
        .map(|t| store::Suggestion {
            kind: "tab",
            url: t.url.clone(),
            title: t.title.clone(),
            favicon: t.favicon.clone(),
            query: String::new(),
            tab: Some(t.id),
            group: group_of(t),
        })
        .collect()
}

/// Address and title that open `t`'s page again (a copy of it, a bookmark):
/// as [`Tab::lasting`], but a `data:` page is its own address — if all of it
/// was kept.
fn again(t: &Tab) -> Option<(String, String)> {
    if t.url.starts_with("data:") && t.url.chars().count() < MADE_UP_CAP {
        return Some((t.url.clone(), t.title.clone()));
    }
    t.lasting()
}

/// URL and title of the active tab (for bookmarking the current page).
pub fn active_url_title(app: &AppHandle) -> Option<(String, String)> {
    let state = state::lock(app);
    state
        .active_tab()
        .filter(|t| !t.url.is_empty())
        .and_then(again)
}

// ---- memory report ----------------------------------------------------------

#[derive(serde::Serialize, Clone)]
pub struct TabMemory {
    pub id: usize,
    pub title: String,
    pub bytes: u64,
}

#[derive(serde::Serialize, Clone)]
pub struct MemoryReport {
    pub tabs: Vec<TabMemory>,
    /// Foxlite's own process + the chrome UI's WebContent process; on
    /// Windows also what all tabs share (the engine's network, graphics…).
    pub app_bytes: u64,
    /// Everything above, counting a shared process once.
    pub total_bytes: u64,
    pub available: bool,
}

/// Human label for a tab in the memory list.
fn display_title(t: &Tab) -> String {
    if !t.title.is_empty() {
        t.title.clone()
    } else if t.url.is_empty() {
        "New Tab".to_string()
    } else {
        store::host_of(&t.url).unwrap_or_else(|| t.url.clone())
    }
}

/// Physical memory footprint per tab and overall (macOS, Windows; zeros
/// elsewhere).
pub fn memory_report(app: &AppHandle) -> MemoryReport {
    let labels: Vec<(usize, String, String)> = state::lock(app)
        .all_tabs()
        .filter(|t| !t.discarded)
        .map(|t| (t.id, t.label(), display_title(t)))
        .collect();

    let mut seen: HashSet<i32> = HashSet::new();
    let mut total = 0u64;
    // Count a process once; returns its footprint (0 if unknown).
    let mut count = |pid: i32, seen: &mut HashSet<i32>| -> u64 {
        let bytes = native::phys_footprint(pid).unwrap_or(0);
        if seen.insert(pid) {
            total += bytes;
        }
        bytes
    };

    let mut app_bytes = count(native::own_pid(), &mut seen);
    for chrome in chrome_labels(app) {
        if let Some(pid) = app
            .get_webview(&chrome)
            .and_then(|c| native::web_process_pid(&c))
        {
            app_bytes += count(pid, &mut seen);
        }
    }
    let pages: Vec<(usize, String, String, i32)> = labels
        .into_iter()
        .filter_map(|(id, label, title)| {
            let pid = native::web_process_pid(&app.get_webview(&label)?)?;
            Some((id, label, title, pid))
        })
        .collect();
    let pids: Vec<i32> = pages.iter().map(|p| p.3).collect();
    let mut tabs = Vec::with_capacity(pages.len());
    #[cfg_attr(not(windows), allow(unused_variables))]
    for (id, label, title, pid) in pages {
        // Tabs that share a process share what it uses.
        let sharing = pids.iter().filter(|p| **p == pid).count() as u64;
        #[allow(unused_mut)]
        let mut bytes = count(pid, &mut seen) / sharing;
        // Other sites' frames in the page (not where a tab has its page).
        #[cfg(windows)]
        for part in native::frame_processes(&label) {
            if !seen.contains(&part) && !pids.contains(&part) {
                bytes += count(part, &mut seen);
            }
        }
        tabs.push(TabMemory { id, title, bytes });
    }
    #[cfg(windows)]
    for pid in native::engine_processes() {
        if !seen.contains(&pid) {
            app_bytes += count(pid, &mut seen);
        }
    }
    MemoryReport {
        tabs,
        app_bytes,
        total_bytes: total,
        available: cfg!(any(target_os = "macos", windows)),
    }
}

// ---- protections (content blocker, pop-ups, fraud warnings) ------------------

/// Rule categories enabled by the current settings.
fn enabled_categories(settings: &Settings) -> HashSet<String> {
    let mut set = HashSet::new();
    if settings.block_ads {
        set.insert(blocklist::CATEGORY_ADS.to_string());
        set.insert(blocklist::CATEGORY_PRIVACY.to_string());
    }
    if settings.block_malware {
        set.insert(blocklist::CATEGORY_SECURITY.to_string());
    }
    if settings.block_annoyances {
        set.insert(blocklist::CATEGORY_ANNOYANCES.to_string());
    }
    set
}

/// Apply the blocker lists + page policies to one webview.
fn apply_protections(app: &AppHandle, view: &tauri::Webview) {
    let (cats, popups, fraud) = {
        let s = store::lock(app);
        (
            enabled_categories(&s.settings),
            s.settings.block_popups,
            s.settings.block_malware,
        )
    };
    native::blocker_apply(view, cats);
    native::set_page_policies(view, popups, fraud);
    // Fingerprinting protection + tracking prevention for its data store.
    crate::privacy::apply_to_view(app, view);
}

/// Called once the rule lists have compiled: attach them to every open tab.
pub fn on_blocker_ready(app: &AppHandle) {
    apply_protections_all(app);
}

/// Re-apply protections to all open tabs after a settings change (content
/// rules take effect on their next load; pop-up blocking immediately).
pub fn apply_protections_all(app: &AppHandle) {
    for view in tab_webviews(app) {
        apply_protections(app, &view);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_opened_from_a_private_tab_are_private() {
        // From a page: its own tab decides (a private home page's ⌘↵).
        assert!(opens_private(Some(true), None, Some(false)));
        assert!(!opens_private(Some(false), None, Some(true)));
        // From the chrome, at a tab (a link dropped on it): that tab.
        assert!(opens_private(None, Some(true), Some(false)));
        assert!(!opens_private(None, Some(false), Some(true)));
        // The chrome's own controls (address bar ⌘↵, a bookmark
        // middle-clicked): the tab in front.
        assert!(opens_private(None, None, Some(true)));
        assert!(!opens_private(None, None, Some(false)));
        // Nothing known: a normal tab.
        assert!(!opens_private(None, None, None));
    }

    #[test]
    fn what_the_memory_saver_leaves_alone() {
        let mut t = Tab::for_test(1);
        t.url = "https://example.org/".into();
        assert!(may_sleep(&t));
        t.pinned = true;
        assert!(!may_sleep(&t));
        t.pinned = false;
        t.incognito = true;
        assert!(!may_sleep(&t));
        t.incognito = false;
        t.discarded = true;
        assert!(!may_sleep(&t));
        t.discarded = false;
        t.url = "blob:https://example.org/1-2".into();
        assert!(!may_sleep(&t));
    }

    #[test]
    fn zoom_stays_in_whole_percents_and_within_bounds() {
        assert_eq!(zoom_step(1.0 + 0.1), 1.1);
        assert_eq!(zoom_step(1.1 + 0.1 + 0.1), 1.3);
        assert_eq!(zoom_step(0.1), 0.3);
        assert_eq!(zoom_step(9.0), 3.0);
    }

    #[test]
    fn a_made_up_page_never_stands_under_the_last_sites_address() {
        let mut t = Tab::for_test(1);
        t.url = "https://bank.example/".into();
        t.favicon = "https://bank.example/icon.png".into();
        let blob = "blob:https://evil.example/1-2";
        assert!(show_made_up(&mut t, blob));
        assert_eq!((t.url.as_str(), t.favicon.as_str()), (blob, ""));
        assert!(!show_made_up(&mut t, blob), "no change, no news");
        assert!(show_made_up(&mut t, "about:blank"));
        // One that is its own address doesn't fill every `state` event.
        let data = format!("data:text/html,{}", "é".repeat(9000));
        assert!(show_made_up(&mut t, &data));
        assert_eq!(t.url.chars().count(), MADE_UP_CAP);
        assert!(!show_made_up(&mut t, &data));
        assert_eq!(again(&t).unwrap().0, "https://bank.example/", "cut off");
        // A new tab and an agent's start blank; a sleeping one shows nothing.
        let mut new = Tab::for_test(2);
        new.url.clear();
        assert!(!show_made_up(&mut new, "about:blank"));
        assert!(show_made_up(&mut new, blob));
        let mut asleep = Tab::for_test(3);
        asleep.discarded = true;
        assert!(!show_made_up(&mut asleep, blob));
    }

    #[test]
    fn the_session_keeps_addresses_that_can_be_loaded_again() {
        let mut state = state::BrowserState::new();
        let (w, _) = state.add_window();
        let win = state.win_mut(&w).unwrap();
        for (id, url) in [
            (1, "data:text/html,x"),
            (2, "https://me:secret@a.example/x"),
            (3, "blob:https://b.example/1-2"),
        ] {
            let mut t = Tab::for_test(id);
            t.url = url.into();
            win.tabs.push(t);
        }
        win.active = 2;
        let s = &session_of(&state)[0];
        let urls: Vec<&str> = s.tabs.iter().map(|t| t.url.as_str()).collect();
        assert_eq!(urls, ["https://a.example/x", "https://b.example/"]);
        assert_eq!(s.active, 1);
        // The one in front is left out: the nearest is in front.
        let win = state.win_mut(&w).unwrap();
        win.tabs[2].incognito = true;
        assert_eq!(session_of(&state)[0].active, 0);
        let win = state.win_mut(&w).unwrap();
        win.tabs.push(Tab::for_test(4));
        win.tabs.swap(2, 3);
        win.active = 3;
        assert_eq!(session_of(&state)[0].active, 1);
    }

    #[test]
    fn what_a_sleeping_tab_keeps_stays_in_memory() {
        let mut state = state::BrowserState::new();
        let (w, _) = state.add_window();
        let mut t = Tab::for_test(1);
        t.url = "https://a.example/".into();
        state.win_mut(&w).unwrap().tabs.push(t);
        // The session file (the last session comes out of it), the chrome.
        let written = |state: &state::BrowserState| {
            serde_json::to_string(&(session_of(state), &state.win(&w).unwrap().tabs)).unwrap()
        };
        let awake = written(&state);
        assert!(awake.contains("a.example"));
        state.win_mut(&w).unwrap().tabs[0].slept = Some(vec![7; 99]);
        assert_eq!(written(&state), awake);
    }

    #[test]
    fn a_new_tab_never_shows_the_login_in_its_address() {
        let new = |url: &str| new_tab_record(1.0, 1, url.into(), String::new(), false);
        let t = new("https://me:secret@nas.example/x");
        assert_eq!(t.url, "https://nas.example/x");
        // …but loads with it.
        let whole = Some("https://me:secret@nas.example/x");
        assert_eq!(t.first_load.as_deref(), whole);
        assert!(!serde_json::to_string(&t).unwrap().contains("secret"));
        assert_eq!(new("https://nas.example/x").first_load, None);
        assert_eq!(new("").first_load, None);
    }

    #[test]
    fn the_real_page_behind_a_made_up_one_is_what_is_kept() {
        let keeps = |t: &Tab| (t.lasting(), again(t));
        let inbox = "https://mail.example/inbox/7";
        let mut t = Tab::for_test(1);
        (t.url, t.title) = (inbox.into(), "Inbox".into());
        let real = Some((t.url.clone(), t.title.clone()));
        assert_eq!(keeps(&t), (real.clone(), real.clone()));
        // A PDF the page made, then another: still the page.
        for blob in ["blob:https://mail.example/1", "blob:null/2", "about:blank"] {
            assert!(show_made_up(&mut t, blob));
            t.title = "Invoice.pdf".into();
            assert_eq!(keeps(&t), (real.clone(), real.clone()), "{blob}");
        }
        // One that is its own address opens again by it.
        show_made_up(&mut t, "data:text/html,x");
        t.title = "x".into();
        let own = ("data:text/html,x".to_string(), "x".to_string());
        assert_eq!(keeps(&t), (real.clone(), Some(own)));
        // Going somewhere real that doesn't answer, and back.
        t.url = "https://down.example/".into();
        assert_eq!(t.lasting().unwrap().0, "https://down.example/");
        show_made_up(&mut t, "blob:https://mail.example/1");
        assert_eq!(t.lasting(), real);
        // Kept in memory only: the UI isn't told.
        let ui = serde_json::to_string(&t).unwrap();
        assert!(!ui.contains("inbox") && !ui.contains("behind") && !ui.contains("first_load"));
        // Reopen Closed Tab — but never for a private one.
        let mut state = state::BrowserState::new();
        state.remember_closed(&t, 0);
        assert_eq!(state.take_closed(0).unwrap().url, inbox);
        t.incognito = true;
        state.remember_closed(&t, 0);
        assert!(state.take_closed(0).is_none());
        // Nothing real before it: its site's front page, not by its title.
        let mut new = Tab::for_test(2);
        (new.url, new.title) = ("blob:https://a.example/1".into(), "Fake".into());
        let front = Some(("https://a.example/".to_string(), String::new()));
        assert_eq!(keeps(&new), (front.clone(), front));
        new.url = "blob:null/1".into();
        assert_eq!(keeps(&new), (None, None));
    }

    #[test]
    fn private_tabs_stay_out_of_other_tabs_suggestions() {
        // Normal tabs are offered to everyone.
        assert!(offers_tab((false, 0, "main"), (false, 0, "win-1")));
        assert!(offers_tab((true, 0, "main"), (false, 0, "win-1")));
        // A private tab: never to a normal tab or page, in any window…
        assert!(!offers_tab((false, 0, "main"), (true, 0, "main")));
        assert!(!offers_tab((false, 0, "win-1"), (true, 0, "main")));
        // …but to a private tab of its own window.
        assert!(offers_tab((true, 0, "main"), (true, 0, "main")));
        assert!(!offers_tab((true, 0, "win-1"), (true, 0, "main")));
    }

    #[test]
    fn tabs_stay_out_of_other_profiles_suggestions() {
        for private in [false, true] {
            assert!(!offers_tab((private, 7, "win-1"), (false, 0, "main")));
            assert!(!offers_tab((private, 0, "main"), (false, 7, "win-1")));
            assert!(!offers_tab((private, 0, "main"), (true, 7, "win-1")));
        }
        assert!(offers_tab((false, 7, "win-1"), (false, 7, "win-2")));
    }

    #[test]
    fn bursts_are_capped() {
        let mut b = Burst::new(3, Duration::from_secs(2));
        let t = Instant::now();
        assert!(b.allow(t));
        assert!(b.allow(t + Duration::from_millis(10)));
        assert!(b.allow(t + Duration::from_millis(20)));
        // A loop of clicks inside one gesture: the rest are dropped…
        for i in 0..100 {
            assert!(!b.allow(t + Duration::from_millis(30 + i)));
        }
        // …and dropped ones don't count: a slot frees up as each counted
        // one leaves the window (t+0 and t+10 have by t+2015, t+20 hasn't).
        assert!(b.allow(t + Duration::from_millis(2015)));
        assert!(b.allow(t + Duration::from_millis(2016)));
        assert!(!b.allow(t + Duration::from_millis(2017)));
        // A whole window later, room for a full burst again.
        let later = t + Duration::from_secs(10);
        assert!(b.allow(later));
        assert!(b.allow(later));
        assert!(b.allow(later));
        assert!(!b.allow(later));
    }

    #[test]
    fn find_js_escapes_everything() {
        let js = find_js("it's \"q\"\nnext\u{2028}", true);
        assert!(js.starts_with("window.find(\"it's \\\"q\\\"\\n"));
        assert!(!js.contains('\n'), "raw newline would break the literal");
        assert!(!js.contains('\u{2028}'));
        assert!(js.ends_with(", false, false, true, false, true, false)"));
        assert!(find_js("x", false).contains(", false, true, true,"));
    }

    #[test]
    fn categories_follow_settings() {
        let mut s = Settings::default();
        let all = enabled_categories(&s);
        for c in [
            blocklist::CATEGORY_ADS,
            blocklist::CATEGORY_PRIVACY,
            blocklist::CATEGORY_SECURITY,
            blocklist::CATEGORY_ANNOYANCES,
        ] {
            assert!(all.contains(c), "{c} should be on by default");
        }
        s.block_ads = false;
        s.block_annoyances = false;
        let some = enabled_categories(&s);
        assert!(!some.contains(blocklist::CATEGORY_ADS));
        assert!(!some.contains(blocklist::CATEGORY_PRIVACY));
        assert!(some.contains(blocklist::CATEGORY_SECURITY));
        assert!(!some.contains(blocklist::CATEGORY_ANNOYANCES));
    }

    #[test]
    fn frosted_and_targets() {
        assert!(is_frosted_page("", "settings.html"));
        assert!(!is_frosted_page("", url_util::NEW_TAB_PAGE));
        assert!(!is_frosted_page("https://a.com/", ""));
        assert!(
            matches!(target_for("", "", true), WebviewUrl::App(p) if p.to_string_lossy().contains("incognito=1"))
        );
        assert!(matches!(
            target_for("https://a.com/", "", false),
            WebviewUrl::External(_)
        ));
        assert!(matches!(
            target_for("not a url", "", false),
            WebviewUrl::App(_)
        ));
    }
}
