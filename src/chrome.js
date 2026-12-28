// Chrome UI: renders the tab bar + toolbar + bookmarks/find bars and talks to
// the Rust backend over IPC. State flows one way: backend emits events, we
// re-render. Browser-wide shortcuts live in the native menu (so they work even
// when a web page is focused).
//
// Rendering is incremental: tab elements are keyed by tab id and patched in
// place, toolbar icons are only re-painted when their key changes, and the
// bookmarks bar is only rebuilt when the bookmark list actually differs — so
// the frequent `state` / `chrome-data` events don't rebuild the DOM.

import { createAppMenu } from "./app_menu.js";
import { applyAppearance } from "./appearance.js";
import { initAppMode } from "./appmode.js";
import { icon, paintIcons } from "./icons.js";
import { invoke, listen } from "./ipc.js";
import { initLayouts } from "./layouts.js";
import { fitPage, here, WINDOWS } from "./platform.js";
import { createProfileBadge } from "./profile_badge.js";
import { arrange, stripMotion } from "./strip_motion.js";
import { attachSuggest } from "./suggest.js";
import { actionOf, createToolbar } from "./toolbar.js";
import { engineName, hostOf, paintFavicon } from "./util.js";

const tabsEl = document.getElementById("tabs");
const addressEl = document.getElementById("address");
const backEl = document.getElementById("back");
const forwardEl = document.getElementById("forward");
const reloadEl = document.getElementById("reload");
const starEl = document.getElementById("star");
const bookmarksEl = document.getElementById("bookmarks");
const findInput = document.getElementById("find-input");
const menuBtn = document.getElementById("menu");
const menuPanel = document.getElementById("app-menu");
const toastEl = document.getElementById("toast");
const tabbar = document.getElementById("tabbar");
const chromeEl = document.getElementById("chrome");
const switcherEl = document.getElementById("switcher");
const addressBox = document.getElementById("address-box");
const siteEl = document.getElementById("site");
const zoomPill = document.getElementById("zoom-pill");
const readerEl = document.getElementById("reader");
const progressEl = document.getElementById("progress");
const findCount = document.getElementById("find-count");
const dlBtn = document.getElementById("dl");
const dlPanel = document.getElementById("dl-panel");
const dlList = document.getElementById("dl-list");
const swPanel = document.getElementById("sw-panel");

let current = { tabs: [], active: 0, splits: [], groups: [] };
let chromeData = { settings: null, bookmarks: [] };
let findVisible = false;

// Opaque ("reduce transparency") mode and the host OS are decided at launch
// by the backend (`os-macos` keeps room for the traffic lights on the left,
// `os-windows` for the window's buttons on the right).
const launchParams = new URLSearchParams(location.search);
if (launchParams.has("opaque")) document.body.classList.add("opaque");
document.body.classList.add(`os-${launchParams.get("os") || "macos"}`);
// Dimensions shared with layout.rs (sidebar / rail width, the frame gap):
// the backend's numbers win over the CSS fallbacks.
for (const [param, prop] of [
  ["sidebar", "--sidebar-w"],
  ["rail", "--rail-w"],
  ["gap", "--gap"],
  ["buttons", "--window-buttons"],
]) {
  const v = parseFloat(launchParams.get(param));
  if (v > 0) document.documentElement.style.setProperty(prop, `${v}px`);
}
// An installed web app's window: this chrome is its slim title bar
// (appmode.js / appmode.css). It keeps its own bar whatever the layout.
const appMode = launchParams.has("app");
if (appMode) initAppMode(launchParams);

// ---- icons (from icons.js; inherit `currentColor`) -----------------------------
// Markup per UI state key, built once. States use the filled twin: the
// bookmarked star, a muted tab, the pin on a pinned tab, a private tab, the
// padlock of a secure page.
const ICONS = {
  reload: icon("rotate-cw"),
  x: icon("x"),
  star: icon("star"),
  starFill: icon("star", { filled: true }),
  home: icon("house"),
  gear: icon("settings"),
  clock: icon("history"),
  code: icon("code"),
  incognito: icon("venetian-mask", { filled: true }),
  sleep: icon("moon"),
  globe: icon("globe"),
  download: icon("download"),
  link: icon("link"),
  sound: icon("volume-2"),
  muted: icon("volume-x", { filled: true }),
  pin: icon("pin", { filled: true }),
  lock: icon("lock", { filled: true }),
  unlock: icon("lock-open"),
  info: icon("info"),
  search: icon("search"),
  zoomIn: icon("zoom-in"),
  zoomOut: icon("zoom-out"),
  folder: icon("folder"),
  file: icon("file"),
  show: icon("folder-open"),
  retry: icon("rotate-ccw"),
  chevron: icon("chevron-down"),
  robot: icon("robot", { filled: true }),
};

// Paint the static icons (<i data-icon> in index.html; modules run after the
// DOM is parsed) and the downloads button with its progress ring.
fitPage();
paintIcons();
dlBtn.innerHTML =
  ICONS.download +
  '<svg class="ring" viewBox="0 0 26 26"><circle cx="13" cy="13" r="11" pathLength="100" stroke-dasharray="100" stroke-dashoffset="100"/></svg>';

/// Set an element's icon only when it changes (avoids re-parsing SVG markup on
/// every state event).
const iconKeys = new WeakMap();
function setIcon(el, key) {
  if (iconKeys.get(el) === key) return;
  iconKeys.set(el, key);
  el.innerHTML = ICONS[key] || "";
}

function activeTab() {
  return current.tabs[current.active];
}

// ---- chrome height -----------------------------------------------------------
// Measure the chrome instead of hard-coding strip heights: whenever it
// resizes (a bar is shown/hidden), report the height so the backend can
// position the page webview. (The backend ignores reports that don't change
// the height.) With vertical tabs the chrome is a full-height sidebar whose
// width the backend owns, so nothing is reported.
let reportedHeight = 0;
function reportHeight() {
  if (document.body.classList.contains("vertical")) return;
  const height = chromeEl.offsetHeight;
  if (height > 0 && height !== reportedHeight) {
    reportedHeight = height;
    invoke("set_chrome_height", { height });
  }
}
new ResizeObserver(reportHeight).observe(chromeEl);

// ---- layouts + toolbar ---------------------------------------------------------
// The layout (standard / compact / sidebar / zen) is a set of body classes
// (layouts.js); the toolbar's buttons follow the user's list and collapse
// into ☰ when the row is too narrow (toolbar.js).
let menuOpen = 0; // native popup menus open right now (☰, tab, site…)
let tabDragging = false;

const toolbar = createToolbar({ run: runToolbarItem, tip: (t, a) => tip(t, a) });
// ☰ on Windows; a Mac has its native menu.
const appMenu = WINDOWS
  ? createAppMenu({
      panel: menuPanel,
      button: menuBtn,
      place: placeMenu,
      keysOf: (id) => chromeData.keys?.[id],
      zoomOf: () => activeTab()?.zoom || 1,
      overflow: () => toolbar.overflow(),
    })
  : null;
const profileBadge = createProfileBadge({
  onClick: (at) => popMenu("show_profiles_menu", at),
  fit: () => fitToolbar(),
});

const layouts = initLayouts({
  invoke,
  // Revealed chrome stays out while any of these is in use.
  holds: () =>
    addressFocused ||
    findVisible ||
    suggest.isOpen?.() ||
    dlOpen ||
    appMenu?.isOpen() ||
    menuOpen > 0 ||
    switcherEl.classList.contains("show") ||
    tabDragging ||
    groupEditing,
  onShape(shape) {
    suggest.hide();
    // Back to a strip: the backend needs the strip's height again.
    if (shape !== "sidebar" && shape !== "rail") {
      reportedHeight = 0;
      reportHeight();
    }
    fitToolbar();
  },
});

/// Collapse what doesn't fit the row into ☰ (on resize, a layout change,
/// a button appearing…). At most once a frame.
let fitQueued = false;
function fitToolbar() {
  if (appMode || fitQueued) return;
  fitQueued = true;
  requestAnimationFrame(() => {
    fitQueued = false;
    toolbar.fit(layouts.shape(), document.body.classList.contains("fullscreen"));
  });
}
window.addEventListener("resize", fitToolbar);

/// What a toolbar item does (a click, or its ☰ row when it didn't fit).
function runToolbarItem(id) {
  const [kind, name] = actionOf(id).split(":");
  if (kind === "cmd") {
    invoke(name);
  } else if (kind === "menu") {
    invoke("menu_action", { id: name });
  } else if (name === "reload") {
    invoke(reloadEl.dataset.loading ? "stop_loading" : "reload");
  } else if (name === "downloads") {
    dlOpen ? closeDownloads() : openDownloads();
  }
}

// The sidebar's own button: collapse to the rail / expand from it.
document.getElementById("sidebar-toggle").addEventListener("click", () => invoke("toggle_sidebar_collapsed"));

// ---- internal pages: label + icon ------------------------------------------
const PAGE_META = {
  "settings.html": { label: "Settings", icon: "gear" },
  "history.html": { label: "History", icon: "clock" },
  "source.html": { label: "Source", icon: "code" },
};

// What a tab's icon slot should show, as a cache key + renderer.
function tabIconKey(tab) {
  if (tab.discarded && !tab.favicon) return "sleep";
  if (tab.favicon) return "img:" + tab.favicon;
  if (tab.url) return "globe";
  if (tab.incognito) return "incognito";
  return PAGE_META[tab.page]?.icon || "home";
}
function paintTabIcon(el, key) {
  if (key.startsWith("img:")) paintFavicon(el, key.slice(4));
  else el.innerHTML = ICONS[key] || ICONS.globe;
}

// A ring that is gone again after a blink, or a globe right before the site's
// own icon, is only a flicker: both have to last this long to be shown.
const ICON_WAITS = 120; // ms

/// While its page loads a ring turns round the tab's icon, which stays. It is
/// in the document only then: a turning thing costs memory in every tab.
/// (Foxlite's own pages are there at once.)
const RING = '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="11"/><circle cx="12" cy="12" r="11"/></svg>';
function setTabLoading(rec, on) {
  if (rec.loading === on) return;
  rec.loading = on;
  rec.el.setAttribute("aria-busy", String(on));
  clearTimeout(rec.ringTimer);
  if (on) {
    rec.ringTimer = setTimeout(() => {
      rec.ring = document.createElement("span");
      rec.ring.className = "tab-ring";
      rec.ring.innerHTML = RING;
      rec.fav.parentElement.append(rec.ring);
    }, ICON_WAITS);
    return;
  }
  const ring = rec.ring;
  rec.ring = null;
  if (!ring) return;
  ring.addEventListener("transitionend", () => ring.remove());
  setTimeout(() => ring.remove(), 400); // (no transition: "reduce motion", or out of sight)
  ring.classList.add("done");
}

