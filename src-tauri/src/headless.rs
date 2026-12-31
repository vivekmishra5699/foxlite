//! Foxlite without a window. `foxlite headless …` (`cli/headless.rs`) starts a
//! Foxlite of its own for one page, for an agent, or for a shell session, and
//! drives it like any other through its control socket (`agent/`).
//!
//! What is different in it:
//!
//!   - Its folder is new and temporary. The command line only gives it a name,
//!     and a folder that is there already is refused: nobody can point it at
//!     the owner's own data, where it would let programs in without asking.
//!     So it has no cookies, logins, history, bookmarks or settings of the
//!     owner's. (It reads the browser's blocking lists, which are public.)
//!   - Its window is never shown, and there is nothing in it but the pages:
//!     no tab bar, no new-tab page.
//!   - Only `foxlite` itself may connect, and the owner isn't asked: there is
//!     nothing here to ask about.
//!   - It ends by itself, soon after nobody is connected any more, and its
//!     folder goes with it.
//!
//! The owner's Foxlite may run beside it; neither knows of the other.

use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use tauri::AppHandle;

use crate::agent;
use crate::store::Settings;

/// The page's size and pixels per CSS px, unless somebody asks for others:
/// the same on every computer, whatever its screen.
pub const SIZE: (f64, f64) = (1280.0, 800.0);
pub const SCALE: f64 = 1.0;

/// The name of the session all shells of the owner's share.
const SHELL: &str = "shell";
const FOLDER: &str = "foxlite-headless-";
/// In the folder: a file its process holds locked as long as it runs, and why
/// it couldn't start.
const LOCK: &str = "lock";
const WHY: &str = "why";
/// Between a folder and the lock in it: no longer than this.
const SETTING_UP: Duration = Duration::from_secs(10);

/// How long it waits for its first client.
const FIRST: Duration = Duration::from_secs(60);
/// How long a shell session goes on without a command.
pub const SHELL_IDLE: Duration = Duration::from_secs(600);

/// What a headless Foxlite is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum For {
    /// One page (`foxlite headless <url>`).
    Page,
    /// An agent (`foxlite headless mcp`).
    Agent,
    /// Several commands, one after the other (`foxlite headless ctl`).
    Shell,
}

impl For {
    const ALL: [(For, &'static str); 3] = [
        (For::Page, "page"),
        (For::Agent, "agent"),
        (For::Shell, SHELL),
    ];

    fn word(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(f, _)| *f == self)
            .map_or("", |x| x.1)
    }

    /// How long it goes on when nobody is connected.
    fn lingers(self) -> Duration {
        match self {
            // (An agent's client connects again when its connection breaks.)
            For::Page | For::Agent => Duration::from_secs(2),
            For::Shell => SHELL_IDLE,
        }
    }
}

/// A headless Foxlite, as its command line describes it.
#[derive(Clone, PartialEq, Debug)]
pub struct Plan {
    name: String,
    pub what: For,
    /// Block ads and trackers, as Foxlite does.
    pub blocking: bool,
}

impl Plan {
    pub fn new(what: For, blocking: bool) -> Plan {
        let name = match what {
            For::Shell => SHELL.to_string(),
            _ => agent::wire::random_hex()[..12].to_string(),
        };
        Plan {
            name,
            what,
            blocking,
        }
    }

    /// The command line that starts it.
    pub fn args(&self) -> Vec<String> {
        let mut args = vec![
            format!("--headless={}", self.name),
            format!("--for={}", self.what.word()),
        ];
        if !self.blocking {
            args.push("--no-blocking".into());
        }
        args
    }

