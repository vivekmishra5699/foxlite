//! "Find anything you've read": the text of the pages the owner reads, kept
//! on this computer, so that a page can be found again by what it said and
//! not only by its title (History, and the address field).
//!
//! `page.js` hands over a page's text once it has been in front for a few
//! seconds. It goes into one file per profile (`store.rs`), which a search
//! reads from start to end (`search.rs`): no database, no index, and nothing
//! in memory while nobody searches.
//!
//! What is kept is history and goes with it: with a visit that is removed,
//! with "Clear history", when Foxlite quits if that is set, and with the
//! profile. Never kept: private tabs, agents' tabs, web apps, pages that ask
//! for a password or a card, and the sites of [`too_private`].

mod fold;
mod search;
mod store;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

pub use store::{key_of, Entry};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Webview};
use url::Url;

use crate::store as browser;
use crate::{page_world, profiles, state, tabs, url_util};

const PAGE_JS: &str = concat!(
    include_str!("page.js"),
    "return await foxliteWhatItSays(Number(seconds), Number(known));"
);

/// A page counts as read after this many seconds in front…
const READ_AFTER: u32 = 5;
/// …and is looked at once more this much later: some show the rest of their
/// text only then.
const AGAIN_AFTER: u32 = 40;

/// Most kept per profile. (About 10,000 pages; the oldest go first.)
const CAP: u64 = 48 << 20;
/// Written anew when it is over the cap, down to this…
const DOWN_TO: u64 = 40 << 20;
/// …or when this much of it counts no longer.
const STALE: u64 = 4 << 20;

/// Pages of this session remembered as kept, to not keep them twice.
const RECENT: usize = 128;

/// How many of the last pages [`latest`] knows.
const LATEST: usize = 24;

/// Searches read the files, everything else changes them.
static FILES: RwLock<()> = RwLock::new(());

/// What this session knows of the files.
#[derive(Default)]
struct Known {
    /// Profile → where its file ends.
    ends: HashMap<u64, u64>,
    /// (profile, address, its text as a number, how long that is), as kept.
    recent: Vec<(u64, u64, u64, usize)>,
    /// Profile → the pages it read last, the newest first ([`latest`]).
    latest: HashMap<u64, Vec<store::Entry>>,
}

static KNOWN: Mutex<Option<Known>> = Mutex::new(None);

fn known<R>(f: impl FnOnce(&mut Known) -> R) -> R {
    let mut k = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    f(k.get_or_insert_default())
}

/// The files changed other than by adding to them.
fn forget_known(profile: Option<u64>) {
    known(|k| match profile {
        Some(p) => {
            k.ends.remove(&p);
            k.recent.retain(|r| r.0 != p);
            k.latest.remove(&p);
        }
        None => *k = Known::default(),
    });
}

fn dir(app: &AppHandle) -> Option<PathBuf> {
    Some(browser::data_dir(app)?.join("pages"))
}