// A site's icon that didn't come (the network was away) is asked for again.
const ICON_AGAIN = [2000, 15000]; // ms
function setTabIcon(rec, key, site) {
  rec.site = site;
  if (rec.iconKey === key) return;
  rec.iconKey = key;
  clearTimeout(rec.iconTimer);
  if (rec.painted === key) return;
  if (key.startsWith("img:")) {
    loadTabIcon(rec, key, 0);
  } else if (key === "globe") {
    rec.iconTimer = setTimeout(showTabIcon, ICON_WAITS, rec, key);
  } else {
    showTabIcon(rec, key);
  }
}
function showTabIcon(rec, key) {
  if (rec.painted === key) return;
  rec.painted = key;
  rec.paintedFor = rec.site;
  paintTabIcon(rec.fav, key);
}

/// The site's own picture. What the tab shows stays until it is there, so the
/// place is never empty in between — but another site's icon not for long.
function loadTabIcon(rec, key, tries) {
  const img = new Image();
  img.className = "site-icon"; // theme.css
  img.alt = "";
  const wanted = () => rec.iconKey === key;
  const settle = () => {
    clearTimeout(rec.iconTimer);
    if (!rec.painted || rec.paintedFor !== rec.site) showTabIcon(rec, "globe");
  };
  rec.iconTimer = setTimeout(settle, 5 * ICON_WAITS);
  img.addEventListener("load", () => {
    if (!wanted()) return;
    clearTimeout(rec.iconTimer);
    rec.painted = key;
    rec.paintedFor = rec.site;
    rec.fav.replaceChildren(img);
  });
  img.addEventListener("error", () => {
    if (!wanted()) return;
    settle();
    const again = ICON_AGAIN[tries];
    if (again) rec.iconTimer = setTimeout(loadTabIcon, again, rec, key, tries + 1);
  });
  img.src = key.slice(4);
}

function tabLabel(tab) {
  if (tab.title) return tab.title;
  if (tab.url) return hostOf(tab.url);
  if (tab.incognito) return "Private";
  return PAGE_META[tab.page]?.label || "New Tab";
}

// ---- tabs (incremental, keyed by id) ----------------------------------------
// The strip is one row of tabs and group chips, all direct children of #tabs
// (so the glide animation and the sidebar's re-flow treat them alike):
//   - a split-view pair is two adjacent tabs drawn as one joined chip
//     (.split-l + .split-r); the focused pane is .active, the other .shown;
//   - a group is its chip (.gchip) followed by its tabs (.grouped, coloured
//     through data-g → --g); collapsed, its tabs are .folded away and the
//     chip shows how many there are.
const tabEls = new Map(); // id -> { el, fav, title, audio, iconKey, audioKey, folded }
const chipEls = new Map(); // group id -> { el, label, count, editing }

function tabIdOf(target) {
  const el = target?.closest?.(".tab");
  return el ? parseInt(el.dataset.id, 10) : null;
}

function chipIdOf(target) {
  const el = target?.closest?.(".gchip");
  return el ? parseInt(el.dataset.gid, 10) : null;
}

function createChipEl(gid) {
  const el = document.createElement("div");
  el.className = "gchip";
  el.draggable = true;
  el.dataset.gid = gid;
  el.setAttribute("role", "button");
  // Dot: the group's colour (all there is of an unnamed group's chip).
  const dot = document.createElement("span");
  dot.className = "gchip-dot";
  const label = document.createElement("span");
  label.className = "gchip-label";
  // How many tabs (shown while collapsed).
  const count = document.createElement("span");
  count.className = "gchip-count";
  // The sidebar's section header folds with a chevron.
  const chev = document.createElement("span");
  chev.className = "gchip-chev";
  chev.innerHTML = ICONS.chevron;
  el.append(dot, label, count, chev);
  return { el, label, count, editing: false };
}

/// The split pair tab `id` is in, if any.
function pairOf(id) {
  return (current.splits || []).find((s) => s.left === id || s.right === id);
}

/// The tabs that move with `id`: its split pair, or itself.
function unitOf(id) {
  const s = pairOf(id);
  return s ? [s.left, s.right] : [id];
}

/// Group `gid`'s tab ids, in strip order.
function groupMembers(gid) {
  return current.tabs.filter((t) => t.group === gid).map((t) => t.id);
}

/// The tab after `id` in the strip (null: it is the last).
function tabAfter(id) {
  const i = current.tabs.findIndex((t) => t.id === id);
  return i >= 0 && i + 1 < current.tabs.length ? current.tabs[i + 1].id : null;
}

const TAB_MIME = "text/x-foxlite-tab";
const GROUP_MIME = "text/x-foxlite-group";

/// What a drag carries: a tab ("tab"), a group chip ("group"), or neither.
function dragKind(dt) {
  const types = dt?.types || [];
  if (types.includes(TAB_MIME)) return "tab";
  if (types.includes(GROUP_MIME)) return "group";
  return null;
}

function createTabEl(id) {
  const el = document.createElement("div");
  el.className = "tab";
  el.setAttribute("role", "tab");
  el.draggable = true;
  el.dataset.id = id;
  const slot = document.createElement("span");
  slot.className = "tab-fav";
  const fav = document.createElement("span");
  fav.className = "tab-icon";
  slot.append(fav);
  const title = document.createElement("span");
  title.className = "tab-title";
  // Speaker: shown while the tab plays sound (or is muted); click mutes.
  const audio = document.createElement("button");
  audio.className = "tab-audio";
  // Pin glyph: only shown for pinned tabs in the vertical sidebar (CSS).
  const pin = document.createElement("span");
  pin.className = "tab-pin";
  pin.innerHTML = ICONS.pin;
  const close = document.createElement("button");
  close.className = "tab-close";
  close.innerHTML = ICONS.x;
  close.title = tip("Close tab", "close-tab");
  // Agent tab badge (shown by CSS for .tab.agent): drawn by the chrome from
  // the backend's state — a page can't draw it, hide it or fake it.
  const badge = document.createElement("span");
  badge.className = "tab-agent";
  badge.innerHTML = ICONS.robot;
  el.append(slot, badge, title, audio, pin, close);
  return { el, fav, title, audio, badge, iconKey: "", audioKey: "" };
}

// One set of delegated listeners on the tab strip instead of ~8 closures per
// tab: click/select, middle-click/close, close button, a group chip (fold /
// open), hover tooltip, drag to reorder.
tabsEl.addEventListener("click", (e) => {
  const gid = chipIdOf(e.target);
  if (gid !== null) {
    if (!chipEls.get(gid)?.editing) invoke("toggle_group_collapsed", { gid });
    return;
  }
  const id = tabIdOf(e.target);
  if (id === null) return;
  if (e.target.closest(".tab-close")) {
    e.stopPropagation();
    invoke("close_tab", { id });
  } else if (e.target.closest(".tab-audio")) {
    e.stopPropagation();
    invoke("toggle_muted", { id });
  } else {
    invoke("select_tab", { id });
  }
});
// A mouse wheel goes along the strip, too.
tabsEl.addEventListener(
  "wheel",
  (e) => {
    if (document.body.classList.contains("vertical") || Math.abs(e.deltaY) <= Math.abs(e.deltaX)) return;
    tabsEl.scrollLeft += e.deltaY * (e.deltaMode === 1 ? 16 : 1);
  },
  { passive: true }
);
tabsEl.addEventListener("auxclick", (e) => {
  const id = tabIdOf(e.target);
  if (id !== null && e.button === 1) {
    e.preventDefault();
    invoke("close_tab", { id });
  }
});
tabsEl.addEventListener("mouseover", (e) => {
  const tabEl = e.target.closest(".tab");
  if (tabEl && !tabEl.contains(e.relatedTarget)) {
    memoryTooltip(tabEl, parseInt(tabEl.dataset.id, 10));
  }
});
// Dragging: a tab drags its unit (a split pane drags its pair), a chip its
// whole group. A drop lands before a tab, in that tab's group (on a chip:
// at the start of its group); the empty end of the strip is the end,
// outside any group. The backend keeps groups together and pairs whole
// (strip.rs) and takes tabs and groups from other windows (same ids).
tabsEl.addEventListener("dragstart", (e) => {
  // (`tabDragging` holds revealed chrome out until `dragend` — set only for
  // a drag that really starts: a cancelled one never gets its `dragend`.)
  const chip = e.target.closest?.(".gchip");
  if (chip) {
    if (chipEls.get(+chip.dataset.gid)?.editing) return e.preventDefault();
    tabDragging = true;
    e.dataTransfer.setData(GROUP_MIME, chip.dataset.gid);
    e.dataTransfer.effectAllowed = "move";
    chip.classList.add("dragging");
    for (const id of groupMembers(+chip.dataset.gid)) tabEls.get(id)?.el.classList.add("dragging");
    return;
  }
  const tabEl = e.target.closest?.(".tab");
  if (!tabEl) return;
  tabDragging = true;
  e.dataTransfer.setData(TAB_MIME, tabEl.dataset.id);
  e.dataTransfer.effectAllowed = "move";
  for (const id of unitOf(+tabEl.dataset.id)) tabEls.get(id)?.el.classList.add("dragging");
});
tabsEl.addEventListener("dragend", (e) => {
  tabDragging = false;
  layouts.reconsider();
  for (const el of tabsEl.querySelectorAll(".dragging")) el.classList.remove("dragging");
  clearDropMarks();
  const tabEl = e.target.closest?.(".tab");
  const chip = e.target.closest?.(".gchip");
  // Dropped nowhere that took it (not this strip, not another window's
  // strip) and well away from the strip: it gets a window of its own.
  if ((!tabEl && !chip) || e.dataTransfer.dropEffect !== "none") return;
  const r = tabbar.getBoundingClientRect();
  const vertical = document.body.classList.contains("vertical");
  const away = vertical
    ? e.clientX > r.right + 40 || e.clientX < -40
    : e.clientY > r.bottom + 40 || e.clientY < -40;
  const outside =
    e.screenX < window.screenX ||
    e.screenY < window.screenY ||
    e.screenX > window.screenX + window.outerWidth ||
    e.screenY > window.screenY + window.outerHeight;
  if (away || outside) {
    if (chip) invoke("tear_off_group", { gid: parseInt(chip.dataset.gid, 10), x: e.screenX, y: e.screenY });
    else invoke("tear_off_tab", { id: parseInt(tabEl.dataset.id, 10), x: e.screenX, y: e.screenY });
  }
});

