//! The WebKit / AppKit side of agent control (macOS). Everything here runs
//! on the main thread. Agent tabs are known by their WKWebView (`VIEWS`), so
//! the hooks Foxlite already has on wry's delegates can tell an agent's page
//! from the owner's with one map lookup — and do nothing at all while no
//! agent tab exists.
//!
//! What lives here:
//!   - registering an agent tab's view: its two document-start capture
//!     scripts (one in the page's world for console/fetch/XHR, one in an
//!     isolated world for Resource Timing) and their message handlers;
//!   - running Foxlite's helpers in an isolated content world
//!     (`callAsyncJavaScript:arguments:…` — arguments travel as values,
//!     never pasted into source) and an agent's own scripts in the page's
//!     world;
//!   - JavaScript dialogs, downloads, permissions, file choosers and
//!     navigations of agent tabs (called from `native.rs`'s hooks): only
//!     web pages, never a file chooser, fullscreen or the clipboard, and on
//!     the owner's session not the local network (a content-rule list on
//!     every request, besides the navigation check);
//!   - snapshots: WebKit's own (`takeSnapshotWithConfiguration`), and full
//!     pages through `createPDF…` rasterised with Core Graphics — both work
//!     for a hidden view, no screen recording involved;
//!   - background-tab throttling switched off while an agent works in a tab;
//!   - the owner's "allow this program?" prompt (a native sheet).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::null_mut;

use block2::RcBlock;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, NSObject};
use objc2::{class, define_class, msg_send, sel, ClassType, MainThreadMarker};
use objc2_foundation::{ns_string, NSError, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use objc2_web_kit::{WKContentRuleList, WKContentRuleListStore, WKNavigationAction, WKWebView};
use serde_json::{Map, Value};
use tauri::Webview;

use super::policy::{Covers, Print};
use crate::native::with_view;

/// Name of Foxlite's isolated content world.
const WORLD: &str = "foxlite-agent";
/// The isolated world's message handler (invisible to the page's world).
const ISOLATED_HANDLER: &str = "fxcap";

struct ViewInfo {
    label: String,
    /// The view itself (weak: the map never keeps one alive).
    view: objc2::rc::Weak<WKWebView>,
    /// Uses the owner's data store (no loopback / private-network loads).
    owner_session: bool,
    /// Preferences before an agent call unthrottled the view.
    saved: Option<(bool, bool, isize)>,
}

/// A JavaScript dialog waiting for the agent: its WebKit completion.
type DialogDone = Box<dyn FnOnce(bool, Option<String>)>;

thread_local! {
    /// Agent tabs' WKWebViews (by address).
    static VIEWS: RefCell<HashMap<usize, ViewInfo>> = RefCell::new(HashMap::new());
    /// Open dialogs by tab label: (sequence, completion).
    static DIALOGS: RefCell<HashMap<String, (u64, DialogDone)>> = RefCell::new(HashMap::new());
    static HANDLER: RefCell<Option<Retained<CaptureHandler>>> = const { RefCell::new(None) };
    static DIALOG_SEQ: Cell<u64> = const { Cell::new(0) };
}

fn key(view: &WKWebView) -> usize {
    view as *const WKWebView as usize
}

/// Is `view` an agent's tab? (False — and free — while there is none.)
pub fn is_agent_view(view: &WKWebView) -> bool {
    VIEWS.with(|v| {
        let v = v.borrow();
        !v.is_empty() && v.contains_key(&key(view))
    })
}

fn label_of(view: &WKWebView) -> Option<String> {
    VIEWS.with(|v| v.borrow().get(&key(view)).map(|i| i.label.clone()))
}

// ---- capture message handler ---------------------------------------------------

pub struct CaptureIvars;

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = objc2::MainThreadOnly]
    #[name = "FoxliteAgentCapture"]
    #[ivars = CaptureIvars]
    pub struct CaptureHandler;

    impl CaptureHandler {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive(&self, _controller: &AnyObject, message: &AnyObject) {
            unsafe { on_message(message) }
        }
    }

    unsafe impl NSObjectProtocol for CaptureHandler {}
);

unsafe fn on_message(message: &AnyObject) {
    let view: *mut WKWebView = msg_send![message, webView];
    let Some(view) = view.as_ref() else { return };
    let Some(label) = label_of(view) else { return };
    let body: *mut AnyObject = msg_send![message, body];
    let Some(body) = body.as_ref() else { return };
    let is_string: bool = msg_send![body, isKindOfClass: class!(NSString)];
    if !is_string {
        return;
    }
    let s = &*(body as *const AnyObject as *const NSString);
    super::on_capture(&label, &s.to_string());
}

fn handler() -> Option<Retained<CaptureHandler>> {
    HANDLER.with(|h| {
        let mut h = h.borrow_mut();
        if h.is_none() {
            let mtm = MainThreadMarker::new()?;
            let this = mtm.alloc::<CaptureHandler>().set_ivars(CaptureIvars);
            let obj: Retained<CaptureHandler> = unsafe { msg_send![super(this), init] };
            // WebKit expects a WKScriptMessageHandler.
            if let Some(p) = AnyProtocol::get(c"WKScriptMessageHandler") {
                unsafe {
                    objc2::ffi::class_addProtocol(
                        CaptureHandler::class() as *const AnyClass as *mut AnyClass,
                        p,
                    );
                }
            }
            *h = Some(obj);
        }
        h.clone()
    })
}

/// (Closed shadow trees are open to it, where WebKit can do that: `fields`
/// in helpers.js looks into them, and says so where it can't.)
unsafe fn world() -> Retained<AnyObject> {
    let name = NSString::from_str(WORLD);
    let worlds = class!(WKContentWorld);
    let by_config = sel!(_worldWithConfiguration:);
    let open = sel!(setAllowAccessToClosedShadowRoots:);
    if let Some(cls) = AnyClass::get(c"_WKContentWorldConfiguration") {
        if msg_send![worlds, respondsToSelector: by_config] && cls.responds_to(open) {
            let config: Retained<AnyObject> = msg_send![cls, new];
            let _: () = msg_send![&*config, setName: &*name];
            let _: () = msg_send![&*config, setAllowAccessToClosedShadowRoots: true];
            return msg_send![worlds, _worldWithConfiguration: &*config];
        }
    }
    msg_send![worlds, worldWithName: &*name]
}

/// `webkit_probe`: `view` counts as the agent tab `label`, or no longer.
#[cfg(debug_assertions)]
pub(crate) fn mark_view(view: &WKWebView, label: Option<&str>) {
    VIEWS.with(|v| {
        let mut v = v.borrow_mut();
        match label {
            Some(label) => v.insert(
                key(view),
                ViewInfo {
                    label: label.to_string(),
                    view: objc2::rc::Weak::new(view),
                    owner_session: false,
                    saved: None,
                },
            ),
            None => v.remove(&key(view)),
        }
    });
}

unsafe fn page_world() -> Retained<AnyObject> {
    msg_send![class!(WKContentWorld), pageWorld]
}

