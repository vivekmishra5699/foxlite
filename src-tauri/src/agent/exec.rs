//! The tools, on the app side. Each call runs on a thread of its own (the
//! connection's), hops to the main thread for anything touching a web view,
//! and waits there for WebKit's answer with a bounded timeout — the main
//! thread itself never waits.
//!
//! Every call: arguments parsed strictly (unknown fields are errors),
//! the tab resolved through `policy::decide`, URLs vetted by
//! `policy::check_url` / `may_load`, page helpers run in Foxlite's isolated
//! world with their arguments passed as values — without a user gesture
//! except for `click` in the agent's own tab — after the tab's live address
//! is checked again on the main thread (and once more before the answer is
//! used), no selectors in the owner's tab and its pictures without what is
//! in its fields, results bounded in size and cleaned of terminal controls,
//! page text in errors kept apart (`WireError::page`), and one line in the
//! activity log (tool, tab, URL — never content).

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};
use url::Url;

use super::activity::Activity;
use super::policy::{self, Access, Decision, TabArg, TabFacts};
use super::wire::{Document, ErrorCode, Image, PageText, Role, ToolResult, WireError};
use super::{hub, mac, wait_event, TabRec, HELPERS_JS};
use crate::{state, store, tabs, url_util};

type R<T> = Result<T, WireError>;

/// Who is calling.
#[derive(Clone)]
pub struct Caller {
    pub conn: u64,
    /// The client program's path (the key its tabs are kept under).
    pub client: String,
    pub name: String,
    pub role: Role,
}

impl Caller {
    /// Where its "current tab" is kept: per MCP session, per program for
    /// `ctl` (each command is a new connection).
    fn current_key(&self) -> String {
        match self.role {
            Role::Mcp => format!("c{}", self.conn),
            Role::Ctl => format!("x{}", self.client),
        }
    }
}

struct Ctx<'a> {
    app: &'a AppHandle,
    caller: &'a Caller,
    cancel: &'a AtomicBool,
    /// The tab the call worked on (for the activity log).
    touched: Cell<Option<usize>>,
}

fn err(code: ErrorCode, msg: impl Into<String>) -> WireError {
    WireError::new(code, msg)
}

fn invalid(msg: impl Into<String>) -> WireError {
    err(ErrorCode::InvalidArgs, msg)
}

/// Arguments → a tool's struct (unknown fields are errors).
fn parse<T: DeserializeOwned>(args: Value) -> R<T> {
    let args = if args.is_null() { json!({}) } else { args };
    if !args.is_object() {
        return Err(invalid("arguments must be an object"));
    }
    serde_json::from_value(args).map_err(|e| invalid(format!("invalid arguments: {e}")))
}

/// Run `f` on the main thread and wait for its answer.
fn main_sync<T: Send + 'static>(
    app: &AppHandle,
    f: impl FnOnce(&AppHandle) -> T + Send + 'static,
) -> R<T> {
    let (tx, rx) = mpsc::channel();
    let h = app.clone();
    app.run_on_main_thread(move || {
        let _ = tx.send(f(&h));
    })
    .map_err(|e| err(ErrorCode::Internal, e.to_string()))?;
    rx.recv_timeout(Duration::from_secs(20))
        .map_err(|_| err(ErrorCode::Internal, "the browser didn't respond"))
}

/// Run `f` on the main thread without waiting.
fn main_async(app: &AppHandle, f: impl FnOnce(&AppHandle) + Send + 'static) {
    let h = app.clone();
    let _ = app.run_on_main_thread(move || f(&h));
}

impl Ctx<'_> {
    fn check_cancel(&self) -> R<()> {
        if self.cancel.load(Ordering::SeqCst) {
            Err(err(ErrorCode::Cancelled, "cancelled"))
        } else {
            Ok(())
        }
    }

    /// Wait on `rx` up to `timeout`, giving up early if cancelled.
    fn recv<T>(&self, rx: &mpsc::Receiver<T>, timeout: Duration) -> R<Option<T>> {
        let until = Instant::now() + timeout;
        loop {
            self.check_cancel()?;
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            match rx.recv_timeout(left.min(Duration::from_millis(200))) {
                Ok(v) => return Ok(Some(v)),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(err(ErrorCode::Internal, "the browser dropped the request"))
                }
            }
        }
    }
}

// ---- tabs -----------------------------------------------------------------------

/// A tab the call may use.
#[derive(Clone)]
struct Target {
    id: usize,
    label: String,
    /// One of the caller's own tabs (else: the owner's, read-only).
    own: bool,
}

/// How many tabs `client` has open.
pub fn tab_count(app: &AppHandle, client: &str) -> usize {
    state::lock(app)
        .all_tabs()
        .filter(|t| t.agent.as_ref().is_some_and(|a| a.client == client))
        .count()
}

fn total_agent_tabs(app: &AppHandle) -> usize {
    state::lock(app)
        .all_tabs()
        .filter(|t| t.agent.is_some())
        .count()
}

impl Ctx<'_> {
    fn current(&self) -> Option<usize> {
        let key = self.caller.current_key();
        let id = *hub().current.get(&key)?;
        // Still open and still ours?
        let ok = state::lock(self.app).tab(id).is_some_and(|t| {
            t.agent
                .as_ref()
                .is_some_and(|a| a.client == self.caller.client)
        });
        ok.then_some(id)
    }

    fn set_current(&self, id: usize) {
        hub().current.insert(self.caller.current_key(), id);
    }

    /// Resolve a tab argument for `access`.
    fn resolve(&self, tab: TabArg, access: Access) -> R<Target> {
        let id = match tab {
            TabArg::Current => self.current().ok_or_else(|| {
                err(
                    ErrorCode::NotFound,
                    "you have no current tab — open one with open (or pass url)",
                )
            })?,
            TabArg::Id(n) => n,
            TabArg::All => return Err(invalid("\"all\" only works with close")),
            TabArg::Active => {
                let st = state::lock(self.app);
                st.focused()
                    .filter(|w| !w.app_mode)
                    .and_then(|w| w.active_tab())
                    .map(|t| t.id)
                    .ok_or_else(|| err(ErrorCode::NotFound, "the owner has no tab open"))?
            }
        };
        let (facts, discarded) = {
            let st = state::lock(self.app);
            let front = st
                .focused()
                .filter(|w| !w.app_mode)
                .and_then(|w| w.active_tab())
                .map(|t| t.id);
            match st.tab(id) {
                Some(t) => (
                    TabFacts {
                        agent: t.agent.as_ref().map(|a| a.client.clone()),
                        private: t.incognito,
                        internal: t.is_internal() || url_util::is_internal(&t.url),
                        url: t.url.clone(),
                        owner_front: front == Some(id),
                    },
                    t.discarded,
                ),
                None => return Err(err(ErrorCode::NotFound, format!("no tab {id} (see tabs)"))),
            }
        };
        let read_active = store::lock(self.app).settings.agents_read_active;
        match policy::decide(&self.caller.client, &facts, access, read_active) {
            Decision::Allow => {}
            Decision::NotFound => {
                return Err(err(ErrorCode::NotFound, format!("no tab {id} (see tabs)")))
            }
            Decision::Denied(why) => return Err(err(ErrorCode::Denied, why)),
        }
        let own = facts.agent.is_some();
        self.touched.set(Some(id));
        if own {
            if !matches!(tab, TabArg::Active) {
                self.set_current(id);
            }
            if let Some(t) = hub().tabs.get_mut(&id) {
                t.last_used = Instant::now();
            }
            if discarded {
                // Asleep (memory saver): wake it where it is.
                let live = main_sync(self.app, move |app| tabs::wake_in_background(app, id))?;
                if !live {
                    return Err(err(
                        ErrorCode::PageError,
                        format!("tab {id} could not be woken"),
                    ));
                }
                let snap = self.snap(id);
                let _ = self.wait_nav(id, &snap, Duration::from_secs(15));
            }
        }
        let t = Target {
            id,
            label: state::label_for(id),
            own,
        };
        self.still_readable(&t)?;
        Ok(t)
    }

    /// The owner's tab may still be read. (`Tab::url` alone doesn't tell: it
    /// may be the next page's already.)
    fn still_readable(&self, t: &Target) -> R<()> {
        if t.own {
            return Ok(());
        }
        let (label, guard) = (t.label.clone(), self.guard(t));
        main_sync(self.app, move |app| match app.get_webview(&label) {
            Some(v) => mac::check_tab(&v, guard),
            None => Err("the tab's page is gone".into()),
        })?
        .map_err(|e| self.script_error(t, e))
    }

    /// Open a new tab of the caller's (blank, or on `url`).
    fn open_tab(&self, url: Option<Url>) -> R<usize> {
        let limit = super::max_tabs(self.app);
        let mine = tab_count(self.app, &self.caller.client);
        if mine >= limit {
            return Err(err(
                ErrorCode::Limit,
                format!("you have {mine} tabs open — the limit is {limit}; close some (close, or close with tab \"all\")"),
            ));
        }
        if total_agent_tabs(self.app) >= policy::MAX_TABS_TOTAL {
            return Err(err(
                ErrorCode::Limit,
                "too many agent tabs are open in Foxlite",
            ));
        }
        let own_store = !store::lock(self.app).settings.agents_owner_session;
        if !own_store {
            self.local_network_rules_ready()?;
        }
        let url = match url {
            Some(u) => {
                policy::may_load(&u, own_store).map_err(invalid)?;
                u
            }
            None => {
                Url::parse("about:blank").map_err(|e| err(ErrorCode::Internal, e.to_string()))?
            }
        };
        let mark = state::AgentMark {
            name: self.caller.name.clone(),
            client: self.caller.client.clone(),
            own_store,
        };
        let id = main_sync(self.app, move |app| {
            let id = tabs::open_agent_tab(app, mark, &url)?;
            hub().tabs.entry(id).or_insert_with(TabRec::new);
            Some(id)
        })?
        .ok_or_else(|| {
            err(
                ErrorCode::Internal,
                if crate::headless::active() {
                    "Foxlite couldn't open a page"
                } else {
                    "Foxlite couldn't open a tab (is a browser window open?)"
                },
            )
        })?;
        self.set_current(id);
        self.touched.set(Some(id));
        super::changed(self.app);
        Ok(id)
    }
}

