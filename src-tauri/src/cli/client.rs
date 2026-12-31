//! The client end of the control socket, for `foxlite mcp` and
//! `foxlite ctl`: find the socket, make sure it is Foxlite listening there,
//! start Foxlite in the background when it isn't running (and agent control
//! is on), say hello (the owner may have to allow us), then multiplex calls.
//! Or, for `foxlite headless`, the same with a Foxlite of our own.
//!
//! Environment:
//!   - `FOXLITE_AGENT_SOCKET=<path>` (debug builds only — ignored by a
//!     release build): use this socket instead of the one in Foxlite's data
//!     folder, and don't insist the listener is Foxlite (a test's mock
//!     server is not);
//!   - `FOXLITE_AGENT_NO_LAUNCH=1`: never start Foxlite (harmless: it can
//!     only take something away, so release builds honour it too).
//!
//! The listener must be this very program (`procinfo::same_program`: the
//! same file, or the same code-directory hash) — not just any bundle that
//! says it is Foxlite.

use std::collections::HashMap;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::agent::procinfo;
use crate::agent::sock::Stream;
use crate::agent::wire::{
    self, ClientInfo, ErrorCode, Request, Response, Role, WireError, MAX_RESPONSE_LINE,
};
use crate::headless::{self, Plan, There};

/// How long we wait for the owner to answer the "allow?" prompt.
pub const APPROVAL_WAIT: Duration = Duration::from_secs(150);
/// How long a freshly started Foxlite may take to open its socket.
const LAUNCH_WAIT: Duration = Duration::from_secs(25);

/// Where and how to reach Foxlite.
#[derive(Clone, Debug)]
pub struct Endpoint {
    pub socket: PathBuf,
    /// Insist the listener is a Foxlite executable (off with a socket
    /// override — tests).
    pub verify_server: bool,
    pub may_launch: bool,
    /// Foxlite's data folder (settings.json), for the "is control on?" check.
    pub data_dir: PathBuf,
    /// This executable (what to launch, what the server must be).
    pub own_exe: PathBuf,
    /// Not the owner's Foxlite: this one, without a window (`headless`).
    pub headless: Option<Plan>,
}

impl Endpoint {
    pub fn from_env() -> Endpoint {
        #[cfg(unix)]
        let (data_dir, socket_in) = {
            let home = std::env::var("HOME").unwrap_or_default();
            let dir = wire::data_dir_for(&home);
            (dir.clone(), dir)
        };
        #[cfg(windows)]
        let (data_dir, socket_in) = crate::win::command::folders();
        let own_exe = std::env::current_exe()
            .map(|p| procinfo::canonical(&p))
            .unwrap_or_default();
        // A test's socket: never in a release build, where it would turn
        // off the check of who is listening.
        let over = if cfg!(debug_assertions) {
            std::env::var_os("FOXLITE_AGENT_SOCKET").filter(|s| !s.is_empty())
        } else {
            None
        };
        Endpoint {
            verify_server: over.is_none(),
            socket: over
                .map(PathBuf::from)
                .unwrap_or_else(|| wire::socket_path_in(&socket_in)),
            may_launch: std::env::var("FOXLITE_AGENT_NO_LAUNCH").ok().as_deref() != Some("1"),
            data_dir,
            own_exe,
            headless: None,
        }
    }

    /// A Foxlite of our own, without a window.
    pub fn headless(plan: Plan) -> Endpoint {
        let dir = plan.folder();
        Endpoint {
            socket: wire::socket_path_in(&dir),
            verify_server: true,
            data_dir: dir,
            headless: Some(plan),
            ..Endpoint::from_env()
        }
    }
}

/// Why we couldn't get a connection.
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectError {
    pub code: ErrorCode,
    pub message: String,
}

impl ConnectError {
    fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        ConnectError {
            code,
            message: message.into(),
        }
    }
}

impl From<ConnectError> for WireError {
    fn from(e: ConnectError) -> Self {
        WireError::new(e.code, e.message)
    }
}

/// Is agent control on, per Foxlite's saved settings (`None`: no settings
/// file yet — it is off by default)?
pub fn control_enabled(settings_json: Option<&str>) -> bool {
    settings_json
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.get("settings")?.get("agents_enabled")?.as_bool())
        .unwrap_or(false)
}

