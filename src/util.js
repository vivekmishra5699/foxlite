// Small helpers shared by the chrome and the bundled pages.

import { icon } from "./icons.js";
import { convertFileSrc } from "./ipc.js";
import { WINDOWS } from "./platform.js";

/// Host part of a URL (or the input itself when it doesn't parse).
export function hostOf(url) {
  try {
    return new URL(url).host || url;
  } catch {
    return url;
  }
}

/// Names of the search engines (ids as in the settings, `url_util::to_url`).
const ENGINES = {
  duckduckgo: "DuckDuckGo",
  google: "Google",
  bing: "Bing",
  brave: "Brave",
  ecosia: "Ecosia",
  startpage: "Startpage",
  yahoo: "Yahoo",
};
export const engineName = (id) => ENGINES[id] || ENGINES.duckduckgo;

/// Built-in wallpaper presets (id -> CSS background).
export const PRESETS = {
  aurora: "linear-gradient(135deg,#1e3c72,#2a5298 45%,#6dd5ed)",
  dusk: "linear-gradient(135deg,#355c7d,#6c5b7b 50%,#c06c84)",
  forest: "linear-gradient(135deg,#0f2027,#203a43 50%,#2c5364)",
  ocean: "linear-gradient(135deg,#2193b0,#6dd5ed)",
  sunset: "linear-gradient(135deg,#ff5f6d,#ffc371)",
  mono: "linear-gradient(135deg,#232526,#414345)",
};

/// Windows: no picture, but the window itself, in the colours of the theme
/// (win/sheet.rs). This is what it looks like in Settings.
const GLASS = "var(--glass)";

/// What Settings offers: id -> CSS background.
export const WALLPAPERS = WINDOWS ? { glass: GLASS, ...PRESETS } : PRESETS;

/// Image source for a non-preset wallpaper: a remote URL, or the uploaded
/// picture served from disk by the app's `wallpaper://` scheme (the value is a
/// cache-busting version tag).
export function wallpaperSrc(wp) {
  return wp.kind === "image"
    ? `${convertFileSrc("current", "wallpaper")}?v=${encodeURIComponent(wp.value)}`
    : wp.value;
}

/// Full CSS `background` shorthand for a wallpaper setting.
export function wallpaperCss(wp) {
  if (!wp || wp.kind === "preset") return PRESETS[wp?.value] || (WINDOWS ? GLASS : PRESETS.aurora);
  return `var(--bg-sink) url("${wallpaperSrc(wp).replace(/"/g, '\\"')}") center / cover no-repeat`;
}

/// The fields of `now` that differ from `before` (compared as JSON): what a
/// settings save sends (`set_settings` merges only those).
export function changedFields(now, before) {
  const patch = {};
  for (const [k, v] of Object.entries(now)) {
    if (JSON.stringify(v) !== JSON.stringify(before?.[k])) patch[k] = v;
  }
  return patch;
}

/// Run `fn` at most once per `ms` after the last call (trailing edge).
export function debounce(fn, ms) {
  let t;
  return (...args) => {
    clearTimeout(t);
    t = setTimeout(() => fn(...args), ms);
  };
}

/// Neutral "globe" glyph used wherever a favicon is unknown.
const GLOBE_SVG = icon("globe");

/// Fill `el` with a favicon <img> (falls back to the globe glyph on error or
/// when there is no icon). Icons come from our own cache (what pages reported)
/// — never from a third-party favicon service.
export function paintFavicon(el, src) {
  if (!src) {
    el.innerHTML = GLOBE_SVG;
    return;
  }
  const img = document.createElement("img");
  img.className = "site-icon"; // theme.css
  img.src = src;
  img.alt = "";
  img.decoding = "async";
  img.loading = "lazy";
  img.addEventListener("error", () => {
    el.innerHTML = GLOBE_SVG;
  });
  el.replaceChildren(img);
}
