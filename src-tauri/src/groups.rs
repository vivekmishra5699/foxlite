//! Tab groups: named, coloured runs of tabs with a chip in front. The model
//! and its rules (contiguity, pinned / split interplay, moves) are pure
//! functions in `strip.rs`; this is the controller — menus, drag and drop,
//! collapsing, and the chrome's inline name editor.
//!
//! Decisions:
//! - A tab is in at most one group; a split pair joins and leaves a group
//!   as one; pinned tabs are never grouped (pinning leaves the group).
//! - A new tab opened from a grouped tab (a link, "Open Link in Split
//!   View", a duplicate) joins the group next to its opener; ⌘T opens at
//!   the end of the strip, outside any group.
//! - Collapsing the group that holds the active tab first selects the
//!   nearest tab outside it (a new tab when there is none). Tabs in a
//!   collapsed group keep running and are slept by the memory saver like any
//!   background tab; picking one (⌘1…9, tab search, the switcher) opens the
//!   group again.
//! - Groups are saved with the session; dragging a tab to another window
//!   takes it out of its group, "Move Group to New Window" (or dragging the
//!   chip out) moves the whole group. "Reopen Closed Tab" puts a tab back
//!   into its group when that group is still open.
//! - Not in an installed web app's window.

use tauri::{AppHandle, Emitter, LogicalPosition, Manager};

use crate::{layout, menu, state, tabs, url_util};

/// Is `id` a tab of an ordinary browser window (not a web app's)?
fn allowed(app: &AppHandle, id: usize) -> bool {
    state::lock(app)
        .windows
        .iter()
        .find(|w| w.index_of(id).is_some())
        .is_some_and(|w| !w.app_mode)
}

/// The window holding group `gid` (label, chrome label).
fn window_of_group(app: &AppHandle, gid: u64) -> Option<(String, String)> {
    state::lock(app)
        .windows
        .iter()
        .find(|w| w.group(gid).is_some())
        .map(|w| (w.label.clone(), w.chrome.clone()))
}

/// Push the change to the chrome (and the session) and fix up what shows.
fn changed(app: &AppHandle) {
    layout::relayout(app);
    tabs::emit_current(app);
}

/// "Add to Group ▸ New Group…" (tab menu) / Window ▸ New Tab Group: put
/// tab `id` (with its split partner) in a new group with the next colour,
/// then let the user name it right in the chip.
pub fn new_group(app: &AppHandle, id: usize) {
    if !allowed(app, id) {
        return;
    }
    let made = {
        let mut state = state::lock(app);
        let gid = state.allocate_group_id();
        state.win_of_tab_mut(id).and_then(|w| {
            let color = w.next_group_color();
            w.create_group(gid, id, "", color)
                .then(|| (gid, w.chrome.clone()))
        })
    };
    match made {
        Some((gid, chrome)) => {
            changed(app);
            edit_name(app, &chrome, gid);
        }
        None => tabs::notice(app, "Pinned tabs can't be grouped"),
    }
}

/// Ask window `chrome`'s chrome UI to open the name editor on group `gid`'s
/// chip (it keeps the request until the chip exists). The chrome gets the
/// keyboard first.
fn edit_name(app: &AppHandle, chrome: &str, gid: u64) {
    // Zen / the rail: the strip has to be out to type in it.
    layout::reveal_focused(app);
    if let Some(view) = app.get_webview(chrome) {
        tabs::give_keyboard(&view);
    }
    let _ = app.emit_to(chrome, "group-edit", gid);
}

/// "Add to Group ▸ <group>".
pub fn add_to(app: &AppHandle, id: usize, gid: u64) {
    let done = state::lock(app)
        .win_of_tab_mut(id)
        .is_some_and(|w| w.add_to_group(id, gid));
    if done {
        changed(app);
    }
}

/// "Remove from Group".
pub fn remove(app: &AppHandle, id: usize) {
    let done = state::lock(app)
        .win_of_tab_mut(id)
        .is_some_and(|w| w.remove_from_group(id));
    if done {
        changed(app);
    }
}

/// Window ▸ Remove Tab from Group: the focused window's active tab.
pub fn remove_active(app: &AppHandle) {
    if let Some(id) = state::lock(app).active_tab().map(|t| t.id) {
        remove(app, id);
    }
}

/// Window ▸ New Tab Group: the focused window's active tab.
pub fn new_group_active(app: &AppHandle) {
    if let Some(id) = state::lock(app).active_tab().map(|t| t.id) {
        new_group(app, id);
    }
}

/// "Ungroup": the tabs stay, the group goes.
pub fn ungroup(app: &AppHandle, gid: u64) {
    let done = state::lock(app).windows.iter_mut().any(|w| w.ungroup(gid));
    if done {
        changed(app);
    }
}

/// "Close Group": every tab of it (each page is asked first, as closing a
/// tab does; the group goes with its last tab).
pub fn close(app: &AppHandle, gid: u64) {
    let ids: Vec<usize> = state::lock(app)
        .windows
        .iter()
        .find(|w| w.group(gid).is_some())
        .map(|w| w.group_members(gid))
        .unwrap_or_default();
    for id in ids {
        tabs::close_tab(app, id);
    }
}

/// The name editor in the chip was committed.
pub fn rename(app: &AppHandle, gid: u64, name: &str) {
    let done = state::lock(app)
        .windows
        .iter_mut()
        .any(|w| w.rename_group(gid, name));
    if done {
        tabs::emit_current(app);
    }
}

