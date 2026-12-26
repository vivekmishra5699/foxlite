// Foxlite's page helpers for agents: read a page as Markdown, list links,
// find text, parse search results, outline the interactive elements with
// refs, and act on them. Loaded on demand into Foxlite's isolated content
// world (WKContentWorld "foxlite-agent") of an agent's tab — the page can't
// see or change any of it; only the DOM is shared. Arguments arrive as
// values (`run(cmd, args)`), never pasted into source. Every answer is a
// JSON string: a result object, or {error, code, detail} — `error` in
// Foxlite's own words, `detail` what the page contributed (an element's
// name, a select's options), which Foxlite fences as page text.
//
// Form fields: no helper emits the values of password, one-time-code and
// payment-card fields; in the owner's own tab (`args.owner`) no form-field
// value is emitted at all, and no selector comes in (exec.rs refuses them).
//
// Also runs unchanged in a plain page (the tests load it into Playwright's
// WebKit against saved fixtures: tools/agent-tests/).
(() => {
  if (globalThis.__foxliteAgent) return;

  // ---- small helpers -------------------------------------------------------------
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const norm = (s) => (s || "").replace(/[\s ]+/g, " ").trim();
  const lower = (s) => (s || "").toLowerCase();
  class Fail extends Error {
    /** `message`: Foxlite's words only; `detail`: anything from the page. */
    constructor(message, code, detail) {
      super(message);
      this.code = code || "page";
      this.detail = detail || "";
    }
  }
  /** At most `n` characters of `s`. */
  const cap = (s, n) => {
    s = String(s == null ? "" : s);
    return s.length > n ? s.slice(0, n) + "… (cut)" : s;
  };
  // Longest text a helper hands back (characters) — Foxlite pages through
  // it and caps what it takes from WebKit too.
  const MAX_TEXT = 3000000;
  // Fields whose value is a secret: never emitted.
  const SECRET_AUTOCOMPLETE = /(^|\s)(cc-[a-z-]+|one-time-code|current-password|new-password)(\s|$)/i;
  const secretField = (el) =>
    (el.tagName === "INPUT" && lower(el.type) === "password") || SECRET_AUTOCOMPLETE.test(el.getAttribute("autocomplete") || "");
  /** A button's caption is page text; anything else in a field is the
   *  user's input. */
  const buttonLike = (el) => el.tagName === "INPUT" && /^(button|submit|reset)$/i.test(el.type || "");
  /** The value of a form field as a tool may show it: never a secret
   *  field's; in the owner's tab (`owner`) none at all ("" then). */
  function fieldValue(el, owner) {
    if (buttonLike(el)) return el.value || "";
    if (owner || secretField(el)) return "";
    if (el.tagName === "SELECT") return [...el.selectedOptions].map((o) => o.text).join(", ");
    return el.value == null ? "" : String(el.value);
  }
  const absUrl = (href) => {
    if (!href) return "";
    try {
      const u = new URL(href, document.baseURI);
      if (!/^(https?|mailto|tel|ftp):$/.test(u.protocol)) return "";
      // (A page opened as https://name:password@site/ gives both to its links.)
      if (u.username || u.password) u.username = u.password = "";
      return u.href;
    } catch (_) {
      return "";
    }
  };
  const SKIP_TAGS = new Set([
    "SCRIPT", "STYLE", "NOSCRIPT", "TEMPLATE", "SVG", "CANVAS", "IFRAME", "OBJECT", "EMBED",
    "HEAD", "META", "LINK", "BASE", "DIALOG", "MAP", "AREA", "SLOT",
  ]);
  const styleOf = (el) => {
    try {
      return getComputedStyle(el);
    } catch (_) {
      return null;
    }
  };
  /** Is the element rendered (not display:none / visibility:hidden / hidden)? */
  const shown = (el) => {
    if (!el || el.nodeType !== 1) return false;
    if (el.hidden || el.getAttribute("aria-hidden") === "true") return false;
    if (typeof el.checkVisibility === "function") {
      try {
        if (!el.checkVisibility({ checkVisibilityCSS: true })) return false;
      } catch (_) {}
    }
    const st = styleOf(el);
    if (!st) return true;
    if (st.display === "none" || st.visibility === "hidden" || st.visibility === "collapse") return false;
    if (st.display === "contents") return true;
    return true;
  };
  const hasBox = (el) => {
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  const BLOCK = new Set([
    "ADDRESS", "ARTICLE", "ASIDE", "BLOCKQUOTE", "DETAILS", "DIALOG", "DD", "DIV", "DL", "DT",
    "FIELDSET", "FIGCAPTION", "FIGURE", "FOOTER", "FORM", "H1", "H2", "H3", "H4", "H5", "H6",
    "HEADER", "HGROUP", "HR", "LI", "MAIN", "NAV", "OL", "P", "PRE", "SECTION", "TABLE", "UL",
    "SUMMARY", "TR", "TD", "TH", "TBODY", "THEAD", "TFOOT", "CAPTION", "CENTER", "MENU",
  ]);
  const isBlock = (el) => BLOCK.has(el.tagName) || (el.tagName.includes("-") && (styleOf(el) || {}).display === "block");

  // Words that mark boilerplate (or content) in class names and ids.
  const NEG = /(^|[\s_-])(nav|navbar|menu|breadcrumbs?|sidebar|side-bar|footer|masthead|banner|promo|sponsor|advert|ads?|ad-slot|outbrain|taboola|share|sharing|social|related|recommend|newsletter|subscribe|signup|sign-up|cookie|consent|gdpr|popup|modal|overlay|toolbar|widget|skip|hidden|print-only|disclaimer|pagination|pager)([\s_-]|$)/i;
  const POS = /(^|[\s_-])(article|content|entry|post|story|main|body|text|markdown|prose|blog|doc|docs|documentation|page-content|thread|topic|comment-body|message|answer|question)([\s_-]|$)/i;
  const OVERLAY = /(cookie|consent|gdpr|onetrust|didomi|cmp|paywall|newsletter|subscribe|modal|popup|interstitial)/i;
  const sig = (el) => `${el.className && typeof el.className === "string" ? el.className : ""} ${el.id || ""} ${el.getAttribute("role") || ""}`;

  // ---- settle: wait for pages that render after load ----------------------------------
  /** Wait for the document to be loaded and the DOM to stop changing for a
   *  moment (pages that render after load), at most `cap` ms. */
  const BUSY = '[aria-busy="true"], .spinner, .loading, .loader, .skeleton, [class*="skeleton"], [class*="spinner"], [class*="loading-"]';
  /** Does the page look unfinished: hardly any visible text yet, or a
   *  spinner / skeleton showing? */
  function busy() {
    const body = document.body;
    if (!body) return true;
    if ((body.innerText || "").trim().length < 200) return true;
    for (const el of document.querySelectorAll(BUSY)) if (shown(el) && hasBox(el)) return true;
    return false;
  }
  /** Wait for the document to be loaded and the DOM to stop changing for a
   *  moment (pages that render after load), at most `cap` ms. `quick`:
   *  don't wait at all when the page already looks finished. */
  async function settle(cap, quick) {
    const start = Date.now();
    const until = start + (cap || 0);
    while (document.readyState === "loading" && Date.now() < until) await sleep(50);
    if (!cap || (quick && !busy())) return;
    let last = Date.now();
    const mo = new MutationObserver(() => (last = Date.now()));
    try {
      mo.observe(document.documentElement, { childList: true, subtree: true, characterData: true });
      // Quiet for 400 ms, and no longer looking unfinished (an app shell
      // still loading gets until 1.5 s to fill in, a spinner until `cap`).
      for (;;) {
        const now = Date.now();
        if (now >= until) break;
        if (now - last >= 400 && (!busy() || now - start > (document.querySelector(BUSY) ? cap : 1500))) break;
        await sleep(80);
      }
    } finally {
      mo.disconnect();
    }
  }

  // ---- metadata ---------------------------------------------------------------------
  function meta(...names) {
    for (const n of names) {
      const el = document.querySelector(`meta[property="${n}"], meta[name="${n}"], meta[itemprop="${n}"]`);
      const v = el && norm(el.getAttribute("content"));
      if (v) return v;
    }
    return "";
  }
  function jsonLd() {
    const out = {};
    for (const s of document.querySelectorAll('script[type="application/ld+json"]')) {
      try {
        let data = JSON.parse(s.textContent);
        const list = Array.isArray(data) ? data : data["@graph"] ? data["@graph"] : [data];
        for (const d of list) {
          if (!d || typeof d !== "object") continue;
          if (!out.date && d.datePublished) out.date = String(d.datePublished);
          if (!out.author && d.author) {
            const a = Array.isArray(d.author) ? d.author : [d.author];
            out.author = a.map((x) => (typeof x === "string" ? x : x && x.name)).filter(Boolean).join(", ");
          }
          if (!out.title && d.headline) out.title = String(d.headline);
        }
      } catch (_) {}
    }
    return out;
  }
  function metadata(root) {
    const ld = jsonLd();
    const h1 = (root && root.querySelector("h1")) || document.querySelector("h1");
    let title = norm(document.title);
    const og = meta("og:title", "twitter:title");
    if (og && (!title || title.includes(og))) title = og;
    if (!title && h1) title = norm(h1.textContent);
    let byline = meta("author", "article:author", "parsely-author", "sailthru.author") || ld.author || "";
    if (!byline) {
      const b = (root || document).querySelector('[rel="author"], [itemprop="author"], .byline, .author, .post-author');
      if (b) byline = norm(b.textContent).slice(0, 120);
    }
    let date = meta("article:published_time", "datePublished", "date", "dc.date", "pubdate", "og:updated_time") || ld.date || "";
    if (!date) {
      const t = (root || document).querySelector("time[datetime]") || document.querySelector("article time[datetime]");
      if (t) date = t.getAttribute("datetime");
    }
    return {
      title: title.slice(0, 500),
      byline: byline.slice(0, 200),
      date: date.slice(0, 80),
      site: meta("og:site_name", "application-name").slice(0, 120),
      lang: (document.documentElement.lang || "").slice(0, 40),
      url: cap(location.href, 4096),
    };
  }

  // ---- main content -------------------------------------------------------------------
  const directText = (el) => {
    let n = 0;
    for (const c of el.childNodes) if (c.nodeType === 3) n += c.data.trim().length;
    return n;
  };
  function linkDensity(el) {
    const total = norm(el.textContent).length || 1;
    let links = 0;
    for (const a of el.querySelectorAll("a")) links += norm(a.textContent).length;
    return Math.min(1, links / total);
  }
  function classWeight(el) {
    const s = sig(el);
    let w = 0;
    if (NEG.test(s)) w -= 25;
    if (POS.test(s)) w += 25;
    const tag = el.tagName;
    if (tag === "ARTICLE" || tag === "MAIN") w += 30;
    if (tag === "NAV" || tag === "ASIDE" || tag === "FOOTER" || tag === "HEADER") w -= 30;
    const role = el.getAttribute("role");
    if (role === "main" || role === "article") w += 30;
    if (role === "navigation" || role === "complementary" || role === "contentinfo" || role === "banner") w -= 30;
    return w;
  }
  /** The element holding the page's main content (Readability-style
   *  scoring of paragraph-bearing blocks, with repeated posts of a thread
   *  kept together). */
  function mainRoot() {
    const body = document.body;
    if (!body) return document.documentElement;
    const bodyLen = norm(body.innerText || body.textContent).length || 1;
    const scores = new Map();
    const paras = body.querySelectorAll("p, pre, td, blockquote, li, dd, div, section, article, span");
    let seen = 0;
    for (const p of paras) {
      if (++seen > 20000) break;
      const tag = p.tagName;
      let len;
      if (tag === "DIV" || tag === "SECTION" || tag === "ARTICLE" || tag === "SPAN" || tag === "LI" || tag === "TD" || tag === "DD") {
        len = directText(p);
      } else {
        len = norm(p.textContent).length;
      }
      if (len < 25) continue;
      if (p.closest("nav, footer, aside, [role=navigation], [role=contentinfo], header[role=banner], form")) continue;
      const commas = (p.textContent.match(/[,，、]/g) || []).length;
      const score = 1 + commas + Math.min(Math.floor(len / 100), 3);
      let node = p.parentElement;
      let level = 0;
      while (node && node !== document.documentElement && level < 5) {
        if (!scores.has(node)) scores.set(node, classWeight(node));
        scores.set(node, scores.get(node) + score / (level === 0 ? 1 : level === 1 ? 2 : level * 3));
        node = node.parentElement;
        level++;
      }
    }
    let best = null;
    let bestScore = 0;
    for (const [el, s] of scores) {
      if (el === body) continue;
      const final = s * (1 - linkDensity(el));
      if (final > bestScore) {
        bestScore = final;
        best = el;
      }
    }
    // An explicit main / single article wins when it holds most of the text.
    const marked = [...body.querySelectorAll("main, [role=main]")].concat(
      [...body.querySelectorAll("article")].length === 1 ? [body.querySelector("article")] : []
    );
    for (const m of marked) {
      const len = norm(m.innerText || m.textContent).length;
      if (len > 200 && len > bodyLen * 0.35 && (!best || m.contains(best) || len > norm(best.innerText || best.textContent).length * 1.2)) {
        if (!best || !best.contains(m)) return pickThread(m);
      }
    }
    if (!best) return body;
    // Too little of the page: climb while the parent adds real text
    // (sibling paragraphs, a thread's other posts) without turning into
    // link lists.
    let root = best;
    for (let i = 0; i < 4; i++) {
      const parent = root.parentElement;
      if (!parent || parent === body || parent === document.documentElement) break;
      const own = norm(root.innerText || root.textContent).length;
      const theirs = norm(parent.innerText || parent.textContent).length;
      if (theirs > own * 1.6 && linkDensity(parent) < 0.35 && classWeight(parent) > -20) root = parent;
      else break;
    }
    return pickThread(root);
  }
  /** A thread: when the chosen block is one post among several similar
   *  siblings, take them all. */
  function pickThread(root) {
    let el = root;
    for (let up = 0; up < 8 && el && el.parentElement && el !== document.body; up++) {
      const parent = el.parentElement;
      const key = (x) => x.tagName + "|" + (typeof x.className === "string" ? x.className.split(/\s+/).filter((c) => !/\d/.test(c)).sort().join(".") : "");
      const k = key(el);
      const similar = [...parent.children].filter((c) => key(c) === k && norm(c.textContent).length > 60);
      if (similar.length >= 3 && linkDensity(parent) < 0.5) return parent;
      el = parent;
    }
    return root;
  }
  /** Leave out what isn't content (navigation, ads, banners, forms) inside
   *  the chosen root — decided per element when converting. */
  function boilerplate(el, root) {
    if (el === root) return false;
    const tag = el.tagName;
    if (tag === "ASIDE" && (/quote|note|callout|tip|warning/i.test(sig(el)) || el.querySelector("blockquote"))) return false;
    if (tag === "NAV" || tag === "ASIDE" || tag === "FORM" || tag === "BUTTON" || tag === "SELECT" || tag === "INPUT" || tag === "TEXTAREA" || tag === "LABEL") return true;
    if (tag === "FOOTER" && !el.closest("article, blockquote")) return true;
    const role = el.getAttribute("role");
    if (role === "navigation" || role === "complementary" || role === "contentinfo" || role === "search" || role === "dialog" || role === "alertdialog" || role === "toolbar" || role === "menu" || role === "menubar") return true;
    const s = sig(el);
    if (OVERLAY.test(s)) return true;
    if (NEG.test(s)) {
      // Keep a "related"/"share" block only if it's real prose.
      if (linkDensity(el) > 0.3 || norm(el.textContent).length < 200) return true;
    }
    return false;
  }
  /** Fixed / sticky overlays (cookie banners, sign-up walls). */
  function overlay(el) {
    const st = styleOf(el);
    if (!st) return false;
    if (st.position !== "fixed" && st.position !== "sticky") return false;
    const z = parseInt(st.zIndex, 10) || 0;
    const txt = lower(el.textContent);
    return z > 10 || OVERLAY.test(sig(el)) || /cookie|consent|accept all|subscribe/.test(txt);
  }

  // ---- DOM → Markdown --------------------------------------------------------------------
  const codeLang = (pre) => {
    const pick = (el) => {
      if (!el) return "";
      const c = typeof el.className === "string" ? el.className : "";
      const m = c.match(/(?:^|\s)(?:language|lang|highlight-source|highlight)-([\w#+.-]+)/i);
      return m ? m[1].toLowerCase() : el.getAttribute("data-lang") || el.getAttribute("data-language") || "";
    };
    return pick(pre.querySelector("code")) || pick(pre) || pick(pre.parentElement) || pick(pre.parentElement && pre.parentElement.parentElement) || "";
  };
  const fence = (text) => {
    const longest = Math.max(2, ...(text.match(/`+/g) || [""]).map((m) => m.length));
    return "`".repeat(longest + 1);
  };
  const inlineCode = (t) => {
    const ticks = (t.match(/`+/g) || [""]).reduce((a, m) => Math.max(a, m.length), 0);
    const f = "`".repeat(ticks + 1);
    return ticks ? `${f} ${t} ${f}` : `${f}${t}${f}`;
  };
  /** Is this <table> data (→ a Markdown table) rather than layout? */
  function dataTable(t) {
    const role = t.getAttribute("role");
    if (role === "presentation" || role === "none") return false;
    if (t.querySelector("table")) return false;
    const rows = t.rows;
    if (!rows || rows.length < 1) return false;
    if (t.querySelector("th") || t.tHead || t.caption) return rows.length <= 2000;
    let cols = 0;
    for (const r of rows) cols = Math.max(cols, r.cells.length);
    if (cols < 2 || rows.length < 2) return false;
    let long = 0;
    let cells = 0;
    for (const r of rows) {
      for (const c of r.cells) {
        cells++;
        if (norm(c.textContent).length > 220 || c.querySelector("p, div > div, ul, ol, pre")) long++;
      }
    }
    return long / (cells || 1) < 0.2;
  }

  /**
   * Convert `root` to Markdown. opts.plain: links as their text, images as
   * their alt (for searching); opts.whole: keep navigation and the rest.
   */
  function toMarkdown(root, opts) {
    opts = opts || {};
    const out = [];
    const blocks = []; // stack of {prefix} for blockquote / list indentation
    let inline = ""; // the paragraph being built
    let listDepth = 0;
    const flush = () => {
      const t = inline.replace(/[ \t]+\n/g, "\n").replace(/[ \t]{2,}/g, " ").trim();
      inline = "";
      if (t) out.push(prefixed(t));
    };
    const prefixed = (t) => {
      const p = blocks.map((b) => b).join("");
      if (!p) return t;
      return t
        .split("\n")
        .map((l) => p + l)
        .join("\n");
    };
    const pushBlock = (t) => {
      flush();
      if (t !== "") out.push(prefixed(t));
    };
    const text = (s) => {
      // Collapse whitespace like HTML does; keep one space at the edges.
      const t = s.replace(/[\s ]+/g, " ");
      if (!t) return;
      if (t === " " && (inline === "" || inline.endsWith(" ") || inline.endsWith("\n"))) return;
      inline += inline === "" || inline.endsWith("\n") ? t.replace(/^ /, "") : t;
    };
    const inlineOf = (el) => {
      // Render an element's inline content into a string (cells, links).
      const save = inline;
      const saveOut = out.length;
      inline = "";
      walkChildren(el, true);
      const r = (inline + (out.length > saveOut ? " " + out.splice(saveOut).join(" ") : "")).replace(/\s+/g, " ").trim();
      inline = save;
      return r;
    };
    const visibleCheck = !opts.noStyle;
    const walkChildren = (el, inlineOnly) => {
      for (const c of el.childNodes) walk(c, inlineOnly);
      if (el.shadowRoot && el.shadowRoot.mode === "open") for (const c of el.shadowRoot.childNodes) walk(c, inlineOnly);
    };
    const walk = (node, inlineOnly) => {
      if (node.nodeType === 3) {
        text(node.data);
        return;
      }
      if (node.nodeType !== 1) return;
      const el = node;
      const tag = el.tagName;
      if (SKIP_TAGS.has(tag)) {
        if (tag === "SVG" || tag === "CANVAS") {
          const label = el.getAttribute("aria-label") || (el.querySelector && el.querySelector("title") && el.querySelector("title").textContent);
          if (label && !opts.plain) text(` [${norm(label)}] `);
        }
        return;
      }
      if (visibleCheck && !shown(el)) return;
      if (!opts.whole && boilerplate(el, root)) return;
      if (!opts.whole && el !== root && overlay(el)) return;
      // Inline elements.
      switch (tag) {
        case "BR":
          inline += "\n";
          return;
        case "IMG": {
          const alt = norm(el.getAttribute("alt") || el.getAttribute("aria-label") || el.title);
          if (opts.plain) {
            if (alt) text(` ${alt} `);
            return;
          }
          const src = absUrl(el.currentSrc || el.getAttribute("src"));
          // No alt text: decorative, a spacer or a tracking pixel — unless
          // it is a big picture (then its address is worth having).
          if (!alt) {
            const r = el.getBoundingClientRect();
            if (r.width < 100 || r.height < 100) return;
          }
          if (alt || src) text(` ![${alt.replace(/[[\]]/g, "")}](${src}) `);
          return;
        }
        case "A": {
          const href = absUrl(el.getAttribute("href"));
          const label = inlineOf(el) || norm(el.getAttribute("aria-label") || el.title);
          if (!label) return;
          if (opts.plain || !href || href.startsWith("javascript:") || /^#/.test(el.getAttribute("href") || "")) text(label);
          else text(`[${label.startsWith("![") ? label : label.replace(/([[\]])/g, "\\$1")}](${href.replace(/\)/g, "%29").replace(/ /g, "%20")})`);
          return;
        }
        case "CODE":
        case "KBD":
        case "SAMP":
        case "TT":
          if (el.closest("pre")) break;
          text(inlineCode(el.textContent.replace(/\s+/g, " ")));
          return;
        case "STRONG":
        case "B": {
          const t = inlineOf(el);
          if (t) text(opts.plain ? t : `**${t}**`);
          return;
        }
        case "EM":
        case "I":
        case "CITE":
        case "DFN": {
          const t = inlineOf(el);
          if (t) text(opts.plain ? t : `*${t}*`);
          return;
        }
        case "DEL":
        case "S":
        case "STRIKE": {
          const t = inlineOf(el);
          if (t) text(opts.plain ? t : `~~${t}~~`);
          return;
        }
        case "SUP":
          text(`^${inlineOf(el)}`);
          return;
        case "Q":
          text(`“${inlineOf(el)}”`);
          return;
        case "VIDEO":
        case "AUDIO": {
          const src = absUrl(el.currentSrc || el.getAttribute("src") || (el.querySelector("source") && el.querySelector("source").getAttribute("src")));
          text(` [${tag.toLowerCase()}${src ? ": " + src : ""}] `);
          return;
        }
        case "INPUT":
        case "BUTTON":
        case "SELECT":
        case "TEXTAREA": {
          if (!opts.whole) return;
          // A button's caption; a field's value only where it may be shown
          // (never a secret, never in the owner's tab).
          let v = tag === "BUTTON" ? el.textContent : fieldValue(el, opts.owner);
          if (!v && tag === "SELECT" && !opts.owner) v = el.textContent;
          text(` ${norm(v || el.getAttribute("aria-label") || "")} `);
          return;
        }
      }
      if (inlineOnly || !isBlock(el)) {
        walkChildren(el, inlineOnly);
        return;
      }
      // Block elements.
      switch (tag) {
        case "H1":
        case "H2":
        case "H3":
        case "H4":
        case "H5":
        case "H6": {
          const t = inlineOf(el);
          if (t) pushBlock(`${"#".repeat(+tag[1])} ${t}`);
          return;
        }
        case "HR":
          pushBlock("---");
          return;
        case "PRE": {
          let code = el.textContent.replace(/\n$/, "");
          // GitHub's code view keeps the file in a textarea.
          if (!code.trim()) return;
          if (opts.plain) {
            pushBlock(code);
            return;
          }
          const f = fence(code);
          pushBlock(`${f}${codeLang(el)}\n${code}\n${f}`);
          return;
        }
        case "TEXTAREA":
          return;
        case "BLOCKQUOTE": {
          flush();
          blocks.push("> ");
          walkChildren(el);
          flush();
          blocks.pop();
          return;
        }
        case "UL":
        case "OL":
        case "MENU": {
          flush();
          let n = parseInt(el.getAttribute("start"), 10) || 1;
          listDepth++;
          for (const li of el.children) {
            if (li.tagName !== "LI") {
              walk(li);
              continue;
            }
            if (visibleCheck && !shown(li)) continue;
            if (!opts.whole && boilerplate(li, root)) continue;
            const marker = tag === "OL" ? `${n++}. ` : "- ";
            const pad = " ".repeat(marker.length);
            const start = out.length;
            const saveBlocks = blocks.length;
            blocks.push(pad);
            walkChildren(li);
            flush();
            blocks.length = saveBlocks;
            // Put the marker on the item's first line.
            if (out.length > start) {
              const base = blocks.join("");
              out[start] = base + marker + out[start].slice(base.length + pad.length);
              // Items of a list are not separated by blank lines.
              const merged = out.splice(start).join("\n");
              out.push(merged);
            } else {
              out.push(blocks.join("") + marker.trim());
            }
          }
          listDepth--;
          if (listDepth === 0) out.push("");
          return;
        }
        case "DL": {
          flush();
          for (const c of el.children) {
            if (visibleCheck && !shown(c)) continue;
            if (c.tagName === "DT") pushBlock(opts.plain ? inlineOf(c) : `**${inlineOf(c)}**`);
            else if (c.tagName === "DD") pushBlock(`: ${inlineOf(c)}`);
            else walk(c);
          }
          return;
        }
        case "TABLE": {
          if (!dataTable(el)) {
            walkChildren(el);
            flush();
            return;
          }
          const rows = [];
          for (const r of el.rows) {
            if (visibleCheck && !shown(r)) continue;
            const cells = [];
            for (const c of r.cells) {
              const t = inlineOf(c).replace(/\|/g, "\\|");
              cells.push(t);
              for (let k = 1; k < (c.colSpan || 1) && k < 20; k++) cells.push("");
            }
            if (cells.some((c) => c)) rows.push({ cells, head: !!r.closest("thead") || [...r.cells].every((c) => c.tagName === "TH") });
          }
          if (!rows.length) return;
          const cols = Math.max(...rows.map((r) => r.cells.length));
          const line = (cells) => "| " + Array.from({ length: cols }, (_, i) => cells[i] || "").join(" | ") + " |";
          const headIdx = rows.findIndex((r) => r.head);
          const head = headIdx === 0 ? rows.shift() : { cells: Array.from({ length: cols }, () => "") };
          const md = [line(head.cells), "|" + " --- |".repeat(cols), ...rows.map((r) => line(r.cells))];
          if (el.caption) pushBlock(`*${inlineOf(el.caption)}*`);
          pushBlock(md.join("\n"));
          return;
        }
        case "DETAILS": {
          flush();
          const sum = el.querySelector(":scope > summary");
          if (sum) pushBlock(opts.plain ? inlineOf(sum) : `**${inlineOf(sum)}**`);
          for (const c of el.childNodes) if (c !== sum) walk(c);
          flush();
          return;
        }
        case "FIGURE": {
          flush();
          walkChildren(el);
          flush();
          return;
        }
        case "FIGCAPTION": {
          const t = inlineOf(el);
          if (t) pushBlock(opts.plain ? t : `*${t}*`);
          return;
        }
      }
      // Generic block (p, div, section…): its content as paragraph(s).
      flush();
      walkChildren(el);
      flush();
    };
    walk(root);
    flush();
    // GitHub's file view: the code sits in a read-only textarea (a form
    // field: not in the owner's tab).
    if (!opts.plain && !opts.owner && root.querySelector) {
      const ta = root.querySelector("textarea#read-only-cursor-text-area");
      if (ta && ta.value && !out.some((b) => b.startsWith("```"))) out.push("```\n" + ta.value + "\n```");
    }
    return out
      .join("\n\n")
      .replace(/\n{3,}/g, "\n\n")
      .replace(/[ \t]+$/gm, "")
      .trim();
  }

  // ---- tools -----------------------------------------------------------------------------
  function scope(selector) {
    if (!selector) return null;
    let el;
    try {
      el = document.querySelector(selector);
    } catch (e) {
      throw new Fail(`invalid CSS selector: ${e.message}`, "invalid");
    }
    if (!el) throw new Fail(`nothing matches the selector ${JSON.stringify(selector)}`, "not_found");
    return el;
  }

  /** `root`'s HTML without what must not leave: secret fields' values —
   *  and in the owner's tab every field's value, hidden inputs, scripts
   *  and templates (inline state, tokens) and token-like meta tags. */
  function scrubbedHTML(root, owner) {
    const copy = root.cloneNode(true);
    const all = (sel) => (copy.matches && copy.matches(sel) ? [copy] : []).concat([...copy.querySelectorAll(sel)]);
    if (owner) {
      if (copy.matches("script, template, noscript, input, textarea, meta")) return "";
      for (const el of all('script, template, noscript, input[type="hidden" i]')) el.remove();
      for (const el of all("meta")) if (/csrf|token|nonce|session|secret|key/i.test(`${el.getAttribute("name") || ""} ${el.getAttribute("property") || ""}`)) el.remove();
      for (const el of all("input")) if (!buttonLike(el)) el.removeAttribute("value");
      for (const el of all("textarea")) el.textContent = "";
      for (const el of all("option")) el.removeAttribute("selected");
      for (const el of all("[nonce]")) el.removeAttribute("nonce");
    } else {
      for (const el of all("input, textarea")) {
        if (!secretField(el)) continue;
        el.removeAttribute("value");
        if (el.tagName === "TEXTAREA") el.textContent = "";
      }
    }
    return copy.outerHTML || "";
  }

  async function read(a) {
    await settle(a.settle_ms || 0);
    const scoped = scope(a.selector);
    const root = scoped || (a.whole ? document.body : mainRoot());
    const m = metadata(scoped ? null : root);
    const owner = !!a.owner;
    let text;
    if (a.mode === "html") text = scrubbedHTML(root || document.documentElement, owner);
    else if (a.mode === "text") text = (root.innerText || (!owner && root.textContent) || "").replace(/\n{3,}/g, "\n\n").trim();
    else {
      text = toMarkdown(root, { whole: a.whole || !!scoped, owner });
      // Too little left of a page that has more: the whole page instead.
      if (!scoped && !a.whole && text.length < 200) {
        const all = toMarkdown(document.body, { whole: true, owner });
        if (all.length > text.length * 2) text = all;
      }
    }
    return Object.assign(m, { text: cap(text, MAX_TEXT) });
  }

  function links(a) {
    const root = scope(a.selector) || document;
    const f = lower(a.filter || "");
    const here = location.hostname.replace(/^www\./, "");
    const seen = new Set();
    const list = [];
    let total = 0;
    for (const el of root.querySelectorAll("a[href], area[href]")) {
      const url = absUrl(el.getAttribute("href"));
      if (!url || url.startsWith("javascript:")) continue;
      const noHash = url.split("#")[0];
      if (noHash === location.href.split("#")[0] && url.includes("#")) continue; // in-page anchor
      let text = norm(el.innerText || el.textContent);
      if (!text) text = norm(el.getAttribute("aria-label") || el.title || (el.querySelector("img") && el.querySelector("img").alt) || "");
      if (a.same_site) {
        try {
          const h = new URL(url).hostname.replace(/^www\./, "");
          if (!(h === here || h.endsWith("." + here) || here.endsWith("." + h))) continue;
        } catch (_) {
          continue;
        }
      }
      if (f && !lower(text).includes(f) && !lower(url).includes(f)) continue;
      if (seen.has(url)) continue;
      seen.add(url);
      total++;
      if (list.length < (a.limit || 200)) list.push({ text: text.slice(0, 200), url: cap(url, 4096) });
    }
    return { links: list, total };
  }

  function find(a) {
    // (Bounded: a pattern runs over at most MAX_TEXT characters.)
    const md = toMarkdown(document.body, { whole: true, plain: true, owner: !!a.owner }).slice(0, MAX_TEXT);
    let re;
    try {
      re = a.regex
        ? new RegExp(a.query, a.case_sensitive ? "g" : "gi")
        : new RegExp(a.query.replace(/[.*+?^${}()|[\]\\]/g, "\\$&").replace(/\s+/g, "\\s+"), a.case_sensitive ? "g" : "gi");
    } catch (e) {
      throw new Fail(`invalid regular expression: ${e.message}`, "invalid");
    }
    const ctx = a.context == null ? 120 : a.context;
    const headings = [];
    const hre = /^#{1,6} (.+)$/gm;
    let h;
    while ((h = hre.exec(md))) headings.push([h.index, h[1]]);
    const matches = [];
    let total = 0;
    let m;
    while ((m = re.exec(md))) {
      if (m[0] === "") {
        re.lastIndex++;
        continue;
      }
      total++;
      if (matches.length < (a.limit || 20)) {
        const s = Math.max(0, m.index - ctx);
        const e = Math.min(md.length, m.index + m[0].length + ctx);
        let heading = "";
        for (const [i, t] of headings) {
          if (i <= m.index) heading = t;
          else break;
        }
        matches.push({ text: md.slice(s, e).replace(/\s+/g, " ").trim(), heading, index: m.index });
      }
      if (total > 10000) break;
    }
    return { matches, total };
  }

  // ---- search results -------------------------------------------------------------------------
  function unwrap(url) {
    try {
      const u = new URL(url);
      const host = u.hostname;
      if (/(^|\.)google\./.test(host) && u.pathname === "/url") return u.searchParams.get("q") || u.searchParams.get("url") || url;
      if (/duckduckgo\.com$/.test(host) && u.pathname.startsWith("/l/")) return u.searchParams.get("uddg") || url;
      if (/bing\.com$/.test(host) && u.pathname.startsWith("/ck/")) {
        const v = u.searchParams.get("u");
        if (v && v.startsWith("a1")) {
          const b = v.slice(2).replace(/-/g, "+").replace(/_/g, "/");
          return atob(b + "===".slice((b.length + 3) % 4));
        }
      }
      if (/search\.yahoo\.com$/.test(host)) {
        const m = u.pathname.match(/\/RU=([^/]+)\//);
        if (m) return decodeURIComponent(m[1]);
      }
    } catch (_) {}
    return url;
  }
  const SERP = {
    duckduckgo: { item: 'article[data-testid="result"], .result:not(.result--ad), li[data-layout="organic"]', title: 'a[data-testid="result-title-a"], h2 a, .result__a', snippet: '[data-result="snippet"], .result__snippet, [data-testid="result-snippet"]' },
    google: { item: "div.g, div.MjjYud, div[data-hveid][data-ved]", title: "a h3", snippet: ".VwiC3b, [data-sncf], div[style*='-webkit-line-clamp']" },
    bing: { item: "#b_results > li.b_algo", title: "h2 a", snippet: ".b_caption p, .b_lineclamp2, .b_lineclamp3, .b_algoSlug" },
    brave: { item: '#results .snippet[data-type="web"], #results .snippet', title: "a .title, .snippet-title, a h2", snippet: ".snippet-description, .generic-snippet .content, .snippet-content" },
    ecosia: { item: '[data-test-id="mainline-result-web"], .result, article.result', title: "a.result-title, h2 a, a[data-test-id='result-link']", snippet: ".result-snippet, p.web-result-description, [data-test-id='result-description']" },
    startpage: { item: ".w-gl__result, .result", title: "a.w-gl__result-title, a.result-title, h2 a, h3 a", snippet: ".w-gl__description, p.description" },
    yahoo: { item: "#web .algo, .dd.algo", title: "h3 a, a h3", snippet: ".compText p, .compText" },
  };
  const AD = /(\/aclk\?|ad_domain=|\/y\.js\?ad|\bad_provider=|bing\.com\/aclk)/;
  function serpOnce(engine, limit) {
    const results = [];
    const seen = new Set();
    const add = (title, url, snippet) => {
      url = unwrap(absUrl(url));
      title = norm(title);
      if (!url || !title || AD.test(url) || seen.has(url)) return;
      try {
        const h = new URL(url).hostname;
        if (h === location.hostname && !/startpage|duckduckgo|yahoo/.test(engine || "")) return;
      } catch (_) {
        return;
      }
      seen.add(url);
      if (results.length < limit) results.push({ title: title.slice(0, 300), url: cap(url, 4096), snippet: norm(snippet).slice(0, 500) });
    };
    const spec = SERP[engine];
    if (spec) {
      for (const item of document.querySelectorAll(spec.item)) {
        if (item.closest('[data-text-ad], .ads-ad, .b_ad, [data-testid="ad"], .result--ad, #tads, #bottomads')) continue;
        const t = item.querySelector(spec.title);
        const a = t && (t.tagName === "A" ? t : t.closest("a") || t.querySelector("a"));
        if (!a) continue;
        const s = item.querySelector(spec.snippet);
        add(t.textContent, a.getAttribute("href"), s ? s.textContent : "");
      }
    }
    if (!results.length) {
      // Any engine: result headings that are links to other sites.
      const root = document.querySelector("#search, #results, #links, main, [role=main]") || document.body;
      for (const hEl of root.querySelectorAll("h2, h3")) {
        const a = hEl.closest("a[href]") || hEl.querySelector("a[href]");
        if (!a) continue;
        const block = hEl.closest("li, article, div") || hEl.parentElement;
        let snippet = "";
        if (block) {
          const p = block.querySelector("p") || block;
          snippet = norm(p.textContent).replace(norm(hEl.textContent), "");
        }
        add(hEl.textContent, a.getAttribute("href"), snippet);
      }
    }
    return results;
  }
  async function serp(a) {
    const until = Date.now() + (a.timeout_ms || 5000);
    let r = [];
    for (;;) {
      r = serpOnce(a.engine, a.limit || 10);
      if (r.length || Date.now() >= until) break;
      await sleep(250);
    }
    return { engine: a.engine, results: r };
  }

  // ---- roles, names, refs -------------------------------------------------------------------
  const INPUT_ROLES = {
    button: "button", submit: "button", reset: "button", image: "button", checkbox: "checkbox", radio: "radio",
    range: "slider", number: "spinbutton", search: "searchbox", email: "textbox", tel: "textbox", text: "textbox",
    url: "textbox", password: "textbox", date: "textbox", "datetime-local": "textbox", month: "textbox",
    time: "textbox", week: "textbox", color: "button", file: "button",
  };
  function roleOf(el) {
    const explicit = (el.getAttribute("role") || "").split(/\s+/)[0];
    if (explicit && explicit !== "presentation" && explicit !== "none" && explicit !== "generic") return explicit;
    const tag = el.tagName;
    switch (tag) {
      case "A":
        return el.hasAttribute("href") ? "link" : "";
      case "AREA":
        return el.hasAttribute("href") ? "link" : "";
      case "BUTTON":
        return "button";
      case "INPUT": {
        const t = lower(el.type || "text");
        if (t === "hidden") return "";
        if ((t === "text" || t === "search" || t === "email" || t === "url" || t === "tel") && el.getAttribute("list")) return "combobox";
        return INPUT_ROLES[t] || "textbox";
      }
      case "TEXTAREA":
        return "textbox";
      case "SELECT":
        return el.multiple || el.size > 1 ? "listbox" : "combobox";
      case "OPTION":
        return "option";
      case "SUMMARY":
        return "button";
      case "H1": case "H2": case "H3": case "H4": case "H5": case "H6":
        return "heading";
      case "NAV":
        return "navigation";
      case "MAIN":
        return "main";
      case "ASIDE":
        return "complementary";
      case "HEADER":
        return el.closest("article, aside, main, nav, section") ? "" : "banner";
      case "FOOTER":
        return el.closest("article, aside, main, nav, section") ? "" : "contentinfo";
      case "FORM":
        return "form";
      case "SECTION":
        return el.hasAttribute("aria-label") || el.hasAttribute("aria-labelledby") ? "region" : "";
      case "DIALOG":
        return "dialog";
      case "IMG":
        return el.getAttribute("alt") === "" ? "" : "img";
      case "IFRAME":
        return "iframe";
    }
    if (el.isContentEditable && (!el.parentElement || !el.parentElement.isContentEditable)) return "textbox";
    return "";
  }
  const INTERACTIVE = new Set([
    "link", "button", "checkbox", "radio", "switch", "textbox", "searchbox", "combobox", "listbox", "option",
    "slider", "spinbutton", "tab", "menuitem", "menuitemcheckbox", "menuitemradio", "treeitem", "gridcell",
  ]);
  const LANDMARK = new Set(["banner", "navigation", "main", "complementary", "contentinfo", "search", "form", "region", "dialog", "alertdialog", "heading", "tablist", "menu", "menubar", "toolbar", "iframe"]);
  function labelText(el) {
    if (el.labels && el.labels.length) return norm([...el.labels].map((l) => l.innerText || l.textContent).join(" "));
    const wrap = el.closest && el.closest("label");
    if (wrap) return norm(wrap.innerText || wrap.textContent);
    return "";
  }
  /** A simplified accessible name. */
  function nameOf(el) {
    const by = el.getAttribute("aria-labelledby");
    if (by) {
      const t = norm(by.split(/\s+/).map((id) => {
        const r = document.getElementById(id);
        return r ? r.innerText || r.textContent : "";
      }).join(" "));
      if (t) return t;
    }
    const al = norm(el.getAttribute("aria-label"));
    if (al) return al;
    const tag = el.tagName;
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") {
      const l = labelText(el);
      if (l) return l;
      if (tag === "INPUT" && /^(button|submit|reset)$/i.test(el.type)) return norm(el.value) || (el.type === "submit" ? "Submit" : "");
      if (tag === "INPUT" && el.type === "image") return norm(el.alt);
      return norm(el.getAttribute("placeholder") || el.title || el.getAttribute("name") || "");
    }
    if (tag === "IMG") return norm(el.alt || el.title);
    let t = norm(el.innerText || el.textContent);
    if (!t) {
      const img = el.querySelector && el.querySelector("img[alt], svg[aria-label], [aria-label]");
      if (img) t = norm(img.getAttribute("alt") || img.getAttribute("aria-label"));
    }
    return (t || norm(el.title)).slice(0, 120);
  }
  function cursorPointer(el) {
    const st = styleOf(el);
    if (!st || st.cursor !== "pointer") return false;
    const p = el.parentElement;
    const ps = p && styleOf(p);
    return !(ps && ps.cursor === "pointer");
  }
  function interactive(el, role) {
    if (INTERACTIVE.has(role)) return !el.disabled || true;
    if (el.hasAttribute("onclick")) return true;
    const ti = el.getAttribute("tabindex");
    if (ti !== null && +ti >= 0 && el.tagName !== "BODY") return true;
    if ((el.tagName === "DIV" || el.tagName === "SPAN" || el.tagName === "LI" || el.tagName === "SVG") && cursorPointer(el)) return true;
    return false;
  }
  // Refs: one per element for the document's lifetime (the isolated
  // world's own memory — the page never sees them).
  const refs = new Map(); // "e12" → WeakRef(el)
  const refOf = new WeakMap(); // el → "e12"
  let nextRef = 1;
  function ref(el) {
    let r = refOf.get(el);
    if (!r) {
      r = "e" + nextRef++;
      refOf.set(el, r);
      refs.set(r, new WeakRef(el));
    }
    return r;
  }
  function states(el, role, owner) {
    const s = [];
    const tag = el.tagName;
    // Values: never a secret field's (only whether it is filled), none at
    // all in the owner's tab.
    if (!owner && (role === "textbox" || role === "searchbox" || role === "combobox" || role === "spinbutton" || role === "slider")) {
      if (tag === "INPUT" || tag === "TEXTAREA") {
        const v = secretField(el) ? (el.value ? "••••" : "") : el.value;
        s.push(`value=${JSON.stringify((v || "").slice(0, 80))}`);
      } else if (tag === "SELECT") {
        s.push(`value=${JSON.stringify(norm(fieldValue(el, owner)).slice(0, 80))}`);
      } else if (el.isContentEditable) {
        s.push(`value=${JSON.stringify(norm(el.innerText).slice(0, 80))}`);
      }
    }
    if (!owner && tag === "SELECT" && role === "listbox") s.push(`selected=${JSON.stringify(norm(fieldValue(el, owner)).slice(0, 80))}`);
    const ac = el.getAttribute("aria-checked");
    if (el.checked === true || ac === "true") s.push("checked");
    else if (ac === "mixed" || el.indeterminate) s.push("mixed");
    if (el.disabled || el.getAttribute("aria-disabled") === "true") s.push("disabled");
    const ex = el.getAttribute("aria-expanded");
    if (ex === "true") s.push("expanded");
    else if (ex === "false") s.push("collapsed");
    if (el.getAttribute("aria-pressed") === "true") s.push("pressed");
    if (el.getAttribute("aria-selected") === "true" || (tag === "OPTION" && el.selected)) s.push("selected");
    if (el.required || el.getAttribute("aria-required") === "true") s.push("required");
    if (el.readOnly) s.push("readonly");
    if (el === document.activeElement) s.push("focused");
    if (el.getAttribute("aria-invalid") === "true") s.push("invalid");
    return s;
  }
  const inViewport = (el) => {
    const r = el.getBoundingClientRect();
    return r.bottom > 0 && r.right > 0 && r.top < innerHeight && r.left < innerWidth && r.width > 0 && r.height > 0;
  };

  async function snapshot(a) {
    await settle(2500, true);
    const root = scope(a.selector) || document.body || document.documentElement;
    const max = a.max_items || 400;
    const lines = [];
    let count = 0;
    let withRefs = 0;
    let truncated = false;
    const origin = location.origin;
    const visit = (el, depth) => {
      if (truncated) return;
      if (el.nodeType !== 1) return;
      if (SKIP_TAGS.has(el.tagName) && el.tagName !== "IFRAME") return;
      if (!shown(el)) return;
      const role = roleOf(el);
      const act = interactive(el, role);
      const landmark = !a.interactive && LANDMARK.has(role);
      let include = act || landmark;
      if (include && act && !hasBox(el) && el.tagName !== "OPTION") include = false;
      if (include && a.in_viewport && !inViewport(el)) include = role === "heading" ? false : landmark && !act;
      let childDepth = depth;
      if (include) {
        if (count >= max) {
          truncated = true;
          return;
        }
        count++;
        const name = nameOf(el);
        let line = `${"  ".repeat(depth)}- ${role || (act ? "clickable" : "group")}`;
        if (name) line += ` ${JSON.stringify(name.slice(0, 100))}`;
        if (role === "heading") line += ` (h${(el.tagName.match(/H(\d)/) || [0, el.getAttribute("aria-level") || 2])[1]})`;
        if (act) {
          line += ` [${ref(el)}]`;
          withRefs++;
        }
        const st = states(el, role, !!a.owner);
        if (st.length) line += " " + st.join(" ");
        if (role === "link") {
          const href = el.getAttribute("href") || "";
          const abs = absUrl(href);
          if (abs) line += ` → ${cap(abs.startsWith(origin) ? abs.slice(origin.length) || "/" : abs, 300)}`;
        }
        lines.push(line);
        childDepth = depth + 1;
        // A select's options and a link's/button's insides add nothing.
        if (el.tagName === "SELECT" || role === "link" || role === "button" || role === "checkbox" || role === "radio" || role === "heading" || role === "textbox") return;
      }
      for (const c of el.children) visit(c, childDepth);
      if (el.shadowRoot && el.shadowRoot.mode === "open") for (const c of el.shadowRoot.children) visit(c, childDepth);
    };
    visit(root, 0);
    const head = `${document.title ? JSON.stringify(cap(norm(document.title), 300)) : "(untitled)"} — ${cap(location.href, 2048)}\nviewport ${innerWidth}×${innerHeight}, scrolled to ${Math.round(scrollY)} of ${Math.round(document.documentElement.scrollHeight)}`;
    return { text: cap(head + "\n" + (lines.length ? lines.join("\n") : "(no interactive elements found)"), MAX_TEXT), count, refs: withRefs, truncated };
  }

  // ---- locating an element for an action -------------------------------------------------------
  /** An element as the page describes it (role, name: page text — for
   *  results and error details, which Foxlite fences). */
  const describeEl = (el) => {
    const role = cap(roleOf(el) || el.tagName.toLowerCase(), 40);
    const name = nameOf(el);
    return `${role}${name ? " " + JSON.stringify(name.slice(0, 80)) : ""}${refOf.get(el) ? " [" + refOf.get(el) + "]" : ""}`;
  };
  /** An element in Foxlite's own words (for error messages): its ref,
   *  nothing the page wrote. */
  const plainEl = (el) => (refOf.get(el) ? `the element [${refOf.get(el)}]` : "the element");
  /** Fail about `el` with its description kept apart (`detail`). */
  const failAt = (el, what, code, more) => new Fail(`${plainEl(el)} ${what}`, code, `element: ${describeEl(el)}${more ? "\n" + more : ""}`);
  function locate(loc) {
    loc = loc || {};
    if (loc.ref) {
      const w = refs.get(loc.ref);
      const el = w && w.deref();
      if (!el || !el.isConnected) throw new Fail(`ref ${loc.ref} is not on this page any more (the page changed or navigated) — take a new snapshot`, "not_found");
      return { el };
    }
    if (loc.selector) {
      let el;
      try {
        el = document.querySelector(loc.selector);
      } catch (e) {
        throw new Fail(`invalid CSS selector: ${e.message}`, "invalid");
      }
      if (!el) throw new Fail(`nothing matches the selector ${JSON.stringify(loc.selector)}`, "not_found");
      return { el };
    }
    if (loc.label) {
      const want = lower(norm(loc.label));
      const exact = [];
      const partial = [];
      const walk = (root) => {
        for (const el of root.querySelectorAll("*")) {
          const role = roleOf(el);
          if (!interactive(el, role) && el.tagName !== "LABEL") continue;
          if (!shown(el) || !hasBox(el)) continue;
          const n = lower(nameOf(el));
          if (!n) continue;
          const target = el.tagName === "LABEL" && el.control ? el.control : el;
          if (n === want) exact.push(target);
          else if (n.includes(want)) partial.push(target);
          if (el.shadowRoot && el.shadowRoot.mode === "open") walk(el.shadowRoot);
        }
      };
      walk(document);
      const list = exact.length ? exact : partial;
      if (!list.length) throw new Fail(`no element labelled ${JSON.stringify(loc.label)} (take a snapshot to see what is there)`, "not_found");
      const uniq = [...new Set(list)];
      return { el: uniq[0], note: uniq.length > 1 ? `${uniq.length} elements match; used the first` : "" };
    }
    throw new Fail("give ref, selector or label", "invalid");
  }
  const center = (el) => {
    const r = el.getBoundingClientRect();
    return { x: r.left + r.width / 2, y: r.top + r.height / 2, r };
  };
  function intoView(el) {
    try {
      el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    } catch (_) {
      el.scrollIntoView();
    }
  }
  function mouse(el, type, x, y, extra) {
    const o = Object.assign({ bubbles: true, cancelable: true, composed: true, clientX: x, clientY: y, view: window, button: 0, buttons: 0, detail: 1 }, extra || {});
    const E = type.startsWith("pointer") && typeof PointerEvent === "function" ? PointerEvent : MouseEvent;
    if (E === PointerEvent) Object.assign(o, { pointerId: 1, pointerType: "mouse", isPrimary: true });
    return el.dispatchEvent(new E(type, o));
  }
  const later = (f) => setTimeout(() => {
    try {
      f();
    } catch (_) {}
  }, 0);
  const editable = (el) =>
    (el.tagName === "INPUT" && !/^(button|submit|reset|checkbox|radio|file|image|range|color|hidden)$/i.test(el.type)) || el.tagName === "TEXTAREA" || el.isContentEditable;
  const valueSetter = (el) => {
    let p = Object.getPrototypeOf(el);
    while (p) {
      const d = Object.getOwnPropertyDescriptor(p, "value");
      if (d && d.set) return d.set;
      p = Object.getPrototypeOf(p);
    }
    return null;
  };
  function setValue(el, v, inputType, data) {
    const set = valueSetter(el);
    if (set) set.call(el, v);
    else el.value = v;
    el.dispatchEvent(new InputEvent("input", { bubbles: true, composed: true, inputType: inputType || "insertText", data: data == null ? v : data }));
  }
  function typeInto(el, text, append) {
    el.focus({ preventScroll: true });
    if (el.isContentEditable) {
      const sel = getSelection();
      const range = document.createRange();
      range.selectNodeContents(el);
      if (append) range.collapse(false);
      sel.removeAllRanges();
      sel.addRange(range);
      if (!document.execCommand("insertText", false, text)) {
        if (!append) el.textContent = "";
        el.append(text);
        el.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "insertText", data: text }));
      }
      return;
    }
    const before = el.value;
    if (!append) {
      try {
        el.select();
      } catch (_) {}
    } else {
      try {
        el.setSelectionRange(el.value.length, el.value.length);
      } catch (_) {}
    }
    const want = append ? before + text : text;
    let ok = false;
    try {
      ok = document.execCommand("insertText", false, text) && el.value === want;
    } catch (_) {}
    if (!ok) setValue(el, want, "insertText", text);
    el.dispatchEvent(new Event("change", { bubbles: true }));
  }
  const KEYCODES = { Enter: 13, Tab: 9, Escape: 27, Backspace: 8, Delete: 46, Space: 32, ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40, Home: 36, End: 35, PageUp: 33, PageDown: 34 };
  function tabbables() {
    return [...document.querySelectorAll('a[href], button, input, select, textarea, [tabindex], [contenteditable="true"], summary')].filter(
      (el) => !el.disabled && el.tabIndex >= 0 && shown(el) && hasBox(el) && !(el.tagName === "INPUT" && el.type === "hidden")
    );
  }
  function press(el, combo) {
    const parts = combo.split("+");
    const key0 = parts.pop();
    const mods = new Set(parts);
    const key = key0 === "Space" ? " " : key0;
    const code = key.length === 1 ? (/[a-z]/i.test(key) ? "Key" + key.toUpperCase() : /\d/.test(key) ? "Digit" + key : "") : key0;
    const init = {
      key, code, bubbles: true, cancelable: true, composed: true,
      keyCode: KEYCODES[key0] || (key.length === 1 ? key.toUpperCase().charCodeAt(0) : 0),
      shiftKey: mods.has("Shift"), ctrlKey: mods.has("Control"), altKey: mods.has("Alt"), metaKey: mods.has("Meta"),
    };
    init.which = init.keyCode;
    const target = el || document.activeElement || document.body;
    const go = target.dispatchEvent(new KeyboardEvent("keydown", init));
    if (go && (key.length === 1 || key0 === "Enter") && !init.ctrlKey && !init.metaKey) target.dispatchEvent(new KeyboardEvent("keypress", Object.assign({}, init, { charCode: key.charCodeAt(0) })));
    if (go) {
      // What the key would have done (synthetic keys do nothing by themselves).
      const tag = target.tagName;
      const select = (init.metaKey || init.ctrlKey) && lower(key) === "a";
      if (select && editable(target)) {
        if (target.select) target.select();
        else document.execCommand("selectAll");
      } else if (key0 === "Enter") {
        if (tag === "TEXTAREA" || target.isContentEditable) document.execCommand("insertText", false, "\n");
        else if (tag === "INPUT" && target.form) {
          if (typeof target.form.requestSubmit === "function") target.form.requestSubmit();
          else target.form.submit();
        } else if (tag === "A" || tag === "BUTTON" || roleOf(target) === "button" || roleOf(target) === "link") target.click();
      } else if (key0 === "Tab") {
        const list = tabbables();
        const i = list.indexOf(target);
        const next = list[(i + (init.shiftKey ? -1 : 1) + list.length) % list.length];
        if (next) next.focus();
      } else if (key0 === "Space" && (tag === "BUTTON" || (tag === "INPUT" && /^(checkbox|radio|button|submit)$/i.test(target.type)) || roleOf(target) === "button")) {
        target.click();
      } else if ((key0 === "Backspace" || key0 === "Delete") && editable(target)) {
        if (!document.execCommand(key0 === "Backspace" ? "delete" : "forwardDelete") && "value" in target) setValue(target, target.value.slice(0, -1), "deleteContentBackward", null);
      } else if ((key0 === "ArrowDown" || key0 === "ArrowUp") && tag === "SELECT") {
        const i = Math.max(0, Math.min(target.options.length - 1, target.selectedIndex + (key0 === "ArrowDown" ? 1 : -1)));
        if (i !== target.selectedIndex) {
          target.selectedIndex = i;
          target.dispatchEvent(new Event("input", { bubbles: true }));
          target.dispatchEvent(new Event("change", { bubbles: true }));
        }
      } else if (key.length === 1 && !init.ctrlKey && !init.metaKey && editable(target)) {
        if (!document.execCommand("insertText", false, key) && "value" in target) setValue(target, target.value + key, "insertText", key);
      }
    }
    target.dispatchEvent(new KeyboardEvent("keyup", init));
  }

  function act(a) {
    const opts = a.opts || {};
    const action = a.action;
    if (action === "scroll" && !(a.locator && (a.locator.ref || a.locator.selector || a.locator.label))) {
      const se = document.scrollingElement || document.documentElement;
      if (opts.to === "top") scrollTo(0, 0);
      else if (opts.to === "bottom") scrollTo(0, se.scrollHeight);
      if (opts.by) scrollBy(0, opts.by);
      return { ok: true, scroll: { x: Math.round(scrollX), y: Math.round(scrollY), height: se.scrollHeight, viewport: innerHeight } };
    }
    if (action === "press" && !(a.locator && (a.locator.ref || a.locator.selector || a.locator.label))) {
      const t = document.activeElement || document.body;
      later(() => press(t, opts.key));
      return { ok: true, target: describeEl(t) };
    }
    if (action === "type" && !(a.locator && (a.locator.ref || a.locator.selector || a.locator.label))) {
      const t = document.activeElement;
      if (!t || !editable(t)) throw new Fail("nothing editable has focus — give ref, selector or label", "invalid");
      later(() => {
        typeInto(t, opts.text, opts.append);
        if (opts.submit) press(t, "Enter");
      });
      return { ok: true, target: describeEl(t) };
    }
    const found = locate(a.locator);
    const el = found.el;
    intoView(el);
    const target = describeEl(el);
    const note = found.note || undefined;
    const { x, y, r } = center(el);
    if (action === "scroll") {
      const se = document.scrollingElement || document.documentElement;
      return { ok: true, target, scroll: { x: Math.round(scrollX), y: Math.round(scrollY), height: se.scrollHeight, viewport: innerHeight } };
    }
    if (!shown(el) || r.width === 0 || r.height === 0) throw failAt(el, "is not visible", "page");
    if (action === "click") {
      if (!opts.force) {
        const hit = document.elementFromPoint(Math.min(Math.max(x, 0), innerWidth - 1), Math.min(Math.max(y, 0), innerHeight - 1));
        const ok = hit && (hit === el || el.contains(hit) || (hit.tagName === "LABEL" && hit.control === el) || (hit.closest && hit.closest("label") && hit.closest("label").control === el));
        if (!ok && hit) throw failAt(el, "is covered by another element — close it first, or pass force", "page", `covered by: ${describeEl(hit)}`);
      }
      if (el.disabled) throw failAt(el, "is disabled", "page");
      const button = { left: 0, middle: 1, right: 2 }[opts.button || "left"];
      const buttons = { left: 1, middle: 4, right: 2 }[opts.button || "left"];
      later(() => {
        const seq = (detail) => {
          mouse(el, "pointerover", x, y);
          mouse(el, "mouseover", x, y);
          mouse(el, "pointermove", x, y);
          mouse(el, "mousemove", x, y);
          const down = mouse(el, "pointerdown", x, y, { button, buttons, detail });
          if (down) mouse(el, "mousedown", x, y, { button, buttons, detail });
          if (typeof el.focus === "function") el.focus({ preventScroll: true });
          mouse(el, "pointerup", x, y, { button, detail });
          mouse(el, "mouseup", x, y, { button, detail });
          if (button === 2) mouse(el, "contextmenu", x, y, { button, detail });
          else if (button === 1) mouse(el, "auxclick", x, y, { button, detail });
          else mouse(el, "click", x, y, { button, detail });
        };
        seq(1);
        if (opts.double) {
          seq(2);
          mouse(el, "dblclick", x, y, { detail: 2 });
        }
      });
      return { ok: true, target, note };
    }
    if (action === "hover") {
      mouse(el, "pointerover", x, y);
      mouse(el, "pointerenter", x, y, { bubbles: false });
      mouse(el, "mouseover", x, y);
      mouse(el, "mouseenter", x, y, { bubbles: false });
      mouse(el, "pointermove", x, y);
      mouse(el, "mousemove", x, y);
      return { ok: true, target, note };
    }
    if (action === "type") {
      if (!editable(el)) throw failAt(el, "is not a text field", "invalid");
      if (el.disabled || el.readOnly) throw failAt(el, "is disabled or read-only", "page");
      later(() => {
        typeInto(el, opts.text, opts.append);
        if (opts.submit) press(el, "Enter");
      });
      return { ok: true, target, note };
    }
    if (action === "press") {
      later(() => {
        if (typeof el.focus === "function") el.focus({ preventScroll: true });
        press(el, opts.key);
      });
      return { ok: true, target, note };
    }
    if (action === "select") {
      if (el.tagName !== "SELECT") throw failAt(el, "is not a <select>", "invalid");
      const want = opts.values || [];
      const chosen = [];
      const options = [...el.options];
      const pick = (v) =>
        options.find((o) => o.value === v) || options.find((o) => norm(o.text) === norm(v)) || options.find((o) => lower(norm(o.text)) === lower(norm(v)));
      const picks = want.map(pick);
      const missing = want.filter((_, i) => !picks[i]);
      if (missing.length) {
        // The options are the page's words: in the detail, bounded.
        const list = options.slice(0, 30).map((o) => JSON.stringify(cap(norm(o.text), 60))).join(", ");
        throw new Fail(`no option ${JSON.stringify(cap(missing[0], 200))} (the options are listed below)`, "not_found", cap(`options: ${list}${options.length > 30 ? `, … (${options.length} in all)` : ""}`, 1000));
      }
      if (!el.multiple && picks.length > 1) throw new Fail("this select takes one value", "invalid");
      for (const o of options) o.selected = picks.includes(o);
      for (const o of picks) chosen.push(cap(norm(o.text), 200));
      later(() => {
        el.dispatchEvent(new Event("input", { bubbles: true }));
        el.dispatchEvent(new Event("change", { bubbles: true }));
      });
      return { ok: true, target, selected: chosen, note };
    }
    if (action === "check") {
      const want = opts.checked !== false;
      const isNative = el.tagName === "INPUT" && /^(checkbox|radio)$/i.test(el.type);
      const ariaRole = roleOf(el);
      if (!isNative && !["checkbox", "radio", "switch", "menuitemcheckbox", "menuitemradio"].includes(ariaRole)) {
        throw failAt(el, "is not a checkbox, radio button or switch", "invalid");
      }
      const now = isNative ? el.checked : el.getAttribute("aria-checked") === "true";
      if (now === want) return { ok: true, target, checked: now, note: "already in that state" };
      if (!want && isNative && el.type === "radio") throw new Fail("a radio button can't be unchecked — choose another one", "invalid");
      later(() => {
        mouse(el, "pointerdown", x, y, { buttons: 1 });
        mouse(el, "mousedown", x, y, { buttons: 1 });
        mouse(el, "pointerup", x, y);
        mouse(el, "mouseup", x, y);
        el.click();
      });
      return { ok: true, target, checked: want, note };
    }
    throw new Fail(`unknown action ${action}`, "invalid");
  }

  function rect(a) {
    const { el } = locate(a.locator);
    if (a.scroll) intoView(el);
    const r = el.getBoundingClientRect();
    const x = Math.max(0, r.left);
    const y = Math.max(0, r.top);
    const w = Math.min(innerWidth, r.right) - x;
    const h = Math.min(innerHeight, r.bottom) - y;
    return { x, y, width: Math.max(0, w), height: Math.max(0, h), full_height: r.height, target: describeEl(el) };
  }

  /** What a picture of the owner's tab must not show: the boxes of filled
   *  fields and of frames (whose fields nothing here can see), in shadow
   *  trees too. `all`: they could all be found and measured — closed shadow
   *  trees are open to this world (or, on Windows, their fields were handed
   *  to it just now: win/agent.rs), and the page isn't pinched larger. */
  function fields() {
    const shadowed = globalThis.__foxliteShadowed;
    delete globalThis.__foxliteShadowed;
    const boxes = [];
    const covered = (el) => {
      const tag = el.localName;
      if (/^(iframe|frame|object|embed)$/.test(tag)) return true;
      if (tag === "select") return el.selectedIndex >= 0;
      if (tag === "input" && /^(button|submit|reset|image|hidden|checkbox|radio)$/.test(el.type)) return false;
      return (tag === "input" || tag === "textarea") && (!!el.value || el.validity.badInput);
    };
    const cover = (el) => {
      if (!covered(el) || (styleOf(el) || {}).visibility === "hidden") return;
      const r = el.getBoundingClientRect();
      if (r.width && r.height) boxes.push([r.x, r.y, r.width, r.height]);
    };
    const walk = (root) => {
      for (const el of root.querySelectorAll("*")) {
        cover(el);
        if (el.shadowRoot) walk(el.shadowRoot);
      }
    };
    walk(document);
    for (const el of shadowed || []) cover(el);
    const closed = document.createElement("div");
    closed.attachShadow({ mode: "closed" });
    return { width: innerWidth, height: innerHeight, all: (!!closed.shadowRoot || !!shadowed) && visualViewport.scale === 1, boxes };
  }

  async function wait(a) {
    const until = Date.now() + (a.timeout_ms || 10000);
    const start = Date.now();
    let last = Date.now();
    const mo = new MutationObserver(() => (last = Date.now()));
    mo.observe(document.documentElement, { childList: true, subtree: true, characterData: true, attributes: true });
    try {
      for (;;) {
        let ok = true;
        if (a.text) {
          const has = lower((document.body && (document.body.innerText || (!a.owner && document.body.textContent))) || "").includes(lower(a.text));
          ok = ok && (a.gone ? !has : has);
        }
        if (a.selector) {
          let el;
          try {
            el = document.querySelector(a.selector);
          } catch (e) {
            throw new Fail(`invalid CSS selector: ${e.message}`, "invalid");
          }
          const vis = !!el && shown(el) && hasBox(el);
          ok = ok && (a.gone ? !vis : vis);
        }
        if (a.idle) ok = ok && Date.now() - last >= 500;
        if (ok) return { ok: true, waited_ms: Date.now() - start };
        if (Date.now() >= until) {
          const what = [a.text && `text ${JSON.stringify(a.text)}`, a.selector && `selector ${JSON.stringify(a.selector)}`, a.idle && "the page to settle"].filter(Boolean).join(" and ");
          throw new Fail(`timed out waiting for ${what}${a.gone ? " to go away" : ""}`, "timeout");
        }
        await sleep(100);
      }
    } finally {
      mo.disconnect();
    }
  }

  function info() {
    const se = document.scrollingElement || document.documentElement;
    return {
      url: cap(location.href, 4096),
      title: cap(document.title, 500),
      readyState: document.readyState,
      innerWidth,
      innerHeight,
      dpr: devicePixelRatio,
      scrollX: Math.round(scrollX),
      scrollY: Math.round(scrollY),
      docWidth: se.scrollWidth,
      docHeight: se.scrollHeight,
      visibility: document.visibilityState,
    };
  }

  const COMMANDS = { read, links, find, serp, snapshot, act, rect, fields, wait, info };

  globalThis.__foxliteAgent = {
    // Exposed for the tests.
    toMarkdown,
    mainRoot,
    async run(cmd, args) {
      const f = COMMANDS[cmd];
      try {
        if (!f) throw new Fail(`unknown helper ${cmd}`, "invalid");
        const r = await f(args || {});
        return JSON.stringify(r);
      } catch (e) {
        // Our own failures say what happened in our words (+ the page's
        // part in `detail`); anything else is reported as a failure with
        // its text as detail.
        if (e instanceof Fail) return JSON.stringify({ error: cap(e.message, 500), code: e.code, detail: cap(e.detail, 1000) });
        return JSON.stringify({ error: `the ${cap(cmd, 20)} helper failed`, code: "page", detail: cap(String((e && e.message) || e), 1000) });
      }
    },
  };
})();
