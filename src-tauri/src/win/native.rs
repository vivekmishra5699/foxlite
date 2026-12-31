//! `native` for Windows: its functions, most of them in modules of their
//! own.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{AppHandle, Webview};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::core::Interface;
use windows::Win32::UI::WindowsAndMessaging::{
    SetWindowPos, HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
};

use super::{
    adblock, closing, dialogs, downloads, find as finding, keys, nav, of, view, with, View, Wide,
};
use crate::blocklist::RuleSet;
use crate::native::{
    BlockerStatus, DownloadHooks, EditBookmarkDone, FindHook, KeyCapture, KeyHandler, NavHandler,
    PageHooks, StoreKind,
};

pub use super::nav::{comes_back, expect_app_load, owner_arrived, owner_follows, owner_goes};
pub use super::system::{
    clipboard_text, hour24, own_pid, phys_footprint, set_clipboard_text, system_dark,
    system_reduce_transparency,
};

// ---- navigation ------------------------------------------------------------------

pub fn observe_nav(webview: &Webview, handler: NavHandler) {
    if let Some(v) = of(webview) {
        nav::observe(&v, handler);
    }
}

pub fn reload(webview: &Webview) {
    nav::reload(webview, false);
}

pub fn reload_from_origin(webview: &Webview) -> bool {
    nav::reload(webview, true);
    true
}

pub fn error_page_in(label: &str) -> bool {
    view(label).is_some_and(|v| v.nav.own() == Some(nav::Own::Error))
}

/// The address of the page `webview` shows, from any thread.
pub fn page_url(webview: &Webview) -> Option<url::Url> {
    let (tx, rx) = std::sync::mpsc::channel();
    let one = webview.clone();
    with(webview, move |v| {
        let page = v.nav.page();
        // (The chrome's own isn't followed.)
        let page = if page.is_empty() {
            one.url().ok()
        } else {
            page.parse().ok()
        };
        let _ = tx.send(page);
    });
    rx.recv_timeout(std::time::Duration::from_secs(2)).ok()?
}

pub fn go_back(webview: &Webview) -> bool {
    of(webview).is_some_and(|v| nav::step(&v, false))
}

pub fn go_forward(webview: &Webview) -> bool {
    of(webview).is_some_and(|v| nav::step(&v, true))
}

pub fn page_list(webview: &Webview, forward: bool) -> Vec<(String, String)> {
    of(webview).map_or_else(Vec::new, |v| nav::page_list(&v, forward))
}

pub fn go_to_page(webview: &Webview, forward: bool, n: usize, url: String) {
    if let Some(v) = of(webview) {
        nav::go_to_page(&v, forward, n, &url);
    }
}

pub fn stop_loading(webview: &Webview) -> bool {
    of(webview).is_some_and(|v| {
        nav::stop(&v);
        true
    })
}

pub fn document_of(
    _webview: &Webview,
    _before: Option<&'static str>,
    url: &str,
) -> Option<&'static str> {
    crate::own_pages::page_at(url)
}

pub fn set_user_agent(webview: &Webview, ua: String) {
    with(webview, move |v| unsafe {
        let ua = if ua.is_empty() { usual_agent(v) } else { ua };
        let settings = v
            .core
            .Settings()
            .and_then(|s| s.cast::<ICoreWebView2Settings2>());
        if let Ok(s) = settings {
            let _ = s.SetUserAgent(Wide::new(&ua).p());
        }
    });
}

/// What this WebView2 calls itself.
fn usual_agent(v: &super::View) -> String {
    let version = super::text(|p| unsafe { v.env.BrowserVersionString(p) });
    let major = version.split('.').next().unwrap_or("120").to_string();
    format!(
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) \
         Chrome/{major}.0.0.0 Safari/537.36 Edg/{major}.0.0.0"
    )
}

// ---- the page's hooks ------------------------------------------------------------

thread_local! {
    static HOOKS: RefCell<Option<Rc<PageHooks>>> = const { RefCell::new(None) };
    static PIDS: RefCell<HashMap<String, i32>> = RefCell::new(HashMap::new());
    /// Every process of the engine's, with the tabs that have a frame in it.
    static ENGINE: RefCell<HashMap<i32, Vec<String>>> = RefCell::new(HashMap::new());
}

pub fn hooks() -> Option<Rc<PageHooks>> {
    HOOKS.with(|h| h.borrow().clone())
}

pub fn install_page_hooks(_chrome: Option<&Webview>, hooks: PageHooks) {
    HOOKS.with(|h| {
        let mut h = h.borrow_mut();
        if h.is_none() {
            *h = Some(Rc::new(hooks));
        }
    });
}

pub use super::menus::set_translate_hook;

pub fn register_popup(webview: &Webview, _label: &str) {
    of(webview);
}

