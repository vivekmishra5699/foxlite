//! Scripted smoke test (debug builds only): `FOXLITE_SELFTEST=1 foxlite` walks
//! through the tab lifecycle on real sites — open, navigate, close the active
//! tab, discard/revive, close a background tab — logging each step, then quits.
//! Lets us catch hangs/crashes without driving the UI by hand: if a step never
//! logs "done", `sample` the process.

use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager};

use crate::{menu, native, state, tabs};

/// `FOXLITE_SELFTEST=agent`: agent control end to end (socket, tools,
/// isolation, background tabs).
#[cfg(any(target_os = "macos", windows))]
mod agent;
/// `FOXLITE_SELFTEST=devtools` on Windows: the tools beside the page.
#[cfg(windows)]
mod devtools;
/// `FOXLITE_SELFTEST=layouts`: the four layouts, revealing tucked-away
/// chrome, full screen, the customised toolbar.
mod layouts;
/// `FOXLITE_SELFTEST=motion`: tabs open, change and close without a flash.
#[cfg(windows)]
mod motion;
/// `FOXLITE_SELFTEST=profiles`: two profiles kept apart, one deleted.
mod profiles;
/// `FOXLITE_SELFTEST=reading`: finding a page by what it said.
mod reading;
/// `FOXLITE_SELFTEST=system`: links from other apps, shortcuts, translate,
/// update check.
mod system;
/// `FOXLITE_SELFTEST=tabs2`: split view and tab groups.
mod tabs2;
/// `FOXLITE_SELFTEST=webapp`: installing a site as an app, and app mode.
mod webapps;

/// Ask the chrome UI to invoke `cmd` — so the command runs exactly as a click
/// would: inside WebKit's IPC callout on the main thread.
fn via_chrome(app: &AppHandle, cmd: &str, args: serde_json::Value) {
    let _ = app.emit_to(
        "chrome",
        "selftest",
        serde_json::json!({ "cmd": cmd, "args": args }),
    );
}

struct Step {
    at_ms: u64,
    name: &'static str,
    run: fn(&AppHandle),
}

const STEPS: &[Step] = &[
    // Like a user: type a search into the home tab's address bar (same-webview
    // navigation from an internal page to the web).
    Step {
        at_ms: 2500,
        name: "search from home tab via chrome IPC",
        run: |app| {
            via_chrome(
                app,
                "navigate",
                serde_json::json!({ "input": "foxlite browser" }),
            );
        },
    },
    Step {
        at_ms: 5000,
        name: "open google search",
        run: |app| {
            tabs::open_external(
                app,
                "https://www.google.com/search?q=foxlite+browser"
                    .parse()
                    .unwrap(),
            );
        },
    },
    Step {
        at_ms: 7000,
        name: "open example.com",
        run: |app| {
            tabs::open_external(app, "https://example.com/".parse().unwrap());
        },
    },
    // Blocker check: known ad/tracker scripts must fail to load, a control
    // script must load.
    Step {
        at_ms: 9000,
        name: "probe ad/tracker loads",
        run: |app| {
            tabs::run_js_active(
                app,
                r#"(function(){
          window.__probe = {};
          function probe(name, url){ var s=document.createElement('script'); s.src=url;
            s.onload=function(){window.__probe[name]='LOADED'}; s.onerror=function(){window.__probe[name]='blocked'};
            document.head.appendChild(s); }
          probe('control_jquery','https://code.jquery.com/jquery-3.7.1.min.js');
          probe('adsbygoogle','https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js');
          probe('gtm','https://www.googletagmanager.com/gtm.js?id=GTM-XXXX');
          probe('doubleclick','https://securepubads.g.doubleclick.net/tag/js/gpt.js');
          probe('facebook_pixel','https://connect.facebook.net/en_US/fbevents.js');
        })()"#,
            );
        },
    },
    Step {
        at_ms: 12000,
        name: "read blocker probe",
        run: |app| {
            let label = state::lock(app)
                .active_tab()
                .map(|t| t.label())
                .unwrap_or_default();
            if let Some(v) = tauri::Manager::get_webview(app, &label) {
                let _ = v.eval_with_callback("JSON.stringify(window.__probe)", |r| {
                    crate::dbg_log!("selftest: blocker probe {r}");
                });
            }
        },
    },
    // Pop-up blocker: a page that calls `window.open` on load (no user
    // gesture) must not open a tab. (Scripts run via evaluateJavaScript carry
    // a synthetic user gesture in WebKit, so the page has to do it itself.)
    Step {
        at_ms: 13000,
        name: "load a page that pops on load (should be blocked)",
        run: |app| {
            tabs::navigate_active(app, "data:text/html,<script>window.open('https://example.org/','_blank')</script><p>popup test</p>".parse().unwrap());
        },
    },
    Step {
        at_ms: 15000,
        name: "count tabs after popup attempt (expect 3)",
        run: |app| {
            let n = fw(app).tabs.len();
            crate::dbg_log!(
                "selftest: popup check -> {n} tabs ({})",
                if n == 3 { "BLOCKED ok" } else { "NOT BLOCKED" }
            );
        },
    },
    // Fraud warning: WebKit's Safe Browsing interstitial on Google's test page.
    Step {
        at_ms: 15500,
        name: "open safe-browsing test page",
        run: |app| {
            tabs::navigate_active(
                app,
                "https://testsafebrowsing.appspot.com/s/phishing.html"
                    .parse()
                    .unwrap(),
            );
        },
    },
    Step {
        at_ms: 22000,
        name: "check fraud warning",
        run: |app| {
            let label = state::lock(app)
                .active_tab()
                .map(|t| t.label())
                .unwrap_or_default();
            let shown = tauri::Manager::get_webview(app, &label)
                .is_some_and(|v| crate::native::safe_browsing_warning_shown(&v));
            crate::dbg_log!("selftest: safe browsing warning shown = {shown}");
            tabs::navigate_active(app, "https://example.com/".parse().unwrap());
        },
    },
    // Private tabs: isolated session, wiped on close, pop-ups stay private.
    Step {
        at_ms: 25500,
        name: "open private tab on example.com",
        run: |app| {
            tabs::open_external_as(app, "https://example.com/".parse().unwrap(), true);
        },
    },
    Step {
        at_ms: 28500,
        name: "set a cookie in the private tab + open a link from it",
        run: |app| {
            tabs::run_js_active(app, "document.cookie='foxpriv=1; path=/'; window.open('https://example.org/','_blank');");
        },
    },
    Step {
        at_ms: 30500,
        name: "check the opened tab is private, then close both",
        run: |app| {
            let (n_priv, ids): (usize, Vec<usize>) = {
                let st = fw(app);
                (
                    st.tabs.iter().filter(|t| t.incognito).count(),
                    st.tabs
                        .iter()
                        .filter(|t| t.incognito)
                        .map(|t| t.id)
                        .collect(),
                )
            };
            crate::dbg_log!(
                "selftest: private tabs open = {n_priv} ({})",
                if n_priv == 2 {
                    "link stayed private ok"
                } else {
                    "LEAKED to normal tab"
                }
            );
            for id in ids {
                tabs::close_tab(app, id);
            }
        },
    },
    Step {
        at_ms: 32500,
        name: "new private tab: cookie must be gone",
        run: |app| {
            tabs::open_external_as(app, "https://example.com/".parse().unwrap(), true);
        },
    },
    Step {
        at_ms: 35500,
        name: "read cookie in fresh private tab",
        run: |app| {
            let label = state::lock(app)
                .active_tab()
                .map(|t| t.label())
                .unwrap_or_default();
            if let Some(v) = tauri::Manager::get_webview(app, &label) {
                let _ = v.eval_with_callback("document.cookie", |r| {
                    crate::dbg_log!(
                        "selftest: fresh private tab cookie = {r} ({})",
                        if r.contains("foxpriv") {
                            "LEAKED"
                        } else {
                            "isolated ok"
                        }
                    );
                });
            }
            // ⌘+ in a private tab: remembered for private tabs, in memory —
            // the saved settings (and normal tabs) don't see it.
            let saved_before = crate::store::lock(app)
                .sites
                .get("example.com")
                .and_then(|s| s.zoom);
            tabs::zoom_active(app, 0.1, false);
            let saved_after = crate::store::lock(app)
                .sites
                .get("example.com")
                .and_then(|s| s.zoom);
            let private = crate::sites::zoom_for(app, "https://example.com/", true);
            let normal = crate::sites::zoom_for(app, "https://example.com/", false);
            check(
                "a private tab's zoom stays in memory and out of normal tabs",
                saved_after == saved_before && normal == saved_before && private.is_some() && private != normal,
                format!("saved {saved_before:?} → {saved_after:?}, private {private:?}, normal {normal:?}"),
            );
        },
    },
    Step {
        at_ms: 36500,
        name: "close private tab",
        run: tabs::close_active,
    },
    Step {
        at_ms: 37500,
        name: "focus google's search box in the page",
        run: |app| {
            // Make Foxlite the key window with the page as first responder, like a
            // user clicking into the page.
            if let Some(w) = tauri::Manager::get_window(app, "main") {
                let _ = w.set_focus();
            }
            tabs::select_index(app, 1, false);
            tabs::run_js_active(app, "(function(){var f=document.querySelector('textarea[name=q],input[name=q]');if(f){f.focus();f.value='hello';f.dispatchEvent(new Event('input',{bubbles:true}));}})()");
        },
    },
    Step {
        at_ms: 39500,
        name: "close active (google, focused field) via chrome IPC",
        run: |app| {
            let id = state::lock(app).active_tab().map(|t| t.id).unwrap_or(0);
            via_chrome(app, "close_tab", serde_json::json!({ "id": id }));
        },
    },
    Step {
        at_ms: 41500,
        name: "close active (example.com) via chrome IPC",
        run: |app| {
            let id = state::lock(app).active_tab().map(|t| t.id).unwrap_or(0);
            via_chrome(app, "close_tab", serde_json::json!({ "id": id }));
        },
    },
    Step {
        at_ms: 42000,
        name: "open wikipedia",
        run: |app| {
            tabs::open_external(
                app,
                "https://en.wikipedia.org/wiki/Web_browser".parse().unwrap(),
            );
        },
    },
    Step {
        at_ms: 46000,
        name: "open home (backgrounds wikipedia)",
        run: |app| tabs::open_home(app, false),
    },
    Step {
        at_ms: 47500,
        name: "sleep background tabs",
        run: tabs::discard_all_background,
    },
    Step {
        at_ms: 49000,
        name: "revive wikipedia (select index 1)",
        run: |app| tabs::select_index(app, 1, false),
    },
    Step {
        at_ms: 53000,
        name: "close background home tab",
        run: |app| {
            let id = fw(app).tabs.iter().find(|t| t.is_internal()).map(|t| t.id);
            if let Some(id) = id {
                tabs::close_tab(app, id);
            }
        },
    },
    Step {
        at_ms: 55000,
        name: "close active (wikipedia) via chrome IPC",
        run: |app| {
            let id = state::lock(app).active_tab().map(|t| t.id).unwrap_or(0);
            via_chrome(app, "close_tab", serde_json::json!({ "id": id }));
        },
    },
    Step {
        at_ms: 56500,
        name: "close remaining (searched) tab via chrome IPC",
        run: |app| {
            let id = state::lock(app).active_tab().map(|t| t.id).unwrap_or(0);
            via_chrome(app, "close_tab", serde_json::json!({ "id": id }));
        },
    },
    Step {
        at_ms: 59000,
        name: "quit",
        run: |app| {
            crate::dbg_log!("SELFTEST PASSED");
            app.exit(0);
        },
    },
];

