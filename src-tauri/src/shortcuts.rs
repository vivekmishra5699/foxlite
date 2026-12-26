//! Rebindable keyboard shortcuts.
//!
//! Every menu-bar item that can carry a shortcut is listed in [`ACTIONS`]
//! with its default accelerator. The user's changes are stored as overrides
//! only (`Settings::shortcuts`: action id → accelerator, "" = no shortcut),
//! so settings files from before this feature load unchanged and the
//! defaults can keep evolving. Changing a shortcut rebuilds the native menu
//! (one menu bar serves every window on macOS), points the ⌃⇥ switcher's key
//! monitor at the new keys and refreshes the chrome's tooltips.
//!
//! A new shortcut is recorded in the settings page while the menu's
//! accelerators are live, so the page doesn't read the key itself: it asks
//! for a one-shot capture, and the app-wide key monitor (`native.rs`) hands
//! the next key-down to us *instead of* the menu or the page — pressing ⌘T
//! records ⌘T rather than opening a tab.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter};

use crate::store::{self, Dirty};
use crate::{native, tabs};

/// One rebindable menu action.
pub struct Action {
    /// Menu item id (what `menu::handle` dispatches on).
    pub id: &'static str,
    /// Its title, as in the menu.
    pub label: &'static str,
    /// The menu it lives in (groups the settings list).
    pub menu: &'static str,
    /// Default accelerator ("" = none).
    pub default: &'static str,
}

const fn act(
    id: &'static str,
    label: &'static str,
    menu: &'static str,
    default: &'static str,
) -> Action {
    Action {
        id,
        label,
        menu,
        default,
    }
}

/// A default that isn't the same everywhere: Windows' browsers have keys of
/// their own for some things, and there is no ⌥⌘ (Ctrl+Alt is AltGr, which
/// types characters).
const fn or(mac: &'static str, windows: &'static str) -> &'static str {
    if cfg!(windows) {
        windows
    } else {
        mac
    }
}

