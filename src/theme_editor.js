// A colour theme of one's own: made, named and changed in Settings, and in
// Customise on the home page. The window behind it is the preview: it follows
// every move (`try_theme`), and what is let go of is saved. How the colours
// come to be readable, and what the pages get of them, is up to
// custom_theme.rs.

import { ownId, ownThemes } from "./appearance.js";
import { icon } from "./icons.js";
import { invoke } from "./ipc.js";

/// To begin with: the theme that was on, as strong colours to work from. (Ink
/// has none: a little of its blue, or the sliders would seem to do nothing.)
const FROM = {
  foxlite: ["#e07a3f", "#5c76a8", "#0f0d12"],
  ink: ["#3f7fe0", "#5a6a86", "#000000"],
  midnight: ["#4f83f1", "#1f8fc4", "#090e1a"],
  aurora: ["#1fbf95", "#8a78e0", "#051015"],
  dusk: ["#ef6a5c", "#8b6be0", "#110b17"],
};
const COLOURS = [
  ["first", "Colour 1"],
  ["second", "Colour 2"],
  ["back", "Background"],
  ["accent", "Accent"],
];
const AMOUNTS = [
  ["strength", "Strength", "How much colour the light has"],
  ["spread", "Spread", "How far it reaches into the window"],
  ["frost", "Frost", "How grainy the glass is"],
];

const NAME = "My theme";
const SURE_MS = 4000;

/// A new one, like what is on now, under a name that is free. Saved, and worn.
export function newTheme(settings) {
  const own = ownThemes(settings);
  const names = new Set(own.map((o) => o.name));
  let name = NAME;
  for (let n = 2; names.has(name); n++) name = `${NAME} ${n}`;
  const on = own.find((o) => o.id === settings.palette)?.theme;
  const [first, second, back] = FROM[settings.palette] || FROM.ink;
  const theme = on || { first, second, back, accent: "", angle: 315, strength: 65, spread: 40, frost: 25 };
  return invoke("save_theme", { theme: { ...theme, id: 0, name } });
}

const pick = (list) => list[Math.floor(Math.random() * list.length)];

function fromHsl(h, s, l) {
  const part = (n) => {
    const k = (n + h / 30) % 12;
    const v = l - s * Math.min(l, 1 - l) * Math.max(-1, Math.min(k - 3, 9 - k, 1));
    return Math.round(v * 255).toString(16).padStart(2, "0");
  };
  return `#${part(0)}${part(8)}${part(4)}`;
}

/// Two hues that go together, from anywhere.
function anyTheme(now) {
  const h = Math.random() * 360;
  const other = (h + pick([28, 45, 70, 150, 180, 290, 325])) % 360;
  return {
    ...now,
    first: fromHsl(h, 0.68, 0.58),
    second: fromHsl(other, 0.55, 0.56),
    back: fromHsl(h, 0.32, 0.06),
    accent: "",
    angle: 15 * Math.floor(Math.random() * 24),
    strength: pick([50, 60, 70, 80]),
    spread: pick([30, 40, 50, 60]),
  };
}

/**
 * @returns {{ el: HTMLElement, show: (theme: object) => void, name: () => void }}
 *   `show` a theme to change; `name`: begin with its name
 */
