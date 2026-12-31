//! Agent control: AI agents (Claude Code, Codex, any MCP client) and shell
//! scripts drive Foxlite through a control socket — off by default, and
//! costing nothing then (no thread, no socket, nothing in any page).
//!
//! The pieces:
//!   - `server.rs`: the Unix socket in Foxlite's data folder (owner-only),
//!     who is connecting (from the kernel, not from what they say), the
//!     owner's "allow?" prompt, and the connections;
//!   - `exec.rs`: the tools — reading pages as Markdown, search, snapshots
//!     and screenshots, clicks and typing, console and network, viewport;
//!   - `mac.rs`: their WebKit / AppKit side;
//!   - `js/`: the page-side helpers (an isolated content world, loaded on
//!     demand) and the capture scripts (agent tabs only);
//!   - pure parts: `wire` (the socket protocol), `tools` (the tool table),
//!     `policy` (which tab, which URL), `capture`, `activity`, `procinfo`.
//!
//! The clients — `foxlite mcp` and `foxlite ctl` — are this same executable
//! (`cli/`), run as a command-line program.
//!
//! Agent tabs are ordinary tabs with an `AgentMark` (`state.rs`): opened in
//! the background into the agent's tab group, badged in the strip, in a
//! temporary data store of their own unless the owner chose otherwise, kept
//! out of history and the session. An agent only ever sees its own tabs
//! (and, if the owner allows it, reads the tab the owner is looking at).

pub mod activity;
pub mod capture;
mod exec;
pub mod policy;
pub mod procinfo;
mod server;
pub mod sock;
pub mod tools;
pub mod wire;

#[cfg(target_os = "macos")]
pub(crate) mod mac;
/// The same, for WebView2.
#[cfg(windows)]
pub(crate) use crate::win::agent as mac;
#[cfg(not(any(target_os = "macos", windows)))]
#[path = "mac_stub.rs"]
pub(crate) mod mac;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter};

use crate::{state, store, tabs};

#[cfg(debug_assertions)]
pub use server::socket_path;

/// Page-side scripts (compiled in; see `js/`).
const PAGE_CAPTURE_JS: &str = include_str!("js/page_capture.js");
const ISOLATED_CAPTURE_JS: &str = include_str!("js/isolated_capture.js");
pub(crate) const HELPERS_JS: &str = include_str!("js/helpers.js");

/// Started in the background by `foxlite mcp` / `ctl` (`--background`).
pub static BACKGROUND_LAUNCH: AtomicBool = AtomicBool::new(false);

/// A JavaScript dialog an agent's page opened.
#[derive(Clone, Debug, Serialize)]
pub struct DialogInfo {
    #[serde(skip)]
    pub seq: u64,
    /// "alert" | "confirm" | "prompt"
    pub kind: String,
    pub message: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub default: String,
}

/// What agent control keeps per agent tab.
pub(crate) struct TabRec {
    pub capture: capture::Capture,
    /// Main-frame commits / finished loads / failed loads (an agent waits on
    /// these moving).
    pub commits: u64,
    pub finishes: u64,
    pub fails: u64,
    pub last_error: String,
    /// The main document's HTTP status.
    pub status: u16,
    pub dialog: Option<DialogInfo>,
    /// Calls working in the tab now.
    pub busy: u32,
    pub last_used: Instant,
    /// Opened by this tab's page (a link with target=_blank, window.open).
    pub opened_from: Option<usize>,
    pub device_scale: Option<f64>,
    pub color_scheme: Option<String>,
    pub user_agent: Option<String>,
    /// Things the page tried that were refused and that the agent is told
    /// about as an error (a main-frame navigation off the web or to the
    /// local network, a file chooser) — counted, with the last reason.
    pub refusals: u64,
    pub last_refusal: String,
    /// `refusals` as of the last call that reported them.
    pub refusals_told: u64,
    /// Capture messages: tokens left (`policy::CAPTURE_BURST`), as of when.
    cap_tokens: f64,
    cap_at: Instant,
}

impl TabRec {
    fn new() -> Self {
        TabRec {
            capture: capture::Capture::default(),
            commits: 0,
            finishes: 0,
            fails: 0,
            last_error: String::new(),
            status: 0,
            dialog: None,
            busy: 0,
            last_used: Instant::now(),
            opened_from: None,
            device_scale: usual_scale(),
            color_scheme: None,
            user_agent: None,
            refusals: 0,
            last_refusal: String::new(),
            refusals_told: 0,
            cap_tokens: policy::CAPTURE_BURST,
            cap_at: Instant::now(),
        }
    }
}

