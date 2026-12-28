//! Update check. Foxlite is ad-hoc signed and published as DMGs on the
//! project's GitHub releases page, so there is no self-updater: at most once
//! a day — and on "Check now" in Settings ▸ General — the app asks GitHub's
//! releases API for the newest release, compares versions (semver; drafts and
//! pre-releases ignored) and, when there is a newer one, shows "Update
//! available" in the ☰ menu and in About. Those open the release page or
//! download the DMG through the download manager.
//!
//! Light by construction: one HTTPS GET through the system's NSURLSession
//! (ephemeral — no cookies, no cache), kicked off from the housekeeping tick
//! that already runs; the reply is parsed on NSURLSession's own queue, never
//! on the UI thread. No request before the first window is up, none while
//! only private tabs are open, and failures stay silent apart from the About
//! row.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use url::Url;

use crate::store::{self, Dirty};
use crate::{native, state, tabs};

/// The project's repository (Cargo.toml `repository` = the git `origin`
/// remote). Releases are published here.
pub const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");

/// Check at most this often.
const CHECK_EVERY_SECS: u64 = 24 * 60 * 60;

/// Debug builds only: fetch release metadata from here instead of GitHub
/// (the self-test points it at a local mock server).
#[cfg(debug_assertions)]
const ENDPOINT_ENV: &str = "FOXLITE_UPDATE_URL";

/// Larger replies are refused (the real one is a few tens of KB).
const MAX_BODY: usize = 2 * 1024 * 1024;

/// What the last successful check found (persisted in settings, so the
/// indicator survives a restart without asking again).
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug, Default)]
#[serde(default)]
pub struct Release {
    /// "0.2.0"
    pub version: String,
    /// The release's page on GitHub.
    pub page: String,
    /// The DMG to download ("" when the release has none).
    pub dmg: String,
}

/// For Settings ▸ General (also pushed as the `update-status` event).
#[derive(Serialize, Clone)]
pub struct UpdateStatus {
    current: String,
    auto: bool,
    /// Epoch seconds of the last check (0 = never).
    checked_at: u64,
    checking: bool,
    /// Why the last check failed ("" = it didn't).
    error: String,
    latest: Option<Release>,
    /// `latest` is newer than this build.
    available: bool,
    releases_page: String,
}

impl Release {
    /// Without the links `trusted` rejects: the page falls back to the
    /// releases list, the DMG to none.
    fn vetted(mut self, trusted: &dyn Fn(&str) -> bool) -> Release {
        if !trusted(&self.page) {
            self.page = releases_page();
        }
        if !trusted(&self.dmg) {
            self.dmg.clear();
        }
        self
    }
}

static CHECKING: AtomicBool = AtomicBool::new(false);
static LAST_ERROR: Mutex<String> = Mutex::new(String::new());

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// GitHub's API address for `repo` ("https://github.com/owner/name").
fn api_url(repo: &str) -> String {
    let path = repo
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .trim_start_matches("https://github.com/");
    format!("https://api.github.com/repos/{path}/releases?per_page=10")
}

/// The releases list on GitHub.
pub fn releases_page() -> String {
    format!("{}/releases", REPOSITORY.trim_end_matches('/'))
}

fn endpoint() -> String {
    #[cfg(debug_assertions)]
    if let Some(u) = std::env::var(ENDPOINT_ENV).ok().filter(|u| !u.is_empty()) {
        return u;
    }
    api_url(REPOSITORY)
}

/// Only this project's releases on GitHub are opened or downloaded (and, in
/// debug builds, the mock server's): anybody can have a page on github.com.
fn trusted(link: &str) -> bool {
    let Ok(u) = Url::parse(link) else {
        return false;
    };
    // (Parsed: any `..` is resolved. GitHub's names ignore case.)
    let ours = releases_page();
    let (start, rest) = u.as_str().split_at_checked(ours.len()).unwrap_or_default();
    let own = start.eq_ignore_ascii_case(&ours) && (rest.is_empty() || rest.starts_with('/'));
    #[cfg(debug_assertions)]
    if own {
        return true;
    } else if let Some(mock) = std::env::var(ENDPOINT_ENV)
        .ok()
        .and_then(|e| Url::parse(&e).ok())
    {
        return u.origin() == mock.origin();
    }
    own
}

