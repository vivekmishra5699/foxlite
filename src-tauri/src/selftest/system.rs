//! `FOXLITE_SELFTEST=system`: links from other apps, rebindable shortcuts,
//! Translate Page and the update check, each logging `CHECK … OK|FAIL`.
//!
//! Nothing here touches the system: incoming links are delivered as an
//! Apple event to our own process (no LaunchServices registration, never the
//! set-default API), keys are real `NSEvent`s sent through `NSApp`, and the
//! update check talks to the mock server in `FOXLITE_UPDATE_URL` (the test
//! skips those checks without it). Expected mock reply: releases whose newest
//! proper version is 0.3.0, with a DMG asset on the mock server.

use std::collections::HashMap;
use std::sync::Mutex;

use tauri::{AppHandle, Listener, Manager};

use super::{check, fw, Step};
use crate::{incoming, native, shortcuts, state, store, tabs, translate, update};

/// Values carried between steps.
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

fn tab_count(app: &AppHandle) -> usize {
    fw(app).tabs.len()
}

fn focus_window(app: &AppHandle, label: &str) {
    if let Some(w) = app.get_window(label) {
        let _ = w.set_focus();
    }
    state::lock(app).focused = label.to_string();
}

/// The focused window's active tab URL.
fn active_url(app: &AppHandle) -> String {
    let w = fw(app);
    w.tabs
        .get(w.active)
        .map(|t| t.url.clone())
        .unwrap_or_default()
}

fn label_of_url(app: &AppHandle, prefix: &str) -> Option<String> {
    state::lock(app)
        .all_tabs()
        .find(|t| t.url.starts_with(prefix))
        .map(|t| t.label())
}

/// Run `f` on the main thread from the main dispatch queue — outside tao's
/// event-loop callback, like a real event. (Synthesising an Apple event or a
/// key press from inside a step would re-enter that callback and deadlock.)
#[cfg(windows)]
use crate::win::post as on_main_queue;

#[cfg(target_os = "macos")]
fn on_main_queue(f: impl FnOnce() + Send + 'static) {
    use std::ffi::c_void;
    extern "C" {
        static _dispatch_main_q: c_void;
        fn dispatch_async_f(
            queue: *const c_void,
            context: *mut c_void,
            work: extern "C" fn(*mut c_void),
        );
    }
    type Job = Box<dyn FnOnce() + Send>;
    extern "C" fn run(ctx: *mut c_void) {
        // SAFETY: `ctx` is the `Box<Job>` leaked below, run exactly once.
        let job = unsafe { Box::from_raw(ctx as *mut Job) };
        job();
    }
    let job: Box<Job> = Box::new(Box::new(f));
    unsafe { dispatch_async_f(&_dispatch_main_q, Box::into_raw(job) as *mut c_void, run) };
}

/// Deliver `url` the way another app does ("open location" Apple event),
/// addressed to our own process.
fn send_url_event(url: &str) {
    let url = url.to_string();
    on_main_queue(move || send_url_event_now(&url));
}

/// As another copy of Foxlite does it.
#[cfg(windows)]
use crate::win::incoming::simulate as send_url_event_now;

#[cfg(target_os = "macos")]
fn send_url_event_now(url: &str) {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;
    const GURL: u32 = u32::from_be_bytes(*b"GURL");
    const DIRECT: u32 = u32::from_be_bytes(*b"----");
    unsafe {
        let target: Retained<AnyObject> = msg_send![
            class!(NSAppleEventDescriptor),
            descriptorWithProcessIdentifier: std::process::id() as i32
        ];
        let event: Retained<AnyObject> = msg_send![
            class!(NSAppleEventDescriptor),
            appleEventWithEventClass: GURL,
            eventID: GURL,
            targetDescriptor: &*target,
            returnID: -1i16,
            transactionID: 0i32
        ];
        let direct: Retained<AnyObject> = msg_send![
            class!(NSAppleEventDescriptor),
            descriptorWithString: &*NSString::from_str(url)
        ];
        let _: () = msg_send![&*event, setParamDescriptor: &*direct, forKeyword: DIRECT];
        // NSAppleEventSendNoReply
        let reply: Option<Retained<AnyObject>> = msg_send![
            &*event,
            sendEventWithOptions: 1usize,
            timeout: 5.0f64,
            error: std::ptr::null_mut::<*mut AnyObject>()
        ];
        crate::dbg_log!("selftest: sent GURL {url} (reply: {})", reply.is_some());
    }
}