/// Every menu-bar item with a (possible) shortcut, in menu order. The menu
/// takes its accelerators from here (`menu::build`).
pub const ACTIONS: &[Action] = &[
    act("settings", "Settings…", "Foxlite", "CmdOrCtrl+Comma"),
    act("new-tab", "New Tab", "File", "CmdOrCtrl+KeyT"),
    act("new-window", "New Window", "File", "CmdOrCtrl+KeyN"),
    act(
        "new-incognito",
        "New Private Tab",
        "File",
        "Shift+CmdOrCtrl+KeyN",
    ),
    act(
        "reopen-tab",
        "Reopen Closed Tab",
        "File",
        "Shift+CmdOrCtrl+KeyT",
    ),
    act("open-file", "Open File…", "File", "CmdOrCtrl+KeyO"),
    act("close-tab", "Close Tab", "File", "CmdOrCtrl+KeyW"),
    act("print", "Print…", "File", "CmdOrCtrl+KeyP"),
    // Web apps (`webapp`): the browser's install item, and items of an
    // installed app's own menus (apps read these bindings too).
    act("install-app", "Install Page as App…", "File", ""),
    act("open-in-foxlite", "Open in Foxlite (web apps)", "File", ""),
    act(
        "reset-permissions",
        "Reset Site Permissions (web apps)",
        "File",
        "",
    ),
    act("uninstall-app", "Uninstall App… (web apps)", "File", ""),
    act("paste-go", "Paste and Go", "Edit", ""),
    // ⇧⌘C as in Arc. (Not ⇧⌘V: web apps use that for "paste as plain
    // text", and a menu accelerator would take it from every page.)
    act(
        "copy-link",
        "Copy Page Link",
        "Edit",
        "Shift+CmdOrCtrl+KeyC",
    ),
    act(
        "fill-password",
        "Fill Password…",
        "Edit",
        "CmdOrCtrl+Backslash",
    ),
    act("find", "Find…", "Edit", "CmdOrCtrl+KeyF"),
    act("find-next", "Find Next", "Edit", "CmdOrCtrl+KeyG"),
    act(
        "find-previous",
        "Find Previous",
        "Edit",
        "Shift+CmdOrCtrl+KeyG",
    ),
    act("focus-address", "Open Location…", "Edit", "CmdOrCtrl+KeyL"),
    act(
        "search-tabs",
        "Search Tabs…",
        "Edit",
        "Shift+CmdOrCtrl+KeyA",
    ),
    act("reload", "Reload", "View", "CmdOrCtrl+KeyR"),
    act("stop", "Stop", "View", "CmdOrCtrl+Period"),
    act("zoom-in", "Zoom In", "View", "CmdOrCtrl+Equal"),
    act("zoom-out", "Zoom Out", "View", "CmdOrCtrl+Minus"),
    act("zoom-reset", "Actual Size", "View", "CmdOrCtrl+Digit0"),
    act(
        "toggle-bookmarks",
        "Toggle Bookmarks Bar",
        "View",
        "Shift+CmdOrCtrl+KeyB",
    ),
    // ⌥⌘L as in Safari.
    act(
        "downloads",
        "Downloads",
        "View",
        or("Alt+CmdOrCtrl+KeyL", "CmdOrCtrl+KeyJ"),
    ),
    act(
        "toggle-vertical-tabs",
        "Toggle Vertical Tabs",
        "View",
        "Shift+CmdOrCtrl+KeyS",
    ),
    // Layouts (`layout::Layout`): pick one directly, or step in and out of
    // zen (⇧⌘F, Chromium's "toolbar in full screen" key) and collapse the
    // sidebar to its rail.
    act("layout-standard", "Standard Layout", "View", ""),
    act("layout-compact", "Compact Layout", "View", ""),
    act("layout-sidebar", "Sidebar Layout", "View", ""),
    act("layout-zen", "Zen Layout", "View", ""),
    act(
        "toggle-toolbar",
        "Toggle Toolbar",
        "View",
        "Shift+CmdOrCtrl+KeyF",
    ),
    act(
        "toggle-sidebar-collapse",
        "Collapse Sidebar",
        "View",
        or("Alt+CmdOrCtrl+KeyS", "Shift+CmdOrCtrl+KeyL"),
    ),
    // Split view (`split.rs`): ⌃⌘S, S for split. Not ⌃⇧= as in Arc: AppKit
    // matches a menu key equivalent against the typed character with Shift
    // applied ("+"), so muda's "=" + Shift never fires. Not ⌘\ either (1Password's
    // global fill key), nor ⌃⌥ (VoiceOver's keys).
    act(
        "toggle-split",
        "Split View",
        "View",
        or("Ctrl+CmdOrCtrl+KeyS", "Shift+CmdOrCtrl+KeyE"),
    ),
    act("swap-split", "Swap Split Sides", "View", ""),
    act("focus-other-pane", "Focus Other Pane", "View", ""),
    // (Safari's ⇧⌘R is Reload Ignoring Cache here.)
    act(
        "reader",
        "Toggle Reader",
        "View",
        or("Alt+CmdOrCtrl+KeyR", "F9"),
    ),
    act("translate", "Translate Page", "View", ""),
    act(
        "back",
        "Back",
        "History",
        or("CmdOrCtrl+BracketLeft", "Alt+ArrowLeft"),
    ),
    act(
        "forward",
        "Forward",
        "History",
        or("CmdOrCtrl+BracketRight", "Alt+ArrowRight"),
    ),
    act(
        "show-history",
        "Show All History",
        "History",
        or("CmdOrCtrl+KeyY", "CmdOrCtrl+KeyH"),
    ),
    act("reopen-session", "Reopen Last Session", "History", ""),
    act(
        "bookmark",
        "Bookmark This Page",
        "Bookmarks",
        "CmdOrCtrl+KeyD",
    ),
    act(
        "devtools",
        "Toggle Web Inspector",
        "Develop",
        or("Alt+CmdOrCtrl+KeyI", "Shift+CmdOrCtrl+KeyI"),
    ),
    act(
        "view-source",
        "View Page Source",
        "Develop",
        or("Alt+CmdOrCtrl+KeyU", "CmdOrCtrl+KeyU"),
    ),
    act(
        "reload-nocache",
        "Reload Ignoring Cache",
        "Develop",
        "Shift+CmdOrCtrl+KeyR",
    ),
    act(
        "clear-site-data",
        "Clear Cookies & Site Data",
        "Develop",
        "",
    ),
    // ⌃⇥ by recent use (the switcher follows these two), strip order below.
    act("next-tab", "Show Next Tab", "Window", "Ctrl+Tab"),
    act("prev-tab", "Show Previous Tab", "Window", "Ctrl+Shift+Tab"),
    act(
        "strip-next",
        "Select Next Tab",
        "Window",
        or("Shift+CmdOrCtrl+BracketRight", "CmdOrCtrl+PageDown"),
    ),
    act(
        "strip-prev",
        "Select Previous Tab",
        "Window",
        or("Shift+CmdOrCtrl+BracketLeft", "CmdOrCtrl+PageUp"),
    ),
    // Tab groups (`groups.rs`).
    act("new-tab-group", "New Tab Group", "Window", ""),
    act("remove-from-group", "Remove Tab from Group", "Window", ""),
    act("tab-0", "Tab 1", "Window", "CmdOrCtrl+Digit1"),
    act("tab-1", "Tab 2", "Window", "CmdOrCtrl+Digit2"),
    act("tab-2", "Tab 3", "Window", "CmdOrCtrl+Digit3"),
    act("tab-3", "Tab 4", "Window", "CmdOrCtrl+Digit4"),
    act("tab-4", "Tab 5", "Window", "CmdOrCtrl+Digit5"),
    act("tab-5", "Tab 6", "Window", "CmdOrCtrl+Digit6"),
    act("tab-6", "Tab 7", "Window", "CmdOrCtrl+Digit7"),
    act("tab-7", "Tab 8", "Window", "CmdOrCtrl+Digit8"),
    act("tab-last", "Last Tab", "Window", "CmdOrCtrl+Digit9"),
];

/// Combinations macOS or the text system already uses: they're refused, so
/// a Foxlite shortcut never shadows Quit, Copy, Spotlight… (The standard
/// items of our own Edit / app / Window menus are among them.)
#[cfg(not(windows))]
const RESERVED: &[(&str, &str)] = &[
    ("CmdOrCtrl+KeyQ", "Quit"),
    ("CmdOrCtrl+KeyH", "Hide Foxlite"),
    ("Alt+CmdOrCtrl+KeyH", "Hide Others"),
    ("CmdOrCtrl+KeyM", "Minimize"),
    ("CmdOrCtrl+KeyZ", "Undo"),
    ("Shift+CmdOrCtrl+KeyZ", "Redo"),
    ("CmdOrCtrl+KeyX", "Cut"),
    ("CmdOrCtrl+KeyC", "Copy"),
    ("CmdOrCtrl+KeyV", "Paste"),
    ("Alt+Shift+CmdOrCtrl+KeyV", "Paste and Match Style"),
    ("CmdOrCtrl+KeyA", "Select All"),
    ("CmdOrCtrl+Backquote", "switching windows"),
    ("Shift+CmdOrCtrl+Backquote", "switching windows"),
    ("CmdOrCtrl+Tab", "switching apps"),
    ("Shift+CmdOrCtrl+Tab", "switching apps"),
    ("CmdOrCtrl+Space", "Spotlight"),
    ("Ctrl+Space", "input sources"),
    ("Ctrl+CmdOrCtrl+Space", "Emoji & Symbols"),
    ("Ctrl+CmdOrCtrl+KeyF", "full screen"),
    ("Ctrl+CmdOrCtrl+KeyQ", "Lock Screen"),
    ("Ctrl+CmdOrCtrl+KeyD", "Look Up"),
    ("Shift+CmdOrCtrl+Digit3", "screenshots"),
    ("Shift+CmdOrCtrl+Digit4", "screenshots"),
    ("Shift+CmdOrCtrl+Digit5", "screenshots"),
    ("Alt+CmdOrCtrl+Escape", "Force Quit"),
    ("Alt+CmdOrCtrl+KeyD", "the Dock"),
    // Cocoa's Emacs-style text editing keys (address bar, every text field).
    ("Ctrl+KeyA", "text editing"),
    ("Ctrl+KeyB", "text editing"),
    ("Ctrl+KeyD", "text editing"),
    ("Ctrl+KeyE", "text editing"),
    ("Ctrl+KeyF", "text editing"),
    ("Ctrl+KeyH", "text editing"),
    ("Ctrl+KeyK", "text editing"),
    ("Ctrl+KeyN", "text editing"),
    ("Ctrl+KeyO", "text editing"),
    ("Ctrl+KeyP", "text editing"),
    ("Ctrl+KeyT", "text editing"),
    ("Ctrl+KeyV", "text editing"),
    ("Ctrl+KeyY", "text editing"),
];

