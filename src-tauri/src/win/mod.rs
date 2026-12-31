//! Foxlite on Windows: WebView2 and Win32 behind the `native*` modules (on a
//! Mac those talk to WebKit and AppKit).
//!
//! Three rules hold everywhere in here:
//!
//!   - WebView2 lives on the main thread. Its objects are in [`VIEWS`], a
//!     thread-local, by web view label.
//!   - Nothing that waits may run inside one of WebView2's callbacks: making
//!     a web view, a dialog, a menu. WebView2 sends no event before the last
//!     one is dealt with, so waiting there is waiting for ever. Such work
//!     goes through [`later`].
//!   - No `RefCell` stays borrowed across a call into WebView2 or the app.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::{mpsc, Mutex, OnceLock};
use std::thread::ThreadId;
use std::time::Duration;

use tauri::{AppHandle, Webview};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2Controller, ICoreWebView2Environment,
};
use windows::core::{Interface, BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging as wm;

use crate::profiles::StoreId;

pub mod access;
mod adblock;
pub mod agent;
pub mod apps;
mod cdp;
mod certificate;
mod closing;
pub mod command;
pub mod corners;
pub mod dialogs;
pub mod downloads;
mod engine;
mod find;
mod fingerprint;
pub mod frame;
pub mod full_screen;
pub mod handover;
pub mod history;
pub mod http;
pub mod http_auth;
pub mod icons;
pub mod incoming;
pub mod keys;
pub mod links;
mod local_network;
pub mod memory;
pub mod menus;
pub mod native;
pub mod nav;
mod own_look;
pub mod page;
mod page_scripts;
mod pane;
pub mod panel;
pub mod permissions;
mod picture;
pub mod privacy;
pub mod processes;
mod requests;
pub mod secrets;
pub mod sheet;
pub mod split;
pub mod sqlite;
pub mod system;
mod tool_keys;
pub mod tools;
pub mod world;

/// What a web view is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Foxlite's own window contents (`chrome…`).
    Chrome,
    Tab,
    Popup,
}

/// A live web view.
pub struct View {
    pub label: String,
    pub kind: Kind,
    pub controller: ICoreWebView2Controller,
    pub core: ICoreWebView2,
    pub env: ICoreWebView2Environment,
    /// A private tab or its pop-up.
    pub private: bool,
    /// The profile's store (`None`: the built-in profile, or private).
    pub store: Option<StoreId>,
    pub nav: nav::Nav,
    pub blocker: adblock::Attached,
    pub scripts: page_scripts::Planted,
    pub world: world::World,
    pub find: find::Find,
    pub closing: closing::Closing,
    pub protection: fingerprint::Protection,
    pub memory: memory::Told,
    pub stage: handover::Stage,
    /// DevTools-protocol events with a listener on them.
    pub cdp: RefCell<HashSet<&'static str>>,
    /// Windows no click asked for don't open (Settings).
    pub block_popups: Cell<bool>,
}

impl View {
    /// `core` as a newer interface; `None` on a WebView2 without it.
    pub fn as_<I: Interface>(&self) -> Option<I> {
        self.core.cast().ok()
    }

    /// wry's window around the web view: the one that is moved, sized and
    /// stacked.
    pub fn container(&self) -> HWND {
        let mut hwnd = HWND::default();
        let _ = unsafe { self.controller.ParentWindow(&mut hwnd) };
        hwnd
    }

    /// Is it a tab an agent works in?
    pub fn is_agents(&self) -> bool {
        self.label.starts_with(crate::state::AGENT_LABEL_PREFIX)
    }

    /// Does the layout show it? (An agent's page may count as visible while
    /// it isn't: `agent::set_unthrottled`.)
    pub fn on_screen(&self) -> bool {
        self.is_laid_out() && flag(|p| unsafe { self.controller.IsVisible(p) })
    }

    fn is_laid_out(&self) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongW, GWL_STYLE, WS_VISIBLE};
        let style = unsafe { GetWindowLongW(self.container(), GWL_STYLE) } as u32;
        style & WS_VISIBLE.0 != 0
    }

    /// Does the layout show it, in a window that isn't minimised?
    pub fn is_shown(&self) -> bool {
        self.is_laid_out() && !system::shown_as(top_window(self)).0
    }
}