/// Pixels per CSS px of a tab nobody has set (`None`: the screen's).
pub(crate) fn usual_scale() -> Option<f64> {
    crate::headless::active().then_some(crate::headless::SCALE)
}

/// Agent control's shared state.
pub(crate) struct Hub {
    pub tabs: HashMap<usize, TabRec>,
    pub labels: HashMap<String, usize>,
    /// (client, window) → the agent's tab group there.
    pub groups: HashMap<(String, String), u64>,
    /// "Current tab" per MCP connection ("c<n>") or per ctl client
    /// ("x<path>").
    pub current: HashMap<String, usize>,
    pub log: activity::Log,
    pub approvals: activity::Approvals,
    pub clients: Vec<activity::ClientRow>,
    /// Name of the page world's capture handler (random per launch: a page
    /// can't enumerate handlers, so it can't find it).
    pub handler: String,
    /// Why the socket couldn't be opened, if it couldn't.
    pub server_error: Option<String>,
    /// Something to tell a client (by key) with its next call — e.g. why
    /// its tabs were closed.
    pub notices: HashMap<String, String>,
}

static HUB: LazyLock<Mutex<Hub>> = LazyLock::new(|| {
    Mutex::new(Hub {
        tabs: HashMap::new(),
        labels: HashMap::new(),
        groups: HashMap::new(),
        current: HashMap::new(),
        log: activity::Log::default(),
        approvals: activity::Approvals::default(),
        clients: Vec::new(),
        handler: format!("fx{}", wire::random_hex()),
        server_error: None,
        notices: HashMap::new(),
    })
});

pub(crate) fn hub() -> MutexGuard<'static, Hub> {
    HUB.lock().unwrap_or_else(|e| e.into_inner())
}

static APP: OnceLock<AppHandle> = OnceLock::new();

/// Something happened in an agent tab (load, URL, dialog): wake waiters.
static EVENTS: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());

fn bump() {
    let mut n = EVENTS.0.lock().unwrap_or_else(|e| e.into_inner());
    *n += 1;
    EVENTS.1.notify_all();
}

/// Sleep until the next agent-tab event or `slice`, whichever is first.
pub(crate) fn wait_event(slice: Duration) {
    let n = EVENTS.0.lock().unwrap_or_else(|e| e.into_inner());
    let start = *n;
    let _ = EVENTS
        .1
        .wait_timeout_while(n, slice, |n| *n == start)
        .unwrap_or_else(|e| e.into_inner());
}

/// Tell open Settings pages to refresh (at most every 400 ms; no payload —
/// they ask with `agent_status`).
fn changed(app: &AppHandle) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    if now.saturating_sub(LAST.swap(now, Ordering::Relaxed)) >= 400 {
        let _ = app.emit("agents-changed", ());
    }
}

// ---- hooks from the tab controller and WebKit -------------------------------------

fn with_label<T>(label: &str, f: impl FnOnce(&mut TabRec) -> T) -> Option<T> {
    let mut h = hub();
    let id = *h.labels.get(label)?;
    h.tabs.get_mut(&id).map(f)
}

/// A tab's page committed (`finished` false) or finished loading `url`.
pub fn on_load_event(id: usize, finished: bool, url: &str) {
    if url.starts_with("about:") {
        return; // the blank page an agent tab starts on
    }
    let mut h = hub();
    let Some(t) = h.tabs.get_mut(&id) else { return };
    if finished {
        t.finishes += 1;
    } else {
        t.commits += 1;
        t.last_error.clear();
    }
    drop(h);
    bump();
}

/// A tab's URL changed (also same-document navigations).
pub fn on_url_changed(id: usize) {
    if hub().tabs.contains_key(&id) {
        bump();
    }
}

/// A load in tab or pop-up `label` failed before committing.
pub fn on_nav_failed(label: &str, url: Option<&str>, domain: &str, code: isize) {
    let msg = describe_error(domain, code);
    let hit = with_label(label, |t| {
        t.fails += 1;
        t.last_error = msg.clone();
        if code != -999 {
            t.capture.push_net(capture::native_entry(
                "GET",
                url.unwrap_or_default(),
                0,
                "document",
                &msg,
            ));
        }
    });
    if hit.is_some() {
        bump();
    }
}

