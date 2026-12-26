//! Sites installed as apps (`webapp/`), the Windows way.
//!
//! On a Mac an app is a bundle with a copy of Foxlite inside, since macOS
//! takes a program's icon, name and web data from its bundle. Windows goes
//! by the *app id* a process and a shortcut carry, so here an app is
//!
//! ```text
//! %LOCALAPPDATA%\Foxlite Apps\com.google.mail\
//!   webapp.json            what it is (`webapp::bundle::Config`)
//!   icon.ico, icon.png     its icon; the picture for Settings
//!   data\                  its settings, cookies, logins and site data
//! Start menu\Foxlite Apps\Gmail.lnk
//!                          foxlite.exe --app=org.foxlite.webapp.com.google.mail
//! ```
//!
//! There is no copy of Foxlite to keep up to date, and everything the app
//! ever writes is in its one folder.

use std::cell::Cell;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use windows::core::Interface;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ,
};
use windows::Win32::System::Threading::{
    OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{IShellLinkW, SetCurrentProcessExplicitAppUserModelID, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::dialogs::{self, Com};
use super::{incoming, Wide};
use crate::webapp::bundle::{self, BundleSpec, Config, Source, CONFIG_FILE, ID_PREFIX, PNG_FILE};
use crate::webapp::{home, install_root};

const APP: &str = "--app=";
const REMOVE: &str = "--remove-app=";
const AFTER: &str = "--after=";
const ICON: &str = "icon.ico";
/// The folder of the apps, and of their shortcuts in the Start menu
/// (`installer.nsh` knows it, too).
const FOLDER: &str = "Foxlite Apps";

// ---- where things are --------------------------------------------------------------

fn from_env(name: &str, under_home: &str) -> PathBuf {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(under_home))
}

pub fn root() -> PathBuf {
    from_env("LOCALAPPDATA", "AppData\\Local").join(FOLDER)
}

/// Where the Start menu has the apps.
fn shortcuts() -> PathBuf {
    // (Tests have apps of their own, which are nothing to the Start menu.)
    #[cfg(debug_assertions)]
    if install_root() != root() {
        return install_root().join("Start Menu");
    }
    from_env("APPDATA", "AppData\\Roaming")
        .join("Microsoft\\Windows\\Start Menu\\Programs")
        .join(FOLDER)
}

/// Names Windows keeps for devices, with any ending.
fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let stem = stem.to_ascii_lowercase();
    let port = |p: &str| {
        let n = stem.strip_prefix(p);
        n.is_some_and(|n| n.len() == 1 && n.chars().all(|c| c.is_ascii_digit()))
    };
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul") || port("com") || port("lpt")
}

/// The app's folder in the apps folder. (Short: the engine makes long paths
/// in it, and 260 letters are all there is.)
pub fn folder_name(id: &str) -> String {
    let short = id.strip_prefix(ID_PREFIX).unwrap_or(id);
    if is_device(short) { id } else { short }.to_string()
}

pub fn data_dir(id: &str) -> PathBuf {
    install_root().join(folder_name(id)).join("data")
}

/// May apps be started with the Foxlite at `exe`? Not if it is gone after
/// the next cleaning up, or with the drive.
pub fn source_location_ok(exe: &Path) -> Result<(), &'static str> {
    use std::path::{Component, Prefix};
    let mut parts = exe.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err("Foxlite's location is unclear");
    };
    if !exe.is_absolute() || parts.any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
        return Err("Foxlite's location is unclear");
    }
    let drive = match prefix.kind() {
        Prefix::Disk(d) | Prefix::VerbatimDisk(d) => format!("{}:\\", d as char),
        _ => return Err("Foxlite is running from another computer"),
    };
    // DRIVE_REMOVABLE, _REMOTE, _CDROM
    if matches!(unsafe { GetDriveTypeW(Wide::new(&drive).p()) }, 2 | 4 | 5) {
        return Err("Foxlite is running from a drive that can be taken away");
    }
    let lower = |p: &Path| p.to_string_lossy().to_lowercase();
    if Path::new(&lower(exe)).starts_with(lower(&std::env::temp_dir())) {
        return Err("Foxlite is running from a temporary folder");
    }
    Ok(())
}

