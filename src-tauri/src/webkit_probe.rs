//! Foxlite's WebKit hooks against the real WebKit, without the app: a web
//! view in a window that is never put on screen, a delegate class like
//! wry's, and a small local server. Run by `tests/webkit.rs` (`cargo test`);
//! debug builds only, part of no release.
//!
//! Covers what no unit test can: the per-site blocking switch, login
//! prompts, the isolated world with the login script in it, and the native
//! panels. `FOXLITE_PROBE_SHOTS=<folder>` also draws the panels to PNGs.

use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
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

use crate::native_panel::{self, Answer, Question, Row};
use crate::page_world::{self, FromPage};
use crate::passwords::vault::Secret;
use crate::{http_auth, native, native_privacy};

const LOGIN: &str = include_str!("passwords/page.js");
const FILL: &str = "return foxliteLogin.fill(Number(token), origin, user, pass);";

thread_local! {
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
        fn committed(&self, _view: &AnyObject, _navigation: *mut AnyObject) {
            // As the app does (`passwords::on_load`).
            http_auth::taken("tab-1");
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn finished(&self, _view: &AnyObject, _navigation: *mut AnyObject) {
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
    /// Pages of Foxlite's own that WebKit went to fetch.
    static SERVED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

define_class!(
    /// Stands for the app's `tauri:` pages.
    #[unsafe(super(NSObject))]
    #[thread_kind = objc2::MainThreadOnly]
    #[name = "FoxliteProbePages"]
    struct Pages;

    impl Pages {
        #[unsafe(method(webView:startURLSchemeTask:))]
        fn start(&self, _view: &AnyObject, task: &AnyObject) {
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
        // A login nobody can see, on a page that listens to it.
        "/unseen" => "<title>unseen</title><body style='margin:0'>\
             <form action='/done' style='position:absolute;left:40px;top:60px;opacity:0'>\
             <input name=user autocomplete=username style='width:200px;height:20px'><br>\
             <input name=pass type=password style='width:200px;height:20px'></form>"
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
        "/hang" => {
            std::thread::sleep(Duration::from_millis(1500));
            "<title>bank</title>at last".to_string()
        }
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
        _ => "<title>page</title>hello".to_string(),
    };
    let _ = write!(
        s,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\n{more}Connection: close\r\n\r\n{body}",
        body.len()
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

// ---- the checks ----------------------------------------------------------------------

/// A rule list blocking `path`, compiled in a folder of the test's own.
fn rules(name: &str, path: &str, dir: &std::path::Path) -> Option<Retained<WKContentRuleList>> {
    let json = format!(r#"[{{"trigger":{{"url-filter":"{path}"}},"action":{{"type":"block"}}}}]"#);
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
            Some(&NSString::from_str(&json)),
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
        http_auth::not_at_once(button.clone());
        let off = !on();
        pause(0.3);
        let off = off && !on();
        let ok = off && wait(1.0, on);
        p.check("login prompt: Sign In waits a moment, then works", ok);
    }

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

/// Foxlite's own pages, which may call into the app: never by a redirect.
fn own_pages(p: &mut Probe) {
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
    p.load(&p.url("127.0.0.1", "/unseen"));
    hear_nothing();
    p.eval("document.forms[0].user.focus(); 0");
    pause(0.2);
    p.check(
        "list: not for a field nobody can see",
        p.said("field").is_none(),
    );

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
        own_pages(&mut p);
        prompts(&mut p);
        login(&mut p);
        reader(&mut p);
        panels(&mut p);
    }
    let _ = std::fs::remove_dir_all(&dir);
    if !p.failed.is_empty() {
        eprintln!("\n{} failed:\n  {}", p.failed.len(), p.failed.join("\n  "));
    }
    std::process::exit(i32::from(!p.failed.is_empty()));
}