/// The same for Windows.
#[cfg(windows)]
const RESERVED: &[(&str, &str)] = &[
    ("Ctrl+KeyZ", "Undo"),
    ("Ctrl+KeyY", "Redo"),
    ("Ctrl+Shift+KeyZ", "Redo"),
    ("Ctrl+KeyX", "Cut"),
    ("Ctrl+KeyC", "Copy"),
    ("Ctrl+KeyV", "Paste"),
    ("Ctrl+Shift+KeyV", "Paste as Plain Text"),
    ("Ctrl+KeyA", "Select All"),
    ("Ctrl+Backspace", "text editing"),
    ("Ctrl+Delete", "text editing"),
    ("Ctrl+ArrowLeft", "text editing"),
    ("Ctrl+ArrowRight", "text editing"),
    ("Ctrl+Shift+ArrowLeft", "text editing"),
    ("Ctrl+Shift+ArrowRight", "text editing"),
    ("Ctrl+Home", "text editing"),
    ("Ctrl+End", "text editing"),
    ("Alt+F4", "closing the window"),
    ("Alt+Tab", "switching apps"),
    ("Alt+Shift+Tab", "switching apps"),
    ("Alt+Escape", "switching apps"),
    ("Alt+Space", "the window menu"),
    ("Ctrl+Escape", "the Start menu"),
    ("Ctrl+Shift+Escape", "Task Manager"),
    ("Ctrl+Alt+Delete", "Windows security"),
];

// ---- accelerators -----------------------------------------------------------

/// A key with modifiers. Keys are physical (US layout), like Tauri's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Accel {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// ⌘ on macOS (Ctrl elsewhere — Tauri's `CmdOrCtrl`).
    pub cmd: bool,
    /// Index into `KEYS`.
    key: usize,
}

/// A key: Tauri/DOM code name, macOS virtual key code, how it's shown, and a
/// short alias accepted when parsing ("T", "[", "Up").
struct Key {
    code: &'static str,
    vk: u16,
    glyph: &'static str,
    alias: &'static str,
}

const fn key(code: &'static str, vk: u16, glyph: &'static str, alias: &'static str) -> Key {
    Key {
        code,
        vk,
        glyph,
        alias,
    }
}

#[rustfmt::skip]
const KEYS: &[Key] = &[
    key("KeyA", 0x00, "A", "A"), key("KeyB", 0x0B, "B", "B"), key("KeyC", 0x08, "C", "C"),
    key("KeyD", 0x02, "D", "D"), key("KeyE", 0x0E, "E", "E"), key("KeyF", 0x03, "F", "F"),
    key("KeyG", 0x05, "G", "G"), key("KeyH", 0x04, "H", "H"), key("KeyI", 0x22, "I", "I"),
    key("KeyJ", 0x26, "J", "J"), key("KeyK", 0x28, "K", "K"), key("KeyL", 0x25, "L", "L"),
    key("KeyM", 0x2E, "M", "M"), key("KeyN", 0x2D, "N", "N"), key("KeyO", 0x1F, "O", "O"),
    key("KeyP", 0x23, "P", "P"), key("KeyQ", 0x0C, "Q", "Q"), key("KeyR", 0x0F, "R", "R"),
    key("KeyS", 0x01, "S", "S"), key("KeyT", 0x11, "T", "T"), key("KeyU", 0x20, "U", "U"),
    key("KeyV", 0x09, "V", "V"), key("KeyW", 0x0D, "W", "W"), key("KeyX", 0x07, "X", "X"),
    key("KeyY", 0x10, "Y", "Y"), key("KeyZ", 0x06, "Z", "Z"),
    key("Digit0", 0x1D, "0", "0"), key("Digit1", 0x12, "1", "1"), key("Digit2", 0x13, "2", "2"),
    key("Digit3", 0x14, "3", "3"), key("Digit4", 0x15, "4", "4"), key("Digit5", 0x17, "5", "5"),
    key("Digit6", 0x16, "6", "6"), key("Digit7", 0x1A, "7", "7"), key("Digit8", 0x1C, "8", "8"),
    key("Digit9", 0x19, "9", "9"),
    key("Equal", 0x18, "=", "="), key("Minus", 0x1B, "-", "-"),
    key("BracketLeft", 0x21, "[", "["), key("BracketRight", 0x1E, "]", "]"),
    key("Semicolon", 0x29, ";", ";"), key("Quote", 0x27, "'", "'"),
    key("Comma", 0x2B, ",", ","), key("Period", 0x2F, ".", "."), key("Slash", 0x2C, "/", "/"),
    key("Backslash", 0x2A, "\\", "\\"), key("Backquote", 0x32, "`", "`"),
    key("Tab", 0x30, "⇥", ""), key("Enter", 0x24, "↩", "Return"), key("Space", 0x31, "Space", ""),
    key("Backspace", 0x33, "⌫", ""), key("Delete", 0x75, "⌦", ""), key("Escape", 0x35, "⎋", "Esc"),
    key("ArrowUp", 0x7E, "↑", "Up"), key("ArrowDown", 0x7D, "↓", "Down"),
    key("ArrowLeft", 0x7B, "←", "Left"), key("ArrowRight", 0x7C, "→", "Right"),
    key("Home", 0x73, "↖", ""), key("End", 0x77, "↘", ""),
    key("PageUp", 0x74, "⇞", ""), key("PageDown", 0x79, "⇟", ""),
    key("F1", 0x7A, "F1", ""), key("F2", 0x78, "F2", ""), key("F3", 0x63, "F3", ""),
    key("F4", 0x76, "F4", ""), key("F5", 0x60, "F5", ""), key("F6", 0x61, "F6", ""),
    key("F7", 0x62, "F7", ""), key("F8", 0x64, "F8", ""), key("F9", 0x65, "F9", ""),
    key("F10", 0x6D, "F10", ""), key("F11", 0x67, "F11", ""), key("F12", 0x6F, "F12", ""),
];

