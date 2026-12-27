//! Pure browser state — the tabs and which one is active. No Tauri types here
//! beyond the `lock` accessor, so the model stays simple and easy to test.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

use serde::Serialize;
use tauri::{AppHandle, Manager};

/// One open tab. The page itself lives in a Tauri webview labelled `tab-{id}`
/// (`agent-{id}` for an agent's tab — see [`label_for`]);
/// this is just the metadata the chrome UI needs to render. An empty `url`
/// means the tab is showing an internal page (home/settings/history), in which
/// case the address bar stays blank like a real browser.
#[derive(Clone, Serialize)]
pub struct Tab {
    pub id: usize,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub incognito: bool,
    pub zoom: f64,
    /// Memory saver: when true the tab's webview has been closed to free its
    /// WebContent process; it's recreated (reloads its URL) when re-selected.
    pub discarded: bool,
    /// Which bundled internal page this tab shows when `url` is empty
    /// (e.g. "newtab.html", "settings.html"). Lets a discarded internal tab
    /// come back as the same page.
    pub page: String,
    /// Absolute URL of the page's favicon (empty until the page reports one).
    pub favicon: String,
    /// Native back/forward availability (drives the toolbar button state).
    pub can_back: bool,
    pub can_forward: bool,
    /// Pinned: kept at the start of the strip as an icon-only tab, restored
    /// with the session.
    pub pinned: bool,
    /// Load progress 0…1 while `loading` (drives the address-bar bar).
    pub progress: f64,
    /// Connection: "secure" (https, all content secure), "mixed" (https with
    /// insecure content), "insecure" (http), "" (internal page / unknown).
    pub security: &'static str,
    /// The reader (`reader.rs`): "" (no article here), "available", "on".
    pub reader: &'static str,
    /// It shows Foxlite's page about `url`, which couldn't be opened
    /// (`error_page`). Not sent to the UI.
    #[serde(skip)]
    pub failed: bool,
    /// Playing sound right now / muted by the user.
    pub audible: bool,
    pub muted: bool,
    /// When this tab last stopped being the active tab (or was created). Used to
    /// decide when to discard. Not sent to the UI.
    #[serde(skip)]
    pub last_active: Option<Instant>,
    /// The tab whose link opened this one (⌘-click), so a run of links
    /// opened from one page lines up to its right in click order. Not sent
    /// to the UI.
    #[serde(skip)]
    pub opener: Option<usize>,
    /// The tab group (`WinState::groups`) this tab belongs to, if any.
    pub group: Option<u64>,
    /// Opened by an AI agent / script through agent control (`agent/`):
    /// the strip shows a badge with its name, and it lives by the agent
    /// rules (no history, not in the session, background only).
    pub agent: Option<AgentMark>,
    /// An agent's viewport size (`set_viewport`), applied while the tab is
    /// hidden (`layout.rs`). Not sent to the UI.
    #[serde(skip)]
    pub viewport: Option<(f64, f64)>,
    /// Asleep: its history and scroll position (`native_page::page_state`),
    /// for when it wakes. In memory only, and never sent to the UI.
    #[serde(skip)]
    pub slept: Option<Vec<u8>>,
    /// `url` is a page a site made up (`url_util::made_up`): address and
    /// title of the last real one before it (see [`Tab::lasting`]). Not sent
    /// to the UI.
    #[serde(skip)]
    pub behind: Option<(String, String)>,
    /// What the web view about to be built loads instead of `url`: the
    /// address with the login that is in it. Not sent to the UI.
    #[serde(skip)]
    pub first_load: Option<String>,
}

/// Who opened an agent tab, and how it is kept apart from the owner.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AgentMark {
    /// The client's display name — from the system (its executable or code
    /// signature), never from what it says.
    pub name: String,
    /// The client's identity key (`agent::procinfo::Identity::key`). Not
    /// sent to the UI.
    #[serde(skip)]
    pub client: String,
    /// Its own temporary data store (not the owner's cookies and logins).
    #[serde(skip)]
    pub own_store: bool,
}

impl Tab {
    /// Does the page live in a temporary data store of its own (a private
    /// tab, or an agent tab not using the owner's session)?
    pub fn ephemeral(&self) -> bool {
        self.incognito || self.agent.as_ref().is_some_and(|a| a.own_store)
    }

