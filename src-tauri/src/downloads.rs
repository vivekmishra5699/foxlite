//! Download manager: the list (persisted, last `KEEP` entries), where files
//! go, progress, cancel / retry, open / show in Finder. The WebKit side —
//! taking every download over with our own delegate — is in `native.rs`.
//!
//! A download started from a private tab (or its pop-up) is listed for the
//! session but never written to `downloads.json` (`DownloadRecord::private`,
//! `store.rs`): gone at quit, its address with it. The file itself is saved
//! where the user chose, like in any browser. The list is shared by all
//! profiles, but a retry runs with the logins of the one it started in.
//!
//! Progress is polled (twice a second) only while something is downloading;
//! nothing runs otherwise.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager};

use crate::native::{self, DownloadDest, DownloadHooks, StoreKind};
use crate::profiles;
use crate::store::{self, Dirty, DownloadRecord};
use crate::tabs;

/// How many downloads the list keeps.
const KEEP: usize = 100;

/// How often progress is read while downloads run.
const POLL: Duration = Duration::from_millis(500);

static POLLING: AtomicBool = AtomicBool::new(false);

/// Downloads the user cancelled (so "failed" reads as "cancelled").
static CANCELLED: Mutex<Option<HashSet<u64>>> = Mutex::new(None);

/// Id → the address with the login that was in it
/// (`https://name:password@…`), which a retry needs. Kept nowhere else — not
/// in the list, on disk or in the log — and dropped with the entry, or when
/// the file is there.
static LOGINS: Mutex<Option<HashMap<u64, String>>> = Mutex::new(None);

fn logins() -> std::sync::MutexGuard<'static, Option<HashMap<u64, String>>> {
    LOGINS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The address download `id` is listed with; a login in `url` is only noted
/// for a retry.
fn listed(id: u64, url: String) -> String {
    let plain = crate::url_util::without_login(&url).into_owned();
    if plain != url {
        logins().get_or_insert_with(HashMap::new).insert(id, url);
    }
    plain
}

/// The address a retry of download `id`, listed with `url`, loads.
fn whole_address(id: u64, url: &str) -> String {
    let whole = logins().as_ref().and_then(|l| l.get(&id).cloned());
    whole.unwrap_or_else(|| url.to_string())
}

fn forget_login(id: u64) {
    if let Some(l) = logins().as_mut() {
        l.remove(&id);
    }
}

/// Toast notice for the chrome (start / done / failed), as before.
#[derive(serde::Serialize, Clone)]
struct Toast {
    status: &'static str,
    name: String,
    path: String,
}

/// Wire the download manager up (setup, before the first tab).
pub fn init(app: &AppHandle) {
    // Anything still "active" from last time was interrupted by quitting.
    let next = {
        let mut s = store::lock(app);
        for d in &mut s.downloads {
            if d.state == "active" {
                d.state = "failed".into();
                d.resumable = false;
            }
        }
        s.downloads.iter().map(|d| d.id).max().unwrap_or(0) + 1
    };
    native::set_download_start_id(next);
    let (a, b, c, d, e) = (
        app.clone(),
        app.clone(),
        app.clone(),
        app.clone(),
        app.clone(),
    );
    native::set_download_hooks(DownloadHooks {
        destination: Box::new(move |_id, url, suggested| destination(&a, url, suggested)),
        place: Box::new(place),
        started: Box::new(move |id, url, path, store| started(&b, id, url, path, store)),
        finished: Box::new(move |id| finished(&c, id)),
        failed: Box::new(move |id, resumable| failed(&d, id, resumable)),
        resumed: Box::new(move |id| {
            update(&e, id, |d| {
                d.state = "active".into();
                d.resumable = false;
            });
            poll(&e);
        }),
    });
}

/// The folder downloads go to.
fn download_dir(app: &AppHandle) -> PathBuf {
    let custom = store::lock(app).settings.download_dir.clone();
    if !custom.is_empty() && Path::new(&custom).is_dir() {
        return PathBuf::from(custom);
    }
    #[cfg(all(windows, debug_assertions))]
    if let Some(dir) = store::scratch_home().map(|h| h.join("Downloads")) {
        let _ = std::fs::create_dir_all(&dir);
        return dir;
    }
    app.path()
        .download_dir()
        .unwrap_or_else(|_| std::env::temp_dir())
}

