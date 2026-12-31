//! What a tab is doing: where it is going, what page is there, how far it
//! is, what went wrong. WebView2 tells it in events
//! (NavigationStarting → SourceChanged → ContentLoading → HistoryChanged →
//! DOMContentLoaded → NavigationCompleted), which are put together here into
//! what `native::NavState` and `tabs::on_page_loaded` are on a Mac.
//!
//! Foxlite's own pages about an address (it can't be opened, it has no
//! secure connection) are served as the answer of that address
//! ([`serve`], `requests.rs`): so the address bar and the list of pages keep
//! it, Reload tries it again and Back leads to the page before.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::json;
use tauri::Webview;
use url::Url;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    ContentLoadingEventHandler, DOMContentLoadedEventHandler, HistoryChangedEventHandler,
    IsDocumentPlayingAudioChangedEventHandler, IsMutedChangedEventHandler,
    NavigationCompletedEventHandler, NavigationStartingEventHandler, ProcessFailedEventHandler,
    ServerCertificateErrorDetectedEventHandler, SourceChangedEventHandler,
};
use windows::core::{w, Interface};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK};

use super::history::{self, Rebuild};
use super::{
    adblock, after, cdp, flag, http_auth, later, page_scripts, text, value, view, Kind, View, Wide,
};
use crate::error_page::{self, Problem};
use crate::https_first::{NavCheck, NavKind};
use crate::native::{NavHandler, NavState};
use crate::url_util::{self, AppNav};

/// A page came up (`false`) or is all there (`true`): (which, its address).
pub type PageHandler = Box<dyn Fn(bool, &str)>;

#[derive(Default)]
pub struct Nav(RefCell<State>);

#[derive(Default)]
struct State {
    on_state: Option<Rc<NavHandler>>,
    on_page: Option<Rc<PageHandler>>,
    /// The address of the page on screen ("": nothing yet).
    page: String,
    /// What `page` was in the last state told.
    told_page: String,
    /// The load on its way.
    going: Option<Going>,
    /// One that came before the block lists were read: it starts over.
    put_off: Option<(u64, String)>,
    /// The web view's first load.
    first: Option<u64>,
    /// A page has come up in it since.
    settled: bool,
    /// Who started the latest load (kept after it: a page of its own making
    /// is told by it).
    start: Option<Start>,
    /// The next page is one the owner asked for.
    owner: bool,
    progress: f64,
    can_back: bool,
    can_forward: bool,
    audible: bool,
    /// Which of Foxlite's pages about an address is on screen.
    own: Option<Own>,
    /// The one that is to be the answer of the next request for `at`.
    next: Option<Serve>,
    /// An address failed and the page about it is on its way.
    error_comes: Option<String>,
    /// The address whose load failed and left WebView2's empty page there.
    broken: Option<String>,
    /// Back / Forward by the owner's button or key: the next such load.
    owner_steps: Option<Instant>,
    /// (list of pages, where in it)
    list: (Vec<Entry>, usize),
    /// The tab slept: it goes through its old addresses (`history.rs`), and
    /// hears nothing of that.
    rebuild: Option<Rebuild>,
    /// How far a page is scrolled (its address), and is to be.
    scrolled: Option<(String, (f64, f64))>,
    scroll_to: Option<(String, (f64, f64))>,
    /// The page wants a name and password: (its address, a proxy asks).
    asked_for: Option<(String, bool)>,
    /// They were given: WebView2 loads the page again.
    signs_in: bool,
    /// The view of a tab that wakes: WebView2 has put an empty page in its
    /// list for the load that woke it.
    woke: bool,
}

#[derive(Clone, Default)]
struct Entry {
    id: i64,
    url: String,
    title: String,
}

struct Going {
    id: u64,
    url: String,
    /// Its document is there.
    came: bool,
    /// … but it is WebView2's empty one for a load that failed.
    failed: bool,
    /// Which of our pages answers it.
    own: Option<Own>,
    /// It took longer than it may.
    timed_out: bool,
    /// What is wrong with the site's certificate. (WebView2 then says no
    /// more than that the load was broken off.)
    certificate: Option<COREWEBVIEW2_WEB_ERROR_STATUS>,
    /// An agent's load that Foxlite refused: what WebKit's error is called.
    refused: Option<isize>,
}