    /// Does what this tab visits belong in the owner's history, session,
    /// favicon cache and site settings? Not for private or agent tabs.
    pub fn owners(&self) -> bool {
        !self.incognito && self.agent.is_none()
    }

    /// Label of the webview hosting this tab's page.
    pub fn label(&self) -> String {
        label_for(self.id)
    }

    /// Address and title to keep this page by (session, Reopen Closed
    /// Tab…). One a site made up can't be loaded later: then the last real
    /// page before it, else its site's front page.
    pub fn lasting(&self) -> Option<(String, String)> {
        let made_up = crate::url_util::made_up(&self.url);
        match &self.behind {
            Some(real) if made_up => Some(real.clone()),
            _ => {
                let title = if made_up { "" } else { &self.title };
                Some((crate::url_util::lasting(&self.url)?, title.to_string()))
            }
        }
    }

    /// True when the tab shows one of our bundled pages rather than the web.
    pub fn is_internal(&self) -> bool {
        self.url.is_empty()
    }

    /// A New Tab page: nothing one would want back.
    pub fn is_blank(&self) -> bool {
        self.is_internal() && (self.page.is_empty() || self.page == crate::url_util::NEW_TAB_PAGE)
    }
}

/// Tab ids that are agent tabs (`AgentMark`), registered before their
/// webview is built and never removed (ids are never reused; a handful per
/// run). Their webviews are labelled `agent-{id}`: outside every capability
/// (`tab-*`, `chrome*`), so Tauri's ACL refuses them every plugin command,
/// and `lib.rs`'s invoke guard refuses them the app's own — even if such a
/// tab ever showed one of Foxlite's pages.
static AGENT_IDS: Mutex<std::collections::BTreeSet<usize>> =
    Mutex::new(std::collections::BTreeSet::new());

/// Make tab `id`'s webview an agent tab's (`agent-{id}`). Before it is
/// built.
pub fn mark_agent_id(id: usize) {
    AGENT_IDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id);
}

/// Label prefix of agent tabs' webviews.
pub const AGENT_LABEL_PREFIX: &str = "agent-";

/// Webview label for a tab id: `tab-{id}`, or `agent-{id}` for an agent's.
pub fn label_for(id: usize) -> String {
    let agent = AGENT_IDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&id);
    if agent {
        format!("{AGENT_LABEL_PREFIX}{id}")
    } else {
        format!("tab-{id}")
    }
}

/// Is `label` a tab's webview (the owner's or an agent's)?
pub fn is_tab_label(label: &str) -> bool {
    label.starts_with("tab-") || label.starts_with(AGENT_LABEL_PREFIX)
}

/// May the webview `label` call the app's commands? The chrome and the
/// owner's tabs (where only Foxlite's own pages pass Tauri's local-origin
/// check) — never an agent's tab or a pop-up window.
pub fn may_invoke(label: &str) -> bool {
    label == MAIN_CHROME || label.starts_with("chrome-") || label.starts_with("tab-")
}

/// A closed tab remembered for "Reopen Closed Tab" (⌘⇧T).
#[derive(Clone)]
pub struct ClosedTab {
    /// Names it in History ▸ Recently Closed.
    pub id: usize,
    pub url: String,
    pub title: String,
    pub page: String,
    /// Its tab group: it goes back into it if the group is still open.
    pub group: Option<u64>,
    /// The profile of the window it was in: only that profile's windows
    /// reopen it.
    pub profile: u64,
    /// `Tab::slept` as it was closed.
    pub slept: Option<Vec<u8>>,
}

/// A pop-up window ("Sign in with …"): it isn't one of `windows`, but its
/// links and downloads belong to its opener's profile.
#[derive(Clone, Copy)]
pub struct Popup {
    pub profile: u64,
    /// Opened by a private tab.
    pub private: bool,
    pub zoom: f64,
}

/// Split view: two tabs of one window shown side by side. `left` / `right`
/// are tab ids — adjacent in the strip, left first — and `ratio` is the
/// left pane's share of the page area. The pair is one unit in the strip;
/// it is on screen while either tab is the active one, and the active tab
/// is the *focused* pane (the address bar, find, zoom, ⌘R… act on it).
/// Pure operations and invariants: `strip.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Split {
    pub left: usize,
    pub right: usize,
    pub ratio: f64,
}