/// `NSEventModifierFlags` bits (what the key monitor reports).
pub const NS_SHIFT: usize = 1 << 17;
pub const NS_CTRL: usize = 1 << 18;
pub const NS_ALT: usize = 1 << 19;
pub const NS_CMD: usize = 1 << 20;
const NS_MODS: usize = NS_SHIFT | NS_CTRL | NS_ALT | NS_CMD;

/// macOS virtual key codes the capture treats specially.
const VK_ESCAPE: u16 = 0x35;
const VK_BACKSPACE: u16 = 0x33;
const VK_DELETE: u16 = 0x75;

impl Accel {
    /// Parse a Tauri-style accelerator ("Shift+CmdOrCtrl+KeyT", "Ctrl+Tab",
    /// "CmdOrCtrl+[" …). `None` for "" or anything unknown.
    pub fn parse(s: &str) -> Option<Accel> {
        let s = s.trim();
        let (mods, key) = s.rsplit_once('+').unwrap_or(("", s));
        let key = KEYS.iter().position(|k| {
            k.code.eq_ignore_ascii_case(key.trim())
                || (!k.alias.is_empty() && k.alias.eq_ignore_ascii_case(key.trim()))
        })?;
        let mut a = Accel {
            ctrl: false,
            alt: false,
            shift: false,
            cmd: false,
            key,
        };
        for m in mods.split('+').map(str::trim).filter(|m| !m.is_empty()) {
            match m.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => a.ctrl = true,
                "alt" | "option" => a.alt = true,
                "shift" => a.shift = true,
                "cmd" | "command" | "super" | "meta" | "cmdorctrl" | "cmdorcontrol"
                | "commandorctrl" | "commandorcontrol" => a.cmd = true,
                _ => return None,
            }
        }
        if cfg!(windows) {
            // One key there, whatever it is called.
            a.cmd |= std::mem::take(&mut a.ctrl);
        }
        Some(a)
    }

    /// From a key-down: macOS virtual key code + modifier flags.
    pub fn from_event(vk: u16, flags: usize) -> Option<Accel> {
        let key = KEYS.iter().position(|k| k.vk == vk)?;
        Some(Accel {
            ctrl: flags & NS_CTRL != 0,
            alt: flags & NS_ALT != 0,
            shift: flags & NS_SHIFT != 0,
            cmd: flags & NS_CMD != 0,
            key,
        })
    }

    /// Canonical Tauri accelerator string ("Ctrl+Alt+Shift+CmdOrCtrl+KeyT").
    pub fn to_tauri(self) -> String {
        let mut parts = Vec::with_capacity(5);
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.cmd {
            parts.push("CmdOrCtrl");
        }
        parts.push(KEYS[self.key].code);
        parts.join("+")
    }

    /// How the system's menus write it. macOS: ⌃⌥⇧⌘ then the key ("⇧⌘T");
    /// Windows: "Ctrl+Shift+T".
    pub fn display(self) -> String {
        let mut s = String::new();
        if cfg!(windows) {
            for (on, name) in [
                (self.cmd || self.ctrl, "Ctrl+"),
                (self.alt, "Alt+"),
                (self.shift, "Shift+"),
            ] {
                if on {
                    s.push_str(name);
                }
            }
            s.push_str(match KEYS[self.key].code {
                "Escape" => "Esc",
                "PageUp" => "Page Up",
                "PageDown" => "Page Down",
                c @ ("Tab" | "Enter" | "Backspace" | "Delete" | "Home" | "End") => c,
                _ => KEYS[self.key].glyph,
            });
            return s;
        }
        for (on, glyph) in [
            (self.ctrl, "⌃"),
            (self.alt, "⌥"),
            (self.shift, "⇧"),
            (self.cmd, "⌘"),
        ] {
            if on {
                s.push_str(glyph);
            }
        }
        s.push_str(KEYS[self.key].glyph);
        s
    }

    /// macOS virtual key code of the key.
    pub fn vk(self) -> u16 {
        KEYS[self.key].vk
    }

    /// The modifiers as `NSEventModifierFlags` bits.
    pub fn ns_flags(self) -> usize {
        let mut f = 0;
        if self.ctrl {
            f |= NS_CTRL;
        }
        if self.alt {
            f |= NS_ALT;
        }
        if self.shift {
            f |= NS_SHIFT;
        }
        if self.cmd {
            f |= NS_CMD;
        }
        f
    }

    fn is_function_key(self) -> bool {
        let c = KEYS[self.key].code;
        c.len() > 1 && c.starts_with('F') && c[1..].chars().all(|d| d.is_ascii_digit())
    }
}

