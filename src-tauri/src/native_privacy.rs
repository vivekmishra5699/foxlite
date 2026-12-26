//! WebKit hooks behind the privacy features (macOS; no-ops elsewhere):
//!
//!   - HTTPS-first: the main-frame `http:` check inside Foxlite's existing
//!     navigation-policy hook, a `didFailProvisionalNavigation` method added
//!     to wry's navigation delegate, an upgraded load with a short timeout and
//!     WebKit's error-page load for the interstitial (see `https_first.rs`);
//!   - Intelligent Tracking Prevention: read / switch on a data store's
//!     `_resourceLoadStatisticsEnabled` (+ full third-party cookie blocking);
//!   - fingerprinting protection: WebKit's own Advanced Fingerprinting
//!     Protection bit on the tab's default `WKWebpagePreferences`;
//!   - per-site blocking (`blocking.rs`): WebKit's navigation-policy callback
//!     that also takes the page's preferences, where the ad and tracker lists
//!     are switched off for that one load;
//!   - clearing website data with a completion, and an
//!     `applicationShouldTerminate:` hook so ⌘Q waits for it;
//!   - data stores by identifier (`profiles.rs`): is that possible here, and
//!     removing a deleted profile's.

use crate::https_first::NavCheck;

/// A main-frame `http:` navigation of tab or pop-up `label`: `true` =
/// cancel it.
pub type HttpsPolicy = Box<dyn Fn(&str, &NavCheck) -> bool>;
/// A provisional load failed: (tab or pop-up, failing URL, error domain,
/// code, private). `true` = HTTPS-first has a question about it.
pub type HttpsFailed = Box<dyn Fn(&str, Option<&str>, &str, isize, bool) -> bool>;

/// What the HTTPS-first hooks call (main thread, inside WebKit callouts).
pub struct HttpsHooks {
    pub policy: HttpsPolicy,
    pub failed: HttpsFailed,
}

/// Are ads and trackers blocked on pages of this host? (host, private tab)
pub type BlockingLookup = Box<dyn Fn(&str, bool) -> bool>;

/// `applicationShouldTerminate:` → the app wants to quit. Return `true` to
/// make AppKit wait, then call the given closure: quit (`true`) or stay.
pub type QuitHook = Box<dyn Fn(Box<dyn FnOnce(bool)>) -> bool>;

