//! Turn address-bar text into a URL: full URLs and bare domains navigate
//! directly; anything else becomes a web search with the chosen engine.
//! Also: internal-page detection (is this URL one of our bundled pages?).

use std::net::IpAddr;

use url::Url;

/// Internal home/new-tab page (bundled, loaded via `WebviewUrl::App`).
pub const NEW_TAB_PAGE: &str = "newtab.html";

/// Our bundled internal pages.
pub const INTERNAL_PAGES: [&str; 4] =
    [NEW_TAB_PAGE, "settings.html", "history.html", "source.html"];

/// Search-URL template for an engine id; `{q}` is replaced with the query.
fn search_template(engine: &str) -> &'static str {
    match engine {
        "google" => "https://www.google.com/search?q={q}",
        "bing" => "https://www.bing.com/search?q={q}",
        "brave" => "https://search.brave.com/search?q={q}",
        "ecosia" => "https://www.ecosia.org/search?q={q}",
        "startpage" => "https://www.startpage.com/sp/search?query={q}",
        "yahoo" => "https://search.yahoo.com/search?p={q}",
        _ => "https://duckduckgo.com/?q={q}",
    }
}

/// Are these the same page, whatever their queries and fragments say?
pub fn same_page(a: &str, b: &str) -> bool {
    let path = |u: &str| u.split(['?', '#']).next().map(str::to_string);
    path(a) == path(b)
}

/// Does `s` (no scheme, no whitespace) look like something the user means as a
/// host — `example.com`, `sub.example.co.uk/path`, `localhost:8080`,
/// `192.168.1.1`, `[::1]` — rather than a search like `1.5`, `e.g.` or `v2.0`?
fn looks_like_host(s: &str) -> bool {
    let authority = s.split(['/', '?', '#']).next().unwrap_or(s);
    // Strip a port, unless it's a bracketed IPv6 literal.
    let host = if authority.starts_with('[') {
        return authority.contains(']');
    } else {
        authority.rsplit_once(':').map_or(authority, |(h, port)| {
            if port.chars().all(|c| c.is_ascii_digit()) {
                h
            } else {
                authority
            }
        })
    };
    if host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok() {
        return true;
    }
    // Every label non-empty and made of URL-safe host characters, and the last
    // label (the TLD) is at least two letters — so "1.5" and "e.g." search.
    let mut labels = host.split('.');
    let Some(tld) = labels.next_back() else {
        return false;
    };
    let tld_ok = tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic());
    let mut rest = labels.peekable();
    let has_rest = rest.peek().is_some();
    tld_ok
        && has_rest
        && rest.all(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
}

/// Scheme for a bare host: plain `http` for loopback / private addresses (dev
/// servers rarely have TLS), `https` for everything else.
fn scheme_for(host: &str) -> &'static str {
    let bare = host.split([':', '/']).next().unwrap_or(host);
    let private = bare.eq_ignore_ascii_case("localhost")
        || bare
            .parse::<IpAddr>()
            .map(|ip| match ip {
                IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
                IpAddr::V6(v6) => v6.is_loopback(),
            })
            .unwrap_or(false);
    if private {
        "http"
    } else {
        "https"
    }
}

/// The results page of `engine` (a search engine id, as in the settings)
/// for `query` — always a search, never an address.
pub fn search_url(engine: &str, query: &str) -> Option<Url> {
    let q: String = url::form_urlencoded::byte_serialize(query.trim().as_bytes()).collect();
    Url::parse(&search_template(engine).replace("{q}", &q)).ok()
}

/// Parse address-bar `input` into a URL, using `engine` for searches.
pub fn to_url(input: &str, engine: &str) -> Option<Url> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }

    // Already a full URL with a web scheme.
    if let Ok(url) = Url::parse(s) {
        if matches!(url.scheme(), "http" | "https" | "file" | "about" | "data") {
            return Some(url);
        }
    }

    // Bare host like "example.com/path" or "localhost:8080".
    if !s.contains(char::is_whitespace) && looks_like_host(s) {
        if let Ok(url) = Url::parse(&format!("{}://{s}", scheme_for(s))) {
            return Some(url);
        }
    }

    // Otherwise: search.
    let query: String = url::form_urlencoded::byte_serialize(s.as_bytes()).collect();
    Url::parse(&search_template(engine).replace("{q}", &query)).ok()
}

/// [`to_url`], with a `!bang` (first or last word) resolved first when
/// `bangs` is on. An unknown bang is not special: the text is searched.
pub fn to_url_with(input: &str, engine: &str, bangs: bool) -> Option<Url> {
    if bangs {
        if let Some(b) = crate::bangs::resolve(input) {
            return Some(b.url);
        }
    }
    to_url(input, engine)
}