/// A snapshot of the focused window's state.
fn fw(app: &AppHandle) -> state::WinState {
    state::lock(app).focused().cloned().unwrap_or_default()
}

/// Run `js` in the chrome webview and log the (JSON) result under `what`.
fn probe_chrome(app: &AppHandle, what: &'static str, js: &str) {
    if let Some(v) = tauri::Manager::get_webview(app, "chrome") {
        let _ = v.eval_with_callback(js, move |r| {
            crate::dbg_log!("selftest: {what} = {r}");
        });
    }
}

/// Log the logical frames of the chrome and the active tab's webview.
fn log_frames(app: &AppHandle, what: &'static str) {
    let scale = tauri::Manager::get_window(app, "main")
        .and_then(|w| w.scale_factor().ok())
        .unwrap_or(1.0);
    let mut out = String::new();
    let label = state::lock(app)
        .active_tab()
        .map(|t| t.label())
        .unwrap_or_default();
    for l in ["chrome", label.as_str()] {
        if let Some(v) = tauri::Manager::get_webview(app, l) {
            if let (Ok(p), Ok(s)) = (v.position(), v.size()) {
                out.push_str(&format!(
                    " {l}: ({:.0},{:.0}) {:.0}x{:.0}",
                    p.x as f64 / scale,
                    p.y as f64 / scale,
                    s.width as f64 / scale,
                    s.height as f64 / scale
                ));
            }
        }
    }
    crate::dbg_log!("selftest: frames {what}:{out}");
}

/// `FOXLITE_SELFTEST=ui`: the chrome-level features — ⌃⇥ switcher, address
/// bar suggestions (incl. the over-the-page overlay), vertical tabs.
const UI_STEPS: &[Step] = &[
    Step {
        at_ms: 2500,
        name: "open example.com",
        run: |app| tabs::open_external(app, "https://example.com/".parse().unwrap()),
    },
    Step {
        at_ms: 4500,
        name: "open wikipedia",
        run: |app| {
            tabs::open_external(
                app,
                "https://en.wikipedia.org/wiki/Web_browser".parse().unwrap(),
            )
        },
    },
    Step {
        at_ms: 8000,
        name: "switcher: open (⌃⇥)",
        run: |app| {
            crate::dbg_log!("selftest: mru order = {:?}", fw(app).mru_order());
            tabs::switcher_step(app, 1);
        },
    },
    Step {
        at_ms: 8700,
        name: "switcher: probe (expect 3 cards, previous tab selected)",
        run: |app| {
            log_frames(app, "switcher open (chrome should cover the window)");
            probe_chrome(
                app,
                "switcher cards:selected-id",
                "document.querySelectorAll('#switcher.show .sw-card').length + ':' + (document.querySelector('.sw-card.sel')||{}).dataset?.id",
            );
        },
    },
    Step {
        at_ms: 9200,
        name: "switcher: step again (⌃⇥)",
        run: |app| tabs::switcher_step(app, 1),
    },
    Step {
        at_ms: 9700,
        name: "switcher: commit (⌃ released) → least recent tab (home)",
        run: |app| {
            tabs::switcher_commit(app);
        },
    },
    Step {
        at_ms: 10500,
        name: "switcher: probe closed + active tab",
        run: |app| {
            let st = fw(app);
            crate::dbg_log!(
                "selftest: after commit active = {} ({}), switcher open = {}",
                st.active,
                st.active_tab().map(|t| t.url.clone()).unwrap_or_default(),
                st.switcher.is_some()
            );
            drop(st);
            log_frames(app, "switcher closed (chrome back to strip)");
            probe_chrome(
                app,
                "switcher shown",
                "document.getElementById('switcher').classList.contains('show')",
            );
        },
    },
    Step {
        at_ms: 11500,
        name: "dropdown: focus the address bar",
        run: |app| {
            // Like a click in the field / ⌘L: the chrome gets the keyboard
            // first (a bare DOM focus() while the page has it is not a
            // real-world path — WebKit then delivers `focus` late).
            tabs::focus_chrome(app);
            if let Some(v) = tauri::Manager::get_webview(app, "chrome") {
                let _ = v.eval("document.getElementById('address').focus()");
            }
        },
    },
    Step {
        at_ms: 12500,
        name: "dropdown: probe recent rows + overlay",
        run: |app| {
            crate::dbg_log!(
                "selftest: dropdown_overlay = {:?}",
                fw(app).dropdown_overlay
            );
            log_frames(app, "dropdown open (chrome should be taller)");
            probe_chrome(
                app,
                "recent rows",
                "document.querySelectorAll('.suggest.show .sg-row').length",
            );
        },
    },
    Step {
        at_ms: 13000,
        name: "dropdown: type 'wiki'",
        run: |app| {
            if let Some(v) = tauri::Manager::get_webview(app, "chrome") {
                let _ = v.eval("(function(){var a=document.getElementById('address');a.value='wiki';a.dispatchEvent(new InputEvent('input',{inputType:'insertText',data:'i'}));})()");
            }
        },
    },
    Step {
        at_ms: 13800,
        name: "dropdown: probe typed rows",
        run: |app| {
            probe_chrome(
                app,
                "typed rows (first title, count)",
                "(document.querySelector('.suggest.show .sg-row .sg-title')||{}).textContent + ':' + document.querySelectorAll('.suggest.show .sg-row').length",
            );
        },
    },
    Step {
        at_ms: 14300,
        name: "dropdown: ↓",
        run: |app| {
            if let Some(v) = tauri::Manager::get_webview(app, "chrome") {
                let _ = v.eval("(function(){var a=document.getElementById('address');a.dispatchEvent(new KeyboardEvent('keydown',{key:'ArrowDown',bubbles:true}));})()");
            }
        },
    },
    Step {
        at_ms: 14600,
        name: "dropdown: probe after ↓",
        run: |app| {
            probe_chrome(
                app,
                "after ↓: value | sel title | rows",
                "document.getElementById('address').value + ' | ' + (document.querySelector('.sg-row.sel .sg-title')||{}).textContent + ' | ' + document.querySelectorAll('.suggest.show .sg-row').length",
            );
        },
    },
    Step {
        at_ms: 14900,
        name: "dropdown: ↵ (open the highlighted row in this tab)",
        run: |app| {
            if let Some(v) = tauri::Manager::get_webview(app, "chrome") {
                let _ = v.eval("(function(){var a=document.getElementById('address');a.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',bubbles:true}));})()");
            }
        },
    },
    Step {
        at_ms: 16500,
        name: "dropdown: probe closed + navigated",
        run: |app| {
            let st = fw(app);
            crate::dbg_log!(
                "selftest: active url = {} , dropdown_overlay = {:?}",
                st.active_tab().map(|t| t.url.clone()).unwrap_or_default(),
                st.dropdown_overlay
            );
            drop(st);
            log_frames(app, "dropdown closed");
        },
    },
    Step {
        at_ms: 17000,
        name: "dropdown: no-match text 'zzqq' then ↓ ↵ (expect a web search)",
        run: |app| {
            // Like a click in the field / ⌘L: the chrome gets the keyboard
            // first (a bare DOM focus() while the page has it is not a
            // real-world path — WebKit then delivers `focus` late).
            tabs::focus_chrome(app);
            if let Some(v) = tauri::Manager::get_webview(app, "chrome") {
                // Type once focus has landed (WebKit tells the page it has the
                // keyboard at the end of the run-loop turn; a person can't
                // type faster than that).
                let _ = v.eval("(function(){var a=document.getElementById('address');a.focus();setTimeout(function(){a.value='zzqq';a.dispatchEvent(new InputEvent('input',{inputType:'insertText',data:'q'}));setTimeout(function(){a.dispatchEvent(new KeyboardEvent('keydown',{key:'ArrowDown',bubbles:true}));window.__after=a.value+' | rows '+document.querySelectorAll('.suggest.show .sg-row').length;a.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',bubbles:true}));},400);},150);})()");
            }
        },
    },
    Step {
        at_ms: 19000,
        name: "dropdown: probe no-match navigation",
        run: |app| {
            crate::dbg_log!(
                "selftest: active url = {}",
                state::lock(app)
                    .active_tab()
                    .map(|t| t.url.clone())
                    .unwrap_or_default()
            );
            probe_chrome(app, "after ↓ (no match)", "window.__after");
        },
    },
    Step {
        at_ms: 19500,
        name: "vertical tabs: on",
        run: |app| crate::commands::toggle_vertical_tabs(app.clone()),
    },
    Step {
        at_ms: 20500,
        name: "vertical tabs: probe",
        run: |app| {
            log_frames(app, "vertical (chrome 256 wide, page at x=264)");
            probe_chrome(
                app,
                "vertical class, #chrome size, tabs, toolbar h, address w, tab w×h, tabbar h, bookmarks h",
                "[document.body.classList.contains('vertical'), document.getElementById('chrome').offsetWidth + 'x' + document.getElementById('chrome').offsetHeight, document.querySelectorAll('.tab').length, document.getElementById('toolbar').offsetHeight, document.getElementById('address').offsetWidth, document.querySelector('.tab').offsetWidth + 'x' + document.querySelector('.tab').offsetHeight, document.getElementById('tabbar').offsetHeight, document.getElementById('bookmarks').offsetHeight].join(' ')",
            );
        },
    },
    Step {
        at_ms: 21500,
        name: "vertical tabs: dropdown overlay in sidebar mode",
        run: |app| {
            // Like a click in the field / ⌘L: the chrome gets the keyboard
            // first (a bare DOM focus() while the page has it is not a
            // real-world path — WebKit then delivers `focus` late).
            tabs::focus_chrome(app);
            if let Some(v) = tauri::Manager::get_webview(app, "chrome") {
                let _ = v.eval("document.getElementById('address').focus()");
            }
        },
    },
    Step {
        at_ms: 22500,
        name: "vertical tabs: probe dropdown overlay",
        run: |app| {
            crate::dbg_log!(
                "selftest: dropdown_overlay = {:?}",
                fw(app).dropdown_overlay
            );
            log_frames(app, "vertical + dropdown (chrome wider than 256)");
            if let Some(v) = tauri::Manager::get_webview(app, "chrome") {
                let _ = v.eval("document.getElementById('address').blur()");
            }
        },
    },
    Step {
        at_ms: 23500,
        name: "vertical tabs: off",
        run: |app| crate::commands::toggle_vertical_tabs(app.clone()),
    },
    Step {
        at_ms: 24500,
        name: "vertical tabs: probe restored strip",
        run: |app| {
            log_frames(app, "horizontal again (chrome full width, ~88 tall)");
            probe_chrome(
                app,
                "vertical class",
                "document.body.classList.contains('vertical')",
            );
        },
    },
    Step {
        at_ms: 25500,
        name: "quit",
        run: |app| {
            crate::dbg_log!("UI SELFTEST PASSED");
            app.exit(0);
        },
    },
];

// ---- FOXLITE_SELFTEST=basics -------------------------------------------------
// Keyboard focus, paste in the address bar, JS dialogs, ⌘-click → new tab,
// pop-up windows, tab context-menu actions, the dropdown overlay. Each check
// logs `CHECK <name>: OK|FAIL (…)`.

/// The scratch home folder a test runs with.
pub fn home() -> std::path::PathBuf {
    #[cfg(windows)]
    {
        let home = crate::store::scratch_home().unwrap_or_else(std::env::temp_dir);
        let _ = std::fs::create_dir_all(&home);
        home
    }
    #[cfg(not(windows))]
    std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
}

fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
    crate::dbg_log!(
        "CHECK {name}: {} ({detail})",
        if ok { "OK" } else { "FAIL" }
    );
}

fn active_view(app: &AppHandle) -> Option<tauri::Webview> {
    let label = state::lock(app).active_tab().map(|t| t.label())?;
    app.get_webview(&label)
}

fn view_at(app: &AppHandle, index: usize) -> Option<tauri::Webview> {
    let label = fw(app).tabs.get(index).map(|t| t.label())?;
    app.get_webview(&label)
}

/// (page has keyboard focus, chrome has keyboard focus)
fn focus_state(app: &AppHandle) -> (bool, bool) {
    let page = active_view(app).is_some_and(|v| native::is_first_responder(&v));
    let chrome = app
        .get_webview("chrome")
        .is_some_and(|v| native::is_first_responder(&v));
    (page, chrome)
}

fn chrome_eval(app: &AppHandle, js: &str) {
    if let Some(v) = app.get_webview("chrome") {
        let _ = v.eval(js);
    }
}

/// Evaluate `js` in the chrome and run `f` on its JSON result.
fn chrome_eval_then(app: &AppHandle, js: &str, f: impl Fn(String) + Send + 'static) {
    if let Some(v) = app.get_webview("chrome") {
        let _ = v.eval_with_callback(js, f);
    }
}

fn tab_urls(app: &AppHandle) -> (Vec<String>, usize) {
    let s = fw(app);
    (s.tabs.iter().map(|t| t.url.clone()).collect(), s.active)
}

fn popup_count(app: &AppHandle) -> usize {
    app.webview_windows()
        .keys()
        .filter(|l| l.starts_with("popup-"))
        .count()
}

/// Centre of the first web link on the page, as `[x, y]` CSS px.
const LINK_POS_JS: &str = "(function(){var a=document.querySelector('a[href^=\"http\"]');if(!a)return null;a.scrollIntoView({block:'center'});var r=a.getBoundingClientRect();return [r.left+r.width/2,r.top+r.height/2]})()";

/// Really click (AppKit events) the first link on the active page — once
/// there is one: a page still loading (live sites, redirects) is given up
/// to ~3 s, so one slow load doesn't cascade into every later count.
fn click_first_link(app: &AppHandle, cmd: bool, shift: bool, middle: bool) {
    let Some(v) = active_view(app) else { return };
    click_link_in(app, v.label().to_string(), cmd, shift, middle, 10);
}

fn click_link_in(app: &AppHandle, label: String, cmd: bool, shift: bool, middle: bool, tries: u32) {
    let Some(v) = app.get_webview(&label) else {
        return;
    };
    let h = app.clone();
    let _ = v.eval_with_callback(LINK_POS_JS, move |r| {
        let Ok([x, y]) = serde_json::from_str::<[f64; 2]>(&r) else {
            if tries == 0 {
                crate::dbg_log!("selftest: no link to click ({r})");
                return;
            }
            let (h2, label) = (h.clone(), label.clone());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                let h3 = h2.clone();
                let _ = h2.run_on_main_thread(move || {
                    click_link_in(&h3, label, cmd, shift, middle, tries - 1)
                });
            });
            return;
        };
        if let Some(v) = h.get_webview(&label) {
            native::send_click(&v, x, y, cmd, shift, middle);
        }
    });
}

const BASICS_STEPS: &[Step] = &[
    Step {
        at_ms: 2500,
        name: "open example.com in a new tab",
        run: |app| tabs::open_external(app, "https://example.com/".parse().unwrap()),
    },
    Step {
        at_ms: 4000,
        name: "new tab has the keyboard",
        run: |app| {
            let (page, chrome) = focus_state(app);
            check(
                "new foreground tab takes focus",
                page && !chrome,
                format!("page={page} chrome={chrome}"),
            );
        },
    },
    Step {
        at_ms: 4200,
        name: "⌘L (Open Location)",
        run: |app| menu::handle(app, "focus-address"),
    },
    Step {
        at_ms: 4700,
        name: "address bar has the keyboard",
        run: |app| {
            let (page, chrome) = focus_state(app);
            check(
                "⌘L moves keyboard focus to the chrome",
                chrome && !page,
                format!("page={page} chrome={chrome}"),
            );
            chrome_eval_then(
                app,
                "document.activeElement && document.activeElement.id",
                |r| {
                    check("⌘L focuses the address field", r.contains("address"), r);
                },
            );
        },
    },
    Step {
        at_ms: 4800,
        name: "paste 'exa' into the address bar",
        run: |app| {
            chrome_eval(app, "(function(){var a=document.getElementById('address');a.value='exa';a.setSelectionRange(3,3);a.dispatchEvent(new InputEvent('input',{inputType:'insertFromPaste',data:'exa',bubbles:true}));})()")
        },
    },
    Step {
        at_ms: 5400,
        name: "pasted text is left alone",
        run: |app| {
            chrome_eval_then(app, "document.getElementById('address').value", |r| {
                check("paste is not auto-completed", r == "\"exa\"", r);
            });
        },
    },
    Step {
        at_ms: 5500,
        name: "type 'exa' into the address bar",
        run: |app| {
            chrome_eval(app, "(function(){var a=document.getElementById('address');a.value='exa';a.setSelectionRange(3,3);a.dispatchEvent(new InputEvent('input',{inputType:'insertText',data:'a',bubbles:true}));})()")
        },
    },
    Step {
        at_ms: 6100,
        name: "typed text is completed",
        run: |app| {
            chrome_eval_then(app, "document.getElementById('address').value", |r| {
                check("typing still auto-completes", r == "\"example.com\"", r);
            });
        },
    },
    Step {
        at_ms: 6200,
        name: "Esc, Esc in the address bar",
        run: |app| {
            chrome_eval(app, "(function(){var a=document.getElementById('address');var k=function(){a.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true,cancelable:true}))};k();k();})()")
        },
    },
    Step {
        at_ms: 6900,
        name: "Esc gives the keyboard back to the page",
        run: |app| {
            let (page, chrome) = focus_state(app);
            check(
                "Esc returns focus to the page",
                page && !chrome,
                format!("page={page} chrome={chrome}"),
            );
            chrome_eval_then(app, "document.getElementById('address').value", |r| {
                check("Esc restores the page URL", r.contains("example.com"), r);
            });
        },
    },
    Step {
        at_ms: 7000,
        name: "⌘-click a link",
        run: |app| click_first_link(app, true, false, false),
    },
    Step {
        at_ms: 8500,
        name: "⌘-click opened a background tab next to its opener",
        run: |app| {
            let (urls, active) = tab_urls(app);
            let ok = urls.len() == 3
                && active == 1
                && urls[1].contains("example.com")
                && !urls[2].is_empty();
            check(
                "⌘-click → background tab right of the page",
                ok,
                format!("{urls:?} active={active}"),
            );
        },
    },
    Step {
        at_ms: 8600,
        name: "⇧⌘-click a link",
        run: |app| click_first_link(app, true, true, false),
    },
    Step {
        at_ms: 10000,
        name: "⇧⌘-click opened a foreground tab",
        run: |app| {
            let (urls, active) = tab_urls(app);
            let (page, _) = focus_state(app);
            let ok = urls.len() == 4 && active == 3 && page;
            check(
                "⇧⌘-click → front tab after the first one, focused",
                ok,
                format!("{urls:?} active={active} focused={page}"),
            );
        },
    },
    Step {
        at_ms: 10050,
        name: "middle-click a link",
        run: |app| click_first_link(app, false, false, true),
    },
    Step {
        at_ms: 11000,
        name: "middle-click opened a background tab",
        run: |app| {
            let (urls, active) = tab_urls(app);
            check(
                "middle-click → background tab",
                urls.len() == 5 && active == 3,
                format!("{urls:?} active={active}"),
            );
        },
    },
    Step {
        at_ms: 11100,
        name: "back to example.com",
        run: |app| tabs::select_index(app, 1, false),
    },
    Step {
        at_ms: 11600,
        name: "confirm() in the page",
        run: |app| {
            if let Some(v) = active_view(app) {
                let _ = v.eval_with_callback("confirm('Delete this?')", |r| {
                    check("confirm() → OK returns true", r == "true", r);
                });
            }
        },
    },
    Step {
        at_ms: 12400,
        name: "press OK on the confirm sheet",
        run: |app| {
            let shown = active_view(app).is_some_and(|v| native::end_sheet(&v, true));
            check("confirm() shows a sheet", shown, shown);
        },
    },
    Step {
        at_ms: 12900,
        name: "prompt() in the page",
        run: |app| {
            if let Some(v) = active_view(app) {
                let _ = v.eval_with_callback("prompt('Your name?', 'abc')", |r| {
                    check("prompt() → OK returns the text", r == "\"abc\"", r);
                });
            }
        },
    },
    Step {
        at_ms: 13500,
        name: "press OK on the prompt sheet",
        run: |app| {
            let shown = active_view(app).is_some_and(|v| native::end_sheet(&v, true));
            check("prompt() shows a sheet", shown, shown);
        },
    },
    Step {
        at_ms: 14000,
        name: "confirm() → Cancel",
        run: |app| {
            if let Some(v) = active_view(app) {
                let _ = v.eval_with_callback("confirm('Really?')", |r| {
                    check("confirm() → Cancel returns false", r == "false", r);
                });
            }
        },
    },
    Step {
        at_ms: 14500,
        name: "press Cancel",
        run: |app| {
            let shown = active_view(app).is_some_and(|v| native::end_sheet(&v, false));
            check("second sheet shown", shown, shown);
        },
    },
    Step {
        at_ms: 14800,
        name: "alert() from a background tab",
        run: |app| {
            if let Some(v) = view_at(app, 2) {
                let _ = v.eval_with_callback("confirm('from the background')", |r| {
                    check(
                        "background tab dialog answers Cancel at once",
                        r == "false",
                        r,
                    );
                });
            }
        },
    },
    Step {
        at_ms: 15400,
        name: "no sheet for the background tab",
        run: |app| {
            let shown = active_view(app).is_some_and(|v| native::end_sheet(&v, true));
            check("background dialog shows no sheet", !shown, shown);
        },
    },
    Step {
        at_ms: 15600,
        name: "Copy Page Link, then Paste and Go a wrapped address",
        run: |app| {
            // (Self-tests run on a private pasteboard — see
            // `native::general_pasteboard` — so the user's clipboard is
            // never touched.)
            tabs::copy_link(app, None);
            let copied = native::clipboard_text().unwrap_or_default();
            check(
                "Copy Page Link puts the URL on the clipboard",
                copied.contains("example.com"),
                &copied,
            );
            native::set_clipboard_text("exam\nple.org");
            tabs::paste_and_go(app);
        },
    },
    Step {
        at_ms: 17500,
        name: "Paste and Go landed",
        run: |app| {
            let (urls, active) = tab_urls(app);
            let url = urls.get(active).cloned().unwrap_or_default();
            check(
                "Paste and Go opens the pasted address",
                url.contains("example.org"),
                &url,
            );
            let (page, _) = focus_state(app);
            check("Paste and Go leaves the keyboard on the page", page, page);
            // A page's own script "⌘-clicking" a link (no user gesture: the
            // timer runs > 1 s after this eval, past WebKit's gesture
            // forwarding) — must not open a tab. A same-page link, so falling
            // through only changes the fragment. Checked at 19.5 s.
            if let Some(v) = active_view(app) {
                let _ = v.eval("setTimeout(function(){var a=document.createElement('a');a.href=location.href.split('#')[0]+'#foxlite-script-click';document.body.appendChild(a);a.dispatchEvent(new MouseEvent('click',{metaKey:true,bubbles:true,cancelable:true}));a.remove()},1300)");
            }
        },
    },
    Step {
        at_ms: 17800,
        name: "window.open with a size (pop-up)",
        run: |app| {
            if let Some(v) = active_view(app) {
                let _ = v.eval("window.__pop = window.open('https://example.com/', 'login', 'width=420,height=360')");
            }
        },
    },
    Step {
        at_ms: 19500,
        name: "pop-up window opened",
        run: |app| {
            let n = fw(app).tabs.len();
            check(
                "sized window.open → pop-up window, not a tab",
                popup_count(app) == 1 && n == 5,
                format!("popups={} tabs={n}", popup_count(app)),
            );
            if let Some(v) = active_view(app) {
                let _ = v.eval_with_callback("!!(window.__pop && !window.__pop.closed)", |r| {
                    check("opener keeps a handle to the pop-up", r == "true", r);
                });
                let _ = v.eval_with_callback("location.hash", move |r| {
                    check(
                        "a script's ⌘-click opens no tab (it navigates the page like any script click)",
                        n == 5 && r.contains("foxlite-script-click"),
                        format!("tabs={n} hash={r}"),
                    );
                });
            }
        },
    },
    Step {
        at_ms: 19700,
        name: "pop-up calls window.close()",
        run: |app| {
            for (label, w) in app.webview_windows() {
                if label.starts_with("popup-") {
                    let _ = w.eval("window.close()");
                }
            }
        },
    },
    Step {
        at_ms: 20700,
        name: "pop-up closed itself",
        run: |app| {
            check(
                "window.close() closes the pop-up",
                popup_count(app) == 0,
                popup_count(app),
            )
        },
    },
    Step {
        at_ms: 20800,
        name: "another pop-up, opened on an http:// address",
        run: |app| {
            if let Some(v) = active_view(app) {
                let _ =
                    v.eval("window.open('http://example.com/', 'login2', 'width=400,height=300')");
            }
        },
    },
    Step {
        at_ms: 22200,
        name: "⌘W with the pop-up in front",
        run: |app| {
            let popups: Vec<_> = app
                .webview_windows()
                .into_iter()
                .filter(|(l, _)| l.starts_with("popup-"))
                .map(|(_, w)| w)
                .collect();
            let urls: Vec<String> = popups
                .iter()
                .filter_map(|w| native::page_url(w.as_ref()).map(|u| u.to_string()))
                .collect();
            check(
                "HTTPS-first applies in pop-up windows too",
                urls.iter().any(|u| u == "https://example.com/"),
                format!("{urls:?}"),
            );
            for w in &popups {
                let _ = w.set_focus();
            }
            let focused = popups.iter().any(|w| w.is_focused().unwrap_or(false));
            if !focused {
                // macOS only gives a window key focus while the app is
                // frontmost — not the case when launched from a script.
                crate::dbg_log!("CHECK ⌘W closes the front pop-up only: SKIP (app not frontmost, pop-up not key)");
                POPUP_KEY.store(false, std::sync::atomic::Ordering::SeqCst);
                for w in popups {
                    let _ = w.close();
                }
                return;
            }
            menu::handle(app, "close-tab");
        },
    },
    Step {
        at_ms: 23000,
        name: "⌘W closed the pop-up, not a tab",
        run: |app| {
            if !POPUP_KEY.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            let n = fw(app).tabs.len();
            check(
                "⌘W closes the front pop-up only",
                popup_count(app) == 0 && n == 5,
                format!("popups={} tabs={n}", popup_count(app)),
            );
        },
    },
    Step {
        at_ms: 23100,
        name: "tab menu: Duplicate Tab",
        run: |app| {
            let id = state::lock(app).active_tab().map(|t| t.id).unwrap();
            tabs::duplicate_tab(app, id);
        },
    },
    Step {
        at_ms: 23900,
        name: "duplicate opened next to it",
        run: |app| {
            let (urls, active) = tab_urls(app);
            let ok = urls.len() == 6 && active == 2 && urls[1] == urls[2];
            check(
                "Duplicate Tab → copy right of it, in front",
                ok,
                format!("{urls:?} active={active}"),
            );
        },
    },
    Step {
        at_ms: 24000,
        name: "tab menu: Close Other Tabs",
        run: |app| {
            let id = state::lock(app).active_tab().map(|t| t.id).unwrap();
            tabs::close_other_tabs(app, id);
        },
    },
    Step {
        at_ms: 24800,
        name: "one tab left",
        run: |app| {
            let (urls, active) = tab_urls(app);
            check(
                "Close Other Tabs keeps only this one",
                urls.len() == 1 && active == 0,
                format!("{urls:?}"),
            );
        },
    },
    Step {
        at_ms: 25000,
        name: "dropdown: type 'e'",
        run: |app| {
            menu::handle(app, "focus-address");
            chrome_eval(app, "(function(){var a=document.getElementById('address');a.value='e';a.dispatchEvent(new InputEvent('input',{inputType:'insertText',data:'e',bubbles:true}));})()");
        },
    },
    Step {
        at_ms: 25700,
        name: "dropdown: overlay size with matches",
        run: |app| {
            let o = fw(app).dropdown_overlay;
            crate::dbg_log!("selftest: overlay with matches = {o:?}");
            *OVERLAY.lock().unwrap() = o;
            chrome_eval(app, "(function(){var a=document.getElementById('address');a.value='ezzqqx';a.dispatchEvent(new InputEvent('input',{inputType:'insertText',data:'x',bubbles:true}));})()");
        },
    },
    Step {
        at_ms: 26400,
        name: "dropdown: overlay size with one row",
        run: |app| {
            let o = fw(app).dropdown_overlay;
            let before = *OVERLAY.lock().unwrap();
            check(
                "overlay keeps its size while typing",
                o.is_some() && o == before,
                format!("{before:?} → {o:?}"),
            );
            chrome_eval(app, "document.getElementById('address').blur()");
        },
    },
    Step {
        at_ms: 27000,
        name: "⇧⌘A (Search Tabs)",
        run: |app| menu::handle(app, "search-tabs"),
    },
    Step {
        at_ms: 27600,
        name: "every open tab is in the list; type a word none has",
        run: |app| {
            let tabs = fw(app).tabs.len();
            chrome_eval_then(
                app,
                "[document.querySelectorAll('.suggest.show .sg-row').length, document.activeElement.id, document.querySelector('.sg-row.sel .sg-here') ? 'current' : ''].join()",
                move |r| {
                    let want = format!("{tabs},address,current");
                    check("tab search lists every tab, from the current one", r.contains(&want), r);
                },
            );
            chrome_eval(app, "(function(){var a=document.getElementById('address');a.value='zzqqx';a.dispatchEvent(new InputEvent('input',{inputType:'insertText',data:'x',bubbles:true}));})()");
        },
    },
    Step {
        at_ms: 28200,
        name: "Esc leaves the tab search",
        run: |app| {
            chrome_eval_then(
                app,
                "document.querySelectorAll('.suggest.show .sg-row').length + document.querySelector('.sg-head').textContent",
                |r| check("tab search says when no tab matches", r.contains("0No open tab"), r),
            );
            chrome_eval(app, "document.getElementById('address').dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true,cancelable:true}))");
        },
    },
    Step {
        at_ms: 28800,
        name: "the page's address is back",
        run: |app| {
            let url = fw(app)
                .active_tab()
                .map(|t| t.url.clone())
                .unwrap_or_default();
            chrome_eval_then(
                app,
                "document.getElementById('address').value + '|' + document.querySelectorAll('.suggest.show').length",
                move |r| {
                    let want = format!("{url}|0");
                    check("Esc puts the address back", r.contains(&want), r);
                },
            );
        },
    },
    Step {
        at_ms: 29500,
        name: "quit",
        run: |app| {
            crate::dbg_log!("BASICS SELFTEST FINISHED");
            app.exit(0);
        },
    },
];

