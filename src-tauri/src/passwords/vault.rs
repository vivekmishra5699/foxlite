//! The saved passwords and the encrypted file they live in.
//!
//! `passwords.enc` in Foxlite's data folder is one sealed blob — sites and
//! user names are as private as the passwords — under a random 256-bit key
//! that only exists in the macOS Keychain (`mac.rs`):
//!
//! ```text
//! "FXPW" 0x02 | 8-byte key id | 24-byte nonce | XChaCha20-Poly1305(JSON) + tag
//! ```
//!
//! A new random nonce every time it is written; the header is authenticated
//! too. A file that can't be opened (wrong key, damaged) is never
//! overwritten: `open` fails and stays failed until the owner decides.
//!
//! The key id names the Keychain item. A new file always gets a new key
//! under a new id (`begin`), never one that is already there: any program
//! can put an item into the Keychain, wait for Foxlite to seal the owner's
//! passwords with it, and read them.
//!
//! What this doesn't stop: a program running as the owner can write a whole
//! `passwords.enc` as well as the Keychain item for it, or put an older copy
//! of the real file back (with the passwords and the Touch ID switch of that
//! day). Before Foxlite gets to use somebody else's Keychain item macOS asks
//! the owner; telling such an item apart from our own takes a Developer ID.
//! Changing the key now and then would only narrow it, and make every backup
//! of the file worthless.
//!
//! Two Foxlites can run at once (`open -n`, a copy on a disk image). Every
//! change therefore takes its turn (a lock on `passwords.lock`), first reads
//! the file again if its nonce isn't the one this process knows, and only
//! then changes and writes it — neither loses what the other saved.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use super::generate;
use super::site::{Fit, Site};

/// The file's name in the data folder. Development builds have a Keychain
/// item of their own (`mac.rs`), so a file of their own too.
pub const FILE: &str = if cfg!(debug_assertions) {
    "passwords-dev.enc"
} else {
    "passwords.enc"
};
const MAGIC: &[u8; 5] = b"FXPW\x02";
const ID: usize = 8;
const NONCE: usize = 24;
/// What is in front of the sealed part.
const HEAD: usize = MAGIC.len() + ID + NONCE;
/// How long to wait for another Foxlite's turn to end.
const TURN: Duration = Duration::from_secs(2);

/// The key of the file (wiped from memory when dropped).
pub type Key = Zeroizing<[u8; 32]>;

/// Which Keychain item a file's key is in. Not a secret.
pub type KeyId = [u8; ID];

/// Why there is no key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    /// The Keychain has none.
    Missing,
    /// The owner said no, or the Keychain is locked (OSStatus).
    Refused(i32),
}

/// Text that is wiped from memory when dropped and never shows up in logs.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: &str) -> Secret {
        Secret(s.to_string())
    }
    /// The text itself. Every use is a place to think about.
    pub fn show(&self) -> &str {
        &self.0
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// Append without leaving a copy behind when the buffer has to grow.
    pub fn push(&mut self, s: &str) {
        if self.0.capacity() < self.0.len() + s.len() {
            let mut bigger = String::with_capacity((self.0.len() + s.len()).max(64) * 2);
            bigger.push_str(&self.0);
            self.0.zeroize();
            self.0 = bigger;
        }
        self.0.push_str(s);
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[secret]")
    }
}

/// One saved password.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Login {
    pub id: u64,
    /// The origin it belongs to (`Site::origin`).
    pub site: String,
    /// A browser login prompt's realm (`http_auth`); `None` = a web form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realm: Option<String>,
    pub user: String,
    pub pass: Secret,
    /// Unix seconds: password set, last filled in.
    #[serde(default)]
    pub changed: u64,
    #[serde(default)]
    pub used: u64,
    /// The password before the last change, in case that was a mistake.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old: Option<Old>,
}

/// A replaced password.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Old {
    pub pass: Secret,
    /// Unix seconds: when it was replaced.
    pub until: u64,
}

impl Login {
    pub fn site(&self) -> Option<Site> {
        Site::parse(&self.site)
    }

    fn used_on(&mut self, page: &Site, now: u64) {
        self.used = now;
        // Saved over http once, used over https now: the password must not
        // go back to unencrypted pages.
        if self.site().and_then(|s| s.fits(page)) == Some(Fit::Upgraded) {
            self.site = page.origin();
        }
    }

    /// Another password from now on; the one it had is kept as `old`.
    fn set_pass(&mut self, pass: Secret, now: u64) {
        if self.pass != pass {
            let was = std::mem::replace(&mut self.pass, pass);
            self.old = (!was.is_empty()).then_some(Old {
                pass: was,
                until: now,
            });
        }
        self.changed = now;
    }
}

#[derive(Serialize, Deserialize, Default, Clone)]
struct Contents {
    #[serde(default)]
    logins: Vec<Login>,
    /// Origins never to ask about.
    #[serde(default)]
    never: Vec<String>,
    /// The next login's id: one is never used twice.
    #[serde(default)]
    next: u64,
    /// Fill in without asking for Touch ID first. Only the owner switches
    /// that on (`commands::passwords_ask_first`), so it is kept in here and
    /// not in settings.json, which anyone at this Mac could edit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    unasked: bool,
}

/// Why the file couldn't be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenError {
    /// There is no key for it, or the file is damaged.
    Unreadable,
    /// macOS didn't hand out the key (OSStatus).
    Refused(i32),
    Io(String),
}

impl From<KeyError> for OpenError {
    fn from(why: KeyError) -> OpenError {
        match why {
            KeyError::Missing => OpenError::Unreadable,
            KeyError::Refused(status) => OpenError::Refused(status),
        }
    }
}

/// What saving a login would do.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Change {
    /// Already saved just like this (its id).
    Known(u64),
    /// Another password for this login (its id).
    Update(u64),
    /// Saved without a user name so far (a strong password Foxlite made up
    /// on the sign-up page): this is its name.
    Name(u64),
    New,
}

