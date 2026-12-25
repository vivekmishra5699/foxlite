// Settings: one pane at a time, and the search over all of them.
//
// A pane is a <section class="section"> of settings.html, and its address is
// the page's fragment (settings.html#passwords), so links from outside, Back
// and Forward all work. The fragment may also name something inside a pane
// (#downloads, #updates): the pane opens there.
//
// The search shows the settings themselves, in place: `searching` on <body>
// hides everything in the panes that isn't marked `hit` (settings.css). It
// looks through labels, descriptions, headings and `data-keys` — never
// through what the lists hold (sites, logins, bookmarks), and it doesn't
// show those lists, so typing here never loads the saved passwords.

const $ = (id) => document.getElementById(id);
const FIRST = "general";

// ---- matching -----------------------------------------------------------------

/// Lower case, no accents or punctuation; "pop-ups" is also "popups".
function plain(text) {
  const t = text.normalize("NFD").replace(/\p{M}|['’]/gu, "").toLowerCase();
  const split = (s) => s.split(/[^\p{L}\p{N}⌘⌥⇧⌃]+/u).filter(Boolean);
  return [...split(t), ...split(t.replace(/(\p{L})-(?=\p{L})/gu, "$1"))];
}

/// What a row says at first sight (not what is behind "More", nor the names
/// of open tabs under "Memory in use").
function said(row) {
  const parts = [row.dataset.keys || "", row.querySelector(".label").textContent];
  for (const desc of row.querySelectorAll(".desc")) {
    for (const n of desc.childNodes) if (!n.matches?.("details, .memlist")) parts.push(n.textContent);
  }
  return parts.join(" ");
}

/// A row and what belongs to it: what follows up to the next label (a field
/// for a custom value, the setup lines), unless that is a list that stays in
/// its pane.
function unitOf(row) {
  const els = [row];
  if (!row.dataset.inPane) {
    for (let e = row.nextElementSibling; e && !e.querySelector(".label"); e = e.nextElementSibling) els.push(e);
  }
  const group = row.closest(".group");
  const section = row.closest(".section");
  const heads = `${section.querySelector("h2").textContent} ${group.querySelector("h3")?.textContent || ""}`;
  return { row, els, group, section, heads };
}

/// In the results, a row that is no use without the rest of its pane gets a
/// link there instead of its control.
function addOpenLink(row) {
  const a = document.createElement("a");
  a.className = "button to-pane";
  a.href = `#${row.querySelector(".ctl [id]")?.id || row.closest(".section").id}`;
  a.textContent = "Open";
  a.setAttribute("aria-label", `Open ${row.querySelector(".label").textContent}`);
  row.append(a);
}

// ---- the page -----------------------------------------------------------------

/**
 * Wires the sidebar and the search. Nothing is shown until `open()`.
 * @returns {{open: (id?: string) => void, go: (id: string) => void, toSearch: () => void, wants: () => HTMLElement | null}}
 *   open: show the pane the address (or `id`) names, when the page is ready;
 *   go: the same as clicking a link to `id`;
 *   toSearch: the focus goes to the search field;
 *   wants: the section the address names, shown or not.
 */
export function initPanes() {
  const panes = [...document.querySelectorAll(".section")];
  const nav = $("nav");
  const links = [...nav.querySelectorAll("a")];
  const toggle = $("nav-toggle");
  const field = $("find");
  /// How far down each pane was left: Back goes there again.
  const left = new Map();
  let shown = null;
  let searching = false;

  history.scrollRestoration = "manual";

  const named = () => {
    try {
      return $(decodeURIComponent(location.hash.slice(1)));
    } catch {
      return null;
    }
  };
  const wants = () => named()?.closest(".section") || null;

  /// The sidebar's current entry: none while a search is on.
  function markLinks() {
    for (const a of links) {
      const on = !searching && a.hash === `#${shown?.id}`;
      a.classList.toggle("active", on);
      if (on) a.setAttribute("aria-current", "page");
      else a.removeAttribute("aria-current");
      if (on) a.scrollIntoView({ block: "nearest" });
    }
  }

  function leave() {
    if (shown && !searching) left.set(shown.id, scrollY);
  }

  /// Show what the address names. `focus`: put the focus on the title (or on
  /// the control that was named); `back`: as far down as it was left.
  function show({ focus = false, back = false } = {}) {
    const el = named();
    let pane = el?.closest(".section");
    // Not there, or hidden (Profiles before macOS 14).
    if (!pane || pane.hidden) pane = $(FIRST);
    const inside = el && el !== pane && pane.contains(el) ? el : null;
    for (const p of panes) p.classList.toggle("shown", p === pane);
    shown = pane;
    markLinks();
    const title = pane.querySelector("h2");
    document.title = pane.id === FIRST ? "Settings" : `Settings – ${title.textContent}`;
    scrollTo(0, back ? left.get(pane.id) || 0 : 0);
    if (inside && !back) inside.scrollIntoView({ block: inside.matches(".group") ? "start" : "center" });
    if (!focus) return;
    const control = inside?.matches("input, select, button") && !inside.disabled ? inside : title;
    control.focus({ preventScroll: true });
  }

  function go(id) {
    leave();
    stopSearch();
    closeNav();
    if (location.hash !== `#${id}`) history.pushState(null, "", `#${id}`);
    show({ focus: true });
  }

  // ---- the sidebar ---------------------------------------------------------

  document.addEventListener("click", (e) => {
    const a = e.target.closest('a[href^="#"]');
    if (!a || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    go(a.hash.slice(1));
  });
  // Back, Forward, or an address typed over this one.
  addEventListener("hashchange", () => {
    leave();
    stopSearch();
    show({ focus: true, back: true });
  });
  nav.addEventListener("keydown", (e) => {
    const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    const there = links.filter((a) => !a.hidden);
    const i = there.indexOf(document.activeElement);
    if (!step || i < 0) return;
    e.preventDefault();
    there[(i + step + there.length) % there.length].focus();
  });

  // Narrow window: the same links, dropped down from a button.
  function closeNav() {
    nav.classList.remove("open");
    toggle.setAttribute("aria-expanded", "false");
  }
  toggle.addEventListener("click", () => {
    toggle.setAttribute("aria-expanded", String(nav.classList.toggle("open")));
  });
  document.addEventListener("pointerdown", (e) => {
    if (!nav.contains(e.target) && !toggle.contains(e.target)) closeNav();
  });

  // ---- the search ----------------------------------------------------------

  const rows = [...document.querySelectorAll(".section .row")].filter((r) => r.querySelector(".label"));
  const units = rows.map(unitOf);
  for (const r of rows) if (r.dataset.inPane === "all") addOpenLink(r);

  function clearHits() {
    for (const e of document.querySelectorAll(".hit")) e.classList.remove("hit");
  }

  function search() {
    const words = plain(field.value);
    if (!words.length) return stopSearch();
    if (!searching) {
      leave();
      searching = true;
      document.body.classList.add("searching");
      markLinks();
    }
    const fits = (text) => {
      const has = plain(text);
      return words.every((w) => has.some((h) => h.startsWith(w)));
    };
    clearHits();
    let n = 0;
    const hit = (...els) => {
      n += 1;
      for (const e of els) e?.classList.add("hit");
    };
    for (const u of units) {
      if (!u.row.closest("[hidden]") && fits(`${u.heads} ${said(u.row)}`)) hit(...u.els, u.group, u.section);
    }
    // Single keyboard shortcuts, with the row that says what to do.
    const keys = $("keylist");
    const head = units.find((u) => u.section.contains(keys));
    for (const k of document.querySelectorAll(".keys .key")) {
      const text = [...k.querySelectorAll("span, kbd")].map((e) => e.textContent).join(" ");
      if (fits(`${head.heads} ${text}`)) hit(k, k.parentElement, head.row, head.group, head.section);
    }
    const asked = field.value.trim();
    $("found").hidden = false;
    $("found").classList.toggle("none", !n);
    $("found-title").textContent = n ? "Search results" : `Nothing found for “${asked}”`;
    $("found-note").textContent = n ? `${n} for “${asked}”` : "Try another word, or press Esc to go back.";
    scrollTo(0, 0);
  }

  function stopSearch() {
    field.value = "";
    if (!searching) return;
    searching = false;
    document.body.classList.remove("searching");
    $("found").hidden = true;
    clearHits();
    markLinks();
    scrollTo(0, left.get(shown?.id) || 0);
  }

  function toSearch() {
    field.focus();
    field.select();
  }

  field.addEventListener("input", search);
  field.addEventListener("keydown", (e) => {
    if ((e.key !== "Enter" && e.key !== "ArrowDown") || !searching) return;
    e.preventDefault();
    const first = [...document.querySelectorAll(".content :is(input, select, button, a, summary)")];
    first.find((c) => c.offsetParent && !c.disabled)?.focus();
  });
  // Shortcuts are drawn anew when one changes.
  new MutationObserver(() => searching && search()).observe($("keylist"), { childList: true });

  document.addEventListener("keydown", (e) => {
    const typing = e.target.closest?.("input:not([type=checkbox]), select, textarea");
    if (e.key === "Escape") {
      if (nav.classList.contains("open")) {
        closeNav();
        toggle.focus();
      } else if (searching && (!typing || typing === field)) {
        e.preventDefault();
        stopSearch();
        field.focus({ preventScroll: true });
      }
      return;
    }
    const find = e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey && e.key === "f";
    const slash = e.key === "/" && !typing && !e.metaKey && !e.ctrlKey && !e.altKey;
    if (!find && !slash) return;
    e.preventDefault();
    toSearch();
  });

  return {
    wants,
    go,
    toSearch,
    open(id) {
      if (id) history.replaceState(null, "", `#${id}`);
      show();
    },
  };
}