// ---- FOXLITE_SELFTEST=devtools ----------------------------------------------
// The docked Web Inspector must stay inside the page area: never over the
// tab strip / toolbar, page + inspector exactly sharing the page's frame —
// through a dock-side change, a toolbar height change, a window resize and a
// tab switch.

#[cfg(not(windows))]
/// Check the active tab's dock geometry (window coordinates, bottom-left).
fn check_dock(app: &AppHandle, what: &str, expect_inspector: bool, expect_right: Option<bool>) {
    let Some(v) = active_view(app) else {
        check(what, false, "no active tab");
        return;
    };
    let r = native::inspector_dock_report(&v);
    let chrome_h = fw(app).chrome_height;
    let Some(c) = r.container else {
        check(what, false, format!("no dock container: {r:?}"));
        return;
    };
    let near = |a: f64, b: f64| (a - b).abs() < 0.6;
    let top = c[1] + c[3];
    let below_chrome = top <= r.window_h - chrome_h + 0.5;
    let p = r.page;
    let ok = match (expect_inspector, r.inspector) {
        (false, None) => (0..4).all(|i| near(p[i], c[i])),
        (true, Some(i)) => {
            let inside = |x: [f64; 4]| {
                x[0] >= c[0] - 0.5
                    && x[1] >= c[1] - 0.5
                    && x[0] + x[2] <= c[0] + c[2] + 0.5
                    && x[1] + x[3] <= c[1] + c[3] + 0.5
            };
            let disjoint = p[0] + p[2] <= i[0] + 0.5
                || i[0] + i[2] <= p[0] + 0.5
                || p[1] + p[3] <= i[1] + 0.5
                || i[1] + i[3] <= p[1] + 0.5;
            let tiles = near(p[2] * p[3] + i[2] * i[3], c[2] * c[3]);
            let side_ok = expect_right.is_none_or(|right| (i[0] > p[0]) == right);
            inside(p) && inside(i) && disjoint && tiles && side_ok
        }
        _ => false,
    };
    check(
        what,
        ok && below_chrome && !r.container_hidden,
        format!(
            "page={:?} inspector={:?} container={c:?} window_h={} chrome_h={chrome_h}",
            r.page, r.inspector, r.window_h
        ),
    );
}

/// The bookmark on the bar while it is looked at.
#[cfg(not(windows))]
const BAR_MARK: &str = "https://example.com/bar";