/// Words for a WebKit / Foundation load error.
fn describe_error(domain: &str, code: isize) -> String {
    let what = match (domain, code) {
        (_, -999) => "cancelled (another navigation replaced it)",
        // (All that WebView2 says when nobody listens at that address.)
        ("NSURLErrorDomain", -1) if cfg!(windows) => {
            "the server refused the connection or gave no proper answer"
        }
        ("NSURLErrorDomain", -1001) => "timed out",
        ("NSURLErrorDomain", -1003) => "server not found (DNS)",
        ("NSURLErrorDomain", -1004) => "could not connect to the server",
        ("NSURLErrorDomain", -1005) => "the network connection was lost",
        ("NSURLErrorDomain", -1009) => "no internet connection",
        ("NSURLErrorDomain", -1022) => "blocked by App Transport Security",
        ("NSURLErrorDomain", c) if (-1206..=-1200).contains(&c) => {
            "secure connection failed (TLS / certificate)"
        }
        ("WebKitErrorDomain", 102) => "frame load interrupted (the response was not shown)",
        ("WebKitErrorDomain", 104) => "blocked by the content blocker",
        _ => "",
    };
    if what.is_empty() {
        format!("load failed ({domain} {code})")
    } else {
        format!("{what} ({domain} {code})")
    }
}

/// An agent tab's document response.
pub fn on_response(label: &str, url: &str, status: u16, main: bool) {
    with_label(label, |t| {
        if main {
            t.status = status;
        }
        t.capture.push_net(capture::native_entry(
            "GET",
            url,
            status,
            if main { "document" } else { "subdocument" },
            "",
        ));
    });
}

/// A navigation in an agent tab was refused (`mac::policy_blocks`: off the
/// web, or the local network on the owner's session). The main frame's: the
/// agent's wait ends with it and the call reports it as an error; a frame's:
/// only in `network`.
pub fn on_blocked(label: &str, url: &str, why: &str, main: bool) {
    let hit = with_label(label, |t| {
        t.capture.push_net(capture::native_entry(
            "GET",
            url,
            0,
            if main { "document" } else { "subdocument" },
            why,
        ));
        if main {
            t.fails += 1;
            t.last_error = why.to_string();
            t.refusals += 1;
            t.last_refusal = why.to_string();
        }
    });
    if hit.is_some() {
        bump();
    }
}

/// An agent tab's page tried something agent tabs never get (a file
/// chooser): the agent's call reports it as an error.
pub fn on_refused(label: &str, why: &str) {
    let hit = with_label(label, |t| {
        t.refusals += 1;
        t.last_refusal = why.to_string();
    });
    if hit.is_some() {
        bump();
    }
}

/// An agent tab's page tried to download a file: refused, and logged.
pub fn on_download_refused(label: &str, url: &str) {
    with_label(label, |t| {
        t.capture.push_net(capture::native_entry(
            "GET",
            url,
            0,
            "download",
            "download refused (agent tabs don't download files)",
        ))
    });
}

/// A message from an agent tab's capture scripts — at most a burst of
/// `policy::CAPTURE_BURST`, refilled at `CAPTURE_PER_SEC`; past that it is
/// dropped (counted) before it is even parsed, so a page logging in a loop
/// costs next to nothing here.
pub fn on_capture(label: &str, body: &str) {
    with_label(label, |t| {
        let now = Instant::now();
        let refill =
            now.saturating_duration_since(t.cap_at).as_secs_f64() * policy::CAPTURE_PER_SEC;
        t.cap_tokens = (t.cap_tokens + refill).min(policy::CAPTURE_BURST);
        t.cap_at = now;
        if t.cap_tokens < 1.0 {
            t.capture.dropped += 1;
            return;
        }
        t.cap_tokens -= 1.0;
        t.capture.ingest(body)
    });
}

/// An agent tab's page opened a JavaScript dialog: hold it for the agent,
/// dismiss it if nobody answers in time.
pub fn on_dialog(label: &str, seq: u64, kind: &str, message: &str, default: &str) {
    let mut cut = message.to_string();
    if cut.len() > 4000 {
        cut = cut.chars().take(4000).collect();
    }
    let hit = with_label(label, |t| {
        t.dialog = Some(DialogInfo {
            seq,
            kind: kind.to_string(),
            message: cut,
            default: default.chars().take(1000).collect(),
        });
    });
    if hit.is_none() {
        return;
    }
    bump();
    if let Some(app) = APP.get().cloned() {
        let label = label.to_string();
        let held = if crate::headless::for_a_page() {
            0
        } else {
            policy::DIALOG_TIMEOUT_SECS
        };
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(held));
            let _ = app.run_on_main_thread(move || mac::dismiss_dialog_if(&label, Some(seq)));
        });
    }
}