thread_local! {
    static VIEWS: RefCell<HashMap<String, Rc<View>>> = RefCell::new(HashMap::new());
    static LATER: RefCell<VecDeque<Box<dyn FnOnce()>>> = const { RefCell::new(VecDeque::new()) };
    static WAITING: RefCell<HashMap<u64, Box<dyn FnOnce()>>> = RefCell::new(HashMap::new());
    static WAIT_ID: Cell<u64> = const { Cell::new(0) };
    static MAIN: OnceCell<()> = const { OnceCell::new() };
}

type Job = Box<dyn FnOnce() + Send>;

static APP: OnceLock<AppHandle> = OnceLock::new();
static STARTED: OnceLock<std::time::Instant> = OnceLock::new();
/// Tells a Foxlite that the one before it had to start over.
const STARTED_OVER: &str = "FOXLITE_STARTED_OVER";
static OVER: OnceLock<bool> = OnceLock::new();
static MAIN_THREAD: OnceLock<ThreadId> = OnceLock::new();
static POST: OnceLock<Mutex<mpsc::Sender<Job>>> = OnceLock::new();

/// Setup, on the main thread, before the first window.
pub fn init(app: &AppHandle) {
    let _ = MAIN_THREAD.set(std::thread::current().id());
    let _ = APP.set(app.clone());
    let _ = STARTED.set(std::time::Instant::now());
    // (Not for the programs this one starts.)
    let _ = OVER.set(std::env::var_os(STARTED_OVER).is_some());
    std::env::remove_var(STARTED_OVER);
    keys::watch_queue();
    let (tx, rx) = mpsc::channel::<Job>();
    let _ = POST.set(Mutex::new(tx));
    let app = app.clone();
    let _ = std::thread::Builder::new()
        .name("foxlite-post".into())
        .spawn(move || {
            // From another thread, `run_on_main_thread` queues an event of
            // the main loop; on the main thread it would just run.
            for job in rx {
                if app.run_on_main_thread(job).is_err() {
                    return;
                }
            }
        });
}

/// Foxlite quits: let go, while there is still something to let go with, of
/// what Windows and WebView2 gave it. What is left for the end of the
/// process goes when the threads' own storage is half gone already.
pub fn leave() {
    adblock::leave();
    downloads::leave();
    permissions::leave();
    http_auth::leave();
    panel::leave();
    full_screen::leave();
    split::leave();
    corners::leave();
    frame::leave();
    tools::leave();
    handover::leave();
    drop(WAITING.take());
    drop(LATER.take());
    drop(VIEWS.take());
}

pub fn app() -> Option<&'static AppHandle> {
    APP.get()
}

/// How long Foxlite has been running.
pub fn up_for() -> Duration {
    STARTED.get().map_or(Duration::ZERO, |s| s.elapsed())
}

/// Is this the Foxlite that took over from one whose engine had stopped
/// (`nav::start_over`)?
pub fn started_over() -> bool {
    OVER.get().is_some_and(|o| *o)
}

pub fn is_main() -> bool {
    MAIN_THREAD.get() == Some(&std::thread::current().id())
}

/// Run `job` on the main thread in an event of its own, after those queued
/// before it.
pub fn post(job: impl FnOnce() + Send + 'static) {
    if let Some(tx) = POST.get() {
        let tx = tx.lock().unwrap_or_else(|e| e.into_inner());
        let _ = tx.send(Box::new(job));
    }
}

/// The same for the main thread's own things: once WebView2's callback (if
/// this is one) is over.
pub fn later(job: impl FnOnce() + 'static) {
    LATER.with(|l| l.borrow_mut().push_back(Box::new(job)));
    post(|| {
        let job = LATER.with(|l| l.borrow_mut().pop_front());
        if let Some(job) = job {
            job();
        }
    });
}

/// `later`, in `wait`.
pub fn after(wait: Duration, job: impl FnOnce() + 'static) {
    let id = WAIT_ID.with(|w| {
        w.set(w.get() + 1);
        w.get()
    });
    WAITING.with(|w| w.borrow_mut().insert(id, Box::new(job)));
    tauri::async_runtime::spawn_blocking(move || {
        std::thread::sleep(wait);
        post(move || {
            let job = WAITING.with(|w| w.borrow_mut().remove(&id));
            if let Some(job) = job {
                job();
            }
        });
    });
}

