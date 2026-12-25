//! Profiles — separate sets of logins, e.g. work and personal.
//!
//! A profile is a name, a colour and a WebKit data store of its own (macOS
//! 14+). A **window** belongs to one profile and so does everything in it:
//! its tabs, Foxlite's own pages and its chrome. A web view can't change its
//! data store, so tabs never move between windows of different profiles
//! (`windows::move_to`).
//!
//! Separate per profile: cookies, logins, site data and cache; browsing
//! history and what is built on it (suggestions, completion); recently
//! closed tabs. Shared: bookmarks, settings, site permissions and zoom, the
//! downloads list. The built-in profile uses WebKit's default store, so
//! without a second one nothing is different.
//!
//! Private tabs keep their temporary store in every profile. An agent
//! allowed to use the owner's session only ever gets the built-in profile's
//! (`tabs::build_tab`). An installed web app has no profiles.
//!
//! Deleting a profile closes its windows, drops its history and clears its
//! data at once. WebKit won't remove the (then empty) store itself while it
//! is in use, and closed web views linger until Foxlite quits — so it is
//! queued in `settings.json` and removed at the next launch (`init`).

mod model;

use std::sync::Mutex;

use serde::Serialize;
use tauri::{AppHandle, Emitter, LogicalPosition, Manager, Webview};

pub use model::{may_move, Profile, ProfileView, Profiles, StoreId, DEFAULT};

use crate::store::{self, Dirty, Store};
use crate::{menu, native_privacy, shortcuts, state, tabs, windows};

/// Can there be profiles here? Not before macOS 14 (WebKit would quietly
/// use the default store), and not in an installed web app.
pub fn available() -> bool {
    native_privacy::data_stores_supported() && !crate::webapp::active()
}

/// The data store of `profile`: `Some(None)` = WebKit's default one, `None`
/// = this profile can't be used (deleted, or not supported here). Callers
/// then open nothing — never the default store instead.
pub fn resolve(app: &AppHandle, profile: u64) -> Option<Option<StoreId>> {
    if profile == DEFAULT {
        return Some(None);
    }
    if !available() {
        return None;
    }
    let store = store::lock(app).profiles.get(profile)?.store?;
    Some(Some(store))
}

/// Every profile as the UI shows it — empty while there is only the
/// built-in one, when nothing mentions profiles. (Also empty before the
/// store is loaded: the menu bar is first built then.)
pub fn views_if_several(app: &AppHandle) -> Vec<ProfileView> {
    if !available() {
        return Vec::new();
    }
    let Some(store) = app.try_state::<Mutex<Store>>() else {
        return Vec::new();
    };
    let store = store.lock().unwrap_or_else(|e| e.into_inner());
    if store.profiles.several() {
        store.profiles.views()
    } else {
        Vec::new()
    }
}

/// The profile of the window `webview` is in. `None` when that window is
/// gone: the caller then has nothing to show, or to change.
pub fn profile_of(app: &AppHandle, webview: &Webview) -> Option<u64> {
    let window = webview.window();
    state::lock(app).win(window.label()).map(|w| w.profile)
}

/// Short notice in the toast of window `label`.
pub fn notice(app: &AppHandle, label: &str, text: &str) {
    let chrome = state::lock(app).win(label).map(|w| w.chrome.clone());
    if let Some(chrome) = chrome {
        let _ = app.emit_to(chrome.as_str(), "notice", text);
    }
}

/// Setup, before the first window: remove the data stores of profiles
/// deleted earlier. One WebKit still refuses stays queued.
pub fn init(app: &AppHandle) {
    if !available() {
        return;
    }
    let pending = store::lock(app).profiles.pending().to_vec();
    for id in pending {
        let h = app.clone();
        native_privacy::remove_data_store(
            id,
            Box::new(move |removed| {
                crate::dbg_log!("deleted profile's data store removed: {removed}");
                if removed && store::lock(&h).profiles.removed(id) {
                    store::touch(&h, Dirty::Settings);
                }
            }),
        );
    }
}

