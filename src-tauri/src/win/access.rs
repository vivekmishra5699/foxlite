//! A folder only this account can look into: where the control socket is
//! (who can open the file can connect to it).

use std::path::Path;

use windows::core::PWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL, WIN32_ERROR};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetNamedSecurityInfoW, SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    GetSecurityDescriptorDacl, ACL, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
};
use windows::Win32::Storage::FileSystem::{
    CreateDirectoryW, FindClose, FindFirstFileW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, WIN32_FIND_DATAW,
};

use super::Wide;

/// `IO_REPARSE_TAG_AF_UNIX`: the file stands for a Unix socket.
const SOCKET_TAG: u32 = 0x8000_0023;

struct Descriptor(PSECURITY_DESCRIPTOR);

impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe { LocalFree(Some(HLOCAL(self.0 .0))) };
    }
}

/// This account, Windows itself, and administrators — nobody else, whatever
/// the folder above says.
fn rules() -> Option<Descriptor> {
    let me = super::processes::own_sid()?;
    let text = format!("D:P(A;OICI;FA;;;{me})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
    let mut d = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            Wide::new(&text).p(),
            SDDL_REVISION_1,
            &mut d,
            None,
        )
    }
    .ok()?;
    Some(Descriptor(d))
}

/// What Windows has at `path` itself (a link isn't followed).
fn found(path: &Path) -> Option<WIN32_FIND_DATAW> {
    let mut d = WIN32_FIND_DATAW::default();
    let name = Wide::new(&path.to_string_lossy());
    let h = unsafe { FindFirstFileW(name.p(), &mut d) }.ok()?;
    let _ = unsafe { FindClose(h) };
    Some(d)
}

/// Is there a socket's file at `path`? (`None`: nothing at all.)
pub fn is_socket(path: &Path) -> Option<bool> {
    let d = found(path)?;
    let link = d.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0;
    Some(link && d.dwReserved0 == SOCKET_TAG)
}

/// Make `dir` a folder for this account alone, or make the one that is there
/// into one.
pub fn private_folder(dir: &Path) -> Result<(), String> {
    let at = dir.display();
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("can't create {}: {e}", parent.display()))?;
    }
    let rules = rules().ok_or("this account can't be named")?;
    let name = Wide::new(&dir.to_string_lossy());
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: rules.0 .0,
        bInheritHandle: false.into(),
    };
    let made = unsafe { CreateDirectoryW(name.p(), Some(&attributes)) };
    let Some(there) = found(dir) else {
        let why = made.err().map(|e| e.message()).unwrap_or_default();
        return Err(format!("can't create {at}: {why}"));
    };
    if made.is_ok() {
        return Ok(());
    }
    let is = |what: u32| there.dwFileAttributes & what != 0;
    if !is(FILE_ATTRIBUTE_DIRECTORY.0) || is(FILE_ATTRIBUTE_REPARSE_POINT.0) {
        return Err(format!("{at} is not a folder"));
    }
    if !ours(&name) {
        return Err(format!("{at} belongs to another user"));
    }
    let mut has = false.into();
    let mut whatever = false.into();
    let mut list: *mut ACL = std::ptr::null_mut();
    unsafe { GetSecurityDescriptorDacl(rules.0, &mut has, &mut list, &mut whatever) }
        .map_err(|e| e.message())?;
    let set = unsafe {
        SetNamedSecurityInfoW(
            name.p(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(list),
            None,
        )
    };
    if set != WIN32_ERROR(0) {
        let why = std::io::Error::from_raw_os_error(set.0 as i32);
        return Err(format!("can't restrict {at}: {why}"));
    }
    Ok(())
}

/// Does it belong to this account (or to administrators: made by a Foxlite
/// that ran as one)?
fn ours(name: &Wide) -> bool {
    let mut owner = PSID::default();
    let mut d = PSECURITY_DESCRIPTOR::default();
    unsafe {
        let r = GetNamedSecurityInfoW(
            name.p(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            &mut d,
        );
        if r != WIN32_ERROR(0) {
            return false;
        }
        let _d = Descriptor(d);
        let mut text = PWSTR::null();
        if ConvertSidToStringSidW(owner, &mut text).is_err() {
            return false;
        }
        let who = text.to_string().unwrap_or_default();
        LocalFree(Some(HLOCAL(text.0.cast())));
        who == "S-1-5-32-544" || super::processes::own_sid().is_some_and(|me| me == who)
    }
}

/// Who may do what there, as Windows writes it (`D:P(A;…`), for tests.
#[cfg(debug_assertions)]
pub fn said(dir: &Path) -> String {
    use windows::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;
    let mut d = PSECURITY_DESCRIPTOR::default();
    unsafe {
        let r = GetNamedSecurityInfoW(
            Wide::new(&dir.to_string_lossy()).p(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
            &mut d,
        );
        assert_eq!(r, WIN32_ERROR(0));
        let _d = Descriptor(d);
        let mut text = PWSTR::null();
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            d,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut text,
            None,
        )
        .unwrap();
        let s = text.to_string().unwrap();
        LocalFree(Some(HLOCAL(text.0.cast())));
        // (Windows has a short name for its built-in Administrator.)
        match super::processes::own_sid() {
            Some(me) if me.ends_with("-500") => s.replace(";;;LA)", &format!(";;;{me})")),
            _ => s,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> std::path::PathBuf {
        let d =
            std::env::temp_dir().join(format!("fx-{}", &crate::agent::wire::random_hex()[..12]));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_folder_is_for_this_account_alone() {
        let base = scratch();
        let me = super::super::processes::own_sid().unwrap();
        let alone = |dir: &Path| {
            let s = said(dir);
            assert!(s.starts_with("D:P"), "{s}");
            assert_eq!(s.matches("(A;").count(), 3, "{s}");
            assert!(s.contains(&format!("FA;;;{me})")), "{s}");
        };
        let new = base.join("new").join("agent");
        private_folder(&new).unwrap();
        alone(&new);
        private_folder(&new).unwrap();
        // One that is there already, with the rights of the folder above.
        let old = base.join("old");
        std::fs::create_dir(&old).unwrap();
        assert!(!said(&old).starts_with("D:P"));
        private_folder(&old).unwrap();
        alone(&old);
        // (Still ours to use.)
        std::fs::write(old.join("x"), "x").unwrap();
        // Not a folder.
        assert!(private_folder(&old.join("x")).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_folder_that_is_a_link_is_refused() {
        let base = scratch();
        let (real, link) = (base.join("real"), base.join("link"));
        std::fs::create_dir(&real).unwrap();
        // (A junction needs no rights of its own, unlike a symbolic link.)
        let made = std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .args([&link, &real])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert!(private_folder(&link).is_err());
        let _ = std::fs::remove_dir(&link);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn sockets_are_known_from_files() {
        let base = scratch();
        let path = base.join("s.sock");
        assert_eq!(is_socket(&path), None);
        let l = crate::agent::sock::Listener::bind(&path).unwrap();
        assert_eq!(is_socket(&path), Some(true));
        drop(l);
        assert_eq!(is_socket(&path), Some(true));
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "x").unwrap();
        assert_eq!(is_socket(&path), Some(false));
        let _ = std::fs::remove_dir_all(&base);
    }
}