/// A real key event through `-[NSApp sendEvent:]` — local monitors, then
/// menu key equivalents / the focused view, like a key press. `kind` 10 =
/// key down, 12 = modifier change.
fn send_key(app: &AppHandle, kind: usize, vk: u16, flags: usize, chars: &str) {
    let (app, chars) = (app.clone(), chars.to_string());
    on_main_queue(move || send_key_now(&app, kind, vk, flags, &chars));
}

#[cfg(windows)]
fn send_key_now(_app: &AppHandle, kind: usize, vk: u16, flags: usize, _chars: &str) {
    crate::win::keys::simulate(kind == 10, vk, flags);
}

#[cfg(target_os = "macos")]
fn send_key_now(app: &AppHandle, kind: usize, vk: u16, flags: usize, chars: &str) {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::{NSPoint, NSString};
    let label = state::lock(app).focused.clone();
    let Some(ns_window) = app.get_window(&label).and_then(|w| w.ns_window().ok()) else {
        return;
    };
    unsafe {
        let window = ns_window as *mut AnyObject;
        let number: isize = msg_send![window, windowNumber];
        let info: Retained<AnyObject> = msg_send![class!(NSProcessInfo), processInfo];
        let t: f64 = msg_send![&*info, systemUptime];
        let s = NSString::from_str(chars);
        let event: Option<Retained<AnyObject>> = msg_send![
            class!(NSEvent),
            keyEventWithType: kind,
            location: NSPoint::new(0.0, 0.0),
            modifierFlags: flags,
            timestamp: t,
            windowNumber: number,
            context: std::ptr::null::<AnyObject>(),
            characters: &*s,
            charactersIgnoringModifiers: &*s,
            isARepeat: false,
            keyCode: vk
        ];
        let ns_app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
        if let Some(event) = event {
            let _: () = msg_send![&*ns_app, sendEvent: &*event];
        }
    }
}

const VK_T: u16 = 0x11;
const VK_K: u16 = 0x28;
const VK_TAB: u16 = 0x30;
const ALT_CMD: usize = shortcuts::NS_ALT | shortcuts::NS_CMD;
/// The key ⌃ is, as `shortcuts` knows it (one with ⌘ on Windows).
const CTRL: usize = if cfg!(windows) {
    shortcuts::NS_CMD
} else {
    shortcuts::NS_CTRL
};
/// The switcher's new keys. (Windows keeps Ctrl+Alt+Tab to itself.)
const SWITCH: (&str, u16, usize) = if cfg!(windows) {
    ("Alt+CmdOrCtrl+KeyJ", 0x26, CTRL | shortcuts::NS_ALT)
} else {
    ("Ctrl+Alt+Tab", VK_TAB, CTRL | shortcuts::NS_ALT)
};

/// "⌥⌘K" as this system writes it.
fn keys(mac: &str) -> String {
    if cfg!(windows) {
        mac.replace("⌥⌘", "Ctrl+Alt+").replace('⌘', "Ctrl+")
    } else {
        mac.to_string()
    }
}

/// What the mock feed's release has for this system.
const INSTALLER: &str = if cfg!(windows) {
    "_x64-setup.exe"
} else {
    "_universal.dmg"
};

/// The page's own menu is about to be looked at (Windows only knows what is
/// in it once it was asked for).
fn ask_for_menu(app: &AppHandle, prefix: &str) {
    #[cfg(windows)]
    if let Some(v) = label_of_url(app, prefix).and_then(|l| app.get_webview(&l)) {
        native::open_context_menu(&v);
    }
    #[cfg(not(windows))]
    let _ = (app, prefix);
}

fn binding(app: &AppHandle, id: &str) -> String {
    shortcuts::binding(&store::lock(app).settings.shortcuts, id)
        .map(|a| a.display())
        .unwrap_or_else(|| "none".into())
}

fn chrome_title(app: &AppHandle, id: &'static str, expect: &'static str, name: &'static str) {
    let expect = keys(expect);
    let chrome = state::lock(app)
        .focused()
        .map(|w| w.chrome.clone())
        .unwrap_or_default();
    if let Some(v) = app.get_webview(&chrome) {
        let js = format!("document.getElementById('{id}').title");
        let _ = v.eval_with_callback(&js, move |r| {
            let got: String = serde_json::from_str(&r).unwrap_or(r);
            check(name, got == expect, format!("title {got:?}"));
        });
    }
}

fn settings_tab(app: &AppHandle) -> Option<tauri::Webview> {
    let label = state::lock(app)
        .all_tabs()
        .find(|t| t.page == "settings.html")
        .map(|t| t.label())?;
    app.get_webview(&label)
}

