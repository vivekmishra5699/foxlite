// Settings page. Reads/writes persisted settings over IPC; the backend
// broadcasts `settings-changed` so the chrome + other pages update live.

import { PALETTES, applyAppearance, ownThemes } from "./appearance.js";
import { initBlocklistSettings } from "./blocklist_settings.js";
import { brand, icon, loadBrands, paintIcons } from "./icons.js";
import { invoke, listen } from "./ipc.js";
import { initLayoutSettings } from "./layout_settings.js";
import { initPanes } from "./panes.js";
import { initPasswordsSettings } from "./passwords_settings.js";
import { WINDOWS, fitPage, here } from "./platform.js";
import { initPrivacySettings } from "./privacy_settings.js";
import { inThisProfile, initProfilesSettings } from "./profiles_settings.js";
import { initSystemSettings } from "./system.js";
import { newTheme, themeEditor } from "./theme_editor.js";
import { WALLPAPERS, changedFields, hostOf, paintFavicon, wallpaperCss } from "./util.js";
import { initWebAppsSettings } from "./webapps_settings.js";
import { initAgentsSettings } from "./agents_settings.js";

// Curated accent palette + a custom picker.
const ACCENTS = [
  "#d97b32", "#5b9dff", "#3fc7c0", "#57c785",
  "#e0b23a", "#ff6b6b", "#8b93a7", "#a78bfa",
];

// (Safari's own is the default: `user_agent.rs`.)
const UA_PRESETS = {
  chrome: `Mozilla/5.0 (${here("Macintosh; Intel Mac OS X 10_15_7", "Windows NT 10.0; Win64; x64")}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36`,
  firefox: `Mozilla/5.0 (${here("Macintosh; Intel Mac OS X 10.15", "Windows NT 10.0; Win64; x64")}; rv:162.0) Gecko/20100101 Firefox/162.0`,
  mobile:
    "Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.2 Mobile/15E148 Safari/604.1",
};

const TRASH = icon("trash-2");

const $ = (id) => document.getElementById(id);
const fmtMB = (b) => `${Math.round(b / 1048576)} MB`;

let settings = null;
// The settings as the backend has them, as far as this page knows (last
// read, or last sent). A save sends only the fields `settings` changed
// against it — a patch — so it can't undo what another window, the menu or
// a shortcut changed meanwhile (README ▸ Guardrails).
let saved = {};
// Layout picker + toolbar editor (layout_settings.js), set up in init().
let layoutSettings = null;
// Agents & automation (agents_settings.js), set up in init().
let agentsSettings = null;
// Saved passwords (passwords_settings.js), set up in init().
let passwordsSettings = null;

/// The settings just read from the backend become this page's copy.
function adopt(s) {
  settings = s;
  saved = structuredClone(s);
}

// ---- toast -------------------------------------------------------------------
let toastTimer;
function toast(msg = "Saved") {
  const el = $("saved");
  el.textContent = msg;
  el.classList.add("show");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove("show"), 1400);
}

async function save() {
  const patch = changedFields(settings, saved);
  if (Object.keys(patch).length) {
    await invoke("set_settings", { patch });
    Object.assign(saved, structuredClone(patch));
  }
  applyAppearance(settings);
  toast();
}

// ---- appearance --------------------------------------------------------------
function renderTheme() {
  for (const b of $("theme").querySelectorAll("button")) {
    const on = b.dataset.v === settings.theme;
    b.classList.toggle("active", on);
    b.setAttribute("aria-pressed", String(on));
  }
}

function renderAccents() {
  const wrap = $("accents");
  const current = (settings.accent || "").toLowerCase();
  // "" = the colour theme's own accent (it has a light and a dark variant).
  const auto = document.createElement("button");
  auto.className = "accent-dot auto" + (current ? "" : " sel");
  auto.title = "The colour theme's accent";
  auto.setAttribute("aria-label", auto.title);
  auto.addEventListener("click", () => setAccent(""));
  const sep = document.createElement("span");
  sep.className = "accent-sep";
  const dots = ACCENTS.map((hex) => {
    const b = document.createElement("button");
    b.className = "accent-dot";
    b.style.background = hex;
    b.title = hex;
    b.setAttribute("aria-label", `Accent ${hex}`);
    if (current === hex.toLowerCase()) {
      b.classList.add("sel");
    }
    b.addEventListener("click", () => setAccent(hex));
    return b;
  });
  // Custom colour picker (a colour wheel), seeded with the current accent.
  const custom = document.createElement("label");
  custom.className = "accent-custom";
  custom.title = "Custom colour";
  if (current && !ACCENTS.includes(current)) custom.classList.add("sel");
  const input = document.createElement("input");
  input.type = "color";
  input.setAttribute("aria-label", "Custom accent colour");
  input.value = /^#[0-9a-f]{6}$/i.test(settings.accent || "") ? settings.accent : "#d97b32";
  input.addEventListener("input", (e) => {
    settings.accent = e.target.value;
    applyAppearance(settings); // live preview
  });
  input.addEventListener("change", (e) => setAccent(e.target.value));
  custom.append(input);
  wrap.replaceChildren(auto, sep, ...dots, custom);
}

