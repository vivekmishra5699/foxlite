# Foxlite on Windows

Foxlite is made for Windows 10 (version 1809 or later) and Windows 11, on PCs
with an Intel, AMD or ARM processor. It is tested on Windows 11, with Intel and
ARM processors, and on Windows 10 22H2. It uses Microsoft Edge WebView2, the
engine that Windows keeps up to date, in the way the Mac version uses WebKit.

## Install

1. Run `Foxlite_<version>_x64-setup.exe`, or `…_arm64-setup.exe` on a PC with an
   ARM processor (Settings ▸ System ▸ About ▸ System type says which you have). It
   installs for your account only, so it doesn't ask for an administrator.
2. The installer isn't signed yet, so Windows may say "Windows protected your
   PC". Choose **More info**, then **Run anyway**. Only do this with a file from
   someone you trust.
3. If WebView2 is missing, the installer downloads it from Microsoft. Windows 11
   and up-to-date copies of Windows 10 already have it.

To make Foxlite your default browser, open **☰ ▸ Settings ▸ General** and choose
**Make default**. Windows opens its own settings, where you choose **Set default**
next to Foxlite.

Remove Foxlite in **Windows Settings ▸ Apps ▸ Installed apps**. The uninstaller
asks whether to delete your data, too.

## What is different from the Mac

| On a Mac | On Windows |
| --- | --- |
| Traffic lights at the start of the tab row | Minimise, maximise and close at its end |
| Menu bar | Everything is in **☰** |
| ⌘ shortcuts | Ctrl shortcuts; the list is in **Settings ▸ Keyboard shortcuts** |
| Touch ID or the Mac's password | Windows Hello, or your Windows password |
| Password key in the Keychain | Password key that only your Windows account can read (DPAPI) |
| WebKit's tracking prevention | Edge's tracking prevention, and no cookies for sites embedded in other sites |
| WebKit's fingerprinting protection | Foxlite's own: a script in every page, but not in a page's background workers |
| A site's certificate in a macOS sheet | In the certificate window Windows has |
| Sites installed as apps, in Applications | In the Start menu, under **Foxlite Apps** |
| `foxlite` command in `/usr/local/bin` or `~/.local/bin` | On your Path, in `%LOCALAPPDATA%\Foxlite\bin` |
| Safe Browsing | SmartScreen, which asks Microsoft about addresses and downloaded programs |
| Pages see the Mac's light or dark look | Pages, their menus and scroll bars follow Foxlite's own theme |
| Docked Web Inspector | Edge's DevTools, beside the page ([more](#developer-tools)) |

When SmartScreen holds back a downloaded program because few people have it,
Foxlite asks whether to keep or delete it.

## Developer tools

**F12**, **Ctrl+Shift+I** and **Inspect** in a page's menu open them at the right
of the page; the same keys close them.

- Drag the gap between page and tools to change their size. A double-click on it
  brings back the usual one. Foxlite remembers what you chose.
- The buttons above the tools move them below the page, put them in a window of
  their own, or close them. In a narrow window they are always below.
- They belong to their tab: another tab doesn't show them, and a tab that has
  them open doesn't go to sleep.
- While you type in them, new tab, close tab, next tab and the other tab and window
  shortcuts are still the browser's. All others are the tools' own: Ctrl+F searches
  in them, Ctrl+L clears their console.

## What isn't there yet

Notifications from sites. The Mac version doesn't have them either.

A tab that wakes up has its back and forward list again, but at most 15 pages
back and 10 forward. Going back loads the page again, at its top and with empty
forms.

## Memory

Most of a browser's memory belongs to its pages. What Foxlite does about it on
Windows:

- **Tabs you can't see** give memory back after 8 seconds, and so does everything
  in a minimised window. Foxlite asks WebView2 for that (`MemoryUsageTargetLevel`).
  The page goes on running. A tab that plays sound, or that an agent works in, is
  left alone.
- **Idle tabs go to sleep** after 30 minutes, or after 5 while more than 85% of
  the PC's memory is in use. **Settings ▸ Performance** has other times.
- **Tabs of the same site share a process.** If one of them crashes, the others of
  that site reload, too. Different sites, profiles, private tabs and agents' tabs
  never share one.
- **The 200,000 blocking rules** are kept in a compact form. Foxlite's own process
  needs 16 to 18 MB of RAM with them; it used to need 37.
- **Graphics acceleration** can be turned off in **Settings ▸ Performance**. The
  processor then puts pages together. That saves 50 to 200 MB, and scrolling took
  about 40% more processor time in a test. 3D stays with the graphics card.

### The numbers

RAM in use (private working set, as in Task Manager):

