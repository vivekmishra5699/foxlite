//! Native application menu with accelerators. Unlike per-webview `keydown`
//! handlers (which only fire when the chrome webview is focused), menu
//! accelerators work no matter which webview holds focus — so browser
//! shortcuts keep working while you're on a web page.
//!
//! The ☰ toolbar button pops `build_popup` as a native context menu — no extra
//! webview or process, and it dispatches through the same `handle`. On Windows
//! the chrome draws the same menu as a panel (`rows`, src/app_menu.js).

use tauri::menu::{
    CheckMenuItem, CheckMenuItemBuilder, Menu, MenuBuilder, MenuItem, MenuItemBuilder,
    PredefinedMenuItem, Submenu, SubmenuBuilder,
};
use tauri::{AppHandle, Emitter, Runtime};

use crate::{commands, shortcuts, tabs};

fn item<R: Runtime>(
    app: &AppHandle<R>,
    id: &str,
    text: &str,
    accel: &str,
) -> tauri::Result<MenuItem<R>> {
    let mut b = MenuItemBuilder::with_id(id, text);
    if !accel.is_empty() {
        b = b.accelerator(accel);
    }
    b.build(app)
}

/// A menu-bar item with its current shortcut (default or the user's, see
/// `shortcuts.rs`).
fn bar_item(app: &AppHandle, id: &str, text: &str) -> tauri::Result<MenuItem<tauri::Wry>> {
    // A shortcut the menu can't take (hand-edited settings) must not cost
    // the whole menu bar.
    item(app, id, text, &shortcuts::accelerator(app, id)).or_else(|_| item(app, id, text, ""))
}

/// A check item, with its shortcut when `accel` (menu bar) — the layout
/// radio group and "Collapse Sidebar".
fn check_item(
    app: &AppHandle,
    id: &str,
    text: &str,
    checked: bool,
    accel: bool,
) -> tauri::Result<CheckMenuItem<tauri::Wry>> {
    let build = |acc: &str| {
        let mut b = CheckMenuItemBuilder::with_id(id, text).checked(checked);
        if !acc.is_empty() {
            b = b.accelerator(acc);
        }
        b.build(app)
    };
    let acc = if accel {
        shortcuts::accelerator(app, id)
    } else {
        String::new()
    };
    build(&acc).or_else(|_| build(""))
}

/// The layout settings now (defaults until the store is loaded — the menu
/// bar is first built before it).
fn layout_prefs(app: &AppHandle) -> crate::layout::Prefs {
    use tauri::Manager;
    app.try_state::<std::sync::Mutex<crate::store::Store>>()
        .map(|s| crate::layout::Prefs::of(&s.lock().unwrap_or_else(|e| e.into_inner()).settings))
        .unwrap_or_default()
}

/// View ▸ the four layouts (a radio group of check items), then the
/// toggles that move between them.
fn add_layout_items<'a>(
    app: &'a AppHandle,
    mut view: SubmenuBuilder<'a, tauri::Wry, AppHandle>,
    accel: bool,
) -> tauri::Result<SubmenuBuilder<'a, tauri::Wry, AppHandle>> {
    use crate::layout::Layout;
    let p = layout_prefs(app);
    for (l, text) in [
        (Layout::Standard, "Standard Layout"),
        (Layout::Compact, "Compact Layout"),
        (Layout::Sidebar, "Sidebar Layout"),
        (Layout::Zen, "Zen Layout"),
    ] {
        view = view.item(&check_item(app, l.action(), text, p.layout == l, accel)?);
    }
    let toggle = |id: &str, text: &str| -> tauri::Result<MenuItem<tauri::Wry>> {
        if accel {
            bar_item(app, id, text)
        } else {
            item(app, id, text, "")
        }
    };
    Ok(view
        .separator()
        .item(&toggle("toggle-toolbar", "Toggle Toolbar")?)
        .item(&toggle("toggle-vertical-tabs", "Toggle Vertical Tabs")?)
        .item(&check_item(
            app,
            "toggle-sidebar-collapse",
            "Collapse Sidebar",
            p.layout == Layout::Sidebar && p.collapsed,
            accel,
        )?))
}

/// Tick the menu bar's layout items for the current settings (after a
/// change, and once the store is loaded).
pub fn sync_layout(app: &AppHandle) {
    use tauri::menu::MenuItemKind;
    let p = layout_prefs(app);
    fn walk(items: Vec<MenuItemKind<tauri::Wry>>, p: crate::layout::Prefs) {
        for kind in items {
            match kind {
                MenuItemKind::Check(c) => {
                    let id = c.id().as_ref().to_string();
                    if let Some(l) = crate::layout::Layout::from_action(&id) {
                        let _ = c.set_checked(p.layout == l);
                    } else if id == "toggle-sidebar-collapse" {
                        let _ = c
                            .set_checked(p.layout == crate::layout::Layout::Sidebar && p.collapsed);
                    }
                }
                MenuItemKind::Submenu(s) => walk(s.items().unwrap_or_default(), p),
                _ => {}
            }
        }
    }
    if let Some(menu) = app.menu() {
        walk(menu.items().unwrap_or_default(), p);
    }
}

/// Placeholders of the Edit menu that `edit_menu::fill` completes.
fn paste_plain(app: &AppHandle) -> tauri::Result<MenuItem<tauri::Wry>> {
    let keys = "Alt+Shift+CmdOrCtrl+KeyV"; // macOS's own, as for Paste
    item(app, "paste-plain", crate::edit_menu::PASTE_PLAIN, keys)
}
fn spelling(app: &AppHandle) -> tauri::Result<Submenu<tauri::Wry>> {
    SubmenuBuilder::new(app, crate::edit_menu::SPELLING).build()
}

