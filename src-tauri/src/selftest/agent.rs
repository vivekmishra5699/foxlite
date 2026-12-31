//! `FOXLITE_SELFTEST=agent` (debug builds): agent control end to end on the
//! real engine. Logs `CHECK <name>: OK|FAIL (…)`, then quits. Run with a
//! scratch HOME (`HOME=<s> CFFIXED_USER_HOME=<s>`; on Windows
//! `FOXLITE_DATA_DIR=<s>`): it switches agent
//! control on in that profile, serves a test page from 127.0.0.1 itself
//! (no network needed), and drives Foxlite through its own control socket
//! with the same client code `foxlite ctl` uses — so the socket, the
//! approval memory, the tools and the page helpers are all real.
//!
//! What it covers: the socket's folder and permissions; a client is
//! refused until approved, then allowed ("Always Allow" pre-recorded — a
//! script can't click the owner's prompt); `open` in the background (the
//! tab in front and keyboard focus never change; the tab is badged, in the
//! agent's group); its own data store; `read` (Markdown), `links`, `find`,
//! `snapshot` refs, `type` + `press Enter` submitting a form, `click`
//! opening a `confirm()` that is held for the agent and answered with
//! `dialog`; `console` (log, error with source) and `network` (the
//! document's status natively, a fetch with method and status, a 404);
//! `evaluate`; screenshots (viewport, element, full page); `set_viewport`
//! and `emulate`; `page_info`; the owner's tab invisible; private-network
//! rules; nothing in history or the session; `close`; switching control off
//! removes the socket.
//!
//! And the security review's cases: an agent tab never reaches one of
//! Foxlite's own pages — by a link, a frame, a script, a meta refresh or a
//! server redirect — and its webview is outside every IPC capability; a
//! web page in the owner's tab can't go there either, while Home and
//! back/forward still can; a file input never opens a chooser (the agent is
//! told), `evaluate` has no user activation, no fullscreen or clipboard in
//! agent tabs; password / card field values never reach the agent, and in
//! the owner's tab no field values at all; turning "Use my signed-in
//! session" off closes such agent tabs and tells their agent.
//!
//! Things a scripted run can't do: answer the real prompt,
//! or see the badge (the chrome's DOM is checked instead).

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tauri::AppHandle;

use super::check;
use crate::agent::{procinfo, sock, wire};
use crate::cli::client::{self, Endpoint};
use crate::{state, store, tabs};

/// The test page: a form, a confirm(), console output, a fetch and a 404.
const PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Agent test page</title></head>
<body><main><h1>Agent test page</h1>
<p>This page exercises Foxlite's agent tools: reading, snapshots, typing, dialogs, console and network capture.</p>
<ul><li><a href="/two">Second page</a></li><li><a href="https://example.com/">Outside</a></li></ul>
<form id="f"><label for="q">Query</label><input id="q" name="q"><button>Go</button></form>
<button id="ask" onclick="document.getElementById('out').textContent = confirm('Proceed?') ? 'yes' : 'no'">Ask</button>
<p id="out"></p><p id="sent"></p></main>
<iframe title="Another page" src="/two"></iframe>
<script>
console.log('hello from the page', {n: 1});
document.getElementById('f').addEventListener('submit', (e) => { e.preventDefault(); document.getElementById('sent').textContent = 'sent ' + document.getElementById('q').value; });
fetch('/api/data', {method: 'POST', body: 'x'}).then((r) => r.json()).then((d) => console.log('api', d.ok));
fetch('/missing');
setTimeout(() => { throw new Error('boom from a timer'); }, 50);
</script></body></html>"#;

/// Where Foxlite's own pages are (written `OWN` in the test pages).
const OWN: &str = if cfg!(windows) {
    "http://tauri.localhost"
} else {
    "tauri://localhost"
};

