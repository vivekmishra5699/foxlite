//! The rules of agent control, as pure functions (unit-tested here; the
//! app applies them under the state lock in `agent::exec`):
//!
//!   - which URLs an agent may load (`check_url`, `may_load`);
//!   - which tab a client may read or act on (`decide`);
//!   - how long text is paged (`page`);
//!   - argument limits.

use std::net::{IpAddr, Ipv4Addr};

use serde::Deserialize;
use serde_json::Value;
use url::Url;

/// Longest URL an agent may pass.
pub const MAX_URL: usize = 8192;
/// Default and largest `read` chunk (characters).
pub const READ_DEFAULT_CHARS: usize = 20_000;
pub const READ_MAX_CHARS: usize = 100_000;
/// Largest text a tool returns in one answer (characters) — anything
/// longer is cut with a note (page through it instead).
pub const MAX_RESULT_CHARS: usize = 200_000;
/// Largest screenshot (PNG bytes, before base64) — under the 5 MB most
/// model APIs take per image.
pub const MAX_IMAGE_BYTES: usize = 4_500_000;
/// Tallest picture (pixels) — model APIs refuse images past 8000 px.
pub const MAX_IMAGE_PIXELS: f64 = 8000.0;
/// Full-page screenshots stop at this height (CSS px).
pub const MAX_FULL_PAGE_HEIGHT: f64 = 16_384.0;
/// Largest file made of a page: base64, it still fits in one answer
/// (`wire::MAX_RESPONSE_LINE`).
pub const MAX_FILE_BYTES: usize = 15_000_000;

/// The same for what `foxlite headless <url>` writes to a file: no model
/// looks at that.
pub fn max_image_bytes() -> usize {
    if crate::headless::for_a_page() {
        MAX_FILE_BYTES
    } else {
        MAX_IMAGE_BYTES
    }
}

pub fn max_image_pixels() -> f64 {
    if crate::headless::for_a_page() {
        MAX_FULL_PAGE_HEIGHT
    } else {
        MAX_IMAGE_PIXELS
    }
}

/// How a page is printed (`pdf`).
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Print {
    /// The sheet, upright (inches).
    pub width: f64,
    pub height: f64,
    pub landscape: bool,
    /// Colours and pictures behind the text, too.
    pub background: bool,
}

impl Print {
    pub fn on(paper: &str, landscape: bool, background: bool) -> Result<Print, String> {
        let (width, height) = match paper.to_ascii_lowercase().as_str() {
            "a3" => (11.69, 16.54),
            "a4" => (8.27, 11.69),
            "a5" => (5.83, 8.27),
            "letter" => (8.5, 11.0),
            "legal" => (8.5, 14.0),
            _ => return Err("paper must be a3, a4, a5, letter or legal".into()),
        };
        Ok(Print {
            width,
            height,
            landscape,
            background,
        })
    }
}
/// How long a JavaScript dialog in an agent tab waits for an answer.
pub const DIALOG_TIMEOUT_SECS: u64 = 60;
/// Calls one connection may have running at once.
pub const MAX_CALLS_PER_CONNECTION: usize = 8;
/// Connections the app accepts at once.
pub const MAX_CONNECTIONS: usize = 16;
/// Agent tabs across all clients.
pub const MAX_TABS_TOTAL: usize = 40;
/// Connections waiting for their hello or the owner's answer, at once.
pub const MAX_PENDING_CONNECTIONS: usize = 4;
/// Largest `data` a tool returns (bytes of JSON) — past it, a note instead.
pub const MAX_DATA_BYTES: usize = 4 << 20;
/// Largest JSON result taken from WebKit (bytes of strings) and nodes.
pub const MAX_SCRIPT_RESULT_BYTES: usize = 16 << 20;
pub const MAX_SCRIPT_RESULT_NODES: usize = 200_000;
/// Page-derived detail in an error message (characters).
pub const MAX_ERROR_DETAIL: usize = 1000;
/// Capture messages (console, fetch/XHR, resource timing) one agent tab may
/// send: a burst of this many, refilled at `CAPTURE_PER_SEC` — past it they
/// are dropped (counted) before any parsing.
pub const CAPTURE_BURST: f64 = 600.0;
pub const CAPTURE_PER_SEC: f64 = 200.0;

/// A tab argument: a tab id, the client's current tab (omitted), the tab
/// the owner is looking at (`"active"`), or every tab of the client
/// (`"all"`, for `close`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TabArg {
    #[default]
    Current,
    Id(usize),
    Active,
    All,
}

impl<'de> Deserialize<'de> for TabArg {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            N(u64),
            S(String),
        }
        Ok(match Raw::deserialize(d)? {
            Raw::N(n) => TabArg::Id(n as usize),
            Raw::S(s) => match s.as_str() {
                "active" => TabArg::Active,
                "all" => TabArg::All,
                "" | "current" => TabArg::Current,
                s => match s.trim_start_matches('t').parse::<usize>() {
                    Ok(n) => TabArg::Id(n),
                    Err(_) => {
                        return Err(serde::de::Error::custom(format!(
                            "tab must be a tab id, \"active\" or \"all\" — not {s:?}"
                        )))
                    }
                },
            },
        })
    }
}

