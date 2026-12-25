// Home / new-tab page. Runs inside a tab webview that has IPC access (granted
// to local pages by the `internal-pages` capability), so it can ask the backend
// for its wallpaper/theme and drive navigation from the search box.

import { applyAppearance } from "./appearance.js";
import { paintIcons } from "./icons.js";
import { invoke, listen } from "./ipc.js";
import { attachSuggest } from "./suggest.js";
import { PRESETS, wallpaperSrc } from "./util.js";

const incognito = new URLSearchParams(location.search).has("incognito");
if (incognito) document.body.classList.add("incognito");
paintIcons(); // <i data-icon> in newtab.html

function applyWallpaper(wp) {
  // Applied to <body> itself (a separate negative-z layer would hide behind the
  // body's own background).
  const b = document.body;
  if (!wp || wp.kind === "preset") {
    b.style.background = PRESETS[wp?.value] || PRESETS.aurora;
  } else {
    b.style.background = "var(--bg-sink)";
    b.style.backgroundImage = `url("${wallpaperSrc(wp)}")`;
    b.style.backgroundSize = "cover";
    b.style.backgroundPosition = "center";
  }
}

async function loadData() {
  // Theme, colour theme, accent and wallpaper all come with the settings.
  const s = await invoke("get_settings");
  applyAppearance(s);
  applyWallpaper(s.wallpaper);
}

const clockEl = document.getElementById("clock");
const greetingEl = document.getElementById("greeting");
const timeFmt = new Intl.DateTimeFormat([], { hour: "2-digit", minute: "2-digit" });

// The clock shows minutes, so tick once per minute (aligned to the minute
// boundary) rather than every second; skip entirely while hidden.
let clockTimer;
function tickClock() {
  const now = new Date();
  clockEl.textContent = timeFmt.format(now);
  const h = now.getHours();
  const part = h < 5 ? "night" : h < 12 ? "morning" : h < 18 ? "afternoon" : "evening";
  greetingEl.textContent = incognito ? "Private browsing" : `Good ${part}.`;
  clearTimeout(clockTimer);
  if (document.visibilityState === "visible") {
    clockTimer = setTimeout(tickClock, 60_000 - (now.getSeconds() * 1000 + now.getMilliseconds()) + 20);
  }
}
document.addEventListener("visibilitychange", tickClock);

// Search box: recent pages on focus, history/bookmark matches while typing
// (suggest.js); ↵ / click opens in this tab.
const qEl = document.getElementById("q");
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
});
document.getElementById("search").addEventListener("submit", (e) => {
  e.preventDefault();
  const q = qEl.value;
  if (q.trim()) invoke("navigate", { input: q, typed: homeSuggest.isTyped() });
});

// Re-theme / re-wallpaper live when settings change elsewhere.
listen("settings-changed", loadData);

tickClock();
loadData();