/// Make `webview` (tab `label`) an agent tab: capture scripts (when
/// `capture`) and their handlers, before its first document.
pub fn register_view(
    webview: &Webview,
    label: &str,
    owner_session: bool,
    capture: Option<(String, String, String)>,
) {
    let label = label.to_string();
    with_view(webview, move |view| unsafe {
        VIEWS.with(|v| {
            v.borrow_mut().insert(
                key(view),
                ViewInfo {
                    label,
                    view: objc2::rc::Weak::new(view),
                    owner_session,
                    saved: None,
                },
            )
        });
        restrict(view);
        if owner_session {
            attach_local_network_rules(view);
        }
        let Some((page_js, isolated_js, handler_name)) = capture else {
            return;
        };
        let Some(h) = handler() else { return };
        let config: Retained<AnyObject> = msg_send![view, configuration];
        let ucc: Retained<AnyObject> = msg_send![&*config, userContentController];
        let add = |src: &str, world: &AnyObject| {
            let src = NSString::from_str(src);
            let alloc: Allocated<AnyObject> = msg_send![class!(WKUserScript), alloc];
            // WKUserScriptInjectionTimeAtDocumentStart = 0; main frame only.
            let script: Option<Retained<AnyObject>> = msg_send![
                alloc,
                initWithSource: &*src,
                injectionTime: 0isize,
                forMainFrameOnly: true,
                inContentWorld: world
            ];
            if let Some(s) = script {
                let _: () = msg_send![&*ucc, addUserScript: &*s];
            }
        };
        let page = page_world();
        let iso = world();
        add(&page_js, &page);
        add(&isolated_js, &iso);
        let name = NSString::from_str(&handler_name);
        let _: () =
            msg_send![&*ucc, addScriptMessageHandler: &*h, contentWorld: &*page, name: &*name];
        let iso_name = NSString::from_str(ISOLATED_HANDLER);
        let _: () =
            msg_send![&*ucc, addScriptMessageHandler: &*h, contentWorld: &*iso, name: &*iso_name];
    });
}

/// The tab is going: answer its open dialog (WebKit requires the
/// completion), drop its handlers (they retain the handler object).
pub fn unregister_view(webview: &Webview) {
    with_view(webview, move |view| unsafe {
        let info = VIEWS.with(|v| v.borrow_mut().remove(&key(view)));
        if let Some(info) = info {
            dismiss_dialog(&info.label);
        }
        let config: Retained<AnyObject> = msg_send![view, configuration];
        let ucc: Retained<AnyObject> = msg_send![&*config, userContentController];
        let _: () = msg_send![&*ucc, removeAllScriptMessageHandlers];
        let _: () = msg_send![&*ucc, removeAllUserScripts];
    });
}

// ---- dialogs ---------------------------------------------------------------------

/// From `native::run_dialog`: an agent tab's alert / confirm / prompt /
/// "leave page?" is held for the agent instead of shown (a background tab
/// never puts a sheet over the owner's page). "Leave page?" is answered
/// "leave" at once. Returns the completion back when `view` isn't an agent
/// tab.
pub fn intercept_dialog(
    view: &WKWebView,
    kind: &str,
    message: String,
    default: String,
    done: DialogDone,
) -> Result<(), DialogDone> {
    let Some(label) = label_of(view) else {
        return Err(done);
    };
    if kind == "beforeunload" {
        done(true, None);
        return Ok(());
    }
    // One dialog at a time per page (WebKit's rule too): an older one is
    // dismissed.
    dismiss_dialog(&label);
    let seq = DIALOG_SEQ.with(|s| {
        s.set(s.get() + 1);
        s.get()
    });
    DIALOGS.with(|d| d.borrow_mut().insert(label.clone(), (seq, done)));
    super::on_dialog(&label, seq, kind, &message, &default);
    Ok(())
}

/// Answer tab `label`'s dialog. False when none is open.
pub fn answer_dialog(label: &str, accept: bool, text: Option<String>) -> bool {
    let open = DIALOGS.with(|d| d.borrow_mut().remove(label));
    match open {
        Some((_, done)) => {
            done(accept, text);
            super::on_dialog_closed(label);
            true
        }
        None => false,
    }
}

/// Dismiss tab `label`'s dialog (if it is still dialog `seq`, when given).
pub fn dismiss_dialog_if(label: &str, seq: Option<u64>) {
    let same = DIALOGS.with(|d| {
        d.borrow()
            .get(label)
            .is_some_and(|(s, _)| seq.is_none_or(|q| q == *s))
    });
    if same {
        answer_dialog(label, false, None);
    }
}

fn dismiss_dialog(label: &str) {
    dismiss_dialog_if(label, None);
}

// ---- navigation policy, responses, downloads ----------------------------------------

/// From `native::decide_policy`, first thing: should this navigation of an
/// agent tab be stopped? Only the web (`policy::agent_navigation`): main
/// frame and sub-frames, whatever asked — a link, a script, a form, a
/// redirect, history — so an agent tab never shows one of Foxlite's own
/// pages or another app's; and on the owner's session not the local
/// network. A blocked main-frame load fails the agent's wait and is
/// reported as an error; a blocked frame only in `network`. Nothing to do
/// (one map lookup) for other tabs.
///
/// # Safety
/// Live objects of the policy callout.
pub unsafe fn policy_blocks(view: &WKWebView, action: &WKNavigationAction) -> bool {
    let info = VIEWS.with(|v| {
        let v = v.borrow();
        if v.is_empty() {
            return None;
        }
        v.get(&key(view))
            .map(|i| (i.owner_session, i.label.clone()))
    });
    let Some((owner_session, label)) = info else {
        return false;
    };
    let frame: *mut AnyObject = msg_send![action, targetFrame];
    let main = frame.as_ref().is_none_or(|f| {
        let m: bool = msg_send![f, isMainFrame];
        m
    });
    let url = action
        .request()
        .URL()
        .and_then(|u| u.absoluteString())
        .map(|s| s.to_string())
        .unwrap_or_default();
    match super::policy::agent_navigation(&url, main, owner_session) {
        Ok(()) => false,
        Err(why) => {
            super::on_blocked(&label, &url, &why, main);
            true
        }
    }
}

/// From `native`'s open-panel hook: an agent tab's page asked for a file
/// chooser (`<input type=file>`) — answered "nothing chosen" at once, never
/// a panel; the agent is told. True when `view` is an agent's tab.
pub fn refuse_file_chooser(view: &WKWebView) -> bool {
    match label_of(view) {
        Some(label) => {
            super::on_refused(
                &label,
                "file chooser blocked: agent tabs can't pick or upload files",
            );
            true
        }
        None => false,
    }
}

/// What an agent tab's page may not have at all: element fullscreen, the
/// clipboard (the async Clipboard API, script copy/paste access, DOM
/// paste). Its preferences are its own; set before its first document.
unsafe fn restrict(view: &WKWebView) {
    let config: Retained<AnyObject> = msg_send![view, configuration];
    let prefs: Retained<AnyObject> = msg_send![&*config, preferences];
    let has = |s| -> bool { msg_send![&*prefs, respondsToSelector: s] };
    if has(sel!(setElementFullscreenEnabled:)) {
        let _: () = msg_send![&*prefs, setElementFullscreenEnabled: false];
    }
    if has(sel!(_setFullScreenEnabled:)) {
        let _: () = msg_send![&*prefs, _setFullScreenEnabled: false];
    }
    if has(sel!(_setJavaScriptCanAccessClipboard:)) {
        let _: () = msg_send![&*prefs, _setJavaScriptCanAccessClipboard: false];
    }
    if has(sel!(_setDOMPasteAllowed:)) {
        let _: () = msg_send![&*prefs, _setDOMPasteAllowed: false];
    }
    // `navigator.clipboard` (writes need only a user activation, which a
    // `click` has): the feature off for this view.
    let cls = class!(WKPreferences);
    let lists: bool = msg_send![cls, respondsToSelector: sel!(_features)];
    if lists && has(sel!(_setEnabled:forFeature:)) {
        let features: *mut AnyObject = msg_send![cls, _features];
        if let Some(features) = features.as_ref() {
            let n: usize = msg_send![features, count];
            for i in 0..n {
                let f: *mut AnyObject = msg_send![features, objectAtIndex: i];
                let Some(f) = f.as_ref() else { continue };
                let k: *mut NSString = msg_send![f, key];
                if k.as_ref()
                    .is_some_and(|k| k.to_string() == "AsyncClipboardAPIEnabled")
                {
                    let _: () = msg_send![&*prefs, _setEnabled: false, forFeature: f];
                }
            }
        }
    }
}

