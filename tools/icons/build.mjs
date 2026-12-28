// Generates src/icons.js: the interface icons and the brand marks, copied
// from open-source icon packages. Nothing here runs in the app — the output is
// a small static module, and the packages are only needed to regenerate it.
//
//   # one-time, anywhere outside the repo (a scratch dir), e.g. /tmp/fx-icons —
//   # the versions THIRD-PARTY-NOTICES.md names, so the output is the same:
//   npm install --prefix /tmp/fx-icons @iconify-json/ph@1.2.2 simple-icons@16.39.0 \
//       [@iconify-json/solar @iconify-json/mingcute @iconify-json/lucide]
//   # then, from the repo root:
//   node tools/icons/build.mjs --pkgs /tmp/fx-icons/node_modules [--set ph] [--out src/icons.js]
//
// Swapping icon set = `--set <name>` (each set below maps Foxlite's icon names
// to its own, plus a filled twin where state needs one). Update the notice in
// THIRD-PARTY-NOTICES.md and `ICONS_NOTICE` in tools/blocklist/build.mjs to
// match the set you ship.
import { readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const args = Object.fromEntries(
  process.argv.slice(2).reduce((acc, a, i, all) => (a.startsWith("--") ? [...acc, [a.slice(2), all[i + 1]]] : acc), [])
);
const PKGS = resolve(args.pkgs || "node_modules");
const SET = args.set || "ph";
const OUT = resolve(args.out || join(here, "../../src/icons.js"));

// Foxlite icon name → [outline, filled twin (state: on / selected)] per set.
// Keep the names stable: they are what the UI code asks for.
const SETS = {
  ph: {
    title: "Phosphor",
    url: "https://phosphoricons.com",
    pkg: "@iconify-json/ph",
    map: {
      "arrow-left": ["arrow-left"],
      "arrow-right": ["arrow-right"],
      "rotate-cw": ["arrow-clockwise"],
      x: ["x"],
      plus: ["plus"],
      menu: ["list"],
      star: ["star", "star-fill"],
      download: ["download-simple", "download-simple-fill"],
      "volume-2": ["speaker-high", "speaker-high-fill"],
      "volume-x": ["speaker-slash", "speaker-slash-fill"],
      moon: ["moon", "moon-fill"],
      pin: ["push-pin", "push-pin-fill"],
      "venetian-mask": ["detective", "detective-fill"],
      lock: ["lock-simple", "lock-simple-fill"],
      "lock-open": ["lock-simple-open"],
      info: ["info", "info-fill"],
      "zoom-in": ["magnifying-glass-plus"],
      "zoom-out": ["magnifying-glass-minus"],
      "chevron-up": ["caret-up"],
      "chevron-down": ["caret-down"],
      search: ["magnifying-glass", "magnifying-glass-fill"],
      "app-window": ["app-window", "app-window-fill"],
      link: ["link-simple"],
      globe: ["globe-simple", "globe-simple-fill"],
      house: ["house", "house-fill"],
      settings: ["gear-six", "gear-six-fill"],
      history: ["clock-counter-clockwise", "clock-counter-clockwise-fill"],
      code: ["code", "code-fill"],
      folder: ["folder-simple", "folder-simple-fill"],
      "folder-open": ["folder-open"],
      file: ["file"],
      "rotate-ccw": ["arrow-counter-clockwise"],
      "list-x": ["broom"],
      "trash-2": ["trash"],
      palette: ["palette", "palette-fill"],
      gauge: ["gauge", "gauge-fill"],
      shield: ["shield-check", "shield-check-fill"],
      "sliders-horizontal": ["sliders-horizontal", "sliders-horizontal-fill"],
      keyboard: ["keyboard", "keyboard-fill"],
      monitor: ["monitor", "monitor-fill"],
      check: ["check"],
      // Layouts + toolbar customisation.
      sidebar: ["sidebar-simple", "sidebar-simple-fill"],
      split: ["square-split-horizontal", "square-split-horizontal-fill"],
      languages: ["translate"],
      printer: ["printer", "printer-fill"],
      "bookmarks-bar": ["bookmarks-simple", "bookmarks-simple-fill"],
      "chevron-left": ["caret-left"],
      "chevron-right": ["caret-right"],
      grip: ["dots-six-vertical"],
      minus: ["minus"],
      // Settings ▸ Agents & automation; the badge on an agent's tab.
      robot: ["robot", "robot-fill"],
      // Settings ▸ Passwords and ▸ Profiles; the reader.
      key: ["key", "key-fill"],
      eye: ["eye"],
      "eye-off": ["eye-slash"],
      copy: ["copy-simple"],
      pencil: ["pencil-simple"],
      reader: ["article", "article-fill"],
      users: ["users", "users-fill"],
      // The ☰ panel (app_menu.js).
      layout: ["layout"],
      wrench: ["wrench"],
      maximize: ["corners-out"],
      "log-out": ["sign-out"],
    },
  },
  solar: {
    title: "Solar",
    url: "https://www.figma.com/community/file/1166831539721848736",
    pkg: "@iconify-json/solar",
    map: {
      "arrow-left": ["arrow-left-linear"],
      "arrow-right": ["arrow-right-linear"],
      "rotate-cw": ["restart-linear"],
      x: ["close-linear"],
      plus: ["add-linear"],
      menu: ["hamburger-menu-linear"],
      star: ["star-linear", "star-bold"],
      download: ["download-minimalistic-linear", "download-minimalistic-bold"],
      "volume-2": ["volume-loud-linear", "volume-loud-bold"],
      "volume-x": ["volume-cross-linear", "volume-cross-bold"],
      moon: ["moon-linear", "moon-bold"],
      pin: ["pin-linear", "pin-bold"],
      "venetian-mask": ["incognito-linear", "incognito-bold"],
      lock: ["lock-keyhole-minimalistic-linear", "lock-keyhole-minimalistic-bold"],
      "lock-open": ["lock-keyhole-minimalistic-unlocked-linear"],
      info: ["info-circle-linear", "info-circle-bold"],
      "zoom-in": ["magnifer-zoom-in-linear"],
      "zoom-out": ["magnifer-zoom-out-linear"],
      "chevron-up": ["alt-arrow-up-linear"],
      "chevron-down": ["alt-arrow-down-linear"],
      search: ["magnifer-linear", "magnifer-bold"],
      "app-window": ["window-frame-linear"],
      link: ["link-minimalistic-2-linear"],
      globe: ["global-linear", "global-bold"],
      house: ["home-2-linear", "home-2-bold"],
      settings: ["settings-linear", "settings-bold"],
      history: ["history-linear", "history-bold"],
      code: ["code-linear", "code-bold"],
      folder: ["folder-linear", "folder-bold"],
      "folder-open": ["folder-open-linear"],
      file: ["file-linear"],
      "rotate-ccw": ["undo-left-round-linear"],
      "list-x": ["broom-linear"],
      "trash-2": ["trash-bin-minimalistic-linear"],
      palette: ["palette-linear", "palette-bold"],
      gauge: ["speedometer-middle-linear", "speedometer-middle-bold"],
      shield: ["shield-check-linear", "shield-check-bold"],
      "sliders-horizontal": ["tuning-2-linear", "tuning-2-bold"],
      keyboard: ["keyboard-linear", "keyboard-bold"],
      monitor: ["monitor-linear", "monitor-bold"],
      check: ["check-read-linear"],
      sidebar: ["sidebar-minimalistic-linear", "sidebar-minimalistic-bold"],
      split: ["columns-2-linear", "columns-2-bold"],
      languages: ["translation-linear"],
      printer: ["printer-linear", "printer-bold"],
      "bookmarks-bar": ["bookmark-linear", "bookmark-bold"],
      "chevron-left": ["alt-arrow-left-linear"],
      "chevron-right": ["alt-arrow-right-linear"],
      grip: ["grip-vertical-linear"],
      minus: ["minus-linear"],
      robot: ["bot-linear", "bot-bold"],
      key: ["key-minimalistic-linear", "key-minimalistic-bold"],
      eye: ["eye-linear"],
      "eye-off": ["eye-closed-linear"],
      copy: ["copy-linear"],
      pencil: ["pen-2-linear"],
      reader: ["document-text-linear", "document-text-bold"],
      users: ["users-group-rounded-linear", "users-group-rounded-bold"],
      layout: ["widget-5-linear"],
      wrench: ["settings-minimalistic-linear"],
      maximize: ["full-screen-linear"],
      "log-out": ["logout-2-linear"],
    },
  },
  mingcute: {
    title: "MingCute",
    url: "https://www.mingcute.com",
    pkg: "@iconify-json/mingcute",
    map: {
      "arrow-left": ["arrow-left-line"],
      "arrow-right": ["arrow-right-line"],
      "rotate-cw": ["refresh-1-line"],
      x: ["close-line"],
      plus: ["add-line"],
      menu: ["menu-line"],
      star: ["star-line", "star-fill"],
      download: ["download-2-line", "download-2-fill"],
      "volume-2": ["volume-line", "volume-fill"],
      "volume-x": ["volume-off-line", "volume-off-fill"],
      moon: ["moon-line", "moon-fill"],
      pin: ["pin-2-line", "pin-2-fill"],
      "venetian-mask": ["incognito-mode-line", "incognito-mode-fill"],
      lock: ["lock-line", "lock-fill"],
      "lock-open": ["unlock-line"],
      info: ["information-line", "information-fill"],
      "zoom-in": ["zoom-in-line"],
      "zoom-out": ["zoom-out-line"],
      "chevron-up": ["up-line"],
      "chevron-down": ["down-line"],
      search: ["search-line", "search-fill"],
      "app-window": ["app-window-line"],
      link: ["link-line"],
      globe: ["globe-2-line", "globe-2-fill"],
      house: ["home-4-line", "home-4-fill"],
      settings: ["settings-3-line", "settings-3-fill"],
      history: ["history-line", "history-fill"],
      code: ["code-line", "code-fill"],
      folder: ["folder-line", "folder-fill"],
      "folder-open": ["folder-open-line"],
      file: ["file-line"],
      "rotate-ccw": ["refresh-anticlockwise-1-line"],
      "list-x": ["broom-line"],
      "trash-2": ["delete-2-line"],
      palette: ["palette-line", "palette-fill"],
      gauge: ["dashboard-3-line", "dashboard-3-fill"],
      shield: ["shield-line", "shield-fill"],
      "sliders-horizontal": ["settings-6-line", "settings-6-fill"],
      keyboard: ["keyboard-line", "keyboard-fill"],
      monitor: ["computer-line", "computer-fill"],
      check: ["check-line"],
      sidebar: ["layout-left-line", "layout-left-fill"],
      split: ["columns-2-line"],
      languages: ["translate-2-line"],
      printer: ["print-line", "print-fill"],
      "bookmarks-bar": ["bookmarks-line", "bookmarks-fill"],
      "chevron-left": ["left-line"],
      "chevron-right": ["right-line"],
      grip: ["dots-vertical-line"],
      minus: ["subtract-line"],
      robot: ["robot-line", "robot-fill"],
      key: ["key-2-line", "key-2-fill"],
      eye: ["eye-2-line"],
      "eye-off": ["eye-close-line"],
      copy: ["copy-2-line"],
      pencil: ["edit-2-line"],
      reader: ["document-line", "document-fill"],
      users: ["group-line", "group-fill"],
      layout: ["layout-line"],
      wrench: ["tool-line"],
      maximize: ["fullscreen-line"],
      "log-out": ["exit-line"],
    },
  },
  lucide: {
    title: "Lucide",
    url: "https://lucide.dev",
    pkg: "@iconify-json/lucide",
    stroke: "1.75",
    map: Object.fromEntries(
      ["arrow-left", "arrow-right", "rotate-cw", "x", "plus", "menu", "star", "download", "volume-2", "volume-x",
        "moon", "pin", "venetian-mask", "lock", "lock-open", "info", "zoom-in", "zoom-out", "chevron-up",
        "chevron-down", "search", "app-window", "link", "globe", "house", "settings", "history", "code", "folder",
        "folder-open", "file", "rotate-ccw", "list-x", "trash-2", "palette", "gauge", "shield",
        "sliders-horizontal", "keyboard", "monitor", "check", "languages", "printer",
        "chevron-left", "chevron-right", "minus", "wrench", "maximize", "log-out"].map((n) => [n, [n]])
    ),
  },
};
// Lucide names that differ from Foxlite's.
Object.assign(SETS.lucide.map, {
  sidebar: ["panel-left"],
  split: ["columns-2"],
  "bookmarks-bar": ["bookmark"],
  grip: ["grip-vertical"],
  robot: ["bot"],
  key: ["key-round"],
  eye: ["eye"],
  "eye-off": ["eye-off"],
  copy: ["copy"],
  pencil: ["pencil"],
  reader: ["book-open-text"],
  users: ["users"],
  layout: ["panels-top-left"],
});

// Brand marks (Simple Icons). Key → slug; a key whose brand is not in Simple
// Icons maps to null and falls back to a generic icon in the UI.
const BRANDS = {
  // Search engines (Settings ▸ Search) — ids match settings `search_engine`.
  duckduckgo: "duckduckgo",
  google: "google",
  bing: null, // removed from Simple Icons (Microsoft's request)
  brave: "brave",
  ecosia: "ecosia",
  startpage: "startpage",
  yahoo: null, // not in Simple Icons
  // Browsers to import from (Settings ▸ Bookmarks) — ids match import.rs.
  chrome: "googlechrome",
  edge: null, // removed from Simple Icons
  arc: "arc",
  vivaldi: "vivaldi",
  chromium: null, // not in Simple Icons
  firefox: "firefoxbrowser",
  safari: "safari",
  // Translation providers (translate.rs ids) and About.
  "google-translate": "googletranslate",
  yandex: null, // Yandex Translate is not in Simple Icons
  github: "github",
  // Common `!bang` targets (bangs.rs) — the marks that stay legible at 14px.
  wikipedia: "wikipedia",
  youtube: "youtube",
  stackoverflow: "stackoverflow",
  mdn: "mdnwebdocs",
  reddit: "reddit",
  x: "x",
  maps: "googlemaps",
  scholar: "googlescholar",
  npm: "npm",
  archlinux: "archlinux",
  imdb: "imdb",
  spotify: "spotify",
  ebay: "ebay",
  gitlab: "gitlab",
  archive: "internetarchive",
  arxiv: "arxiv",
  bluesky: "bluesky",
  deepl: "deepl",
  apple: "apple",
  hackernews: "ycombinator",
  facebook: "facebook",
  instagram: "instagram",
  twitch: "twitch",
  netflix: "netflix",
  pinterest: "pinterest",
  docker: "docker",
};
// Which brand an address belongs to (bang rows): "host[/path]" suffixes,
// most specific first.
const BRAND_HOSTS = [
  ["google.com/maps", "maps"],
  ["scholar.google.com", "scholar"],
  ["translate.google.com", "google-translate"],
  ["google.com", "google"],
  ["wikipedia.org", "wikipedia"],
  ["github.com", "github"],
  ["youtube.com", "youtube"],
  ["stackoverflow.com", "stackoverflow"],
  ["developer.mozilla.org", "mdn"],
  ["reddit.com", "reddit"],
  ["x.com", "x"],
  ["twitter.com", "x"],
  ["duckduckgo.com", "duckduckgo"],
  ["search.brave.com", "brave"],
  ["ecosia.org", "ecosia"],
  ["startpage.com", "startpage"],
  ["npmjs.com", "npm"],
  ["archlinux.org", "archlinux"],
  ["imdb.com", "imdb"],
  ["spotify.com", "spotify"],
  ["ebay.", "ebay"],
  ["gitlab.com", "gitlab"],
  ["archive.org", "archive"],
  ["arxiv.org", "arxiv"],
  ["bsky.app", "bluesky"],
  ["deepl.com", "deepl"],
  ["apple.com", "apple"],
  ["news.ycombinator.com", "hackernews"],
  ["hn.algolia.com", "hackernews"],
  ["facebook.com", "facebook"],
  ["instagram.com", "instagram"],
  ["twitch.tv", "twitch"],
  ["netflix.com", "netflix"],
  ["pinterest.com", "pinterest"],
  ["hub.docker.com", "docker"],
];

// ---- icons -------------------------------------------------------------------
const set = SETS[SET];
if (!set) throw new Error(`unknown set ${SET} (have ${Object.keys(SETS).join(", ")})`);
const json = JSON.parse(readFileSync(join(PKGS, set.pkg, "icons.json"), "utf8"));
const info = JSON.parse(readFileSync(join(PKGS, set.pkg, "info.json"), "utf8"));
const version = JSON.parse(readFileSync(join(PKGS, set.pkg, "package.json"), "utf8")).version;
const W = json.width || 16;
const H = json.height || 16;

function body(name) {
  let icon = json.icons[name];
  if (!icon && json.aliases?.[name]) icon = json.icons[json.aliases[name].parent];
  if (!icon) throw new Error(`${SET}: no icon "${name}"`);
  if ((icon.width || W) !== W || (icon.height || H) !== H) throw new Error(`${SET}: ${name} is not ${W}×${H}`);
  let b = icon.body;
  if (set.stroke) b = b.replace(/stroke-width="[\d.]+"/g, `stroke-width="${set.stroke}"`);
  b = b.replace(/ d="([^"]+)"/g, (_, d) => ` d="${roundPath(d, ROUND)}"`);
  // Shapes that just say fill="currentColor" inherit it from the <svg>.
  return b.replace(/ fill="currentColor"/g, "");
}
const q = (s) => `'${s.replace(/\\/g, "\\\\").replace(/'/g, "\\'")}'`;

