//! The installed thing: a real macOS app bundle under
//! `~/Applications/Foxlite Apps/`, made of
//!
//! ```text
//! <Name>.app/Contents/
//!   Info.plist                 own name, bundle id (org.foxlite.webapp.…), icon
//!   MacOS/<exe>                Foxlite's own executable (this Mac's slice of it)
//!   Resources/AppIcon.icns     the app's icon
//!   Resources/icon.png         128 px copy for Settings ▸ Web apps
//!   Resources/webapp.json      start address, site, where Foxlite is
//!   _CodeSignature/            ad-hoc signature of the whole bundle
//! ```
//!
//! Running Foxlite's binary from inside this bundle is what gives the app
//! its own Dock icon, menu-bar name and WebKit data: macOS takes all of them
//! from the *running bundle*, and at startup Foxlite notices the
//! `webapp.json` next to its executable (`super::boot`).
//!
//! The executable is re-signed ad-hoc for the new bundle (`/usr/bin/codesign
//! --sign -`), so the bundle's signature is valid and names the app's own
//! identifier — Apple Silicon only runs signed code, and an ad-hoc signature
//! of a bundle assembled on this Mac (no quarantine flag) is all it needs.
//! With the hardened runtime, like Foxlite itself: signing again drops it
//! unless asked for, and without it any program can load code into the app.
//!
//! Everything here is file work and pure helpers; nothing registers the
//! bundle with LaunchServices or launches it (`install.rs` does that).
//!
//! On Windows an app is a folder and a shortcut (`win/apps.rs`): there the
//! functions that make, find and remove one are those.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

/// Bundle identifiers of installed web apps start with this.
pub const ID_PREFIX: &str = "org.foxlite.webapp.";

/// Name of the config file in `Contents/Resources`.
pub const CONFIG_FILE: &str = "webapp.json";

/// Icon file names in `Contents/Resources`.
pub const ICNS_FILE: &str = "AppIcon.icns";
pub const PNG_FILE: &str = "icon.png";

/// Where Foxlite's executable came from when the bundle was made — so the
/// app can notice that Foxlite was updated and refresh itself from that
/// same path (and only from there: `super::current_source`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Source {
    /// Path of the executable that was copied.
    pub exe: String,
    /// Bundle identifier of that Foxlite (its WebKit data folder name, for
    /// the shared content-blocker lists, and where links are sent). Never
    /// used to find an executable to copy: an ad-hoc signed Foxlite's id
    /// can be claimed by any app.
    pub bundle_id: String,
    /// Foxlite's version.
    pub version: String,
    /// Size and modification time of `exe` when copied.
    pub size: u64,
    pub mtime: u64,
}

/// `webapp.json`: what an app is. Written when the bundle is made (and
/// when it refreshes), never while it runs — it is sealed by the bundle's
/// signature.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    /// Bundle identifier (`org.foxlite.webapp.com.google.mail`).
    pub id: String,
    pub name: String,
    pub start_url: String,
    /// Registrable domain whose pages stay in the app (`scope.rs`).
    pub site: String,
    /// The manifest's `scope`, for reference ("" = none).
    pub manifest_scope: String,
    pub theme_color: String,
    /// Epoch seconds.
    pub installed_at: u64,
    pub source: Source,
}

impl Config {
    /// Host of the start address.
    pub fn host(&self) -> String {
        url::Url::parse(&self.start_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_default()
    }
}

// ---- names and identifiers ----------------------------------------------------

#[cfg(windows)]
pub use crate::win::apps::{
    build, folder_name, ico as icon_file, is_removable as is_removable_bundle, refresh,
    source_location_ok, ICON_SIZES,
};

/// Bundle identifier for an app starting at `host` (`mail.google.com` →
/// `org.foxlite.webapp.com.google.mail`), unique among `taken`. Only
/// letters, digits, `-` and `.` are kept.
pub fn bundle_id_for(host: &str, port: Option<u16>, taken: &[String]) -> String {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let mut labels: Vec<String> = host
        .split('.')
        .rev()
        .map(|l| {
            l.chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect::<String>()
                .trim_matches('-')
                .to_string()
        })
        .filter(|l| !l.is_empty())
        .collect();
    if let Some(p) = port {
        labels.push(format!("p{p}"));
    }
    if labels.is_empty() {
        labels.push("site".into());
    }
    let base = format!("{ID_PREFIX}{}", labels.join("."));
    if !taken.iter().any(|t| t.eq_ignore_ascii_case(&base)) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|c| !taken.iter().any(|t| t.eq_ignore_ascii_case(c)))
        .unwrap_or(base)
}

/// Is `id` one of ours (safe to build data paths from)?
pub fn is_webapp_id(id: &str) -> bool {
    id.len() > ID_PREFIX.len()
        && id.len() < 200
        && id.starts_with(ID_PREFIX)
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        && !id.contains("..")
}

