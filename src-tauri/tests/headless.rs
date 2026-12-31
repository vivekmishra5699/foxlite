//! `foxlite headless`: the built executable starts a real Foxlite without a
//! window, against a small web server of this test. Every test has a temporary
//! folder of its own (`TEMP`), which has to be empty again afterwards.
//!
//! Windows only: on a Mac it needs a login session with a screen, and there
//! `FOXLITE_DATA_DIR` doesn't keep it from the owner's data.
#![cfg(windows)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Value};

const PAGE: &str = "<!doctype html><html><head><title>Test page</title><style>\
body{margin:0;background:rgb(250,250,250)}main{height:3000px}\
@media (prefers-color-scheme:dark){body{background:rgb(10,20,30)}}</style></head>\
<body><main><h1>Hello</h1><p>Some text that is here from the start.</p><p id=late></p></main>\
<script>setTimeout(() => { late.innerHTML = '<b class=ready>Ünd später 🦊</b>' }, 400)</script>\
</body></html>";

/// A web server on this computer. Returns its address.
fn site() -> String {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", server.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let first = lines.next().and_then(Result::ok).unwrap_or_default();
                while lines
                    .next()
                    .and_then(Result::ok)
                    .is_some_and(|l| !l.is_empty())
                {}
                let (status, body) = match first.split(' ').nth(1) {
                    Some("/") => ("200 OK", PAGE),
                    Some("/asks") => (
                        "200 OK",
                        "<title>Asks</title><p>x<script>alert(1); document.title = confirm(2)</script>",
                    ),
                    Some("/slow") => {
                        std::thread::sleep(Duration::from_secs(20));
                        return;
                    }
                    _ => ("404 Not Found", "<title>Gone</title><h1>Not here</h1>"),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    at
}

/// A temporary folder of a test's own.
struct Temp(PathBuf);

impl Temp {
    /// (Short: a socket's path is limited to 107 characters.)
    fn new(tag: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("fxh-{tag}{}", std::process::id()));
        std::fs::create_dir_all(dir.join("t")).unwrap();
        Temp(dir)
    }

    fn file(&self, name: &str) -> String {
        self.0.join(name).display().to_string()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_foxlite"));
        c.env("TEMP", self.0.join("t"))
            .env("TMP", self.0.join("t"))
            // (The owner's folder. There is none, and none may be made: `empty`.)
            .env("FOXLITE_DATA_DIR", self.0.join("data"))
            .arg("headless")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// The sessions' folders that are there.
    fn sessions(&self) -> Vec<String> {
        std::fs::read_dir(self.0.join("t"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("foxlite-headless-"))
            .collect()
    }

    fn until(&self, what: &str, patience: u64, done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(
                start.elapsed() < Duration::from_secs(patience),
                "{what}: {:?}",
                self.sessions()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Nothing is left behind, and nothing was written where the owner's
    /// Foxlite has its things.
    fn empty(&self) {
        self.until("something was left", 60, || self.sessions().is_empty());
        let owners = self.0.join("data");
        let made: Vec<_> = std::fs::read_dir(&owners)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        assert!(!owners.exists(), "in the owner's folder: {made:?}");
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Its stdout, when all went well.
fn good(out: Output) -> String {
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{stdout}\n{stderr}");
    stdout
}

/// Width and height of a PNG.
fn png_size(bytes: &[u8]) -> (u32, u32) {
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    let n = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
    (n(16), n(20))
}

#[test]
fn one_page_gives_all_that_was_asked_for() {
    let (temp, site) = (Temp::new("a"), site());
    let (png, pdf) = (temp.file("page.png"), temp.file("page.pdf"));
    let script = "({dpr: Math.round(devicePixelRatio * 100) / 100, w: innerWidth, h: innerHeight, \
                   dark: matchMedia('(prefers-color-scheme: dark)').matches})";
    let out = temp.run(&[
        &site,
        "--json",
        "--size",
        "640x480",
        "--scale",
        "2",
        "--dark",
        "--wait-for",
        ".ready",
        "--text",
        "--html",
        "--markdown",
        "--eval",
        script,
        "--screenshot",
        &png,
        "--full-page",
        "--pdf",
        &pdf,
    ]);
    let all: Value = serde_json::from_str(&good(out)).unwrap();
    assert_eq!(all["title"], "Test page");
    assert_eq!(all["status"], 200);
    assert_eq!(
        all["eval"],
        json!({"dpr": 2, "w": 640, "h": 480, "dark": true})
    );
    for key in ["text", "markdown", "html"] {
        let got = all[key].as_str().unwrap();
        assert!(got.contains("Ünd später 🦊"), "{key}: {got}");
    }
    assert!(all["markdown"].as_str().unwrap().contains("# Hello"));
    let html = all["html"].as_str().unwrap();
    assert!(html.starts_with("<!DOCTYPE html>") && html.ends_with("</html>"));

    let picture = std::fs::read(&png).unwrap();
    let (w, h) = png_size(&picture);
    assert!(w == 1280 && h >= 6000, "{w}×{h}");
    assert_eq!(all["screenshot"]["width"], w);
    assert!(std::fs::read(&pdf).unwrap().starts_with(b"%PDF"));
    temp.empty();
}

#[test]
fn it_says_when_a_page_did_not_work() {
    let (temp, site) = (Temp::new("b"), site());
    // Nobody is there.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let out = temp.run(&[&format!("http://127.0.0.1:{port}/")]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(out.stdout.is_empty() && text(&out.stderr).contains("didn't load"));
    // A page that isn't there is a page as well.
    let out = temp.run(&[&format!("{site}/no")]);
    assert!(text(&out.stderr).contains("HTTP 404"));
    assert!(good(out).contains("Not here"));
    // It never comes; nor does an answer.
    let out = temp.run(&[&site, "--wait-for", ".never", "--timeout", "2"]);
    assert_eq!(out.status.code(), Some(4), "{}", text(&out.stderr));
    let out = temp.run(&[&format!("{site}/slow"), "--timeout", "2"]);
    assert_eq!(out.status.code(), Some(4), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("no answer"));
    // Its dialogs don't stop it.
    let out = temp.run(&[&format!("{site}/asks"), "--eval", "document.title"]);
    assert_eq!(good(out).trim(), "false");
    temp.empty();
}

#[test]
fn a_shell_session_lasts_until_it_is_stopped() {
    let (temp, site) = (Temp::new("c"), site());
    let ctl = |args: &[&str]| good(temp.run(&[&["ctl"], args].concat()));
    ctl(&["open", &site]);
    assert_eq!(temp.sessions(), ["foxlite-headless-shell"]);
    // The next command finds the page as the last one left it.
    ctl(&["evaluate", "document.title = 'Changed'"]);
    assert!(ctl(&["tabs"]).contains("Changed"));
    assert!(ctl(&["read"]).contains("Hello"));
    let stopped = temp.run(&["stop"]);
    assert!(text(&stopped.stderr).contains("stopped"));
    good(stopped);
    temp.empty();
    let again = temp.run(&["stop"]);
    assert!(text(&again.stderr).contains("nothing to stop"));
    good(again);
}

#[test]
fn an_agent_has_one_of_its_own() {
    let (temp, site) = (Temp::new("d"), site());
    let mut child = temp
        .command(&["mcp"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut answers = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut ask = |id: u64, method: &str, params: Value| -> Value {
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(stdin, "{line}").unwrap();
        loop {
            let line = answers.next().expect("it ended").unwrap();
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == id {
                return v["result"].clone();
            }
        }
    };
    let hello = ask(
        1,
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {},
               "clientInfo": {"name": "test", "version": "1"}}),
    );
    assert!(hello["instructions"]
        .as_str()
        .unwrap()
        .contains("without a window"));
    let read = ask(
        2,
        "tools/call",
        json!({"name": "read", "arguments": {"url": site}}),
    );
    assert!(read["content"].to_string().contains("Hello"), "{read}");
    let pdf = ask(
        3,
        "tools/call",
        json!({"name": "pdf", "arguments": {"paper": "letter"}}),
    );
    let blob = pdf["content"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|c| c["resource"]["blob"].as_str())
        .unwrap_or_else(|| panic!("{pdf}"));
    let blob = base64::engine::general_purpose::STANDARD
        .decode(blob)
        .unwrap();
    assert!(blob.starts_with(b"%PDF"));
    // It goes with the agent.
    drop(stdin);
    assert!(child.wait().unwrap().success());
    temp.empty();
}

#[test]
fn it_goes_when_whoever_started_it_is_killed() {
    let (temp, site) = (Temp::new("e"), site());
    let mut child = temp.command(&[&format!("{site}/slow")]).spawn().unwrap();
    temp.until("it didn't start", 30, || !temp.sessions().is_empty());
    // (While the page loads.)
    std::thread::sleep(Duration::from_secs(3));
    child.kill().unwrap();
    child.wait().unwrap();
    temp.empty();
}

#[test]
fn slips_and_help_start_nothing() {
    let temp = Temp::new("f");
    let out = temp.run(&["ftp://example.com/"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(good(temp.run(&["help"])).contains("--screenshot"));
    // A headless Foxlite with a slip in its command line isn't the owner's.
    let mut child = Command::new(env!("CARGO_BIN_EXE_foxlite"))
        .env("TEMP", temp.0.join("t"))
        .env("TMP", temp.0.join("t"))
        .env("FOXLITE_DATA_DIR", temp.0.join("data"))
        .args(["--headless=../x", "--for=page"])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut said)
        .unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(2), "{said}");
    assert!(temp.sessions().is_empty());
}
