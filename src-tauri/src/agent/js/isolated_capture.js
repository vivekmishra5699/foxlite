// Foxlite agent tabs only: every resource the page loads, from the
// browser's Resource Timing — in Foxlite's isolated content world, so the
// page can neither see nor change it. Sizes are transfer sizes (0 for a
// cached or cross-origin resource that doesn't allow timing; left out
// then); `responseStatus` where this WebKit reports it.
(() => {
  const handlers = typeof foxliteHandlers === "object" ? foxliteHandlers : window.webkit && window.webkit.messageHandlers;
  const handler = handlers && handlers.fxcap;
  if (!handler) return;
  const post = (o) => {
    try {
      handler.postMessage(JSON.stringify(o));
    } catch (_) {}
  };
  const kinds = {
    xmlhttprequest: "xhr",
    fetch: "fetch",
    img: "img",
    image: "img",
    script: "script",
    link: "stylesheet",
    css: "stylesheet",
    iframe: "subdocument",
    frame: "subdocument",
    video: "media",
    audio: "media",
    beacon: "beacon",
    navigation: "document",
  };
  try {
    new PerformanceObserver((list) => {
      for (const e of list.getEntries()) {
        const o = { t: "net", via: "timing", kind: kinds[e.initiatorType] || e.initiatorType || "other", url: e.name, ms: e.duration };
        if (e.transferSize > 0) o.size = e.transferSize;
        if (e.responseStatus > 0) o.status = e.responseStatus;
        post(o);
      }
    }).observe({ type: "resource", buffered: true });
  } catch (_) {}
})();