// ---- local-network rules (owner-session agent tabs) ------------------------------

thread_local! {
    /// The compiled list, once ready; whether a compile is under way.
    static LOCAL_NET: RefCell<Option<Retained<WKContentRuleList>>> = const { RefCell::new(None) };
    static LOCAL_NET_STATE: Cell<u8> = const { Cell::new(0) }; // 0 idle, 1 compiling, 2 ready, 3 failed
}
static LOCAL_NET_READY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
const LOCAL_NET_ID: &str = "foxlite-agent-localnet-1";

/// Compile the local-network rule list (once; main thread). Owner-session
/// agent tabs get it as soon as it is ready.
pub fn prepare_local_network_rules() {
    if LOCAL_NET_STATE.with(|s| s.get()) != 0 {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(store) = (unsafe { WKContentRuleListStore::defaultStore(mtm) }) else {
        LOCAL_NET_STATE.with(|s| s.set(3));
        LOCAL_NET_READY.store(3, std::sync::atomic::Ordering::SeqCst);
        return;
    };
    LOCAL_NET_STATE.with(|s| s.set(1));
    LOCAL_NET_READY.store(1, std::sync::atomic::Ordering::SeqCst);
    let json = NSString::from_str(&super::policy::local_network_rules());
    let ident = NSString::from_str(LOCAL_NET_ID);
    let handler = RcBlock::new(move |list: *mut WKContentRuleList, err: *mut NSError| {
        let list = unsafe { Retained::retain(list) };
        let ok = list.is_some();
        if !ok {
            if let Some(e) = unsafe { err.as_ref() } {
                crate::dbg_log!("agent local-network rules: {}", e.localizedDescription());
            }
        }
        LOCAL_NET.with(|l| *l.borrow_mut() = list);
        let state = if ok { 2 } else { 3 };
        LOCAL_NET_STATE.with(|s| s.set(state));
        LOCAL_NET_READY.store(state, std::sync::atomic::Ordering::SeqCst);
        if ok {
            // Tabs registered meanwhile.
            let views: Vec<Retained<WKWebView>> = VIEWS.with(|v| {
                v.borrow()
                    .values()
                    .filter(|i| i.owner_session)
                    .filter_map(|i| i.view.load())
                    .collect()
            });
            for view in views {
                unsafe { attach_local_network_rules(&view) };
            }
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

/// Is the list ready (`Some(true)`), still compiling (`None`), or did it
/// fail (`Some(false)`)? Any thread.
pub fn local_network_rules_ready() -> Option<bool> {
    match LOCAL_NET_READY.load(std::sync::atomic::Ordering::SeqCst) {
        2 => Some(true),
        3 => Some(false),
        _ => None,
    }
}

unsafe fn attach_local_network_rules(view: &WKWebView) {
    prepare_local_network_rules();
    LOCAL_NET.with(|l| {
        if let Some(list) = l.borrow().as_ref() {
            let ucc = view.configuration().userContentController();
            ucc.removeContentRuleList(list);
            ucc.addContentRuleList(list);
        }
    });
}

/// From `native::blocker_apply` (which detaches every list and attaches the
/// blocker's again): an owner-session agent tab gets its local-network list
/// back.
pub fn reattach_rules(view: &WKWebView) {
    let owner_session = VIEWS.with(|v| {
        let v = v.borrow();
        !v.is_empty() && v.get(&key(view)).is_some_and(|i| i.owner_session)
    });
    if owner_session {
        unsafe { attach_local_network_rules(view) };
    }
}

/// From `native`'s response hook: an agent tab's document response
/// (status, MIME, main frame?).
///
/// # Safety
/// `response` is a live WKNavigationResponse.
pub unsafe fn note_response(view: &WKWebView, response: *mut AnyObject) {
    let Some(label) = (if VIEWS.with(|v| v.borrow().is_empty()) {
        None
    } else {
        label_of(view)
    }) else {
        return;
    };
    let Some(resp) = response.as_ref() else {
        return;
    };
    let main: bool = msg_send![resp, isForMainFrame];
    let r: *mut AnyObject = msg_send![resp, response];
    let Some(r) = r.as_ref() else { return };
    let is_http: bool = msg_send![r, isKindOfClass: class!(NSHTTPURLResponse)];
    let status: isize = if is_http { msg_send![r, statusCode] } else { 0 };
    let url: Option<Retained<AnyObject>> = msg_send![r, URL];
    let url = url
        .and_then(|u| {
            let s: Option<Retained<NSString>> = msg_send![&*u, absoluteString];
            s
        })
        .map(|s| s.to_string())
        .unwrap_or_default();
    super::on_response(&label, &url, status.clamp(0, 999) as u16, main);
}

/// From `native`'s download hook: an agent tab's page tried to download a
/// file — refused (no tool writes files), and reported.
pub fn refuse_download(view: &WKWebView, url: &str) -> bool {
    match label_of(view) {
        Some(label) => {
            super::on_download_refused(&label, url);
            true
        }
        None => false,
    }
}

// ---- scripts -------------------------------------------------------------------------

/// How much of a script's result is taken: nodes, and bytes of text.
struct Budget {
    nodes: usize,
    bytes: usize,
}

impl Budget {
    fn new() -> Budget {
        Budget {
            nodes: super::policy::MAX_SCRIPT_RESULT_NODES,
            bytes: super::policy::MAX_SCRIPT_RESULT_BYTES,
        }
    }
    fn spent(&self) -> bool {
        self.nodes == 0 || self.bytes == 0
    }
    /// Take `s` (cut to what is left of the byte budget).
    fn text(&mut self, s: String) -> String {
        if s.len() <= self.bytes {
            self.bytes -= s.len();
            return s;
        }
        let mut end = self.bytes;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        self.bytes = 0;
        format!("{}… (cut: too long)", &s[..end])
    }
}

/// A result from WebKit as JSON (strings, numbers, booleans, null, arrays,
/// dictionaries; dates as ISO-ish strings; anything else as its
/// description). Bounded depth, node count and bytes of text.
unsafe fn to_json(obj: *mut AnyObject, depth: usize, budget: &mut Budget) -> Value {
    let Some(o) = obj.as_ref() else {
        return Value::Null;
    };
    if budget.spent() || depth > 32 {
        return Value::String("…".into());
    }
    budget.nodes -= 1;
    let is = |c: &AnyClass| -> bool { msg_send![o, isKindOfClass: c] };
    if is(class!(NSString)) {
        let s = &*(o as *const AnyObject as *const NSString);
        // (A huge string is converted only as far as the budget goes.)
        // (Every UTF-16 unit is at least a byte of UTF-8.)
        let len: usize = msg_send![s, length];
        if len > budget.bytes {
            let part: Retained<NSString> = msg_send![s, substringToIndex: budget.bytes + 1];
            return Value::String(budget.text(part.to_string()));
        }
        return Value::String(budget.text(s.to_string()));
    }
    if is(class!(NSNull)) {
        return Value::Null;
    }
    if is(class!(NSNumber)) {
        // A boolean is the shared kCFBoolean instance.
        let ty: *const std::ffi::c_char = msg_send![o, objCType];
        let t = if ty.is_null() { 0 } else { *ty as u8 };
        let cls: *const AnyClass = msg_send![o, class];
        let name = cls
            .as_ref()
            .map(|c| c.name().to_string_lossy().into_owned())
            .unwrap_or_default();
        if name.contains("Boolean") || t == b'c' && name.contains("Bool") {
            let b: bool = msg_send![o, boolValue];
            return Value::Bool(b);
        }
        let d: f64 = msg_send![o, doubleValue];
        if d.fract() == 0.0 && d.abs() < 9.0e15 {
            return Value::from(d as i64);
        }
        return serde_json::Number::from_f64(d).map_or(Value::Null, Value::Number);
    }
    if is(class!(NSArray)) {
        let n: usize = msg_send![o, count];
        let mut out = Vec::with_capacity(n.min(1000));
        for i in 0..n {
            if budget.spent() {
                break;
            }
            let item: *mut AnyObject = msg_send![o, objectAtIndex: i];
            out.push(to_json(item, depth + 1, budget));
        }
        return Value::Array(out);
    }
    if is(class!(NSDictionary)) {
        let keys: Retained<AnyObject> = msg_send![o, allKeys];
        let n: usize = msg_send![&*keys, count];
        let mut map = Map::new();
        for i in 0..n {
            if budget.spent() {
                break;
            }
            let k: *mut AnyObject = msg_send![&*keys, objectAtIndex: i];
            let Some(kr) = k.as_ref() else { continue };
            let ks: Retained<NSString> = msg_send![kr, description];
            let ks = budget.text(ks.to_string());
            let v: *mut AnyObject = msg_send![o, objectForKey: kr];
            map.insert(ks, to_json(v, depth + 1, budget));
        }
        return Value::Object(map);
    }
    let d: Retained<NSString> = msg_send![o, description];
    Value::String(budget.text(d.to_string()))
}

/// Checks an address of a web view, on the main thread: before a script
/// runs, and again before its answer is used (`policy::live_url_ok` and
/// whatever else the caller needs to be still true). `Err` stops it.
pub type UrlGuard = std::sync::Arc<dyn Fn(Option<&str>) -> Result<(), String> + Send + Sync>;

/// Ask `guard` about both addresses of `view`: while a page loads, WebKit
/// gives that one's, but scripts and pictures still get the page on screen.
pub(crate) fn check(view: &WKWebView, guard: &UrlGuard) -> Result<(), String> {
    let (url, page) = crate::native::addresses(view);
    guard(Some(&url))?;
    guard(Some(&page))
}

/// [`check`] for a tab.
pub fn check_tab(webview: &Webview, guard: UrlGuard) -> Result<(), String> {
    let out = std::sync::Arc::new(std::sync::Mutex::new(Err("the tab's page is gone".into())));
    let put = out.clone();
    with_view(webview, move |view| {
        *put.lock().unwrap_or_else(|e| e.into_inner()) = check(view, &guard);
    });
    let checked = out.lock().unwrap_or_else(|e| e.into_inner()).clone();
    checked
}

/// Run `body` as the body of an async function in tab `webview`'s isolated
/// world (`isolated`) or the page's own world, with `args` as string
/// variables of that name. `gesture`: as if the user had just clicked
/// (WebKit's default for `callAsyncJavaScript`) — only an agent's `click`
/// wants that; everything else runs without one where this WebKit lets us
/// say so (`_callAsyncJavaScript:…withUserGesture:`), so reading a page
/// grants it no user activation (no file chooser, pop-up, fullscreen,
/// clipboard write). `guard` checks the tab's live address first and again
/// before the answer is handed back. `done` gets the result as JSON, or the
/// error.
pub fn call_async(
    webview: &Webview,
    body: String,
    args: Vec<(String, String)>,
    isolated: bool,
    gesture: bool,
    guard: UrlGuard,
    done: Box<dyn FnOnce(Result<Value, String>) + Send>,
) {
    let pending = std::sync::Arc::new(std::sync::Mutex::new(Some(done)));
    let p2 = pending.clone();
    let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let r2 = ran.clone();
    with_view(webview, move |view| {
        r2.store(true, std::sync::atomic::Ordering::SeqCst);
        call_in(view, &body, &args, isolated, gesture, guard, p2);
    });
    gone_if_not(&ran, &pending);
}

/// [`call_async`] in `view`.
pub(crate) fn call_in(
    view: &WKWebView,
    body: &str,
    args: &[(String, String)],
    isolated: bool,
    gesture: bool,
    guard: UrlGuard,
    p2: std::sync::Arc<Pending<Value>>,
) {
    unsafe {
        let finish = |out: Result<Value, String>| {
            if let Some(d) = p2.lock().unwrap_or_else(|e| e.into_inner()).take() {
                d(out);
            }
        };
        if let Err(e) = check(view, &guard) {
            finish(Err(e));
            return;
        }
        let dict: Retained<AnyObject> = msg_send![class!(NSMutableDictionary), new];
        for (k, v) in args {
            let k = NSString::from_str(k);
            let v = NSString::from_str(v);
            let _: () = msg_send![&*dict, setObject: &*v, forKey: &*k];
        }
        let body = NSString::from_str(body);
        let world = if isolated { world() } else { page_world() };
        let p = p2.clone();
        let weak = objc2::rc::Weak::new(view);
        let block = RcBlock::new(move |result: *mut AnyObject, error: *mut NSError| {
            // The tab must still be where it may be read.
            let still = weak
                .load()
                .map_or(Err("the tab's page is gone".to_string()), |v| {
                    check(&v, &guard)
                });
            let out = match (still, error.as_ref()) {
                (Err(e), _) => Err(e),
                (Ok(()), Some(e)) => Err(e.localizedDescription().to_string()),
                (Ok(()), None) => Ok(to_json(result, 0, &mut Budget::new())),
            };
            if let Some(d) = p.lock().unwrap_or_else(|e| e.into_inner()).take() {
                d(out);
            }
        });
        let quiet = sel!(_callAsyncJavaScript:arguments:inFrame:inContentWorld:withUserGesture:completionHandler:);
        if view.respondsToSelector(quiet) {
            let _: () = msg_send![
                view,
                _callAsyncJavaScript: &*body,
                arguments: &*dict,
                inFrame: null_mut::<AnyObject>(),
                inContentWorld: &*world,
                withUserGesture: gesture,
                completionHandler: &*block
            ];
        } else {
            // Older WebKit: always with a gesture — the delegate-side
            // blocks (file chooser, fullscreen, clipboard, new tabs) cover
            // what it could do.
            let _: () = msg_send![
                view,
                callAsyncJavaScript: &*body,
                arguments: &*dict,
                inFrame: null_mut::<AnyObject>(),
                inContentWorld: &*world,
                completionHandler: &*block
            ];
        }
    }
}

/// A completion waiting for WebKit (taken once).
pub(crate) type Pending<T> = std::sync::Mutex<Option<Box<dyn FnOnce(Result<T, String>) + Send>>>;

/// `with_view` runs its closure at once on the main thread — unless the
/// web view is gone: then nothing ran and the caller hears so now.
fn gone_if_not<T>(ran: &std::sync::atomic::AtomicBool, pending: &Pending<T>) {
    if !ran.load(std::sync::atomic::Ordering::SeqCst) {
        if let Some(d) = pending.lock().unwrap_or_else(|e| e.into_inner()).take() {
            d(Err("the tab's page is gone".into()));
        }
    }
}

// ---- throttling ------------------------------------------------------------------------

/// While an agent works in a hidden tab, let it run at full speed: DOM
/// timers unthrottled, the process not suppressed, and (macOS 14+) the
/// inactive-view scheduling policy "none". Restored when the work ends, so
/// an idle agent tab is throttled (or suspended) like any background tab.
pub fn set_unthrottled(webview: &Webview, on: bool) {
    with_view(webview, move |view| unsafe {
        let config: Retained<AnyObject> = msg_send![view, configuration];
        let prefs: Retained<AnyObject> = msg_send![&*config, preferences];
        let has = |s| -> bool { msg_send![&*prefs, respondsToSelector: s] };
        let k = key(view);
        if on {
            let saved = (
                has(sel!(_hiddenPageDOMTimerThrottlingEnabled))
                    && msg_send![&*prefs, _hiddenPageDOMTimerThrottlingEnabled],
                has(sel!(_pageVisibilityBasedProcessSuppressionEnabled))
                    && msg_send![&*prefs, _pageVisibilityBasedProcessSuppressionEnabled],
                if has(sel!(inactiveSchedulingPolicy)) {
                    msg_send![&*prefs, inactiveSchedulingPolicy]
                } else {
                    -1isize
                },
            );
            VIEWS.with(|v| {
                if let Some(i) = v.borrow_mut().get_mut(&k) {
                    i.saved.get_or_insert(saved);
                }
            });
            if has(sel!(_setHiddenPageDOMTimerThrottlingEnabled:)) {
                let _: () = msg_send![&*prefs, _setHiddenPageDOMTimerThrottlingEnabled: false];
            }
            if has(sel!(_setPageVisibilityBasedProcessSuppressionEnabled:)) {
                let _: () =
                    msg_send![&*prefs, _setPageVisibilityBasedProcessSuppressionEnabled: false];
            }
            if has(sel!(setInactiveSchedulingPolicy:)) {
                // WKInactiveSchedulingPolicyNone = 2
                let _: () = msg_send![&*prefs, setInactiveSchedulingPolicy: 2isize];
            }
        } else {
            let saved = VIEWS.with(|v| v.borrow_mut().get_mut(&k).and_then(|i| i.saved.take()));
            let Some((timers, suppression, policy)) = saved else {
                return;
            };
            if has(sel!(_setHiddenPageDOMTimerThrottlingEnabled:)) {
                let _: () = msg_send![&*prefs, _setHiddenPageDOMTimerThrottlingEnabled: timers];
            }
            if has(sel!(_setPageVisibilityBasedProcessSuppressionEnabled:)) {
                let _: () = msg_send![&*prefs, _setPageVisibilityBasedProcessSuppressionEnabled: suppression];
            }
            if policy >= 0 && has(sel!(setInactiveSchedulingPolicy:)) {
                let _: () = msg_send![&*prefs, setInactiveSchedulingPolicy: policy];
            }
        }
    });
}

// ---- emulation ----------------------------------------------------------------------------

/// devicePixelRatio override (`None` = the screen's).
pub fn set_device_scale(webview: &Webview, scale: Option<f64>) {
    with_view(webview, move |view| unsafe {
        if view.respondsToSelector(sel!(_setOverrideDeviceScaleFactor:)) {
            let _: () = msg_send![view, _setOverrideDeviceScaleFactor: scale.unwrap_or(0.0)];
        }
    });
}

/// `prefers-color-scheme` for this page: dark, light, or the system's
/// (`None`) — through the view's appearance.
pub fn set_color_scheme(webview: &Webview, dark: Option<bool>) {
    with_view(webview, move |view| unsafe {
        let appearance: *mut AnyObject = match dark {
            Some(d) => {
                let name = if d {
                    ns_string!("NSAppearanceNameDarkAqua")
                } else {
                    ns_string!("NSAppearanceNameAqua")
                };
                msg_send![class!(NSAppearance), appearanceNamed: name]
            }
            None => null_mut(),
        };
        let _: () = msg_send![view, setAppearance: appearance];
    });
}

// ---- snapshots ---------------------------------------------------------------------------

type CGRect = NSRect;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGDataProviderCreateWithCFData(data: *const c_void) -> *mut c_void;
    fn CGDataProviderRelease(p: *mut c_void);
    fn CGPDFDocumentCreateWithProvider(p: *mut c_void) -> *mut c_void;
    fn CGPDFDocumentRelease(d: *mut c_void);
    fn CGPDFDocumentGetPage(d: *mut c_void, n: usize) -> *mut c_void;
    fn CGPDFPageGetBoxRect(p: *mut c_void, b: i32) -> CGRect;
    fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
    fn CGColorSpaceRelease(c: *mut c_void);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        w: usize,
        h: usize,
        bits: usize,
        row: usize,
        cs: *mut c_void,
        info: u32,
    ) -> *mut c_void;
    fn CGBitmapContextCreateImage(c: *mut c_void) -> *mut c_void;
    fn CGContextRelease(c: *mut c_void);
    fn CGContextSetRGBFillColor(c: *mut c_void, r: f64, g: f64, b: f64, a: f64);
    fn CGContextFillRect(c: *mut c_void, r: CGRect);
    fn CGContextScaleCTM(c: *mut c_void, x: f64, y: f64);
    fn CGContextTranslateCTM(c: *mut c_void, x: f64, y: f64);
    fn CGContextDrawPDFPage(c: *mut c_void, p: *mut c_void);
    fn CGImageRelease(i: *mut c_void);
    fn CGImageGetWidth(i: *mut c_void) -> usize;
    fn CGImageGetHeight(i: *mut c_void) -> usize;
    fn CGContextDrawImage(c: *mut c_void, r: CGRect, i: *mut c_void);
    fn CGContextSetInterpolationQuality(c: *mut c_void, q: i32);
}

/// `cg` no wider than `max_w` pixels (a Retina snapshot comes at 2×):
/// redrawn smaller when it is wider. Returns the image to use and whether
/// it is a new one the caller must release.
unsafe fn fit_width(cg: *mut c_void, max_w: f64) -> (*mut c_void, bool) {
    let (w, h) = (CGImageGetWidth(cg) as f64, CGImageGetHeight(cg) as f64);
    if w <= max_w.round() + 1.0 || w < 1.0 {
        return (cg, false);
    }
    let (nw, nh) = (max_w.round().max(1.0), (h * max_w / w).round().max(1.0));
    let cs = CGColorSpaceCreateDeviceRGB();
    let ctx = CGBitmapContextCreate(null_mut(), nw as usize, nh as usize, 8, 0, cs, 1);
    CGColorSpaceRelease(cs);
    if ctx.is_null() {
        return (cg, false);
    }
    CGContextSetInterpolationQuality(ctx, 3); // kCGInterpolationHigh
    CGContextDrawImage(
        ctx,
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(nw, nh)),
        cg,
    );
    let out = CGBitmapContextCreateImage(ctx);
    CGContextRelease(ctx);
    if out.is_null() {
        (cg, false)
    } else {
        (out, true)
    }
}

/// A copy of `cg` (the caller's to release), which shows `area` of a view of
/// size `view`, with `covers` painted over.
unsafe fn cover(
    cg: *mut c_void,
    covers: &Covers,
    view: NSSize,
    area: NSRect,
) -> Result<*mut c_void, String> {
    let (w, h) = (CGImageGetWidth(cg) as f64, CGImageGetHeight(cg) as f64);
    let (at, size) = (area.origin, area.size);
    let boxes = covers.pixels(
        (view.width, view.height),
        (at.x, at.y, size.width, size.height),
        (w, h),
    )?;
    let cs = CGColorSpaceCreateDeviceRGB();
    let ctx = CGBitmapContextCreate(null_mut(), w as usize, h as usize, 8, 0, cs, 1);
    CGColorSpaceRelease(cs);
    if ctx.is_null() {
        return Err("not enough memory for the picture".into());
    }
    let whole = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, h));
    CGContextDrawImage(ctx, whole, cg);
    CGContextSetRGBFillColor(ctx, 0.5, 0.5, 0.5, 1.0);
    for (x, y, bw, bh) in boxes {
        // (Core Graphics counts from the bottom.)
        let r = NSRect::new(NSPoint::new(x, h - y - bh), NSSize::new(bw, bh));
        CGContextFillRect(ctx, r);
    }
    let out = CGBitmapContextCreateImage(ctx);
    CGContextRelease(ctx);
    if out.is_null() {
        return Err("could not draw the picture".into());
    }
    Ok(out)
}

