# Contributing to Foxlite

Bug reports and ideas are welcome in the
[issues](https://github.com/vivekmishra5699/foxlite/issues). For a bug, please
say which Foxlite version (☰ ▸ Settings ▸ About), which macOS or Windows version
and which page.

For code: [docs/architecture.md](docs/architecture.md) explains how Foxlite is
put together and what lives in which file. Please read the
[guardrails](#guardrails) before changing something they mention.

## Build and run

You need a Rust toolchain, Node.js and the Xcode command-line tools.

```bash
npm install        # one-time: Tauri CLI
npm run dev        # debug build + run
npm run build      # release .app + .dmg in src-tauri/target/release/bundle/
npm run build:mac  # universal (Apple Silicon + Intel) .app + .dmg for testers,
                   # in src-tauri/target/universal-apple-darwin/release/bundle/
                   # (one-time: rustup target add x86_64-apple-darwin)
```

`cd src-tauri && cargo run` works without the Tauri CLI.

This page describes the Mac. For Windows, [docs/windows.md](docs/windows.md) says
what to install, how to run the self-tests and what lives in `src-tauri/src/win/`.
A change to shared code has to build on both: CI checks them.

## Checks

CI (`.github/workflows/ci.yml`) runs rustfmt, `clippy -D warnings` (debug and
release profiles), unit tests, a JS syntax/import check and grep-based
tripwires for the [guardrails](#guardrails) below. To run the main ones yourself:

```bash
cd src-tauri
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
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

`cargo test --test headless` (Windows) starts the built Foxlite without a window,
against a small web server of its own: one page with all it can give, errors and
time limits, a shell session, an agent, and that nothing is left when its client
is killed. Each test has a temporary folder of its own, so your Foxlite's data
isn't touched.

`cargo test --test webkit` drives the real WebKit hooks — per-site blocking,
login prompts, error pages, links to other apps, quitting, what the address bar
is told, who may open Foxlite's own pages and that no Web Inspector gets into
them, downloads, drops, printing, pop-ups, tabs that sleep and wake, the
isolated world, filling and saving logins and what a page can try against that,
the reader and the native panels — in web views that are never put on screen, against a
server on localhost, with a temporary store and a made-up key (never the
Keychain). `FOXLITE_PROBE_SHOTS=<folder>` also draws the panels to pictures.

## Self-tests

Debug builds also ship scripted self-tests — watch the `[foxlite]` log lines.
They change settings, quit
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
FOXLITE_SELFTEST=devtools target/debug/foxlite  # docked Web Inspector geometry (on Windows the
                                                # developer tools beside the page)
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
FOXLITE_SELFTEST=motion …                       # Windows: films tabs opening and closing,
                                                # fails on a flash (needs a screen)
FOXLITE_SELFTEST=reading target/debug/foxlite   # finding a page by what it said, and what is
                                                # never kept
FOXLITE_SELFTEST=agent target/debug/foxlite     # agent control: socket, approval, every
                                                # tool on a local test page, isolation
FOXLITE_SELFTEST_STALL=1 target/debug/foxlite   # hang watchdog: expect a hang-*.txt
```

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

## Icons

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
`tools/blocklist/build.mjs` (it writes `THIRD-PARTY-NOTICES.md`). `npm run
blocklist` regenerates that file: commit it together with the rules.

## Guardrails

Rules from the 2026-08 audit and since. Each one is there because something
broke, or would have. Please keep them.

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
  hides the container with its tab. On Windows the tools are a window of
  WebView2's that Foxlite takes in (`win/tools.rs`); they get their room from
  the page's in `layout.rs`. Shortcuts are taken from Windows only while the
  keyboard is in them (`win/tool_keys.rs`), never longer: they would be gone
  for every other program.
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
- A headless Foxlite (`headless.rs`) never uses the owner's folder: it makes
  its own, new one, and an error in its command line ends it rather than
  opening the owner's browser. It lets in `foxlite` without asking only
  because nothing of the owner's is there; keep it so.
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
  it and switches it off before one loads (on Windows `nav.rs` does, through
  `own_page_comes`), `native::allow_inspector` switches it on again once a
  site's page is there.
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
