//! Login prompts of the web's oldest kind: a server answers "401, who are
//! you?" (HTTP Basic, Digest, NTLM) — routers, staging sites, intranets. wry
//! ignores the question, so such a page could only ever show its error.
//!
//! WebKit asks through its navigation delegate
//! (`webView:didReceiveAuthenticationChallenge:completionHandler:`, added in
//! `native_privacy::install_nav_methods`). The answer comes from a sheet on
//! the page's window that says which site asks, whether the password will
//! travel unencrypted, and — when it isn't the site in the address bar —
//! that too. WebKit keeps an accepted login for the session (a private tab's
//! with its own store), or until the owner clears the site data.
//!
//! - A tab in the background doesn't put a sheet over the page in front: its
//!   question waits until the tab is shown (`sync`).
//!   Switching tabs while it shows puts it away until the tab is back, with
//!   what was typed.
//! - Cancel shows the site's own "401" page, and that host doesn't get to
//!   ask again in the tab until the owner goes somewhere (a page reloading
//!   itself changes nothing). After a few refused hosts the whole tab is
//!   quiet: a page can't keep a window under sheets.
//! - The saved login is filled in only when the site in the address bar asks
//!   — never for a frame or picture of another one.
//! - A ticked "Save" waits until the server took the login: until the page
//!   it opens is there. A login nobody answered is not saved.
//! - WebKit's handler is called exactly once whatever happens: answered,
//!   cancelled, tab closed, page left.
//! - Agents' tabs never ask, and neither does the chrome.
//! - Everything else that arrives here (server certificates, client
//!   certificates) gets WebKit's default handling, as without this method.

/// Who asks: what WebKit's NSURLProtectionSpace says.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Space {
    pub https: bool,
    pub host: String,
    pub port: i64,
    pub realm: String,
    pub proxy: bool,
    /// The password is sent as it is (Basic), not hashed.
    pub plain: bool,
}

impl Space {
    fn name(&self) -> String {
        let default = if self.https { 443 } else { 80 };
        if self.port == 0 || self.port == default {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    fn loopback(&self) -> bool {
        self.host == "localhost"
            || self.host.ends_with(".localhost")
            || self
                .host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    }

    /// The site for the password store; a proxy's login isn't a site's.
    #[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
    pub fn site(&self) -> Option<crate::passwords::site::Site> {
        let scheme = if self.https { "https" } else { "http" };
        (!self.proxy)
            .then(|| crate::passwords::site::Site::from_parts(scheme, &self.host, self.port))
            .flatten()
    }
}

/// Hosts whose question the owner cancelled, per tab. Three, and nobody asks
/// in that tab until the owner takes it elsewhere.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
#[derive(Default)]
pub(crate) struct Refusals(Vec<(String, String, bool)>);

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
impl Refusals {
    const ENOUGH: usize = 3;

    pub const fn new() -> Refusals {
        Refusals(Vec::new())
    }

    pub fn add(&mut self, label: &str, space: &Space) {
        if !self.covers(label, space) {
            self.0
                .push((label.to_string(), space.host.clone(), space.proxy));
        }
    }

    pub fn covers(&self, label: &str, space: &Space) -> bool {
        let mut here = self.0.iter().filter(|(l, ..)| l == label);
        here.clone().count() >= Self::ENOUGH
            || here.any(|(_, host, proxy)| *host == space.host && *proxy == space.proxy)
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn any(&self, label: &str) -> bool {
        self.0.iter().any(|(l, ..)| l == label)
    }

    pub fn forget(&mut self, label: &str) {
        self.0.retain(|(l, ..)| l != label);
    }
}

/// A server's text, safe to show in a sentence of ours: one line, no
/// invisible or direction-changing characters, not endless.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn tame(realm: &str) -> String {
    let invisible = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
    };
    let line: String = realm
        .chars()
        .map(|c| if invisible(c) { ' ' } else { c })
        .collect();
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > 80 {
        format!("{}…", line.chars().take(79).collect::<String>())
    } else {
        line
    }
}

/// The sheet's headline and text. `page` is the host in the address bar.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub(crate) fn wording(space: &Space, page: &str, failed: bool) -> (String, String) {
    let name = space.name();
    let title = if space.proxy {
        format!("The proxy server {name} wants a login")
    } else {
        format!("Sign in to {name}")
    };
    let mut lines = Vec::new();
    if failed {
        lines.push("That user name or password wasn't accepted.".to_string());
    }
    if !space.proxy && !page.is_empty() && page != space.host {
        lines.push(format!(
            "{name} is asking, not {page}, the page you are on."
        ));
    }
    let realm = tame(&space.realm);
    if !realm.is_empty() {
        lines.push(format!("The server says: “{realm}”"));
    }
    if space.plain && !space.https && !space.loopback() {
        lines.push("Your password will be sent unencrypted.".to_string());
    }
    (title, lines.join("\n"))
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::{Cell, RefCell};

