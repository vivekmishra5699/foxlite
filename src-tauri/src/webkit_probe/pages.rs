//! What a page expects of the browser around it (`native_page.rs`), and what
//! a tab that slept gets back: the user agent, drops, printing, windows it
//! opens, attachments, and its history.

use std::path::Path;
use std::sync::atomic::AtomicU32;

use objc2::DefinedClass;
use objc2_foundation::NSArray;

use super::*;
use crate::native_page;

/// Forms that arrived at `/w/post`.
static POSTS: AtomicU32 = AtomicU32::new(0);

/// (status, type, more headers, body)
pub(super) type Answer = (&'static str, &'static str, String, String);

pub(super) fn answer(head: &str, path: &str, port: &str, other: &str) -> Option<Answer> {
    let (route, query) = path.split_once('?').unwrap_or((path, ""));
    let (mut kind, mut more) = ("text/html", String::new());
    let body = match route {
        "/w/ua" => {
            let of = |l: &str| l.split_once(':').map(|(n, v)| (n.to_ascii_lowercase(), v.trim().to_string()));
            let sent = head.lines().filter_map(of).find(|(n, _)| n == "user-agent");
            format!("<title>ua</title><p id=sent>{}</p>", sent.unwrap_or_default().1)
        }
        "/w/csv" => {
            kind = "text/csv";
            more = format!("Content-Disposition: {}\r\n", if query == "shown" { "inline" } else { "attachment; filename=\"list.csv\"" });
            "a,b\n1,2\n".into()
        }
        "/w/export" => "<title>export</title><iframe name=f></iframe><textarea>mine</textarea>".into(),
        "/w/drop" => "<title>drop</title><body style='margin:0'>\
             <div id=takes style='position:absolute;left:0;top:0;width:300px;height:300px'></div>\
             <textarea id=field style='position:absolute;left:0;top:320px;width:300px;height:100px'></textarea>\
             <script>takes.ondragover = e => e.preventDefault();\
             takes.ondrop = e => { e.preventDefault(); const f = e.dataTransfer.files[0];\
             (f ? f.text() : Promise.resolve(e.dataTransfer.getData('text/plain'))).then(t => document.title = 'got ' + t) }</script>"
            .into(),
        "/w/form" => format!(
            "<title>form</title><body style='margin:0'><form action='/w/form' target=t style='position:absolute;left:40px;top:60px'>\
             <input name=q id=q style='width:200px;height:20px'></form>\
             <input type=search id=s style='position:absolute;left:40px;top:100px;width:200px;height:20px'>\
             <iframe name=t src='http://{other}:{port}/w/field' style='position:absolute;left:0;top:200px;width:400px;height:200px;border:0'></iframe>"
        ),
        "/w/field" => "<title>field</title><body style='margin:0'>\
             <textarea style='position:absolute;left:40px;top:40px;width:200px;height:60px'></textarea>".into(),
        "/w/tall" => format!("<title>tall {query}</title><body style='margin:0;height:9000px'>{query}"),
        "/w/order" => "<title>order</title><form method=post action='/w/post'><input name=n value=1></form>".into(),
        "/w/post" => {
            let post = head.starts_with("POST ");
            if post {
                POSTS.fetch_add(1, Ordering::SeqCst);
            }
            format!("<title>{}</title>thanks", if post { "ordered" } else { "asked" })
        }
        "/w/opener" => "<title>opener</title><body style='margin:0;height:600px'><script>\
             onclick = () => { const how = location.search.slice(1); let w;\
             if (how === 'blank') { w = window.open(); setTimeout(() => { w.document.write('<title>filled</title><p>in'); w.document.close() }, 300) }\
             if (how === 'about') { w = window.open('about:blank'); w.document.body.textContent = 'at once' }\
             if (how === 'later') { w = window.open(''); setTimeout(() => w.location = '/w/tall?later', 300) }\
             if (how === 'blob') w = window.open(URL.createObjectURL(new Blob(['<title>made</title><p>pdf'], { type: 'text/html' })));\
             if (how === 'sized') w = window.open('/w/tall?sized', 'x', 'width=500,height=400');\
             if (how === 'web') w = window.open('/w/tall?web');\
             if (how === 'ours') w = window.open('tauri://localhost/settings.html', 'x', 'width=500,height=400');\
             if (how === 'data') w = window.open('data:text/html,x');\
             document.title = w ? 'opened' : 'none' }</script>".into(),
        "/w/receipt" => "<title>receipt</title><iframe srcdoc='<p>receipt'></iframe>".into(),
        _ => return None,
    };
    Some(("200 OK", kind, more, body))
}

// ---- stand-ins --------------------------------------------------------------------

define_class!(
    /// wry's web view, as far as drops go: "copy" wherever the page says no.
    #[unsafe(super(WKWebView))]
    #[thread_kind = objc2::MainThreadOnly]
    #[name = "FoxliteProbeView"]
    struct View;

    impl View {
        #[unsafe(method(draggingUpdated:))]
        fn updated(&self, info: &AnyObject) -> usize {
            match unsafe { msg_send![super(self), draggingUpdated: info] } {
                0 => 1,
                other => other,
            }
        }
    }
);

thread_local! {
    /// The pop-up the last page opened, and the address wry was told.
    static OPENED: RefCell<Option<Retained<WKWebView>>> = const { RefCell::new(None) };
    static WANTED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// What the page hooks were told ("wakes tab-3").
    static HOOKED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// Messages to the page world's `ipc` handler: had their frame an address?
    static IPC: RefCell<Vec<Option<String>>> = const { RefCell::new(Vec::new()) };
}