fn file(app: &AppHandle, profile: u64) -> Option<PathBuf> {
    Some(dir(app)?.join(format!("{profile}.pages")))
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Off the main thread: this reads and writes files.
fn in_background(work: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name("pages".into()).spawn(work);
}

/// Pages of a mailbox, a messenger, a bank or a sign-in are nobody's reading
/// matter: kept nowhere, whatever they look like.
fn too_private(url: &str) -> bool {
    let Ok(url) = Url::parse(url) else {
        return true;
    };
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    const SITES: [&str; 22] = [
        "mail.google.com",
        "chat.google.com",
        "messages.google.com",
        "voice.google.com",
        "pay.google.com",
        "myaccount.google.com",
        "outlook.live.com",
        "outlook.office.com",
        "outlook.office365.com",
        "teams.microsoft.com",
        "teams.live.com",
        "mail.yahoo.com",
        "web.whatsapp.com",
        "web.telegram.org",
        "messenger.com",
        "app.slack.com",
        "discord.com",
        "icloud.com",
        "paypal.com",
        "proton.me",
        "1password.com",
        "bitwarden.com",
    ];
    let of = |site: &str| {
        host.strip_suffix(site)
            .is_some_and(|sub| sub.is_empty() || sub.ends_with('.'))
    };
    const LABELS: [&str; 17] = [
        "mail", "webmail", "email", "inbox", "account", "accounts", "login", "signin", "auth",
        "sso", "oauth", "id", "pay", "payments", "checkout", "secure", "vault",
    ];
    let mut labels = host.split('.').rev();
    let _tld = labels.next();
    const PLACES: [&str; 17] = [
        "login", "signin", "sign-in", "sign_in", "signup", "sign-up", "checkout", "payment",
        "payments", "billing", "cart", "basket", "account", "accounts", "inbox", "messages",
        "password",
    ];
    SITES.iter().any(|s| of(s))
        || labels.any(|l| {
            LABELS.contains(&l)
                || l.starts_with("bank")
                || l.ends_with("bank")
                || l.contains("banking")
        })
        || url
            .path_segments()
            .is_some_and(|mut p| p.any(|s| PLACES.contains(&s.to_ascii_lowercase().as_str())))
}

/// Is the page of tab `id` one to keep? Its address and profile, if so.
fn candidate(app: &AppHandle, id: usize) -> Option<(String, u64)> {
    if crate::webapp::active() || !browser::lock(app).settings.remember_pages {
        return None;
    }
    let state = state::lock(app);
    let t = state.tab(id)?;
    let web = t.url.starts_with("http://") || t.url.starts_with("https://");
    if !web || t.discarded || !t.owners() || url_util::is_internal(&t.url) {
        return None;
    }
    if too_private(&t.url) || url_util::search_query_of(&t.url).is_some() {
        return None;
    }
    Some((t.url.clone(), state.profile_of_tab(id)?))
}

/// What `page.js` says.
#[derive(Deserialize)]
struct Said {
    title: String,
    text: String,
}

/// Tab `id` finished loading a page, or its page moved on to another address
/// by itself: keep what it says, once it has been read.
pub fn check(app: &AppHandle, id: usize) {
    ask(app, id, READ_AFTER, 0);
}

/// The page of tab `id` changed its address without a load (a web app).
pub fn moved(app: &AppHandle, id: usize, from: &str, to: &str) {
    if key_of(from) != key_of(to) {
        check(app, id);
    }
}

/// `kept`: how many characters of the page there are already.
fn ask(app: &AppHandle, id: usize, seconds: u32, kept: usize) {
    let Some((url, _)) = candidate(app, id) else {
        return;
    };
    let Some(view) = app.get_webview(&state::label_for(id)) else {
        return;
    };
    let h = app.clone();
    page_world::call(
        &view,
        None,
        PAGE_JS,
        vec![
            ("seconds", seconds.to_string().into()),
            ("known", kept.to_string().into()),
        ],
        Box::new(move |said| {
            let Some(said) = said.and_then(|s| serde_json::from_str::<Said>(&s).ok()) else {
                return;
            };
            tabs::defer_main(&h, move |app| {
                // (It may have gone elsewhere since.)
                let Some((now_at, profile)) = candidate(app, id) else {
                    return;
                };
                if store::key_of(&now_at) != store::key_of(&url) {
                    return;
                }
                let length = said.text.chars().count();
                keep(
                    app,
                    profile,
                    store::Page {
                        ts: now(),
                        url: url_util::plain(&url).into_owned(),
                        title: said.title,
                        text: said.text,
                    },
                );
                if kept == 0 {
                    ask(app, id, AGAIN_AFTER, length);
                }
            });
        }),
    );
}

fn keep(app: &AppHandle, profile: u64, page: store::Page) {
    let Some(path) = file(app, profile) else {
        return;
    };
    in_background(move || {
        let _alone = FILES.write().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = put(&path, profile, &page) {
            crate::dbg_log!("pages: not kept: {e}");
            forget_known(Some(profile));
        }
    });
}

fn put(path: &Path, profile: u64, page: &store::Page) -> std::io::Result<()> {
    let key = store::key_of(&page.url);
    let text = (store::key_of(&page.text.replace('#', " ")), page.text.len());
    let (end, same) = known(|k| {
        let same = k
            .recent
            .iter()
            .any(|&(p, u, t, len)| (p, u) == (profile, key) && (t, len) == text);
        (k.ends.get(&profile).copied(), same)
    });
    if same {
        return Ok(());
    }
    // The first of this session: where does the file end, and is it time to
    // tidy it up?
    let end = match end {
        Some(end) if end < CAP => end,
        _ => {
            let s = store::survey(path);
            if s.end > CAP || s.stale > STALE {
                store::compact(path, DOWN_TO)?
            } else {
                s.end
            }
        }
    };
    let (_, end) = store::append(path, end, page)?;
    known(|k| {
        k.ends.insert(profile, end);
        k.recent.retain(|r| (r.0, r.1) != (profile, key));
        if k.recent.len() >= RECENT {
            k.recent.remove(0);
        }
        k.recent.push((profile, key, text.0, text.1));
        if let Some(latest) = k.latest.get_mut(&profile) {
            latest.retain(|e| e.key != key);
            latest.insert(0, store::Entry::of(page));
            latest.truncate(LATEST);
        }
    });
    Ok(())
}

/// The pages `profile` read last, the newest first, for the home page. (Not
/// on the main thread: the first time, this goes through the file.)
pub fn latest(app: &AppHandle, profile: u64) -> Vec<store::Entry> {
    let Some(path) = file(app, profile) else {
        return Vec::new();
    };
    let _shared = FILES.read().unwrap_or_else(|e| e.into_inner());
    if let Some(all) = known(|k| k.latest.get(&profile).cloned()) {
        return all;
    }
    let all = store::latest(&path, LATEST);
    known(|k| k.latest.insert(profile, all.clone()));
    all
}

// ---- forgetting ---------------------------------------------------------------

/// Remove from the file of `profile` what `gone` picks: (when, its address
/// as a number).
fn remove(app: &AppHandle, profile: u64, gone: impl Fn(u64, u64) -> bool + Send + 'static) {
    let Some(path) = file(app, profile) else {
        return;
    };
    in_background(move || {
        let _alone = FILES.write().unwrap_or_else(|e| e.into_inner());
        let n = store::wipe(&path, |r| gone(r.ts, r.key));
        crate::dbg_log!("pages: removed {n:?}");
        forget_known(Some(profile));
    });
}

/// The owner removed `url` from their history.
pub fn forget_page(app: &AppHandle, profile: u64, url: &str) {
    let key = store::key_of(url);
    remove(app, profile, move |_, k| k == key);
}

/// Cleared: what `profile` read since `since` (0: everything).
pub fn forget_since(app: &AppHandle, profile: u64, since: u64) {
    if since > 0 {
        return remove(app, profile, move |ts, _| ts >= since);
    }
    let Some(path) = file(app, profile) else {
        return;
    };
    // (At once, on this thread: Foxlite may be about to quit.)
    let _alone = FILES.write().unwrap_or_else(|e| e.into_inner());
    let _ = std::fs::remove_file(path);
    forget_known(Some(profile));
}

/// Every profile's pages.
pub fn forget_all(app: &AppHandle) {
    let _alone = FILES.write().unwrap_or_else(|e| e.into_inner());
    if let Some(dir) = dir(app) {
        let _ = std::fs::remove_dir_all(dir);
    }
    forget_known(None);
}

/// At launch: the files of profiles that are gone (deleted while Foxlite
/// couldn't, or in a settings file put back).
pub fn init(app: &AppHandle) {
    if crate::webapp::active() {
        return;
    }
    let Some(dir) = dir(app) else { return };
    let app = app.clone();
    in_background(move || {
        let Ok(files) = std::fs::read_dir(dir) else {
            return;
        };
        let _alone = FILES.write().unwrap_or_else(|e| e.into_inner());
        for f in files.flatten() {
            let name = f.file_name().to_string_lossy().into_owned();
            let of = name.strip_suffix(".pages").and_then(|n| n.parse().ok());
            let known = of.is_some_and(|p| browser::lock(&app).profiles.exists(p));
            if !known {
                let _ = std::fs::remove_file(f.path());
            }
        }
    });
}

// ---- asking -------------------------------------------------------------------

/// Who is searching → how to stop that search: the next one of the same page
/// replaces it.
static SEARCHES: Mutex<Vec<(String, Arc<AtomicBool>)>> = Mutex::new(Vec::new());

fn started(who: &str) -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let mut all = SEARCHES.lock().unwrap_or_else(|e| e.into_inner());
    all.retain(|(w, old)| {
        let same = w == who;
        if same {
            old.store(true, Ordering::Relaxed);
        }
        !same && Arc::strong_count(old) > 1
    });
    all.push((who.to_string(), stop.clone()));
    stop
}