    /// `None`: this is a Foxlite with a window. An error must end it: with a
    /// slip on its command line it would come up as the owner's browser.
    fn read(args: &[String]) -> Option<Result<Plan, String>> {
        let name = args.iter().find_map(|a| a.strip_prefix("--headless="))?;
        if !is_name(name) {
            return Some(Err(format!("not a headless session's name: {name:?}")));
        }
        let word = args.iter().find_map(|a| a.strip_prefix("--for="));
        let what = For::ALL.iter().find(|(_, w)| Some(*w) == word);
        Some(match what {
            Some((what, _)) => Ok(Plan {
                name: name.to_string(),
                what: *what,
                blocking: !args.iter().any(|a| a == "--no-blocking"),
            }),
            None => Err("it isn't said what for".into()),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn folder(&self) -> PathBuf {
        folder_of(&self.name)
    }

    pub fn there(&self) -> There {
        there(&self.folder())
    }

    pub fn runs(&self) -> bool {
        matches!(self.there(), There::Starting | There::Running)
    }

    /// Why it couldn't start, as it left word.
    pub fn why(&self) -> Option<String> {
        fs::read_to_string(self.folder().join(WHY)).ok()
    }
}

/// Letters and digits only: it becomes part of a path.
pub fn is_name(s: &str) -> bool {
    (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn folder_of(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("{FOLDER}{name}"))
}

/// What is left of a session, or not yet there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum There {
    Nothing,
    Starting,
    Running,
    /// Its folder: the process is gone.
    Leftover,
}

fn there(folder: &Path) -> There {
    // (Not what a link leads to.)
    let Ok(about) = fs::symlink_metadata(folder) else {
        return There::Nothing;
    };
    if let Ok(lock) = File::open(folder.join(LOCK)) {
        return match lock.try_lock_shared() {
            Err(TryLockError::WouldBlock) => There::Running,
            _ => There::Leftover,
        };
    }
    let new = about.modified().ok().and_then(|t| t.elapsed().ok());
    match new.is_none_or(|age| age < SETTING_UP) {
        true => There::Starting,
        false => There::Leftover,
    }
}

/// Delete the folder of session `name` once its process is gone, and with it
/// those of its web views, which go a moment later. `false`: they are still
/// there.
pub fn clear_away(name: &str, patience: Duration) -> bool {
    let (folder, until) = (folder_of(name), Instant::now() + patience);
    loop {
        match there(&folder) {
            There::Nothing => return true,
            // Out of the way in one step, which works once no file in it is
            // open: another session of that name may begin right now.
            There::Leftover => {
                let aside = folder_of(&agent::wire::random_hex()[..12]);
                if fs::rename(&folder, &aside).is_ok() {
                    let _ = fs::remove_dir_all(&aside);
                    return true;
                }
            }
            There::Starting | There::Running => {}
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// Delete what sessions left that were ended from outside.
pub fn sweep() {
    let Ok(all) = fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    let names = all
        .flatten()
        .filter_map(|e| Some(e.file_name().to_str()?.strip_prefix(FOLDER)?.to_string()));
    for name in names.filter(|n| is_name(n)) {
        if there(&folder_of(&name)) == There::Leftover {
            clear_away(&name, Duration::ZERO);
        }
    }
}

// ---- in the headless Foxlite itself ----------------------------------------------------

static PLAN: OnceLock<Plan> = OnceLock::new();
/// (Locked until the process ends.)
static HELD: OnceLock<File> = OnceLock::new();
/// Whoever started it has said that it may go, and cleans up after it.
static DISMISSED: AtomicBool = AtomicBool::new(false);

/// Is this Foxlite a headless one?
pub fn active() -> bool {
    PLAN.get().is_some()
}

/// Where a headless Foxlite keeps its files.
pub fn folder() -> Option<PathBuf> {
    PLAN.get().map(Plan::folder)
}

/// Is it here for one page only? Then nobody answers that page's dialogs.
pub fn for_a_page() -> bool {
    PLAN.get().is_some_and(|p| p.what == For::Page)
}

/// The start of the process: is it to be a headless Foxlite? Then make its
/// folder. An exit code when that is all there is to it.
pub fn begin() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let plan = match Plan::read(&args)? {
        Ok(plan) => plan,
        Err(e) => {
            eprintln!("foxlite: {e}");
            return Some(2);
        }
    };
    match take(&plan.folder()) {
        Ok(lock) => {
            let _ = HELD.set(lock);
            let _ = PLAN.set(plan);
            #[cfg(windows)]
            crate::win::processes::end_all_with_this();
            None
        }
        Err(e) => {
            eprintln!("foxlite: {}: {e}", plan.folder().display());
            Some(1)
        }
    }
}

/// Make a session's folder, for this account only. One that is there is
/// another session's, or a trap: never used.
fn take(folder: &Path) -> std::io::Result<File> {
    #[allow(unused_mut)]
    let mut dir = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut dir, 0o700);
    dir.create(folder)?;
    // (Locked before anybody finds it.)
    let new = folder.join("new");
    let lock = File::create_new(&new)?;
    lock.lock()?;
    fs::rename(&new, folder.join(LOCK))?;
    Ok(lock)
}

/// What it runs with: the usual settings, whatever the owner's are, so that a
/// script gets the same everywhere.
pub fn settings() -> Settings {
    let blocking = PLAN.get().is_none_or(|p| p.blocking);
    Settings {
        // Pages are told so (`prefers-color-scheme`).
        theme: "light".into(),
        agents_enabled: true,
        agents_max_tabs: agent::policy::MAX_TABS_TOTAL as u32,
        // Between two commands a page stays as it is.
        discard_after_min: 0,
        block_ads: blocking,
        block_malware: blocking,
        block_annoyances: blocking,
        // Nothing of its own to keep up to date.
        update_blocklists: false,
        check_updates: false,
        remember_pages: false,
        offer_passwords: false,
        fill_passwords: false,
        ..Default::default()
    }
}

/// Everything is up. End when nobody needs it any more.
pub fn watch(app: &AppHandle) {
    let Some(plan) = PLAN.get() else { return };
    if let Some(e) = agent::server_error() {
        eprintln!("foxlite: {e}");
        let _ = fs::write(plan.folder().join(WHY), e);
        std::process::exit(1);
    }
    let app = app.clone();
    let _ = std::thread::Builder::new()
        .name("foxlite-headless".into())
        .spawn(move || {
            let (mut last, mut met) = (Instant::now(), false);
            loop {
                std::thread::sleep(Duration::from_millis(500));
                if agent::connections() > 0 {
                    (last, met) = (Instant::now(), true);
                } else if last.elapsed() >= if met { plan.what.lingers() } else { FIRST } {
                    return end(&app);
                }
            }
        });
}

/// Its client is done with it (`wire::Request::Quit`).
pub fn dismiss(app: &AppHandle) {
    DISMISSED.store(true, Ordering::SeqCst);
    end(app);
}

fn end(app: &AppHandle) {
    let h = app.clone();
    let _ = app.run_on_main_thread(move || h.exit(0));
    // (A page may keep the main thread from it.)
    std::thread::sleep(Duration::from_secs(4));
    on_exit();
    std::process::exit(0);
}

/// The last thing it does. Its files are in use until it is gone: the client
/// that dismissed it removes them, or else a helper.
pub fn on_exit() {
    static ONCE: AtomicBool = AtomicBool::new(false);
    let Some(plan) = PLAN.get() else { return };
    if DISMISSED.load(Ordering::SeqCst) || ONCE.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        let args = ["headless", "sweep", &plan.name].map(str::to_string);
        let _ = crate::cli::start(&exe, &args, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(args: &[&str]) -> Option<Result<Plan, String>> {
        Plan::read(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn a_plan_survives_its_command_line() {
        for (_, word) in For::ALL {
            let what = For::ALL.iter().find(|(_, w)| *w == word).unwrap().0;
            for blocking in [true, false] {
                let plan = Plan::new(what, blocking);
                assert_eq!(Plan::read(&plan.args()), Some(Ok(plan.clone())));
                assert!(is_name(plan.name()), "{plan:?}");
            }
        }
        // Each page and agent has its own; shells share one.
        let two = |w| (Plan::new(w, true).name, Plan::new(w, true).name);
        assert_ne!(two(For::Page).0, two(For::Page).1);
        assert_ne!(two(For::Agent).0, two(For::Agent).1);
        assert_eq!(two(For::Shell).0, two(For::Shell).1);
    }

    #[test]
    fn a_slip_never_opens_the_owners_browser() {
        // Not headless at all.
        assert_eq!(read(&[]), None);
        assert_eq!(read(&["--background"]), None);
        assert_eq!(read(&["https://example.com/?--headless=x"]), None);
        // Headless, but wrong: an error, not `None`.
        for bad in [
            &["--headless="][..],
            &["--headless=ab"],
            &["--headless=ab", "--for=fun"],
            &["--headless=..", "--for=page"],
            &["--headless=a/b", "--for=page"],
            &["--headless=a\\b", "--for=page"],
            &["--headless=C:", "--for=page"],
        ] {
            assert!(matches!(read(bad), Some(Err(_))), "{bad:?}");
        }
    }

    #[test]
    fn it_is_never_the_owners_folder() {
        let dir = folder_of("ab12");
        assert_eq!(dir.parent(), Some(std::env::temp_dir().as_path()));
        let name = dir.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with(FOLDER) && name != agent::wire::APP_IDENTIFIER);
    }

    #[test]
    fn a_folder_says_whether_its_foxlite_runs() {
        let name = agent::wire::random_hex()[..12].to_string();
        let dir = folder_of(&name);
        assert_eq!(there(&dir), There::Nothing);
        assert!(clear_away(&name, Duration::ZERO));
        let lock = take(&dir).unwrap();
        assert_eq!(there(&dir), There::Running);
        // Nobody else gets it, and it isn't cleared away.
        assert!(take(&dir).is_err());
        sweep();
        assert!(!clear_away(&name, Duration::ZERO) && dir.is_dir());
        drop(lock);
        assert_eq!(there(&dir), There::Leftover);
        assert!(take(&dir).is_err());
        assert!(clear_away(&name, Duration::from_secs(5)));
        assert_eq!(there(&dir), There::Nothing);
        // One that isn't ready yet is left alone.
        fs::create_dir(&dir).unwrap();
        assert_eq!(there(&dir), There::Starting);
        sweep();
        assert!(dir.is_dir());
        fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn it_has_agents_on_and_nothing_of_the_owners() {
        let s = settings();
        assert!(s.agents_enabled && s.block_ads && s.block_malware);
        assert!(!s.agents_owner_session && !s.agents_read_active);
        assert!(!s.check_updates && !s.update_blocklists && !s.remember_pages);
        // (The owner's own browser: still off.)
        assert!(!Settings::default().agents_enabled);
        assert!(!active() && folder().is_none());
    }
}
