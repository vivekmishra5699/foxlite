//! Thin IPC layer: the chrome UI and bundled internal pages call these; each
//! delegates to `tabs` / `store`.

use tauri::{AppHandle, Emitter};

use crate::native::{self, BlockerStatus};
use crate::store::{self, Dirty, HistoryPage, Settings, Suggestion, Wallpaper};
use crate::{blocklist, profiles, state, tabs, url_util};

// ---- navigation / tabs ------------------------------------------------------

/// Open address-bar text in the focused window's active tab. `typed`: the
/// user typed it and pressed ↵ (address bar or home search box) — not a
/// bookmark, history entry, suggestion row or drop, which leave it out. Only
/// a typed `http://` address loads without HTTPS-first trying https.
#[tauri::command]
pub fn navigate(app: AppHandle, webview: tauri::Webview, input: String, typed: Option<bool>) {
    crate::windows::focus_from(&app, &webview);
    if tabs::reload_made_up(&app, &input) || crate::external_links::open_typed(&app, &input) {
        return;
    }
    let tab = typed
        .unwrap_or(false)
        .then(|| state::lock(&app).active_tab().map(|t| t.label()))
        .flatten();
    let source = match &tab {
        Some(label) => crate::https_first::Source::Typed(label),
        None => crate::https_first::Source::Other,
    };
    if let Some(url) = url_util::from_address_bar(&app, &input, source) {
        tabs::navigate_active(&app, url);
        // Keys go to the page again (space scrolls, ⌘F finds…) — the
        // address bar is done.
        tabs::focus_page(&app);
    }
}

/// Hand keyboard focus back to the active page (Esc in the address bar, the
/// find bar closing, a click on a toolbar button).
#[tauri::command]
pub fn focus_page(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    tabs::focus_page(&app);
}

/// Right-click on a tab (window logical coordinates). A right-click doesn't
/// make a window key, so the caller's window is made the focused one first:
/// the menu's New Tab, Reopen Closed Tab, split and group items act on
/// `state.focused`.
#[tauri::command]
pub fn show_tab_menu(app: AppHandle, webview: tauri::Webview, id: usize, x: f64, y: f64) {
    crate::windows::focus_from(&app, &webview);
    tabs::show_tab_menu(&app, id, x, y);
}

/// Right-click in the address bar (window logical coordinates).
#[tauri::command]
pub fn show_address_menu(app: AppHandle, webview: tauri::Webview, x: f64, y: f64) {
    crate::windows::focus_from(&app, &webview);
    tabs::show_address_menu(&app, x, y);
}

/// Click on the address bar's padlock (window logical coordinates).
#[tauri::command]
pub fn show_site_menu(app: AppHandle, webview: tauri::Webview, x: f64, y: f64) {
    crate::windows::focus_from(&app, &webview);
    crate::sites::show_site_menu(&app, x, y);
}

/// Settings ▸ Site permissions: every site with saved permissions, zoom or blocking.
#[tauri::command]
pub fn get_sites(app: AppHandle) -> Vec<crate::sites::SiteRow> {
    crate::sites::site_rows(&app)
}

/// Settings ▸ Site permissions: change one permission ("camera" | "microphone" |
/// "location"; `null` = ask).
#[tauri::command]
pub fn set_site_permission(app: AppHandle, host: String, what: String, value: Option<bool>) {
    if let Some(what) = crate::sites::permission_named(&what) {
        crate::sites::set_permission(&app, &host, what, value);
    }
}

/// Settings ▸ Site permissions: block ads and trackers on a site, or let them through.
#[tauri::command]
pub fn set_site_blocking(app: AppHandle, host: String, on: bool) {
    crate::blocking::set(&app, &host, on, false);
}

/// Settings ▸ Site permissions: forget everything saved for a site.
#[tauri::command]
pub fn forget_site(app: AppHandle, host: String) {
    crate::sites::forget_site(&app, &host);
}

// ---- downloads --------------------------------------------------------------

#[tauri::command]
pub fn get_downloads(app: AppHandle) -> Vec<store::DownloadRecord> {
    crate::downloads::list(&app)
}

#[tauri::command]
pub fn cancel_download(id: u64) {
    crate::downloads::cancel(id);
}

#[tauri::command]
pub fn retry_download(app: AppHandle, id: u64) {
    crate::downloads::retry(&app, id);
}

#[tauri::command]
pub fn remove_download(app: AppHandle, id: u64) {
    crate::downloads::remove(&app, id);
}

#[tauri::command]
pub fn clear_downloads(app: AppHandle) {
    crate::downloads::clear(&app);
}

#[tauri::command]
pub fn open_download(app: AppHandle, id: u64) {
    crate::downloads::open(&app, id);
}

#[tauri::command]
pub fn reveal_download(app: AppHandle, id: u64) {
    crate::downloads::reveal(&app, id);
}

#[tauri::command]
pub fn open_downloads_folder(app: AppHandle) {
    crate::downloads::open_folder(&app);
}