/// A link and a frame to Foxlite's own pages.
const ESCAPE: &str = r#"<!doctype html><title>Escape</title><p>escape</p>
<a id="int" href="OWN/history.html">history</a>
<iframe id="fr" src="OWN/settings.html"></iframe>"#;
/// A meta refresh to one.
const REFRESH: &str = r#"<!doctype html><title>Refresh</title>
<meta http-equiv="refresh" content="0;url=OWN/history.html"><p>refresh</p>"#;
/// A file input and a fullscreen button.
const FILE: &str = r#"<!doctype html><title>File</title><input type="file" id="file">
<button id="fs" onclick="document.documentElement.requestFullscreen && document.documentElement.requestFullscreen().catch(()=>{})">Full</button>"#;
/// Fields: a visible value, a password, a card number, a draft. (The
/// password in one piece only in its field: a page's own source, scripts
/// too, is the agent's to read.)
const FORM: &str = r#"<!doctype html><title>Form</title><main><h1>Form</h1><form>
<label>Name <input id="name" value="visible name"></label>
<label>Password <input type="password" id="pw" autocomplete="current-password"></label>
<label>Card <input id="cc" autocomplete="cc-number" value="4111111111111111"></label>
<label>Note <textarea id="note">draft note</textarea></label></form></main>
<script>document.getElementById('pw').value = ['hunter2', 'secret'].join('-');</script>"#;
/// The owner's page that tries to take its tab to a Foxlite page.
const OWNER_NAV: &str = r#"<!doctype html><title>Owner page</title><p>owner page</p>
<script>setTimeout(() => { location = 'OWN/settings.html'; }, 200);</script>"#;

/// Serve the test page (and /two, /api/data, 404s) on 127.0.0.1.
fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut first = String::new();
                if reader.read_line(&mut first).is_err() {
                    return;
                }
                let mut len = 0usize;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).is_err() || h.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; len];
                let _ = std::io::Read::read_exact(&mut reader, &mut body);
                let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
                let html = |t: &str| ("200 OK", "text/html", t.replace("OWN/", &format!("{OWN}/")));
                let (status, ctype, text) = match path.as_str() {
                    "/" => html(PAGE),
                    "/two" => html("<!doctype html><title>Second</title><p>The second page.</p>"),
                    "/api/data" => ("200 OK", "application/json", r#"{"ok":true}"#.into()),
                    "/escape" => html(ESCAPE),
                    "/refresh" => html(REFRESH),
                    "/file" => html(FILE),
                    "/form" => html(FORM),
                    "/owner-nav" => html(OWNER_NAV),
                    "/redir" => ("302 Found", "text/plain", String::new()),
                    _ => ("404 Not Found", "text/plain", "not found".into()),
                };
                let location = if path == "/redir" {
                    format!("Location: {OWN}/history.html\r\n")
                } else {
                    String::new()
                };
                let mut s = stream;
                let _ = write!(
                    s,
                    "HTTP/1.1 {status}\r\n{location}Content-Type: {ctype}; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
            });
        }
    });
    port
}

/// Who the server will say an in-process client is (the client is this
/// Foxlite process, so: whoever started it) — its approval key, from the
/// same `procinfo::identify` the server uses, on our own audit token.
fn this_client() -> String {
    let (a, _b) = sock::Stream::pair().expect("socket pair");
    let own = procinfo::canonical(&std::env::current_exe().expect("exe"));
    procinfo::peer_token(&a)
        .and_then(|t| procinfo::identify(&t, &own).ok())
        .map(|i| i.key)
        .unwrap_or_default()
}

/// Can only the owner get at the socket? (On a Mac: its mode and its
/// folder's; on Windows the folder's rules, which its files inherit.)
#[cfg(unix)]
fn check_permissions(socket: &std::path::Path) {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let meta = std::fs::symlink_metadata(socket);
    check(
        "agent: socket is owner-only",
        meta.as_ref().is_ok_and(|m| m.mode() & 0o777 == 0o600),
        format!("{:?}", meta.map(|m| format!("{:o}", m.mode() & 0o777))),
    );
    let dir_mode =
        std::fs::metadata(socket.parent().expect("dir")).map(|m| m.permissions().mode() & 0o777);
    check(
        "agent: socket folder is 0700",
        dir_mode.as_ref().is_ok_and(|m| *m == 0o700),
        format!("{dir_mode:?}"),
    );
}

