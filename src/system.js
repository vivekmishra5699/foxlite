// Settings ▸ General (default browser, page translation, update check) and
// ▸ Keyboard shortcuts (rebindable). Kept apart from settings.js, which
// hands over the shared settings object (`get`), its `save` and `toast`.

import { icon } from "./icons.js";
import { invoke, listen } from "./ipc.js";
import { here } from "./platform.js";

const $ = (id) => document.getElementById(id);

export function initSystemSettings({ get, save, toast }) {
  initDefaultBrowser(toast);
  initTranslate(get, save);
  initShortcuts(toast);
  initUpdates(get, save, toast);
}

// ---- default browser ---------------------------------------------------------
function renderDefaultBrowser(s) {
  const desc = $("defbrowser-desc");
  const btn = $("defbrowser-make");
  if (!s) {
    desc.textContent = "Couldn't read the system's default browser.";
    btn.disabled = true;
    return;
  }
  if (s.is_default) {
    desc.textContent = "Links from other apps open in Foxlite.";
    btn.textContent = "Default";
    btn.disabled = true;
  } else {
    desc.textContent = s.current
      ? `Links from other apps open in ${s.current}.`
      : "Links from other apps open in another browser.";
    btn.textContent = "Make default";
    btn.disabled = !s.bundled;
  }
  if (s.hint) desc.textContent += ` ${s.hint}`;
}

async function refreshDefaultBrowser() {
  renderDefaultBrowser(await invoke("default_browser_status").catch(() => null));
}

function initDefaultBrowser(toast) {
  refreshDefaultBrowser();
  $("defbrowser-make").addEventListener("click", async () => {
    // The system asks the user itself; the answer comes back as an event.
    if (await invoke("make_default_browser").catch(() => false)) {
      $("defbrowser-desc").textContent = here(
        "Confirm the change in the macOS dialog…",
        "Choose “Set default” for Foxlite in the Windows settings that opened…"
      );
    } else {
      toast(`${here("macOS", "Windows")} didn't accept the request`);
    }
  });
  listen("default-browser", (e) => renderDefaultBrowser(e.payload));
  // Changed in System Settings meanwhile?
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") refreshDefaultBrowser();
  });
}

// ---- translation ---------------------------------------------------------------
async function initTranslate(get, save) {
  const info = await invoke("translate_info").catch(() => null);
  if (!info) return;
  const sel = $("translate-provider");
  sel.replaceChildren(
    ...info.providers.map((p) =>
      Object.assign(document.createElement("option"), { value: p.id, textContent: p.name })
    )
  );
  sel.value = get().translate_provider || info.providers[0].id;
  sel.addEventListener("change", () => {
    get().translate_provider = sel.value;
    save();
  });
  let name = info.language;
  try {
    name = new Intl.DisplayNames([navigator.language], { type: "language" }).of(info.language) || name;
  } catch {}
  $("translate-more").append(` Pages are translated into ${name}, your system language.`);
}

// ---- keyboard shortcuts --------------------------------------------------------
// Recording goes through the app: while a row is recording, the next key-down
// anywhere is captured by the app's key monitor (`capture_shortcut`) and
// reported here as `shortcut-captured` — so pressing ⌘T records ⌘T instead
// of opening a tab.
let rows = [];
let recording = null; // { row, el }
let helpHtml = "";
let toastFn = () => {};

async function loadShortcuts() {
  rows = await invoke("get_shortcuts").catch(() => []);
  renderShortcuts();
  // Shortcut hints elsewhere on the page follow the bindings.
  const keys = Object.fromEntries(rows.map((r) => [r.id, r.keys]));
  for (const k of document.querySelectorAll("kbd[data-shortcut]")) {
    k.textContent = keys[k.dataset.shortcut] || "no shortcut";
  }
}

function renderShortcuts() {
  const focused = document.activeElement?.closest?.("#keylist .key")?.dataset.id;
  const out = [];
  let group = "";
  for (const row of rows) {
    if (row.menu !== group) {
      group = row.menu;
      out.push(Object.assign(document.createElement("div"), { className: "keys-group", textContent: group }));
    }
    const el = document.createElement("div");
    el.className = "key edit" + (row.custom ? " custom" : "");
    el.dataset.id = row.id;
    el.title = row.custom ? `Click to change (default: ${row.default_keys || "none"})` : "Click to change";
    const label = Object.assign(document.createElement("span"), { textContent: row.label.replace(/…$/, "") });
    const end = document.createElement("div");
    end.className = "key-end";
    if (row.custom) {
      const reset = Object.assign(document.createElement("button"), {
        className: "key-reset",
        innerHTML: icon("rotate-ccw"),
        title: `Reset to ${row.default_keys || "no shortcut"}`,
      });
      reset.setAttribute("aria-label", reset.title);
      reset.addEventListener("click", async (e) => {
        e.stopPropagation();
        stopRecording();
        await invoke("reset_shortcuts", { id: row.id });
        toastFn("Shortcut reset");
      });
      end.append(reset);
    }
    const kbd = document.createElement("kbd");
    kbd.textContent = row.keys || "None";
    kbd.classList.toggle("none", !row.keys);
    // (Its click is the row's.)
    const change = Object.assign(document.createElement("button"), { className: "key-change" });
    change.setAttribute("aria-label", `${labelOf(row)}: ${row.keys || "no shortcut"}. Change`);
    change.append(kbd);
    end.append(change);
    el.append(label, end);
    el.addEventListener("click", () => startRecording(row, el));
    out.push(el);
  }
  $("keylist").replaceChildren(...out);
  if (focused) out.find((el) => el.dataset.id === focused)?.querySelector(".key-change").focus();
}