pub fn enable_page_gestures(webview: &Webview) {
    with(webview, |v| unsafe {
        let Ok(settings) = v.core.Settings() else {
            return;
        };
        if let Ok(s) = settings.cast::<ICoreWebView2Settings6>() {
            let _ = s.SetIsSwipeNavigationEnabled(true);
        }
        if let Ok(s) = settings.cast::<ICoreWebView2Settings5>() {
            let _ = s.SetIsPinchZoomEnabled(true);
        }
        // (wry switches it off; it says where a link leads. Not in our own
        // pages: `nav::starting`.)
        let _ = settings.SetIsStatusBarEnabled(true);
        // Ctrl and the wheel: Foxlite has its own zoom, per site.
        let _ = settings.SetIsZoomControlEnabled(false);
        if let Ok(s) = settings.cast::<ICoreWebView2Settings4>() {
            // Foxlite keeps passwords itself.
            let _ = s.SetIsPasswordAutosaveEnabled(false);
            let _ = s.SetIsGeneralAutofillEnabled(false);
        }
    });
}

pub fn set_page_policies(webview: &Webview, block_popups: bool, fraud_warnings: bool) {
    with(webview, move |v| {
        v.block_popups.set(block_popups);
        let settings = unsafe { v.core.Settings() };
        if let Ok(s) = settings.and_then(|s| s.cast::<ICoreWebView2Settings8>()) {
            let _ = unsafe { s.SetIsReputationCheckingRequired(fraud_warnings) };
        }
    });
}

pub fn set_muted(webview: &Webview, muted: bool) {
    with(webview, move |v| {
        if let Some(core) = v.as_::<ICoreWebView2_8>() {
            let _ = unsafe { core.SetIsMuted(muted) };
        }
    });
}

/// (Chromium's own takes itself away.)
pub fn hide_status_bubble(_webview: &Webview) {}

pub fn show_certificate(webview: &Webview) -> bool {
    of(webview).is_some_and(|v| super::certificate::show(&v))
}

pub fn clear_site_data_for(webview: &Webview, host: String) {
    with(webview, move |v| super::privacy::clear_site(v, &host));
}

pub fn try_close(webview: &Webview) -> bool {
    closing::try_close(webview)
}

pub fn sheet_showing(webview: &Webview) -> bool {
    closing::asking(webview)
}

pub fn abort_sheets(webview: &Webview) {
    closing::abort(webview);
}

/// The web view is about to be closed.
pub fn forget(label: &str) {
    crate::own_pages::forget(label);
    super::permissions::forget(label);
    super::http_auth::left(label, true);
    super::full_screen::forget(label);
    crate::native_panel::forget(label);
    PIDS.with(|p| p.borrow_mut().remove(label));
    super::forget(label);
}

pub fn forget_window(_window: &tauri::Window, _labels: &[String]) {}

// ---- find ------------------------------------------------------------------------

pub fn set_find_hook(hook: FindHook) {
    finding::set_hook(hook);
}

pub fn find(webview: &Webview, query: String, backwards: bool) -> bool {
    finding::find(webview, &query, backwards)
}

pub fn find_done(webview: &Webview) {
    finding::done(webview);
}

// ---- windows and keys ------------------------------------------------------------

/// Paint `webview` over the others of its window.
pub fn give_keyboard(webview: &Webview) {
    with(webview, keys::give);
}

/// It is about to be hidden (`keys::let_go`).
pub fn let_go(webview: &Webview) {
    with(webview, |v| {
        keys::let_go(v);
        super::history::note_scroll(v);
    });
}

