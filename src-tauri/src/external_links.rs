//! Links to other apps: `mailto:`, `tel:`, `zoommtg:`, `slack:`…
//!
//! WebKit has nothing to load there, so without this a click on one does
//! nothing. Only the owner's own click counts, or an address of theirs (the
//! address bar, a bookmark): then Foxlite finds the app macOS would open it
//! with and asks once, with the site's name — but for `mailto:`, where a new
//! message is all there is to see. "Always allow" is kept per site and scheme
//! beside its other permissions (`SiteSettings::apps`; for private tabs in
//! memory), and only for a site that came over a secure connection: anyone
//! on the way could speak in the name of another.
//!
//! After a "Cancel" the page stays quiet until the owner takes the tab
//! elsewhere. Agents' tabs never get here (`agent::mac::policy_blocks`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::AppHandle;
use url::Url;

use crate::store::{self, Dirty};
use crate::{incoming, tabs, url_util};

/// Schemes that are never another app's: the web's, a page's own, and what
/// would mount a disk, read a file or run a script. Besides them Foxlite's
/// (`url_util::APP_SCHEMES`).
const NEVER: &[&str] = &[
    "http",
    "https",
    "ws",
    "wss",
    "about",
    "blob",
    "data",
    "javascript",
    "vbscript",
    "file",
    "filesystem",
    "view-source",
    "applewebdata",
    "webkit-fake-url",
    "foxlite-page",
    "ftp",
    "smb",
    "cifs",
    "afp",
    "nfs",
    "disk",
    "disks",
    "help",
    "x-man-page",
    "applescript",
];

/// A page can't open one app window after another by itself: at most one in
/// this time without a question.
const PAUSE: Duration = Duration::from_secs(2);

/// A link of a page's to another app.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Link {
    /// The tab or pop-up.
    pub label: String,
    pub url: String,
    /// The site of the frame it is in ("" for one that is nobody's).
    pub host: String,
    /// …which came over https.
    pub secure: bool,
    /// The owner's click or key led here,
    pub user: bool,
    /// and it was on a link, not something a script made of it.
    pub clicked: bool,
    pub private: bool,
}

/// The same for Windows: its own ways to a file, a script, a help file or a
/// setting. Programs behind these were made for the owner's hand, not for a
/// web page's.
const NEVER_ON_WINDOWS: &[&str] = &[
    "shell",
    "search",
    "search-ms",
    "ms-search",
    "ms-msdt",
    "ms-officecmd",
    "ms-appinstaller",
    "ms-cxh",
    "ms-cxh-full",
    "ms-gamingoverlay",
    "ms-help",
    "ms-its",
    "ms-itss",
    "its",
    "mk",
    "res",
    "hcp",
    "mhtml",
    "ldap",
    "nntp",
    "news",
    "wsd",
    "wab",
    "jnlp",
    "jnlps",
    "windowsdefender",
    "windows.internal.immersivecontrolpanel",
    "ie.http",
    "ie.https",
    "microsoft-edge",
    "microsoft-edge-holographic",
    "vnd.ms.radio",
    "vbefile",
    "vbs",
    "wscript",
    "local",
    "explorer.exe",
];

/// The scheme of `url` if it may be another app's.
pub fn app_scheme(url: &str) -> Option<String> {
    let scheme = Url::parse(url).ok()?.scheme().to_string();
    // ("c:" is a drive.)
    let windows = cfg!(windows) && (scheme.len() < 2 || NEVER_ON_WINDOWS.contains(&&*scheme));
    let ours = windows || NEVER.contains(&scheme.as_str()) || url_util::is_app_scheme(&scheme);
    (!ours).then_some(scheme)
}

/// What to do about a link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Nothing, and nobody is told.
    Quiet,
    /// Say that no app opens such links.
    NoApp,
    Ask,
    Open,
}