/// Do `work` on a thread of its own, then `then` with what came of it, here.
pub fn in_background<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    then: impl FnOnce(T) + 'static,
) {
    let id = WAIT_ID.with(|w| {
        w.set(w.get() + 1);
        w.get()
    });
    let result = std::sync::Arc::new(Mutex::new(None));
    let slot = result.clone();
    let finish = move || {
        let r = result.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(r) = r {
            then(r);
        }
    };
    WAITING.with(|w| w.borrow_mut().insert(id, Box::new(finish)));
    let _ = std::thread::Builder::new()
        .name("foxlite-work".into())
        .spawn(move || {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(work());
            post(move || {
                let job = WAITING.with(|w| w.borrow_mut().remove(&id));
                if let Some(job) = job {
                    job();
                }
            });
        });
}

fn kind_of(label: &str) -> Kind {
    if label.starts_with(crate::tabs::POPUP_PREFIX) {
        Kind::Popup
    } else if crate::state::is_tab_label(label)
        || label.starts_with(crate::state::AGENT_LABEL_PREFIX)
    {
        Kind::Tab
    } else {
        Kind::Chrome
    }
}

/// The view with this label, if Foxlite has seen it (`of` finds the rest).
pub fn view(label: &str) -> Option<Rc<View>> {
    VIEWS.with(|v| v.borrow().get(label).cloned())
}

/// All of them.
pub fn views() -> Vec<Rc<View>> {
    VIEWS.with(|v| v.borrow().values().cloned().collect())
}

/// The view behind `webview` (main thread).
pub fn of(webview: &Webview) -> Option<Rc<View>> {
    if !is_main() {
        crate::dbg_log!("web view {} asked for off the main thread", webview.label());
        return None;
    }
    let label = webview.label();
    if let Some(v) = view(label) {
        return Some(v);
    }
    let (controller, env) = parts(webview)?;
    let core = unsafe { controller.CoreWebView2() }.ok()?;
    let kind = kind_of(label);
    let private = privacy::in_private(&core);
    let store = (!private).then(|| store_of(&env)).flatten();
    let view = Rc::new(View {
        label: label.to_string(),
        kind,
        controller,
        core,
        env,
        private,
        store,
        nav: Default::default(),
        blocker: Default::default(),
        scripts: Default::default(),
        world: Default::default(),
        find: Default::default(),
        closing: Default::default(),
        protection: Default::default(),
        memory: Default::default(),
        stage: Default::default(),
        cdp: Default::default(),
        block_popups: Cell::new(true),
    });
    VIEWS.with(|v| v.borrow_mut().insert(label.to_string(), view.clone()));
    attach(&view);
    Some(view)
}

/// Tauri runs `with_webview`'s closure at once on the main thread; it only
/// asks for `Send` because it may be called from elsewhere.
fn parts(webview: &Webview) -> Option<(ICoreWebView2Controller, ICoreWebView2Environment)> {
    struct Slot(Rc<RefCell<Option<(ICoreWebView2Controller, ICoreWebView2Environment)>>>);
    // Safety: made, filled and read on the main thread (`of` checks).
    unsafe impl Send for Slot {}
    let found = Rc::new(RefCell::new(None));
    let slot = Slot(found.clone());
    webview
        .with_webview(move |w| {
            let slot = slot;
            *slot.0.borrow_mut() = Some((w.controller(), w.environment()));
        })
        .ok()?;
    let parts = found.borrow_mut().take();
    parts
}

/// Everything Foxlite listens for in every web view. Before its first page:
/// that load was asked for a moment ago, and its events come from the loop.
fn attach(view: &Rc<View>) {
    keys::attach(view);
    nav::watch_processes(view);
    if view.kind == Kind::Chrome {
        see_through(view.container());
        return;
    }
    nav::attach(view);
    world::listen(view);
    requests::attach(view);
    adblock::attach(view);
    links::attach(view);
    permissions::attach(view);
    downloads::attach(view);
    menus::attach(view);
    closing::attach(view);
    http_auth::attach(view);
    split::attach(view);
}

/// The chrome is over the page while a list or a panel is open, and there is
/// nothing in most of it. Without this, Windows leaves out what our own
/// windows draw below it: the page's round corners, a split's ring. (It is
/// about painting only: the mouse goes where it went.)
fn see_through(chrome: HWND) {
    use wm::{GWL_EXSTYLE, WS_EX_TRANSPARENT};
    let ex = window_long(chrome, GWL_EXSTYLE) | WS_EX_TRANSPARENT.0 as isize;
    set_window_long(chrome, GWL_EXSTYLE, ex);
}

