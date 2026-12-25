//! What a page says about itself as an app: its web app manifest, its
//! `<title>` and `<meta>` names, its icon links — and the decisions made from
//! them: the app's name, start address, and which icons to try, best first.
//!
//! Everything here is pure (strings in, decisions out); fetching lives in
//! `install.rs`.

use serde::Deserialize;
use url::Url;

/// Script run in the page (main world, `eval`) — reads the DOM only and
/// returns a JSON string; nothing is fetched or changed.
pub const COLLECT_JS: &str = r#"(function(){try{
var meta=function(n){var m=document.querySelector('meta[name="'+n+'"]');return m?(m.getAttribute('content')||''):''};
var mf=document.querySelector('link[rel~="manifest"]');
var links=Array.prototype.slice.call(document.querySelectorAll('link[rel~="icon"],link[rel~="apple-touch-icon"],link[rel~="apple-touch-icon-precomposed"],link[rel~="mask-icon"]'),0,40);
return JSON.stringify({title:document.title||'',manifest:mf&&mf.href?mf.href:'',app_name:meta('application-name'),apple_title:meta('apple-mobile-web-app-title'),theme_color:meta('theme-color'),
icons:links.map(function(l){return {href:l.href||'',rel:(l.getAttribute('rel')||'').toLowerCase(),sizes:l.getAttribute('sizes')||'',type:l.getAttribute('type')||''}})});
}catch(e){return ''}})()"#;

/// An `<link rel=icon>`-like element of the page.
#[derive(Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct IconLink {
    pub href: String,
    pub rel: String,
    pub sizes: String,
    #[serde(rename = "type")]
    pub kind: String,
}

/// What `COLLECT_JS` reports.
#[derive(Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct PageInfo {
    pub title: String,
    /// Absolute URL of the manifest ("" = none).
    pub manifest: String,
    pub app_name: String,
    pub apple_title: String,
    pub theme_color: String,
    pub icons: Vec<IconLink>,
}

impl PageInfo {
    /// Parse the script's result (a JSON string holding JSON).
    pub fn from_eval(result: &str) -> PageInfo {
        let inner: String = serde_json::from_str(result).unwrap_or_default();
        serde_json::from_str(&inner).unwrap_or_default()
    }
}

/// One manifest icon, its `src` already resolved.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ManifestIcon {
    pub src: String,
    pub sizes: String,
    pub kind: String,
    pub purpose: String,
}

/// The parts of a web app manifest Foxlite uses. URLs are absolute.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Manifest {
    pub name: String,
    pub short_name: String,
    pub start_url: String,
    pub scope: String,
    pub theme_color: String,
    pub background_color: String,
    pub icons: Vec<ManifestIcon>,
}

/// Largest manifest we read.
pub const MANIFEST_CAP: usize = 256 * 1024;