/// Parse and vet a URL an agent asked to load: absolute http(s) only, a
/// host, no `user:password@`, not absurdly long.
pub fn check_url(raw: &str) -> Result<Url, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("url is empty".into());
    }
    if raw.len() > MAX_URL {
        return Err(format!("url is longer than {MAX_URL} characters"));
    }
    if raw.contains(char::is_whitespace) {
        return Err("not a URL (it contains spaces)".into());
    }
    let url = if raw.contains("://") {
        Url::parse(raw).map_err(|e| format!("not a URL: {e}"))?
    } else {
        // A bare host ("example.com", "localhost:3000/x") is meant as one.
        // (`javascript:…`, `data:…` and the like don't survive this: they
        // aren't valid hosts.)
        let rest = raw.trim_start_matches("//");
        let scheme = if is_local_host_str(rest.split(['/', '?', '#']).next().unwrap_or(rest)) {
            "http"
        } else {
            "https"
        };
        Url::parse(&format!("{scheme}://{rest}")).map_err(|e| format!("not a URL: {e}"))?
    };
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!(
            "only http and https URLs can be opened (not {}:)",
            url.scheme()
        ));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("the URL has no host".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URLs with a user name or password in them are not allowed".into());
    }
    Ok(url)
}

/// `host[:port]` text (no scheme) that names this machine or the local
/// network.
fn is_local_host_str(authority: &str) -> bool {
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or(rest)
    } else {
        authority.rsplit_once(':').map_or(authority, |(h, p)| {
            if p.chars().all(|c| c.is_ascii_digit()) {
                h
            } else {
                authority
            }
        })
    };
    is_private_host(host)
}

/// Is `host` (from a URL) this machine or the local network: localhost,
/// loopback / private / link-local / unique-local addresses, local names
/// (`*.local`, `*.lan`, `*.internal`, `*.home.arpa`, `*.localhost`) and
/// single-label names (`router`)? A public name that *resolves* to a
/// private address is not caught here (that needs DNS).
pub fn is_private_host(host: &str) -> bool {
    let h = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if h.is_empty() {
        return false;
    }
    if let Ok(ip) = h.parse::<IpAddr>() {
        return is_private_ip(ip);
    }
    if h == "localhost" || !h.contains('.') {
        return true;
    }
    [
        ".localhost",
        ".local",
        ".lan",
        ".internal",
        ".home.arpa",
        ".intranet",
        ".corp",
    ]
    .iter()
    .any(|s| h.ends_with(s))
}

fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_private_v4(v4);
            }
            let s = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || (s[0] & 0xfe00) == 0xfc00 // unique local fc00::/7
                || (s[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
        }
    }
}

fn is_private_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || (o[0] == 100 && (o[1] & 0xc0) == 64) // 100.64/10 (CGNAT)
}

/// May a tab load `url`? Loopback and private-network addresses only in a
/// tab with a session of its own (never with the owner's cookies — a page
/// can't use an agent to reach the owner's router or dev servers signed
/// in as them).
pub fn may_load(url: &Url, own_store: bool) -> Result<(), String> {
    let private = url.host_str().is_some_and(is_private_host);
    if private && !own_store {
        return Err(format!(
            "{} is on this computer or the local network: agent tabs that use your \
             signed-in session can't open such addresses (turn \"Use my signed-in \
             session\" off in Settings ▸ Agents & automation)",
            url.host_str().unwrap_or_default()
        ));
    }
    Ok(())
}

/// Does this request of a page (a picture, a script, a socket) go to this
/// computer or the local network? On a Mac [`local_network_rules`] ask the
/// same of WebKit.
#[cfg(any(windows, test))]
pub fn is_local_request(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https" | "ws" | "wss")
            && u.host_str().is_none_or(is_private_host)
    })
}

/// What a tool wants to do with a tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Look: read, links, find, snapshot, screenshot, page_info.
    Read,
    /// Change: navigate, click, type, evaluate, viewport…
    Act,
}

/// What the decision needs to know about a tab.
#[derive(Clone, Debug, Default)]
pub struct TabFacts {
    /// The agent client that opened it (its key), if an agent did.
    pub agent: Option<String>,
    pub private: bool,
    /// One of Foxlite's own pages (home, settings, history, source).
    pub internal: bool,
    pub url: String,
    /// The tab the owner is looking at: the focused window's front tab.
    pub owner_front: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Say "no such tab" (it isn't this client's to know about).
    NotFound,
    Denied(String),
}

/// May `client` do `access` on this tab? Its own tabs: anything — while
/// they show a web page (or the blank page they start on); never if one
/// shows one of Foxlite's pages or another scheme (it can't, see
/// [`agent_navigation`] — this is the second line). The tab the owner is
/// looking at: reading only, only when `read_active` is on, and never a
/// private tab, an internal page or a non-web page. Anything else doesn't
/// exist as far as the client is concerned.
pub fn decide(client: &str, tab: &TabFacts, access: Access, read_active: bool) -> Decision {
    if let Some(owner) = &tab.agent {
        if owner != client {
            return Decision::NotFound;
        }
        if tab.internal || !own_tab_url_ok(&tab.url) {
            return Decision::Denied(
                "this tab isn't showing a web page agents may use — navigate it to an http(s) \
                 address or close it"
                    .into(),
            );
        }
        return Decision::Allow;
    }
    if !tab.owner_front {
        return Decision::NotFound;
    }
    if !read_active {
        return Decision::Denied(
            "reading the owner's tab is off (Settings ▸ Agents & automation ▸ \
             \"Let agents read the tab I'm looking at\")"
                .into(),
        );
    }
    if tab.private {
        return Decision::Denied("the owner's tab is private".into());
    }
    let web = tab.url.starts_with("http://") || tab.url.starts_with("https://");
    if tab.internal || !web {
        return Decision::Denied("the owner's tab isn't a web page".into());
    }
    match access {
        Access::Read => Decision::Allow,
        Access::Act => Decision::Denied(
            "the owner's tab can be read but not changed — open your own tab with open".into(),
        ),
    }
}

