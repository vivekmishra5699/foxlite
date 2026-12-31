//! What `foxlite mcp` and `foxlite ctl` need of Windows: the owner's
//! folders, the terminal they were started from, starting Foxlite in the
//! background — and the `foxlite` command itself.
//!
//! Foxlite is a program with windows, and Windows gives those no terminal.
//! So the command is a small script next to it: a script waits for what it
//! runs, and what it runs then joins the terminal ([`join_terminal`]).
//!
//! ```text
//! …\Foxlite\foxlite.exe
//! …\Foxlite\bin\foxlite.cmd    for Command Prompt and PowerShell
//! …\Foxlite\bin\foxlite        for Git Bash
//! ```
//!
//! `bin` is put on the owner's Path when they ask for the command in
//! Settings, and taken off it with Foxlite (`installer.nsh`).

use std::path::{Path, PathBuf};

use windows::core::{w, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, LPARAM, WAIT_OBJECT_0, WIN32_ERROR, WPARAM,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetFileType, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_TYPE_UNKNOWN, OPEN_EXISTING,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Console::{
    AttachConsole, GetConsoleMode, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, CONSOLE_MODE,
    STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::Threading::{
    CreateProcessW, WaitForSingleObject, CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP,
    DETACHED_PROCESS, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_RoamingAppData, SHGetKnownFolderPath, KF_FLAG_DEFAULT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
};

use super::Wide;
use crate::agent::wire::APP_IDENTIFIER;

// ---- folders -------------------------------------------------------------------------

fn known(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let at = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let path = at.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(at.0 as *const _));
        path
    }
}

/// (where Foxlite's settings are, where what stays on this PC is), as
/// `store::data_dir` and `store::local_data_dir` find them.
pub fn folders() -> (PathBuf, PathBuf) {
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("FOXLITE_DATA_DIR").map(PathBuf::from) {
        if dir.is_absolute() {
            return (dir.clone(), dir.join("local"));
        }
    }
    let of = |id| known(id).unwrap_or_default().join(APP_IDENTIFIER);
    (of(&FOLDERID_RoamingAppData), of(&FOLDERID_LocalAppData))
}

// ---- the terminal --------------------------------------------------------------------

/// Read from and write to the terminal this was started from. What already
/// goes elsewhere (`> file`, a pipe) stays.
pub fn join_terminal() {
    let there = |h: windows::core::Result<HANDLE>| {
        h.ok().filter(|h| {
            !h.is_invalid() && !h.0.is_null() && unsafe { GetFileType(*h) } != FILE_TYPE_UNKNOWN
        })
    };
    let all = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];
    unsafe {
        // Joining points all three at the terminal, so what goes elsewhere
        // has to be known before.
        let before = all.map(|which| there(GetStdHandle(which)));
        // (Fails when there is none: then there is nothing to join.)
        if AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
            return;
        }
        for (which, before) in all.into_iter().zip(before) {
            let mut mode = CONSOLE_MODE::default();
            if let Some(h) = before.filter(|h| GetConsoleMode(*h, &mut mode).is_err()) {
                let _ = SetStdHandle(which, h);
                continue;
            }
            if there(GetStdHandle(which)).is_some() {
                continue;
            }
            let name = if which == STD_INPUT_HANDLE {
                w!("CONIN$")
            } else {
                w!("CONOUT$")
            };
            let to = CreateFileW(
                name,
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            );
            if let Ok(h) = to {
                let _ = SetStdHandle(which, h);
            }
        }
    }
}

// ---- starting Foxlite ----------------------------------------------------------------

/// Start the owner's Foxlite, the one at `exe`, behind what they are doing.
pub fn launch(exe: &Path) -> Result<(), String> {
    if super::processes::elevated() {
        return Err(
            "this runs as administrator, and Foxlite shouldn't: start Foxlite yourself and try \
             again"
                .into(),
        );
    }
    start(exe, &["--background".into()], true).map(drop)
}

/// A Foxlite this one has started.
pub struct Started(HANDLE);

