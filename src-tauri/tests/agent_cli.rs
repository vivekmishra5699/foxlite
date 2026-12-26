//! `foxlite mcp` and `foxlite ctl` — the built executable — against a mock
//! control socket run by this test. They never start Foxlite here
//! (`FOXLITE_AGENT_NO_LAUNCH=1`), never reach a real one (the socket is
//! overridden with `FOXLITE_AGENT_SOCKET`), and never initialise the GUI or
//! WebKit: `run()` dispatches these subcommands before anything else.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

// (The standard library has no such sockets on Windows.)
#[allow(dead_code, unused_imports)]
#[path = "../src/agent/sock.rs"]
mod sock;
use sock::{Listener, Stream};

const EXE: &str = env!("CARGO_BIN_EXE_foxlite");

/// A short scratch folder (Unix socket paths are limited to 103 bytes, 107
/// on Windows).
fn scratch(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    let base = if cfg!(windows) {
        std::env::temp_dir()
    } else {
        PathBuf::from("/tmp")
    };
    let d = base.join(format!("fxt-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// What the mock saw.
#[derive(Default)]
struct Seen {
    hellos: Vec<Value>,
    calls: Vec<(String, Value)>,
    cancels: Vec<u64>,
}

/// A mock Foxlite: answers hello, then calls from a script.
fn mock(sock: &Path) -> Arc<Mutex<Seen>> {
    let listener = Listener::bind(sock).unwrap();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let s2 = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let seen = s2.clone();
            std::thread::spawn(move || {
                let w = Arc::new(Mutex::new(stream.try_clone().unwrap()));
                let reply = |w: &Arc<Mutex<Stream>>, v: Value| {
                    let mut w = w.lock().unwrap();
                    let _ = writeln!(w, "{v}");
                    let _ = w.flush();
                };
                for line in BufReader::new(stream).lines() {
                    let Ok(line) = line else { break };
                    let req: Value = serde_json::from_str(&line).unwrap();
                    let id = req["id"].as_u64().unwrap_or(0);
                    match req["op"].as_str().unwrap() {
                        "hello" => {
                            seen.lock().unwrap().hellos.push(req.clone());
                            reply(
                                &w,
                                json!({"id": id, "result": {"server": "Foxlite", "client": {"name": "test"}}}),
                            );
                        }
                        "cancel" => seen.lock().unwrap().cancels.push(id),
                        "call" => {
                            let tool = req["tool"].as_str().unwrap().to_string();
                            seen.lock()
                                .unwrap()
                                .calls
                                .push((tool.clone(), req["args"].clone()));
                            let answer = match tool.as_str() {
                                "read" => json!({"id": id, "result": {
                                    "summary": "Tab 3 · markdown (main content) · characters 0–20 of 20",
                                    "page": {"source": "https://example.com/", "text": "# Example\n\nHello there."},
                                    "data": {"tab": 3}
                                }}),
                                "tabs" => json!({"id": id, "result": {
                                    "summary": "1 tab", "data": [{"tab": 3, "url": "https://example.com/"}]
                                }}),
                                "screenshot" => json!({"id": id, "result": {
                                    "summary": "Tab 3 · viewport · PNG 2×1",
                                    "image": {"mime": "image/png", "data": "iVBORw0KGgo=", "width": 2, "height": 1}
                                }}),
                                "wait" => {
                                    // Slow (its own thread): lets the client cancel it.
                                    let w = w.clone();
                                    std::thread::spawn(move || {
                                        std::thread::sleep(Duration::from_millis(1500));
                                        reply(
                                            &w,
                                            json!({"id": id, "result": {"summary": "waited"}}),
                                        );
                                    });
                                    continue;
                                }
                                _ => {
                                    json!({"id": id, "error": {"code": "not_found", "message": "no tab 9 (see tabs)"}})
                                }
                            };
                            reply(&w, answer);
                        }
                        _ => reply(
                            &w,
                            json!({"id": id, "error": {"code": "bad_request", "message": "?"}}),
                        ),
                    }
                }
            });
        }
    });
    seen
}

