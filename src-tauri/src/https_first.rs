//! HTTPS-first: a page opened as `http://` in a tab or pop-up window — a
//! clicked link, a bookmark, a history entry, a redirect, a typed bare host —
//! is tried over `https://` first. If the secure attempt fails (TLS /
//! certificate error, no answer on 443, or the site bounces straight back to
//! http), the tab shows an interstitial that offers to continue over http.
//! Never upgraded: localhost, loopback and private-network addresses, local
//! names (`router`, `nas.local`, `*.lan`…), http on a non-default port (dev
//! servers), non-GET requests, and sites plain http was chosen for:
//!
//!   - an address the user *typed* with `http://` and opened with ↵ (address
//!     bar or home search box; not a bookmark, history or suggestion row, a
//!     dropped link or Paste and Go — see `url_util::from_address_bar`)
//!     loads as typed — in that tab, and the tabs and pop-ups it opens, until
//!     it closes. Another tab still tries https first.
//!   - "Continue" on the interstitial: for every normal tab of that profile
//!     until Foxlite quits; in a private tab, or an agent's, only for that
//!     tab (and what it opens).
//!
//! A choice made in a normal tab never reaches a private one, and one made
//! in a private tab never leaves it.
//!
//! Mechanism: no script, no polling. The navigation-policy hook Foxlite
//! already has on wry's delegate (`native::decide_policy`) asks
//! [`on_policy`] about main-frame `http:` navigations of tabs; an upgrade
//! cancels that navigation and loads the https URL instead (next run-loop
//! turn). `webView:didFailProvisionalNavigation:withError:` (added to wry's
//! delegate) reports failures to [`on_failed`]; the interstitial is WebKit's
//! own error-page load (`_loadAlternateHTMLString:…forUnreachableURL:`), so
//! the address bar keeps the http URL with its "Not Secure" state and Reload
//! retries the upgrade.
//!
//! WebKit has native pieces too, examined and not used as the mechanism:
//! `WKWebViewConfiguration.upgradeKnownHostsToHTTPS` (on by default — WebKit
//! silently upgrades hosts on its built-in list; it stays on and composes
//! with this) and `WKWebpagePreferences.preferredHTTPSNavigationPolicy`
//! (public only from macOS 26; its user-mediated mode stalls a navigation
//! without a documented callback, and per-site exemptions would need a
//! per-navigation preferences hook). This works the same on macOS 12+.

use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};
use url::Url;

use crate::profiles::StoreId;

/// Where the interstitial comes from, as far as WebKit knows. Not the site it
/// is about, whose scripts could then press its Continue from another frame
/// or window. No web page can be here: nothing answers for this scheme.
pub const OWN_PAGE: &str = "foxlite-page://https-first/";

/// Upgraded loads give up after this long without a response (a host that
/// silently drops port 443 would otherwise hang for WebKit's 60 s).
pub const UPGRADE_TIMEOUT_SECS: f64 = 10.0;
/// An upgrade still waiting to commit is forgotten after this long.
const PENDING_TTL: Duration = Duration::from_secs(45);
/// Upgrading the same site in the same tab this often within `LOOP_WINDOW`,
/// each time without the user doing anything, means the site keeps sending
/// us back to http (by script or refresh): stop and ask instead of looping.
const LOOP_LIMIT: usize = 3;
const LOOP_WINDOW: Duration = Duration::from_secs(20);

static ENABLED: AtomicBool = AtomicBool::new(true);
static STATE: Mutex<State> = Mutex::new(State::new());

/// What kind of navigation WebKit is asking about (`WKNavigationType`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum NavKind {
    /// A link the user (or a script `click()`) activated.
    Link,
    Form,
    BackForward,
    Reload,
    #[default]
    Other,
}

impl NavKind {
    /// From `WKNavigationType` (LinkActivated 0, FormSubmitted 1,
    /// BackForward 2, Reload 3, FormResubmitted 4, Other -1).
    #[cfg_attr(windows, allow(dead_code))]
    pub fn from_wk(t: isize) -> NavKind {
        match t {
            0 => NavKind::Link,
            1 | 4 => NavKind::Form,
            2 => NavKind::BackForward,
            3 => NavKind::Reload,
            _ => NavKind::Other,
        }
    }
}

/// A main-frame navigation of a tab or pop-up, as the policy hook sees it.
#[derive(Clone, Debug, Default)]
pub struct NavCheck {
    pub url: String,
    pub kind: NavKind,
    /// GET (only those can be re-requested as https).
    pub get: bool,
    /// A server redirect (`_isRedirect`), when WebKit tells us.
    pub redirect: Option<bool>,
    /// Started by the user (click, typing) rather than by a script or a
    /// refresh (`_isUserInitiated`), when WebKit tells us.
    pub user: Option<bool>,
    /// The view is private (its data store isn't persistent).
    pub private: bool,
    /// The data store of the profile it belongs to (`None`: the default one,
    /// or a private view's).
    pub store: Option<StoreId>,
    /// Host of the frame that asked for the navigation (`sourceFrame`'s
    /// security origin), when WebKit tells us.
    pub source: Option<String>,
    /// The interstitial asked, on screen in this very view ([`OWN_PAGE`]).
    pub from_interstitial: bool,
}

/// Where address-bar text came from (`url_util::from_address_bar`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source<'a> {
    /// Typed by the user and opened with ↵ in this tab (its label) — the
    /// address bar or the home page's search box.
    Typed(&'a str),
    /// Typed by the user and opened in a new tab (⌘↵).
    TypedNewTab,
    /// Anything else: a bookmark, a history or suggestion row, a dropped
    /// link, Paste and Go, a link from Settings.
    Other,
}

/// Where a "plain http is fine for this site" choice applies.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Scope {
    /// Every normal (non-private) tab and pop-up of the profile with this
    /// data store, until Foxlite quits.
    Normal(Option<StoreId>),
    /// One tab or pop-up (by label) and the ones it opens later
    /// ([`State::inherit`]), until it closes.
    Tab(String),
}

