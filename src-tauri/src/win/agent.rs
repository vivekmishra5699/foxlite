//! Agent control's WebView2 side: what `agent/mac.rs` is on a Mac, by the
//! same names. Main thread, but for the questions about rules.
//!
//!   - An agent's tab is set up before its first document: two capture
//!     scripts (one in the page for console, fetch and XHR, one in a world
//!     of its own for Resource Timing), and what its page doesn't get
//!     (`agent_page.js`): the clipboard, pickers, the whole screen.
//!   - Foxlite's helpers run in an isolated world, an agent's own scripts in
//!     the page's: over the DevTools protocol, with `Runtime.enable` off as
//!     everywhere (`world.rs`). Arguments travel as values, never as source.
//!   - Dialogs are held for the agent; file choosers, downloads, permissions
//!     and anything but web pages are refused (`nav.rs`, `requests.rs`,
//!     `downloads.rs` and `permissions.rs` ask here).
//!   - Pictures come from the page itself, on screen or not.
//!   - The owner's "allow this program?".

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use serde_json::{json, Map, Value};
use tauri::{AppHandle, Webview};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    PrintToPdfStreamCompletedHandler, ScreenCaptureStartingEventHandler,
    ScriptDialogOpeningEventHandler, WebResourceResponseReceivedEventHandler,
};
use windows::core::Interface;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::picture::Picture;
use super::{cdp, dialogs, in_background, text, value, view, with, View, Wide};
use crate::agent::policy::{self, Covers, Print};
use crate::state::AgentMark;

/// Foxlite's isolated world in the pages agents see.
pub(super) const WORLD: &str = "foxlite-agent";
/// What its scripts call to be heard (`world.rs`, `connect`).
pub(super) const TELLS: &str = "foxliteCaught";
const GONE: &str = "the tab's page is gone";

struct Tab {
    /// Uses the owner's cookies and logins: nothing from the local network.
    owner_session: bool,
    /// An agent is at work in it: at full speed, on screen or not.
    working: bool,
    /// What its page's frames are loading.
    frames: Vec<String>,
}

/// As many frames are watched at once.
const FRAMES: usize = 50;

/// A page's dialog, waiting for the agent.
struct Held {
    seq: u64,
    args: ICoreWebView2ScriptDialogOpeningEventArgs,
    deferral: ICoreWebView2Deferral,
}

thread_local! {
    static TABS: RefCell<HashMap<String, Tab>> = RefCell::new(HashMap::new());
    static DIALOGS: RefCell<HashMap<String, Held>> = RefCell::new(HashMap::new());
    static SEQ: Cell<u64> = const { Cell::new(0) };
}

// ---- answers --------------------------------------------------------------------

/// Someone waits for this. Dropped unanswered (the web view went, and with
/// it what it was asked), it says so.
struct Asked<T>(Option<Done<T>>);

type Done<T> = Box<dyn FnOnce(Result<T, String>) + Send>;

impl<T> Asked<T> {
    fn new(done: Done<T>) -> Asked<T> {
        Asked(Some(done))
    }

    fn answer(mut self, r: Result<T, String>) {
        if let Some(done) = self.0.take() {
            done(r);
        }
    }
}

impl<T> Drop for Asked<T> {
    fn drop(&mut self) {
        if let Some(done) = self.0.take() {
            done(Err(GONE.into()));
        }
    }
}

// ---- sessions ----------------------------------------------------------------------

/// Where the tabs of all agents with sessions of their own have what
/// WebView2 writes down of a private session (next to nothing).
fn sessions(app: &AppHandle) -> PathBuf {
    crate::store::local_data_dir(app).join("web").join("agents")
}

/// The data folder of agent `client`'s tabs. All private web views of a
/// folder share their cookies: each agent has one, so none sees the owner's
/// private tabs or another agent's.
pub fn data_folder(app: &AppHandle, mark: &AgentMark) -> PathBuf {
    if !mark.own_store {
        // (The built-in profile's, whatever window the tab is in.)
        return super::data_folder(app, None);
    }
    // FNV-1a: the same every time, for a name.
    let hash = mark.client.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    sessions(app).join(format!("{hash:016x}"))
}

/// Foxlite starts: what the sessions of last time left goes.
pub fn clear_sessions(app: &AppHandle) {
    let dir = sessions(app);
    let old = dir.with_file_name(format!("agents-{}", std::process::id()));
    // (Not if a process of last time still has it.)
    if std::fs::rename(&dir, &old).is_ok() {
        let _ = std::thread::Builder::new()
            .name("foxlite-agent-sessions".into())
            .spawn(move || std::fs::remove_dir_all(old));
    }
}

// ---- setting a tab up --------------------------------------------------------------

