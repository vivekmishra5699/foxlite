//! What counts as "the app's own": an installed web app keeps its pages in
//! its window and hands links elsewhere to Foxlite. Two circles:
//!
//! - The **app's origin** — the start address's host (ignoring `www.` and
//!   http ↔ https, on the same port). Links that ask for a new tab or
//!   window (`target=_blank`, ⌘-click, "Open in App") load in the app's
//!   window only when they are here (`route`).
//! - The **site** — the registrable domain (`mail.google.com` →
//!   `google.com`), the unit browsers use for "same-site". A plain click
//!   from the app's site to another site leaves for Foxlite; clicks within
//!   the site stay (`leaves_app`), so sign-in pages on a sibling host
//!   (`accounts.example.com`) keep working. There is no Public Suffix List
//!   in the binary, so it is approximated: the last two labels, or three
//!   under the common two-part country suffixes (`co.uk`, `com.au`, …) and
//!   the big shared-hosting suffixes where every subdomain is somebody
//!   else's site (`github.io`, `vercel.app`, …). IP addresses and
//!   single-label hosts (`localhost`) are their own site.
//!
//! Since a site can hold pages its owner didn't write (sites.google.com
//! next to docs.google.com, a store on a shared host), the title bar shows
//! the host of every page that isn't on the app's own host, and "Not
//! Secure" over http (`title_bar`, mirrored in `src/appmode.js`).

use url::{Origin, Url};

/// Second-level labels that, under a two-letter country code, form a public
/// suffix (`co.uk`, `com.au`, `ne.jp`, `gob.mx`, …).
const CC_SECOND_LEVEL: &[&str] = &[
    "ac", "co", "com", "edu", "go", "gob", "gov", "gv", "ltd", "mil", "ne", "net", "nic", "or",
    "org", "plc", "sch",
];

/// Hosting suffixes where each subdomain belongs to someone else.
const SHARED_HOSTING: &[&str] = &[
    "appspot.com",
    "azurewebsites.net",
    "blogspot.com",
    "cloudfront.net",
    "firebaseapp.com",
    "fly.dev",
    "github.io",
    "gitlab.io",
    "glitch.me",
    "herokuapp.com",
    "netlify.app",
    "ngrok-free.app",
    "ngrok.io",
    "notion.site",
    "onrender.com",
    "pages.dev",
    "replit.app",
    "substack.com",
    "tumblr.com",
    "vercel.app",
    "web.app",
    "wordpress.com",
    "workers.dev",
];

/// The site (registrable domain) of a host name, lowercased.
pub fn site_of(host: &str) -> String {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    // IPv6 literal, IPv4 literal, or a single label: the host itself.
    if host.starts_with('[') || host.parse::<std::net::IpAddr>().is_ok() || !host.contains('.') {
        return host;
    }
    let labels: Vec<&str> = host.split('.').collect();
    let n = labels.len();
    let tail = |k: usize| labels[n.saturating_sub(k)..].join(".");
    if n >= 3 {
        let two = tail(2);
        let cc_pair = labels[n - 1].len() == 2 && CC_SECOND_LEVEL.contains(&labels[n - 2]);
        if cc_pair || SHARED_HOSTING.contains(&two.as_str()) {
            return tail(3);
        }
    }
    tail(2)
}

/// Is `url` a page of `site` (the host is the site or one of its
/// subdomains)? Only http(s) pages are.
pub fn in_scope(url: &Url, site: &str) -> bool {
    if site.is_empty() || !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == site || host.ends_with(&format!(".{site}"))
}

/// String form of `in_scope` (unparsable → out of scope).
pub fn in_scope_str(url: &str, site: &str) -> bool {
    Url::parse(url).is_ok_and(|u| in_scope(&u, site))
}