export function themeEditor() {
  let theme = {};
  const el = document.createElement("div");
  el.className = "te";
  el.innerHTML = `
    <label class="te-name">Name<input type="text" name="name" maxlength="40" autocomplete="off" spellcheck="false" /></label>
    <div class="te-dial" role="slider" tabindex="0" aria-label="Where the light comes from" aria-valuemin="0" aria-valuemax="359">
      <span class="te-glass" ></span><span class="te-knob"></span><output></output>
    </div>
    <div class="te-colours">${COLOURS.map(
      ([id, name]) => `<label>${name}<input type="color" name="${id}" /></label>`
    ).join("")}</div>
    <div class="te-amounts">${AMOUNTS.map(
      ([id, name, title]) =>
        `<label title="${title}">${name}<input class="range" type="range" min="0" max="100" name="${id}" /><output></output></label>`
    ).join("")}</div>
    <div class="te-acts">
      <button type="button" class="te-any">${icon("rotate-cw")}Surprise me</button>
      <span class="te-said" role="status"></span>
      <button type="button" class="te-drop">Delete</button>
    </div>`;
  const dial = el.querySelector(".te-dial");
  const nameEl = el.querySelector(".te-name input");
  const inputs = [...el.querySelectorAll('input:not([type="text"])')];

  // One at a time: a window that is slower than the hand gets the latest.
  let busy = false;
  let next = null;
  async function wear() {
    next = theme;
    if (busy) return;
    busy = true;
    while (next) {
      const now = next;
      next = null;
      await invoke("try_theme", { theme: now }).catch(() => {});
    }
    busy = false;
  }

  // (Said here, not in a bubble over what is being changed.)
  const said = el.querySelector(".te-said");
  async function keep() {
    await invoke("save_theme", { theme });
    said.textContent = "Saved";
  }

  function draw() {
    el.querySelector(".te-glass").dataset.palette = ownId(theme);
    for (const input of inputs) {
      // (No accent of its own: it is the first colour's.)
      input.value = theme[input.name] === "" ? theme.first : theme[input.name];
      if (input.type !== "range") continue;
      input.style.setProperty("--part", `${input.value}%`);
      input.nextElementSibling.textContent = input.value;
    }
    dial.style.setProperty("--angle", `${theme.angle}deg`);
    dial.setAttribute("aria-valuenow", theme.angle);
    dial.setAttribute("aria-valuetext", `${theme.angle} degrees`);
    dial.querySelector("output").textContent = `${theme.angle}°`;
  }

  function set(change, done) {
    theme = { ...theme, ...change };
    draw();
    wear();
    if (done) keep();
  }

  for (const input of inputs) {
    const value = () => (input.type === "range" ? Number(input.value) : input.value);
    input.addEventListener("input", () => set({ [input.name]: value() }));
    input.addEventListener("change", () => set({ [input.name]: value() }, true));
  }

  // The dial: anywhere on it, or the arrow keys. It holds on to the corners
  // and the sides a little.
  const turn = (e, done) => {
    const box = dial.getBoundingClientRect();
    const x = e.clientX - box.left - box.width / 2;
    const y = e.clientY - box.top - box.height / 2;
    const at = (Math.round((Math.atan2(x, -y) * 180) / Math.PI) + 360) % 360;
    const near = Math.round(at / 45) * 45;
    set({ angle: (Math.abs(at - near) <= 3 ? near : at) % 360 }, done);
  };
  dial.addEventListener("pointerdown", (e) => {
    if (e.button) return;
    dial.setPointerCapture(e.pointerId);
    turn(e, false);
  });
  dial.addEventListener("pointermove", (e) => dial.hasPointerCapture(e.pointerId) && turn(e, false));
  dial.addEventListener("pointerup", (e) => dial.hasPointerCapture(e.pointerId) && turn(e, true));
  dial.addEventListener("keydown", (e) => {
    const by = { ArrowRight: 5, ArrowUp: 5, ArrowLeft: -5, ArrowDown: -5, PageUp: 45, PageDown: -45 }[e.key];
    if (!by || e.ctrlKey || e.altKey || e.metaKey) return;
    e.preventDefault();
    set({ angle: (theme.angle + by + 360) % 360 }, true);
  });

  el.querySelector(".te-any").addEventListener("click", () => set(anyTheme(theme), true));

  // Its name. (Left empty, it keeps the one it had.)
  nameEl.addEventListener("change", () => {
    const name = nameEl.value.trim();
    if (name && name !== theme.name) {
      theme = { ...theme, name };
      keep();
    }
    nameEl.value = theme.name;
  });
  nameEl.addEventListener("keydown", (e) => {
    if (e.key === "Enter") nameEl.blur();
  });

  // Gone is gone: it asks, on the button itself.
  const drop = el.querySelector(".te-drop");
  let sure = 0;
  const ask = (on) => {
    clearTimeout(sure);
    sure = on ? setTimeout(ask, SURE_MS, false) : 0;
    drop.classList.toggle("sure", on);
    drop.textContent = on ? "Delete for good?" : "Delete";
  };
  drop.addEventListener("blur", () => ask(false));
  drop.addEventListener("click", () => {
    if (!sure) return ask(true);
    ask(false);
    invoke("delete_theme", { id: theme.id });
  });

  return {
    el,
    show(now) {
      // (Not under the hand that is moving something.)
      if (now.id === theme.id && (busy || el.querySelector(":active"))) return;
      if (now.id !== theme.id) said.textContent = "";
      const { css, ...fields } = now;
      if (now.id !== theme.id || document.activeElement !== nameEl) nameEl.value = now.name;
      theme = fields;
      draw();
    },
    name() {
      nameEl.focus();
      nameEl.select();
    },
  };
}
