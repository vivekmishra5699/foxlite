// History page. Lists visits newest-first, grouped by day, with search + clear.
// A search also goes through the text of the pages that were read
// (`search_pages`): those that say it come first, each with the place where.
//
// The backend pages the list (`get_history(offset, limit, query)`), so opening
// this page never serialises or renders thousands of rows: the first page
// renders immediately and more rows stream in as you scroll. Favicons come
// from the app's own cache (what the sites themselves reported).

import { followAppearance } from "./appearance.js";
import { icon, paintIcons } from "./icons.js";
import { invoke } from "./ipc.js";
import { timeFormat } from "./timefmt.js";
import { debounce, hostOf, paintFavicon } from "./util.js";

const PAGE = 150;
const DEL_ICON = icon("x");
paintIcons(); // the search field's glyph

/// How many pages that say it are shown at first, and with each "Show more".
const SAID = 3;
const SAID_MORE = 10;

const foundEl = document.getElementById("found");
const saidEl = document.getElementById("said");
const listEl = document.getElementById("list");
const searchEl = document.getElementById("search");

// One formatter each, built once (constructing Intl objects per row is slow).
const timeFmt = timeFormat();
const dayFmt = new Intl.DateTimeFormat([], { weekday: "long", month: "long", day: "numeric" });
const dayYearFmt = new Intl.DateTimeFormat([], { weekday: "long", year: "numeric", month: "long", day: "numeric" });

/// Local calendar day index for an epoch-seconds timestamp.
function dayIndex(ts) {
  const d = new Date(ts * 1000);
  return Math.floor((ts - d.getTimezoneOffset() * 60) / 86400);
}
/// What a day is called, and its date where the name doesn't say it.
function dayLabel(ts) {
  const now = new Date();
  const day = new Date(ts * 1000);
  const date = (day.getFullYear() === now.getFullYear() ? dayFmt : dayYearFmt).format(day);
  const ago = dayIndex(now / 1000) - dayIndex(ts);
  return ago === 0 ? ["Today", date] : ago === 1 ? ["Yesterday", date] : [date, ""];
}

// Current listing: query, how many rows are shown, whether more exist.
let query = "";
let shown = 0;
let total = 0;
let lastDay = null; // the last day listed: its index and its <ul>
let loading = false;
let sentinel = null;

function row(e, favicons) {
  const host = hostOf(e.url);
  const site = host.replace(/^www\./, "");
  const title = e.title?.trim();
  const li = document.createElement("li");
  li.className = "item";
  const a = document.createElement("a");
  a.href = e.url;
  a.tabIndex = -1; // one stop for the whole list (setStop); ↑ / ↓ move in it

  const fav = document.createElement("span");
  fav.className = "fav";
  paintFavicon(fav, favicons[host.split(":")[0]]);

  // A page without a title goes by its address.
  const t = document.createElement("span");
  t.className = "t";
  t.textContent = title || e.url.replace(/^https?:\/\/(www\.)?/i, "").replace(/\/$/, "");
  a.append(fav, t);
  if (title && title !== site) {
    const u = document.createElement("span");
    u.className = "u";
    u.textContent = site;
    a.append(u);
  }

  const time = document.createElement("span");
  time.className = "time";
  time.textContent = timeFmt.format(new Date(e.ts * 1000));
  a.append(time);

  // Remove this visit.
  const del = document.createElement("button");
  del.className = "ghost del";
  del.type = "button";
  del.tabIndex = -1;
  del.title = "Remove from history";
  del.setAttribute("aria-label", `Remove ${t.textContent} from history`);
  del.innerHTML = DEL_ICON;
  del.dataset.ts = e.ts;

  li.append(a, del);
  return li;
}

function daySection(ts) {
  const [name, date] = dayLabel(ts);
  const sec = document.createElement("section");
  sec.className = "day";
  const h = document.createElement("h2");
  h.textContent = name;
  if (date) {
    const d = document.createElement("span");
    d.textContent = date;
    h.append(d);
  }
  const ul = document.createElement("ul");
  ul.setAttribute("role", "list");
  sec.append(h, ul);
  stuckObserver.observe(h);
  return sec;
}

// A heading that sticks to the top is cut by a line 1px below it: it covers
// rows then and gets a background.
const stuckObserver = new IntersectionObserver(
  (entries) => {
    for (const { target, isIntersecting, intersectionRatio, boundingClientRect } of entries) {
      target.classList.toggle("stuck", isIntersecting && intersectionRatio < 1 && boundingClientRect.top < 2);
    }
  },
  { rootMargin: "-1px 0px 0px 0px", threshold: [0, 1] }
);

const links = () => [...foundEl.querySelectorAll(".item > a")];