/// Settings ▸ General ▸ Downloads: pick the folder (native panel). Returns the chosen
/// path, or null when cancelled. (On Windows a dialog doesn't belong inside
/// one of WebView2's calls, so it gets a thread of its own.)
#[cfg_attr(windows, tauri::command(async))]
#[cfg_attr(not(windows), tauri::command)]
pub fn choose_download_dir() -> Option<String> {
    native::choose_folder()
}

/// ⌘N / File ▸ New Window.
#[tauri::command]
pub fn new_window(app: AppHandle) {
    crate::windows::new_window(&app);
}

/// A tab was dragged out of its strip and dropped outside every window:
/// it gets a window of its own near the drop point (screen logical px).
#[tauri::command]
pub fn tear_off_tab(app: AppHandle, id: usize, x: f64, y: f64) {
    crate::windows::tear_off(&app, id, x, y);
}

// ---- split view / tab groups ------------------------------------------------------

/// View ▸ Split View for the caller's window — the toolbar's split button:
/// the active tab leaves its split, or gets a new tab beside it.
#[tauri::command]
pub fn toggle_split(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    crate::split::toggle(&app);
}

/// The chrome's resolved accent (a CSS colour) and theme ("system"
/// settled): the split view's focus ring and divider grip, and the opaque
/// window frame, which follow it (the chrome reports again whenever either
/// changes — a setting, or macOS switching between light and dark).
#[tauri::command]
pub fn set_chrome_style(app: AppHandle, accent: String, dark: bool) {
    crate::split::set_style(&accent, dark);
    crate::windows::set_frame_dark(&app, dark);
}

/// A tab (of this window or another) was dropped on this window's strip:
/// before tab `before` (null = the end), into group `group` (null = none).
#[tauri::command]
pub fn drop_tab(
    app: AppHandle,
    webview: tauri::Webview,
    id: usize,
    before: Option<usize>,
    group: Option<u64>,
) {
    let win = webview.window().label().to_string();
    crate::groups::drop_tab(&app, &win, id, before, group);
}

/// A group chip (of this window or another) was dropped on this window's
/// strip, before tab `before` (null = the end).
#[tauri::command]
pub fn drop_group(app: AppHandle, webview: tauri::Webview, gid: u64, before: Option<usize>) {
    let win = webview.window().label().to_string();
    crate::groups::drop_group(&app, &win, gid, before);
}

/// A group chip was dragged out of every window: the group gets a window of
/// its own near the drop point (screen logical px).
#[tauri::command]
pub fn tear_off_group(app: AppHandle, gid: u64, x: f64, y: f64) {
    crate::windows::tear_off_group(&app, gid, x, y);
}

/// Click on a group chip: fold the group / open it.
#[tauri::command]
pub fn toggle_group_collapsed(app: AppHandle, webview: tauri::Webview, gid: u64) {
    crate::windows::focus_from(&app, &webview);
    crate::groups::toggle_collapsed(&app, gid);
}

/// Right-click on a group chip (window logical coordinates).
#[tauri::command]
pub fn show_group_menu(app: AppHandle, webview: tauri::Webview, gid: u64, x: f64, y: f64) {
    crate::windows::focus_from(&app, &webview);
    crate::groups::show_menu(&app, gid, x, y);
}

/// The chip's name editor was committed.
#[tauri::command]
pub fn rename_group(app: AppHandle, gid: u64, name: String) {
    crate::groups::rename(&app, gid, &name);
}

#[tauri::command]
pub fn toggle_pinned(app: AppHandle, id: usize) {
    tabs::toggle_pinned(&app, id);
}

#[tauri::command]
pub fn toggle_muted(app: AppHandle, id: usize) {
    tabs::toggle_muted(&app, id);
}

/// Open whatever text is on the clipboard (address or search).
#[tauri::command]
pub fn paste_and_go(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    tabs::paste_and_go(&app);
}

/// Inline address-bar completion for what the user has typed so far.
#[tauri::command]
pub fn suggest(app: AppHandle, webview: tauri::Webview, prefix: String) -> Option<String> {
    let profile = profiles::profile_of(&app, &webview)?;
    store::lock(&app).suggest(profile, &prefix)
}

/// Dropdown rows for the address bar / home search box: recent pages when
/// `query` is empty, else matching bookmarks + history of the window's
/// profile (see `Store::suggestions`).
#[tauri::command]
pub fn suggestions(
    app: AppHandle,
    webview: tauri::Webview,
    query: String,
    limit: usize,
) -> Vec<Suggestion> {
    let limit = limit.clamp(1, 20);
    let Some(profile) = profiles::profile_of(&app, &webview) else {
        return Vec::new();
    };
    // Open tabs that match come first ("Switch to tab") — tab search — then
    // bookmarks / history (minus pages already open as one of those tabs).
    let tabs = if webview.label().starts_with("chrome") {
        tabs::matching_tabs(&app, webview.label(), &query, 3)
    } else {
        Vec::new()
    };
    let (mut rows, bang) = {
        let s = store::lock(&app);
        // A `!bang`: first, a row naming where ↵ goes ("Search Wikipedia
        // for rust"); suggest.js shows it as the typed row.
        let bang = s
            .settings
            .bangs
            .then(|| crate::bangs::resolve(&query))
            .flatten()
            .map(|b| Suggestion {
                kind: "bang",
                title: b.label(),
                favicon: s.favicon_for(b.url.as_str()).unwrap_or_default(),
                url: b.url.to_string(),
                query: query.trim().to_string(),
                tab: None,
                group: None,
            });
        (s.suggestions(profile, &query, limit), bang)
    };
    rows.retain(|r| !tabs.iter().any(|t| t.url == r.url));
    let mut out: Vec<Suggestion> = bang.into_iter().collect();
    out.extend(tabs);
    out.extend(rows);
    out.truncate(limit);
    out
}

