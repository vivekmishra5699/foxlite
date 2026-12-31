//! The look of Foxlite's pages that stand at a site's address: a page that
//! didn't open (`error_page`), the question before an insecure one
//! (`https_first`). From there Foxlite's own files are out of reach, so the
//! colours of the theme and the typeface go along in the page. They come out
//! of `theme.css`: said once, for all pages.

use base64::Engine;
use tauri::AppHandle;

use crate::store;

/// The page as it is without a theme (`error_page::html`), on the window's own
/// glass: no card, larger type. `:root` last, so that it counts.
const LAYOUT: &str = r#"
:root{--bg:transparent;--text:var(--p-text);--dim:var(--p-dim);--accent:var(--p-accent);--on-accent:var(--p-accent-text);font-family:Geist,"Segoe UI",sans-serif}
main{padding:0 0 6vh;border-radius:0;background:none;box-shadow:none}
h1{font-size:28px;font-weight:600;letter-spacing:-.022em}
p{font-size:16px;text-wrap:pretty}
"#;

/// `html` in the colours of the theme. `clear`: the window is seen through
/// it (a tab; a pop-up has nothing behind its page).
pub fn dress(html: String, clear: bool) -> String {
    let style = super::app().and_then(|app| style(app, clear));
    match style {
        Some(style) => html.replacen("</head>", &format!("<style>{style}</style></head>"), 1),
        None => html,
    }
}

fn style(app: &AppHandle, clear: bool) -> Option<String> {
    let (palette, accent, made) = {
        let s = &store::lock(app).settings;
        let made = s.own_theme().map(|t| both(&t.css().dark, &t.css().light));
        (s.palette.clone(), s.accent.clone(), made)
    };
    let file = |path: &str| app.asset_resolver().get(path.into()).map(|a| a.bytes);
    let css = String::from_utf8(file("theme.css")?).ok()?;
    let mut style = made
        .or_else(|| colours(&css, &palette))
        .or_else(|| colours(&css, "ink"))?;
    style.push_str(LAYOUT);
    if let Some(on) = label_on(&accent) {
        style.push_str(&format!(":root{{--accent:{accent};--on-accent:{on}}}"));
    }
    if !clear {
        style.push_str(":root{--bg:var(--g-base)}");
    }
    if let Some(font) = file("fonts/geist.woff2") {
        let font = base64::engine::general_purpose::STANDARD.encode(font);
        style.push_str(&format!(
            "@font-face{{font-family:Geist;font-weight:100 900;src:url(data:font/woff2;base64,{font}) format('woff2')}}"
        ));
    }
    Some(style)
}

/// What `css` (theme.css) says about `palette`: dark, and light.
fn colours(css: &str, palette: &str) -> Option<String> {
    let block = |head: &str| {
        // (It ends a list of selectors, on a line of its own.)
        let at = css.find(&format!("\n{head}[data-palette=\"{palette}\"] {{"))?;
        css[at..].split(['{', '}']).nth(1)
    };
    let (dark, light) = (block("")?, block("[data-theme=\"light\"] ")?);
    Some(both(dark, light))
}

fn both(dark: &str, light: &str) -> String {
    format!(":root{{{dark}}}@media (prefers-color-scheme:light){{:root{{{light}}}}}")
}

/// Black or white, whichever can be read on `accent` ("#rrggbb"), as
/// `appearance.js` has it. None: it isn't a colour.
fn label_on(accent: &str) -> Option<&'static str> {
    let hex = accent.strip_prefix('#').filter(|h| h.len() == 6)?;
    let c = u32::from_str_radix(hex, 16).ok()?;
    let part = |shift: u32| {
        let v = f64::from(c >> shift & 0xff) / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let light = 0.2126 * part(16) + 0.7152 * part(8) + 0.0722 * part(0);
    let (on_white, on_dark) = (1.05 / (light + 0.05), (light + 0.05) / 0.06);
    Some(if on_white >= on_dark {
        "#ffffff"
    } else {
        "#1a1620"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CSS: &str = include_str!("../../../src/theme.css");

    #[test]
    fn every_theme_goes_along() {
        for id in super::super::sheet::names() {
            let style = colours(CSS, id).expect(id);
            for name in ["--p-text", "--p-dim", "--p-accent:", "--p-accent-text"] {
                assert_eq!(style.matches(name).count(), 2, "{id} {name}");
            }
        }
        assert_eq!(colours(CSS, "none such"), None);
    }

    #[test]
    fn labels_can_be_read_on_any_accent() {
        assert_eq!(label_on("#ffe08a"), Some("#1a1620"));
        assert_eq!(label_on("#1b56ca"), Some("#ffffff"));
        for not in ["", "red", "#fff", "#1b56cz", "#1b56ca;}"] {
            assert_eq!(label_on(not), None, "{not}");
        }
    }
}