/// Where a drag of `kind` over the strip lands: before tab `before` (null:
/// the end), in group `group` (null: none), and the element + class that
/// mark the spot.
function dropSpot(e, kind) {
  const vertical = document.body.classList.contains("vertical");
  // Past the middle of the run of elements from `a` to `b`?
  const past = (a, b) => {
    const ra = a.getBoundingClientRect();
    const rb = b.getBoundingClientRect();
    return vertical ? e.clientY > (ra.top + rb.bottom) / 2 : e.clientX > (ra.left + rb.right) / 2;
  };
  const chip = e.target.closest?.(".gchip");
  if (chip) {
    const gid = parseInt(chip.dataset.gid, 10);
    const members = groupMembers(gid);
    // A tab onto a chip joins that group, at its start.
    if (kind === "tab") return { before: members[0] ?? null, group: gid, mark: chip, cls: "drop-into" };
    const lastEl = chip.classList.contains("collapsed") ? chip : tabEls.get(members.at(-1))?.el || chip;
    return past(chip, lastEl)
      ? { before: tabAfter(members.at(-1)), group: null, mark: lastEl, cls: "drop-after" }
      : { before: members[0] ?? null, group: null, mark: chip, cls: "drop-before" };
  }
  const tabEl = e.target.closest?.(".tab");
  if (tabEl) {
    const id = parseInt(tabEl.dataset.id, 10);
    const tab = current.tabs.find((t) => t.id === id);
    // A group dragged over a grouped tab targets that tab's whole group.
    const whole = kind === "group" && tab?.group != null;
    const ids = whole ? groupMembers(tab.group) : unitOf(id);
    const firstEl = whole ? chipEls.get(tab.group)?.el : tabEls.get(ids[0])?.el;
    const lastEl = tabEls.get(ids.at(-1))?.el;
    if (!firstEl || !lastEl) return null;
    const after = past(firstEl, lastEl);
    return {
      before: after ? tabAfter(ids.at(-1)) : ids[0],
      group: kind === "tab" ? (tab?.group ?? null) : null,
      mark: after ? lastEl : firstEl,
      cls: after ? "drop-after" : "drop-before",
    };
  }
  // The empty end of the strip: last, outside any group.
  return { before: null, group: null, mark: null, cls: "" };
}

tabbar.addEventListener("dragover", (e) => {
  const kind = dragKind(e.dataTransfer);
  if (!kind) return;
  e.preventDefault();
  e.dataTransfer.dropEffect = "move";
  const spot = dropSpot(e, kind);
  clearDropMarks();
  spot?.mark?.classList.add(spot.cls);
});
tabbar.addEventListener("drop", (e) => {
  const kind = dragKind(e.dataTransfer);
  if (!kind) return;
  e.preventDefault();
  e.stopPropagation();
  clearDropMarks();
  const spot = dropSpot(e, kind);
  if (!spot) return;
  if (kind === "group") {
    invoke("drop_group", { gid: parseInt(e.dataTransfer.getData(GROUP_MIME), 10), before: spot.before });
  } else {
    // Ours or another window's tab (it moves into this one).
    const id = parseInt(e.dataTransfer.getData(TAB_MIME), 10);
    invoke("drop_tab", { id, before: spot.before, group: spot.group });
  }
});

function clearDropMarks() {
  for (const el of tabsEl.querySelectorAll(".drop-before, .drop-after, .drop-into")) {
    el.classList.remove("drop-before", "drop-after", "drop-into");
  }
}

function updateTabEl(rec, tab, active) {
  const { el, title, audio } = rec;
  if (el.classList.contains("active") !== active || !el.hasAttribute("aria-selected")) {
    el.classList.toggle("active", active);
    el.setAttribute("aria-selected", String(active));
  }
  el.classList.toggle("discarded", !!tab.discarded);
  el.classList.toggle("incognito", !!tab.incognito);
  el.classList.toggle("pinned", !!tab.pinned);
  el.classList.toggle("agent", !!tab.agent);
  const agentTip = tab.agent ? `Opened by ${tab.agent.name} (an AI agent or script, in its own session)` : "";
  if (rec.badge && rec.badge.title !== agentTip) rec.badge.title = agentTip;
  const audioKey = tab.muted ? "muted" : tab.audible ? "sound" : "";
  if (rec.audioKey !== audioKey) {
    rec.audioKey = audioKey;
    audio.innerHTML = audioKey ? ICONS[audioKey] : "";
    audio.title = tab.muted ? "Unmute tab" : "Mute tab";
    audio.classList.toggle("muted", !!tab.muted);
    el.classList.toggle("has-audio", !!audioKey);
  }
  const label = tabLabel(tab);
  if (title.textContent !== label) title.textContent = label;
  const page = tab.url ? `${label}\n${tab.url.slice(0, 300)}` : label;
  const where = tab.discarded ? `${page}\nAsleep to save memory. Click to bring it back where you left it.` : page;
  const tip = tab.agent ? `${tab.agent.name} (agent), ${where}` : where;
  if (el.getAttribute("aria-label") !== label) el.setAttribute("aria-label", label);
  if (el.dataset.tip !== tip) {
    el.dataset.tip = tip;
    el.title = tip;
  }
  setTabIcon(rec, tabIconKey(tab), hostOf(tab.url));
  setTabLoading(rec, !!tab.loading && !!tab.url);
}

// The tabs a window starts with just appear; after that the strip moves
// (strip_motion.js).
let tabsRendered = false;
const strip = stripMotion(tabsEl, tabbar);

/// Split-view and group classes of tab `tab` at strip index `i`.
function placeTabEl(rec, tab, i, ctx) {
  const { el } = rec;
  const sp = ctx.splitOf.get(tab.id);
  el.classList.toggle("split-l", sp?.side === "l");
  el.classList.toggle("split-r", sp?.side === "r");
  // The other pane of the split on screen: shown, without the focus.
  el.classList.toggle("shown", !!sp && sp.split === ctx.shown && i !== current.active);
  const g = tab.group != null ? ctx.groups.get(tab.group) : null;
  el.classList.toggle("grouped", !!g);
  el.classList.toggle("folded", !!g?.collapsed);
  el.classList.toggle("g-first", !!g && current.tabs[i - 1]?.group !== tab.group);
  el.classList.toggle("g-last", !!g && current.tabs[i + 1]?.group !== tab.group);
  const color = g?.color || "";
  if ((el.dataset.g || "") !== color) {
    if (color) el.dataset.g = color;
    else delete el.dataset.g;
  }
}

function updateChipEl(rec, g, count) {
  const { el, label, count: countEl } = rec;
  if (el.dataset.g !== g.color) el.dataset.g = g.color;
  el.classList.toggle("collapsed", !!g.collapsed);
  el.classList.toggle("unnamed", !g.name);
  if (!rec.editing && label.textContent !== g.name) label.textContent = g.name;
  if (countEl.textContent !== String(count)) countEl.textContent = String(count);
  const name = g.name || "Unnamed group";
  const t = `${name}: ${count} tab${count === 1 ? "" : "s"} (click to ${g.collapsed ? "expand" : "collapse"})`;
  if (el.title !== t) el.title = t;
  el.setAttribute("aria-expanded", String(!g.collapsed));
  el.setAttribute("aria-label", name);
}

// What the strip's shape was at the last render (order, groups, folds,
// pairs): when it changes, everything glides from where it was.
let stripSig = "";
let shownTab = null;

function renderTabs() {
  const groups = new Map((current.groups || []).map((g) => [g.id, g]));
  const splitOf = new Map();
  for (const s of current.splits || []) {
    splitOf.set(s.left, { side: "l", split: s });
    splitOf.set(s.right, { side: "r", split: s });
  }
  const ctx = { groups, splitOf, shown: splitOf.get(activeTab()?.id)?.split };
  const counts = new Map();
  for (const t of current.tabs) if (t.group != null) counts.set(t.group, (counts.get(t.group) || 0) + 1);
  // Something moved, opened, closed, folded or paired: remember where
  // everything was (only then — never per state event). Measured before any
  // class changes.
  const sig = [
    current.tabs.map((t) => `${t.id}:${t.group ?? ""}`).join(),
    [...groups.values()].map((g) => `${g.id}${g.collapsed ? "c" : ""}`).join(),
    (current.splits || []).map((s) => `${s.left}|${s.right}`).join(),
  ].join("/");
  const first = sig !== stripSig && tabsRendered ? strip.rects() : null;
  stripSig = sig;
  const growing = strip.growing();
  const opened = [];
  const alive = new Set(current.tabs.map((t) => t.id));
  const closed = [...tabEls].filter(([id]) => !alive.has(id)).map(([, rec]) => rec.el);
  if (closed.length) strip.hold(first, closed);
  const seenChips = new Set();
  let folded = false;
  const order = [];
  current.tabs.forEach((tab, i) => {
    const g = tab.group != null ? groups.get(tab.group) : null;
    // A group's chip goes in front of its first tab.
    if (g && current.tabs[i - 1]?.group !== g.id) {
      let chip = chipEls.get(g.id);
      if (!chip) {
        chip = createChipEl(g.id);
        chipEls.set(g.id, chip);
        opened.push(chip.el);
      }
      updateChipEl(chip, g, counts.get(g.id) || 0);
      seenChips.add(g.id);
      order.push(chip.el);
    }
    let rec = tabEls.get(tab.id);
    if (!rec) {
      rec = createTabEl(tab.id);
      tabEls.set(tab.id, rec);
      opened.push(rec.el);
    } else if (rec.folded && !g?.collapsed) {
      opened.push(rec.el); // its group opened
    } else if (!rec.folded && g?.collapsed && first) {
      strip.shrink(rec.el, first.get(rec.el), true);
      folded = true;
    }
    rec.folded = !!g?.collapsed;
    updateTabEl(rec, tab, i === current.active);
    placeTabEl(rec, tab, i, ctx);
    order.push(rec.el);
  });
  for (const [id, rec] of tabEls) {
    if (alive.has(id)) continue;
    strip.shrink(rec.el, first?.get(rec.el));
    tabEls.delete(id);
  }
  for (const [gid, chip] of chipEls) {
    if (seenChips.has(gid)) continue;
    strip.shrink(chip.el, first?.get(chip.el));
    chipEls.delete(gid);
    folded = true;
  }
  const same = arrange(tabsEl, order) && !closed.length;
  const act = tabEls.get(activeTab()?.id);
  if (first && opened.length) strip.grow(opened, growing);
  // (A tab that is still opening and no longer in front gets less room.)
  else if (growing.size && (closed.length || shownTab !== act)) strip.grow([], growing);
  // (With one closed the neighbours move because the room between them does.)
  if (first && !opened.length && !closed.length && !folded) strip.glide(first, order);
  // Keep the active tab in view when many are open: when the strip changed,
  // and when another tab came to the front (⌃⇥, ⌘9, "Switch to tab").
  if (act && (!same || shownTab !== act)) strip.show(act.el, same);
  shownTab = act;
  if (current.tabs.length) tabsRendered = true;
  // A name editor asked for before its chip existed (a group just made).
  if (pendingGroupEdit !== null && chipEls.has(pendingGroupEdit)) editGroupName(pendingGroupEdit);
}