function setStatus(text, actions = []) {
  const el = $("keys-status");
  if (!text) {
    el.innerHTML = helpHtml;
    return;
  }
  el.replaceChildren(text);
  for (const [label, fn] of actions) {
    const b = Object.assign(document.createElement("button"), { className: "mini", textContent: label });
    b.addEventListener("click", fn);
    el.append(" ", b);
  }
}

function labelOf(row) {
  return row.label.replace(/…$/, "");
}

function startRecording(row, el) {
  if (recording?.row.id === row.id) return;
  stopRecording();
  recording = { row, el };
  el.classList.add("rec");
  el.querySelector("kbd").textContent = "Type keys…";
  setStatus(`Press the new shortcut for “${labelOf(row)}”. Esc cancels, ⌫ removes it.`);
  invoke("capture_shortcut", { id: row.id, start: true });
}

function stopRecording() {
  if (!recording) return;
  invoke("capture_shortcut", { id: recording.row.id, start: false });
  recording = null;
  setStatus("");
  renderShortcuts();
}

async function applyShortcut(row, accel, replace, done) {
  const r = await invoke("set_shortcut", { id: row.id, accel, replace });
  if (r.ok) {
    setStatus("");
    toastFn(done);
  } else {
    setStatus(r.message);
  }
  loadShortcuts();
}

async function onCaptured(c) {
  if (!recording) return;
  const { row, el } = recording;
  if (c.cancelled) {
    recording = null;
    setStatus("");
    renderShortcuts();
    return;
  }
  if (c.clear) {
    recording = null;
    await applyShortcut(row, "", false, "Shortcut removed");
    return;
  }
  if (c.problem === "taken") {
    // Recording is over; the row stays highlighted until the user decides.
    el.querySelector("kbd").textContent = c.keys;
    setStatus(c.message, [
      [
        `Use for “${labelOf(row)}”`,
        () => {
          recording = null;
          applyShortcut(row, c.accel, true, `${c.keys} now opens “${labelOf(row)}”`);
        },
      ],
      ["Cancel", () => stopRecording()],
    ]);
    return;
  }
  if (c.problem) {
    // Not usable (needs ⌘ / ⌃, reserved by macOS…): keep listening.
    setStatus(`${c.message} Try another combination, or press Esc.`);
    invoke("capture_shortcut", { id: row.id, start: true });
    return;
  }
  recording = null;
  await applyShortcut(row, c.accel, false, `Shortcut saved: ${c.keys}`);
}

function initShortcuts(toast) {
  toastFn = toast;
  helpHtml = $("keys-status").innerHTML;
  loadShortcuts();
  listen("shortcut-captured", (e) => onCaptured(e.payload || {}));
  listen("shortcuts-changed", () => loadShortcuts());
  $("keys-reset").addEventListener("click", async () => {
    stopRecording();
    await invoke("reset_shortcuts", { id: null });
    toast("All shortcuts reset");
  });
  // Clicking elsewhere (or leaving the page) ends a recording.
  document.addEventListener("mousedown", (e) => {
    if (recording && !recording.el.contains(e.target) && !$("keys-status").contains(e.target)) {
      stopRecording();
    }
  });
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "hidden") stopRecording();
  });
}

// ---- updates ---------------------------------------------------------------------
export function ago(secs) {
  const d = Math.max(0, Date.now() / 1000 - secs);
  if (d < 90) return "just now";
  if (d < 3600) return `${Math.round(d / 60)} minutes ago`;
  if (d < 86400 * 1.5) {
    const h = Math.round(d / 3600);
    return `${h} hour${h === 1 ? "" : "s"} ago`;
  }
  return `on ${new Date(secs * 1000).toLocaleDateString()}`;
}

function renderUpdates(st) {
  if (!st) return;
  $("appversion").textContent = st.current;
  $("upd-auto").checked = !!st.auto;
  const check = $("upd-check");
  check.disabled = st.checking;
  check.textContent = st.checking ? "Checking…" : "Check now";
  const when = st.checked_at ? `Last checked ${ago(st.checked_at)}.` : "Never checked.";
  const available = st.available && st.latest;
  $("upd-label").textContent = available ? `Foxlite ${st.latest.version} is available` : "Updates";
  $("upd-download").hidden = !(available && st.latest.dmg);
  $("upd-notes").hidden = !available;
  let text;
  if (st.checking) text = "Checking GitHub for a newer release…";
  else if (available)
    text = `You have ${st.current}. ${
      st.latest.dmg ? "Open the download, then drag Foxlite to Applications." : "Get it from the release page."
    }`;
  else if (st.error) text = `Couldn't check for updates (${st.error}). ${when}`;
  else if (st.checked_at) text = `Foxlite ${st.current} is the latest version. ${when}`;
  else text = when;
  $("upd-desc").textContent = text;
}

async function refreshUpdates() {
  renderUpdates(await invoke("update_status").catch(() => null));
}

function initUpdates(get, save, toast) {
  refreshUpdates();
  listen("update-status", (e) => renderUpdates(e.payload));
  $("upd-check").addEventListener("click", () => invoke("check_for_updates"));
  $("upd-download").addEventListener("click", async () => {
    const started = await invoke("download_update").catch(() => false);
    toast(started ? "Downloading the update…" : "Opening the release page");
  });
  $("upd-notes").addEventListener("click", () => invoke("open_update_page"));
  $("upd-auto").addEventListener("change", async (e) => {
    get().check_updates = e.target.checked;
    await save();
    refreshUpdates();
  });
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") refreshUpdates();
  });
}