// ---- bindings ---------------------------------------------------------------

fn action(id: &str) -> Option<&'static Action> {
    ACTIONS.iter().find(|a| a.id == id)
}

/// The shortcut action `id` has now: the user's override, else the default —
/// unless the user gave that one to another action (a default can be newer
/// than their choice): what they chose keeps working.
pub fn binding(overrides: &BTreeMap<String, String>, id: &str) -> Option<Accel> {
    let default = action(id).map_or("", |a| a.default);
    match overrides.get(id) {
        Some(v) if v.is_empty() => None,
        // An unreadable override (hand-edited file) falls back to the default.
        Some(v) => Accel::parse(v).or_else(|| Accel::parse(default)),
        None => Accel::parse(default).filter(|d| {
            !ACTIONS
                .iter()
                .filter(|other| other.id != id)
                .filter_map(|other| overrides.get(other.id))
                .any(|v| Accel::parse(v) == Some(*d))
        }),
    }
}

/// The action whose shortcut `accel` is now. (Where there is no menu bar to
/// know them: `win::keys`.)
#[cfg(windows)]
pub fn action_for(app: &AppHandle, accel: Accel) -> Option<&'static str> {
    let overrides = current_overrides(app);
    ACTIONS
        .iter()
        .find(|a| binding(&overrides, a.id) == Some(accel))
        .map(|a| a.id)
}

/// Record `accel` (None = no shortcut) for `id`, storing only a difference
/// from the default.
pub fn set_override(overrides: &mut BTreeMap<String, String>, id: &str, accel: Option<Accel>) {
    let default = Accel::parse(action(id).map_or("", |a| a.default));
    if accel == default {
        overrides.remove(id);
    } else {
        overrides.insert(
            id.to_string(),
            accel.map(Accel::to_tauri).unwrap_or_default(),
        );
    }
}

/// Whether `accel` can become `id`'s shortcut.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Ok,
    /// Needs ⌘ or ⌃ (or a function key): ⇧ / ⌥ alone type characters.
    NeedsModifier,
    /// macOS or the text system uses it (for what).
    Reserved(&'static str),
    /// Another Foxlite action has it (its id).
    TakenBy(&'static str),
}

pub fn check(overrides: &BTreeMap<String, String>, id: &str, accel: Accel) -> Verdict {
    // (Alt with a letter types nothing on Windows.)
    let alt = cfg!(windows) && accel.alt;
    if !(accel.cmd || accel.ctrl || alt || accel.is_function_key()) {
        return Verdict::NeedsModifier;
    }
    if let Some((_, what)) = RESERVED
        .iter()
        .find(|(s, _)| Accel::parse(s) == Some(accel))
    {
        return Verdict::Reserved(what);
    }
    match ACTIONS
        .iter()
        .find(|a| a.id != id && binding(overrides, a.id) == Some(accel))
    {
        Some(other) => Verdict::TakenBy(other.id),
        None => Verdict::Ok,
    }
}

/// Human message for a verdict ("" when fine).
fn message(v: &Verdict, accel: Accel) -> String {
    let keys = accel.display();
    match v {
        Verdict::Ok => String::new(),
        Verdict::NeedsModifier if cfg!(windows) => {
            "Use Ctrl or Alt in a shortcut — other keys type characters.".into()
        }
        Verdict::NeedsModifier => {
            "Use ⌘ or ⌃ in a shortcut — ⇧ and ⌥ alone type characters.".into()
        }
        Verdict::Reserved(what) => {
            let system = if cfg!(windows) { "Windows" } else { "macOS" };
            format!("{keys} is reserved by {system} ({what}).")
        }
        Verdict::TakenBy(id) => format!(
            "{keys} is used by “{}”.",
            action(id).map_or(*id, |a| a.label)
        ),
    }
}

/// Accelerator string for menu item `id` right now ("" = none) — what
/// `menu::build` puts on the item.
pub fn accelerator(app: &AppHandle, id: &str) -> String {
    let overrides = current_overrides(app);
    binding(&overrides, id)
        .map(Accel::to_tauri)
        .unwrap_or_default()
}

/// The overrides, or none while the store isn't loaded yet (the menu is
/// first built before setup).
fn current_overrides(app: &AppHandle) -> BTreeMap<String, String> {
    use tauri::Manager;
    app.try_state::<std::sync::Mutex<store::Store>>()
        .map(|s| {
            s.lock()
                .unwrap_or_else(|e| e.into_inner())
                .settings
                .shortcuts
                .clone()
        })
        .unwrap_or_default()
}

/// Action id → how its shortcut reads ("⇧⌘T"), for the chrome's tooltips.
pub fn display_map(overrides: &BTreeMap<String, String>) -> BTreeMap<&'static str, String> {
    ACTIONS
        .iter()
        .filter_map(|a| Some((a.id, binding(overrides, a.id)?.display())))
        .collect()
}

// ---- applying ---------------------------------------------------------------

/// Setup: put the saved shortcuts (and the profiles) on the menu, built with
/// the defaults before the store was loaded, and the shortcuts on the
/// switcher's key monitor.
pub fn init(app: &AppHandle) {
    let shortcuts = !store::lock(app).settings.shortcuts.is_empty();
    if shortcuts || !crate::profiles::views_if_several(app).is_empty() {
        rebuild_menu(app);
    } else {
        crate::edit_menu::fill();
    }
    sync_switcher(app);
}

/// The bindings changed: save, rebuild the menu, tell the chrome and any
/// open settings page.
fn apply(app: &AppHandle) {
    store::touch(app, Dirty::Settings);
    rebuild_menu(app);
    sync_switcher(app);
    tabs::emit_chrome_data(app);
    let _ = app.emit("shortcuts-changed", ());
}

