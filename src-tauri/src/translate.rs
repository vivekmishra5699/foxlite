//! "Translate Page": open the current page through a web translation
//! service (Google Translate or Yandex Translate) in the same tab, into the
//! system language.
//!
//! Nothing is sent anywhere until the user asks: the page's address goes to
//! the chosen service only when they click "Translate Page" (View menu or
//! the page's right-click menu). It isn't offered for our own pages, private
//! tabs, or private-network addresses — an intranet page's URL is nobody
//! else's business, and the service couldn't load it anyway.

use std::net::IpAddr;
use std::sync::atomic::{AtomicU8, Ordering};

use serde::Serialize;
use tauri::menu::{MenuItem, MenuItemKind};
use tauri::{AppHandle, Manager, Wry};
use url::{Host, Url};

use crate::{native, state, store, tabs, url_util};

/// Selectable services (id, name). The first is the default.
pub const PROVIDERS: &[(&str, &str)] = &[
    ("google", "Google Translate"),
    ("yandex", "Yandex Translate"),
];

/// Menu id of the View-menu item.
pub const MENU_ID: &str = "translate";

/// May this page be sent to a translation service?
pub fn translatable(url: &str, incognito: bool) -> bool {
    if incognito || url_util::is_internal(url) {
        return false;
    }
    let Ok(u) = Url::parse(url) else {
        return false;
    };
    if !matches!(u.scheme(), "http" | "https") {
        return false;
    }
    // Never hand a third party credentials embedded in the address.
    if !u.username().is_empty() || u.password().is_some() {
        return false;
    }
    u.host().is_some_and(|h| !private_host(&h))
}

/// Loopback, private / link-local / shared ranges, single-label intranet
/// names and the usual local-only suffixes.
fn private_host(host: &Host<&str>) -> bool {
    match host {
        Host::Ipv4(ip) => private_ip(IpAddr::V4(*ip)),
        Host::Ipv6(ip) => private_ip(IpAddr::V6(*ip)),
        Host::Domain(d) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            const LOCAL: [&str; 10] = [
                "localhost",
                "local",
                "internal",
                "intranet",
                "lan",
                "home",
                "home.arpa",
                "corp",
                "private",
                "test",
            ];
            !d.contains('.')
                || LOCAL
                    .iter()
                    .any(|s| d == *s || d.ends_with(&format!(".{s}")))
        }
    }
}

fn private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                // 100.64.0.0/10 (carrier-grade NAT, Tailscale…)
                || (o[0] == 100 && (64..128).contains(&o[1]))
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || (s[0] & 0xfe00) == 0xfc00 // unique local fc00::/7
                || (s[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
                || v6.to_ipv4_mapped().is_some_and(|v4| private_ip(IpAddr::V4(v4)))
        }
    }
}

/// Target language for a BCP-47 tag from the system ("de-DE" → "de";
/// Chinese keeps its script: "zh-Hant-TW" → "zh-TW", "zh-Hans" → "zh-CN").
pub fn target_language(preferred: &str) -> String {
    let tag = preferred.replace('_', "-");
    let mut parts = tag.split('-');
    let lang = parts.next().unwrap_or_default().to_ascii_lowercase();
    if lang.len() < 2 || !lang.chars().all(|c| c.is_ascii_alphabetic()) {
        return "en".into();
    }
    match lang.as_str() {
        "zh" => {
            let traditional = parts
                .map(str::to_ascii_lowercase)
                .any(|p| matches!(p.as_str(), "hant" | "tw" | "hk" | "mo"));
            if traditional { "zh-TW" } else { "zh-CN" }.into()
        }
        "nb" | "nn" => "no".into(),
        "fil" => "tl".into(),
        _ => lang,
    }
}

/// The service's address for `page` translated into `lang` (from
/// `target_language`).
pub fn translate_url(provider: &str, page: &Url, lang: &str) -> Option<Url> {
    let enc = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
    let link = match provider {
        // Yandex knows Chinese as one language.
        "yandex" => format!(
            "https://translate.yandex.com/translate?url={}&lang={}",
            enc(page.as_str()),
            enc(lang.split('-').next().unwrap_or(lang))
        ),
        _ => {
            let l = enc(lang);
            format!(
                "https://translate.google.com/translate?sl=auto&tl={l}&hl={l}&u={}",
                enc(page.as_str())
            )
        }
    };
    Url::parse(&link).ok()
}

