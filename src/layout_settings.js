// Settings ▸ Tabs & layout ▸ Layout and ▸ Toolbar.
//
// Layout: four cards, each a small live drawing of that layout in the
// current colour theme (the same idea as the colour-theme cards), plus the
// options of the chosen one (the sidebar's rail, what zen reveals).
//
// Toolbar: a live preview of the row — drag a button to move it, or select
// it and use the arrows (⌥← / ⌥→ on the keyboard, ⌫ removes) — and the
// buttons that aren't in it, to add. The address field and ☰ always stay.
// Saved as `settings.toolbar` (toolbar.rs keeps it sane).

import { icon } from "./icons.js";
import { WINDOWS } from "./platform.js";
import { DEFAULT_TOOLBAR, ITEM_ORDER, ITEMS, sanitizeToolbar } from "./toolbar.js";

const LAYOUTS = [
  { id: "standard", name: "Standard", desc: "Tabs above the toolbar" },
  { id: "compact", name: "Compact", desc: "Tabs and toolbar in one row" },
  { id: "sidebar", name: "Sidebar", desc: "Tabs down the left" },
  { id: "zen", name: "Zen", desc: "Just the page; the rest on demand" },
];

/// The miniature: a window with its buttons (on Windows at the right), then
/// the layout's shapes.
function drawing(id) {
  const buttons = `<span class="lp-dots${WINDOWS ? " win" : ""}"><i></i><i></i><i></i></span>`;
  const [dots, right] = WINDOWS ? ["", buttons] : [buttons, ""];
  const tabs = '<span class="lp-tab on"></span><span class="lp-tab"></span><span class="lp-tab"></span>';
  const page = '<span class="lp-page"><span class="lp-line"></span><span class="lp-line short"></span></span>';
  switch (id) {
    case "compact":
      return `<span class="lp-row">${dots}<span class="lp-addr narrow"></span>${tabs}${right}</span>${page}`;
    case "sidebar":
      return (
        `<span class="lp-side">${dots}<span class="lp-addr"></span>` +
        '<span class="lp-tab on"></span><span class="lp-tab"></span><span class="lp-tab"></span><span class="lp-tab"></span></span>' +
        (right ? `<span class="lp-beside">${right}${page}</span>` : page)
      );
    case "zen":
      return `<span class="lp-edge"></span>${page}`;
    default:
      return `<span class="lp-row">${dots}${tabs}${right}</span><span class="lp-row"><span class="lp-addr"></span></span>${page}`;
  }
}

/**
 * @param {object} o
 * @param {() => object} o.get   the settings object (live)
 * @param {() => Promise<void>} o.save
 */