/// A bundle identifier safe to hand to `open -b` (letters, digits, `-`,
/// `.`; not starting with `-`).
pub fn is_plain_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() < 200
        && !id.starts_with('-')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_')
}

/// File name of the executable inside the bundle: the app's name in ASCII
/// (Activity Monitor and crash reports show it), else "WebApp".
pub fn exe_name(name: &str) -> String {
    let s: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.'))
        .collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let s = s.trim_start_matches('.').trim().to_string();
    if s.is_empty() {
        "WebApp".into()
    } else {
        s
    }
}

/// `<name>.app`, or `<name> 2.app`, … — not colliding with `existing` names
/// (case-insensitive, like the file system).
pub fn bundle_file_name(name: &str, existing: &[String]) -> String {
    let taken = |n: &str| existing.iter().any(|e| e.eq_ignore_ascii_case(n));
    let first = format!("{name}.app");
    if !taken(&first) {
        return first;
    }
    (2..)
        .map(|n| format!("{name} {n}.app"))
        .find(|c| !taken(c))
        .unwrap_or(first)
}

// ---- Info.plist -----------------------------------------------------------------

/// XML-escape for plist strings.
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Control characters aren't allowed in XML 1.0.
            c if c.is_control() && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

/// The bundle's Info.plist. No URL schemes or document types: a web app is
/// not a browser and must never be offered as one.
pub fn info_plist(cfg: &Config, exe: &str) -> String {
    let host = cfg.host();
    let name = &cfg.name;
    let strings: [(&str, String); 14] = [
        ("CFBundleDevelopmentRegion", "en".into()),
        ("CFBundleDisplayName", name.clone()),
        ("CFBundleExecutable", exe.into()),
        ("CFBundleIconFile", "AppIcon".into()),
        ("CFBundleIdentifier", cfg.id.clone()),
        ("CFBundleInfoDictionaryVersion", "6.0".into()),
        ("CFBundleName", name.clone()),
        ("CFBundlePackageType", "APPL".into()),
        ("CFBundleShortVersionString", cfg.source.version.clone()),
        ("CFBundleVersion", cfg.source.version.clone()),
        ("LSMinimumSystemVersion", "12.0".into()),
        (
            "NSCameraUsageDescription",
            format!("{host} can use the camera when it asks and you allow it."),
        ),
        (
            "NSMicrophoneUsageDescription",
            format!("{host} can use the microphone when it asks and you allow it."),
        ),
        (
            "NSHumanReadableCopyright",
            format!("{host} as an app, made with Foxlite."),
        ),
    ];
    let location = format!("{host} can use your location when it asks and you allow it.");
    let mut x = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n",
    );
    for (k, v) in strings.iter().map(|(k, v)| (*k, v.as_str())).chain([
        ("NSLocationUsageDescription", location.as_str()),
        ("NSLocationWhenInUseUsageDescription", location.as_str()),
    ]) {
        x.push_str(&format!(
            "\t<key>{}</key>\n\t<string>{}</string>\n",
            esc(k),
            esc(v)
        ));
    }
    x.push_str("\t<key>NSHighResolutionCapable</key>\n\t<true/>\n");
    x.push_str("\t<key>NSSupportsAutomaticGraphicsSwitching</key>\n\t<true/>\n");
    x.push_str("</dict>\n</plist>\n");
    x
}

// ---- .icns --------------------------------------------------------------------

/// ICNS entry types for PNG data, by pixel size (several types share a
/// size: the "@2x" variants of the smaller point size). Not `icp6`: macOS
/// reads that one as 48 px.
const ICNS_TYPES: &[(&[u8; 4], u32)] = &[
    (b"icp4", 16),
    (b"icp5", 32),
    (b"ic11", 32),
    (b"ic12", 64),
    (b"ic07", 128),
    (b"ic08", 256),
    (b"ic13", 256),
    (b"ic09", 512),
    (b"ic14", 512),
    (b"ic10", 1024),
];

/// Pixel sizes an icon set needs.
#[cfg(not(windows))]
pub const ICON_SIZES: [u32; 7] = [16, 32, 64, 128, 256, 512, 1024];

/// Build an `.icns` file from PNGs (`(pixel size, png bytes)`); every size
/// in `ICON_SIZES` that is present gets all its ICNS types.
#[cfg_attr(windows, allow(dead_code))]
pub fn icns(pngs: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (kind, size) in ICNS_TYPES {
        if let Some((_, png)) = pngs.iter().find(|(s, _)| s == size) {
            body.extend_from_slice(*kind);
            body.extend_from_slice(&((png.len() + 8) as u32).to_be_bytes());
            body.extend_from_slice(png);
        }
    }
    let mut out = Vec::with_capacity(body.len() + 8);
    out.extend_from_slice(b"icns");
    out.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
    out.extend_from_slice(&body);
    out
}

