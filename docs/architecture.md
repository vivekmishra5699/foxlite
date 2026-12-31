# Architecture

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
Tauri hands the app's own commands only to pages on a local origin; external
pages in the same webview get neither. On top of that the app's commands are
refused to any webview that isn't the chrome or an owner's tab
(`state::may_invoke`), a tab gets only those the page in it needs
(`own_pages.rs`: a page that calls a new one needs it on its list, or a unit
test fails), and a web page can't navigate a webview to one of Foxlite's
pages.

Some chrome must paint *over* the page, which a chrome-sized webview can't:
the address-bar dropdown, the downloads panel, the ⌃⇥ switcher, on Windows the
☰ panel, and tucked-away chrome being revealed. For those the backend temporarily grows the chrome
webview over the page and raises it above the tab views (`layout.rs` +
`native::bring_to_front`), shrinking it back afterwards. The page never moves
or reflows. In zen the chrome webview is only the window frame's 8 px edge: it
draws the load-progress line there and notices the pointer arriving, which
reveals the chrome that way; the collapsed sidebar's rail works the same. The
switcher's keys come from an app-wide `NSEvent` monitor so they work while a
page has focus.

The tab strip's structure (pinned tabs, split pairs, groups) is a set of
pure, unit-tested operations on a window's state in `strip.rs`, each keeping
its invariants; `split.rs`, `groups.rs`, `tabs.rs` and `windows.rs` call them
under the state lock and then do the webview work.

A profile (`profiles.rs`) is a name, a colour and a WebKit data store. The
built-in one uses WebKit's default store, so without other profiles nothing
is different, and each of the others a `WKWebsiteDataStore` of its own, by a
random identifier kept in `settings.json`. A window belongs to one profile
(`WinState::profile`), and every webview in it is created with that profile's
store: tabs, Foxlite's own pages and the chrome (it fetches favicons). Private
tabs keep their temporary store. A webview can't change stores, which is why
tabs don't move across profiles. History entries carry their profile, and
everything read from history takes one. WebKit won't remove a store that a
webview has used in this run, so a deleted profile's store is emptied at once
and removed at the next launch (`pending_removal`), before any webview exists.