/// Why the interstitial is shown (wording only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// TLS handshake / certificate problem.
    Certificate,
    /// Nothing answered over https (refused, timed out, dropped).
    NoAnswer,
    /// The https site sent us straight back to http.
    Downgrade,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Cancel; load this https URL instead.
    Upgrade(String),
    /// Cancel; show the interstitial for this http URL.
    Interstitial(String, Reason),
}

struct Pending {
    /// The tab (None: a typed address whose tab isn't known yet — matched by
    /// URL).
    label: Option<String>,
    http: String,
    https: String,
    host: String,
    at: Instant,
}

struct State {
    /// Sites plain http was chosen for: (where, host). Session only.
    allowed: Vec<(Scope, String)>,
    /// `http://` typed and opened with ⌘↵: the new tab isn't known yet, so
    /// the choice goes to the first tab that asks for exactly this URL —
    /// (URL, host, when).
    typed_new: Vec<(String, String, Instant)>,
    /// Upgrades waiting to commit or fail.
    pending: Vec<Pending>,
    /// Recent upgrades (tab, host, when) for loop detection.
    recent: Vec<(String, String, Instant)>,
    /// Tabs showing the interstitial: (tab, the http URL it offers).
    shown: Vec<(String, String)>,
    /// The host of the page each tab last committed: (tab, host).
    pages: Vec<(String, String)>,
}

/// Most "http is fine" choices kept (the oldest per-tab ones go first).
const ALLOWED_CAP: usize = 256;

impl State {
    const fn new() -> Self {
        State {
            allowed: Vec::new(),
            typed_new: Vec::new(),
            pending: Vec::new(),
            recent: Vec::new(),
            shown: Vec::new(),
            pages: Vec::new(),
        }
    }

    fn allow(&mut self, scope: Scope, host: &str) {
        if self.allowed.iter().any(|(s, h)| *s == scope && h == host) {
            return;
        }
        self.allowed.push((scope, host.to_string()));
        if self.allowed.len() > ALLOWED_CAP {
            let oldest = self
                .allowed
                .iter()
                .position(|(s, _)| matches!(s, Scope::Tab(_)))
                .unwrap_or(0);
            self.allowed.remove(oldest);
        }
    }

    /// May tab `label`, which `nav` is of, load `host` over plain http?
    fn is_allowed(&self, label: &str, nav: &NavCheck, host: &str) -> bool {
        self.allowed.iter().any(|(scope, h)| {
            h == host
                && match scope {
                    Scope::Normal(store) => !nav.private && *store == nav.store,
                    Scope::Tab(l) => l == label,
                }
        })
    }

    /// Tab or pop-up `to` was opened from `from`: it gets `from`'s own
    /// choices (a site typed with `http://` there keeps working in a link
    /// opened in a new tab or a sign-in pop-up).
    fn inherit(&mut self, from: &str, to: &str) {
        let mine: Vec<String> = self
            .allowed
            .iter()
            .filter(|(s, _)| *s == Scope::Tab(from.to_string()))
            .map(|(_, h)| h.clone())
            .collect();
        for host in mine {
            self.allow(Scope::Tab(to.to_string()), &host);
        }
    }

    /// Tab or pop-up `label` is gone: forget everything about it.
    fn forget(&mut self, label: &str) {
        self.allowed
            .retain(|(s, _)| *s != Scope::Tab(label.to_string()));
        self.pending.retain(|p| p.label.as_deref() != Some(label));
        self.recent.retain(|(l, _, _)| l != label);
        self.shown.retain(|(l, _)| l != label);
        self.pages.retain(|(l, _)| l != label);
    }