/// The latest main-frame load of a tab (see `native.rs` for a Mac).
#[derive(Clone)]
struct Start {
    to: String,
    by_page: bool,
    user: bool,
    again: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Own {
    /// An address that can't be opened.
    Error,
    /// HTTPS-first's question.
    Question,
}

struct Serve {
    /// The address asked for.
    at: String,
    html: String,
    kind: Own,
    since: Instant,
}

struct Announced {
    label: String,
    start: Start,
    at: Instant,
}

/// The load an announcement is about follows at once (`native.rs`).
const ANNOUNCED: Duration = Duration::from_secs(3);

static OWNER_GOES: Mutex<Vec<Announced>> = Mutex::new(Vec::new());
/// (tab, page of ours Foxlite is loading there itself, when)
static EXPECTED: Mutex<Vec<(String, String, Instant)>> = Mutex::new(Vec::new());

// ---- who started a load --------------------------------------------------------

fn announce(label: &str, to: &str, by_page: bool, again: bool) {
    let mut goes = OWNER_GOES.lock().unwrap_or_else(|e| e.into_inner());
    goes.retain(|a| a.label != label);
    goes.push(Announced {
        label: label.to_string(),
        start: Start {
            to: to.to_string(),
            by_page,
            user: true,
            again,
        },
        at: Instant::now(),
    });
}

pub fn owner_goes(label: &str, to: &str) {
    announce(label, to, false, false);
}

pub fn owner_follows(label: &str, to: &str) {
    announce(label, to, true, false);
}

pub fn comes_back(label: &str, to: &str) {
    announce(label, to, false, true);
}

pub fn owner_arrived(label: &str) -> bool {
    view(label).is_some_and(|v| std::mem::take(&mut v.nav.0.borrow_mut().owner))
}

/// The next load of `label` is its latest again, at another address.
pub fn repeat_start(label: &str, to: &str) {
    let start = view(label).and_then(|v| v.nav.0.borrow().start.clone());
    let start = match start {
        Some(s) => Start {
            to: to.to_string(),
            ..s
        },
        None => Start {
            to: to.to_string(),
            by_page: false,
            user: true,
            again: false,
        },
    };
    let mut goes = OWNER_GOES.lock().unwrap_or_else(|e| e.into_inner());
    goes.retain(|a| a.label != label);
    goes.push(Announced {
        label: label.to_string(),
        start,
        at: Instant::now(),
    });
}

/// Was the latest load the owner's doing?
pub fn owner_started(label: &str) -> bool {
    view(label).is_none_or(|v| v.nav.0.borrow().start.as_ref().is_none_or(|s| s.user))
}

/// Foxlite is about to load one of its own pages in this tab.
pub fn expect_app_load(label: &str, url: &Url) {
    let mut expected = EXPECTED.lock().unwrap_or_else(|e| e.into_inner());
    expected.retain(|(l, _, at)| l != label && at.elapsed() < ANNOUNCED);
    expected.push((label.to_string(), url.to_string(), Instant::now()));
}

fn expected(label: &str, url: &str) -> bool {
    let mut expected = EXPECTED.lock().unwrap_or_else(|e| e.into_inner());
    expected.retain(|(_, _, at)| at.elapsed() < ANNOUNCED);
    let at = expected.iter().position(|(l, u, _)| l == label && u == url);
    at.map(|i| expected.remove(i)).is_some()
}

/// Is this address one of the app's own: its pages, its commands, the
/// wallpaper?
pub fn is_app_address(url: &str) -> bool {
    let Ok(u) = Url::parse(url) else {
        return false;
    };
    url_util::is_app_scheme(u.scheme())
        || (matches!(u.scheme(), "http" | "https")
            && u.host_str()
                .and_then(|h| h.strip_suffix(".localhost"))
                .is_some_and(url_util::is_app_scheme))
}

// ---- telling the app -------------------------------------------------------------

/// (`agents`: they wait for their clicks to go somewhere, and hear where at
/// once.)
fn state_of(s: &State, agents: bool) -> NavState {
    let going = s.going.as_ref();
    let nothing_there = s.page.is_empty() || url_util::is_internal(&s.page);
    // Only where the owner asked to go shows before it is there: the old
    // page is still on screen and could pass for the new one.
    let url = match (going, &s.error_comes) {
        (Some(g), _) if agents && !g.came => g.url.clone(),
        (_, Some(url)) if nothing_there || s.start.as_ref().is_some_and(|x| !x.by_page) => {
            url.clone()
        }
        (Some(g), _) if g.came => s.page.clone(),
        (Some(g), _) if nothing_there => g.url.clone(),
        (Some(_), _) => match &s.start {
            Some(start) if !start.by_page => start.to.clone(),
            _ => s.page.clone(),
        },
        _ => s.page.clone(),
    };
    NavState {
        url,
        page: s.page.clone(),
        page_before: (s.told_page != s.page).then(|| s.told_page.clone()),
        can_back: s.can_back,
        can_forward: s.can_forward,
        loading: going.is_some() || s.error_comes.is_some(),
        progress: if going.is_some() { s.progress } else { 1.0 },
        // Chromium shows no page over https with scripts or frames from an
        // insecure address, and fetches its images over https.
        secure_content: true,
        audible: s.audible,
        failed: s.own == Some(Own::Error),
    }
}

/// Tell the tab how things are.
fn tell(v: &Rc<View>) {
    let (state, handler) = {
        let mut s = v.nav.0.borrow_mut();
        if s.rebuild.is_some() {
            return;
        }
        let state = state_of(&s, v.is_agents());
        s.told_page = s.page.clone();
        (state, s.on_state.clone())
    };
    if let Some(h) = handler {
        h(state);
    }
}

fn tell_page(v: &Rc<View>, finished: bool) {
    let (page, handler) = {
        let s = v.nav.0.borrow();
        (s.page.clone(), s.on_page.clone())
    };
    if let (Some(h), false) = (handler, page.is_empty()) {
        h(finished, &page);
    }
}

pub fn observe(v: &Rc<View>, handler: NavHandler) {
    v.nav.0.borrow_mut().on_state = Some(Rc::new(handler));
}

/// What Tauri's `on_page_load` is on a Mac: there it is WebKit's commit;
/// here wry would also report WebView2's empty page for a failed load.
pub fn on_page(v: &Rc<View>, handler: PageHandler) {
    v.nav.0.borrow_mut().on_page = Some(Rc::new(handler));
}

impl Nav {
    /// The address of the page on screen.
    pub fn page(&self) -> String {
        self.0.borrow().page.clone()
    }

    pub fn is_loading(&self) -> bool {
        self.0.borrow().going.is_some()
    }

    pub fn audible(&self) -> bool {
        self.0.borrow().audible
    }

    pub fn own(&self) -> Option<Own> {
        self.0.borrow().own
    }

    /// Nothing has come up in it yet.
    pub fn is_blank(&self) -> bool {
        let s = self.0.borrow();
        s.page.is_empty() || s.page == "about:blank"
    }

    /// The load on its way that has no page yet: where to.
    pub fn heading(&self) -> Option<String> {
        let s = self.0.borrow();
        s.going.as_ref().filter(|g| !g.came).map(|g| g.url.clone())
    }

    /// Is `url` the one on its way (its answer has come)?
    pub fn answered(&self, url: &str) -> bool {
        let s = self.0.borrow();
        let going = s.going.as_ref().filter(|g| !g.came && g.own.is_none());
        going.is_some_and(|g| same(&g.url, url))
    }

    /// The agent's load on its way is refused: it is a file to save, or
    /// (`blocked`) on a block list.
    pub fn refuse(&self, blocked: bool) {
        if let Some(g) = self.0.borrow_mut().going.as_mut() {
            g.refused = Some(if blocked { 104 } else { 102 });
        }
    }

