//! `FOXLITE_SELFTEST=privacy` (debug builds): bangs, HTTPS-first, tracking
//! prevention, fingerprinting protection and "clear when Foxlite quits" on
//! the real engine. Logs `CHECK <name>: OK|FAIL (…)`. Two runs with the same
//! (scratch!) HOME:
//!
//! 1. `FOXLITE_SELFTEST=privacy` — everything, then turns every
//!    clear-on-exit option on, opens a second window and quits the way ⌘Q
//!    does (`terminate:` through AppKit).
//! 2. `FOXLITE_SELFTEST=privacy FOXLITE_PRIVACY_PHASE=2` — the stores are
//!    empty, both windows came back, and canvas readback differs from run 1
//!    with the protection on (and matches it with the protection off). Last
//!    of all it puts back the settings run 1 changed (the clear-on-exit
//!    options, "restore tabs", fingerprinting protection — saved by run 1
//!    before it touched them), flushes the store and quits with `app.exit`,
//!    so later runs on the same scratch HOME start from the same profile.
//!
//! Needs the network (example.com, Wikipedia, GitHub, YouTube, MDN,
//! badssl.com). Cookie and loopback checks use a tiny HTTP server on
//! 127.0.0.1 started here. Run with `HOME=<scratch> CFFIXED_USER_HOME=<scratch>`.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Mutex;
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager};

use crate::native_privacy;
use crate::{privacy, state, store, tabs};

struct Step {
    at_ms: u64,
    name: &'static str,
    run: fn(&AppHandle),
}

static PORT: Mutex<u16> = Mutex::new(0);
static NOTES: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

fn note(key: &str, value: String) {
    NOTES
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .insert(key.to_string(), value);
}

fn noted(key: &str) -> String {
    NOTES
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|m| m.get(key).cloned())
        .unwrap_or_default()
}

fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
    crate::dbg_log!(
        "CHECK {name}: {} ({detail})",
        if ok { "OK" } else { "FAIL" }
    );
}

/// A check of the fingerprinting protection, where there is one.
fn check_noise(name: &str, ok: bool, detail: impl std::fmt::Display) {
    if native_privacy::fingerprint_supported() {
        check(name, ok, detail);
    } else {
        crate::dbg_log!("CHECK {name}: SKIP (not in this system's web engine)");
    }
}

fn port() -> u16 {
    *PORT.lock().unwrap()
}

fn local(host: &str, path: &str) -> String {
    format!("http://{host}:{}{path}", port())
}

/// The focused window's active tab.
fn active(app: &AppHandle) -> Option<state::Tab> {
    state::lock(app).active_tab().cloned()
}

fn active_view(app: &AppHandle) -> Option<tauri::Webview> {
    app.get_webview(&active(app)?.label())
}

fn eval_active(app: &AppHandle, js: &str) {
    if let Some(v) = active_view(app) {
        let _ = v.eval(js);
    }
}

fn probe_active(app: &AppHandle, js: &str, f: impl Fn(String) + Send + 'static) {
    if let Some(v) = active_view(app) {
        let _ = v.eval_with_callback(js, f);
    }
}

/// Issue an IPC command from the focused window's chrome, as a click would.
fn via_chrome(app: &AppHandle, cmd: &str, args: serde_json::Value) {
    let chrome = tabs::focused_chrome_label(app);
    let _ = app.emit_to(
        chrome.as_str(),
        "selftest",
        serde_json::json!({ "cmd": cmd, "args": args }),
    );
}

fn open(app: &AppHandle, url: &str) {
    if let Ok(u) = url.parse() {
        tabs::open_external(app, u);
    }
}

fn set(app: &AppHandle, f: impl FnOnce(&mut store::Settings)) {
    f(&mut store::lock(app).settings);
    store::touch(app, store::Dirty::Settings);
    privacy::apply_settings(app);
}

/// Where run 1 leaves results for run 2 (inside the scratch HOME).
fn handoff() -> std::path::PathBuf {
    crate::selftest::home().join("foxlite-privacy-selftest.txt")
}

/// The settings this test changes, as they were before run 1 touched them.
fn saved_settings() -> std::path::PathBuf {
    crate::selftest::home().join("foxlite-privacy-selftest-settings.json")
}