impl Ctx<'_> {
    /// A tab on the owner's session only once its local-network rules are
    /// compiled (a moment, the first time).
    fn local_network_rules_ready(&self) -> R<()> {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            match mac::local_network_rules_ready() {
                Some(true) => return Ok(()),
                Some(false) => {
                    return Err(err(
                        ErrorCode::Unavailable,
                        "Foxlite can't keep a tab on the owner's session off the local network \
                         here, so it won't open one",
                    ))
                }
                None if Instant::now() < until => {
                    main_async(self.app, |_| mac::prepare_local_network_rules());
                    self.check_cancel()?;
                    std::thread::sleep(Duration::from_millis(50));
                }
                None => {
                    return Err(err(
                        ErrorCode::Timeout,
                        "Foxlite is still preparing tabs on the owner's session — try again",
                    ))
                }
            }
        }
    }
}

// ---- loads ----------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct NavSnap {
    commits: u64,
    finishes: u64,
    fails: u64,
}

/// How a wait for a load ended.
struct Loaded {
    done: bool,
    error: Option<String>,
    waited: Duration,
}

impl Ctx<'_> {
    fn snap(&self, id: usize) -> NavSnap {
        hub()
            .tabs
            .get(&id)
            .map(|t| NavSnap {
                commits: t.commits,
                finishes: t.finishes,
                fails: t.fails,
            })
            .unwrap_or_default()
    }

    /// Wait until the navigation started after `snap` finished or failed.
    fn wait_nav(&self, id: usize, snap: &NavSnap, timeout: Duration) -> R<Loaded> {
        let start = Instant::now();
        loop {
            self.check_cancel()?;
            let (done, error) = {
                let h = hub();
                match h.tabs.get(&id) {
                    None => return Err(err(ErrorCode::NotFound, format!("tab {id} closed"))),
                    Some(t) if t.fails > snap.fails => (true, Some(t.last_error.clone())),
                    Some(t) => (t.commits > snap.commits && t.finishes > snap.finishes, None),
                }
            };
            let loading = state::lock(self.app).tab(id).is_some_and(|t| t.loading);
            if (done && (!loading || error.is_some())) || start.elapsed() >= timeout {
                return Ok(Loaded {
                    done: done || error.is_some(),
                    error,
                    waited: start.elapsed(),
                });
            }
            wait_event(Duration::from_millis(250));
        }
    }

    /// Did a navigation start (a commit or failure) after `snap`, within
    /// `within`? (Back with nothing to go back to, a click that does
    /// nothing…)
    fn nav_started(&self, id: usize, snap: &NavSnap, url_before: &str, within: Duration) -> bool {
        let until = Instant::now() + within;
        loop {
            // (Two statements: the hub's lock is never held while taking the
            // state's — `tabs::open_agent_tab` takes them the other way.)
            let started = hub()
                .tabs
                .get(&id)
                .is_some_and(|t| t.commits > snap.commits || t.fails > snap.fails);
            let moved = started
                || state::lock(self.app)
                    .tab(id)
                    .is_some_and(|t| t.loading || t.url != url_before);
            if moved || Instant::now() >= until || self.cancel.load(Ordering::SeqCst) {
                return moved;
            }
            wait_event(Duration::from_millis(100));
        }
    }

    /// Load `url` in tab `t`. An `http://` address the agent wrote itself
    /// loads as written (as if typed); links on pages still try https.
    fn navigate(&self, t: &Target, raw: &str, url: Url) -> R<NavSnap> {
        let own_store = state::lock(self.app)
            .tab(t.id)
            .and_then(|t| t.agent.as_ref().map(|a| a.own_store))
            .unwrap_or(false);
        policy::may_load(&url, own_store).map_err(invalid)?;
        let snap = self.snap(t.id);
        let (label, raw) = (t.label.clone(), raw.to_string());
        let ok = main_sync(self.app, move |app| {
            crate::https_first::note_address(&raw, &url, crate::https_first::Source::Typed(&label));
            match app.get_webview(&label) {
                Some(v) => v.navigate(url).is_ok(),
                None => false,
            }
        })?;
        if !ok {
            return Err(err(ErrorCode::PageError, "the tab's page is gone"));
        }
        Ok(snap)
    }

    /// The tab's address, title and status now.
    fn page_state(&self, id: usize) -> (String, String, u16, bool, String) {
        let (url, title, loading, security) = state::lock(self.app)
            .tab(id)
            .map(|t| {
                (
                    t.url.clone(),
                    t.title.clone(),
                    t.loading,
                    t.security.to_string(),
                )
            })
            .unwrap_or_default();
        let status = hub().tabs.get(&id).map(|t| t.status).unwrap_or(0);
        (url, title, status, loading, security)
    }

    /// The result of a load: summary + the page's address and title.
    fn load_result(&self, id: usize, what: &str, loaded: &Loaded) -> ToolResult {
        let (url, title, status, loading, _) = self.page_state(id);
        let state = match (&loaded.error, loaded.done, loading) {
            (Some(e), _, _) => format!("failed: {e}"),
            (None, true, _) => format!("loaded in {:.1} s", loaded.waited.as_secs_f64()),
            (None, false, true) => format!(
                "still loading after {:.0} s — the page may already be usable",
                loaded.waited.as_secs_f64()
            ),
            (None, false, false) => "done".into(),
        };
        let status_s = if status > 0 {
            format!(" · HTTP {status}")
        } else {
            String::new()
        };
        ToolResult {
            summary: format!("Tab {id} · {what} · {state}{status_s}"),
            page: Some(PageText {
                source: url.clone(),
                text: format!("URL: {url}\nTitle: {title}"),
            }),
            data: json!({
                "tab": id, "url": url, "title": title, "status": status,
                "load_state": if loaded.error.is_some() { "failed" } else if loading { "loading" } else { "complete" },
                "error": loaded.error,
            }),
            ..Default::default()
        }
    }

    /// `tab` + optional `url`: load the URL first (in the given tab, else
    /// the current one, else a new tab), then use that tab.
    fn target(
        &self,
        tab: Option<TabArg>,
        url: Option<&str>,
        access: Access,
        timeout: Duration,
    ) -> R<Target> {
        let Some(raw) = url else {
            return self.resolve(tab.unwrap_or_default(), access);
        };
        let u = policy::check_url(raw).map_err(invalid)?;
        let existing = match tab {
            Some(t) => Some(self.resolve(t, Access::Act)?),
            None => match self.current() {
                Some(_) => Some(self.resolve(TabArg::Current, Access::Act)?),
                None => None,
            },
        };
        let t = match existing {
            Some(t) => {
                let snap = self.navigate(&t, raw, u)?;
                self.wait_nav(t.id, &snap, timeout)?;
                t
            }
            None => {
                let id = self.open_tab(Some(u))?;
                self.wait_nav(id, &NavSnap::default(), timeout)?;
                Target {
                    id,
                    label: state::label_for(id),
                    own: true,
                }
            }
        };
        Ok(t)
    }
}

// ---- page helpers -----------------------------------------------------------------

/// The isolated world's entry point: arguments arrive as values (`cmd`,
/// `args` — JSON text), never as source.
const RUN_BODY: &str = "const fx = globalThis.__foxliteAgent; if (!fx) return '\\u0001missing'; return await fx.run(cmd, JSON.parse(args));";

/// While an agent call works in its tab: unthrottled (see `mac`).
struct Working<'a> {
    app: &'a AppHandle,
    id: usize,
    label: String,
    own: bool,
}

impl<'a> Working<'a> {
    fn begin(app: &'a AppHandle, t: &Target) -> Working<'a> {
        if t.own {
            let first = hub().tabs.get_mut(&t.id).is_some_and(|r| {
                r.busy += 1;
                r.last_used = Instant::now();
                r.busy == 1
            });
            if first {
                let label = t.label.clone();
                main_async(app, move |app| {
                    if let Some(v) = app.get_webview(&label) {
                        mac::set_unthrottled(&v, true);
                    }
                });
            }
        }
        Working {
            app,
            id: t.id,
            label: t.label.clone(),
            own: t.own,
        }
    }
}

impl Drop for Working<'_> {
    fn drop(&mut self) {
        if !self.own {
            return;
        }
        let last = hub().tabs.get_mut(&self.id).is_some_and(|r| {
            r.busy = r.busy.saturating_sub(1);
            r.last_used = Instant::now();
            r.busy == 0
        });
        // (The one page a headless Foxlite may be for goes on meanwhile.)
        if last && !crate::headless::for_a_page() {
            let label = self.label.clone();
            main_async(self.app, move |app| {
                if let Some(v) = app.get_webview(&label) {
                    mac::set_unthrottled(&v, false);
                }
            });
        }
    }
}

/// Why a script didn't run or answer: the tab's address check refused it
/// (Foxlite's words, start with this), or WebKit's error (may carry page
/// text).
const GUARD_PREFIX: &str = "\u{1}guard:";