/// Path data with every number rounded to `digits` decimals (sub-pixel at
/// any size the UI draws). A real tokenizer: arc flags are single characters
/// that may be written without separators ("a1 1 0 01.5.5"), so a plain
/// number regex would merge them.
const ARGS = { m: 2, l: 2, h: 1, v: 1, c: 6, s: 4, q: 4, t: 2, a: 7, z: 0 };
function roundPath(d, digits) {
  const out = [];
  let i = 0;
  let cmd = "";
  let argIndex = 0;
  const num = /^[-+]?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?/;
  let prev = ""; // last emitted token (for separators)
  const emit = (tok) => {
    const sep =
      prev && /[\d.]$/.test(prev) && !/^[A-Za-z]/.test(tok) && !(tok[0] === "-" || (tok[0] === "." && prev.includes(".") && !/[A-Za-z]/.test(prev)))
        ? " "
        : "";
    out.push(sep + tok);
    prev = /^[A-Za-z]/.test(tok) ? "" : tok;
  };
  while (i < d.length) {
    const ch = d[i];
    if (/[\s,]/.test(ch)) {
      i++;
      continue;
    }
    if (/[A-Za-z]/.test(ch)) {
      cmd = ch;
      argIndex = 0;
      emit(ch);
      prev = "";
      i++;
      continue;
    }
    const lower = cmd.toLowerCase();
    const n = ARGS[lower];
    const k = n ? argIndex % n : 0;
    if (lower === "a" && (k === 3 || k === 4)) {
      // flag: exactly one character, always followed by a separator
      emit(d[i]);
      prev = d[i] + ".";
      out.push(" ");
      prev = "";
      i++;
      argIndex++;
      continue;
    }
    const m = d.slice(i).match(num);
    if (!m) throw new Error(`bad path data near "${d.slice(i, i + 12)}"`);
    let r = String(+(+m[0]).toFixed(digits));
    if (r.startsWith("0.")) r = r.slice(1);
    else if (r.startsWith("-0.")) r = "-" + r.slice(2);
    if (r === "-0") r = "0";
    emit(r);
    i += m[0].length;
    argIndex++;
  }
  return out.join("").replace(/ (?=[A-Za-z-])/g, "").trim();
}
const ROUND = W > 64 ? 1 : 2;
const lines = [];
const fills = [];
for (const [name, [line, fill]] of Object.entries(set.map)) {
  lines.push(`  ${JSON.stringify(name)}: ${q(body(line))},`);
  if (fill) fills.push(`  ${JSON.stringify(name)}: ${q(body(fill))},`);
}

