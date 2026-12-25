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
//! with its own store).
//!
//! - A tab in the background doesn't put a sheet over the page in front: its
//!   question waits until the tab is shown (`sync`).
//! - Cancel shows the site's own "401" page, and the same page isn't asked
//!   about that site again until it is loaded anew.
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
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn site(&self) -> Option<crate::passwords::site::Site> {
        let scheme = if self.https { "https" } else { "http" };
        (!self.proxy)
            .then(|| crate::passwords::site::Site::from_parts(scheme, &self.host, self.port))
            .flatten()
    }
}

/// A server's text, safe to show in a sentence of ours: one line, no
/// invisible or direction-changing characters, not endless.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn tame(realm: &str) -> String {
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
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn wording(space: &Space, page: &str, failed: bool) -> (String, String) {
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
    use objc2_foundation::{ns_string, NSPoint, NSRect, NSSize, NSString};
    use objc2_web_kit::WKWebView;
    use tauri::AppHandle;

    use super::{wording, Space};
    use crate::native::{is_private_view, view_label};
    use crate::passwords::{self, vault::Secret};

    // NSURLSessionAuthChallengeDisposition
    const USE_CREDENTIAL: isize = 0;
    const DEFAULT_HANDLING: isize = 1;

    type Handler = Block<dyn Fn(isize, *mut AnyObject)>;

    /// A question of a page, with every WebKit handler waiting for it (a
    /// page's frames can ask the same thing at once).
    struct Asked {
        id: u64,
        label: String,
        view: Weak<WKWebView>,
        space: Space,
        failed: bool,
        /// The name tried last / the saved login.
        user: String,
        pass: Option<Secret>,
        handlers: Vec<RcBlock<dyn Fn(isize, *mut AnyObject)>>,
        /// The sheet's alert while it shows; `Some(None)` = about to.
        sheet: Option<Option<Retained<AnyObject>>>,
    }

    thread_local! {
        static APP: RefCell<Option<AppHandle>> = const { RefCell::new(None) };
        static ASKED: RefCell<Vec<Asked>> = const { RefCell::new(Vec::new()) };
        /// (tab, space) the owner cancelled, until the tab's next page.
        static REFUSED: RefCell<Vec<(String, Space)>> = const { RefCell::new(Vec::new()) };
        static SEQ: Cell<u64> = const { Cell::new(0) };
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
        let refused = REFUSED.with(|r| r.borrow().iter().any(|(l, s)| *l == label && *s == space));
        if refused {
            without(&handler);
            return;
        }
        let user = proposed.map(|c| string(&c, sel!(user))).unwrap_or_default();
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
                failed: failures > 0,
                user,
                pass: None,
                handlers: vec![handler.clone()],
                sheet: Some(None),
            });
            Some(id)
        });
        let (Some(id), Some(app)) = (asked, app()) else {
            return;
        };
        // A saved login is filled in for the owner to send — not after it
        // was just refused.
        match space.site().filter(|_| failures == 0) {
            Some(site) => {
                let realm = space.realm.clone();
                let then = move |app: &AppHandle, found: Option<(String, Secret)>| {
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

    /// Question `id` can be shown, when its tab is.
    fn ready(id: u64, saved: Option<(String, Secret)>) {
        ASKED.with(|a| {
            if let Some(q) = a.borrow_mut().iter_mut().find(|q| q.id == id) {
                q.sheet = None;
                if let Some((user, pass)) = saved {
                    q.user = user;
                    q.pass = Some(pass);
                }
            }
        });
        present();
    }

    /// Show the next question of a tab on screen.
    fn present() {
        let next = ASKED.with(|a| {
            a.borrow()
                .iter()
                .filter(|q| q.sheet.is_none())
                .find_map(|q| {
                    let view = q.view.load()?;
                    let hidden: bool = unsafe { msg_send![&*view, isHiddenOrHasHiddenAncestor] };
                    let window: Option<Retained<AnyObject>> = unsafe { msg_send![&*view, window] };
                    // (Behind another sheet, AppKit queues it.)
                    window.filter(|_| !hidden).map(|w| (q.id, view, w))
                })
        });
        if let Some((id, view, window)) = next {
            unsafe { show(id, &view, &window) };
        }
    }

    /// The layout changed: a waiting question's tab may be on screen now.
    /// Free while nothing waits.
    pub fn sync() {
        let waiting = ASKED.with(|a| a.borrow().iter().any(|q| q.sheet.is_none()));
        if waiting {
            if let Some(app) = app() {
                crate::tabs::defer_main(&app, |_| present());
            }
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

    unsafe fn show(id: u64, view: &WKWebView, window: &AnyObject) {
        let page = view
            .URL()
            .and_then(|u| u.host())
            .map(|h| h.to_string().to_ascii_lowercase())
            .unwrap_or_default();
        let private = is_private_view(view);
        let Some((space, failed, user, pass)) = ASKED.with(|a| {
            a.borrow()
                .iter()
                .find(|q| q.id == id)
                .map(|q| (q.space.clone(), q.failed, q.user.clone(), q.pass.clone()))
        }) else {
            return;
        };
        let (title, text) = wording(&space, &page, failed);
        let alert: Retained<AnyObject> = msg_send![class!(NSAlert), new];
        let _: () = msg_send![&*alert, setMessageText: &*NSString::from_str(&title)];
        let _: () = msg_send![&*alert, setInformativeText: &*NSString::from_str(&text)];
        let _: *mut AnyObject = msg_send![&*alert, addButtonWithTitle: ns_string!("Sign In")];
        let _: *mut AnyObject = msg_send![&*alert, addButtonWithTitle: ns_string!("Cancel")];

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

        let read = |f: &AnyObject| -> String {
            let s: Option<Retained<NSString>> = msg_send![f, stringValue];
            s.map(|s| s.to_string()).unwrap_or_default()
        };
        let on_end = RcBlock::new(move |response: isize| {
            let login = (response == 1000).then(|| {
                let keep = remember.as_ref().is_some_and(|b| {
                    let state: isize = msg_send![&**b, state];
                    state == 1
                });
                (read(&name), Secret::new(&read(&secret)), keep)
            });
            let _: () = msg_send![&*secret, setStringValue: ns_string!("")];
            answer(id, login);
        });
        ASKED.with(|a| {
            if let Some(q) = a.borrow_mut().iter_mut().find(|q| q.id == id) {
                q.sheet = Some(Some(alert.clone()));
                q.pass = None;
            }
        });
        let _: () = msg_send![
            &*alert,
            beginSheetModalForWindow: window,
            completionHandler: &*on_end
        ];
    }

    /// `webkit_probe` only: the questions waiting (id, space, failed).
    #[cfg(debug_assertions)]
    pub(crate) fn waiting_for_probe() -> Vec<(u64, Space, bool, usize)> {
        ASKED.with(|a| {
            a.borrow()
                .iter()
                .map(|q| (q.id, q.space.clone(), q.failed, q.handlers.len()))
                .collect()
        })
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
                    if let (true, Some(app), Some(site)) = (keep, app(), q.space.site()) {
                        passwords::remember_prompt(&app, site, q.space.realm, user, pass);
                    }
                },
                None => {
                    REFUSED.with(|r| r.borrow_mut().push((q.label.clone(), q.space.clone())));
                    q.handlers.iter().for_each(without);
                }
            }
        }
        // The next question, once this sheet is off the window.
        if let Some(app) = app() {
            crate::tabs::defer_main(&app, |_| present());
        }
    }

    /// Tab `label` goes to another page, or away: its questions are void.
    pub fn left(label: &str) {
        REFUSED.with(|r| r.borrow_mut().retain(|(l, _)| l != label));
        let gone: Vec<Asked> = ASKED.with(|a| {
            let mut a = a.borrow_mut();
            let (gone, stay) = a.drain(..).partition(|q| q.label == label);
            *a = stay;
            gone
        });
        for q in gone {
            q.handlers.iter().for_each(without);
            if let Some(Some(alert)) = q.sheet {
                unsafe {
                    let sheet: Retained<AnyObject> = msg_send![&*alert, window];
                    let parent: Option<Retained<AnyObject>> = msg_send![&*sheet, sheetParent];
                    if let Some(parent) = parent {
                        let _: () = msg_send![&*parent, endSheet: &*sheet, returnCode: 1001isize];
                    }
                }
            }
        }
    }

    /// Is tab `label` waiting for a login? (Cheap: usually nobody is.)
    pub fn involved(label: &str) -> bool {
        ASKED.with(|a| a.borrow().iter().any(|q| q.label == label))
            || REFUSED.with(|r| r.borrow().iter().any(|(l, _)| l == label))
    }
}

#[cfg(target_os = "macos")]
pub use imp::*;

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn init(_app: &tauri::AppHandle) {}
    pub fn sync() {}
}
#[cfg(not(target_os = "macos"))]
pub use imp::*;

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