    /// The address bar opened `url` from `input` (see [`note_address`]).
    fn note_address(
        &mut self,
        input: &str,
        url: &Url,
        source: Source,
        enabled: bool,
        now: Instant,
    ) {
        let typed = input.trim();
        let scheme_typed = typed
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
            || typed
                .get(..8)
                .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
        if url.scheme() == "http" && scheme_typed {
            let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
                return;
            };
            match source {
                Source::Typed(label) => self.allow(Scope::Tab(label.to_string()), &host),
                Source::TypedNewTab => {
                    self.typed_new.retain(|(u, _, at)| {
                        u != url.as_str() && now.duration_since(*at) < PENDING_TTL
                    });
                    self.typed_new.push((url.to_string(), host, now));
                    if self.typed_new.len() > 8 {
                        self.typed_new.remove(0);
                    }
                }
                // A stored or pasted `http://` address is not a choice.
                Source::Other => {}
            }
        } else if url.scheme() == "https"
            && !scheme_typed
            && !typed.contains(char::is_whitespace)
            && enabled
            && crate::url_util::search_query_of(url.as_str()).is_none()
        {
            self.note_soft(url, now);
        }
    }

    fn decide(&mut self, label: &str, nav: &NavCheck, enabled: bool, now: Instant) -> Decision {
        let Ok(url) = Url::parse(&nav.url) else {
            return Decision::Allow;
        };
        self.pending
            .retain(|p| now.duration_since(p.at) < PENDING_TTL);
        self.recent
            .retain(|(_, _, at)| now.duration_since(*at) < LOOP_WINDOW);
        self.typed_new
            .retain(|(_, _, at)| now.duration_since(*at) < PENDING_TTL);
        let host = url.host_str().unwrap_or_default().to_ascii_lowercase();

        // The interstitial in this tab: its "Continue" link is the user's
        // choice; Reload retries https; anything else leaves it.
        if let Some(i) = self.shown.iter().position(|(l, _)| l == label) {
            if same_url(&self.shown[i].1, &nav.url) {
                // (The page before it, still there for a moment, or the one
                // that opened this pop-up can have links there too.)
                let pressed = nav.kind == NavKind::Link && nav.user != Some(false);
                if pressed && nav.from_interstitial {
                    self.shown.remove(i);
                    // (An agent's yes isn't the owner's.)
                    let agent = label.starts_with(crate::state::AGENT_LABEL_PREFIX);
                    let scope = if nav.private || agent {
                        Scope::Tab(label.to_string())
                    } else {
                        Scope::Normal(nav.store)
                    };
                    self.allow(scope, &host);
                    return Decision::Allow;
                }
            } else {
                self.shown.remove(i);
            }
        }
        // The new tab an `http://` address was typed for (⌘↵): the choice
        // is this tab's.
        if let Some(i) = self
            .typed_new
            .iter()
            .position(|(u, _, _)| same_url(u, &nav.url))
        {
            let (_, typed_host, _) = self.typed_new.remove(i);
            self.allow(Scope::Tab(label.to_string()), &typed_host);
        }
        if url.scheme() != "http" || !enabled || !nav.get || is_exempt(&url) {
            return Decision::Allow;
        }
        if self.is_allowed(label, nav, &host) {
            return Decision::Allow;
        }
        // Did the site itself ask (or is it unknown who did)? Another page
        // sending this tab to a site's http address says nothing about that
        // site's https.
        let from_site = nav.source.as_deref().is_none_or(|s| same_site(s, &host));
        // Sent back to http by the site we just upgraded → it has no working
        // https: ask. (A server redirect when WebKit says so; otherwise an
        // http request for the site, from the site, before the https page
        // committed.)
        let bounced = self
            .pending
            .iter()
            .any(|p| p.label.as_deref() == Some(label) && p.host == host)
            && nav.redirect.unwrap_or(from_site);
        // Only navigations nobody asked for can be a loop; a user action
        // starts the count again.
        let scripted = nav.user.map_or(nav.kind == NavKind::Other, |u| !u);
        if !scripted {
            self.recent.retain(|(l, _, _)| l != label);
        }
        // …and only the site sending us back to itself counts: the page
        // this tab committed is that site (and so is the frame that asked).
        let on_site = self
            .pages
            .iter()
            .any(|(l, h)| l == label && same_site(h, &host));
        let counts = scripted && on_site && from_site;
        let looping = counts
            && self
                .recent
                .iter()
                .filter(|(l, h, _)| l == label && *h == host)
                .count()
                >= LOOP_LIMIT;
        if bounced || looping {
            self.pending.retain(|p| p.label.as_deref() != Some(label));
            self.shown.retain(|(l, _)| l != label);
            self.shown.push((label.to_string(), nav.url.clone()));
            return Decision::Interstitial(nav.url.clone(), Reason::Downgrade);
        }
        let Some(https) = upgraded(&url) else {
            return Decision::Allow;
        };
        self.pending.retain(|p| p.label.as_deref() != Some(label));
        self.pending.push(Pending {
            label: Some(label.to_string()),
            http: nav.url.clone(),
            https: https.clone(),
            host: host.clone(),
            at: now,
        });
        if self.pending.len() > 32 {
            self.pending.remove(0);
        }
        if counts {
            self.recent.push((label.to_string(), host, now));
        }
        Decision::Upgrade(https)
    }

    /// A typed bare host became `https://…` (see `url_util::to_url`): if
    /// that fails, offer http like any upgrade.
    fn note_soft(&mut self, https: &Url, now: Instant) {
        let Some(http) = downgraded(https) else {
            return;
        };
        self.pending
            .retain(|p| !(p.label.is_none() && p.https == https.as_str()));
        self.pending.push(Pending {
            label: None,
            http,
            https: https.to_string(),
            host: https.host_str().unwrap_or_default().to_ascii_lowercase(),
            at: now,
        });
        if self.pending.len() > 32 {
            self.pending.remove(0);
        }
    }

    /// A provisional load of tab `label` failed. Returns the http URL to
    /// offer when it was an upgrade that failed for an https reason.
    fn failed(
        &mut self,
        label: &str,
        failing: Option<&str>,
        domain: &str,
        code: isize,
        now: Instant,
    ) -> Option<(String, Reason)> {
        self.pending
            .retain(|p| now.duration_since(p.at) < PENDING_TTL);
        let i = self
            .pending
            .iter()
            .position(|p| match (&p.label, failing) {
                (Some(l), Some(f)) => l == label && (same_url(f, &p.https) || host_of(f) == p.host),
                (Some(l), None) => l == label,
                (None, Some(f)) => same_url(f, &p.https),
                (None, None) => false,
            })?;
        let p = self.pending.remove(i);
        let reason = https_failure(domain, code)?;
        self.shown.retain(|(l, _)| l != label);
        self.shown.push((label.to_string(), p.http.clone()));
        Some((p.http, reason))
    }

    /// Tab `label` committed `url`: its upgrade (if any) is over, and this
    /// is the page that is on screen.
    fn committed(&mut self, label: &str, url: &str) {
        self.pending.retain(|p| {
            p.label.as_deref() != Some(label) && !(p.label.is_none() && same_url(&p.https, url))
        });
        self.shown
            .retain(|(l, shown)| l != label || same_url(shown, url));
        self.pages.retain(|(l, _)| l != label);
        let host = host_of(url);
        if !host.is_empty() {
            self.pages.push((label.to_string(), host));
        }
    }
}

/// The same site for loop detection: the same host, give or take `www.`
/// (no public-suffix list here, so nothing wider — `a.github.io` must not
/// speak for `b.github.io`).
fn same_site(a: &str, b: &str) -> bool {
    let bare = |h: &str| {
        let h = h.trim_end_matches('.').to_ascii_lowercase();
        h.strip_prefix("www.").map(str::to_string).unwrap_or(h)
    };
    !a.is_empty() && bare(a) == bare(b)
}

fn host_of(url: &str) -> String {
    Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_default()
}

