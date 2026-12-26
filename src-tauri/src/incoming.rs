//! Foxlite as the system's browser: links and HTML files other apps hand to
//! us (Mail, Finder's "Open With", `open https://…`), and the "Default
//! browser" row in Settings.
//!
//! macOS delivers them through `application:openURLs:` (tao →
//! `RunEvent::Opened`), both at a cold launch — possibly before our setup
//! has run — and while we're running. Each one opens in a new foreground tab
//! of the focused window, and the app comes forward. URLs that arrive before
//! the startup windows exist wait in `PENDING`, so a "restore tabs" session
//! is restored first and the link is added on top.
//!
//! The bundle declares the http/https schemes and the HTML document types
//! (`src-tauri/Info.plist`), which is what lets macOS list Foxlite as a
//! default-browser choice. Making it the default is macOS's decision: we
//! only ask (NSWorkspace), and macOS shows its own confirmation.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use url::Url;

use crate::{native, state, store, tabs, windows};

/// The startup windows are open (`startup_done`).
static READY: AtomicBool = AtomicBool::new(false);
/// Links waiting to be opened, in the order they came: before startup
/// finished, or until the next run-loop turn.
static PENDING: Mutex<Vec<Url>> = Mutex::new(Vec::new());
/// A drain of `PENDING` is scheduled.
static DRAIN_SCHEDULED: AtomicBool = AtomicBool::new(false);
/// When startup finished. macOS often delivers the link that launched us
/// just *after* `applicationDidFinishLaunching:` (where our setup runs), so
/// a link arriving within `LAUNCH_WINDOW` of it counts as the launch link.
static STARTED: Mutex<Option<Instant>> = Mutex::new(None);
const LAUNCH_WINDOW: Duration = Duration::from_millis(1500);

/// Schemes we open when another app hands them to us.
pub fn acceptable(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https" | "file")
}

/// `RunEvent::Opened` (main thread): open each link — now, or once the
/// startup windows are up.
pub fn opened(app: &AppHandle, urls: Vec<Url>) {
    let urls: Vec<Url> = urls.into_iter().filter(acceptable).collect();
    crate::dbg_log!(
        "incoming: {} link(s), ready={}, {:?} after startup",
        urls.len(),
        READY.load(Ordering::Acquire),
        since_startup()
    );
    if urls.is_empty() {
        return;
    }
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend(urls);
    // Often inside an Apple-event callout: open on a later turn — one drain
    // for however many links arrive meanwhile, so they keep their order.
    if READY.load(Ordering::Acquire) && !DRAIN_SCHEDULED.swap(true, Ordering::AcqRel) {
        tabs::defer_main(app, |app| {
            DRAIN_SCHEDULED.store(false, Ordering::Release);
            let urls = take_pending();
            if !urls.is_empty() {
                let launch = since_startup().is_some_and(|d| d < LAUNCH_WINDOW);
                open_all(app, urls, launch);
            }
        });
    }
}

fn since_startup() -> Option<Duration> {
    STARTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .map(|t| t.elapsed())
}

