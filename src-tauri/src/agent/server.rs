//! The control socket: a Unix domain socket in Foxlite's data folder —
//! `<data>/agent/control.sock`, the folder `0700`, the socket `0600`, never
//! TCP — open only while "Allow agents and scripts to control Foxlite" is
//! on. One thread waits for connections; each connection gets a thread
//! (and each call one more, so a long wait doesn't hold up the others).
//!
//! Who connects is read from the kernel and the code signature, never from
//! what the client says (`procinfo::identify`): the peer's audit token
//! (`LOCAL_PEERTOKEN` — pid *and* pid version, so a peer that execs
//! something else after connecting no longer matches), its executable and
//! signature through that token. (On Windows: the process at the other end
//! and when it started, and its file's signature.) When the peer is this same program —
//! `foxlite mcp` / `ctl` — the program that started it is the client; past
//! shells and interpreters, the app behind them is named but can only be
//! allowed until Foxlite quits. "Always Allow" is remembered by signing
//! identity (team + identifier), or for unsigned code by code hash + path,
//! and checked again on every connection.
//!
//! What the prompt is: informed consent, so a program the owner didn't mean
//! to let in is not let in silently. What it isn't: a wall against malware
//! already running as the owner, which can edit Foxlite's settings file or
//! drive the GUI anyway.
//!
//! Start-up races: the folder is created owner-only (an existing one must
//! be ours and is tightened); a socket file already there is only removed
//! when nothing answers on it (a second Foxlite keeps its own); a file that
//! isn't our socket is left alone and reported. Clients, for their part,
//! check the listener is this same program (`cli/client.rs`).

use std::cell::Cell;
use std::collections::HashMap;
use std::io::{BufReader, Read};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use super::activity::{ClientRow, Verdict};
use super::sock::{Listener, Stream};
use super::wire::{self, ErrorCode, Request, Response, Role, WireError};
use super::{exec, hub, mac, policy, procinfo};
use crate::{state, store};

/// How long the owner has to answer the prompt before the client is told
/// to try again (an answer given later still counts next time).
const PROMPT_WAIT: Duration = Duration::from_secs(140);
/// How long a new connection may take to say hello (in all).
const HELLO_WAIT: Duration = Duration::from_secs(15);
/// How long writing one answer may block (a client that stops reading is
/// dropped).
const WRITE_WAIT: Duration = Duration::from_secs(30);

struct ConnEntry {
    stream: Stream,
    client: String,
    calls: HashMap<u64, Arc<AtomicBool>>,
}

struct Running {
    path: PathBuf,
    stop: Arc<AtomicBool>,
}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);
static CONNS: Mutex<Option<HashMap<u64, ConnEntry>>> = Mutex::new(None);
static NEXT_CONN: AtomicU64 = AtomicU64::new(1);
/// Connections accepted but not yet registered (saying hello, or waiting
/// for the owner's answer).
static PENDING: AtomicUsize = AtomicUsize::new(0);
/// One "allow?" prompt at a time.
static PROMPTING: Mutex<()> = Mutex::new(());

fn conns() -> std::sync::MutexGuard<'static, Option<HashMap<u64, ConnEntry>>> {
    CONNS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Those saying hello count, too.
pub fn connections() -> usize {
    PENDING.load(Ordering::SeqCst) + conns().as_ref().map_or(0, HashMap::len)
}

pub fn running() -> bool {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// The socket's path for this profile.
pub fn socket_path(app: &AppHandle) -> Option<PathBuf> {
    #[cfg(unix)]
    let dir = store::data_dir(app)?;
    // (The other folder may be on a server: `AppData\Roaming`.)
    #[cfg(windows)]
    let dir = store::local_data_dir(app);
    Some(wire::socket_path_in(&dir))
}

#[cfg(windows)]
use crate::win::access::private_folder as prepare_dir;

/// Make `dir` an owner-only folder of ours.
#[cfg(unix)]
fn prepare_dir(dir: &Path) -> Result<(), String> {
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("can't create {}: {e}", parent.display()))?;
    }
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("can't create {}: {e}", dir.display())),
    }
    let meta = std::fs::symlink_metadata(dir).map_err(|e| e.to_string())?;
    if !meta.file_type().is_dir() {
        return Err(format!("{} is not a folder", dir.display()));
    }
    if meta.uid() != procinfo::own_uid() {
        return Err(format!("{} belongs to another user", dir.display()));
    }
    if meta.mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("can't restrict {}: {e}", dir.display()))?;
    }
    Ok(())
}