#[tauri::command]
pub fn new_tab(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    tabs::open_home(&app, false);
}

#[tauri::command]
pub fn new_incognito_tab(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    tabs::open_home(&app, true);
}

/// Open address-bar text / a URL in a brand-new tab (e.g. middle-click a
/// bookmark, or drop a link onto the tab bar). `typed`: typed by the user
/// and opened with ⌘↵ (see [`navigate`]). `from`: the tab the action was
/// aimed at (a link dropped on it), if any.
#[tauri::command]
pub fn open_url_new_tab(
    app: AppHandle,
    webview: tauri::Webview,
    url: String,
    typed: Option<bool>,
    from: Option<usize>,
) {
    crate::windows::focus_from(&app, &webview);
    if crate::external_links::open_typed(&app, &url) {
        return;
    }
    let source = if typed.unwrap_or(false) {
        crate::https_first::Source::TypedNewTab
    } else {
        crate::https_first::Source::Other
    };
    if let Some(url) = url_util::from_address_bar(&app, &url, source) {
        // From a private tab (its page, its address bar, a link dropped on
        // it): a private tab (`tabs::opens_private`).
        let private = tabs::private_for(&app, webview.label(), from);
        tabs::open_external_as(&app, url, private);
    }
}

#[tauri::command]
pub fn close_tab(app: AppHandle, id: usize) {
    tabs::close_tab(&app, id);
}

#[tauri::command]
pub fn select_tab(app: AppHandle, id: usize) {
    tabs::select_tab(&app, id);
}

#[tauri::command]
pub fn reopen_closed_tab(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    tabs::reopen_closed(&app);
}

/// ⌃⇥ switcher: a card was clicked.
#[tauri::command]
pub fn switcher_pick(app: AppHandle, id: usize) {
    tabs::switcher_pick(&app, id);
}

/// ⌃⇥ switcher: clicked outside the cards.
#[tauri::command]
pub fn switcher_cancel(app: AppHandle) {
    tabs::switcher_cancel(&app);
}

#[tauri::command]
pub fn go_back(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    tabs::go_back(&app);
}

#[tauri::command]
pub fn go_forward(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    tabs::go_forward(&app);
}

#[tauri::command]
pub fn reload(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    tabs::reload(&app);
}

#[tauri::command]
pub fn stop_loading(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    tabs::stop_loading(&app);
}

#[tauri::command]
pub fn open_settings(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    tabs::open_internal(&app, "settings.html");
}

#[tauri::command]
pub fn open_history(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    tabs::open_internal(&app, "history.html");
}

/// Pop the ☰ menu (native), right-aligned to window-logical `right`, below
/// `y`. `overflow`: toolbar buttons that didn't fit the row, offered at the
/// top of the menu (`toolbar::Overflow`).
#[tauri::command]
pub fn show_menu(
    app: AppHandle,
    webview: tauri::Webview,
    right: f64,
    y: f64,
    overflow: Option<Vec<crate::toolbar::Overflow>>,
) {
    crate::windows::focus_from(&app, &webview);
    let overflow = crate::toolbar::overflow_items(overflow.unwrap_or_default());
    tabs::show_menu(&app, right, y, &overflow);
}

/// ☰ on Windows: its rows, for the panel the chrome draws, and how high the
/// window is (the chrome only knows its own height).
#[cfg(windows)]
#[tauri::command]
pub fn menu_rows(
    app: AppHandle,
    webview: tauri::Webview,
    overflow: Vec<crate::toolbar::Overflow>,
) -> Result<(Vec<crate::menu::Row>, f64), String> {
    crate::windows::focus_from(&app, &webview);
    let overflow = crate::toolbar::overflow_items(overflow);
    let rows = crate::menu::rows(&app, &overflow).map_err(|e| e.to_string())?;
    let window = webview.window();
    let scale = window.scale_factor().unwrap_or(1.0);
    let height = window
        .inner_size()
        .map_or(600.0, |s| f64::from(s.height) / scale);
    Ok((rows, height))
}

/// A row of that panel was picked.
#[cfg(windows)]
#[tauri::command]
pub fn run_menu_row(app: AppHandle, webview: tauri::Webview, id: String) {
    crate::windows::focus_from(&app, &webview);
    crate::menu::handle(&app, &id);
}

