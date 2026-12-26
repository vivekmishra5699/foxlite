//! Foxlite's own corner of the owner's pages: a WebKit *content world* — an
//! isolated JavaScript world beside the page's, sharing its DOM but nothing
//! else — where the login script (`passwords/page.js`) and the reader
//! (`reader/`) run. The page's scripts can't see, call or alter anything in
//! it, and its message handler doesn't exist for them.
//!
//! What arrives here is checked against what WebKit itself knows: the
//! frame's security origin must be the origin of the page the tab has
//! committed, so not even a taken-over web process can speak for another
//! site. (All a frame of another site can say is that something was typed
//! in it, for the memory saver: `typed.js`.) Agents' tabs and installed web
//! apps never get this world.

use zeroize::Zeroizing;

use crate::passwords::site::Site;

/// A message from a script in Foxlite's world.
pub struct FromPage {
    /// The tab's (or pop-up window's) label.
    pub label: String,
    /// The page's data store is a temporary one.
    pub private: bool,
    /// The site of the page — and of the frame, which is the same one.
    pub site: Site,
    /// Names the frame that sent it, for `call`.
    pub frame: u64,
    /// JSON, as the script wrote it (there can be a password in it).
    pub body: Zeroizing<String>,
}

pub type Handler = Box<dyn Fn(FromPage)>;
/// What a script returned: a string, or "true" / "false"; `None` when it
/// failed or the frame is gone.
pub type Reply = Box<dyn FnOnce(Option<String>) + Send>;
/// Values for a script, by name (there can be a password among them).
pub type Args = Vec<(&'static str, Zeroizing<String>)>;

/// Longest message taken from a page.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub(crate) const MAX_MESSAGE: usize = 16 * 1024;

/// Watches for typing, in every page of the owner's (`unsent`).
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub(crate) const TYPED_JS: &str = include_str!("typed.js");

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::ptr::null_mut;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    use block2::RcBlock;
    use objc2::rc::{Allocated, Retained};
    use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, NSObject};
    use objc2::{class, define_class, msg_send, sel, ClassType, MainThreadMarker};
    use objc2_foundation::{NSError, NSObjectProtocol, NSString, NSURL};
    use objc2_web_kit::WKWebView;
    use tauri::Webview;

    use zeroize::Zeroizing;

    use super::{Args, FromPage, Handler, Reply, Site, MAX_MESSAGE, TYPED_JS};
    use crate::native::{is_private_view, view_label, with_view};

    const WORLD: &str = "foxlite";
    const HANDLER: &str = "foxlite";
    /// Frames remembered per tab (the last ones that sent something).
    const FRAMES_KEPT: usize = 4;

    /// Frames per tab remembered for having been typed in.
    const TYPED_KEPT: usize = 8;

    /// (its number, WKFrameInfo)
    type Frame = (u64, Retained<AnyObject>);

    thread_local! {
        static ON_MESSAGE: RefCell<Option<Rc<Handler>>> = const { RefCell::new(None) };
        static RECEIVER: RefCell<Option<Retained<Receiver>>> = const { RefCell::new(None) };
        static FRAMES: RefCell<HashMap<String, Vec<Frame>>> = RefCell::new(HashMap::new());
        static SEQ: Cell<u64> = const { Cell::new(0) };
        /// Tab label → the frames (WKFrameInfo) the owner has typed in.
        static TYPED: RefCell<HashMap<String, Vec<Retained<AnyObject>>>> =
            RefCell::new(HashMap::new());
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = objc2::MainThreadOnly]
        #[name = "FoxlitePageWorld"]
        pub struct Receiver;

        impl Receiver {
            #[unsafe(method(userContentController:didReceiveScriptMessage:))]
            fn did_receive(&self, _controller: &AnyObject, message: &AnyObject) {
                unsafe { on_message(message) }
            }
        }

        unsafe impl NSObjectProtocol for Receiver {}
    );

    pub fn set_handler(handler: Handler) {
        ON_MESSAGE.with(|h| *h.borrow_mut() = Some(Rc::new(handler)));
    }

    /// The site of a WKFrameInfo, from WebKit's security origin.
    unsafe fn frame_site(frame: &AnyObject) -> Option<Site> {
        let origin: Option<Retained<AnyObject>> = msg_send![frame, securityOrigin];
        let origin = origin?;
        let scheme: Option<Retained<NSString>> = msg_send![&*origin, protocol];
        let host: Option<Retained<NSString>> = msg_send![&*origin, host];
        let port: isize = msg_send![&*origin, port];
        Site::from_parts(&scheme?.to_string(), &host?.to_string(), port as i64)
    }

    /// The site of the page the view shows (not one it is still loading).
    pub(crate) unsafe fn page_site(view: &WKWebView) -> Option<Site> {
        let url: Option<Retained<NSURL>> = if view.respondsToSelector(sel!(_committedURL)) {
            msg_send![view, _committedURL]
        } else {
            view.URL()
        };
        Site::parse(&url?.absoluteString()?.to_string())
    }

    /// The site of the page `webview` shows, from WebKit itself.
    pub fn shown_site(webview: &Webview) -> Option<Site> {
        let out = Arc::new(Mutex::new(None));
        let put = out.clone();
        with_view(webview, move |view| unsafe {
            *put.lock().unwrap_or_else(|e| e.into_inner()) = page_site(view);
        });
        let site = out.lock().unwrap_or_else(|e| e.into_inner()).take();
        site
    }

    unsafe fn on_message(message: &AnyObject) {
        let view: *mut WKWebView = msg_send![message, webView];
        let frame: Option<Retained<AnyObject>> = msg_send![message, frameInfo];
        let body: *mut AnyObject = msg_send![message, body];
        let (Some(view), Some(frame), Some(body)) = (view.as_ref(), frame, body.as_ref()) else {
            return;
        };
        let is_string: bool = msg_send![body, isKindOfClass: class!(NSString)];
        if !is_string || crate::agent::mac::is_agent_view(view) {
            return;
        }
        let text = &*(body as *const AnyObject as *const NSString);
        let said = (text.len() < 8).then(|| text.to_string());
        if let Some(typed) = said.and_then(|s| match &*s {
            "typed" => Some(true),
            "left" => Some(false),
            _ => None,
        }) {
            if let Some(label) = view_label(view) {
                note_typed(label, frame, typed);
            }
            return;
        }
        if text.len() > MAX_MESSAGE {
            return;
        }
        let (Some(label), Some(site), Some(page)) =
            (view_label(view), frame_site(&frame), page_site(view))
        else {
            return;
        };
        if site != page {
            crate::dbg_log!("page world: a frame of another site spoke up; ignored");
            return;
        }
        let Some(handler) = ON_MESSAGE.with(|h| h.borrow().clone()) else {
            return;
        };
        let seq = SEQ.with(|s| {
            s.set(s.get() + 1);
            s.get()
        });
        FRAMES.with(|f| {
            let mut f = f.borrow_mut();
            let frames = f.entry(label.clone()).or_default();
            if frames.len() >= FRAMES_KEPT {
                frames.remove(0);
            }
            frames.push((seq, frame));
        });
        handler(FromPage {
            label,
            private: is_private_view(view),
            site,
            frame: seq,
            body: Zeroizing::new(text.to_string()),
        });
    }

    /// The owner `typed` in the page in `frame`, or that page is gone.
    fn note_typed(label: String, frame: Retained<AnyObject>, typed: bool) {
        TYPED.with(|t| {
            let mut t = t.borrow_mut();
            let frames = t.entry(label).or_default();
            // The same frame with another document in it: once is enough.
            frames.retain(|f| {
                let same: bool = f.class().responds_to(sel!(_isSameFrame:))
                    && unsafe { msg_send![&**f, _isSameFrame: &*frame] };
                !same
            });
            if frames.len() >= TYPED_KEPT {
                frames.remove(0);
            }
            if typed {
                frames.push(frame);
            }
        });
    }

    /// Has the owner typed something in `webview`'s page that wasn't sent?
    /// The page is asked (`typed.js`) — only if there was any typing, else
    /// `done` runs right away. Yes or no is all it tells.
    pub fn unsent(webview: &Webview, done: Box<dyn FnOnce(bool) + Send>) {
        let label = webview.label().to_string();
        let done = Arc::new(Mutex::new(Some(done)));
        let unanswered = done.clone();
        with_view(webview, move |view| unsafe {
            unsent_in(view, &label, done)
        });
        if Arc::strong_count(&unanswered) == 1 {
            say(&unanswered, false); // the view is gone
        }
    }

    type YesNo = Arc<Mutex<Option<Box<dyn FnOnce(bool) + Send>>>>;

    fn say(done: &YesNo, yes: bool) {
        let done = done.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(done) = done {
            done(yes);
        }
    }

    pub(crate) unsafe fn unsent_in(view: &WKWebView, label: &str, done: YesNo) {
        const ASK: &str = "return typeof foxliteUnsent === 'function' && foxliteUnsent()";
        let frames = TYPED.with(|t| t.borrow().get(label).cloned().unwrap_or_default());
        let left = Rc::new(Cell::new(frames.len()));
        if frames.is_empty() {
            say(&done, false);
        }
        for frame in frames {
            let (done, left) = (done.clone(), left.clone());
            // (A frame that is gone doesn't answer: nothing to lose there.)
            run(view, Some(&frame), ASK, &Vec::new(), move |answer| {
                left.set(left.get() - 1);
                if answer.as_deref() == Some("true") {
                    say(&done, true);
                } else if left.get() == 0 {
                    say(&done, false);
                }
            });
        }
    }

    fn receiver() -> Option<Retained<Receiver>> {
        RECEIVER.with(|r| {
            let mut r = r.borrow_mut();
            if r.is_none() {
                let mtm = MainThreadMarker::new()?;
                let this = mtm.alloc::<Receiver>().set_ivars(());
                let obj: Retained<Receiver> = unsafe { msg_send![super(this), init] };
                // WebKit expects a WKScriptMessageHandler.
                if let Some(p) = AnyProtocol::get(c"WKScriptMessageHandler") {
                    unsafe {
                        objc2::ffi::class_addProtocol(
                            Receiver::class() as *const AnyClass as *mut AnyClass,
                            p,
                        );
                    }
                }
                *r = Some(obj);
            }
            r.clone()
        })
    }

    unsafe fn world() -> Retained<AnyObject> {
        let name = NSString::from_str(WORLD);
        msg_send![class!(WKContentWorld), worldWithName: &*name]
    }

    unsafe fn content_controller(view: &WKWebView) -> Retained<AnyObject> {
        let config: Retained<AnyObject> = msg_send![view, configuration];
        msg_send![&*config, userContentController]
    }

    /// Give `webview`'s pages (from the next document on, in every frame)
    /// `script` and the message handler. Its pop-ups share its content
    /// controller, so they have both too.
    pub fn install(webview: &Webview, script: &'static str) {
        with_view(webview, move |view| unsafe { install_in(view, script) });
    }

    pub(crate) unsafe fn install_in(view: &WKWebView, script: &str) {
        let Some(receiver) = receiver() else { return };
        let ucc = content_controller(view);
        let world = world();
        let name = NSString::from_str(HANDLER);
        // (Adding a handler twice raises.)
        let _: () = msg_send![
            &*ucc,
            removeScriptMessageHandlerForName: &*name,
            contentWorld: &*world
        ];
        let _: () = msg_send![
            &*ucc,
            addScriptMessageHandler: &*receiver,
            contentWorld: &*world,
            name: &*name
        ];
        remove_scripts(&ucc, &world);
        for script in [script, TYPED_JS] {
            if script.is_empty() {
                continue;
            }
            let src = NSString::from_str(script);
            let alloc: Allocated<AnyObject> = msg_send![class!(WKUserScript), alloc];
            // WKUserScriptInjectionTimeAtDocumentStart = 0.
            let script: Option<Retained<AnyObject>> = msg_send![
                alloc,
                initWithSource: &*src,
                injectionTime: 0isize,
                forMainFrameOnly: false,
                inContentWorld: &*world
            ];
            if let Some(s) = script {
                let _: () = msg_send![&*ucc, addUserScript: &*s];
            }
        }
    }

    /// Only this world's scripts (wry has its own in the page's world).
    unsafe fn remove_scripts(ucc: &AnyObject, world: &AnyObject) {
        let sel = sel!(_removeAllUserScriptsAssociatedWithContentWorld:);
        let has: bool = msg_send![ucc, respondsToSelector: sel];
        if has {
            let _: () = msg_send![ucc, _removeAllUserScriptsAssociatedWithContentWorld: world];
        }
    }

    /// Run `body` (an async function's) in Foxlite's world of `webview`'s
    /// main frame, or of `frame`, with `args` as variables: values, never
    /// pasted into source.
    pub fn call(
        webview: &Webview,
        frame: Option<u64>,
        body: &'static str,
        args: Args,
        done: Reply,
    ) {
        let done = Arc::new(Mutex::new(Some(done)));
        let unanswered = done.clone();
        let label = webview.label().to_string();
        with_view(webview, move |view| unsafe {
            call_in(view, &label, frame, body, args, done)
        });
        // The view is gone: nothing above kept the reply.
        if Arc::strong_count(&unanswered) == 1 {
            answer(&unanswered, None);
        }
    }

    type Pending = Arc<Mutex<Option<Reply>>>;

    fn answer(done: &Pending, value: Option<String>) {
        let done = done.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(done) = done {
            done(value);
        }
    }

    pub(crate) unsafe fn call_in(
        view: &WKWebView,
        label: &str,
        frame: Option<u64>,
        body: &str,
        args: Args,
        done: Pending,
    ) {
        let info: Option<Retained<AnyObject>> = match frame {
            None => None,
            Some(seq) => {
                let found = FRAMES.with(|f| {
                    let f = f.borrow();
                    let frame = f.get(label)?.iter().find(|(s, _)| *s == seq)?;
                    Some(frame.1.clone())
                });
                if found.is_none() {
                    answer(&done, None);
                    return;
                }
                found
            }
        };
        run(view, info.as_deref(), body, &args, move |r| {
            answer(&done, r)
        });
    }

    /// Run `body` in our world of `view`'s frame `info` (its main one if
    /// none); `done` gets what it returned.
    unsafe fn run(
        view: &WKWebView,
        info: Option<&AnyObject>,
        body: &str,
        args: &Args,
        done: impl Fn(Option<String>) + 'static,
    ) {
        let info = info.map_or(null_mut(), |i| i as *const AnyObject as *mut AnyObject);
        let dict: Retained<AnyObject> = msg_send![class!(NSMutableDictionary), new];
        for (k, v) in args {
            let k = NSString::from_str(k);
            let v = NSString::from_str(v);
            let _: () = msg_send![&*dict, setObject: &*v, forKey: &*k];
        }
        let body = NSString::from_str(body);
        let world = world();
        let block = RcBlock::new(move |result: *mut AnyObject, error: *mut NSError| {
            if let Some(e) = error.as_ref() {
                crate::dbg_log!("page world: {}", e.localizedDescription());
            }
            done(result.as_ref().and_then(|r| text_of(r)));
        });
        // Without the "user gesture" the public call grants the page.
        let quiet = sel!(_callAsyncJavaScript:arguments:inFrame:inContentWorld:withUserGesture:completionHandler:);
        if view.respondsToSelector(quiet) {
            let _: () = msg_send![
                view,
                _callAsyncJavaScript: &*body,
                arguments: &*dict,
                inFrame: info,
                inContentWorld: &*world,
                withUserGesture: false,
                completionHandler: &*block
            ];
        } else {
            let _: () = msg_send![
                view,
                callAsyncJavaScript: &*body,
                arguments: &*dict,
                inFrame: info,
                inContentWorld: &*world,
                completionHandler: &*block
            ];
        }
    }

    unsafe fn text_of(value: &AnyObject) -> Option<String> {
        let is = |cls: &AnyClass| -> bool { msg_send![value, isKindOfClass: cls] };
        if is(class!(NSString)) {
            Some((*(value as *const AnyObject as *const NSString)).to_string())
        } else if is(class!(NSNumber)) {
            let b: bool = msg_send![value, boolValue];
            Some(b.to_string())
        } else {
            None
        }
    }

    /// The tab (or pop-up) `label` is gone.
    pub fn forget(label: &str) {
        FRAMES.with(|f| f.borrow_mut().remove(label));
        TYPED.with(|t| t.borrow_mut().remove(label));
    }
}

#[cfg(windows)]
use crate::win::world as imp;

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use super::{Args, Handler, Reply, Site};
    use tauri::Webview;

    pub fn set_handler(_handler: Handler) {}
    pub fn install(_webview: &Webview, _script: &'static str) {}
    pub fn shown_site(_webview: &Webview) -> Option<Site> {
        None
    }
    pub fn call(
        _webview: &Webview,
        _frame: Option<u64>,
        _body: &'static str,
        _args: Args,
        done: Reply,
    ) {
        done(None);
    }
    pub fn unsent(_webview: &Webview, done: Box<dyn FnOnce(bool) + Send>) {
        done(false);
    }
    pub fn forget(_label: &str) {}
}

pub use imp::*;