fn translate_enabled(app: &AppHandle) -> Option<bool> {
    // (No menu bar on Windows: it is in ☰.)
    let menu = if cfg!(windows) {
        crate::menu::build_popup(app, &[]).ok()?
    } else {
        app.menu()?
    };
    translate::find_item(menu.items().ok()?).and_then(|i| i.is_enabled().ok())
}

/// The settings this test changes, as they were when it started.
struct Before {
    shortcuts: std::collections::BTreeMap<String, String>,
    translate_provider: String,
    check_updates: bool,
    update_checked_at: u64,
    update_latest: Option<update::Release>,
}

static BEFORE: Mutex<Option<Before>> = Mutex::new(None);

/// First step: remember them, and keep the housekeeping tick's automatic
/// update check out of the way (with `FOXLITE_UPDATE_URL` set it would ask
/// the mock every 30 s and could be in flight when the update steps start
/// their own check, which then would not start). The update steps turn
/// automatic checks on themselves.
fn remember_settings(app: &AppHandle) {
    let mut s = store::lock(app);
    *BEFORE.lock().unwrap() = Some(Before {
        shortcuts: s.settings.shortcuts.clone(),
        translate_provider: s.settings.translate_provider.clone(),
        check_updates: s.settings.check_updates,
        update_checked_at: s.settings.update_checked_at,
        update_latest: s.settings.update_latest.clone(),
    });
    s.settings.check_updates = false;
    // The translate checks expect the default service.
    s.settings.translate_provider = "google".into();
}

/// Last step: put them back (shortcuts included — the test rebinds several
/// and resets all) and write them out.
fn restore_settings(app: &AppHandle) {
    let Some(b) = BEFORE.lock().unwrap().take() else {
        return;
    };
    {
        let mut s = store::lock(app);
        s.settings.shortcuts = b.shortcuts;
        s.settings.translate_provider = b.translate_provider;
        s.settings.check_updates = b.check_updates;
        s.settings.update_checked_at = b.update_checked_at;
        s.settings.update_latest = b.update_latest;
    }
    store::touch(app, store::Dirty::Settings);
    store::flush(app);
}

