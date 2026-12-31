// Did the owner type something here that hasn't been sent, or give the page a
// file (which may be on its way for long)? Only for the memory saver
// (`page_world::unsent`): it asks before the tab goes to sleep and hears yes
// or no. What was typed stays in the page.
(() => {
  const TEXT = /^(text|email|tel|url|number|password|date|month|week|time|datetime-local)$/;
  let typed = []; // weak: a page may throw its fields away
  let given = 0; // when it got a file last: picked, dropped or pasted
  let told = false;

  const value = (el) => {
    for (const p of [HTMLInputElement, HTMLTextAreaElement, HTMLSelectElement]) {
      if (el instanceof p) return Object.getOwnPropertyDescriptor(p.prototype, "value").get.call(el);
    }
    return el.isContentEditable ? el.textContent : "";
  };
  // A choice (box, list) counts in a form only: elsewhere it is a switch
  // that has done its work. A search field never does.
  const counts = (el) => {
    if (el instanceof HTMLInputElement) return TEXT.test(el.type) || (el.type !== "search" && !!el.form);
    if (el instanceof HTMLSelectElement) return !!el.form;
    return el instanceof HTMLTextAreaElement || el.isContentEditable;
  };

  const tell = () => {
    if (told) return;
    told = true;
    webkit.messageHandlers.foxlite.postMessage("typed");
  };
  addEventListener(
    "input",
    (e) => {
      const el = e.composedPath()[0];
      if (!e.isTrusted || !(el instanceof HTMLElement) || !counts(el)) return;
      if (!typed.some((ref) => ref.deref() === el)) typed.push(new WeakRef(el));
      tell();
    },
    true,
  );
  const gets = (e, files) => {
    if (!e.isTrusted || !files?.length) return;
    given = Date.now();
    tell();
  };
  addEventListener("change", (e) => gets(e, e.composedPath()[0].files), true);
  addEventListener("drop", (e) => gets(e, e.dataTransfer?.files), true);
  addEventListener("paste", (e) => gets(e, e.clipboardData?.files), true);
  const settled = (e) => {
    typed = typed.filter((ref) => ref.deref() && ref.deref().form !== e.target);
  };
  addEventListener("submit", settled, true);
  addEventListener("reset", settled, true);

  const HOUR = 3_600_000;
  const unsent = () =>
    Date.now() - given < HOUR ||
    typed.some((ref) => {
      const el = ref.deref();
      return !!el && el.isConnected && value(el).trim() !== "";
    });
  globalThis.foxliteUnsent = unsent;

  // A frame that is gone can't be asked any more, so it says so; back out of
  // WebKit's cache, it is there again.
  addEventListener("pagehide", (e) => {
    if (e.isTrusted && told) webkit.messageHandlers.foxlite.postMessage("left");
    told = false;
  });
  addEventListener("pageshow", (e) => {
    if (e.isTrusted && unsent()) tell();
  });
})();
