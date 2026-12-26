// What WebKit gives Foxlite's scripts on a Mac: a way to send it a message
// (`world.rs`). First in Foxlite's isolated world of every frame, where the
// page can't reach it. `self.origin` is this world's own, too.
(() => {
  const send = foxliteChannel("foxliteTell");
  const origin = self.origin;
  const top = self === self.top;
  globalThis.webkit = {
    messageHandlers: {
      foxlite: { postMessage: (m) => send(JSON.stringify([origin, String(m)])) },
    },
  };
  send(JSON.stringify([origin, top ? "top" : "frame"]));

  // A link clicked with Ctrl or the middle button opens in a new tab, behind
  // this one unless Shift is held, too. The page may have other plans for
  // the click: it goes first.
  // In an installed site (`foxliteApp`: which one) a plain click on a link to
  // another site is for Foxlite. A script's click isn't: it goes there.
  const own = (host) => host === foxliteApp || host.endsWith("." + foxliteApp);
  const leaves = (a, href) => {
    const target = a.getAttribute("target") || "_self";
    if (!/^_(self|top|parent)$/i.test(target) || a.hasAttribute("download")) return false;
    return own(location.hostname) && !own(new URL(href).hostname);
  };
  const click = (e) => {
    const middle = e.type === "auxclick" && e.button === 1;
    const left = e.type === "click" && e.button === 0 && !e.altKey;
    const ctrl = left && e.ctrlKey;
    const plain = left && !e.ctrlKey && !e.shiftKey && !e.metaKey && top && foxliteApp;
    if (!e.isTrusted || e.defaultPrevented || !(middle || ctrl || plain)) return;
    const a = e.composedPath().find((n) => n.localName === "a" || n.localName === "area");
    const href = a && (typeof a.href === "string" ? a.href : a.href?.baseVal);
    if (!href || !/^https?:/i.test(href)) return;
    if (plain) {
      if (!leaves(a, href)) return;
      e.preventDefault();
      return send(JSON.stringify([origin, "away " + href]));
    }
    e.preventDefault();
    send(JSON.stringify([origin, (e.shiftKey ? "link!" : "link ") + href]));
  };
  addEventListener("click", click);
  addEventListener("auxclick", click);
})();