pub fn on_dialog_closed(label: &str) {
    with_label(label, |t| t.dialog = None);
    bump();
}

/// Tab `id`'s webview was just built: if it is an agent's, set it up
/// before its first document (capture scripts, handlers).
pub fn prepare_view(app: &AppHandle, view: &tauri::Webview, id: usize) {
    let mark = state::lock(app).tab(id).and_then(|t| t.agent.clone());
    let Some(mark) = mark else { return };
    let label = state::label_for(id);
    let handler = {
        let mut h = hub();
        h.tabs.entry(id).or_insert_with(TabRec::new);
        h.labels.insert(label.clone(), id);
        h.handler.clone()
    };
    let page_js = PAGE_CAPTURE_JS.replace("__FOXLITE_HANDLER__", &handler);
    mac::register_view(
        view,
        &label,
        !mark.own_store,
        Some((page_js, ISOLATED_CAPTURE_JS.to_string(), handler)),
    );
    // Its emulation survives the memory saver.
    let (scale, scheme, ua) = {
        let h = hub();
        let t = h.tabs.get(&id);
        (
            t.and_then(|t| t.device_scale),
            t.and_then(|t| t.color_scheme.clone()),
            t.and_then(|t| t.user_agent.clone()),
        )
    };
    if scale.is_some() {
        mac::set_device_scale(view, scale);
    }
    if let Some(s) = scheme {
        mac::set_color_scheme(view, Some(s == "dark"));
    }
    if let Some(ua) = ua {
        crate::native::set_user_agent(view, ua);
    }
}

/// Tab `id`'s webview is being torn down (closed, or put to sleep).
pub fn on_teardown(app: &AppHandle, id: usize, view: Option<&tauri::Webview>) {
    let known = hub().tabs.contains_key(&id);
    if !known {
        return;
    }
    if let Some(v) = view {
        mac::unregister_view(v);
    }
    let still_open = state::lock(app).tab(id).is_some();
    let mut h = hub();
    if let Some(t) = h.tabs.get_mut(&id) {
        t.dialog = None;
        t.busy = 0;
    }
    if !still_open {
        h.tabs.remove(&id);
        h.labels.retain(|_, v| *v != id);
        h.current.retain(|_, v| *v != id);
    }
    drop(h);
    bump();
    changed(app);
}

/// An agent tab's page asked for a new tab or window: another background
/// tab of the same agent (within its limit), never a window on screen.
pub fn page_opened(app: &AppHandle, opener: usize, url: url::Url) {
    let mark = state::lock(app).tab(opener).and_then(|t| t.agent.clone());
    let Some(mut mark) = mark else { return };
    // The stricter of the opener's session and the current setting: once
    // the owner turned "Use my signed-in session" off, no new tab gets it.
    mark.own_store = mark.own_store || !store::lock(app).settings.agents_owner_session;
    if policy::check_url(url.as_str()).is_err() || policy::may_load(&url, mark.own_store).is_err() {
        return;
    }
    if exec::tab_count(app, &mark.client) >= max_tabs(app) {
        with_label(&state::label_for(opener), |t| {
            t.capture.push_net(capture::native_entry(
                "GET",
                url.as_str(),
                0,
                "document",
                "new tab refused: the agent's tab limit is reached",
            ))
        });
        return;
    }
    if let Some(id) = tabs::open_agent_tab(app, mark, &url) {
        let mut h = hub();
        let rec = h.tabs.entry(id).or_insert_with(TabRec::new);
        rec.opened_from = Some(opener);
        drop(h);
        bump();
    }
}

/// The agent's tab group in window `win`.
pub fn group_of(client: &str, win: &str) -> Option<u64> {
    hub()
        .groups
        .get(&(client.to_string(), win.to_string()))
        .copied()
}

pub fn set_group(client: &str, win: &str, gid: u64) {
    hub()
        .groups
        .insert((client.to_string(), win.to_string()), gid);
}

/// May the memory saver put agent tab `id` to sleep (idle at least
/// `threshold` since the agent last used it, nothing running)?
pub fn idle_for(id: usize, threshold: Duration) -> bool {
    hub()
        .tabs
        .get(&id)
        .is_none_or(|t| t.busy == 0 && t.last_used.elapsed() >= threshold)
}

pub fn busy(id: usize) -> bool {
    hub().tabs.get(&id).is_some_and(|t| t.busy > 0)
}

/// The per-client tab limit (Settings).
pub(crate) fn max_tabs(app: &AppHandle) -> usize {
    (store::lock(app).settings.agents_max_tabs as usize).clamp(1, policy::MAX_TABS_TOTAL)
}

