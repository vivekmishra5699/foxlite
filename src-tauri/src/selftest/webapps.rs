//! `FOXLITE_SELFTEST=webapp` (debug builds): installed web apps, on the real
//! engine. Logs `CHECK <name>: OK|FAIL (…)`. Two runs, both with a scratch
//! HOME (`HOME=<s> CFFIXED_USER_HOME=<s>`; on Windows `FOXLITE_DATA_DIR=<s>`)
//! and `FOXLITE_WEBAPP_ROOT=<s>/apps`:
//!
//! 1. `FOXLITE_SELFTEST=webapp` — the browser: a local test site with a
//!    manifest and icons, "Install Page as App…" (no sheet in self-tests),
//!    the bundle it made (plist, icon, signature, config; on Windows the
//!    folder, the icon and the shortcut), "Open in App" on that site, Settings' list, then uninstall (bundle + data gone). It
//!    leaves `$HOME/foxlite-webapp-selftest.json`, an app config for run 2.
//! 2. `FOXLITE_SELFTEST=webapp FOXLITE_WEBAPP_CONFIG=$HOME/foxlite-webapp-selftest.json`
//!    — app mode from the debug binary: one window, the title bar, the page
//!    edge to edge, links of the site in the window and of other sites
//!    handed to the browser (recorded, not launched), sign-in-style
//!    redirects staying, pop-ups, zoom and frame saved in the app's own
//!    folder, no history, the browser's folder untouched; quits through
//!    ⌘W (Close Window).
//!
//! Nothing is registered with LaunchServices or launched: in self-tests the
//! installer skips both, and links for the browser are only recorded.
//! (Run 2 uses the unbundled debug binary, so WebKit keys its data by the
//! process name — the per-bundle cookie isolation of a real installed app
//! is not exercised here. On Windows an app's folder is all it has.)

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Mutex;

use tauri::{AppHandle, Listener, Manager};

use super::{check, fw, Step};
use crate::webapp::{self, bundle, icon, install};
use crate::{layout, menu, native, state, store, tabs};

/// The test site (both runs). `localhost` on the same port is "another
/// site" (a different host, not a subdomain).
const PORT: u16 = 47819;

fn site(path: &str) -> String {
    format!("http://127.0.0.1:{PORT}{path}")
}

/// The id the installer gives the test site — the only app this test ever
/// looks at or uninstalls, whatever else is in the install root.
fn test_app_id() -> String {
    format!("org.foxlite.webapp.1.0.0.127.p{PORT}")
}

fn other(path: &str) -> String {
    format!("http://localhost:{PORT}{path}")
}

static NOTE: Mutex<Option<HashMap<&'static str, String>>> = Mutex::new(None);

fn note(key: &'static str, value: impl ToString) {
    NOTE.lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .insert(key, value.to_string());
}

fn noted(key: &str) -> String {
    NOTE.lock()
        .unwrap()
        .as_ref()
        .and_then(|m| m.get(key).cloned())
        .unwrap_or_default()
}

fn home() -> PathBuf {
    webapp::home()
}

/// Where run 1 leaves the app config for run 2. (On Windows the scratch home
/// is `home` in the scratch folder, `store::scratch_home`.)
fn handoff() -> PathBuf {
    home().join("foxlite-webapp-selftest.json")
}

const ICON: &[u8] = include_bytes!("../../icons/128x128.png");

const PAGE: &str = r#"<!doctype html><meta charset=utf-8><title>Inbox (2) - Test Mail</title>
<link rel=manifest href=/manifest.json><link rel=apple-touch-icon href=/touch.png>
<style>a,button{display:block;margin:12px;font:16px sans-serif}</style>
<p id=t>PATH</p>
<a id=in href="/app/other">in scope</a>
<a id=blank target=_blank href="/app/blank">in scope, new tab</a>
<a id=out href="OTHER/elsewhere">another site</a>
<a id=outblank target=_blank href="OTHER/elsewhere2">another site, new tab</a>
<a id=redir href="/redirect">sign in (redirects to another site)</a>
<button id=pop onclick="window.open('/app/popup','pp','width=420,height=320')">pop-up</button>"#;

