//! Settings ▸ Privacy & security that live in WebKit or run at quit:
//!
//! - **Tracking prevention** — WebKit's Intelligent Tracking Prevention with
//!   full third-party cookie blocking. On by default in WebKit for both the
//!   normal and the private (non-persistent) data stores; Foxlite checks
//!   each store it uses and switches it on if it ever finds it off, and the
//!   settings page shows the state read back from WebKit.
//! - **Fingerprinting protection** — WebKit's own Advanced Fingerprinting
//!   Protection on every tab (see `native_privacy::set_fingerprint_protection`):
//!   native, no script added to pages for it.
//! - **HTTPS-first** — `https_first.rs`.
//! - **Clear when Foxlite quits** — history, cookies & site data, cache and
//!   the download list, each optional, in every profile. The WebKit part is
//!   asynchronous, so a quit waits for it (AppKit's `NSTerminateLater`,
//!   ≤ 8 s); history and the download list are cleared just before the final
//!   write. A marker file notes that a clear is owed: if Foxlite is killed or
//!   crashes before the clear finished, the next launch does it before
//!   anything loads.
//!
//! Session restore with "clear history" on: the windows and tabs that were
//! open are still restored when *On startup* is "Restore last session" —
//! they are what you left open, not history, and back/forward lists are
//! never saved. With *On startup* = "Open the home page" the saved tab
//! addresses are dropped too (only window positions are kept), since
//! nothing would restore them.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use tauri::{AppHandle, Manager};

use crate::native_privacy as native;
use crate::store::{self, Dirty, Settings};

/// The quit-time WebKit clear finished (or was not needed).
static QUIT_CLEARED: AtomicBool = AtomicBool::new(false);
/// A quit is waiting for the WebKit clear.
static QUIT_CLEARING: AtomicBool = AtomicBool::new(false);
/// This launch found a clear still owed by the last session and did it.
static CLEARED_AT_LAUNCH: AtomicBool = AtomicBool::new(false);

/// The WebKit kinds to clear at quit: (cookies & site data, cache).
fn webkit_kinds(s: &Settings) -> (bool, bool) {
    (s.clear_on_exit_cookies, s.clear_on_exit_cache)
}

fn any_clear(s: &Settings) -> bool {
    s.clear_on_exit_history
        || s.clear_on_exit_cookies
        || s.clear_on_exit_cache
        || s.clear_on_exit_downloads
}

fn marker(app: &AppHandle) -> Option<PathBuf> {
    // The store's folder: an installed web app's own, never the browser's.
    Some(store::data_dir(app)?.join("clear-on-exit.pending"))
}

/// Keep the "a clear is owed" marker in step with the settings.
fn update_marker(app: &AppHandle, owed: bool) {
    let Some(path) = marker(app) else { return };
    if owed {
        if !path.exists() {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(&path, b"");
        }
    } else {
        let _ = std::fs::remove_file(&path);
    }
}

/// History + download list (+ the favicon cache of visited sites, and the
/// saved tab addresses when nothing would restore them).
fn clear_store_parts(app: &AppHandle, s: &Settings, keep_session: bool) {
    let mut dirty = Vec::new();
    {
        let mut st = store::lock(app);
        if s.clear_on_exit_history {
            st.clear_history();
            // Icons of visited sites are history too; bookmarks keep theirs.
            st.prune_favicons();
            // (Session: the one before is in that file.)
            dirty.extend([
                Dirty::History,
                Dirty::Favicons,
                Dirty::Settings,
                Dirty::Session,
            ]);
            if !keep_session && s.startup != "restore" {
                for w in &mut st.session {
                    w.tabs.clear();
                    w.active = 0;
                }
            }
        }
        if s.clear_on_exit_downloads {
            st.downloads.clear();
            dirty.push(Dirty::Downloads);
        }
    }
    if s.clear_on_exit_history {
        crate::pages_read::forget_all(app); // what the pages said is history too
    }
    for d in dirty {
        store::touch(app, d);
    }
}

/// Setup, before the first window: HTTPS-first hooks, tracking prevention,
/// error pages, the quit hook, and a clear that the last session still owed.
pub fn init(app: &AppHandle) {
    crate::https_first::init(app);
    crate::error_page::init(app);
    let itp = native::ensure_tracking_prevention_default();
    crate::dbg_log!("tracking prevention (normal session): {itp:?}");

    let s = store::lock(app).settings.clone();
    if any_clear(&s) && marker(app).is_some_and(|m| m.exists()) {
        crate::dbg_log!("clear-on-exit: the last session quit before clearing — clearing now");
        CLEARED_AT_LAUNCH.store(true, Ordering::Release);
        clear_store_parts(app, &s, true);
        let (site, cache) = webkit_kinds(&s);
        native::clear_website_data(
            store::lock(app).profiles.stores(),
            site,
            cache,
            Box::new(|| crate::dbg_log!("clear-on-exit: owed WebKit data cleared at launch")),
        );
    }
    update_marker(app, any_clear(&s));
    crate::quit::init(app);
}