/// Is what is at `path` a socket of this account's? `None`: nothing there.
fn our_socket(path: &Path) -> Option<bool> {
    #[cfg(unix)]
    {
        let meta = std::fs::symlink_metadata(path).ok()?;
        Some(meta.file_type().is_socket() && meta.uid() == procinfo::own_uid())
    }
    // (Nobody else can put one into that folder.)
    #[cfg(windows)]
    crate::win::access::is_socket(path)
}

/// A socket file left at `path`: removed if stale; refused if something
/// answers there (another Foxlite) or it isn't our socket.
fn clear_stale(path: &Path) -> Result<(), String> {
    let Some(ours) = our_socket(path) else {
        return Ok(());
    };
    if !ours {
        return Err(format!(
            "{} exists and isn't Foxlite's socket — remove it and turn agent control on again",
            path.display()
        ));
    }
    if Stream::connect(path).is_ok() {
        return Err(format!(
            "another program is already listening at {} (is a second Foxlite running?)",
            path.display()
        ));
    }
    std::fs::remove_file(path).map_err(|e| format!("can't remove the old socket: {e}"))
}

/// Open the socket and start accepting.
pub fn start(app: &AppHandle) -> Result<(), String> {
    if running() {
        return Ok(());
    }
    let path = socket_path(app).ok_or("Foxlite has no data folder")?;
    if path.as_os_str().len() > wire::SUN_PATH_MAX {
        return Err(format!(
            "the socket path is too long for {} ({} characters): {}",
            if cfg!(windows) { "Windows" } else { "macOS" },
            path.as_os_str().len(),
            path.display()
        ));
    }
    let dir = path.parent().ok_or("bad socket path")?;
    prepare_dir(dir)?;
    clear_stale(&path)?;
    let listener =
        Listener::bind(&path).map_err(|e| format!("can't open {}: {e}", path.display()))?;
    #[cfg(unix)]
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("can't restrict {}: {e}", path.display()))?;
    let stop = Arc::new(AtomicBool::new(false));
    *conns() = Some(HashMap::new());
    let (h, s) = (app.clone(), stop.clone());
    std::thread::Builder::new()
        .name("foxlite-agent-accept".into())
        .spawn(move || accept_loop(&h, listener, &s))
        .map_err(|e| e.to_string())?;
    *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) = Some(Running { path, stop });
    crate::dbg_log!("agent control: listening");
    Ok(())
}