fn command(dir: &Path, sock: &Path) -> Command {
    let mut c = Command::new(EXE);
    c.env("FOXLITE_AGENT_SOCKET", sock)
        .env("FOXLITE_AGENT_NO_LAUNCH", "1")
        .env("HOME", dir)
        .env("CFFIXED_USER_HOME", dir)
        .env("FOXLITE_DATA_DIR", dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    c
}

fn ctl(dir: &Path, sock: &Path, args: &[&str]) -> (i32, String, String) {
    let out = command(dir, sock).arg("ctl").args(args).output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn mcp_server_forwards_tool_calls() {
    let dir = scratch("mcp");
    let sock = dir.join("s.sock");
    let seen = mock(&sock);
    let mut child = command(&dir, &sock).arg("mcp").spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let send = |stdin: &mut std::process::ChildStdin, v: Value| {
        writeln!(stdin, "{v}").unwrap();
        stdin.flush().unwrap();
    };
    let mut lines = BufReader::new(stdout).lines();
    let mut next = || -> Value { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };
    send(
        &mut stdin,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"claude-code","version":"9"}}}),
    );
    let init = next();
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(init["result"]["serverInfo"]["name"], "foxlite");
    send(
        &mut stdin,
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    );
    send(
        &mut stdin,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
    );
    let list = next();
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for want in [
        "open",
        "read",
        "search",
        "screenshot",
        "snapshot",
        "click",
        "evaluate",
        "console",
        "network",
    ] {
        assert!(names.contains(&want), "{want} missing from {names:?}");
    }
    send(
        &mut stdin,
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"read","arguments":{"url":"https://example.com/"}}}),
    );
    let read = next();
    let text = read["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("Tab 3 ·"), "{text}");
    assert!(
        text.contains("<<<PAGE CONTENT ") && text.contains("# Example\n\nHello there."),
        "{text}"
    );
    send(
        &mut stdin,
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"screenshot","arguments":{}}}),
    );
    let shot = next();
    assert_eq!(shot["result"]["content"][1]["type"], "image");
    send(
        &mut stdin,
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"close","arguments":{"tab":9}}}),
    );
    let failed = next();
    assert_eq!(failed["result"]["isError"], true);
    // A slow call, cancelled: the app hears about it; no answer comes.
    send(
        &mut stdin,
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"wait","arguments":{"text":"x"}}}),
    );
    std::thread::sleep(Duration::from_millis(300));
    send(
        &mut stdin,
        json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":6}}),
    );
    send(&mut stdin, json!({"jsonrpc":"2.0","id":7,"method":"ping"}));
    let ping = next();
    assert_eq!(ping["id"], 7, "the cancelled call must not answer: {ping}");
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
    let seen = seen.lock().unwrap();
    assert_eq!(seen.hellos.len(), 1, "one connection for the session");
    assert_eq!(seen.hellos[0]["role"], "mcp");
    assert_eq!(seen.hellos[0]["client_info"]["name"], "claude-code");
    assert_eq!(
        seen.calls[0],
        ("read".to_string(), json!({"url": "https://example.com/"}))
    );
    assert_eq!(seen.cancels.len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ctl_prints_for_shells_and_exits_with_codes() {
    let dir = scratch("ctl");
    let sock = dir.join("s.sock");
    let seen = mock(&sock);
    let (code, out, err) = ctl(
        &dir,
        &sock,
        &["read", "https://example.com/", "--max-chars", "5000"],
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "# Example\n\nHello there.\n");
    assert!(err.contains("Tab 3"), "{err}");
    let (code, out, _) = ctl(&dir, &sock, &["--json", "tabs"]);
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["data"][0]["tab"], 3);
    let png = dir.join("shot.png");
    let (code, out, _) = ctl(&dir, &sock, &["screenshot", "-o", png.to_str().unwrap()]);
    assert_eq!(code, 0);
    assert!(out.contains("(2×1)"), "{out}");
    assert_eq!(&std::fs::read(&png).unwrap()[..4], b"\x89PNG");
    let (code, _, err) = ctl(&dir, &sock, &["close", "9"]);
    assert_eq!(code, 1, "a failed tool exits 1");
    assert!(err.contains("no tab 9"), "{err}");
    let (code, _, err) = ctl(&dir, &sock, &["frobnicate"]);
    assert_eq!(code, 2, "usage errors exit 2: {err}");
    let (code, out, _) = ctl(&dir, &sock, &["help", "read"]);
    assert_eq!(code, 0);
    assert!(out.contains("--max-chars"), "{out}");
    let seen = seen.lock().unwrap();
    assert!(seen.hellos.iter().all(|h| h["role"] == "ctl"));
    assert_eq!(
        seen.calls[0].1,
        json!({"url": "https://example.com/", "max_chars": 5000})
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn without_foxlite_the_clients_say_so_and_start_nothing() {
    let dir = scratch("none");
    // A mock runs, but the clients are pointed at a socket nobody serves.
    let live = dir.join("s.sock");
    let _seen = mock(&live);
    let none = dir.join("none.sock");
    let (code, _, err) = ctl(&dir, &none, &["tabs"]);
    assert_eq!(code, 3, "unreachable exits 3: {err}");
    assert!(err.contains("Foxlite"), "{err}");
    // The MCP server still answers the protocol (tools/list needs no app),
    // and reports the problem as a tool error.
    let mut child = command(&dir, &none).arg("mcp").spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, "{}", json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}})).unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"tabs"}})
    )
    .unwrap();
    drop(stdin);
    let mut out = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .unwrap();
    assert!(child.wait().unwrap().success());
    let msgs: Vec<Value> = out
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(msgs.len(), 3, "{out}");
    assert!(msgs[1]["result"]["tools"].as_array().unwrap().len() > 20);
    assert_eq!(msgs[2]["result"]["isError"], true);
    let _ = std::fs::remove_dir_all(&dir);
}