// ---- parsing (pure) ---------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct GhRelease {
    tag_name: String,
    html_url: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<GhAsset>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

/// A release tag as a version: "v0.2.0" / "0.2.0". Pre-releases
/// ("0.3.0-beta.1") don't count.
pub fn parse_version(tag: &str) -> Option<semver::Version> {
    let v = semver::Version::parse(tag.trim().trim_start_matches(['v', 'V'])).ok()?;
    v.pre.is_empty().then_some(v)
}

/// The newest proper release in a GitHub reply (the releases list, or a
/// single release). `Ok(None)`: there is none. Links that `trusted` rejects
/// are dropped (`Release::vetted`).
pub fn newest_release(
    json: &[u8],
    trusted: &dyn Fn(&str) -> bool,
) -> Result<Option<Release>, String> {
    let value: serde_json::Value =
        serde_json::from_slice(json).map_err(|_| "GitHub's reply could not be read".to_string())?;
    let list: Vec<GhRelease> = match value {
        serde_json::Value::Array(_) => serde_json::from_value(value).map_err(|e| e.to_string())?,
        serde_json::Value::Object(ref o) if o.contains_key("tag_name") => {
            vec![serde_json::from_value(value).map_err(|e| e.to_string())?]
        }
        _ => return Err("GitHub's reply had no releases".into()),
    };
    let best = list
        .into_iter()
        .filter(|r| !r.draft && !r.prerelease)
        // One without an installer for Windows is no news there.
        .filter(|r| !cfg!(windows) || pick_setup(&r.assets).is_some())
        .filter_map(|r| Some((parse_version(&r.tag_name)?, r)))
        .max_by(|a, b| a.0.cmp(&b.0));
    let Some((version, r)) = best else {
        return Ok(None);
    };
    let found = Release {
        version: version.to_string(),
        page: r.html_url,
        dmg: if cfg!(windows) {
            pick_setup(&r.assets).unwrap_or_default()
        } else {
            pick_dmg(&r.assets).unwrap_or_default()
        },
    };
    Ok(Some(found.vetted(trusted)))
}

/// The DMG for this Mac: universal first, then this architecture's, then
/// any.
fn pick_dmg(assets: &[GhAsset]) -> Option<String> {
    let lower = |a: &GhAsset| a.name.to_ascii_lowercase();
    let dmgs: Vec<&GhAsset> = assets
        .iter()
        .filter(|a| lower(a).ends_with(".dmg"))
        .collect();
    let arch: &[&str] = if cfg!(target_arch = "aarch64") {
        &["aarch64", "arm64"]
    } else {
        &["x64", "x86_64", "intel"]
    };
    dmgs.iter()
        .find(|a| lower(a).contains("universal"))
        .or_else(|| {
            dmgs.iter()
                .find(|a| arch.iter().any(|x| lower(a).contains(x)))
        })
        .or(dmgs.first())
        .map(|a| a.browser_download_url.clone())
}

/// The installer for this PC: this architecture's, then (Windows on Arm runs
/// it too) the 64-bit Intel one. (A 32-bit Windows runs only its own.)
fn pick_setup(assets: &[GhAsset]) -> Option<String> {
    let names: &[&str] = if cfg!(target_arch = "aarch64") {
        &["arm64", "aarch64", "x64"]
    } else if cfg!(target_arch = "x86") {
        &["x86-"]
    } else {
        &["x64", "x86_64"]
    };
    names.iter().find_map(|arch| {
        let found = assets.iter().find(|a| {
            let name = a.name.to_ascii_lowercase();
            name.ends_with(".exe") && name.contains("setup") && name.contains(arch)
        });
        found.map(|a| a.browser_download_url.clone())
    })
}