impl Started {
    pub fn ended(&mut self) -> bool {
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 }
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Start the Foxlite at `exe` with `args` (words that need no quotes). It
/// gets nothing of ours: not the pipes an agent talks to us through (which
/// would stay open as long as it runs), nor, if it `stays`, our place in its
/// group of processes (which may be ended with the agent).
pub fn start(exe: &Path, args: &[String], stays: bool) -> Result<Started, String> {
    let program = Wide::new(&exe.to_string_lossy());
    let folder = Wide::new(&exe.parent().unwrap_or(exe).to_string_lossy());
    let alone = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    let mut last = None;
    // (Leaving the group may not be allowed.)
    let leaving = [alone | CREATE_BREAKAWAY_FROM_JOB, alone];
    for flags in &leaving[usize::from(!stays)..] {
        let line = format!("\"{}\" {}", exe.display(), args.join(" "));
        let mut line: Vec<u16> = line.encode_utf16().chain([0]).collect();
        let how = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut made = PROCESS_INFORMATION::default();
        let r = unsafe {
            CreateProcessW(
                program.p(),
                Some(PWSTR(line.as_mut_ptr())),
                None,
                None,
                false,
                *flags,
                None,
                folder.p(),
                &how,
                &mut made,
            )
        };
        match r {
            Ok(()) => {
                let _ = unsafe { CloseHandle(made.hThread) };
                return Ok(Started(made.hProcess));
            }
            Err(e) => last = Some(e),
        }
    }
    let why = last.map(|e| e.message()).unwrap_or_default();
    Err(format!(
        "could not start Foxlite ({}): {why}",
        exe.display()
    ))
}

// ---- the command ---------------------------------------------------------------------

const FOR_CMD: (&str, &str) = ("foxlite.cmd", "@\"%~dp0..\\foxlite.exe\" %*\r\n");
const FOR_BASH: (&str, &str) = (
    "foxlite",
    "#!/bin/sh\nexec \"$(dirname \"$0\")/../foxlite.exe\" \"$@\"\n",
);

fn bin(exe: &Path) -> Option<PathBuf> {
    // (The scripts call it by this name.)
    let ok = exe.file_name()?.eq_ignore_ascii_case("foxlite.exe");
    ok.then(|| exe.parent().map(|d| d.join("bin"))).flatten()
}

/// Where the command for the Foxlite at `exe` is, if the owner has it.
pub fn installed(exe: &Path) -> Option<PathBuf> {
    let dir = bin(exe)?;
    let script = dir.join(FOR_CMD.0);
    (script.is_file() && UserPath::read()?.has(&dir)).then_some(script)
}

/// Make the command, and put it on the owner's Path.
pub fn install(exe: &Path) -> Result<PathBuf, String> {
    let dir = bin(exe).ok_or("Foxlite's program isn't called foxlite.exe")?;
    let failed = |e: std::io::Error| format!("can't write to {}: {e}", dir.display());
    std::fs::create_dir_all(&dir).map_err(failed)?;
    for (name, text) in [FOR_CMD, FOR_BASH] {
        std::fs::write(dir.join(name), text).map_err(failed)?;
    }
    let mut path = UserPath::read().ok_or("the Path setting can't be read")?;
    if path.add(&dir) {
        path.write()?;
    }
    Ok(dir.join(FOR_CMD.0))
}

/// Undo [`install`] (Foxlite is about to go).
pub fn remove(exe: &Path) {
    let Some(dir) = bin(exe) else {
        return;
    };
    if let Some(mut path) = UserPath::read() {
        if path.remove(&dir) {
            let _ = path.write();
        }
    }
    for (name, _) in [FOR_CMD, FOR_BASH] {
        let _ = std::fs::remove_file(dir.join(name));
    }
    // (Only if it is empty.)
    let _ = std::fs::remove_dir(&dir);
}

/// The owner's own part of the Path, as it is in the registry.
#[derive(Clone, Debug, PartialEq)]
struct UserPath {
    text: String,
    kind: REG_VALUE_TYPE,
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

fn environment(write: bool) -> Option<Key> {
    let access = if write {
        KEY_QUERY_VALUE | KEY_SET_VALUE
    } else {
        KEY_QUERY_VALUE
    };
    let mut k = HKEY::default();
    let r = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, w!("Environment"), None, access, &mut k) };
    r.is_ok().then_some(Key(k))
}

const PATH: PCWSTR = w!("Path");
const MISSING: WIN32_ERROR = WIN32_ERROR(2);

impl UserPath {
    /// `None` when it can't be read — which is not the same as empty.
    fn read() -> Option<UserPath> {
        let key = environment(false)?;
        let mut kind = REG_VALUE_TYPE::default();
        let mut len = 0u32;
        let ask = |kind: &mut REG_VALUE_TYPE, to: Option<*mut u8>, len: &mut u32| unsafe {
            RegQueryValueExW(key.0, PATH, None, Some(kind), to, Some(len))
        };
        let r = ask(&mut kind, None, &mut len);
        if r == MISSING {
            return Some(UserPath {
                text: String::new(),
                kind: REG_EXPAND_SZ,
            });
        }
        if r.is_err() || (kind != REG_SZ && kind != REG_EXPAND_SZ) {
            return None;
        }
        let mut buf = vec![0u16; (len as usize).div_ceil(2) + 1];
        let mut len = (buf.len() * 2) as u32;
        ask(&mut kind, Some(buf.as_mut_ptr().cast()), &mut len)
            .ok()
            .ok()?;
        buf.truncate(len as usize / 2);
        while buf.last() == Some(&0) {
            buf.pop();
        }
        // (Exactly what is there, or not at all: it is written back.)
        let text = String::from_utf16(&buf).ok()?;
        Some(UserPath { text, kind })
    }

