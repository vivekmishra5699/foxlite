# Features

Everything Foxlite does, in detail. The short version is in the
[README](../README.md).

## Tabs and windows

- **Tabs**: new / close / reorder / reopen-closed, middle-click to close,
  ⌘1…9 to jump, ⇧⌘[ / ⇧⌘] for the neighbours. ⌘-click or middle-click a
  link to open it in a background tab next to the page (⇧⌘-click: in
  front). Your click only: a page's own script can't ⌘-click for you.
  **Pinned tabs** (icon-only, kept with the session); a speaker on tabs
  playing sound (click to **mute**). Right-click a tab for Reload /
  Duplicate / Pin / Mute / Copy Link / Move to New Window / Close Others /
  Close to the Right. In a full row tabs shrink to their icons; when even
  those don't fit, a **⌄** appears after them. It lists every open tab, as
  does ⇧⌘A: type to **search open tabs**, ↵ goes to one, × closes one.
- **Split view** (⌃⌘S): two tabs side by side in one window: drag the
  divider (double-click for 50/50), swap sides; the focused pane has the
  address bar, find and the shortcuts, and a click in the other pane
  focuses it. "Open Link in Split View" on a page's right-click menu. A
  pair moves and groups as one and is one card in the ⌃⇥ switcher; closing
  a pane leaves the other as a normal tab.
- **Tab groups**: named runs of tabs in one of eight colours, behind a
  chip and with a line in that colour under all of them: click the chip to
  collapse the group, drag it to move the whole group (out of the window
  for a window of its own); sections in the sidebar. Saved with the session.
- **Windows**: ⌘N; drag a tab out of the strip for a window of its own, or
  onto another window's strip to move it there (the page keeps running).
  Every window reopens where it was, at its size; with "restore tabs on
  startup" all windows come back.
- **Layouts**: Standard (tabs above the toolbar), Compact (one row),
  Sidebar (vertical tabs; collapses to a rail of icons, ⌥⌘S) and Zen (no
  chrome until the pointer reaches the window's edge; ⇧⌘F toggles it from
  any layout). ⇧⌘S moves the tabs between the top and the sidebar. A
  **customisable toolbar**: choose and order its buttons (home, new tab,
  split view, translate, print, zoom, find, flexible space…); whatever
  doesn't fit the window goes into ☰.
- **⌃⇥ tab switcher**: Arc-style: cards of your most recently used tabs;
  hold ⌃, tap ⇥ / ⇧⇥ to move, release to switch, Esc to cancel. Can be set
  back to in-order cycling.
- **Getting back**: History ▸ Reopen Last Session (after a crash or a forced
  quit Foxlite offers it by itself) and Recently Closed, the last ten tabs
  closed in this profile, a closed window's too, back with their history;
  right-click **Back** or **Forward**, or press and
  hold, for the pages they lead to. Quitting asks like closing a tab does when
  a page has unsaved changes, and when downloads are still running.
- **Profiles** (macOS 14+): keep work and personal logins apart: each
  profile has its own windows, cookies, site data, history, address-bar
  suggestions and recently closed tabs; bookmarks, settings, site
  permissions and the download list are shared. Add one in Settings ▸
  Profiles, switch with ☰ ▸ Profiles or File ▸ New Window in Profile; once
  there are two, a coloured badge in the toolbar says which one a window
  belongs to. A window keeps its profile for life, so tabs don't move
  between windows of different profiles. Deleting a profile closes its
  windows and erases its logins and history.
- **Private tabs** (⇧⌘N): own temporary session wiped on close, no history;
  the downloads list, zoom and site permissions set there are kept in
  memory only, and their sites' icons aren't loaded. Whatever opens from a
  private tab stays private: links, pop-ups, ⌘↵ in its address bar or its
  home page's search box, a link dropped on it, and, while it is the tab in
  front, a bookmark opened in a new tab. Its title and address never show up
  in a normal tab's address-bar suggestions.

## Finding and reading

- **Address bar**: the site's name first, the rest dimmed, all of it on a
  click; recent pages on click, open tabs / history / bookmark /
  past-search suggestions while typing, inline address completion (never
  applied to pasted text); ⌘↵ opens in a new tab; right-click for Cut / Copy
  / Paste / **Paste and Go** / Copy Page Link; a load-progress line; search
  with DuckDuckGo, Google, Bing, Brave, Ecosia, Startpage or Yahoo.
  **!bangs**: `!w rust` or `rust !gh` searches that site directly, `!w`
  alone opens it. About 400 built in, looked up on your Mac, so nothing
  goes to the search engine first.
- **Find in page** (⌘F, then ⌘G / ⇧⌘G): every match highlighted, "3 of 12", as
  you type; in split view it follows the focused pane.
- **Reader** (⌥⌘R, or the button in the address field where a page has an
  article): the text without everything around it, in serif or sans, the size
  you like, light, sepia or dark; the page stays as it was underneath
  (macOS 13.3+).