/// A file name safe to create: no path separators or control characters,
/// not hidden, not empty.
fn safe_name(suggested: &str, url: &str) -> String {
    let from_url = || {
        url::Url::parse(url)
            .ok()
            .and_then(|u| {
                u.path_segments()
                    .and_then(|mut s| s.next_back().map(str::to_string))
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "download".into())
    };
    let raw = if suggested.trim().is_empty() {
        from_url()
    } else {
        suggested.to_string()
    };
    let cleaned: String = raw
        .chars()
        .map(|c| {
            let not_here = cfg!(windows) && matches!(c, '<' | '>' | '"' | '|' | '?' | '*');
            if c == '/' || c == '\\' || c == ':' || c.is_control() || not_here {
                '_'
            } else {
                c
            }
        })
        .collect();
    let mut cleaned = cleaned.trim().trim_start_matches('.').to_string();
    if cfg!(windows) {
        // Windows drops these from the end of a name…
        cleaned.truncate(cleaned.trim_end_matches(['.', ' ']).len());
        // …and has devices by these names, whatever the ending.
        let stem = cleaned.split('.').next().unwrap_or("").trim_end();
        let stem = stem.to_ascii_uppercase();
        let numbered = |of: &str| {
            let n = stem.strip_prefix(of).unwrap_or("");
            n.chars().count() == 1 && n.chars().all(|c| "123456789¹²³".contains(c))
        };
        let device = matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
        );
        if device || numbered("COM") || numbered("LPT") {
            cleaned.insert(0, '_');
        }
    }
    if cleaned.is_empty() {
        "download".into()
    } else {
        cleaned
    }
}

/// `dir/name`, or `dir/name (1).ext`, … — never an existing file.
fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    (1..10_000)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

fn destination(app: &AppHandle, url: &str, suggested: &str) -> DownloadDest {
    let path = unique_path(&download_dir(app), &safe_name(suggested, url));
    if store::lock(app).settings.ask_download_location {
        DownloadDest::Ask(path)
    } else {
        DownloadDest::Save(path)
    }
}

/// Downloads that replace a file the owner chose in the save panel: id →
/// where they are written until complete. WebKit won't write over a file,
/// and a download that fails must not cost the old one.
static REPLACING: Mutex<Option<HashMap<u64, PathBuf>>> = Mutex::new(None);

fn replacing() -> std::sync::MutexGuard<'static, Option<HashMap<u64, PathBuf>>> {
    REPLACING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where download `id`, meant for `path`, is written: there, or — when it
/// replaces a file — beside it under a name that says so.
pub(crate) fn place(id: u64, path: PathBuf) -> PathBuf {
    let (Some(dir), Some(name), true) = (path.parent(), path.file_name(), path.exists()) else {
        return path;
    };
    let temporary = unique_path(dir, &format!("{}.unfinished", name.to_string_lossy()));
    let before = replacing()
        .get_or_insert_with(HashMap::new)
        .insert(id, temporary.clone());
    if let Some(before) = before {
        let _ = std::fs::remove_file(before);
    }
    temporary
}

/// Download `id` is complete: put it in the old file's place — or beside it
/// if that can't be. Returns where it is when that isn't `path`.
pub(crate) fn put_in_place(id: u64, path: &Path) -> Option<PathBuf> {
    let temporary = replacing().as_mut()?.remove(&id)?;
    if std::fs::rename(&temporary, path).is_ok() {
        return None;
    }
    let name = path.file_name()?.to_string_lossy().into_owned();
    let beside = unique_path(path.parent()?, &name);
    Some(match std::fs::rename(&temporary, &beside) {
        Ok(()) => beside,
        Err(_) => temporary,
    })
}

