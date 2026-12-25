//! The saved passwords and the encrypted file they live in.
//!
//! `passwords.enc` in Foxlite's data folder is one sealed blob — sites and
//! user names are as private as the passwords — under a random 256-bit key
//! that only exists in the macOS Keychain (`native::storage_key`):
//!
//! ```text
//! "FXPW" 0x01 | 24-byte nonce | XChaCha20-Poly1305(JSON) + tag
//! ```
//!
//! A new random nonce every time it is written; the header is authenticated
//! too. A file that can't be opened (wrong key, damaged) is never
//! overwritten: `open` fails and stays failed until the owner decides.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use super::generate;
use super::site::{Fit, Site};

/// The file's name in the data folder.
pub const FILE: &str = "passwords.enc";
const MAGIC: &[u8; 5] = b"FXPW\x01";
const NONCE: usize = 24;

/// The key of the file (wiped from memory when dropped).
pub type Key = Zeroizing<[u8; 32]>;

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
}

impl Login {
    pub fn site(&self) -> Option<Site> {
        Site::parse(&self.site)
    }
}

#[derive(Serialize, Deserialize, Default)]
struct Contents {
    #[serde(default)]
    logins: Vec<Login>,
    /// Origins never to ask about.
    #[serde(default)]
    never: Vec<String>,
}

/// Why the file couldn't be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenError {
    /// The key isn't the one it was written with, or the file is damaged.
    Unreadable,
    Io(String),
}

/// What saving a login would do.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Change {
    /// Already saved just like this (its id).
    Known(u64),
    /// Another password for this login (its id).
    Update(u64),
    New,
}

/// The open file.
pub struct Vault {
    path: PathBuf,
    /// `None` until the first save when there is no file yet.
    key: Option<Key>,
    data: Contents,
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Vault({} logins)", self.data.logins.len())
    }
}

fn seal(key: &Key, plain: &[u8]) -> Result<Vec<u8>, String> {
    let mut nonce = [0u8; NONCE];
    generate::random(&mut nonce)?;
    let cipher = XChaCha20Poly1305::new((&**key).into());
    let sealed = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plain,
                aad: MAGIC,
            },
        )
        .map_err(|_| "encryption failed".to_string())?;
    let mut out = Vec::with_capacity(MAGIC.len() + NONCE + sealed.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&sealed);
    Ok(out)
}

