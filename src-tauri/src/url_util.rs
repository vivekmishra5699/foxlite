//! Turn address-bar text into a URL: full URLs and bare domains navigate
//! directly; anything else becomes a web search with the chosen engine.
//! Also: internal-page detection (is this URL one of our bundled pages?).

use std::borrow::Cow;
use std::net::IpAddr;

use url::{Origin, Url};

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

/// What an engine is called (as in `src/util.js`).
pub fn engine_name(engine: &str) -> &'static str {
    match engine {
        "google" => "Google",
        "bing" => "Bing",
        "brave" => "Brave",
        "ecosia" => "Ecosia",
        "startpage" => "Startpage",
        "yahoo" => "Yahoo",
        _ => "DuckDuckGo",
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
    /// A server's redirect led here, whoever started the load.
    pub redirect: bool,
    /// Into a frame of a page (or a new window), not a tab's whole page.
    pub in_frame: bool,
    /// Into a pop-up window.
    pub popup: bool,
}

/// May it go ahead? Only when Foxlite did it — never because a web page
/// asked (a link, `location = …`, a form, a meta refresh, a redirect, an
/// `<iframe>`): a web page must not be able to put one of Foxlite's pages,
/// with their access to the app, in its tab or inside itself. A redirect is
/// always a server's doing: a new tab, a reload and a link on one of our
/// pages can all end in one. Frames and pop-ups never show our pages.
pub fn app_navigation_allowed(n: &AppNav) -> bool {
    !(n.redirect || n.in_frame || n.popup)
        && (n.from_app_page || n.history || n.first_load || n.marked)
}

/// Path component of `url` if (and only if) it is on the app origin. Each
/// system has its own; elsewhere `tauri.localhost` is a web address like any
/// other (whatever listens on this Mac's port 80).
fn app_path(url: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    let local = match (u.scheme(), u.host_str()) {
        ("tauri", Some("localhost")) => !cfg!(windows),
        ("http" | "https", Some("tauri.localhost")) => cfg!(windows),
        _ => false,
    };
    local.then(|| u.path().to_string())
}

/// A page that a site made up in the tab (`blob:`, `data:`, a blank one it
/// wrote into) rather than one that came from an address.
pub fn made_up(url: &str) -> bool {
    !(url.starts_with("http:")
        || url.starts_with("https:")
        || url.starts_with("file:")
        || is_internal(url))
}

/// `url` as it is shown and kept: without a login ([`without_login`]), and
/// without the words a link wants the page scrolled to (`#:~:text=some%20words`,
/// a text fragment) — those are no part of where the page is.
pub fn plain(url: &str) -> Cow<'_, str> {
    let url = without_login(url);
    let Some(at) = url.find(":~:") else {
        return url;
    };
    match url.find('#') {
        Some(hash) if hash < at => Cow::Owned(url[..at].trim_end_matches('#').to_string()),
        _ => url,
    }
}

/// `url` without the login that may be in it (`https://name:password@site/`).
pub fn without_login(url: &str) -> Cow<'_, str> {
    if !url.contains('@') {
        return Cow::Borrowed(url);
    }
    match Url::parse(url) {
        Ok(mut u)
            if matches!(u.scheme(), "http" | "https")
                && (!u.username().is_empty() || u.password().is_some()) =>
        {
            let _ = u.set_username("");
            let _ = u.set_password(None);
            Cow::Owned(u.into())
        }
        _ => Cow::Borrowed(url),
    }
}

/// Longest host shown whole in the link preview.
#[cfg_attr(windows, allow(dead_code))]
const LINK_HOST: usize = 48;

/// `url` for the link preview, which leaves out the middle of what doesn't
/// fit: no login in front of the host, and a long host loses its start,
/// never its end (whose it is).
#[cfg_attr(windows, allow(dead_code))]
pub fn shown_link(url: &str) -> Cow<'_, str> {
    let url = without_login(url);
    let long = Url::parse(&url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .filter(|h| h.len() > LINK_HOST);
    match long {
        // (Hosts of web addresses are ASCII.)
        Some(h) if h.is_ascii() => {
            let end = format!("…{}", &h[h.len() - (LINK_HOST - 1)..]);
            Cow::Owned(url.replacen(&h, &end, 1))
        }
        _ => url,
    }
}