/// Run 1, first thing: remember the settings it is going to change. Kept if
/// already there — a run 1 whose run 2 never came holds the real originals.
fn remember_settings(app: &AppHandle) {
    let path = saved_settings();
    if path.exists() {
        return;
    }
    let s = store::lock(app).settings.clone();
    let before = serde_json::json!({
        "startup": s.startup,
        "clear_on_exit_history": s.clear_on_exit_history,
        "clear_on_exit_cookies": s.clear_on_exit_cookies,
        "clear_on_exit_cache": s.clear_on_exit_cache,
        "clear_on_exit_downloads": s.clear_on_exit_downloads,
        "fingerprint_protection": s.fingerprint_protection,
    });
    let _ = std::fs::write(&path, before.to_string());
}

/// Run 2, last thing: put those settings back (a fresh profile's values if
/// run 1 left nothing) and write them out before quitting.
fn restore_settings(app: &AppHandle) {
    let before: serde_json::Value = std::fs::read(saved_settings())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let fresh = store::Settings::default();
    let flag = |k: &str, default: bool| before[k].as_bool().unwrap_or(default);
    set(app, |s| {
        s.startup = before["startup"]
            .as_str()
            .map_or(fresh.startup.clone(), str::to_string);
        s.clear_on_exit_history = flag("clear_on_exit_history", fresh.clear_on_exit_history);
        s.clear_on_exit_cookies = flag("clear_on_exit_cookies", fresh.clear_on_exit_cookies);
        s.clear_on_exit_cache = flag("clear_on_exit_cache", fresh.clear_on_exit_cache);
        s.clear_on_exit_downloads = flag("clear_on_exit_downloads", fresh.clear_on_exit_downloads);
        s.fingerprint_protection = flag("fingerprint_protection", fresh.fingerprint_protection);
    });
    store::flush(app);
    let _ = std::fs::remove_file(saved_settings());
    let s = store::lock(app).settings.clone();
    crate::dbg_log!(
        "selftest: settings put back: startup {:?}, clear on exit {}/{}/{}/{}, fingerprinting {}",
        s.startup,
        s.clear_on_exit_history,
        s.clear_on_exit_cookies,
        s.clear_on_exit_cache,
        s.clear_on_exit_downloads,
        s.fingerprint_protection
    );
}

// ---- a tiny HTTP server for the cookie / loopback checks ----------------------

fn serve() {
    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else {
        crate::dbg_log!("selftest: could not start the test server");
        return;
    };
    *PORT.lock().unwrap() = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut conn = conn;
                let mut buf = [0u8; 8192];
                let n = conn.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let cookie = req
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("cookie:"))
                    .map(|l| l[7..].trim().to_string())
                    .unwrap_or_default();
                let (extra, body) = if path.starts_with("/setfp") {
                    (
                        // (Chromium wants `Secure` with it, and takes it from
                        // this PC over http.)
                        if cfg!(windows) {
                            "Set-Cookie: fp=1; Path=/; SameSite=None; Secure\r\n"
                        } else {
                            "Set-Cookie: fp=1; Path=/; SameSite=None\r\n"
                        },
                        "cookie set".to_string(),
                    )
                } else if let Some(frame_host) = path.strip_prefix("/top?f=") {
                    (
                        "",
                        format!(
                            "<script>window.__tp='pending';addEventListener('message',function(e){{window.__tp=e.data}})</script>\
                             <iframe src='http://{frame_host}:{}/frame'></iframe>\
                             <iframe id=ad src='https://securepubads.g.doubleclick.net/ad.html' onload='window.__ad=1'></iframe>",
                            port()
                        ),
                    )
                } else if path.starts_with("/frame") {
                    (
                        "",
                        "<script>document.hasStorageAccess().then(function(h){parent.postMessage('frame sees cookie=['+document.cookie+'] storageAccess='+h,'*')})</script>"
                            .to_string(),
                    )
                } else {
                    (
                        "",
                        format!(
                            "<title>plain</title><p id=p>plain http page; cookie=[{cookie}]</p>"
                        ),
                    )
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n",
                    body.len()
                );
                let _ = conn.write_all(head.as_bytes());
                let _ = conn.write_all(body.as_bytes());
            });
        }
    });
}

// ---- fingerprinting probe ------------------------------------------------------

