//! The browser's keys while the keyboard is in the developer tools.
//!
//! What is typed there goes to WebView2's process, and Foxlite hears nothing
//! of it. So it asks Windows for the few keys that are the browser's in any
//! case (a new tab, the next one, closing the tools …) for exactly as long as
//! the keyboard is there: other programs, and the tools' own keys, never miss
//! one. Windows doesn't give away F12, which is looked at instead.
//! Main thread.

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::{keys, later};
use crate::shortcuts::{self, Accel};

/// Close the tools: in a window of their own, the only one that is not
/// theirs.
const CLOSE: &str = "devtools";

/// As in other browsers, the tools keep the rest: Ctrl+F searches in them,
/// Ctrl+L clears their console …
const ACTIONS: &[&str] = &[
    CLOSE,
    "new-tab",
    "new-window",
    "new-incognito",
    "reopen-tab",
    "close-tab",
    "search-tabs",
    "next-tab",
    "prev-tab",
    "strip-next",
    "strip-prev",
    "tab-0",
    "tab-1",
    "tab-2",
    "tab-3",
    "tab-4",
    "tab-5",
    "tab-6",
    "tab-7",
    "tab-8",
];

/// Of those `keys` has beside the shortcuts.
const MORE: &[(VIRTUAL_KEY, usize)] = &[
    (VK_F4, shortcuts::NS_CMD),
    (VK_F11, 0),
    (VK_D, shortcuts::NS_ALT),
];

/// How often to look at F12, in ms (a key is down for longer), and whether
/// the keyboard is still there: Windows may tell a moment before it is so.
const LOOK: u32 = 30;
const TIMER: usize = 1;

/// The keyboard is in some tools.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Typing {
    /// The one of our windows that gets the keys.
    pub window: HWND,
    /// They are in a window of their own.
    pub apart: bool,
}

thread_local! {
    static HOOKS: RefCell<Vec<HWINEVENTHOOK>> = const { RefCell::new(Vec::new()) };
    static HOLDS: Cell<Option<Typing>> = const { Cell::new(None) };
    /// F12 was up since the keyboard came: the press that opened the tools
    /// doesn't close them.
    static WAS_UP: Cell<bool> = const { Cell::new(false) };
}

/// There are tools, of browser process `process`: follow the keyboard, and
/// hear of it when their windows go, wherever they are.
pub fn follow(process: u32) {
    let ours = std::process::id();
    let hook = |event, process| unsafe {
        let how = WINEVENT_OUTOFCONTEXT;
        SetWinEventHook(event, event, None, Some(on_event), process, 0, how)
    };
    HOOKS.with(|h| {
        let mut h = h.borrow_mut();
        if h.is_empty() {
            h.push(hook(EVENT_SYSTEM_FOREGROUND, 0));
            h.push(hook(EVENT_OBJECT_FOCUS, ours));
            h.push(hook(EVENT_OBJECT_FOCUS, process));
            h.push(hook(EVENT_OBJECT_DESTROY, process));
        }
    });
    look();
}

/// There are none any more.
pub fn stop() {
    for h in HOOKS.take() {
        let _ = unsafe { UnhookWinEvent(h) };
    }
    give_back();
}

unsafe extern "system" fn on_event(
    _: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    if event != EVENT_OBJECT_DESTROY {
        // (The shortcuts are asked for, which may be in use right now.)
        later(look);
    } else if object == OBJID_WINDOW.0 {
        later(move || super::tools::forget_window(hwnd));
    }
}

fn look() {
    let now = super::tools::with_keyboard();
    if HOLDS.with(Cell::get) == now {
        return;
    }
    give_back();
    if let Some(at) = now {
        ask_for(at);
    }
}

fn give_back() {
    if let Some(Typing { window, .. }) = HOLDS.with(Cell::take) {
        unsafe {
            for id in 0..(ACTIONS.len() + MORE.len()) as i32 {
                let _ = UnregisterHotKey(Some(window), id);
            }
            let _ = KillTimer(Some(window), TIMER);
        }
    }
}

fn ask_for(at: Typing) {
    let Some(app) = super::app() else { return };
    let Typing { window, apart } = at;
    let bound = ACTIONS.iter().map(|id| {
        let keys = Accel::parse(&shortcuts::accelerator(app, id))?;
        let key = keys::from_mac(keys.vk())?;
        Some((key, keys.ns_flags(), keys::repeats(id)))
    });
    let more = MORE.iter().map(|(key, flags)| Some((key.0, *flags, false)));
    for (id, wanted) in bound.chain(more).enumerate() {
        let Some((key, flags, repeats)) = wanted.filter(|_| !apart || is_close(id)) else {
            continue;
        };
        let mut with = HOT_KEY_MODIFIERS(0);
        for (bit, held) in [
            (shortcuts::NS_CMD | shortcuts::NS_CTRL, MOD_CONTROL),
            (shortcuts::NS_ALT, MOD_ALT),
            (shortcuts::NS_SHIFT, MOD_SHIFT),
        ] {
            if flags & bit != 0 {
                with |= held;
            }
        }
        // (A key alone, but for F1 … F24, would be missed in typing.)
        if with.0 == 0 && !(VK_F1.0..=VK_F24.0).contains(&key) {
            continue;
        }
        if !repeats {
            with |= MOD_NOREPEAT;
        }
        // Another program may have it: then it is that one's.
        let _ = unsafe { RegisterHotKey(Some(window), id as i32, with, u32::from(key)) };
    }
    HOLDS.with(|h| h.set(Some(at)));
    WAS_UP.with(|w| w.set(false));
    unsafe { SetTimer(Some(window), TIMER, LOOK, None) };
}

fn is_close(id: usize) -> bool {
    ACTIONS.get(id) == Some(&CLOSE)
}

/// `WM_HOTKEY` for `window`.
pub fn pressed(window: HWND, id: WPARAM, lparam: LPARAM) {
    if is_close(id.0) {
        super::tools::close_in(window);
        return;
    }
    let with = HOT_KEY_MODIFIERS(lparam.0 as u32 & 0xffff);
    let mut flags = 0;
    for (held, bit) in [
        (MOD_CONTROL, shortcuts::NS_CMD),
        (MOD_ALT, shortcuts::NS_ALT),
        (MOD_SHIFT, shortcuts::NS_SHIFT),
    ] {
        if with.0 & held.0 != 0 {
            flags |= bit;
        }
    }
    keys::from_tools((lparam.0 >> 16) as u16, flags);
}

/// `WM_TIMER` for `window`.
pub fn timer(window: HWND, wparam: WPARAM) {
    look();
    if wparam.0 != TIMER || HOLDS.with(Cell::get).is_none() {
        return;
    }
    let state = unsafe { GetAsyncKeyState(i32::from(VK_F12.0)) };
    if !WAS_UP.with(Cell::get) {
        WAS_UP.with(|w| w.set(state >= 0));
    } else if state != 0 {
        // (Down, or pressed since the last look.)
        WAS_UP.with(|w| w.set(false));
        let held = |key: VIRTUAL_KEY| unsafe { GetAsyncKeyState(i32::from(key.0)) } < 0;
        if ![VK_CONTROL, VK_MENU, VK_SHIFT].into_iter().any(held) {
            super::tools::close_in(window);
        }
    }
}