/// Build the full menu bar. Rebuilt when a shortcut changes
/// (`shortcuts::apply`).
pub fn build(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    if let Some(name) = crate::webapp::app_name() {
        return build_web_app(app, &name);
    }
    let app_menu = SubmenuBuilder::new(app, "Foxlite")
        .about(None)
        .separator()
        .item(&bar_item(app, "settings", "Settings…")?)
        .separator()
        .hide()
        .hide_others()
        .show_all()
        .separator()
        .quit()
        .build()?;

    // "Install Page as App…" reads "Open in App" on an installed site and is
    // enabled only for web pages (`webapp::sync`).
    let (install_text, install_enabled) = crate::webapp::install_item(app);
    let install = bar_item(app, crate::webapp::MENU_INSTALL, install_text)?;
    install.set_enabled(install_enabled)?;

    let mut file = SubmenuBuilder::new(app, "File")
        .item(&bar_item(app, "new-tab", "New Tab")?)
        .item(&bar_item(app, "new-window", "New Window")?);
    // Only when there is a choice (`profiles.rs`).
    let profiles = crate::profiles::views_if_several(app);
    if !profiles.is_empty() {
        let mut b = SubmenuBuilder::new(app, "New Window in Profile");
        for p in &profiles {
            let id = format!("profile-new-{}", p.id);
            b = b.item(&swatch_item(app, &id, &literal(&p.name), &p.color, false)?);
        }
        file = file.item(&b.build()?);
    }
    let file = file
        .item(&bar_item(app, "new-incognito", "New Private Tab")?)
        .item(&bar_item(app, "reopen-tab", "Reopen Closed Tab")?)
        .item(&bar_item(app, "open-file", "Open File…")?)
        .separator()
        .item(&install)
        .separator()
        .item(&bar_item(app, "close-tab", "Close Tab")?)
        .separator()
        .item(&bar_item(app, "print", "Print…")?)
        .build()?;

    let edit = SubmenuBuilder::new(app, "Edit")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .item(&paste_plain(app)?)
        .item(&bar_item(app, "paste-go", "Paste and Go")?)
        .select_all()
        .separator()
        .item(&bar_item(app, "copy-link", "Copy Page Link")?)
        .item(&bar_item(app, "fill-password", "Fill Password…")?)
        .separator()
        .item(&bar_item(app, "find", "Find…")?)
        .item(&bar_item(app, "find-next", "Find Next")?)
        .item(&bar_item(app, "find-previous", "Find Previous")?)
        .item(&bar_item(app, "focus-address", "Open Location…")?)
        .item(&bar_item(app, "search-tabs", "Search Tabs…")?)
        .separator()
        .item(&spelling(app)?)
        .build()?;

    let view = SubmenuBuilder::new(app, "View")
        .item(&bar_item(app, "reload", "Reload")?)
        .item(&bar_item(app, "stop", "Stop")?)
        .separator()
        .item(&bar_item(app, "zoom-in", "Zoom In")?)
        .item(&bar_item(app, "zoom-out", "Zoom Out")?)
        .item(&bar_item(app, "zoom-reset", "Actual Size")?)
        .separator();
    // Standard / Compact / Sidebar / Zen, Toggle Toolbar, ⇧⌘S, Collapse.
    let view = add_layout_items(app, view, true)?
        .item(&bar_item(app, "toggle-bookmarks", "Toggle Bookmarks Bar")?)
        .item(&bar_item(app, "downloads", "Downloads")?)
        .separator()
        // Split view (`split.rs`): two tabs side by side.
        .item(&bar_item(app, "toggle-split", "Split View")?)
        .item(&bar_item(app, "swap-split", "Swap Split Sides")?)
        .item(&bar_item(app, "focus-other-pane", "Focus Other Pane")?)
        .separator()
        .item(&bar_item(app, crate::reader::MENU_ID, "Toggle Reader")?)
        // Enabled only for pages that may be sent to the service
        // (`translate::sync_menu`).
        .item(&bar_item(app, crate::translate::MENU_ID, "Translate Page")?)
        .build()?;

    let history = SubmenuBuilder::new(app, "History")
        .item(&bar_item(app, "back", "Back")?)
        .item(&bar_item(app, "forward", "Forward")?)
        .separator()
        .item(&crate::reopen::closed_menu(app)?)
        .item(&bar_item(
            app,
            crate::reopen::MENU_SESSION,
            "Reopen Last Session",
        )?)
        .separator()
        .item(&bar_item(app, "show-history", "Show All History")?)
        .build()?;

    let bookmarks = SubmenuBuilder::new(app, "Bookmarks")
        .item(&bar_item(app, "bookmark", "Bookmark This Page")?)
        .build()?;

    let develop = SubmenuBuilder::new(app, "Develop")
        .item(&bar_item(app, "devtools", "Toggle Web Inspector")?)
        .item(&bar_item(app, "view-source", "View Page Source")?)
        .separator()
        .item(&bar_item(app, "reload-nocache", "Reload Ignoring Cache")?)
        .item(&bar_item(
            app,
            "clear-site-data",
            &literal("Clear Cookies & Site Data"),
        )?)
        .build()?;

    let mut window = SubmenuBuilder::new(app, "Window")
        .minimize()
        .separator()
        .item(&bar_item(app, "next-tab", "Show Next Tab")?)
        .item(&bar_item(app, "prev-tab", "Show Previous Tab")?)
        // Strip order, as in Safari / Chrome (⌃⇥ goes by recent use).
        .item(&bar_item(app, "strip-next", "Select Next Tab")?)
        .item(&bar_item(app, "strip-prev", "Select Previous Tab")?)
        .separator()
        // Tab groups (`groups.rs`) — the rest is in the tab / chip menus.
        .item(&bar_item(app, "new-tab-group", "New Tab Group")?)
        .item(&bar_item(
            app,
            "remove-from-group",
            "Remove Tab from Group",
        )?)
        .separator();
    // ⌘1…⌘8 jump to a tab; ⌘9 jumps to the last one.
    for n in 1..=9u8 {
        let (id, label) = if n == 9 {
            ("tab-last".to_string(), "Last Tab".to_string())
        } else {
            (format!("tab-{}", n - 1), format!("Tab {n}"))
        };
        window = window.item(&bar_item(app, &id, &label)?);
    }
    let window = window.build()?;

    MenuBuilder::new(app)
        .item(&app_menu)
        .item(&file)
        .item(&edit)
        .item(&view)
        .item(&history)
        .item(&bookmarks)
        .item(&develop)
        .item(&window)
        .build()
}