    /// The list of pages, (address, title) each, and which one is on screen.
    pub fn pages(&self) -> (Vec<(String, String)>, usize) {
        let s = self.0.borrow();
        let (list, at) = &s.list;
        let pair = |e: &Entry| (e.url.clone(), e.title.clone());
        (list.iter().map(pair).collect(), *at)
    }

    /// How far the page on screen was scrolled when it was hidden.
    pub fn scrolled(&self) -> Option<(f64, f64)> {
        let s = self.0.borrow();
        let (page, at) = s.scrolled.as_ref()?;
        (*page == s.page && *at != (0.0, 0.0)).then_some(*at)
    }

    pub fn note_scroll(&self, page: &str, at: (f64, f64)) {
        self.0.borrow_mut().scrolled = Some((page.to_string(), at));
    }

    /// Scroll there once `page` is up.
    pub fn scroll_to(&self, page: &str, at: Option<(f64, f64)>) {
        self.0.borrow_mut().scroll_to = at.map(|at| (page.to_string(), at));
    }

    /// The next page is the first: Back doesn't lead to one before it.
    pub fn is_first(&self) {
        self.0.borrow_mut().woke = true;
    }

    pub fn rebuild(&self, r: Rebuild) {
        self.0.borrow_mut().rebuild = Some(r);
    }

    /// Do `f` with the way through the old addresses, if one is under way.
    pub fn rebuilding<T>(&self, f: impl FnOnce(&mut Rebuild) -> T) -> Option<T> {
        self.0.borrow_mut().rebuild.as_mut().map(f)
    }

    /// The tab has its list again, or goes elsewhere.
    pub fn rebuilt(&self) {
        self.0.borrow_mut().rebuild = None;
    }

    /// The page that wants a name and password: (its address, a proxy asks).
    pub fn asked_for(&self) -> Option<(String, bool)> {
        self.0.borrow().asked_for.clone()
    }

    /// It gets them.
    pub fn signs_in(&self) {
        self.0.borrow_mut().signs_in = true;
    }

    /// One of our pages that answers this request, if it is time for one.
    pub fn take_answer(&self, url: &str) -> Option<String> {
        let mut s = self.0.borrow_mut();
        // (Not the request of a load that was called off for it: a site that
        // leads from https back to http asks for that very address.)
        let its_load = s.going.as_ref().is_some_and(|g| g.own.is_some() && !g.came);
        let ours = its_load && s.next.as_ref().is_some_and(|n| same(&n.at, url));
        if !ours {
            return None;
        }
        s.next.take().map(|n| n.html)
    }