/// PNG of a CGImage, with its pixel size.
unsafe fn png_of_cgimage(cg: *mut c_void) -> Option<(Vec<u8>, u32, u32)> {
    let alloc: Allocated<AnyObject> = msg_send![class!(NSBitmapImageRep), alloc];
    let rep: Option<Retained<AnyObject>> = msg_send![alloc, initWithCGImage: cg];
    let rep = rep?;
    png_of_rep(&rep)
}

unsafe fn png_of_rep(rep: &AnyObject) -> Option<(Vec<u8>, u32, u32)> {
    let w: isize = msg_send![rep, pixelsWide];
    let h: isize = msg_send![rep, pixelsHigh];
    let props: Retained<AnyObject> = msg_send![class!(NSDictionary), dictionary];
    // NSBitmapImageFileTypePNG = 4
    let data: Option<Retained<AnyObject>> =
        msg_send![rep, representationUsingType: 4usize, properties: &*props];
    let data = data?;
    let len: usize = msg_send![&*data, length];
    let bytes: *const u8 = msg_send![&*data, bytes];
    if bytes.is_null() || len == 0 {
        return None;
    }
    Some((
        std::slice::from_raw_parts(bytes, len).to_vec(),
        w.max(0) as u32,
        h.max(0) as u32,
    ))
}

