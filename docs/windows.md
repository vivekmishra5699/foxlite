# Foxlite on Windows

Foxlite is made for Windows 10 (version 1809 or later) and Windows 11, on PCs
with an Intel, AMD or ARM processor. It is tested on Windows 11, with Intel and
ARM processors, and on Windows 10 22H2. The 32-bit version is tested on a 64-bit
Windows 11, not yet on a 32-bit Windows 10. It uses Microsoft Edge WebView2, the
engine that Windows keeps up to date, in the way the Mac version uses WebKit.

## Install

1. Run `Foxlite_<version>_x64-setup.exe`, or `…_arm64-setup.exe` on a PC with an
   ARM processor, or `…_x86-setup.exe` on a 32-bit Windows 10 (Settings ▸ System ▸
   About ▸ System type says which you have). It installs for your account only, so it
   doesn't ask for an administrator.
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
| Menu bar | Everything is in **☰** (F10 or Alt+F), a panel that arrow keys and the first letters of a row work in |
| Glass that shows what is behind the window | Painted glass in the colours of the theme, and themes you make yourself ([more](#the-glass)) |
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

## The glass

Foxlite's window is a pane of frosted glass in the colours of the theme: light falls
through it from two sides, a fine grain lies over it, and tabs, menus and Foxlite's own
pages are made of the same. **Settings ▸ Appearance ▸ Colour theme** has five, each for
dark and light: Ink, which Foxlite comes with, Foxlite, Midnight, Aurora and Dusk.

**New theme** makes one of your own, there or under **Customise** on the home page:

- Give it any name, and keep as many as 24 of them.
- Choose its two lights, the background and the accent, and turn the dial to where the
  light comes from. **Strength**, **Spread** and **Frost** say how much colour there is,
  how far it reaches and how grainy the glass is. The window follows while you do.
- **Surprise me** puts together colours that go with each other.
- It is saved as you go. A click on its card wears it again, and lets you change,
  rename or delete it.

Whatever colours you choose, text stays readable: Foxlite makes them lighter or darker
until it is, for dark and light separately.

The glass is painted, and what is behind the window doesn't show through. So it looks
the same over everything and on Windows 10, moving the window costs nothing, and the
graphics chip has no work with it. In a contrast theme of Windows' the window is plain,
in that theme's colour.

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

## If something crashes

A browser runs in many processes, and Foxlite notices when one of them is gone:

- **A page** loads again. One that crashes twice within a minute gets a page that says
  so, with a button to try again.
- **Foxlite's own bar** comes back within a second or two, and the pages stay as they are.
- **The graphics process** is started again by the engine. The pages stay.
- **The whole engine** (WebView2) takes everything with it. Foxlite then closes and opens
  again by itself, with the tabs it had, whatever **On startup** says in Settings. If the
  engine stops again within a minute, Foxlite says what to do about it instead of
  starting over and over.

## What isn't there yet

Notifications from sites. The Mac version doesn't have them either.

A tab that wakes up has its back and forward list again, but at most 15 pages
back and 10 forward. Going back loads the page again, at its top and with empty
forms.

## Memory

Most of a browser's memory belongs to its pages. What Foxlite does about it on
Windows:

- **What a page needed only to load goes back.** A page takes far more memory to load
  than to be there, and Chromium keeps all of it while the PC has plenty. Eight seconds
  after a page has loaded, as soon as you pause, Foxlite has its scripts' garbage
  collected and hands back to Windows what is left unused, once for each page. What is
  needed again returns at the first touch. A YouTube page went from 420 to about 300 MB
  by the first step alone, and scrolling right afterwards was as smooth as before (no
  frame took longer than 33 ms). The PC gets most of it: when Foxlite gave up 404 MB,
  Windows had 311 MB more free; the rest it keeps compressed.
- **When you pause** for half a minute or more, to read or to work in another program, all
  of Foxlite hands back what it doesn't use. Once in each pause.
- **Tabs you can't see** give memory back after 8 seconds, and so does everything
  in a minimised window. Foxlite asks WebView2 for that (`MemoryUsageTargetLevel`).
  The page goes on running. A tab that plays sound, or that an agent works in, is
  left alone.
- **Tabs you haven't looked at for 5 minutes stand still.** Their scripts and timers
  stop, so they can't fill the memory again that they gave back. They go on where they
  were as soon as you look, without loading. Some tabs keep running: pinned ones, one that
  plays sound, is in a call or saves a file, and one that you gave a file to in the last
  hour or typed something in that you haven't sent. So **pin a tab** that should go on
  in the back, a chat for example. With five sites open, this alone took Foxlite from 516
  to 321 MB of RAM a minute later (median of four rounds, side by side). What is committed
  stays the same.
- **Idle tabs go to sleep** after 30 minutes. If more than six tabs are behind the
  front one, those you used least recently go after 10, and all of them after 5 while
  more than 85% of the PC's memory is in use. **Settings ▸ Performance** has other
  times. With "Never", tabs don't stand still either.
- **Tabs of the same site share a process.** If one of them crashes, the others of
  that site reload, too. Different sites, profiles, private tabs and agents' tabs
  never share one.
- **Blocked frames cost nothing.** An ad in a frame of its own would get a process
  of its own, even with nothing in it. Foxlite leaves the frame blank inside the page
  instead. On five sites with many ads that was 8 page processes in place of 14, 65 MB
  less RAM and 110 MB less committed memory (medians of four rounds).
- **The 340,000 blocking rules** are kept in a compact form. Foxlite's own process
  needed 16 to 18 MB of RAM with the first 200,000, where it used to need 37. The
  100,000 of them that are nothing but the name of a host take less than 1 MB more:
  only a number made from each name is kept.
- **Graphics acceleration** can be turned off in **Settings ▸ Performance**. The
  processor then puts pages together. That saves about 100 MB while you use a page.
  Scrolling took about 40% more processor time in a test, and a playing video four times
  as much. 3D stays with the graphics card.

### The numbers

RAM in use (private working set, as in Task Manager):

| | New tab | 1 site | 1 site, while you scroll | 5 sites |
| --- | ---: | ---: | ---: | ---: |
| **Foxlite** | **12 MB** | **14 MB** | **201 MB** | **217 MB** |
| Foxlite, graphics acceleration off | 9 MB | 11 MB | 76 MB | 235 MB |
| Brave 1.101 | 206 MB | 250 MB | 245 MB | 632 MB |
| Chrome 158 | 235 MB | 241 MB | 256 MB | 650 MB |
| Edge 159 | 507 MB | 369 MB | 461 MB | 794 MB |

Committed memory (also counts what Windows has moved out of RAM):

| | New tab | 1 site | 1 site, while you scroll | 5 sites |
| --- | ---: | ---: | ---: | ---: |
| **Foxlite** | **210 MB** | **306 MB** | **405 MB** | **769 MB** |
| Foxlite, graphics acceleration off | 160 MB | 242 MB | 247 MB | 632 MB |
| Brave 1.101 | 322 MB | 380 MB | 474 MB | 985 MB |
| Chrome 158 | 438 MB | 384 MB | 403 MB | 867 MB |
| Edge 159 | 629 MB | 465 MB | 556 MB | 936 MB |

So the RAM falls much more than what is committed: most of the saving is memory that
Windows can give to other programs until the page needs it again. That is worth
something, but it isn't the same as not needing it, which is why both tables are here.

How they were measured, on 28 December 2026: Windows 11 Pro, 32 GB of RAM, Intel Iris Xe
graphics, WebView2 and Edge 159.0.4402.78, Brave 1.101.68 and Chrome 158.0.8127.110. The
four browsers ran side by side, each from a fresh profile, for three rounds; the tables
show the medians. They opened a new tab, then Wikipedia (which was then scrolled without a
pause), then GitHub, BBC News, MDN and The Guardian. The memory of all processes was added
up more than 20 seconds after the last page was opened. The line with graphics
acceleration off comes from a round of its own, with three Foxlites with it and three
without. Foxlite was a debug build, which needs about the same memory as the one you
install. At rest its RAM moves by some megabytes from one moment to the next: in three
later rounds a new tab had 7 to 19 MB after 25 seconds and 26 to 33 MB after 50, with 195
to 210 MB committed.

On 31 December, with every blocking list fetched, a new tab had 37 to 42 MB after 35 to 50
seconds, and the Wikipedia article 100 to 106 MB: it had a dot by then that pulses all the
time, so the page never rests and takes its memory back. Two pages without such a thing,
example.com and one of MDN, had 27 and 32 MB after 25 seconds and 44 and 58 MB after 45.
What was committed had not changed.

A page that plays needs more: one YouTube video took 124 MB right after memory was handed
back and 251 MB a quarter of a minute later, against 611 to 710 MB without that.

The first clicks after a rest are as quick as without it: opening the menu took 4 to 13 ms
(10 to 17 without), Settings 229 to 280 ms (225 to 249).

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
text from `foxlite` in a variable or a file, tell it once per window that it is
UTF-8: `[Console]::OutputEncoding = [Text.Encoding]::UTF8`. It also drops the quotes
around an address with `&` in it, and the rest of the address with them. Give it two
kinds: `foxlite ctl read '"https://example.com/?a=1&b=2"'`.

[Without a window](agents.md#without-a-window-headless) it is `foxlite headless`,
and for an agent:

```powershell
claude mcp add --scope user foxlite-headless -- "$env:LOCALAPPDATA\Foxlite\foxlite.exe" headless mcp
```

A headless Foxlite and its WebView2 processes are one job to Windows, so none of them
outlives it, however it ends. It draws without the graphics card, which takes 20 MB
less and gives the same pictures on every PC. On the test PC a small page took about
2 seconds from start to end, and a Wikipedia article 70 MB of RAM while it was open
(all processes, 31 December 2026).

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

For a 32-bit Windows 10 the target is `i686-pc-windows-msvc`. What the usual build tools
bring is enough, and the result runs on a 64-bit Windows, too.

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
                                   # webapp, agent, motion, devtools, reading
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
| `engine.rs`, `adblock.rs` | Blocking, with Brave's engine ([`adblock`](https://github.com/brave/adblock-rust)) and the same lists as on the Mac |
| `page_scripts.rs`, `procedures.js` | The scripts a filter has for a site, in the page before its own; filters that look at the page's text |
| `memory.rs` | Less memory: for pages that have loaded, tabs nobody sees, and all of Foxlite in the back |
| `requests.rs`, `privacy.rs` | What pages may ask for, HTTPS-first, cookies |
| `downloads.rs`, `closing.rs` | Downloads, and closing a tab that has one |
| `panel.rs`, `pane.rs`, `split.rs`, `full_screen.rs` | Views Foxlite draws itself |
| `frame.rs`, `corners.rs` | The window without a title bar, its round corners and the pages' |
| `sheet.rs`, `own_look.rs` | The painted glass; the theme in pages Foxlite writes itself, such as an error |
| `tools.rs`, `tool_keys.rs` | The developer tools beside the page, and the browser's shortcuts while you type in them |
| `handover.rs` | A page takes the place of the last one without a flash, also where that one is see-through |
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
