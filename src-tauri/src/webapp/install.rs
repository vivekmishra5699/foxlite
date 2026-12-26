//! Installing, opening and uninstalling web apps.
//!
//! Install (browser, ☰ / File ▸ "Install Page as App…"):
//!
//! 1. read the page's title, manifest link, `<meta>` names and icon links
//!    from the DOM (`manifest::COLLECT_JS`, main thread);
//! 2. on a worker thread: fetch the manifest and the best icon that decodes
//!    (NSURLSession, ephemeral — no cookies), decide name / start address,
//!    draw a preview of the icon;
//! 3. ask (a sheet on the window: icon, editable name, what it means);
//! 4. on a worker thread: draw the icon set, build and sign the bundle,
//!    then register it with LaunchServices and launch it.
//!
//! Uninstall (Settings ▸ Web apps, or the app's own menu) removes the
//! bundle and everything kept under its bundle id: our data folder,
//! WebKit's cookies / site data / caches, preferences, saved window state.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::{AppHandle, Manager};
use url::Url;

use super::bundle::{self, BundleSpec, Config, Installed, Source};
use super::icon::{self, Look};
use super::manifest::{self, Manifest, PageInfo};
use super::{install_root, scope, system};
use crate::{state, tabs};

/// Largest icon file we download / decode.
pub const ICON_CAP: usize = 4 * 1024 * 1024;

/// Network timeout per request (seconds; the whole download gets twice).
const FETCH_TIMEOUT: f64 = 5.0;

/// How many icon candidates are tried before falling back to the letter.
const ICON_TRIES: usize = 5;

/// May this page be installed? (Web pages only.)
pub fn installable(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host().is_some())
}

// ---- the installed apps -------------------------------------------------------------

/// The apps folder as last scanned: (its modification time, the apps).
static INSTALLED: Mutex<Option<(Option<SystemTime>, Vec<Installed>)>> = Mutex::new(None);

fn root_mtime(root: &Path) -> Option<SystemTime> {
    std::fs::metadata(root).and_then(|m| m.modified()).ok()
}

/// Scan the apps folder again.
pub fn rescan() -> Vec<Installed> {
    let root = install_root();
    let apps = bundle::scan(&root);
    *INSTALLED.lock().unwrap_or_else(|e| e.into_inner()) = Some((root_mtime(&root), apps.clone()));
    apps
}

/// Rescan if the folder changed (an app dragged to the Trash, …) — one
/// `stat` otherwise.
pub fn rescan_if_changed() {
    let now = root_mtime(&install_root());
    let stale = INSTALLED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_none_or(|(at, _)| *at != now);
    if stale {
        rescan();
    }
}

/// The installed apps (scanned once, then kept current by this process's
/// own installs / uninstalls and `rescan_if_changed`).
pub fn installed() -> Vec<Installed> {
    let cached = INSTALLED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|(_, apps)| apps.clone());
    cached.unwrap_or_else(rescan)
}

/// The installed app for a page: one whose start address is on the same
/// host (an app for mail.google.com is not offered on docs.google.com).
pub fn installed_for(url: &str) -> Option<Installed> {
    let host = Url::parse(url).ok()?.host_str()?.to_string();
    installed()
        .into_iter()
        .find(|a| scope::same_host(&a.config.host(), &host))
}

/// Launch an installed app, on `url` when that page belongs to it.
///
/// An app whose recorded Foxlite is gone or not one to copy from (Foxlite
/// was moved; an older version installed it from a disk image) refreshes
/// itself from nothing — it keeps running its own copy. Opening it from
/// this Foxlite (Settings ▸ Web apps, "Open in App") re-points it here
/// first: this executable is copied in, its path recorded and the bundle
/// re-signed, by the running Foxlite the user is using — the app never
/// goes looking for Foxlite itself.
pub fn open_installed(app: &Installed, url: Option<&str>) {
    #[cfg(debug_assertions)]
    if std::env::var_os("FOXLITE_SELFTEST").is_some() {
        crate::dbg_log!("web app: (self-test) would open {}", app.path.display());
        return;
    }
    let url = url.filter(|u| Url::parse(u).is_ok_and(|p| scope::in_app(&p, &app.config.start_url)));
    let open = opener(app, url);
    let own = self_source().ok();
    let recorded = &app.config.source;
    let recorded_usable = bundle::source_location_ok(Path::new(&recorded.exe)).is_ok()
        && Path::new(&recorded.exe).is_file();
    match own.filter(|own| should_adopt(recorded, recorded_usable, own)) {
        Some(own) => {
            // File work and codesign: off the main thread, then open.
            let app = app.clone();
            let _ = std::thread::Builder::new()
                .name("foxlite-webapp".into())
                .spawn(move || {
                    adopt(&app, own);
                    open();
                });
        }
        None => open(),
    }
}