/// What is in a bookmark folder (0: the bar), for a page of that panel.
#[cfg(windows)]
#[tauri::command]
pub fn bookmarks_in(app: AppHandle, folder: u64) -> Vec<crate::bookmarks::Node> {
    crate::bookmarks::listed(&store::lock(&app), folder)
}

/// Reveal a downloaded file in the OS file manager.
#[tauri::command]
pub fn reveal_path(path: String) {
    // (Anything else, `open` could take for an option.)
    if !std::path::Path::new(&path).is_absolute() {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open")
            .arg("-R")
            .arg(&path)
            .spawn();
    }
    #[cfg(target_os = "windows")]
    crate::win::links::reveal(path.into());
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(dir) = std::path::Path::new(&path).parent() {
            let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
        }
    }
}

/// A right-click on the empty part of the tab row (Windows): the menu that
/// a title bar has there.
#[tauri::command]
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn show_window_menu(webview: tauri::Webview) {
    #[cfg(windows)]
    if let Ok(hwnd) = webview.window().hwnd() {
        let hwnd = hwnd.0 as isize;
        crate::win::post(move || {
            crate::win::frame::show_menu(windows::Win32::Foundation::HWND(hwnd as *mut _));
        });
    }
}

// ---- developer --------------------------------------------------------------

#[tauri::command]
pub fn toggle_devtools(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    tabs::toggle_devtools(&app);
}

#[tauri::command]
pub fn view_source(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    tabs::view_source(&app);
}

/// Source page: fetch what `view_source` captured. `[url, html]`; empty when
/// nothing is pending (e.g. the tab was reloaded).
#[tauri::command]
pub fn get_view_source(app: AppHandle) -> (String, String) {
    tabs::take_view_source(&app).unwrap_or_default()
}

#[tauri::command]
pub fn reload_ignoring_cache(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    tabs::reload_ignoring_cache(&app);
}

#[tauri::command]
pub fn clear_site_data(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    tabs::clear_site_data(&app);
}

// ---- find / zoom ------------------------------------------------------------

#[tauri::command]
pub fn find_in_page(app: AppHandle, webview: tauri::Webview, query: String, forward: bool) {
    crate::windows::focus_from(&app, &webview);
    tabs::find_in_page(&app, &query, forward);
}

/// Clear find's highlights: in the active page (the find bar closed), or in
/// tab `id` — a split pane the focus just left (the bar follows the focus).
#[tauri::command]
pub fn find_clear(app: AppHandle, webview: tauri::Webview, id: Option<usize>) {
    crate::windows::focus_from(&app, &webview);
    tabs::find_clear(&app, id);
}

#[tauri::command]
pub fn zoom_in(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    tabs::zoom_active(&app, 0.1, false);
}

#[tauri::command]
pub fn zoom_out(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    tabs::zoom_active(&app, -0.1, false);
}

#[tauri::command]
pub fn zoom_reset(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    tabs::zoom_active(&app, 0.0, true);
}

// ---- layout -----------------------------------------------------------------

/// The chrome UI reports its measured height whenever it changes.
#[tauri::command]
pub fn set_chrome_height(app: AppHandle, webview: tauri::Webview, height: f64) {
    {
        let mut state = state::lock(&app);
        let Some(w) = state
            .windows
            .iter_mut()
            .find(|w| w.chrome == webview.label())
        else {
            return;
        };
        if (w.chrome_height - height).abs() < 0.5 {
            return;
        }
        w.chrome_height = height;
    }
    crate::layout::relayout(&app);
}

/// The chrome's address-bar dropdown needs the chrome webview to reach
/// `width`×`height` (logical px) over the page; 0×0 when it closes.
#[tauri::command]
pub fn set_chrome_overlay(app: AppHandle, webview: tauri::Webview, width: f64, height: f64) {
    let size = (width > 0.0 && height > 0.0).then_some((width, height));
    tabs::set_dropdown_overlay(&app, webview.label(), size);
}

/// Chrome UI calls this once it has loaded to receive the current state. We also
/// re-apply layout: by now the window is realized, so any startup sizing that
/// didn't "take" is corrected.
#[tauri::command]
pub fn request_state(app: AppHandle, webview: tauri::Webview) {
    crate::dbg_log!("chrome UI connected");
    crate::layout::relayout(&app);
    tabs::emit_now(&app);
    tabs::emit_chrome_data(&app);
    // Full screen / revealed: per window.
    crate::layout::emit_window_state(&app, webview.label());
}

// ---- memory -----------------------------------------------------------------

#[cfg(not(windows))]
#[tauri::command]
pub fn memory_report(app: AppHandle) -> tabs::MemoryReport {
    tabs::memory_report(&app)
}

/// (WebView2 takes a moment to say which processes are whose.)
#[cfg(windows)]
#[tauri::command(async)]
pub fn memory_report(app: AppHandle) -> Option<tabs::MemoryReport> {
    crate::win::system::learn_processes();
    let (tx, rx) = std::sync::mpsc::channel();
    crate::win::post(move || {
        let _ = tx.send(tabs::memory_report(&app));
    });
    rx.recv_timeout(std::time::Duration::from_secs(5)).ok()
}