/// Make `webview` (tab `label`) an agent's, before its first document.
/// `capture`: the page's script, the isolated world's, and the name they
/// know each other by.
pub fn register_view(
    webview: &Webview,
    label: &str,
    owner_session: bool,
    capture: Option<(String, String, String)>,
) {
    let label = label.to_string();
    with(webview, move |v| {
        let tab = Tab {
            owner_session,
            working: false,
            frames: Vec::new(),
        };
        TABS.with(|t| t.borrow_mut().insert(label, tab));
        if let Err(e) = unsafe { restrict(v) } {
            crate::dbg_log!("agent tab {}: {e}", v.label);
        }
        if owner_session {
            super::local_network::keep_out(v);
        }
        if let Some((page, isolated, name)) = capture {
            let add = |source: String, world: Option<&str>| {
                let mut args = json!({ "source": source });
                if let Some(world) = world {
                    args["worldName"] = world.into();
                }
                cdp::tell(v, "Page.addScriptToEvaluateOnNewDocument", args);
            };
            add(isolated_script(&isolated, &name), Some(WORLD));
            add(page_script(&page, &name), None);
        }
    });
}

/// The capture script of the isolated world: hears the page's as well.
fn isolated_script(script: &str, name: &str) -> String {
    format!(
        "if (window.top === window) {{\n{}\n\
         const foxliteSend = foxliteChannel({TELLS:?});\n\
         const foxliteHandlers = {{ fxcap: {{ postMessage: foxliteSend }} }};\n\
         addEventListener({name:?}, (e) => {{\n\
           if (typeof e.detail === \"string\") foxliteSend(e.detail);\n\
         }}, true);\n{script}\n}}",
        super::world::with_channel(&[])
    )
}

/// The page's: it reaches the other by an event nobody else can name.
fn page_script(script: &str, name: &str) -> String {
    format!(
        "if (window.top === window) {{\n\
         const foxliteHandlers = (() => {{\n\
           const {{ apply }} = Reflect;\n\
           const tell = EventTarget.prototype.dispatchEvent;\n\
           const Message = CustomEvent;\n\
           const page = window;\n\
           const postMessage = (detail) => {{\n\
             apply(tell, page, [new Message({name:?}, {{ detail }})]);\n\
           }};\n\
           return {{ {name:?}: {{ postMessage }} }};\n\
         }})();\n{script}\n}}"
    )
}

