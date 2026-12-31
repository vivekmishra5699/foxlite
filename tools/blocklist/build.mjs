#!/usr/bin/env node
// Build Foxlite's ad/tracker blocklist: download the standard filter lists
// (the same ones uBlock Origin ships), convert the supported subset of the
// Adblock Plus filter syntax into WebKit content-blocker rules, and write them
// brotli-compressed to src-tauri/blocklist/rules.jsonl.br (embedded in the
// binary; WebKit compiles them once and caches the result).
//
//   node tools/blocklist/build.mjs            # standard lists (see SOURCES)
//   node tools/blocklist/build.mjs --ubo      # + uBlock Origin's own lists (GPLv3)
//   node tools/blocklist/build.mjs --offline  # reuse tools/blocklist/cache/*.txt
//   node tools/blocklist/build.mjs --offline --cache DIR --out FILE
//                                             # lists from DIR, plain JSON lines to
//                                             # FILE, no notices (converter tests)
//
// The app refreshes the lists itself between builds with a Rust port of this
// conversion, src-tauri/src/blocklist/convert.rs. Same lists in, same bytes
// out: change both together (the tests there compare them).
//
// For Windows, where Foxlite blocks by itself (src-tauri/src/win/engine.rs),
// the filters stay as they are: `plainFilters` writes them to
// src-tauri/blocklist/filters.jsonl.br, for src-tauri/src/blocklist/filters.rs
// to do the same with later. (`--windows FILE`: that one for tests.)
//
// Rules are grouped into categories the user can toggle separately:
//   ads         EasyList
//   privacy     EasyPrivacy, Peter Lowe's, NoCoin (cryptominers)
//   security    URLhaus malware and phishing hosts (+ uBO badware with --ubo)
//   annoyances  EasyList Cookie List (cookie banners / consent pop-ups)
//
// Output format: line 1 = meta JSON (with `chunks: [{category, rules}]`);
// each following line = one JSON array of rules (≤ CHUNK rules; WebKit caps a
// compiled list at 150 000). Every chunk carries ALL exception rules at its
// end: `ignore-previous-rules` only sees rules in the same compiled list, and
// exceptions are what keep sites working. Only the security chunks have none:
// an ad list has no say in which hosts are dangerous. What is hidden on every
// site comes first, followed by the pages it breaks ($generichide): those
// exceptions must not reach the rules after them.
//
// What is converted:
//   ||host^ / |http:… / plain patterns, * and ^ wildcards, $third-party,
//   $domain=, resource-type options, @@ exceptions, ##selector element hiding
//   (generic + per-domain, with #@# exceptions folded into unless-domain).
// What is skipped (no WebKit equivalent): regex filters, $csp/$redirect/
// $removeparam/$important-only semantics, scriptlets (##+js), extended
// selectors (:has, :-abp-*, :style, …), $document whitelists.

import { mkdirSync, readFileSync, writeFileSync, existsSync } from "node:fs";
import { brotliCompressSync, constants } from "node:zlib";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const option = (name) => (process.argv.includes(name) ? process.argv[process.argv.indexOf(name) + 1] : null);
const cacheDir = option("--cache") || join(here, "cache");
const testOut = option("--out");
const testWindowsOut = option("--windows");
const outFile = join(here, "../../src-tauri/blocklist/rules.jsonl.br");
const windowsFile = join(here, "../../src-tauri/blocklist/filters.jsonl.br");
const ownFilters = join(here, "../../src-tauri/src/blocklist/page/own.txt");
const CHUNK = 50_000;

const args = new Set(process.argv.slice(2));
const SOURCES = [
  { category: "ads", name: "EasyList", url: "https://easylist.to/easylist/easylist.txt", license: "CC BY-SA 3.0 / GPLv3" },
  { category: "privacy", name: "EasyPrivacy", url: "https://easylist.to/easylist/easyprivacy.txt", license: "CC BY-SA 3.0 / GPLv3" },
  { category: "privacy", name: "Peter Lowe's list",
    url: "https://pgl.yoyo.org/adservers/serverlist.php?hostformat=adblockplus&showintro=0&mimetype=plaintext",
    home: "https://pgl.yoyo.org/adservers/", license: "McRae General Public License" },
  { category: "privacy", name: "NoCoin", url: "https://raw.githubusercontent.com/hoshsadiq/adblock-nocoin-list/master/nocoin.txt",
    home: "https://github.com/hoshsadiq/adblock-nocoin-list", license: "MIT" },
  // (abuse.ch's own host file needs a personal key since October 2026; the
  // next list is made from the same data.)
  { category: "security", name: "Malicious URL Blocklist (URLhaus)", format: "hosts",
    url: "https://malware-filter.gitlab.io/malware-filter/urlhaus-filter.txt", license: "CC0" },
  { category: "security", name: "Phishing URL Blocklist (OpenPhish/PhishTank)", format: "hosts",
    url: "https://malware-filter.gitlab.io/malware-filter/phishing-filter.txt", license: "CC0" },
  { category: "annoyances", name: "EasyList Cookie List", url: "https://secure.fanboy.co.nz/fanboy-cookiemonster.txt", license: "CC BY-SA 3.0 / GPLv3" },
];
if (args.has("--ubo")) {
  const ubo = (f, category) => ({ category, name: `uBlock filters – ${f}`, url: `https://raw.githubusercontent.com/uBlockOrigin/uAssets/master/filters/${f}.txt`, license: "GPLv3" });
  SOURCES.push(ubo("filters", "ads"), ubo("privacy", "privacy"), ubo("badware", "security"), ubo("quick-fixes", "ads"), ubo("unbreak", "ads"));
}
const CATEGORIES = ["ads", "privacy", "security", "annoyances"];

