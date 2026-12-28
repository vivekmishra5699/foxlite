// "Customise" on the home page: how Foxlite looks and what the page shows,
// changed while looking at it. Loaded when it is first opened (newtab.js);
// everything else is in Settings.

import { ownThemes, PALETTES } from "./appearance.js";
import { openPane } from "./home_pane.js";
import { icon, paintIcons } from "./icons.js";
import { invoke, listen } from "./ipc.js";
import { WINDOWS } from "./platform.js";
import { newTheme, themeEditor } from "./theme_editor.js";
import { WALLPAPERS } from "./util.js";

const THEMES = [
  ["light", "Light"],
  ["dark", "Dark"],
  ["system", "System"],
];
const SHOWN = [
  ["home_clock", "Time and date"],
  ["home_sites", "Sites"],
  ["home_read", "Read lately"],
];
const BACKGROUNDS = Object.keys(WALLPAPERS).map((id) => ({
  id,
  name: id[0].toUpperCase() + id.slice(1),
}));

const el = document.getElementById("look");
const button = document.getElementById("customise");
const look = (patch) => invoke("set_look", { patch });
let settings = {};
let close = null;

/// One of a kind: round or square samples, the arrow keys go through them.
/// The name of the one under the pointer stands above them. `after`: what
/// follows the last.
function choice(name, title, paint, choose, after = []) {
  let items = [];
  const box = document.createElement("fieldset");
  box.className = `lk-choice ${name}`;
  const head = document.createElement("legend");
  const now = document.createElement("span");
  now.className = "lk-now";
  now.setAttribute("aria-hidden", "true");
  head.append(title, now);
  const row = document.createElement("div");
  row.className = "lk-row";
  const fill = (all) => {
    if (JSON.stringify(all) === JSON.stringify(items)) return;
    items = all;
    const samples = items.map((item) => {
      const label = document.createElement("label");
      const input = document.createElement("input");
      input.type = "radio";
      input.name = name;
      input.value = item.id;
      input.setAttribute("aria-label", item.name);
      input.addEventListener("change", () => choose(item.id));
      const sample = document.createElement("span");
      sample.className = "lk-sample";
      paint(sample, item);
      label.append(input, sample);
      label.addEventListener("pointerenter", () => (now.textContent = item.name));
      return label;
    });
    row.replaceChildren(...samples, ...after);
  };
  const show = (id, other = "") => {
    for (const input of row.querySelectorAll("input")) input.checked = input.value === id;
    now.dataset.chosen = items.find((i) => i.id === id)?.name || other;
    now.textContent = now.dataset.chosen;
  };
  row.addEventListener("pointerleave", () => (now.textContent = now.dataset.chosen));
  box.append(head, row);
  return { box, fill, show };
}

const add = document.createElement("button");
add.type = "button";
add.className = "lk-new";
add.title = "New theme";
add.setAttribute("aria-label", add.title);
add.innerHTML = icon("plus");
const palettes = choice(
  "lk-palettes",
  "Colour",
  (sample, { id }) => (sample.dataset.palette = id),
  // (A theme brings its own accent.)
  (palette) => look({ palette, accent: "" }),
  WINDOWS ? [add] : []
);
const backgrounds = choice(
  "lk-backgrounds",
  "Background",
  (sample, { id }) => (sample.style.background = WALLPAPERS[id]),
  (preset) => invoke("set_home_background", { preset })
);
backgrounds.fill(BACKGROUNDS);

const themes = document.createElement("div");
themes.className = "seg";
themes.setAttribute("role", "group");
themes.setAttribute("aria-label", "Theme");
themes.append(
  ...THEMES.map(([id, name]) => {
    const b = document.createElement("button");
    b.type = "button";
    b.dataset.v = id;
    b.textContent = name;
    b.addEventListener("click", () => look({ theme: id }));
    return b;
  })
);

const switches = document.createElement("div");
switches.className = "lk-shown";
switches.append(
  ...SHOWN.map(([field, name]) => {
    const row = document.createElement("label");
    row.className = "lk-line";
    const box = document.createElement("span");
    box.className = "switch";
    const input = document.createElement("input");
    input.type = "checkbox";
    input.setAttribute("role", "switch");
    input.dataset.field = field;
    input.addEventListener("change", () => look({ [field]: input.checked }));
    const slider = document.createElement("span");
    slider.className = "slider";
    box.append(input, slider);
    row.append(name, box);
    return row;
  })
);

const all = document.createElement("button");
all.type = "button";
all.className = "lk-all";
all.innerHTML = `${icon("settings")}<span>All settings</span>`;
all.addEventListener("click", () => {
  close?.(false);
  invoke("customise_home");
});

// A theme of one's own is changed in a view to itself.
const maker = themeEditor();
const back = document.createElement("button");
back.type = "button";
back.className = "lk-back";
back.innerHTML = `${icon("chevron-left")}<span>Themes</span>`;
back.addEventListener("click", () => view(false));
const edit = document.createElement("button");
edit.type = "button";
edit.className = "lk-edit";
edit.textContent = "Edit";
edit.addEventListener("click", () => view(true));
palettes.box.querySelector("legend").append(edit);
add.addEventListener("click", async () => {
  try {
    await newTheme(settings);
  } catch {
    add.disabled = true; // As many as Foxlite keeps.
    add.title = "Delete a theme to make another";
    return;
  }
  await show();
  view(true);
  maker.name();
});

let making = false;
function view(maker_shown) {
  making = maker_shown;
  el.replaceChildren(...(making ? [back, maker.el] : [themes, palettes.box, backgrounds.box, switches, all]));
  (making ? back : palettes.box.querySelector(":checked"))?.focus({ focusVisible: false });
}
view(false);
paintIcons(el);

async function show() {
  settings = await invoke("get_settings");
  for (const b of themes.children) {
    const on = b.dataset.v === settings.theme;
    b.classList.toggle("active", on);
    b.setAttribute("aria-pressed", String(on));
  }
  const { kind, value } = settings.wallpaper;
  const own = ownThemes(settings);
  const on = own.find((o) => o.id === settings.palette);
  palettes.fill([...PALETTES, ...own.map(({ id, name }) => ({ id, name }))]);
  palettes.show(settings.palette);
  add.disabled = false;
  add.title = "New theme";
  edit.hidden = !on;
  if (on) maker.show(on.theme);
  else if (making) view(false); // It was deleted.
  backgrounds.show(kind === "preset" ? (WALLPAPERS[value] ? value : BACKGROUNDS[0].id) : "", "Your picture");
  for (const input of switches.querySelectorAll("input")) input.checked = settings[input.dataset.field] !== false;
}
listen("settings-changed", () => close && show());

export async function toggle() {
  if (close) return close(true);
  await show();
  view(false);
  close = openPane(el, button, () => (close = null));
  themes.querySelector(".active")?.focus({ focusVisible: false });
}
