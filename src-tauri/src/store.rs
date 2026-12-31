//! Persistent browser data — settings, bookmarks, history, favicons and the
//! last session. Plain serde + `std::fs`, no plugins, matching the project's
//! dependency-light ethos.
//!
//! Layout on disk (in the OS app-data directory):
//! - `settings.json` — settings + bookmarks + the profile list (small;
//!   rewritten on change)
//! - `session.json` — open tabs for "restore on startup" (small; rewritten)
//! - `history.jsonl` — one visit per line, **append-only** while browsing;
//!   compacted (rewritten) only when old lines changed (late title, trim past
//!   the cap, clear) and then at most every `HISTORY_REWRITE_DELAY`
//! - `favicons.json` — host → icon URL cache (so bookmarks/history never query
//!   a third-party favicon service)
//!
//! Each part has its own dirty flag and debounce; a single background thread
//! (`start_saver`) coalesces changes and writes atomically (temp file +
//! rename). Serialisation happens *outside* the store lock so IPC commands
//! never wait on disk work. `flush` writes everything synchronously at exit.
//! The same thread also drives a periodic tick (used for the memory saver) so
//! the app runs one housekeeping thread instead of several.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::profiles::{self, Profiles};
use crate::url_util::plain;

/// Keep at most this many history entries, of all profiles together (oldest
/// are dropped past the cap).
const HISTORY_CAP: usize = 5000;
/// Trim in batches so we don't shift the vector on every visit.
const HISTORY_TRIM_AT: usize = HISTORY_CAP + 500;
/// What the accent was by default before it followed the colour theme
/// (`migrate_accent`).
const OLD_ACCENTS: [&str; 2] = ["#d97b32", "#a78bfa"];
/// Cap on the favicon cache (hosts).
const FAVICON_CAP: usize = 600;

/// Coalesce windows per kind of data.
const DEBOUNCE_SETTINGS: Duration = Duration::from_millis(400);
const DEBOUNCE_SESSION: Duration = Duration::from_millis(2000);
/// Long enough that a page's title usually arrives before its visit line is
/// appended, so late-title compactions stay rare.
const DEBOUNCE_HISTORY: Duration = Duration::from_millis(3000);
const DEBOUNCE_FAVICONS: Duration = Duration::from_millis(10_000);
/// Minimum spacing between full history-file rewrites while browsing.
const HISTORY_REWRITE_DELAY: Duration = Duration::from_secs(30);

/// User-customizable background for the home page.
/// `kind` is "preset" | "url" | "image"; `value` is the preset id, a remote
/// URL, or — for an uploaded image — a version tag. The image bytes themselves
/// live in `wallpaper.bin` next to the store (see [`save_wallpaper_image`]) and
/// are served to the home page through the `wallpaper://` scheme, so a multi-MB
/// picture is never JSON-encoded, held in memory, or sent over IPC.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Wallpaper {
    pub kind: String,
    pub value: String,
}

impl Default for Wallpaper {
    fn default() -> Self {
        Wallpaper {
            kind: "preset".into(),
            value: if cfg!(windows) { GLASS } else { OLD_WALLPAPER }.into(),
        }
    }
}

/// Windows: no picture, but the window itself, in the colours of the theme
/// (`win::sheet`).
const GLASS: &str = "glass";
/// What the home page had there before (and has on a Mac).
const OLD_WALLPAPER: &str = "aurora";

/// All user preferences. `#[serde(default)]` on the container means older or
/// partial files still load — missing fields fall back to `Default`.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub theme: String,  // "dark" | "light" | "system"
    pub accent: String, // UI accent colour, hex e.g. "#a78bfa"; "" = the palette's own
    /// Colour theme ("ink", "foxlite", "midnight"…), defined in
    /// `src/theme.css`; light and dark variants each, picked by `theme`.
    pub palette: String,
    /// The themes somebody made themselves ("own-1"…; `custom_theme.rs`).
    #[serde(deserialize_with = "crate::custom_theme::lenient")]
    pub own_themes: Vec<crate::custom_theme::CustomTheme>,
    pub search_engine: String, // "duckduckgo" | "google" | "bing" | …
    pub show_bookmarks_bar: bool,
    pub wallpaper: Wallpaper,
    pub startup: String, // "home" | "restore"
    /// Default page zoom for new tabs (1.0 = 100%).
    pub default_zoom: f64,
    /// Memory saver: discard background tabs idle this many minutes (0 = never).
    pub discard_after_min: u64,
    /// Block ads & trackers (EasyList / EasyPrivacy & co.).
    pub block_ads: bool,
    /// Block known malware / phishing hosts and warn on fraudulent sites.
    pub block_malware: bool,
    /// Hide cookie banners and other consent pop-ups.
    pub block_annoyances: bool,
    /// Download fresh blocklists regularly (`blocklist/refresh.rs`,
    /// which keeps its bookkeeping in a file of its own).
    pub update_blocklists: bool,
    /// Refuse `window.open` pop-ups that aren't user-initiated.
    pub block_popups: bool,
    /// Developer: enable the Web Inspector (⌥⌘I, right-click ▸ Inspect Element).
    pub devtools: bool,
    /// Windows: the developer tools are below the page, not beside it; how
    /// wide they are there and how high (0 = as Foxlite sees fit). Kept by
    /// `win/tools.rs`, not by the settings page.
    pub tools_below: bool,
    pub tools_width: f64,
    pub tools_height: f64,
    /// Developer: custom User-Agent string ("" = Safari's, `user_agent.rs`).
    pub user_agent: String,
    /// Appearance: opaque window instead of the frosted-glass vibrancy (less
    /// GPU/compositing work). Takes effect on the next launch.
    pub reduce_transparency: bool,
    /// Windows: put pages together on the graphics card. Without it Foxlite
    /// needs 50 MB less or more, but more of the processor. Takes effect on the
    /// next launch.
    pub graphics_acceleration: bool,
    /// Arrangement of the chrome: "standard" | "compact" | "sidebar" | "zen"
    /// (`layout::Layout`; an unknown value reads as standard).
    #[serde(deserialize_with = "crate::layout::Layout::lenient")]
    pub layout: crate::layout::Layout,
    /// What zen reveals: "standard" | "compact" | "sidebar".
    #[serde(deserialize_with = "crate::layout::Layout::lenient")]
    pub zen_from: crate::layout::Layout,
    /// The sidebar layout collapsed to a rail of icons.
    pub sidebar_collapsed: bool,
    /// Toolbar buttons in order (`toolbar.rs`): "address" is the address
    /// field (always there), the ☰ menu always ends the row.
    #[serde(deserialize_with = "crate::toolbar::lenient")]
    pub toolbar: Vec<String>,
    /// Before layouts: tabs in a sidebar. Still read from older files —
    /// `true` becomes `layout: "sidebar"` (`migrate_layout`) — never written.
    #[serde(skip_serializing)]
    pub vertical_tabs: bool,
    /// ⌃⇥ cycles tabs by most recent use (Arc-style switcher, hold ⌃ to pick)
    /// instead of strip order.
    pub mru_tab_switching: bool,
    /// Where downloads go ("" = the user's Downloads folder).
    pub download_dir: String,
    /// Ask where to save each download (save panel) instead.
    pub ask_download_location: bool,
    /// Keyboard shortcuts the user changed: menu action id → accelerator
    /// ("" = no shortcut). Only the overrides are stored (`shortcuts.rs`
    /// holds the defaults), so older files load unchanged.
    pub shortcuts: std::collections::BTreeMap<String, String>,
    /// Look for a newer Foxlite release on GitHub at most once a day.
    pub check_updates: bool,
    /// When the update check last ran (epoch seconds; 0 = never). Kept by
    /// `update.rs`, not by the settings page.
    pub update_checked_at: u64,
    /// Offer to save the passwords typed on sites (`passwords`).
    pub offer_passwords: bool,
    /// List a site's saved logins under its login fields.
    pub fill_passwords: bool,
    /// The reader's text size (px), font ("serif" | "sans") and colours
    /// ("auto" | "light" | "sepia" | "dark"), set in the reader itself.
    pub reader_size: u8,
    pub reader_font: String,
    pub reader_theme: String,
    /// The newest release the last successful check found.
    pub update_latest: Option<crate::update::Release>,
    /// Web service "Translate Page" opens the page through ("google" |
    /// "yandex"). Only the page's address is sent, and only on click.
    pub translate_provider: String,
    /// Address bar: `!w rust` / `rust !gh` search that site (`bangs.rs`).
    pub bangs: bool,
    /// The new-tab page: favourites and frequently visited sites (`home.rs`)…
    pub home_sites: bool,
    /// …but for those the owner took off it.
    pub home_hidden: Vec<crate::home::Hidden>,
    /// …and the pages that were read last.
    pub home_read: bool,
    /// …and the time.
    pub home_clock: bool,
    /// The home page has been given today's background (`migrate_home`).
    /// (Not there: a file from before.)
    #[serde(default)]
    pub home_glass: bool,
    /// Keep the text of the pages that are read, to find them again by it
    /// (`pages_read/`).
    pub remember_pages: bool,
    /// Try http:// pages over https:// first; ask before falling back
    /// (`https_first.rs`).
    pub https_first: bool,
    /// WebKit's Advanced Fingerprinting Protection in tabs (`privacy.rs`).
    pub fingerprint_protection: bool,
    /// Clear when Foxlite quits (`privacy.rs`): browsing history…
    pub clear_on_exit_history: bool,
    /// …cookies and site data…
    pub clear_on_exit_cookies: bool,
    /// …the HTTP cache…
    pub clear_on_exit_cache: bool,
    /// …and the downloads list.
    pub clear_on_exit_downloads: bool,
    /// Agent control (`agent/`): AI agents and scripts may drive Foxlite
    /// through its control socket. Off by default; off = no socket at all.
    pub agents_enabled: bool,
    /// Agent tabs use the owner's signed-in session (cookies, logins)
    /// instead of a temporary one of their own.
    pub agents_owner_session: bool,
    /// Agents may read (never change) the tab the owner is looking at.
    pub agents_read_active: bool,
    /// Tabs one agent may have open at once.
    pub agents_max_tabs: u32,
    /// Programs the owner answered "Always Allow" for (executable paths).
    /// Kept by `agent::server`, not by the settings page.
    pub agents_trusted: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: "dark".into(),
            accent: String::new(),
            palette: "ink".into(),
            own_themes: Vec::new(),
            search_engine: "duckduckgo".into(),
            show_bookmarks_bar: true,
            wallpaper: Wallpaper::default(),
            startup: "home".into(),
            default_zoom: 1.0,
            discard_after_min: 30,
            block_ads: true,
            block_malware: true,
            block_annoyances: true,
            update_blocklists: true,
            block_popups: true,
            devtools: true,
            tools_below: false,
            tools_width: 0.0,
            tools_height: 0.0,
            user_agent: String::new(),
            reduce_transparency: false,
            graphics_acceleration: true,
            layout: Default::default(),
            zen_from: Default::default(),
            sidebar_collapsed: false,
            toolbar: crate::toolbar::default_items(),
            vertical_tabs: false,
            mru_tab_switching: true,
            download_dir: String::new(),
            ask_download_location: false,
            shortcuts: Default::default(),
            check_updates: true,
            update_checked_at: 0,
            offer_passwords: true,
            fill_passwords: true,
            reader_size: 19,
            reader_font: "serif".into(),
            reader_theme: "auto".into(),
            update_latest: None,
            translate_provider: "google".into(),
            bangs: true,
            home_sites: true,
            home_hidden: Vec::new(),
            home_read: true,
            home_clock: true,
            home_glass: true,
            remember_pages: true,
            https_first: true,
            fingerprint_protection: true,
            clear_on_exit_history: false,
            clear_on_exit_cookies: false,
            clear_on_exit_cache: false,
            clear_on_exit_downloads: false,
            agents_enabled: false,
            agents_owner_session: false,
            agents_read_active: false,
            agents_max_tabs: 8,
            agents_trusted: Vec::new(),
        }
    }
}