- **Translate Page**: View menu or right-click: the page opens through
  Google Translate or Yandex Translate, into your system language. Only its
  address is sent, only when you ask, and never for private tabs or pages on
  your own network.
- **Find anything you've read**: type a few words you remember, in the
  address bar or in History, and Foxlite finds the page by what it *said*, not
  only by its title. It shows the sentence, and opens the page at that place.
  Accents, capitals and word endings don't matter, and a word may be missing.
  The text of a page is kept once you have had it in front for five seconds:
  on your computer, compressed, at most 48 MB for each profile (about 10,000
  pages; then the oldest go). Nothing is sent anywhere. It is part of your
  history: removing a visit, *Clear history* and "clear when Foxlite quits"
  take the text along. Never kept: private tabs, agents' tabs, web apps, pages
  with a password or card field, and mail, messenger, bank and sign-in pages.
  Settings ▸ Privacy & security switches it off and deletes what is there.
- **Home page** with search, clock, wallpaper (or the window's own glass on
  Windows; presets, URL or upload) and
  tiles for your **favourites** (what is on the bookmarks bar itself) and the
  sites you visit most, worked out on your Mac from this profile's history;
  × takes one off, **Add site** puts one there. **Read lately** has the last three pages you read and
  closed, to go on where you were. **Customise** in the corner changes the
  colours, the background and what the page shows while you look at it; so
  does Settings. Private tabs never have sites or pages on it. Bookmarks bar (there once it
  has something on it); print; session restore (lazy: only the tab you look at
  loads).
- **Bookmarks**: **folders** (nested; folders on the bookmarks bar open as
  menus), edit / move / delete, right-click a bar item for Open in New Tab /
  Window / Private Tab, Edit, Delete. **Import** bookmarks and history from
  Chrome, Brave, Edge, Arc, Vivaldi, Chromium, Firefox, Safari (needs Full
  Disk Access) or any exported bookmarks file; **export** to the standard
  bookmarks HTML file.
- **History**: searchable, by what pages said too; remove single entries, or clear the last hour /
  24 hours / 7 days / everything.

## On websites

- **Web pages behave**: `alert` / `confirm` / `prompt` dialogs (as sheets;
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
- **When a page doesn't open**: a page of Foxlite's says why (no such server,
  offline, no answer in time, a bad certificate…), with **Try Again**; the
  address stays in the bar, and once you are online again it loads by itself.
  A page that keeps crashing gets one too. The ring that turns
  round the tab's icon while it loads, and Stop, are there from ↵ on, before
  the site answers.
- **Zoom per site**: ⌘+/⌘− is remembered for the site and applies to all
  its tabs; the address bar shows the level, click to reset. A private
  tab's zoom applies to private tabs only and is forgotten when you quit.
- **Downloads**: a toolbar button with a progress ring (there once you
  have downloaded something), ☰ ▸ Downloads or ⌥⌘L opens the
  downloads list: progress, **cancel**, **retry** (resumes where it
  stopped), open / show in Finder, clear. Choose the folder, or have it
  **ask where to save** each file (Settings ▸ General); "Replace" there keeps
  the old file until the new one is complete. A file a site sends to be saved
  is downloaded and the page stays; a tab opened only for it closes again.
- **Links to other apps**: `mailto:`, `tel:`, Zoom, Teams, Slack, the App
  Store… open in their app after your click, never by themselves. Foxlite asks
  first ("Always allow this for …" is per site, in the padlock menu and in
  Settings ▸ Site permissions); mail opens without a question.
- **Web apps**: ☰ ▸ Install Page as App… turns a site into a macOS app
  in `~/Applications/Foxlite Apps`: its own window and Dock icon, in
  Launchpad and Spotlight, signed in separately from the browser; links to
  other sites open in Foxlite, and a page that isn't on the app's own host
  (a sign-in) shows that host in the title bar ("Not Secure" over http).
  Settings ▸ Web apps lists them; uninstalling removes the app's data too.
  Install from a Foxlite in Applications, not from the disk image.

## Privacy and security

- **Built-in blocking**: EasyList, EasyPrivacy, Peter Lowe's, NoCoin,
  URLhaus, phishing lists and the EasyList Cookie List compiled into ~200k
  WebKit content-blocker rules (ads & trackers, malware/phishing, cookie
  banners, each toggleable), plus WebKit's pop-up blocker and Safe Browsing
  warnings. A site breaks? **Turn blocking off for that site** in the padlock
  menu (malware and phishing stay blocked); Settings ▸ Site permissions lists
  those sites. **The lists stay fresh by themselves**: every three days Foxlite
  downloads them straight from their publishers (no server of ours, nothing
  about you sent, never while only private tabs are open), checks them and
  swaps the rules in open tabs. *Update now* and the off switch are in
  Settings ▸ Privacy & security. **On Windows** the same lists go through
  Brave's engine instead of WebKit's rules, which adds what WebKit has no
  means for: ads that come inside a page's own data (**YouTube's video ads**),
  harmless stand-ins for ad scripts a page won't work without, and filters
  that look at the text on the page. There the lists are renewed every day,
  and two more are downloaded with them: uBlock Origin's own, and HaGeZi's Light
  list, 100,000 hosts that apps and devices report to. No page of another site
  reaches those; you still can, by opening one yourself. The first time, this
  takes about 15 seconds after Foxlite has started.