// ---- group names: edited right in the chip ----------------------------------
// "New Group…" and "Rename Group…" (native menus) ask for it: the chip's
// label becomes a field; ↵ or clicking away keeps the name, Esc doesn't.
let pendingGroupEdit = null;
let groupEditing = false;

function editGroupName(gid) {
  pendingGroupEdit = null;
  const rec = chipEls.get(gid);
  if (!rec || rec.editing) return;
  const g = (current.groups || []).find((x) => x.id === gid);
  rec.editing = true;
  groupEditing = true;
  rec.el.draggable = false;
  rec.el.classList.add("editing");
  const input = document.createElement("input");
  input.className = "gchip-input";
  input.type = "text";
  input.value = g?.name || "";
  input.placeholder = "Name";
  input.maxLength = 40;
  input.spellcheck = false;
  input.autocomplete = "off";
  input.setAttribute("aria-label", "Group name");
  const fit = () => (input.size = Math.max(4, Math.min(24, input.value.length + 1)));
  fit();
  rec.label.replaceWith(input);
  let done = false;
  const before = input.value;
  const finish = (keep) => {
    if (done) return;
    done = true;
    const name = input.value.trim();
    // (Untouched: nothing to save — the name may have changed meanwhile.)
    if (keep && name !== before.trim()) {
      rec.label.textContent = name;
      invoke("rename_group", { gid, name });
    }
    input.replaceWith(rec.label);
    rec.editing = false;
    groupEditing = false;
    rec.el.draggable = true;
    rec.el.classList.remove("editing");
    layouts.reconsider();
  };
  input.addEventListener("input", fit);
  input.addEventListener("keydown", (e) => {
    e.stopPropagation();
    if (e.key === "Enter" || e.key === "Escape") {
      e.preventDefault();
      finish(e.key === "Enter");
      invoke("focus_page");
    }
  });
  input.addEventListener("blur", () => finish(true));
  // Clicks in the field stay in the field (not the chip's fold).
  input.addEventListener("click", (e) => e.stopPropagation());
  requestAnimationFrame(() => {
    input.focus();
    input.select();
  });
}

// Memory tooltip: cached for a few seconds so hovering across tabs is cheap.
let memCache = { at: 0, tabs: [] };
async function memoryTooltip(el, id) {
  if (Date.now() - memCache.at > 3000) {
    try {
      const r = await invoke("memory_report");
      memCache = { at: Date.now(), tabs: r.available ? r.tabs : [] };
    } catch {
      memCache = { at: Date.now(), tabs: [] };
    }
  }
  const m = memCache.tabs.find((t) => t.id === id);
  const base = el.dataset.tip || "";
  el.title = m ? `${base}\n${Math.round(m.bytes / 1048576)} MB` : base;
}

// ---- address bar + toolbar ---------------------------------------------------
// Whether the address field really has the keyboard. `document.activeElement`
// is not enough: when the user clicks into the page, the chrome webview loses
// focus but the field stays its document's activeElement — so the address bar
// stopped following the page (links clicked, redirects) until the chrome was
// clicked again. focus/blur do fire when the webview gains/loses focus.
let addressFocused = false;
// Text the user typed and hasn't submitted: kept when focus moves away (e.g.
// to another app to copy a link) — until the tab changes or it's submitted.
let addressEdited = false;
// The text was just submitted (`onNavigate`).
let addressSent = false;
let addressTabId = null;
let addressUrl = null;

// At rest the field says whose page this is: the host, the rest of the
// address dimmed behind it, without `https://` and `www.` (the padlock tells).
// It is drawn over the input, which keeps the whole address: that is what one
// gets on focus. A host too long for the field shows its end — whose site it
// is —, not its start, which can read like any other site's.
const restEl = document.getElementById("address-rest");
const restHost = restEl.querySelector(".ar-host");
const restScheme = restEl.querySelector(".ar-scheme");
const restName = restEl.querySelector("b");
const restPath = restEl.querySelector(".ar-path");

