//! Per-site things: saved permission decisions (camera, microphone,
//! location), the site-info menu behind the address bar's padlock, the
//! certificate sheet, and "clear data for this site". Per-site zoom lives in
//! the same `Store::sites` map (see `tabs::zoom_active`).
//!
//! Decisions and zoom levels set in a private tab (or a pop-up it opened)
//! are kept in memory only, never written to disk, and apply to private
//! tabs only. Private tabs still read the saved ones.

use std::collections::HashMap;
use std::sync::Mutex;

use tauri::{AppHandle, LogicalPosition, Manager};

use crate::native::{self, Permission};
use crate::store::{self, Dirty, SiteSettings};
use crate::{menu, state, tabs};

/// Decisions made in private tabs: (host, what) → allowed. Gone at quit.
static PRIVATE: Mutex<Option<HashMap<(String, &'static str), bool>>> = Mutex::new(None);

/// Zoom levels set in private tabs: host → level (the default level too, so
/// "Actual Size" there wins over a saved zoom). Gone at quit.
static PRIVATE_ZOOM: Mutex<Option<HashMap<String, f64>>> = Mutex::new(None);

fn key(what: Permission) -> &'static str {
    match what {
        Permission::Camera => "camera",
        Permission::Microphone => "microphone",
        Permission::CameraAndMicrophone => "camera+microphone",
        Permission::Location => "location",
    }
}

/// The single permissions a request is made of.
fn parts(what: Permission) -> &'static [Permission] {
    match what {
        Permission::CameraAndMicrophone => &[Permission::Camera, Permission::Microphone],
        Permission::Camera => &[Permission::Camera],
        Permission::Microphone => &[Permission::Microphone],
        Permission::Location => &[Permission::Location],
    }
}

fn slot(site: &mut SiteSettings, what: Permission) -> &mut Option<bool> {
    match what {
        Permission::Camera | Permission::CameraAndMicrophone => &mut site.camera,
        Permission::Microphone => &mut site.microphone,
        Permission::Location => &mut site.location,
    }
}

fn get(site: &SiteSettings, what: Permission) -> Option<bool> {
    match what {
        Permission::Camera | Permission::CameraAndMicrophone => site.camera,
        Permission::Microphone => site.microphone,
        Permission::Location => site.location,
    }
}

fn is_private_tab(app: &AppHandle, label: &str) -> bool {
    state::lock(app)
        .all_tabs()
        .any(|t| t.label() == label && t.incognito)
}

/// Combine the parts of a request: any "block" blocks, all "allow" allows,
/// anything unknown asks.
fn combine(parts: impl Iterator<Item = Option<bool>>) -> Option<bool> {
    let mut all = true;
    for p in parts {
        match p {
            Some(false) => return Some(false),
            Some(true) => {}
            None => all = false,
        }
    }
    all.then_some(true)
}

/// The saved answer for `host` asking for `what` from tab or pop-up
/// `label` (`private`: its data store isn't persistent), if any.
pub fn saved_permission(
    app: &AppHandle,
    label: &str,
    host: &str,
    what: Permission,
    private: bool,
) -> Option<bool> {
    if private || is_private_tab(app, label) {
        let private = PRIVATE.lock().unwrap_or_else(|e| e.into_inner());
        let map = private.as_ref()?;
        let from_private = combine(
            parts(what)
                .iter()
                .map(|p| map.get(&(host.to_string(), key(*p))).copied()),
        );
        if from_private.is_some() {
            return from_private;
        }
    }
    let s = store::lock(app);
    let site = s.sites.get(host)?;
    combine(parts(what).iter().map(|p| get(site, *p)))
}

/// Remember the user's answer (private tabs and their pop-ups: in memory,
/// until quit only).
pub fn remember_permission(
    app: &AppHandle,
    label: &str,
    host: &str,
    what: Permission,
    allowed: bool,
    private: bool,
) {
    if private || is_private_tab(app, label) {
        for p in parts(what) {
            set_private_permission(host, *p, Some(allowed));
        }
        return;
    }
    for p in parts(what) {
        set_permission(app, host, *p, Some(allowed));
    }
}

