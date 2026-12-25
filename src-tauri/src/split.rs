//! Split view: two tabs of a window side by side. The model and its rules
//! are in `strip.rs`, the geometry in `panes.rs`, the divider and the focus
//! ring in `native_split.rs`; this wires them to the webviews.
//!
//! Decisions:
//! - Any number of pairs per window; each is one unit in the strip and only
//!   the active tab's pair is on screen. The active tab is the *focused
//!   pane* — the address bar, title, padlock, zoom, find, back / forward /
//!   reload, ★ and ⌘L / ⌘F / ⌘R / ⌘W all act on it, because they act on
//!   the active tab. Clicking in the other pane focuses it.
//! - Pinned tabs don't split (pinning a pane ends its split). Private tabs
//!   may — each pane keeps its own session; a pair is saved with the session
//!   only when both tabs are (private ones never are).
//! - Closing one pane leaves the other as a normal tab, on screen. "Reopen
//!   Closed Tab" brings a pane back as a normal tab.
//! - Dragging a pane (or "Move Tab to New Window") moves the pair, split
//!   and ratio included. The ⌃⇥ switcher shows a pair as one card.
//! - Not in an installed web app's window (one page, no tabs).

use tauri::{AppHandle, Manager};
use url::Url;

use crate::layout::{self, Rect};
use crate::native_split::{self, Hooks, Style};
use crate::{panes, state, tabs};

/// Wire the divider and the pane-focus hook (once, with the first chrome:
/// the hook goes on wry's WKWebView class, which `chrome`'s view shows us).
pub fn install(app: &AppHandle, chrome: &tauri::Webview) {
    let drag_app = app.clone();
    let end_app = app.clone();
    let reset_app = app.clone();
    let focus_app = app.clone();
    native_split::install(
        chrome,
        Hooks {
            drag: Box::new(move |win, x| drag(&drag_app, win, x)),
            drag_end: Box::new(move |_| tabs::emit_current(&end_app)),
            reset: Box::new(move |win| reset(&reset_app, win)),
            focused: Box::new(move |label| {
                let label = label.to_string();
                tabs::defer_main(&focus_app, move |app| pane_focused(app, &label));
            }),
        },
    );
}

/// No split view in an installed web app's window.
fn allowed(app: &AppHandle, id: usize) -> bool {
    let state = state::lock(app);
    state
        .windows
        .iter()
        .find(|w| w.index_of(id).is_some())
        .is_some_and(|w| !w.app_mode)
}

/// View ▸ Split View (and the toolbar button, `toggle_split`): the focused
/// window's active tab leaves its split — or, when it isn't in one, gets a
/// new tab beside it on the right, focused, so typing goes to its search
/// box.
pub fn toggle(app: &AppHandle) {
    let found = state::lock(app).focused().and_then(|w| {
        w.active_tab()
            .map(|t| (t.id, w.split_of(t.id).is_some(), t.pinned))
    });
    let Some((id, split, pinned)) = found else {
        return;
    };
    if !allowed(app, id) {
        return;
    }
    if split {
        separate(app, id);
    } else if pinned {
        tabs::notice(app, "Pinned tabs can't be shown in split view");
    } else {
        tabs::open_split_pane(
            app,
            id,
            String::new(),
            crate::url_util::NEW_TAB_PAGE.into(),
            true,
        );
    }
}

/// Tab menu "Open in Split View": tab `id` beside its window's active tab
/// (which stays on the left and keeps the focus). On the active tab itself
/// it pairs it with a new tab, as the View menu does.
pub fn with_active(app: &AppHandle, id: usize) {
    if !allowed(app, id) {
        return;
    }
    let changed = {
        let mut state = state::lock(app);
        let Some(w) = state.win_of_tab_mut(id) else {
            return;
        };
        let Some(active) = w.active_tab().map(|t| t.id) else {
            return;
        };
        if active == id {
            None
        } else {
            Some((w.split_with(active, id), w.label.clone()))
        }
    };
    match changed {
        None => {
            tabs::select_tab(app, id);
            toggle(app);
        }
        Some((true, win)) => show(app, &win),
        Some((false, _)) => tabs::notice(app, "Pinned tabs can't be shown in split view"),
    }
}

/// "Separate Tabs": end `id`'s split; the focused pane stays on screen.
pub fn separate(app: &AppHandle, id: usize) {
    let win = {
        let mut state = state::lock(app);
        state
            .win_of_tab_mut(id)
            .and_then(|w| w.unsplit(id).map(|_| w.label.clone()))
    };
    if let Some(win) = win {
        show(app, &win);
    }
}

/// "Swap Sides".
pub fn swap(app: &AppHandle, id: usize) {
    let win = {
        let mut state = state::lock(app);
        state
            .win_of_tab_mut(id)
            .and_then(|w| w.swap_split(id).then(|| w.label.clone()))
    };
    if let Some(win) = win {
        show(app, &win);
    }
}

