# For AI agents and developers

Foxlite can be driven by AI coding agents, so they can research the web in
a real browser, or check and debug the web app you are building, and by
your own scripts. It is **off by default**: turn it on in Settings ▸ Agents
& automation ▸ *Allow agents and scripts to control Foxlite*. Off, nothing
listens and nothing is added to any page.

For work that has nothing to do with your own browser there is Foxlite
[without a window](#without-a-window-headless): `foxlite headless`.

**Set up** (Settings shows these lines with the real path, ready to copy;
the path below is the default install on a Mac, and
[windows.md](windows.md#for-ai-agents-and-scripts) has the lines for Windows):

```bash
# Claude Code
claude mcp add --scope user foxlite -- /Applications/Foxlite.app/Contents/MacOS/foxlite mcp
# Codex CLI
codex mcp add foxlite -- /Applications/Foxlite.app/Contents/MacOS/foxlite mcp
```

or in `~/.codex/config.toml`:

```toml
[mcp_servers.foxlite]
command = "/Applications/Foxlite.app/Contents/MacOS/foxlite"
args = ["mcp"]
tool_timeout_sec = 120
```

Any other MCP client: run `foxlite mcp` as a stdio server. It speaks MCP
revision 2026-07-28 (stateless, `server/discover`) and, through
`initialize`, the earlier 2025-11-25 / 2025-06-18 / 2025-03-26 / 2024-11-05.
When the agent first needs Foxlite and it isn't open, it starts in the
background, hidden and without taking focus. The first time a program
connects, Foxlite asks you (Allow / Always Allow / Don't Allow), naming the
program from the system, never from what it says about itself:

- Who connected comes from the kernel (the socket peer's audit token, so a
  process that execs something else after connecting no longer matches) and
  from the code signature. When it is `foxlite mcp` / `ctl`, the program that
  started it is named. A validly signed program is shown with its signer
  (e.g. the Developer ID certificate's name); anything else by its file name
  and full path, shown as a path.
- *Always Allow* is remembered by signing identity (team + signing
  identifier), or for unsigned code by its code hash and path (this exact
  build), and checked again on every connection. Earlier builds' saved
  entries (bare paths) are dropped.
- When a shell or an interpreter ran `foxlite` (`foxlite ctl` in Terminal, an
  npm-installed agent under `node`), Foxlite can't tell which program asked:
  it names what is behind it ("programs run from Terminal") and offers
  *Allow* (until Foxlite quits) only. The same for a background process
  started by launchd. A program whose executable can't be read is refused
  without asking.
- After you refuse one, Foxlite asks nobody for a while (15 s, doubling with
  each refusal in a row, up to 10 min), and never more than four prompts a
  minute.

What the prompt is: informed consent. A program you didn't mean to let in
isn't let in silently. What it is not: a wall against malware already
running as you, which could edit Foxlite's settings file (or anything else of
yours) directly.

From a shell, the same tools are `foxlite ctl <tool>` (Settings ▸ *Install
command* puts a `foxlite` link in `~/.local/bin`, no sudo):

```bash
foxlite ctl read https://example.com/docs > docs.md         # a page as Markdown
foxlite ctl search "rust async runtime" --limit 5
foxlite ctl screenshot http://localhost:3000 --full-page -o home.png
foxlite ctl open http://localhost:5173 && foxlite ctl snapshot
foxlite ctl type "hello" e7 --submit                         # a ref from snapshot
foxlite ctl console --level error --follow                   # tail console errors
foxlite ctl network --failed
foxlite ctl --json tabs
```

Flags are the tool's parameters (`--max-chars 5000`, `--no-append`); without
`--tab` a command works on your current tab. `--json` prints the whole
result. Exit codes: 0 ok, 1 the tool failed, 2 usage, 3 Foxlite unreachable,
switched off or not allowed, 4 timed out.

| Tool | What it does |
| --- | --- |
| `open` | Open a tab of your own (background) on a URL; returns its id |
| `tabs` · `close` | Your tabs; close one or `all` |
| `navigate` · `back` · `forward` · `reload` | Go somewhere, waiting for the load |
| `wait` | For the load, some text, a selector (or its going), a URL, the page settling |
| `read` | The page as Markdown: main content, headings, lists, tables, code, links, alt text, title / byline / date; paged with `max_chars` + `offset`; `selector`; `mode` text or html |
| `links` | Links as text + absolute URL, filterable |
| `find` | Text or regex matches with context and the heading above |
| `search` | Your search engine's results as title / URL / snippet |
| `screenshot` | PNG of the viewport, the full page or one element (the engine's own snapshot: works in the background, no screen recording) |
| `pdf` | The page as a PDF with selectable text: `paper` (a4, a3, a5, letter, legal), `landscape`, `background` (on a Mac one long page) |
| `snapshot` | Outline of landmarks, headings and interactive elements with refs (`e12`) |
| `click` · `type` · `press` · `select` · `check` · `hover` · `scroll` | Act on a ref, CSS selector or label; reports navigation, dialogs and new tabs |
| `dialog` | Answer an alert / confirm / prompt the page opened |
| `evaluate` | Run JavaScript in the page (your tabs only) and get its JSON result |
| `console` | Console messages and uncaught errors (with source) since the last call |
| `network` | Requests since the last call: method, URL, status, type, size, time, failures |
| `set_viewport` · `emulate` | Viewport size and device scale; user agent, `prefers-color-scheme` |
| `page_info` | Title, URL, load state, status, security, zoom, viewport, open dialog |

## Without a window (headless)

`foxlite headless` starts a Foxlite of its own that never shows a window, does
one job and is gone. It needs no switch in Settings and asks nothing, because
there is nothing of yours in it: no tabs, logins, history or settings. It
blocks ads and trackers as Foxlite does. Your own Foxlite may be open or not.

```bash
foxlite headless https://example.com > page.md                  # the main text, as Markdown
foxlite headless http://localhost:3000 --screenshot home.png --full-page --dark
foxlite headless https://example.com --pdf page.pdf --json      # address, title, HTTP status
foxlite headless https://example.com --eval "document.links.length"
```

| Option | What it does |
| --- | --- |
| `--markdown` · `--text` · `--html` | The page's main text, or its HTML after its scripts ran; `--whole` for all of the text |
| `--eval SCRIPT` | What a script in the page gives: an expression, or a function's body with `return` |
| `--screenshot FILE` · `--full-page` | A PNG of what fits the window, or of the whole page |
| `--pdf FILE` | The page as a PDF, on A4 |
| `--json` | All of it in one answer, with the page's address, title and status |
| `--size 390x844` · `--scale 3` · `--dark` · `--user-agent UA` | What kind of screen and browser the page sees (1280x800 and 1, unless you say so) |
| `--wait-for SELECTOR` · `--wait-text TEXT` · `--delay SECONDS` | When it is ready; without these, once it has loaded and come to rest |
| `--timeout SECONDS` | How long the page may take, 30 unless you say so, 60 at most |
| `--no-blocking` | With ads and trackers |

`-` as the file writes to stdout. What you asked for goes there or into the
file, all else to stderr. Exit codes are those of `foxlite ctl`. In this mode a
page's alerts and questions are dismissed at once. Only `http` and `https` pages
load: for files, serve their folder (`python -m http.server`).

**Several steps.** `foxlite headless ctl …` takes every command of `foxlite ctl`
and keeps its tabs between them, until `foxlite headless stop` or ten minutes
without one:

```bash
foxlite headless ctl open http://localhost:5173
foxlite headless ctl type "hello" --selector "#search" --submit
foxlite headless ctl screenshot -o result.png
foxlite headless stop
```

**For an agent.** `foxlite headless mcp` is the same MCP server with a browser of
its own, for agents that work while you do, on a server, or in CI:

```bash
claude mcp add --scope user foxlite-headless -- /Applications/Foxlite.app/Contents/MacOS/foxlite headless mcp
```

How it stays apart: each has a new folder among the system's temporary files,
which only your account can read (on Windows your profile's `Temp`), and refuses
one that is there already. Only the `foxlite` command may connect to it. It ends
when its client does, also when that was killed, and its folder goes with it.
What agents can't do, below, holds here, too, except that `localhost` and your
network are always open to it.

It uses the system's web engine like any Foxlite, so it needs what that needs: on
Windows WebView2, on a Mac a user who is logged in. **The Mac side is written
but hasn't been tried on a Mac yet.**

## What agents can and can't do

Their tabs open in the background (your
tab and keyboard focus never change), grouped under the agent's name with a
robot badge, in a temporary session of their own, with no access to your
cookies or logins unless you turn on *Use my signed-in session* (turning it
off again closes the agent tabs that had it; the agent is told). They see
only the tabs they opened; with *Let agents read the tab I'm looking at* on,
they may also read (never change) the page in front of you, without any
form-field values, and never with a CSS selector or a regular expression
(plain-text `find`, or `snapshot` and its refs); turning it off stops it at
once, mid-call included. In pictures of it, filled fields and frames are
painted over; there is no picture when that can't be done: a full-page one of
a page that has any, any of a page you pinched larger, or on a macOS too old
to look into closed shadow trees. They never see private tabs, Foxlite's own
pages, `file:` URLs, web-app windows, your history, bookmarks, downloads,
settings, passwords or site permissions, and nothing they do downloads a file
or opens another app.

Agent tabs load web pages only: `http`/`https` and `about:blank` in the main
frame (frames may also hold `about:srcdoc`, `data:` and web-origin `blob:`
documents). Foxlite's own pages (`tauri:`), `file:`, other apps' schemes are
refused in every frame, whether a link, a script, a form, a meta refresh, a
server redirect or history asked, and a refused main-frame navigation is
reported to the agent as an error. Their webviews (`agent-{id}`) have no IPC
at all. Page helpers and `evaluate` run without a user gesture (no user
activation), except `click`; and agent tabs never get a file chooser (the
agent is told), fullscreen or the clipboard API. No tool shows what is in a
password, new-password, one-time-code or payment-card field. But `evaluate`
runs any script in the agent's own tabs, and a script can read every field
there: don't type a password into an agent's tab that the agent shouldn't
know. (Foxlite never fills in a saved login there.) Their pages go through the
same blocking, tracking prevention and HTTPS-first as yours; `localhost` and
your network are open to them only in their own session. With your session,
every request (frames, scripts, images, fetch, WebSockets) to loopback or
private addresses, `localhost` and local names is blocked. A public name that
resolves to a private address (DNS rebinding) is not caught: the check is on
names and addresses as written, not on DNS answers.

Everything taken from a page reaches the agent fenced as untrusted page
content (a fresh random fence per answer), page text in error messages
included; control characters and bidi overrides are removed before anything
leaves Foxlite. *Stop all agent activity* closes their tabs and disconnects
them; Settings also lists who is connected and a log of what they did (tool,
tab, address, never page content).

**Network capture, honestly:** WKWebView has no public request observer, and on
Windows WebView2's is used for the same things only, so that both report alike.
Documents (main frame and frames) are reported by the engine itself, with
their status and MIME type, as are failed loads, local-network blocks and
refused downloads. `fetch` and `XMLHttpRequest` (method, URL, status,
timing, failures) are seen by small wrappers in the agent tab's page.
Other resources (scripts, styles, images…) come from the page's Resource
Timing: URL, type, transfer size, duration, and status where the engine reports
it. Not available: request and response headers and bodies, WebSockets'
traffic, requests the content blocker stopped (they never start), and
anything in cross-origin frames.
