//! Native hooks on the platform webview. On macOS we reach the `WKWebView`
//! behind each Tauri webview to do things Tauri's portable API can't:
//!
//!   - observe `URL` / `canGoBack` / `canGoForward` via KVO, so the address bar
//!     tracks single-page-app navigations with **zero polling** (no timer runs
//!     JS in the page; the only JS we ever eval is a one-shot favicon lookup
//!     after a page finishes loading);
//!   - read the exact WebContent process id backing a webview
//!     (`_webProcessIdentifier`) so the memory saver knows which tabs share a
//!     process, and terminate that process through WebKit itself
//!     (`_killWebContentProcessAndResetState`) instead of a raw `kill(2)`;
//!   - read a process's physical memory footprint (per-tab memory readout);
//!   - install a compiled `WKContentRuleList` (ad/tracker blocker) — the single
//!     biggest lever for page RAM and load speed;
//!   - drive back/forward/stop natively;
//!   - read the OS "reduce transparency" accessibility preference.
//!
//! Every function is a no-op / `None` on other platforms so the rest of the app
//! stays portable; callers fall back to the JS-based behaviour there.

/// Snapshot of navigation state read from the native webview.
#[derive(Clone, Default)]
pub struct NavState {
    /// The address to show: the page's, or where the owner is going. Where
    /// a page is sending the tab by itself only counts once it is there —
    /// until then the old page is on screen and could pass for the new one.
    pub url: String,
    /// The address of the page on screen.
    pub page: String,
    /// The address `page` had until now, when it just changed ("": none).
    pub page_before: Option<String>,
    pub can_back: bool,
    pub can_forward: bool,
    /// Something is on its way (`isLoading`): from the start of a load,
    /// before the site answers, to its end, however it ends.
    pub loading: bool,
    /// Load progress 0…1 (`estimatedProgress`).
    pub progress: f64,
    /// Every resource of the page came over a secure connection
    /// (`hasOnlySecureContent`).
    pub secure_content: bool,
    /// The page is playing sound (`_isPlayingAudio`).
    pub audible: bool,
    /// The page on screen is Foxlite's own about an address that failed
    /// (`error_page`).
    pub failed: bool,
}

pub type NavHandler = Box<dyn Fn(NavState) + Send + 'static>;

/// Keyboard events the app-wide key monitor reports (see `install_key_monitor`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAction {
    /// ⌃⇥ (+1) / ⌃⇧⇥ (−1) — or whatever "Show Next / Previous Tab" are
    /// bound to (`set_switcher_keys`).
    Cycle(isize),
    /// Escape.
    Escape,
    /// The Control key — the switcher keys' modifier — was released (any
    /// flags change that leaves it up).
    ControlReleased,
}

/// Returns whether the event was consumed (then it reaches neither the menu
/// nor the focused webview). Always called on the main thread.
pub type KeyHandler = Box<dyn Fn(KeyAction) -> bool + 'static>;

/// One-shot shortcut recording: (virtual key code, ⇧⌃⌥⌘ modifier bits) of
/// the next key-down (see `set_key_capture`).
pub type KeyCapture = Box<dyn FnOnce(u16, usize)>;

/// `open_link` callback: (tab webview label, URL, open in front?).
pub type OpenLinkHandler = Box<dyn Fn(&str, String, bool)>;

/// Where a starting download should go (see `DownloadHooks::destination`).
pub enum DownloadDest {
    /// Save here.
    Save(std::path::PathBuf),
    /// Ask the user (save panel), starting at this suggestion.
    Ask(std::path::PathBuf),
}

/// `destination` callback: (id, URL, suggested file name) → where it goes.
pub type DownloadDestination = Box<dyn Fn(u64, &str, &str) -> DownloadDest>;
/// Result of the "Edit Bookmark" sheet: Some((name, address)) on Save.
pub type EditBookmarkDone = Box<dyn FnOnce(Option<(String, String)>)>;
/// Find results: (tab label, matches, current index or -1).
pub type FindHook = Box<dyn Fn(&str, usize, isize)>;

/// The data store a web view uses — with whose logins a download runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct StoreKind {
    /// Temporary: a private tab, or its pop-up.
    pub private: bool,
    /// A profile's store; `None` = the default (or a private) one.
    pub id: Option<crate::profiles::StoreId>,
}

impl StoreKind {
    /// Which of the open `views` a download that started with this store can
    /// be retried in: one with the same store, or — for the default one — a
    /// private one, which has no logins at all. Never one with another
    /// profile's.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn retry_in(self, views: &[StoreKind]) -> Option<usize> {
        let same = views.iter().position(|v| *v == self);
        if self != StoreKind::default() {
            return same;
        }
        same.or_else(|| views.iter().position(|v| v.private))
    }
}

/// Callbacks of the download manager (main thread).
pub struct DownloadHooks {
    /// A download starts: (id, URL, suggested file name) → where it goes.
    pub destination: DownloadDestination,
    /// The owner chose this path in the save panel: where to write until
    /// it is complete (`downloads::place`).
    pub place: Box<dyn Fn(u64, std::path::PathBuf) -> std::path::PathBuf>,
    /// Bytes are on their way to `path`: (id, URL, path, the store of the
    /// tab or pop-up it started in — a private one's is kept off disk).
    pub started: Box<dyn Fn(u64, String, String, StoreKind)>,
    /// Finished writing (id).
    pub finished: Box<dyn Fn(u64)>,
    /// Failed or cancelled (id, can be resumed).
    pub failed: Box<dyn Fn(u64, bool)>,
    /// A retried download is running again (id).
    pub resumed: Box<dyn Fn(u64)>,
}

/// What a page asks to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    Camera,
    Microphone,
    CameraAndMicrophone,
    Location,
}

impl Permission {
    /// "your camera" etc., for the prompt.
    pub fn describe(self) -> &'static str {
        match self {
            Permission::Camera => "your camera",
            Permission::Microphone => "your microphone",
            Permission::CameraAndMicrophone => "your camera and microphone",
            Permission::Location => "your location",
        }
    }
}

/// `permission` callback: (tab or pop-up label, site host, what, private
/// view) → the saved decision, if any (`None` = ask).
pub type PermissionLookup = Box<dyn Fn(&str, &str, Permission, bool) -> Option<bool>>;
/// `remember_permission` callback: (tab or pop-up label, site host, what,
/// allowed, private view).
pub type PermissionRemember = Box<dyn Fn(&str, &str, Permission, bool, bool)>;

/// What the page-level WebKit hooks call back into (see
/// `install_page_hooks`). Both run on the main thread, inside a WebKit
/// delegate callout — so they must defer any real work to a later turn.
#[cfg_attr(windows, allow(dead_code))]
pub struct PageHooks {
    /// A link in the tab webview `label` was ⌘- or middle-clicked: open the
    /// URL in a new tab — in front when the flag is set (⇧⌘-click), else
    /// in the background.
    pub open_link: OpenLinkHandler,
    /// A script-opened window (pop-up) called `window.close()`; the argument
    /// is the address of the NSWindow showing it.
    pub close_window: Box<dyn Fn(usize)>,
    /// A page asks for camera / microphone / location: the saved decision.
    pub permission: PermissionLookup,
    /// The user answered a permission prompt with "remember" ticked.
    pub remember_permission: PermissionRemember,
    /// A tab's page agreed to close (after its `beforeunload` check): close
    /// the tab (label).
    pub close_tab: Box<dyn Fn(&str)>,
    /// The user chose "Stay on Page" — the tab (label) stays open.
    pub close_cancelled: Box<dyn Fn(&str)>,
    /// Context menu: open a link in a new window (`false`) or in a private
    /// tab (`true`) — (tab label, URL, private).
    pub open_link_elsewhere: OpenLinkHandler,
    /// A background tab (label) asks "Leave this page?": bring it forward
    /// so the question is about the page the user sees.
    pub reveal_tab: Box<dyn Fn(&str)>,
    /// Context menu "Open Link in Split View": (tab label, URL).
    pub open_link_split: LinkHandler,
    /// Context menu "Search with …": what the owner's search engine is
    /// called,
    pub search_engine: Box<dyn Fn() -> &'static str>,
    /// and a search for the selected text: (tab label, text).
    pub search: LinkHandler,
    /// The web view of a sleeping tab (label) is there: give it the page it
    /// slept with (`tabs::tab_wakes`).
    pub tab_wakes: Box<dyn Fn(&str)>,
    /// A tab or pop-up (label) was opened for a file only and shows
    /// nothing; the file is on its way.
    pub empty_page: Box<dyn Fn(&str)>,
}

/// A link for tab (label): (label, URL).
pub type LinkHandler = Box<dyn Fn(&str, String)>;