/// A named, coloured tab group. Its tabs (`Tab::group`) are contiguous in
/// the strip, after the pinned tabs (`strip.rs`). Ids are unique across
/// windows, so a group keeps its id when it moves to another window.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Group {
    pub id: u64,
    pub name: String,
    /// One of `strip::GROUP_COLORS` (a `--group-<colour>` token in theme.css).
    pub color: String,
    /// Collapsed to its chip: its tabs are hidden in the strip (they keep
    /// running, and the memory saver treats them like any background tab).
    pub collapsed: bool,
}

/// Default on-screen chrome height (tab bar + toolbar, `--tabbar-h` +
/// `--toolbar-h` in styles.css). The chrome UI measures its real height and
/// reports it via `set_chrome_height`.
pub const DEFAULT_CHROME_HEIGHT: f64 = crate::layout::TAB_ROW + crate::layout::TOOLBAR;

/// How many closed tabs to remember for reopening, per profile.
const CLOSED_CAP: usize = 20;

/// How many tabs the ⌃⇥ switcher shows (most recently used first).
pub const SWITCHER_MAX: usize = 6;

/// The ⌃⇥ tab switcher while it is open: the tabs on offer (most recently
/// used first — `ids[0]` is the current tab) and which one is highlighted.
#[derive(Clone, Debug, PartialEq)]
pub struct Switcher {
    pub ids: Vec<usize>,
    pub selected: usize,
}

impl Switcher {
    pub fn selected_id(&self) -> Option<usize> {
        self.ids.get(self.selected).copied()
    }
}

/// Largest "View Source" capture we keep in memory (bytes).
pub const SOURCE_CAP: usize = 8 * 1024 * 1024;

/// One browser window: its tabs and the per-window UI state.
#[derive(Default, Clone)]
pub struct WinState {
    /// Tauri window label ("main", "win-1", …).
    pub label: String,
    /// Label of this window's chrome webview ("chrome", "chrome-1", …).
    pub chrome: String,
    /// The profile (`profiles.rs`) of the window and everything in it; set
    /// before its first webview is built and never changed — a webview can't
    /// change data stores.
    pub profile: u64,
    /// That profile's WebKit data store (`None`: the default one). Kept here
    /// rather than looked up per webview, so a window can never fall back to
    /// another profile's store, even while its own is being deleted.
    pub store_id: Option<crate::profiles::StoreId>,
    /// When it was last the front window (a counter, `note_focus`).
    pub focused_at: u64,
    pub tabs: Vec<Tab>,
    pub active: usize,
    /// Live chrome height in logical px, reported by the chrome UI.
    pub chrome_height: f64,
    /// Tab ids by most recent activation (front = current tab). Tabs that
    /// were never active (lazily restored session tabs) aren't in here.
    pub mru: Vec<usize>,
    /// Open ⌃⇥ switcher, if any.
    pub switcher: Option<Switcher>,
    /// While the chrome shows a dropdown that must reach over the page, the
    /// (width, height) the chrome webview has to grow to (logical px).
    pub dropdown_overlay: Option<(f64, f64)>,
    /// Where the window is (kept current on move/resize; saved with the
    /// session so it reopens in the same place).
    pub frame: Option<crate::store::WindowFrame>,
    /// An installed web app's window (`webapp`): a slim title bar over the
    /// page, edge to edge, no tabs.
    pub app_mode: bool,
    /// In native full screen (the window's own buttons are hidden there).
    pub fullscreen: bool,
    /// Maximised (Windows).
    pub maximized: bool,
    /// Chrome the layout tucks away (zen, the collapsed sidebar) is shown
    /// as a floating overlay right now (`layout::set_reveal`).
    pub reveal: bool,
    /// Zen's notice box (width, height) over the page while the chrome is
    /// hidden (`layout::set_toast`).
    pub toast: Option<(f64, f64)>,
    /// Split-view pairs (any number; the active tab's pair is on screen).
    pub splits: Vec<Split>,
    /// Tab groups, in no particular order (the strip order is the tabs').
    pub groups: Vec<Group>,
}