/// The menu bar of an installed web app (`webapp`): named after the app, no
/// tabs, bookmarks or history — the page, its address, find and zoom. The
/// same action ids as the browser, so shortcuts rebound in Foxlite's
/// Settings apply here too.
fn build_web_app(app: &AppHandle, name: &str) -> tauri::Result<Menu<tauri::Wry>> {
    use crate::webapp::{MENU_OPEN_IN_FOXLITE, MENU_RESET_PERMISSIONS, MENU_UNINSTALL};
    let name = &literal(name);
    let app_menu = SubmenuBuilder::new(app, name)
        .about_with_text(format!("About {name}"), None)
        .separator()
        .item(&bar_item(
            app,
            MENU_RESET_PERMISSIONS,
            "Reset Site Permissions",
        )?)
        .item(&bar_item(
            app,
            MENU_UNINSTALL,
            &format!("Uninstall {name}…"),
        )?)
        .separator()
        .hide_with_text(format!("Hide {name}"))
        .hide_others()
        .show_all()
        .separator()
        .quit_with_text(format!("Quit {name}"))
        .build()?;
    let file = SubmenuBuilder::new(app, "File")
        .item(&bar_item(app, MENU_OPEN_IN_FOXLITE, "Open in Foxlite")?)
        .item(&bar_item(app, "copy-link", "Copy Page Link")?)
        .separator()
        .item(&bar_item(app, "close-tab", "Close Window")?)
        .separator()
        .item(&bar_item(app, "print", "Print…")?)
        .build()?;
    let edit = SubmenuBuilder::new(app, "Edit")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .item(&paste_plain(app)?)
        .select_all()
        .separator()
        .item(&bar_item(app, "find", "Find…")?)
        .item(&bar_item(app, "find-next", "Find Next")?)
        .item(&bar_item(app, "find-previous", "Find Previous")?)
        .separator()
        .item(&spelling(app)?)
        .build()?;
    let mut view = SubmenuBuilder::new(app, "View")
        .item(&bar_item(app, "reload", "Reload")?)
        .item(&bar_item(app, "stop", "Stop")?)
        .separator()
        .item(&bar_item(app, "zoom-in", "Zoom In")?)
        .item(&bar_item(app, "zoom-out", "Zoom Out")?)
        .item(&bar_item(app, "zoom-reset", "Actual Size")?);
    if devtools_enabled(app) {
        view = view
            .separator()
            .item(&bar_item(app, "devtools", "Toggle Web Inspector")?)
            .item(&bar_item(app, "reload-nocache", "Reload Ignoring Cache")?);
    }
    let view = view.build()?;
    let history = SubmenuBuilder::new(app, "History")
        .item(&bar_item(app, "back", "Back")?)
        .item(&bar_item(app, "forward", "Forward")?)
        .build()?;
    let window = SubmenuBuilder::new(app, "Window")
        .minimize()
        .maximize()
        .build()?;
    MenuBuilder::new(app)
        .item(&app_menu)
        .item(&file)
        .item(&edit)
        .item(&view)
        .item(&history)
        .item(&window)
        .build()
}

/// The Web Inspector setting (on until the store says otherwise — the menu
/// bar is first built before the store is loaded).
fn devtools_enabled(app: &AppHandle) -> bool {
    use tauri::Manager;
    app.try_state::<std::sync::Mutex<crate::store::Store>>()
        .is_none_or(|s| {
            s.lock()
                .unwrap_or_else(|e| e.into_inner())
                .settings
                .devtools
        })
}

/// A web app's ☰ menu in its title bar.
fn build_web_app_popup(app: &AppHandle, name: &str) -> tauri::Result<Menu<tauri::Wry>> {
    use crate::webapp::{MENU_OPEN_IN_FOXLITE, MENU_RESET_PERMISSIONS, MENU_UNINSTALL};
    let name = &literal(name);
    let mut b = MenuBuilder::new(app)
        .item(&item(app, "copy-link", "Copy Link", "")?)
        .item(&item(app, MENU_OPEN_IN_FOXLITE, "Open in Foxlite", "")?)
        .item(&PredefinedMenuItem::separator(app)?)
        .item(&item(app, "reload", "Reload", "")?)
        .item(&item(app, "find", "Find in Page…", "")?)
        .item(&item(app, "zoom-in", "Zoom In", "")?)
        .item(&item(app, "zoom-out", "Zoom Out", "")?)
        .item(&item(app, "zoom-reset", "Actual Size", "")?)
        .item(&PredefinedMenuItem::separator(app)?)
        .item(&item(app, "print", "Print…", "")?);
    if devtools_enabled(app) {
        b = b.item(&item(app, "devtools", "Web Inspector", "")?);
    }
    b.item(&PredefinedMenuItem::separator(app)?)
        .item(&item(
            app,
            MENU_RESET_PERMISSIONS,
            "Reset Site Permissions",
            "",
        )?)
        .item(&item(
            app,
            MENU_UNINSTALL,
            &format!("Uninstall {name}…"),
            "",
        )?)
        .build()
}

/// `text` as a menu shows it: a single `&` would mark a shortcut letter and
/// vanish.
fn literal(text: &str) -> String {
    text.replace('&', "&&")
}

/// A page's title in a menu: on one line, and not too long.
pub fn page_name(title: &str) -> String {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut short: String = title.chars().take(60).collect();
    if short.len() < title.len() {
        short.push('…');
    }
    literal(&short)
}

/// The Profiles menu's items: every profile, the focused window's ticked.
fn profile_items(app: &AppHandle) -> tauri::Result<Vec<CheckMenuItem<tauri::Wry>>> {
    let current = crate::state::lock(app).focused().map(|w| w.profile);
    let profiles = crate::store::lock(app).profiles.views();
    profiles
        .iter()
        .map(|p| {
            let id = format!("profile-go-{}", p.id);
            check_item(app, &id, &literal(&p.name), current == Some(p.id), false)
        })
        .collect()
}

/// The toolbar badge's menu — the same as ☰ ▸ Profiles.
pub fn build_profiles_menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let mut b = MenuBuilder::new(app);
    for i in profile_items(app)? {
        b = b.item(&i);
    }
    b.separator()
        .item(&item(app, "profile-manage", "Manage Profiles…", "")?)
        .build()
}

/// Approximate rendered width of the ☰ popup (logical px) — used to
/// right-align it under the button so it never spills past the window edge.
/// (Tauri doesn't expose the NSMenu to measure it; the item set is fixed, so
/// this is stable. Slightly generous is safer than too small.)
#[cfg(not(windows))]
pub const POPUP_WIDTH: f64 = 232.0;

