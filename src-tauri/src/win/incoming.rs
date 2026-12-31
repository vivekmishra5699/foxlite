//! Foxlite as the system's browser on Windows: links other programs open
//! with it, one running copy per profile folder, and the default-browser
//! registration.
//!
//! Windows starts a program for every link. The copy that is already running
//! gets it by `WM_COPYDATA`, and the new one ends. Which copy is first is
//! settled by a named mutex; it is let go of by the end of the process, so
//! one that is still closing is waited for and never shares its files with
//! the next.
//!
//! The registration is under the owner's own keys (HKCU), all of them named
//! after Foxlite. The installer writes the same ones (`installer.nsh`).
//! Which browser is the default only Windows' own settings can change.

use std::cell::Cell;
use std::time::{Duration, Instant};

use tauri::AppHandle;
use url::Url;
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WAIT_ABANDONED, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
use windows::Win32::UI::Shell::{
    AssocQueryStringW, SHChangeNotify, ShellExecuteW, ASSOCF, ASSOCSTR, ASSOCSTR_COMMAND,
    ASSOCSTR_FRIENDLYAPPNAME, ASSOCSTR_PROGID, SHCNE_ASSOCCHANGED, SHCNF_IDLIST,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::Wide;
use crate::incoming::DefaultBrowserStatus;

// ---- links from the command line ---------------------------------------------------

/// Before a link another program hands over. Only the one argument after it
/// counts: a quote in the link can't add another.
pub const OPEN: &str = "--open";

/// What the command line asks to open: web addresses and files.
fn links(args: &[String], dir: &std::path::Path) -> Vec<Url> {
    let link = |a: &String| -> Option<Url> {
        // `C:\page.html` would do as an address with the scheme "c".
        let path = dir.join(a);
        if path.is_file() {
            return Url::from_file_path(path).ok();
        }
        Url::parse(a).ok().filter(crate::incoming::acceptable)
    };
    if let Some(at) = args.iter().position(|a| a == OPEN) {
        return args.get(at + 1).and_then(link).into_iter().collect();
    }
    args.iter()
        .filter(|a| !a.starts_with('-'))
        .filter_map(link)
        .collect()
}

fn asked_for() -> Vec<Url> {
    // (The one before this has opened them, and its tabs come back.)
    if super::started_over() {
        return Vec::new();
    }
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    links(&args, &std::env::current_dir().unwrap_or_default())
}

// ---- one copy ----------------------------------------------------------------------

/// "Foxlite"'s mark on the messages between two copies.
const LINKS: usize = 0x466f_784c;
/// How long another copy may take to close, or to be up.
const WAIT: Duration = Duration::from_secs(20);

/// A name for the data folder `dir`: copies with other data don't meet.
fn name_for(dir: &std::path::Path) -> String {
    use std::hash::{Hash, Hasher};
    let dir = dir.to_string_lossy().to_lowercase();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    dir.hash(&mut h);
    format!("Foxlite-{:016x}", h.finish())
}

/// First thing in setup: are we the first copy with this data? If not, the
/// other one has been told what to open, and this one should end.
pub fn first_copy(app: &AppHandle) -> bool {
    let Some(dir) = crate::store::data_dir(app) else {
        return true;
    };
    let name = name_for(&dir);
    let Ok(mutex) =
        (unsafe { CreateMutexW(None, false, Wide::new(&format!("Local\\{name}")).p()) })
    else {
        return true;
    };
    let started = Instant::now();
    loop {
        // (Held until the process ends; the handle is never closed.)
        let got = unsafe { WaitForSingleObject(mutex, 40) };
        if got == WAIT_OBJECT_0 || got == WAIT_ABANDONED {
            listen(&name);
            // Links the command line brought: `startup_done` opens them.
            crate::incoming::opened(app, asked_for());
            return true;
        }
        if hand_over(&name, &asked_for()) {
            return false;
        }
        if started.elapsed() > WAIT {
            let text = Wide::new("Foxlite is still busy closing. Please try again in a moment.");
            unsafe { MessageBoxW(None, text.p(), w!("Foxlite"), MB_OK | MB_ICONINFORMATION) };
            return false;
        }
    }
}

/// Posted to a copy that should quit (`apps::terminate`).
pub const QUIT: u32 = WM_APP + 1;

fn window_of(name: &str) -> Option<HWND> {
    let class = Wide::new(name);
    unsafe { FindWindowExW(Some(HWND_MESSAGE), None, class.p(), PCWSTR::null()) }.ok()
}

/// The window that hears messages for the running copy with the data folder
/// `dir`, if there is one.
pub fn window_for(dir: &std::path::Path) -> Option<HWND> {
    window_of(&name_for(dir))
}

/// Tell the running copy.
fn hand_over(name: &str, urls: &[Url]) -> bool {
    let Some(window) = window_of(name) else {
        return false;
    };
    let text = urls.iter().map(Url::as_str).collect::<Vec<_>>().join("\n");
    let data = COPYDATASTRUCT {
        dwData: LINKS,
        cbData: text.len() as u32,
        lpData: text.as_ptr() as *mut _,
    };
    let mut taken = 0usize;
    unsafe {
        // It comes to the front, which only the program in front may allow.
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, Some(&mut pid));
        let _ = AllowSetForegroundWindow(pid);
        SendMessageTimeoutW(
            window,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&data as *const _ as isize),
            SMTO_ABORTIFHUNG,
            5000,
            Some(&mut taken),
        );
    }
    taken == 1
}