/// Is `release` newer than `current`?
pub fn is_newer(release: &Release, current: &semver::Version) -> bool {
    parse_version(&release.version).is_some_and(|v| v > *current)
}

/// Is an automatic check due? (`last` far in the future = the clock moved
/// back: check.)
pub fn due(auto: bool, last: u64, now: u64) -> bool {
    auto && (now >= last.saturating_add(CHECK_EVERY_SECS) || last > now.saturating_add(3600))
}

// ---- state ------------------------------------------------------------------

fn current_version(app: &AppHandle) -> semver::Version {
    app.package_info().version.clone()
}

/// What the last check found, as settings.json has it — a file any program
/// at this Mac can edit, so its links are checked like GitHub's reply.
fn saved(settings: &store::Settings) -> Option<Release> {
    let latest = settings.update_latest.clone()?;
    Some(latest.vetted(&trusted))
}

/// The newer release, if the last check found one.
pub fn available(app: &AppHandle) -> Option<Release> {
    let latest = saved(&store::lock(app).settings)?;
    is_newer(&latest, &current_version(app)).then_some(latest)
}

pub fn status(app: &AppHandle) -> UpdateStatus {
    let (auto, checked_at, latest) = {
        let s = store::lock(app);
        (
            s.settings.check_updates,
            s.settings.update_checked_at,
            saved(&s.settings),
        )
    };
    let current = current_version(app);
    UpdateStatus {
        current: current.to_string(),
        auto,
        checked_at,
        checking: CHECKING.load(Ordering::Acquire),
        error: LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        available: latest.as_ref().is_some_and(|r| is_newer(r, &current)),
        latest,
        releases_page: releases_page(),
    }
}

/// Requests only go out from an ordinary browsing session: a window is up
/// and not every tab is private. (The blocklist refresh follows it too.)
pub fn may_ask(app: &AppHandle) -> bool {
    let s = state::lock(app);
    may_ask_with(s.windows.len(), s.all_tabs().map(|t| t.incognito))
}

/// `may_ask` on (open windows, each tab's "private" flag).
fn may_ask_with(windows: usize, mut private: impl Iterator<Item = bool>) -> bool {
    windows > 0 && private.any(|p| !p)
}

/// Housekeeping tick (every 30 s, off the main thread): check if due.
pub fn tick(app: &AppHandle) {
    // Scripted self-tests never ask the real GitHub (only a mock endpoint).
    #[cfg(debug_assertions)]
    if std::env::var_os("FOXLITE_SELFTEST").is_some() && std::env::var_os(ENDPOINT_ENV).is_none() {
        return;
    }
    let (auto, last) = {
        let s = store::lock(app);
        (s.settings.check_updates, s.settings.update_checked_at)
    };
    if due(auto, last, now_secs()) && may_ask(app) {
        start(app);
    }
}

/// Ask GitHub now (unless a check is running). Returns at once; the result
/// arrives as an `update-status` event.
pub fn start(app: &AppHandle) {
    if !may_ask(app) || CHECKING.swap(true, Ordering::AcqRel) {
        return;
    }
    // Stamped up front: a failing network is retried tomorrow, not every
    // tick.
    store::lock(app).settings.update_checked_at = now_secs();
    store::touch(app, Dirty::Settings);
    emit_status(app);
    let url = endpoint();
    crate::dbg_log!("update check: GET {url}");
    let h = app.clone();
    fetch(&url, Box::new(move |reply| finish(&h, reply)));
}

