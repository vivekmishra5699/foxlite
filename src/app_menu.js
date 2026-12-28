// The ☰ menu on Windows: a panel of the chrome's own over the page, where a
// Mac pops a native menu and has a menu bar. What is in it, and what a row
// does, is the backend's (menu.rs, the same menu for both); here it gets its
// icons, the zoom row, and pages that take the place of submenus.

import { icon } from "./icons.js";
import { invoke } from "./ipc.js";
import { ITEMS } from "./toolbar.js";
import { paintFavicon } from "./util.js";

const ICON = {
  "update-open": "download",
  "new-tab": "plus",
  "new-window": "app-window",
  "new-incognito": "venetian-mask",
  "menu-profiles": "users",
  "menu-history": "history",
  "menu-bookmarks": "bookmarks-bar",
  downloads: "download",
  find: "search",
  print: "printer",
  "menu-zoom": "zoom-in",
  "menu-layout": "layout",
  "menu-split": "split",
  "menu-more": "wrench",
  settings: "settings",
  exit: "log-out",
  "show-history": "history",
  "reopen-tab": "rotate-ccw",
  "reopen-session": "app-window",
  bookmark: "star",
  "manage-bookmarks": "pencil",
  "profile-manage": "settings",
  "toggle-split": "split",
  "install-app": "app-window",
  "open-file": "folder-open",
  "fill-password": "key",
  "search-tabs": "search",
  "new-tab-group": "folder",
  "free-memory": "moon",
  reader: "reader",
  translate: "languages",
  "copy-link": "link",
  reload: "rotate-cw",
  "reload-nocache": "rotate-cw",
  "clear-site-data": "trash-2",
  devtools: "code",
  "view-source": "file",
  // An installed app's window.
  "open-in-foxlite": "globe",
  "reset-permissions": "shield",
  "uninstall-app": "trash-2",
};

const ZOOM = ["zoom-out", "zoom-reset", "zoom-in"];
const LINE = { id: "" };