pub type ShotDone = Box<dyn FnOnce(Result<(Vec<u8>, u32, u32), String>) + Send>;

/// Snapshot of the visible page, or of `rect` (CSS px in the view), scaled
/// to `width` px wide, with `covers` painted over.
pub fn snapshot(
    webview: &Webview,
    rect: Option<(f64, f64, f64, f64)>,
    width: f64,
    covers: Option<Covers>,
    guard: UrlGuard,
    done: ShotDone,
) {
    let pending = std::sync::Arc::new(std::sync::Mutex::new(Some(done)));
    let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let r2 = ran.clone();
    let p_out = pending.clone();
    with_view(webview, move |view| {
        r2.store(true, std::sync::atomic::Ordering::SeqCst);
        snapshot_of(view, rect, width, covers, guard, pending);
    });
    gone_if_not(&ran, &p_out);
}

/// [`snapshot`] of `view`.
pub(crate) fn snapshot_of(
    view: &WKWebView,
    rect: Option<(f64, f64, f64, f64)>,
    width: f64,
    covers: Option<Covers>,
    guard: UrlGuard,
    pending: std::sync::Arc<Pending<(Vec<u8>, u32, u32)>>,
) {
    unsafe {
        if let Err(e) = check(view, &guard) {
            if let Some(d) = pending.lock().unwrap_or_else(|e| e.into_inner()).take() {
                d(Err(e));
            }
            return;
        }
        let conf: Retained<AnyObject> = msg_send![class!(WKSnapshotConfiguration), new];
        let bounds: NSRect = msg_send![view, bounds];
        let mut area = NSRect::new(NSPoint::new(0.0, 0.0), bounds.size);
        if let Some((x, y, w, h)) = rect {
            area = NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
            let _: () = msg_send![&*conf, setRect: area];
        }
        let num: Retained<AnyObject> = msg_send![class!(NSNumber), numberWithDouble: width];
        let _: () = msg_send![&*conf, setSnapshotWidth: &*num];
        // A hidden view has no screen updates to wait for.
        let has: bool = msg_send![&*conf, respondsToSelector: sel!(setAfterScreenUpdates:)];
        if has {
            let _: () = msg_send![&*conf, setAfterScreenUpdates: false];
        }
        let p = pending.clone();
        let weak = objc2::rc::Weak::new(view);
        let block = RcBlock::new(move |image: *mut AnyObject, error: *mut NSError| {
            let still = weak
                .load()
                .map_or(Err("the tab's page is gone".to_string()), |v| {
                    check(&v, &guard)
                });
            let out = match (image.as_ref(), error.as_ref()) {
                _ if still.is_err() => Err(still.err().unwrap_or_default()),
                (Some(img), _) => {
                    let cg: *mut c_void = msg_send![
                        img,
                        CGImageForProposedRect: null_mut::<c_void>(),
                        context: null_mut::<AnyObject>(),
                        hints: null_mut::<AnyObject>()
                    ];
                    let png = |cg| {
                        let (img, owned) = fit_width(cg, width);
                        let out = png_of_cgimage(img)
                            .ok_or_else(|| "could not encode the picture".to_string());
                        if owned {
                            CGImageRelease(img);
                        }
                        out
                    };
                    match &covers {
                        _ if cg.is_null() => Err("WebKit returned an empty picture".to_string()),
                        Some(c) => cover(cg, c, bounds.size, area).and_then(|painted| {
                            let out = png(painted);
                            CGImageRelease(painted);
                            out
                        }),
                        None => png(cg),
                    }
                }
                (None, Some(e)) => Err(e.localizedDescription().to_string()),
                (None, None) => Err("WebKit returned no picture".to_string()),
            };
            if let Some(d) = p.lock().unwrap_or_else(|e| e.into_inner()).take() {
                d(out);
            }
        });
        let _: () =
            msg_send![view, takeSnapshotWithConfiguration: &*conf, completionHandler: &*block];
    }
}