| | New tab | 1 site | 5 sites | 10 sites |
| --- | ---: | ---: | ---: | ---: |
| **Foxlite** | **172 MB** | **210 MB** | **468 MB** | **1,104 MB** |
| Foxlite, graphics acceleration off | 107 MB | 158 MB | 350 MB | 904 MB |
| Brave 1.101 | 178 MB | 239 MB | 613 MB | 1,429 MB |
| Chrome 158 | 202 MB | 232 MB | 768 MB | 1,783 MB |
| Edge 159 | 416 MB | 442 MB | 775 MB | 1,794 MB |
| Foxlite before this work | 198 MB | 253 MB | 654 MB | 1,575 MB |

Committed memory (also counts what Windows has moved out of RAM):

| | New tab | 1 site | 5 sites | 10 sites |
| --- | ---: | ---: | ---: | ---: |
| **Foxlite** | **233 MB** | **295 MB** | **767 MB** | **1,673 MB** |
| Foxlite, graphics acceleration off | 166 MB | 242 MB | 633 MB | 1,530 MB |
| Brave 1.101 | 394 MB | 437 MB | 900 MB | 2,238 MB |
| Chrome 158 | 349 MB | 376 MB | 1,157 MB | 2,595 MB |
| Edge 159 | 507 MB | 549 MB | 939 MB | 2,120 MB |
| Foxlite before this work | 269 MB | 332 MB | 798 MB | 1,835 MB |

"Before this work" is version 0.2.0 as it was on 26 December 2026. The RAM of
tabs you can't see falls much more than what is committed for them: a good part of
the saving is memory that Windows can give to other programs until the tab needs it
again.

How they were measured, on 26 and 27 December 2026: Windows 11 Pro, 32 GB of RAM, Intel
Iris Xe graphics, WebView2 159.0.4402.78, Brave 1.101.68, Chrome 158.0.8127.110 and
Edge 159.0.4402.78. Each run started from a fresh profile, in a window of 630 × 860
pixels, and opened these pages, each in a tab: Wikipedia, GitHub, BBC News, MDN,
The Guardian, YouTube, Stack Overflow, Amazon, CNN and IMDb. The memory of all
processes was added up on the new tab page, and 14 seconds or more after the first,
the fifth and the tenth page was opened. The tables show the median of three runs.
With ten sites, single runs were up to 16% away from it, because news sites show
other videos and ads each time.

Pages are as fast as before, as far as this PC can tell: Speedometer 3.1 averaged
17.7 before and 17.5 after, in three runs each that took turns. Single runs went from
15 to 21. V8's own memory switches were tried, too, and left out: scripts ran 10 to
20% slower for next to no RAM.

## For AI agents and scripts

Everything in [agents.md](agents.md) works on Windows too, with these lines:

```powershell
# Claude Code
claude mcp add --scope user foxlite -- "$env:LOCALAPPDATA\Foxlite\foxlite.exe" mcp
# Codex CLI
codex mcp add foxlite -- "$env:LOCALAPPDATA\Foxlite\foxlite.exe" mcp
```

In a terminal, use the `foxlite` command: **Settings ▸ Agents & automation ▸
Install command** puts it on your Path, for terminals you open after that.
`foxlite.exe ctl` works, too, but Command Prompt and PowerShell don't wait for it
to finish.

PowerShell takes what programs print for an old character set. Before you put
text from `foxlite ctl` in a variable or a file, tell it once per window that it is
UTF-8: `[Console]::OutputEncoding = [Text.Encoding]::UTF8`.

Who asks to control Foxlite comes from Windows (the process at the other end of
the socket, its file, and the signature on that file). Foxlite refuses a program
that runs as another user, and doesn't start itself for one that runs as
administrator.

## Build it

You need Rust (the MSVC toolchain), Node.js, and the "Desktop development with
C++" workload of the Visual Studio Build Tools.

```powershell
npm install
npm run dev      # build and run
npm run build    # the installer, in src-tauri\target\release\bundle\nsis\
```

For PCs with an ARM processor, on any PC, with the "MSVC ARM64/ARM64EC build tools"
of the Visual Studio Installer (in "Individual components"):

```powershell
rustup target add aarch64-pc-windows-msvc
npm run tauri -- build --target aarch64-pc-windows-msvc
# in src-tauri\target\aarch64-pc-windows-msvc\release\bundle\nsis\
```

`src-tauri/tauri.windows.conf.json` holds what the installer needs on top of
`tauri.conf.json`. `src-tauri/windows/installer.nsh` registers Foxlite as a
browser, with the same keys as `register` in `src-tauri/src/win/incoming.rs`:
change both together. `src-tauri/icons/icon.ico` is `icon.png` without its margin,
in nine sizes from 16 to 256 pixels. `src-tauri/windows/sidebar.bmp` is the
picture in the installer, twice the size NSIS shows so that it stays sharp.