pub const STEPS: &[Step] = &[
    // ---- shortcuts saved by an earlier session --------------------------
    // (Seed settings.json with `"shortcuts":{"show-history":
    // "Alt+CmdOrCtrl+KeyY"}` to run these; skipped otherwise.)
    Step {
        at_ms: 1200,
        name: "saved shortcut: press ⌥⌘Y",
        run: |app| {
            remember_settings(app);
            if store::lock(app)
                .settings
                .shortcuts
                .contains_key("show-history")
            {
                note("saved_n", tab_count(app));
                send_key(app, 10, 0x10, ALT_CMD, "y");
            }
        },
    },
    Step {
        at_ms: 2200,
        name: "saved shortcut: check",
        run: |app| {
            if noted("saved_n").is_empty() {
                return;
            }
            let w = fw(app);
            let history = w
                .tabs
                .get(w.active)
                .is_some_and(|t| t.page == "history.html");
            check(
                "shortcuts saved last time are on the menu at startup",
                history && binding(app, "show-history") == "⌥⌘Y",
                format!(
                    "{} tabs (was {}), history front: {history}",
                    w.tabs.len(),
                    noted("saved_n")
                ),
            );
            shortcuts::reset_shortcuts(app.clone(), Some("show-history".into()));
        },
    },
    // ---- links from other apps ------------------------------------------
    Step {
        at_ms: 2500,
        name: "incoming link (Apple event) while running",
        run: |app| {
            focus_window(app, "main");
            note("main_tabs", tab_count(app));
            // Captured shortcut reports, as the settings page gets them.
            app.listen_any("shortcut-captured", |e| note("captured", e.payload()));
            send_url_event("https://example.com/?incoming=1");
        },
    },
    Step {
        at_ms: 5000,
        name: "check incoming link",
        run: |app| {
            let before: usize = noted("main_tabs").parse().unwrap_or(0);
            let w = fw(app);
            let url = active_url(app);
            check(
                "an incoming link opens as the active tab of the focused window",
                w.label == "main"
                    && w.tabs.len() == before + 1
                    && url.starts_with("https://example.com/?incoming=1"),
                format!("{} tabs (was {before}), active {url}", w.tabs.len()),
            );
            crate::windows::new_window(app);
        },
    },
    Step {
        at_ms: 6500,
        name: "two links + an HTML file while a second window is in front",
        run: |app| {
            let w = fw(app);
            note("second", &w.label);
            note("second_tabs", w.tabs.len());
            let dir = super::home().join("foxlite-selftest");
            let _ = std::fs::create_dir_all(&dir);
            let file = dir.join("page.html");
            let _ = std::fs::write(
                &file,
                "<!doctype html><title>Foxlite file test</title><p>local file</p>",
            );
            send_url_event("https://example.org/?second=1");
            if let Ok(u) = url::Url::from_file_path(&file) {
                note("file_url", &u);
                send_url_event(u.as_str());
            }
            // Not opened: other schemes are refused.
            incoming::opened(app, vec!["javascript:alert(1)".parse().unwrap()]);
        },
    },
    Step {
        at_ms: 10000,
        name: "check links went to the focused (second) window",
        run: |app| {
            let second = noted("second");
            let before: usize = noted("second_tabs").parse().unwrap_or(0);
            let st = state::lock(app);
            let main_tabs = st.win("main").map_or(0, |w| w.tabs.len());
            let w = st.win(&second).cloned().unwrap_or_default();
            drop(st);
            let urls: Vec<String> = w.tabs.iter().map(|t| t.url.clone()).collect();
            let file = noted("file_url");
            check(
                "links open in the focused window, not the first one",
                second != "main" && w.tabs.len() == before + 2 && main_tabs > 0,
                format!("{second}: {urls:?}"),
            );
            let file_tab = w.tabs.iter().find(|t| t.url == file);
            check(
                "an HTML file opens in a tab",
                file_tab.is_some_and(|t| t.title == "Foxlite file test")
                    && w.tabs.get(w.active).is_some_and(|t| t.url == file),
                format!("{:?}", file_tab.map(|t| (&t.url, &t.title))),
            );
            check(
                "other schemes are refused",
                !urls.iter().any(|u| u.starts_with("javascript")),
                format!("{urls:?}"),
            );
            crate::windows::close_window(app, &second);
        },
    },
    // ---- shortcuts ------------------------------------------------------
    Step {
        at_ms: 11500,
        name: "rebind New Tab to ⌥⌘K",
        run: |app| {
            focus_window(app, "main");
            let taken = shortcuts::set_shortcut(
                app.clone(),
                "new-tab".into(),
                "CmdOrCtrl+KeyW".into(),
                false,
            );
            let reserved = shortcuts::set_shortcut(
                app.clone(),
                "new-tab".into(),
                "CmdOrCtrl+KeyC".into(),
                false,
            );
            let j = |r: &shortcuts::SetResult| serde_json::to_string(r).unwrap_or_default();
            check(
                "a combination in use or reserved is refused",
                j(&taken).contains("\"ok\":false")
                    && j(&taken).contains("close-tab")
                    && j(&reserved).contains(if cfg!(windows) {
                        "reserved by Windows (Copy)"
                    } else {
                        "reserved by macOS (Copy)"
                    }),
                format!("{} / {}", j(&taken), j(&reserved)),
            );
            let ok = shortcuts::set_shortcut(
                app.clone(),
                "new-tab".into(),
                "Alt+CmdOrCtrl+KeyK".into(),
                false,
            );
            check(
                "New Tab rebound",
                j(&ok).contains("\"ok\":true") && binding(app, "new-tab") == keys("⌥⌘K"),
                j(&ok),
            );
            note("n0", tab_count(app));
        },
    },
    Step {
        at_ms: 12500,
        name: "press ⌥⌘K",
        run: |app| send_key(app, 10, VK_K, ALT_CMD, "k"),
    },
    Step {
        at_ms: 13500,
        name: "check ⌥⌘K, press ⌘T",
        run: |app| {
            let n0: usize = noted("n0").parse().unwrap_or(0);
            let n = tab_count(app);
            check(
                "the rebound shortcut fires its action",
                n == n0 + 1,
                format!("{n0} → {n} tabs"),
            );
            note("n1", n);
            chrome_title(
                app,
                "newtab",
                "New tab (⌥⌘K)",
                "the chrome tooltip names the new shortcut",
            );
            send_key(app, 10, VK_T, shortcuts::NS_CMD, "t");
        },
    },
    Step {
        at_ms: 14500,
        name: "check ⌘T did nothing; open Settings",
        run: |app| {
            let n1: usize = noted("n1").parse().unwrap_or(0);
            let n = tab_count(app);
            check(
                "the old combination no longer fires",
                n == n1,
                format!("{n1} → {n} tabs"),
            );
            tabs::open_internal(app, "settings.html");
        },
    },
    Step {
        at_ms: 17000,
        name: "settings: click the Reload row to record",
        run: |app| {
            note("captured", "");
            if let Some(v) = settings_tab(app) {
                let _ = v.eval_with_callback(
                    "(function(){var r=document.querySelector('.key[data-id=\"reload\"]');if(!r)return 'no row';r.click();return r.querySelector('kbd').textContent})()",
                    |r| crate::dbg_log!("selftest: reload row → {r}"),
                );
            }
        },
    },
    Step {
        at_ms: 18000,
        name: "press ⌥⌘K while recording",
        run: |app| {
            check(
                "the settings page started a recording",
                native::key_capture_active(),
                "",
            );
            // Default browser row, un-bundled debug binary: an honest hint,
            // no button. (On Windows any copy can be it.)
            let st = serde_json::to_value(incoming::default_browser_status()).unwrap_or_default();
            check(
                "an un-bundled build says it can't be the default browser",
                st["is_default"] == false
                    && st["bundled"] == cfg!(windows)
                    && st["hint"].as_str().is_some_and(|h| {
                        h.contains(if cfg!(windows) {
                            "Windows opens its settings"
                        } else {
                            "outside an app bundle"
                        })
                    }),
                &st,
            );
            if let Some(v) = settings_tab(app) {
                let _ = v.eval_with_callback(
                    "[document.getElementById('defbrowser-desc').textContent, document.getElementById('defbrowser-make').disabled]",
                    |r| {
                        let ok = if cfg!(windows) {
                            r.contains("Windows opens its settings") && r.ends_with("false]")
                        } else {
                            r.contains("development build") && r.ends_with("true]")
                        };
                        check("…and so does the Settings row", ok, r)
                    },
                );
                let _ = v.eval_with_callback(
                    "[document.getElementById('translate-provider').options.length, document.getElementById('translate-provider').value, document.getElementById('translate-desc').textContent.includes('translated into')]",
                    |r| check("Settings offers the translation services", r == "[2,\"google\",true]", r),
                );
            }
            note("n2", tab_count(app));
            send_key(app, 10, VK_K, ALT_CMD, "k");
        },
    },
    Step {
        at_ms: 19000,
        name: "check the key was recorded, not executed",
        run: |app| {
            let n2: usize = noted("n2").parse().unwrap_or(0);
            let n = tab_count(app);
            let captured = noted("captured");
            check(
                "pressing a live shortcut while recording records it instead of running it",
                n == n2
                    && captured.contains(&keys("⌥⌘K"))
                    && captured.contains("\"taken_by\":\"new-tab\"")
                    && !native::key_capture_active(),
                format!("{n2} → {n} tabs, captured {captured}"),
            );
            if let Some(v) = settings_tab(app) {
                let _ = v.eval_with_callback(
                    "document.getElementById('keys-status').textContent",
                    |r| {
                        check(
                            "the page flags the conflict",
                            r.contains("is used by") && r.contains("New Tab"),
                            r,
                        )
                    },
                );
                // "Use for “Reload”": New Tab gives ⌥⌘K up.
                let _ = v.eval("[...document.querySelectorAll('#keys-status button')].find(b=>b.textContent.startsWith('Use for')).click()");
            }
        },
    },
    Step {
        at_ms: 20000,
        name: "check the reassignment",
        run: |app| {
            check(
                "replacing moves the combination",
                binding(app, "reload") == keys("⌥⌘K") && binding(app, "new-tab") == "none",
                format!(
                    "reload {} new-tab {} ({:?})",
                    binding(app, "reload"),
                    binding(app, "new-tab"),
                    store::lock(app).settings.shortcuts
                ),
            );
            // The ⌃⇥ switcher follows "Show Next Tab".
            let r = shortcuts::set_shortcut(app.clone(), "next-tab".into(), SWITCH.0.into(), false);
            crate::dbg_log!(
                "selftest: next-tab → {}: {}",
                SWITCH.0,
                serde_json::to_string(&r).unwrap_or_default()
            );
            tabs::select_index(app, 0, false);
        },
    },
    Step {
        at_ms: 21000,
        name: "hold ⌃⌥, tap ⇥",
        run: |app| {
            note("before_switch", fw(app).active);
            let (_, key, held) = SWITCH;
            send_key(app, 12, 0x3A, held, ""); // ⌥ down (⌃ held)
            send_key(app, 10, key, held, "\t");
        },
    },
    Step {
        at_ms: 21600,
        name: "release ⌥",
        run: |app| {
            check(
                "the switcher opens on its new keys",
                fw(app).switcher.is_some(),
                format!("{:?}", fw(app).switcher),
            );
            send_key(app, 12, 0x3A, CTRL, ""); // ⌥ up, ⌃ still held (Windows: ⌃ up)
        },
    },
    Step {
        at_ms: 22200,
        name: "check the switch, press ⌃⇥",
        run: |app| {
            let before: usize = noted("before_switch").parse().unwrap_or(0);
            let w = fw(app);
            check(
                "releasing its modifier switches tabs",
                w.switcher.is_none() && w.active != before,
                format!("active {before} → {}", w.active),
            );
            send_key(app, 10, VK_TAB, CTRL, "\t");
        },
    },
    Step {
        at_ms: 22800,
        name: "check ⌃⇥ is free; reset all",
        run: |app| {
            check(
                "the old switcher keys are free",
                fw(app).switcher.is_none(),
                format!("{:?}", fw(app).switcher),
            );
            tabs::switcher_cancel(app);
            shortcuts::reset_shortcuts(app.clone(), None);
            note("n3", tab_count(app));
        },
    },
    Step {
        at_ms: 23500,
        name: "press ⌘T after reset",
        run: |app| send_key(app, 10, VK_T, shortcuts::NS_CMD, "t"),
    },
    Step {
        at_ms: 24500,
        name: "check reset",
        run: |app| {
            let n3: usize = noted("n3").parse().unwrap_or(0);
            let n = tab_count(app);
            check(
                "Reset all brings ⌘T back",
                n == n3 + 1 && store::lock(app).settings.shortcuts.is_empty(),
                format!("{n3} → {n} tabs"),
            );
            chrome_title(
                app,
                "newtab",
                "New tab (⌘T)",
                "the tooltip follows the reset",
            );
        },
    },
    // ---- translate ------------------------------------------------------
    Step {
        at_ms: 25500,
        name: "translate: eligible page",
        run: |app| {
            let Some(label) = label_of_url(app, "https://example.com/?incoming=1") else {
                check("translate: example.com tab", false, "missing");
                return;
            };
            let id = state::lock(app)
                .all_tabs()
                .find(|t| t.label() == label)
                .map(|t| t.id);
            if let Some(id) = id {
                tabs::select_tab(app, id);
            }
            let lang = translate::target_language(&translate::system_language());
            let want = format!(
                "https://translate.google.com/translate?sl=auto&tl={lang}&hl={lang}&u=https%3A%2F%2Fexample.com%2F%3Fincoming%3D1"
            );
            let got = translate::target_for(app, &active_url(app), false).map(|u| u.to_string());
            check(
                "Translate builds the service URL for the page in the system language",
                got.as_deref() == Some(want.as_str()),
                format!("{got:?}"),
            );
            store::lock(app).settings.translate_provider = "yandex".into();
            let y = translate::target_for(app, &active_url(app), false).map(|u| u.to_string());
            check(
                "…with the provider chosen in Settings",
                y.as_deref().is_some_and(|u| u.starts_with(
                    "https://translate.yandex.com/translate?url=https%3A%2F%2Fexample.com%2F%3Fincoming%3D1&lang="
                )),
                format!("{y:?}"),
            );
            store::lock(app).settings.translate_provider = "google".into();
            ask_for_menu(app, "https://example.com/?incoming=1");
        },
    },
    Step {
        at_ms: 26300,
        name: "translate: menu state, then translate",
        run: |app| {
            let label = label_of_url(app, "https://example.com/?incoming=1").unwrap_or_default();
            if let Some(v) = app.get_webview(&label) {
                let titles = native::context_menu_titles(&v);
                check(
                    "the page's right-click menu offers Translate Page",
                    titles.iter().any(|t| t == "Translate Page"),
                    format!("{titles:?}"),
                );
            }
            check(
                "View ▸ Translate Page is enabled on a web page",
                translate_enabled(app) == Some(true),
                format!("{:?}", translate_enabled(app)),
            );
            note(
                "translated_label",
                label_of_url(app, "https://example.com/?incoming=1").unwrap_or_default(),
            );
            crate::menu::handle(app, "translate");
        },
    },
    Step {
        at_ms: 27000,
        name: "translate: private tab",
        run: |app| {
            tabs::open_external_as(app, "https://example.com/?private=1".parse().unwrap(), true);
        },
    },
    Step {
        at_ms: 28500,
        name: "translate: the private page's menu",
        run: |app| ask_for_menu(app, "https://example.com/?private=1"),
    },
    Step {
        at_ms: 29000,
        name: "check private / internal pages",
        run: |app| {
            let url = active_url(app);
            check(
                "not for private tabs (menu disabled, no context item)",
                translate_enabled(app) == Some(false)
                    && translate::target_for(app, &url, true).is_none()
                    && app
                        .get_webview(
                            &label_of_url(app, "https://example.com/?private=1")
                                .unwrap_or_default(),
                        )
                        .is_some_and(|v| {
                            let titles = native::context_menu_titles(&v);
                            !titles.is_empty() && !titles.iter().any(|t| t == "Translate Page")
                        }),
                format!("{url} enabled={:?}", translate_enabled(app)),
            );
            tabs::open_internal(app, "settings.html");
        },
    },
    Step {
        at_ms: 30000,
        name: "check internal page; translated tab",
        run: |app| {
            check(
                "not for internal pages",
                translate_enabled(app) == Some(false),
                format!("{:?}", translate_enabled(app)),
            );
            let label = noted("translated_label");
            let url = state::lock(app)
                .all_tabs()
                .find(|t| t.label() == label)
                .map(|t| t.url.clone())
                .unwrap_or_default();
            check(
                "the page opened through the translation service, in the same tab",
                url.contains("translate.goog") || url.starts_with("https://translate.google.com/"),
                url,
            );
        },
    },
    // ---- update check (mock server) --------------------------------------
    Step {
        at_ms: 30500,
        name: "update: automatic check against the mock",
        run: |app| {
            if std::env::var_os("FOXLITE_UPDATE_URL").is_none() {
                crate::dbg_log!("CHECK update checks: SKIP (no FOXLITE_UPDATE_URL)");
                return;
            }
            {
                let mut s = store::lock(app);
                s.settings.check_updates = true;
                s.settings.update_checked_at = 0;
                s.settings.update_latest = None;
            }
            update::tick(app);
            let first = store::lock(app).settings.update_checked_at;
            // Due again right away? No: once a day.
            update::tick(app);
            note("checked_at", first);
            check(
                "the check starts once, stamped",
                first > 0 && store::lock(app).settings.update_checked_at == first,
                first,
            );
        },
    },
    Step {
        at_ms: 32500,
        name: "update: indicator",
        run: |app| {
            if std::env::var_os("FOXLITE_UPDATE_URL").is_none() {
                return;
            }
            let st = serde_json::to_value(update::status(app)).unwrap_or_default();
            check(
                "the mock feed's newest release is offered",
                st["available"] == true
                    && st["latest"]["version"] == "0.3.0"
                    && st["latest"]["dmg"]
                        .as_str()
                        .is_some_and(|d| d.ends_with(INSTALLER)),
                &st,
            );
            // (On Windows the items' texts go with the menu.)
            let menu = crate::menu::build_popup(app, &[]).ok();
            let popup = menu
                .as_ref()
                .and_then(|m| m.items().ok())
                .unwrap_or_default()
                .into_iter()
                .filter_map(|i| i.as_menuitem().and_then(|i| i.text().ok()))
                .collect::<Vec<_>>();
            check(
                "☰ menu shows Update Available",
                popup
                    .first()
                    .is_some_and(|t| t == "Update Available (0.3.0)…"),
                format!("{popup:?}"),
            );
            if let Some(v) = app.get_webview("chrome") {
                let _ = v.eval_with_callback(
                    "[document.getElementById('menu').classList.contains('has-update'), document.getElementById('menu').title]",
                    |r| check("☰ button carries the update dot", r.starts_with("[true"), r),
                );
            }
            if let Some(v) = settings_tab(app) {
                let _ = v.eval_with_callback(
                    "[document.getElementById('upd-label').textContent, document.getElementById('upd-download').hidden]",
                    |r| check("About shows it with a Download button", r.contains("0.3.0 is available") && r.contains("false"), r),
                );
                let _ = update::download_update(app.clone(), v);
            }
        },
    },
    // (Windows doesn't know the mock's installer.)
    #[cfg(windows)]
    Step {
        at_ms: 39000,
        name: "update: keep the installer",
        run: |app| {
            if std::env::var_os("FOXLITE_UPDATE_URL").is_none() {
                return;
            }
            let held = crate::win::dialogs::up_for(crate::win::downloads::HELD);
            let state = crate::downloads::list(app)
                .iter()
                .find(|d| d.url.ends_with(INSTALLER))
                .map(|d| d.state.clone());
            check(
                "a program Windows doesn't know: Foxlite asks",
                held && state.as_deref() == Some("active"),
                format!("{held} {state:?}"),
            );
            crate::win::dialogs::press(crate::win::downloads::HELD, true);
        },
    },
    Step {
        at_ms: if cfg!(windows) { 41000 } else { 35000 },
        name: "update: DMG through the download manager; failing feed",
        run: |app| {
            if std::env::var_os("FOXLITE_UPDATE_URL").is_none() {
                return;
            }
            let dl = crate::downloads::list(app);
            let rec = dl.iter().find(|d| d.url.ends_with(INSTALLER));
            check(
                "Download fetches the DMG with the download manager",
                rec.is_some_and(|d| d.state == "done" && std::path::Path::new(&d.path).is_file()),
                format!("{:?}", rec.map(|d| (&d.url, &d.state, &d.path))),
            );
            // A broken feed: silent, keeps what was found, says so in About.
            let base = std::env::var("FOXLITE_UPDATE_URL").unwrap_or_default();
            std::env::set_var("FOXLITE_UPDATE_URL", format!("{base}.missing"));
            update::start(app);
        },
    },
    Step {
        at_ms: if cfg!(windows) { 43000 } else { 37000 },
        name: "update: check failure",
        run: |app| {
            if std::env::var_os("FOXLITE_UPDATE_URL").is_none() {
                return;
            }
            let st = serde_json::to_value(update::status(app)).unwrap_or_default();
            check(
                "a failed check only reports in About and keeps the last result",
                st["error"].as_str().is_some_and(|e| e.contains("404")) && st["available"] == true,
                &st,
            );
        },
    },
    Step {
        at_ms: if cfg!(windows) { 44000 } else { 38000 },
        name: "settings back, quit",
        run: |app| {
            restore_settings(app);
            crate::dbg_log!("SYSTEM SELFTEST FINISHED");
            app.exit(0);
        },
    },
];

