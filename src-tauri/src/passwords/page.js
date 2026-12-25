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
  // A form's own fields can take the place of its methods (`name=parentElement`).
  const own = (proto, name) => {
    const d = Object.getOwnPropertyDescriptor(proto, name);
    return (n) => (d.get || d.value).call(n);
  };
  const parentElement = own(Node.prototype, "parentElement");
  const rootOf = own(Node.prototype, "getRootNode");
  const shadowOf = own(Element.prototype, "shadowRoot");
  const rectOf = own(Element.prototype, "getBoundingClientRect");
  const scrolledX = own(Element.prototype, "scrollLeft");
  const scrolledY = own(Element.prototype, "scrollTop");
  /** The element around `n`, out of a web component too. */
  const around = (n) => {
    const root = parentElement(n) ? null : rootOf(n);
    return root instanceof ShadowRoot ? root.host : parentElement(n);
  };

  /** Fields that were password fields once ("show password" makes them text). */
  const secret = new WeakSet();
  /** Password fields the owner typed in, or Foxlite filled. */
  const typed = new WeakSet();
  /** The names of both: some pages put another field in the password's place
   * to show it. */
  const secretNames = new Set();
  const typedNames = new Set();
  const watchedRoots = new WeakSet();
  const watchedFields = new WeakSet();

  const isInput = (el) => el instanceof HTMLInputElement;
  const called = (el) => attr(el, "name") || attr(el, "id");
  const says = (el) => ["autocomplete", "name", "id"].map((a) => attr(el, a)).join(" ");
  // One-time codes and card numbers are nobody's login, dots or not.
  // (Not "rootPassword".)
  const CODE = /one-time-code|\bcc-|\bt?otp|_otp|otp(code|input)?\b|2fa|mfa|cvv|cvc|\bcsc\b|captcha|security[-_]?code/;
  const isCode = (el) => (el.maxLength > 0 && el.maxLength < 4) || CODE.test(says(el));
  const PASS = /(passwor?d|passwd|pwd)\W*$/;
  const isSecret = (el) => {
    if (!isInput(el) || isCode(el)) return false;
    if (secret.has(el)) return true;
    const masked = () => PASS.test(called(el)) && !/^(|none)$/.test(getComputedStyle(el).webkitTextSecurity || "");
    if (el.type !== "password") {
      // One that is shown from the start: it says so, had dots before, or
      // has them from a style sheet.
      if (el.type !== "text") return false;
      if (!/(current|new)-password/.test(attr(el, "autocomplete")) && !secretNames.has(called(el)) && !masked()) return false;
      if (typedNames.has(called(el))) typed.add(el);
    }
    secret.add(el);
    if (called(el)) secretNames.add(called(el));
    return true;
  };
  const NAME = /user|e-?mail|login|identifier|account|customer[-_]?(id|n)/;
  const OTHER = /search|newsletter|subscribe(?!r)|subscription|(login|user|auth|verification|sms|access)[-_]?code|(first|last|full|given|family|middle)[-_]?name|surname|\[name\]|street|postal|address-l/;
  const isText = (el) =>
    isInput(el) && !isSecret(el) && !isCode(el) && !PASS.test(called(el)) && !OTHER.test(says(el)) &&
    !/search|2fa/.test(attr(el, "placeholder")) &&
    (["text", "email", "tel", "url"].includes(el.type) || (el.type === "number" && NAME.test(called(el))));
  /** Where one can get to by scrolling, in no box folded to nothing. */
  const reachable = (el) => {
    const r = rectOf(el);
    let [x, y] = [r.right, r.bottom];
    for (let n = around(el); n; n = around(n)) {
      x += Math.abs(scrolledX(n));
      y += scrolledY(n);
      if (n === document.body || n === document.documentElement) continue;
      const b = rectOf(n);
      if ((b.width <= 4 || b.height <= 4) && getComputedStyle(n).overflow !== "visible") return false;
    }
    return x > 0 && y > 0;
  };
  const visible = (el) => {
    if (!el.isConnected) return false;
    const r = el.getBoundingClientRect();
    return r.width > 4 && r.height > 4 && (!el.checkVisibility || el.checkVisibility({ visibilityProperty: true, opacityProperty: true })) && reachable(el);
  };
  /** (Read-only: some pages take that away once the field has the focus.) */
  const there = (el) => !el.matches(":disabled") && visible(el);
  const usable = (el) => !el.readOnly && there(el);

  /** The page's inputs, in order; `deep`: those in open web components too. */
  function inputsIn(root, deep) {
    if (!deep) return Array.from(root.querySelectorAll("input"));
    return Array.from(root.querySelectorAll("*")).flatMap((n) => (isInput(n) ? [n] : shadowOf(n) ? inputsIn(shadowOf(n), true) : []));
  }
  /** Not off screen, not under something else (but its own label may lie
   * over it: many forms draw theirs in the field). */
  const inSight = (el) => {
    const r = rectOf(el);
    return [1, 2, 3].some((n) => {
      const at = rootOf(el).elementFromPoint(r.left + (r.width * n) / 4, r.top + r.height / 2);
      return at === el || Array.from(el.labels || []).some((l) => l.contains(at));
    });
  };

  /** The inputs that belong with `el`: its form's, or — a login without a
   * form — those of the smallest box around it that holds both a password
   * and a name field. */
  function together(el) {
    const root = rootOf(el);
    if (el.form) return inputsIn(root).filter((i) => i.form === el.form);
    // (Web components often hold one field each.)
    const loose = inputsIn(document, root !== document).filter((i) => !i.form);
    if (!loose.some(isSecret)) return loose;
    for (let box = around(el); box; box = around(box)) {
      const inputs = loose.filter((i) => {
        let n = i;
        while (n && n !== box) n = around(n);
        return n;
      });
      if (inputs.some(isSecret) && inputs.some(isText)) return inputs;
    }
    return loose;
  }

  const named = (t) => t.type === "email" || NAME.test(attr(t, "name") + " " + attr(t, "id"));
  const LOGIN = /(log|sign)[-_ ]?(in|on)|auth|session|identifier|\bsso\b/;

  /** What kind of form `el` is part of, or null: { user, current, fresh }.
   * `fresh` are the fields for a new password (and its repetition). */
  function read(el) {
    const inputs = together(el).filter(there);
    const secrets = inputs.filter(isSecret);
    // (A read-only name that is filled in is there to be read.)
    const texts = inputs.filter((t) => isText(t) && (!t.readOnly || !t.value || t === el));
    let number = null;
    let current = null;
    let fresh = secrets.filter((p) => attr(p, "autocomplete").includes("new-password")).slice(0, 2);
    if (fresh.length) {
      current = secrets.find((p) => !fresh.includes(p) && !attr(p, "autocomplete").includes("new-password")) || null;
    } else if (secrets.length === 1) {
      current = secrets[0];
    } else if (secrets.length === 2 && /user|customer|client|member|account|login|number/.test(called(secrets[0])) && !/pass|pwd|pin|code|secret/.test(called(secrets[0]))) {
      [number, current] = secrets; // a bank's customer number, in dots
    } else if (secrets.length === 2 && !attr(secrets[0], "autocomplete").includes("current-password")) {
      fresh = secrets; // the new password, twice
    } else if (secrets.length > 1) {
      current = secrets[0];
      fresh = secrets.slice(1, 3);
    }
    const first = secrets[0];
    const before = first ? texts.filter((t) => inputs.indexOf(t) < inputs.indexOf(first)) : texts;
    let user =
      number ||
      texts.find((t) => attr(t, "autocomplete").includes("username")) ||
      before.filter(named).pop() ||
      before[before.length - 1] ||
      null;
    if (!first) {
      // The first step of a two-step login: only when it says so, and not
      // next to a real login (a newsletter box in the page's footer).
      if (!isText(el)) return null;
      const form = el.form;
      const words = [form && attr(form, "id"), form && attr(form, "name"), form && attr(form, "action")].join(" ");
      // (On a login page: its first such field, not the footer's.)
      const says =
        attr(el, "autocomplete").includes("username") ||
        (named(el) &&
          (LOGIN.test(words) ||
            (LOGIN.test(location.pathname.toLowerCase()) && inputsIn(rootOf(el)).find((i) => isText(i) && usable(i) && named(i)) === el)));
      if (!says || asks()) return null;
      user = el;
    }
    if (el !== user && !secrets.includes(el)) return null;
    return { user, current, fresh };
  }

  /** Who signs in: what is in the name field, or in one that a later step
   * keeps for this (read-only, disabled, hidden). */
  function who(el, form) {
    if (form.user) return form.user.value.trim();
    const kept = together(el).filter((i) => (isText(i) || i.type === "hidden") && i.value.trim());
    const name =
      kept.find((i) => attr(i, "autocomplete").includes("username")) ||
      kept.filter((i) => named(i) && (visible(i) || i.value.includes("@"))).pop() ||
      kept.filter(visible).pop();
    return name ? name.value.trim() : "";
  }

  /** Is there a password to type on this page? */
  const asks = () => inputsIn(document, true).some((i) => isSecret(i) && there(i));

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
  // (Not from 0: the owner's choice for a field of this page must not fit
  // the same-numbered one of the page that takes its place meanwhile.)
  let count = crypto.getRandomValues(new Uint32Array(1))[0] * 2 ** 20;

  function describe(el) {
    if (!usable(el)) return null; // nobody is typing in it
    const form = read(el);
    if (!form) return null;
    const kind = form.fresh.includes(el) ? "new" : form.current ? "login" : form.fresh.length ? "" : "user";
    if (!kind) return null; // the name field of a sign-up form
    field = { token: ++count, el, form };
    const max = Math.min(...form.fresh.map((p) => (p.maxLength > 0 ? p.maxLength : 1e4)));
    return { t: "field", token: field.token, kind, at: place(el), max: max < 1e4 ? max : 0 };
  }

  /** Clicks in `el` offer, too. Is it a field a login can have? */
  function watch(el) {
    if (!isSecret(el) && !isText(el)) return false;
    const root = el.getRootNode();
    if (root !== document && !watchedRoots.has(root)) {
      watchedRoots.add(root); // submit events don't leave a shadow tree
      root.addEventListener("submit", onSubmit, true);
    }
    if (!watchedFields.has(el)) {
      watchedFields.add(el);
      el.addEventListener("click", (e) => {
        if (e.isTrusted && !shown && inSight(el)) offer(el);
      });
    }
    return true;
  }

  function offer(el) {
    const ready = usable(el) && inSight(el);
    const m = ready ? describe(el) : null;
    if (m) show(m);
    if (m || !ready) follow(el, m);
  }

  function show(m) {
    shown = true;
    addEventListener("scroll", moved, { capture: true, passive: true });
    addEventListener("resize", hide);
    post(m);
  }

  /** A dialog fades or slides in with its field focused already, the page
   * scrolls to a field that gets the focus or takes its read-only away then:
   * look again for a second, until the owner does something. */
  let looks = [];
  function follow(el, said) {
    looks.forEach(clearTimeout);
    let last = said && said.at;
    const same = (a, b) => a && b && a.every((v, i) => Math.abs(v - b[i]) < 1);
    looks = [60, 150, 300, 450, 700, 1000].map((ms) =>
      setTimeout(() => {
        if (!document.hasFocus() || focused() !== el || !usable(el) || !inSight(el)) return;
        const at = place(el);
        const still = same(at, last);
        last = at;
        if (said && (!still || (shown && same(at, said.at)))) return; // on its way, or where it was
        const m = describe(el);
        if (m) show((said = m));
      }, ms)
    );
  }

  /** The field with the focus, in web components too. */
  function focused() {
    let el = document.activeElement;
    while (el && el.shadowRoot && el.shadowRoot.activeElement) el = el.shadowRoot.activeElement;
    return el;
  }

  function hide() {
    looks.forEach(clearTimeout);
    moved();
  }

  function moved() {
    if (!shown) return;
    shown = false;
    removeEventListener("scroll", moved, { capture: true });
    removeEventListener("resize", hide);
    post({ t: "hide" });
  }

  let quiet = false;
  // (Only real focus: a page can make up the event.)
  addEventListener("focusin", (e) => {
    const el = deepTarget(e);
    // (One a page focuses before the owner is there: a click in it offers.)
    if (!quiet && e.isTrusted && watch(el) && document.hasFocus()) offer(el);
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
    if (isSecret(el)) {
      typed.add(el);
      if (called(el)) typedNames.add(called(el));
    } else if (!isText(el)) return;
    last = el;
    arm();
  }, true);

  /** Does a click on `n` send? (Not on a link to somewhere else: "Forgot
   * password?") */
  const sends = (n) => {
    if (!(n instanceof Element)) return false;
    if (n.matches("button, [role=button], input[type=submit], input[type=button], input[type=image]")) return true;
    if (!(n instanceof HTMLAnchorElement)) return false;
    return !/^https?:$/.test(n.protocol) || n.href.split("#")[0] === location.href.split("#")[0];
  };

  function arm() {
    if (armed) return;
    armed = true;
    // Logins without a <form>: a button, or Return.
    addEventListener("click", (e) => {
      if (e.isTrusted && e.composedPath().some(sends)) sent(last);
    }, true);
    addEventListener("keydown", (e) => {
      if (e.isTrusted && e.key === "Enter" && isInput(deepTarget(e))) sent(deepTarget(e));
    }, true);
  }

  function onSubmit(e) {
    if (!e.isTrusted) return;
    const form = deepTarget(e);
    const inputs = inputsIn(rootOf(form)).filter((i) => i.form === form);
    sent(inputs.find((i) => isSecret(i) && usable(i)) || inputs.find((i) => isText(i) && usable(i)));
  }
  addEventListener("submit", onSubmit, true);

  let checks = [];
  function sent(el) {
    if (!el || !el.isConnected) return;
    const form = read(el);
    if (!form) return;
    const user = who(el, form);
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
    // (Twice, and with no other in its place: not a page that is busy, or
    // one that made the form anew to say what was wrong.)
    let away = 0;
    checks = [300, 600, 1000, 2000, 4000, 8000].map((ms) =>
      setTimeout(() => {
        away = visible(now) || asks() ? 0 : away + 1;
        if (away < 2) return;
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
      looks.forEach(clearTimeout);
      const fields = fresh.includes(field.el) ? fresh : [current].filter(Boolean);
      // Taken off the page since (the list stays up then): nothing to fill.
      if (![field.el, ...fields].every((el) => el.isConnected)) return false;
      if (!fresh.includes(field.el) && name && user) put(name, user);
      for (const p of fields) {
        typed.add(p);
        put(p, pass);
      }
      last = fields[0] || name;
      arm(); // (a login without a <form>, sent as it was filled)
      return true;
    },
    /** Edit ▸ Fill Password: the focused login field, or the page's first. */
    request() {
      let el = focused();
      if (!el || !(isSecret(el) || isText(el)) || !usable(el) || !read(el)) {
        el = inputsIn(document, true).find((i) => isSecret(i) && usable(i));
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
