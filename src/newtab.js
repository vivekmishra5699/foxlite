// Home / new-tab page. Runs inside a tab webview that has IPC access (granted
// to local pages by the `internal-pages` capability), so it can ask the backend
// for its wallpaper/theme and drive navigation from the search box.

import { applyAppearance } from "./appearance.js";
import { withPanes } from "./home_pane.js";
import { homeRead } from "./home_read.js";
import { homeSites } from "./home_sites.js";
import { paintIcons } from "./icons.js";
import { invoke, listen } from "./ipc.js";
import { WINDOWS } from "./platform.js";
import { attachSuggest } from "./suggest.js";
import { setHour24, timeFormat } from "./timefmt.js";
import { engineName, PRESETS, wallpaperSrc } from "./util.js";

const incognito = new URLSearchParams(location.search).has("incognito");
if (incognito) document.body.classList.add("incognito");
paintIcons(); // <i data-icon> in newtab.html

// Did the last new-tab page show tiles? Decides where this one puts the search
// box (home.css), so that it needn't move when the tiles arrive.
const TILES_KEY = "home-tiles";
let hadTiles = false;
try {
  hadTiles = localStorage.getItem(TILES_KEY) === "1";
} catch {
  // No storage: the layout without tiles has room for them too.
}
document.documentElement.classList.toggle("bare", incognito || !hadTiles);

// How much a wallpaper is dimmed for the white text on it, in the middle and
// towards the bottom (home.css): as little as 4.5:1 takes. The presets'
// colours are known; a picture may be anything, even white.
const SCRIM = {
  aurora: [0.24, 0.42],
  dusk: [0.12, 0.16],
  forest: [0.06, 0.06],
  ocean: [0.36, 0.47],
  sunset: [0.38, 0.48],
  mono: [0.06, 0.06],
};
const SCRIM_PICTURE = [0.54, 0.54];

/// Settles once the wallpaper can be painted (a picture has to be read first).
function applyWallpaper(wp) {
  // Applied to <body> itself (a separate negative-z layer would hide behind the
  // body's own background).
  const b = document.body;
  const preset = !wp || wp.kind === "preset";
  // The window's own glass (Windows): nothing is painted over it.
  const clear = WINDOWS && preset && !PRESETS[wp?.value];
  document.documentElement.classList.toggle("papered", !clear);
  if (clear) {
    b.style.background = "";
    return Promise.resolve();
  }
  const [mid, low] = preset ? SCRIM[wp?.value] || SCRIM.aurora : SCRIM_PICTURE;
  b.style.setProperty("--scrim", mid);
  b.style.setProperty("--scrim-low", low);
  if (preset) {
    b.style.background = PRESETS[wp?.value] || PRESETS.aurora;
    return Promise.resolve();
  }
  const picture = new Image();
  picture.src = wallpaperSrc(wp);
  b.style.background = "var(--bg-sink)";
  b.style.backgroundImage = `url("${picture.src}")`;
  b.style.backgroundSize = "cover";
  b.style.backgroundPosition = "center";
  return picture.decode().catch(() => {});
}

let engine = "";
const qEl = document.getElementById("q");

async function loadData() {
  // Theme, colour theme, accent, wallpaper and search engine all come with the
  // settings.
  const s = await invoke("get_settings");
  applyAppearance(s);
  document.documentElement.classList.toggle("no-clock", s.home_clock === false);
  const papered = applyWallpaper(s.wallpaper);
  engine = engineName(s.search_engine);
  // (What was read can be found here by what it said: suggest.js.)
  const read = !incognito && s.remember_pages !== false;
  qEl.placeholder = read ? `Search ${engine}, or anything you've read` : `Search with ${engine} or enter an address`;
  qEl.setAttribute("aria-label", `Search with ${engine} or enter an address`);
  await papered;
}