/// Build the menu bar afresh (a shortcut or the profile list changed).
pub(crate) fn rebuild_menu(app: &AppHandle) {
    if cfg!(windows) {
        return; // No menu bar: ☰ is made anew each time, `win::keys` asks.
    }
    match crate::menu::build(app) {
        Ok(menu) => {
            let _ = app.set_menu(menu);
        }
        Err(e) => crate::dbg_log!("menu rebuild failed: {e}"),
    }
    crate::edit_menu::fill();
    crate::translate::menu_rebuilt(app);
    crate::webapp::menu_rebuilt(app);
    crate::reopen::menu_rebuilt(app);
}

/// The ⌃⇥ switcher listens for whatever "Show Next / Previous Tab" are
/// bound to.
fn sync_switcher(app: &AppHandle) {
    let overrides = store::lock(app).settings.shortcuts.clone();
    let keys = |id| binding(&overrides, id).map(|a| (a.vk(), a.ns_flags()));
    native::set_switcher_keys(keys("next-tab"), keys("prev-tab"));
}

// ---- IPC: settings page -----------------------------------------------------

/// One row of Settings ▸ Keyboard shortcuts.
#[derive(Serialize)]
pub struct ShortcutRow {
    id: &'static str,
    label: &'static str,
    menu: &'static str,
    /// "⇧⌘T", or "" for none.
    keys: String,
    default_keys: String,
    /// Differs from the default.
    custom: bool,
}

#[tauri::command]
pub fn get_shortcuts(app: AppHandle) -> Vec<ShortcutRow> {
    let overrides = store::lock(&app).settings.shortcuts.clone();
    ACTIONS
        .iter()
        .map(|a| ShortcutRow {
            id: a.id,
            label: a.label,
            menu: a.menu,
            keys: binding(&overrides, a.id)
                .map(Accel::display)
                .unwrap_or_default(),
            default_keys: Accel::parse(a.default)
                .map(Accel::display)
                .unwrap_or_default(),
            custom: overrides.contains_key(a.id),
        })
        .collect()
}

/// Outcome of `set_shortcut`.
#[derive(Serialize)]
pub struct SetResult {
    ok: bool,
    message: String,
    /// The action that has the combination (when not `ok` because of it).
    taken_by: String,
}

/// Give action `id` the shortcut `accel` (Tauri format; "" = none). With
/// `replace`, another action holding it loses it.
#[tauri::command]
pub fn set_shortcut(app: AppHandle, id: String, accel: String, replace: bool) -> SetResult {
    let fail = |message: String, taken_by: &str| SetResult {
        ok: false,
        message,
        taken_by: taken_by.to_string(),
    };
    if action(&id).is_none() {
        return fail("Unknown action.".into(), "");
    }
    let new = if accel.trim().is_empty() {
        None
    } else {
        match Accel::parse(&accel) {
            Some(a) => Some(a),
            None => return fail("That key can't be used in a shortcut.".into(), ""),
        }
    };
    {
        let mut s = store::lock(&app);
        let overrides = &mut s.settings.shortcuts;
        if let Some(a) = new {
            match check(overrides, &id, a) {
                Verdict::Ok => {}
                Verdict::TakenBy(other) if replace => set_override(overrides, other, None),
                v @ Verdict::TakenBy(other) => return fail(message(&v, a), other),
                v => return fail(message(&v, a), ""),
            }
        }
        set_override(overrides, &id, new);
    }
    apply(&app);
    SetResult {
        ok: true,
        message: String::new(),
        taken_by: String::new(),
    }
}

/// Reset one action's shortcut (`id`), or all of them (`null`).
#[tauri::command]
pub fn reset_shortcuts(app: AppHandle, id: Option<String>) {
    {
        let mut s = store::lock(&app);
        match id {
            Some(id) => {
                s.settings.shortcuts.remove(&id);
            }
            None => s.settings.shortcuts.clear(),
        }
    }
    apply(&app);
}

/// What the capture recorded (event `shortcut-captured`, to the page that
/// asked).
#[derive(Serialize, Clone, Default)]
pub struct Captured {
    /// Esc (or the capture timed out): nothing recorded.
    cancelled: bool,
    /// ⌫ / ⌦ alone: remove the shortcut.
    clear: bool,
    /// Tauri accelerator and its display form.
    accel: String,
    keys: String,
    /// Why it can't be used as is: "" | "modifier" | "reserved" | "taken" |
    /// "key".
    problem: &'static str,
    message: String,
    /// The action that has it now (problem = "taken").
    taken_by: String,
}

/// Increments per capture request, so a stale time-out leaves a newer
/// capture alone.
static CAPTURE_GEN: AtomicU64 = AtomicU64::new(0);

/// A capture that nobody completes gives the keyboard back after this.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(20);

/// Start (or stop) recording a shortcut for action `id`: the next key-down
/// anywhere in the app is reported to the calling page and goes nowhere
/// else.
#[tauri::command]
pub fn capture_shortcut(app: AppHandle, webview: tauri::Webview, id: String, start: bool) {
    let label = webview.label().to_string();
    begin_capture(&app, label, id, start);
}

/// See `capture_shortcut` (also used by the self-test).
pub fn begin_capture(app: &AppHandle, label: String, id: String, start: bool) {
    let gen = CAPTURE_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    let h = app.clone();
    let _ = app.run_on_main_thread(move || {
        if !start {
            native::set_key_capture(None);
            return;
        }
        let inner = h.clone();
        let to = label.clone();
        native::set_key_capture(Some(Box::new(move |vk, flags| {
            let captured = interpret(&inner, &id, vk, flags);
            crate::dbg_log!("shortcut capture: {} {}", captured.keys, captured.problem);
            let _ = inner.emit_to(to.as_str(), "shortcut-captured", captured);
        })));
        // Never leave the keyboard captured (page closed mid-recording…).
        let t = h.clone();
        let _ = std::thread::Builder::new()
            .name("foxlite-capture-timeout".into())
            .spawn(move || {
                std::thread::sleep(CAPTURE_TIMEOUT);
                let inner = t.clone();
                let _ = t.run_on_main_thread(move || {
                    if CAPTURE_GEN.load(Ordering::Acquire) == gen && native::key_capture_active() {
                        native::set_key_capture(None);
                        let _ = inner.emit_to(
                            label.as_str(),
                            "shortcut-captured",
                            Captured {
                                cancelled: true,
                                ..Default::default()
                            },
                        );
                    }
                });
            });
    });
}

