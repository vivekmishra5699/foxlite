//! The reader: an article without the page around it (View ▸ Toggle Reader,
//! the button in the address field).
//!
//! Everything happens in the page's own tab, in Foxlite's isolated world
//! (`page_world`): `check.js` asks once per finished load whether the page
//! looks like an article; Mozilla's Readability and `reader.js` are sent
//! only when the owner opens the reader, so a page that isn't read this way
//! carries none of it. The article never reaches one of Foxlite's own pages.
//!
//! `Tab::reader` is what the address field shows: "" (no article),
//! "available", "on". Not in agents' tabs, pop-ups or installed web apps.

use serde::Deserialize;
use tauri::{AppHandle, Manager};

use crate::page_world::{self, FromPage};
use crate::store::{self, Dirty, Settings};
use crate::{state, tabs, url_util};

/// Menu id and shortcut action.
pub const MENU_ID: &str = "reader";

pub(crate) const CHECK_JS: &str = concat!(
    include_str!("Readability-readerable.js"),
    include_str!("check.js"),
    "return await foxliteReaderCheck();"
);
pub(crate) const TOGGLE_JS: &str = concat!(
    include_str!("Readability.js"),
    include_str!("reader.js"),
    "const reader = (globalThis.foxliteReader ??= foxliteReaderMake());\
     return reader.on ? reader.close() : reader.open(Readability, css, JSON.parse(look));"
);
const CLOSE_JS: &str = "return globalThis.foxliteReader ? foxliteReader.close() : '';";
pub(crate) const CSS: &str = include_str!("reader.css");

pub const FONTS: [&str; 2] = ["serif", "sans"];
pub const THEMES: [&str; 4] = ["auto", "light", "sepia", "dark"];
/// Text sizes, in pixels (reader.js has the same limits).
pub const SIZES: std::ops::RangeInclusive<u8> = 14..=30;

/// What `reader.js` says.
#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum Said {
    /// The owner changed how the reader looks.
    Look {
        size: u8,
        font: String,
        theme: String,
    },
    /// Esc, or its close button.
    Closed,
}

/// Anything but the known values goes back to the default.
pub fn sanitize(s: &mut Settings) {
    let d = Settings::default();
    if !SIZES.contains(&s.reader_size) {
        s.reader_size = d.reader_size;
    }
    if !FONTS.contains(&s.reader_font.as_str()) {
        s.reader_font = d.reader_font;
    }
    if !THEMES.contains(&s.reader_theme.as_str()) {
        s.reader_theme = d.reader_theme;
    }
}

fn id_of(label: &str) -> Option<usize> {
    label.strip_prefix("tab-")?.parse().ok()
}

/// A message from Foxlite's world; `false` = not one of the reader's.
/// Inside a WebKit callout: only bookkeeping here.
pub fn on_message(app: &AppHandle, m: &FromPage) -> bool {
    let Ok(said) = serde_json::from_str::<Said>(&m.body) else {
        return false;
    };
    match said {
        Said::Look { size, font, theme } => {
            {
                let mut store = store::lock(app);
                let s = &mut store.settings;
                (s.reader_size, s.reader_font, s.reader_theme) = (size, font, theme);
                sanitize(s);
            }
            store::touch(app, Dirty::Settings);
        }
        Said::Closed => {
            if let Some(id) = id_of(&m.label) {
                tabs::defer_main(app, move |app| set(app, id, "available"));
            }
        }
    }
    true
}

fn set(app: &AppHandle, id: usize, now: &'static str) {
    let changed = match state::lock(app).tab_mut(id) {
        Some(t) if t.reader != now => {
            t.reader = now;
            true
        }
        _ => false,
    };
    if changed {
        tabs::emit_current(app);
    }
}

/// Could tab `id` show an article? Its address, if so.
fn candidate(app: &AppHandle, id: usize) -> Option<String> {
    if crate::webapp::active() {
        return None;
    }
    let state = state::lock(app);
    let t = state.tab(id)?;
    let web = t.url.starts_with("http://") || t.url.starts_with("https://");
    (web && !t.discarded && t.agent.is_none()).then(|| t.url.clone())
}