    use block2::{Block, RcBlock};
    use objc2::rc::{Retained, Weak};
    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
    use objc2::{class, msg_send, sel};
    use objc2_foundation::{ns_string, NSPoint, NSRect, NSSize, NSString, NSURL};
    use objc2_web_kit::WKWebView;
    use tauri::AppHandle;
    use zeroize::Zeroizing;

    use super::{wording, Refusals, Space};
    use crate::native::{is_private_view, view_label};
    use crate::passwords::{self, site::Site, vault::Secret};

    // NSURLSessionAuthChallengeDisposition
    const USE_CREDENTIAL: isize = 0;
    const DEFAULT_HANDLING: isize = 1;

    // NSModalResponse of the sheet
    const SIGN_IN: isize = 1000; // the first button
    const CANCEL: isize = 1001;
    const USE_SAVED: isize = 1002;
    /// Ours: its tab isn't on screen any more.
    const PUT_AWAY: isize = 1999;

    /// WebKit doesn't tell when a frame or a script's request got its
    /// answer: accepted if the server hasn't asked again by then.
    const TAKEN_AFTER: std::time::Duration = std::time::Duration::from_secs(20);

    type Handler = Block<dyn Fn(isize, *mut AnyObject)>;

    /// A question of a page, with every WebKit handler waiting for it (a
    /// page's frames can ask the same thing at once).
    struct Asked {
        id: u64,
        label: String,
        view: Weak<WKWebView>,
        space: Space,
        /// The host of the page the owner is on, or going to, as the address
        /// bar has it.
        page: String,
        /// The page itself is behind this login, not something in it.
        main: bool,
        failed: bool,
        /// The name tried last / the saved login / what was typed before
        /// the sheet was put away.
        user: String,
        pass: Option<Secret>,
        /// There is a saved password for this, which needs Touch ID.
        locked: bool,
        keep: bool,
        handlers: Vec<RcBlock<dyn Fn(isize, *mut AnyObject)>>,
        sheet: Sheet,
    }

    enum Sheet {
        /// Looking for a saved login.
        Soon,
        /// Waits for its tab to be on screen, or another sheet to go.
        Waiting,
        /// On this window.
        Up {
            alert: Retained<AnyObject>,
            window: Retained<AnyObject>,
        },
    }

    /// A login to save once the server has taken it.
    struct Tried {
        id: u64,
        label: String,
        space: Space,
        user: String,
        pass: Secret,
        main: bool,
        view: Weak<WKWebView>,
        /// `TAKEN_AFTER` has passed, but the page was still loading.
        due: bool,
    }

    thread_local! {
        static APP: RefCell<Option<AppHandle>> = const { RefCell::new(None) };
        static ASKED: RefCell<Vec<Asked>> = const { RefCell::new(Vec::new()) };
        static REFUSED: RefCell<Refusals> = const { RefCell::new(Refusals::new()) };
        static TRIED: RefCell<Vec<Tried>> = const { RefCell::new(Vec::new()) };
        static SEQ: Cell<u64> = const { Cell::new(0) };
        /// For `webkit_probe`.
        #[cfg(debug_assertions)]
        static SAVED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub fn init(app: &AppHandle) {
        APP.with(|a| *a.borrow_mut() = Some(app.clone()));
    }

    fn app() -> Option<AppHandle> {
        APP.with(|a| a.borrow().clone())
    }

    type ChallengeImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut WKWebView,
        *mut AnyObject,
        *mut Handler,
    );

    /// # Safety
    /// `nav_class` is wry's live navigation-delegate class.
    pub unsafe fn install(nav_class: *mut AnyClass) {
        let added = objc2::ffi::class_addMethod(
            nav_class,
            sel!(webView:didReceiveAuthenticationChallenge:completionHandler:),
            std::mem::transmute::<ChallengeImp, Imp>(challenged as ChallengeImp),
            c"v@:@@@?".as_ptr(),
        );
        crate::dbg_log!(
            "page hooks: login prompts {}",
            if added.as_bool() {
                "added"
            } else {
                "already there (kept)"
            }
        );
    }

    unsafe fn string(obj: &AnyObject, sel: Sel) -> String {
        let s: Option<Retained<NSString>> = msg_send![obj, performSelector: sel];
        s.map(|s| s.to_string()).unwrap_or_default()
    }

