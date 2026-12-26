<div align="center">

<img src="src-tauri/icons/128x128@2x.png" width="112" alt="Foxlite's icon: a fox's face that is also a navigation arrow">

# Foxlite

**A small, fast browser for the Mac, and now for Windows.**<br>
Blocks ads and trackers, puts idle tabs to sleep, and stays out of your way.

[![Latest release](https://img.shields.io/github/v/release/vivekmishra5699/foxlite?label=release&color=c2571a)](https://github.com/vivekmishra5699/foxlite/releases/latest)
[![License: Apache 2.0](https://img.shields.io/badge/license-Apache%202.0-blue)](LICENSE)

[**Download for macOS**](https://github.com/vivekmishra5699/foxlite/releases/latest) ·
[Install](#install) ·
[Windows](docs/windows.md) ·
[All features](docs/features.md) ·
[For AI agents](docs/agents.md) ·
[Contributing](CONTRIBUTING.md)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/home-dark.webp">
  <img src="docs/images/home-light.webp" width="900" alt="A Foxlite window: tabs with a group named Kyoto trip, the address bar, and the new tab page with a clock, a search box and tiles for favourite sites">
</picture>

</div>

## Why Foxlite

Most browsers bring their own copy of a browser engine. Foxlite uses WebKit, the
engine that is already on your Mac and that Safari runs on. That keeps the
download at about 15 MB, and engine updates arrive with macOS.

Everything around the engine is Foxlite's own: tabs, blocking, passwords,
profiles and the interface, written in Rust and plain JavaScript with
[Tauri](https://tauri.app).

## What you get

**Tabs your way.** Tab groups, pinned tabs, split view and several windows. Put
the tabs on top, in one compact row or in a sidebar, or hide everything with
Zen. ⌃⇥ switches between your most recent tabs.

**Quiet pages.** Ads, trackers, cookie banners, malware and phishing sites are
blocked by about 200,000 built-in rules, which update themselves. If a site
breaks, turn blocking off for that site alone.

**Low memory use.** Tabs you haven't used for 30 minutes go to sleep, and wake up
where you left them.

**Passwords.** Foxlite saves your logins, fills the one you pick and suggests
strong ones. They are encrypted with a key in your Mac's Keychain, and filling
asks for Touch ID or your Mac's password.

**Privacy.** HTTPS is tried first, and WebKit's tracking and fingerprinting
protection are on. Private tabs keep no history, and their cookies and logins go
when you close them. Profiles keep work and personal logins apart.

**Easy reading.** A reader for articles, find in page, page translation and zoom
that is remembered for each site.

**An address bar that finds things.** It searches your open tabs, bookmarks and
history on your Mac. Shortcuts like `!w fox` go straight to Wikipedia and about
400 other sites.

**Web apps.** Turn any site into an app with its own window and Dock icon.

The details are in [the full feature list](docs/features.md).

<table>
  <tr>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/images/sidebar-dark.webp">
        <img src="docs/images/sidebar-light.webp" alt="Foxlite with its tabs in a sidebar: two pinned tabs, a tab group, a sleeping tab, and an article beside them">
      </picture>
    </td>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/images/address-dark.webp">
        <img src="docs/images/address-light.webp" alt="Typing in the address bar: a web search, an open tab to switch to, a bookmark, pages from history and an earlier search">
      </picture>
    </td>
  </tr>
  <tr>
    <td align="center">Tabs in the sidebar</td>
    <td align="center">Open tabs, bookmarks and history in one place</td>
  </tr>
</table>

## Install

You need macOS 12 or later, on Apple Silicon or Intel.

1. Download the `.dmg` file from the
   [latest release](https://github.com/vivekmishra5699/foxlite/releases/latest),
   open it and drag **Foxlite** to Applications.
2. Open Foxlite. It isn't notarized by Apple yet, so macOS blocks the first
   launch. Click **Done**.
3. Open **System Settings ▸ Privacy & Security** and click **Open Anyway** next
   to the message about Foxlite. You only do this once. (On macOS 14 or earlier,
   you can right-click the app and choose **Open** instead.)

To bring your bookmarks and history from another browser, open **Settings ▸
Bookmarks**. To make Foxlite your default browser, open **Settings ▸ General**.

Some features need a newer macOS: the reader needs 13.3, and profiles and
fingerprinting protection need 14.

**On Windows**, run the `…_x64-setup.exe` installer. It isn't signed yet, so
Windows warns about it the first time. [Foxlite on Windows](docs/windows.md) has
the steps, and what is different or missing there. This page describes the Mac
version.

## What it sends, and to whom

Foxlite has no account, no telemetry and no server of its own. Your history,
bookmarks and passwords stay on your Mac. Besides the pages you open, it makes
two kinds of requests by itself:

- **Blocking lists:** every three days, straight from the people who publish them.
- **Update check:** once a day, it asks GitHub for the latest release. It never
  installs anything by itself.

Neither says anything about you, and you can switch both off in Settings. WebKit
also warns about fraudulent sites with its own check (Safe Browsing), as it does
in Safari.

## A few keys worth knowing

| To do this | Press |
| --- | --- |
| Search your open tabs | ⇧⌘A |
| Reopen the tab you just closed | ⇧⌘T |
| Two pages side by side | ⌃⌘S |
| Tabs on top or in the sidebar | ⇧⌘S |
| Hide everything but the page | ⇧⌘F |
| Reader | ⌥⌘R |
| Fill a saved password | ⌘\ |
| Private tab | ⇧⌘N |

You can change every shortcut in **Settings ▸ Keyboard shortcuts**. Here is
[the whole list](docs/features.md#default-keyboard-shortcuts).

## For AI agents and scripts

Claude Code, Codex and other MCP clients can use Foxlite as their browser: search
the web, read pages as Markdown, take screenshots, and click through the app you
are building. They work in background tabs of their own, without your logins
unless you allow it. This is off until you switch it on in **Settings ▸ Agents &
automation**.

```bash
claude mcp add --scope user foxlite -- /Applications/Foxlite.app/Contents/MacOS/foxlite mcp
```

[On Windows](docs/windows.md#for-ai-agents-and-scripts) the path is another one.

Setup for other tools, the command line and the safety rules are in
[docs/agents.md](docs/agents.md).

## What's missing

- Notarization by Apple, so the first launch just works
- Extensions
- Sync between Macs
- Passkeys (they need a permission that Apple grants to browsers)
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
