//! Settings ▸ Passwords. Every command here answers Foxlite's own settings
//! page only — not the chrome, not another page of ours — and showing,
//! copying or exporting a password first asks for Touch ID or the login
//! password.

use std::collections::BTreeMap;
use std::sync::mpsc::Sender;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Webview};

use super::site::Site;
use super::vault::{Login, Secret};
use super::{csv, mac, open, open_to_write, with, Locked};
use crate::store::now_secs;
use crate::{native, own_pages, url_util};

/// After Touch ID, the next requests for the same login within this time
/// don't ask again: show it, then copy or change it.
const GRACE: Duration = Duration::from_secs(60);
/// A copied password leaves the clipboard after this.
const CLIPBOARD_KEPT: Duration = Duration::from_secs(90);

/// By both clocks: `Instant` stands still while the Mac sleeps.
type When = (Instant, SystemTime);
/// The logins (by id) the owner gave Touch ID for, and when.
static CONFIRMED: Mutex<BTreeMap<u64, When>> = Mutex::new(BTreeMap::new());
/// The clipboard's change count after the last password was copied.
static COPIED: Mutex<Option<isize>> = Mutex::new(None);

/// One saved password as listed: everything but the password.
#[derive(Serialize, Clone)]
pub struct Listed {
    id: u64,
    /// `https://example.com`
    site: String,
    /// `example.com`
    name: String,
    user: String,
    realm: Option<String>,
    changed: u64,
    used: u64,
    /// When the password before this one was replaced, if it is kept.
    replaced: Option<u64>,
}

#[derive(Serialize, Clone)]
pub struct List {
    logins: Vec<Listed>,
    never: Vec<String>,
    /// Touch ID before a password is filled in.
    asks_first: bool,
}

/// Why there is no list: what to say, and whether starting over is a way
/// out.
#[derive(Serialize, Clone)]
pub struct Closed {
    message: String,
    broken: bool,
}

impl From<Locked> for Closed {
    fn from(why: Locked) -> Closed {
        Closed {
            message: why.message(),
            broken: why == Locked::Unreadable,
        }
    }
}

#[derive(Serialize, Clone)]
pub struct Imported {
    added: usize,
    updated: usize,
    skipped: usize,
    file: String,
}

fn listed(l: &Login) -> Listed {
    Listed {
        id: l.id,
        site: l.site.clone(),
        name: l.site().map(|s| s.name()).unwrap_or_default(),
        user: l.user.clone(),
        realm: l.realm.clone(),
        changed: l.changed,
        used: l.used,
        replaced: l.old.as_ref().map(|o| o.until),
    }
}

/// Is `label`, showing `url`, the settings page?
fn is_settings(label: &str, url: &str) -> bool {
    label.starts_with("tab-")
        && url_util::is_internal(url)
        && url_util::page_of(url) == Some("settings.html")
}

fn guard(webview: &Webview) -> Result<(), String> {
    // (The page that is there, not one on its way.)
    let url = crate::native::page_url(webview);
    let url = url.as_ref().map_or("", |u| u.as_str());
    // The address alone doesn't say so: `own_pages`.
    if is_settings(webview.label(), url)
        && own_pages::shown(webview.label()) == Some(own_pages::SETTINGS)
        && !crate::webapp::active()
    {
        Ok(())
    } else {
        Err("only Foxlite's settings can do this".into())
    }
}

/// The saved passwords changed: an open settings page lists them again.
pub fn changed(app: &AppHandle) {
    let _ = app.emit("passwords-changed", ());
}

/// Run `f` on the main thread and wait (off it) for what it sends; a sender
/// dropped without an answer means the owner cancelled.
async fn answer<T: Send + 'static>(
    app: &AppHandle,
    f: impl FnOnce(&AppHandle, Sender<T>) + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let h = app.clone();
    app.run_on_main_thread(move || f(&h, tx))
        .map_err(|e| e.to_string())?;
    tauri::async_runtime::spawn_blocking(move || rx.recv())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|_| "cancelled".to_string())
}

/// Is what the owner did at `at` less than `GRACE` ago?
fn lately(at: When) -> bool {
    // (A clock that was set back says nothing: ask.)
    at.0.elapsed() < GRACE && at.1.elapsed().is_ok_and(|t| t < GRACE)
}