#[derive(Default, Serialize)]
pub struct Found {
    #[serde(flatten)]
    hits: search::Hits,
    /// Host → icon.
    favicons: HashMap<String, String>,
}

/// The pages the owner read that say `query`, best first. `None`: the same
/// page has asked for something else since.
#[tauri::command]
pub async fn search_pages(
    app: AppHandle,
    webview: Webview,
    query: String,
    offset: usize,
    limit: usize,
) -> Option<Found> {
    let stop = started(webview.label());
    let found = Some(Found::default());
    let Some(q) = search::Query::new(&query) else {
        return found;
    };
    let Some(path) = profiles::profile_of(&app, &webview).and_then(|p| file(&app, p)) else {
        return found;
    };
    let limit = limit.clamp(1, 50);
    let hits = tauri::async_runtime::spawn_blocking(move || {
        let _shared = FILES.read().unwrap_or_else(|e| e.into_inner());
        search::search(&path, &q, offset, limit, now(), &stop)
    })
    .await
    .ok()??;
    let favicons = {
        let s = browser::lock(&app);
        let hosts: HashSet<String> = hits
            .hits
            .iter()
            .filter_map(|h| Url::parse(&h.url).ok()?.host_str().map(str::to_string))
            .collect();
        hosts
            .into_iter()
            .filter_map(|h| Some((h.clone(), s.favicon_for(&format!("https://{h}/"))?)))
            .collect()
    };
    Some(Found { hits, favicons })
}