/// The list changed: save it, and tell the menu bar, every window's badge
/// and open settings pages.
fn changed(app: &AppHandle) {
    store::touch(app, Dirty::Settings);
    shortcuts::rebuild_menu(app);
    tabs::emit_current(app);
    let _ = app.emit("profiles-changed", ());
}

/// Bring the most recently used window of `profile` forward, or open one.
pub fn switch_to(app: &AppHandle, profile: u64) {
    let open = state::lock(app)
        .window_in_profile(profile)
        .map(|w| w.label.clone());
    match open.and_then(|label| app.get_window(&label)) {
        Some(window) => {
            let _ = window.unminimize();
            let _ = window.set_focus();
        }
        None => {
            windows::new_window_in(app, profile);
        }
    }
}

/// A `profile-…` item of the Profiles menus: `profile-go-<id>` (☰ and the
/// badge), `profile-new-<id>` (File ▸ New Window in Profile),
/// `profile-manage`.
pub fn handle_menu(app: &AppHandle, id: &str) {
    let of = |prefix: &str| id.strip_prefix(prefix)?.parse::<u64>().ok();
    if let Some(profile) = of("profile-go-") {
        switch_to(app, profile);
    } else if let Some(profile) = of("profile-new-") {
        windows::new_window_in(app, profile);
    } else if id == "profile-manage" {
        open_settings_at(app, "profiles");
    }
}

// ---- deleting ---------------------------------------------------------------

/// Everything of a profile that was just taken off the list (so no window
/// of it can open any more). The owner confirmed in the settings page: its
/// pages aren't asked "Leave this page?" again.
fn finish_delete(app: &AppHandle, gone: Profile) {
    let (doomed, front_goes, home_needed) = {
        let state = state::lock(app);
        let doomed: Vec<String> = state
            .windows
            .iter()
            .filter(|w| w.profile == gone.id)
            .map(|w| w.label.clone())
            .collect();
        let front_goes = state.focused().is_some_and(|w| w.profile == gone.id);
        let none_left = doomed.len() == state.windows.len();
        let default_open = state.window_in_profile(DEFAULT).is_some();
        (
            doomed,
            front_goes,
            none_left || (front_goes && !default_open),
        )
    };
    // Deleted from one of its own windows: first a window to go on in (so
    // there is always at least one, or Foxlite would quit).
    if home_needed {
        windows::new_window_in(app, DEFAULT);
    }
    tabs::close_popups_of(app, gone.id);
    for label in &doomed {
        windows::close_now(app, label);
    }
    // (Once its windows are really gone: they close on the next run-loop
    // turn, and closing the front one picks a window by itself.)
    if front_goes {
        tabs::defer_main(app, |app| {
            tabs::defer_main(app, |app| switch_to(app, DEFAULT))
        });
    }
    state::lock(app).forget_closed(gone.id);
    store::lock(app).drop_profile_history(gone.id);
    store::touch(app, Dirty::History);
    store::touch(app, Dirty::Favicons);
    store::touch(app, Dirty::Session); // the last one
    changed(app);
    // Signed out everywhere right away, not only at the next launch — once
    // its pages are closed (they go on the next run-loop turn).
    tabs::defer_main(app, move |app| {
        tabs::defer_main(app, move |_| {
            native_privacy::clear_website_data(
                vec![gone.store],
                true,
                true,
                Box::new(|| crate::dbg_log!("deleted profile's data cleared")),
            );
        });
    });
}

// ---- settings page ------------------------------------------------------------

/// A section the settings page should show when it next asks.
static SECTION: Mutex<Option<&'static str>> = Mutex::new(None);

/// Open Settings scrolled to `section` (an element id in settings.html).
pub(crate) fn open_settings_at(app: &AppHandle, section: &'static str) {
    *SECTION.lock().unwrap_or_else(|e| e.into_inner()) = Some(section);
    tabs::open_internal(app, "settings.html");
    // Already open: it asks now; a new page asks once it has loaded.
    let page = state::lock(app).active_tab().map(|t| t.label());
    if let Some(page) = page {
        let _ = app.emit_to(page.as_str(), "settings-section", ());
    }
}

