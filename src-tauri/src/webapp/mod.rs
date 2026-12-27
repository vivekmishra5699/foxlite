//! Web apps: "Install Page as App…" turns the current site into a macOS app
//! of its own, and the same Foxlite binary runs it in **app mode**.
//!
//! How the pieces fit:
//!
//! - `bundle.rs` makes the `.app` (Info.plist, icon, Foxlite's executable,
//!   ad-hoc signature) under `~/Applications/Foxlite Apps/`.
//! - At launch, `boot` looks for `Contents/Resources/webapp.json` next to
//!   the running executable. Found → app mode: one window, no tabs, a slim
//!   title bar (the chrome with `app=1`, styled by `src/appmode.css`), the
//!   app's site in it and every other site handed to Foxlite. Since macOS
//!   takes the Dock icon, menu name and WebKit's data folders from the
//!   *running bundle*, the app also gets its own cookies and logins.
//! - App mode never writes the browser's files: the store's folder becomes
//!   `~/Library/Application Support/<app id>/` (permissions, zoom, window
//!   frame, downloads list), the browser's `settings.json` is only read
//!   (theme, blocking, privacy options), and no history is kept.
//! - When Foxlite changes (updated, rebuilt), the app copies the new
//!   executable into itself at its next launch and restarts once
//!   (`maybe_refresh`) — only ever from the path the running Foxlite
//!   recorded, never from wherever LaunchServices finds Foxlite's bundle id
//!   (Foxlite is signed ad-hoc: any app could claim that id). When Foxlite
//!   is gone or moved it keeps running its copy, until it is opened from
//!   the moved Foxlite (`install::open_installed` re-records the path).
//! - `install.rs` is the install / open / uninstall flow, `manifest.rs`
//!   reads what the page says about itself, `icon.rs` draws the icon,
//!   `scope.rs` decides what stays in the app.

// (A Mac app holds a copy of the program; a Windows one starts Foxlite.)
#[cfg_attr(windows, allow(dead_code))]
pub mod bundle;
pub mod icon;
pub mod install;
pub mod manifest;
pub mod scope;

#[cfg(target_os = "macos")]
mod macos;

#[cfg(windows)]
use crate::win::apps as system;
#[cfg(target_os = "macos")]
use macos as system;

/// Elsewhere there are no web apps.
#[cfg(not(any(target_os = "macos", windows)))]
mod system {
    use std::path::Path;

    pub fn fetch(_url: &str, _cap: usize, _timeout: f64) -> Result<Vec<u8>, String> {
        Err("web apps are not available on this system".into())
    }
    pub fn version_of_exe(_exe: &Path) -> Option<String> {
        None
    }
    pub fn own_bundle_id() -> Option<String> {
        None
    }
    pub fn register(_app: &Path) {}
    pub fn running(_bundle_id: &str) -> Vec<i32> {
        Vec::new()
    }
    pub fn terminate(_bundle_id: &str, _force: bool) {}
    pub fn install_sheet(
        _window: &tauri::Window,
        _icon: Option<&[u8]>,
        _name: &str,
        _message: &str,
        _text: &str,
        done: Box<dyn FnOnce(Option<String>)>,
    ) {
        done(None)
    }
    pub fn info_sheet(_window: &tauri::Window, _message: &str, _text: &str) {}
    pub fn confirm_sheet(
        _window: &tauri::Window,
        _icon: Option<&[u8]>,
        _message: &str,
        _text: &str,
        _ok: &str,
        done: Box<dyn FnOnce(bool)>,
    ) {
        done(false)
    }
}

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use tauri::{AppHandle, Manager};
use url::Url;

use crate::store::{SessionWindow, Settings};
use crate::{state, tabs};

/// The app this process runs as.
pub struct AppMode {
    pub config: bundle::Config,
    /// The running bundle (`None` when forced by `FOXLITE_WEBAPP_CONFIG` in
    /// a debug build).
    pub bundle: Option<PathBuf>,
    /// Our own data folder (`~/Library/Application Support/<id>`).
    pub data_dir: PathBuf,
}

static MODE: OnceLock<AppMode> = OnceLock::new();

/// Set on the re-executed process after a refresh: refresh at most once.
#[cfg_attr(windows, allow(dead_code))]
const REFRESHED_ENV: &str = "FOXLITE_WEBAPP_REFRESHED";

/// Height (logical px) of the app-mode title bar before the chrome measures
/// itself — `--app-bar-h` in `src/appmode.css`.
pub const APP_CHROME_HEIGHT: f64 = if cfg!(windows) { 40.0 } else { 32.0 };

