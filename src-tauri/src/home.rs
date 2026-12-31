//! What the home / new-tab page shows under its search box: the owner's
//! favourites (what is on the bookmarks bar itself), the sites they go to
//! most, worked out from this profile's history whenever a page asks
//! (nothing about it is stored but the sites the owner took off it), and the
//! pages they read last (`pages_read`), to go on with.
//!
//! Private tabs get neither: what is there is the owner's, and whoever looks
//! at a private tab may not be meant to see it.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Webview};

use crate::store::{self, now_secs, Dirty, HistoryEntry, Store};
use crate::{native, profiles, state, url_util};

const MAX_FAVOURITES: usize = 12;
const MAX_FREQUENT: usize = 8;
/// A site is one the owner goes to from this many visits on.
const MIN_VISITS: u32 = 3;
const MAX_HIDDEN: usize = 200;
const DAY: u64 = 24 * 60 * 60;
const MAX_READ: usize = 3;
/// What was read longer ago nobody goes on with.
const READ_DAYS: u64 = 14;

#[derive(Serialize, Debug, PartialEq)]
pub struct Site {
    title: String,
    url: String,
    favicon: String,
    /// What `hide_home_site` takes.
    host: String,
}

/// A page to go on with.
#[derive(Serialize, Debug, PartialEq)]
pub struct Read {
    #[serde(flatten)]
    site: Site,
    /// When it was read (seconds since 1970).
    ts: u64,
}

#[derive(Serialize)]
pub struct HomeSites {
    /// The setting: with it off there are no sites.
    on: bool,
    favourites: Vec<Site>,
    frequent: Vec<Site>,
    read: Vec<Read>,
    /// This Mac's clock (the page's own idea of it goes by language only).
    hour24: Option<bool>,
}

/// A site the owner took off the page (`Settings::home_hidden`).
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq, Debug)]
#[serde(default)]
pub struct Hidden {
    pub profile: u64,
    pub host: String,
}

/// Scheme and host (with its port) of a web address as WebKit writes them,
/// without parsing all of it: every visit is looked at.
fn site_of(url: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    (!host.is_empty()).then_some((scheme, host))
}

/// `www.example.com` and `example.com` are one site.
fn key(host: &str) -> &str {
    host.strip_prefix("www.").unwrap_or(host)
}

/// Where a login passes through, not where anybody wants to go.
fn is_doorway(host: &str) -> bool {
    let first = host.split('.').next().unwrap_or_default();
    ["accounts", "login", "auth", "signin", "sso", "idp", "oauth"].contains(&first)
}

#[derive(Default)]
struct Tally<'a> {
    score: u64,
    visits: u32,
    last: Option<&'a HistoryEntry>,
    pages: HashMap<&'a str, u32>,
}

/// The sites most visited in `history` (one profile's, oldest first), the
/// recent weeks counting more; none of `skip` (hosts as [`key`] has them).
fn frequent<'a>(
    history: impl Iterator<Item = &'a HistoryEntry>,
    skip: &HashSet<String>,
    now: u64,
) -> Vec<(String, String)> {
    let mut sites: HashMap<&str, Tally> = HashMap::new();
    for e in history {
        let Some((_, host)) = site_of(&e.url) else {
            continue;
        };
        let host = key(host);
        if skip.contains(host) || is_doorway(host) {
            continue;
        }
        // (Where a page took itself says nothing about the owner.)
        if e.by_page {
            continue;
        }
        // (A results page is a search, not a site.)
        if e.url.contains('?') && url_util::search_query_of(&e.url).is_some() {
            continue;
        }
        let site = sites.entry(host).or_default();
        let age = now.saturating_sub(e.ts);
        site.score += match age {
            a if a < 7 * DAY => 4,
            a if a < 30 * DAY => 2,
            _ => 1,
        };
        site.visits += 1;
        site.last = Some(e);
        *site.pages.entry(&e.url).or_default() += 1;
    }
    let mut best: Vec<(&str, Tally)> = sites
        .into_iter()
        .filter(|(_, s)| s.visits >= MIN_VISITS)
        .collect();
    best.sort_by(|(a, s), (b, t)| t.score.cmp(&s.score).then(a.cmp(b)));
    best.truncate(MAX_FREQUENT);
    best.into_iter()
        .filter_map(|(_, s)| {
            let last = s.last?;
            // The page they always go to there, else the front page.
            let (url, visits) = s.pages.iter().max_by_key(|(u, n)| (**n, **u))?;
            let url = if *visits >= MIN_VISITS && visits * 2 >= s.visits && url.len() <= 300 {
                url.to_string()
            } else {
                let (scheme, host) = site_of(&last.url)?;
                format!("{scheme}://{host}/")
            };
            Some((url, last.title.clone()))
        })
        .collect()
}