/// What an agent's page may not do.
unsafe fn restrict(v: &Rc<View>) -> windows::core::Result<()> {
    let mut token = 0;
    v.core
        .Settings()?
        .SetAreDefaultScriptDialogsEnabled(false)?;
    let label = v.label.clone();
    v.core.add_ScriptDialogOpening(
        &ScriptDialogOpeningEventHandler::create(Box::new(move |_, args| match args {
            Some(args) => dialog(&label, args),
            None => Ok(()),
        })),
        &mut token,
    )?;
    if let Some(core) = v.as_::<ICoreWebView2_2>() {
        let label = v.label.clone();
        core.add_WebResourceResponseReceived(
            &WebResourceResponseReceivedEventHandler::create(Box::new(move |_, args| {
                if let (Some(v), Some(args)) = (view(&label), args) {
                    let url = text(|p| args.Request().and_then(|r| r.Uri(p)));
                    let status = value(|p| args.Response().and_then(|r| r.StatusCode(p)));
                    if v.nav.answered(&url) {
                        responded(&label, &url, status, true);
                    } else if frame_answered(&label, &url) {
                        responded(&label, &url, status, false);
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
    }
    if let Some(core) = v.as_::<ICoreWebView2_27>() {
        core.add_ScreenCaptureStarting(
            &ScreenCaptureStartingEventHandler::create(Box::new(move |_, args| match args {
                Some(args) => args.SetCancel(true),
                None => Ok(()),
            })),
            &mut token,
        )?;
    }
    // (In frames of other sites too, which the DevTools protocol's own way
    // to add a script doesn't reach.)
    let script = Wide::new(include_str!("agent_page.js"));
    v.core.AddScriptToExecuteOnDocumentCreated(
        script.p(),
        &webview2_com::AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
            |_, _| Ok(()),
        )),
    )?;
    let label = v.label.clone();
    cdp::on(v, "Page.fileChooserOpened", move |_| {
        crate::agent::on_refused(
            &label,
            "file chooser blocked: agent tabs can't pick or upload files",
        );
    });
    cdp::tell(
        v,
        "Page.setInterceptFileChooserDialog",
        json!({ "enabled": true }),
    );
    Ok(())
}

/// The answer to a page load in an agent's tab; `main`: not a frame's.
fn responded(label: &str, url: &str, status: i32, main: bool) {
    crate::agent::on_response(label, url, status.clamp(0, 999) as u16, main);
}

/// Something the capture scripts say.
pub(super) fn caught(v: &View, said: &str) {
    if v.is_agents() {
        crate::agent::on_capture(&v.label, said);
    }
}

/// The tab is going: its dialog must have an answer.
pub fn unregister_view(webview: &Webview) {
    let label = webview.label();
    dismiss_dialog_if(label, None);
    TABS.with(|t| t.borrow_mut().remove(label));
}

// ---- dialogs ---------------------------------------------------------------------------

/// An agent's page asks something: the agent hears of it. "Leave this
/// page?" is a yes.
fn dialog(
    label: &str,
    args: ICoreWebView2ScriptDialogOpeningEventArgs,
) -> windows::core::Result<()> {
    let kind = match value(|p| unsafe { args.Kind(p) }) {
        COREWEBVIEW2_SCRIPT_DIALOG_KIND_BEFOREUNLOAD => return unsafe { args.Accept() },
        COREWEBVIEW2_SCRIPT_DIALOG_KIND_CONFIRM => "confirm",
        COREWEBVIEW2_SCRIPT_DIALOG_KIND_PROMPT => "prompt",
        _ => "alert",
    };
    // One at a time.
    dismiss_dialog_if(label, None);
    let message = text(|p| unsafe { args.Message(p) });
    let default = text(|p| unsafe { args.DefaultText(p) });
    let seq = SEQ.with(|s| {
        s.set(s.get() + 1);
        s.get()
    });
    let held = Held {
        seq,
        deferral: unsafe { args.GetDeferral()? },
        args,
    };
    DIALOGS.with(|d| d.borrow_mut().insert(label.to_string(), held));
    crate::agent::on_dialog(label, seq, kind, &message, &default);
    Ok(())
}

/// Answer tab `label`'s dialog. False when none is open.
pub fn answer_dialog(label: &str, accept: bool, said: Option<String>) -> bool {
    let Some(held) = DIALOGS.with(|d| d.borrow_mut().remove(label)) else {
        return false;
    };
    unsafe {
        if accept {
            if let Some(said) = said {
                let _ = held.args.SetResultText(Wide::new(&said).p());
            }
            let _ = held.args.Accept();
        }
        let _ = held.deferral.Complete();
    }
    crate::agent::on_dialog_closed(label);
    true
}

/// Dismiss tab `label`'s dialog (if it is still dialog `seq`, when given).
pub fn dismiss_dialog_if(label: &str, seq: Option<u64>) {
    let same = DIALOGS.with(|d| {
        let d = d.borrow();
        d.get(label).is_some_and(|h| seq.is_none_or(|q| q == h.seq))
    });
    if same {
        answer_dialog(label, false, None);
    }
}

// ---- where agents' pages may go ------------------------------------------------------------

/// Should this load of an agent's tab be stopped? Only the web, in every
/// frame and whatever asked for it (`policy::agent_navigation`). The agent
/// hears of it.
pub(super) fn stops(v: &View, url: &str, main: bool) -> bool {
    if !v.is_agents() {
        return false;
    }
    let allowed = if super::nav::is_app_address(url) {
        Err("blocked: Foxlite's own pages are not for agents".to_string())
    } else {
        policy::agent_navigation(url, main, owner_session(&v.label))
    };
    match allowed {
        Ok(()) => false,
        Err(why) => {
            crate::dbg_log!("refused {url} in {}: {why}", v.label);
            crate::agent::on_blocked(&v.label, url, &why, main);
            true
        }
    }
}

/// A frame of the page starts loading `url`.
pub(super) fn frame_loads(label: &str, url: &str) {
    TABS.with(|t| {
        if let Some(t) = t.borrow_mut().get_mut(label) {
            if t.frames.len() == FRAMES {
                t.frames.remove(0);
            }
            t.frames.push(url.to_string());
        }
    });
}

/// Is the answer from `url` the page of a frame?
fn frame_answered(label: &str, url: &str) -> bool {
    TABS.with(|t| {
        let mut tabs = t.borrow_mut();
        let Some(t) = tabs.get_mut(label) else {
            return false;
        };
        let at = t.frames.iter().position(|f| super::nav::same(f, url));
        at.map(|i| t.frames.remove(i)).is_some()
    })
}

/// (An agent's tab nobody has said more of yet counts as one of the
/// owner's session: that is the stricter one.)
fn owner_session(label: &str) -> bool {
    TABS.with(|t| t.borrow().get(label).is_none_or(|t| t.owner_session))
}

/// Is this request one to the local network, from an agent's tab with the
/// owner's logins?
pub(super) fn local_request(v: &View, url: &str) -> bool {
    v.is_agents() && owner_session(&v.label) && policy::is_local_request(url)
}

/// Every request is looked at as it is made (`requests.rs`), and each tab
/// is told about sockets (`local_network.rs`): there is nothing to prepare.
pub fn prepare_local_network_rules() {}

pub fn local_network_rules_ready() -> Option<bool> {
    Some(true)
}

// ---- scripts -----------------------------------------------------------------------------

/// Checks an address of a web view, on the main thread: before a script
/// runs, and again before its answer is used (`policy::live_url_ok` and
/// whatever else the caller needs to be still true). `Err` stops it.
pub type UrlGuard = Arc<dyn Fn(Option<&str>) -> Result<(), String> + Send + Sync>;

/// Ask `guard` about the page on screen and the one on its way.
fn check(v: &View, guard: &UrlGuard) -> Result<(), String> {
    if let Some(to) = v.nav.heading() {
        guard(Some(&to))?;
    }
    guard(Some(&v.nav.page()))
}

/// [`check`] for a tab.
pub fn check_tab(webview: &Webview, guard: UrlGuard) -> Result<(), String> {
    super::of(webview).map_or(Err(GONE.into()), |v| check(&v, &guard))
}

/// Run `body`, an async function's, in the page's own world of `webview` or
/// in Foxlite's (`isolated`), with `args` as string variables. `gesture`: as
/// if the user had just clicked. `guard` checks the tab first and again
/// before the answer is handed back.
pub fn call_async(
    webview: &Webview,
    body: String,
    args: Vec<(String, String)>,
    isolated: bool,
    gesture: bool,
    guard: UrlGuard,
    done: Box<dyn FnOnce(Result<Value, String>) + Send>,
) {
    let done = Asked::new(done);
    with(webview, move |v| {
        let script = Script {
            body,
            args,
            gesture,
        };
        if !isolated {
            if let Err(e) = check(v, &guard) {
                return done.answer(Err(e));
            }
            return in_page(v, script, guard, done);
        }
        // What pictures must not show may be in shadow trees that are closed
        // to scripts.
        let fields = script.args.iter().any(|(k, v)| k == "cmd" && v == "fields");
        world(v, guard, done, move |v, context, guard, done| {
            let run = move |v: &Rc<View>| {
                let target = json!({ "executionContextId": context });
                script.run(v, target, false, guard, done);
            };
            if fields {
                with_shadow_fields(v, context, run);
            } else {
                run(v);
            }
        });
    });
}

struct Script {
    body: String,
    args: Vec<(String, String)>,
    gesture: bool,
}

impl Script {
    /// `target`: the context, or an object of the world to run in. `any`:
    /// the script may return anything, not only text.
    fn run(self, v: &Rc<View>, target: Value, any: bool, guard: UrlGuard, done: Asked<Value>) {
        let (names, values): (Vec<_>, Vec<_>) = self
            .args
            .into_iter()
            .map(|(name, value)| (name, json!({ "value": value })))
            .unzip();
        let script = format!(
            "async function ({}) {{ {}\n }}",
            names.join(", "),
            self.body
        );
        let function = if any {
            // (The script sees nothing of the function around it but these
            // two names.)
            format!(
                "function (...foxliteArgs) {{\n\
                   const foxliteResult = {};\n\
                   return ({script}).apply(this, foxliteArgs).then(foxliteResult);\n}}",
                include_str!("agent_result.js").trim()
            )
        } else {
            script
        };
        let mut args = json!({
            "functionDeclaration": function,
            "arguments": values,
            "awaitPromise": true,
            "returnByValue": true,
            "silent": true,
            "userGesture": self.gesture,
        });
        if let (Some(args), Some(target)) = (args.as_object_mut(), target.as_object()) {
            args.extend(target.clone());
        }
        let label = v.label.clone();
        cdp::ask(v, "Runtime.callFunctionOn", args, move |r| {
            // The tab must still be where it may be read.
            let still = view(&label).map_or(Err(GONE.to_string()), |v| check(&v, &guard));
            done.answer(still.and_then(|()| result_of(r?)));
        });
    }
}

/// What the DevTools protocol says of a script that ran.
fn result_of(r: Value) -> Result<Value, String> {
    let failed = &r["exceptionDetails"];
    if !failed.is_null() {
        let thrown = &failed["exception"];
        let why = thrown["description"]
            .as_str()
            .map(str::to_string)
            .or_else(|| match &thrown["value"] {
                Value::Null => None,
                Value::String(s) => Some(s.clone()),
                other => Some(other.to_string()),
            })
            .or_else(|| failed["text"].as_str().map(str::to_string));
        return Err(why.unwrap_or_else(|| "the script failed".into()));
    }
    let value = r["result"].get("value").cloned().unwrap_or(Value::Null);
    Ok(Budget::new().take(value, 0))
}

/// How much of a script's result is taken: nodes, and bytes of text.
struct Budget {
    nodes: usize,
    bytes: usize,
}

impl Budget {
    fn new() -> Budget {
        Budget {
            nodes: policy::MAX_SCRIPT_RESULT_NODES,
            bytes: policy::MAX_SCRIPT_RESULT_BYTES,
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

    fn take(&mut self, v: Value, depth: usize) -> Value {
        if self.spent() || depth > 40 {
            return Value::String("…".into());
        }
        self.nodes -= 1;
        match v {
            Value::String(s) => Value::String(self.text(s)),
            Value::Array(list) => {
                let mut out = Vec::with_capacity(list.len().min(1000));
                for v in list {
                    if self.spent() {
                        break;
                    }
                    out.push(self.take(v, depth + 1));
                }
                Value::Array(out)
            }
            Value::Object(map) => {
                let mut out = Map::new();
                for (k, v) in map {
                    if self.spent() {
                        break;
                    }
                    let k = self.text(k);
                    out.insert(k, self.take(v, depth + 1));
                }
                Value::Object(out)
            }
            // (Whole numbers as such, however JavaScript wrote them.)
            Value::Number(n) => match n.as_f64() {
                Some(d) if n.is_f64() && d.fract() == 0.0 && d.abs() < 9.0e15 => {
                    Value::from(d as i64)
                }
                _ => Value::Number(n),
            },
            other => other,
        }
    }
}

/// `script` in the page's own world.
fn in_page(v: &Rc<View>, script: Script, guard: UrlGuard, done: Asked<Value>) {
    // (Not `globalThis`, which a page may have changed.)
    let find = json!({ "expression": "(function () { return this })()", "objectGroup": WORLD });
    let label = v.label.clone();
    cdp::ask(v, "Runtime.evaluate", find, move |r| {
        let (Some(v), Ok(r)) = (view(&label), r) else {
            return; // (`done` says so.)
        };
        let Some(id) = r["result"]["objectId"].as_str() else {
            return done.answer(Err("the page has no scripts".into()));
        };
        script.run(&v, json!({ "objectId": id }), true, guard, done);
        // (The call has it by now.)
        cdp::tell(
            &v,
            "Runtime.releaseObjectGroup",
            json!({ "objectGroup": WORLD }),
        );
    });
}

/// Find Foxlite's isolated world in the page of `v` (it is made if there is
/// none) and go on there: `then` gets its context, once the address is
/// checked.
fn world<T: 'static>(
    v: &Rc<View>,
    guard: UrlGuard,
    done: Asked<T>,
    then: impl FnOnce(&Rc<View>, i64, UrlGuard, Asked<T>) + 'static,
) {
    if let Err(e) = check(v, &guard) {
        return done.answer(Err(e));
    }
    let label = v.label.clone();
    cdp::ask(v, "Page.getFrameTree", json!({}), move |r| {
        let (Some(v), Ok(r)) = (view(&label), r) else {
            return;
        };
        let frame = &r["frameTree"]["frame"];
        // The page may be another one by now.
        let there = frame["url"].as_str().unwrap_or_default();
        if let Err(e) = guard(Some(there)).and_then(|()| check(&v, &guard)) {
            return done.answer(Err(e));
        }
        let args = json!({ "frameId": frame["id"], "worldName": WORLD });
        let label = v.label.clone();
        cdp::ask(&v, "Page.createIsolatedWorld", args, move |r| {
            let Some(v) = view(&label) else {
                return;
            };
            match r.map(|r| r["executionContextId"].as_i64()) {
                Ok(Some(context)) => then(&v, context, guard, done),
                Ok(None) => done.answer(Err("the page has no scripts".into())),
                Err(e) => done.answer(Err(e)),
            }
        });
    });
}

/// Hand the form fields and frames in the page's shadow trees to Foxlite's
/// world, then go on. (On a Mac that world sees into closed trees by itself.)
/// If they can't all be had, nothing is handed over: `fields` says then that
/// it hasn't seen all.
fn with_shadow_fields(v: &Rc<View>, context: i64, then: impl FnOnce(&Rc<View>) + 'static) {
    let label = v.label.clone();
    let args = json!({ "computedStyles": [] });
    cdp::ask(v, "DOMSnapshot.captureSnapshot", args, move |r| {
        let Some(v) = view(&label) else {
            return;
        };
        let Some(fields) = r.ok().as_ref().and_then(shadow_fields) else {
            return then(&v);
        };
        let wanted = fields.len();
        let found: Rc<RefCell<Vec<Value>>> = Rc::default();
        let left = Rc::new(Cell::new(wanted));
        let hand_over = move |v: &Rc<View>, fields: Vec<Value>| {
            if fields.len() < wanted {
                return then(v);
            }
            let args = json!({
                "functionDeclaration":
                    "(...fields) => { globalThis.__foxliteShadowed = fields; }",
                "arguments": fields,
                "executionContextId": context,
                "silent": true,
            });
            let label = v.label.clone();
            cdp::ask(v, "Runtime.callFunctionOn", args, move |_| {
                if let Some(v) = view(&label) {
                    cdp::tell(
                        &v,
                        "Runtime.releaseObjectGroup",
                        json!({ "objectGroup": WORLD }),
                    );
                    then(&v);
                }
            });
        };
        if wanted == 0 {
            return hand_over(&v, Vec::new());
        }
        let hand_over = Rc::new(Cell::new(Some(hand_over)));
        for node in fields {
            let args = json!({
                "backendNodeId": node,
                "executionContextId": context,
                "objectGroup": WORLD,
            });
            let (label, found) = (v.label.clone(), found.clone());
            let (left, hand_over) = (left.clone(), hand_over.clone());
            cdp::ask(&v, "DOM.resolveNode", args, move |r| {
                if let Some(id) = r
                    .ok()
                    .and_then(|r| r["object"]["objectId"].as_str().map(str::to_string))
                {
                    found.borrow_mut().push(json!({ "objectId": id }));
                }
                left.set(left.get() - 1);
                if left.get() > 0 {
                    return;
                }
                if let (Some(v), Some(go)) = (view(&label), hand_over.take()) {
                    go(&v, found.take());
                }
            });
        }
    });
}

/// The form fields and frames in shadow trees of the page itself, by
/// number: everything in such a tree says what kind of tree it is. `None`:
/// it can't be told.
fn shadow_fields(snapshot: &Value) -> Option<Vec<i64>> {
    // (What `covered` in helpers.js looks at.)
    const COVERED: [&str; 7] = [
        "input", "textarea", "select", "iframe", "frame", "object", "embed",
    ];
    let strings = snapshot["strings"].as_array()?;
    let text = |i: &Value| strings.get(i.as_u64()? as usize)?.as_str();
    let nodes = &snapshot["documents"][0]["nodes"];
    let numbers = nodes["backendNodeId"].as_array()?;
    let names = nodes["nodeName"].as_array()?;
    let kinds = &nodes["shadowRootType"];
    let (at, kind) = match (kinds["index"].as_array(), kinds["value"].as_array()) {
        (Some(at), Some(kind)) => (at, kind),
        (None, None) => return Some(Vec::new()),
        _ => return None,
    };
    let mut found = Vec::new();
    for (at, kind) in at.iter().zip(kind) {
        // (Those of the browser's own, in a `<video>`, aren't the page's.)
        if text(kind)? == "user-agent" {
            continue;
        }
        let at = at.as_u64()? as usize;
        let name = text(names.get(at)?)?;
        if COVERED.iter().any(|c| name.eq_ignore_ascii_case(c)) {
            found.push(numbers.get(at)?.as_i64()?);
        }
    }
    Some(found)
}

// ---- at full speed -------------------------------------------------------------------------

/// While an agent works in a tab nobody looks at, its page counts as one on
/// screen: Chromium holds the timers of the others back, and draws nothing.
pub fn set_unthrottled(webview: &Webview, on: bool) {
    with(webview, move |v| {
        TABS.with(|t| {
            if let Some(t) = t.borrow_mut().get_mut(&v.label) {
                t.working = on;
            }
        });
        let _ = unsafe { v.controller.SetIsVisible(on || v.on_screen()) };
        super::memory::check(v);
    });
}

/// Does an agent work in the tab right now?
pub fn working(label: &str) -> bool {
    TABS.with(|t| t.borrow().get(label).is_some_and(|t| t.working))
}

/// `layout` has taken the tab off the screen.
pub fn hidden(webview: &Webview) {
    if working(webview.label()) {
        set_unthrottled(webview, true);
    }
}

// ---- emulation -----------------------------------------------------------------------------

/// devicePixelRatio (`None` = the screen's).
pub fn set_device_scale(webview: &Webview, scale: Option<f64>) {
    with(webview, move |v| match scale {
        Some(s) => cdp::tell(
            v,
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": 0, "height": 0, "deviceScaleFactor": s, "mobile": false }),
        ),
        None => cdp::tell(v, "Emulation.clearDeviceMetricsOverride", json!({})),
    });
}

/// `prefers-color-scheme` for this page: dark, light, or the usual (`None`).
pub fn set_color_scheme(webview: &Webview, dark: Option<bool>) {
    let value = match dark {
        Some(true) => "dark",
        Some(false) => "light",
        None => "",
    };
    with(webview, move |v| {
        let features = json!([{ "name": "prefers-color-scheme", "value": value }]);
        cdp::tell(
            v,
            "Emulation.setEmulatedMedia",
            json!({ "features": features }),
        );
    });
}

// ---- pictures ------------------------------------------------------------------------------

pub type ShotDone = Box<dyn FnOnce(Result<(Vec<u8>, u32, u32), String>) + Send>;
type Shot = Asked<(Vec<u8>, u32, u32)>;

/// Take a picture of `v` as `how` says, and have `make` make of it what was
/// asked for.
fn take(
    v: &Rc<View>,
    how: Value,
    guard: UrlGuard,
    done: Shot,
    make: impl FnOnce(Picture) -> Result<(Vec<u8>, u32, u32), String> + Send + 'static,
) {
    let label = v.label.clone();
    cdp::ask(v, "Page.captureScreenshot", how, move |r| {
        let still = view(&label).map_or(Err(GONE.to_string()), |v| check(&v, &guard));
        let r = match still.and(r) {
            Ok(r) => r,
            Err(e) => return done.answer(Err(e)),
        };
        let work = move || {
            use base64::Engine;
            let data = r["data"].as_str().unwrap_or_default();
            let png = base64::engine::general_purpose::STANDARD
                .decode(data)
                .map_err(|_| "WebView2 returned no picture".to_string())?;
            make(Picture::read(&png)?)
        };
        in_background(work, move |out| done.answer(out));
    });
}

/// Numbers from a script in the page's isolated world.
fn measure(
    v: &Rc<View>,
    context: i64,
    what: &str,
    then: impl FnOnce(&Rc<View>, Result<Vec<f64>, String>) + 'static,
) {
    let args = json!({
        "expression": what, "contextId": context, "returnByValue": true, "silent": true,
    });
    let label = v.label.clone();
    cdp::ask(v, "Runtime.evaluate", args, move |r| {
        let Some(v) = view(&label) else {
            return then_gone(then);
        };
        let numbers = r.and_then(|r| {
            let list = r["result"]["value"].as_array();
            let list: Option<Vec<f64>> =
                list.and_then(|l| l.iter().map(|n| n.as_f64().filter(|n| *n > 0.0)).collect());
            list.ok_or_else(|| "the page could not be measured".to_string())
        });
        then(&v, numbers);
    });
}

/// (Dropping it answers whoever waits.)
fn then_gone<T>(then: T) {
    drop(then);
}

/// Picture of the visible page, or of `rect` in it (CSS px), no wider than
/// `width`, with `covers` painted over.
pub fn snapshot(
    webview: &Webview,
    rect: Option<(f64, f64, f64, f64)>,
    width: f64,
    covers: Option<Covers>,
    guard: UrlGuard,
    done: ShotDone,
) {
    let done = Asked::new(done);
    with(webview, move |v| {
        world(v, guard, done, move |v, context, guard, done| {
            measure(v, context, "[innerWidth]", move |v, inner| {
                let inner = match inner {
                    Ok(n) => n[0],
                    Err(e) => return done.answer(Err(e)),
                };
                let how = json!({ "format": "png", "captureBeyondViewport": false });
                take(v, how, guard, done, move |mut picture| {
                    let size = picture.size();
                    let k = size.0 / inner;
                    if let Some(c) = covers {
                        let all = (0.0, 0.0, size.0, size.1);
                        picture.cover(&c.pixels(size, all, size)?);
                    }
                    match rect {
                        Some((x, y, w, h)) => picture.cut((x * k, y * k, w * k, h * k))?.png(width),
                        None => picture.png(width),
                    }
                });
            });
        });
    });
}

/// The whole page from its top, `width` px wide; of one taller than
/// `max_height` CSS px, the top part.
pub fn full_page(webview: &Webview, width: f64, max_height: f64, guard: UrlGuard, done: ShotDone) {
    let done = Asked::new(done);
    with(webview, move |v| {
        world(v, guard, done, move |v, context, guard, done| {
            const SIZE: &str = "[Math.max(document.documentElement.scrollWidth, innerWidth), \
                 Math.max(document.documentElement.scrollHeight, 1), devicePixelRatio]";
            measure(v, context, SIZE, move |v, size| {
                let (w, h, ratio) = match size {
                    Ok(n) => (n[0], n[1], n[2]),
                    Err(e) => return done.answer(Err(e)),
                };
                let scale = (width / w).min(4.0);
                // Never a picture taller than model APIs accept.
                let shown = h.min(max_height).min(policy::max_image_pixels() / scale);
                let how = json!({
                    "format": "png",
                    "captureBeyondViewport": true,
                    "clip": {
                        "x": 0, "y": 0, "width": w, "height": shown,
                        // (It is multiplied by the pixels per CSS px.)
                        "scale": (scale / ratio).min(1.0),
                    },
                });
                take(v, how, guard, done, move |picture| picture.png(w * scale));
            });
        });
    });
}

// ---- on paper ------------------------------------------------------------------------------

pub type PdfDone = Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>;

/// The page as a PDF, as a printer would get it.
pub fn pdf(webview: &Webview, print: Print, guard: UrlGuard, done: PdfDone) {
    let done = Asked::new(done);
    with(webview, move |v| {
        if let Err(e) = check(v, &guard) {
            return done.answer(Err(e));
        }
        super::memory::wake(v);
        let done = Rc::new(Cell::new(Some(done)));
        let (label, waiting) = (v.label.clone(), done.clone());
        let handler = PrintToPdfStreamCompletedHandler::create(Box::new(move |r, stream| {
            let still = view(&label).map_or(Err(GONE.to_string()), |v| check(&v, &guard));
            let pdf = r.and_then(|()| {
                let stream = stream.ok_or_else(windows::core::Error::empty)?;
                super::read_all(&stream)
            });
            if let Some(done) = waiting.take() {
                done.answer(still.and(pdf.map_err(|e| e.message())));
            }
            Ok(())
        }));
        let begun = sheet(v, &print).and_then(|s| unsafe {
            let core = v.core.cast::<ICoreWebView2_16>()?;
            core.PrintToPdfStream(&s, &handler)
        });
        if let Err(e) = begun {
            if let Some(done) = done.take() {
                done.answer(Err(e.message()));
            }
        }
    });
}

fn sheet(v: &View, print: &Print) -> windows::core::Result<ICoreWebView2PrintSettings> {
    let turned = if print.landscape {
        COREWEBVIEW2_PRINT_ORIENTATION_LANDSCAPE
    } else {
        COREWEBVIEW2_PRINT_ORIENTATION_PORTRAIT
    };
    unsafe {
        let s = v
            .env
            .cast::<ICoreWebView2Environment6>()?
            .CreatePrintSettings()?;
        s.SetPageWidth(print.width)?;
        s.SetPageHeight(print.height)?;
        s.SetOrientation(turned)?;
        s.SetShouldPrintBackgrounds(print.background)?;
        s.SetShouldPrintHeaderAndFooter(false)?;
        Ok(s)
    }
}

// ---- the owner -----------------------------------------------------------------------------

/// Started in the background by an agent, Foxlite shows nothing until the
/// owner brings it up: its windows wait in the taskbar.
pub fn hide_app() {
    use tauri::Manager;
    let windows = super::app().map(|app| app.windows()).unwrap_or_default();
    for w in windows.values() {
        if let Ok(hwnd) = w.hwnd() {
            let _ = unsafe { ShowWindow(hwnd, SW_SHOWMINNOACTIVE) };
        }
    }
}

/// The owner's answer to "allow this program?".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Allow,
    Always,
    Deny,
}

/// The question's name (`dialogs::press` in self-tests).
pub const ASKING: &str = "agent";

/// Ask the owner over `window`: no page can draw or press this. In the
/// background, Foxlite's button in the taskbar flashes until they look.
pub fn ask_owner(
    window: &tauri::Window,
    title: String,
    info: String,
    always: bool,
    done: Box<dyn FnOnce(Answer)>,
) {
    let Ok(owner) = window.hwnd() else {
        return done(Answer::Deny);
    };
    let question = dialogs::Question {
        label: ASKING.into(),
        title,
        text: info,
        yes: "Allow".into(),
        no: "Don’t Allow".into(),
        // Only for a program that can be pinned down (its signature, or this
        // exact build).
        tick: always.then(|| ("Always allow this program".into(), false)),
    };
    flash(owner);
    dialogs::ask(owner, question, move |said| {
        done(match (said.yes, said.ticked && always) {
            (true, true) => Answer::Always,
            (true, false) => Answer::Allow,
            _ => Answer::Deny,
        });
    });
}

fn flash(window: HWND) {
    let how = FLASHWINFO {
        cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
        hwnd: window,
        dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
        ..Default::default()
    };
    let _ = unsafe { FlashWindowEx(&how) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_are_bounded() {
        let v = json!({ "n": 2.5, "whole": 7.0, "b": true, "s": "héllo", "a": [7, null] });
        assert_eq!(
            Budget::new().take(v, 0),
            json!({ "n": 2.5, "whole": 7, "b": true, "s": "héllo", "a": [7, null] })
        );
        // Text is budgeted in bytes, not only in nodes.
        let mut small = Budget {
            nodes: 100,
            bytes: 1000,
        };
        let big = Value::String("é".repeat(5000));
        let cut = small.take(big.clone(), 0);
        let cut = cut.as_str().unwrap();
        assert!(cut.len() < 1100 && cut.ends_with("(cut: too long)"));
        assert_eq!(small.take(big, 0), json!("…"));
        let mut few = Budget {
            nodes: 4,
            bytes: 1000,
        };
        assert_eq!(few.take(json!([1, 2, 3, 4, 5]), 0), json!([1, 2, 3]));
    }

    #[test]
    fn what_a_script_threw_is_told() {
        let said = |r: Value| result_of(r).unwrap_err();
        assert_eq!(
            said(json!({
                "result": { "type": "object" },
                "exceptionDetails": {
                    "text": "Uncaught (in promise)",
                    "exception": { "description": "Error: no\n    at <anonymous>:1:1" }
                }
            })),
            "Error: no\n    at <anonymous>:1:1"
        );
        let thrown =
            json!({ "exceptionDetails": { "text": "Uncaught", "exception": { "value": 5 } } });
        assert_eq!(said(thrown), "5");
        let bare = json!({ "exceptionDetails": { "text": "Uncaught" } });
        assert_eq!(said(bare), "Uncaught");
        assert_eq!(
            result_of(json!({ "result": { "type": "undefined" } })),
            Ok(Value::Null)
        );
    }

    #[test]
    fn fields_in_shadow_trees_are_found() {
        let page = |kinds: Value| {
            json!({
                "strings": ["open", "closed", "user-agent", "DIV", "INPUT", "iframe"],
                "documents": [
                    { "nodes": {
                        "backendNodeId": [1, 2, 3, 4, 9],
                        "nodeName": [4, 4, 3, 5, 4],
                        "shadowRootType": kinds,
                    } },
                    { "nodes": {
                        "backendNodeId": [5],
                        "nodeName": [4],
                        "shadowRootType": { "index": [0], "value": [1] },
                    } },
                ],
            })
        };
        let some = page(json!({ "index": [1, 2, 3, 4], "value": [0, 1, 1, 2] }));
        assert_eq!(shadow_fields(&some), Some(vec![2, 4]));
        assert_eq!(shadow_fields(&page(Value::Null)), Some(vec![]));
        // Not to be understood: not all are known.
        assert_eq!(shadow_fields(&page(json!({ "index": [1] }))), None);
        assert_eq!(
            shadow_fields(&page(json!({ "index": [7], "value": [1] }))),
            None
        );
        assert_eq!(shadow_fields(&json!({})), None);
    }

    #[test]
    fn unanswered_is_answered() {
        let (tx, rx) = std::sync::mpsc::channel();
        let ask = |tx: std::sync::mpsc::Sender<_>| {
            Asked::<u8>::new(Box::new(move |r| tx.send(r).unwrap()))
        };
        drop(ask(tx.clone()));
        assert_eq!(rx.recv().unwrap(), Err(GONE.to_string()));
        ask(tx).answer(Ok(3));
        assert_eq!(rx.recv().unwrap(), Ok(3));
        assert!(rx.recv().is_err());
    }
}