pub const ENABLE_HINT: &str = "Turn it on in Foxlite ▸ Settings ▸ Agents & automation ▸ \
\"Allow agents and scripts to control Foxlite\", then try again.";

/// What to tell the user when the socket isn't there.
#[derive(Debug, PartialEq)]
pub enum Diagnosis {
    /// Control is off in the settings.
    Disabled,
    /// Foxlite runs but has no socket (just switched on, or a version
    /// without agent control).
    RunningNoSocket,
    /// Not running and we may start it.
    Launch,
    /// Not running and we may not start it.
    NotRunning,
}

pub fn diagnose(enabled: bool, running: bool, may_launch: bool) -> Diagnosis {
    match (enabled, running, may_launch) {
        (false, _, _) => Diagnosis::Disabled,
        (true, true, _) => Diagnosis::RunningNoSocket,
        (true, false, true) => Diagnosis::Launch,
        (true, false, false) => Diagnosis::NotRunning,
    }
}

/// Connect to the socket and check who listens there.
fn connect_once(ep: &Endpoint) -> std::io::Result<Stream> {
    let s = Stream::connect(&ep.socket)?;
    if ep.verify_server {
        // This user's, and this very program (by the listener's audit
        // token: the image that is listening now).
        let ok = procinfo::peer_of(&s).is_some_and(|(_, uid)| uid == procinfo::own_uid())
            && procinfo::peer_token(&s).is_some_and(|t| {
                procinfo::exe_of_token(&t).is_some_and(|exe| {
                    let exe = Path::new(&exe);
                    procinfo::same_program(exe, &ep.own_exe, None) || {
                        let cd = procinfo::signature_of(procinfo::Guest::Token(t)).cdhash;
                        procinfo::same_program(exe, &ep.own_exe, cd.as_deref())
                    }
                })
            });
        if !ok {
            let who = procinfo::peer_of(&s)
                .and_then(|(pid, _)| procinfo::exe_of(pid))
                .unwrap_or_else(|| "an unknown program".into());
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "the control socket {} is held by {who}, not Foxlite — refusing to use it",
                    ep.socket.display()
                ),
            ));
        }
    }
    Ok(s)
}

/// Start Foxlite without bringing it to the front: its app bundle through
/// LaunchServices (`open -g -j`: not activated, launched hidden), or —
/// a development build outside a bundle — the executable directly. Either
/// way with `--background`, so it doesn't take focus once it runs.
fn launch(ep: &Endpoint) -> Result<(), String> {
    if !ep.may_launch {
        return Err("starting Foxlite is disabled (FOXLITE_AGENT_NO_LAUNCH)".into());
    }
    start(ep)
}

#[cfg(windows)]
fn start(ep: &Endpoint) -> Result<(), String> {
    crate::win::command::launch(&ep.own_exe)
}

#[cfg(unix)]
fn start(ep: &Endpoint) -> Result<(), String> {
    let mut cmd = match procinfo::bundle_of(&ep.own_exe) {
        Some(bundle) => {
            let mut c = std::process::Command::new("/usr/bin/open");
            c.args(["-g", "-j"])
                .arg(bundle)
                .args(["--args", "--background"]);
            c
        }
        None => {
            use std::os::unix::process::CommandExt;
            let mut c = std::process::Command::new(&ep.own_exe);
            c.arg("--background").process_group(0);
            c
        }
    };
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("could not start Foxlite ({}): {e}", ep.own_exe.display()))
}

/// Does Foxlite run (whatever became of its socket)?
fn is_running(ep: &Endpoint) -> bool {
    #[cfg(unix)]
    return procinfo::running_app(&ep.own_exe).is_some();
    #[cfg(windows)]
    crate::win::incoming::window_for(&ep.data_dir).is_some()
}

