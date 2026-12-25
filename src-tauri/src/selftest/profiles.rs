//! `FOXLITE_SELFTEST=profiles` (debug builds): two profiles on the real
//! engine. Logs `CHECK <name>: OK|FAIL (…)`. Run with a scratch HOME
//! (`HOME=<s> CFFIXED_USER_HOME=<s>`); it opens a few example.com tabs and a
//! second window, and quits by itself.
//!
//! What it covers: every webview of a window (chrome, tabs) on its profile's
//! data store and private tabs on none; a cookie set in one profile missing
//! in the other; history, suggestions and ⇧⌘T kept apart; a tab refused by
//! another profile's window; tearing off keeps the profile; the badge; and
//! deleting the profile from its own window (windows, history and the store
//! queued for removal).
//!
//! Run it a second time with the same HOME for what only a launch can show:
//! the log's "deleted profile's data store removed: true".

use std::sync::atomic::{AtomicU64, Ordering};

use tauri::{AppHandle, Manager};

use super::{check, fw, Step};
use crate::native::{store_of, StoreKind};
use crate::profiles::{self, DEFAULT};
use crate::{state, store, tabs, windows};

/// The profile the first step adds.
static WORK: AtomicU64 = AtomicU64::new(0);

fn work() -> u64 {
    WORK.load(Ordering::SeqCst)
}

fn stores(app: &AppHandle, label: &str) -> Option<StoreKind> {
    app.get_webview(label).map(|v| store_of(&v))
}

/// Run `js` in the focused window's active tab and check its (JSON) result.
fn page(
    app: &AppHandle,
    name: &'static str,
    js: &str,
    want: impl Fn(&str) -> bool + Send + 'static,
) {
    let label = fw(app).active_tab().map(|t| t.label()).unwrap_or_default();
    match app.get_webview(&label) {
        Some(v) => {
            let _ = v.eval_with_callback(js, move |r| check(name, want(&r), &r));
        }
        None => check(name, false, "no active tab"),
    }
}

fn badge(app: &AppHandle, name: &'static str, want: &'static str) {
    if let Some(v) = app.get_webview(&tabs::focused_chrome_label(app)) {
        let _ = v.eval_with_callback(
            "(b=>b.hidden?'none':b.textContent.trim())(document.getElementById('profile-badge'))",
            move |r| check(name, r.trim_matches('"') == want, &r),
        );
    }
}

fn visited(app: &AppHandle, profile: u64) -> Vec<String> {
    let page = store::lock(app).history_page(profile, 0, 50, "");
    page.entries.into_iter().map(|e| e.url).collect()
}