async function setAccent(hex) {
  settings.accent = hex;
  renderAccents();
  await save();
}

// Colour themes: each card is a small live preview painted by theme.css with
// that palette (data-palette on the card), in the current light/dark mode.
// The owner's own themes stand after them, and the one that is on has its
// editor below.
const maker = themeEditor();

function renderPalettes() {
  const cur = settings.palette || "ink";
  const own = ownThemes(settings);
  const making = own.find((o) => o.id === cur);
  $("palmake").hidden = !making;
  // (A theme of one's own has its accent among its colours.)
  $("accentrow").hidden = Boolean(making);
  if (making) maker.show(making.theme);
  $("palettes").replaceChildren(
    ...[...PALETTES, ...own].map(({ id, name }) => {
      const b = document.createElement("button");
      b.className = "pal" + (id === cur ? " sel" : "");
      b.setAttribute("role", "radio");
      b.setAttribute("aria-checked", String(id === cur));
      b.innerHTML =
        `<span class="pal-prev" data-palette="${id}">` +
        '<span class="pal-strip"><span class="pal-tab"></span><span class="pal-tab dim"></span><span class="pal-dot"></span></span>' +
        '<span class="pal-page"><span class="pal-line"></span><span class="pal-line short"></span><span class="pal-line accent"></span></span>' +
        `<span class="pal-check">${icon("check")}</span></span><span class="pal-name"></span>`;
      b.querySelector(".pal-name").textContent = name;
      b.addEventListener("click", () => setPalette(id));
      return b;
    }),
    ...(WINDOWS ? [newCard()] : [])
  );
}

function newCard() {
  const b = document.createElement("button");
  b.className = "pal pal-new";
  b.innerHTML = `<span class="pal-prev">${icon("plus")}</span><span class="pal-name">New theme</span>`;
  b.addEventListener("click", async () => {
    try {
      await newTheme(settings);
    } catch {
      return toast("Foxlite keeps 24 themes. Delete one to make another.");
    }
    adopt(await invoke("get_settings"));
    applyAppearance(settings);
    renderPalettes();
    maker.name();
  });
  return b;
}

async function setPalette(id) {
  settings.palette = id;
  // A colour theme brings its own accent; a preset or custom accent would
  // hide it (pick one again afterwards to override).
  settings.accent = "";
  renderPalettes();
  renderAccents();
  layoutSettings?.render(); // the layout previews are drawn in it
  await save();
}

function renderSwatches() {
  const wp = settings.wallpaper;
  $("swatches").replaceChildren(
    ...Object.entries(WALLPAPERS).map(([id, css]) => {
      const el = document.createElement("button");
      const on = wp.kind === "preset" && wp.value === id;
      el.className = "swatch" + (on ? " sel" : "");
      el.style.background = css;
      el.title = id[0].toUpperCase() + id.slice(1);
      el.setAttribute("aria-label", el.title);
      el.setAttribute("aria-pressed", String(on));
      el.addEventListener("click", () => setWallpaper("preset", id));
      return el;
    })
  );
  // Live preview of whatever the home page currently shows.
  $("wppreview").style.background = wallpaperCss(wp);
  $("wptag").textContent =
    wp.kind === "preset"
      ? wp.value[0].toUpperCase() + wp.value.slice(1)
      : wp.kind === "image"
      ? "Your picture"
      : "From the web";
  $("wpurl").value = wp.kind === "url" ? wp.value : "";
}

async function setWallpaper(kind, value) {
  await invoke("set_wallpaper", { kind, value });
  // Re-read: uploaded images come back as a version tag, not the data URL.
  const wp = (await invoke("get_settings")).wallpaper;
  if (kind === "image" && wp.kind !== "image") {
    toast("Unsupported image (use PNG, JPEG, WebP, GIF or AVIF)");
    return;
  }
  settings.wallpaper = wp;
  saved.wallpaper = structuredClone(wp);
  renderSwatches();
  toast("Wallpaper updated");
}