/// The whole page: WebKit draws it into a one-page PDF (no resizing, no
/// scrolling), rasterised here at `width` px wide; taller than
/// `max_height` CSS px, the top part.
pub fn full_page(webview: &Webview, width: f64, max_height: f64, guard: UrlGuard, done: ShotDone) {
    let make = move |data: &AnyObject| unsafe { raster_pdf(data, width, max_height) };
    as_pdf(webview, guard, make, done);
}

pub type PdfDone = Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>;

/// The page as a PDF: one page, as long as it is. (Sheets of paper WebKit
/// only makes for a printer.)
pub fn pdf(webview: &Webview, _print: Print, guard: UrlGuard, done: PdfDone) {
    let make = |data: &AnyObject| unsafe {
        let (bytes, len): (*const c_void, usize) =
            (msg_send![data, bytes], msg_send![data, length]);
        if bytes.is_null() || len == 0 {
            return Err("WebKit returned no page".to_string());
        }
        Ok(std::slice::from_raw_parts(bytes.cast::<u8>(), len).to_vec())
    };
    as_pdf(webview, guard, make, done);
}

/// Have WebKit draw the whole page into a one-page PDF (an `NSData`), and
/// `make` of it what was asked for.
fn as_pdf<T: 'static>(
    webview: &Webview,
    guard: UrlGuard,
    make: impl Fn(&AnyObject) -> Result<T, String> + Send + 'static,
    done: Box<dyn FnOnce(Result<T, String>) + Send>,
) {
    let pending = std::sync::Arc::new(std::sync::Mutex::new(Some(done)));
    let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let r2 = ran.clone();
    let p_out = pending.clone();
    with_view(webview, move |view| unsafe {
        r2.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Err(e) = check(view, &guard) {
            if let Some(d) = pending.lock().unwrap_or_else(|e| e.into_inner()).take() {
                d(Err(e));
            }
            return;
        }
        let conf: Retained<AnyObject> = msg_send![class!(WKPDFConfiguration), new];
        let p = pending.clone();
        let weak = objc2::rc::Weak::new(view);
        let block = RcBlock::new(move |pdf: *mut AnyObject, error: *mut NSError| {
            let still = weak
                .load()
                .map_or(Err("the tab's page is gone".to_string()), |v| {
                    check(&v, &guard)
                });
            let out = match (pdf.as_ref(), error.as_ref()) {
                _ if still.is_err() => Err(still.err().unwrap_or_default()),
                (Some(data), _) => make(data),
                (None, Some(e)) => Err(e.localizedDescription().to_string()),
                (None, None) => Err("WebKit returned no page".to_string()),
            };
            if let Some(d) = p.lock().unwrap_or_else(|e| e.into_inner()).take() {
                d(out);
            }
        });
        let _: () = msg_send![view, createPDFWithConfiguration: &*conf, completionHandler: &*block];
    });
    gone_if_not(&ran, &p_out);
}