/// The parts of a web address, or null for anything else (shown as it is).
function restParts(text) {
  if (!/^https?:\/\//i.test(text)) return null;
  let u;
  try {
    u = new URL(text);
  } catch {
    return null;
  }
  const path = u.pathname + u.search + u.hash;
  return {
    // Plain http says "Not Secure" beside it — for the page that is there.
    scheme: u.protocol === "http:" && !(siteKey === "insecure" && text === addressUrl) ? "http://" : "",
    host: u.host.replace(/^www\.(?=[^.]+\.[^.])/, ""),
    path: path === "/" ? "" : path.slice(0, 500),
  };
}

function paintRest() {
  const text = addressEl.value;
  const parts = addressFocused ? null : restParts(text);
  addressBox.classList.toggle("resting", !!parts);
  const tip = parts ? text.slice(0, 500) : "";
  if (addressEl.title !== tip) addressEl.title = tip;
  if (!parts) return;
  if (restScheme.textContent !== parts.scheme) restScheme.textContent = parts.scheme;
  if (restName.textContent !== parts.host) restName.textContent = parts.host;
  if (restPath.textContent !== parts.path) restPath.textContent = parts.path;
  fitRest();
}

/// A host cut off fades out where it is cut: on the left.
function fitRest() {
  if (!addressBox.classList.contains("resting")) return;
  restHost.classList.toggle("cut", restHost.firstElementChild.offsetWidth > restHost.clientWidth);
}
new ResizeObserver(fitRest).observe(restEl);

function renderAddressAndStar() {
  const active = activeTab();
  if (document.body.classList.contains("private") !== !!active?.incognito) {
    document.body.classList.toggle("private", !!active?.incognito);
    fitToolbar();
  }
  // A different tab, or the page navigated while the field wasn't being
  // used (Back, a link): unsubmitted typing gives way to the real URL.
  if (active && (active.id !== addressTabId || (active.url !== addressUrl && !addressFocused))) {
    addressTabId = active.id;
    addressUrl = active.url;
    addressEdited = false;
  }
  if (active && !addressFocused && !addressEdited && !suggest.inTabs()) {
    const url = active.url || "";
    if (addressEl.value !== url) addressEl.value = url;
  }
  renderSite(active);
  paintRest();
  renderReader(active);
  renderZoom(active);
  renderProgress(active);
  // (A page a site made up is bookmarked as the real one before it.)
  const star = current.star;
  const bookmarked = !!star && chromeData.bookmarks.some((b) => b.url === star);
  setIcon(starEl, bookmarked ? "starFill" : "star");
  starEl.classList.toggle("on", bookmarked);
  starEl.disabled = !star;

  backEl.disabled = !active?.can_back;
  forwardEl.disabled = !active?.can_forward;

  const loading = !!active?.loading && !!active.url;
  setIcon(reloadEl, loading ? "x" : "reload");
  const reloadTip = loading ? tip("Stop", "stop") : tip("Reload", "reload");
  if (reloadEl.title !== reloadTip) reloadEl.title = reloadTip;
  reloadEl.dataset.loading = loading ? "1" : "";
}

// ---- padlock, zoom, progress ------------------------------------------------------
let siteKey = null;
function renderSite(tab) {
  // While something else is typed, there is nothing to say about the page.
  const sec = addressEdited || suggest.inTabs() ? "" : tab?.security || "";
  if (sec === siteKey) return;
  siteKey = sec;
  addressBox.classList.remove("secure", "mixed", "insecure");
  siteEl.className = sec;
  if (sec) addressBox.classList.add(sec);
  if (sec === "secure") {
    siteEl.innerHTML = ICONS.lock;
    siteEl.title = "Connection is secure. Site information";
  } else if (sec === "mixed") {
    siteEl.innerHTML = ICONS.info;
    siteEl.title = "Parts of this page are not secure. Site information";
  } else if (sec === "insecure") {
    siteEl.innerHTML = ICONS.unlock + "<span>Not Secure</span>";
    siteEl.title = "Connection is not secure. Site information";
  } else {
    // Internal page / nothing loaded: a search glyph holds the slot (not a
    // button), so the text never jumps when a page loads.
    siteEl.className = "plain";
    siteEl.innerHTML = ICONS.search;
    siteEl.title = "";
  }
}
siteEl.addEventListener("click", () => {
  const r = siteEl.getBoundingClientRect();
  popMenu("show_site_menu", { x: r.left, y: r.bottom + 6 });
});

// "" (no article: no button), "available" or "on" (reader.rs).
let readerKey = null;
function renderReader(tab) {
  const now = tab?.reader || "";
  if (now === readerKey) return;
  readerKey = now;
  const on = now === "on";
  readerEl.innerHTML = icon("reader", { filled: on });
  readerEl.classList.toggle("show", !!now);
  addressBox.classList.toggle("readable", !!now);
  readerEl.classList.toggle("on", on);
  readerEl.setAttribute("aria-pressed", String(on));
  renderReaderTip();
}
function renderReaderTip() {
  readerEl.title = tip(readerKey === "on" ? "Leave the reader" : "Show reader", "reader");
}
readerEl.addEventListener("click", () => invoke("menu_action", { id: "reader" }));

function renderZoom(tab) {
  const base = chromeData.settings?.default_zoom || 1;
  const z = tab?.zoom || 1;
  const show = !!tab && Math.abs(z - base) > 0.001;
  zoomPill.classList.toggle("show", show);
  addressBox.classList.toggle("zoomed", show);
  if (show) {
    const label = `${z > base ? "zoomIn" : "zoomOut"}${Math.round(z * 100)}`;
    if (zoomPill.dataset.label !== label) {
      zoomPill.dataset.label = label;
      zoomPill.innerHTML = `${ICONS[z > base ? "zoomIn" : "zoomOut"]}<span>${Math.round(z * 100)}%</span>`;
    }
  }
}
zoomPill.addEventListener("click", () => invoke("zoom_reset"));

let progressShown = false;
// Zen's edge strip carries the same line while the chrome is hidden (down
// the left edge when zen hides the sidebar: CSS turns the scale around).
const zenProgress = document.getElementById("zen-progress");
function renderProgress(tab) {
  const loading = !!tab?.loading && !!tab?.url;
  if (loading) {
    progressShown = true;
    const p = Math.max(0.08, tab.progress || 0);
    for (const el of [progressEl, zenProgress]) {
      el.classList.add("on");
      el.style.setProperty("--p", String(p));
    }
  } else if (progressShown) {
    // Finish the bar, then fade it.
    progressShown = false;
    for (const el of [progressEl, zenProgress]) {
      el.style.setProperty("--p", "1");
      el.classList.remove("on");
    }
    setTimeout(() => {
      if (!progressShown) for (const el of [progressEl, zenProgress]) el.style.setProperty("--p", "0");
    }, 450);
  }
}

// ---- bookmarks bar -----------------------------------------------------------
let bookmarksSig = null; // (not drawn yet)
function renderBookmarks() {
  const list = chromeData.bar || [];
  // Rebuild only when the bar really changed (any settings change re-sends it).
  const sig = list.map((b) => `${b.kind}${b.id}${b.url}${b.title}${b.favicon}`).join("");
  if (sig === bookmarksSig) return;
  bookmarksSig = sig;
  bookmarksEl.replaceChildren(
    ...list.map((b) => {
      const el = document.createElement("div");
      el.className = "bm" + (b.kind === "folder" ? " folder" : "");
      el.dataset.id = b.id;
      const fav = document.createElement("span");
      fav.className = "tab-fav";
      if (b.kind === "folder") {
        fav.innerHTML = ICONS.folder;
        el.title = b.title;
      } else {
        paintFavicon(fav, b.favicon);
        el.title = b.url;
        el.dataset.url = b.url;
      }
      const label = document.createElement("span");
      label.textContent = b.title || hostOf(b.url);
      el.append(fav, label);
      return el;
    })
  );
}
bookmarksEl.addEventListener("click", (e) => {
  const el = e.target.closest(".bm");
  if (!el) return;
  if (el.classList.contains("folder")) {
    const r = el.getBoundingClientRect();
    popMenu("show_bookmark_folder", { id: parseInt(el.dataset.id, 10), x: r.left, y: r.bottom + 4 });
    return;
  }
  const url = el.dataset.url;
  // ⌘-click opens the bookmark in a new tab, like a link.
  if (e.metaKey) invoke("open_url_new_tab", { url });
  else invoke("navigate", { input: url });
});
bookmarksEl.addEventListener("auxclick", (e) => {
  const url = e.target.closest(".bm")?.dataset.url;
  if (url && e.button === 1) invoke("open_url_new_tab", { url });
});

function applyChromeData() {
  if (chromeData.settings) {
    applyAppearance(chromeData.settings);
    // (Nothing on it: no bar. `bookmarks::bar_shown` says the same.)
    document.body.classList.toggle(
      "show-bookmarks",
      !!chromeData.settings.show_bookmarks_bar && !!chromeData.bar?.length
    );
    // A web app's title bar ignores the layout and the toolbar list.
    if (!appMode) {
      layouts.applyPrefs(chromeData.settings);
      toolbar.apply(chromeData.settings.toolbar);
      fitToolbar();
    }
  }
  renderBookmarks();
  renderAddressAndStar();
  renderTips();
  reportChromeStyle();
  // A newer Foxlite release: a dot on ☰ (the menu offers it at the top).
  menuBtn.classList.toggle("has-update", !!chromeData.update);
  menuBtn.title = chromeData.update ? `Menu (Foxlite ${chromeData.update} is available)` : "Menu";
}

// ---- tooltips ------------------------------------------------------------------
// Shortcuts are rebindable (Settings ▸ Keyboard shortcuts), so tooltips name
// whatever the menu action is bound to now (`chromeData.keys`: id → "⇧⌘T").
function tip(text, action) {
  const keys = chromeData.keys?.[action];
  return keys ? `${text} (${keys})` : text;
}

const STATIC_TIPS = [
  ["newtab", "New tab", "new-tab"],
  ["back", "Back", "back"],
  ["forward", "Forward", "forward"],
  ["zoom-pill", "Reset zoom", "zoom-reset"],
  ["star", "Bookmark this page", "bookmark"],
];

function renderTips() {
  for (const [id, text, action] of STATIC_TIPS) {
    const el = document.getElementById(id);
    const t = tip(text, action);
    if (el && el.title !== t) el.title = t;
  }
  renderReaderTip();
  const closeTip = tip("Close tab", "close-tab");
  for (const rec of tabEls.values()) {
    const close = rec.el.querySelector(".tab-close");
    if (close && close.title !== closeTip) close.title = closeTip;
  }
  toolbar.renderTips();
}

// The OS flipped light / dark: with the theme setting on "system", the chrome
// follows (and reports it, so the backend repaints the opaque window frame).
window
  .matchMedia("(prefers-color-scheme: dark)")
  .addEventListener("change", () => {
    reportChromeStyle(); // (appearance.js has put the new colours on)
  });

// Native views paint with the chrome's colours: the split view's focus ring
// and divider grip (the gap between two pages is outside every webview) and,
// with reduced transparency, the opaque window frame. Tell the backend the
// accent and the theme as this page resolved them — custom accent or the
// colour theme's own, "system" settled — whenever that changes.
let chromeStyle = "";
function reportChromeStyle() {
  const probe = document.createElement("i");
  probe.style.color = "var(--accent)";
  probe.hidden = true;
  document.body.appendChild(probe);
  const accent = getComputedStyle(probe).color;
  probe.remove();
  const dark = document.documentElement.dataset.theme !== "light";
  const key = `${accent}|${dark}`;
  if (key === chromeStyle) return;
  chromeStyle = key;
  invoke("set_chrome_style", { accent, dark });
}

// ---- find bar ----------------------------------------------------------------
function toggleFind(show) {
  findVisible = show;
  document.body.classList.toggle("show-find", show);
  if (show) {
    // The rail hides the find bar until the sidebar is out (as for ⌘L).
    layouts.whenShown(() => {
      if (!findVisible) return;
      findInput.focus();
      findInput.select();
    });
  } else {
    findInput.value = "";
    findCount.textContent = "";
    invoke("find_clear");
    invoke("focus_page");
    layouts.reconsider();
  }
}

let lastFind = "";
function runFind(forward) {
  const query = findInput.value;
  if (!query) return;
  lastFind = query;
  invoke("find_in_page", { query, forward });
}

/// ⌘G / ⇧⌘G: on to the next match — also once the find bar is closed, of
/// what it looked for last. The keyboard stays in the page.
function findAgain(forward) {
  if (!findVisible) {
    if (!lastFind) return invoke("menu_action", { id: "find" });
    findVisible = true;
    document.body.classList.add("show-find");
    findInput.value = lastFind;
  }
  runFind(forward);
}

/// Split view: the focused pane is the active tab, and find acts on it. When
/// the focus moves to the other pane of the pair (a click in it, the strip,
/// Focus Other Pane), find follows: the pane left behind loses its
/// highlights, and an open find bar searches the newly focused one.
function findFollowsPane(before) {
  const now = activeTab()?.id;
  if (!findVisible || before == null || now == null || before === now) return;
  const pair = pairOf(now);
  if (!pair || (pair.left !== before && pair.right !== before)) return;
  invoke("find_clear", { id: before });
  findCount.textContent = "";
  if (findInput.value) runFind(true);
}

/// "3 of 12" / "No results" from WebKit's find.
function showFindCount(r) {
  if (!findVisible || !findInput.value) {
    findCount.textContent = "";
    return;
  }
  findCount.classList.toggle("none", r.matches === 0);
  if (r.matches === 0) findCount.textContent = "No results";
  else {
    const n = r.matches >= 1000 ? "1000+" : r.matches;
    findCount.textContent = r.index >= 0 ? `${r.index + 1} of ${n}` : `${n} matches`;
  }
}

// Find as you type.
let findTimer;
findInput.addEventListener("input", () => {
  clearTimeout(findTimer);
  findTimer = setTimeout(() => {
    if (findInput.value) runFind(true);
    else {
      findCount.textContent = "";
      invoke("find_clear");
    }
  }, 150);
});

// ---- native popup menus ------------------------------------------------------
/// Pop a native menu (☰, a tab's, the padlock's…). The command returns when
/// the menu closes; revealed zen / rail chrome stays out until then.
async function popMenu(cmd, args) {
  menuOpen++;
  try {
    await invoke(cmd, args);
  } finally {
    menuOpen--;
    layouts.reconsider();
  }
}

// ---- toast (downloads etc.) --------------------------------------------------
/// Zen with the chrome hidden: a navigation to another site (or another
/// tab) shows its host for a moment, so you know where you are.
let navKey = null;
function zenNavToast() {
  const t = activeTab();
  const host = t?.url ? hostOf(t.url) : "";
  const key = `${t?.id}|${host}`;
  if (key === navKey) return;
  const first = navKey === null;
  navKey = key;
  if (first || !host || !layouts.zenIdle()) return;
  showToast(host, { icon: t.security === "secure" ? "lock" : "globe", brief: true });
}

let toastTimer;
let zenToastTimer;
/// `kind` tags the notice ("dl-started": dropped once nothing downloads).
function showToast(
  text,
  { action, onAction, brief, long, kind = "", icon: iconKey = "download" } = {}
) {
  clearTimeout(zenToastTimer);
  toastEl.dataset.kind = kind;
  toastEl.replaceChildren();
  const icon = document.createElement("span");
  icon.className = "toast-icon";
  icon.innerHTML = ICONS[iconKey] || ICONS.download;
  const msg = document.createElement("span");
  msg.className = "toast-msg";
  msg.textContent = text;
  toastEl.append(icon, msg);
  if (action) {
    const btn = document.createElement("button");
    btn.textContent = action;
    btn.addEventListener("click", () => {
      onAction?.();
      hideToast();
    });
    toastEl.appendChild(btn);
  }
  const close = document.createElement("button");
  close.className = "toast-x";
  close.innerHTML = ICONS.x;
  close.addEventListener("click", hideToast);
  // Brief notices go by themselves.
  if (!brief) toastEl.appendChild(close);
  toastEl.title = text;
  toastEl.classList.add("show");
  placeToast();
  placeZenToast();
  clearTimeout(toastTimer);
  toastTimer = setTimeout(hideToast, brief ? 1800 : long ? 20000 : 6000);
}
/// Over the end of the address field: the buttons beside it (the downloads!)
/// stay in reach. (Where styles.css has no other place for it.)
function placeToast() {
  if (!toastEl.classList.contains("show")) return;
  const r = addressBox.getBoundingClientRect();
  const put = (name, px) => toastEl.style.setProperty(`--toast-${name}`, `${Math.round(px)}px`);
  put("w", Math.max(240, Math.min(420, r.width)));
  put("x", Math.max(r.left, r.right - toastEl.offsetWidth));
  put("y", r.top + (r.height - toastEl.offsetHeight) / 2);
}
window.addEventListener("resize", placeToast);
/// Zen with the chrome hidden: the notice gets a box of its own over the
/// page, top centre (layout.rs) — the webview is only the frame's edge.
/// (Also when a reveal ends while a notice is still up: the backend gave
/// its box up for the reveal.)
function placeZenToast() {
  const zen = layouts.zenIdle() && toastEl.classList.contains("show");
  document.body.classList.toggle("zen-toast", zen);
  if (zen) {
    const r = toastEl.getBoundingClientRect();
    invoke("set_chrome_toast", { width: Math.ceil(r.width + 16), height: Math.ceil(r.height + 16) });
  }
}
function hideToast() {
  clearTimeout(toastTimer);
  toastEl.classList.remove("show");
  toastEl.dataset.kind = "";
  if (document.body.classList.contains("zen-toast")) {
    // Let it fade before giving the box back.
    clearTimeout(zenToastTimer);
    zenToastTimer = setTimeout(() => {
      document.body.classList.remove("zen-toast");
      invoke("set_chrome_toast", { width: 0, height: 0 });
    }, 200);
  }
}
// The rail shows a notice as a small bubble; a click brings the sidebar
// out, where it reads in full.
toastEl.addEventListener("click", (e) => {
  if (layouts.railIdle() && !e.target.closest("button")) layouts.reveal();
});

// ---- ⌃⇥ switcher (most recently used tabs) -----------------------------------
// The backend owns the list + highlight (keys arrive through a native event
// monitor, so this works while a page has focus) and pushes `switcher` events;
// we just draw cards. Clicking a card picks it, clicking outside cancels.
function renderSwitcher(view) {
  if (!view) {
    switcherEl.classList.remove("show");
    swPanel.replaceChildren();
    layouts.reconsider();
    return;
  }
  const byId = new Map(current.tabs.map((t) => [t.id, t]));
  const groups = new Map((current.groups || []).map((g) => [g.id, g]));
  const favOf = (tab) => {
    const fav = document.createElement("span");
    paintTabIcon(fav, tabIconKey(tab));
    fav.className = "sw-fav";
    return fav;
  };
  swPanel.replaceChildren(
    ...view.tabs.map((tab, i) => {
      const card = document.createElement("div");
      card.className = "sw-card";
      card.dataset.id = tab.id;
      if (i === view.selected) card.classList.add("sel");
      if (i === 0) card.classList.add("current");
      // A split pair is one card: both pages, left then right (the backend
      // lists the pair once, as its last focused pane).
      const s = pairOf(tab.id);
      const pair = s ? [byId.get(s.left), byId.get(s.right)].filter(Boolean) : [];
      const title = document.createElement("span");
      title.className = "sw-title";
      const host = document.createElement("span");
      host.className = "sw-host";
      let favs;
      if (pair.length === 2) {
        card.classList.add("sw-pair");
        favs = document.createElement("span");
        favs.className = "sw-favs";
        favs.append(favOf(pair[0]), favOf(pair[1]));
        title.textContent = `${tabLabel(pair[0])} · ${tabLabel(pair[1])}`;
        host.textContent = "Split view";
      } else {
        favs = favOf(tab);
        title.textContent = tabLabel(tab);
        host.textContent = tab.url ? hostOf(tab.url) : tab.incognito ? "Private" : "Foxlite";
      }
      // Its group: the colour as a dot, the name before the host.
      const g = tab.group != null ? groups.get(tab.group) : null;
      if (g) {
        card.dataset.g = g.color;
        const dot = document.createElement("span");
        dot.className = "sw-gdot";
        host.prepend(dot, g.name ? `${g.name} · ` : "");
      }
      card.append(favs, title, host);
      return card;
    })
  );
  switcherEl.classList.add("show");
}
switcherEl.addEventListener("mousedown", (e) => {
  const card = e.target.closest(".sw-card");
  if (card) invoke("switcher_pick", { id: parseInt(card.dataset.id, 10) });
  else invoke("switcher_cancel");
});

// ---- events ------------------------------------------------------------------
/// ⇧⌘A, and the button at the end of a full strip.
function searchTabs() {
  layouts.whenShown(() => {
    suggest.showTabs();
    renderSite(activeTab());
    paintRest();
  });
}

/// The rows of the tab search: this window's tabs in the strip's order, then
/// those of other windows that match what is typed.
async function openTabRows(text) {
  const words = text.toLowerCase().split(/\s+/).filter(Boolean);
  const own = current.tabs.map((tab) => {
    const g = tab.group != null && current.groups?.find((g) => g.id === tab.group);
    return {
      kind: "tab",
      tab: tab.id,
      title: tabLabel(tab),
      url: tab.url,
      favicon: tab.favicon,
      glyph: ICONS[tab.url ? "globe" : tab.incognito ? "incognito" : PAGE_META[tab.page]?.icon || "home"],
      group: g && g.name ? [g.name, g.color] : null,
      current: tab.id === activeTab()?.id,
    };
  }).filter((r) => {
    const all = `${r.title} ${r.url} ${r.group?.[0] || ""}`.toLowerCase();
    return words.every((w) => all.includes(w));
  });
  if (!words.length) return own;
  const found = await invoke("suggestions", { query: text, limit: 8 }).catch(() => []);
  const here = new Set(current.tabs.map((t) => t.id));
  return own.concat(found.filter((r) => r.kind === "tab" && !here.has(r.tab)));
}

/// ⌘L. In the rail the field is hidden until the sidebar is out, so
/// the focus waits for that (the backend has started the reveal).
function focusAddress() {
  layouts.whenShown(() => {
    addressEl.focus();
    addressEl.select();
  });
}

async function init() {
  await Promise.all([
    listen("state", (event) => {
      const before = activeTab()?.id;
      current = event.payload;
      renderTabs();
      suggest.refreshTabs();
      renderAddressAndStar();
      profileBadge.render(current.profile || null);
      toolbar.setState({ split: !!pairOf(activeTab()?.id) });
      appMenu?.refresh();
      findFollowsPane(before);
      zenNavToast();
    }),
    // This window: native full screen, revealed zen / rail chrome.
    listen("chrome-window", (event) => {
      const w = event.payload || {};
      // A web app's title bar only cares about full screen (no lights).
      if (appMode) document.body.classList.toggle("fullscreen", !!w.fullscreen);
      else {
        const wasRevealed = document.body.classList.contains("revealed");
        layouts.applyWindow(w);
        if (w.reveal) {
          // The backend gave a notice's own box up for the reveal: the
          // notice shows in the revealed chrome now, and the edge strip must
          // be back when it tucks away (`zen-toast` hides it).
          clearTimeout(zenToastTimer);
          document.body.classList.remove("zen-toast");
        } else if (wasRevealed) {
          // Tucked away with a notice still up: its box again.
          placeZenToast();
        }
      }
      fitToolbar();
    }),
    // A toolbar button that had collapsed into ☰ was picked there.
    listen("toolbar-action", (event) => runToolbarItem(String(event.payload || ""))),
    listen("chrome-data", (event) => {
      chromeData = event.payload;
      applyChromeData();
    }),
    listen("menu-action", (event) => {
      if (event.payload === "find") toggleFind(true);
      else if (event.payload === "find-next") findAgain(true);
      else if (event.payload === "find-previous") findAgain(false);
      else if (event.payload === "focus-address") focusAddress();
      else if (event.payload === "search-tabs") searchTabs();
      else if (event.payload === "downloads") toggleDownloads();
      else if (event.payload === "app-menu") layouts.whenShown(() => toggleMenu({ keys: true }));
    }),
    listen("switcher", (event) => renderSwitcher(event.payload)),
    // "New Group…" / "Rename Group…": the chip's name field (it may come
    // before the state that has the chip — then once it renders).
    listen("group-edit", (event) => {
      pendingGroupEdit = event.payload;
      if (chipEls.has(pendingGroupEdit)) editGroupName(pendingGroupEdit);
    }),
    listen("find-result", (event) => showFindCount(event.payload)),
    listen("downloads", (event) => renderDownloads(event.payload)),
    // Short confirmations from the backend ("Link copied").
    listen("notice", (event) => {
      showToast(String(event.payload || ""), { icon: "link", brief: true });
    }),
    // Debug self-test relay: the backend can ask the chrome to issue a command
    // over the real IPC path (only the backend can emit to this webview).
    listen("selftest", (event) => {
      const { cmd, args } = event.payload || {};
      if (cmd) invoke(cmd, args || {});
    }),
    listen("download", (event) => {
      const { status, name, path } = event.payload;
      if (status === "started") {
        // Goes by itself like any notice (the toolbar's ring shows the
        // progress), and sooner if nothing is downloading any more.
        showToast(`Downloading ${name}…`, { kind: "dl-started" });
      } else if (status === "done") {
        showToast(`Downloaded ${name}`, {
          action: path ? "Show" : undefined,
          onAction: () => invoke("reveal_path", { path }),
        });
      } else {
        showToast(`Download failed: ${name}`);
      }
    }),
  ]);
  invoke("request_state");
  invoke("get_downloads").then(renderDownloads, () => {});
  // After a crash or a forced quit (once).
  invoke("last_session_offered").then(
    (offered) => {
      if (!offered) return;
      showToast("Foxlite didn’t close properly last time", {
        icon: "history",
        action: "Reopen Tabs",
        onAction: () => invoke("reopen_last_session"),
        long: true,
      });
    },
    () => {}
  );
  reportHeight();
}
init();

// ---- toolbar wiring ----------------------------------------------------------
document.getElementById("newtab").addEventListener("click", () => invoke("new_tab"));
const allTabsEl = document.getElementById("alltabs");
allTabsEl.addEventListener("mousedown", (e) => e.preventDefault()); // (an open list stays, for the click to close it)
allTabsEl.addEventListener("click", () => {
  if (!suggest.inTabs()) return searchTabs();
  suggest.hide();
  addressEl.blur();
  invoke("focus_page");
});
backEl.addEventListener("click", () => invoke("go_back"));
forwardEl.addEventListener("click", () => invoke("go_forward"));
// Right-click them, or press and hold: the pages they go to (reopen.rs).
for (const [el, forward] of [[backEl, false], [forwardEl, true]]) {
  let timer = 0;
  let held = false;
  const list = () => {
    const r = el.getBoundingClientRect();
    popMenu("show_page_list", { forward, x: r.left, y: r.bottom + 4 });
  };
  el.addEventListener("pointerdown", (e) => {
    held = false;
    clearTimeout(timer);
    if (e.button !== 0 || e.ctrlKey) return;
    timer = setTimeout(() => {
      held = true;
      list();
    }, 450);
  });
  for (const end of ["pointerup", "pointerleave", "pointercancel"]) {
    el.addEventListener(end, () => clearTimeout(timer));
  }
  // Letting go after the list came up isn't a click.
  el.addEventListener(
    "click",
    (e) => {
      if (held && e.detail) e.stopImmediatePropagation();
      held = false;
    },
    true
  );
  el.addEventListener("contextmenu", () => {
    clearTimeout(timer);
    held = true;
    list();
  });
}
reloadEl.addEventListener("click", () =>
  invoke(reloadEl.dataset.loading ? "stop_loading" : "reload")
);
starEl.addEventListener("click", () => invoke("bookmark_current"));

// Hamburger menu: a native popup anchored under the button (no extra webview),
// on Windows a panel (app_menu.js).
menuBtn.addEventListener("click", (e) => {
  if (appMenu) return toggleMenu({ keys: !e.detail });
  const r = menuBtn.getBoundingClientRect();
  // Right-aligned under the button so it never spills past the window edge.
  // Toolbar buttons that didn't fit the row are offered at its top.
  popMenu("show_menu", { right: r.right, y: r.bottom + 2, overflow: toolbar.overflow() });
});

// Drag a link from a page onto the chrome to open it in a new tab. We
// preventDefault across the WHOLE window (capture phase) so the chrome webview
// itself never navigates to the dropped URL — that would replace our UI with
// the page. Dropping anywhere on the chrome opens a new tab. (Tab-reorder drags
// are handled by the tab strip and skipped here.)
function isTabDrag(dt) {
  return dragKind(dt) !== null;
}
function urlFromDrop(dt) {
  const raw =
    dt.getData("text/uri-list") || dt.getData("text/plain") || dt.getData("URL");
  // uri-list can hold comment lines (#...) and multiple entries.
  return (raw || "")
    .split(/\r?\n/)
    .map((s) => s.trim())
    .find((s) => s && !s.startsWith("#"));
}
window.addEventListener(
  "dragover",
  (e) => {
    e.preventDefault();
    if (isTabDrag(e.dataTransfer)) return;
    e.dataTransfer.dropEffect = "copy";
    tabbar.classList.add("drop-target");
  },
  true
);
window.addEventListener("dragend", () => tabbar.classList.remove("drop-target"));
window.addEventListener("dragleave", (e) => {
  if (!e.relatedTarget) tabbar.classList.remove("drop-target");
});
window.addEventListener(
  "drop",
  (e) => {
    e.preventDefault();
    tabbar.classList.remove("drop-target");
    if (isTabDrag(e.dataTransfer)) return;
    const url = urlFromDrop(e.dataTransfer);
    // Dropped on a tab: the new tab is private if that one is (elsewhere on
    // the chrome: if the tab in front is — the backend decides).
    if (url) invoke("open_url_new_tab", { url, from: tabIdOf(e.target) });
  },
  true
);

// ---- address bar: suggestions dropdown + inline completion -------------------
// The dropdown must reach below the strip (over the page), and the chrome
// webview is only as tall as the strip — so while it is open we ask the
// backend to grow the chrome webview to cover it (`set_chrome_overlay`), and
// to shrink back when it closes.
const suggest = attachSuggest(addressEl, {
  // Hang from the whole field so rows line up with its padlock and text.
  anchor: addressBox,
  engine: () => engineName(chromeData.settings?.search_engine),
  openTabs: openTabRows,
  onCloseTab: (id) => invoke("close_tab", { id }),
  onTabsEnd: () => renderAddressAndStar(),
  onNavigate: (text, { newTab, typed = false } = {}) => {
    addressEdited = false;
    // The backend hands keyboard focus to the page (or the new tab).
    // `typed`: the user typed this text (not a suggestion row or a paste) —
    // HTTPS-first takes a typed `http://` as meant (in that tab only).
    if (newTab) {
      addressEl.value = activeTab()?.url || "";
      invoke("open_url_new_tab", { url: text, typed });
    } else {
      invoke("navigate", { input: text, typed });
      addressSent = addressFocused;
    }
    addressEl.blur();
  },
  onLayout: (rect) => {
    // One overlay for both: the dropdown takes it from the downloads panel.
    if (rect) {
      appMenu?.hide();
      closeDownloads({ keepOverlay: true });
    }
    invoke(
      "set_chrome_overlay",
      rect
        ? { width: Math.ceil(rect.right + 16), height: Math.ceil(rect.bottom + 32) } // (its shadow)
        : { width: 0, height: 0 }
    );
    if (!rect) layouts.reconsider();
  },
});
// Esc with the dropdown already closed: revert to the page URL and give the
// keyboard back to the page.
addressEl.addEventListener("keydown", (e) => {
  if (e.key === "Escape") {
    addressEdited = false;
    addressEl.value = activeTab()?.url || "";
    addressEl.blur();
    invoke("focus_page");
  }
});
// Select-all on focus (click or ⌘L), like every browser.
addressEl.addEventListener("focus", () => {
  addressFocused = true;
  paintRest();
  // The dropdown is about to open in the overlay the panel holds (⌘L with
  // the downloads panel open): the panel goes first.
  closeDownloads();
  appMenu?.hide();
  requestAnimationFrame(() => addressEl.select());
});
addressEl.addEventListener("blur", () => {
  addressFocused = false;
  // The page may have gone elsewhere meanwhile, and nothing else may tell.
  // (Not after ↵: the address it opens is on its way.)
  if (!addressSent) renderAddressAndStar();
  addressSent = false;
  paintRest();
});
addressEl.addEventListener("input", () => {
  addressEdited = !suggest.inTabs();
  renderSite(activeTab());
});

// ---- right-click menus (native) -----------------------------------------------
// The address bar gets Cut / Copy / Paste / Paste and Go / Copy Page Link, a
// tab gets its tab menu. Anywhere else in the chrome WebKit's default page
// menu would offer "Reload" — which reloads the browser UI itself — so it is
// suppressed (the find field keeps the standard text menu).
document.addEventListener("contextmenu", (e) => {
  if (e.target === findInput || e.target.classList?.contains("gchip-input")) return;
  e.preventDefault();
  // A group chip: Rename, colours, Ungroup, Close Group… (groups.rs).
  const gid = chipIdOf(e.target);
  if (gid !== null) {
    popMenu("show_group_menu", { gid, x: e.clientX, y: e.clientY });
    return;
  }
  if (e.target === addressEl) {
    if (!addressFocused) addressEl.focus();
    popMenu("show_address_menu", { x: e.clientX, y: e.clientY });
    return;
  }
  const bm = e.target.closest?.(".bm");
  if (bm?.dataset.id) {
    popMenu("show_bookmark_menu", { id: parseInt(bm.dataset.id, 10), x: e.clientX, y: e.clientY });
    return;
  }
  const id = tabIdOf(e.target);
  if (id !== null) popMenu("show_tab_menu", { id, x: e.clientX, y: e.clientY });
  else if (WINDOWS && e.target.hasAttribute?.("data-tauri-drag-region")) invoke("show_window_menu");
});

// Windows: the window's top edge is inside it, under this page. (The other
// edges are outside; the row's right end has its own, win/frame.rs.)
if (WINDOWS) {
  const edge = document.createElement("div");
  edge.id = "top-edge";
  edge.setAttribute("aria-hidden", "true");
  edge.addEventListener("mousedown", (e) => {
    if (e.button !== 0) return;
    e.preventDefault();
    const value = e.clientX < 12 ? "NorthWest" : "North";
    invoke("plugin:window|start_resize_dragging", { value });
  });
  document.body.append(edge);
}

// Clicking a toolbar button or an empty bit of the strip makes the chrome
// webview the key view, which used to leave the keyboard there — space no
// longer scrolled the page, arrows did nothing. Hand it back to the page.
// (Text fields keep it; the find bar's buttons keep it for the find field,
// and a panel that opens needs it: without it, it closes.)
document.addEventListener(
  "click",
  (e) => {
    const t = e.target;
    if (t instanceof HTMLInputElement || t.closest?.("#findbar, .suggest, #dl-panel, #dl, #alltabs, #app-menu") || (appMenu && t.closest?.("#menu"))) return;
    invoke("focus_page");
  },
  true
);

// ---- find bar wiring ---------------------------------------------------------
findInput.addEventListener("keydown", (e) => {
  if (e.key === "Enter") {
    e.preventDefault();
    runFind(!e.shiftKey);
  } else if (e.key === "Escape") {
    toggleFind(false);
  }
});
document.getElementById("find-next").addEventListener("click", () => runFind(true));
document.getElementById("find-prev").addEventListener("click", () => runFind(false));
document
  .getElementById("find-close")
  .addEventListener("click", () => toggleFind(false));

// ---- shortcuts handled in the chrome webview ---------------------------------
// (Everything else is in the native menu so it works regardless of which
// webview is focused.)
window.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && findVisible && document.activeElement !== findInput) {
    toggleFind(false);
  }
});

