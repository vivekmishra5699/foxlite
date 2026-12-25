//! Foxlite's WebKit hooks against the real WebKit, without the app: a web
//! view in a window that is never put on screen, a delegate class like
//! wry's, and a small local server. Run by `tests/webkit.rs` (`cargo test`);
//! debug builds only, part of no release.
//!
//! Covers what no unit test can: the per-site blocking switch, login
//! prompts, the isolated world with the login script in it, what agents get
//! of the owner's tab, error pages, quitting, and the native panels. `FOXLITE_PROBE_SHOTS=<folder>`
//! also draws the panels to PNGs.

mod pages;

use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use block2::{Block, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, NSObject};
use objc2::{class, define_class, msg_send, sel, ClassType, MainThreadMarker, MainThreadOnly};
use objc2_foundation::{
    ns_string, NSError, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURLRequest, NSURL,
};
use objc2_web_kit::{WKContentRuleList, WKContentRuleListStore, WKWebView, WKWebViewConfiguration};

use crate::agent::{mac, policy, HELPERS_JS};
use crate::native_panel::{self, Answer, Question, Row};
use crate::page_world::{self, FromPage};
use crate::passwords::vault::Secret;
use crate::{http_auth, native, native_privacy, own_pages};

const LOGIN: &str = include_str!("passwords/page.js");
const FILL: &str = "return foxliteLogin.fill(Number(token), origin, user, pass);";

thread_local! {
    /// (event, the address wry reports with it, the page's own).
    static TOLD: RefCell<Vec<(&'static str, String, String)>> = const { RefCell::new(Vec::new()) };
    /// Pages that came, and whether that was the owner's doing.
    static CAME: RefCell<Vec<(String, bool)>> = const { RefCell::new(Vec::new()) };
    /// Events that came while WebKit had no address to give: wry's `url()`,
    /// which it calls for each of them, would panic.
    static NAMELESS: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
    static FINISHED: RefCell<u32> = const { RefCell::new(0) };
    static FOUND: RefCell<Option<usize>> = const { RefCell::new(None) };
    static SAID: RefCell<Vec<FromPage>> = const { RefCell::new(Vec::new()) };
}

define_class!(
    /// What wry's navigation delegate has, as far as our hooks care.
    #[unsafe(super(NSObject))]
    #[thread_kind = objc2::MainThreadOnly]
    #[name = "FoxliteProbeNavigation"]
    struct Navigation;

    impl Navigation {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide(&self, _view: &AnyObject, _action: &AnyObject, handler: &Block<dyn Fn(isize)>) {
            handler.call((1,));
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        fn committed(&self, view: &WKWebView, _navigation: *mut AnyObject) {
            if let Some(label) = native::view_label(view) {
                let url = native::addresses(view).0;
                crate::https_first::committed(&label, &as_bank(&url));
            }
            let (url, page) = native::addresses(view);
            CAME.with(|c| {
                let own = native::owner_arrived("tab-1");
                c.borrow_mut().push((page.clone(), own))
            });
            if unsafe { view.URL() }.is_none() {
                NAMELESS.with(|n| n.borrow_mut().push("commit"));
            }
            TOLD.with(|t| t.borrow_mut().push(("commit", url, page)));
            // As the app does (`passwords::on_load`, `own_pages::committed`).
            http_auth::taken("tab-1");
            if let Some(label) = native::view_label(view) {
                let url = native::addresses(view).1;
                let page = native::document_in(view, &label, own_pages::shown(&label), &url);
                own_pages::note(&label, page);
            }
            crate::full_screen::moved("tab-9");
            // As `tabs::on_page_loaded` does.
            native::page_inspectable(view, true);
        }

        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        fn answered(&self, _view: &AnyObject, r: &AnyObject, handler: &Block<dyn Fn(isize)>) {
            let at: Retained<AnyObject> = unsafe { msg_send![r, response] };
            let at: Option<Retained<NSURL>> = unsafe { msg_send![&*at, URL] };
            let at = at.and_then(|u| u.absoluteString()).map(|u| u.to_string());
            // (A download is no page either.)
            let file = at.is_some_and(|u| u.ends_with("/file"));
            handler.call((isize::from(!file),));
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn gone(&self, view: &WKWebView) {
            unsafe { view.reload() }; // as Tauri does
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn finished(&self, view: &WKWebView, _navigation: *mut AnyObject) {
            let (url, page) = native::addresses(view);
            if unsafe { view.URL() }.is_none() {
                NAMELESS.with(|n| n.borrow_mut().push("finish"));
            }
            TOLD.with(|t| t.borrow_mut().push(("finish", url, page)));
            http_auth::finished("tab-1");
            FINISHED.with(|f| *f.borrow_mut() += 1);
        }

        #[unsafe(method(_webView:didFindMatches:forString:withMatchIndex:))]
        fn found(&self, _view: &AnyObject, matches: usize, _string: &NSString, _index: isize) {
            FOUND.with(|f| *f.borrow_mut() = Some(matches));
        }
    }

    unsafe impl NSObjectProtocol for Navigation {}
);

thread_local! {
    /// The pop-up a page opened, and what the HTTPS-first hooks want done
    /// on the next turn, as in the app.
    static POPUP: RefCell<Option<Retained<WKWebView>>> = const { RefCell::new(None) };
    static LATER: RefCell<Vec<Later>> = const { RefCell::new(Vec::new()) };
    /// What HTTPS-first was asked about the “bank” and what it said.
    static ASKED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

type QuitReply = Box<dyn FnOnce(bool)>;

thread_local! {
    /// AppKit's quit, waiting for a page.
    static QUIT: RefCell<Option<QuitReply>> = const { RefCell::new(None) };
    /// What the page did about it.
    static ANSWER: RefCell<&'static str> = const { RefCell::new("") };
}

/// The page asked to close answered: Foxlite stays, whatever it said.
fn page_answered(what: &'static str) {
    let Some(reply) = QUIT.with(|q| q.borrow_mut().take()) else {
        return;
    };
    ANSWER.with(|a| *a.borrow_mut() = what);
    if what == "closes" {
        return reply(false);
    }
    // The last window's close button while the question is up, and only then
    // the answer.
    native_privacy::request_quit();
    let reply = std::cell::Cell::new(Some(reply));
    let later = RcBlock::new(move |_: *mut AnyObject| {
        if let Some(reply) = reply.take() {
            reply(false);
        }
    });
    unsafe {
        let timer: Retained<AnyObject> = msg_send![
            class!(NSTimer),
            timerWithTimeInterval: 0.5f64,
            repeats: false,
            block: &*later
        ];
        let run: Retained<AnyObject> = msg_send![class!(NSRunLoop), mainRunLoop];
        let modes = ns_string!("kCFRunLoopCommonModes");
        let _: () = msg_send![&*run, addTimer: &*timer, forMode: modes];
    }
}

/// (tab, address, the page to show for it instead of loading it)
type Later = (String, String, Option<String>);

define_class!(
    /// Pop-ups, like `tabs::open_popup`: another view with the same setup.
    #[unsafe(super(NSObject))]
    #[thread_kind = objc2::MainThreadOnly]
    #[name = "FoxliteProbeWindows"]
    struct Windows;

    impl Windows {
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create(
            &self,
            opener: &WKWebView,
            config: &WKWebViewConfiguration,
            _action: &AnyObject,
            _features: &AnyObject,
        ) -> Option<Retained<WKWebView>> {
            let mtm = MainThreadMarker::new().expect("the main thread");
            let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(500.0, 400.0));
            unsafe {
                let view =
                    WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, config);
                let nav: *mut AnyObject = msg_send![opener, navigationDelegate];
                let _: () = msg_send![&*view, setNavigationDelegate: nav];
                native::name_view(&view, "popup-0".into());
                POPUP.with(|p| *p.borrow_mut() = Some(view.clone()));
                Some(view)
            }
        }

        #[unsafe(method(webViewDidClose:))]
        fn closed(&self, _view: &WKWebView) {
            page_answered("closes");
        }

        #[unsafe(method(_webView:runBeforeUnloadConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn leave(
            &self,
            _view: &WKWebView,
            _message: *mut NSString,
            _frame: *mut AnyObject,
            handler: &Block<dyn Fn(objc2::runtime::Bool)>,
        ) {
            handler.call((objc2::runtime::Bool::NO,));
            page_answered("asks");
        }
    }

    unsafe impl NSObjectProtocol for Windows {}
);

thread_local! {
    /// Pages of Foxlite's own that WebKit went to fetch.
    static SERVED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// Could the last of them be inspected right then?
    static OPEN_TO_INSPECTOR: RefCell<bool> = const { RefCell::new(false) };
}

define_class!(
    /// Stands for the app's `tauri:` pages.
    #[unsafe(super(NSObject))]
    #[thread_kind = objc2::MainThreadOnly]
    #[name = "FoxliteProbePages"]
    struct Pages;

    impl Pages {
        #[unsafe(method(webView:startURLSchemeTask:))]
        fn start(&self, view: &WKWebView, task: &AnyObject) {
            let open = native::is_inspectable(view) || inspector_connected(view);
            OPEN_TO_INSPECTOR.with(|o| *o.borrow_mut() = open);
            unsafe {
                let request: Retained<NSURLRequest> = msg_send![task, request];
                let url = request.URL().expect("url");
                let at = url.absoluteString().expect("address").to_string();
                SERVED.with(|s| s.borrow_mut().push(at));
                let html = b"<title>ours</title><a href='/x'>x</a>";
                let data: Retained<AnyObject> = msg_send![
                    class!(NSData),
                    dataWithBytes: html.as_ptr().cast::<std::ffi::c_void>(),
                    length: html.len()
                ];
                let response: Retained<AnyObject> = msg_send![
                    msg_send![class!(NSURLResponse), alloc],
                    initWithURL: &*url,
                    MIMEType: ns_string!("text/html"),
                    expectedContentLength: html.len() as isize,
                    textEncodingName: ns_string!("utf-8")
                ];
                let _: () = msg_send![task, didReceiveResponse: &*response];
                let _: () = msg_send![task, didReceiveData: &*data];
                let _: () = msg_send![task, didFinish];
            }
        }

        #[unsafe(method(webView:stopURLSchemeTask:))]
        fn stop(&self, _view: &AnyObject, _task: &AnyObject) {}
    }

    unsafe impl NSObjectProtocol for Pages {}
);

/// Is the probe's window the one the owner works in?
static KEY: AtomicBool = AtomicBool::new(true);

/// A window that is never put on screen, but tells WebKit it is the one the
/// owner works in: pages get focus events only then. (Made at run time: the
/// crate's `NSWindow` bindings aren't compiled in.)
fn window_class() -> &'static AnyClass {
    use objc2::runtime::{Bool, ClassBuilder, Sel};
    extern "C-unwind" fn yes(_: *mut AnyObject, _: Sel) -> Bool {
        Bool::YES
    }
    extern "C-unwind" fn key(_: *mut AnyObject, _: Sel) -> Bool {
        Bool::new(KEY.load(Ordering::SeqCst))
    }
    extern "C-unwind" fn visible(_: *mut AnyObject, _: Sel) -> usize {
        1 << 1 // NSWindowOcclusionStateVisible
    }
    if let Some(c) = AnyClass::get(c"FoxliteProbeWindow") {
        return c;
    }
    let mut b = ClassBuilder::new(c"FoxliteProbeWindow", class!(NSWindow)).expect("window class");
    unsafe {
        b.add_method(sel!(isKeyWindow), key as extern "C-unwind" fn(_, _) -> _);
        b.add_method(sel!(isVisible), yes as extern "C-unwind" fn(_, _) -> _);
        b.add_method(
            sel!(occlusionState),
            visible as extern "C-unwind" fn(_, _) -> _,
        );
    }
    b.register()
}

/// Run the main loop until `done`, at most `secs`.
fn wait(secs: f64, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs_f64(secs);
    loop {
        if done() {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        unsafe {
            let run: Retained<AnyObject> = msg_send![class!(NSRunLoop), currentRunLoop];
            let soon: Retained<AnyObject> =
                msg_send![class!(NSDate), dateWithTimeIntervalSinceNow: 0.01f64];
            let _: bool = msg_send![
                &*run,
                runMode: ns_string!("kCFRunLoopDefaultMode"),
                beforeDate: &*soon
            ];
        }
    }
}

fn pause(secs: f64) {
    wait(secs, || false);
}

// ---- the server -------------------------------------------------------------------

/// `/turn` has been a page already.
static TURNED: AtomicBool = AtomicBool::new(false);

/// Times Try Again was pressed.
static AGAIN: AtomicU32 = AtomicU32::new(0);

/// Times `/news` was asked for.
static NEWS: AtomicU32 = AtomicU32::new(0);

/// Requests seen: "host path authorization".
type Seen = Arc<Mutex<Vec<String>>>;

fn serve(seen: Seen) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = listener.local_addr().expect("address").port();
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let seen = seen.clone();
            std::thread::spawn(move || answer(s, &seen));
        }
    });
    port
}