/// Two hosts name the same page host, ignoring a leading `www.`.
pub fn same_host(a: &str, b: &str) -> bool {
    let norm = |h: &str| {
        let h = h.trim_end_matches('.').to_ascii_lowercase();
        h.strip_prefix("www.").map(str::to_string).unwrap_or(h)
    };
    !a.is_empty() && norm(a) == norm(b)
}

/// Where a link from the app's window should go.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Route {
    /// Load it in the app's own window.
    App,
    /// Hand it to Foxlite (or the default browser).
    Browser,
    /// Nothing to do (not a web address).
    Ignore,
}

/// (scheme, `host[:port]`) of an http(s) origin as shown to the user (the
/// port only when it isn't the scheme's default), lowercased, without a
/// trailing dot.
fn shown_host(origin: &Origin) -> Option<(String, String)> {
    let Origin::Tuple(scheme, host, port) = origin else {
        return None;
    };
    let default = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let host = host.to_string().trim_end_matches('.').to_ascii_lowercase();
    let shown = if *port == default {
        host
    } else {
        format!("{host}:{port}")
    };
    Some((scheme.clone(), shown))
}

/// `shown_host` without a leading `www.`, for comparing.
fn host_key(shown: &str) -> &str {
    shown.strip_prefix("www.").unwrap_or(shown)
}

/// Is `url` on the app's own origin: the start address's host (ignoring a
/// leading `www.` and http ↔ https), on the same port? (The manifest's
/// `scope` is on that origin too — `manifest.rs` drops one that isn't — so
/// it adds nothing here; a narrower `scope` path would only send the app's
/// own pages to the browser.)
pub fn in_app(url: &Url, start_url: &str) -> bool {
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let (Some((_, page)), Some((_, start))) = (
        shown_host(&url.origin()),
        Url::parse(start_url)
            .ok()
            .and_then(|s| shown_host(&s.origin())),
    ) else {
        return false;
    };
    // (https://x and http://x show the same host: an upgrade isn't a move.)
    !start.is_empty() && host_key(&page) == host_key(&start)
}

/// Where a new-tab request (`target=_blank`, ⌘-click, a link another app
/// sent, "Open in App") for `url` goes from an app starting at `start_url`:
/// its window only for the app's own origin (`in_app`) — another host of
/// the same site, which may hold pages the app's owner never wrote, opens
/// in Foxlite with its address bar.
pub fn route(url: &str, start_url: &str) -> Route {
    match Url::parse(url) {
        Ok(u) if matches!(u.scheme(), "http" | "https") => {
            if in_app(&u, start_url) {
                Route::App
            } else {
                Route::Browser
            }
        }
        _ => Route::Ignore,
    }
}

/// What the app's title bar shows beside the page title.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TitleBar {
    /// The page's host (`host[:port]`), whenever it isn't the app's own
    /// start host (`www.` and http ↔ https aside) — a sign-in page on
    /// another site, or a sibling host of the same site.
    pub host: Option<String>,
    /// The page came over plain http ("Not Secure", as in the browser).
    pub not_secure: bool,
}

/// The title bar for a page at `url` in an app starting at `start_url`.
/// Mirrored by `titleBar` in `src/appmode.js`.
pub fn title_bar(url: &str, start_url: &str) -> TitleBar {
    let Ok(u) = Url::parse(url) else {
        return TitleBar::default();
    };
    // (A blob: page is shown as the origin that made it.)
    let Some((scheme, page)) = shown_host(&u.origin()) else {
        // One without an origin (`blob:null/…`, a blank one that was written
        // into) is nobody's: never taken for the app's own.
        return TitleBar {
            host: crate::url_util::made_up(url).then(|| match u.scheme() {
                "about" => "about:blank".to_string(),
                s => format!("{s}:"),
            }),
            not_secure: false,
        };
    };
    let start = Url::parse(start_url)
        .ok()
        .and_then(|s| shown_host(&s.origin()))
        .map(|(_, h)| h)
        .unwrap_or_default();
    TitleBar {
        host: (host_key(&page) != host_key(&start)).then_some(page),
        not_secure: scheme == "http",
    }
}