// ---- lifecycle -------------------------------------------------------------------------

/// Setup: start the control server if the owner turned it on (never in an
/// installed web app), and hide Foxlite when an agent started it.
pub fn init(app: &AppHandle) {
    let _ = APP.set(app.clone());
    if crate::webapp::active() {
        return;
    }
    #[cfg(windows)]
    mac::clear_sessions(app);
    // "Always Allow" answers of earlier builds were bare paths: no longer
    // a way to know a program, so they are dropped (they ask again).
    let dropped = {
        let mut s = store::lock(app);
        let before = s.settings.agents_trusted.len();
        s.settings
            .agents_trusted
            .retain(|k| policy::is_trust_key(k));
        before != s.settings.agents_trusted.len()
    };
    if dropped {
        store::touch(app, store::Dirty::Settings);
    }
    if store::lock(app).settings.agents_enabled {
        start_server(app);
    }
    if BACKGROUND_LAUNCH.load(Ordering::SeqCst) {
        // After the first windows are up, out of sight (and focus goes back
        // to whatever the owner was using).
        tabs::defer_main(app, |_| mac::hide_app());
    }
}

/// Why nothing can connect, though agent control is on.
pub fn server_error() -> Option<String> {
    hub().server_error.clone()
}

/// How many clients are connected, or about to be.
pub fn connections() -> usize {
    server::connections()
}

fn start_server(app: &AppHandle) {
    let err = server::start(app).err();
    if let Some(e) = &err {
        crate::dbg_log!("agent control: {e}");
    }
    hub().server_error = err;
    if store::lock(app).settings.agents_owner_session {
        // Owner-session tabs need their local-network rules first.
        let _ = app.run_on_main_thread(mac::prepare_local_network_rules);
    }
    changed(app);
}

/// The settings changed: start or stop the control server to match; with
/// "Use my signed-in session" off, close the agent tabs that had it (their
/// agents hear why with their next call). Reading the owner's tab is
/// checked again before every answer, so turning that off takes effect at
/// once.
pub fn settings_changed(app: &AppHandle) {
    if crate::webapp::active() {
        return;
    }
    let (want, owner_session) = {
        let s = store::lock(app);
        (s.settings.agents_enabled, s.settings.agents_owner_session)
    };
    if want && !server::running() {
        start_server(app);
    } else if !want && server::running() {
        stop_all(app);
        server::stop();
        hub().server_error = None;
        changed(app);
    }
    if want && owner_session {
        let _ = app.run_on_main_thread(mac::prepare_local_network_rules);
    }
    if !owner_session {
        close_owner_session_tabs(app);
    }
}

/// Close every agent tab on the owner's session (the setting went off).
fn close_owner_session_tabs(app: &AppHandle) {
    let tabs: Vec<(usize, String)> = state::lock(app)
        .all_tabs()
        .filter_map(|t| {
            let a = t.agent.as_ref()?;
            (!a.own_store).then(|| (t.id, a.client.clone()))
        })
        .collect();
    if tabs.is_empty() {
        return;
    }
    {
        let mut by_client: HashMap<String, Vec<usize>> = HashMap::new();
        for (id, client) in &tabs {
            by_client.entry(client.clone()).or_default().push(*id);
        }
        let mut h = hub();
        for (client, ids) in by_client {
            let ids: Vec<String> = ids.iter().map(usize::to_string).collect();
            h.notices.insert(
                client,
                format!(
                    "Note: your tab(s) {} on the owner's signed-in session were closed — the \
                     owner turned \"Use my signed-in session\" off. New tabs get a separate, \
                     temporary session.",
                    ids.join(", ")
                ),
            );
        }
    }
    let h = app.clone();
    let _ = app.run_on_main_thread(move || {
        for (id, _) in tabs {
            tabs::close_tab_now(&h, id);
        }
    });
    changed(app);
}

/// "Stop all agent activity": disconnect every client, forget this run's
/// "Allow"s, close every agent tab.
pub fn stop_all(app: &AppHandle) {
    server::disconnect_all();
    hub().approvals.clear();
    let ids: Vec<usize> = state::lock(app)
        .all_tabs()
        .filter(|t| t.agent.is_some())
        .map(|t| t.id)
        .collect();
    let h = app.clone();
    let _ = app.run_on_main_thread(move || {
        for id in ids {
            tabs::close_tab_now(&h, id);
        }
    });
    {
        let mut h = hub();
        h.current.clear();
        h.clients.clear();
    }
    changed(app);
}

