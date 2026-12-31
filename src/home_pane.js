// A small panel over the home page: Customise (home_look.js) and "Add a site"
// (home_add.js).

let dressed = null;
let open = null;

/// Their styles, the first time one is opened: most pages never need them.
export function withPanes() {
  const sheet = (href) =>
    new Promise((done) => {
      const link = document.createElement("link");
      link.rel = "stylesheet";
      link.href = href;
      link.onload = link.onerror = done;
      document.head.append(link);
    });
  dressed ||= Promise.all(["controls.css", "theme_editor.css", "home_look.css"].map(sheet));
  return dressed;
}

/// Show `el`, which `button` opens. Esc closes it, and so does a press
/// anywhere else; the keyboard goes back to where it was. Returns what closes
/// it: `close(true)` to go back to the button as well.
export function openPane(el, button, closed = () => {}) {
  open?.(false);
  open = close;
  el.hidden = false;
  button.setAttribute("aria-expanded", "true");
  const outside = (e) => {
    if (!el.contains(e.target) && !button.contains(e.target)) close(false);
  };
  const key = (e) => {
    if (e.key !== "Escape") return;
    e.preventDefault();
    close(true);
  };
  document.addEventListener("pointerdown", outside, true);
  document.addEventListener("keydown", key, true);
  function close(back) {
    open = null;
    document.removeEventListener("pointerdown", outside, true);
    document.removeEventListener("keydown", key, true);
    button.setAttribute("aria-expanded", "false");
    if (back) button.focus();
    el.hidden = true;
    closed();
  }
  return close;
}