/// Everything about the open windows and tabs.
#[derive(Default)]
pub struct BrowserState {
    /// Browser windows, in creation order.
    pub windows: Vec<WinState>,
    /// The browser window the user last focused — menu commands act on it.
    pub focused: String,
    /// Most-recently-closed last.
    pub recently_closed: Vec<ClosedTab>,
    /// Open pop-up windows by webview label.
    pub popups: HashMap<String, Popup>,
    /// (url, html) captured for the next "View Source" page to display.
    pub pending_source: Option<(String, String)>,
    /// The chrome's layout (mirrors `Settings::layout` / `zen_from` /
    /// `sidebar_collapsed`).
    pub layout: crate::layout::Prefs,
    /// The strip layout (standard / compact) last used — where ⇧⌘S goes back
    /// to from the sidebar.
    pub strip_layout: crate::layout::Layout,
    next_id: usize,
    next_window: usize,
    next_group: u64,
    /// Counts window focus changes (`WinState::focused_at`).
    focus_count: u64,
}

/// Label of the first window and its chrome (kept from the single-window
/// days: capabilities and older code know them).
pub const MAIN_WINDOW: &str = "main";
pub const MAIN_CHROME: &str = "chrome";

impl BrowserState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Hand out a unique, monotonically increasing tab id.
    pub fn allocate_id(&mut self) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Hand out a unique tab-group id (never 0).
    pub fn allocate_group_id(&mut self) -> u64 {
        self.next_group += 1;
        self.next_group
    }

    /// Register a new (empty) window; returns (window label, chrome label).
    pub fn add_window(&mut self) -> (String, String) {
        let (label, chrome) = if self.windows.is_empty() && self.next_window == 0 {
            (MAIN_WINDOW.to_string(), MAIN_CHROME.to_string())
        } else {
            (
                format!("win-{}", self.next_window),
                format!("chrome-{}", self.next_window),
            )
        };
        self.next_window += 1;
        self.windows.push(WinState {
            label: label.clone(),
            chrome: chrome.clone(),
            chrome_height: DEFAULT_CHROME_HEIGHT,
            ..Default::default()
        });
        if self.focused.is_empty() {
            self.focused = label.clone();
        }
        (label, chrome)
    }

    pub fn win(&self, label: &str) -> Option<&WinState> {
        self.windows.iter().find(|w| w.label == label)
    }

    pub fn win_mut(&mut self, label: &str) -> Option<&mut WinState> {
        self.windows.iter_mut().find(|w| w.label == label)
    }

    /// The window menu commands act on (the last focused one, else the
    /// first).
    pub fn focused(&self) -> Option<&WinState> {
        self.win(&self.focused).or(self.windows.first())
    }

    pub fn focused_mut(&mut self) -> Option<&mut WinState> {
        let label = self.focused_label()?;
        self.win_mut(&label)
    }

    pub fn focused_label(&self) -> Option<String> {
        self.focused().map(|w| w.label.clone())
    }

    /// Window `label` came to the front.
    pub fn note_focus(&mut self, label: &str) {
        self.focused = label.to_string();
        self.focus_count += 1;
        let now = self.focus_count;
        if let Some(w) = self.win_mut(label) {
            w.focused_at = now;
        }
    }

    /// The window of `profile` to act in: the focused one if it is that
    /// profile's, else that profile's most recently focused one.
    pub fn window_in_profile(&self, profile: u64) -> Option<&WinState> {
        self.focused().filter(|w| w.profile == profile).or_else(|| {
            self.windows
                .iter()
                .filter(|w| w.profile == profile)
                .max_by_key(|w| w.focused_at)
        })
    }

    /// The profile of the window holding tab `id`.
    pub fn profile_of_tab(&self, id: usize) -> Option<u64> {
        self.windows
            .iter()
            .find(|w| w.index_of(id).is_some())
            .map(|w| w.profile)
    }

    /// Label of the window holding tab `id`.
    pub fn window_of(&self, id: usize) -> Option<String> {
        self.windows
            .iter()
            .find(|w| w.index_of(id).is_some())
            .map(|w| w.label.clone())
    }

    /// The window holding tab `id`.
    pub fn win_of_tab_mut(&mut self, id: usize) -> Option<&mut WinState> {
        self.windows.iter_mut().find(|w| w.index_of(id).is_some())
    }

    /// Any tab, in any window.
    pub fn tab(&self, id: usize) -> Option<&Tab> {
        self.windows.iter().find_map(|w| w.tab(id))
    }

    pub fn tab_mut(&mut self, id: usize) -> Option<&mut Tab> {
        self.windows.iter_mut().find_map(|w| w.tab_mut(id))
    }

    /// Every tab of every window.
    pub fn all_tabs(&self) -> impl Iterator<Item = &Tab> {
        self.windows.iter().flat_map(|w| w.tabs.iter())
    }

    /// The focused window's active tab.
    pub fn active_tab(&self) -> Option<&Tab> {
        self.focused().and_then(|w| w.active_tab())
    }

    /// Is tab `id` on screen — its window's active tab, or the other pane
    /// of the active tab's split view?
    pub fn is_shown(&self, id: usize) -> bool {
        self.windows.iter().any(|w| w.is_visible(id))
    }

    /// Remember a tab closed in a window of `profile` (the newest
    /// `CLOSED_CAP` of each profile are kept).
    pub fn remember_closed(&mut self, tab: &Tab, profile: u64) {
        if !tab.owners() {
            return;
        }
        let Some((url, title)) = tab.lasting() else {
            return;
        };
        self.recently_closed.push(ClosedTab {
            id: tab.id,
            url,
            title,
            page: tab.page.clone(),
            group: tab.group,
            profile,
            slept: tab.slept.clone(),
        });
        let of_profile = |c: &ClosedTab| c.profile == profile;
        if self
            .recently_closed
            .iter()
            .filter(|c| of_profile(c))
            .count()
            > CLOSED_CAP
        {
            if let Some(oldest) = self.recently_closed.iter().position(of_profile) {
                self.recently_closed.remove(oldest);
            }
        }
    }

    /// Forget the tabs closed in windows of `profile`: they are history.
    pub fn forget_closed(&mut self, profile: u64) {
        self.recently_closed.retain(|c| c.profile != profile);
    }

    /// Take the tab last closed in a window of `profile` (⇧⌘T).
    pub fn take_closed(&mut self, profile: u64) -> Option<ClosedTab> {
        let i = self
            .recently_closed
            .iter()
            .rposition(|c| c.profile == profile)?;
        Some(self.recently_closed.remove(i))
    }

    /// Take closed tab `id` of `profile` (History ▸ Recently Closed).
    pub fn take_closed_tab(&mut self, id: usize, profile: u64) -> Option<ClosedTab> {
        let i = self
            .recently_closed
            .iter()
            .position(|c| c.id == id && c.profile == profile)?;
        Some(self.recently_closed.remove(i))
    }
}