/// `FOXLITE_SELFTEST=coldlink`, for a bundled build launched by
/// `open -a Foxlite.app <url>`: the link that launched the app is open —
/// after the restored session with "restore tabs", in place of the home tab
/// without — and a second `open -a` while running (`FOXLITE_EXPECT_URL2`,
/// sent by the script after ~4 s) lands in a new front tab.
pub const COLD_STEPS: &[Step] = &[
    Step {
        at_ms: 3500,
        name: "the launching link",
        run: |app| {
            let want = std::env::var("FOXLITE_EXPECT_URL").unwrap_or_default();
            let w = fw(app);
            let urls: Vec<String> = w.tabs.iter().map(|t| t.url.clone()).collect();
            let active = w
                .tabs
                .get(w.active)
                .map(|t| t.url.clone())
                .unwrap_or_default();
            check(
                "the link that launched Foxlite is the active tab",
                !want.is_empty() && active.starts_with(&want),
                format!("active {active}, tabs {urls:?}"),
            );
            if store::lock(app).settings.startup == "restore" {
                check(
                    "…added after the restored session",
                    urls.len() >= 3 && urls.last().is_some_and(|u| u.starts_with(&want)),
                    format!("{urls:?}"),
                );
            } else {
                check(
                    "…in place of the startup home tab",
                    urls.len() == 1,
                    format!("{urls:?}"),
                );
            }
            note("cold_tabs", urls.len());
            // Read-only: never asks macOS to change anything.
            let st = serde_json::to_value(incoming::default_browser_status()).unwrap_or_default();
            check(
                "a bundled build can be made the default browser",
                st["bundled"] == true && (st["hint"] == "" || cfg!(windows)),
                &st,
            );
        },
    },
    Step {
        at_ms: 9000,
        name: "a link while running",
        run: |app| {
            let want = std::env::var("FOXLITE_EXPECT_URL2").unwrap_or_default();
            let before: usize = noted("cold_tabs").parse().unwrap_or(0);
            let w = fw(app);
            let active = w
                .tabs
                .get(w.active)
                .map(|t| t.url.clone())
                .unwrap_or_default();
            check(
                "a link sent while running opens in a new front tab",
                !want.is_empty() && active.starts_with(&want) && w.tabs.len() == before + 1,
                format!("active {active}, {} tabs (was {before})", w.tabs.len()),
            );
        },
    },
    Step {
        at_ms: 9500,
        name: "quit",
        run: |app| {
            crate::dbg_log!("COLDLINK SELFTEST FINISHED");
            app.exit(0);
        },
    },
];