// ---- the icon file --------------------------------------------------------------------

/// Pixel sizes of an app's icon; 128 is the picture for Settings.
pub const ICON_SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];

/// An `.ico` file of PNGs (`(pixel size, png bytes)`).
pub fn ico(pngs: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut out = vec![0, 0, 1, 0];
    out.extend((pngs.len() as u16).to_le_bytes());
    let mut at = 6 + 16 * pngs.len() as u32;
    for (size, png) in pngs {
        // (256 is written as 0.)
        let side = *size as u8;
        out.extend([side, side, 0, 0, 1, 0, 32, 0]);
        out.extend((png.len() as u32).to_le_bytes());
        out.extend(at.to_le_bytes());
        at += png.len() as u32;
    }
    for (_, png) in pngs {
        out.extend(png);
    }
    out
}

// ---- making one -----------------------------------------------------------------------

fn at(path: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |e| format!("{}: {e}", path.display())
}

/// Make the app's folder in `root` (`webapp::bundle::build`): complete or
/// not at all.
pub fn build(root: &Path, folder: &str, spec: &BundleSpec) -> Result<PathBuf, String> {
    let cfg = &spec.config;
    if !bundle::is_webapp_id(&cfg.id) || folder != folder_name(&cfg.id) {
        return Err("bad app identifier".into());
    }
    fs::create_dir_all(root).map_err(at(root))?;
    let target = root.join(folder);
    if target.exists() {
        return Err(format!("{} already exists", target.display()));
    }
    let tmp = root.join(format!(".{folder}.partial-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let made = (|| {
        fs::create_dir_all(&tmp).map_err(at(&tmp))?;
        for (name, bytes) in [(ICON, &spec.icon), (PNG_FILE, &spec.png)] {
            fs::write(tmp.join(name), bytes).map_err(at(&target.join(name)))?;
        }
        bundle::write_config(&tmp, cfg)?;
        fs::rename(&tmp, &target).map_err(at(&target))?;
        write_shortcut(&target, cfg)
    })();
    if let Err(e) = made {
        let _ = fs::remove_dir_all(&tmp);
        let _ = fs::remove_dir_all(&target);
        return Err(e);
    }
    Ok(target)
}

/// Have the app started with the Foxlite `source` from now on.
pub fn refresh(folder: &Path, cfg: &Config, source: Source) -> Result<(), String> {
    let mut cfg = cfg.clone();
    cfg.source = source;
    bundle::write_config(folder, &cfg)?;
    write_shortcut(folder, &cfg)
}

/// See to it that the app is in the Start menu.
pub fn register(folder: &Path) {
    let Some(cfg) = bundle::read_config(folder) else {
        return;
    };
    if shortcut_of(&cfg.id).is_none() {
        if let Err(e) = write_shortcut(folder, &cfg) {
            crate::dbg_log!("web app: no shortcut for {}: {e}", cfg.id);
        }
    }
}

// ---- the shortcut -----------------------------------------------------------------------

/// Windows' name for the app: what its windows, its shortcut and its place
/// on the taskbar have in common. (128 letters at most.)
fn model_id(id: &str) -> String {
    use std::hash::{Hash, Hasher};
    if id.len() <= 128 {
        return id.to_string();
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut h);
    format!("{}.{:016x}", &id[..100], h.finish())
}

/// An app's name as a file name.
fn file_name(name: &str) -> String {
    let plain: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let plain = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = plain.chars().take(80).collect();
    let short = short.trim_matches(['.', ' ']);
    if short.is_empty() || is_device(short) {
        format!("Web app {short}").trim_end().to_string()
    } else {
        short.to_string()
    }
}

