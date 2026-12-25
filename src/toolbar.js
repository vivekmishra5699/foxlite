// The customisable toolbar (Settings ▸ Appearance ▸ Toolbar; toolbar.rs keeps
// the saved list sane). The list orders the buttons around the address
// field — always there, only its place is chosen — and ☰ always ends the row.
// Every layout lays the same list out in its own shape (styles.css): two rows,
// one compact row, the sidebar's first row. Whatever doesn't fit collapses
// into the ☰ menu (least important first) instead of overflowing; the menu
// shows those items at its top and hands them back as `toolbar-action`.
//
// The settings page imports ITEMS / DEFAULT_TOOLBAR for its editor; the
// chrome calls `createToolbar` once.

import { icon } from "./icons.js";

/// Today's toolbar (`toolbar::default_items` in Rust).
export const DEFAULT_TOOLBAR = ["back", "forward", "reload", "address", "star", "downloads"];

/// Every item: its title, icon, the menu action whose (rebindable) shortcut
/// the tooltip names, how long it holds out when the row is too narrow
/// (`keep`: higher stays longer), and what it does:
///   cmd:<command>  a backend command
///   menu:<id>      exactly what that menu item does (`menu_action`)
///   ui:<name>      handled in the chrome itself
/// `el` names the element index.html already has for it.
export const ITEMS = {
  back: { title: "Back", icon: "arrow-left", key: "back", keep: 90, el: "back", run: "cmd:go_back" },
  forward: { title: "Forward", icon: "arrow-right", key: "forward", keep: 70, el: "forward", run: "cmd:go_forward" },
  reload: { title: "Reload", icon: "rotate-cw", key: "reload", keep: 80, el: "reload", run: "ui:reload" },
  home: { title: "Home", icon: "house", keep: 45, run: "cmd:go_home" },
  address: { title: "Address field", icon: "search", fixed: true },
  star: { title: "Bookmark this page", short: "Bookmark", icon: "star", key: "bookmark", keep: 55, el: "star", run: "cmd:bookmark_current" },
  downloads: { title: "Downloads", icon: "download", keep: 60, el: "dl", run: "ui:downloads" },
  newtab: { title: "New tab", icon: "plus", key: "new-tab", keep: 40, run: "cmd:new_tab" },
  sidebar: { title: "Sidebar", icon: "sidebar", key: "toggle-vertical-tabs", keep: 35, run: "cmd:toggle_vertical_tabs" },
  split: { title: "Split view", icon: "split", key: "toggle-split", keep: 35, run: "cmd:toggle_split" },
  translate: { title: "Translate page", short: "Translate", icon: "languages", key: "translate", keep: 20, run: "menu:translate" },
  copylink: { title: "Copy link", icon: "link", key: "copy-link", keep: 25, run: "menu:copy-link" },
  print: { title: "Print…", short: "Print", icon: "printer", key: "print", keep: 10, run: "menu:print" },
  find: { title: "Find in page", short: "Find", icon: "search", key: "find", keep: 15, run: "menu:find" },
  history: { title: "History", icon: "history", key: "show-history", keep: 20, run: "menu:show-history" },
  bookmarksbar: { title: "Bookmarks bar", icon: "bookmarks-bar", key: "toggle-bookmarks", keep: 10, run: "menu:toggle-bookmarks" },
  private: { title: "New private tab", short: "Private tab", icon: "venetian-mask", key: "new-incognito", keep: 30, run: "menu:new-incognito" },
  zoom: {
    title: "Zoom",
    icon: "zoom-in",
    keep: 15,
    parts: [
      { id: "zoom-out", title: "Zoom out", icon: "zoom-out", key: "zoom-out", run: "menu:zoom-out" },
      { id: "zoom-in", title: "Zoom in", icon: "zoom-in", key: "zoom-in", run: "menu:zoom-in" },
    ],
  },
  spacer: { title: "Flexible space", spacer: true },
};

/// The order the settings page offers the items that aren't in the toolbar.
export const ITEM_ORDER = Object.keys(ITEMS);

/// Same rules as `toolbar::sanitize`: known ids, each once (a few spacers),
/// the address field always present.
export function sanitizeToolbar(list) {
  const out = [];
  let spacers = 0;
  for (const raw of Array.isArray(list) ? list : DEFAULT_TOOLBAR) {
    const id = String(raw).trim().toLowerCase();
    if (!ITEMS[id]) continue;
    if (id === "spacer") {
      if (spacers === 3) continue;
      spacers++;
    } else if (out.includes(id)) continue;
    out.push(id);
  }
  if (!out.includes("address")) {
    let at = 0;
    while (at < out.length && ["back", "forward", "reload", "home"].includes(out[at])) at++;
    out.splice(at, 0, "address");
  }
  return out;
}