/// Reach Foxlite's socket: connect, or explain, or start Foxlite and wait.
/// `notify` gets progress lines for a human (stderr).
pub fn reach(ep: &Endpoint, notify: &dyn Fn(&str)) -> Result<Stream, ConnectError> {
    if let Some(plan) = &ep.headless {
        return reach_headless(ep, plan);
    }
    let first = match connect_once(ep) {
        Ok(s) => return Ok(s),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(ConnectError::new(ErrorCode::Denied, e.to_string()))
        }
        Err(e) => e,
    };
    let settings = std::fs::read_to_string(ep.data_dir.join("settings.json")).ok();
    let enabled = control_enabled(settings.as_deref()) || !ep.verify_server;
    let running = enabled && is_running(ep);
    match diagnose(enabled, running, ep.may_launch) {
        Diagnosis::Disabled => Err(ConnectError::new(
            ErrorCode::Unavailable,
            format!("Agent control is off in Foxlite. {ENABLE_HINT}"),
        )),
        Diagnosis::NotRunning => Err(ConnectError::new(
            ErrorCode::Unavailable,
            format!(
                "Foxlite isn't running (no control socket at {}: {first}), and starting it is \
                 disabled here. Start Foxlite and try again.",
                ep.socket.display()
            ),
        )),
        d @ (Diagnosis::RunningNoSocket | Diagnosis::Launch) => {
            if d == Diagnosis::Launch {
                notify("Starting Foxlite in the background…");
                launch(ep).map_err(|e| ConnectError::new(ErrorCode::Unavailable, e))?;
            }
            let wait = if d == Diagnosis::Launch {
                LAUNCH_WAIT
            } else {
                Duration::from_secs(3)
            };
            let until = Instant::now() + wait;
            loop {
                match connect_once(ep) {
                    Ok(s) => return Ok(s),
                    Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                        return Err(ConnectError::new(ErrorCode::Denied, e.to_string()))
                    }
                    Err(_) if Instant::now() < until => {
                        std::thread::sleep(Duration::from_millis(150))
                    }
                    Err(e) => {
                        let msg = if d == Diagnosis::Launch {
                            format!("Foxlite was started but its control socket didn't appear ({e}). {ENABLE_HINT}")
                        } else {
                            format!(
                                "Foxlite is running but isn't accepting agents (no control socket: {e}). \
                                 {ENABLE_HINT} If it is already on, quit and reopen Foxlite."
                            )
                        };
                        return Err(ConnectError::new(ErrorCode::Unavailable, msg));
                    }
                }
            }
        }
    }
}