/// What text from the address bar / home search box / ⌘↵ / Paste and Go /
/// a bookmark or history entry opens, with the user's settings (search
/// engine, bangs). Also tells HTTPS-first where the text came from: only an
/// `http://` the user typed (`source`) loads without trying https first.
pub fn from_address_bar(
    app: &tauri::AppHandle,
    input: &str,
    source: crate::https_first::Source,
) -> Option<Url> {
    let (engine, bangs) = {
        let s = crate::store::lock(app);
        (s.settings.search_engine.clone(), s.settings.bangs)
    };
    let url = to_url_with(input, &engine, bangs)?;
    crate::https_first::note_address(input, &url, source);
    Some(url)
}

/// Is this URL one of our bundled internal pages rather than real web content?
/// Internal pages are served from the app origin only (`tauri://localhost` on
/// macOS/Linux, `http://tauri.localhost` on Windows) — an external page whose
/// path happens to end in `settings.html` is NOT internal.
pub fn is_internal(url: &str) -> bool {
    url.is_empty() || app_path(url).is_some()
}

/// Foxlite's own URL schemes: its pages (`tauri:`), its IPC (`ipc:`), the
/// wallpaper (`wallpaper:`) and Tauri's asset scheme. Pages on these are
/// "local" to Tauri — they may call into the app.
pub const APP_SCHEMES: &[&str] = &["tauri", "ipc", "wallpaper", "asset"];

pub fn is_app_scheme(scheme: &str) -> bool {
    APP_SCHEMES.iter().any(|s| scheme.eq_ignore_ascii_case(s))
}

/// How a navigation (any frame, any web view) to one of Foxlite's own
/// schemes came about — from `native::decide_policy`.
#[derive(Clone, Copy, Debug, Default)]
pub struct AppNav {
    /// Asked for by a frame that is itself one of Foxlite's pages (a link
    /// between them, a fragment, a reload).
    pub from_app_page: bool,
    /// Back / forward / reload: an entry the tab already had.
    pub history: bool,
    /// The first load of a brand-new web view, made by the app (no frame of
    /// another view asked for it).
    pub first_load: bool,
    /// Foxlite itself is loading one of its pages in this tab
    /// (`native::expect_app_load`: Home, a bookmark of a page of ours).
    pub marked: bool,
}

/// May it go ahead? Only when Foxlite did it — never because a web page
/// asked (a link, `location = …`, a form, a meta refresh, a redirect, an
/// `<iframe>`): a web page must not be able to put one of Foxlite's pages,
/// with their access to the app, in its tab or inside itself.
pub fn app_navigation_allowed(n: &AppNav) -> bool {
    n.from_app_page || n.history || n.first_load || n.marked
}

/// Path component of `url` if (and only if) it is on the app origin.
fn app_path(url: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    let local = matches!(
        (u.scheme(), u.host_str()),
        ("tauri", Some("localhost"))
            | ("http", Some("tauri.localhost"))
            | ("https", Some("tauri.localhost"))
    );
    local.then(|| u.path().to_string())
}