    /// The space of a challenge a name and password can answer.
    unsafe fn space_of(challenge: &AnyObject) -> Option<Space> {
        let space: Option<Retained<AnyObject>> = msg_send![challenge, protectionSpace];
        let space = space?;
        let method = string(&space, sel!(authenticationMethod));
        let plain = match method.as_str() {
            "NSURLAuthenticationMethodHTTPBasic" | "NSURLAuthenticationMethodDefault" => true,
            "NSURLAuthenticationMethodHTTPDigest" | "NSURLAuthenticationMethodNTLM" => false,
            _ => return None,
        };
        let port: isize = msg_send![&*space, port];
        let proxy: bool = msg_send![&*space, isProxy];
        Some(Space {
            https: string(&space, sel!(protocol)).eq_ignore_ascii_case("https"),
            host: string(&space, sel!(host)).to_ascii_lowercase(),
            port: port as i64,
            realm: string(&space, sel!(realm)),
            proxy,
            plain,
        })
    }

    /// The address of the page the owner is on or going to, and whether it
    /// is that page's own load that asks. A page can start a load that hangs
    /// and meanwhile ask in a frame: that is not where the owner is.
    /// Third: the address the owner is shown meanwhile — not yet the one a
    /// redirect led to.
    unsafe fn where_asked(
        label: &str,
        view: &WKWebView,
        challenge: &AnyObject,
    ) -> (String, bool, String) {
        let (url, page) = crate::native::addresses(view);
        let response: Option<Retained<AnyObject>> = msg_send![challenge, failureResponse];
        let asker: Option<Retained<NSURL>> = response.and_then(|r| msg_send![&*r, URL]);
        let asker = asker.and_then(|u| u.absoluteString());
        let bare = |u: &str| u.split('#').next().unwrap_or_default().to_string();
        let main = view.isLoading() && asker.is_some_and(|a| bare(&a.to_string()) == bare(&url));
        let elsewhere = !main && url != page && crate::native::page_started(label);
        let shown = crate::native::address_to_show(label, &url, &page);
        (if elsewhere { page } else { url }, main, shown)
    }

    unsafe extern "C-unwind" fn challenged(
        _this: *mut AnyObject,
        _sel: Sel,
        view: *mut WKWebView,
        challenge: *mut AnyObject,
        handler: *mut Handler,
    ) {
        let Some(handler) = RcBlock::copy(handler) else {
            return;
        };
        let default = || handler.call((DEFAULT_HANDLING, std::ptr::null_mut()));
        let (Some(view), Some(challenge)) = (view.as_ref(), challenge.as_ref()) else {
            default();
            return;
        };
        let Some(space) = space_of(challenge) else {
            default();
            return;
        };
        let label = view_label(view).filter(|_| !crate::agent::mac::is_agent_view(view));
        let Some(label) = label else {
            default();
            return;
        };
        let failures: isize = msg_send![challenge, previousFailureCount];
        let proposed: Option<Retained<AnyObject>> = msg_send![challenge, proposedCredential];
        // `https://name:password@site/`, or one kept from earlier.
        if let Some(c) = proposed.as_ref().filter(|_| failures == 0) {
            let complete: bool = msg_send![&**c, hasPassword];
            if complete {
                handler.call((USE_CREDENTIAL, Retained::as_ptr(c) as *mut AnyObject));
                return;
            }
        }
        // Not accepted: nothing to save, but the owner still wants to.
        let keep = failures > 0
            && TRIED.with(|t| {
                let mut t = t.borrow_mut();
                let before = t.len();
                t.retain(|t| !(t.label == label && t.space == space));
                t.len() < before
            });
        if REFUSED.with(|r| r.borrow().covers(&label, &space)) {
            without(&handler);
            return;
        }
        let user = proposed.map(|c| string(&c, sel!(user))).unwrap_or_default();
        let (page, main, shown) = where_asked(&label, view, challenge);
        // (A page a site made up, `blob:https://…`, is that site's.)
        let site = |u: &str| Site::parse(u.strip_prefix("blob:").unwrap_or(u));
        let (page, shown) = (site(&page), site(&shown));
        let asked = ASKED.with(|a| {
            let mut a = a.borrow_mut();
            // The same question from another frame of the page.
            if let Some(same) = a.iter_mut().find(|q| q.label == label && q.space == space) {
                same.handlers.push(handler.clone());
                return None;
            }
            let id = SEQ.with(|s| {
                s.set(s.get() + 1);
                s.get()
            });
            a.push(Asked {
                id,
                label,
                view: Weak::new(view),
                space: space.clone(),
                page: (if main { &shown } else { &page })
                    .as_ref()
                    .map(|p| p.host().to_string())
                    .unwrap_or_default(),
                main,
                failed: failures > 0,
                user,
                pass: None,
                locked: false,
                keep,
                handlers: vec![handler.clone()],
                sheet: Sheet::Soon,
            });
            Some(id)
        });
        let (Some(id), Some(app)) = (asked, app()) else {
            return;
        };
        // A saved login is filled in for the owner to send — not after it
        // was just refused, and only for the site they are going to or on: a
        // page could frame any other, and a habitual ↵ would log in there.
        match space
            .site()
            .filter(|site| failures == 0 && page.as_ref() == Some(site))
        {
            Some(site) => {
                let realm = space.realm.clone();
                let then = move |app: &AppHandle, found: Option<(String, Option<Secret>)>| {
                    // On the main thread, maybe still inside the callout.
                    crate::tabs::defer_main(app, move |_| ready(id, found));
                };
                passwords::for_prompt(&app, site, realm, Box::new(then));
            }
            None => crate::tabs::defer_main(&app, move |_| ready(id, None)),
        }
    }