define_class!(
    /// wry's UI delegate and `tabs::open_popup`.
    #[unsafe(super(NSObject))]
    #[thread_kind = objc2::MainThreadOnly]
    #[name = "FoxliteProbeUi"]
    struct Ui;

    impl Ui {
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create(
            &self,
            opener: &WKWebView,
            config: &WKWebViewConfiguration,
            action: &AnyObject,
            features: &AnyObject,
        ) -> Option<Retained<WKWebView>> {
            open_window(self, opener, config, action, features)
        }
    }

    unsafe impl NSObjectProtocol for Ui {}
);

/// As wry and Tauri read what is asked for, and `tabs::open_popup`.
fn open_window(
    ui: &Ui,
    opener: &WKWebView,
    config: &WKWebViewConfiguration,
    action: &AnyObject,
    features: &AnyObject,
) -> Option<Retained<WKWebView>> {
    let url = unsafe {
        let request: Retained<NSURLRequest> = msg_send![action, request];
        request.URL()?.absoluteString()?.to_string()
    };
    let url = url::Url::parse(&url).ok()?;
    WANTED.with(|w| w.borrow_mut().push(url.to_string()));
    let width: *mut AnyObject = unsafe { msg_send![features, width] };
    if !native_page::keeps_opener(&url, !width.is_null(), native_page::opened_by_owner()) {
        return None;
    }
    let page = native_page::making_popup(|| {
        let page = new_view(config);
        let blank = NSURL::URLWithString(ns_string!("about:blank"))?;
        let _ = unsafe { page.loadRequest(&NSURLRequest::requestWithURL(&blank)) };
        Some(page)
    })?;
    unsafe {
        let nav: *mut AnyObject = msg_send![opener, navigationDelegate];
        let _: () = msg_send![&*page, setNavigationDelegate: nav];
        let _: () = msg_send![&*page, setUIDelegate: ui];
    }
    native::name_view(&page, "popup-7".into());
    OPENED.with(|o| *o.borrow_mut() = Some(page.clone()));
    Some(page)
}

define_class!(
    /// Stands for wry's `ipc` handler, which asks a message's frame for the
    /// address of its request.
    #[unsafe(super(NSObject))]
    #[thread_kind = objc2::MainThreadOnly]
    #[name = "FoxliteProbeIpc"]
    struct Ipc;

    impl Ipc {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn got(&self, _controller: &AnyObject, message: &AnyObject) {
            let url = unsafe {
                let frame: Retained<AnyObject> = msg_send![message, frameInfo];
                let request: Retained<NSURLRequest> = msg_send![&*frame, request];
                request.URL().and_then(|u| u.absoluteString())
            };
            IPC.with(|i| i.borrow_mut().push(url.map(|u| u.to_string())));
        }
    }

    unsafe impl NSObjectProtocol for Ipc {}
);

struct DragIvars {
    board: Retained<AnyObject>,
    at: std::cell::Cell<NSPoint>,
    window: Retained<AnyObject>,
}

define_class!(
    /// A drag over the window (`NSDraggingInfo`), its things on a pasteboard
    /// of its own — never the clipboard.
    #[unsafe(super(NSObject))]
    #[thread_kind = objc2::MainThreadOnly]
    #[name = "FoxliteProbeDrag"]
    #[ivars = DragIvars]
    struct Drag;

    impl Drag {
        #[unsafe(method_id(draggingPasteboard))]
        fn board(&self) -> Retained<AnyObject> {
            self.ivars().board.clone()
        }
        #[unsafe(method(draggingLocation))]
        fn at(&self) -> NSPoint {
            self.ivars().at.get()
        }
        #[unsafe(method_id(draggingDestinationWindow))]
        fn window(&self) -> Retained<AnyObject> {
            self.ivars().window.clone()
        }
        #[unsafe(method(draggingSourceOperationMask))]
        fn mask(&self) -> usize {
            usize::MAX
        }
        #[unsafe(method(draggingSequenceNumber))]
        fn number(&self) -> isize {
            1
        }
        #[unsafe(method(numberOfValidItemsForDrop))]
        fn items(&self) -> isize {
            1
        }
        #[unsafe(method(setNumberOfValidItemsForDrop:))]
        fn set_items(&self, _n: isize) {}
        #[unsafe(method(draggingFormation))]
        fn formation(&self) -> isize {
            0
        }
        #[unsafe(method(setDraggingFormation:))]
        fn set_formation(&self, _f: isize) {}
        #[unsafe(method(setAnimatesToDestination:))]
        fn animates(&self, _yes: bool) {}
        // (WebKit counts files and sizes their pictures with it.)
        #[unsafe(method(enumerateDraggingItemsWithOptions:forView:classes:searchOptions:usingBlock:))]
        fn each(&self, _o: usize, _v: *mut AnyObject, _c: *mut AnyObject, _s: *mut AnyObject, _b: *mut AnyObject) {}
        #[unsafe(method_id(draggingSource))]
        fn source(&self) -> Option<Retained<AnyObject>> {
            None
        }
    }

    unsafe impl NSObjectProtocol for Drag {}
);

fn frame() -> NSRect {
    NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(900.0, 600.0))
}

fn new_view(config: &WKWebViewConfiguration) -> Retained<WKWebView> {
    let mtm = MainThreadMarker::new().expect("the main thread");
    let this = View::alloc(mtm).set_ivars(());
    let view: Retained<View> =
        unsafe { msg_send![super(this), initWithFrame: frame(), configuration: config] };
    view.into_super()
}

/// A tab of its own next to the probe's: same server, own window, wry's
/// classes with our methods on them.
struct Tab {
    p: Probe,
    label: &'static str,
}

/// The hooks go on the stand-ins' classes once.
static HOOKED_UP: AtomicBool = AtomicBool::new(false);