/// The user's first preferred language, as the system reports it.
#[cfg(target_os = "macos")]
pub fn system_language() -> String {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;
    objc2::rc::autoreleasepool(|_| unsafe {
        let langs: Option<Retained<AnyObject>> = msg_send![class!(NSLocale), preferredLanguages];
        let first: Option<Retained<NSString>> = langs.and_then(|a| msg_send![&*a, firstObject]);
        first.map_or_else(|| "en".into(), |s| s.to_string())
    })
}

#[cfg(windows)]
pub use crate::win::system::language as system_language;

#[cfg(not(any(target_os = "macos", windows)))]
pub fn system_language() -> String {
    std::env::var("LANG")
        .ok()
        .and_then(|l| l.split('.').next().map(str::to_string))
        .filter(|l| !l.is_empty() && l != "C")
        .unwrap_or_else(|| "en".into())
}

/// Where translating `url` goes with the current settings (None when the
/// page isn't eligible).
pub fn target_for(app: &AppHandle, url: &str, incognito: bool) -> Option<Url> {
    if !translatable(url, incognito) {
        return None;
    }
    let provider = store::lock(app).settings.translate_provider.clone();
    let page = Url::parse(url).ok()?;
    translate_url(&provider, &page, &target_language(&system_language()))
}

/// View ▸ Translate Page: the focused window's active tab.
pub fn translate_active(app: &AppHandle) {
    let active = state::lock(app)
        .active_tab()
        .map(|t| (t.url.clone(), t.incognito));
    let Some((url, incognito)) = active else {
        return;
    };
    match target_for(app, &url, incognito) {
        Some(target) => tabs::navigate_active(app, target),
        None => tabs::notice(app, "This page can't be translated"),
    }
}

/// The page context menu's "Translate Page": tab `label`.
pub fn translate_tab(app: &AppHandle, label: &str) {
    let tab = state::lock(app)
        .all_tabs()
        .find(|t| t.label() == label)
        .map(|t| (t.url.clone(), t.incognito));
    let Some((url, incognito)) = tab else {
        return;
    };
    if let (Some(target), Some(view)) = (target_for(app, &url, incognito), app.get_webview(label)) {
        crate::native::owner_goes(view.label(), target.as_str());
        let _ = view.navigate(target);
    }
}

/// Setup (main thread): offer "Translate Page" in the page context menu.
pub fn init(app: &AppHandle) {
    let ask = app.clone();
    let run = app.clone();
    native::set_translate_hook(
        Box::new(move |label| {
            state::lock(&ask)
                .all_tabs()
                .find(|t| t.label() == label)
                .is_some_and(|t| translatable(&t.url, t.incognito))
        }),
        Box::new(move |label| {
            let label = label.to_string();
            tabs::defer_main(&run, move |app| translate_tab(app, &label));
        }),
    );
}

/// What the View-menu item was last set to (2 = unknown).
static MENU_ENABLED: AtomicU8 = AtomicU8::new(2);

/// Can the page in front be translated?
pub fn offered(app: &AppHandle) -> bool {
    state::lock(app)
        .active_tab()
        .is_some_and(|t| translatable(&t.url, t.incognito))
}

/// Keep View ▸ Translate Page enabled only for eligible pages. Called with
/// every (coalesced) tab-state push and on window focus; touches the menu
/// only when the answer changes.
pub fn sync_menu(app: &AppHandle) {
    let ok = offered(app);
    if MENU_ENABLED.swap(ok as u8, Ordering::AcqRel) == ok as u8 {
        return;
    }
    if let Some(item) = app
        .menu()
        .and_then(|m| find_item(m.items().unwrap_or_default()))
    {
        let _ = item.set_enabled(ok);
    }
}