/// What starts `app`, on `url` if there is one.
#[cfg(not(windows))]
fn opener(app: &Installed, url: Option<&str>) -> impl FnOnce() + Send + 'static {
    let mut cmd = std::process::Command::new("/usr/bin/open");
    cmd.arg("-a").arg(&app.path).args(url);
    move || {
        let _ = cmd.spawn();
    }
}

#[cfg(windows)]
fn opener(app: &Installed, url: Option<&str>) -> impl FnOnce() + Send + 'static {
    // (Its owner may have thrown the shortcut away.)
    system::register(&app.path);
    let (id, url) = (app.config.id.clone(), url.map(str::to_string));
    move || system::launch(&id, url.as_deref())
}

/// Should an app whose recorded Foxlite is `recorded` (`recorded_usable`:
/// still there, at a location to copy from) be re-pointed at this Foxlite,
/// `own`? Only when its own is unusable, this one is usable, and both are
/// the same Foxlite (bundle id) — a development build never takes over the
/// apps of an installed Foxlite.
pub fn should_adopt(recorded: &Source, recorded_usable: bool, own: &Source) -> bool {
    !recorded_usable
        && recorded.exe != own.exe
        && !own.bundle_id.is_empty()
        && recorded.bundle_id == own.bundle_id
        && bundle::source_location_ok(Path::new(&own.exe)).is_ok()
}

/// Copy this Foxlite into `app` and record where it is (not while the app
/// runs: it keeps its copy until next time).
fn adopt(app: &Installed, own: Source) {
    if !system::running(&app.config.id).is_empty() {
        crate::dbg_log!("web app: {} is running — not re-pointing it", app.config.id);
        return;
    }
    if !bundle::is_removable_bundle(&app.path, &app.config.id) {
        return;
    }
    match bundle::refresh(&app.path, &app.config, own) {
        Ok(()) => crate::dbg_log!("web app: {} now follows this Foxlite", app.config.id),
        Err(e) => crate::dbg_log!("web app: re-pointing {} failed: {e}", app.config.id),
    }
    rescan();
}

// ---- install --------------------------------------------------------------------------

/// An install in progress (one at a time), and since when.
static BUSY: Mutex<Option<Instant>> = Mutex::new(None);

fn take_busy() -> bool {
    let mut b = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    // A flow that never finished (page went away mid-way) frees up after
    // a minute.
    if b.is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
        return false;
    }
    *b = Some(Instant::now());
    true
}

fn done_busy() {
    *BUSY.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// ☰ / File ▸ "Install Page as App…" (or "Open in App" when installed).
pub fn install_or_open(app: &AppHandle) {
    let tab = state::lock(app)
        .active_tab()
        .map(|t| (t.url.clone(), t.incognito, t.label(), t.discarded));
    let Some((url, incognito, label, discarded)) = tab else {
        return;
    };
    if incognito || !installable(&url) || discarded {
        tabs::notice(
            app,
            "Only web pages in normal tabs can be installed as apps",
        );
        return;
    }
    rescan_if_changed();
    if let Some(found) = installed_for(&url) {
        open_installed(&found, Some(&url));
        return;
    }
    let (Some(view), Ok(page_url)) = (app.get_webview(&label), Url::parse(&url)) else {
        return;
    };
    // An app copies (and later refreshes from) this Foxlite: not from a
    // disk image or a translocated copy.
    if let Err(why) = self_source() {
        let win = view.window().label().to_string();
        refuse(app, &win, &why);
        return;
    }
    if !take_busy() {
        return;
    }
    // The manifest and icon take a moment to fetch before the sheet shows.
    tabs::notice(app, "Getting the app's name and icon…");
    let win = view.window().label().to_string();
    let h = app.clone();
    let asked = view.eval_with_callback(manifest::COLLECT_JS, move |result| {
        let info = PageInfo::from_eval(&result);
        let (h2, page_url, win) = (h.clone(), page_url.clone(), win.clone());
        let spawned = std::thread::Builder::new()
            .name("foxlite-webapp".into())
            .spawn(move || {
                let prepared = prepare(page_url, info);
                let h3 = h2.clone();
                let _ = h2.run_on_main_thread(move || confirm(&h3, &win, prepared));
            });
        if spawned.is_err() {
            done_busy();
        }
    });
    if asked.is_err() {
        done_busy();
    }
}

/// Everything decided before asking.
struct Prepared {
    page_url: Url,
    start: Url,
    name: String,
    manifest: Option<Manifest>,
    source: Option<icon::Source>,
    look: Look,
    preview: Option<Vec<u8>>,
}

/// A `data:` URL's bytes (base64 or percent-encoded).
pub fn decode_data_url(url: &str) -> Option<Vec<u8>> {
    let rest = url.strip_prefix("data:")?;
    let (header, payload) = rest.split_once(',')?;
    if header.split(';').any(|p| p.eq_ignore_ascii_case("base64")) {
        use base64::Engine;
        let clean: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
        return base64::engine::general_purpose::STANDARD.decode(clean).ok();
    }
    let b = payload.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = std::str::from_utf8(&b[i + 1..i + 3]).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Some(out)
}

/// Can the installer fetch `url`? Web addresses only — never `file:` or
/// anything else a page might point its manifest or icons at.
pub fn fetchable(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host().is_some())
}