// ---- brands --------------------------------------------------------------------
const siPkg = join(PKGS, "simple-icons");
const siVersion = JSON.parse(readFileSync(join(siPkg, "package.json"), "utf8")).version;
// Simple Icons is CC0, but a few marks carry their own license (Vivaldi:
// CC BY 4.0) — named in brands.js and in THIRD-PARTY-NOTICES.md.
const siData = JSON.parse(readFileSync(join(siPkg, "data", "simple-icons.json"), "utf8"));
const siIcons = Array.isArray(siData) ? siData : siData.icons;
const siSlug = (i) => i.slug || i.title.toLowerCase().replace(/[^a-z0-9]/g, "");
const brandLines = [];
const missing = [];
const licensed = [];
for (const [key, slug] of Object.entries(BRANDS)) {
  if (!slug) {
    missing.push(key);
    continue;
  }
  const meta = siIcons.find((i) => siSlug(i) === slug);
  if (meta?.license) licensed.push(`${meta.title} (${meta.license.type})`);
  const svg = readFileSync(join(siPkg, "icons", `${slug}.svg`), "utf8");
  const d = svg.match(/<path d="([^"]+)"/)?.[1];
  const title = svg.match(/<title>([^<]+)<\/title>/)?.[1];
  if (!d) throw new Error(`simple-icons: no path for ${slug}`);
  brandLines.push(`  ${JSON.stringify(key)}: [${JSON.stringify(title)}, "${roundPath(d, 2)}"],`);
}
const hostLines = BRAND_HOSTS.filter(([, k]) => BRANDS[k]).map(([h, k]) => `  [${JSON.stringify(h)}, ${JSON.stringify(k)}],`);