/// Self-tests: a link as from another copy.
#[cfg(debug_assertions)]
pub fn simulate(url: &str) {
    let dir = super::app().and_then(crate::store::data_dir);
    if let (Some(dir), Ok(url)) = (dir, url.parse()) {
        let taken = hand_over(&name_for(&dir), &[url]);
        crate::dbg_log!("selftest: sent a link (taken: {taken})");
    }
}

/// The window the next copy finds.
fn listen(name: &str) {
    let class = Wide::new(name);
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let made = WNDCLASSW {
            lpfnWndProc: Some(on_message),
            hInstance: instance.into(),
            lpszClassName: class.p(),
            ..Default::default()
        };
        RegisterClassW(&made);
        let _ = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class.p(),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance.into()),
            None,
        );
    }
}

unsafe extern "system" fn on_message(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_COPYDATA {
        // (Windows has copied it into this process; it goes with the call.)
        let data = lparam.0 as *const COPYDATASTRUCT;
        if data.is_null() || (*data).dwData != LINKS || (*data).cbData > 1 << 20 {
            return LRESULT(0);
        }
        let bytes = if (*data).cbData == 0 || (*data).lpData.is_null() {
            &[][..]
        } else {
            std::slice::from_raw_parts((*data).lpData as *const u8, (*data).cbData as usize)
        };
        let urls: Vec<Url> = String::from_utf8_lossy(bytes)
            .lines()
            .filter_map(|l| Url::parse(l).ok())
            .collect();
        if let Some(app) = super::app() {
            if urls.is_empty() {
                // Started again without a link: another window, as with
                // other browsers here.
                super::later(move || {
                    let made = crate::windows::create_window(app, None);
                    let win = made.unwrap_or_else(|| crate::tabs::focused_win(app));
                    crate::incoming::bring_forward(app, &win);
                });
            } else {
                crate::incoming::opened(app, urls);
            }
        }
        return LRESULT(1);
    }
    if message == QUIT {
        // Only an installed site is ever ended by another copy.
        if let Some(app) = super::app().filter(|_| crate::webapp::active()) {
            super::later(move || app.exit(0));
        }
        return LRESULT(0);
    }
    DefWindowProcW(window, message, wparam, lparam)
}

// ---- which program opens a scheme ---------------------------------------------------

/// `ASSOCF_IS_PROTOCOL`: a scheme, not a file type.
const PROTOCOL: ASSOCF = ASSOCF(0x1000);

fn assoc(what: ASSOCSTR, scheme: &str) -> Option<String> {
    let scheme = Wide::new(scheme);
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let got = unsafe {
        AssocQueryStringW(
            PROTOCOL,
            what,
            scheme.p(),
            PCWSTR::null(),
            Some(PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
    };
    // (`S_FALSE` is "it didn't fit".)
    if got.0 != 0 {
        return None;
    }
    let end = buf.iter().position(|c| *c == 0).unwrap_or(0);
    let s = String::from_utf16_lossy(&buf[..end]);
    (!s.is_empty()).then_some(s)
}

/// The program Windows opens `scheme` with: (what tells it from another, its
/// name).
pub fn app_for(scheme: &str) -> Option<(String, String)> {
    // One letter is a drive, not a scheme.
    if scheme.len() < 2 {
        return None;
    }
    let id = assoc(ASSOCSTR_COMMAND, scheme).or_else(|| assoc(ASSOCSTR_PROGID, scheme))?;
    let name = assoc(ASSOCSTR_FRIENDLYAPPNAME, scheme).unwrap_or_else(|| "another app".into());
    Some((id, name))
}

/// Foxlite is what Windows opens `scheme` with.
pub fn handles(scheme: &str) -> bool {
    assoc(ASSOCSTR_PROGID, scheme).is_some_and(|p| p.eq_ignore_ascii_case(URL_CLASS))
}

// ---- the default browser -------------------------------------------------------------

const URL_CLASS: &str = "FoxliteURL";
const HTML_CLASS: &str = "FoxliteHTML";
const CLIENT: &str = "Software\\Clients\\StartMenuInternet\\Foxlite";

thread_local! {
    /// The one wait for the owner's choice that counts.
    static CHOOSING: Cell<u32> = const { Cell::new(0) };
}

fn set(key: &str, name: Option<&str>, value: &str) -> bool {
    let key = Wide::new(key);
    let name = name.map(Wide::new);
    let value = Wide::new(value);
    let bytes = (value.units().len() + 1) * 2;
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.p(),
            name.as_ref().map_or(PCWSTR::null(), Wide::p),
            REG_SZ.0,
            Some(value.p().0 as *const _),
            bytes as u32,
        )
    }
    .is_ok()
}

