// What does this page say? Asked in Foxlite's own corner of the page
// (`page_world`) once it has loaded, and answered after the page has been in
// front for a while: one that was only passed through wasn't read.
//
// Only the text that is shown: no menus and side columns, nothing that was
// typed, and nothing at all from a page that asks for a password, a card
// number or a code — or from one that is only a list of links.

/* exported foxliteWhatItSays */
async function foxliteWhatItSays(seconds, known) {
  const MAX = 60000; // characters
  const LEAST = 200;
  const at = () => location.href.replace(/#(?![/!]).*$/, "");
  const page = at();
  if (!/^(text\/html|application\/xhtml\+xml)$/.test(document.contentType)) return "";

  let left = seconds * 1000;
  while (left > 0) {
    const shown = document.visibilityState === "visible";
    const from = performance.now();
    await new Promise((done) => {
      const timer = shown ? setTimeout(go, left) : 0;
      function go() {
        clearTimeout(timer);
        document.removeEventListener("visibilitychange", go);
        done();
      }
      document.addEventListener("visibilitychange", go);
    });
    if (shown) left -= performance.now() - from;
    if (at() !== page) return ""; // a web app moved on: asked again for that
  }

  const seen = (el) => (el.checkVisibility ? el.checkVisibility({ visibilityProperty: true }) : el.offsetParent !== null);
  const secret = 'input[type="password"], input[autocomplete*="cc-"], input[autocomplete="one-time-code"]';
  if ([...document.querySelectorAll(secret)].some(seen)) return "";

  const words = (s) => new Set(s.split(" "));
  const SKIP = words(
    "SCRIPT STYLE NOSCRIPT TEMPLATE svg CANVAS VIDEO AUDIO IFRAME OBJECT SELECT TEXTAREA BUTTON NAV FOOTER ASIDE DIALOG MENU"
  );
  const ROLES = words(
    "navigation banner contentinfo complementary search dialog alertdialog menu menubar toolbar tablist textbox status alert"
  );
  const BLOCK = words(
    "P DIV LI DT DD H1 H2 H3 H4 H5 H6 TR TD TH CAPTION TABLE UL OL DL SECTION ARTICLE MAIN HEADER BLOCKQUOTE PRE FIGURE FIGCAPTION DETAILS SUMMARY ADDRESS FIELDSET FORM BODY"
  );
  const skip = (el) =>
    SKIP.has(el.tagName) ||
    ROLES.has(el.getAttribute("role")) ||
    el.getAttribute("aria-hidden") === "true" ||
    el.isContentEditable ||
    (el.tagName === "HEADER" && !el.parentElement?.closest("article, main")) ||
    (BLOCK.has(el.tagName) && !seen(el));

  // (Not for long, however big the page is.)
  const until = performance.now() + 40;
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT, (n) =>
    n.nodeType === 1 && skip(n) ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT
  );
  const lines = [];
  let line = "";
  let block = null;
  let size = 0;
  let linked = 0;
  let longest = 0; // of the paragraphs that aren't links
  let plain = 0;
  const flush = () => {
    const text = line.replace(/\s+/g, " ").trim();
    line = "";
    longest = Math.max(longest, plain);
    plain = 0;
    if (!text || text === lines[lines.length - 1]) return;
    lines.push(text);
    size += text.length + 1;
  };
  for (let n = walker.nextNode(), i = 0; n && size < MAX; n = walker.nextNode()) {
    if (++i % 256 === 0 && performance.now() > until) break;
    if (n.nodeType === 1) {
      if (n.tagName === "BR") flush();
      continue;
    }
    let el = n.parentNode;
    let link = false;
    while (el && !BLOCK.has(el.tagName)) {
      link ||= el.tagName === "A";
      el = el.parentNode;
    }
    if (el !== block) {
      flush();
      block = el;
    }
    link ||= !!el?.closest?.("a");
    line += n.data;
    const length = n.data.trim().length;
    if (link) linked += length;
    else plain += length;
  }
  flush();
  const text = lines.join("\n").slice(0, MAX);
  if (text.length < LEAST || text.length < known * 1.3) return "";
  if (longest < 120 && linked > text.length * 0.6) return "";
  return JSON.stringify({ title: document.title.trim(), text });
}