/// The open file.
pub struct Vault {
    path: PathBuf,
    /// `None` until the first save when there is no file yet.
    key: Option<(KeyId, Key)>,
    data: Contents,
    /// The start of the file `data` came from (its nonce tells every write
    /// from the last); `None` = there was no file.
    stamp: Option<Vec<u8>>,
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Vault({} logins)", self.data.logins.len())
    }
}

fn seal(id: &KeyId, key: &Key, plain: &[u8]) -> Result<Vec<u8>, String> {
    let mut nonce = [0u8; NONCE];
    generate::random(&mut nonce)?;
    let mut head = Vec::with_capacity(HEAD);
    head.extend_from_slice(MAGIC);
    head.extend_from_slice(id);
    let sealed = XChaCha20Poly1305::new((&**key).into())
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plain,
                aad: &head,
            },
        )
        .map_err(|_| "encryption failed".to_string())?;
    let mut out = head;
    out.reserve_exact(NONCE + sealed.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&sealed);
    Ok(out)
}

/// The id of the key a file (or its start) was sealed with.
fn key_id(bytes: &[u8]) -> Option<KeyId> {
    let rest = bytes.strip_prefix(MAGIC.as_slice())?;
    rest.first_chunk::<ID>().copied()
}

fn unseal(key: &Key, bytes: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    if bytes.len() < HEAD {
        return None;
    }
    let (head, sealed) = bytes.split_at(HEAD);
    let (head, nonce) = head.split_at(MAGIC.len() + ID);
    XChaCha20Poly1305::new((&**key).into())
        .decrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: sealed,
                aad: head,
            },
        )
        .ok()
        .map(Zeroizing::new)
}

/// Write `bytes` readable by this user only, whole or not at all.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let written = options
        .open(&tmp)
        .and_then(|mut f| f.write_all(bytes).and_then(|_| f.sync_all()))
        .and_then(|_| fs::rename(&tmp, path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// The part of a file that is different after every write.
fn stamp_of(bytes: &[u8]) -> Vec<u8> {
    bytes[..bytes.len().min(HEAD)].to_vec()
}

/// The stamp of the file at `path`; `None` = there is none.
fn stamp_at(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read;
    let file = match fs::File::open(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        file => file?,
    };
    let mut start = Vec::new();
    file.take(HEAD as u64).read_to_end(&mut start)?;
    Ok(Some(start))
}

/// Wait for our turn to change the file beside `path`; it ends when the
/// result is dropped (or Foxlite dies).
fn take_turn(path: &Path) -> Result<Option<fs::File>, String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(path.with_extension("lock"))
        .map_err(|e| e.to_string())?;
    let since = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(fs::TryLockError::WouldBlock) if since.elapsed() < TURN => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(fs::TryLockError::WouldBlock) => {
                return Err("another running Foxlite is using them".into())
            }
            // A disk without locks: the stamp still tells.
            Err(fs::TryLockError::Error(_)) => return Ok(None),
        }
    }
}

impl Contents {
    fn get(&mut self, id: u64) -> Result<&mut Login, String> {
        self.logins
            .iter_mut()
            .find(|l| l.id == id)
            .ok_or("That password is gone.".into())
    }

    /// Every login that fits `page`: best fit first, then the most recently
    /// used.
    fn fitting(&self, page: &Site, realm: Option<&str>) -> Vec<&Login> {
        let mut found: Vec<(Fit, &Login)> = self
            .logins
            .iter()
            .filter(|l| l.realm.as_deref() == realm)
            .filter_map(|l| Some((l.site()?.fits(page)?, l)))
            .collect();
        found.sort_by(|(a, x), (b, y)| {
            a.cmp(b)
                .then(y.used.max(y.changed).cmp(&x.used.max(x.changed)))
                .then(x.user.cmp(&y.user))
        });
        found.into_iter().map(|(_, l)| l).collect()
    }

    /// The first login of `found` for each user name.
    fn each_user_once(found: Vec<&Login>) -> Vec<&Login> {
        let mut out: Vec<&Login> = Vec::new();
        for l in found {
            if !out.iter().any(|o| o.user == l.user) {
                out.push(l);
            }
        }
        out
    }

    fn matching(&self, page: &Site, realm: Option<&str>) -> Vec<&Login> {
        Self::each_user_once(self.fitting(page, realm))
    }

    /// `Vault::compare`.
    fn compare(&self, page: &Site, realm: Option<&str>, user: &str, pass: &str) -> Change {
        let nameless = |l: &&Login| l.user.is_empty() && l.pass.show() == pass;
        let all = self.fitting(page, realm);
        let made = all.iter().copied().find(nameless);
        let here = Self::each_user_once(all.into_iter().filter(|l| !nameless(l)).collect());
        let same = if user.is_empty() {
            // The form didn't say whose: the site's one login, if there is
            // just one — not a password left over from an abandoned form.
            let named: Vec<&Login> = here
                .iter()
                .copied()
                .filter(|l| !l.user.is_empty())
                .collect();
            match (named.as_slice(), here.as_slice()) {
                ([only], _) | ([], [only]) => Some(*only),
                _ => None,
            }
        } else {
            here.iter()
                .find(|l| l.user.to_lowercase() == user.to_lowercase())
                .copied()
        };
        match (same, made) {
            (Some(l), _) if l.pass.show() == pass => Change::Known(l.id),
            (Some(l), _) => Change::Update(l.id),
            (None, Some(l)) if user.is_empty() => Change::Known(l.id),
            (None, Some(l)) => Change::Name(l.id),
            (None, None) => Change::New,
        }
    }

