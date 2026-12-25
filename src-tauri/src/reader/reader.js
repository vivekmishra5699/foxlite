// The reader: an article without the page around it. Runs in Foxlite's
// isolated world (`page_world`) and only once the owner asks for it —
// `reader/mod.rs` sends this file, reader.css and Mozilla's Readability
// along with the request.
//
// Readability picks the article out of a copy of the page. What it finds is
// still the page's markup, so it is built anew from a short list of harmless
// elements and attributes, inside a closed shadow root the page can neither
// style nor look into. The page itself stays as it was, hidden, and comes
// back when the reader closes.

/* exported foxliteReaderMake */
function foxliteReaderMake() {
  "use strict";

  const HTML = "http://www.w3.org/1999/xhtml";
  const MATH = "http://www.w3.org/1998/Math/MathML";
  const words = (s) => new Set(s.split(" "));
  /** Copied; anything else is replaced by its contents … */
  const KEEP = words(
    "p h1 h2 h3 h4 h5 h6 ul ol li dl dt dd blockquote pre code kbd samp var em strong b i u s del ins sub sup small " +
      "mark abbr cite q dfn time figure figcaption picture source img table caption thead tbody tfoot tr th td hr br wbr " +
      "a ruby rt rp bdi bdo details summary div section video audio track"
  );
  /** … and these are left out with their contents. */
  const DROP = words(
    "script style noscript template object embed applet link meta base title head input button select textarea option " +
      "datalist progress meter dialog canvas svg map area frame frameset portal slot"
  );
  const MATHML = words(
    "math semantics mrow mi mn mo ms mtext mspace mfrac msqrt mroot mstyle merror mpadded mphantom msub msup msubsup " +
      "munder mover munderover mmultiscripts mprescripts none mtable mtr mtd"
  );
  const ATTRS = {
    "*": ["dir", "lang", "title"],
    a: ["href"],
    img: ["src", "srcset", "sizes", "alt", "width", "height"],
    source: ["src", "srcset", "sizes", "type", "media"],
    video: ["src", "poster", "width", "height"],
    audio: ["src"],
    track: ["src", "kind", "srclang", "label"],
    td: ["colspan", "rowspan", "headers"],
    th: ["colspan", "rowspan", "scope"],
    ol: ["start", "reversed", "type"],
    li: ["value"],
    time: ["datetime"],
    details: ["open"],
  };
  const MATH_ATTRS = ["display", "mathvariant", "stretchy", "fence", "separator", "accent", "accentunder", "linethickness", "columnalign", "rowspan", "columnspan", "width", "height", "dir"];
  /** Attributes holding an address, and what it may be. */
  const LINK = /^(https?|mailto|tel):/i;
  const MEDIA = /^(https?:|blob:|data:(image|audio|video)\/)/i;

  function address(value, allowed) {
    try {
      const u = new URL(value, document.baseURI).href;
      return allowed.test(u) ? u : null;
    } catch {
      return null;
    }
  }

  function copyAttributes(from, to, names) {
    for (const name of names) {
      let value = from.getAttribute(name);
      if (value == null) continue;
      if (name === "href") value = address(value, LINK);
      else if (name === "src" || name === "poster") value = address(value, MEDIA);
      else if ((name === "width" || name === "height") && !/^\d+$/.test(value)) value = null;
      if (value != null) to.setAttribute(name, value);
    }
  }

  /** `node`'s contents, built anew into `into`. */
  function build(node, into, depth) {
    if (depth > 400) {
      into.append(node.textContent);
      return;
    }
    for (const child of node.childNodes) {
      if (child.nodeType === Node.TEXT_NODE) {
        into.append(child.data);
        continue;
      }
      if (child.nodeType !== Node.ELEMENT_NODE) continue;
      const name = child.localName;
      if (child.namespaceURI === MATH) {
        if (!MATHML.has(name)) continue; // annotations: the formula's source
        const el = document.createElementNS(MATH, name);
        copyAttributes(child, el, MATH_ATTRS);
        build(child, el, depth + 1);
        into.append(el);
        continue;
      }
      if (child.namespaceURI !== HTML || DROP.has(name)) continue;
      if (name === "iframe") {
        // An embedded video (Readability keeps no other frames): a link.
        const href = address(child.getAttribute("src") || "", /^https?:/i);
        if (href) {
          const a = document.createElement("a");
          a.href = href;
          a.className = "embed";
          a.textContent = `Watch on ${new URL(href).hostname.replace(/^www\./, "")}`;
          into.append(a);
        }
        continue;
      }
      if (!KEEP.has(name)) {
        build(child, into, depth + 1);
        continue;
      }
      const el = document.createElement(name);
      copyAttributes(child, el, ATTRS["*"]);
      copyAttributes(child, el, ATTRS[name] || []);
      const id = child.id || (name === "a" && child.getAttribute("name"));
      if (id) el.id = id; // targets of footnotes and contents lists
      if (name === "img") {
        if (!el.hasAttribute("src") && !el.hasAttribute("srcset")) continue;
        el.loading = "lazy";
        el.decoding = "async";
      } else if (name === "video" || name === "audio") {
        el.controls = true;
        el.preload = "none";
      }
      build(child, el, depth + 1);
      if (name === "table") {
        const box = document.createElement("div");
        box.className = "table";
        box.append(el);
        into.append(box);
      } else {
        into.append(el);
      }
    }
  }

  /** The article of the page, or null. */
  function article(Readability) {
    const copy = document.cloneNode(true);
    const found = new Readability(copy, {
      serializer: (el) => el,
      // A page so large that reading it would freeze the tab.
      maxElemsToParse: 80000,
    }).parse();
    return found && found.content && prose(found.content) >= 200 ? found : null;
  }

  /** Characters in running text: a shop's or a search's list has hardly any. */
  function prose(content) {
    let n = 0;
    for (const p of content.querySelectorAll("p, li, dd, blockquote, pre")) {
      const length = p.textContent.trim().length;
      if (length >= 60) n += length;
    }
    return n;
  }

  // ---- the look -----------------------------------------------------------

  const THEMES = { auto: "Like the system", light: "Light", sepia: "Sepia", dark: "Dark" };
  const MIN = 14;
  const MAX = 30;
  const post = (m) => webkit.messageHandlers.foxlite.postMessage(JSON.stringify(m));

  let host = null;
  let look = { size: 19, font: "serif", theme: "auto" };
  /** What was changed on <html> and <body>: [element, property, value, priority], or just
   * [element] when it had no style attribute. */
  let undo = [];
  let scrolled = [0, 0];

  function pin(el, styles) {
    if (!el.hasAttribute("style")) undo.push([el]);
    for (const [name, value] of Object.entries(styles)) {
      undo.push([el, name, el.style.getPropertyValue(name), el.style.getPropertyPriority(name)]);
      el.style.setProperty(name, value, "important");
    }
  }

  const GROUND = { light: "#ffffff", sepia: "#f6efe0", dark: "#1c1b1f" };
  const night = matchMedia("(prefers-color-scheme: dark)");

  function dress(root) {
    const theme = look.theme === "auto" ? (night.matches ? "dark" : "light") : look.theme;
    const frame = root.querySelector(".reader");
    frame.dataset.theme = theme;
    frame.dataset.font = look.font;
    frame.style.setProperty("--size", `${look.size}px`);
    const html = document.documentElement;
    html.style.setProperty("background", GROUND[theme], "important");
    html.style.setProperty("color-scheme", theme === "dark" ? "dark" : "light", "important");
    for (const b of root.querySelectorAll("[data-pick]")) {
      b.setAttribute("aria-checked", String(b.dataset.pick === look.theme));
    }
    root.querySelector(".smaller").disabled = look.size <= MIN;
    root.querySelector(".larger").disabled = look.size >= MAX;
    const font = root.querySelector(".font");
    font.textContent = look.font === "serif" ? "Serif" : "Sans";
    font.title = look.font === "serif" ? "Switch to a sans-serif font" : "Switch to a serif font";
  }

  function make(tag, className, text) {
    const e = document.createElement(tag);
    if (className) e.className = className;
    if (text) e.textContent = text;
    return e;
  }

  function bar(change, close) {
    const box = make("div", "bar");
    box.setAttribute("role", "toolbar");
    box.setAttribute("aria-label", "Reader");
    const button = (className, label, text, act) => {
      const b = make("button", className, text);
      b.type = "button";
      b.title = label;
      b.setAttribute("aria-label", label);
      b.addEventListener("click", act);
      box.append(b);
      return b;
    };
    button("smaller", "Smaller text", "A", () => change({ size: Math.max(MIN, look.size - 1) }));
    button("larger", "Larger text", "A", () => change({ size: Math.min(MAX, look.size + 1) }));
    button("font", "Font", "", () => change({ font: look.font === "serif" ? "sans" : "serif" }));
    for (const [id, label] of Object.entries(THEMES)) {
      const b = button(`theme ${id}`, label, "", () => change({ theme: id }));
      b.setAttribute("role", "radio");
      b.dataset.pick = id;
    }
    button("close", "Close the reader (Esc)", "✕", close);
    return box;
  }

  /** The headline, without the site's name behind it. */
  function headline(found) {
    const flat = (s) => (s || "").replace(/\s+/g, " ").trim();
    const title = flat(found.title) || flat(document.title);
    const heads = document.querySelectorAll("h1");
    const head = heads.length === 1 ? flat(heads[0].textContent) : "";
    if (head.length > 5 && title.startsWith(head)) return head;
    const site = flat(found.siteName);
    const cut = title.length - site.length;
    const sep = site && title.endsWith(site) && /^(.+?)\s*[|–—·:»-]\s*$/.exec(title.slice(0, cut));
    return sep ? sep[1] : title;
  }

  /** "Jane Doe · 3 May 2026 · 6 min" */
  function details(found) {
    const parts = [];
    const by = (found.byline || "").replace(/\s+/g, " ").trim();
    if (by && by.length < 120) parts.push(by);
    const date = found.publishedTime && new Date(found.publishedTime);
    if (date && !Number.isNaN(+date)) parts.push(date.toLocaleDateString(undefined, { dateStyle: "long" }));
    const text = found.textContent || "";
    const dense = (text.match(/[\u3040-\u30ff\u3400-\u9fff\uac00-\ud7af]/g) || []).length;
    parts.push(`${Math.max(1, Math.round((text.length - dense) / 1100 + dense / 450))} min`);
    return parts.join(" · ");
  }

  function open(Readability, css, wanted) {
    if (host) return "on";
    const found = article(Readability);
    if (!found) return "none";
    Object.assign(look, wanted);

    const outer = document.createElement("div");
    // Closed: the page can't reach in.
    const root = outer.attachShadow({ mode: "closed" });
    const sheet = new CSSStyleSheet();
    sheet.replaceSync(css);
    root.adoptedStyleSheets = [sheet];

    const frame = make("div", "reader");
    const main = make("main");
    if (found.dir === "rtl" || found.dir === "ltr") main.dir = found.dir;
    const lang = found.lang || document.documentElement.lang;
    if (lang) main.lang = lang;
    const head = make("header");
    head.append(make("div", "site", found.siteName || location.hostname.replace(/^www\./, "")));
    head.append(make("h1", "", headline(found)));
    head.append(make("div", "details", details(found)));
    const body = make("article");
    build(found.content, body, 0);
    main.append(head, body);

    const change = (what) => {
      Object.assign(look, what);
      dress(root);
      post({ t: "look", ...look });
    };
    frame.append(
      bar(change, () => close(true)),
      main
    );
    root.append(frame);

    // Links within the article: their targets are in here, not in the page.
    root.addEventListener("click", (e) => {
      const a = e.target.closest && e.target.closest("a[href]");
      if (!a) return;
      const [page, hash] = a.href.split("#");
      if (!hash || page !== location.href.split("#")[0]) return;
      e.preventDefault();
      let id = hash;
      try {
        id = decodeURIComponent(hash);
      } catch {}
      const target = root.getElementById(id) || root.getElementById(hash);
      if (target) target.scrollIntoView();
    });
    // The page's own shortcuts and click handlers don't hear of any of it.
    for (const type of ["click", "mousedown", "mouseup", "pointerdown", "pointerup", "dblclick", "contextmenu", "touchstart", "touchend"]) {
      outer.addEventListener(type, (e) => e.stopPropagation());
    }

    scrolled = [scrollX, scrollY];
    undo = [];
    const html = document.documentElement;
    pin(html, {
      display: "block",
      position: "static",
      overflow: "auto",
      width: "auto",
      "max-width": "none",
      height: "auto",
      "max-height": "none",
      margin: "0",
      padding: "0",
      border: "0",
      opacity: "1",
      visibility: "visible",
      transform: "none",
      filter: "none",
      zoom: "1",
      "scroll-behavior": "auto",
      "pointer-events": "auto",
      background: GROUND.light,
      "color-scheme": "light",
    });
    if (document.body) pin(document.body, { display: "none" });
    html.append(outer);
    host = outer;
    host.redress = () => dress(root);
    // The bar steps aside while the owner reads on.
    let last = 0;
    host.scrolled = () => {
      const away = scrollY > last && scrollY > 60;
      if (Math.abs(scrollY - last) > 4 || scrollY < 60) {
        root.querySelector(".bar").classList.toggle("away", away);
        last = scrollY;
      }
    };
    addEventListener("scroll", host.scrolled, { passive: true });
    dress(root);
    night.addEventListener("change", host.redress);
    addEventListener("keydown", onKey, true);
    scrollTo(0, 0);
    return "on";
  }

  function onKey(e) {
    if (e.key === "Escape" && e.isTrusted && !e.metaKey && !e.ctrlKey && !e.altKey) {
      e.preventDefault();
      e.stopImmediatePropagation();
      close(true);
    }
  }

  /** `tell`: closed from in here, which Foxlite doesn't know yet. */
  function close(tell) {
    if (!host) return "";
    night.removeEventListener("change", host.redress);
    removeEventListener("scroll", host.scrolled);
    removeEventListener("keydown", onKey, true);
    host.remove();
    host = null;
    for (const [el, name, value, priority] of undo.reverse()) {
      if (!name) {
        // (WebKit writes the attribute late: unread, it would come back.)
        if (el.getAttribute("style") === "") el.removeAttribute("style");
      } else if (value) el.style.setProperty(name, value, priority);
      else el.style.removeProperty(name);
    }
    undo = [];
    scrollTo(...scrolled);
    if (tell) post({ t: "closed" });
    return "available";
  }

  return {
    open,
    close: () => close(false),
    get on() {
      return !!host && host.isConnected;
    },
  };
}