// ---- fetch ------------------------------------------------------------------
async function fetchList(src) {
  mkdirSync(cacheDir, { recursive: true });
  const file = join(cacheDir, src.name.replace(/[^a-z0-9]+/gi, "_") + ".txt");
  if (!args.has("--offline")) {
    const res = await fetch(src.url, { headers: { "user-agent": "Foxlite blocklist builder" } });
    if (!res.ok) throw new Error(`${src.name}: HTTP ${res.status}`);
    writeFileSync(file, await res.text());
  } else if (!existsSync(file)) {
    throw new Error(`--offline but no cache for ${src.name}`);
  }
  return readFileSync(file, "utf8");
}

// ---- conversion helpers -----------------------------------------------------
const TYPE_MAP = {
  script: "script", image: "image", stylesheet: "style-sheet", css: "style-sheet",
  font: "font", media: "media", xmlhttprequest: "raw", xhr: "raw", fetch: "raw",
  websocket: "raw", ping: "ping", beacon: "ping", other: "other", popup: "popup",
  subdocument: "document", frame: "document",
};
const ALL_TYPES = ["script", "image", "style-sheet", "font", "media", "raw", "ping", "other", "popup", "document"];
// Options that have no WebKit equivalent: rules carrying them are dropped.
const UNSUPPORTED = new Set(["csp", "redirect", "redirect-rule", "removeparam", "denyallow", "header",
  "method", "all", "document", "doc", "elemhide", "ehide", "generichide", "ghide", "genericblock",
  "specifichide", "shide", "badfilter", "replace", "permissions", "urltransform", "cookie", "inline-script",
  "inline-font", "object", "object-subrequest", "webrtc", "empty", "mp4", "rewrite", "strict1p", "strict3p",
  "to", "from", "ipaddress", "reason"]);

// `@@page$generichide`: nothing is hidden there by a rule for every site.
const NO_GENERIC_HIDES = new Set(["generichide", "ghide", "elemhide", "ehide"]);

const RE_SPECIAL = /[.?+[\]{}()\\$/]/g;
function escapeLiteral(s) {
  return s.replace(RE_SPECIAL, (c) => "\\" + c);
}

/// ABP URL pattern → WebKit `url-filter` regex, or null if unsupported.
function patternToRegex(pat) {
  if (pat.startsWith("/") && pat.endsWith("/") && pat.length > 2) return null; // regex filter
  let re = "";
  let i = 0;
  if (pat.startsWith("||")) {
    re += "^https?://([^/]+\\.)?";
    i = 2;
  } else if (pat.startsWith("|")) {
    re += "^";
    i = 1;
  } else {
    // Unanchored patterns match anywhere. A bare "example" pattern that also
    // has no wildcards is far too broad on its own — ABP still allows it, and
    // WebKit handles it as an unanchored regex.
  }
  let end = pat.length;
  let anchoredEnd = false;
  if (pat.endsWith("|")) {
    end -= 1;
    anchoredEnd = true;
  }
  let literal = "";
  const flush = () => {
    re += escapeLiteral(literal);
    literal = "";
  };
  for (; i < end; i++) {
    const c = pat[i];
    if (c === "*") {
      flush();
      re += ".*";
    } else if (c === "^") {
      flush();
      re += "[^a-zA-Z0-9_.%-]";
    } else if (c === "|") {
      return null; // stray anchor mid-pattern
    } else {
      literal += c;
    }
  }
  flush();
  if (anchoredEnd) re += "$";
  // Collapse `.*.*`.
  re = re.replace(/(\.\*){2,}/g, ".*");
  if (re === "" || re === ".*" || re === "^" ) return null;
  return re;
}

function domainOk(d) {
  return /^[a-z0-9.-]+$/i.test(d) && !d.startsWith(".") && !d.endsWith(".");
}

