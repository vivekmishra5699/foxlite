//! What macOS's own text system does in the Edit menu: Spelling and Grammar,
//! and Paste and Match Style. WebKit answers these by itself — for the page
//! or the address bar, whichever has the keyboard — and says which are ticked,
//! so the items go straight to it (AppKit's responder chain) instead of
//! through `menu::handle`. The menu is built with placeholders (`menu::build`)
//! that `fill` completes.

/// Its placeholders' titles.
pub const SPELLING: &str = "Spelling and Grammar";
pub const PASTE_PLAIN: &str = "Paste and Match Style";

#[cfg(target_os = "macos")]
mod imp {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Sel};
    use objc2::{class, msg_send, sel};
    use objc2_foundation::{ns_string, NSString};

    use super::{PASTE_PLAIN, SPELLING};

    /// (No keys: ⌘; is "insert the date" in spreadsheets on the web.)
    fn items() -> [Option<(&'static str, Sel)>; 6] {
        [
            Some(("Show Spelling and Grammar", sel!(showGuessPanel:))),
            Some(("Check Document Now", sel!(checkSpelling:))),
            None,
            Some((
                "Check Spelling While Typing",
                sel!(toggleContinuousSpellChecking:),
            )),
            Some(("Check Grammar With Spelling", sel!(toggleGrammarChecking:))),
            Some((
                "Correct Spelling Automatically",
                sel!(toggleAutomaticSpellingCorrection:),
            )),
        ]
    }

    /// The menu bar was built: complete its Edit menu.
    pub fn fill() {
        unsafe {
            let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
            let bar: Option<Retained<AnyObject>> = msg_send![&*app, mainMenu];
            let edit = bar.and_then(|bar| submenu(&bar, "Edit"));
            if let Some(edit) = edit {
                fill_in(&edit);
            }
        }
    }

    unsafe fn item(menu: &AnyObject, title: &str) -> Option<Retained<AnyObject>> {
        msg_send![menu, itemWithTitle: &*NSString::from_str(title)]
    }

    unsafe fn submenu(menu: &AnyObject, title: &str) -> Option<Retained<AnyObject>> {
        msg_send![&*item(menu, title)?, submenu]
    }

    pub(crate) unsafe fn fill_in(edit: &AnyObject) {
        if let Some(paste) = item(edit, PASTE_PLAIN) {
            let _: () = msg_send![&*paste, setAction: sel!(pasteAsPlainText:)];
            let _: () = msg_send![&*paste, setTarget: std::ptr::null::<AnyObject>()];
        }
        let Some(spelling) = submenu(edit, SPELLING) else {
            return;
        };
        // WebKit is asked what to tick each time the menu opens.
        let _: () = msg_send![&*spelling, setAutoenablesItems: true];
        let _: () = msg_send![&*spelling, removeAllItems];
        for entry in items() {
            let item: Retained<AnyObject> = match entry {
                Some((title, action)) => msg_send![
                    msg_send![class!(NSMenuItem), alloc],
                    initWithTitle: &*NSString::from_str(title),
                    action: action,
                    keyEquivalent: ns_string!("")
                ],
                None => msg_send![class!(NSMenuItem), separatorItem],
            };
            let _: () = msg_send![&*spelling, addItem: &*item];
        }
    }

    /// A new Foxlite underlines misspelled words, as Safari does. (WebKit
    /// keeps the choice itself, off unless told otherwise. One that is in
    /// use keeps what it has.)
    pub fn check_spelling_by_default() {
        let key = ns_string!("WebContinuousSpellCheckingEnabled");
        unsafe {
            let defaults: Retained<AnyObject> =
                msg_send![class!(NSUserDefaults), standardUserDefaults];
            let chosen: Option<Retained<AnyObject>> = msg_send![&*defaults, objectForKey: key];
            if chosen.is_none() {
                let _: () = msg_send![&*defaults, setBool: true, forKey: key];
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub use imp::*;

#[cfg(not(target_os = "macos"))]
pub fn fill() {}
#[cfg(not(target_os = "macos"))]
pub fn check_spelling_by_default() {}