#[cfg(not(windows))]
pub use icns as icon_file;

/// Width × height of a PNG, from its IHDR chunk. Only the unit tests and the
/// debug-build web-app self-test read it.
#[cfg(any(test, debug_assertions))]
pub fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() < 24 || &png[..8] != b"\x89PNG\r\n\x1a\n" || &png[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(png[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(png[20..24].try_into().ok()?);
    Some((w, h))
}

// ---- the executable -------------------------------------------------------------

const MH_MAGIC_64: u32 = 0xfeed_facf;
const FAT_MAGIC: u32 = 0xcafe_babe;
const FAT_MAGIC_64: u32 = 0xcafe_babf;
pub const CPU_TYPE_ARM64: u32 = 0x0100_000c;
pub const CPU_TYPE_X86_64: u32 = 0x0100_0007;

/// CPU type of the running process.
pub fn host_cpu() -> u32 {
    if cfg!(target_arch = "aarch64") {
        CPU_TYPE_ARM64
    } else {
        CPU_TYPE_X86_64
    }
}

/// The part of a Mach-O file for `cpu`: a thin binary of that CPU as is, or
/// that slice of a universal binary (each slice is a complete, separately
/// signed executable). Halves the copy for a universal build.
pub fn macho_slice(bin: &[u8], cpu: u32) -> Result<&[u8], String> {
    let be = |at: usize| -> Option<u32> {
        bin.get(at..at + 4)
            .map(|b| u32::from_be_bytes(b.try_into().unwrap_or([0; 4])))
    };
    let le = |at: usize| -> Option<u32> {
        bin.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap_or([0; 4])))
    };
    let be64 = |at: usize| -> Option<u64> {
        bin.get(at..at + 8)
            .map(|b| u64::from_be_bytes(b.try_into().unwrap_or([0; 8])))
    };
    match (be(0), le(0)) {
        (_, Some(MH_MAGIC_64)) => {
            if le(4) == Some(cpu) {
                Ok(bin)
            } else {
                Err("Foxlite's executable is for another kind of Mac".into())
            }
        }
        (Some(magic @ (FAT_MAGIC | FAT_MAGIC_64)), _) => {
            let n = be(4).ok_or("truncated executable")? as usize;
            let wide = magic == FAT_MAGIC_64;
            let entry = if wide { 32 } else { 20 };
            if n == 0 || n > 16 {
                return Err("unexpected executable layout".into());
            }
            for i in 0..n {
                let at = 8 + i * entry;
                let cputype = be(at).ok_or("truncated executable")?;
                let (offset, size) = if wide {
                    (
                        be64(at + 8).ok_or("truncated executable")? as usize,
                        be64(at + 16).ok_or("truncated executable")? as usize,
                    )
                } else {
                    (
                        be(at + 8).ok_or("truncated executable")? as usize,
                        be(at + 12).ok_or("truncated executable")? as usize,
                    )
                };
                if cputype != cpu {
                    continue;
                }
                let end = offset.checked_add(size).ok_or("bad slice")?;
                let slice = bin.get(offset..end).ok_or("truncated executable")?;
                if slice
                    .get(..4)
                    .map(|m| u32::from_le_bytes(m.try_into().unwrap_or([0; 4])))
                    != Some(MH_MAGIC_64)
                {
                    return Err("bad slice".into());
                }
                return Ok(slice);
            }
            Err("Foxlite's executable has no part for this Mac".into())
        }
        _ => Err("not a Mac executable".into()),
    }
}

/// May Foxlite's executable at `exe` be copied into a web app — at install,
/// and when an app refreshes itself from the path recorded then? Not from a
/// disk image or any other mounted volume (`/Volumes/…`: it goes away, and
/// whatever is mounted at that path next could be anything), and not from
/// a translocated copy (`…/AppTranslocation/…`: macOS runs a quarantined
/// app that hasn't been moved from a random read-only path that changes
/// every launch). The `Err` says why, for the user.
#[cfg(not(windows))]
pub fn source_location_ok(exe: &Path) -> Result<(), &'static str> {
    use std::path::Component;
    if !exe.is_absolute()
        || exe
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err("Foxlite's location is unclear");
    }
    if exe.starts_with("/Volumes") {
        return Err("Foxlite is running from a disk image or another volume");
    }
    if exe
        .components()
        .any(|c| c.as_os_str().eq_ignore_ascii_case("AppTranslocation"))
    {
        return Err("Foxlite is running from a temporary copy macOS made of it");
    }
    Ok(())
}

/// (size, modification time in epoch seconds) of a file.
pub fn stamp(path: &Path) -> Option<(u64, u64)> {
    let m = fs::metadata(path).ok()?;
    let mtime = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some((m.len(), mtime))
}