/// The menu bar was rebuilt (new shortcuts): set the new item's state.
pub fn menu_rebuilt(app: &AppHandle) {
    MENU_ENABLED.store(2, Ordering::Release);
    sync_menu(app);
}

/// The Translate item of the menu bar (searching submenus).
pub fn find_item(items: Vec<MenuItemKind<Wry>>) -> Option<MenuItem<Wry>> {
    items.into_iter().find_map(|kind| match kind {
        MenuItemKind::MenuItem(i) if i.id() == MENU_ID => Some(i),
        MenuItemKind::Submenu(s) => find_item(s.items().unwrap_or_default()),
        _ => None,
    })
}

#[derive(Serialize)]
pub struct Provider {
    id: &'static str,
    name: &'static str,
}

/// For Settings: the services and the language pages are translated into.
#[derive(Serialize)]
pub struct TranslateInfo {
    providers: Vec<Provider>,
    language: String,
}

#[tauri::command]
pub fn translate_info() -> TranslateInfo {
    TranslateInfo {
        providers: PROVIDERS
            .iter()
            .map(|&(id, name)| Provider { id, name })
            .collect(),
        language: target_language(&system_language()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_web_pages_are_translatable() {
        assert!(translatable("https://example.com/a?b=c", false));
        assert!(translatable("http://news.example.org/", false));
        assert!(!translatable("https://example.com/", true), "private tab");
        assert!(!translatable("", false), "internal page");
        assert!(!translatable("tauri://localhost/settings.html", false));
        assert!(!translatable("file:///Users/me/a.html", false));
        assert!(!translatable("data:text/html,hi", false));
        assert!(!translatable("about:blank", false));
        assert!(!translatable("https://user:pw@example.com/", false));
        for local in [
            "http://localhost:3000/",
            "http://127.0.0.1/",
            "http://10.1.2.3/",
            "http://172.20.0.1/",
            "http://192.168.1.1/admin",
            "http://169.254.1.1/",
            "http://100.100.1.1/",
            "http://[::1]/",
            "http://[fd12:3456::1]/",
            "http://[fe80::1]/",
            "http://[::ffff:192.168.0.1]/",
            "http://intranet/",
            "http://printer.local/",
            "https://wiki.corp/",
            "http://router.home.arpa/",
            "http://app.test/",
        ] {
            assert!(!translatable(local, false), "{local}");
        }
        assert!(
            translatable("http://172.32.0.1/", false),
            "public, outside 172.16/12"
        );
        assert!(translatable("https://8.8.8.8/", false));
    }

    #[test]
    fn language_follows_the_system() {
        assert_eq!(target_language("en-US"), "en");
        assert_eq!(target_language("de"), "de");
        assert_eq!(target_language("pt_BR"), "pt");
        assert_eq!(target_language("zh-Hans-CN"), "zh-CN");
        assert_eq!(target_language("zh-Hant-TW"), "zh-TW");
        assert_eq!(target_language("zh-HK"), "zh-TW");
        assert_eq!(target_language("nb-NO"), "no");
        assert_eq!(target_language(""), "en");
        assert_eq!(target_language("*"), "en");
    }

    #[test]
    fn builds_service_addresses() {
        let page = Url::parse("https://example.com/news?id=1&x=ä").unwrap();
        let g = translate_url("google", &page, "de").unwrap();
        assert_eq!(
            g.as_str(),
            "https://translate.google.com/translate?sl=auto&tl=de&hl=de&u=https%3A%2F%2Fexample.com%2Fnews%3Fid%3D1%26x%3D%25C3%25A4"
        );
        let y = translate_url("yandex", &page, "zh-TW").unwrap();
        assert_eq!(
            y.as_str(),
            "https://translate.yandex.com/translate?url=https%3A%2F%2Fexample.com%2Fnews%3Fid%3D1%26x%3D%25C3%25A4&lang=zh"
        );
        // Unknown provider ids (an old settings file) fall back to Google.
        assert_eq!(translate_url("bing", &page, "de"), Some(g));
        let back: Vec<(String, String)> = translate_url("google", &page, "fr")
            .unwrap()
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert!(back.contains(&("u".into(), page.to_string())), "{back:?}");
    }
}
