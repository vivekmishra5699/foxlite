//! Getting back to what was open: History ▸ Reopen Last Session and Recently
//! Closed, and the list behind the Back and Forward buttons.
//!
//! `session.json` holds the windows that are open now and, apart from them,
//! those of the session before (`Store::last_session`). A launch moves the
//! first to the second — but only a session with a website in it: starting
//! Foxlite and quitting it again doesn't cost the older one. The file also
//! says whether Foxlite is still running; if it says so at a launch, Foxlite
//! crashed or was forced to quit, and the window offers the session back.
//!
//! Closed tabs are kept in memory only, per profile, and never private ones
//! (`BrowserState::remember_closed`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use tauri::menu::{MenuItem, MenuItemKind, Submenu, SubmenuBuilder};
use tauri::{AppHandle, LogicalPosition, Manager};

use crate::store::{self, Dirty, SessionWindow};
use crate::{menu, native, profiles, state, tabs, url_util, windows};

/// History ▸ Reopen Last Session.
pub const MENU_SESSION: &str = "reopen-session";
/// History ▸ Recently Closed, and its items: `closed-<tab id>`.
const MENU_CLOSED: &str = "closed-tabs";
const CLOSED_ITEM: &str = "closed-";
/// How many closed tabs the menu lists.
const CLOSED_LISTED: usize = 10;
/// The page list of Back and Forward: `go-back-<n>`, `go-forward-<n>`.
const GO_ITEM: &str = "go-";
const PAGES_LISTED: usize = 15;

// ---- the last session ---------------------------------------------------------

/// Foxlite didn't get to quit last time: the first window that asks says so.
static OFFER: AtomicBool = AtomicBool::new(false);

/// Is there anything in it one would want back?
fn worth_keeping(session: &[SessionWindow]) -> bool {
    session
        .iter()
        .flat_map(|w| &w.tabs)
        .any(|t| !t.url.is_empty())
}

/// What a launch keeps as the last session, given the one that `ended`, the
/// one before it, and whether the ended one is being `restored` anyway.
fn kept(ended: &[SessionWindow], before: Vec<SessionWindow>, restored: bool) -> Vec<SessionWindow> {
    if !worth_keeping(ended) {
        before
    } else if restored {
        Vec::new()
    } else {
        ended.to_vec()
    }
}

/// Before the startup windows open. `ended`: the windows of the session that
/// ended; `restored`: they are about to come back by themselves.
pub fn at_launch(app: &AppHandle, ended: &[SessionWindow], restored: bool) {
    {
        let mut s = store::lock(app);
        let before = std::mem::take(&mut s.last_session);
        // "Clear history when Foxlite quits" goes for a crash too.
        if !s.settings.clear_on_exit_history {
            s.last_session = kept(ended, before, restored);
            let offer = s.crashed && !restored && worth_keeping(ended);
            OFFER.store(offer, Ordering::Release);
        }
        s.running = true;
    }
    store::touch(app, Dirty::Session);
}

/// Foxlite quits (the store is written right after).
pub fn on_exit(app: &AppHandle) {
    let was = std::mem::take(&mut store::lock(app).running);
    if was {
        store::touch(app, Dirty::Session);
    }
}

/// The chrome is up: should it offer the last session? Once, after a crash.
#[tauri::command]
pub fn last_session_offered(app: AppHandle) -> bool {
    OFFER.swap(false, Ordering::AcqRel) && !store::lock(&app).last_session.is_empty()
}

#[tauri::command]
pub fn reopen_last_session(app: AppHandle) {
    reopen_session(&app);
}

/// Open the windows of the last session again, tabs asleep as at a launch
/// with "restore tabs". A window with nothing but an untouched New Tab page
/// makes room for them.
pub fn reopen_session(app: &AppHandle) {
    tabs::defer_main(app, |app| {
        let session = std::mem::take(&mut store::lock(app).last_session);
        store::touch(app, Dirty::Session);
        let mut open = Vec::new();
        for w in session {
            // (A profile may be gone since.)
            if !w.tabs.is_empty() && profiles::resolve(app, w.profile).is_some() {
                open.push(w);
            }
        }
        if !open.is_empty() {
            let empty = {
                let state = state::lock(app);
                let front = state.focused().filter(|w| w.untouched());
                front.map(|w| w.label.clone())
            };
            for w in open {
                windows::restore_window(app, w);
            }
            if let Some(empty) = empty {
                windows::close_window(app, &empty);
            }
        }
        sync_menu(app);
    });
}

/// Window `win` closes: its tabs are closed tabs, the one in front the last.
pub fn window_closes(app: &AppHandle, win: &str) {
    let (profile, mut tabs) = {
        let state = state::lock(app);
        let Some(w) = state.win(win) else { return };
        let active = w.active_tab().map(|t| t.id);
        let mut tabs: Vec<state::Tab> = w.tabs.iter().filter(|t| !t.is_blank()).cloned().collect();
        tabs.sort_by_key(|t| Some(t.id) == active);
        (w.profile, tabs)
    };
    for t in &mut tabs {
        // (One that is asleep has its history already.)
        t.slept = tabs::keep_state(app, t.id).or(t.slept.take());
    }
    let mut state = state::lock(app);
    for t in &tabs {
        state.remember_closed(t, profile);
    }
}