/// Make this copy one of the browsers Windows offers.
fn register() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe = exe.to_string_lossy().into_owned();
    let icon = format!("{exe},0");
    let open = format!("\"{exe}\" {OPEN} \"%1\"");
    let mut ok = true;
    for (class, name) in [
        (URL_CLASS, "Foxlite Address"),
        (HTML_CLASS, "Foxlite Web Page"),
    ] {
        let class = format!("Software\\Classes\\{class}");
        ok &= set(&class, None, name);
        ok &= set(&format!("{class}\\DefaultIcon"), None, &icon);
        ok &= set(&format!("{class}\\shell\\open\\command"), None, &open);
    }
    ok &= set(
        &format!("Software\\Classes\\{URL_CLASS}"),
        Some("URL Protocol"),
        "",
    );
    ok &= set(CLIENT, None, "Foxlite");
    ok &= set(&format!("{CLIENT}\\DefaultIcon"), None, &icon);
    ok &= set(
        &format!("{CLIENT}\\shell\\open\\command"),
        None,
        &format!("\"{exe}\""),
    );
    let can = format!("{CLIENT}\\Capabilities");
    ok &= set(&can, Some("ApplicationName"), "Foxlite");
    ok &= set(&can, Some("ApplicationIcon"), &icon);
    ok &= set(
        &can,
        Some("ApplicationDescription"),
        "A small, fast web browser that blocks ads and trackers.",
    );
    ok &= set(
        &format!("{can}\\StartMenu"),
        Some("StartMenuInternet"),
        "Foxlite",
    );
    for scheme in ["http", "https"] {
        ok &= set(&format!("{can}\\URLAssociations"), Some(scheme), URL_CLASS);
    }
    for kind in [".htm", ".html", ".shtml", ".xht", ".xhtml"] {
        ok &= set(&format!("{can}\\FileAssociations"), Some(kind), HTML_CLASS);
    }
    ok &= set("Software\\RegisteredApplications", Some("Foxlite"), &can);
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    ok
}

pub fn status() -> DefaultBrowserStatus {
    let is_default = handles("http") && handles("https");
    DefaultBrowserStatus {
        is_default,
        bundled: true,
        current: app_for("https").map(|(_, name)| name).unwrap_or_default(),
        hint: if is_default {
            String::new()
        } else {
            "Windows opens its settings for this: choose “Set default” next to Foxlite there."
                .into()
        },
    }
}

/// Open Windows' settings at Foxlite, and say once the owner has chosen it —
/// or not, after a while.
pub fn request_default(scheme: &str, done: Box<dyn FnOnce(bool) + Send>) -> bool {
    // `https` is asked for after `http`: that is one choice on Windows.
    if scheme != "http" || !register() {
        return false;
    }
    let ok = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            w!("ms-settings:defaultapps?registeredAppUser=Foxlite"),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // (Over 32 is "it worked".)
    if ok.0 as usize <= 32 {
        return false;
    }
    let turn = CHOOSING.with(|c| {
        c.set(c.get() + 1);
        c.get()
    });
    wait_for_choice(turn, Instant::now(), done);
    true
}

fn wait_for_choice(turn: u32, since: Instant, done: Box<dyn FnOnce(bool) + Send>) {
    super::after(Duration::from_secs(1), move || {
        if handles("http") && handles("https") {
            done(true);
        } else if CHOOSING.with(Cell::get) != turn || since.elapsed() > Duration::from_secs(180) {
            done(false);
        } else {
            wait_for_choice(turn, since, done);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        let a: Vec<String> = a.iter().map(|s| s.to_string()).collect();
        links(&a, std::path::Path::new("C:\\"))
            .into_iter()
            .map(String::from)
            .collect()
    }

    #[test]
    fn the_command_line_opens_addresses_and_files_only() {
        assert_eq!(args(&["https://a.example/"]), ["https://a.example/"]);
        assert_eq!(
            args(&["--open", "https://a.example/"]),
            ["https://a.example/"]
        );
        // A quote in a link can't smuggle in more.
        assert_eq!(
            args(&["--open", "https://a.example/", "https://b.example/"]),
            ["https://a.example/"]
        );
        assert!(args(&["--open"]).is_empty());
        assert!(args(&["--flag", "javascript:alert(1)", "foxlite://x"]).is_empty());
        let me = std::env::current_exe().unwrap();
        let me = me.to_str().unwrap();
        assert!(args(&[me])[0].starts_with("file:///"));
        assert!(args(&["C:\\no\\such\\file.html"]).is_empty());
    }

    #[test]
    fn copies_are_told_apart_by_their_data() {
        let n = |s: &str| name_for(std::path::Path::new(s));
        assert_eq!(n("C:\\Users\\A"), n("c:\\users\\a"));
        assert_ne!(n("C:\\Users\\A"), n("C:\\Users\\B"));
    }

    #[test]
    fn finds_the_app_for_a_scheme() {
        assert!(app_for("https").is_some());
        assert!(app_for("foxlite-nobody").is_none());
        assert!(app_for("c").is_none());
    }
}