type Res<T> = windows::core::Result<T>;

/// What a shortcut hands to its program.
fn arguments(shortcut: &Path) -> Res<String> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let file: IPersistFile = link.cast()?;
        file.Load(Wide::path(shortcut).p(), STGM_READ)?;
        let mut buf = [0u16; 1024];
        link.GetArguments(&mut buf)?;
        let end = buf.iter().position(|c| *c == 0).unwrap_or(0);
        Ok(String::from_utf16_lossy(&buf[..end]))
    }
}

/// The app's shortcut in the Start menu, whatever its owner calls it now.
pub fn shortcut_of(id: &str) -> Option<PathBuf> {
    let _com = Com::new();
    let wanted = format!("{APP}{id}");
    let mut links = fs::read_dir(shortcuts()).ok()?.flatten().map(|e| e.path());
    links.find(|p| {
        p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk"))
            && arguments(p).is_ok_and(|a| a.trim() == wanted)
    })
}

fn write_shortcut(folder: &Path, cfg: &Config) -> Result<(), String> {
    let _com = Com::new();
    let dir = shortcuts();
    fs::create_dir_all(&dir).map_err(at(&dir))?;
    let to = shortcut_of(&cfg.id).unwrap_or_else(|| {
        let name = file_name(&cfg.name);
        std::iter::once(format!("{name}.lnk"))
            .chain((2..).map(|n| format!("{name} {n}.lnk")))
            .map(|n| dir.join(n))
            .find(|p| !p.exists())
            .unwrap_or_default()
    });
    let exe = PathBuf::from(&cfg.source.exe);
    let made: Res<()> = (|| unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(Wide::path(&exe).p())?;
        link.SetArguments(Wide::new(&format!("{APP}{}", cfg.id)).p())?;
        link.SetWorkingDirectory(Wide::path(exe.parent().unwrap_or(folder)).p())?;
        link.SetIconLocation(Wide::path(&folder.join(ICON)).p(), 0)?;
        link.SetDescription(Wide::new(&format!("{} in Foxlite", cfg.host())).p())?;
        let store: IPropertyStore = link.cast()?;
        let id = PROPVARIANT::from(model_id(&cfg.id).as_str());
        store.SetValue(&PKEY_AppUserModel_ID, &id)?;
        store.Commit()?;
        let file: IPersistFile = link.cast()?;
        file.Save(Wide::path(&to).p(), true)
    })();
    made.map_err(|e| format!("the Start menu: {}", e.message()))
}

fn remove_shortcut(id: &str) -> Result<(), String> {
    if let Some(link) = shortcut_of(id) {
        fs::remove_file(&link).map_err(at(&link))?;
    }
    // (With the last one: a folder that isn't empty stays.)
    let _ = fs::remove_dir(shortcuts());
    Ok(())
}

// ---- running one ------------------------------------------------------------------------

/// `what` with its value on the command line.
fn argument(what: &str) -> Option<String> {
    std::env::args()
        .skip(1)
        .find_map(|a| a.strip_prefix(what).map(str::to_string))
}

/// The app this process was started for. Never comes back if that one is
/// gone.
pub fn started_as() -> Option<(Config, PathBuf)> {
    let id = argument(APP)?;
    if bundle::is_webapp_id(&id) {
        let folder = install_root().join(folder_name(&id));
        if let Some(cfg) = bundle::read_config(&folder).filter(|c| c.id == id) {
            return Some((cfg, folder));
        }
    }
    let text = "This app isn't installed any more. Its site is still there: open it in Foxlite.";
    let text = Wide::new(text);
    let title = windows::core::w!("Foxlite");
    unsafe { MessageBoxW(None, text.p(), title, MB_OK | MB_ICONINFORMATION) };
    std::process::exit(1);
}