    /// Go on without a login: the site's own "401" page.
    fn without(handler: &RcBlock<dyn Fn(isize, *mut AnyObject)>) {
        handler.call((USE_CREDENTIAL, std::ptr::null_mut()));
    }

    /// Question `id` can be shown, when its tab is — with a `saved` login, or
    /// just its name while the password needs Touch ID.
    fn ready(id: u64, saved: Option<(String, Option<Secret>)>) {
        ASKED.with(|a| {
            if let Some(q) = a.borrow_mut().iter_mut().find(|q| q.id == id) {
                q.sheet = Sheet::Waiting;
                if let Some((user, pass)) = saved {
                    q.user = user;
                    q.locked = pass.is_none();
                    q.pass = pass;
                }
            }
        });
        present();
    }

    /// The window `view` is on screen in.
    unsafe fn on_screen(
        view: &Weak<WKWebView>,
    ) -> Option<(Retained<WKWebView>, Retained<AnyObject>)> {
        let view = view.load()?;
        let hidden: bool = msg_send![&*view, isHiddenOrHasHiddenAncestor];
        let window: Option<Retained<AnyObject>> = msg_send![&*view, window];
        window.filter(|_| !hidden).map(|w| (view, w))
    }

    fn same(a: &Retained<AnyObject>, b: &Retained<AnyObject>) -> bool {
        Retained::as_ptr(a) == Retained::as_ptr(b)
    }

    /// Show the questions of tabs on screen, one per window at a time.
    fn present() {
        loop {
            let next = ASKED.with(|a| {
                let a = a.borrow();
                let busy = |w: &Retained<AnyObject>| {
                    a.iter()
                        .any(|q| matches!(&q.sheet, Sheet::Up { window, .. } if same(window, w)))
                };
                a.iter()
                    .filter(|q| matches!(q.sheet, Sheet::Waiting))
                    .find_map(|q| {
                        // (Behind another kind of sheet, AppKit queues it.)
                        unsafe { on_screen(&q.view) }
                            .filter(|(_, w)| !busy(w))
                            .map(|(view, w)| (q.id, view, w))
                    })
            });
            let Some((id, view, window)) = next else {
                return;
            };
            unsafe { show(id, &view, &window) };
        }
    }

    /// Put away the sheets whose tab isn't what their window shows now.
    fn put_away() {
        let gone: Vec<_> = ASKED.with(|a| {
            a.borrow()
                .iter()
                .filter_map(|q| match &q.sheet {
                    Sheet::Up { alert, window } => {
                        let here =
                            unsafe { on_screen(&q.view) }.is_some_and(|(_, w)| same(&w, window));
                        (!here).then(|| (alert.clone(), window.clone()))
                    }
                    _ => None,
                })
                .collect()
        });
        for (alert, window) in gone {
            unsafe { end(&alert, &window, PUT_AWAY) };
        }
    }

    unsafe fn end(alert: &AnyObject, window: &AnyObject, code: isize) {
        let sheet: Retained<AnyObject> = msg_send![alert, window];
        let parent: Option<Retained<AnyObject>> = msg_send![&*sheet, sheetParent];
        let parent = parent.as_deref().unwrap_or(window);
        let _: () = msg_send![parent, endSheet: &*sheet, returnCode: code];
    }

    /// The layout changed: a waiting question's tab may be on screen now, or
    /// a sheet's tab not any more. Free while nobody asks.
    pub fn sync() {
        if ASKED.with(|a| a.borrow().is_empty()) {
            return;
        }
        if let Some(app) = app() {
            crate::tabs::defer_main(&app, |_| {
                put_away();
                present();
            });
        }
    }