fn accept_loop(app: &AppHandle, listener: Listener, stop: &AtomicBool) {
    for stream in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = stream else { continue };
        // Connections waiting for their hello or the owner's answer count
        // too (and only a few of them may wait at once).
        let pending = PENDING.load(Ordering::SeqCst);
        let full = pending >= policy::MAX_PENDING_CONNECTIONS
            || conns()
                .as_ref()
                .is_none_or(|c| c.len() + pending >= policy::MAX_CONNECTIONS);
        if full {
            let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
            let _ = reply(
                &stream,
                Response::err(0, WireError::new(ErrorCode::Limit, "too many connections")),
            );
            continue;
        }
        // Only this user's processes; from the kernel, not from the client.
        let Some((_, uid)) = procinfo::peer_of(&stream) else {
            continue;
        };
        if uid != procinfo::own_uid() {
            continue;
        }
        let Some(token) = procinfo::peer_token(&stream) else {
            continue;
        };
        PENDING.fetch_add(1, Ordering::SeqCst);
        let h = app.clone();
        let spawned = std::thread::Builder::new()
            .name("foxlite-agent-conn".into())
            .spawn(move || serve(&h, stream, token));
        if spawned.is_err() {
            PENDING.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Close the socket and every connection.
pub fn stop() {
    let r = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(r) = r {
        r.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop so it sees the flag.
        let _ = Stream::connect(&r.path);
        let _ = std::fs::remove_file(&r.path);
    }
    disconnect_all();
    *conns() = None;
}

pub fn disconnect_all() {
    if let Some(c) = conns().as_mut() {
        for e in c.values() {
            for flag in e.calls.values() {
                flag.store(true, Ordering::SeqCst);
            }
            let _ = e.stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// Drop connection `conn`; returns its program's path.
pub fn disconnect(conn: u64) -> Option<String> {
    let c = conns();
    let e = c.as_ref()?.get(&conn)?;
    for flag in e.calls.values() {
        flag.store(true, Ordering::SeqCst);
    }
    let _ = e.stream.shutdown(std::net::Shutdown::Both);
    Some(e.client.clone())
}

fn reply(stream: &Stream, r: Response) -> std::io::Result<()> {
    use std::io::Write;
    let id = r.id;
    // One answer is one line the client reads whole: past its limit, a
    // clean error instead of a line it would drop (and the connection
    // with it).
    let mut bytes = match serde_json::to_vec(&r) {
        Ok(v) if v.len() < wire::MAX_RESPONSE_LINE => v,
        Ok(v) => serde_json::to_vec(&Response::err(
            id,
            WireError::new(
                ErrorCode::Limit,
                format!(
                    "the answer is too large ({} MB) — ask for less (a smaller max_chars, \
                     width or limit)",
                    v.len() >> 20
                ),
            ),
        ))?,
        Err(e) => serde_json::to_vec(&Response::err(
            id,
            WireError::new(ErrorCode::Internal, e.to_string()),
        ))?,
    };
    bytes.push(b'\n');
    let mut s = stream;
    s.write_all(&bytes)?;
    s.flush()
}

/// The connection's stream for reading, with an overall deadline while one
/// is set (the hello): each read waits at most what is left of it, so a
/// client trickling a byte now and then can't hold a slot for long.
struct Timed {
    stream: Stream,
    until: Cell<Option<Instant>>,
}

impl Read for Timed {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Some(until) = self.until.get() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            self.stream.set_read_timeout(Some(left))?;
        }
        self.stream.read(buf)
    }
}

/// Who a connection is (`procinfo::identify`, against this executable).
pub(crate) fn identify(token: &procinfo::AuditToken) -> Result<procinfo::Identity, String> {
    let own = std::env::current_exe()
        .map(|p| procinfo::canonical(&p))
        .unwrap_or_default();
    procinfo::identify(token, &own)
}

/// Who a headless Foxlite's client is: `foxlite` itself, whoever ran it (all
/// commands of a shell session share their tabs). Nobody else gets in.
fn headless_client(token: &procinfo::AuditToken) -> Result<procinfo::Identity, String> {
    let own = std::env::current_exe()
        .map(|p| procinfo::canonical(&p))
        .unwrap_or_default();
    let path = procinfo::exe_of_token(token).ok_or("the connecting program can't be identified")?;
    let ours = procinfo::same_program(Path::new(&path), &own, None) || {
        let sig = procinfo::signature_of(procinfo::Guest::Token(*token));
        procinfo::same_program(Path::new(&path), &own, sig.cdhash.as_deref())
    };
    if !ours {
        return Err("a headless Foxlite only answers the foxlite command".into());
    }
    Ok(procinfo::Identity {
        key: "headless".into(),
        name: "Headless".into(),
        title: String::new(),
        detail: String::new(),
        path,
        via: None,
        remember: false,
    })
}

/// What the prompt says a program will be able to do, as Settings stand.
fn abilities(owner_session: bool, read_active: bool) -> String {
    let session = if owner_session {
        "using your signed-in session (as you chose in Settings)"
    } else {
        "in a separate, temporary session (not your logins)"
    };
    let active = if read_active {
        "It can also read and take pictures of the tab you are looking at (as you chose in \
         Settings), but not see what is in its form fields. "
    } else {
        ""
    };
    format!(
        "It will be able to open tabs of its own (in the background, {session}), \
         read and take pictures of the pages in them, click and type there, and run scripts in them. \
         {active}It can't see your other tabs, history, bookmarks, passwords or settings."
    )
}

/// Ask the owner about `who` (blocking this connection's thread; one
/// prompt at a time, and none for a while after the owner refused one).
/// Records the answer.
fn ask(app: &AppHandle, who: &procinfo::Identity, role: Role) -> Verdict {
    let deadline = Instant::now() + PROMPT_WAIT;
    // Wait our turn; someone else's answer may settle it meanwhile.
    let _turn = loop {
        if let Ok(g) = PROMPTING.try_lock() {
            break g;
        }
        if Instant::now() >= deadline {
            return Verdict::Ask;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let trusted = store::lock(app).settings.agents_trusted.clone();
    let v = hub().approvals.verdict(&who.key, &trusted, Instant::now());
    if v != Verdict::Ask {
        return v;
    }
    // After a refusal, Foxlite stays quiet for a while — for every program,
    // so a stream of new names can't keep a prompt up.
    if hub().approvals.prompt_gate(Instant::now()).is_err() {
        return Verdict::Deny;
    }
    hub().approvals.note_prompt(Instant::now());
    let (owner_session, read_active) = {
        let s = store::lock(app);
        (
            s.settings.agents_owner_session,
            s.settings.agents_read_active,
        )
    };
    let how = match role {
        Role::Mcp => "as an MCP server",
        Role::Ctl => "from the command line",
    };
    let through = who
        .via
        .as_deref()
        .map(|v| {
            format!(
                "\nConnecting through {} {how}.",
                policy::display_text(v, 300)
            )
        })
        .unwrap_or_default();
    let remember = if cfg!(windows) && who.remember {
        "Allow lasts until Foxlite quits. With the box ticked, this program is remembered (by its \
         signature, or for unsigned code this exact build)."
    } else if who.remember {
        "Allow: until Foxlite quits. Always Allow: remembered for this program (by its signature, \
         or for unsigned code this exact build)."
    } else {
        "Allow: until Foxlite quits (this can't be remembered: Foxlite can't tell programs run \
         this way apart)."
    };
    let info = format!(
        "{}{through}\n\n{}\n\n\
         {remember} You can stop agents any time in Settings ▸ Agents & automation.",
        who.detail,
        abilities(owner_session, read_active)
    );
    let (tx, rx) = mpsc::channel();
    let h = app.clone();
    let (title, always, who2) = (who.title.clone(), who.remember, who.clone());
    let _ = app.run_on_main_thread(move || {
        let win = state::lock(&h).focused_label();
        let window = win.and_then(|w| h.get_window(&w));
        let Some(window) = window else {
            let _ = tx.send(mac::Answer::Deny);
            return;
        };
        let h2 = h.clone();
        mac::ask_owner(
            &window,
            title,
            info,
            always,
            Box::new(move |a| {
                record(&h2, &who2, a);
                let _ = tx.send(a);
            }),
        );
    });
    match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(mac::Answer::Allow | mac::Answer::Always) => Verdict::Allow,
        Ok(mac::Answer::Deny) => Verdict::Deny,
        Err(_) => Verdict::Ask,
    }
}

/// Remember the owner's answer ("Always" only for an identity that can be
/// pinned down — the prompt doesn't offer it otherwise).
fn record(app: &AppHandle, who: &procinfo::Identity, a: mac::Answer) {
    match a {
        mac::Answer::Allow => hub().approvals.allow_session(&who.key),
        mac::Answer::Always if who.remember && policy::is_trust_key(&who.key) => {
            hub().approvals.allow_session(&who.key);
            {
                let mut s = store::lock(app);
                if !s.settings.agents_trusted.contains(&who.key) {
                    s.settings.agents_trusted.push(who.key.clone());
                }
            }
            store::touch(app, store::Dirty::Settings);
        }
        mac::Answer::Always => hub().approvals.allow_session(&who.key),
        mac::Answer::Deny => hub().approvals.deny(&who.key, Instant::now()),
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// One connection, from hello to the end.
fn serve(app: &AppHandle, stream: Stream, token: procinfo::AuditToken) {
    // Counted as pending until it is registered (or turned away).
    struct Pending(bool);
    impl Pending {
        fn done(&mut self) {
            if !self.0 {
                self.0 = true;
                PENDING.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }
    impl Drop for Pending {
        fn drop(&mut self) {
            self.done();
        }
    }
    let mut pending = Pending(false);
    let _ = stream.set_write_timeout(Some(WRITE_WAIT));
    let Ok(read) = stream.try_clone() else { return };
    let timed = Timed {
        stream: read,
        until: Cell::new(Some(Instant::now() + HELLO_WAIT)),
    };
    let mut reader = BufReader::new(timed);
    let hello = match wire::read_line(&mut reader, wire::MAX_REQUEST_LINE) {
        Ok(Some(line)) => serde_json::from_str::<Request>(&line).ok(),
        _ => None,
    };
    let Some(Request::Hello {
        id,
        v,
        role,
        client_info,
    }) = hello
    else {
        let _ = reply(
            &stream,
            Response::err(0, WireError::new(ErrorCode::BadRequest, "say hello first")),
        );
        return;
    };
    if v != wire::WIRE_VERSION {
        let _ = reply(
            &stream,
            Response::err(
                id,
                WireError::new(
                    ErrorCode::BadRequest,
                    format!("this Foxlite speaks control protocol {}, not {v}: use the foxlite command of the same version", wire::WIRE_VERSION),
                ),
            ),
        );
        return;
    }
    reader.get_ref().until.set(None);
    let _ = reader.get_ref().stream.set_read_timeout(None);
    if !running() {
        let _ = reply(
            &stream,
            Response::err(
                id,
                WireError::new(ErrorCode::Unavailable, "agent control was switched off"),
            ),
        );
        return;
    }
    // Who it is — or, when the system can't say, no.
    let headless = crate::headless::active();
    let who = match if headless {
        headless_client(&token)
    } else {
        identify(&token)
    } {
        Ok(w) => w,
        Err(e) => {
            crate::dbg_log!("agent control: refused a connection: {e}");
            let _ = reply(
                &stream,
                Response::err(
                    id,
                    WireError::new(
                        ErrorCode::Denied,
                        format!("Foxlite refused the connection: {e}."),
                    ),
                ),
            );
            return;
        }
    };
    let trusted = store::lock(app).settings.agents_trusted.clone();
    let mut verdict = if headless {
        Verdict::Allow
    } else {
        hub().approvals.verdict(&who.key, &trusted, Instant::now())
    };
    if verdict == Verdict::Ask {
        verdict = ask(app, &who, role);
    }
    match verdict {
        Verdict::Allow => {}
        Verdict::Deny => {
            let _ = reply(
                &stream,
                Response::err(
                    id,
                    WireError::new(
                        ErrorCode::Denied,
                        "The owner didn't allow this program to control Foxlite (Settings ▸ Agents & automation), or refused one recently: try again later.",
                    ),
                ),
            );
            return;
        }
        Verdict::Ask => {
            let _ = reply(
                &stream,
                Response::err(
                    id,
                    WireError::new(
                        ErrorCode::Timeout,
                        "No answer yet to Foxlite's \"allow this program?\" prompt — answer it in Foxlite and try again.",
                    ),
                ),
            );
            return;
        }
    }
    // The identity was checked at connect time; it must still be the same
    // process image now (not exited or exec'd while the owner was asked).
    if procinfo::exe_of_token(&token).is_none() {
        return;
    }
    let conn = NEXT_CONN.fetch_add(1, Ordering::SeqCst);
    let Ok(registered) = stream.try_clone() else {
        return;
    };
    match conns().as_mut() {
        Some(c) => {
            c.insert(
                conn,
                ConnEntry {
                    stream: registered,
                    client: who.key.clone(),
                    calls: HashMap::new(),
                },
            );
        }
        None => return,
    }
    pending.done();
    let says = client_info
        .map(|i| policy::display_text(format!("{} {}", i.name, i.version).trim(), 80))
        .unwrap_or_default();
    {
        let trusted = store::lock(app).settings.agents_trusted.contains(&who.key);
        hub().clients.push(ClientRow {
            conn,
            name: who.name.clone(),
            path: policy::display_text(&who.path, 300),
            role: match role {
                Role::Mcp => "mcp".into(),
                Role::Ctl => "ctl".into(),
            },
            says,
            since: now_secs(),
            calls: 0,
            trusted,
        });
    }
    super::changed(app);
    let writer = Arc::new(Mutex::new(stream));
    {
        let w = writer.lock().unwrap_or_else(|e| e.into_inner());
        let _ = reply(
            &w,
            Response::ok(
                id,
                json!({
                    "server": "Foxlite",
                    "version": env!("CARGO_PKG_VERSION"),
                    "client": {"name": who.name, "path": who.path},
                    "tab_limit": super::max_tabs(app),
                }),
            ),
        );
    }
    let caller = exec::Caller {
        conn,
        client: who.key.clone(),
        name: who.name.clone(),
        role,
    };
    // An answer that can't be written (the client stopped reading): drop
    // the connection.
    let send = |w: &Arc<Mutex<Stream>>, r: Response| {
        let w = w.lock().unwrap_or_else(|e| e.into_inner());
        if reply(&w, r).is_err() {
            let _ = w.shutdown(std::net::Shutdown::Both);
        }
    };
    while let Ok(Some(line)) = wire::read_line(&mut reader, wire::MAX_REQUEST_LINE) {
        let req = match serde_json::from_str::<Request>(&line) {
            Ok(r) => r,
            Err(e) => {
                send(
                    &writer,
                    Response::err(0, WireError::new(ErrorCode::BadRequest, e.to_string())),
                );
                continue;
            }
        };
        match req {
            Request::Cancel { id } => {
                if let Some(flag) = conns()
                    .as_ref()
                    .and_then(|c| c.get(&conn))
                    .and_then(|e| e.calls.get(&id))
                {
                    flag.store(true, Ordering::SeqCst);
                }
            }
            Request::Quit { id } => {
                if headless {
                    send(&writer, Response::ok(id, Value::Null));
                    return crate::headless::dismiss(app);
                }
                send(
                    &writer,
                    Response::err(
                        id,
                        WireError::new(ErrorCode::Denied, "only the owner quits Foxlite"),
                    ),
                );
            }
            Request::Hello { id, .. } => {
                send(
                    &writer,
                    Response::err(
                        id,
                        WireError::new(ErrorCode::BadRequest, "already said hello"),
                    ),
                );
            }
            Request::Call { id, tool, args } => {
                let cancel = Arc::new(AtomicBool::new(false));
                let refused = {
                    let mut c = conns();
                    match c.as_mut().and_then(|c| c.get_mut(&conn)) {
                        Some(e) if e.calls.contains_key(&id) => Some(WireError::new(
                            ErrorCode::BadRequest,
                            format!("call id {id} is already in use"),
                        )),
                        Some(e) if e.calls.len() < policy::MAX_CALLS_PER_CONNECTION => {
                            e.calls.insert(id, cancel.clone());
                            None
                        }
                        _ => Some(WireError::new(
                            ErrorCode::Limit,
                            format!("at most {} calls at once", policy::MAX_CALLS_PER_CONNECTION),
                        )),
                    }
                };
                if let Some(e) = refused {
                    send(&writer, Response::err(id, e));
                    continue;
                }
                let (h, w, c) = (app.clone(), writer.clone(), caller.clone());
                let _ = std::thread::Builder::new()
                    .name("foxlite-agent-call".into())
                    .spawn(move || {
                        let out = exec::run(&h, &c, &tool, args, &cancel);
                        if let Some(e) = conns().as_mut().and_then(|m| m.get_mut(&c.conn)) {
                            e.calls.remove(&id);
                        }
                        if let Some(row) = hub().clients.iter_mut().find(|r| r.conn == c.conn) {
                            row.calls += 1;
                        }
                        super::changed(&h);
                        if cancel.load(Ordering::SeqCst) {
                            return;
                        }
                        let resp = match out {
                            Ok(r) => {
                                Response::ok(id, serde_json::to_value(r).unwrap_or(Value::Null))
                            }
                            Err(e) => Response::err(id, e),
                        };
                        let w = w.lock().unwrap_or_else(|e| e.into_inner());
                        if reply(&w, resp).is_err() {
                            let _ = w.shutdown(std::net::Shutdown::Both);
                        }
                    });
            }
        }
    }
    // Gone: stop its calls, forget the connection.
    if let Some(e) = conns().as_mut().and_then(|c| c.remove(&conn)) {
        for flag in e.calls.values() {
            flag.store(true, Ordering::SeqCst);
        }
    }
    {
        let mut h = hub();
        h.clients.retain(|r| r.conn != conn);
        h.current.remove(&format!("c{conn}"));
    }
    super::changed(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_says_what_settings_allow() {
        let (a, b) = (abilities(false, false), abilities(true, true));
        assert!(!a.contains("looking at") && a.contains("not your logins"));
        assert!(b.contains("pictures of the tab you are looking at"));
        assert!(b.contains("signed-in session"));
    }

    fn scratch() -> PathBuf {
        // Short: socket paths are limited to 103 bytes (107 on Windows).
        let base = match cfg!(windows) {
            true => std::env::temp_dir(),
            false => PathBuf::from("/tmp"),
        };
        let d = base.join(format!("fxs-{}", &wire::random_hex()[..8]));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// (On Windows: `win/access.rs`.)
    #[test]
    #[cfg(unix)]
    fn the_folder_is_owner_only() {
        let base = scratch();
        let dir = base.join("agent");
        prepare_dir(&dir).unwrap();
        let mode = std::fs::metadata(&dir).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o700);
        // A loose existing folder is tightened.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        prepare_dir(&dir).unwrap();
        assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        // A file (or a link) where the folder should be is refused.
        let f = base.join("file");
        std::fs::write(&f, "x").unwrap();
        assert!(prepare_dir(&f).is_err());
        let l = base.join("link");
        std::os::unix::fs::symlink(&dir, &l).unwrap();
        assert!(prepare_dir(&l).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn stale_sockets_go_live_ones_stay() {
        let base = scratch();
        let path = base.join("s.sock");
        // (`exists` would open it, which Windows doesn't let one do.)
        let there = || std::fs::symlink_metadata(&path).is_ok();
        // Nothing there: fine.
        clear_stale(&path).unwrap();
        // A live listener (another Foxlite): refused, left alone.
        let l = Listener::bind(&path).unwrap();
        assert!(clear_stale(&path)
            .unwrap_err()
            .contains("already listening"));
        assert!(there());
        // Stale (listener gone): removed.
        drop(l);
        clear_stale(&path).unwrap();
        assert!(!there());
        // Not a socket: refused, left alone.
        std::fs::write(&path, "x").unwrap();
        assert!(clear_stale(&path).is_err());
        assert!(there());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_foxlite_client_is_known_by_who_started_it() {
        // This test process is "this program" to itself: connecting to it,
        // the client is whoever started it (the test runner, or what is
        // behind it).
        let (a, b) = Stream::pair().unwrap();
        let token = procinfo::peer_token(&a).expect("token");
        assert_eq!(token.pid(), std::process::id() as i32);
        let who = identify(&token).expect("identified");
        assert!(who.via.is_some(), "{who:?}");
        assert!(Path::new(&who.path).is_absolute(), "{who:?}");
        assert!(!who.key.is_empty() && !who.title.is_empty());
        // Only identities that can be pinned down may be remembered.
        assert_eq!(who.remember, policy::is_trust_key(&who.key), "{who:?}");
        drop(b);
    }

    #[test]
    fn the_hello_deadline_is_for_the_whole_hello() {
        let (a, mut b) = Stream::pair().unwrap();
        let mut r = BufReader::new(Timed {
            stream: a,
            until: Cell::new(Some(Instant::now() + Duration::from_millis(300))),
        });
        // A byte at a time, each well inside a per-read timeout: still cut
        // off at the deadline.
        let feeder = std::thread::spawn(move || {
            for _ in 0..20 {
                if std::io::Write::write_all(&mut b, b"x").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let start = Instant::now();
        let got = wire::read_line(&mut r, wire::MAX_REQUEST_LINE);
        assert!(got.is_err(), "{got:?}");
        assert!(start.elapsed() < Duration::from_millis(900));
        drop(r);
        let _ = feeder.join();
    }

    #[test]
    fn oversized_answers_become_errors() {
        let (a, b) = Stream::pair().unwrap();
        let big = Response::ok(7, json!({"data": "x".repeat(wire::MAX_RESPONSE_LINE + 10)}));
        let t = std::thread::spawn(move || {
            let mut r = BufReader::new(b);
            wire::read_line(&mut r, wire::MAX_RESPONSE_LINE)
        });
        reply(&a, big).unwrap();
        let line = t.join().unwrap().unwrap().unwrap();
        let back: Response = serde_json::from_str(&line).unwrap();
        assert_eq!(back.id, 7);
        assert_eq!(back.error.unwrap().code, ErrorCode::Limit);
    }
}
