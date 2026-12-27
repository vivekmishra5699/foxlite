// Layouts (Settings ▸ Appearance ▸ Layout, View menu; the geometry is in
// layout.rs): body classes for the chrome's shape, and revealing the chrome
// a layout tucks away — zen's hidden chrome and the collapsed sidebar's rail.
//
// Body classes:
//   layout-standard | layout-compact | layout-sidebar | layout-zen
//   compact     the one-row shape (the compact layout, or zen revealing it)
//   vertical    the sidebar shape (the sidebar layout, or zen revealing it)
//   collapsed   the sidebar is its rail of icons
//   zen         zen: the chrome hides in the frame's edge (#zen-edge)
//   tucked      zen or the rail: the chrome stays out of the way until revealed
//   revealed    the backend has grown the webview over the page for it
//   shown       …and its content has slid / faded in (the CSS transition)
//   fullscreen  native full screen: no room for the window's own buttons
//   maximized   (Windows) no edge to resize by; the tabs reach the screen's
//
// Revealing: the pointer rests on zen's edge strip or on the rail; ⌘L / ⌘F /
// ⇧⌘A / ⌘T reveal from the backend (`chrome-window`). The chrome tucks
// itself away again once the pointer has left it, nothing in it has the
// keyboard and no dropdown, panel, menu or drag is open (`holds`). Nothing
// runs while the chrome is idle: pointer events, and one-shot timeouts while
// a reveal or a tuck is being decided.

const DWELL_EDGE = 140; // ms the pointer rests on zen's edge before revealing
const DWELL_RAIL = 320; // …on the rail (clicking a tab icon there is quicker)
const LINGER = 450; // after the pointer leaves, before tucking away
const GRACE_KEYS = 1400; // a reveal by shortcut stays at least this long

/**
 * @param {object} o
 * @param {(cmd: string, args?: object) => Promise<any>} o.invoke
 * @param {() => boolean} o.holds  something in the chrome needs it out
 * @param {(shape: string) => void} o.onShape  the shape changed
 */