#[cfg(not(windows))]
const DEVTOOLS_STEPS: &[Step] = &[
    Step {
        at_ms: 2500,
        name: "open example.com",
        run: |app| tabs::open_external(app, "https://example.com/".parse().unwrap()),
    },
    Step {
        at_ms: 4000,
        name: "dock container sits on the page",
        run: |app| check_dock(app, "no inspector: page fills its frame", false, None),
    },
    Step {
        at_ms: 4100,
        name: "open the Web Inspector",
        run: |app| tabs::toggle_devtools(app),
    },
    Step {
        at_ms: 5000,
        name: "dock it",
        run: |app| {
            if let Some(v) = active_view(app) {
                native::inspector_attach(&v);
            }
        },
    },
    Step {
        at_ms: 7000,
        name: "docked inspector (default side)",
        run: |app| check_dock(app, "docked inspector stays in the page area", true, None),
    },
    Step {
        at_ms: 7100,
        name: "dock to the right (inspector's own dock button)",
        run: |app| {
            if let Some(v) = active_view(app) {
                native::inspector_frontend_eval(
                    &v,
                    "InspectorFrontendHost.requestSetDockSide('right')",
                );
            }
        },
    },
    Step {
        at_ms: 8600,
        name: "docked right",
        run: |app| {
            check_dock(
                app,
                "right-docked inspector stays below the toolbar",
                true,
                Some(true),
            )
        },
    },
    Step {
        at_ms: 8650,
        name: "drag the inspector's divider (to 500 px)",
        run: |app| {
            // (There is no bookmarks bar without a bookmark, and it is
            // toggled in a moment.)
            crate::store::lock(app).add_bookmark("Bar", BAR_MARK);
            crate::tabs::emit_chrome_data(app);
            if let Some(v) = active_view(app) {
                native::inspector_frontend_eval(
                    &v,
                    "InspectorFrontendHost.setAttachedWindowWidth(500)",
                );
            }
        },
    },
    Step {
        at_ms: 9400,
        name: "after the divider drag",
        run: |app| {
            check_dock(
                app,
                "divider drag re-splits page and inspector",
                true,
                Some(true),
            );
            let w = active_view(app)
                .and_then(|v| native::inspector_dock_report(&v).inspector)
                .map(|i| i[2]);
            check(
                "divider drag sets the inspector width",
                w.is_some_and(|w| (w - 500.0).abs() < 1.0),
                format!("{w:?}"),
            );
        },
    },
    Step {
        at_ms: 9500,
        name: "toggle the bookmarks bar (toolbar height changes)",
        run: |app| crate::commands::toggle_bookmarks_bar(app.clone()),
    },
    Step {
        at_ms: 10600,
        name: "after the toolbar height change",
        run: |app| {
            check_dock(
                app,
                "inspector follows a toolbar height change",
                true,
                Some(true),
            )
        },
    },
    Step {
        at_ms: 10700,
        name: "resize the window",
        run: |app| {
            if let Some(w) = app.get_window("main") {
                crate::layout::set_inner_size(&w, 1000.0, 700.0);
            }
        },
    },
    Step {
        at_ms: 12000,
        name: "after the resize",
        run: |app| check_dock(app, "inspector follows a window resize", true, Some(true)),
    },
    Step {
        at_ms: 12100,
        name: "switch to a new tab",
        run: |app| tabs::open_home(app, false),
    },
    Step {
        at_ms: 13000,
        name: "background tab's inspector is hidden",
        run: |app| {
            let r = view_at(app, 1).map(|v| native::inspector_dock_report(&v));
            let hidden = r.as_ref().is_some_and(|r| r.container_hidden);
            check("inspector hides with its tab", hidden, format!("{r:?}"));
        },
    },
    Step {
        at_ms: 13100,
        name: "back to the inspected tab",
        run: |app| tabs::select_index(app, 1, false),
    },
    Step {
        at_ms: 14000,
        name: "inspector back with its tab",
        run: |app| check_dock(app, "inspector shows again with its tab", true, Some(true)),
    },
    Step {
        at_ms: 14100,
        name: "close the Web Inspector",
        run: |app| tabs::toggle_devtools(app),
    },
    Step {
        at_ms: 15300,
        name: "page gets its space back",
        run: |app| {
            check_dock(
                app,
                "closed inspector: page fills its frame again",
                false,
                None,
            )
        },
    },
    Step {
        at_ms: 15500,
        name: "bookmarks bar back, quit",
        run: |app| {
            // It was flipped at 9500: flip it back (the setting is the
            // profile's, and the next mode counts on it).
            crate::commands::toggle_bookmarks_bar(app.clone());
            crate::store::lock(app).remove_bookmark(BAR_MARK);
            crate::store::flush(app);
            crate::dbg_log!("DEVTOOLS SELFTEST FINISHED");
            app.exit(0);
        },
    },
];

// ---- FOXLITE_SELFTEST=daily --------------------------------------------------
// The daily-driver features: padlock/security, per-site zoom, find with a
// count, pinned tabs, tab search, audio + mute, multiple windows (isolation,
// move/adopt/close, frames), "Leave this page?", link hover bubble, context
// menu, downloads (+ cancel/retry), permission prompts, bookmark folders,
// import, history editing. Needs the fixtures CONTRIBUTING describes (fake
// Chrome / Firefox profiles under the scratch HOME).

static NAMED: std::sync::Mutex<Vec<(&'static str, usize)>> = std::sync::Mutex::new(Vec::new());
static PAGE_HIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn name_tab(name: &'static str, id: usize) {
    NAMED.lock().unwrap().push((name, id));
}

fn named(name: &str) -> Option<usize> {
    NAMED
        .lock()
        .unwrap()
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, id)| *id)
}

/// The active tab of the focused window, remembered as `name`.
fn name_active(app: &AppHandle, name: &'static str) {
    if let Some(id) = fw(app).active_tab().map(|t| t.id) {
        name_tab(name, id);
    }
}

fn tab_of(app: &AppHandle, name: &str) -> Option<state::Tab> {
    let id = named(name)?;
    state::lock(app).tab(id).cloned()
}

fn view_of(app: &AppHandle, name: &str) -> Option<tauri::Webview> {
    app.get_webview(&state::label_for(named(name)?))
}

fn eval_in(app: &AppHandle, name: &str, js: &str) {
    if let Some(v) = view_of(app, name) {
        let _ = v.eval(js);
    }
}

fn probe_in(app: &AppHandle, name: &str, js: &str, f: impl Fn(String) + Send + 'static) {
    if let Some(v) = view_of(app, name) {
        let _ = v.eval_with_callback(js, f);
    }
}

fn chrome_probe(app: &AppHandle, chrome: &str, js: &str, f: impl Fn(String) + Send + 'static) {
    if let Some(v) = app.get_webview(chrome) {
        let _ = v.eval_with_callback(js, f);
    }
}

fn windows(app: &AppHandle) -> Vec<(String, String, usize)> {
    state::lock(app)
        .windows
        .iter()
        .map(|w| (w.label.clone(), w.chrome.clone(), w.tabs.len()))
        .collect()
}

fn site(app: &AppHandle, host: &str) -> crate::store::SiteSettings {
    crate::store::lock(app)
        .sites
        .get(host)
        .cloned()
        .unwrap_or_default()
}

