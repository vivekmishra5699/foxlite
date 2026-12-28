//! Keyboard shortcuts. There is no menu bar to have them: every web view
//! says when a key that might be one is pressed in it, and Foxlite looks it
//! up in the shortcuts of Settings (`shortcuts.rs`), then in a few more that
//! every browser on Windows has.
//!
//! A key goes to the page unless Foxlite uses it.
//!
//! Windows gives the keyboard to the window itself when it comes to the
//! front, or when the web view that had it goes: `window_in_front` hands it
//! on, and `on_queue` sees to the keys that get there first.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{AcceleratorKeyPressedEventHandler, FocusChangedEventHandler};
use windows::core::Interface;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::{after, later, top_window, value, Kind, View};
use crate::native::{KeyAction, KeyCapture, KeyHandler};
use crate::shortcuts::{self, Accel};

thread_local! {
    static HANDLER: RefCell<Option<Rc<KeyHandler>>> = const { RefCell::new(None) };
    static CAPTURE: RefCell<Option<KeyCapture>> = const { RefCell::new(None) };
    /// "Show Next / Previous Tab" are bound to: (key, modifiers).
    static SWITCHER: Cell<[Option<(u16, usize)>; 2]> = const { Cell::new([None, None]) };
    /// Waiting for Ctrl to go up.
    static HELD: Cell<bool> = const { Cell::new(false) };
    /// A self-test holds it (`simulate`).
    static PRETEND: Cell<bool> = const { Cell::new(false) };
    /// The web view that had the keyboard last, by window.
    static LAST: RefCell<HashMap<isize, String>> = RefCell::new(HashMap::new());
}

/// Watch the main thread's messages (`on_queue`), before the first window.
pub fn watch_queue() {
    let r = unsafe { SetWindowsHookExW(WH_GETMESSAGE, Some(on_queue), None, GetCurrentThreadId()) };
    if let Err(e) = r {
        crate::dbg_log!("no hook on the message queue: {e}");
    }
}