impl Tab {
    fn new(p: &Probe, label: &'static str) -> Tab {
        let mtm = MainThreadMarker::new().expect("the main thread");
        unsafe {
            let config = WKWebViewConfiguration::new(mtm);
            let store: Retained<AnyObject> = msg_send![&*p.config, websiteDataStore];
            let _: () = msg_send![&*config, setWebsiteDataStore: &*store];
            let pages: Retained<Pages> = msg_send![Pages::alloc(mtm), init];
            let _: () = msg_send![&*config, setURLSchemeHandler: &*pages, forURLScheme: ns_string!("tauri")];
            let ipc: Retained<Ipc> = msg_send![super(Ipc::alloc(mtm).set_ivars(())), init];
            let controller: Retained<AnyObject> = msg_send![&*config, userContentController];
            let _: () =
                msg_send![&*controller, addScriptMessageHandler: &*ipc, name: ns_string!("ipc")];
            let view = new_view(&config);
            if !HOOKED_UP.swap(true, Ordering::SeqCst) {
                native_page::install_view_methods(&view);
                native_page::install_ui_methods(Ui::class() as *const AnyClass as *mut AnyClass);
                native::set_page_hooks(hooks());
            }
            let ui: Retained<Ui> = msg_send![super(Ui::alloc(mtm).set_ivars(())), init];
            let ui = Retained::into_raw(ui); // (the view holds it weakly)
            let _: () = msg_send![&*view, setUIDelegate: ui];
            let _: () = msg_send![&*view, setNavigationDelegate: &*p.nav];
            let window: Retained<AnyObject> = msg_send![
                msg_send![window_class(), alloc],
                initWithContentRect: frame(),
                styleMask: 0usize,
                backing: 2usize,
                defer: true
            ];
            let _: () = msg_send![&*window, setReleasedWhenClosed: false];
            let content: Retained<AnyObject> = msg_send![&*window, contentView];
            let _: () = msg_send![&*content, addSubview: &*view];
            let _: bool = msg_send![&*window, makeFirstResponder: &*view];
            native::name_view(&view, label.into());
            // (The app knows a tab by its observer.)
            native::observe_view(label.into(), view.clone(), Box::new(|_| ()));
            let p = Probe {
                view,
                window,
                config,
                nav: p.nav.clone(),
                port: p.port,
                seen: p.seen.clone(),
                failed: Vec::new(),
            };
            Tab { p, label }
        }
    }

    fn load(&self, path: &str) -> bool {
        self.open(&self.p.url("127.0.0.1", path))
    }

    fn open(&self, url: &str) -> bool {
        FINISHED.with(|f| *f.borrow_mut() = 0);
        native::owner_goes(self.label, url);
        let url = NSURL::URLWithString(&NSString::from_str(url)).expect("url");
        let _ = unsafe { self.p.view.loadRequest(&NSURLRequest::requestWithURL(&url)) };
        wait(10.0, || self.p.finished())
    }

    /// Start loading; whatever comes of it.
    fn open_only(&self, path: &str) {
        let url = NSString::from_str(&self.p.url("127.0.0.1", path));
        let url = NSURL::URLWithString(&url).expect("url");
        let _ = unsafe { self.p.view.loadRequest(&NSURLRequest::requestWithURL(&url)) };
    }

    fn at(&self) -> String {
        native::addresses(&self.p.view).1
    }

    /// (back, current, forward) addresses, without the server's name.
    fn list(&self) -> (Vec<String>, String, Vec<String>) {
        let short = |item: &AnyObject| {
            let url: Retained<NSURL> = unsafe { msg_send![item, URL] };
            let url = url
                .absoluteString()
                .map(|s| s.to_string())
                .unwrap_or_default();
            url.replace(&self.p.url("127.0.0.1", ""), "")
        };
        unsafe {
            let list: Retained<AnyObject> = msg_send![&*self.p.view, backForwardList];
            let current: Option<Retained<AnyObject>> = msg_send![&*list, currentItem];
            let back: Retained<NSArray<AnyObject>> = msg_send![&*list, backList];
            let forward: Retained<NSArray<AnyObject>> = msg_send![&*list, forwardList];
            (
                back.iter().map(|i| short(&i)).collect(),
                current.map(|i| short(&i)).unwrap_or_default(),
                forward.iter().map(|i| short(&i)).collect(),
            )
        }
    }

    /// Asleep: what it keeps. Its web view is gone.
    fn sleep(self) -> Option<Vec<u8>> {
        let state = unsafe { native_page::state_of(&self.p.view) };
        self.close();
        state
    }

    fn close(&self) {
        unsafe {
            let _: () = msg_send![&*self.p.view, removeFromSuperview];
            let _: () = msg_send![&*self.p.view, _close];
        }
        native::forget(self.label);
        page_world::forget(self.label);
    }

    /// As `tabs::build_tab` and `tabs::tab_wakes`: whether the state was taken.
    fn wake(&self, state: &[u8]) -> bool {
        told();
        FINISHED.with(|f| *f.borrow_mut() = 0);
        let url = NSURL::URLWithString(&NSString::from_str(native_page::WAKE)).expect("url");
        let _ = unsafe { self.p.view.loadRequest(&NSURLRequest::requestWithURL(&url)) };
        let ready = format!("wakes {}", self.label);
        wait(5.0, || HOOKED.with(|h| h.borrow().contains(&ready)))
            && native::addresses(&self.p.view).0.is_empty()
            && unsafe { native_page::restore_in(&self.p.view, self.label, state) }
    }
}

fn told() -> Vec<String> {
    HOOKED.with(|h| std::mem::take(&mut *h.borrow_mut()))
}