const DAILY_STEPS: &[Step] = &[
    Step {
        at_ms: 2500,
        name: "open https://example.com (A)",
        run: |app| {
            tabs::open_external(app, "https://example.com/".parse().unwrap());
            name_active(app, "A");
        },
    },
    Step {
        at_ms: 5000,
        name: "A: padlock",
        run: |app| {
            let t = tab_of(app, "A");
            let sec = t.as_ref().map(|t| t.security).unwrap_or_default();
            check("https page reads secure", sec == "secure", sec);
            let p = t.as_ref().map(|t| (t.loading, t.progress));
            check(
                "load progress completes",
                p.is_some_and(|(l, p)| !l && p >= 0.99),
                format!("{p:?}"),
            );
            chrome_probe(
                app,
                "chrome",
                "document.getElementById('site').className",
                |r| {
                    check("address bar shows the padlock", r.contains("secure"), r);
                },
            );
        },
    },
    Step {
        at_ms: 5100,
        name: "open http://example.com (B)",
        run: |app| {
            // As if typed with an explicit http:// — HTTPS-first would
            // otherwise (rightly) upgrade it.
            crate::https_first::allow_host_of("http://example.com/");
            tabs::open_external(app, "http://example.com/".parse().unwrap());
            name_active(app, "B");
        },
    },
    Step {
        at_ms: 7500,
        name: "B: not secure",
        run: |app| {
            let sec = tab_of(app, "B").map(|t| t.security).unwrap_or_default();
            check("http page reads insecure", sec == "insecure", sec);
            chrome_probe(
                app,
                "chrome",
                "document.getElementById('site').textContent",
                |r| {
                    check("address bar says Not Secure", r.contains("Not Secure"), r);
                },
            );
        },
    },
    Step {
        at_ms: 7600,
        name: "zoom in on B (example.com)",
        run: |app| tabs::zoom_active(app, 0.1, false),
    },
    Step {
        at_ms: 8000,
        name: "zoom is per site",
        run: |app| {
            let (a, b) = (
                tab_of(app, "A").map(|t| t.zoom),
                tab_of(app, "B").map(|t| t.zoom),
            );
            let saved = site(app, "example.com").zoom;
            check(
                "zoom applies to every tab of the site",
                a == Some(1.1) && b == Some(1.1),
                format!("A={a:?} B={b:?}"),
            );
            check(
                "zoom is remembered for the site",
                saved == Some(1.1),
                format!("{saved:?}"),
            );
            chrome_probe(
                app,
                "chrome",
                "document.getElementById('zoom-pill').textContent",
                |r| {
                    check("address bar shows 110%", r.contains("110%"), r);
                },
            );
            tabs::open_external(app, "https://example.com/".parse().unwrap());
            name_active(app, "C");
        },
    },
    Step {
        at_ms: 10000,
        name: "a new tab of the site opens zoomed; reset",
        run: |app| {
            let c = tab_of(app, "C").map(|t| t.zoom);
            check(
                "new tab of a zoomed site starts zoomed",
                c == Some(1.1),
                format!("{c:?}"),
            );
            tabs::zoom_active(app, 0.0, true);
            let saved = site(app, "example.com").zoom;
            check(
                "reset forgets the site's zoom",
                saved.is_none(),
                format!("{saved:?}"),
            );
        },
    },
    Step {
        at_ms: 10100,
        name: "find 'example' in C",
        run: |app| {
            menu::handle(app, "find");
            chrome_eval(app, "setTimeout(function(){var f=document.getElementById('find-input');f.value='example';f.dispatchEvent(new Event('input'))},200)");
        },
    },
    Step {
        at_ms: 11500,
        name: "find count",
        run: |app| {
            chrome_probe(
                app,
                "chrome",
                "document.getElementById('find-count').textContent",
                |r| {
                    check("find shows “i of n”", r.contains(" of "), r);
                },
            );
            chrome_eval(app, "document.getElementById('find-input').dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}))");
        },
    },
    Step {
        at_ms: 11800,
        name: "pin C",
        run: |app| {
            if let Some(c) = named("C") {
                tabs::toggle_pinned(app, c);
            }
        },
    },
    Step {
        at_ms: 12300,
        name: "pinned first",
        run: |app| {
            let w = fw(app);
            let first = w.tabs.first().map(|t| (t.id, t.pinned));
            check(
                "pinned tab moves to the front",
                first == named("C").map(|c| (c, true)),
                format!("{first:?}"),
            );
            chrome_probe(
                app,
                "chrome",
                "document.querySelectorAll('.tab.pinned').length",
                |r| {
                    check("strip draws it pinned", r == "1", r);
                },
            );
            let found = tabs::matching_tabs(app, &tabs::focused_chrome_label(app), "example", 5);
            check(
                "tab search finds open tabs",
                found.iter().all(|s| s.kind == "tab") && !found.is_empty(),
                found.len(),
            );
        },
    },
    Step {
        at_ms: 12400,
        name: "play sound in A",
        run: |app| {
            if let Some(a) = named("A") {
                tabs::select_tab(app, a);
            }
            eval_in(app, "A", "window.__ac=new AudioContext();var o=__ac.createOscillator(),g=__ac.createGain();g.gain.value=0.001;o.connect(g).connect(__ac.destination);o.start();");
        },
    },
    Step {
        at_ms: 14500,
        name: "A is audible → mute",
        run: |app| {
            let audible = tab_of(app, "A").is_some_and(|t| t.audible);
            check("tab playing sound is marked audible", audible, audible);
            if let Some(a) = named("A") {
                tabs::toggle_muted(app, a);
            }
            let muted = tab_of(app, "A").is_some_and(|t| t.muted);
            check("mute", muted, muted);
            eval_in(app, "A", "window.__ac && window.__ac.close()");
        },
    },
    Step {
        at_ms: 14600,
        name: "⌘N",
        run: |app| menu::handle(app, "new-window"),
    },
    Step {
        at_ms: 16500,
        name: "two windows, each its own tabs",
        run: |app| {
            let ws = windows(app);
            check("⌘N opens a second window", ws.len() == 2, format!("{ws:?}"));
            for (_, chrome, n) in ws {
                let want = n.to_string();
                let c2 = chrome.clone();
                chrome_probe(
                    app,
                    &chrome,
                    "document.querySelectorAll('#tabs .tab').length",
                    move |r| {
                        check(
                            &format!("{c2} shows only its own tabs"),
                            r == want,
                            format!("{r} (want {want})"),
                        );
                    },
                );
            }
        },
    },
    Step {
        at_ms: 16600,
        name: "move B to a new window",
        run: |app| {
            if let Some(b) = named("B") {
                crate::windows::move_tab_to_new_window(app, b);
            }
        },
    },
    Step {
        at_ms: 18500,
        name: "B has its own window",
        run: |app| {
            let ws = windows(app);
            let b_win = named("B").and_then(|b| state::lock(app).window_of(b));
            let alone = ws
                .iter()
                .any(|(l, _, n)| Some(l) == b_win.as_ref() && *n == 1);
            check(
                "Move Tab to New Window",
                ws.len() == 3 && alone,
                format!("{ws:?}"),
            );
            let live = view_of(app, "B").is_some();
            check("the page moved, not reloaded/closed", live, live);
        },
    },
    Step {
        at_ms: 18600,
        name: "drop B back on the first window",
        run: |app| {
            // As the chrome does it (`drop_tab`): before the first window's
            // second tab.
            if let Some(b) = named("B") {
                let before = state::lock(app)
                    .win("main")
                    .and_then(|w| w.tabs.get(1).map(|t| t.id));
                crate::groups::drop_tab(app, "main", b, before, None);
            }
        },
    },
    Step {
        at_ms: 20500,
        name: "B back; its empty window closed",
        run: |app| {
            let ws = windows(app);
            let b_win = named("B").and_then(|b| state::lock(app).window_of(b));
            check(
                "tab dragged onto another window moves there",
                b_win.as_deref() == Some("main"),
                format!("{b_win:?}"),
            );
            check(
                "a window left without tabs closes",
                ws.len() == 2,
                format!("{ws:?}"),
            );
            let second = ws
                .iter()
                .find(|(l, _, _)| l != "main")
                .map(|(l, _, _)| l.clone());
            if let Some(l) = second {
                crate::windows::close_window(app, &l);
            }
        },
    },
    Step {
        at_ms: 22000,
        name: "closed the ⌘N window",
        run: |app| {
            let ws = windows(app);
            check("closing a window", ws.len() == 1, format!("{ws:?}"));
            let frame = state::lock(app).win("main").and_then(|w| w.frame);
            let saved = crate::store::lock(app)
                .session
                .first()
                .and_then(|w| w.frame);
            check(
                "window frame is tracked and saved",
                frame.is_some() && saved == frame,
                format!("{frame:?} / {saved:?}"),
            );
        },
    },
    Step {
        at_ms: 22100,
        name: "A: a page with unsaved changes",
        run: |app| {
            if let Some(a) = named("A") {
                tabs::select_tab(app, a);
            }
            if let Some(v) = view_of(app, "A") {
                let _ = v.navigate("data:text/html,<body style='height:600px'><p>form</p><script>onbeforeunload=function(e){e.preventDefault();e.returnValue='x';return 'x'}</script></body>".parse().unwrap());
            }
        },
    },
    Step {
        at_ms: 23500,
        name: "interact with it (beforeunload needs a user gesture)",
        run: |app| {
            if let Some(v) = view_of(app, "A") {
                native::send_click(&v, 100.0, 100.0, false, false, false);
            }
        },
    },
    Step {
        at_ms: 24500,
        name: "close A",
        run: |app| {
            if let Some(a) = named("A") {
                tabs::close_tab(app, a);
            }
        },
    },
    Step {
        at_ms: 25500,
        name: "“Leave this page?” → Stay",
        run: |app| {
            let shown = view_of(app, "A").is_some_and(|v| native::end_sheet(&v, false));
            check(
                "closing a page with unsaved changes asks first",
                shown,
                shown,
            );
        },
    },
    Step {
        at_ms: 26500,
        name: "A stays; close again → Leave",
        run: |app| {
            let alive = tab_of(app, "A").is_some();
            check("“Stay on Page” keeps the tab", alive, alive);
            if let Some(a) = named("A") {
                tabs::close_tab(app, a);
            }
        },
    },
    Step {
        at_ms: 27500,
        name: "Leave",
        run: |app| {
            let shown = view_of(app, "A").is_some_and(|v| native::end_sheet(&v, true));
            check("asked again", shown, shown);
        },
    },
    Step {
        at_ms: 28500,
        name: "A closed",
        run: |app| {
            let gone = tab_of(app, "A").is_none();
            check("“Leave Page” closes the tab", gone, gone);
            if let Some(c) = named("C") {
                tabs::select_tab(app, c);
            }
        },
    },
    Step {
        at_ms: 29500,
        name: "hover the link in C",
        run: |app| {
            // WebKit only tracks the mouse for the frontmost app, which a
            // scripted run isn't: feed the hover in as WebKit reports it.
            if let Some(v) = view_of(app, "C") {
                native::simulate_hover(&v, "https://www.iana.org/help/example-domains".into());
            }
        },
    },
    Step {
        at_ms: 30500,
        name: "link bubble + context menu",
        run: |app| {
            let text = view_of(app, "C").and_then(|v| native::bubble_text(&v));
            check(
                "hovering a link shows its URL",
                text.as_deref().is_some_and(|t| t.contains("iana.org")),
                format!("{text:?}"),
            );
            let titles = view_of(app, "C")
                .map(|v| native::context_menu_titles(&v))
                .unwrap_or_default();
            let ok = titles.iter().any(|t| t == "Open Link in New Tab")
                && titles.iter().any(|t| t == "Open Link in New Window")
                && titles.iter().any(|t| t == "Open Link in Private Tab")
                && titles.iter().any(|t| {
                    // (Chromium's own item, whose download is ours.)
                    let download = if cfg!(windows) {
                        "Save link as"
                    } else {
                        "Download Linked File [ours]"
                    };
                    t == download
                });
            check(
                "link context menu: New Tab / New Window / Private Tab / our download",
                ok,
                format!("{titles:?}"),
            );
        },
    },
    Step {
        at_ms: 30600,
        name: "download a page (context-menu path)",
        run: |_| {
            native::start_download_in(
                &state::label_for(named("C").unwrap_or(0)),
                "https://example.com/",
            )
        },
    },
    Step {
        at_ms: 30700,
        name: "download a link with the download attribute (navigation path)",
        run: |app| {
            eval_in(app, "C", "var a=document.createElement('a');a.href='data:text/plain,hello%20foxlite';a.download='hello.txt';document.body.appendChild(a);a.click();")
        },
    },
    Step {
        at_ms: 33500,
        name: "downloads finished",
        run: |app| {
            let list = crate::downloads::list(app);
            let page = list
                .iter()
                .find(|d| d.url.starts_with("https://example.com"));
            let hello = list.iter().find(|d| d.name.starts_with("hello"));
            let page_ok =
                page.is_some_and(|d| d.state == "done" && std::path::Path::new(&d.path).exists());
            let hello_ok = hello.is_some_and(|d| {
                d.state == "done"
                    && std::fs::read_to_string(&d.path).is_ok_and(|t| t == "hello foxlite")
            });
            check(
                "download started from the menu lands in Downloads",
                page_ok,
                format!("{page:?}"),
            );
            check(
                "download-attribute link is saved with its name",
                hello_ok,
                format!("{hello:?}"),
            );
            chrome_probe(
                app,
                "chrome",
                "document.getElementById('dl').classList.contains('show')",
                |r| {
                    check("toolbar shows the downloads button", r == "true", r);
                },
            );
            native::start_download_in(
                &state::label_for(named("C").unwrap_or(0)),
                "https://proof.ovh.net/files/100Mb.dat",
            );
        },
    },
    Step {
        at_ms: 35500,
        name: "cancel the big download",
        run: |app| {
            let id = crate::downloads::list(app)
                .iter()
                .find(|d| d.url.contains("100Mb"))
                .map(|d| (d.id, d.state.clone(), d.received));
            crate::dbg_log!("selftest: big download before cancel: {id:?}");
            if let Some((id, _, _)) = id {
                crate::downloads::cancel(id);
            }
        },
    },
    Step {
        at_ms: 36500,
        name: "cancelled → retry",
        run: |app| {
            let d = crate::downloads::list(app)
                .into_iter()
                .find(|d| d.url.contains("100Mb"));
            check(
                "cancel",
                d.as_ref().is_some_and(|d| d.state == "cancelled"),
                format!(
                    "{:?}",
                    d.as_ref().map(|d| (&d.state, d.resumable, d.received))
                ),
            );
            if let Some(d) = d {
                crate::downloads::retry(app, d.id);
            }
        },
    },
    Step {
        at_ms: 38500,
        name: "retry runs; cancel again",
        run: |app| {
            let d = crate::downloads::list(app)
                .into_iter()
                .find(|d| d.url.contains("100Mb"));
            check(
                "retry resumes / restarts the download",
                d.as_ref()
                    .is_some_and(|d| d.state == "active" || d.state == "done"),
                format!("{:?}", d.as_ref().map(|d| (&d.state, d.received, d.total))),
            );
            if let Some(d) = d {
                crate::downloads::cancel(d.id);
            }
        },
    },
    Step {
        at_ms: 42000,
        name: "C asks for its location",
        run: |app| {
            // (Camera / microphone go through the same prompt, but WebKit
            // asks macOS for the device first — a system dialog no test can
            // answer — so they aren't exercised here.)
            // WebKit holds geolocation requests while the page isn't visible
            // — e.g. this test window covered by other windows.
            probe_in(app, "C", "document.visibilityState", |r| {
                PAGE_HIDDEN.store(r.contains("hidden"), std::sync::atomic::Ordering::SeqCst);
            });
            eval_in(app, "C", "window.__geo='pending';navigator.geolocation.getCurrentPosition(function(){window.__geo='granted'},function(e){window.__geo='error '+e.code})");
        },
    },
    Step {
        at_ms: 43000,
        name: "location prompt",
        run: |app| {
            if PAGE_HIDDEN.load(std::sync::atomic::Ordering::SeqCst) {
                crate::dbg_log!("CHECK location prompt: SKIP (test window not visible — WebKit holds location requests for hidden pages)");
                return;
            }
            let shown = view_of(app, "C").is_some_and(|v| native::end_sheet(&v, false));
            check("a site asking for location gets a prompt", shown, shown);
        },
    },
    Step {
        at_ms: 44000,
        name: "location denied",
        run: |app| {
            if PAGE_HIDDEN.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            probe_in(app, "C", "window.__geo", |r| {
                check(
                    "location “Don’t Allow” → PERMISSION_DENIED",
                    r.contains("error 1"),
                    r,
                );
            });
            let loc = site(app, "example.com").location;
            check(
                "location decision remembered",
                loc == Some(false),
                format!("{loc:?}"),
            );
            eval_in(app, "C", "window.__geo2='pending';navigator.geolocation.getCurrentPosition(function(){window.__geo2='granted'},function(e){window.__geo2='error '+e.code})");
        },
    },
    Step {
        at_ms: 45200,
        name: "remembered: no prompt",
        run: |app| {
            if PAGE_HIDDEN.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            let sheet = view_of(app, "C").is_some_and(|v| native::sheet_showing(&v));
            check("a remembered “block” doesn’t ask again", !sheet, sheet);
            probe_in(app, "C", "window.__geo2", |r| {
                check("and is denied at once", r.contains("error 1"), r);
            });
        },
    },
    Step {
        at_ms: 45400,
        name: "bookmark folders",
        run: |app| {
            let f = crate::bookmarks::add_folder(app, "Reading", crate::bookmarks::BAR);
            let id = crate::store::lock(app).add_bookmark_in(
                "Example",
                "https://example.com/",
                crate::bookmarks::BAR,
            );
            crate::bookmarks::move_bookmark(app, id, f, None);
            let tree = crate::bookmarks::tree(&crate::store::lock(app), crate::bookmarks::BAR);
            let ok = tree.iter().any(|n| {
                n.kind == "folder" && n.title == "Reading" && n.children.iter().any(|c| c.id == id)
            });
            check(
                "bookmarks live in folders",
                ok,
                format!("{} top-level", tree.len()),
            );
            crate::bookmarks::edit(app, id, "Example Domain", "https://example.com/");
            let title = crate::store::lock(app)
                .bookmarks
                .iter()
                .find(|b| b.id == id)
                .map(|b| b.title.clone());
            check(
                "bookmarks can be edited",
                title.as_deref() == Some("Example Domain"),
                format!("{title:?}"),
            );
        },
    },
    Step {
        at_ms: 45900,
        name: "bookmarks bar shows the folder",
        run: |app| {
            chrome_probe(
                app,
                "chrome",
                "document.querySelectorAll('#bookmarks .bm.folder').length",
                |r| {
                    check("bookmarks bar shows folders", r != "0" && r != "null", r);
                },
            );
            let sources: Vec<&str> = crate::import::sources(app).iter().map(|s| s.id).collect();
            check(
                "import finds the installed browsers",
                sources.contains(&"chrome") && sources.contains(&"firefox"),
                format!("{sources:?}"),
            );
            // History imports skip entries already there: a second run on
            // the same scratch HOME adds none (the fixtures' visits are
            // old, so they are the history older than an hour).
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let old_before = crate::store::lock(app)
                .history
                .iter()
                .filter(|e| e.ts + 3600 <= now)
                .count();
            let again = old_before >= 4;
            let r = crate::import::run(app, "chrome", crate::profiles::DEFAULT);
            check(
                "import from Chrome",
                r.bookmarks == 2
                    && (r.history == 2 || (again && r.history == 0))
                    && r.error.is_none(),
                format!(
                    "{} bookmarks, {} history, {:?}",
                    r.bookmarks, r.history, r.error
                ),
            );
            let r = crate::import::run(app, "firefox", crate::profiles::DEFAULT);
            check(
                "import from Firefox",
                r.bookmarks == 2
                    && (r.history == 2 || (again && r.history == 0))
                    && r.error.is_none(),
                format!(
                    "{} bookmarks, {} history, {:?}",
                    r.bookmarks, r.history, r.error
                ),
            );
            let r = crate::import::run(app, "safari", crate::profiles::DEFAULT);
            crate::dbg_log!(
                "selftest: safari import (expected to explain Full Disk Access): {:?}",
                r.error
            );
        },
    },
    Step {
        at_ms: 46300,
        name: "history editing",
        run: |app| {
            let (url, ts, before) = {
                let s = crate::store::lock(app);
                let e = s.history.last().cloned().unwrap_or_default();
                (e.url, e.ts, s.history.len())
            };
            crate::store::lock(app).remove_visit(crate::profiles::DEFAULT, &url, ts);
            let after = crate::store::lock(app).history.len();
            check(
                "delete one history entry",
                after + 1 == before,
                format!("{before} → {after}"),
            );
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            // What should stay: everything older than an hour (the four
            // imported visits, and any earlier run's).
            let old = crate::store::lock(app)
                .history
                .iter()
                .filter(|e| e.ts + 3600 < now)
                .count();
            let n = crate::commands::clear_range(app, crate::profiles::DEFAULT, "hour");
            let left = crate::store::lock(app).history.len();
            check(
                "clear the last hour (imported old history stays)",
                n > 0 && left == old && old >= 4,
                format!("removed {n}, left {left} (older than an hour: {old})"),
            );
        },
    },
    Step {
        at_ms: 46800,
        name: "quit",
        run: |app| {
            crate::dbg_log!("DAILY SELFTEST FINISHED");
            app.exit(0);
        },
    },
];