/// A chunk of `text`: up to `max` characters from character `offset`,
/// ending at a line break or space when one is near. Returns (chunk, the
/// offset of the next chunk if there is more, total characters). Works on
/// the string in place (no copy of the whole text).
pub fn page(text: &str, offset: usize, max: usize) -> (String, Option<usize>, usize) {
    let total = text.chars().count();
    if offset >= total {
        return (String::new(), None, total);
    }
    let start = text
        .char_indices()
        .nth(offset)
        .map_or(text.len(), |(i, _)| i);
    let rest = &text[start..];
    if total - offset <= max {
        return (rest.to_string(), None, total);
    }
    // Byte offsets of the chunk's first `max` + 1 characters.
    let at: Vec<usize> = rest.char_indices().take(max + 1).map(|(i, _)| i).collect();
    let ch = |i: usize| rest[at[i]..].chars().next();
    // Prefer to end at a paragraph, then a line, then a space, in the last
    // fifth of the chunk.
    let floor = max - max / 5;
    let cut = [&['\n', '\n'][..], &['\n'][..], &[' '][..]]
        .iter()
        .find_map(|pat| {
            (floor..max).rev().find(|&i| {
                pat.iter()
                    .enumerate()
                    .all(|(k, c)| i >= k && ch(i - k) == Some(*c))
            })
        })
        .map(|i| i + 1)
        .unwrap_or(max);
    (rest[..at[cut]].to_string(), Some(offset + cut), total)
}

/// Cut `s` to at most `max` characters (with a note), on a char boundary.
pub fn cap(s: String, max: usize) -> String {
    if s.chars().count() <= max {
        return s;
    }
    let mut out: String = s.chars().take(max).collect();
    out.push_str("\n… (cut: answer too long)");
    out
}

/// A timeout argument in ms: `default` when absent, never above `max`.
pub fn timeout_ms(v: Option<u64>, default: u64, max: u64) -> std::time::Duration {
    std::time::Duration::from_millis(v.unwrap_or(default).min(max))
}

/// A CSS selector or similar caller text: not empty, not huge, no NULs.
pub fn check_text(name: &str, s: &str, max: usize) -> Result<(), String> {
    if s.is_empty() {
        return Err(format!("{name} is empty"));
    }
    if s.chars().count() > max {
        return Err(format!("{name} is longer than {max} characters"));
    }
    if s.contains('\0') {
        return Err(format!("{name} contains a NUL character"));
    }
    Ok(())
}

/// A snapshot ref: `e` + digits.
pub fn check_ref(r: &str) -> Result<(), String> {
    let ok = r.len() <= 16
        && r.strip_prefix('e')
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "ref must look like \"e12\" (from snapshot), not {r:?}"
        ))
    }
}

/// Whether a key name `press` understands ("Enter", "Shift+Tab", "a").
pub fn check_key(key: &str) -> Result<(), String> {
    const NAMED: &[&str] = &[
        "Enter",
        "Tab",
        "Escape",
        "Backspace",
        "Delete",
        "Space",
        "ArrowUp",
        "ArrowDown",
        "ArrowLeft",
        "ArrowRight",
        "Home",
        "End",
        "PageUp",
        "PageDown",
        "F1",
        "F2",
        "F3",
        "F4",
        "F5",
        "F6",
        "F7",
        "F8",
        "F9",
        "F10",
        "F11",
        "F12",
    ];
    const MODS: &[&str] = &["Shift", "Control", "Alt", "Meta"];
    let parts: Vec<&str> = key.split('+').collect();
    let Some((last, mods)) = parts.split_last() else {
        return Err("key is empty".into());
    };
    if let Some(bad) = mods.iter().find(|m| !MODS.contains(m)) {
        return Err(format!(
            "unknown modifier {bad:?} (Shift, Control, Alt, Meta)"
        ));
    }
    if last.chars().count() == 1 || NAMED.contains(last) {
        Ok(())
    } else {
        Err(format!(
            "unknown key {last:?}: use a single character or one of {}",
            NAMED.join(", ")
        ))
    }
}