fn hooks() -> native::PageHooks {
    let tell = |what: &'static str| {
        Box::new(move |label: &str| HOOKED.with(|h| h.borrow_mut().push(format!("{what} {label}"))))
    };
    native::PageHooks {
        open_link: Box::new(|_, _, _| ()),
        close_window: Box::new(|_| ()),
        permission: Box::new(|_, _, _, _| Some(false)),
        remember_permission: Box::new(|_, _, _, _, _| ()),
        close_tab: Box::new(|_| ()),
        close_cancelled: Box::new(|_| ()),
        open_link_elsewhere: Box::new(|_, _, _| ()),
        reveal_tab: Box::new(|_| ()),
        open_link_split: Box::new(|_, _| ()),
        search_engine: Box::new(|| ""),
        search: Box::new(|_, _| ()),
        tab_wakes: tell("wakes"),
        empty_page: tell("empty"),
    }
}

// ---- checks -----------------------------------------------------------------------

pub(super) fn all(p: &mut Probe, dir: &Path) {
    user_agent(p);
    drops(p, dir);
    typing(p);
    sleeping(p);
    own_pages_again(p);
    forms(p);
    failures(p);
    files(p, dir);
    windows(p);
    printing(p);
}

/// Teams and Slack turn away a browser they don't know.
fn user_agent(p: &mut Probe) {
    let t = Tab::new(p, "tab-3");
    let bare = unsafe { native::own_user_agent(&t.p.view) };
    crate::user_agent::learn(&bare);
    let ours = crate::user_agent::or_default("");
    let set: () = unsafe { msg_send![&*t.p.view, setCustomUserAgent: &*NSString::from_str(&ours)] };
    let () = set;
    t.load("/w/ua");
    let (sent, says) = (
        t.p.eval("sent.textContent"),
        t.p.eval("navigator.userAgent"),
    );
    p.check(
        "user agent: the header and the page's script agree",
        sent == ours && says == ours,
    );
    let info = native::read_plist(Path::new("/Applications/Safari.app/Contents/Info.plist"));
    let safari = info.and_then(|i| Some(i["CFBundleShortVersionString"].as_str()?.to_string()));
    let ends = format!(" Version/{} Safari/605.1.15", safari.unwrap_or_default());
    let ok = ours == format!("{bare}{ends}") && bare.ends_with("(KHTML, like Gecko)");
    p.check("user agent: WebKit's own, with this Mac's Safari", ok);
    t.close();
}

/// Drag what is on `board` to (x, y) and let go: what the pointer promised.
fn drag(t: &Tab, board: &Retained<AnyObject>, x: f64, y: f64) -> usize {
    let mtm = MainThreadMarker::new().expect("the main thread");
    let at = NSPoint::new(x, 600.0 - y);
    let ivars = DragIvars {
        board: board.clone(),
        at: std::cell::Cell::new(at),
        window: t.p.window.clone(),
    };
    unsafe {
        let info: Retained<Drag> = msg_send![super(Drag::alloc(mtm).set_ivars(ivars)), init];
        let view = &*t.p.view;
        let _: usize = msg_send![view, draggingEntered: &*info];
        let mut says = 0;
        for _ in 0..8 {
            pause(0.05);
            says = msg_send![view, draggingUpdated: &*info];
        }
        if says != 0 {
            let ready: bool = msg_send![view, prepareForDragOperation: &*info];
            let _: bool = ready && msg_send![view, performDragOperation: &*info];
        } else {
            let _: () = msg_send![view, draggingExited: &*info];
        }
        pause(0.4);
        says
    }
}

fn drops(p: &mut Probe, dir: &Path) {
    let file = dir.join("dropped.html");
    std::fs::write(&file, "<title>the file</title>inside").expect("a file");
    let board = |text: Option<&str>| unsafe {
        let board: Retained<AnyObject> = msg_send![class!(NSPasteboard), pasteboardWithUniqueName];
        let _: isize = msg_send![&*board, clearContents];
        match text {
            Some(text) => {
                let _: bool = msg_send![&*board, setString: &*NSString::from_str(text), forType: ns_string!("public.utf8-plain-text")];
            }
            None => {
                let url: Retained<NSURL> = msg_send![class!(NSURL), fileURLWithPath: &*NSString::from_str(&file.to_string_lossy())];
                let all = NSArray::from_slice(&[&*url]);
                let _: bool = msg_send![&*board, writeObjects: &*all];
            }
        }
        board
    };
    let t = Tab::new(p, "tab-3");
    t.load("/w/drop");
    pause(0.2);
    let files = board(None);
    let says = drag(&t, &files, 100.0, 100.0);
    let ok = says != 0 && t.p.titled("got <title>the file</title>inside");
    p.check("drop: a file reaches a page that takes it", ok);
    let words = board(Some("some words"));
    let says = drag(&t, &words, 100.0, 100.0);
    p.check(
        "drop: so does text",
        says != 0 && t.p.titled("got some words"),
    );
    drag(&t, &words, 100.0, 360.0);
    p.check(
        "drop: text goes into a field",
        t.p.eval("field.value") == "some words",
    );
    // Beside it: nothing there wants a file.
    let before = t.at();
    let says = drag(&t, &files, 600.0, 200.0);
    let ok = says == 0 && t.at() == before && t.p.eval("field.value") == "some words";
    p.check(
        "drop: a file nobody takes is refused, and the page stays",
        ok,
    );
    for b in [files, words] {
        let _: () = unsafe { msg_send![&*b, releaseGlobally] };
    }
    t.close();
}

