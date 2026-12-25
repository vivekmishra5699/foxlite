//! "Block ads and trackers on this site": the per-site switch of the content
//! blocker (padlock menu, Settings ▸ Site permissions).
//!
//! A choice covers the site and its subdomains, the nearest one winning:
//! off for `example.com` covers `news.example.com`, unless that was switched
//! back on by itself. Only ads, trackers and annoyances are let through —
//! the malware / phishing list always stays on (see
//! `native_privacy::decide_with_preferences`, which applies the answer to
//! each page load). Choices made in a private tab are kept in memory only,
//! like its zoom and permissions (`sites`).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;

use tauri::AppHandle;

use crate::store::{self, Dirty, SiteSettings};

/// Choices made in private tabs: site → block? Gone at quit.
static PRIVATE: Mutex<Option<HashMap<String, bool>>> = Mutex::new(None);

/// The name a choice for `host` is kept under.
pub fn site_of(host: &str) -> String {
    host.strip_prefix("www.")
        .filter(|rest| rest.contains('.'))
        .unwrap_or(host)
        .to_string()
}

/// `site` and the domains above it, nearest first (never a bare "com").
fn levels(site: &str) -> impl Iterator<Item = &str> {
    let ip = site.trim_matches(['[', ']']).parse::<IpAddr>().is_ok();
    let mut next = Some(site);
    std::iter::from_fn(move || {
        let now = next?;
        next = now
            .split_once('.')
            .map(|(_, up)| up)
            .filter(|up| !ip && up.contains('.'));
        Some(now)
    })
}

/// Is blocking on for `host`? The nearest choice wins; at the same level a
/// private tab's own choice beats the saved one. No choice: on.
fn lookup(
    private_choices: Option<&HashMap<String, bool>>,
    saved: &HashMap<String, SiteSettings>,
    host: &str,
) -> bool {
    let site = site_of(host);
    let found = levels(&site).find_map(|level| {
        private_choices
            .and_then(|p| p.get(level).copied())
            .or_else(|| saved.get(level)?.blocking)
    });
    found.unwrap_or(true)
}

/// Save "block on `host`: `on`", storing nothing when a wider choice (or
/// the default) already says so.
fn save(saved: &mut HashMap<String, SiteSettings>, host: &str, on: bool) {
    let site = site_of(host);
    let entry = saved.entry(site.clone()).or_default();
    entry.blocking = None;
    if lookup(None, saved, &site) != on {
        saved.entry(site.clone()).or_default().blocking = Some(on);
    }
    if saved.get(&site).is_some_and(SiteSettings::is_empty) {
        saved.remove(&site);
    }
}

/// Is the blocker on for pages of `host`, seen from a private or a normal
/// tab? (Whether it is on at all is `Settings::block_ads`.)
pub fn on_for(app: &AppHandle, host: &str, private: bool) -> bool {
    let choices = PRIVATE.lock().unwrap_or_else(|e| e.into_inner());
    let s = store::lock(app);
    lookup(choices.as_ref().filter(|_| private), &s.sites, host)
}

/// Switch the blocker on or off for `host`: from a private tab in memory,
/// else saved. Applies from the next load.
pub fn set(app: &AppHandle, host: &str, on: bool, private: bool) {
    if private {
        let mut choices = PRIVATE.lock().unwrap_or_else(|e| e.into_inner());
        choices
            .get_or_insert_with(HashMap::new)
            .insert(site_of(host), on);
        return;
    }
    save(&mut store::lock(app).sites, host, on);
    store::touch(app, Dirty::Settings);
}

/// Does the blocker do anything a site switch could turn off?
pub fn in_use(settings: &store::Settings) -> bool {
    settings.block_ads || settings.block_annoyances
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_covers_the_site_and_its_subdomains() {
        let mut saved = HashMap::new();
        save(&mut saved, "www.example.com", false);
        assert_eq!(saved["example.com"].blocking, Some(false));
        for host in ["example.com", "www.example.com", "a.b.example.com"] {
            assert!(!lookup(None, &saved, host), "{host}");
        }
        for host in ["example.org", "notexample.com", "com", "localhost", ""] {
            assert!(lookup(None, &saved, host), "{host}");
        }
    }

    #[test]
    fn the_nearest_choice_wins_and_nothing_redundant_is_kept() {
        let mut saved = HashMap::new();
        save(&mut saved, "example.com", false);
        // One subdomain back on, its siblings stay off.
        save(&mut saved, "news.example.com", true);
        assert!(lookup(None, &saved, "news.example.com"));
        assert!(!lookup(None, &saved, "shop.example.com"));
        // Off again: the wider choice says so already.
        save(&mut saved, "news.example.com", false);
        assert!(!saved.contains_key("news.example.com"));
        assert!(!lookup(None, &saved, "news.example.com"));
        // Everything back on: nothing left to keep…
        save(&mut saved, "example.com", true);
        assert!(saved.is_empty());
        // …unless the site has other settings.
        saved.insert(
            "example.com".into(),
            SiteSettings {
                zoom: Some(1.5),
                ..Default::default()
            },
        );
        save(&mut saved, "example.com", false);
        save(&mut saved, "example.com", true);
        assert_eq!(saved["example.com"].zoom, Some(1.5));
        assert_eq!(saved["example.com"].blocking, None);
    }

    #[test]
    fn private_choices_come_first_and_only_for_private_tabs() {
        let mut saved = HashMap::new();
        save(&mut saved, "example.com", false);
        let private = HashMap::from([
            ("example.com".to_string(), true),
            ("other.example".to_string(), false),
        ]);
        assert!(lookup(Some(&private), &saved, "www.example.com"));
        assert!(!lookup(Some(&private), &saved, "other.example"));
        assert!(!lookup(None, &saved, "example.com"));
        assert!(lookup(None, &saved, "other.example"));
    }

    #[test]
    fn addresses_have_no_parent_domains() {
        assert_eq!(levels("192.168.1.1").count(), 1);
        assert_eq!(levels("[::1]").count(), 1);
        assert_eq!(
            levels("a.example.co").collect::<Vec<_>>(),
            ["a.example.co", "example.co"]
        );
        assert_eq!(site_of("www.com"), "www.com");
    }
}
