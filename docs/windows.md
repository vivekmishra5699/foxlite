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
| Docked Web Inspector | Edge's DevTools in a window of their own |

When SmartScreen holds back a downloaded program because few people have it,
Foxlite asks whether to keep or delete it.

## What isn't there yet

Notifications from sites. The Mac version doesn't have them either.

A tab that wakes up has its back and forward list again, but at most 15 pages
back and 10 forward. Going back loads the page again, at its top and with empty
forms.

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
                                   # webapp, agent
src-tauri\target\debug\foxlite.exe
```

`webapp` also needs `FOXLITE_WEBAPP_ROOT`, a folder inside that one. `agent` needs
a short folder name: the path of its socket may have 107 characters at most.
`devtools` is Mac-only and ends with status 3. Debug builds only: a release build
ignores these variables. Leave the window alone while a test runs: minimised, it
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
| `keys.rs`, `menus.rs`, `dialogs.rs` | Shortcuts, menus and questions |
| `secrets.rs` | The password key and the check that it is you |
| `http_auth.rs`, `certificate.rs` | Sites that ask for a name and password over HTTP; a site's certificate |
| `fingerprint.rs` | Fingerprinting protection |
| `history.rs` | The back and forward list of a tab that slept |
| `apps.rs`, `icons.rs` | Sites installed as apps, and their icons |
| `agent.rs`, `picture.rs`, `local_network.rs` | Agents' tabs: what they do, their pictures, what they can't reach |
| `processes.rs`, `access.rs`, `command.rs` | Who connects, the folder of the socket, the `foxlite` command |
| `incoming.rs`, `system.rs` | Links from other programs, the default browser, what Windows is set to |

Two rules for changes there:

- **Never wait inside a WebView2 callback.** WebView2 sends no other event until
  the callback returns, so waiting for one freezes Foxlite. Use `later`, `post`,
  `after` or `in_background` from `mod.rs`.
- **Don't switch on `Runtime.enable`** in the DevTools protocol. Pages can tell,
  and some then treat the visitor as a robot.