// ---- downloads -----------------------------------------------------------------
// The toolbar button appears once there are downloads (its ring shows the
// progress of running ones); it opens a panel over the page — the chrome
// webview grows to cover it, as for the address dropdown.
let downloads = [];
let dlOpen = false;

function fmtBytes(n) {
  if (!(n > 0)) return "0 KB";
  const units = ["B", "KB", "MB", "GB"];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) {
    n /= 1024;
    i++;
  }
  return `${n < 10 && i > 0 ? n.toFixed(1) : Math.round(n)} ${units[i]}`;
}

function fmtLeft(secs) {
  if (secs < 60) return `${Math.max(1, Math.round(secs))} s left`;
  const min = Math.round(secs / 60);
  return min < 60 ? `${min} min left` : `${Math.floor(min / 60)} h ${min % 60} min left`;
}

// How fast the running ones are: id -> { at, received, speed } (bytes a
// second, evened out), from the progress events themselves.
const dlSpeeds = new Map();
function measureDownloads() {
  const now = performance.now();
  const running = new Set();
  for (const d of downloads) {
    if (d.state !== "active") continue;
    running.add(d.id);
    const was = dlSpeeds.get(d.id);
    const secs = was ? (now - was.at) / 1000 : 0;
    if (!was || d.received < was.received) dlSpeeds.set(d.id, { at: now, received: d.received, speed: 0 });
    else if (secs >= 0.9) {
      const just = (d.received - was.received) / secs;
      dlSpeeds.set(d.id, { at: now, received: d.received, speed: was.speed ? was.speed * 0.6 + just * 0.4 : just });
    }
  }
  for (const id of dlSpeeds.keys()) if (!running.has(id)) dlSpeeds.delete(id);
}