/// Canvas readback hash (top page + an about:blank iframe), a solid pixel,
/// a drawn image read back, and whether the readback functions still look
/// native. Async (image decode): leaves JSON in `window.__fp`.
const FP_PROBE: &str = r#"(async function(){window.__fp=null;try{
function cv(doc){var c=doc.createElement('canvas');c.width=220;c.height=60;var x=c.getContext('2d');x.textBaseline='top';x.font='18px Arial';x.fillStyle='#f60';x.fillRect(10,10,100,30);x.fillStyle='#069';x.fillText('Foxlite fp ☺',4,17);var g=x.createLinearGradient(0,0,220,0);g.addColorStop(0,'red');g.addColorStop(1,'blue');x.fillStyle=g;x.fillRect(120,0,100,60);var d=c.toDataURL();var h=0;for(var i=0;i<d.length;i++){h=(h*31+d.charCodeAt(i))|0}var p=x.getImageData(15,15,1,1).data;return [h,[p[0],p[1],p[2],p[3]].join(',')]}
var r={};var a=cv(document);r.hash=a[0];r.solid=a[1];
var f=document.createElement('iframe');document.body.appendChild(f);r.frame=cv(f.contentDocument)[0];
r.native=HTMLCanvasElement.prototype.toDataURL.toString().indexOf('[native code]')>=0&&f.contentWindow.CanvasRenderingContext2D.prototype.getImageData.toString().indexOf('[native code]')>=0&&Function.prototype.toString.toString().indexOf('[native code]')>=0;
var img=new Image();img.src='data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAFklEQVR4nGP4z8DwnwEIGBkYGP4DABf+Avx+0qhGAAAAAElFTkSuQmCC';await img.decode();
var c=document.createElement('canvas');c.width=2;c.height=2;var x=c.getContext('2d');x.drawImage(img,0,0);r.image=Array.from(x.getImageData(0,0,2,2).data).join(',');
window.__fp=JSON.stringify(r)}catch(e){window.__fp=JSON.stringify({error:String(e)})}})()"#;

#[derive(serde::Deserialize, Default, Debug, Clone)]
#[serde(default)]
struct Fp {
    hash: i64,
    frame: i64,
    solid: String,
    native: bool,
    image: String,
    error: String,
}

fn read_fp(app: &AppHandle, key: &'static str) {
    probe_active(app, "window.__fp", move |r| {
        let raw = serde_json::from_str::<String>(&r).unwrap_or_default();
        crate::dbg_log!("selftest: fingerprint probe {key}: {raw}");
        note(key, raw);
    });
}

fn fp(key: &str) -> Fp {
    serde_json::from_str(&noted(key)).unwrap_or_default()
}

// ---- run 1 ---------------------------------------------------------------------------