/// The address that brings a tab at `url` back later (session, Reopen
/// Closed Tab). A made-up page is gone with its tab: then its site's front
/// page, if it is a site's.
pub fn lasting(url: &str) -> Option<String> {
    if !made_up(url) {
        return Some(without_login(url).into_owned());
    }
    match Url::parse(url).ok()?.origin() {
        o @ Origin::Tuple(..) => Some(format!("{}/", o.ascii_serialization())),
        Origin::Opaque(_) => None,
    }
}

/// How much of whose page it is fits in a pop-up's title bar.
const POPUP_WHO: usize = 32;

/// What the title bar of a pop-up says. A pop-up has no address bar, so
/// whose page it is always comes first; what the page calls itself follows.
pub fn popup_title(url: &str, title: &str) -> String {
    let who = whose(url);
    match crate::http_auth::tame(title) {
        t if t.is_empty() => who,
        t => format!("{who} · {t}"),
    }
}

/// Whose page is at `url`, in a few words of ours: where there is no address
/// bar (pop-ups, full screen).
pub fn whose(url: &str) -> String {
    match Url::parse(url) {
        Ok(u) => match u.origin() {
            Origin::Tuple(scheme, host, port) => {
                let (start, usual) = match scheme.as_str() {
                    "https" => (String::new(), 443),
                    "http" => ("http://".to_string(), 80),
                    s => (format!("{s}://"), 0),
                };
                let mut host = host.to_string();
                if port != usual {
                    host = format!("{host}:{port}");
                }
                // The end of a long name says whose it is.
                let (len, room) = (host.chars().count(), POPUP_WHO - start.len());
                if len > room {
                    let end: String = host.chars().skip(len - room + 1).collect();
                    host = format!("…{end}");
                }
                format!("{start}{host}")
            }
            Origin::Opaque(_) if u.scheme() == "about" => "about:blank".to_string(),
            Origin::Opaque(_) => format!("{}:", u.scheme()),
        },
        Err(_) => "about:blank".to_string(),
    }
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

/// The address of `page` of Foxlite's on this system, for tests.
#[cfg(test)]
pub fn own(page: &str) -> String {
    let origin = if cfg!(windows) {
        "http://tauri.localhost"
    } else {
        "tauri://localhost"
    };
    format!("{origin}/{page}")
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
        // A server's redirect, also when the load it is part of was fine.
        assert!(!app_navigation_allowed(&AppNav {
            from_app_page: true,
            history: true,
            first_load: true,
            marked: true,
            redirect: true,
            ..Default::default()
        }));
        // Nor into a frame or a pop-up, however it came about.
        for (in_frame, popup) in [(true, false), (false, true)] {
            assert!(!app_navigation_allowed(&AppNav {
                from_app_page: true,
                history: true,
                first_load: true,
                marked: true,
                redirect: false,
                in_frame,
                popup,
            }));
        }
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
        assert!(is_internal(own("settings.html?x=1").as_str()));
        // Windows' form of it is a web address anywhere else.
        for u in ["http", "https"].map(|s| format!("{s}://tauri.localhost/history.html")) {
            assert_eq!(is_internal(&u), cfg!(windows), "{u}");
        }
        assert!(!is_internal("https://example.com/settings.html"));
        assert!(!is_internal("https://example.com/?ref=tauri.localhost"));
        assert!(!is_internal("https://tauri.localhost.evil.com/newtab.html"));
        assert_eq!(
            page_of(own("settings.html#a").as_str()),
            Some("settings.html")
        );
        assert_eq!(
            page_of(own("newtab.html?incognito=1").as_str()),
            Some("newtab.html")
        );
        assert_eq!(page_of("https://example.com/settings.html"), None);
        assert_eq!(page_of(own("other.html").as_str()), None);
    }

    #[test]
    fn words_to_scroll_to_are_no_part_of_an_address() {
        for (url, kept) in [
            (
                "https://a.example/x#:~:text=some%20words",
                "https://a.example/x",
            ),
            (
                "https://a.example/x#part:~:text=words",
                "https://a.example/x#part",
            ),
            ("https://me:pw@a.example/#:~:text=a,b", "https://a.example/"),
            (
                "https://a.example/x?q=:~:text",
                "https://a.example/x?q=:~:text",
            ),
            ("https://a.example/x#part", "https://a.example/x#part"),
        ] {
            assert_eq!(plain(url), kept);
        }
    }

    #[test]
    fn a_login_in_an_address_is_left_out() {
        let w = |u: &str| without_login(u).into_owned();
        assert_eq!(
            w("https://me:secret@a.example/x?y#z"),
            "https://a.example/x?y#z"
        );
        assert_eq!(w("http://me@a.example:8080/"), "http://a.example:8080/");
        assert_eq!(w("https://:secret@a.example/"), "https://a.example/");
        // An @ elsewhere is part of the address.
        for u in [
            "https://social.example/@me",
            "https://a.example/?to=me@b.example",
            "mailto:me@a.example",
            "https://a.example/",
            "",
        ] {
            assert_eq!(w(u), u);
        }
    }

    #[test]
    fn a_link_shows_whose_it_is() {
        for u in [
            "",
            "https://a.example/x",
            "mailto:me@a.example",
            "about:blank",
        ] {
            assert_eq!(shown_link(u), u);
        }
        assert_eq!(
            shown_link("https://www.bank.example%2Flogin%2Fsecure@evil.example/x"),
            "https://evil.example/x"
        );
        let long = format!("https://www.bank.example.{}.evil.example/x", "a".repeat(60));
        let shown = shown_link(&long).into_owned();
        assert!(shown.starts_with("https://…aaa") && shown.ends_with("a.evil.example/x"));
    }

    #[test]
    fn made_up_pages_come_back_as_their_site() {
        for u in [
            "blob:https://a.example/1-2",
            "data:text/html,x",
            "about:blank",
        ] {
            assert!(made_up(u), "{u}");
        }
        for u in ["", "https://a.example/", "file:///x", own("a").as_str()] {
            assert!(!made_up(u), "{u}");
            assert_eq!(lasting(u).as_deref(), Some(u));
        }
        assert_eq!(
            lasting("blob:https://a.example:8443/1-2").as_deref(),
            Some("https://a.example:8443/")
        );
        assert_eq!(lasting("blob:null/1-2"), None);
        assert_eq!(lasting("data:text/html,x"), None);
        assert_eq!(
            lasting("https://me:secret@a.example/").as_deref(),
            Some("https://a.example/")
        );
    }

    #[test]
    fn a_popup_says_whose_it_is() {
        let t = popup_title;
        assert_eq!(
            t("https://accounts.google.com/o/oauth2?x", "Sign in"),
            "accounts.google.com · Sign in"
        );
        assert_eq!(t("https://a.example/", " "), "a.example");
        assert_eq!(t("http://a.example/", "Bank"), "http://a.example · Bank");
        assert_eq!(t("https://a.example:8443/", ""), "a.example:8443");
        // Nothing there yet, or written into it by the page that opened it.
        assert_eq!(t("", "google.com"), "about:blank · google.com");
        assert_eq!(t("about:blank", "Google"), "about:blank · Google");
        assert_eq!(t("data:text/html,x", "Google"), "data: · Google");
        assert_eq!(
            t("blob:https://evil.example/1", "Bank"),
            "evil.example · Bank"
        );
        assert_eq!(t("https://google.com@evil.example/", ""), "evil.example");
        // A long name keeps the end that counts.
        let long = t(
            "https://accounts.google.com.signin.secure.evil.example/",
            "",
        );
        assert!(long.starts_with('…') && long.ends_with(".secure.evil.example"));
        assert_eq!(long.chars().count(), POPUP_WHO);
        let long = t("http://a.very.long.name.of.a.host.evil.example/", "");
        assert!(long.starts_with("http://…") && long.ends_with(".evil.example"));
        // Lookalike letters and text that turns the line around.
        assert!(t("https://аpple.com/", "").starts_with("xn--"));
        assert_eq!(
            t("https://a.example/", "x\u{202e}y\nz"),
            "a.example · x y z"
        );
    }
}