/// The test site: an app page with a manifest, icons, links in and out of
/// the site, a redirect to another site.
fn serve() {
    let Ok(listener) = TcpListener::bind(("127.0.0.1", PORT)) else {
        check("test server", false, format!("port {PORT} busy"));
        return;
    };
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut conn = conn;
                let mut buf = [0u8; 8192];
                let n = conn.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let (status, kind, extra, body): (&str, &str, String, Vec<u8>) = if path
                    .starts_with("/manifest.json")
                {
                    (
                            "200 OK",
                            "application/manifest+json",
                            String::new(),
                            br##"{"name":"Test Mail by Foxlite","short_name":"TestMail","start_url":"/app/?pwa=1","scope":"/app/","theme_color":"#335577","icons":[{"src":"/icon.png","sizes":"128x128","type":"image/png"}]}"##.to_vec(),
                        )
                } else if path.starts_with("/icon.png") || path.starts_with("/touch.png") {
                    ("200 OK", "image/png", String::new(), ICON.to_vec())
                } else if path.starts_with("/redirect") {
                    (
                        "302 Found",
                        "text/html",
                        format!("Location: {}\r\n", other("/landing")),
                        Vec::new(),
                    )
                } else {
                    let page = PAGE.replace("PATH", &path).replace("OTHER", &other(""));
                    (
                        "200 OK",
                        "text/html; charset=utf-8",
                        String::new(),
                        page.into_bytes(),
                    )
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n",
                    body.len()
                );
                let _ = conn.write_all(head.as_bytes());
                let _ = conn.write_all(&body);
            });
        }
    });
}

fn active(app: &AppHandle) -> Option<state::Tab> {
    state::lock(app).active_tab().cloned()
}

fn active_view(app: &AppHandle) -> Option<tauri::Webview> {
    app.get_webview(&active(app)?.label())
}

/// Really click (AppKit events) the element `selector` of the active page.
fn click(app: &AppHandle, selector: &str) {
    let Some(v) = active_view(app) else { return };
    let label = v.label().to_string();
    let h = app.clone();
    let js = format!(
        "(function(){{var a=document.querySelector({});if(!a)return null;var r=a.getBoundingClientRect();return [r.left+r.width/2,r.top+r.height/2]}})()",
        serde_json::to_string(selector).unwrap_or_default()
    );
    let _ = v.eval_with_callback(js, move |r| {
        let Ok([x, y]) = serde_json::from_str::<[f64; 2]>(&r) else {
            crate::dbg_log!("selftest: nothing to click ({r})");
            return;
        };
        if let Some(v) = h.get_webview(&label) {
            native::send_click(&v, x, y, false, false, false);
        }
    });
}

fn chrome_probe(app: &AppHandle, js: &str, f: impl Fn(String) + Send + 'static) {
    if let Some(v) = app.get_webview(state::MAIN_CHROME) {
        let _ = v.eval_with_callback(js, f);
    }
}

