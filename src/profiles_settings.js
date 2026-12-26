// Settings ▸ Profiles: name, colour, Open Window and Delete for each, and
// Add Profile. Wired like webapps_settings.js: settings.js calls
// `initProfilesSettings`. Hidden where profiles can't work (before macOS 14).

import { invoke, listen } from "./ipc.js";
import { WINDOWS } from "./platform.js";

const $ = (id) => document.getElementById(id);

// The profile of the window this page is in, when there are several.
let here = null;

/// " in the “Work” profile" when there is more than one, else "": for the
/// questions asked before clearing something that is kept per profile.
export function inThisProfile() {
  return here ? ` in the “${here.name}” profile` : "";
}

function button(label, title, onClick, danger) {
  const b = document.createElement("button");
  b.className = "mini" + (danger ? " danger" : "");
  b.textContent = label;
  b.title = title;
  b.addEventListener("click", () => onClick(b));
  return b;
}

/// What deleting `p` takes with it, for the question asked first.
function deleteQuestion(p, current) {
  const windows =
    p.windows === 0
      ? ""
      : p.windows === 1
        ? `Its open window closes${p.id === current ? " (this one)" : ""}, with any private tabs in it. `
        : `Its ${p.windows} open windows close${p.id === current ? " (this one too)" : ""}, with any private tabs in them. `;
  return (
    `Delete the “${p.name}” profile?\n\n${windows}` +
    "Its logins, cookies, site data and history are erased from this " +
    (WINDOWS ? "PC" : "Mac") +
    ". Bookmarks, settings and downloaded files stay. This can't be undone."
  );
}

/// One profile's row. It is updated in place, so typing a name or tabbing
/// through the list survives the reload that every change causes.
function createRow(ctx) {
  let p = null;
  const el = document.createElement("div");
  el.className = "profile-row";
  const dot = document.createElement("span");
  dot.className = "profile-dot";

  const name = document.createElement("input");
  name.type = "text";
  name.maxLength = 40;
  name.spellcheck = false;
  name.setAttribute("aria-label", "Profile name");
  name.addEventListener("keydown", (e) => {
    if (e.key === "Enter") name.blur();
    else if (e.key === "Escape") {
      name.value = p.name;
      name.blur();
    }
  });
  name.addEventListener("change", async () => {
    // An empty name is refused: the old one comes back.
    const saved = await invoke("rename_profile", { id: p.id, name: name.value });
    if (saved) name.value = saved;
  });

  const acts = document.createElement("div");
  acts.className = "profile-acts";
  const open = button("Open Window", "", () => invoke("open_profile", { id: p.id }));
  const del = button(
    "Delete",
    "Delete this profile with its logins and history",
    async () => {
      // How many windows it has now, not when the page was last painted.
      const info = await ctx.reload();
      const now = info?.profiles.find((x) => x.id === p.id);
      if (!now || !confirm(deleteQuestion(now, info.current))) return;
      if (await invoke("delete_profile", { id: now.id })) ctx.toast(`Deleted “${now.name}”`);
    },
    true
  );
  acts.append(open, del);

  const more = document.createElement("div");
  more.className = "profile-more";
  const colors = document.createElement("div");
  colors.className = "profile-colors";
  colors.setAttribute("role", "group");
  colors.setAttribute("aria-label", "Colour");
  const state = document.createElement("div");
  state.className = "profile-state";
  more.append(colors, state);
  el.append(dot, name, acts, more);

  return {
    el,
    name,
    update(next, info) {
      p = next;
      dot.style.setProperty("--g", `var(--group-${p.color})`);
      if (document.activeElement !== name) name.value = p.name;
      if (!colors.childElementCount) {
        colors.append(
          ...info.colors.map((c) => {
            const b = document.createElement("button");
            b.className = "accent-dot";
            b.dataset.color = c;
            b.style.background = `var(--group-${c})`;
            b.title = c[0].toUpperCase() + c.slice(1);
            b.setAttribute("aria-label", b.title);
            b.addEventListener("click", () => invoke("set_profile_color", { id: p.id, color: c }));
            return b;
          })
        );
      }
      for (const b of colors.children) {
        const on = b.dataset.color === p.color;
        b.classList.toggle("sel", on);
        b.setAttribute("aria-pressed", String(on));
      }
      // Pointless for the profile you are in.
      const several = info.profiles.length > 1;
      open.hidden = !several || p.id === info.current;
      open.title = p.windows ? `Go to a “${p.name}” window` : `Open a window in “${p.name}”`;
      open.textContent = p.windows ? "Go to Window" : "Open Window";
      del.hidden = p.builtin;
      const windows = p.windows === 0 ? "" : p.windows === 1 ? "1 window open" : `${p.windows} windows open`;
      state.textContent = !several ? "" : p.id === info.current ? `This window · ${windows}` : windows;
    },
  };
}

/**
 * @param {{toast: (msg: string) => void}} ctx
 * @returns {{ready: Promise<unknown>}} settles once the list is painted
 */
export function initProfilesSettings({ toast }) {
  const section = $("profiles");
  const nav = document.querySelector('.nav a[href="#profiles"]');
  const list = $("profilelist");
  const add = $("profile-add");
  const rows = new Map(); // id → row

  const reload = async () => {
    const info = await invoke("list_profiles").catch(() => null);
    const on = !!info?.available;
    section.hidden = !on;
    nav.hidden = !on;
    nav.classList.remove("waiting");
    if (!on) return null;
    here = info.profiles.length > 1 ? info.profiles.find((p) => p.id === info.current) || null : null;
    for (const [id, row] of rows) {
      if (info.profiles.some((p) => p.id === id)) continue;
      row.el.remove();
      rows.delete(id);
    }
    for (const p of info.profiles) {
      let row = rows.get(p.id);
      if (!row) {
        row = createRow({ toast, reload });
        rows.set(p.id, row);
        list.append(row.el); // new ones are last, as in the backend's list
      }
      row.update(p, info);
    }
    add.disabled = info.full;
    add.title = info.full ? "That's as many profiles as Foxlite keeps" : "";
    return info;
  };

  add.addEventListener("click", async () => {
    const id = await invoke("add_profile", { name: "" });
    await reload();
    const row = rows.get(id);
    if (!row) return toast("Couldn't add a profile");
    // Named "Profile 2" for now: ready to be typed over.
    row.name.focus();
    row.name.select();
  });

  listen("profiles-changed", reload);
  // Windows opened or closed meanwhile.
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") reload();
  });
  return { ready: reload() };
}