function dlStatus(d) {
  const sofar = d.total > 0 ? `${fmtBytes(d.received)} of ${fmtBytes(d.total)}` : fmtBytes(d.received);
  if (d.state === "active") {
    const speed = dlSpeeds.get(d.id)?.speed || 0;
    const parts = [sofar];
    if (speed > 0) parts.push(`${fmtBytes(speed)}/s`);
    if (speed > 0 && d.total > d.received) parts.push(fmtLeft((d.total - d.received) / speed));
    return parts.join(" · ");
  }
  if (d.state === "done") return fmtBytes(d.total > 0 ? d.total : d.received);
  if (d.state === "cancelled") return "Cancelled";
  return d.resumable && d.received > 0 ? `Stopped at ${sofar}` : "Failed";
}

function renderDownloads(list) {
  downloads = Array.isArray(list) ? list : [];
  measureDownloads();
  if (dlBtn.classList.contains("show") !== downloads.length > 0) {
    dlBtn.classList.toggle("show", downloads.length > 0);
    fitToolbar();
  }
  // Ring: overall progress of running downloads with a known size.
  const active = downloads.filter((d) => d.state === "active");
  const known = active.filter((d) => d.total > 0);
  const ring = dlBtn.querySelector(".ring circle");
  if (ring) {
    const frac = known.length
      ? known.reduce((a, d) => a + d.received, 0) / known.reduce((a, d) => a + d.total, 0)
      : active.length
        ? 0.15
        : 0;
    ring.style.strokeDashoffset = String(100 - Math.min(1, frac) * 100);
    ring.style.opacity = active.length ? "1" : "0";
  }
  const done = known.length === active.length && active.length
    ? `, ${Math.floor((100 * known.reduce((a, d) => a + d.received, 0)) / known.reduce((a, d) => a + d.total, 0))}%`
    : "";
  dlBtn.title = active.length ? `Downloads: ${active.length} in progress${done}` : "Downloads";
  // Cancelled, failed or done (perhaps noticed in another window): a
  // "Downloading…" notice has nothing left to say.
  if (!active.length && toastEl.dataset.kind === "dl-started" && toastEl.classList.contains("show")) hideToast();
  if (dlOpen) renderDownloadList();
}

