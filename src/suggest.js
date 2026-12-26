// Address-bar / home-search suggestions, shared by the chrome and the new-tab
// page. Attaches to a text input and shows a dropdown of
//   - the most recent pages when the box is focused with nothing typed, and
//   - matching bookmarks + history (past searches shown as searches) while
//     typing, with a "Search for / Go to <typed text>" row first;
// plus the inline host completion ("git" → "github.com" with the rest
// selected). ↑/↓ move the highlight (filling the box Chrome-style), ↵ opens
// the highlighted row (or the typed text), Esc closes, click picks.
//
// Rendering is plain DOM, rebuilt per result set (≤ `limit` rows). The
// backend does the ranking (`suggestions` command); this file only draws.

import { brand, brandKeyFor, icon, loadBrands } from "./icons.js";
import { invoke } from "./ipc.js";
import { debounce, hostOf, paintFavicon } from "./util.js";

/// Does the typed text look like an address rather than a search? (Display
/// hint only — the backend decides for real in `url_util::to_url`.)
function looksLikeUrl(text) {
  const s = text.trim();
  if (/\s/.test(s)) return false;
  if (/^[a-z][a-z0-9+.-]*:\/\//i.test(s)) return true;
  if (/^localhost(:\d+)?(\/|$)/i.test(s)) return true;
  return /^[^\s/?#]+\.[a-z]{2,}(:\d+)?([/?#]|$)/i.test(s);
}

/// URL without scheme / `www.` / trailing slash, for the dim right-hand text.
function prettyUrl(url) {
  return url
    .replace(/^https?:\/\/(www\.)?/i, "")
    .replace(/\/$/, "")
    .slice(0, 80);
}

/// `text` in `el`, with what the typed words found in it in bold: a word's
/// start first, else anywhere.
function mark(el, text, words) {
  const low = text.toLowerCase();
  // (Lower case can be longer, "İ": then the places wouldn't fit.)
  const hits = low.length === text.length ? words.map((w) => {
    let at = low.indexOf(w);
    for (let i = at; i >= 0; i = low.indexOf(w, i + 1)) {
      if (i === 0 || !/[\p{L}\p{N}]/u.test(low[i - 1])) {
        at = i;
        break;
      }
    }
    return [at, at + w.length];
  }).filter(([at]) => at >= 0).sort((a, b) => a[0] - b[0]) : [];
  let done = 0;
  const parts = [];
  for (const [from, to] of hits) {
    if (from < done) continue;
    const b = document.createElement("b");
    b.textContent = text.slice(from, to);
    parts.push(text.slice(done, from), b);
    done = to;
  }
  el.replaceChildren(...parts, text.slice(done));
}

let panels = 0;

/**
 * @param {HTMLInputElement} input
 * @param {object} opts
 * @param {(text: string, how: {newTab: boolean, typed: boolean}) => void} opts.onNavigate
 *        open what the user chose (`newTab` for ⌘↵ / ⌥↵ / ⌘-click; `typed`
 *        when it is text the user typed into the box — not a row, a paste
 *        or a drop: only then does HTTPS-first take an `http://` as meant)
 * @param {(rect: {right: number, bottom: number} | null) => void} [opts.onLayout]
 *        area the open dropdown may cover / null when hidden (the chrome uses
 *        it to grow its webview over the page)
 * @param {number} [opts.limit]      max rows from the backend
 * @param {number} [opts.minWidth]   dropdown is at least this wide
 * @param {Element} [opts.anchor]    box the dropdown hangs from (default: the
 *        input) — its left edge and width; see suggest.css for row alignment
 * @param {string} [opts.className]  extra class on the dropdown panel
 * @param {() => string} [opts.engine]  name of the search engine ↵ asks
 * @param {boolean} [opts.inline]    inline host completion while typing
 * @param {boolean} [opts.showOnFocus]  open the recent list on focus (off for a
 *        box that is auto-focused on load — it then opens on click / typing)
 */
export function attachSuggest(
  input,
  {
    onNavigate,
    onLayout,
    limit = 8,
    minWidth = 360,
    inline = true,
    showOnFocus = true,
    anchor = input,
    className = "",
    engine = () => "",
  }
) {
  const panel = document.createElement("div");
  panel.className = className ? `suggest ${className}` : "suggest";
  // For VoiceOver: a list that belongs to the field.
  panel.id = `suggest-${++panels}`;
  panel.setAttribute("role", "listbox");
  panel.setAttribute("aria-label", "Suggestions");
  input.setAttribute("role", "combobox");
  input.setAttribute("aria-autocomplete", inline ? "both" : "list");
  input.setAttribute("aria-controls", panel.id);
  input.setAttribute("aria-expanded", "false");
  document.body.appendChild(panel);

  let open = false;
  let rows = []; // [{kind, url, title, favicon, query}] — rows[0] is the typed row when text is non-empty
  let sel = -1;
  let typed = ""; // what the user actually typed (restored when arrowing back)
  let original = ""; // box content when it was focused (the current URL)
  let seq = 0; // ignore stale lookups
  let reported = ""; // last area passed to onLayout
  // Did the user type what the box holds? `keyed` is the text as last typed
  // (null: the box holds something else — the page URL, a row, a paste); a
  // paste or drop taints the text until all of it is replaced.
  let keyed = null;
  let pasted = false;
  const isTyped = () => keyed !== null && input.value === keyed;

  // The area reported to `onLayout` is the panel's *maximum* height (its CSS
  // max-height), not its current one: the row count changes on nearly every
  // keystroke, and each change used to resize the chrome webview over the
  // page — a repaint per key, felt as typing lag. Now it is sized once when
  // the dropdown opens and once when it closes.
  function place() {
    const r = anchor.getBoundingClientRect();
    const left = Math.max(4, r.left);
    const top = r.bottom + 6;
    panel.style.left = `${left}px`;
    panel.style.top = `${top}px`;
    panel.style.width = `${Math.max(r.width, minWidth)}px`;
    if (!onLayout) return;
    // (Not its client rect: that is smaller while the panel zooms in.)
    const height = panel.offsetHeight;
    const maxH = parseFloat(getComputedStyle(panel).maxHeight) || height;
    const area = { right: left + panel.offsetWidth, bottom: top + Math.max(height, maxH) };
    const key = `${Math.ceil(area.right)}x${Math.ceil(area.bottom)}`;
    if (key !== reported) {
      reported = key;
      onLayout(area);
    }
  }

  function hide() {
    if (!open) return;
    open = false;
    sel = -1;
    rows = [];
    panel.classList.remove("show");
    panel.replaceChildren();
    input.setAttribute("aria-expanded", "false");
    input.removeAttribute("aria-activedescendant");
    reported = "";
    onLayout?.(null);
  }

  function rowEl(row, i) {
    const el = document.createElement("div");
    el.className = "sg-row" + (i === sel ? " sel" : "");
    el.dataset.i = i;
    el.id = `${panel.id}-${i}`;
    el.setAttribute("role", "option");
    el.setAttribute("aria-selected", String(i === sel));
    const words = typed.trim().toLowerCase().split(/\s+/).filter(Boolean);
    const glyph = document.createElement("span");
    glyph.className = "sg-icon";
    const title = document.createElement("span");
    title.className = "sg-title";
    const sub = document.createElement("span");
    sub.className = "sg-url";
    const subText = document.createElement("span");
    sub.append(subText);
    const extra = [];
    let starred = null;
    if (row.kind === "typed" && row.bang) {
      // A `!bang`: say where ↵ goes ("Search Wikipedia for rust"), with the
      // site's brand mark when Simple Icons has one (loaded on first use).
      el.classList.add("sg-bang");
      const markFor = () => brand(brandKeyFor(row.bang.url));
      const mark = markFor();
      if (mark) glyph.innerHTML = mark;
      else if (row.bang.favicon) paintFavicon(glyph, row.bang.favicon);
      else {
        glyph.innerHTML = icon("search");
        loadBrands().then(() => {
          const m = markFor();
          if (m && glyph.isConnected) glyph.innerHTML = m;
        }, () => {});
      }
      title.textContent = row.bang.title;
      subText.textContent = prettyUrl(row.bang.url);
    } else if (row.kind === "typed") {
      const url = looksLikeUrl(row.query);
      glyph.innerHTML = icon(url ? "arrow-right" : "search");
      title.textContent = row.query;
      subText.textContent = url ? "Go to address" : `Search with ${engine()}`.replace(/ with $/, "");
    } else if (row.kind === "search") {
      glyph.innerHTML = icon("search");
      mark(title, row.query, words);
      subText.textContent = "Search again";
    } else if (row.kind === "tab") {
      if (row.favicon) paintFavicon(glyph, row.favicon);
      else glyph.innerHTML = icon("app-window");
      mark(title, row.title || hostOf(row.url), words);
      // (A page's title can say anything: whose it is stands beside it.)
      mark(subText, hostOf(row.url).replace(/^www\./, ""), words);
      const go = document.createElement("span");
      go.className = "sg-do";
      go.textContent = "Switch to tab";
      extra.push(go);
      // An open tab in a group: "· ● Name" in the group's colour
      // ([name, colour]).
      if (row.group) {
        const [name, color] = row.group;
        const group = document.createElement("span");
        group.className = "sg-group";
        group.dataset.g = color;
        const dot = document.createElement("span");
        dot.className = "sg-gdot";
        group.append(" · ", dot, name);
        sub.append(group);
      }
    } else {
      if (row.favicon) paintFavicon(glyph, row.favicon);
      else glyph.innerHTML = icon(row.kind === "bookmark" ? "star" : "globe");
      mark(title, row.title || hostOf(row.url), words);
      mark(subText, prettyUrl(row.url), words);
      if (row.kind === "bookmark") {
        const star = document.createElement("span");
        star.className = "sg-star";
        star.title = "Bookmark";
        star.innerHTML = icon("star", { filled: true });
        starred = star;
      }
    }
    el.append(glyph, title, ...(starred ? [starred] : []), sub, ...extra);
    return el;
  }

  function render() {
    const kids = [];
    if (rows.length && rows[0].kind !== "typed") {
      const head = document.createElement("div");
      head.className = "sg-head";
      head.textContent = "Recent";
      kids.push(head);
    }
    rows.forEach((r, i) => kids.push(rowEl(r, i)));
    panel.replaceChildren(...kids);
    panel.classList.toggle("found", !!typed.trim());
    if (!open) {
      open = true;
      panel.classList.add("show");
      input.setAttribute("aria-expanded", "true");
    }
    tellSel();
    place();
  }

  /// Repaint only the highlight (arrow keys / hover).
  function paintSel() {
    for (const el of panel.children) {
      if (el.dataset.i !== undefined) {
        const on = parseInt(el.dataset.i, 10) === sel;
        el.classList.toggle("sel", on);
        el.setAttribute("aria-selected", String(on));
      }
    }
    tellSel();
  }

  function tellSel() {
    if (sel < 0) input.removeAttribute("aria-activedescendant");
    else input.setAttribute("aria-activedescendant", `${panel.id}-${sel}`);
  }

  /// Text a row stands for (what ↵ opens / the box shows when arrowed onto).
  const rowText = (r) => (r.kind === "typed" || r.kind === "search" ? r.query : r.url);

  const lookup = debounce(async (text) => {
    const my = ++seq;
    let list;
    try {
      list = await invoke("suggestions", { query: text, limit });
    } catch {
      list = [];
    }
    if (my !== seq || document.activeElement !== input) return;
    // The box may have changed meanwhile; `typed` tracks the raw text.
    const now = typed.trim();
    if (now !== text.trim()) return;
    // The backend's `!bang` row (always first) becomes the typed row's label;
    // ↵ still opens the typed text, which the backend resolves the same way.
    const bang = list[0]?.kind === "bang" ? list.shift() : null;
    rows = now ? [{ kind: "typed", query: now, bang }, ...list] : list;
    if (rows.length === 0) {
      hide();
      return;
    }
    sel = now ? 0 : -1;
    render();
  }, 50);

  function query(text) {
    typed = text;
    lookup(text);
  }

  // Inline completion, debounced so fast typing doesn't queue a lookup per key.
  const complete = debounce(async (text) => {
    const s = await invoke("suggest", { prefix: text });
    if (
      !s ||
      input.value !== text || // user kept typing
      document.activeElement !== input ||
      !s.toLowerCase().startsWith(text.toLowerCase())
    ) {
      return;
    }
    input.value = text + s.slice(text.length);
    input.setSelectionRange(text.length, s.length);
    // Completing what the user typed: still theirs.
    if (keyed === text) keyed = input.value;
    // The typed row now stands for the completed address.
    if (open && rows[0]?.kind === "typed") {
      rows[0].query = input.value;
      panel.querySelector('.sg-row[data-i="0"]')?.replaceWith(rowEl(rows[0], 0));
    }
  }, 60);

  function pick(row, newTab = false) {
    // An open tab: switch to it (whichever window it is in).
    if (row.kind === "tab" && !newTab) {
      hide();
      input.blur();
      invoke("select_tab", { id: row.tab });
      return;
    }
    // The typed row opens whatever the box holds (incl. an inline completion).
    const text = row.kind === "typed" ? input.value : rowText(row);
    const typedText = row.kind === "typed" && isTyped();
    hide();
    keyed = null;
    if (text.trim()) onNavigate(text, { newTab, typed: typedText });
  }

  function move(delta) {
    if (!open || rows.length === 0) return;
    const n = rows.length;
    const hasTyped = rows[0].kind === "typed";
    // In the recent list (nothing typed) the box itself is a position too:
    // ↓ from it goes to the first row, ↑ from the first row back to it.
    if (sel < 0) sel = delta > 0 ? 0 : n - 1;
    else if (sel === 0 && delta < 0 && !hasTyped) sel = -1;
    else sel = (sel + delta + n) % n;
    paintSel();
    const r = rows[sel];
    input.value = sel < 0 ? original : r.kind === "typed" ? typed : rowText(r);
    input.setSelectionRange(input.value.length, input.value.length);
    // Back on the typed row: the raw typed text (without its completion).
    if (sel >= 0 && r.kind === "typed" && keyed?.startsWith(typed)) keyed = typed;
  }

  // ---- wiring ---------------------------------------------------------------
  // Focusing shows recent pages whatever the box holds (the current URL
  // stays selected for overtyping); typing filters.
  input.addEventListener("focus", () => {
    original = input.value;
    // What is there already isn't the user's typing: an `http://` address
    // with only its end edited is still the page's.
    if (original !== keyed) pasted = original !== "";
    if (showOnFocus) query("");
  });
  // Clicking into an already-focused box (re)opens the list.
  input.addEventListener("click", () => {
    if (!open && document.activeElement === input) query(input.value === original ? "" : input.value);
  });
  input.addEventListener("blur", hide);
  // Replacing all of the box (the selected URL after focus, or an empty
  // box) starts afresh.
  input.addEventListener("beforeinput", () => {
    if (input.selectionStart === 0 && input.selectionEnd === input.value.length) pasted = false;
  });
  input.addEventListener("input", (e) => {
    const text = input.value;
    // Keys (typing, deleting, an input method) keep the text the user's; a
    // paste, drop, undo or autocorrection taints it.
    if (!/^(insertText|insertCompositionText|insertTranspose|delete)/.test(e.inputType || "")) {
      pasted = true;
    }
    keyed = pasted ? null : text;
    query(text);
    // Only complete while *typing* forward at the end of the text — never
    // after a paste or drop (a pasted link must stay exactly as pasted, not
    // grow a selected "completion" that ↵ would then open).
    if (inline && e.inputType === "insertText" && input.selectionEnd === text.length) {
      complete(text);
    }
  });
  input.addEventListener("keydown", (e) => {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      if (!open) return;
      e.preventDefault();
      move(e.key === "ArrowDown" ? 1 : -1);
    } else if (e.key === "Enter") {
      e.preventDefault();
      e.stopImmediatePropagation();
      // ⌘↵ / ⌥↵ open in a new tab (Safari / Chrome).
      const newTab = e.metaKey || e.altKey;
      if (open && sel >= 0 && rows[sel]) pick(rows[sel], newTab);
      else {
        const text = input.value;
        const typedText = isTyped();
        hide();
        keyed = null;
        if (text.trim()) onNavigate(text, { newTab, typed: typedText });
      }
    } else if (e.key === "Escape" && open) {
      e.preventDefault();
      e.stopImmediatePropagation();
      hide();
    }
  });
  // Keep focus in the box while clicking a row (no blur → no hide).
  panel.addEventListener("mousedown", (e) => e.preventDefault());
  panel.addEventListener("click", (e) => {
    const el = e.target.closest(".sg-row");
    if (el) pick(rows[parseInt(el.dataset.i, 10)], e.metaKey);
  });
  panel.addEventListener("mouseover", (e) => {
    const el = e.target.closest(".sg-row");
    if (!el) return;
    sel = parseInt(el.dataset.i, 10);
    paintSel();
  });
  window.addEventListener("resize", () => open && place());

  return { hide, isOpen: () => open, isTyped };
}