fn fetch(url: &str, cap: usize) -> Option<Vec<u8>> {
    if url.starts_with("data:") {
        // (Percent-encoding at most triples the size: anything longer
        // can't fit, and isn't decoded.)
        if url.len() > cap.saturating_mul(3).saturating_add(256) {
            return None;
        }
        return decode_data_url(url).filter(|b| b.len() <= cap);
    }
    if !fetchable(url) {
        return None;
    }
    match system::fetch(url, cap, FETCH_TIMEOUT) {
        Ok(b) => Some(b),
        Err(e) => {
            crate::dbg_log!("web app: fetch {url}: {e}");
            None
        }
    }
}

/// Worker thread: manifest, name, start address, the icon.
fn prepare(page_url: Url, info: PageInfo) -> Prepared {
    let manifest = (!info.manifest.is_empty())
        .then(|| fetch(&info.manifest, manifest::MANIFEST_CAP))
        .flatten()
        .and_then(|body| manifest::parse_manifest(&body, &info.manifest, page_url.as_str()));
    let host = page_url.host_str().unwrap_or_default().to_string();
    let name = manifest::app_name(&info, manifest.as_ref(), &host);
    let start = manifest::start_url(&page_url, manifest.as_ref());
    let mut source = None;
    // A slow site doesn't hold the sheet back: after this, the letter icon.
    let deadline = Instant::now() + Duration::from_secs(12);
    for c in manifest::icon_candidates(&page_url, &info, manifest.as_ref())
        .into_iter()
        .take(ICON_TRIES)
    {
        if Instant::now() >= deadline {
            break;
        }
        if let Some(bytes) = fetch(&c.url, ICON_CAP) {
            if let Some(px) = icon::probe(&bytes) {
                crate::dbg_log!("web app: icon {} ({px} px)", c.url);
                source = Some(icon::Source {
                    bytes,
                    full_bleed: c.full_bleed,
                });
                break;
            }
        }
    }
    let color = |s: &str| manifest::parse_hex_color(s);
    let look = Look {
        name: name.clone(),
        seed: host,
        background: manifest.as_ref().and_then(|m| color(&m.background_color)),
        theme: manifest
            .as_ref()
            .and_then(|m| color(&m.theme_color))
            .or_else(|| color(&info.theme_color)),
    };
    let preview = icon::render(source.as_ref(), &look, 256);
    Prepared {
        page_url,
        start,
        name,
        manifest,
        source,
        look,
        preview,
    }
}

/// What the install dialog says.
#[cfg(windows)]
pub fn sheet_text(host: &str) -> String {
    format!(
        "{host} opens in a window of its own, with its own icon in the Start \
         menu and on the taskbar. Links to other sites open in Foxlite, and \
         any page that isn't on {host} (a sign-in page, say) shows its \
         address in the app's title bar.\n\n\
         It signs in separately from Foxlite: its cookies and site data are \
         its own (you sign in once, inside the app), and uninstalling it \
         deletes them.\n\nYou find it in the Start menu, under Foxlite Apps."
    )
}

/// What the install sheet says.
#[cfg(not(windows))]
pub fn sheet_text(host: &str) -> String {
    format!(
        "{host} opens in a window of its own, with its own icon in the Dock, \
         Launchpad and Spotlight. Links to other sites open in Foxlite, and \
         any page that isn't on {host} (a sign-in page, say) shows its \
         address in the app's title bar.\n\n\
         It signs in separately from Foxlite: its cookies and site data are \
         its own (you sign in once, inside the app), and uninstalling it \
         deletes them.\n\nIt is added to ~/Applications/Foxlite Apps."
    )
}