    unsafe fn field(class: &AnyClass, value: &str, hint: &NSString, y: f64) -> Retained<AnyObject> {
        let f: Retained<AnyObject> = msg_send![
            msg_send![class, alloc],
            initWithFrame: NSRect::new(NSPoint::new(0.0, y), NSSize::new(280.0, 24.0))
        ];
        let _: () = msg_send![&*f, setStringValue: &*NSString::from_str(value)];
        let _: () = msg_send![&*f, setPlaceholderString: hint];
        let _: () = msg_send![&*f, setAccessibilityLabel: hint];
        f
    }

    /// Nobody has read a sheet this soon: a page can time its question for
    /// when the owner is about to press Return or click there.
    /// The time counts from when it is there (`seen`): behind a page's own
    /// alert, AppKit keeps it back until that is gone.
    pub(crate) unsafe fn not_at_once(
        button: Retained<AnyObject>,
        seen: impl Fn() -> Option<bool> + 'static,
    ) {
        let _: () = msg_send![&*button, setEnabled: false];
        let since: Cell<Option<std::time::Instant>> = Cell::new(None);
        let look = RcBlock::new(move |timer: *mut AnyObject| {
            let there = seen();
            if there == Some(false) {
                return;
            }
            let at = since.get().unwrap_or_else(std::time::Instant::now);
            since.set(Some(at));
            if there.is_none() || at.elapsed().as_millis() >= 500 {
                let _: () = msg_send![&*button, setEnabled: true];
                let _: () = msg_send![timer, invalidate];
            }
        });
        let _: *mut AnyObject = msg_send![
            class!(NSTimer),
            scheduledTimerWithTimeInterval: 0.05f64,
            repeats: true,
            block: &*look
        ];
    }

    /// [`not_at_once`] for `button` of `alert`, about to be a sheet of
    /// `window`.
    pub(crate) unsafe fn not_at_once_in(
        button: Retained<AnyObject>,
        alert: &AnyObject,
        window: &Retained<AnyObject>,
    ) {
        let sheet: Retained<AnyObject> = msg_send![alert, window];
        let (of, mine) = (Weak::from_retained(window), Weak::from_retained(&sheet));
        not_at_once(button, move || {
            // (`None`: gone, nothing to wait for.)
            let (of, mine) = (of.load()?, mine.load()?);
            let up: Option<Retained<AnyObject>> = msg_send![&*of, attachedSheet];
            Some(up.is_some_and(|up| same(&up, &mine)))
        });
    }

    unsafe fn show(id: u64, view: &WKWebView, window: &Retained<AnyObject>) {
        let private = is_private_view(view);
        let alert: Retained<AnyObject> = msg_send![class!(NSAlert), new];
        let Some((space, page, failed, user, pass, locked, keep)) = ASKED.with(|a| {
            let mut a = a.borrow_mut();
            let q = a.iter_mut().find(|q| q.id == id)?;
            q.sheet = Sheet::Up {
                alert: alert.clone(),
                window: window.clone(),
            };
            Some((
                q.space.clone(),
                q.page.clone(),
                q.failed,
                q.user.clone(),
                q.pass.take(),
                q.locked,
                q.keep,
            ))
        }) else {
            return;
        };
        let (title, text) = wording(&space, &page, failed);
        let _: () = msg_send![&*alert, setMessageText: &*NSString::from_str(&title)];
        let _: () = msg_send![&*alert, setInformativeText: &*NSString::from_str(&text)];
        let sign_in: Retained<AnyObject> =
            msg_send![&*alert, addButtonWithTitle: ns_string!("Sign In")];
        not_at_once_in(sign_in, &alert, window);
        let _: *mut AnyObject = msg_send![&*alert, addButtonWithTitle: ns_string!("Cancel")];
        if locked {
            let title = ns_string!("Use Saved Password…");
            let _: *mut AnyObject = msg_send![&*alert, addButtonWithTitle: title];
        }

        let can_save = space.site().is_some()
            && app().is_some_and(|app| passwords::can_remember(&app, private));
        let base = if can_save { 28.0 } else { 0.0 };
        let name = field(
            class!(NSTextField),
            &user,
            ns_string!("User name"),
            base + 32.0,
        );
        let secret = field(
            class!(NSSecureTextField),
            pass.as_ref().map(Secret::show).unwrap_or_default(),
            ns_string!("Password"),
            base,
        );
        let fields: Retained<AnyObject> = msg_send![
            msg_send![class!(NSView), alloc],
            initWithFrame: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(280.0, base + 56.0))
        ];
        let _: () = msg_send![&*fields, addSubview: &*name];
        let _: () = msg_send![&*fields, addSubview: &*secret];
        let remember: Option<Retained<AnyObject>> = if can_save {
            let b: Retained<AnyObject> = msg_send![
                class!(NSButton),
                checkboxWithTitle: ns_string!("Save this password in Foxlite"),
                target: std::ptr::null::<AnyObject>(),
                action: None::<Sel>
            ];
            let _: () = msg_send![&*b, setFrameOrigin: NSPoint::new(0.0, 0.0)];
            let _: () = msg_send![&*b, setState: isize::from(keep)];
            let _: () = msg_send![&*fields, addSubview: &*b];
            Some(b)
        } else {
            None
        };
        let _: () = msg_send![&*name, setNextKeyView: &*secret];
        let _: () = msg_send![&*alert, setAccessoryView: &*fields];
        let sheet: Retained<AnyObject> = msg_send![&*alert, window];
        let first = if user.is_empty() { &name } else { &secret };
        let _: () = msg_send![&*sheet, setInitialFirstResponder: &**first];

