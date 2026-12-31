// Settings ▸ Agents & automation: the switch for agent control, its two
// opt-ins and tab limit, the setup lines for Claude Code / Codex / a shell,
// the `foxlite` command, who is connected, the "Always Allow" list and the
// recent activity. Wired like privacy_settings.js: settings.js owns the
// settings object and save(); everything else comes from `agent_status`.

import { invoke, listen } from "./ipc.js";
import { WINDOWS } from "./platform.js";

const $ = (id) => document.getElementById(id);

/// [control id, settings field]
const TOGGLES = [
  ["agents-on", "agents_enabled"],
  ["agents-read", "agents_read_active"],
  ["agents-session", "agents_owner_session"],
];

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

const clock = (secs) =>
  new Date(secs * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" });

function empty(text) {
  const d = document.createElement("div");
  d.className = "muted";
  d.textContent = text;
  return d;
}

function clientRow(c, { reload, toast }) {
  const row = document.createElement("div");
  row.className = "agent-row";
  const text = document.createElement("div");
  text.className = "agent-text";
  const name = document.createElement("div");
  name.className = "agent-name";
  name.textContent = `${c.name} · ${c.role === "mcp" ? "MCP" : "command line"}`;
  const meta = document.createElement("div");
  meta.className = "agent-meta";
  const says = c.says ? ` · says it is “${c.says}”` : "";
  const how = c.trusted ? " · always allowed" : " · allowed until Foxlite quits";
  meta.textContent = `${c.path} · since ${clock(c.since)} · ${c.calls} call${c.calls === 1 ? "" : "s"}${how}${says}`;
  meta.title = c.path;
  text.append(name, meta);
  row.append(
    text,
    button("Disconnect", "Close this connection (it asks again next time unless always allowed)", async () => {
      await invoke("agent_disconnect", { conn: c.conn });
      toast(`Disconnected ${c.name}`);
      reload();
    })
  );
  return row;
}

// An "Always Allow": the program by its signature (signing identifier, who
// signed it) or, unsigned, by this exact build at its path.
function trustedRow(t, { reload, toast }) {
  const row = document.createElement("div");
  row.className = "agent-row";
  const text = document.createElement("div");
  text.className = "agent-text";
  const name = document.createElement("div");
  name.className = "agent-name";
  name.textContent = t.name;
  const meta = document.createElement("div");
  meta.className = "agent-meta";
  meta.textContent = t.detail;
  meta.title = t.detail;
  text.append(name, meta);
  row.append(
    text,
    button("Forget", "Ask again the next time it connects", async () => {
      await invoke("agent_forget", { key: t.key });
      toast(`${t.name} will ask again`);
      reload();
    }, true)
  );
  return row;
}

function logRow(a) {
  const row = document.createElement("div");
  row.className = "agent-log-row" + (a.outcome === "ok" ? "" : " failed");
  const when = document.createElement("span");
  when.className = "agent-log-time";
  when.textContent = clock(a.time);
  const what = document.createElement("span");
  what.className = "agent-log-what";
  what.textContent = `${a.client} · ${a.tool}${a.tab != null ? ` · tab ${a.tab}` : ""}${a.outcome === "ok" ? "" : ` · ${a.outcome.replace(/_/g, " ")}`}`;
  const url = document.createElement("span");
  url.className = "agent-log-url";
  url.textContent = a.url || "";
  url.title = a.url || "";
  row.append(when, what, url);
  return row;
}

/**
 * @param {{get: () => object, save: () => Promise<void>, toast: (m: string) => void}} ctx
 */
export function initAgentsSettings({ get, save, toast }) {
  if (!$("agents")) return { render: () => {} };
  let status = null;

  const renderToggles = () => {
    const s = get();
    for (const [id, field] of TOGGLES) $(id).checked = !!s[field];
    $("agents-tabs").value = String(s.agents_max_tabs || 8);
    const off = !s.agents_enabled;
    for (const id of ["agents-read", "agents-session", "agents-tabs"]) $(id).disabled = off;
  };

  const reload = async () => {
    status = await invoke("agent_status").catch(() => null);
    if (!status) return;
    const st = $("agents-status");
    st.classList.toggle("bad", !!status.error);
    st.textContent = !status.enabled
      ? "Off. Nothing can connect."
      : status.running
        ? "On. Only programs running as you can connect."
        : `On, but nothing can connect: ${status.error || "unknown error"}`;
    st.title = status.running ? `Listening at ${status.socket}` : "";
    for (const { dataset } of document.querySelectorAll("#agents [data-copy]")) {
      const k = dataset.copy;
      const el = $(`setup-${k}`);
      el.textContent = status.setup[k] || "";
      el.title = status.setup[k] || "";
    }
    if (status.cli) {
      $("cli-desc").textContent = `Installed at ${status.cli}. Scripts can run “foxlite ctl read https://example.com”.`;
      $("cli-install").textContent = "Reinstall";
    }
    const ctx = { reload, toast };
    $("agents-tabs-count").textContent = status.tabs
      ? `${status.tabs} agent tab${status.tabs === 1 ? "" : "s"} open.`
      : "No agent tabs open.";
    $("agents-stop").disabled = !status.clients.length && !status.tabs;
    $("agents-clients").replaceChildren(
      ...(status.clients.length ? status.clients.map((c) => clientRow(c, ctx)) : [empty("No agent is connected.")])
    );
    $("agents-trusted").replaceChildren(
      ...(status.trusted.length ? status.trusted.map((t) => trustedRow(t, ctx)) : [empty("None.")])
    );
    $("agents-log").replaceChildren(
      ...(status.activity.length ? status.activity.map(logRow) : [empty("Nothing yet.")])
    );
  };

  for (const [id, field] of TOGGLES) {
    $(id).addEventListener("change", async (e) => {
      get()[field] = e.target.checked;
      await save();
      renderToggles();
      reload();
    });
  }
  $("agents-tabs").addEventListener("change", async (e) => {
    get().agents_max_tabs = parseInt(e.target.value, 10) || 8;
    await save();
  });
  for (const b of document.querySelectorAll("#agents [data-copy]")) {
    b.addEventListener("click", async () => {
      const ok = await invoke("agent_copy", { which: b.dataset.copy }).catch(() => false);
      toast(ok ? "Copied" : "Couldn't copy");
    });
  }
  $("cli-install").addEventListener("click", async () => {
    try {
      const r = await invoke("agent_install_cli");
      toast(WINDOWS && !r.on_path ? "Command installed. Open a new terminal to use it." : "Command installed");
      await reload();
      if (!r.on_path && !WINDOWS) {
        $("cli-desc").textContent = `Installed at ${r.path}. If your shell can't find it, add ${r.dir} to your PATH.`;
      }
    } catch (e) {
      toast(`Couldn't install: ${e}`);
    }
  });
  $("agents-stop").addEventListener("click", async () => {
    if (!confirm("Stop all agent activity? Every agent is disconnected and every agent tab is closed.")) return;
    await invoke("agent_stop_all");
    toast("Agents stopped");
    setTimeout(reload, 300);
  });

  // Connections and activity change while the page is open.
  let pending = null;
  listen("agents-changed", () => {
    if (pending || document.visibilityState !== "visible") return;
    pending = setTimeout(() => {
      pending = null;
      reload();
    }, 300);
  });
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") reload();
  });
  renderToggles();
  reload();
  return { render: () => (renderToggles(), reload()) };
}