pub fn bring_to_front(webview: &Webview) {
    with(webview, |v| {
        let _ = unsafe {
            SetWindowPos(
                v.container(),
                Some(HWND_TOP),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
        };
    });
}

/// The window's own buttons (`frame`).
#[cfg(debug_assertions)]
pub fn traffic_lights_visible(window: &tauri::Window) -> bool {
    window.hwnd().is_ok_and(super::frame::buttons_shown)
}

pub fn install_key_monitor(handler: KeyHandler) {
    keys::install(handler);
}

pub fn set_switcher_keys(next: Option<(u16, usize)>, prev: Option<(u16, usize)>) {
    keys::set_switcher(next, prev);
}

pub fn set_key_capture(capture: Option<KeyCapture>) {
    keys::set_capture(capture);
}

pub fn key_capture_active() -> bool {
    keys::capturing()
}

// ---- developer tools (`tools` has them; these are about a Mac's) --------------------

pub fn install_inspector_dock(_webview: &Webview) {}
pub fn inspector_dock_follow(_webview: &Webview) {}
pub fn inspector_dock_reparent(_webview: &Webview) {}
pub fn inspector_dock_set_hidden(_webview: &Webview, _hidden: bool) {}

/// Developers may inspect Foxlite's own pages in debug builds. (A self-test
/// switches that off to see what a release does.)
pub static INSPECT_OURS: AtomicBool = AtomicBool::new(cfg!(debug_assertions));

/// Not for Foxlite's own pages.
pub fn allow_inspector(webview: &Webview, on: bool) {
    let ours = crate::own_pages::shown(webview.label()).is_some();
    let on = on && (!ours || INSPECT_OURS.load(Ordering::Relaxed));
    with(webview, move |v| set_inspectable(v, on));
}

/// One of Foxlite's own pages is about to load in `v`: tools that are open on
/// the page before must not get to see it.
pub(super) fn own_page_comes(v: &View) {
    if !INSPECT_OURS.load(Ordering::Relaxed) {
        set_inspectable(v, false);
    }
}

fn set_inspectable(v: &View, on: bool) {
    if let Ok(s) = unsafe { v.core.Settings() } {
        let _ = unsafe { s.SetAreDevToolsEnabled(on) };
    }
    if !on {
        super::tools::forbid(v);
    }
}

pub fn can_inspect(webview: &Webview) -> bool {
    of(webview).is_some_and(|v| {
        let settings = unsafe { v.core.Settings() };
        settings.is_ok_and(|s| super::flag(|p| unsafe { s.AreDevToolsEnabled(p) }))
    })
}

// ---- downloads --------------------------------------------------------------------

pub use super::downloads::{downloading, move_parked, park};

pub fn set_download_hooks(hooks: DownloadHooks) {
    downloads::set_hooks(hooks);
}

pub fn set_download_start_id(next: u64) {
    downloads::set_start_id(next);
}

pub fn start_download_in(label: &str, url: &str) {
    downloads::start_in(label, url);
}

pub fn retry_download(id: u64, url: &str, store: StoreKind) -> bool {
    downloads::retry(id, url, store)
}

pub fn cancel_download(id: u64) {
    downloads::cancel(id);
}

pub fn download_progress() -> Vec<(u64, i64, i64)> {
    downloads::progress()
}

pub fn forget_resume_data(id: u64) {
    downloads::forget(id);
}

// ---- dialogs ------------------------------------------------------------------------

fn as_text(p: std::path::PathBuf) -> String {
    p.to_string_lossy().into_owned()
}

pub fn choose_folder() -> Option<String> {
    dialogs::choose_folder().map(as_text)
}

pub fn save_file_dialog(name: &str) -> Option<String> {
    dialogs::save_file(None, std::path::Path::new(name)).map(as_text)
}

pub fn open_file_dialog(kinds: &[&str]) -> Option<String> {
    dialogs::open_file(kinds).map(as_text)
}

pub fn edit_bookmark_sheet(
    window: &tauri::Window,
    title: String,
    url: String,
    done: EditBookmarkDone,
) {
    let owner = window.hwnd().map_or(0, |h| h.0 as isize);
    super::in_background(
        move || {
            let owner = windows::Win32::Foundation::HWND(owner as *mut _);
            dialogs::edit_bookmark(owner, &title, &url)
        },
        done,
    );
}

/// Property lists are Safari's, on a Mac.
pub fn read_plist(_path: &std::path::Path) -> Option<serde_json::Value> {
    None
}

// ---- processes ----------------------------------------------------------------------

/// The process that runs `webview`'s page.
pub fn web_process_pid(webview: &Webview) -> Option<i32> {
    super::system::page_processes();
    PIDS.with(|p| p.borrow().get(webview.label()).copied())
}

pub fn note_processes(pages: HashMap<String, i32>, engine: HashMap<i32, Vec<String>>) {
    PIDS.with(|p| *p.borrow_mut() = pages);
    ENGINE.with(|e| *e.borrow_mut() = engine);
}

/// All of the engine's processes, as last heard.
pub fn engine_processes() -> Vec<i32> {
    ENGINE.with(|e| e.borrow().keys().copied().collect())
}

/// …each with the tabs that have a frame in it.
pub fn engine() -> Vec<(i32, Vec<String>)> {
    ENGINE.with(|e| e.borrow().iter().map(|(p, t)| (*p, t.clone())).collect())
}

/// Those with a frame of `label`'s page (another site's has its own).
pub fn frame_processes(label: &str) -> Vec<i32> {
    ENGINE.with(|e| {
        e.borrow()
            .iter()
            .filter(|(_, tabs)| tabs.iter().any(|t| t == label))
            .map(|(pid, _)| *pid)
            .collect()
    })
}

/// (wry closes a web view for good here: there is nothing to keep.)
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

// ---- ad and tracker blocking ----------------------------------------------------------

pub fn blocker_init(app: &AppHandle, set: RuleSet, on_ready: fn(&AppHandle)) {
    adblock::init(app, set, on_ready);
}

pub fn blocker_compile(identifier: &str, json: &str, done: Box<dyn FnOnce(Result<(), String>)>) {
    adblock::compile(identifier, json, done);
}

pub fn blocker_swap(
    app: &AppHandle,
    set: RuleSet,
    on_ready: fn(&AppHandle),
    done: Box<dyn FnOnce(bool)>,
) {
    done(adblock::swap(app, &set, on_ready));
}

pub fn blocker_remove(identifier: &str, n: usize) {
    adblock::remove(identifier, n);
}

pub fn blocker_status() -> BlockerStatus {
    adblock::status()
}

pub fn blocker_apply(webview: &Webview, enabled: HashSet<String>) {
    with(webview, move |v| adblock::apply(v, enabled));
}

// ---- for the self-tests ------------------------------------------------------------------

#[cfg(debug_assertions)]
pub use testing::*;

#[cfg(debug_assertions)]
mod testing {
    use super::*;
    use crate::win::{cdp, View};
    use serde_json::json;

    pub fn is_first_responder(webview: &Webview) -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
        use windows::Win32::UI::WindowsAndMessaging::IsChild;
        of(webview).is_some_and(|v| unsafe {
            let focus = GetFocus();
            focus == v.container() || IsChild(v.container(), focus).as_bool()
        })
    }

    pub fn end_sheet(webview: &Webview, ok: bool) -> bool {
        let up = closing::asking(webview);
        closing::answer(webview, ok);
        dialogs::press(webview.label(), ok);
        up
    }

    /// A real click at (x, y) of the page.
    pub fn send_click(w: &Webview, x: f64, y: f64, ctrl: bool, shift: bool, middle: bool) {
        let modifiers = i32::from(ctrl) * 2 + i32::from(shift) * 8;
        let button = if middle { "middle" } else { "left" };
        with(w, move |v| {
            let zoom = zoom_of(v);
            let (x, y) = (x * zoom, y * zoom);
            for what in ["mousePressed", "mouseReleased"] {
                cdp::tell(
                    v,
                    "Input.dispatchMouseEvent",
                    json!({ "type": what, "x": x, "y": y, "button": button,
                            "clickCount": 1, "modifiers": modifiers }),
                );
            }
        });
    }

    /// Point at the link, and ask for its menu.
    pub fn simulate_hover(w: &Webview, link: String) {
        super::super::menus::only_note();
        let find = format!(
            "(()=>{{const l=[...document.links],a=l.find((a)=>a.href==={})||l[0];\
             a?.scrollIntoView({{block:'center'}});const r=a?.getBoundingClientRect();\
             return r?[r.x+r.width/2,r.y+r.height/2]:null}})()",
            json!(link)
        );
        let view = w.clone();
        let _ = w.eval_with_callback(find, move |r| {
            let Ok([x, y]) = serde_json::from_str::<[f64; 2]>(&r) else {
                crate::dbg_log!("no link to point at: {r}");
                return;
            };
            crate::dbg_log!("pointing at {x}, {y}");
            with(&view, move |v| right_click(v, x, y));
        });
    }

    /// Ask for the menu of the page itself (a spot at its edge).
    pub fn open_context_menu(w: &Webview) {
        super::super::menus::only_note();
        with(w, |v| right_click(v, 4.0, 4.0));
    }

    fn right_click(v: &Rc<View>, x: f64, y: f64) {
        let zoom = zoom_of(v);
        for (what, button) in [
            ("mouseMoved", "none"),
            ("mousePressed", "right"),
            ("mouseReleased", "right"),
        ] {
            cdp::tell(
                v,
                "Input.dispatchMouseEvent",
                json!({ "type": what, "x": x * zoom, "y": y * zoom, "button": button,
                        "clickCount": 1 }),
            );
        }
    }

    /// (The protocol counts the points of the view, not the page's pixels.)
    fn zoom_of(v: &Rc<View>) -> f64 {
        crate::win::value(|p| unsafe { v.controller.ZoomFactor(p) })
    }

    /// What WebView2's own bubble says.
    pub fn bubble_text(w: &Webview) -> Option<String> {
        let v = of(w)?;
        let core = v.as_::<ICoreWebView2_12>()?;
        Some(crate::win::text(|p| unsafe { core.StatusBarText(p) }))
    }

    pub fn context_menu_titles(_w: &Webview) -> Vec<String> {
        super::super::menus::titles()
    }

    pub fn safe_browsing_warning_shown(_webview: &Webview) -> bool {
        false
    }

    pub fn store_of(webview: &Webview) -> StoreKind {
        of(webview).map_or_else(StoreKind::default, |v| StoreKind {
            private: v.private,
            id: v.store,
        })
    }
}