#[cfg(windows)]
fn check_permissions(socket: &std::path::Path) {
    let me = crate::win::processes::own_sid().unwrap_or_default();
    // Nobody but this account, Windows and administrators.
    let alone = |rules: &str| {
        rules.matches("(A;").count() == 3
            && [me.as_str(), "SY", "BA"]
                .iter()
                .all(|who| rules.contains(&format!("FA;;;{who})")))
    };
    check(
        "agent: the socket is there",
        crate::win::access::is_socket(socket) == Some(true),
        socket.display(),
    );
    let rules = crate::win::access::said(socket);
    check("agent: socket is owner-only", alone(&rules), &rules);
    let rules = crate::win::access::said(socket.parent().expect("dir"));
    check(
        "agent: socket folder is owner-only",
        alone(&rules) && rules.starts_with("D:P"),
        &rules,
    );
}

/// Is there a socket? (`Path::exists` can't tell on Windows.)
fn there(socket: &std::path::Path) -> bool {
    std::fs::symlink_metadata(socket).is_ok()
}

/// Change one agent setting as the settings page would.
fn set_setting(app: &AppHandle, f: fn(&mut store::Settings, bool), on: bool) {
    on_main(app, move |app| {
        f(&mut store::lock(app).settings, on);
        store::touch(app, store::Dirty::Settings);
        crate::agent::settings_changed(app);
    });
}

fn on_main<T: Send + 'static>(
    app: &AppHandle,
    f: impl FnOnce(&AppHandle) -> T + Send + 'static,
) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    let h = app.clone();
    let _ = app.run_on_main_thread(move || {
        let _ = tx.send(f(&h));
    });
    rx.recv_timeout(Duration::from_secs(20))
        .expect("main thread")
}

/// Turn agent control on or off as the settings page would.
fn set_enabled(app: &AppHandle, on: bool, trusted: Vec<String>) {
    on_main(app, move |app| {
        {
            let mut s = store::lock(app);
            s.settings.agents_enabled = on;
            s.settings.agents_trusted = trusted;
        }
        store::touch(app, store::Dirty::Settings);
        crate::agent::settings_changed(app);
    });
}

pub fn start(app: &AppHandle) {
    let app = app.clone();
    std::thread::Builder::new()
        .name("foxlite-selftest-agent".into())
        .spawn(move || run(&app))
        .ok();
}

fn call(conn: &client::Conn, tool: &str, args: Value) -> Result<wire::ToolResult, wire::WireError> {
    let v = conn.call(tool, args, Duration::from_secs(90))?;
    serde_json::from_value(v)
        .map_err(|e| wire::WireError::new(wire::ErrorCode::Internal, e.to_string()))
}

fn text_of(r: &wire::ToolResult) -> String {
    r.page.as_ref().map(|p| p.text.clone()).unwrap_or_default()
}

