//! `native_privacy` for Windows: HTTPS-first's hooks, tracking prevention,
//! the profiles' data and clearing it, and quitting.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use serde_json::json;
use tauri::Webview;
use webview2_com::ClearBrowsingDataCompletedHandler;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::core::Interface;

use super::{after, cdp, data_folder, flag, in_background, later, nav, value, view, with, View};
use crate::https_first::NavCheck;
use crate::native_privacy::{BlockingLookup, HttpsHooks, QuitHook};
use crate::profiles::StoreId;

thread_local! {
    static HTTPS: RefCell<Option<Rc<HttpsHooks>>> = const { RefCell::new(None) };
    static BLOCKING: RefCell<Option<Rc<BlockingLookup>>> = const { RefCell::new(None) };
    static QUIT: RefCell<Option<Rc<QuitHook>>> = const { RefCell::new(None) };
    /// The quit is under way.
    static QUITTING: Cell<bool> = const { Cell::new(false) };
}

// ---- HTTPS-first -------------------------------------------------------------------

pub fn set_https_hooks(hooks: HttpsHooks) {
    HTTPS.with(|h| *h.borrow_mut() = Some(Rc::new(hooks)));
}

fn https() -> Option<Rc<HttpsHooks>> {
    HTTPS.with(|h| h.borrow().clone())
}

/// A tab goes to an `http:` address: true if it may not.
pub fn https_policy(label: &str, check: &NavCheck) -> bool {
    https().is_some_and(|h| (h.policy)(label, check))
}

/// A load failed: true if HTTPS-first has a question about that.
pub fn https_failed(label: &str, url: &str, domain: &str, code: isize, private: bool) -> bool {
    https().is_some_and(|h| (h.failed)(label, Some(url), domain, code, private))
}

pub fn load_url_with_timeout(webview: &Webview, url: &str, secs: f64) {
    let url = url.to_string();
    with(webview, move |v| {
        nav::repeat_start(&v.label, &url);
        nav::load(v, &url, secs);
    });
}

/// HTTPS-first's page, `html`, about the address `url`.
pub fn load_error_page(webview: &Webview, _base: &'static str, html: &str, url: &str) {
    let (html, url) = (html.to_string(), url.to_string());
    with(webview, move |v| {
        nav::repeat_start(&v.label, &url);
        nav::serve(v, &url, &url, html, nav::Own::Question);
    });
}

// ---- tracking prevention: Edge's, balanced --------------------------------------------

pub(super) fn profile(core: &ICoreWebView2) -> Option<ICoreWebView2Profile> {
    let core = core.cast::<ICoreWebView2_13>().ok()?;
    unsafe { core.Profile() }.ok()
}

pub fn in_private(core: &ICoreWebView2) -> bool {
    profile(core).is_some_and(|p| flag(|x| unsafe { p.IsInPrivateModeEnabled(x) }))
}

fn level(core: &ICoreWebView2) -> Option<bool> {
    let p = profile(core)?.cast::<ICoreWebView2Profile3>().ok()?;
    let level = value(|x| unsafe { p.PreferredTrackingPreventionLevel(x) });
    Some(level.0 >= COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_BALANCED.0)
}

pub fn ensure_tracking_prevention(webview: &Webview) {
    with(webview, |v| {
        if level(&v.core) == Some(false) {
            let p = profile(&v.core).and_then(|p| p.cast::<ICoreWebView2Profile3>().ok());
            if let Some(p) = p {
                let _ = unsafe {
                    p.SetPreferredTrackingPreventionLevel(
                        COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_BALANCED,
                    )
                };
            }
        }
    });
}

/// (Each web view sees to its own: there is none yet.)
pub fn ensure_tracking_prevention_default() -> Option<bool> {
    tracking_prevention_default()
}

pub fn tracking_prevention_default() -> Option<bool> {
    let v = super::views().into_iter().find(|v| !v.private)?;
    level(&v.core)
}