    fn add(
        &mut self,
        site: String,
        realm: Option<&str>,
        user: &str,
        pass: Secret,
        now: u64,
    ) -> u64 {
        let id = self.next.max(1);
        self.next = id + 1;
        self.logins.push(Login {
            id,
            site,
            realm: realm.map(str::to_string),
            user: user.to_string(),
            pass,
            changed: now,
            used: 0,
            old: None,
        });
        id
    }
}

impl Vault {
    /// Nothing saved yet: no file, and no key needed to look at it.
    pub fn empty(path: PathBuf) -> Vault {
        Vault {
            path,
            key: None,
            data: Contents::default(),
            stamp: None,
        }
    }

    /// Open the file at `path` with the key `read` finds for it.
    pub fn open(
        path: PathBuf,
        read: impl FnOnce(&KeyId) -> Result<Key, KeyError>,
    ) -> Result<Vault, OpenError> {
        let bytes = fs::read(&path).map_err(|e| OpenError::Io(e.to_string()))?;
        let id = key_id(&bytes).ok_or(OpenError::Unreadable)?;
        let key = read(&id)?;
        let plain = unseal(&key, &bytes).ok_or(OpenError::Unreadable)?;
        let mut data: Contents =
            serde_json::from_slice(&plain).map_err(|_| OpenError::Unreadable)?;
        // (Files from before `next` was kept.)
        let highest = data.logins.iter().map(|l| l.id).max().unwrap_or(0);
        data.next = data.next.max(highest + 1);
        Ok(Vault {
            path,
            key: Some((id, key)),
            data,
            stamp: Some(stamp_of(&bytes)),
        })
    }