/// `place(height)`: put the panel under its button and make room for it over
/// the page (`null`: give the room back). `keysOf(id)`: a row's shortcut.
export function createAppMenu({ panel, button, place, keysOf, zoomOf, overflow }) {
  const calm = window.matchMedia("(prefers-reduced-motion: reduce)");
  let open = false;
  let asked = 0; // (closed again before the rows came)
  let byKeys = false; // the last thing used was the keyboard
  let pages = []; // the menu, and the submenus gone into: the last one shows
  let rowOf = new Map(); // a row's element → the row

  async function show({ keys = false } = {}) {
    const ask = ++asked;
    const [rows, height] = await invoke("menu_rows", { overflow: overflow() });
    if (ask !== asked) return;
    open = true;
    byKeys = keys;
    pages = [{ title: "", rows: withZoom(rows) }];
    paint();
    panel.classList.add("show");
    button.setAttribute("aria-expanded", "true");
    place(height);
    focusFirst();
  }

  function hide() {
    asked++;
    if (!open) return;
    open = false;
    panel.classList.remove("show");
    panel.replaceChildren();
    rowOf.clear();
    button.setAttribute("aria-expanded", "false");
    place(null);
  }

  /// An installed app's menu has the three zoom items in a row of their own.
  function withZoom(rows) {
    const at = rows.findIndex((r) => ZOOM.includes(r.id));
    if (at < 0) return rows;
    const rest = rows.filter((r) => !ZOOM.includes(r.id));
    rest.splice(at, 0, { id: "menu-zoom", text: "Zoom" });
    return rest;
  }

  // ---- drawing ----------------------------------------------------------------
  /// `way`: 1 into a submenu, -1 back out, 0 the menu has just opened.
  function paint(way = 0) {
    const { title, rows } = pages.at(-1);
    const page = document.createElement("div");
    page.className = "am-page";
    rowOf = new Map();
    if (title) {
      page.append(rowEl({ id: "back", text: title, back: true }));
    }
    rows.forEach((r, i) => {
      if (r.id === "menu-zoom") page.append(zoomEl());
      else if (r.id) page.append(rowEl(r));
      // (The recently closed tabs come last, after a line: it says so.)
      else if (rows[i + 1]?.id.startsWith("closed-")) page.append(headEl("Recently closed"));
      else page.append(lineEl());
    });
    const before = panel.offsetHeight;
    panel.setAttribute("aria-label", title || "Menu");
    panel.replaceChildren(page);
    if (!way || calm.matches) return;
    const how = { duration: 160, easing: "cubic-bezier(0.2, 0.8, 0.2, 1)" };
    panel.animate([{ height: `${before}px` }, { height: `${panel.offsetHeight}px` }], how);
    page.animate([{ opacity: 0, transform: `translateX(${way * 16}px)` }, { opacity: 1, transform: "none" }], how);
  }

  function lineEl() {
    const el = document.createElement("div");
    el.className = "am-line";
    el.setAttribute("role", "separator");
    return el;
  }

  function headEl(text) {
    const el = document.createElement("div");
    el.className = "am-head";
    el.textContent = text;
    return el;
  }

  function rowEl(r) {
    const el = document.createElement("button");
    el.className = "am-row";
    el.tabIndex = -1;
    el.disabled = !!r.off;
    el.dataset.id = r.id;
    const checks = r.on === true || r.on === false;
    el.setAttribute("role", checks ? "menuitemcheckbox" : "menuitem");
    if (checks) el.setAttribute("aria-checked", String(r.on));
    const mark = document.createElement("span");
    mark.className = "am-mark";
    if (r.back) mark.innerHTML = icon("chevron-left");
    else if (r.on) mark.innerHTML = icon("check");
    else if (r.url) paintFavicon(mark, r.favicon);
    else if (r.folder !== undefined) mark.innerHTML = icon("folder");
    else if (!checks) mark.innerHTML = icon(ICON[r.id] || ITEMS[r.id.replace(/^tb-/, "")]?.icon || "");
    const text = document.createElement("span");
    text.className = "am-text";
    text.textContent = r.text;
    if (r.url) el.title = r.url;
    el.append(mark, text);
    if (deeper(r)) {
      el.setAttribute("aria-haspopup", "menu");
      const chevron = document.createElement("span");
      chevron.className = "am-more";
      chevron.innerHTML = icon("chevron-right");
      el.append(chevron);
    } else if (!r.back && keysOf(r.id)) {
      const keys = document.createElement("span");
      keys.className = "am-keys";
      keys.textContent = keysOf(r.id);
      el.append(keys);
    }
    if (r.back) el.classList.add("am-back");
    if (r.id === "update-open") el.classList.add("am-update");
    rowOf.set(el, r);
    return el;
  }

  function zoomEl() {
    const el = document.createElement("div");
    el.className = "am-row am-zoom";
    el.setAttribute("role", "group");
    el.setAttribute("aria-label", "Zoom");
    const mark = document.createElement("span");
    mark.className = "am-mark";
    mark.innerHTML = icon(ICON["menu-zoom"]);
    const text = document.createElement("span");
    text.className = "am-text";
    text.textContent = "Zoom";
    el.append(mark, text);
    for (const [id, title, glyph] of [
      ["zoom-out", "Zoom out", "minus"],
      ["zoom-reset", "Actual size", ""],
      ["zoom-in", "Zoom in", "plus"],
      ["fullscreen", "Full screen", "maximize"],
    ]) {
      const b = document.createElement("button");
      b.tabIndex = -1;
      b.dataset.id = id;
      b.setAttribute("role", "menuitem");
      b.setAttribute("aria-label", title);
      const keys = id === "fullscreen" ? "F11" : keysOf(id);
      b.title = keys ? `${title} (${keys})` : title;
      if (glyph) b.innerHTML = icon(glyph);
      else b.textContent = percent();
      el.append(b);
    }
    return el;
  }
  const percent = () => `${Math.round(zoomOf() * 100)}%`;

  /// The page's zoom may have changed.
  function refresh() {
    const el = open && panel.querySelector('[data-id="zoom-reset"]');
    if (el && el.textContent !== percent()) el.textContent = percent();
  }

  // ---- what a row does -----------------------------------------------------------
  const deeper = (r) => !!r.rows?.length || r.folder !== undefined;

  async function into(r) {
    let rows = r.rows || [];
    const folder = r.folder ?? (r.id === "menu-bookmarks" ? 0 : null);
    if (folder !== null) {
      const ask = asked;
      const nodes = await invoke("bookmarks_in", { folder });
      if (ask !== asked) return;
      const found = nodes.map((n) =>
        n.kind === "folder"
          ? { id: `folder-${n.id}`, text: n.title, folder: n.id }
          : { id: `bm-open-${n.id}`, text: n.title.trim() || n.url, url: n.url, favicon: n.favicon }
      );
      if (rows.length && found.length) rows = [...rows, LINE, ...found];
      else if (!rows.length) {
        const all = { id: `bm-openall-${folder}`, text: "Open All in Tabs" };
        const none = { id: "none", text: "Nothing in this folder", off: true };
        rows = nodes.some((n) => n.kind === "bookmark") ? [...found, LINE, all] : found.length ? found : [none];
      }
    }
    pages.at(-1).at = r.id;
    pages.push({ title: r.text, rows });
    paint(1);
    focusFirst();
  }

  function back() {
    if (pages.length < 2) return;
    pages.pop();
    paint(-1);
    const from = panel.querySelector(`[data-id="${pages.at(-1).at}"]`);
    from?.scrollIntoView({ block: "nearest" });
    (byKeys && from ? from : panel).focus({ preventScroll: true });
  }

  async function pick(el) {
    const r = rowOf.get(el);
    // (The zoom row's buttons: once is often not enough.)
    if (!r) return invoke("run_menu_row", { id: el.dataset.id });
    if (r.back) return back();
    if (deeper(r)) return into(r);
    hide();
    // The page has the keyboard again, unless what was picked wants it.
    await invoke("focus_page");
    invoke("run_menu_row", { id: r.id });
  }

  // ---- mouse and keyboard ---------------------------------------------------------
  // One row is lit at a time, whichever of the two moved last: it has the focus.
  const rowsNow = () => [...panel.querySelectorAll(".am-row")].filter((el) => !el.disabled);
  const focusOn = (el) => (el?.classList.contains("am-zoom") ? el.querySelector('[data-id="zoom-in"]') : el)?.focus();

  function focusFirst() {
    const first = rowsNow().find((el) => !el.classList.contains("am-back"));
    if (byKeys && first) focusOn(first);
    else panel.focus({ preventScroll: true });
  }

  panel.addEventListener("pointermove", (e) => {
    if (!e.movementX && !e.movementY) return; // (the page slid under it)
    byKeys = false;
    const el = e.target.closest("button:not(:disabled)");
    if (el !== document.activeElement) (el || panel).focus({ preventScroll: true });
  });
  panel.addEventListener("pointerleave", () => open && panel.focus({ preventScroll: true }));
  panel.addEventListener("click", (e) => {
    const el = e.target.closest("button");
    if (el) pick(el);
  });
  panel.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    e.stopPropagation();
  });

  panel.addEventListener("keydown", (e) => {
    if (e.ctrlKey || e.altKey || e.metaKey) return;
    const at = document.activeElement;
    const row = at.closest?.(".am-row");
    const rows = rowsNow();
    const step = (by) => {
      const i = rows.indexOf(row);
      focusOn(rows[i < 0 ? (by > 0 ? 0 : rows.length - 1) : (i + by + rows.length) % rows.length]);
    };
    const zoom = row?.classList.contains("am-zoom") ? [...row.querySelectorAll("button")] : null;
    byKeys = true;
    if (e.key === "ArrowDown" || (e.key === "Tab" && !e.shiftKey)) step(1);
    else if (e.key === "ArrowUp" || e.key === "Tab") step(-1);
    else if (e.key === "Home" || e.key === "PageUp") focusOn(rows[0]);
    else if (e.key === "End" || e.key === "PageDown") focusOn(rows.at(-1));
    else if (zoom && (e.key === "ArrowLeft" || e.key === "ArrowRight")) {
      const to = zoom.indexOf(at) + (e.key === "ArrowRight" ? 1 : -1);
      zoom[Math.max(0, Math.min(zoom.length - 1, to))].focus();
    } else if (e.key === "ArrowRight") {
      if (rowOf.has(row) && deeper(rowOf.get(row))) pick(row);
    } else if (e.key === "ArrowLeft" || e.key === "Backspace") back();
    else if (e.key === "Escape") {
      hide();
      invoke("focus_page");
    } else if (e.key.length === 1 && e.key !== " ") {
      // A letter: the next row that starts with it.
      const from = rows.indexOf(row) + 1;
      const letter = e.key.toLocaleLowerCase();
      const next = [...rows.slice(from), ...rows.slice(0, from)].find((el) =>
        el.querySelector(".am-text").textContent.toLocaleLowerCase().startsWith(letter)
      );
      focusOn(next);
    } else return; // (Enter and the space bar press the button.)
    e.preventDefault();
    e.stopPropagation();
  });

  return {
    show,
    hide,
    refresh,
    isOpen: () => open,
    toggle: (how) => (open ? hide() : show(how)),
  };
}