/// Keys for a window of ours itself, none of its web views having the
/// keyboard. The window library (tao 0.35) must not see them: it looks for
/// the next key while it holds a lock, and any other message that comes in
/// through that and wants the same lock stops Foxlite for good.
unsafe extern "system" fn on_queue(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && wparam.0 == PM_REMOVE.0 as usize {
        // Safety: what a WH_GETMESSAGE hook is given; it may change it.
        let msg = unsafe { &mut *(lparam.0 as *mut MSG) };
        if (WM_KEYFIRST..=WM_KEYLAST).contains(&msg.message) && is_app_window(msg.hwnd) {
            own_key(msg);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Is this one of the windows that the window library made?
fn is_app_window(hwnd: HWND) -> bool {
    let mut name = [0u16; 32];
    let n = unsafe { GetClassNameW(hwnd, &mut name) }.max(0) as usize;
    String::from_utf16_lossy(&name[..n]) == APP_WINDOW_CLASS
}

/// What Tauri calls them.
const APP_WINDOW_CLASS: &str = "Tauri Window";

fn own_key(msg: &mut MSG) {
    let key = msg.wParam.0 as u16;
    match msg.message {
        // Alt+F4: Windows makes it a wish to close.
        WM_SYSKEYDOWN if key == VK_F4.0 => return,
        // Alt+Space: the window's own menu.
        WM_SYSKEYDOWN if key == VK_SPACE.0 => {
            let (command, space) = (WPARAM(SC_KEYMENU as usize), LPARAM(key as isize));
            let _ = unsafe { PostMessageW(Some(msg.hwnd), WM_SYSCOMMAND, command, space) };
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            // Bit 30: it was down before.
            pressed("", key, msg.lParam.0 & (1 << 30) != 0);
        }
        WM_KEYUP if key == VK_CONTROL.0 => released(),
        _ => {}
    }
    msg.message = WM_NULL;
}

/// Window `top` has come to the front: give the keyboard to the web view
/// that had it, or else to the page.
pub fn window_in_front(top: HWND) {
    // Without that: the web view that was clicked has it.
    later(move || {
        if unsafe { GetFocus() } != top || super::tools::take_keyboard_back(top) {
            return;
        }
        let last = LAST.with(|l| l.borrow().get(&(top.0 as isize)).cloned());
        let last = last
            .and_then(|label| super::view(&label))
            .filter(|v| top_window(v) == top && v.on_screen());
        if let Some(v) = last {
            move_to(&v);
        } else if let Some(app) = super::app() {
            crate::tabs::focus_page(app);
        }
    });
}

fn move_to(v: &View) {
    let _ = unsafe {
        v.controller
            .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
    };
}

/// Give this view the keyboard: now, if its window is in front of Foxlite's
/// others, else when it comes to be. (The keyboard would take the window
/// along.)
pub fn give(v: &Rc<View>) {
    let (v, top) = (v.clone(), top_window(v));
    LAST.with(|l| l.borrow_mut().insert(top.0 as isize, v.label.clone()));
    // What else this moment brings may put another window in front.
    later(move || {
        let active = unsafe { GetActiveWindow() };
        let last = LAST.with(|l| l.borrow().get(&(top.0 as isize)) == Some(&v.label));
        if last && (active == top || active.is_invalid()) {
            move_to(&v);
        }
    });
}

/// This view is about to be hidden. One that is hidden with the keyboard
/// takes it back when it shows again, whoever has it then.
pub fn let_go(v: &View) {
    let container = v.container();
    unsafe {
        let focus = GetFocus();
        if focus == container || IsChild(container, focus).as_bool() {
            let _ = SetFocus(Some(top_window(v)));
        }
    }
}

pub fn install(handler: KeyHandler) {
    HANDLER.with(|h| *h.borrow_mut() = Some(Rc::new(handler)));
}

pub fn set_switcher(next: Option<(u16, usize)>, prev: Option<(u16, usize)>) {
    SWITCHER.with(|s| s.set([next, prev]));
}

pub fn set_capture(capture: Option<KeyCapture>) {
    CAPTURE.with(|c| *c.borrow_mut() = capture);
}

pub fn capturing() -> bool {
    CAPTURE.with(|c| c.borrow().is_some())
}

pub fn attach(v: &Rc<View>) {
    // Chromium's own keys (Ctrl+F, Ctrl+P, F5, zoom, …) are Foxlite's.
    unsafe {
        if let Ok(s) = v
            .core
            .Settings()
            .and_then(|s| s.cast::<ICoreWebView2Settings3>())
        {
            let _ = s.SetAreBrowserAcceleratorKeysEnabled(false);
        }
    }
    let label = v.label.clone();
    let handler = AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else {
            return Ok(());
        };
        let what = value(|p| unsafe { args.KeyEventKind(p) });
        let key = value(|p| unsafe { args.VirtualKey(p) }) as u16;
        let down = what == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
            || what == COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN;
        let status = value(|p| unsafe { args.PhysicalKeyStatus(p) });
        let used = if down {
            pressed(&label, key, status.WasKeyDown.as_bool())
        } else {
            if key == VK_CONTROL.0 {
                released();
            }
            false
        };
        if used {
            unsafe { args.SetHandled(true)? };
        }
        Ok(())
    }));
    let mut token = 0;
    let _ = unsafe { v.controller.add_AcceleratorKeyPressed(&handler, &mut token) };
    let label = v.label.clone();
    let handler = FocusChangedEventHandler::create(Box::new(move |_, _| {
        if let Some(v) = super::view(&label) {
            let top = top_window(&v).0 as isize;
            LAST.with(|l| l.borrow_mut().insert(top, label.clone()));
        }
        Ok(())
    }));
    let _ = unsafe { v.controller.add_GotFocus(&handler, &mut token) };
}

fn is_down(key: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(i32::from(key.0)) < 0 }
}

/// The modifiers held, as `shortcuts` knows them (Ctrl is its ⌘).
fn modifiers() -> usize {
    let mut m = 0;
    for (key, bit) in [
        (VK_CONTROL, shortcuts::NS_CMD),
        (VK_MENU, shortcuts::NS_ALT),
        (VK_SHIFT, shortcuts::NS_SHIFT),
    ] {
        if is_down(key) {
            m |= bit;
        }
    }
    m
}