/// Parse `$options` into a WebKit trigger fragment; returns { trigger, ok }.
function parseOptions(opts) {
  const trigger = {};
  let types = new Set();
  let negTypes = new Set();
  let ifDomain = [];
  let unlessDomain = [];
  for (let raw of opts) {
    if (!raw) continue;
    let neg = false;
    let name = raw;
    let value = null;
    const eq = raw.indexOf("=");
    if (eq >= 0) {
      name = raw.slice(0, eq);
      value = raw.slice(eq + 1);
    }
    if (name.startsWith("~")) {
      neg = true;
      name = name.slice(1);
    }
    name = name.toLowerCase();
    if (name === "third-party" || name === "3p") {
      trigger["load-type"] = [neg ? "first-party" : "third-party"];
    } else if (name === "first-party" || name === "1p") {
      trigger["load-type"] = [neg ? "third-party" : "first-party"];
    } else if (name === "match-case") {
      trigger["url-filter-is-case-sensitive"] = true;
    } else if (name === "important") {
      // No override semantics in WebKit; keep the rule as a normal block.
    } else if (name === "domain" && value !== null) {
      for (const d of value.split("|")) {
        if (!d) continue;
        if (d.startsWith("~")) {
          const dd = d.slice(1).toLowerCase();
          if (domainOk(dd)) unlessDomain.push("*" + dd);
        } else {
          const dd = d.toLowerCase();
          if (domainOk(dd)) ifDomain.push("*" + dd);
          else return { ok: false }; // wildcard TLDs etc.
        }
      }
    } else if (name in TYPE_MAP) {
      (neg ? negTypes : types).add(TYPE_MAP[name]);
    } else if (UNSUPPORTED.has(name)) {
      return { ok: false };
    } else {
      return { ok: false }; // unknown option: be conservative
    }
  }
  if (ifDomain.length && unlessDomain.length) return { ok: false }; // WebKit can't mix
  if (ifDomain.length) trigger["if-domain"] = ifDomain;
  if (unlessDomain.length) trigger["unless-domain"] = unlessDomain;
  if (negTypes.size && !types.size) {
    types = new Set(ALL_TYPES.filter((t) => !negTypes.has(t)));
  }
  if (types.size) trigger["resource-type"] = [...types];
  return { ok: true, trigger };
}

// Conservative CSS selector validator (linear scan, no regex backtracking):
// compound selectors made of a type/`*`, `.class`, `#id`, `[attr op "value"]`
// and a few plain pseudo-classes, joined by descendant/child/sibling
// combinators. Anything else (extended/procedural selectors, escapes,
// namespaces, `:not` with nesting…) is dropped rather than risk failing the
// whole WebKit compile.
const IDENT_RE = /^-?[a-zA-Z_][\w-]*$/;
const PSEUDO_OK = new Set(["first-child", "last-child", "only-child", "empty", "first-of-type", "last-of-type"]);
const PSEUDO_ARG_OK = new Set(["nth-child", "nth-of-type", "nth-last-child", "not"]);
function selectorOk(sel) {
  if (sel.length > 400 || sel.length === 0) return false;
  if (sel.includes("\\") || sel.includes("|")) return false; // escapes / namespaces
  let i = 0;
  const n = sel.length;
  const isIdentChar = (c) => /[\w-]/.test(c);
  const readIdent = () => {
    const st = i;
    while (i < n && isIdentChar(sel[i])) i++;
    const id = sel.slice(st, i);
    return IDENT_RE.test(id) ? id : null;
  };
  let compounds = 0;
  while (i < n) {
    // one compound
    let parts = 0;
    if (sel[i] === "*") {
      i++;
      parts++;
    } else if (/[a-zA-Z]/.test(sel[i])) {
      if (!readIdent()) return false;
      parts++;
    }
    for (;;) {
      const c = sel[i];
      if (c === "." || c === "#") {
        i++;
        if (!readIdent()) return false;
        parts++;
      } else if (c === "[") {
        i++;
        if (!readIdent()) return false;
        while (sel[i] === " ") i++;
        if (sel[i] === "]") {
          i++;
        } else {
          if ("~|^$*".includes(sel[i])) i++;
          if (sel[i] !== "=") return false;
          i++;
          while (sel[i] === " ") i++;
          const q = sel[i];
          if (q === '"' || q === "'") {
            const close = sel.indexOf(q, i + 1);
            if (close < 0) return false;
            i = close + 1;
          } else {
            const st = i;
            while (i < n && /[\w./:%-]/.test(sel[i])) i++;
            if (i === st) return false;
          }
          while (sel[i] === " ") i++;
          if (sel[i] !== "]") return false;
          i++;
        }
        parts++;
      } else if (c === ":") {
        i++;
        if (sel[i] === ":") return false; // pseudo-elements: no
        const name = readIdent();
        if (!name) return false;
        if (sel[i] === "(") {
          if (!PSEUDO_ARG_OK.has(name)) return false;
          const close = sel.indexOf(")", i);
          if (close < 0) return false;
          const arg = sel.slice(i + 1, close);
          if (name === "not") {
            if (arg.includes("(") || !selectorOk(arg.trim())) return false;
          } else if (!/^[0-9n+ -]+$/.test(arg) && !["odd", "even"].includes(arg.trim())) {
            return false;
          }
          i = close + 1;
        } else if (!PSEUDO_OK.has(name)) {
          return false;
        }
        parts++;
      } else {
        break;
      }
    }
    if (parts === 0) return false;
    compounds++;
    // combinator or end
    let sawSpace = false;
    while (sel[i] === " ") {
      i++;
      sawSpace = true;
    }
    if (i >= n) break;
    if (">+~".includes(sel[i])) {
      i++;
      while (sel[i] === " ") i++;
      if (i >= n) return false;
    } else if (!sawSpace) {
      return false;
    }
  }
  return compounds > 0;
}