/// What Windows keeps with a window: a style, or something of our own. (On
/// 32-bit Windows these calls take another type.)
pub fn window_long(hwnd: HWND, what: wm::WINDOW_LONG_PTR_INDEX) -> isize {
    unsafe { wm::GetWindowLongPtrW(hwnd, what) as _ }
}

pub fn set_window_long(hwnd: HWND, what: wm::WINDOW_LONG_PTR_INDEX, to: isize) {
    unsafe { wm::SetWindowLongPtrW(hwnd, what, to as _) };
}

/// The web view is gone.
pub fn forget(label: &str) {
    VIEWS.with(|v| v.borrow_mut().remove(label));
}

/// Do `f` with the view behind `webview`: at once on the main thread, else
/// there as soon as it gets to it.
pub fn with(webview: &Webview, f: impl FnOnce(&Rc<View>) + Send + 'static) {
    if is_main() {
        if let Some(v) = of(webview) {
            f(&v);
        }
        return;
    }
    let webview = webview.clone();
    post(move || {
        if let Some(v) = of(&webview) {
            f(&v);
        }
    });
}

/// "Downloads are still running": `done` gets whether to quit.
pub fn ask_to_quit(owner: HWND, title: &str, text: &str, done: impl FnOnce(bool) + 'static) {
    let question = dialogs::Question {
        label: "quit".into(),
        title: title.into(),
        text: text.into(),
        yes: "Quit".into(),
        no: "Cancel".into(),
        tick: None,
    };
    dialogs::ask(owner, question, move |said| done(said.yes));
}

// ---- profiles: one folder each -------------------------------------------------
// WebView2 keeps the data of all web views with the same user data folder
// together. wry pays no attention to `data_store_identifier` here, so without
// a folder of its own a profile would share the cookies and logins of all.

/// The folder of a profile's browsing data (`None`: the built-in profile's).
pub fn data_folder(app: &AppHandle, store: Option<StoreId>) -> std::path::PathBuf {
    let root = crate::store::local_data_dir(app).join("web");
    match store {
        None => root.join("default"),
        Some(id) => root.join(folder_name(id)),
    }
}

pub fn folder_name(id: StoreId) -> String {
    id.iter().map(|b| format!("{b:02x}")).collect()
}

/// The data folder a web view was made with.
fn folder_of(env: &ICoreWebView2Environment) -> String {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Environment7;
    let env = env.cast::<ICoreWebView2Environment7>().ok();
    env.map(|e| text(|p| unsafe { e.UserDataFolder(p) }))
        .unwrap_or_default()
}

/// Is `webview`, a private one, the last of its session? (All private web
/// views of a data folder share one: what is cleared for one is gone for
/// all.)
pub fn last_of_session(webview: &Webview) -> bool {
    let Some(v) = of(webview) else {
        return true;
    };
    let folder = folder_of(&v.env);
    let same = |o: &Rc<View>| o.label != v.label && o.private && folder_of(&o.env) == folder;
    !views().iter().any(same)
}

