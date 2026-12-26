// What an agent's script returned, as plain data (`agent.rs`, `call`): the
// DevTools protocol would give `{}` for a date, a list of elements, a
// rectangle. Bounded, and never in circles.
(result) => {
  let nodes = 200000;
  let chars = 16 << 20;
  const inside = [];
  const text = (s) => {
    s = String(s);
    if (s.length > chars) s = s.slice(0, chars) + "… (cut: too long)";
    chars = Math.max(0, chars - s.length);
    return s;
  };
  const plain = (v) => {
    if (nodes <= 0 || chars <= 0 || inside.length > 32) return "…";
    nodes--;
    if (v === null || v === undefined) return null;
    if (typeof v === "string") return text(v);
    if (typeof v === "boolean") return v;
    if (typeof v === "number") return Number.isFinite(v) ? v : null;
    if (typeof v !== "object") return text(typeof v === "function" ? `function ${v.name || "(anonymous)"}` : String(v));
    if (inside.includes(v)) return "(circular)";
    inside.push(v);
    try {
      if (v instanceof Error) return text(v.stack || `${v.name}: ${v.message}`);
      if (typeof Node === "function" && v instanceof Node) {
        const said = (name) => (v.getAttribute && v.getAttribute(name) ? ` ${name}="${v.getAttribute(name)}"` : "");
        return text(v.nodeType === 1 ? `<${v.localName}${said("id")}${said("class")}>` : v.nodeName);
      }
      if (typeof v.toJSON === "function") return plain(v.toJSON());
      if (v instanceof Map) return plain([...v]);
      const list = Array.isArray(v) || ArrayBuffer.isView(v) || v instanceof Set || (typeof v.length === "number" && typeof v[Symbol.iterator] === "function");
      if (list) {
        const out = [];
        for (const x of v) {
          if (nodes <= 0 || chars <= 0) break;
          out.push(plain(x));
        }
        return out;
      }
      const out = {};
      for (const k of Object.keys(v)) {
        if (nodes <= 0 || chars <= 0) break;
        out[text(k)] = plain(v[k]);
      }
      return out;
    } catch (_) {
      return "(unreadable)";
    } finally {
      inside.pop();
    }
  };
  return plain(result);
}