impl Store {
    fn site(&self, title: &str, url: &str) -> Site {
        Site {
            title: title.to_string(),
            url: url.to_string(),
            favicon: self.favicon_for(url).unwrap_or_default(),
            host: site_of(url).map_or_else(String::new, |(_, h)| key(h).to_string()),
        }
    }

    fn home_sites(&self, profile: u64, now: u64) -> (Vec<Site>, Vec<Site>) {
        let favourites: Vec<Site> = self
            .bookmarks
            .iter()
            .filter(|b| b.folder == 0 && site_of(&b.url).is_some())
            .take(MAX_FAVOURITES)
            .map(|b| self.site(&b.title, &b.url))
            .collect();
        let hidden = self.settings.home_hidden.iter();
        let skip = hidden
            .filter(|h| h.profile == profile)
            .map(|h| h.host.clone())
            .chain(favourites.iter().map(|f| f.host.clone()))
            .collect();
        let own = self.history.iter().filter(|e| e.profile == profile);
        let frequent = frequent(own, &skip, now)
            .into_iter()
            .map(|(url, title)| self.site(&title, &url))
            .collect();
        (favourites, frequent)
    }

    /// Of `latest` (the newest first) those to show: read in the last weeks,
    /// not `open` in a tab, and no site more than twice.
    fn home_read(
        &self,
        latest: Vec<crate::pages_read::Entry>,
        open: &HashSet<u64>,
        now: u64,
    ) -> Vec<Read> {
        let mut seen: HashMap<String, usize> = HashMap::new();
        let fresh = latest
            .into_iter()
            .filter(|e| now.saturating_sub(e.ts) < READ_DAYS * DAY && !open.contains(&e.key));
        fresh
            .map(|e| Read {
                site: self.site(&e.title, &e.url),
                ts: e.ts,
            })
            .filter(|r| {
                let n = seen.entry(r.site.host.clone()).or_default();
                *n += 1;
                *n <= 2 && !r.site.title.trim().is_empty()
            })
            .take(MAX_READ)
            .collect()
    }

    fn hide_home_site(&mut self, profile: u64, host: &str) {
        let host = key(host).to_string();
        let hidden = &mut self.settings.home_hidden;
        let one = Hidden { profile, host };
        if one.host.is_empty() || one.host.len() > 255 || hidden.contains(&one) {
            return;
        }
        hidden.push(one);
        if hidden.len() > MAX_HIDDEN {
            hidden.remove(0);
        }
    }
}

/// Is the tab `webview` private? (Gone: as if it were.)
fn is_private(app: &AppHandle, webview: &Webview) -> bool {
    let s = state::lock(app);
    let tab = s.all_tabs().find(|t| t.label() == webview.label());
    tab.is_none_or(|t| t.incognito)
}

/// The pages in tabs now, as `pages_read` numbers them.
fn open_pages(app: &AppHandle) -> HashSet<u64> {
    let s = state::lock(app);
    let pages = s.all_tabs().filter(|t| !t.url.is_empty());
    pages
        .map(|t| crate::pages_read::key_of(&url_util::plain(&t.url)))
        .collect()
}

/// The rest of what can be set, from the page's own panel.
#[tauri::command]
pub fn customise_home(app: AppHandle) {
    profiles::open_settings_at(&app, "home");
}

/// What that panel (home_look.js) sets itself: how Foxlite looks, and what
/// the page shows. The page may touch no other setting.
const LOOK: &[&str] = &[
    "accent",
    "home_clock",
    "home_read",
    "home_sites",
    "palette",
    "theme",
];

fn only_look(patch: &mut serde_json::Map<String, serde_json::Value>) {
    patch.retain(|field, _| LOOK.contains(&field.as_str()));
}

#[tauri::command]
pub fn set_look(
    app: AppHandle,
    mut patch: serde_json::Map<String, serde_json::Value>,
) -> Result<(), String> {
    only_look(&mut patch);
    crate::commands::set_settings(app, patch)
}

/// …and what is behind it: one of the ready-made ones (util.js).
#[tauri::command]
pub fn set_home_background(app: AppHandle, preset: String) {
    crate::commands::set_wallpaper(app, "preset".into(), preset);
}

/// Keep a site on the page: it is a bookmark on the bar. `title` may be empty.
#[tauri::command]
pub fn add_home_site(app: AppHandle, title: String, url: String) -> Result<(), String> {
    let (site, host) = web_page(&url).ok_or("not a web address")?;
    let title = match title.trim() {
        "" => key(&host).to_string(),
        title => title.to_string(),
    };
    if store::lock(&app).is_bookmarked(&site) {
        return Err("already there".into());
    }
    crate::commands::add_bookmark(app.clone(), title, site);
    let _ = app.emit("settings-changed", ());
    Ok(())
}