fn text(v: &serde_json::Value, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Parse a manifest fetched from `manifest_url` for the document at
/// `doc_url`. Lenient: unknown or malformed members are skipped. Per the
/// spec, a `start_url` / `scope` on another origin than the document is
/// ignored.
pub fn parse_manifest(body: &[u8], manifest_url: &str, doc_url: &str) -> Option<Manifest> {
    if body.len() > MANIFEST_CAP {
        return None;
    }
    // Strip a UTF-8 BOM, which some servers send.
    let body = body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(body);
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    if !v.is_object() {
        return None;
    }
    let base = Url::parse(manifest_url).ok()?;
    let doc = Url::parse(doc_url).ok()?;
    let same_origin_url = |raw: &str| -> String {
        if raw.is_empty() {
            return String::new();
        }
        match base.join(raw) {
            Ok(u) if u.origin() == doc.origin() => u.to_string(),
            _ => String::new(),
        }
    };
    let icons = v
        .get("icons")
        .and_then(|i| i.as_array())
        .map(|list| {
            list.iter()
                .take(40)
                .filter_map(|i| {
                    let src = text(i, "src");
                    let src = base.join(&src).ok()?;
                    matches!(src.scheme(), "http" | "https" | "data").then(|| ManifestIcon {
                        src: src.to_string(),
                        sizes: text(i, "sizes"),
                        kind: text(i, "type"),
                        purpose: text(i, "purpose").to_ascii_lowercase(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Manifest {
        name: text(&v, "name"),
        short_name: text(&v, "short_name"),
        start_url: same_origin_url(&text(&v, "start_url")),
        scope: same_origin_url(&text(&v, "scope")),
        theme_color: text(&v, "theme_color"),
        background_color: text(&v, "background_color"),
        icons,
    })
}

// ---- name ---------------------------------------------------------------------

/// Longest app name we keep (it becomes the menu-bar title and a file name).
pub const NAME_MAX: usize = 40;

/// A page title cut down to the site's name: "Inbox (3) - me@x.com - Gmail"
/// → "Gmail"; "Project board · Linear" → "Linear"; a title without
/// separators is kept whole.
pub fn name_from_title(title: &str) -> String {
    let t = title.trim();
    // A leading unread count: "(3) Inbox".
    let t = match t.strip_prefix('(') {
        Some(rest) => match rest.split_once(')') {
            Some((n, after)) if n.chars().all(|c| c.is_ascii_digit() || c == '+') => after.trim(),
            _ => t,
        },
        None => t,
    };
    const SEPS: [&str; 5] = [" - ", " | ", " — ", " – ", " · "];
    let parts: Vec<&str> = {
        let mut parts = vec![t];
        for sep in SEPS {
            parts = parts.iter().flat_map(|p| p.split(sep)).collect();
        }
        parts
            .into_iter()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect()
    };
    match parts.as_slice() {
        [] => String::new(),
        [only] => only.to_string(),
        [.., last] if last.chars().count() <= 24 => last.to_string(),
        [first, ..] => first.to_string(),
    }
}

/// "github.com" → "Github", "mail.google.com" → "Mail" (fallback name).
pub fn name_from_host(host: &str) -> String {
    let host = host.trim_start_matches("www.");
    let label = host.split('.').next().unwrap_or(host);
    let mut c = label.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// Make `name` safe as a bundle / menu name: one line, no `/` or `:`, no
/// leading dot, at most `NAME_MAX` characters. Empty in → empty out.
pub fn clean_name(name: &str) -> String {
    let one_line: String = name
        .chars()
        .map(|c| match c {
            '/' | ':' | '\\' => '-',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let squeezed = one_line.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = squeezed.trim_start_matches('.').trim();
    trimmed
        .chars()
        .take(NAME_MAX)
        .collect::<String>()
        .trim()
        .to_string()
}

/// The app's name: the manifest's `short_name`, else its `name`, else the
/// page's Apple / application name, else its title, else the host.
pub fn app_name(page: &PageInfo, manifest: Option<&Manifest>, host: &str) -> String {
    let candidates = [
        manifest.map(|m| m.short_name.clone()).unwrap_or_default(),
        manifest.map(|m| m.name.clone()).unwrap_or_default(),
        page.apple_title.clone(),
        page.app_name.clone(),
        name_from_title(&page.title),
        name_from_host(host),
    ];
    candidates
        .iter()
        .map(|c| clean_name(c))
        .find(|c| !c.is_empty())
        .unwrap_or_else(|| "Web App".into())
}

/// Where the app starts: the manifest's `start_url` (same origin, checked
/// when parsing), else the page being installed, without its fragment.
pub fn start_url(page_url: &Url, manifest: Option<&Manifest>) -> Url {
    if let Some(u) = manifest
        .map(|m| m.start_url.as_str())
        .filter(|s| !s.is_empty())
        .and_then(|s| Url::parse(s).ok())
    {
        return u;
    }
    let mut u = page_url.clone();
    u.set_fragment(None);
    u
}

// ---- icons --------------------------------------------------------------------

/// An icon worth trying, with what is known about it up front.
#[derive(Clone, Debug, PartialEq)]
pub struct IconCandidate {
    pub url: String,
    /// Declared pixel size (largest of `sizes`); 0 = unknown; vector = 1024.
    pub size: u32,
    /// Designed full-bleed (manifest `purpose: maskable`, Apple touch icons):
    /// fill the whole plate rather than sit on it.
    pub full_bleed: bool,
}

/// Largest edge in a `sizes` attribute ("16x16 32x32" → 32, "any" → 1024).
pub fn largest_size(sizes: &str) -> u32 {
    sizes
        .split_whitespace()
        .filter_map(|s| {
            if s.eq_ignore_ascii_case("any") {
                return Some(1024);
            }
            let (w, h) = s
                .to_ascii_lowercase()
                .split_once('x')
                .map(|(w, h)| (w.parse::<u32>().unwrap_or(0), h.parse::<u32>().unwrap_or(0)))?;
            Some(w.min(h))
        })
        .max()
        .unwrap_or(0)
}

fn is_svg(url: &str, kind: &str) -> bool {
    kind.eq_ignore_ascii_case("image/svg+xml")
        || url
            .get(..14)
            .is_some_and(|p| p.eq_ignore_ascii_case("data:image/svg"))
        || url
            .split(['?', '#'])
            .next()
            .is_some_and(|p| p.to_ascii_lowercase().ends_with(".svg"))
}

/// Icons to try, best first: the manifest's large "any" icons, its maskable
/// ones, Apple touch icons, then `<link rel=icon>` (largest first), then
/// `/favicon.ico`. Duplicates are dropped. Safari pinned-tab `mask-icon`s
/// are single-colour silhouettes and are skipped, and so are SVG icons:
/// the installer only decodes raster pictures (`icon::sniff`).
pub fn icon_candidates(
    page_url: &Url,
    page: &PageInfo,
    manifest: Option<&Manifest>,
) -> Vec<IconCandidate> {
    // (rank: lower is better, candidate)
    let mut ranked: Vec<(u8, IconCandidate)> = Vec::new();
    if let Some(m) = manifest {
        for i in &m.icons {
            if is_svg(&i.src, &i.kind) {
                continue;
            }
            let size = largest_size(&i.sizes);
            let maskable = i.purpose.split_whitespace().any(|p| p == "maskable");
            let any = i.purpose.is_empty() || i.purpose.split_whitespace().any(|p| p == "any");
            if i.purpose.split_whitespace().any(|p| p == "monochrome") && !any && !maskable {
                continue;
            }
            let rank = match (any, size >= 192) {
                (true, true) => 0,
                (false, true) => 1, // maskable only
                (true, false) => 4,
                (false, false) => 5,
            };
            ranked.push((
                rank,
                IconCandidate {
                    url: i.src.clone(),
                    size,
                    full_bleed: maskable && !any,
                },
            ));
        }
    }
    for l in &page.icons {
        if l.href.is_empty() || l.rel.split_whitespace().any(|r| r == "mask-icon") {
            continue;
        }
        let Ok(u) = page_url.join(&l.href) else {
            continue;
        };
        if !matches!(u.scheme(), "http" | "https" | "data") {
            continue;
        }
        if is_svg(u.as_str(), &l.kind) {
            continue;
        }
        let apple = l.rel.contains("apple-touch-icon");
        let size = match largest_size(&l.sizes) {
            0 if apple => 180,
            s => s,
        };
        let rank = if apple {
            2
        } else if size >= 128 {
            3
        } else {
            6
        };
        ranked.push((
            rank,
            IconCandidate {
                url: u.to_string(),
                size,
                full_bleed: apple,
            },
        ));
    }
    if let Ok(ico) = page_url.join("/favicon.ico") {
        if matches!(page_url.scheme(), "http" | "https") {
            ranked.push((
                7,
                IconCandidate {
                    url: ico.to_string(),
                    size: 0,
                    full_bleed: false,
                },
            ));
        }
    }
    // Best rank first; within a rank, the largest.
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.size.cmp(&a.1.size)));
    let mut seen = std::collections::HashSet::new();
    ranked
        .into_iter()
        .map(|(_, c)| c)
        .filter(|c| seen.insert(c.url.clone()))
        .collect()
}

/// `#rgb` / `#rrggbb` → (r, g, b).
pub fn parse_hex_color(s: &str) -> Option<(u8, u8, u8)> {
    let h = s.trim().strip_prefix('#')?;
    let digits: Vec<u8> = h
        .chars()
        .map(|c| c.to_digit(16).map(|d| d as u8))
        .collect::<Option<_>>()?;
    match digits.as_slice() {
        [r, g, b] => Some((r * 17, g * 17, b * 17)),
        [r1, r2, g1, g2, b1, b2] => Some((r1 * 16 + r2, g1 * 16 + g2, b1 * 16 + b2)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GMAILISH: &str = r##"{
      "name": "Gmail — Email by Google",
      "short_name": "Gmail",
      "start_url": "/mail/u/0/?pwa=1",
      "scope": "https://mail.google.com/mail/",
      "theme_color": "#ffffff",
      "background_color": "#f1f3f4",
      "icons": [
        {"src": "icons/32.png", "sizes": "32x32", "type": "image/png"},
        {"src": "icons/512.png", "sizes": "512x512", "type": "image/png"},
        {"src": "/icons/mask.png", "sizes": "512x512", "purpose": "maskable"},
        {"src": "https://cdn.example/192.png", "sizes": "192x192", "purpose": "any maskable"},
        {"src": "javascript:alert(1)", "sizes": "999x999"},
        {"src": "/mono.png", "sizes": "512x512", "purpose": "monochrome"}
      ]
    }"##;

    fn page_url() -> Url {
        Url::parse("https://mail.google.com/mail/u/0/#inbox").unwrap()
    }

    #[test]
    fn manifest_members_resolve_and_respect_origin() {
        let m = parse_manifest(
            GMAILISH.as_bytes(),
            "https://mail.google.com/mail/manifest.json",
            page_url().as_str(),
        )
        .unwrap();
        assert_eq!(m.short_name, "Gmail");
        assert_eq!(m.start_url, "https://mail.google.com/mail/u/0/?pwa=1");
        assert_eq!(m.scope, "https://mail.google.com/mail/");
        assert_eq!(m.icons[0].src, "https://mail.google.com/mail/icons/32.png");
        assert_eq!(m.icons[2].src, "https://mail.google.com/icons/mask.png");
        assert!(
            m.icons.iter().all(|i| !i.src.starts_with("javascript")),
            "only web / data icons"
        );
        // A start_url on another origin is ignored.
        let other = r#"{"start_url":"https://evil.example/","name":"X"}"#;
        let m2 =
            parse_manifest(other.as_bytes(), "https://a.com/m.json", "https://a.com/").unwrap();
        assert_eq!(m2.start_url, "");
        // BOM, junk, arrays, oversized.
        assert!(parse_manifest(
            b"\xEF\xBB\xBF{\"name\":\"A\"}",
            "https://a.com/m",
            "https://a.com/"
        )
        .is_some());
        assert!(parse_manifest(b"not json", "https://a.com/m", "https://a.com/").is_none());
        assert!(parse_manifest(b"[1,2]", "https://a.com/m", "https://a.com/").is_none());
        let big = vec![b' '; MANIFEST_CAP + 1];
        assert!(parse_manifest(&big, "https://a.com/m", "https://a.com/").is_none());
    }

    #[test]
    fn names_come_from_manifest_then_page_then_host() {
        let page = PageInfo {
            title: "Inbox (3) - me@example.com - Gmail".into(),
            ..Default::default()
        };
        let m = parse_manifest(
            GMAILISH.as_bytes(),
            "https://mail.google.com/m",
            "https://mail.google.com/",
        )
        .unwrap();
        assert_eq!(app_name(&page, Some(&m), "mail.google.com"), "Gmail");
        let no_short = Manifest {
            name: "Linear".into(),
            ..Default::default()
        };
        assert_eq!(app_name(&page, Some(&no_short), "x"), "Linear");
        assert_eq!(app_name(&page, None, "mail.google.com"), "Gmail");
        let apple = PageInfo {
            apple_title: "Twitter".into(),
            title: "Home / X".into(),
            ..Default::default()
        };
        assert_eq!(app_name(&apple, None, "x.com"), "Twitter");
        assert_eq!(
            app_name(&PageInfo::default(), None, "www.github.com"),
            "Github"
        );
        assert_eq!(app_name(&PageInfo::default(), None, ""), "Web App");
    }

    #[test]
    fn titles_are_cut_to_the_site_name() {
        assert_eq!(name_from_title("(12) YouTube"), "YouTube");
        assert_eq!(name_from_title("Project board · Linear"), "Linear");
        assert_eq!(name_from_title("Figma"), "Figma");
        assert_eq!(
            name_from_title(
                "A very long article headline | Some Publication With A Long Name Indeed"
            ),
            "A very long article headline"
        );
        assert_eq!(name_from_title("   "), "");
        assert_eq!(name_from_title("(beta) Tool"), "(beta) Tool");
    }

    #[test]
    fn names_are_made_safe() {
        assert_eq!(clean_name("  My/App:\tv2\n "), "My-App- v2");
        assert_eq!(clean_name(".hidden"), "hidden");
        assert_eq!(clean_name(&"x".repeat(100)).chars().count(), NAME_MAX);
        assert_eq!(clean_name("Ünïcödé 日本"), "Ünïcödé 日本");
        assert_eq!(clean_name("   "), "");
    }

    #[test]
    fn start_url_prefers_the_manifest() {
        let m = Manifest {
            start_url: "https://mail.google.com/mail/u/0/?pwa=1".into(),
            ..Default::default()
        };
        assert_eq!(
            start_url(&page_url(), Some(&m)).as_str(),
            "https://mail.google.com/mail/u/0/?pwa=1"
        );
        assert_eq!(
            start_url(&page_url(), None).as_str(),
            "https://mail.google.com/mail/u/0/"
        );
    }

    #[test]
    fn icon_order_prefers_big_manifest_icons() {
        let m = parse_manifest(
            GMAILISH.as_bytes(),
            "https://mail.google.com/mail/manifest.json",
            "https://mail.google.com/",
        )
        .unwrap();
        let page = PageInfo {
            icons: vec![
                IconLink {
                    href: "/favicon-16.png".into(),
                    rel: "icon".into(),
                    sizes: "16x16".into(),
                    ..Default::default()
                },
                IconLink {
                    href: "/apple.png".into(),
                    rel: "apple-touch-icon".into(),
                    ..Default::default()
                },
                IconLink {
                    href: "/logo.svg".into(),
                    rel: "icon".into(),
                    kind: "image/svg+xml".into(),
                    ..Default::default()
                },
                IconLink {
                    href: "/pin.svg".into(),
                    rel: "mask-icon".into(),
                    ..Default::default()
                },
                IconLink {
                    href: "data:image/svg+xml,%3Csvg%3E%3C/svg%3E".into(),
                    rel: "icon".into(),
                    sizes: "any".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let c = icon_candidates(&page_url(), &page, Some(&m));
        assert!(!c.iter().any(|c| c.url.starts_with("data:")));
        let urls: Vec<&str> = c.iter().map(|c| c.url.as_str()).collect();
        assert_eq!(urls[0], "https://mail.google.com/mail/icons/512.png");
        assert_eq!(urls[1], "https://cdn.example/192.png");
        assert_eq!(urls[2], "https://mail.google.com/icons/mask.png");
        assert!(c[2].full_bleed, "maskable-only fills the plate");
        assert!(!c[1].full_bleed, "any+maskable is drawn as a glyph");
        assert_eq!(urls[3], "https://mail.google.com/apple.png");
        assert_eq!(c[3].size, 180);
        // SVG icons are never fetched (only raster pictures are decoded).
        assert!(!urls
            .iter()
            .any(|u| u.contains("pin.svg") || u.contains("logo.svg") || u.contains("mono.png")));
        assert_eq!(*urls.last().unwrap(), "https://mail.google.com/favicon.ico");
        // Nothing declared: just the conventional favicon.
        let bare = icon_candidates(&page_url(), &PageInfo::default(), None);
        assert_eq!(bare.len(), 1);
    }

    #[test]
    fn sizes_and_colors_parse() {
        assert_eq!(largest_size("16x16 32x32 180X180"), 180);
        assert_eq!(largest_size("any"), 1024);
        assert_eq!(largest_size(""), 0);
        assert_eq!(largest_size("garbage 48x"), 0);
        assert_eq!(parse_hex_color("#fff"), Some((255, 255, 255)));
        assert_eq!(parse_hex_color(" #1a2B3c"), Some((0x1a, 0x2b, 0x3c)));
        assert_eq!(parse_hex_color("red"), None);
        assert_eq!(parse_hex_color("#12345"), None);
    }

    #[test]
    fn page_info_parses_the_scripts_result() {
        let inner = r#"{"title":"T","manifest":"https://a.com/m.json","icons":[{"href":"https://a.com/i.png","rel":"icon","sizes":"32x32","type":"image/png"}]}"#;
        let outer = serde_json::to_string(inner).unwrap();
        let p = PageInfo::from_eval(&outer);
        assert_eq!(p.title, "T");
        assert_eq!(p.icons[0].kind, "image/png");
        assert_eq!(PageInfo::from_eval("null"), PageInfo::default());
        assert_eq!(PageInfo::from_eval("\"\""), PageInfo::default());
    }
}