/// Set (or clear) one permission for private tabs only.
fn set_private_permission(host: &str, what: Permission, value: Option<bool>) {
    let mut private = PRIVATE.lock().unwrap_or_else(|e| e.into_inner());
    let map = private.get_or_insert_with(HashMap::new);
    let k = (host.to_string(), key(what));
    match value {
        Some(v) => {
            map.insert(k, v);
        }
        None => {
            map.remove(&k);
        }
    }
}

/// The zoom for `host`: in a private tab its own level first (set in a
/// private tab), then the saved one; a normal tab only ever sees the saved
/// one.
fn zoom_lookup(
    private_levels: Option<&HashMap<String, f64>>,
    saved: &HashMap<String, SiteSettings>,
    host: &str,
    private: bool,
) -> Option<f64> {
    let own = private
        .then(|| private_levels.and_then(|m| m.get(host).copied()))
        .flatten();
    own.or_else(|| saved.get(host)?.zoom)
}

/// Record zoom `zoom` for `host`: a private tab's level in memory only, a
/// normal tab's in the saved settings (cleared at the default). Returns
/// whether the saved settings changed.
fn zoom_store(
    private_levels: &mut HashMap<String, f64>,
    saved: &mut HashMap<String, SiteSettings>,
    host: &str,
    zoom: f64,
    default_zoom: f64,
    private: bool,
) -> bool {
    if private {
        private_levels.insert(host.to_string(), zoom);
        return false;
    }
    let site = saved.entry(host.to_string()).or_default();
    site.zoom = ((zoom - default_zoom).abs() > 0.001).then_some(zoom);
    if site.is_empty() {
        saved.remove(host);
    }
    true
}

/// The zoom remembered for `url`'s site in a private or normal tab, if any.
pub fn zoom_for(app: &AppHandle, url: &str, private: bool) -> Option<f64> {
    let host = store::host_of(url)?;
    let levels = PRIVATE_ZOOM.lock().unwrap_or_else(|e| e.into_inner());
    let s = store::lock(app);
    zoom_lookup(levels.as_ref(), &s.sites, &host, private)
}

/// Remember zoom `zoom` for `host`, set in a private or normal tab.
pub fn remember_zoom(app: &AppHandle, host: &str, zoom: f64, private: bool) {
    let changed = {
        let mut levels = PRIVATE_ZOOM.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = store::lock(app);
        let default_zoom = s.settings.default_zoom;
        let levels = levels.get_or_insert_with(HashMap::new);
        zoom_store(levels, &mut s.sites, host, zoom, default_zoom, private)
    };
    if changed {
        store::touch(app, Dirty::Settings);
    }
}

/// Set (or clear, with `None` = ask) one permission for a site.
pub fn set_permission(app: &AppHandle, host: &str, what: Permission, value: Option<bool>) {
    {
        let mut s = store::lock(app);
        let site = s.sites.entry(host.to_string()).or_default();
        *slot(site, what) = value;
        if site.is_empty() {
            s.sites.remove(host);
        }
    }
    store::touch(app, Dirty::Settings);
}

/// Forget everything saved for a site (Settings ▸ Site permissions ▸ Remove).
pub fn forget_site(app: &AppHandle, host: &str) {
    store::lock(app).sites.remove(host);
    store::touch(app, Dirty::Settings);
}

/// One row of Settings ▸ Site permissions.
#[derive(serde::Serialize, Clone)]
pub struct SiteRow {
    pub host: String,
    pub zoom: Option<f64>,
    pub camera: Option<bool>,
    pub microphone: Option<bool>,
    pub location: Option<bool>,
    /// `Some(false)`: ads and trackers let through (`blocking`).
    pub blocking: Option<bool>,
    /// Links it opens in other apps without a question: (scheme, the app).
    pub apps: Vec<(String, String)>,
}