async function initTransparencyRow() {
  if (WINDOWS) return; // (it has no such row)
  const sys = await invoke("system_reduce_transparency").catch(() => false);
  if (sys) {
    $("rtdesc").textContent = "Always on here: your Mac is set to reduce transparency.";
    $("reducetransparency").disabled = true;
    $("reducetransparency").checked = true;
  }
}

// ---- bookmarks manager -------------------------------------------------------
// A tree: folders (collapsible, rename / new subfolder / delete) and
// bookmarks (edit name + address, delete). Drag a bookmark onto a folder to
// move it into it, or onto another bookmark to put it before that one.
const FOLDER_SVG = icon("folder");
const collapsed = new Set();

function countBookmarks(nodes) {
  return nodes.reduce((n, x) => n + (x.kind === "bookmark" ? 1 : countBookmarks(x.children)), 0);
}

function miniButton(label, title, onClick, danger) {
  const b = document.createElement("button");
  b.className = "mini" + (danger ? " danger" : "");
  b.textContent = label;
  b.title = title;
  b.addEventListener("click", (e) => {
    e.stopPropagation();
    onClick();
  });
  return b;
}

async function loadBookmarks() {
  const tree = await invoke("get_bookmark_tree");
  const n = countBookmarks(tree);
  $("bm-count").textContent = n
    ? `${n} bookmark${n === 1 ? "" : "s"}. The top level is the bookmarks bar; drag a bookmark onto a folder to move it.`
    : "None yet. Click the star in the toolbar, or import them below.";
  const el = $("bmtree");
  el.replaceChildren(...renderNodes(tree, 0));
}

function renderNodes(nodes, parent) {
  return nodes.map((node) => (node.kind === "folder" ? folderEl(node) : bookmarkEl(node, parent)));
}

function folderEl(f) {
  const wrap = document.createElement("div");
  wrap.className = "bm-folder" + (collapsed.has(f.id) ? " collapsed" : "");
  const head = document.createElement("div");
  head.className = "bm-head";
  const caret = document.createElement("button");
  caret.className = "caret ghost";
  caret.innerHTML = icon("chevron-down");
  caret.setAttribute("aria-label", `Contents of ${f.title || "Untitled folder"}`);
  caret.setAttribute("aria-expanded", String(!collapsed.has(f.id)));
  const glyph = document.createElement("span");
  glyph.className = "fold-icon";
  glyph.innerHTML = FOLDER_SVG;
  const name = document.createElement("span");
  name.className = "name";
  name.textContent = f.title || "Untitled folder";
  const rename = miniButton("Rename", "Rename folder", async () => {
    const input = document.createElement("input");
    input.value = f.title;
    name.replaceWith(input);
    input.focus();
    input.select();
    const done = async (save) => {
      if (save && input.value.trim()) {
        await invoke("rename_bookmark_folder", { id: f.id, title: input.value.trim() });
        toast("Folder renamed");
      }
      loadBookmarks();
    };
    input.addEventListener("keydown", (e) => {
      if (e.key === "Enter") done(true);
      if (e.key === "Escape") done(false);
    });
    input.addEventListener("blur", () => done(true));
  });
  const sub = miniButton("New folder", "New folder inside", async () => {
    await invoke("add_bookmark_folder", { title: "New folder", parent: f.id });
    collapsed.delete(f.id);
    loadBookmarks();
  });
  const del = miniButton(
    "Delete",
    "Delete folder and everything in it",
    async () => {
      const n = countBookmarks(f.children);
      if (n && !confirm(`Delete “${f.title}” and the ${n} bookmark${n === 1 ? "" : "s"} in it?`)) return;
      await invoke("delete_bookmark_folder", { id: f.id });
      loadBookmarks();
      toast("Folder deleted");
    },
    true
  );
  head.append(caret, glyph, name, rename, sub, del);
  head.addEventListener("click", (e) => {
    if (e.target.closest("button:not(.caret), input")) return;
    collapsed.has(f.id) ? collapsed.delete(f.id) : collapsed.add(f.id);
    wrap.classList.toggle("collapsed");
    caret.setAttribute("aria-expanded", String(!collapsed.has(f.id)));
  });
  // Drop a bookmark here → into this folder.
  head.addEventListener("dragover", (e) => {
    if (!e.dataTransfer.types.includes("text/x-foxlite-bookmark")) return;
    e.preventDefault();
    wrap.classList.add("drop");
  });
  head.addEventListener("dragleave", () => wrap.classList.remove("drop"));
  head.addEventListener("drop", async (e) => {
    e.preventDefault();
    wrap.classList.remove("drop");
    const id = parseInt(e.dataTransfer.getData("text/x-foxlite-bookmark"), 10);
    if (id) {
      await invoke("move_bookmark", { id, folder: f.id, before: null });
      loadBookmarks();
    }
  });
  const kids = document.createElement("div");
  kids.className = "bm-kids";
  kids.append(...renderNodes(f.children, f.id));
  wrap.append(head, kids);
  return wrap;
}

