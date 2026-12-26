// Foxlite agent tabs only (never a normal tab): console messages, uncaught
// errors and fetch / XMLHttpRequest results, for the agent's `console` and
// `network` tools. Runs at document start in the page's own world — the
// only place `console.log` and `fetch` calls can be seen. Kept small and
// quiet: wrappers are Proxies (their toString stays native), nothing is
// added to `window`, and the message handler's name is random per launch
// (a page can't enumerate handlers). Messages are JSON text; the app
// treats them as untrusted (agent/capture.rs).
(() => {
  // (On Windows `foxliteHandlers` is a constant around this script:
  // win/agent.rs.)
  const handlers = typeof foxliteHandlers === "object" ? foxliteHandlers : window.webkit && window.webkit.messageHandlers;
  const handler = handlers && handlers["__FOXLITE_HANDLER__"];
  if (!handler) return;
  const post = handler.postMessage.bind(handler);
  const stringify = JSON.stringify;
  const Str = String;
  const now = () => performance.now();
  // At most a burst of 300 messages, then 100 a second: a page logging in a
  // loop doesn't flood the app (which limits again on its side). What is
  // dropped is counted and reported once things calm down.
  let tokens = 300;
  let last = now();
  let dropped = 0;
  const send = (o) => {
    const t = now();
    tokens = Math.min(300, tokens + ((t - last) / 1000) * 100);
    last = t;
    if (tokens < 1) {
      dropped++;
      return;
    }
    tokens--;
    try {
      if (dropped) {
        const n = dropped;
        dropped = 0;
        post(stringify({ t: "console", level: "warn", kind: "console", text: `[Foxlite] ${n} console/network messages dropped (the page sent too many too fast)` }));
      }
      post(stringify(o));
    } catch (_) {}
  };
  // An error with where it came from. (V8's `stack` starts with the message,
  // WebKit's is only the calls.)
  const trace = (e) => {
    const head = `${e.name || "Error"}: ${e.message}`;
    const stack = e.stack ? Str(e.stack) : "";
    if (!stack) return head;
    return stack.startsWith(Str(e.name || "Error")) ? stack : `${head}\n${stack}`;
  };
  const describe = (v, depth) => {
    try {
      if (typeof v === "string") return v;
      if (v instanceof Error) return trace(v);
      if (v === undefined) return "undefined";
      if (typeof v === "function") return `function ${v.name || "(anonymous)"}`;
      if (typeof v === "symbol" || typeof v === "bigint") return Str(v);
      if (v && typeof v === "object" && v.nodeType === 1) {
        return `<${v.tagName.toLowerCase()}${v.id ? "#" + v.id : ""}${v.className && typeof v.className === "string" ? "." + v.className.trim().split(/\s+/).join(".") : ""}>`;
      }
      if (v && typeof v === "object" && depth < 1) {
        const s = stringify(v, (k, x) => (typeof x === "bigint" ? Str(x) : x));
        if (s !== undefined) return s.length > 2000 ? s.slice(0, 2000) + "…" : s;
      }
      return Str(v);
    } catch (_) {
      return "[unprintable]";
    }
  };
  // Who called console.*: the first stack frame outside this script.
  const caller = () => {
    try {
      const lines = (new Error().stack || "").split("\n");
      const line = lines[3] || lines[2] || "";
      // V8: "    at name (address:line:column)", or without a name.
      const v8 = /^\s*at (?:.*\()?(.*?)\)?$/.exec(line);
      if (v8) return v8[1].slice(0, 500);
      const at = line.lastIndexOf("@");
      return (at >= 0 ? line.slice(at + 1) : line).trim().slice(0, 500);
    } catch (_) {
      return "";
    }
  };
  const levels = { log: "log", info: "info", warn: "warn", error: "error", debug: "debug", trace: "debug", assert: "error" };
  for (const name of Object.keys(levels)) {
    const original = console[name];
    if (typeof original !== "function") continue;
    console[name] = new Proxy(original, {
      apply(target, self, args) {
        try {
          let list = args;
          if (name === "assert") {
            if (args[0]) return Reflect.apply(target, self, args);
            list = ["Assertion failed:", ...args.slice(1)];
          }
          const text = list.map((a) => describe(a, 0)).join(" ");
          send({ t: "console", level: levels[name], kind: "console", text: text.slice(0, 4000), source: caller() });
        } catch (_) {}
        return Reflect.apply(target, self, args);
      },
    });
  }
  addEventListener(
    "error",
    (e) => {
      const el = e.target;
      if (el && el !== window && el.tagName) {
        // A resource that failed to load (capture phase sees these).
        const url = el.currentSrc || el.src || el.href || "";
        if (url) send({ t: "net", via: "page", kind: el.tagName.toLowerCase(), url: Str(url), error: "failed to load" });
        return;
      }
      const err = e.error;
      const text = err && err.stack ? trace(err) : e.message;
      send({
        t: "console",
        level: "error",
        kind: "exception",
        text: Str(text || "Script error").slice(0, 4000),
        source: e.filename ? `${e.filename}:${e.lineno}:${e.colno}` : "",
      });
    },
    true
  );
  addEventListener("unhandledrejection", (e) => {
    send({ t: "console", level: "error", kind: "rejection", text: ("Unhandled promise rejection: " + describe(e.reason, 0)).slice(0, 4000) });
  });
  addEventListener("securitypolicyviolation", (e) => {
    send({
      t: "console",
      level: "error",
      kind: "csp",
      text: `Content Security Policy blocked ${e.blockedURI || "a resource"} (${e.violatedDirective})`,
      source: e.sourceFile ? `${e.sourceFile}:${e.lineNumber}:${e.columnNumber}` : "",
    });
  });
  const absolute = (u) => {
    try {
      return new URL(u, location.href).href;
    } catch (_) {
      return Str(u);
    }
  };
  const realFetch = window.fetch;
  if (typeof realFetch === "function") {
    window.fetch = new Proxy(realFetch, {
      apply(target, self, args) {
        const t0 = now();
        let method = "GET";
        let url = "";
        try {
          const req = args[0];
          url = absolute(req && typeof req === "object" && "url" in req ? req.url : req);
          method = Str((args[1] && args[1].method) || (req && typeof req === "object" && req.method) || "GET").toUpperCase();
        } catch (_) {}
        const p = Reflect.apply(target, self, args);
        try {
          p.then(
            (res) => send({ t: "net", via: "page", kind: "fetch", method, url: res.url || url, status: res.status, ms: now() - t0 }),
            (err) => send({ t: "net", via: "page", kind: "fetch", method, url, error: Str((err && err.message) || err || "failed"), ms: now() - t0 })
          );
        } catch (_) {}
        return p;
      },
    });
  }
  const X = window.XMLHttpRequest && XMLHttpRequest.prototype;
  if (X) {
    const opened = new WeakMap();
    X.open = new Proxy(X.open, {
      apply(target, self, args) {
        try {
          opened.set(self, { method: Str(args[0] || "GET").toUpperCase(), url: absolute(args[1]) });
        } catch (_) {}
        return Reflect.apply(target, self, args);
      },
    });
    X.send = new Proxy(X.send, {
      apply(target, self, args) {
        const info = opened.get(self);
        if (info) {
          const t0 = now();
          let aborted = false;
          self.addEventListener("abort", () => (aborted = true));
          self.addEventListener("loadend", () => {
            const error = self.status === 0 ? (aborted ? "aborted" : "network error") : "";
            send({ t: "net", via: "page", kind: "xhr", method: info.method, url: self.responseURL || info.url, status: self.status, error, ms: now() - t0 });
          });
        }
        return Reflect.apply(target, self, args);
      },
    });
  }
})();