/// Put every background tab to sleep right now.
#[tauri::command]
pub fn free_memory(app: AppHandle) {
    tabs::discard_all_background(&app);
}

// ---- settings ---------------------------------------------------------------

#[tauri::command]
pub fn get_settings(app: AppHandle) -> Settings {
    store::lock(&app).settings.clone()
}

/// Ad-blocker availability, for the settings page.
#[tauri::command]
pub fn blocker_status() -> BlockerStatus {
    native::blocker_status()
}

/// Whether the OS asks for reduced transparency (the settings page shows the
/// effective value).
#[tauri::command]
pub fn system_reduce_transparency() -> bool {
    native::system_reduce_transparency()
}

/// Settings fields only their own commands change: the wallpaper
/// (`set_wallpaper`), shortcuts (`shortcuts.rs`) and the update check's
/// bookkeeping (`update.rs`). A settings page's save never touches them.
const BACKEND_OWNED_SETTINGS: &[&str] = &[
    "wallpaper",
    "shortcuts",
    "update_checked_at",
    "update_latest",
    // "Always Allow" answers are given in Foxlite's own prompt only.
    "agents_trusted",
    "home_hidden",
    "own_themes",
    "tools_below",
    "tools_width",
    "tools_height",
];

/// `current` with the fields a settings page changed (`patch`: field name →
/// new value) and nothing else — so a save can't undo a change another
/// window, the menu or a shortcut made since the page last read the
/// settings. Unknown and backend-owned fields are ignored; a value of the
/// wrong type rejects the whole patch.
pub(crate) fn merge_settings_patch(
    current: &Settings,
    patch: &serde_json::Map<String, serde_json::Value>,
) -> Result<Settings, String> {
    let serde_json::Value::Object(mut fields) =
        serde_json::to_value(current).map_err(|e| e.to_string())?
    else {
        return Err("settings are not an object".into());
    };
    for (key, value) in patch {
        if BACKEND_OWNED_SETTINGS.contains(&key.as_str()) || !fields.contains_key(key) {
            continue;
        }
        fields.insert(key.clone(), value.clone());
    }
    let mut merged: Settings = serde_json::from_value(serde_json::Value::Object(fields))
        .map_err(|e| format!("bad settings value: {e}"))?;
    // Whatever serde leaves out (e.g. an empty `update_latest`) stays as is.
    merged.wallpaper = current.wallpaper.clone();
    merged.shortcuts = current.shortcuts.clone();
    merged.update_checked_at = current.update_checked_at;
    merged.update_latest = current.update_latest.clone();
    merged.agents_trusted = current.agents_trusted.clone();
    // (Switched on again: with the sites that were taken off.)
    merged.home_hidden = if merged.home_sites && !current.home_sites {
        Vec::new()
    } else {
        current.home_hidden.clone()
    };
    merged.agents_max_tabs = merged.agents_max_tabs.clamp(1, 40);
    Ok(merged)
}

/// A settings page saves: only the fields it changed (`patch`), merged into
/// the current settings (`merge_settings_patch`).
#[tauri::command]
pub fn set_settings(
    app: AppHandle,
    patch: serde_json::Map<String, serde_json::Value>,
) -> Result<(), String> {
    #[cfg(windows)]
    let theme_before = store::lock(&app).settings.theme.clone();
    let (protections_changed, ua_changed, layout, privacy_changed, passwords_changed) = {
        let mut s = store::lock(&app);
        let mut settings = merge_settings_patch(&s.settings, &patch)?;
        if s.settings == settings {
            return Ok(());
        }
        let old = &s.settings;
        let protections = old.block_ads != settings.block_ads
            || old.block_malware != settings.block_malware
            || old.block_annoyances != settings.block_annoyances
            || old.block_popups != settings.block_popups;
        let ua = old.user_agent != settings.user_agent;
        let privacy = crate::privacy::settings_differ(old, &settings);
        let passwords = old.offer_passwords != settings.offer_passwords
            || old.fill_passwords != settings.fill_passwords;
        settings.toolbar = crate::toolbar::sanitize(std::mem::take(&mut settings.toolbar));
        let layout = crate::layout::Prefs::of(&settings);
        layout.store(&mut settings);
        s.settings = settings;
        (
            protections,
            ua.then_some(s.settings.user_agent.clone()),
            layout,
            privacy,
            passwords,
        )
    };
    store::touch(&app, Dirty::Settings);
    #[cfg(windows)]
    crate::win::frame::dress(&app);
    #[cfg(windows)]
    {
        let theme = store::lock(&app).settings.theme.clone();
        if theme != theme_before {
            crate::windows::tell_theme(&app, &theme);
        }
    }
    if protections_changed {
        tabs::apply_protections_all(&app);
    }
    if let Some(ua) = ua_changed {
        tabs::set_user_agent_all(&app, &ua);
    }
    if privacy_changed {
        crate::privacy::apply_settings(&app);
    }
    if passwords_changed {
        crate::passwords::settings_changed(&app);
    }
    crate::layout::set_prefs(&app, layout);
    crate::menu::sync_layout(&app);
    tabs::emit_chrome_data(&app);
    let _ = app.emit("settings-changed", ());
    // Agent control on / off: the control socket follows at once.
    crate::agent::settings_changed(&app);
    Ok(())
}