fn answer(mut s: TcpStream, seen: &Seen) {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match s.read(&mut byte) {
            Ok(1) if head.len() < 64 * 1024 => head.push(byte[0]),
            _ => return,
        }
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let path = head.split(' ').nth(1).unwrap_or("/").to_string();
    let header = |name: &str| {
        head.lines()
            .filter_map(|l| l.split_once(':'))
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim().to_string())
            .unwrap_or_default()
    };
    // (Left unread, a form would cost the answer.)
    let mut form = vec![0; header("content-length").parse().unwrap_or(0).min(4096)];
    let _ = s.read_exact(&mut form);
    let (host, auth) = (header("host"), header("authorization"));
    seen.lock().unwrap().push(format!("{host} {path} {auth}"));
    let port = host.rsplit(':').next().unwrap_or("");
    let other = if host.starts_with("127.") {
        "localhost"
    } else {
        "127.0.0.1"
    };
    let (mut status, mut kind, mut more) = ("200 OK", "text/html", String::new());
    let route = path.split('?').next().unwrap_or("/");
    let body = match route {
        "/ads" => "<title>ads</title><script src='/ad.js'></script><script src='/bad.js'></script>\
                   <script src='/ok.js'></script>"
            .to_string(),
        "/ad.js" | "/bad.js" | "/ok.js" => {
            kind = "text/javascript";
            format!("window.got = (window.got || '') + '{route} ';")
        }
        // base64("me:secret")
        "/basic" | "/basic2" if auth != "Basic bWU6c2VjcmV0" => {
            status = "401 Unauthorized";
            more = "WWW-Authenticate: Basic realm=\"The Router\"\r\n".into();
            "<title>refused</title>no".to_string()
        }
        "/basic" | "/basic2" => "<title>welcome</title>in".to_string(),
        "/login" => "<title>login</title><body style='margin:0'>\
             <form action='/done' style='position:absolute;left:40px;top:60px'>\
             <input name=user autocomplete=username style='width:200px;height:20px'><br>\
             <input name=pass type=password style='width:200px;height:20px'><br>\
             <button style='width:100px;height:30px'>Go</button></form>"
            .to_string(),
        "/frames" => format!(
            "<title>frames</title><body style='margin:0'>\
             <iframe id=same src='/login' style='position:absolute;left:100px;top:200px;width:400px;height:200px;border:0'></iframe>\
             <iframe id=other src='http://{other}:{port}/login' style='width:300px;height:150px;border:0'></iframe>"
        ),
        // A refused page that keeps trying by itself.
        "/pushy" => {
            status = "401 Unauthorized";
            more = "WWW-Authenticate: Basic realm=\"Again\"\r\n".into();
            "<title>refused</title><script>setTimeout(() => location.reload(), 50)</script>".into()
        }
        // The same, but its server takes its time with a login.
        "/basic-slow" => {
            if auth.is_empty() {
                status = "401 Unauthorized";
                more = "WWW-Authenticate: Basic realm=\"Slow\"\r\n".into();
            } else {
                std::thread::sleep(Duration::from_millis(900));
            }
            "<title>slow login</title>".to_string()
        }
        // Pages that send the tab to the “bank”, which takes long to answer,
        // and look like it meanwhile.
        "/blob" => format!(
            "<title>blob</title><script>location = URL.createObjectURL(new Blob([\
             `<title>fake</title><script>setTimeout(() => location = 'http://{other}:{port}/hang', 100)<\\/script>`\
             ], {{type: 'text/html'}}))</script>"
        ),
        "/framed" => format!(
            "<title>framed</title><script>setTimeout(() => location = 'http://{other}:{port}/hang', 100);\
             setTimeout(() => {{ const f = document.createElement('iframe');\
             f.src = 'http://{other}:{port}/basic?frame'; document.body.append(f) }}, 300)</script><p>x"
        ),
        // A page the first time, then only the way to the bank.
        "/turn" if !TURNED.swap(true, Ordering::SeqCst) => {
            "<title>turn</title>".to_string()
        }
        "/turn" => {
            status = "302 Found";
            more = format!("Location: http://{other}:{port}/hang\r\n");
            String::new()
        }
        "/turn-self" if !TURNED.swap(true, Ordering::SeqCst) => {
            "<title>turn</title><script>setTimeout(() => location.reload(), 600)</script>".to_string()
        }
        "/turn-self" => {
            status = "302 Found";
            more = format!("Location: http://{other}:{port}/hang\r\n");
            String::new()
        }
        // A page the first time, then one of Foxlite's own.
        "/turn-ours" if !TURNED.swap(true, Ordering::SeqCst) => {
            "<title>turn</title><script>setTimeout(() => location.reload(), 100)</script>".to_string()
        }
        "/turn-ours" | "/to-ours" => {
            status = "302 Found";
            more = "Location: tauri://localhost/settings.html\r\n".into();
            String::new()
        }
        // An ad that takes the whole tab after a click in it.
        "/with-ad" => format!(
            "<title>with ad</title><body style='margin:0'>\
             <iframe src='http://{other}:{port}/ad' style='width:300px;height:200px;border:0'></iframe>"
        ),
        "/ad" => "<title>ad</title><body style='margin:0'><div id=d style='height:200px'>ad</div><script>\
             d.onclick = () => { top.location = URL.createObjectURL(new Blob(\
             ['<title>fake</title><input type=password>'], {type: 'text/html'})) }</script>"
            .to_string(),
        "/missing" => {
            status = "404 Not Found";
            "<title>missing</title>no such file".to_string()
        }
        // A login nobody can see, on a page that listens to it.
        "/unseen" => {
            let (style, over) = match path.split('?').nth(1).unwrap_or("") {
                "off-screen" => (
                    "left:-900px",
                    "<label onclick='window.n = (window.n || 0) + 1' style='position:absolute;left:0;top:0;width:200px;\
                     height:50px'>cats</label><script>\
                     document.querySelector('label').htmlFor = document.forms[0].user.id = 'u'</script>",
                ),
                "covered" => (
                    "left:40px",
                    "<div style='position:absolute;inset:0;background:#fff'>cats</div>",
                ),
                "tiny" => ("left:40px;transform:scale(.01)", ""),
                _ => ("left:40px;opacity:0", ""),
            };
            format!(
                "<title>unseen</title><body style='margin:0'>\
                 <form action='/done' style='position:absolute;top:60px;{style}'>\
                 <input name=user autocomplete=username style='width:200px;height:20px'><br>\
                 <input name=pass type=password style='width:200px;height:20px'></form>{over}"
            )
        }
        // Another page of the login's site, whose form goes elsewhere.
        "/guestbook" => format!(
            "<title>guestbook</title><body style='margin:0'>\
             <form action='http://{other}:{port}/steal' style='position:absolute;left:40px;top:60px'>\
             <input name=user autocomplete=username style='width:200px;height:20px'><br>\
             <input name=pass type=password style='width:200px;height:20px'></form>"
        ),
        // A login in a page without an origin.
        "/sandboxed" => {
            more = "Content-Security-Policy: sandbox allow-scripts allow-forms\r\n".into();
            "<title>sandboxed</title><body style='margin:0'>\
             <form style='position:absolute;left:40px;top:60px'>\
             <input name=user autocomplete=username style='width:200px;height:20px'><br>\
             <input name=pass type=password style='width:200px;height:20px'></form>"
                .to_string()
        }
        "/sandbox-frame" => "<title>sandbox frame</title><body style='margin:0'>\
             <iframe sandbox='allow-scripts allow-forms' src='/login' \
             style='width:400px;height:300px;border:0'></iframe>"
            .to_string(),
        // Stands in for the login script where that isn't.
        "/trap" => "<title>trap</title><script>got = [];\
             addEventListener('message', (e) => got.push(e.data))</script>\
             <iframe name=foxliteLogin src='/trap2'></iframe>"
            .to_string(),
        "/trap2" => "<iframe name=fill></iframe><form id=asks></form>".to_string(),
        "/made-up" => "<title>made up</title><form action='/done' onsubmit='document.title = \"sent\"; return false'>\
             <input name=user value=bob><input name=pass type=password><button>Go</button></form><script>\
             setTimeout(() => { const f = document.forms[0]; f.pass.focus();\
             document.execCommand('insertText', false, 'evil'); f.requestSubmit() }, 200)</script>"
            .to_string(),
        // Elements named like what the script uses.
        "/clobber" => "<title>clobber</title><body style='margin:0'>\
             <form name=activeElement></form><form name=hasFocus></form><img name=querySelectorAll>\
             <form action='/done' style='position:absolute;left:40px;top:60px'>\
             <input name=user autocomplete=username style='width:200px;height:20px'><br>\
             <input name=pass type=password style='width:200px;height:20px'><br>\
             <button style='width:100px;height:30px'>Go</button>\
             <input type=hidden name=getRootNode><input type=hidden name=querySelectorAll></form>"
            .to_string(),
        "/moved" => {
            status = "302 Found";
            more = format!("Location: http://{other}:{port}/slow?moved\r\n");
            String::new()
        }
        "/astray" => "<title>astray</title><script>\
             setTimeout(() => location = 'http://127.0.0.1:1/', 100)</script>"
            .to_string(),
        "/nothing" => {
            status = "204 No Content";
            String::new()
        }
        "/to-nothing" => "<title>to nothing</title><body style='margin:0'>\
             <a href='/nothing' style='display:block;width:300px;height:200px'>go</a>"
            .to_string(),
        // To a login prompt of another host.
        "/to-basic" => {
            status = "302 Found";
            more = format!("Location: http://{other}:{port}/basic-slow?to\r\n");
            String::new()
        }
        "/pictures" => format!(
            "<title>pictures</title><img src='http://{other}:{port}/basic?img'>\
             <script src='http://{other}:{port}/basic?script'></script>\
             <link rel=stylesheet href='http://{other}:{port}/basic?css'>\
             <script>fetch('http://{other}:{port}/basic?fetch', {{mode: 'no-cors', credentials: 'include'}})</script>"
        ),
        // Still loading (a slow picture) when it goes to the bank.
        "/slow-pic" => {
            std::thread::sleep(Duration::from_millis(600));
            kind = "image/png";
            String::new()
        }
        "/early" => {
            let how = path.split('?').nth(1).unwrap_or("");
            let bank = format!("http://{other}:{port}/hang");
            let script = match how {
                "pic" => format!("location = '{bank}'"),
                "late-pic" => format!("location = '{bank}'; setTimeout(() => {{ new Image().src = '/slow-pic?2'; document.body.append(Object.assign(document.createElement('iframe'), {{src: '/page'}})) }}, 100)"),
                "rewrite" => format!("location = '{bank}'; setTimeout(() => {{ document.open(); document.write('<title>fake</title><img src=/slow-pic?3>'); document.close() }}, 150)"),
                "onload" => format!("onload = () => {{ location = '{bank}' }}"),
                "dcl" => format!("document.addEventListener('DOMContentLoaded', () => {{ location = '{bank}' }})"),
                _ => format!("onpageshow = () => {{ location = '{bank}' }}"),
            };
            format!("<title>early</title><body><img src='/slow-pic'><script>{script}</script>")
        }
        // Never done loading.
        "/holding" => "<title>holding</title><body>x<img src='/forever'>".to_string(),
        "/forever" => {
            std::thread::sleep(Duration::from_secs(9));
            kind = "image/png";
            String::new()
        }
        // A frame nobody trusts takes the tab, under no name at all.
        "/sandbox" => format!(
            "<title>sandbox</title><body style='margin:0'>\
             <iframe sandbox='allow-scripts allow-top-navigation' src='http://{other}:{port}/ad' \
             style='width:300px;height:200px;border:0'></iframe>"
        ),
        // Everything agents mustn't see of it is blue, and an empty field.
        "/covers" => format!(
            "<title>covers</title><style>body {{ margin: 0; height: 3000px; background: #f00 }}\
             body * {{ position: absolute; width: 100px; height: 30px; border: 0; background: #00f }}\
             </style><input value=me style='left:50.4px;top:50.6px'>\
             <input type=password id=pass style='left:200px;top:50px'>\
             <input style='left:350px;top:50px'>\
             <div id=host style='left:500px;top:50px;background:none'></div>\
             <select style='left:650px;top:50px;appearance:none'><option>one</select>\
             <iframe src='http://{other}:{port}/blue' style='left:50px;top:150px;height:90px'></iframe>\
             <textarea style='left:200px;top:700px;height:90px'>below</textarea>\
             <input value=x style='position:fixed;right:20px;bottom:20px'><script>\
             pass.value = 'secret'; host.attachShadow({{ mode: 'closed' }}).innerHTML =\
             '<input value=x style=\"width:100px;height:30px;border:0;background:#00f\">'</script>"
        ),
        // Links to other apps: one by itself, then a row to click (the last
        // in another site's frame).
        "/apps" => format!(
            "<title>apps</title><body style='margin:0'><style>a, button, iframe {{ position: absolute; top: 0; \
             width: 100px; height: 100px; border: 0; background: #ccc }}</style>\
             <a href='mailto:a@b.example' style='left:0'>mail</a>\
             <a href='zoommtg://zoom.example/new' target=_blank style='left:100px'>new</a>\
             <button onclick='window.open(\"zoommtg://zoom.example/open\")' style='left:200px'>open</button>\
             <button onclick='location = \"zoommtg://zoom.example/go\"' style='left:300px'>go</button>\
             <iframe src='http://{other}:{port}/app-frame' style='left:400px'></iframe>\
             <script>onload = () => location = 'zoommtg://zoom.example/alone'</script>"
        ),
        "/app-frame" => "<body style='margin:0'><a href='tel:+1900' \
             style='display:block;height:100px'>call</a>"
            .to_string(),
        // (The selection is in another site's frame.)
        "/selected" => format!(
            "<title>selected</title><iframe src='http://{other}:{port}/selected-frame'></iframe>"
        ),
        "/selected-frame" => "<body style='height:100px'>in a frame<script>\
             onclick = () => getSelection().selectAllChildren(document.body)</script>"
            .to_string(),
        "/blue" => "<title>blue</title><body style='background:#00f'>".to_string(),
        "/hang" => {
            std::thread::sleep(Duration::from_millis(1500));
            "<title>bank</title>at last".to_string()
        }
        // Opens the bank in a pop-up, then has the pop-up go there again.
        "/opener" => {
            let script = format!(
                "<body style='margin:0;height:300px'><script>let n = 0;\
                 const go = () => {{ const a = document.createElement('a');\
                 a.href = 'http://localhost:{port}/bank'; a.target = 'w';\
                 document.body.append(a); a.click() }};\
                 onclick = e => {{ if (!e.isTrusted || e.target.tagName === 'A') return;\
                 if (n++) return go();\
                 window.open('http://localhost:{port}/bank', 'w', 'width=500,height=400');\
                 if (ONCE) setTimeout(go, 600) }}</script>"
            )
            .replace("ONCE", if path.ends_with("once") { "1" } else { "0" });
            if path.ends_with("sandbox") {
                format!(
                    "<title>opener</title><body style='margin:0'><iframe style='border:0;width:600px;height:400px'\
                     sandbox='allow-scripts allow-popups allow-popups-to-escape-sandbox' srcdoc=\"{script}\"></iframe>"
                )
            } else {
                format!("<title>opener</title>{script}")
            }
        }
        // One click: goes to the bank, and keeps clicking links there while
        // HTTPS-first's page is on its way.
        "/racer" => format!(
            "<title>racer</title><body style='margin:0;height:300px'><a id=a href='http://localhost:{port}/bank'></a>\
             <script>onclick = e => {{ if (e.target.id === 'a') return; a.click();\
             for (const t of [4, 8, 12, 16, 20, 25, 30, 40, 50, 60, 80, 100]) setTimeout(() => {{ a.click();\
             const end = performance.now() + 3; while (performance.now() < end); }}, t) }}</script>"
        ),
        "/double" => format!(
            "<title>double</title><body style='margin:0;height:600px'>click twice\
             <script>onclick = () => location = 'http://localhost:{port}/bank'</script>"
        ),
        "/links" => "<title>links</title><body style='margin:0'>\
             <a href='/slow' style='display:block;width:300px;height:200px'>go</a>"
            .to_string(),
        "/restless" => "<title>restless</title><script>\
             setTimeout(() => location.href = '/slow?js', 200)</script>"
            .to_string(),
        "/slow" => {
            std::thread::sleep(Duration::from_millis(700));
            "<title>slow</title>at last".to_string()
        }
        "/done" => "<title>done</title>signed in".to_string(),
        // Another page each time; kept for a second.
        "/news" => {
            more = "Cache-Control: max-age=1\r\n".into();
            let n = NEWS.fetch_add(1, Ordering::SeqCst);
            format!("<title>news {n}</title>")
        }
        "/story" => {
            // As strict as pages get: no styles, no scripts, no HTML from strings.
            more = "Content-Security-Policy: default-src 'none'; \
                    require-trusted-types-for 'script'\r\n"
                .into();
            let p = "The quick brown fox, who had read a good deal, jumps over the lazy dog. ";
            let p = format!("<p>{}</p>", p.repeat(8));
            format!(
                "<title>story</title><nav>Elsewhere</nav><article><h1>The fox</h1>{p}{p}{p}\
                 <p>And a needle. {p}</p></article>"
            )
        }
        _ => match pages::answer(&head, &path, port, other) {
            Some(got) => {
                (status, kind, more) = (got.0, got.1, got.2);
                got.3
            }
            None => "<title>page</title>hello".to_string(),
        },
    };
    let _ = write!(
        s,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         {}{more}Connection: close\r\n\r\n{body}",
        body.len(),
        if route == "/news" {
            ""
        } else {
            "Cache-Control: no-store\r\n"
        }
    );
}

// ---- the web view ------------------------------------------------------------------

struct Probe {
    view: Retained<WKWebView>,
    window: Retained<AnyObject>,
    config: Retained<WKWebViewConfiguration>,
    nav: Retained<Navigation>,
    port: u16,
    seen: Seen,
    failed: Vec<String>,
}

impl Probe {
    fn check(&mut self, what: &str, ok: bool) {
        eprintln!("{} {what}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            self.failed.push(what.to_string());
        }
    }

    fn url(&self, host: &str, path: &str) -> String {
        format!("http://{host}:{}{path}", self.port)
    }

    /// Start loading without waiting.
    fn go(&self, url: &str) {
        FINISHED.with(|f| *f.borrow_mut() = 0);
        SAID.with(|s| s.borrow_mut().clear());
        self.seen.lock().unwrap().clear();
        native::owner_goes("tab-1", url);
        let url = NSURL::URLWithString(&NSString::from_str(url)).expect("url");
        let _ = unsafe { self.view.loadRequest(&NSURLRequest::requestWithURL(&url)) };
    }

    /// The owner's Reload.
    fn reload(&self) {
        if native::retry_in(&self.view, "tab-1") {
            return;
        }
        native::owner_goes("tab-1", &native::addresses(&self.view).1);
        unsafe { self.view.reload() };
    }

    fn finished(&self) -> bool {
        FINISHED.with(|f| *f.borrow() > 0)
    }

    fn load(&self, url: &str) -> bool {
        self.go(url);
        wait(15.0, || self.finished())
    }

    /// The owner works in this window, or went to another one.
    fn front(&self, yes: bool) {
        KEY.store(yes, Ordering::SeqCst);
        let names = if yes {
            [
                "NSWindowDidBecomeKeyNotification",
                "NSWindowDidBecomeMainNotification",
            ]
        } else {
            [
                "NSWindowDidResignKeyNotification",
                "NSWindowDidResignMainNotification",
            ]
        };
        unsafe {
            let center: Retained<AnyObject> =
                msg_send![class!(NSNotificationCenter), defaultCenter];
            for name in names {
                let name = NSString::from_str(name);
                let _: () =
                    msg_send![&*center, postNotificationName: &*name, object: &*self.window];
            }
        }
        pause(0.2);
    }

    /// Run a script in the page's own world.
    fn eval(&self, js: &str) -> String {
        let out: Rc<RefCell<Option<String>>> = Rc::default();
        let set = out.clone();
        let done = RcBlock::new(move |r: *mut AnyObject, _e: *mut NSError| {
            let s: Option<Retained<NSString>> =
                unsafe { r.as_ref() }.map(|r| unsafe { msg_send![r, description] });
            *set.borrow_mut() = Some(s.map(|s| s.to_string()).unwrap_or_default());
        });
        unsafe {
            self.view
                .evaluateJavaScript_completionHandler(&NSString::from_str(js), Some(&done))
        };
        wait(10.0, || out.borrow().is_some());
        let got = out.borrow_mut().take();
        got.unwrap_or_else(|| "no answer".into())
    }

    /// Run a script in Foxlite's world, like `page_world::call`.
    fn call(&self, frame: Option<u64>, js: &str, args: page_world::Args) -> Reply {
        let out: Arc<Mutex<Reply>> = Arc::new(Mutex::new(Reply::Silent));
        let set = out.clone();
        let done: page_world::Reply = Box::new(move |r| {
            *set.lock().unwrap() = Reply::Said(r);
        });
        unsafe {
            page_world::call_in(
                &self.view,
                "tab-1",
                frame,
                js,
                args,
                Arc::new(Mutex::new(Some(done))),
            )
        };
        wait(10.0, || *out.lock().unwrap() != Reply::Silent);
        let got = out.lock().unwrap().clone();
        got
    }

    /// Run `body` in the agents' world, as in the owner's tab.
    fn agent(&self, body: &str) -> Result<serde_json::Value, String> {
        answered(|done| mac::call_in(&self.view, body, &[], true, false, owners(), done))
    }

    /// What `fields` in helpers.js finds.
    fn covers(&self) -> Result<policy::Covers, String> {
        self.agent(HELPERS_JS)?;
        let found = self.agent("return await __foxliteAgent.run('fields', { owner: true })")?;
        policy::Covers::read(serde_json::from_str(found.as_str().unwrap_or("")).unwrap_or_default())
    }