/// What is known when a link is followed.
#[derive(Clone, Copy, Debug, Default)]
struct Known {
    /// An app on this Mac opens it.
    app: bool,
    /// "Always allow" was ticked for this site.
    always: bool,
    /// The owner said no to this page, or is being asked.
    refused: bool,
    /// The page has just had something done for it.
    just: bool,
}

fn step(link: &Link, scheme: &str, known: Known) -> Step {
    let unasked = known.always || (scheme == "mailto" && link.clicked);
    match known {
        _ if !link.user => Step::Quiet,
        Known { refused: true, .. } => Step::Quiet,
        Known { just: true, .. } if unasked || !known.app => Step::Quiet,
        Known { app: false, .. } => Step::NoApp,
        _ if unasked => Step::Open,
        _ => Step::Ask,
    }
}

/// May "Always allow this for …" be offered, and an earlier one count?
fn can_remember(link: &Link) -> bool {
    link.secure && !link.host.is_empty()
}

/// The question about a link to `app` from `host`: headline and text.
fn wording(app: &str, host: &str, url: &str) -> (String, String) {
    let who = if host.is_empty() {
        "It leads to".to_string()
    } else {
        format!("{host} wants to open")
    };
    (
        format!("Open this link in {app}?"),
        format!("{who} {}", crate::http_auth::tame(url)),
    )
}

fn no_app(scheme: &str) -> String {
    let here = if cfg!(windows) { "PC" } else { "Mac" };
    format!("No app on this {here} opens “{scheme}:” links")
}

// ---- what was allowed -------------------------------------------------------

/// Decided in private tabs, over what is saved: (host, scheme) → without a
/// question? Gone at quit.
static PRIVATE: Mutex<BTreeMap<(String, String), bool>> = Mutex::new(BTreeMap::new());

fn allowed(app: &AppHandle, link: &Link, scheme: &str) -> bool {
    can_remember(link) && allowed_for(app, &link.host, link.private).contains(scheme)
}

/// The schemes `host` opens without a question, in a private or normal tab.
pub fn allowed_for(app: &AppHandle, host: &str, private: bool) -> BTreeSet<String> {
    let s = store::lock(app);
    let mut all = s
        .sites
        .get(host)
        .map(|s| s.apps.clone())
        .unwrap_or_default();
    drop(s);
    if private {
        let decided = PRIVATE.lock().unwrap_or_else(|e| e.into_inner());
        for ((_, scheme), on) in decided.iter().filter(|((h, _), _)| h == host) {
            if *on {
                all.insert(scheme.clone());
            } else {
                all.remove(scheme);
            }
        }
    }
    all
}

/// Let `host` open `scheme:` links without a question, or not any more.
pub fn set_allowed(app: &AppHandle, host: &str, scheme: &str, on: bool, private: bool) {
    if private {
        let mut decided = PRIVATE.lock().unwrap_or_else(|e| e.into_inner());
        decided.insert((host.to_string(), scheme.to_string()), on);
        return;
    }
    {
        let mut s = store::lock(app);
        let site = s.sites.entry(host.to_string()).or_default();
        if on {
            site.apps.insert(scheme.to_string());
        } else {
            site.apps.remove(scheme);
        }
        if site.is_empty() {
            s.sites.remove(host);
        }
    }
    store::touch(app, Dirty::Settings);
}

/// What to call `scheme:` links in Settings and menus: by the app that opens
/// them.
pub fn name_of(scheme: &str) -> String {
    match incoming::app_for(scheme) {
        Some((_, name)) if !name.is_empty() => name,
        _ => format!("{scheme}:"),
    }
}

/// Settings ▸ Site permissions: "Links to Zoom: Open / Ask".
#[tauri::command]
pub fn set_site_app(app: AppHandle, host: String, scheme: String, allowed: bool) {
    set_allowed(&app, &host, &scheme, allowed, false);
}

// ---- the owner's own addresses ----------------------------------------------

