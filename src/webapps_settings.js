// Settings ▸ Web apps: the sites installed as apps (☰ ▸ Install Page as
// App…), each with Open, Show in Finder and Uninstall. Wired like
// privacy_settings.js: settings.js calls `initWebAppsSettings`.

import { invoke, listen } from "./ipc.js";
import { paintFavicon } from "./util.js";

const $ = (id) => document.getElementById(id);

function button(label, title, onClick, danger) {
  const b = document.createElement("button");
  b.className = "mini" + (danger ? " danger" : "");
  b.textContent = label;
  b.title = title;
  b.addEventListener("click", (e) => {
    e.stopPropagation();
    onClick(b);
  });
  return b;
}

function rowFor(a, { toast, reload }) {
  const row = document.createElement("div");
  row.className = "webapp-row";
  const fav = document.createElement("span");
  fav.className = "webapp-icon";
  paintFavicon(fav, a.icon);
  const text = document.createElement("div");
  text.className = "webapp-text";
  const name = document.createElement("div");
  name.className = "webapp-name";
  name.textContent = a.name;
  const host = document.createElement("div");
  host.className = "webapp-host";
  host.textContent = a.running ? `${a.host} · open now` : a.host;
  host.title = a.url;
  text.append(name, host);
  const acts = document.createElement("div");
  acts.className = "webapp-acts";
  acts.append(
    button("Open", `Open ${a.name}`, () => invoke("webapp_open", { id: a.id })),
    button("Show", "Show the app in Finder", () => invoke("reveal_path", { path: a.path })),
    button(
      "Uninstall",
      "Remove the app with its sign-in, cookies and site data",
      async (b) => {
        const what = a.running ? " It will be closed first." : "";
        if (!confirm(`Uninstall “${a.name}”? The app, its sign-in, cookies and site data are removed from this Mac.${what}`)) return;
        b.disabled = true;
        b.textContent = "Removing…";
        try {
          await invoke("webapp_uninstall", { id: a.id });
          toast(`Uninstalled “${a.name}”`);
        } catch (e) {
          toast(`Couldn't uninstall: ${e}`);
        }
        reload();
      },
      true
    )
  );
  row.append(fav, text, acts);
  return row;
}

/**
 * @param {{toast: (msg: string) => void}} ctx
 */
export function initWebAppsSettings({ toast }) {
  const list = $("webapplist");
  if (!list) return { reload: () => {} };
  const reload = async () => {
    const apps = await invoke("webapp_list").catch(() => []);
    if (!apps.length) {
      const empty = document.createElement("div");
      empty.className = "muted";
      empty.textContent =
        "No web apps yet — on a site you use a lot, choose ☰ ▸ Install Page as App… to give it a window, a Dock icon and a sign-in of its own.";
      list.replaceChildren(empty);
      return;
    }
    list.replaceChildren(...apps.map((a) => rowFor(a, { toast, reload })));
  };
  // An app installed (or removed) while this page is open.
  listen("webapps-changed", reload);
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") reload();
  });
  reload();
  return { reload };
}