    /// The document asked for is on a block list: its answer is our page
    /// that says so.
    pub fn blocked(&self, url: &str) -> Option<String> {
        let mut s = self.0.borrow_mut();
        let g = s.going.as_mut().filter(|g| same(&g.url, url) && !g.came)?;
        g.own = Some(Own::Error);
        Some(error_page::html(Problem::Blocked, url))
    }
}

/// The same address, whatever follows `#`.
pub(super) fn same(a: &str, b: &str) -> bool {
    let bare = |u: &str| u.split('#').next().unwrap_or_default().to_string();
    bare(a) == bare(b)
}

// ---- events -----------------------------------------------------------------------

pub fn attach(v: &Rc<View>) {
    unsafe { handlers(v) }.unwrap_or_else(|e| {
        crate::dbg_log!("navigation events of {}: {e}", v.label);
    });
}

unsafe fn handlers(v: &Rc<View>) -> windows::core::Result<()> {
    let core = &v.core;
    let mut token = 0;
    // (Ours says more, and keeps the address.)
    core.Settings()?.SetIsBuiltInErrorPageEnabled(false)?;

    let label = v.label.clone();
    core.add_NavigationStarting(
        &NavigationStartingEventHandler::create(Box::new(move |_, args| {
            if let (Some(v), Some(args)) = (view(&label), args) {
                starting(&v, &args);
            }
            Ok(())
        })),
        &mut token,
    )?;
    let label = v.label.clone();
    core.add_FrameNavigationStarting(
        &NavigationStartingEventHandler::create(Box::new(move |_, args| {
            if let (Some(v), Some(args)) = (view(&label), args) {
                frame_starting(&v, &args);
            }
            Ok(())
        })),
        &mut token,
    )?;
    let label = v.label.clone();
    core.add_SourceChanged(
        &SourceChangedEventHandler::create(Box::new(move |_, args| {
            if let (Some(v), Some(args)) = (view(&label), args) {
                // (A new document's address counts once it is there:
                // `loading`.)
                if !flag(|p| args.IsNewDocument(p)) {
                    moved_within(&v);
                }
            }
            Ok(())
        })),
        &mut token,
    )?;
    let label = v.label.clone();
    core.add_ContentLoading(
        &ContentLoadingEventHandler::create(Box::new(move |_, args| {
            if let (Some(v), Some(args)) = (view(&label), args) {
                let id = value(|p| args.NavigationId(p));
                came(&v, id, flag(|p| args.IsErrorPage(p)));
            }
            Ok(())
        })),
        &mut token,
    )?;
    let label = v.label.clone();
    core.add_HistoryChanged(
        &HistoryChangedEventHandler::create(Box::new(move |_, _| {
            if let Some(v) = view(&label) {
                history_changed(&v);
            }
            Ok(())
        })),
        &mut token,
    )?;
    let label = v.label.clone();
    v.as_::<ICoreWebView2_2>()
        .ok_or(windows::Win32::Foundation::E_NOINTERFACE)?
        .add_DOMContentLoaded(
            &DOMContentLoadedEventHandler::create(Box::new(move |_, _| {
                if let Some(v) = view(&label) {
                    v.nav.0.borrow_mut().progress = 0.8;
                    tell(&v);
                    scroll_back(&v, false);
                }
                Ok(())
            })),
            &mut token,
        )?;
    let label = v.label.clone();
    core.add_NavigationCompleted(
        &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
            if let (Some(v), Some(args)) = (view(&label), args) {
                let id = value(|p| args.NavigationId(p));
                let ok = flag(|p| args.IsSuccess(p));
                let status = value(|p| args.WebErrorStatus(p));
                completed(&v, id, ok, status);
            }
            Ok(())
        })),
        &mut token,
    )?;
    if let Some(core) = v.as_::<ICoreWebView2_8>() {
        let changed = |label: String| {
            move || {
                if let Some(v) = view(&label) {
                    let playing = v.as_::<ICoreWebView2_8>().is_some_and(|c| {
                        // (A muted one still counts as playing: its speaker
                        // is how it is unmuted.)
                        flag(|p| c.IsDocumentPlayingAudio(p))
                    });
                    v.nav.0.borrow_mut().audible = playing;
                    super::memory::check(&v);
                    tell(&v);
                }
            }
        };
        let f = changed(v.label.clone());
        core.add_IsDocumentPlayingAudioChanged(
            &IsDocumentPlayingAudioChangedEventHandler::create(Box::new(move |_, _| {
                f();
                Ok(())
            })),
            &mut token,
        )?;
        let f = changed(v.label.clone());
        core.add_IsMutedChanged(
            &IsMutedChangedEventHandler::create(Box::new(move |_, _| {
                f();
                Ok(())
            })),
            &mut token,
        )?;
    }
    if let Some(core) = v.as_::<ICoreWebView2_14>() {
        // A bad certificate ends the load (WebView2 would show a page of its
        // own that leads on to the site); ours says what it means.
        let label = v.label.clone();
        core.add_ServerCertificateErrorDetected(
            &ServerCertificateErrorDetectedEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    args.SetAction(COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL)?;
                    if let Some(v) = view(&label) {
                        let url = text(|p| args.RequestUri(p));
                        let mut s = v.nav.0.borrow_mut();
                        let it = s.going.as_mut().filter(|g| !g.came && same(&g.url, &url));
                        if let Some(g) = it {
                            g.certificate = Some(value(|p| args.ErrorStatus(p)));
                        }
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
    }
    Ok(())
}

/// Notice when a process behind this view is gone: a page's, Foxlite's own
/// bar's, or the one behind all of them.
pub fn watch_processes(v: &Rc<View>) {
    let label = v.label.clone();
    let failed = ProcessFailedEventHandler::create(Box::new(move |_, args| {
        if let Some(args) = args {
            #[cfg(debug_assertions)]
            if let Ok(more) = args.cast::<ICoreWebView2ProcessFailedEventArgs2>() {
                crate::dbg_log!(
                    "why: reason {}, exit code {:#x}, {}",
                    value(|p| unsafe { more.Reason(p) }).0,
                    value(|p| unsafe { more.ExitCode(p) }),
                    text(|p| unsafe { more.ProcessDescription(p) })
                );
            }
            process_failed(&label, value(|p| unsafe { args.ProcessFailedKind(p) }));
        }
        Ok(())
    }));
    let mut token = 0;
    if let Err(e) = unsafe { v.core.add_ProcessFailed(&failed, &mut token) } {
        crate::dbg_log!("processes of {}: {e}", v.label);
    }
}

fn starting(v: &Rc<View>, args: &ICoreWebView2NavigationStartingEventArgs) {
    let url = text(|p| unsafe { args.Uri(p) });
    let id = value(|p| unsafe { args.NavigationId(p) });
    let user = flag(|p| unsafe { args.IsUserInitiated(p) });
    let redirect = flag(|p| unsafe { args.IsRedirected(p) });
    let kind = args
        .cast::<ICoreWebView2NavigationStartingEventArgs3>()
        .map(|a| value(|p| unsafe { a.NavigationKind(p) }))
        .unwrap_or_default();
    let step = kind == COREWEBVIEW2_NAVIGATION_KIND_BACK_OR_FORWARD;
    let reload = kind == COREWEBVIEW2_NAVIGATION_KIND_RELOAD;
    crate::dbg_log!(
        "{} → {url} (#{id}{}{}{})",
        v.label,
        if user { ", user" } else { "" },
        if redirect { ", redirect" } else { "" },
        if step { ", back/forward" } else { "" }
    );
    let cancel = || {
        let _ = unsafe { args.SetCancel(true) };
    };
    {
        let mut s = v.nav.0.borrow_mut();
        s.first.get_or_insert(id);
        s.put_off = None;
    }
    // An agent's tab: the web, and nothing else.
    if super::agent::stops(v, &url, true) {
        cancel();
        {
            // (A redirect: the load it belongs to is over, and told of.)
            let mut s = v.nav.0.borrow_mut();
            s.going = s.going.take().filter(|g| g.id != id);
        }
        return tell(v);
    }
    // Our pages' buttons.
    if scheme_is(&url, "foxlite-page") {
        cancel();
        if v.nav.own() == Some(Own::Error) && !redirect && url == error_page::AGAIN {
            again(&v.label);
        }
        return;
    }
    if scheme_is(&url, "foxlite-wake") {
        cancel();
        // (Of the tab's own making: `tabs::build_tab`.)
        if v.nav.is_blank() && !v.nav.is_rebuilding() {
            v.nav.0.borrow_mut().woke = true;
            if let Some(h) = super::native::hooks() {
                (h.tab_wakes)(&v.label);
            }
        }
        return;
    }
    match v.nav.rebuilding(|r| (r.starts(&url, id), r.is_over())) {
        Some((true, _)) => return,
        Some((false, over)) if over || is_announced(&v.label, &url) => v.nav.rebuilt(),
        // (A page that is only gone through wants to go somewhere.)
        Some(_) => return cancel(),
        None => {}
    }
    let own = {
        let s = v.nav.0.borrow();
        let next = s.next.as_ref().filter(|n| same(&n.at, &url));
        next.map(|n| n.kind)
    };
    // Not without the scripts of the block lists (`page_scripts.rs`): a page
    // of a launch can be ahead of the lists, and one after a first load that
    // was called off gets none. `completed` has it start over.
    let web = scheme_is(&url, "http") || scheme_is(&url, "https");
    if web && !is_app_address(&url) && own.is_none() && !redirect && v.kind == Kind::Tab {
        let late = {
            let s = v.nav.0.borrow();
            !s.settled && (s.first != Some(id) || adblock::loading(v))
        };
        if late && !v.is_agents() {
            v.nav.0.borrow_mut().put_off = Some((id, url));
            return cancel();
        }
    }
    // Foxlite's own pages open when Foxlite says so.
    if is_app_address(&url) {
        let nav = AppNav {
            from_app_page: crate::own_pages::shown(&v.label).is_some(),
            history: step || reload,
            first_load: v.nav.0.borrow().page.is_empty() && !redirect,
            marked: expected(&v.label, &url),
            redirect,
            in_frame: false,
            popup: v.kind == Kind::Popup,
        };
        if !url_util::app_navigation_allowed(&nav) {
            crate::dbg_log!("refused {url} in {}: {nav:?}", v.label);
            return cancel();
        }
        super::native::own_page_comes(v);
    }
    if own.is_none() && scheme_is(&url, "http") {
        let source = {
            let s = v.nav.0.borrow();
            Url::parse(&s.page)
                .ok()
                .and_then(|u| u.host_str().map(str::to_string))
        };
        let from_question = v.nav.own() == Some(Own::Question);
        // (A form that is sent has a body, and says of what type.)
        let sends = unsafe { args.RequestHeaders() }.is_ok_and(|h| {
            let name = Wide::new("Content-Type");
            flag(|p| unsafe { h.Contains(name.p(), p) })
        });
        let check = NavCheck {
            url: url.clone(),
            kind: match (step, reload, sends) {
                (true, _, _) => NavKind::BackForward,
                (_, true, false) if !from_question => NavKind::Reload,
                (_, _, true) => NavKind::Form,
                _ if user => NavKind::Link,
                _ => NavKind::Other,
            },
            get: !sends,
            redirect: Some(redirect),
            user: Some(user),
            private: v.private,
            store: v.store,
            source: source.filter(|_| !from_question),
            from_interstitial: from_question && user && !redirect,
        };
        if !redirect {
            note_start(v, &url, user, step);
        }
        if super::privacy::https_policy(&v.label, &check) {
            cancel();
            return;
        }
    } else if !redirect && own.is_none() {
        note_start(v, &url, user, step);
    }
    // Where a link leads is shown on sites; links in our own pages have
    // addresses that mean nothing outside Foxlite.
    if let Ok(settings) = unsafe { v.core.Settings() } {
        let site = own.is_none() && !is_app_address(&url);
        let _ = unsafe { settings.SetIsStatusBarEnabled(site) };
    }
    {
        let mut s = v.nav.0.borrow_mut();
        s.error_comes = s.error_comes.take().filter(|_| own.is_some());
        match s.going.as_mut().filter(|g| g.id == id) {
            Some(g) => g.url.clone_from(&url),
            None => {
                s.going = Some(Going {
                    id,
                    url: url.clone(),
                    came: false,
                    failed: false,
                    own,
                    timed_out: false,
                    certificate: None,
                    refused: None,
                });
                s.progress = 0.1;
            }
        }
    }
    if own.is_none() {
        if !redirect {
            page_scripts::next_page(v);
            adblock::next_page(v);
        }
        page_scripts::prepare(v, &url, true);
    }
    if owner_started(&v.label) {
        crate::external_links::left(&v.label);
    }
    let again = {
        let mut s = v.nav.0.borrow_mut();
        let asked = s.asked_for.take();
        std::mem::take(&mut s.signs_in) && asked.is_some_and(|(at, _)| same(&at, &url))
    };
    if redirect {
        // The server's answer to a login, if one was given.
        http_auth::taken(&v.label);
    }
    if !again {
        http_auth::left(&v.label, owner_started(&v.label));
    }
    tell(v);
}

/// The first page of a woken tab: Back must not lead to an empty one before
/// it.
fn first_page(v: &Rc<View>, then: impl FnOnce(&Rc<View>) + 'static) {
    if !std::mem::take(&mut v.nav.0.borrow_mut().woke) {
        return then(v);
    }
    let label = v.label.clone();
    cdp::call(v, "Page.resetNavigationHistory", json!({}), move |_| {
        if let Some(v) = view(&label) {
            history_changed(&v);
            then(&v);
        }
    });
}

/// Is this a load the owner (or Foxlite) asked for?
fn is_announced(label: &str, url: &str) -> bool {
    let goes = OWNER_GOES.lock().unwrap_or_else(|e| e.into_inner());
    goes.iter()
        .any(|a| a.label == label && a.at.elapsed() < ANNOUNCED && same_address(&a.start.to, url))
}

/// The page a woken tab was on is up (`done`: all of it).
fn scroll_back(v: &Rc<View>, done: bool) {
    let to = {
        let mut s = v.nav.0.borrow_mut();
        let to = s.scroll_to.clone();
        if done || to.as_ref().is_some_and(|(page, _)| *page != s.page) {
            s.scroll_to = None;
        }
        to.filter(|(page, _)| *page == s.page)
    };
    if let Some((_, at)) = to {
        history::scroll_back(v, at);
    }
}

/// Who started it, and whether the page it brings is one the owner wanted.
fn note_start(v: &Rc<View>, url: &str, user: bool, step: bool) {
    let announced = {
        let mut goes = OWNER_GOES.lock().unwrap_or_else(|e| e.into_inner());
        goes.retain(|a| a.at.elapsed() < ANNOUNCED);
        let i = goes
            .iter()
            .position(|a| a.label == v.label && same_address(&a.start.to, url));
        i.map(|i| goes.remove(i).start)
    };
    let mut s = v.nav.0.borrow_mut();
    let stepped = s
        .owner_steps
        .take()
        .is_some_and(|at| at.elapsed() < ANNOUNCED);
    let start = announced.unwrap_or_else(|| Start {
        to: url.to_string(),
        by_page: !(step && stepped),
        user: user || (step && stepped),
        again: false,
    });
    s.owner = (start.user || s.page.is_empty()) && !start.again;
    s.start = Some(start);
}

/// WebView2 may spell an address a little differently than it was given.
pub(super) fn same_address(a: &str, b: &str) -> bool {
    a == b || matches!((Url::parse(a), Url::parse(b)), (Ok(a), Ok(b)) if a == b)
}

fn scheme_is(url: &str, scheme: &str) -> bool {
    url.split_once(':')
        .is_some_and(|(s, _)| s.eq_ignore_ascii_case(scheme))
}

/// A page can't have one of ours in a frame.
fn frame_starting(v: &Rc<View>, args: &ICoreWebView2NavigationStartingEventArgs) {
    let url = text(|p| unsafe { args.Uri(p) });
    if super::agent::stops(v, &url, false) {
        let _ = unsafe { args.SetCancel(true) };
        return;
    }
    if is_app_address(&url) || scheme_is(&url, "foxlite-page") {
        crate::dbg_log!("refused {url} in a frame of {}", v.label);
        let _ = unsafe { args.SetCancel(true) };
        return;
    }
    super::agent::frame_loads(&v.label, &url);
    page_scripts::prepare(v, &url, false);
}

/// The page changed its address without loading another.
fn moved_within(v: &Rc<View>) {
    let source = text(|p| unsafe { v.core.Source(p) });
    // (An old address that only differs in what follows its `#`.)
    match v.nav.rebuilding(|r| r.is_at(&source)) {
        Some(true) => return history::go_on(&v.label),
        Some(false) => return,
        None => {}
    }
    {
        let mut s = v.nav.0.borrow_mut();
        // (Ours keep the address they are about.)
        if s.own.is_some() || s.page.is_empty() {
            return;
        }
        s.page = source;
    }
    tell(v);
}

/// A document is there.
fn came(v: &Rc<View>, id: u64, error: bool) {
    if !error {
        v.nav.0.borrow_mut().settled = true;
    }
    if v.nav.is_rebuilding() {
        return; // (Its title is yet to come: `completed`.)
    }
    if !error {
        first_page(v, |_| ());
    }
    super::world::new_page(v);
    let mut source = text(|p| unsafe { v.core.Source(p) });
    {
        let mut s = v.nav.0.borrow_mut();
        if source.is_empty() {
            // (It doesn't say it of a `data:` page.)
            source = s.going.as_ref().map(|g| g.url.clone()).unwrap_or_default();
        }
        let own = match s.going.as_mut().filter(|g| g.id == id) {
            Some(g) => {
                if error {
                    g.failed = true;
                    return; // `completed` says what is wrong
                }
                g.came = true;
                g.own
            }
            None if error => return,
            None => None,
        };
        s.own = own;
        s.broken = None;
        s.page = match (own, s.error_comes.take()) {
            (Some(_), Some(about)) => about,
            _ => source,
        };
        s.progress = 0.5;
    }
    let own = {
        let s = v.nav.0.borrow();
        s.own.is_some() || url_util::is_internal(&s.page)
    };
    page_scripts::tidy(v);
    super::handover::came(v, own);
    super::find::moved(v);
    tell_page(v, false);
    tell(v);
}

fn completed(v: &Rc<View>, id: u64, ok: bool, status: COREWEBVIEW2_WEB_ERROR_STATUS) {
    if let Some(step) = v.nav.rebuilding(|r| r.came(id)) {
        if step {
            first_page(v, |v| history::go_on(&v.label));
        }
        return;
    }
    let put_off = v.nav.0.borrow().put_off.as_ref().map(|p| p.0);
    if put_off == Some(id) {
        let label = v.label.clone();
        return adblock::when_loaded(Box::new(move || {
            let Some(v) = view(&label) else {
                return;
            };
            // (Unless the tab has gone elsewhere since.)
            let it = v.nav.0.borrow_mut().put_off.take_if(|p| p.0 == id);
            if let Some((_, url)) = it {
                history::go_through(&v, url);
            }
        }));
    }
    let going = {
        let mut s = v.nav.0.borrow_mut();
        match s.going.as_ref() {
            Some(g) if g.id == id => s.going.take(),
            _ => None,
        }
    };
    let Some(g) = going else {
        return; // another load took its place
    };
    crate::dbg_log!(
        "{} done {} (#{id} ok {ok}, status {}, came {}, failed {})",
        v.label,
        g.url,
        status.0,
        g.came,
        g.failed
    );
    super::memory::loaded(v);
    refresh_list(v);
    if let Some(code) = g.refused {
        if g.failed {
            v.nav.0.borrow_mut().page = g.url.clone();
        }
        // (First where the tab is: the agent looks as soon as it hears.)
        tell(v);
        return crate::agent::on_nav_failed(&v.label, Some(&g.url), "WebKitErrorDomain", code);
    }
    if g.came {
        tell_page(v, true);
        tell(v);
        scroll_back(v, true);
        return;
    }
    if g.failed {
        v.nav.0.borrow_mut().broken = Some(g.url.clone());
    }
    // WebView2 asks for the name and password in a moment, and loads it again.
    let asks = matches!(
        status,
        COREWEBVIEW2_WEB_ERROR_STATUS_VALID_AUTHENTICATION_CREDENTIALS_REQUIRED
            | COREWEBVIEW2_WEB_ERROR_STATUS_VALID_PROXY_AUTHENTICATION_REQUIRED
    );
    if asks {
        // Its prompt is over an empty page by now: whose, the address says.
        let mut s = v.nav.0.borrow_mut();
        let proxy = status == COREWEBVIEW2_WEB_ERROR_STATUS_VALID_PROXY_AUTHENTICATION_REQUIRED;
        s.asked_for = Some((g.url.clone(), proxy));
        s.page = g.url;
        s.own = None;
        s.broken = None;
        s.error_comes = None;
        drop(s);
        tell_page(v, true);
        return tell(v);
    }
    http_auth::load_failed(&v.label);
    if !ok && (g.failed || g.timed_out || g.certificate.is_some()) {
        let code = match g.certificate {
            _ if g.timed_out => -1001,
            Some(wrong) => code_of(wrong),
            None => code_of(status),
        };
        if failed(v, &g.url, code) {
            return;
        }
    }
    // Stopped, or it became a download: the page before stays.
    v.nav.0.borrow_mut().error_comes = None;
    if v.is_agents() {
        if g.failed {
            // (Nothing is there now, under the address that failed.)
            let mut s = v.nav.0.borrow_mut();
            s.page = g.url;
            s.own = None;
        } else {
            // (Nothing stopped it: its answer was a file, or nothing.)
            tell(v);
            return crate::agent::on_nav_failed(&v.label, Some(&g.url), "WebKitErrorDomain", 102);
        }
    }
    tell(v);
}

const DOMAIN: &str = "NSURLErrorDomain";

/// What `NSURLErrorDomain` calls it: the app's modules speak that.
fn code_of(status: COREWEBVIEW2_WEB_ERROR_STATUS) -> isize {
    match status {
        COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_COMMON_NAME_IS_INCORRECT
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_REVOKED
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID => -1202,
        COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_EXPIRED => -1201,
        COREWEBVIEW2_WEB_ERROR_STATUS_CLIENT_CERTIFICATE_CONTAINS_ERRORS => -1205,
        COREWEBVIEW2_WEB_ERROR_STATUS_SERVER_UNREACHABLE
        | COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT => -1004,
        COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT => -1001,
        COREWEBVIEW2_WEB_ERROR_STATUS_ERROR_HTTP_INVALID_SERVER_RESPONSE => -1011,
        COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED
        | COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_RESET => -1005,
        COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED => -1009,
        COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED => -1003,
        COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED => -999,
        COREWEBVIEW2_WEB_ERROR_STATUS_REDIRECT_FAILED => -1007,
        _ => -1,
    }
}

/// `url` can't be opened. True if a page about that is on its way.
fn failed(v: &Rc<View>, url: &str, code: isize) -> bool {
    // (WebKit has a file that isn't there as an error of its own.)
    let code = match code {
        -999 => return false,
        _ if scheme_is(url, "file") => -1100,
        c => c,
    };
    if super::privacy::https_failed(&v.label, url, DOMAIN, code, v.private) {
        // Its question comes in a moment.
        v.nav.0.borrow_mut().error_comes = Some(url.to_string());
        return true;
    }
    if v.is_agents() {
        return false; // (It has been told.)
    }
    match error_page::problem(DOMAIN, code) {
        Some(problem) if error_page::has_page(url) => {
            crate::dbg_log!("error page in {}: {problem:?} for {url}", v.label);
            serve(v, url, url, error_page::html(problem, url), Own::Error);
            true
        }
        _ => false,
    }
}

/// Bring up `html`, a page of Foxlite's about the address `about`, as the
/// answer of `at`: in place of the load that failed there, if that is where
/// the tab is.
pub fn serve(v: &Rc<View>, at: &str, about: &str, html: String, kind: Own) {
    let html = super::own_look::dress(html, v.kind == Kind::Tab);
    let (there, at) = {
        let s = v.nav.0.borrow();
        match &s.broken {
            // (The question is about the http address; https was tried.)
            Some(b) if same(b, at) || kind == Own::Question => (true, b.clone()),
            _ => (same(&s.page, at) && kind == Own::Error, at.to_string()),
        }
    };
    {
        let mut s = v.nav.0.borrow_mut();
        s.error_comes = Some(about.to_string());
        s.next = Some(Serve {
            at: at.clone(),
            html,
            kind,
            since: Instant::now(),
        });
    }
    // Not from inside the event that told of the failure.
    let label = v.label.clone();
    later(move || bring_up(label, at, there));
}

fn bring_up(label: String, at: String, there: bool) {
    let Some(v) = view(&label) else {
        return;
    };
    let (waiting, busy) = {
        let s = v.nav.0.borrow();
        let next = s.next.as_ref();
        (
            next.is_some_and(|n| n.at == at && n.since.elapsed() < ANNOUNCED),
            s.going.as_ref().is_some_and(|g| !g.came),
        )
    };
    if !waiting {
        return;
    }
    if busy {
        // The load that was called off isn't over yet: a new one would be
        // lost with it.
        after(Duration::from_millis(30), move || {
            bring_up(label, at, there)
        });
        return;
    }
    let url = Wide::new(&at);
    let r = unsafe {
        if there {
            v.core.Reload()
        } else {
            v.core.Navigate(url.p())
        }
    };
    crate::dbg_log!("our page about {at} in {label} (reload {there}): {r:?}");
}

/// Load `url`, and give up on it after `secs` (0: never).
pub fn load(v: &Rc<View>, url: &str, secs: f64) {
    let to = Wide::new(url);
    if let Err(e) = unsafe { v.core.Navigate(to.p()) } {
        crate::dbg_log!("can't go to {url}: {e}");
        return;
    }
    if secs <= 0.0 {
        return;
    }
    let (label, url) = (v.label.clone(), url.to_string());
    after(Duration::from_secs_f64(secs), move || {
        let Some(v) = view(&label) else {
            return;
        };
        let late = {
            let mut s = v.nav.0.borrow_mut();
            let g = s
                .going
                .as_mut()
                .filter(|g| !g.came && !g.failed && same_address(&g.url, &url));
            g.map(|g| g.timed_out = true).is_some()
        };
        if late {
            let _ = unsafe { v.core.Stop() };
        }
    });
}

// ---- Try Again, crashes ----------------------------------------------------------

thread_local! {
    static ON_AGAIN: RefCell<Option<Rc<error_page::Again>>> = const { RefCell::new(None) };
}

pub fn on_again(f: error_page::Again) {
    ON_AGAIN.with(|h| *h.borrow_mut() = Some(Rc::new(f)));
}

fn again(label: &str) {
    if let Some(f) = ON_AGAIN.with(|h| h.borrow().clone()) {
        f(label);
    }
}

fn process_failed(label: &str, kind: COREWEBVIEW2_PROCESS_FAILED_KIND) {
    crate::dbg_log!("process of {label} failed: kind {}", kind.0);
    match kind {
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED => {
            let label = label.to_string();
            later(move || {
                let Some(v) = view(&label) else {
                    return;
                };
                if v.kind == Kind::Chrome {
                    bar_again(&v);
                    return;
                }
                let page = v.nav.page();
                let often =
                    error_page::has_page(&page) && error_page::crashed(&label, Instant::now());
                if often {
                    let html = error_page::html(Problem::Crashes, &page);
                    serve(&v, &page, &page, html, Own::Error);
                } else {
                    let _ = unsafe { v.core.Reload() };
                }
            });
        }
        // Every page is gone with it. The session is on disk: start over.
        COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED => later(start_over),
        _ => {}
    }
}

/// Foxlite's own bar is gone from a window: load it again. What it had open
/// over the page is gone with it.
fn bar_again(v: &View) {
    let Some(app) = super::app() else {
        return;
    };
    if error_page::crashed(&v.label, Instant::now()) {
        // Again: something is wrong with more than the bar.
        start_over();
        return;
    }
    crate::layout::nothing_open(app, &v.label);
    let _ = unsafe { v.core.Reload() };
}

/// An engine that stops this soon won't do better the next time.
const SOON: Duration = Duration::from_secs(60);

/// Close Foxlite and open it again, with the tabs it had.
fn start_over() {
    // (Every view says that the engine is gone.)
    static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    let first = ONCE.swap(false, std::sync::atomic::Ordering::Relaxed);
    let Some(app) = super::app().filter(|_| first) else {
        return;
    };
    crate::store::flush(app);
    if super::started_over() && super::up_for() < SOON {
        // Again, and at once: it would go on like that for ever.
        let text = Wide::new(
            "The part of Windows that shows web pages (Microsoft Edge WebView2) keeps \
             stopping, so Foxlite can't start.\n\nRestart your PC and try again. If that \
             doesn't help, install the latest Windows and graphics driver updates.\n\n\
             Your tabs, bookmarks and passwords are safe.",
        );
        unsafe { MessageBoxW(None, text.p(), w!("Foxlite"), MB_OK | MB_ICONWARNING) };
        app.exit(1);
        return;
    }
    std::env::set_var(super::STARTED_OVER, "1");
    app.request_restart();
}

// ---- back, forward and their list --------------------------------------------------

fn history_changed(v: &Rc<View>) {
    if v.nav.is_rebuilding() {
        return;
    }
    {
        let mut s = v.nav.0.borrow_mut();
        s.can_back = flag(|p| unsafe { v.core.CanGoBack(p) });
        s.can_forward = flag(|p| unsafe { v.core.CanGoForward(p) });
    }
    refresh_list(v);
    tell(v);
}

fn refresh_list(v: &Rc<View>) {
    let label = v.label.clone();
    cdp::call(v, "Page.getNavigationHistory", json!({}), move |r| {
        let (Some(v), Some(r)) = (view(&label), r) else {
            return;
        };
        let entries = r["entries"].as_array().into_iter().flatten();
        let list = entries
            .map(|e| Entry {
                id: e["id"].as_i64().unwrap_or_default(),
                url: e["url"].as_str().unwrap_or_default().to_string(),
                title: e["title"].as_str().unwrap_or_default().to_string(),
            })
            .collect();
        let at = r["currentIndex"].as_u64().unwrap_or_default() as usize;
        v.nav.0.borrow_mut().list = (list, at);
    });
}

/// The owner steps back (`false`) or forward.
pub fn step(v: &Rc<View>, forward: bool) -> bool {
    let can = flag(|p| unsafe {
        if forward {
            v.core.CanGoForward(p)
        } else {
            v.core.CanGoBack(p)
        }
    });
    if can {
        v.nav.0.borrow_mut().owner_steps = Some(Instant::now());
        let _ = unsafe {
            if forward {
                v.core.GoForward()
            } else {
                v.core.GoBack()
            }
        };
    }
    can
}

/// The pages Back (Forward) leads to, the nearest first: (title, address).
pub fn page_list(v: &Rc<View>, forward: bool) -> Vec<(String, String)> {
    let s = v.nav.0.borrow();
    let (list, at) = &s.list;
    let pair = |e: &Entry| (e.title.clone(), e.url.clone());
    if forward {
        list.iter().skip(at + 1).map(pair).collect()
    } else {
        list[..(*at).min(list.len())]
            .iter()
            .rev()
            .map(pair)
            .collect()
    }
}

/// Go to the `n`th page of that list, if it is still the one with `url`.
pub fn go_to_page(v: &Rc<View>, forward: bool, n: usize, url: &str) {
    let id = {
        let mut s = v.nav.0.borrow_mut();
        let (list, at) = &s.list;
        let i = if forward {
            Some(at + 1 + n)
        } else {
            at.checked_sub(1 + n)
        };
        let id = i
            .and_then(|i| list.get(i))
            .filter(|e| e.url == url)
            .map(|e| e.id);
        if id.is_some() {
            s.owner_steps = Some(Instant::now());
        }
        id
    };
    if let Some(id) = id {
        cdp::tell(v, "Page.navigateToHistoryEntry", json!({ "entryId": id }));
    }
}

// ---- the rest of `native`'s navigation -----------------------------------------------

/// The owner's Reload.
pub fn reload(webview: &Webview, afresh: bool) {
    super::with(webview, move |v| {
        let page = v.nav.page();
        // (One about an address that failed: that address again.)
        let at = text(|p| unsafe { v.core.Source(p) });
        owner_goes(&v.label, if v.nav.own().is_some() { &at } else { &page });
        if afresh {
            cdp::tell(v, "Page.reload", json!({ "ignoreCache": true }));
        } else {
            let _ = unsafe { v.core.Reload() };
        }
    });
}

pub fn stop(v: &Rc<View>) -> bool {
    let loading = v.nav.0.borrow().going.is_some();
    let _ = unsafe { v.core.Stop() };
    loading
}