        let read = |f: &AnyObject| -> Zeroizing<String> {
            let s: Option<Retained<NSString>> = msg_send![f, stringValue];
            Zeroizing::new(s.map(|s| s.to_string()).unwrap_or_default())
        };
        let on_end = RcBlock::new(move |response: isize| {
            let login = matches!(response, SIGN_IN | PUT_AWAY | USE_SAVED).then(|| {
                let keep = remember.as_ref().is_some_and(|b| {
                    let state: isize = msg_send![&**b, state];
                    state == 1
                });
                (read(&name).to_string(), Secret::new(&read(&secret)), keep)
            });
            let _: () = msg_send![&*secret, setStringValue: ns_string!("")];
            match login {
                Some(typed) if response == PUT_AWAY => put_back(id, typed),
                Some(typed) if response == USE_SAVED => unlock(id, typed),
                login => answer(id, login),
            }
        });
        let _: () = msg_send![
            &*alert,
            beginSheetModalForWindow: &**window,
            completionHandler: &*on_end
        ];
    }

    /// `webkit_probe` only: the questions waiting (id, space, failed, the
    /// page's host, "Save" ticked).
    #[cfg(debug_assertions)]
    pub(crate) fn waiting_for_probe() -> Vec<(u64, Space, bool, String, bool)> {
        ASKED.with(|a| {
            a.borrow()
                .iter()
                .map(|q| (q.id, q.space.clone(), q.failed, q.page.clone(), q.keep))
                .collect()
        })
    }

    /// The sheet of question `id` was put away: it comes back with its tab.
    fn put_back(id: u64, (user, pass, keep): (String, Secret, bool)) {
        ASKED.with(|a| {
            if let Some(q) = a.borrow_mut().iter_mut().find(|q| q.id == id) {
                q.sheet = Sheet::Waiting;
                (q.user, q.pass, q.keep) = (user, Some(pass), keep);
            }
        });
        // (Its window may have another tab's question to show.)
        if let Some(app) = app() {
            crate::tabs::defer_main(&app, |_| present());
        }
    }

    /// "Use Saved Password": Touch ID, then the sheet comes back with it —
    /// or as it was.
    fn unlock(id: u64, (user, pass, keep): (String, Secret, bool)) {
        let space = ASKED.with(|a| {
            let mut a = a.borrow_mut();
            let q = a.iter_mut().find(|q| q.id == id)?;
            q.sheet = Sheet::Soon;
            (q.user, q.pass, q.keep) = (user, Some(pass), keep);
            Some(q.space.clone())
        });
        let (Some(app), Some(space)) = (app(), space) else {
            return;
        };
        let Some(site) = space.site() else {
            return ready(id, None);
        };
        let then = move |app: &AppHandle, found: Option<(String, Option<Secret>)>| {
            crate::tabs::defer_main(app, move |_| ready(id, found));
        };
        passwords::unlock_prompt(&app, site, space.realm, Box::new(then));
    }

    /// The sheet of question `id` closed: a login, or `None` = Cancel.
    pub(crate) fn answer(id: u64, login: Option<(String, Secret, bool)>) {
        let q = ASKED.with(|a| {
            let mut a = a.borrow_mut();
            let i = a.iter().position(|q| q.id == id)?;
            Some(a.remove(i))
        });
        // (`None`: the page went away while the sheet was up.)
        if let Some(q) = q {
            match login {
                Some((user, pass, keep)) => unsafe {
                    // NSURLCredentialPersistenceForSession = 1
                    let credential: Retained<AnyObject> = msg_send![
                        class!(NSURLCredential),
                        credentialWithUser: &*NSString::from_str(&user),
                        password: &*NSString::from_str(pass.show()),
                        persistence: 1usize
                    ];
                    for h in &q.handlers {
                        h.call((
                            USE_CREDENTIAL,
                            Retained::as_ptr(&credential) as *mut AnyObject,
                        ));
                    }
                    if keep {
                        save_once_taken(q, user, pass);
                    }
                },
                None => {
                    // The same host's other questions here too, and all of
                    // the tab's when it was the last straw.
                    let too = ASKED.with(|a| {
                        REFUSED.with(|r| {
                            let (mut a, mut r) = (a.borrow_mut(), r.borrow_mut());
                            r.add(&q.label, &q.space);
                            let (too, stay): (Vec<_>, Vec<_>) = a
                                .drain(..)
                                .partition(|o| o.label == q.label && r.covers(&o.label, &o.space));
                            *a = stay;
                            too
                        })
                    });
                    for q in std::iter::once(&q).chain(&too) {
                        q.handlers.iter().for_each(without);
                    }
                }
            }
        }
        // The next question, once this sheet is off the window.
        if let Some(app) = app() {
            crate::tabs::defer_main(&app, |_| present());
        }
    }

    /// "Save" was ticked: do it once the server has taken the login, not
    /// for a mistyped one it is about to refuse.
    fn save_once_taken(q: Asked, user: String, pass: Secret) {
        let (id, main) = (q.id, q.main);
        TRIED.with(|t| {
            t.borrow_mut().push(Tried {
                id,
                label: q.label,
                space: q.space,
                user,
                pass,
                main,
                view: q.view,
                due: false,
            })
        });
        let Some(app) = app().filter(|_| !main) else {
            return; // the page says when: `taken`
        };
        std::thread::spawn(move || {
            std::thread::sleep(TAKEN_AFTER);
            let _ = app.run_on_main_thread(move || time_is_up(id));
        });
    }

    /// A frame's or a script's login `id` hasn't been refused so far.
    fn time_is_up(id: u64) {
        save(|t| {
            t.due |= t.id == id;
            t.due && t.view.load().is_some_and(|v| unsafe { !v.isLoading() })
        });
    }

    /// Tab (or pop-up) `label` got the page it was loading: the server took
    /// the login given for it.
    pub fn taken(label: &str) {
        save(|t| t.main && t.label == label);
    }

    /// Tab `label` finished loading, frames and all.
    pub fn finished(label: &str) {
        save(|t| t.due && t.label == label);
    }

    /// The main load of tab `label` ended without a page.
    pub fn load_ended(label: &str, answered: bool) {
        if answered {
            taken(label);
        } else {
            TRIED.with(|t| t.borrow_mut().retain(|t| !(t.main && t.label == label)));
        }
    }

    fn save(mut which: impl FnMut(&mut Tried) -> bool) {
        let taken: Vec<Tried> = TRIED.with(|t| {
            let mut t = t.borrow_mut();
            if t.is_empty() {
                return Vec::new();
            }
            let all = std::mem::take(&mut *t);
            let (taken, stay) = all
                .into_iter()
                .map(|mut one| (which(&mut one), one))
                .partition::<Vec<_>, _>(|(yes, _)| *yes);
            *t = stay.into_iter().map(|(_, one)| one).collect();
            taken.into_iter().map(|(_, one)| one).collect()
        });
        for t in taken {
            #[cfg(debug_assertions)]
            if app().is_none() {
                SAVED.with(|s| s.borrow_mut().push(t.user.clone()));
            }
            if let (Some(app), Some(site)) = (app(), t.space.site()) {
                // (Maybe inside a WebKit callout.)
                crate::tabs::defer_main(&app, move |app| {
                    passwords::remember_prompt(app, site, t.space.realm, t.user, t.pass);
                });
            }
        }
    }

    /// Tab `label` goes to another page, or away: its questions are void,
    /// and logins no server has answered aren't saved. Hosts the owner
    /// refused may ask again only when it was the `owner` who went, not the
    /// page by itself.
    pub fn left(label: &str, owner: bool) {
        TRIED.with(|t| t.borrow_mut().retain(|t| t.label != label));
        if owner {
            REFUSED.with(|r| r.borrow_mut().forget(label));
        }
        let gone: Vec<Asked> = ASKED.with(|a| {
            let mut a = a.borrow_mut();
            let (gone, stay) = a.drain(..).partition(|q| q.label == label);
            *a = stay;
            gone
        });
        for q in gone {
            q.handlers.iter().for_each(without);
            if let Sheet::Up { alert, window } = q.sheet {
                unsafe { end(&alert, &window, CANCEL) };
            }
        }
    }

    /// Has tab `label` anything to do with logins? (Cheap: usually not.)
    pub fn involved(label: &str) -> bool {
        ASKED.with(|a| a.borrow().iter().any(|q| q.label == label))
            || REFUSED.with(|r| r.borrow().any(label))
            || TRIED.with(|t| t.borrow().iter().any(|t| t.label == label))
    }

    /// `webkit_probe` only: the logins to save once taken, and the saved
    /// ones (their names).
    #[cfg(debug_assertions)]
    pub(crate) fn tried_for_probe() -> (Vec<String>, Vec<String>) {
        (
            TRIED.with(|t| t.borrow().iter().map(|t| t.user.clone()).collect()),
            SAVED.with(|s| s.borrow().clone()),
        )
    }

    /// `webkit_probe` only: as if `TAKEN_AFTER` had passed.
    #[cfg(debug_assertions)]
    pub(crate) fn hurry_for_probe() {
        let ids: Vec<u64> = TRIED.with(|t| {
            let t = t.borrow();
            t.iter().filter(|t| !t.main).map(|t| t.id).collect()
        });
        ids.into_iter().for_each(time_is_up);
    }
}

