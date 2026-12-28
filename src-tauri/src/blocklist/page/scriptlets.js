// What the filter lists can have done inside a page (`site##+js(name, …)`),
// where refusing a request isn't enough: ads that come in the same answer as
// the video, scripts that look for a blocker, pop-ups on every click.
//
// The names and their arguments are those of the lists (uBlock Origin's
// "resources library" describes them); the code is Foxlite's own.
//
// `scripts.rs` cuts this file at the `//#` lines. Each part is one function,
// under all the names in its line (and has to begin with `function`: the engine
// calls no other); `!` marks those only a list of uBlock
// Origin's may use (they put a value of the list's choosing into the page).
// A page gets the parts its filters name, and `kit`, in one closure, before
// any script of its own runs.

//# kit
function kit() {
  if (kit.made) return kit.made;
  const { apply, construct, defineProperty, getOwnPropertyDescriptor } = Reflect;
  const own = Object.prototype.hasOwnProperty;
  const has = (o, k) => apply(own, o, [k]);
  const parse = JSON.parse.bind(JSON);
  const stringify = JSON.stringify.bind(JSON);
  const later = self.setTimeout.bind(self);
  const codeOf = Function.prototype.toString;
  const isObject = (v) => v !== null && (typeof v === "object" || typeof v === "function");
  const noop = function () {};

  // ---- patterns: `/expression/flags`, or text that has to be in there;
  // none fits everything, `!` turns it round

  const escaped = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const toRegex = (s, flags = "", whole = false) => {
    if (s === undefined || s === "") return /^/;
    const m = /^\/(.+)\/([dgimsuvy]*)$/s.exec(s);
    try {
      if (m) return new RegExp(m[1], m[2] || flags || undefined);
    } catch {
      return /(?!)/;
    }
    return new RegExp(whole ? `^${escaped(s)}$` : escaped(s), flags);
  };
  const pattern = (s = "") => {
    const not = s.length > 1 && s.startsWith("!");
    const re = toRegex(not ? s.slice(1) : s);
    return {
      any: s === "",
      fits: (text) => {
        re.lastIndex = 0;
        return re.test(text) !== not;
      },
    };
  };

  /// `name, value, name, value…` at the end of the arguments.
  const options = (list) => {
    const o = {};
    for (let i = 0; i + 1 < list.length; i += 2) if (list[i]) o[list[i]] = list[i + 1];
    return o;
  };

  // ---- replacing what the page calls

  /// The object that holds the last name of `a.b.c`, and that name.
  const holder = (path) => {
    const names = path.split(".");
    const last = names.pop();
    let at = self;
    for (const n of names) {
      if (!isObject(at)) return null;
      at = at[n];
    }
    return isObject(at) ? [at, last] : null;
  };

  /// Have `f(call)` in place of the function at `path`. `call.go()` does what
  /// the page asked for, with `call.args` and `call.self` as they are then.
  const wrap = (path, f) => {
    const found = holder(path);
    if (!found) return false;
    const [at, name] = found;
    const real = at[name];
    if (typeof real !== "function") return false;
    const said = apply(codeOf, real, []);
    const toString = () => said;
    const fake = new Proxy(real, {
      apply: (_, self, args) => f({ self, args, made: false, go() { return apply(real, this.self, this.args); } }),
      construct: (_, args, target) =>
        f({ self: undefined, args, made: true, go() { return construct(real, this.args, target); } }),
      get: (_, k) => (k === "toString" ? toString : real[k]),
    });
    const d = getOwnPropertyDescriptor(at, name);
    if (d && !d.configurable && !d.writable) return false;
    try {
      if (d && !d.configurable) at[name] = fake;
      else defineProperty(at, name, { value: fake, writable: true, configurable: true, enumerable: d ? d.enumerable : true });
    } catch {
      return false;
    }
    return true;
  };

  /// Watch a property: `get` says what is read, `set` hears what is written.
  /// What watched it before still does.
  const watch = (at, name, { get, set }) => {
    const d = getOwnPropertyDescriptor(at, name);
    if (d && !d.configurable) return false;
    return defineProperty(at, name, {
      configurable: true,
      enumerable: d ? d.enumerable : true,
      get() {
        if (d?.get) apply(d.get, this, []);
        return get();
      },
      set(v) {
        if (d?.set) apply(d.set, this, [v]);
        set(v);
      },
    });
  };

  /// Go down `path` to its last name and call `f(object, name)`: now, or as
  /// soon as the page has made what is on the way.
  const along = (at, path, f) => {
    const dot = path.indexOf(".");
    if (dot < 0) return f(at, path);
    const [name, rest] = [path.slice(0, dot), path.slice(dot + 1)];
    let value = at[name];
    if (isObject(value)) return along(value, rest, f);
    watch(at, name, {
      get: () => value,
      set: (v) => {
        value = v;
        if (isObject(v)) along(v, rest, f);
      },
    });
  };

  /// End the script that is running, without a word in the console.
  const word = Math.random().toString(36).slice(2);
  let quiet = false;
  const stop = () => {
    if (!quiet) {
      quiet = true;
      addEventListener("error", (e) => {
        if (!String(e.message).includes(word)) return;
        e.stopImmediatePropagation();
        e.preventDefault();
      }, true);
    }
    throw new ReferenceError(word);
  };

  /// Who is calling, a line each, as the lists write it: a script of the
  /// page itself is `inlineScript`, one of ours `injectedScript`.
  const { href } = location;
  const stack = () =>
    String(new Error().stack)
      .split("\n")
      .slice(3)
      .map((l) => {
        l = l.trim().replace(/^at /, "").replace(/#.*?(?=:\d+:\d+\)?$)/, "");
        const page = href.replace(/#.*$/, "");
        if (l.includes(page)) l = l.replace(page, "inlineScript");
        return l.replace(/<anonymous>/g, "injectedScript");
      })
      .join("\t");

  // ---- when

  const ORDER = { loading: 1, asap: 1, interactive: 2, end: 2, 2: 2, complete: 3, idle: 3, 3: 3 };
  const when = (state, f) => {
    const want = ORDER[state] || 1;
    const check = () => {
      if (ORDER[document.readyState] < want) return false;
      document.removeEventListener("readystatechange", check, true);
      f();
      return true;
    };
    if (!check()) document.addEventListener("readystatechange", check, true);
  };

  /// Call `f` now and after the page has changed.
  const onChange = (f, attributes = false) => {
    let due = false;
    const run = () => {
      due = false;
      f();
    };
    const o = new MutationObserver(() => {
      if (due) return;
      due = true;
      self.requestAnimationFrame ? requestAnimationFrame(run) : later(run, 16);
    });
    f();
    o.observe(document, { childList: true, subtree: true, attributes });
    return o;
  };
  const all = (selector, root = document) => {
    try {
      return [...root.querySelectorAll(selector)];
    } catch {
      return [];
    }
  };

  // ---- requests: `url:x method:POST`, or just what is in the address

  const PROPS = ["url", "method", "mode", "credentials", "cache", "referrer", "referrerPolicy", "integrity", "keepalive", "signal"];
  const about = (s = "") => {
    const parts = [];
    for (const p of s.split(/\s+(?=[a-z]+:(?!\/\/))|\s+$/i)) {
      if (!p) continue;
      const m = /^([a-z]+):(?!\/\/)(.+)$/is.exec(p);
      if (m && (PROPS.includes(m[1]) || m[1] === "body")) parts.push([m[1], pattern(m[2])]);
      else parts.push(["url", pattern(p)]);
    }
    return (what) => parts.every(([k, p]) => p.fits(String(what[k] ?? "")));
  };
  const { Request, Response } = self;
  const asked = (args) => {
    const what = { method: "GET" };
    const [to, init] = args;
    if (Request && to instanceof Request) for (const p of PROPS) what[p] = to[p];
    else what.url = String(to);
    if (isObject(init)) for (const p of [...PROPS, "body"]) if (p !== "url" && init[p] !== undefined) what[p] = init[p];
    return what;
  };
  const text = Response?.prototype.text;
  /// The same answer with another body.
  const reply = (old, body) => {
    const r = new Response(body, { status: old.status, statusText: old.statusText, headers: old.headers });
    for (const k of ["ok", "redirected", "type", "url"]) defineProperty(r, k, { value: old[k], configurable: true });
    return r;
  };
  /// Have `change(text, what)` see the answers to requests that fit, before
  /// the page does. It returns another text, or nothing.
  const onFetch = (fits, change) =>
    wrap("fetch", (call) => {
      const coming = call.go();
      let what;
      try {
        what = asked(call.args);
      } catch {
        return coming;
      }
      if (!fits(what)) return coming;
      return coming.then((r) =>
        apply(text, r.clone(), []).then(
          (body) => {
            const other = change(body, what);
            return other === undefined || other === body ? r : reply(r, other);
          },
          () => r,
        ).catch(() => r),
      );
    });
  const onXhr = (fits, change) => {
    const Real = self.XMLHttpRequest;
    if (!Real) return;
    const seen = new WeakMap();
    const said = apply(codeOf, Real, []);
    const edited = (x, inner) => {
      const what = seen.get(x);
      if (!what || x.readyState !== 4 || inner === null) return inner;
      if (what.inner === inner && "outer" in what) return what.outer;
      what.inner = inner;
      let outer = inner;
      try {
        if (typeof inner === "string") outer = change(inner, what) ?? inner;
        else if (x.responseType === "json") {
          const other = change(stringify(inner), what);
          if (other !== undefined) outer = parse(other);
        }
      } catch {}
      return (what.outer = outer);
    };
    self.XMLHttpRequest = class XMLHttpRequest extends Real {
      static toString() {
        return said;
      }
      open(method, url, ...rest) {
        const what = { method: String(method), url: String(url) };
        fits(what) ? seen.set(this, what) : seen.delete(this);
        return super.open(method, url, ...rest);
      }
      get response() {
        return edited(this, super.response);
      }
      get responseText() {
        return edited(this, super.responseText);
      }
    };
  };

  // ---- values a list may name

  const VALUES = {
    undefined: undefined,
    null: null,
    true: true,
    false: false,
    noopFunc: noop,
    noopCallbackFunc: () => noop,
    trueFunc: () => true,
    falseFunc: () => false,
    throwFunc: () => {
      throw "";
    },
    noopPromiseResolve: () => Promise.resolve(Response ? new Response() : undefined),
    noopPromiseReject: () => Promise.reject(),
    "": "",
    "''": "",
    '""': "",
    yes: "yes",
    no: "no",
    on: "on",
    off: "off",
  };
  /// `[value]`, or nothing if `s` isn't one.
  const value = (s, trusted = false) => {
    if (has(VALUES, s)) return [VALUES[s]];
    if (s === "[]" || s === "emptyArr") return [[]];
    if (s === "{}" || s === "emptyObj") return [{}];
    if (/^-?\d+(\.\d+)?$/.test(s)) return trusted || Math.abs(+s) <= 0x7fff ? [+s] : null;
    if (!trusted) return null;
    if (s.startsWith("json:")) s = s.slice(5);
    else if (!/^\{\s*"value"/.test(s)) return [s];
    else {
      try {
        return [parse(s).value];
      } catch {
        return null;
      }
    }
    try {
      return [parse(s)];
    } catch {
      return null;
    }
  };
  /// What a list has a request answered with instead.
  const body = (s = "", trusted = false) => {
    if (s === "true") return Math.random().toString(36).slice(2, 12);
    if (s === "emptyObj") return "{}";
    if (s === "emptyArr") return "[]";
    if (s === "" || s === "emptyStr") return "";
    const n = /^length:(\d+)(?:-(\d+))?$/.exec(s);
    if (n) {
      const [from, to] = [+n[1], +(n[2] ?? n[1])];
      return "x".repeat(Math.min(500000, from + Math.floor(Math.random() * (to - from + 1))));
    }
    return trusted ? s : "";
  };
  const filled = (s) => {
    const now = new Date();
    return s.replaceAll("$now$", String(+now)).replaceAll("$currentDate$", String(now)).replaceAll("$currentISODate$", now.toISOString());
  };

  // ---- paths in what JSON holds, as `json-prune` writes them:
  // `a.b`, `*` any name, `[]` every entry, `[-]` the entry itself goes

  const prune = (root, path) => {
    const steps = path.split(".");
    let done = false;
    const there = (at, i) => {
      for (; i < steps.length; i++) {
        const s = steps[i];
        if (!isObject(at)) return false;
        if (s === "[]" || s === "{}" || s === "*" || s === "[-]" || s === "{-}")
          return Object.keys(at).some((k) => i + 1 === steps.length || there(at[k], i + 1));
        if (!has(at, s)) return false;
        at = at[s];
      }
      return true;
    };
    const go = (at, i) => {
      if (!isObject(at)) return;
      const s = steps[i];
      const last = i === steps.length - 1;
      if (s === "[-]" || s === "{-}") {
        const keys = Object.keys(at).filter((k) => last || there(at[k], i + 1));
        for (const k of keys.reverse()) Array.isArray(at) ? at.splice(k, 1) : delete at[k];
        done ||= keys.length > 0;
        return;
      }
      if (s === "[]" || s === "{}" || s === "*") {
        if (s === "[]" && !Array.isArray(at)) return;
        for (const k of Object.keys(at)) {
          if (!last) go(at[k], i + 1);
          else {
            delete at[k];
            done = true;
          }
        }
        return;
      }
      if (!has(at, s)) return;
      if (!last) return go(at[s], i + 1);
      delete at[s];
      done = true;
    };
    go(root, 0);
    return done;
  };
  const find = (root, path) => {
    const look = (at, steps) => {
      if (!steps.length) return true;
      if (!isObject(at)) return false;
      const [s, ...rest] = steps;
      if (s === "[]" || s === "{}" || s === "*") return Object.keys(at).some((k) => look(at[k], rest));
      return has(at, s) && look(at[s], rest);
    };
    return look(root, path.split("."));
  };
  /// `json-prune` and its kin: true if anything went.
  const prunes = (paths = "", needed = "") => {
    const [gone, must] = [paths, needed].map((s) => s.split(/\s+/).filter(Boolean));
    return (root) => {
      if (!isObject(root) || !must.every((p) => find(root, p))) return false;
      let done = false;
      for (const p of gone) done = prune(root, p) || done;
      return done;
    };
  };

  // ---- and as `json-edit` does: `..a.*[?.b=="c"].d`, with nothing after it
  // (it goes), `=value`, `+=value` or `=repl(…)`

  const edits = (source, trusted = false) => {
    let s = source.replace(/^v2:/, "");
    let i = 0;
    const bad = () => {
      throw new SyntaxError(`${source} at ${i}`);
    };
    const upTo = (quote) => {
      let out = "";
      for (i++; s[i] !== quote; i++) {
        if (i >= s.length) bad();
        if (s[i] === "\\" && (s[i + 1] === quote || s[i + 1] === "\\")) i++;
        out += s[i];
      }
      i++;
      return out;
    };
    const regex = () => {
      let end = i + 1;
      for (let set = false; s[end] !== "/" || set; end++) {
        if (end >= s.length) bad();
        if (s[end] === "\\") end++;
        else if (s[end] === "[") set = true;
        else if (s[end] === "]") set = false;
      }
      const flags = /^[a-z]*/.exec(s.slice(end + 1))[0];
      const re = new RegExp(s.slice(i + 1, end), flags.replace(/[gy]/g, ""));
      i = end + 1 + flags.length;
      return re;
    };
    const steps = () => {
      const list = [];
      if (s[i] === "$") i++;
      for (;;) {
        if (s[i] === ".") {
          const deep = s[i + 1] === ".";
          i += deep ? 2 : 1;
          if (s[i] === "*") {
            i++;
            list.push({ deep, any: true });
          } else if (s[i] === "/") list.push({ deep, re: regex() });
          else if (s[i] === '"' || s[i] === "'") list.push({ deep, name: upTo(s[i]) });
          else if (s[i] === "[" && deep) list.push({ deep, any: true });
          else {
            const m = /^[^\s.[\]=!<>^$*+&|]+/.exec(s.slice(i));
            if (!m) bad();
            i += m[0].length;
            list.push({ deep, name: m[0] });
          }
        } else if (s[i] === "[" && s[i + 1] === "?") {
          i += 2;
          list.push({ test: either() });
          if (s[i++] !== "]") bad();
        } else if (s[i] === "[") {
          i++;
          if (s[i] === '"' || s[i] === "'") list.push({ name: upTo(s[i]) });
          else {
            const m = /^(\*|-?\d+)/.exec(s.slice(i));
            if (!m) bad();
            i += m[0].length;
            list.push(m[0] === "*" ? { any: true } : { name: m[0] });
          }
          if (s[i++] !== "]") bad();
        } else return list;
      }
    };
    const either = () => {
      let left = both();
      while (s.startsWith("||", i)) {
        i += 2;
        const [a, b] = [left, both()];
        left = (v) => a(v) || b(v);
      }
      return left;
    };
    const both = () => {
      let left = one();
      while (s.startsWith("&&", i)) {
        i += 2;
        const [a, b] = [left, one()];
        left = (v) => a(v) && b(v);
      }
      return left;
    };
    const one = () => {
      const not = s[i] === "!";
      if (not) i++;
      const path = steps();
      if (!path.length && s[i] !== "=" && s[i] !== "^") bad();
      const op = /^(==|!=|<=|>=|\^=|\$=|\*=|<|>|=(?=\/))/.exec(s.slice(i))?.[0];
      let fits = () => true;
      if (op) {
        i += op.length;
        let v;
        if (op === "=") v = regex();
        else if (s[i] === '"' || s[i] === "'") v = upTo(s[i]);
        else {
          const m = /^[^\]&|]+/.exec(s.slice(i));
          if (!m) bad();
          i += m[0].length;
          v = parse(m[0]);
        }
        fits = {
          "=": (x) => (typeof x === "string" || typeof x === "number") && v.test(x),
          "==": (x) => x === v,
          "!=": (x) => x !== v,
          "<": (x) => x < v,
          "<=": (x) => x <= v,
          ">": (x) => x > v,
          ">=": (x) => x >= v,
          "^=": (x) => String(x).startsWith(v),
          "$=": (x) => String(x).endsWith(v),
          "*=": (x) => String(x).includes(v),
        }[op];
      }
      return (at) => walk(at, path).some(([o, k]) => fits(o[k])) !== not;
    };
    /// Every place `path` leads to from `root`: [object, name].
    const walk = (root, path) => {
      let at = [[{ $: root }, "$"]];
      for (const step of path) {
        const next = [];
        const children = (o) => {
          for (const k of Object.keys(o))
            if (step.any || (step.re ? step.re.test(k) : k === step.name)) next.push([o, k]);
        };
        const deeper = (o, seen) => {
          if (!isObject(o) || seen.has(o)) return;
          seen.add(o);
          children(o);
          for (const k of Object.keys(o)) deeper(o[k], seen);
        };
        for (const [o, k] of at) {
          const v = o[k];
          if (step.test) {
            if (isObject(v) && step.test(v)) next.push([o, k]);
          } else if (!isObject(v)) continue;
          else if (step.deep) deeper(v, new Set());
          else if (step.any || step.re) children(v);
          else {
            const name = Array.isArray(v) && +step.name < 0 ? String(v.length + +step.name) : step.name;
            if (has(v, name)) next.push([v, name]);
          }
        }
        at = next;
        if (!at.length) break;
      }
      return at;
    };
    const path = steps();
    let change = null;
    const tail = s.slice(i);
    if (tail) {
      if (!trusted) bad();
      const repl = /^=repl\((.+)\)$/s.exec(tail);
      if (repl) {
        const { regex: re, replacement } = parse(repl[1]);
        const from = toRegex(re.startsWith("/") ? re : `/${re}/`);
        change = (o, k) => typeof o[k] === "string" && (o[k] = o[k].replace(from, replacement));
      } else if (tail.startsWith("+=")) {
        const v = parse(tail.slice(2));
        change = (o, k) => {
          if (Array.isArray(o[k])) o[k].push(...[v].flat());
          else if (isObject(o[k]) && isObject(v)) Object.assign(o[k], structuredClone(v));
          else o[k] = v;
        };
      } else if (tail[0] === "=") {
        const v = parse(tail.slice(1).replace(/^'(.*)'$/s, '"$1"'));
        change = (o, k) => (o[k] = isObject(v) ? structuredClone(v) : v);
      } else bad();
    }
    /// Is there anything to do in `root`?
    const wanted = (root) => walk(root, path).length > 0;
    /// Do it; the root may be another then. Nothing to do: `undefined`.
    const edit = (root) => {
      if (!isObject(root)) return undefined;
      const at = walk(root, path);
      if (!at.length) return undefined;
      let top = root;
      for (const [o, k] of at.reverse()) {
        if (change) {
          change(o, k);
          if (o !== root && k === "$" && has(o, "$") && Object.keys(o).length === 1) top = o.$;
        } else if (k === "$" && Object.keys(o).length === 1 && o.$ === root) top = {};
        else if (Array.isArray(o)) o.splice(k, 1);
        else delete o[k];
      }
      return top;
    };
    return { edit, wanted };
  };
  /// The same for JSON as text; `lines`: one value a line.
  const editText = (f, lines) => (s) => {
    const each = (t) => {
      if (!/[{[]/.test(t)) return t;
      try {
        const v = f(parse(t));
        return v === undefined ? t : stringify(v);
      } catch {
        return t;
      }
    };
    return lines ? s.split(/\r?\n/).map(each).join("\n") : each(s);
  };
  /// …and wherever the page has JSON read.
  const onParse = (f, fits = () => true) => {
    wrap("JSON.parse", (call) => {
      const v = call.go();
      return isObject(v) && fits(call.args[0]) ? (f(v) ?? v) : v;
    });
  };
  const onJson = (f) =>
    wrap("Response.prototype.json", (call) =>
      call.go().then((v) => (isObject(v) ? (f(v) ?? v) : v)),
    );

  // ---- cookies and what a site keeps

  const cookie = (name, value, { path = "/", expires, domain } = {}) => {
    if (/[=;\s]/.test(name)) return false;
    const now = document.cookie.split(/;\s*/).find((c) => c.startsWith(name + "="));
    if (now === `${name}=${value}`) return false;
    let s = `${name}=${value}; path=${path || "/"}`;
    if (domain) s += `; domain=${domain}`;
    if (expires) s += `; expires=${expires}`;
    if (/^__(secure|host)-/i.test(name) || location.protocol === "https:") s += "; Secure";
    document.cookie = s;
    return true;
  };
  const FINE = /^(accept(ed)?|allow(ed)?|all|approved|checked|closed?|complete|confirmed|consent(ed)?|dec?lined?|deny|denied|disabled?|dismiss(ed)?|enabled?|essential|false|f|hidden?|necessary|never|no|none|not_?needed|off|ok|on|open|opt_?(in|out)|read|refused?|rejected?|required|seen|set|shown?|true|t|understood|visited|y|yes|\{\}|\[\]|""|''|-?\d{1,5}|)$/i;
  const keep = (where, key, raw, trusted) => {
    const at = self[where];
    if (raw === "$remove$") {
      const re = toRegex(key, "", true);
      for (const k of Object.keys(at)) if (re.test(k)) at.removeItem(k);
      return;
    }
    if (!trusted && !FINE.test(raw)) return;
    const v = trusted ? filled(raw) : raw === '""' || raw === "''" ? "" : raw;
    if (at.getItem(key) !== v) at.setItem(key, v);
  };

  return (kit.made = {
    about, all, along, apply, asked, body, cookie, defineProperty, edits, editText, filled, FINE,
    getOwnPropertyDescriptor, has, holder, isObject, keep, later, noop, onChange, onFetch, onJson,
    onParse, onXhr, options, parse, pattern, prunes, reply, stack, stop, stringify, toRegex, value,
    watch, when, wrap, Response, codeOf,
  });
}

// ---- values the page reads ------------------------------------------------------

//# set-constant set
function setConstant(path = "", raw = "", ...rest) {
  constant(path, kit().value(raw), rest);
}

//# trusted-set-constant! trusted-set!
function trustedSetConstant(path = "", raw = "", ...rest) {
  constant(path, kit().value(raw, true), rest);
}

//# constant.fn
function constant(path, found, rest) {
  const { along, watch, when, options } = kit();
  if (!path || !found) return;
  const [want] = found;
  // Not what the list took it for: hands off.
  const other = (v) => v !== undefined && v !== null && want !== undefined && want !== null && typeof v !== typeof want;
  const start = () =>
    along(self, path, (at, name) => {
      let there = at[name];
      let off = other(there);
      if (off) return;
      watch(at, name, {
        get: () => (off ? there : want),
        set: (v) => {
          off = other(v);
          there = v;
        },
      });
    });
  when(options(rest).runAt, start);
}

// ---- ending a script ----------------------------------------------------------------

//# abort-on-property-read aopr
function abortOnPropertyRead(path = "") {
  const { along, watch, stop } = kit();
  if (path) along(self, path, (at, name) => watch(at, name, { get: stop, set() {} }));
}

//# abort-on-property-write aopw
function abortOnPropertyWrite(path = "") {
  const { along, defineProperty, stop } = kit();
  if (!path) return;
  along(self, path, (at, name) => {
    delete at[name];
    defineProperty(at, name, { set: stop, configurable: true });
  });
}

//# abort-current-script acs abort-current-inline-script acis
function abortCurrentScript(path = "", needle = "", where = "") {
  const { holder, getOwnPropertyDescriptor, defineProperty, toRegex, stop, apply } = kit();
  const found = path && holder(path);
  if (!found) return;
  const [at, name] = found;
  const [text, from] = [toRegex(needle), toRegex(where)];
  const mine = document.currentScript;
  let d = getOwnPropertyDescriptor(at, name);
  let there = at[name];
  if (d && !d.configurable) return;
  const check = () => {
    const s = document.currentScript;
    if (!(s instanceof HTMLScriptElement) || s === mine) return;
    if (where !== "" && !from.test(s.src)) return;
    let code = s.textContent;
    const data = /^data:[^,]*?(;base64)?,(.*)$/s.exec(s.src);
    if (data) {
      try {
        code = data[1] ? atob(data[2]) : decodeURIComponent(data[2]);
      } catch {}
    }
    if (text.test(code) || (needle === "" && s.src)) stop();
  };
  defineProperty(at, name, {
    configurable: true,
    enumerable: d ? d.enumerable : true,
    get() {
      check();
      return d?.get ? apply(d.get, this, []) : there;
    },
    set(v) {
      check();
      d?.set ? apply(d.set, this, [v]) : (there = v);
    },
  });
}

//# abort-on-stack-trace aost
function abortOnStackTrace(path = "", needle = "") {
  const { along, getOwnPropertyDescriptor, defineProperty, pattern, stack, stop, apply } = kit();
  if (!path) return;
  const p = pattern(needle);
  along(self, path, (at, name) => {
    const d = getOwnPropertyDescriptor(at, name);
    let there = at[name];
    if (d && !d.configurable) return;
    const check = () => p.fits(stack()) && stop();
    defineProperty(at, name, {
      configurable: true,
      enumerable: d ? d.enumerable : true,
      get() {
        check();
        return d?.get ? apply(d.get, this, []) : there;
      },
      set(v) {
        check();
        d?.set ? apply(d.set, this, [v]) : (there = v);
      },
    });
  });
}

//# noeval silent-noeval
function noEval() {
  kit().wrap("eval", () => undefined);
}

//# noeval-if prevent-eval-if
function noEvalIf(needle = "") {
  const { wrap, pattern } = kit();
  const p = pattern(needle);
  wrap("eval", (call) => (p.fits(String(call.args[0])) ? undefined : call.go()));
}

// ---- timers and events ------------------------------------------------------------

//# no-setTimeout-if nostif prevent-setTimeout setTimeout-defuser
function noSetTimeoutIf(needle = "", delay = "") {
  noTimer("setTimeout", needle, delay);
}

//# no-setInterval-if nosiif prevent-setInterval setInterval-defuser
function noSetIntervalIf(needle = "", delay = "") {
  noTimer("setInterval", needle, delay);
}

//# no-requestAnimationFrame-if norafif prevent-requestAnimationFrame
function noRequestAnimationFrameIf(needle = "") {
  noTimer("requestAnimationFrame", needle, "");
}

//# noTimer.fn
function noTimer(which, needle, delay) {
  const { wrap, pattern, noop } = kit();
  if (needle === "" && delay === "") return;
  const code = pattern(needle);
  const not = delay.startsWith("!");
  const range = (not ? delay.slice(1) : delay).split("-").map((n) => parseInt(n, 10));
  wrap(which, (call) => {
    const [f, ms] = call.args;
    const [from, to = from] = range;
    const time = Number.isNaN(from) || (Math.trunc(+ms || 0) >= from && Math.trunc(+ms || 0) <= to) !== not;
    if (time && code.fits(String(f))) call.args[0] = noop;
    return call.go();
  });
}

//# nano-setTimeout-booster nano-stb adjust-setTimeout
function nanoSetTimeoutBooster(needle = "", delay = "", factor = "") {
  nanoTimer("setTimeout", needle, delay, factor);
}

//# nano-setInterval-booster nano-sib adjust-setInterval
function nanoSetIntervalBooster(needle = "", delay = "", factor = "") {
  nanoTimer("setInterval", needle, delay, factor);
}

//# nanoTimer.fn
function nanoTimer(which, needle, delay, factor) {
  const { wrap, pattern } = kit();
  const code = pattern(needle);
  const ms = delay === "*" ? null : parseInt(delay, 10) || 1000;
  const f = parseFloat(factor);
  const by = Number.isNaN(f) || !Number.isFinite(f) ? 0.05 : Math.min(Math.max(f, 0.001), 50);
  wrap(which, (call) => {
    if ((ms === null || ms === +call.args[1]) && code.fits(String(call.args[0]))) call.args[1] *= by;
    return call.go();
  });
}

//# addEventListener-defuser aeld prevent-addEventListener
function addEventListenerDefuser(type = "", needle = "", ...rest) {
  const { wrap, pattern, options, when } = kit();
  const [t, code] = [pattern(type), pattern(needle)];
  const { elements, runAt = "loading" } = options(rest);
  if (t.any && code.any && !elements) return;
  const on = (target) => {
    if (!elements) return true;
    if (elements === "window") return target === self;
    if (elements === "document") return target === document;
    return target instanceof Element && target.matches(elements);
  };
  const start = () =>
    wrap("EventTarget.prototype.addEventListener", (call) => {
      const [name, f] = call.args;
      let hit = false;
      try {
        const text = typeof f === "function" ? String(f) : String(f?.handleEvent ?? f);
        hit = t.fits(String(name)) && code.fits(text) && on(call.self ?? self);
      } catch {}
      return hit ? undefined : call.go();
    });
  when(runAt, start);
}

// ---- windows and links ------------------------------------------------------------------

//# no-window-open-if nowoif prevent-window-open window.open-defuser
function noWindowOpenIf(needle = "", delay = "", decoy = "") {
  const { wrap, toRegex, later, noop } = kit();
  let not = false;
  if (needle === "0" || needle === "1") {
    // (How it was written once: 0 turned the next argument round.)
    not = needle === "0";
    [needle, delay] = [delay, ""];
  } else if (needle.startsWith("!")) {
    not = true;
    needle = needle.slice(1);
  }
  const re = toRegex(needle);
  const secs = parseInt(delay, 10);
  wrap("open", (call) => {
    if (re.test(call.args.join(" ")) === not) return call.go();
    if (Number.isNaN(secs)) return null;
    // Something that looks like a window that opened.
    const e = document.createElement(decoy === "obj" ? "object" : "iframe");
    e[decoy === "obj" ? "data" : "src"] = call.args[0];
    e.style.setProperty("height", "1px", "important");
    e.style.setProperty("width", "1px", "important");
    e.style.setProperty("position", "fixed", "important");
    e.style.setProperty("top", "-1px", "important");
    document.body?.appendChild(e);
    later(() => e.remove(), secs * 1000);
    const w = e.contentWindow;
    if (w && typeof w === "object") {
      Object.defineProperty(w, "closed", { value: false });
      return w;
    }
    return new Proxy(self, { get: (o, k) => (k === "closed" ? false : typeof o[k] === "function" ? noop : o[k]), set: () => true });
  });
}

//# disable-newtab-links
function disableNewtabLinks() {
  document.addEventListener("click", (e) => {
    for (let n = e.target; n; n = n.parentNode)
      if (n.localName === "a" && n.hasAttribute("target")) {
        e.stopPropagation();
        e.preventDefault();
        return;
      }
  }, { capture: true });
}

//# window-close-if close-window
function closeWindow(needle = "") {
  const { pattern } = kit();
  if (pattern(needle).fits(location.pathname + location.search)) window.close();
}

//# window.name-defuser
function windowNameDefuser() {
  if (self === top) self.name = "";
}

//# alert-buster
function alertBuster() {
  self.alert = () => {};
}

//# refresh-defuser prevent-refresh
function refreshDefuser(delay = "") {
  const { when, later } = kit();
  when("interactive", () => {
    const m = document.querySelector('meta[http-equiv="refresh" i][content]');
    if (!m) return;
    const secs = delay === "" ? parseFloat(m.content) || 0 : parseFloat(delay) || 0;
    later(() => window.stop(), Math.max(secs * 1000 - 100, 0));
  });
}

//# href-sanitizer
function hrefSanitizer(selector = "", source = "") {
  const { all, onChange, when } = kit();
  if (!selector) return;
  const steps = source.split(/\s+(?=[-+])/);
  const from = steps.shift() || "text";
  const good = (s) => {
    try {
      const u = new URL(s, location.href);
      return /^https?:$/.test(u.protocol) ? u.href : "";
    } catch {
      return "";
    }
  };
  const read = (a) => {
    let s = "";
    if (/^\[.+\]$/.test(from)) s = a.getAttribute(from.slice(1, -1)) ?? "";
    else if (from === "text") s = a.textContent.replace(/^[^\x21-\x7e]+|[^\x21-\x7e]+$/g, "");
    else if (from.startsWith("?")) {
      s = a.href;
      for (const name of from.slice(1).split("?")) {
        try {
          s = new URL(s, location.href).searchParams.get(name) ?? "";
        } catch {
          return "";
        }
      }
    }
    for (const step of steps) {
      if (step === "-base64") {
        try {
          s = atob(s);
        } catch {
          return "";
        }
      } else if (step === "+https") s = s.replace(/^(http:\/\/|\/\/)?(?!https:)/, "https://");
    }
    return s && !/\s/.test(s) ? good(s) : "";
  };
  when("interactive", () =>
    onChange(() => {
      for (const a of all(selector)) {
        if (a.localName !== "a") continue;
        const to = read(a);
        if (!to || to === a.href) continue;
        a.setAttribute("href", to);
        if (a.hasAttribute("ping")) a.removeAttribute("ping");
      }
    }, true),
  );
}

// ---- requests ---------------------------------------------------------------------------

//# no-fetch-if prevent-fetch
function noFetchIf(needle = "", answer = "", type = "") {
  noFetch(needle, kit().body(answer), type);
}

//# trusted-prevent-fetch!
function trustedPreventFetch(needle = "", answer = "", type = "") {
  noFetch(needle, kit().body(answer, true), type);
}

//# noFetch.fn
function noFetch(needle, body, type) {
  const { wrap, about, asked, defineProperty, Response } = kit();
  if (!needle) return;
  const fits = about(needle);
  wrap("fetch", (call) => {
    let what;
    try {
      what = asked(call.args);
    } catch {
      return call.go();
    }
    if (!fits(what)) return call.go();
    const r = new Response(body, { statusText: "OK", headers: { "Content-Length": String(body.length) } });
    defineProperty(r, "url", { value: what.url });
    let named = {};
    try {
      named = JSON.parse(type);
    } catch {
      if (type) named = { type };
    }
    for (const k of ["ok", "status", "statusText", "type", "url"]) if (k in named) defineProperty(r, k, { value: named[k] });
    return Promise.resolve(r);
  });
}

//# no-xhr-if prevent-xhr
function noXhrIf(needle = "", answer = "") {
  noXhr(needle, kit().body(answer));
}

//# trusted-prevent-xhr!
function trustedPreventXhr(needle = "", answer = "") {
  noXhr(needle, kit().body(answer, true));
}

//# noXhr.fn
function noXhr(needle, body) {
  const { about, defineProperty, parse } = kit();
  const Real = self.XMLHttpRequest;
  if (!needle || !Real) return;
  const fits = about(needle);
  const stopped = new WeakMap();
  const said = Real.toString();
  self.XMLHttpRequest = class XMLHttpRequest extends Real {
    static toString() {
      return said;
    }
    open(method, url, ...rest) {
      const what = { method: String(method), url: String(url) };
      stopped.delete(this);
      if (fits(what)) stopped.set(this, new URL(url, document.baseURI).href);
      return super.open(method, url, ...rest);
    }
    send(...args) {
      const url = stopped.get(this);
      if (url === undefined) return super.send(...args);
      const is = (k, value) => defineProperty(this, k, { value, configurable: true });
      const say = (type) => this.dispatchEvent(new (type === "readystatechange" ? Event : ProgressEvent)(type));
      const answer = () => {
        const t = this.responseType;
        if (t === "arraybuffer") return new TextEncoder().encode(body).buffer;
        if (t === "blob") return new Blob([body]);
        if (t === "document") return new DOMParser().parseFromString(body, "text/html");
        if (t === "json") {
          try {
            return parse(body);
          } catch {
            return {};
          }
        }
        return body;
      };
      const step = (state) => {
        is("readyState", state);
        if (state >= 2) {
          is("status", 200);
          is("statusText", "OK");
          is("responseURL", url);
          is("getAllResponseHeaders", () => "");
          is("getResponseHeader", () => null);
        }
        if (state === 4) {
          is("response", answer());
          if (this.responseType === "" || this.responseType === "text") is("responseText", body);
        }
        say("readystatechange");
      };
      const run = () => {
        for (const s of [2, 3, 4]) step(s);
        say("load");
        say("loadend");
      };
      Promise.resolve().then(run);
    }
  };
}

//# json-prune
function jsonPrune(paths = "", needed = "", from = "") {
  const { prunes, onParse, onJson, pattern, stack } = kit();
  const go = prunes(paths, needed);
  const p = pattern(from);
  const f = (v) => {
    if (p.any || p.fits(stack())) go(v);
  };
  onParse(f);
  onJson(f);
}

//# json-prune-fetch-response
function jsonPruneFetchResponse(paths = "", needed = "", ...rest) {
  const { prunes, onFetch, about, editText, options } = kit();
  const go = prunes(paths, needed);
  onFetch(about(options(rest).propsToMatch), editText((v) => (go(v) ? v : undefined)));
}

//# json-prune-xhr-response
function jsonPruneXhrResponse(paths = "", needed = "", ...rest) {
  const { prunes, onXhr, about, editText, options } = kit();
  const go = prunes(paths, needed);
  onXhr(about(options(rest).propsToMatch), editText((v) => (go(v) ? v : undefined)));
}

//# json-edit
function jsonEdit(path = "", ...rest) {
  jsonEditParse(false, path, rest);
}

//# trusted-json-edit!
function trustedJsonEdit(path = "", ...rest) {
  jsonEditParse(true, path, rest);
}

//# jsonEditParse.fn
function jsonEditParse(trusted, path, rest) {
  const { edits, onParse, options, pattern } = kit();
  const { edit } = edits(path, trusted);
  const p = pattern(options(rest).matches);
  onParse(edit, (text) => p.any || p.fits(String(text)));
}

//# json-edit-fetch-response
function jsonEditFetchResponse(path = "", ...rest) {
  jsonEditAnswer("onFetch", false, path, rest);
}

//# trusted-json-edit-fetch-response!
function trustedJsonEditFetchResponse(path = "", ...rest) {
  jsonEditAnswer("onFetch", true, path, rest);
}

//# json-edit-xhr-response
function jsonEditXhrResponse(path = "", ...rest) {
  jsonEditAnswer("onXhr", false, path, rest);
}

//# trusted-json-edit-xhr-response!
function trustedJsonEditXhrResponse(path = "", ...rest) {
  jsonEditAnswer("onXhr", true, path, rest);
}

//# jsonl-edit-fetch-response
function jsonlEditFetchResponse(path = "", ...rest) {
  jsonEditAnswer("onFetch", false, path, rest, true);
}

//# trusted-jsonl-edit-fetch-response!
function trustedJsonlEditFetchResponse(path = "", ...rest) {
  jsonEditAnswer("onFetch", true, path, rest, true);
}

//# jsonl-edit-xhr-response
function jsonlEditXhrResponse(path = "", ...rest) {
  jsonEditAnswer("onXhr", false, path, rest, true);
}

//# trusted-jsonl-edit-xhr-response!
function trustedJsonlEditXhrResponse(path = "", ...rest) {
  jsonEditAnswer("onXhr", true, path, rest, true);
}

//# jsonEditAnswer.fn
function jsonEditAnswer(way, trusted, path, rest, lines = false) {
  const k = kit();
  const { edit } = k.edits(path, trusted);
  k[way](k.about(k.options(rest).propsToMatch), k.editText(edit, lines));
}

//# json-edit-fetch-request
function jsonEditFetchRequest(path = "", ...rest) {
  jsonEditAsked("fetch", false, path, rest);
}

//# trusted-json-edit-fetch-request!
function trustedJsonEditFetchRequest(path = "", ...rest) {
  jsonEditAsked("fetch", true, path, rest);
}

//# json-edit-xhr-request
function jsonEditXhrRequest(path = "", ...rest) {
  jsonEditAsked("xhr", false, path, rest);
}

//# trusted-json-edit-xhr-request!
function trustedJsonEditXhrRequest(path = "", ...rest) {
  jsonEditAsked("xhr", true, path, rest);
}

//# jsonEditAsked.fn
function jsonEditAsked(way, trusted, path, rest) {
  const { edits, editText, about, asked, options, wrap } = kit();
  const change = editText(edits(path, trusted).edit);
  const fits = about(options(rest).propsToMatch);
  if (way === "fetch") {
    wrap("fetch", (call) => {
      const init = call.args[1];
      try {
        if (typeof init?.body === "string" && fits(asked(call.args))) call.args[1] = { ...init, body: change(init.body) };
      } catch {}
      return call.go();
    });
    return;
  }
  const going = new WeakSet();
  wrap("XMLHttpRequest.prototype.open", (call) => {
    const [method, url] = call.args;
    fits({ method: String(method), url: String(url) }) ? going.add(call.self) : going.delete(call.self);
    return call.go();
  });
  wrap("XMLHttpRequest.prototype.send", (call) => {
    if (typeof call.args[0] === "string" && going.has(call.self)) call.args[0] = change(call.args[0]);
    return call.go();
  });
}

//# trusted-replace-fetch-response! trusted-rpfr!
function trustedReplaceFetchResponse(needle = "", other = "", what = "", ...rest) {
  const { onFetch } = kit();
  replaceAnswer(onFetch, needle, other, what, rest);
}

//# trusted-replace-xhr-response!
function trustedReplaceXhrResponse(needle = "", other = "", what = "", ...rest) {
  const { onXhr } = kit();
  replaceAnswer(onXhr, needle, other, what, rest);
}

//# replaceAnswer.fn
function replaceAnswer(way, needle, other, what, rest) {
  const { about, toRegex, pattern, options, filled } = kit();
  if (needle === "") return;
  const re = needle === "*" ? /^.*$/s : toRegex(needle);
  const p = pattern(options(rest).includes);
  way(about(what), (s) => (p.any || p.fits(s) ? s.replace(re, filled(other)) : undefined));
}

//# xml-prune
function xmlPrune(selector = "", needed = "", url = "") {
  const { onFetch, onXhr, about } = kit();
  if (!selector) return;
  const pick = (doc, s) => {
    const path = /^xpath\((.+)\)$/s.exec(s)?.[1];
    if (!path) return [...doc.querySelectorAll(s)];
    const r = doc.evaluate(path, doc, null, XPathResult.UNORDERED_NODE_SNAPSHOT_TYPE, null);
    return Array.from({ length: r.snapshotLength }, (_, i) => r.snapshotItem(i));
  };
  const change = (text) => {
    if (!/^\s*</.test(text)) return undefined;
    const doc = new DOMParser().parseFromString(text, "text/xml");
    if (doc.querySelector("parsererror") || (needed && !pick(doc, needed).length)) return undefined;
    const gone = pick(doc, selector);
    if (!gone.length) return undefined;
    for (const n of gone) n.nodeType === Node.ATTRIBUTE_NODE ? n.ownerElement.removeAttribute(n.nodeName) : n.remove();
    return new XMLSerializer().serializeToString(doc);
  };
  onFetch(about(url), change);
  onXhr(about(url), change);
}

//# m3u-prune
function m3uPrune(needle = "", url = "") {
  const { onFetch, onXhr, about, toRegex } = kit();
  if (!needle) return;
  const whole = /^\/.+\/[a-z]*m[a-z]*$/.test(needle) || /\\n|\\s|\[\\s\\S\]/.test(needle);
  const re = toRegex(needle, whole ? "gms" : "");
  const change = (text) => {
    if (!/^\s*#EXTM3U/.test(text)) return undefined;
    if (whole) return text.replace(re, "");
    // An entry: its lines from `#EXTINF` on, up to its address.
    const [lines, out] = [text.split("\n"), []];
    for (let i = 0; i < lines.length; i++) {
      let end = i;
      if (lines[i].startsWith("#EXTINF")) while (end + 1 < lines.length && lines[end].startsWith("#")) end++;
      const entry = lines.slice(i, end + 1);
      if (!entry.some((l) => re.test(l))) out.push(...entry);
      i = end;
    }
    return out.join("\n");
  };
  onFetch(about(url), change);
  onXhr(about(url), change);
}

// ---- what is given to functions, and what they give ----------------------------------

//# edit-inbound-object
function editInboundObject(path = "", nth = "", query = "") {
  editObject(false, true, path, nth, query);
}

//# trusted-edit-inbound-object!
function trustedEditInboundObject(path = "", nth = "", query = "") {
  editObject(true, true, path, nth, query);
}

//# edit-outbound-object
function editOutboundObject(path = "", query = "") {
  editObject(false, false, path, "", query);
}

//# trusted-edit-outbound-object!
function trustedEditOutboundObject(path = "", query = "") {
  editObject(true, false, path, "", query);
}

//# editObject.fn
function editObject(trusted, inbound, path, nth, query) {
  const { edits, wrap, isObject } = kit();
  if (!path || !query) return;
  const { edit, wanted } = edits(query, trusted);
  // (The page goes on using its own object: change a copy.)
  const other = (v) => {
    if (!isObject(v) || !wanted(v)) return v;
    let copy = v;
    try {
      copy = structuredClone(v);
    } catch {}
    return edit(copy) ?? v;
  };
  wrap(path, (call) => {
    if (!inbound) {
      const v = call.go();
      return v instanceof Promise ? v.then(other) : other(v);
    }
    const n = nth.startsWith("-") ? call.args.length + +nth : +nth;
    if (n >= 0 && n < call.args.length) {
      try {
        call.args[n] = other(call.args[n]);
      } catch {}
    }
    return call.go();
  });
}

//# edit-object-on-setter
function editObjectOnSetter(path = "", query = "") {
  const { edits, along, watch, isObject } = kit();
  const { edit } = edits(query);
  along(self, path, (at, name) => {
    const changed = (v) => (isObject(v) ? (edit(v) ?? v) : v);
    let there = changed(at[name]);
    watch(at, name, { get: () => there, set: (v) => (there = changed(v)) });
  });
}

//# trusted-replace-argument!
function trustedReplaceArgument(path = "", nth = "", raw = "", ...rest) {
  const { wrap, value, toRegex, pattern, options } = kit();
  if (!path || nth === "") return;
  const m = /^repl:\/(.+)(?<!\\)\/(.*)\/([dgimsuvy]*)$/s.exec(raw);
  const found = m ? null : value(raw, true);
  if (!m && !found) return;
  const change = m ? (v) => (typeof v === "string" ? v.replace(new RegExp(m[1], m[3]), m[2]) : v) : () => found[0];
  const { condition } = options(rest);
  const p = condition === undefined ? null : toRegex(condition);
  wrap(path, (call) => {
    if (nth === "this") {
      if (!p || p.test(String(call.self))) call.self = change(call.self);
      return call.go();
    }
    const n = nth.startsWith("-") ? call.args.length + +nth : +nth;
    if (p ? n < call.args.length && p.test(String(call.args[n])) : n >= 0) call.args[n] = change(call.args[n]);
    return call.go();
  });
}

//# trusted-replace-outbound-text!
function trustedReplaceOutboundText(path = "", needle = "", other = "", ...rest) {
  const { wrap, toRegex, options } = kit();
  if (!path) return;
  const re = toRegex(needle);
  const { condition = "", encoding } = options(rest);
  const p = toRegex(condition);
  wrap(path, (call) => {
    const v = call.go();
    if (typeof v !== "string") return v;
    let s = v;
    if (encoding === "base64") {
      try {
        s = atob(v);
      } catch {
        return v;
      }
    }
    if (condition !== "" && !p.test(s)) return v;
    const changed = s.replace(re, other);
    if (changed === s) return v;
    return encoding === "base64" ? btoa(changed) : changed;
  });
}

//# trusted-suppress-native-method!
function trustedSuppressNativeMethod(path = "", signature = "", how = "abort", from = "") {
  const { wrap, pattern, stack, stop, toRegex, stringify, isObject } = kit();
  if (!path) return;
  const p = pattern(from);
  const wants = signature === "" ? [] : signature.split(/\s*\|\s*/).map((s) => {
    if (s === "") return () => true;
    const text = /^"(.*)"$/s.exec(s)?.[1];
    if (text !== undefined) return (v) => v === text;
    if (/^\/.+\/[a-z]*$/s.test(s)) {
      const re = toRegex(s);
      return (v) => re.test(isObject(v) ? stringify(v) : String(v));
    }
    return (v) => String(v) === s;
  });
  wrap(path, (call) => {
    const hit = wants.every((f, i) => i < call.args.length && f(call.args[i]));
    if (!hit || (!p.any && !p.fits(stack()))) return call.go();
    return how === "abort" ? stop() : undefined;
  });
}

//# trusted-override-element-method!
function trustedOverrideElementMethod(path = "", selector = "", how = "") {
  const { wrap, value, stop } = kit();
  if (!path) return;
  wrap(path, (call) => {
    let hit = selector === "";
    try {
      hit ||= call.self.closest(selector) !== null;
    } catch {}
    if (!hit) return call.go();
    if (how === "throw") return stop();
    const found = value(how, true);
    return typeof found?.[0] === "function" ? found[0]() : found?.[0];
  });
}

//# trusted-prevent-dom-bypass!
function trustedPreventDomBypass(path = "", name = "") {
  const { wrap, defineProperty, holder } = kit();
  if (!path) return;
  wrap(path, (call) => {
    const nodes = call.args.filter((n) => n instanceof Node);
    const result = call.go();
    // A new frame's window has everything as it came. The page is to find
    // there what it has here.
    for (const n of nodes) {
      const frames = n.localName === "iframe" ? [n] : n.querySelectorAll ? n.querySelectorAll("iframe") : [];
      for (const f of frames) {
        try {
          const w = f.contentWindow;
          if (!w || w.location.href === undefined) continue;
          if (!name) {
            defineProperty(f, "contentWindow", { value: self });
            continue;
          }
          const names = name.split(".");
          const last = names.pop();
          const there = names.reduce((o, k) => o[k], w);
          const [here] = holder(name);
          there[last] = here[last];
        } catch {}
      }
    }
    return result;
  });
}

// ---- the page's elements ----------------------------------------------------------------

//# nodeText.fn
function nodeText(node, change, { stay, quitAfter, times = 0 } = {}) {
  const { when, later } = kit();
  const name = node.toLowerCase();
  const policy = (() => {
    // (Where a page only takes scripts from a policy.)
    try {
      return self.trustedTypes?.createPolicy("foxlite" + Math.random().toString(36).slice(2), { createScript: (s) => s });
    } catch {
      return null;
    }
  })();
  let left = times;
  const look = (n) => {
    if (n.nodeName.toLowerCase() !== name) return true;
    // (The scripts this runs in.)
    if (n === document.currentScript) return true;
    const before = n.textContent;
    const after = change(before);
    if (after === undefined || after === before) return true;
    n.textContent = policy && name === "script" ? policy.createScript(after) : after;
    return !(times && --left === 0);
  };
  const o = new MutationObserver((list) => {
    for (const m of list) for (const n of m.addedNodes) if (!look(n)) return o.disconnect();
  });
  o.observe(document, { childList: true, subtree: true });
  if (document.documentElement) {
    const walk = document.createTreeWalker(document.documentElement, name === "#text" ? NodeFilter.SHOW_TEXT : name === "#comment" ? NodeFilter.SHOW_COMMENT : NodeFilter.SHOW_ELEMENT);
    for (let n = walk.currentNode; n; n = walk.nextNode()) if (!look(n)) return o.disconnect();
  }
  if (stay) return;
  when("interactive", () => later(() => o.disconnect(), +quitAfter || 0));
}

//# remove-node-text rmnt
function removeNodeText(node = "", needle = "", ...rest) {
  const { pattern, options } = kit();
  const o = options(rest);
  const [p, not, too] = [pattern(needle), o.excludes && pattern(o.excludes), o.condition && pattern(o.condition)];
  if (!node || !needle) return;
  nodeText(node, (s) => (s && p.fits(s) && !not?.fits(s) && (!too || too.fits(s)) ? "" : undefined), { ...o, times: +o.sedCount || 0 });
}

//# replace-node-text! rpnt! trusted-replace-node-text! trusted-rpnt!
function replaceNodeText(node = "", needle = "", other = "", ...rest) {
  const { pattern, toRegex, options, filled } = kit();
  const o = options(rest);
  if (!node || needle === "") return;
  const re = toRegex(needle);
  const [yes, not, too] = [o.includes, o.excludes, o.condition].map((s) => s && pattern(s));
  nodeText(node, (s) => {
    if (!s || (yes && !yes.fits(s)) || not?.fits(s) || (too && !too.fits(s))) return undefined;
    re.lastIndex = 0;
    if (!re.test(s)) return undefined;
    re.lastIndex = 0;
    return s.replace(re, filled(other));
  }, { ...o, times: +o.sedCount || 0 });
}

//# remove-attr ra
function removeAttr(names = "", selector = "", how = "") {
  const { all, onChange, when } = kit();
  const list = names.split(/\s*\|\s*/).filter(Boolean);
  if (!list.length) return;
  const at = selector || list.map((n) => `[${n}]`).join(",");
  const go = () => {
    for (const e of all(at)) for (const n of list) if (e.hasAttribute(n)) e.removeAttribute(n);
  };
  const stay = /\bstay\b/.test(how);
  when(/\bcomplete\b/.test(how) ? "complete" : /\basap\b/.test(how) ? "loading" : "interactive", () => (stay ? onChange(go, true) : go()));
}

//# remove-class rc
function removeClass(names = "", selector = "", how = "") {
  const { all, onChange, when } = kit();
  const list = names.split(/\s*\|\s*/).filter(Boolean);
  if (!list.length) return;
  const at = selector || list.map((n) => "." + CSS.escape(n)).join(",");
  const go = () => {
    for (const e of all(at)) e.classList.remove(...list);
  };
  const stay = /\bstay\b/.test(how);
  when(/\bcomplete\b/.test(how) ? "complete" : /\basap\b/.test(how) ? "loading" : "interactive", () => (stay ? onChange(go, true) : go()));
}

//# set-attr
function setAttr(selector = "", name = "", raw = "", ...rest) {
  if (/^\[.+\]$/.test(raw) || /^(true|false|-?\d{1,5}|)$/.test(raw)) setAttrTo(selector, name, raw, rest);
}

//# trusted-set-attr!
function trustedSetAttr(selector = "", name = "", raw = "", ...rest) {
  setAttrTo(selector, name, raw, rest);
}

//# setAttrTo.fn
function setAttrTo(selector, name, raw, rest) {
  const { all, onChange, when, filled } = kit();
  if (!selector || !name || /^on/i.test(name)) return;
  const from = /^\[(.+)\]$/.exec(raw)?.[1];
  const go = () => {
    for (const e of all(selector)) {
      const v = from ? e.getAttribute(from) : filled(raw);
      if (v === null || e.getAttribute(name) === v || /^\s*javascript:/i.test(v)) continue;
      e.setAttribute(name, v);
    }
  };
  when(rest[0] || "interactive", () => onChange(go, true));
}

//# prevent-innerHTML
function preventInnerHTML(selector = "", needle = "") {
  const { pattern, getOwnPropertyDescriptor, defineProperty, apply } = kit();
  const p = pattern(needle);
  const d = getOwnPropertyDescriptor(Element.prototype, "innerHTML");
  defineProperty(Element.prototype, "innerHTML", {
    ...d,
    set(v) {
      let hit = false;
      try {
        hit = (!selector || this.matches(selector)) && p.fits(String(v));
      } catch {}
      if (!hit) apply(d.set, this, [v]);
    },
  });
}

//# trusted-create-html!
function trustedCreateHtml(parent = "", html = "", ms = "") {
  const { when, later, all } = kit();
  if (!parent || !html) return;
  when("interactive", () => {
    const nodes = [...new DOMParser().parseFromString(html, "text/html").body.childNodes];
    const go = () => {
      const [at] = all(parent);
      if (at) at.append(...nodes);
      return at;
    };
    if (!go()) {
      const o = new MutationObserver(() => go() && o.disconnect());
      o.observe(document, { childList: true, subtree: true });
    }
    if (+ms) later(() => nodes.forEach((n) => n.remove()), +ms);
  });
}

//# spoof-css
function spoofCss(selector = "", ...rest) {
  const { wrap, options, defineProperty } = kit();
  if (!selector) return;
  const says = options(rest.join(",").split(/\s*,\s*/).length === rest.length ? rest : rest.flatMap((s) => s.split(/\s*,\s*/)));
  const camel = (s) => s.replace(/-([a-z])/g, (_, c) => c.toUpperCase());
  const props = new Map();
  for (const [k, v] of Object.entries(says)) props.set(k, v).set(camel(k), v);
  const hit = (e) => {
    try {
      return e.matches(selector);
    } catch {
      return false;
    }
  };
  wrap("getComputedStyle", (call) => {
    const real = call.go();
    if (!hit(call.args[0])) return real;
    return new Proxy(real, {
      get(o, k) {
        if (k === "getPropertyValue") return (name) => props.get(name) ?? o.getPropertyValue(name);
        if (props.has(k)) return props.get(k);
        const v = o[k];
        return typeof v === "function" ? v.bind(o) : v;
      },
    });
  });
  const size = (k) => (props.has(k) ? parseFloat(props.get(k)) : undefined);
  if (size("width") === undefined && size("height") === undefined) return;
  wrap("Element.prototype.getBoundingClientRect", (call) => {
    const r = call.go();
    if (!hit(call.self)) return r;
    const copy = new DOMRect(r.x, r.y, size("width") ?? r.width, size("height") ?? r.height);
    defineProperty(copy, "toJSON", { value: r.toJSON });
    return copy;
  });
}

//# trusted-click-element!
function trustedClickElement(selectors = "", only = "", delay = "") {
  const { pattern, later } = kit();
  // Every one of `cookie:x`, `!cookie:x`, `localStorage:x` has to be so.
  const cookies = document.cookie.split(/;\s*/);
  for (const c of only.split(/,\s*(?=!?(?:cookie|localStorage)(?:Name|Key)?:)/)) {
    const m = /^(!?)(cookie|localStorage)(?:Name|Key)?:(.+)$/s.exec(c.trim());
    if (!m) continue;
    const p = pattern(m[3]);
    let kept = cookies;
    try {
      if (m[2] === "localStorage") kept = Object.keys(localStorage);
    } catch {
      return;
    }
    if (kept.some((k) => p.fits(k)) === (m[1] === "!")) return;
  }
  // Split at the commas between selectors, not at those in them.
  const steps = [];
  let [depth, quote, from] = [0, "", 0];
  for (let i = 0; i <= selectors.length; i++) {
    const c = selectors[i];
    if (quote) {
      if (c === quote) quote = "";
    } else if (c === '"' || c === "'") quote = c;
    else if (c === "(" || c === "[") depth++;
    else if (c === ")" || c === "]") depth--;
    if (c === undefined || (c === "," && !depth && !quote)) {
      steps.push(selectors.slice(from, i).trim());
      from = i + 1;
    }
  }
  const shown = (e) => {
    try {
      return !e.checkVisibility || e.checkVisibility();
    } catch {
      return true;
    }
  };
  const find = (s) => {
    let roots = [document];
    for (const part of s.split(" >>> ")) {
      const next = [];
      for (const r of roots) {
        try {
          next.push(...(r.shadowRoot ?? r).querySelectorAll(part));
        } catch {}
      }
      roots = next;
    }
    return roots.find(shown);
  };
  const end = Date.now() + 15000 + (+delay || 0);
  const next = () => {
    const s = steps[0];
    if (s === undefined) return;
    if (/^\d+$/.test(s)) {
      steps.shift();
      return void later(next, +s);
    }
    const e = find(s);
    if (e) {
      e.click();
      steps.shift();
      return void later(next, 30);
    }
    if (Date.now() < end) later(next, 150);
  };
  const start = () => later(next, +delay || 0);
  document.readyState === "loading" ? document.addEventListener("DOMContentLoaded", start, { once: true }) : start();
}

// ---- cookies and storage --------------------------------------------------------------------

//# set-cookie
function setCookie(name = "", value = "", path = "") {
  const { cookie, FINE } = kit();
  if (name && FINE.test(value)) cookie(name, encodeURIComponent(value), { path });
}

//# set-cookie-reload
function setCookieReload(name = "", value = "", path = "") {
  const { cookie, FINE } = kit();
  if (name && FINE.test(value) && cookie(name, encodeURIComponent(value), { path }) && document.cookie.includes(`${name}=`)) location.reload();
}

//# trusted-set-cookie!
function trustedSetCookie(name = "", value = "", secs = "", path = "", ...rest) {
  trustedCookie(name, value, secs, path, rest, false);
}

//# trusted-set-cookie-reload!
function trustedSetCookieReload(name = "", value = "", secs = "", path = "", ...rest) {
  trustedCookie(name, value, secs, path, rest, true);
}

//# trustedCookie.fn
function trustedCookie(name, value, secs, path, rest, reload) {
  const { cookie, filled, options } = kit();
  if (!name) return;
  const YEAR = 365 * 24 * 3600;
  const n = secs === "1day" ? 86400 : secs === "1year" ? YEAR : parseInt(secs, 10);
  const expires = Number.isNaN(n) ? undefined : new Date(Date.now() + n * 1000).toUTCString();
  const o = options(rest);
  if (o.dontOverwrite && document.cookie.split(/;\s*/).some((c) => c.startsWith(name + "="))) return;
  const set = cookie(name, filled(value), { path, expires, domain: o.domain });
  if (set && (reload || o.reload) && document.cookie.includes(`${name}=`)) location.reload();
}

//# remove-cookie cookie-remover
function removeCookie(needle = "", when = "") {
  const { toRegex } = kit();
  const re = toRegex(needle);
  const go = () => {
    for (const c of document.cookie.split(/;\s*/)) {
      const name = c.split("=")[0].trim();
      if (!name || !re.test(name)) continue;
      const gone = `${name}=; expires=Thu, 01 Jan 1970 00:00:00 GMT`;
      const host = location.hostname.split(".");
      for (const path of ["", "; path=/"]) {
        document.cookie = gone + path;
        for (let i = 0; i < host.length - 1; i++) {
          document.cookie = `${gone}${path}; domain=${host.slice(i).join(".")}`;
          document.cookie = `${gone}${path}; domain=.${host.slice(i).join(".")}`;
        }
      }
    }
  };
  go();
  addEventListener("beforeunload", go);
  for (const e of when.split(/\s+/)) if (e === "scroll" || e === "keydown") document.addEventListener(e, go, { passive: true });
}

//# set-local-storage-item
function setLocalStorageItem(key = "", value = "") {
  kit().keep("localStorage", key, value, false);
}

//# trusted-set-local-storage-item!
function trustedSetLocalStorageItem(key = "", value = "") {
  kit().keep("localStorage", key, value, true);
}

//# set-session-storage-item
function setSessionStorageItem(key = "", value = "") {
  kit().keep("sessionStorage", key, value, false);
}

//# trusted-set-session-storage-item!
function trustedSetSessionStorageItem(key = "", value = "") {
  kit().keep("sessionStorage", key, value, true);
}

// ---- known scripts --------------------------------------------------------------------------

//# nowebrtc
function noWebRtc() {
  const { noop } = kit();
  const Real = self.RTCPeerConnection;
  if (!Real) return;
  const Fake = function () {};
  for (const k of ["close", "createDataChannel", "createOffer", "setRemoteDescription", "setLocalDescription", "addIceCandidate"]) Fake.prototype[k] = noop;
  Fake.prototype.addEventListener = noop;
  self.RTCPeerConnection = Fake;
  if (self.webkitRTCPeerConnection) self.webkitRTCPeerConnection = Fake;
}

//# nobab bab-defuser
function noBab() {
  const { wrap, noop, defineProperty } = kit();
  // BlockAdBlock comes packed in an `eval`.
  const marks = [/\.bab_elementid.?=/, /babasbm/, /typeof\s+blockadblock/i, /getItem\('babn'\)/, /getElementById/, /String\.fromCharCode/, /DOMContentLoaded.+?\.charAt/];
  wrap("eval", (call) => {
    const s = call.args[0];
    if (typeof s !== "string" || marks.filter((re) => re.test(s)).length < 3) return call.go();
    document.body?.style.removeProperty("visibility");
    return undefined;
  });
  wrap("setTimeout", (call) => {
    if (/\.bab_elementid.?=/.test(String(call.args[0]))) call.args[0] = noop;
    return call.go();
  });
  defineProperty(self, "bab", { get: () => undefined, set() {}, configurable: true });
}

//# nofab fuckadblock.js-3.2.0
function noFab() {
  const { defineProperty, noop } = kit();
  const Fab = function () {};
  Object.assign(Fab.prototype, {
    check: () => false,
    clearEvent: noop,
    emitEvent: noop,
    on(found, f) {
      if (!found) f();
      return this;
    },
    onDetected() {
      return this;
    },
    onNotDetected(f) {
      f();
      return this;
    },
    setOption: noop,
    options: { set: noop, get: noop },
  });
  const one = new Fab();
  for (const [name, value] of [["FuckAdBlock", Fab], ["BlockAdBlock", Fab], ["SniffAdBlock", Fab], ["fuckAdBlock", one], ["blockAdBlock", one], ["sniffAdBlock", one]])
    if (!(name in self)) defineProperty(self, name, { get: () => value, set() {} });
}

//# popads-dummy popads.net
function popadsDummy() {
  const { defineProperty } = kit();
  for (const name of ["PopAds", "popns"]) {
    delete self[name];
    defineProperty(self, name, { value: {}, writable: false });
  }
}

// ---- YouTube ----------------------------------------------------------------------------

//# foxlite-video-ads
function foxliteVideoAds() {
  // The filters keep ads out of what YouTube's pages are told to play. That
  // leaves two things. Its server holds a video back for as long as the ad
  // would have taken, and an ad may play all the same. Either way the video is
  // asked for again, once, the way YouTube's own previews are: they have no
  // ads. An ad that plays even then is over at once.
  const { wrap, onFetch, onXhr, about, editText, later } = kit();
  const EVERY = 100;
  const watching = /^(www|m)\.youtube\.com$/.test(location.hostname) && self === top;
  const again = new Set(); // asked for twice already
  let asked = ""; // …which is on its way
  let before = null; // what the page knew of it
  let last = 0; // the last page that `look` was begun for

  /// The page's player and what it knows of the page's video.
  const here = () => {
    const id = watching && location.pathname === "/watch" ? new URLSearchParams(location.search).get("v") : "";
    const p = id ? document.getElementById("movie_player") : null;
    const known = p?.getPlayerResponse?.();
    return { id, p, known: known?.videoDetails?.videoId === id ? known : null };
  };

  const load = (p, id) => {
    const from = p.getPlayerResponse?.()?.playerConfig?.playbackStartConfig?.startSeconds;
    p.loadVideoById(id, Math.max(+from || 0, p.getCurrentTime?.() || 0));
    // (It forgets that the video is one of a list.)
    if (!/[?&]list=/.test(location.search)) return;
    const remind = (times) => {
      const m = document.querySelector("yt-playlist-manager");
      const list = m?.getPlaylistData?.();
      if (!list || !times || p.getPlaylistId?.()) return;
      // (Copies: it takes no notice of what it has.)
      m.setPlaylistData?.({ ...list });
      m.setPlayerPlaybackControlData?.({ playlistPanelRenderer: { ...list } });
      later(() => remind(times - 1), 1000);
    };
    later(() => remind(5), 1000);
  };
  const askAgain = ({ id, p, known }) => {
    if (!known || again.has(id) || known.playabilityStatus?.status !== "OK" || known.videoDetails.isLive) return false;
    again.add(id);
    asked = id;
    before = known.playabilityStatus;
    load(p, id);
    return true;
  };

  // ---- an ad that plays

  const over = (e) => {
    const p = e.target?.closest?.(".html5-video-player");
    if (!p?.matches(".ad-showing, .ad-interrupting")) return;
    const page = here();
    if (page.p === p && askAgain(page)) return;
    const video = e.target;
    if (p.getStatsForNerds?.()?.debug_info?.startsWith?.("SSAP, AD")) {
      // (It is a part of the video: on to where it ends.)
      const end = p.getProgressState?.()?.duration;
      if (end > 0) p.seekTo?.(end, true);
    } else if (video.duration > 0 && Number.isFinite(video.duration)) {
      // (Never to the end of what one came for.)
      const whole = +p.getPlayerResponse?.()?.videoDetails?.lengthSeconds;
      if (Math.abs(whole - video.duration) >= 2 && video.currentTime < video.duration - 0.1) video.currentTime = video.duration;
    }
    p.querySelector(".ytp-skip-ad-button, .ytp-ad-skip-button-modern, .ytp-ad-skip-button")?.click();
  };
  for (const name of ["loadedmetadata", "durationchange", "playing", "timeupdate"]) document.addEventListener(name, over, true);
  if (!watching) return;

  // ---- asking for it

  wrap("JSON.stringify", (call) => {
    const o = call.args[0];
    if (asked && o?.videoId === asked && o.playbackContext && o.context?.client && !o.params) o.params = "eAFgAQ";
    return call.go();
  });
  const mend = editText((v) => {
    const id = v?.videoDetails?.videoId ?? asked;
    if (!asked || id !== asked || !v?.playabilityStatus) return undefined;
    asked = "";
    if (v.playabilityStatus.status !== "OK") {
      // (Not to be had that way: as the page would have done.)
      const p = document.getElementById("movie_player");
      later(() => p && load(p, id), 0);
      return undefined;
    }
    // A preview is silent, and can't be made small.
    if (v.playerConfig?.audioConfig) delete v.playerConfig.audioConfig.muteOnStart;
    if (before?.miniplayer) v.playabilityStatus.miniplayer ??= before.miniplayer;
    return v;
  });
  const answers = about("/\\/player(\\?|$)/");
  onFetch(answers, mend);
  onXhr(answers, mend);

  // ---- a video that doesn't come

  const look = (number, left, waited) => {
    if (number !== last || !left) return;
    const page = here();
    const { id, p, known } = page;
    if (!id || again.has(id) || (known && p.querySelector("video")?.buffered.length > 0)) return;
    // (3: it would play, had it anything to play.)
    const waits = known && p.getPlayerState?.() === 3;
    if (waits && waited >= 3) askAgain(page);
    else later(() => look(number, left - 1, waits ? waited + 1 : 0), EVERY);
  };
  const begin = () => look(++last, 200, 0);
  begin();
  document.addEventListener("yt-navigate-finish", begin);
}