unsafe fn raster_pdf(
    data: &AnyObject,
    width: f64,
    max_height: f64,
) -> Result<(Vec<u8>, u32, u32), String> {
    let img = raster_pdf_image(data, width, max_height)?;
    let out = png_of_cgimage(img).ok_or_else(|| "could not encode the picture".to_string());
    CGImageRelease(img);
    out
}

/// The PDF's first page as an image (caller releases it).
unsafe fn raster_pdf_image(
    data: &AnyObject,
    width: f64,
    max_height: f64,
) -> Result<*mut c_void, String> {
    let provider = CGDataProviderCreateWithCFData(data as *const AnyObject as *const c_void);
    if provider.is_null() {
        return Err("could not read WebKit's page".into());
    }
    let doc = CGPDFDocumentCreateWithProvider(provider);
    CGDataProviderRelease(provider);
    if doc.is_null() {
        return Err("could not read WebKit's page".into());
    }
    let page = CGPDFDocumentGetPage(doc, 1);
    if page.is_null() {
        CGPDFDocumentRelease(doc);
        return Err("WebKit's page is empty".into());
    }
    let bx = CGPDFPageGetBoxRect(page, 0); // kCGPDFMediaBox
    let (bw, bh) = (bx.size.width.max(1.0), bx.size.height.max(1.0));
    let scale = (width / bw).min(4.0);
    // At most `max_height` CSS px of page, and never a picture taller than
    // model APIs accept.
    let shown_h = bh
        .min(max_height)
        .min(super::policy::max_image_pixels() / scale);
    let (pw, ph) = (
        (bw * scale).round().max(1.0),
        (shown_h * scale).round().max(1.0),
    );
    let cs = CGColorSpaceCreateDeviceRGB();
    // kCGImageAlphaPremultipliedLast = 1
    let ctx = CGBitmapContextCreate(null_mut(), pw as usize, ph as usize, 8, 0, cs, 1);
    CGColorSpaceRelease(cs);
    if ctx.is_null() {
        CGPDFDocumentRelease(doc);
        return Err("not enough memory for the picture".into());
    }
    CGContextSetRGBFillColor(ctx, 1.0, 1.0, 1.0, 1.0);
    CGContextFillRect(
        ctx,
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(pw, ph)),
    );
    CGContextScaleCTM(ctx, scale, scale);
    // PDF space starts at the bottom: show the top `shown_h`.
    CGContextTranslateCTM(ctx, -bx.origin.x, -(bh - shown_h) - bx.origin.y);
    CGContextDrawPDFPage(ctx, page);
    let img = CGBitmapContextCreateImage(ctx);
    CGContextRelease(ctx);
    CGPDFDocumentRelease(doc);
    if img.is_null() {
        return Err("could not draw the page".into());
    }
    Ok(img)
}

// ---- the app -------------------------------------------------------------------------------

/// Hide Foxlite (⌘H) — started in the background by an agent, it shows
/// nothing until the owner brings it up.
pub fn hide_app() {
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        if let Some(app) = app.as_ref() {
            let _: () = msg_send![app, hide: null_mut::<AnyObject>()];
        }
    }
}

fn app_hidden_or_inactive() -> bool {
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let Some(app) = app.as_ref() else { return true };
        let hidden: bool = msg_send![app, isHidden];
        let active: bool = msg_send![app, isActive];
        hidden || !active
    }
}

/// The owner's answer to "allow this program?".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Allow,
    Always,
    Deny,
}