// ---- building -------------------------------------------------------------------

/// Everything a bundle is made from.
pub struct BundleSpec<'a> {
    pub config: Config,
    /// Foxlite's executable to copy.
    pub source_exe: &'a Path,
    /// The icon file's bytes (`icon_file`) and a 128 px PNG.
    pub icon: Vec<u8>,
    pub png: Vec<u8>,
}

fn err(context: &str, e: impl std::fmt::Display) -> String {
    format!("{context}: {e}")
}

/// Write `bytes` to `path` as a brand-new file (no extended attributes are
/// carried over — a copied quarantine flag would make Gatekeeper block the
/// app).
fn write_new(path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    fs::write(path, bytes).map_err(|e| err(&path.display().to_string(), e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|e| err(&path.display().to_string(), e))?;
    }
    let _ = mode;
    Ok(())
}

/// Put Foxlite's executable (this Mac's slice) at `dest`, atomically.
pub fn place_executable(source_exe: &Path, dest: &Path) -> Result<(), String> {
    let bin = fs::read(source_exe).map_err(|e| err("reading Foxlite", e))?;
    let slice = macho_slice(&bin, host_cpu())?;
    let tmp = dest.with_extension("partial");
    // A leftover from an interrupted attempt would keep its attributes.
    let _ = fs::remove_file(&tmp);
    write_new(&tmp, slice, 0o755)?;
    fs::rename(&tmp, dest).map_err(|e| err("placing the executable", e))
}

/// What Foxlite itself is signed with (`tauri.conf.json`): camera,
/// microphone and location, which the hardened runtime otherwise refuses.
const ENTITLEMENTS: &[u8] = include_bytes!("../../Entitlements.plist");

/// Sign the bundle ad-hoc, with its own identifier, and check the result.
pub fn sign(bundle: &Path, id: &str) -> Result<(), String> {
    // (codesign wants them in a file.)
    let entitlements = std::env::temp_dir().join(format!("{id}-{}.plist", std::process::id()));
    write_new(&entitlements, ENTITLEMENTS, 0o600)?;
    let out = Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-", "--identifier", id])
        .args(["--options", "runtime", "--entitlements"])
        .arg(&entitlements)
        .arg(bundle)
        .output();
    let _ = fs::remove_file(&entitlements);
    let out = out.map_err(|e| err("codesign", e))?;
    if !out.status.success() {
        return Err(format!(
            "codesign: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let verify = Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict"])
        .arg(bundle)
        .output()
        .map_err(|e| err("codesign --verify", e))?;
    if verify.status.success() {
        Ok(())
    } else {
        Err(format!(
            "the new app's signature doesn't verify: {}",
            String::from_utf8_lossy(&verify.stderr).trim()
        ))
    }
}

/// Paths inside a bundle.
pub fn contents(bundle: &Path) -> PathBuf {
    bundle.join("Contents")
}
pub fn resources(bundle: &Path) -> PathBuf {
    if cfg!(windows) {
        return bundle.to_path_buf();
    }
    contents(bundle).join("Resources")
}
pub fn config_path(bundle: &Path) -> PathBuf {
    resources(bundle).join(CONFIG_FILE)
}

/// Write `cfg` as the bundle's `webapp.json`.
pub fn write_config(bundle: &Path, cfg: &Config) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(cfg).map_err(|e| err("webapp.json", e))?;
    write_new(&config_path(bundle), &json, 0o644)
}

/// Read a bundle's `webapp.json`.
pub fn read_config(bundle: &Path) -> Option<Config> {
    let bytes = fs::read(config_path(bundle)).ok()?;
    let cfg: Config = serde_json::from_slice(&bytes).ok()?;
    is_webapp_id(&cfg.id).then_some(cfg)
}