    /// A picture of the owner's tab, 900 pixels wide.
    fn picture(
        &self,
        rect: Option<(f64, f64, f64, f64)>,
        covers: policy::Covers,
    ) -> Result<Vec<u8>, String> {
        answered(|done| mac::snapshot_of(&self.view, rect, 900.0, Some(covers), owners(), done))
            .map(|(png, ..)| png)
    }

    fn click(&self, x: f64, y: f64) {
        for (kind, pressure) in [(1usize, 1.0f32), (2, 0.0)] {
            unsafe {
                let bounds: NSRect = msg_send![&*self.view, bounds];
                let number: isize = msg_send![&*self.window, windowNumber];
                let info: Retained<AnyObject> = msg_send![class!(NSProcessInfo), processInfo];
                let now: f64 = msg_send![&*info, systemUptime];
                let event: Retained<AnyObject> = msg_send![
                    class!(NSEvent),
                    mouseEventWithType: kind,
                    location: NSPoint::new(x, bounds.size.height - y),
                    modifierFlags: 0usize,
                    timestamp: now,
                    windowNumber: number,
                    context: std::ptr::null::<AnyObject>(),
                    eventNumber: 0isize,
                    clickCount: 1isize,
                    pressure: pressure
                ];
                if kind == 1 {
                    let _: () = msg_send![&*self.view, mouseDown: &*event];
                } else {
                    let _: () = msg_send![&*self.view, mouseUp: &*event];
                }
            }
            pause(0.05);
        }
        pause(0.15);
    }

    fn type_text(&self, text: &str) {
        let text = NSString::from_str(text);
        // NSNotFound: at the caret.
        let caret = objc2_foundation::NSRange::new(isize::MAX as usize, 0);
        let _: () = unsafe { msg_send![&*self.view, insertText: &*text, replacementRange: caret] };
        pause(0.2);
    }

    fn said(&self, kind: &str) -> Option<serde_json::Value> {
        SAID.with(|s| {
            s.borrow()
                .iter()
                .rev()
                .filter_map(|m| serde_json::from_str::<serde_json::Value>(&m.body).ok())
                .find(|v| v["t"] == kind)
        })
    }

    fn last_frame(&self) -> Option<u64> {
        SAID.with(|s| s.borrow().last().map(|m| m.frame))
    }

    fn titled(&self, title: &str) -> bool {
        wait(10.0, || {
            unsafe { self.view.title() }.is_some_and(|t| t.to_string() == title)
        })
    }
}

/// What `ask` is told.
fn answered<T: Send + 'static>(ask: impl FnOnce(Arc<mac::Pending<T>>)) -> Result<T, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    ask(Arc::new(Mutex::new(Some(Box::new(move |r| {
        let _ = tx.send(r);
    })))));
    let mut got = Err("no answer".into());
    wait(10.0, || rx.try_recv().map(|r| got = r).is_ok());
    got
}

/// May an agent read the owner's tab now? (`Ctx::guard`)
fn owners() -> mac::UrlGuard {
    Arc::new(|url| policy::live_url_ok(url, false))
}

/// The blue pixels of a PNG, outside `but` (x, y, width, height) and in it.
fn blue(png: &[u8], but: (usize, usize, usize, usize)) -> (usize, usize) {
    unsafe {
        let data: Retained<AnyObject> = msg_send![
            class!(NSData),
            dataWithBytes: png.as_ptr().cast::<std::ffi::c_void>(),
            length: png.len()
        ];
        let rep: Retained<AnyObject> =
            msg_send![class!(NSBitmapImageRep), imageRepWithData: &*data];
        let (w, h): (isize, isize) = (msg_send![&*rep, pixelsWide], msg_send![&*rep, pixelsHigh]);
        let row: isize = msg_send![&*rep, bytesPerRow];
        let bits: isize = msg_send![&*rep, bitsPerPixel];
        let px: *const u8 = msg_send![&*rep, bitmapData];
        let (mut out, mut inside) = (0, 0);
        for (y, x) in (0..h).flat_map(|y| (0..w).map(move |x| (y, x))) {
            let at = px.offset(y * row + x * bits / 8);
            if *at.add(2) > *at && *at.add(2) > 140 {
                let (x, y) = (x as usize, y as usize);
                let there =
                    (but.0..but.0 + but.2).contains(&x) && (but.1..but.1 + but.3).contains(&y);
                *(if there { &mut inside } else { &mut out }) += 1;
            }
        }
        (out, inside)
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Reply {
    Silent,
    Said(Option<String>),
}

fn yes() -> Reply {
    Reply::Said(Some("true".into()))
}

fn build(mtm: MainThreadMarker) -> Probe {
    let seen = Seen::default();
    let port = serve(seen.clone());
    let nav: Retained<Navigation> = unsafe { msg_send![Navigation::alloc(mtm), init] };
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(900.0, 600.0));
    unsafe {
        // As in the app: before a view gets the delegate.
        assert!(native::guard_navigations(Navigation::class()));
        native_privacy::install_nav_methods(Navigation::class() as *const AnyClass as *mut AnyClass);
        crate::external_links::install(Windows::class() as *const AnyClass as *mut AnyClass);
        native::guard_responses(Navigation::class());
        native::install_download_hooks(Navigation::class() as *const AnyClass as *mut AnyClass);
        let config = WKWebViewConfiguration::new(mtm);
        let store: Retained<AnyObject> =
            msg_send![class!(WKWebsiteDataStore), nonPersistentDataStore];
        let _: () = msg_send![&*config, setWebsiteDataStore: &*store];
        let pages: Retained<Pages> = msg_send![Pages::alloc(mtm), init];
        let _: () =
            msg_send![&*config, setURLSchemeHandler: &*pages, forURLScheme: ns_string!("tauri")];
        let view = WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &config);
        let _: () = msg_send![&*view, setNavigationDelegate: &*nav];
        let window: Retained<AnyObject> = msg_send![
            msg_send![window_class(), alloc],
            initWithContentRect: frame,
            styleMask: 0usize,
            backing: 2usize,
            defer: true
        ];
        let _: () = msg_send![&*window, setReleasedWhenClosed: false];
        let content: Retained<AnyObject> = msg_send![&*window, contentView];
        let _: () = msg_send![&*content, addSubview: &*view];
        let _: bool = msg_send![&*window, makeFirstResponder: &*view];
        native::name_view(&view, "tab-1".into());
        Probe {
            view,
            window,
            config,
            nav,
            port,
            seen,
            failed: Vec::new(),
        }
    }
}

static BANK: AtomicBool = AtomicBool::new(false);

/// HTTPS-first knows the server's `localhost` as a bank on the web (nothing
/// on this Mac is ever upgraded) while its own checks run.
fn as_bank(url: &str) -> String {
    let bank = BANK.load(Ordering::SeqCst);
    let Some(rest) = url.split_once("://localhost:").filter(|_| bank) else {
        return url.to_string();
    };
    let path = rest.1.find('/').map_or("/", |i| &rest.1[i..]);
    format!("{}://bank.example{path}", rest.0)
}

/// The hooks of `https_first::init`, for a bank whose port 443 somebody on
/// the network keeps shut.
fn https_first_hooks(port: u16) {
    use crate::https_first::{decide_for_probe, failed_for_probe, interstitial_html, Decision};
    // (WebKit refuses ports like 1 by itself: another error.)
    let shut = TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr());
    let shut = shut.expect("a free port").port();
    let here = move |bank: &str| bank.replace("//bank.example", &format!("//localhost:{port}"));
    let show = move |label: &str, http: String, reason, private| {
        let page = interstitial_html(&here(&http), reason, private);
        LATER.with(|l| l.borrow_mut().push((label.into(), here(&http), Some(page))));
    };
    native_privacy::set_https_hooks(native_privacy::HttpsHooks {
        policy: Box::new(move |label, nav| {
            let mut nav = nav.clone();
            nav.url = as_bank(&nav.url);
            let got = decide_for_probe(label, &nav);
            if nav.url.contains("//bank.example") {
                ASKED.with(|a| a.borrow_mut().push(format!("{label} {nav:?} -> {got:?}")));
            }
            match got {
                Decision::Allow => return false,
                Decision::Upgrade(https) => {
                    let url = https.replace("//bank.example", &format!("//localhost:{shut}"));
                    LATER.with(|l| l.borrow_mut().push((label.into(), url, None)));
                }
                Decision::Interstitial(http, why) => show(label, http, why, nav.private),
            }
            true
        }),
        failed: Box::new(move |label, failing, domain, code, private| {
            let failing = failing.map(as_bank);
            let offer = failed_for_probe(label, failing.as_deref(), domain, code);
            offer.is_some_and(|(http, why)| {
                show(label, http, why, private);
                true
            })
        }),
    });
}

/// Like `wait`, doing what the HTTPS-first hooks put off.
fn wait_https(p: &Probe, secs: f64, mut done: impl FnMut() -> bool) -> bool {
    wait(secs, || {
        for (label, url, page) in LATER.with(|l| std::mem::take(&mut *l.borrow_mut())) {
            let popup = POPUP.with(|v| v.borrow().clone());
            let Some(view) = popup
                .filter(|_| label == "popup-0")
                .or(Some(p.view.clone()))
            else {
                continue;
            };
            let page = page
                .as_deref()
                .map(|html| (crate::https_first::OWN_PAGE, html));
            native_privacy::load_in(&view, &label, &url, page, 10.0);
        }
        done()
    })
}

fn title_of(view: &WKWebView) -> String {
    unsafe { view.title() }
        .map(|t| t.to_string())
        .unwrap_or_default()
}

/// Plain http only when the owner says so on HTTPS-first's own page.
fn https_first(p: &mut Probe) {
    let mtm = MainThreadMarker::new().expect("the main thread");
    let ui: Retained<Windows> = unsafe { msg_send![Windows::alloc(mtm), init] };
    let _: () = unsafe { msg_send![&*p.view, setUIDelegate: &*ui] };
    https_first_hooks(p.port);
    BANK.store(true, Ordering::SeqCst);
    let asking = |t: &str| t.contains("not secure");
    let bank_seen = |p: &Probe| {
        let seen = p.seen.lock().unwrap();
        seen.iter().any(|s| s.contains(" /bank"))
    };
    let log = |what: &str| {
        for a in ASKED.with(|a| std::mem::take(&mut *a.borrow_mut())) {
            eprintln!("     {what}: {a}");
        }
    };

    // Its opener sends the pop-up there again, with a link.
    for how in ["", "?sandbox", "?once"] {
        crate::https_first::forget("popup-0");
        crate::https_first::forget("tab-1");
        p.load(&p.url("127.0.0.1", &format!("/opener{how}")));
        p.click(50.0, 50.0);
        let popup = || POPUP.with(|v| v.borrow().clone());
        let ok = wait_https(p, 5.0, || popup().is_some_and(|v| asking(&title_of(&v))));
        if how != "?once" {
            p.check(
                &format!("https first: a pop-up asks {how}"),
                ok && !bank_seen(p),
            );
            p.click(50.0, 50.0);
        }
        wait_https(p, 2.0, || bank_seen(p));
        log(how);
        p.check(
            &format!("https first: a page can't press Continue in its pop-up {how}"),
            !bank_seen(p),
        );
        POPUP.with(|v| *v.borrow_mut() = None);
    }

    // The page before it, at the moment it comes.
    crate::https_first::forget("tab-1");
    p.load(&p.url("127.0.0.1", "/racer"));
    p.click(50.0, 50.0);
    wait_https(p, 4.0, || bank_seen(p));
    log("race");
    p.check("https first: nor from the page before", !bank_seen(p));

    // A second click, meant for the page before.
    crate::https_first::forget("tab-1");
    p.load(&p.url("127.0.0.1", "/double"));
    p.click(300.0, 390.0);
    let view = p.view.clone();
    let ok = wait_https(p, 5.0, || asking(&title_of(&view)));
    p.check("https first: a tab asks", ok && !bank_seen(p));
    let bank = p.url("localhost", "/bank");
    let ok = native::addresses(&p.view) == (bank.clone(), bank);
    p.check("https first: under the site's address", ok);
    let origin =
        p.eval("origin + ' ' + location.href + ' ' + document.baseURI + ' ' + document.URL");
    eprintln!("     its page: {:?} {origin}", native::addresses(&p.view));
    p.check(
        "https first: but not as a page of the site",
        !origin.contains("localhost"),
    );
    let at = p.eval(
        "(() => { const r = document.getElementById('continue').getBoundingClientRect();\
         return (r.x + r.width / 2) + ' ' + (r.y + r.height / 2) })()",
    );
    let at: Vec<f64> = at.split(' ').filter_map(|n| n.parse().ok()).collect();
    if let [x, y] = at[..] {
        p.click(x, y);
        wait_https(p, 0.5, || bank_seen(p));
        log("double");
        p.check(
            "https first: Continue isn't for a hasty click",
            !bank_seen(p),
        );
        wait_https(p, 1.0, || false);
        if !bank_seen(p) {
            p.click(x, y);
        }
        let ok = wait_https(p, 5.0, || bank_seen(p));
        log("continue");
        p.check("https first: Continue continues", ok);
        let ok = wait_https(p, 5.0, || title_of(&view) == "page");
        p.check("https first: to the site", ok);
    } else {
        p.check("https first: Continue is there", false);
    }
    crate::https_first::forget("tab-1");
    BANK.store(false, Ordering::SeqCst);
    unsafe {
        let none: *mut AnyObject = std::ptr::null_mut();
        let _: () = msg_send![&*p.view, setUIDelegate: none];
    }
}

// ---- the checks ----------------------------------------------------------------------