// ---- main -------------------------------------------------------------------
const stats = { lines: 0, network: 0, exceptions: 0, hide: 0, skipped: 0 };
// Per category: block rules and selector -> { generic, ifDomains, unlessDomains }.
const perCat = Object.fromEntries(CATEGORIES.map((c) => [c, { blockRules: [], hides: new Map() }]));
const exceptionRules = []; // global (appended to every chunk but security's)
const hideExceptions = []; // pages without the hiding rules for every site
let cur = perCat.ads;

function addNetwork(line) {
  let exception = false;
  if (line.startsWith("@@")) {
    exception = true;
    line = line.slice(2);
  }
  let pattern = line;
  let opts = [];
  const dollar = line.lastIndexOf("$");
  if (dollar > 0 && !line.startsWith("/")) {
    pattern = line.slice(0, dollar);
    opts = line.slice(dollar + 1).split(",");
  }
  const re = patternToRegex(pattern);
  if (!re) return false;
  if (exception && opts.length === 1 && NO_GENERIC_HIDES.has(opts[0])) {
    hideExceptions.push({ trigger: { "url-filter": re, "resource-type": ["document"] }, action: { type: "ignore-previous-rules" } });
    stats.exceptions++;
    return true;
  }
  const { ok, trigger } = parseOptions(opts);
  if (!ok) return false;
  trigger["url-filter"] = re;
  const rule = { trigger, action: { type: exception ? "ignore-previous-rules" : "block" } };
  (exception ? exceptionRules : cur.blockRules).push(rule);
  if (exception) stats.exceptions++;
  else stats.network++;
  return true;
}

function addHide(domainsPart, selector, exception) {
  selector = selector.trim();
  if (!selectorOk(selector)) return false;
  let rec = cur.hides.get(selector);
  if (!rec) {
    rec = { generic: false, ifDomains: new Set(), unlessDomains: new Set() };
    cur.hides.set(selector, rec);
  }
  const domains = domainsPart ? domainsPart.split(",").map((d) => d.trim().toLowerCase()).filter(Boolean) : [];
  if (exception) {
    // `example.com#@#sel` — don't hide `sel` on example.com.
    for (const d of domains) if (domainOk(d)) rec.unlessDomains.add("*" + d);
    return true;
  }
  if (domains.length === 0) {
    rec.generic = true;
  } else {
    for (const d of domains) {
      if (d.startsWith("~")) {
        const dd = d.slice(1);
        if (domainOk(dd)) rec.unlessDomains.add("*" + dd);
        rec.generic = true; // "everywhere except" is a generic rule with exclusions
      } else if (domainOk(d)) {
        rec.ifDomains.add("*" + d);
      }
    }
  }
  return true;
}

/// `hosts`-format lists (`0.0.0.0 host` / `127.0.0.1 host`) → `||host^`.
function hostsToAbp(text) {
  const out = [];
  for (let line of text.split("\n")) {
    line = line.trim();
    if (!line || line.startsWith("#")) continue;
    const parts = line.split(/\s+/);
    const host = (parts.length > 1 ? parts[1] : parts[0]).toLowerCase();
    if (host && host !== "localhost" && host !== "localhost.localdomain" && host !== "broadcasthost" && domainOk(host)) {
      out.push(`||${host}^`);
    }
  }
  return out.join("\n");
}