/// State of the ad/tracker blocker rule list.
#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub enum BlockerStatus {
    /// Compiled and attachable.
    Ready,
    /// Still compiling (first launch / list changed).
    Compiling,
    /// WebKit rejected the rule list.
    Failed,
    /// No content-blocker support on this platform.
    #[allow(dead_code)]
    Unsupported,
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::collections::{HashMap, HashSet};
    use std::ffi::c_void;
    use std::ptr::null_mut;
    use std::rc::Rc;
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    use block2::{Block, RcBlock};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, NSObject, Sel};
    use objc2::{
        class, define_class, msg_send, sel, AllocAnyThread, DefinedClass, MainThreadMarker,
    };
    use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSView};
    use objc2_foundation::{
        ns_string, NSDictionary, NSError, NSKeyValueChangeKey, NSKeyValueObservingOptions,
        NSObjectNSKeyValueObserverRegistration, NSObjectProtocol, NSPoint, NSRect, NSSize,
        NSString, NSUUID,
    };
    use objc2_web_kit::{
        WKContentRuleList, WKContentRuleListStore, WKNavigationAction, WKNavigationType, WKWebView,
    };
    use tauri::{AppHandle, Webview};

    use super::{
        BlockerStatus, DownloadDest, DownloadHooks, KeyAction, KeyCapture, KeyHandler, NavHandler,
        NavState, PageHooks, Permission, StoreKind,
    };
    use crate::blocklist::RuleSet;

    // ---- helpers ------------------------------------------------------------

    /// Run `f` with the WKWebView behind `webview`. Tauri dispatches to the
    /// main thread; when we're already on it (all our callers are) this runs
    /// synchronously, so out-params filled by `f` are readable afterwards.
    ///
    /// tauri-runtime-wry (2.11) hands the web view, its content controller
    /// and its NSWindow over as `Retained::into_raw` pointers — +1 each — and
    /// `PlatformWebview` has no `Drop`, so every call leaked three retains and
    /// a closed window or web view could never be freed. Each is taken back
    /// here (`Retained::from_raw`) and released when the call ends.
    /// (`with_webview_hands_over_retains` re-checks the version on upgrade.)
    pub(crate) fn with_view<F: FnOnce(&WKWebView) + Send + 'static>(webview: &Webview, f: F) {
        let _ = webview.with_webview(move |pw| {
            // SAFETY: each pointer is a +1 reference the runtime gave up
            // ownership of for us (see above); we own it until it drops here.
            let view = unsafe { Retained::from_raw(pw.inner() as *mut WKWebView) };
            let _controller = unsafe { Retained::from_raw(pw.controller() as *mut AnyObject) };
            let _window = unsafe { Retained::from_raw(pw.ns_window() as *mut AnyObject) };
            if let Some(view) = view {
                // On the main thread, live for the call.
                f(&view);
            }
        });
    }

    fn text(url: Option<Retained<objc2_foundation::NSURL>>) -> String {
        url.and_then(|u| u.absoluteString())
            .map(|s| s.to_string())
            .unwrap_or_default()
    }

    /// (the address WebKit gives the view — while something loads, that
    /// one's —, the address of the page on screen).
    pub(crate) fn addresses(view: &WKWebView) -> (String, String) {
        let mut url = text(unsafe { view.URL() });
        if url == crate::native_page::WAKE {
            url.clear(); // a tab waking up: no address yet
        }
        let page = if shows_interstitial(view) || shows_error_page(view) {
            // It stands for a site's address: its history entry has that.
            current_item(view).unwrap_or_else(|| url.clone())
        } else {
            committed(view).unwrap_or_else(|| url.clone())
        };
        (url, page)
    }

    /// The address of `view`'s history entry.
    pub(crate) fn current_item(view: &WKWebView) -> Option<String> {
        unsafe {
            let list: Retained<AnyObject> = msg_send![view, backForwardList];
            let item: Option<Retained<AnyObject>> = msg_send![&*list, currentItem];
            item.map(|i| text(msg_send![&*i, URL]))
        }
    }

    pub(crate) fn committed(view: &WKWebView) -> Option<String> {
        view.respondsToSelector(sel!(_committedURL))
            .then(|| text(unsafe { msg_send![view, _committedURL] }))
    }

    /// Is HTTPS-first's page what `view` has on screen?
    pub(crate) fn shows_interstitial(view: &WKWebView) -> bool {
        committed(view).is_some_and(|c| c == crate::https_first::OWN_PAGE)
    }

    /// Is it the page about an address that failed?
    pub(crate) fn shows_error_page(view: &WKWebView) -> bool {
        committed(view).is_some_and(|c| c == crate::error_page::PAGE)
    }

    /// The same for a tab or pop-up.
    pub fn error_page_in(label: &str) -> bool {
        view_for(label).is_some_and(|v| shows_error_page(&v))
    }

    /// The address of the page `webview` shows, from any thread. Instead of
    /// `Webview::url`, which panics while WebKit has none to give (a page
    /// that rewrites itself while another one loads does that).
    pub fn page_url(webview: &Webview) -> Option<url::Url> {
        let (tx, rx) = std::sync::mpsc::channel();
        with_view(webview, move |v| {
            let _ = tx.send(addresses(v).1);
        });
        // (An error: the web view is gone, and `tx` with it.)
        url::Url::parse(&rx.recv().ok()?).ok()
    }

    fn read_nav(ivars: &Ivars) -> NavState {
        let view = &*ivars.view;
        let (url, page) = addresses(view);
        let loading = unsafe { view.isLoading() };
        // (Agents wait for their clicks to go somewhere: as WebKit says.)
        let show = if crate::agent::mac::is_agent_view(view) {
            url.clone()
        } else {
            let show = address_to_show(&ivars.label, &url, &page);
            ivars.last.borrow_mut().going(show, &page, loading)
        };
        let held = show == page && url != page;
        let (page_before, secure_content) = {
            let mut last = ivars.last.borrow_mut();
            if !held {
                last.secure = unsafe { view.hasOnlySecureContent() };
            }
            let before =
                (last.page != page).then(|| std::mem::replace(&mut last.page, page.clone()));
            (before, last.secure)
        };
        unsafe {
            let audible =
                view.respondsToSelector(sel!(_isPlayingAudio)) && msg_send![view, _isPlayingAudio];
            NavState {
                url: show,
                page,
                page_before,
                can_back: view.canGoBack(),
                can_forward: view.canGoForward(),
                loading,
                progress: view.estimatedProgress(),
                secure_content,
                audible,
                failed: shows_error_page(view),
            }
        }
    }

    // ---- who started a load --------------------------------------------------

    /// The latest main-frame load of a tab.
    #[derive(Clone)]
    struct Start {
        /// Where to.
        to: String,
        /// A page started it: a link, a form, a script.
        by_page: bool,
        /// The owner did: the address bar, Reload — or a click or a key in
        /// the page.
        user: bool,
        /// It brings back a page the tab was on (`comes_back`): no visit.
        again: bool,
    }

    /// A load Foxlite is about to start itself.
    struct Announced {
        label: String,
        start: Start,
        at: Instant,
    }

    /// The policy callout follows within milliseconds; a load that never
    /// happened (Back within a page) must not vouch for a later one.
    const ANNOUNCED: Duration = Duration::from_secs(3);

    static OWNER_GOES: std::sync::Mutex<Vec<Announced>> = std::sync::Mutex::new(Vec::new());

    thread_local! {
        static STARTS: RefCell<HashMap<String, Start>> = RefCell::new(HashMap::new());
        /// Tabs whose next page the owner asked for.
        static OWNERS: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    }

    /// Call right before a load that is the owner's doing: the address bar,
    /// a bookmark. WebKit doesn't tell those from a script's; without this
    /// the new address just shows later (`NavState::url`).
    pub fn owner_goes(label: &str, to: &str) {
        announce(
            label,
            Start {
                to: to.to_string(),
                by_page: false,
                user: true,
                again: false,
            },
        );
    }

    /// Call right before a load the owner asked for with a page's link: the
    /// page chose the address, so it shows only once its page is there.
    pub fn owner_follows(label: &str, to: &str) {
        announce(
            label,
            Start {
                to: to.to_string(),
                by_page: true,
                user: true,
                again: false,
            },
        );
    }

    /// The same for a tab that was asleep or closed and goes back to the
    /// page it was on: the owner was there before, so it is no new visit.
    pub fn comes_back(label: &str, to: &str) {
        announce(
            label,
            Start {
                to: to.to_string(),
                by_page: false,
                user: true,
                again: true,
            },
        );
    }

    /// The same for Reload.
    fn owner_reloads(webview: &Webview) {
        let label = webview.label().to_string();
        with_view(webview, move |v| owner_goes(&label, &addresses(v).1));
    }

    /// The owner's Reload of a tab or pop-up.
    pub fn reload(webview: &Webview) {
        let retried = view_for(webview.label()).is_some_and(|v| retry_in(&v, webview.label()));
        if !retried {
            owner_reloads(webview);
            let _ = webview.reload();
        }
    }

    /// Reload `view` if it shows a page of Foxlite's about an address that
    /// failed. WebKit's own Reload changes to the site's process there and
    /// leaves that page behind in the back list as one more entry.
    pub(crate) fn retry_in(view: &WKWebView, label: &str) -> bool {
        if !(shows_error_page(view) || shows_interstitial(view)) {
            return false;
        }
        unsafe {
            let list: Retained<AnyObject> = msg_send![view, backForwardList];
            let item: Option<Retained<AnyObject>> = msg_send![&*list, currentItem];
            let Some(item) = item else {
                return false;
            };
            owner_goes(label, &text(msg_send![&*item, URL]));
            let _: *mut AnyObject = msg_send![view, goToBackForwardListItem: &*item];
        }
        true
    }

    /// The same for Back and Forward (`which` item of the view's list).
    unsafe fn owner_goes_to_item(label: &str, view: &WKWebView, which: Sel) {
        let list: Retained<AnyObject> = msg_send![view, backForwardList];
        let item: Option<Retained<AnyObject>> = msg_send![&*list, performSelector: which];
        if let Some(item) = item {
            owner_goes(label, &text(msg_send![&*item, URL]));
        }
    }

    fn announce(label: &str, start: Start) {
        let mut goes = OWNER_GOES.lock().unwrap_or_else(|e| e.into_inner());
        goes.retain(|a| a.label != label);
        goes.push(Announced {
            label: label.to_string(),
            start,
            at: Instant::now(),
        });
    }

    /// The next load of `label` is its latest again, at another address
    /// (HTTPS-first): whoever started that.
    pub(crate) fn repeat_start(label: &str, to: &str) {
        let start = STARTS.with(|s| s.borrow().get(label).cloned());
        let (by_page, user, again) =
            start.map_or((false, true, false), |s| (s.by_page, s.user, s.again));
        announce(
            label,
            Start {
                to: to.to_string(),
                by_page,
                user,
                again,
            },
        );
    }

    /// From the policy callout of every load.
    ///
    /// # Safety
    /// `view` / `action` are the live objects of the callout.
    pub(crate) unsafe fn note_start(view: &WKWebView, action: &WKNavigationAction) {
        let frame: *mut AnyObject = msg_send![action, targetFrame];
        let main: bool = !frame.is_null() && msg_send![frame, isMainFrame];
        // (A server's redirect belongs to the load that got it.)
        if !main || is_redirect(action) {
            return;
        }
        let Some(label) = view_label(view) else {
            return;
        };
        let to = text(action.request().URL());
        // A page's own load may slip in between the announcement and this:
        // only the announced address counts.
        let announced = {
            let mut goes = OWNER_GOES.lock().unwrap_or_else(|e| e.into_inner());
            goes.retain(|a| a.at.elapsed() < ANNOUNCED);
            let i = goes
                .iter()
                .position(|a| a.label == label && a.start.to == to);
            i.map(|i| goes.remove(i).start)
        };
        let start = announced.unwrap_or_else(|| Start {
            to,
            by_page: true,
            user: user_initiated(action),
            again: false,
        });
        // (A new tab's first page: somebody opened the tab.)
        let list: Retained<AnyObject> = msg_send![view, backForwardList];
        let current: *mut AnyObject = msg_send![&*list, currentItem];
        OWNERS.with(|o| {
            if (start.user || current.is_null()) && !start.again {
                o.borrow_mut().insert(label.clone())
            } else {
                o.borrow_mut().remove(&label)
            }
        });
        STARTS.with(|s| s.borrow_mut().insert(label.clone(), start));
        // (WebKit told of the address before this was known.)
        observed_again(&label);
    }

    /// # Safety
    /// `action` is the live object of a policy callout.
    pub(crate) unsafe fn is_redirect(action: &WKNavigationAction) -> bool {
        action.respondsToSelector(sel!(_isRedirect)) && msg_send![action, _isRedirect]
    }

    /// The address to show while the view says `url` and has `page` on
    /// screen. The old page could pass itself off as the new one for as long
    /// as that takes to come, so nothing a page or a server chose shows
    /// before its page does: only what the owner asked for.
    pub(crate) fn address_to_show(label: &str, url: &str, page: &str) -> String {
        if url == page {
            // There: what the owner asked for says nothing about later.
            STARTS.with(|s| {
                let mut s = s.borrow_mut();
                if s.get(label).is_some_and(|start| !start.by_page) {
                    s.remove(label);
                }
            });
            return url.to_string();
        }
        // Nothing on screen yet, or a page of Foxlite's own.
        if page.is_empty() || crate::url_util::is_internal(page) {
            return url.to_string();
        }
        STARTS.with(|s| match s.borrow().get(label) {
            Some(start) if !start.by_page => start.to.clone(),
            _ => page.to_string(),
        })
    }

    /// Did the page start the latest load?
    pub(crate) fn page_started(label: &str) -> bool {
        STARTS.with(|s| s.borrow().get(label).is_some_and(|start| start.by_page))
    }

    /// Was the latest load the owner's doing — the address bar, Reload, a
    /// click — rather than a script's?
    pub(crate) fn owner_started(label: &str) -> bool {
        STARTS.with(|s| s.borrow().get(label).is_none_or(|start| start.user))
    }

    /// A page is there: did the owner ask for it — typed, picked, clicked, or
    /// by Back, Forward, Reload? True once per load.
    pub fn owner_arrived(label: &str) -> bool {
        OWNERS.with(|o| o.borrow_mut().remove(label))
    }

    // ---- KVO navigation observer ------------------------------------------

    struct Ivars {
        label: String,
        view: Retained<WKWebView>,
        handler: NavHandler,
        last: RefCell<Last>,
    }

    #[derive(Default)]
    struct Last {
        page: String,
        secure: bool,
        /// Where the owner is going, while that is what the bar shows.
        to: String,
        /// They were going there, and nothing came of it.
        came_to_nothing: Option<(String, Instant)>,
        /// That failed: Foxlite's page about it is on its way (since when,
        /// and has WebKit begun to load it?).
        failed: Option<(String, Instant, bool)>,
    }

    impl Last {
        /// The bar is to show `show`, with `page` on screen: what it shows.
        fn going(&mut self, show: String, page: &str, loading: bool) -> String {
            // Until it is there, or isn't coming.
            self.failed = self.failed.take().filter(|(_, at, begun)| {
                self.page == page && at.elapsed() < ANNOUNCED && (loading || !begun)
            });
            if let Some((failed, _, begun)) = &mut self.failed {
                *begun |= loading;
                return failed.clone();
            }
            if show != page {
                self.to.clone_from(&show);
            } else if !self.to.is_empty() {
                let to = std::mem::take(&mut self.to);
                self.came_to_nothing = (to != page).then(|| (to, Instant::now()));
            }
            show
        }
    }

    /// The page about `url`, which failed, is on its way into `label`. If the
    /// owner was going there, the bar stays with that address: for the moment
    /// it takes it would go back to the one of the page before.
    pub(crate) fn error_page_comes(label: &str, url: &str) {
        let Some(o) = OBSERVERS.with(|o| o.borrow().get(label).cloned()) else {
            return;
        };
        let theirs = {
            let mut last = o.ivars().last.borrow_mut();
            let to = last.came_to_nothing.take();
            let theirs = to.is_some_and(|(to, at)| to == url && at.elapsed() < ANNOUNCED);
            last.failed = theirs.then(|| (url.to_string(), Instant::now(), false));
            theirs
        };
        if theirs {
            observed_again(label);
        }
    }

    /// KVO key paths we observe: URL + back/forward (address bar, buttons),
    /// loading or not and how far, connection security, sound playing. `_isPlayingAudio`
    /// is WebKit-private (what Safari's tab speaker uses) and only observed
    /// where it exists.
    fn keys(view: &WKWebView) -> Vec<&'static NSString> {
        let mut keys = vec![
            ns_string!("URL"),
            ns_string!("canGoBack"),
            ns_string!("canGoForward"),
            ns_string!("loading"),
            ns_string!("estimatedProgress"),
            ns_string!("hasOnlySecureContent"),
        ];
        if view.respondsToSelector(sel!(_isPlayingAudio)) {
            keys.push(ns_string!("_isPlayingAudio"));
        }
        if view.respondsToSelector(sel!(_committedURL)) {
            keys.push(ns_string!("_committedURL"));
        }
        keys
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "FoxliteNavObserver"]
        #[ivars = Ivars]
        struct NavObserver;

        impl NavObserver {
            #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
            fn observe_value(
                &self,
                _key_path: Option<&NSString>,
                _of_object: Option<&AnyObject>,
                _change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>,
                _context: *mut c_void,
            ) {
                let ivars = self.ivars();
                let nav = read_nav(ivars);
                (ivars.handler)(nav);
            }
        }

        unsafe impl NSObjectProtocol for NavObserver {}
    );

    impl NavObserver {
        fn new(label: String, view: Retained<WKWebView>, handler: NavHandler) -> Retained<Self> {
            let this = Self::alloc().set_ivars(Ivars {
                label,
                view,
                handler,
                last: RefCell::default(),
            });
            let this: Retained<Self> = unsafe { msg_send![super(this), init] };
            unsafe {
                for key in keys(&this.ivars().view) {
                    this.ivars().view.addObserver_forKeyPath_options_context(
                        &this,
                        key,
                        NSKeyValueObservingOptions::New,
                        null_mut(),
                    );
                }
            }
            this
        }
    }

    impl Drop for NavObserver {
        fn drop(&mut self) {
            unsafe {
                for key in keys(&self.ivars().view) {
                    self.ivars().view.removeObserver_forKeyPath(self, key);
                }
            }
        }
    }

    thread_local! {
        // Main-thread registry of live observers keyed by webview label. The
        // observer retains its WKWebView, so it MUST be dropped (`forget`)
        // before the webview is closed or the page's process would linger.
        static OBSERVERS: RefCell<HashMap<String, Retained<NavObserver>>> =
            RefCell::new(HashMap::new());
        /// (category, compiled list) pairs, attached per the user's toggles.
        static RULES: RefCell<Vec<(String, Retained<WKContentRuleList>)>> = const { RefCell::new(Vec::new()) };
        static BLOCKER: Cell<BlockerStatus> = const { Cell::new(BlockerStatus::Compiling) };
        /// The installed NSEvent local monitor (kept alive for the app's lifetime).
        static KEY_MONITOR: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
    }

    pub fn observe_nav(webview: &Webview, handler: NavHandler) {
        let label = webview.label().to_string();
        with_view(webview, move |view| {
            // SAFETY: `view` is a live object; retain it for the observer.
            let Some(retained) = (unsafe { Retained::retain(view as *const _ as *mut WKWebView) })
            else {
                return;
            };
            observe_view(label, retained, handler);
        });
    }

    pub(crate) fn observe_view(label: String, view: Retained<WKWebView>, handler: NavHandler) {
        let observer = NavObserver::new(label.clone(), view, handler);
        OBSERVERS.with(|o| o.borrow_mut().insert(label, observer));
    }

    /// Tell `label`'s handler the state as it is now.
    fn observed_again(label: &str) {
        if let Some(o) = OBSERVERS.with(|o| o.borrow().get(label).cloned()) {
            let nav = read_nav(o.ivars());
            (o.ivars().handler)(nav);
        }
    }

    pub fn forget(label: &str) {
        OBSERVERS.with(|o| o.borrow_mut().remove(label));
        if let Some((container, _)) = DOCKS.with(|d| d.borrow_mut().remove(label)) {
            container.removeFromSuperview();
        }
        // The link it was hovering, and its pop-up registration.
        HOVER.with(|h| h.borrow_mut().remove(label));
        crate::page_world::forget(label);
        crate::native_panel::forget(label);
        crate::http_auth::left(label, true);
        crate::external_links::left(label);
        STARTS.with(|s| s.borrow_mut().remove(label));
        OWNERS.with(|o| o.borrow_mut().remove(label));
        crate::full_screen::forget(label);
        POPUPS.with(|p| p.borrow_mut().retain(|(_, l)| l != label));
        note_way(label, false);
        crate::own_pages::forget(label);
    }

    /// A window is going: its status bubble (one per window content view)
    /// and what `forget` keeps for each of its web views (`labels`).
    pub fn forget_window(window: &tauri::Window, labels: &[String]) {
        for label in labels {
            forget(label);
        }
        let Ok(ns_window) = window.ns_window() else {
            return;
        };
        unsafe {
            let content: *mut AnyObject = msg_send![ns_window as *mut AnyObject, contentView];
            if content.is_null() {
                return;
            }
            if let Some(bubble) = BUBBLES.with(|b| b.borrow_mut().remove(&(content as usize))) {
                let _: () = msg_send![&*bubble, removeFromSuperview];
            }
        }
    }

    /// Download `id` left the list: its resume data goes too.
    pub fn forget_resume_data(id: u64) {
        DL_RESUME.with(|r| r.borrow_mut().remove(&id));
    }

    // ---- docked Web Inspector -----------------------------------------------
    //
    // WebKit docks the inspector inside the *superview* of the view it is told
    // to attach to — by default the WKWebView itself, whose superview is the
    // whole window: a docked inspector then ran the full window height over
    // the tab strip and toolbar, and WebKit moved the page to the window edge.
    // So, like Safari, each tab gets an "attachment view" of its own
    // (`_inspectorAttachmentView`): an invisible `InspectorDock` filling an
    // invisible container that sits exactly on the page's frame. WebKit splits
    // that container between the dock and the inspector; the page follows the
    // dock. Two empty NSViews per tab — no drawing, nothing runs until the
    // inspector is open.

    pub struct DockIvars {
        page: objc2::rc::Weak<WKWebView>,
    }

    define_class!(
        #[unsafe(super(NSView, objc2_app_kit::NSResponder, NSObject))]
        #[thread_kind = objc2::MainThreadOnly]
        #[name = "FoxliteInspectorDock"]
        #[ivars = DockIvars]
        pub struct InspectorDock;

        impl InspectorDock {
            #[unsafe(method(setFrame:))]
            fn set_frame(&self, frame: NSRect) {
                let _: () = unsafe { msg_send![super(self), setFrame: frame] };
                self.page_follows();
            }

            #[unsafe(method(setFrameSize:))]
            fn set_frame_size(&self, size: NSSize) {
                let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
                self.page_follows();
            }

            #[unsafe(method(setFrameOrigin:))]
            fn set_frame_origin(&self, origin: NSPoint) {
                let _: () = unsafe { msg_send![super(self), setFrameOrigin: origin] };
                self.page_follows();
            }

            /// Clicks fall through to the page / inspector.
            #[unsafe(method(hitTest:))]
            fn hit_test(&self, _point: NSPoint) -> *mut NSView {
                null_mut()
            }
        }

        unsafe impl NSObjectProtocol for InspectorDock {}
    );

    impl InspectorDock {
        fn new(mtm: MainThreadMarker, frame: NSRect, page: &WKWebView) -> Option<Retained<Self>> {
            // SAFETY: `page` is a live WKWebView on the main thread.
            let page = unsafe { Retained::retain(page as *const WKWebView as *mut WKWebView) }?;
            let this = mtm.alloc::<Self>().set_ivars(DockIvars {
                page: objc2::rc::Weak::from_retained(&page),
            });
            Some(unsafe { msg_send![super(this), initWithFrame: frame] })
        }

        /// Put the page exactly where the dock is (in the container's
        /// superview — the page's own superview).
        fn page_follows(&self) {
            let Some(page) = self.ivars().page.load() else {
                return;
            };
            unsafe {
                let Some(container) = self.superview() else {
                    return;
                };
                let c: NSRect = msg_send![&*container, frame];
                let d: NSRect = msg_send![self, frame];
                let want = NSRect::new(
                    NSPoint::new(c.origin.x + d.origin.x, c.origin.y + d.origin.y),
                    d.size,
                );
                let now: NSRect = msg_send![&*page, frame];
                if now != want {
                    let _: () = msg_send![&*page, setFrame: want];
                }
            }
        }
    }

    // ---- who may be inspected ------------------------------------------------
    //
    // Never Foxlite's own pages: a script left in Settings through the Web
    // Inspector could read passwords once the owner gives Touch ID there.
    // `decide_policy` switches it off before one loads, `tabs` back on when
    // a site's page is there (`allow_inspector`).

    /// Developers may inspect them in debug builds. (The WebKit tests switch
    /// that off to see what a release does.)
    pub(crate) static INSPECT_OURS: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(cfg!(debug_assertions));

    fn inspect_ours() -> bool {
        INSPECT_OURS.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// "Inspect Element", ⌥⌘I and Safari's Develop menu for `view`, on or
    /// off. Off closes an inspector that is open.
    unsafe fn set_inspectable(view: &WKWebView, on: bool) {
        if !on && view.respondsToSelector(sel!(_inspector)) {
            let inspector: Option<Retained<AnyObject>> = msg_send![view, _inspector];
            if let Some(i) = inspector {
                let _: () = msg_send![&*i, close];
            }
        }
        // (macOS 13.3+)
        if view.respondsToSelector(sel!(setInspectable:)) {
            let _: () = msg_send![view, setInspectable: on];
        }
        let yes: Retained<AnyObject> = msg_send![class!(NSNumber), numberWithBool: on];
        let prefs = view.configuration().preferences();
        let _: () = msg_send![
            &*prefs,
            setValue: &*yes,
            forKey: ns_string!("developerExtrasEnabled")
        ];
    }

    pub(crate) fn is_inspectable(view: &WKWebView) -> bool {
        unsafe {
            let prefs = view.configuration().preferences();
            let on: Option<Retained<AnyObject>> =
                msg_send![&*prefs, valueForKey: ns_string!("developerExtrasEnabled")];
            on.is_some_and(|on| msg_send![&*on, boolValue])
        }
    }

    /// A page is there: may it be inspected? `on`: the owner's setting.
    pub(crate) fn page_inspectable(view: &WKWebView, on: bool) {
        let ours = crate::url_util::is_internal(&addresses(view).1);
        unsafe { set_inspectable(view, on && (!ours || inspect_ours())) };
    }

    pub fn allow_inspector(webview: &Webview, on: bool) {
        with_view(webview, move |v| page_inspectable(v, on));
    }

    pub fn can_inspect(webview: &Webview) -> bool {
        view_for(webview.label()).is_some_and(|v| is_inspectable(&v))
    }

    /// A tab's inspector container and the dock view inside it.
    type Dock = (Retained<NSView>, Retained<InspectorDock>);

    thread_local! {
        /// Tab label → its inspector dock.
        static DOCKS: RefCell<HashMap<String, Dock>> = RefCell::new(HashMap::new());
    }

    /// Give a tab's Web Inspector its own place to dock (see above). Call
    /// once, right after the tab's webview is created.
    pub fn install_inspector_dock(webview: &Webview) {
        let label = webview.label().to_string();
        with_view(webview, move |page| unsafe {
            if !page.respondsToSelector(sel!(_setInspectorAttachmentView:)) {
                return;
            }
            let (Some(mtm), Some(superview)) = (MainThreadMarker::new(), page.superview()) else {
                return;
            };
            let frame: NSRect = msg_send![page, frame];
            let container: Retained<NSView> =
                msg_send![mtm.alloc::<NSView>(), initWithFrame: frame];
            let bounds = NSRect::new(NSPoint::new(0.0, 0.0), frame.size);
            let Some(dock) = InspectorDock::new(mtm, bounds, page) else {
                return;
            };
            // Width + height sizable: the dock fills the container until
            // WebKit carves the inspector out of it.
            let _: () = msg_send![&*dock, setAutoresizingMask: 2usize | 16usize];
            container.addSubview(&dock);
            // Below the page: once the page is shrunk to the dock, the
            // inspector shows beside it and nothing overlaps.
            let _: () = msg_send![
                &*superview,
                addSubview: &*container,
                positioned: -1isize, // NSWindowBelow
                relativeTo: page
            ];
            let _: () = msg_send![page, _setInspectorAttachmentView: &*dock];
            DOCKS.with(|d| d.borrow_mut().insert(label, (container, dock)));
        });
    }

    /// The page's frame was just set (layout): move the inspector container
    /// onto it. With the inspector docked, WebKit then re-splits the space
    /// and the page shrinks to its part.
    pub fn inspector_dock_follow(webview: &Webview) {
        let label = webview.label().to_string();
        with_view(webview, move |page| unsafe {
            let container = DOCKS.with(|d| d.borrow().get(&label).map(|(c, _)| c.clone()));
            if let Some(container) = container {
                let frame: NSRect = msg_send![page, frame];
                let _: () = msg_send![&*container, setFrame: frame];
            }
        });
    }

    /// The tab's webview moved to another window: move its inspector
    /// container along (re-made beside the page in its new superview).
    pub fn inspector_dock_reparent(webview: &Webview) {
        let label = webview.label().to_string();
        if let Some((container, _)) = DOCKS.with(|d| d.borrow_mut().remove(&label)) {
            container.removeFromSuperview();
        }
        install_inspector_dock(webview);
    }

    /// Mute / unmute everything the page plays (`-[WKWebView
    /// _setPageMuted:]`, the mechanism behind Safari's tab mute).
    pub fn set_muted(webview: &Webview, muted: bool) {
        with_view(webview, move |v| unsafe {
            let sel = sel!(_setPageMuted:);
            if v.respondsToSelector(sel) {
                // _WKMediaAudioMuted = 1 << 0
                let state: usize = if muted { 1 } else { 0 };
                let _: () = msg_send![v, _setPageMuted: state];
            }
        });
    }

    /// SecTrustRef, typed for msg_send's encoding check.
    #[repr(C)]
    struct SecTrust {
        _p: [u8; 0],
    }
    unsafe impl objc2::RefEncode for SecTrust {
        const ENCODING_REF: objc2::Encoding =
            objc2::Encoding::Pointer(&objc2::Encoding::Struct("__SecTrust", &[]));
    }

    #[link(name = "SecurityInterface", kind = "framework")]
    extern "C" {}

    /// Show the page's TLS certificate chain (the standard macOS certificate
    /// sheet, as in Safari). Returns false when there is none (http, internal
    /// page).
    pub fn show_certificate(webview: &Webview) -> bool {
        let out = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let o = out.clone();
        with_view(webview, move |v| unsafe {
            let trust: *mut SecTrust = msg_send![v, serverTrust];
            let window: Option<Retained<AnyObject>> = msg_send![v, window];
            let (false, Some(window)) = (trust.is_null(), window) else {
                return;
            };
            let Some(cls) = AnyClass::get(c"SFCertificatePanel") else {
                return;
            };
            let panel: Option<Retained<AnyObject>> = msg_send![cls, sharedCertificatePanel];
            if let Some(panel) = panel {
                let _: () = msg_send![
                    &*panel,
                    beginSheetForWindow: &*window,
                    modalDelegate: std::ptr::null::<AnyObject>(),
                    didEndSelector: None::<Sel>,
                    contextInfo: null_mut::<c_void>(),
                    trust: trust,
                    showGroup: true
                ];
                o.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        });
        out.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Remove cookies, storage and caches of one site (its registrable
    /// domain, as WebKit groups them) from the webview's data store.
    pub fn clear_site_data_for(webview: &Webview, host: String) {
        with_view(webview, move |v| unsafe {
            let config: Retained<AnyObject> = msg_send![v, configuration];
            let store: Option<Retained<AnyObject>> = msg_send![&*config, websiteDataStore];
            let Some(store) = store else { return };
            let types: Retained<AnyObject> =
                msg_send![class!(WKWebsiteDataStore), allWebsiteDataTypes];
            let store2 = store.clone();
            let types2 = types.clone();
            let handler =
                RcBlock::new(move |records: *mut objc2_foundation::NSArray<AnyObject>| {
                    let Some(records) = records.as_ref() else {
                        return;
                    };
                    let matching: Retained<objc2_foundation::NSMutableArray<AnyObject>> =
                        objc2_foundation::NSMutableArray::new();
                    for r in records.iter() {
                        let name: Option<Retained<NSString>> = msg_send![&*r, displayName];
                        let name = name.map(|n| n.to_string()).unwrap_or_default();
                        if !name.is_empty() && (host == name || host.ends_with(&format!(".{name}")))
                        {
                            matching.addObject(&r);
                        }
                    }
                    crate::dbg_log!("clearing {} data record(s) for {host}", matching.count());
                    let done = RcBlock::new(|| {});
                    let _: () = msg_send![
                        &*store2,
                        removeDataOfTypes: &*types2,
                        forDataRecords: &*matching,
                        completionHandler: &*done
                    ];
                });
            let _: () = msg_send![
                &*store,
                fetchDataRecordsOfTypes: &*types,
                completionHandler: &*handler
            ];
        });
    }

    /// Hide/show a tab's inspector container with the tab.
    pub fn inspector_dock_set_hidden(webview: &Webview, hidden: bool) {
        let label = webview.label().to_string();
        let container = DOCKS.with(|d| d.borrow().get(&label).map(|(c, _)| c.clone()));
        if let Some(container) = container {
            container.setHidden(hidden);
        }
    }

    /// Debug/self-test only: where things are, in window coordinates
    /// (bottom-left origin, `[x, y, w, h]`).
    #[cfg(debug_assertions)]
    #[derive(Debug, Clone, Default)]
    pub struct DockReport {
        pub page: [f64; 4],
        pub container: Option<[f64; 4]>,
        pub container_hidden: bool,
        /// The docked inspector, if it is inside the container.
        pub inspector: Option<[f64; 4]>,
        /// Height of the window's content area.
        pub window_h: f64,
    }

    #[cfg(debug_assertions)]
    fn rect4(r: NSRect) -> [f64; 4] {
        [r.origin.x, r.origin.y, r.size.width, r.size.height]
    }

    /// The docked inspector's view inside a tab's container, if any.
    #[cfg(debug_assertions)]
    fn docked_inspector(label: &str) -> Option<Retained<NSView>> {
        DOCKS.with(|d| {
            let d = d.borrow();
            let (c, dock) = d.get(label)?;
            c.subviews()
                .iter()
                .find(|sub| !std::ptr::eq(&**sub, &***dock as &NSView))
        })
    }

    #[cfg(debug_assertions)]
    pub fn inspector_dock_report(webview: &Webview) -> DockReport {
        let out = std::sync::Arc::new(std::sync::Mutex::new(DockReport::default()));
        let o = out.clone();
        let label = webview.label().to_string();
        with_view(webview, move |page| unsafe {
            let mut r = DockReport {
                page: rect4(msg_send![page, frame]),
                ..Default::default()
            };
            if let Some(sv) = page.superview() {
                let b: NSRect = msg_send![&*sv, bounds];
                r.window_h = b.size.height;
            }
            let container = DOCKS.with(|d| d.borrow().get(&label).map(|(c, _)| c.clone()));
            if let Some(c) = container {
                let cf: NSRect = msg_send![&*c, frame];
                r.container = Some(rect4(cf));
                r.container_hidden = c.isHidden();
                if let Some(insp) = docked_inspector(&label) {
                    let f: NSRect = msg_send![&*insp, frame];
                    r.inspector = Some([
                        cf.origin.x + f.origin.x,
                        cf.origin.y + f.origin.y,
                        f.size.width,
                        f.size.height,
                    ]);
                }
            }
            *o.lock().unwrap() = r;
        });
        let r = out.lock().unwrap().clone();
        r
    }

    /// Debug/self-test only: dock the open inspector (`_WKInspector attach`).
    #[cfg(debug_assertions)]
    pub fn inspector_attach(webview: &Webview) {
        with_view(webview, |page| unsafe {
            let insp: *mut AnyObject = msg_send![page, _inspector];
            if !insp.is_null() {
                let _: () = msg_send![insp, attach];
            }
        });
    }

    /// Debug/self-test only: run JS in the docked inspector's own UI (e.g.
    /// to pick a dock side the way its toolbar buttons do).
    #[cfg(debug_assertions)]
    pub fn inspector_frontend_eval(webview: &Webview, js: &'static str) {
        let label = webview.label().to_string();
        with_view(webview, move |_| unsafe {
            if let Some(insp) = docked_inspector(&label) {
                if insp.respondsToSelector(sel!(evaluateJavaScript:completionHandler:)) {
                    let js = NSString::from_str(js);
                    let _: () = msg_send![
                        &*insp,
                        evaluateJavaScript: &*js,
                        completionHandler: std::ptr::null::<AnyObject>()
                    ];
                }
            }
        });
    }

    // ---- view order ---------------------------------------------------------

    /// Put the webview's NSView above its siblings (child webviews stack in
    /// creation order, so a later tab would otherwise cover the chrome's
    /// overlays). No-op when it is already the topmost subview. Reorders in
    /// place (`sortSubviews`) rather than removing/re-adding the view, so
    /// WebKit never sees the view leave the window.
    pub fn bring_to_front(webview: &Webview) {
        let label = webview.label().to_string();
        with_view(webview, move |view| {
            let ns: &NSView = view;
            let Some(parent) = (unsafe { ns.superview() }) else {
                return;
            };
            let subs = parent.subviews();
            if subs
                .lastObject()
                .is_some_and(|last| std::ptr::eq(&*last as *const NSView, ns as *const NSView))
            {
                return;
            }
            unsafe extern "C-unwind" fn last_wins(
                a: std::ptr::NonNull<NSView>,
                b: std::ptr::NonNull<NSView>,
                target: *mut c_void,
            ) -> objc2_foundation::NSComparisonResult {
                use objc2_foundation::NSComparisonResult::*;
                if a.as_ptr() as *mut c_void == target {
                    Descending
                } else if b.as_ptr() as *mut c_void == target {
                    Ascending
                } else {
                    Same
                }
            }
            unsafe {
                parent.sortSubviewsUsingFunction_context(
                    last_wins,
                    ns as *const NSView as *mut c_void,
                );
            }
            crate::dbg_log!(
                "raised {label} above {} sibling view(s) (now topmost: {})",
                subs.len() - 1,
                parent
                    .subviews()
                    .lastObject()
                    .is_some_and(|last| std::ptr::eq(&*last as *const NSView, ns as *const NSView))
            );
        });
    }

    /// Show or hide the window's traffic lights (close / minimise / zoom) —
    /// hidden with chrome the layout tucks away (zen, the collapsed sidebar's
    /// rail), back when it is revealed. Touches nothing when they already
    /// are as asked.
    pub fn set_traffic_lights(window: &tauri::Window, visible: bool) {
        if MainThreadMarker::new().is_none() {
            let w = window.clone();
            let _ = window.run_on_main_thread(move || set_traffic_lights(&w, visible));
            return;
        }
        let Ok(ns_window) = window.ns_window() else {
            return;
        };
        unsafe {
            let w = &*(ns_window as *mut AnyObject);
            // NSWindowCloseButton, NSWindowMiniaturizeButton, NSWindowZoomButton.
            for kind in 0usize..3 {
                let button: *mut AnyObject = msg_send![w, standardWindowButton: kind];
                let Some(button) = button.as_ref() else {
                    continue;
                };
                let hidden: Bool = msg_send![button, isHidden];
                if hidden.as_bool() == visible {
                    let _: () = msg_send![button, setHidden: Bool::new(!visible)];
                }
            }
        }
    }

    /// Are the window's traffic lights shown? (The layouts self-test.)
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    pub fn traffic_lights_visible(window: &tauri::Window) -> bool {
        let Ok(ns_window) = window.ns_window() else {
            return false;
        };
        unsafe {
            let w = &*(ns_window as *mut AnyObject);
            let button: *mut AnyObject = msg_send![w, standardWindowButton: 0usize];
            button.as_ref().is_some_and(|b| {
                let hidden: Bool = msg_send![b, isHidden];
                !hidden.as_bool()
            })
        }
    }

    // ---- key monitor --------------------------------------------------------

    /// ⇧ ⌃ ⌥ ⌘ as `NSEventModifierFlags` bits.
    const KEY_MODS: usize = (1 << 17) | (1 << 18) | (1 << 19) | (1 << 20);

    thread_local! {
        /// Keys of the switcher: (virtual key code, modifier bits) for
        /// "next" and "previous" — the "Show Next / Previous Tab" shortcuts,
        /// ⌃⇥ / ⌃⇧⇥ unless rebound (`set_switcher_keys`).
        static SWITCH_KEYS: std::cell::Cell<[Option<(u16, usize)>; 2]> =
            const { std::cell::Cell::new([Some((48, 1 << 18)), Some((48, (1 << 18) | (1 << 17)))]) };
        /// One-shot shortcut recording (Settings ▸ Keyboard shortcuts): the
        /// next key-down goes here — (virtual key code, modifier bits) —
        /// instead of to the menu or the page.
        static KEY_CAPTURE: RefCell<Option<KeyCapture>> = const { RefCell::new(None) };
        /// Modifiers the open switcher waits to see released (those of the
        /// key that opened it, minus ⇧; 0 = none pending).
        static SWITCH_HOLD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// Point the switcher at other keys (`None` = that direction unbound).
    /// Main thread.
    pub fn set_switcher_keys(next: Option<(u16, usize)>, prev: Option<(u16, usize)>) {
        SWITCH_KEYS.with(|k| k.set([next, prev]));
    }

    /// Hand the next key-down to `capture` (and swallow it), or stop
    /// waiting for one (`None`). Main thread.
    pub fn set_key_capture(capture: Option<KeyCapture>) {
        KEY_CAPTURE.with(|c| *c.borrow_mut() = capture);
    }

    /// A shortcut recording is waiting for its key.
    pub fn key_capture_active() -> bool {
        KEY_CAPTURE.with(|c| c.borrow().is_some())
    }

    /// Watch the switcher's keys (⌃⇥ / ⌃⇧⇥ by default) / Esc / their
    /// modifier's release app-wide, whichever webview has focus — a local
    /// NSEvent monitor sees key events before the menu and before WebKit,
    /// and can swallow them. Drives the MRU tab switcher (hold ⌃, tap ⇥ to
    /// move, release ⌃ to switch) and records shortcuts for the settings
    /// page. Install once, on the main thread.
    pub fn install_key_monitor(handler: KeyHandler) {
        const KEY_ESC: u16 = 53;
        let block = RcBlock::new(move |ev: std::ptr::NonNull<NSEvent>| -> *mut NSEvent {
            // SAFETY: AppKit hands us a live event for the duration of the call.
            let event = unsafe { ev.as_ref() };
            let flags = event
                .modifierFlags()
                .intersection(NSEventModifierFlags::DeviceIndependentFlagsMask);
            let mods = flags.bits() & KEY_MODS;
            let [next, prev] = SWITCH_KEYS.with(|k| k.get());
            // The switcher stays open while the key's modifiers (minus ⇧) are
            // held — ⌃ for ⌃⇥; a key without one (F6) just steps once,
            // through its menu item.
            let held = |k: Option<(u16, usize)>| k.map_or(0, |k| k.1 & !(1 << 17));
            let cycle = |delta: isize, key: Option<(u16, usize)>| {
                let used = handler(KeyAction::Cycle(delta));
                if used {
                    SWITCH_HOLD.with(|h| h.set(held(key)));
                }
                used
            };
            let consumed = match event.r#type() {
                NSEventType::KeyDown => {
                    let code = event.keyCode();
                    let capture = KEY_CAPTURE.with(|c| c.borrow_mut().take());
                    if let Some(capture) = capture {
                        capture(code, mods);
                        true
                    } else if held(next) != 0 && next == Some((code, mods)) {
                        cycle(1, next)
                    } else if held(prev) != 0 && prev == Some((code, mods)) {
                        cycle(-1, prev)
                    } else if code == KEY_ESC {
                        handler(KeyAction::Escape)
                    } else {
                        false
                    }
                }
                NSEventType::FlagsChanged => {
                    let hold = SWITCH_HOLD.with(|h| h.get());
                    if hold != 0 && mods & hold != hold {
                        SWITCH_HOLD.with(|h| h.set(0));
                        handler(KeyAction::ControlReleased);
                    }
                    false // modifier changes always pass through
                }
                _ => false,
            };
            if consumed {
                null_mut()
            } else {
                ev.as_ptr()
            }
        });
        let monitor = unsafe {
            NSEvent::addLocalMonitorForEventsMatchingMask_handler(
                NSEventMask::KeyDown | NSEventMask::FlagsChanged,
                &block,
            )
        };
        KEY_MONITOR.with(|m| *m.borrow_mut() = monitor);
    }

    // ---- page hooks: JS dialogs, ⌘/middle-click, window.close() -------------
    //
    // wry's WKUIDelegate implements no JavaScript dialogs, so `alert()` did
    // nothing, `confirm()` always answered "Cancel" (silently breaking every
    // "Delete this? OK / Cancel" on the web) and `prompt()` returned null; and
    // its navigation delegate ignores the modifier keys, so ⌘-click opened the
    // link in the same tab. We add the missing UI-delegate methods to wry's
    // class and run in front of its navigation-policy method. Both are plain
    // ObjC runtime calls, done once at startup — nothing runs per page.

    thread_local! {
        static HOOKS: RefCell<Option<Rc<PageHooks>>> = const { RefCell::new(None) };
    }

    fn hooks() -> Option<Rc<PageHooks>> {
        HOOKS.with(|h| h.borrow().clone())
    }

    type PolicyImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut WKWebView,
        *mut WKNavigationAction,
        *mut Block<dyn Fn(isize)>,
    );
    type AlertImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut WKWebView,
        *mut NSString,
        *mut AnyObject,
        *mut Block<dyn Fn()>,
    );
    type ConfirmImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut WKWebView,
        *mut NSString,
        *mut AnyObject,
        *mut Block<dyn Fn(Bool)>,
    );
    type PromptImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut WKWebView,
        *mut NSString,
        *mut NSString,
        *mut AnyObject,
        *mut Block<dyn Fn(*mut NSString)>,
    );
    type CloseImp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut WKWebView);

    /// wry's own `decidePolicyForNavigationAction` (ours runs in front of it).
    static WRY_POLICY: OnceLock<PolicyImp> = OnceLock::new();

    type ResponseImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut WKWebView,
        *mut AnyObject,
        *mut Block<dyn Fn(isize)>,
    );
    /// wry's `decidePolicyForNavigationResponse` (downloads); ours notes an
    /// agent tab's document responses (status, type) first.
    static WRY_RESPONSE: OnceLock<ResponseImp> = OnceLock::new();

    unsafe extern "C-unwind" fn decide_response(
        this: *mut AnyObject,
        sel: Sel,
        view: *mut WKWebView,
        response: *mut AnyObject,
        handler: *mut Block<dyn Fn(isize)>,
    ) {
        if let Some(v) = view.as_ref() {
            crate::agent::mac::note_response(v, response);
            // "Export CSV": a file to save, even one WebKit could show (it
            // would take the page's place).
            if let Some(h) = handler
                .as_ref()
                .filter(|_| crate::native_page::to_be_saved(v, response))
            {
                h.call((2,)); // WKNavigationResponsePolicyDownload
                return;
            }
        }
        match WRY_RESPONSE.get() {
            Some(wry) => wry(this, sel, view, response, handler),
            None => {
                if let Some(h) = handler.as_ref() {
                    h.call((1,)); // WKNavigationResponsePolicyAllow
                }
            }
        }
    }

    /// Label of the tab webview `view` (tabs are the webviews we observe).
    pub(crate) fn label_of(view: &WKWebView) -> Option<String> {
        OBSERVERS.with(|o| {
            o.borrow()
                .iter()
                .find(|(_, obs)| std::ptr::eq(&*obs.ivars().view, view))
                .map(|(label, _)| label.clone())
        })
    }

    thread_local! {
        /// Pop-up windows' web views (weak: a closed one drops out) and
        /// their window labels.
        static POPUPS: RefCell<Vec<(objc2::rc::Weak<WKWebView>, String)>> =
            const { RefCell::new(Vec::new()) };
    }

    /// Remember that `webview` is the pop-up window `label` (`tabs::
    /// open_popup`), so hooks that work per view — HTTPS-first, site
    /// permissions — can name it.
    pub fn register_popup(webview: &Webview, label: &str) {
        let label = label.to_string();
        with_view(webview, move |v| name_view(v, label));
    }

    pub(crate) fn name_view(view: &WKWebView, label: String) {
        POPUPS.with(|p| {
            let mut p = p.borrow_mut();
            p.retain(|(w, _)| w.load().is_some());
            p.push((objc2::rc::Weak::new(view), label));
        });
    }

    /// Label of a tab's web view, or of a pop-up window's.
    pub(crate) fn view_label(view: &WKWebView) -> Option<String> {
        label_of(view).or_else(|| {
            POPUPS.with(|p| {
                p.borrow()
                    .iter()
                    .find(|(w, _)| w.load().is_some_and(|v| std::ptr::eq(&*v, view)))
                    .map(|(_, label)| label.clone())
            })
        })
    }

    /// Is `view` private — a data store that isn't persistent (a private
    /// tab, or a pop-up a private tab opened, which shares its store)?
    pub(crate) fn is_private_view(view: &WKWebView) -> bool {
        unsafe {
            let config: Retained<AnyObject> = msg_send![view, configuration];
            let store: Option<Retained<AnyObject>> = msg_send![&*config, websiteDataStore];
            store.is_some_and(|s| {
                let persistent: bool = msg_send![&*s, isPersistent];
                !persistent
            })
        }
    }

    /// The data store `view` uses (a pop-up: its opener's).
    pub(crate) fn store_kind(view: &WKWebView) -> StoreKind {
        if is_private_view(view) {
            return StoreKind {
                private: true,
                id: None,
            };
        }
        let id = unsafe {
            let config: Retained<AnyObject> = msg_send![view, configuration];
            let store: Option<Retained<AnyObject>> = msg_send![&*config, websiteDataStore];
            // `identifier` is macOS 14+; nil for the default store.
            store
                .filter(|s| msg_send![&**s, respondsToSelector: sel!(identifier)])
                .and_then(|s| -> Option<Retained<NSUUID>> { msg_send![&*s, identifier] })
        };
        StoreKind {
            private: false,
            id: id.map(|u| u.as_bytes()),
        }
    }

    /// Did the user start this navigation (a real click or key), rather than
    /// a page's script — even one dispatching a click "with ⌘ held"?
    /// WebKit's `_isUserInitiated`; when this WebKit doesn't say, no.
    pub(crate) unsafe fn user_initiated(action: &WKNavigationAction) -> bool {
        action.respondsToSelector(sel!(_isUserInitiated)) && {
            let user: bool = msg_send![action, _isUserInitiated];
            user
        }
    }

    /// ⌘-click, ⇧⌘-click or middle-click on a web link in a tab: the tab's
    /// label, the URL and whether the new tab should come to the front.
    /// Only the user's own clicks: a script's (synthetic `metaKey` clicks in
    /// a loop) falls through and navigates the tab like any script click.
    fn new_tab_click(
        view: &WKWebView,
        action: &WKNavigationAction,
    ) -> Option<(String, String, bool)> {
        unsafe {
            if action.navigationType() != WKNavigationType::LinkActivated {
                return None;
            }
            let flags = action.modifierFlags();
            let cmd = flags.contains(NSEventModifierFlags::Command);
            // WebKit reports the button as a mask: left 1, right 2, middle 4
            // (checked with real AppKit events in FOXLITE_SELFTEST=basics).
            let middle = action.buttonNumber() == 4;
            if !(cmd || middle) || !user_initiated(action) {
                return None;
            }
            let url = action.request().URL()?.absoluteString()?.to_string();
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return None;
            }
            let label = label_of(view)?;
            Some((
                label,
                url,
                cmd && flags.contains(NSEventModifierFlags::Shift),
            ))
        }
    }

    /// An installed web app (`webapp`): the user's own click, in its page,
    /// on a main-frame link to another site — Foxlite opens it instead
    /// (`webapp::link_leaves_app` decides, and hands the link over). A
    /// script's `a.click()` is not handed over (each one would launch
    /// `open` and pull Foxlite forward): it navigates the window like any
    /// script navigation, and the title bar shows where it went.
    unsafe fn web_app_link_leaves(view: &WKWebView, action: &WKNavigationAction) -> bool {
        if !crate::webapp::active()
            || action.navigationType() != WKNavigationType::LinkActivated
            || !user_initiated(action)
        {
            return false;
        }
        let frame: *mut AnyObject = msg_send![action, targetFrame];
        if frame.is_null() {
            return false; // a new window: `on_new_window` routes it
        }
        let main: bool = msg_send![frame, isMainFrame];
        // Sub-frames, and pop-up windows (not tabs), keep their links.
        if !main || label_of(view).is_none() {
            return false;
        }
        // A server redirect comes back through here with the original
        // click's type: a sign-in link that redirects to another site stays.
        let redirect = action.respondsToSelector(sel!(_isRedirect)) && {
            let r: bool = msg_send![action, _isRedirect];
            r
        };
        if redirect {
            return false;
        }
        let Some(target) = action.request().URL().and_then(|u| u.absoluteString()) else {
            return false;
        };
        let current = view
            .URL()
            .and_then(|u| u.absoluteString())
            .map(|s| s.to_string())
            .unwrap_or_default();
        crate::webapp::link_leaves_app(&current, &target.to_string())
    }

    /// Foxlite loading one of its own pages in tab `label` (Home, a
    /// bookmark of one of them): the next navigation there to that very
    /// address is Foxlite's, not a page's. (label, address, when) — used
    /// once, within a few seconds.
    static APP_LOADS: std::sync::Mutex<Vec<(String, url::Url, std::time::Instant)>> =
        std::sync::Mutex::new(Vec::new());

    /// About to load `url`, one of Foxlite's own pages (`tauri:`), in the
    /// tab webview `label` from Rust: let it through `decide_policy`'s
    /// app-scheme check. Any thread.
    pub fn expect_app_load(label: &str, url: &url::Url) {
        let mut l = APP_LOADS.lock().unwrap_or_else(|e| e.into_inner());
        l.retain(|(_, _, at)| at.elapsed() < std::time::Duration::from_secs(10));
        l.push((label.to_string(), url.clone(), std::time::Instant::now()));
    }

    /// Is `url` what Foxlite is loading in `label`? The page there may be
    /// asking for others of our pages all the while: they don't use it up.
    fn take_app_load(label: &str, url: &str) -> bool {
        let Ok(url) = url::Url::parse(url) else {
            return false;
        };
        let mut l = APP_LOADS.lock().unwrap_or_else(|e| e.into_inner());
        l.retain(|(_, _, at)| at.elapsed() < std::time::Duration::from_secs(10));
        match l.iter().position(|(lb, u, _)| lb == label && *u == url) {
            Some(i) => {
                l.remove(i);
                true
            }
            None => false,
        }
    }

    /// Is it on its way to one of Foxlite's own schemes?
    unsafe fn to_app_scheme(action: &WKNavigationAction) -> bool {
        let scheme = action.request().URL().and_then(|url| url.scheme());
        scheme.is_some_and(|s| crate::url_util::is_app_scheme(&s.to_string()))
    }

    /// Tabs on their way back (or forward) to a page of ours.
    static GOING_BACK: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    fn note_way(label: &str, back: bool) {
        let mut l = GOING_BACK.lock().unwrap_or_else(|e| e.into_inner());
        l.retain(|x| x != label);
        if back {
            l.push(label.to_string());
        }
    }

    fn take_going_back(label: &str) -> bool {
        let mut l = GOING_BACK.lock().unwrap_or_else(|e| e.into_inner());
        let n = l.len();
        l.retain(|x| x != label);
        l.len() < n
    }

    /// Which page of Foxlite's the document is that WebKit just brought up in
    /// a tab, at `url` (`None`: a web page). `before`: the one until now.
    ///
    /// The address alone doesn't say. Going back can bring a page out of
    /// WebKit's cache as it was left, running, at whatever address it gave
    /// itself (`history.replaceState`). So every entry of the tab's history
    /// carries the page that made it, and an entry one goes back to has to
    /// be at that page's address.
    pub fn document_of(
        webview: &Webview,
        before: Option<&'static str>,
        url: &str,
    ) -> Option<&'static str> {
        // (Runs right here: commits are reported on the main thread.)
        let out = std::sync::Arc::new(std::sync::Mutex::new(Some(crate::own_pages::OTHER)));
        let o = out.clone();
        let (label, url) = (webview.label().to_string(), url.to_string());
        with_view(webview, move |view| {
            let page = document_in(view, &label, before, &url);
            *o.lock().unwrap_or_else(|e| e.into_inner()) = page;
        });
        let page = *out.lock().unwrap_or_else(|e| e.into_inner());
        page
    }

    /// [`document_of`] (also `webkit_probe`'s).
    pub(crate) fn document_in(
        view: &WKWebView,
        label: &str,
        before: Option<&'static str>,
        url: &str,
    ) -> Option<&'static str> {
        use crate::own_pages::OTHER;
        let back = take_going_back(label);
        let now = crate::own_pages::page_at(url);
        if before.is_none() && now.is_none() {
            return None; // from site to site
        }
        // SAFETY: WebKit's history list and its entries, on the main thread.
        // An entry is one object for as long as it is in the list.
        unsafe {
            let list: Retained<AnyObject> = msg_send![view, backForwardList];
            let current: Option<Retained<AnyObject>> = msg_send![&*list, currentItem];
            if let Some(before) = before {
                // Entries without a name are the last page's: it may have
                // added some (a #fragment, `history.pushState`).
                let back: Retained<objc2_foundation::NSArray<AnyObject>> =
                    msg_send![&*list, backList];
                let forward: Retained<objc2_foundation::NSArray<AnyObject>> =
                    msg_send![&*list, forwardList];
                for entry in back.iter().chain(forward.iter()) {
                    if maker(&entry).is_none() {
                        set_maker(&entry, before);
                    }
                }
            }
            let now = now?;
            match current.as_deref().map(|c| (c, maker(c))) {
                Some((_, Some(made_by))) if made_by == now => Some(now),
                Some((_, Some(_))) => Some(OTHER),
                _ if back => Some(OTHER),
                Some((entry, None)) => {
                    set_maker(entry, now);
                    Some(now)
                }
                None => Some(now),
            }
        }
    }

    static MAKER: u8 = 0;

    /// The page of ours that made a history entry.
    unsafe fn maker(entry: &AnyObject) -> Option<String> {
        let name = objc2::ffi::objc_getAssociatedObject(entry, (&raw const MAKER).cast());
        (name as *const NSString).as_ref().map(|n| n.to_string())
    }

    /// A history that was put back (`native_page::restore_in`) has new
    /// entries. Each page of ours in it will be loaded anew from its own
    /// address, so that is what it is.
    pub(crate) unsafe fn name_entries(view: &WKWebView) {
        let list: Retained<AnyObject> = msg_send![view, backForwardList];
        let back: Retained<objc2_foundation::NSArray<AnyObject>> = msg_send![&*list, backList];
        let forward: Retained<objc2_foundation::NSArray<AnyObject>> =
            msg_send![&*list, forwardList];
        let current: Option<Retained<AnyObject>> = msg_send![&*list, currentItem];
        for entry in back.iter().chain(forward.iter()).chain(current) {
            if let Some(page) = crate::own_pages::page_at(&text(msg_send![&*entry, URL])) {
                set_maker(&entry, page);
            }
        }
    }

    unsafe fn set_maker(entry: &AnyObject, page: &str) {
        objc2::ffi::objc_setAssociatedObject(
            entry as *const AnyObject as *mut AnyObject,
            (&raw const MAKER).cast(),
            Retained::as_ptr(&NSString::from_str(page)) as *mut AnyObject,
            objc2::ffi::OBJC_ASSOCIATION_RETAIN_NONATOMIC,
        );
    }

    /// A navigation (any frame, any web view) to one of Foxlite's own
    /// schemes (`tauri:` pages, `ipc:`, `wallpaper:`) that Foxlite didn't
    /// make (`url_util::app_navigation_allowed`): `true` = cancel it. A
    /// web page — by a link, `location`, a form, a refresh, a redirect or an
    /// `<iframe>` — can't put one of Foxlite's pages, and their access to
    /// the app, in its tab. Cheap for everything else: one scheme compare.
    unsafe fn app_scheme_blocked(view: &WKWebView, action: &WKNavigationAction) -> bool {
        if !to_app_scheme(action) {
            return false;
        }
        let source: *mut AnyObject = msg_send![action, sourceFrame];
        let from_app_page = source.as_ref().is_some_and(|f| {
            let origin: Option<Retained<AnyObject>> = msg_send![f, securityOrigin];
            origin.is_some_and(|o| {
                let proto: Option<Retained<NSString>> = msg_send![&*o, protocol];
                let host: Option<Retained<NSString>> = msg_send![&*o, host];
                proto.is_some_and(|p| p.to_string() == "tauri")
                    && host.is_some_and(|h| h.to_string() == "localhost")
            })
        });
        // WKNavigationTypeBackForward = 2, Reload = 3, FormResubmitted = 4.
        let kind = action.navigationType().0;
        let history = matches!(kind, 2 | 3);
        // A brand-new view's first load (nothing in its history yet), not
        // asked for by a frame of another view (an opener).
        let first_load = {
            let list: Retained<AnyObject> = msg_send![view, backForwardList];
            let current: *mut AnyObject = msg_send![&*list, currentItem];
            let same_view = source.as_ref().is_none_or(|f| {
                let w: *mut WKWebView = msg_send![f, webView];
                std::ptr::eq(w, view)
            });
            current.is_null() && same_view
        };
        // Our pages are a tab's whole page, never a frame of one; and a pop-up
        // shows web pages only. (It has the configuration, and so the `ipc:`
        // handler, of the tab that opened it: a page of ours in it would
        // speak for that tab. And the page that opened it can write into it
        // before its first load, which then looks like Foxlite's.)
        let target: *mut AnyObject = msg_send![action, targetFrame];
        let main_frame = target.as_ref().is_some_and(|f| {
            let main: bool = msg_send![f, isMainFrame];
            main
        });
        let label = view_label(view);
        let popup = label
            .as_deref()
            .is_some_and(|l| !crate::state::is_tab_label(l) && !crate::state::may_invoke(l));
        let marked = main_frame && !popup && {
            let to = action
                .request()
                .URL()
                .and_then(|u| u.absoluteString())
                .map(|s| s.to_string());
            label
                .as_deref()
                .zip(to)
                .is_some_and(|(l, to)| take_app_load(l, &to))
        };
        let nav = crate::url_util::AppNav {
            from_app_page,
            history,
            first_load,
            marked,
            redirect: is_redirect(action),
            in_frame: !main_frame,
            popup,
        };
        let allowed = crate::url_util::app_navigation_allowed(&nav);
        if let (true, Some(l)) = (allowed, &label) {
            note_way(l, kind == 2);
        }
        if !allowed {
            crate::dbg_log!(
                "blocked a page's navigation to {} ({nav:?})",
                text(action.request().URL())
            );
        }
        !allowed
    }

    unsafe extern "C-unwind" fn decide_policy(
        this: *mut AnyObject,
        sel: Sel,
        view: *mut WKWebView,
        action: *mut WKNavigationAction,
        handler: *mut Block<dyn Fn(isize)>,
    ) {
        const CANCEL: isize = 0; // WKNavigationActionPolicyCancel
        const ALLOW: isize = 1; // WKNavigationActionPolicyAllow
        if let (Some(v), Some(a), Some(h)) = (view.as_ref(), action.as_ref(), handler.as_ref()) {
            // An agent's tab: the web only — http(s), about:blank — in every
            // frame, and on the owner's session not the local network
            // (`agent::mac`; free while there are no agent tabs).
            if crate::agent::mac::policy_blocks(v, a) {
                h.call((CANCEL,));
                return;
            }
            // A tab waking up: its view takes the state it slept with.
            if crate::native_page::wakes(a) {
                h.call((CANCEL,));
                let label = label_of(v).filter(|_| crate::native_page::blank(v));
                if let (Some(label), Some(hk)) = (label, hooks()) {
                    (hk.tab_wakes)(&label);
                }
                return;
            }
            // Any web view: Foxlite's own pages only when Foxlite opens them.
            if app_scheme_blocked(v, a) {
                h.call((CANCEL,));
                return;
            }
            // The addresses that stand for Foxlite's own error pages.
            if crate::error_page::pressed(v, a) {
                h.call((CANCEL,));
                return;
            }
            // Another app's (`mailto:`…): it is asked about, not loaded.
            if crate::external_links::takes(v, a) {
                h.call((CANCEL,));
                return;
            }
            // Before it loads: an open Web Inspector can run a script in a
            // page ahead of the page's own.
            if !inspect_ours() && to_app_scheme(a) {
                set_inspectable(v, false);
            }
            // ⌘/middle-click and web-app links are the owner's gestures —
            // never an agent tab's (its clicks are scripted and may carry a
            // user gesture): those navigate the agent's own tab.
            let agent = crate::agent::mac::is_agent_view(v);
            if let Some((label, url, foreground)) = new_tab_click(v, a).filter(|_| !agent) {
                h.call((CANCEL,));
                if let Some(hk) = hooks() {
                    (hk.open_link)(&label, url, foreground);
                }
                return;
            }
            if !agent && web_app_link_leaves(v, a) {
                h.call((CANCEL,));
                return;
            }
            // Back to the answer of a form that WebKit would have to send
            // once more: an order could be placed twice.
            if !agent && crate::native_page::sends_again(a) {
                let label = label_of(v).filter(|_| crate::native_page::blank(v));
                if let (Some(label), Some(hk)) = (label, hooks()) {
                    // Only waking up: its address, without the form.
                    h.call((CANCEL,));
                    (hk.tab_wakes)(&label);
                    return;
                }
                let h = h.copy();
                let done = Box::new(move |ok: bool, _: Option<Retained<NSString>>| {
                    h.call((if ok { ALLOW } else { CANCEL },))
                });
                run_dialog(
                    v,
                    null_mut(),
                    null_mut(),
                    Dialog::SendAgain,
                    null_mut(),
                    done,
                );
                return;
            }
            // HTTPS-first: a tab's main-frame http:// navigation is retried
            // over https (or the fallback page is shown) instead.
            if crate::native_privacy::https_policy(v, a) {
                h.call((CANCEL,));
                return;
            }
        }
        match WRY_POLICY.get() {
            Some(wry) => wry(this, sel, view, action, handler),
            None => {
                if let Some(h) = handler.as_ref() {
                    h.call((ALLOW,));
                }
            }
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Dialog {
        Alert,
        Confirm,
        Prompt,
        /// `beforeunload`: "Leave this page?"
        LeavePage,
        /// Going back would send a form a second time.
        SendAgain,
    }

    /// Show a JavaScript dialog as a sheet on the page's window. `done` runs
    /// exactly once, with (OK pressed?, text-field value) — WebKit raises if
    /// a dialog's completion handler is dropped without being called. A page
    /// that isn't on screen (a background tab) gets an immediate "Cancel"
    /// instead of a sheet over whatever the user is looking at.
    unsafe fn run_dialog(
        view: &WKWebView,
        frame: *mut AnyObject,
        message: *mut NSString,
        kind: Dialog,
        default_text: *mut NSString,
        done: Box<dyn FnOnce(bool, Option<Retained<NSString>>)>,
    ) {
        // An agent's tab: the dialog waits for the agent (`agent::mac`).
        if crate::agent::mac::is_agent_view(view) {
            let kind_name = match kind {
                Dialog::Alert => "alert",
                Dialog::Confirm => "confirm",
                Dialog::Prompt => "prompt",
                Dialog::LeavePage => "beforeunload",
                Dialog::SendAgain => "resend", // (never asked of an agent)
            };
            let text = |p: *mut NSString| p.as_ref().map(|m| m.to_string()).unwrap_or_default();
            let agent_done: Box<dyn FnOnce(bool, Option<String>)> =
                Box::new(move |ok, value| done(ok, value.map(|v| NSString::from_str(&v))));
            let _ = crate::agent::mac::intercept_dialog(
                view,
                kind_name,
                text(message),
                text(default_text),
                agent_done,
            );
            return;
        }
        let mut hidden: bool = msg_send![view, isHiddenOrHasHiddenAncestor];
        let window: Option<Retained<AnyObject>> = msg_send![view, window];
        let front = window
            .as_ref()
            .is_some_and(|w| msg_send![&**w, isKeyWindow]);
        if (hidden || !front) && kind == Dialog::LeavePage {
            // Closing a background tab with unsaved changes, or quitting with
            // one in a window behind: show that tab, then ask.
            if let (Some(label), Some(hk)) = (label_of(view), hooks()) {
                (hk.reveal_tab)(&label);
                hidden = false;
            }
        }
        let alert: Option<Retained<AnyObject>> = msg_send![class!(NSAlert), new];
        let (false, Some(window), Some(alert)) = (hidden, window, alert) else {
            // Nothing to show it on: a background page may not nag; a page
            // being left without anyone looking simply goes.
            done(kind == Dialog::LeavePage, None);
            return;
        };
        // "example.com says" — like every browser, so a page can't pose as
        // the app itself.
        let mut host = String::new();
        if !frame.is_null() {
            let origin: Option<Retained<AnyObject>> = msg_send![frame, securityOrigin];
            if let Some(origin) = origin {
                let h: Option<Retained<NSString>> = msg_send![&*origin, host];
                host = h.map(|h| h.to_string()).unwrap_or_default();
            }
        }
        let title = if kind == Dialog::LeavePage {
            "Leave this page?".to_string()
        } else if kind == Dialog::SendAgain {
            "Send the form again?".to_string()
        } else if host.is_empty() {
            "This page says".to_string()
        } else {
            format!("{host} says")
        };
        let _: () = msg_send![&*alert, setMessageText: &*NSString::from_str(&title)];
        if kind == Dialog::LeavePage {
            // Browsers no longer show the page's own text here (it was used
            // to scare people into staying).
            let info = if host.is_empty() {
                "Changes you made may not be saved.".to_string()
            } else {
                format!("Changes you made on {host} may not be saved.")
            };
            let _: () = msg_send![&*alert, setInformativeText: &*NSString::from_str(&info)];
            let _: *mut AnyObject =
                msg_send![&*alert, addButtonWithTitle: ns_string!("Leave Page")];
            let _: *mut AnyObject =
                msg_send![&*alert, addButtonWithTitle: ns_string!("Stay on Page")];
        } else if kind == Dialog::SendAgain {
            let info = "The page you are going back to is the answer to a form. Showing it \
                        again sends the form once more, which could repeat an order or a payment.";
            let _: () = msg_send![&*alert, setInformativeText: &*NSString::from_str(info)];
            let _: *mut AnyObject =
                msg_send![&*alert, addButtonWithTitle: ns_string!("Send Again")];
            let _: *mut AnyObject = msg_send![&*alert, addButtonWithTitle: ns_string!("Cancel")];
        } else {
            if let Some(m) = message.as_ref() {
                let _: () = msg_send![&*alert, setInformativeText: m];
            }
            let _: *mut AnyObject = msg_send![&*alert, addButtonWithTitle: ns_string!("OK")];
            if kind != Dialog::Alert {
                let _: *mut AnyObject =
                    msg_send![&*alert, addButtonWithTitle: ns_string!("Cancel")];
            }
        }
        let field: Option<Retained<AnyObject>> = if kind == Dialog::Prompt {
            let text: &NSString = default_text.as_ref().unwrap_or(ns_string!(""));
            let f: Option<Retained<AnyObject>> =
                msg_send![class!(NSTextField), textFieldWithString: text];
            if let Some(f) = &f {
                let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(300.0, 24.0));
                let _: () = msg_send![&**f, setFrame: frame];
                let _: () = msg_send![&*alert, setAccessoryView: &**f];
            }
            f
        } else {
            None
        };
        let pending = Cell::new(Some(done));
        let read_field = field.clone();
        let on_end = RcBlock::new(move |response: isize| {
            const FIRST_BUTTON: isize = 1000; // NSAlertFirstButtonReturn
            let text = read_field.as_ref().and_then(|f| {
                let s: Option<Retained<NSString>> = unsafe { msg_send![&**f, stringValue] };
                s
            });
            if let Some(done) = pending.take() {
                done(response == FIRST_BUTTON, text);
            }
        });
        let _: () = msg_send![
            &*alert,
            beginSheetModalForWindow: &*window,
            completionHandler: &*on_end
        ];
        if let Some(f) = &field {
            let sheet: Option<Retained<AnyObject>> = msg_send![&*alert, window];
            if let Some(sheet) = sheet {
                let _: bool = msg_send![&*sheet, makeFirstResponder: &**f];
            }
        }
    }

    unsafe extern "C-unwind" fn js_alert(
        _this: *mut AnyObject,
        _sel: Sel,
        view: *mut WKWebView,
        message: *mut NSString,
        frame: *mut AnyObject,
        handler: *mut Block<dyn Fn()>,
    ) {
        let Some(handler) = handler.as_ref().map(|h| h.copy()) else {
            return;
        };
        let Some(view) = view.as_ref() else {
            handler.call(());
            return;
        };
        let done = Box::new(move |_: bool, _: Option<Retained<NSString>>| handler.call(()));
        run_dialog(view, frame, message, Dialog::Alert, null_mut(), done);
    }

    unsafe extern "C-unwind" fn js_confirm(
        _this: *mut AnyObject,
        _sel: Sel,
        view: *mut WKWebView,
        message: *mut NSString,
        frame: *mut AnyObject,
        handler: *mut Block<dyn Fn(Bool)>,
    ) {
        let Some(handler) = handler.as_ref().map(|h| h.copy()) else {
            return;
        };
        let Some(view) = view.as_ref() else {
            handler.call((Bool::NO,));
            return;
        };
        let done =
            Box::new(move |ok: bool, _: Option<Retained<NSString>>| handler.call((Bool::new(ok),)));
        run_dialog(view, frame, message, Dialog::Confirm, null_mut(), done);
    }

    unsafe extern "C-unwind" fn js_prompt(
        _this: *mut AnyObject,
        _sel: Sel,
        view: *mut WKWebView,
        prompt: *mut NSString,
        default_text: *mut NSString,
        frame: *mut AnyObject,
        handler: *mut Block<dyn Fn(*mut NSString)>,
    ) {
        let Some(handler) = handler.as_ref().map(|h| h.copy()) else {
            return;
        };
        let Some(view) = view.as_ref() else {
            handler.call((null_mut(),));
            return;
        };
        let done =
            Box::new(
                move |ok: bool, text: Option<Retained<NSString>>| match text.filter(|_| ok) {
                    Some(t) => handler.call((Retained::as_ptr(&t) as *mut NSString,)),
                    None => handler.call((null_mut(),)),
                },
            );
        run_dialog(view, frame, prompt, Dialog::Prompt, default_text, done);
    }

    unsafe extern "C-unwind" fn did_close(_this: *mut AnyObject, _sel: Sel, view: *mut WKWebView) {
        let Some(view) = view.as_ref() else {
            return;
        };
        let Some(hk) = hooks() else {
            return;
        };
        // A tab whose page agreed to close (see `try_close`).
        if let Some(label) = label_of(view) {
            (hk.close_tab)(&label);
            return;
        }
        let window: Option<Retained<AnyObject>> = msg_send![view, window];
        if let Some(window) = window {
            (hk.close_window)(Retained::as_ptr(&window) as usize);
        }
    }

    type BeforeUnloadImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut WKWebView,
        *mut NSString,
        *mut AnyObject,
        *mut Block<dyn Fn(Bool)>,
    );

    /// `beforeunload` (WebKit-private UI-delegate method): "Leave this
    /// page?" — when a tab with unsaved changes is closed or navigated away.
    unsafe extern "C-unwind" fn before_unload(
        _this: *mut AnyObject,
        _sel: Sel,
        view: *mut WKWebView,
        message: *mut NSString,
        frame: *mut AnyObject,
        handler: *mut Block<dyn Fn(Bool)>,
    ) {
        let Some(handler) = handler.as_ref().map(|h| h.copy()) else {
            return;
        };
        let Some(view) = view.as_ref() else {
            handler.call((Bool::YES,));
            return;
        };
        let label = label_of(view);
        let done = Box::new(move |leave: bool, _: Option<Retained<NSString>>| {
            if !leave {
                if let (Some(label), Some(hk)) = (&label, hooks()) {
                    (hk.close_cancelled)(label);
                }
            }
            handler.call((Bool::new(leave),))
        });
        run_dialog(view, frame, message, Dialog::LeavePage, null_mut(), done);
    }

    /// Ask the page to close: WebKit runs its `beforeunload` (which may show
    /// "Leave this page?") and then calls `webViewDidClose:` — the tab
    /// closes there. Returns true when the page can close right away (no
    /// running process to ask).
    pub fn try_close(webview: &Webview) -> bool {
        let out = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let o = out.clone();
        with_view(webview, move |v| unsafe {
            if v.respondsToSelector(sel!(_tryClose)) {
                let now: bool = msg_send![v, _tryClose];
                o.store(now, std::sync::atomic::Ordering::SeqCst);
            }
        });
        out.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Is a sheet (a dialog) showing on `webview`'s window?
    pub fn sheet_showing(webview: &Webview) -> bool {
        let out = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let o = out.clone();
        with_view(webview, move |v| unsafe {
            let window: Option<Retained<AnyObject>> = msg_send![v, window];
            if let Some(window) = window {
                let sheet: *mut AnyObject = msg_send![&*window, attachedSheet];
                o.store(!sheet.is_null(), std::sync::atomic::Ordering::SeqCst);
            }
        });
        out.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// `webview`'s window is about to be closed whatever is on it: end its
    /// sheets as unanswered, so each dialog's completion handler still runs
    /// (WebKit raises when one is dropped without it).
    pub fn abort_sheets(webview: &Webview) {
        const ABORT: isize = -1001; // NSModalResponseAbort
        with_view(webview, move |v| unsafe {
            let window: Option<Retained<AnyObject>> = msg_send![v, window];
            let Some(window) = window else { return };
            // The one showing and those queued behind it.
            let sheets: Retained<objc2_foundation::NSArray<AnyObject>> =
                msg_send![&*window, sheets];
            for sheet in sheets.iter() {
                let _: () = msg_send![&*window, endSheet: &*sheet, returnCode: ABORT];
            }
        });
    }

    // ---- site permissions ---------------------------------------------------
    //
    // wry answers every camera/microphone request with "Grant" — any site
    // could switch the camera on once macOS had allowed the app. We take
    // that method over: a saved per-site decision answers at once, else the
    // user gets a sheet ("Allow “site” to use your camera?") with a
    // "Remember for this site" box. Location goes through WebKit's (private)
    // geolocation delegate methods the same way.

    /// Host of the frame's security origin ("" if unknown).
    unsafe fn frame_host(frame: *mut AnyObject) -> String {
        if frame.is_null() {
            return String::new();
        }
        let origin: Option<Retained<AnyObject>> = msg_send![frame, securityOrigin];
        origin_host(
            origin
                .as_deref()
                .map_or(null_mut(), |o| o as *const _ as *mut AnyObject),
        )
    }

    /// Host of a WKSecurityOrigin ("" if unknown).
    unsafe fn origin_host(origin: *mut AnyObject) -> String {
        if origin.is_null() {
            return String::new();
        }
        let h: Option<Retained<NSString>> = msg_send![origin, host];
        h.map(|h| h.to_string()).unwrap_or_default()
    }

    /// Ask (or answer from memory) whether `view`'s page at `host` may use
    /// `what`; `done(allowed)` runs exactly once.
    unsafe fn decide_permission(
        view: &WKWebView,
        host: String,
        what: Permission,
        done: Box<dyn FnOnce(bool)>,
    ) {
        let Some(hk) = hooks() else {
            done(false);
            return;
        };
        // An agent's tab never gets the camera, microphone or location.
        if crate::agent::mac::is_agent_view(view) {
            done(false);
            return;
        }
        // A tab, or a pop-up window; private when its data store is (a
        // private tab's pop-up shares the tab's store) — answers given there
        // are never written to disk.
        let label = view_label(view).unwrap_or_default();
        let private = is_private_view(view);
        crate::dbg_log!("permission request: {what:?} for {host} ({label}, private {private})");
        if let Some(saved) = (hk.permission)(&label, &host, what, private) {
            done(saved);
            return;
        }
        let hidden: bool = msg_send![view, isHiddenOrHasHiddenAncestor];
        let window: Option<Retained<AnyObject>> = msg_send![view, window];
        let alert: Option<Retained<AnyObject>> = msg_send![class!(NSAlert), new];
        // A background tab doesn't get to put a prompt over another page.
        let (false, Some(window), Some(alert), false) = (hidden, window, alert, host.is_empty())
        else {
            done(false);
            return;
        };
        let title = format!("Allow “{host}” to use {}?", what.describe());
        let _: () = msg_send![&*alert, setMessageText: &*NSString::from_str(&title)];
        let info = "You can change this later from the padlock in the address bar.";
        let _: () = msg_send![&*alert, setInformativeText: &*NSString::from_str(info)];
        // (A page can time its request for a Return or click meant for it.)
        let allow: Retained<AnyObject> =
            msg_send![&*alert, addButtonWithTitle: ns_string!("Allow")];
        crate::http_auth::not_at_once_in(allow, &alert, &window);
        let _: *mut AnyObject = msg_send![&*alert, addButtonWithTitle: ns_string!("Don’t Allow")];
        let _: () = msg_send![&*alert, setShowsSuppressionButton: true];
        let check: Option<Retained<AnyObject>> = msg_send![&*alert, suppressionButton];
        if let Some(check) = &check {
            let _: () = msg_send![&**check, setTitle: ns_string!("Remember for this site")];
            let _: () = msg_send![&**check, setState: 1isize];
        }
        let pending = Cell::new(Some(done));
        let on_end = RcBlock::new(move |response: isize| {
            let allowed = response == 1000; // NSAlertFirstButtonReturn
            let remember = check.as_ref().is_some_and(|c| {
                let state: isize = unsafe { msg_send![&**c, state] };
                state == 1 // NSControlStateValueOn
            });
            // (Neither button: `abort_sheets` — not the user's answer.)
            if remember && matches!(response, 1000 | 1001) {
                if let Some(hk) = hooks() {
                    (hk.remember_permission)(&label, &host, what, allowed, private);
                }
            }
            if let Some(done) = pending.take() {
                done(allowed);
            }
        });
        let _: () = msg_send![
            &*alert,
            beginSheetModalForWindow: &*window,
            completionHandler: &*on_end
        ];
    }

    type MediaImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut WKWebView,
        *mut AnyObject,
        *mut AnyObject,
        isize,
        *mut Block<dyn Fn(isize)>,
    );
    type GeoOriginImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut WKWebView,
        *mut AnyObject,
        *mut AnyObject,
        *mut Block<dyn Fn(isize)>,
    );
    type GeoFrameImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut WKWebView,
        *mut AnyObject,
        *mut Block<dyn Fn(Bool)>,
    );

    const GRANT: isize = 1; // WKPermissionDecisionGrant
    const DENY: isize = 2; // WKPermissionDecisionDeny

    unsafe extern "C-unwind" fn media_permission(
        _this: *mut AnyObject,
        _sel: Sel,
        view: *mut WKWebView,
        origin: *mut AnyObject,
        _frame: *mut AnyObject,
        kind: isize,
        handler: *mut Block<dyn Fn(isize)>,
    ) {
        let Some(handler) = handler.as_ref().map(|h| h.copy()) else {
            return;
        };
        let Some(view) = view.as_ref() else {
            handler.call((DENY,));
            return;
        };
        // WKMediaCaptureType: 0 camera, 1 microphone, 2 both.
        let what = match kind {
            0 => Permission::Camera,
            1 => Permission::Microphone,
            _ => Permission::CameraAndMicrophone,
        };
        let host = origin_host(origin);
        decide_permission(
            view,
            host,
            what,
            Box::new(move |ok| handler.call((if ok { GRANT } else { DENY },))),
        );
    }

    unsafe extern "C-unwind" fn geo_permission_origin(
        _this: *mut AnyObject,
        _sel: Sel,
        view: *mut WKWebView,
        origin: *mut AnyObject,
        _frame: *mut AnyObject,
        handler: *mut Block<dyn Fn(isize)>,
    ) {
        let Some(handler) = handler.as_ref().map(|h| h.copy()) else {
            return;
        };
        let Some(view) = view.as_ref() else {
            handler.call((DENY,));
            return;
        };
        let host = origin_host(origin);
        decide_permission(
            view,
            host,
            Permission::Location,
            Box::new(move |ok| handler.call((if ok { GRANT } else { DENY },))),
        );
    }

    unsafe extern "C-unwind" fn geo_permission_frame(
        _this: *mut AnyObject,
        _sel: Sel,
        view: *mut WKWebView,
        frame: *mut AnyObject,
        handler: *mut Block<dyn Fn(Bool)>,
    ) {
        let Some(handler) = handler.as_ref().map(|h| h.copy()) else {
            return;
        };
        let Some(view) = view.as_ref() else {
            handler.call((Bool::NO,));
            return;
        };
        let host = frame_host(frame);
        decide_permission(
            view,
            host,
            Permission::Location,
            Box::new(move |ok| handler.call((Bool::new(ok),))),
        );
    }

    // ---- downloads ----------------------------------------------------------
    //
    // WebKit hands a navigation that turns into a download to the
    // navigation delegate (`…didBecomeDownload:`). wry's version gives it
    // its own delegate, which only reports start and finish. We take those
    // two methods over and give every download *our* delegate instead:
    // progress, cancel, resume after failure, and "ask where to save".

    thread_local! {
        static DL_HOOKS: RefCell<Option<Rc<DownloadHooks>>> = const { RefCell::new(None) };
        /// id → live WKDownload.
        static DL_LIVE: RefCell<HashMap<u64, Retained<AnyObject>>> = RefCell::new(HashMap::new());
        /// WKDownload address → id.
        static DL_IDS: RefCell<HashMap<usize, u64>> = RefCell::new(HashMap::new());
        /// id → resume data of a failed / cancelled download.
        static DL_RESUME: RefCell<HashMap<u64, Retained<AnyObject>>> = RefCell::new(HashMap::new());
        static DL_DELEGATE: RefCell<Option<Retained<DownloadDelegate>>> = const { RefCell::new(None) };
        static DL_NEXT: Cell<u64> = const { Cell::new(1) };
        /// id → the data store of the view it started in.
        static DL_STORE: RefCell<HashMap<u64, StoreKind>> = RefCell::new(HashMap::new());
        /// id → the tab or pop-up it started in, and whether that has never
        /// shown a page.
        static DL_FROM: RefCell<HashMap<u64, (String, bool)>> = RefCell::new(HashMap::new());
    }

    fn dl_hooks() -> Option<Rc<DownloadHooks>> {
        DL_HOOKS.with(|h| h.borrow().clone())
    }

    /// Set the download manager's callbacks (once, at startup).
    pub fn set_download_hooks(hooks: DownloadHooks) {
        DL_HOOKS.with(|h| *h.borrow_mut() = Some(Rc::new(hooks)));
    }

    /// Next free download id (ids continue across launches via `start_id`).
    pub fn set_download_start_id(next: u64) {
        DL_NEXT.with(|n| n.set(next.max(n.get())));
    }

    pub struct DownloadDelegateIvars;

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = objc2::MainThreadOnly]
        #[name = "FoxliteDownloadDelegate"]
        #[ivars = DownloadDelegateIvars]
        pub struct DownloadDelegate;

        impl DownloadDelegate {
            #[unsafe(method(download:decideDestinationUsingResponse:suggestedFilename:completionHandler:))]
            fn decide_destination(
                &self,
                download: &AnyObject,
                response: &AnyObject,
                suggested: &NSString,
                handler: &Block<dyn Fn(*mut objc2_foundation::NSURL)>,
            ) {
                unsafe { decide_destination(download, response, suggested, handler) }
            }

            #[unsafe(method(downloadDidFinish:))]
            fn did_finish(&self, download: &AnyObject) {
                if let Some(id) = forget_download(download) {
                    if let Some(h) = dl_hooks() {
                        (h.finished)(id);
                    }
                }
            }

            #[unsafe(method(download:didFailWithError:resumeData:))]
            fn did_fail(&self, download: &AnyObject, error: &NSError, resume: *mut AnyObject) {
                crate::dbg_log!("download failed: {}", error.localizedDescription());
                if let Some(id) = forget_download(download) {
                    let resumable = unsafe { Retained::retain(resume) }.map(|data| {
                        DL_RESUME.with(|r| r.borrow_mut().insert(id, data));
                    });
                    if let Some(h) = dl_hooks() {
                        (h.failed)(id, resumable.is_some());
                    }
                }
            }
        }

        unsafe impl NSObjectProtocol for DownloadDelegate {}
    );

    fn download_delegate() -> Option<Retained<DownloadDelegate>> {
        DL_DELEGATE.with(|d| {
            let mut d = d.borrow_mut();
            if d.is_none() {
                let mtm = MainThreadMarker::new()?;
                let this = mtm
                    .alloc::<DownloadDelegate>()
                    .set_ivars(DownloadDelegateIvars);
                let obj: Retained<DownloadDelegate> = unsafe { msg_send![super(this), init] };
                *d = Some(obj);
            }
            d.clone()
        })
    }

    /// Is a download that started in tab `label` still running?
    pub fn downloading(label: &str) -> bool {
        DL_FROM.with(|m| m.borrow().values().any(|(from, _)| from == label))
    }

    /// Where download `id` goes is settled, or it is `over`: a tab or
    /// pop-up opened only for it has nothing to show. (Not before: the save
    /// panel hangs on its window — and a private session ends with its last
    /// page, the download with it.)
    fn close_if_empty(id: u64, over: bool) {
        let private = DL_STORE.with(|s| s.borrow().get(&id).is_some_and(|s| s.private));
        if private && !over {
            return;
        }
        let empty = DL_FROM.with(|m| {
            let mut m = m.borrow_mut();
            let (label, empty) = m.get_mut(&id)?;
            std::mem::take(empty).then(|| label.clone())
        });
        if let (Some(label), Some(hk)) = (empty, hooks()) {
            (hk.empty_page)(&label);
        }
    }

    fn forget_download(download: &AnyObject) -> Option<u64> {
        let key = download as *const AnyObject as usize;
        let id = DL_IDS.with(|m| m.borrow_mut().remove(&key))?;
        close_if_empty(id, true);
        DL_FROM.with(|m| m.borrow_mut().remove(&id));
        DL_LIVE.with(|m| m.borrow_mut().remove(&id));
        Some(id)
    }

    /// Take over a WKDownload (as download `id`, or a new id) that comes
    /// from a view using `store`.
    unsafe fn adopt_download(
        download: *mut AnyObject,
        id: Option<u64>,
        store: StoreKind,
    ) -> Option<u64> {
        let download = Retained::retain(download)?;
        let delegate = download_delegate()?;
        let _: () = msg_send![&*download, setDelegate: &*delegate];
        let id = id.unwrap_or_else(|| {
            DL_NEXT.with(|n| {
                let id = n.get();
                n.set(id + 1);
                id
            })
        });
        DL_IDS.with(|m| {
            m.borrow_mut()
                .insert(Retained::as_ptr(&download) as usize, id)
        });
        DL_LIVE.with(|m| m.borrow_mut().insert(id, download));
        DL_STORE.with(|s| s.borrow_mut().insert(id, store));
        Some(id)
    }

    /// Did the server say no (404, or 401 without the login)? Then what it
    /// sends is an error page, not the file. (`blob:` and `data:` answer 200
    /// or have no status at all.)
    unsafe fn refused(response: &AnyObject) -> bool {
        let http: bool = msg_send![response, isKindOfClass: class!(NSHTTPURLResponse)];
        http && {
            let status: isize = msg_send![response, statusCode];
            status >= 400
        }
    }

    unsafe fn decide_destination(
        download: &AnyObject,
        response: &AnyObject,
        suggested: &NSString,
        handler: &Block<dyn Fn(*mut objc2_foundation::NSURL)>,
    ) {
        let handler = handler.copy();
        let key = download as *const AnyObject as usize;
        let (Some(id), Some(hooks)) = (DL_IDS.with(|m| m.borrow().get(&key).copied()), dl_hooks())
        else {
            handler.call((null_mut(),));
            return;
        };
        let request: Option<Retained<AnyObject>> = msg_send![download, originalRequest];
        let url = request
            .and_then(|r| {
                let u: Option<Retained<objc2_foundation::NSURL>> = msg_send![&*r, URL];
                u
            })
            .and_then(|u| u.absoluteString())
            .map(|s| s.to_string())
            .unwrap_or_default();
        // Noted when the download was adopted; its own web view (while WebKit
        // still has it) knows better.
        let web: Option<Retained<WKWebView>> = msg_send![download, webView];
        let store = web
            .map(|w| store_kind(&w))
            .or_else(|| DL_STORE.with(|s| s.borrow().get(&id).copied()))
            .unwrap_or_default();
        if refused(response) {
            // Listed as failed, for a retry; no file, no question about one.
            let (DownloadDest::Save(path) | DownloadDest::Ask(path)) =
                (hooks.destination)(id, &url, &suggested.to_string());
            (hooks.started)(id, url, path.to_string_lossy().into_owned(), store);
            forget_download(download);
            (hooks.failed)(id, false);
            handler.call((null_mut(),));
            return;
        }
        let deliver = move |path: Option<std::path::PathBuf>| {
            let Some(path) = path else {
                handler.call((null_mut(),)); // cancels the download
                close_if_empty(id, true);
                return;
            };
            let ns = NSString::from_str(&path.to_string_lossy());
            let file: Retained<objc2_foundation::NSURL> =
                msg_send![class!(NSURL), fileURLWithPath: &*ns];
            handler.call((Retained::as_ptr(&file) as *mut objc2_foundation::NSURL,));
            close_if_empty(id, false);
        };
        match (hooks.destination)(id, &url, &suggested.to_string()) {
            DownloadDest::Save(path) => {
                (hooks.started)(id, url, path.to_string_lossy().into_owned(), store);
                deliver(Some(path));
            }
            DownloadDest::Ask(suggestion) => {
                let web: Option<Retained<AnyObject>> = msg_send![download, webView];
                let window: Option<Retained<AnyObject>> = web.and_then(|w| msg_send![&*w, window]);
                let panel: Option<Retained<AnyObject>> = msg_send![class!(NSSavePanel), savePanel];
                let (Some(window), Some(panel)) = (window, panel) else {
                    (hooks.started)(id, url, suggestion.to_string_lossy().into_owned(), store);
                    deliver(Some(suggestion));
                    return;
                };
                if let Some(dir) = suggestion.parent() {
                    let dir = NSString::from_str(&dir.to_string_lossy());
                    let dir_url: Retained<AnyObject> =
                        msg_send![class!(NSURL), fileURLWithPath: &*dir, isDirectory: true];
                    let _: () = msg_send![&*panel, setDirectoryURL: &*dir_url];
                }
                if let Some(name) = suggestion.file_name() {
                    let name = NSString::from_str(&name.to_string_lossy());
                    let _: () = msg_send![&*panel, setNameFieldStringValue: &*name];
                }
                let panel2 = panel.clone();
                let deliver = Cell::new(Some(deliver));
                let url = RefCell::new(Some(url));
                let on_end = RcBlock::new(move |response: isize| {
                    let path = (response == 1).then(|| {
                        let u: Option<Retained<objc2_foundation::NSURL>> =
                            unsafe { msg_send![&*panel2, URL] };
                        u.and_then(|u| u.path())
                            .map(|p| std::path::PathBuf::from(p.to_string()))
                    });
                    let path = path.flatten();
                    let mut to = path.clone();
                    if let (Some(p), Some(h), Some(u)) = (path, dl_hooks(), url.borrow_mut().take())
                    {
                        let shown = p.to_string_lossy().into_owned();
                        to = Some((h.place)(id, p));
                        (h.started)(id, u, shown, store);
                    }
                    if let Some(deliver) = deliver.take() {
                        deliver(to);
                    }
                });
                let _: () = msg_send![
                    &*panel,
                    beginSheetModalForWindow: &*window,
                    completionHandler: &*on_end
                ];
            }
        }
    }

    type BecomeDownloadImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut WKWebView,
        *mut AnyObject,
        *mut AnyObject,
    );

    /// Replaces wry's `webView:navigationAction:didBecomeDownload:` and
    /// `webView:navigationResponse:didBecomeDownload:`.
    unsafe extern "C-unwind" fn did_become_download(
        _this: *mut AnyObject,
        _sel: Sel,
        view: *mut WKWebView,
        _nav: *mut AnyObject,
        download: *mut AnyObject,
    ) {
        // An agent's tab doesn't download: cancelled, and reported to it.
        if let (Some(v), Some(d)) = (view.as_ref(), download.as_ref()) {
            if crate::agent::mac::is_agent_view(v) {
                let request: Option<Retained<AnyObject>> = msg_send![d, originalRequest];
                let url = request
                    .and_then(|r| {
                        let u: Option<Retained<objc2_foundation::NSURL>> = msg_send![&*r, URL];
                        u
                    })
                    .and_then(|u| u.absoluteString())
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                let _: () = msg_send![d, cancel: null_mut::<AnyObject>()];
                crate::agent::mac::refuse_download(v, &url);
                return;
            }
        }
        let store = view.as_ref().map(store_kind).unwrap_or_default();
        let id = adopt_download(download, None, store);
        if let (Some(id), Some(v)) = (id, view.as_ref()) {
            if let Some(label) = view_label(v) {
                let empty = crate::native_page::never_showed(v);
                DL_FROM.with(|m| m.borrow_mut().insert(id, (label, empty)));
            }
        }
    }

    /// The web view of tab or pop-up `label` (never another one: a download
    /// runs with its view's logins).
    pub(crate) fn view_for(label: &str) -> Option<Retained<WKWebView>> {
        let tab = OBSERVERS.with(|o| o.borrow().get(label).map(|obs| obs.ivars().view.clone()));
        tab.or_else(|| {
            POPUPS.with(|p| {
                let p = p.borrow();
                let (view, _) = p.iter().find(|(_, l)| l == label)?;
                view.load()
            })
        })
    }

    /// A tab web view to run a retried download in (`StoreKind::retry_in`).
    fn view_like(store: StoreKind) -> Option<Retained<WKWebView>> {
        let mut views: Vec<Retained<WKWebView>> = OBSERVERS.with(|o| {
            let o = o.borrow();
            o.values().map(|obs| obs.ivars().view.clone()).collect()
        });
        let kinds: Vec<StoreKind> = views.iter().map(|v| store_kind(v)).collect();
        store.retry_in(&kinds).map(|i| views.swap_remove(i))
    }

    /// Download `url` (context menu "Download Linked File / Image").
    pub fn start_download_in(label: &str, url: &str) {
        let Some(view) = view_for(label) else { return };
        unsafe { request_download(&view, url, None, store_kind(&view)) };
    }

    /// Let `view` download `url`: again as download `id`, or as a new one.
    pub(crate) unsafe fn request_download(
        view: &WKWebView,
        url: &str,
        id: Option<u64>,
        store: StoreKind,
    ) {
        let ns = NSString::from_str(url);
        let nsurl: Option<Retained<objc2_foundation::NSURL>> =
            msg_send![class!(NSURL), URLWithString: &*ns];
        let Some(nsurl) = nsurl else { return };
        let request: Retained<AnyObject> = msg_send![class!(NSURLRequest), requestWithURL: &*nsurl];
        let from = view_label(view).filter(|_| id.is_none());
        let done = RcBlock::new(move |download: *mut AnyObject| {
            let new = took_over(download, id, store);
            if let (Some(new), Some(from)) = (new, &from) {
                DL_FROM.with(|m| m.borrow_mut().insert(new, (from.clone(), false)));
            }
        });
        let _: () = msg_send![
            view,
            startDownloadUsingRequest: &*request,
            completionHandler: &*done
        ];
    }

    /// A download asked for by [`request_download`] or resumed is there.
    unsafe fn took_over(
        download: *mut AnyObject,
        id: Option<u64>,
        store: StoreKind,
    ) -> Option<u64> {
        let adopted = adopt_download(download, id, store)?;
        if let (Some(id), Some(h)) = (id, dl_hooks()) {
            (h.resumed)(id);
        }
        Some(adopted)
    }

    /// Retry download `id`: resume where it stopped when WebKit kept resume
    /// data, else start over from `url` — in a view with the same `store` as
    /// the one it started in. False: no such tab is open.
    pub fn retry_download(id: u64, url: &str, store: StoreKind) -> bool {
        let Some(view) = view_like(store) else {
            crate::dbg_log!("download {id}: no tab to retry it in ({store:?})");
            return false;
        };
        let resume = DL_RESUME.with(|r| r.borrow_mut().remove(&id));
        unsafe {
            let Some(data) = resume else {
                request_download(&view, url, Some(id), store);
                return true;
            };
            let done = RcBlock::new(move |download: *mut AnyObject| {
                took_over(download, Some(id), store);
            });
            let _: () = msg_send![
                &*view,
                resumeDownloadFromResumeData: &*data,
                completionHandler: &*done
            ];
        }
        true
    }

    /// A folder picker (Settings ▸ General ▸ Downloads). App-modal; returns the path.
    pub fn choose_folder() -> Option<String> {
        unsafe {
            let panel: Option<Retained<AnyObject>> = msg_send![class!(NSOpenPanel), openPanel];
            let panel = panel?;
            let _: () = msg_send![&*panel, setCanChooseFiles: false];
            let _: () = msg_send![&*panel, setCanChooseDirectories: true];
            let _: () = msg_send![&*panel, setCanCreateDirectories: true];
            let _: () = msg_send![&*panel, setPrompt: ns_string!("Use Folder")];
            let response: isize = msg_send![&*panel, runModal];
            if response != 1 {
                return None;
            }
            let url: Option<Retained<objc2_foundation::NSURL>> = msg_send![&*panel, URL];
            url.and_then(|u| u.path()).map(|p| p.to_string())
        }
    }

    /// "Edit Bookmark" as a sheet on `webview`'s window: name + address
    /// fields. `done(Some((name, address)))` on Save, `done(None)` on Cancel.
    pub fn edit_bookmark_sheet(
        window: &tauri::Window,
        title: String,
        url: String,
        done: super::EditBookmarkDone,
    ) {
        let Ok(ns_window) = window.ns_window() else {
            done(None);
            return;
        };
        unsafe {
            let window = &*(ns_window as *mut AnyObject);
            let alert: Option<Retained<AnyObject>> = msg_send![class!(NSAlert), new];
            let Some(alert) = alert else {
                done(None);
                return;
            };
            let _: () = msg_send![&*alert, setMessageText: ns_string!("Edit Bookmark")];
            let _: *mut AnyObject = msg_send![&*alert, addButtonWithTitle: ns_string!("Save")];
            let _: *mut AnyObject = msg_send![&*alert, addButtonWithTitle: ns_string!("Cancel")];
            let field = |text: &str,
                         placeholder: &NSString,
                         y: f64|
             -> Option<Retained<AnyObject>> {
                let f: Option<Retained<AnyObject>> =
                    msg_send![class!(NSTextField), textFieldWithString: &*NSString::from_str(text)];
                let f = f?;
                let frame = NSRect::new(NSPoint::new(0.0, y), NSSize::new(320.0, 24.0));
                let _: () = msg_send![&*f, setFrame: frame];
                let _: () = msg_send![&*f, setPlaceholderString: placeholder];
                Some(f)
            };
            let (Some(name), Some(address)) = (
                field(&title, ns_string!("Name"), 32.0),
                field(&url, ns_string!("Address"), 0.0),
            ) else {
                done(None);
                return;
            };
            let box_frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(320.0, 56.0));
            let container: Retained<AnyObject> =
                msg_send![msg_send![class!(NSView), alloc], initWithFrame: box_frame];
            let _: () = msg_send![&*container, addSubview: &*name];
            let _: () = msg_send![&*container, addSubview: &*address];
            let _: () = msg_send![&*alert, setAccessoryView: &*container];
            let read = |f: &Retained<AnyObject>| -> String {
                let s: Option<Retained<NSString>> = msg_send![&**f, stringValue];
                s.map(|s| s.to_string()).unwrap_or_default()
            };
            let pending = Cell::new(Some(done));
            let on_end = RcBlock::new(move |response: isize| {
                let result = (response == 1000).then(|| (read(&name), read(&address)));
                if let Some(done) = pending.take() {
                    done(result);
                }
            });
            let _: () = msg_send![
                &*alert,
                beginSheetModalForWindow: window,
                completionHandler: &*on_end
            ];
        }
    }

    /// Read a property list (Safari's Bookmarks.plist) as JSON. Strings,
    /// numbers, booleans, arrays and dictionaries; data and dates are left
    /// out.
    pub fn read_plist(path: &std::path::Path) -> Option<serde_json::Value> {
        unsafe fn convert(obj: &AnyObject, depth: usize) -> serde_json::Value {
            use serde_json::Value;
            if depth > 64 {
                return Value::Null;
            }
            let is = |cls: &AnyClass| -> bool { msg_send![obj, isKindOfClass: cls] };
            if is(class!(NSString)) {
                let s = &*(obj as *const AnyObject as *const NSString);
                return Value::String(s.to_string());
            }
            if is(class!(NSNumber)) {
                let d: f64 = msg_send![obj, doubleValue];
                return serde_json::Number::from_f64(d).map_or(Value::Null, Value::Number);
            }
            if is(class!(NSArray)) {
                let n: usize = msg_send![obj, count];
                return Value::Array(
                    (0..n)
                        .map(|i| {
                            let item: *mut AnyObject = msg_send![obj, objectAtIndex: i];
                            item.as_ref().map_or(Value::Null, |o| convert(o, depth + 1))
                        })
                        .collect(),
                );
            }
            if is(class!(NSDictionary)) {
                let keys: Retained<AnyObject> = msg_send![obj, allKeys];
                let n: usize = msg_send![&*keys, count];
                let mut map = serde_json::Map::new();
                for i in 0..n {
                    let key: *mut AnyObject = msg_send![&*keys, objectAtIndex: i];
                    let Some(key) = key.as_ref() else { continue };
                    let is_str: bool = msg_send![key, isKindOfClass: class!(NSString)];
                    if !is_str {
                        continue;
                    }
                    let value: *mut AnyObject = msg_send![obj, objectForKey: key];
                    let k = (*(key as *const AnyObject as *const NSString)).to_string();
                    map.insert(
                        k,
                        value
                            .as_ref()
                            .map_or(Value::Null, |v| convert(v, depth + 1)),
                    );
                }
                return Value::Object(map);
            }
            Value::Null
        }
        unsafe {
            let p = NSString::from_str(&path.to_string_lossy());
            let dict: Option<Retained<AnyObject>> =
                msg_send![class!(NSDictionary), dictionaryWithContentsOfFile: &*p];
            dict.map(|d| convert(&d, 0))
        }
    }

    /// App-modal save panel; returns the chosen path.
    pub fn save_file_dialog(name: &str) -> Option<String> {
        unsafe {
            let panel: Option<Retained<AnyObject>> = msg_send![class!(NSSavePanel), savePanel];
            let panel = panel?;
            let _: () = msg_send![&*panel, setNameFieldStringValue: &*NSString::from_str(name)];
            let response: isize = msg_send![&*panel, runModal];
            if response != 1 {
                return None;
            }
            let url: Option<Retained<objc2_foundation::NSURL>> = msg_send![&*panel, URL];
            url.and_then(|u| u.path()).map(|p| p.to_string())
        }
    }

    /// App-modal open panel for one file of the given types (none = any);
    /// returns its path.
    pub fn open_file_dialog(types: &[&str]) -> Option<String> {
        unsafe {
            let panel: Option<Retained<AnyObject>> = msg_send![class!(NSOpenPanel), openPanel];
            let panel = panel?;
            let _: () = msg_send![&*panel, setCanChooseFiles: true];
            let _: () = msg_send![&*panel, setCanChooseDirectories: false];
            // (Old, but it takes plain names; without it, any file can be picked.)
            let set = sel!(setAllowedFileTypes:);
            let can: bool = msg_send![&*panel, respondsToSelector: set];
            if can && !types.is_empty() {
                let types: Vec<_> = types.iter().map(|t| NSString::from_str(t)).collect();
                let types = objc2_foundation::NSArray::from_retained_slice(&types);
                let _: () = msg_send![&*panel, setAllowedFileTypes: &*types];
            }
            let response: isize = msg_send![&*panel, runModal];
            if response != 1 {
                return None;
            }
            let url: Option<Retained<objc2_foundation::NSURL>> = msg_send![&*panel, URL];
            url.and_then(|u| u.path()).map(|p| p.to_string())
        }
    }

    /// Cancel download `id` (WebKit keeps resume data → "Retry" resumes).
    pub fn cancel_download(id: u64) {
        let Some(download) = DL_LIVE.with(|m| m.borrow().get(&id).cloned()) else {
            return;
        };
        // WebKit doesn't report an explicit cancel through the delegate's
        // failure callback: finish the bookkeeping here.
        let gone = download.clone();
        let done = RcBlock::new(move |data: *mut AnyObject| {
            let resumable = unsafe { Retained::retain(data) }
                .map(|data| DL_RESUME.with(|r| r.borrow_mut().insert(id, data)))
                .is_some();
            if forget_download(&gone).is_some() {
                if let Some(h) = dl_hooks() {
                    (h.failed)(id, resumable);
                }
            }
        });
        unsafe {
            let _: () = msg_send![&*download, cancel: &*done];
        }
    }

    /// (id, bytes so far, expected bytes or -1) of every running download.
    pub fn download_progress() -> Vec<(u64, i64, i64)> {
        DL_LIVE.with(|m| {
            m.borrow()
                .iter()
                .map(|(id, d)| unsafe {
                    let p: Option<Retained<AnyObject>> = msg_send![&**d, progress];
                    let (done, total) = p
                        .map(|p| {
                            let done: i64 = msg_send![&*p, completedUnitCount];
                            let total: i64 = msg_send![&*p, totalUnitCount];
                            (done, total)
                        })
                        .unwrap_or((0, -1));
                    (*id, done, total)
                })
                .collect()
        })
    }

    /// Take over wry's download handling on its navigation-delegate class.
    pub(crate) unsafe fn install_download_hooks(nav_class: *mut AnyClass) {
        for sel in [
            sel!(webView:navigationAction:didBecomeDownload:),
            sel!(webView:navigationResponse:didBecomeDownload:),
        ] {
            objc2::ffi::class_replaceMethod(
                nav_class,
                sel,
                std::mem::transmute::<BecomeDownloadImp, Imp>(
                    did_become_download as BecomeDownloadImp,
                ),
                c"v@:@@@".as_ptr(),
            );
        }
        crate::dbg_log!("page hooks: download manager installed");
    }

    // ---- find in page -------------------------------------------------------
    //
    // WebKit's own find (what Safari uses — `_findString:options:maxCount:`
    // and a find delegate): highlights every match, scrolls to and bounces
    // the current one, and reports "match i of n".

    thread_local! {
        static FIND_DELEGATE: RefCell<Option<Retained<FindDelegate>>> = const { RefCell::new(None) };
        static FIND_HOOK: RefCell<Option<super::FindHook>> = const { RefCell::new(None) };
    }

    // _WKFindOptions
    const FIND_CASE_INSENSITIVE: usize = 1 << 0;
    const FIND_BACKWARDS: usize = 1 << 3;
    const FIND_WRAP_AROUND: usize = 1 << 4;
    const FIND_SHOW_FIND_INDICATOR: usize = 1 << 6;
    const FIND_SHOW_HIGHLIGHT: usize = 1 << 7;
    const FIND_DETERMINE_MATCH_INDEX: usize = 1 << 9;
    const FIND_MAX: usize = 1000;

    pub struct FindDelegateIvars;

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = objc2::MainThreadOnly]
        #[name = "FoxliteFindDelegate"]
        #[ivars = FindDelegateIvars]
        pub struct FindDelegate;

        impl FindDelegate {
            #[unsafe(method(_webView:didFindMatches:forString:withMatchIndex:))]
            fn did_find(&self, view: &WKWebView, matches: usize, _string: &NSString, index: isize) {
                report_find(view, matches, index);
            }

            #[unsafe(method(_webView:didFailToFindString:))]
            fn did_fail(&self, view: &WKWebView, _string: &NSString) {
                report_find(view, 0, -1);
            }
        }

        unsafe impl NSObjectProtocol for FindDelegate {}
    );

    fn report_find(view: &WKWebView, matches: usize, index: isize) {
        if let Some(label) = label_of(view) {
            FIND_HOOK.with(|h| {
                if let Some(h) = h.borrow().as_ref() {
                    h(&label, matches, index);
                }
            });
        }
    }

    /// Where find results go: (tab label, matches, current index or -1).
    pub fn set_find_hook(hook: super::FindHook) {
        FIND_HOOK.with(|h| *h.borrow_mut() = Some(hook));
    }

    /// Find `query` in the page (next match, or previous with `backwards`).
    /// Returns false where WebKit's find isn't available (caller falls back).
    pub fn find(webview: &Webview, query: String, backwards: bool) -> bool {
        let out = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let o = out.clone();
        with_view(webview, move |v| unsafe {
            if !v.respondsToSelector(sel!(_findString:options:maxCount:))
                || !v.respondsToSelector(sel!(_setFindDelegate:))
            {
                return;
            }
            let delegate = FIND_DELEGATE.with(|d| {
                let mut d = d.borrow_mut();
                if d.is_none() {
                    let mtm = MainThreadMarker::new()?;
                    let this = mtm.alloc::<FindDelegate>().set_ivars(FindDelegateIvars);
                    let obj: Retained<FindDelegate> = msg_send![super(this), init];
                    *d = Some(obj);
                }
                d.clone()
            });
            let Some(delegate) = delegate else { return };
            let _: () = msg_send![v, _setFindDelegate: &*delegate];
            let mut options = FIND_CASE_INSENSITIVE
                | FIND_WRAP_AROUND
                | FIND_SHOW_FIND_INDICATOR
                | FIND_SHOW_HIGHLIGHT
                | FIND_DETERMINE_MATCH_INDEX;
            if backwards {
                options |= FIND_BACKWARDS;
            }
            let q = NSString::from_str(&query);
            let _: () = msg_send![v, _findString: &*q, options: options, maxCount: FIND_MAX];
            o.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        out.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Remove find highlights (find bar closed).
    pub fn find_done(webview: &Webview) {
        with_view(webview, |v| unsafe {
            if v.respondsToSelector(sel!(_hideFindUI)) {
                let _: () = msg_send![v, _hideFindUI];
            }
        });
    }

    // ---- link status bubble + context menu --------------------------------
    //
    // WebKit tells the UI delegate what the mouse is over (a private method
    // Safari uses for its status bar). We keep the last link / image per tab
    // — the context menu needs them — and show the link's URL in a small
    // native bubble at the page's bottom-left, so you can see where a link
    // really goes before clicking it.

    thread_local! {
        /// Tab label → (link URL, image URL) under the mouse.
        static HOVER: RefCell<HashMap<String, (String, String)>> = RefCell::new(HashMap::new());
        /// Superview (window content view) address → its status bubble.
        static BUBBLES: RefCell<HashMap<usize, Retained<AnyObject>>> = RefCell::new(HashMap::new());
        /// Keeps the context-menu items' target alive (NSMenuItem.target is weak).
        static MENU_TARGET: RefCell<Option<Retained<MenuTarget>>> = const { RefCell::new(None) };
    }

    /// WKWebView's own `willOpenMenu:withEvent:` (ours runs after it).
    static SUPER_WILL_OPEN_MENU: OnceLock<MenuImp> = OnceLock::new();

    type HoverImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut WKWebView,
        *mut AnyObject,
        usize,
        *mut AnyObject,
    );
    type MenuImp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject);

    unsafe fn url_string(obj: &AnyObject, getter: Sel) -> String {
        let responds: bool = msg_send![obj, respondsToSelector: getter];
        if !responds {
            return String::new();
        }
        let u: Option<Retained<objc2_foundation::NSURL>> = msg_send![obj, performSelector: getter];
        u.and_then(|u| u.absoluteString())
            .map(|s| s.to_string())
            .unwrap_or_default()
    }

    unsafe extern "C-unwind" fn mouse_over(
        _this: *mut AnyObject,
        _sel: Sel,
        view: *mut WKWebView,
        hit: *mut AnyObject,
        _flags: usize,
        _user_info: *mut AnyObject,
    ) {
        let Some(view) = view.as_ref() else {
            return;
        };
        let (link, image) = match hit.as_ref() {
            Some(hit) => (
                url_string(hit, sel!(absoluteLinkURL)),
                url_string(hit, sel!(absoluteImageURL)),
            ),
            None => (String::new(), String::new()),
        };
        if let Some(label) = label_of(view) {
            HOVER.with(|h| h.borrow_mut().insert(label, (link.clone(), image)));
        }
        show_bubble(view, &crate::url_util::shown_link(&link));
    }

    /// Show `text` in the window's status bubble over `page`'s bottom-left
    /// corner (hide it when empty).
    unsafe fn show_bubble(page: &WKWebView, text: &str) {
        let text = &*crate::url_util::without_login(text);
        let Some(superview) = page.superview() else {
            return;
        };
        let key = Retained::as_ptr(&superview) as usize;
        let bubble = BUBBLES.with(|b| b.borrow().get(&key).cloned());
        if text.is_empty() {
            if let Some(b) = bubble {
                let _: () = msg_send![&*b, setHidden: true];
            }
            return;
        }
        let bubble = match bubble {
            Some(b) => b,
            None => {
                let b: Option<Retained<AnyObject>> =
                    msg_send![class!(NSTextField), labelWithString: ns_string!("")];
                let Some(b) = b else { return };
                let font: Option<Retained<AnyObject>> =
                    msg_send![class!(NSFont), systemFontOfSize: 11.5f64];
                if let Some(font) = font {
                    let _: () = msg_send![&*b, setFont: &*font];
                }
                // Truncate long URLs in the middle (host and end stay).
                let _: () = msg_send![&*b, setLineBreakMode: 5isize];
                let _: () = msg_send![&*b, setDrawsBackground: true];
                let bg: Retained<AnyObject> = msg_send![class!(NSColor), windowBackgroundColor];
                let _: () = msg_send![&*b, setBackgroundColor: &*bg];
                let fg: Retained<AnyObject> = msg_send![class!(NSColor), secondaryLabelColor];
                let _: () = msg_send![&*b, setTextColor: &*fg];
                let _: () = msg_send![&*b, setWantsLayer: true];
                let layer: *mut AnyObject = msg_send![&*b, layer];
                if !layer.is_null() {
                    let _: () = msg_send![layer, setCornerRadius: 6.0f64];
                    let _: () = msg_send![layer, setMasksToBounds: true];
                }
                BUBBLES.with(|m| m.borrow_mut().insert(key, b.clone()));
                b
            }
        };
        let _: () = msg_send![&*bubble, setStringValue: &*NSString::from_str(&format!(" {text} "))];
        let _: () = msg_send![&*bubble, sizeToFit];
        let page_frame: NSRect = msg_send![page, frame];
        let fitted: NSRect = msg_send![&*bubble, frame];
        let size = fitted.size;
        let w = size.width.min(page_frame.size.width * 0.6).max(40.0);
        let frame = NSRect::new(
            NSPoint::new(page_frame.origin.x + 6.0, page_frame.origin.y + 6.0),
            NSSize::new(w, size.height + 4.0),
        );
        let _: () = msg_send![&*bubble, setFrame: frame];
        // Above the page (a tab created later would otherwise cover it).
        let on_top = superview.subviews().lastObject().is_some_and(|last| {
            std::ptr::eq(&*last as *const NSView as *const AnyObject, &*bubble)
        });
        if !on_top {
            let _: () = msg_send![&*superview, addSubview: &*bubble];
        }
        let _: () = msg_send![&*bubble, setHidden: false];
    }

    /// Hide the status bubble (the page under it went away).
    pub fn hide_status_bubble(webview: &Webview) {
        with_view(webview, |v| unsafe { show_bubble(v, "") });
    }

    pub struct MenuTargetIvars;

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = objc2::MainThreadOnly]
        #[name = "FoxliteMenuTarget"]
        #[ivars = MenuTargetIvars]
        pub struct MenuTarget;

        impl MenuTarget {
            /// Represented object: "label\nurl".
            #[unsafe(method(openLinkInNewWindow:))]
            fn open_in_window(&self, item: &AnyObject) {
                menu_link_action(item, false);
            }

            #[unsafe(method(openLinkInPrivateTab:))]
            fn open_in_private(&self, item: &AnyObject) {
                menu_link_action(item, true);
            }

            #[unsafe(method(openLinkInNewTab:))]
            fn open_in_tab(&self, item: &AnyObject) {
                if let (Some((label, url)), Some(hk)) = (unsafe { represented(item) }, hooks()) {
                    (hk.open_link)(&label, url, false);
                }
            }

            #[unsafe(method(searchSelection:))]
            fn search_selection(&self, item: &AnyObject) {
                let label = unsafe { represented(item) }.map(|(label, _)| label);
                let view = label.as_deref().and_then(view_for);
                let text = view.and_then(|v| unsafe { selected_text(&v) });
                if let (Some(label), Some(text), Some(hk)) = (label, text, hooks()) {
                    (hk.search)(&label, text);
                }
            }

            #[unsafe(method(openLinkInSplitView:))]
            fn open_in_split(&self, item: &AnyObject) {
                if let (Some((label, url)), Some(hk)) = (unsafe { represented(item) }, hooks()) {
                    (hk.open_link_split)(&label, url);
                }
            }

            #[unsafe(method(downloadURL:))]
            fn download_url(&self, item: &AnyObject) {
                if let Some((label, url)) = unsafe { represented(item) } {
                    start_download_in(&label, &url);
                }
            }

            #[unsafe(method(translatePage:))]
            fn translate_page(&self, item: &AnyObject) {
                if let Some((label, _)) = unsafe { represented(item) } {
                    TRANSLATE_HOOK.with(|t| {
                        if let Some((_, run)) = t.borrow().as_ref() {
                            run(&label);
                        }
                    });
                }
            }
        }

        unsafe impl NSObjectProtocol for MenuTarget {}
    );

    /// "Translate Page" in the page context menu: (offer it for this tab
    /// label?, translate that tab).
    type TranslateHook = (Box<dyn Fn(&str) -> bool>, Box<dyn Fn(&str)>);

    thread_local! {
        static TRANSLATE_HOOK: RefCell<Option<TranslateHook>> = const { RefCell::new(None) };
    }

    /// Wire the context menu's "Translate Page" (main thread, once). `run`
    /// is called inside the menu's action — defer real work.
    pub fn set_translate_hook(available: Box<dyn Fn(&str) -> bool>, run: Box<dyn Fn(&str)>) {
        TRANSLATE_HOOK.with(|t| *t.borrow_mut() = Some((available, run)));
    }

    /// Add "Translate Page" above "Inspect Element" (or at the end).
    unsafe fn add_translate_item(menu: &AnyObject, label: &str) {
        let Some(item) = menu_item("Translate Page", sel!(translatePage:), label, "") else {
            return;
        };
        let items: Retained<objc2_foundation::NSArray<AnyObject>> = msg_send![menu, itemArray];
        let is_sep = |i: &AnyObject| -> bool { msg_send![i, isSeparatorItem] };
        let inspect = items.iter().position(|i| {
            let id: Option<Retained<NSString>> = msg_send![&*i, identifier];
            id.is_some_and(|s| s.to_string() == "WKMenuItemIdentifierInspectElement")
        });
        let at = inspect.unwrap_or(items.len());
        let separator = || -> Retained<AnyObject> { msg_send![class!(NSMenuItem), separatorItem] };
        let mut at = at as isize;
        if at > 0 && !is_sep(&items.objectAtIndex(at as usize - 1)) {
            let _: () = msg_send![menu, insertItem: &*separator(), atIndex: at];
            at += 1;
        }
        let _: () = msg_send![menu, insertItem: &*item, atIndex: at];
        if inspect.is_some() {
            let _: () = msg_send![menu, insertItem: &*separator(), atIndex: at + 1];
        }
    }

    unsafe fn represented(item: &AnyObject) -> Option<(String, String)> {
        let obj: Option<Retained<NSString>> = msg_send![item, representedObject];
        let s = obj?.to_string();
        let (label, url) = s.split_once('\n')?;
        Some((label.to_string(), url.to_string()))
    }

    fn menu_link_action(item: &AnyObject, private: bool) {
        if let (Some((label, url)), Some(hk)) = (unsafe { represented(item) }, hooks()) {
            (hk.open_link_elsewhere)(&label, url, private);
        }
    }

    /// The (lazily made, kept alive) target of our context-menu items.
    unsafe fn menu_target() -> Option<Retained<MenuTarget>> {
        MENU_TARGET.with(|t| {
            let mut t = t.borrow_mut();
            if t.is_none() {
                let mtm = MainThreadMarker::new()?;
                let this = mtm.alloc::<MenuTarget>().set_ivars(MenuTargetIvars);
                let obj: Retained<MenuTarget> = msg_send![super(this), init];
                *t = Some(obj);
            }
            t.clone()
        })
    }

    /// The text selected in `view`, in whichever frame.
    pub(crate) unsafe fn selected_text(view: &WKWebView) -> Option<String> {
        // The kind WebKit has text for.
        const STRING: &str = "NSStringPboardType";
        // A pasteboard of our own for a moment: the clipboard isn't touched.
        let board: Retained<AnyObject> = msg_send![class!(NSPasteboard), pasteboardWithUniqueName];
        let kind = NSString::from_str(STRING);
        let kinds: Retained<AnyObject> = msg_send![class!(NSArray), arrayWithObject: &*kind];
        let _: bool = msg_send![view, writeSelectionToPasteboard: &*board, types: &*kinds];
        let text: Option<Retained<NSString>> = msg_send![&*board, stringForType: &*kind];
        let _: () = msg_send![&*board, releaseGlobally];
        text.map(|t| t.to_string()).filter(|t| !t.trim().is_empty())
    }

    /// Point a WebKit menu item at our `action` for `url`.
    unsafe fn retarget(item: &AnyObject, action: Sel, label: &str, url: &str) {
        if let Some(target) = menu_target() {
            let rep = NSString::from_str(&format!("{label}\n{url}"));
            let _: () = msg_send![item, setTarget: &*target];
            let _: () = msg_send![item, setAction: action];
            let _: () = msg_send![item, setRepresentedObject: &*rep];
        }
    }

    unsafe fn menu_item(
        title: &str,
        action: Sel,
        label: &str,
        url: &str,
    ) -> Option<Retained<AnyObject>> {
        let item: Retained<AnyObject> = msg_send![
            msg_send![class!(NSMenuItem), alloc],
            initWithTitle: &*NSString::from_str(title),
            action: action,
            keyEquivalent: ns_string!("")
        ];
        let target = menu_target()?;
        let _: () = msg_send![&*item, setTarget: &*target];
        let rep = NSString::from_str(&format!("{label}\n{url}"));
        let _: () = msg_send![&*item, setRepresentedObject: &*rep];
        Some(item)
    }

    /// WebKit's page context menu, adjusted for a tabbed browser
    /// ([`adjust_menu`]).
    unsafe extern "C-unwind" fn will_open_menu(
        this: *mut AnyObject,
        sel: Sel,
        menu: *mut AnyObject,
        event: *mut AnyObject,
    ) {
        if let Some(orig) = SUPER_WILL_OPEN_MENU.get() {
            orig(this, sel, menu, event);
        }
        let (Some(view), Some(menu)) = ((this as *mut WKWebView).as_ref(), menu.as_ref()) else {
            return;
        };
        let Some(label) = label_of(view) else {
            return; // not a tab (the chrome UI)
        };
        adjust_menu(menu, &label);
    }

    /// "…in New Window" items open tabs here, so they say "…in New Tab", and
    /// a link's or picture's stays behind the page; links also get "Open Link
    /// in New Window" / "Open Link in Private Tab"; "Download Linked File" /
    /// "Download Image" go through our download manager; "Search with …" uses
    /// the owner's engine, in a tab here (WebKit's would open Safari).
    pub(crate) unsafe fn adjust_menu(menu: &AnyObject, label: &str) {
        let (link, image) = HOVER.with(|h| h.borrow().get(label).cloned().unwrap_or_default());
        let items: Retained<objc2_foundation::NSArray<AnyObject>> = msg_send![menu, itemArray];
        let mut inserts: Vec<(usize, Retained<AnyObject>)> = Vec::new();
        for (i, item) in items.iter().enumerate() {
            let id: Option<Retained<NSString>> = msg_send![&*item, identifier];
            let id = id.map(|s| s.to_string()).unwrap_or_default();
            let rename = |t: &str| {
                let _: () = msg_send![&*item, setTitle: &*NSString::from_str(t)];
            };
            match id.as_str() {
                "WKMenuItemIdentifierOpenLinkInNewWindow" => {
                    rename("Open Link in New Tab");
                    if link.starts_with("http") {
                        retarget(&item, sel!(openLinkInNewTab:), label, &link);
                        // Beside this page (`split::open_link`).
                        if let Some(s) = menu_item(
                            "Open Link in Split View",
                            sel!(openLinkInSplitView:),
                            label,
                            &link,
                        ) {
                            inserts.push((i + 1, s));
                        }
                        if let Some(w) = menu_item(
                            "Open Link in New Window",
                            sel!(openLinkInNewWindow:),
                            label,
                            &link,
                        ) {
                            inserts.push((i + 1, w));
                        }
                        if let Some(p) = menu_item(
                            "Open Link in Private Tab",
                            sel!(openLinkInPrivateTab:),
                            label,
                            &link,
                        ) {
                            inserts.push((i + 1, p));
                        }
                    }
                }
                "WKMenuItemIdentifierOpenImageInNewWindow" => {
                    rename("Open Image in New Tab");
                    if image.starts_with("http") {
                        retarget(&item, sel!(openLinkInNewTab:), label, &image);
                    }
                }
                "WKMenuItemIdentifierSearchWeb" => {
                    if let Some(hk) = hooks() {
                        rename(&format!("Search with {}", (hk.search_engine)()));
                        retarget(&item, sel!(searchSelection:), label, "");
                    }
                }
                "WKMenuItemIdentifierOpenMediaInNewWindow" => rename("Open Video in New Tab"),
                "WKMenuItemIdentifierOpenFrameInNewWindow" => rename("Open Frame in New Tab"),
                "WKMenuItemIdentifierDownloadLinkedFile" if link.starts_with("http") => {
                    retarget(&item, sel!(downloadURL:), label, &link)
                }
                "WKMenuItemIdentifierDownloadImage" if image.starts_with("http") => {
                    retarget(&item, sel!(downloadURL:), label, &image)
                }
                _ => {}
            }
        }
        // Insert back to front so earlier indices stay valid; the second
        // item for one position goes after the first.
        for (at, item) in inserts.into_iter().rev() {
            let _: () = msg_send![menu, insertItem: &*item, atIndex: at as isize];
        }
        // "Translate Page" when the click is on the page itself (not a link
        // or an image), for pages a translation service may be sent.
        let offer = link.is_empty()
            && image.is_empty()
            && TRANSLATE_HOOK.with(|t| t.borrow().as_ref().is_some_and(|(ok, _)| ok(label)));
        if offer {
            add_translate_item(menu, label);
        }
    }

    /// Hook the context menu on wry's WKWebView subclass (the class of
    /// `view`).
    unsafe fn install_menu_hook(view: &WKWebView) {
        let cls: *const AnyClass = msg_send![view, class];
        let Some(cls) = cls.as_ref() else { return };
        let sel = sel!(willOpenMenu:withEvent:);
        if let Some(m) = cls.instance_method(sel) {
            let _ =
                SUPER_WILL_OPEN_MENU.set(std::mem::transmute::<Imp, MenuImp>(m.implementation()));
        }
        objc2::ffi::class_replaceMethod(
            cls as *const AnyClass as *mut AnyClass,
            sel,
            std::mem::transmute::<MenuImp, Imp>(will_open_menu as MenuImp),
            c"v@:@@".as_ptr(),
        );
        crate::dbg_log!(
            "page hooks: context menu installed on {}",
            cls.name().to_string_lossy()
        );
    }

    /// `webkit_probe` only: the hooks without the rest, and what the pointer
    /// is on in tab `label` (a link, an image).
    #[cfg(debug_assertions)]
    pub(crate) fn hooks_for_probe(page_hooks: PageHooks, label: &str, on: (&str, &str)) {
        set_page_hooks(page_hooks);
        let on = (on.0.to_string(), on.1.to_string());
        HOVER.with(|h| h.borrow_mut().insert(label.to_string(), on));
    }

    /// The User-Agent WebKit gives this view when nobody chose one ("" if it
    /// doesn't say).
    pub(crate) unsafe fn own_user_agent(view: &WKWebView) -> String {
        let answers: bool = msg_send![view, respondsToSelector: sel!(_userAgent)];
        if !answers {
            return String::new();
        }
        let ua: Option<Retained<NSString>> = msg_send![view, _userAgent];
        ua.map(|s| s.to_string()).unwrap_or_default()
    }

    /// Install the page hooks, once, on the main thread. `webview` is any
    /// wry webview (the chrome): its delegates tell us wry's classes — their
    /// runtime names embed wry's module path and version, so looking them up
    /// by name would break on every upgrade. Must run before the first tab
    /// is created: WebKit checks which delegate methods exist when a
    /// webview's delegate is set, so webviews made earlier (the chrome) keep
    /// the old answer.
    pub fn install_page_hooks(webview: Option<&Webview>, page_hooks: PageHooks) {
        let Some(webview) = webview else { return };
        if WRY_POLICY.get().is_some() {
            return; // already installed (a second swizzle would recurse)
        }
        set_page_hooks(page_hooks);
        with_view(webview, |view| unsafe {
            crate::user_agent::learn(&own_user_agent(view));
            install_menu_hook(view);
            crate::native_page::install_view_methods(view);
            let ui: *mut AnyObject = msg_send![view, UIDelegate];
            let nav: *mut AnyObject = msg_send![view, navigationDelegate];
            match ui.as_ref() {
                Some(ui) => {
                    let class = ui.class() as *const AnyClass as *mut AnyClass;
                    add_dialog_methods(class);
                    crate::external_links::install(class);
                }
                None => crate::dbg_log!("page hooks: webview has no UI delegate"),
            }
            if let Some(nav) = nav.as_ref() {
                install_download_hooks(nav.class() as *const AnyClass as *mut AnyClass);
                crate::native_privacy::install_nav_methods(
                    nav.class() as *const AnyClass as *mut AnyClass
                );
            }
            if let Some(nav) = nav.as_ref() {
                guard_responses(nav.class());
            }
            match nav.as_ref().map(|nav| nav.class()) {
                Some(class) if guard_navigations(class) => crate::dbg_log!(
                    "page hooks: link-click policy installed on {}",
                    class.name().to_string_lossy()
                ),
                _ => crate::dbg_log!("page hooks: no navigation-policy method to wrap"),
            }
        });
    }

    pub(crate) fn set_page_hooks(page_hooks: PageHooks) {
        HOOKS.with(|h| *h.borrow_mut() = Some(Rc::new(page_hooks)));
    }

    /// Put `decide_response` in front of the response policy of `class`
    /// (as [`guard_navigations`]).
    ///
    /// # Safety
    /// `class` is a live navigation delegate's; nothing was wrapped yet.
    pub(crate) unsafe fn guard_responses(class: &AnyClass) {
        let method = sel!(webView:decidePolicyForNavigationResponse:decisionHandler:);
        if let Some(m) = class.instance_method(method) {
            let ours = std::mem::transmute::<ResponseImp, Imp>(decide_response as ResponseImp);
            let wry = m.set_implementation(ours);
            let _ = WRY_RESPONSE.set(std::mem::transmute::<Imp, ResponseImp>(wry));
        }
    }

    /// Put `decide_policy` in front of the navigation policy of `class`,
    /// once. (Also `webkit_probe`'s, for its stand-in for wry's delegate.)
    ///
    /// # Safety
    /// `class` is a live navigation delegate's; nothing was wrapped yet.
    pub(crate) unsafe fn guard_navigations(class: &AnyClass) -> bool {
        let method = sel!(webView:decidePolicyForNavigationAction:decisionHandler:);
        let Some(m) = class.instance_method(method) else {
            return false;
        };
        let ours = std::mem::transmute::<PolicyImp, Imp>(decide_policy as PolicyImp);
        let wry = m.set_implementation(ours);
        let _ = WRY_POLICY.set(std::mem::transmute::<Imp, PolicyImp>(wry));
        true
    }

    type OpenPanelImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut WKWebView,
        *mut AnyObject,
        *mut AnyObject,
        *mut Block<dyn Fn(*const AnyObject)>,
    );
    /// wry's file chooser (`NSOpenPanel` run modally); ours answers agent
    /// tabs first.
    static WRY_OPEN_PANEL: OnceLock<OpenPanelImp> = OnceLock::new();

    /// `<input type=file>`: an agent tab's page gets "nothing chosen" at
    /// once — never a panel (wry's is app-modal, even for a background
    /// tab) — and its agent is told; other pages get wry's panel.
    unsafe extern "C-unwind" fn open_panel(
        this: *mut AnyObject,
        sel: Sel,
        view: *mut WKWebView,
        params: *mut AnyObject,
        frame: *mut AnyObject,
        handler: *mut Block<dyn Fn(*const AnyObject)>,
    ) {
        let agent = view
            .as_ref()
            .is_some_and(crate::agent::mac::refuse_file_chooser);
        match (agent, WRY_OPEN_PANEL.get()) {
            (false, Some(wry)) => wry(this, sel, view, params, frame, handler),
            _ => {
                if let Some(h) = handler.as_ref() {
                    h.call((std::ptr::null(),));
                }
            }
        }
    }

    /// Give wry's UI-delegate class the JS dialog + `webViewDidClose:`
    /// methods it lacks (a method it already has is left alone).
    unsafe fn add_dialog_methods(cls: *mut AnyClass) {
        let add = |sel: Sel, imp: Imp, types: &std::ffi::CStr| {
            let added = objc2::ffi::class_addMethod(cls, sel, imp, types.as_ptr());
            crate::dbg_log!(
                "page hooks: {} {}",
                if added.as_bool() {
                    "added"
                } else {
                    "kept wry's"
                },
                sel.name().to_string_lossy()
            );
        };
        add(
            sel!(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:),
            std::mem::transmute::<AlertImp, Imp>(js_alert as AlertImp),
            c"v@:@@@@?",
        );
        add(
            sel!(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:),
            std::mem::transmute::<ConfirmImp, Imp>(js_confirm as ConfirmImp),
            c"v@:@@@@?",
        );
        add(
            sel!(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:),
            std::mem::transmute::<PromptImp, Imp>(js_prompt as PromptImp),
            c"v@:@@@@@?",
        );
        add(
            sel!(webViewDidClose:),
            std::mem::transmute::<CloseImp, Imp>(did_close as CloseImp),
            c"v@:@",
        );
        add(
            sel!(_webView:runBeforeUnloadConfirmPanelWithMessage:initiatedByFrame:completionHandler:),
            std::mem::transmute::<BeforeUnloadImp, Imp>(before_unload as BeforeUnloadImp),
            c"v@:@@@@?",
        );
        add(
            sel!(_webView:mouseDidMoveOverElement:withFlags:userInfo:),
            std::mem::transmute::<HoverImp, Imp>(mouse_over as HoverImp),
            c"v@:@@Q@",
        );
        // Location (WebKit-private UI-delegate methods; the origin variant
        // wins where WebKit has it).
        add(
            sel!(_webView:requestGeolocationPermissionForOrigin:initiatedByFrame:decisionHandler:),
            std::mem::transmute::<GeoOriginImp, Imp>(geo_permission_origin as GeoOriginImp),
            c"v@:@@@@?",
        );
        add(
            sel!(_webView:requestGeolocationPermissionForFrame:decisionHandler:),
            std::mem::transmute::<GeoFrameImp, Imp>(geo_permission_frame as GeoFrameImp),
            c"v@:@@@?",
        );
        // Camera / microphone: replace wry's always-grant.
        let replaced = objc2::ffi::class_replaceMethod(
            cls,
            sel!(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:),
            std::mem::transmute::<MediaImp, Imp>(media_permission as MediaImp),
            c"v@:@@@q@?".as_ptr(),
        );
        crate::dbg_log!(
            "page hooks: camera/microphone prompt installed (replaced wry's: {})",
            replaced.is_some()
        );
        // File chooser: agent tabs never get one.
        let wry = objc2::ffi::class_replaceMethod(
            cls,
            sel!(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:),
            std::mem::transmute::<OpenPanelImp, Imp>(open_panel as OpenPanelImp),
            c"v@:@@@@?".as_ptr(),
        );
        if let Some(wry) = wry {
            let _ = WRY_OPEN_PANEL.set(std::mem::transmute::<Imp, OpenPanelImp>(wry));
        }
        crate::dbg_log!(
            "page hooks: file chooser wrapped (wry had one: {})",
            WRY_OPEN_PANEL.get().is_some()
        );
        crate::native_page::install_ui_methods(cls);
    }

    /// Trackpad niceties every Mac browser has: two-finger swipe for
    /// back/forward and pinch-to-zoom (both handled entirely by WebKit).
    pub fn enable_page_gestures(webview: &Webview) {
        with_view(webview, |v| unsafe {
            v.setAllowsBackForwardNavigationGestures(true);
            v.setAllowsMagnification(true);
        });
    }

    // ---- clipboard ----------------------------------------------------------

    fn general_pasteboard() -> Option<Retained<AnyObject>> {
        // Self-tests use a private pasteboard: never the user's clipboard.
        #[cfg(debug_assertions)]
        if std::env::var_os("FOXLITE_SELFTEST").is_some() {
            return unsafe {
                msg_send![class!(NSPasteboard), pasteboardWithName: ns_string!("org.foxlite.selftest")]
            };
        }
        unsafe { msg_send![class!(NSPasteboard), generalPasteboard] }
    }

    /// Plain text on the clipboard ("Paste and Go").
    pub fn clipboard_text() -> Option<String> {
        let pb = general_pasteboard()?;
        let s: Option<Retained<NSString>> =
            unsafe { msg_send![&*pb, stringForType: ns_string!("public.utf8-plain-text")] };
        s.map(|s| s.to_string())
    }

    /// Put plain text on the clipboard ("Copy Page Link").
    pub fn set_clipboard_text(text: &str) -> bool {
        let Some(pb) = general_pasteboard() else {
            return false;
        };
        unsafe {
            let _: isize = msg_send![&*pb, clearContents];
            msg_send![
                &*pb,
                setString: &*NSString::from_str(text),
                forType: ns_string!("public.utf8-plain-text")
            ]
        }
    }

    /// Debug/self-test only: does `webview` hold keyboard focus (is it, or a
    /// view inside it, the window's first responder)?
    #[cfg(debug_assertions)]
    pub fn is_first_responder(webview: &Webview) -> bool {
        let out = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let o = out.clone();
        with_view(webview, move |v| unsafe {
            let window: Option<Retained<AnyObject>> = msg_send![v, window];
            let Some(window) = window else { return };
            let fr: *mut AnyObject = msg_send![&*window, firstResponder];
            if fr.is_null() {
                return;
            }
            let is_view: bool = msg_send![fr, isKindOfClass: class!(NSView)];
            let inside: bool = is_view && msg_send![fr, isDescendantOf: v];
            o.store(inside, std::sync::atomic::Ordering::SeqCst);
        });
        out.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Debug/self-test only: a real AppKit click at (`x`, `y`) in the page's
    /// CSS pixels (top-left origin) — through the window, the way hardware
    /// clicks arrive, so WebKit sees the modifier keys. (Script-dispatched
    /// clicks never carry modifiers into a navigation action.)
    #[cfg(debug_assertions)]
    pub fn send_click(webview: &Webview, x: f64, y: f64, cmd: bool, shift: bool, middle: bool) {
        with_view(webview, move |v| unsafe {
            let window: Option<Retained<AnyObject>> = msg_send![v, window];
            let Some(window) = window else { return };
            let flipped: bool = msg_send![v, isFlipped];
            let bounds: NSRect = msg_send![v, bounds];
            let local = NSPoint::new(x, if flipped { y } else { bounds.size.height - y });
            let p: NSPoint =
                msg_send![v, convertPoint: local, toView: std::ptr::null::<AnyObject>()];
            let number: isize = msg_send![&*window, windowNumber];
            let info: Option<Retained<AnyObject>> = msg_send![class!(NSProcessInfo), processInfo];
            let t: f64 = info.map(|i| msg_send![&*i, systemUptime]).unwrap_or(0.0);
            let mut flags: usize = 0;
            if cmd {
                flags |= 1 << 20; // NSEventModifierFlagCommand
            }
            if shift {
                flags |= 1 << 17; // NSEventModifierFlagShift
            }
            // Left / other (middle) button down + up.
            let (down, up): (usize, usize) = if middle { (25, 26) } else { (1, 2) };
            for (kind, dt) in [(down, 0.0), (up, 0.05)] {
                let ev: Option<Retained<AnyObject>> = msg_send![
                    class!(NSEvent),
                    mouseEventWithType: kind,
                    location: p,
                    modifierFlags: flags,
                    timestamp: t + dt,
                    windowNumber: number,
                    context: std::ptr::null::<AnyObject>(),
                    eventNumber: 0isize,
                    clickCount: 1isize,
                    pressure: 1.0f32
                ];
                // AppKit can't make an "other button" event for a given
                // button, so set the middle button on its CGEvent copy.
                let ev = match (ev, middle) {
                    (Some(ev), true) => {
                        #[link(name = "CoreGraphics", kind = "framework")]
                        extern "C" {
                            fn CGEventSetIntegerValueField(
                                event: *mut c_void,
                                field: u32,
                                value: i64,
                            );
                        }
                        const BUTTON_NUMBER: u32 = 3; // kCGMouseEventButtonNumber
                        let cg: *mut c_void = msg_send![&*ev, CGEvent];
                        if cg.is_null() {
                            Some(ev)
                        } else {
                            CGEventSetIntegerValueField(cg, BUTTON_NUMBER, 2);
                            let fixed: Option<Retained<AnyObject>> =
                                msg_send![class!(NSEvent), eventWithCGEvent: cg];
                            fixed.or(Some(ev))
                        }
                    }
                    (ev, _) => ev,
                };
                // Straight to the web view: NSWindow would spend the first
                // click on activating a background app.
                if let Some(ev) = ev {
                    match kind {
                        1 => {
                            let _: () = msg_send![v, mouseDown: &*ev];
                        }
                        2 => {
                            let _: () = msg_send![v, mouseUp: &*ev];
                        }
                        25 => {
                            let _: () = msg_send![v, otherMouseDown: &*ev];
                        }
                        _ => {
                            let _: () = msg_send![v, otherMouseUp: &*ev];
                        }
                    }
                }
            }
            crate::dbg_log!(
                "selftest: clicked page ({x:.0},{y:.0}) → window ({:.0},{:.0}) flipped={flipped}",
                p.x,
                p.y
            );
        });
    }

    /// Debug/self-test only: what the mouse is over, as WebKit would report
    /// it (the hover itself needs the app frontmost).
    #[cfg(debug_assertions)]
    pub fn simulate_hover(webview: &Webview, link: String) {
        let label = webview.label().to_string();
        with_view(webview, move |v| unsafe {
            HOVER.with(|h| h.borrow_mut().insert(label, (link.clone(), String::new())));
            show_bubble(v, &crate::url_util::shown_link(&link));
        });
    }

    /// Debug/self-test only: the status bubble's text if it is showing.
    #[cfg(debug_assertions)]
    pub fn bubble_text(webview: &Webview) -> Option<String> {
        let out = std::sync::Arc::new(std::sync::Mutex::new(None));
        let o = out.clone();
        with_view(webview, move |v| unsafe {
            let Some(sv) = v.superview() else { return };
            let key = Retained::as_ptr(&sv) as usize;
            if let Some(b) = BUBBLES.with(|m| m.borrow().get(&key).cloned()) {
                let hidden: bool = msg_send![&*b, isHidden];
                if !hidden {
                    let t: Option<Retained<NSString>> = msg_send![&*b, stringValue];
                    *o.lock().unwrap() = t.map(|t| t.to_string());
                }
            }
        });
        let r = out.lock().unwrap().clone();
        r
    }

    /// Debug/self-test only: run our context-menu hook on a menu shaped
    /// like WebKit's link menu; returns the resulting titles.
    #[cfg(debug_assertions)]
    pub fn context_menu_titles(webview: &Webview) -> Vec<String> {
        let out = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let o = out.clone();
        with_view(webview, move |v| unsafe {
            let menu: Retained<AnyObject> = msg_send![class!(NSMenu), new];
            for (id, title) in [
                (
                    "WKMenuItemIdentifierOpenLinkInNewWindow",
                    "Open Link in New Window",
                ),
                (
                    "WKMenuItemIdentifierDownloadLinkedFile",
                    "Download Linked File",
                ),
                ("WKMenuItemIdentifierCopyLink", "Copy Link"),
            ] {
                let item: Retained<AnyObject> = msg_send![
                    msg_send![class!(NSMenuItem), alloc],
                    initWithTitle: &*NSString::from_str(title),
                    action: None::<Sel>,
                    keyEquivalent: ns_string!("")
                ];
                let _: () = msg_send![&*item, setIdentifier: &*NSString::from_str(id)];
                let _: () = msg_send![&*menu, addItem: &*item];
            }
            let _: () =
                msg_send![v, willOpenMenu: &*menu, withEvent: std::ptr::null::<AnyObject>()];
            let items: Retained<objc2_foundation::NSArray<AnyObject>> =
                msg_send![&*menu, itemArray];
            let titles = items
                .iter()
                .map(|i| {
                    let t: Retained<NSString> = msg_send![&*i, title];
                    let a: Option<Sel> = msg_send![&*i, action];
                    format!(
                        "{}{}",
                        t,
                        if a == Some(sel!(downloadURL:)) {
                            " [ours]"
                        } else {
                            ""
                        }
                    )
                })
                .collect();
            *o.lock().unwrap() = titles;
        });
        let r = out.lock().unwrap().clone();
        r
    }

    /// Debug/self-test only: answer the sheet (JS dialog) on the main window
    /// — OK when `ok`, else Cancel. Returns whether a sheet was showing.
    #[cfg(debug_assertions)]
    pub fn end_sheet(webview: &Webview, ok: bool) -> bool {
        let out = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let o = out.clone();
        with_view(webview, move |v| unsafe {
            let window: Option<Retained<AnyObject>> = msg_send![v, window];
            let Some(window) = window else { return };
            let sheet: Option<Retained<AnyObject>> = msg_send![&*window, attachedSheet];
            if let Some(sheet) = sheet {
                let code: isize = if ok { 1000 } else { 1001 };
                let _: () = msg_send![&*window, endSheet: &*sheet, returnCode: code];
                o.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        });
        out.load(std::sync::atomic::Ordering::SeqCst)
    }

    // ---- process / memory ---------------------------------------------------

    pub fn web_process_pid(webview: &Webview) -> Option<i32> {
        let out = std::sync::Arc::new(std::sync::atomic::AtomicI32::new(0));
        let o = out.clone();
        with_view(webview, move |view| {
            // Private but long-stable WKWebView property (WKWebViewPrivate.h).
            let sel: Sel = sel!(_webProcessIdentifier);
            if view.respondsToSelector(sel) {
                let pid: libc::pid_t = unsafe { msg_send![view, _webProcessIdentifier] };
                o.store(pid, std::sync::atomic::Ordering::SeqCst);
            }
        });
        match out.load(std::sync::atomic::Ordering::SeqCst) {
            0 => None,
            pid => Some(pid),
        }
    }

    /// A retained reference to the WKWebView behind a tab, taken *before* the
    /// Tauri webview is closed so the page can be torn down *after* it.
    ///
    /// Order matters: Tauri's runtime installs a "WebContent process
    /// terminated" delegate that **reloads the page**, and wry's navigation
    /// delegate would still route load/title callbacks to our tab. Both are
    /// dropped when the Tauri webview closes (wry only leaks the WKWebView
    /// object itself), so terminating/closing the page on this handle
    /// afterwards is callback-free and cannot re-enter our state.
    pub struct PageHandle(Retained<WKWebView>);
    // SAFETY: the handle is created on the main thread and only ever used from
    // a `run_on_main_thread` closure; it merely travels through the async
    // runtime's queue in between (no method is called off the main thread).
    unsafe impl Send for PageHandle {}

    pub fn retain_page(webview: &Webview) -> Option<PageHandle> {
        // `Retained` isn't Send, so hand the pointer out of the (synchronous,
        // main-thread) closure as an address and retain it here.
        let out = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let o = out.clone();
        with_view(webview, move |view| {
            o.store(
                view as *const WKWebView as usize,
                std::sync::atomic::Ordering::SeqCst,
            );
        });
        let ptr = out.load(std::sync::atomic::Ordering::SeqCst) as *mut WKWebView;
        if ptr.is_null() {
            return None;
        }
        // SAFETY: `ptr` came from a live WKWebView on this (main) thread a
        // moment ago; retaining it keeps the object valid past wry's drop.
        unsafe { Retained::retain(ptr) }.map(PageHandle)
    }

    impl PageHandle {
        /// The WebContent process behind the page (also after its Tauri
        /// webview has gone), to check it isn't shared before terminating.
        pub fn pid(&self) -> Option<i32> {
            let sel: Sel = sel!(_webProcessIdentifier);
            if !self.0.respondsToSelector(sel) {
                return None;
            }
            let pid: libc::pid_t = unsafe { msg_send![&*self.0, _webProcessIdentifier] };
            (pid > 0).then_some(pid)
        }

        /// Ask WebKit to terminate the WebContent process behind the page and
        /// forget its state. Unlike a raw `kill(2)` WebKit knows the process
        /// is gone (no crash report, no stale process-cache entry). Only call
        /// when no other live webview shares the process.
        pub fn terminate_process(&self) -> bool {
            let sel: Sel = sel!(_killWebContentProcessAndResetState);
            if self.0.respondsToSelector(sel) {
                let _: () = unsafe { msg_send![&*self.0, _killWebContentProcessAndResetState] };
                true
            } else {
                false
            }
        }

        /// Close the page (`-[WKWebView _close]`): frees its DOM, JS heap and
        /// network state inside the WebContent process even when that process
        /// is shared with another tab and must stay alive. wry deliberately
        /// leaks the WKWebView object on close (see `InnerWebView::drop`), so
        /// without this a closed tab's page would live on in a shared process.
        pub fn close(&self) {
            let sel: Sel = sel!(_close);
            if self.0.respondsToSelector(sel) {
                let _: () = unsafe { msg_send![&*self.0, _close] };
            }
        }
    }

    pub fn phys_footprint(pid: i32) -> Option<u64> {
        let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            libc::proc_pid_rusage(
                pid,
                libc::RUSAGE_INFO_V2,
                &mut info as *mut libc::rusage_info_v2 as *mut libc::rusage_info_t,
            )
        };
        (rc == 0).then_some(info.ri_phys_footprint)
    }

    pub fn own_pid() -> i32 {
        unsafe { libc::getpid() }
    }

    // ---- native navigation --------------------------------------------------

    pub fn go_back(webview: &Webview) -> bool {
        let label = webview.label().to_string();
        with_view(webview, move |v| go_back_in(v, &label));
        true
    }

    pub(crate) fn go_back_in(view: &WKWebView, label: &str) {
        unsafe {
            owner_goes_to_item(label, view, sel!(backItem));
            let _ = view.goBack();
        }
    }

    pub fn go_forward(webview: &Webview) -> bool {
        let label = webview.label().to_string();
        with_view(webview, move |v| go_forward_in(v, &label));
        true
    }

    /// The pages behind Back (or Forward), the nearest first.
    unsafe fn page_items(view: &WKWebView, forward: bool) -> Vec<Retained<AnyObject>> {
        let list: Retained<AnyObject> = msg_send![view, backForwardList];
        let items: Retained<objc2_foundation::NSArray<AnyObject>> = if forward {
            msg_send![&*list, forwardList]
        } else {
            msg_send![&*list, backList]
        };
        let mut items = items.to_vec();
        if !forward {
            items.reverse(); // WebKit has the oldest first
        }
        items
    }

    pub(crate) fn page_list_in(view: &WKWebView, forward: bool) -> Vec<(String, String)> {
        unsafe {
            page_items(view, forward)
                .iter()
                .map(|i| {
                    let title: Option<Retained<NSString>> = msg_send![&**i, title];
                    let title = title.map_or(String::new(), |t| t.to_string());
                    (title, text(msg_send![&**i, URL]))
                })
                .collect()
        }
    }

    /// Title and address of the pages behind Back (or Forward).
    pub fn page_list(webview: &Webview, forward: bool) -> Vec<(String, String)> {
        view_for(webview.label()).map_or(Vec::new(), |v| page_list_in(&v, forward))
    }

    /// Go to page `n` of that list, if it is still `url`.
    pub(crate) fn go_to_page_in(
        view: &WKWebView,
        label: &str,
        forward: bool,
        n: usize,
        url: &str,
    ) -> bool {
        unsafe {
            let items = page_items(view, forward);
            let Some(item) = items.get(n).filter(|i| text(msg_send![&***i, URL]) == url) else {
                return false;
            };
            owner_goes(label, url);
            let _: *mut AnyObject = msg_send![view, goToBackForwardListItem: &**item];
            true
        }
    }

    pub fn go_to_page(webview: &Webview, forward: bool, n: usize, url: String) {
        let label = webview.label().to_string();
        with_view(webview, move |v| {
            go_to_page_in(v, &label, forward, n, &url);
        });
    }

    pub(crate) fn go_forward_in(view: &WKWebView, label: &str) {
        unsafe {
            owner_goes_to_item(label, view, sel!(forwardItem));
            let _ = view.goForward();
        }
    }

    pub fn stop_loading(webview: &Webview) -> bool {
        with_view(webview, |v| unsafe { v.stopLoading() });
        true
    }

    /// Reload bypassing the cache (⇧⌘R).
    pub fn reload_from_origin(webview: &Webview) -> bool {
        if view_for(webview.label()).is_some_and(|v| retry_in(&v, webview.label())) {
            return true;
        }
        owner_reloads(webview);
        with_view(webview, |v| unsafe {
            let _ = v.reloadFromOrigin();
        });
        true
    }

    /// Change the User-Agent of a live webview ("" restores the default).
    pub fn set_user_agent(webview: &Webview, ua: String) {
        let ua = crate::user_agent::or_default(&ua);
        with_view(webview, move |v| unsafe {
            let ns = (!ua.is_empty()).then(|| NSString::from_str(&ua));
            v.setCustomUserAgent(ns.as_deref());
        });
    }

    // ---- content blocker ----------------------------------------------------

    /// Progress of a batch of async WebKit store operations (lookups or
    /// compiles); the completion handlers all run on the main thread.
    struct Batch {
        results: Vec<Option<Retained<WKContentRuleList>>>,
        done: usize,
    }

    /// Compiled lists with their categories.
    type Lists = Vec<(String, Retained<WKContentRuleList>)>;

    /// Attach `lists` — `set`'s, or the last-resort fallback's — from now on.
    fn install(app: &AppHandle, set: Option<&RuleSet>, lists: Lists, on_ready: fn(&AppHandle)) {
        RULES.with(|r| *r.borrow_mut() = lists);
        BLOCKER.with(|b| b.set(BlockerStatus::Ready));
        match set {
            Some(set) => crate::blocklist::refresh::installed(app, set),
            None => crate::blocklist::refresh::fell_back(app),
        }
        on_ready(app);
    }

    /// `set` can't be used: try the one behind it, or — there is none —
    /// compile the fallback list as a last resort.
    fn use_otherwise(
        store: Retained<WKContentRuleListStore>,
        app: AppHandle,
        set: Rc<RuleSet>,
        on_ready: fn(&AppHandle),
    ) {
        crate::blocklist::refresh::unusable(&set);
        if let Some(next) = &set.otherwise {
            blocker_init_own(&app, Rc::new((**next).clone()), on_ready);
            return;
        }
        let json = NSString::from_str(&(set.fallback_json)());
        let ident = NSString::from_str(&set.fallback_identifier);
        let handler = RcBlock::new(move |list: *mut WKContentRuleList, err: *mut NSError| {
            if list.is_null() {
                if !err.is_null() {
                    let desc = unsafe { (*err).localizedDescription() };
                    crate::dbg_log!("fallback blocklist compile failed: {desc}");
                }
                BLOCKER.with(|b| b.set(BlockerStatus::Failed));
                return;
            }
            crate::dbg_log!("using fallback blocklist");
            if let Some(list) = unsafe { Retained::retain(list) } {
                let lists = vec![(crate::blocklist::CATEGORY_ADS.to_string(), list)];
                install(&app, None, lists, on_ready);
            }
        });
        unsafe {
            store.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(
                Some(&ident),
                Some(&json),
                Some(&handler),
            );
        }
    }

    /// Compile all chunks; on any failure use the next best set.
    fn compile_all(
        store: Retained<WKContentRuleListStore>,
        app: AppHandle,
        set: Rc<RuleSet>,
        on_ready: fn(&AppHandle),
    ) {
        let chunks = set.chunks();
        let n = chunks.len();
        if n == 0 || n != set.categories.len() {
            use_otherwise(store, app, set, on_ready);
            return;
        }
        crate::dbg_log!("blocklist not cached; compiling {n} chunk(s)");
        let batch = Rc::new(RefCell::new(Batch {
            results: vec![None; n],
            done: 0,
        }));
        for (i, json) in chunks.into_iter().enumerate() {
            let ident = NSString::from_str(&format!("{}-{i}", set.identifier));
            let json = NSString::from_str(&json);
            let (batch, store_c, app, set) =
                (batch.clone(), store.clone(), app.clone(), set.clone());
            let handler = RcBlock::new(move |list: *mut WKContentRuleList, err: *mut NSError| {
                if list.is_null() && !err.is_null() {
                    let desc = unsafe { (*err).localizedDescription() };
                    crate::dbg_log!("blocklist chunk {i} compile failed: {desc}");
                }
                let mut b = batch.borrow_mut();
                b.results[i] = unsafe { Retained::retain(list) };
                b.done += 1;
                if b.done < n {
                    return;
                }
                let results = std::mem::take(&mut b.results);
                drop(b);
                if results.iter().all(Option::is_some) {
                    crate::dbg_log!("blocklist compiled ({n} chunk(s))");
                    let lists = set
                        .categories
                        .iter()
                        .cloned()
                        .zip(results.into_iter().flatten())
                        .collect();
                    install(&app, Some(&set), lists, on_ready);
                    prune_stale(store_c.clone(), &set);
                } else {
                    use_otherwise(store_c.clone(), app.clone(), set.clone(), on_ready);
                }
            });
            unsafe {
                store.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(
                    Some(&ident),
                    Some(&json),
                    Some(&handler),
                );
            }
        }
    }

    /// Remove compiled lists left over from other rule sets than `current`
    /// (only once that is attached: until then the old ones do the work).
    /// Lists that aren't the blocker's — `agent::mac` has one — stay.
    fn prune_stale(store: Retained<WKContentRuleListStore>, current: &RuleSet) {
        let keep_prefix = format!("{}-", current.identifier);
        let keep_fallback = current.fallback_identifier.clone();
        let store2 = store.clone();
        let handler = RcBlock::new(move |ids: *mut objc2_foundation::NSArray<NSString>| {
            if ids.is_null() {
                return;
            }
            // SAFETY: WebKit passes a valid array on the main thread.
            let ids = unsafe { &*ids };
            for id in ids.iter() {
                let s = id.to_string();
                let ours = s.starts_with("foxlite-") && !s.starts_with("foxlite-agent-");
                let current = s.starts_with(&keep_prefix) || s == keep_fallback;
                if ours && !current {
                    crate::dbg_log!("removing stale compiled blocklist {s}");
                    remove_list(&store2, &id);
                }
            }
        });
        unsafe { store.getAvailableContentRuleListIdentifiers(Some(&handler)) };
    }

    fn remove_list(store: &WKContentRuleListStore, identifier: &NSString) {
        let noop = RcBlock::new(|_err: *mut NSError| {});
        unsafe {
            store.removeContentRuleListForIdentifier_completionHandler(
                Some(identifier),
                Some(&noop),
            );
        }
    }

    /// Look every list of `set` up in `store`: all of them, or `None`.
    fn look_up(
        store: &WKContentRuleListStore,
        set: &RuleSet,
        done: impl FnOnce(Option<Lists>) + 'static,
    ) {
        let categories = set.categories.clone();
        let n = categories.len();
        if n == 0 {
            done(None);
            return;
        }
        let batch = Rc::new(RefCell::new(Batch {
            results: vec![None; n],
            done: 0,
        }));
        let done = Rc::new(Cell::new(Some(done)));
        for i in 0..n {
            let ident = NSString::from_str(&format!("{}-{i}", set.identifier));
            let (batch, done, categories) = (batch.clone(), done.clone(), categories.clone());
            let handler = RcBlock::new(move |list: *mut WKContentRuleList, _err: *mut NSError| {
                let mut b = batch.borrow_mut();
                b.results[i] = unsafe { Retained::retain(list) };
                b.done += 1;
                if b.done < n {
                    return;
                }
                let results = std::mem::take(&mut b.results);
                drop(b);
                let all: Option<Vec<_>> = results.into_iter().collect();
                if let Some(done) = done.take() {
                    done(all.map(|lists| categories.iter().cloned().zip(lists).collect()));
                }
            });
            unsafe {
                store.lookUpContentRuleListForIdentifier_completionHandler(
                    Some(&ident),
                    Some(&handler),
                );
            }
        }
    }

    /// Make the blocker rules available (async inside WebKit) and, once ready,
    /// attach them to every existing tab. WebKit caches compiled lists on disk
    /// by identifier, so we look every chunk up first and only compile when
    /// this rule set has never been compiled. `on_ready` runs on the main
    /// thread after the lists are available.
    pub fn blocker_init(app: &AppHandle, set: RuleSet, on_ready: fn(&AppHandle)) {
        let set = Rc::new(set);
        // An installed web app (`webapp`) first borrows the browser's
        // compiled lists — looked up read-only, never compiled into or
        // pruned — so it doesn't keep a ~100 MB copy of its own. Only when
        // the browser has neither the lists it says it uses nor those of
        // this build does the app compile its own.
        if let Some(dir) = crate::webapp::shared_rule_store().filter(|d| d.is_dir()) {
            let store = MainThreadMarker::new().and_then(|mtm| unsafe {
                let url: Option<Retained<objc2_foundation::NSURL>> = msg_send![
                    class!(NSURL),
                    fileURLWithPath: &*NSString::from_str(&dir.to_string_lossy()),
                    isDirectory: true
                ];
                WKContentRuleListStore::storeWithURL(Some(&*url?), mtm)
            });
            if let Some(store) = store {
                look_up_shared(app, store, set, on_ready);
                return;
            }
        }
        blocker_init_own(app, set, on_ready);
    }

    /// Look `set` up in the browser's rule-list folder; not there → the set
    /// behind it, and in the end our own store.
    fn look_up_shared(
        app: &AppHandle,
        store: Retained<WKContentRuleListStore>,
        set: Rc<RuleSet>,
        on_ready: fn(&AppHandle),
    ) {
        let app = app.clone();
        look_up(&store.clone(), &set.clone(), move |lists| {
            match (lists, &set.otherwise) {
                (Some(lists), _) => {
                    crate::dbg_log!("blocklist shared from the browser ({})", set.identifier);
                    install(&app, Some(&set), lists, on_ready);
                }
                (None, Some(next)) => {
                    look_up_shared(&app, store, Rc::new((**next).clone()), on_ready)
                }
                (None, None) => {
                    crate::dbg_log!("blocklist: the browser has no lists for us");
                    blocker_init_own(&app, set, on_ready);
                }
            }
        });
    }

    /// Our own (default) rule-list store.
    fn own_store() -> Option<Retained<WKContentRuleListStore>> {
        unsafe { WKContentRuleListStore::defaultStore(MainThreadMarker::new()?) }
    }

    /// Our own store: cached lists of `set`, else compile them.
    fn blocker_init_own(app: &AppHandle, set: Rc<RuleSet>, on_ready: fn(&AppHandle)) {
        let Some(store) = own_store() else {
            BLOCKER.with(|b| b.set(BlockerStatus::Failed));
            return;
        };
        let app = app.clone();
        look_up(&store.clone(), &set.clone(), move |lists| match lists {
            Some(lists) => {
                crate::dbg_log!("blocklist loaded from WebKit cache ({})", set.identifier);
                install(&app, Some(&set), lists, on_ready);
                prune_stale(store, &set);
            }
            None => compile_all(store, app, set, on_ready),
        });
    }

    /// Compile one chunk of a refreshed rule set into our store, attaching
    /// nothing. WebKit works on a queue of its own; `done` runs on the main
    /// thread.
    pub fn blocker_compile(
        identifier: &str,
        json: &str,
        done: Box<dyn FnOnce(Result<(), String>)>,
    ) {
        let Some(store) = own_store() else {
            done(Err("no rule-list store".into()));
            return;
        };
        let done = Cell::new(Some(done));
        let handler = RcBlock::new(move |list: *mut WKContentRuleList, err: *mut NSError| {
            let result = if !list.is_null() {
                Ok(())
            } else if let Some(err) = unsafe { err.as_ref() } {
                Err(err.localizedDescription().to_string())
            } else {
                Err("WebKit refused the rules".into())
            };
            if let Some(done) = done.take() {
                done(result);
            }
        });
        unsafe {
            store.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(
                Some(&NSString::from_str(identifier)),
                Some(&NSString::from_str(json)),
                Some(&handler),
            );
        }
    }

    /// Replace the attached lists by `set`'s, which `blocker_compile` has
    /// compiled, and delete the old ones. When any is missing nothing
    /// changes (`done(false)`).
    pub fn blocker_swap(
        app: &AppHandle,
        set: RuleSet,
        on_ready: fn(&AppHandle),
        done: Box<dyn FnOnce(bool)>,
    ) {
        let Some(store) = own_store() else {
            done(false);
            return;
        };
        let app = app.clone();
        look_up(&store.clone(), &set.clone(), move |lists| {
            let found = lists.is_some();
            if let Some(lists) = lists {
                crate::dbg_log!("blocklist swapped for {}", set.identifier);
                install(&app, Some(&set), lists, on_ready);
                prune_stale(store, &set);
            }
            done(found);
        });
    }

    /// Delete the compiled chunks of a set that didn't make it (`n` chunks).
    pub fn blocker_remove(identifier: &str, n: usize) {
        if let Some(store) = own_store() {
            for i in 0..n {
                remove_list(&store, &NSString::from_str(&format!("{identifier}-{i}")));
            }
        }
    }

    pub fn blocker_status() -> BlockerStatus {
        BLOCKER.with(|b| b.get())
    }

    /// `webkit_probe` only: pretend these lists were compiled.
    #[cfg(debug_assertions)]
    pub(crate) fn set_rules_for_probe(lists: Vec<(String, Retained<WKContentRuleList>)>) {
        RULES.with(|r| *r.borrow_mut() = lists);
    }

    /// WebKit's names of the malware / phishing lists: they stay on where
    /// the owner lets ads through.
    pub(crate) fn security_list_ids() -> Vec<Retained<NSString>> {
        RULES.with(|r| {
            r.borrow()
                .iter()
                .filter(|(category, _)| category == crate::blocklist::CATEGORY_SECURITY)
                .map(|(_, list)| unsafe { list.identifier() })
                .collect()
        })
    }

    /// Attach exactly the compiled lists whose category is in `enabled`
    /// (detaching everything else). Applies to the webview's next loads.
    pub fn blocker_apply(webview: &Webview, enabled: std::collections::HashSet<String>) {
        with_view(webview, move |view| unsafe {
            let ucc = view.configuration().userContentController();
            ucc.removeAllContentRuleLists();
            RULES.with(|r| {
                for (category, list) in r.borrow().iter() {
                    if enabled.contains(category) {
                        ucc.addContentRuleList(list);
                    }
                }
            });
            // An agent tab on the owner's session keeps its local-network
            // rules.
            crate::agent::mac::reattach_rules(view);
        });
    }

    // ---- page policies (WKPreferences) --------------------------------------

    /// Pop-up blocking + fraudulent-site warnings, applied per webview.
    ///
    /// - `block_popups`: WebKit's own pop-up blocker — `window.open` without a
    ///   user gesture is silently refused (user-initiated opens still reach our
    ///   new-window handler and become tabs), like Safari.
    /// - `fraud_warnings`: WebKit's Safe Browsing check (Google Safe Browsing
    ///   via Apple's service) shows an interstitial on known phishing/malware
    ///   pages before they load.
    pub fn set_page_policies(webview: &Webview, block_popups: bool, fraud_warnings: bool) {
        with_view(webview, move |view| unsafe {
            let prefs = view.configuration().preferences();
            prefs.setJavaScriptCanOpenWindowsAutomatically(!block_popups);
            prefs.setFraudulentWebsiteWarningEnabled(fraud_warnings);
        });
    }

    /// The data store `webview` really uses (self-test).
    #[cfg(debug_assertions)]
    pub fn store_of(webview: &Webview) -> StoreKind {
        let out = std::sync::Arc::new(std::sync::Mutex::new(StoreKind::default()));
        let o = out.clone();
        with_view(webview, move |view| *o.lock().unwrap() = store_kind(view));
        let kind = *out.lock().unwrap();
        kind
    }

    /// Debug/self-test only: is WebKit's Safe Browsing interstitial showing?
    #[cfg(debug_assertions)]
    pub fn safe_browsing_warning_shown(webview: &Webview) -> bool {
        let out = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let o = out.clone();
        with_view(webview, move |view| {
            let sel: Sel = sel!(_safeBrowsingWarning);
            if view.respondsToSelector(sel) {
                let w: *mut AnyObject = unsafe { msg_send![view, _safeBrowsingWarning] };
                o.store(!w.is_null(), std::sync::atomic::Ordering::SeqCst);
            }
        });
        out.load(std::sync::atomic::Ordering::SeqCst)
    }

    // ---- system preferences -------------------------------------------------

    /// Does this Mac show 13:00 or 1 PM? (The region, or the owner's own
    /// choice in System Settings.)
    pub fn hour24() -> Option<bool> {
        unsafe {
            let here: Retained<AnyObject> = msg_send![class!(NSLocale), currentLocale];
            let format: Option<Retained<NSString>> = msg_send![
                class!(NSDateFormatter),
                dateFormatFromTemplate: ns_string!("j"),
                options: 0usize,
                locale: &*here
            ];
            format.map(|f| !f.to_string().contains('a'))
        }
    }

    /// The user's "Reduce transparency" accessibility setting.
    pub fn system_reduce_transparency() -> bool {
        unsafe {
            let ws: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
            if ws.is_null() {
                return false;
            }
            msg_send![ws, accessibilityDisplayShouldReduceTransparency]
        }
    }

    /// Is the app's effective appearance dark right now (macOS in Dark Mode,
    /// or Auto at night)? The "system" theme resolves against this. Its
    /// best match among Aqua / Dark Aqua also covers the high-contrast
    /// variants.
    pub fn system_dark() -> bool {
        unsafe {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            if app.is_null() {
                return false;
            }
            let appearance: *mut AnyObject = msg_send![app, effectiveAppearance];
            if appearance.is_null() {
                return false;
            }
            let names = objc2_foundation::NSArray::from_slice(&[
                ns_string!("NSAppearanceNameAqua"),
                ns_string!("NSAppearanceNameDarkAqua"),
            ]);
            let best: *mut NSString =
                msg_send![appearance, bestMatchFromAppearancesWithNames: &*names];
            best.as_ref()
                .is_some_and(|n| n.to_string() == "NSAppearanceNameDarkAqua")
        }
    }
}

