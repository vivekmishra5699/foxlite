// "Add a site" on the home page: its address, and a name if the owner wants
// one. What is added is a bookmark on the bar. Loaded when it is first opened
// (home_sites.js).

import { openPane } from "./home_pane.js";
import { invoke } from "./ipc.js";

const EDGE = 12; // how near the panel comes to the window's edges

const form = document.createElement("form");
form.id = "add-site";
form.className = "home-pane";
form.hidden = true;
form.noValidate = true;
form.setAttribute("role", "dialog");
form.setAttribute("aria-label", "Add a site");
form.innerHTML = `
  <label>Address<input name="url" type="text" inputmode="url" placeholder="example.com" spellcheck="false" autocomplete="off" aria-describedby="add-wrong" /></label>
  <p class="wrong" id="add-wrong" role="alert" hidden></p>
  <label>Name<input name="title" type="text" placeholder="Optional" autocomplete="off" /></label>
  <div class="acts"><button type="button">Cancel</button><button type="submit">Add</button></div>`;
document.body.append(form);
const { url, title } = form.elements;
const wrong = form.querySelector(".wrong");
let close = null;
let under = null; // the tile it belongs to

function tell(text) {
  wrong.textContent = text;
  wrong.hidden = !text;
  url.setAttribute("aria-invalid", String(Boolean(text)));
  if (close) place();
}

form.querySelector('[type="button"]').addEventListener("click", () => close?.(true));
url.addEventListener("input", () => tell(""));
form.addEventListener("submit", async (e) => {
  e.preventDefault();
  try {
    await invoke("add_home_site", { url: url.value, title: title.value });
    close?.(true);
  } catch (why) {
    tell(why === "already there" ? "This page is in your bookmarks already." : "Type an address, like example.com.");
    url.focus();
  }
});

/// Under its tile (over it where there is no room below), in the window.
function place() {
  const at = under.getBoundingClientRect();
  const { width, height } = form.getBoundingClientRect();
  const left = at.left + at.width / 2 - width / 2;
  const below = at.bottom + 8;
  const up = below + height + EDGE > innerHeight;
  form.style.left = `${Math.max(EDGE, Math.min(left, innerWidth - width - EDGE))}px`;
  form.style.top = `${up ? Math.max(EDGE, at.top - height - 8) : below}px`;
  form.style.transformOrigin = up ? "bottom center" : "top center";
}

export function toggle(button) {
  if (close) return close(true);
  form.reset();
  tell("");
  under = button;
  close = openPane(form, button, () => (close = null));
  place();
  url.focus();
}
addEventListener("resize", () => close?.(false));