/// The link-click policy inside the app's window: a plain click on a link
/// to another site, made from a page of the app's own site, leaves for the
/// browser. Everything else — redirects, form posts, scripted navigations
/// (sign-in flows bounce through identity providers that way), and clicks
/// made while already on another site during such a flow — stays.
pub fn leaves_app(current: &str, target: &str, site: &str) -> bool {
    in_scope_str(current, site)
        && Url::parse(target)
            .is_ok_and(|t| matches!(t.scheme(), "http" | "https") && !in_scope(&t, site))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites_are_registrable_domains() {
        assert_eq!(site_of("mail.google.com"), "google.com");
        assert_eq!(site_of("Google.COM."), "google.com");
        assert_eq!(site_of("www.bbc.co.uk"), "bbc.co.uk");
        assert_eq!(site_of("news.example.com.au"), "example.com.au");
        assert_eq!(site_of("foo.github.io"), "foo.github.io");
        assert_eq!(site_of("a.b.myapp.vercel.app"), "myapp.vercel.app");
        assert_eq!(site_of("github.com"), "github.com");
        assert_eq!(site_of("localhost"), "localhost");
        assert_eq!(site_of("127.0.0.1"), "127.0.0.1");
        assert_eq!(site_of("[::1]"), "[::1]");
        // A two-letter TLD with an ordinary second label is a normal site.
        assert_eq!(site_of("app.notion.so"), "notion.so");
        assert_eq!(site_of("x.y.figma.de"), "figma.de");
    }

    #[test]
    fn scope_matches_the_site_and_its_subdomains() {
        let u = |s: &str| Url::parse(s).unwrap();
        assert!(in_scope(
            &u("https://mail.google.com/mail/u/0/"),
            "google.com"
        ));
        assert!(in_scope(&u("https://accounts.google.com/x"), "google.com"));
        assert!(in_scope(&u("http://google.com/"), "google.com"));
        assert!(!in_scope(&u("https://notgoogle.com/"), "google.com"));
        assert!(!in_scope(&u("https://google.com.evil.io/"), "google.com"));
        assert!(!in_scope(&u("https://example.com/"), "google.com"));
        assert!(!in_scope(&u("file:///etc/hosts"), "google.com"));
        assert!(!in_scope(&u("https://google.com/"), ""));
        assert!(in_scope(&u("http://localhost:3000/app"), "localhost"));
        assert!(!in_scope(&u("https://bar.github.io/"), "foo.github.io"));
    }

    #[test]
    fn routes_for_new_tab_requests() {
        let start = "https://docs.google.com/document/u/0/";
        assert_eq!(route("https://docs.google.com/a", start), Route::App);
        // Same site, another host — maybe user content: the browser.
        assert_eq!(
            route("https://sites.google.com/view/x", start),
            Route::Browser
        );
        assert_eq!(route("https://mail.google.com/", start), Route::Browser);
        assert_eq!(route("https://example.org/", start), Route::Browser);
        assert_eq!(route("mailto:a@b.c", start), Route::Ignore);
        assert_eq!(route("not a url", start), Route::Ignore);
    }

    #[test]
    fn the_apps_origin_is_its_start_host() {
        let u = |s: &str| Url::parse(s).unwrap();
        let start = "https://www.figma.com/files/recent";
        assert!(in_app(&u("https://figma.com/file/abc"), start));
        assert!(in_app(&u("https://www.figma.com/"), start));
        assert!(in_app(&u("http://www.figma.com/x"), start), "upgrade aside");
        assert!(in_app(&u("https://WWW.Figma.com./x"), start));
        assert!(!in_app(&u("https://help.figma.com/"), start));
        assert!(!in_app(&u("https://figma.com:8443/"), start));
        assert!(!in_app(&u("https://figma.com.evil.io/"), start));
        assert!(!in_app(&u("file:///Users/x/figma.com"), start));
        assert!(!in_app(&u("https://figma.com/"), ""));
        let local = "http://localhost:5173/";
        assert!(in_app(&u("http://localhost:5173/x"), local));
        assert!(!in_app(&u("http://localhost:3000/"), local));
        assert!(in_app(
            &u("http://127.0.0.1:47819/app/blank"),
            "http://127.0.0.1:47819/app/?pwa=1"
        ));
    }

    #[test]
    fn title_bar_names_pages_of_nobody() {
        let t = |url: &str| title_bar(url, "https://bank.example/").host;
        assert_eq!(t("blob:null/1-2").as_deref(), Some("blob:"));
        assert_eq!(t("about:blank").as_deref(), Some("about:blank"));
        assert_eq!(t("data:text/html,x").as_deref(), Some("data:"));
        assert_eq!(t("blob:https://bank.example/1-2"), None);
        assert_eq!(t(""), None);
        // (On Windows, which has no web apps, that is a web address here.)
        if !cfg!(windows) {
            assert_eq!(t("tauri://localhost/newtab.html"), None);
        }
    }

    #[test]
    fn title_bar_names_every_host_but_the_apps_own() {
        let start = "https://docs.google.com/document/u/0/";
        let t = |url: &str| title_bar(url, start);
        // The app's own pages: just the title.
        assert_eq!(
            t("https://docs.google.com/document/d/1/edit"),
            TitleBar::default()
        );
        assert_eq!(t("https://www.docs.google.com/"), TitleBar::default());
        // A page on a sibling host of the same site — the spoof this is
        // about — and a sign-in page elsewhere: their host.
        assert_eq!(
            t("https://sites.google.com/view/sign-in").host.as_deref(),
            Some("sites.google.com")
        );
        assert_eq!(
            t("https://login.microsoftonline.com/x").host.as_deref(),
            Some("login.microsoftonline.com")
        );
        // Plain http: "Not Secure", on the app's own host too.
        assert_eq!(
            t("http://docs.google.com/"),
            TitleBar {
                host: None,
                not_secure: true
            }
        );
        assert_eq!(
            t("http://evil.example:8080/"),
            TitleBar {
                host: Some("evil.example:8080".into()),
                not_secure: true
            }
        );
        // A blob: page shows the origin that made it.
        assert_eq!(
            t("blob:https://sites.google.com/0d3c-11").host.as_deref(),
            Some("sites.google.com")
        );
        // Nothing (yet) / not a web page: nothing to add.
        assert_eq!(t(""), TitleBar::default());
        // Ports count; default ports don't.
        let local = "http://localhost:5173/";
        assert_eq!(title_bar("http://localhost:5173/a", local).host, None);
        assert_eq!(
            title_bar("http://localhost:3000/", local).host.as_deref(),
            Some("localhost:3000")
        );
        assert_eq!(title_bar("https://docs.google.com:443/", start).host, None);
    }

    #[test]
    fn only_clicks_from_the_site_to_another_site_leave() {
        let site = "notion.so";
        let home = "https://www.notion.so/workspace";
        assert!(leaves_app(home, "https://example.com/article", site));
        assert!(!leaves_app(home, "https://www.notion.so/other-page", site));
        assert!(!leaves_app(home, "https://api.notion.so/x", site));
        // Mid-sign-in on another site: its links stay in the window.
        assert!(!leaves_app(
            "https://accounts.google.com/signin",
            "https://accounts.google.com/help",
            site
        ));
        assert!(!leaves_app(home, "javascript:void(0)", site));
        assert!(!leaves_app(home, "about:blank", site));
    }

    #[test]
    fn hosts_compare_without_www() {
        assert!(same_host("www.figma.com", "figma.com"));
        assert!(same_host("Figma.com.", "figma.com"));
        assert!(!same_host("mail.google.com", "docs.google.com"));
        assert!(!same_host("", ""));
    }
}