function ingest(text, src) {
  cur = perCat[src.category];
  if (src.format === "hosts") text = hostsToAbp(text);
  for (let line of text.split("\n")) {
    line = line.trim();
    stats.lines++;
    // Comments — but `##selector` hides it on every site.
    if (!line || line.startsWith("!") || line.startsWith("[") || /^#(?!@?#)/.test(line)) continue;
    if (line.includes("$$") || line.includes("##+js") || line.includes("#%#") || line.includes("#$#")) {
      stats.skipped++;
      continue;
    }
    // Element hiding: domains##selector, domains#@#selector (skip #?# extended)
    let m = /^([^#]*)#@#(.+)$/.exec(line);
    if (m) {
      if (!addHide(m[1], m[2], true)) stats.skipped++;
      continue;
    }
    if (line.includes("#?#")) {
      stats.skipped++;
      continue;
    }
    m = /^([^#]*)##(.+)$/.exec(line);
    if (m) {
      if (addHide(m[1], m[2], false)) stats.hide++;
      else stats.skipped++;
      continue;
    }
    if (!addNetwork(line)) stats.skipped++;
  }
}

// ---- the filters as they are, for Windows -------------------------------------
// The twin of src-tauri/src/blocklist/filters.rs: same lists in, same bytes out.

/// What a line `!#if …` asks for: is it so on Windows?
function holds(condition) {
  const one = (c) => {
    c = c.trim();
    const not = c.startsWith("!");
    return ["env_chromium", "cap_user_stylesheet", "true"].includes(not ? c.slice(1).trim() : c) !== not;
  };
  return condition
    .trim()
    .replace(/^[()]+|[()]+$/g, "")
    .split("||")
    .some((all) => all.split("&&").every(one));
}

function hostFilter(line) {
  if (line.startsWith("#") || line.startsWith("!")) return null;
  const words = line.split(/\s+/).filter(Boolean);
  const host = (words[1] ?? words[0] ?? "").toLowerCase();
  const good = host.includes(".") && domainOk(host) && host !== "localhost.localdomain";
  return good ? `||${host}^$all` : null;
}

const WINDOWS_CHUNKS = [
  ["ads", ["ads", "privacy"]],
  ["security", ["security"]],
  ["annoyances", ["annoyances"]],
];
const plain = WINDOWS_CHUNKS.map(() => []);
const plainCounts = Object.fromEntries(CATEGORIES.map((c) => [c, { block: 0, hide: 0, rules: 0 }]));
let plainExceptions = 0;

function plainFilters(text, src) {
  const out = plain[WINDOWS_CHUNKS.findIndex(([, of]) => of.includes(src.category))];
  const count = plainCounts[src.category];
  const within = [];
  for (let line of text.split("\n")) {
    line = line.trim();
    if (src.format === "hosts") {
      const filter = hostFilter(line);
      if (filter) {
        count.block++;
        count.rules++;
        out.push(filter);
      }
      continue;
    }
    if (line.startsWith("!#")) {
      if (line.startsWith("!#if ")) within.push(holds(line.slice(5)));
      else if (line.startsWith("!#else") && within.length) within.push(!within.pop());
      else if (line.startsWith("!#endif")) within.pop();
      continue;
    }
    const hides = line.includes("##") || line.includes("#@#") || line.includes("#?#");
    const comment = line.startsWith("!") || line.startsWith("[") || (line.startsWith("#") && !hides);
    if (!line || comment || !within.every(Boolean)) continue;
    if (line.startsWith("@@")) plainExceptions++;
    else {
      count.rules++;
      if (hides) count.hide++;
      else count.block++;
    }
    out.push(line);
  }
}

function windowsLists() {
  const sum = (key) => CATEGORIES.reduce((n, c) => n + plainCounts[c][key], 0);
  const meta = {
    generated: new Date().toISOString().slice(0, 10),
    rules: sum("rules"),
    network: sum("block"),
    hide: sum("hide"),
    exceptions: plainExceptions,
    categories: plainCounts,
    chunks: WINDOWS_CHUNKS.map(([category, of]) => ({ category, rules: of.reduce((n, c) => n + plainCounts[c].rules, 0) })),
    sources: used,
  };
  // (Beside them: what only lists we trust may ask for. Of those the build
  // has none, but a few filters of our own.)
  const own = readFileSync(ownFilters, "utf8").replaceAll("\r\n", "\n");
  const chunks = plain.map((lines, i) => JSON.stringify([lines.map((l) => l + "\n").join(""), i === 0 ? own : ""]));
  return [JSON.stringify(meta), ...chunks, ""].join("\n");
}

const used = [];
for (const src of SOURCES) {
  const text = await fetchList(src);
  ingest(text, src);
  plainFilters(text, src);
  used.push({ category: src.category, name: src.name, url: src.url, home: src.home, license: src.license });
  console.error(`✓ ${src.name}`);
}

// Materialise hide rules per category: for every site, and for some.
function hideRulesOf(hides) {
  const everywhere = [];
  const some = [];
  for (const [selector, rec] of hides) {
    const base = { action: { type: "css-display-none", selector } };
    if (rec.generic) {
      const trigger = { "url-filter": ".*" };
      if (rec.unlessDomains.size) trigger["unless-domain"] = [...rec.unlessDomains];
      everywhere.push({ trigger, ...base });
    } else if (rec.ifDomains.size) {
      // Domain-specific hide; per-domain exceptions can't combine with if-domain
      // in WebKit, so drop those (very rare).
      const ifDomains = [...rec.ifDomains].filter((d) => !rec.unlessDomains.has(d));
      if (ifDomains.length) some.push({ trigger: { "url-filter": ".*", "if-domain": ifDomains }, ...base });
    }
  }
  return { everywhere, some };
}

// Dedupe exceptions once (they are appended to every chunk but security's).
function distinct(rules) {
  const seen = new Set();
  return rules.filter((r) => {
    const k = JSON.stringify(r);
    if (seen.has(k)) return false;
    seen.add(k);
    return true;
  });
}
const exceptions = distinct(exceptionRules);

const chunkMeta = [];
const chunkLines = [];
const catCounts = {};
let totalRules = 0;
let totalHide = 0;
let totalBlock = 0;
for (const cat of CATEGORIES) {
  const { blockRules, hides } = perCat[cat];
  const { everywhere, some } = hideRulesOf(hides);
  // Order: hides for every site and the pages without them, blocks, other
  // hides, then exceptions (ignore-previous-rules must follow what it
  // exempts). Dedupe within the category.
  const rules = distinct([...everywhere, ...(everywhere.length ? hideExceptions : []), ...blockRules, ...some]);
  const hidden = everywhere.length + some.length;
  catCounts[cat] = { block: blockRules.length, hide: hidden, rules: rules.length };
  totalBlock += blockRules.length;
  totalHide += hidden;
  totalRules += rules.length;
  if (rules.length === 0) continue;
  const after = cat === "security" ? [] : exceptions;
  const per = CHUNK - after.length;
  for (let i = 0; i < rules.length; i += per) {
    const slice = rules.slice(i, i + per).concat(after);
    chunkMeta.push({ category: cat, rules: slice.length });
    chunkLines.push(JSON.stringify(slice));
  }
}

const meta = {
  generated: new Date().toISOString().slice(0, 10),
  rules: totalRules,
  network: totalBlock,
  hide: totalHide,
  exceptions: exceptions.length,
  categories: catCounts,
  chunks: chunkMeta,
  sources: used,
};
let out = JSON.stringify(meta) + "\n" + chunkLines.join("\n") + "\n";
if (testOut || testWindowsOut) {
  if (testOut) writeFileSync(testOut, out);
  if (testWindowsOut) writeFileSync(testWindowsOut, windowsLists());
  process.exit(0);
}
const compressed = (text) =>
  brotliCompressSync(Buffer.from(text), {
    params: { [constants.BROTLI_PARAM_QUALITY]: 11, [constants.BROTLI_PARAM_SIZE_HINT]: text.length },
  });
const br = compressed(out);
mkdirSync(dirname(outFile), { recursive: true });
writeFileSync(outFile, br);
writeFileSync(windowsFile, compressed(windowsLists()));

// Notices for what src/ bundles besides our own code: the interface icons and
// brand marks (src/icons.js, src/brands.js — generated by tools/icons/build.mjs)
// and the typeface (src/fonts/geist.woff2 — see theme.css). Kept here so this
// script stays the one generator of THIRD-PARTY-NOTICES.md; update it when the
// icon set, Simple Icons or the font changes.
const ICONS_NOTICE = "## Icons\n\nThe interface icons (`src/icons.js`) are [Phosphor](https://phosphoricons.com)\nicons (regular and fill weights), copied from the `@iconify-json/ph` package\n(1.2.2, Phosphor Icons 2.1) by `tools/icons/build.mjs` and used under the MIT\nLicense below. Only the icons Foxlite uses are included; their path data is\nrounded to 0.1 unit.\n\n```text\nMIT License\n\nCopyright (c) 2023 Phosphor Icons\n\nPermission is hereby granted, free of charge, to any person obtaining a copy\nof this software and associated documentation files (the \"Software\"), to deal\nin the Software without restriction, including without limitation the rights\nto use, copy, modify, merge, publish, distribute, sublicense, and/or sell\ncopies of the Software, and to permit persons to whom the Software is\nfurnished to do so, subject to the following conditions:\n\nThe above copyright notice and this permission notice shall be included in all\ncopies or substantial portions of the Software.\n\nTHE SOFTWARE IS PROVIDED \"AS IS\", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR\nIMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,\nFITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE\nAUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER\nLIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,\nOUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE\nSOFTWARE.\n```\n\n## Brand marks\n\nThe brand marks (`src/brands.js`: search engines, browsers to import from,\ntranslation and bang targets, GitHub) come from [Simple Icons](https://simpleicons.org)\n(16.39.0), released under CC0 1.0 Universal (public-domain dedication), except\nthe Vivaldi mark, which Simple Icons carries under CC BY 4.0\n(https://creativecommons.org/licenses/by/4.0/), © Vivaldi Technologies. Their\npath data is rounded to 0.01 unit; nothing else is changed. The marks are\ntrademarks of their respective owners; Foxlite shows each one only\nto identify the service named beside it, and implies no endorsement.\n\n## Typeface\n\nThe interface typeface (`src/fonts/geist.woff2`) is\n[Geist](https://vercel.com/font) by Vercel and basement.studio (the `geist`\npackage, 1.9.2), subset to Latin, Latin Extended and common punctuation and\narrows, and used under the SIL Open Font License 1.1 below. The subset is a\nModified Version under the OFL; the font declares no Reserved Font Name.\n\n```text\nCopyright (c) 2023 Vercel, in collaboration with basement.studio\n\nThis Font Software is licensed under the SIL Open Font License, Version 1.1.\nThis license is copied below, and is also available with a FAQ at:\nhttp://scripts.sil.org/OFL\n\n-----------------------------------------------------------\nSIL OPEN FONT LICENSE Version 1.1 - 26 February 2007\n-----------------------------------------------------------\n\nPREAMBLE\nThe goals of the Open Font License (OFL) are to stimulate worldwide\ndevelopment of collaborative font projects, to support the font creation\nefforts of academic and linguistic communities, and to provide a free and\nopen framework in which fonts may be shared and improved in partnership\nwith others.\n\nThe OFL allows the licensed fonts to be used, studied, modified and\nredistributed freely as long as they are not sold by themselves. The\nfonts, including any derivative works, can be bundled, embedded,\nredistributed and/or sold with any software provided that any reserved\nnames are not used by derivative works. The fonts and derivatives,\nhowever, cannot be released under any other type of license. The\nrequirement for fonts to remain under this license does not apply\nto any document created using the fonts or their derivatives.\n\nDEFINITIONS\n\"Font Software\" refers to the set of files released by the Copyright\nHolder(s) under this license and clearly marked as such. This may\ninclude source files, build scripts and documentation.\n\n\"Reserved Font Name\" refers to any names specified as such after the\ncopyright statement(s).\n\n\"Original Version\" refers to the collection of Font Software components as\ndistributed by the Copyright Holder(s).\n\n\"Modified Version\" refers to any derivative made by adding to, deleting,\nor substituting -- in part or in whole -- any of the components of the\nOriginal Version, by changing formats or by porting the Font Software to a\nnew environment.\n\n\"Author\" refers to any designer, engineer, programmer, technical\nwriter or other person who contributed to the Font Software.\n\nPERMISSION AND CONDITIONS\nPermission is hereby granted, free of charge, to any person obtaining\na copy of the Font Software, to use, study, copy, merge, embed, modify,\nredistribute, and sell modified and unmodified copies of the Font\nSoftware, subject to the following conditions:\n\n1) Neither the Font Software nor any of its individual components,\nin Original or Modified Versions, may be sold by itself.\n\n2) Original or Modified Versions of the Font Software may be bundled,\nredistributed and/or sold with any software, provided that each copy\ncontains the above copyright notice and this license. These can be\nincluded either as stand-alone text files, human-readable headers or\nin the appropriate machine-readable metadata fields within text or\nbinary files as long as those fields can be easily viewed by the user.\n\n3) No Modified Version of the Font Software may use the Reserved Font\nName(s) unless explicit written permission is granted by the corresponding\nCopyright Holder. This restriction only applies to the primary font name as\npresented to the users.\n\n4) The name(s) of the Copyright Holder(s) or the Author(s) of the Font\nSoftware shall not be used to promote, endorse or advertise any\nModified Version, except to acknowledge the contribution(s) of the\nCopyright Holder(s) and the Author(s) or with their explicit written\npermission.\n\n5) The Font Software, modified or unmodified, in part or in whole,\nmust be distributed entirely under this license, and must not be\ndistributed under any other license. The requirement for fonts to\nremain under this license does not apply to any document created\nusing the Font Software.\n\nTERMINATION\nThis license becomes null and void if any of the above conditions are\nnot met.\n\nDISCLAIMER\nTHE FONT SOFTWARE IS PROVIDED \"AS IS\", WITHOUT WARRANTY OF ANY KIND,\nEXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO ANY WARRANTIES OF\nMERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT\nOF COPYRIGHT, PATENT, TRADEMARK, OR OTHER RIGHT. IN NO EVENT SHALL THE\nCOPYRIGHT HOLDER BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,\nINCLUDING ANY GENERAL, SPECIAL, INDIRECT, INCIDENTAL, OR CONSEQUENTIAL\nDAMAGES, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING\nFROM, OUT OF THE USE OR INABILITY TO USE THE FONT SOFTWARE OR FROM\nOTHER DEALINGS IN THE FONT SOFTWARE.\n```\n";

// Attribution: the compiled rules stay under the source lists' licenses, so the
// notices file is regenerated from the same `used` table that goes into meta.
// Keep it committed alongside rules.jsonl.br — it is what satisfies CC BY-SA.
{
  const link = (s) => {
    const u = s.home || s.url;
    return `[${new URL(u).hostname}](${u})`;
  };
  const rows = used
    .map((s) => `| ${s.name} | ${s.category} | ${s.license} | ${link(s)} |`)
    .join("\n");
  const ubo = used.some((s) => s.license === "GPLv3")
    ? "This blocklist was built with `--ubo`, so it **includes uBlock Origin's own\n" +
      "filter lists (GPLv3)**. A binary carrying these rules is not covered by the\n" +
      "arrangement above and should not be redistributed under these notices."
    : "uBlock Origin's own filter lists (GPLv3) are **not** in the shipped blocklist.\n" +
      "`npm run blocklist:ubo` adds them for local builds only: a build made that way\n" +
      "should not be redistributed under these notices. Foxlite for Windows downloads\n" +
      "those lists, and the Light list of\n" +
      "[HaGeZi's DNS blocklists](https://github.com/hagezi/dns-blocklists) (GPLv3), from\n" +
      "their publishers onto the user's own computer, as uBlock Origin does; they are\n" +
      "not part of what is distributed here. The scripts and stand-ins that filters\n" +
      "name (`src-tauri/src/blocklist/page/`) are Foxlite's own.";
  writeFileSync(
    join(here, "../../THIRD-PARTY-NOTICES.md"),
    `<!-- Generated by tools/blocklist/build.mjs: do not edit by hand. -->

# Third-party notices

Foxlite is licensed under the Apache License 2.0 (see [\`LICENSE\`](LICENSE)).
The material recorded here is **not**: it is redistributed under its own terms,
which are unaffected by Foxlite's license.

## Bundled filter lists

\`src-tauri/blocklist/rules.jsonl.br\` (macOS) and \`filters.jsonl.br\` (Windows) are
compiled from the filter lists below and embedded in the Foxlite binary as a data
resource. The compiled rule set is a derivative work of those lists and stays subject to their licenses; the Apache
License covers the converter (\`tools/blocklist/build.mjs\`), not the rules it
produces.

Generated ${meta.generated} · ${totalRules.toLocaleString("en-US")} rules.

| List | Category | License | Source |
| --- | --- | --- | --- |
${rows}

EasyList, EasyPrivacy and the EasyList Cookie List are dual-licensed under
CC BY-SA 3.0 **or** GPLv3. Foxlite takes the CC BY-SA 3.0 option and satisfies
it with the attribution in this table; the rules travel as data inside the
application, not as part of its code.

${ubo}

${ICONS_NOTICE}
## Reader

\`src-tauri/src/reader/Readability.js\` and \`Readability-readerable.js\` are
Mozilla's [Readability](https://github.com/mozilla/readability) (the
\`@mozilla/readability\` package, 0.6.0), unchanged: Copyright (c) 2010 Arc90 Inc,
licensed under the Apache License 2.0, the text of which is in
[\`LICENSE\`](LICENSE).

## Dependencies

Foxlite's Rust and JavaScript dependencies are permissively licensed
(MIT, Apache-2.0 or BSD-3-Clause), but for a few crates under the Mozilla Public
License 2.0, all of them used unchanged: Brave's
[\`adblock\`](https://github.com/brave/adblock-rust) (Windows only), \`cssparser\`,
\`selectors\`, \`dtoa-short\` and \`option-ext\`. Their source is on
[crates.io](https://crates.io). The authoritative list is
\`src-tauri/Cargo.lock\` and \`package-lock.json\`; run \`cargo license\` in
\`src-tauri/\` for a current per-crate breakdown.

The browser engine is the operating system's own WebView (WKWebView on macOS)
and is not redistributed with Foxlite.
`
  );
}

console.error(
  `rules: ${totalRules} (block ${totalBlock}, hide ${totalHide}, exceptions ${exceptions.length}) in ${chunkLines.length} chunks ` +
    `${JSON.stringify(catCounts)}; ` +
    `skipped ${stats.skipped} of ${stats.lines} lines; ${(out.length / 1e6).toFixed(1)} MB JSON → ${(br.length / 1e6).toFixed(2)} MB brotli → ${outFile}`
);
