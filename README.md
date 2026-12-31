<div align="center">

<img src="src-tauri/icons/128x128@2x.png" width="112" alt="Foxlite's icon: a fox's face that is also a navigation arrow">

# Foxlite

**A small, fast browser for Mac and Windows.**<br>
Blocks ads and trackers, goes easy on memory, and stays out of your way.

[![Latest release](https://img.shields.io/github/v/release/vivekmishra5699/foxlite?label=release&color=c2571a)](https://github.com/vivekmishra5699/foxlite/releases/latest)
[![License: Apache 2.0](https://img.shields.io/badge/license-Apache%202.0-blue)](LICENSE)

[**Download**](https://github.com/vivekmishra5699/foxlite/releases/latest) ·
[What's new](#whats-new) ·
[Install](#install) ·
[Memory use](#memory-use) ·
[Foxlite on Windows](docs/windows.md) ·
[All features](docs/features.md) ·
[For AI agents](docs/agents.md) ·
[Contributing](CONTRIBUTING.md)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/home-dark.webp">
  <img src="docs/images/home-light.webp" width="900" alt="A Foxlite window on Windows, in the Ink theme: tabs with a group named Kyoto trip in the top row, the address bar, bookmarks, and the new tab page with a clock, a search box and favourite sites">
</picture>

</div>

## Why Foxlite

Most browsers bring their own copy of a browser engine. Foxlite uses the one your
computer already has: WebKit on a Mac, which Safari runs on, and WebView2 on
Windows, which Edge runs on. That keeps the download at about 15 MB for the Mac
and 5 MB for Windows, and engine updates arrive with the system.

Everything around the engine is Foxlite's own: tabs, blocking, passwords,
profiles and the interface, written in Rust and plain JavaScript with
[Tauri](https://tauri.app).

## What you get

**Find anything you've read.** You remember what a page said, but not where it was?
Type a few of its words in the address bar. Foxlite looks through the text of the pages
you have read, shows you the sentence and opens the page right there. The text stays on
your computer, and private tabs and pages with a password field are left out.

**Tabs your way.** Tab groups, pinned tabs, split view and several windows. Put
the tabs on top, in one compact row or in a sidebar, or hide everything with
Zen. Ctrl+Tab switches between your most recent tabs.

**Quiet pages.** Ads, trackers, cookie banners, malware and phishing sites are
blocked by about 200,000 built-in rules, which update themselves. On Windows there
are 340,000, and they stop the ads in YouTube's videos too:
[superadblocktest.com](https://superadblocktest.com/) gave it 92% on 28 December
2026. If a site breaks, turn blocking off for that site alone.

**A look of your own.** On Windows, the window is tinted glass in one of five
themes, dark or light. Or make your own: pick the colours, their angle and how strong
the glass is, give it a name, and keep up to 24 of them.

**Low memory use.** Tabs you haven't used for 30 minutes go to sleep, and wake up
where you left them. On Windows, Foxlite also hands back what a page needed only to
load: with a new tab open and nothing to do, it needs 7 to 42 MB: [the numbers](#memory-use).

**Passwords.** Foxlite saves your logins, fills the one you pick and suggests
strong ones. They are encrypted with a key that only your account on this computer
can use, and filling asks for Touch ID, Windows Hello or your password.

**Privacy.** HTTPS is tried first, and protection from tracking and
fingerprinting is on. Private tabs keep no history, and their cookies and logins
go when you close them. Profiles keep work and personal logins apart.

**Easy reading.** A reader for articles, find in page, page translation and zoom
that is remembered for each site.

**An address bar that finds things.** It searches your open tabs, bookmarks and
history on your computer. Shortcuts like `!w fox` go straight to Wikipedia and
about 400 other sites.

**Web apps.** Turn any site into an app with its own window, and its own icon in
the Dock or the taskbar.

The details are in [the full feature list](docs/features.md).

<table>
  <tr>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/images/sidebar-dark.webp">
        <img src="docs/images/sidebar-light.webp" alt="Foxlite with its tabs in a sidebar: two pinned tabs, a tab group, sleeping tabs and bookmarks, and an article beside them">
      </picture>
    </td>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/images/address-dark.webp">
        <img src="docs/images/address-light.webp" alt="Typing in the address bar: a web search, two open tabs to switch to, a bookmark, pages from history and an earlier search">
      </picture>
    </td>
  </tr>
  <tr>
    <td align="center">Tabs in the sidebar</td>
    <td align="center">Open tabs, bookmarks and history in one place</td>
  </tr>
</table>

## What's new

In December 2026, in the Windows version unless it says otherwise:

- **More is blocked.** Foxlite now runs [Brave's blocking engine](https://github.com/brave/adblock-rust)
  with 340,000 rules, and takes the ads out of YouTube's videos.
- **Search in what you've read**, on a Mac too: a few words of a page are enough to find
  it again from the address bar.
- **A new home page**, on a Mac too, with your favourite sites, what you had open and a
  **Customise** panel for what it shows.
- **Glass in your own colours.** Five themes, of which Ink is the one you start with, and
  a maker for your own, which you can name and keep.
- **Tabs in the window's top row**, round corners, even gaps, and a **☰** panel with
  everything in it. Developer tools open beside the page.
- **Less memory.** Tabs you don't look at pause, and pages hand back what they needed only
  to load.
- **It picks itself up.** When a page, Foxlite's own bar or the whole engine crashes,
  Foxlite brings it back, with your tabs.
- **No white bar** any more when you scroll past the top of a page.
- **Without a window.** `foxlite headless` gives scripts and AI agents a page's text, a
  picture or a PDF, from a Foxlite that never opens a window.

## Memory use

RAM in use on Windows 11, with the same pages open in each browser:

| | New tab | 1 site | 1 site, while you scroll | 5 sites |
| --- | ---: | ---: | ---: | ---: |
| **Foxlite** | **12 MB** | **14 MB** | **201 MB** | **217 MB** |
| Foxlite, graphics acceleration off | 9 MB | 11 MB | 76 MB | 235 MB |
| Brave 1.101 | 206 MB | 250 MB | 245 MB | 632 MB |
| Chrome 158 | 235 MB | 241 MB | 256 MB | 650 MB |
| Edge 159 | 507 MB | 369 MB | 461 MB | 794 MB |

Each number is the median of three runs with a fresh profile, for all of a
browser's processes together (the private working set, which is what Task Manager
shows), 20 seconds or more after the last page was opened. Four things to know
when you compare:

- Foxlite hands memory back to Windows once a page has loaded and whenever you pause.
  As soon as you use the page, it takes what it needs again: that is the third column.
  Even at rest its number moves: a new tab was anywhere from 7 to 42 MB.
- A page that never rests keeps its memory. The site in the table is a Wikipedia article.
  Three days later it had a dot that pulses all the time, and Foxlite needed about
  100 MB for it. Two pages that stand still needed 27 to 58 MB that day.
- A heavy page is heavy everywhere. A YouTube video needs 120 to 250 MB in Foxlite
  while it plays, and needed 610 to 740 MB before it handed memory back.
- Brave and Foxlite block ads; Chrome and Edge ran as they come, and Edge's new
  tab page shows news.

Counted with the memory that Windows keeps elsewhere for a browser, the difference
is smaller. [Memory on Windows](docs/windows.md#memory) has those numbers, how this
was measured, and what Foxlite does.

Turning off **Settings ▸ Performance ▸ Graphics acceleration** keeps Foxlite under
100 MB on an ordinary page even while you scroll. Video then takes about four times as
much of the processor, so it is on unless you change it.

There are no such numbers for the Mac yet.

## Install

### On a Mac

You need macOS 12 or later, on Apple Silicon or Intel.

1. Download the `.dmg` file from the
   [latest release](https://github.com/vivekmishra5699/foxlite/releases/latest),
   open it and drag **Foxlite** to Applications.
2. Open Foxlite. It isn't notarized by Apple yet, so macOS blocks the first
   launch. Click **Done**.
3. Open **System Settings ▸ Privacy & Security** and click **Open Anyway** next
   to the message about Foxlite. You only do this once. (On macOS 14 or earlier,
   you can right-click the app and choose **Open** instead.)

Some features need a newer macOS: the reader needs 13.3, and profiles and
fingerprinting protection need 14.

### On Windows

You need Windows 11, or Windows 10 version 1809 or later.

1. Download the file for your PC from the
   [latest release](https://github.com/vivekmishra5699/foxlite/releases/latest).
   (If that release has no Windows file yet, you can
   [build it yourself](docs/windows.md#build-it).)

   | Your PC | The file |
   | --- | --- |
   | Windows 11 or 10 with an Intel or AMD processor: nearly every PC | `Foxlite_<version>_windows_x64.zip` |
   | Windows 11 or 10 with an ARM processor, such as a Snapdragon | `Foxlite_<version>_windows_arm64.zip` |
   | Windows 10, 32-bit: some old PCs | `Foxlite_<version>_windows_x86.zip` |

   **Settings ▸ System ▸ About ▸ System type** in Windows says which one you have.
2. Open the zip and run the installer in it. It installs for your account only and
   doesn't ask for an administrator.
3. It isn't signed yet, so Windows may say "Windows protected your PC". Choose
   **More info**, then **Run anyway**.

[Foxlite on Windows](docs/windows.md) says what is different from the Mac.

### Then

To bring your bookmarks and history from another browser, open **Settings ▸
Bookmarks**. To make Foxlite your default browser, open **Settings ▸ General**.

## What it sends, and to whom

Foxlite has no account, no telemetry and no server of its own. Your history,
bookmarks and passwords stay on your computer. Besides the pages you open, it makes
two kinds of requests by itself:

- **Blocking lists:** every three days (every day on Windows), straight from the people
  who publish them.
- **Update check:** once a day, it asks GitHub for the latest release. It never
  installs anything by itself.

Neither says anything about you, and you can switch both off in Settings. The
engine also warns about fraudulent sites with a check of its own: Safe Browsing on
a Mac, as in Safari, and on Windows SmartScreen, as in Edge, which asks Microsoft
about addresses and downloaded programs.

## A few keys worth knowing

| To do this | On a Mac | On Windows |
| --- | --- | --- |
| Search your open tabs | ⇧⌘A | Ctrl+Shift+A |
| Reopen the tab you just closed | ⇧⌘T | Ctrl+Shift+T |
| Two pages side by side | ⌃⌘S | Ctrl+Shift+E |
| Tabs on top or in the sidebar | ⇧⌘S | Ctrl+Shift+S |
| Hide everything but the page | ⇧⌘F | Ctrl+Shift+F |
| Reader | ⌥⌘R | F9 |
| Fill a saved password | ⌘\ | Ctrl+\ |
| Private tab | ⇧⌘N | Ctrl+Shift+N |

You can see and change every shortcut in **Settings ▸ Keyboard shortcuts**. Here is
[the whole list for the Mac](docs/features.md#default-keyboard-shortcuts).

## For AI agents and scripts

Claude Code, Codex and other MCP clients can use Foxlite as their browser: search
the web, read pages as Markdown, take screenshots, and click through the app you
are building. They work in background tabs of their own, without your logins
unless you allow it. This is off until you switch it on in **Settings ▸ Agents &
automation**.

```bash
# On a Mac
claude mcp add --scope user foxlite -- /Applications/Foxlite.app/Contents/MacOS/foxlite mcp
```

```powershell
# On Windows
claude mcp add --scope user foxlite -- "$env:LOCALAPPDATA\Foxlite\foxlite.exe" mcp
```

**Without a window.** `foxlite headless` opens a page in a Foxlite of its own that you
never see, takes what you ask for and is gone. It has none of your tabs or logins, so it
works with that switch off, too:

```bash
foxlite headless https://example.com > page.md
foxlite headless http://localhost:3000 --screenshot home.png --full-page
foxlite headless https://example.com --pdf page.pdf
```

(**Settings ▸ Agents & automation ▸ Install command** gives you `foxlite` in a terminal.)

Setup for other tools, the command line and the safety rules are in
[docs/agents.md](docs/agents.md).

## What's missing

- Notarization by Apple and a signed installer for Windows, so the first launch
  just works
- Extensions
- Sync between computers
- Passkeys: on a Mac they need a permission that Apple grants to browsers, and on
  Windows nobody has tried them yet
- Notifications from sites
- A Linux (WebKitGTK) version, planned in this repository

The Intel version hasn't been tried on a real Intel Mac yet. If you have one, an
[issue](https://github.com/vivekmishra5699/foxlite/issues) saying how it went
would help a lot.

## Build it yourself

With Rust, Node.js and the Xcode command-line tools installed:

```bash
git clone https://github.com/vivekmishra5699/foxlite.git
cd foxlite
npm install
npm run dev      # build and run
npm run build    # make the app and the .dmg
```

On Windows you need the Visual Studio Build Tools instead of Xcode's, and `npm
run build` makes the installer: see [Foxlite on Windows](docs/windows.md#build-it).

[CONTRIBUTING.md](CONTRIBUTING.md) covers the tests and the rules the code keeps
to (its guardrails), and [docs/architecture.md](docs/architecture.md) explains
how it all fits together.

## License

Foxlite is licensed under the [Apache License 2.0](LICENSE). The blocking lists,
the article finder in the reader, the icons and the typeface come from other
projects and keep their own licenses, listed in
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