export function initLayoutSettings({ get, save }) {
  const $ = (id) => document.getElementById(id);
  let picked = -1; // index in the toolbar list of the selected button

  // ---- layout ----------------------------------------------------------------
  function renderLayouts() {
    const s = get();
    const cur = s.layout || "standard";
    $("layouts").replaceChildren(
      ...LAYOUTS.map(({ id, name, desc }) => {
        const b = document.createElement("button");
        b.className = "lay" + (id === cur ? " sel" : "");
        b.setAttribute("role", "radio");
        b.setAttribute("aria-checked", String(id === cur));
        b.title = desc;
        b.innerHTML =
          `<span class="lay-prev lay-${id}" data-palette="${s.palette || "foxlite"}">${drawing(id)}` +
          `<span class="pal-check">${icon("check")}</span></span><span class="pal-name"></span>`;
        b.querySelector(".pal-name").textContent = name;
        b.addEventListener("click", () => pickLayout(id));
        return b;
      })
    );
    $("collapse-row").hidden = cur !== "sidebar";
    $("sidebarcollapsed").checked = !!s.sidebar_collapsed;
    $("zenfrom-row").hidden = cur !== "zen";
    for (const b of $("zenfrom").querySelectorAll("button")) {
      const on = b.dataset.v === (s.zen_from || "standard");
      b.classList.toggle("active", on);
      b.setAttribute("aria-pressed", String(on));
    }
  }

  async function pickLayout(id) {
    const s = get();
    // Zen picked from another layout reveals that one (as the View menu does).
    if (id === "zen" && s.layout !== "zen") s.zen_from = s.layout || "standard";
    s.layout = id;
    renderLayouts();
    await save();
  }

  // Arrow keys move between the cards (a radio group).
  $("layouts").addEventListener("keydown", (e) => {
    const i = LAYOUTS.findIndex((l) => l.id === (get().layout || "standard"));
    const d = e.key === "ArrowRight" || e.key === "ArrowDown" ? 1 : e.key === "ArrowLeft" || e.key === "ArrowUp" ? -1 : 0;
    if (!d) return;
    e.preventDefault();
    const next = LAYOUTS[(i + d + LAYOUTS.length) % LAYOUTS.length].id;
    pickLayout(next).then(() => $("layouts").querySelector(".lay.sel")?.focus());
  });
  $("sidebarcollapsed").addEventListener("change", (e) => {
    get().sidebar_collapsed = e.target.checked;
    save();
  });
  $("zenfrom").addEventListener("click", (e) => {
    const v = e.target.closest("button")?.dataset.v;
    if (!v) return;
    get().zen_from = v;
    renderLayouts();
    save();
  });

  // ---- toolbar -----------------------------------------------------------------
  const list = () => sanitizeToolbar(get().toolbar);

  async function setList(next, select) {
    get().toolbar = sanitizeToolbar(next);
    picked = select ?? -1;
    renderToolbar();
    await save();
  }

  function itemEl(id, i) {
    const item = ITEMS[id];
    const el = document.createElement("div");
    el.className = "tb-item";
    el.dataset.i = i;
    el.setAttribute("role", "option");
    el.setAttribute("aria-label", item.title);
    el.setAttribute("aria-selected", String(i === picked));
    el.tabIndex = i === picked || (picked < 0 && i === 0) ? 0 : -1;
    el.draggable = true;
    el.title = item.title;
    if (id === "address") {
      el.classList.add("tb-addr");
      el.innerHTML = `${icon("lock", { filled: true })}<span>Address field</span>`;
    } else if (item.spacer) {
      el.classList.add("tb-space");
      el.innerHTML = "<span>Space</span>";
    } else if (item.parts) {
      el.classList.add("tb-pair");
      el.innerHTML = item.parts.map((p) => `<span class="tb-btn">${icon(p.icon)}</span>`).join("");
    } else {
      el.innerHTML = `<span class="tb-btn">${icon(item.icon)}</span>`;
    }
    if (i === picked) el.classList.add("picked");
    return el;
  }

  function renderToolbar() {
    const l = list();
    if (picked >= l.length) picked = l.length - 1;
    const menu = document.createElement("div");
    menu.className = "tb-item tb-fixed";
    menu.title = "The menu — always last";
    menu.innerHTML = `<span class="tb-btn">${icon("menu")}</span>`;
    $("tb-preview").replaceChildren(...l.map(itemEl), menu);
    // Selection tools.
    const id = l[picked];
    $("tb-picked").textContent = id ? ITEMS[id].title : "Select a button to move or remove it.";
    $("tb-left").disabled = !id || picked === 0;
    $("tb-right").disabled = !id || picked === l.length - 1;
    $("tb-remove").disabled = !id || id === "address";
    // What can be added: everything not there (a space always can).
    $("tb-avail").replaceChildren(
      ...ITEM_ORDER.filter((x) => x !== "address" && (x === "spacer" || !l.includes(x))).map((x) => {
        const item = ITEMS[x];
        const b = document.createElement("button");
        b.className = "tb-chip";
        b.dataset.id = x;
        b.draggable = true;
        b.title = `Add ${item.title.replace(/…$/, "")} to the toolbar`;
        b.innerHTML = `${item.spacer ? icon("plus") : icon(item.icon)}<span></span>`;
        b.querySelector("span").textContent = item.short || item.title.replace(/…$/, "");
        return b;
      })
    );
    $("tb-reset").disabled = JSON.stringify(l) === JSON.stringify(DEFAULT_TOOLBAR);
  }

  function move(d) {
    const l = list();
    const j = picked + d;
    if (picked < 0 || j < 0 || j >= l.length) return;
    [l[picked], l[j]] = [l[j], l[picked]];
    setList(l, j).then(focusPicked);
  }
  function remove() {
    const l = list();
    if (picked < 0 || l[picked] === "address") return;
    l.splice(picked, 1);
    setList(l, Math.min(picked, l.length - 1)).then(focusPicked);
  }
  function focusPicked() {
    $("tb-preview").querySelector(`.tb-item[data-i="${picked}"]`)?.focus();
  }

  $("tb-preview").addEventListener("click", (e) => {
    const el = e.target.closest(".tb-item[data-i]");
    if (!el) return;
    picked = parseInt(el.dataset.i, 10);
    renderToolbar();
    focusPicked();
  });
  $("tb-preview").addEventListener("keydown", (e) => {
    const l = list();
    if (picked < 0) picked = 0;
    if (e.altKey && (e.key === "ArrowLeft" || e.key === "ArrowRight")) {
      e.preventDefault();
      move(e.key === "ArrowLeft" ? -1 : 1);
    } else if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
      e.preventDefault();
      picked = Math.max(0, Math.min(l.length - 1, picked + (e.key === "ArrowLeft" ? -1 : 1)));
      renderToolbar();
      focusPicked();
    } else if (e.key === "Backspace" || e.key === "Delete") {
      e.preventDefault();
      remove();
    }
  });
  $("tb-left").addEventListener("click", () => move(-1));
  $("tb-right").addEventListener("click", () => move(1));
  $("tb-remove").addEventListener("click", remove);
  $("tb-reset").addEventListener("click", () => setList(DEFAULT_TOOLBAR.slice()));
  $("tb-avail").addEventListener("click", (e) => {
    const id = e.target.closest(".tb-chip")?.dataset.id;
    if (!id) return;
    const l = list();
    l.push(id);
    setList(l, l.length - 1);
  });

  // Drag to reorder (and drag a chip in to add it where it drops).
  const preview = $("tb-preview");
  function dropIndex(x, y) {
    const items = [...preview.querySelectorAll(".tb-item[data-i]")];
    for (const el of items) {
      const r = el.getBoundingClientRect();
      if (y < r.top) return parseInt(el.dataset.i, 10);
      if (y <= r.bottom && x < r.left + r.width / 2) return parseInt(el.dataset.i, 10);
    }
    return items.length;
  }
  let dragFrom = null;
  preview.addEventListener("dragstart", (e) => {
    const el = e.target.closest(".tb-item[data-i]");
    if (!el) return;
    dragFrom = parseInt(el.dataset.i, 10);
    e.dataTransfer.setData("text/x-foxlite-toolbar", el.dataset.i);
    e.dataTransfer.effectAllowed = "move";
    el.classList.add("dragging");
  });
  $("tb-avail").addEventListener("dragstart", (e) => {
    const id = e.target.closest(".tb-chip")?.dataset.id;
    if (!id) return;
    dragFrom = null;
    e.dataTransfer.setData("text/x-foxlite-toolbar-add", id);
    e.dataTransfer.effectAllowed = "copy";
  });
  preview.addEventListener("dragover", (e) => {
    const types = e.dataTransfer.types;
    if (!types.includes("text/x-foxlite-toolbar") && !types.includes("text/x-foxlite-toolbar-add")) return;
    e.preventDefault();
    const at = dropIndex(e.clientX, e.clientY);
    for (const el of preview.querySelectorAll(".tb-item")) {
      el.classList.toggle("drop-before", parseInt(el.dataset.i, 10) === at);
    }
    preview.classList.toggle("drop-end", at >= list().length);
  });
  const clearMarks = () => {
    for (const el of preview.querySelectorAll(".drop-before, .dragging")) el.classList.remove("drop-before", "dragging");
    preview.classList.remove("drop-end");
  };
  preview.addEventListener("dragleave", (e) => {
    if (!preview.contains(e.relatedTarget)) clearMarks();
  });
  document.addEventListener("dragend", clearMarks);
  preview.addEventListener("drop", (e) => {
    e.preventDefault();
    clearMarks();
    const l = list();
    let at = dropIndex(e.clientX, e.clientY);
    const add = e.dataTransfer.getData("text/x-foxlite-toolbar-add");
    if (add) {
      l.splice(at, 0, add);
      setList(l, at);
      return;
    }
    if (dragFrom === null) return;
    const [id] = l.splice(dragFrom, 1);
    if (dragFrom < at) at -= 1;
    l.splice(at, 0, id);
    setList(l, at);
  });

  return {
    /// Settings arrived or changed elsewhere (menu, another window).
    render() {
      renderLayouts();
      renderToolbar();
    },
  };
}