impl Settings {
    /// A home page that has the picture it always had gets the glass; one the
    /// owner chose another for keeps that.
    fn migrate_home(&mut self) -> bool {
        if std::mem::replace(&mut self.home_glass, true) {
            return false;
        }
        if self.wallpaper.kind == "preset" && self.wallpaper.value == OLD_WALLPAPER {
            self.wallpaper = Wallpaper::default();
        }
        true
    }

    /// Themes there were before: the nearest there is.
    fn migrate_palette(&mut self) -> bool {
        let now = match self.palette.as_str() {
            "graphite" => "ink",
            "ocean" => "midnight",
            "forest" => "aurora",
            "rose" | "lavender" => "dusk",
            "sand" => "foxlite",
            _ => return false,
        };
        self.palette = now.into();
        true
    }

    /// A look nobody chose, theme and accent as Foxlite came with them before:
    /// it is the one Foxlite comes with now. (With another theme somebody did:
    /// choosing a theme clears the accent.)
    fn migrate_accent(&mut self) -> bool {
        let old = OLD_ACCENTS
            .iter()
            .any(|a| self.accent.eq_ignore_ascii_case(a));
        let unchosen = old && self.palette == "foxlite";
        if unchosen {
            self.accent.clear();
            self.palette = Settings::default().palette;
        }
        unchosen
    }

    /// A settings file from before layouts said `vertical_tabs: true`: that
    /// is the sidebar layout now. Returns whether anything changed (so the
    /// file is rewritten without the old field).
    pub fn migrate_layout(&mut self) -> bool {
        if !std::mem::take(&mut self.vertical_tabs) {
            return false;
        }
        if self.layout == crate::layout::Layout::Standard {
            self.layout = crate::layout::Layout::Sidebar;
        }
        true
    }
}

#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Debug)]
#[serde(default)]
pub struct Bookmark {
    /// Unique among bookmarks and folders (0 only in files from before
    /// folders existed — assigned on load).
    pub id: u64,
    pub title: String,
    pub url: String,
    /// Folder id; 0 = the bookmarks bar.
    pub folder: u64,
}

/// A bookmark folder (nested via `parent`; 0 = the bookmarks bar).
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Debug)]
#[serde(default)]
pub struct BookmarkFolder {
    pub id: u64,
    pub title: String,
    pub parent: u64,
}

/// A bookmark plus its cached favicon (for the UI).
#[derive(Clone, Serialize)]
pub struct BookmarkView {
    pub id: u64,
    pub title: String,
    pub url: String,
    pub favicon: String,
    pub folder: u64,
}

#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    pub ts: u64, // epoch seconds
    /// The profile it was visited in (`profiles.rs`); left out of the file
    /// for the built-in one, so older files and lines read the same.
    #[serde(skip_serializing_if = "is_default_profile")]
    pub profile: u64,
    /// A page went there by itself (a script): history, but no sign that
    /// the owner likes to go there — it doesn't count for suggestions. Left
    /// out of the file otherwise; older files don't have it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub by_page: bool,
}

fn is_default_profile(id: &u64) -> bool {
    *id == profiles::DEFAULT
}

/// One page of history for the History UI (newest first).
#[derive(Serialize, Default)]
pub struct HistoryPage {
    pub entries: Vec<HistoryEntry>,
    pub total: usize,
    /// host → favicon URL for the hosts in `entries`.
    pub favicons: HashMap<String, String>,
}

/// One row of the address-bar / home-page suggestion dropdown.
#[derive(Clone, Serialize, PartialEq, Debug)]
pub struct Suggestion {
    /// "search" (a past web search — `query` holds the terms), "bookmark",
    /// "history", "tab" (an open tab — `tab` holds its id) or "bang" (where
    /// a typed `!bang` goes — `title` says so, `query` is the typed text).
    pub kind: &'static str,
    pub url: String,
    pub title: String,
    pub favicon: String,
    pub query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab: Option<usize>,
    /// An open tab's group: (name, colour) — the row shows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<(String, String)>,
}

/// One entry of the downloads list.
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Debug)]
#[serde(default)]
pub struct DownloadRecord {
    pub id: u64,
    pub url: String,
    /// File name shown in the list.
    pub name: String,
    /// Where it is (or is being) saved.
    pub path: String,
    /// "active" | "done" | "failed" | "cancelled"
    pub state: String,
    pub received: i64,
    /// Expected size in bytes, -1 if unknown.
    pub total: i64,
    /// Started at (epoch seconds).
    pub started: u64,
    /// WebKit kept resume data: "Retry" continues where it stopped.
    pub resumable: bool,
    /// Started from a private tab or its pop-up: listed for the session,
    /// never written to disk (see [`saved_downloads`]).
    #[serde(skip)]
    pub private: bool,
    /// The profile whose logins it was started with ("Retry" needs them).
    #[serde(skip_serializing_if = "is_default_profile")]
    pub profile: u64,
}

/// The downloads list as written to `downloads.json`: without private
/// tabs' downloads.
pub fn saved_downloads(list: &[DownloadRecord]) -> Vec<DownloadRecord> {
    list.iter().filter(|d| !d.private).cloned().collect()
}

/// What the user decided for one site. `None` = never set (ask / default).
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Debug)]
#[serde(default)]
pub struct SiteSettings {
    pub zoom: Option<f64>,
    pub camera: Option<bool>,
    pub microphone: Option<bool>,
    pub location: Option<bool>,
    /// Ads and trackers: `Some(false)` = let them through here (see
    /// `blocking`).
    pub blocking: Option<bool>,
    /// Schemes of links it may open in another app without a question
    /// (`external_links`).
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub apps: BTreeSet<String>,
}

impl SiteSettings {
    pub fn is_empty(&self) -> bool {
        *self == SiteSettings::default()
    }
}

/// A tab of the last session (for "restore tabs on startup").
#[derive(Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct SessionTab {
    pub url: String,
    pub title: String,
    pub page: String,
    pub pinned: bool,
    /// Its tab group (an id of `SessionWindow::groups`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<u64>,
}

/// A split-view pair of the last session: indices into
/// `SessionWindow::tabs`, and the divider's ratio.
#[derive(Clone, Copy, Serialize, Deserialize, Default, PartialEq, Debug)]
#[serde(default)]
pub struct SessionSplit {
    pub left: usize,
    pub right: usize,
    pub ratio: f64,
}

/// A tab group of the last session (its id is only meaningful in the file:
/// restoring hands out fresh ones).
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Debug)]
#[serde(default)]
pub struct SessionGroup {
    pub id: u64,
    pub name: String,
    pub color: String,
    pub collapsed: bool,
}

/// Where a window was: outer top-left + inner size, logical px.
#[derive(Clone, Copy, Serialize, Deserialize, Default, PartialEq, Debug)]
pub struct WindowFrame {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// It was maximised (Windows); the rest is where it goes back to.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub maximized: bool,
}

/// A window of the last session.
#[derive(Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct SessionWindow {
    pub tabs: Vec<SessionTab>,
    pub active: usize,
    pub frame: Option<WindowFrame>,
    /// Its profile: it comes back in that one or, if that was deleted, not
    /// at all.
    #[serde(skip_serializing_if = "is_default_profile")]
    pub profile: u64,
    /// Split-view pairs (both tabs saved).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub splits: Vec<SessionSplit>,
    /// Tab groups with at least one saved tab.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<SessionGroup>,
}

#[derive(Default)]
pub struct Store {
    pub settings: Settings,
    pub bookmarks: Vec<Bookmark>,
    pub folders: Vec<BookmarkFolder>,
    /// Separate sets of logins and history (`profiles.rs`).
    pub profiles: Profiles,
    /// Every profile's visits in one list; whoever reads it says for which
    /// profile (the functions below).
    pub history: Vec<HistoryEntry>,
    /// Open windows (non-private tabs) for "restore tabs on startup", and
    /// their frames (restored always).
    pub session: Vec<SessionWindow>,
    /// The session before this one, for "Reopen Last Session" (`reopen.rs`).
    pub last_session: Vec<SessionWindow>,
    /// The session file says "still running" until Foxlite quits.
    pub running: bool,
    /// It said so at launch: Foxlite didn't get to quit last time.
    pub crashed: bool,
    /// Nothing was saved yet: Foxlite is new here.
    pub fresh: bool,
    /// host → favicon URL (http(s) only).
    pub favicons: HashMap<String, String>,
    /// host → per-site settings (zoom, permissions).
    pub sites: HashMap<String, SiteSettings>,
    /// Recent downloads, oldest first (capped).
    pub downloads: Vec<DownloadRecord>,
    /// Keep no history and no favicon cache (an installed web app — see
    /// `webapp`).
    pub history_off: bool,

    // ---- in-memory indexes / bookkeeping (never serialised) ----
    /// Visit count per distinct URL, per profile, kept in step with
    /// `history` so the address-bar suggester never rescans the whole list.
    url_counts: UrlCounts,
    /// `history[history_saved..]` has not been appended to `history.jsonl` yet.
    history_saved: usize,
    /// Lines already on disk were changed (late title, trim, clear): the file
    /// needs a full rewrite. Holds the time it was first flagged.
    history_rewrite_since: Option<Instant>,
}

/// Profile → URL → visits.
type UrlCounts = HashMap<u64, HashMap<String, usize>>;

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Host of an http(s) URL, if any.
pub fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
}

impl Store {
    /// Record a visit of the owner's in `profile`. Skips an immediate
    /// duplicate of its last entry so reloads/redirects don't pile up, visits
    /// of a profile that is being deleted, and pages a site made up (nothing
    /// leads back).
    pub fn record_visit(&mut self, profile: u64, url: &str, title: &str) {
        self.record_address(profile, url, title);
        self.owner_visit(profile, url);
    }

    /// The same for an address a tab went to, whoever's doing it was: it
    /// counts for suggestions only once `owner_visit` says so.
    pub fn record_address(&mut self, profile: u64, url: &str, title: &str) {
        let url = &*plain(url);
        let last = self.history.iter().rfind(|e| e.profile == profile);
        if self.history_off
            || crate::url_util::made_up(url)
            || last.map(|e| e.url.as_str()) == Some(url)
            || !self.profiles.exists(profile)
        {
            return;
        }
        self.history.push(HistoryEntry {
            url: url.to_string(),
            title: title.to_string(),
            ts: now_secs(),
            profile,
            by_page: true,
        });
        if self.history.len() > HISTORY_TRIM_AT {
            let excess = self.history.len() - HISTORY_CAP;
            for e in self.history.drain(..excess) {
                Self::uncount(&mut self.url_counts, &e);
            }
            self.history_saved = self.history_saved.saturating_sub(excess);
            self.flag_rewrite();
        }
    }

    /// `profile`'s last visit to `url` was the owner's doing: it counts.
    /// Returns whether that is news.
    pub fn owner_visit(&mut self, profile: u64, url: &str) -> bool {
        let url = &*plain(url);
        let is_it = |e: &HistoryEntry| e.profile == profile && e.url == url;
        let Some(i) = self.history.iter().rposition(is_it) else {
            return false;
        };
        if !self.history[i].by_page {
            return false;
        }
        self.history[i].by_page = false;
        Self::count(&mut self.url_counts, &self.history[i]);
        if i < self.history_saved {
            self.flag_rewrite();
        }
        true
    }

    fn count(counts: &mut UrlCounts, e: &HistoryEntry) {
        if e.by_page {
            return;
        }
        let urls = counts.entry(e.profile).or_default();
        *urls.entry(e.url.clone()).or_insert(0) += 1;
    }

    fn uncount(counts: &mut UrlCounts, e: &HistoryEntry) {
        if e.by_page {
            return;
        }
        let Some(urls) = counts.get_mut(&e.profile) else {
            return;
        };
        if let Some(c) = urls.get_mut(&e.url) {
            *c -= 1;
            if *c == 0 {
                urls.remove(&e.url);
            }
        }
        if urls.is_empty() {
            counts.remove(&e.profile);
        }
    }

    fn flag_rewrite(&mut self) {
        if self.history_rewrite_since.is_none() {
            self.history_rewrite_since = Some(Instant::now());
        }
    }

