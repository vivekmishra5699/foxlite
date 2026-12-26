// What Foxlite's own pages say differently on Windows and on a Mac.

/// (Not from the user agent: Settings ▸ Developer can make that anything.)
export const WINDOWS = navigator.platform.startsWith("Win");

/// `mac` on a Mac, `win` on Windows.
export const here = (mac, win) => (WINDOWS ? win : mac);

/**
 * Fit the page's own text to the system. In the HTML:
 *   data-win="PC"        what the element says on Windows
 *   data-win-title="…"   its tooltip there
 *   data-only="mac"      it is only there on that system ("win": with
 *                        `hidden`, which is taken off)
 */
export function fitPage() {
  for (const el of document.querySelectorAll("[data-only]")) {
    el.hidden = (el.dataset.only === "win") !== WINDOWS;
  }
  if (!WINDOWS) return;
  for (const el of document.querySelectorAll("[data-win]")) el.textContent = el.dataset.win;
  for (const el of document.querySelectorAll("[data-win-title]")) el.title = el.dataset.winTitle;
}