/// Main thread: ask, then build.
fn confirm(app: &AppHandle, win: &str, p: Prepared) {
    // Scripted self-tests never wait on a sheet: install as proposed.
    #[cfg(debug_assertions)]
    if std::env::var_os("FOXLITE_SELFTEST").is_some() {
        let (h, name) = (app.clone(), p.name.clone());
        std::thread::spawn(move || finish(&h, p, &name));
        return;
    }
    let Some(window) = app.get_window(win) else {
        done_busy();
        return;
    };
    let host = p.start.host_str().unwrap_or_default().to_string();
    let h = app.clone();
    let (preview, name) = (p.preview.clone(), p.name.clone());
    system::install_sheet(
        &window,
        preview.as_deref(),
        &name,
        "Install as an App",
        &sheet_text(&host),
        Box::new(move |name| match name {
            Some(name) => {
                let spawned = std::thread::Builder::new()
                    .name("foxlite-webapp".into())
                    .spawn(move || finish(&h, p, &name));
                if spawned.is_err() {
                    done_busy();
                }
            }
            None => done_busy(),
        }),
    );
}

const MOVE_FIRST: &str = if cfg!(windows) {
    "Install Foxlite First"
} else {
    "Move Foxlite to Applications First"
};

/// Main thread: say why nothing can be installed right now (a sheet on
/// window `win`).
fn refuse(app: &AppHandle, win: &str, why: &str) {
    crate::dbg_log!("web app: install refused: {why}");
    #[cfg(debug_assertions)]
    if std::env::var_os("FOXLITE_SELFTEST").is_some() {
        tabs::notice(app, why);
        return;
    }
    match app.get_window(win) {
        Some(window) => system::info_sheet(&window, MOVE_FIRST, why),
        None => tabs::notice(app, why),
    }
}