/// First thing in the app's process: from here on Windows shows it as an
/// app of its own.
pub fn become_app(id: &str) {
    let id = Wide::new(&model_id(id));
    if let Err(e) = unsafe { SetCurrentProcessExplicitAppUserModelID(id.p()) } {
        crate::dbg_log!("web app: no app id: {e}");
    }
}

/// Give a window the app's icon.
pub fn dress(window: HWND) {
    let Some(folder) = crate::webapp::mode().and_then(|m| m.bundle.as_ref()) else {
        return;
    };
    let file = Wide::path(&folder.join(ICON));
    let scale = super::scale_of(window);
    for (which, side) in [(ICON_SMALL, 16.0), (ICON_BIG, 32.0)] {
        let px = (side * scale) as i32;
        // (It is the window's until the process ends.)
        let icon = unsafe { LoadImageW(None, file.p(), IMAGE_ICON, px, px, LR_LOADFROMFILE) };
        if let Ok(icon) = icon {
            let (which, icon) = (WPARAM(which as usize), LPARAM(icon.0 as isize));
            unsafe { SendMessageW(window, WM_SETICON, Some(which), Some(icon)) };
        }
    }
}

/// Start `exe` with `args`, on its own from then on.
fn start(exe: &Path, args: &[&str]) -> std::io::Result<()> {
    const DETACHED_PROCESS: u32 = 8;
    let mut c = Command::new(exe);
    c.args(args).creation_flags(DETACHED_PROCESS);
    // Not in the folder of whoever started us: it would be in use.
    if let Some(dir) = exe.parent() {
        c.current_dir(dir);
    }
    c.env_remove("FOXLITE_WEBAPP_CONFIG");
    c.spawn().map(|_| ())
}

/// Start the app, on `url` if there is one.
pub fn launch(id: &str, url: Option<&str>) {
    let app = format!("{APP}{id}");
    let mut args = vec![app.as_str()];
    if let Some(url) = url {
        args.extend([incoming::OPEN, url]);
    }
    let started = std::env::current_exe().and_then(|exe| start(&exe, &args));
    if let Err(e) = started {
        crate::dbg_log!("web app: {id} didn't start: {e}");
    }
}

/// A link that isn't the app's, for the browser.
pub fn open_in_browser(url: &str) {
    let started = std::env::current_exe().and_then(|exe| start(&exe, &[incoming::OPEN, url]));
    if started.is_err() {
        super::links::open(url);
    }
}

/// The window by which the running app is found.
fn window_of(id: &str) -> Option<(HWND, u32)> {
    let window = incoming::window_for(&data_dir(id))?;
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    (pid != 0).then_some((window, pid))
}

pub fn running(id: &str) -> Vec<i32> {
    window_of(id).map(|(_, p)| p as i32).into_iter().collect()
}

pub fn terminate(id: &str, force: bool) {
    let Some((window, pid)) = window_of(id) else {
        return;
    };
    unsafe {
        if !force {
            let _ = PostMessageW(Some(window), incoming::QUIT, WPARAM(0), LPARAM(0));
        } else if let Ok(p) = OpenProcess(PROCESS_TERMINATE, false, pid) {
            let _ = TerminateProcess(p, 1);
            let _ = CloseHandle(p);
        }
    }
}

// ---- removing one -------------------------------------------------------------------------

/// Is `folder` the app `id`'s?
pub fn is_removable(folder: &Path, id: &str) -> bool {
    folder.file_name().is_some_and(|n| *n == *folder_name(id))
        && bundle::read_config(folder).is_some_and(|c| c.id == id)
}

/// The engine's own processes end a moment after the app, and hold on to
/// its files until then.
const LET_GO: Duration = Duration::from_secs(20);

fn remove_patiently(path: &Path) -> Result<(), String> {
    let since = Instant::now();
    loop {
        match bundle::remove_path(path) {
            Ok(()) => return Ok(()),
            Err(e) if since.elapsed() > LET_GO => return Err(at(path)(e)),
            Err(_) => std::thread::sleep(Duration::from_millis(250)),
        }
    }
}