// ---- FOXLITE_SELFTEST=frame ---------------------------------------------------
// Run twice: with FOXLITE_FRAME_SET the window is moved/resized and the app
// quits; the next run checks it reopened in the same place.

const FRAME_WANT: (f64, f64, f64, f64) = (210.0, 140.0, 1010.0, 690.0);

const FRAME_STEPS: &[Step] = &[
    Step {
        at_ms: 2500,
        name: "move/resize the window, or check where it opened",
        run: |app| {
            let Some(w) = app.get_window("main") else {
                return;
            };
            if std::env::var_os("FOXLITE_FRAME_SET").is_some() {
                let _ = w.set_position(tauri::LogicalPosition::new(FRAME_WANT.0, FRAME_WANT.1));
                crate::layout::set_inner_size(&w, FRAME_WANT.2, FRAME_WANT.3);
            } else {
                let f = state::lock(app).win("main").and_then(|w| w.frame);
                let ok = f.is_some_and(|f| {
                    (f.x - FRAME_WANT.0).abs() < 2.0
                        && (f.y - FRAME_WANT.1).abs() < 2.0
                        && (f.w - FRAME_WANT.2).abs() < 2.0
                        && (f.h - FRAME_WANT.3).abs() < 2.0
                });
                check(
                    "the window reopens where it was, at its size",
                    ok,
                    format!("{f:?}"),
                );
            }
        },
    },
    Step {
        at_ms: 4000,
        name: "quit",
        run: |app| {
            crate::dbg_log!("FRAME SELFTEST FINISHED");
            app.exit(0);
        },
    },
];

static OVERLAY: std::sync::Mutex<Option<(f64, f64)>> = std::sync::Mutex::new(None);
static POPUP_KEY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

// ---- which test, and on which profile ------------------------------------------
// The self-tests change settings, quit through "clear when Foxlite quits",
// install and uninstall apps: they never start on the real profile unless
// asked to in so many words.

/// Opt-out of the profile guard: `FOXLITE_SELFTEST_REAL_PROFILE=1` runs a
/// self-test on whatever profile `HOME` names, the real one included.
const REAL_PROFILE_ENV: &str = "FOXLITE_SELFTEST_REAL_PROFILE";

/// The scripted self-tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Lifecycle,
    Ui,
    Basics,
    Devtools,
    Daily,
    Frame,
    Tabs2,
    Profiles,
    System,
    ColdLink,
    Layouts,
    Privacy,
    Webapp,
    Agent,
    Motion,
    Reading,
    /// `FOXLITE_SELFTEST_STALL`: the hang watchdog.
    Stall,
}

/// `FOXLITE_SELFTEST=<name>` → mode.
const MODES: &[(&str, Mode)] = &[
    ("1", Mode::Lifecycle),
    ("ui", Mode::Ui),
    ("basics", Mode::Basics),
    ("devtools", Mode::Devtools),
    ("daily", Mode::Daily),
    ("frame", Mode::Frame),
    ("tabs2", Mode::Tabs2),
    ("profiles", Mode::Profiles),
    ("system", Mode::System),
    ("coldlink", Mode::ColdLink),
    ("layouts", Mode::Layouts),
    ("privacy", Mode::Privacy),
    ("webapp", Mode::Webapp),
    ("agent", Mode::Agent),
    ("motion", Mode::Motion),
    ("reading", Mode::Reading),
];

/// What the environment says about a run (read once, so `vet` is pure).
#[derive(Default)]
struct RunEnv {
    /// `FOXLITE_SELFTEST`
    selftest: Option<String>,
    /// `FOXLITE_SELFTEST_STALL` is set.
    stall: bool,
    /// `CFFIXED_USER_HOME` — where WebKit and AppKit keep their data.
    fixed_home: Option<String>,
    /// `HOME` — where Foxlite's own store is.
    home: Option<String>,
    /// The account's real home folder (user database).
    real_home: Option<String>,
    /// `FOXLITE_SELFTEST_REAL_PROFILE=1`
    real_profile_ok: bool,
    /// `FOXLITE_WEBAPP_ROOT`
    webapp_root: Option<String>,
}

/// What names the scratch folder.
const DATA_ENV: &str = if cfg!(windows) {
    "FOXLITE_DATA_DIR"
} else {
    "CFFIXED_USER_HOME"
};

impl RunEnv {
    fn read() -> Self {
        let var = |k: &str| std::env::var(k).ok();
        // Folders as they really are (`/Users/me/.`, a symlink to the home
        // folder…), where they exist.
        let path = |k: &str| var(k).map(|p| real_path(&p));
        RunEnv {
            selftest: var("FOXLITE_SELFTEST"),
            stall: std::env::var_os("FOXLITE_SELFTEST_STALL").is_some(),
            // (Windows: one folder, `store::root_dir`.)
            fixed_home: path(DATA_ENV),
            home: path(if cfg!(windows) { DATA_ENV } else { "HOME" }),
            real_home: account_home().map(|p| real_path(&p)),
            real_profile_ok: var(REAL_PROFILE_ENV).as_deref() == Some("1"),
            webapp_root: path("FOXLITE_WEBAPP_ROOT"),
        }
    }
}

/// `p` resolved (symlinks, `.`/`..`) if it exists — else its nearest
/// existing ancestor resolved, with the rest appended (a webapp root not
/// created yet). Empty stays empty.
fn real_path(p: &str) -> String {
    if p.is_empty() {
        return String::new();
    }
    let path = std::path::Path::new(p);
    for ancestor in path.ancestors() {
        if let Ok(real) = std::fs::canonicalize(ancestor) {
            let rest = path
                .strip_prefix(ancestor)
                .unwrap_or(std::path::Path::new(""));
            return real.join(rest).to_string_lossy().into_owned();
        }
    }
    p.to_string()
}

/// The account's home folder from the user database (not `$HOME`).
#[cfg(target_os = "macos")]
fn account_home() -> Option<String> {
    let mut buf = vec![0 as libc::c_char; 4096];
    // SAFETY: a zeroed `passwd` is a valid out-parameter; `buf` outlives the
    // strings it points into, which are copied before it is dropped.
    unsafe {
        let mut pwd: libc::passwd = std::mem::zeroed();
        let mut out: *mut libc::passwd = std::ptr::null_mut();
        let rc = libc::getpwuid_r(
            libc::getuid(),
            &mut pwd,
            buf.as_mut_ptr(),
            buf.len(),
            &mut out,
        );
        if rc != 0 || out.is_null() || pwd.pw_dir.is_null() {
            return None;
        }
        Some(
            std::ffi::CStr::from_ptr(pwd.pw_dir)
                .to_string_lossy()
                .into_owned(),
        )
    }
}