/// A key went down in `label`: does Foxlite use it?
fn pressed(label: &str, key: u16, repeated: bool) -> bool {
    if matches!(
        VIRTUAL_KEY(key),
        VK_CONTROL
            | VK_SHIFT
            | VK_MENU
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_LMENU
            | VK_RMENU
            | VK_LWIN
            | VK_RWIN
            | VK_CAPITAL
            | VK_NUMLOCK
            | VK_SCROLL
    ) {
        return false;
    }
    // AltGr types characters (€, @, \); Windows reports it as Ctrl+Alt.
    if is_down(VK_RMENU) && is_down(VK_CONTROL) {
        return false;
    }
    act(label, key, mac_key(key), modifiers(), repeated)
}

/// A key that `tool_keys` caught in the developer tools.
pub(super) fn from_tools(key: u16, flags: usize) {
    act("", key, mac_key(key), flags, false);
}

/// Self-tests: a key as `shortcuts` knows it (a Mac's code and flags).
#[cfg(debug_assertions)]
pub fn simulate(down: bool, code: u16, flags: usize) {
    PRETEND.with(|p| p.set(down));
    if down {
        act("", 0, Some(code), flags, false);
    } else {
        released();
    }
}

fn act(label: &str, key: u16, mac: Option<u16>, flags: usize, repeated: bool) -> bool {
    // Settings is recording one.
    if let Some(capture) = CAPTURE.with(|c| c.borrow_mut().take()) {
        let code = mac.unwrap_or(u16::MAX);
        later(move || capture(code, flags));
        return true;
    }
    if key == VK_ESCAPE.0 && flags == 0 {
        // (Whether it did something is known at once: nothing is made or
        // shown by it.)
        return tell(KeyAction::Escape);
    }
    let Some(code) = mac else {
        return extra(label, key, flags, repeated);
    };
    let steps = SWITCHER.with(Cell::get);
    for (keys, step) in steps.into_iter().zip([1, -1]) {
        if keys == Some((code, flags)) && tell(KeyAction::Cycle(step)) {
            hold();
            return true;
        }
    }
    let Some(app) = super::app() else {
        return false;
    };
    let id = Accel::from_event(code, flags).and_then(|a| shortcuts::action_for(app, a));
    match id {
        Some(id) => {
            run(id, repeated);
            true
        }
        None => extra(label, key, flags, repeated),
    }
}

fn tell(action: KeyAction) -> bool {
    HANDLER
        .with(|h| h.borrow().clone())
        .is_some_and(|h| h(action))
}

/// Ctrl went up: the switcher goes to the tab it is on.
fn released() {
    if HELD.with(|h| h.replace(false)) {
        later(|| {
            tell(KeyAction::ControlReleased);
        });
    }
}

/// The switcher is open for as long as Ctrl is down. (It may go up where no
/// web view hears of it.)
fn hold() {
    if HELD.with(|h| h.replace(true)) {
        return;
    }
    fn look() {
        after(Duration::from_millis(40), || {
            if !HELD.with(Cell::get) {
                return;
            }
            if PRETEND.with(Cell::get) || unsafe { GetAsyncKeyState(i32::from(VK_CONTROL.0)) } < 0 {
                look();
            } else {
                released();
            }
        });
    }
    look();
}

/// These make sense again and again while the key is held; for the rest one
/// press is one time.
const REPEATS: &[&str] = &[
    "zoom-in",
    "zoom-out",
    "next-tab",
    "prev-tab",
    "strip-next",
    "strip-prev",
    "find-next",
    "find-previous",
];

pub(super) fn repeats(id: &str) -> bool {
    REPEATS.contains(&id)
}

fn run(id: &'static str, repeated: bool) {
    if repeated && !repeats(id) {
        return;
    }
    later(move || {
        let Some(app) = super::app() else { return };
        match id {
            "go-home" => crate::tabs::go_home(app),
            _ => crate::menu::handle(app, id),
        }
    });
}

/// F11: the window in front, with Foxlite's own bars.
pub fn full_screen(app: &tauri::AppHandle) {
    use tauri::Manager;
    if let Some(w) = app.get_window(&crate::tabs::focused_win(app)) {
        let on = w.is_fullscreen().unwrap_or(false);
        let _ = w.set_fullscreen(!on);
    }
}