/// Change the layout settings (`f` gets the current ones and the strip
/// layout last used), save, relayout every window and tell every page.
fn change_layout(
    app: &AppHandle,
    f: impl FnOnce(crate::layout::Prefs, crate::layout::Layout) -> crate::layout::Prefs,
) {
    let strip = state::lock(app).strip_layout;
    let prefs = {
        let mut s = store::lock(app);
        let prefs = f(crate::layout::Prefs::of(&s.settings), strip);
        if prefs == crate::layout::Prefs::of(&s.settings) {
            return;
        }
        prefs.store(&mut s.settings);
        prefs
    };
    store::touch(app, Dirty::Settings);
    crate::layout::set_prefs(app, prefs);
    crate::menu::sync_layout(app);
    tabs::emit_chrome_data(app);
    let _ = app.emit("settings-changed", ());
}

/// Flip between the tab strip and the tab sidebar (⇧⌘S, View menu): back
/// to whichever strip layout was used last; in zen, what zen reveals.
#[tauri::command]
pub fn toggle_vertical_tabs(app: AppHandle) {
    change_layout(&app, |p, strip| p.toggled_vertical(strip));
}

/// Pick a layout ("standard" | "compact" | "sidebar" | "zen": View menu,
/// its shortcuts, the settings page).
#[tauri::command]
pub fn set_layout(app: AppHandle, layout: String) {
    if let Some(l) = crate::layout::Layout::from_id(&layout) {
        change_layout(&app, |p, _| p.with_layout(l));
    }
}

/// View ▸ Toggle Toolbar (⇧⌘F): into zen and back out to the layout it hid.
#[tauri::command]
pub fn toggle_toolbar(app: AppHandle) {
    change_layout(&app, |p, _| p.toggled_toolbar());
}

/// Collapse the sidebar to its rail of icons, or expand it (its button,
/// ⌥⌘S). Outside the sidebar layout this switches to it, expanded.
#[tauri::command]
pub fn toggle_sidebar_collapsed(app: AppHandle) {
    use crate::layout::Layout;
    change_layout(&app, |p, _| {
        if p.layout == Layout::Sidebar {
            crate::layout::Prefs {
                collapsed: !p.collapsed,
                ..p
            }
        } else {
            crate::layout::Prefs {
                collapsed: false,
                ..p.with_layout(Layout::Sidebar)
            }
        }
    });
}

/// Show tucked-away chrome (zen, the collapsed sidebar) as a floating
/// overlay — the pointer reached its edge or rail — or tuck it away again.
#[tauri::command]
pub fn set_chrome_reveal(app: AppHandle, webview: tauri::Webview, on: bool) {
    crate::layout::set_reveal(&app, webview.label(), on);
}

/// Zen's notice needs a `width`×`height` box over the page while the chrome
/// is hidden; 0×0 when it is gone.
#[tauri::command]
pub fn set_chrome_toast(app: AppHandle, webview: tauri::Webview, width: f64, height: f64) {
    let size = (width > 0.0 && height > 0.0).then_some((width.min(640.0), height.min(120.0)));
    crate::layout::set_toast(&app, webview.label(), size);
}

/// Toolbar ▸ Home: the home page in the current tab.
#[tauri::command]
pub fn go_home(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    tabs::go_home(&app);
}

/// Menu items a toolbar button may stand in for (src/toolbar.js `menu:`).
const TOOLBAR_MENU_ACTIONS: &[&str] = &[
    "print",
    "reader",
    "translate",
    "copy-link",
    "find",
    "show-history",
    "toggle-bookmarks",
    "new-incognito",
    "zoom-in",
    "zoom-out",
];

/// A toolbar button that does what a menu item does (Print, Translate,
/// Copy Link…): exactly that, for the caller's window.
#[tauri::command]
pub fn menu_action(app: AppHandle, webview: tauri::Webview, id: String) {
    if TOOLBAR_MENU_ACTIONS.contains(&id.as_str()) {
        crate::windows::focus_from(&app, &webview);
        crate::menu::handle(&app, &id);
    }
}

/// Rule count + sources of the blocklist in use (for the settings page).
#[tauri::command]
pub fn blocklist_info() -> blocklist::Meta {
    blocklist::refresh::current_meta()
}

#[tauri::command]
pub fn set_wallpaper(app: AppHandle, kind: String, value: String) {
    // Uploaded images arrive as a data URL; store the bytes on disk and keep
    // only a version tag in settings (see `store::save_wallpaper_image`).
    let wallpaper = if kind == "image" {
        match store::save_wallpaper_image(&app, &value) {
            Some(version) => Wallpaper {
                kind,
                value: version,
            },
            None => return,
        }
    } else {
        Wallpaper { kind, value }
    };
    store::lock(&app).settings.wallpaper = wallpaper;
    store::touch(&app, Dirty::Settings);
    let _ = app.emit("settings-changed", ());
}

