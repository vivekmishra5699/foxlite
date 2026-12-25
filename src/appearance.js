// Shared appearance helpers used by every Foxlite surface (chrome + bundled
// pages): resolve the theme, pick the colour theme (palette) and apply the
// user's accent colour. Centralised so "system" theme, palettes and a custom
// accent behave identically everywhere.

/// Colour themes defined in theme.css (`data-palette`), in display order.
export const PALETTES = [
  { id: "foxlite", name: "Foxlite" },
  { id: "graphite", name: "Graphite" },
  { id: "ocean", name: "Ocean" },
  { id: "forest", name: "Forest" },
  { id: "rose", name: "Rosé" },
  { id: "lavender", name: "Lavender" },
  { id: "sand", name: "Sand" },
];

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
// accent }). An empty accent means "the colour theme's own accent" (which has
// a light and a dark variant); any other value overrides it. The soft / hover
// accent variants derive from `--accent` in theme.css via color-mix, so
// overriding `--accent` here recolours the entire UI.
export function applyAppearance({ theme, palette, accent } = {}) {
  const root = document.documentElement;
  root.dataset.theme = resolveTheme(theme);
  root.dataset.palette = PALETTES.some((p) => p.id === palette) ? palette : "foxlite";
  if (accent) {
    root.style.setProperty("--accent", accent);
    root.style.setProperty("--accent-text", labelOn(accent));
  } else {
    root.style.removeProperty("--accent");
    root.style.removeProperty("--accent-text");
  }
}