function bookmarkEl(b, folder) {
  const row = document.createElement("div");
  row.className = "bm-item";
  row.draggable = true;
  const fav = document.createElement("span");
  fav.className = "tab-fav";
  paintFavicon(fav, b.favicon);
  const meta = document.createElement("div");
  meta.className = "meta";
  const t = document.createElement("div");
  t.className = "t";
  t.textContent = b.title || hostOf(b.url);
  const u = document.createElement("div");
  u.className = "u";
  u.textContent = b.url;
  meta.append(t, u);

  const edit = miniButton("Edit", "Edit name and address", () => {
    const form = document.createElement("div");
    form.className = "bm-edit";
    const title = Object.assign(document.createElement("input"), { value: b.title, placeholder: "Name" });
    const url = Object.assign(document.createElement("input"), { value: b.url, placeholder: "Address" });
    form.append(title, url);
    meta.replaceWith(form);
    edit.textContent = "Save";
    title.focus();
    const save = async () => {
      if (url.value.trim()) {
        await invoke("edit_bookmark", { id: b.id, title: title.value, url: url.value });
        toast("Bookmark saved");
      }
      loadBookmarks();
    };
    edit.onclick = (e) => {
      e.stopPropagation();
      save();
    };
    for (const input of [title, url]) {
      input.addEventListener("keydown", (e) => {
        if (e.key === "Enter") save();
        if (e.key === "Escape") loadBookmarks();
      });
    }
  });
  const del = document.createElement("button");
  del.className = "ghost danger";
  del.title = "Delete bookmark";
  del.setAttribute("aria-label", del.title);
  del.innerHTML = TRASH;
  del.addEventListener("click", async () => {
    await invoke("delete_bookmark", { id: b.id });
    loadBookmarks();
    toast("Bookmark removed");
  });

  row.addEventListener("dragstart", (e) => {
    e.dataTransfer.setData("text/x-foxlite-bookmark", String(b.id));
    e.dataTransfer.effectAllowed = "move";
  });
  row.addEventListener("dragover", (e) => {
    if (!e.dataTransfer.types.includes("text/x-foxlite-bookmark")) return;
    e.preventDefault();
    e.stopPropagation();
    row.classList.add("drop");
  });
  row.addEventListener("dragleave", () => row.classList.remove("drop"));
  row.addEventListener("drop", async (e) => {
    e.preventDefault();
    e.stopPropagation();
    row.classList.remove("drop");
    const id = parseInt(e.dataTransfer.getData("text/x-foxlite-bookmark"), 10);
    if (id && id !== b.id) {
      await invoke("move_bookmark", { id, folder, before: b.id });
      loadBookmarks();
    }
  });

  row.append(fav, meta, edit, del);
  return row;
}

async function initImport() {
  const el = $("import-sources");
  const status = $("import-status");
  const sources = await invoke("import_sources").catch(() => []);
  const run = async (id, label) => {
    status.textContent = `Importing from ${label}…`;
    const r = await invoke("import_browser_data", { source: id });
    if (r.error) {
      status.textContent = r.error === "Cancelled." ? "" : r.error;
      return;
    }
    status.textContent = `Imported ${r.bookmarks} bookmark${r.bookmarks === 1 ? "" : "s"} and ${r.history} history entr${r.history === 1 ? "y" : "ies"} from ${label}.`;
    loadBookmarks();
  };
  // Each browser with its brand mark (Simple Icons; a globe where there is none).
  await loadBrands().catch(() => {});
  const buttons = sources.map((s) => {
    const b = document.createElement("button");
    b.innerHTML = brand(s.id) || icon("globe");
    b.append(s.name);
    b.addEventListener("click", () => run(s.id, s.name));
    return b;
  });
  const file = document.createElement("button");
  file.innerHTML = icon("file");
  file.append("Bookmarks file (HTML)…");
  file.addEventListener("click", () => run("html", "the file"));
  el.replaceChildren(...buttons, file);
  if (!sources.length) status.textContent = "No other browser found. You can still import a bookmarks file.";
}