/// Longest the quit waits for WebKit to clear data.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const QUIT_TIMEOUT_SECS: f64 = 8.0;

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::ptr::null;
    use std::rc::Rc;
    use std::sync::OnceLock;

    use block2::{Block, RcBlock};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Imp, NSObject, Sel};
    use objc2::{class, define_class, msg_send, sel, MainThreadMarker, Message};
    use objc2_foundation::{ns_string, NSError, NSObjectProtocol, NSString, NSURL, NSUUID};
    use objc2_web_kit::{WKNavigationAction, WKWebView};
    use tauri::Webview;

    use super::{BlockingLookup, HttpsHooks, QuitHook, QUIT_TIMEOUT_SECS};
    use crate::https_first::{NavCheck, NavKind};
    use crate::native::{is_private_view, view_label, with_view};
    use crate::profiles::StoreId;

    thread_local! {
        static HTTPS: RefCell<Option<Rc<HttpsHooks>>> = const { RefCell::new(None) };
        static BLOCKING: RefCell<Option<Rc<BlockingLookup>>> = const { RefCell::new(None) };
        static QUIT_HOOK: RefCell<Option<QuitHook>> = const { RefCell::new(None) };
        static QUIT_INSTALLED: Cell<bool> = const { Cell::new(false) };
        static QUIT_WAITING: Cell<bool> = const { Cell::new(false) };
        static QUIT_REPLIED: Cell<bool> = const { Cell::new(false) };
        static HELPER: RefCell<Option<Retained<QuitHelper>>> = const { RefCell::new(None) };
    }

    pub fn set_https_hooks(hooks: HttpsHooks) {
        HTTPS.with(|h| *h.borrow_mut() = Some(Rc::new(hooks)));
    }

    fn https_hooks() -> Option<Rc<HttpsHooks>> {
        HTTPS.with(|h| h.borrow().clone())
    }

    // ---- HTTPS-first ----------------------------------------------------------

    /// From `native::decide_policy`, for every navigation of every wry
    /// webview: `true` = HTTPS-first took it over (cancel). Cheap for the
    /// common case — subframes and anything that isn't `http:` return after
    /// a property read or two.
    ///
    /// # Safety
    /// `view` / `action` are the live objects of the policy callout.
    pub unsafe fn https_policy(view: &WKWebView, action: &WKNavigationAction) -> bool {
        let frame: *mut AnyObject = msg_send![action, targetFrame];
        if frame.is_null() {
            return false; // a new window: `on_new_window` handles it
        }
        let main: bool = msg_send![frame, isMainFrame];
        if !main {
            return false;
        }
        let request = action.request();
        let Some(url) = request.URL().and_then(|u| u.absoluteString()) else {
            return false;
        };
        let url = url.to_string();
        if !url
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("http:"))
        {
            return false;
        }
        let Some(hooks) = https_hooks() else {
            return false;
        };
        // A tab, or a pop-up window (sign-in, payment); not the chrome.
        let Some(label) = view_label(view) else {
            return false;
        };
        let method: Option<Retained<NSString>> = msg_send![&*request, HTTPMethod];
        let get = method.is_none_or(|m| m.to_string().eq_ignore_ascii_case("GET"));
        let redirect = action
            .respondsToSelector(sel!(_isRedirect))
            .then(|| -> bool { msg_send![action, _isRedirect] });
        let user = action
            .respondsToSelector(sel!(_isUserInitiated))
            .then(|| -> bool { msg_send![action, _isUserInitiated] });
        // Who asked: the security origin of the frame that started it.
        let source_frame: *mut AnyObject = msg_send![action, sourceFrame];
        let source = source_frame.as_ref().and_then(|f| {
            let origin: Option<Retained<AnyObject>> = msg_send![f, securityOrigin];
            let host: Option<Retained<NSString>> = origin.and_then(|o| msg_send![&*o, host]);
            host.map(|h| h.to_string()).filter(|h| !h.is_empty())
        });
        // Only the view's own page counts, and only once it is ours: not one
        // that opened this pop-up, nor the one that was here before.
        let from_interstitial = source_frame.as_ref().is_some_and(|f| {
            let of: *mut WKWebView = msg_send![f, webView];
            let main: bool = msg_send![f, isMainFrame];
            main && std::ptr::eq(of, view) && crate::native::shows_interstitial(view)
        });
        let store = crate::native::store_kind(view);
        let nav = NavCheck {
            url,
            kind: NavKind::from_wk(action.navigationType().0),
            get,
            redirect,
            user,
            private: store.private,
            store: store.id,
            source,
            from_interstitial,
        };
        (hooks.policy)(&label, &nav)
    }

    // ---- per-site blocking ----------------------------------------------------

    pub fn set_blocking_lookup(lookup: BlockingLookup) {
        BLOCKING.with(|b| *b.borrow_mut() = Some(Rc::new(lookup)));
    }

    /// The preferences WebKit hands out are this load's own copy, so there is
    /// nothing to undo: a site whose ads the owner lets through gets its page
    /// (and every frame in it) without the ad, tracker and annoyance lists;
    /// the malware / phishing lists stay.
    unsafe fn apply_site_blocking(
        view: &WKWebView,
        action: &WKNavigationAction,
        prefs: &AnyObject,
    ) {
        let frame: *mut AnyObject = msg_send![action, targetFrame];
        let main: bool = !frame.is_null() && msg_send![frame, isMainFrame];
        // Never an agent's tab: its local-network rules are such a list too.
        if !main || crate::agent::mac::is_agent_view(view) || view_label(view).is_none() {
            return;
        }
        let Some(lookup) = BLOCKING.with(|b| b.borrow().clone()) else {
            return;
        };
        let Some(host) = action.request().URL().and_then(|u| u.host()) else {
            return;
        };
        if lookup(
            &host.to_string().to_ascii_lowercase(),
            is_private_view(view),
        ) {
            return;
        }
        let has = |sel: Sel| -> bool { msg_send![prefs, respondsToSelector: sel] };
        if has(sel!(_setContentRuleListsEnabled:exceptions:)) {
            let keep: Retained<AnyObject> = msg_send![class!(NSMutableSet), new];
            for id in crate::native::security_list_ids() {
                let _: () = msg_send![&*keep, addObject: &*id];
            }
            let _: () = msg_send![prefs, _setContentRuleListsEnabled: false, exceptions: &*keep];
        } else if has(sel!(_setContentBlockersEnabled:)) {
            // Older WebKit: all lists or none.
            let _: () = msg_send![prefs, _setContentBlockersEnabled: false];
        }
    }

    type PrefsPolicyImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut WKWebView,
        *mut WKNavigationAction,
        *mut AnyObject,
        *mut Block<dyn Fn(isize, *mut AnyObject)>,
    );

    /// `webView:decidePolicyForNavigationAction:preferences:decisionHandler:`
    /// — WebKit prefers it to the callback without preferences, which wry
    /// has and `native` wraps. That one still decides; this one only adds
    /// the page's preferences to its answer.
    unsafe extern "C-unwind" fn decide_with_preferences(
        this: *mut AnyObject,
        _sel: Sel,
        view: *mut WKWebView,
        action: *mut WKNavigationAction,
        prefs: *mut AnyObject,
        handler: *mut Block<dyn Fn(isize, *mut AnyObject)>,
    ) {
        let (Some(handler), Some(prefs)) = (RcBlock::copy(handler), Retained::retain(prefs)) else {
            return;
        };
        if let (Some(v), Some(a)) = (view.as_ref(), action.as_ref()) {
            crate::native::note_start(v, a);
            apply_site_blocking(v, a, &prefs);
        }
        let going = view
            .as_ref()
            .zip(action.as_ref())
            .map(|(v, a)| (v.retain(), a.retain()));
        let answer = RcBlock::new(move |policy: isize| {
            // WKNavigationActionPolicyAllow
            if let Some((v, a)) = going.as_ref().filter(|_| policy == 1) {
                main_frame_leaves(v, a);
            }
            handler.call((policy, Retained::as_ptr(&prefs) as *mut AnyObject));
        });
        let _: () = msg_send![
            this,
            webView: view,
            decidePolicyForNavigationAction: action,
            decisionHandler: &*answer
        ];
    }

    type FailImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut WKWebView,
        *mut AnyObject,
        *mut NSError,
    );

    /// `webView:didFailProvisionalNavigation:withError:` (wry has none).
    unsafe extern "C-unwind" fn did_fail_provisional(
        _this: *mut AnyObject,
        _sel: Sel,
        view: *mut WKWebView,
        _navigation: *mut AnyObject,
        error: *mut NSError,
    ) {
        let (Some(view), Some(error)) = (view.as_ref(), error.as_ref()) else {
            return;
        };
        let Some(label) = view_label(view) else {
            return;
        };
        // WebKitErrorFrameLoadInterruptedByPolicyChange: an answer came, but
        // it is a download or has no content.
        let answered = error.code() == 102 && error.domain().to_string() == "WebKitErrorDomain";
        crate::http_auth::load_ended(&label, answered);
        let Some(hooks) = https_hooks() else {
            return;
        };
        let info: Option<Retained<AnyObject>> = msg_send![error, userInfo];
        let failing = info.and_then(|info| {
            let u: *mut AnyObject =
                msg_send![&*info, objectForKey: ns_string!("NSErrorFailingURLKey")];
            let u = u.as_ref()?;
            let is_url: bool = msg_send![u, respondsToSelector: sel!(absoluteString)];
            if !is_url {
                return None;
            }
            let s: Option<Retained<NSString>> = msg_send![u, absoluteString];
            s.map(|s| s.to_string())
        });
        let domain = error.domain().to_string();
        let (failing, code) = (failing.as_deref(), error.code());
        if !(hooks.failed)(&label, failing, &domain, code, is_private_view(view)) {
            crate::error_page::failed(view, &label, failing, &domain, code);
        }
    }

    /// A new page starts loading in the main frame: a login question of the
    /// page before is void (`http_auth`).
    unsafe fn main_frame_leaves(view: &WKWebView, action: &WKNavigationAction) {
        let frame: *mut AnyObject = msg_send![action, targetFrame];
        let main: bool = !frame.is_null() && msg_send![frame, isMainFrame];
        let Some(label) = view_label(view).filter(|_| main) else {
            return;
        };
        if crate::native::owner_started(&label) {
            crate::external_links::left(&label);
        }
        if crate::http_auth::involved(&label) {
            if crate::native::is_redirect(action) {
                // The server's answer to a login, if one was given.
                crate::http_auth::taken(&label);
            }
            crate::http_auth::left(&label, crate::native::owner_started(&label));
        }
    }

    /// Give wry's navigation-delegate class the callbacks it lacks. Must run
    /// before the first tab (WebKit caches a delegate's methods when it is
    /// set) — called from `native::install_page_hooks`.
    ///
    /// # Safety
    /// `nav_class` is wry's live navigation-delegate class.
    pub unsafe fn install_nav_methods(nav_class: *mut AnyClass) {
        crate::http_auth::install(nav_class);
        crate::error_page::install(nav_class);
        let added = objc2::ffi::class_addMethod(
            nav_class,
            sel!(webView:decidePolicyForNavigationAction:preferences:decisionHandler:),
            std::mem::transmute::<PrefsPolicyImp, Imp>(decide_with_preferences as PrefsPolicyImp),
            c"v@:@@@@?".as_ptr(),
        );
        crate::dbg_log!(
            "page hooks: policy with preferences {}",
            if added.as_bool() {
                "added"
            } else {
                "already there (kept)"
            }
        );
        let added = objc2::ffi::class_addMethod(
            nav_class,
            sel!(webView:didFailProvisionalNavigation:withError:),
            std::mem::transmute::<FailImp, Imp>(did_fail_provisional as FailImp),
            c"v@:@@@".as_ptr(),
        );
        crate::dbg_log!(
            "page hooks: provisional-failure callback {}",
            if added.as_bool() {
                "added"
            } else {
                "already there (kept)"
            }
        );
    }

    /// Load `url` in the tab with a request timeout (the HTTPS-first try).
    pub fn load_url_with_timeout(webview: &Webview, url: &str, secs: f64) {
        let (label, url) = (webview.label().to_string(), url.to_string());
        with_view(webview, move |v| load_in(v, &label, &url, None, secs));
    }

    /// Show `html` as the page for `url` the way WebKit shows error pages:
    /// the back/forward item and the address stay `url`, Reload retries it.
    /// `base` is where it says it comes from (`https_first::OWN_PAGE`,
    /// `error_page::PAGE`).
    pub fn load_error_page(webview: &Webview, base: &'static str, html: &str, url: &str) {
        let label = webview.label().to_string();
        let (html, url) = (html.to_string(), url.to_string());
        with_view(webview, move |v| {
            load_in(v, &label, &url, Some((base, &html)), 0.0)
        });
    }

    /// Load `url` in `v` (tab or pop-up `label`), or show a page (base,
    /// HTML) for it.
    pub(crate) fn load_in(
        v: &WKWebView,
        label: &str,
        url: &str,
        page: Option<(&str, &str)>,
        secs: f64,
    ) {
        crate::native::repeat_start(label, url);
        let Some(u) = NSURL::URLWithString(&NSString::from_str(url)) else {
            return;
        };
        unsafe {
            let Some((base, html)) = page else {
                // NSURLRequestUseProtocolCachePolicy = 0
                let request: Retained<AnyObject> = msg_send![
                    class!(NSURLRequest),
                    requestWithURL: &*u,
                    cachePolicy: 0usize,
                    timeoutInterval: secs
                ];
                let _: *mut AnyObject = msg_send![v, loadRequest: &*request];
                return;
            };
            let html = NSString::from_str(html);
            let base = NSURL::URLWithString(&NSString::from_str(base)).unwrap_or_else(|| u.clone());
            if v.respondsToSelector(sel!(_loadAlternateHTMLString:baseURL:forUnreachableURL:)) {
                let _: () = msg_send![
                    v,
                    _loadAlternateHTMLString: &*html,
                    baseURL: &*base,
                    forUnreachableURL: &*u
                ];
            } else {
                let _: *mut AnyObject = msg_send![v, loadHTMLString: &*html, baseURL: &*base];
            }
        }
    }

    // ---- Intelligent Tracking Prevention ------------------------------------

    unsafe fn store_of(v: &WKWebView) -> Option<Retained<AnyObject>> {
        let config: Retained<AnyObject> = msg_send![v, configuration];
        msg_send![&*config, websiteDataStore]
    }

    unsafe fn default_store() -> Option<Retained<AnyObject>> {
        msg_send![class!(WKWebsiteDataStore), defaultDataStore]
    }

    unsafe fn itp_of(store: &AnyObject) -> Option<bool> {
        let readable: bool =
            msg_send![store, respondsToSelector: sel!(_resourceLoadStatisticsEnabled)];
        readable.then(|| msg_send![store, _resourceLoadStatisticsEnabled])
    }

    /// Switch ITP (and full third-party cookie blocking) on for `store` if
    /// WebKit has it off. Returns the state afterwards.
    unsafe fn ensure_itp(store: &AnyObject) -> Option<bool> {
        if itp_of(store)? {
            return Some(true);
        }
        let _: () = msg_send![store, _setResourceLoadStatisticsEnabled: true];
        let mode = sel!(_setThirdPartyCookieBlockingMode:onlyOnSitesWithoutUserInteraction:completionHandler:);
        let can_block: bool = msg_send![store, respondsToSelector: mode];
        if can_block {
            let done = RcBlock::new(|| {});
            let _: () = msg_send![
                store,
                _setThirdPartyCookieBlockingMode: true,
                onlyOnSitesWithoutUserInteraction: false,
                completionHandler: &*done
            ];
        }
        crate::dbg_log!("tracking prevention was off for a data store — switched on");
        itp_of(store)
    }

    /// ITP on the normal (persistent) session's data store, switched on if
    /// it was off. `None`: this WebKit doesn't say.
    pub fn ensure_tracking_prevention_default() -> Option<bool> {
        unsafe { ensure_itp(&*default_store()?) }
    }

    /// The same for the data store of a tab (a private tab has its own).
    pub fn ensure_tracking_prevention(webview: &Webview) {
        with_view(webview, |v| unsafe {
            if let Some(store) = store_of(v) {
                ensure_itp(&store);
            }
        });
    }

    /// Read-only: ITP on the normal session's store.
    pub fn tracking_prevention_default() -> Option<bool> {
        unsafe { itp_of(&*default_store()?) }
    }

    /// Read-only: ITP on a webview's store (self-test).
    #[cfg(debug_assertions)]
    pub fn tracking_prevention(webview: &Webview) -> Option<bool> {
        let out = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0));
        let o = out.clone();
        with_view(webview, move |v| unsafe {
            let state = store_of(v).and_then(|s| itp_of(&s));
            o.store(
                match state {
                    Some(true) => 2,
                    Some(false) => 1,
                    None => 0,
                },
                std::sync::atomic::Ordering::SeqCst,
            );
        });
        match out.load(std::sync::atomic::Ordering::SeqCst) {
            2 => Some(true),
            1 => Some(false),
            _ => None,
        }
    }

    // ---- fingerprinting protection ------------------------------------------

    /// `AdvancedPrivacyProtections::FingerprintingProtections` in WebKit's
    /// `_WKWebsiteNetworkConnectionIntegrityPolicy` — what Safari uses for
    /// Advanced Fingerprinting Protection: noise in canvas and audio
    /// *readback* (salted per page and site; drawing and drawn images are
    /// untouched), and `screen` reports the window size.
    const FINGERPRINTING_PROTECTIONS: usize = 1 << 6;

    fn macos_major() -> u32 {
        macos_version().0
    }

    /// The macOS version, major and minor (0.0 if it can't be read).
    pub fn macos_version() -> (u32, u32) {
        static VERSION: OnceLock<(u32, u32)> = OnceLock::new();
        *VERSION.get_or_init(|| {
            let mut buf = [0u8; 32];
            let mut len = buf.len();
            let rc = unsafe {
                libc::sysctlbyname(
                    c"kern.osproductversion".as_ptr(),
                    buf.as_mut_ptr().cast(),
                    &mut len,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if rc != 0 {
                return (0, 0);
            }
            let text = std::str::from_utf8(&buf[..len.saturating_sub(1)]).unwrap_or("");
            let mut parts = text.split('.').map(|n| n.parse().unwrap_or(0));
            (parts.next().unwrap_or(0), parts.next().unwrap_or(0))
        })
    }

    /// The WebKit switch exists here. Gated to macOS 14+ (Safari 17, where
    /// the bit means Advanced Fingerprinting Protection) and checked at
    /// runtime, so an older or changed WebKit leaves pages untouched.
    pub fn fingerprint_supported() -> bool {
        static OK: OnceLock<bool> = OnceLock::new();
        *OK.get_or_init(|| unsafe {
            let has: bool = msg_send![
                class!(WKWebpagePreferences),
                instancesRespondToSelector: sel!(_setNetworkConnectionIntegrityPolicy:)
            ];
            macos_major() >= 14 && has
        })
    }

    /// Turn the protection on/off for a webview's next page loads (WebKit
    /// reads the default webpage preferences per navigation).
    pub fn set_fingerprint_protection(webview: &Webview, on: bool) {
        if !fingerprint_supported() {
            return;
        }
        with_view(webview, move |v| unsafe {
            let config: Retained<AnyObject> = msg_send![v, configuration];
            let prefs: Option<Retained<AnyObject>> = msg_send![&*config, defaultWebpagePreferences];
            let Some(prefs) = prefs else { return };
            let now: usize = msg_send![&*prefs, _networkConnectionIntegrityPolicy];
            let want = if on {
                now | FINGERPRINTING_PROTECTIONS
            } else {
                now & !FINGERPRINTING_PROTECTIONS
            };
            if want != now {
                let _: () = msg_send![&*prefs, _setNetworkConnectionIntegrityPolicy: want];
            }
        });
    }

    // ---- website data -------------------------------------------------------

    const CACHE_TYPES: [&str; 2] = ["WKWebsiteDataTypeDiskCache", "WKWebsiteDataTypeMemoryCache"];

    /// WebKit can keep data stores apart by identifier (`profiles.rs`):
    /// macOS 14+. Before that wry silently uses the default store instead.
    pub fn data_stores_supported() -> bool {
        macos_major() >= 14
    }

    /// The data store with identifier `id` (`None`: the default one).
    unsafe fn store_for(id: Option<StoreId>) -> Option<Retained<AnyObject>> {
        let Some(id) = id else {
            return default_store();
        };
        if !data_stores_supported() {
            return None;
        }
        let uuid = NSUUID::from_bytes(id);
        msg_send![class!(WKWebsiteDataStore), dataStoreForIdentifier: &*uuid]
    }

    /// Delete the data store `id` with everything in it. `done` gets whether
    /// it is gone (also when there never was one); WebKit refuses while a
    /// web view of this process has used it.
    pub fn remove_data_store(id: StoreId, done: Box<dyn FnOnce(bool)>) {
        if !data_stores_supported() {
            done(false);
            return;
        }
        unsafe {
            // Not optional: as the first WebKit call of a process,
            // `removeDataStoreForIdentifier:` crashes (seen on macOS 27) —
            // asking for the default store sets WebKit up.
            let _ = default_store();
            let uuid = NSUUID::from_bytes(id);
            let done = RefCell::new(Some(done));
            let block = RcBlock::new(move |error: *mut NSError| {
                if let Some(e) = error.as_ref() {
                    crate::dbg_log!("data store not removed: {}", e.localizedDescription());
                }
                if let Some(done) = done.borrow_mut().take() {
                    done(error.is_null());
                }
            });
            let _: () = msg_send![
                class!(WKWebsiteDataStore),
                removeDataStoreForIdentifier: &*uuid,
                completionHandler: &*block
            ];
        }
    }

    /// Remove website data of `stores` (`None` = the default one, the
    /// built-in profile's): `site_data` = cookies, storage, service workers,
    /// HSTS / alt-svc / tracking-prevention records…; `cache` = the HTTP
    /// disk and memory caches. With the site data go the logins given to
    /// login prompts (`clear_logins`).
    /// `done` runs on the main thread when WebKit has finished with all of
    /// them (they are cleared at the same time).
    pub fn clear_website_data(
        stores: Vec<Option<StoreId>>,
        site_data: bool,
        cache: bool,
        done: Box<dyn FnOnce()>,
    ) {
        let stores: Vec<_> = stores
            .into_iter()
            .filter_map(|id| unsafe { store_for(id) })
            .collect();
        if stores.is_empty() || !(site_data || cache) {
            done();
            return;
        }
        let left = Rc::new(Cell::new(stores.len()));
        let done = Rc::new(RefCell::new(Some(done)));
        for store in &stores {
            let (left, done) = (left.clone(), done.clone());
            clear_store(
                store,
                site_data,
                cache,
                Box::new(move || {
                    left.set(left.get() - 1);
                    if left.get() == 0 {
                        if let Some(done) = done.borrow_mut().take() {
                            done();
                        }
                    }
                }),
            );
        }
    }

    pub(crate) fn clear_store(
        store: &AnyObject,
        site_data: bool,
        cache: bool,
        done: Box<dyn FnOnce()>,
    ) {
        unsafe {
            let types: Retained<AnyObject> = if site_data {
                let private = sel!(_allWebsiteDataTypesIncludingPrivate);
                let has_private: bool =
                    msg_send![class!(WKWebsiteDataStore), respondsToSelector: private];
                let all: Retained<AnyObject> = if has_private {
                    msg_send![
                        class!(WKWebsiteDataStore),
                        _allWebsiteDataTypesIncludingPrivate
                    ]
                } else {
                    msg_send![class!(WKWebsiteDataStore), allWebsiteDataTypes]
                };
                let types: Retained<AnyObject> = msg_send![&*all, mutableCopy];
                // (Not with the others: `clear_logins`.)
                let _: () = msg_send![&*types, removeObject: &*NSString::from_str(LOGINS)];
                if !cache {
                    for t in CACHE_TYPES {
                        let _: () = msg_send![&*types, removeObject: &*NSString::from_str(t)];
                    }
                }
                types
            } else {
                let types: Retained<AnyObject> = msg_send![class!(NSMutableSet), set];
                for t in CACHE_TYPES {
                    let _: () = msg_send![&*types, addObject: &*NSString::from_str(t)];
                }
                types
            };
            let since: Retained<AnyObject> = msg_send![class!(NSDate), distantPast];
            if site_data {
                let (of, types) = (store.retain(), types);
                clear_logins(
                    store,
                    Box::new(move || remove_data(&of, &types, &since, done)),
                );
            } else {
                remove_data(store, &types, &since, done);
            }
        }
    }

    unsafe fn remove_data(
        store: &AnyObject,
        types: &AnyObject,
        since: &AnyObject,
        done: Box<dyn FnOnce()>,
    ) {
        let done = RefCell::new(Some(done));
        let block = RcBlock::new(move || {
            if let Some(done) = done.borrow_mut().take() {
                done();
            }
        });
        let _: () = msg_send![
            store,
            removeDataOfTypes: types,
            modifiedSince: since,
            completionHandler: &*block
        ];
    }

    /// The kind of data the logins given to login prompts (`http_auth`) are.
    /// WebKit doesn't count them among a store's website data by itself.
    const LOGINS: &str = "_WKWebsiteDataTypeCredentials";

    /// Forget the logins `store` got for login prompts: WebKit keeps them for
    /// as long as Foxlite runs. Only those. What is saved for good — in the
    /// Keychain, by whichever program — isn't a site's data: from a profile's
    /// store WebKit would take that too, unless asked for what came after a
    /// moment in time (any; it doesn't look at when).
    pub(crate) fn clear_logins(store: &AnyObject, done: Box<dyn FnOnce()>) {
        unsafe {
            let logins: Retained<AnyObject> =
                msg_send![class!(NSSet), setWithObject: &*NSString::from_str(LOGINS)];
            let since: Retained<AnyObject> =
                msg_send![class!(NSDate), dateWithTimeIntervalSince1970: 1.0f64];
            remove_data(store, &logins, &since, done);
        }
    }

    /// [`clear_logins`] for the store `webview` uses.
    pub fn clear_logins_of(webview: &Webview) {
        with_view(webview, |v| unsafe {
            if let Some(store) = store_of(v) {
                clear_logins(&store, Box::new(|| {}));
            }
        });
    }

    /// Self-test: (cookies, sites with HTTP-cache records) in the normal
    /// session.
    #[cfg(debug_assertions)]
    pub fn count_website_data(report: Box<dyn FnOnce(usize, Vec<String>)>) {
        unsafe {
            let Some(store) = default_store() else {
                report(usize::MAX, vec!["(no data store)".into()]);
                return;
            };
            let cookies: Retained<AnyObject> = msg_send![&*store, httpCookieStore];
            let report = RefCell::new(Some(report));
            let store2 = store.clone();
            let on_cookies = RcBlock::new(move |list: *mut AnyObject| {
                let n: usize = if list.is_null() {
                    0
                } else {
                    msg_send![list, count]
                };
                let types: Retained<AnyObject> = msg_send![class!(NSMutableSet), set];
                for t in CACHE_TYPES {
                    let _: () = msg_send![&*types, addObject: &*NSString::from_str(t)];
                }
                let report = RefCell::new(report.borrow_mut().take());
                let on_records = RcBlock::new(move |records: *mut AnyObject| {
                    let mut sites = Vec::new();
                    if let Some(records) =
                        (records as *mut objc2_foundation::NSArray<AnyObject>).as_ref()
                    {
                        for r in records.iter() {
                            let name: Option<Retained<NSString>> = msg_send![&*r, displayName];
                            sites.push(name.map(|n| n.to_string()).unwrap_or_default());
                        }
                    }
                    if let Some(r) = report.borrow_mut().take() {
                        r(n, sites);
                    }
                });
                let _: () = msg_send![
                    &*store2,
                    fetchDataRecordsOfTypes: &*types,
                    completionHandler: &*on_records
                ];
            });
            let _: () = msg_send![&*cookies, getAllCookies: &*on_cookies];
        }
    }

    // ---- quit ------------------------------------------------------------------

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = objc2::MainThreadOnly]
        #[name = "FoxliteQuitHelper"]
        struct QuitHelper;

        impl QuitHelper {
            #[unsafe(method(reply))]
            fn reply(&self) {
                reply_terminate(true);
            }

            #[unsafe(method(stay))]
            fn stay(&self) {
                reply_terminate(false);
            }

            #[unsafe(method(terminate))]
            fn terminate(&self) {
                // It is being asked about already? A second `terminate:` quits
                // at once, without asking.
                if QUIT_WAITING.get() {
                    return;
                }
                unsafe {
                    let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
                    let _: () = msg_send![app, terminate: null::<AnyObject>()];
                }
            }
        }

        unsafe impl NSObjectProtocol for QuitHelper {}
    );

    fn helper() -> Option<Retained<QuitHelper>> {
        HELPER.with(|h| {
            let mut h = h.borrow_mut();
            if h.is_none() {
                let mtm = MainThreadMarker::new()?;
                let this = mtm.alloc::<QuitHelper>().set_ivars(());
                *h = Some(unsafe { msg_send![super(this), init] });
            }
            h.clone()
        })
    }

    /// Run a helper method on a later run-loop turn, in the common modes —
    /// so it also fires while AppKit waits on `NSTerminateLater`, and never
    /// from inside an event-loop callback.
    fn perform_later(sel: Sel, delay: f64) {
        let Some(h) = helper() else { return };
        let modes = objc2_foundation::NSArray::from_slice(&[ns_string!("kCFRunLoopCommonModes")]);
        unsafe {
            let _: () = msg_send![
                &*h,
                performSelector: sel,
                withObject: null::<AnyObject>(),
                afterDelay: delay,
                inModes: &*modes
            ];
        }
    }

    /// The one reply to a quit AppKit waits with.
    fn reply_terminate(quit: bool) {
        if !QUIT_WAITING.get() || QUIT_REPLIED.replace(true) {
            return;
        }
        if !quit {
            // The next ⌘Q asks again.
            QUIT_WAITING.set(false);
            QUIT_REPLIED.set(false);
        }
        unsafe {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let _: () = msg_send![app, replyToApplicationShouldTerminate: quit];
        }
    }

    /// WebKit is clearing data: the quit waits for it, but not for ever.
    pub fn quit_at_the_latest() {
        perform_later(sel!(reply), QUIT_TIMEOUT_SECS);
    }

    type ShouldTerminateImp =
        unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> usize;

    unsafe extern "C-unwind" fn should_terminate(
        _this: *mut AnyObject,
        _sel: Sel,
        _app: *mut AnyObject,
    ) -> usize {
        const NOW: usize = 1; // NSTerminateNow
        const LATER: usize = 2; // NSTerminateLater
        if QUIT_WAITING.get() {
            return LATER;
        }
        let wait = QUIT_HOOK.with(|h| {
            let reply = |quit: bool| {
                perform_later(if quit { sel!(reply) } else { sel!(stay) }, 0.0);
            };
            h.borrow()
                .as_ref()
                .is_some_and(|hook| hook(Box::new(reply)))
        });
        if !wait {
            return NOW;
        }
        QUIT_WAITING.set(true);
        LATER
    }

    /// Ask AppKit before quitting — every quit (⌘Q, the Dock, logout,
    /// `app.exit` via [`request_quit`]) passes `applicationShouldTerminate:`.
    /// tao's app delegate doesn't implement it, so it is added to its class.
    pub fn install_quit_hook(hook: QuitHook) -> bool {
        QUIT_HOOK.with(|h| *h.borrow_mut() = Some(hook));
        let installed = unsafe {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let delegate: *mut AnyObject = msg_send![app, delegate];
            match delegate.as_ref() {
                None => false,
                Some(d) => {
                    let added = objc2::ffi::class_addMethod(
                        d.class() as *const AnyClass as *mut AnyClass,
                        sel!(applicationShouldTerminate:),
                        std::mem::transmute::<ShouldTerminateImp, Imp>(
                            should_terminate as ShouldTerminateImp,
                        ),
                        c"Q@:@".as_ptr(),
                    );
                    if added.as_bool() {
                        // AppKit notes a delegate's optional methods when it
                        // is set: set it again so the new one is seen.
                        let _: () = msg_send![app, setDelegate: delegate];
                    }
                    added.as_bool()
                }
            }
        };
        crate::dbg_log!("quit hook installed: {installed}");
        QUIT_INSTALLED.with(|q| q.set(installed));
        installed
    }

    pub fn quit_hook_installed() -> bool {
        QUIT_INSTALLED.with(|q| q.get())
    }

    /// Quit through AppKit (`terminate:`) on a later run-loop turn — the
    /// path ⌘Q takes, so the quit hook runs.
    pub fn request_quit() {
        perform_later(sel!(terminate), 0.0);
    }
}