// ---- History menu --------------------------------------------------------------

/// What the History menu can bring back.
#[derive(Clone, PartialEq, Default)]
struct Offered {
    /// Closed tabs, the last one first: (id, title).
    closed: Vec<(usize, String)>,
    session: bool,
}

/// What the menu shows now (None: just built, empty).
static SHOWN: Mutex<Option<Offered>> = Mutex::new(None);

/// The two items of the History menu (filled by `sync_menu`).
pub fn closed_menu(app: &AppHandle) -> tauri::Result<Submenu<tauri::Wry>> {
    SubmenuBuilder::with_id(app, MENU_CLOSED, "Recently Closed")
        .enabled(false)
        .build()
}

/// The same for a menu made to be shown now (☰ on Windows).
pub fn add_closed<'a>(
    app: &'a AppHandle,
    mut history: SubmenuBuilder<'a, tauri::Wry, AppHandle>,
) -> tauri::Result<SubmenuBuilder<'a, tauri::Wry, AppHandle>> {
    let now = offered(app);
    let session = MenuItem::with_id(
        app,
        MENU_SESSION,
        "Reopen Last Session",
        now.session,
        None::<&str>,
    )?;
    history = history.item(&session);
    if !now.closed.is_empty() {
        history = history.separator();
    }
    for (id, title) in &now.closed {
        history = history.item(&menu_item(app, &format!("{CLOSED_ITEM}{id}"), title)?);
    }
    Ok(history)
}

/// The menu bar was built afresh.
pub fn menu_rebuilt(app: &AppHandle) {
    *SHOWN.lock().unwrap_or_else(|e| e.into_inner()) = None;
    sync_menu(app);
}

/// How the last tabs closed in windows of `profile` are listed.
fn listed(closed: &[state::ClosedTab], profile: u64) -> Vec<(usize, String)> {
    closed
        .iter()
        .rev()
        .filter(|c| c.profile == profile)
        .filter_map(|c| {
            let title = match (c.url.as_str(), c.page.as_str()) {
                ("", "" | url_util::NEW_TAB_PAGE) => return None,
                ("", _) => c.title.clone(),
                (url, _) => title_or_address(&c.title, url),
            };
            Some((c.id, title))
        })
        .take(CLOSED_LISTED)
        .collect()
}

/// A page in a menu: its title, or its address when it has none.
fn title_or_address(title: &str, url: &str) -> String {
    let title = title.trim();
    if title.is_empty() {
        url_util::without_login(url).into_owned()
    } else {
        title.to_string()
    }
}

/// What can be brought back in the front window now.
fn offered(app: &AppHandle) -> Offered {
    let closed = {
        let state = state::lock(app);
        let profile = state.focused().map(|w| w.profile);
        profile.map_or(Vec::new(), |p| listed(&state.recently_closed, p))
    };
    let session = worth_keeping(&store::lock(app).last_session);
    Offered { closed, session }
}

/// Keep the History menu in step with what can be brought back in the front
/// window. Called with every state push, so it does nothing when nothing
/// changed.
pub fn sync_menu(app: &AppHandle) {
    if crate::webapp::active() {
        return;
    }
    let now = offered(app);
    {
        let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
        if shown.as_ref() == Some(&now) {
            return;
        }
        *shown = Some(now.clone());
    }
    let Some(bar) = app.menu() else { return };
    for kind in bar.items().unwrap_or_default() {
        let MenuItemKind::Submenu(sub) = kind else {
            continue;
        };
        for kind in sub.items().unwrap_or_default() {
            match kind {
                MenuItemKind::MenuItem(i) if i.id() == MENU_SESSION => {
                    let _ = i.set_enabled(now.session);
                }
                MenuItemKind::Submenu(s) if s.id() == MENU_CLOSED => {
                    let _ = fill(app, &s, &now.closed);
                }
                _ => {}
            }
        }
    }
}

fn fill(
    app: &AppHandle,
    menu: &Submenu<tauri::Wry>,
    closed: &[(usize, String)],
) -> tauri::Result<()> {
    while menu.remove_at(0)?.is_some() {}
    for (id, title) in closed {
        menu.append(&menu_item(app, &format!("{CLOSED_ITEM}{id}"), title)?)?;
    }
    menu.set_enabled(!closed.is_empty())
}

fn menu_item(app: &AppHandle, id: &str, title: &str) -> tauri::Result<MenuItem<tauri::Wry>> {
    MenuItem::with_id(app, id, menu::page_name(title), true, None::<&str>)
}

/// Menu items of this module. Was `id` one?
pub fn handle_menu(app: &AppHandle, id: &str) -> bool {
    if id == MENU_SESSION {
        reopen_session(app);
    } else if let Some(tab) = id.strip_prefix(CLOSED_ITEM).and_then(|n| n.parse().ok()) {
        tabs::reopen_closed_tab(app, tab);
    } else if let Some((forward, n)) = page_item(id) {
        go_to(app, forward, n);
    } else {
        return false;
    }
    true
}