    /// Fill in the title of `profile`'s most recent visit to `url` (titles
    /// arrive after the navigation that created the entry). Returns whether
    /// anything changed.
    pub fn set_title_for(&mut self, profile: u64, url: &str, title: &str) -> bool {
        if title.is_empty() {
            return false;
        }
        let is_it = |e: &HistoryEntry| e.profile == profile && e.url == url;
        let Some(i) = self.history.iter().rposition(is_it) else {
            return false;
        };
        if self.history[i].title == title {
            return false;
        }
        self.history[i].title = title.to_string();
        if i < self.history_saved {
            self.flag_rewrite();
        }
        true
    }

    /// Every profile's history ("Clear when Foxlite quits").
    pub fn clear_history(&mut self) {
        self.history.clear();
        self.url_counts.clear();
        self.settings.home_hidden.clear();
        self.history_saved = 0;
        self.last_session.clear();
        self.flag_rewrite();
    }

    /// Is there a visit of the page `key` (`pages_read`) in the history of
    /// `profile`?
    pub fn has_visit(&self, profile: u64, key: u64) -> bool {
        self.history
            .iter()
            .any(|e| e.profile == profile && crate::pages_read::key_of(&e.url) == key)
    }

    /// Remove one visit (url + time) of `profile` — History page ▸ ×.
    pub fn remove_visit(&mut self, profile: u64, url: &str, ts: u64) -> bool {
        let Some(i) = self
            .history
            .iter()
            .rposition(|e| e.profile == profile && e.url == url && e.ts == ts)
        else {
            return false;
        };
        let e = self.history.remove(i);
        Self::uncount(&mut self.url_counts, &e);
        if i < self.history_saved {
            self.history_saved -= 1;
            self.flag_rewrite();
        }
        true
    }

    /// The visit of `url` just recorded in `profile` never came to a page (it
    /// has no title either): forget it. An older one stays.
    pub fn never_opened(&mut self, profile: u64, url: &str) -> bool {
        const JUST: u64 = 120; // (WebKit gives up after a minute)
        let url = &*crate::url_util::plain(url);
        let last = self.history.iter().rfind(|e| e.profile == profile);
        let ts = last
            .filter(|e| e.url == url && e.title.is_empty())
            .map(|e| e.ts)
            .filter(|ts| now_secs().saturating_sub(*ts) < JUST);
        ts.is_some_and(|ts| self.remove_visit(profile, url, ts))
    }

    /// Remove `profile`'s visits at or after `since` (epoch seconds) —
    /// "Clear the last hour / today / …" (0 = all of them). Returns how many
    /// went. (The last session's addresses are history too: they go whatever
    /// the range.)
    pub fn clear_history_since(&mut self, profile: u64, since: u64) -> usize {
        self.last_session.retain(|w| w.profile != profile);
        if since == 0 {
            self.settings.home_hidden.retain(|h| h.profile != profile);
        }
        self.drop_history(|e| e.profile == profile && e.ts >= since)
    }

    /// A deleted profile's history: its visits, and the icons of sites only
    /// it knew.
    pub fn drop_profile_history(&mut self, profile: u64) -> usize {
        let hosts = |s: &Store, own: bool| -> HashSet<String> {
            s.history
                .iter()
                .filter(|e| (e.profile == profile) == own)
                .filter_map(|e| host_of(&e.url))
                .collect()
        };
        let (own, others) = (hosts(self, true), hosts(self, false));
        let bookmarked: HashSet<String> = self
            .bookmarks
            .iter()
            .filter_map(|b| host_of(&b.url))
            .collect();
        self.favicons
            .retain(|h, _| !own.contains(h) || others.contains(h) || bookmarked.contains(h));
        self.clear_history_since(profile, 0)
    }

    /// Visits of profiles that no longer exist (Foxlite was killed while
    /// deleting one): off the disk too.
    fn drop_orphaned_history(&mut self) -> usize {
        let known = self.profiles.clone();
        self.drop_history(|e| !known.exists(e.profile))
    }

    /// Remove the visits `gone` picks, keeping the counts and the
    /// append-only file's bookkeeping right. Returns how many went.
    fn drop_history(&mut self, gone: impl Fn(&HistoryEntry) -> bool) -> usize {
        let before = self.history.len();
        let mut kept = Vec::with_capacity(before);
        let mut saved = 0;
        for (i, e) in std::mem::take(&mut self.history).into_iter().enumerate() {
            if gone(&e) {
                Self::uncount(&mut self.url_counts, &e);
            } else {
                // Still in step with the file, whichever entries went:
                // visits not written yet must be appended later.
                saved += usize::from(i < self.history_saved);
                kept.push(e);
            }
        }
        self.history = kept;
        self.history_saved = saved;
        let removed = before - self.history.len();
        if removed > 0 {
            self.flag_rewrite();
        }
        removed
    }

    /// Merge history from another browser into `profile`: duplicates (same
    /// URL and time) skipped, kept in time order, newest `HISTORY_CAP` kept.
    /// Returns how many entries were added.
    pub fn import_history(&mut self, profile: u64, entries: Vec<HistoryEntry>) -> usize {
        let have: std::collections::HashSet<(String, u64)> = self
            .history
            .iter()
            .filter(|e| e.profile == profile)
            .map(|e| (e.url.clone(), e.ts))
            .collect();
        let before = self.history.len();
        self.history.extend(
            entries
                .into_iter()
                .map(|mut e| {
                    drop_login(&mut e.url);
                    e
                })
                .filter(|e| !e.url.is_empty() && !have.contains(&(e.url.clone(), e.ts)))
                .map(|e| HistoryEntry { profile, ..e }),
        );
        let added = self.history.len() - before;
        if added == 0 {
            return 0;
        }
        self.history.sort_by_key(|e| e.ts);
        if self.history.len() > HISTORY_CAP {
            let excess = self.history.len() - HISTORY_CAP;
            self.history.drain(..excess);
        }
        self.reindex();
        self.flag_rewrite();
        added
    }

    /// Newest-first page of `profile`'s history, optionally filtered by a
    /// case-insensitive substring of URL or title.
    pub fn history_page(
        &self,
        profile: u64,
        offset: usize,
        limit: usize,
        query: &str,
    ) -> HistoryPage {
        let q = query.trim().to_lowercase();
        let matches = |e: &HistoryEntry| {
            e.profile == profile
                && (q.is_empty()
                    || e.url.to_lowercase().contains(&q)
                    || e.title.to_lowercase().contains(&q))
        };
        let mut total = 0;
        let mut entries = Vec::with_capacity(limit.min(500));
        for e in self.history.iter().rev() {
            if !matches(e) {
                continue;
            }
            if total >= offset && entries.len() < limit {
                entries.push(e.clone());
            }
            total += 1;
        }
        let mut favicons = HashMap::new();
        for e in &entries {
            if let Some(h) = host_of(&e.url) {
                if let Some(f) = self.favicons.get(&h) {
                    favicons.entry(h).or_insert_with(|| f.clone());
                }
            }
        }
        HistoryPage {
            entries,
            total,
            favicons,
        }
    }

    /// Inline address-bar completion: the best URL (sans scheme) that starts
    /// with `prefix`, from bookmarks and `profile`'s history — e.g. "git" →
    /// "github.com".
    /// Bookmarks win, then the most-visited URL, then the shortest candidate.
    /// Allocation-free until the winner is chosen.
    pub fn suggest(&self, profile: u64, prefix: &str) -> Option<String> {
        let p = prefix.trim().to_ascii_lowercase();
        if p.len() < 2 || p.contains(char::is_whitespace) {
            return None;
        }
        fn starts_ci(cand: &str, p: &str) -> bool {
            cand.len() > p.len()
                && cand.is_char_boundary(p.len())
                && cand[..p.len()].eq_ignore_ascii_case(p)
        }
        // Candidate strings a user might be typing: "host" and "host/path".
        fn candidates(url: &str) -> (&str, Option<&str>) {
            let bare = url
                .strip_prefix("https://")
                .or_else(|| url.strip_prefix("http://"))
                .unwrap_or(url);
            let bare = bare.strip_prefix("www.").unwrap_or(bare);
            let bare = bare.strip_suffix('/').unwrap_or(bare);
            let host = bare.split('/').next().unwrap_or(bare);
            (host, (host != bare).then_some(bare))
        }
        // score: (is_bookmark, visit_count, -len)
        type Key = (bool, usize, isize);
        let mut found: Vec<(Key, &str, &str)> = Vec::new();
        let marks = self.bookmarks.iter().map(|b| (&*b.url, true, 0));
        let visits = self.url_counts.get(&profile).into_iter().flatten();
        for (url, bm, count) in marks.chain(visits.map(|(u, c)| (&**u, false, *c))) {
            let (host, full) = candidates(url);
            for cand in [Some(host), full].into_iter().flatten() {
                if starts_ci(cand, &p) {
                    found.push(((bm, count, -(cand.len() as isize)), cand, host));
                }
            }
        }
        // A name goes on after one that is whole already (`bank.com` →
        // `bank.com.evil.example`) only by somebody posing as it, and a page
        // can visit itself as often as it likes: such a one is never offered.
        let goes_on = |host: &str, name: &str| {
            starts_ci(host, name) && host.as_bytes().get(name.len()) == Some(&b'.')
        };
        // (Each host once: a site can have thousands of pages here.)
        let hosts: HashSet<&str> = found.iter().map(|(.., host)| *host).collect();
        let posing: HashSet<&str> = hosts
            .iter()
            .copied()
            .filter(|host| {
                p.contains('.') && goes_on(host, &p) || hosts.iter().any(|o| goes_on(host, o))
            })
            .collect();
        found
            .iter()
            .filter(|(.., host)| !posing.contains(host))
            .max_by_key(|(key, ..)| *key)
            .map(|(_, cand, _)| cand.to_string())
    }