/// The scheme of `input` if someone may mean a link to another app by it:
/// "mailto:a@b.example", "zoommtg://…" — not "note: buy milk".
fn typed_scheme(input: &str) -> Option<String> {
    let input = input.trim();
    if input.contains(char::is_whitespace) {
        return None;
    }
    app_scheme(input)
}

/// `input` (the address bar, a bookmark, a dropped link) leads to another
/// app: `true`, and it is taken care of. Anything else is for the web, a
/// search if need be.
pub fn open_typed(app: &AppHandle, input: &str) -> bool {
    let Some(scheme) = typed_scheme(input) else {
        return false;
    };
    let input = input.trim().to_string();
    if incoming::app_for(&scheme).is_none() {
        // ("site:example.com", "localhost:8080": no address of an app's.)
        let address = input[scheme.len()..].starts_with("://");
        if address {
            tabs::notice(app, &no_app(&scheme));
        }
        return address;
    }
    let link = Link {
        label: String::new(),
        url: input,
        user: true,
        clicked: true,
        ..Link::default()
    };
    tabs::defer_main(app, move |app| follow(app, link));
    true
}

// ---- following one ----------------------------------------------------------

/// Tabs whose page the owner said no to, and when something was last opened
/// (or said) for a tab without a question.
#[derive(Default)]
struct Pages {
    refused: BTreeSet<String>,
    last: Vec<(String, Instant)>,
}

static PAGES: Mutex<Pages> = Mutex::new(Pages {
    refused: BTreeSet::new(),
    last: Vec::new(),
});

fn pages() -> std::sync::MutexGuard<'static, Pages> {
    PAGES.lock().unwrap_or_else(|e| e.into_inner())
}

impl Pages {
    fn just(&mut self, label: &str, now: Instant) -> bool {
        self.last
            .retain(|(_, at)| now.saturating_duration_since(*at) < PAUSE);
        self.last.iter().any(|(l, _)| l == label)
    }

    fn done(&mut self, label: &str, now: Instant) {
        self.last.retain(|(l, _)| l != label);
        self.last.push((label.to_string(), now));
    }
}

/// Do what is to be done about `link`. Main thread, not from inside a WebKit
/// callout.
fn follow(app: &AppHandle, link: Link) {
    let Some(scheme) = app_scheme(&link.url) else {
        return;
    };
    let found = incoming::app_for(&scheme);
    let always = allowed(app, &link, &scheme);
    let step = {
        let mut p = pages();
        let now = Instant::now();
        let known = Known {
            app: found.is_some(),
            always,
            refused: p.refused.contains(&link.label) || asking(&link.label),
            just: p.just(&link.label, now),
        };
        let step = step(&link, &scheme, known);
        if matches!(step, Step::NoApp | Step::Open) {
            p.done(&link.label, now);
        }
        step
    };
    crate::dbg_log!("link to another app ({scheme}:): {step:?}");
    match (step, found) {
        (Step::NoApp, _) => tabs::notice(app, &no_app(&scheme)),
        (Step::Open, Some((id, _))) => open(&link.url, &id),
        (Step::Ask, Some((id, name))) => ask(app, link, scheme, id, name),
        _ => {}
    }
}

/// The owner's answer to a question.
fn answered(app: &AppHandle, link: &Link, scheme: &str, id: &str, yes: bool, always: bool) {
    if !yes {
        if !link.label.is_empty() {
            pages().refused.insert(link.label.clone());
        }
        return;
    }
    if always && can_remember(link) {
        set_allowed(app, &link.host, scheme, true, link.private);
    }
    pages().done(&link.label, Instant::now());
    open(&link.url, id);
}

/// The owner took tab or pop-up `label` elsewhere, or closed it.
pub fn left(label: &str) {
    pages().refused.remove(label);
    put_away(label);
}