/// Tab `id` finished loading a page, or its page moved on to another address
/// by itself: offer the reader if this looks like an article.
pub fn check(app: &AppHandle, id: usize) {
    let Some(url) = candidate(app, id) else {
        return;
    };
    let Some(view) = app.get_webview(&state::label_for(id)) else {
        return;
    };
    let h = app.clone();
    page_world::call(
        &view,
        None,
        CHECK_JS,
        Vec::new(),
        Box::new(move |found| {
            let now = match found.as_deref() {
                Some("on") => "on",
                Some("available") => "available",
                _ => "",
            };
            tabs::defer_main(&h, move |app| {
                // (It may have gone elsewhere since.)
                if candidate(app, id).is_some_and(|u| url_util::same_page(&u, &url)) {
                    set(app, id, now);
                }
            });
        }),
    );
}

/// The page of tab `id` changed its address without a load (a web app).
/// Another query or fragment is still the same article.
pub fn moved(app: &AppHandle, id: usize, from: &str, to: &str) {
    if url_util::same_page(from, to) {
        return;
    }
    let was_on = state::lock(app).tab(id).is_some_and(|t| t.reader == "on");
    if was_on {
        if let Some(view) = app.get_webview(&state::label_for(id)) {
            page_world::call(&view, None, CLOSE_JS, Vec::new(), Box::new(|_| {}));
        }
    }
    set(app, id, "");
    check(app, id);
}

/// View ▸ Toggle Reader, and the button in the address field.
pub fn toggle(app: &AppHandle) {
    let id = state::lock(app).active_tab().map(|t| t.id);
    let Some(id) = id else {
        return;
    };
    let view = candidate(app, id).and_then(|_| app.get_webview(&state::label_for(id)));
    let Some(view) = view else {
        tabs::notice(app, "The reader is for articles on the web");
        return;
    };
    let look = {
        let mut s = store::lock(app).settings.clone();
        sanitize(&mut s); // (a settings file edited by hand)
        serde_json::json!({
            "size": s.reader_size, "font": s.reader_font, "theme": s.reader_theme,
        })
        .to_string()
    };
    let h = app.clone();
    page_world::call(
        &view,
        None,
        TOGGLE_JS,
        vec![("css", CSS.to_string().into()), ("look", look.into())],
        Box::new(move |now| {
            tabs::defer_main(&h, move |app| match now.as_deref() {
                Some("on") => set(app, id, "on"),
                Some("available") => set(app, id, "available"),
                _ => {
                    set(app, id, "");
                    tabs::notice(app, "No article found on this page");
                }
            });
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_cannot_store_nonsense() {
        let mut s = Settings {
            reader_size: 200,
            reader_font: "url(https://x.example)".into(),
            reader_theme: String::new(),
            ..Settings::default()
        };
        sanitize(&mut s);
        let d = Settings::default();
        assert_eq!(
            (s.reader_size, s.reader_font, s.reader_theme),
            (d.reader_size, d.reader_font, d.reader_theme)
        );
        let mut s = Settings {
            reader_size: 30,
            reader_font: "sans".into(),
            reader_theme: "sepia".into(),
            ..Settings::default()
        };
        sanitize(&mut s);
        assert_eq!(s.reader_size, 30);
        assert_eq!((&*s.reader_font, &*s.reader_theme), ("sans", "sepia"));
    }

    #[test]
    fn its_messages_are_told_from_the_login_scripts() {
        let reader = |b: &str| serde_json::from_str::<Said>(b).is_ok();
        assert!(reader(r#"{"t":"closed"}"#));
        assert!(reader(
            r#"{"t":"look","size":20,"font":"sans","theme":"dark"}"#
        ));
        assert!(!reader(
            r#"{"t":"look","size":-1,"font":"sans","theme":"dark"}"#
        ));
        assert!(!reader(r#"{"t":"hide"}"#));
        assert!(!reader(
            r#"{"t":"sent","user":"a","pass":"b","fresh":false}"#
        ));
    }

    #[test]
    fn only_the_owners_tabs() {
        assert_eq!(id_of("tab-12"), Some(12));
        assert_eq!(id_of("agent-12"), None);
        assert_eq!(id_of("popup-1"), None);
    }
}