    /// Dropdown suggestions for what the user typed (or, for an empty query,
    /// the most recent distinct pages): bookmarks + `profile`'s history,
    /// newest first, de-duplicated by URL. Typed text matches
    /// case-insensitively against URL and title, every
    /// whitespace-separated word must match; candidates
    /// whose host (sans `www.`) starts with the text rank first, then by
    /// visit count, then recency. Past web searches come back as `kind:
    /// "search"` with the search terms in `query`.
    pub fn suggestions(&self, profile: u64, query: &str, limit: usize) -> Vec<Suggestion> {
        let q = query.trim().to_lowercase();
        let words: Vec<&str> = q.split_whitespace().collect();
        let mut seen: HashSet<&str> = HashSet::new();
        let mut out = Vec::new();
        let own = || self.history.iter().rev().filter(|e| e.profile == profile);
        if words.is_empty() {
            for e in own() {
                if seen.insert(e.url.as_str()) {
                    out.push(self.suggestion("history", &e.url, &e.title));
                    if out.len() >= limit {
                        break;
                    }
                }
            }
            return out;
        }
        let matches = |url: &str, title: &str| {
            words
                .iter()
                .all(|w| contains_ci(url, w) || contains_ci(title, w))
        };
        // Rank: host-prefix match (2) > bare-URL prefix (1) > substring (0).
        let prefix_rank = |url: &str| -> u8 {
            let bare = url
                .strip_prefix("https://")
                .or_else(|| url.strip_prefix("http://"))
                .unwrap_or(url);
            let bare = bare.strip_prefix("www.").unwrap_or(bare);
            let host = bare.split('/').next().unwrap_or(bare);
            if starts_with_ci(host, &q) {
                2
            } else if starts_with_ci(bare, &q) {
                1
            } else {
                0
            }
        };
        // Rank borrowed candidates first and build (favicon lookup, search-
        // query parse) only the few rows that are shown: this runs on every
        // keystroke over up to HISTORY_CAP entries while holding the store
        // lock. key: (is_bookmark, prefix_rank, visits, last_visit)
        type Key = (bool, u8, usize, u64);
        let mut cands: Vec<(Key, &'static str, &str, &str)> = Vec::new();
        for b in &self.bookmarks {
            if matches(&b.url, &b.title) && seen.insert(b.url.as_str()) {
                cands.push((
                    (true, prefix_rank(&b.url), 0, 0),
                    "bookmark",
                    &b.url,
                    &b.title,
                ));
            }
        }
        let counts = self.url_counts.get(&profile);
        for e in own() {
            if !seen.contains(e.url.as_str()) && matches(&e.url, &e.title) {
                seen.insert(e.url.as_str());
                // (None: only pages went there, never the owner.)
                let visits = counts.and_then(|c| c.get(&e.url)).copied().unwrap_or(0);
                cands.push((
                    (false, prefix_rank(&e.url), visits, e.ts),
                    "history",
                    &e.url,
                    &e.title,
                ));
            }
        }
        // Stable sort: equal keys keep bookmark-then-newest-first order.
        cands.sort_by_key(|c| std::cmp::Reverse(c.0));
        cands.truncate(limit);
        cands
            .into_iter()
            .map(|(_, kind, url, title)| self.suggestion(kind, url, title))
            .collect()
    }

    fn suggestion(&self, kind: &'static str, url: &str, title: &str) -> Suggestion {
        let favicon = self.favicon_for(url).unwrap_or_default();
        if let Some(query) = crate::url_util::search_query_of(url) {
            return Suggestion {
                kind: "search",
                url: url.to_string(),
                title: query.clone(),
                favicon,
                query,
                tab: None,
                group: None,
            };
        }
        Suggestion {
            kind,
            url: url.to_string(),
            title: title.to_string(),
            favicon,
            query: String::new(),
            tab: None,
            group: None,
        }
    }

    /// (Bookmarks have no logins in their addresses.)
    pub fn is_bookmarked(&self, url: &str) -> bool {
        let url = plain(url);
        self.bookmarks.iter().any(|b| b.url == url)
    }

    /// Bookmark `url` on the bookmarks bar (unless it is bookmarked already).
    pub fn add_bookmark(&mut self, title: &str, url: &str) {
        if !self.is_bookmarked(url) {
            self.add_bookmark_in(title, url, 0);
        }
    }

    /// Remove every bookmark of `url` (the ★ toggle).
    pub fn remove_bookmark(&mut self, url: &str) {
        let url = plain(url);
        self.bookmarks.retain(|b| b.url != url);
    }

    /// Every bookmark with its cached favicon, for the chrome / settings UI.
    pub fn bookmarks_view(&self) -> Vec<BookmarkView> {
        self.bookmarks
            .iter()
            .map(|b| BookmarkView {
                id: b.id,
                title: b.title.clone(),
                url: b.url.clone(),
                favicon: self.favicon_for(&b.url).unwrap_or_default(),
                folder: b.folder,
            })
            .collect()
    }

    /// Saved zoom for a page URL's site, if any.
    pub fn site_zoom(&self, url: &str) -> Option<f64> {
        host_of(url).and_then(|h| self.sites.get(&h)?.zoom)
    }

    /// Cached favicon URL for a page URL's host.
    pub fn favicon_for(&self, url: &str) -> Option<String> {
        host_of(url).and_then(|h| self.favicons.get(&h).cloned())
    }

    /// Remember `icon` (an http(s) URL) for `page_url`'s host. Returns whether
    /// the cache changed. Data URLs and oversized values are not stored.
    pub fn set_favicon(&mut self, page_url: &str, icon: &str) -> bool {
        if self.history_off
            || !(icon.starts_with("http://") || icon.starts_with("https://"))
            || icon.len() > 2048
        {
            return false;
        }
        let Some(host) = host_of(page_url) else {
            return false;
        };
        if self.favicons.get(&host).map(String::as_str) == Some(icon) {
            return false;
        }
        self.favicons.insert(host, icon.to_string());
        if self.favicons.len() > FAVICON_CAP {
            self.prune_favicons();
        }
        true
    }

    /// Keep icons for bookmarked hosts and the most recently visited hosts.
    pub(crate) fn prune_favicons(&mut self) {
        let mut keep: std::collections::HashSet<String> = self
            .bookmarks
            .iter()
            .filter_map(|b| host_of(&b.url))
            .collect();
        for e in self.history.iter().rev() {
            if keep.len() >= FAVICON_CAP / 2 {
                break;
            }
            if let Some(h) = host_of(&e.url) {
                keep.insert(h);
            }
        }
        self.favicons.retain(|h, _| keep.contains(h));
    }

    /// Rebuild the in-memory indexes after (re)loading history.
    fn reindex(&mut self) {
        self.url_counts.clear();
        for e in &self.history {
            Self::count(&mut self.url_counts, e);
        }
        self.history_saved = self.history.len();
        self.history_rewrite_since = None;
    }
}

// ---- persistence ------------------------------------------------------------

/// Which part of the store changed (drives what gets written).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dirty {
    Settings,
    Session,
    History,
    Favicons,
    Downloads,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct SettingsFile {
    settings: Settings,
    bookmarks: Vec<Bookmark>,
    folders: Vec<BookmarkFolder>,
    sites: HashMap<String, SiteSettings>,
    #[serde(skip_serializing_if = "Profiles::is_plain")]
    profiles: Profiles,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct SessionFile {
    windows: Vec<SessionWindow>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    last: Vec<SessionWindow>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    running: bool,
    /// Single-window layout (before multiple windows), read for migration.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tabs: Vec<SessionTab>,
    #[serde(skip_serializing)]
    active: usize,
}

impl SessionFile {
    fn into_windows(self) -> Vec<SessionWindow> {
        if self.windows.is_empty() && !self.tabs.is_empty() {
            return vec![SessionWindow {
                tabs: self.tabs,
                active: self.active,
                frame: None,
                ..Default::default()
            }];
        }
        self.windows
    }
}

/// Legacy single-file layout (pre-split), read once for migration.
#[derive(Deserialize, Default)]
#[serde(default)]
struct LegacyStore {
    settings: Settings,
    bookmarks: Vec<Bookmark>,
    history: Vec<HistoryEntry>,
    session: Vec<SessionTab>,
    session_active: usize,
}

struct Paths {
    /// Where this process reads and writes its data.
    dir: PathBuf,
    /// An installed web app (`webapp`): the browser's own folder, whose
    /// `settings.json` is only ever *read* (theme, blocking, privacy). Every
    /// write goes to `dir`, the app's own folder — the browser's files have
    /// one writer, the browser.
    browser: Option<PathBuf>,
}

/// The browser's own data folder; a headless Foxlite's is a new one
/// (`headless`).
pub fn root_dir(app: &AppHandle) -> Option<PathBuf> {
    crate::headless::folder().or_else(|| owners_dir(app))
}

/// The data folder of the owner's browser. Debug builds for Windows take
/// another from `FOXLITE_DATA_DIR` (on a Mac `HOME` does that), for tests.
pub fn owners_dir(app: &AppHandle) -> Option<PathBuf> {
    #[cfg(all(windows, debug_assertions))]
    if let Some(dir) = scratch_dir() {
        return Some(dir);
    }
    app.path().app_data_dir().ok()
}

#[cfg(all(windows, debug_assertions))]
fn scratch_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("FOXLITE_DATA_DIR")?);
    dir.is_absolute().then_some(dir)
}

/// The home folder a self-test pretends to have.
#[cfg(all(windows, debug_assertions))]
pub fn scratch_home() -> Option<PathBuf> {
    Some(scratch_dir()?.join("home"))
}

/// Where what belongs to this PC only is kept (it doesn't roam with the
/// account): web data and keys.
#[cfg(windows)]
pub fn local_data_dir(app: &AppHandle) -> PathBuf {
    // (An installed site has everything in one folder, and so has a headless
    // Foxlite.)
    if let Some(dir) = crate::webapp::data_dir().or_else(crate::headless::folder) {
        return dir;
    }
    #[cfg(debug_assertions)]
    if let Some(dir) = scratch_dir() {
        return dir.join("local");
    }
    app.path()
        .app_local_data_dir()
        .unwrap_or_else(|_| std::env::temp_dir().join("Foxlite"))
}

impl Paths {
    fn new(app: &AppHandle) -> Option<Self> {
        let own = root_dir(app)?;
        Some(match crate::webapp::data_dir() {
            Some(dir) => Paths {
                dir,
                browser: Some(own),
            },
            None => Paths {
                dir: own,
                browser: None,
            },
        })
    }
    fn settings(&self) -> PathBuf {
        self.dir.join("settings.json")
    }
    fn session(&self) -> PathBuf {
        self.dir.join("session.json")
    }
    fn history(&self) -> PathBuf {
        self.dir.join("history.jsonl")
    }
    fn favicons(&self) -> PathBuf {
        self.dir.join("favicons.json")
    }
    fn downloads(&self) -> PathBuf {
        self.dir.join("downloads.json")
    }
    fn legacy(&self) -> PathBuf {
        self.dir.join("store.json")
    }
    fn wallpaper(&self) -> (PathBuf, PathBuf) {
        (
            self.dir.join("wallpaper.bin"),
            self.dir.join("wallpaper.mime"),
        )
    }
}

/// The folder this process keeps its data in (the browser's app-data
/// folder; an installed web app's own folder in app mode).
pub fn data_dir(app: &AppHandle) -> Option<PathBuf> {
    Paths::new(app).map(|p| p.dir)
}

/// Read a JSON file that belongs to another process (the browser's
/// settings, from a web app): never moves or changes it, whatever it holds.
fn read_json_ro<T: for<'de> Deserialize<'de> + Default>(path: &PathBuf) -> T {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Read + parse a JSON file leniently: a missing file yields the default; a
/// corrupt file is moved aside (`<name>.corrupt-<ts>`) so nothing is lost
/// silently, and the default is used.
fn read_json<T: for<'de> Deserialize<'de> + Default>(path: &PathBuf) -> T {
    let Ok(text) = fs::read_to_string(path) else {
        return T::default();
    };
    match serde_json::from_str::<T>(&text) {
        Ok(v) => v,
        Err(e) => {
            crate::dbg_log!("corrupt {}: {e}", path.display());
            let backup = path.with_extension(format!("corrupt-{}", now_secs()));
            let _ = fs::rename(path, backup);
            T::default()
        }
    }
}

/// Serialize + write atomically (best effort; errors are ignored on purpose so
/// a read-only disk never crashes the browser).
fn write_json<T: Serialize>(path: &PathBuf, value: &T) {
    let Ok(json) = serde_json::to_vec(value) else {
        return;
    };
    write_atomic(path, &json);
}

fn write_atomic(path: &PathBuf, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, bytes).is_ok() {
        let _ = fs::rename(&tmp, path);
    }
}

/// Leave the login in the address `url` out. Was there one?
fn drop_login(url: &mut String) -> bool {
    match plain(url) {
        std::borrow::Cow::Owned(plain) => {
            *url = plain;
            true
        }
        std::borrow::Cow::Borrowed(_) => false,
    }
}

impl Store {
    /// Earlier versions kept logins that were part of an address: take them
    /// out. Returns the parts that had any, which must be written again.
    fn drop_logins(&mut self) -> Vec<Dirty> {
        fn any<'a>(urls: impl Iterator<Item = &'a mut String>) -> bool {
            urls.map(drop_login).filter(|had| *had).count() > 0
        }
        let windows = self.session.iter_mut().chain(&mut self.last_session);
        let tabs = windows.flat_map(|w| w.tabs.iter_mut());
        let had = [
            (
                Dirty::History,
                any(self.history.iter_mut().map(|e| &mut e.url)),
            ),
            (
                Dirty::Settings,
                any(self.bookmarks.iter_mut().map(|b| &mut b.url)),
            ),
            (Dirty::Session, any(tabs.map(|t| &mut t.url))),
            (
                Dirty::Downloads,
                any(self.downloads.iter_mut().map(|d| &mut d.url)),
            ),
            (Dirty::Favicons, any(self.favicons.values_mut())),
        ];
        had.into_iter()
            .filter(|(_, had)| *had)
            .map(|(d, _)| d)
            .collect()
    }

    fn session_file(&self) -> SessionFile {
        SessionFile {
            windows: self.session.clone(),
            last: self.last_session.clone(),
            running: self.running,
            ..Default::default()
        }
    }

    /// Write what [`Self::drop_logins`] cleaned back to its file in `dir`,
    /// before the saver is up. (History and settings are the caller's.)
    fn write_cleaned(&self, dir: &std::path::Path, part: Dirty) {
        match part {
            Dirty::Session => write_json(&dir.join("session.json"), &self.session_file()),
            Dirty::Downloads => write_json(&dir.join("downloads.json"), &self.downloads),
            Dirty::Favicons => write_json(&dir.join("favicons.json"), &self.favicons),
            Dirty::History | Dirty::Settings => {}
        }
    }
}

