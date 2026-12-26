// Element hiding (`adblock.rs`): runs in a world of its own in every frame,
// before the page's scripts. Tells Foxlite which class names and ids are in
// the page and hides what it says.
(() => {
  if (!/^https?:$/.test(location.protocol)) return;
  const say = foxliteChannel("foxliteSeen");
  const seen = new Set();
  let fresh = [];
  let waiting = false;
  let sheet = null;

  globalThis.foxliteHide = (selectors) => {
    try {
      if (!sheet) {
        sheet = new CSSStyleSheet();
        document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
      }
      // (One that this engine doesn't know spoils no other.)
      for (const s of selectors) {
        try {
          sheet.insertRule(`${s}{display:none!important}`, sheet.cssRules.length);
        } catch {}
      }
    } catch {}
  };

  const note = (name) => {
    if (seen.size > 20000 || seen.has(name)) return;
    seen.add(name);
    fresh.push(name);
  };
  const look = (el) => {
    if (el.id && typeof el.id === "string") note("#" + el.id);
    for (const c of el.classList) note("." + c);
  };
  const tell = () => {
    waiting = false;
    if (!fresh.length) return;
    say(JSON.stringify(fresh));
    fresh = [];
  };
  const soon = () => {
    if (waiting || !fresh.length) return;
    waiting = true;
    // The first ones at once, later ones together.
    seen.size < 200 ? queueMicrotask(tell) : setTimeout(tell, 40);
  };
  const lookAll = (root) => {
    look(root);
    for (const el of root.querySelectorAll("[class],[id]")) look(el);
  };

  say("[]");
  if (document.documentElement) lookAll(document.documentElement);
  new MutationObserver((changes) => {
    for (const c of changes) {
      if (c.type === "attributes") look(c.target);
      else for (const n of c.addedNodes) if (n.nodeType === 1) lookAll(n);
    }
    soon();
  }).observe(document, {
    subtree: true,
    childList: true,
    attributes: true,
    attributeFilter: ["class", "id"],
  });
  soon();
})();