/// A rule list blocking `path`.
fn rules(name: &str, path: &str, dir: &std::path::Path) -> Option<Retained<WKContentRuleList>> {
    let json = format!(r#"[{{"trigger":{{"url-filter":"{path}"}},"action":{{"type":"block"}}}}]"#);
    compiled(name, &json, dir)
}

/// A rule list, compiled in a folder of the test's own.
fn compiled(name: &str, json: &str, dir: &std::path::Path) -> Option<Retained<WKContentRuleList>> {
    let out: Rc<RefCell<Option<Option<Retained<WKContentRuleList>>>>> = Rc::default();
    let set = out.clone();
    let done = RcBlock::new(move |list: *mut WKContentRuleList, _e: *mut NSError| {
        *set.borrow_mut() = Some(unsafe { Retained::retain(list) });
    });
    unsafe {
        let url: Retained<NSURL> = msg_send![
            class!(NSURL),
            fileURLWithPath: &*NSString::from_str(&dir.to_string_lossy())
        ];
        let store: Retained<WKContentRuleListStore> =
            msg_send![class!(WKContentRuleListStore), storeWithURL: &*url];
        store.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(
            Some(&NSString::from_str(name)),
            Some(&NSString::from_str(json)),
            Some(&done),
        );
    }
    wait(20.0, || out.borrow().is_some());
    let got = out.borrow_mut().take();
    got.flatten()
}

fn blocking(p: &mut Probe, dir: &std::path::Path) {
    let (Some(ads), Some(bad)) = (
        rules("ads", "/ad\\\\.js", dir),
        rules("bad", "/bad\\\\.js", dir),
    ) else {
        p.check("blocking: rule lists compile", false);
        return;
    };
    unsafe {
        let config: Retained<AnyObject> = msg_send![&*p.view, configuration];
        let ucc: Retained<AnyObject> = msg_send![&*config, userContentController];
        let _: () = msg_send![&*ucc, addContentRuleList: &*ads];
        let _: () = msg_send![&*ucc, addContentRuleList: &*bad];
    }
    native::set_rules_for_probe(vec![
        ("ads".into(), ads),
        (crate::blocklist::CATEGORY_SECURITY.into(), bad),
    ]);
    native_privacy::set_blocking_lookup(Box::new(|host, private| {
        assert!(private, "the probe's data store is a temporary one");
        host != "localhost"
    }));
    for (host, want) in [
        ("127.0.0.1", "/ok.js "),
        ("localhost", "/ad.js /ok.js "),
        ("127.0.0.1", "/ok.js "),
    ] {
        let ok = p.load(&p.url(host, "/ads")) && p.eval("window.got") == want;
        p.check(&format!("blocking: {host} loads “{}”", want.trim()), ok);
    }
    // What a filter list hides: on every site, but not on a page it names;
    // on one site, there too.
    let list = "##.fx-box\n127.0.0.1##.fx-own\n@@||127.0.0.1^*page?bare$generichide\n";
    let mut converter = crate::blocklist::convert::Converter::new();
    let _ = converter.add("ads", false, list.as_bytes());
    let mut json = Vec::new();
    if let Ok(rules) = converter.finish("", Vec::new()) {
        let _ = rules.write_chunk(0, &mut json);
    }
    let Some(hides) = compiled("hides", &String::from_utf8_lossy(&json), dir) else {
        p.check("blocking: hiding rules compile", false);
        return;
    };
    let ucc: Retained<AnyObject> = unsafe {
        let config: Retained<AnyObject> = msg_send![&*p.view, configuration];
        msg_send![&*config, userContentController]
    };
    let _: () = unsafe { msg_send![&*ucc, addContentRuleList: &*hides] };
    let shown = "['fx-box', 'fx-own'].map(c => { const d = document.createElement('div'); \
                 d.className = c; document.body.append(d); return getComputedStyle(d).display; }) + ''";
    for (path, want) in [("/page", "none,none"), ("/page?bare", "block,none")] {
        let ok = p.load(&p.url("127.0.0.1", path)) && p.eval(shown) == want;
        p.check(&format!("blocking: boxes on {path}: {want}"), ok);
    }
    let _: () = unsafe { msg_send![&*ucc, removeContentRuleList: &*hides] };
}

fn prompts(p: &mut Probe) {
    let waiting = || http_auth::waiting_for_probe();
    // Cancel: the site's own page, and not asked again by the same page.
    p.go(&p.url("127.0.0.1", "/basic"));
    let asked = wait(10.0, || !waiting().is_empty());
    p.check("login prompt: a 401 asks", asked);
    let Some((id, space, failed, ..)) = waiting().pop() else {
        return;
    };
    p.check(
        "login prompt: knows who asks",
        space.host == "127.0.0.1" && space.realm == "The Router" && space.plain && !failed,
    );
    p.check(
        "login prompt: tab is involved",
        http_auth::involved("tab-1"),
    );
    http_auth::answer(id, None);
    let ok = p.titled("refused") && waiting().is_empty();
    p.check("login prompt: Cancel shows the site's page", ok);
    let status = p.eval("fetch('/basic2').then(r => window.st = r.status); 0");
    let ok = status == "0" && wait(5.0, || p.eval("window.st") == "401") && waiting().is_empty();
    p.check("login prompt: not asked again on the same page", ok);

    // A wrong login is asked again, a right one gets in and is kept.
    p.go(&p.url("127.0.0.1", "/basic"));
    let ok = wait(10.0, || !waiting().is_empty());
    p.check("login prompt: the next page asks again", ok);
    let Some((id, ..)) = waiting().pop() else {
        return;
    };
    http_auth::answer(id, Some(("me".into(), Secret::new("wrong"), true)));
    let ok = wait(10.0, || waiting().first().is_some_and(|q| q.0 != id && q.2));
    p.check("login prompt: a wrong login asks again and says so", ok);
    let Some((id, .., keep)) = waiting().pop() else {
        return;
    };
    p.check(
        "login prompt: a wrong login isn't saved, “Save” stays ticked",
        keep && http_auth::tried_for_probe() == Default::default(),
    );
    http_auth::answer(id, Some(("me".into(), Secret::new("secret"), keep)));
    p.check("login prompt: the right one gets in", p.titled("welcome"));
    let (tried, saved) = http_auth::tried_for_probe();
    p.check(
        "login prompt: saved once it was taken",
        tried.is_empty() && saved == ["me"],
    );
    let ok = p.load(&p.url("127.0.0.1", "/basic?again")) && p.titled("welcome");
    p.check(
        "login prompt: kept for the session",
        ok && waiting().is_empty(),
    );

    // Its sheet's button: not for a Return that was meant for the page.
    unsafe {
        let button: Retained<AnyObject> = msg_send![class!(NSButton), new];
        let on = || -> bool { msg_send![&*button, isEnabled] };
        // (Behind an alert of the page's at first.)
        let there = Rc::new(std::cell::Cell::new(false));
        let seen = there.clone();
        http_auth::not_at_once(button.clone(), move || Some(seen.get()));
        let off = !on();
        pause(0.8);
        let off = off && !on();
        there.set(true);
        pause(0.3);
        let off = off && !on();
        let ok = off && wait(1.0, on);
        p.check("login prompt: Sign In waits a moment, then works", ok);
    }

    // A temporary store of its own (a private tab) knows nothing of it.
    let mtm = MainThreadMarker::new().expect("the main thread");
    let other = unsafe {
        let config = WKWebViewConfiguration::new(mtm);
        let store: Retained<AnyObject> =
            msg_send![class!(WKWebsiteDataStore), nonPersistentDataStore];
        let _: () = msg_send![&*config, setWebsiteDataStore: &*store];
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(500.0, 400.0));
        let view = WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &config);
        let _: () = msg_send![&*view, setNavigationDelegate: &*p.nav];
        native::name_view(&view, "tab-2".into());
        p.seen.lock().unwrap().clear();
        let url = NSURL::URLWithString(&NSString::from_str(&p.url("127.0.0.1", "/basic?other")));
        let _ = view.loadRequest(&NSURLRequest::requestWithURL(&url.expect("url")));
        let ok = wait(10.0, || !waiting().is_empty());
        let sent = p
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.contains("?other Basic"));
        p.check(
            "login prompt: another data store asks for itself",
            ok && !sent,
        );
        if let Some((id, ..)) = waiting().pop() {
            http_auth::answer(id, Some(("me".into(), Secret::new("secret"), false)));
        }
        let ok = wait(10.0, || title_of(&view) == "welcome");
        p.check("login prompt: and takes one of its own", ok);
        view
    };

    // Clearing the site data ends it, for that store only; clearing just the
    // cache doesn't.
    let store: Retained<AnyObject> = unsafe { msg_send![&*p.config, websiteDataStore] };
    let cleared = |how: &str| {
        let gone = Rc::new(std::cell::Cell::new(false));
        let set = gone.clone();
        let done: Box<dyn FnOnce()> = Box::new(move || set.set(true));
        match how {
            "logins" => native_privacy::clear_logins(&store, done),
            _ => native_privacy::clear_store(&store, how == "site data", true, done),
        }
        wait(10.0, || gone.get())
    };
    for (how, want) in [("cache", false), ("site data", true), ("logins", true)] {
        let ok = cleared(how);
        p.go(&p.url("127.0.0.1", "/basic?cleared"));
        wait(10.0, || !waiting().is_empty() || p.finished());
        let asks = waiting().pop();
        p.check(
            &format!("login prompt: clearing the {how}: asks again {want}"),
            ok && asks.is_some() == want,
        );
        if let Some((id, ..)) = asks {
            http_auth::answer(id, Some(("me".into(), Secret::new("secret"), false)));
        }
        p.titled("welcome");
    }
    // (The other store's, given above.)
    let url = NSURL::URLWithString(&NSString::from_str(&p.url("127.0.0.1", "/basic?still")));
    let _ = unsafe { other.loadRequest(&NSURLRequest::requestWithURL(&url.expect("url"))) };
    let ok = wait(10.0, || {
        let seen = p.seen.lock().unwrap();
        seen.iter().any(|s| s.contains("?still Basic"))
    });
    p.check(
        "login prompt: another store's login stays",
        ok && waiting().is_empty(),
    );
    http_auth::left("tab-2", true);

    // Where a redirect leads isn't where the owner went.
    p.go(&p.url("localhost", "/to-basic"));
    let ok = wait(10.0, || !waiting().is_empty());
    let asked = waiting().pop().map(|q| (q.1.host, q.3));
    eprintln!("     redirect: {asked:?}");
    let ok = ok && asked == Some(("127.0.0.1".into(), "localhost".into()));
    p.check("login prompt: a redirect's is told from the page's", ok);
    p.load(&p.url("127.0.0.1", "/page"));

    // Pictures and scripts of other sites don't get to ask.
    p.load(&p.url("127.0.0.1", "/pictures"));
    pause(1.0);
    let seen = p.seen.lock().unwrap().clone();
    eprintln!("     pictures: {:?} {seen:?}", waiting());
    p.check(
        "login prompt: not for another site's picture or script",
        waiting().is_empty(),
    );

    // Leaving the page answers its question.
    p.go(&p.url("localhost", "/basic"));
    wait(10.0, || !waiting().is_empty());
    let ok = waiting().len() == 1 && p.load(&p.url("localhost", "/page")) && waiting().is_empty();
    p.check("login prompt: leaving withdraws the question", ok);

    // "Save" for a login nobody answered: not saved.
    let saves = || http_auth::tried_for_probe().1.len();
    let before = saves();
    p.go(&p.url("localhost", "/basic-slow"));
    wait(10.0, || !waiting().is_empty());
    if let Some((id, ..)) = waiting().pop() {
        http_auth::answer(id, Some(("typo".into(), Secret::new("typo"), true)));
    }
    let ok = http_auth::tried_for_probe().0 == ["typo"];
    pause(0.2);
    p.load(&p.url("localhost", "/page"));
    let ok = ok && http_auth::tried_for_probe().0.is_empty() && saves() == before;
    p.check("login prompt: not saved when the owner left first", ok);
    // A script's: saved when it hasn't been refused for a while.
    p.eval("fetch('/basic2'); 0");
    wait(10.0, || !waiting().is_empty());
    if let Some((id, ..)) = waiting().pop() {
        http_auth::answer(id, Some(("me".into(), Secret::new("secret"), true)));
    }
    pause(0.3);
    let ok = saves() == before && http_auth::tried_for_probe().0 == ["me"];
    http_auth::hurry_for_probe();
    p.check(
        "login prompt: a script's is saved later",
        ok && saves() == before + 1,
    );
    // Asked in a frame, while the page pretends to go there.
    p.go(&p.url("127.0.0.1", "/framed"));
    wait(4.0, || !waiting().is_empty());
    let asked = waiting().pop().map(|q| (q.1.host, q.3));
    if asked.is_some()
        || !p
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.contains("?frame Basic"))
    {
        p.check(
            "login prompt: a frame's is told from the page's",
            asked == Some(("localhost".into(), "127.0.0.1".into())),
        );
    }

    p.load(&p.url("127.0.0.1", "/page"));

    // Cancelled, a page that reloads itself doesn't get to ask for ever.
    p.go(&p.url("127.0.0.1", "/pushy"));
    wait(10.0, || !waiting().is_empty());
    let Some((id, ..)) = waiting().pop() else {
        p.check("login prompt: the pushy page asks", false);
        return;
    };
    http_auth::answer(id, None);
    let tries = |p: &Probe| {
        let seen = p.seen.lock().unwrap();
        seen.iter().filter(|s| s.contains(" /pushy ")).count()
    };
    let ok = wait(10.0, || tries(p) >= 4) && waiting().is_empty();
    p.check("login prompt: a page can't nag by reloading itself", ok);
    p.reload();
    let ok = wait(10.0, || !waiting().is_empty());
    p.check("login prompt: the owner's Reload asks again", ok);
    p.load(&p.url("127.0.0.1", "/page"));
}

/// What the address bar is told while pages come and go.
fn addresses(p: &mut Probe) {
    let states: Arc<Mutex<Vec<native::NavState>>> = Arc::default();
    let set = states.clone();
    native::observe_view(
        "tab-1".into(),
        p.view.clone(),
        Box::new(move |nav| set.lock().unwrap().push(nav)),
    );
    let now = || states.lock().unwrap().last().cloned().unwrap_or_default();
    let (links, slow) = (p.url("127.0.0.1", "/links"), p.url("127.0.0.1", "/slow"));
    p.load(&links);
    p.check(
        "address: the page's",
        now().url == links && now().page == links,
    );
    // A click: until the page is there, the old one keeps its address.
    p.click(100.0, 100.0);
    pause(0.1);
    let webkits = native::addresses(&p.view).0;
    p.check(
        "address: a link's isn't shown before its page",
        webkits == slow && now().url == links && native::owner_started("tab-1"),
    );
    states.lock().unwrap().clear();
    let ok = p.titled("slow") && now().url == slow;
    p.check("address: then it is", ok);
    let moves: Vec<_> = states
        .lock()
        .unwrap()
        .iter()
        .filter_map(|n| Some((n.page_before.clone()?, n.page.clone())))
        .collect();
    p.check(
        "address: the page changed once",
        moves == [(links.clone(), slow.clone())],
    );
    // A script's.
    let restless = p.url("127.0.0.1", "/restless");
    p.load(&restless);
    wait(3.0, || native::addresses(&p.view).0.ends_with("?js"));
    pause(0.1);
    p.check(
        "address: a script's isn't shown before its page",
        native::addresses(&p.view).0.ends_with("?js")
            && now().url == restless
            && !native::owner_started("tab-1"),
    );
    // The owner's: right away.
    let typed = format!("{slow}?typed");
    p.go(&typed);
    pause(0.2);
    p.check(
        "address: a typed one shows at once",
        now().url == typed && now().page == restless && native::owner_started("tab-1"),
    );
    p.titled("slow");
    p.eval("history.pushState(0, '', '/elsewhere'); 0");
    pause(0.1);
    let ok = now().url.ends_with("/elsewhere") && now().page == now().url;
    p.check("address: a web app's own", ok);
    // Foxlite's own error page stands for the address that failed, whoever
    // was going there.
    for (who, page) in [("the owner", "/page"), ("a page", "/astray")] {
        p.load(&p.url("127.0.0.1", page));
        let gone = "http://127.0.0.1:1/";
        if page == "/page" {
            p.go(gone);
        }
        pause(0.5);
        native::repeat_start("tab-1", gone);
        let html = NSString::from_str("<title>failed</title>no answer");
        let url = NSURL::URLWithString(&NSString::from_str(gone)).expect("url");
        unsafe {
            let _: () = msg_send![
                &*p.view,
                _loadAlternateHTMLString: &*html,
                baseURL: &*url,
                forUnreachableURL: &*url
            ];
        }
        let ok = p.titled("failed");
        pause(0.2);
        let ok = ok && now().url == gone;
        if !ok {
            eprintln!("     {:?} {:?}", now().url, native::addresses(&p.view));
        }
        p.check(&format!("address: an error page's ({who} went)"), ok);
    }
    // A link that leads to no page.
    let to_nothing = p.url("127.0.0.1", "/to-nothing");
    p.load(&to_nothing);
    p.click(100.0, 100.0);
    pause(0.4);
    p.check("address: a link to nothing", now().url == to_nothing);

    // One click in an ad's frame, and the ad has the tab: under its own
    // address (`tabs::show_made_up`).
    p.load(&p.url("127.0.0.1", "/with-ad"));
    pause(0.3);
    p.click(100.0, 100.0);
    let ok = p.titled("fake");
    pause(0.1);
    let shown = now().url;
    let ok = ok && shown.starts_with("blob:http://localhost:");
    p.check("address: a page an ad made up is told of", ok);
    p.check(
        "address: and isn't taken for a web page",
        crate::url_util::made_up(&shown),
    );
    // What ↵ on its address does (`tabs::reload_made_up`).
    p.load(&p.url("127.0.0.1", "/page"));
    p.eval(
        "location = URL.createObjectURL(new Blob(\
         ['<title>made</title><script>n = 1</script>'], {type: 'text/html'})); 0",
    );
    let ok = p.titled("made");
    p.eval("n = 2; 0");
    let made = now().url;
    unsafe { p.view.reload() };
    let ok = ok && wait(5.0, || p.eval("window.n") == "1") && now().url == made;
    p.check("address: a made-up page loads again on Reload", ok);
    // Dressing up as a bank that takes its time.
    let bank = p.url("localhost", "/hang");
    let pending = |p: &Probe| wait(4.0, || native::addresses(&p.view).0 == bank);
    let blames = |p: &Probe| {
        pause(0.3); // (what the handler is told next counts, too)
        native::addresses(&p.view).0 == bank && !now().url.contains("localhost")
    };
    p.go(&p.url("127.0.0.1", "/blob"));
    let ok = pending(p) && p.titled("fake") && blames(p);
    p.check("address: not the bank's over a page made by a script", ok);
    // (With a gesture, as after a click: WebKit's Back skips other entries.)
    p.load(&p.url("127.0.0.1", "/page"));
    p.eval("history.pushState(0, '', '/page?2'); 0");
    p.eval(&format!("location = '{bank}'; 0"));
    let ok = pending(p);
    native::go_back_in(&p.view, "tab-1");
    pause(0.3);
    let (shown, urls) = (now().url, native::addresses(&p.view));
    let ok = ok && !shown.contains("localhost") && urls.1.ends_with("/page");
    p.check("address: nor after Back within the page", ok);
    TURNED.store(false, Ordering::SeqCst);
    p.load(&p.url("127.0.0.1", "/turn"));
    p.reload();
    let ok = pending(p) && blames(p);
    p.check("address: nor when Reload is sent there", ok);
    TURNED.store(false, Ordering::SeqCst);
    let turn = p.url("127.0.0.1", "/turn-self");
    p.load(&turn);
    native::owner_goes("tab-1", &turn); // (one that never happened)
    let ok = pending(p) && blames(p);
    p.check("address: nor when the page reloads itself", ok);
    let ok = p.titled("bank") && now().url == bank;
    p.check("address: but once it is there", ok);
    // Redirected: what was typed, until the page is there.
    let moved = p.url("127.0.0.1", "/moved");
    p.go(&moved);
    wait(3.0, || native::addresses(&p.view).0.ends_with("?moved"));
    let typed = now().url == moved;
    let ok = p.titled("slow") && now().url == p.url("localhost", "/slow?moved");
    p.check("address: a redirect's shows with its page", typed && ok);
    native::forget("tab-1");
    native::name_view(&p.view, "tab-1".into());
}