impl WinState {
    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    /// Just the New Tab page it was opened with.
    pub fn untouched(&self) -> bool {
        matches!(&self.tabs[..], [t] if t.is_blank() && !t.incognito)
    }

    /// Mark the currently-active tab as "just deactivated" — its idle clock
    /// (for the memory saver) starts now — and the other pane of its split
    /// view, which leaves the screen with it. Call right before changing
    /// `active`.
    pub fn deactivate_current(&mut self) {
        let now = Some(Instant::now());
        let partner = self.active_tab().and_then(|t| self.partner_of(t.id));
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.last_active = now;
        }
        if let Some(tab) = partner.and_then(|p| self.tab_mut(p)) {
            tab.last_active = now;
        }
    }

    pub fn index_of(&self, id: usize) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    pub fn tab(&self, id: usize) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == id)
    }

    pub fn tab_mut(&mut self, id: usize) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    /// Make `id` the active tab (and start the idle clock of the previous
    /// one). Returns the tab's index, or `None` if there is no such tab.
    pub fn activate(&mut self, id: usize) -> Option<usize> {
        let i = self.index_of(id)?;
        self.deactivate_current();
        self.active = i;
        self.tabs[i].last_active = Some(Instant::now());
        // A tab picked inside a collapsed group (⌘1…9, tab search, the
        // switcher) opens its group.
        self.expand_group_of(id);
        self.note_active();
        Some(i)
    }

    /// Record that the tab at `active` is now the most recently used one.
    /// Call after every change of `active`.
    pub fn note_active(&mut self) {
        let Some(id) = self.active_tab().map(|t| t.id) else {
            return;
        };
        self.mru.retain(|&x| x != id);
        self.mru.insert(0, id);
    }

    /// Every open tab id, most recently used first; tabs that were never
    /// active follow in strip order.
    pub fn mru_order(&self) -> Vec<usize> {
        let mut order: Vec<usize> = self
            .mru
            .iter()
            .copied()
            .filter(|id| self.index_of(*id).is_some())
            .collect();
        for t in &self.tabs {
            if !order.contains(&t.id) {
                order.push(t.id);
            }
        }
        order
    }

    /// Open the ⌃⇥ switcher (if it isn't already) and move the highlight by
    /// `delta`. On open, the previously used tab is pre-selected — so a quick
    /// press-and-release flips back to it. Returns the switcher, or `None`
    /// when there is nothing to switch between.
    pub fn switcher_step(&mut self, delta: isize) -> Option<&Switcher> {
        if self.switcher.is_none() {
            // A split pair is one card (its last focused pane).
            let ids: Vec<usize> = self
                .switcher_order()
                .into_iter()
                .take(SWITCHER_MAX)
                .collect();
            if ids.len() < 2 {
                return None;
            }
            // Forward starts on the previous tab; backward on the least recent.
            let selected = if delta < 0 { ids.len() - 1 } else { 1 };
            self.switcher = Some(Switcher { ids, selected });
            return self.switcher.as_ref();
        }
        let sw = self.switcher.as_mut()?;
        let n = sw.ids.len() as isize;
        sw.selected = (sw.selected as isize + delta).rem_euclid(n) as usize;
        self.switcher.as_ref()
    }

    /// Remove tab `id`, keeping `active` pointing at a sensible neighbour:
    /// closing the active tab selects its right-hand neighbour (or the new
    /// last tab) — passing over tabs folded away in a collapsed group — and
    /// closing one pane of a split view leaves the other on screen; closing
    /// another tab keeps the active one. A split the tab was in ends, a group
    /// it leaves empty goes. Returns the removed tab.
    pub fn remove(&mut self, id: usize) -> Option<Tab> {
        let i = self.index_of(id)?;
        let was_active = i == self.active;
        let partner = self.partner_of(id);
        self.splits.retain(|s| s.left != id && s.right != id);
        let tab = self.tabs.remove(i);
        self.mru.retain(|&x| x != id);
        match partner.filter(|_| was_active) {
            Some(p) => self.active = self.index_of(p).unwrap_or(0),
            None => self.reselect_after_removal(i, was_active),
        }
        let active = self.active;
        if let Some(t) = self.tabs.get_mut(active) {
            t.last_active = Some(Instant::now());
        }
        self.drop_empty_groups();
        self.note_active();
        Some(tab)
    }

    /// Where a tab opened from a link in `opener` goes: right of the opener
    /// (of its split pair), after the tabs it already opened (so ⌘-clicking
    /// down a list of links keeps them in order). The end of the strip if
    /// the opener is gone.
    pub fn child_insert_index(&self, opener: usize) -> usize {
        let Some(i) = self.index_of(opener) else {
            return self.tabs.len();
        };
        let mut j = match self.split_of(opener) {
            Some(s) if s.left == opener => i + 2,
            _ => i + 1,
        };
        while self.tabs.get(j).is_some_and(|t| t.opener == Some(opener)) {
            j += 1;
        }
        j
    }

    /// Insert `tab` at `index` (clamped) without changing which tab is
    /// active. Returns the index it landed at.
    pub fn insert_tab(&mut self, index: usize, tab: Tab) -> usize {
        let index = index.min(self.tabs.len());
        if index <= self.active && !self.tabs.is_empty() {
            self.active += 1;
        }
        self.tabs.insert(index, tab);
        index
    }
}