/// (scheme, what to call it) of links to other apps.
fn named(schemes: impl IntoIterator<Item = String>) -> Vec<(String, String)> {
    let name = |s: String| (s.clone(), crate::external_links::name_of(&s));
    schemes.into_iter().map(name).collect()
}

/// Every site with something saved, alphabetically.
pub fn site_rows(app: &AppHandle) -> Vec<SiteRow> {
    let saved: Vec<(String, SiteSettings)> = {
        let s = store::lock(app);
        let sites = s.sites.iter();
        sites.map(|(h, site)| (h.clone(), site.clone())).collect()
    };
    let mut rows: Vec<SiteRow> = saved
        .into_iter()
        .map(|(host, site)| SiteRow {
            host,
            zoom: site.zoom,
            camera: site.camera,
            microphone: site.microphone,
            location: site.location,
            blocking: site.blocking,
            apps: named(site.apps),
        })
        .collect();
    rows.sort_by(|a, b| a.host.cmp(&b.host));
    rows
}

/// The parsed permission names used by the UI ("camera", "microphone",
/// "location").
pub fn permission_named(name: &str) -> Option<Permission> {
    match name {
        "camera" => Some(Permission::Camera),
        "microphone" => Some(Permission::Microphone),
        "location" => Some(Permission::Location),
        _ => None,
    }
}

// ---- the padlock menu -------------------------------------------------------

/// What the site menu shows for the focused window's page.
pub struct SiteInfo {
    pub host: String,
    pub security: &'static str,
    pub zoom: Option<f64>,
    pub site: SiteSettings,
    /// The page is in a private tab: what the menu shows and changes is the
    /// private tabs' (in memory) over the saved settings.
    pub private: bool,
    /// Ads and trackers are blocked here; `None` while the blocker is off
    /// altogether.
    pub blocking: Option<bool>,
    /// As [`SiteRow::apps`].
    pub apps: Vec<(String, String)>,
}

fn active_site(app: &AppHandle) -> Option<(usize, SiteInfo)> {
    let (id, url, security, private) = {
        let state = state::lock(app);
        let t = state.active_tab()?;
        (t.id, t.url.clone(), t.security, t.incognito)
    };
    let host = store::host_of(&url)?;
    let zoom = zoom_for(app, &url, private);
    let blocks = crate::blocking::in_use(&store::lock(app).settings);
    let blocking = blocks.then(|| crate::blocking::on_for(app, &host, private));
    let mut site = store::lock(app)
        .sites
        .get(&host)
        .cloned()
        .unwrap_or_default();
    if private {
        let decided = PRIVATE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(map) = decided.as_ref() {
            for what in [
                Permission::Camera,
                Permission::Microphone,
                Permission::Location,
            ] {
                if let Some(v) = map.get(&(host.clone(), key(what))) {
                    *slot(&mut site, what) = Some(*v);
                }
            }
        }
    }
    let apps = named(crate::external_links::allowed_for(app, &host, private));
    Some((
        id,
        SiteInfo {
            apps,
            host,
            security,
            zoom,
            site,
            private,
            blocking,
        },
    ))
}

/// Click on the padlock: a native menu with the connection state, the
/// certificate, this site's permissions and zoom, and clearing its data.
pub fn show_site_menu(app: &AppHandle, x: f64, y: f64) {
    let Some((_, info)) = active_site(app) else {
        return;
    };
    let Some(window) = app.get_window(&tabs::focused_win(app)) else {
        return;
    };
    if let Ok(m) = menu::build_site_menu(app, &info) {
        let _ = window.popup_menu_at(&m, LogicalPosition::new(x, y));
    }
}