What pages said (`pages_read/`) is one append-only file per profile. `page.js`
runs in the isolated world, once a page has been in front for five seconds,
and hands over its text; the file gets it compressed, with the address, the
title and the time. A search reads the file from start to end on a few
threads, looks for the words in each text (lower case, without accents) and
ranks what it finds by how many are there, how close together, and how
recent. There is no database, no index, and nothing in memory between
searches: about 0.3 s for 10,000 pages. A removed visit is a small "gone"
record; the file is written anew when it is too long or has too much in it
that counts no longer. A result opens with a text fragment
(`#:~:text=`), so the engine scrolls to the sentence and marks it.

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
page's world, `isolated_capture.js` in an isolated world, agent tabs only),
then loaded. Its navigations go through `agent::mac::policy_blocks` first in
`native::decide_policy` (web pages only). The page helpers
(`agent/js/helpers.js`: Markdown, snapshot, actions) load on demand into
Foxlite's isolated content world through `_callAsyncJavaScript…
withUserGesture:` (no gesture but for `click`), with arguments passed as
values, after the tab's live address is checked on the main thread, and
checked again before the answer is used; while a call works in a hidden
tab, WebKit's background throttling is lifted for that tab
(`agent/mac.rs`) and restored after.

`foxlite headless` (`cli/headless.rs`) starts this same executable with
`--headless=<name>`. `headless::begin`, right after the command line, makes a
new folder for it in the system's temporary files (never one that exists) and
keeps a file in it locked for as long as it runs: that is how others know. The
store, the socket and the web views' data all go there. `setup` then takes a
short way (`set_up_headless`): one window that is never shown, no chrome, the
protections, and agent control, which only `foxlite` itself may use here. Pages
are agent tabs like any other; `layout.rs` gives them their size and keeps them
hidden. `headless::watch` ends it when no client is left. The client that is done
says so (`Request::Quit`), waits and deletes the folder; otherwise a small helper
does (`foxlite headless sweep`). On Windows the process is in a job of its own
(`processes::end_all_with_this`), so WebView2 ends with it.

An installed web app is the same Foxlite binary inside a generated `.app`
bundle, with a `webapp.json` beside it (`webapp/bundle.rs`). At launch
`webapp::boot` finds that file and runs in app mode: one window, no tabs, the
chrome as a slim title bar (`appmode.js`). macOS keys the Dock icon, the menu
name and WebKit's data folders by the running bundle, so the app has its own
cookies and logins; it keeps a small store of its own, only reads the
browser's settings, and looks up the browser's compiled content-blocker rules
instead of compiling them again. When Foxlite changes, an app copies the
new executable only from the path Foxlite recorded when it made the app,
never one looked up by bundle id. So after moving Foxlite, open each app
once from Settings ▸ Web apps.

On Windows an app is a folder with its `webapp.json` and data, and a shortcut
in the Start menu that starts Foxlite itself with the app's id
(`win/apps.rs`): there is no copy to renew.

```
src/                          chrome UI + bundled internal pages
  index.html / styles.css / chrome.js   tab strip, toolbar, bookmarks/find bars, switcher
  tabs.css                    split pairs and tab groups, in the strip and the sidebar
  strip_motion.js             how tabs open, close and move
  layouts.js · toolbar.js     the four layouts, zen / rail reveal; the customisable toolbar
  profile_badge.js / profiles.css   the toolbar's profile badge (css: Settings ▸ Profiles too)
  appmode.js / appmode.css    an installed web app's title bar
  suggest.js / suggest.css    address-bar & home-search suggestion dropdown, tab search
  home.css / home_sites.js / home_read.js   the new-tab page's look, its site tiles and
                              the pages read lately
  home_look.js / home_look.css, home_add.js, home_pane.js   the home page's Customise and
                              "Add a site" panels, loaded when first opened
  theme_editor.js / theme_editor.css   making a colour theme, there and in Settings
  app_menu.js                 the ☰ panel on Windows (a Mac has its own menu)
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
  util.js, appearance.js, theme.css, pages.css, controls.css   shared helpers, tokens, colour
                              themes, switches and sliders
  platform.js                 what the pages say differently on Windows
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
  win/                        all of that on Windows, over WebView2 (windows.md)
  native_split.rs             split view's divider and focus ring (AppKit views)
  native_panel.rs             native list under a page's field and question over the page
                              (AppKit; saved logins, "Save password?", a pop-up's notices)
  page_world.rs               Foxlite's isolated script world in the owner's pages: scripts,
                              messages, calls; each checked against WebKit's frame origin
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
  home.rs                     favourites and most visited sites of the new-tab page, and what
                              it may change in the settings
  custom_theme.rs             themes people make: from two lights, a background and an accent to
                              colours in which text can be read, for dark and for light
  pages_read/                 find a page by what it said: mod.rs (what is kept, when),
                              page.js (its text), store.rs (the file), search.rs · fold.rs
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
  cli/                        `foxlite mcp` (MCP over stdio), `foxlite ctl` and `foxlite
                              headless`: clients of the control socket, run before any GUI
  headless.rs                 the browser's side of `foxlite headless`: its folder, its
                              settings, when it ends
  blocklist.rs                the content blocker's rule sets: embedded, stored, fallback
  blocklist/                  keeping them fresh: refresh.rs (when, checks, files, swap),
                              fetch.rs (downloads), convert.rs (lists → rules, the twin
                              of tools/blocklist/build.mjs), filters.rs (the same for
                              Windows' engine), page/ (Windows: the scripts and stand-ins
                              that filters name), text.rs (big buffers whose memory goes
                              back to the system)
  menu.rs · edit_menu.rs · commands.rs · own_pages.rs · url_util.rs · watchdog.rs
  selftest.rs · selftest/ · selftest_privacy.rs   scripted self-tests (debug builds)
  webkit_probe.rs · webkit_probe/   windowless tests of the WebKit hooks (tests/webkit.rs)
src-tauri/Info.plist          http/https + HTML document types (default-browser choice)
src-tauri/capabilities/       IPC scopes for the chrome and the internal pages
tools/blocklist/build.mjs     filter lists → WebKit content-blocker rules, and what Windows'
                              engine reads (npm run blocklist)
tools/icons/build.mjs         icon packages → src/icons.js + src/brands.js
tools/icons/app-icon.mjs      src-tauri/icons/Foxlite.icon → PNGs, icon.icns, src/foxlite.svg
tools/agent-tests/            page-helper tests in headless WebKit (saved fixture pages)
```

## How it stays light

- **Blocked requests never leave the network layer**: no RAM, CPU or
  bandwidth; element-hiding rules remove empty ad slots and consent overlays
  (the 28 000 that count on every site cost about 10 MB and 15–20 ms a page).
  Rules are embedded brotli-compressed (~1.7 MB) and compiled once by WebKit.
- **Background tabs are hidden, not parked off-screen**: WebKit gives them
  `document.hidden`, throttled timers, no rAF and no compositing.
- **Idle tabs sleep**: page closed and WebContent process terminated through
  WebKit (we read the exact pid to check sharing). Restored sessions start
  asleep. Whether something was typed, or a file given to the page, is asked
  once, right before; the one small listener behind it (`typed.js`) reports
  that, never what.
- **On Windows**, where Foxlite does the blocking itself and each site has a
  process of its own, there is more to it: [windows.md](windows.md#memory).
- **No polling**: SPA URL changes arrive through a native KVO observer.
- **No extra UI processes**: the ☰ menu is a native popup, or on Windows a
  panel in the chrome webview, as the other overlays are.
- **Cheap persistence**: append-only `history.jsonl`; small settings /
  session / favicon files with their own debounce, one housekeeping thread;
  wallpaper images served from disk over a sandboxed `wallpaper://` scheme.
- **No third-party favicon service**: icons come from what sites reported.
- **UI events are coalesced**: one `state` push per run-loop turn.
- **Privacy is WebKit's own**: fingerprinting protection is WebKit's
  Advanced Fingerprinting Protection and tracking prevention its ITP; nothing
  is injected into pages for either. HTTPS-first rides on the
  navigation-policy hook that is already there: no script, no polling.
- **One small script in pages, for passwords**: `passwords/page.js` listens
  for a focused login field and a sent form, in an isolated world; no
  observers, no timers but a few short ones after either, and not there at
  all with both passwords settings off. The reader costs one short check when
  a page has loaded; its own code loads only when you open it.
- **Zen costs nothing while hidden**: the chrome webview shrinks to the
  frame's 8 px edge, which only hears the pointer when it gets there: no idle
  timers, no polling.
- **Icons are a small generated module**: only the icons the UI uses; the
  brand marks (`brands.js`) load on first use, so the chrome doesn't carry
  them until a bang suggestion needs one.
- **Web apps share the blocker**: an installed app uses the browser's
  compiled content-blocker rules (read-only) instead of compiling and
  storing its own copy.
- **The update check rides the housekeeping tick**: at most one automatic
  request a day, through the system's `NSURLSession`; no thread or timer of
  its own.
- **So do blocklist updates**: conditional requests every three days (every
  day on Windows), so
  unchanged lists cost no download; lists are streamed to disk and converted
  a line at a time on a low-priority thread that ends when it's done. At
  launch only the first line of the stored rules is read.
- **Agent control costs nothing off, and next to nothing idle**. Off: no
  socket, no thread, nothing in any page. On: one thread blocked in
  `accept`; scripts only in agent tabs, page helpers loaded only when a tool
  needs them; agent tabs are throttled and put to sleep like any background
  tab between calls.

## Why WebKit

An earlier prototype on the Servo engine was dropped: no MSE/DRM meant no
streaming video. Every shipping browser (Zen, Arc, Brave, Orion) is a shell on
a production engine, and so is this one. On Windows it is one on WebView2:
`src-tauri/src/win/` stands in for `native.rs` and its kind there
([windows.md](windows.md#how-it-is-put-together)). Linux (WebKitGTK) is planned in
this repository: the stubs in the Rust code for neither system are the starting
point, and are untested until that build lands.