/// The ☰ dropdown, as a native popup menu. No accelerator hints here (they
/// would widen it); the same items in the menu bar show the shortcuts.
/// Windows has no menu bar: there it is the whole menu (`build_whole_popup`),
/// and the chrome shows it as a panel of its own (`rows`).
pub fn build_popup(
    app: &AppHandle,
    overflow: &[crate::toolbar::Overflow],
) -> tauri::Result<Menu<tauri::Wry>> {
    if let Some(name) = crate::webapp::app_name() {
        return build_web_app_popup(app, &name);
    }
    let mut b = MenuBuilder::new(app);
    // A newer release (see `update.rs`) is offered at the top.
    if let Some(r) = crate::update::available(app) {
        b = b
            .item(&item(
                app,
                "update-open",
                &format!("Update Available ({})…", r.version),
                "",
            )?)
            .item(&PredefinedMenuItem::separator(app)?);
    }
    // Toolbar buttons the row had no room for (`tb-<item>`, run by the
    // chrome — see `handle`). Not Downloads: it is always in the menu, below
    // (its button only shows once there are any).
    let overflow: Vec<_> = overflow.iter().filter(|o| o.id != "tb-downloads").collect();
    if !overflow.is_empty() {
        for o in overflow {
            b = b.item(&item(app, &o.id, &o.text, "")?);
        }
        b = b.item(&PredefinedMenuItem::separator(app)?);
    }
    // Layout ▸ the four layouts and their toggles.
    let layouts = add_layout_items(
        app,
        SubmenuBuilder::with_id(app, "menu-layout", "Layout"),
        cfg!(windows),
    )?
    .build()?;
    // Profiles ▸ switch window, manage (`profiles.rs`).
    let profiles = if crate::profiles::available() {
        let mut p = SubmenuBuilder::with_id(app, "menu-profiles", "Profiles");
        for i in profile_items(app)? {
            p = p.item(&i);
        }
        let manage = item(app, "profile-manage", "Manage Profiles…", "")?;
        Some(p.separator().item(&manage).build()?)
    } else {
        None
    };
    if cfg!(windows) {
        return build_whole_popup(app, b, &layouts, profiles.as_ref());
    }
    // "Install Page as App…" — "Open in App" when this site is installed.
    crate::webapp::install::rescan_if_changed();
    let (install_text, install_enabled) = crate::webapp::install_item(app);
    let install = MenuItemBuilder::with_id(crate::webapp::MENU_INSTALL, install_text)
        .enabled(install_enabled)
        .build(app)?;
    b = b
        .item(&item(app, "new-tab", "New Tab", "")?)
        .item(&item(app, "new-incognito", "New Private Tab", "")?)
        .item(&item(app, "reopen-tab", "Reopen Closed Tab", "")?);
    if let Some(profiles) = &profiles {
        b = b.item(profiles);
    }
    b.item(&PredefinedMenuItem::separator(app)?)
        .item(&install)
        .item(&PredefinedMenuItem::separator(app)?)
        .item(&item(app, "find", "Find in Page…", "")?)
        .item(&item(app, "print", "Print…", "")?)
        .item(&item(app, "toggle-bookmarks", "Toggle Bookmarks Bar", "")?)
        .item(&layouts)
        .item(&PredefinedMenuItem::separator(app)?)
        .item(&item(app, "free-memory", "Sleep Background Tabs", "")?)
        .item(&PredefinedMenuItem::separator(app)?)
        .item(&item(app, "devtools", "Web Inspector", "")?)
        .item(&item(app, "view-source", "View Page Source", "")?)
        .item(&PredefinedMenuItem::separator(app)?)
        .item(&item(app, "show-history", "History", "")?)
        .item(&item(app, "downloads", "Downloads", "")?)
        .item(&item(app, "settings", "Settings…", "")?)
        .build()
}

/// The rest of ☰ where there is no menu bar: everything a Mac has up there
/// (and nowhere else), the everyday things first, the others in submenus.
fn build_whole_popup<'a>(
    app: &'a AppHandle,
    mut b: MenuBuilder<'a, tauri::Wry, AppHandle>,
    layouts: &Submenu<tauri::Wry>,
    profiles: Option<&Submenu<tauri::Wry>>,
) -> tauri::Result<Menu<tauri::Wry>> {
    let zoom = SubmenuBuilder::with_id(app, "menu-zoom", "Zoom")
        .item(&bar_item(app, "zoom-in", "Zoom In")?)
        .item(&bar_item(app, "zoom-out", "Zoom Out")?)
        .item(&bar_item(app, "zoom-reset", "Actual Size")?)
        .build()?;
    let bookmarks = SubmenuBuilder::with_id(app, "menu-bookmarks", "Bookmarks")
        .item(&bar_item(app, "bookmark", "Bookmark This Page")?)
        .item(&bar_item(app, "toggle-bookmarks", "Toggle Bookmarks Bar")?)
        .item(&item(app, "manage-bookmarks", "Manage Bookmarks…", "")?)
        .build()?;
    let history = SubmenuBuilder::with_id(app, "menu-history", "History")
        .item(&bar_item(app, "show-history", "Show All History")?)
        .item(&bar_item(app, "reopen-tab", "Reopen Closed Tab")?);
    let history = crate::reopen::add_closed(app, history)?.build()?;
    let split = SubmenuBuilder::with_id(app, "menu-split", "Split View")
        .item(&bar_item(app, "toggle-split", "Split View")?)
        .item(&bar_item(app, "swap-split", "Swap Split Sides")?)
        .item(&bar_item(app, "focus-other-pane", "Focus Other Pane")?)
        .build()?;
    let translate = bar_item(app, crate::translate::MENU_ID, "Translate Page")?;
    translate.set_enabled(crate::translate::offered(app))?;
    // "Open in App" when this site is installed.
    crate::webapp::install::rescan_if_changed();
    let (install_text, install_enabled) = crate::webapp::install_item(app);
    let install = bar_item(app, crate::webapp::MENU_INSTALL, install_text)?;
    install.set_enabled(install_enabled)?;
    let more = SubmenuBuilder::with_id(app, "menu-more", "More Tools")
        .item(&install)
        .item(&bar_item(app, "open-file", "Open File…")?)
        .item(&bar_item(app, "fill-password", "Fill Password…")?)
        .item(&bar_item(app, "search-tabs", "Search Tabs…")?)
        .item(&bar_item(app, "new-tab-group", "New Tab Group")?)
        .item(&bar_item(app, "free-memory", "Sleep Background Tabs")?)
        .separator()
        .item(&bar_item(app, crate::reader::MENU_ID, "Toggle Reader")?)
        .item(&translate)
        .item(&bar_item(app, "copy-link", "Copy Page Link")?)
        .separator()
        .item(&bar_item(app, "reload-nocache", "Reload Ignoring Cache")?)
        .item(&bar_item(
            app,
            "clear-site-data",
            &literal("Clear Cookies & Site Data"),
        )?)
        .item(&bar_item(app, "devtools", "Developer Tools")?)
        .item(&bar_item(app, "view-source", "View Page Source")?)
        .build()?;
    b = b
        .item(&bar_item(app, "new-tab", "New Tab")?)
        .item(&bar_item(app, "new-window", "New Window")?)
        .item(&bar_item(app, "new-incognito", "New Private Tab")?);
    if let Some(profiles) = profiles {
        b = b.item(profiles);
    }
    b.separator()
        .item(&history)
        .item(&bookmarks)
        .item(&bar_item(app, "downloads", "Downloads")?)
        .separator()
        .item(&bar_item(app, "find", "Find in Page…")?)
        .item(&bar_item(app, "print", "Print…")?)
        .item(&zoom)
        .item(&layouts.clone())
        .item(&split)
        .item(&more)
        .separator()
        .item(&bar_item(app, "settings", "Settings…")?)
        .item(&item(app, "exit", "Exit Foxlite", "")?)
        .build()
}