- **Privacy**: **HTTPS-first** (on by default): pages opened as `http://`
  from links, bookmarks, history and pop-ups are tried over HTTPS first,
  and a site without working HTTPS asks before continuing unencrypted
  ("continue over http" is remembered until you quit, in that profile; in a
  private tab, for that tab only). Your own network is left alone, and so is
  an address you type yourself with `http://`, in that tab. WebKit's
  **tracking prevention** (third-party cookies blocked), its state shown in
  Settings;
  WebKit's **fingerprinting protection** (on by default, macOS 14+).
  **Clear when Foxlite quits**: history, cookies and site data, cache, the
  download list. Each is optional, all off by default.
- **Site info & permissions**: a padlock (or "Not Secure" on http) opens
  the site menu: connection, **certificate**, the site's camera /
  microphone / location permission (Ask / Allow / Block), its zoom, and
  "clear cookies and data for this site". Sites **ask** before using the
  camera, microphone or location ("Remember for this site"; private tabs
  only remember until quit); Settings ▸ Site permissions lists them all.
- **Passwords**: Foxlite offers to save the logins you use, lists them under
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
- **Login prompts**: routers, staging sites and intranets that ask for a name
  and password through HTTP (Basic, Digest, NTLM) get a sheet that says which
  server asks and whether the password travels unencrypted. Cancel is heard:
  a page can't ask again and again. A login is saved, if you ticked that,
  once the server has taken it. You stay signed in until you quit or clear
  cookies and site data.

## The app

- **Memory saver**: background tabs are *hidden* (WebKit throttles them),
  idle ones are put to sleep after 30 minutes (page closed, process terminated
  when nothing else shares it) and come back on click, with their history,
  where you had scrolled to. Pinned and private tabs never sleep, nor does a
  tab that uses the camera or microphone, has a download running, was given a
  file in the last hour (an upload), or has something typed in it that wasn't
  sent. Per-tab memory in the tab tooltip and Settings ▸ Performance. On
  Windows, a page also gives back what it needed only to load, tabs you can't
  see make do with less memory after a few seconds and stand still after 5
  minutes, and more is done there: see [memory on Windows](windows.md#memory).
- **Appearance**: light / dark / system, five colour themes (each with a
  light and a dark version), accent colour, frosted-glass window (or
  "reduce transparency" for an opaque frame). On Windows you can also make
  [themes of your own](windows.md#the-glass), saved under any name. Geist
  type, Phosphor icons.
  Sites' icons are round everywhere; an all-black one is drawn in light grey
  in the dark theme, where it couldn't be seen.
- **Keyboard shortcuts**: every menu shortcut can be changed or removed in
  Settings ▸ Keyboard shortcuts (combinations macOS needs are refused).
- **Default browser**: Settings ▸ General ▸ Make default (macOS asks to
  confirm); links and HTML files from other apps open in a new tab, and so
  does what you pick with File ▸ Open File… (⌘O).
- **Update check**: once a day Foxlite asks GitHub for its latest release
  (nothing about you is sent, nothing installs itself; never while only
  private tabs are open); ☰ and Settings ▸ General offer the download. Can be
  turned off.
- **Developer**: Web Inspector (⌥⌘I), docked inside the page area (bottom,
  left or right) or in its own window, never on Foxlite's own pages (on
  Windows Edge's DevTools, F12, beside or below the page), View
  Source (⌥⌘U), reload ignoring cache, custom User-Agent, clear site data.
- **Agents & automation**: AI agents (Claude Code, Codex, any MCP client)
  and shell scripts can drive Foxlite in tabs of their own: read pages as
  Markdown, search, screenshot, click and type, read console messages and
  network requests, resize the viewport, save a PDF. Off by default; see
  [For AI agents and developers](agents.md).
- **Without a window**: `foxlite headless <address>` opens a page in a
  Foxlite of its own that is never on screen, and gives you its text, a
  picture, a PDF or what a script finds; also as an MCP server. Nothing of
  yours is in it, and nothing of it is left. See
  [Without a window](agents.md#without-a-window-headless).

## Default keyboard shortcuts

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
(the layouts, Swap Split Sides, Focus Other Pane, Translate Page, New Tab
Group, Install Page as App… and others) can be given one.