/// Keys that every browser on Windows has beside its shortcuts.
fn extra(label: &str, key: u16, flags: usize, repeated: bool) -> bool {
    const CTRL: usize = shortcuts::NS_CMD;
    const SHIFT: usize = shortcuts::NS_SHIFT;
    const ALT: usize = shortcuts::NS_ALT;
    const CTRL_SHIFT: usize = CTRL | SHIFT;
    let chrome = super::view(label).is_some_and(|v| v.kind == Kind::Chrome);
    let id = match (VIRTUAL_KEY(key), flags) {
        (VK_F5, 0) => "reload",
        (VK_F5, CTRL | SHIFT | CTRL_SHIFT) => "reload-nocache",
        (VK_F3, 0) => "find-next",
        (VK_F3, SHIFT) => "find-previous",
        (VK_F6, 0) | (VK_D, ALT) => "focus-address",
        (VK_F10, 0) | (VK_F, ALT) => "app-menu",
        (VK_F11, 0) => "fullscreen",
        (VK_F12, 0) => "devtools",
        (VK_F4, CTRL) => "close-tab",
        (VK_ADD, CTRL) => "zoom-in",
        (VK_SUBTRACT, CTRL) => "zoom-out",
        (VK_NUMPAD0, CTRL) => "zoom-reset",
        (VK_BROWSER_BACK, _) => "back",
        (VK_BROWSER_FORWARD, _) => "forward",
        (VK_BROWSER_REFRESH, _) => "reload",
        (VK_BROWSER_HOME, _) | (VK_HOME, ALT) => "go-home",
        // (Foxlite's own window has these for its fields only.)
        (VK_LEFT, ALT) if !chrome => "back",
        (VK_RIGHT, ALT) if !chrome => "forward",
        _ => return false,
    };
    run(id, repeated);
    true
}

/// The other way round of `mac_key`.
pub(super) fn from_mac(code: u16) -> Option<u16> {
    (1..=0xfe).find(|key| mac_key(*key) == Some(code))
}

/// `shortcuts` names keys by where they are on a Mac's keyboard; here is
/// where Windows has them.
pub fn mac_key(key: u16) -> Option<u16> {
    const LETTERS: [u16; 26] = [
        0x00, 0x0B, 0x08, 0x02, 0x0E, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2E, 0x2D, 0x1F,
        0x23, 0x0C, 0x0F, 0x01, 0x11, 0x20, 0x09, 0x0D, 0x07, 0x10, 0x06,
    ];
    const DIGITS: [u16; 10] = [0x1D, 0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19];
    const FUNCTION: [u16; 12] = [
        0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F,
    ];
    Some(match VIRTUAL_KEY(key) {
        k if (VK_A.0..=VK_Z.0).contains(&k.0) => LETTERS[usize::from(k.0 - VK_A.0)],
        k if (VK_0.0..=VK_9.0).contains(&k.0) => DIGITS[usize::from(k.0 - VK_0.0)],
        k if (VK_F1.0..=VK_F12.0).contains(&k.0) => FUNCTION[usize::from(k.0 - VK_F1.0)],
        VK_TAB => 0x30,
        VK_SPACE => 0x31,
        VK_RETURN => 0x24,
        VK_BACK => 0x33,
        VK_DELETE => 0x75,
        VK_ESCAPE => 0x35,
        VK_LEFT => 0x7B,
        VK_RIGHT => 0x7C,
        VK_DOWN => 0x7D,
        VK_UP => 0x7E,
        VK_HOME => 0x73,
        VK_END => 0x77,
        VK_PRIOR => 0x74,
        VK_NEXT => 0x79,
        // By what they type on a US keyboard, as Windows names them.
        VK_OEM_PLUS => 0x18,
        VK_OEM_MINUS => 0x1B,
        VK_OEM_COMMA => 0x2B,
        VK_OEM_PERIOD => 0x2F,
        VK_OEM_1 => 0x29,
        VK_OEM_2 => 0x2C,
        VK_OEM_3 => 0x32,
        VK_OEM_4 => 0x21,
        VK_OEM_5 => 0x2A,
        VK_OEM_6 => 0x1E,
        VK_OEM_7 => 0x27,
        _ => return None,
    })
}