    fn write(&self) -> Result<(), String> {
        let key = environment(true).ok_or("the Path setting can't be changed")?;
        let r = if self.text.is_empty() {
            unsafe { RegDeleteValueW(key.0, PATH) }
        } else {
            let data: Vec<u8> = self
                .text
                .encode_utf16()
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect();
            unsafe { RegSetValueExW(key.0, PATH, None, self.kind, Some(&data)) }
        };
        if r.is_err() && r != MISSING {
            return Err("the Path setting can't be changed".into());
        }
        // New terminals should see it.
        unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                WPARAM(0),
                LPARAM(w!("Environment").0 as isize),
                SMTO_ABORTIFHUNG,
                2000,
                None,
            )
        };
        Ok(())
    }

    fn is(entry: &str, dir: &Path) -> bool {
        let bare = |s: &str| {
            s.trim()
                .trim_matches('"')
                .trim_end_matches(['\\', '/'])
                .to_lowercase()
        };
        !entry.trim().is_empty() && bare(&expanded(entry)) == bare(&dir.to_string_lossy())
    }

    fn has(&self, dir: &Path) -> bool {
        self.text.split(';').any(|e| Self::is(e, dir))
    }

    /// At the end, everything else as it was. `false`: it is there already.
    fn add(&mut self, dir: &Path) -> bool {
        if self.has(dir) {
            return false;
        }
        if !self.text.is_empty() && !self.text.ends_with(';') {
            self.text.push(';');
        }
        self.text.push_str(&dir.to_string_lossy());
        true
    }

    fn remove(&mut self, dir: &Path) -> bool {
        if !self.has(dir) {
            return false;
        }
        let left: Vec<&str> = self.text.split(';').filter(|e| !Self::is(e, dir)).collect();
        self.text = left.join(";");
        true
    }
}

/// `%USERPROFILE%\bin` → `C:\Users\a\bin`.
fn expanded(s: &str) -> String {
    let from = Wide::new(s);
    unsafe {
        let len = ExpandEnvironmentStringsW(from.p(), None);
        let mut buf = vec![0u16; len as usize];
        let n = ExpandEnvironmentStringsW(from.p(), Some(&mut buf));
        if n == 0 || n > len {
            return s.to_string();
        }
        String::from_utf16_lossy(&buf[..n as usize - 1])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(s: &str) -> UserPath {
        UserPath {
            text: s.into(),
            kind: REG_EXPAND_SZ,
        }
    }

    #[test]
    fn the_rest_of_the_path_stays_as_it_was() {
        let dir = Path::new(r"C:\Users\a\AppData\Local\Foxlite\bin");
        for before in [
            "",
            r"%USERPROFILE%\.local\bin",
            r"C:\one;;%NOPE%\two;",
            r#""C:\with space";C:\x"#,
        ] {
            let mut p = path(before);
            assert!(!p.has(dir) && !p.remove(dir), "{before}");
            assert!(p.add(dir) && p.has(dir), "{before}");
            assert!(p.text.starts_with(before) && !p.add(dir), "{before}");
            assert!(p.remove(dir) && !p.has(dir), "{before}");
            assert_eq!(
                p.text.trim_end_matches(';'),
                before.trim_end_matches(';'),
                "{before}"
            );
        }
        // However it is written.
        assert!(path(r"c:\users\A\appdata\local\foxlite\BIN\;C:\x").has(dir));
        let home = std::env::var("USERPROFILE").unwrap();
        assert!(path(r"%USERPROFILE%\bin").has(&Path::new(&home).join("bin")));
    }

    #[test]
    fn the_owners_path_can_be_read() {
        // (Only read: the tests change nothing of the account's.)
        assert!(UserPath::read().is_some());
        assert_eq!(installed(Path::new(r"C:\nothing\foxlite.exe")), None);
        assert_eq!(bin(Path::new(r"C:\x\other.exe")), None);
    }

    #[test]
    fn folders_are_the_apps() {
        let (settings, local) = folders();
        assert!(settings.is_absolute() && local.is_absolute());
        assert_ne!(settings, local);
    }
}