/// One row of the ☰ panel (src/app_menu.js, which has the icons and knows
/// the shortcuts).
#[cfg(windows)]
#[derive(serde::Serialize, Default, Debug, PartialEq)]
pub struct Row {
    /// Empty: a line between two groups.
    id: String,
    text: String,
    off: bool,
    /// What can be on or off: whether it is.
    on: Option<bool>,
    /// A submenu's rows.
    rows: Vec<Row>,
}

/// The ☰ menu, told as rows.
#[cfg(windows)]
pub fn rows(app: &AppHandle, overflow: &[crate::toolbar::Overflow]) -> tauri::Result<Vec<Row>> {
    use tauri::menu::MenuItemKind;
    fn told(items: Vec<MenuItemKind<tauri::Wry>>, bar: bool) -> tauri::Result<Vec<Row>> {
        items
            .into_iter()
            .map(|kind| {
                let id = kind.id().as_ref().to_string();
                Ok(match kind {
                    // "Toggle…" doesn't say which way it is.
                    MenuItemKind::MenuItem(_) if id == "toggle-bookmarks" => Row {
                        id,
                        text: "Show Bookmarks Bar".into(),
                        on: Some(bar),
                        ..Row::default()
                    },
                    MenuItemKind::MenuItem(i) => Row {
                        id,
                        text: unmarked(&i.text()?),
                        off: !i.is_enabled()?,
                        ..Row::default()
                    },
                    MenuItemKind::Check(c) => Row {
                        id,
                        text: unmarked(&c.text()?),
                        off: !c.is_enabled()?,
                        on: Some(c.is_checked()?),
                        ..Row::default()
                    },
                    MenuItemKind::Submenu(s) => Row {
                        id,
                        text: unmarked(&s.text()?),
                        off: !s.is_enabled()?,
                        rows: told(s.items()?, bar)?,
                        ..Row::default()
                    },
                    _ => Row::default(),
                })
            })
            .collect()
    }
    let bar = crate::store::lock(app).settings.show_bookmarks_bar;
    told(build_popup(app, overflow)?.items()?, bar)
}

/// A menu's text without the marks of the letters that pick its items: the
/// other way round of `literal`.
#[cfg(windows)]
fn unmarked(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '&' {
            out.push(c);
        } else if let Some(c) = chars.next() {
            out.push(c);
        }
    }
    out
}

/// What the tab menu needs to know about the tab.
pub struct TabMenuInfo {
    pub has_right: bool,
    pub has_others: bool,
    pub has_url: bool,
    pub pinned: bool,
    pub muted: bool,
    /// It is a pane of a split view.
    pub split: bool,
    /// "Open in Split View" makes sense (neither it nor the active tab is
    /// pinned, not a web app's window).
    pub can_split: bool,
    /// It is in a group.
    pub grouped: bool,
    /// The window's other groups: (id, name, colour) — "Add to Group ▸".
    pub groups: Vec<(u64, String, String)>,
    /// It may join a group (not pinned, not a web app's window).
    pub can_group: bool,
}

/// sRGB of a group colour in native menus (mid tones that read on light and
/// dark menus; the chrome's own tokens are `--group-*` in theme.css).
fn group_rgb(color: &str) -> (u8, u8, u8) {
    match color {
        "blue" => (0x3b, 0x82, 0xf6),
        "purple" => (0x8b, 0x5c, 0xf6),
        "pink" => (0xe8, 0x4a, 0x9a),
        "red" => (0xe5, 0x48, 0x4d),
        "orange" => (0xf0, 0x7c, 0x2a),
        "yellow" => (0xe0, 0xb0, 0x16),
        "green" => (0x2f, 0xb3, 0x64),
        _ => (0x8e, 0x8e, 0x96),
    }
}