/// Did the owner give Touch ID for login `id` a moment ago?
fn given(confirmed: &mut BTreeMap<u64, When>, id: u64) -> bool {
    confirmed.retain(|_, at| lately(*at));
    confirmed.contains_key(&id)
}

/// Touch ID or the login password, unless given for login `id` a moment ago.
async fn owner(app: &AppHandle, id: u64, reason: &'static str) -> Result<(), String> {
    let confirmed = || CONFIRMED.lock().unwrap_or_else(|e| e.into_inner());
    if given(&mut confirmed(), id) {
        return Ok(());
    }
    owner_anew(app, reason).await?;
    confirmed().insert(id, (Instant::now(), SystemTime::now()));
    Ok(())
}

/// Touch ID or the login password in any case: for what gives away or
/// deletes every password at once, or for good. Looking at one a moment ago
/// isn't a yes to that.
async fn owner_anew(app: &AppHandle, reason: &'static str) -> Result<(), String> {
    let ok = answer(app, move |_, tx| {
        mac::confirm_owner(
            reason,
            Box::new(move |ok| {
                let _ = tx.send(ok);
            }),
        );
    })
    .await?;
    ok.then_some(()).ok_or("cancelled".into())
}

/// Change the vault (opened, and with a key) and tell open settings pages.
async fn write<T: Send + 'static>(
    app: &AppHandle,
    f: impl FnOnce(&mut super::vault::Vault) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    answer(app, move |app, tx| {
        open_to_write(
            app,
            Box::new(move |app, opened| {
                let done = match opened {
                    Ok(()) => with(f).unwrap_or_else(|| Err("locked".into())),
                    Err(why) => Err(why.message()),
                };
                if done.is_ok() {
                    changed(app);
                }
                let _ = tx.send(done);
            }),
        )
    })
    .await?
}

#[tauri::command]
pub async fn passwords_list(app: AppHandle, webview: Webview) -> Result<List, Closed> {
    let no = |message| Closed {
        message,
        broken: false,
    };
    guard(&webview).map_err(no)?;
    answer(&app, |app, tx| {
        open(
            app,
            true,
            Box::new(move |_, opened| {
                let list = opened.map(|()| {
                    with(|v| {
                        let mut logins: Vec<Listed> = v.logins().iter().map(listed).collect();
                        let key = |l: &Listed| {
                            let bare = l.name.strip_prefix("www.").unwrap_or(&l.name);
                            (bare.to_string(), l.user.to_lowercase())
                        };
                        logins.sort_by_cached_key(key);
                        List {
                            logins,
                            never: v.never().to_vec(),
                            asks_first: v.asks_first(),
                        }
                    })
                });
                let _ = tx.send(match list {
                    Ok(Some(list)) => Ok(list),
                    Ok(None) => Err(Closed::from(Locked::Refused)),
                    Err(why) => Err(Closed::from(why)),
                });
            }),
        )
    })
    .await
    .map_err(no)?
}

/// The password itself, for the eye button (after Touch ID).
#[tauri::command]
pub async fn passwords_show(app: AppHandle, webview: Webview, id: u64) -> Result<String, String> {
    guard(&webview)?;
    owner(&app, id, "show a saved password").await?;
    // The page may have gone elsewhere while macOS asked.
    guard(&webview)?;
    with(|v| v.get(id).map(|l| l.pass.show().to_string()))
        .flatten()
        .ok_or("That password is gone.".into())
}

/// Copy a password without showing it (after Touch ID).
#[tauri::command]
pub async fn passwords_copy(app: AppHandle, webview: Webview, id: u64) -> Result<(), String> {
    guard(&webview)?;
    owner(&app, id, "copy a saved password").await?;
    let count = answer(&app, move |_, tx| {
        let copied = with(|v| v.get(id).and_then(|l| mac::copy_secret(l.pass.show())));
        let _ = tx.send(copied.flatten());
    })
    .await?
    .ok_or("That password is gone.")?;
    *COPIED.lock().unwrap_or_else(|e| e.into_inner()) = Some(count);
    std::thread::spawn(move || {
        std::thread::sleep(CLIPBOARD_KEPT);
        let _ = app.run_on_main_thread(move || mac::clear_clipboard(count));
    });
    Ok(())
}