pub fn init(app: &AppHandle) {
    let h = app.clone();
    on_link(Box::new(move |link| {
        tabs::defer_main(&h, move |app| follow(app, link));
    }));
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::sync::OnceLock;

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
    use objc2::{class, msg_send, sel};
    use objc2_foundation::{ns_string, NSString};
    use objc2_web_kit::{WKNavigationAction, WKNavigationType, WKWebView};
    use tauri::{AppHandle, Manager};

    use super::Link;
    use crate::native;

    type OnLink = Box<dyn Fn(Link)>;

    thread_local! {
        static ON_LINK: RefCell<Option<OnLink>> = const { RefCell::new(None) };
        /// The questions on screen: whose, the alert, its window.
        static ASKING: RefCell<Vec<Question>> = const { RefCell::new(Vec::new()) };
    }

    type Question = (String, Retained<AnyObject>, Retained<AnyObject>);

    pub fn on_link(f: OnLink) {
        ON_LINK.with(|h| *h.borrow_mut() = Some(f));
    }

    /// From the policy callout of every load, and for every window a page
    /// opens: is it to another app? Then it is taken care of, or dropped, and
    /// isn't WebKit's to load.
    ///
    /// # Safety
    /// `view` / `action` are the live objects of the callout.
    pub unsafe fn takes(view: &WKWebView, action: &WKNavigationAction) -> bool {
        let Some(url) = action.request().URL().and_then(|u| u.absoluteString()) else {
            return false;
        };
        let url = url.to_string();
        // (Nearly always: no parsing.)
        if url.starts_with("https:") || url.starts_with("http:") {
            return false;
        }
        if super::app_scheme(&url).is_none() || crate::agent::mac::is_agent_view(view) {
            return false;
        }
        let Some(label) = native::view_label(view) else {
            return false;
        };
        let source: *mut AnyObject = msg_send![action, sourceFrame];
        let origin: Option<Retained<AnyObject>> =
            source.as_ref().and_then(|f| msg_send![f, securityOrigin]);
        let text = |s: Option<Retained<NSString>>| s.map(|s| s.to_string()).unwrap_or_default();
        let (protocol, host) = origin.map_or_else(Default::default, |o| {
            (text(msg_send![&*o, protocol]), text(msg_send![&*o, host]))
        });
        let web = matches!(protocol.as_str(), "http" | "https");
        let user = native::user_initiated(action);
        let link = Link {
            label,
            url,
            host: if web { host } else { String::new() },
            secure: protocol == "https",
            user,
            clicked: user && action.navigationType() == WKNavigationType::LinkActivated,
            private: native::is_private_view(view),
        };
        ON_LINK.with(|h| {
            if let Some(h) = h.borrow().as_ref() {
                h(link);
            }
        });
        true
    }

    type CreateImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut WKWebView,
        *mut AnyObject,
        *mut WKNavigationAction,
        *mut AnyObject,
    ) -> *mut AnyObject;
    static WRY_CREATE: OnceLock<CreateImp> = OnceLock::new();

    /// `window.open("zoommtg:…")`: wry doesn't say whose doing it was.
    unsafe extern "C-unwind" fn create(
        this: *mut AnyObject,
        sel: Sel,
        view: *mut WKWebView,
        config: *mut AnyObject,
        action: *mut WKNavigationAction,
        features: *mut AnyObject,
    ) -> *mut AnyObject {
        if let (Some(v), Some(a)) = (view.as_ref(), action.as_ref()) {
            if takes(v, a) {
                return std::ptr::null_mut();
            }
        }
        match WRY_CREATE.get() {
            Some(wry) => wry(this, sel, view, config, action, features),
            None => std::ptr::null_mut(),
        }
    }

    /// Go in front of the method of wry's UI delegate that opens windows.
    ///
    /// # Safety
    /// `ui_class` is a live UI delegate's; called once.
    pub unsafe fn install(ui_class: *mut AnyClass) {
        let sel = sel!(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:);
        if let Some(m) = ui_class.as_ref().and_then(|c| c.instance_method(sel)) {
            let ours = std::mem::transmute::<CreateImp, Imp>(create as CreateImp);
            let wry = m.set_implementation(ours);
            let _ = WRY_CREATE.set(std::mem::transmute::<Imp, CreateImp>(wry));
        }
    }

    pub fn asking(label: &str) -> bool {
        ASKING.with(|a| a.borrow().iter().any(|(l, ..)| l == label))
    }

    /// Neither button: not the owner's answer.
    const PUT_AWAY: isize = -1001;

    pub fn put_away(label: &str) {
        let gone: Vec<Question> = ASKING.with(|a| {
            let a = a.borrow();
            a.iter().filter(|(l, ..)| l == label).cloned().collect()
        });
        for (_, alert, window) in gone {
            unsafe {
                let sheet: Retained<AnyObject> = msg_send![&*alert, window];
                let _: () = msg_send![&*window, endSheet: &*sheet, returnCode: PUT_AWAY];
            }
        }
    }

    /// The window to ask in: the page's, if it is on screen. (For an address
    /// of the owner's: the window in front.)
    fn window_of(app: &AppHandle, label: &str) -> Option<Retained<AnyObject>> {
        if label.is_empty() {
            let window = app.get_window(&crate::tabs::focused_win(app))?;
            let ns = window.ns_window().ok()?.cast::<AnyObject>();
            // SAFETY: the live window of a window we were just given.
            return unsafe { Retained::retain(ns) };
        }
        let view = native::view_for(label)?;
        unsafe {
            let hidden: bool = msg_send![&*view, isHiddenOrHasHiddenAncestor];
            let window: Option<Retained<AnyObject>> = msg_send![&*view, window];
            window.filter(|_| !hidden)
        }
    }

    pub fn ask(app: &AppHandle, link: Link, scheme: String, id: String, name: String) {
        let Some(window) = window_of(app, &link.label) else {
            return; // a page in the background may not ask
        };
        let (title, text) = super::wording(&name, &link.host, &link.url);
        unsafe {
            let alert: Retained<AnyObject> = msg_send![class!(NSAlert), new];
            let _: () = msg_send![&*alert, setMessageText: &*NSString::from_str(&title)];
            let _: () = msg_send![&*alert, setInformativeText: &*NSString::from_str(&text)];
            let open: Retained<AnyObject> =
                msg_send![&*alert, addButtonWithTitle: ns_string!("Open")];
            crate::http_auth::not_at_once_in(open, &alert, &window);
            let _: *mut AnyObject = msg_send![&*alert, addButtonWithTitle: ns_string!("Cancel")];
            let check: Option<Retained<AnyObject>> = if super::can_remember(&link) {
                let _: () = msg_send![&*alert, setShowsSuppressionButton: true];
                let title = format!("Always allow this for {}", link.host);
                let check: Option<Retained<AnyObject>> = msg_send![&*alert, suppressionButton];
                if let Some(check) = &check {
                    let _: () = msg_send![&**check, setTitle: &*NSString::from_str(&title)];
                }
                check
            } else {
                None
            };
            let label = link.label.clone();
            let question = (label.clone(), alert.clone(), window.clone());
            ASKING.with(|a| a.borrow_mut().push(question));
            let app = app.clone();
            let pending = Cell::new(Some((link, scheme, id)));
            let on_end = RcBlock::new(move |response: isize| {
                ASKING.with(|a| a.borrow_mut().retain(|(l, ..)| *l != label));
                let always = check.as_ref().is_some_and(|c| {
                    let state: isize = msg_send![&**c, state];
                    state == 1 // NSControlStateValueOn
                });
                let answer = matches!(response, 1000 | 1001).then_some(response == 1000);
                if let (Some(yes), Some((link, scheme, id))) = (answer, pending.take()) {
                    super::answered(&app, &link, &scheme, &id, yes, always);
                }
            });
            let _: () = msg_send![
                &*alert,
                beginSheetModalForWindow: &*window,
                completionHandler: &*on_end
            ];
        }
    }

    /// Open `url` in the app `id` (the one the question named).
    pub fn open(url: &str, id: &str) {
        unsafe {
            let ws: Retained<AnyObject> = msg_send![class!(NSWorkspace), sharedWorkspace];
            let url: Option<Retained<AnyObject>> =
                msg_send![class!(NSURL), URLWithString: &*NSString::from_str(url)];
            let Some(url) = url else { return };
            let id = NSString::from_str(id);
            let app: Option<Retained<AnyObject>> =
                msg_send![&*ws, URLForApplicationWithBundleIdentifier: &*id];
            let Some(app) = app else {
                let _: bool = msg_send![&*ws, openURL: &*url];
                return;
            };
            let urls: Retained<AnyObject> = msg_send![class!(NSArray), arrayWithObject: &*url];
            let how: Retained<AnyObject> =
                msg_send![class!(NSWorkspaceOpenConfiguration), configuration];
            let none: Option<&block2::Block<dyn Fn(*mut AnyObject, *mut AnyObject)>> = None;
            let _: () = msg_send![
                &*ws,
                openURLs: &*urls,
                withApplicationAtURL: &*app,
                configuration: &*how,
                completionHandler: none
            ];
        }
    }
}