/// The executable the setup commands name (resolved: the `foxlite` command
/// may be a link to it).
fn exe_path() -> String {
    std::env::current_exe()
        .map(|p| procinfo::canonical(&p).display().to_string())
        .unwrap_or_else(|_| "foxlite".into())
}

/// `s` in quotes: PowerShell, the command prompt and Git Bash all take a path
/// in them (Git Bash only so: it has a use of its own for `\`).
#[cfg(windows)]
fn shell_quote(s: &str) -> String {
    format!("\"{s}\"")
}

/// `s` quoted for a POSIX shell when it needs it.
#[cfg(not(windows))]
fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@,".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// The setup lines Settings offers to copy.
pub fn setup_text(which: &str, exe: &str) -> Option<String> {
    let q = shell_quote(exe);
    Some(match which {
        "claude" => format!("claude mcp add --scope user foxlite -- {q} mcp"),
        "codex" => format!("codex mcp add foxlite -- {q} mcp"),
        "codex-toml" => format!(
            "[mcp_servers.foxlite]\ncommand = {}\nargs = [\"mcp\"]\ntool_timeout_sec = 120\n",
            serde_json::to_string(exe).unwrap_or_default()
        ),
        // (By its command, on Windows: a terminal doesn't wait for a program
        // with windows that is started by its path.)
        "shell" if cfg!(windows) => "foxlite ctl read https://example.com".into(),
        "shell" => format!("{q} ctl read https://example.com"),
        "headless-claude" => {
            format!("claude mcp add --scope user foxlite-headless -- {q} headless mcp")
        }
        "headless-shell" if cfg!(windows) => {
            "foxlite headless https://example.com --screenshot page.png".into()
        }
        "headless-shell" => format!("{q} headless https://example.com --screenshot page.png"),
        _ => return None,
    })
}

// ---- Settings ▸ Agents & automation ----------------------------------------------------

/// An "Always Allow" answer as Settings lists it.
#[derive(Serialize)]
pub struct TrustedRow {
    /// The approval key (to forget it).
    pub key: String,
    /// The program: its signing identifier, or its file name.
    pub name: String,
    /// Who signed it, or where it is (unsigned).
    pub detail: String,
}

#[derive(Serialize)]
pub struct Status {
    pub enabled: bool,
    /// The socket is open.
    pub running: bool,
    pub error: Option<String>,
    pub socket: String,
    pub exe: String,
    pub setup: HashMap<&'static str, String>,
    /// Where `foxlite` is linked from, if we put it there.
    pub cli: Option<String>,
    pub clients: Vec<activity::ClientRow>,
    pub trusted: Vec<TrustedRow>,
    pub activity: Vec<activity::Activity>,
    pub tabs: usize,
    pub web_app: bool,
}

#[tauri::command]
pub fn agent_status(app: AppHandle) -> Status {
    let exe = exe_path();
    let (enabled, trusted) = {
        let s = store::lock(&app);
        (s.settings.agents_enabled, s.settings.agents_trusted.clone())
    };
    let mut setup = HashMap::new();
    for k in [
        "claude",
        "codex",
        "codex-toml",
        "shell",
        "headless-claude",
        "headless-shell",
    ] {
        if let Some(t) = setup_text(k, &exe) {
            setup.insert(k, t);
        }
    }
    let tabs = state::lock(&app)
        .all_tabs()
        .filter(|t| t.agent.is_some())
        .count();
    let h = hub();
    Status {
        enabled,
        running: server::running(),
        error: h.server_error.clone(),
        socket: server::socket_path(&app)
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        exe: exe.clone(),
        setup,
        cli: installed_cli(&exe),
        clients: h.clients.clone(),
        trusted: trusted
            .into_iter()
            .filter(|k| policy::is_trust_key(k))
            .map(|key| {
                let (name, detail) = policy::trust_key_label(&key);
                TrustedRow {
                    name: policy::display_text(&name, 80),
                    detail: policy::display_text(&detail, 300),
                    key,
                }
            })
            .collect(),
        activity: h.log.recent(60),
        tabs,
        web_app: crate::webapp::active(),
    }
}

#[tauri::command]
pub fn agent_stop_all(app: AppHandle) {
    stop_all(&app);
}

/// Disconnect one connection (and forget this run's "Allow" for its
/// program).
#[tauri::command]
pub fn agent_disconnect(app: AppHandle, conn: u64) {
    if let Some(key) = server::disconnect(conn) {
        hub().approvals.forget(&key);
    }
    changed(&app);
}