/// The section `open_settings_at` asked for, once.
#[tauri::command]
pub fn settings_section() -> Option<&'static str> {
    SECTION.lock().unwrap_or_else(|e| e.into_inner()).take()
}

#[derive(Serialize)]
pub struct ProfileRow {
    #[serde(flatten)]
    view: ProfileView,
    /// Its open windows.
    windows: usize,
    builtin: bool,
}

#[derive(Serialize)]
pub struct ProfilesInfo {
    available: bool,
    profiles: Vec<ProfileRow>,
    /// The profile of the window asking.
    current: Option<u64>,
    colors: &'static [&'static str],
    /// No more can be added.
    full: bool,
}

#[tauri::command]
pub fn list_profiles(app: AppHandle, webview: Webview) -> ProfilesInfo {
    let open: Vec<u64> = state::lock(&app)
        .windows
        .iter()
        .map(|w| w.profile)
        .collect();
    let views = store::lock(&app).profiles.views();
    ProfilesInfo {
        available: available(),
        full: views.len() >= model::MAX_PROFILES,
        profiles: views
            .into_iter()
            .map(|view| ProfileRow {
                windows: open.iter().filter(|p| **p == view.id).count(),
                builtin: view.id == DEFAULT,
                view,
            })
            .collect(),
        current: profile_of(&app, &webview),
        colors: crate::strip::GROUP_COLORS,
    }
}

/// `N` (≤ 256) bytes from the system's random generator.
fn random<const N: usize>() -> Option<[u8; N]> {
    let mut bytes = [0u8; N];
    // SAFETY: writes exactly the N bytes of `bytes`.
    #[cfg(unix)]
    let ok = unsafe { libc::getentropy(bytes.as_mut_ptr().cast(), N) } == 0;
    #[cfg(not(unix))]
    let ok = false;
    ok.then_some(std::mem::replace(&mut bytes, [0u8; N]))
}

/// Add a profile ("" = "Profile 2", …) → its id, or null when there can't
/// be another.
#[tauri::command]
pub fn add_profile(app: AppHandle, name: String) -> Option<u64> {
    if !available() {
        return None;
    }
    let id = model::id_from(random()?);
    let store = model::store_from(random()?);
    let added = store::lock(&app).profiles.add(&name, id, store)?;
    changed(&app);
    Some(added)
}

/// → the name as saved (an empty one is refused and the old one stays).
#[tauri::command]
pub fn rename_profile(app: AppHandle, id: u64, name: String) -> Option<String> {
    let renamed = store::lock(&app).profiles.rename(id, &name);
    if renamed {
        changed(&app);
    }
    store::lock(&app).profiles.view(id).map(|p| p.name)
}

#[tauri::command]
pub fn set_profile_color(app: AppHandle, id: u64, color: String) {
    let recolored = store::lock(&app).profiles.recolor(id, &color);
    if recolored {
        changed(&app);
    }
}

/// Delete a profile with its windows, history and logins (the page asked
/// first). False for the built-in one.
#[tauri::command]
pub fn delete_profile(app: AppHandle, id: u64) -> bool {
    let Some(gone) = store::lock(&app).profiles.remove(id) else {
        return false;
    };
    store::touch(&app, Dirty::Settings);
    // The page asking may be in one of the windows that close: answer it
    // first.
    tabs::defer_main(&app, move |app| finish_delete(app, gone));
    true
}

/// Settings ▸ Profiles ▸ Open Window.
#[tauri::command]
pub fn open_profile(app: AppHandle, id: u64) {
    tabs::defer_main(&app, move |app| switch_to(app, id));
}

/// Click on the toolbar's profile badge (window logical coordinates).
#[tauri::command]
pub fn show_profiles_menu(app: AppHandle, webview: Webview, x: f64, y: f64) {
    windows::focus_from(&app, &webview);
    if let Ok(menu) = menu::build_profiles_menu(&app) {
        let _ = webview
            .window()
            .popup_menu_at(&menu, LogicalPosition::new(x, y));
    }
}