#[cfg(target_os = "macos")]
use imp::{ask, asking, open, put_away};
#[cfg(target_os = "macos")]
pub use imp::{install, on_link, takes};

#[cfg(windows)]
use crate::win::links::{asking, on_link, put_away};

#[cfg(windows)]
fn ask(app: &AppHandle, link: Link, scheme: String, id: String, name: String) {
    let always = can_remember(&link).then(|| format!("Always allow this for {}", link.host));
    let question = wording(&name, &link.host, &link.url);
    let (h, label) = (app.clone(), link.label.clone());
    crate::win::links::ask(app, &label, question, always, move |yes, always| {
        answered(&h, &link, &scheme, &id, yes, always)
    });
}

#[cfg(windows)]
fn open(url: &str, _id: &str) {
    if app_scheme(url).is_some() {
        crate::win::links::open(url);
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn on_link(_f: Box<dyn Fn(Link)>) {}
#[cfg(not(any(target_os = "macos", windows)))]
fn asking(_label: &str) -> bool {
    false
}
#[cfg(not(any(target_os = "macos", windows)))]
fn put_away(_label: &str) {}
#[cfg(not(any(target_os = "macos", windows)))]
fn ask(_app: &AppHandle, _link: Link, _scheme: String, _id: String, _name: String) {}
#[cfg(not(any(target_os = "macos", windows)))]
fn open(_url: &str, _id: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_other_apps_schemes_leave_the_browser() {
        for (url, scheme) in [
            ("mailto:a@b.example", "mailto"),
            ("tel:+49 30 1234", "tel"),
            ("ZoomMtg://zoom.us/join?confno=1", "zoommtg"),
            ("msteams:/l/meetup-join/1", "msteams"),
            ("itms-apps://apps.apple.com/app/id1", "itms-apps"),
        ] {
            assert_eq!(app_scheme(url).as_deref(), Some(scheme), "{url}");
        }
        for url in [
            "https://a.example/",
            "HTTP://a.example/",
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "data:text/html,x",
            "file:///etc/passwd",
            "vbscript:x",
            "blob:https://a.example/1",
            "about:blank",
            "smb://server/share",
            "tauri://localhost/settings.html",
            "ipc://localhost/navigate",
            "foxlite-page://error/again",
            "/just/a/path",
            "",
        ] {
            assert_eq!(app_scheme(url), None, "{url}");
        }
    }

    #[test]
    fn asks_once_and_only_after_the_owners_click() {
        let link = Link {
            label: "tab-1".into(),
            url: "zoommtg://zoom.us/join".into(),
            host: "zoom.us".into(),
            secure: true,
            user: true,
            clicked: true,
            private: false,
        };
        let known = Known {
            app: true,
            ..Known::default()
        };
        let zoom = |link: &Link, known: Known| step(link, "zoommtg", known);
        assert_eq!(zoom(&link, known), Step::Ask);
        let by_itself = Link {
            user: false,
            clicked: false,
            ..link.clone()
        };
        let always = Known {
            always: true,
            ..known
        };
        for known in [known, always, Known::default()] {
            assert_eq!(zoom(&by_itself, known), Step::Quiet, "{known:?}");
            assert_eq!(step(&by_itself, "mailto", known), Step::Quiet, "{known:?}");
        }
        assert_eq!(zoom(&link, always), Step::Open);
        assert_eq!(zoom(&link, Known::default()), Step::NoApp);
        // After a no, or while the question is there: nothing.
        let refused = Known {
            refused: true,
            ..known
        };
        assert_eq!(zoom(&link, refused), Step::Quiet);
        assert_eq!(step(&link, "mailto", refused), Step::Quiet);
        // One mail window a click, and none for what a script makes of it.
        assert_eq!(step(&link, "mailto", known), Step::Open);
        let by_script = Link {
            clicked: false,
            ..link.clone()
        };
        assert_eq!(step(&by_script, "mailto", known), Step::Ask);
        let just = Known {
            just: true,
            ..always
        };
        assert_eq!(step(&link, "mailto", just), Step::Quiet);
        assert_eq!(zoom(&link, just), Step::Quiet);
    }

    #[test]
    fn a_page_waits_between_two_windows() {
        let (mut p, t0) = (Pages::default(), Instant::now());
        assert!(!p.just("tab-1", t0));
        p.done("tab-1", t0);
        assert!(p.just("tab-1", t0 + Duration::from_millis(500)));
        assert!(!p.just("tab-2", t0));
        assert!(!p.just("tab-1", t0 + PAUSE));
    }

    #[test]
    fn only_a_secure_site_is_always_allowed() {
        let link = |host: &str, secure| Link {
            host: host.into(),
            secure,
            ..Link::default()
        };
        assert!(can_remember(&link("zoom.us", true)));
        assert!(!can_remember(&link("zoom.us", false)));
        assert!(!can_remember(&link("", true)));
    }

    #[test]
    fn what_someone_types_is_a_search_unless_it_is_an_address() {
        for input in ["mailto:a@b.example", " zoommtg://zoom.us/join ", "tel:110"] {
            assert!(typed_scheme(input).is_some(), "{input}");
        }
        for input in ["note: buy milk", "example.com", "what is mailto:", "1.5"] {
            assert_eq!(typed_scheme(input), None, "{input}");
        }
    }

    /// (Not called in tests: it opens apps.)
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_takes_what_open_gives_it() {
        use objc2::runtime::AnyObject;
        use objc2::{class, sel};
        type Done<'a> = Option<&'a block2::Block<dyn Fn(*mut AnyObject, *mut AnyObject)>>;
        let ws = class!(NSWorkspace);
        let open = sel!(openURLs:withApplicationAtURL:configuration:completionHandler:);
        type Args<'a> = (&'a AnyObject, &'a AnyObject, &'a AnyObject, Done<'a>);
        ws.verify_sel::<Args, ()>(open).unwrap();
        let find = sel!(URLForApplicationWithBundleIdentifier:);
        ws.verify_sel::<(&AnyObject,), *mut AnyObject>(find)
            .unwrap();
        // Every Mac has something for mail; nobody has this.
        assert!(incoming::app_for("mailto").is_some());
        assert!(incoming::app_for("foxlite-nobody").is_none());
    }

    #[test]
    fn the_question_names_the_app_the_site_and_the_link() {
        let (title, text) = wording("FaceTime", "shop.example", "tel:+1900123");
        assert_eq!(title, "Open this link in FaceTime?");
        assert_eq!(text, "shop.example wants to open tel:+1900123");
        let (_, text) = wording("Zoom", "", &format!("zoommtg:{}", "x".repeat(500)));
        assert!(text.starts_with("It leads to zoommtg:xx") && text.chars().count() < 100);
    }
}