/// Ask the owner, as a sheet on `window` (the focused browser window): a
/// native alert no page can draw or dismiss. Return does nothing (no
/// accidental "Allow" while typing); Esc is "Don't Allow". While Foxlite
/// is hidden or in the background, its Dock icon bounces until they look.
pub fn ask_owner(
    window: &tauri::Window,
    title: String,
    info: String,
    always: bool,
    done: Box<dyn FnOnce(Answer)>,
) {
    let ns_window = match window.ns_window() {
        Ok(p) if !p.is_null() => p as *mut AnyObject,
        _ => {
            done(Answer::Deny);
            return;
        }
    };
    unsafe {
        let alert: Option<Retained<AnyObject>> = msg_send![class!(NSAlert), new];
        let Some(alert) = alert else {
            done(Answer::Deny);
            return;
        };
        let _: () = msg_send![&*alert, setMessageText: &*NSString::from_str(&title)];
        let _: () = msg_send![&*alert, setInformativeText: &*NSString::from_str(&info)];
        let allow: Retained<AnyObject> =
            msg_send![&*alert, addButtonWithTitle: ns_string!("Allow")];
        // "Always Allow" only for a program that can be pinned down (its
        // signature, or this exact build).
        if always {
            let _: Retained<AnyObject> =
                msg_send![&*alert, addButtonWithTitle: ns_string!("Always Allow")];
        }
        let deny: Retained<AnyObject> =
            msg_send![&*alert, addButtonWithTitle: ns_string!("Don’t Allow")];
        let _: () = msg_send![&*allow, setKeyEquivalent: ns_string!("")];
        let _: () = msg_send![&*deny, setKeyEquivalent: ns_string!("\u{1b}")];
        let pending = Cell::new(Some(done));
        let on_end = RcBlock::new(move |response: isize| {
            // NSAlertFirstButtonReturn = 1000, then 1001, 1002.
            let answer = match (response, always) {
                (1000, _) => Answer::Allow,
                (1001, true) => Answer::Always,
                _ => Answer::Deny,
            };
            if let Some(d) = pending.take() {
                d(answer);
            }
        });
        let _: () = msg_send![
            &*alert,
            beginSheetModalForWindow: &*ns_window,
            completionHandler: &*on_end
        ];
        if app_hidden_or_inactive() {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            if let Some(app) = app.as_ref() {
                // NSCriticalRequest = 0: bounce until the app is activated.
                let _: isize = msg_send![app, requestUserAttention: 0usize];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RGBA bytes of `img` (drawn into a buffer we own).
    unsafe fn pixels(img: *mut c_void) -> (Vec<u8>, usize, usize) {
        let (w, h) = (CGImageGetWidth(img), CGImageGetHeight(img));
        let mut buf = vec![0u8; w * h * 4];
        let cs = CGColorSpaceCreateDeviceRGB();
        let ctx = CGBitmapContextCreate(buf.as_mut_ptr().cast(), w, h, 8, w * 4, cs, 1);
        CGColorSpaceRelease(cs);
        CGContextDrawImage(
            ctx,
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w as f64, h as f64)),
            img,
        );
        CGContextRelease(ctx);
        (buf, w, h)
    }

    /// A one-page PDF, `w`×`h` points, blue in its top `blue` points.
    fn pdf(w: u32, h: u32, blue: u32) -> Vec<u8> {
        let content = format!("0 0 1 rg 0 {} {w} {blue} re f\n", h - blue);
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Contents 4 0 R >>"),
            format!(
                "<< /Length {} >>\nstream\n{content}endstream",
                content.len()
            ),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes(),
        );
        for o in offsets {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objs.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn retina_pictures_are_scaled_to_the_asked_width() {
        unsafe {
            let cs = CGColorSpaceCreateDeviceRGB();
            let ctx = CGBitmapContextCreate(null_mut(), 400, 200, 8, 0, cs, 1);
            CGColorSpaceRelease(cs);
            CGContextSetRGBFillColor(ctx, 1.0, 0.0, 0.0, 1.0);
            CGContextFillRect(
                ctx,
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(400.0, 200.0)),
            );
            let img = CGBitmapContextCreateImage(ctx);
            CGContextRelease(ctx);
            let (same, owned) = fit_width(img, 400.0);
            assert!(!owned && same == img);
            let (small, owned) = fit_width(img, 100.0);
            assert!(owned);
            assert_eq!((CGImageGetWidth(small), CGImageGetHeight(small)), (100, 50));
            let (png, w, h) = png_of_cgimage(small).expect("png");
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!((w, h), (100, 50));
            CGImageRelease(small);
            CGImageRelease(img);
        }
    }

    #[test]
    fn covers_are_painted_over() {
        unsafe {
            let cs = CGColorSpaceCreateDeviceRGB();
            let ctx = CGBitmapContextCreate(null_mut(), 400, 200, 8, 0, cs, 1);
            CGColorSpaceRelease(cs);
            CGContextSetRGBFillColor(ctx, 1.0, 0.0, 0.0, 1.0);
            let whole = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(400.0, 200.0));
            CGContextFillRect(ctx, whole);
            let img = CGBitmapContextCreateImage(ctx);
            CGContextRelease(ctx);
            // A field near the top left of a view of 200 × 100 points.
            let covers = |height: f64| {
                Covers::read(serde_json::json!({
                    "width": 200, "height": height, "all": true, "boxes": [[20, 10, 50, 12]]
                }))
                .expect("covers")
            };
            let view = NSSize::new(200.0, 100.0);
            let area = NSRect::new(NSPoint::new(0.0, 0.0), view);
            let out = cover(img, &covers(100.0), view, area).expect("painted");
            let (px, w, h) = pixels(out);
            assert_eq!((w, h), (400, 200));
            let red = |x: usize, y: usize| px[(y * w + x) * 4..][..3] == [255, 0, 0];
            for (x, y) in [(40, 20), (139, 20), (40, 43), (139, 43)] {
                assert!(!red(x, y), "{x},{y} is still to be seen");
            }
            for (x, y) in [(30, 30), (150, 30), (90, 10), (90, 50), (90, 170)] {
                assert!(red(x, y), "{x},{y} is not a field's");
            }
            CGImageRelease(out);
            assert!(cover(img, &covers(80.0), view, area).is_err());
            CGImageRelease(img);
        }
    }

    #[test]
    fn full_pages_rasterise_from_the_top() {
        unsafe {
            let bytes = pdf(300, 600, 200);
            let data: Retained<AnyObject> = msg_send![class!(NSData), dataWithBytes: bytes.as_ptr().cast::<c_void>(), length: bytes.len()];
            // Whole page at half size.
            let img = raster_pdf_image(&data, 150.0, 10_000.0).expect("page");
            let (px, w, h) = pixels(img);
            assert_eq!((w, h), (150, 300));
            let at = |x: usize, y: usize| &px[(y * w + x) * 4..(y * w + x) * 4 + 3];
            assert_eq!(at(75, 5), [0, 0, 255], "top is blue");
            assert_eq!(at(75, h - 5), [255, 255, 255], "bottom is white");
            CGImageRelease(img);
            // Cut at 300 points: still the top of the page.
            let img = raster_pdf_image(&data, 300.0, 300.0).expect("page");
            let (px, w, h) = pixels(img);
            assert_eq!((w, h), (300, 300));
            let at = |x: usize, y: usize| &px[(y * w + x) * 4..(y * w + x) * 4 + 3];
            assert_eq!(at(10, 10), [0, 0, 255]);
            assert_eq!(at(10, 250), [255, 255, 255]);
            CGImageRelease(img);
            let (png, pw, ph) = raster_pdf(&data, 120.0, 10_000.0).expect("png");
            assert_eq!(&png[1..4], b"PNG");
            assert_eq!((pw, ph), (120, 240));
        }
    }

    #[test]
    fn results_convert_to_json() {
        unsafe {
            let dict: Retained<AnyObject> = msg_send![class!(NSMutableDictionary), new];
            let n: Retained<AnyObject> = msg_send![class!(NSNumber), numberWithDouble: 2.5f64];
            let i: Retained<AnyObject> = msg_send![class!(NSNumber), numberWithInt: 7i32];
            let b: Retained<AnyObject> = msg_send![class!(NSNumber), numberWithBool: true];
            let null: Retained<AnyObject> = msg_send![class!(NSNull), null];
            let s = NSString::from_str("héllo");
            let arr: Retained<AnyObject> = msg_send![class!(NSMutableArray), new];
            let _: () = msg_send![&*arr, addObject: &*i];
            let _: () = msg_send![&*arr, addObject: &*null];
            let _: () = msg_send![&*dict, setObject: &*n, forKey: &*NSString::from_str("n")];
            let _: () = msg_send![&*dict, setObject: &*b, forKey: &*NSString::from_str("b")];
            let _: () = msg_send![&*dict, setObject: &*s, forKey: &*NSString::from_str("s")];
            let _: () = msg_send![&*dict, setObject: &*arr, forKey: &*NSString::from_str("a")];
            let mut budget = Budget::new();
            let v = to_json(Retained::as_ptr(&dict) as *mut AnyObject, 0, &mut budget);
            assert_eq!(
                v,
                serde_json::json!({"n": 2.5, "b": true, "s": "héllo", "a": [7, null]})
            );
            assert_eq!(to_json(null_mut(), 0, &mut budget), Value::Null);
            // Text is budgeted in bytes, not only in nodes.
            let big = NSString::from_str(&"x".repeat(5000));
            let mut small = Budget {
                nodes: 100,
                bytes: 1000,
            };
            let v = to_json(Retained::as_ptr(&big) as *mut AnyObject, 0, &mut small);
            let t = v.as_str().unwrap();
            assert!(
                t.len() < 1100 && t.ends_with("(cut: too long)"),
                "{}",
                t.len()
            );
            assert_eq!(small.bytes, 0);
            assert_eq!(
                to_json(Retained::as_ptr(&big) as *mut AnyObject, 0, &mut small),
                Value::String("…".into())
            );
        }
    }
}