fn same_url(a: &str, b: &str) -> bool {
    match (Url::parse(a), Url::parse(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// `http://host/path` → `https://host/path` (default port only).
fn upgraded(url: &Url) -> Option<String> {
    let mut u = url.clone();
    u.set_scheme("https").ok()?;
    Some(u.to_string())
}

fn downgraded(url: &Url) -> Option<String> {
    let mut u = url.clone();
    u.set_scheme("http").ok()?;
    Some(u.to_string())
}

/// Never upgraded: loopback / private / link-local addresses, local names,
/// and http on a port other than 80.
pub fn is_exempt(url: &Url) -> bool {
    if url.port().is_some() {
        return true;
    }
    let Some(host) = url.host_str() else {
        return true;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => {
                v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified()
            }
            IpAddr::V6(v6) => {
                let seg = v6.segments()[0];
                v6.is_loopback()
                    || v6.is_unspecified()
                    || (seg & 0xfe00) == 0xfc00 // unique local fc00::/7
                    || (seg & 0xffc0) == 0xfe80 // link-local fe80::/10
            }
        };
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    !host.contains('.')
        || [
            ".localhost",
            ".local",
            ".lan",
            ".internal",
            ".home.arpa",
            ".test",
        ]
        .iter()
        .any(|s| host.ends_with(s))
}

/// Is this failure the https attempt's fault (so http might work)? DNS
/// failures and being offline are not — http would fail the same way.
fn https_failure(domain: &str, code: isize) -> Option<Reason> {
    match domain {
        "NSURLErrorDomain" => match code {
            -1206..=-1200 => Some(Reason::Certificate), // TLS, certificate
            -1022 => Some(Reason::Certificate),         // ATS: insecure TLS
            -1004 | -1001 | -1005 | -1011 | -1017 => Some(Reason::NoAnswer),
            _ => None,
        },
        "kCFErrorDomainCFNetwork" | "NSOSStatusErrorDomain" if (-9899..=-9800).contains(&code) => {
            Some(Reason::Certificate) // errSSL*
        }
        // WebKit's own "HTTPS upgrade redirect loop".
        "WebKitErrorDomain" if code == 304 => Some(Reason::Downgrade),
        _ => None,
    }
}

// ---- app glue -----------------------------------------------------------------

/// Follow the setting (startup and settings changes).
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The address bar (or the home search box, ⌘↵, Paste and Go…) opened `url`
/// from `input`. An `http://` address the user typed is their choice for the
/// tab it opens in ([`Source`]); a stored or pasted one is upgraded like any
/// link. A bare host that became https is watched like an upgrade.
pub fn note_address(input: &str, url: &Url, source: Source) {
    let enabled = ENABLED.load(Ordering::Relaxed);
    state().note_address(input, url, source, enabled, Instant::now());
}

/// Tab or pop-up `to` was opened from `from` (a link in a new tab, a
/// sign-in pop-up): it keeps `from`'s typed `http://` choices.
pub fn inherit(from: &str, to: &str) {
    state().inherit(from, to);
}

/// Tab or pop-up `label` closed.
pub fn forget(label: &str) {
    state().forget(label);
}

/// Self-tests: let `url`'s host load over http in every normal tab of the
/// built-in profile (as after "Continue").
#[cfg(debug_assertions)]
pub fn allow_host_of(url: &str) {
    if let Some(h) = Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
    {
        state().allow(Scope::Normal(None), &h.to_ascii_lowercase());
    }
}

/// Policy hook (main thread, inside WebKit's callout): `true` = cancel this
/// navigation (the follow-up load is scheduled here).
fn on_policy(app: &AppHandle, label: &str, nav: &NavCheck) -> bool {
    let decision = state().decide(label, nav, ENABLED.load(Ordering::Relaxed), Instant::now());
    match decision {
        Decision::Allow => false,
        Decision::Upgrade(https) => {
            crate::dbg_log!("https-first: {} → {https}", nav.url);
            let label = label.to_string();
            crate::tabs::defer_main(app, move |app| {
                if let Some(view) = app.get_webview(&label) {
                    crate::native_privacy::load_url_with_timeout(
                        &view,
                        &https,
                        UPGRADE_TIMEOUT_SECS,
                    );
                }
            });
            true
        }
        Decision::Interstitial(http, reason) => {
            crate::dbg_log!("https-first: {http} keeps going back to http — asking");
            show_interstitial(app, label, http, reason, nav.private);
            true
        }
    }
}

/// `webkit_probe` only: the decisions, without the app.
#[cfg(debug_assertions)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn decide_for_probe(label: &str, nav: &NavCheck) -> Decision {
    state().decide(label, nav, true, Instant::now())
}

/// `webkit_probe` only: see [`State::failed`].
#[cfg(debug_assertions)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn failed_for_probe(
    label: &str,
    failing: Option<&str>,
    domain: &str,
    code: isize,
) -> Option<(String, Reason)> {
    state().failed(label, failing, domain, code, Instant::now())
}

/// Failure hook (main thread): `true` = there is a question about it.
fn on_failed(
    app: &AppHandle,
    label: &str,
    failing: Option<&str>,
    domain: &str,
    code: isize,
    private: bool,
) -> bool {
    // An agent waiting for this tab hears that its load failed.
    crate::agent::on_nav_failed(label, failing, domain, code);
    let offer = state().failed(label, failing, domain, code, Instant::now());
    if let Some((http, reason)) = offer {
        crate::dbg_log!("https-first: https failed ({domain} {code}) — offering {http}");
        show_interstitial(app, label, http, reason, private);
        return true;
    }
    false
}

/// Show the interstitial in tab or pop-up `label` (pop-up windows' webviews
/// carry their window's label).
fn show_interstitial(app: &AppHandle, label: &str, http: String, reason: Reason, private: bool) {
    let label = label.to_string();
    crate::tabs::defer_main(app, move |app| {
        if let Some(view) = app.get_webview(&label) {
            let html = interstitial_html(&http, reason, private);
            crate::native_privacy::load_error_page(&view, OWN_PAGE, &html, &http);
        }
    });
}

/// Tab or pop-up `label` committed `url` (wry's page-load "started").
pub fn committed(label: &str, url: &str) {
    state().committed(label, url);
}

/// Wire the WebKit hooks (setup, before the first tab).
pub fn init(app: &AppHandle) {
    set_enabled(crate::store::lock(app).settings.https_first);
    let (a, b) = (app.clone(), app.clone());
    crate::native_privacy::set_https_hooks(crate::native_privacy::HttpsHooks {
        policy: Box::new(move |label, nav| on_policy(&a, label, nav)),
        failed: Box::new(move |label, failing, domain, code, private| {
            on_failed(&b, label, failing, domain, code, private)
        }),
    });
}

pub(crate) fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// The "continue over http?" page. Its Continue link is the http URL
/// itself — [`State::decide`] recognises the click. A page can time this one
/// to come up under a click meant for itself: Continue takes one only after a
/// moment without.
pub fn interstitial_html(http: &str, reason: Reason, private: bool) -> String {
    let host = escape(&host_of(http));
    let url = escape(http);
    let why = match reason {
        Reason::Certificate => "its secure connection failed (the certificate isn't valid)",
        Reason::NoAnswer => "nothing answered over HTTPS",
        Reason::Downgrade => "the site sent Foxlite back to the insecure address",
    };
    let until = if private {
        "in this private tab until you close it"
    } else {
        "until you quit (private tabs ask again)"
    };
    format!(
        r#"<!doctype html><html data-foxlite-interstitial="https"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>{host} — not secure</title><style>
:root{{color-scheme:light dark;--bg:#efeef3;--card:#fff;--text:#1b1921;--dim:#625e6c;--accent:#b5520f;--on-accent:#fff;--danger:#c9352c;font:15px/1.55 -apple-system,BlinkMacSystemFont,sans-serif}}
@media (prefers-color-scheme:dark){{:root{{--bg:#151418;--card:#222127;--text:#f1eff6;--dim:#a7a2b4;--accent:#f28c45;--on-accent:#1e1007;--danger:#ff8f86}}}}
body{{margin:0;min-height:100vh;display:grid;place-items:center;background:var(--bg);color:var(--text);-webkit-font-smoothing:antialiased}}
main{{box-sizing:border-box;max-width:540px;margin:24px;padding:32px 32px 28px;border-radius:22px;background:var(--card);box-shadow:0 0 0 .5px rgba(127,127,127,.3),0 24px 60px -24px rgba(0,0,0,.4)}}
h1{{font-size:22px;font-weight:650;letter-spacing:-.02em;line-height:1.25;margin:0 0 12px}}
h1::before{{content:"Not secure";display:table;margin:0 0 14px;padding:2px 10px;border-radius:999px;background:color-mix(in srgb,var(--danger) 14%,transparent);color:var(--danger);font-size:12px;font-weight:600;letter-spacing:0}}
p{{margin:0 0 12px;color:var(--dim)}}
.row{{display:flex;gap:8px;flex-wrap:wrap;margin-top:24px}}
a,button{{display:inline-flex;align-items:center;height:36px;box-sizing:border-box;font:inherit;font-size:14px;font-weight:500;padding:0 16px;border-radius:999px;border:0;box-shadow:inset 0 0 0 .5px rgba(127,127,127,.5);background:transparent;color:var(--danger);text-decoration:none;cursor:default;transition:background-color .1s cubic-bezier(.23,1,.32,1)}}
a:hover{{background:color-mix(in srgb,var(--danger) 10%,transparent)}}
button{{background:var(--accent);box-shadow:none;color:var(--on-accent)}}
button:hover{{filter:brightness(1.08)}}
:focus-visible{{outline:2px solid var(--accent);outline-offset:2px}}
small{{display:block;margin-top:20px;color:var(--dim);font-size:12.5px}}
</style></head><body><main>
<h1>{host} doesn't offer a secure connection</h1>
<p>Foxlite tried this site over HTTPS first, but {why}.</p>
<p>If you continue, the page and anything you type on it travel unencrypted — others on the network can read or change them.</p>
<div class="row"><button id="back" onclick="history.back()">Go back</button><a id="continue" href="{url}">Continue to {host} (not secure)</a></div>
<script>if(history.length<2)document.getElementById('back').hidden=true;
(()=>{{const c=document.getElementById('continue');let t;const wait=()=>{{c.style.pointerEvents='none';clearTimeout(t);t=setTimeout(()=>c.style.pointerEvents='',700)}};wait();for(const e of ['mousedown','visibilitychange'])document.addEventListener(e,ev=>{{if(ev.target!==c)wait()}},true)}})()</script>
<small>Foxlite remembers this choice for {host} {until}. HTTPS-first can be turned off in Settings ▸ Privacy &amp; security.</small>
</main></body></html>"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nav(url: &str, kind: NavKind) -> NavCheck {
        NavCheck {
            url: url.into(),
            kind,
            get: true,
            redirect: Some(false),
            ..Default::default()
        }
    }

    /// The interstitial's Continue.
    fn pressed(nav: NavCheck) -> NavCheck {
        NavCheck {
            user: Some(true),
            from_interstitial: true,
            ..nav
        }
    }

    /// A navigation a page's script asked for (`location = …`), from a
    /// frame of `source`.
    fn scripted(url: &str, source: &str) -> NavCheck {
        NavCheck {
            user: Some(false),
            source: Some(source.into()),
            ..nav(url, NavKind::Other)
        }
    }

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn ex(url: &str) -> bool {
        is_exempt(&Url::parse(url).unwrap())
    }

    #[test]
    fn exemptions() {
        for u in [
            "http://localhost/",
            "http://app.localhost/",
            "http://127.0.0.1/",
            "http://10.0.0.8/",
            "http://172.16.4.1/",
            "http://192.168.1.1/admin",
            "http://169.254.10.10/",
            "http://[::1]/",
            "http://[fe80::1]/",
            "http://[fd12::1]/",
            "http://router/",
            "http://nas.local/",
            "http://box.lan/",
            "http://svc.internal/",
            "http://printer.home.arpa/",
            "http://example.com:8080/",
        ] {
            assert!(ex(u), "{u} should be exempt");
        }
        for u in [
            "http://example.com/",
            "http://8.8.8.8/",
            "http://a.b.example.org/x",
        ] {
            assert!(!ex(u), "{u} should be upgraded");
        }
    }

    #[test]
    fn upgrades_and_allows() {
        let mut s = State::new();
        let t = Instant::now();
        assert_eq!(
            s.decide(
                "tab-1",
                &nav("http://example.com/a?b=1#c", NavKind::Link),
                true,
                t
            ),
            Decision::Upgrade("https://example.com/a?b=1#c".into())
        );
        // Already https, disabled, POST, exempt: untouched.
        assert_eq!(
            s.decide(
                "tab-1",
                &nav("https://example.com/", NavKind::Link),
                true,
                t
            ),
            Decision::Allow
        );
        assert_eq!(
            s.decide(
                "tab-2",
                &nav("http://example.org/", NavKind::Link),
                false,
                t
            ),
            Decision::Allow
        );
        let mut post = nav("http://example.org/form", NavKind::Form);
        post.get = false;
        assert_eq!(s.decide("tab-2", &post, true, t), Decision::Allow);
        assert_eq!(
            s.decide(
                "tab-2",
                &nav("http://localhost:3000/", NavKind::Other),
                true,
                t
            ),
            Decision::Allow
        );
        // A site the user chose http for stays http.
        s.allow(Scope::Normal(None), "example.net");
        assert_eq!(
            s.decide(
                "tab-2",
                &nav("http://example.net/x", NavKind::Other),
                true,
                t
            ),
            Decision::Allow
        );
    }

    #[test]
    fn redirect_back_to_http_asks() {
        let mut s = State::new();
        let t = Instant::now();
        assert!(matches!(
            s.decide(
                "tab-1",
                &nav("http://http.example/", NavKind::Link),
                true,
                t
            ),
            Decision::Upgrade(_)
        ));
        let mut back = nav("http://http.example/", NavKind::Other);
        back.redirect = Some(true);
        assert_eq!(
            s.decide("tab-1", &back, true, t),
            Decision::Interstitial("http://http.example/".into(), Reason::Downgrade)
        );
        // "Continue" (a link click to the offered URL) → allowed for the
        // session, also in other tabs.
        assert_eq!(
            s.decide(
                "tab-1",
                &pressed(nav("http://http.example/", NavKind::Link)),
                true,
                t
            ),
            Decision::Allow
        );
        assert_eq!(
            s.decide(
                "tab-9",
                &nav("http://http.example/other", NavKind::Link),
                true,
                t
            ),
            Decision::Allow
        );
    }

    #[test]
    fn script_loops_are_caught() {
        let mut s = State::new();
        let t = Instant::now();
        // The site's own https page keeps sending the tab back to http.
        s.committed("tab-1", "https://loop.example/");
        for _ in 0..LOOP_LIMIT {
            assert!(matches!(
                s.decide(
                    "tab-1",
                    &scripted("http://loop.example/", "loop.example"),
                    true,
                    t
                ),
                Decision::Upgrade(_)
            ));
            s.committed("tab-1", "https://loop.example/");
        }
        assert!(matches!(
            s.decide(
                "tab-1",
                &scripted("http://loop.example/", "loop.example"),
                true,
                t
            ),
            Decision::Interstitial(..)
        ));
        // `www.` and the bare host bouncing between each other: one site.
        s.committed("tab-2", "https://www.pingpong.example/");
        for _ in 0..LOOP_LIMIT {
            let n = scripted("http://pingpong.example/", "www.pingpong.example");
            assert!(matches!(
                s.decide("tab-2", &n, true, t),
                Decision::Upgrade(_)
            ));
            s.committed("tab-2", "https://www.pingpong.example/");
        }
        let n = scripted("http://pingpong.example/", "www.pingpong.example");
        assert!(matches!(
            s.decide("tab-2", &n, true, t),
            Decision::Interstitial(..)
        ));
    }

    #[test]
    fn another_page_cannot_blame_a_site() {
        let mut s = State::new();
        let t = Instant::now();
        // evil.example sets `location = 'http://bank.example/'` over and over
        // before the upgraded page commits: every time it's simply upgraded.
        s.committed("tab-1", "https://evil.example/");
        for _ in 0..LOOP_LIMIT * 3 {
            assert_eq!(
                s.decide(
                    "tab-1",
                    &scripted("http://bank.example/", "evil.example"),
                    true,
                    t
                ),
                Decision::Upgrade("https://bank.example/".into())
            );
        }
        // Also when WebKit doesn't say whether it was a redirect.
        let mut unknown = scripted("http://bank.example/", "evil.example");
        unknown.redirect = None;
        assert!(matches!(
            s.decide("tab-1", &unknown, true, t),
            Decision::Upgrade(_)
        ));
        // With the bank's page on screen, another window's script (an
        // opener) navigating the tab still doesn't count.
        s.committed("tab-1", "https://bank.example/");
        for _ in 0..LOOP_LIMIT * 3 {
            let n = scripted("http://bank.example/", "evil.example");
            assert!(matches!(
                s.decide("tab-1", &n, true, t),
                Decision::Upgrade(_)
            ));
        }
        // Nor a sibling host on a shared suffix.
        s.committed("tab-3", "https://victim.github.io/");
        for _ in 0..LOOP_LIMIT * 3 {
            let n = scripted("http://victim.github.io/", "attacker.github.io");
            assert!(matches!(
                s.decide("tab-3", &n, true, t),
                Decision::Upgrade(_)
            ));
        }
        assert!(s.shown.is_empty());
        assert!(same_site("www.example.com", "example.com"));
        assert!(!same_site("a.github.io", "b.github.io"));
        assert!(!same_site("", "example.com"));
    }

    #[test]
    fn only_typed_http_is_a_choice_and_only_in_its_tab() {
        let mut s = State::new();
        let t = Instant::now();
        // A bookmark, history or suggestion row, a dropped link, Paste and
        // Go: an `http://` address is upgraded like any link.
        s.note_address(
            "http://bank.example/",
            &url("http://bank.example/"),
            Source::Other,
            true,
            t,
        );
        assert!(matches!(
            s.decide(
                "tab-1",
                &nav("http://bank.example/", NavKind::Other),
                true,
                t
            ),
            Decision::Upgrade(_)
        ));
        // Typed in tab 2: loads as typed there, links on the site too…
        s.note_address(
            " HTTP://plain.example/x",
            &url("http://plain.example/x"),
            Source::Typed("tab-2"),
            true,
            t,
        );
        assert_eq!(
            s.decide(
                "tab-2",
                &nav("http://plain.example/x", NavKind::Other),
                true,
                t
            ),
            Decision::Allow
        );
        assert_eq!(
            s.decide(
                "tab-2",
                &nav("http://plain.example/y", NavKind::Link),
                true,
                t
            ),
            Decision::Allow
        );
        // …but in no other tab, normal or private.
        assert!(matches!(
            s.decide(
                "tab-3",
                &nav("http://plain.example/x", NavKind::Link),
                true,
                t
            ),
            Decision::Upgrade(_)
        ));
        let private = NavCheck {
            private: true,
            ..nav("http://plain.example/x", NavKind::Link)
        };
        assert!(matches!(
            s.decide("tab-4", &private, true, t),
            Decision::Upgrade(_)
        ));
        // A tab or pop-up opened from tab 2 keeps it; tab 2 closing
        // forgets it (and its own record).
        s.inherit("tab-2", "popup-0");
        assert_eq!(
            s.decide(
                "popup-0",
                &nav("http://plain.example/login", NavKind::Other),
                true,
                t
            ),
            Decision::Allow
        );
        s.forget("tab-2");
        assert!(matches!(
            s.decide(
                "tab-2",
                &nav("http://plain.example/x", NavKind::Link),
                true,
                t
            ),
            Decision::Upgrade(_)
        ));
        assert_eq!(
            s.decide(
                "popup-0",
                &nav("http://plain.example/z", NavKind::Link),
                true,
                t
            ),
            Decision::Allow
        );
        // A typed `https://` or a search is no http choice at all.
        s.note_address(
            "https://secure.example/",
            &url("https://secure.example/"),
            Source::Typed("tab-5"),
            true,
            t,
        );
        assert!(s.allowed.iter().all(|(_, h)| h != "secure.example"));
    }

    #[test]
    fn typed_for_a_new_tab_goes_to_that_tab() {
        let mut s = State::new();
        let t = Instant::now();
        s.note_address(
            "http://plain.example",
            &url("http://plain.example/"),
            Source::TypedNewTab,
            true,
            t,
        );
        // The first tab asking for exactly that address is the new tab.
        assert_eq!(
            s.decide(
                "tab-7",
                &nav("http://plain.example/", NavKind::Other),
                true,
                t
            ),
            Decision::Allow
        );
        assert_eq!(
            s.decide(
                "tab-7",
                &nav("http://plain.example/next", NavKind::Link),
                true,
                t
            ),
            Decision::Allow
        );
        // Only that one.
        assert!(matches!(
            s.decide(
                "tab-8",
                &nav("http://plain.example/", NavKind::Other),
                true,
                t
            ),
            Decision::Upgrade(_)
        ));
        // And not long after.
        s.note_address(
            "http://late.example/",
            &url("http://late.example/"),
            Source::TypedNewTab,
            true,
            t,
        );
        let later = t + PENDING_TTL + Duration::from_secs(1);
        assert!(matches!(
            s.decide(
                "tab-9",
                &nav("http://late.example/", NavKind::Other),
                true,
                later
            ),
            Decision::Upgrade(_)
        ));
    }

    #[test]
    fn continue_stays_on_its_side_of_private_browsing() {
        let mut s = State::new();
        let t = Instant::now();
        let private = |u: &str| NavCheck {
            private: true,
            ..nav(u, NavKind::Link)
        };
        // A private tab's https attempt fails; "Continue".
        assert!(matches!(
            s.decide("tab-5", &private("http://old.example/"), true, t),
            Decision::Upgrade(_)
        ));
        assert!(s
            .failed(
                "tab-5",
                Some("https://old.example/"),
                "NSURLErrorDomain",
                -1202,
                t
            )
            .is_some());
        assert_eq!(
            s.decide("tab-5", &pressed(private("http://old.example/")), true, t),
            Decision::Allow
        );
        assert_eq!(
            s.decide("tab-5", &private("http://old.example/a"), true, t),
            Decision::Allow
        );
        // Not another private tab, not a normal one.
        assert!(matches!(
            s.decide("tab-6", &private("http://old.example/a"), true, t),
            Decision::Upgrade(_)
        ));
        assert!(matches!(
            s.decide(
                "tab-1",
                &nav("http://old.example/a", NavKind::Link),
                true,
                t
            ),
            Decision::Upgrade(_)
        ));
        // "Continue" in a normal tab: every normal tab, no private one.
        s.allow(Scope::Normal(None), "plain.example");
        assert_eq!(
            s.decide(
                "tab-2",
                &nav("http://plain.example/", NavKind::Link),
                true,
                t
            ),
            Decision::Allow
        );
        assert!(matches!(
            s.decide("tab-6", &private("http://plain.example/"), true, t),
            Decision::Upgrade(_)
        ));
    }

    #[test]
    fn continue_belongs_to_one_profile() {
        const WORK: Option<StoreId> = Some([1; 16]);
        const HOME: Option<StoreId> = Some([2; 16]);
        let t = Instant::now();
        let of = |store, u: &str| NavCheck {
            store,
            ..nav(u, NavKind::Link)
        };
        for (own, others) in [(WORK, [HOME, None]), (None, [WORK, HOME])] {
            let mut s = State::new();
            s.decide("tab-1", &of(own, "http://old.example/"), true, t);
            let error = ("NSURLErrorDomain", -1004);
            assert!(s
                .failed("tab-1", Some("https://old.example/"), error.0, error.1, t)
                .is_some());
            let go = pressed(of(own, "http://old.example/"));
            assert_eq!(s.decide("tab-1", &go, true, t), Decision::Allow);
            // The profile's other tabs and pop-ups; the tab itself once it
            // slept and woke up; tabs opened after it closed.
            s.forget("tab-1");
            for label in ["tab-1", "tab-2", "popup-0"] {
                assert_eq!(
                    s.decide(label, &of(own, "http://old.example/a"), true, t),
                    Decision::Allow,
                    "{label}"
                );
            }
            // Not another profile's, nor a private tab.
            for store in others {
                assert!(matches!(
                    s.decide("tab-3", &of(store, "http://old.example/a"), true, t),
                    Decision::Upgrade(_)
                ));
            }
            let private = NavCheck {
                private: true,
                ..nav("http://old.example/a", NavKind::Link)
            };
            assert!(matches!(
                s.decide("tab-4", &private, true, t),
                Decision::Upgrade(_)
            ));
        }
    }

    #[test]
    fn an_agents_continue_is_its_own() {
        let mut s = State::new();
        let t = Instant::now();
        let link = nav("http://old.example/", NavKind::Link);
        s.decide("agent-1", &link, true, t);
        let error = ("NSURLErrorDomain", -1004);
        assert!(s
            .failed("agent-1", Some("https://old.example/"), error.0, error.1, t)
            .is_some());
        let go = pressed(link.clone());
        assert_eq!(s.decide("agent-1", &go, true, t), Decision::Allow);
        assert_eq!(s.decide("agent-1", &link, true, t), Decision::Allow);
        assert!(matches!(
            s.decide("tab-1", &link, true, t),
            Decision::Upgrade(_)
        ));
    }

    #[test]
    fn a_script_cannot_press_continue() {
        let mut s = State::new();
        let t = Instant::now();
        s.decide("tab-1", &nav("http://old.example/", NavKind::Link), true, t);
        assert!(s
            .failed(
                "tab-1",
                Some("https://old.example/"),
                "NSURLErrorDomain",
                -1004,
                t
            )
            .is_some());
        // Nor another page's link, with a click of the owner's behind it:
        // the opener's of this pop-up, the one that was here before.
        for (user, own) in [(false, true), (true, false)] {
            s.shown = vec![("tab-1".into(), "http://old.example/".into())];
            let click = NavCheck {
                user: Some(user),
                from_interstitial: own,
                ..nav("http://old.example/", NavKind::Link)
            };
            assert!(matches!(
                s.decide("tab-1", &click, true, t),
                Decision::Upgrade(_)
            ));
            assert!(s.allowed.is_empty());
        }
    }

    #[test]
    fn user_clicks_never_count_as_a_loop() {
        let mut s = State::new();
        let t = Instant::now();
        for i in 0..LOOP_LIMIT * 3 {
            let mut click = nav(&format!("http://old.example/page{i}"), NavKind::Link);
            click.user = Some(true);
            assert!(matches!(
                s.decide("tab-1", &click, true, t),
                Decision::Upgrade(_)
            ));
            s.committed("tab-1", &format!("https://old.example/page{i}"));
        }
        // A script-driven navigation (`location = …`) is counted…
        let mut scripted = nav("http://old.example/x", NavKind::Other);
        scripted.user = Some(false);
        assert!(matches!(
            s.decide("tab-1", &scripted, true, t),
            Decision::Upgrade(_)
        ));
    }

    #[test]
    fn failures_offer_http_only_for_https_reasons() {
        let mut s = State::new();
        let t = Instant::now();
        s.decide(
            "tab-1",
            &nav("http://bad.example/p", NavKind::Link),
            true,
            t,
        );
        // DNS failure: no offer (http would fail too); the upgrade is over.
        assert_eq!(
            s.failed(
                "tab-1",
                Some("https://bad.example/p"),
                "NSURLErrorDomain",
                -1003,
                t
            ),
            None
        );
        s.decide(
            "tab-1",
            &nav("http://bad.example/p", NavKind::Link),
            true,
            t,
        );
        // A failure in another tab is not this upgrade's.
        assert_eq!(
            s.failed(
                "tab-2",
                Some("https://bad.example/p"),
                "NSURLErrorDomain",
                -1202,
                t
            ),
            None
        );
        assert_eq!(
            s.failed(
                "tab-1",
                Some("https://bad.example/p"),
                "NSURLErrorDomain",
                -1202,
                t
            ),
            Some(("http://bad.example/p".into(), Reason::Certificate))
        );
        // Reload on the interstitial retries https.
        assert!(matches!(
            s.decide(
                "tab-1",
                &nav("http://bad.example/p", NavKind::Reload),
                true,
                t
            ),
            Decision::Upgrade(_)
        ));
        // A committed upgrade is not "pending" any more.
        s.committed("tab-1", "https://bad.example/p");
        assert_eq!(s.failed("tab-1", None, "NSURLErrorDomain", -1001, t), None);
    }

    #[test]
    fn typed_bare_hosts_are_watched_by_url() {
        let mut s = State::new();
        let t = Instant::now();
        // A bare host (whoever supplied it) became https: watched.
        s.note_address(
            "nossl.example",
            &url("https://nossl.example/"),
            Source::Other,
            true,
            t,
        );
        assert_eq!(
            s.failed(
                "tab-4",
                Some("https://nossl.example/"),
                "NSURLErrorDomain",
                -1004,
                t
            ),
            Some(("http://nossl.example/".into(), Reason::NoAnswer))
        );
        assert_eq!(
            s.shown,
            vec![("tab-4".to_string(), "http://nossl.example/".to_string())]
        );
    }

    #[test]
    fn failure_codes() {
        assert_eq!(
            https_failure("NSURLErrorDomain", -1200),
            Some(Reason::Certificate)
        );
        assert_eq!(
            https_failure("NSURLErrorDomain", -1202),
            Some(Reason::Certificate)
        );
        assert_eq!(
            https_failure("NSURLErrorDomain", -1004),
            Some(Reason::NoAnswer)
        );
        assert_eq!(
            https_failure("NSURLErrorDomain", -1001),
            Some(Reason::NoAnswer)
        );
        assert_eq!(
            https_failure("WebKitErrorDomain", 304),
            Some(Reason::Downgrade)
        );
        assert_eq!(https_failure("NSURLErrorDomain", -999), None); // cancelled
        assert_eq!(https_failure("NSURLErrorDomain", -1003), None); // DNS
        assert_eq!(https_failure("NSURLErrorDomain", -1009), None); // offline
        assert_eq!(https_failure("WebKitErrorDomain", 102), None);
    }

    #[test]
    fn interstitial_escapes_the_url() {
        let html = interstitial_html(
            "http://x.example/\"><script>alert(1)</script>",
            Reason::NoAnswer,
            false,
        );
        assert!(!html.contains("<script>alert"));
        assert!(html.contains("data-foxlite-interstitial=\"https\""));
        assert!(html.contains("id=\"continue\""));
        assert!(html.contains("until you quit"));
        let private = interstitial_html("http://x.example/", Reason::NoAnswer, true);
        assert!(private.contains("in this private tab until you close it"));
    }
}
