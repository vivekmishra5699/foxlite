// Settings ▸ Performance: how old the blocklists are, "Update now", and
// whether Foxlite keeps them fresh by itself (blocklist/refresh.rs). Wired
// like system.js: settings.js owns the settings object and save().

import { invoke, listen } from "./ipc.js";
import { ago } from "./system.js";

const $ = (id) => document.getElementById(id);

/// `st`: `refresh::Status` in blocklist/refresh.rs.
function describe(st) {
  if (st.updating) return "Downloading the latest lists…";
  const day = new Date(`${st.generated}T00:00`).toLocaleDateString();
  const why = (st.error || st.note).replace(/\.$/, "");
  const text = [`The lists in use are from ${day}.`];
  text.push(st.checked_at ? `Last checked ${ago(st.checked_at)}.` : "Not updated since Foxlite was installed.");
  if (st.error) {
    text.push(`The last try, ${ago(st.tried_at)}, failed (${why}); you keep the lists you have.`);
  } else if (st.note) {
    text.push(`Some couldn't be updated, so their previous copy is used (${why}).`);
  }
  return text.join(" ");
}

export function initBlocklistSettings({ get, save, onNewRules }) {
  let last = null;

  const render = (st) => {
    if (!st) return;
    $("lists-desc").textContent = describe(st);
    $("lists-auto").checked = st.auto;
    const update = $("lists-update");
    update.disabled = st.updating;
    update.textContent = st.updating ? "Updating…" : "Update now";
    // Rule counts elsewhere on the page follow the lists.
    const finished = last?.updating && !st.updating;
    if (last && (finished || st.generated !== last.generated)) onNewRules();
    last = st;
  };
  const refresh = async () => render(await invoke("blocklist_status").catch(() => null));

  refresh();
  listen("blocklist-status", (e) => render(e.payload));
  $("lists-update").addEventListener("click", async () => {
    if (await invoke("update_blocklists_now").catch(() => false)) return;
    $("lists-desc").textContent =
      "Can't update right now: the blocker isn't ready, or only private tabs are open.";
  });
  $("lists-auto").addEventListener("change", async (e) => {
    get().update_blocklists = e.target.checked;
    await save();
    refresh();
  });
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") refresh();
  });
}
