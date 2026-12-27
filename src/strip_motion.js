// How the tab strip moves (chrome.js renderTabs decides what does).
//
// Everything is the strip's own layout, changing over a fifth of a second:
//   opening   a tab takes its room little by little, so its neighbours and
//             the "+" make way for it — nothing jumps, nothing overlaps
//   closing   the tab stays as a `.tab-ghost` (nothing counts or hits it)
//             until its room has closed
//   moving    the tabs glide from where they were (FLIP)
// Each tab has its own animation. One that is still opening when the next one
// takes over goes on from where it is, to the room it has now. All of it is
// skipped with "reduce motion".
//
// Closing tabs with the mouse in a full row: the others keep their width
// until the pointer has left the strip, so the next × comes to lie under it.

const HOLD_AFTER = 260; // ms the pointer is away before the widths change

export function stripMotion(tabsEl, bar) {
  const calm = window.matchMedia("(prefers-reduced-motion: reduce)");
  const vertical = () => document.body.classList.contains("vertical");
  const px = (v) => `${v}px`;

  let timing = null;
  function how() {
    if (!timing) {
      const s = getComputedStyle(document.documentElement);
      const ms = parseFloat(s.getPropertyValue("--dur-move"));
      timing = { duration: ms > 0 ? ms : 220, easing: s.getPropertyValue("--ease-move").trim() || "ease-out" };
    }
    return timing;
  }

  const tabs = () => [...tabsEl.children].filter((el) => el.matches(".tab:not(.pinned):not(.folded)"));
  const width = (el) => el.getBoundingClientRect().width;

  /// Where everything is, before it changes (null: nothing is to move).
  function rects() {
    if (calm.matches) return null;
    return new Map([...tabsEl.children].map((el) => [el, el.getBoundingClientRect()]));
  }

  /// A tab without any room, gap included.
  function shut() {
    if (vertical()) return { height: "0px", marginTop: "0px", marginBottom: "0px", opacity: 0 };
    const gap = parseFloat(getComputedStyle(tabsEl).columnGap) || 0;
    return {
      maxWidth: "0px",
      minWidth: "0px",
      paddingLeft: "0px",
      paddingRight: "0px",
      marginLeft: "0px",
      marginRight: px(-gap),
      opacity: 0,
    };
  }

  const entering = new Map(); // tab → its animation, while it opens

  /// The tabs that are still opening, and how far each is. Asked before
  /// anything about them changes.
  function growing() {
    const all = new Map();
    if (vertical()) return all;
    for (const el of entering.keys()) {
      const { paddingLeft, paddingRight, marginRight, opacity } = getComputedStyle(el);
      const w = px(width(el));
      all.set(el, { maxWidth: w, minWidth: w, paddingLeft, paddingRight, marginRight, opacity });
    }
    return all;
  }

  /// Under it is a part of its group's line (tabs.css), which stays whole
  /// while the tab itself appears or fades.
  const lined = (el) => !vertical() && el.matches(".grouped, .gchip:not(.collapsed)");
  const NO_GLASS = { backgroundColor: "transparent", boxShadow: "none" };

  function enter(el, from, to) {
    const end = vertical() ? {} : { maxWidth: px(to) };
    const { opacity, ...room } = from;
    const line = lined(el);
    // (One that was on its way already goes on appearing.)
    if (line && opacity < 1) {
      el.animate([NO_GLASS, {}], how());
      for (const part of el.children) part.animate([{ opacity }, {}], how());
    }
    const a = el.animate([line ? room : from, { ...end, offset: 1 }], how());
    entering.set(el, a);
    el.classList.add("entering");
    a.onfinish = a.oncancel = () => {
      if (entering.get(el) !== a) return;
      entering.delete(el);
      el.classList.remove("entering");
    };
  }

  /// `els` are new in the strip: they grow in, all at once. `under`: those
  /// that were on their way (`growing`), which may get another room now.
  function grow(els, under = new Map()) {
    if (calm.matches || !(els.length || under.size)) return;
    const none = shut();
    const from = new Map(els.map((el) => [el, none]));
    for (const [el, at] of under) {
      if (!el.isConnected || el.matches(".tab-ghost")) continue;
      const a = entering.get(el);
      entering.delete(el);
      a?.cancel();
      from.set(el, at);
    }
    // How large they will be, once what is on its way out is gone.
    const rest = held ? new Map(tabs().map((el) => [el, width(el)])) : null;
    const ghosts = tabsEl.querySelectorAll(".tab-ghost");
    for (const g of ghosts) g.style.display = "none";
    if (els.length) letGo();
    const to = new Map([...from.keys()].map((el) => [el, width(el)]));
    if (rest && !held) widen(rest, [...from.keys()]);
    for (const g of ghosts) g.style.display = "flex";
    // (No width: folded away in a collapsed group.)
    for (const [el, at] of from) if (to.get(el)) enter(el, at, to.get(el));
    follow();
  }

  // What makes a tab look as it does, and the same of its parts: a ghost
  // stays that way whatever the strip's styles say about tabs.
  const LOOK = ["display", "alignItems", "justifyContent", "columnGap", "height", "paddingLeft", "paddingRight"];
  LOOK.push("borderRadius", "backgroundColor", "boxShadow", "color", "fontSize", "fontWeight", "marginLeft", "marginTop", "marginBottom");
  const PART = ["display", "color", "opacity", "fontWeight", "height", "position", "left", "top"];
  PART.push("marginLeft", "marginRight", "marginTop", "marginBottom");

  /// `el` closes: it shrinks away where it is. `rect`: where it was. With
  /// `copy` a copy of it does (its group is folded, it stays a tab).
  function shrink(el, rect, copy = false) {
    if (calm.matches || !rect?.width || !el.isConnected) {
      if (!copy) el.remove();
      return;
    }
    const pick = (from, props) => {
      const s = getComputedStyle(from);
      return Object.fromEntries(props.map((p) => [p, s[p]]));
    };
    const look = pick(el, LOOK);
    const parts = [...el.children].map((c) => ({ ...pick(c, PART), width: px(width(c)), flex: "none" }));
    const ghost = copy ? el.cloneNode(true) : el;
    for (const a of ghost.getAnimations?.() ?? []) a.cancel();
    const line = lined(el) && !el.matches(".gchip");
    const last = el.matches(".g-last");
    ghost.className = "tab-ghost";
    ghost.classList.toggle("grouped", line);
    ghost.classList.toggle("g-last", line && last);
    for (const a of ["data-id", "data-gid", "draggable", "role", "title", "aria-label", "aria-selected"]) {
      ghost.removeAttribute(a);
    }
    ghost.setAttribute("aria-hidden", "true");
    const size = vertical() ? { flex: "0 0 100%" } : { flex: `0 0 ${px(rect.width)}`, maxWidth: px(rect.width) };
    Object.assign(ghost.style, look, size);
    [...ghost.children].forEach((c, i) => Object.assign(c.style, parts[i]));
    if (copy) el.before(ghost);
    const { duration, easing } = how();
    const { opacity, ...none } = shut();
    const fade = { duration: duration * 0.6, easing: "ease-out", fill: "forwards" };
    if (line) ghost.animate([{}, NO_GLASS], fade);
    for (const part of line ? ghost.children : [ghost]) part.animate([{}, { opacity }], fade);
    const a = ghost.animate([{}, none], { duration, easing, fill: "forwards" });
    a.onfinish = a.oncancel = () => {
      ghost.remove();
      edges();
    };
    follow();
  }

  /// The tabs changed places: from `first` to where they are now.
  function glide(first, els) {
    if (calm.matches) return;
    for (const el of els) {
      const a = first.get(el);
      const b = el.getBoundingClientRect();
      if (!a?.width || !b.width) continue; // folded away then, or now
      const [dx, dy] = [a.left - b.left, a.top - b.top];
      if (Math.abs(dx) < 1 && Math.abs(dy) < 1) continue;
      el.animate([{ transform: `translate(${px(dx)}, ${px(dy)})` }, { transform: "none" }], how());
    }
  }

  // ---- the widths wait for the pointer to leave ----
  let held = false;
  let pressed = -Infinity; // when a mouse button last went down in the strip
  let leaving = 0;
  tabsEl.addEventListener("mousedown", () => (pressed = performance.now()), true);

  /// `closed` tabs are about to go; `first`: where everything is.
  function hold(first, closed) {
    clearTimeout(leaving);
    if (held || !first || vertical() || !bar.matches(":hover")) return;
    if (performance.now() - pressed > 1000) return; // closed by a shortcut
    const all = tabs();
    // (The last one's × stays where it is when the others widen.)
    if (!all.length || closed.includes(all.at(-1))) return;
    const resting = all.find((el) => !el.matches(".active, .split-l, .split-r") && !closed.includes(el));
    const w = resting && first.get(resting)?.width;
    if (!w || w >= parseFloat(getComputedStyle(resting).flexBasis) - 1) return;
    held = true;
    tabsEl.style.setProperty("--tab-max", px(w));
    tabsEl.classList.add("held");
  }

  function letGo() {
    clearTimeout(leaving);
    held = false;
    tabsEl.classList.remove("held");
  }

  /// The tabs grow from the widths in `from` to what they may have now.
  function widen(from, but = []) {
    const now = [...from.keys()].filter((el) => el.isConnected && !but.includes(el)).map((el) => [el, width(el)]);
    for (const [el, w] of now) {
      const was = from.get(el);
      if (Math.abs(w - was) > 0.5) el.animate([{ maxWidth: px(was) }, { maxWidth: px(w) }], how());
    }
  }

  function release() {
    if (!held) return;
    const from = calm.matches ? null : new Map(tabs().map((el) => [el, width(el)]));
    letGo();
    if (from) widen(from);
    follow();
  }
  bar.addEventListener("mouseleave", () => {
    clearTimeout(leaving);
    if (held) leaving = setTimeout(release, HOLD_AFTER);
  });
  bar.addEventListener("mouseenter", () => clearTimeout(leaving));
  window.addEventListener("resize", letGo);

  // ---- more tabs than there is room for ----
  let kept = null; // the tab that stays in view
  let until = 0;

  /// Are there more than fit? (A tab without room yet still sticks out by
  /// its gap.)
  const over = () =>
    tabsEl.scrollWidth > tabsEl.clientWidth + 6 || tabsEl.scrollHeight > tabsEl.clientHeight + 6;
  const bring = (el, behavior) => el.scrollIntoView({ inline: "nearest", block: "nearest", behavior });

  /// Bring `el` into view; it stays there while the strip moves.
  function show(el, smooth) {
    kept = el;
    if (over()) bring(el, smooth && !calm.matches ? "smooth" : "instant");
    edges();
  }

  function follow() {
    const idle = until === 0;
    until = performance.now() + how().duration + 40;
    if (idle) requestAnimationFrame(step);
  }
  function step(now) {
    if (kept?.isConnected && over()) bring(kept, "instant");
    if (now < until) return requestAnimationFrame(step);
    until = 0;
    edges();
  }

  /// Where there are more of them the strip fades out, and a button at its
  /// end lists all (styles.css).
  function edges() {
    const v = vertical();
    const at = v ? tabsEl.scrollTop : tabsEl.scrollLeft;
    const room = v ? tabsEl.scrollHeight - tabsEl.clientHeight : tabsEl.scrollWidth - tabsEl.clientWidth;
    tabsEl.classList.toggle("more-before", at > 1);
    tabsEl.classList.toggle("more-after", at < room - 6);
    // (The button takes some of the room: without it they may just fit.)
    const its = bar.classList.contains("overflowing") ? 36 : 0;
    bar.classList.toggle("overflowing", !v && room > 6 + its);
  }
  tabsEl.addEventListener("scroll", edges, { passive: true });
  new ResizeObserver(edges).observe(tabsEl);

  return { rects, growing, grow, shrink, glide, hold, show, edges };
}

/// Put `els` in this order in `parent`, moving as few as need be; ghosts
/// stay between the neighbours they had.
export function arrange(parent, els) {
  const next = (el) => {
    while (el?.classList.contains("tab-ghost")) el = el.nextElementSibling;
    return el;
  };
  let at = next(parent.firstElementChild);
  let same = true;
  for (const el of els) {
    if (at !== el && at && next(at.nextElementSibling) === el) at = el; // the one here goes further on
    if (at === el) {
      at = next(at.nextElementSibling);
      continue;
    }
    parent.insertBefore(el, at);
    same = false;
  }
  return same;
}