/// On Windows Foxlite's real data folder.
#[cfg(windows)]
fn account_home() -> Option<String> {
    let dir = std::path::PathBuf::from(std::env::var_os("APPDATA")?).join("org.foxlite.app");
    Some(dir.to_string_lossy().into_owned())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn account_home() -> Option<String> {
    None
}

/// Which self-test this run is (`Ok(None)`: none), or why it must not start.
fn vet(env: &RunEnv) -> Result<Option<Mode>, String> {
    let (mode, name) = if env.stall {
        (Mode::Stall, "FOXLITE_SELFTEST_STALL".to_string())
    } else {
        let Some(name) = env.selftest.as_deref() else {
            return Ok(None);
        };
        let Some(&(_, mode)) = MODES.iter().find(|(n, _)| *n == name) else {
            let known: Vec<&str> = MODES.iter().map(|(n, _)| *n).collect();
            return Err(format!(
                "unknown self-test FOXLITE_SELFTEST={name:?} (one of: {})",
                known.join(", ")
            ));
        };
        (mode, format!("FOXLITE_SELFTEST={name}"))
    };
    if !env.real_profile_ok {
        let norm = |p: &str| p.trim_end_matches('/').to_string();
        let how = format!(
            "run it as `HOME=/tmp/fx CFFIXED_USER_HOME=/tmp/fx {name} target/debug/foxlite` \
             (a scratch folder), or set {REAL_PROFILE_ENV}=1 to use your real profile anyway"
        );
        let fixed = env
            .fixed_home
            .as_deref()
            .map(norm)
            .filter(|p| !p.is_empty());
        let Some(fixed) = fixed else {
            return Err(format!(
                "refusing to run {name} on your real profile (CFFIXED_USER_HOME is not set): {how}"
            ));
        };
        if env.home.as_deref().map(norm).as_ref() != Some(&fixed) {
            return Err(format!(
                "refusing to run {name}: HOME and CFFIXED_USER_HOME must name the same scratch folder: {how}"
            ));
        }
        if env.real_home.as_deref().map(norm).as_ref() == Some(&fixed) {
            return Err(format!(
                "refusing to run {name}: CFFIXED_USER_HOME is your real home folder: {how}"
            ));
        }
    }
    if mode == Mode::Webapp {
        let root = env.webapp_root.as_deref().unwrap_or_default();
        let inside = env
            .fixed_home
            .as_deref()
            .is_some_and(|home| !home.is_empty() && std::path::Path::new(root).starts_with(home));
        if root.is_empty() || (!env.real_profile_ok && !inside) {
            return Err(format!(
                "refusing to run {name} without FOXLITE_WEBAPP_ROOT=<scratch HOME>/apps: it installs \
                 and uninstalls apps, which must not happen in ~/Applications/Foxlite Apps"
            ));
        }
    }
    Ok(Some(mode))
}

static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();

/// First thing at launch (before any window, store or web app): which
/// self-test, if any — and refuse, with a non-zero exit, an unknown one or
/// one that would run on the real profile.
pub fn preflight() {
    match vet(&RunEnv::read()) {
        Ok(Some(mode)) => {
            let _ = MODE.set(mode);
        }
        Ok(None) => {}
        Err(why) => {
            eprintln!("[foxlite] selftest: {why}");
            std::process::exit(2);
        }
    }
}

/// Modes whose counts start from what a fresh profile opens: one window
/// with one home tab.
fn needs_fresh_start(mode: Mode) -> bool {
    matches!(
        mode,
        Mode::Lifecycle
            | Mode::Ui
            | Mode::Basics
            | Mode::Devtools
            | Mode::Daily
            | Mode::Tabs2
            | Mode::Profiles
            | Mode::System
            | Mode::Layouts
            | Mode::Agent
            | Mode::Motion
            | Mode::Reading
    )
}

#[cfg(not(windows))]
fn only_on_a_mac() -> ! {
    eprintln!("[foxlite] selftest: SKIP — this is only on macOS");
    std::process::exit(3);
}

pub fn maybe_start(app: &AppHandle) {
    let Some(&mode) = MODE.get() else {
        return;
    };
    if needs_fresh_start(mode) {
        let (windows, tabs, home) = {
            let st = state::lock(app);
            let tabs: Vec<&state::Tab> = st.all_tabs().collect();
            let home = tabs.first().is_some_and(|t| t.url.is_empty());
            (st.windows.len(), tabs.len(), home)
        };
        if windows != 1 || tabs != 1 || !home {
            // (A cut-short privacy run leaves "restore tabs" and two
            // windows behind, say: every count would be off.)
            eprintln!(
                "[foxlite] selftest: PRECONDITION FAIL — the profile isn't fresh ({windows} windows, \
                 {tabs} tabs, home tab first: {home}); run on a new scratch HOME"
            );
            std::process::exit(1);
        }
    }
    let steps: &'static [Step] = match mode {
        // Watchdog check: freeze the main thread for 75 s and expect a
        // hang-*.txt.
        Mode::Stall => {
            let h = app.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(3));
                let _ = h.run_on_main_thread(|| std::thread::sleep(Duration::from_secs(75)));
            });
            return;
        }
        Mode::Privacy => {
            crate::selftest_privacy::start(app);
            return;
        }
        #[cfg(any(target_os = "macos", windows))]
        Mode::Agent => {
            agent::start(app);
            return;
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        Mode::Agent => only_on_a_mac(),
        #[cfg(windows)]
        Mode::Motion => {
            motion::start(app);
            return;
        }
        #[cfg(not(windows))]
        Mode::Motion => {
            eprintln!("[foxlite] selftest: SKIP — this is only on Windows");
            std::process::exit(3);
        }
        #[cfg(windows)]
        Mode::Devtools => {
            devtools::start(app);
            return;
        }
        // (The inspector docked in the window; elsewhere it is a window.)
        #[cfg(not(windows))]
        Mode::Devtools if !cfg!(target_os = "macos") => only_on_a_mac(),
        Mode::Lifecycle => STEPS,
        Mode::Ui => UI_STEPS,
        Mode::Basics => BASICS_STEPS,
        #[cfg(not(windows))]
        Mode::Devtools => DEVTOOLS_STEPS,
        Mode::Daily => DAILY_STEPS,
        Mode::Frame => FRAME_STEPS,
        Mode::Tabs2 => tabs2::STEPS,
        Mode::Profiles => profiles::STEPS,
        Mode::System => system::STEPS,
        Mode::ColdLink => system::COLD_STEPS,
        Mode::Layouts => layouts::STEPS,
        Mode::Reading => reading::STEPS,
        // Run 1 in the browser; run 2 as the app (FOXLITE_WEBAPP_CONFIG).
        Mode::Webapp if crate::webapp::active() => webapps::APP_STEPS,
        Mode::Webapp => webapps::STEPS,
    };
    let app = app.clone();
    std::thread::Builder::new()
        .name("foxlite-selftest".into())
        .spawn(move || {
            let start = std::time::Instant::now();
            for step in steps {
                let at = Duration::from_millis(step.at_ms);
                if let Some(wait) = at.checked_sub(start.elapsed()) {
                    std::thread::sleep(wait);
                }
                let h = app.clone();
                let name = step.name;
                let run = step.run;
                crate::dbg_log!("selftest: {name} …");
                let _ = app.run_on_main_thread(move || {
                    run(&h);
                    let n = fw(&h).tabs.len();
                    crate::dbg_log!("selftest: {name} done ({n} tabs)");
                });
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(mode: &str) -> RunEnv {
        RunEnv {
            selftest: Some(mode.into()),
            fixed_home: Some("/tmp/fx".into()),
            home: Some("/tmp/fx/".into()),
            real_home: Some("/Users/someone".into()),
            ..Default::default()
        }
    }

    #[test]
    fn no_selftest_runs_normally() {
        let env = RunEnv {
            home: Some("/Users/someone".into()),
            real_home: Some("/Users/someone".into()),
            ..Default::default()
        };
        assert_eq!(vet(&env), Ok(None));
    }

    #[test]
    fn known_modes_run_on_a_scratch_profile() {
        for (name, mode) in MODES.iter().filter(|(n, _)| *n != "webapp") {
            assert_eq!(vet(&scratch(name)), Ok(Some(*mode)), "{name}");
        }
        let mut stall = scratch("ignored");
        stall.stall = true;
        assert_eq!(vet(&stall), Ok(Some(Mode::Stall)));
    }

    #[test]
    fn unknown_mode_is_refused() {
        let e = vet(&scratch("bascis")).unwrap_err();
        assert!(e.contains("unknown") && e.contains("basics"), "{e}");
    }

    #[test]
    fn real_profile_is_refused() {
        // No CFFIXED_USER_HOME: WebKit's data is the real one.
        let mut env = scratch("privacy");
        env.fixed_home = None;
        env.home = Some("/Users/someone".into());
        let e = vet(&env).unwrap_err();
        assert!(
            e.contains("CFFIXED_USER_HOME") && e.contains(REAL_PROFILE_ENV),
            "{e}"
        );
        // Empty counts as unset.
        env.fixed_home = Some(String::new());
        assert!(vet(&env).is_err());
        // HOME elsewhere: Foxlite's own store would be the real one.
        let mut env = scratch("layouts");
        env.home = Some("/Users/someone".into());
        assert!(vet(&env).unwrap_err().contains("same scratch folder"));
        // Both pointing at the real home folder.
        let mut env = scratch("system");
        env.fixed_home = Some("/Users/someone/".into());
        env.home = Some("/Users/someone".into());
        assert!(vet(&env).unwrap_err().contains("real home folder"));
        // Stall too.
        let env = RunEnv {
            stall: true,
            home: Some("/Users/someone".into()),
            ..Default::default()
        };
        assert!(vet(&env).is_err());
    }

    #[test]
    fn real_profile_only_when_asked() {
        let env = RunEnv {
            selftest: Some("basics".into()),
            home: Some("/Users/someone".into()),
            real_home: Some("/Users/someone".into()),
            real_profile_ok: true,
            ..Default::default()
        };
        assert_eq!(vet(&env), Ok(Some(Mode::Basics)));
    }

    #[test]
    fn paths_are_compared_as_they_really_are() {
        let tmp = std::env::temp_dir();
        let tmp = tmp.to_string_lossy();
        // `.` and symlinks resolve (macOS: /tmp is /private/tmp).
        assert_eq!(real_path(&format!("{tmp}/.")), real_path(&tmp));
        let missing = real_path(&format!("{tmp}/foxlite-no-such-dir/apps"));
        assert!(missing.starts_with(&real_path(&tmp)), "{missing}");
        let end = std::path::Path::new(&missing);
        assert!(end.ends_with("foxlite-no-such-dir/apps"), "{missing}");
        assert_eq!(real_path(""), "");
    }

    #[test]
    fn webapp_needs_its_own_install_root() {
        let mut env = scratch("webapp");
        assert!(vet(&env).unwrap_err().contains("FOXLITE_WEBAPP_ROOT"));
        env.webapp_root = Some(String::new());
        assert!(vet(&env).is_err());
        env.webapp_root = Some("/tmp/fx/apps".into());
        assert_eq!(vet(&env), Ok(Some(Mode::Webapp)));
        // Outside the scratch HOME: the real apps folder, say.
        env.webapp_root = Some("/Users/someone/Applications/Foxlite Apps".into());
        assert!(vet(&env).is_err());
        env.webapp_root = Some("/tmp/fxother/apps".into());
        assert!(vet(&env).is_err());
        // The profile opt-out doesn't lift it.
        let env = RunEnv {
            selftest: Some("webapp".into()),
            real_profile_ok: true,
            ..Default::default()
        };
        assert!(vet(&env).is_err());
    }
}