/// Forget an "Always Allow" (by its key).
#[tauri::command]
pub fn agent_forget(app: AppHandle, key: String) {
    {
        let mut s = store::lock(&app);
        s.settings.agents_trusted.retain(|p| *p != key);
    }
    store::touch(&app, store::Dirty::Settings);
    hub().approvals.forget(&key);
    changed(&app);
}

/// Copy a setup line ("claude" | "codex" | "codex-toml" | "shell").
#[tauri::command]
pub fn agent_copy(which: String) -> bool {
    setup_text(&which, &exe_path()).is_some_and(|t| crate::native::set_clipboard_text(&t))
}

/// Folders we may put the `foxlite` command in (user-writable, no sudo),
/// best first.
#[cfg(not(windows))]
fn cli_dirs() -> Vec<std::path::PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut v = vec![std::path::Path::new(&home).join(".local/bin")];
    for d in ["/opt/homebrew/bin", "/usr/local/bin"] {
        v.push(std::path::PathBuf::from(d));
    }
    v
}

/// Where the `foxlite` command for `exe` already is.
#[cfg(windows)]
fn installed_cli(exe: &str) -> Option<String> {
    let at = crate::win::command::installed(std::path::Path::new(exe))?;
    Some(at.display().to_string())
}

/// Where a `foxlite` link to `exe` already is.
#[cfg(not(windows))]
fn installed_cli(exe: &str) -> Option<String> {
    cli_dirs().into_iter().find_map(|d| {
        let link = d.join("foxlite");
        let target = std::fs::read_link(&link).ok()?;
        (procinfo::canonical(&link).display().to_string() == exe
            || target.display().to_string() == exe)
            .then(|| link.display().to_string())
    })
}

/// What happened when installing the command.
#[derive(Serialize)]
pub struct Installed {
    pub path: String,
    /// The folder is on Foxlite's own PATH (a hint; shells may differ). On
    /// Windows it was put on the owner's, which terminals opened from now on
    /// have.
    pub on_path: bool,
    pub dir: String,
}

/// Put a `foxlite` command next to this program, and its folder on the
/// owner's Path.
#[cfg(windows)]
#[tauri::command]
pub fn agent_install_cli() -> Result<Installed, String> {
    let path = crate::win::command::install(std::path::Path::new(&exe_path()))?;
    let dir = path.parent().unwrap_or(&path).to_path_buf();
    let on_path =
        std::env::var_os("PATH").is_some_and(|all| std::env::split_paths(&all).any(|p| p == dir));
    Ok(Installed {
        path: path.display().to_string(),
        on_path,
        dir: dir.display().to_string(),
    })
}

/// Put a `foxlite` command (a symbolic link to this executable) in the
/// first user-writable bin folder — never overwriting a file that isn't a
/// link to Foxlite.
#[cfg(not(windows))]
#[tauri::command]
pub fn agent_install_cli() -> Result<Installed, String> {
    let exe = exe_path();
    let path_env = std::env::var("PATH").unwrap_or_default();
    for (i, dir) in cli_dirs().into_iter().enumerate() {
        // ~/.local/bin may be created; system-wide ones must exist and be
        // ours to write.
        if i == 0 {
            if std::fs::create_dir_all(&dir).is_err() {
                continue;
            }
        } else if !dir.is_dir() || !writable(&dir) {
            continue;
        }
        let link = dir.join("foxlite");
        match std::fs::symlink_metadata(&link) {
            Ok(m) if m.file_type().is_symlink() => {
                let target = std::fs::read_link(&link).map_err(|e| e.to_string())?;
                // Ours to replace: a link to a Foxlite executable — or, if
                // its target is gone, one that looks like a Foxlite
                // executable's path (an app since moved or deleted).
                let points_to_foxlite = if target.exists() {
                    procinfo::is_foxlite_exe(
                        &procinfo::canonical(&link),
                        std::path::Path::new(&exe),
                    )
                } else {
                    looks_like_foxlite(&target, &exe)
                };
                if !points_to_foxlite {
                    return Err(format!(
                        "{} already exists and points elsewhere ({}); remove it first",
                        link.display(),
                        target.display()
                    ));
                }
                std::fs::remove_file(&link).map_err(|e| e.to_string())?;
            }
            Ok(_) => {
                return Err(format!(
                    "{} already exists and isn't a link to Foxlite; remove it first",
                    link.display()
                ))
            }
            Err(_) => {}
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&exe, &link).map_err(|e| e.to_string())?;
        let on_path = path_env.split(':').any(|p| std::path::Path::new(p) == dir);
        return Ok(Installed {
            path: link.display().to_string(),
            on_path,
            dir: dir.display().to_string(),
        });
    }
    Err("no folder for the command could be written (tried ~/.local/bin, /opt/homebrew/bin, /usr/local/bin)".into())
}

