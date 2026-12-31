// The site tiles on the new-tab page, under the search box: the favourites
// (the bookmarks bar's own bookmarks), then the sites visited most.
//
// They are read after the page is up (`home_sites`), again when the settings
// change, and when the page comes back into view after a minute or more — no
// timers. Tiles are plain links: click opens here, ⌘-click or a middle click
// in a new tab. One tab stop for all of them; the arrow keys move between
// them, ↑ from the first row goes back to the search box.

import { withPanes } from "./home_pane.js";
import { icon } from "./icons.js";
import { invoke, listen } from "./ipc.js";
import { hostOf } from "./util.js";

const STALE_MS = 60_000;
/// Two rows of them (home.css), with "Add site": favourites first, the rest as
/// far as they go.
const MOST = 15;
/// How long a site that was taken off can be put back.
const UNDO_MS = 7000;
const COLORS = ["blue", "purple", "pink", "red", "orange", "yellow", "green", "grey"];

/// Letters and digits only, for comparing names with hosts.
const plain = (s) => s.toLowerCase().replace(/[^\p{L}\p{N}]/gu, "");
const siteOf = (url) => hostOf(url).replace(/^www\./, "");

/// A name that fits under a tile. Page titles carry a slogan or the page's own
/// headline ("Fox - Wikipedia"): take the part that names the site, by its
/// address. "" when no part does.
function siteName(title, site) {
  const labels = site.split(":")[0].split(".").slice(0, -1).map(plain);
  return (
    title.split(/\s+[-–—|·•:/]\s+|:\s+/).find((part) => {
      const p = plain(part);
      return labels.some(
        (l) => p === l || (l.length > 2 && p.includes(l) && p.length <= l.length + 8) || (p.length > 2 && l.includes(p))
      );
    }) || ""
  );
}

/// Names for a list of sites. Favourites keep what the owner called them when
/// it is short, or when two of them would end up with the same name.
function names(sites, own) {
  const short = sites.map(({ title, url }) => {
    const t = (title || "").trim();
    const site = siteOf(url);
    if (own && t && t.length <= 14) return t;
    return siteName(t, site) || (own && t ? t : t && t.length <= 18 ? t : site);
  });
  return short.map((n, i) => {
    const twice = own && short.filter((x) => x === n).length > 1;
    return (twice && sites[i].title?.trim()) || n;
  });
}

/// The letter tile, for a site without an icon (or with one that won't load).
function paintLetter(tile, name, site) {
  let h = 0;
  for (const c of site) h = (h * 31 + c.codePointAt(0)) >>> 0;
  tile.dataset.g = COLORS[h % COLORS.length];
  tile.textContent = ((name + site).match(/[\p{L}\p{N}]/u)?.[0] || "?").toUpperCase();
}

/**
 * @param {HTMLElement} root       where the tiles go (hidden until there are any)
 * @param {HTMLInputElement} box   the search box
 * @param {(answer: object) => void} onAnswer  gets each `home_sites` answer
 */