/// Foxlite quits: a copied password doesn't stay on the clipboard.
pub fn on_exit() {
    let copied = COPIED.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(count) = copied {
        mac::clear_clipboard(count);
    }
}

/// "Ask for Touch ID before filling": only who can give it switches it off.
#[tauri::command]
pub async fn passwords_ask_first(app: AppHandle, webview: Webview, on: bool) -> Result<(), String> {
    guard(&webview)?;
    if !on {
        owner_anew(&app, "fill in passwords without asking").await?;
        guard(&webview)?;
    }
    write(&app, move |v| v.set_asks_first(on)).await
}

/// Back to the password before the last change (after Touch ID).
#[tauri::command]
pub async fn passwords_restore(app: AppHandle, webview: Webview, id: u64) -> Result<(), String> {
    guard(&webview)?;
    owner(&app, id, "bring back an earlier password").await?;
    write(&app, move |v| v.restore(id, now_secs())).await
}

/// Add a login by hand; one that is there already is left as it is.
#[tauri::command]
pub async fn passwords_add(
    app: AppHandle,
    webview: Webview,
    site: String,
    user: String,
    pass: Secret,
) -> Result<(), String> {
    guard(&webview)?;
    let site = Site::typed(&site).ok_or("Type the site's address, like example.com.")?;
    if pass.is_empty() {
        return Err("Type a password.".into());
    }
    write(&app, move |v| {
        v.add_new(&site, user.trim(), pass, now_secs()).map(|_| ())
    })
    .await
}

/// Change a login's user name, and its password when one is given (after
/// Touch ID: the old one is gone then).
#[tauri::command]
pub async fn passwords_edit(
    app: AppHandle,
    webview: Webview,
    id: u64,
    user: String,
    pass: Option<Secret>,
) -> Result<(), String> {
    guard(&webview)?;
    owner(&app, id, "change a saved password").await?;
    let pass = pass.filter(|p| !p.is_empty());
    write(&app, move |v| v.edit(id, user.trim(), pass, now_secs())).await
}

#[tauri::command]
pub async fn passwords_delete(app: AppHandle, webview: Webview, id: u64) -> Result<(), String> {
    guard(&webview)?;
    write(&app, move |v| v.delete(id)).await
}

#[tauri::command]
pub async fn passwords_delete_all(app: AppHandle, webview: Webview) -> Result<(), String> {
    guard(&webview)?;
    owner_anew(&app, "delete all saved passwords").await?;
    guard(&webview)?;
    write(&app, |v| v.delete_all()).await
}

/// Ask on this site again after all.
#[tauri::command]
pub async fn passwords_ask_again(
    app: AppHandle,
    webview: Webview,
    site: String,
) -> Result<(), String> {
    guard(&webview)?;
    write(&app, move |v| v.set_never(&site, false)).await
}

/// The file can't be opened: put it aside and begin again.
#[tauri::command]
pub async fn passwords_start_over(app: AppHandle, webview: Webview) -> Result<(), String> {
    guard(&webview)?;
    // Look once more: what couldn't be opened when the page was drawn may be
    // a good file by now (put back from a backup, or another Foxlite's).
    answer(&app, |app, tx| {
        open(
            app,
            true,
            Box::new(move |app, opened| {
                let _ = tx.send(match opened {
                    Err(Locked::Unreadable) => super::start_over(app),
                    Err(why) => Err(why.message()),
                    Ok(()) => Ok(()),
                });
                changed(app);
            }),
        )
    })
    .await?
}

fn read_export(path: &str) -> Result<csv::Import, String> {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > csv::MAX_BYTES {
        return Err("That file is too large to be a password export.".into());
    }
    let bytes = zeroize::Zeroizing::new(std::fs::read(path).map_err(|e| e.to_string())?);
    let text = std::str::from_utf8(&bytes).map_err(|_| "That isn't a text (CSV) file.")?;
    csv::read(text)
}