/// The reply arrived (NSURLSession's queue).
fn finish(app: &AppHandle, reply: Result<Vec<u8>, String>) {
    let outcome = reply.and_then(|body| newest_release(&body, &trusted));
    crate::dbg_log!("update check: {outcome:?}");
    let error = match outcome {
        Ok(found) => {
            store::lock(app).settings.update_latest = found;
            store::touch(app, Dirty::Settings);
            String::new()
        }
        Err(e) => e,
    };
    *LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner()) = error;
    CHECKING.store(false, Ordering::Release);
    emit_status(app);
    tabs::emit_chrome_data(app);
}

fn emit_status(app: &AppHandle) {
    let _ = app.emit("update-status", status(app));
}

/// ☰ ▸ Update Available / About ▸ Release notes: the release page in a new
/// tab of the focused window.
pub fn open_page(app: &AppHandle) {
    let page = available(app).map_or_else(releases_page, |r| r.page);
    if let Ok(url) = Url::parse(&page) {
        tabs::open_external(app, url);
    }
}

// ---- HTTP: NSURLSession -----------------------------------------------------

type Reply = Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>;

/// GET `url` with the system's URL loading; `done` runs on NSURLSession's
/// delegate queue (a background thread).
#[cfg(target_os = "macos")]
fn fetch(url: &str, done: Reply) {
    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;

    objc2::rc::autoreleasepool(|_| unsafe {
        let ns_url: Option<Retained<AnyObject>> =
            msg_send![class!(NSURL), URLWithString: &*NSString::from_str(url)];
        let Some(ns_url) = ns_url else {
            done(Err("Bad update address".into()));
            return;
        };
        let config: Retained<AnyObject> = msg_send![
            class!(NSURLSessionConfiguration),
            ephemeralSessionConfiguration
        ];
        let _: () = msg_send![&*config, setTimeoutIntervalForRequest: 20.0f64];
        let _: () = msg_send![&*config, setTimeoutIntervalForResource: 60.0f64];
        let _: () = msg_send![&*config, setHTTPShouldSetCookies: false];
        // NSURLRequestReloadIgnoringLocalCacheData
        let _: () = msg_send![&*config, setRequestCachePolicy: 1usize];
        let session: Retained<AnyObject> =
            msg_send![class!(NSURLSession), sessionWithConfiguration: &*config];
        let request: Retained<AnyObject> =
            msg_send![class!(NSMutableURLRequest), requestWithURL: &*ns_url];
        let agent = format!("Foxlite/{} (update check)", env!("CARGO_PKG_VERSION"));
        for (field, value) in [
            ("Accept", "application/vnd.github+json"),
            ("X-GitHub-Api-Version", "2022-11-28"),
            ("User-Agent", agent.as_str()),
        ] {
            let _: () = msg_send![
                &*request,
                setValue: &*NSString::from_str(value),
                forHTTPHeaderField: &*NSString::from_str(field)
            ];
        }
        let done = Mutex::new(Some(done));
        let handler = RcBlock::new(
            move |data: *mut AnyObject, response: *mut AnyObject, error: *mut AnyObject| {
                let reply = read_reply(data, response, error);
                if let Some(done) = done.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    done(reply);
                }
            },
        );
        let task: Option<Retained<AnyObject>> =
            msg_send![&*session, dataTaskWithRequest: &*request, completionHandler: &*handler];
        if let Some(task) = task {
            let _: () = msg_send![&*task, resume];
        }
        // Let the session go once its one task is done.
        let _: () = msg_send![&*session, finishTasksAndInvalidate];
    });
}