// The panel's rows by download, kept between progress events: a button
// stays under the pointer, the bar moves instead of jumping.
const dlRows = new Map();

function renderDownloadList() {
  if (!downloads.length) {
    dlRows.clear();
    const empty = document.createElement("div");
    empty.className = "dl-empty";
    empty.textContent = "Files you download will show up here.";
    dlList.replaceChildren(empty);
    return;
  }
  const shown = downloads.slice(0, 30);
  const rows = shown.map((d) => {
    const key = `${d.state}|${d.name}|${d.path}|${d.resumable}`;
    let rec = dlRows.get(d.id);
    if (rec?.key !== key) dlRows.set(d.id, (rec = { key, ...downloadRow(d) }));
    const status = dlStatus(d);
    if (rec.status.textContent !== status) rec.status.textContent = status;
    if (rec.fill) {
      const part = d.total > 0 ? Math.round((d.received / d.total) * 100) : 15;
      rec.fill.style.width = `${part}%`;
      if (d.total > 0) rec.fill.parentElement.setAttribute("aria-valuenow", String(part));
    }
    return rec.row;
  });
  const ids = new Set(shown.map((d) => d.id));
  for (const id of dlRows.keys()) if (!ids.has(id)) dlRows.delete(id);
  const kids = dlList.children;
  if (kids.length !== rows.length || rows.some((r, i) => kids[i] !== r)) dlList.replaceChildren(...rows);
}

function downloadRow(d) {
  const row = document.createElement("div");
  row.className = `dl-row ${d.state}`;
  row.dataset.id = d.id;
  const glyph = document.createElement("span");
  glyph.className = "dl-icon";
  glyph.innerHTML = d.state === "active" ? ICONS.download : ICONS.file;
  const name = document.createElement("div");
  name.className = "dl-name";
  name.textContent = d.name;
  name.title = d.path;
  const status = document.createElement("div");
  status.className = "dl-status";
  const acts = document.createElement("div");
  acts.className = "dl-acts";
  const act = (iconKey, cmd, title) => {
    const b = document.createElement("button");
    b.className = "dl-act";
    b.innerHTML = ICONS[iconKey];
    b.dataset.cmd = cmd;
    b.title = title;
    b.setAttribute("aria-label", `${title}: ${d.name}`);
    acts.appendChild(b);
  };
  if (d.state === "active") act("x", "cancel_download", "Cancel");
  else if (d.state === "done") act("show", "reveal_download", here("Show in Finder", "Show in Folder"));
  else act("retry", "retry_download", d.resumable ? "Continue where it stopped" : "Download again");
  if (d.state !== "active") act("x", "remove_download", "Remove from the list");
  row.append(glyph, name, acts, status);
  if (d.state !== "active") return { row, status };
  const bar = document.createElement("div");
  bar.className = "dl-bar";
  bar.setAttribute("role", "progressbar");
  bar.setAttribute("aria-label", d.name);
  const fill = document.createElement("div");
  bar.appendChild(fill);
  row.appendChild(bar);
  return { row, status, fill };
}

/// Put `panel` under `button`: its right edge below the button's, or its left
/// one where the chrome is a sidebar.
function placeUnder(panel, button, width) {
  const b = button.getBoundingClientRect();
  // Zen's chrome may still be sliding in (opened from the menu or by
  // shortcut): go by where the button will be, not where it is now.
  const c = chromeEl.getBoundingClientRect();
  const dx = chromeEl.offsetLeft - c.left;
  const dy = chromeEl.offsetTop - c.top;
  const vertical = document.body.classList.contains("vertical");
  const left = vertical ? Math.max(8, b.left + dx) : Math.max(8, b.right + dx - width);
  panel.style.left = `${left}px`;
  panel.style.top = `${b.bottom + dy + 6}px`;
  return { right: left + width, top: b.bottom + dy + 6 };
}

/// The ☰ panel opens in a window `height` high (`null`: it has closed). The
/// chrome lies over the whole page for as long: a click anywhere closes it.
function placeMenu(height) {
  if (height === null) {
    invoke("set_chrome_overlay", { width: 0, height: 0 });
    layouts.reconsider();
    return;
  }
  const { top } = placeUnder(menuPanel, menuBtn, menuPanel.offsetWidth);
  menuPanel.style.setProperty("--room", `${Math.max(160, height - top - 12)}px`);
  invoke("set_chrome_overlay", { width: 10000, height: 10000 });
}

function toggleMenu(how) {
  if (!appMenu.isOpen()) {
    suggest.hide();
    closeDownloads();
  }
  appMenu.toggle(how);
}

function placeDownloads() {
  // Under its button — or under ☰ when the button isn't there (no downloads
  // yet, or collapsed into the menu).
  placeUnder(dlPanel, dlBtn.offsetParent ? dlBtn : menuBtn, 360);
  const r = dlPanel.getBoundingClientRect();
  invoke("set_chrome_overlay", {
    width: Math.ceil(r.right + 16),
    height: Math.ceil(r.top + 420 + 16),
  });
}

function openDownloads() {
  if (dlOpen) return;
  suggest.hide();
  appMenu?.hide();
  dlOpen = true;
  renderDownloadList();
  dlPanel.classList.add("show");
  placeDownloads();
}

/// `keepOverlay`: the address dropdown is taking the overlay over (it sets
/// its own size), so don't drop it to nothing first.
function closeDownloads({ keepOverlay = false } = {}) {
  if (!dlOpen) return;
  dlOpen = false;
  dlPanel.classList.remove("show");
  if (!keepOverlay) invoke("set_chrome_overlay", { width: 0, height: 0 });
  layouts.reconsider();
}

/// ☰ ▸ Downloads, View ▸ Downloads, ⌥⌘L: works with no downloads yet, when
/// the toolbar has no button for them. The backend gave the chrome the
/// keyboard (so Esc closes the panel); closing hands it back to the page.
function toggleDownloads() {
  if (dlOpen) {
    closeDownloads();
    invoke("focus_page");
  } else {
    layouts.whenShown(openDownloads);
  }
}

dlBtn.addEventListener("click", () => (dlOpen ? closeDownloads() : openDownloads()));
dlList.addEventListener("click", (e) => {
  const row = e.target.closest(".dl-row");
  if (!row) return;
  const id = parseInt(row.dataset.id, 10);
  const btn = e.target.closest(".dl-act");
  if (btn) invoke(btn.dataset.cmd, { id });
  else if (row.classList.contains("done")) invoke("open_download", { id });
});
document.getElementById("dl-folder").addEventListener("click", () => invoke("open_downloads_folder"));
document.getElementById("dl-clear").addEventListener("click", () => invoke("clear_downloads"));
// Capture phase: a mousedown on a drag region (the strip's empty part, the
// toolbar's gaps) never bubbles — Tauri's drag handler stops it to move the
// window.
document.addEventListener(
  "mousedown",
  (e) => {
    if (dlOpen && !e.target.closest?.("#dl-panel, #dl")) closeDownloads();
    if (appMenu?.isOpen() && !e.target.closest?.("#app-menu, #menu")) {
      appMenu.hide();
      // (Over the page: it gets the keyboard back.)
      if (!e.target.closest?.("#chrome")) invoke("focus_page");
    }
  },
  true
);
window.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && dlOpen) {
    closeDownloads();
    invoke("focus_page");
  }
});
window.addEventListener("blur", () => {
  closeDownloads();
  appMenu?.hide();
});
window.addEventListener("resize", () => {
  if (dlOpen) placeDownloads();
  // (Its own room arriving, or the window's width changing.)
  if (appMenu?.isOpen()) placeUnder(menuPanel, menuBtn, menuPanel.offsetWidth);
});

// The layout this window opens in (from the backend, ahead of chrome-data),
// so the first height the chrome measures and reports is already the
// layout's — a new compact window's page doesn't jump. Last in the module:
// the shape change reaches `suggest` and the toolbar, declared above.
// (`init()` has only got as far as its first await by now, and the
// ResizeObserver reports after this turn.)
if (!appMode && launchParams.has("layout")) {
  // (The bar first: the shape change measures and reports at once.)
  document.body.classList.toggle("show-bookmarks", launchParams.get("bookmarks") === "1");
  layouts.applyPrefs({
    layout: launchParams.get("layout"),
    zen_from: launchParams.get("zen_from"),
    sidebar_collapsed: launchParams.get("collapsed") === "1",
  });
}
