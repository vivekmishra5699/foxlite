// Settings ▸ Search (!bangs) and ▸ Privacy & security (HTTPS-first, tracking
// prevention status, fingerprinting protection, clear when Foxlite quits).
// Wired like system.js: settings.js owns the settings object and save().

import { brand, brandKeyFor, icon, loadBrands } from "./icons.js";
import { invoke } from "./ipc.js";
import { here } from "./platform.js";

const $ = (id) => document.getElementById(id);

/// [control id, settings field]
const TOGGLES = [
  ["bangs", "bangs"],
  ["httpsfirst", "https_first"],
  ["fpprotect", "fingerprint_protection"],
  ["coe-history", "clear_on_exit_history"],
  ["coe-cookies", "clear_on_exit_cookies"],
  ["coe-cache", "clear_on_exit_cache"],
  ["coe-downloads", "clear_on_exit_downloads"],
];

/// What WebKit reports, said plainly.
async function showStatus() {
  const st = await invoke("privacy_status").catch(() => null);
  const itp = $("itpstatus");
  if (!st || st.tracking_prevention == null) {
    itp.textContent = `This version of ${here("macOS", "WebView2")} doesn't say whether it is on.`;
  } else if (st.tracking_prevention) {
    itp.textContent = here(
      "On — WebKit blocks other sites' cookies and limits known trackers.",
      "On — other sites' cookies and known trackers are blocked."
    );
    $("itpmore").hidden = false;
  } else {
    itp.textContent = `Off — ${here("WebKit", "WebView2")} says it is switched off for this session.`;
  }
  if (st && !st.fingerprint_supported) {
    $("fpprotect").disabled = true;
    $("fpdesc").textContent = "Needs macOS 14 or later.";
    $("fpmore").hidden = true;
  }
}

/// The full bang list, grouped by site, built when first opened — each site
/// with its brand mark, as in the address bar's bang row (the marks load
/// with the list, not before; a globe where Simple Icons has none).
async function fillBangList() {
  const [list] = await Promise.all([invoke("list_bangs").catch(() => []), loadBrands().catch(() => {})]);
  const sites = new Map();
  for (const b of list) {
    const key = `${b.name}|${b.host}`;
    if (!sites.has(key)) sites.set(key, { name: b.name, host: b.host, url: b.url || `https://${b.host}/`, triggers: [] });
    sites.get(key).triggers.push(`!${b.trigger}`);
  }
  $("banglist-sum").textContent = `All ${list.length} bangs (${sites.size} sites)`;
  const rows = [...sites.values()].sort((a, b) => a.name.localeCompare(b.name));
  $("banglist").replaceChildren(
    ...rows.map((s) => {
      const row = document.createElement("div");
      const mark = document.createElement("span");
      mark.className = "bang-mark";
      mark.innerHTML = brand(brandKeyFor(s.url)) || icon("globe");
      const text = document.createElement("span");
      const name = document.createElement("b");
      name.textContent = s.name;
      text.append(name, ` ${s.triggers.join(" ")} — ${s.host}`);
      row.append(mark, text);
      return row;
    })
  );
}

/**
 * @param {{get: () => object, save: () => Promise<void>}} ctx
 */
export function initPrivacySettings({ get, save }) {
  const render = () => {
    const s = get();
    for (const [id, field] of TOGGLES) $(id).checked = !!s[field];
  };
  for (const [id, field] of TOGGLES) {
    $(id).addEventListener("change", (e) => {
      get()[field] = e.target.checked;
      save();
    });
  }
  let filled = false;
  $("banglist-wrap").addEventListener("toggle", () => {
    if (!filled && $("banglist-wrap").open) {
      filled = true;
      fillBangList();
    }
  });
  render();
  showStatus();
  return { render };
}