#[cfg(debug_assertions)]
pub fn tracking_prevention(webview: &Webview) -> Option<bool> {
    level(&super::of(webview)?.core)
}

pub fn macos_version() -> (u32, u32) {
    (0, 0)
}

pub fn fingerprint_supported() -> bool {
    true
}

pub fn set_fingerprint_protection(webview: &Webview, on: bool) {
    with(webview, move |v| super::fingerprint::set(v, on));
}

// ---- blocking per site -------------------------------------------------------------------

pub fn set_blocking_lookup(lookup: BlockingLookup) {
    BLOCKING.with(|b| {
        let mut b = b.borrow_mut();
        if b.is_none() {
            *b = Some(Rc::new(lookup));
        }
    });
}

/// Are ads and trackers blocked on pages of this host?
pub fn blocking_on(host: &str, private: bool) -> bool {
    let lookup = BLOCKING.with(|b| b.borrow().clone());
    lookup.is_none_or(|l| l(host, private))
}

// ---- the profiles' data ----------------------------------------------------------------------

pub fn data_stores_supported() -> bool {
    true
}

/// Delete a profile's folder. Its browser processes go a moment after its
/// last web view, and hold it until then. (`false`: at the next start.)
pub fn remove_data_store(id: StoreId, done: Box<dyn FnOnce(bool)>) {
    let Some(app) = super::app() else {
        return done(false);
    };
    let folder = data_folder(app, Some(id));
    in_background(
        move || {
            (0..20).any(|i| {
                if i > 0 {
                    std::thread::sleep(Duration::from_millis(500));
                }
                match std::fs::remove_dir_all(&folder) {
                    Ok(()) => true,
                    Err(e) => e.kind() == std::io::ErrorKind::NotFound,
                }
            })
        },
        done,
    );
}

/// What a site keeps, and what is only there to be faster.
fn kinds(site_data: bool, cache: bool) -> COREWEBVIEW2_BROWSING_DATA_KINDS {
    let mut k = 0;
    if site_data {
        k |= COREWEBVIEW2_BROWSING_DATA_KINDS_ALL_SITE.0;
    }
    if cache {
        k |= COREWEBVIEW2_BROWSING_DATA_KINDS_DISK_CACHE.0
            | COREWEBVIEW2_BROWSING_DATA_KINDS_CACHE_STORAGE.0;
    }
    COREWEBVIEW2_BROWSING_DATA_KINDS(k)
}

/// The same for a profile that isn't open: files and folders below
/// `EBWebView\Default`.
const SITE_FILES: &[&str] = &[
    "Network",
    "Local Storage",
    "Session Storage",
    "IndexedDB",
    "WebStorage",
    "Service Worker",
    "File System",
    "databases",
    "Shared Dictionary",
];
const CACHE_FILES: &[&str] = &["Cache", "Code Cache", "GPUCache", "DawnWebGPUCache"];

fn clear_files(folder: &Path, site_data: bool, cache: bool) {
    let profile: PathBuf = folder.join("EBWebView").join("Default");
    let lists = [(site_data, SITE_FILES), (cache, CACHE_FILES)];
    for (_, names) in lists.into_iter().filter(|(on, _)| *on) {
        for name in names {
            let _ = std::fs::remove_dir_all(profile.join(name));
        }
    }
}

