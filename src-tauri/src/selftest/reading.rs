//! `FOXLITE_SELFTEST=reading` (debug builds): finding a page again by what
//! it said (`pages_read`), on pages this test serves itself. Logs
//! `CHECK <name>: OK|FAIL (…)`. Run with a scratch HOME (`HOME=<s>
//! CFFIXED_USER_HOME=<s>`); it quits by itself.
//!
//! What it covers: a page that was in front for a while is found by a few of
//! its words, and opens scrolled to them; one with a password field and one
//! in a private tab aren't kept; a removed page is gone.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicU16, Ordering};

use tauri::{AppHandle, Manager, Url};

use super::{check, fw, Step};
use crate::{pages_read, profiles, tabs};

static PORT: AtomicU16 = AtomicU16::new(0);

fn at(path: &str) -> Url {
    let port = PORT.load(Ordering::SeqCst);
    format!("http://127.0.0.1:{port}/{path}").parse().unwrap()
}

/// A long page that says `words` at its very end.
fn page(title: &str, extra: &str, words: &str) -> String {
    let line = "The weather stayed as it was, and there was little to write down. ";
    let many = format!("<p>{}</p>", line.repeat(6)).repeat(60);
    format!(
        "<!doctype html><title>{title}</title><h1>{title}</h1>{extra}{many}<p id=last>{words}</p>"
    )
}

fn serve() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("address").port();
    PORT.store(port, Ordering::SeqCst);
    std::thread::spawn(move || {
        for mut conn in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                let n = conn.read(&mut buf).unwrap_or(0);
                let asked = String::from_utf8_lossy(&buf[..n]).into_owned();
                let body = match asked.split_whitespace().nth(1).unwrap_or("/") {
                    "/logbook" => page(
                        "Logbook",
                        "",
                        "On the last morning the lighthouse keeper counted forty-seven gannets.",
                    ),
                    "/form" => page(
                        "Members",
                        "<form><input type=password></form>",
                        "A purple walrus recited poetry.",
                    ),
                    "/quiet" => page("Quiet", "", "The clockwork heron stood in the reeds."),
                    _ => String::new(),
                };
                let _ = write!(
                    conn,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
}

fn found(app: &AppHandle, words: &str) -> Vec<(String, String)> {
    pages_read::find_now(app, profiles::DEFAULT, words)
}

pub const STEPS: &[Step] = &[
    Step {
        at_ms: 2500,
        name: "read a page",
        run: |app| {
            serve();
            tabs::open_external(app, at("logbook"));
        },
    },
    Step {
        at_ms: 12_000,
        name: "find it by its last sentence, and open it there",
        run: |app| {
            let hits = found(app, "keeper gannet");
            check(
                "a page is found by what it said",
                hits.len() == 1 && hits[0].0 == at("logbook").as_str(),
                format!("{hits:?}"),
            );
            let none = found(app, "submarine");
            check(
                "words nobody read find nothing",
                none.is_empty(),
                format!("{none:?}"),
            );
            let latest = pages_read::latest(app, profiles::DEFAULT);
            check(
                "it is the page read last",
                latest.first().is_some_and(|e| e.title == "Logbook"),
                latest.len(),
            );
            if let Some((_, open)) = hits.first() {
                tabs::open_external(app, open.parse().unwrap());
            }
        },
    },
    Step {
        at_ms: 15_500,
        name: "the sentence is on screen; read a page with a password field",
        run: |app| {
            let label = fw(app).active_tab().map(|t| t.label()).unwrap_or_default();
            if let Some(v) = app.get_webview(&label) {
                let _ = v.eval_with_callback(
                    "(()=>{const r=document.getElementById('last').getBoundingClientRect();\
                     return scrollY>500&&r.top>=0&&r.bottom<=innerHeight})()",
                    |r| check("it opens where the words are", r == "true", &r),
                );
            }
            tabs::open_external(app, at("form"));
        },
    },
    Step {
        at_ms: 24_500,
        name: "it wasn't kept; read one in a private tab",
        run: |app| {
            let hits = found(app, "purple walrus");
            check(
                "a page with a password field isn't kept",
                hits.is_empty(),
                format!("{hits:?}"),
            );
            tabs::open_external_as(app, at("quiet"), true);
        },
    },
    Step {
        at_ms: 33_500,
        name: "it wasn't kept either; remove the first page",
        run: |app| {
            let private = fw(app).active_tab().map(|t| (t.incognito, t.url.clone()));
            check(
                "the private tab showed its page",
                private == Some((true, at("quiet").to_string())),
                format!("{private:?}"),
            );
            let hits = found(app, "clockwork heron");
            check(
                "a private tab's page isn't kept",
                hits.is_empty(),
                format!("{hits:?}"),
            );
            pages_read::forget_page(app, profiles::DEFAULT, at("logbook").as_str());
        },
    },
    Step {
        at_ms: 35_000,
        name: "it is gone",
        run: |app| {
            let hits = found(app, "keeper gannet");
            check(
                "a removed page is gone",
                hits.is_empty(),
                format!("{hits:?}"),
            );
            app.exit(0);
        },
    },
];