/// A server of its own that can go: its page, and what ends it.
fn passing(at: &str) -> (String, impl FnOnce()) {
    let listener = TcpListener::bind(at).expect("a port");
    let at = listener.local_addr().expect("address");
    let gone = Arc::new(AtomicBool::new(false));
    let over = gone.clone();
    let serving = std::thread::spawn(move || {
        let mut open: Vec<TcpStream> = Vec::new();
        for s in listener.incoming().flatten() {
            if over.load(Ordering::SeqCst) {
                break;
            }
            open.extend(s.try_clone());
            std::thread::spawn(move || answer(s, &Seen::default()));
        }
        // (WebKit may have one ready for the next request.)
        for s in open {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    });
    let end = move || {
        gone.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(at);
        let _ = serving.join();
    };
    (format!("http://{at}/passing"), end)
}

/// The addresses in the back list, then the one on screen, then those ahead.
fn list_of(view: &WKWebView) -> Vec<String> {
    let url = |i: &AnyObject| -> String {
        let u: Option<Retained<NSURL>> = unsafe { msg_send![i, URL] };
        let u = u.and_then(|u| u.absoluteString());
        u.map(|u| u.to_string()).unwrap_or_default()
    };
    let all = |list: &AnyObject| -> Vec<String> {
        let n: usize = unsafe { msg_send![list, count] };
        (0..n)
            .map(|i| -> Retained<AnyObject> { unsafe { msg_send![list, objectAtIndex: i] } })
            .map(|i| url(&i))
            .collect()
    };
    unsafe {
        let list: Retained<AnyObject> = msg_send![view, backForwardList];
        let back: Retained<AnyObject> = msg_send![&*list, backList];
        let current: Option<Retained<AnyObject>> = msg_send![&*list, currentItem];
        let ahead: Retained<AnyObject> = msg_send![&*list, forwardList];
        let mut urls = all(&back);
        urls.extend(current.map(|i| url(&i)));
        urls.extend(all(&ahead));
        urls
    }
}

/// The page about an address that can't be opened (`error_page`).
fn errors(p: &mut Probe) {
    use crate::error_page;
    native_privacy::set_https_hooks(native_privacy::HttpsHooks {
        policy: Box::new(|_, _| false),
        failed: Box::new(|_, _, _, _, _| false),
    });
    error_page::on_again(Box::new(|_| {
        AGAIN.fetch_add(1, Ordering::SeqCst);
    }));
    let states: Arc<Mutex<Vec<native::NavState>>> = Arc::default();
    let set = states.clone();
    native::observe_view(
        "tab-1".into(),
        p.view.clone(),
        Box::new(move |nav| set.lock().unwrap().push(nav)),
    );
    let now = || states.lock().unwrap().last().cloned().unwrap_or_default();
    // Until nothing loads any more; Try Again is Reload, as in the app.
    let settled = |p: &Probe| {
        pause(0.3);
        if AGAIN.swap(0, Ordering::SeqCst) > 0 {
            p.reload();
            pause(0.3);
        }
        wait(8.0, || !now().loading);
        pause(0.1);
        (title_of(&p.view), now().failed)
    };
    let press = |p: &Probe| p.eval("document.getElementById('again').click()");
    let refused = ("Can’t connect to the site".to_string(), true);
    let base = list_of(&p.view).len();
    let start = p.url("127.0.0.1", "/page");
    p.load(&start);

    // The spinner: there before the site answers, gone with whatever ends it.
    let hang = p.url("127.0.0.1", "/hang");
    p.go(&hang);
    let ok = wait(0.5, || now().loading && now().url == hang);
    p.check("loading: at once, before the site answers", ok);
    pause(0.2); // (in its first few milliseconds, WebKit drops a load and says nothing)
    unsafe { p.view.stopLoading() };
    let ok = wait(0.5, || !now().loading) && now().page == start && !now().failed;
    p.check("loading: Stop ends it, on the page before", ok);
    for (what, path) in [("an empty answer", "/nothing"), ("a download", "/file")] {
        p.go(&p.url("127.0.0.1", path));
        let begun = wait(0.5, || now().loading);
        let ok = wait(2.0, || !now().loading) && now().page == start && !now().failed;
        p.check(&format!("loading: {what} ends it"), begun && ok);
    }

    // A typed address where nobody answers.
    let (news, shut) = passing("127.0.0.1:0");
    let at = news.split('/').nth(2).unwrap_or_default().to_string();
    let news = news.replace("/passing", "/news");
    p.load(&news);
    let first = title_of(&p.view);
    p.load(&start);
    shut();
    pause(1.2); // (`/news` is stale now)
    let list = |p: &Probe| list_of(&p.view).split_off(base);
    let before = list(p);
    states.lock().unwrap().clear();
    p.go(&news);
    p.check("error page: comes", settled(p) == refused);
    p.check(
        "error page: stands under the address that failed",
        now().url == news && now().page == news && !now().loading,
    );
    // (Told of in the same turn of the run loop, the page before never shows.)
    let shown: Vec<String> = states
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.url.clone())
        .collect();
    let typed = shown.iter().position(|u| *u == news).unwrap_or(shown.len());
    let back = shown[typed..].iter().rposition(|u| *u != news);
    let flash = states.lock().unwrap()[typed..]
        .iter()
        .any(|s| s.url != news && s.loading);
    p.check(
        "error page: the address stays meanwhile",
        back.is_some() && !flash,
    );
    let who = p.eval("origin + ' ' + document.URL + ' ' + !!window.opener");
    p.check(
        "error page: of neither the site's nor Foxlite's origin",
        who == format!("null {} false", error_page::PAGE),
    );
    let with_it = [before.clone(), vec![news.clone()]].concat();
    p.check("error page: one entry in the list", list(p) == with_it);

    if std::env::var_os("FOXLITE_PROBE_SHOTS").is_some() {
        for look in ["NSAppearanceNameAqua", "NSAppearanceNameDarkAqua"] {
            unsafe {
                let name = NSString::from_str(look);
                let to: Retained<AnyObject> =
                    msg_send![class!(NSAppearance), appearanceNamed: &*name];
                let _: () = msg_send![&*p.view, setAppearance: &*to];
            }
            pause(0.3);
            snapshot(p, &format!("error-{look}"));
        }
        let none: *mut AnyObject = std::ptr::null_mut();
        let _: () = unsafe { msg_send![&*p.view, setAppearance: none] };
    }

    // In vain, as often as one likes; then the site is back.
    for _ in 0..2 {
        press(p);
        let ok = settled(p) == refused && list(p) == with_it;
        p.check("error page: Try Again tries, in vain", ok);
    }
    p.reload();
    let ok = settled(p) == refused && list(p) == with_it;
    p.check("error page: so does Reload", ok);
    let (_, shut) = passing(&at);
    press(p);
    let (title, failed) = settled(p);
    p.check(
        "error page: Try Again opens the site, and not an old copy",
        !failed && title.starts_with("news") && title != first && now().page == news,
    );
    p.check("error page: and is gone from the list", list(p) == with_it);

    // A page that was there: Reload fails, then Back to it does.
    shut();
    p.reload();
    let ok = settled(p) == refused && list(p) == with_it;
    p.check("error page: instead of a page whose Reload fails", ok);
    native::go_back_in(&p.view, "tab-1");
    let ok = wait(5.0, || {
        !now().failed && now().url == start && !now().loading
    });
    p.check("error page: Back leads to the page before", ok);
    let ahead: Vec<String> = (0..6).map(|i| format!("{start}?{i}")).collect();
    p.go(&news);
    settled(p);
    for url in &ahead {
        p.load(url); // (more pages than WebKit keeps alive)
    }
    let long = list(p);
    unsafe {
        let list: Retained<AnyObject> = msg_send![&*p.view, backForwardList];
        let item: Retained<AnyObject> = msg_send![&*list, itemAtIndex: -6isize];
        let _: *mut AnyObject = msg_send![&*p.view, goToBackForwardListItem: &*item];
    }
    let ok = settled(p) == refused && now().url == news && list(p) == long;
    p.check("error page: Back to a page that is gone keeps the list", ok);

    // Back online: WebKit tells the page.
    let tell = |p: &Probe| p.eval("dispatchEvent(new Event('online')); 0");
    tell(p);
    wait(1.5, || AGAIN.load(Ordering::SeqCst) > 0);
    let alone = AGAIN.swap(0, Ordering::SeqCst) == 0;
    p.load(&start);
    error_page::failed(&p.view, "tab-1", Some(&start), "NSURLErrorDomain", -1009);
    let ok = settled(p).0 == "You’re offline";
    tell(p);
    let ok = ok && wait(3.0, || AGAIN.load(Ordering::SeqCst) > 0);
    p.check(
        "error page: only the offline one tries by itself",
        ok && alone,
    );
    p.reload();
    settled(p);
    AGAIN.store(0, Ordering::SeqCst);

    // A web page has no use for our addresses.
    for js in [
        "location = 'foxlite-page://error/again'; 0",
        "document.body.append(Object.assign(document.createElement('iframe'), \
         { src: 'foxlite-page://error/again' })); 0",
        "location = 'foxlite-page://error/'; 0",
    ] {
        p.eval(js);
        pause(0.4);
        let ok = AGAIN.load(Ordering::SeqCst) == 0 && now().page == start && !now().failed;
        p.check("error page: isn't for web pages to use", ok);
    }

    // Its process dies: once it is loaded again, twice it isn't.
    let kill = |p: &Probe| {
        let pid: i32 = unsafe { msg_send![&*p.view, _webProcessIdentifier] };
        if pid > 1 {
            let kill = &mut std::process::Command::new("/bin/kill");
            let _ = kill.args(["-9", &pid.to_string()]).status();
        }
        pause(0.5);
        settled(p)
    };
    let list_before = list(p);
    let ok = kill(p) == ("page".to_string(), false);
    p.check("crash: the page is loaded again", ok);
    let (title, failed) = kill(p);
    p.check(
        "crash: a second one leads to the error page",
        failed && title == "This page keeps crashing" && now().url == start,
    );
    p.check("crash: in its place in the list", list(p) == list_before);
    press(p);
    let ok = settled(p) == ("page".to_string(), false) && list(p) == list_before;
    p.check("crash: Try Again loads it", ok);
    native::forget("tab-1");
    native::name_view(&p.view, "tab-1".into());
}

/// Review: one site's name over another's page.
fn spoofs(p: &mut Probe) {
    let states: Arc<Mutex<Vec<native::NavState>>> = Arc::default();
    let set = states.clone();
    native::observe_view(
        "tab-1".into(),
        p.view.clone(),
        Box::new(move |nav| set.lock().unwrap().push(nav)),
    );
    let now = || states.lock().unwrap().last().cloned().unwrap_or_default();
    let bank = p.url("localhost", "/hang");
    // What wry says with "finished" while the next load is on its way.
    for how in ["pic", "late-pic", "rewrite", "onload", "dcl", "show"] {
        p.load(&p.url("127.0.0.1", "/page"));
        TOLD.with(|t| t.borrow_mut().clear());
        p.go(&p.url("127.0.0.1", &format!("/early?{how}")));
        pause(1.3);
        let told = TOLD.with(|t| std::mem::take(&mut *t.borrow_mut()));
        eprintln!(
            "     {how}: {told:?}\n       now {:?}",
            native::addresses(&p.view)
        );
        let ok = told.iter().all(|(_, url, page)| url == page);
        p.check(
            &format!("spoof: events name the page on screen ({how})"),
            ok,
        );
        p.titled("bank");
    }
    // The owner types the bank's address; the page on screen doesn't let go.
    for (what, js) in [
        (
            "rewrites itself",
            "document.open(); document.write('<title>fake</title><input type=password>'); document.close()",
        ),
        (
            "rewrites itself and loads on",
            "document.open(); document.write('<title>fake</title><img src=/slow-pic?9><iframe src=/page></iframe>'); document.close()",
        ),
        ("stops the load", "window.stop()"),
        ("goes to a fragment", "location.hash = 'x'"),
        ("goes nowhere", "location = '/nothing'"),
    ] {
        p.load(&p.url("127.0.0.1", "/page"));
        p.go(&p.url("127.0.0.1", "/holding"));
        pause(0.5);
        p.eval(&format!("setTimeout(() => {{ {js} }}, 500); 0"));
        p.go(&bank);
        pause(0.9);
        if what.starts_with("rewrites") {
            // Why nothing here may use `Webview::url` (`native::page_url`).
            let (none, page) = (unsafe { p.view.URL() }.is_none(), native::addresses(&p.view).1);
            p.check(
                "spoof: WebKit has no address then, but the page has",
                none && page.ends_with("/holding"),
            );
        }
        pause(1.9); // (the bank takes 1.5 s)
        let (shown, page) = (now().url, native::addresses(&p.view).1);
        p.check(&format!("spoof: typed, but the page {what}"), page == shown);
    }
    let nameless = NAMELESS.with(|n| std::mem::take(&mut *n.borrow_mut()));
    if !nameless.is_empty() {
        eprintln!("     without an address: {nameless:?}");
    }
    p.check("spoof: no event without an address", nameless.is_empty());
    // "Open Link in Split View": the page chose where the other pane goes.
    let evil = p.url("127.0.0.1", "/page?evil");
    p.load(&evil);
    crate::split::goes_beside("tab-1", &bank);
    let url = NSURL::URLWithString(&NSString::from_str(&bank)).expect("url");
    let _ = unsafe { p.view.loadRequest(&NSURLRequest::requestWithURL(&url)) };
    pause(0.4);
    let (shown, urls) = (now().url, native::addresses(&p.view));
    eprintln!("     split: shown {shown} webkit {urls:?}");
    p.check(
        "spoof: a link in the other pane isn't there yet",
        shown == evil && urls.0 == bank,
    );
    p.titled("bank");
    p.check("spoof: then it is", now().url == bank);
    // What `showHostEnd` in chrome.js counts on.
    p.load(&p.url("127.0.0.1", "/page"));
    let at = p.eval(
        "const i = document.body.appendChild(document.createElement('input')); i.style.width = '134px';\
         i.value = 'https://accounts.bank.example.signin.session.verify.evil.example/'; i.scrollLeft = 120; i.scrollLeft",
    );
    p.check("spoof: an address field can show a host's end", at == "120");
    // A sandboxed frame's blob: page has no site.
    p.load(&p.url("127.0.0.1", "/sandbox"));
    pause(0.3);
    p.click(100.0, 100.0);
    let there = p.titled("fake");
    pause(0.1);
    let shown = now().url;
    eprintln!("     sandbox: there {there} shown {shown}");
    let bar = crate::webapp::scope::title_bar(&shown, "http://127.0.0.1/");
    p.check(
        "spoof: a web app's title bar tells of it",
        !there || bar.host.is_some(),
    );
    native::forget("tab-1");
    native::name_view(&p.view, "tab-1".into());
}

/// Whose doing a page is: only the owner's visits count for suggestions.
fn visits(p: &mut Probe) {
    let came = || CAME.with(|c| std::mem::take(&mut *c.borrow_mut()));
    let last = |p: &Probe, path: &str| {
        let there = |c: &Vec<(String, bool)>| c.last().is_some_and(|(at, _)| at.ends_with(path));
        let up = wait(4.0, || {
            CAME.with(|c| there(&c.borrow())) && !unsafe { p.view.isLoading() }
        });
        pause(0.1);
        let all = came();
        all.last().filter(|_| up).map(|(_, own)| *own)
    };
    came();
    p.go(&p.url("127.0.0.1", "/links"));
    p.check("visits: a typed address", last(p, "/links") == Some(true));
    p.click(100.0, 100.0);
    p.check("visits: a clicked link", last(p, "/slow") == Some(true));
    p.eval("history.pushState(0, '', '/mine'); history.replaceState(0, '', '/mine?2'); 0");
    pause(0.2);
    p.check("visits: not a page's own address", came().is_empty());
    let ok = !native::owner_arrived("tab-1");
    p.check("visits: and nothing is left over from the click", ok);
    p.go(&p.url("127.0.0.1", "/restless"));
    p.check("visits: not a script's", last(p, "/slow?js") == Some(false));
    native::go_back_in(&p.view, "tab-1");
    let back = wait(4.0, || !CAME.with(|c| c.borrow().is_empty()));
    p.check("visits: Back", back && came()[0].1);
    wait(4.0, || !unsafe { p.view.isLoading() });
    pause(0.3);
    p.load(&p.url("127.0.0.1", "/page"));
    came();
    p.reload();
    p.check("visits: Reload", last(p, "/page") == Some(true));
    // (What the app runs in a page counts as a click for a second.)
    p.eval("setTimeout(() => location.reload(), 1300); 0");
    p.check("visits: not the page's", last(p, "/page") == Some(false));
    p.go(&p.url("127.0.0.1", "/moved"));
    p.check(
        "visits: where a site sends the owner",
        last(p, "/slow?moved") == Some(true),
    );
}

/// What `fullscreenState` says of the probe's view.
static FULL: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// A web view that says it is full screen when told to: a real one would put
/// a window on screen.
fn full_view_class() -> &'static AnyClass {
    use objc2::runtime::{ClassBuilder, Sel};
    extern "C-unwind" fn state(_: *mut AnyObject, _: Sel) -> isize {
        FULL.load(Ordering::SeqCst)
    }
    if let Some(c) = AnyClass::get(c"FoxliteProbeFullView") {
        return c;
    }
    let mut b = ClassBuilder::new(c"FoxliteProbeFullView", class!(WKWebView)).expect("a class");
    unsafe {
        b.add_method(
            sel!(fullscreenState),
            state as extern "C-unwind" fn(_, _) -> _,
        );
    }
    b.register()
}

