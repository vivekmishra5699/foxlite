// The pages read last, on the new-tab page: a short list to go on from, under
// the site tiles. `home_sites` picks them (home.rs); nothing is there in a
// private tab, or with "Show what you read lately" switched off.

import { invoke } from "./ipc.js";
import { hostOf, paintFavicon } from "./util.js";

const DAY = 86_400_000;

/// "14:05", "Yesterday", "Friday", "12 Dec": as short as says when.
function when(ts, timeFmt) {
  const then = new Date(ts * 1000);
  const day = (d) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  const days = Math.round((day(new Date()) - day(then)) / DAY);
  if (days <= 0) return timeFmt.format(then);
  if (days === 1) return "Yesterday";
  const how = days < 7 ? { weekday: "long" } : { day: "numeric", month: "short" };
  return new Intl.DateTimeFormat([], how).format(then);
}

/// "Fennec fox - Wikipedia" of en.wikipedia.org is "Fennec fox": the site is
/// named beside it.
function withoutSite(title, host) {
  const cut = /^(.{2,}?)\s+[-|\u2013\u2014\u00b7]\s+([^-|\u2013\u2014\u00b7]{2,40})$/u.exec(title);
  const plain = (s) => s.toLowerCase().replace(/[^\p{L}\p{N}]/gu, "");
  return cut && plain(host).includes(plain(cut[2])) ? cut[1] : title;
}

let drawn = "";

/**
 * @param {HTMLElement} root  the section; hidden while there is nothing
 * @param {{url: string, title: string, favicon: string, ts: number}[]} pages
 * @param {Intl.DateTimeFormat} timeFmt
 */
export function homeRead(root, pages, timeFmt) {
  const web = pages.filter((p) => /^https?:/i.test(p.url));
  const key = JSON.stringify(web);
  if (key === drawn) return;
  drawn = key;
  root.hidden = !web.length;
  root.querySelector("ul").replaceChildren(
    ...web.map((p) => {
      const host = hostOf(p.url).replace(/^www\./, "");
      const a = document.createElement("a");
      a.href = p.url;
      a.title = p.title;
      const fav = document.createElement("span");
      fav.className = "fav";
      paintFavicon(fav, p.favicon);
      const part = (name, text) => {
        const el = document.createElement("span");
        el.className = name;
        el.textContent = text;
        return el;
      };
      a.append(fav, part("title", withoutSite(p.title.trim(), host)), part("from", host), part("when", when(p.ts, timeFmt)));
      const li = document.createElement("li");
      li.append(a);
      return li;
    })
  );
}

// (A middle click is `auxclick`.)
const click = (e) => {
  const a = e.target.closest?.("#read a");
  if (!a || e.button > 1) return;
  e.preventDefault();
  const url = a.getAttribute("href"); // as the backend gave it
  if (e.ctrlKey || e.metaKey || e.button === 1) invoke("open_url_new_tab", { url });
  else invoke("navigate", { input: url });
};
document.addEventListener("click", click);
document.addEventListener("auxclick", click);