fn read_history(path: &PathBuf) -> Vec<HistoryEntry> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut v: Vec<HistoryEntry> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    if v.len() > HISTORY_CAP {
        let excess = v.len() - HISTORY_CAP;
        v.drain(..excess);
    }
    v
}

fn history_lines(entries: &[HistoryEntry]) -> Vec<u8> {
    let mut out = Vec::with_capacity(entries.len() * 128);
    for e in entries {
        if let Ok(line) = serde_json::to_vec(e) {
            out.extend_from_slice(&line);
            out.push(b'\n');
        }
    }
    out
}

/// Load the store from disk, falling back to defaults if missing or unreadable.
/// Migrates the legacy single `store.json` (and a wallpaper embedded as a data
/// URL) on first run. Returns the store and whether settings were migrated
/// (so the caller can persist them once the saver is up).
pub fn load(app: &AppHandle) -> (Store, bool) {
    if crate::headless::active() {
        let store = Store {
            settings: crate::headless::settings(),
            history_off: true,
            ..Default::default()
        };
        return (store, false);
    }
    let Some(paths) = Paths::new(app) else {
        return (Store::default(), false);
    };
    if let Some(browser) = &paths.browser {
        let mut store = load_app_mode(&paths.dir, browser);
        crate::webapp::adjust_settings(&mut store.settings);
        return (store, false);
    }
    let mut store = Store::default();
    let mut migrated = false;

    let legacy_path = paths.legacy();
    let new_here = !paths.settings().exists() && !legacy_path.exists();
    if !paths.settings().exists() && legacy_path.exists() {
        let old: LegacyStore = read_json(&legacy_path);
        store.settings = old.settings;
        store.bookmarks = old.bookmarks;
        store.history = old.history;
        store.session = SessionFile {
            tabs: old.session,
            active: old.session_active,
            ..Default::default()
        }
        .into_windows();
        store.drop_logins();
        store.reindex();
        // Write the new layout now, then keep the old file as a backup.
        write_json(
            &paths.settings(),
            &SettingsFile {
                settings: store.settings.clone(),
                bookmarks: store.bookmarks.clone(),
                ..Default::default()
            },
        );
        write_json(
            &paths.session(),
            &SessionFile {
                windows: store.session.clone(),
                ..Default::default()
            },
        );
        write_atomic(&paths.history(), &history_lines(&store.history));
        let _ = fs::rename(&legacy_path, paths.dir.join("store.json.migrated"));
    } else {
        let sf: SettingsFile = read_json(&paths.settings());
        store.settings = sf.settings;
        store.bookmarks = sf.bookmarks;
        store.folders = sf.folders;
        store.sites = sf.sites;
        store.profiles = sf.profiles;
        let mut ss: SessionFile = read_json(&paths.session());
        store.last_session = std::mem::take(&mut ss.last);
        store.running = ss.running;
        store.crashed = ss.running;
        store.session = ss.into_windows();
        store.history = read_history(&paths.history());
        store.favicons = read_json(&paths.favicons());
        store.downloads = read_json(&paths.downloads());
        let cleaned = store.drop_logins();
        store.reindex();
        for part in cleaned {
            match part {
                Dirty::History => store.flag_rewrite(),
                Dirty::Settings => migrated = true,
                part => store.write_cleaned(&paths.dir, part),
            }
        }
        // (Not when the settings were corrupt and moved aside: the profile
        // list may yet be recovered from there.)
        if paths.settings().exists() {
            store.drop_orphaned_history();
        }
    }

    // Bookmarks from before folders: give them ids (they sit on the bar).
    if store.bookmarks.iter().any(|b| b.id == 0) {
        let first = store.next_bookmark_id();
        let unnumbered = store.bookmarks.iter_mut().filter(|b| b.id == 0);
        for (id, b) in (first..).zip(unnumbered) {
            b.id = id;
        }
        migrated = true;
    }

    // Vertical tabs → the sidebar layout.
    if store.settings.migrate_layout() {
        migrated = true;
    }
    // The home page's old background → the glass (Windows).
    if store.settings.migrate_home() {
        migrated = true;
    }
    if store.settings.migrate_palette() {
        migrated = true;
    }
    if store.settings.migrate_accent() {
        migrated = true;
    }
    // The "Safari" choice of before is what Default sends now, up to date.
    if store.settings.user_agent == crate::user_agent::OLD_SAFARI {
        store.settings.user_agent.clear();
        migrated = true;
    }
    // Migrate an old store that embedded the uploaded wallpaper as a data URL.
    if store.settings.wallpaper.kind == "image"
        && store.settings.wallpaper.value.starts_with("data:")
    {
        let data_url = std::mem::take(&mut store.settings.wallpaper.value);
        store.settings.wallpaper = match save_wallpaper_image(app, &data_url) {
            Some(version) => Wallpaper {
                kind: "image".into(),
                value: version,
            },
            None => Wallpaper::default(),
        };
        migrated = true;
    }
    store.fresh = new_here;
    (store, migrated)
}

/// An installed web app's store: the browser's settings (read-only — a
/// corrupt or missing file just means defaults, and is left alone), plus
/// the app's own site permissions / zoom, window frame and downloads from
/// its own folder `dir`. No history, no favicon cache, no bookmarks.
fn load_app_mode(dir: &std::path::Path, browser: &std::path::Path) -> Store {
    let own = |name: &str| dir.join(name);
    let browser_settings: SettingsFile = read_json_ro(&browser.join("settings.json"));
    let own_settings: SettingsFile = read_json(&own("settings.json"));
    let session: SessionFile = read_json(&own("session.json"));
    let mut store = Store {
        settings: browser_settings.settings,
        sites: own_settings.sites,
        session: session.into_windows(),
        downloads: read_json(&own("downloads.json")),
        history_off: true,
        ..Default::default()
    };
    for part in store.drop_logins() {
        store.write_cleaned(dir, part);
    }
    store.reindex();
    store
}

/// Lock the managed store (poison-tolerant, see `state::lock`).
pub fn lock(app: &AppHandle) -> MutexGuard<'_, Store> {
    app.state::<Mutex<Store>>()
        .inner()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

// ---- uploaded wallpaper -----------------------------------------------------

/// Raster image types we accept for an uploaded wallpaper. SVG is deliberately
/// excluded: it can carry scripts, and `wallpaper://` counts as a local origin.
const WALLPAPER_MIMES: [&str; 5] = [
    "image/png",
    "image/jpeg",
    "image/webp",
    "image/gif",
    "image/avif",
];

/// Decode a `data:<mime>;base64,<payload>` URL and write it to disk. Returns
/// the new version tag (used for cache-busting) on success.
pub fn save_wallpaper_image(app: &AppHandle, data_url: &str) -> Option<String> {
    use base64::Engine;
    let rest = data_url.strip_prefix("data:")?;
    let (header, payload) = rest.split_once(',')?;
    if !header.contains(";base64") {
        return None;
    }
    let mime = header
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !WALLPAPER_MIMES.contains(&mime.as_str()) {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload.trim())
        .ok()?;
    let (bin, meta) = Paths::new(app)?.wallpaper();
    if let Some(parent) = bin.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(&bin, &bytes).ok()?;
    fs::write(&meta, &mime).ok()?;
    Some(now_secs().to_string())
}

/// The uploaded wallpaper as (mime, bytes), if any. The mime is re-validated
/// against the allow-list so a hand-edited file can't smuggle in another type.
pub fn load_wallpaper_image(app: &AppHandle) -> Option<(String, Vec<u8>)> {
    let (bin, meta) = Paths::new(app)?.wallpaper();
    let bytes = fs::read(bin).ok()?;
    let mime = fs::read_to_string(meta).unwrap_or_else(|_| "image/png".into());
    let mime = if WALLPAPER_MIMES.contains(&mime.as_str()) {
        mime
    } else {
        "image/png".into()
    };
    Some((mime, bytes))
}

// ---- background saver -------------------------------------------------------

#[derive(Default)]
struct Pending {
    /// When each kind was first dirtied (None = clean).
    settings: Option<Instant>,
    session: Option<Instant>,
    history: Option<Instant>,
    favicons: Option<Instant>,
    downloads: Option<Instant>,
}

impl Pending {
    fn slot(&mut self, kind: Dirty) -> &mut Option<Instant> {
        match kind {
            Dirty::Settings => &mut self.settings,
            Dirty::Session => &mut self.session,
            Dirty::History => &mut self.history,
            Dirty::Favicons => &mut self.favicons,
            Dirty::Downloads => &mut self.downloads,
        }
    }
}

/// Dirty flags + wake-up for the background saver.
pub struct Saver {
    pending: Mutex<Pending>,
    cv: Condvar,
}

fn debounce(kind: Dirty) -> Duration {
    match kind {
        Dirty::Settings => DEBOUNCE_SETTINGS,
        Dirty::Session => DEBOUNCE_SESSION,
        Dirty::History => DEBOUNCE_HISTORY,
        Dirty::Favicons => DEBOUNCE_FAVICONS,
        Dirty::Downloads => DEBOUNCE_SETTINGS,
    }
}

/// A periodic job run on the housekeeping thread: (interval, callback).
pub type Tick = (Duration, fn(&AppHandle));

const KINDS: [Dirty; 5] = [
    Dirty::Settings,
    Dirty::Session,
    Dirty::History,
    Dirty::Favicons,
    Dirty::Downloads,
];

/// Start the housekeeping thread. Call once from `setup`. `tick` runs
/// `on_tick` at the given interval on this thread (it should hop to the main
/// thread itself if it needs to touch webviews).
pub fn start_saver(app: &AppHandle, tick: Option<Tick>) {
    let saver = Arc::new(Saver {
        pending: Mutex::new(Pending::default()),
        cv: Condvar::new(),
    });
    app.manage(saver.clone());
    let app = app.clone();
    std::thread::Builder::new()
        .name("foxlite-housekeeping".into())
        .spawn(move || {
            let mut next_tick = tick.map(|(every, _)| Instant::now() + every);
            loop {
                // Decide what's due, or how long to sleep.
                let due: Vec<Dirty> = {
                    let mut p = saver.pending.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        let now = Instant::now();
                        let mut deadline: Option<Instant> = next_tick;
                        let mut due = Vec::new();
                        for kind in KINDS {
                            if let Some(since) = *p.slot(kind) {
                                let at = since + debounce(kind);
                                if at <= now {
                                    due.push(kind);
                                } else {
                                    deadline = Some(deadline.map_or(at, |d| d.min(at)));
                                }
                            }
                        }
                        if !due.is_empty() {
                            for k in &due {
                                *p.slot(*k) = None;
                            }
                            break due;
                        }
                        match deadline {
                            Some(d) if d > now => {
                                p = saver
                                    .cv
                                    .wait_timeout(p, d - now)
                                    .unwrap_or_else(|e| e.into_inner())
                                    .0;
                            }
                            Some(_) => {} // a tick is due; fall through and loop again
                            None => {
                                p = saver.cv.wait(p).unwrap_or_else(|e| e.into_inner());
                            }
                        }
                        // Periodic tick (memory saver etc.).
                        if let (Some(t), Some((every, f))) = (next_tick, tick) {
                            if Instant::now() >= t {
                                next_tick = Some(Instant::now() + every);
                                drop(p);
                                f(&app);
                                p = saver.pending.lock().unwrap_or_else(|e| e.into_inner());
                            }
                        }
                    }
                };
                for kind in due {
                    write_kind(&app, kind, false);
                }
            }
        })
        .ok();
}

