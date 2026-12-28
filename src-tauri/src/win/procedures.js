// What a block list hides by more than a selector (`adblock.rs`, after
// `hide.js` and in its world): "the box with this text in it", "three up from
// the link that…". `filters`: the engine's JSON, a list of steps and what to
// do with what they lead to.
(filters) => {
  const mark = "data-" + Math.random().toString(36).slice(2).replace(/\d/g, "x");
  const escaped = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  // `text` or `/regex/flags`.
  const pattern = (arg, whole) => {
    const m = /^\/(.+)\/([a-z]*)$/s.exec(arg);
    if (m) return new RegExp(m[1], m[2].replace(/[gy]/g, ""));
    return new RegExp(whole ? `^${escaped(arg)}$` : escaped(arg));
  };
  const unquoted = (s) => s.trim().replace(/^(["'])(.*)\1$/s, "$2");

  const matchesCss = (pseudo) => (arg) => {
    const at = arg.indexOf(":");
    const name = arg.slice(0, at).trim();
    const value = pattern(arg.slice(at + 1).trim(), true);
    return (nodes) => nodes.filter((n) => value.test(getComputedStyle(n, pseudo).getPropertyValue(name)));
  };
  // Each step: from elements to elements.
  const STEPS = {
    "css-selector": (arg) => {
      // One that goes on from where the steps before it led.
      if (!/^[\s>+~]/.test(arg)) return (nodes) => nodes.filter((n) => n.matches(arg));
      if (!/^\s*[+~]/.test(arg)) return (nodes) => nodes.flatMap((n) => [...n.querySelectorAll(`:scope ${arg}`)]);
      return (nodes) =>
        nodes.flatMap((n) => {
          if (!n.parentElement) return [];
          const place = [...n.parentElement.children].indexOf(n) + 1;
          return [...n.parentElement.querySelectorAll(`:scope > :nth-child(${place}) ${arg}`)];
        });
    },
    "has-text": (arg) => {
      const text = pattern(arg);
      return (nodes) => nodes.filter((n) => text.test(n.textContent));
    },
    "min-text-length": (arg) => (nodes) => nodes.filter((n) => n.textContent.length >= +arg),
    "matches-attr": (arg) => {
      const [, name, value] = /^("[^"]*"|\/.+?\/[a-z]*(?==|$)|[^=]+)(?:=(.*))?$/s.exec(arg.trim());
      const names = pattern(unquoted(name), true);
      const values = value === undefined ? /^/ : pattern(unquoted(value), true);
      return (nodes) => nodes.filter((n) => [...n.attributes].some((a) => names.test(a.name) && values.test(a.value)));
    },
    "matches-css": matchesCss(null),
    "matches-css-before": matchesCss("::before"),
    "matches-css-after": matchesCss("::after"),
    "matches-path": (arg) => {
      const path = pattern(arg);
      return (nodes) => (path.test(location.pathname + location.search) ? nodes : []);
    },
    upward: (arg) => {
      const up = (n) => {
        if (!/^\d+$/.test(arg)) return n.parentElement?.closest(arg);
        for (let i = +arg; n && i > 0; i--) n = n.parentElement;
        return n;
      };
      return (nodes) => nodes.map(up).filter(Boolean);
    },
    xpath: (arg) => (nodes) =>
      nodes.flatMap((n) => {
        const found = document.evaluate(arg, n, null, XPathResult.UNORDERED_NODE_SNAPSHOT_TYPE, null);
        return Array.from({ length: found.snapshotLength }, (_, i) => found.snapshotItem(i));
      }),
  };

  const DOES = {
    hide: () => (n) => n.setAttribute(mark, ""),
    remove: () => (n) => n.remove(),
    style: (arg) => {
      const from = document.createElement("i").style;
      from.cssText = arg;
      return (n) => {
        for (const p of from) n.style.setProperty(p, from.getPropertyValue(p), "important");
      };
    },
    "remove-attr": (arg) => (n) => n.hasAttribute(arg) && n.removeAttribute(arg),
    "remove-class": (arg) => (n) => n.classList.contains(arg) && n.classList.remove(arg),
  };

  const rules = [`[${mark}]{display:none!important}`];
  const work = [];
  for (const json of filters) {
    try {
      const { selector: steps, action } = JSON.parse(json);
      const first = steps[0].type === "css-selector" ? steps[0].arg : null;
      if (steps.length === 1 && action?.type === "style") {
        rules.push(`${first}{${action.arg}}`);
        continue;
      }
      work.push({
        first: first ?? "*",
        steps: steps.slice(first === null ? 0 : 1).map((s) => STEPS[s.type](s.arg)),
        act: DOES[action?.type ?? "hide"](action?.arg),
        hides: !action,
      });
    } catch {}
  }
  foxliteStyle(rules);
  if (!work.length) return;

  let hidden = new Set();
  const run = () => {
    const now = new Set();
    for (const w of work) {
      try {
        let nodes = [...document.querySelectorAll(w.first)];
        for (const step of w.steps) {
          if (!nodes.length) break;
          nodes = step(nodes);
        }
        for (const n of nodes) {
          if (n === document.documentElement || n.nodeType !== 1) continue;
          w.act(n);
          if (w.hides) now.add(n);
        }
      } catch {}
    }
    // What it was hidden for is gone.
    for (const n of hidden) if (!now.has(n)) n.removeAttribute(mark);
    hidden = now;
  };

  // At once, and whenever something is new — but never most of the time.
  let timer = 0;
  let took = 0;
  const go = () => {
    timer = 0;
    const start = performance.now();
    run();
    took = performance.now() - start;
  };
  go();
  new MutationObserver(() => {
    timer ||= setTimeout(go, Math.max(50, took * 10));
  }).observe(document, { subtree: true, childList: true });
};
