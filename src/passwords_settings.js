// Settings ▸ Passwords: the three switches and the saved logins — search,
// show, copy, edit, add, delete, import and export. Wired like
// privacy_settings.js: settings.js owns the settings object and save();
// the logins come from `passwords_*` (src-tauri/src/passwords/commands.rs),
// without their passwords: each is fetched when its eye is clicked, after
// Touch ID, and leaves the page again soon.

import { icon } from "./icons.js";
import { invoke, listen } from "./ipc.js";

const $ = (id) => document.getElementById(id);

/// [control id, settings field]
const TOGGLES = [
  ["pw-offer", "offer_passwords"],
  ["pw-fill", "fill_passwords"],
];

/// Rows built at once (an import can bring thousands).
const PAGE = 100;
/// A shown password hides itself after this.
const SHOWN_MS = 30_000;

function el(tag, className, text) {
  const e = document.createElement(tag);
  if (className) e.className = className;
  if (text != null) e.textContent = text;
  return e;
}

function textButton(label, onClick, className = "mini") {
  const b = el("button", className, label);
  b.type = "button";
  b.addEventListener("click", onClick);
  return b;
}

function iconButton(name, label, onClick, danger) {
  const b = el("button", "ghost" + (danger ? " danger" : ""));
  b.type = "button";
  b.innerHTML = icon(name);
  b.title = label;
  b.setAttribute("aria-label", label);
  b.addEventListener("click", () => onClick(b));
  return b;
}

/**
 * @param {{get: () => object, save: () => Promise<void>, toast: (msg: string) => void}} ctx
 */