/// …and take it off again.
#[tauri::command]
pub fn remove_home_site(app: AppHandle, url: String) {
    store::lock(&app).remove_bookmark(&url);
    store::touch(&app, Dirty::Settings);
    crate::tabs::emit_chrome_data(&app);
    let _ = app.emit("settings-changed", ());
}

/// The address somebody meant with `typed`, if it is one of a web page, and
/// its host.
fn web_page(typed: &str) -> Option<(String, String)> {
    let typed = typed.trim();
    let url = match typed.split_once("://") {
        Some(_) => typed.to_string(),
        None => format!("https://{typed}"),
    };
    let url = url::Url::parse(&url).ok()?;
    let host = url.host_str()?.to_string();
    let real = host.contains('.') || host == "localhost" || host.starts_with('[');
    let web = matches!(url.scheme(), "http" | "https");
    (web && real && !typed.contains(char::is_whitespace)).then(|| (url.to_string(), host))
}

/// (Async: off the main thread.)
#[tauri::command]
pub async fn home_sites(app: AppHandle, webview: Webview) -> HomeSites {
    let profile = profiles::profile_of(&app, &webview).filter(|_| !is_private(&app, &webview));
    let latest = profile
        .filter(|_| store::lock(&app).settings.home_read)
        .map(|p| crate::pages_read::latest(&app, p))
        .unwrap_or_default();
    let open = open_pages(&app);
    let s = store::lock(&app);
    let on = s.settings.home_sites;
    let (favourites, frequent) = profile
        .filter(|_| on)
        .map(|p| s.home_sites(p, now_secs()))
        .unwrap_or_default();
    HomeSites {
        on,
        favourites,
        frequent,
        read: s.home_read(latest, &open, now_secs()),
        hour24: native::hour24(),
    }
}