// ---- brand marks beside choices --------------------------------------------------
// A select whose options are services (search engine, translation) shows the
// chosen one's mark inside its capsule (`<span data-brand-for="select id">`),
// or a generic icon for a service Simple Icons doesn't carry (Bing, Yahoo,
// Yandex). Options may arrive later (system.js fills the translation list),
// so the mark follows option changes as well as the value.
const BRAND_OF = {
  engine: (v) => [v, "search"],
  "translate-provider": (v) => [v === "google" ? "google-translate" : v, "globe"],
};
function initBrandMarks() {
  for (const mark of document.querySelectorAll("[data-brand-for]")) {
    const sel = $(mark.dataset.brandFor);
    const of = BRAND_OF[sel?.id];
    if (!of) continue;
    const paint = () => {
      const [key, fallback] = of(sel.value);
      mark.innerHTML = (sel.value && brand(key)) || icon(fallback);
    };
    sel.addEventListener("change", paint);
    new MutationObserver(paint).observe(sel, { childList: true });
    loadBrands().then(paint, paint);
    sel.brandPaint = paint;
  }
}

/// About ▸ "Source on GitHub" (a new tab).
function initAboutLinks() {
  const src = $("about-source");
  if (!src) return;
  loadBrands().then(() => src.insertAdjacentHTML("afterbegin", brand("github")), () => {});
  src.addEventListener("click", () => invoke("open_url_new_tab", { url: src.dataset.url }));
}

// ---- downloads -----------------------------------------------------------------
function renderDownloadDir() {
  $("dl-dir").textContent = settings.download_dir || "Your Downloads folder";
  $("dl-default").hidden = !settings.download_dir;
  $("dl-ask").checked = !!settings.ask_download_location;
}

// ---- site permissions -------------------------------------------------------------
async function loadSites() {
  const rows = await invoke("get_sites");
  const el = $("sitelist");
  if (!rows.length) {
    el.replaceChildren(
      Object.assign(document.createElement("div"), {
        className: "muted",
        textContent: "Nothing yet. Sites appear here once you answer, zoom or let their ads through.",
      })
    );
    return;
  }
  const opt = (v) => (v === true ? "allow" : v === false ? "block" : "ask");
  el.replaceChildren(
    ...rows.map((site) => {
      const row = document.createElement("div");
      row.className = "site-row";
      const host = document.createElement("div");
      host.className = "host";
      host.textContent = site.host;
      const remove = miniButton("Remove", "Forget everything for this site", async () => {
        await invoke("forget_site", { host: site.host });
        loadSites();
        toast("Site settings removed");
      });
      const perms = document.createElement("div");
      perms.className = "site-perms";
      for (const [what, label] of [
        ["camera", "Camera"],
        ["microphone", "Microphone"],
        ["location", "Location"],
      ]) {
        const l = document.createElement("label");
        l.textContent = label;
        const sel = document.createElement("select");
        for (const [v, t] of [
          ["ask", "Ask"],
          ["allow", "Allow"],
          ["block", "Block"],
        ]) {
          sel.append(Object.assign(document.createElement("option"), { value: v, textContent: t }));
        }
        sel.value = opt(site[what]);
        sel.addEventListener("change", async () => {
          const value = sel.value === "allow" ? true : sel.value === "block" ? false : null;
          await invoke("set_site_permission", { host: site.host, what, value });
          toast("Saved");
        });
        l.append(sel);
        perms.append(l);
      }
      if (site.blocking !== null) {
        const l = document.createElement("label");
        l.textContent = "Ads and trackers";
        const sel = document.createElement("select");
        for (const [v, t] of [
          ["block", "Block"],
          ["allow", "Allow"],
        ]) {
          sel.append(Object.assign(document.createElement("option"), { value: v, textContent: t }));
        }
        sel.value = site.blocking ? "block" : "allow";
        sel.addEventListener("change", async () => {
          await invoke("set_site_blocking", { host: site.host, on: sel.value === "block" });
          toast("Saved");
        });
        l.append(sel);
        perms.append(l);
      }
      // Links to other apps it may open without a question.
      for (const [scheme, app] of site.apps) {
        const l = document.createElement("label");
        l.textContent = `Links to ${app}`;
        const sel = document.createElement("select");
        for (const [v, t] of [
          ["ask", "Ask"],
          ["open", "Open"],
        ]) {
          sel.append(Object.assign(document.createElement("option"), { value: v, textContent: t }));
        }
        sel.value = "open";
        sel.addEventListener("change", async () => {
          await invoke("set_site_app", { host: site.host, scheme, allowed: sel.value === "open" });
          toast("Saved");
        });
        l.append(sel);
        perms.append(l);
      }
      if (site.zoom) {
        perms.append(Object.assign(document.createElement("span"), { textContent: `Zoom ${Math.round(site.zoom * 100)}%` }));
      }
      row.append(host, remove, perms);
      return row;
    })
  );
}