fn run(app: &AppHandle) {
    std::thread::sleep(Duration::from_secs(3));
    let port = serve();
    let base = format!("http://127.0.0.1:{port}/");
    let socket = crate::agent::socket_path(app).expect("data dir");
    let ep = Endpoint {
        socket: socket.clone(),
        verify_server: true,
        may_launch: false,
        data_dir: store::data_dir(app).expect("data dir"),
        own_exe: procinfo::canonical(&std::env::current_exe().expect("exe")),
        headless: None,
    };

    // Off: no socket.
    check(
        "agent: off by default, no socket",
        !there(&socket),
        socket.display(),
    );

    // On, with nobody trusted: a client is refused at once? No — it would
    // ask the owner. Deny it first (as the prompt's "Don't Allow" does),
    // then check the refusal.
    set_enabled(app, true, Vec::new());
    std::thread::sleep(Duration::from_millis(300));
    check_permissions(&socket);
    let client_exe = this_client();
    crate::agent::hub()
        .approvals
        .deny(&client_exe, std::time::Instant::now());
    let refused = client::open(&ep, wire::Role::Ctl, None, &|_| {});
    check(
        "agent: a refused program is told so",
        refused
            .as_ref()
            .err()
            .is_some_and(|e| e.code == wire::ErrorCode::Denied),
        refused
            .as_ref()
            .err()
            .map(|e| e.message.clone())
            .unwrap_or_default(),
    );
    crate::agent::hub().approvals.forget(&client_exe);
    // Allowed for this run (an in-process client is usually run from a
    // shell: no "Always" for it).
    crate::agent::hub().approvals.clear();
    crate::agent::hub().approvals.allow_session(&client_exe);

    let conn = match client::open(&ep, wire::Role::Ctl, None, &|m| {
        crate::dbg_log!("selftest agent: {m}")
    }) {
        Ok(c) => c,
        Err(e) => {
            check("agent: trusted client connects", false, e.message);
            app.exit(1);
            return;
        }
    };
    check("agent: trusted client connects", true, &conn.hello);

    let front_before = on_main(app, |app| state::lock(app).active_tab().map(|t| t.id));
    let opened = call(&conn, "open", json!({"url": base}));
    let tab = opened
        .as_ref()
        .ok()
        .and_then(|r| r.data["tab"].as_u64())
        .unwrap_or(0) as usize;
    check(
        "agent: open loads in the background",
        opened
            .as_ref()
            .is_ok_and(|r| r.data["load_state"] == "complete" && r.data["status"] == 200),
        format!("{opened:?}"),
    );
    let (front_after, mark, own_store, group_named) = on_main(app, move |app| {
        let st = state::lock(app);
        let t = st.tab(tab).cloned();
        let gname = t.as_ref().and_then(|t| t.group).and_then(|g| {
            st.windows
                .iter()
                .find_map(|w| w.group(g))
                .map(|g| g.name.clone())
        });
        (
            st.active_tab().map(|t| t.id),
            t.as_ref().and_then(|t| t.agent.clone()).map(|a| a.name),
            t.as_ref().is_some_and(|t| t.ephemeral()),
            gname,
        )
    });
    check(
        "agent: the tab in front didn't change",
        front_before == front_after,
        format!("{front_before:?} → {front_after:?}"),
    );
    check(
        "agent: the tab is marked and grouped",
        mark.is_some() && group_named == mark,
        format!("{mark:?} / {group_named:?}"),
    );
    check("agent: it has its own data store", own_store, own_store);

    let read = call(&conn, "read", json!({}));
    check(
        "agent: read gives Markdown",
        read.as_ref().is_ok_and(|r| {
            text_of(r).contains("# Agent test page") && text_of(r).contains("[Second page](")
        }),
        format!("{read:?}"),
    );
    let links = call(&conn, "links", json!({"same_site": true}));
    check(
        "agent: links",
        links.as_ref().is_ok_and(|r| text_of(r).contains("/two")),
        format!("{links:?}"),
    );
    let find = call(&conn, "find", json!({"query": "agent tools"}));
    check(
        "agent: find",
        find.as_ref().is_ok_and(|r| r.data["total"] == 1),
        format!("{find:?}"),
    );
    let snap = call(&conn, "snapshot", json!({}));
    let outline = snap.as_ref().map(text_of).unwrap_or_default();
    let ref_of = |re: &str| -> Option<String> {
        outline
            .lines()
            .find(|l| l.contains(re))
            .and_then(|l| l.split('[').nth(1))
            .and_then(|r| r.split(']').next())
            .map(str::to_string)
    };
    let q = ref_of("textbox \"Query\"");
    let ask = ref_of("button \"Ask\"");
    check(
        "agent: snapshot has refs",
        q.is_some() && ask.is_some(),
        &outline,
    );

    let typed = call(
        &conn,
        "type",
        json!({"ref": q, "text": "foxes", "submit": true}),
    );
    std::thread::sleep(Duration::from_millis(300));
    let after = call(&conn, "find", json!({"query": "sent foxes"}));
    check(
        "agent: type + Enter submits the form",
        typed.is_ok() && after.as_ref().is_ok_and(|r| r.data["total"] == 1),
        format!("{typed:?} {after:?}"),
    );

    let clicked = call(&conn, "click", json!({"ref": ask}));
    check(
        "agent: a confirm() is held for the agent",
        clicked
            .as_ref()
            .is_ok_and(|r| r.data["dialog"]["kind"] == "confirm"),
        format!("{clicked:?}"),
    );
    let blocked = call(&conn, "read", json!({}));
    check(
        "agent: tools wait for the dialog's answer",
        blocked
            .as_ref()
            .err()
            .is_some_and(|e| e.message.contains("dialog")),
        format!("{blocked:?}"),
    );
    let answered = call(&conn, "dialog", json!({"action": "accept"}));
    std::thread::sleep(Duration::from_millis(200));
    let yes = call(&conn, "find", json!({"query": "yes"}));
    check(
        "agent: dialog accept",
        answered.is_ok()
            && yes
                .as_ref()
                .is_ok_and(|r| r.data["total"].as_u64() >= Some(1)),
        format!("{answered:?} {yes:?}"),
    );

    let console = call(&conn, "console", json!({}));
    let ctext = console.as_ref().map(text_of).unwrap_or_default();
    check(
        "agent: console log + uncaught error with source",
        ctext.contains("hello from the page")
            && ctext.contains("boom from a timer")
            && ctext.contains("(exception)"),
        &ctext,
    );
    let net = call(&conn, "network", json!({}));
    let ntext = net.as_ref().map(text_of).unwrap_or_default();
    check(
        "agent: network: document, frame, POST fetch, 404",
        ntext.contains("GET 200 document")
            && ntext.contains("GET 200 subdocument")
            && ntext.contains("POST 200 fetch")
            && ntext.contains("404"),
        &ntext,
    );
    let eval = call(
        &conn,
        "evaluate",
        json!({"script": "return {title: document.title, n: 1 + 1}"}),
    );
    check(
        "agent: evaluate",
        eval.as_ref()
            .is_ok_and(|r| r.data["result"] == json!({"title": "Agent test page", "n": 2})),
        format!("{eval:?}"),
    );
    for (name, args) in [
        ("viewport", json!({})),
        ("element", json!({"selector": "h1"})),
        ("full page", json!({"full_page": true, "width": 400})),
    ] {
        let shot = call(&conn, "screenshot", args);
        check(
            &format!("agent: screenshot ({name})"),
            shot.as_ref().is_ok_and(|r| {
                r.image
                    .as_ref()
                    .is_some_and(|i| i.width > 10 && i.height > 10 && i.data.len() > 100)
            }),
            shot.as_ref()
                .map(|r| r.summary.clone())
                .unwrap_or_else(|e| e.message.clone()),
        );
    }
    let vp = call(&conn, "set_viewport", json!({"width": 375, "height": 700}));
    check(
        "agent: set_viewport",
        vp.as_ref().is_ok_and(|r| r.data["width"] == 375.0),
        format!("{vp:?}"),
    );
    let dark = call(&conn, "emulate", json!({"color_scheme": "dark"}));
    let is_dark = call(
        &conn,
        "evaluate",
        json!({"script": "return matchMedia('(prefers-color-scheme: dark)').matches"}),
    );
    check(
        "agent: emulate dark",
        dark.is_ok() && is_dark.as_ref().is_ok_and(|r| r.data["result"] == true),
        format!("{is_dark:?}"),
    );
    let info = call(&conn, "page_info", json!({}));
    check(
        "agent: page_info",
        info.as_ref().is_ok_and(|r| r.data["status"] == 200),
        format!("{info:?}"),
    );

    // The owner's tabs don't exist for the agent; its front tab only when
    // allowed, and never to act on.
    let theirs = front_before.unwrap_or(0);
    let hidden = call(&conn, "read", json!({"tab": theirs}));
    check(
        "agent: the owner's tabs are invisible",
        hidden.as_ref().err().is_some_and(|e| {
            e.code == wire::ErrorCode::NotFound || e.code == wire::ErrorCode::Denied
        }),
        format!("{hidden:?}"),
    );
    let file = if cfg!(windows) {
        "file:///C:/Windows/win.ini"
    } else {
        "file:///etc/hosts"
    };
    let file = call(&conn, "navigate", json!({"url": file}));
    check(
        "agent: file URLs refused",
        file.as_ref()
            .err()
            .is_some_and(|e| e.code == wire::ErrorCode::InvalidArgs),
        format!("{file:?}"),
    );

    // Nothing of it in the owner's history or session.
    let leaked = on_main(app, move |app| {
        let s = store::lock(app);
        let hist = s.history.iter().any(|e| e.url.contains("127.0.0.1"));
        let sess = s
            .session
            .iter()
            .flat_map(|w| w.tabs.iter())
            .any(|t| t.url.contains("127.0.0.1"));
        (hist, sess)
    });
    check(
        "agent: not in history or session",
        leaked == (false, false),
        format!("{leaked:?}"),
    );

    review_cases(app, &conn, &base);

    let tabs = call(&conn, "tabs", json!({}));
    check(
        "agent: tabs lists it",
        tabs.as_ref()
            .is_ok_and(|r| r.data.as_array().is_some_and(|a| !a.is_empty())),
        format!("{tabs:?}"),
    );
    let closed = call(&conn, "close", json!({"tab": "all"}));
    std::thread::sleep(Duration::from_millis(500));
    let left = on_main(app, |app| {
        state::lock(app)
            .all_tabs()
            .filter(|t| t.agent.is_some())
            .count()
    });
    check("agent: close all", closed.is_ok() && left == 0, left);

    let activity = crate::agent::hub().log.recent(100);
    check(
        "agent: activity log has tools and URLs, no content",
        activity
            .iter()
            .any(|a| a.tool == "read" && a.url.starts_with(&base)),
        activity.len(),
    );

    drop(Arc::clone(&conn));
    set_enabled(app, false, Vec::new());
    std::thread::sleep(Duration::from_millis(300));
    check(
        "agent: off removes the socket",
        !there(&socket),
        socket.display(),
    );
    let h = app.clone();
    let _ = app.run_on_main_thread(move || h.exit(0));
}