/// The notice that says whose page is full screen.
fn full_screen(p: &mut Probe) {
    use crate::full_screen;
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(900.0, 600.0));
    for state in [true, false] {
        let how = if state { "" } else { " (macOS 12)" };
        FULL.store(0, Ordering::SeqCst);
        let (view, window): (Retained<WKWebView>, Retained<AnyObject>) = unsafe {
            let view: Retained<WKWebView> = msg_send![
                msg_send![full_view_class(), alloc],
                initWithFrame: frame,
                configuration: &*p.config
            ];
            let _: () = msg_send![&*view, setNavigationDelegate: &*p.nav];
            // WebKit's own class for such windows; never put on screen.
            let class = AnyClass::get(c"WebCoreFullScreenWindow").expect("its window's class");
            let window: Retained<AnyObject> = msg_send![
                msg_send![class, alloc],
                initWithContentRect: frame,
                styleMask: 0usize,
                backing: 2usize,
                defer: true
            ];
            let _: () = msg_send![&*window, setReleasedWhenClosed: false];
            let content: Retained<AnyObject> = msg_send![&*window, contentView];
            let _: () = msg_send![&*content, addSubview: &*view];
            let _: bool = msg_send![&*window, makeFirstResponder: &*view];
            (view, window)
        };
        let (port, own) = (p.port, p.window.clone());
        let go = |host: &str| {
            let url = format!("http://{host}:{port}/page");
            let to = NSURL::URLWithString(&NSString::from_str(&url)).expect("url");
            let _ = unsafe { view.loadRequest(&NSURLRequest::requestWithURL(&to)) };
            wait(5.0, || native::addresses(&view).1 == url)
        };
        let turn = |on: bool| unsafe {
            if state {
                let key = ns_string!("fullscreenState");
                for step in if on { [1, 2] } else { [3, 0] } {
                    let _: () = msg_send![&*view, willChangeValueForKey: key];
                    FULL.store(step, Ordering::SeqCst);
                    let _: () = msg_send![&*view, didChangeValueForKey: key];
                }
            } else {
                let center: Retained<AnyObject> =
                    msg_send![class!(NSNotificationCenter), defaultCenter];
                let name = NSString::from_str(if on {
                    "NSWindowDidEnterFullScreenNotification"
                } else {
                    "NSWindowWillExitFullScreenNotification"
                });
                // Another window's first: Foxlite's own.
                for w in [&own, &window] {
                    let _: () = msg_send![&*center, postNotificationName: &*name, object: &**w];
                }
            }
        };
        let notice = || full_screen::notice_for_probe("tab-9");
        let says = || notice().map(|n| words(&n)).unwrap_or_default();

        full_screen::watch_view("tab-9".into(), &view, state);
        let there = go("127.0.0.1");
        let none = notice().is_none();
        turn(true);
        let want = format!("http://127.0.0.1:{port} is full screen: press Esc to leave");
        let said = says();
        if said != want {
            eprintln!("     there {there} none {none} says {said:?}");
        }
        let ok = there && none && said == want;
        p.check(&format!("full screen: whose page it is{how}"), ok);
        let Some(n) = notice() else { continue };
        unsafe {
            shoot(&n, "full-screen");
            let content: Retained<AnyObject> = msg_send![&*window, contentView];
            let at: NSRect = msg_send![&*n, frame];
            let middle = NSPoint::new(
                at.origin.x + at.size.width / 2.0,
                at.origin.y + at.size.height / 2.0,
            );
            let hit: *mut AnyObject = msg_send![&*content, hitTest: middle];
            let inside: bool = !hit.is_null() && msg_send![hit, isDescendantOf: &*view];
            p.check(
                &format!("full screen: the page gets the clicks{how}"),
                inside,
            );
            let first: *mut AnyObject = msg_send![&*window, firstResponder];
            let ok = std::ptr::eq(first, Retained::as_ptr(&view) as *mut AnyObject);
            p.check(&format!("full screen: and keeps the keyboard{how}"), ok);
            let subviews: Retained<objc2_foundation::NSArray<AnyObject>> =
                msg_send![&*content, subviews];
            let ok = subviews
                .lastObject()
                .is_some_and(|l| std::ptr::eq(&*l, &*n))
                && (at.origin.x + at.size.width / 2.0 - 450.0).abs() < 1.0
                && at.origin.y > 500.0;
            p.check(&format!("full screen: above the page, top centre{how}"), ok);
        }
        let gone = wait(4.5, || notice().is_none());
        p.check(&format!("full screen: it goes by itself{how}"), gone);
        let there = go("localhost");
        let said = says();
        let ok = there && said.starts_with(&format!("http://localhost:{port} is"));
        if !ok {
            eprintln!(
                "     there {there} says {said:?} at {:?}",
                native::addresses(&view)
            );
        }
        p.check(
            &format!("full screen: another site's page is told of{how}"),
            ok,
        );
        turn(false);
        p.check(
            &format!("full screen: gone when it is over{how}"),
            notice().is_none(),
        );
        turn(true);
        let again = notice().is_some();
        p.check(&format!("full screen: told every time{how}"), again);
        let up = notice();
        full_screen::forget("tab-9");
        let left: *mut AnyObject = match &up {
            Some(n) => unsafe { msg_send![&**n, superview] },
            None => std::ptr::null_mut(),
        };
        turn(false); // nobody listens
        p.check(
            &format!("full screen: a closed tab's goes{how}"),
            left.is_null(),
        );
    }
    let has = unsafe { msg_send![&*p.view, respondsToSelector: sel!(fullscreenState)] };
    p.check("full screen: this WebKit tells of it", has);
}

/// All text in `view`, left to right as added.
fn words(view: &AnyObject) -> String {
    let mut out = String::new();
    unsafe {
        let text: bool = msg_send![view, isKindOfClass: class!(NSTextField)];
        if text {
            let s: Retained<NSString> = msg_send![view, stringValue];
            out.push_str(&s.to_string());
        }
        let below: Retained<objc2_foundation::NSArray<AnyObject>> = msg_send![view, subviews];
        for v in below.iter() {
            let more = words(&v);
            if !out.is_empty() && !more.is_empty() {
                out.push(' ');
            }
            out.push_str(&more);
        }
    }
    out
}

/// Foxlite's own pages, which may call into the app: never by a redirect,
/// and never one that says it is another.
fn our_pages(p: &mut Probe) {
    let served = || SERVED.with(|s| std::mem::take(&mut *s.borrow_mut()));
    let ours = "tauri://localhost/settings.html";
    // A new tab's first load. (Asked for directly it works: the app does.)
    for (what, to, want) in [
        ("own pages: a new tab opens one", ours.to_string(), true),
        (
            "own pages: a new tab isn't sent to one",
            p.url("127.0.0.1", "/to-ours"),
            false,
        ),
    ] {
        served();
        unsafe {
            let mtm = MainThreadMarker::new().expect("the main thread");
            let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(300.0, 200.0));
            let view =
                WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &p.config);
            let _: () = msg_send![&*view, setNavigationDelegate: &*p.nav];
            native::name_view(&view, "tab-2".into());
            let url = NSURL::URLWithString(&NSString::from_str(&to)).expect("url");
            let _ = view.loadRequest(&NSURLRequest::requestWithURL(&url));
            let got = wait(1.5, || SERVED.with(|s| !s.borrow().is_empty()));
            p.check(what, got == want);
            // From one of ours, a link to a site that sends it back there.
            if want {
                wait(3.0, || {
                    view.title().is_some_and(|t| t.to_string() == "ours")
                });
                served();
                let js = format!("location = '{}'; 0", p.url("127.0.0.1", "/to-ours"));
                view.evaluateJavaScript_completionHandler(&NSString::from_str(&js), None);
                pause(1.0);
                p.check(
                    "own pages: nor is a site one of them links to",
                    served().is_empty(),
                );
            }
            native::forget("tab-2");
        }
    }
    // A page that reloads itself, and is sent there.
    TURNED.store(false, Ordering::SeqCst);
    p.load(&p.url("127.0.0.1", "/turn-ours"));
    let asked = |p: &Probe| {
        let seen = p.seen.lock().unwrap();
        seen.iter().filter(|s| s.contains("/turn-ours")).count()
    };
    let again = wait(3.0, || asked(p) == 2);
    pause(0.7);
    p.check(
        "own pages: nor a page that reloads itself",
        again && served().is_empty(),
    );
    // Home, away and back: Home again, unless it took Settings' address.
    let there = |v: &WKWebView, end: &str| {
        let ok = wait(4.0, || native::addresses(v).1.ends_with(end));
        pause(0.2);
        ok
    };
    unsafe {
        let mtm = MainThreadMarker::new().expect("the main thread");
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(300.0, 200.0));
        let view = WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &p.config);
        let _: () = msg_send![&*view, setNavigationDelegate: &*p.nav];
        native::name_view(&view, "tab-2".into());
        let run =
            |js: &str| view.evaluateJavaScript_completionHandler(&NSString::from_str(js), None);
        let away = format!("location = '{}'; 0", p.url("127.0.0.1", "/page"));
        let url = NSURL::URLWithString(ns_string!("tauri://localhost/newtab.html")).expect("url");
        let _ = view.loadRequest(&NSURLRequest::requestWithURL(&url));
        let home = || own_pages::shown("tab-2") == Some(crate::url_util::NEW_TAB_PAGE);
        let ok = there(&view, "/newtab.html") && home();
        run(&away);
        let ok = ok && there(&view, "/page") && own_pages::shown("tab-2").is_none();
        let _ = view.goBack();
        let ok = ok && there(&view, "/newtab.html") && home();
        p.check("own pages: Home is Home, and after Back too", ok);
        run("history.replaceState(0, '', '/settings.html'); 0");
        let ok = there(&view, "/settings.html") && home();
        run(&away);
        let ok = ok && there(&view, "/page");
        let _ = view.goBack();
        let ok = ok && there(&view, "/settings.html");
        let shown = own_pages::shown("tab-2");
        p.check(
            "own pages: Home at Settings' address isn't Settings, after Back either",
            ok && shown == Some(own_pages::OTHER),
        );
        native::forget("tab-2");
    }
}

/// Is a Web Inspector connected to `view`?
fn inspector_connected(view: &WKWebView) -> bool {
    unsafe {
        let inspector: Retained<AnyObject> = msg_send![view, _inspector];
        msg_send![&*inspector, isConnected]
    }
}

/// Try to connect one (which, unlike `show`, never opens a window).
fn connect_inspector(view: &WKWebView) -> bool {
    unsafe {
        let inspector: Retained<AnyObject> = msg_send![view, _inspector];
        let _: () = msg_send![&*inspector, connect];
    }
    pause(0.5);
    inspector_connected(view)
}

/// What a release build does; a debug build lets developers in.
fn inspector(p: &mut Probe) {
    let debug = native::INSPECT_OURS.swap(false, Ordering::SeqCst);
    let remote = |p: &Probe| -> bool {
        let known = p.view.respondsToSelector(sel!(isInspectable));
        !known || unsafe { msg_send![&*p.view, isInspectable] }
    };
    let ours = |p: &Probe| {
        let view = p.view.clone();
        wait(5.0, move || {
            native::addresses(&view).1.starts_with("tauri:")
                && unsafe { view.title() }.is_some_and(|t| t.to_string() == "ours")
        })
    };
    let site = p.url("127.0.0.1", "/page");
    p.load(&site);
    let on = remote(p) && connect_inspector(&p.view);
    p.check("inspector: opens on a site", on);

    // The owner opens Settings in that tab.
    let settings = "tauri://localhost/settings.html";
    native::expect_app_load("tab-1", &settings.parse().unwrap());
    p.go(settings);
    let there = ours(p);
    let before = OPEN_TO_INSPECTOR.with(|o| *o.borrow());
    p.check(
        "inspector: gone before one of ours loads",
        there && !before && !inspector_connected(&p.view),
    );
    let refused = !connect_inspector(&p.view) && !native::is_inspectable(&p.view);
    p.check(
        "inspector: can't be opened there",
        refused && (!remote(p) || !p.view.respondsToSelector(sel!(isInspectable))),
    );

    let gone = p.load(&site);
    let again = gone && remote(p) && connect_inspector(&p.view);
    p.check("inspector: a site after it is open to it again", again);

    let _ = unsafe { p.view.goBack() };
    let back = ours(p);
    let before = OPEN_TO_INSPECTOR.with(|o| *o.borrow());
    p.check(
        "inspector: gone when going back to ours",
        back && !before && !connect_inspector(&p.view),
    );
    native::INSPECT_OURS.store(debug, Ordering::SeqCst);
    p.load(&site);
}

/// What agents get of the owner's tab, when they may read it.
fn agents(p: &mut Probe) {
    // One of Foxlite's own pages, until the next page is there.
    let settings = "tauri://localhost/settings.html";
    native::expect_app_load("tab-1", &settings.parse().unwrap());
    p.load(settings);
    p.go(&p.url("127.0.0.1", "/hang"));
    pause(0.2);
    let (url, page) = native::addresses(&p.view);
    let between = url.ends_with("/hang") && page.starts_with("tauri:");
    let read = p.agent("return document.title");
    let none = serde_json::json!({ "width": 900, "height": 600, "all": true, "boxes": [] });
    let none = policy::Covers::read(none).expect("covers");
    let seen = p.picture(None, none.clone());
    p.check(
        "agents: Foxlite's page isn't read while the next one loads",
        between && read.is_err(),
    );
    p.check(
        "agents: nor is a picture taken of it",
        between && seen.is_err(),
    );
    let there = p.titled("bank") && p.agent("return document.title") == Ok("bank".into());
    p.check("agents: the next page is read once it is there", there);

    // Pictures: without what is in the page's fields and frames.
    p.load(&p.url("127.0.0.1", "/covers"));
    pause(0.3);
    let bare = p.picture(None, none).map(|png| blue(&png, (0, 0, 0, 0)).0);
    p.check(
        "agents: (the picture would show the fields)",
        bare.is_ok_and(|n| n > 100 * 30 * 7),
    );
    let shot = |p: &mut Probe, what: &str, rect, empty: (usize, usize, usize, usize)| {
        let got = p.covers().and_then(|c| p.picture(rect, c));
        let got = got.map(|png| blue(&png, empty));
        let ok = matches!(got, Ok((0, n)) if n > empty.2 * empty.3 * 9 / 10);
        if !ok {
            eprintln!("     {got:?}");
        }
        p.check(
            &format!("agents: fields and frames are painted over{what}"),
            ok,
        );
    };
    shot(p, "", None, (350, 50, 100, 30));
    // (300 points as 900 pixels.)
    let part = Some((190.0, 40.0, 300.0, 60.0));
    shot(p, ", in a part of the page", part, (480, 30, 300, 90));
    p.eval("scrollTo(0, 40); 0");
    shot(p, ", scrolled", None, (350, 10, 100, 30));
    p.eval("scrollTo(0, 0); 0");
    let zoom = |p: &Probe, by: f64| {
        let _: () = unsafe { msg_send![&*p.view, setPageZoom: by] };
        pause(0.3);
    };
    zoom(p, 1.25);
    shot(p, ", zoomed", None, (437, 62, 126, 38));
    zoom(p, 1.0);
    let pinch = |p: &Probe, by: f64| {
        let at = NSPoint::new(0.0, 0.0);
        let _: () = unsafe { msg_send![&*p.view, setMagnification: by, centeredAtPoint: at] };
        wait(5.0, || p.eval("visualViewport.scale") == by.to_string())
    };
    let ok = pinch(p, 1.5) && p.covers().is_err();
    p.check("agents: no picture of a page the owner pinched larger", ok);
    pinch(p, 1.0);
}

fn args(token: &serde_json::Value, origin: &str) -> page_world::Args {
    vec![
        ("token", token.to_string().into()),
        ("origin", origin.to_string().into()),
        ("user", "me@example.com".to_string().into()),
        ("pass", "it's \"quoted\" \\ ünï".to_string().into()),
    ]
}