    /// The first save: an empty file, with a key `make` makes for it under
    /// an id nobody has seen before — or the file another Foxlite has made
    /// meanwhile.
    pub fn begin(
        path: PathBuf,
        read: impl FnOnce(&KeyId) -> Result<Key, KeyError>,
        make: impl FnOnce(&KeyId) -> Result<Key, KeyError>,
    ) -> Result<Vault, OpenError> {
        let _turn = take_turn(&path).map_err(OpenError::Io)?;
        if stamp_at(&path)
            .map_err(|e| OpenError::Io(e.to_string()))?
            .is_some()
        {
            return Vault::open(path, read);
        }
        let mut id: KeyId = [0; ID];
        generate::random(&mut id).map_err(OpenError::Io)?;
        let key = make(&id)?;
        // The Keychain adds an item to one place and looks for it in others:
        // only a key that can be found again is one to seal passwords with.
        if read(&id)? != key {
            return Err(OpenError::Refused(0));
        }
        let mut vault = Vault {
            key: Some((id, key)),
            ..Vault::empty(path)
        };
        vault.write().map_err(OpenError::Io)?;
        Ok(vault)
    }

    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }

    /// Is there a file by now that needs another key than this one's?
    /// (Another running Foxlite made it, or started over.)
    pub fn outdated(&self) -> bool {
        let there = stamp_at(&self.path).ok().flatten();
        let there = there.and_then(|start| key_id(&start));
        there.is_some_and(|id| self.key.as_ref().is_none_or(|(mine, _)| *mine != id))
    }

    /// Take over what another running Foxlite wrote since. Costs a look at
    /// the file's first bytes when nothing changed.
    pub fn catch_up(&mut self) -> Result<(), String> {
        let now = stamp_at(&self.path).map_err(|e| e.to_string())?;
        // (A file that is gone is written again from here.)
        if now.is_none() || now == self.stamp {
            return Ok(());
        }
        let (mine, key) = self.key.clone().ok_or("the passwords key is missing")?;
        let same = |id: &KeyId| (*id == mine).then_some(key).ok_or(KeyError::Missing);
        let new = Vault::open(self.path.clone(), same)
            .map_err(|_| "another Foxlite changed them, and they can't be read now")?;
        self.data = new.data;
        self.stamp = new.stamp;
        Ok(())
    }

    fn write(&mut self) -> Result<(), String> {
        let (id, key) = self.key.as_ref().ok_or("the passwords key is missing")?;
        // Room for all of it at once: a buffer that grows leaves pieces of
        // the passwords behind in memory.
        let text = |l: &Login| {
            let old = l.old.as_ref().map_or(0, |o| o.pass.show().len());
            let realm = l.realm.as_ref().map_or(0, String::len);
            l.site.len() + l.user.len() + l.pass.show().len() + old + realm
        };
        let logins: usize = self.data.logins.iter().map(|l| 200 + 6 * text(l)).sum();
        let never: usize = self.data.never.iter().map(|o| 8 + 6 * o.len()).sum();
        let mut plain = Zeroizing::new(Vec::with_capacity(100 + logins + never));
        serde_json::to_writer(&mut *plain, &self.data).map_err(|e| e.to_string())?;
        let sealed = seal(id, key, &plain)?;
        write_private(&self.path, &sealed).map_err(|e| e.to_string())?;
        self.stamp = Some(stamp_of(&sealed));
        Ok(())
    }

    /// Change the contents — as they are on disk — and write them. When
    /// anything fails the change is undone, so what is shown is what is on
    /// disk.
    fn change<T>(
        &mut self,
        change: impl FnOnce(&mut Contents) -> Result<T, String>,
    ) -> Result<T, String> {
        let _turn = take_turn(&self.path)?;
        self.catch_up()?;
        let before = self.data.clone();
        let done = change(&mut self.data).and_then(|out| self.write().map(|()| out));
        if done.is_err() {
            self.data = before;
        }
        done
    }

    pub fn logins(&self) -> &[Login] {
        &self.data.logins
    }

    pub fn get(&self, id: u64) -> Option<&Login> {
        self.data.logins.iter().find(|l| l.id == id)
    }

    /// The form logins that may be offered on `page`: best fit first, then
    /// the most recently used; each user name once.
    pub fn for_page(&self, page: &Site) -> Vec<&Login> {
        self.data.matching(page, None)
    }

    /// The login of a browser prompt: same origin rules, same realm.
    pub fn for_realm(&self, page: &Site, realm: &str) -> Option<&Login> {
        self.data.matching(page, Some(realm)).into_iter().next()
    }

    /// What saving `user` / `pass` for `page` would change. A password
    /// change form names no user: with one login for the site it is that
    /// one's.
    pub fn compare(&self, page: &Site, realm: Option<&str>, user: &str, pass: &str) -> Change {
        self.data.compare(page, realm, user, pass)
    }

    /// Save a login (new, or a new password for the one it replaces).
    /// Returns its id.
    pub fn save(
        &mut self,
        page: &Site,
        realm: Option<&str>,
        user: &str,
        pass: Secret,
        now: u64,
    ) -> Result<u64, String> {
        self.change(|d| {
            let id = match d.compare(page, realm, user, pass.show()) {
                Change::Known(id) => id,
                Change::Name(id) => {
                    d.get(id)?.user = user.to_string();
                    id
                }
                Change::Update(id) => {
                    // The same password saved without a name, while it was
                    // being made up: that was this login's.
                    let made: Vec<u64> = d
                        .fitting(page, realm)
                        .iter()
                        .filter(|l| l.id != id && l.user.is_empty() && l.pass == pass)
                        .map(|l| l.id)
                        .collect();
                    d.logins.retain(|l| !made.contains(&l.id));
                    d.get(id)?.set_pass(pass, now);
                    id
                }
                Change::New => return Ok(d.add(page.origin(), realm, user, pass, now)),
            };
            d.get(id)?.used_on(page, now);
            Ok(id)
        })
    }

    /// A password Foxlite made up for `page`, before the page gets it: its
    /// user name comes later (`Change::Name`). It takes the place of
    /// `instead`, the one made up for the same form before, if that still
    /// has no name. Returns its id and whether it replaced that one.
    pub fn add_made(
        &mut self,
        page: &Site,
        pass: Secret,
        instead: Option<u64>,
        now: u64,
    ) -> Result<(u64, bool), String> {
        self.change(|d| {
            let site = page.origin();
            let before = d.logins.iter_mut().find(|l| {
                Some(l.id) == instead && l.user.is_empty() && l.realm.is_none() && l.site == site
            });
            if let Some(l) = before {
                l.set_pass(pass, now);
                return Ok((l.id, true));
            }
            Ok((d.add(site, None, "", pass, now), false))
        })
    }

    /// Settings ▸ Add: a login that isn't there yet — never a change of one
    /// that is.
    pub fn add_new(
        &mut self,
        page: &Site,
        user: &str,
        pass: Secret,
        now: u64,
    ) -> Result<u64, String> {
        self.change(|d| {
            let taken = d
                .matching(page, None)
                .iter()
                .any(|l| l.user.to_lowercase() == user.to_lowercase());
            if taken {
                return Err(if user.is_empty() {
                    "There is already a password without a user name for this site.".into()
                } else {
                    format!("There is already a password for “{user}” on this site: edit that one.")
                });
            }
            Ok(d.add(page.origin(), None, user, pass, now))
        })
    }

    /// Settings: change a login's user name and / or password.
    pub fn edit(
        &mut self,
        id: u64,
        user: &str,
        pass: Option<Secret>,
        now: u64,
    ) -> Result<(), String> {
        self.change(|d| {
            let this = d.get(id)?;
            let (site, realm) = (this.site.clone(), this.realm.clone());
            // (Several without a name are fine: they are told apart later.)
            let taken = d
                .logins
                .iter()
                .any(|l| l.id != id && l.site == site && l.realm == realm && l.user == user);
            if taken && !user.is_empty() {
                return Err(
                    "There is already a password for that user name on this site.".to_string(),
                );
            }
            let l = d.get(id)?;
            l.user = user.to_string();
            if let Some(pass) = pass {
                l.set_pass(pass, now);
            }
            Ok(())
        })
    }

    /// Settings: back to the password before the last change (which is then
    /// the one kept, so this can be undone too).
    pub fn restore(&mut self, id: u64, now: u64) -> Result<(), String> {
        self.change(|d| {
            let l = d.get(id)?;
            let old = l.old.take().ok_or("There is no earlier password.")?;
            l.set_pass(old.pass, now);
            Ok(())
        })
    }

    /// Import: many at once, one write. Returns (added, updated).
    pub fn import(
        &mut self,
        rows: Vec<super::csv::Row>,
        now: u64,
    ) -> Result<(usize, usize), String> {
        // Compared exactly (site, realm and user; without a user name, the
        // password), so importing never merges two logins the other browser
        // kept apart.
        self.change(|d| {
            let (mut added, mut updated) = (0, 0);
            // Logins this import has changed or added: the file can name one
            // twice, and `old` is for the password from before the import.
            let mut touched = std::collections::HashSet::new();
            type Whose = (String, Option<String>, String);
            let mut index: std::collections::HashMap<Whose, usize> = d
                .logins
                .iter()
                .enumerate()
                .filter(|(_, l)| !l.user.is_empty())
                .map(|(i, l)| ((l.site.clone(), l.realm.clone(), l.user.clone()), i))
                .collect();
            for row in rows {
                let whose = (row.site.origin(), row.realm, row.user);
                if whose.2.is_empty() {
                    let known = d.logins.iter().any(|l| {
                        l.user.is_empty()
                            && l.site == whose.0
                            && l.realm == whose.1
                            && l.pass == row.pass
                    });
                    if !known {
                        d.add(whose.0, whose.1.as_deref(), "", row.pass, now);
                        added += 1;
                    }
                    continue;
                }
                match index.get(&whose) {
                    Some(&i) if d.logins[i].pass == row.pass => {}
                    Some(&i) if !touched.insert(i) => d.logins[i].pass = row.pass,
                    Some(&i) => {
                        d.logins[i].set_pass(row.pass, now);
                        updated += 1;
                    }
                    None => {
                        let (site, realm, user) = whose.clone();
                        index.insert(whose, d.logins.len());
                        d.add(site, realm.as_deref(), &user, row.pass, now);
                        added += 1;
                    }
                }
            }
            Ok((added, updated))
        })
    }

    /// Filled in or sent on `page` just now: it comes first next time.
    pub fn used(&mut self, id: u64, page: &Site, now: u64) -> Result<(), String> {
        self.change(|d| {
            d.get(id)?.used_on(page, now);
            Ok(())
        })
    }

    pub fn delete(&mut self, id: u64) -> Result<(), String> {
        self.change(|d| {
            d.logins.retain(|l| l.id != id);
            Ok(())
        })
    }

    pub fn delete_all(&mut self) -> Result<(), String> {
        self.change(|d| {
            d.logins.clear();
            Ok(())
        })
    }

    /// Must the owner give Touch ID before a password is filled in?
    pub fn asks_first(&self) -> bool {
        !self.data.unasked
    }

    pub fn set_asks_first(&mut self, asks: bool) -> Result<(), String> {
        self.change(|d| {
            d.unasked = !asks;
            Ok(())
        })
    }

    pub fn never(&self) -> &[String] {
        &self.data.never
    }

    pub fn is_never(&self, page: &Site) -> bool {
        self.data.never.contains(&page.origin())
    }

    pub fn set_never(&mut self, origin: &str, never: bool) -> Result<(), String> {
        self.change(|d| {
            d.never.retain(|o| o != origin);
            if never {
                d.never.push(origin.to_string());
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("foxlite-vault-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn key(n: u8) -> Key {
        Zeroizing::new([n; 32])
    }

    fn site(s: &str) -> Site {
        Site::parse(s).unwrap()
    }

    fn vault(name: &str) -> (PathBuf, Vault) {
        let path = dir(name).join(FILE);
        let v = begin(&path);
        (path, v)
    }

    /// The first save in a Foxlite whose Keychain gives key 7.
    fn begin(path: &Path) -> Vault {
        Vault::begin(path.into(), |_| Ok(key(7)), |_| Ok(key(7))).unwrap()
    }

    fn open(path: &Path, n: u8) -> Result<Vault, OpenError> {
        Vault::open(path.into(), |_| Ok(key(n)))
    }

    #[test]
    fn what_is_saved_comes_back_and_nothing_is_readable_on_disk() {
        let (path, mut v) = vault("roundtrip");
        let page = site("https://bank.example");
        v.save(&page, None, "vera", Secret::new("hunter2-hunter2"), 10)
            .unwrap();
        v.set_never("https://never.example", true).unwrap();
        let raw = fs::read(&path).unwrap();
        for word in ["bank", "vera", "hunter2", "never", "logins"] {
            assert!(
                !raw.windows(word.len()).any(|w| w == word.as_bytes()),
                "{word} is readable"
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let v = open(&path, 7).unwrap();
        let found = v.for_page(&page);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].user.as_str(), found[0].pass.show()),
            ("vera", "hunter2-hunter2")
        );
        assert!(v.is_never(&site("https://never.example")));
    }

    #[test]
    fn every_write_has_its_own_nonce() {
        let (path, mut v) = vault("nonce");
        v.set_never("https://a.example", true).unwrap();
        let one = fs::read(&path).unwrap();
        v.set_never("https://a.example", true).unwrap();
        let two = fs::read(&path).unwrap();
        assert_eq!(one[..13], two[..13]);
        assert_ne!(one[13..37], two[13..37]);
        assert_ne!(one[37..], two[37..]);
    }

    #[test]
    fn a_wrong_key_or_damaged_file_is_refused_and_left_alone() {
        let (path, mut v) = vault("damaged");
        v.save(&site("https://a.example"), None, "me", Secret::new("pw"), 1)
            .unwrap();
        let good = fs::read(&path).unwrap();
        assert_eq!(open(&path, 8).unwrap_err(), OpenError::Unreadable);
        let none = Vault::open(path.clone(), |_| Err(KeyError::Missing));
        assert_eq!(none.unwrap_err(), OpenError::Unreadable);
        let no = Vault::open(path.clone(), |_| Err(KeyError::Refused(-128)));
        assert_eq!(no.unwrap_err(), OpenError::Refused(-128));
        for i in [0, 4, 5, 12, 13, 36, 37, good.len() - 1] {
            let mut bad = good.clone();
            bad[i] ^= 1;
            fs::write(&path, &bad).unwrap();
            assert!(open(&path, 7).is_err(), "byte {i}");
            assert_eq!(fs::read(&path).unwrap(), bad, "opening never writes");
        }
        for cut in [0, 3, 5, 12, 13, 20, 37, good.len() - 1] {
            fs::write(&path, &good[..cut]).unwrap();
            assert!(open(&path, 7).is_err(), "cut at {cut}");
        }
    }

    /// A program that puts its own key into the Keychain first, or in place
    /// of the real one, never gets a file it can read.
    #[test]
    fn a_new_file_never_takes_a_key_that_was_there() {
        use std::cell::Cell;
        let made = Cell::new([0; ID]);
        let start = |path: &Path| {
            // (Only asked for the one just made.)
            let planted = |id: &KeyId| {
                assert_eq!(*id, made.get(), "looked for a key to use");
                Ok(key(7))
            };
            let make = |id: &KeyId| {
                assert_ne!(*id, [0; ID]);
                assert_ne!(*id, made.replace(*id), "an id of its own");
                Ok(key(7))
            };
            Vault::begin(path.into(), planted, make).unwrap()
        };
        let path = dir("planted").join(FILE);
        let mut v = start(&path);
        v.save(&site("https://a.example"), None, "me", Secret::new("pw"), 1)
            .unwrap();
        // The file asks for just that one, and says so if it is another.
        let ask = |id: &KeyId| {
            assert_eq!(*id, made.get());
            Ok(key(9))
        };
        assert_eq!(
            Vault::open(path.clone(), ask).unwrap_err(),
            OpenError::Unreadable
        );
        // Starting over: another id, another key.
        fs::rename(&path, path.with_extension("aside")).unwrap();
        start(&path);
        assert!(v.outdated() && v.catch_up().is_err());
        assert!(v.set_never("https://a.example", true).is_err());
        // The name can't be changed to another key's.
        let mut bytes = fs::read(&path).unwrap();
        bytes[5..13].copy_from_slice(&[3; ID]);
        fs::write(&path, bytes).unwrap();
        assert_eq!(open(&path, 7).unwrap_err(), OpenError::Unreadable);
    }

    #[test]
    fn only_the_sealed_file_says_that_filling_need_not_ask() {
        let (path, mut v) = vault("ask");
        assert!(v.asks_first() && Vault::empty(path.clone()).asks_first());
        v.set_asks_first(false).unwrap();
        assert!(!open(&path, 7).unwrap().asks_first());
        v.delete_all().unwrap();
        v.set_asks_first(true).unwrap();
        assert!(open(&path, 7).unwrap().asks_first());
    }

    #[test]
    fn a_failed_write_changes_nothing() {
        let d = dir("readonly");
        // The "folder" is a file: writing must fail.
        fs::write(d.join("x"), b"").unwrap();
        let begun = Vault::begin(d.join("x").join(FILE), |_| Ok(key(1)), |_| Ok(key(1)));
        assert!(matches!(begun, Err(OpenError::Io(_))));
        let mut v = begin(&d.join("y").join(FILE));
        fs::remove_dir_all(d.join("y")).unwrap();
        fs::write(d.join("y"), b"").unwrap();
        assert!(v
            .save(&site("https://a.example"), None, "me", Secret::new("pw"), 1)
            .is_err());
        assert!(v.logins().is_empty());
        // And without a key nothing is ever written.
        let mut v = Vault::empty(d.join(FILE));
        assert!(v.set_never("https://a.example", true).is_err());
        assert!(!d.join(FILE).exists());
    }

    #[test]
    fn saving_again_updates_instead_of_piling_up() {
        let (_, mut v) = vault("update");
        let page = site("https://www.a.example");
        let id = v.save(&page, None, "Me", Secret::new("one"), 1).unwrap();
        // The same login on the bare domain, in other letter case.
        let bare = site("https://a.example");
        assert_eq!(v.compare(&bare, None, "me", "one"), Change::Known(id));
        assert_eq!(v.compare(&bare, None, "me", "two"), Change::Update(id));
        assert_eq!(v.compare(&bare, None, "you", "one"), Change::New);
        assert_eq!(
            v.save(&bare, None, "me", Secret::new("two"), 2).unwrap(),
            id
        );
        assert_eq!(v.logins().len(), 1);
        assert_eq!(v.logins()[0].pass.show(), "two");
        // A change-password form without a user name: the only login.
        assert_eq!(v.compare(&bare, None, "", "three"), Change::Update(id));
        v.save(&bare, None, "you", Secret::new("x"), 3).unwrap();
        assert_eq!(v.compare(&bare, None, "", "three"), Change::New);
    }

    #[test]
    fn offered_best_fit_and_latest_first_each_user_once() {
        let (_, mut v) = vault("order");
        let https = site("https://a.example");
        v.save(&site("http://a.example"), None, "old", Secret::new("1"), 1)
            .unwrap();
        let b = v.save(&https, None, "b", Secret::new("2"), 2).unwrap();
        v.save(&https, None, "c", Secret::new("3"), 3).unwrap();
        let users = |v: &Vault, s: &str| -> Vec<String> {
            v.for_page(&site(s))
                .iter()
                .map(|l| l.user.clone())
                .collect()
        };
        assert_eq!(users(&v, "https://a.example"), ["c", "b", "old"]);
        v.used(b, &https, 9).unwrap();
        assert_eq!(users(&v, "https://a.example"), ["b", "c", "old"]);
        assert_eq!(users(&v, "http://a.example"), ["old"]);
        assert!(users(&v, "https://b.example").is_empty());
    }

    #[test]
    fn prompt_logins_and_form_logins_stay_apart() {
        let (_, mut v) = vault("realm");
        let page = site("http://router.local");
        v.save(&page, Some("Router"), "admin", Secret::new("pw"), 1)
            .unwrap();
        assert!(v.for_page(&page).is_empty());
        assert!(v.for_realm(&page, "Other").is_none());
        assert_eq!(v.for_realm(&page, "Router").unwrap().user, "admin");
    }

    #[test]
    fn editing_and_importing() {
        let (path, mut v) = vault("edit");
        let page = site("https://a.example");
        let a = v.save(&page, None, "a", Secret::new("1"), 1).unwrap();
        v.save(&page, None, "b", Secret::new("2"), 1).unwrap();
        assert!(v.edit(a, "b", None, 2).is_err());
        v.edit(a, "a2", Some(Secret::new("9")), 2).unwrap();
        assert_eq!(v.get(a).unwrap().pass.show(), "9");
        let rows = super::super::csv::read(
            "url,username,password\nhttps://a.example,b,2\nhttps://a.example,a2,10\nhttps://c.example,x,y\nhttps://c.example,x,z\n",
        )
        .unwrap()
        .rows;
        assert_eq!(v.import(rows, 3).unwrap(), (1, 2));
        let v = open(&path, 7).unwrap();
        assert_eq!(v.logins().len(), 3);
        assert_eq!(v.get(a).unwrap().pass.show(), "10");
        assert_eq!(v.for_page(&site("https://c.example"))[0].pass.show(), "z");
    }

    #[test]
    fn two_foxlites_do_not_lose_each_others_passwords() {
        let (path, mut a) = vault("two");
        let on = |n: usize| site(&format!("https://s{n}.example"));
        // B started when there was no file at all.
        let b = Vault::empty(path.clone());
        assert!(b.outdated());
        let mut b = Vault::begin(path.clone(), |_| Ok(key(7)), |_| panic!("there is one")).unwrap();
        let first = a.save(&on(0), None, "a", Secret::new("0"), 1).unwrap();
        let mut c = open(&path, 7).unwrap();
        for n in 1..5 {
            a.save(&on(n), None, "a", Secret::new("pw"), 1).unwrap();
        }
        // An old view of the file: filling in, saving and deleting.
        c.used(first, &on(0), 5).unwrap();
        let from_b = b.save(&on(9), None, "b", Secret::new("9"), 2).unwrap();
        a.delete(first).unwrap();
        let v = open(&path, 7).unwrap();
        assert_eq!(v.logins().len(), 5);
        assert!(v.get(first).is_none() && v.get(from_b).is_some());
        // Looking is enough to catch up, too.
        c.catch_up().unwrap();
        assert_eq!(c.logins().len(), 5);
        // An id is never given out again.
        a.delete(from_b).unwrap();
        assert!(a.save(&on(9), None, "b", Secret::new("9"), 2).unwrap() > from_b);
        // At the same time, many times.
        std::thread::scope(|s| {
            for (who, v) in [("x", &mut a), ("y", &mut b), ("z", &mut c)] {
                s.spawn(move || {
                    for n in 0..15 {
                        v.save(&on(100 + n), None, who, Secret::new("pw"), 3)
                            .unwrap();
                    }
                });
            }
        });
        let v = open(&path, 7).unwrap();
        assert_eq!(v.logins().len(), 5 + 45);
        assert!(!a.outdated() && !b.outdated() && !c.outdated());
        // One that can't be read any more is left alone.
        fs::write(&path, b"FXPW\x01 something else entirely, long enough").unwrap();
        let there = fs::read(&path).unwrap();
        assert!(a.delete_all().is_err());
        assert_eq!(fs::read(&path).unwrap(), there);
        assert!(!a.logins().is_empty());
    }

    #[test]
    fn a_password_used_on_https_never_goes_back_to_http() {
        let (_, mut v) = vault("upgrade");
        let (http, https) = (site("http://a.example"), site("https://a.example"));
        let id = v.save(&http, None, "me", Secret::new("old"), 1).unwrap();
        assert_eq!(v.compare(&https, None, "me", "new"), Change::Update(id));
        v.save(&https, None, "me", Secret::new("new"), 2).unwrap();
        assert_eq!(v.logins().len(), 1);
        assert!(v.for_page(&http).is_empty());
        assert_eq!(v.for_page(&https)[0].pass.show(), "new");
        // Unchanged, just used there: the same.
        let id = v.save(&http, None, "b", Secret::new("b"), 3).unwrap();
        v.used(id, &http, 4).unwrap();
        assert_eq!(v.for_page(&http).len(), 1);
        v.used(id, &https, 5).unwrap();
        assert!(v.for_page(&http).is_empty());
    }

    #[test]
    fn a_replaced_password_can_be_had_back() {
        let (path, mut v) = vault("restore");
        let page = site("https://a.example");
        let id = v.save(&page, None, "me", Secret::new("good"), 1).unwrap();
        assert!(v.restore(id, 1).is_err());
        v.save(&page, None, "me", Secret::new("typo"), 2).unwrap();
        // Saving the same again doesn't push the good one out.
        v.save(&page, None, "me", Secret::new("typo"), 3).unwrap();
        v.edit(id, "me too", None, 4).unwrap();
        let mut v = open(&path, 7).unwrap();
        assert_eq!(v.get(id).unwrap().old.as_ref().unwrap().until, 2);
        v.restore(id, 5).unwrap();
        assert_eq!(v.get(id).unwrap().pass.show(), "good");
        v.restore(id, 6).unwrap();
        assert_eq!(v.get(id).unwrap().pass.show(), "typo");
    }

    #[test]
    fn a_made_up_password_is_saved_before_its_name_is_known() {
        let (_, mut v) = vault("made");
        let page = site("https://a.example");
        let id = v.add_made(&page, Secret::new("strong"), None, 1).unwrap().0;
        // The page says no name (yet): nothing to ask.
        assert_eq!(v.compare(&page, None, "", "strong"), Change::Known(id));
        assert_eq!(v.compare(&page, None, "me", "strong"), Change::Name(id));
        assert_eq!(v.compare(&page, None, "me", "changed"), Change::New);
        v.save(&page, None, "me", Secret::new("strong"), 2).unwrap();
        assert_eq!(v.logins().len(), 1);
        assert_eq!(v.get(id).unwrap().user, "me");
        // Made up on a change-password page: it is the known login's, and
        // the nameless copy goes.
        v.add_made(&page, Secret::new("stronger"), None, 3).unwrap();
        assert_eq!(v.compare(&page, None, "", "stronger"), Change::Update(id));
        v.save(&page, None, "", Secret::new("stronger"), 4).unwrap();
        assert_eq!(v.logins().len(), 1);
        assert_eq!(v.get(id).unwrap().pass.show(), "stronger");
    }

    #[test]
    fn abandoned_strong_passwords_dont_get_in_the_way() {
        let (path, mut v) = vault("abandoned");
        let page = site("https://a.example");
        let new = |v: &mut Vault, pass: &str, instead| {
            v.add_made(&page, Secret::new(pass), instead, 1).unwrap()
        };
        // Picked again for the same form: one stays, with the one before.
        let (id, again) = new(&mut v, "one", None);
        assert!(!again && new(&mut v, "two", Some(id)) == (id, true));
        assert_eq!(v.logins().len(), 1);
        assert_eq!(v.get(id).unwrap().old.as_ref().unwrap().pass.show(), "one");
        // Not on another site, and not once it has a name.
        let other = site("https://b.example");
        let (there, again) = v.add_made(&other, Secret::new("x"), Some(id), 1).unwrap();
        assert!(!again && there != id);
        v.delete(there).unwrap();
        let me = v.save(&page, None, "me", Secret::new("two"), 2).unwrap();
        assert_eq!(me, id);
        let (left, again) = new(&mut v, "three", Some(me));
        assert!(!again);
        // A change form that doesn't say whose: the site's one login, not
        // the leftover.
        assert_eq!(v.compare(&page, None, "", "changed"), Change::Update(me));
        assert_eq!(v.compare(&page, None, "", "three"), Change::Update(me));
        // Two people's logins: nobody can tell, so it is a new one.
        v.save(&page, None, "you", Secret::new("you"), 3).unwrap();
        assert_eq!(v.compare(&page, None, "", "changed"), Change::New);
        // Several without a name: each can be edited, and all survive a
        // trip through a file.
        let (more, _) = new(&mut v, "four", None);
        v.edit(more, "", Some(Secret::new("five")), 4).unwrap();
        assert!(v.edit(left, "you", None, 4).is_err());
        let rows = |v: &Vault| -> Vec<crate::passwords::csv::Row> {
            let row = |l: &Login| crate::passwords::csv::Row {
                site: l.site().unwrap(),
                realm: l.realm.clone(),
                user: l.user.clone(),
                pass: l.pass.clone(),
            };
            v.logins().iter().map(row).collect()
        };
        let (same, all) = (rows(&v), rows(&v));
        assert_eq!(v.import(same, 5).unwrap(), (0, 0));
        v.delete_all().unwrap();
        assert_eq!(v.import(all, 6).unwrap(), (4, 0));
        assert_eq!(open(&path, 7).unwrap().logins().len(), 4);
    }

    #[test]
    fn an_older_files_ids_are_not_given_out_again() {
        let path = dir("older").join(FILE);
        let login = |id: u64| {
            format!(
                r#"{{"id":{id},"site":"https://a.example","realm":null,"user":"u{id}","pass":"p","changed":1,"used":0}}"#
            )
        };
        let json = format!(r#"{{"logins":[{},{}],"never":[]}}"#, login(3), login(8));
        fs::write(&path, seal(&[1; ID], &key(7), json.as_bytes()).unwrap()).unwrap();
        let mut v = open(&path, 7).unwrap();
        assert!(v.asks_first());
        v.delete(8).unwrap();
        let page = site("https://b.example");
        assert_eq!(v.save(&page, None, "me", Secret::new("x"), 2), Ok(9));
    }

    #[test]
    fn adding_by_hand_never_replaces() {
        let (_, mut v) = vault("add");
        let page = site("https://a.example");
        v.add_new(&page, "Bob", Secret::new("1"), 1).unwrap();
        assert!(v.add_new(&page, "bob", Secret::new("2"), 2).is_err());
        assert!(v
            .add_new(&site("https://www.a.example"), "Bob", Secret::new("2"), 2)
            .is_err());
        v.add_new(&page, "", Secret::new("3"), 3).unwrap();
        assert!(v.add_new(&page, "", Secret::new("4"), 4).is_err());
        assert_eq!(v.logins().len(), 2);
        assert_eq!(v.logins()[0].pass.show(), "1");
    }

    /// A file of another layout is told by its version, not by a key id that
    /// nobody has.
    #[test]
    fn a_file_of_another_version_is_not_read() {
        let mut other = seal(&[1; ID], &key(7), br#"{"logins":[]}"#).unwrap();
        assert_eq!(key_id(&other), Some([1; ID]));
        other[MAGIC.len() - 1] -= 1;
        assert_eq!(key_id(&other), None);
        let path = dir("other-version").join(FILE);
        fs::write(&path, &other).unwrap();
        let opened = Vault::open(path.clone(), |_| panic!("looked for a key"));
        assert_eq!(opened.unwrap_err(), OpenError::Unreadable);
        assert_eq!(fs::read(&path).unwrap(), other, "left as it is");
    }

    /// macOS said the key was stored, but it can't be found again.
    #[test]
    fn nothing_is_sealed_with_a_key_that_cannot_be_read_back() {
        let path = dir("lost-key").join(FILE);
        let begun = Vault::begin(path.clone(), |_| Err(KeyError::Missing), |_| Ok(key(7)));
        assert!(begun.is_err() && !path.exists());
        let begun = Vault::begin(path.clone(), |_| Ok(key(8)), |_| Ok(key(7)));
        assert!(begun.is_err() && !path.exists());
    }

    /// One export with the same login twice.
    #[test]
    fn an_import_keeps_the_password_that_was_there() {
        let (_, mut v) = vault("import-twice");
        let page = site("https://a.example");
        let id = v.save(&page, None, "me", Secret::new("mine"), 1).unwrap();
        let rows = super::super::csv::read(
            "url,username,password\nhttps://a.example,me,older\nhttps://a.example,me,oldest\n",
        )
        .unwrap()
        .rows;
        v.import(rows, 2).unwrap();
        v.restore(id, 3).unwrap();
        assert_eq!(v.get(id).unwrap().pass.show(), "mine");
    }

    #[test]
    fn secrets_stay_out_of_debug_output() {
        let l = Login {
            id: 1,
            site: "https://a.example".into(),
            realm: None,
            user: "me".into(),
            pass: Secret::new("hunter2"),
            changed: 0,
            used: 0,
            old: Some(Old {
                pass: Secret::new("hunter1"),
                until: 0,
            }),
        };
        assert!(!format!("{l:?}").contains("hunter"));
        let mut s = Secret::new("");
        for _ in 0..100 {
            s.push("abc");
        }
        assert_eq!(s.show().len(), 300);
    }
}