## Tests

`cargo fmt`, `cargo clippy` and `cargo test` work as in
[CONTRIBUTING.md](../CONTRIBUTING.md#checks). `tests/webkit.rs` tests a Mac-only
part and is empty here.

The [self-tests](../CONTRIBUTING.md#self-tests) need a folder of their own for
Foxlite's files. On Windows `FOXLITE_DATA_DIR` names it, in place of `HOME` and
`CFFIXED_USER_HOME`:

```powershell
$env:FOXLITE_DATA_DIR = "$env:TEMP\fx"
$env:FOXLITE_SELFTEST = "basics"   # or 1, ui, daily, tabs2, profiles, layouts,
                                   # system, coldlink, frame, privacy,
                                   # webapp, agent, motion, devtools
src-tauri\target\debug\foxlite.exe
```

`webapp` also needs `FOXLITE_WEBAPP_ROOT`, a folder inside that one. `agent` needs
a short folder name: the path of its socket may have 107 characters at most.
`motion` films its own window while tabs open and close, and looks for flashes: it
needs a screen, and nothing over the window. `devtools` checks the developer tools
beside the page. Debug builds only: a release build ignores these variables. Leave the window alone while a test runs: minimised, it
has no position to check.

CI runs `ui` and the ones that need no other site, on Windows Server and on
Windows 11 with an ARM processor, then installs Foxlite and removes it again.

## How it is put together

The Mac parts of the app call AppKit and WebKit through `native.rs`. On Windows
the same functions come from `src-tauri/src/win/`, so the rest of the code is
shared. The main files:

| File | What it does |
| --- | --- |
| `mod.rs` | The registry of web views, and work that has to wait for the main thread |
| `nav.rs` | Loads: progress, the address, errors, Foxlite's own pages |
| `cdp.rs`, `world.rs`, `*.js` | Foxlite's scripts in pages, in an isolated world |
| `adblock.rs`, `matcher.rs` | Blocking, from the same rules as on the Mac |
| `memory.rs` | Less memory for tabs nobody sees |
| `requests.rs`, `privacy.rs` | What pages may ask for, HTTPS-first, cookies |
| `downloads.rs`, `closing.rs` | Downloads, and closing a tab that has one |
| `panel.rs`, `pane.rs`, `split.rs`, `full_screen.rs` | Views Foxlite draws itself |
| `frame.rs`, `corners.rs` | The window without a title bar, its round corners and the pages' |
| `tools.rs`, `tool_keys.rs` | The developer tools beside the page, and the browser's shortcuts while you type in them |
| `handover.rs` | A new page takes the place of the last one without a flash |
| `keys.rs`, `menus.rs`, `dialogs.rs` | Shortcuts, menus and questions |
| `secrets.rs` | The password key and the check that it is you |
| `http_auth.rs`, `certificate.rs` | Sites that ask for a name and password over HTTP; a site's certificate |
| `fingerprint.rs` | Fingerprinting protection |
| `history.rs` | The back and forward list of a tab that slept |
| `apps.rs`, `icons.rs` | Sites installed as apps, and their icons |
| `agent.rs`, `picture.rs`, `local_network.rs` | Agents' tabs: what they do, their pictures, what they can't reach |
| `processes.rs`, `access.rs`, `command.rs` | Who connects, the folder of the socket, the `foxlite` command |
| `incoming.rs`, `system.rs` | Links from other programs, the default browser, what Windows is set to |

`src-tauri/windows/app.manifest` says that Foxlite is written for Windows 10 and
11. Without it, Windows doesn't let one window lie half transparent in another, and
the pages' round corners would be square.

Windows 11 rounds windows by 8 pixels and has no setting for more. Foxlite's
window has 14, like its pages: Windows is told that the window may be see-through,
and Foxlite leaves its corners out. So whatever it paints there itself has to be
opaque (`pane::cover`), or the desktop shows. The shadow is still Windows', for its
own corners. The piece missing between those and ours is painted as well (`Shade` in
`frame.rs`, measured on Windows 11 for dark and light, in front and behind). Maximised,
snapped and on Windows 10 the window has square corners, as all others.

WebView2 opens its developer tools only as a window of their own. `tools.rs` waits
for that window and takes it into Foxlite's, without its title bar.

Two rules for changes there:

- **Never wait inside a WebView2 callback.** WebView2 sends no other event until
  the callback returns, so waiting for one freezes Foxlite. Use `later`, `post`,
  `after` or `in_background` from `mod.rs`.
- **Don't switch on `Runtime.enable`** in the DevTools protocol. Pages can tell,
  and some then treat the visitor as a robot.