export function initPasswordsSettings({ get, save, toast }) {
  const list = $("pw-list");
  let logins = [];
  let limit = PAGE;
  /// Has the list been asked for? (Opening it can make macOS ask about the
  /// Keychain, so not before the section is on screen.)
  let wanted = false;
  /// Hides the password on show.
  let hide = () => {};

  /// What went wrong, unless it was the owner saying no.
  const failed = (e) => {
    if (e !== "cancelled") toast(String(e));
  };

  const render = () => {
    const s = get();
    for (const [id, field] of TOGGLES) $(id).checked = !!s[field];
  };
  for (const [id, field] of TOGGLES) {
    $(id).addEventListener("change", (e) => {
      get()[field] = e.target.checked;
      save();
      render();
    });
  }
  render();

  /// "Ask for Touch ID" isn't one of the settings: it is kept with the
  /// passwords, encrypted, and whoever switches it off has to answer it first.
  let asksFirst = true;
  const confirms = $("pw-confirm");
  confirms.addEventListener("change", async () => {
    const on = confirms.checked; // (a reload of the list resets the box)
    confirms.disabled = true;
    try {
      await invoke("passwords_ask_first", { on });
      asksFirst = on;
    } catch (e) {
      failed(e);
    }
    confirms.checked = asksFirst;
    confirms.disabled = false;
  });

  // ---- one login -----------------------------------------------------------

  async function show(l, row, button) {
    const mine = row.querySelector(".pw-shown");
    hide();
    if (mine) return;
    let pass;
    try {
      pass = await invoke("passwords_show", { id: l.id });
    } catch (e) {
      return failed(e);
    }
    hide();
    if (!row.isConnected || document.visibilityState !== "visible") return;
    const shown = el("div", "pw-shown", pass);
    const look = (name, label) => {
      button.innerHTML = icon(name);
      button.title = label;
      button.setAttribute("aria-label", label);
    };
    row.append(shown);
    look("eye-off", "Hide password");
    const timer = setTimeout(() => hide(), SHOWN_MS);
    hide = () => {
      clearTimeout(timer);
      shown.remove();
      look("eye", "Show password");
      hide = () => {};
    };
  }

  async function copy(l) {
    try {
      await invoke("passwords_copy", { id: l.id });
      toast("Copied. It is cleared from the clipboard in 90 seconds");
    } catch (e) {
      failed(e);
    }
  }

  async function remove(l) {
    const who = l.user ? ` for “${l.user}”` : "";
    if (!confirm(`Delete the saved password${who} on ${l.name}?`)) return;
    try {
      await invoke("passwords_delete", { id: l.id });
      toast("Deleted");
    } catch (e) {
      failed(e);
    }
  }

  /// Fields for a new login (`l` = null) or a changed one.
  function form(l, done) {
    const f = el("form", "pw-form");
    const input = (type, placeholder, value = "") => {
      const i = el("input");
      i.type = type;
      i.placeholder = placeholder;
      i.setAttribute("aria-label", placeholder);
      i.value = value;
      i.autocomplete = "off";
      i.spellcheck = false;
      f.append(i);
      return i;
    };
    const site = l ? null : input("text", "Site, like example.com");
    const user = input("text", "User name or email", l ? l.user : "");
    const pass = input("password", l ? "New password (empty: keep it)" : "Password");
    const error = el("span", "pw-error");
    error.setAttribute("role", "alert");
    const ok = el("button", "mini primary", l ? "Save" : "Add");
    ok.type = "submit";
    const end = el("div", "pw-end");
    end.append(error, textButton("Cancel", done), ok);
    f.append(end);
    if (l && l.replaced != null) {
      const day = new Date(l.replaced * 1000).toLocaleDateString();
      const back = textButton("Restore Previous Password", async () => {
        error.textContent = "";
        try {
          await invoke("passwords_restore", { id: l.id });
          toast("The previous password is back");
          done();
        } catch (err) {
          if (err !== "cancelled") error.textContent = String(err);
        }
      });
      const old = el("div", "pw-old");
      old.append(el("span", "muted", `Replaced on ${day}.`), back);
      f.append(old);
    }
    f.addEventListener("submit", async (e) => {
      e.preventDefault();
      error.textContent = "";
      ok.disabled = true;
      try {
        if (l) await invoke("passwords_edit", { id: l.id, user: user.value, pass: pass.value || null });
        else await invoke("passwords_add", { site: site.value, user: user.value, pass: pass.value });
        pass.value = "";
        toast("Saved");
        done();
      } catch (err) {
        if (err !== "cancelled") error.textContent = String(err);
      }
      ok.disabled = false;
    });
    f.addEventListener("keydown", (e) => {
      if (e.key === "Escape") done();
    });
    setTimeout(() => (site || user).focus(), 0);
    return f;
  }

  function rowFor(l) {
    const row = el("div", "pw-row");
    const text = el("div");
    text.style.minWidth = "0";
    const site = el("div", "pw-site", l.name);
    site.title = l.site;
    const names = [l.user || "No user name"];
    if (l.realm != null) names.push(l.realm ? `login prompt “${l.realm}”` : "login prompt");
    const user = el("div", "pw-user", names.join(" · "));
    user.title = l.changed ? `Saved ${new Date(l.changed * 1000).toLocaleDateString()}` : "";
    text.append(site, user);
    const acts = el("div", "pw-acts");
    acts.append(
      iconButton("eye", "Show password", (b) => show(l, row, b)),
      iconButton("copy", "Copy password", () => copy(l)),
      iconButton("pencil", "Edit", () => {
        hide();
        const f = form(l, () => f.replaceWith(row));
        row.replaceWith(f);
      }),
      iconButton("trash-2", "Delete", () => remove(l), true)
    );
    row.append(text, acts);
    return row;
  }

  // ---- the list ------------------------------------------------------------

  function draw() {
    hide();
    const words = $("pw-find").value.trim().toLowerCase().split(/\s+/).filter(Boolean);
    const found = logins.filter((l) => {
      const text = `${l.name} ${l.user}`.toLowerCase();
      return words.every((w) => text.includes(w));
    });
    const rows = found.slice(0, limit).map(rowFor);
    if (!found.length) {
      rows.push(el("div", "muted", logins.length ? "Nothing found." : "No saved passwords yet."));
    } else if (found.length > limit) {
      const more = el("div", "muted");
      more.append(
        textButton(`Show all ${found.length}`, () => {
          limit = Infinity;
          draw();
        })
      );
      rows.push(more);
    }
    list.replaceChildren(...rows);
  }

  function drawNever(never) {
    $("pw-never-card").hidden = !never.length;
    $("pw-never").replaceChildren(
      ...never.map((site) => {
        const row = el("div", "pw-row");
        const name = el("div", "pw-site", site.replace(/^https:\/\//, ""));
        name.title = site;
        row.append(
          name,
          textButton("Ask Again", async () => {
            try {
              await invoke("passwords_ask_again", { site });
            } catch (e) {
              failed(e);
            }
          })
        );
        return row;
      })
    );
  }

  /// The saved passwords can't be opened: why, and what can be done.
  function drawLocked(why) {
    logins = [];
    drawNever([]);
    const box = el("div", "pw-locked", why.message || String(why));
    const acts = el("div", "pw-acts");
    acts.append(textButton("Try Again", load));
    if (why.broken) {
      acts.append(
        textButton(
          "Start Over…",
          async () => {
            const sure = "Start with an empty list? The old file is kept in Foxlite's data folder, in case its key turns up again.";
            if (!confirm(sure)) return;
            try {
              await invoke("passwords_start_over");
            } catch (e) {
              failed(e);
            }
          },
          "mini danger"
        )
      );
    }
    box.append(acts);
    list.replaceChildren(box);
  }

  let run = 0;
  async function load() {
    wanted = true;
    const mine = ++run;
    let got = null;
    let why = null;
    try {
      got = await invoke("passwords_list");
    } catch (e) {
      why = e;
    }
    if (mine !== run) return; // a newer answer is on its way
    if (got) {
      logins = got.logins;
      asksFirst = got.asks_first;
      drawNever(got.never);
      draw();
    } else {
      drawLocked(why);
    }
    const open = !!got;
    confirms.checked = asksFirst;
    confirms.disabled = !open;
    $("pw-find").hidden = !open || logins.length < 6;
    $("pw-add").disabled = $("pw-import").disabled = !open;
    $("pw-export").disabled = $("pw-delete-all").disabled = !logins.length;
  }

  // ---- the buttons -----------------------------------------------------------

  const adding = $("pw-new");
  const closeAdd = () => {
    adding.hidden = true;
    adding.replaceChildren();
  };
  $("pw-add").addEventListener("click", () => {
    if (!adding.hidden) return closeAdd();
    adding.replaceChildren(form(null, closeAdd));
    adding.hidden = false;
  });

  $("pw-find").addEventListener("input", () => {
    limit = PAGE;
    draw();
  });

  const note = $("pw-note");
  $("pw-import").addEventListener("click", async () => {
    note.hidden = true;
    let r;
    try {
      r = await invoke("passwords_import");
    } catch (e) {
      return failed(e);
    }
    if (!r) return;
    const parts = [`${r.added} new`];
    if (r.updated) parts.push(`${r.updated} updated`);
    if (r.skipped) parts.push(`${r.skipped} skipped (no web address or password)`);
    const kept = r.updated ? " Edit brings a replaced password back." : "";
    note.textContent = `Imported from ${r.file}: ${parts.join(", ")}.${kept} That file holds your passwords in plain text. Delete it now, and empty the Trash.`;
    note.hidden = false;
  });

  $("pw-export").addEventListener("click", async () => {
    const sure = "Export all saved passwords? The CSV file isn't encrypted: anyone who gets it can read every password in it. Delete it as soon as you've used it.";
    if (!confirm(sure)) return;
    try {
      if (await invoke("passwords_export")) toast("Exported");
    } catch (e) {
      failed(e);
    }
  });

  $("pw-delete-all").addEventListener("click", async () => {
    const n = logins.length;
    if (!confirm(`Delete ${n === 1 ? "the saved password" : `all ${n} saved passwords`}? This can't be undone.`)) return;
    try {
      await invoke("passwords_delete_all");
      toast("Deleted");
    } catch (e) {
      failed(e);
    }
  });

  listen("passwords-changed", () => {
    if (wanted) load();
  });
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState !== "visible") hide();
  });
  const seen = new IntersectionObserver((entries) => {
    if (entries.some((e) => e.isIntersecting)) {
      seen.disconnect();
      load();
    }
    // (Below the edge of a small window counts too.)
  }, { rootMargin: "0px 0px 2000px" });
  seen.observe(list);
  return { render };
}