/// NSURLSession's completion arguments → the body, or why there is none.
#[cfg(target_os = "macos")]
unsafe fn read_reply(
    data: *mut objc2::runtime::AnyObject,
    response: *mut objc2::runtime::AnyObject,
    error: *mut objc2::runtime::AnyObject,
) -> Result<Vec<u8>, String> {
    use objc2::rc::Retained;
    use objc2::{msg_send, sel};
    use objc2_foundation::NSString;

    if let Some(error) = error.as_ref() {
        let text: Option<Retained<NSString>> = msg_send![error, localizedDescription];
        return Err(text.map_or_else(|| "Network error".into(), |t| t.to_string()));
    }
    if let Some(response) = response.as_ref() {
        let http: bool = msg_send![response, respondsToSelector: sel!(statusCode)];
        if http {
            let code: isize = msg_send![response, statusCode];
            if !(200..300).contains(&code) {
                return Err(format!("GitHub answered with status {code}"));
            }
        }
    }
    let Some(data) = data.as_ref() else {
        return Err("Empty reply".into());
    };
    let len: usize = msg_send![data, length];
    if len > MAX_BODY {
        return Err("Reply too large".into());
    }
    let bytes: *const std::ffi::c_void = msg_send![data, bytes];
    if bytes.is_null() || len == 0 {
        return Err("Empty reply".into());
    }
    Ok(std::slice::from_raw_parts(bytes as *const u8, len).to_vec())
}

#[cfg(windows)]
fn fetch(url: &str, done: Reply) {
    crate::win::http::get_release_list(url, MAX_BODY, done);
}

#[cfg(not(any(target_os = "macos", windows)))]
fn fetch(_url: &str, done: Reply) {
    done(Err(
        "Update checks are only available on macOS for now.".into()
    ));
}

// ---- IPC: Settings ▸ General ----------------------------------------------------

#[tauri::command]
pub fn update_status(app: AppHandle) -> UpdateStatus {
    status(&app)
}

/// "Check now".
#[tauri::command]
pub fn check_for_updates(app: AppHandle) {
    start(&app);
}

/// "Download": the DMG through the download manager (the release page when
/// there is no DMG). Returns whether a download started.
#[tauri::command]
pub fn download_update(app: AppHandle, webview: tauri::Webview) -> bool {
    crate::windows::focus_from(&app, &webview);
    match available(&app) {
        Some(r) if !r.dmg.is_empty() => {
            native::start_download_in(webview.label(), &r.dmg);
            true
        }
        _ => {
            open_page(&app);
            false
        }
    }
}