/// Menu ids (also in `shortcuts::ACTIONS`).
pub const MENU_INSTALL: &str = "install-app";
pub const MENU_OPEN_IN_FOXLITE: &str = "open-in-foxlite";
pub const MENU_UNINSTALL: &str = "uninstall-app";
pub const MENU_RESET_PERMISSIONS: &str = "reset-permissions";

/// The user's home folder.
#[cfg(windows)]
pub fn home() -> PathBuf {
    #[cfg(debug_assertions)]
    if let Some(home) = crate::store::scratch_home() {
        return home;
    }
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_default()
}

/// The user's home folder.
#[cfg(not(windows))]
pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Where apps are installed: `~/Applications/Foxlite Apps`, on Windows
/// `%LOCALAPPDATA%\Foxlite Apps` (`FOXLITE_WEBAPP_ROOT` overrides it in
/// debug builds, for tests).
pub fn install_root() -> PathBuf {
    #[cfg(debug_assertions)]
    if let Some(root) = std::env::var_os("FOXLITE_WEBAPP_ROOT").filter(|r| !r.is_empty()) {
        return PathBuf::from(root);
    }
    #[cfg(all(windows, debug_assertions))]
    if let Some(home) = crate::store::scratch_home() {
        return home.join("Foxlite Apps");
    }
    #[cfg(windows)]
    return system::root();
    #[cfg(not(windows))]
    home().join("Applications").join("Foxlite Apps")
}

// ---- startup ------------------------------------------------------------------

/// First thing at launch, before Tauri starts: are we an installed web app?
/// If so, refresh ourselves from a changed Foxlite (this may re-execute the
/// process and not return) and switch to app mode.
pub fn boot() {
    let Some((config, bundle)) = detect() else {
        return;
    };
    if let Some(b) = &bundle {
        maybe_refresh(b, &config);
    }
    #[cfg(windows)]
    system::become_app(&config.id);
    let data_dir = bundle::app_data_dir(&home(), &config.id);
    crate::dbg_log!("web app mode: {} ({})", config.name, config.id);
    let _ = MODE.set(AppMode {
        config,
        bundle,
        data_dir,
    });
}

/// The config of the running bundle, if it is a web app.
fn detect() -> Option<(bundle::Config, Option<PathBuf>)> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("FOXLITE_WEBAPP_CONFIG") {
        let cfg: bundle::Config = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        return bundle::is_webapp_id(&cfg.id).then_some((cfg, None));
    }
    #[cfg(windows)]
    if let Some((cfg, folder)) = system::started_as() {
        return Some((cfg, Some(folder)));
    }
    let exe = std::env::current_exe().ok()?;
    // <Name>.app/Contents/MacOS/<exe>
    let b = exe.parent()?.parent()?.parent()?;
    if b.extension().is_none_or(|x| x != "app") {
        return None;
    }
    let cfg = bundle::read_config(b)?;
    Some((cfg, Some(b.to_path_buf())))
}

/// Foxlite's executable as it is now, at the path recorded when the app
/// was made (or last re-recorded by Foxlite itself). `None` when it is gone
/// or the path isn't one to copy from (`bundle::source_location_ok`) —
/// never anything looked up by bundle id.
#[cfg_attr(windows, allow(dead_code))]
fn current_source(cfg: &bundle::Config) -> Option<bundle::Source> {
    let exe = PathBuf::from(&cfg.source.exe);
    if let Err(why) = bundle::source_location_ok(&exe) {
        crate::dbg_log!("web app: not refreshing from {}: {why}", exe.display());
        return None;
    }
    if !exe.is_file() {
        return None;
    }
    let (size, mtime) = bundle::stamp(&exe)?;
    let version = system::version_of_exe(&exe).unwrap_or_else(|| cfg.source.version.clone());
    Some(bundle::Source {
        exe: exe.to_string_lossy().into_owned(),
        bundle_id: cfg.source.bundle_id.clone(),
        version,
        size,
        mtime,
    })
}

/// Does the app need a fresh copy of Foxlite?
#[cfg_attr(windows, allow(dead_code))]
pub fn needs_refresh(recorded: &bundle::Source, now: &bundle::Source) -> bool {
    recorded.size != now.size || recorded.mtime != now.mtime
}