/// If `url` is a results page of a search engine we know, the search terms
/// (so history can show "rust lang" with a magnifier instead of the raw
/// `duckduckgo.com/?q=rust+lang`).
pub fn search_query_of(url: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    let host = u.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let param = if host == "duckduckgo.com"
        || host == "bing.com"
        || host == "search.brave.com"
        || host == "ecosia.org"
        || (host.starts_with("google.") && u.path() == "/search")
    {
        "q"
    } else if host == "startpage.com" {
        "query"
    } else if host == "search.yahoo.com" {
        "p"
    } else {
        return None;
    };
    u.query_pairs()
        .find(|(k, _)| k == param)
        .map(|(_, v)| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Which bundled page (e.g. "settings.html") an internal URL points at, ignoring
/// query/fragment. `None` for anything else (including all external URLs).
pub fn page_of(url: &str) -> Option<&'static str> {
    let path = app_path(url)?;
    let name = path.rsplit('/').next().unwrap_or("");
    INTERNAL_PAGES.into_iter().find(|p| *p == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nav(s: &str) -> String {
        to_url(s, "duckduckgo").unwrap().to_string()
    }

    #[test]
    fn same_page_ignores_query_and_fragment() {
        let a = "https://a.example/story?utm=1#c2";
        assert!(same_page(a, "https://a.example/story"));
        assert!(!same_page(a, "https://a.example/story/2"));
        assert!(!same_page(a, "https://b.example/story"));
        assert!(!same_page("https://a.example/", ""));
    }

    #[test]
    fn full_urls_pass_through() {
        assert_eq!(
            nav("https://example.com/a?b=1"),
            "https://example.com/a?b=1"
        );
        assert_eq!(nav("http://localhost:3000/x"), "http://localhost:3000/x");
    }

    #[test]
    fn bare_hosts_navigate() {
        assert_eq!(nav("example.com"), "https://example.com/");
        assert_eq!(
            nav("sub.example.co.uk/path"),
            "https://sub.example.co.uk/path"
        );
        assert_eq!(nav("localhost:8080"), "http://localhost:8080/");
        assert_eq!(nav("192.168.1.10/admin"), "http://192.168.1.10/admin");
        assert_eq!(nav("1.1.1.1"), "https://1.1.1.1/");
    }

    #[test]
    fn dotted_non_hosts_search() {
        for s in ["1.5", "e.g.", "v2.0", "node.js is fun", "3.14 pi", "a."] {
            assert!(nav(s).starts_with("https://duckduckgo.com/?q="), "{s}");
        }
        assert_eq!(nav("hello world"), "https://duckduckgo.com/?q=hello+world");
    }

    #[test]
    fn search_urls_are_always_searches() {
        assert_eq!(
            search_url("duckduckgo", "example.com").unwrap().as_str(),
            "https://duckduckgo.com/?q=example.com"
        );
        assert_eq!(
            search_url("google", " a&b ").unwrap().as_str(),
            "https://www.google.com/search?q=a%26b"
        );
    }

    #[test]
    fn engines() {
        assert!(to_url("cats", "google")
            .unwrap()
            .as_str()
            .starts_with("https://www.google.com/"));
        assert!(to_url("cats", "nope")
            .unwrap()
            .as_str()
            .starts_with("https://duckduckgo.com/"));
    }

    #[test]
    fn bangs_only_when_enabled_and_known() {
        let with = |s: &str, on: bool| to_url_with(s, "duckduckgo", on).unwrap().to_string();
        assert_eq!(
            with("!w rust", true),
            "https://en.wikipedia.org/w/index.php?search=rust"
        );
        // Off: the text is an ordinary search, bang and all.
        assert_eq!(
            with("!w rust", false),
            "https://duckduckgo.com/?q=%21w+rust"
        );
        // Unknown bang: searched unchanged with the default engine.
        assert_eq!(
            with("!nosuch rust", true),
            "https://duckduckgo.com/?q=%21nosuch+rust"
        );
        // Addresses are unaffected.
        assert_eq!(with("example.com", true), "https://example.com/");
        assert_eq!(with("wow!", true), "https://duckduckgo.com/?q=wow%21");
    }

    #[test]
    fn search_queries_are_recognised() {
        assert_eq!(
            search_query_of("https://duckduckgo.com/?q=rust+lang&ia=web").as_deref(),
            Some("rust lang")
        );
        assert_eq!(
            search_query_of("https://www.google.com/search?q=cats&hl=en").as_deref(),
            Some("cats")
        );
        assert_eq!(
            search_query_of("https://www.startpage.com/sp/search?query=x").as_deref(),
            Some("x")
        );
        assert_eq!(search_query_of("https://www.google.com/maps?q=cats"), None);
        assert_eq!(search_query_of("https://duckduckgo.com/?q="), None);
        assert_eq!(search_query_of("https://example.com/?q=cats"), None);
    }

    #[test]
    fn only_foxlite_opens_its_own_pages() {
        for sc in ["tauri", "TAURI", "ipc", "wallpaper", "asset"] {
            assert!(is_app_scheme(sc), "{sc}");
        }
        for sc in ["http", "https", "about", "data", "blob", "file", "tauri-x"] {
            assert!(!is_app_scheme(sc), "{sc}");
        }
        // A web page's link, script, form, refresh, redirect or frame.
        assert!(!app_navigation_allowed(&AppNav::default()));
        for ok in [
            AppNav {
                from_app_page: true,
                ..Default::default()
            },
            AppNav {
                history: true,
                ..Default::default()
            },
            AppNav {
                first_load: true,
                ..Default::default()
            },
            AppNav {
                marked: true,
                ..Default::default()
            },
        ] {
            assert!(app_navigation_allowed(&ok), "{ok:?}");
        }
    }

    #[test]
    fn internal_only_on_app_origin() {
        assert!(is_internal(""));
        assert!(is_internal("tauri://localhost/settings.html?x=1"));
        assert!(is_internal("http://tauri.localhost/history.html"));
        assert!(!is_internal("https://example.com/settings.html"));
        assert!(!is_internal("https://example.com/?ref=tauri.localhost"));
        assert!(!is_internal("https://tauri.localhost.evil.com/newtab.html"));
        assert_eq!(
            page_of("tauri://localhost/settings.html#a"),
            Some("settings.html")
        );
        assert_eq!(
            page_of("tauri://localhost/newtab.html?incognito=1"),
            Some("newtab.html")
        );
        assert_eq!(page_of("https://example.com/settings.html"), None);
        assert_eq!(page_of("tauri://localhost/other.html"), None);
    }
}