/// Flip the bookmarks bar (⌘⇧B).
#[tauri::command]
pub fn toggle_bookmarks_bar(app: AppHandle) {
    {
        let mut s = store::lock(&app);
        s.settings.show_bookmarks_bar = !s.settings.show_bookmarks_bar;
    }
    store::touch(&app, Dirty::Settings);
    tabs::emit_chrome_data(&app);
    let _ = app.emit("settings-changed", ());
}

// ---- bookmarks --------------------------------------------------------------

#[tauri::command]
pub fn add_bookmark(app: AppHandle, title: String, url: String) {
    store::lock(&app).add_bookmark(&title, &url);
    store::touch(&app, Dirty::Settings);
    tabs::emit_chrome_data(&app);
}

/// Toggle a bookmark for the active tab's current page.
#[tauri::command]
pub fn bookmark_current(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    bookmark_active(&app);
}

/// Toggle a bookmark for the focused window's page (⌘D, ★).
pub fn bookmark_active(app: &AppHandle) {
    let app = app.clone();
    let Some((url, title)) = tabs::active_url_title(&app) else {
        return;
    };
    {
        let mut s = store::lock(&app);
        if s.is_bookmarked(&url) {
            s.remove_bookmark(&url);
        } else {
            let title = if title.is_empty() { url.clone() } else { title };
            s.add_bookmark(&title, &url);
        }
    }
    store::touch(&app, Dirty::Settings);
    tabs::emit_chrome_data(&app);
}

/// Settings ▸ Bookmarks: the whole tree (bookmarks bar = root).
#[tauri::command]
pub fn get_bookmark_tree(app: AppHandle) -> Vec<crate::bookmarks::Node> {
    crate::bookmarks::tree(&store::lock(&app), crate::bookmarks::BAR)
}

#[tauri::command]
pub fn add_bookmark_folder(app: AppHandle, title: String, parent: u64) -> u64 {
    crate::bookmarks::add_folder(&app, &title, parent)
}

#[tauri::command]
pub fn edit_bookmark(app: AppHandle, id: u64, title: String, url: String) {
    crate::bookmarks::edit(&app, id, &title, &url);
}

#[tauri::command]
pub fn delete_bookmark(app: AppHandle, id: u64) {
    crate::bookmarks::remove(&app, id);
}

#[tauri::command]
pub fn rename_bookmark_folder(app: AppHandle, id: u64, title: String) {
    crate::bookmarks::rename_folder(&app, id, &title);
}

#[tauri::command]
pub fn delete_bookmark_folder(app: AppHandle, id: u64) {
    crate::bookmarks::remove_folder(&app, id);
}

/// Move a bookmark into `folder` before bookmark `before` (null = end).
#[tauri::command]
pub fn move_bookmark(app: AppHandle, id: u64, folder: u64, before: Option<u64>) {
    crate::bookmarks::move_bookmark(&app, id, folder, before);
}

#[tauri::command]
pub fn move_bookmark_folder(app: AppHandle, id: u64, parent: u64) {
    crate::bookmarks::move_folder(&app, id, parent);
}

/// Bookmarks bar: a folder was clicked (window logical coordinates).
#[tauri::command]
pub fn show_bookmark_folder(app: AppHandle, webview: tauri::Webview, id: u64, x: f64, y: f64) {
    crate::windows::focus_from(&app, &webview);
    crate::bookmarks::show_folder_menu(&app, id, x, y);
}

/// Bookmarks bar: right-click on an item.
#[tauri::command]
pub fn show_bookmark_menu(app: AppHandle, webview: tauri::Webview, id: u64, x: f64, y: f64) {
    crate::windows::focus_from(&app, &webview);
    crate::bookmarks::show_item_menu(&app, id, x, y);
}

/// Settings ▸ Bookmarks ▸ Export… → the path written (null if cancelled).
#[cfg_attr(windows, tauri::command(async))]
#[cfg_attr(not(windows), tauri::command)]
pub fn export_bookmarks(app: AppHandle) -> Option<String> {
    crate::bookmarks::export(&app)
}

/// Settings ▸ Bookmarks ▸ Import: browsers with data on this Mac.
#[tauri::command]
pub fn import_sources(app: AppHandle) -> Vec<crate::import::Source> {
    crate::import::sources(&app)
}

/// Settings ▸ Bookmarks ▸ Import: bring in bookmarks + history from `source` ("html" =
/// pick an exported bookmarks file); the history into the profile of the
/// window that asks.
#[cfg_attr(windows, tauri::command(async))]
#[cfg_attr(not(windows), tauri::command)]
pub fn import_browser_data(
    app: AppHandle,
    webview: tauri::Webview,
    source: String,
) -> crate::import::ImportResult {
    let profile = profiles::profile_of(&app, &webview).unwrap_or(profiles::DEFAULT);
    crate::import::run(&app, &source, profile)
}

// ---- history ----------------------------------------------------------------

// Each of these acts on the history of the profile of the window it is
// called from (`profiles::profile_of`), and does nothing once that is gone.