/// (For the self-test: the pages that say `words`, and where they open.)
#[cfg(debug_assertions)]
pub fn find_now(app: &AppHandle, profile: u64, words: &str) -> Vec<(String, String)> {
    let (Some(q), Some(path)) = (search::Query::new(words), file(app, profile)) else {
        return Vec::new();
    };
    let _shared = FILES.read().unwrap_or_else(|e| e.into_inner());
    search::search(&path, &q, 0, 10, now(), &AtomicBool::new(false))
        .map(|found| found.hits.into_iter().map(|h| (h.url, h.open)).collect())
        .unwrap_or_default()
}

/// History page: remove one page and what it said.
#[tauri::command]
pub fn forget_read_page(app: AppHandle, webview: Webview, url: String) {
    if let Some(profile) = profiles::profile_of(&app, &webview) {
        forget_page(&app, profile, &url);
    }
}

#[derive(Default, Serialize)]
pub struct Kept {
    pages: usize,
    bytes: u64,
}

/// Settings: how much is kept for the profile of the window that asks.
#[tauri::command]
pub async fn pages_kept(app: AppHandle, webview: Webview) -> Kept {
    let Some(path) = profiles::profile_of(&app, &webview).and_then(|p| file(&app, p)) else {
        return Kept::default();
    };
    tauri::async_runtime::spawn_blocking(move || {
        let _shared = FILES.read().unwrap_or_else(|e| e.into_inner());
        let s = store::survey(&path);
        Kept {
            pages: s.pages,
            bytes: if s.pages > 0 { s.end } else { 0 },
        }
    })
    .await
    .unwrap_or_default()
}

/// Settings: remove all of it, but leave the history.
#[tauri::command]
pub fn forget_read_pages(app: AppHandle, webview: Webview) {
    if let Some(profile) = profiles::profile_of(&app, &webview) {
        forget_since(&app, profile, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mail_money_and_sign_ins_are_left_out() {
        for url in [
            "https://mail.google.com/mail/u/0/#inbox/x",
            "https://web.whatsapp.com/",
            "https://www.paypal.com/activity",
            "https://netbanking.hdfcbank.com/",
            "https://www.commerzbank.de/konto",
            "https://onlinebanking.example.com/",
            "https://accounts.example.com/x",
            "https://shop.example.com/checkout/address",
            "https://example.com/Login?next=/",
            "not an address",
        ] {
            assert!(too_private(url), "{url}");
        }
        for url in [
            "https://en.wikipedia.org/wiki/Bank",
            "https://www.bbc.co.uk/news/articles/x",
            "https://blog.example.com/how-to-login-faster",
            "https://news.example.com/2026/banks-in-trouble",
            "https://email-tips.example.com/",
            "https://pay.example/", // the site itself is called that
        ] {
            assert_eq!(too_private(url), url.contains("pay.example"), "{url}");
        }
    }
}