/// "Blue" for "blue".
fn color_title(color: &str) -> String {
    let mut c = color.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// A group's name in menus ("Blue group" when it has none).
pub fn group_title(name: &str, color: &str) -> String {
    if name.trim().is_empty() {
        format!("{} group", color_title(color))
    } else {
        name.to_string()
    }
}

/// Side of a menu swatch image (px; shown at 18pt, so 2× sharp).
const SWATCH: usize = 36;

/// A colour swatch for a menu item: an anti-aliased disc, with a ring round
/// it for the current colour. RGBA, `SWATCH`² px.
fn swatch_rgba((r, g, b): (u8, u8, u8), current: bool) -> Vec<u8> {
    let c = SWATCH as f64 / 2.0;
    let mut px = vec![0u8; SWATCH * SWATCH * 4];
    for y in 0..SWATCH {
        for x in 0..SWATCH {
            let d = ((x as f64 + 0.5 - c).powi(2) + (y as f64 + 0.5 - c).powi(2)).sqrt();
            // Coverage of a disc of radius `rad` at this pixel.
            let disc = |rad: f64| (rad - d + 0.5).clamp(0.0, 1.0);
            let mut a = disc(10.0);
            if current {
                a = a.max(disc(16.0) - disc(13.0));
            }
            let i = (y * SWATCH + x) * 4;
            px[i..i + 4].copy_from_slice(&[r, g, b, (a * 255.0).round() as u8]);
        }
    }
    px
}

/// A menu item with a colour swatch.
fn swatch_item<R: Runtime>(
    app: &AppHandle<R>,
    id: &str,
    text: &str,
    color: &str,
    current: bool,
) -> tauri::Result<tauri::menu::IconMenuItem<R>> {
    let image = tauri::image::Image::new_owned(
        swatch_rgba(group_rgb(color), current),
        SWATCH as u32,
        SWATCH as u32,
    );
    tauri::menu::IconMenuItemBuilder::with_id(id, text)
        .icon(image)
        .build(app)
}

/// Right-click menu of a tab. Item ids carry the tab id
/// (`tabctx-<action>-<id>`); `handle` routes them to `tab_action`.
pub fn build_tab_menu<R: Runtime>(
    app: &AppHandle<R>,
    id: usize,
    info: &TabMenuInfo,
) -> tauri::Result<Menu<R>> {
    let it = |action: &str, text: &str, enabled: bool| {
        MenuItemBuilder::with_id(format!("tabctx-{action}-{id}"), text)
            .enabled(enabled)
            .build(app)
    };
    // Split view: its pair's actions, or "Open in Split View".
    let mut split = Vec::new();
    if info.split {
        split.push(it("separate", "Separate Tabs", true)?);
        split.push(it("swap", "Swap Sides", true)?);
        split.push(it("closeleft", "Close Left Tab", true)?);
        split.push(it("closeright-pane", "Close Right Tab", true)?);
    } else {
        split.push(it("split", "Open in Split View", info.can_split)?);
    }
    // Groups: "Add to Group ▸ New Group… / <groups>", "Remove from Group".
    let mut add = SubmenuBuilder::new(app, "Add to Group")
        .enabled(info.can_group)
        .item(&it("newgroup", "New Group…", true)?);
    if !info.groups.is_empty() {
        add = add.separator();
        for (gid, name, color) in &info.groups {
            add = add.item(&swatch_item(
                app,
                &format!("tabctx-togroup:{gid}-{id}"),
                &group_title(name, color),
                color,
                false,
            )?);
        }
    }
    let add = add.build()?;
    let mut b = MenuBuilder::new(app)
        .item(&item(app, "new-tab", "New Tab", "")?)
        .item(&PredefinedMenuItem::separator(app)?)
        .item(&it("reload", "Reload Tab", true)?)
        .item(&it("duplicate", "Duplicate Tab", true)?)
        .item(&it(
            "pin",
            if info.pinned { "Unpin Tab" } else { "Pin Tab" },
            true,
        )?)
        .item(&it(
            "mute",
            if info.muted { "Unmute Tab" } else { "Mute Tab" },
            true,
        )?)
        .item(&it("copylink", "Copy Link", info.has_url)?)
        .item(&PredefinedMenuItem::separator(app)?);
    for s in &split {
        b = b.item(s);
    }
    b = b.item(&add);
    if info.grouped {
        b = b.item(&it("ungroup", "Remove from Group", true)?);
    }
    b.item(&PredefinedMenuItem::separator(app)?)
        .item(&it(
            "newwindow",
            if info.split {
                "Move Tabs to New Window"
            } else {
                "Move Tab to New Window"
            },
            info.has_others,
        )?)
        .item(&PredefinedMenuItem::separator(app)?)
        .item(&it("close", "Close Tab", true)?)
        .item(&it("closeothers", "Close Other Tabs", info.has_others)?)
        .item(&it(
            "closeright",
            "Close Tabs to the Right",
            info.has_right,
        )?)
        .item(&PredefinedMenuItem::separator(app)?)
        .item(&item(app, "reopen-tab", "Reopen Closed Tab", "")?)
        .build()
}

/// Right-click menu of the address bar. The standard items act on the
/// focused field (the caller gives the chrome keyboard focus first).
pub fn build_address_menu<R: Runtime>(app: &AppHandle<R>, has_url: bool) -> tauri::Result<Menu<R>> {
    MenuBuilder::new(app)
        .item(&PredefinedMenuItem::undo(app, None)?)
        .item(&PredefinedMenuItem::separator(app)?)
        .item(&PredefinedMenuItem::cut(app, None)?)
        .item(&PredefinedMenuItem::copy(app, None)?)
        .item(&PredefinedMenuItem::paste(app, None)?)
        .item(&item(app, "paste-go", "Paste and Go", "")?)
        .item(&PredefinedMenuItem::select_all(app, None)?)
        .item(&PredefinedMenuItem::separator(app)?)
        .item(
            &MenuItemBuilder::with_id("copy-link", "Copy Page Link")
                .enabled(has_url)
                .build(app)?,
        )
        .build()
}

/// The padlock's site menu: connection, certificate, this site's
/// permissions and zoom, clearing its data.
pub fn build_site_menu<R: Runtime>(
    app: &AppHandle<R>,
    info: &crate::sites::SiteInfo,
) -> tauri::Result<Menu<R>> {
    let disabled =
        |id: &str, text: &str| MenuItemBuilder::with_id(id, text).enabled(false).build(app);
    let status = match info.security {
        "secure" => "Connection is secure",
        "mixed" => "Parts of this page are not secure",
        "insecure" => "Connection is not secure",
        _ => "",
    };
    // "Camera: Ask ▸ Ask / Allow / Block"
    let perm = |what: &str, title: &str, value: Option<bool>| -> tauri::Result<Submenu<R>> {
        let now = match value {
            None => "Ask",
            Some(true) => "Allow",
            Some(false) => "Block",
        };
        let check = |v: &str, text: &str, on: bool| {
            CheckMenuItemBuilder::with_id(format!("site-perm-{what}-{v}"), text)
                .checked(on)
                .build(app)
        };
        SubmenuBuilder::new(app, format!("{title}: {now}"))
            .item(&check("ask", "Ask", value.is_none())?)
            .item(&check("allow", "Allow", value == Some(true))?)
            .item(&check("block", "Block", value == Some(false))?)
            .build()
    };
    let mut b = MenuBuilder::new(app).item(&disabled("site-host", &info.host)?);
    if !status.is_empty() {
        b = b.item(&disabled("site-status", status)?);
    }
    b = b
        .item(
            &MenuItemBuilder::with_id("site-cert", "Show Certificate…")
                .enabled(matches!(info.security, "secure" | "mixed"))
                .build(app)?,
        )
        .item(&PredefinedMenuItem::separator(app)?)
        .item(&perm("camera", "Camera", info.site.camera)?)
        .item(&perm("microphone", "Microphone", info.site.microphone)?)
        .item(&perm("location", "Location", info.site.location)?);
    if let Some(on) = info.blocking {
        b = b.item(
            &CheckMenuItemBuilder::with_id("site-blocking", "Block Ads and Trackers Here")
                .checked(on)
                .build(app)?,
        );
    }
    // (Asked again once unticked.)
    for (scheme, name) in &info.apps {
        let text = format!("Always Open Links to {}", literal(name));
        b = b.item(
            &CheckMenuItemBuilder::with_id(format!("site-app-{scheme}"), text)
                .checked(true)
                .build(app)?,
        );
    }
    if let Some(z) = info.zoom {
        b = b.item(&item(
            app,
            "site-zoom-reset",
            &format!("Reset Zoom ({:.0}%)", z * 100.0),
            "",
        )?);
    }
    b.item(&PredefinedMenuItem::separator(app)?)
        .item(&item(
            app,
            "site-clear",
            &format!("Clear Cookies and Data for {}", info.host),
            "",
        )?)
        .item(&item(app, "site-settings", "Site Settings…", "")?)
        .build()
}

/// A bookmarks-bar folder's contents (subfolders as submenus), plus "Open
/// All in Tabs".
pub fn build_bookmark_folder_menu<R: Runtime>(
    app: &AppHandle<R>,
    folder: u64,
    nodes: &[crate::bookmarks::Node],
) -> tauri::Result<Menu<R>> {
    fn submenu<R: Runtime>(
        app: &AppHandle<R>,
        title: &str,
        folder: u64,
        nodes: &[crate::bookmarks::Node],
        depth: usize,
    ) -> tauri::Result<Submenu<R>> {
        let mut b = SubmenuBuilder::new(app, title);
        for n in nodes {
            if n.kind == "folder" && depth < 8 {
                b = b.item(&submenu(app, &n.title, n.id, &n.children, depth + 1)?);
            } else if n.kind == "bookmark" {
                b = b.item(&item(
                    app,
                    &format!("bm-open-{}", n.id),
                    &menu_title(n),
                    "",
                )?);
            }
        }
        b.separator()
            .item(&item(
                app,
                &format!("bm-openall-{folder}"),
                "Open All in Tabs",
                "",
            )?)
            .build()
    }
    let mut b = MenuBuilder::new(app);
    if nodes.is_empty() {
        b = b.item(
            &MenuItemBuilder::with_id("bm-empty", "(Empty)")
                .enabled(false)
                .build(app)?,
        );
    }
    for n in nodes {
        if n.kind == "folder" {
            b = b.item(&submenu(app, &n.title, n.id, &n.children, 1)?);
        } else {
            b = b.item(&item(
                app,
                &format!("bm-open-{}", n.id),
                &menu_title(n),
                "",
            )?);
        }
    }
    b.separator()
        .item(&item(
            app,
            &format!("bm-openall-{folder}"),
            "Open All in Tabs",
            "",
        )?)
        .build()
}

/// Bookmark titles in menus: the title, else the address; never too long.
fn menu_title(n: &crate::bookmarks::Node) -> String {
    let t = if n.title.trim().is_empty() {
        &n.url
    } else {
        &n.title
    };
    let mut s: String = t.chars().take(60).collect();
    if t.chars().count() > 60 {
        s.push('…');
    }
    literal(&s)
}

/// Right-click on a bookmarks-bar item.
pub fn build_bookmark_item_menu<R: Runtime>(
    app: &AppHandle<R>,
    id: u64,
    is_folder: bool,
) -> tauri::Result<Menu<R>> {
    let it = |prefix: &str, action: &str, text: &str| {
        item(app, &format!("{prefix}-{action}-{id}"), text, "")
    };
    if is_folder {
        return MenuBuilder::new(app)
            .item(&it("bmfctx", "openall", "Open All in Tabs")?)
            .item(&PredefinedMenuItem::separator(app)?)
            .item(&it("bmfctx", "manage", "Rename / Organize…")?)
            .item(&it("bmfctx", "delete", "Delete Folder")?)
            .build();
    }
    MenuBuilder::new(app)
        .item(&it("bmctx", "open", "Open")?)
        .item(&it("bmctx", "newtab", "Open in New Tab")?)
        .item(&it("bmctx", "newwindow", "Open in New Window")?)
        .item(&it("bmctx", "private", "Open in Private Tab")?)
        .item(&PredefinedMenuItem::separator(app)?)
        .item(&it("bmctx", "edit", "Edit…")?)
        .item(&it("bmctx", "delete", "Delete")?)
        .build()
}

/// A `tabctx-<action>-<id>` item from a tab's context menu.
fn tab_action(app: &AppHandle, rest: &str) {
    let Some((action, id)) = rest
        .rsplit_once('-')
        .and_then(|(a, id)| Some((a, id.parse::<usize>().ok()?)))
    else {
        return;
    };
    match action {
        "reload" => tabs::reload_tab(app, id),
        "duplicate" => tabs::duplicate_tab(app, id),
        "copylink" => tabs::copy_link(app, Some(id)),
        "close" => tabs::close_tab(app, id),
        "closeothers" => tabs::close_other_tabs(app, id),
        "closeright" => tabs::close_tabs_right(app, id),
        "pin" => tabs::toggle_pinned(app, id),
        "mute" => tabs::toggle_muted(app, id),
        "newwindow" => crate::windows::move_tab_to_new_window(app, id),
        "split" => crate::split::with_active(app, id),
        "separate" => crate::split::separate(app, id),
        "swap" => crate::split::swap(app, id),
        "closeleft" => crate::split::close_side(app, id, false),
        "closeright-pane" => crate::split::close_side(app, id, true),
        "newgroup" => crate::groups::new_group(app, id),
        "ungroup" => crate::groups::remove(app, id),
        other => {
            if let Some(gid) = other
                .strip_prefix("togroup:")
                .and_then(|g| g.parse::<u64>().ok())
            {
                crate::groups::add_to(app, id, gid);
            }
        }
    }
}

/// What a group chip's menu needs to know.
pub struct GroupMenuInfo {
    pub color: String,
    pub collapsed: bool,
    /// Every tab of the window is in this group (no new window for it).
    pub alone: bool,
}

/// Right-click menu of a group chip. Item ids carry the group id
/// (`grpctx-<action>-<gid>`); `groups::handle_menu` runs them.
pub fn build_group_menu<R: Runtime>(
    app: &AppHandle<R>,
    gid: u64,
    info: &GroupMenuInfo,
) -> tauri::Result<Menu<R>> {
    let it = |action: &str, text: &str, enabled: bool| {
        MenuItemBuilder::with_id(format!("grpctx-{action}-{gid}"), text)
            .enabled(enabled)
            .build(app)
    };
    let mut b = MenuBuilder::new(app)
        .item(&it("newtab", "New Tab in Group", true)?)
        .item(&PredefinedMenuItem::separator(app)?)
        .item(&it("rename", "Rename Group…", true)?);
    for color in crate::strip::GROUP_COLORS {
        b = b.item(&swatch_item(
            app,
            &format!("grpctx-color:{color}-{gid}"),
            &color_title(color),
            color,
            *color == info.color,
        )?);
    }
    b.item(&PredefinedMenuItem::separator(app)?)
        .item(&it(
            "collapse",
            if info.collapsed {
                "Expand Group"
            } else {
                "Collapse Group"
            },
            true,
        )?)
        .item(&it("ungroup", "Ungroup", true)?)
        .item(&it("newwindow", "Move Group to New Window", !info.alone)?)
        .item(&PredefinedMenuItem::separator(app)?)
        .item(&it("close", "Close Group", true)?)
        .build()
}

/// Is the settings page in front?
fn in_settings(app: &AppHandle) -> bool {
    let tab = crate::state::lock(app).active_tab().map(|t| t.label());
    tab.is_some_and(|l| crate::own_pages::shown(&l) == Some(crate::own_pages::SETTINGS))
}

/// Dispatch a menu item by id. UI-only actions (Find, focus address bar) are
/// forwarded to the chrome webview; everything else is handled in Rust.
pub fn handle(app: &AppHandle, id: &str) {
    // Install / open / uninstall web apps, and what an installed app's
    // window does differently (⌘W closes the app; no tabs).
    if crate::webapp::handle_menu(app, id) {
        return;
    }
    match id {
        "new-tab" => {
            tabs::open_home(app, false);
            // Zen / the rail: show the strip the new tab lands in (it tucks
            // itself away again shortly — chrome.js).
            crate::layout::reveal_focused(app);
        }
        "new-incognito" => tabs::open_home(app, true),
        "reopen-tab" => tabs::reopen_closed(app),
        "open-file" => crate::incoming::choose_file(app),
        // A pop-up window in front closes itself, not a tab behind it.
        "close-tab" => {
            if !tabs::close_focused_popup(app) {
                tabs::close_active(app)
            }
        }
        "paste-go" => tabs::paste_and_go(app),
        "fill-password" => crate::passwords::fill_from_menu(app),
        "copy-link" => tabs::copy_link(app, None),
        "print" => tabs::print_active(app),
        "reload" => tabs::reload(app),
        "stop" => tabs::stop_loading(app),
        "back" => tabs::go_back(app),
        "forward" => tabs::go_forward(app),
        "zoom-in" => tabs::zoom_active(app, 0.1, false),
        "zoom-out" => tabs::zoom_active(app, -0.1, false),
        "zoom-reset" => tabs::zoom_active(app, 0.0, true),
        "show-history" => tabs::open_internal(app, "history.html"),
        "settings" => tabs::open_internal(app, "settings.html"),
        #[cfg(windows)]
        "exit" => crate::win::privacy::request_quit(),
        "bookmark" => commands::bookmark_active(app),
        "new-window" => crate::windows::new_window(app),
        "strip-next" => tabs::select_relative(app, 1),
        "strip-prev" => tabs::select_relative(app, -1),
        "toggle-bookmarks" => commands::toggle_bookmarks_bar(app.clone()),
        "toggle-vertical-tabs" => commands::toggle_vertical_tabs(app.clone()),
        "toggle-toolbar" => commands::toggle_toolbar(app.clone()),
        "toggle-sidebar-collapse" => commands::toggle_sidebar_collapsed(app.clone()),
        "reader" => crate::reader::toggle(app),
        "translate" => crate::translate::translate_active(app),
        "update-open" => crate::update::open_page(app),
        "free-memory" => tabs::discard_all_background(app),
        "devtools" => tabs::toggle_devtools(app),
        "view-source" => tabs::view_source(app),
        "reload-nocache" => tabs::reload_ignoring_cache(app),
        "clear-site-data" => tabs::clear_site_data(app),
        "next-tab" => tabs::cycle(app, 1),
        "prev-tab" => tabs::cycle(app, -1),
        "tab-last" => tabs::select_index(app, 0, true),
        "toggle-split" => crate::split::toggle(app),
        "swap-split" => {
            if let Some(id) = crate::state::lock(app).active_tab().map(|t| t.id) {
                crate::split::swap(app, id);
            }
        }
        "focus-other-pane" => crate::split::focus_other(app),
        "new-tab-group" => crate::groups::new_group_active(app),
        "remove-from-group" => crate::groups::remove_active(app),
        // (A pop-up has no find bar, and the page behind isn't meant.)
        "find" if tabs::popup_in_front(app) => {}
        // In Settings, finding is its own search field.
        "find" if in_settings(app) => {
            crate::profiles::open_settings_at(app, "find");
            tabs::focus_page(app);
        }
        "find-next" | "find-previous" if in_settings(app) || tabs::popup_in_front(app) => {}
        // (The keyboard stays where it is: in the page, or in the find bar.)
        "find-next" | "find-previous" => {
            crate::layout::reveal_focused(app);
            let _ = app.emit_to(tabs::focused_chrome_label(app).as_str(), "menu-action", id);
        }
        #[cfg(windows)]
        "fullscreen" => crate::win::keys::full_screen(app),
        #[cfg(windows)]
        "manage-bookmarks" => crate::profiles::open_settings_at(app, "bookmarks"),
        "find" | "focus-address" | "search-tabs" | "downloads" | "app-menu" => {
            // Tucked-away chrome (zen, the rail) comes out first: the
            // field (the downloads panel's button) lives in it.
            crate::layout::reveal_focused(app);
            // Keyboard focus to the chrome first: the chrome's DOM focus()
            // alone leaves keystrokes (and ⌘V) going to the page.
            tabs::focus_chrome(app);
            let _ = app.emit_to(tabs::focused_chrome_label(app).as_str(), "menu-action", id);
        }
        other => {
            if let Some(l) = crate::layout::Layout::from_action(other) {
                commands::set_layout(app.clone(), l.id().to_string());
                // A check item ticks itself when clicked: put the group right.
                sync_layout(app);
            } else if let Some(item) = other.strip_prefix("tb-") {
                // An overflowed toolbar button: the chrome runs it, exactly
                // as a click on the button would.
                let _ = app.emit_to(
                    tabs::focused_chrome_label(app).as_str(),
                    "toolbar-action",
                    item,
                );
            } else if other.starts_with("profile-") {
                crate::profiles::handle_menu(app, other);
            } else if crate::reopen::handle_menu(app, other) {
                // (a closed tab, the last session, a page behind Back)
            } else if other.starts_with("site-") {
                crate::sites::handle_menu(app, other);
            } else if other.starts_with("bm") {
                crate::bookmarks::handle_menu(app, other);
            } else if let Some(rest) = other.strip_prefix("tabctx-") {
                tab_action(app, rest);
            } else if let Some(rest) = other.strip_prefix("grpctx-") {
                crate::groups::handle_menu(app, rest);
            } else if let Some(n) = other
                .strip_prefix("tab-")
                .and_then(|n| n.parse::<usize>().ok())
            {
                tabs::select_index(app, n, false);
            }
        }
    }
}