/// A page of history, newest first, optionally filtered by `query`.
#[tauri::command]
pub fn get_history(
    app: AppHandle,
    webview: tauri::Webview,
    offset: usize,
    limit: usize,
    query: String,
) -> HistoryPage {
    match profiles::profile_of(&app, &webview) {
        Some(p) => store::lock(&app).history_page(p, offset, limit.clamp(1, 1000), &query),
        None => HistoryPage::default(),
    }
}

/// History page: remove one visit.
#[tauri::command]
pub fn delete_history_entry(app: AppHandle, webview: tauri::Webview, url: String, ts: u64) {
    let Some(profile) = profiles::profile_of(&app, &webview) else {
        return;
    };
    let key = crate::pages_read::key_of(&url);
    let (removed, last) = {
        let mut s = store::lock(&app);
        let removed = s.remove_visit(profile, &url, ts);
        (removed, removed && !s.has_visit(profile, key))
    };
    if removed {
        store::touch(&app, Dirty::History);
    }
    // (While there is another visit, what the page said stays findable.)
    if last {
        crate::pages_read::forget_page(&app, profile, &url);
    }
}

/// History page: "Clear the last hour / today / last 7 days" (`range` =
/// "hour" | "day" | "week"; anything else = everything).
#[tauri::command]
pub fn clear_history_range(app: AppHandle, webview: tauri::Webview, range: String) -> usize {
    match profiles::profile_of(&app, &webview) {
        Some(profile) => clear_range(&app, profile, &range),
        None => 0,
    }
}

/// `clear_history_range` for `profile`.
pub fn clear_range(app: &AppHandle, profile: u64, range: &str) -> usize {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let since = match range {
        "hour" => now.saturating_sub(3600),
        "day" => now.saturating_sub(24 * 3600),
        "week" => now.saturating_sub(7 * 24 * 3600),
        _ => 0,
    };
    let n = store::lock(app).clear_history_since(profile, since);
    crate::pages_read::forget_since(app, profile, since);
    store::touch(app, Dirty::History);
    store::touch(app, Dirty::Session); // the last one
    state::lock(app).forget_closed(profile); // (whatever the range, too)
    crate::reopen::sync_menu(app);
    if since == 0 {
        store::touch(app, Dirty::Settings); // `home_hidden`
    }
    n
}

/// Settings ▸ Privacy & security ▸ Clear history: all of it.
#[tauri::command]
pub fn clear_history(app: AppHandle, webview: tauri::Webview) {
    clear_history_range(app, webview, "all".into());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn patch(v: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
        v.as_object().cloned().unwrap()
    }

    #[test]
    fn a_save_changes_only_what_the_page_changed() {
        // Another window switched the layout after this page read the
        // settings; the page then flips a toggle.
        let now = Settings {
            layout: crate::layout::Layout::Compact,
            ..Default::default()
        };
        let merged =
            merge_settings_patch(&now, &patch(json!({ "block_popups": !now.block_popups })))
                .unwrap();
        assert!(merged.block_popups != now.block_popups);
        assert!(merged.layout == crate::layout::Layout::Compact);
        // Everything else as it was.
        let mut back = merged.clone();
        back.block_popups = now.block_popups;
        assert!(back == now);
    }

    #[test]
    fn backend_owned_and_unknown_fields_are_ignored() {
        let mut now = Settings {
            update_checked_at: 42,
            ..Default::default()
        };
        now.shortcuts
            .insert("new-tab".into(), "Alt+CmdOrCtrl+KeyK".into());
        let merged = merge_settings_patch(
            &now,
            &patch(json!({
                "shortcuts": {},
                "update_checked_at": 0,
                "wallpaper": { "kind": "url", "value": "https://example.com/x.png" },
                "no_such_setting": true,
                "theme": "light",
            })),
        )
        .unwrap();
        assert_eq!(merged.theme, "light");
        assert_eq!(merged.shortcuts, now.shortcuts);
        assert_eq!(merged.update_checked_at, 42);
        assert!(merged.wallpaper == now.wallpaper);
    }

    #[test]
    fn switching_the_home_sites_on_brings_back_all() {
        let one = crate::home::Hidden {
            profile: 0,
            host: "a.example".into(),
        };
        let now = Settings {
            home_hidden: vec![one],
            ..Default::default()
        };
        let set = |s: &Settings, v: serde_json::Value| merge_settings_patch(s, &patch(v)).unwrap();
        let same = set(&now, json!({ "home_hidden": [], "home_sites": true }));
        assert_eq!(same.home_hidden, now.home_hidden);
        let off = set(&now, json!({ "home_sites": false }));
        assert_eq!(off.home_hidden, now.home_hidden);
        let on = set(&off, json!({ "home_sites": true }));
        assert!(on.home_sites && on.home_hidden.is_empty());
    }

    #[test]
    fn a_mistyped_value_rejects_the_patch() {
        let now = Settings::default();
        assert!(merge_settings_patch(&now, &patch(json!({ "block_ads": "yes" }))).is_err());
        // An empty patch is no change.
        assert!(merge_settings_patch(&now, &patch(json!({}))).unwrap() == now);
    }
}