/// What `page_world::unsent` says of the tab.
fn unsent(t: &Tab) -> Option<bool> {
    let said: Arc<Mutex<Option<bool>>> = Arc::default();
    let set = said.clone();
    let done: Box<dyn FnOnce(bool) + Send> = Box::new(move |yes| *set.lock().unwrap() = Some(yes));
    unsafe { page_world::unsent_in(&t.p.view, t.label, Arc::new(Mutex::new(Some(done)))) };
    wait(5.0, || said.lock().unwrap().is_some());
    let said = *said.lock().unwrap();
    said
}

fn typing(p: &mut Probe) {
    let t = Tab::new(p, "tab-3");
    page_world::set_handler(Box::new(|m| SAID.with(|s| s.borrow_mut().push(m))));
    unsafe { page_world::install_in(&t.p.view, LOGIN) };
    SAID.with(|s| s.borrow_mut().clear());
    t.load("/w/form");
    pause(0.3);
    p.check("typing: a page nobody typed in", unsent(&t) == Some(false));
    // The page's own doing isn't the owner's.
    t.p.eval("q.value = 'x'; q.dispatchEvent(new Event('input', { bubbles: true })); 0");
    p.check(
        "typing: a script's isn't the owner's",
        unsent(&t) == Some(false),
    );
    t.p.eval("q.value = ''; 0");
    t.p.click(100.0, 110.0);
    t.p.type_text("cats");
    p.check(
        "typing: a search field doesn't count",
        unsent(&t) == Some(false),
    );
    t.p.click(100.0, 70.0);
    t.p.type_text("secret words");
    let ok = t.p.eval("q.value") == "secret words" && unsent(&t) == Some(true);
    p.check("typing: words in a form do", ok);
    let leaked = SAID.with(|s| s.borrow().iter().any(|m| m.body.contains("secret words")));
    p.check("typing: what was typed isn't told", !leaked);
    t.p.eval("document.forms[0].requestSubmit(); 0");
    pause(0.5);
    p.check("typing: until the form is sent", unsent(&t) == Some(false));
    // In a frame of another site.
    t.load("/w/form");
    pause(0.3);
    t.p.click(100.0, 270.0);
    t.p.type_text("a comment");
    p.check(
        "typing: in another site's frame too",
        unsent(&t) == Some(true),
    );
    t.load("/page");
    p.check("typing: gone with the page", unsent(&t) == Some(false));
    t.close();
}

/// History and scroll position survive a sleep.
fn sleeping(p: &mut Probe) {
    let t = Tab::new(p, "tab-3");
    for page in ["/w/tall?1", "/w/tall?2", "/w/tall?3"] {
        t.load(page);
    }
    t.p.eval("scrollTo(0, 800); 0");
    FINISHED.with(|f| *f.borrow_mut() = 0);
    let _ = unsafe { t.p.view.goBack() };
    t.p.titled("tall 2");
    wait(5.0, || t.p.finished());
    pause(0.3); // (WebKit puts it where it was)
    t.p.eval("scrollTo(0, 2500); 0");
    pause(1.0);
    let want = (
        vec!["/w/tall?1".to_string()],
        "/w/tall?2".to_string(),
        vec!["/w/tall?3".to_string()],
    );
    let before = t.list();
    let state = t.sleep().unwrap_or_default();
    let small = !state.is_empty() && state.len() < 64 * 1024;
    CAME.with(|c| c.borrow_mut().clear());

    let t = Tab::new(p, "tab-4");
    let ok = t.wake(&state) && t.p.titled("tall 2");
    pause(0.3);
    p.check("sleep: the page comes back", small && ok && before == want);
    p.check("sleep: with its history, both ways", t.list() == want);
    let scrolled = wait(3.0, || t.p.eval("scrollY") == "2500");
    p.check("sleep: where it was scrolled to", scrolled);
    let visit = native::owner_arrived("tab-4");
    p.check("sleep: that is no new visit", !visit);
    native::go_forward_in(&t.p.view, "tab-4");
    let ok = t.p.titled("tall 3") && native::owner_arrived("tab-4");
    p.check("sleep: Forward goes on, and that is one", ok);
    t.close();

    // Rubbish, and a page asking for the address a waking tab is built on.
    let t = Tab::new(p, "tab-4");
    p.check("sleep: rubbish isn't taken", !t.wake(b"rubbish"));
    t.load("/w/tall?4");
    told();
    t.p.eval(&format!("location = '{}'; 0", native_page::WAKE));
    pause(0.4);
    let ok = told().is_empty() && t.at().ends_with("/w/tall?4");
    p.check("sleep: a page can't wake a tab", ok);
    t.close();

    // HTTPS-first has a say in what comes back.
    https_first_hooks(p.port);
    let asked = |label: &str| ASKED.with(|a| a.borrow().iter().any(|l| l.starts_with(label)));
    let state = {
        let t = Tab::new(p, "tab-5");
        t.open(&t.p.url("localhost", "/bank"));
        t.sleep().unwrap_or_default()
    };
    let t = Tab::new(p, "tab-4");
    BANK.store(true, Ordering::SeqCst);
    ASKED.with(|a| a.borrow_mut().clear());
    let woke = t.wake(&state);
    pause(0.5);
    let ok = woke && asked("tab-4") && !t.at().starts_with("http://localhost");
    p.check("sleep: HTTPS-first has its say when it wakes", ok);
    BANK.store(false, Ordering::SeqCst);
    LATER.with(|l| l.borrow_mut().clear());
    t.close();
}