// ---- performance -------------------------------------------------------------
async function refreshMemory() {
  const el = $("memdesc");
  try {
    const r = await invoke("memory_report");
    if (!r.available) {
      el.textContent = "Memory use isn't known here.";
      return;
    }
    const n = r.tabs.length;
    el.replaceChildren();
    const head = document.createElement("div");
    head.className = "memtotal";
    const total = document.createElement("b");
    total.textContent = fmtMB(r.total_bytes);
    head.append(
      total,
      ` in total, ${fmtMB(r.app_bytes)} of it for Foxlite itself` + (n ? ` and the rest for ${n} open tab${n === 1 ? "" : "s"}` : "")
    );
    el.appendChild(head);
    if (n) {
      const list = document.createElement("div");
      list.className = "memlist";
      for (const t of r.tabs.sort((a, b) => b.bytes - a.bytes)) {
        const span = document.createElement("span");
        const b = document.createElement("b");
        b.textContent = fmtMB(t.bytes);
        span.append(b, ` ${t.title.length > 28 ? t.title.slice(0, 27) + "…" : t.title}`);
        list.appendChild(span);
      }
      el.appendChild(list);
    }
  } catch {
    el.textContent = "Memory info unavailable.";
  }
}

async function initBlocker() {
  const [info, status] = await Promise.all([
    invoke("blocklist_info"),
    invoke("blocker_status").catch(() => "unsupported"),
  ]);
  // (Runs again when the lists were updated.)
  const byCat = (cat) => info.sources.filter((s) => s.category === cat).map((s) => s.name).join(", ");
  const cnt = (cat) => {
    const { rules = 0, names = 0 } = info.categories?.[cat] ?? {};
    return (rules + names).toLocaleString();
  };
  $("blockdesc").textContent =
    "Reload a page to see the change. If a site doesn't work without its ads, turn blocking off for just that site " +
    `from the padlock in the address bar. Lists: ${byCat("ads")} (${cnt("ads")} rules) and ${byCat("privacy")} ` +
    `(${cnt("privacy")}), the ones uBlock Origin uses.`;
  $("malwaredesc").textContent =
    `${cnt("security")} known malware and phishing sites are never contacted (${byCat("security")}). The warning is ` +
    here(
      "WebKit's own (Safe Browsing).",
      "Windows' own (SmartScreen), which asks Microsoft about addresses and downloaded programs."
    );
  $("annoydesc").textContent =
    `Similar boxes that cover the page go too: ${cnt("annoyances")} rules from ${byCat("annoyances")}.`;
  const msg = {
    ready: "",
    compiling: "Getting the rules ready…",
    failed: `Blocking doesn't work on this ${here("Mac", "PC")}: the rules couldn't be prepared. Nothing is blocked.`,
    unsupported: "Blocking isn't available on this system.",
  }[status];
  $("blockstatus").textContent = msg || "";
  $("blockstatus").hidden = !msg;
  if (status === "failed" || status === "unsupported") {
    for (const id of ["blockads", "blockmalware", "blockannoyances"]) $(id).disabled = true;
  }
}

// ---- developer ---------------------------------------------------------------
function loadUA(ua) {
  const preset = Object.entries(UA_PRESETS).find(([, v]) => v === ua)?.[0];
  $("uapreset").value = ua ? preset || "custom" : "";
  $("ua").value = ua;
  $("uarow").hidden = $("uapreset").value !== "custom";
}

// ---- wiring ------------------------------------------------------------------
/// Bind a control to a settings field: `read` turns the change event into the
/// stored value.
function bind(id, event, field, read) {
  $(id).addEventListener(event, (e) => {
    settings[field] = read(e.target);
    save();
  });
}