// ---- the pages behind Back and Forward -------------------------------------------

/// The list on screen: whose it is, which way, and its addresses.
struct Pages {
    tab: String,
    forward: bool,
    urls: Vec<String>,
}

static PAGES: Mutex<Option<Pages>> = Mutex::new(None);

/// `go-back-3` → (false, 3).
fn page_item(id: &str) -> Option<(bool, usize)> {
    let (way, n) = id.strip_prefix(GO_ITEM)?.split_once('-')?;
    let forward = match way {
        "back" => false,
        "forward" => true,
        _ => return None,
    };
    Some((forward, n.parse().ok()?))
}

/// Right-click, or press and hold, on Back or Forward: the pages it goes to,
/// the nearest first, at (`x`, `y`) of the window.
#[tauri::command]
pub fn show_page_list(app: AppHandle, webview: tauri::Webview, forward: bool, x: f64, y: f64) {
    windows::focus_from(&app, &webview);
    let tab = state::lock(&app).active_tab().map(|t| t.label());
    let view = tab.and_then(|t| app.get_webview(&t));
    let Some(view) = view else { return };
    let mut pages = native::page_list(&view, forward);
    pages.truncate(PAGES_LISTED);
    if pages.is_empty() {
        return;
    }
    let way = if forward { "forward" } else { "back" };
    let items: tauri::Result<Vec<_>> = pages
        .iter()
        .enumerate()
        .map(|(n, (title, url))| {
            let id = format!("{GO_ITEM}{way}-{n}");
            menu_item(&app, &id, &title_or_address(title, url))
        })
        .collect();
    let Ok(items) = items else { return };
    let mut b = tauri::menu::MenuBuilder::new(&app);
    for item in &items {
        b = b.item(item);
    }
    let Ok(menu) = b.build() else { return };
    *PAGES.lock().unwrap_or_else(|e| e.into_inner()) = Some(Pages {
        tab: view.label().to_string(),
        forward,
        urls: pages.into_iter().map(|(_, url)| url).collect(),
    });
    let _ = webview
        .window()
        .popup_menu_at(&menu, LogicalPosition::new(x, y));
}

/// Page `n` of the list was picked. (The tab may have gone on by itself while
/// the menu was open: then that place in its list is another page's, and
/// nothing happens.)
fn go_to(app: &AppHandle, forward: bool, n: usize) {
    let pages = PAGES.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(pages) = pages.filter(|p| p.forward == forward) else {
        return;
    };
    let view = app.get_webview(&pages.tab);
    if let (Some(view), Some(url)) = (view, pages.urls.into_iter().nth(n)) {
        native::go_to_page(&view, forward, n, url);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ClosedTab;
    use crate::store::SessionTab;

    fn window(urls: &[&str]) -> SessionWindow {
        SessionWindow {
            tabs: urls
                .iter()
                .map(|u| SessionTab {
                    url: u.to_string(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn an_empty_session_does_not_replace_the_last_one() {
        let work = vec![window(&["https://a.example/", ""])];
        let older = vec![window(&["https://old.example/"])];
        // Started, looked at the New Tab page, quit: the older one stays.
        assert!(kept(&[window(&[""])], older.clone(), false) == older);
        assert!(kept(&[], older.clone(), true) == older);
        assert!(kept(&work, older.clone(), false) == work);
        // Coming back by itself: nothing left to offer.
        assert!(kept(&work, older, true).is_empty());
    }

    #[test]
    fn closed_tabs_are_listed_newest_first_and_per_profile() {
        let closed = |id: usize, url: &str, page: &str, title: &str, profile| ClosedTab {
            id,
            url: url.into(),
            title: title.into(),
            page: page.into(),
            group: None,
            profile,
            slept: None,
        };
        let mut all = vec![
            closed(1, "https://a.example/", "", "A", 0),
            closed(2, "https://b.example/", "", "Work", 7),
            closed(3, "", url_util::NEW_TAB_PAGE, "New Tab", 0),
            closed(4, "", "settings.html", "Settings", 0),
            closed(5, "https://me:pw@c.example/x", "", " ", 0),
        ];
        let names = |l: Vec<(usize, String)>| l.into_iter().map(|(_, t)| t).collect::<Vec<_>>();
        assert_eq!(
            names(listed(&all, 0)),
            ["https://c.example/x", "Settings", "A"]
        );
        assert_eq!(listed(&all, 7), [(2, "Work".to_string())]);
        all.extend((10..40).map(|i| closed(i, "https://n.example/", "", "N", 0)));
        let ids: Vec<usize> = listed(&all, 0).into_iter().map(|(id, _)| id).collect();
        assert_eq!(ids, (30..40).rev().collect::<Vec<_>>());
    }

    #[test]
    fn page_items_name_a_way_and_a_place() {
        assert_eq!(page_item("go-back-0"), Some((false, 0)));
        assert_eq!(page_item("go-forward-14"), Some((true, 14)));
        for no in ["go-back-", "go-up-1", "back", "go-back"] {
            assert_eq!(page_item(no), None, "{no}");
        }
    }
}