/// Foxlite changed since this app was made (or last refreshed): copy the
/// new executable in, re-sign, and start over on it. Any failure leaves the
/// app running its current copy. (On Windows it has none: it runs Foxlite.)
#[cfg(not(unix))]
fn maybe_refresh(_b: &Path, _cfg: &bundle::Config) {}

#[cfg(unix)]
fn maybe_refresh(b: &Path, cfg: &bundle::Config) {
    if std::env::var_os(REFRESHED_ENV).is_some() {
        return;
    }
    let Some(now) = current_source(cfg) else {
        crate::dbg_log!("web app: Foxlite not found — running this copy");
        return;
    };
    if !needs_refresh(&cfg.source, &now) {
        return;
    }
    crate::dbg_log!("web app: Foxlite changed ({}) — refreshing", now.exe);
    if let Err(e) = bundle::refresh(b, cfg, now) {
        crate::dbg_log!("web app: refresh failed: {e}");
        return;
    }
    use std::os::unix::process::CommandExt;
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let e = std::process::Command::new(exe)
        .args(std::env::args_os().skip(1))
        .env(REFRESHED_ENV, "1")
        .exec();
    crate::dbg_log!("web app: could not restart after refresh: {e}");
}

/// App mode, if this process is a web app.
pub fn mode() -> Option<&'static AppMode> {
    MODE.get()
}

pub fn active() -> bool {
    MODE.get().is_some()
}

/// The store's folder in app mode.
pub fn data_dir() -> Option<PathBuf> {
    MODE.get().map(|m| m.data_dir.clone())
}

/// The browser's compiled content-blocker lists, looked up (read-only) so
/// an app doesn't compile and keep its own ~100 MB copy.
#[cfg_attr(windows, allow(dead_code))]
pub fn shared_rule_store() -> Option<PathBuf> {
    let id = &MODE.get()?.config.source.bundle_id;
    if id.is_empty() || id.contains('/') || id.contains("..") {
        return None;
    }
    Some(
        home()
            .join("Library")
            .join("WebKit")
            .join(id)
            .join("ContentRuleLists"),
    )
}

/// App mode reads the browser's settings but runs without its browser-only
/// parts: no sidebar or bookmarks bar, no update checks (nor blocklist
/// updates: it uses the browser's), never asleep, and no clear-on-quit (the
/// app's sign-in is the point of installing it).
pub fn adjust_settings(s: &mut Settings) {
    s.vertical_tabs = false;
    // Its title bar ignores the layout anyway (`layout::geometry`).
    s.layout = crate::layout::Layout::Standard;
    s.sidebar_collapsed = false;
    s.show_bookmarks_bar = false;
    s.startup = "home".into();
    s.discard_after_min = 0;
    s.check_updates = false;
    s.update_latest = None;
    // Saved passwords are the browser's.
    s.offer_passwords = false;
    s.fill_passwords = false;
    s.update_blocklists = false;
    s.clear_on_exit_history = false;
    s.clear_on_exit_cookies = false;
    s.clear_on_exit_cache = false;
    s.clear_on_exit_downloads = false;
}

/// Extra query for the chrome page in app mode (`""` otherwise): the site
/// and start address (the title bar marks pages that aren't the app's own,
/// `src/appmode.js`) and the name.
pub fn chrome_query() -> String {
    let Some(m) = MODE.get() else {
        return String::new();
    };
    let enc = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
    format!(
        "&app=1&site={}&start={}&name={}",
        enc(&m.config.site),
        enc(&m.config.start_url),
        enc(&m.config.name)
    )
}

/// The window title in app mode.
pub fn app_name() -> Option<String> {
    MODE.get().map(|m| m.config.name.clone())
}

/// App mode's one window: where it was last time, on the start address.
pub fn open_window(app: &AppHandle, session: Vec<SessionWindow>) {
    let Some(m) = MODE.get() else {
        return;
    };
    let frame = session.first().and_then(|w| w.frame);
    let Some(label) = crate::windows::create_window(app, frame) else {
        return;
    };
    match Url::parse(&m.config.start_url) {
        Ok(url) => tabs::open_url_in(app, &label, url, false),
        Err(_) => tabs::open_home_in(app, &label, false),
    }
    if let Some(w) = app.get_window(&label) {
        crate::windows::to_front(&w);
    }
}

// ---- links --------------------------------------------------------------------