/// Does WebKit data have to be cleared before Foxlite may quit?
pub fn owes_clear(app: &AppHandle) -> bool {
    let (site, cache) = webkit_kinds(&store::lock(app).settings);
    (site || cache) && !QUIT_CLEARED.load(Ordering::Acquire)
}

/// Nothing keeps Foxlite open any more (`quit`): clear, then `done`. The
/// quit doesn't wait for it for ever.
pub fn clear_for_quit(app: &AppHandle, done: Box<dyn FnOnce()>) {
    let ((site, cache), stores) = {
        let s = store::lock(app);
        (webkit_kinds(&s.settings), s.profiles.stores())
    };
    native::quit_at_the_latest();
    if QUIT_CLEARING.swap(true, Ordering::AcqRel) {
        return; // already under way; its completion replies
    }
    let started = Instant::now();
    native::clear_website_data(
        stores,
        site,
        cache,
        Box::new(move || {
            QUIT_CLEARED.store(true, Ordering::Release);
            crate::dbg_log!(
                "clear-on-exit: WebKit data cleared at quit ({} ms)",
                started.elapsed().as_millis()
            );
            done();
        }),
    );
}

/// `RunEvent::ExitRequested` (last window closed, `app.exit`): `true` =
/// prevent it — the app quits through AppKit instead, so the quit hook can
/// clear WebKit data first.
pub fn exit_requested(app: &AppHandle) -> bool {
    if owes_clear(app) && native::quit_hook_installed() {
        native::request_quit();
        return true;
    }
    false
}

/// `RunEvent::Exit`, just before the final `store::flush`.
pub fn on_exit(app: &AppHandle) {
    let s = store::lock(app).settings.clone();
    if !any_clear(&s) {
        return;
    }
    clear_store_parts(app, &s, false);
    let (site, cache) = webkit_kinds(&s);
    let complete = !(site || cache) || QUIT_CLEARED.load(Ordering::Acquire);
    crate::dbg_log!("clear-on-exit: history/downloads cleared; WebKit part done: {complete}");
    update_marker(app, !complete);
}

/// Apply to one tab webview (creation, protections re-applied).
pub fn apply_to_view(app: &AppHandle, view: &tauri::Webview) {
    let on = store::lock(app).settings.fingerprint_protection;
    native::set_fingerprint_protection(view, on);
    native::ensure_tracking_prevention(view);
}

/// Do two settings differ in anything this module applies?
pub fn settings_differ(a: &Settings, b: &Settings) -> bool {
    a.https_first != b.https_first
        || a.fingerprint_protection != b.fingerprint_protection
        || a.clear_on_exit_history != b.clear_on_exit_history
        || a.clear_on_exit_cookies != b.clear_on_exit_cookies
        || a.clear_on_exit_cache != b.clear_on_exit_cache
        || a.clear_on_exit_downloads != b.clear_on_exit_downloads
}

/// After a settings change: live where WebKit allows (fingerprinting applies
/// from each tab's next page load).
pub fn apply_settings(app: &AppHandle) {
    let s = store::lock(app).settings.clone();
    crate::https_first::set_enabled(s.https_first);
    for (label, view) in app.webviews() {
        // (On a Mac a pop-up shares its opener's.)
        let popup = cfg!(windows) && label.starts_with(crate::tabs::POPUP_PREFIX);
        if popup || crate::state::is_tab_label(&label) {
            native::set_fingerprint_protection(&view, s.fingerprint_protection);
        }
    }
    update_marker(app, any_clear(&s));
}

/// What Settings ▸ Privacy & security shows, read back from WebKit.
#[derive(serde::Serialize)]
pub struct PrivacyStatus {
    /// Intelligent Tracking Prevention on the normal session's data store
    /// (`null`: this WebKit doesn't say).
    tracking_prevention: Option<bool>,
    /// The fingerprinting protection can be switched on here.
    fingerprint_supported: bool,
}

#[tauri::command]
pub fn privacy_status() -> PrivacyStatus {
    PrivacyStatus {
        tracking_prevention: native::tracking_prevention_default(),
        fingerprint_supported: native::fingerprint_supported(),
    }
}

/// Self-test: is a clear owed by this session (marker present)?
#[cfg(debug_assertions)]
pub fn clear_owed(app: &AppHandle) -> bool {
    marker(app).is_some_and(|m| m.exists())
}

/// Self-test: did this launch have to do a clear the last session owed?
#[cfg(debug_assertions)]
pub fn cleared_at_launch() -> bool {
    CLEARED_AT_LAUNCH.load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn differ_tracks_only_privacy_fields() {
        let a = Settings::default();
        let mut b = a.clone();
        b.theme = "light".into();
        assert!(!settings_differ(&a, &b));
        b.fingerprint_protection = !a.fingerprint_protection;
        assert!(settings_differ(&a, &b));
        let mut c = a.clone();
        c.clear_on_exit_cache = true;
        assert!(settings_differ(&a, &c));
        assert!(any_clear(&c));
        assert_eq!(webkit_kinds(&c), (false, true));
        assert!(!any_clear(&a));
    }
}