/// Download `id` won't be completed: what there is of it goes.
fn drop_unfinished(id: u64) {
    let temporary = replacing().as_mut().and_then(|m| m.remove(&id));
    if let Some(t) = temporary {
        let _ = std::fs::remove_file(t);
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn name_of(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

fn started(app: &AppHandle, id: u64, url: String, path: String, origin: StoreKind) {
    let name = name_of(&path);
    let url = listed(id, url);
    let dropped: Vec<u64> = {
        let mut s = store::lock(app);
        // Whose store is it? Nobody's any more (its profile is being
        // deleted): like a private one, kept off disk.
        let owner = s.profiles.of_store(origin.id);
        let private = origin.private || owner.is_none();
        // A retry reuses its entry.
        if let Some(d) = s.downloads.iter_mut().find(|d| d.id == id) {
            d.state = "active".into();
            d.path = path.clone();
            d.name = name.clone();
            d.resumable = false;
            d.private |= private;
            Vec::new()
        } else {
            s.downloads.push(DownloadRecord {
                id,
                url,
                name: name.clone(),
                path: path.clone(),
                state: "active".into(),
                received: 0,
                total: -1,
                started: now_secs(),
                resumable: false,
                private,
                profile: owner.unwrap_or(profiles::DEFAULT),
            });
            let excess = s.downloads.len().saturating_sub(KEEP);
            s.downloads.drain(..excess).map(|d| d.id).collect()
        }
    };
    forget_retry(&dropped);
    store::touch(app, Dirty::Downloads);
    toast(app, id, "started", name, path);
    emit(app);
    poll(app);
}

fn finished(app: &AppHandle, id: u64) {
    let path = store::lock(app)
        .downloads
        .iter()
        .find(|d| d.id == id)
        .map(|d| PathBuf::from(&d.path));
    let elsewhere = path.and_then(|p| put_in_place(id, &p));
    forget_login(id);
    let done = update(app, id, |d| {
        d.state = "done".into();
        if let Some(p) = elsewhere {
            d.path = p.to_string_lossy().into_owned();
            d.name = name_of(&d.path);
        }
        if d.total > 0 {
            d.received = d.total;
        } else if let Ok(meta) = std::fs::metadata(&d.path) {
            d.received = meta.len() as i64;
            d.total = d.received;
        }
    });
    if let Some(d) = done {
        toast(app, id, "done", d.name, d.path);
    }
}

fn failed(app: &AppHandle, id: u64, resumable: bool) {
    if !resumable {
        drop_unfinished(id);
    }
    let cancelled = CANCELLED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .is_some_and(|s| s.remove(&id));
    let d = update(app, id, |d| {
        d.state = if cancelled { "cancelled" } else { "failed" }.into();
        d.resumable = resumable;
    });
    if let (Some(d), false) = (d, cancelled) {
        toast(app, id, "failed", d.name, d.path);
    } else {
        // Cancelled: no notice (the chrome drops its "Downloading…" one when
        // nothing runs any more); forget where it started.
        forget_origin(id);
    }
}

/// Change entry `id`, save + push the list; returns the updated entry.
fn update(app: &AppHandle, id: u64, f: impl FnOnce(&mut DownloadRecord)) -> Option<DownloadRecord> {
    let d = {
        let mut s = store::lock(app);
        let d = s.downloads.iter_mut().find(|d| d.id == id)?;
        f(d);
        d.clone()
    };
    store::touch(app, Dirty::Downloads);
    emit(app);
    Some(d)
}

/// The chrome each running download's notices go to: the window that was in
/// front when it started (its page asked for it), not whichever is in front
/// when it ends. Dropped when the download ends.
static ORIGIN: Mutex<Option<HashMap<u64, String>>> = Mutex::new(None);

/// Where a notice goes: the chrome the download started in while that
/// window is still open, else the focused window's.
fn toast_target(origin: Option<&str>, open: &[String], focused: String) -> String {
    match origin {
        Some(o) if open.iter().any(|c| c == o) => o.to_string(),
        _ => focused,
    }
}

/// Download `id` ended (done / failed / cancelled): forget where it started,
/// returning it.
fn forget_origin(id: u64) -> Option<String> {
    ORIGIN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|m| m.remove(&id))
}

fn toast(app: &AppHandle, id: u64, status: &'static str, name: String, path: String) {
    let focused = tabs::focused_chrome_label(app);
    let origin = if status == "started" {
        ORIGIN
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashMap::new)
            .insert(id, focused.clone());
        Some(focused.clone())
    } else {
        forget_origin(id)
    };
    let target = toast_target(origin.as_deref(), &tabs::chrome_labels(app), focused);
    let _ = app.emit_to(target.as_str(), "download", Toast { status, name, path });
}

/// The list for the downloads panel, newest first.
pub fn list(app: &AppHandle) -> Vec<DownloadRecord> {
    store::lock(app).downloads.iter().rev().cloned().collect()
}

/// Push the list to every window's chrome.
fn emit(app: &AppHandle) {
    let list = list(app);
    for chrome in tabs::chrome_labels(app) {
        let _ = app.emit_to(chrome.as_str(), "downloads", list.clone());
    }
}

/// Read progress twice a second while anything downloads.
fn poll(app: &AppHandle) {
    if POLLING.swap(true, Ordering::AcqRel) {
        return;
    }
    let h = app.clone();
    std::thread::Builder::new()
        .name("foxlite-downloads".into())
        .spawn(move || loop {
            std::thread::sleep(POLL);
            let (tx, rx) = std::sync::mpsc::channel();
            let inner = h.clone();
            let _ = h.run_on_main_thread(move || {
                let progress = native::download_progress();
                let any = !progress.is_empty();
                {
                    let mut s = store::lock(&inner);
                    for (id, received, total) in progress {
                        if let Some(d) = s.downloads.iter_mut().find(|d| d.id == id) {
                            d.received = received;
                            if total > 0 {
                                d.total = total;
                            }
                        }
                    }
                }
                if any {
                    emit(&inner);
                }
                let _ = tx.send(any);
            });
            if !rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false) {
                POLLING.store(false, Ordering::Release);
                break;
            }
        })
        .ok();
}