/// Called before a tab is created: in app mode the window has its one page,
/// so a request for another tab (link in a new tab, ⌘-click, a link another
/// app sent, an internal page) is routed instead — the app's own pages into
/// the window, everything else to Foxlite. Returns whether it was taken.
pub fn intercept_new_tab(app: &AppHandle, win: &str, url: &str) -> bool {
    if !active() {
        return false;
    }
    let has_page = state::lock(app)
        .win(win)
        .is_some_and(|w| !w.tabs.is_empty());
    if !has_page {
        return false;
    }
    if !url.is_empty() {
        route_link(app, url);
    }
    true
}

/// Send `url` where it belongs (app mode): the app's own origin into the
/// window, anything else — other hosts of the same site included — to
/// Foxlite (`scope::route`).
pub fn route_link(app: &AppHandle, url: &str) {
    let Some(m) = MODE.get() else {
        return;
    };
    match scope::route(url, &m.config.start_url) {
        scope::Route::App => {
            if let Ok(u) = Url::parse(url) {
                tabs::navigate_active(app, u);
            }
        }
        scope::Route::Browser => open_in_foxlite(url),
        scope::Route::Ignore => {}
    }
}

/// The navigation-policy hook (inside a WebKit callout, main thread): a
/// plain click from the app's own pages on a link to another site opens in
/// Foxlite instead. `true` = cancel the navigation here.
pub fn link_leaves_app(current: &str, target: &str) -> bool {
    let Some(m) = MODE.get() else {
        return false;
    };
    if !scope::leaves_app(current, target, &m.config.site) {
        return false;
    }
    crate::dbg_log!("web app: {target} leaves the app");
    open_in_foxlite(target);
    true
}

/// Debug self-tests record what would have gone to the browser instead of
/// launching it.
#[cfg(debug_assertions)]
static SENT_TO_BROWSER: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[cfg(debug_assertions)]
pub fn sent_to_browser() -> Vec<String> {
    SENT_TO_BROWSER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Links handed to Foxlite: at most this many in a short while.
static OPEN_BURST: Mutex<tabs::Burst> =
    Mutex::new(tabs::Burst::new(4, std::time::Duration::from_secs(10)));

/// Hand `url` (http/https only) to Foxlite — the copy that made this app,
/// through LaunchServices — or, when it can't be found, to the default
/// browser.
pub fn open_in_foxlite(url: &str) {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return;
    }
    #[cfg(debug_assertions)]
    if std::env::var_os("FOXLITE_SELFTEST").is_some() {
        SENT_TO_BROWSER
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(url.to_string());
        return;
    }
    // Backstop: each hand-over launches `open` and brings Foxlite forward,
    // so a page can't make it happen more than a person clicking would.
    if !OPEN_BURST
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .allow(std::time::Instant::now())
    {
        crate::dbg_log!("web app: too many links for Foxlite at once — dropped {url}");
        return;
    }
    #[cfg(windows)]
    system::open_in_browser(url);
    #[cfg(not(windows))]
    open_with_launch_services(url);
}

#[cfg(not(windows))]
fn open_with_launch_services(url: &str) {
    let bundle_id = MODE
        .get()
        .map(|m| m.config.source.bundle_id.clone())
        .unwrap_or_else(|| "org.foxlite.app".into());
    let url = url.to_string();
    let _ = std::thread::Builder::new()
        .name("foxlite-open-link".into())
        .spawn(move || {
            let open = |args: &[&str]| {
                std::process::Command::new("/usr/bin/open")
                    .args(args)
                    .status()
                    .is_ok_and(|s| s.success())
            };
            let ok = bundle::is_plain_id(&bundle_id) && open(&["-b", &bundle_id, &url]);
            if !ok {
                open(&[&url]);
            }
        });
}

// ---- menus --------------------------------------------------------------------

/// Menu actions of this feature, and the browser actions app mode doesn't
/// have. Returns whether `id` was handled.
pub fn handle_menu(app: &AppHandle, id: &str) -> bool {
    let app_mode = active();
    match id {
        MENU_INSTALL if !app_mode => install::install_or_open(app),
        MENU_OPEN_IN_FOXLITE => {
            if let Some((url, _)) = tabs::active_url_title(app) {
                open_in_foxlite(&url);
            }
        }
        MENU_UNINSTALL if app_mode => install::uninstall_self(app),
        MENU_RESET_PERMISSIONS if app_mode => reset_permissions(app),
        // ⌘W: a pop-up in front closes itself; else the page is asked
        // ("Leave this page?") and the app's window closes with it.
        "close-tab" if app_mode => {
            if !tabs::close_focused_popup(app) {
                tabs::close_active(app);
            }
        }
        "new-tab"
        | "new-window"
        | "new-incognito"
        | "reopen-tab"
        | "settings"
        | "show-history"
        | "bookmark"
        | "toggle-bookmarks"
        | "toggle-vertical-tabs"
        | "toggle-toolbar"
        | "toggle-sidebar-collapse"
        | "layout-standard"
        | "layout-compact"
        | "layout-sidebar"
        | "layout-zen"
        | "focus-address"
        | "search-tabs"
        | "view-source"
        | "free-memory"
        | "update-open"
        | "next-tab"
        | "prev-tab"
        | "strip-next"
        | "strip-prev"
        | "tab-last"
            if app_mode => {}
        other if app_mode && other.starts_with("tab-") => {}
        _ => return false,
    }
    true
}