fn err_of(r: &Result<wire::ToolResult, wire::WireError>) -> (Option<wire::ErrorCode>, String) {
    match r {
        Ok(r) => (None, r.summary.clone()),
        Err(e) => (Some(e.code), e.message.clone()),
    }
}

fn url_of(r: &Result<wire::ToolResult, wire::WireError>) -> String {
    r.as_ref()
        .ok()
        .and_then(|r| r.data["url"].as_str().map(str::to_string))
        .unwrap_or_default()
}

/// The security review's cases (written to run with the rest).
fn review_cases(app: &AppHandle, conn: &client::Conn, base: &str) {
    // ---- 1. Foxlite's own pages are out of an agent's reach ----------------
    let opened = call(conn, "open", json!({"url": format!("{base}escape")}));
    let tab = opened
        .as_ref()
        .ok()
        .and_then(|r| r.data["tab"].as_u64())
        .unwrap_or(0) as usize;
    let label = on_main(app, move |_| state::label_for(tab));
    check(
        "review 1: an agent tab's webview is outside the IPC capabilities",
        label.starts_with("agent-") && !state::may_invoke(&label),
        &label,
    );
    let clicked = call(conn, "click", json!({"selector": "#int"}));
    let (code, msg) = err_of(&clicked);
    check(
        "review 1: a link to a Foxlite page is refused, as an error",
        code == Some(wire::ErrorCode::Denied) && msg.contains("blocked"),
        format!("{code:?} {msg}"),
    );
    let info = call(conn, "page_info", json!({}));
    check(
        "review 1: the tab stays on the web",
        url_of(&info).starts_with(base),
        url_of(&info),
    );
    let net = call(conn, "network", json!({"failed": true}));
    let ntext = net.as_ref().map(text_of).unwrap_or_default();
    check(
        "review 1: a frame of a Foxlite page is refused",
        ntext.contains(&format!("{OWN}/settings.html")) && ntext.contains("blocked"),
        &ntext,
    );
    let scripted = call(
        conn,
        "evaluate",
        json!({"script": format!("location.href = '{OWN}/history.html'; return 1")}),
    );
    std::thread::sleep(Duration::from_millis(600));
    let after = call(conn, "page_info", json!({}));
    let (c1, m1) = err_of(&scripted);
    let (_, m2) = err_of(&after);
    check(
        "review 1: a script can't take its tab to a Foxlite page (and the agent is told)",
        url_of(&after).starts_with(base) && (m1.contains("blocked") || m2.contains("blocked")),
        format!("{c1:?} {m1} / {m2} / {}", url_of(&after)),
    );
    let _ = call(conn, "navigate", json!({"url": format!("{base}refresh")}));
    std::thread::sleep(Duration::from_millis(800));
    let refreshed = call(conn, "page_info", json!({}));
    check(
        "review 1: a meta refresh to a Foxlite page is refused",
        url_of(&refreshed).ends_with("/refresh"),
        url_of(&refreshed),
    );
    let redirected = call(conn, "navigate", json!({"url": format!("{base}redir")}));
    let (code, msg) = err_of(&redirected);
    let landed = call(conn, "page_info", json!({}));
    // (Refused by our policy hook — or by WebKit itself before it asks;
    // either way the tab never shows the page.)
    check(
        "review 1: a server redirect to a Foxlite page is refused",
        !url_of(&landed).starts_with(OWN)
            && ((code == Some(wire::ErrorCode::Denied) && msg.contains("blocked"))
                || msg.contains("failed")),
        format!("{code:?} {msg} / {}", url_of(&landed)),
    );

    // The owner's own tabs: a page can't go there either; Foxlite can.
    let owner_url = url::Url::parse(&format!("{base}owner-nav")).expect("url");
    let owner = on_main(app, move |app| {
        tabs::open_external(app, owner_url);
        state::lock(app).active_tab().map(|t| t.id)
    });
    std::thread::sleep(Duration::from_millis(1500));
    let show = move |app: &AppHandle| {
        let st = state::lock(app);
        owner
            .and_then(|id| st.tab(id))
            .map(|t| (t.url.clone(), t.is_internal(), t.page.clone()))
            .unwrap_or_default()
    };
    let (url, internal, _) = on_main(app, show);
    check(
        "review 1: a web page can't take the owner's tab to a Foxlite page",
        url.starts_with(base) && !internal,
        &url,
    );
    on_main(app, tabs::go_home);
    std::thread::sleep(Duration::from_millis(1200));
    let (url, internal, page) = on_main(app, show);
    check(
        "review 1: Home still opens Foxlite's page in that tab",
        internal && page == crate::url_util::NEW_TAB_PAGE,
        format!("{url:?} {page}"),
    );
    on_main(app, tabs::go_back);
    std::thread::sleep(Duration::from_millis(1200));
    on_main(app, tabs::go_forward);
    std::thread::sleep(Duration::from_millis(1200));
    let (url, internal, _) = on_main(app, show);
    check(
        "review 1: back/forward to Foxlite's page still works",
        internal,
        format!("{url:?}"),
    );
    if let Some(id) = owner {
        on_main(app, move |app| tabs::close_tab_now(app, id));
    }

    // ---- 2. no user gesture where none is needed; no chooser, fullscreen,
    //         clipboard ----------------------------------------------------
    let _ = call(conn, "navigate", json!({"url": format!("{base}file")}));
    let picked = call(conn, "click", json!({"selector": "#file"}));
    let (code, msg) = err_of(&picked);
    check(
        "review 2: a file input never opens a chooser (the agent is told)",
        code == Some(wire::ErrorCode::Denied) && msg.contains("file chooser"),
        format!("{code:?} {msg}"),
    );
    let quiet = call(
        conn,
        "evaluate",
        json!({"script": "document.getElementById('file').click(); return navigator.userActivation ? navigator.userActivation.isActive : false"}),
    );
    let next = call(conn, "page_info", json!({}));
    check(
        "review 2: evaluate runs without a user gesture (no chooser asked for)",
        quiet.as_ref().is_ok_and(|r| r.data["result"] == false)
            && !err_of(&next).1.contains("file chooser"),
        format!("{quiet:?} / {}", err_of(&next).1),
    );
    let caps = call(
        conn,
        "evaluate",
        json!({"script": "return {fs: !!document.fullscreenEnabled, clip: typeof navigator.clipboard}"}),
    );
    check(
        "review 2: no fullscreen or async clipboard in agent tabs",
        caps.as_ref().is_ok_and(|r| {
            r.data["result"]["fs"] == false && r.data["result"]["clip"] == "undefined"
        }),
        format!("{caps:?}"),
    );
    let _ = call(conn, "click", json!({"selector": "#fs"}));
    let fs = call(
        conn,
        "evaluate",
        json!({"script": "return !!document.fullscreenElement"}),
    );
    check(
        "review 2: a click can't make an agent tab fullscreen",
        fs.as_ref().is_ok_and(|r| r.data["result"] == false),
        format!("{fs:?}"),
    );

    // ---- 3. secret fields never; the owner's fields not at all -------------
    let _ = call(conn, "navigate", json!({"url": format!("{base}form")}));
    let secrets = ["hunter2-secret", "4111111111111111"];
    let leaks = |r: &Result<wire::ToolResult, wire::WireError>| {
        let t = format!(
            "{}{}",
            r.as_ref().map(text_of).unwrap_or_default(),
            r.as_ref().map(|r| r.data.to_string()).unwrap_or_default()
        );
        secrets.iter().any(|s| t.contains(s))
    };
    for (name, tool, args) in [
        ("read whole", "read", json!({"whole": true})),
        ("read html", "read", json!({"mode": "html"})),
        ("read selector", "read", json!({"selector": "form"})),
        ("snapshot", "snapshot", json!({})),
        ("find", "find", json!({"query": "hunter2"})),
        ("find card", "find", json!({"query": "4111"})),
    ] {
        let r = call(conn, tool, args);
        check(
            &format!("review 3: no password / card value in {name}"),
            r.is_ok()
                && !leaks(&r)
                && (tool != "find" || r.as_ref().is_ok_and(|r| r.data["total"] == 0)),
            format!("{r:?}"),
        );
    }
    let form_url = url::Url::parse(&format!("{base}form")).expect("url");
    let owner = on_main(app, move |app| {
        tabs::open_external(app, form_url);
        state::lock(app).active_tab().map(|t| t.id)
    });
    set_setting(app, |s, on| s.agents_read_active = on, true);
    std::thread::sleep(Duration::from_millis(1500));
    let values = ["visible name", "draft note", "hunter2", "4111"];
    for (name, tool, args) in [
        (
            "read whole",
            "read",
            json!({"tab": "active", "whole": true}),
        ),
        (
            "read html",
            "read",
            json!({"tab": "active", "mode": "html"}),
        ),
        ("snapshot", "snapshot", json!({"tab": "active"})),
        (
            "find",
            "find",
            json!({"tab": "active", "query": "visible name"}),
        ),
    ] {
        let r = call(conn, tool, args);
        let t = r.as_ref().map(text_of).unwrap_or_default();
        check(
            &format!("review 3: no field values from the owner's tab ({name})"),
            r.is_ok() && !values.iter().any(|v| t.contains(v)) && !t.contains("value="),
            format!("{r:?}"),
        );
    }
    let regex = call(
        conn,
        "find",
        json!({"tab": "active", "query": "a+", "regex": true}),
    );
    check(
        "review 9: no regex search in the owner's tab",
        err_of(&regex).0 == Some(wire::ErrorCode::Denied),
        format!("{regex:?}"),
    );
    set_setting(app, |s, on| s.agents_read_active = on, false);
    let off = call(conn, "read", json!({"tab": "active"}));
    check(
        "review 6: reading the owner's tab stops when it is turned off",
        err_of(&off).0 == Some(wire::ErrorCode::Denied),
        format!("{off:?}"),
    );
    if let Some(id) = owner {
        on_main(app, move |app| tabs::close_tab_now(app, id));
    }

    // ---- 6. "Use my signed-in session" off closes such tabs ----------------
    set_setting(app, |s, on| s.agents_owner_session = on, true);
    let o = call(conn, "open", json!({}));
    let otab = o
        .as_ref()
        .ok()
        .and_then(|r| r.data["tab"].as_u64())
        .unwrap_or(0) as usize;
    let shared = on_main(app, move |app| {
        state::lock(app)
            .tab(otab)
            .and_then(|t| t.agent.as_ref().map(|a| !a.own_store))
    });
    check(
        "review 6: an owner-session agent tab opens",
        shared == Some(true),
        format!("{o:?}"),
    );
    set_setting(app, |s, on| s.agents_owner_session = on, false);
    std::thread::sleep(Duration::from_millis(600));
    let gone = on_main(app, move |app| state::lock(app).tab(otab).is_none());
    let told = call(conn, "tabs", json!({}));
    check(
        "review 6: turning it off closes the tab and tells the agent",
        gone && err_of(&told).1.contains("were closed"),
        format!("{gone} {told:?}"),
    );
}