/// Foxlite's own pages in a history that was put back.
fn own_pages_again(p: &mut Probe) {
    let (home, settings) = (
        "tauri://localhost/newtab.html",
        "tauri://localhost/settings.html",
    );
    let may = |label: &str, call: &str| crate::own_pages::may_call(label, call);
    let t = Tab::new(p, "tab-3");
    let open = |t: &Tab, url: &str| {
        native::expect_app_load(t.label, &url.parse().unwrap());
        t.open(url)
    };
    open(&t, home);
    let ok = may("tab-3", "get_settings");
    t.load("/w/tall?1");
    let state = t.sleep().unwrap_or_default();
    let t = Tab::new(p, "tab-4");
    let ok = ok && t.wake(&state) && t.p.titled("tall 1") && !may("tab-4", "get_settings");
    p.check("own pages: a web page that slept may call nothing", ok);
    native::go_back_in(&t.p.view, "tab-4");
    let there = t.p.titled("ours") && t.at() == home;
    let ok = there && may("tab-4", "get_settings") && !may("tab-4", "set_settings");
    p.check("own pages: Back to Home after a sleep: it still works", ok);
    let state = t.sleep().unwrap_or_default();
    // Asleep on Home itself.
    let t = Tab::new(p, "tab-5");
    let ok = t.wake(&state) && t.p.titled("ours") && may("tab-5", "get_settings");
    p.check("own pages: so does Home when it slept", ok);
    native::go_forward_in(&t.p.view, "tab-5");
    let ok = t.p.titled("tall 1") && !may("tab-5", "get_settings");
    p.check("own pages: and the web page after it still may not", ok);
    t.close();
    // Settings with Home's address, asleep: loaded anew, it is Home.
    let t = Tab::new(p, "tab-3");
    open(&t, settings);
    t.p.eval("history.replaceState(0, '', '/newtab.html'); 0");
    pause(0.2);
    let was = may("tab-3", "set_settings");
    let state = t.sleep().unwrap_or_default();
    let t = Tab::new(p, "tab-4");
    let ok = was && t.wake(&state) && t.p.titled("ours") && !may("tab-4", "set_settings");
    p.check("own pages: one that took another's address is that one", ok);
    t.close();
}

/// A form's answer isn't fetched by sending the form again.
fn forms(p: &mut Probe) {
    let t = Tab::new(p, "tab-3");
    t.load("/w/order");
    POSTS.store(0, Ordering::SeqCst);
    FINISHED.with(|f| *f.borrow_mut() = 0);
    t.p.eval("document.forms[0].submit(); 0");
    let ok = t.p.titled("ordered") && POSTS.load(Ordering::SeqCst) == 1;
    pause(0.3);
    let state = t.sleep().unwrap_or_default();
    let t = Tab::new(p, "tab-4");
    let woke = t.wake(&state);
    // (It is asked to wake a second time: by its address.)
    let again = wait(5.0, || {
        HOOKED.with(|h| h.borrow().iter().filter(|w| *w == "wakes tab-4").count() == 2)
    });
    pause(0.5);
    let ok = ok && woke && again && POSTS.load(Ordering::SeqCst) == 1;
    p.check("forms: an order isn't sent again when its tab wakes", ok);
    t.load("/w/post");
    let ok = t.p.titled("asked") && POSTS.load(Ordering::SeqCst) == 1;
    p.check("forms: its address loads instead", ok);
    t.close();
}

/// Asleep on the page about an address that failed; and a form that failed.
fn failures(p: &mut Probe) {
    native_privacy::set_https_hooks(native_privacy::HttpsHooks {
        policy: Box::new(|_, _| false),
        failed: Box::new(|_, _, _, _, _| false),
    });
    crate::error_page::on_again(Box::new(|_| {
        AGAIN.fetch_add(1, Ordering::SeqCst);
    }));
    // (As in the app: Try Again is Reload.)
    let try_again = |t: &Tab| {
        AGAIN.store(0, Ordering::SeqCst);
        t.p.eval("document.getElementById('again').click()");
        let pressed = wait(3.0, || AGAIN.swap(0, Ordering::SeqCst) > 0);
        native::retry_in(&t.p.view, t.label);
        pause(0.8);
        pressed
    };
    let refused = "Can’t connect to the site";
    let (there, shut) = passing("127.0.0.1:0");
    let at = there.split('/').nth(2).unwrap_or_default().to_string();
    let news = format!("http://{at}/w/tall?news");
    shut();
    let t = Tab::new(p, "tab-3");
    t.load("/w/tall?1");
    t.p.go(&news);
    let ok = t.p.titled(refused);
    let list = t.list();
    let state = t.sleep().unwrap_or_default();
    let t = Tab::new(p, "tab-4");
    let ok = ok && t.wake(&state) && t.p.titled(refused) && t.at() == news;
    p.check(
        "sleep: a failed address is tried again",
        ok && t.list() == list,
    );
    let ok = try_again(&t) && t.p.titled(refused) && t.list() == list;
    p.check("sleep: its Try Again works, in vain", ok);
    let (_, shut) = passing(&at);
    let ok = try_again(&t) && t.p.titled("tall news") && t.list() == list;
    p.check("sleep: and opens the site when it is back", ok);
    t.close();
    let t = Tab::new(p, "tab-3");
    let ok = t.wake(&state) && t.p.titled("tall news") && t.list() == list;
    p.check("sleep: so does waking up", ok);

    // The order that never arrived.
    shut();
    POSTS.store(0, Ordering::SeqCst);
    let send = |t: &Tab| {
        t.load("/w/order");
        t.p.eval(&format!(
            "document.forms[0].action = 'http://{at}/w/post'; document.forms[0].submit(); 0"
        ));
    };
    send(&t);
    let ok = t.p.titled(refused);
    let (_, shut) = passing(&at);
    let ok = ok && try_again(&t) && t.p.titled("asked");
    p.check(
        "forms: Try Again doesn't send one that failed",
        ok && POSTS.load(Ordering::SeqCst) == 0,
    );
    send(&t);
    let ok = t.p.titled("ordered");
    // (Asked "Send the form again?", which is No off screen.)
    native::owner_goes(t.label, &t.at());
    let _ = unsafe { t.p.view.reload() };
    pause(0.8);
    let ok = ok && t.p.titled("ordered") && POSTS.load(Ordering::SeqCst) == 1;
    p.check("forms: Reload doesn't send one again unasked", ok);
    shut();
    t.close();
}