#[cfg(target_os = "macos")]
pub use imp::*;

#[cfg(windows)]
use crate::win::http_auth as imp;

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    pub fn init(_app: &tauri::AppHandle) {}
    pub fn sync() {}
    pub fn taken(_label: &str) {}
    pub fn finished(_label: &str) {}
}
#[cfg(not(target_os = "macos"))]
pub use imp::{finished, init, sync, taken};

#[cfg(test)]
mod tests {
    use super::*;

    fn space() -> Space {
        Space {
            https: false,
            host: "router.example".into(),
            port: 80,
            realm: "Router".into(),
            proxy: false,
            plain: true,
        }
    }

    #[test]
    fn the_sheet_says_who_asks_and_what_is_at_stake() {
        let (title, text) = wording(&space(), "router.example", false);
        assert_eq!(title, "Sign in to router.example");
        assert_eq!(
            text,
            "The server says: “Router”\nYour password will be sent unencrypted."
        );
        // Encrypted, or never leaving this Mac, or not sent as it is.
        for quiet in [
            Space {
                https: true,
                port: 443,
                ..space()
            },
            Space {
                host: "localhost".into(),
                ..space()
            },
            Space {
                host: "127.0.0.1".into(),
                ..space()
            },
            Space {
                plain: false,
                ..space()
            },
        ] {
            let (_, text) = wording(&quiet, &quiet.host, false);
            assert!(!text.contains("unencrypted"), "{quiet:?}");
        }
        let (title, text) = wording(
            &Space {
                port: 8080,
                realm: String::new(),
                ..space()
            },
            "router.example",
            true,
        );
        assert_eq!(title, "Sign in to router.example:8080");
        assert!(text.starts_with("That user name or password wasn't accepted."));
        assert!(!text.contains("says"));
    }