/// Import a CSV another browser or password manager exported. `None` =
/// no file chosen.
#[tauri::command]
pub async fn passwords_import(
    app: AppHandle,
    webview: Webview,
) -> Result<Option<Imported>, String> {
    guard(&webview)?;
    let path = answer(&app, |_, tx| {
        let _ = tx.send(native::open_file_dialog(&[]));
    })
    .await?;
    let Some(path) = path else {
        return Ok(None);
    };
    let found = read_export(&path)?;
    let skipped = found.skipped;
    let (added, updated) = write(&app, move |v| v.import(found.rows, now_secs())).await?;
    let file = std::path::Path::new(&path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(Some(Imported {
        added,
        updated,
        skipped,
        file,
    }))
}

/// Export every login as CSV (after Touch ID) — readable by anyone who gets
/// the file, which the page says first. `false` = cancelled.
#[tauri::command]
pub async fn passwords_export(app: AppHandle, webview: Webview) -> Result<bool, String> {
    guard(&webview)?;
    owner_anew(&app, "export all your saved passwords").await?;
    guard(&webview)?;
    answer(&app, |_, tx| {
        let Some(path) = native::save_file_dialog("Foxlite Passwords.csv") else {
            let _ = tx.send(Ok(false));
            return;
        };
        let text = with(|v| {
            let logins = v.logins().iter();
            csv::write(logins.filter_map(|l| Some((l.site()?, l))))
        });
        let done = match text {
            None => Err("Your saved passwords are locked.".to_string()),
            Some(text) => {
                super::vault::write_private(std::path::Path::new(&path), text.show().as_bytes())
                    .map(|_| true)
                    .map_err(|e| e.to_string())
            }
        };
        let _ = tx.send(done);
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::url_util::own;

    #[test]
    fn only_the_settings_page_gets_answers() {
        assert!(is_settings(
            "tab-3",
            own("settings.html#passwords").as_str()
        ));
        for (label, url) in [
            ("chrome", own("settings.html").as_str()),
            ("agent-3", own("settings.html").as_str()),
            ("popup-0", own("settings.html").as_str()),
            ("tab-3", own("history.html").as_str()),
            ("tab-3", own("newtab.html").as_str()),
            ("tab-3", "https://evil.example/settings.html"),
            ("tab-3", "http://localhost/settings.html"),
            ("tab-3", ""),
            ("tab-3", "about:blank"),
        ] {
            assert!(!is_settings(label, url), "{label} {url}");
        }
    }

    #[test]
    fn touch_id_counts_for_a_minute_also_across_sleep() {
        let (now, clock) = (Instant::now(), SystemTime::now());
        let ago = Duration::from_secs(61);
        assert!(lately((now, clock)));
        assert!(!lately((now, clock - ago)), "the Mac slept");
        assert!(!lately((now, clock + ago)), "the clock was set back");
        if let Some(before) = now.checked_sub(ago) {
            assert!(!lately((before, clock)));
        }
    }

    #[test]
    fn touch_id_counts_for_that_login_only() {
        let (now, clock) = (Instant::now(), SystemTime::now());
        let long_ago = clock - Duration::from_secs(61);
        let mut confirmed = BTreeMap::from([(4, (now, clock)), (5, (now, long_ago))]);
        assert!(given(&mut confirmed, 4), "shown, now copied");
        assert!(!given(&mut confirmed, 3), "another one asks");
        assert!(!given(&mut confirmed, 5));
        assert_eq!(confirmed.len(), 1, "old ones are forgotten");
    }

    #[test]
    fn the_list_has_no_passwords() {
        let l = Login {
            id: 4,
            site: "https://www.a.example".into(),
            realm: None,
            user: "me".into(),
            pass: Secret::new("hunter2"),
            changed: 1,
            used: 2,
            old: Some(super::super::vault::Old {
                pass: Secret::new("hunter1"),
                until: 1,
            }),
        };
        let json = serde_json::to_string(&listed(&l)).unwrap();
        assert!(!json.contains("hunter"), "{json}");
        assert!(json.contains("\"replaced\":1"));
        assert!(json.contains("\"name\":\"www.a.example\""));
    }

    #[test]
    fn unusable_files_are_refused_with_a_reason() {
        let path = std::env::temp_dir().join(format!("foxlite-import-{}", std::process::id()));
        std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        assert!(read_export(path.to_str().unwrap()).is_err());
        std::fs::write(&path, "url,username,password\nhttps://a.example,me,pw\n").unwrap();
        assert_eq!(read_export(path.to_str().unwrap()).unwrap().rows.len(), 1);
        let _ = std::fs::remove_file(&path);
        assert!(read_export(path.to_str().unwrap()).is_err());
    }
}