/// Files a site sends to be saved.
fn files(p: &mut Probe, dir: &Path) {
    let told_of: Rc<RefCell<Vec<String>>> = Rc::default();
    let tell = |what: &'static str| {
        let told = told_of.clone();
        move |id: u64| told.borrow_mut().push(format!("{what} {id}"))
    };
    let (started, failed) = (tell("started"), tell("failed"));
    let to = dir.join("files");
    std::fs::create_dir_all(&to).expect("a folder");
    let last: Rc<RefCell<(u64, std::path::PathBuf)>> = Rc::default();
    let (set, folder) = (last.clone(), to.clone());
    native::set_download_hooks(native::DownloadHooks {
        place: Box::new(|_, path| path),
        destination: Box::new(move |id, _, name| {
            // As the save panel does with a file that is there.
            let path = crate::downloads::place(id, folder.join(name));
            *set.borrow_mut() = (id, path.clone());
            native::DownloadDest::Save(path)
        }),
        started: Box::new(move |id, _, _, _| started(id)),
        finished: Box::new(tell("finished")),
        failed: Box::new(move |id, _| failed(id)),
        resumed: Box::new(tell("resumed")),
    });
    let saved = |label: &str| {
        let over = |t: &String| t.starts_with("finished") || t.starts_with("failed");
        let running = wait(5.0, || {
            native::downloading(label) || told_of.borrow().iter().any(over)
        });
        let done = wait(8.0, || told_of.borrow().iter().any(over));
        let all = std::mem::take(&mut *told_of.borrow_mut());
        running
            && done
            && all.len() == 2
            && all[1].starts_with("finished")
            && !native::downloading(label)
    };
    let list = to.join("list.csv");
    let text = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();

    let t = Tab::new(p, "tab-3");
    t.load("/w/export");
    let page = t.at();
    told();
    t.p.eval("location = '/w/csv'; 0");
    let ok = saved("tab-3") && text(&list) == "a,b\n1,2\n";
    p.check("files: an attachment is saved", ok);
    let ok = t.at() == page && t.p.eval("document.title") == "export" && told().is_empty();
    p.check("files: and the page stays", ok);
    // Again, over the old file: written beside it.
    std::fs::write(&list, "old").expect("a file");
    t.p.eval("frames.f.location = '/w/csv'; 0");
    let ok = saved("tab-3");
    let (id, path) = last.borrow().clone();
    let ok = ok
        && path == to.join("list.csv.unfinished")
        && text(&list) == "old"
        && text(&path) == "a,b\n1,2\n";
    p.check("files: one in a frame too, beside the file it replaces", ok);
    let ok = crate::downloads::put_in_place(id, &list).is_none()
        && text(&list) == "a,b\n1,2\n"
        && !path.exists();
    p.check("files: which it takes the place of when it is complete", ok);
    t.p.eval("frames.f.location = '/w/csv?shown'; 0");
    pause(0.6);
    p.check(
        "files: one sent to be shown isn't saved",
        told_of.borrow().is_empty(),
    );
    t.close();

    // A tab opened only for the file.
    std::fs::remove_file(&list).expect("the file");
    let t = Tab::new(p, "tab-3");
    told();
    t.open_only("/w/csv");
    // (A private tab waits for the file: its session ends with it.)
    let ok = saved("tab-3") && told() == ["empty tab-3"] && text(&list) == "a,b\n1,2\n";
    p.check("files: a tab opened only for one is told of", ok);
    t.close();

    // An agent's tab downloads nothing.
    let t = Tab::new(p, "agent-3");
    let guard = AgentView::new(&t);
    t.load("/w/export");
    t.open_only("/w/csv");
    pause(1.0);
    let ok = told_of.borrow().is_empty() && t.at().ends_with("/w/csv");
    p.check("files: none in an agent's tab, which shows it", ok);
    drop(guard);
    t.close();
}

/// `tab` is an agent's for as long as this lives.
struct AgentView(Retained<WKWebView>);

impl AgentView {
    fn new(tab: &Tab) -> Self {
        mac::mark_view(&tab.p.view, Some(tab.label));
        AgentView(tab.p.view.clone())
    }
}

impl Drop for AgentView {
    fn drop(&mut self) {
        mac::mark_view(&self.0, None);
    }
}