impl Ctx<'_> {
    /// What must still be true of tab `t`, checked on the main thread just
    /// before a script runs (or a picture is taken) and again before its
    /// answer is used: its live address (`policy::live_url_ok`); for the
    /// owner's tab also that reading it is still allowed and that it is
    /// still the (non-private) tab in front.
    fn guard(&self, t: &Target) -> mac::UrlGuard {
        let (app, id, own) = (self.app.clone(), t.id, t.own);
        std::sync::Arc::new(move |url: Option<&str>| {
            let checked = policy::live_url_ok(url, own).and_then(|()| {
                if own {
                    return Ok(());
                }
                if !store::lock(&app).settings.agents_read_active {
                    return Err("reading the owner's tab was turned off — nothing was read".into());
                }
                let front = state::lock(&app)
                    .focused()
                    .filter(|w| !w.app_mode)
                    .and_then(|w| w.active_tab())
                    .map(|t| (t.id, t.incognito));
                match front {
                    Some((f, false)) if f == id => Ok(()),
                    _ => Err(
                        "the owner's tab changed (another tab, or a private one, is in front) \
                              — nothing was read"
                            .into(),
                    ),
                }
            });
            checked.map_err(|e| format!("{GUARD_PREFIX}{e}"))
        })
    }

    /// A WebKit failure as an error: Foxlite's own refusals as they are,
    /// anything WebKit or the page said kept apart as page text.
    fn script_error(&self, t: &Target, e: String) -> WireError {
        match e.strip_prefix(GUARD_PREFIX) {
            Some(why) => err(ErrorCode::Denied, why),
            None => err(ErrorCode::PageError, "the page's script failed").with_page(
                &self.page_state(t.id).0,
                policy::cap(e, policy::MAX_ERROR_DETAIL),
            ),
        }
    }

    fn js(
        &self,
        t: &Target,
        body: String,
        args: Vec<(String, String)>,
        isolated: bool,
        gesture: bool,
        timeout: Duration,
    ) -> R<Value> {
        let (tx, rx) = mpsc::channel();
        let label = t.label.clone();
        let h = self.app.clone();
        let guard = self.guard(t);
        self.app
            .run_on_main_thread(move || match h.get_webview(&label) {
                Some(v) => {
                    let tx2 = tx.clone();
                    mac::call_async(
                        &v,
                        body,
                        args,
                        isolated,
                        gesture,
                        guard,
                        Box::new(move |r| {
                            let _ = tx2.send(r);
                        }),
                    );
                }
                None => {
                    let _ = tx.send(Err("the tab's page is gone".into()));
                }
            })
            .map_err(|e| err(ErrorCode::Internal, e.to_string()))?;
        match self.recv(&rx, timeout)? {
            Some(Ok(v)) => Ok(v),
            Some(Err(e)) => Err(self.script_error(t, e)),
            None => {
                let dialog = hub().tabs.get(&t.id).and_then(|r| r.dialog.clone());
                Err(err(
                    ErrorCode::Timeout,
                    match dialog {
                        Some(d) => format!(
                            "timed out: the page opened a JavaScript {} and is paused until it is answered (dialog tool)",
                            d.kind
                        ),
                        None => format!("timed out after {:.0} s", timeout.as_secs_f64()),
                    },
                ))
            }
        }
    }

    fn no_dialog(&self, t: &Target) -> R<()> {
        if let Some(d) = hub().tabs.get(&t.id).and_then(|r| r.dialog.clone()) {
            return Err(err(
                ErrorCode::PageError,
                format!(
                    "a JavaScript {} is open in tab {} and the page is paused — answer it with the dialog tool first",
                    d.kind, t.id
                ),
            ));
        }
        Ok(())
    }

    /// Run Foxlite's page helper `cmd` in tab `t` (loading the helpers into
    /// the isolated world first if this document hasn't got them). Only an
    /// agent's `click` in its own tab runs with a user gesture; reading
    /// never does. In the owner's tab: `policy::helper_args`.
    fn helper(&self, t: &Target, cmd: &str, args: Value, timeout: Duration) -> R<Value> {
        let args = policy::helper_args(args, t.own).map_err(|e| err(ErrorCode::Denied, e))?;
        self.no_dialog(t)?;
        let _working = Working::begin(self.app, t);
        let gesture = t.own && cmd == "act" && args["action"] == "click";
        let call_args = vec![
            ("cmd".to_string(), cmd.to_string()),
            ("args".to_string(), args.to_string()),
        ];
        let wait = timeout + Duration::from_secs(3);
        let mut out = self.js(t, RUN_BODY.into(), call_args.clone(), true, gesture, wait)?;
        if out.as_str() == Some("\u{1}missing") {
            self.js(
                t,
                HELPERS_JS.into(),
                Vec::new(),
                true,
                false,
                Duration::from_secs(10),
            )?;
            out = self.js(t, RUN_BODY.into(), call_args, true, gesture, wait)?;
        }
        let text = out
            .as_str()
            .ok_or_else(|| err(ErrorCode::Internal, "unexpected helper result"))?;
        let v: Value = serde_json::from_str(text).map_err(|e| {
            err(
                ErrorCode::Internal,
                format!("unexpected helper result: {e}"),
            )
        })?;
        if let Some(e) = v.get("error").and_then(Value::as_str) {
            let code = match v.get("code").and_then(Value::as_str) {
                Some("invalid") => ErrorCode::InvalidArgs,
                Some("not_found") => ErrorCode::NotFound,
                Some("timeout") => ErrorCode::Timeout,
                _ => ErrorCode::PageError,
            };
            // The helpers keep what the page said (an element's name, a
            // select's options) in `detail`, out of the message.
            let mut e = err(code, policy::cap(e.to_string(), 500));
            if let Some(d) = v.get("detail").and_then(Value::as_str) {
                e = e.with_page(
                    &self.page_state(t.id).0,
                    policy::cap(d.to_string(), policy::MAX_ERROR_DETAIL),
                );
            }
            return Err(e);
        }
        Ok(v)
    }

    /// What pictures of the owner's tab must not show now.
    fn covers(&self, t: &Target) -> R<policy::Covers> {
        let found = self.helper(t, "fields", json!({}), Duration::from_secs(5))?;
        policy::Covers::read(found).map_err(|e| err(ErrorCode::Denied, e))
    }
}