/// Turn a captured key-down into what the page shows.
fn interpret(app: &AppHandle, id: &str, vk: u16, flags: usize) -> Captured {
    let mods = flags & NS_MODS;
    if mods == 0 && vk == VK_ESCAPE {
        return Captured {
            cancelled: true,
            ..Default::default()
        };
    }
    if mods == 0 && (vk == VK_BACKSPACE || vk == VK_DELETE) {
        return Captured {
            clear: true,
            ..Default::default()
        };
    }
    let Some(accel) = Accel::from_event(vk, mods) else {
        return Captured {
            problem: "key",
            message: "That key can't be used in a shortcut.".into(),
            ..Default::default()
        };
    };
    let overrides = store::lock(app).settings.shortcuts.clone();
    let verdict = check(&overrides, id, accel);
    Captured {
        accel: accel.to_tauri(),
        keys: accel.display(),
        problem: match verdict {
            Verdict::Ok => "",
            Verdict::NeedsModifier => "modifier",
            Verdict::Reserved(_) => "reserved",
            Verdict::TakenBy(_) => "taken",
        },
        message: message(&verdict, accel),
        taken_by: match verdict {
            Verdict::TakenBy(other) => other.to_string(),
            _ => String::new(),
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> Accel {
        Accel::parse(s).unwrap_or_else(|| panic!("parse {s}"))
    }

    #[test]
    fn every_default_parses_and_round_trips() {
        for act in ACTIONS {
            if act.default.is_empty() {
                continue;
            }
            let acc = a(act.default);
            assert_eq!(Accel::parse(&acc.to_tauri()), Some(acc), "{}", act.id);
            assert_eq!(Accel::from_event(acc.vk(), acc.ns_flags()), Some(acc));
        }
        for (s, _) in RESERVED {
            a(s);
        }
    }

    #[test]
    fn ids_are_unique() {
        for (i, x) in ACTIONS.iter().enumerate() {
            assert!(ACTIONS[i + 1..].iter().all(|y| y.id != x.id), "{}", x.id);
        }
    }

    #[test]
    fn parses_tauri_spellings() {
        assert_eq!(a("CmdOrCtrl+T"), a("CmdOrCtrl+KeyT"));
        assert_eq!(a("Shift+CmdOrCtrl+["), a("Shift+Cmd+BracketLeft"));
        assert_eq!(a("CmdOrCtrl+-"), a("Command+Minus"));
        assert_eq!(a("Option+Super+i"), a("Alt+CmdOrCtrl+KeyI"));
        assert_eq!(a("Control+Shift+Tab"), a("Ctrl+Shift+Tab"));
        assert_eq!(a("F5").to_tauri(), "F5");
        assert_eq!(Accel::parse(""), None);
        assert_eq!(Accel::parse("CmdOrCtrl+"), None);
        assert_eq!(Accel::parse("Hyper+T"), None);
        assert_eq!(Accel::parse("CmdOrCtrl+Banana"), None);
    }

    #[test]
    #[cfg(windows)]
    fn formats_like_windows_menus() {
        assert_eq!(a("Shift+CmdOrCtrl+KeyT").display(), "Ctrl+Shift+T");
        assert_eq!(a("Ctrl+Tab").display(), "Ctrl+Tab");
        assert_eq!(a("Ctrl+Tab"), a("CmdOrCtrl+Tab"), "one key");
        assert_eq!(a("Alt+ArrowLeft").display(), "Alt+←");
        assert_eq!(a("CmdOrCtrl+PageDown").display(), "Ctrl+Page Down");
        assert_eq!(a("F9").display(), "F9");
        assert_eq!(
            a("Ctrl+Shift+Alt+1").to_tauri(),
            "Alt+Shift+CmdOrCtrl+Digit1"
        );
    }

    #[test]
    #[cfg(windows)]
    fn windows_has_its_own_keys() {
        let none = BTreeMap::new();
        for (keys, want) in [
            ("Alt+F4", Verdict::Reserved("closing the window")),
            ("Ctrl+KeyC", Verdict::Reserved("Copy")),
            ("Ctrl+KeyJ", Verdict::TakenBy("downloads")),
            ("Alt+KeyK", Verdict::Ok),
            ("Shift+KeyK", Verdict::NeedsModifier),
        ] {
            assert_eq!(check(&none, "new-tab", a(keys)), want, "{keys}");
        }
        assert_eq!(check(&none, "back", a("Alt+ArrowLeft")), Verdict::Ok);
        // Every default has a key of its own, and none is Windows'.
        for x in ACTIONS.iter().filter(|x| !x.default.is_empty()) {
            assert_eq!(check(&none, x.id, a(x.default)), Verdict::Ok, "{}", x.id);
        }
    }

    #[test]
    #[cfg(not(windows))]
    fn formats_like_macos_menus() {
        assert_eq!(a("Shift+CmdOrCtrl+KeyT").display(), "⇧⌘T");
        assert_eq!(a("CmdOrCtrl+Shift+Ctrl+Alt+KeyK").display(), "⌃⌥⇧⌘K");
        assert_eq!(a("Ctrl+Tab").display(), "⌃⇥");
        assert_eq!(a("Alt+CmdOrCtrl+KeyI").display(), "⌥⌘I");
        assert_eq!(a("CmdOrCtrl+BracketLeft").display(), "⌘[");
        assert_eq!(a("CmdOrCtrl+Comma").display(), "⌘,");
        assert_eq!(a("Shift+CmdOrCtrl+T").to_tauri(), "Shift+CmdOrCtrl+KeyT");
        assert_eq!(
            a("Cmd+Ctrl+Shift+Alt+1").to_tauri(),
            "Ctrl+Alt+Shift+CmdOrCtrl+Digit1"
        );
    }

    #[test]
    fn reads_key_events() {
        // ⌥⌘K: K = 0x28.
        let k = Accel::from_event(0x28, NS_ALT | NS_CMD | (1 << 16)).unwrap();
        assert_eq!(k.to_tauri(), "Alt+CmdOrCtrl+KeyK");
        assert_eq!(Accel::from_event(0x7F, NS_CMD), None, "unknown key");
    }

    #[test]
    #[cfg(not(windows))]
    fn conflicts_are_found() {
        let none = BTreeMap::new();
        assert_eq!(
            check(&none, "new-tab", a("CmdOrCtrl+KeyT")),
            Verdict::Ok,
            "its own"
        );
        assert_eq!(
            check(&none, "new-tab", a("CmdOrCtrl+KeyW")),
            Verdict::TakenBy("close-tab")
        );
        assert_eq!(
            check(&none, "new-tab", a("CmdOrCtrl+KeyC")),
            Verdict::Reserved("Copy")
        );
        assert_eq!(
            check(&none, "new-tab", a("CmdOrCtrl+KeyQ")),
            Verdict::Reserved("Quit")
        );
        assert_eq!(
            check(&none, "new-tab", a("Ctrl+KeyA")),
            Verdict::Reserved("text editing")
        );
        assert_eq!(check(&none, "new-tab", a("KeyT")), Verdict::NeedsModifier);
        assert_eq!(
            check(&none, "new-tab", a("Shift+Alt+KeyT")),
            Verdict::NeedsModifier
        );
        assert_eq!(check(&none, "new-tab", a("F6")), Verdict::Ok);
        assert_eq!(
            check(&none, "new-tab", a("Alt+CmdOrCtrl+KeyK")),
            Verdict::Ok
        );
        assert_eq!(
            check(&none, "strip-next", a("Ctrl+Tab")),
            Verdict::TakenBy("next-tab"),
            "the switcher's keys count"
        );
        // Once close-tab moves away, ⌘W is free; a rebound action is found
        // by its new keys.
        let mut moved = BTreeMap::new();
        set_override(&mut moved, "close-tab", Some(a("Alt+CmdOrCtrl+KeyW")));
        assert_eq!(check(&moved, "new-tab", a("CmdOrCtrl+KeyW")), Verdict::Ok);
        assert_eq!(
            check(&moved, "new-tab", a("Alt+CmdOrCtrl+KeyW")),
            Verdict::TakenBy("close-tab")
        );
    }

    #[test]
    fn only_overrides_are_stored() {
        let mut o = BTreeMap::new();
        set_override(&mut o, "new-tab", Some(a("Alt+CmdOrCtrl+KeyK")));
        assert_eq!(
            o.get("new-tab").map(String::as_str),
            Some("Alt+CmdOrCtrl+KeyK")
        );
        assert_eq!(binding(&o, "new-tab"), Some(a("Alt+CmdOrCtrl+KeyK")));
        set_override(&mut o, "new-tab", Some(a("CmdOrCtrl+T")));
        assert!(o.is_empty(), "back to the default = no override");
        set_override(&mut o, "reload", None);
        assert_eq!(o.get("reload").map(String::as_str), Some(""));
        assert_eq!(binding(&o, "reload"), None);
        set_override(&mut o, "paste-go", None);
        assert!(
            !o.contains_key("paste-go"),
            "no default, no shortcut: nothing to store"
        );
        // A hand-edited, unreadable value falls back to the default.
        o.insert("find".into(), "Cmd+Nonsense".into());
        assert_eq!(binding(&o, "find"), Some(a("CmdOrCtrl+KeyF")));
    }

    #[test]
    fn a_newer_default_gives_way_to_the_users_choice() {
        // Chosen before ⌘\ filled in passwords.
        let mut o = BTreeMap::new();
        let taken = action("fill-password").unwrap().default;
        o.insert("find".to_string(), taken.to_string());
        assert_eq!(binding(&o, "find"), Some(a(taken)));
        assert_eq!(binding(&o, "fill-password"), None);
        assert_eq!(
            check(&o, "fill-password", a(taken)),
            Verdict::TakenBy("find")
        );
        // One action has a key at most, whatever the user chose.
        o.insert("reload".into(), "CmdOrCtrl+KeyF".into());
        let mut keys: Vec<_> = ACTIONS.iter().filter_map(|x| binding(&o, x.id)).collect();
        let n = keys.len();
        keys.dedup_by(|x, y| x == y);
        let unique = keys
            .iter()
            .enumerate()
            .all(|(i, k)| !keys[i + 1..].contains(k));
        assert!(unique && keys.len() == n);
        // An id this version doesn't know blocks nothing.
        o.clear();
        o.insert("gone".into(), taken.into());
        assert_eq!(binding(&o, "fill-password"), Some(a(taken)));
    }

    #[test]
    fn old_settings_files_load() {
        let s: store::Settings = serde_json::from_str(r#"{"theme":"light"}"#).unwrap();
        assert!(s.shortcuts.is_empty());
        let s: store::Settings =
            serde_json::from_str(r#"{"shortcuts":{"new-tab":"Alt+CmdOrCtrl+KeyK"}}"#).unwrap();
        assert_eq!(
            binding(&s.shortcuts, "new-tab"),
            Some(a("Alt+CmdOrCtrl+KeyK"))
        );
    }
}
