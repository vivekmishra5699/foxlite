//! The User-Agent pages see when the owner set none.
//!
//! WebKit's own string ends at "(KHTML, like Gecko)", which only an app with
//! a web view in it sends: Teams, Slack and others turn it away as an
//! unsupported browser. Safari adds "Version/… Safari/…"; Foxlite is the
//! same engine, so it sends what Safari on this Mac sends.

use std::sync::OnceLock;

/// What WebKit says by itself, read once from a live web view.
static WEBKIT: OnceLock<String> = OnceLock::new();

/// WebKit's string on every Mac so far (it no longer tells the real version
/// or processor), for when it could not be read.
const WEBKIT_FALLBACK: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)";

/// What Settings ▸ User agent ▸ Safari used to save.
pub const OLD_SAFARI: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) \
    AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.4 Safari/605.1.15";

/// Keep WebKit's own string (before the first tab is built).
#[cfg_attr(windows, allow(dead_code))]
pub fn learn(webkit: &str) {
    if webkit.contains("AppleWebKit/") {
        let _ = WEBKIT.set(webkit.to_string());
    }
}

/// What to send for the setting `chosen`: itself, or Safari's when empty.
/// (Empty only where the engine isn't WebKit: its own is complete.)
pub fn or_default(chosen: &str) -> String {
    if !chosen.is_empty() || !cfg!(target_os = "macos") {
        return chosen.to_string();
    }
    static DEFAULT: OnceLock<String> = OnceLock::new();
    DEFAULT
        .get_or_init(|| {
            let webkit = WEBKIT.get().map_or(WEBKIT_FALLBACK, String::as_str);
            like_safari(webkit, &safari_version())
        })
        .clone()
}

/// `webkit` with Safari's ending. One that already names a browser is left
/// as it is.
fn like_safari(webkit: &str, version: &str) -> String {
    if webkit.contains(" Safari/") {
        return webkit.to_string();
    }
    let build = webkit
        .split_once("AppleWebKit/")
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .unwrap_or("605.1.15");
    format!("{webkit} Version/{version} Safari/{build}")
}

/// The version of the Safari on this Mac, else the one its macOS came with.
fn safari_version() -> String {
    let info = std::path::Path::new("/Applications/Safari.app/Contents/Info.plist");
    crate::native::read_plist(info)
        .and_then(|p| Some(p.get("CFBundleShortVersionString")?.as_str()?.to_string()))
        .filter(|v| is_version(v))
        .unwrap_or_else(|| bundled_safari(crate::native_privacy::macos_version()))
}

fn is_version(v: &str) -> bool {
    v.len() <= 16
        && v.split('.')
            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Safari's version by macOS version: the same number since macOS 26, three
/// ahead before (macOS 15.4 has Safari 18.4).
fn bundled_safari((major, minor): (u32, u32)) -> String {
    match major {
        26.. => format!("{major}.{minor}"),
        11..=15 => format!("{}.{minor}", major + 3),
        _ => "26.0".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ends_like_safari() {
        assert_eq!(
            like_safari(WEBKIT_FALLBACK, "27.2"),
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 \
             (KHTML, like Gecko) Version/27.2 Safari/605.1.15"
        );
        // Safari's build is WebKit's.
        assert!(
            like_safari("X AppleWebKit/700.1 (KHTML, like Gecko)", "30.0")
                .ends_with("Version/30.0 Safari/700.1")
        );
        // Never twice.
        let whole = like_safari(WEBKIT_FALLBACK, "27.2");
        assert_eq!(like_safari(&whole, "27.2"), whole);
    }

    #[test]
    fn the_owners_choice_is_sent_as_it_is() {
        assert_eq!(or_default("Mine/1.0"), "Mine/1.0");
    }

    #[test]
    fn versions() {
        assert!(is_version("27.2"));
        assert!(is_version("17.4.1"));
        assert!(!is_version(""));
        assert!(!is_version("27."));
        assert!(!is_version("27.2 beta"));
        assert_eq!(bundled_safari((27, 2)), "27.2");
        assert_eq!(bundled_safari((15, 4)), "18.4");
        assert_eq!(bundled_safari((12, 6)), "15.6");
        assert_eq!(bundled_safari((0, 0)), "26.0");
    }
}