/// "Release notes".
#[tauri::command]
pub fn open_update_page(app: AppHandle, webview: tauri::Webview) {
    crate::windows::focus_from(&app, &webview);
    open_page(&app);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shaped like GitHub's `GET /repos/{owner}/{repo}/releases` (trimmed).
    const FIXTURE: &str = r#"[
      {"tag_name":"v1.0.0","html_url":"https://github.com/o/r/releases/tag/v1.0.0","draft":true,"prerelease":false,"assets":[]},
      {"tag_name":"v0.4.0-rc.1","html_url":"https://github.com/o/r/releases/tag/v0.4.0-rc.1","draft":false,"prerelease":false,"assets":[]},
      {"tag_name":"v9.0.0","html_url":"https://github.com/o/r/releases/tag/v9.0.0","draft":false,"prerelease":true,"assets":[]},
      {"tag_name":"v0.10.0","html_url":"https://github.com/o/r/releases/tag/v0.10.0","draft":false,"prerelease":false,
       "body":"Notes","assets":[
         {"name":"Foxlite_0.10.0_aarch64.dmg","browser_download_url":"https://github.com/o/r/releases/download/v0.10.0/Foxlite_0.10.0_aarch64.dmg"},
         {"name":"Foxlite_0.10.0_universal.dmg","browser_download_url":"https://github.com/o/r/releases/download/v0.10.0/Foxlite_0.10.0_universal.dmg"},
         {"name":"Foxlite_0.10.0_x64-setup.exe","browser_download_url":"https://github.com/o/r/releases/download/v0.10.0/Foxlite_0.10.0_x64-setup.exe"},
         {"name":"Foxlite_0.10.0_arm64-setup.exe","browser_download_url":"https://github.com/o/r/releases/download/v0.10.0/Foxlite_0.10.0_arm64-setup.exe"},
         {"name":"Foxlite_0.10.0_x86-setup.exe","browser_download_url":"https://github.com/o/r/releases/download/v0.10.0/Foxlite_0.10.0_x86-setup.exe"},
         {"name":"Foxlite.app.tar.gz","browser_download_url":"https://github.com/o/r/releases/download/v0.10.0/Foxlite.app.tar.gz"}]},
      {"tag_name":"v0.9.1","html_url":"https://github.com/o/r/releases/tag/v0.9.1","draft":false,"prerelease":false,"assets":[]},
      {"tag_name":"nightly","html_url":"https://github.com/o/r/releases/tag/nightly","draft":false,"prerelease":false,"assets":[]}
    ]"#;

    fn github(u: &str) -> bool {
        u.starts_with("https://github.com/")
    }

    fn v(s: &str) -> semver::Version {
        semver::Version::parse(s).unwrap()
    }

    #[test]
    fn picks_the_newest_proper_release() {
        let r = newest_release(FIXTURE.as_bytes(), &github)
            .unwrap()
            .unwrap();
        // 0.10.0 > 0.9.1 numerically (not as text); the draft, the pre-release
        // flag, the -rc tag and the non-version tag are ignored.
        assert_eq!(r.version, "0.10.0");
        assert_eq!(r.page, "https://github.com/o/r/releases/tag/v0.10.0");
        let file = match std::env::consts::ARCH {
            _ if !cfg!(windows) => "Foxlite_0.10.0_universal.dmg",
            "aarch64" => "Foxlite_0.10.0_arm64-setup.exe",
            "x86" => "Foxlite_0.10.0_x86-setup.exe",
            _ => "Foxlite_0.10.0_x64-setup.exe",
        };
        assert_eq!(
            r.dmg,
            format!("https://github.com/o/r/releases/download/v0.10.0/{file}")
        );
        assert!(is_newer(&r, &v("0.1.0")));
        assert!(is_newer(&r, &v("0.9.9")));
        assert!(!is_newer(&r, &v("0.10.0")));
        assert!(!is_newer(&r, &v("1.0.0")));
    }

    #[test]
    fn single_release_and_odd_replies() {
        let one = r#"{"tag_name":"0.2.0","html_url":"https://github.com/o/r/releases/tag/0.2.0","assets":[]}"#;
        let r = newest_release(one.as_bytes(), &github).unwrap();
        if cfg!(windows) {
            assert_eq!(r, None, "nothing in it for Windows");
        } else {
            let r = r.unwrap();
            assert_eq!((r.version.as_str(), r.dmg.as_str()), ("0.2.0", ""));
        }
        assert_eq!(newest_release(b"[]", &github), Ok(None));
        assert!(newest_release(br#"{"message":"API rate limit exceeded"}"#, &github).is_err());
        assert!(newest_release(b"<html>", &github).is_err());
        // Links outside GitHub are not followed.
        let evil = r#"[{"tag_name":"v5.0.0","html_url":"https://evil.example/","assets":[
          {"name":"Foxlite_universal.dmg","browser_download_url":"https://evil.example/x.dmg"},
          {"name":"Foxlite_x64-setup.exe","browser_download_url":"https://evil.example/x.exe"},
          {"name":"Foxlite_x86-setup.exe","browser_download_url":"https://evil.example/y.exe"},
          {"name":"Foxlite_arm64-setup.exe","browser_download_url":"https://evil.example/a.exe"}]}]"#;
        let r = newest_release(evil.as_bytes(), &github).unwrap().unwrap();
        assert_eq!(r.page, releases_page());
        assert_eq!(r.dmg, "");
    }

    #[test]
    fn versions() {
        assert_eq!(parse_version("v1.2.3"), Some(v("1.2.3")));
        assert_eq!(parse_version(" 1.2.3 "), Some(v("1.2.3")));
        assert_eq!(parse_version("v1.2.3-beta.2"), None);
        assert_eq!(parse_version("1.2"), None);
        assert_eq!(parse_version("latest"), None);
        assert!(
            parse_version("v1.2.3+build.5").is_some(),
            "build metadata is fine"
        );
    }

    #[test]
    fn at_most_once_a_day() {
        let day = CHECK_EVERY_SECS;
        assert!(due(true, 0, 1_000_000));
        assert!(!due(false, 0, 1_000_000), "turned off");
        assert!(!due(true, 1_000_000, 1_000_000 + day - 1));
        assert!(due(true, 1_000_000, 1_000_000 + day));
        assert!(
            due(true, 1_000_000 + 10 * day, 1_000_000),
            "clock moved back"
        );
    }

    #[test]
    fn never_from_private_only_sessions() {
        assert!(!may_ask_with(0, std::iter::empty()), "no window yet");
        assert!(!may_ask_with(1, std::iter::empty()));
        assert!(
            !may_ask_with(2, [true, true].into_iter()),
            "only private tabs"
        );
        assert!(may_ask_with(1, [true, false].into_iter()));
    }

    #[test]
    fn repository_endpoint() {
        assert_eq!(
            api_url("https://github.com/owner/name"),
            "https://api.github.com/repos/owner/name/releases?per_page=10"
        );
        assert_eq!(
            api_url("https://github.com/owner/name.git"),
            "https://api.github.com/repos/owner/name/releases?per_page=10"
        );
        assert!(REPOSITORY.starts_with("https://github.com/"));
    }

    #[test]
    fn only_this_projects_releases_are_trusted() {
        let ours = releases_page();
        for path in ["", "/tag/v0.2.0", "/download/v0.2.0/Foxlite_universal.dmg"] {
            assert!(trusted(&format!("{ours}{path}")), "{path}");
        }
        assert!(trusted(
            &format!("{ours}/tag/v1").replace("foxlite", "Foxlite")
        ));
        let http = ours.replace("https:", "http:");
        let login = ours.replace("https://", "https://github.com@evil.example/");
        for bad in [
            "https://github.com/o/r/releases/download/v9.9.9/Foxlite.dmg",
            "https://github.com.evil.example/",
            http.as_str(),
            login.as_str(),
            &format!("{ours}-evil/download/x.dmg"),
            &format!("{ours}/../../../o/r/releases/download/x.dmg"),
            &format!("{ours}/%2e%2e/%2E%2e/x.dmg"),
            REPOSITORY,
            "",
        ] {
            assert!(!trusted(bad), "{bad}");
        }
    }

    /// Another program wrote a release of its own into settings.json.
    #[test]
    fn planted_links_are_not_offered() {
        let read = |page: &str, dmg: &str| {
            let latest = serde_json::json!({"version": "9.9.9", "page": page, "dmg": dmg});
            let s = serde_json::json!({ "update_latest": latest });
            saved(&serde_json::from_value(s).unwrap()).unwrap()
        };
        for evil in [
            "https://evil.example/Foxlite.dmg",
            "https://github.com/evil/foxlite/releases/download/v9.9.9/Foxlite.dmg",
            "file:///tmp/Foxlite.dmg",
        ] {
            let r = read(evil, evil);
            assert_eq!((r.page, r.dmg), (releases_page(), String::new()), "{evil}");
        }
        // One a real check saved stays as it is.
        let page = format!("{}/tag/v9.9.9", releases_page());
        let dmg = format!("{}/download/v9.9.9/Foxlite.dmg", releases_page());
        let r = read(&page, &dmg);
        assert_eq!((r.page, r.dmg), (page, dmg));
    }

    #[test]
    fn settings_without_update_fields_load() {
        let s: store::Settings = serde_json::from_str("{}").unwrap();
        assert!(s.check_updates, "on by default");
        assert_eq!((s.update_checked_at, s.update_latest), (0, None));
        assert_eq!(s.translate_provider, "google");
    }
}
