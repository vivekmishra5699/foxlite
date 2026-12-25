// App mode (index.html?app=1): the chrome as an installed web app's title
// bar — see src-tauri/src/webapp/. chrome.js keeps doing everything it does
// for the browser (back / forward / reload, ☰, find bar, downloads, toast);
// this adds the app's own bits: its stylesheet, and the page title in the
// middle of the bar — with the page's host beside it whenever the page isn't
// on the app's own host (a sign-in flow, or another host of the same site,
// which may be somebody else's pages), a globe when it is another site
// altogether, and "Not Secure" over plain http.

import { icon } from "./icons.js";
import { listen } from "./ipc.js";

/// Is `url` a page of `site` (the host or one of its subdomains)? Mirrors
/// `webapp::scope::in_scope`.
export function inScope(url, site) {
  try {
    const u = new URL(url);
    if (u.protocol !== "http:" && u.protocol !== "https:") return false;
    const host = u.hostname.toLowerCase().replace(/\.$/, "");
    return host === site || host.endsWith("." + site);
  } catch {
    return false;
  }
}

/// `{ scheme, host }` of an http(s) page's origin as shown (`host[:port]`,
/// the port only when not the default), or null. A blob: page counts as the
/// origin that made it.
function shownOrigin(url) {
  try {
    const o = new URL(new URL(url).origin);
    if (o.protocol !== "http:" && o.protocol !== "https:") return null;
    const host = o.hostname.toLowerCase().replace(/\.$/, "") + (o.port ? `:${o.port}` : "");
    return { scheme: o.protocol, host };
  } catch {
    return null;
  }
}

/// What the title bar adds beside the page title, for a page at `url` in an
/// app starting at `startUrl`: `host` (the page's host, "" when it is the
/// app's own — `www.` and http ↔ https aside) and `notSecure` (plain http).
/// Mirrors `webapp::scope::title_bar`.
export function titleBar(url, startUrl) {
  const page = shownOrigin(url);
  if (!page) {
    // Without an origin (`blob:null/…`, a blank page that was written into)
    // it is nobody's: never taken for the app's own.
    const scheme = /^(about|data|blob):/i.exec(url || "")?.[0].toLowerCase() || "";
    return { host: scheme === "about:" ? "about:blank" : scheme, notSecure: false };
  }
  const start = shownOrigin(startUrl)?.host || "";
  const key = (h) => h.replace(/^www\./, "");
  return {
    host: key(page.host) !== key(start) ? page.host : "",
    notSecure: page.scheme === "http:",
  };
}

/**
 * @param {URLSearchParams} params the chrome's launch query (`site`,
 *   `start`, `name`)
 */
export function initAppMode(params) {
  const site = (params.get("site") || "").toLowerCase();
  const start = params.get("start") || "";
  const name = params.get("name") || "";

  const css = document.createElement("link");
  css.rel = "stylesheet";
  css.href = "appmode.css";
  document.head.append(css);
  document.body.classList.add("app-mode");
  document.title = name;

  const toolbar = document.getElementById("toolbar");
  const title = document.createElement("div");
  title.id = "app-title";
  const away = document.createElement("span");
  away.className = "app-away";
  away.innerHTML = icon("globe");
  const text = document.createElement("span");
  text.className = "app-title-text";
  text.textContent = name;
  const host = document.createElement("span");
  host.className = "app-host";
  const insecure = document.createElement("span");
  insecure.className = "app-insecure";
  insecure.textContent = "Not Secure";
  title.append(away, text, host, insecure);
  // Right after the navigation buttons; the menu / downloads stay right.
  const reload = document.getElementById("reload");
  if (toolbar && reload?.parentNode === toolbar) reload.after(title);
  else (toolbar || document.getElementById("chrome") || document.body).append(title);
  // The bar is the window's title bar: drag it, double-click to zoom.
  for (const el of [toolbar, title]) el?.setAttribute("data-tauri-drag-region", "");

  let shown = "";
  listen("state", (event) => {
    const state = event.payload || {};
    const tab = state.tabs?.[state.active];
    const url = tab?.url || "";
    const foreign = !!url && !!site && !inScope(url, site);
    const bar = titleBar(url, start);
    // A page elsewhere without a title yet: just its host, not the app's
    // name (which would read as the app's own page).
    const label = tab?.title || (bar.host ? "" : name);
    const key = `${foreign}|${label}|${bar.host}|${bar.notSecure}|${url}`;
    if (key === shown) return;
    shown = key;
    text.textContent = label;
    // A very long host loses its start, never its end (the site).
    host.textContent = bar.host.length > 48 ? `…${bar.host.slice(-47)}` : bar.host;
    title.title = url || name;
    title.classList.toggle("foreign", foreign);
    title.classList.toggle("elsewhere", !!bar.host);
    title.classList.toggle("not-secure", bar.notSecure);
    document.title = tab?.title || name;
  });
}