/// A `site-…` item of the padlock menu.
pub fn handle_menu(app: &AppHandle, id: &str) {
    let Some((tab, info)) = active_site(app) else {
        return;
    };
    let view = app.get_webview(&state::label_for(tab));
    match id {
        "site-cert" => {
            if let Some(v) = view {
                native::show_certificate(&v);
            }
        }
        "site-zoom-reset" => tabs::zoom_active(app, 0.0, true),
        "site-clear" => {
            if let Some(v) = view {
                native::clear_site_data_for(&v, info.host.clone());
                tabs::notice(app, &format!("Cleared cookies and data of {}", info.host));
            }
        }
        "site-blocking" => {
            let on = !info.blocking.unwrap_or(true);
            crate::blocking::set(app, &info.host, on, info.private);
            let site = crate::blocking::site_of(&info.host);
            tabs::notice(
                app,
                &if on {
                    format!("Blocking ads and trackers on {site}")
                } else {
                    format!("No longer blocking ads and trackers on {site}")
                },
            );
            tabs::reload_tab(app, tab);
        }
        app_link if app_link.starts_with("site-app-") => {
            let scheme = &app_link["site-app-".len()..];
            crate::external_links::set_allowed(app, &info.host, scheme, false, info.private);
        }
        "site-settings" => crate::profiles::open_settings_at(app, "sites"),
        other => {
            // site-perm-<what>-<ask|allow|block>
            let Some(rest) = other.strip_prefix("site-perm-") else {
                return;
            };
            let Some((what, value)) = rest.rsplit_once('-') else {
                return;
            };
            let Some(what) = permission_named(what) else {
                return;
            };
            let value = match value {
                "allow" => Some(true),
                "block" => Some(false),
                _ => None,
            };
            if info.private {
                set_private_permission(&info.host, what, value);
            } else {
                set_permission(app, &info.host, what, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_zoom_stays_in_memory_and_in_private_tabs() {
        let mut private: HashMap<String, f64> = HashMap::new();
        let mut saved: HashMap<String, SiteSettings> = HashMap::new();
        // ⌘+ in a private tab: memory only, the saved settings untouched.
        assert!(!zoom_store(
            &mut private,
            &mut saved,
            "secret.example",
            1.5,
            1.0,
            true
        ));
        assert!(saved.is_empty());
        assert_eq!(
            zoom_lookup(Some(&private), &saved, "secret.example", true),
            Some(1.5)
        );
        // A normal tab of the same site doesn't see it.
        assert_eq!(
            zoom_lookup(Some(&private), &saved, "secret.example", false),
            None
        );
        // A normal tab's zoom is saved, and private tabs read it…
        assert!(zoom_store(
            &mut private,
            &mut saved,
            "news.example",
            1.25,
            1.0,
            false
        ));
        assert_eq!(saved["news.example"].zoom, Some(1.25));
        assert_eq!(
            zoom_lookup(Some(&private), &saved, "news.example", true),
            Some(1.25)
        );
        // …until a private tab sets its own (even back to the default).
        zoom_store(&mut private, &mut saved, "news.example", 1.0, 1.0, true);
        assert_eq!(
            zoom_lookup(Some(&private), &saved, "news.example", true),
            Some(1.0)
        );
        assert_eq!(
            zoom_lookup(Some(&private), &saved, "news.example", false),
            Some(1.25)
        );
        // A normal tab back at the default: nothing saved for the site.
        zoom_store(&mut private, &mut saved, "news.example", 1.0, 1.0, false);
        assert!(!saved.contains_key("news.example"));
        assert_eq!(zoom_lookup(None, &saved, "news.example", true), None);
    }

    #[test]
    fn combined_requests_need_every_part() {
        assert_eq!(combine([Some(true), Some(true)].into_iter()), Some(true));
        assert_eq!(combine([Some(true), None].into_iter()), None);
        assert_eq!(combine([None, Some(false)].into_iter()), Some(false));
        assert_eq!(combine([].into_iter()), Some(true));
    }
}