pub fn cancel(id: u64) {
    CANCELLED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashSet::new)
        .insert(id);
    native::cancel_download(id);
}

/// Run download `id` again, with the logins it started with: needs an open
/// tab of its profile (or a private one).
pub fn retry(app: &AppHandle, id: u64) {
    let (url, private, profile, name) = {
        let s = store::lock(app);
        let Some(d) = s.downloads.iter().find(|d| d.id == id) else {
            return;
        };
        let name = s.profiles.get(d.profile).map(|p| p.name.clone());
        (whole_address(id, &d.url), d.private, d.profile, name)
    };
    let Some(store) = profiles::resolve(app, profile) else {
        tabs::notice(app, "The profile this was downloaded in is gone");
        return;
    };
    let store = StoreKind { private, id: store };
    if !native::retry_download(id, &url, store) {
        let window = match (private, name) {
            (true, _) => "a private tab".to_string(),
            (false, name) => format!("a “{}” window", name.unwrap_or_default()),
        };
        tabs::notice(app, &format!("Open {window} to retry this download"));
    }
}

/// Drop one entry from the list (the file stays).
pub fn remove(app: &AppHandle, id: u64) {
    let gone = drop_where(app, |d| d.id == id && d.state != "active");
    forget_retry(&gone);
    store::touch(app, Dirty::Downloads);
    emit(app);
}

/// "Clear": drop every finished / failed entry (running ones stay).
pub fn clear(app: &AppHandle) {
    let gone = drop_where(app, |d| d.state != "active");
    forget_retry(&gone);
    store::touch(app, Dirty::Downloads);
    emit(app);
}

/// Take the entries matching `gone` off the list; their ids.
fn drop_where(app: &AppHandle, gone: impl Fn(&DownloadRecord) -> bool) -> Vec<u64> {
    let mut s = store::lock(app);
    let ids = s
        .downloads
        .iter()
        .filter(|d| gone(d))
        .map(|d| d.id)
        .collect();
    s.downloads.retain(|d| !gone(d));
    ids
}

/// Entries that left the list can't be retried: drop what was kept in
/// memory for that (WebKit's resume data, the login in the address).
fn forget_retry(ids: &[u64]) {
    for id in ids {
        native::forget_resume_data(*id);
        drop_unfinished(*id);
        forget_login(*id);
    }
}

/// Open the downloaded file with its default app.
pub fn open(app: &AppHandle, id: u64) {
    let path = store::lock(app)
        .downloads
        .iter()
        .find(|d| d.id == id && d.state == "done")
        .map(|d| d.path.clone());
    if let Some(path) = path.filter(|p| Path::new(p).exists()) {
        open_path(Path::new(&path));
    }
}

/// Open a file or folder as a double click would.
fn open_path(path: &Path) {
    #[cfg(windows)]
    crate::win::links::open(&path.to_string_lossy());
    #[cfg(not(windows))]
    let _ = std::process::Command::new("open").arg(path).spawn();
}