function wireControls() {
  $("theme").addEventListener("click", (e) => {
    const v = e.target.dataset.v;
    if (!v) return;
    settings.theme = v;
    renderTheme();
    save();
  });
  bind("engine", "change", "search_engine", (t) => t.value);
  bind("zoom", "change", "default_zoom", (t) => parseFloat(t.value));
  bind("bmbar", "change", "show_bookmarks_bar", (t) => t.checked);
  bind("homeclock", "change", "home_clock", (t) => t.checked);
  bind("homesites", "change", "home_sites", (t) => t.checked);
  bind("homeread", "change", "home_read", (t) => t.checked);
  bind("mrutabs", "change", "mru_tab_switching", (t) => t.checked);
  bind("discard", "change", "discard_after_min", (t) => parseInt(t.value, 10));
  bind("blockads", "change", "block_ads", (t) => t.checked);
  bind("blockmalware", "change", "block_malware", (t) => t.checked);
  bind("blockpopups", "change", "block_popups", (t) => t.checked);
  bind("blockannoyances", "change", "block_annoyances", (t) => t.checked);
  bind("startup", "change", "startup", (t) => t.value);
  bind("devtools", "change", "devtools", (t) => t.checked);
  bind("ua", "change", "user_agent", (t) => t.value.trim());
  $("reducetransparency").addEventListener("change", async (e) => {
    settings.reduce_transparency = e.target.checked;
    await save();
    toast("Takes effect after restarting Foxlite");
  });

  $("graphics").addEventListener("change", async (e) => {
    settings.graphics_acceleration = e.target.checked;
    await save();
    toast("Takes effect after restarting Foxlite");
  });

  $("wpurl").addEventListener("change", (e) => {
    const v = e.target.value.trim();
    if (v) setWallpaper("url", v);
  });
  $("wpupload").addEventListener("click", () => $("wpfile").click());
  $("wpfile").addEventListener("change", (e) => {
    const file = e.target.files[0];
    if (!file) return;
    const reader = new FileReader();
    reader.onload = () => setWallpaper("image", reader.result);
    reader.readAsDataURL(file);
  });

  $("freemem").addEventListener("click", async () => {
    await invoke("free_memory");
    toast("Background tabs put to sleep");
    setTimeout(refreshMemory, 800);
  });
  $("clearhist").addEventListener("click", async () => {
    if (!confirm(`Clear all browsing history${inThisProfile()}? This can't be undone.`)) return;
    await invoke("clear_history");
    toast("History cleared");
  });
  $("newprivate").addEventListener("click", () => invoke("new_incognito_tab"));
  $("bm-newfolder").addEventListener("click", async () => {
    await invoke("add_bookmark_folder", { title: "New folder", parent: 0 });
    loadBookmarks();
  });
  $("bm-export").addEventListener("click", async () => {
    const path = await invoke("export_bookmarks");
    if (path) toast("Bookmarks exported");
  });
  $("dl-choose").addEventListener("click", async () => {
    const dir = await invoke("choose_download_dir");
    if (dir) {
      settings.download_dir = dir;
      await save();
      renderDownloadDir();
    }
  });
  $("dl-default").addEventListener("click", async () => {
    settings.download_dir = "";
    await save();
    renderDownloadDir();
  });
  $("dl-ask").addEventListener("change", async () => {
    settings.ask_download_location = $("dl-ask").checked;
    await save();
  });
  $("clearsite").addEventListener("click", async () => {
    if (!confirm(`Clear cookies, caches and site storage for all sites${inThisProfile()}? You'll be signed out everywhere.`)) return;
    await invoke("clear_site_data");
    toast("Site data cleared");
  });

  $("uapreset").addEventListener("change", (e) => {
    const v = e.target.value;
    if (v === "custom") {
      $("uarow").hidden = false;
      $("ua").focus();
      return;
    }
    $("uarow").hidden = true;
    settings.user_agent = UA_PRESETS[v] || "";
    $("ua").value = settings.user_agent;
    save();
  });
}

/// The visible sentence of a row is read out with its control, and each
/// "More" says about what.
function describeRows() {
  let n = 0;
  for (const row of document.querySelectorAll(".row")) {
    const label = row.querySelector(".label");
    const desc = row.querySelector(".desc:not(.problem)");
    const more = row.querySelector(".more summary");
    if (more && more.textContent === "More") more.setAttribute("aria-label", `More about ${label.textContent}`);
    if (!label?.htmlFor || !desc) continue;
    const text = desc.querySelector(":scope > span") || desc;
    text.id ||= `about-row-${(n += 1)}`;
    $(label.htmlFor).setAttribute("aria-describedby", text.id);
  }
}

