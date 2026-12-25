// Does this page look like an article? Asked once a page has loaded (or a
// web app moved to another address), so it must stay cheap: Readability's
// own quick test, which only looks at the paragraphs.

/* exported foxliteReaderCheck */
/* global isProbablyReaderable */
async function foxliteReaderCheck() {
  if (globalThis.foxliteReader && globalThis.foxliteReader.on) return "on";
  // (Older WebKits, before macOS 13.3, can't show it.)
  if (!("adoptedStyleSheets" in document)) return "";
  // A site's front page is a list of articles, not one.
  if (location.pathname === "/" && !location.search) return "";
  if (!/^(text\/html|application\/xhtml\+xml)$/.test(document.contentType)) return "";
  if (isProbablyReaderable(document)) return "available";
  // Pages that put themselves together with scripts take a moment.
  await new Promise((r) => setTimeout(r, 1500));
  if (globalThis.foxliteReader && globalThis.foxliteReader.on) return "on"; // opened meanwhile
  return isProbablyReaderable(document) ? "available" : "";
}
