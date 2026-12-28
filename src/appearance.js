// Shared appearance helpers used by every Foxlite surface (chrome + bundled
// pages): resolve the theme, pick the colour theme (palette) and apply the
// user's accent colour. Centralised so "system" theme, palettes and a custom
// accent behave identically everywhere.

import { invoke, listen } from "./ipc.js";
import { WINDOWS } from "./platform.js";

/// Colour themes defined in theme.css (`data-palette`), in display order. The
/// first is what Foxlite comes with.
export const PALETTES = [
  { id: "ink", name: "Ink" },
  { id: "foxlite", name: "Foxlite" },
  { id: "midnight", name: "Midnight" },
  { id: "aurora", name: "Aurora" },
  { id: "dusk", name: "Dusk" },
];

/// …and those people make themselves (Windows, where the window is painted in
/// them): theme_editor.js changes one, custom_theme.rs says how it looks.
export const ownId = (theme) => `own-${theme.id}`;
export function ownThemes(settings) {
  return WINDOWS ? (settings.own_themes || []).map((theme) => ({ id: ownId(theme), name: theme.name, theme })) : [];
}

/// Their styles stand beside those of theme.css.
const made = new Map();
let sheet = null;
function dressOwn(themes) {
  for (const theme of themes) made.set(ownId(theme), theme.css);
  if (!made.size) return;
  if (!sheet) {
    sheet = new CSSStyleSheet();
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
  }
  const rules = [...made].map(([id, css]) => {
    const me = `[data-palette="${id}"]`;
    return `${me}{${css.dark}}[data-theme="light"]${me},[data-theme="light"] ${me}{${css.light}}`;
  });
  sheet.replaceSync(rules.join(""));
}
// Somebody is at one: the whole window follows, before anything is saved.
if (WINDOWS) listen("theme-tried", ({ payload }) => dressOwn([payload]));

export function resolveTheme(theme) {
  if (theme === "system") {
    return window.matchMedia("(prefers-color-scheme: dark)").matches
      ? "dark"
      : "light";
  }
  return theme || "dark";
}

// WCAG relative luminance (0..1) of a #rrggbb colour — used to pick readable
// text on top of the accent, so any accent the user picks keeps its labels
// legible (≥ 4.5:1 where either white or near-black can reach it).
function luminance(hex) {
  const m = /^#?([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(hex || "");
  if (!m) return 0;
  const [r, g, b] = [1, 2, 3].map((i) => {
    const c = parseInt(m[i], 16) / 255;
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/// White or near-black, whichever contrasts more with `hex`.
function labelOn(hex) {
  const l = luminance(hex);
  const onWhite = 1.05 / (l + 0.05);
  const onDark = (l + 0.05) / 0.06; // #1a1620 ≈ 0.01 luminance
  return onWhite >= onDark ? "#ffffff" : "#1a1620";
}

// Apply theme, palette + accent from a settings-like object ({ theme, palette,
// accent, own_themes }). An empty accent means "the colour theme's own accent" (which has
// a light and a dark variant); any other value overrides it. The soft / hover
// accent variants derive from `--accent` in theme.css via color-mix, so
// overriding `--accent` here recolours the entire UI.
export function applyAppearance({ theme, palette, accent, own_themes } = {}) {
  const root = document.documentElement;
  worn = { theme, palette, accent, own_themes };
  const own = ownThemes(worn);
  dressOwn(own.map((o) => o.theme));
  root.dataset.theme = resolveTheme(theme);
  root.dataset.palette = [...PALETTES, ...own].some((p) => p.id === palette) ? palette : PALETTES[0].id;
  if (accent) {
    root.style.setProperty("--accent", accent);
    root.style.setProperty("--accent-text", labelOn(accent));
  } else {
    root.style.removeProperty("--accent");
    root.style.removeProperty("--accent-text");
  }
}

// The OS flipped light / dark while the theme setting is "system".
let worn = null;
window.matchMedia("(prefers-color-scheme: dark)").addEventListener("change", () => {
  if (worn?.theme === "system") applyAppearance(worn);
});

/// For a page without settings of its own to show: it looks as the settings
/// say, also after they change in another tab or window.
export function followAppearance() {
  const dress = () => invoke("get_settings").then(applyAppearance);
  listen("settings-changed", dress);
  return dress();
}

// (theme.css: the window is painted there, and pages let it through.)
if (WINDOWS) document.documentElement.dataset.os = "windows";