/// Lock the managed state. Poisoning is recovered from (the data is plain
/// values, so a panic mid-update can't leave it structurally broken) — with
/// `panic = "abort"` in release this only matters in debug builds anyway.
/// (`State::inner` borrows for as long as `app`, so the guard can be returned.)
pub fn lock(app: &AppHandle) -> MutexGuard<'_, BrowserState> {
    app.state::<Mutex<BrowserState>>()
        .inner()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
impl Tab {
    /// A plain web tab for unit tests (`strip.rs` / `layout.rs` too).
    pub fn for_test(id: usize) -> Tab {
        tests::tab(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn tab(id: usize) -> Tab {
        Tab {
            id,
            url: format!("https://{id}.example/"),
            title: String::new(),
            loading: false,
            incognito: false,
            zoom: 1.0,
            discarded: false,
            page: String::new(),
            favicon: String::new(),
            can_back: false,
            can_forward: false,
            pinned: false,
            progress: 0.0,
            security: "",
            reader: "",
            failed: false,
            audible: false,
            muted: false,
            last_active: None,
            opener: None,
            group: None,
            agent: None,
            viewport: None,
            slept: None,
            behind: None,
            first_load: None,
        }
    }

    #[test]
    fn agent_tabs_live_outside_the_ipc_labels() {
        // (An id far from the ones other tests use.)
        let id = 987_654;
        assert_eq!(label_for(id), "tab-987654");
        mark_agent_id(id);
        assert_eq!(label_for(id), "agent-987654");
        assert!(is_tab_label(&label_for(id)) && is_tab_label("tab-3"));
        // Only the chrome and the owner's tabs may call the app.
        assert!(!may_invoke(&label_for(id)));
        assert!(may_invoke("chrome") && may_invoke("chrome-2") && may_invoke("tab-3"));
        assert!(!may_invoke("popup-1") && !may_invoke("chromex") && !may_invoke(""));
        // The capabilities name `tab-*` and `chrome*` only.
        for cap in [
            include_str!("../capabilities/default.json"),
            include_str!("../capabilities/internal-pages.json"),
        ] {
            let v: serde_json::Value = serde_json::from_str(cap).unwrap();
            for w in v["webviews"].as_array().unwrap() {
                let w = w.as_str().unwrap();
                assert!(!w.starts_with("agent") && w != "*", "{w}");
            }
        }
    }

    fn state(n: usize) -> WinState {
        let mut s = WinState::default();
        for id in 0..n {
            s.tabs.push(tab(id));
        }
        s
    }

    #[test]
    fn remove_active_selects_right_neighbour_or_last() {
        let mut s = state(3);
        s.active = 1;
        s.remove(1);
        assert_eq!(s.active, 1);
        assert_eq!(s.active_tab().unwrap().id, 2);
        s.remove(2);
        assert_eq!(s.active, 0);
        assert_eq!(s.active_tab().unwrap().id, 0);
    }

    #[test]
    fn remove_left_of_active_keeps_active_tab() {
        let mut s = state(3);
        s.active = 2;
        s.remove(0);
        assert_eq!(s.active_tab().unwrap().id, 2);
    }

    #[test]
    fn mru_tracks_activation_and_switcher_cycles() {
        let mut s = state(4);
        for id in [0, 1, 2, 3] {
            s.activate(id);
        }
        s.activate(1);
        assert_eq!(s.mru_order(), [1, 3, 2, 0]);
        // Open forward: previous tab pre-selected; cycles and wraps.
        let sw = s.switcher_step(1).unwrap().clone();
        assert_eq!((sw.ids.clone(), sw.selected), (vec![1, 3, 2, 0], 1));
        assert_eq!(s.switcher_step(1).unwrap().selected, 2);
        assert_eq!(s.switcher_step(1).unwrap().selected, 3);
        assert_eq!(s.switcher_step(1).unwrap().selected, 0);
        assert_eq!(s.switcher_step(-1).unwrap().selected, 3);
        s.switcher = None;
        // Open backward: least recent pre-selected.
        assert_eq!(s.switcher_step(-1).unwrap().selected, 3);
        s.switcher = None;
        // Closing drops the tab from the order; the neighbour becomes current.
        s.remove(1);
        assert_eq!(s.mru_order()[0], s.active_tab().unwrap().id);
        assert!(!s.mru.contains(&1));
        // Never-activated tabs trail in strip order; a lone tab can't switch.
        let mut one = state(1);
        assert!(one.switcher_step(1).is_none());
        let mut fresh = state(3);
        fresh.active = 2;
        fresh.note_active();
        assert_eq!(fresh.mru_order(), [2, 0, 1]);
    }

    #[test]
    fn closed_tabs_are_capped_and_skip_incognito() {
        let mut s = BrowserState::new();
        let mut t = tab(1);
        t.incognito = true;
        s.remember_closed(&t, 0);
        assert!(s.recently_closed.is_empty());
        for i in 0..CLOSED_CAP + 5 {
            s.remember_closed(&tab(i), 0);
        }
        assert_eq!(s.recently_closed.len(), CLOSED_CAP);
    }

    #[test]
    fn a_closed_tab_keeps_its_history_until_that_is_cleared() {
        let mut s = BrowserState::default();
        for (id, profile) in [(1, 0), (2, 7), (3, 0)] {
            let mut t = tab(id);
            t.slept = Some(vec![id as u8; 9]);
            s.remember_closed(&t, profile);
        }
        assert_eq!(s.take_closed_tab(1, 0).unwrap().slept, Some(vec![1; 9]));
        s.forget_closed(0);
        assert!(s.take_closed(0).is_none() && s.recently_closed.len() == 1);
        assert_eq!(s.take_closed(7).unwrap().slept, Some(vec![2; 9]));
    }

    #[test]
    fn closed_tabs_reopen_only_in_their_own_profile() {
        let (home, work) = (0, 7);
        let mut s = BrowserState::new();
        s.remember_closed(&tab(1), home);
        s.remember_closed(&tab(2), work);
        s.remember_closed(&tab(3), home);
        // ⇧⌘T in a Work window skips the newer tab closed in the other one.
        assert_eq!(s.take_closed(work).unwrap().url, tab(2).url);
        assert!(s.take_closed(work).is_none(), "never another profile's");
        assert_eq!(s.take_closed(home).unwrap().url, tab(3).url);
        assert_eq!(s.take_closed(home).unwrap().url, tab(1).url);
        // One profile closing many tabs doesn't push out the other's.
        s.remember_closed(&tab(1), work);
        for i in 0..CLOSED_CAP * 2 {
            s.remember_closed(&tab(i), home);
        }
        assert!(
            s.take_closed_tab(1, home).is_none(),
            "nor by its place in the menu"
        );
        assert_eq!(s.take_closed_tab(1, work).unwrap().url, tab(1).url);
    }

    #[test]
    fn a_profiles_most_recent_window_is_picked() {
        let mut s = BrowserState::new();
        let labels: Vec<String> = (0..4).map(|_| s.add_window().0).collect();
        for (l, profile) in labels.iter().zip([0, 7, 7, 0]) {
            s.win_mut(l).unwrap().profile = profile;
        }
        for i in [2, 1, 3] {
            s.note_focus(&labels[i]);
        }
        assert_eq!(s.window_in_profile(7).unwrap().label, labels[1]);
        // The window in front wins, also when it was made the focused one
        // without a focus event (a command from its chrome).
        s.focused = labels[2].clone();
        assert_eq!(s.window_in_profile(7).unwrap().label, labels[2]);
        assert_eq!(s.window_in_profile(0).unwrap().label, labels[3]);
        assert!(s.window_in_profile(8).is_none());
    }

    #[test]
    fn link_tabs_line_up_right_of_their_opener() {
        let mut s = state(3); // ids 0,1,2
        s.active = 1;
        // Two ⌘-clicks from tab 1 land at 2 and 3, in click order.
        for id in [10, 11] {
            let at = s.child_insert_index(1);
            let mut t = tab(id);
            t.opener = Some(1);
            s.insert_tab(at, t);
        }
        let ids: Vec<usize> = s.tabs.iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![0, 1, 10, 11, 2]);
        assert_eq!(
            s.active_tab().unwrap().id,
            1,
            "background inserts keep the active tab"
        );
        // Inserting before the active tab shifts `active` with it.
        s.insert_tab(0, tab(20));
        assert_eq!(s.active_tab().unwrap().id, 1);
        // Unknown opener: end of the strip.
        assert_eq!(s.child_insert_index(99), s.tabs.len());
    }
}