#[cfg(windows)]
use crate::win::native as imp;

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use super::{BlockerStatus, KeyHandler, NavHandler, PageHooks};
    use tauri::{AppHandle, Webview};

    pub fn observe_nav(_webview: &Webview, _handler: NavHandler) {}
    pub fn install_page_hooks(_webview: Option<&Webview>, _hooks: PageHooks) {}
    pub fn downloading(_label: &str) -> bool {
        false
    }
    pub fn enable_page_gestures(_webview: &Webview) {}
    pub fn clipboard_text() -> Option<String> {
        None
    }
    pub fn set_clipboard_text(_text: &str) -> bool {
        false
    }
    #[cfg(debug_assertions)]
    pub fn is_first_responder(_webview: &Webview) -> bool {
        false
    }
    #[cfg(debug_assertions)]
    pub fn end_sheet(_webview: &Webview, _ok: bool) -> bool {
        false
    }
    #[cfg(debug_assertions)]
    pub fn send_click(_w: &Webview, _x: f64, _y: f64, _cmd: bool, _shift: bool, _middle: bool) {}
    #[cfg(debug_assertions)]
    pub fn simulate_hover(_w: &Webview, _link: String) {}
    #[cfg(debug_assertions)]
    pub fn bubble_text(_w: &Webview) -> Option<String> {
        None
    }
    #[cfg(debug_assertions)]
    pub fn context_menu_titles(_w: &Webview) -> Vec<String> {
        Vec::new()
    }
    pub fn bring_to_front(_webview: &Webview) {}
    pub fn set_traffic_lights(_window: &tauri::Window, _visible: bool) {}
    #[allow(dead_code)]
    pub fn traffic_lights_visible(_window: &tauri::Window) -> bool {
        true
    }
    pub fn install_key_monitor(_handler: KeyHandler) {}
    pub fn set_switcher_keys(_next: Option<(u16, usize)>, _prev: Option<(u16, usize)>) {}
    pub fn set_key_capture(_capture: Option<super::KeyCapture>) {}
    pub fn key_capture_active() -> bool {
        false
    }
    pub fn set_translate_hook(_available: Box<dyn Fn(&str) -> bool>, _run: Box<dyn Fn(&str)>) {}
    pub fn forget(label: &str) {
        crate::own_pages::forget(label);
    }
    pub fn document_of(
        _webview: &Webview,
        _before: Option<&'static str>,
        url: &str,
    ) -> Option<&'static str> {
        crate::own_pages::page_at(url)
    }
    pub fn install_inspector_dock(_webview: &Webview) {}
    pub fn inspector_dock_follow(_webview: &Webview) {}
    pub fn inspector_dock_reparent(_webview: &Webview) {}
    pub fn allow_inspector(_webview: &Webview, _on: bool) {}
    pub fn can_inspect(_webview: &Webview) -> bool {
        true
    }
    pub fn set_muted(_webview: &Webview, _muted: bool) {}
    pub fn show_certificate(_webview: &Webview) -> bool {
        false
    }
    pub fn clear_site_data_for(_webview: &Webview, _host: String) {}
    pub fn try_close(_webview: &Webview) -> bool {
        true
    }
    pub fn sheet_showing(_webview: &Webview) -> bool {
        false
    }
    pub fn abort_sheets(_webview: &Webview) {}
    pub fn hide_status_bubble(_webview: &Webview) {}
    pub fn set_download_hooks(_hooks: super::DownloadHooks) {}
    pub fn set_download_start_id(_next: u64) {}
    pub fn start_download_in(_label: &str, _url: &str) {}
    pub fn retry_download(_id: u64, _url: &str, _store: super::StoreKind) -> bool {
        false
    }
    pub fn register_popup(_webview: &Webview, _label: &str) {}
    pub fn expect_app_load(_label: &str, _url: &url::Url) {}
    pub fn cancel_download(_id: u64) {}
    pub fn choose_folder() -> Option<String> {
        None
    }
    pub fn edit_bookmark_sheet(
        _window: &tauri::Window,
        _title: String,
        _url: String,
        done: super::EditBookmarkDone,
    ) {
        done(None);
    }
    pub fn save_file_dialog(_name: &str) -> Option<String> {
        None
    }
    pub fn open_file_dialog(_types: &[&str]) -> Option<String> {
        None
    }
    pub fn read_plist(_path: &std::path::Path) -> Option<serde_json::Value> {
        None
    }
    pub fn set_find_hook(_hook: super::FindHook) {}
    pub fn find(_webview: &Webview, _query: String, _backwards: bool) -> bool {
        false
    }
    pub fn find_done(_webview: &Webview) {}
    pub fn download_progress() -> Vec<(u64, i64, i64)> {
        Vec::new()
    }
    pub fn inspector_dock_set_hidden(_webview: &Webview, _hidden: bool) {}
    #[cfg(debug_assertions)]
    #[derive(Debug, Clone, Default)]
    pub struct DockReport {
        pub page: [f64; 4],
        pub container: Option<[f64; 4]>,
        pub container_hidden: bool,
        pub inspector: Option<[f64; 4]>,
        pub window_h: f64,
    }
    #[cfg(debug_assertions)]
    pub fn inspector_dock_report(_webview: &Webview) -> DockReport {
        DockReport::default()
    }
    #[cfg(debug_assertions)]
    pub fn inspector_attach(_webview: &Webview) {}
    #[cfg(debug_assertions)]
    pub fn inspector_frontend_eval(_webview: &Webview, _js: &'static str) {}
    pub fn web_process_pid(_webview: &Webview) -> Option<i32> {
        None
    }
    pub struct PageHandle;
    pub fn retain_page(_webview: &Webview) -> Option<PageHandle> {
        None
    }
    impl PageHandle {
        pub fn pid(&self) -> Option<i32> {
            None
        }
        pub fn terminate_process(&self) -> bool {
            false
        }
        pub fn close(&self) {}
    }
    pub fn forget_window(_window: &tauri::Window, _labels: &[String]) {}
    pub fn forget_resume_data(_id: u64) {}
    pub fn phys_footprint(_pid: i32) -> Option<u64> {
        None
    }
    pub fn own_pid() -> i32 {
        std::process::id() as i32
    }
    pub fn owner_goes(_label: &str, _to: &str) {}
    pub fn owner_follows(_label: &str, _to: &str) {}
    pub fn reload(webview: &Webview) {
        let _ = webview.reload();
    }
    pub fn error_page_in(_label: &str) -> bool {
        false
    }
    pub fn comes_back(_label: &str, _to: &str) {}
    /// (Nothing tells there whose doing a load was.)
    pub fn owner_arrived(_label: &str) -> bool {
        true
    }
    pub fn page_url(webview: &Webview) -> Option<url::Url> {
        webview.url().ok()
    }
    pub fn go_back(_webview: &Webview) -> bool {
        false
    }
    pub fn go_forward(_webview: &Webview) -> bool {
        false
    }
    pub fn page_list(_webview: &Webview, _forward: bool) -> Vec<(String, String)> {
        Vec::new()
    }
    pub fn go_to_page(_webview: &Webview, _forward: bool, _n: usize, _url: String) {}
    pub fn stop_loading(_webview: &Webview) -> bool {
        false
    }
    pub fn reload_from_origin(_webview: &Webview) -> bool {
        false
    }
    pub fn set_user_agent(_webview: &Webview, _ua: String) {}
    pub fn blocker_init(
        _app: &AppHandle,
        _set: crate::blocklist::RuleSet,
        _on_ready: fn(&AppHandle),
    ) {
    }
    pub fn blocker_compile(
        _identifier: &str,
        _json: &str,
        done: Box<dyn FnOnce(Result<(), String>)>,
    ) {
        done(Err("only available on macOS for now".into()));
    }
    pub fn blocker_swap(
        _app: &AppHandle,
        _set: crate::blocklist::RuleSet,
        _on_ready: fn(&AppHandle),
        done: Box<dyn FnOnce(bool)>,
    ) {
        done(false);
    }
    pub fn blocker_remove(_identifier: &str, _n: usize) {}
    pub fn blocker_status() -> BlockerStatus {
        BlockerStatus::Unsupported
    }
    pub fn blocker_apply(_webview: &Webview, _enabled: std::collections::HashSet<String>) {}
    pub fn set_page_policies(_webview: &Webview, _block_popups: bool, _fraud_warnings: bool) {}
    #[cfg(debug_assertions)]
    pub fn safe_browsing_warning_shown(_webview: &Webview) -> bool {
        false
    }
    #[cfg(debug_assertions)]
    pub fn store_of(_webview: &Webview) -> super::StoreKind {
        super::StoreKind::default()
    }
    pub fn system_reduce_transparency() -> bool {
        false
    }
    pub fn hour24() -> Option<bool> {
        None
    }
    /// (Untested stub: "system" stays dark, as before.)
    pub fn system_dark() -> bool {
        true
    }
}