fn take_pending() -> Vec<Url> {
    std::mem::take(&mut *PENDING.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Setup, after the startup windows (restored session or home) are open:
/// from now on links open directly; the ones that came early open now.
pub fn startup_done(app: &AppHandle) {
    *STARTED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    READY.store(true, Ordering::Release);
    let early = take_pending();
    if !early.is_empty() {
        crate::dbg_log!("incoming: {} link(s) from the launch", early.len());
        open_all(app, early, true);
    }
}

/// Open `urls` in new foreground tabs of the focused window (a new window if
/// none is open) and bring the app forward. `launch`: we were started to
/// open them.
pub fn open_all(app: &AppHandle, urls: Vec<Url>, launch: bool) {
    if state::lock(app).windows.is_empty() {
        // Shouldn't happen on macOS (the app quits with its last window),
        // but a link must never be dropped.
        if windows::create_window(app, None).is_none() {
            return;
        }
    }
    let mut urls = urls.into_iter();
    // Launched by a link without "restore tabs": the link replaces the
    // untouched home tab instead of opening next to it.
    if let Some(first) = urls.next() {
        if launch && fresh_home_tab(app) {
            crate::dbg_log!("incoming: {first} replaces the startup home tab");
            tabs::navigate_active(app, first);
        } else {
            let win = tabs::focused_win(app);
            tabs::open_url_in(app, &win, first, false);
        }
    }
    let win = tabs::focused_win(app);
    for url in urls {
        tabs::open_url_in(app, &win, url, false);
    }
    bring_forward(app, &win);
}

/// File ▸ Open File…: a page, PDF, picture… from this Mac, in a new tab —
/// private if the tab in front is.
pub fn choose_file(app: &AppHandle) {
    let private = tabs::active_private(app);
    let win = tabs::focused_win(app);
    let path = native::open_file_dialog(&[
        "public.text",
        "com.adobe.pdf",
        "public.image",
        "public.audiovisual-content",
        "com.apple.webarchive",
    ]);
    let url = path.and_then(|p| Url::from_file_path(p).ok());
    if let Some(url) = url {
        tabs::open_url_in(app, &win, url, private);
    }
}

/// In "open the home page" mode, the focused window holds just the home
/// tab it was opened with.
fn fresh_home_tab(app: &AppHandle) -> bool {
    if store::lock(app).settings.startup == "restore" {
        return false;
    }
    state::lock(app).focused().is_some_and(|w| w.untouched())
}

/// Un-minimize and focus window `win`, activating the app.
pub fn bring_forward(app: &AppHandle, win: &str) {
    if let Some(w) = app.get_window(win) {
        if w.is_minimized().unwrap_or(false) {
            let _ = w.unminimize();
        }
        let _ = w.show();
        crate::windows::to_front(&w);
    }
}

// ---- default browser ----------------------------------------------------------

/// For Settings ▸ General ▸ Default browser.
#[derive(Serialize, Clone)]
pub struct DefaultBrowserStatus {
    /// Foxlite opens http(s) links.
    pub(crate) is_default: bool,
    /// Running from an app bundle (an un-bundled debug binary can't be the
    /// default).
    pub(crate) bundled: bool,
    /// Name of the app macOS opens web links with now ("" if unknown).
    pub(crate) current: String,
    /// Something to tell the user ("" = nothing).
    pub(crate) hint: String,
}

#[tauri::command]
pub fn default_browser_status() -> DefaultBrowserStatus {
    imp::status()
}

/// "Make default": ask macOS (it shows its own confirmation). The outcome
/// arrives as a `default-browser` event with the new status. Returns
/// whether macOS was asked.
#[tauri::command]
pub fn make_default_browser(app: AppHandle) -> bool {
    ask_default(&app, "http")
}

/// Ask for `scheme`. Setting `http` makes macOS offer the whole "default web
/// browser" switch (https follows); should https lag behind, it's asked for
/// too.
fn ask_default(app: &AppHandle, scheme: &'static str) -> bool {
    let h = app.clone();
    imp::request_default(
        scheme,
        Box::new(move |ok| {
            crate::dbg_log!(
                "default browser ({scheme}): {}",
                if ok { "set" } else { "not set" }
            );
            let inner = h.clone();
            let _ = h.run_on_main_thread(move || {
                if ok && scheme == "http" && !imp::handles("https") && ask_default(&inner, "https")
                {
                    return;
                }
                let _ = inner.emit("default-browser", imp::status());
            });
        }),
    )
}

pub use imp::app_for;

#[cfg(target_os = "macos")]
mod imp {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send, sel};
    use objc2_foundation::NSString;

    use super::DefaultBrowserStatus;

    unsafe fn string(obj: Option<Retained<NSString>>) -> String {
        obj.map(|s| s.to_string()).unwrap_or_default()
    }

    unsafe fn main_bundle() -> Option<Retained<AnyObject>> {
        msg_send![class!(NSBundle), mainBundle]
    }

    /// (bundle path, bundle id) of the running app.
    unsafe fn own_bundle() -> (String, String) {
        let Some(b) = main_bundle() else {
            return Default::default();
        };
        (
            string(msg_send![&*b, bundlePath]),
            string(msg_send![&*b, bundleIdentifier]),
        )
    }

    /// The other app macOS opens `scheme` links with: (bundle id, name).
    pub fn app_for(scheme: &str) -> Option<(String, String)> {
        objc2::rc::autoreleasepool(|_| unsafe {
            let (_, ours) = own_bundle();
            handler_for(scheme).filter(|(id, _)| !id.is_empty() && *id != ours)
        })
    }

    /// The app macOS opens `scheme` links with: (bundle id, display name).
    unsafe fn handler_for(scheme: &str) -> Option<(String, String)> {
        let ws: Retained<AnyObject> = msg_send![class!(NSWorkspace), sharedWorkspace];
        let probe = NSString::from_str(&format!("{scheme}://example.com/"));
        let url: Option<Retained<AnyObject>> = msg_send![class!(NSURL), URLWithString: &*probe];
        let app_url: Option<Retained<AnyObject>> =
            msg_send![&*ws, URLForApplicationToOpenURL: &*url?];
        let app_url = app_url?;
        let bundle: Option<Retained<AnyObject>> =
            msg_send![class!(NSBundle), bundleWithURL: &*app_url];
        let id = bundle.map_or(String::new(), |b| string(msg_send![&*b, bundleIdentifier]));
        let path = string(msg_send![&*app_url, path]);
        let fm: Retained<AnyObject> = msg_send![class!(NSFileManager), defaultManager];
        let name = string(msg_send![&*fm, displayNameAtPath: &*NSString::from_str(&path)]);
        Some((id, name.trim_end_matches(".app").to_string()))
    }

    pub fn status() -> DefaultBrowserStatus {
        objc2::rc::autoreleasepool(|_| unsafe {
            let (path, id) = own_bundle();
            let bundled = path.ends_with(".app") && !id.is_empty();
            let http = handler_for("http");
            let https = handler_for("https");
            let ours = |h: &Option<(String, String)>| {
                bundled && h.as_ref().is_some_and(|(hid, _)| *hid == id)
            };
            let is_default = ours(&http) && ours(&https);
            let current = http.map(|(_, name)| name).unwrap_or_default();
            let hint = if !bundled {
                "This is a development build running outside an app bundle, so macOS \
                 can't make it the default browser. Build Foxlite.app (npm run build) \
                 and run that."
                    .to_string()
            } else if path.contains("/AppTranslocation/") || path.starts_with("/Volumes/") {
                "Move Foxlite to the Applications folder first, then make it the default."
                    .to_string()
            } else {
                String::new()
            };
            DefaultBrowserStatus {
                is_default,
                bundled,
                current,
                hint,
            }
        })
    }

    /// Is this app what macOS opens `scheme` links with?
    pub fn handles(scheme: &str) -> bool {
        objc2::rc::autoreleasepool(|_| unsafe {
            let (_, id) = own_bundle();
            !id.is_empty() && handler_for(scheme).is_some_and(|(h, _)| h == id)
        })
    }

    /// Ask LaunchServices to open `scheme` links with this bundle
    /// (`-[NSWorkspace setDefaultApplicationAtURL:toOpenURLsWithScheme:…]`,
    /// macOS 12+; macOS asks the user). `done(set?)` runs on some
    /// background queue. Returns whether the request was made.
    pub fn request_default(scheme: &str, done: Box<dyn FnOnce(bool) + Send>) -> bool {
        objc2::rc::autoreleasepool(|_| unsafe {
            let Some(bundle) = main_bundle() else {
                return false;
            };
            let path = string(msg_send![&*bundle, bundlePath]);
            if !path.ends_with(".app") {
                return false;
            }
            let ws: Retained<AnyObject> = msg_send![class!(NSWorkspace), sharedWorkspace];
            let can: bool = msg_send![
                &*ws,
                respondsToSelector: sel!(setDefaultApplicationAtURL:toOpenURLsWithScheme:completionHandler:)
            ];
            if !can {
                return false;
            }
            let app_url: Retained<AnyObject> = msg_send![&*bundle, bundleURL];
            let done = std::sync::Mutex::new(Some(done));
            let handler = block2::RcBlock::new(move |error: *mut AnyObject| {
                if let Some(done) = done.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    done(error.is_null());
                }
            });
            let _: () = msg_send![
                &*ws,
                setDefaultApplicationAtURL: &*app_url,
                toOpenURLsWithScheme: &*NSString::from_str(scheme),
                completionHandler: &*handler
            ];
            true
        })
    }
}

#[cfg(windows)]
use crate::win::incoming as imp;

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use super::DefaultBrowserStatus;

    pub fn status() -> DefaultBrowserStatus {
        DefaultBrowserStatus {
            is_default: false,
            bundled: false,
            current: String::new(),
            hint: "Setting the default browser is only available on macOS for now.".into(),
        }
    }

    pub fn handles(_scheme: &str) -> bool {
        false
    }

    pub fn app_for(_scheme: &str) -> Option<(String, String)> {
        None
    }

    pub fn request_default(_scheme: &str, _done: Box<dyn FnOnce(bool) + Send>) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_and_file_links_are_opened() {
        for ok in [
            "https://example.com/",
            "http://a.b/c",
            "file:///tmp/page.html",
        ] {
            assert!(acceptable(&Url::parse(ok).unwrap()), "{ok}");
        }
        for no in [
            "javascript:alert(1)",
            "data:text/html,hi",
            "foxlite://x",
            "mailto:a@b.c",
            "tauri://localhost/settings.html",
        ] {
            assert!(!acceptable(&Url::parse(no).unwrap()), "{no}");
        }
    }
}