fn unseal(key: &Key, bytes: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let rest = bytes.strip_prefix(MAGIC.as_slice())?;
    if rest.len() < NONCE {
        return None;
    }
    let (nonce, sealed) = rest.split_at(NONCE);
    XChaCha20Poly1305::new((&**key).into())
        .decrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: sealed,
                aad: MAGIC,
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

impl Vault {
    /// Nothing saved yet: no file, and no key needed to look at it.
    pub fn empty(path: PathBuf) -> Vault {
        Vault {
            path,
            key: None,
            data: Contents::default(),
        }
    }

    /// Open the file at `path` with `key`.
    pub fn open(path: PathBuf, key: Key) -> Result<Vault, OpenError> {
        let bytes = fs::read(&path).map_err(|e| OpenError::Io(e.to_string()))?;
        let plain = unseal(&key, &bytes).ok_or(OpenError::Unreadable)?;
        let data = serde_json::from_slice(&plain).map_err(|_| OpenError::Unreadable)?;
        Ok(Vault {
            path,
            key: Some(key),
            data,
        })
    }

    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }

    pub fn set_key(&mut self, key: Key) {
        self.key = Some(key);
    }

    fn write(&self) -> Result<(), String> {
        let key = self.key.as_ref().ok_or("the passwords key is missing")?;
        let plain = Zeroizing::new(serde_json::to_vec(&self.data).map_err(|e| e.to_string())?);
        write_private(&self.path, &seal(key, &plain)?).map_err(|e| e.to_string())
    }

    /// Change the contents and write them; when writing fails the change is
    /// undone, so what is shown is what is on disk.
    fn commit<T>(&mut self, change: impl FnOnce(&mut Contents) -> T) -> Result<T, String> {
        let before = Contents {
            logins: self.data.logins.clone(),
            never: self.data.never.clone(),
        };
        let out = change(&mut self.data);
        if let Err(e) = self.write() {
            self.data = before;
            return Err(e);
        }
        Ok(out)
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
        self.matching(page, None)
    }

    /// The login of a browser prompt: same origin rules, same realm.
    pub fn for_realm(&self, page: &Site, realm: &str) -> Option<&Login> {
        self.matching(page, Some(realm)).into_iter().next()
    }

    fn matching(&self, page: &Site, realm: Option<&str>) -> Vec<&Login> {
        let mut found: Vec<(Fit, &Login)> = self
            .data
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
        let mut out: Vec<&Login> = Vec::new();
        for (_, l) in found {
            if !out.iter().any(|o| o.user == l.user) {
                out.push(l);
            }
        }
        out
    }

    /// What saving `user` / `pass` for `page` would change. A password
    /// change form names no user: with one login for the site it is that
    /// one's.
    pub fn compare(&self, page: &Site, realm: Option<&str>, user: &str, pass: &str) -> Change {
        let here = self.matching(page, realm);
        let same = match (user.is_empty(), here.as_slice()) {
            (true, [only]) => Some(*only),
            _ => here
                .iter()
                .find(|l| l.user.to_lowercase() == user.to_lowercase())
                .copied(),
        };
        match same {
            Some(l) if l.pass.show() == pass => Change::Known(l.id),
            Some(l) => Change::Update(l.id),
            None => Change::New,
        }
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
        match self.compare(page, realm, user, pass.show()) {
            Change::Known(id) => self.commit(|d| {
                touch(d, id, now);
                id
            }),
            Change::Update(id) => self.commit(|d| {
                if let Some(l) = d.logins.iter_mut().find(|l| l.id == id) {
                    l.pass = pass;
                    l.changed = now;
                    l.used = now;
                }
                id
            }),
            Change::New => {
                let site = page.origin();
                self.commit(|d| add(d, site, realm, user, pass, now))
            }
        }
    }

    /// Settings: change a login's user name and / or password.
    pub fn edit(
        &mut self,
        id: u64,
        user: &str,
        pass: Option<Secret>,
        now: u64,
    ) -> Result<(), String> {
        let this = self.get(id).ok_or("That password is gone.")?;
        let (site, realm) = (this.site.clone(), this.realm.clone());
        let taken = self
            .data
            .logins
            .iter()
            .any(|l| l.id != id && l.site == site && l.realm == realm && l.user == user);
        if taken {
            return Err("There is already a password for that user name on this site.".into());
        }
        self.commit(|d| {
            if let Some(l) = d.logins.iter_mut().find(|l| l.id == id) {
                l.user = user.to_string();
                if let Some(pass) = pass {
                    l.pass = pass;
                    l.changed = now;
                }
            }
        })
    }

    /// Import: many at once, one write. Returns (added, updated).
    pub fn import(
        &mut self,
        rows: Vec<super::csv::Row>,
        now: u64,
    ) -> Result<(usize, usize), String> {
        // Compared exactly (site and user), so importing never merges two
        // logins the other browser kept apart.
        self.commit(|d| {
            let (mut added, mut updated) = (0, 0);
            let mut index: std::collections::HashMap<(String, String), usize> = d
                .logins
                .iter()
                .enumerate()
                .filter(|(_, l)| l.realm.is_none())
                .map(|(i, l)| ((l.site.clone(), l.user.clone()), i))
                .collect();
            for row in rows {
                let site = row.site.origin();
                match index.get(&(site.clone(), row.user.clone())) {
                    Some(&i) if d.logins[i].pass == row.pass => {}
                    Some(&i) => {
                        d.logins[i].pass = row.pass;
                        d.logins[i].changed = now;
                        updated += 1;
                    }
                    None => {
                        index.insert((site.clone(), row.user.clone()), d.logins.len());
                        add(d, site, None, &row.user, row.pass, now);
                        added += 1;
                    }
                }
            }
            (added, updated)
        })
    }

    /// Filled in just now: it comes first next time.
    pub fn used(&mut self, id: u64, now: u64) -> Result<(), String> {
        self.commit(|d| touch(d, id, now))
    }

    pub fn delete(&mut self, id: u64) -> Result<(), String> {
        self.commit(|d| d.logins.retain(|l| l.id != id))
    }

    pub fn delete_all(&mut self) -> Result<(), String> {
        self.commit(|d| d.logins.clear())
    }

    pub fn never(&self) -> &[String] {
        &self.data.never
    }

    pub fn is_never(&self, page: &Site) -> bool {
        self.data.never.contains(&page.origin())
    }

    pub fn set_never(&mut self, origin: &str, never: bool) -> Result<(), String> {
        self.commit(|d| {
            d.never.retain(|o| o != origin);
            if never {
                d.never.push(origin.to_string());
            }
        })
    }
}