/// App mode has no padlock menu: "Reset Site Permissions" forgets every
/// camera / microphone / location answer the app remembered (zoom stays),
/// so a site that was blocked can ask again.
fn reset_permissions(app: &AppHandle) {
    let changed = {
        let mut s = crate::store::lock(app);
        let before = s.sites.clone();
        clear_permissions(&mut s.sites);
        s.sites != before
    };
    if changed {
        crate::store::touch(app, crate::store::Dirty::Settings);
    }
    tabs::notice(app, "Permissions reset — the site will ask again");
}

/// Drop the permission answers from per-site settings (keeping zoom).
pub fn clear_permissions(
    sites: &mut std::collections::HashMap<String, crate::store::SiteSettings>,
) {
    for site in sites.values_mut() {
        site.camera = None;
        site.microphone = None;
        site.location = None;
    }
    sites.retain(|_, s| !s.is_empty());
}

/// What the browser's "Install Page as App…" item says and whether it is
/// enabled, for the focused window's page.
pub fn install_item(app: &AppHandle) -> (&'static str, bool) {
    // (The menu bar is first built before setup has run.)
    let tab = app.try_state::<Mutex<state::BrowserState>>().and_then(|s| {
        s.lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_tab()
            .map(|t| (t.url.clone(), t.incognito))
    });
    match tab {
        Some((url, false)) if install::installable(&url) => {
            if install::installed_for(&url).is_some() {
                ("Open in App", true)
            } else {
                ("Install Page as App…", true)
            }
        }
        _ => ("Install Page as App…", false),
    }
}

/// Last (text, enabled) put on the menu-bar item / last window title.
static SYNCED: Mutex<Option<(String, bool)>> = Mutex::new(None);

/// Keep the menu bar in step with the front page (browser: the install
/// item's text and state; app mode: the window title). Called with every
/// coalesced state push and on window focus.
pub fn sync(app: &AppHandle) {
    if active() {
        sync_title(app);
        return;
    }
    let (text, enabled) = install_item(app);
    {
        let mut last = SYNCED.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_ref() == Some(&(text.to_string(), enabled)) {
            return;
        }
        *last = Some((text.to_string(), enabled));
    }
    if let Some(item) = app
        .menu()
        .and_then(|m| find_item(m.items().unwrap_or_default(), MENU_INSTALL))
    {
        let _ = item.set_text(text);
        let _ = item.set_enabled(enabled);
    }
}

/// The menu bar was rebuilt: set its install item afresh.
pub fn menu_rebuilt(app: &AppHandle) {
    *SYNCED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    sync(app);
}

/// A window came forward: the apps folder may have changed meanwhile.
pub fn on_focus(app: &AppHandle) {
    if !active() {
        install::rescan_if_changed();
        menu_rebuilt(app);
    }
}

fn find_item(
    items: Vec<tauri::menu::MenuItemKind<tauri::Wry>>,
    id: &str,
) -> Option<tauri::menu::MenuItem<tauri::Wry>> {
    use tauri::menu::MenuItemKind;
    items.into_iter().find_map(|kind| match kind {
        MenuItemKind::MenuItem(i) if i.id() == id => Some(i),
        MenuItemKind::Submenu(s) => find_item(s.items().unwrap_or_default(), id),
        _ => None,
    })
}

/// The app window's title for a page: its title (else the app's name), and
/// — like the title bar — its host when it isn't the app's own.
pub fn window_title(page_title: &str, url: &str, cfg: &bundle::Config) -> String {
    let title = match page_title.trim() {
        "" => cfg.name.clone(),
        t => t.to_string(),
    };
    match scope::title_bar(url, &cfg.start_url).host {
        Some(host) if host != title => format!("{title} — {host}"),
        _ => title,
    }
}