export function initLayouts({ invoke, holds, onShape }) {
  const body = document.body;
  const chromeEl = document.getElementById("chrome");
  const edgeEl = document.getElementById("zen-edge");
  const ms = (name, fallback) => {
    const v = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
    return v.endsWith("ms") ? parseFloat(v) : v.endsWith("s") ? parseFloat(v) * 1000 : fallback;
  };

  let prefs = { layout: "standard", zen_from: "standard", collapsed: false };
  let shape = ""; // "standard" | "compact" | "sidebar" | "rail"
  let told = ""; // the shape `onShape` last heard (a revealed rail is the sidebar)
  let hover = false;
  let graceUntil = 0;
  let dwellTimer = 0;
  let tuckTimer = 0;
  let tucking = false;
  // Waiting for the chrome to be out (`whenShown`): focusing a field the
  // rail hides (display: none) would do nothing.
  let whenOut = [];

  const tucked = () => prefs.layout === "zen" || (prefs.layout === "sidebar" && prefs.collapsed);
  const revealed = () => body.classList.contains("revealed");

  /// Settings arrived (chrome-data): layout, zen_from, sidebar_collapsed.
  function applyPrefs(s) {
    const layout = ["standard", "compact", "sidebar", "zen"].includes(s.layout) ? s.layout : "standard";
    const from = ["standard", "compact", "sidebar"].includes(s.zen_from) ? s.zen_from : "standard";
    prefs = { layout, zen_from: from, collapsed: !!s.sidebar_collapsed };
    const form = layout === "zen" ? from : layout;
    for (const l of ["standard", "compact", "sidebar", "zen"]) body.classList.toggle(`layout-${l}`, l === layout);
    body.classList.toggle("compact", form === "compact");
    body.classList.toggle("vertical", form === "sidebar");
    body.classList.toggle("collapsed", layout === "sidebar" && prefs.collapsed);
    body.classList.toggle("zen", layout === "zen");
    body.classList.toggle("tucked", tucked());
    if (!tucked()) {
      clearTimeout(tuckTimer);
      tucking = false;
      body.classList.remove("shown");
    }
    shape = body.classList.contains("collapsed") ? "rail" : form;
    notify();
  }

  /// Tell chrome.js when the shape it lays the toolbar out for changes
  /// (the rail is the sidebar while it is out — `.shown`, which the CSS
  /// follows too).
  function notify() {
    const now = shape === "rail" && body.classList.contains("shown") ? "sidebar" : shape;
    if (now !== told) {
      told = now;
      onShape(now);
    }
  }

  /// The window's state (`chrome-window`): full screen, revealed.
  function applyWindow(w) {
    body.classList.toggle("fullscreen", !!w.fullscreen);
    body.classList.toggle("maximized", !!w.maximized);
    const was = revealed();
    body.classList.toggle("revealed", !!w.reveal);
    if (w.reveal && !was) {
      // Grown first (backend), then slide in — next frame, so the
      // transition starts from the tucked position.
      tucking = false;
      if (!hover) graceUntil = Date.now() + GRACE_KEYS;
      requestAnimationFrame(() => requestAnimationFrame(() => revealed() && setShown(true)));
      reconsider();
    } else if (!w.reveal) {
      // Tucked away before it came out: whatever waited for it is moot.
      whenOut = [];
      setShown(false);
      tucking = false;
    }
    notify();
  }

  function setShown(on) {
    body.classList.toggle("shown", on);
    if (on && whenOut.length) {
      // The CSS has let go of the hidden fields (`.shown`); style the DOM
      // that way before anything focuses into it.
      const run = whenOut;
      whenOut = [];
      notify();
      for (const fn of run) fn();
      return;
    }
    notify();
  }

  /// Run `fn` once the chrome is out: now, unless it is tucked away (zen,
  /// the rail) and not shown yet — then when the reveal under way (⌘L, ⌘F,
  /// ⇧⌘A reveal first, in the backend) has slid it in.
  function whenShown(fn) {
    if (!tucked() || body.classList.contains("shown")) {
      fn();
      return;
    }
    whenOut.push(fn);
    // Caught on its way out (still revealed, sliding away): back it comes.
    if (revealed() && tucking) unTuck();
  }

  function reveal() {
    if (!tucked() || revealed()) {
      if (tucking) unTuck();
      return;
    }
    invoke("set_chrome_reveal", { on: true });
  }

  function unTuck() {
    clearTimeout(tuckTimer);
    tucking = false;
    setShown(true);
  }

  /// Should revealed chrome go away now? (Called whenever pointer, focus,
  /// dropdowns, panels or menus change.)
  function reconsider() {
    clearTimeout(tuckTimer);
    if (!tucked() || !revealed()) return;
    if (hover || holds()) {
      if (tucking) unTuck();
      return;
    }
    const wait = Math.max(LINGER, graceUntil - Date.now());
    tuckTimer = setTimeout(tuck, wait);
  }

  /// Slide out, then hand the window back to the page.
  function tuck(now = false) {
    clearTimeout(tuckTimer);
    if (!revealed() || (!now && (hover || holds()))) return;
    tucking = true;
    setShown(false);
    tuckTimer = setTimeout(
      () => {
        if (tucking) invoke("set_chrome_reveal", { on: false });
      },
      // The rail snaps back at once (it is the same DOM as the sidebar, so
      // there is no fading one into the other); zen slides away first.
      now || body.classList.contains("collapsed") ? 0 : ms("--dur-slow", 260) + 40
    );
  }

  // Pointer over the chrome itself.
  chromeEl.addEventListener("mouseenter", () => {
    hover = true;
    if (shape === "rail" && !revealed()) {
      clearTimeout(dwellTimer);
      dwellTimer = setTimeout(() => hover && reveal(), DWELL_RAIL);
    } else if (tucking) {
      unTuck();
    }
    clearTimeout(tuckTimer);
  });
  // A click on the rail itself (a tab icon) is using the rail, not asking
  // for the sidebar.
  chromeEl.addEventListener("mousedown", () => {
    if (shape === "rail" && !revealed()) clearTimeout(dwellTimer);
  });
  chromeEl.addEventListener("mouseleave", () => {
    hover = false;
    clearTimeout(dwellTimer);
    reconsider();
  });
  // Zen's edge strip: rest the pointer on it.
  edgeEl.addEventListener("mouseenter", () => {
    clearTimeout(dwellTimer);
    dwellTimer = setTimeout(reveal, DWELL_EDGE);
  });
  edgeEl.addEventListener("mouseleave", () => clearTimeout(dwellTimer));
  // A click on the see-through margin round floating chrome was meant for
  // the page: get out of its way at once. (Dropdowns and panels sit there
  // too, and handle their own clicks.)
  document.addEventListener("mousedown", (e) => {
    if (!revealed() || !tucked()) return;
    if (e.target.closest?.("#chrome, .suggest, #dl-panel, #switcher, #toast")) return;
    hover = false;
    tuck(true);
  });
  // The chrome webview lost the keyboard: a click into the page — or a
  // click on the chrome itself, which hands the keyboard back to the page
  // (`focus_page`, `focus_tab`). The pointer is where it was: no
  // `mouseenter` will come to say so, so ask where it is.
  window.addEventListener("blur", () => {
    hover = chromeEl.matches(":hover");
    reconsider();
  });
  document.addEventListener("focusout", () => setTimeout(reconsider, 0));

  return {
    applyPrefs,
    applyWindow,
    reconsider,
    reveal,
    whenShown,
    /// Zen hides the chrome right now (its notices need a box of their own).
    zenIdle: () => prefs.layout === "zen" && !revealed(),
    /// The rail shows its notices inside itself.
    railIdle: () => shape === "rail" && !revealed(),
    shape: () => told,
    prefs: () => prefs,
  };
}