/// A (missing) link target that was a Foxlite executable: this one, or
/// `…/Foxlite.app/Contents/MacOS/foxlite` anywhere.
#[cfg(not(windows))]
fn looks_like_foxlite(target: &std::path::Path, exe: &str) -> bool {
    if target == std::path::Path::new(exe) {
        return true;
    }
    let name_ok = target.file_name().is_some_and(|f| f == "foxlite");
    let bundle_ok = procinfo::bundle_of(target).is_some_and(|b| {
        b.file_name()
            .and_then(|f| f.to_str())
            .is_some_and(|f| f.eq_ignore_ascii_case("Foxlite.app"))
    });
    name_ok && bundle_ok
}

#[cfg(not(windows))]
fn writable(dir: &std::path::Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: a valid C string.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn setup_lines_quote_the_path() {
        let exe = r"C:\Users\Zoë A\AppData\Local\Foxlite\foxlite.exe";
        assert_eq!(
            setup_text("claude", exe).unwrap(),
            r#"claude mcp add --scope user foxlite -- "C:\Users\Zoë A\AppData\Local\Foxlite\foxlite.exe" mcp"#
        );
        let toml = setup_text("codex-toml", exe).unwrap();
        assert!(
            toml.contains(r#"command = "C:\\Users\\Zoë A\\AppData"#),
            "{toml}"
        );
        assert_eq!(
            setup_text("shell", exe).unwrap(),
            "foxlite ctl read https://example.com"
        );
        assert_eq!(
            setup_text("headless-claude", exe).unwrap(),
            r#"claude mcp add --scope user foxlite-headless -- "C:\Users\Zoë A\AppData\Local\Foxlite\foxlite.exe" headless mcp"#
        );
        assert!(setup_text("headless-shell", exe)
            .unwrap()
            .starts_with("foxlite headless "));
        assert!(setup_text("nope", exe).is_none());
    }

    #[test]
    #[cfg(not(windows))]
    fn setup_lines_quote_the_path() {
        let exe = "/Applications/Foxlite.app/Contents/MacOS/foxlite";
        assert_eq!(
            setup_text("claude", exe).unwrap(),
            "claude mcp add --scope user foxlite -- /Applications/Foxlite.app/Contents/MacOS/foxlite mcp"
        );
        assert_eq!(
            setup_text("codex", "/Users/a b/foxlite").unwrap(),
            "codex mcp add foxlite -- '/Users/a b/foxlite' mcp"
        );
        let toml = setup_text("codex-toml", "/x/\"y\"").unwrap();
        assert!(toml.contains("command = \"/x/\\\"y\\\"\""));
        assert!(toml.contains("args = [\"mcp\"]"));
        let line = setup_text("headless-shell", "/Users/a b/foxlite").unwrap();
        assert!(line.starts_with("'/Users/a b/foxlite' headless https://"));
        assert!(setup_text("nope", exe).is_none());
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn load_errors_read_well() {
        assert!(describe_error("NSURLErrorDomain", -1003).starts_with("server not found"));
        assert!(describe_error("NSURLErrorDomain", -1202).contains("TLS"));
        assert!(describe_error("Foo", 1).contains("Foo 1"));
    }

    #[test]
    #[cfg(not(windows))]
    fn only_foxlite_links_are_replaced() {
        let exe = "/Applications/Foxlite.app/Contents/MacOS/foxlite";
        let p = std::path::Path::new;
        assert!(looks_like_foxlite(p(exe), exe));
        assert!(looks_like_foxlite(
            p("/Users/a/Downloads/Foxlite.app/Contents/MacOS/foxlite"),
            exe
        ));
        for other in [
            "/usr/local/bin/something",
            "/opt/tools/foxlite",
            "/Applications/Evil.app/Contents/MacOS/foxlite",
            "/Applications/Foxlite.app/Contents/MacOS/other",
        ] {
            assert!(!looks_like_foxlite(p(other), exe), "{other}");
        }
    }

    #[test]
    fn page_scripts_are_well_formed() {
        assert!(PAGE_CAPTURE_JS.contains("__FOXLITE_HANDLER__"));
        assert!(!ISOLATED_CAPTURE_JS.contains("__FOXLITE_HANDLER__"));
        assert!(HELPERS_JS.contains("__foxliteAgent"));
    }
}