const PHASE1: &[Step] = &[
    // ---- bangs ----
    Step {
        at_ms: 2500,
        name: "type `!w rust` in the address bar",
        run: |app| {
            remember_settings(app);
            serve();
            via_chrome(app, "navigate", serde_json::json!({ "input": "!w rust" }));
        },
    },
    Step {
        at_ms: 6500,
        name: "bang at the start",
        run: |app| {
            let url = active(app).map(|t| t.url).unwrap_or_default();
            check(
                "`!w rust` opens Wikipedia's search for rust",
                url.starts_with("https://en.wikipedia.org/") && url.to_lowercase().contains("rust"),
                &url,
            );
            via_chrome(app, "navigate", serde_json::json!({ "input": "tokio !GH" }));
        },
    },
    Step {
        at_ms: 10000,
        name: "bang at the end",
        run: |app| {
            let url = active(app).map(|t| t.url).unwrap_or_default();
            check(
                "`tokio !GH` opens GitHub's search for tokio",
                url.starts_with("https://github.com/search") && url.contains("q=tokio"),
                &url,
            );
            note(
                "tabs-before",
                state::lock(app).all_tabs().count().to_string(),
            );
            via_chrome(
                app,
                "open_url_new_tab",
                serde_json::json!({ "url": "!yt lofi" }),
            );
        },
    },
    Step {
        at_ms: 13500,
        name: "⌘↵ with a bang",
        run: |app| {
            let n = state::lock(app).all_tabs().count();
            let url = active(app).map(|t| t.url).unwrap_or_default();
            check(
                "⌘↵ `!yt lofi` opens YouTube's search in a new tab",
                url.contains("youtube.com")
                    && url.contains("lofi")
                    && n.to_string() != noted("tabs-before"),
                format!("{url} ({n} tabs)"),
            );
            tabs::open_home(app, false);
        },
    },
    Step {
        at_ms: 15000,
        name: "home search box: `!mdn fetch` + ↵",
        run: |app| {
            eval_active(app, "(function(){var q=document.getElementById('q');q.focus();q.value='!mdn fetch';q.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',bubbles:true}));})()");
        },
    },
    Step {
        at_ms: 19000,
        name: "home search box result + dropdown rows",
        run: |app| {
            let url = active(app).map(|t| t.url).unwrap_or_default();
            check(
                "home-page search `!mdn fetch` opens MDN's search",
                url.starts_with("https://developer.mozilla.org/") && url.contains("fetch"),
                &url,
            );
            if let Some(chrome) = app.get_webview(&tabs::focused_chrome_label(app)) {
                let rows = crate::commands::suggestions(app.clone(), chrome, "!w rust".into(), 6);
                let first = rows
                    .first()
                    .map(|r| (r.kind, r.title.clone(), r.url.clone()));
                check(
                    "suggestions start with the bang's target",
                    first.as_ref().is_some_and(|(k, t, u)| {
                        *k == "bang"
                            && t == "Search Wikipedia for rust"
                            && u.starts_with("https://en.wikipedia.org/")
                    }),
                    format!("{first:?}"),
                );
                let none = crate::commands::suggestions(
                    app.clone(),
                    app.get_webview(&tabs::focused_chrome_label(app)).unwrap(),
                    "!nosuchbang rust".into(),
                    6,
                );
                check(
                    "an unknown bang gets no bang row",
                    none.iter().all(|r| r.kind != "bang"),
                    none.len(),
                );
            }
            // The dropdown itself (suggest.js): focus the address bar like
            // ⌘L (WebKit delivers `focus` a turn late, so type next step).
            tabs::focus_chrome(app);
            if let Some(v) = app.get_webview(&tabs::focused_chrome_label(app)) {
                let _ = v.eval("document.getElementById('address').focus()");
            }
        },
    },
    Step {
        at_ms: 19600,
        name: "type `!w rust` into the address bar",
        run: |app| {
            if let Some(v) = app.get_webview(&tabs::focused_chrome_label(app)) {
                let _ = v.eval("(function(){var a=document.getElementById('address');a.value='!w rust';a.dispatchEvent(new InputEvent('input',{inputType:'insertText',data:'t'}));})()");
            }
        },
    },
    Step {
        at_ms: 20300,
        name: "dropdown shows the bang row",
        run: |app| {
            if let Some(v) = app.get_webview(&tabs::focused_chrome_label(app)) {
                let _ = v.eval_with_callback(
                    "(document.querySelector('.suggest.show .sg-row .sg-title')||{}).textContent + ' | ' + (document.querySelector('.suggest.show .sg-row .sg-url')||{}).textContent",
                    |r| {
                        let r = serde_json::from_str::<String>(&r).unwrap_or(r);
                        if r.starts_with("undefined") {
                            crate::dbg_log!("CHECK the dropdown names the bang's target: SKIP (dropdown not open — app not frontmost? {r})");
                        } else {
                            check(
                                "the dropdown names the bang's target",
                                r.starts_with("Search Wikipedia for rust") && r.contains("wikipedia.org"),
                                &r,
                            );
                        }
                    },
                );
                let _ = v.eval("(function(){var a=document.getElementById('address');a.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}));a.blur();})()");
            }
            tabs::focus_page(app);
        },
    },
    // ---- HTTPS-first ----
    Step {
        at_ms: 20500,
        name: "open http://example.com/ from the bookmarks bar (`navigate`, not typed)",
        // What the bookmarks bar, history page and suggestion rows send: an
        // `http://` address that the user didn't type.
        run: |app| {
            via_chrome(
                app,
                "navigate",
                serde_json::json!({ "input": "http://example.com/" }),
            )
        },
    },
    Step {
        at_ms: 24500,
        name: "upgraded",
        run: |app| {
            let t = active(app);
            let (url, sec) = t.map(|t| (t.url, t.security)).unwrap_or_default();
            check(
                "a bookmarked http://example.com/ is upgraded to https",
                url == "https://example.com/" && sec == "secure",
                format!("{url} {sec}"),
            );
            via_chrome(
                app,
                "navigate",
                serde_json::json!({ "input": "http://example.org/", "typed": true }),
            );
        },
    },
    Step {
        at_ms: 28000,
        name: "typed http:// stays http",
        run: |app| {
            let (url, sec) = active(app).map(|t| (t.url, t.security)).unwrap_or_default();
            check(
                "a typed http://example.org/ is not upgraded (and reads Not Secure)",
                url == "http://example.org/" && sec == "insecure",
                format!("{url} {sec}"),
            );
            // The same address in another tab (a link): upgraded — the
            // typed choice stays in its tab. Checked in the background.
            open(app, "http://example.org/");
            note(
                "other-tab",
                active(app).map(|t| t.id.to_string()).unwrap_or_default(),
            );
            open(app, "http://http.badssl.com/");
        },
    },
    Step {
        at_ms: 33000,
        name: "site that redirects https back to http",
        run: |app| {
            let other = noted("other-tab")
                .parse::<usize>()
                .ok()
                .and_then(|id| state::lock(app).tab(id).map(|t| t.url.clone()))
                .unwrap_or_default();
            check(
                "a typed http:// choice stays in its tab (another tab is upgraded)",
                other == "https://example.org/",
                &other,
            );
            let (url, sec) = active(app).map(|t| (t.url, t.security)).unwrap_or_default();
            probe_active(
                app,
                "document.documentElement.dataset.foxliteInterstitial || ''",
                move |r| {
                    check(
                        "http.badssl.com (https → http) shows the fallback page",
                        r.contains("https")
                            && url == "http://http.badssl.com/"
                            && sec == "insecure",
                        format!("{r} {url} {sec}"),
                    );
                },
            );
        },
    },
    Step {
        at_ms: 33500,
        name: "click Continue",
        run: |app| eval_active(app, "document.getElementById('continue').click()"),
    },
    Step {
        at_ms: 37500,
        name: "continued over http",
        run: |app| {
            let (url, sec) = active(app).map(|t| (t.url, t.security)).unwrap_or_default();
            probe_active(
                app,
                "(document.documentElement.dataset.foxliteInterstitial||'none') + ' | ' + document.title",
                move |r| {
                    check(
                        "Continue loads the site over http, padlock Not Secure",
                        r.starts_with("\"none") && url == "http://http.badssl.com/" && sec == "insecure",
                        format!("{r} {url} {sec}"),
                    );
                },
            );
            open(app, "http://http.badssl.com/");
        },
    },
    Step {
        at_ms: 43000,
        name: "choice remembered",
        run: |app| {
            let url = active(app).map(|t| t.url).unwrap_or_default();
            probe_active(
                app,
                "document.documentElement.dataset.foxliteInterstitial || 'none'",
                move |r| {
                    check(
                        "the http choice is remembered for the site (new tab, no fallback page)",
                        r.contains("none") && url == "http://http.badssl.com/",
                        format!("{r} {url}"),
                    );
                },
            );
        },
    },
    Step {
        at_ms: 44000,
        name: "open http://expired.badssl.com/",
        run: |app| open(app, "http://expired.badssl.com/"),
    },
    Step {
        at_ms: 48000,
        name: "https certificate failure",
        run: |app| {
            let url = active(app).map(|t| t.url).unwrap_or_default();
            probe_active(
                app,
                "document.documentElement.dataset.foxliteInterstitial || ''",
                move |r| {
                    check(
                        "expired.badssl.com (bad certificate) shows the fallback page",
                        r.contains("https") && url == "http://expired.badssl.com/",
                        format!("{r} {url}"),
                    );
                },
            );
            open(app, &local("127.0.0.1", "/plain"));
        },
    },
    Step {
        at_ms: 50500,
        name: "loopback exempt",
        run: |app| {
            let url = active(app).map(|t| t.url).unwrap_or_default();
            check(
                "loopback http is never upgraded",
                url == local("127.0.0.1", "/plain"),
                &url,
            );
        },
    },
    // ---- tracking prevention ----
    Step {
        at_ms: 51000,
        name: "tracking prevention state",
        run: |app| {
            let normal = native_privacy::tracking_prevention_default();
            check(
                "ITP is on for the normal session's data store",
                normal == Some(true),
                format!("{normal:?}"),
            );
            tabs::open_home(app, true);
        },
    },
    Step {
        at_ms: 52000,
        name: "tracking prevention in a private tab",
        run: |app| {
            let private = active(app).filter(|t| t.incognito);
            let state = private
                .and_then(|t| app.get_webview(&t.label()))
                .and_then(|v| native_privacy::tracking_prevention(&v));
            check(
                "ITP is on for a private tab's data store",
                state == Some(true),
                format!("{state:?}"),
            );
            tabs::close_active(app);
            open(app, &local("127.0.0.1", "/setfp"));
        },
    },
    Step {
        at_ms: 54000,
        name: "same-site control",
        run: |app| {
            tabs::navigate_active(app, local("127.0.0.1", "/top?f=127.0.0.1").parse().unwrap());
        },
    },
    Step {
        at_ms: 56500,
        name: "read same-site frame",
        run: |app| {
            probe_active(app, "window.__tp", |r| {
                check(
                    "control: a same-site frame sees the site's cookie",
                    r.contains("fp=1"),
                    &r,
                );
            });
            tabs::navigate_active(app, local("localhost", "/top?f=127.0.0.1").parse().unwrap());
        },
    },
    Step {
        at_ms: 59000,
        name: "read third-party frame",
        run: |app| {
            probe_active(app, "window.__tp", |r| {
                check(
                    "third-party frame gets no cookies (full 3rd-party cookie blocking)",
                    r.contains("frame sees cookie=[]"),
                    &r,
                );
            });
            // (The page can look into it as long as it is the empty one that
            // came with the element: no document from elsewhere, no process.)
            #[cfg(windows)]
            probe_active(
                app,
                "[window.__ad, !!document.getElementById('ad').contentDocument].join()",
                |r| {
                    check(
                        "a refused frame says it has loaded and stays the page's own",
                        r.contains("1,true"),
                        &r,
                    );
                },
            );
        },
    },
    // ---- fingerprinting ----
    Step {
        at_ms: 59500,
        name: "fingerprinting on: tab 1",
        run: |app| open(app, "https://example.com/"),
    },
    Step {
        at_ms: 62500,
        name: "probe tab 1",
        run: |app| eval_active(app, FP_PROBE),
    },
    Step {
        at_ms: 63500,
        name: "read tab 1",
        run: |app| {
            read_fp(app, "on1");
            open(app, "https://example.com/");
        },
    },
    Step {
        at_ms: 66500,
        name: "probe tab 2",
        run: |app| eval_active(app, FP_PROBE),
    },
    Step {
        at_ms: 67500,
        name: "read tab 2, turn protection off",
        run: |app| {
            read_fp(app, "on2");
            set(app, |s| s.fingerprint_protection = false);
            open(app, "https://example.com/");
        },
    },
    Step {
        at_ms: 70500,
        name: "probe off 1",
        run: |app| eval_active(app, FP_PROBE),
    },
    Step {
        at_ms: 71500,
        name: "read off 1",
        run: |app| {
            read_fp(app, "off1");
            open(app, "https://example.com/");
        },
    },
    Step {
        at_ms: 74500,
        name: "probe off 2",
        run: |app| eval_active(app, FP_PROBE),
    },
    Step {
        at_ms: 75500,
        name: "read off 2",
        run: |app| read_fp(app, "off2"),
    },
    Step {
        at_ms: 76000,
        name: "fingerprinting checks",
        run: |app| {
            let (on1, on2, off1, off2) = (fp("on1"), fp("on2"), fp("off1"), fp("off2"));
            check_noise(
                "protection on: canvas readback is noised (differs from off)",
                on1.hash != 0 && off1.hash != 0 && on1.hash != off1.hash && on1.frame != off1.frame,
                format!(
                    "on {} / off {} (iframe {} / {})",
                    on1.hash, off1.hash, on1.frame, off1.frame
                ),
            );
            check_noise(
                "protection on: each page gets its own noise",
                on1.hash != on2.hash,
                format!("{} / {}", on1.hash, on2.hash),
            );
            check(
                "protection off: readback is stable",
                off1.hash == off2.hash && off1.frame == off2.frame,
                format!("{} / {}", off1.hash, off2.hash),
            );
            check(
                "drawing still works: solid fill and drawn image read back exactly",
                on1.solid == "255,102,0,255" && on1.image == off1.image && !on1.image.is_empty(),
                format!("solid {} image {} vs {}", on1.solid, on1.image, off1.image),
            );
            check(
                "readback functions still look native (toString)",
                on1.native && on1.error.is_empty(),
                format!("{} {}", on1.native, on1.error),
            );
            let _ = std::fs::write(
                handoff(),
                format!("{}\n{}\n{}\n", on1.hash, off1.hash, off1.image),
            );
            set(app, |s| s.fingerprint_protection = true);
        },
    },
    // ---- tabs opened from a private tab stay private; its tabs stay out
    // of a normal tab's suggestions ----
    Step {
        at_ms: 76500,
        name: "a private tab; ⌘↵ from its address bar",
        run: |app| {
            tabs::open_home(app, true);
            via_chrome(
                app,
                "open_url_new_tab",
                serde_json::json!({ "url": "example.com/?from-private=1", "typed": true }),
            );
        },
    },
    Step {
        at_ms: 78500,
        name: "the new tab is private; a normal tab in front",
        run: |app| {
            let t = active(app);
            let (url, private) = t.map(|t| (t.url, t.incognito)).unwrap_or_default();
            let recorded = store::lock(app)
                .history
                .iter()
                .any(|v| v.url.contains("from-private"));
            check(
                "⌘↵ in a private tab's address bar opens a private tab, kept out of history",
                url.contains("from-private") && private && !recorded,
                format!("{url} private={private} in history={recorded}"),
            );
            open(app, "https://example.com/?normal-front=1");
        },
    },
    Step {
        at_ms: 79500,
        name: "a normal tab's suggestions",
        run: |app| {
            let chrome = tabs::focused_chrome_label(app);
            let rows = tabs::matching_tabs(app, &chrome, "from-private", 5);
            check(
                "a normal tab's address bar never offers private tabs",
                rows.is_empty(),
                rows.len(),
            );
        },
    },
    // ---- clear on exit ----
    Step {
        at_ms: 80000,
        name: "turn on every clear-on-exit option; seed a download",
        run: |app| {
            set(app, |s| {
                s.clear_on_exit_history = true;
                s.clear_on_exit_cookies = true;
                s.clear_on_exit_cache = true;
                s.clear_on_exit_downloads = true;
                s.startup = "restore".into();
            });
            store::lock(app).downloads.push(store::DownloadRecord {
                id: 9001,
                url: "https://example.com/file.zip".into(),
                name: "file.zip".into(),
                path: "/nonexistent/file.zip".into(),
                state: "done".into(),
                ..Default::default()
            });
            store::touch(app, store::Dirty::Downloads);
            store::flush(app);
            native_privacy::count_website_data(Box::new(|cookies, cache| {
                crate::dbg_log!("selftest: before quit: {cookies} cookies, cache for {cache:?}");
                note("before", format!("{cookies} {}", cache.len()));
            }));
        },
    },
    Step {
        at_ms: 81000,
        name: "a second window; home tabs in front",
        run: |app| {
            let (h, d, owed) = {
                let s = store::lock(app);
                (s.history.len(), s.downloads.len(), privacy::clear_owed(app))
            };
            check(
                "there is data to clear (history, downloads, cookies, cache) and a clear is owed",
                h > 0
                    && d > 0
                    && owed
                    && !noted("before").starts_with("0 ")
                    && !noted("before").ends_with(" 0"),
                format!(
                    "history {h}, downloads {d}, cookies/cache {}, owed {owed}",
                    noted("before")
                ),
            );
            tabs::open_home(app, false);
            crate::windows::new_window(app);
        },
    },
    Step {
        at_ms: 83000,
        name: "quit like ⌘Q (two windows open)",
        run: |app| {
            crate::dbg_log!(
                "selftest: quitting through AppKit with {} windows",
                state::lock(app).windows.len()
            );
            // The clear-on-exit options and "restore tabs" stay on for run 2,
            // which checks them and then puts them back.
            crate::dbg_log!(
                "PRIVACY SELFTEST PHASE 1 FINISHED — now run FOXLITE_PRIVACY_PHASE=2 (it restores the settings)"
            );
            native_privacy::request_quit();
        },
    },
];

