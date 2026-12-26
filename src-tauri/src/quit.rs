//! Quitting asks first, like closing a tab or a window does: running
//! downloads are mentioned, then each page may object ("Leave this page?",
//! `windows::ask_for_quit`). Any "no" keeps Foxlite open. After that comes
//! what "Clear when Foxlite quits" has to clear (`privacy`).
//!
//! It all happens inside `applicationShouldTerminate:`, which every way to
//! quit passes (⌘Q, the Dock, logging out, closing the last window): AppKit
//! waits for the one reply. Only a question on screen may take its time; a
//! page that doesn't answer is given up on. (⌘Q again before there is one:
//! AppKit quits at once.)

use std::cell::RefCell;

use tauri::AppHandle;

use crate::{native, native_privacy, privacy, tabs, windows};

/// AppKit's reply: quit (true) or stay.
type Reply = Box<dyn FnOnce(bool)>;

thread_local! {
    /// The quit being asked about (main thread).
    static ASKING: RefCell<Option<Reply>> = const { RefCell::new(None) };
}

pub fn init(app: &AppHandle) {
    let app = app.clone();
    native_privacy::install_quit_hook(Box::new(move |reply| wants_to_quit(&app, reply)));
}

/// `applicationShouldTerminate:`. True: `reply` comes later; false: nothing
/// to ask or do, go ahead.
fn wants_to_quit(app: &AppHandle, reply: Reply) -> bool {
    let downloads = native::download_progress().len();
    if downloads == 0 && !windows::pages_may_object(app) {
        return clear(app, reply).is_none();
    }
    ASKING.with(|a| *a.borrow_mut() = Some(reply));
    if downloads == 0 {
        windows::ask_for_quit(app);
    } else {
        let win = tabs::focused_win(app);
        crate::incoming::bring_forward(app, &win);
        let (title, text) = wording(downloads);
        ask_downloads(app, &win, (&title, text));
    }
    true
}

/// What "Clear when Foxlite quits" still has to clear, then `reply` — which
/// comes back when there is nothing.
fn clear(app: &AppHandle, reply: Reply) -> Option<Reply> {
    if !privacy::owes_clear(app) {
        return Some(reply);
    }
    privacy::clear_for_quit(app, Box::new(move || reply(true)));
    None
}

/// The question about running downloads.
fn wording(running: usize) -> (String, &'static str) {
    match running {
        1 => (
            "A download is still running".to_string(),
            "Quitting stops it. Quit anyway?",
        ),
        n => (
            format!("{n} downloads are still running"),
            "Quitting stops them. Quit anyway?",
        ),
    }
}

fn downloads_answered(app: &AppHandle, quit: bool) {
    if quit {
        windows::ask_for_quit(app);
    } else {
        stay();
    }
}

/// No page objects (any more).
pub fn pages_agreed(app: &AppHandle) {
    let reply = ASKING.with(|a| a.borrow_mut().take());
    if let Some(reply) = reply.and_then(|r| clear(app, r)) {
        reply(true);
    }
}

/// "Cancel" or "Stay on Page": Foxlite stays open.
pub fn stay() {
    let reply = ASKING.with(|a| a.borrow_mut().take());
    if let Some(reply) = reply {
        reply(false);
    }
}

#[cfg(target_os = "macos")]
fn ask_downloads(app: &AppHandle, win: &str, (title, text): (&str, &str)) {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::{ns_string, NSString};
    use tauri::Manager;

    let window = app.get_window(win).and_then(|w| w.ns_window().ok());
    // SAFETY: the window's own NSWindow, on the main thread.
    let window = window.and_then(|w| unsafe { Retained::retain(w.cast::<AnyObject>()) });
    let Some(window) = window else {
        return downloads_answered(app, true); // nobody to ask
    };
    unsafe {
        let alert: Retained<AnyObject> = msg_send![class!(NSAlert), new];
        let _: () = msg_send![&*alert, setMessageText: &*NSString::from_str(title)];
        let _: () = msg_send![&*alert, setInformativeText: &*NSString::from_str(text)];
        // (No `not_at_once_in`: no page can bring this one up, and its timer
        // doesn't run while AppKit waits for the reply.)
        let _: *mut AnyObject = msg_send![&*alert, addButtonWithTitle: ns_string!("Quit")];
        let _: *mut AnyObject = msg_send![&*alert, addButtonWithTitle: ns_string!("Cancel")];
        let app = app.clone();
        let on_end = block2::RcBlock::new(move |response: isize| {
            downloads_answered(&app, response == 1000); // NSAlertFirstButtonReturn
        });
        let _: () = msg_send![
            &*alert,
            beginSheetModalForWindow: &*window,
            completionHandler: &*on_end
        ];
    }
}

#[cfg(windows)]
fn ask_downloads(app: &AppHandle, win: &str, (title, text): (&str, &str)) {
    use tauri::Manager;
    let Some(window) = app.get_window(win).and_then(|w| w.hwnd().ok()) else {
        return downloads_answered(app, true); // nobody to ask
    };
    let app = app.clone();
    crate::win::ask_to_quit(window, title, text, move |yes| {
        downloads_answered(&app, yes)
    });
}

#[cfg(not(any(target_os = "macos", windows)))]
fn ask_downloads(app: &AppHandle, _win: &str, _wording: (&str, &str)) {
    downloads_answered(app, true);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_downloads_are_counted() {
        assert_eq!(wording(1).0, "A download is still running");
        assert_eq!(wording(2).0, "2 downloads are still running");
    }
}
