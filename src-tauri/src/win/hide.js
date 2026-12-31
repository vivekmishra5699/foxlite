// Element hiding (`adblock.rs`): runs in a world of its own in every frame,
// before the page's scripts. Tells Foxlite where it is and which class names
// and ids are in the page, and hides what it says.
(() => {
  if (!/^https?:$/.test(location.protocol)) return;
  const say = foxliteChannel("foxliteSeen");
  const seen = new Set();
  let fresh = [];
  let waiting = false;
  let naming = true;
  let sheet = null;

  // (A page that has style sheets of this kind of its own may put them in
  // the place of ours.)
  const keep = () => {
    if (sheet && !document.adoptedStyleSheets.includes(sheet))
      document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
  };
  // Rules, each `selector{…}`.
  globalThis.foxliteStyle = (rules) => {
    try {
      if (!sheet) {
        sheet = new CSSStyleSheet();
        // (Many at once; one that this engine doesn't know spoils no other.)
        sheet.replaceSync(rules.join("\n"));
      } else {
        for (const rule of rules) {
          try {
            sheet.insertRule(rule, sheet.cssRules.length);
          } catch {}
        }
      }
      keep();
    } catch {}
  };
  // `more`: names that turn up later matter, too.
  globalThis.foxliteHide = (selectors, more) => {
    if (selectors.length) foxliteStyle(selectors.map((s) => `${s}{display:none!important}`));
    if (more || !naming) return;
    naming = false;
    fresh = [];
    seen.clear();
    watch();
  };

  // A frame that was refused: the page is told it has loaded.
  globalThis.foxliteRefused = (url) => {
    for (const f of document.querySelectorAll("iframe,frame"))
      if (f.src === url) f.dispatchEvent(new Event("load"));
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
    say(JSON.stringify([location.href, fresh]));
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

  const observer = new MutationObserver((changes) => {
    keep();
    if (!naming) return;
    for (const c of changes) {
      if (c.type === "attributes") look(c.target);
      else for (const n of c.addedNodes) if (n.nodeType === 1) lookAll(n);
    }
    soon();
  });
  const watch = () => {
    observer.disconnect();
    const what = { subtree: true, childList: true };
    if (naming) Object.assign(what, { attributes: true, attributeFilter: ["class", "id"] });
    observer.observe(document, what);
  };

  say(JSON.stringify([location.href, null]));
  if (document.documentElement) lookAll(document.documentElement);
  watch();
  soon();
})();