/// May an agent's own tab be used at this address: a web page, or the
/// blank page it starts on (an empty address: nothing loaded yet)?
pub fn own_tab_url_ok(url: &str) -> bool {
    url.is_empty()
        || url == "about:blank"
        || Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

/// Before a page helper or script runs in a tab, and again before its
/// answer is used: the address of the page the web view shows *now*, and of
/// the one it is loading (`mac::check`). Own tabs: a web page or blank
/// (`None`: nothing loaded yet). The owner's tab: a web page only, and not
/// one of Foxlite's pages.
pub fn live_url_ok(url: Option<&str>, own: bool) -> Result<(), String> {
    let url = url.unwrap_or("");
    let web = Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"));
    let ok = if own {
        own_tab_url_ok(url)
    } else {
        web && !crate::url_util::is_internal(url)
    };
    if ok {
        Ok(())
    } else if own {
        Err("the tab left the web (it isn't on an http(s) page any more) — nothing was run".into())
    } else {
        Err("the owner's tab isn't a web page any more — nothing was read".into())
    }
}

/// The page helpers' arguments for a tab (`own`: the caller's). In the
/// owner's they are told so, and take no selector: whether one matches tells
/// what the page's attributes hold — hidden tokens, and on many sites
/// (React's) what was typed, passwords too.
pub fn helper_args(mut args: Value, own: bool) -> Result<Value, String> {
    if own {
        return Ok(args);
    }
    if !args["selector"].is_null() || !args["locator"]["selector"].is_null() {
        return Err(
            "selectors work only in your own tabs — in the owner's tab use find, or snapshot \
             and its refs"
                .into(),
        );
    }
    args["owner"] = Value::Bool(true);
    Ok(args)
}

/// What a picture of the owner's tab must not show: its filled fields and
/// its frames, as `fields` in helpers.js finds them (CSS px, from the top
/// left of a page area of `width` × `height`).
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Covers {
    width: f64,
    height: f64,
    all: bool,
    boxes: Vec<[f64; 4]>,
}

impl Covers {
    /// `Err` when they couldn't all be found.
    pub fn read(found: Value) -> Result<Covers, String> {
        serde_json::from_value(found)
            .ok()
            .filter(|c: &Covers| c.all)
            .ok_or_else(|| {
                if cfg!(windows) {
                    "Foxlite can't find every form field of the owner's page (it is pinched \
                     larger), so it takes no picture of it"
                } else {
                    "Foxlite can't find every form field of the owner's page (it is zoomed with \
                     the trackpad, or this macOS is too old), so it takes no picture of it"
                }
                .into()
            })
    }

    pub fn is_empty(&self) -> bool {
        self.boxes.is_empty()
    }

    /// The pixels to paint over (x, y, width, height, from the top left) in
    /// a picture of `image` pixels showing `area` of a view of size `view`.
    /// `Err` when the page doesn't fill the view as expected.
    pub fn pixels(
        &self,
        view: (f64, f64),
        area: (f64, f64, f64, f64),
        image: (f64, f64),
    ) -> Result<Vec<(f64, f64, f64, f64)>, String> {
        // (The page's own size is in whole CSS px: off by up to one, which
        // the margin around each box makes up for.)
        const MARGIN: f64 = 2.0;
        let zoom = view.0 / self.width;
        if !zoom.is_normal() || (view.1 / zoom - self.height).abs() > 3.0 {
            return Err("the page's form fields could not be measured".into());
        }
        let span = |at: f64, len: f64, from: f64, shown: f64, px: f64| {
            let to_px = |v: f64| ((v * zoom - from) * px / shown).clamp(0.0, px);
            let start = to_px(at - MARGIN).floor();
            (start, to_px(at + len + MARGIN).ceil() - start)
        };
        Ok(self
            .boxes
            .iter()
            .map(|[x, y, w, h]| {
                let (x, w) = span(*x, *w, area.0, area.2, image.0);
                let (y, h) = span(*y, *h, area.1, area.3, image.1);
                (x, y, w, h)
            })
            .filter(|(_, _, w, h)| *w > 0.0 && *h > 0.0)
            .collect())
    }
}

/// May an agent tab's frame go to `url`? Only the web: `http(s)` (on the
/// owner's session, not the local network — `may_load`), `about:blank`
/// and `about:srcdoc`; in sub-frames also `data:` and `blob:` documents of
/// a web origin (opaque or the page's own origin, never Foxlite's).
/// Everything else — Foxlite's own `tauri:` pages, `file:`, `wallpaper:`,
/// other apps' schemes — is refused, main frame and sub-frames, whatever
/// asked for it (a link, a script, a redirect, history). `Err` says why.
pub fn agent_navigation(url: &str, main_frame: bool, owner_session: bool) -> Result<(), String> {
    let Ok(u) = Url::parse(url) else {
        return Err("blocked: not a web address".into());
    };
    match u.scheme() {
        "http" | "https" => may_load(&u, !owner_session)
            .map_err(|_| "blocked: a local-network address in a tab using your session".into()),
        "about" if matches!(u.path(), "blank" | "srcdoc") => Ok(()),
        "data" if !main_frame => Ok(()),
        "blob" if !main_frame => match u.origin() {
            url::Origin::Tuple(scheme, _, _) if scheme == "http" || scheme == "https" => Ok(()),
            _ => Err("blocked: a blob: document that isn't from a web page".into()),
        },
        other => Err(format!(
            "blocked: agent tabs only load web pages (http and https), not {other}: addresses"
        )),
    }
}

/// WebKit content rules (JSON) for agent tabs on the owner's session: every
/// request — documents, frames, scripts, images, fetch / XHR, WebSockets —
/// to loopback, private and link-local address literals, `localhost` and
/// local names, and single-label hosts is blocked. (WebKit's rule syntax has
/// no alternation, so one rule per pattern.) A public name that resolves to
/// a private address (DNS rebinding) is not caught by any rule.
#[cfg_attr(windows, allow(dead_code))]
pub fn local_network_rules() -> String {
    const HEAD: &str = r"^[a-z][-a-z0-9+.]*://([^/@]*@)?";
    const END: &str = r"\.?[:/]";
    let mut hosts: Vec<String> = vec![
        format!("localhost{END}"),
        // Single-label names ("router", "nas").
        format!("[^./:@\\[]+{END}"),
    ];
    for suffix in [
        "localhost",
        "local",
        "lan",
        "internal",
        "intranet",
        "corp",
        "home\\.arpa",
    ] {
        hosts.push(format!("[^/:@]*\\.{suffix}{END}"));
    }
    let n = "[0-9]+";
    for prefix in [
        "127\\.",
        "10\\.",
        "0\\.",
        "192\\.168\\.",
        "169\\.254\\.",
        "172\\.1[6-9]\\.",
        "172\\.2[0-9]\\.",
        "172\\.3[01]\\.",
        "100\\.6[4-9]\\.",
        "100\\.[7-9][0-9]\\.",
        "100\\.1[01][0-9]\\.",
        "100\\.12[0-7]\\.",
    ] {
        let dots = prefix.matches("\\.").count();
        let rest: Vec<&str> = std::iter::repeat_n(n, 4 - dots).collect();
        hosts.push(format!("{prefix}{}[:/]", rest.join("\\.")));
    }
    for v6 in [
        "\\[::1\\]",
        "\\[::\\]",
        "\\[::ffff:",
        "\\[f[cd]",
        "\\[fe[89ab]",
    ] {
        hosts.push(v6.to_string());
    }
    let rules: Vec<serde_json::Value> = hosts
        .iter()
        .map(|h| {
            serde_json::json!({
                "trigger": {"url-filter": format!("{HEAD}{h}")},
                "action": {"type": "block"},
            })
        })
        .collect();
    serde_json::Value::Array(rules).to_string()
}

/// How a client is identified for approvals (`procinfo::Identity::key`):
/// `sig:<team>:<signing identifier>` for validly signed code (`apple` for
/// Apple's own; the publisher and what it calls the program on Windows),
/// `file:<code hash>:<path>` for anything else. Only those
/// may be remembered ("Always Allow"); saved entries of any other shape —
/// the bare paths earlier builds saved — are dropped.
pub fn is_trust_key(key: &str) -> bool {
    let mut parts = key.splitn(3, ':');
    match (parts.next(), parts.next(), parts.next()) {
        (Some("sig"), Some(team), Some(ident)) => !team.is_empty() && !ident.is_empty(),
        (Some("file"), Some(hash), Some(path)) => !hash.is_empty() && is_full_path(path),
        _ => false,
    }
}

/// `/Users/a/bin/agent`; on Windows `C:\Users\a\agent.exe`,
/// `\\server\share\agent.exe`.
fn is_full_path(path: &str) -> bool {
    if cfg!(windows) {
        std::path::Path::new(path).is_absolute()
    } else {
        path.starts_with('/')
    }
}

/// What Settings shows for a remembered key: (name, detail).
pub fn trust_key_label(key: &str) -> (String, String) {
    let mut parts = key.splitn(3, ':');
    match (parts.next(), parts.next(), parts.next()) {
        (Some("sig"), Some("apple"), Some(ident)) => {
            (ident.to_string(), "signed by Apple".to_string())
        }
        (Some("sig"), Some(publisher), Some(ident)) if cfg!(windows) => {
            // ("Claude Code / claude.exe": the first is its name.)
            let name = ident.split(" / ").next().unwrap_or(ident);
            (name.to_string(), format!("signed by {publisher}"))
        }
        (Some("sig"), Some(team), Some(ident)) => (
            ident.to_string(),
            format!("signed by developer team {team}"),
        ),
        (Some("file"), Some(_), Some(path)) => (
            std::path::Path::new(path)
                .file_name()
                .and_then(|f| f.to_str())
                .unwrap_or(path)
                .to_string(),
            format!("unsigned program at {path} (this exact build)"),
        ),
        _ => (key.to_string(), String::new()),
    }
}

/// Text for the owner (a prompt, Settings): control characters and bidi
/// overrides out, at most `max` characters.
pub fn display_text(s: &str, max: usize) -> String {
    let clean = super::wire::clean_text(s).replace(['\n', '\t'], " ");
    if clean.chars().count() <= max {
        clean
    } else {
        let mut out: String = clean.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn urls_are_vetted() {
        assert_eq!(
            check_url("https://example.com/a").unwrap().as_str(),
            "https://example.com/a"
        );
        assert_eq!(
            check_url("example.com").unwrap().as_str(),
            "https://example.com/"
        );
        assert_eq!(
            check_url("localhost:3000/x").unwrap().as_str(),
            "http://localhost:3000/x"
        );
        assert_eq!(
            check_url("127.0.0.1:8080").unwrap().as_str(),
            "http://127.0.0.1:8080/"
        );
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,hi",
            "about:blank",
            "tauri://localhost/settings.html",
            "ftp://example.com/",
            "https://user:pw@example.com/",
            "",
            "two words",
            "http://",
        ] {
            assert!(check_url(bad).is_err(), "{bad}");
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_URL));
        assert!(check_url(&long).is_err());
    }

    #[test]
    fn private_hosts_only_in_own_sessions() {
        for h in [
            "localhost",
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.1.1",
            "[::1]",
            "::1",
            "fd00::1",
            "fe80::1",
            "dev.localhost",
            "nas.local",
            "router",
            "printer.lan",
            "100.64.0.1",
            "::ffff:192.168.0.1",
            "0.0.0.0",
        ] {
            assert!(is_private_host(h), "{h}");
        }
        for h in [
            "example.com",
            "8.8.8.8",
            "172.32.0.1",
            "2001:4860::8888",
            "local.example.com",
        ] {
            assert!(!is_private_host(h), "{h}");
        }
        let dev = Url::parse("http://localhost:5173/").unwrap();
        let public = Url::parse("https://example.com/").unwrap();
        assert!(may_load(&dev, true).is_ok());
        assert!(may_load(&dev, false).is_err());
        assert!(may_load(&public, false).is_ok());
    }

    fn agent_tab(owner: &str) -> TabFacts {
        TabFacts {
            agent: Some(owner.into()),
            url: "https://a.example/".into(),
            ..Default::default()
        }
    }

    fn owner_tab() -> TabFacts {
        TabFacts {
            url: "https://news.example/".into(),
            owner_front: true,
            ..Default::default()
        }
    }

    #[test]
    fn clients_see_only_their_own_tabs() {
        let mine = agent_tab("/bin/claude");
        assert_eq!(
            decide("/bin/claude", &mine, Access::Act, false),
            Decision::Allow
        );
        assert_eq!(
            decide("/bin/codex", &mine, Access::Read, true),
            Decision::NotFound
        );
        // The owner's other tabs don't exist for an agent.
        let bg = TabFacts {
            url: "https://bank.example/".into(),
            ..Default::default()
        };
        assert_eq!(
            decide("/bin/claude", &bg, Access::Read, true),
            Decision::NotFound
        );
    }

    #[test]
    fn the_owners_front_tab_is_read_only_and_opt_in() {
        let t = owner_tab();
        assert!(matches!(
            decide("c", &t, Access::Read, false),
            Decision::Denied(_)
        ));
        assert_eq!(decide("c", &t, Access::Read, true), Decision::Allow);
        assert!(matches!(
            decide("c", &t, Access::Act, true),
            Decision::Denied(_)
        ));
        let private = TabFacts {
            private: true,
            ..owner_tab()
        };
        assert!(matches!(
            decide("c", &private, Access::Read, true),
            Decision::Denied(_)
        ));
        let settings = TabFacts {
            internal: true,
            url: String::new(),
            ..owner_tab()
        };
        assert!(matches!(
            decide("c", &settings, Access::Read, true),
            Decision::Denied(_)
        ));
        let file = TabFacts {
            url: "file:///Users/me/notes.html".into(),
            ..owner_tab()
        };
        assert!(matches!(
            decide("c", &file, Access::Read, true),
            Decision::Denied(_)
        ));
    }

    #[test]
    fn paging_splits_on_boundaries_and_counts_chars() {
        let text = "para one is here.\n\npara two follows, with more words in it.\n\nend";
        let (a, next, total) = page(text, 0, 20);
        assert_eq!(total, text.chars().count());
        assert!(a.ends_with("\n\n"), "{a:?}");
        let (b, next2, _) = page(text, next.unwrap(), 30);
        assert!(!b.is_empty());
        let mut all = a.clone();
        all.push_str(&b);
        let mut off = next2;
        while let Some(o) = off {
            let (c, n, _) = page(text, o, 30);
            all.push_str(&c);
            off = n;
        }
        assert_eq!(all, text);
        // Multi-byte text never splits a character.
        let emoji = "😀".repeat(50);
        let (e, n, t) = page(&emoji, 10, 20);
        assert_eq!((e.chars().count(), n, t), (20, Some(30), 50));
        assert_eq!(page("abc", 10, 5), (String::new(), None, 3));
    }

    #[test]
    fn tab_args_parse() {
        let p = |v: serde_json::Value| serde_json::from_value::<TabArg>(v);
        assert_eq!(p(serde_json::json!(3)).unwrap(), TabArg::Id(3));
        assert_eq!(p(serde_json::json!("12")).unwrap(), TabArg::Id(12));
        assert_eq!(p(serde_json::json!("t7")).unwrap(), TabArg::Id(7));
        assert_eq!(p(serde_json::json!("active")).unwrap(), TabArg::Active);
        assert_eq!(p(serde_json::json!("all")).unwrap(), TabArg::All);
        assert!(p(serde_json::json!("x")).is_err());
        assert!(p(serde_json::json!(-1)).is_err());
    }

    #[test]
    fn small_validators() {
        assert!(check_ref("e12").is_ok());
        for bad in ["12", "e", "ex", "e1 ", "e99999999999999999"] {
            assert!(check_ref(bad).is_err(), "{bad}");
        }
        for ok in [
            "Enter",
            "a",
            "Shift+Tab",
            "Control+Shift+z",
            "Meta+Enter",
            "é",
        ] {
            assert!(check_key(ok).is_ok(), "{ok}");
        }
        for bad in ["Return", "Hyper+a", "", "Shift+"] {
            assert!(check_key(bad).is_err(), "{bad}");
        }
        assert!(check_text("selector", "a.b", 10).is_ok());
        assert!(check_text("selector", "", 10).is_err());
        assert!(check_text("selector", "a\0b", 10).is_err());
        assert!(check_text("selector", "abcdefghijk", 10).is_err());
        assert_eq!(timeout_ms(None, 5, 10).as_millis(), 5);
        assert_eq!(timeout_ms(Some(99), 5, 10).as_millis(), 10);
        assert!(cap("x".repeat(10), 5).starts_with("xxxxx\n"));
    }

    #[test]
    fn own_tabs_are_usable_only_on_the_web() {
        // An agent tab that somehow shows one of Foxlite's pages, or any
        // other scheme, is off limits even to its agent.
        for (url, internal) in [
            ("tauri://localhost/history.html", false),
            ("", true),
            ("file:///etc/hosts", false),
            ("wallpaper://localhost/current", false),
            ("data:text/html,x", false),
            ("about:srcdoc", false),
        ] {
            let t = TabFacts {
                internal,
                url: url.into(),
                ..agent_tab("c")
            };
            assert!(
                matches!(decide("c", &t, Access::Read, true), Decision::Denied(_)),
                "{url}"
            );
        }
        for url in [
            "https://a.example/",
            "http://localhost:3000/",
            "about:blank",
        ] {
            let t = TabFacts {
                url: url.into(),
                ..agent_tab("c")
            };
            assert_eq!(
                decide("c", &t, Access::Act, false),
                Decision::Allow,
                "{url}"
            );
        }
        // Someone else's tab stays invisible, whatever it shows.
        let other = TabFacts {
            url: "tauri://localhost/settings.html".into(),
            ..agent_tab("d")
        };
        assert_eq!(decide("c", &other, Access::Read, true), Decision::NotFound);
    }

    #[test]
    fn agent_frames_load_only_the_web() {
        let ok = |u: &str, main: bool, owner: bool| agent_navigation(u, main, owner).is_ok();
        for u in [
            "https://example.com/",
            "http://example.com/x?y#z",
            "http://localhost:5173/",
            "about:blank",
        ] {
            assert!(ok(u, true, false), "{u}");
            assert!(ok(u, false, false), "{u}");
        }
        // Foxlite's pages and other schemes: never, in any frame.
        for u in [
            "tauri://localhost/history.html",
            "TAURI://localhost/settings.html",
            "ipc://localhost/navigate",
            "wallpaper://localhost/current",
            "asset://localhost/x",
            "file:///etc/hosts",
            "mailto:a@b.c",
            "zoommtg://x",
            "about:config",
            "javascript:alert(1)",
            "not a url",
        ] {
            assert!(!ok(u, true, false), "{u}");
            assert!(!ok(u, false, false), "{u}");
        }
        // data: and blob: documents only in frames (and blob: only of a web
        // origin).
        assert!(ok("data:text/html,hi", false, false));
        assert!(!ok("data:text/html,hi", true, false));
        assert!(ok("blob:https://example.com/0f3e", false, false));
        assert!(!ok("blob:https://example.com/0f3e", true, false));
        assert!(!ok("blob:tauri://localhost/0f3e", false, false));
        assert!(ok("about:srcdoc", false, false));
        // The owner's session: no local network, main frame or frame.
        for u in ["http://127.0.0.1/", "http://router/", "http://[::1]:8080/"] {
            assert!(!ok(u, true, true), "{u}");
            assert!(!ok(u, false, true), "{u}");
            assert!(ok(u, false, false), "{u}");
        }
    }

    #[test]
    fn live_addresses_are_checked_before_and_after() {
        assert!(live_url_ok(Some("https://a.example/"), true).is_ok());
        assert!(live_url_ok(Some("about:blank"), true).is_ok());
        assert!(live_url_ok(None, true).is_ok());
        assert!(live_url_ok(Some("tauri://localhost/history.html"), true).is_err());
        assert!(live_url_ok(Some("file:///x"), true).is_err());
        // The owner's tab: a web page, nothing else (not even blank).
        assert!(live_url_ok(Some("https://news.example/"), false).is_ok());
        for u in [
            None,
            Some("about:blank"),
            Some("tauri://localhost/newtab.html"),
            Some("file:///Users/me/a.html"),
        ] {
            assert!(live_url_ok(u, false).is_err(), "{u:?}");
        }
    }

    #[test]
    fn no_selectors_in_the_owners_tab() {
        let sel = json!({"selector": "input[value^=a]"});
        for args in [
            sel.clone(),
            json!({"locator": sel, "scroll": false}),
            json!({"text": "x", "selector": ""}),
        ] {
            assert_eq!(helper_args(args.clone(), true), Ok(args.clone()));
            let e = helper_args(args, false).unwrap_err();
            assert!(e.contains("find") && e.contains("refs"), "{e}");
        }
        // The rest goes through, and says whose tab it is.
        let args = json!({"selector": null, "locator": {"ref": "e1", "selector": null}});
        assert_eq!(helper_args(args.clone(), true), Ok(args.clone()));
        let own = helper_args(args, false).unwrap();
        assert_eq!(
            (&own["owner"], &own["locator"]["ref"]),
            (&json!(true), &json!("e1"))
        );
        assert_eq!(helper_args(json!({}), false), Ok(json!({"owner": true})));
    }

    #[test]
    fn covers_are_where_the_fields_are() {
        let found = json!({
            "width": 800, "height": 500, "all": true,
            "boxes": [[100, 50, 200, 20], [0, 480, 800, 100], [100, 900, 10, 10]]
        });
        let c = Covers::read(found.clone()).unwrap();
        assert!(!c.is_empty());
        // Retina: two pixels a point; what is below the fold isn't in it.
        let all = (0.0, 0.0, 800.0, 500.0);
        assert_eq!(
            c.pixels((800.0, 500.0), all, (1600.0, 1000.0)),
            Ok(vec![(196.0, 96.0, 408.0, 48.0), (0.0, 956.0, 1600.0, 44.0)])
        );
        // One part of the page, scaled down to half.
        assert_eq!(
            c.pixels((800.0, 500.0), (90.0, 40.0, 100.0, 100.0), (50.0, 50.0)),
            Ok(vec![(4.0, 4.0, 46.0, 12.0)])
        );
        // The owner zoomed the page to 125 %.
        assert_eq!(
            c.pixels((1000.0, 625.0), (0.0, 0.0, 1000.0, 625.0), (1000.0, 625.0)),
            Ok(vec![(122.0, 60.0, 256.0, 30.0), (0.0, 597.0, 1000.0, 28.0)])
        );
        // The page isn't laid out as the view is: nothing to go by.
        assert!(c.pixels((800.0, 560.0), all, (800.0, 560.0)).is_err());
        assert!(c.pixels((0.0, 0.0), all, (800.0, 500.0)).is_err());
        let mut none = found.clone();
        none["width"] = json!(0);
        let none = Covers::read(none).unwrap();
        assert!(none.pixels((800.0, 500.0), all, (800.0, 500.0)).is_err());
        // Some may be missing: no picture.
        for (k, v) in [
            ("all", json!(false)),
            ("all", json!(null)),
            ("boxes", json!([[1, 2, 3]])),
        ] {
            let mut bad = found.clone();
            bad[k] = v;
            assert!(Covers::read(bad).is_err(), "{k}");
        }
        assert!(Covers::read(json!({"error": "x"})).is_err());
    }

    #[test]
    fn only_pinned_down_identities_are_remembered() {
        assert!(is_trust_key("sig:Q6L2SF6YDW:com.anthropic.claude-code"));
        assert!(is_trust_key("sig:apple:com.apple.Terminal"));
        let agent = if cfg!(windows) {
            r"file:0a1b2c:C:\Users\a\bin\agent"
        } else {
            "file:0a1b2c:/Users/a/bin/agent"
        };
        assert!(is_trust_key(agent));
        for bad in [
            "/bin/zsh",
            "/Users/a/.local/share/claude/versions/2.1.3",
            "session:/bin/zsh|/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal",
            "sig::x",
            "sig:T:",
            "file::/x",
            "file:ab:relative",
            "",
        ] {
            assert!(!is_trust_key(bad), "{bad}");
        }
        let (n, d) = trust_key_label("sig:Q6L2SF6YDW:com.anthropic.claude-code");
        assert_eq!(n, "com.anthropic.claude-code");
        assert!(d.contains("Q6L2SF6YDW"));
        let (n, d) = trust_key_label("file:0a1b:/Users/a/bin/agent");
        assert_eq!(n, "agent");
        assert!(d.contains("/Users/a/bin/agent"));
        // Names shown to the owner: one line, no controls, bounded.
        let shown = display_text("a\u{202e}b\nc\u{1b}[31m", 5);
        assert_eq!(shown, "ab c…");
    }

    #[test]
    fn requests_to_the_local_network_are_known() {
        for local in [
            "http://localhost:3000/a.js",
            "https://127.0.0.1/",
            "http://192.168.1.1/admin",
            "ws://10.0.0.5:8080/socket",
            "wss://[::1]/",
        ] {
            assert!(is_local_request(local), "{local}");
        }
        for other in [
            "https://example.com/?to=http://127.0.0.1/",
            "wss://example.com/",
            "data:text/plain,127.0.0.1",
            "blob:http://127.0.0.1/1",
            "not an address",
        ] {
            assert!(!is_local_request(other), "{other}");
        }
    }

    #[test]
    fn local_network_rules_cover_the_patterns() {
        let rules: serde_json::Value = serde_json::from_str(&local_network_rules()).unwrap();
        let filters: Vec<&str> = rules
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                assert_eq!(r["action"]["type"], "block");
                // Every resource type: no `resource-type` limit.
                assert!(r["trigger"].get("resource-type").is_none());
                r["trigger"]["url-filter"].as_str().unwrap()
            })
            .collect();
        // (WebKit's rule regexes have no alternation.)
        assert!(filters
            .iter()
            .all(|f| f.starts_with('^') && !f.contains('|')));
        for needle in [
            "localhost",
            "127\\.",
            "10\\.",
            "192\\.168\\.",
            "172\\.1[6-9]\\.",
            "169\\.254\\.",
            "100\\.6[4-9]\\.",
            "\\.local",
            "\\.internal",
            "home\\.arpa",
            "\\[::1\\]",
            "\\[f[cd]",
            "\\[fe[89ab]",
        ] {
            assert!(filters.iter().any(|f| f.contains(needle)), "{needle}");
        }
    }
}
