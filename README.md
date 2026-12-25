# Foxlite

A minimal, memory-light browser built on the system WebView — **WKWebView** on
macOS — via [Tauri](https://tauri.app). Using the OS engine means real sites,
including streaming video (MSE/DRM), just work, the engine is shared with the
rest of the system, and the app itself is a ~9 MB binary.

> **macOS ships today; Windows and Linux are next.** The build, CI and
> installer currently target macOS, where the browser is being stabilised
> first. Windows (WebView2) and Linux (WebKitGTK) builds are planned in this
> repository — the `#[cfg(not(target_os = "macos"))]` stubs in the Rust code
> are the starting point for them, and are untested until those builds land.

## Features

- **Tabs** — new / close / reorder / reopen-closed, middle-click to close,
  ⌘1…9 to jump, ⇧⌘[ / ⇧⌘] for the neighbours. ⌘-click or middle-click a
  link to open it in a background tab next to the page (⇧⌘-click: in
  front) — your click only: a page's own script can't ⌘-click for you. **Pinned tabs** (icon-only, kept with the session); a speaker on
  tabs playing sound — click to **mute**. Right-click a tab for Reload /
  Duplicate / Pin / Mute / Copy Link / Move to New Window / Close Others /
  Close to the Right. **Search open tabs** (⇧⌘A) right in the address bar.
- **Split view** (⌃⌘S) — two tabs side by side in one window: drag the
  divider (double-click for 50/50), swap sides; the focused pane has the
  address bar, find and the shortcuts, and a click in the other pane
  focuses it. "Open Link in Split View" on a page's right-click menu. A
  pair moves and groups as one and is one card in the ⌃⇥ switcher; closing
  a pane leaves the other as a normal tab.
- **Tab groups** — named runs of tabs in one of eight colours, behind a
  chip: click it to collapse the group, drag it to move the whole group
  (out of the window for a window of its own); sections in the sidebar.
  Saved with the session.
- **Layouts** — Standard (tabs above the toolbar), Compact (one row),
  Sidebar (vertical tabs; collapses to a rail of icons, ⌥⌘S) and Zen (no
  chrome until the pointer reaches the window's edge; ⇧⌘F toggles it from
  any layout). ⇧⌘S moves the tabs between the top and the sidebar. A
  **customisable toolbar**: choose and order its buttons (home, new tab,
  split view, translate, print, zoom, find, flexible space…); whatever
  doesn't fit the window goes into ☰.
- **Windows** — ⌘N; drag a tab out of the strip for a window of its own, or
  onto another window's strip to move it there (the page keeps running).
  Every window reopens where it was, at its size; with "restore tabs on
  startup" all windows come back.
- **Getting back** — History ▸ Reopen Last Session (after a crash or a forced
  quit Foxlite offers it by itself) and Recently Closed, the last ten tabs
  closed in this profile, a closed window's too, back with their history;
  right-click **Back** or **Forward**, or press and
  hold, for the pages they lead to. Quitting asks like closing a tab does when
  a page has unsaved changes, and when downloads are still running.
- **Profiles** (macOS 14+) — keep work and personal logins apart: each
  profile has its own windows, cookies, site data, history, address-bar
  suggestions and recently closed tabs; bookmarks, settings, site
  permissions and the download list are shared. Add one in Settings ▸
  Profiles, switch with ☰ ▸ Profiles or File ▸ New Window in Profile; once
  there are two, a coloured badge in the toolbar says which one a window
  belongs to. A window keeps its profile for life, so tabs don't move
  between windows of different profiles. Deleting a profile closes its
  windows and erases its logins and history.
- **⌃⇥ tab switcher** — Arc-style: cards of your most recently used tabs;
  hold ⌃, tap ⇥ / ⇧⇥ to move, release to switch, Esc to cancel. Can be set
  back to in-order cycling.
- **Address bar** — the site's name first, the rest dimmed, all of it on a
  click; recent pages on click, open tabs / history / bookmark /
  past-search suggestions while typing, inline address completion (never
  applied to pasted text); ⌘↵ opens in a new tab; right-click for Cut / Copy
  / Paste / **Paste and Go** / Copy Page Link; a load-progress line; search
  with DuckDuckGo, Google, Bing, Brave, Ecosia, Startpage or Yahoo.
  **!bangs**: `!w rust` or `rust !gh` searches that site directly, `!w`
  alone opens it — about 400 built in, looked up on your Mac, so nothing
  goes to the search engine first.
- **Site info & permissions** — a padlock (or "Not Secure" on http) opens
  the site menu: connection, **certificate**, the site's camera /
  microphone / location permission (Ask / Allow / Block), its zoom, and
  "clear cookies and data for this site". Sites **ask** before using the
  camera, microphone or location ("Remember for this site" — private tabs
  only remember until quit); Settings ▸ Site permissions lists them all.
- **Zoom per site** — ⌘+/⌘− is remembered for the site and applies to all
  its tabs; the address bar shows the level, click to reset. A private
  tab's zoom applies to private tabs only and is forgotten when you quit.
- **Web pages behave** — `alert` / `confirm` / `prompt` dialogs (as sheets;
  background tabs can't pop them); **"Leave this page?"** before closing or
  leaving a page with unsaved changes; files, text and pictures can be
  **dropped into a page** (a file no page wants is refused, it never replaces
  the page); a page's own **Print button** prints; going back to a page that a
  form brought asks before it is sent again; Foxlite introduces itself as this
  Mac's Safari, so sites that check let it in; the **link's address shows at the
  bottom-left** on hover; sign-in and payment pop-ups open as real pop-up
  windows so `window.opener` and `window.close()` work, with the site they show
  first in the title bar, and so do the empty windows a site opens on your
  click and fills later ("Open PDF"); print, reload, zoom, back and forward go
  to the pop-up in front; the page right-click menu opens links and pictures in
  a tab behind the page, adds "…in New Window" / "…in Private Tab", and searches
  for the selected text with your engine in a new tab; two-finger swipe
  back/forward, pinch to zoom; misspelled words are underlined (Edit ▸
  Spelling and Grammar).
- **When a page doesn't open** — a page of Foxlite's says why (no such server,
  offline, no answer in time, a bad certificate…), with **Try Again**; the
  address stays in the bar, and once you are online again it loads by itself.
  A page that keeps crashing gets one too. The spinner and Stop are there from
  ↵ on, before the site answers.
- **Links to other apps** — `mailto:`, `tel:`, Zoom, Teams, Slack, the App
  Store… open in their app after your click, never by themselves. Foxlite asks
  first ("Always allow this for …" is per site, in the padlock menu and in
  Settings ▸ Site permissions); mail opens without a question.
- **Find in page** (⌘F, then ⌘G / ⇧⌘G) — every match highlighted, "3 of 12", as
  you type; in split view it follows the focused pane.
- **Downloads** — a toolbar button with a progress ring (there once you
  have downloaded something), ☰ ▸ Downloads or ⌥⌘L opens the
  downloads list: progress, **cancel**, **retry** (resumes where it
  stopped), open / show in Finder, clear. Choose the folder, or have it
  **ask where to save** each file (Settings ▸ General); "Replace" there keeps
  the old file until the new one is complete. A file a site sends to be saved
  is downloaded and the page stays; a tab opened only for it closes again.
- **Bookmarks** — **folders** (nested; folders on the bookmarks bar open as
  menus), edit / move / delete, right-click a bar item for Open in New Tab /
  Window / Private Tab, Edit, Delete. **Import** bookmarks and history from
  Chrome, Brave, Edge, Arc, Vivaldi, Chromium, Firefox, Safari (needs Full
  Disk Access) or any exported bookmarks file; **export** to the standard
  bookmarks HTML file.
- **History** — searchable; remove single entries, or clear the last hour /
  24 hours / 7 days / everything.
- **Passwords** — Foxlite offers to save the logins you use, lists them under
  a login field (and with ⌘\) and fills the one you click, never by itself;
  it suggests a strong password on sign-up forms. They are kept in one file,
  encrypted with a key that lives in the macOS Keychain, and each belongs to
  its site: other subdomains, other ports and frames of other sites are never
  offered it (`www.` counts as the same site), and a login saved on `https`
  is never offered on an `http` page. Settings ▸ Passwords: search, show, copy (it leaves
  the clipboard after 90 seconds, and when you quit), edit, add, bring the
  password before the last change back, **import** a CSV from Chrome,
  Edge, Brave, Safari, Firefox, 1Password or Bitwarden, and export. Filling,
  showing, copying and exporting ask for **Touch ID** or your Mac's password
  (for filling you can switch that off). A suggested password is saved before
  it is filled in, so it can't get lost. The key stays in this Mac's Keychain
  and the file is of no use without it: before you move to another Mac,
  export. Private tabs can fill but never save; agents and installed web apps
  have no access; all profiles share one list.
- **Login prompts** — routers, staging sites and intranets that ask for a name
  and password through HTTP (Basic, Digest, NTLM) get a sheet that says which
  server asks and whether the password travels unencrypted. Cancel is heard:
  a page can't ask again and again. A login is saved, if you ticked that,
  once the server has taken it. You stay signed in until you quit or clear
  cookies and site data.
- **Reader** (⌥⌘R, or the button in the address field where a page has an
  article) — the text without everything around it, in serif or sans, the size
  you like, light, sepia or dark; the page stays as it was underneath
  (macOS 13.3+).
- **Built-in blocking** — EasyList, EasyPrivacy, Peter Lowe's, NoCoin,
  URLhaus, phishing lists and the EasyList Cookie List compiled into ~200k
  WebKit content-blocker rules (ads & trackers, malware/phishing, cookie
  banners — each toggleable), plus WebKit's pop-up blocker and Safe Browsing
  warnings. A site breaks? **Turn blocking off for that site** in the padlock
  menu (malware and phishing stay blocked); Settings ▸ Site permissions lists
  those sites. **The lists stay fresh by themselves**: every three days Foxlite
  downloads them straight from their publishers (no server of ours, nothing
  about you sent, never while only private tabs are open), checks them and
  swaps the rules in open tabs. *Update now* and the off switch are in
  Settings ▸ Privacy & security.
- **Memory saver** — background tabs are *hidden* (WebKit throttles them),
  idle ones are put to sleep after 30 minutes (page closed, process terminated
  when nothing else shares it) and come back on click, with their history,
  where you had scrolled to. Pinned and private tabs never sleep, nor does a
  tab that uses the camera or microphone, has a download running, or has
  something typed in it that wasn't sent. Per-tab memory in the tab tooltip and
  Settings ▸ Performance.
- **Private tabs** (⇧⌘N) — own temporary session wiped on close, no history;
  the downloads list, zoom and site permissions set there are kept in
  memory only, and their sites' icons aren't loaded. Whatever opens from a
  private tab stays private: links, pop-ups, ⌘↵ in its address bar or its
  home page's search box, a link dropped on it — and, while it is the tab in
  front, a bookmark opened in a new tab. Its title and address never show up
  in a normal tab's address-bar suggestions.
- **Privacy** — **HTTPS-first** (on by default): pages opened as `http://`
  from links, bookmarks, history and pop-ups are tried over HTTPS first,
  and a site without working HTTPS asks before continuing unencrypted
  ("continue over http" is remembered until you quit, in that profile — in a
  private tab, for that tab only). Your own network is left alone, and so is
  an address you type yourself with `http://`, in that tab. WebKit's
  **tracking prevention** (third-party cookies blocked), its state shown in
  Settings;
  WebKit's **fingerprinting protection** (on by default, macOS 14+).
  **Clear when Foxlite quits**: history, cookies and site data, cache, the
  download list — each optional, all off by default.
- **Web apps** — ☰ ▸ Install Page as App… turns a site into a macOS app
  in `~/Applications/Foxlite Apps`: its own window and Dock icon, in
  Launchpad and Spotlight, signed in separately from the browser; links to
  other sites open in Foxlite, and a page that isn't on the app's own host
  (a sign-in) shows that host in the title bar ("Not Secure" over http).
  Settings ▸ Web apps lists them; uninstalling removes the app's data too.
  Install from a Foxlite in Applications, not from the disk image.
- **Default browser** — Settings ▸ General ▸ Make default (macOS asks to
  confirm); links and HTML files from other apps open in a new tab, and so
  does what you pick with File ▸ Open File… (⌘O).
- **Translate Page** — View menu or right-click: the page opens through
  Google Translate or Yandex Translate, into your system language. Only its
  address is sent, only when you ask — never for private tabs or pages on
  your own network.
- **Home page** with search, clock, wallpaper (presets, URL or upload) and
  tiles for your **favourites** (what is on the bookmarks bar itself) and the
  sites you visit most, worked out on your Mac from this profile's history;
  × takes one off, Settings ▸ Search & home page switches them off, private
  tabs never have any; bookmarks bar; print; session restore (lazy — only the tab you look at
  loads).
- **Appearance** — light / dark / system, seven colour themes (each with a
  light and a dark version), accent colour, frosted-glass window (or
  "reduce transparency" for an opaque frame). Geist type, Phosphor icons.
- **Keyboard shortcuts** — every menu shortcut can be changed or removed in
  Settings ▸ Keyboard shortcuts (combinations macOS needs are refused).
- **Update check** — once a day Foxlite asks GitHub for its latest release
  (nothing about you is sent, nothing installs itself; never while only
  private tabs are open); ☰ and Settings ▸ General offer the download. Can be
  turned off.
- **Developer** — Web Inspector (⌥⌘I) — docked inside the page area (bottom,
  left or right) or in its own window, never on Foxlite's own pages — View
  Source (⌥⌘U), reload ignoring cache, custom User-Agent, clear site data.
- **Agents & automation** — AI agents (Claude Code, Codex, any MCP client)
  and shell scripts can drive Foxlite in tabs of their own: read pages as
  Markdown, search, screenshot, click and type, read console messages and
  network requests, resize the viewport. Off by default; see
  [For AI agents and developers](#for-ai-agents-and-developers).

## Install

Download `Foxlite_<version>_universal.dmg` from the
[latest release](../../releases/latest) (Apple Silicon and Intel, macOS 12+),
open it and drag **Foxlite** to Applications. The app is not notarized yet,
so the first launch is blocked: click **Done**, then open System Settings ▸
Privacy & Security and click **Open Anyway** next to the Foxlite message
(on macOS 14 and older, right-click the app ▸ Open also works). Or, in
Terminal: `xattr -dr com.apple.quarantine /Applications/Foxlite.app`.

### Build from source

```bash
npm install        # one-time: Tauri CLI
npm run dev        # debug build + run
npm run build      # release .app + .dmg in src-tauri/target/release/bundle/
npm run build:mac  # universal (Apple Silicon + Intel) .app + .dmg for testers,
                   # in src-tauri/target/universal-apple-darwin/release/bundle/
                   # (one-time: rustup target add x86_64-apple-darwin)
```

Requires a Rust toolchain and Xcode command-line tools. `cd src-tauri &&
cargo run` works without the Tauri CLI.

## For AI agents and developers

Foxlite can be driven by AI coding agents — so they can research the web in
a real browser, or check and debug the web app you are building — and by
your own scripts. It is **off by default**: turn it on in Settings ▸ Agents
& automation ▸ *Allow agents and scripts to control Foxlite*. Off, nothing
listens and nothing is added to any page.

**Set up** (Settings shows these lines with the real path, ready to copy;
the path below is the default install):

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
program from the system — never from what it says about itself:

- Who connected comes from the kernel (the socket peer's audit token, so a
  process that execs something else after connecting no longer matches) and
  from the code signature. When it is `foxlite mcp` / `ctl`, the program that
  started it is named. A validly signed program is shown with its signer
  (e.g. the Developer ID certificate's name); anything else by its file name
  and full path, shown as a path.
- *Always Allow* is remembered by signing identity (team + signing
  identifier), or for unsigned code by its code hash and path — this exact
  build — and checked again on every connection. Earlier builds' saved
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

What the prompt is: informed consent — a program you didn't mean to let in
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
| `read` | The page as Markdown — main content, headings, lists, tables, code, links, alt text, title / byline / date; paged with `max_chars` + `offset`; `selector`; `mode` text or html |
| `links` | Links as text + absolute URL, filterable |
| `find` | Text or regex matches with context and the heading above |
| `search` | Your search engine's results as title / URL / snippet |
| `screenshot` | PNG of the viewport, the full page or one element (WebKit's own snapshot: works in the background, no screen recording) |
| `snapshot` | Outline of landmarks, headings and interactive elements with refs (`e12`) |
| `click` · `type` · `press` · `select` · `check` · `hover` · `scroll` | Act on a ref, CSS selector or label; reports navigation, dialogs and new tabs |
| `dialog` | Answer an alert / confirm / prompt the page opened |
| `evaluate` | Run JavaScript in the page (your tabs only) and get its JSON result |
| `console` | Console messages and uncaught errors (with source) since the last call |
| `network` | Requests since the last call: method, URL, status, type, size, time, failures |
| `set_viewport` · `emulate` | Viewport size and device scale; user agent, `prefers-color-scheme` |
| `page_info` | Title, URL, load state, status, security, zoom, viewport, open dialog |

**What agents can and can't do.** Their tabs open in the background (your
tab and keyboard focus never change), grouped under the agent's name with a
robot badge, in a temporary session of their own — no access to your
cookies or logins unless you turn on *Use my signed-in session* (turning it
off again closes the agent tabs that had it; the agent is told). They see
only the tabs they opened; with *Let agents read the tab I'm looking at* on,
they may also read (never change) the page in front of you — without any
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
refused in every frame — whether a link, a script, a form, a meta refresh, a
server redirect or history asked — and a refused main-frame navigation is
reported to the agent as an error. Their webviews (`agent-{id}`) have no IPC
at all. Page helpers and `evaluate` run without a user gesture (no user
activation), except `click`; and agent tabs never get a file chooser (the
agent is told), fullscreen or the clipboard API. No tool shows what is in a
password, new-password, one-time-code or payment-card field. But `evaluate`
runs any script in the agent's own tabs, and a script can read every field
there: don't type a password into an agent's tab that the agent shouldn't
know. (Foxlite never fills in a saved login there.) Their pages go through the
same blocking, tracking prevention and HTTPS-first as yours; `localhost` and
your network are open to them only in their own session — with your session,
every request (frames, scripts, images, fetch, WebSockets) to loopback or
private addresses, `localhost` and local names is blocked. A public name that
resolves to a private address (DNS rebinding) is not caught: the check is on
names and addresses as written, not on DNS answers.

Everything taken from a page reaches the agent fenced as untrusted page
content (a fresh random fence per answer), page text in error messages
included; control characters and bidi overrides are removed before anything
leaves Foxlite. *Stop all agent activity* closes their tabs and disconnects
them; Settings also lists who is connected and a log of what they did (tool,
tab, address — never page content).

**Network capture, honestly:** WKWebView has no public request observer.
Documents (main frame and frames) are reported by WebKit itself, with
their status and MIME type, as are failed loads, local-network blocks and
refused downloads. `fetch` and `XMLHttpRequest` — method, URL, status,
timing, failures — are seen by small wrappers in the agent tab's page.
Other resources (scripts, styles, images…) come from the page's Resource
Timing: URL, type, transfer size, duration, and status where WebKit reports
it. Not available: request and response headers and bodies, WebSockets'
traffic, requests WebKit's content blocker stopped (they never start), and
anything in cross-origin frames.

## Keyboard shortcuts

| Action | Keys |
| --- | --- |
| New tab / private tab / close / reopen | ⌘T · ⇧⌘N · ⌘W · ⇧⌘T |
| New window | ⌘N |
| Next / previous tab (strip order) / search tabs | ⇧⌘] · ⇧⌘[ · ⇧⌘A |
| Switch tabs (recent first) | ⌃⇥ · ⌃⇧⇥ |
| Jump to tab 1–8 / last | ⌘1…8 · ⌘9 |
| Open location / open file | ⌘L · ⌘O |
| Find in page / next / previous | ⌘F · ⌘G · ⇧⌘G |
| Copy page link / open typed address in a new tab | ⇧⌘C · ⌘↵ |
| Back / forward | ⌘[ · ⌘] |
| Reload / ignoring cache / stop | ⌘R · ⇧⌘R · ⌘. |
| Zoom in / out / reset | ⌘+ · ⌘− · ⌘0 |
| Bookmark page / toggle bookmarks bar | ⌘D · ⇧⌘B |
| Tabs on top / in the sidebar | ⇧⌘S |
| Toggle toolbar (zen) / collapse sidebar | ⇧⌘F · ⌥⌘S |
| Split view | ⌃⌘S |
| Fill password / reader | ⌘\ · ⌥⌘R |
| History / Downloads / Settings / Print | ⌘Y · ⌥⌘L · ⌘, · ⌘P |
| Web Inspector / View source | ⌥⌘I · ⌥⌘U |

These are the defaults. Every one is a menu item and can be changed or
removed in Settings ▸ Keyboard shortcuts, where menu items without a default
— the layouts, Swap Split Sides, Focus Other Pane, Translate Page, New Tab
Group, Install Page as App… and others — can be given one.

## Architecture

One window hosts a `chrome` webview (our HTML/CSS/JS UI) and one `tab-{id}`
webview per tab. Rust owns tab state and positions the webviews; the chrome
talks to it over IPC and re-renders from `state` events. Where everything goes
is decided in one place: `layout::geometry`, a pure function of the layout
settings, the window's state and its size, gives the chrome's rectangle and
the **page area** for all four layouts; `panes.rs` divides the page area among
the tabs on screen (one tab, or a split pair with the divider between them);
`layout.rs` puts the webviews there, and `native_split.rs` draws the divider
and the focused pane's ring as small AppKit views. Home, settings, history and
view-source are bundled local pages loaded into a tab webview; the
`internal-pages` capability (`local: true`) lets them hear events, and
Tauri hands the app's own commands only to pages on a local origin — external
pages in the same webview get neither. On top of that the app's commands are
refused to any webview that isn't the chrome or an owner's tab
(`state::may_invoke`), a tab gets only those the page in it needs
(`own_pages.rs`: a page that calls a new one needs it on its list, or a unit
test fails), and a web page can't navigate a webview to one of Foxlite's
pages.

Some chrome must paint *over* the page, which a chrome-sized webview can't:
the address-bar dropdown, the downloads panel, the ⌃⇥ switcher, and tucked-away
chrome being revealed. For those the backend temporarily grows the chrome
webview over the page and raises it above the tab views (`layout.rs` +
`native::bring_to_front`), shrinking it back afterwards — the page never moves
or reflows. In zen the chrome webview is only the window frame's 8 px edge: it
draws the load-progress line there and notices the pointer arriving, which
reveals the chrome that way; the collapsed sidebar's rail works the same. The
switcher's keys come from an app-wide `NSEvent` monitor so they work while a
page has focus.

The tab strip's structure — pinned tabs, split pairs, groups — is a set of
pure, unit-tested operations on a window's state in `strip.rs`, each keeping
its invariants; `split.rs`, `groups.rs`, `tabs.rs` and `windows.rs` call them
under the state lock and then do the webview work.

A profile (`profiles.rs`) is a name, a colour and a WebKit data store. The
built-in one uses WebKit's default store — so without other profiles nothing
is different — and each of the others a `WKWebsiteDataStore` of its own, by a
random identifier kept in `settings.json`. A window belongs to one profile
(`WinState::profile`), and every webview in it is created with that profile's
store: tabs, Foxlite's own pages and the chrome (it fetches favicons). Private
tabs keep their temporary store. A webview can't change stores, which is why
tabs don't move across profiles. History entries carry their profile, and
everything read from history takes one. WebKit won't remove a store that a
webview has used in this run, so a deleted profile's store is emptied at once
and removed at the next launch (`pending_removal`), before any webview exists.

Agent control (`agent/`) is a Unix socket in Foxlite's data folder
(`agent/control.sock`, owner-only, opened only while the setting is on),
speaking newline-delimited JSON (`agent/wire.rs`). The clients are this same
executable: `foxlite mcp` (an MCP server over stdio, `cli/mcp.rs`) and
`foxlite ctl` (`cli/ctl.rs`), dispatched at the very top of `run()` before
any window or WebKit. The app reads who connects from the kernel and the
code signature (`agent/procinfo.rs`: audit token, `Security.framework`),
asks the owner once per program, and runs each tool (`agent/exec.rs`) on a
thread of its own, hopping to the main thread for WebKit. An agent's tab is
an ordinary tab with an `AgentMark`, whose webview is labelled `agent-{id}`
(outside every capability; `lib.rs` refuses it the app's commands too):
built blank, given its capture scripts (`agent/js/page_capture.js` in the
page's world, `isolated_capture.js` in an isolated world — agent tabs only),
then loaded. Its navigations go through `agent::mac::policy_blocks` first in
`native::decide_policy` (web pages only). The page helpers
(`agent/js/helpers.js`: Markdown, snapshot, actions) load on demand into
Foxlite's isolated content world through `_callAsyncJavaScript…
withUserGesture:` (no gesture but for `click`), with arguments passed as
values, after the tab's live address is checked on the main thread — and
checked again before the answer is used; while a call works in a hidden
tab, WebKit's background throttling is lifted for that tab
(`agent/mac.rs`) and restored after.

An installed web app is the same Foxlite binary inside a generated `.app`
bundle, with a `webapp.json` beside it (`webapp/bundle.rs`). At launch
`webapp::boot` finds that file and runs in app mode: one window, no tabs, the
chrome as a slim title bar (`appmode.js`). macOS keys the Dock icon, the menu
name and WebKit's data folders by the running bundle, so the app has its own
cookies and logins; it keeps a small store of its own, only reads the
browser's settings, and looks up the browser's compiled content-blocker rules
instead of compiling them again. When Foxlite changes, an app copies the
new executable only from the path Foxlite recorded when it made the app —
never one looked up by bundle id — so after moving Foxlite, open each app
once from Settings ▸ Web apps.

```
src/                          chrome UI + bundled internal pages
  index.html / styles.css / chrome.js   tab strip, toolbar, bookmarks/find bars, switcher
  tabs.css                    split pairs and tab groups, in the strip and the sidebar
  layouts.js · toolbar.js     the four layouts, zen / rail reveal; the customisable toolbar
  profile_badge.js / profiles.css   the toolbar's profile badge (css: Settings ▸ Profiles too)
  appmode.js / appmode.css    an installed web app's title bar
  suggest.js / suggest.css    address-bar & home-search suggestion dropdown
  home.css / home_sites.js    the new-tab page's look and its site tiles
  timefmt.js                  12 or 24 hours, as this Mac shows them
  newtab, settings, history, source (.html/.js)   internal pages
  panes.js                    the settings page's sidebar and search
  settings.css, layout_settings.js, privacy_settings.js, system.js,
  blocklist_settings.js, profiles_settings.js, passwords_settings.js / passwords.css,
  webapps_settings.js / webapps.css,
  agents_settings.js / agents.css                 settings page sections
  icons.js · brands.js        generated: Phosphor icons; Simple Icons marks (loaded lazily)
  fonts/geist.woff2           the interface typeface (subset)
  ipc.js                      20-line IPC bridge (no `withGlobalTauri` bundle)
  util.js, appearance.js, theme.css, pages.css    shared helpers, tokens, colour themes
src-tauri/src/
  lib.rs                      app setup: services, page hooks, menu, key monitor
  windows.rs                  browser windows: create / close / remember frames, move
                              tabs; the window frame's colour
  state.rs                    BrowserState: windows, tabs, active, MRU order, switcher
  strip.rs                    the tab strip's model: pinned tabs, split pairs, groups
  tabs.rs                     tab controller: create/close/select/sleep, find, zoom,
                              switcher, coalesced `state` pushes
  split.rs · groups.rs        split view and tab groups: menus, focus, drag and drop
  layout.rs · panes.rs        chrome + page geometry of the four layouts, overlays,
                              hidden bg tabs; split panes within the page area
  native.rs                   WKWebView hooks: KVO URL observer, WebContent pid, page
                              teardown via WebKit, content blocker, key monitor, z-order,
                              JS dialogs + ⌘-click policy on wry's delegates, clipboard
  native_split.rs             split view's divider and focus ring (AppKit views)
  native_panel.rs             native list under a page's field and question over the page
                              (AppKit; saved logins, "Save password?", a pop-up's notices)
  page_world.rs               Foxlite's isolated script world in the owner's pages: scripts,
                              messages, calls — each checked against WebKit's frame origin
  passwords/                  saved passwords: mod.rs (offer, fill, save), vault.rs (the
                              encrypted file), site.rs (which page gets which login), page.js
                              (runs in the isolated world), mac.rs (Keychain, Touch ID),
                              csv.rs, generate.rs, commands.rs (Settings ▸ Passwords)
  native_page.rs              what pages ask of the browser: drops, printing, windows
                              without an address, files to save; a tab's history, kept
                              while it sleeps
  typed.js                    in the isolated world: was something typed and not sent?
  user_agent.rs               Safari's user agent, with the installed Safari's version
  http_auth.rs                HTTP Basic / Digest / NTLM login sheets
  blocking.rs                 blocking on or off per site
  reader/                     the reader: mod.rs, check.js (is there an article?), reader.js +
                              reader.css, Mozilla's Readability (unchanged)
  privacy.rs · https_first.rs · native_privacy.rs   tracking prevention, fingerprinting,
                              clear on quit; HTTPS-first; their WebKit hooks
  error_page.rs               the page about one that couldn't be opened, or keeps crashing
  external_links.rs           links to other apps: who may open one, the question
  reopen.rs · quit.rs         the last session, closed tabs, the pages behind Back;
                              what a quit asks first
  profiles.rs · profiles/model.rs   profiles: switch, add, delete, their menu and settings;
                              the pure list with its unit tests
  store.rs                    settings.json / session.json / history.jsonl / favicons.json,
                              one debounced housekeeping thread, suggestions
  home.rs                     favourites and most visited sites of the new-tab page
  sites.rs                    per-site permissions + zoom, the padlock menu
  downloads.rs                download manager (list, progress, cancel / retry)
  bookmarks.rs · import.rs    bookmark folders, export; import from other browsers
  bangs.rs · translate.rs     the !bang table; Translate Page
  shortcuts.rs · toolbar.rs   rebindable shortcuts (defaults + overrides); the toolbar list
  incoming.rs · update.rs     links from other apps, default browser; the update check
  webapp/                     installed web apps: bundle, install, manifest, icon, scope
  agent/                      agent control: server.rs (socket, approval), exec.rs (the
                              tools), mac.rs (WebKit side), wire.rs · tools.rs · policy.rs ·
                              capture.rs · activity.rs · procinfo.rs (pure parts),
                              js/ (page helpers, capture scripts)
  cli/                        `foxlite mcp` (MCP over stdio) and `foxlite ctl`: clients of
                              the control socket, run before any GUI
  blocklist.rs                the content blocker's rule sets: embedded, stored, fallback
  blocklist/                  keeping them fresh: refresh.rs (when, checks, files, swap),
                              fetch.rs (downloads), convert.rs (lists → rules, the twin
                              of tools/blocklist/build.mjs), text.rs (big buffers whose
                              memory goes back to the system)
  menu.rs · edit_menu.rs · commands.rs · own_pages.rs · url_util.rs · watchdog.rs
  selftest.rs · selftest/ · selftest_privacy.rs   scripted self-tests (debug builds)
  webkit_probe.rs · webkit_probe/   windowless tests of the WebKit hooks (tests/webkit.rs)
src-tauri/Info.plist          http/https + HTML document types (default-browser choice)
src-tauri/capabilities/       IPC scopes for the chrome and the internal pages
tools/blocklist/build.mjs     filter lists → WebKit content-blocker rules (npm run blocklist)
tools/icons/build.mjs         icon packages → src/icons.js + src/brands.js
tools/icons/app-icon.mjs      src-tauri/icons/Foxlite.icon → PNGs, icon.icns, src/foxlite.svg
tools/agent-tests/            page-helper tests in headless WebKit (saved fixture pages)
```

## How it stays light

- **Blocked requests never leave the network layer** — no RAM, CPU or
  bandwidth; element-hiding rules remove empty ad slots and consent overlays
  (the 28 000 that count on every site cost about 10 MB and 15–20 ms a page).
  Rules are embedded brotli-compressed (~1.7 MB) and compiled once by WebKit.
- **Background tabs are hidden, not parked off-screen** — WebKit gives them
  `document.hidden`, throttled timers, no rAF and no compositing.
- **Idle tabs sleep** — page closed and WebContent process terminated through
  WebKit (we read the exact pid to check sharing). Restored sessions start
  asleep. Whether something was typed is asked once, right before; the one
  small listener behind it (`typed.js`) reports that, never what.
- **No polling** — SPA URL changes arrive through a native KVO observer.
- **No extra UI processes** — the ☰ menu is a native popup; overlays reuse the
  chrome webview.
- **Cheap persistence** — append-only `history.jsonl`; small settings /
  session / favicon files with their own debounce, one housekeeping thread;
  wallpaper images served from disk over a sandboxed `wallpaper://` scheme.
- **No third-party favicon service** — icons come from what sites reported.
- **UI events are coalesced** — one `state` push per run-loop turn.
- **Privacy is WebKit's own** — fingerprinting protection is WebKit's
  Advanced Fingerprinting Protection and tracking prevention its ITP; nothing
  is injected into pages for either. HTTPS-first rides on the
  navigation-policy hook that is already there: no script, no polling.
- **One small script in pages, for passwords** — `passwords/page.js` listens
  for a focused login field and a sent form, in an isolated world; no
  observers, no timers but a few short ones after either, and not there at
  all with both passwords settings off. The reader costs one short check when
  a page has loaded; its own code loads only when you open it.
- **Zen costs nothing while hidden** — the chrome webview shrinks to the
  frame's 8 px edge, which only hears the pointer when it gets there: no idle
  timers, no polling.
- **Icons are a small generated module** — only the icons the UI uses; the
  brand marks (`brands.js`) load on first use, so the chrome doesn't carry
  them until a bang suggestion needs one.
- **Web apps share the blocker** — an installed app uses the browser's
  compiled content-blocker rules (read-only) instead of compiling and
  storing its own copy.
- **The update check rides the housekeeping tick** — at most one automatic
  request a day, through the system's `NSURLSession`; no thread or timer of
  its own.
- **So do blocklist updates** — conditional requests every three days, so
  unchanged lists cost no download; lists are streamed to disk and converted
  a line at a time on a low-priority thread that ends when it's done. At
  launch only the first line of the stored rules is read.
- **Agent control costs nothing off, and next to nothing idle** — off: no
  socket, no thread, nothing in any page. On: one thread blocked in
  `accept`; scripts only in agent tabs, page helpers loaded only when a tool
  needs them; agent tabs are throttled and put to sleep like any background
  tab between calls.

## Contributing

CI (`.github/workflows/ci.yml`) runs rustfmt, `clippy -D warnings` (debug and
release profiles), unit tests, a JS syntax/import check and grep-based
tripwires for the guardrails below. Debug builds also ship scripted
self-tests — watch the `[foxlite]` log lines. They change settings, quit
through "clear when Foxlite quits", install and uninstall apps, so they
only run on a scratch profile: every line below needs
`HOME=/tmp/fx CFFIXED_USER_HOME=/tmp/fx` in front (the same scratch folder
in both — Foxlite's own files follow `HOME`, WebKit's `CFFIXED_USER_HOME`).
Without it — or with an unknown mode — Foxlite says why and exits with
status 2 before opening anything; `FOXLITE_SELFTEST_REAL_PROFILE=1` runs one
on your real profile anyway, if you mean it:

```bash
FOXLITE_SELFTEST=1  target/debug/foxlite   # tab lifecycle on real sites, blocker, private tabs
FOXLITE_SELFTEST=ui target/debug/foxlite   # ⌃⇥ switcher, address dropdown + overlay, vertical tabs
FOXLITE_SELFTEST=basics target/debug/foxlite  # keyboard focus, paste, JS dialogs, ⌘/middle-click,
                                              # pop-ups, tab menu actions (logs CHECK … OK/FAIL)
FOXLITE_SELFTEST=devtools target/debug/foxlite  # docked Web Inspector geometry
FOXLITE_SELFTEST=daily target/debug/foxlite     # windows, padlock, zoom, find, pin/mute,
                                                # leave-page, downloads, permissions,
                                                # bookmarks, import, history
FOXLITE_SELFTEST=frame [FOXLITE_FRAME_SET=1] …  # window frame restored (run twice)
FOXLITE_SELFTEST=tabs2 target/debug/foxlite     # split view + tab groups
FOXLITE_SELFTEST=profiles target/debug/foxlite  # two profiles kept apart, one deleted; run
                                                # again: its data store is removed at launch
FOXLITE_SELFTEST=layouts target/debug/foxlite   # the four layouts, rail / zen reveal,
                                                # toolbar overflow into ☰
FOXLITE_SELFTEST=privacy target/debug/foxlite   # bangs, HTTPS-first, tracking prevention,
                                                # fingerprinting, clear on quit; then run
                                                # again with FOXLITE_PRIVACY_PHASE=2
FOXLITE_SELFTEST=system [FOXLITE_UPDATE_URL=<mock server>] …  # links from other apps,
                                                # shortcuts, Translate Page, update check
FOXLITE_SELFTEST=coldlink …                     # a debug .app opened by `open -n -a … <url>`
                                                # (FOXLITE_EXPECT_URL, FOXLITE_EXPECT_URL2;
                                                # `open` passes no environment: use
                                                # `--env` for each variable, `--stderr`)
FOXLITE_SELFTEST=webapp FOXLITE_WEBAPP_ROOT=<scratch>/apps …  # install / open / uninstall;
                                                # then run again with FOXLITE_WEBAPP_CONFIG=
                                                # $HOME/foxlite-webapp-selftest.json (app mode)
FOXLITE_SELFTEST=agent target/debug/foxlite     # agent control: socket, approval, every
                                                # tool on a local test page, isolation
FOXLITE_SELFTEST_STALL=1 target/debug/foxlite   # hang watchdog: expect a hang-*.txt
```

Agent control's page helpers have their own tests, in headless WebKit
against saved pages (an article, docs, tables, a forum thread, a Hacker
News thread, search results, GitHub, a small single-page app, a form with
password, card and one-time-code fields):

```bash
npm install --prefix /tmp/fx-pw playwright-core@1.65.1          # once, outside the repo
PLAYWRIGHT_BROWSERS_PATH=/tmp/fx-pw/browsers /tmp/fx-pw/node_modules/.bin/playwright-core install webkit
PLAYWRIGHT_BROWSERS_PATH=/tmp/fx-pw/browsers node tools/agent-tests/run.mjs --pw /tmp/fx-pw/node_modules/playwright-core
```

`cargo test` also runs the built `foxlite mcp` and `foxlite ctl` against a
mock control socket (`src-tauri/tests/agent_cli.rs`, with
`FOXLITE_AGENT_SOCKET` and `FOXLITE_AGENT_NO_LAUNCH=1`: nothing is started).
`FOXLITE_AGENT_SOCKET` works in debug builds only (it switches off the check
of who is listening); a release build ignores it.

`cargo test --test webkit` drives the real WebKit hooks — per-site blocking,
login prompts, error pages, links to other apps, quitting, what the address bar
is told, who may open Foxlite's own pages and that no Web Inspector gets into
them, downloads, drops, printing, pop-ups, tabs that sleep and wake, the
isolated world, filling and saving logins and what a page can try against that,
the reader and the native panels — in web views that are never put on screen, against a
server on localhost, with a temporary store and a made-up key (never the
Keychain). `FOXLITE_PROBE_SHOTS=<folder>` also draws the panels to pictures.

The basics test uses a private pasteboard, never your clipboard. The tests
that change settings put back what they changed when they finish (the
privacy test at the end of its second run), so modes can follow each other
on one scratch HOME; a run cut short can leave them changed — start from a
fresh folder then. The webapp test needs `FOXLITE_WEBAPP_ROOT` (a folder
inside the scratch HOME) and only ever uninstalls its own test app. The
daily test's import checks expect a fake Chrome profile (`Bookmarks` +
`History`) and Firefox `places.sqlite` under that HOME, each with two
bookmarks and two history entries. Things a
scripted run can't do are skipped, not failed: macOS only tracks the mouse
and lets windows take focus for the frontmost app, holds location requests
while the window is covered, and asks itself before any app gets the
camera or microphone.

Icons are generated, never hand-edited: `src/icons.js` (Phosphor) and
`src/brands.js` (Simple Icons) come from `tools/icons/build.mjs`. To add an
icon, add it to the generator's name map and regenerate:

```bash
npm install --prefix /tmp/fx-icons @iconify-json/ph@1.2.2 simple-icons@16.39.0  # once, outside the repo
node tools/icons/build.mjs --pkgs /tmp/fx-icons/node_modules
```

The app icon — a fox's face that is also a navigation arrow — has its source
in `src-tauri/icons/Foxlite.icon` (open it with Xcode's Icon Composer); `tauri
build` compiles it for macOS 26 and later, which draw its light, dark, tinted
and clear versions. `node tools/icons/app-icon.mjs` writes the rest from it:
the PNGs and `icon.icns` for older systems, and `src/foxlite.svg` for the
app's own pages.

A different package version or icon set also means updating the notice in
`tools/blocklist/build.mjs` (it writes `THIRD-PARTY-NOTICES.md`).

Guardrails (from the 2026-08 audit and since — please keep them):

- Background tabs are **hidden**, never parked off-screen (`layout.rs`).
- Store writes stay **split and debounced** (`store.rs`); history is append-only.
- `state` events stay **coalesced** (`tabs::emit_current`).
- Tab teardown order: hide → Tauri `close()` → *deferred* WebKit
  terminate/`_close` on the retained view; never from inside an IPC/menu
  callout, never `kill(2)`, terminate only when no other web view shares
  the process. The same for a closed window's chrome page and a closed
  pop-up's page (`windows::retire_webview` / `retire_page`) — wry leaks
  them running otherwise.
- Internal pages are detected by **app origin**, not path suffix.
- Full screen has no address bar, so a native notice says whose page it is
  (`full_screen.rs`). Every web view the owner sees is watched for it
  (`tabs::build_tab`, `tabs::open_popup`).
- A visit counts for suggestions only when the owner went there
  (`native::owner_arrived` → `Store::owner_visit`); where a page takes itself
  is history and no more (`HistoryEntry::by_page`).
- Never `Webview::url()`: wry panics while WebKit has no address to give, and
  a page can bring that about. `native::page_url` is the page on screen.
- Foxlite's own schemes (`tauri:`, `ipc:`, `wallpaper:`) load in a web view
  only when Foxlite does it — a new view's first load, a load it marked
  (`native::expect_app_load`), a link from one of its pages, back/forward —
  never because a web page asked (`url_util::app_navigation_allowed`,
  checked in `native::decide_policy` for every frame).
- No third-party favicon service; no `withGlobalTauri`; CSP on — pages use
  `src/ipc.js`.
- `wallpaper://` serves raster types only, sandboxed.
- Child webviews never take keyboard focus by themselves: every tab brought
  to the front gets `set_focus()`, and the chrome gets it before focusing the
  address / find field (`tabs::focus_tab` / `focus_chrome`).
- A docked Web Inspector lives in the tab's own container
  (`_inspectorAttachmentView`, `native::install_inspector_dock`), never in
  the window's content view — WebKit docks into the attachment view's
  superview, which would otherwise be the whole window. Layout moves and
  hides the container with its tab.
- One window ≠ one app: anything for "the current window" goes through
  `state.focused` (menus) or the caller's webview (`windows::focus_from` in
  commands); events go to that window's chrome with `emit_to`, and
  `src/ipc.js` listens per webview — never broadcast tab state.
- One window = one profile. Every webview built in a window gets the
  window's store (`WinState::store_id`); a profile whose store can't be used
  (`profiles::resolve` → `None`: deleted, or before macOS 14, where wry would
  silently use the default store) opens **nothing** rather than a page in
  another profile's logins. Tabs change windows only through
  `windows::move_to`, which refuses another profile (`profiles::may_move`).
- History functions in `store.rs` take the profile, from the window that
  asks — never "all of it", except clear-on-quit. The same goes for closed
  tabs and open-tab suggestions.
- An agent tab gets a temporary store or, with the owner's session, the
  default profile's — never another profile's, whichever window it is in.
- `native_privacy::remove_data_store` touches the default store first:
  WebKit crashes when removing a store is the first thing a process asks of
  it.
- A tab that wakes (or is reopened) gets its history back before anything loads
  (`native_page::WAKE` → `tabs::tab_wakes` → `native_page::restore`). That
  history (`Tab::slept`) stays in memory, never on disk, and is never kept for
  a private tab. Its entries are named at once (`native::name_entries`), what
  it loads passes `decide_policy` like any load, and it is no visit
  (`native::comes_back`). A page that came from a form is loaded by its
  address: a form is never sent again without asking.
- The memory saver takes no tab that would lose something: `tabs::may_sleep`,
  and what only the page knows right before (`tabs::discard_tabs`). No field's
  contents leave the page for that.
- wry loads a new web view's address itself. In a window a page opened that
  would wipe out what the page puts there, so `native_page::making_popup`
  leaves that load out. Blank and `blob:` windows only on the owner's click
  (`native_page::keeps_opener`), and never from Foxlite's own pages.
- A file replaces another only when it is complete (`downloads::put_in_place`).
- Closing a tab = `tabs::close_tab` (asks the page: `beforeunload`);
  `close_tab_now` is the teardown after it, or for pages that can't ask.
  Closing a window asks its pages the same way, one at a time
  (`windows::request_close`); "Stay on Page" keeps the window. A quit asks
  those of all windows (`quit.rs`), inside `applicationShouldTerminate:`: AppKit
  waits for exactly one reply, and runs only the run loop's common modes
  meanwhile (an `NSTimer` made with `scheduledTimer…` doesn't fire). A page
  that doesn't answer never holds it up.
- A JS dialog's WebKit completion handler is called **exactly once**, always
  (WebKit raises if it's dropped) — see `native::run_dialog`.
- The blocklist is generated, not hand-edited: `npm run blocklist` → commit
  `src-tauri/blocklist/rules.jsonl.br`.
- `tools/blocklist/build.mjs` and `blocklist/convert.rs` turn the same lists
  into the same rules, byte for byte. Change them together, then regenerate
  `src-tauri/tests/blocklist/expected.jsonl` (the command is with the
  test in `convert.rs` that compares against it).
- Downloaded lists are untrusted: they pass `refresh.rs`'s checks (header,
  size, rules per category) or the last good copy is used, and the converter
  only emits `block`, `css-display-none` and `ignore-previous-rules`, never a
  rule that matches everything.
- New rules replace the old ones only once WebKit has compiled *all* of them
  (compile → store → swap → prune, `refresh::refresh`); until then, and on any
  failure, the old lists stay attached. An installed web app never refreshes
  or prunes: it looks up the browser's current set.
- Blocklist bookkeeping lives in the data folder's `blocklist/state.json`, not
  in `settings.json`.
- Chrome and page geometry come only from `layout::geometry` (split panes
  from `panes.rs`, starting at its page area), and only `layout.rs` moves a
  webview. A new layout or overlay is a change there, not frame maths
  elsewhere.
- The tab strip's structure changes only through `strip.rs`, and every
  operation keeps its invariants (`WinState::check`): pinned tabs first and
  never split or grouped, a pair adjacent and in the same group (or none), a
  group contiguous, the active tab never folded away.
- A web app never writes the browser's store: in app mode the store lives in
  the app's own folder and the browser's `settings.json` is only read.
- `src/icons.js` and `src/brands.js` are generated (see above). Pages get
  brand marks through `icons.js` (`loadBrands` / `brand`), never by
  importing `brands.js`, so they stay lazy.
- A settings save never clobbers what a stale page doesn't know: pages
  send only the fields they changed (`set_settings` merges that patch and
  ignores the fields the backend owns — wallpaper, shortcuts, update
  bookkeeping), and reload their copy on `settings-changed`.
- Self-tests never start on the real profile (`selftest::preflight`).
- Shortcuts live in `shortcuts::ACTIONS` and the user's overrides; UI hints
  and tooltips name the action (`data-shortcut="…"`, `tip(…, id)`), never a
  hard-coded key.
- Agent control is off by default and, off, opens no socket and starts no
  thread (`agent::init` / `settings_changed`). The socket is a Unix socket
  in the data folder (`0700` folder, `0600` socket), never TCP; a client is
  named from the kernel and its code signature (`procinfo::identify`, by
  audit token), never from what it says; the owner allows each program once
  (a native sheet); "Always" by signing identity or exact build, never for a
  shell, an interpreter or a background process; prompts back off after a
  refusal.
- `foxlite mcp` / `ctl` are handled first thing in `run()` and never touch
  Tauri, AppKit or WebKit (`cli/`).
- An agent sees and acts only on its own tabs (`policy::decide`), and only
  while they show a web page; the owner's front tab only to read, only when
  allowed, never its form-field values — so no selectors there
  (`policy::helper_args`), and pictures with filled fields and frames painted
  over (`policy::Covers`); never private tabs, internal pages, `file:` URLs
  or web-app windows. The live address is checked on the main thread before
  every helper / script / picture and again before its answer is used: the
  page's own and the one it is loading (`mac::check`). Agent tabs:
  background only, badged and grouped, labelled `agent-{id}` (no IPC), web
  pages only in every frame (`policy::agent_navigation`), a temporary data
  store unless the owner opted in (then no local network, by navigation check
  and content rules), no history / session / favicon cache, no downloads,
  permissions, pop-up windows, file chooser, fullscreen or clipboard, dialogs
  held for the agent (`native.rs` hooks → `agent::mac`).
- Page helpers run in Foxlite's isolated content world, loaded on demand,
  without a user gesture except `click`; caller data reaches page scripts
  only as argument values, never spliced into source. Capture scripts exist
  only in agent tabs (rate-limited in the page and in the app). Page text
  reaches agents fenced as untrusted (`wire::fence_page_text`, a fresh nonce
  per answer) — in errors too (`WireError::page`) — and cleaned of terminal
  controls and bidi overrides (`wire::clean_text`). No helper gives out
  password, card or one-time-code values (`evaluate`, in the agent's own tab,
  can read them).
- No tool reads or changes settings, history, bookmarks, downloads, stored
  permissions or the owner's cookies; `evaluate` runs only in the agent's
  own tabs.
- A saved login is filled only after the owner's click or menu choice on
  Foxlite's own native list, and only into the origin it belongs to: decided
  in Rust from the origin WebKit reports for the frame
  (`page_world`, `passwords/site.rs`), never from what the page says, and
  checked again by `page.js` right before it fills. The "Save password?"
  question and the list are AppKit views — never HTML in a page or in the
  chrome — and a page can time them to come up under a click: a click counts
  only after a pause without one (`native_panel::Guard`). The list is for real
  focus in a field one can see (not see-through, tiny, covered or off screen:
  `usable` and `inSight` in `page.js`), in the window in front.
- No password is logged, put in an event or sent to a page of ours, except
  the one the owner asked Settings to show (`passwords_show`); private tabs
  never save or remember; agents' tabs, web apps and the chrome have no
  `page_world` at all.
- The owner gives Touch ID before a password is filled in. Only the sealed
  file can say otherwise (`Contents::unasked`), never settings.json, which any
  program or person at this Mac can edit. In Settings it counts for a minute,
  for the login it was given for. What gives away everything at once (export,
  switching the question off) asks even if they just gave it. The first step
  of a two-step login gets the name only.
- What settings.json says is only as good as whoever wrote it: the update
  links in it are checked like GitHub's reply (`update::saved`), and only this
  project's releases pass.
- A new vault file gets a new key under a new, random Keychain name
  (`Vault::begin`); a key that was already there is never used for it. (A
  program that plants a whole vault file *and* its Keychain item isn't stopped
  by that, only by macOS asking the owner: see the top of `vault.rs`.)
- Release builds keep the hardened runtime (`tauri.conf.json`): that is what
  keeps other programs from loading code into Foxlite or reading its memory,
  passwords included. They get the three entitlements in `Entitlements.plist`
  — camera, microphone, location: without them macOS refuses those without
  asking — and never one that opens the runtime again
  (`com.apple.security.cs.*`, `get-task-allow`). No comments in that file:
  not everything that reads it copes with them. Web apps are signed the same
  way (`webapp/bundle.rs`).
- Foxlite's own pages can't be inspected in release builds, not even with an
  inspector that was open on the page before: `native::decide_policy` closes
  it and switches it off before one loads, `native::allow_inspector` switches
  it on again once a site's page is there.
- The Keychain is touched only when there is something to read or save, and
  never on the main thread (macOS may ask the owner first). The vault file is
  written whole and swapped in; a file that can't be read is kept, never
  overwritten, until the owner says "Start over". Every change goes through
  `Vault::change`: it takes turns with other running Foxlites and starts from
  what is on disk. Debug builds have a file and a Keychain item of their own.
- A password is never replaced without keeping the one before (`Login::old`),
  and one Foxlite made up is in the vault before a page gets it.
- The address bar shows where the tab **is**. Where a page or a server's
  redirect is taking it shows only once that page is there; an address the
  owner asked for shows at once — so call `native::owner_goes` right before
  every load that is the owner's doing, and reload with `native::reload`. No page
  is left out: one a site made up (`blob:`, `data:`, `about:`) shows as that
  (`tabs::show_made_up`), never under the address that was there before. It
  can't be loaded later, so it is no visit, and the session, Reopen Closed
  Tab, Duplicate and bookmarks take the real page before it, which the tab
  remembers in memory (`Tab::lasting`). A pop-up has no address bar, so its
  title starts with the host WebKit committed (`url_util::popup_title`).
- The page about an address that failed (`error_page.rs`) has an origin of its
  own, neither the site's nor Foxlite's, and stands in the list under the
  address that failed. It is loaded inside WebKit's failure callout — later it
  would be one more entry, or lose to the next load — and goes to that address
  only by Reload or Try Again. A bad certificate has no way around it.
- A link to another app leaves Foxlite only through `external_links.rs`: after
  the owner's own click or typing, to the app named in the question, never from
  an agent's tab, never for a scheme that runs or reads something here
  (`NEVER`). After a no, that tab's page stays quiet until the owner goes
  somewhere.
- The last session (`Store::last_session`) is history: whatever clears history
  clears it, and Recently Closed with it.
- A login inside an address (`https://name:password@site`) is never shown or
  written to disk: whatever keeps an address (tab, visit, bookmark, download,
  icon) takes it through `url_util::without_login`, and `Store::drop_logins`
  cleans files from before. Only memory has the whole one, for a new tab's
  first load (`Tab::first_load`) and a download's retry (`downloads.rs`).
- A server's error page is never saved as the file asked for: a download
  answered with a status of 400 or more has failed (`native.rs`, `refused`).
- A server's redirect never leads to one of Foxlite's own pages, whoever
  started the load, and they never load in a frame or a pop-up
  (`url_util::app_navigation_allowed`). The password commands answer the tab
  whose committed document is the settings page, not whoever has its address.
- Scripts of ours in the owner's pages run in `page_world`'s isolated world
  only, and take what they read from a page as untrusted data.
- `reader/Readability*.js` are Mozilla's files, unchanged; what they return is
  rebuilt from an allowlist of elements and attributes (`reader.js`), never
  inserted as HTML.
- An authentication challenge's completion handler is called **exactly once**
  (`http_auth.rs`), like a dialog's; server and client certificates keep
  WebKit's default handling. The sheet belongs to its tab (it goes when the
  tab isn't on screen), is filled in only for the site in the tab, and a host
  the owner refused stays refused until the owner goes somewhere.
- Per-site blocking never lets the malware / phishing list go
  (`native_privacy::decide_with_preferences`).

## Roadmap

- [x] Set as default browser (open links from other apps)
- [ ] Sign & notarize the macOS build
- [x] Passwords (Foxlite's own: WebKit gives apps no access to Safari's AutoFill)
- [ ] Passkeys (needs Apple's browser entitlement)
- [x] Profiles (isolated cookies/logins)
- [ ] Sync
- [ ] Extensions
- [ ] Windows build (WebView2)
- [ ] Linux build (WebKitGTK)

## License

Foxlite is licensed under the [Apache License 2.0](LICENSE).

The bundled blocklist (`src-tauri/blocklist/rules.jsonl.br`) is compiled from
third-party filter lists — EasyList, EasyPrivacy, Peter Lowe's list, NoCoin,
URLhaus, the malware-filter phishing list and the EasyList Cookie List — which
keep their own licenses and are credited in
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md), as are the reader's article
finder (Mozilla Readability, Apache 2.0), the interface icons
(Phosphor, MIT), the brand marks (Simple Icons, CC0 — the Vivaldi mark CC BY
4.0) and the Geist typeface (SIL OFL 1.1). That file is regenerated by
`npm run blocklist`; commit it with the rules.

---

Earlier prototype on the Servo engine was dropped: no MSE/DRM meant no
streaming video. Every shipping browser (Zen, Arc, Brave, Orion) is a shell on
a production engine — so is this one.