/// The × of a frequently visited site: it stays off the page until the owner
/// switches the sites off and on, or clears all of the profile's history.
#[tauri::command]
pub async fn hide_home_site(app: AppHandle, webview: Webview, host: String) {
    if is_private(&app, &webview) {
        return;
    }
    if let Some(profile) = profiles::profile_of(&app, &webview) {
        store::lock(&app).hide_home_site(profile, &host);
        store::touch(&app, Dirty::Settings);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Bookmark;

    const NOW: u64 = 1_800_000_000;

    #[test]
    fn the_page_sets_how_it_looks_and_nothing_else() {
        let mut patch = serde_json::json!({
            "theme": "light", "palette": "ocean", "home_clock": false,
            "block_ads": false, "agents_enabled": true, "wallpaper": {}
        });
        let patch = patch.as_object_mut().unwrap();
        only_look(patch);
        let mut left: Vec<_> = patch.keys().map(String::as_str).collect();
        left.sort_unstable();
        assert_eq!(left, ["home_clock", "palette", "theme"]);
        // All of them are settings.
        let all = serde_json::to_value(crate::store::Settings::default()).unwrap();
        assert!(LOOK.iter().all(|field| all.get(field).is_some()));
    }

    #[test]
    fn a_site_is_added_by_what_people_type() {
        let page = |typed: &str| web_page(typed).map(|(url, _)| url);
        assert_eq!(page(" github.com ").as_deref(), Some("https://github.com/"));
        assert_eq!(
            page("http://localhost:3000/a").as_deref(),
            Some("http://localhost:3000/a")
        );
        for not in [
            "",
            "github",
            "two words.com",
            "javascript://x.y/",
            "file:///C:/a",
        ] {
            assert_eq!(page(not), None, "{not}");
        }
    }

    #[test]
    fn what_was_read_last_is_there_to_go_on_with() {
        let key = crate::pages_read::key_of;
        let read = |url: &str, days: u64| crate::pages_read::Entry {
            ts: NOW - days * DAY,
            key: key(url),
            url: url.into(),
            title: format!("About {url}"),
        };
        let latest = vec![
            read("https://a.example/1", 0),
            read("https://a.example/2", 1),
            read("https://a.example/3", 1),
            read("https://open.example/", 2),
            read("https://b.example/", 3),
            read("https://c.example/", 4),
            read("https://old.example/", 90),
        ];
        let s = Store::default();
        let open = HashSet::from([key("https://open.example/")]);
        let urls = |r: Vec<Read>| r.into_iter().map(|r| r.site.url).collect::<Vec<_>>();
        // Not a third of one site, and not what is in a tab.
        assert_eq!(
            urls(s.home_read(latest, &open, NOW)),
            [
                "https://a.example/1",
                "https://a.example/2",
                "https://b.example/"
            ]
        );
        let old = vec![read("https://old.example/", 90)];
        assert!(s.home_read(old, &open, NOW).is_empty());
    }

    fn visit(url: &str, days_ago: u64) -> HistoryEntry {
        HistoryEntry {
            url: url.into(),
            title: format!("title of {url}"),
            ts: NOW - days_ago * DAY - 60,
            profile: 0,
            by_page: false,
        }
    }

    fn urls(sites: &[Site]) -> Vec<&str> {
        sites.iter().map(|s| s.url.as_str()).collect()
    }

    #[test]
    fn the_sites_one_goes_to_often_now_come_first() {
        let mut s = Store::default();
        for i in 0..9 {
            s.history
                .push(visit(&format!("https://old.example/{i}"), 90));
        }
        for i in 0..3 {
            s.history
                .push(visit(&format!("https://www.news.example/{i}"), 1));
            s.history.push(visit("https://mail.example/box?u=1", 2));
            s.history.push(visit("http://localhost:3000/", 3));
        }
        s.history.push(visit("https://news.example/9", 0));
        // A page that takes itself somewhere, however often.
        for i in 0..50 {
            s.history.push(HistoryEntry {
                by_page: true,
                ..visit(&format!("https://pushy.example/{i}"), 0)
            });
        }
        // Too few, a search, a login page and what isn't on the web.
        s.history.push(visit("https://once.example/", 0));
        for _ in 0..5 {
            s.history.push(visit("https://duckduckgo.com/?q=fox", 0));
            s.history.push(visit("https://accounts.example/o", 0));
            s.history.push(visit("file:///Users/me/a.html", 0));
            s.history.push(visit("data:text/html,x", 0));
        }
        let (favourites, frequent) = s.home_sites(0, NOW);
        assert!(favourites.is_empty());
        assert_eq!(
            urls(&frequent),
            [
                "https://news.example/",
                "http://localhost:3000/",
                "https://mail.example/box?u=1",
                "https://old.example/",
            ]
        );
        assert_eq!(frequent[0].host, "news.example");
        assert_eq!(frequent[1].host, "localhost:3000");
        assert_eq!(frequent[0].title, "title of https://news.example/9");
    }

    #[test]
    fn favourites_are_on_the_bar_itself_and_not_shown_twice() {
        let mut s = Store::default();
        let bookmark = |id, url: &str, folder| Bookmark {
            id,
            title: "B".into(),
            url: url.into(),
            folder,
        };
        s.bookmarks = vec![
            bookmark(1, "https://www.github.example/", 0),
            bookmark(2, "https://deep.example/", 7),
            bookmark(3, "javascript:alert(1)", 0),
        ];
        for _ in 0..4 {
            s.history.push(visit("https://github.example/pulls", 0));
            s.history.push(visit("https://deep.example/", 0));
        }
        let (favourites, frequent) = s.home_sites(0, NOW);
        assert_eq!(urls(&favourites), ["https://www.github.example/"]);
        assert_eq!(urls(&frequent), ["https://deep.example/"]);
    }

    #[test]
    fn a_removed_site_stays_away_in_that_profile() {
        let mut s = Store::default();
        for profile in [0, 2] {
            for _ in 0..3 {
                s.history.push(HistoryEntry {
                    profile,
                    ..visit("https://a.example/", 0)
                });
            }
        }
        s.hide_home_site(0, "www.a.example");
        s.hide_home_site(0, "a.example");
        assert_eq!(s.settings.home_hidden.len(), 1);
        assert!(s.home_sites(0, NOW).1.is_empty());
        assert_eq!(s.home_sites(2, NOW).1.len(), 1);
        // With the history goes what it says about the owner.
        s.hide_home_site(2, "a.example");
        s.clear_history_since(0, NOW);
        assert_eq!(s.settings.home_hidden.len(), 2, "not with the last hour");
        s.clear_history_since(0, 0);
        assert_eq!(s.settings.home_hidden.len(), 1);
        s.clear_history();
        assert!(s.settings.home_hidden.is_empty());
        for i in 0..MAX_HIDDEN + 5 {
            s.hide_home_site(0, &format!("{i}.example"));
        }
        assert_eq!(s.settings.home_hidden.len(), MAX_HIDDEN);
    }

    #[test]
    fn hosts_are_read_without_parsing() {
        assert_eq!(
            site_of("https://me@a.example:8443/x@y"),
            Some(("https", "a.example:8443"))
        );
        assert_eq!(
            site_of("https://a.example?x=/"),
            Some(("https", "a.example"))
        );
        assert_eq!(site_of("about:blank"), None);
        assert_eq!(site_of("https:///x"), None);
    }
}