/// App mode: the window's title follows the page (Mission Control, the
/// Window menu and the Dock's window list show it).
fn sync_title(app: &AppHandle) {
    let Some(m) = MODE.get() else {
        return;
    };
    let (label, title) = {
        let s = state::lock(app);
        let Some(w) = s.windows.first() else {
            return;
        };
        let title = w
            .active_tab()
            .map(|t| window_title(&t.title, &t.url, &m.config))
            .unwrap_or_else(|| m.config.name.clone());
        (w.label.clone(), title)
    };
    {
        let mut last = SYNCED.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_ref().is_some_and(|(t, _)| *t == title) {
            return;
        }
        *last = Some((title.clone(), true));
    }
    if let Some(w) = app.get_window(&label) {
        let _ = w.set_title(&title);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_follows_the_executable_stamp() {
        let a = bundle::Source {
            size: 10,
            mtime: 100,
            ..Default::default()
        };
        let mut b = a.clone();
        assert!(!needs_refresh(&a, &b));
        b.exe = "/Applications/Elsewhere/Foxlite.app/Contents/MacOS/foxlite".into();
        assert!(!needs_refresh(&a, &b), "a move alone needs no copy");
        b.mtime = 101;
        assert!(needs_refresh(&a, &b));
        b.mtime = 100;
        b.size = 11;
        assert!(needs_refresh(&a, &b));
    }

    #[test]
    fn window_title_names_other_hosts() {
        let cfg = bundle::Config {
            name: "Docs".into(),
            start_url: "https://docs.google.com/document/u/0/".into(),
            site: "google.com".into(),
            ..Default::default()
        };
        let w = |t: &str, u: &str| window_title(t, u, &cfg);
        assert_eq!(
            w("Report", "https://docs.google.com/document/d/1"),
            "Report"
        );
        assert_eq!(w("  ", "https://docs.google.com/"), "Docs");
        assert_eq!(
            w("Sign in", "https://sites.google.com/view/x"),
            "Sign in — sites.google.com"
        );
        // A page whose title is its host doesn't say it twice.
        assert_eq!(w("example.org", "https://example.org/"), "example.org");
    }

    #[test]
    fn app_mode_drops_browser_only_settings() {
        let mut s = Settings {
            vertical_tabs: true,
            show_bookmarks_bar: true,
            clear_on_exit_cookies: true,
            clear_on_exit_history: true,
            check_updates: true,
            discard_after_min: 5,
            ..Default::default()
        };
        let keep = (
            s.theme.clone(),
            s.block_ads,
            s.https_first,
            s.user_agent.clone(),
        );
        adjust_settings(&mut s);
        assert!(!s.vertical_tabs && !s.show_bookmarks_bar);
        assert!(!s.clear_on_exit_cookies && !s.clear_on_exit_history);
        assert!(!s.check_updates && s.update_latest.is_none());
        assert!(!s.update_blocklists);
        assert_eq!(s.discard_after_min, 0);
        assert_eq!(
            (
                s.theme.clone(),
                s.block_ads,
                s.https_first,
                s.user_agent.clone()
            ),
            keep,
            "look, blocking and privacy carry over"
        );
    }

    #[test]
    fn resetting_permissions_keeps_zoom() {
        use crate::store::SiteSettings;
        let mut sites = std::collections::HashMap::from([
            (
                "meet.example".to_string(),
                SiteSettings {
                    camera: Some(false),
                    microphone: Some(true),
                    zoom: Some(1.2),
                    ..Default::default()
                },
            ),
            (
                "maps.example".to_string(),
                SiteSettings {
                    location: Some(false),
                    ..Default::default()
                },
            ),
        ]);
        clear_permissions(&mut sites);
        assert_eq!(sites.len(), 1, "a site with nothing left goes");
        let meet = &sites["meet.example"];
        assert_eq!(
            (meet.camera, meet.microphone, meet.zoom),
            (None, None, Some(1.2))
        );
    }

    #[test]
    fn install_root_is_under_the_users_applications() {
        // (FOXLITE_WEBAPP_ROOT is not set in unit tests.)
        if std::env::var_os("FOXLITE_WEBAPP_ROOT").is_none() {
            #[cfg(not(windows))]
            assert!(install_root().ends_with("Applications/Foxlite Apps"));
            #[cfg(windows)]
            assert!(install_root().ends_with("AppData/Local/Foxlite Apps"));
        }
    }
}