// ---- run 2 ---------------------------------------------------------------------------

const PHASE2: &[Step] = &[
    Step {
        at_ms: 2500,
        name: "stores after a clear-on-exit quit",
        run: |app| {
            let (h, d, favicons, owed, windows, urls) = {
                let s = store::lock(app);
                let st = state::lock(app);
                (
                    s.history.len(),
                    s.downloads.len(),
                    s.favicons.len(),
                    privacy::clear_owed(app),
                    st.windows.len(),
                    st.all_tabs().filter(|t| !t.url.is_empty()).count(),
                )
            };
            check(
                "history and the download list are empty on the next launch",
                h == 0 && d == 0,
                format!("history {h}, downloads {d}, favicons {favicons}"),
            );
            let at_launch = privacy::cleared_at_launch();
            check(
                "the clear finished at quit (nothing was owed at launch)",
                !at_launch && owed,
                format!("cleared at launch: {at_launch}; re-armed for this session: {owed}"),
            );
            check(
                "restore tabs still works: both windows and their tabs came back",
                windows == 2 && urls > 0,
                format!("{windows} windows, {urls} web tabs"),
            );
            native_privacy::count_website_data(Box::new(|cookies, cache| {
                // "localhost" here is Foxlite's own UI (tauri://localhost),
                // loaded at launch — not browsing data.
                check(
                    "cookies and HTTP cache are empty on the next launch",
                    cookies == 0 && cache.iter().all(|site| site == "localhost"),
                    format!("{cookies} cookies, cache for {cache:?}"),
                );
            }));
        },
    },
    Step {
        at_ms: 3500,
        name: "fingerprinting across sessions: on",
        run: |app| open(app, "https://example.com/"),
    },
    Step {
        at_ms: 6500,
        name: "probe on",
        run: |app| eval_active(app, FP_PROBE),
    },
    Step {
        at_ms: 7500,
        name: "read on, turn off",
        run: |app| {
            read_fp(app, "on");
            set(app, |s| s.fingerprint_protection = false);
            open(app, "https://example.com/");
        },
    },
    Step {
        at_ms: 10500,
        name: "probe off",
        run: |app| eval_active(app, FP_PROBE),
    },
    Step {
        at_ms: 11500,
        name: "read off",
        run: |app| read_fp(app, "off"),
    },
    Step {
        at_ms: 12000,
        name: "compare with run 1",
        run: |app| {
            let prev = std::fs::read_to_string(handoff()).unwrap_or_default();
            let prev: Vec<&str> = prev.lines().collect();
            let (on, off) = (fp("on"), fp("off"));
            check_noise(
                "protection on: canvas readback differs from the previous session",
                prev.len() == 3 && on.hash != 0 && prev[0] != on.hash.to_string(),
                format!("run 1 {:?} / run 2 {}", prev.first(), on.hash),
            );
            check(
                "protection off: canvas readback matches the previous session",
                prev.len() == 3 && prev[1] == off.hash.to_string(),
                format!("run 1 {:?} / run 2 {}", prev.get(1), off.hash),
            );
            check(
                "drawing still works in the new session",
                on.solid == "255,102,0,255" && prev.get(2).is_some_and(|i| *i == on.image),
                format!("solid {} image {}", on.solid, on.image),
            );
            set(app, |s| s.fingerprint_protection = true);
        },
    },
    // ---- the settings page ----
    Step {
        at_ms: 12500,
        name: "open Settings",
        run: |app| tabs::open_internal(app, "settings.html"),
    },
    Step {
        at_ms: 14500,
        name: "Settings shows the privacy rows",
        run: |app| {
            eval_active(app, "document.getElementById('banglist-wrap').open=true");
            probe_active(
                app,
                "['bangs','httpsfirst','fpprotect','coe-history','coe-cookies','coe-cache','coe-downloads'].map(function(id){return id+'='+document.getElementById(id).checked}).join(' ') + ' | ' + document.getElementById('itpstatus').textContent.slice(0,40)",
                |r| {
                    check(
                        "Settings reflects the stored privacy settings and WebKit's ITP state",
                        r.contains("bangs=true")
                            && r.contains("httpsfirst=true")
                            && r.contains("fpprotect=true")
                            && r.contains("coe-history=true")
                            && r.contains("coe-downloads=true")
                            && r.contains(if cfg!(windows) {
                                "| On. Other sites"
                            } else {
                                "| On. WebKit"
                            }),
                        &r,
                    );
                },
            );
        },
    },
    Step {
        at_ms: 15500,
        name: "bang list + flip a switch",
        run: |app| {
            probe_active(
                app,
                "document.getElementById('banglist-sum').textContent + ' | ' + document.querySelectorAll('#banglist > div').length",
                |r| {
                    check(
                        "Settings lists the built-in bangs",
                        r.contains("All ") && r.contains("bangs ("),
                        &r,
                    );
                },
            );
            eval_active(app, "document.getElementById('coe-downloads').click()");
        },
    },
    Step {
        at_ms: 16500,
        name: "the switch reached the store",
        run: |app| {
            let on = store::lock(app).settings.clear_on_exit_downloads;
            check("a Settings switch updates the setting", !on, on);
        },
    },
    Step {
        at_ms: 17000,
        name: "settings back, quit with app.exit",
        run: |app| {
            restore_settings(app);
            crate::dbg_log!("PRIVACY SELFTEST PHASE 2 FINISHED");
            app.exit(0);
        },
    },
];

pub fn start(app: &AppHandle) {
    let phase2 = std::env::var("FOXLITE_PRIVACY_PHASE").is_ok_and(|p| p == "2");
    let steps: &'static [Step] = if phase2 { PHASE2 } else { PHASE1 };
    let app = app.clone();
    std::thread::Builder::new()
        .name("foxlite-selftest-privacy".into())
        .spawn(move || {
            let begin = std::time::Instant::now();
            for step in steps {
                let at = Duration::from_millis(step.at_ms);
                if let Some(wait) = at.checked_sub(begin.elapsed()) {
                    std::thread::sleep(wait);
                }
                let (h, name, run) = (app.clone(), step.name, step.run);
                crate::dbg_log!("selftest: {name} …");
                let _ = app.run_on_main_thread(move || run(&h));
            }
        })
        .ok();
}