/// Where this Foxlite's executable is, for the app to copy (and to refresh
/// from later). An error when Foxlite runs from somewhere an app must not
/// copy from (`bundle::source_location_ok`).
fn self_source() -> Result<Source, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Foxlite's executable: {e}"))?;
    bundle::source_location_ok(&exe).map_err(|why| {
        let first = if cfg!(windows) {
            "install Foxlite on this PC, open it from the Start menu,"
        } else {
            "move Foxlite to the Applications folder, open it from there,"
        };
        format!(
            "{why}. Apps made from it would break when it goes away — \
             {first} and install the app again."
        )
    })?;
    let (size, mtime) = bundle::stamp(&exe).ok_or("can't read Foxlite's executable")?;
    // An unbundled (development) build: WebKit keys its data by the
    // process name instead.
    let bundle_id = system::own_bundle_id().unwrap_or_else(|| {
        exe.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    Ok(Source {
        exe: exe.to_string_lossy().into_owned(),
        bundle_id,
        version: env!("CARGO_PKG_VERSION").into(),
        size,
        mtime,
    })
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// What the new app will be, from the prepared page and the chosen name.
pub fn plan_config(
    start: &Url,
    name: &str,
    manifest: Option<&Manifest>,
    theme_color: &str,
    taken_ids: &[String],
    source: Source,
) -> Config {
    let host = start.host_str().unwrap_or_default();
    Config {
        version: 1,
        id: bundle::bundle_id_for(host, start.port(), taken_ids),
        name: name.to_string(),
        start_url: start.to_string(),
        site: scope::site_of(host),
        manifest_scope: manifest.map(|m| m.scope.clone()).unwrap_or_default(),
        theme_color: manifest
            .map(|m| m.theme_color.clone())
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| theme_color.to_string()),
        installed_at: now_secs(),
        source,
    }
}

/// Worker thread: draw the icons, build and sign the bundle, then register
/// and open it.
fn finish(app: &AppHandle, p: Prepared, chosen: &str) {
    let result = build_app(&p, chosen);
    done_busy();
    let h = app.clone();
    let message = match &result {
        Ok(installed) => format!("Installed “{}”", installed.config.name),
        Err(e) => format!("Couldn't install the app: {e}"),
    };
    let _ = app.run_on_main_thread(move || {
        use tauri::Emitter;
        tabs::notice(&h, &message);
        super::menu_rebuilt(&h);
        // An open Settings page lists the new app.
        let _ = h.emit("webapps-changed", ());
    });
    if let Ok(installed) = result {
        launch_new(&installed);
    }
}

/// The new app in the apps folder.
fn build_app(p: &Prepared, chosen: &str) -> Result<Installed, String> {
    let name = {
        let n = manifest::clean_name(chosen);
        if n.is_empty() {
            p.name.clone()
        } else {
            n
        }
    };
    let root = install_root();
    let existing = rescan();
    let taken: Vec<String> = existing.iter().map(|a| a.config.id.clone()).collect();
    #[cfg(not(windows))]
    let names: Vec<String> = std::fs::read_dir(&root)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    let theme = p
        .look
        .theme
        .map(|(r, g, b)| format!("#{r:02x}{g:02x}{b:02x}"))
        .unwrap_or_default();
    let config = plan_config(
        &p.start,
        &name,
        p.manifest.as_ref(),
        &theme,
        &taken,
        self_source()?,
    );
    let look = Look {
        name: name.clone(),
        seed: p.look.seed.clone(),
        background: p.look.background,
        theme: p.look.theme,
    };
    let pngs = icon::render_set_sizes(p.source.as_ref(), &look, &bundle::ICON_SIZES)
        .ok_or("couldn't draw the icon")?;
    let png = pngs
        .iter()
        .find(|(s, _)| *s == 128)
        .map(|(_, png)| png.clone())
        .unwrap_or_default();
    let spec = BundleSpec {
        config: config.clone(),
        source_exe: Path::new(&config.source.exe),
        icon: bundle::icon_file(&pngs),
        png,
    };
    #[cfg(not(windows))]
    let file = bundle::bundle_file_name(&name, &names);
    #[cfg(windows)]
    let file = bundle::folder_name(&config.id);
    let path = bundle::build(&root, &file, &spec)?;
    crate::dbg_log!(
        "web app: installed {} as {} from {}",
        config.id,
        path.display(),
        p.page_url
    );
    let installed = Installed { path, config };
    let mut apps = existing;
    apps.push(installed.clone());
    *INSTALLED.lock().unwrap_or_else(|e| e.into_inner()) = Some((root_mtime(&root), apps));
    Ok(installed)
}

/// Make the new app known to Launchpad / Spotlight and open it (not in
/// self-tests: they never register or launch anything).
fn launch_new(app: &Installed) {
    #[cfg(debug_assertions)]
    if std::env::var_os("FOXLITE_SELFTEST").is_some() {
        return;
    }
    system::register(&app.path);
    open_installed(app, None);
}

// ---- uninstall ------------------------------------------------------------------------

/// Quit the app if it runs (asking first, then insisting), then remove it
/// and its data. Blocking: run on a worker thread.
pub fn uninstall(id: &str) -> Result<(), String> {
    if !bundle::is_webapp_id(id) {
        return Err("not a web app".into());
    }
    let bundle = rescan()
        .into_iter()
        .find(|a| a.config.id == id)
        .map(|a| a.path);
    if !system::running(id).is_empty() {
        system::terminate(id, false);
        if !wait_gone(id, Duration::from_secs(6)) {
            system::terminate(id, true);
            wait_gone(id, Duration::from_secs(3));
        }
        // Its WebKit networking process writes cookies on the way out.
        std::thread::sleep(Duration::from_millis(1500));
    }
    let result = bundle::remove_all(bundle.as_deref(), &super::home(), id);
    rescan();
    result
}

fn wait_gone(id: &str, max: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < max {
        if system::running(id).is_empty() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    system::running(id).is_empty()
}

/// App mode ▸ "Uninstall …": ask, then quit; a small helper process
/// removes the bundle and the data once this process (and WebKit's helpers
/// with it) are gone — they would otherwise write some of it back.
pub fn uninstall_self(app: &AppHandle) {
    let Some(m) = super::mode() else {
        return;
    };
    let Some(window) = state::lock(app)
        .windows
        .first()
        .and_then(|w| app.get_window(&w.label))
    else {
        return;
    };
    let icon = m
        .bundle
        .as_ref()
        .and_then(|b| std::fs::read(bundle::resources(b).join(bundle::PNG_FILE)).ok());
    let name = m.config.name.clone();
    let h = app.clone();
    system::confirm_sheet(
        &window,
        icon.as_deref(),
        &format!("Uninstall “{name}”?"),
        &format!(
            "The app, its sign-in, cookies and site data are removed from this {}. \
             Foxlite and the site itself are not affected.",
            if cfg!(windows) { "PC" } else { "Mac" }
        ),
        "Uninstall",
        Box::new(move |ok| {
            if ok {
                schedule_self_removal();
                h.exit(0);
            }
        }),
    );
}

/// Paths a self-uninstall removes: the bundle (when it is really ours) and
/// the data paths of our id.
#[cfg_attr(windows, allow(dead_code))]
pub fn self_removal_paths(bundle: Option<&Path>, home: &Path, id: &str) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = bundle
        .filter(|b| bundle::is_removable_bundle(b, id))
        .map(Path::to_path_buf)
        .into_iter()
        .collect();
    paths.extend(bundle::data_paths(home, id));
    paths
}

/// The shell script of the removal helper: wait (≤ 30 s) for `$1` to exit,
/// then remove the rest of the arguments — twice, a few seconds apart, in
/// case WebKit's helpers flushed something on their way out. Paths are
/// arguments, never part of the script text.
#[cfg_attr(windows, allow(dead_code))]
pub const REMOVAL_SCRIPT: &str = "pid=$1; shift; n=0; \
    while kill -0 \"$pid\" 2>/dev/null && [ $n -lt 300 ]; do sleep 0.1; n=$((n+1)); done; \
    sleep 2; rm -rf -- \"$@\"; sleep 4; rm -rf -- \"$@\"";

#[cfg(windows)]
fn schedule_self_removal() {
    let Some(m) = super::mode() else {
        return;
    };
    #[cfg(debug_assertions)]
    if std::env::var_os("FOXLITE_SELFTEST").is_some() {
        crate::dbg_log!("web app: (self-test) would remove {}", m.config.id);
        return;
    }
    system::remove_after_us(&m.config.id);
}

#[cfg(unix)]
fn schedule_self_removal() {
    let Some(m) = super::mode() else {
        return;
    };
    let paths = self_removal_paths(m.bundle.as_deref(), &super::home(), &m.config.id);
    if paths.is_empty() {
        return;
    }
    #[cfg(debug_assertions)]
    if std::env::var_os("FOXLITE_SELFTEST").is_some() {
        crate::dbg_log!("web app: (self-test) would remove {paths:?}");
        return;
    }
    use std::os::unix::process::CommandExt;
    let spawned = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(REMOVAL_SCRIPT)
        .arg("foxlite-uninstall")
        .arg(std::process::id().to_string())
        .args(&paths)
        // Its own process group: it outlives us.
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    crate::dbg_log!("web app: removal helper {:?}", spawned.map(|c| c.id()));
}

// ---- IPC: Settings ▸ Web apps -----------------------------------------------------------

/// One row of Settings ▸ Web apps.
#[derive(Serialize)]
pub struct AppRow {
    id: String,
    name: String,
    url: String,
    host: String,
    /// The app's icon as a `data:` URL ("" if unreadable).
    icon: String,
    path: String,
    running: bool,
}

/// What "Show" shows of an app: on Windows its shortcut.
fn shown_at(a: &Installed) -> PathBuf {
    #[cfg(windows)]
    if let Some(shortcut) = system::shortcut_of(&a.config.id) {
        return shortcut;
    }
    a.path.clone()
}

fn row(a: &Installed) -> AppRow {
    use base64::Engine;
    let icon = std::fs::read(bundle::resources(&a.path).join(bundle::PNG_FILE))
        .ok()
        .filter(|b| b.len() < 512 * 1024)
        .map(|b| {
            format!(
                "data:image/png;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(b)
            )
        })
        .unwrap_or_default();
    AppRow {
        id: a.config.id.clone(),
        name: a.config.name.clone(),
        url: a.config.start_url.clone(),
        host: a.config.host(),
        icon,
        path: shown_at(a).to_string_lossy().into_owned(),
        running: !system::running(&a.config.id).is_empty(),
    }
}

#[tauri::command]
pub fn webapp_list() -> Vec<AppRow> {
    rescan().iter().map(row).collect()
}

#[tauri::command]
pub fn webapp_open(id: String) {
    if let Some(a) = installed().into_iter().find(|a| a.config.id == id) {
        open_installed(&a, None);
    }
}

/// Remove an app and its data (quitting it first if it runs).
#[tauri::command]
pub async fn webapp_uninstall(app: AppHandle, id: String) -> Result<(), String> {
    let result = tauri::async_runtime::spawn_blocking(move || uninstall(&id))
        .await
        .map_err(|e| e.to_string())?;
    let h = app.clone();
    let _ = app.run_on_main_thread(move || super::menu_rebuilt(&h));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_urls_decode() {
        assert_eq!(
            decode_data_url("data:image/png;base64,AAEC").unwrap(),
            vec![0, 1, 2]
        );
        assert_eq!(
            decode_data_url("data:image/svg+xml,%3Csvg%3E%20x").unwrap(),
            b"<svg> x".to_vec()
        );
        assert_eq!(decode_data_url("data:,50%").unwrap(), b"50%".to_vec());
        assert!(decode_data_url("data:,%zz").is_none());
        assert!(decode_data_url("https://x/").is_none());
        assert!(decode_data_url("data:nocomma").is_none());
    }

    #[test]
    fn only_web_addresses_are_fetched() {
        assert!(fetchable("https://cdn.example/icon.png"));
        assert!(fetchable("http://127.0.0.1:8080/manifest.json"));
        assert!(!fetchable("file:///etc/passwd"));
        assert!(!fetchable("ftp://x/y"));
        assert!(!fetchable("blob:https://a.com/uuid"));
        assert!(!fetchable("javascript:alert(1)"));
        assert!(fetch("file:///etc/hosts", 1 << 20).is_none());
        // data: URLs obey the cap, and a huge one isn't even decoded.
        assert_eq!(fetch("data:,abc", 3), Some(b"abc".to_vec()));
        assert!(fetch("data:,abcd", 3).is_none());
        let huge = format!("data:;base64,{}", "A".repeat(4000));
        assert!(fetch(&huge, 1000).is_none());
    }

    #[cfg(unix)]
    fn src(exe: &str, id: &str) -> Source {
        Source {
            exe: exe.into(),
            bundle_id: id.into(),
            ..Default::default()
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_this_foxlite_re_points_an_app_whose_foxlite_is_gone() {
        let own = src(
            "/Applications/Foxlite.app/Contents/MacOS/foxlite",
            "org.foxlite.app",
        );
        let moved = src(
            "/Users/someone/Downloads/Foxlite.app/Contents/MacOS/foxlite",
            "org.foxlite.app",
        );
        // Recorded Foxlite gone (moved) or unusable (disk image): this one.
        assert!(should_adopt(&moved, false, &own));
        let dmg = src(
            "/Volumes/Foxlite/Foxlite.app/Contents/MacOS/foxlite",
            "org.foxlite.app",
        );
        assert!(should_adopt(&dmg, false, &own));
        // Still there and fine: the app keeps following it.
        assert!(!should_adopt(&moved, true, &own));
        // Already this one.
        assert!(!should_adopt(&own, false, &own));
        // Another Foxlite (a development build) never takes over.
        let dev = src("/Users/someone/src/target/debug/foxlite", "foxlite");
        assert!(!should_adopt(&moved, false, &dev));
        // This Foxlite itself running from a disk image: never.
        let own_dmg = src(
            "/Volumes/Foxlite 2/Foxlite.app/Contents/MacOS/foxlite",
            "org.foxlite.app",
        );
        assert!(!should_adopt(&moved, false, &own_dmg));
        assert!(!should_adopt(
            &src("/x", ""),
            false,
            &src("/Applications/Foxlite.app/Contents/MacOS/foxlite", "")
        ));
    }

    #[test]
    fn only_web_pages_install() {
        assert!(installable("https://mail.google.com/mail/u/0/"));
        assert!(installable("http://localhost:3000/"));
        assert!(!installable("file:///Users/x/page.html"));
        assert!(!installable("about:blank"));
        assert!(!installable(""));
    }

    #[test]
    fn config_from_the_page() {
        let start = Url::parse("https://mail.google.com/mail/u/0/?pwa=1").unwrap();
        let m = Manifest {
            scope: "https://mail.google.com/mail/".into(),
            theme_color: "#c5221f".into(),
            ..Default::default()
        };
        let c = plan_config(
            &start,
            "Gmail",
            Some(&m),
            "#ffffff",
            &["org.foxlite.webapp.com.google.mail".into()],
            Source::default(),
        );
        assert_eq!(c.id, "org.foxlite.webapp.com.google.mail-2");
        assert_eq!(c.site, "google.com");
        assert_eq!(c.host(), "mail.google.com");
        assert_eq!(c.manifest_scope, "https://mail.google.com/mail/");
        assert_eq!(c.theme_color, "#c5221f");
        let local = plan_config(
            &Url::parse("http://localhost:5173/").unwrap(),
            "Dev",
            None,
            "",
            &[],
            Source::default(),
        );
        assert_eq!(local.id, "org.foxlite.webapp.localhost.p5173");
        assert_eq!(local.site, "localhost");
    }

    #[test]
    fn self_removal_never_reaches_outside_the_app() {
        let home = Path::new("/Users/someone");
        // A path that isn't a web-app bundle is never in the list.
        let p = self_removal_paths(
            Some(Path::new("/Applications/Foxlite.app")),
            home,
            "org.foxlite.webapp.com.example",
        );
        assert!(!p.iter().any(|x| x.ends_with("Foxlite.app")));
        assert!(p.iter().all(|x| x
            .to_string_lossy()
            .contains("org.foxlite.webapp.com.example")));
        assert!(self_removal_paths(None, home, "org.foxlite.app").is_empty());
        // Paths travel as arguments: the script never interpolates them.
        assert!(REMOVAL_SCRIPT.contains("\"$@\""));
        assert!(!REMOVAL_SCRIPT.contains("Library"));
    }

    #[test]
    fn sheet_says_what_installing_means() {
        let t = sheet_text("mail.google.com");
        assert!(t.contains("mail.google.com"));
        assert!(t.contains("isn't on mail.google.com"));
        assert!(t.contains("address in the app's title bar"));
        assert!(t.contains("signs in separately"));
        assert!(t.contains("uninstalling it deletes them"));
        let place = if cfg!(windows) {
            "Start menu, under Foxlite Apps"
        } else {
            "~/Applications/Foxlite Apps"
        };
        assert!(t.contains(place));
    }

    /// Manual check (`cargo test -- --ignored demo_bundles`): build real app
    /// bundles from a Foxlite executable into `FOXLITE_WEBAPP_DEMO_OUT`, the
    /// way the installer does (icon set from a source picture or the letter,
    /// Info.plist, config, slice, signature) — to inspect with plutil,
    /// codesign, iconutil and sips. Nothing is launched or registered.
    ///
    /// `FOXLITE_WEBAPP_DEMO_EXE`: the executable to copy;
    /// `FOXLITE_WEBAPP_DEMO_ICONS`: `:`-separated pictures, one app each
    /// (plus one with the letter fallback).
    #[test]
    #[ignore]
    fn demo_bundles() {
        let (Some(out), Some(exe)) = (
            std::env::var_os("FOXLITE_WEBAPP_DEMO_OUT"),
            std::env::var_os("FOXLITE_WEBAPP_DEMO_EXE"),
        ) else {
            panic!("set FOXLITE_WEBAPP_DEMO_OUT and FOXLITE_WEBAPP_DEMO_EXE");
        };
        let root = PathBuf::from(out);
        let exe = PathBuf::from(exe);
        let (size, mtime) = bundle::stamp(&exe).expect("source executable");
        let pictures: Vec<Option<PathBuf>> = std::env::var("FOXLITE_WEBAPP_DEMO_ICONS")
            .unwrap_or_default()
            .split(':')
            .filter(|s| !s.is_empty())
            .map(|s| Some(PathBuf::from(s)))
            .chain([None])
            .collect();
        let mut taken = Vec::new();
        for (i, pic) in pictures.iter().enumerate() {
            let (host, name) = match pic {
                Some(_) => (format!("app{i}.example.com"), format!("Demo {i}")),
                None => ("letters.example.org".to_string(), "Letter Mail".to_string()),
            };
            let start = Url::parse(&format!("https://{host}/start?x=1")).unwrap();
            let source = Source {
                exe: exe.to_string_lossy().into_owned(),
                bundle_id: "org.foxlite.app".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                size,
                mtime,
            };
            let cfg = plan_config(&start, &name, None, "", &taken, source);
            taken.push(cfg.id.clone());
            let src = pic.as_ref().map(|p| icon::Source {
                bytes: std::fs::read(p).expect("picture"),
                full_bleed: false,
            });
            let look = Look {
                name: name.clone(),
                seed: host.clone(),
                background: None,
                theme: None,
            };
            let pngs = icon::render_set_sizes(src.as_ref(), &look, &bundle::ICON_SIZES).unwrap();
            for (s, png) in &pngs {
                std::fs::create_dir_all(root.join("pngs")).unwrap();
                std::fs::write(root.join(format!("pngs/{i}-{s}.png")), png).unwrap();
            }
            let png = pngs.iter().find(|(s, _)| *s == 128).unwrap().1.clone();
            let spec = BundleSpec {
                config: cfg.clone(),
                source_exe: &exe,
                icon: bundle::icon_file(&pngs),
                png,
            };
            #[cfg(not(windows))]
            let file = bundle::bundle_file_name(&name, &[]);
            #[cfg(windows)]
            let file = bundle::folder_name(&cfg.id);
            let path = bundle::build(&root, &file, &spec).expect("build");
            println!("built {} ({})", path.display(), cfg.id);
        }
    }
}