/// Show the file (or, if it's gone, the folder) in Finder (Windows: File
/// Explorer).
pub fn reveal(app: &AppHandle, id: u64) {
    let path = store::lock(app)
        .downloads
        .iter()
        .find(|d| d.id == id)
        .map(|d| d.path.clone());
    match path {
        Some(p) if Path::new(&p).exists() => crate::commands::reveal_path(p),
        _ => open_folder(app),
    }
}

pub fn open_folder(app: &AppHandle) {
    open_path(&download_dir(app));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_safe_and_unique() {
        assert_eq!(safe_name("report.pdf", ""), "report.pdf");
        assert_eq!(safe_name("../../etc/passwd", ""), "_.._etc_passwd");
        assert_eq!(safe_name(".hidden", ""), "hidden");
        assert_eq!(safe_name("", "https://x.com/a/b/file.zip?x=1"), "file.zip");
        assert_eq!(safe_name("  ", "https://x.com/"), "download");
        let dir = std::env::temp_dir().join(format!("foxlite-dl-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "x").unwrap();
        std::fs::write(dir.join("a (1).txt"), "x").unwrap();
        assert_eq!(unique_path(&dir, "a.txt"), dir.join("a (2).txt"));
        assert_eq!(unique_path(&dir, "b.txt"), dir.join("b.txt"));
        std::fs::write(dir.join("noext"), "x").unwrap();
        assert_eq!(unique_path(&dir, "noext"), dir.join("noext (1)"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replacing_never_costs_the_old_file() {
        let dir = std::env::temp_dir().join(format!("foxlite-dl-swap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let read = |p: &Path| std::fs::read_to_string(p).unwrap_or_default();
        let list = dir.join("list.csv");
        // Nothing there: straight to it.
        assert_eq!(place(901, list.clone()), list);
        assert_eq!(put_in_place(901, &list), None);
        std::fs::write(&list, "old").unwrap();
        // Failed for good: the old file stays, the rest goes.
        let t = place(902, list.clone());
        assert_eq!(t, dir.join("list.csv.unfinished"));
        std::fs::write(&t, "ne").unwrap();
        drop_unfinished(902);
        assert!(read(&list) == "old" && !t.exists());
        // Complete: swapped.
        let t = place(903, list.clone());
        std::fs::write(&t, "new").unwrap();
        assert_eq!(read(&list), "old");
        assert_eq!(put_in_place(903, &list), None);
        assert!(read(&list) == "new" && !t.exists());
        // Its place can't be taken (a folder): beside it.
        let folder = dir.join("folder");
        std::fs::create_dir_all(folder.join("in")).unwrap();
        let t = place(904, folder.clone());
        std::fs::write(&t, "file").unwrap();
        let beside = put_in_place(904, &folder).unwrap();
        assert_eq!(
            (beside.clone(), read(&beside)),
            (dir.join("folder (1)"), "file".into())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_login_in_an_address_is_kept_for_a_retry_only() {
        let (with, without) = (
            "https://me:pw@nas.example/f.iso",
            "https://nas.example/f.iso",
        );
        let id = 9_000_001;
        assert_eq!(listed(id, with.into()), without);
        assert_eq!(whole_address(id, without), with);
        // A retry that starts without one doesn't lose it.
        assert_eq!(listed(id, without.into()), without);
        assert_eq!(whole_address(id, without), with);
        // The entry left the list; one from an earlier launch.
        forget_login(id);
        assert_eq!(whole_address(id, without), without);
        assert_eq!(whole_address(9_000_002, without), without);
    }

    #[test]
    fn notices_go_to_the_window_the_download_started_in() {
        let open = vec!["chrome".to_string(), "chrome-2".to_string()];
        // Started in window 2, window 1 in front now: still window 2.
        assert_eq!(
            toast_target(Some("chrome-2"), &open, "chrome".into()),
            "chrome-2"
        );
        // That window closed meanwhile: the one in front.
        assert_eq!(
            toast_target(Some("chrome-3"), &open, "chrome".into()),
            "chrome"
        );
        // Nothing known (a retry from last session): the one in front.
        assert_eq!(toast_target(None, &open, "chrome-2".into()), "chrome-2");
    }
}