/// Uninstall the app `id`. What says that there is one goes last: if
/// something can't be removed, it is still in the list to try again.
pub fn remove_all(folder: Option<&Path>, id: &str) -> Result<(), String> {
    if !bundle::is_webapp_id(id) {
        return Err("not a web app".into());
    }
    let Some(folder) = folder.filter(|f| is_removable(f, id)) else {
        return remove_shortcut(id);
    };
    remove_patiently(&folder.join("data"))?;
    remove_shortcut(id)?;
    for name in [ICON, PNG_FILE, CONFIG_FILE] {
        remove_patiently(&folder.join(name))?;
    }
    remove_patiently(folder)
}

/// Another Foxlite removes the app once this process, which is the app, has
/// ended (`helper`).
pub fn remove_after_us(id: &str) {
    let (id, me) = (
        format!("{REMOVE}{id}"),
        format!("{AFTER}{}", std::process::id()),
    );
    let started = std::env::current_exe().and_then(|exe| start(&exe, &[&id, &me]));
    crate::dbg_log!("web app: removal helper: {started:?}");
}

/// Is this process here to remove an app? Then it does that, and this is its
/// exit code.
pub fn helper() -> Option<i32> {
    let id = argument(REMOVE)?;
    let after: Option<u32> = argument(AFTER).and_then(|p| p.parse().ok());
    if let Some(pid) = after {
        unsafe {
            // (Not there: it has ended already.)
            if let Ok(p) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                WaitForSingleObject(p, 30_000);
                let _ = CloseHandle(p);
            }
        }
    }
    let folder = install_root().join(folder_name(&id));
    let Err(e) = remove_all(Some(&folder), &id) else {
        return Some(0);
    };
    let text = format!(
        "The app could not be removed completely. Try again in Foxlite: \
         Settings, Web apps.\n\n{e}"
    );
    let (text, title) = (Wide::new(&text), windows::core::w!("Foxlite"));
    unsafe { MessageBoxW(None, text.p(), title, MB_OK | MB_ICONWARNING) };
    Some(1)
}

// ---- what `webapp/` asks of the system ------------------------------------------------------

pub fn fetch(url: &str, cap: usize, timeout: f64) -> Result<Vec<u8>, String> {
    super::http::get_small(url, cap, Duration::from_secs_f64(timeout))
}

/// (The program says so itself: `CARGO_PKG_VERSION`.)
pub fn version_of_exe(_exe: &Path) -> Option<String> {
    None
}

/// Tells an installed Foxlite from one that is being worked on.
pub fn own_bundle_id() -> Option<String> {
    (!cfg!(debug_assertions)).then(|| "org.foxlite.app".into())
}

thread_local! {
    /// Numbers for questions that are about no view.
    static ASKED: Cell<u32> = const { Cell::new(0) };
}

fn owner(window: &tauri::Window) -> HWND {
    window.hwnd().unwrap_or_default()
}

pub fn install_sheet(
    window: &tauri::Window,
    icon: Option<&[u8]>,
    name: &str,
    message: &str,
    text: &str,
    done: Box<dyn FnOnce(Option<String>)>,
) {
    let ask = dialogs::Naming {
        title: message.into(),
        text: text.into(),
        name: name.into(),
        icon: icon.unwrap_or_default().to_vec(),
        yes: "Install".into(),
    };
    dialogs::name_it(owner(window), ask, done);
}

pub fn info_sheet(window: &tauri::Window, message: &str, text: &str) {
    dialogs::tell(owner(window), message, text);
}