fn touch(d: &mut Contents, id: u64, now: u64) {
    if let Some(l) = d.logins.iter_mut().find(|l| l.id == id) {
        l.used = now;
    }
}

fn add(
    d: &mut Contents,
    site: String,
    realm: Option<&str>,
    user: &str,
    pass: Secret,
    now: u64,
) -> u64 {
    let id = d.logins.iter().map(|l| l.id).max().unwrap_or(0) + 1;
    d.logins.push(Login {
        id,
        site,
        realm: realm.map(str::to_string),
        user: user.to_string(),
        pass,
        changed: now,
        used: 0,
    });
    id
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
        let mut v = Vault::empty(path.clone());
        v.set_key(key(7));
        (path, v)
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
        let v = Vault::open(path, key(7)).unwrap();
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
        assert_ne!(one[5..29], two[5..29]);
        assert_ne!(one[29..], two[29..]);
    }

    #[test]
    fn a_wrong_key_or_damaged_file_is_refused_and_left_alone() {
        let (path, mut v) = vault("damaged");
        v.save(&site("https://a.example"), None, "me", Secret::new("pw"), 1)
            .unwrap();
        let good = fs::read(&path).unwrap();
        assert_eq!(
            Vault::open(path.clone(), key(8)).unwrap_err(),
            OpenError::Unreadable
        );
        for i in [0, 4, 5, 28, 29, good.len() - 1] {
            let mut bad = good.clone();
            bad[i] ^= 1;
            fs::write(&path, &bad).unwrap();
            assert!(Vault::open(path.clone(), key(7)).is_err(), "byte {i}");
            assert_eq!(fs::read(&path).unwrap(), bad, "opening never writes");
        }
        for cut in [0, 3, 5, 20, 29, good.len() - 1] {
            fs::write(&path, &good[..cut]).unwrap();
            assert!(Vault::open(path.clone(), key(7)).is_err(), "cut at {cut}");
        }
    }

    #[test]
    fn a_failed_write_changes_nothing() {
        let d = dir("readonly");
        // The "folder" is a file: writing must fail.
        fs::write(d.join("x"), b"").unwrap();
        let mut v = Vault::empty(d.join("x").join(FILE));
        v.set_key(key(1));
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
        v.used(b, 9).unwrap();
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
        let v = Vault::open(path, key(7)).unwrap();
        assert_eq!(v.logins().len(), 3);
        assert_eq!(v.get(a).unwrap().pass.show(), "10");
        assert_eq!(v.for_page(&site("https://c.example"))[0].pass.show(), "z");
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
        };
        assert!(!format!("{l:?}").contains("hunter2"));
        let mut s = Secret::new("");
        for _ in 0..100 {
            s.push("abc");
        }
        assert_eq!(s.show().len(), 300);
    }
}