/// The single action an item (or a zoom half) runs.
export function actionOf(id) {
  if (ITEMS[id]) return ITEMS[id].run || "";
  return ITEMS.zoom.parts.find((p) => p.id === id)?.run || "";
}

/**
 * The chrome's toolbar.
 * @param {object} o
 * @param {(id: string) => void} o.run  run an item's action (chrome.js)
 * @param {(text: string, action: string) => string} o.tip  tooltip with shortcut
 * @returns {{ apply(list: string[]): void, fit(shape: string, fullscreen: boolean): string[],
 *            overflow(): {id: string, text: string}[], renderTips(): void,
 *            setState(s: {split: boolean}): void }}
 */
export function createToolbar({ run, tip }) {
  const toolbar = document.getElementById("toolbar");
  const addressBox = document.getElementById("address-box");
  const badge = document.getElementById("private-badge");
  const profileBadge = document.getElementById("profile-badge");
  const menuBtn = document.getElementById("menu");
  const sidebarToggle = document.getElementById("sidebar-toggle");
  const made = new Map(); // id → element we created
  let list = DEFAULT_TOOLBAR.slice();
  let overflowed = [];
  // Buttons with an "on" state: split view while the active tab is in a pair.
  let state = { split: false };

  function button(item, id) {
    const b = document.createElement("button");
    b.className = "icon tb-made";
    b.dataset.run = id;
    b.innerHTML = icon(item.icon);
    b.setAttribute("aria-label", item.title);
    return b;
  }

  /// The element for item `id` (created on first use), `n`-th spacer.
  function elementFor(id, n) {
    const item = ITEMS[id];
    if (item.el) return document.getElementById(item.el);
    const key = id === "spacer" ? `spacer${n}` : id;
    let el = made.get(key);
    if (!el) {
      if (item.spacer) {
        el = document.createElement("div");
        el.className = "tb-spacer";
        el.setAttribute("data-tauri-drag-region", "");
      } else if (item.parts) {
        el = document.createElement("div");
        el.className = "tb-group";
        el.append(...item.parts.map((p) => button(p, p.id)));
      } else {
        el = button(item, id);
      }
      made.set(key, el);
    }
    return el;
  }

  toolbar.addEventListener("click", (e) => {
    const b = e.target.closest?.(".tb-made");
    if (b && !b.disabled) run(b.dataset.run);
  });

  /// Put the buttons in `next`'s order; hide the ones not in it.
  function apply(next) {
    list = sanitizeToolbar(next);
    const order = [sidebarToggle];
    let spacers = 0;
    let after = false;
    const used = new Set();
    for (const id of list) {
      if (id === "address") {
        order.push(addressBox, badge, profileBadge);
        after = true;
        continue;
      }
      const el = elementFor(id, spacers);
      if (id === "spacer") spacers++;
      el.dataset.item = id;
      el.classList.toggle("after-address", after);
      el.hidden = false;
      used.add(el);
      order.push(el);
    }
    // Built-in buttons the user took out stay in the DOM (chrome.js keeps
    // painting them), hidden; made ones that are no longer used go away.
    for (const id of Object.keys(ITEMS)) {
      const el = ITEMS[id].el && document.getElementById(ITEMS[id].el);
      if (el && !used.has(el)) {
        el.hidden = true;
        order.push(el);
      }
    }
    for (const [key, el] of made) {
      if (!used.has(el)) {
        el.remove();
        made.delete(key);
      }
    }
    // Anything else someone put in the toolbar keeps its place before ☰.
    for (const kid of toolbar.children) if (!order.includes(kid) && kid !== menuBtn) order.push(kid);
    order.push(menuBtn);
    // Only touch the DOM when the order really changed.
    const kids = toolbar.children;
    let same = kids.length === order.length;
    for (let i = 0; same && i < order.length; i++) same = kids[i] === order[i];
    if (!same) toolbar.replaceChildren(...order);
    renderTips();
    renderState();
  }

  /// "On" buttons: the filled icon, in the accent (styles.css `.tb-made.on`).
  function setState(next) {
    state = { ...state, ...next };
    renderState();
  }
  function renderState() {
    const b = made.get("split");
    if (!b || b.getAttribute("aria-pressed") === String(state.split)) return;
    b.classList.toggle("on", state.split);
    b.innerHTML = icon(ITEMS.split.icon, { filled: state.split });
    b.setAttribute("aria-pressed", String(state.split));
  }

  /// Collapse what doesn't fit `shape`'s row into ☰ (least `keep` first,
  /// later in the row first on a tie). Returns the collapsed item ids.
  function fit(shape, fullscreen) {
    for (const el of toolbar.querySelectorAll(".overflowed")) el.classList.remove("overflowed");
    overflowed = [];
    if (shape === "rail" || shape === "app") return overflowed;
    const width = (el) => (el && !el.hidden && el.offsetParent !== null ? el.getBoundingClientRect().width : 0);
    const cs = getComputedStyle(document.documentElement);
    const px = (name, fallback) => parseFloat(cs.getPropertyValue(name)) || fallback;
    let avail;
    let fixed = width(menuBtn);
    // The sidebar's first row holds the buttons; the address (and the star
    // beside it) have a row of their own.
    const inRow = (id) => id !== "address" && !(shape === "sidebar" && id === "star");
    if (shape === "sidebar") {
      const sidebar = px("--sidebar-w", 256);
      avail = sidebar - 2 * px("--space-2", 8) - (fullscreen ? 0 : px("--lights-room", 68));
      fixed += width(sidebarToggle) + (document.body.classList.contains("private") ? 26 : 0) + (width(profileBadge) ? 26 : 0);
    } else {
      const row = shape === "compact" ? document.getElementById("bars") : toolbar;
      const cr = row.getBoundingClientRect();
      const pad = parseFloat(getComputedStyle(row).paddingLeft) + parseFloat(getComputedStyle(row).paddingRight);
      avail = cr.width - pad;
      // The address field keeps a usable width (compact: its own narrow
      // width); compact keeps room for a few tabs and "+".
      // compact keeps room for a few tabs (a fifth of the window, 96–240px)
      // and "+".
      const tabsMin = Math.min(240, Math.max(96, innerWidth * 0.2));
      fixed +=
        (shape === "compact" ? width(addressBox) + tabsMin + px("--h-md", 28) : px("--address-min", 240)) +
        width(badge) +
        width(profileBadge);
    }
    const gap = shape === "sidebar" ? 0 : px("--space-05", 2);
    // Spacers take their least width (they only fill what is left).
    for (const el of toolbar.querySelectorAll(".tb-spacer")) {
      if (!el.hidden) fixed += parseFloat(getComputedStyle(el).minWidth) + gap || 0;
    }
    const items = list
      .map((id, i) => ({ id, i, el: id === "address" ? null : toolbar.querySelector(`[data-item="${id}"]`) }))
      .filter((x) => x.el && inRow(x.id) && ITEMS[x.id] && !ITEMS[x.id].spacer);
    let used = fixed + items.reduce((a, x) => a + (width(x.el) ? width(x.el) + gap : 0), 0);
    const byKeep = items
      .filter((x) => width(x.el))
      .sort((a, b) => ITEMS[a.id].keep - ITEMS[b.id].keep || b.i - a.i);
    for (const x of byKeep) {
      if (used <= avail) break;
      used -= width(x.el) + gap;
      x.el.classList.add("overflowed");
      overflowed.push(x.id);
    }
    overflowed.sort((a, b) => list.indexOf(a) - list.indexOf(b));
    return overflowed;
  }

  /// Rows for the ☰ menu: the collapsed items, in toolbar order.
  function overflow() {
    const rows = [];
    for (const id of overflowed) {
      const item = ITEMS[id];
      for (const p of item.parts || [item]) {
        rows.push({ id: `tb-${p.id || id}`, text: p.title });
      }
    }
    return rows;
  }

  function renderTips() {
    for (const [, el] of made) {
      for (const b of el.matches(".tb-made") ? [el] : el.querySelectorAll(".tb-made")) {
        const id = b.dataset.run;
        const item = ITEMS[id] || ITEMS.zoom.parts.find((p) => p.id === id);
        const t = tip(item.title, item.key);
        if (b.title !== t) b.title = t;
      }
    }
    const collapse = document.body.classList.contains("collapsed") ? "Expand sidebar" : "Collapse sidebar";
    const t = tip(collapse, "toggle-sidebar-collapse");
    if (sidebarToggle.title !== t) {
      sidebarToggle.title = t;
      sidebarToggle.setAttribute("aria-label", collapse);
    }
  }

  return { apply, fit, overflow, renderTips, setState, list: () => list };
}