/// "Close Left Tab" / "Close Right Tab" of `id`'s split.
pub fn close_side(app: &AppHandle, id: usize, right: bool) {
    let target = {
        let state = state::lock(app);
        state
            .windows
            .iter()
            .find_map(|w| w.split_of(id).map(|s| if right { s.right } else { s.left }))
    };
    if let Some(t) = target {
        tabs::close_tab(app, t);
    }
}

/// Focus the other pane of the focused window's split (menu / shortcut).
pub fn focus_other(app: &AppHandle) {
    let other = state::lock(app)
        .focused()
        .and_then(|w| w.active_tab().and_then(|t| w.partner_of(t.id)));
    if let Some(id) = other {
        tabs::select_tab(app, id);
    }
}

/// The other pane (`label`) is about to load a link of this one's page.
pub(crate) fn goes_beside(label: &str, to: &str) {
    crate::native::owner_follows(label, to);
}

/// Page menu "Open Link in Split View" in tab `opener_label`: beside the
/// page — in the other pane when it already is in a split (a navigation
/// there: Back returns), else in a new tab on its right. The page keeps the
/// focus; a private tab's link stays private.
pub fn open_link(app: &AppHandle, opener_label: &str, url: Url) {
    let found = {
        let state = state::lock(app);
        state.windows.iter().find_map(|w| {
            let t = w.tabs.iter().find(|t| t.label() == opener_label)?;
            Some((t.id, w.partner_of(t.id), w.app_mode, t.pinned))
        })
    };
    let Some((opener, partner, app_mode, pinned)) = found else {
        return;
    };
    if app_mode {
        crate::webapp::route_link(app, url.as_str());
        return;
    }
    match partner {
        Some(p) => {
            tabs::wake(app, p);
            if let Some(view) = app.get_webview(&state::label_for(p)) {
                goes_beside(view.label(), url.as_str());
                let _ = view.navigate(url);
            }
        }
        None if pinned => tabs::notice(app, "Pinned tabs can't be shown in split view"),
        None => {
            tabs::open_split_pane(app, opener, url.to_string(), String::new(), false);
        }
    }
}

/// A click in tab `label`'s page made it the first responder: when it is
/// the unfocused pane of the split on screen, it becomes the focused one
/// (the address bar follows it). Nothing else happens — it has the keyboard
/// already.
fn pane_focused(app: &AppHandle, label: &str) {
    let changed = {
        let mut state = state::lock(app);
        state.windows.iter_mut().any(|w| {
            let Some(id) = w.tabs.iter().find(|t| t.label() == label).map(|t| t.id) else {
                return false;
            };
            let partner_of_active = w.active_tab().and_then(|t| w.partner_of(t.id));
            partner_of_active == Some(id) && w.activate(id).is_some()
        })
    };
    if changed {
        layout::relayout(app);
        tabs::emit_current(app);
    }
}

/// After a split change in window `win`: wake its panes on screen (a pane
/// may have been asleep), relayout, push the strip, and give the keyboard
/// to the focused pane.
fn show(app: &AppHandle, win: &str) {
    let visible = state::lock(app)
        .win(win)
        .map(|w| w.visible_ids())
        .unwrap_or_default();
    for id in visible {
        tabs::wake(app, id);
    }
    layout::relayout(app);
    tabs::emit_current(app);
    tabs::focus_page(app);
}

/// The page area of window `win` right now.
fn page_of(app: &AppHandle, win: &str) -> Option<Rect> {
    let window = app.get_window(win)?;
    let (w, h) = layout::window_size(&window)?;
    let state = state::lock(app);
    let ws = state.win(win)?;
    Some(layout::geometry(state.layout, ws, w, h).page)
}

/// The divider of window `win` is being dragged to window x `x`.
fn drag(app: &AppHandle, win: &str, x: f64) {
    let Some(page) = page_of(app, win) else {
        return;
    };
    let changed = {
        let mut state = state::lock(app);
        let Some(w) = state.win_mut(win) else {
            return;
        };
        let Some(s) = w.shown_split() else {
            return;
        };
        w.set_split_ratio(s.left, panes::ratio_at(page, x))
    };
    if changed {
        layout::relayout(app);
    }
}

/// Double-click on the divider: 50/50.
fn reset(app: &AppHandle, win: &str) {
    let changed = {
        let mut state = state::lock(app);
        let Some(w) = state.win_mut(win) else {
            return;
        };
        match w.shown_split() {
            Some(s) => w.set_split_ratio(s.left, crate::strip::DEFAULT_RATIO),
            None => false,
        }
    };
    if changed {
        layout::relayout(app);
        tabs::emit_current(app);
    }
}

/// The chrome's accent (a CSS colour) and theme, for the ring and the grip.
pub fn set_style(accent: &str, dark: bool) {
    let accent = native_split::parse_color(accent).unwrap_or(Style::default().accent);
    native_split::set_style(Style { accent, dark });
}