pub const STEPS: &[Step] = &[
    Step {
        at_ms: 2500,
        name: "one profile: no badge; then add one",
        run: |app| {
            check("profiles are available", profiles::available(), "");
            badge(app, "no badge with one profile", "none");
            tabs::open_external(app, "https://example.com/?personal".parse().unwrap());
            let id = profiles::add_profile(app.clone(), "Work".into());
            check("a profile was added", id.is_some(), format!("{id:?}"));
            WORK.store(id.unwrap_or_default(), Ordering::SeqCst);
        },
    },
    Step {
        at_ms: 5500,
        name: "sign in to the first profile, open a window in the second",
        run: |app| {
            badge(app, "the badge names the built-in profile", "Personal");
            page(
                app,
                "a cookie set in Personal",
                "document.cookie='who=personal; path=/; max-age=3600'; document.cookie",
                |r| r.contains("who=personal"),
            );
            profiles::open_profile(app.clone(), work());
        },
    },
    Step {
        at_ms: 7500,
        name: "a page in the second profile",
        run: |app| {
            check(
                "the new window is in front, in Work",
                fw(app).profile == work() && state::lock(app).windows.len() == 2,
                fw(app).profile,
            );
            tabs::open_external(app, "https://example.com/?work".parse().unwrap());
        },
    },
    Step {
        at_ms: 10500,
        name: "stores, cookies, history and suggestions are apart",
        run: |app| {
            badge(app, "the badge names Work", "Work");
            page(
                app,
                "Work doesn't see Personal's cookie",
                "document.cookie",
                |r| !r.contains("who="),
            );
            let want = store::lock(app).profiles.get(work()).and_then(|p| p.store);
            check("Work has a store of its own", want.is_some(), "");
            let windows = state::lock(app).windows.clone();
            for w in &windows {
                let kind = StoreKind {
                    private: false,
                    id: if w.profile == work() { want } else { None },
                };
                let mut labels = vec![w.chrome.clone()];
                labels.extend(w.tabs.iter().map(|t| t.label()));
                for label in labels {
                    // A sleeping tab has no webview.
                    if let Some(k) = stores(app, &label) {
                        check(
                            "a webview uses its window's store",
                            k == kind,
                            format!("{label}: {k:?}"),
                        );
                    }
                }
            }
            let (personal, mine) = (visited(app, DEFAULT), visited(app, work()));
            check(
                "history is apart",
                personal.iter().any(|u| u.ends_with("?personal"))
                    && !personal.iter().any(|u| u.ends_with("?work"))
                    && mine.iter().any(|u| u.ends_with("?work"))
                    && !mine.iter().any(|u| u.ends_with("?personal")),
                format!("{personal:?} | {mine:?}"),
            );
            let hints = store::lock(app).suggestions(work(), "personal", 8);
            check(
                "no suggestion from the other profile",
                hints.is_empty(),
                format!("{hints:?}"),
            );
            tabs::open_external_as(app, "https://example.com/".parse().unwrap(), true);
        },
    },
    Step {
        at_ms: 13000,
        name: "private tab; a tab refused by the other window",
        run: |app| {
            let w = fw(app);
            let private = w.active_tab().map(|t| (t.id, t.label()));
            let kind = private.as_ref().and_then(|(_, l)| stores(app, l));
            check(
                "a private tab has a temporary store",
                kind.is_some_and(|k| k.private && k.id.is_none()),
                format!("{kind:?}"),
            );
            if let Some((id, _)) = private {
                tabs::close_tab_now(app, id);
            }
            let tab = fw(app).tabs.last().map(|t| t.id).unwrap_or_default();
            let home = state::lock(app).window_of(tab);
            windows::adopt_unit(app, tab, state::MAIN_WINDOW, None, None);
            check(
                "a Work tab doesn't move into a Personal window",
                state::lock(app).window_of(tab) == home,
                format!("{home:?}"),
            );
            windows::move_tab_to_new_window(app, tab);
            let st = state::lock(app);
            let now = st.window_of(tab);
            check(
                "moved to a new window, it stays in Work",
                now != home
                    && now
                        .as_deref()
                        .and_then(|l| st.win(l))
                        .is_some_and(|w| w.profile == work()),
                format!("{now:?}"),
            );
        },
    },
    Step {
        at_ms: 15000,
        name: "a closed Work tab doesn't come back in Personal",
        run: |app| {
            tabs::open_external(app, "https://example.com/?closed".parse().unwrap());
        },
    },
    Step {
        at_ms: 17500,
        name: "close it, reopen from Personal",
        run: |app| {
            if let Some(t) = fw(app).active_tab().map(|t| t.id) {
                tabs::close_tab_now(app, t);
            }
            profiles::switch_to(app, DEFAULT);
        },
    },
    Step {
        at_ms: 19000,
        name: "reopen",
        run: |app| {
            let n = fw(app).tabs.len();
            check("Personal is in front", fw(app).profile == DEFAULT, "");
            tabs::reopen_closed(app);
            check(
                "⇧⌘T in Personal leaves Work's tab alone",
                fw(app).tabs.len() == n,
                format!("{n} → {}", fw(app).tabs.len()),
            );
            profiles::switch_to(app, work());
        },
    },
    Step {
        at_ms: 20500,
        name: "delete Work from its own window",
        run: |app| {
            check("Work is in front", fw(app).profile == work(), "");
            let ok = profiles::delete_profile(app.clone(), work());
            check("deleted", ok, "");
        },
    },
    Step {
        at_ms: 23000,
        name: "nothing of it is left",
        run: |app| {
            let (left, front) = {
                let st = state::lock(app);
                let left: Vec<u64> = st.windows.iter().map(|w| w.profile).collect();
                (left, st.focused().map(|w| w.profile))
            };
            check(
                "only Personal's window is open, and in front",
                left == [DEFAULT] && front == Some(DEFAULT),
                format!("{left:?}"),
            );
            check(
                "its history is gone, Personal's isn't",
                visited(app, work()).is_empty() && !visited(app, DEFAULT).is_empty(),
                "",
            );
            let pending = store::lock(app).profiles.pending().len();
            check("its store is queued for removal", pending == 1, pending);
            badge(app, "no badge again", "none");
            page(
                app,
                "Personal is still signed in",
                "location.host+' '+document.cookie",
                |r| !r.contains("example.com") || r.contains("who=personal"),
            );
        },
    },
    Step {
        at_ms: 24500,
        name: "quit",
        run: |app| {
            crate::dbg_log!("PROFILES SELFTEST FINISHED");
            app.exit(0);
        },
    },
];