/// Clear the data of these profiles, then `done`.
pub fn clear_website_data(
    stores: Vec<Option<StoreId>>,
    site_data: bool,
    cache: bool,
    done: Box<dyn FnOnce()>,
) {
    let left = Rc::new(Cell::new(stores.len() + 1));
    let done = Rc::new(RefCell::new(Some(done)));
    let one_done = move || {
        left.set(left.get() - 1);
        if left.get() == 0 {
            let done = done.borrow_mut().take();
            if let Some(done) = done {
                done();
            }
        }
    };
    let views = super::views();
    for store in stores {
        let open = views.iter().find(|v| !v.private && v.store == store);
        let profile = open
            .and_then(|v| profile(&v.core))
            .and_then(|p| p.cast::<ICoreWebView2Profile2>().ok());
        let finish = one_done.clone();
        if let Some(p) = profile {
            let finish = Cell::new(Some(finish));
            let handler = ClearBrowsingDataCompletedHandler::create(Box::new(move |_| {
                if let Some(f) = finish.take() {
                    later(f);
                }
                Ok(())
            }));
            let kinds = kinds(site_data, cache);
            if unsafe { p.ClearBrowsingData(kinds, &handler) }.is_ok() {
                continue;
            }
            // (The handler never runs: its count is given back here.)
            later(one_done.clone());
        } else if let Some(app) = super::app() {
            let folder = data_folder(app, store);
            in_background(
                move || clear_files(&folder, site_data, cache),
                move |()| finish(),
            );
        } else {
            finish();
        }
    }
    one_done();
}

/// One site's cookies, storage and caches.
pub fn clear_site(v: &Rc<View>, host: &str) {
    let label = v.label.clone();
    let host = host.to_string();
    let site = crate::webapp::scope::site_of(&host);
    for scheme in ["https", "http"] {
        for host in [host.clone(), site.clone(), format!("www.{site}")] {
            cdp::tell(
                v,
                "Storage.clearDataForOrigin",
                json!({ "origin": format!("{scheme}://{host}"), "storageTypes": "all" }),
            );
        }
    }
    cdp::call(v, "Network.getAllCookies", json!({}), move |r| {
        let (Some(v), Some(r)) = (view(&label), r) else {
            return;
        };
        for c in r["cookies"].as_array().into_iter().flatten() {
            let domain = c["domain"].as_str().unwrap_or_default();
            let bare = domain.trim_start_matches('.');
            if bare == site || bare.ends_with(&format!(".{site}")) {
                cdp::tell(
                    &v,
                    "Network.deleteCookies",
                    json!({ "name": c["name"], "domain": domain, "path": c["path"] }),
                );
            }
        }
    });
}

/// (Logins given to a server's own prompt go with the browser's session.)
pub fn clear_logins_of(_webview: &Webview) {}

/// Self-test: (cookies, sites with storage) in the normal session.
#[cfg(debug_assertions)]
pub fn count_website_data(report: Box<dyn FnOnce(usize, Vec<String>)>) {
    let open = super::views()
        .into_iter()
        .find(|v| !v.private && v.store.is_none());
    match open {
        None => report(0, Vec::new()),
        Some(v) => cdp::call(&v, "Network.getAllCookies", json!({}), move |r| {
            let r = r.unwrap_or_default();
            let cookies = r["cookies"].as_array().cloned().unwrap_or_default();
            let sites = cookies
                .iter()
                .filter_map(|c| c["domain"].as_str().map(str::to_string))
                .collect();
            report(cookies.len(), sites);
        }),
    }
}

// ---- quitting ------------------------------------------------------------------------------------

pub fn install_quit_hook(hook: QuitHook) -> bool {
    QUIT.with(|q| *q.borrow_mut() = Some(Rc::new(hook)));
    true
}

pub fn quit_hook_installed() -> bool {
    QUIT.with(|q| q.borrow().is_some())
}

/// Quit, unless a page or the owner has something against it.
pub fn request_quit() {
    later(|| {
        if QUITTING.with(Cell::get) {
            return; // on its way: asked, or clearing
        }
        let Some(hook) = QUIT.with(|q| q.borrow().clone()) else {
            return exit();
        };
        QUITTING.with(|q| q.set(true));
        let waits = hook(Box::new(|quit| {
            if quit {
                later(exit);
            } else {
                QUITTING.with(|q| q.set(false));
            }
        }));
        if !waits {
            exit();
        }
    });
}

fn exit() {
    if let Some(app) = super::app() {
        app.exit(0);
    }
}

/// From now on nothing keeps Foxlite open longer than this.
pub fn quit_at_the_latest() {
    after(
        Duration::from_secs_f64(crate::native_privacy::QUIT_TIMEOUT_SECS),
        exit,
    );
}