pub use imp::*;

#[cfg(test)]
mod tests {
    use super::StoreKind;

    #[test]
    fn downloads_are_never_retried_with_another_profiles_logins() {
        let default = StoreKind::default();
        let private = StoreKind {
            private: true,
            id: None,
        };
        let profile = |b: u8| StoreKind {
            private: false,
            id: Some([b; 16]),
        };
        let (work, other) = (profile(7), profile(8));
        // The same store wins, wherever it is.
        for kind in [default, private, work] {
            let i = kind.retry_in(&[other, private, work, default]);
            assert_eq!(
                i,
                [other, private, work, default]
                    .iter()
                    .position(|v| *v == kind)
            );
        }
        // Without one: only the default store's may go through a private
        // tab (no logins); nothing ever through another profile's.
        assert_eq!(default.retry_in(&[work, private]), Some(1));
        assert_eq!(default.retry_in(&[work, other]), None);
        assert_eq!(work.retry_in(&[default, private, other]), None);
        assert_eq!(private.retry_in(&[default, work]), None);
    }

    /// `imp::with_view` takes back the three +1 retains tauri-runtime-wry
    /// 2.11 hands over per `with_webview` call (`Retained::into_raw`, no
    /// `Drop` on `PlatformWebview`). A newer runtime may release them
    /// itself — then `with_view` would over-release and crash: re-read its
    /// `WebviewMessage::WithWebview` before moving past 2.11.
    #[test]
    fn with_webview_hands_over_retains() {
        let lock = include_str!("../Cargo.lock");
        let version = lock
            .split("[[package]]")
            .find(|p| p.contains("name = \"tauri-runtime-wry\""))
            .and_then(|p| p.lines().find(|l| l.starts_with("version = ")))
            .unwrap_or_default();
        assert!(
            version.starts_with("version = \"2.11."),
            "tauri-runtime-wry is now {version}: re-check native::with_view's retain handling"
        );
    }
}