const clockEl = document.getElementById("clock");
const dateEl = document.getElementById("date");
let timeFmt = timeFormat();
const dateFmt = new Intl.DateTimeFormat([], { weekday: "long", day: "numeric", month: "long" });

// The clock shows minutes, so tick once per minute (aligned to the minute
// boundary) rather than every second; skip entirely while hidden.
let clockTimer;
function tickClock() {
  const now = new Date();
  // AM/PM (where the clock has it) is a small mark beside the figures.
  const parts = timeFmt.formatToParts(now).filter((p) => p.type !== "literal" || p.value.trim());
  clockEl.replaceChildren(
    ...parts.map(({ type, value }) => {
      if (type !== "dayPeriod") return value;
      const el = document.createElement("span");
      el.className = "ampm";
      el.textContent = value;
      return el;
    })
  );
  const date = dateFmt.format(now);
  if (dateEl.textContent !== date) dateEl.textContent = date;
  clearTimeout(clockTimer);
  if (document.visibilityState === "visible") {
    clockTimer = setTimeout(tickClock, 60_000 - (now.getSeconds() * 1000 + now.getMilliseconds()) + 20);
  }
}
document.addEventListener("visibilitychange", tickClock);

// Search box: recent pages on focus, history/bookmark matches while typing
// (suggest.js); ↵ / click opens in this tab.
// `typed`: the user typed the text (not a row or a paste) — HTTPS-first
// takes a typed `http://` as meant, in this tab only.
const homeSuggest = attachSuggest(qEl, {
  onNavigate: (text, { newTab, typed = false } = {}) =>
    newTab
      ? invoke("open_url_new_tab", { url: text, typed })
      : invoke("navigate", { input: text, typed }),
  limit: 6,
  showOnFocus: false, // the box is auto-focused on load; open on click/typing
  anchor: document.getElementById("q-box"),
  className: "home",
  engine: () => engine,
});
document.getElementById("search").addEventListener("submit", (e) => {
  e.preventDefault();
  const q = qEl.value;
  if (q.trim()) invoke("navigate", { input: q, typed: homeSuggest.isTyped() });
});

// Re-theme / re-wallpaper live when settings change elsewhere.
listen("settings-changed", loadData);

tickClock();
const dressed = loadData();

document.getElementById("customise").addEventListener("click", async () => {
  await withPanes();
  (await import("./home_look.js")).toggle();
});

/// What `home_sites` says beside the tiles: this Mac's clock, and what was
/// read last.
function takeAnswer(answer) {
  if (setHour24(answer?.hour24)) {
    timeFmt = timeFormat();
    tickClock();
  }
  homeRead(document.getElementById("read"), answer?.read || [], timeFmt);
}

// The site tiles, after everything else. Private tabs have none.
let tiled = () => {};
const tiles = new Promise((resolve) => (tiled = resolve));
if (incognito) invoke("home_sites").then(takeAnswer, () => {}).finally(tiled);
else {
  homeSites(document.getElementById("sites"), qEl, (answer) => {
    takeAnswer(answer);
    const has = (answer.on && answer.favourites.length + answer.frequent.length > 0) || answer.read.length > 0;
    try {
      if (has !== hadTiles) localStorage.setItem(TILES_KEY, has ? "1" : "0");
    } catch {
      // Then the next page is laid out as this one was.
    }
    hadTiles = has;
    const icons = [...document.querySelectorAll("#below img")].map((img) => img.decode());
    Promise.allSettled(icons).then(tiled);
  });
}
// Windows: the page before stays on the screen until this one is complete
// (win/handover.rs), so all of it is there at once. What takes longer than
// these moments comes after the rest; tiles fade in then (home.css).
const within = (ms, what) => Promise.race([what.then(() => true), new Promise((r) => setTimeout(r, ms, false))]);
window.foxliteReady = Promise.all([
  within(350, dressed.catch(() => {})),
  within(150, tiles).then((inTime) => document.documentElement.classList.toggle("whole", WINDOWS && inTime)),
]);