// ---- argument structs ------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenArgs {
    url: Option<String>,
    wait: Option<String>,
    timeout_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TabOnly {
    tab: Option<TabArg>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CloseArgs {
    tab: Option<TabArg>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NavigateArgs {
    tab: Option<TabArg>,
    url: String,
    wait: Option<String>,
    timeout_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryArgs {
    tab: Option<TabArg>,
    timeout_ms: Option<u64>,
    #[serde(default)]
    bypass_cache: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitArgs {
    tab: Option<TabArg>,
    #[serde(default)]
    load: bool,
    text: Option<String>,
    selector: Option<String>,
    #[serde(default)]
    gone: bool,
    url_contains: Option<String>,
    #[serde(default)]
    idle: bool,
    timeout_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    tab: Option<TabArg>,
    url: Option<String>,
    selector: Option<String>,
    mode: Option<String>,
    #[serde(default)]
    whole: bool,
    max_chars: Option<usize>,
    offset: Option<usize>,
    timeout_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LinksArgs {
    tab: Option<TabArg>,
    url: Option<String>,
    filter: Option<String>,
    #[serde(default)]
    same_site: bool,
    selector: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FindArgs {
    tab: Option<TabArg>,
    url: Option<String>,
    query: String,
    #[serde(default)]
    regex: bool,
    #[serde(default)]
    case_sensitive: bool,
    context: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    query: String,
    engine: Option<String>,
    limit: Option<usize>,
    tab: Option<TabArg>,
    timeout_ms: Option<u64>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Locator {
    #[serde(rename = "ref")]
    r#ref: Option<String>,
    selector: Option<String>,
    label: Option<String>,
}

impl Locator {
    fn check(&self) -> R<()> {
        if let Some(r) = &self.r#ref {
            policy::check_ref(r).map_err(invalid)?;
        }
        if let Some(s) = &self.selector {
            policy::check_text("selector", s, 2000).map_err(invalid)?;
        }
        if let Some(l) = &self.label {
            policy::check_text("label", l, 500).map_err(invalid)?;
        }
        Ok(())
    }
    fn given(&self) -> bool {
        self.r#ref.is_some() || self.selector.is_some() || self.label.is_some()
    }
    fn json(&self) -> Value {
        json!({"ref": self.r#ref, "selector": self.selector, "label": self.label})
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShotArgs {
    tab: Option<TabArg>,
    url: Option<String>,
    #[serde(default)]
    full_page: bool,
    width: Option<u32>,
    #[serde(rename = "ref")]
    r#ref: Option<String>,
    selector: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PdfArgs {
    tab: Option<TabArg>,
    url: Option<String>,
    paper: Option<String>,
    #[serde(default)]
    landscape: bool,
    background: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotArgs {
    tab: Option<TabArg>,
    url: Option<String>,
    selector: Option<String>,
    #[serde(default)]
    interactive: bool,
    #[serde(default)]
    in_viewport: bool,
    max_items: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActArgs {
    tab: Option<TabArg>,
    #[serde(rename = "ref")]
    r#ref: Option<String>,
    selector: Option<String>,
    label: Option<String>,
    // click
    #[serde(default)]
    double: bool,
    button: Option<String>,
    #[serde(default)]
    force: bool,
    // type
    text: Option<String>,
    #[serde(default)]
    append: bool,
    #[serde(default)]
    submit: bool,
    // press
    key: Option<String>,
    // select
    value: Option<String>,
    values: Option<Vec<String>>,
    // check
    checked: Option<bool>,
    // scroll
    to: Option<String>,
    by: Option<i64>,
    timeout_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DialogArgs {
    tab: Option<TabArg>,
    action: String,
    text: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvalArgs {
    tab: Option<TabArg>,
    script: String,
    timeout_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConsoleArgs {
    tab: Option<TabArg>,
    level: Option<String>,
    #[serde(default)]
    keep: bool,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NetworkArgs {
    tab: Option<TabArg>,
    filter: Option<String>,
    #[serde(default)]
    failed: bool,
    #[serde(default)]
    keep: bool,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewportArgs {
    tab: Option<TabArg>,
    width: Option<u32>,
    height: Option<u32>,
    device_scale: Option<f64>,
    #[serde(default)]
    reset: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmulateArgs {
    tab: Option<TabArg>,
    user_agent: Option<String>,
    color_scheme: Option<String>,
    reduced_motion: Option<String>,
}

// ---- dispatch ------------------------------------------------------------------------

/// Run tool `tool` for `caller`. Logs the call (tool, tab, URL).
pub fn run(
    app: &AppHandle,
    caller: &Caller,
    tool: &str,
    args: Value,
    cancel: &AtomicBool,
) -> R<ToolResult> {
    let ctx = Ctx {
        app,
        caller,
        cancel,
        touched: Cell::new(None),
    };
    if !super::server::running() {
        return Err(err(ErrorCode::Unavailable, "agent control is off"));
    }
    let notice = hub().notices.remove(&caller.client);
    let refusals: std::collections::HashMap<usize, u64> =
        hub().tabs.iter().map(|(id, t)| (*id, t.refusals)).collect();
    let mut out = dispatch(&ctx, tool, args).map(|mut r| {
        r.summary = policy::cap(r.summary, 2000);
        if let Some(p) = &mut r.page {
            p.text = policy::cap(std::mem::take(&mut p.text), policy::MAX_RESULT_CHARS);
        }
        let size = serde_json::to_vec(&r.data).map_or(0, |v| v.len());
        if size > policy::MAX_DATA_BYTES {
            r.data = json!({"left_out": format!(
                "data too large ({} MB) — the text has the answer; ask for less",
                size >> 20
            )});
        }
        r
    });
    // Something the page tried during the call was refused (a navigation
    // off the web, a file chooser): an error, whatever else happened. One
    // that came after an earlier call had answered (a script's navigation
    // decided a moment later): a note with this one.
    let mut notice = notice;
    if let Some(id) = ctx.touched.get() {
        let after = hub().tabs.get_mut(&id).map(|t| {
            let told = t.refusals_told;
            t.refusals_told = t.refusals;
            (t.refusals, told, t.last_refusal.clone())
        });
        if let Some((n, told, why)) = after {
            if n > refusals.get(&id).copied().unwrap_or(0) {
                if out.is_ok() {
                    out = Err(err(ErrorCode::Denied, format!("Tab {id}: {why}")));
                }
            } else if n > told {
                let earlier = format!("Note: in tab {id}, after your last call — {why}.");
                notice = Some(match notice {
                    Some(n) => format!("{n} {earlier}"),
                    None => earlier,
                });
            }
        }
    }
    // What the owner changed meanwhile (tabs closed…).
    if let Some(n) = notice {
        match &mut out {
            Ok(r) => r.summary = format!("{n}\n{}", r.summary),
            Err(e) => e.message = format!("{} ({n})", e.message),
        }
    }
    // Nothing leaves with terminal controls or bidi overrides in it.
    match &mut out {
        Ok(r) => super::wire::clean_result(r),
        Err(e) => super::wire::clean_error(e),
    }
    let tab = ctx.touched.get();
    let url = tab
        .and_then(|id| state::lock(app).tab(id).map(|t| t.url.clone()))
        .unwrap_or_default();
    let outcome = match &out {
        Ok(_) => "ok".to_string(),
        Err(e) => serde_json::to_value(e.code)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default(),
    };
    hub().log.push(Activity {
        time: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        client: caller.name.clone(),
        tool: tool.to_string(),
        tab,
        url: if url.starts_with("http") {
            url
        } else {
            String::new()
        },
        outcome,
    });
    out
}

fn dispatch(ctx: &Ctx, tool: &str, args: Value) -> R<ToolResult> {
    match tool {
        "open" => open(ctx, parse(args)?),
        "tabs" => {
            let _: TabOnly = parse(args)?;
            list(ctx)
        }
        "close" => close(ctx, parse(args)?),
        "navigate" => navigate(ctx, parse(args)?),
        "back" | "forward" | "reload" => history(ctx, tool, parse(args)?),
        "wait" => wait(ctx, parse(args)?),
        "read" => read(ctx, parse(args)?),
        "links" => links(ctx, parse(args)?),
        "find" => find(ctx, parse(args)?),
        "search" => search(ctx, parse(args)?),
        "screenshot" => screenshot(ctx, parse(args)?),
        "pdf" => pdf(ctx, parse(args)?),
        "snapshot" => snapshot(ctx, parse(args)?),
        "click" | "type" | "press" | "select" | "check" | "hover" | "scroll" => {
            act(ctx, tool, parse(args)?)
        }
        "dialog" => dialog(ctx, parse(args)?),
        "evaluate" => evaluate(ctx, parse(args)?),
        "console" => console(ctx, parse(args)?),
        "network" => network(ctx, parse(args)?),
        "set_viewport" => viewport(ctx, parse(args)?),
        "emulate" => emulate(ctx, parse(args)?),
        "page_info" => {
            let a: TabOnly = parse(args)?;
            page_info(ctx, a.tab.unwrap_or_default())
        }
        other => Err(err(
            ErrorCode::UnknownTool,
            format!("unknown tool {other:?}"),
        )),
    }
}

fn wait_mode(w: Option<&str>) -> R<bool> {
    match w.unwrap_or("load") {
        "load" => Ok(true),
        "none" => Ok(false),
        other => Err(invalid(format!(
            "wait must be \"load\" or \"none\", not {other:?}"
        ))),
    }
}

// ---- tools: tabs and navigation -----------------------------------------------------

fn open(ctx: &Ctx, a: OpenArgs) -> R<ToolResult> {
    let wait = wait_mode(a.wait.as_deref())?;
    let timeout = policy::timeout_ms(a.timeout_ms, 15_000, 60_000);
    let url = a
        .url
        .as_deref()
        .map(|u| policy::check_url(u).map_err(invalid))
        .transpose()?;
    let blank = url.is_none();
    let id = ctx.open_tab(url)?;
    if blank {
        return Ok(ToolResult {
            summary: format!("Opened tab {id} (blank, in the background); it is your current tab"),
            data: json!({"tab": id}),
            ..Default::default()
        });
    }
    let loaded = if wait {
        ctx.wait_nav(id, &NavSnap::default(), timeout)?
    } else {
        Loaded {
            done: false,
            error: None,
            waited: Duration::ZERO,
        }
    };
    Ok(ctx.load_result(id, "opened in the background (your current tab)", &loaded))
}

fn list(ctx: &Ctx) -> R<ToolResult> {
    let current = ctx.current();
    let mut rows = Vec::new();
    {
        let st = state::lock(ctx.app);
        for t in st.all_tabs() {
            if t.agent
                .as_ref()
                .is_none_or(|a| a.client != ctx.caller.client)
            {
                continue;
            }
            rows.push(json!({
                "tab": t.id,
                "url": t.url,
                "title": t.title,
                "loading": t.loading,
                "asleep": t.discarded,
                "current": current == Some(t.id),
            }));
        }
    }
    let read_active = store::lock(ctx.app).settings.agents_read_active;
    let mut text: Vec<String> = rows
        .iter()
        .map(|r| {
            let mut flags = Vec::new();
            if r["current"] == true {
                flags.push("current");
            }
            if r["asleep"] == true {
                flags.push("asleep");
            }
            if r["loading"] == true {
                flags.push("loading");
            }
            let f = if flags.is_empty() {
                String::new()
            } else {
                format!(" ({})", flags.join(", "))
            };
            format!(
                "[{}]{f} {} — {}",
                r["tab"],
                r["title"].as_str().unwrap_or(""),
                r["url"].as_str().unwrap_or("")
            )
        })
        .collect();
    if read_active {
        if let Ok(t) = ctx.resolve(TabArg::Active, Access::Read) {
            let (url, title, ..) = ctx.page_state(t.id);
            text.push(format!(
                "[active] (the owner's tab, read-only) {title} — {url}"
            ));
            rows.push(json!({"tab": "active", "url": url, "title": title, "owner": true}));
        }
    }
    ctx.touched.set(None);
    let n = rows.len();
    Ok(ToolResult {
        summary: format!(
            "{n} tab{} · limit {} per agent",
            if n == 1 { "" } else { "s" },
            super::max_tabs(ctx.app)
        ),
        page: (!text.is_empty()).then(|| PageText {
            source: "foxlite:tabs".into(),
            text: text.join("\n"),
        }),
        data: Value::Array(rows),
        ..Default::default()
    })
}

fn close(ctx: &Ctx, a: CloseArgs) -> R<ToolResult> {
    let ids: Vec<usize> = match a.tab.unwrap_or_default() {
        TabArg::All => state::lock(ctx.app)
            .all_tabs()
            .filter(|t| {
                t.agent
                    .as_ref()
                    .is_some_and(|m| m.client == ctx.caller.client)
            })
            .map(|t| t.id)
            .collect(),
        t => {
            // One of the caller's own tabs can always be closed — even one
            // `policy::decide` won't let it use any more.
            let mine = match t {
                TabArg::Id(n) => Some(n),
                TabArg::Current => ctx.current(),
                _ => None,
            }
            .filter(|id| {
                state::lock(ctx.app).tab(*id).is_some_and(|t| {
                    t.agent
                        .as_ref()
                        .is_some_and(|a| a.client == ctx.caller.client)
                })
            });
            match mine {
                Some(id) => {
                    ctx.touched.set(Some(id));
                    vec![id]
                }
                None => {
                    let target = ctx.resolve(t, Access::Act)?;
                    if !target.own {
                        return Err(err(ErrorCode::Denied, "only your own tabs can be closed"));
                    }
                    vec![target.id]
                }
            }
        }
    };
    let n = ids.len();
    let closing = ids.clone();
    main_sync(ctx.app, move |app| {
        for id in closing {
            tabs::close_tab_now(app, id);
        }
    })?;
    {
        let mut h = hub();
        h.current.retain(|_, v| !ids.contains(v));
    }
    super::changed(ctx.app);
    Ok(ToolResult {
        summary: format!("Closed {n} tab{}", if n == 1 { "" } else { "s" }),
        data: json!({"closed": ids}),
        ..Default::default()
    })
}

fn navigate(ctx: &Ctx, a: NavigateArgs) -> R<ToolResult> {
    let wait = wait_mode(a.wait.as_deref())?;
    let timeout = policy::timeout_ms(a.timeout_ms, 15_000, 60_000);
    let url = policy::check_url(&a.url).map_err(invalid)?;
    let t = ctx.resolve(a.tab.unwrap_or_default(), Access::Act)?;
    let before = ctx.page_state(t.id).0;
    // Only the fragment changes: no load to wait for.
    let same_doc = Url::parse(&before).ok().is_some_and(|b| {
        let (mut b, mut u) = (b, url.clone());
        b.set_fragment(None);
        u.set_fragment(None);
        b == u && url.fragment().is_some()
    });
    let snap = ctx.navigate(&t, &a.url, url)?;
    let loaded = if wait && !same_doc {
        ctx.wait_nav(t.id, &snap, timeout)?
    } else {
        Loaded {
            done: same_doc,
            error: None,
            waited: Duration::ZERO,
        }
    };
    Ok(ctx.load_result(t.id, "navigated", &loaded))
}

fn history(ctx: &Ctx, which: &str, a: HistoryArgs) -> R<ToolResult> {
    let timeout = policy::timeout_ms(a.timeout_ms, 15_000, 60_000);
    let t = ctx.resolve(a.tab.unwrap_or_default(), Access::Act)?;
    let (can_back, can_forward) = state::lock(ctx.app)
        .tab(t.id)
        .map(|t| (t.can_back, t.can_forward))
        .unwrap_or_default();
    if which == "back" && !can_back {
        return Err(err(ErrorCode::PageError, "there is no page to go back to"));
    }
    if which == "forward" && !can_forward {
        return Err(err(
            ErrorCode::PageError,
            "there is no page to go forward to",
        ));
    }
    let before = ctx.page_state(t.id).0;
    let snap = ctx.snap(t.id);
    let (label, w, bypass) = (t.label.clone(), which.to_string(), a.bypass_cache);
    main_sync(ctx.app, move |app| {
        if let Some(v) = app.get_webview(&label) {
            match w.as_str() {
                "back" => {
                    crate::native::go_back(&v);
                }
                "forward" => {
                    crate::native::go_forward(&v);
                }
                _ if bypass => {
                    crate::native::reload_from_origin(&v);
                }
                _ => {
                    let _ = v.reload();
                }
            }
        }
    })?;
    // A same-document history step changes the URL without a load.
    let started = ctx.nav_started(t.id, &snap, &before, Duration::from_millis(1500));
    let committed = hub()
        .tabs
        .get(&t.id)
        .is_some_and(|r| r.commits > snap.commits || r.fails > snap.fails);
    let loading = state::lock(ctx.app).tab(t.id).is_some_and(|t| t.loading);
    let loaded = if started && (committed || loading) {
        ctx.wait_nav(t.id, &snap, timeout)?
    } else {
        Loaded {
            done: true,
            error: None,
            waited: Duration::ZERO,
        }
    };
    Ok(ctx.load_result(t.id, which, &loaded))
}

fn wait(ctx: &Ctx, a: WaitArgs) -> R<ToolResult> {
    let timeout = policy::timeout_ms(a.timeout_ms, 10_000, 60_000);
    let t = ctx.resolve(a.tab.unwrap_or_default(), Access::Read)?;
    let start = Instant::now();
    if a.load {
        loop {
            ctx.check_cancel()?;
            let loading = state::lock(ctx.app).tab(t.id).is_some_and(|t| t.loading);
            if !loading {
                break;
            }
            if start.elapsed() >= timeout {
                return Err(err(ErrorCode::Timeout, "the page is still loading"));
            }
            wait_event(Duration::from_millis(250));
        }
    }
    if let Some(u) = &a.url_contains {
        policy::check_text("url_contains", u, 2000).map_err(invalid)?;
        loop {
            ctx.check_cancel()?;
            ctx.still_readable(&t)?;
            if ctx.page_state(t.id).0.contains(u.as_str()) {
                break;
            }
            if start.elapsed() >= timeout {
                return Err(err(
                    ErrorCode::Timeout,
                    format!("the URL didn't come to contain {u:?}"),
                ));
            }
            wait_event(Duration::from_millis(250));
        }
    }
    if a.text.is_some() || a.selector.is_some() || a.idle {
        if let Some(s) = &a.text {
            policy::check_text("text", s, 500).map_err(invalid)?;
        }
        if let Some(s) = &a.selector {
            policy::check_text("selector", s, 2000).map_err(invalid)?;
        }
        let left = timeout.saturating_sub(start.elapsed());
        ctx.helper(
            &t,
            "wait",
            json!({"text": a.text, "selector": a.selector, "gone": a.gone, "idle": a.idle, "timeout_ms": left.as_millis() as u64}),
            left,
        )?;
    }
    Ok(ToolResult {
        summary: format!(
            "Tab {} · condition met after {:.1} s",
            t.id,
            start.elapsed().as_secs_f64()
        ),
        data: json!({"tab": t.id, "waited_ms": start.elapsed().as_millis() as u64}),
        ..Default::default()
    })
}

// ---- tools: reading ------------------------------------------------------------------

fn read(ctx: &Ctx, a: ReadArgs) -> R<ToolResult> {
    let timeout = policy::timeout_ms(a.timeout_ms, 15_000, 60_000);
    let mode = a.mode.as_deref().unwrap_or("markdown");
    if !matches!(mode, "markdown" | "text" | "html") {
        return Err(invalid("mode must be markdown, text or html"));
    }
    if let Some(s) = &a.selector {
        policy::check_text("selector", s, 2000).map_err(invalid)?;
    }
    let max = a
        .max_chars
        .unwrap_or(policy::READ_DEFAULT_CHARS)
        .clamp(200, policy::READ_MAX_CHARS);
    let offset = a.offset.unwrap_or(0);
    let t = ctx.target(a.tab, a.url.as_deref(), Access::Read, timeout)?;
    let v = ctx.helper(
        &t,
        "read",
        json!({"selector": a.selector, "mode": mode, "whole": a.whole, "settle_ms": 2500}),
        Duration::from_secs(20),
    )?;
    let body = v.get("text").and_then(Value::as_str).unwrap_or("");
    let url = v
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let title = v.get("title").and_then(Value::as_str).unwrap_or("");
    let (chunk, next, total) = policy::page(body, offset, max);
    let mut text = String::new();
    if offset == 0 {
        text.push_str(&format!(
            "# {}\nURL: {url}\n",
            if title.is_empty() {
                "(untitled)"
            } else {
                title
            }
        ));
        for (k, label) in [("byline", "By"), ("date", "Published"), ("site", "Site")] {
            if let Some(s) = v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                text.push_str(&format!("{label}: {s}\n"));
            }
        }
        text.push('\n');
    }
    text.push_str(&chunk);
    if let Some(n) = next {
        text.push_str(&format!(
            "\n\n[… {} more characters: read again with offset={n}]",
            total - n
        ));
    }
    let end = next.unwrap_or(total);
    let (_, _, status, ..) = ctx.page_state(t.id);
    let status_s = if status > 0 && t.own {
        format!(" · HTTP {status}")
    } else {
        String::new()
    };
    Ok(ToolResult {
        summary: format!(
            "Tab {} · {mode}{} · characters {offset}–{end} of {total}{}{status_s}",
            t.id,
            if a.whole || a.selector.is_some() || mode != "markdown" {
                ""
            } else {
                " (main content)"
            },
            next.map(|n| format!(" · next offset {n}"))
                .unwrap_or_default()
        ),
        page: Some(PageText {
            source: url.clone(),
            text,
        }),
        data: json!({"tab": t.id, "url": url, "title": title, "offset": offset, "next_offset": next, "total_chars": total}),
        ..Default::default()
    })
}

fn links(ctx: &Ctx, a: LinksArgs) -> R<ToolResult> {
    if let Some(s) = &a.selector {
        policy::check_text("selector", s, 2000).map_err(invalid)?;
    }
    if let Some(f) = &a.filter {
        policy::check_text("filter", f, 500).map_err(invalid)?;
    }
    let limit = a.limit.unwrap_or(200).clamp(1, 1000);
    let t = ctx.target(
        a.tab,
        a.url.as_deref(),
        Access::Read,
        Duration::from_secs(15),
    )?;
    let v = ctx.helper(
        &t,
        "links",
        json!({"filter": a.filter, "same_site": a.same_site, "selector": a.selector, "limit": limit}),
        Duration::from_secs(10),
    )?;
    let list = v.get("links").cloned().unwrap_or(json!([]));
    let total = v.get("total").and_then(Value::as_u64).unwrap_or(0);
    let lines: Vec<String> = list
        .as_array()
        .map(|a| {
            a.iter()
                .map(|l| {
                    let text = l["text"].as_str().unwrap_or("").replace(['[', ']'], "");
                    format!(
                        "- [{}]({})",
                        if text.is_empty() { "(no text)" } else { &text },
                        l["url"].as_str().unwrap_or("")
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let url = ctx.page_state(t.id).0;
    Ok(ToolResult {
        summary: format!(
            "Tab {} · {} link{} (of {total})",
            t.id,
            lines.len(),
            if lines.len() == 1 { "" } else { "s" }
        ),
        page: Some(PageText {
            source: url,
            text: lines.join("\n"),
        }),
        data: list,
        ..Default::default()
    })
}

fn find(ctx: &Ctx, a: FindArgs) -> R<ToolResult> {
    policy::check_text("query", &a.query, 500).map_err(invalid)?;
    let t = ctx.target(
        a.tab,
        a.url.as_deref(),
        Access::Read,
        Duration::from_secs(15),
    )?;
    // A regular expression can't be stopped once it runs (catastrophic
    // backtracking would hang the page's process): never in the owner's
    // tab — plain text there.
    if a.regex && !t.own {
        return Err(err(
            ErrorCode::Denied,
            "regex search runs only in your own tabs — search the owner's tab for plain text",
        ));
    }
    let v = ctx.helper(
        &t,
        "find",
        json!({
            "query": a.query, "regex": a.regex, "case_sensitive": a.case_sensitive,
            "context": a.context.unwrap_or(120).min(1000), "limit": a.limit.unwrap_or(20).clamp(1, 200),
        }),
        Duration::from_secs(10),
    )?;
    let matches = v.get("matches").cloned().unwrap_or(json!([]));
    let total = v.get("total").and_then(Value::as_u64).unwrap_or(0);
    let mut text = String::new();
    for (i, m) in matches.as_array().into_iter().flatten().enumerate() {
        text.push_str(&format!(
            "{}. …{}…\n",
            i + 1,
            m["text"].as_str().unwrap_or("")
        ));
        if let Some(h) = m["heading"].as_str().filter(|h| !h.is_empty()) {
            text.push_str(&format!("   (under “{h}”)\n"));
        }
    }
    let url = ctx.page_state(t.id).0;
    Ok(ToolResult {
        summary: format!(
            "Tab {} · {total} match{}",
            t.id,
            if total == 1 { "" } else { "es" }
        ),
        page: Some(PageText { source: url, text }),
        data: json!({"total": total, "matches": matches}),
        ..Default::default()
    })
}

const ENGINES: &[&str] = &[
    "duckduckgo",
    "google",
    "bing",
    "brave",
    "ecosia",
    "startpage",
    "yahoo",
];

fn search(ctx: &Ctx, a: SearchArgs) -> R<ToolResult> {
    policy::check_text("query", a.query.trim(), 1000).map_err(invalid)?;
    let engine = match a.engine {
        Some(e) if ENGINES.contains(&e.as_str()) => e,
        Some(e) => return Err(invalid(format!("unknown engine {e:?}"))),
        None => {
            let e = store::lock(ctx.app).settings.search_engine.clone();
            if ENGINES.contains(&e.as_str()) {
                e
            } else {
                "duckduckgo".into()
            }
        }
    };
    let limit = a.limit.unwrap_or(10).clamp(1, 50);
    let timeout = policy::timeout_ms(a.timeout_ms, 15_000, 60_000);
    let url = url_util::search_url(&engine, &a.query)
        .ok_or_else(|| invalid("can't make a search URL"))?;
    let t = ctx.target(a.tab, Some(url.as_str()), Access::Act, timeout)?;
    let v = ctx.helper(
        &t,
        "serp",
        json!({"engine": engine, "limit": limit, "timeout_ms": 6000}),
        Duration::from_secs(9),
    )?;
    let results = v.get("results").cloned().unwrap_or(json!([]));
    let page_url = ctx.page_state(t.id).0;
    let n = results.as_array().map_or(0, Vec::len);
    if n == 0 {
        // Couldn't parse it: the page as Markdown.
        let md = ctx.helper(
            &t,
            "read",
            json!({"mode": "markdown", "whole": true, "settle_ms": 1500}),
            Duration::from_secs(15),
        )?;
        let body = md.get("text").and_then(Value::as_str).unwrap_or("");
        let (chunk, _, _) = policy::page(body, 0, policy::READ_DEFAULT_CHARS);
        return Ok(ToolResult {
            summary: format!("Search ({engine}) in tab {} · results not recognised — the results page as Markdown", t.id),
            page: Some(PageText { source: page_url, text: chunk }),
            data: json!({"engine": engine, "results": []}),
            ..Default::default()
        });
    }
    let mut text = String::new();
    for (i, r) in results.as_array().into_iter().flatten().enumerate() {
        text.push_str(&format!(
            "{}. {}\n   {}\n",
            i + 1,
            r["title"].as_str().unwrap_or(""),
            r["url"].as_str().unwrap_or("")
        ));
        if let Some(s) = r["snippet"].as_str().filter(|s| !s.is_empty()) {
            text.push_str(&format!("   {s}\n"));
        }
    }
    Ok(ToolResult {
        summary: format!(
            "Search ({engine}) in tab {} · {n} result{}",
            t.id,
            if n == 1 { "" } else { "s" }
        ),
        page: Some(PageText {
            source: page_url,
            text,
        }),
        data: json!({"engine": engine, "tab": t.id, "results": results}),
        ..Default::default()
    })
}

// ---- tools: seeing ------------------------------------------------------------------

fn screenshot(ctx: &Ctx, a: ShotArgs) -> R<ToolResult> {
    let loc = Locator {
        r#ref: a.r#ref.clone(),
        selector: a.selector.clone(),
        label: None,
    };
    loc.check()?;
    let t = ctx.target(
        a.tab,
        a.url.as_deref(),
        Access::Read,
        Duration::from_secs(15),
    )?;
    let info = ctx.helper(&t, "info", json!({}), Duration::from_secs(5))?;
    let vw = info["innerWidth"].as_f64().unwrap_or(1280.0).max(1.0);
    let default_w = vw.min(1600.0);
    let width = a
        .width
        .map(f64::from)
        .unwrap_or(default_w)
        .clamp(64.0, 3000.0);
    let covers = if t.own { None } else { Some(ctx.covers(&t)?) };
    // (Drawn whole, a page is laid out anew: the boxes would be elsewhere.)
    if a.full_page && covers.as_ref().is_some_and(|c| !c.is_empty()) {
        return Err(err(
            ErrorCode::Denied,
            "the owner's page has filled form fields or frames in it, which pictures of their \
             tab don't show — take it without full_page (they are painted over there)",
        ));
    }
    let (tx, rx) = mpsc::channel();
    let label = t.label.clone();
    let what;
    let _working = Working::begin(ctx.app, &t);
    if a.full_page {
        what = "full page".to_string();
        let guard = ctx.guard(&t);
        main_async(ctx.app, move |app| match app.get_webview(&label) {
            Some(v) => mac::full_page(
                &v,
                width,
                policy::MAX_FULL_PAGE_HEIGHT,
                guard,
                Box::new(move |r| {
                    let _ = tx.send(r);
                }),
            ),
            None => {
                let _ = tx.send(Err("the tab's page is gone".into()));
            }
        });
    } else {
        let rect = if loc.given() {
            // Never scrolls the owner's tab (only what is in view).
            let r = ctx.helper(
                &t,
                "rect",
                json!({"locator": loc.json(), "scroll": t.own}),
                Duration::from_secs(5),
            )?;
            let num = |k: &str| {
                r[k].as_f64()
                    .filter(|v| v.is_finite())
                    .unwrap_or(0.0)
                    .clamp(0.0, 100_000.0)
            };
            let (x, y, w, h) = (num("x"), num("y"), num("width"), num("height"));
            if w < 1.0 || h < 1.0 {
                return Err(err(ErrorCode::PageError, "the element has no visible area"));
            }
            Some((x, y, w, h))
        } else {
            None
        };
        what = if rect.is_some() {
            "element".into()
        } else {
            "viewport".into()
        };
        let out_w = match rect {
            Some((_, _, w, _)) => a
                .width
                .map(f64::from)
                .unwrap_or(w.min(1600.0))
                .clamp(16.0, 3000.0),
            None => width,
        };
        let (guard, covers) = (ctx.guard(&t), covers.clone());
        main_async(ctx.app, move |app| match app.get_webview(&label) {
            Some(v) => mac::snapshot(
                &v,
                rect,
                out_w,
                covers,
                guard,
                Box::new(move |r| {
                    let _ = tx.send(r);
                }),
            ),
            None => {
                let _ = tx.send(Err("the tab's page is gone".into()));
            }
        });
    }
    let (png, w, h) = match ctx.recv(&rx, Duration::from_secs(20))? {
        Some(Ok(v)) => v,
        Some(Err(e)) if e.starts_with(GUARD_PREFIX) => {
            return Err(ctx.script_error(&t, e));
        }
        Some(Err(e)) => return Err(err(ErrorCode::PageError, format!("screenshot failed: {e}"))),
        None => return Err(err(ErrorCode::Timeout, "screenshot timed out")),
    };
    if covers.is_some_and(|before| ctx.covers(&t).ok() != Some(before)) {
        return Err(err(
            ErrorCode::PageError,
            "the owner's page changed while the picture was taken — try again",
        ));
    }
    if png.len() > policy::max_image_bytes() {
        return Err(err(
            ErrorCode::Limit,
            format!(
                "the picture is {} MB — ask for a smaller width",
                png.len() >> 20
            ),
        ));
    }
    use base64::Engine;
    let data = base64::engine::general_purpose::STANDARD.encode(&png);
    let url = ctx.page_state(t.id).0;
    // (A little is lost to rounding.)
    let page = |k: &str| info[k].as_f64().unwrap_or(0.0);
    let whole = page("docHeight") * f64::from(w) / page("docWidth").max(1.0);
    let cut = a.full_page && whole > f64::from(h) + 8.0;
    Ok(ToolResult {
        summary: format!(
            "Tab {} · {what} · PNG {w}×{h} ({} KB){}",
            t.id,
            png.len() / 1024,
            if cut {
                " · only the top: the page is taller"
            } else {
                ""
            }
        ),
        page: Some(PageText {
            source: url.clone(),
            text: format!("URL: {url}"),
        }),
        data: json!({"tab": t.id, "width": w, "height": h, "cut": cut}),
        image: Some(Image {
            mime: "image/png".into(),
            data,
            width: w,
            height: h,
        }),
        ..Default::default()
    })
}

fn pdf(ctx: &Ctx, a: PdfArgs) -> R<ToolResult> {
    let paper = a.paper.as_deref().unwrap_or("a4");
    let background = a.background.unwrap_or(true);
    let print = policy::Print::on(paper, a.landscape, background).map_err(invalid)?;
    let t = ctx.target(
        a.tab,
        a.url.as_deref(),
        Access::Read,
        Duration::from_secs(15),
    )?;
    // (On paper the owner's form fields couldn't be painted over.)
    if !t.own {
        return Err(err(ErrorCode::Denied, "only your own tabs"));
    }
    let _working = Working::begin(ctx.app, &t);
    let (tx, rx) = mpsc::channel();
    let (label, guard) = (t.label.clone(), ctx.guard(&t));
    main_async(ctx.app, move |app| match app.get_webview(&label) {
        Some(v) => mac::pdf(
            &v,
            print,
            guard,
            Box::new(move |r| {
                let _ = tx.send(r);
            }),
        ),
        None => {
            let _ = tx.send(Err("the tab's page is gone".into()));
        }
    });
    let pdf = match ctx.recv(&rx, Duration::from_secs(50))? {
        Some(Ok(pdf)) => pdf,
        Some(Err(e)) if e.starts_with(GUARD_PREFIX) => return Err(ctx.script_error(&t, e)),
        Some(Err(e)) => return Err(err(ErrorCode::PageError, format!("no PDF: {e}"))),
        None => return Err(err(ErrorCode::Timeout, "the PDF took too long")),
    };
    if pdf.len() > policy::MAX_FILE_BYTES {
        return Err(err(
            ErrorCode::Limit,
            format!("the PDF is {} MB: too large", pdf.len() >> 20),
        ));
    }
    use base64::Engine;
    let url = ctx.page_state(t.id).0;
    Ok(ToolResult {
        summary: format!("Tab {} · PDF ({} KB)", t.id, pdf.len().div_ceil(1024)),
        page: Some(PageText {
            source: url.clone(),
            text: format!("URL: {url}"),
        }),
        data: json!({"tab": t.id, "bytes": pdf.len()}),
        document: Some(Document {
            mime: "application/pdf".into(),
            data: base64::engine::general_purpose::STANDARD.encode(&pdf),
        }),
        ..Default::default()
    })
}

fn snapshot(ctx: &Ctx, a: SnapshotArgs) -> R<ToolResult> {
    if let Some(s) = &a.selector {
        policy::check_text("selector", s, 2000).map_err(invalid)?;
    }
    let t = ctx.target(
        a.tab,
        a.url.as_deref(),
        Access::Read,
        Duration::from_secs(15),
    )?;
    let v = ctx.helper(
        &t,
        "snapshot",
        json!({
            "selector": a.selector, "interactive": a.interactive, "in_viewport": a.in_viewport,
            "max_items": a.max_items.unwrap_or(400).clamp(10, 2000),
        }),
        Duration::from_secs(15),
    )?;
    let text = v
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let count = v.get("count").and_then(Value::as_u64).unwrap_or(0);
    let refs = v.get("refs").and_then(Value::as_u64).unwrap_or(0);
    let url = ctx.page_state(t.id).0;
    let more = if v.get("truncated").and_then(Value::as_bool) == Some(true) {
        " · cut at max_items (narrow it with selector or interactive)"
    } else {
        ""
    };
    Ok(ToolResult {
        summary: format!("Tab {} · {count} items, {refs} with refs{more}", t.id),
        page: Some(PageText { source: url, text }),
        data: json!({"tab": t.id, "count": count, "refs": refs}),
        ..Default::default()
    })
}

fn page_info(ctx: &Ctx, tab: TabArg) -> R<ToolResult> {
    let t = ctx.resolve(tab, Access::Read)?;
    let (url, title, status, loading, security) = ctx.page_state(t.id);
    let zoom = state::lock(ctx.app)
        .tab(t.id)
        .map(|t| t.zoom)
        .unwrap_or(1.0);
    let dialog = hub().tabs.get(&t.id).and_then(|r| r.dialog.clone());
    let info = if dialog.is_none() {
        ctx.helper(&t, "info", json!({}), Duration::from_secs(5))
            .ok()
    } else {
        None
    };
    let data = json!({
        "tab": t.id, "url": url, "title": title, "status": status,
        "load_state": if loading { "loading" } else { "complete" },
        "security": if security.is_empty() { "none" } else { security.as_str() },
        "zoom": zoom, "dialog": dialog, "page": info, "yours": t.own,
    });
    Ok(ToolResult {
        summary: format!(
            "Tab {} · {}{}",
            t.id,
            if loading { "loading" } else { "loaded" },
            if status > 0 {
                format!(" · HTTP {status}")
            } else {
                String::new()
            }
        ),
        page: Some(PageText {
            source: url,
            text: serde_json::to_string_pretty(&data).unwrap_or_default(),
        }),
        data,
        ..Default::default()
    })
}

// ---- tools: acting ---------------------------------------------------------------------

fn act(ctx: &Ctx, tool: &str, a: ActArgs) -> R<ToolResult> {
    let loc = Locator {
        r#ref: a.r#ref.clone(),
        selector: a.selector.clone(),
        label: a.label.clone(),
    };
    loc.check()?;
    let timeout = policy::timeout_ms(a.timeout_ms, 10_000, 60_000);
    let mut extra = json!({});
    match tool {
        "click" | "hover" | "check" | "select" if !loc.given() => {
            return Err(invalid(format!("{tool} needs ref, selector or label")))
        }
        "type" => {
            let text = a.text.clone().ok_or_else(|| invalid("type needs text"))?;
            if text.chars().count() > 100_000 || text.contains('\0') {
                return Err(invalid(
                    "text must be at most 100000 characters, without NULs",
                ));
            }
            extra = json!({"text": text, "append": a.append, "submit": a.submit});
        }
        "press" => {
            let key = a.key.clone().ok_or_else(|| invalid("press needs key"))?;
            policy::check_key(&key).map_err(invalid)?;
            extra = json!({"key": key});
        }
        "select" => {
            let values = match (&a.value, &a.values) {
                (Some(v), None) => vec![v.clone()],
                (None, Some(v)) if !v.is_empty() && v.len() <= 100 => v.clone(),
                _ => return Err(invalid("select needs value, or 1–100 values")),
            };
            for v in &values {
                policy::check_text("value", v, 1000).map_err(invalid)?;
            }
            extra = json!({"values": values});
        }
        "check" => extra = json!({"checked": a.checked.unwrap_or(true)}),
        "click" => {
            let button = a.button.clone().unwrap_or_else(|| "left".into());
            if !matches!(button.as_str(), "left" | "middle" | "right") {
                return Err(invalid("button must be left, middle or right"));
            }
            extra = json!({"double": a.double, "button": button, "force": a.force});
        }
        "scroll" => {
            if let Some(to) = &a.to {
                if !matches!(to.as_str(), "top" | "bottom") {
                    return Err(invalid("to must be top or bottom"));
                }
            }
            if a.to.is_none() && a.by.is_none() && !loc.given() {
                return Err(invalid("scroll needs to, by, or an element"));
            }
            extra = json!({"to": a.to, "by": a.by});
        }
        _ => {}
    }
    let t = ctx.resolve(a.tab.unwrap_or_default(), Access::Act)?;
    let before_url = ctx.page_state(t.id).0;
    let snap = ctx.snap(t.id);
    let dialog_before = hub()
        .tabs
        .get(&t.id)
        .and_then(|r| r.dialog.as_ref().map(|d| d.seq));
    let tabs_before: Vec<usize> = mine(ctx);
    let v = ctx.helper(
        &t,
        "act",
        json!({"action": tool, "locator": loc.json(), "opts": extra}),
        Duration::from_secs(8),
    )?;
    // The action is dispatched just after the helper answers (so a dialog
    // it opens can't stall the call): watch what follows.
    let started = ctx.nav_started(
        t.id,
        &snap,
        &before_url,
        Duration::from_millis(if tool == "hover" || tool == "scroll" {
            150
        } else {
            600
        }),
    );
    let committed = hub()
        .tabs
        .get(&t.id)
        .is_some_and(|r| r.commits > snap.commits || r.fails > snap.fails);
    let loading = state::lock(ctx.app).tab(t.id).is_some_and(|t| t.loading);
    let mut loaded = None;
    if started && (committed || loading) {
        loaded = Some(ctx.wait_nav(t.id, &snap, timeout)?);
    }
    let dialog = hub()
        .tabs
        .get(&t.id)
        .and_then(|r| r.dialog.clone())
        .filter(|d| Some(d.seq) != dialog_before);
    let new_tabs: Vec<usize> = mine(ctx)
        .into_iter()
        .filter(|id| !tabs_before.contains(id))
        .collect();
    let (url, title, status, ..) = ctx.page_state(t.id);
    let mut changes = Vec::new();
    match &loaded {
        Some(l) => changes.push(match &l.error {
            Some(e) => format!("navigation failed: {e}"),
            None if l.done => format!("navigated (loaded in {:.1} s)", l.waited.as_secs_f64()),
            None => "navigated (still loading)".into(),
        }),
        None if url != before_url => changes.push("URL changed (same page)".into()),
        None => {}
    }
    if let Some(d) = &dialog {
        changes.push(format!(
            "a JavaScript {} opened — answer it with dialog",
            d.kind
        ));
    }
    if !new_tabs.is_empty() {
        changes.push(format!(
            "opened tab{} {}",
            if new_tabs.len() == 1 { "" } else { "s" },
            new_tabs
                .iter()
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if changes.is_empty() {
        changes.push("no navigation".into());
    }
    let mut text = String::new();
    if let Some(d) = v.get("target").and_then(Value::as_str) {
        text.push_str(&format!("Target: {d}\n"));
    }
    if let Some(n) = v.get("note").and_then(Value::as_str) {
        text.push_str(&format!("Note: {n}\n"));
    }
    if let Some(d) = &dialog {
        text.push_str(&format!("Dialog ({}): {}\n", d.kind, d.message));
    }
    text.push_str(&format!("URL: {url}\nTitle: {title}"));
    if let Some(s) = v.get("scroll") {
        text.push_str(&format!("\nScroll: {s}"));
    }
    Ok(ToolResult {
        summary: format!(
            "Tab {} · {tool} done · {}{}",
            t.id,
            changes.join(" · "),
            if status > 0 && loaded.is_some() {
                format!(" · HTTP {status}")
            } else {
                String::new()
            }
        ),
        page: Some(PageText {
            source: url.clone(),
            text,
        }),
        data: json!({
            "tab": t.id, "url": url, "navigated": loaded.is_some(), "dialog": dialog,
            "new_tabs": new_tabs, "result": v,
        }),
        ..Default::default()
    })
}

fn mine(ctx: &Ctx) -> Vec<usize> {
    state::lock(ctx.app)
        .all_tabs()
        .filter(|t| {
            t.agent
                .as_ref()
                .is_some_and(|a| a.client == ctx.caller.client)
        })
        .map(|t| t.id)
        .collect()
}

fn dialog(ctx: &Ctx, a: DialogArgs) -> R<ToolResult> {
    let accept = match a.action.as_str() {
        "accept" => true,
        "dismiss" => false,
        other => {
            return Err(invalid(format!(
                "action must be accept or dismiss, not {other:?}"
            )))
        }
    };
    if let Some(t) = &a.text {
        if t.chars().count() > 10_000 {
            return Err(invalid("text is too long"));
        }
    }
    let t = ctx.resolve(a.tab.unwrap_or_default(), Access::Act)?;
    let open = hub().tabs.get(&t.id).and_then(|r| r.dialog.clone());
    let Some(d) = open else {
        return Err(err(
            ErrorCode::NotFound,
            format!("no JavaScript dialog is open in tab {}", t.id),
        ));
    };
    let (label, text) = (t.label.clone(), a.text.clone());
    let answered = main_sync(ctx.app, move |_| mac::answer_dialog(&label, accept, text))?;
    if !answered {
        return Err(err(ErrorCode::NotFound, "the dialog was already closed"));
    }
    let url = ctx.page_state(t.id).0;
    Ok(ToolResult {
        summary: format!(
            "Tab {} · {} the {}",
            t.id,
            if accept { "accepted" } else { "dismissed" },
            d.kind
        ),
        page: Some(PageText {
            source: url,
            text: format!("The {} said: {}", d.kind, d.message),
        }),
        data: json!({"tab": t.id, "kind": d.kind, "accepted": accept}),
        ..Default::default()
    })
}

// ---- tools: developer ------------------------------------------------------------------

fn evaluate(ctx: &Ctx, a: EvalArgs) -> R<ToolResult> {
    if a.script.trim().is_empty() || a.script.chars().count() > 200_000 {
        return Err(invalid("script must be 1–200000 characters"));
    }
    let timeout = policy::timeout_ms(a.timeout_ms, 5_000, 30_000);
    let t = ctx.resolve(a.tab.unwrap_or_default(), Access::Act)?;
    if !t.own {
        return Err(err(
            ErrorCode::Denied,
            "evaluate runs only in your own tabs",
        ));
    }
    ctx.no_dialog(&t)?;
    let _working = Working::begin(ctx.app, &t);
    let start = Instant::now();
    // The agent's script is the function body itself (its own code, in the
    // page's world) — nothing is spliced into it.
    // No user gesture: an agent's script gets no user activation (no file
    // chooser, pop-up, fullscreen or clipboard) — `click` is for that.
    let v = ctx.js(&t, a.script, Vec::new(), false, false, timeout)?;
    let json = serde_json::to_string_pretty(&v).unwrap_or_default();
    let url = ctx.page_state(t.id).0;
    Ok(ToolResult {
        summary: format!(
            "Tab {} · evaluated in {} ms",
            t.id,
            start.elapsed().as_millis()
        ),
        page: Some(PageText {
            source: url,
            text: policy::cap(json, policy::MAX_RESULT_CHARS),
        }),
        data: json!({"tab": t.id, "result": v}),
        ..Default::default()
    })
}

fn own_tab(ctx: &Ctx, tab: Option<TabArg>, what: &str) -> R<Target> {
    let t = ctx.resolve(tab.unwrap_or_default(), Access::Read)?;
    if !t.own {
        return Err(err(
            ErrorCode::Denied,
            format!("{what} is only recorded in your own tabs"),
        ));
    }
    Ok(t)
}

fn console(ctx: &Ctx, a: ConsoleArgs) -> R<ToolResult> {
    let level = a.level.unwrap_or_else(|| "all".into());
    if !matches!(level.as_str(), "all" | "debug" | "info" | "warn" | "error") {
        return Err(invalid("level must be all, debug, info, warn or error"));
    }
    let t = own_tab(ctx, a.tab, "the console")?;
    let limit = a.limit.unwrap_or(200).clamp(1, 1000);
    let (entries, dropped) = hub()
        .tabs
        .get_mut(&t.id)
        .map(|r| {
            (
                r.capture.read_console(&level, a.keep, limit),
                r.capture.take_dropped(),
            )
        })
        .unwrap_or_default();
    let errors = entries.iter().filter(|e| e.level == "error").count();
    let lines: Vec<String> = entries
        .iter()
        .map(|e| {
            let kind = if e.kind == "console" {
                String::new()
            } else {
                format!(" ({})", e.kind)
            };
            let src = if e.source.is_empty() {
                String::new()
            } else {
                format!("  — {}", e.source)
            };
            format!("[{}]{kind} {}{src}", e.level, e.text)
        })
        .collect();
    let url = ctx.page_state(t.id).0;
    Ok(ToolResult {
        summary: format!(
            "Tab {} · {} new console message{} ({errors} error{}){}",
            t.id,
            entries.len(),
            if entries.len() == 1 { "" } else { "s" },
            if errors == 1 { "" } else { "s" },
            if dropped > 0 {
                format!(" · {dropped} messages dropped (the page sent too many too fast)")
            } else {
                String::new()
            }
        ),
        page: (!lines.is_empty()).then(|| PageText {
            source: url,
            text: lines.join("\n"),
        }),
        data: serde_json::to_value(&entries).unwrap_or(json!([])),
        ..Default::default()
    })
}

fn network(ctx: &Ctx, a: NetworkArgs) -> R<ToolResult> {
    let t = own_tab(ctx, a.tab, "network activity")?;
    let limit = a.limit.unwrap_or(200).clamp(1, 2000);
    let filter = a.filter.unwrap_or_default();
    if filter.chars().count() > 500 {
        return Err(invalid("filter must be at most 500 characters"));
    }
    let entries = hub()
        .tabs
        .get_mut(&t.id)
        .map(|r| r.capture.read_net(&filter, a.failed, a.keep, limit))
        .unwrap_or_default();
    let failed = entries.iter().filter(|e| e.failed()).count();
    let lines: Vec<String> = entries
        .iter()
        .map(|e| {
            let status = if e.status > 0 {
                e.status.to_string()
            } else {
                "—".into()
            };
            let size = e
                .size
                .map(|s| format!(" {:.1} kB", s as f64 / 1024.0))
                .unwrap_or_default();
            let ms = e
                .duration_ms
                .map(|d| format!(" {d} ms"))
                .unwrap_or_default();
            let error = if e.error.is_empty() {
                String::new()
            } else {
                format!("  ✗ {}", e.error)
            };
            format!(
                "{} {status} {}{size}{ms} {}{error}",
                e.method, e.kind, e.url
            )
        })
        .collect();
    let url = ctx.page_state(t.id).0;
    Ok(ToolResult {
        summary: format!(
            "Tab {} · {} request{} ({failed} failed)",
            t.id,
            entries.len(),
            if entries.len() == 1 { "" } else { "s" }
        ),
        page: (!lines.is_empty()).then(|| PageText {
            source: url,
            text: lines.join("\n"),
        }),
        data: serde_json::to_value(&entries).unwrap_or(json!([])),
        ..Default::default()
    })
}

fn viewport(ctx: &Ctx, a: ViewportArgs) -> R<ToolResult> {
    let t = ctx.resolve(a.tab.unwrap_or_default(), Access::Act)?;
    if !t.own {
        return Err(err(ErrorCode::Denied, "only your own tabs"));
    }
    let size = if a.reset {
        None
    } else {
        match (a.width, a.height) {
            (Some(w), Some(h)) if (200..=4000).contains(&w) && (200..=4000).contains(&h) => {
                Some((w as f64, h as f64))
            }
            (None, None) if a.device_scale.is_some() => {
                state::lock(ctx.app).tab(t.id).and_then(|t| t.viewport)
            }
            _ => return Err(invalid("give width and height (200–4000), or reset")),
        }
    };
    let scale = if a.reset { None } else { a.device_scale }.or_else(super::usual_scale);
    if let Some(s) = scale {
        if !(1.0..=3.0).contains(&s) {
            return Err(invalid("device_scale must be 1–3"));
        }
    }
    if let Some(r) = hub().tabs.get_mut(&t.id) {
        r.device_scale = scale;
    }
    let (id, label) = (t.id, t.label.clone());
    main_sync(ctx.app, move |app| {
        if let Some(tab) = state::lock(app).tab_mut(id) {
            tab.viewport = size;
        }
        crate::layout::relayout(app);
        if let Some(v) = app.get_webview(&label) {
            mac::set_device_scale(&v, scale);
        }
    })?;
    // Let the page take the new size in.
    std::thread::sleep(Duration::from_millis(150));
    let info = ctx
        .helper(&t, "info", json!({}), Duration::from_secs(5))
        .ok();
    let (w, h, dpr) = info
        .as_ref()
        .map(|i| {
            (
                i["innerWidth"].as_f64().unwrap_or(0.0),
                i["innerHeight"].as_f64().unwrap_or(0.0),
                i["dpr"].as_f64().unwrap_or(1.0),
            )
        })
        .unwrap_or_default();
    Ok(ToolResult {
        summary: format!(
            "Tab {} · viewport {} → page sees {w}×{h} at {dpr}×",
            t.id,
            match size {
                Some((w, h)) => format!("{w}×{h}"),
                None => "back to the usual size".into(),
            }
        ),
        data: json!({"tab": t.id, "width": w, "height": h, "device_scale": dpr}),
        ..Default::default()
    })
}

fn emulate(ctx: &Ctx, a: EmulateArgs) -> R<ToolResult> {
    let t = ctx.resolve(a.tab.unwrap_or_default(), Access::Act)?;
    if !t.own {
        return Err(err(ErrorCode::Denied, "only your own tabs"));
    }
    let mut done = Vec::new();
    let mut unsupported = Vec::new();
    if let Some(ua) = &a.user_agent {
        if ua.chars().count() > 1000 || ua.contains(['\n', '\r', '\0']) {
            return Err(invalid(
                "user_agent must be one line of at most 1000 characters",
            ));
        }
        let effective = if ua.is_empty() {
            store::lock(ctx.app).settings.user_agent.clone()
        } else {
            ua.clone()
        };
        if let Some(r) = hub().tabs.get_mut(&t.id) {
            r.user_agent = (!ua.is_empty()).then(|| ua.clone());
        }
        let label = t.label.clone();
        main_sync(ctx.app, move |app| {
            if let Some(v) = app.get_webview(&label) {
                crate::native::set_user_agent(&v, effective);
            }
        })?;
        done.push(if ua.is_empty() {
            "user agent reset".to_string()
        } else {
            "user agent set (applies to the next load)".to_string()
        });
    }
    if let Some(cs) = &a.color_scheme {
        let dark = match cs.as_str() {
            "dark" => Some(true),
            "light" => Some(false),
            "auto" => None,
            _ => return Err(invalid("color_scheme must be light, dark or auto")),
        };
        if let Some(r) = hub().tabs.get_mut(&t.id) {
            r.color_scheme = dark.map(|d| if d { "dark".into() } else { "light".into() });
        }
        let label = t.label.clone();
        main_sync(ctx.app, move |app| {
            if let Some(v) = app.get_webview(&label) {
                mac::set_color_scheme(&v, dark);
            }
        })?;
        done.push(format!("prefers-color-scheme: {cs}"));
    }
    if let Some(rm) = &a.reduced_motion {
        if !matches!(rm.as_str(), "reduce" | "no-preference") {
            return Err(invalid("reduced_motion must be reduce or no-preference"));
        }
        unsupported.push("reduced_motion (the page follows the system setting)");
    }
    if done.is_empty() && unsupported.is_empty() {
        return Err(invalid("give user_agent, color_scheme or reduced_motion"));
    }
    let mut summary = format!(
        "Tab {} · {}",
        t.id,
        if done.is_empty() {
            "nothing changed".into()
        } else {
            done.join(" · ")
        }
    );
    if !unsupported.is_empty() {
        summary.push_str(&format!(" · not supported: {}", unsupported.join("; ")));
    }
    Ok(ToolResult {
        summary,
        data: json!({"tab": t.id, "applied": done, "unsupported": unsupported}),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_parsed_strictly() {
        let a: ReadArgs = parse(json!({"url": "https://a.example/", "max_chars": 500})).unwrap();
        assert_eq!(a.max_chars, Some(500));
        assert!(parse::<ReadArgs>(json!({"urll": "x"})).is_err());
        assert!(parse::<ReadArgs>(json!("x")).is_err());
        assert!(parse::<NavigateArgs>(json!({})).is_err(), "url is required");
        let t: TabOnly = parse(Value::Null).unwrap();
        assert!(t.tab.is_none());
        let a: ActArgs = parse(json!({"ref": "e3", "text": "hi", "submit": true})).unwrap();
        assert_eq!(a.r#ref.as_deref(), Some("e3"));
        assert!(parse::<ActArgs>(json!({"ref": "e3", "js": "alert(1)"})).is_err());
        let c: CloseArgs = parse(json!({"tab": "all"})).unwrap();
        assert_eq!(c.tab, Some(TabArg::All));
    }

    #[test]
    fn locators_are_validated() {
        let ok = Locator {
            r#ref: Some("e4".into()),
            ..Default::default()
        };
        assert!(ok.check().is_ok() && ok.given());
        let bad = Locator {
            r#ref: Some("4".into()),
            ..Default::default()
        };
        assert!(bad.check().is_err());
        let empty = Locator {
            selector: Some(String::new()),
            ..Default::default()
        };
        assert!(empty.check().is_err());
        assert!(!Locator::default().given());
        assert_eq!(ok.json()["ref"], "e4");
    }

    #[test]
    fn the_isolated_entry_point_takes_values_not_source() {
        // Caller data never appears in the code WebKit runs: the body is a
        // constant; `cmd` and `args` are passed as argument values.
        assert!(RUN_BODY.contains("fx.run(cmd, JSON.parse(args))"));
        assert!(
            !RUN_BODY.contains('{')
                || RUN_BODY.matches('{').count() == RUN_BODY.matches('}').count()
        );
        assert!(wait_mode(Some("none")).is_ok() && wait_mode(Some("idle")).is_err());
    }
}