/// (name, size, mtime) of every file directly in `dir`.
fn snapshot(dir: &std::path::Path) -> Vec<(String, u64, u64)> {
    let mut v: Vec<(String, u64, u64)> = std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .filter_map(|e| {
                    let (size, mtime) = bundle::stamp(&e.path())?;
                    Some((e.file_name().to_string_lossy().into_owned(), size, mtime))
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

// ---- what an app is made of -----------------------------------------------------

/// The name of the test app's folder or bundle.
const APP_FILE: &str = if cfg!(windows) {
    "1.0.0.127.p47819"
} else {
    "TestMail.app"
};

/// The picture for Settings: the test site's icon, not the letter that
/// stands in for a missing one.
fn check_icon(a: &bundle::Installed, png: &[u8]) {
    let size = bundle::png_size(png);
    check(
        "128 px icon for Settings",
        size == Some((128, 128)),
        format!("{size:?}"),
    );
    let look = icon::Look {
        name: a.config.name.clone(),
        seed: String::new(),
        background: None,
        theme: Some((0x33, 0x55, 0x77)),
    };
    let letter = icon::render(None, &look, 128).unwrap_or_default();
    check("…it is the site's own", png != letter, png.len());
}

#[cfg(target_os = "macos")]
fn check_files(a: &bundle::Installed) {
    let plist = std::fs::read_to_string(a.path.join("Contents/Info.plist")).unwrap_or_default();
    check(
        "Info.plist names the app",
        plist.contains(&format!("<string>{}</string>", a.config.id))
            && plist.contains("<string>TestMail</string>")
            && !plist.contains("CFBundleURLTypes"),
        plist.len(),
    );
    let icns = std::fs::read(a.path.join("Contents/Resources/AppIcon.icns")).unwrap_or_default();
    check(
        "an .icns with the 1024 px entry",
        icns.starts_with(b"icns") && icns.windows(4).any(|w| w == b"ic10"),
        icns.len(),
    );
    let png = std::fs::read(a.path.join("Contents/Resources/icon.png")).unwrap_or_default();
    check_icon(a, &png);
    let verify = std::process::Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict"])
        .arg(&a.path)
        .output();
    check(
        "the bundle's ad-hoc signature verifies",
        verify.as_ref().is_ok_and(|o| o.status.success()),
        verify
            .map(|o| String::from_utf8_lossy(&o.stderr).trim().to_string())
            .unwrap_or_default(),
    );
    let quarantined = std::process::Command::new("/usr/bin/xattr")
        .args(["-p", "com.apple.quarantine"])
        .arg(
            a.path
                .join("Contents/MacOS")
                .join(bundle::exe_name(&a.config.name)),
        )
        .output()
        .is_ok_and(|o| o.status.success());
    check("no quarantine flag", !quarantined, quarantined);
}

#[cfg(windows)]
fn check_files(a: &bundle::Installed) {
    use crate::win::apps;
    let ico = std::fs::read(a.path.join("icon.ico")).unwrap_or_default();
    check(
        "an .ico with every size",
        ico.starts_with(&[0, 0, 1, 0, apps::ICON_SIZES.len() as u8, 0]),
        ico.len(),
    );
    let png = std::fs::read(a.path.join("icon.png")).unwrap_or_default();
    check_icon(a, &png);
    // (Found by what it hands to Foxlite, `--app=<id>`.)
    let link = apps::shortcut_of(&a.config.id);
    check(
        "a shortcut that starts it, by its name",
        link.as_ref()
            .and_then(|l| l.file_name())
            .is_some_and(|n| n == "TestMail.lnk"),
        format!("{link:?}"),
    );
}

#[cfg(not(any(target_os = "macos", windows)))]
fn check_files(_a: &bundle::Installed) {}

/// Something of the app's outside of its data folder, as the system leaves
/// it, that has to go with it.
#[cfg(not(windows))]
fn leftover(id: &str) -> PathBuf {
    let cookies = home().join(format!("Library/HTTPStorages/{id}.binarycookies"));
    let _ = std::fs::create_dir_all(cookies.parent().unwrap_or(&home()));
    let _ = std::fs::write(&cookies, "x");
    cookies
}

#[cfg(windows)]
fn leftover(id: &str) -> PathBuf {
    crate::win::apps::shortcut_of(id).unwrap_or_default()
}

/// The browser's own folder, as seen from an app.
fn browser_dir(app: &AppHandle) -> PathBuf {
    if cfg!(windows) {
        home().parent().map(PathBuf::from).unwrap_or_default()
    } else {
        app.path().app_data_dir().unwrap_or_default()
    }
}

/// Is the menu item `id` in the app's menu (the menu bar, or ☰ where there is
/// none)? `None`: no menu.
fn in_menu(app: &AppHandle, id: &str) -> Option<bool> {
    let menu = if cfg!(windows) {
        menu::build_popup(app, &[]).ok()
    } else {
        app.menu()
    };
    menu.map(|m| find(&m, id))
}

// ---- run 1: the browser ---------------------------------------------------------

pub const STEPS: &[Step] = &[
    Step {
        at_ms: 1500,
        name: "start the test site, open its app page",
        run: |app| {
            serve();
            let root = webapp::install_root();
            check(
                "install root is the scratch folder",
                std::env::var_os("FOXLITE_WEBAPP_ROOT").is_some_and(|r| root.as_os_str() == r),
                root.display(),
            );
            if let Ok(u) = site("/app/").parse() {
                tabs::open_external(app, u);
            }
        },
    },
    Step {
        at_ms: 5000,
        name: "the install item is offered for the page",
        run: |app| {
            let (text, enabled) = webapp::install_item(app);
            check(
                "install item on a web page",
                text == "Install Page as App…" && enabled,
                format!("{text} / {enabled}"),
            );
            // Private tabs and internal pages can't be installed.
            tabs::open_home(app, false);
            let (_, home_enabled) = webapp::install_item(app);
            check("no install from the home page", !home_enabled, home_enabled);
            tabs::close_active(app);
        },
    },
    Step {
        at_ms: 6500,
        name: "install the page as an app (no sheet in self-tests)",
        run: |app| {
            note(
                "t_install",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0),
            );
            install::install_or_open(app);
        },
    },
    Step {
        at_ms: 16000,
        name: "the bundle it made",
        run: |app| {
            let apps = install::rescan();
            let Some(a) = apps.iter().find(|a| a.config.id == test_app_id()).cloned() else {
                check(
                    "app installed",
                    false,
                    format!("no {} in the apps folder", test_app_id()),
                );
                return;
            };
            check("one app installed", apps.len() == 1, apps.len());
            check(
                "named from the manifest's short_name",
                a.config.name == "TestMail" && a.path.file_name().is_some_and(|n| n == APP_FILE),
                format!("{} at {}", a.config.name, a.path.display()),
            );
            check(
                "bundle id, start address and site",
                a.config.id == test_app_id()
                    && a.config.start_url == site("/app/?pwa=1")
                    && a.config.site == "127.0.0.1",
                format!("{} {} {}", a.config.id, a.config.start_url, a.config.site),
            );
            check(
                "records where Foxlite is",
                std::path::Path::new(&a.config.source.exe).is_file() && a.config.source.size > 0,
                &a.config.source.exe,
            );
            check_files(&a);
            // The site is now "Open in App".
            let (text, enabled) = webapp::install_item(app);
            check(
                "menu reads Open in App",
                text == "Open in App" && enabled,
                text,
            );
            let rows = install::webapp_list();
            let row = serde_json::to_value(rows.first()).unwrap_or_default();
            check(
                "Settings lists it, with its icon",
                rows.len() == 1
                    && row["icon"]
                        .as_str()
                        .is_some_and(|s| s.starts_with("data:image/png;base64,"))
                    && row["host"] == "127.0.0.1",
                row["name"].clone(),
            );
            // Hand run 2 an app config on the same site.
            let mut cfg = a.config.clone();
            cfg.id = "org.foxlite.webapp.selftest".into();
            let _ = std::fs::create_dir_all(home());
            let left = std::fs::write(
                handoff(),
                serde_json::to_vec_pretty(&cfg).unwrap_or_default(),
            );
            check(
                "the app config for run 2",
                left.is_ok(),
                format!("{left:?}"),
            );
            note("id", &a.config.id);
            note("path", a.path.display());
        },
    },
    Step {
        at_ms: 18000,
        name: "uninstall it (bundle and data)",
        run: |app| {
            // Only ever the test's own app.
            let id = test_app_id();
            if noted("id") != id {
                check("uninstall: the test app was installed", false, noted("id"));
                return;
            }
            // Data the app would have made under its id, and the browser's
            // own folder, which must survive.
            let data = bundle::app_data_dir(&home(), &id);
            let _ = std::fs::create_dir_all(&data);
            let _ = std::fs::write(data.join("settings.json"), "{}");
            let leftover = leftover(&id);
            check(
                "it has something outside its folder",
                leftover.is_file(),
                leftover.display(),
            );
            // What the browser's folder holds now (a fresh HOME may not have
            // a settings.json yet): all of it must still be there after.
            let browser_dir = store::data_dir(app).unwrap_or_default();
            let had_dir = browser_dir.is_dir();
            let files: Vec<String> = snapshot(&browser_dir).into_iter().map(|f| f.0).collect();
            std::thread::spawn(move || {
                let r = install::uninstall(&id);
                let path = PathBuf::from(noted("path"));
                check(
                    "uninstall removes the bundle and its data",
                    r.is_ok() && !path.exists() && !data.exists() && !leftover.exists(),
                    format!("{r:?}"),
                );
                let missing: Vec<&String> = files
                    .iter()
                    .filter(|f| !browser_dir.join(f).exists())
                    .collect();
                check(
                    "the browser's data folder is untouched",
                    browser_dir.is_dir() == had_dir && missing.is_empty(),
                    format!("{} (missing {missing:?})", browser_dir.display()),
                );
                check("the list is empty again", install::rescan().is_empty(), "");
            });
        },
    },
    Step {
        at_ms: 21000,
        name: "the page offers Install again",
        run: |app| {
            webapp::menu_rebuilt(app);
            let (text, _) = webapp::install_item(app);
            check(
                "menu reads Install again",
                text == "Install Page as App…",
                text,
            );
        },
    },
    Step {
        at_ms: 22000,
        name: "quit",
        run: |app| {
            crate::dbg_log!(
                "WEBAPP SELFTEST (browser) FINISHED — now run 2 with FOXLITE_WEBAPP_CONFIG={}",
                handoff().display()
            );
            app.exit(0);
        },
    },
];

// ---- run 2: app mode --------------------------------------------------------------

pub const APP_STEPS: &[Step] = &[
    Step {
        at_ms: 1500,
        name: "app mode: one window on the start address",
        run: |app| {
            serve();
            // The window asked for the start address at launch, before the
            // test site was up: load it again now that it is.
            if let Some(url) = webapp::mode().and_then(|m| m.config.start_url.parse().ok()) {
                tabs::navigate_active(app, url);
            }
            let browser_dir = browser_dir(app);
            note("browser_dir", browser_dir.display());
            note("browser_snapshot", format!("{:?}", snapshot(&browser_dir)));
            let w = fw(app);
            check(
                "one window, app mode, one tab",
                state::lock(app).windows.len() == 1 && w.app_mode && w.tabs.len() == 1,
                format!(
                    "{} windows, {} tabs",
                    state::lock(app).windows.len(),
                    w.tabs.len()
                ),
            );
            let m = webapp::mode()
                .map(|m| m.data_dir.clone())
                .unwrap_or_default();
            let own = if cfg!(windows) {
                webapp::install_root().join("selftest").join("data")
            } else {
                PathBuf::from("org.foxlite.webapp.selftest")
            };
            check(
                "the store lives in the app's own folder",
                store::data_dir(app).as_ref() == Some(&m) && m.ends_with(own),
                m.display(),
            );
            let titled = app
                .get_window(&w.label)
                .and_then(|w| w.title().ok())
                .unwrap_or_default();
            check("window titled", !titled.is_empty(), titled);
            let items = [webapp::MENU_UNINSTALL, "new-tab"].map(|id| in_menu(app, id));
            check(
                "app menu has Uninstall, no New Tab",
                items == [Some(true), Some(false)],
                format!("{items:?}"),
            );
        },
    },
    Step {
        at_ms: 5000,
        name: "the title bar",
        run: |app| {
            let w = fw(app);
            chrome_probe(
                app,
                "JSON.stringify({app:document.body.classList.contains('app-mode'),tabbar:getComputedStyle(document.getElementById('tabbar')).display,address:getComputedStyle(document.getElementById('address-box')).display,title:(document.querySelector('#app-title .app-title-text')||{}).textContent||'',host:getComputedStyle(document.querySelector('#app-title .app-host')).display,insecure:getComputedStyle(document.querySelector('#app-title .app-insecure')).display,h:document.getElementById('chrome').offsetHeight})",
                |r| {
                    let v: serde_json::Value = serde_json::from_str::<String>(&r)
                        .ok()
                        .and_then(|s| serde_json::from_str(&s).ok())
                        .unwrap_or_default();
                    check(
                        "chrome is the app's title bar",
                        v["app"] == true && v["tabbar"] == "none" && v["address"] == "none",
                        &v,
                    );
                    check("title bar shows the page title", v["title"] == "Inbox (2) - Test Mail", &v["title"]);
                    // The app's own host: no host beside the title; the
                    // test site is plain http: "Not Secure".
                    check(
                        "title bar: no host on the app's own page, Not Secure over http",
                        v["host"] == "none" && v["insecure"] != "none",
                        &v,
                    );
                    check("title bar is slim", v["h"].as_f64().is_some_and(|h| h <= 40.0), &v["h"]);
                },
            );
            let scale = app
                .get_window(&w.label)
                .and_then(|w| w.scale_factor().ok())
                .unwrap_or(1.0);
            let (Some(view), Some(win)) = (active_view(app), app.get_window(&w.label)) else {
                return;
            };
            let (ww, wh) = layout::window_size(&win).unwrap_or_default();
            let pos = view
                .position()
                .map(|p| (p.x as f64 / scale, p.y as f64 / scale))
                .unwrap_or_default();
            let size = view
                .size()
                .map(|s| (s.width as f64 / scale, s.height as f64 / scale))
                .unwrap_or_default();
            check(
                "page fills the window under the bar",
                pos.0.abs() < 1.0
                    && (pos.1 - w.chrome_height).abs() < 1.0
                    && (size.0 - ww).abs() < 1.0
                    && (size.1 - (wh - w.chrome_height)).abs() < 1.0,
                format!("{pos:?} {size:?} in {ww}x{wh}, bar {}", w.chrome_height),
            );
        },
    },
    Step {
        at_ms: 6500,
        name: "a new tab request stays in the one window",
        run: |app| {
            tabs::open_home(app, false);
            menu::handle(app, "new-tab");
            check("still one tab", fw(app).tabs.len() == 1, fw(app).tabs.len());
            click(app, "#in");
        },
    },
    Step {
        at_ms: 8500,
        name: "a link of the site stays in the app",
        run: |app| {
            let url = active(app).map(|t| t.url).unwrap_or_default();
            check(
                "in-scope link navigates the window",
                url == site("/app/other"),
                &url,
            );
            click(app, "#blank");
        },
    },
    Step {
        at_ms: 10500,
        name: "target=_blank on the site: same window",
        run: |app| {
            let url = active(app).map(|t| t.url).unwrap_or_default();
            check(
                "in-scope new-tab link loads in the window",
                url == site("/app/blank") && fw(app).tabs.len() == 1,
                &url,
            );
            click(app, "#out");
        },
    },
    Step {
        at_ms: 12000,
        name: "a link to another site goes to the browser",
        run: |app| {
            let url = active(app).map(|t| t.url).unwrap_or_default();
            let sent = webapp::sent_to_browser();
            check(
                "out-of-scope click handed to Foxlite, page stays",
                sent.contains(&other("/elsewhere")) && url == site("/app/blank"),
                format!("{sent:?} / {url}"),
            );
            click(app, "#outblank");
        },
    },
    Step {
        at_ms: 13500,
        name: "target=_blank to another site: the browser",
        run: |app| {
            let sent = webapp::sent_to_browser();
            check(
                "out-of-scope new-tab link handed to Foxlite",
                sent.contains(&other("/elsewhere2")) && fw(app).tabs.len() == 1,
                format!("{sent:?}"),
            );
            click(app, "#redir");
        },
    },
    Step {
        at_ms: 16000,
        name: "a redirect to another site (sign-in) stays",
        run: |app| {
            let url = active(app).map(|t| t.url).unwrap_or_default();
            check(
                "redirect through another site stays in the window",
                url == other("/landing"),
                &url,
            );
            chrome_probe(
                app,
                "document.getElementById('app-title').classList.contains('foreign')",
                |r| check("title bar shows it is another site", r == "true", r),
            );
            let want = format!("{:?}", format!("localhost:{PORT}"));
            chrome_probe(
                app,
                "(document.querySelector('#app-title .app-host')||{}).textContent||''",
                move |r| check("title bar names the other site's host", r == want, r),
            );
            tabs::go_back(app);
        },
    },
    Step {
        at_ms: 18000,
        name: "pop-up windows still open (sign-in pop-ups)",
        run: |app| {
            note(
                "popups_before",
                app.webview_windows()
                    .keys()
                    .filter(|l| l.starts_with("popup-"))
                    .count(),
            );
            click(app, "#pop");
        },
    },
    Step {
        at_ms: 20000,
        name: "pop-up opened; find in page",
        run: |app| {
            let n = app
                .webview_windows()
                .keys()
                .filter(|l| l.starts_with("popup-"))
                .count();
            check(
                "sized window.open opens a pop-up window",
                n > noted("popups_before").parse().unwrap_or(0),
                n,
            );
            for (label, w) in app.webview_windows() {
                if label.starts_with("popup-") {
                    let _ = w.close();
                }
            }
            let h = app.clone();
            app.listen_any("find-result", move |e| {
                h.unlisten(e.id());
                check(
                    "find in page reports matches",
                    e.payload().contains("\"matches\":"),
                    e.payload(),
                );
            });
            tabs::find_in_page(app, "scope", true);
        },
    },
    Step {
        at_ms: 21500,
        name: "zoom and move: saved in the app's folder",
        run: |app| {
            tabs::find_clear(app, None);
            tabs::zoom_active(app, 0.1, false);
            let label = fw(app).label;
            if let Some(w) = app.get_window(&label) {
                let _ = w.set_position(tauri::LogicalPosition::new(140.0, 120.0));
                let _ = w.set_size(tauri::LogicalSize::new(980.0, 700.0));
            }
            // The page's own script clicking a link to another site (no user
            // gesture: > 1 s after this eval, past WebKit's forwarding) must
            // not be handed to Foxlite. Checked at 25.5 s.
            if let Some(v) = active_view(app) {
                let js = format!(
                    "setTimeout(function(){{var a=document.createElement('a');a.href={};document.body.appendChild(a);a.click()}},1300)",
                    serde_json::to_string(&other("/scripted")).unwrap_or_default()
                );
                let _ = v.eval(js);
            }
        },
    },
    Step {
        at_ms: 25500,
        name: "nothing went to the browser's files; no history",
        run: |app| {
            let sent = webapp::sent_to_browser();
            let url = active(app).map(|t| t.url).unwrap_or_default();
            check(
                "a script's click to another site isn't handed to Foxlite (the window follows it)",
                !sent.contains(&other("/scripted")) && url == other("/scripted"),
                format!("{sent:?} / {url}"),
            );
            let dir = webapp::mode()
                .map(|m| m.data_dir.clone())
                .unwrap_or_default();
            let own = std::fs::read_to_string(dir.join("settings.json")).unwrap_or_default();
            check(
                "zoom saved in the app's settings",
                own.contains("\"zoom\""),
                &own,
            );
            let session = std::fs::read_to_string(dir.join("session.json")).unwrap_or_default();
            check(
                "window frame saved in the app's session",
                session.contains("\"w\":980"),
                &session,
            );
            check(
                "no history file, no history",
                !dir.join("history.jsonl").exists() && store::lock(app).history.is_empty(),
                store::lock(app).history.len(),
            );
            let browser_dir = PathBuf::from(noted("browser_dir"));
            let now = format!("{:?}", snapshot(&browser_dir));
            check(
                "the browser's folder is unchanged",
                now == noted("browser_snapshot"),
                now,
            );
            check(
                "clear-on-quit and updates are off in an app",
                {
                    let s = &store::lock(app).settings;
                    !s.clear_on_exit_cookies && !s.check_updates && !s.vertical_tabs
                },
                "",
            );
        },
    },
    Step {
        at_ms: 27000,
        name: "⌘W closes the app",
        run: |app| {
            crate::dbg_log!("WEBAPP SELFTEST (app) FINISHED — closing the window");
            menu::handle(app, "close-tab");
            // If the page or the window didn't go, don't hang the run.
            let h = app.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(5));
                check("⌘W quit the app", false, "still running after 5 s");
                h.exit(1);
            });
        },
    },
];

/// Is a menu item `id` anywhere in `menu`?
fn find(menu: &tauri::menu::Menu<tauri::Wry>, id: &str) -> bool {
    fn walk(items: Vec<tauri::menu::MenuItemKind<tauri::Wry>>, id: &str) -> bool {
        items.into_iter().any(|k| match k {
            tauri::menu::MenuItemKind::Submenu(s) => walk(s.items().unwrap_or_default(), id),
            other => other.id() == id,
        })
    }
    walk(menu.items().unwrap_or_default(), id)
}
