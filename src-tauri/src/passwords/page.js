// Foxlite's side of a login form. Runs in an isolated world: the page can
// neither see nor call any of this, and nothing it defines is trusted here
// (built-ins are this world's own). It only reacts — to a focused login
// field, to a login being sent — so a page without one costs nothing.
//
// Passwords come in through `fill`, whose caller names the origin they are
// for, and go out only when the owner sends a login they typed. Foxlite
// itself decides from WebKit's record of the frame's origin what may be
// offered (`passwords/mod.rs`); this script is not asked.
(() => {
  "use strict";
  if (globalThis.foxliteLogin || !/^https?:$/.test(location.protocol)) return;
  // A sandboxed frame, or one inside another site's page, gets nothing.
  if (self.origin !== location.origin) return;
  if (Array.from(location.ancestorOrigins).some((o) => o !== location.origin)) return;

  const post = (m) => webkit.messageHandlers.foxlite.postMessage(JSON.stringify(m));
  const attr = (el, name) => (Element.prototype.getAttribute.call(el, name) || "").toLowerCase();
  const setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
  const deepTarget = (e) => e.composedPath()[0];

  /** Fields that were password fields once ("show password" makes them text). */
  const secret = new WeakSet();
  /** Password fields the owner typed in, or Foxlite filled. */
  const typed = new WeakSet();
  const watchedRoots = new WeakSet();
  const watchedFields = new WeakSet();

  const isInput = (el) => el instanceof HTMLInputElement;
  const isSecret = (el) => {
    if (!isInput(el)) return false;
    if (el.type === "password") secret.add(el);
    return secret.has(el);
  };
  const isText = (el) =>
    isInput(el) && !isSecret(el) && ["text", "email", "tel", "url"].includes(el.type) && !/one-time-code|search/.test(attr(el, "autocomplete"));
  const visible = (el) => {
    if (!el.isConnected) return false;
    const r = el.getBoundingClientRect();
    return r.width > 4 && r.height > 4 && (!el.checkVisibility || el.checkVisibility({ visibilityProperty: true, opacityProperty: true }));
  };
  const usable = (el) => !el.disabled && !el.readOnly && visible(el);

  /** The inputs that belong with `el`: its form's, or — a login without a
   * form — those of the smallest box around it that holds both a password
   * and a name field. */
  function together(el) {
    const all = (box) => Array.from(box.querySelectorAll("input"));
    if (el.form) return all(el.getRootNode()).filter((i) => i.form === el.form);
    for (let box = el.parentElement; box; box = box.parentElement) {
      const inputs = all(box);
      if (inputs.some(isSecret) && inputs.some(isText)) return inputs;
    }
    return all(el.getRootNode());
  }

  const NAME = /user|e-?mail|login|identifier|account/;
  const LOGIN = /(log|sign)[-_ ]?(in|on)|auth|session|identifier|\bsso\b/;

  /** What kind of form `el` is part of, or null: { user, current, fresh }.
   * `fresh` are the fields for a new password (and its repetition). */
  function read(el) {
    const inputs = together(el).filter(usable);
    const secrets = inputs.filter(isSecret);
    const texts = inputs.filter(isText);
    let current = null;
    let fresh = secrets.filter((p) => attr(p, "autocomplete").includes("new-password")).slice(0, 2);
    if (fresh.length) {
      current = secrets.find((p) => !fresh.includes(p) && !attr(p, "autocomplete").includes("new-password")) || null;
    } else if (secrets.length === 1) {
      current = secrets[0];
    } else if (secrets.length === 2 && !attr(secrets[0], "autocomplete").includes("current-password")) {
      fresh = secrets; // the new password, twice
    } else if (secrets.length > 1) {
      current = secrets[0];
      fresh = secrets.slice(1, 3);
    }
    const first = secrets[0];
    const before = first
      ? texts.filter((t) => t.compareDocumentPosition(first) & Node.DOCUMENT_POSITION_FOLLOWING)
      : texts;
    const named = (t) => t.type === "email" || NAME.test(attr(t, "name") + " " + attr(t, "id"));
    let user =
      texts.find((t) => attr(t, "autocomplete").includes("username")) ||
      before.filter(named).pop() ||
      before[before.length - 1] ||
      null;
    if (!first) {
      // The first step of a two-step login: only when it says so, and not
      // next to a real login (a newsletter box in the page's footer).
      if (!isText(el) || asks()) return null;
      const form = el.form;
      const words = [form && attr(form, "id"), form && attr(form, "name"), form && attr(form, "action"), location.pathname.toLowerCase()].join(" ");
      if (!attr(el, "autocomplete").includes("username") && !(named(el) && LOGIN.test(words))) return null;
      user = el;
    }
    if (el !== user && !secrets.includes(el)) return null;
    return { user, current, fresh };
  }

  /** Is there a password to type on this page? */
  const asks = () => Array.from(document.querySelectorAll("input")).some((i) => isSecret(i) && usable(i));

  /** Where `el` is in the tab's page area, in CSS pixels of the unzoomed view. */
  function place(el) {
    const r = el.getBoundingClientRect();
    let [x, y] = [r.left, r.top];
    for (let w = window; w !== w.parent; w = w.parent) {
      const f = w.frameElement;
      if (!f) break;
      const b = f.getBoundingClientRect();
      x += b.left + f.clientLeft;
      y += b.top + f.clientTop;
    }
    const v = window.top.visualViewport;
    return [(x - v.offsetLeft) * v.scale, (y - v.offsetTop) * v.scale, r.width * v.scale, r.height * v.scale];
  }

  // ---- offering ---------------------------------------------------------

  /** The field being offered for: { token, el, form }. */
  let field = null;
  let shown = false;
  let count = 0;

  function describe(el) {
    if (!usable(el)) return null; // nobody is typing in it
    const form = read(el);
    if (!form) return null;
    field = { token: ++count, el, form };
    const kind = form.fresh.includes(el) ? "new" : form.current ? "login" : form.fresh.length ? "" : "user";
    if (!kind) return null; // the name field of a sign-up form
    const max = Math.min(...form.fresh.map((p) => (p.maxLength > 0 ? p.maxLength : 1e4)));
    return { t: "field", token: field.token, kind, at: place(el), max: max < 1e4 ? max : 0 };
  }

  function offer(el) {
    if (!isSecret(el) && !isText(el)) return;
    const root = el.getRootNode();
    if (root !== document && !watchedRoots.has(root)) {
      watchedRoots.add(root); // submit events don't leave a shadow tree
      root.addEventListener("submit", onSubmit, true);
    }
    if (!watchedFields.has(el)) {
      watchedFields.add(el);
      el.addEventListener("click", (e) => {
        if (e.isTrusted && !shown) offer(el);
      });
    }
    const m = describe(el);
    if (!m) return;
    shown = true;
    addEventListener("scroll", hide, { capture: true, passive: true });
    addEventListener("resize", hide);
    post(m);
  }

  function hide() {
    if (!shown) return;
    shown = false;
    removeEventListener("scroll", hide, { capture: true });
    removeEventListener("resize", hide);
    post({ t: "hide" });
  }

  let quiet = false;
  // (Only real focus: a page can make up the event.)
  addEventListener("focusin", (e) => {
    if (!quiet && e.isTrusted && document.hasFocus()) offer(deepTarget(e));
  }, true);
  addEventListener("focusout", hide, true);
  // The owner went to another window or app.
  addEventListener("blur", (e) => { if (e.target === window) hide(); });

  // ---- noticing a login being sent ----------------------------------------

  /** The field last typed in that is part of a login. */
  let last = null;
  let armed = false;

  addEventListener("input", (e) => {
    const el = deepTarget(e);
    if (!e.isTrusted || !isInput(el)) return;
    hide();
    if (isSecret(el)) typed.add(el);
    else if (!isText(el)) return;
    last = el;
    if (armed) return;
    armed = true;
    // Logins without a <form>: a button, or Return.
    addEventListener("click", (e) => {
      if (e.isTrusted && e.composedPath().some((n) => n instanceof Element && n.matches("button, [role=button], input[type=submit], input[type=button], input[type=image], a"))) sent(last);
    }, true);
    addEventListener("keydown", (e) => {
      if (e.isTrusted && e.key === "Enter" && isInput(deepTarget(e))) sent(deepTarget(e));
    }, true);
  }, true);

  function onSubmit(e) {
    if (!e.isTrusted) return;
    const form = deepTarget(e);
    const inputs = Array.from(form.getRootNode().querySelectorAll("input")).filter((i) => i.form === form);
    sent(inputs.find((i) => isSecret(i) && usable(i)) || inputs.find((i) => isText(i) && usable(i)));
  }
  addEventListener("submit", onSubmit, true);

  let checks = [];
  function sent(el) {
    if (!el || !el.isConnected) return;
    const form = read(el);
    if (!form) return;
    const user = form.user ? form.user.value.trim() : "";
    if (!form.current && !form.fresh.length) {
      if (user) post({ t: "user", user });
      return;
    }
    const [a, b] = form.fresh;
    if (b && a.value !== b.value) return; // mistyped: the site will say so
    // (A page can fake typing and sending, but not that the owner was there.)
    if (navigator.userActivation && !navigator.userActivation.hasBeenActive) return;
    const now = a || form.current;
    if (!now.value || ![a, b, form.current].some((p) => p && typed.has(p))) return;
    post({ t: "sent", user, pass: now.value, fresh: !!a });
    // A page that signs in without loading a new one: the form goes away.
    checks.forEach(clearTimeout);
    checks = [400, 1000, 2000, 4000, 8000].map((ms) =>
      setTimeout(() => {
        if (visible(now)) return;
        checks.forEach(clearTimeout);
        post({ t: "gone" });
      }, ms)
    );
  }

  // ---- called by Foxlite ----------------------------------------------------

  function put(el, value) {
    if (!el || !el.isConnected) return;
    const say = (type, E, more) => el.dispatchEvent(new E(type, { bubbles: true, composed: true, ...more }));
    say("keydown", KeyboardEvent, { key: "Unidentified" });
    setValue.call(el, value);
    say("input", InputEvent, { inputType: "insertReplacementText" });
    say("keyup", KeyboardEvent, { key: "Unidentified" });
    say("change", Event);
  }

  globalThis.foxliteLogin = {
    /** Fill the offered form — if this is still the page it was meant for. */
    fill(token, origin, user, pass) {
      if (location.origin !== origin || !field || field.token !== token) return false;
      const { user: name, current, fresh } = field.form;
      shown = false;
      const fields = fresh.includes(field.el) ? fresh : [current].filter(Boolean);
      if (!fresh.includes(field.el) && name && user) put(name, user);
      for (const p of fields) {
        typed.add(p);
        put(p, pass);
      }
      last = fields[0] || name;
      return true;
    },
    /** Edit ▸ Fill Password: the focused login field, or the page's first. */
    request() {
      let el = document.activeElement;
      while (el && el.shadowRoot && el.shadowRoot.activeElement) el = el.shadowRoot.activeElement;
      if (!el || !(isSecret(el) || isText(el)) || !usable(el) || !read(el)) {
        el = Array.from(document.querySelectorAll("input")).find((i) => isSecret(i) && usable(i));
        const form = el && read(el);
        if (!form) return "";
        el = (form.current && form.user) || el;
        quiet = true;
        el.focus();
        quiet = false;
      }
      const m = describe(el);
      return m ? JSON.stringify(m) : "";
    },
    asks,
  };
})();
