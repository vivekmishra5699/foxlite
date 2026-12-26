//! `native_page` for Windows.

use tauri::Webview;

pub use super::links::opened_by_owner;

/// (wry gives a pop-up its opener's session by itself.)
pub fn making_popup<T>(f: impl FnOnce() -> T) -> T {
    f()
}

pub fn capturing(webview: &Webview) -> bool {
    super::permissions::capturing(webview.label())
}

pub fn page_state(webview: &Webview) -> Option<Vec<u8>> {
    super::history::state_of(&*super::of(webview)?)
}

pub fn restore(webview: &Webview, state: Vec<u8>) -> bool {
    super::of(webview).is_some_and(|v| super::history::restore(&v, &state))
}