/// Mark part of the store as changed; it will be written shortly in the
/// background.
pub fn touch(app: &AppHandle, kind: Dirty) {
    if let Some(saver) = app.try_state::<Arc<Saver>>() {
        let mut p = saver.pending.lock().unwrap_or_else(|e| e.into_inner());
        let slot = p.slot(kind);
        if slot.is_none() {
            *slot = Some(Instant::now());
        }
        saver.cv.notify_one();
    } else {
        write_kind(app, kind, true);
    }
}

/// Write everything that is dirty, synchronously (used on exit). Idempotent.
pub fn flush(app: &AppHandle) {
    let due: Vec<Dirty> = match app.try_state::<Arc<Saver>>() {
        Some(saver) => {
            let mut p = saver.pending.lock().unwrap_or_else(|e| e.into_inner());
            let due: Vec<Dirty> = KINDS
                .iter()
                .copied()
                .filter(|k| p.slot(*k).is_some())
                .collect();
            for k in &due {
                *p.slot(*k) = None;
            }
            due
        }
        None => KINDS.to_vec(),
    };
    // A pending history compaction must land too, even if no visit is dirty.
    let needs_history_rewrite = app
        .try_state::<Mutex<Store>>()
        .map(|s| {
            s.lock()
                .unwrap_or_else(|e| e.into_inner())
                .history_rewrite_since
                .is_some()
        })
        .unwrap_or(false);
    for kind in due {
        write_kind(app, kind, true);
    }
    if needs_history_rewrite {
        write_kind(app, Dirty::History, true);
    }
}

/// Serialise (outside the store lock) and write one part of the store.
fn write_kind(app: &AppHandle, kind: Dirty, force_rewrite: bool) {
    // (Nobody would read it.)
    if crate::headless::active() {
        return;
    }
    let Some(paths) = Paths::new(app) else {
        return;
    };
    let Some(store) = app.try_state::<Mutex<Store>>() else {
        return;
    };
    if paths.browser.is_some() {
        // A web app: no history or favicon cache at all, and its settings
        // file holds only what is its own (site permissions, zoom).
        match kind {
            Dirty::History | Dirty::Favicons => return,
            Dirty::Settings => {
                let sites = store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .sites
                    .clone();
                write_json(&paths.settings(), &serde_json::json!({ "sites": sites }));
                return;
            }
            Dirty::Session | Dirty::Downloads => {}
        }
    }
    match kind {
        Dirty::Settings => {
            let file = {
                let s = store.lock().unwrap_or_else(|e| e.into_inner());
                SettingsFile {
                    settings: s.settings.clone(),
                    bookmarks: s.bookmarks.clone(),
                    folders: s.folders.clone(),
                    sites: s.sites.clone(),
                    profiles: s.profiles.clone(),
                }
            };
            write_json(&paths.settings(), &file);
        }
        Dirty::Session => {
            let file = store
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .session_file();
            write_json(&paths.session(), &file);
        }
        Dirty::Downloads => {
            let list = saved_downloads(&store.lock().unwrap_or_else(|e| e.into_inner()).downloads);
            write_json(&paths.downloads(), &list);
        }
        Dirty::Favicons => {
            let map = store
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .favicons
                .clone();
            write_json(&paths.favicons(), &map);
        }
        Dirty::History => {
            // Either append the new tail, or (rarely) compact the whole file.
            enum Job {
                Append(Vec<HistoryEntry>),
                Rewrite(Vec<HistoryEntry>),
                Nothing,
            }
            let job = {
                let mut s = store.lock().unwrap_or_else(|e| e.into_inner());
                let rewrite_due = match s.history_rewrite_since {
                    Some(t) => force_rewrite || t.elapsed() >= HISTORY_REWRITE_DELAY,
                    None => false,
                };
                if rewrite_due {
                    s.history_rewrite_since = None;
                    s.history_saved = s.history.len();
                    Job::Rewrite(s.history.clone())
                } else if s.history_saved < s.history.len() {
                    let tail = s.history[s.history_saved..].to_vec();
                    s.history_saved = s.history.len();
                    if s.history_rewrite_since.is_some() {
                        // Keep the compaction pending for later.
                        touch(app, Dirty::History);
                    }
                    Job::Append(tail)
                } else {
                    if s.history_rewrite_since.is_some() {
                        touch(app, Dirty::History);
                    }
                    Job::Nothing
                }
            };
            match job {
                Job::Append(tail) => {
                    let path = paths.history();
                    if let Some(parent) = path.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path)
                    {
                        let _ = f.write_all(&history_lines(&tail));
                    }
                }
                Job::Rewrite(all) => write_atomic(&paths.history(), &history_lines(&all)),
                Job::Nothing => {}
            }
        }
    }
}

/// Case-insensitive `haystack.contains(needle)` for an already-lowercased
/// `needle`, without allocating for ASCII text (nearly every URL and most
/// titles); other text falls back to a lowercased copy.
fn contains_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle.is_ascii() {
        let (h, n) = (haystack.as_bytes(), needle.as_bytes());
        return h.len() >= n.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    haystack.to_lowercase().contains(needle)
}