/// A colour swatch was picked.
pub fn set_color(app: &AppHandle, gid: u64, color: &str) {
    let done = state::lock(app)
        .windows
        .iter_mut()
        .any(|w| w.set_group_color(gid, color));
    if done {
        tabs::emit_current(app);
    }
}

/// Click on the chip: fold the group to its chip, or open it. The active
/// tab never folds away: when it is in the group, the nearest tab outside
/// is selected first — or a new tab opened, when every tab is in it.
pub fn toggle_collapsed(app: &AppHandle, gid: u64) {
    enum Next {
        Fold,
        Select(usize),
        NewTab(String),
        Open,
    }
    let next = {
        let state = state::lock(app);
        let Some(w) = state.windows.iter().find(|w| w.group(gid).is_some()) else {
            return;
        };
        let collapsed = w.group(gid).is_some_and(|g| g.collapsed);
        let holds_active = w.active_tab().is_some_and(|t| t.group == Some(gid));
        if collapsed {
            Next::Open
        } else if !holds_active {
            Next::Fold
        } else {
            match w.nearest_outside(gid) {
                Some(id) => Next::Select(id),
                None => Next::NewTab(w.label.clone()),
            }
        }
    };
    let fold = !matches!(next, Next::Open);
    match next {
        Next::Open => {
            state::lock(app).windows.iter_mut().for_each(|w| {
                w.set_group_collapsed(gid, false);
            });
        }
        Next::Fold => {}
        Next::Select(id) => tabs::select_tab(app, id),
        Next::NewTab(win) => tabs::open_home_in(app, &win, false),
    }
    if fold {
        // Fold it, unless the active tab is (still) inside — then leave it.
        let mut state = state::lock(app);
        if let Some(w) = state.windows.iter_mut().find(|w| w.group(gid).is_some()) {
            if w.active_tab().is_none_or(|t| t.group != Some(gid)) {
                w.set_group_collapsed(gid, true);
            }
        }
    }
    changed(app);
}

/// "New Tab in Group": a home tab at the end of the group, in front.
pub fn new_tab_in(app: &AppHandle, gid: u64) {
    let last = state::lock(app)
        .windows
        .iter()
        .find_map(|w| w.group_members(gid).last().copied());
    if let Some(last) = last {
        tabs::open_after(
            app,
            last,
            String::new(),
            url_util::NEW_TAB_PAGE.into(),
            true,
        );
    }
}

/// The chrome dropped tab `id` before tab `before` (`None` = the end) of
/// window `win`, in group `group` (`None` = ungrouped). A tab of another
/// window moves into this one (the page keeps running).
pub fn drop_tab(app: &AppHandle, win: &str, id: usize, before: Option<usize>, group: Option<u64>) {
    let source = state::lock(app).window_of(id);
    match source {
        Some(s) if s == win => {
            let done = state::lock(app)
                .win_mut(win)
                .is_some_and(|w| w.place_unit(id, before, group));
            if done {
                changed(app);
            }
        }
        Some(_) => crate::windows::adopt_unit(app, id, win, before, group),
        None => {}
    }
}

/// The chrome dropped group chip `gid` before tab `before` (`None` = the
/// end) of window `win`; a group of another window moves into this one.
pub fn drop_group(app: &AppHandle, win: &str, gid: u64, before: Option<usize>) {
    match window_of_group(app, gid) {
        Some((w, _)) if w == win => {
            let done = state::lock(app)
                .win_mut(win)
                .is_some_and(|w| w.move_group(gid, before));
            if done {
                changed(app);
            }
        }
        Some(_) => crate::windows::adopt_group(app, gid, win, before),
        None => {}
    }
}

// ---- the chip's menu -----------------------------------------------------------

/// Right-click on group `gid`'s chip: its menu at (`x`, `y`) (window
/// logical px).
pub fn show_menu(app: &AppHandle, gid: u64, x: f64, y: f64) {
    let info = {
        let state = state::lock(app);
        state.windows.iter().find_map(|w| {
            let g = w.group(gid)?;
            Some((
                w.label.clone(),
                menu::GroupMenuInfo {
                    color: g.color.clone(),
                    collapsed: g.collapsed,
                    alone: w.group_members(gid).len() == w.tabs.len(),
                },
            ))
        })
    };
    let Some((win, info)) = info else {
        return;
    };
    let Some(window) = app.get_window(&win) else {
        return;
    };
    if let Ok(m) = menu::build_group_menu(app, gid, &info) {
        let _ = window.popup_menu_at(&m, LogicalPosition::new(x, y));
    }
}

/// A `grpctx-<action>-<gid>` item of the chip's menu.
pub fn handle_menu(app: &AppHandle, rest: &str) {
    let Some((action, gid)) = rest
        .rsplit_once('-')
        .and_then(|(a, g)| Some((a, g.parse::<u64>().ok()?)))
    else {
        return;
    };
    match action {
        "newtab" => new_tab_in(app, gid),
        "rename" => {
            if let Some((_, chrome)) = window_of_group(app, gid) {
                edit_name(app, &chrome, gid);
            }
        }
        "collapse" => toggle_collapsed(app, gid),
        "ungroup" => ungroup(app, gid),
        "close" => close(app, gid),
        "newwindow" => crate::windows::move_group_to_new_window(app, gid),
        other => {
            if let Some(color) = other.strip_prefix("color:") {
                set_color(app, gid, color);
            }
        }
    }
}