pub fn confirm_sheet(
    window: &tauri::Window,
    _icon: Option<&[u8]>,
    message: &str,
    text: &str,
    ok: &str,
    done: Box<dyn FnOnce(bool)>,
) {
    let n = ASKED.with(|a| {
        a.set(a.get() + 1);
        a.get()
    });
    dialogs::ask(
        owner(window),
        dialogs::Question {
            label: format!("web app {n}"),
            title: message.into(),
            text: text.into(),
            yes: ok.into(),
            no: "Cancel".into(),
            tick: None,
        },
        move |said| done(said.yes),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_and_shortcuts_have_names_windows_takes() {
        assert_eq!(
            folder_name("org.foxlite.webapp.com.google.mail"),
            "com.google.mail"
        );
        assert_eq!(folder_name("org.foxlite.webapp.nul"), {
            "org.foxlite.webapp.nul"
        });
        assert_eq!(folder_name("org.foxlite.webapp.com1.x"), {
            "org.foxlite.webapp.com1.x"
        });
        assert_eq!(file_name("Gmail"), "Gmail");
        assert_eq!(file_name("Mail: A/B?"), "Mail A B");
        assert_eq!(file_name("日本"), "日本");
        assert_eq!(file_name("..\\..\\x"), "x");
        assert_eq!(file_name("Con"), "Web app Con");
        assert_eq!(file_name(" . "), "Web app");
        assert_eq!(file_name(&"x".repeat(300)).len(), 80);
    }

    #[test]
    fn an_app_id_fits() {
        let long = format!("{ID_PREFIX}{}", "a".repeat(170));
        assert!(model_id(&long).len() <= 128);
        assert_ne!(model_id(&long), model_id(&format!("{long}b")));
        assert_eq!(model_id("org.foxlite.webapp.x"), "org.foxlite.webapp.x");
    }

    #[test]
    fn apps_need_a_foxlite_that_stays() {
        let ok = |p: &str| source_location_ok(Path::new(p)).is_ok();
        assert!(ok("C:\\Users\\x\\AppData\\Local\\Foxlite\\foxlite.exe"));
        assert!(!ok("foxlite.exe"));
        assert!(!ok("\\Foxlite\\foxlite.exe"));
        assert!(!ok("C:\\Foxlite\\..\\Windows\\foxlite.exe"));
        assert!(!ok("\\\\server\\share\\foxlite.exe"));
        let temp = std::env::temp_dir().join("Foxlite.zip\\foxlite.exe");
        assert!(source_location_ok(&temp).is_err());
        let shouted = temp.to_string_lossy().to_uppercase();
        assert!(!ok(&shouted));
    }

    #[test]
    fn an_icon_file_is_a_list_of_pictures() {
        let f = ico(&[(16, vec![1; 5]), (256, vec![2; 7])]);
        assert_eq!(&f[..6], [0, 0, 1, 0, 2, 0]);
        assert_eq!((f[6], f[22]), (16, 0));
        let long = |at: usize| u32::from_le_bytes(f[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!((long(14), long(18)), (5, 38));
        assert_eq!((long(30), long(34)), (7, 43));
        assert_eq!(f[43..], [2; 7]);
        assert_eq!(f.len(), 50);
    }

    #[test]
    fn only_the_apps_own_folder_is_removed() {
        let dir = std::env::temp_dir().join(format!("foxlite-apps-test-{}", std::process::id()));
        let id = "org.foxlite.webapp.com.example";
        let cfg = |id: &str| Config {
            id: id.into(),
            ..Default::default()
        };
        let own = dir.join("com.example");
        fs::create_dir_all(&own).unwrap();
        assert!(!is_removable(&own, id), "nothing says it is an app");
        bundle::write_config(&own, &cfg("org.foxlite.webapp.com.other")).unwrap();
        assert!(!is_removable(&own, id), "another's");
        bundle::write_config(&own, &cfg(id)).unwrap();
        assert!(is_removable(&own, id));
        let elsewhere = dir.join("Documents");
        fs::create_dir_all(&elsewhere).unwrap();
        bundle::write_config(&elsewhere, &cfg(id)).unwrap();
        assert!(!is_removable(&elsewhere, id), "not where an app is");
        let _ = fs::remove_dir_all(dir);
    }
}