/// Build the bundle `file_name` inside `root` (created if needed). It is
/// assembled under a hidden temporary name and renamed into place only
/// once it is complete and signed, so a half-made app is never visible.
/// Returns the bundle's path.
#[cfg(not(windows))]
pub fn build(root: &Path, file_name: &str, spec: &BundleSpec) -> Result<PathBuf, String> {
    let cfg = &spec.config;
    if !is_webapp_id(&cfg.id) {
        return Err("bad app identifier".into());
    }
    if file_name.contains('/') || !file_name.ends_with(".app") || file_name.starts_with('.') {
        return Err("bad app file name".into());
    }
    fs::create_dir_all(root).map_err(|e| err("creating the apps folder", e))?;
    let target = root.join(file_name);
    if target.exists() {
        return Err(format!("{file_name} already exists"));
    }
    let tmp = root.join(format!(".{file_name}.partial-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let result = (|| {
        let exe = exe_name(&cfg.name);
        fs::create_dir_all(contents(&tmp).join("MacOS")).map_err(|e| err("bundle", e))?;
        fs::create_dir_all(resources(&tmp)).map_err(|e| err("bundle", e))?;
        write_new(
            &contents(&tmp).join("Info.plist"),
            info_plist(cfg, &exe).as_bytes(),
            0o644,
        )?;
        write_new(&contents(&tmp).join("PkgInfo"), b"APPL????", 0o644)?;
        write_new(&resources(&tmp).join(ICNS_FILE), &spec.icon, 0o644)?;
        write_new(&resources(&tmp).join(PNG_FILE), &spec.png, 0o644)?;
        write_config(&tmp, cfg)?;
        place_executable(spec.source_exe, &contents(&tmp).join("MacOS").join(&exe))?;
        sign(&tmp, &cfg.id)?;
        fs::rename(&tmp, &target).map_err(|e| err("moving the app into place", e))
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&tmp);
    }
    result.map(|()| target)
}

/// Replace the bundle's executable with a fresh copy of Foxlite's (after a
/// Foxlite update), record the new source and re-sign. The running process
/// keeps its old (unlinked) image; the caller re-executes.
#[cfg(not(windows))]
pub fn refresh(bundle: &Path, cfg: &Config, source: Source) -> Result<(), String> {
    let exe = exe_name(&cfg.name);
    let dest = contents(bundle).join("MacOS").join(&exe);
    if !dest.exists() {
        return Err("the app's executable is missing".into());
    }
    place_executable(Path::new(&source.exe), &dest)?;
    let mut updated = cfg.clone();
    updated.source = source;
    // The version shown in About follows Foxlite's.
    let plist = contents(bundle).join("Info.plist");
    let _ = fs::remove_file(&plist);
    write_new(&plist, info_plist(&updated, &exe).as_bytes(), 0o644)?;
    let _ = fs::remove_file(config_path(bundle));
    write_config(bundle, &updated)?;
    sign(bundle, &cfg.id)
}

// ---- finding and removing -------------------------------------------------------

/// An installed app found in the apps folder.
#[derive(Clone, Debug)]
pub struct Installed {
    pub path: PathBuf,
    pub config: Config,
}

/// Every web app bundle directly in `root`.
pub fn scan(root: &Path) -> Vec<Installed> {
    let Ok(dir) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut apps: Vec<Installed> = dir
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            (cfg!(windows) || p.extension().is_some_and(|x| x == "app"))
                && !p
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('.'))
        })
        .filter_map(|path| {
            let config = read_config(&path)?;
            Some(Installed { path, config })
        })
        .collect();
    apps.sort_by_key(|a| a.config.name.to_lowercase());
    apps
}

/// Everything macOS and WebKit keep for the app with bundle id `id` under
/// `home`: our own data folder plus WebKit's site data, cookies and caches,
/// its preferences and saved window state — all keyed by the bundle id.
pub fn data_paths(home: &Path, id: &str) -> Vec<PathBuf> {
    if !is_webapp_id(id) {
        return Vec::new();
    }
    let lib = home.join("Library");
    vec![
        lib.join("Application Support").join(id),
        lib.join("WebKit").join(id),
        lib.join("HTTPStorages").join(id),
        lib.join("HTTPStorages").join(format!("{id}.binarycookies")),
        lib.join("Cookies").join(format!("{id}.binarycookies")),
        lib.join("Caches").join(id),
        lib.join("Preferences").join(format!("{id}.plist")),
        lib.join("Saved Application State")
            .join(format!("{id}.savedState")),
    ]
}

/// Our own data folder for app `id` (settings of its own: permissions, zoom,
/// window frame, downloads list).
#[cfg_attr(windows, allow(unused_variables))]
pub fn app_data_dir(home: &Path, id: &str) -> PathBuf {
    #[cfg(windows)]
    return crate::win::apps::data_dir(id);
    #[cfg(not(windows))]
    home.join("Library").join("Application Support").join(id)
}