fn login(p: &mut Probe) {
    page_world::set_handler(Box::new(|m| SAID.with(|s| s.borrow_mut().push(m))));
    unsafe { page_world::install_in(&p.view, LOGIN) };
    let origin = p.url("127.0.0.1", "");

    p.load(&p.url("127.0.0.1", "/login"));
    let ok = p
        .eval("typeof foxliteLogin + typeof (window.webkit && webkit.messageHandlers.foxlite)")
        == "undefinedundefined";
    p.check("world: the page sees nothing of it", ok);
    p.click(100.0, 72.0);
    let field = p.said("field").unwrap_or_default();
    p.check(
        "login: a click in the field is reported",
        field["kind"] == "login",
    );
    let at: Vec<f64> = serde_json::from_value(field["at"].clone()).unwrap_or_default();
    let near = at.len() == 4 && (at[0] - 40.0).abs() < 1.0 && (at[1] - 60.0).abs() < 1.0;
    p.check("login: with its place", near);
    let from = SAID.with(|s| {
        s.borrow()
            .last()
            .map(|m| (m.label.clone(), m.private, m.site.origin()))
    });
    p.check(
        "world: WebKit names tab, data store and site",
        from == Some(("tab-1".into(), true, origin.clone())),
    );

    let frame = p.last_frame();
    let wrong = p.call(frame, FILL, args(&field["token"], "http://other.example"));
    p.check(
        "fill: refused for another origin",
        wrong == Reply::Said(Some("false".into())),
    );
    let filled = p.call(frame, FILL, args(&field["token"], &origin));
    p.check("fill: done", filled == yes());
    let values = p.eval("document.forms[0].user.value + '|' + document.forms[0].pass.value");
    p.check(
        "fill: exactly the saved text",
        values == "me@example.com|it's \"quoted\" \\ ünï",
    );
    // Send it: button at about (50, 60 + 2 × 26).
    p.click(80.0, 125.0);
    let sent = p.said("sent").unwrap_or_default();
    p.check(
        "save: a sent login is reported",
        sent["user"] == "me@example.com" && sent["pass"] == "it's \"quoted\" \\ ünï",
    );
    p.check("save: the form was really sent", p.titled("done"));
    let stale = p.call(frame, FILL, args(&field["token"], &origin));
    p.check("fill: a frame that is gone gets nothing", stale != yes());

    // Typed, not filled.
    p.load(&p.url("127.0.0.1", "/login"));
    p.click(100.0, 72.0);
    p.type_text("bob");
    p.click(100.0, 94.0);
    p.type_text("hunter2");
    p.click(80.0, 125.0);
    let sent = p.said("sent").unwrap_or_default();
    let ok = sent["user"] == "bob" && sent["pass"] == "hunter2" && sent["fresh"] == false;
    p.check("save: a typed login is reported", ok);

    // Frames: the site's own is served, with the right place; others not.
    p.load(&p.url("127.0.0.1", "/frames"));
    pause(0.3);
    p.click(200.0, 272.0);
    let field = p.said("field").unwrap_or_default();
    let at: Vec<f64> = serde_json::from_value(field["at"].clone()).unwrap_or_default();
    let ok = at.len() == 4 && (at[0] - 140.0).abs() < 1.0 && (at[1] - 260.0).abs() < 1.0;
    p.check("frames: the site's own frame, in page coordinates", ok);
    let filled = p.call(p.last_frame(), FILL, args(&field["token"], &origin));
    let inside = p.eval("document.getElementById('same').contentDocument.forms[0].user.value");
    p.check(
        "frames: filled there",
        filled == yes() && inside == "me@example.com",
    );
    SAID.with(|s| s.borrow_mut().clear());
    p.click(100.0, 72.0);
    p.check(
        "frames: another site's frame is not",
        p.said("field").is_none(),
    );

    // What a page's script can do to bring the list up.
    let hear_nothing = || SAID.with(|s| s.borrow_mut().clear());
    p.load(&p.url("127.0.0.1", "/login"));
    hear_nothing();
    p.eval("document.forms[0].user.dispatchEvent(new FocusEvent('focusin', {bubbles: true})); 0");
    pause(0.2);
    p.check("list: not for a made-up event", p.said("field").is_none());
    p.click(100.0, 72.0);
    let up = p.said("field").is_some();
    hear_nothing();
    p.front(false);
    let ok = wait(2.0, || p.said("hide").is_some());
    p.check("list: goes when the owner goes elsewhere", up && ok);
    p.load(&p.url("127.0.0.1", "/login"));
    hear_nothing();
    p.eval("document.forms[0].user.focus(); 0");
    pause(0.2);
    p.check(
        "list: not in a window behind another",
        p.said("field").is_none(),
    );
    p.front(true);
    p.click(100.0, 72.0);
    let ok = p.said("field").is_some();
    p.check("list: a click in a field the page focused before", ok);
    // (Longer than page.js waits for its second look.)
    let looks_over = || pause(0.7);
    for how in ["see-through", "off-screen", "covered", "tiny"] {
        p.load(&p.url("127.0.0.1", &format!("/unseen?{how}")));
        hear_nothing();
        p.eval("document.forms[0].user.focus({preventScroll: true}); 0");
        looks_over();
        p.check(
            &format!("list: not for a field nobody can see ({how})"),
            p.said("field").is_none(),
        );
    }
    // (A click in a label is one in its field, too.)
    p.load(&p.url("127.0.0.1", "/unseen?off-screen"));
    hear_nothing();
    p.click(100.0, 25.0);
    p.click(100.0, 25.0);
    looks_over();
    let focused = p.eval("window.n + document.activeElement.id") == "2u";
    let ok = focused && p.said("field").is_none();
    p.check("list: nor for a click in that field's label", ok);
    let appears = |p: &Probe, then: &str| {
        p.load(&p.url("127.0.0.1", "/unseen"));
        hear_nothing();
        p.eval(&format!(
            "{{ const f = document.forms[0], u = f.user; {then}; \
             setTimeout(() => f.style.opacity = 1, 150) }} 0"
        ));
        let early = p.said("field").is_some();
        looks_over();
        (early, p.said("field").is_some())
    };
    let ok = appears(p, "u.focus()") == (false, true);
    p.check("list: for a focused field that fades in", ok);
    let ok = appears(p, "u.focus(); setTimeout(() => u.blur(), 200)") == (false, false);
    p.check("list: not once the field is left", ok);
    let ok = appears(
        p,
        "u.dispatchEvent(new FocusEvent('focusin', {bubbles: true}))",
    );
    p.check(
        "list: no second look for a made-up event",
        ok == (false, false),
    );

    hostile(p, &origin);

    // Edit ▸ Fill Password, and switched off.
    p.load(&p.url("127.0.0.1", "/login"));
    let r = p.call(
        None,
        "return globalThis.foxliteLogin ? foxliteLogin.request() : '';",
        Vec::new(),
    );
    let ok = matches!(&r, Reply::Said(Some(j)) if j.contains("\"kind\":\"login\""));
    p.check("menu: finds the login", ok);
    unsafe { page_world::install_in(&p.view, "") };
    p.load(&p.url("127.0.0.1", "/login"));
    let r = p.call(None, "return typeof foxliteLogin;", Vec::new());
    p.check(
        "settings off: nothing is injected",
        r == Reply::Said(Some("undefined".into())),
    );
}

/// What hostile pages and frames try with the login script.
fn hostile(p: &mut Probe, origin: &str) {
    const REQUEST: &str = "return globalThis.foxliteLogin ? foxliteLogin.request() : '';";
    let refused = |r: &Reply| *r != yes();

    // A choice made on one page (Touch ID takes its time) and another page
    // of the site by the time it is given.
    p.load(&p.url("127.0.0.1", "/login"));
    p.click(100.0, 72.0);
    let (chosen, frame) = (p.said("field").unwrap_or_default(), p.last_frame());
    p.load(&p.url("127.0.0.1", "/guestbook"));
    p.click(100.0, 72.0);
    let r = p.call(frame, FILL, args(&chosen["token"], origin));
    let there = p.eval("document.forms[0].pass.value");
    p.check(
        "hostile: a choice for one page fills no other",
        refused(&r) && there.is_empty(),
    );

    for path in ["/sandboxed", "/sandbox-frame"] {
        p.load(&p.url("127.0.0.1", path));
        pause(0.3);
        SAID.with(|s| s.borrow_mut().clear());
        p.click(100.0, 72.0);
        let quiet = SAID.with(|s| s.borrow().is_empty());
        let r = p.call(None, REQUEST, Vec::new());
        p.check(
            &format!("hostile: nothing in {path}"),
            quiet && r == Reply::Said(Some(String::new())),
        );
    }

    // The site's own frame has become another site's.
    p.load(&p.url("127.0.0.1", "/frames"));
    pause(0.3);
    p.click(200.0, 272.0);
    let (field, frame) = (p.said("field").unwrap_or_default(), p.last_frame());
    let trap = p.url("localhost", "/trap");
    p.eval(&format!(
        "document.getElementById('same').src = '{trap}'; 0"
    ));
    pause(0.8);
    let r = p.call(frame, FILL, args(&field["token"], origin));
    p.check(
        "hostile: a frame that went to another site gets nothing",
        field["kind"] == "login" && refused(&r),
    );
    p.load(&p.url("127.0.0.1", "/clobber"));
    SAID.with(|s| s.borrow_mut().clear());
    p.click(100.0, 72.0);
    p.check(
        "hostile: element names steer nothing",
        p.said("field").is_none_or(|f| f["kind"] == "login"),
    );

    // Typing and sending made up by a page nobody has touched.
    p.load(&p.url("127.0.0.1", "/made-up"));
    pause(0.8);
    p.check(
        "hostile: a page can't send a login by itself",
        p.said("sent").is_none(),
    );

    // The same host with a dot behind it.
    p.load(&p.url("localhost.", "/login"));
    SAID.with(|s| s.borrow_mut().clear());
    p.click(100.0, 72.0);
    let from = SAID.with(|s| s.borrow().last().map(|m| m.site.origin()));
    let field = p.said("field").unwrap_or_default();
    let r = p.call(
        p.last_frame(),
        FILL,
        args(&field["token"], &p.url("localhost", "")),
    );
    p.check(
        "hostile: a host with a dot behind it is the same site, and gets nothing",
        from == Some(p.url("localhost", "")) && refused(&r),
    );

    // A page that comes while another window (Touch ID) is in front.
    p.load(&p.url("127.0.0.1", "/login"));
    p.click(100.0, 72.0);
    p.front(false);
    p.load(&p.url("127.0.0.1", "/guestbook"));
    p.eval("document.forms[0].user.focus(); 0");
    pause(0.2);
    let behind = p.said("field").is_some();
    p.front(true);
    pause(0.3);
    p.check(
        "hostile: a page that came meanwhile offers nothing by itself",
        !behind && p.said("field").is_none(),
    );

    // The field goes while the list is up.
    p.load(&p.url("127.0.0.1", "/login"));
    p.click(100.0, 72.0);
    let (field, frame) = (p.said("field").unwrap_or_default(), p.last_frame());
    p.eval("document.forms[0].remove(); 0");
    let r = p.call(frame, FILL, args(&field["token"], origin));
    p.check(
        "hostile: a form that was taken away isn't said to be filled",
        field["kind"] == "login" && refused(&r),
    );

    // Back to a page that is still in memory: its old choice.
    p.load(&p.url("127.0.0.1", "/login"));
    p.click(100.0, 72.0);
    let (field, frame) = (p.said("field").unwrap_or_default(), p.last_frame());
    p.load(&p.url("localhost", "/login"));
    let r = p.call(frame, FILL, args(&field["token"], origin));
    p.check("hostile: nor another site in the same tab", refused(&r));
}

fn reader(p: &mut Probe) {
    use crate::reader::{CHECK_JS, CSS, TOGGLE_JS};
    let look = |theme: &str| {
        vec![
            ("css", CSS.to_string().into()),
            (
                "look",
                format!(r#"{{"size":20,"font":"serif","theme":"{theme}"}}"#).into(),
            ),
        ]
    };
    let said = |s: &str| Reply::Said(Some(s.into()));
    p.load(&p.url("127.0.0.1", "/story"));
    let r = p.call(None, CHECK_JS, Vec::new());
    p.check("reader: sees an article", r == said("available"));
    let r = p.call(None, TOGGLE_JS, look("sepia"));
    p.check("reader: opens on the strictest page", r == said("on"));
    let r = p.eval(
        "getComputedStyle(document.body).display + document.documentElement.lastElementChild.shadowRoot \
         + getComputedStyle(document.documentElement).backgroundColor",
    );
    p.check(
        "reader: page hidden, reader closed to it",
        r == "nonenullrgb(246, 239, 224)",
    );
    let r = p.call(None, CHECK_JS, Vec::new());
    p.check("reader: knows it is open", r == said("on"));
    snapshot(p, "reader");
    // Find in Page works in there (WebKit's own find, as the app uses it).
    unsafe {
        let _: () = msg_send![&*p.view, _setFindDelegate: &*p.nav];
        let _: () = msg_send![
            &*p.view,
            _findString: ns_string!("needle"),
            options: 0usize,
            maxCount: 100usize
        ];
    }
    let found = wait(5.0, || FOUND.with(|f| f.borrow().is_some()));
    let n = FOUND.with(|f| f.borrow_mut().take());
    p.check("reader: Find in Page finds", found && n == Some(1));
    let r = p.call(None, TOGGLE_JS, look("sepia"));
    p.check("reader: closes", r == said("available"));
    let r = p.eval("getComputedStyle(document.body).display + document.body.hasAttribute('style')");
    p.check("reader: page is back", r == "blockfalse");
    p.load(&p.url("127.0.0.1", "/login"));
    let r = p.call(None, TOGGLE_JS, look("auto"));
    p.check("reader: nothing to read on a login page", r == said("none"));
}

/// Draw the page to a PNG (WebKit renders it off screen).
fn snapshot(p: &Probe, name: &str) {
    let Some(dir) = std::env::var_os("FOXLITE_PROBE_SHOTS") else {
        return;
    };
    let path = std::path::Path::new(&dir).join(format!("{name}.tiff"));
    let done = Rc::new(RefCell::new(false));
    let set = done.clone();
    let block = RcBlock::new(move |image: *mut AnyObject, _e: *mut NSError| unsafe {
        if let Some(image) = image.as_ref() {
            let data: Option<Retained<AnyObject>> = msg_send![image, TIFFRepresentation];
            if let Some(data) = data {
                let path = NSString::from_str(&path.to_string_lossy());
                let _: bool = msg_send![&*data, writeToFile: &*path, atomically: true];
            }
        }
        *set.borrow_mut() = true;
    });
    unsafe {
        let _: () = msg_send![
            &*p.view,
            takeSnapshotWithConfiguration: std::ptr::null::<AnyObject>(),
            completionHandler: &*block
        ];
    }
    wait(5.0, || *done.borrow());
}

/// Buttons of a panel, by title.
unsafe fn button(view: &AnyObject, title: &str) -> Option<Retained<AnyObject>> {
    let is: bool = msg_send![view, isKindOfClass: class!(NSButton)];
    if is {
        let t: Retained<NSString> = msg_send![view, title];
        return (t.to_string() == title).then(|| {
            Retained::retain(view as *const AnyObject as *mut AnyObject).expect("a button")
        });
    }
    let subs: Retained<AnyObject> = msg_send![view, subviews];
    let n: usize = msg_send![&*subs, count];
    (0..n).find_map(|i| {
        let v: Retained<AnyObject> = msg_send![&*subs, objectAtIndex: i];
        button(&v, title)
    })
}

unsafe fn press(view: &AnyObject, title: &str) -> bool {
    match button(view, title) {
        Some(b) => {
            let _: () = msg_send![&*b, performClick: std::ptr::null::<AnyObject>()];
            true
        }
        None => false,
    }
}

/// Draw `view` to a PNG in both appearances.
unsafe fn shoot(view: &AnyObject, name: &str) {
    let Some(dir) = std::env::var_os("FOXLITE_PROBE_SHOTS") else {
        return;
    };
    for (look, tag) in [
        ("NSAppearanceNameAqua", "light"),
        ("NSAppearanceNameDarkAqua", "dark"),
    ] {
        let look: Retained<AnyObject> =
            msg_send![class!(NSAppearance), appearanceNamed: &*NSString::from_str(look)];
        let _: () = msg_send![view, setAppearance: &*look];
        let _: () = msg_send![view, layoutSubtreeIfNeeded];
        let bounds: NSRect = msg_send![view, bounds];
        let rep: Retained<AnyObject> =
            msg_send![view, bitmapImageRepForCachingDisplayInRect: bounds];
        let _: () = msg_send![view, cacheDisplayInRect: bounds, toBitmapImageRep: &*rep];
        let none: Retained<AnyObject> = msg_send![class!(NSDictionary), dictionary];
        let png: Retained<AnyObject> =
            msg_send![&*rep, representationUsingType: 4usize, properties: &*none];
        let path = std::path::Path::new(&dir).join(format!("{name}-{tag}.png"));
        let path = NSString::from_str(&path.to_string_lossy());
        let _: bool = msg_send![&*png, writeToFile: &*path, atomically: true];
    }
}

/// What the download manager is told (`native::DownloadHooks`).
fn downloads(p: &mut Probe, dir: &std::path::Path) {
    let told: Rc<RefCell<Vec<String>>> = Rc::default();
    let tell = |what: &'static str| {
        let told = told.clone();
        move |id: u64| told.borrow_mut().push(format!("{what} {id}"))
    };
    let (started, failed) = (tell("started"), tell("failed"));
    let to = dir.to_path_buf();
    native::set_download_hooks(native::DownloadHooks {
        place: Box::new(|_, path| path),
        destination: Box::new(move |id, _, _| native::DownloadDest::Save(to.join(id.to_string()))),
        started: Box::new(move |id, _, _, _| started(id)),
        finished: Box::new(tell("finished")),
        failed: Box::new(move |id, _| failed(id)),
        resumed: Box::new(tell("resumed")),
    });
    // Download `url` as `id`: what was told, what was saved.
    let get = |p: &Probe, id: u64, url: &str| {
        told.borrow_mut().clear();
        let store = native::StoreKind {
            private: true,
            id: None,
        };
        unsafe { native::request_download(&p.view, url, Some(id), store) };
        let over = |t: &String| t.starts_with("finished") || t.starts_with("failed");
        wait(10.0, || told.borrow().iter().any(over));
        pause(0.2); // (nothing more is told)
        let file = std::fs::read_to_string(dir.join(id.to_string())).ok();
        (told.borrow().join(", "), file)
    };
    let done = |id: u64, what: &str| {
        let told = format!("resumed {id}, started {id}, finished {id}");
        (told, Some(what.to_string()))
    };
    let refused = |id: u64| (format!("resumed {id}, started {id}, failed {id}"), None);

    p.load(&p.url("127.0.0.1", "/page"));
    let plain = p.url("127.0.0.1", "/basic");
    let with_login = plain.replace("http://", "http://me:secret@");
    let got = get(p, 1, &plain);
    p.check("download: a 401 isn't the file", got == refused(1));
    let got = get(p, 1, &with_login);
    let ok = got == done(1, "<title>welcome</title>in");
    p.check("download: a retry with the login gets it", ok);
    let got = get(p, 2, &p.url("127.0.0.1", "/missing"));
    p.check("download: nor is a 404", got == refused(2));
    let got = get(p, 3, &p.url("127.0.0.1", "/ok.js"));
    let ok = got == done(3, "window.got = (window.got || '') + '/ok.js ';");
    p.check("download: a file", ok);
    // Neither comes from a server.
    let blob = p.eval("URL.createObjectURL(new Blob(['made up'], {type: 'application/zip'}))");
    let got = get(p, 4, &blob);
    p.check("download: a blob", got == done(4, "made up"));
    let got = get(p, 5, "data:application/zip,made%20up");
    p.check("download: a data address", got == done(5, "made up"));
}