/// Windows a page opens and goes on using.
fn windows(p: &mut Probe) {
    let t = Tab::new(p, "tab-3");
    // Open one by a click: (what the page got, the pop-up).
    let open = |t: &Tab, how: &str| {
        t.load(&format!("/w/opener?{how}"));
        OPENED.with(|o| o.borrow_mut().take());
        WANTED.with(|w| w.borrow_mut().clear());
        t.p.click(300.0, 300.0);
        pause(0.8);
        (
            t.p.eval("document.title"),
            OPENED.with(|o| o.borrow().clone()),
        )
    };
    let ask = |view: &WKWebView, js: &str| {
        let out: Rc<RefCell<Option<String>>> = Rc::default();
        let set = out.clone();
        let done = RcBlock::new(move |r: *mut AnyObject, _e: *mut NSError| {
            let s: Option<Retained<NSString>> =
                unsafe { r.as_ref() }.map(|r| unsafe { msg_send![r, description] });
            *set.borrow_mut() = Some(s.map(|s| s.to_string()).unwrap_or_default());
        });
        unsafe { view.evaluateJavaScript_completionHandler(&NSString::from_str(js), Some(&done)) };
        wait(5.0, || out.borrow().is_some());
        let got = out.borrow_mut().take();
        got.unwrap_or_default()
    };
    let titled = |view: &WKWebView, title: &str| wait(4.0, || title_of(view) == title);

    let (got, w) = open(&t, "blank");
    let ok = got == "opened"
        && w.as_ref()
            .is_some_and(|w| titled(w, "filled") && ask(w, "document.body.innerText") == "in");
    p.check("windows: a blank one the page fills later", ok);
    if let Some(w) = &w {
        // What its title bar says: not the page that fills it.
        let at = native::addresses(w).1;
        let bar = crate::url_util::popup_title(&at, &title_of(w));
        let site = crate::url_util::whose(&p.url("127.0.0.1", ""));
        let ok = [site, "about:blank".into()]
            .iter()
            .any(|who| bar == format!("{who} — filled"));
        if !ok {
            eprintln!("     {at:?} {bar:?}");
        }
        p.check("windows: it says whose it is", ok);
        IPC.with(|i| i.borrow_mut().clear());
        ask(w, "webkit.messageHandlers.ipc.postMessage('x'); 0");
        wait(2.0, || IPC.with(|i| !i.borrow().is_empty()));
        // (wry unwraps it.)
        let named = IPC.with(|i| i.borrow().iter().all(|u| u.is_some()));
        p.check("windows: its messages come from an address", named);
        let page = own_pages::shown("popup-7");
        let ok = page.is_none() && !crate::state::may_invoke("popup-7");
        p.check("windows: it may call nothing", ok);
    }
    let (got, w) = open(&t, "about");
    let ok = got == "opened"
        && w.is_some_and(|w| ask(&w, "document.body.innerText + !!opener") == "at oncetrue");
    p.check("windows: about:blank, filled at once", ok);
    let (_, w) = open(&t, "later");
    p.check(
        "windows: one the page sends somewhere later",
        w.is_some_and(|w| titled(&w, "tall later")),
    );
    let (got, w) = open(&t, "blob");
    let ok = got == "opened"
        && w.as_ref().is_some_and(|w| {
            let at = native::addresses(w).1;
            titled(w, "made")
                && at.starts_with("blob:http://127.0.0.1")
                && crate::url_util::whose(&at) == crate::url_util::whose(&p.url("127.0.0.1", ""))
        });
    if !ok {
        eprintln!(
            "     {got} {:?}",
            w.map(|w| crate::url_util::whose(&native::addresses(&w).1))
        );
    }
    p.check("windows: a page's own file, under its site's name", ok);
    let (got, w) = open(&t, "sized");
    let ok = got == "opened"
        && w.is_some_and(|w| titled(&w, "tall sized") && ask(&w, "!!opener") == "1");
    p.check("windows: one of a given size", ok);
    let (_, w) = open(&t, "ours");
    let ok = w.is_none() && WANTED.with(|w| w.borrow().len() == 1);
    p.check("windows: none for a page of Foxlite's", ok);
    let (got, w) = open(&t, "web");
    p.check(
        "windows: a web address is a tab's",
        got == "none" && w.is_none(),
    );
    // A script by itself.
    unsafe {
        let prefs: Retained<AnyObject> = msg_send![&*t.p.config, preferences];
        let _: () = msg_send![&*prefs, setJavaScriptCanOpenWindowsAutomatically: true];
    }
    t.load("/w/opener?none");
    OPENED.with(|o| o.borrow_mut().take());
    WANTED.with(|w| w.borrow_mut().clear());
    t.p.eval("setTimeout(() => { window.open(); window.open(URL.createObjectURL(new Blob(['x']))) }, 1500); 0");
    pause(2.2);
    let (asked, made) = (
        WANTED.with(|w| w.borrow().len()),
        OPENED.with(|o| o.borrow().is_some()),
    );
    p.check("windows: not for a script by itself", asked == 2 && !made);

    // A file from a pop-up.
    let (_, w) = open(&t, "sized");
    if let Some(w) = &w {
        ask(w, "location = '/w/csv'; 0");
        let ok = wait(5.0, || native::downloading("popup-7"))
            && wait(5.0, || !native::downloading("popup-7"));
        p.check(
            "windows: a file in one is saved",
            ok && title_of(w) == "tall sized",
        );
    }
    t.close();
}

/// A page's own Print button. (Counted instead of shown.)
fn printing(p: &mut Probe) {
    let jobs = || native_page::PRINTED.with(|n| n.replace(Some(0)).unwrap_or_default());
    let t = Tab::new(p, "tab-3");
    jobs();
    t.load("/w/receipt");
    let ask = |t: &Tab, js: &str| {
        t.p.eval(js);
        pause(0.6);
        jobs()
    };
    p.check("print: the page asks", ask(&t, "window.print(); 0") == 1);
    p.check(
        "print: or a frame of it",
        ask(&t, "frames[0].print(); 0") == 1,
    );
    let hide = |yes: bool| {
        let _: () = unsafe { msg_send![&*t.p.view, setHidden: yes] };
    };
    hide(true);
    p.check(
        "print: not a tab in the background",
        ask(&t, "window.print(); 0") == 0,
    );
    hide(false);
    let agent = AgentView::new(&t);
    p.check("print: nor an agent's", ask(&t, "window.print(); 0") == 0);
    drop(agent);
    p.check("print: (and again)", ask(&t, "window.print(); 0") == 1);
    native_page::PRINTED.with(|n| n.set(None));
    t.close();
}