/// The row Tab reaches (with its remove button).
function setStop(a) {
  for (const el of foundEl.querySelectorAll('.item > [tabindex="0"]')) el.tabIndex = -1;
  for (const el of a.parentElement.children) el.tabIndex = 0;
}
foundEl.addEventListener("focusin", (e) => {
  const a = e.target.closest(".item")?.firstElementChild;
  if (a) setStop(a);
});
foundEl.addEventListener("keydown", (e) => {
  const a = e.target.closest(".item")?.firstElementChild;
  const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
  if (!a || !step || e.metaKey || e.ctrlKey || e.altKey || e.shiftKey) return;
  e.preventDefault();
  const all = links();
  (all[all.indexOf(a) + step] || (step < 0 ? searchEl : a)).focus();
});
// ↓ in the search field: on to the list.
searchEl.addEventListener("keydown", (e) => {
  const first = e.key === "ArrowDown" && links()[0];
  if (!first) return;
  e.preventDefault();
  first.focus();
});

/// Take a removed visit off the page.
function drop(item) {
  const day = item.closest(".day");
  const all = links();
  const i = all.indexOf(item.firstElementChild);
  const next = all[i + 1] || all[i - 1];
  const hadFocus = item.contains(document.activeElement);
  const wasStop = item.firstElementChild.tabIndex === 0;
  item.remove();
  if (!day) {
    // (One of the pages that say it: the next in line takes its place.)
    if (hadFocus) (next || searchEl).focus();
    showSaid(query, saidEl.querySelectorAll(".item").length + 1);
    return;
  }
  shown -= 1;
  total -= 1;
  if (!day.querySelector(".item")) {
    if (lastDay?.ul === day.lastElementChild) lastDay = null;
    day.remove();
  }
  if (next && wasStop) setStop(next);
  if (hadFocus) (next || searchEl).focus();
  if (shown === 0) reset(query); // more to load, or nothing left
}

// Navigation is delegated: one listener for every row. (A middle click is
// `auxclick` in current WebKit, `click` before.)
async function onClick(ev) {
  if (ev.button > 1) return;
  const item = ev.target.closest(".item");
  if (!item) return;
  ev.preventDefault();
  const url = item.firstElementChild.getAttribute("href");
  const del = ev.target.closest(".del");
  if (del) {
    if (ev.button !== 0) return;
    if (item.classList.contains("page")) await invoke("forget_read_page", { url: item.dataset.url });
    else await invoke("delete_history_entry", { url, ts: parseInt(del.dataset.ts, 10) });
    if (item.isConnected) drop(item);
    return;
  }
  // ⌘-click or middle click: new tab, like a link.
  if (ev.metaKey || ev.button === 1) invoke("open_url_new_tab", { url });
  else invoke("navigate", { input: url });
}
foundEl.addEventListener("click", onClick);
foundEl.addEventListener("auxclick", onClick);

// ---- what pages said ----------------------------------------------------------

const whenFmt = new Intl.DateTimeFormat([], { day: "numeric", month: "short" });
const whenYearFmt = new Intl.DateTimeFormat([], { day: "numeric", month: "short", year: "numeric" });

/// When a page was read, short: "14:05", "Yesterday", "3 May", "3 May 2024".
function when(ts) {
  const ago = dayIndex(Date.now() / 1000) - dayIndex(ts);
  const day = new Date(ts * 1000);
  if (ago === 0) return timeFmt.format(day);
  if (ago === 1) return "Yesterday";
  return (day.getFullYear() === new Date().getFullYear() ? whenFmt : whenYearFmt).format(day);
}

/// A page that says it: like a visit, and the place in its text. It opens
/// there.
function pageRow(p, favicons) {
  const li = row({ url: p.url, title: p.title, ts: p.ts }, favicons);
  li.classList.add("page");
  li.dataset.url = p.url;
  const a = li.firstElementChild;
  a.href = p.open;
  const [fav, ...rest] = a.children;
  a.querySelector(".time").textContent = when(p.ts);
  const top = document.createElement("span");
  top.className = "top";
  top.append(...rest);
  const quote = document.createElement("p");
  quote.className = "quote";
  for (const { text, hit } of p.snippet) {
    if (!hit) quote.append(text);
    else {
      const m = document.createElement("mark");
      m.textContent = text;
      quote.append(m);
    }
  }
  a.replaceChildren(fav, top, quote);
  const del = li.querySelector(".del");
  del.title = "Forget what this page said";
  del.setAttribute("aria-label", `Forget what ${p.title || p.url} said`);
  return li;
}

let saidTotal = 0;