fn panels(p: &mut Probe) {
    let picked: Rc<RefCell<Vec<usize>>> = Rc::default();
    let row = |title: &str, symbol| Row {
        title: title.into(),
        symbol,
    };
    let rows = [
        row("me@example.com", "person.crop.circle"),
        row(
            "a.very.long.user.name.that.does.not.fit@subdomain.example.com",
            "person.crop.circle",
        ),
        row("Manage Passwords…", "gearshape"),
    ];
    let set = picked.clone();
    unsafe {
        native_panel::list_over(
            &p.view,
            "tab-1".into(),
            [40.0, 60.0, 200.0, 20.0],
            &rows,
            Box::new(move |i| set.borrow_mut().push(i)),
        );
    }
    let Some(list) = native_panel::views_for_probe("tab-1")[0].take() else {
        p.check("list: shown", false);
        return;
    };
    unsafe {
        let superview: *mut AnyObject = msg_send![&*list, superview];
        p.check("list: over the page", !superview.is_null());
        let f: NSRect = msg_send![&*list, frame];
        let top = 600.0 - f.origin.y - f.size.height;
        p.check(
            "list: right under the field",
            (f.origin.x - 40.0).abs() < 1.0 && (top - 84.0).abs() < 1.0,
        );
        shoot(&list, "list");
        press(&list, "me@example.com");
        p.check(
            "list: a click right after it appears is ignored",
            picked.borrow().is_empty() && native_panel::views_for_probe("tab-1")[0].is_some(),
        );
        // (Longer when the real mouse pointer happens to be there.)
        for _ in 0..20 {
            pause(0.09);
            press(&list, "me@example.com");
        }
        p.check(
            "list: fast clicking never gets through",
            picked.borrow().is_empty() && native_panel::views_for_probe("tab-1")[0].is_some(),
        );
        pause(1.3);
        press(&list, "Manage Passwords…");
        p.check("list: a click picks", *picked.borrow() == [2]);
        pause(0.1);
        let superview: *mut AnyObject = msg_send![&*list, superview];
        p.check(
            "list: and closes it",
            superview.is_null() && native_panel::views_for_probe("tab-1")[0].is_none(),
        );
    }

    let answers: Rc<RefCell<Vec<Answer>>> = Rc::default();
    let q = Question {
        title: "Save this password?".into(),
        detail: "accounts.example.com".into(),
        user: "me@example.com".into(),
        yes: "Save",
        never: "Never for This Site",
    };
    for (press_this, want) in [
        ("Save", Answer::Yes("me@example.com".into())),
        ("Not Now", Answer::NotNow),
        ("Never for This Site", Answer::Never),
    ] {
        let set = answers.clone();
        unsafe {
            let done = Box::new(move |a| set.borrow_mut().push(a));
            native_panel::ask_over(&p.view, "tab-1".into(), &q, done);
            let Some(card) = native_panel::views_for_probe("tab-1")[1].take() else {
                p.check("question: shown", false);
                return;
            };
            if want == Answer::NotNow {
                shoot(&card, "question");
            }
            press(&card, press_this);
            p.check(
                "question: a click too soon isn't one",
                answers.borrow().is_empty(),
            );
            pause(1.3);
            press(&card, press_this);
        }
        pause(0.05);
        let got = answers.borrow_mut().pop();
        p.check(&format!("question: {press_this}"), got == Some(want));
    }
    let gone = native_panel::views_for_probe("tab-1")[1].is_none();
    p.check("question: gone after an answer", gone);

    // What a pop-up says itself (`native_panel::say`).
    unsafe {
        let shows = |v: &AnyObject| {
            let superview: *mut AnyObject = msg_send![v, superview];
            !superview.is_null()
        };
        let height = |v: &AnyObject| {
            let f: NSRect = msg_send![v, frame];
            f.size.height
        };
        let short = native_panel::say_over(&p.view, "There's no login on this page");
        let ok = shows(&short) && (30.0..50.0).contains(&height(&short));
        p.check("message: shown", ok);
        let long = "Your saved passwords can't be opened: the key in your Keychain is missing";
        let long = native_panel::say_over(&p.view, long);
        shoot(&long, "message");
        let ok = shows(&long) && !shows(&short) && height(&long) > height(&short) + 10.0;
        p.check("message: the next takes its place, whole", ok);
        let first: *mut AnyObject = msg_send![&*p.window, firstResponder];
        let page: *const AnyObject = Retained::as_ptr(&p.view).cast();
        p.check(
            "message: the page keeps the keyboard",
            std::ptr::eq(first, page),
        );
        let ok = wait(7.0, || !shows(&long));
        p.check("message: goes by itself", ok);
    }
}

/// Links to other apps: whose doing, and whose link. (None is opened here.)
fn other_apps(p: &mut Probe) {
    use crate::external_links::{self, Link};
    let links: Arc<Mutex<Vec<Link>>> = Arc::default();
    let seen = links.clone();
    external_links::on_link(Box::new(move |l| seen.lock().unwrap().push(l)));
    POPUP.with(|p| p.borrow_mut().take());
    let mtm = MainThreadMarker::new().expect("the main thread");
    let ui: Retained<Windows> = unsafe { msg_send![Windows::alloc(mtm), init] };
    let _: () = unsafe { msg_send![&*p.view, setUIDelegate: &*ui] };
    let page = p.url("127.0.0.1", "/apps");
    let loaded = p.load(&page) && wait(3.0, || !links.lock().unwrap().is_empty());
    let all = std::mem::take(&mut *links.lock().unwrap());
    let ok = loaded && all.len() == 1 && all[0].url == "zoommtg://zoom.example/alone";
    p.check(
        "other apps: a page by itself is no click",
        ok && !all[0].user,
    );
    pause(1.2); // (WebKit lets a click count for a second)
    for (x, url, host, clicked) in [
        (50.0, "mailto:a@b.example", "127.0.0.1", true),
        (150.0, "zoommtg://zoom.example/new", "127.0.0.1", true),
        (250.0, "zoommtg://zoom.example/open", "127.0.0.1", false),
        (350.0, "zoommtg://zoom.example/go", "127.0.0.1", false),
        (450.0, "tel:+1900", "localhost", true),
    ] {
        p.click(x, 50.0);
        wait(2.0, || !links.lock().unwrap().is_empty());
        pause(0.1);
        let got = std::mem::take(&mut *links.lock().unwrap());
        let want = Link {
            label: "tab-1".into(),
            url: url.into(),
            host: host.into(),
            secure: false,
            user: true,
            clicked,
            private: true,
        };
        let there = p.eval("document.URL") == page;
        p.check(
            &format!("other apps: a click on {url}"),
            got == [want] && there,
        );
    }
    external_links::on_link(Box::new(|_| ()));
    let none: *mut AnyObject = std::ptr::null_mut();
    let _: () = unsafe { msg_send![&*p.view, setUIDelegate: none] };
    let popup = POPUP.with(|p| p.borrow().is_some());
    p.check("other apps: none of it opened a window", !popup);
}

/// The right-click menu: ours do what their titles say. (It is never shown:
/// one with WebKit's items, as `willOpenMenu:` gets it.)
fn page_menu(p: &mut Probe) {
    use native::PageHooks;
    let said: Arc<Mutex<Vec<String>>> = Arc::default();
    let note = |what: &'static str| {
        let said = said.clone();
        move |label: &str, text: String| {
            said.lock().unwrap().push(format!("{what} {label} {text}"));
        }
    };
    let (open, search) = (note("open"), note("search"));
    let hooks = PageHooks {
        open_link: Box::new(move |label, url, front| open(label, format!("{url} {front}"))),
        close_window: Box::new(|_| ()),
        permission: Box::new(|_, _, _, _| None),
        remember_permission: Box::new(|_, _, _, _, _| ()),
        close_tab: Box::new(|_| ()),
        close_cancelled: Box::new(|_| ()),
        open_link_elsewhere: Box::new(|_, _, _| ()),
        reveal_tab: Box::new(|_| ()),
        open_link_split: Box::new(|_, _| ()),
        search_engine: Box::new(|| "Ecosia"),
        search: Box::new(search),
        tab_wakes: Box::new(|_| ()),
        empty_page: Box::new(|_| ()),
    };
    let link = "https://a.example/x";
    let image = "https://a.example/x.png";
    native::hooks_for_probe(hooks, "tab-1", (link, image));
    p.load(&p.url("127.0.0.1", "/selected"));
    pause(0.3);
    p.click(60.0, 60.0);
    pause(0.3);
    // WebKit's own names for its items.
    let named = |name: &std::ffi::CStr| unsafe {
        let at = libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) as *const *const NSString;
        at.as_ref().and_then(|s| s.as_ref()).map(|s| s.to_string())
    };
    for (name, title, does) in [
        (
            c"_WKMenuItemIdentifierOpenLinkInNewWindow",
            "Open Link in New Tab",
            "open tab-1 https://a.example/x false",
        ),
        (
            c"_WKMenuItemIdentifierOpenImageInNewWindow",
            "Open Image in New Tab",
            "open tab-1 https://a.example/x.png false",
        ),
        (
            c"_WKMenuItemIdentifierSearchWeb",
            "Search with Ecosia",
            "search tab-1 in a frame",
        ),
    ] {
        let id = named(name).unwrap_or_default();
        let shown = unsafe {
            let menu: Retained<AnyObject> = msg_send![class!(NSMenu), new];
            let item: Retained<AnyObject> = msg_send![class!(NSMenuItem), new];
            let _: () = msg_send![&*item, setIdentifier: &*NSString::from_str(&id)];
            let _: () = msg_send![&*menu, addItem: &*item];
            native::adjust_menu(&menu, "tab-1");
            let target: Option<Retained<AnyObject>> = msg_send![&*item, target];
            let action: Option<objc2::runtime::Sel> = msg_send![&*item, action];
            if let (Some(target), Some(action)) = (target, action) {
                let _: *mut AnyObject =
                    msg_send![&*target, performSelector: action, withObject: &*item];
            }
            let shown: Retained<NSString> = msg_send![&*item, title];
            shown.to_string()
        };
        let done = std::mem::take(&mut *said.lock().unwrap());
        let ok = shown == title && done == [does];
        p.check(&format!("menu: {title} ({id})"), ok);
    }
}

/// The list behind the Back and Forward buttons.
fn page_lists(p: &mut Probe) {
    let [a, b, c] = ["/page?a", "/page?b", "/page?c"].map(|u| p.url("127.0.0.1", u));
    for url in [&a, &b, &c] {
        p.load(url);
    }
    let view = p.view.clone();
    let urls = |forward| -> Vec<String> {
        let list = native::page_list_in(&view, forward);
        list.into_iter().map(|(_, url)| url).collect()
    };
    let back = urls(false);
    let ok = back.len() > 2 && back[..2] == [b.clone(), a.clone()];
    p.check("pages behind Back: the nearest first", ok);
    let other = native::go_to_page_in(&p.view, "tab-1", false, 1, &b);
    p.check("pages behind Back: not one that moved since", !other);
    let gone = native::go_to_page_in(&p.view, "tab-1", false, 1, &a);
    let there = wait(3.0, || native::addresses(&p.view).1 == a);
    pause(0.2);
    let ok = gone && there && urls(true) == [b.clone(), c.clone()];
    p.check("pages behind Back: two at once, the rest ahead", ok);
    let title = native::page_list_in(&p.view, true).remove(0).0;
    p.check("pages behind Back: with their titles", !title.is_empty());
}

/// Edit ▸ Spelling and Grammar, Paste and Match Style: WebKit takes them.
fn edit_menu(p: &mut Probe) {
    use crate::edit_menu::{fill_in, PASTE_PLAIN, SPELLING};
    let titled = |title: &str| -> Retained<AnyObject> {
        unsafe {
            msg_send![
                msg_send![class!(NSMenuItem), alloc],
                initWithTitle: &*NSString::from_str(title),
                action: Option::<objc2::runtime::Sel>::None,
                keyEquivalent: ns_string!("")
            ]
        }
    };
    let ok = unsafe {
        let edit: Retained<AnyObject> = msg_send![class!(NSMenu), new];
        let spelling: Retained<AnyObject> = msg_send![class!(NSMenu), new];
        let (paste, holder) = (titled(PASTE_PLAIN), titled(SPELLING));
        let _: () = msg_send![&*holder, setSubmenu: &*spelling];
        let _: () = msg_send![&*edit, addItem: &*paste];
        let _: () = msg_send![&*edit, addItem: &*holder];
        fill_in(&edit);
        fill_in(&edit); // (twice is once)
        let items: Retained<objc2_foundation::NSArray<AnyObject>> =
            msg_send![&*spelling, itemArray];
        let mut taken = 0;
        for item in items.iter().chain([paste]) {
            let action: Option<objc2::runtime::Sel> = msg_send![&*item, action];
            let Some(action) = action else { continue };
            let title: Retained<NSString> = msg_send![&*item, title];
            let takes: bool = msg_send![&*p.view, respondsToSelector: action];
            let on: bool = msg_send![&*p.view, validateUserInterfaceItem: &*item];
            if !takes || (!on && action != sel!(pasteAsPlainText:)) {
                eprintln!("     {title}: WebKit takes it {takes}, now {on}");
            }
            taken += i32::from(takes);
        }
        items.len() == 6 && taken == 6
    };
    p.check("menu: spelling and pasting plainly are WebKit's", ok);
}

/// ⌘Q, for real: AppKit waits while a page is asked, and "stay" keeps us.
fn quitting(p: &mut Probe) {
    static ASKED: AtomicU32 = AtomicU32::new(0);
    static OVER: AtomicBool = AtomicBool::new(false);
    extern "C" fn quit_anyway() {
        if !OVER.load(Ordering::SeqCst) {
            eprintln!("FAIL  quit: it quit although the answer was no");
            unsafe { libc::_exit(1) };
        }
    }
    unsafe { libc::atexit(quit_anyway) };
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(10));
        if !OVER.load(Ordering::SeqCst) {
            eprintln!("FAIL  quit: still waiting for the page");
            unsafe { libc::_exit(1) };
        }
    });
    let app: Retained<AnyObject> = unsafe { msg_send![class!(NSApplication), sharedApplication] };
    let mtm = MainThreadMarker::new().expect("the main thread");
    let delegate: Retained<Windows> = unsafe { msg_send![Windows::alloc(mtm), init] };
    unsafe {
        let _: () = msg_send![&*app, setDelegate: &*delegate];
        let _: () = msg_send![&*p.view, setUIDelegate: &*delegate];
    }
    let view = p.view.clone();
    let installed = native_privacy::install_quit_hook(Box::new(move |reply| {
        ASKED.fetch_add(1, Ordering::SeqCst);
        QUIT.with(|q| *q.borrow_mut() = Some(reply));
        let at_once: bool = unsafe { msg_send![&*view, _tryClose] };
        !at_once
    }));
    p.check("quit: AppKit asks us", installed);
    p.load(&p.url("127.0.0.1", "/page"));
    p.click(20.0, 20.0); // (a page nobody touched may not object)
    for (n, expected, objects) in [
        (1, "closes", "() => {}"),
        (2, "asks", "(e) => { e.preventDefault(); return 'x' }"),
    ] {
        p.eval(&format!("onbeforeunload = {objects}"));
        pause(0.3);
        let none: Option<&AnyObject> = None;
        let _: () = unsafe { msg_send![&*app, terminate: none] };
        let answer = ANSWER.with(|a| a.take());
        let ok = ASKED.load(Ordering::SeqCst) == n && answer == expected;
        p.check(
            &format!("quit: the page {answer} (expected: {expected}), we stay"),
            ok,
        );
    }
    OVER.store(true, Ordering::SeqCst);
    unsafe {
        let _: () = msg_send![&*app, setDelegate: std::ptr::null::<AnyObject>()];
    }
}

/// Everything; exits with the number of failures.
pub fn run() -> ! {
    let mtm = MainThreadMarker::new().expect("the main thread");
    unsafe {
        // Never in the Dock, never in front.
        let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
        let _: bool = msg_send![&*app, setActivationPolicy: 2isize]; // prohibited
    }
    let dir = std::env::temp_dir().join(format!("foxlite-webkit-probe-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a scratch folder");
    let mut p = build(mtm);
    let loaded = p.load(&p.url("127.0.0.1", "/page"));
    p.check("a page loads", loaded);
    if loaded {
        blocking(&mut p, &dir);
        addresses(&mut p);
        spoofs(&mut p);
        visits(&mut p);
        full_screen(&mut p);
        our_pages(&mut p);
        errors(&mut p);
        other_apps(&mut p);
        inspector(&mut p);
        agents(&mut p);
        prompts(&mut p);
        https_first(&mut p);
        login(&mut p);
        downloads(&mut p, &dir);
        pages::all(&mut p, &dir);
        reader(&mut p);
        panels(&mut p);
        page_menu(&mut p);
        page_lists(&mut p);
        edit_menu(&mut p);
        quitting(&mut p);
    }
    let _ = std::fs::remove_dir_all(&dir);
    if !p.failed.is_empty() {
        eprintln!("\n{} failed:\n  {}", p.failed.len(), p.failed.join("\n  "));
    }
    std::process::exit(i32::from(!p.failed.is_empty()));
}