/// Whose folder this one is.
fn store_of(env: &ICoreWebView2Environment) -> Option<StoreId> {
    let folder = folder_of(env);
    let name = std::path::Path::new(&folder).file_name()?.to_str()?;
    if name.len() != 32 {
        return None;
    }
    let mut id = [0u8; 16];
    for (i, b) in id.iter_mut().enumerate() {
        *b = u8::from_str_radix(name.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(id)
}

/// What WebView2's browser processes are started with. The same for every
/// web view: one that asks for something else can't join the others on the
/// same data folder. (wry's own default would also switch SmartScreen off;
/// that is a setting of Foxlite's, `native::set_page_policies`.)
///
/// No back/forward cache: a page that Back brings to life again without
/// loading it wouldn't be told apart from what its address says
/// (`own_pages`).
///
/// No cookies for the frames and pictures of other sites, as WebKit has it:
/// the switch is named after Chromium's own test of a web without them.
///
/// No rubber band where a page ends: what shows beyond it is white, however
/// dark the page is.
///
/// For less memory, tabs of the same site share a process (different sites
/// never do, and neither do profiles, private tabs and agents' tabs). V8's
/// own switches for it (`--memory-saver-mode`, `--optimize-for-size`) aren't
/// here: they save next to nothing, and scripts get 10 to 20% slower.
const BROWSER_ARGS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI,BackForwardCache,msEdgeEnableNurturingFramework,\
     ElasticOverscroll \
     --test-third-party-cookie-phaseout \
     --disable-background-networking --no-first-run \
     --process-per-site";

/// For a headless Foxlite. Without the graphics card it takes 20 MB less, and
/// pictures are the same on every computer (WebGL works, only slower); there
/// are no scroll bars in them. And the page nobody sees is what it is there
/// for: as one in the background it would get the lowest priority, and on a
/// busy computer hardly run at all, not even to its end.
const HEADLESS_ARGS: &str = " --mute-audio --disable-gpu --hide-scrollbars \
     --disable-renderer-backgrounding --disable-backgrounding-occluded-windows \
     --disable-background-timer-throttling";

/// Windows 11's slim scroll bars, over the page. (All web views of a profile
/// need the same, like the arguments; WebView2 before 125 has its usual ones.)
pub const SCROLL_BARS: tauri::webview::ScrollBarStyle =
    tauri::webview::ScrollBarStyle::FluentOverlay;

/// `BROWSER_ARGS`, and what Settings adds. It stays as it was when Foxlite
/// started, for the reason above.
pub fn browser_args(app: &AppHandle) -> &'static str {
    static ARGS: OnceLock<String> = OnceLock::new();
    ARGS.get_or_init(|| {
        let accelerated = crate::store::lock(app).settings.graphics_acceleration;
        // (3D and video stay with the graphics card: many pages with a map
        // or a game don't work without it.)
        let more = if accelerated {
            ""
        } else {
            " --disable-gpu-compositing"
        };
        let unseen = if crate::headless::active() {
            HEADLESS_ARGS
        } else {
            ""
        };
        format!("{BROWSER_ARGS}{more}{unseen}")
    })
}

// ---- small helpers -------------------------------------------------------------

/// A string WebView2 hands out.
pub fn text(get: impl FnOnce(*mut PWSTR) -> windows::core::Result<()>) -> String {
    let mut p = PWSTR::null();
    match get(&mut p) {
        Ok(()) => webview2_com::take_pwstr(p),
        Err(_) => String::new(),
    }
}

/// A yes or no; no if it can't say.
pub fn flag(get: impl FnOnce(*mut BOOL) -> windows::core::Result<()>) -> bool {
    let mut b = BOOL::default();
    get(&mut b).is_ok() && b.as_bool()
}

/// Any other small value.
pub fn value<T: Default>(get: impl FnOnce(*mut T) -> windows::core::Result<()>) -> T {
    let mut v = T::default();
    match get(&mut v) {
        Ok(()) => v,
        Err(_) => T::default(),
    }
}

/// A string for Windows, kept alive as long as this.
pub struct Wide(Vec<u16>);

impl Wide {
    pub fn new(s: &str) -> Wide {
        Wide(s.encode_utf16().chain(Some(0)).collect())
    }

    pub fn path(p: &std::path::Path) -> Wide {
        use std::os::windows::ffi::OsStrExt;
        Wide(p.as_os_str().encode_wide().chain(Some(0)).collect())
    }

    pub fn p(&self) -> PCWSTR {
        PCWSTR(self.0.as_ptr())
    }

    /// Without the end mark.
    pub fn units(&self) -> &[u16] {
        &self.0[..self.0.len() - 1]
    }
}

/// Everything in `stream`, from its start.
pub fn read_all(stream: &windows::Win32::System::Com::IStream) -> windows::core::Result<Vec<u8>> {
    use windows::Win32::System::Com::{STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET};
    unsafe {
        let mut about = STATSTG::default();
        stream.Stat(&mut about, STATFLAG_NONAME)?;
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut out = vec![0u8; about.cbSize as usize];
        let mut have = 0;
        // (It may come in parts.)
        while have < out.len() {
            let mut got = 0;
            let to = &mut out[have..];
            let room = to.len() as u32;
            stream
                .Read(to.as_mut_ptr().cast(), room, Some(&mut got))
                .ok()?;
            if got == 0 {
                break;
            }
            have += got as usize;
        }
        out.truncate(have);
        Ok(out)
    }
}

/// The browser window (a top-level one) `webview` is in.
pub fn top_window(view: &View) -> HWND {
    use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GA_ROOT};
    unsafe { GetAncestor(view.container(), GA_ROOT) }
}

/// Physical pixels per logical one in this window.
pub fn scale_of(hwnd: HWND) -> f64 {
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) };
    match dpi {
        0 => 1.0,
        d => f64::from(d) / 96.0,
    }
}