/// The best `count` pages that say `q`.
async function showSaid(q, count = SAID) {
  if (!q) {
    saidTotal = 0;
    saidEl.hidden = true;
    saidEl.replaceChildren();
    return;
  }
  const found = await invoke("search_pages", { query: q, offset: 0, limit: count }).catch(() => null);
  if (!found || q !== query) return; // (typed on since)
  saidTotal = found.total;
  saidEl.hidden = !found.total;
  if (!found.total) {
    saidEl.replaceChildren();
    showEmpty();
    return;
  }
  const h = document.createElement("h2");
  h.textContent = "What pages said";
  const n = document.createElement("span");
  n.textContent = found.total === 1 ? "1 page" : `${found.total} pages`;
  h.append(n);
  const ul = document.createElement("ul");
  ul.setAttribute("role", "list");
  ul.append(...found.hits.map((p) => pageRow(p, found.favicons)));
  const parts = [h, ul];
  if (found.total > found.hits.length && count < 50) {
    const more = document.createElement("button");
    more.type = "button";
    more.id = "more-said";
    more.textContent = "Show more";
    more.addEventListener("click", async () => {
      const at = found.hits.length;
      await showSaid(q, count + SAID_MORE);
      saidEl.querySelectorAll(".item > a")[at]?.focus();
    });
    parts.push(more);
  }
  saidEl.replaceChildren(...parts);
  showEmpty();
  const first = links()[0];
  if (first && !foundEl.querySelector('.item > [tabindex="0"]')) setStop(first);
}

/// "Nothing found" is only true if no page says it either.
function showEmpty() {
  const none = listEl.querySelector(".empty");
  if (none) none.hidden = saidTotal > 0;
}

/// The page without visits: nothing kept yet, or nothing that matches.
function emptyEl(q) {
  const el = document.createElement("div");
  el.className = "empty";
  el.innerHTML = icon(q ? "search" : "history");
  const h = document.createElement("h2");
  h.textContent = q ? `Nothing found for “${q.length > 60 ? `${q.slice(0, 60)}…` : q}”` : "No history yet";
  const p = document.createElement("p");
  p.textContent = q
    ? "Try fewer words, or others the page may have used."
    : "Pages you visit show up here. Private tabs leave nothing behind.";
  el.append(h, p);
  if (q) {
    const all = document.createElement("button");
    all.type = "button";
    all.textContent = "Show all history";
    all.addEventListener("click", () => {
      searchEl.value = "";
      searchEl.focus();
      reset();
    });
    el.append(all);
  }
  return el;
}

const observer = new IntersectionObserver((entries) => {
  if (entries.some((en) => en.isIntersecting)) loadMore();
});

/// Fetch and append the next page for the current query.
async function loadMore() {
  if (loading || (shown > 0 && shown >= total)) return;
  loading = true;
  const q = query;
  const page = await invoke("get_history", { offset: shown, limit: PAGE, query: q });
  if (q !== query) {
    // A newer search superseded this request: drop it and load for the new one.
    loading = false;
    loadMore();
    return;
  }
  total = page.total;
  const frag = document.createDocumentFragment();
  for (const e of page.entries) {
    const idx = dayIndex(e.ts);
    if (idx !== lastDay?.idx) {
      const sec = daySection(e.ts);
      frag.appendChild(sec);
      lastDay = { idx, ul: sec.lastElementChild };
    }
    lastDay.ul.appendChild(row(e, page.favicons));
  }
  const first = shown === 0;
  shown += page.entries.length;
  if (sentinel) sentinel.remove();
  if (shown === 0) frag.appendChild(emptyEl(q));
  listEl.appendChild(frag);
  showEmpty();
  if (first && shown) setStop(links()[0]);
  if (shown < total) {
    // Sentinel just below the last row: scrolling to it loads the next page.
    sentinel = document.createElement("div");
    sentinel.className = "more";
    listEl.appendChild(sentinel);
    observer.observe(sentinel);
  }
  loading = false;
}

/// Start over with a new query.
function reset(q = "") {
  query = q;
  shown = 0;
  total = 0;
  lastDay = null;
  if (sentinel) observer.unobserve(sentinel);
  sentinel = null;
  stuckObserver.disconnect();
  listEl.replaceChildren();
  loadMore();
  showSaid(q);
}

searchEl.addEventListener("input", debounce((e) => reset(e.target.value.trim()), 120));

const rangeEl = document.getElementById("clear-range");
rangeEl.addEventListener("change", async () => {
  const range = rangeEl.value;
  rangeEl.selectedIndex = 0;
  const what = {
    hour: "the last hour of",
    day: "the last 24 hours of",
    week: "the last 7 days of",
    all: "all",
  }[range];
  if (!what || !confirm(`Clear ${what} your browsing history? This can't be undone.`)) return;
  await invoke("clear_history_range", { range });
  reset(query);
});

followAppearance();
reset();