/// Reach the headless Foxlite `plan` is about: start it, unless it runs.
fn reach_headless(ep: &Endpoint, plan: &Plan) -> Result<Stream, ConnectError> {
    let unavailable = |why: String| ConnectError::new(ErrorCode::Unavailable, why);
    let fail = |why: String| Err(unavailable(why));
    let until = Instant::now() + LAUNCH_WAIT;
    let mut started: Option<super::Started> = None;
    loop {
        match connect_once(ep) {
            Ok(s) => return Ok(s),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(ConnectError::new(ErrorCode::Denied, e.to_string()))
            }
            Err(_) => {}
        }
        let ended = started.as_mut().map(super::Started::ended);
        match (plan.there(), ended) {
            (There::Leftover, Some(_)) => {
                let why = plan.why().unwrap_or_else(|| "it ended at once".into());
                headless::clear_away(plan.name(), Duration::from_secs(2));
                return fail(format!("Foxlite couldn't start without a window: {why}"));
            }
            (There::Leftover, None) => {
                headless::clear_away(plan.name(), Duration::from_secs(2));
            }
            (There::Nothing, Some(true)) => {
                return fail(format!(
                    "Foxlite couldn't start without a window: no folder can be made in {}",
                    std::env::temp_dir().display()
                ));
            }
            (There::Nothing, None) if !ep.may_launch => {
                return fail(
                    "no headless Foxlite is running, and starting one is disabled here \
                     (FOXLITE_AGENT_NO_LAUNCH)"
                        .into(),
                );
            }
            (There::Nothing, None) => {
                headless::sweep();
                // (A shell session outlives the command that started it.)
                let stays = plan.what == headless::For::Shell;
                let one = super::start(&ep.own_exe, &plan.args(), stays);
                started = Some(one.map_err(unavailable)?);
            }
            // It is starting.
            _ => {}
        }
        if Instant::now() >= until {
            return fail("Foxlite without a window doesn't answer".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A live, approved connection: calls are multiplexed by id; a reader
/// thread hands each answer to its caller.
pub struct Conn {
    writer: Mutex<Stream>,
    pending: Arc<Mutex<HashMap<u64, Sender<Response>>>>,
    next_id: AtomicU64,
    alive: Arc<AtomicBool>,
    /// What the app said in its hello answer.
    pub hello: Value,
}

impl Conn {
    /// Say hello on `stream` and wait for the owner's approval.
    pub fn handshake(
        stream: Stream,
        role: Role,
        info: Option<ClientInfo>,
        notify: &dyn Fn(&str),
    ) -> Result<Arc<Conn>, WireError> {
        let read = stream
            .try_clone()
            .map_err(|e| WireError::new(ErrorCode::Unavailable, e.to_string()))?;
        let pending: Arc<Mutex<HashMap<u64, Sender<Response>>>> = Arc::default();
        let alive = Arc::new(AtomicBool::new(true));
        let conn = Arc::new(Conn {
            writer: Mutex::new(stream),
            pending: pending.clone(),
            next_id: AtomicU64::new(1),
            alive: alive.clone(),
            hello: Value::Null,
        });
        std::thread::Builder::new()
            .name("foxlite-agent-reader".into())
            .spawn(move || {
                let mut r = BufReader::new(read);
                while let Ok(Some(line)) = wire::read_line(&mut r, MAX_RESPONSE_LINE) {
                    let Ok(resp) = serde_json::from_str::<Response>(&line) else {
                        continue;
                    };
                    let tx = pending
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&resp.id);
                    if let Some(tx) = tx {
                        let _ = tx.send(resp);
                    }
                }
                alive.store(false, Ordering::SeqCst);
                // Wake everyone still waiting: the connection is gone.
                pending.lock().unwrap_or_else(|e| e.into_inner()).clear();
            })
            .map_err(|e| WireError::new(ErrorCode::Internal, e.to_string()))?;
        let id = conn.next_id.fetch_add(1, Ordering::SeqCst);
        let rx = conn.send(
            Request::Hello {
                id,
                v: wire::WIRE_VERSION,
                role,
                client_info: info,
            },
            id,
        )?;
        // Quick answer: allowed already. Slow: the owner is being asked.
        let hello = match rx.recv_timeout(Duration::from_millis(800)) {
            Ok(r) => r,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                notify("Waiting for you to allow this in Foxlite (a prompt is showing there)…");
                rx.recv_timeout(APPROVAL_WAIT).map_err(|_| {
                    WireError::new(
                        ErrorCode::Timeout,
                        format!(
                            "Foxlite didn't get an answer to its \"allow this program?\" prompt in time. \
                             Answer it in Foxlite (click its {}) and try again.",
                            if cfg!(windows) { "taskbar button" } else { "Dock icon" }
                        ),
                    )
                })?
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(WireError::new(
                    ErrorCode::Unavailable,
                    "Foxlite closed the connection",
                ))
            }
        };
        let hello = hello.into_result()?;
        // (Only this function holds the Arc mutably before sharing it.)
        let mut conn = conn;
        if let Some(c) = Arc::get_mut(&mut conn) {
            c.hello = hello;
        }
        Ok(conn)
    }

    fn send(&self, req: Request, id: u64) -> Result<Receiver<Response>, WireError> {
        let (tx, rx) = mpsc::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = wire::write_line(&mut *w, &req) {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(WireError::new(
                ErrorCode::Unavailable,
                format!("lost the connection to Foxlite: {e}"),
            ));
        }
        Ok(rx)
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// Start a call; returns its id (for `cancel`) and where its answer
    /// arrives.
    pub fn start(&self, tool: &str, args: Value) -> Result<(u64, Receiver<Response>), WireError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let rx = self.send(
            Request::Call {
                id,
                tool: tool.to_string(),
                args,
            },
            id,
        )?;
        Ok((id, rx))
    }

    /// Wait for a call's answer.
    pub fn finish(rx: Receiver<Response>, timeout: Duration) -> Result<Value, WireError> {
        match rx.recv_timeout(timeout) {
            Ok(r) => r.into_result(),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(WireError::new(
                ErrorCode::Timeout,
                "Foxlite didn't answer in time",
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(WireError::new(
                ErrorCode::Unavailable,
                "the connection to Foxlite closed (Foxlite quit, or agent control was switched off)",
            )),
        }
    }

    /// One call, start to finish.
    pub fn call(&self, tool: &str, args: Value, timeout: Duration) -> Result<Value, WireError> {
        let (_, rx) = self.start(tool, args)?;
        Conn::finish(rx, timeout)
    }

    /// Tell a headless Foxlite that it may go. (It ends the connection.)
    pub fn quit(&self) {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        if let Ok(rx) = self.send(Request::Quit { id }, id) {
            let _ = rx.recv_timeout(Duration::from_secs(3));
        }
    }

    pub fn cancel(&self, id: u64) {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let _ = wire::write_line(&mut *w, &Request::Cancel { id });
    }
}

/// Reach Foxlite and say hello.
pub fn open(
    ep: &Endpoint,
    role: Role,
    info: Option<ClientInfo>,
    notify: &dyn Fn(&str),
) -> Result<Arc<Conn>, WireError> {
    let stream = reach(ep, notify)?;
    Conn::handshake(stream, role, info, notify)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_flag_is_read_from_settings() {
        assert!(!control_enabled(None));
        assert!(!control_enabled(Some("not json")));
        assert!(!control_enabled(Some(r#"{"settings":{"theme":"dark"}}"#)));
        assert!(!control_enabled(Some(
            r#"{"settings":{"agents_enabled":false}}"#
        )));
        assert!(control_enabled(Some(
            r#"{"settings":{"agents_enabled":true},"bookmarks":[]}"#
        )));
    }

    #[test]
    fn diagnosis_never_launches_when_off_or_forbidden() {
        assert_eq!(diagnose(false, false, true), Diagnosis::Disabled);
        assert_eq!(diagnose(false, true, true), Diagnosis::Disabled);
        assert_eq!(diagnose(true, true, true), Diagnosis::RunningNoSocket);
        assert_eq!(diagnose(true, false, true), Diagnosis::Launch);
        assert_eq!(diagnose(true, false, false), Diagnosis::NotRunning);
    }

    #[test]
    fn unreachable_socket_with_no_launch_says_why() {
        let dir = std::env::temp_dir().join(format!("fx-cli-{}", wire::random_hex()));
        std::fs::create_dir_all(&dir).unwrap();
        let ep = Endpoint {
            socket: dir.join("none.sock"),
            verify_server: true,
            may_launch: false,
            data_dir: dir.clone(),
            own_exe: std::env::current_exe().unwrap(),
            headless: None,
        };
        // No settings file: control is off.
        let e = reach(&ep, &|_| {}).unwrap_err();
        assert_eq!(e.code, ErrorCode::Unavailable);
        assert!(e.message.contains("Agent control is off"), "{}", e.message);
        std::fs::write(
            dir.join("settings.json"),
            r#"{"settings":{"agents_enabled":true}}"#,
        )
        .unwrap();
        let e = reach(&ep, &|_| {}).unwrap_err();
        // (Says it isn't running — or, on a Mac where Foxlite is open, that
        // it runs without a socket. Never starts it.)
        assert!(e.message.contains("running"), "{}", e.message);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_headless_foxlite_is_nobody_elses() {
        let plan = Plan::new(headless::For::Page, true);
        let ep = Endpoint {
            may_launch: false,
            ..Endpoint::headless(plan.clone())
        };
        // In its own folder, whatever the environment says, and checked.
        assert!(ep.socket.starts_with(plan.folder()) && ep.data_dir == plan.folder());
        assert!(ep.verify_server);
        let e = reach(&ep, &|_| {}).unwrap_err();
        assert_eq!(e.code, ErrorCode::Unavailable);
        assert!(e.message.contains("NO_LAUNCH"), "{}", e.message);
        assert_eq!(plan.there(), There::Nothing);
    }

    #[test]
    fn a_listener_that_is_not_foxlite_is_refused() {
        // This test binary listens; with verification on, the client must
        // refuse unless the listener is the same executable — which a test
        // binary is (it is its own exe). So verify against another "own".
        let dir = std::env::temp_dir().join(format!("fx-cli-{}", wire::random_hex()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("s.sock");
        let listener = crate::agent::sock::Listener::bind(&sock).unwrap();
        let ep = Endpoint {
            socket: sock,
            verify_server: true,
            may_launch: false,
            data_dir: dir.clone(),
            own_exe: PathBuf::from("/Applications/NotFoxlite.app/Contents/MacOS/foxlite"),
            headless: None,
        };
        let e = reach(&ep, &|_| {}).unwrap_err();
        assert_eq!(e.code, ErrorCode::Denied);
        assert!(e.message.contains("not Foxlite"), "{}", e.message);
        drop(listener);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