const out = `// Generated by tools/icons/build.mjs — do not edit by hand (regenerate).
//
// Interface icons: ${set.title} (${set.url}) ${version}, ${info.license.title} — see
// THIRD-PARTY-NOTICES.md. Only the icons Foxlite uses are included, one
// definition each, shared by the chrome and every internal page. Brand marks
// live in brands.js, loaded on first use (loadBrands) so the chrome doesn't
// carry them until a page needs one.
//
// Icons are drawn on a ${W}×${H} grid, sized by CSS (--icon-size) and coloured
// by \`currentColor\`. Each icon has an outline form; state (on / selected) uses
// its filled twin where one exists: icon(name, { filled: true }).

const VIEWBOX = "0 0 ${W} ${H}";

const LINE = {
${lines.join("\n")}
};

const FILLED = {
${fills.join("\n")}
};

/// Markup for icon \`name\` (an <svg> that inherits colour and takes its size
/// from CSS). \`filled\` picks the filled twin (bookmarked star, muted speaker,
/// the selected settings section…) and falls back to the outline.
export function icon(name, { filled = false } = {}) {
  const body = (filled && FILLED[name]) || LINE[name];
  if (!body) return "";
  return \`<svg class="icon" viewBox="\${VIEWBOX}" fill="currentColor" aria-hidden="true">\${body}</svg>\`;
}

/// Replace every \`<i data-icon="name">\` placeholder under \`root\` with its
/// icon (static markup in the internal pages). \`data-filled\` asks for the
/// filled twin; \`data-filled-icon\` adds both (.icon-line + .icon-fill) for
/// CSS to swap on a state (the current settings section).
export function paintIcons(root = document) {
  for (const el of root.querySelectorAll("i[data-icon]")) {
    const name = el.dataset.icon;
    el.outerHTML =
      el.dataset.filledIcon !== undefined && FILLED[name]
        ? icon(name).replace('class="icon"', 'class="icon icon-line"') +
          icon(name, { filled: true }).replace('class="icon"', 'class="icon icon-fill"')
        : icon(name, { filled: el.dataset.filled !== undefined });
  }
}

// ---- brand marks (Simple Icons, in brands.js) --------------------------------
let marks = null;
let loading = null;

/// Load the brand marks once; resolves when brand() / brandKeyFor() work.
export function loadBrands() {
  loading ||= import("./brands.js").then((m) => {
    marks = m;
  });
  return loading;
}

/// Monochrome brand mark for \`key\` (a search engine / import source /
/// translation service / bang target id), or "" when there is none or the
/// marks aren't loaded yet — callers fall back to an icon.
export function brand(key) {
  const b = marks?.BRANDS[key];
  if (!b) return "";
  return \`<svg class="mark" viewBox="0 0 24 24" fill="currentColor" role="img" aria-label="\${b[0]}"><path d="\${b[1]}"/></svg>\`;
}

/// Brand key for an address ("https://en.wikipedia.org/…" → "wikipedia"), or "".
export function brandKeyFor(url) {
  if (!marks) return "";
  let where;
  try {
    const u = new URL(url);
    where = u.hostname.replace(/^www\\./, "") + u.pathname;
  } catch {
    return "";
  }
  for (const [suffix, key] of marks.BRAND_HOSTS) {
    const i = where.indexOf(suffix);
    if (i >= 0 && (i === 0 || where[i - 1] === ".")) return key;
  }
  return "";
}
`;
const brandsOut = `// Generated by tools/icons/build.mjs — do not edit by hand (regenerate).
//
// Brand marks from Simple Icons (https://simpleicons.org) ${siVersion}, CC0-1.0${
  licensed.length ? `\n// except ${licensed.join(", ")} — see THIRD-PARTY-NOTICES.md` : ""
}
// (path data rounded to 0.01). The marks remain their owners' trademarks and
// only identify the service named next to them. Loaded on demand through
// icons.js (loadBrands / brand / brandKeyFor) — import those, not this file.
// Not in Simple Icons, so shown with a generic icon: ${missing.join(", ")}.

/// key → [name, path data on a 24×24 grid]
export const BRANDS = {
${brandLines.join("\n")}
};

/// "host[/path]" suffix → brand key, most specific first.
export const BRAND_HOSTS = [
${hostLines.join("\n")}
];
`;
writeFileSync(OUT, out);
const BRANDS_OUT = join(dirname(OUT), "brands.js");
writeFileSync(BRANDS_OUT, brandsOut);
console.log(
  `wrote ${OUT} (${out.length} bytes): ${Object.keys(set.map).length} ${set.title} icons, ${fills.length} filled twins; ` +
    `${BRANDS_OUT} (${brandsOut.length} bytes): ${brandLines.length} brands; no mark for: ${missing.join(", ")}`
);