/// Remove a file or folder; a missing one is fine.
pub fn remove_path(p: &Path) -> io::Result<()> {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(p),
        Ok(_) => fs::remove_file(p),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Is `bundle` an installed web app we may delete (a `.app` holding our
/// config, whose id matches)?
#[cfg(not(windows))]
pub fn is_removable_bundle(bundle: &Path, id: &str) -> bool {
    bundle.extension().is_some_and(|x| x == "app")
        && read_config(bundle).is_some_and(|c| c.id == id)
}

/// Uninstall: the bundle and every data path of its id. Returns the first
/// error, after trying everything.
#[cfg(not(windows))]
pub fn remove_all(bundle: Option<&Path>, home: &Path, id: &str) -> Result<(), String> {
    if !is_webapp_id(id) {
        return Err("not a web app".into());
    }
    let mut first_err = None;
    if let Some(b) = bundle {
        if is_removable_bundle(b, id) {
            if let Err(e) = remove_path(b) {
                first_err.get_or_insert(err(&b.display().to_string(), e));
            }
        }
    }
    for p in data_paths(home, id) {
        if let Err(e) = remove_path(&p) {
            first_err.get_or_insert(err(&p.display().to_string(), e));
        }
    }
    first_err.map_or(Ok(()), Err)
}

#[cfg(windows)]
pub fn remove_all(folder: Option<&Path>, _home: &Path, id: &str) -> Result<(), String> {
    crate::win::apps::remove_all(folder, id)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn sample_config() -> Config {
        Config {
            version: 1,
            id: "org.foxlite.webapp.com.example.app".into(),
            name: "Example & <Co>".into(),
            start_url: "https://app.example.com/start".into(),
            site: "example.com".into(),
            installed_at: 1,
            source: Source {
                version: "0.1.0".into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// A fresh scratch folder under the system temp dir (TMPDIR).
    pub(crate) fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "foxlite-webapp-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn bundle_ids_are_reverse_dns_and_unique() {
        assert_eq!(
            bundle_id_for("mail.google.com", None, &[]),
            "org.foxlite.webapp.com.google.mail"
        );
        assert_eq!(
            bundle_id_for("Localhost", Some(3000), &[]),
            "org.foxlite.webapp.localhost.p3000"
        );
        assert_eq!(
            bundle_id_for("xn--bcher-kva.example", None, &[]),
            "org.foxlite.webapp.example.xn--bcher-kva"
        );
        assert_eq!(bundle_id_for("..", None, &[]), "org.foxlite.webapp.site");
        let taken = vec![
            "org.foxlite.webapp.com.figma".to_string(),
            "org.foxlite.webapp.com.figma-2".to_string(),
        ];
        assert_eq!(
            bundle_id_for("figma.com", None, &taken),
            "org.foxlite.webapp.com.figma-3"
        );
        for id in [
            bundle_id_for("mail.google.com", None, &[]),
            bundle_id_for("127.0.0.1", Some(8080), &[]),
        ] {
            assert!(is_webapp_id(&id), "{id}");
        }
        assert!(!is_webapp_id("org.foxlite.app"));
        assert!(!is_webapp_id("org.foxlite.webapp."));
        assert!(!is_webapp_id("org.foxlite.webapp.a/../../x"));
        assert!(!is_webapp_id("org.foxlite.webapp.a..b"));
    }

    #[test]
    fn names_become_file_names() {
        assert_eq!(exe_name("Gmail"), "Gmail");
        assert_eq!(exe_name("日本"), "WebApp");
        assert_eq!(exe_name(" .x/y "), "xy");
        let existing = vec!["Gmail.app".to_string(), "gmail 2.app".to_string()];
        assert_eq!(bundle_file_name("Gmail", &existing), "Gmail 3.app");
        assert_eq!(bundle_file_name("Figma", &existing), "Figma.app");
    }

    #[test]
    fn info_plist_escapes_and_names_the_app() {
        let x = info_plist(&sample_config(), "Example Co");
        assert!(x.contains("<string>org.foxlite.webapp.com.example.app</string>"));
        assert!(x.contains("<string>Example &amp; &lt;Co&gt;</string>"));
        assert!(x.contains("<key>CFBundleExecutable</key>\n\t<string>Example Co</string>"));
        assert!(x.contains("<string>AppIcon</string>"));
        assert!(!x.contains("CFBundleURLTypes"), "never a browser");
        assert!(x.contains("app.example.com can use the camera"));
        assert_eq!(x.matches("<key>").count(), x.matches("</key>").count());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn info_plist_passes_plutil() {
        let dir = scratch("plist");
        let p = dir.join("Info.plist");
        fs::write(&p, info_plist(&sample_config(), "Ex")).unwrap();
        let out = Command::new("/usr/bin/plutil")
            .arg("-lint")
            .arg(&p)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        let json = Command::new("/usr/bin/plutil")
            .args(["-convert", "json", "-o", "-"])
            .arg(&p)
            .output()
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
        assert_eq!(v["CFBundleName"], "Example & <Co>");
        assert_eq!(v["NSHighResolutionCapable"], true);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn icns_layout() {
        let png = |n: u8| vec![n; 10];
        #[cfg(not(windows))]
        let set: Vec<(u32, Vec<u8>)> = ICON_SIZES.iter().map(|&s| (s, png(s as u8))).collect();
        #[cfg(windows)]
        let set: Vec<(u32, Vec<u8>)> = [16, 32, 64, 128, 256, 512, 1024]
            .map(|s| (s, png(s as u8)))
            .to_vec();
        let f = icns(&set);
        assert_eq!(&f[..4], b"icns");
        assert_eq!(
            u32::from_be_bytes(f[4..8].try_into().unwrap()) as usize,
            f.len()
        );
        // Walk the entries.
        let mut at = 8;
        let mut kinds = Vec::new();
        while at < f.len() {
            let len = u32::from_be_bytes(f[at + 4..at + 8].try_into().unwrap()) as usize;
            kinds.push(String::from_utf8_lossy(&f[at..at + 4]).to_string());
            assert_eq!(len, 18);
            at += len;
        }
        assert_eq!(at, f.len());
        assert_eq!(kinds.len(), ICNS_TYPES.len());
        assert!(kinds.contains(&"ic10".to_string()));
        // Missing sizes are just left out.
        assert_eq!(icns(&[(1024, png(1))]).len(), 8 + 18);
    }

    #[cfg(unix)]
    #[test]
    fn foxlite_is_only_copied_from_a_settled_location() {
        let ok = |p: &str| source_location_ok(Path::new(p)).is_ok();
        assert!(ok("/Applications/Foxlite.app/Contents/MacOS/foxlite"));
        assert!(ok(
            "/Users/someone/Applications/Foxlite.app/Contents/MacOS/foxlite"
        ));
        assert!(ok(
            "/Users/someone/projects/browser/src-tauri/target/debug/foxlite"
        ));
        // A disk image (or any mounted volume), a translocated copy.
        assert!(!ok("/Volumes/Foxlite/Foxlite.app/Contents/MacOS/foxlite"));
        assert!(!ok(
            "/Volumes/External SSD/Apps/Foxlite.app/Contents/MacOS/foxlite"
        ));
        assert!(!ok(
            "/private/var/folders/xy/abc/T/AppTranslocation/0A1B-2C3D/d/Foxlite.app/Contents/MacOS/foxlite"
        ));
        // Relative or with `..`: never.
        assert!(!ok("Foxlite.app/Contents/MacOS/foxlite"));
        assert!(!ok(
            "/Applications/../Volumes/X/Foxlite.app/Contents/MacOS/foxlite"
        ));
        assert!(!ok(""));
        // "/VolumesX" is not under /Volumes.
        assert!(ok("/VolumesX/Foxlite.app/Contents/MacOS/foxlite"));
    }

    #[test]
    fn png_header_size() {
        let mut h = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        h.extend_from_slice(&256u32.to_be_bytes());
        h.extend_from_slice(&128u32.to_be_bytes());
        assert_eq!(png_size(&h), Some((256, 128)));
        assert_eq!(png_size(b"nope"), None);
    }

    /// A fake universal binary: two 64-byte "slices" with Mach-O headers.
    fn fake_fat(wide: bool) -> Vec<u8> {
        let slice = |cpu: u32, fill: u8| {
            let mut s = MH_MAGIC_64.to_le_bytes().to_vec();
            s.extend_from_slice(&cpu.to_le_bytes());
            s.resize(64, fill);
            s
        };
        let a = slice(CPU_TYPE_X86_64, 0xAA);
        let b = slice(CPU_TYPE_ARM64, 0xBB);
        let mut f = Vec::new();
        f.extend_from_slice(&if wide { FAT_MAGIC_64 } else { FAT_MAGIC }.to_be_bytes());
        f.extend_from_slice(&2u32.to_be_bytes());
        let (oa, ob) = (256u64, 512u64);
        for (cpu, off) in [(CPU_TYPE_X86_64, oa), (CPU_TYPE_ARM64, ob)] {
            f.extend_from_slice(&cpu.to_be_bytes());
            f.extend_from_slice(&0u32.to_be_bytes());
            if wide {
                f.extend_from_slice(&off.to_be_bytes());
                f.extend_from_slice(&64u64.to_be_bytes());
                f.extend_from_slice(&14u32.to_be_bytes());
                f.extend_from_slice(&0u32.to_be_bytes());
            } else {
                f.extend_from_slice(&(off as u32).to_be_bytes());
                f.extend_from_slice(&64u32.to_be_bytes());
                f.extend_from_slice(&14u32.to_be_bytes());
            }
        }
        f.resize(oa as usize, 0);
        f.extend_from_slice(&a);
        f.resize(ob as usize, 0);
        f.extend_from_slice(&b);
        f
    }

    #[test]
    fn slices_come_out_of_universal_binaries() {
        for wide in [false, true] {
            let f = fake_fat(wide);
            let arm = macho_slice(&f, CPU_TYPE_ARM64).unwrap();
            assert_eq!(arm.len(), 64);
            assert_eq!(arm[63], 0xBB);
            let x86 = macho_slice(&f, CPU_TYPE_X86_64).unwrap();
            assert_eq!(x86[63], 0xAA);
            // Truncated: an error, never a panic.
            assert!(macho_slice(&f[..300], CPU_TYPE_ARM64).is_err());
        }
        let thin = &fake_fat(false)[512..];
        assert_eq!(macho_slice(thin, CPU_TYPE_ARM64).unwrap().len(), 64);
        assert!(macho_slice(thin, CPU_TYPE_X86_64).is_err());
        assert!(macho_slice(b"#!/bin/sh\n", CPU_TYPE_ARM64).is_err());
        assert!(macho_slice(&[], CPU_TYPE_ARM64).is_err());
    }

    #[test]
    fn data_paths_are_keyed_by_the_bundle_id() {
        let home = Path::new("/Users/someone");
        let p = data_paths(home, "org.foxlite.webapp.com.example");
        assert!(p.contains(&home.join("Library/WebKit/org.foxlite.webapp.com.example")));
        assert!(p.contains(
            &home.join("Library/HTTPStorages/org.foxlite.webapp.com.example.binarycookies")
        ));
        assert!(
            p.contains(&home.join("Library/Application Support/org.foxlite.webapp.com.example"))
        );
        assert!(p.iter().all(|x| x.starts_with(home.join("Library"))));
        assert!(
            p.iter().all(|x| x
                .to_string_lossy()
                .contains("org.foxlite.webapp.com.example")),
            "every path names the app"
        );
        assert!(
            data_paths(home, "org.foxlite.app").is_empty(),
            "never Foxlite's own"
        );
        assert!(data_paths(home, "../../etc").is_empty());
    }

    /// Build a real bundle from a small system binary into a scratch
    /// folder, check it is complete and its signature verifies, then
    /// uninstall it with a fake home. Never launched or registered.
    #[cfg(target_os = "macos")]
    #[test]
    fn builds_signs_scans_and_removes_a_bundle() {
        let dir = scratch("bundle");
        let root = dir.join("Foxlite Apps");
        let home = dir.join("home");
        let cfg = sample_config();
        let png = {
            let mut h = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
            h.extend_from_slice(&128u32.to_be_bytes());
            h.extend_from_slice(&128u32.to_be_bytes());
            h
        };
        let spec = BundleSpec {
            config: cfg.clone(),
            source_exe: Path::new("/usr/bin/true"),
            icon: icns(&[(128, png.clone())]),
            png,
        };
        let path = build(&root, "Example.app", &spec).expect("build");
        assert_eq!(path, root.join("Example.app"));
        let exe = path.join("Contents/MacOS").join(exe_name(&cfg.name));
        assert!(exe.exists());
        assert!(path.join("Contents/Resources/AppIcon.icns").exists());
        assert_eq!(read_config(&path).unwrap(), cfg);
        let sig = Command::new("/usr/bin/codesign")
            .args(["-dv"])
            .arg(&path)
            .output()
            .unwrap();
        let info = String::from_utf8_lossy(&sig.stderr);
        assert!(
            info.contains("Identifier=org.foxlite.webapp.com.example.app"),
            "{info}"
        );
        assert!(info.contains("Signature=adhoc"), "{info}");
        assert!(info.contains("flags=0x10002(adhoc,runtime)"), "{info}");
        let sig = Command::new("/usr/bin/codesign")
            .args(["-d", "--entitlements", "-", "--xml"])
            .arg(&path)
            .output()
            .unwrap();
        let has = String::from_utf8_lossy(&sig.stdout);
        for name in [
            "com.apple.security.device.camera",
            "com.apple.security.device.audio-input",
            "com.apple.security.personal-information.location",
        ] {
            assert!(has.contains(name), "{has}");
        }
        assert_eq!(has.matches("<key>").count(), 3, "and nothing else: {has}");
        // No leftovers, and a second build of the same name is refused.
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        assert!(build(&root, "Example.app", &spec).is_err());
        assert!(build(&root, "../escape.app", &spec).is_err());
        let found = scan(&root);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].config.id, cfg.id);
        // Data under the fake home, plus an unrelated folder that must stay.
        let data = app_data_dir(&home, &cfg.id);
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("settings.json"), "{}").unwrap();
        let cookies = home.join(format!("Library/HTTPStorages/{}.binarycookies", cfg.id));
        fs::create_dir_all(cookies.parent().unwrap()).unwrap();
        fs::write(&cookies, "x").unwrap();
        let foxlite = home.join("Library/WebKit/org.foxlite.app");
        fs::create_dir_all(&foxlite).unwrap();
        remove_all(Some(&path), &home, &cfg.id).unwrap();
        assert!(!path.exists() && !data.exists() && !cookies.exists());
        assert!(foxlite.exists(), "Foxlite's own data is never touched");
        assert!(scan(&root).is_empty());
        let _ = fs::remove_dir_all(dir);
    }
}