#[cfg(windows)]
use crate::win::privacy as imp;

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use super::{HttpsHooks, QuitHook};
    use crate::profiles::StoreId;
    use tauri::Webview;

    pub fn set_https_hooks(_hooks: HttpsHooks) {}
    pub fn load_url_with_timeout(_webview: &Webview, _url: &str, _secs: f64) {}
    pub fn load_error_page(_webview: &Webview, _base: &'static str, _html: &str, _url: &str) {}
    pub fn ensure_tracking_prevention_default() -> Option<bool> {
        None
    }
    pub fn ensure_tracking_prevention(_webview: &Webview) {}
    pub fn tracking_prevention_default() -> Option<bool> {
        None
    }
    #[cfg(debug_assertions)]
    pub fn tracking_prevention(_webview: &Webview) -> Option<bool> {
        None
    }
    pub fn macos_version() -> (u32, u32) {
        (0, 0)
    }
    pub fn fingerprint_supported() -> bool {
        false
    }
    pub fn set_fingerprint_protection(_webview: &Webview, _on: bool) {}
    pub fn set_blocking_lookup(_lookup: super::BlockingLookup) {}
    pub fn data_stores_supported() -> bool {
        false
    }
    pub fn remove_data_store(_id: StoreId, done: Box<dyn FnOnce(bool)>) {
        done(false);
    }
    pub fn clear_website_data(
        _stores: Vec<Option<StoreId>>,
        _site_data: bool,
        _cache: bool,
        done: Box<dyn FnOnce()>,
    ) {
        done();
    }
    pub fn clear_logins_of(_webview: &Webview) {}
    #[cfg(debug_assertions)]
    pub fn count_website_data(report: Box<dyn FnOnce(usize, Vec<String>)>) {
        report(0, Vec::new());
    }
    pub fn install_quit_hook(_hook: QuitHook) -> bool {
        false
    }
    pub fn quit_hook_installed() -> bool {
        false
    }
    pub fn request_quit() {}
    pub fn quit_at_the_latest() {}
}

pub use imp::*;