export function homeSites(root, box, onAnswer) {
  let data = { on: false, favourites: [], frequent: [] };
  let drawn = ""; // what the page shows, as JSON: the same answer changes nothing
  let readAt = 0;
  let seq = 0;

  async function read() {
    if (document.visibilityState !== "visible") {
      readAt = 0; // out of date: read when the page is seen again
      return;
    }
    readAt = Date.now();
    const my = ++seq;
    const answer = await invoke("home_sites").catch(() => null);
    if (my !== seq || !answer) return;
    data = answer;
    draw();
    onAnswer(answer);
  }

  function tileEl(site, name, own) {
    const li = document.createElement("li");
    li.className = "site";
    const a = document.createElement("a");
    a.href = site.url;
    a.tabIndex = -1;
    a.title = site.title?.trim() || site.url;
    const tile = document.createElement("span");
    tile.className = "tile";
    tile.setAttribute("aria-hidden", "true");
    if (site.favicon) {
      const img = document.createElement("img");
      img.className = "site-icon"; // theme.css
      img.alt = "";
      img.decoding = "async";
      img.draggable = false;
      img.addEventListener("error", () => paintLetter(tile, name, siteOf(site.url)));
      img.src = site.favicon;
      tile.append(img);
    } else {
      paintLetter(tile, name, siteOf(site.url));
    }
    const label = document.createElement("span");
    label.className = "name";
    label.textContent = name;
    a.append(tile, label);
    li.append(a);
    const rm = document.createElement("button");
    rm.className = "rm";
    rm.type = "button";
    rm.tabIndex = -1;
    rm.title = own ? "Remove from favourites" : "Don't show this site here";
    rm.setAttribute("aria-label", own ? `Remove ${name} from favourites` : `Don't show ${name} here`);
    if (own) rm.dataset.own = name;
    else rm.dataset.host = site.host;
    rm.innerHTML = icon("x");
    li.append(rm);
    return li;
  }

  function tilesOf(sites, own) {
    const labels = names(sites, own);
    return sites.map((s, i) => tileEl(s, labels[i], own));
  }

  /// The last one: a site of the owner's choice.
  function addEl() {
    const li = document.createElement("li");
    li.className = "site";
    const add = document.createElement("button");
    add.type = "button";
    add.className = "add-site";
    add.tabIndex = -1;
    add.setAttribute("aria-expanded", "false");
    add.innerHTML = `<span class="tile" aria-hidden="true">${icon("plus")}</span><span class="name">Add site</span>`;
    li.append(add);
    return li;
  }

  /// "GitHub removed. Undo", for a few seconds.
  let note = null;
  function offerUndo(name, undo) {
    note?.remove();
    const el = document.createElement("div");
    el.className = "undo";
    el.setAttribute("role", "status");
    const back = document.createElement("button");
    back.type = "button";
    back.textContent = "Undo";
    back.addEventListener("click", () => {
      el.remove();
      undo();
    });
    el.append(`${name} removed`, back);
    document.body.append(el);
    note = el;
    setTimeout(() => el.remove(), UNDO_MS);
  }

  const links = () => [...root.querySelectorAll(".site > :first-child")];

  function draw() {
    const web = (list) => (list || []).filter((s) => /^https?:/i.test(s.url));
    const favourites = data.on ? web(data.favourites) : [];
    const frequent = data.on ? web(data.frequent) : [];
    const key = JSON.stringify([data.on, favourites, frequent]);
    if (key === drawn) return;
    drawn = key;
    // Keep the keyboard where it was: on the same site, else on the tile that
    // took its place.
    const before = links();
    const at = before.findIndex((a) => a.parentElement.contains(document.activeElement));
    const tiles = [...tilesOf(favourites, true), ...tilesOf(frequent, false)].slice(0, MOST);
    const parts = [];
    if (data.on) {
      const ul = document.createElement("ul");
      ul.setAttribute("role", "list");
      ul.setAttribute("aria-label", "Favourites and frequently visited sites");
      ul.append(...tiles, addEl());
      parts.push(ul);
    }
    root.replaceChildren(...parts);
    root.hidden = !parts.length;
    const now = links();
    let current = now[0];
    if (at >= 0) {
      current = now.find((a) => a.href && a.href === before[at].href) || now[Math.min(at, now.length - 1)];
      (current || box).focus();
    }
    if (current) setStop(current);
  }

  /// `a` (and its remove button) are what Tab reaches; every other tile is an
  /// arrow key away.
  function setStop(a) {
    for (const el of root.querySelectorAll('[tabindex="0"]')) el.tabIndex = -1;
    for (const el of a.parentElement.children) el.tabIndex = 0;
  }

  /// The tile above / below `a`: the nearest one in the next row.
  function vertical(all, a, dir) {
    const place = (el) => {
      const r = el.getBoundingClientRect();
      return { el, y: Math.round(r.top), x: r.left + r.width / 2 };
    };
    const from = place(a);
    const rest = all.map(place).filter((p) => (p.y - from.y) * dir > 1);
    const row = Math.min(...rest.map((p) => Math.abs(p.y - from.y)));
    return rest
      .filter((p) => Math.abs(p.y - from.y) === row)
      .sort((p, q) => Math.abs(p.x - from.x) - Math.abs(q.x - from.x))[0]?.el;
  }

  root.addEventListener("focusin", (e) => {
    const a = e.target.closest(".site")?.firstElementChild;
    if (a) setStop(a);
  });
  root.addEventListener("keydown", (e) => {
    if (e.metaKey || e.ctrlKey || e.altKey || e.shiftKey) return;
    const a = e.target.closest(".site")?.firstElementChild;
    if (!a) return;
    const all = links();
    const i = all.indexOf(a);
    const to = {
      ArrowLeft: () => all[i - 1],
      ArrowRight: () => all[i + 1],
      ArrowUp: () => vertical(all, a, -1) || box,
      ArrowDown: () => vertical(all, a, 1),
      Home: () => all[0],
      End: () => all[all.length - 1],
    }[e.key];
    if (!to) return;
    e.preventDefault();
    to()?.focus();
  });
  // ↓ in the empty search box, with no suggestions open (those take the key
  // first): on to the tiles.
  box.addEventListener("keydown", (e) => {
    if (e.key !== "ArrowDown" || e.defaultPrevented || box.value || e.metaKey || e.altKey || e.shiftKey) return;
    const first = links()[0];
    if (!first) return;
    e.preventDefault();
    first.focus();
  });

  // Pressing the remove button leaves the focus where it is.
  root.addEventListener("mousedown", (e) => {
    if (e.target.closest(".rm")) e.preventDefault();
  });
  // (A middle click is `auxclick` in current WebKit, `click` before.)
  const click = async (e) => {
    if (e.button > 1) return;
    const add = e.target.closest(".add-site");
    if (add && e.button === 0) {
      await withPanes();
      (await import("./home_add.js")).toggle(add);
      return;
    }
    const rm = e.target.closest(".rm");
    const a = e.target.closest(".site > a");
    if (!rm && !a) return;
    e.preventDefault();
    if (a) {
      const url = a.getAttribute("href"); // as the backend gave it
      if (e.metaKey || e.ctrlKey || e.button === 1) invoke("open_url_new_tab", { url });
      else invoke("navigate", { input: url });
    } else if (e.button === 0 && rm.dataset.own) {
      const url = rm.previousElementSibling.getAttribute("href");
      const { title } = data.favourites.find((s) => s.url === url) || {};
      await invoke("remove_home_site", { url }); // (the settings change: `read`)
      offerUndo(rm.dataset.own, () => invoke("add_home_site", { url, title: title || "" }));
    } else if (e.button === 0) {
      const { host } = rm.dataset;
      await invoke("hide_home_site", { host });
      data = { ...data, frequent: data.frequent.filter((s) => s.host !== host) };
      draw();
      read(); // the next site in line may take the free place
    }
  };
  root.addEventListener("click", click);
  root.addEventListener("auxclick", click);

  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible" && Date.now() - readAt >= STALE_MS) read();
  });
  listen("settings-changed", read);
  read();
}