/// Memory, measured only while its row is on screen (and the page itself:
/// background tabs are hidden by the app). A few syscalls every 4 s.
function initMemory() {
  let timer = 0;
  let onScreen = false;
  const sync = () => {
    clearInterval(timer);
    if (!onScreen || document.visibilityState !== "visible") return;
    refreshMemory();
    timer = setInterval(refreshMemory, 4000);
  };
  new IntersectionObserver((entries) => {
    onScreen = entries.at(-1).isIntersecting;
    sync();
  }).observe($("memdesc"));
  document.addEventListener("visibilitychange", sync);
}

async function init() {
  paintIcons(); // <i data-icon> in settings.html → icons
  describeRows();
  fitPage();
  const panes = initPanes();
  // Opened for one section (☰ ▸ Profiles ▸ Manage Profiles…, "Manage" in the
  // password list): asked for once now, and again when the page is open.
  const asked = () => invoke("settings_section").catch(() => null);
  const first = listen("settings-section", async () => {
    const id = await asked();
    if (id === "find") panes.toSearch(); // ⌘F from the menu
    else if (id) panes.go(id);
  }).then(asked);
  wireControls();
  initBrandMarks();
  initAboutLinks();
  // Toggles flipped from the menu (⇧⌘B / ⇧⌘S) while this page is open.
  listen("settings-changed", async () => {
    const s = await invoke("get_settings");
    adopt(s);
    // (Another window's settings can change the look as well.)
    applyAppearance(settings);
    renderTheme();
    renderPalettes();
    renderAccents();
    $("reducetransparency").checked = !!s.reduce_transparency;
    $("bmbar").checked = s.show_bookmarks_bar;
    $("homeclock").checked = s.home_clock !== false;
    $("homesites").checked = s.home_sites !== false;
    $("homeread").checked = s.home_read !== false;
    layoutSettings?.render();
    agentsSettings?.render();
    passwordsSettings?.render();
  });
  const s = await invoke("get_settings");
  adopt(s);
  renderTheme();
  $("palmake").replaceChildren(maker.el);
  renderPalettes();
  renderAccents();
  $("engine").value = s.search_engine;
  $("engine").brandPaint?.();
  $("zoom").value = String(s.default_zoom);
  $("bmbar").checked = s.show_bookmarks_bar;
  $("homeclock").checked = s.home_clock !== false;
  $("homesites").checked = s.home_sites !== false;
  $("homeread").checked = s.home_read !== false;
  // Layout (⇧⌘S, ⇧⌘F and the View menu change it too) and toolbar.
  layoutSettings = initLayoutSettings({ get: () => settings, save });
  layoutSettings.render();
  $("mrutabs").checked = !!s.mru_tab_switching;
  $("discard").value = String(s.discard_after_min);
  $("graphics").checked = s.graphics_acceleration !== false;
  $("blockads").checked = !!s.block_ads;
  $("blockmalware").checked = !!s.block_malware;
  $("blockpopups").checked = !!s.block_popups;
  $("blockannoyances").checked = !!s.block_annoyances;
  $("startup").value = s.startup || "home";
  $("devtools").checked = !!s.devtools;
  $("reducetransparency").checked = !!s.reduce_transparency;
  loadUA(s.user_agent || "");
  applyAppearance(settings);
  renderSwatches();
  initTransparencyRow();
  loadBookmarks();
  initImport();
  renderDownloadDir();
  loadSites();
  initBlocker();
  // The lists' age, "Update now" and automatic updates.
  initBlocklistSettings({ get: () => settings, save, onNewRules: initBlocker });
  initMemory();
  // Default browser, translation, shortcuts, updates (system.js).
  initSystemSettings({ get: () => settings, save, toast });
  // Bangs, HTTPS-first, tracking prevention, fingerprinting, clear on quit.
  initPrivacySettings({ get: () => settings, save });
  // Saved passwords (passwords_settings.js).
  passwordsSettings = initPasswordsSettings({ get: () => settings, save, toast });
  // Profiles: separate logins and history (profiles_settings.js).
  const profiles = initProfilesSettings({ toast }).ready;
  // Sites installed as apps (webapps_settings.js).
  initWebAppsSettings({ toast });
  // Agent control: switch, opt-ins, setup lines, clients, activity.
  agentsSettings = initAgentsSettings({ get: () => settings, save, toast });
  // Everything has its value: show the pane the address (or Foxlite) names.
  // Profiles stays hidden until it is known that this Mac can have them.
  const id = await first;
  if (id === "profiles" || panes.wants()?.hidden) await profiles;
  panes.open(id === "find" ? null : id);
}

init();