    #[test]
    fn a_frame_of_another_site_is_named() {
        let (title, text) = wording(&space(), "news.example", false);
        assert_eq!(title, "Sign in to router.example");
        assert!(text.starts_with("router.example is asking, not news.example"));
        let (title, text) = wording(
            &Space {
                proxy: true,
                ..space()
            },
            "news.example",
            false,
        );
        assert!(title.starts_with("The proxy server router.example"));
        assert!(!text.contains("is asking"));
    }

    #[test]
    fn a_servers_text_cannot_dress_up() {
        assert_eq!(tame("a\n\nb\u{202e}c\u{0}"), "a b c");
        assert_eq!(tame(&"x".repeat(500)).chars().count(), 80);
        assert_eq!(tame(" \u{200b} "), "");
    }

    #[test]
    fn cancel_means_no() {
        let mut r = Refusals::default();
        let of = |host: &str| Space {
            host: host.into(),
            ..space()
        };
        r.add("tab-1", &of("a.example"));
        // Another realm or port of the host is no reason to ask again.
        let other = Space {
            port: 8080,
            realm: "Now?".into(),
            ..of("a.example")
        };
        assert!(r.covers("tab-1", &other));
        assert!(!r.covers("tab-2", &other) && !r.covers("tab-1", &of("b.example")));
        // Nor can a page go through host after host.
        r.add("tab-1", &of("b.example"));
        r.add("tab-1", &of("b.example"));
        assert!(!r.covers("tab-1", &of("c.example")));
        r.add("tab-1", &of("c.example"));
        assert!(r.covers("tab-1", &of("d.example")) && !r.covers("tab-2", &of("d.example")));
        r.forget("tab-1");
        assert!(!r.any("tab-1") && !r.covers("tab-1", &of("a.example")));
    }

    #[test]
    fn a_proxys_login_is_not_a_sites() {
        assert!(space().site().is_some());
        assert!(Space {
            proxy: true,
            ..space()
        }
        .site()
        .is_none());
    }
}