/// Case-insensitive `haystack.starts_with(prefix)` for a lowercased `prefix`.
fn starts_with_ci(haystack: &str, prefix: &str) -> bool {
    if haystack.is_ascii() && prefix.is_ascii() {
        return haystack.len() >= prefix.len()
            && haystack.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes());
    }
    haystack.to_lowercase().starts_with(prefix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_from_before_blocklist_updates_turn_them_on() {
        let s: Settings = serde_json::from_str(r#"{"block_ads":false}"#).unwrap();
        assert!(s.update_blocklists && !s.block_ads);
        let s: Settings = serde_json::from_str(r#"{"update_blocklists":false}"#).unwrap();
        assert!(!s.update_blocklists);
    }

    #[test]
    fn private_downloads_are_never_written() {
        let mk = |id, private| DownloadRecord {
            id,
            url: format!("https://example.com/{id}.zip"),
            private,
            ..Default::default()
        };
        let list = vec![mk(1, false), mk(2, true), mk(3, false)];
        let saved = saved_downloads(&list);
        assert_eq!(saved.iter().map(|d| d.id).collect::<Vec<_>>(), vec![1, 3]);
        // Even serialised on their own, the flag isn't in the file (so a
        // record read back is never "private").
        let json = serde_json::to_string(&list[1]).unwrap();
        assert!(!json.contains("private"));
    }

    fn store_with(urls: &[&str]) -> Store {
        let mut s = Store::default();
        for u in urls {
            s.record_visit(0, u, "");
        }
        s
    }

    #[test]
    fn suggest_prefers_bookmarks_then_count_then_shortest() {
        let mut s = store_with(&[
            "https://github.com/a",
            "https://gitlab.com/",
            "https://github.com/a",
            "https://www.giant.example/x/y",
        ]);
        assert_eq!(s.suggest(0, "git").as_deref(), Some("github.com"));
        s.add_bookmark("GitLab", "https://gitlab.com/");
        assert_eq!(s.suggest(0, "git").as_deref(), Some("gitlab.com"));
        assert_eq!(s.suggest(0, "gia").as_deref(), Some("giant.example"));
        assert_eq!(
            s.suggest(0, "giant.example/").as_deref(),
            Some("giant.example/x/y")
        );
        assert_eq!(s.suggest(0, "g"), None);
        assert_eq!(s.suggest(0, "GITH").as_deref(), Some("github.com"));
    }

    #[test]
    fn suggestions_recent_then_ranked() {
        let mut s = store_with(&[
            "https://github.com/a",
            "https://duckduckgo.com/?q=rust+lang",
            "https://gitlab.com/",
            "https://github.com/a",
            "https://news.example/git-story",
        ]);
        s.set_title_for(0, "https://news.example/git-story", "A story about git");
        // Empty query: newest first, de-duplicated.
        let recent = s.suggestions(0, "", 10);
        assert_eq!(
            recent.iter().map(|x| x.url.as_str()).collect::<Vec<_>>(),
            [
                "https://news.example/git-story",
                "https://github.com/a",
                "https://gitlab.com/",
                "https://duckduckgo.com/?q=rust+lang",
            ]
        );
        assert_eq!(recent[3].kind, "search");
        assert_eq!(recent[3].query, "rust lang");
        assert_eq!(recent[3].title, "rust lang");
        assert_eq!(s.suggestions(0, "", 2).len(), 2);
        // Typed: host-prefix matches first (github: 2 visits beats gitlab),
        // then the title-only match.
        let git = s.suggestions(0, "git", 10);
        assert_eq!(
            git.iter().map(|x| x.url.as_str()).collect::<Vec<_>>(),
            [
                "https://github.com/a",
                "https://gitlab.com/",
                "https://news.example/git-story",
            ]
        );
        // Bookmarks win; multi-word matches need every word.
        s.add_bookmark("GitLab", "https://gitlab.com/");
        assert_eq!(s.suggestions(0, "git", 10)[0].kind, "bookmark");
        assert_eq!(s.suggestions(0, "story git", 10).len(), 1);
        assert!(s.suggestions(0, "zzz", 10).is_empty());
    }

    #[test]
    fn a_name_is_not_completed_to_one_posing_as_it() {
        let mut s = store_with(&["https://bank.com/", "https://sub.bank.com/"]);
        // A page changing its address back and forth: as many visits as it
        // likes.
        for i in 0..200 {
            s.record_visit(0, &format!("https://bank.com.evil.example/?{}", i % 2), "");
        }
        assert_eq!(s.suggest(0, "ba").as_deref(), Some("bank.com"));
        assert_eq!(s.suggest(0, "bank.co").as_deref(), Some("bank.com"));
        assert_eq!(s.suggest(0, "bank.com"), None);
        // Not visited before: typed out, it stays what was typed.
        s.record_visit(0, "https://shop.com.evil.example/", "");
        assert_eq!(s.suggest(0, "shop.com"), None);
        assert_eq!(s.suggest(0, "sub.b").as_deref(), Some("sub.bank.com"));
    }

    #[test]
    fn only_the_owners_visits_count() {
        let mut s = store_with(&["https://bank.com/", "https://sub.bank.com/"]);
        let evil = "https://bankers.example/";
        // Opened by the owner once, then a script at work.
        s.record_address(0, evil, "");
        assert!(s.owner_visit(0, evil));
        assert!(!s.owner_visit(0, evil), "once a visit");
        for i in 0..200 {
            s.record_address(0, &format!("{evil}{}", i % 2), "bank.com");
        }
        assert_eq!(s.history.len(), 203, "it is all history");
        assert_eq!(s.url_counts[&0].get(evil), Some(&1));
        assert_eq!(s.url_counts[&0].get(&format!("{evil}1")), None);
        s.record_visit(0, "https://bank.com/", "");
        assert_eq!(s.suggest(0, "ba").as_deref(), Some("bank.com"));
        assert_eq!(s.suggest(0, "bankers.example/1"), None);
        // Still found, after what the owner went to.
        let found = s.suggestions(0, "bank", 10);
        assert_eq!(found[0].url, "https://bank.com/");
        assert_eq!(found.len(), 5);
        // Taken out of the count only if it was in it, and kept on disk.
        let last = s.history.iter().rposition(|e| e.by_page).unwrap();
        let (url, ts) = (s.history[last].url.clone(), s.history[last].ts);
        assert!(s.remove_visit(0, &url, ts));
        let lines = history_lines(&s.history);
        let lines = String::from_utf8(lines).unwrap();
        assert!(lines.contains(r#""by_page":true"#));
        assert!(!lines.lines().next().unwrap().contains("by_page"));
        let before = s.url_counts.clone();
        s.history = lines
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        s.reindex();
        assert_eq!(s.url_counts, before);
        // A line from before the mark counts as it did.
        let old: HistoryEntry =
            serde_json::from_str(r#"{"url":"https://a.com/","title":"","ts":1}"#).unwrap();
        assert!(!old.by_page);
    }

    #[test]
    fn record_visit_dedups_and_counts() {
        let mut s = store_with(&[
            "https://a.com/",
            "https://a.com/",
            "https://b.com/",
            "https://a.com/",
        ]);
        assert_eq!(s.history.len(), 3);
        assert_eq!(s.url_counts[&0]["https://a.com/"], 2);
        assert!(s.set_title_for(0, "https://a.com/", "A"));
        assert_eq!(s.history[2].title, "A");
        assert!(s.history_rewrite_since.is_none()); // unsaved entries: no rewrite
        s.history_saved = 3;
        assert!(s.set_title_for(0, "https://b.com/", "B"));
        assert!(s.history_rewrite_since.is_some());
    }

    #[test]
    fn history_page_filters_and_pages() {
        let s = store_with(&["https://a.com/1", "https://b.com/2", "https://a.com/3"]);
        let p = s.history_page(0, 0, 2, "");
        assert_eq!(p.total, 3);
        assert_eq!(p.entries[0].url, "https://a.com/3");
        let p = s.history_page(0, 1, 10, "A.COM");
        assert_eq!(p.total, 2);
        assert_eq!(p.entries.len(), 1);
        assert_eq!(p.entries[0].url, "https://a.com/1");
    }

    #[test]
    fn favicons_are_http_only_and_capped() {
        let mut s = Store::default();
        assert!(s.set_favicon("https://a.com/x", "https://a.com/favicon.ico"));
        assert!(!s.set_favicon("https://a.com/x", "https://a.com/favicon.ico"));
        assert!(!s.set_favicon("https://a.com/x", "data:image/png;base64,AAAA"));
        assert_eq!(
            s.favicon_for("https://a.com/other").as_deref(),
            Some("https://a.com/favicon.ico")
        );
        for i in 0..FAVICON_CAP + 10 {
            s.set_favicon(
                &format!("https://h{i}.com/"),
                &format!("https://h{i}.com/i.ico"),
            );
        }
        assert!(s.favicons.len() <= FAVICON_CAP);
    }

    #[test]
    fn wallpaper_mime_allowlist() {
        assert!(WALLPAPER_MIMES.contains(&"image/png"));
        assert!(!WALLPAPER_MIMES.contains(&"image/svg+xml"));
    }

    #[test]
    fn case_insensitive_matching() {
        assert!(contains_ci("https://GitHub.com/rust-lang", "github"));
        assert!(contains_ci("Rust Programming", "prog"));
        assert!(!contains_ci("abc", "abcd"));
        assert!(contains_ci("anything", ""));
        assert!(contains_ci("Ünïcode Straße", "straße")); // non-ASCII fallback
        assert!(starts_with_ci("GitHub.com", "git"));
        assert!(!starts_with_ci("gi", "git"));
        assert!(starts_with_ci("Élan.fr", "él"));
    }

    #[test]
    fn single_window_session_migrates() {
        let old = r#"{"tabs":[{"url":"https://a.com/","title":"A","page":""}],"active":0}"#;
        let f: SessionFile = serde_json::from_str(old).unwrap();
        let w = f.into_windows();
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].tabs[0].url, "https://a.com/");
        assert!(w[0].frame.is_none());
        let saved = serde_json::to_string(&SessionFile {
            windows: w,
            ..Default::default()
        })
        .unwrap();
        let v: serde_json::Value = serde_json::from_str(&saved).unwrap();
        assert!(v.get("tabs").is_none(), "old layout is not written back");
        let back: SessionFile = serde_json::from_str(&saved).unwrap();
        assert_eq!(back.into_windows().len(), 1);
    }

    #[test]
    fn the_session_before_is_kept_apart_until_its_history_goes() {
        let of = |profile| SessionWindow {
            tabs: vec![SessionTab {
                url: "https://a.example/".into(),
                ..Default::default()
            }],
            profile,
            ..Default::default()
        };
        let mut s = Store {
            last_session: vec![of(0), of(7)],
            running: true,
            ..Default::default()
        };
        let saved = serde_json::to_string(&s.session_file()).unwrap();
        let back: SessionFile = serde_json::from_str(&saved).unwrap();
        assert!(back.running && back.last == s.last_session);
        assert!(back.into_windows().is_empty(), "not open now");
        s.clear_history_since(7, 100);
        assert_eq!(s.last_session.len(), 1, "only that profile's");
        s.clear_history();
        assert!(s.last_session.is_empty());
    }

    #[test]
    fn an_address_that_never_opened_is_no_visit() {
        let mut s = Store::default();
        let (good, typo) = ("https://example.com/", "https://exmaple.com/");
        s.record_visit(0, good, "");
        assert!(s.set_title_for(0, good, "Example"));
        assert!(!s.never_opened(0, good), "it was there once");
        s.record_visit(0, typo, "");
        assert!(!s.never_opened(0, good), "not the last one");
        assert!(s.never_opened(0, typo) && !s.never_opened(0, typo));
        assert_eq!(s.history.len(), 1);
        // Not one from long ago that never got a title.
        s.record_visit(0, typo, "");
        s.history[1].ts -= 1000;
        assert!(!s.never_opened(0, typo));
    }

    #[test]
    fn history_entries_and_ranges_can_be_removed() {
        let mut s = Store::default();
        for (i, url) in ["https://a.com/", "https://b.com/", "https://a.com/x"]
            .iter()
            .enumerate()
        {
            s.history.push(HistoryEntry {
                url: url.to_string(),
                title: String::new(),
                ts: 100 + i as u64 * 100,
                profile: 0,
                by_page: false,
            });
        }
        s.reindex();
        assert!(s.remove_visit(0, "https://b.com/", 200));
        assert!(!s.remove_visit(0, "https://b.com/", 200));
        assert!(
            s.history_rewrite_since.is_some(),
            "on-disk lines changed → rewrite"
        );
        assert_eq!(s.clear_history_since(0, 250), 1); // a.com/x at 300
        assert_eq!(s.history.len(), 1);
        assert_eq!(s.url_counts[&0].get("https://a.com/x"), None);
        assert_eq!(s.url_counts[&0].get("https://a.com/"), Some(&1));
    }

    const WORK: u64 = 7;

    /// A store with a second profile and visits in both, one address in
    /// each.
    fn two_profiles() -> Store {
        let mut s = Store::default();
        s.profiles.add("Work", WORK, [7; 16]).unwrap();
        s.record_visit(0, "https://both.example/", "Both");
        s.record_visit(0, "https://home.example/bank", "My bank");
        s.record_visit(WORK, "https://both.example/", "Both");
        s.record_visit(WORK, "https://work.example/wiki", "The wiki");
        s.record_visit(0, "https://home.example/news", "News");
        s
    }

    #[test]
    fn a_profiles_history_never_shows_in_another() {
        let mut s = two_profiles();
        for (own, other) in [(0, "work"), (WORK, "home")] {
            let mine = if own == 0 { "home" } else { "work" };
            // The history page, unfiltered and searched.
            let page = s.history_page(own, 0, 100, "");
            assert_eq!(page.total, page.entries.len());
            assert!(page.entries.iter().all(|e| !e.url.contains(other)));
            assert_eq!(s.history_page(own, 0, 100, other).total, 0);
            assert!(s.history_page(own, 0, 100, mine).total > 0);
            // Suggestions: recent pages, typed text, titles.
            for query in ["", "example", other] {
                let rows = s.suggestions(own, query, 20);
                assert!(rows.iter().all(|r| !r.url.contains(other)), "{query}");
            }
            assert!(!s.suggestions(own, mine, 20).is_empty());
            // Inline completion.
            assert_eq!(s.suggest(own, &other[..3]), None);
            assert_eq!(s.suggest(own, &mine[..3]), Some(format!("{mine}.example")),);
        }
        // Icons only for what the page lists.
        s.set_favicon("https://work.example/", "https://work.example/i.png");
        assert!(s.history_page(0, 0, 100, "").favicons.is_empty());
        assert_eq!(s.history_page(WORK, 0, 100, "").favicons.len(), 1);
        // A profile without visits (or that doesn't exist) sees nothing.
        assert!(s.suggestions(8, "", 20).is_empty());
        assert_eq!(s.history_page(8, 0, 100, "").total, 0);
        // Bookmarks are shared.
        s.add_bookmark("Wiki", "https://work.example/wiki");
        assert_eq!(s.suggest(0, "wor").as_deref(), Some("work.example"));
    }

    #[test]
    fn a_profiles_visits_are_its_own_to_change() {
        let mut s = two_profiles();
        // An immediate repeat is skipped per profile, whatever the others
        // did in between.
        s.record_visit(WORK, "https://work.example/wiki", "");
        assert_eq!(s.history.len(), 5);
        // A late title goes to the profile that visited the page.
        assert!(s.set_title_for(0, "https://both.example/", "Home's title"));
        assert_eq!(s.history[2].title, "Both");
        // Removing and clearing leave the other profile alone.
        let ts = s.history[1].ts;
        assert!(!s.remove_visit(WORK, "https://home.example/bank", ts));
        assert_eq!(s.clear_history_since(0, 0), 3);
        assert_eq!(s.history_page(0, 0, 100, "").total, 0);
        assert_eq!(s.history_page(WORK, 0, 100, "").total, 2);
        assert!(!s.url_counts.contains_key(&0));
        assert_eq!(s.url_counts[&WORK].len(), 2);
        // No visits recorded for a profile that is gone.
        s.profiles.remove(WORK);
        s.record_visit(WORK, "https://late.example/", "");
        assert_eq!(s.history.len(), 2);
        // An import lands in the profile it was asked for in.
        let entry = |url: &str| HistoryEntry {
            url: url.into(),
            ts: 5,
            ..Default::default()
        };
        assert_eq!(s.import_history(0, vec![entry("https://old.example/")]), 1);
        assert_eq!(s.import_history(0, vec![entry("https://old.example/")]), 0);
        assert_eq!(s.history_page(0, 0, 10, "").total, 1);
        // Quitting with "clear history" on clears everyone's.
        s.clear_history();
        assert!(s.history.is_empty() && s.url_counts.is_empty());
    }

    #[test]
    fn clearing_one_profile_keeps_unwritten_visits_of_another() {
        let mut s = two_profiles();
        // Three lines are on disk, two are not: work.example/wiki and
        // home.example/news.
        s.history_saved = 3;
        assert_eq!(s.clear_history_since(0, 0), 3);
        assert_eq!(s.history_saved, 1, "both.example (Work)");
        let tail: Vec<&str> = s.history[s.history_saved..]
            .iter()
            .map(|e| e.url.as_str())
            .collect();
        assert_eq!(tail, ["https://work.example/wiki"], "still to be written");
        assert!(s.history_rewrite_since.is_some());
    }

    #[test]
    fn a_deleted_profile_leaves_no_history() {
        let mut s = two_profiles();
        for host in ["home", "work", "both", "marked"] {
            let url = format!("https://{host}.example/");
            assert!(s.set_favicon(&url, &format!("{url}icon.png")));
        }
        s.record_visit(WORK, "https://marked.example/", "");
        s.add_bookmark("Marked", "https://marked.example/");
        assert_eq!(s.drop_profile_history(WORK), 3);
        assert!(s.history.iter().all(|e| e.profile == 0));
        assert!(!s.url_counts.contains_key(&WORK));
        let mut hosts: Vec<&str> = s.favicons.keys().map(String::as_str).collect();
        hosts.sort();
        assert_eq!(
            hosts,
            ["both.example", "home.example", "marked.example"],
            "only the icon nobody else has a use for went"
        );
        // Killed half-way through a delete: tidied up at the next launch.
        let mut s = two_profiles();
        s.profiles.remove(WORK);
        assert_eq!(s.drop_orphaned_history(), 2);
        assert_eq!(s.history.len(), 3);
    }

    #[test]
    fn history_never_holds_a_login() {
        let mut s = Store::default();
        s.record_visit(0, "https://me:secret@a.example/x", "");
        s.record_visit(0, "https://a.example/x", ""); // the same page
        let entry = |url: &str, ts| HistoryEntry {
            url: url.into(),
            title: String::new(),
            ts,
            profile: 0,
            by_page: false,
        };
        s.import_history(0, vec![entry("http://me:secret@b.example/", 5)]);
        let mut urls: Vec<&str> = s.history.iter().map(|e| e.url.as_str()).collect();
        urls.sort();
        assert_eq!(urls, ["http://b.example/", "https://a.example/x"]);
        // One from before is cleaned when it is read.
        let mut old = entry("https://me:secret@c.example/", 6).url;
        assert!(drop_login(&mut old) && !drop_login(&mut old));
        assert_eq!(old, "https://c.example/");
        // Nothing leads back to a page a site made up.
        let visits = s.history.len();
        s.record_visit(0, "blob:https://a.example/1", "");
        s.record_visit(0, "data:text/html,x", "");
        assert_eq!(s.history.len(), visits);
    }

    #[test]
    fn files_with_logins_in_their_addresses_are_cleaned() {
        let with = "https://me:secret@a.example/x";
        let mut s = Store {
            history: vec![HistoryEntry {
                url: with.into(),
                title: String::new(),
                ts: 1,
                profile: 0,
                by_page: false,
            }],
            bookmarks: vec![Bookmark {
                url: with.into(),
                ..Default::default()
            }],
            downloads: serde_json::from_value(serde_json::json!([{ "id": 1, "url": with }]))
                .unwrap(),
            session: serde_json::from_value(serde_json::json!([{ "tabs": [{ "url": with }] }]))
                .unwrap(),
            last_session: serde_json::from_value(
                serde_json::json!([{ "tabs": [{ "url": with }] }]),
            )
            .unwrap(),
            ..Default::default()
        };
        s.favicons.insert("a.example".into(), format!("{with}.png"));
        let all = [
            Dirty::History,
            Dirty::Settings,
            Dirty::Session,
            Dirty::Downloads,
            Dirty::Favicons,
        ];
        assert_eq!(s.drop_logins(), all);
        let parts = [
            serde_json::to_string(&s.history),
            serde_json::to_string(&s.bookmarks),
            serde_json::to_string(&s.session),
            serde_json::to_string(&s.last_session),
            serde_json::to_string(&s.downloads),
            serde_json::to_string(&s.favicons),
        ];
        for json in parts.map(Result::unwrap) {
            assert!(json.contains("https://a.example/x"), "{json}");
            assert!(!json.contains("secret"), "{json}");
        }
        assert!(s.drop_logins().is_empty(), "written once");
    }

    #[test]
    fn a_bookmark_never_holds_a_login() {
        let (with, without) = ("https://me:secret@a.example/x", "https://a.example/x");
        let mut s = Store::default();
        s.add_bookmark("A", with);
        assert_eq!(s.bookmarks[0].url, without);
        assert!(s.is_bookmarked(with) && s.is_bookmarked(without));
        s.add_bookmark("A", without);
        assert_eq!(s.bookmarks.len(), 1, "the same page");
        let id = s.bookmarks[0].id;
        assert!(s.edit_bookmark(id, "A", with));
        assert_eq!(s.bookmarks[0].url, without);
        s.remove_bookmark(with);
        assert!(s.bookmarks.is_empty());
    }

    #[test]
    fn files_from_before_profiles_load_and_stay_the_same() {
        let text = r#"{"settings":{"theme":"light"},"bookmarks":[],"sites":{}}"#;
        let f: SettingsFile = serde_json::from_str(text).unwrap();
        assert!(f.profiles.is_plain());
        assert!(!serde_json::to_string(&f).unwrap().contains("profiles"));
        // History lines, windows and downloads of the built-in profile are
        // written as they always were…
        let line = r#"{"url":"https://a.com/","title":"A","ts":5}"#;
        let e: HistoryEntry = serde_json::from_str(line).unwrap();
        assert_eq!(e.profile, 0);
        assert_eq!(
            history_lines(std::slice::from_ref(&e)),
            format!("{line}\n").as_bytes()
        );
        for json in [
            serde_json::to_string(&SessionWindow::default()).unwrap(),
            serde_json::to_string(&DownloadRecord::default()).unwrap(),
        ] {
            assert!(!json.contains("profile"), "{json}");
        }
        // …and only another profile's say so.
        let work = HistoryEntry { profile: WORK, ..e };
        let line = String::from_utf8(history_lines(&[work])).unwrap();
        assert!(line.contains(r#""profile":7"#));
        let back: HistoryEntry = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(back.profile, WORK);
        // A broken list costs the profiles, not the settings.
        let text = r#"{"settings":{"theme":"light"},"profiles":[1,2]}"#;
        let f: SettingsFile = serde_json::from_str(text).unwrap();
        assert_eq!(f.settings.theme, "light");
        assert!(f.profiles.is_plain());
    }

    #[test]
    fn old_settings_files_get_privacy_defaults() {
        // A settings.json from before bangs / HTTPS-first / clear-on-exit.
        let old = r#"{"settings":{"theme":"light","search_engine":"google","startup":"restore"},"bookmarks":[]}"#;
        let f: SettingsFile = serde_json::from_str(old).unwrap();
        let s = f.settings;
        assert_eq!(s.theme, "light");
        assert_eq!(s.startup, "restore");
        assert!(s.bangs && s.https_first && s.fingerprint_protection);
        assert!(
            !(s.clear_on_exit_history
                || s.clear_on_exit_cookies
                || s.clear_on_exit_cache
                || s.clear_on_exit_downloads)
        );
        // And the new fields round-trip.
        let s2 = Settings {
            clear_on_exit_cache: true,
            https_first: false,
            ..Default::default()
        };
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s2).unwrap()).unwrap();
        assert!(back == s2);
    }

    #[test]
    fn the_home_page_gets_the_glass_once() {
        let read = |json: &str| serde_json::from_str::<Settings>(json).unwrap();
        // The picture it always had goes; another one stays.
        let mut s = read(r#"{"wallpaper":{"kind":"preset","value":"aurora"}}"#);
        assert!(s.migrate_home());
        assert!(s.wallpaper == Wallpaper::default());
        let mut s = read(r#"{"wallpaper":{"kind":"preset","value":"dusk"}}"#);
        assert!(s.migrate_home() && s.wallpaper.value == "dusk");
        // Chosen again later, it is the owner's.
        s.wallpaper.value = OLD_WALLPAPER.into();
        let mut s = read(&serde_json::to_string(&s).unwrap());
        assert!(!s.migrate_home() && s.wallpaper.value == OLD_WALLPAPER);
        assert!(!Settings::default().migrate_home());
    }

    #[test]
    fn themes_that_are_gone_become_the_nearest() {
        let mut s: Settings = serde_json::from_str(r#"{"palette":"ocean"}"#).unwrap();
        assert!(s.migrate_palette() && s.palette == "midnight");
        assert!(!s.migrate_palette());
        assert!(!Settings::default().migrate_palette());
    }

    #[test]
    fn an_accent_nobody_chose_follows_the_theme() {
        let with = |accent: &str, palette: &str| Settings {
            accent: accent.into(),
            palette: palette.into(),
            ..Default::default()
        };
        for old in ["#D97B32", "#a78bfa"] {
            let mut s = with(old, "foxlite");
            assert!(s.migrate_accent() && s.accent.is_empty() && s.palette == "ink");
            // Chosen from then on, it stays.
            s.palette = "foxlite".into();
            assert!(!s.migrate_accent() && s.palette == "foxlite");
        }
        for mut s in [
            with("#d97b32", "midnight"),
            with("#57c785", "foxlite"),
            Settings::default(),
        ] {
            let before = s.accent.clone();
            assert!(!s.migrate_accent() && s.accent == before);
        }
    }

    #[test]
    fn vertical_tabs_become_the_sidebar_layout() {
        use crate::layout::Layout;
        // Before layouts: `vertical_tabs` only.
        let mut s: Settings = serde_json::from_str(r#"{"vertical_tabs":true}"#).unwrap();
        assert!(s.migrate_layout());
        assert_eq!(s.layout, Layout::Sidebar);
        assert!(!s.migrate_layout(), "once");
        let written = serde_json::to_string(&s).unwrap();
        assert!(
            !written.contains("vertical_tabs"),
            "the old field is never written"
        );
        assert!(written.contains(r#""layout":"sidebar""#));
        // Off, or a file from before either: the standard layout and
        // today's toolbar.
        for old in [r#"{"vertical_tabs":false}"#, r#"{"theme":"light"}"#] {
            let mut s: Settings = serde_json::from_str(old).unwrap();
            assert!(!s.migrate_layout());
            assert_eq!(s.layout, Layout::Standard);
            assert_eq!(s.zen_from, Layout::Standard);
            assert!(!s.sidebar_collapsed);
            assert_eq!(s.toolbar, crate::toolbar::default_items());
        }
        // A layout chosen since wins over a stale flag.
        let mut s: Settings =
            serde_json::from_str(r#"{"layout":"compact","vertical_tabs":true}"#).unwrap();
        s.migrate_layout();
        assert_eq!(s.layout, Layout::Compact);
        // Hand-edited nonsense costs only that field.
        let s: Settings = serde_json::from_str(
            r#"{"theme":"light","layout":"floating","zen_from":7,"toolbar":"all"}"#,
        )
        .unwrap();
        assert_eq!(s.theme, "light");
        assert_eq!((s.layout, s.zen_from), (Layout::Standard, Layout::Standard));
        assert_eq!(s.toolbar, crate::toolbar::default_items());
        // Round trip.
        let s2 = Settings {
            layout: Layout::Zen,
            zen_from: Layout::Sidebar,
            sidebar_collapsed: true,
            toolbar: vec!["home".into(), "address".into(), "print".into()],
            ..Default::default()
        };
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s2).unwrap()).unwrap();
        assert!(back == s2);
    }

    /// A web app reads the browser's settings without touching the file —
    /// even a corrupt one stays exactly where and what it is — and keeps
    /// its own permissions, frame and downloads, with history off.
    #[test]
    fn app_mode_reads_the_browser_and_keeps_its_own() {
        let base = std::env::temp_dir().join(format!(
            "foxlite-store-appmode-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let (browser, own) = (base.join("browser"), base.join("app"));
        fs::create_dir_all(&browser).unwrap();
        fs::create_dir_all(&own).unwrap();
        let browser_file = browser.join("settings.json");
        let text = r#"{"settings":{"theme":"light","block_ads":false},"bookmarks":[{"id":1,"title":"B","url":"https://b.com/","folder":0}],"sites":{"b.com":{"camera":true}}}"#;
        fs::write(&browser_file, text).unwrap();
        fs::write(
            own.join("settings.json"),
            r#"{"sites":{"app.example":{"zoom":1.25}}}"#,
        )
        .unwrap();
        fs::write(
            own.join("session.json"),
            r#"{"windows":[{"tabs":[],"active":0,"frame":{"x":1,"y":2,"w":900,"h":700}}]}"#,
        )
        .unwrap();
        let list = own.join("downloads.json");
        fs::write(&list, r#"[{"id":7,"url":"https://me:secret@a.example/f"}]"#).unwrap();
        let mut s = load_app_mode(&own, &browser);
        assert_eq!(s.downloads[0].url, "https://a.example/f");
        // An address with a login in it is out of the file at once, too.
        let written: Vec<DownloadRecord> = read_json(&list);
        assert_eq!(written, s.downloads);
        assert_eq!(s.settings.theme, "light");
        assert!(!s.settings.block_ads);
        assert!(s.bookmarks.is_empty(), "no bookmarks in an app");
        assert!(s.sites.contains_key("app.example") && !s.sites.contains_key("b.com"));
        assert_eq!(s.session[0].frame.unwrap().w, 900.0);
        assert!(s.history_off);
        s.record_visit(0, "https://app.example/", "x");
        assert!(s.history.is_empty(), "no history");
        assert!(!s.set_favicon("https://app.example/", "https://app.example/f.ico"));
        assert_eq!(fs::read_to_string(&browser_file).unwrap(), text);
        // A corrupt browser file: defaults, and the file stays put.
        fs::write(&browser_file, "{ not json").unwrap();
        let s = load_app_mode(&own, &browser);
        assert_eq!(s.settings.theme, Settings::default().theme);
        assert_eq!(fs::read_to_string(&browser_file).unwrap(), "{ not json");
        assert_eq!(
            fs::read_dir(&browser).unwrap().count(),
            1,
            "nothing moved aside"
        );
        let _ = fs::remove_dir_all(base);
    }
}
