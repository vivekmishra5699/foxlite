//! What the password store needs from Windows: its key, which only this
//! account can read (DPAPI), and "is this the owner?" (Windows Hello, or the
//! account's password).

use std::path::PathBuf;

use windows::core::{factory, HSTRING};
use windows::Security::Credentials::UI::{
    UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability,
};
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use windows::Win32::System::WinRT::IUserConsentVerifierInterop;
use zeroize::Zeroizing;

use super::Wide;
use crate::passwords::vault::{Key, KeyError, KeyId};

/// The key's file: beside the vault, sealed for this Windows account.
fn file(id: &KeyId) -> Option<PathBuf> {
    let name: String = id.iter().map(|b| format!("{b:02x}")).collect();
    let dir = crate::store::local_data_dir(super::app()?).join("keys");
    Some(dir.join(name))
}

fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    }
}

/// What DPAPI gave out, wiped and freed with this.
struct Sealed(CRYPT_INTEGER_BLOB);

impl Sealed {
    fn bytes(&self) -> &[u8] {
        if self.0.pbData.is_null() {
            return &[];
        }
        unsafe { std::slice::from_raw_parts(self.0.pbData, self.0.cbData as usize) }
    }
}

impl Drop for Sealed {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        if !self.0.pbData.is_null() {
            unsafe {
                std::slice::from_raw_parts_mut(self.0.pbData, self.0.cbData as usize).zeroize();
                let _ = LocalFree(Some(HLOCAL(self.0.pbData.cast())));
            }
        }
    }
}

fn refused(e: windows::core::Error) -> KeyError {
    KeyError::Refused(e.code().0)
}

pub fn read_key(id: &KeyId) -> Result<Key, KeyError> {
    let sealed = match std::fs::read(file(id).ok_or(KeyError::Refused(0))?) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(KeyError::Missing),
        Err(e) => return Err(KeyError::Refused(e.raw_os_error().unwrap_or(0))),
    };
    let mut out = Sealed(CRYPT_INTEGER_BLOB::default());
    unsafe {
        CryptUnprotectData(
            &blob(&sealed),
            None,
            Some(&blob(id)),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out.0,
        )
    }
    .map_err(refused)?;
    let mut key: Key = Zeroizing::new([0; 32]);
    if out.bytes().len() != key.len() {
        return Err(KeyError::Refused(0));
    }
    key.copy_from_slice(out.bytes());
    Ok(key)
}

/// Make a key and keep it as `id`. One that is there already is an error.
pub fn make_key(id: &KeyId) -> Result<Key, KeyError> {
    use std::io::Write;
    let mut key: Key = Zeroizing::new([0; 32]);
    getrandom::fill(&mut *key).map_err(|_| KeyError::Refused(0))?;
    let mut out = Sealed(CRYPT_INTEGER_BLOB::default());
    unsafe {
        CryptProtectData(
            &blob(&*key),
            Wide::new("Foxlite Safe Storage").p(),
            Some(&blob(id)),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out.0,
        )
    }
    .map_err(refused)?;
    let file = file(id).ok_or(KeyError::Refused(0))?;
    let failed = |e: std::io::Error| KeyError::Refused(e.raw_os_error().unwrap_or(0));
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(failed)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)
        .map_err(failed)?;
    f.write_all(out.bytes())
        .and_then(|()| f.sync_all())
        .map_err(failed)?;
    Ok(key)
}

/// Ask for the owner's PIN, face or finger. `done` runs on some thread.
pub fn confirm_owner(reason: &str, done: Box<dyn Fn(bool) + Send>) {
    let reason = format!("Foxlite is trying to {reason}");
    // (The question belongs to the window in front.)
    let window = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
    let window = window.0 as isize;
    let _ = std::thread::Builder::new()
        .name("foxlite-owner".into())
        .spawn(move || done(verified(&reason, window)));
}

fn verified(reason: &str, window: isize) -> bool {
    let ask = || -> windows::core::Result<bool> {
        match UserConsentVerifier::CheckAvailabilityAsync()?.get()? {
            UserConsentVerifierAvailability::Available => {}
            UserConsentVerifierAvailability::DeviceBusy => return Ok(false),
            // Windows Hello isn't set up, or not allowed here.
            _ => return Ok(password_verified(reason, window)),
        }
        let interop = factory::<UserConsentVerifier, IUserConsentVerifierInterop>()?;
        let asked: windows_future::IAsyncOperation<UserConsentVerificationResult> = unsafe {
            interop.RequestVerificationForWindowAsync(
                windows::Win32::Foundation::HWND(window as *mut _),
                &HSTRING::from(reason),
            )?
        };
        Ok(asked.get()? == UserConsentVerificationResult::Verified)
    };
    ask().unwrap_or_else(|e| {
        crate::dbg_log!("Windows Hello: {e}");
        false
    })
}

/// Ask for the password of the account that is signed in, in Windows' own
/// window. (An account without one: OK with nothing typed.)
fn password_verified(reason: &str, window: isize) -> bool {
    use windows::core::BOOL;
    use windows::Win32::Foundation::{ERROR_SUCCESS, HWND};
    use windows::Win32::Security::Credentials::{
        CredUIPromptForWindowsCredentialsW, CREDUIWIN_ENUMERATE_CURRENT_USER, CREDUI_INFOW,
    };
    use windows::Win32::System::Com::CoTaskMemFree;
    use zeroize::Zeroize;

    let (title, text) = (Wide::new("Foxlite"), Wide::new(reason));
    let ask = CREDUI_INFOW {
        cbSize: size_of::<CREDUI_INFOW>() as u32,
        hwndParent: HWND(window as *mut _),
        pszMessageText: text.p(),
        pszCaptionText: title.p(),
        ..Default::default()
    };
    let mut wrong = 0;
    for _ in 0..3 {
        let (mut package, mut size) = (0, 0);
        let mut answer = std::ptr::null_mut();
        let mut save = BOOL::default();
        let r = unsafe {
            CredUIPromptForWindowsCredentialsW(
                Some(&ask),
                wrong,
                &mut package,
                None,
                0,
                &mut answer,
                &mut size,
                Some(&mut save),
                CREDUIWIN_ENUMERATE_CURRENT_USER,
            )
        };
        if r != ERROR_SUCCESS.0 || answer.is_null() {
            return false; // Cancel
        }
        let typed = unsafe {
            let bytes = std::slice::from_raw_parts_mut(answer.cast::<u8>(), size as usize);
            let typed = unpacked(bytes);
            bytes.zeroize();
            CoTaskMemFree(Some(answer));
            typed
        };
        match typed.map(|(user, password)| signs_in(&user, &password)) {
            Some(Ok(())) => return true,
            Some(Err(code)) => wrong = code, // (Windows' window says so)
            None => return false,
        }
    }
    false
}

type Typed = Zeroizing<Vec<u16>>;

/// What was typed: (account, password).
fn unpacked(answer: &[u8]) -> Option<(Typed, Typed)> {
    use windows::core::PWSTR;
    use windows::Win32::Security::Credentials::{
        CredUnPackAuthenticationBufferW, CRED_PACK_PROTECTED_CREDENTIALS,
    };
    const ROOM: usize = 1024;
    let mut user = Zeroizing::new(vec![0u16; ROOM]);
    let mut domain = Zeroizing::new(vec![0u16; ROOM]);
    let mut password = Zeroizing::new(vec![0u16; ROOM]);
    let (mut a, mut b, mut c) = (ROOM as u32, ROOM as u32, ROOM as u32);
    unsafe {
        CredUnPackAuthenticationBufferW(
            CRED_PACK_PROTECTED_CREDENTIALS,
            answer.as_ptr().cast(),
            answer.len() as u32,
            Some(PWSTR(user.as_mut_ptr())),
            &mut a,
            Some(PWSTR(domain.as_mut_ptr())),
            Some(&mut b),
            Some(PWSTR(password.as_mut_ptr())),
            &mut c,
        )
    }
    .ok()?;
    if domain[0] != 0 && !user.contains(&u16::from(b'\\')) {
        // (Windows puts them together itself, as a rule.)
        let of = |s: &[u16]| {
            s.iter()
                .copied()
                .take_while(|c| *c != 0)
                .collect::<Vec<_>>()
        };
        user = Zeroizing::new([of(&domain), vec![u16::from(b'\\')], of(&user), vec![0]].concat());
    }
    Some((user, password))
}

/// Is that the password of the account Foxlite runs as? `Err`: Windows'
/// code for what is wrong.
fn signs_in(user: &[u16], password: &[u16]) -> Result<(), u32> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ACCOUNT_RESTRICTION, ERROR_LOGON_FAILURE, HANDLE,
    };
    use windows::Win32::Security::{
        EqualSid, GetTokenInformation, LogonUserW, TokenUser, LOGON32_LOGON_INTERACTIVE,
        LOGON32_PROVIDER_DEFAULT, TOKEN_QUERY, TOKEN_USER,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    // "PC\\name" → the name, and whose it is.
    let user = String::from_utf16_lossy(user);
    let user = user.trim_end_matches('\0');
    let (domain, name) = user.split_once('\\').unwrap_or((".", user));
    let (domain, name) = (Wide::new(domain), Wide::new(name));
    let mut token = HANDLE::default();
    let r = unsafe {
        LogonUserW(
            name.p(),
            domain.p(),
            PCWSTR(password.as_ptr()),
            LOGON32_LOGON_INTERACTIVE,
            LOGON32_PROVIDER_DEFAULT,
            &mut token,
        )
    };
    if let Err(e) = r {
        let code = e.code().0 as u32 & 0xffff;
        // Right, but Windows lets nobody in without a password this way.
        let none = password.first() == Some(&0);
        return if none && code == ERROR_ACCOUNT_RESTRICTION.0 {
            Ok(())
        } else {
            Err(code)
        };
    }
    // Whose token is it? (The bytes of a `TOKEN_USER` and its SID.)
    let whose = |token: HANDLE| -> Option<Vec<u64>> {
        let mut room = vec![0u64; 32];
        let mut size = 0;
        let bytes = (room.len() * 8) as u32;
        let into = room.as_mut_ptr().cast();
        unsafe { GetTokenInformation(token, TokenUser, Some(into), bytes, &mut size) }.ok()?;
        Some(room)
    };
    let them = whose(token);
    let me = unsafe {
        let mut own = HANDLE::default();
        let r = OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut own);
        let me = r.ok().and_then(|()| whose(own));
        let _ = CloseHandle(own);
        let _ = CloseHandle(token);
        me
    };
    let same = them.zip(me).is_some_and(|(a, b)| unsafe {
        let sid = |t: &Vec<u64>| (*t.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        EqualSid(sid(&a), sid(&b)).is_ok()
    });
    if same {
        Ok(())
    } else {
        Err(ERROR_LOGON_FAILURE.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nobody_signs_in_as_nobody() {
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let r = signs_in(&wide(".\\foxlite-no-such-account"), &wide("x"));
        assert!(r.is_err(), "{r:?}");
    }

    #[test]
    fn dpapi_gives_back_what_it_was_given() {
        let (id, key) = ([7u8; 16], [42u8; 32]);
        let mut sealed = Sealed(CRYPT_INTEGER_BLOB::default());
        unsafe {
            CryptProtectData(
                &blob(&key),
                Wide::new("test").p(),
                Some(&blob(&id)),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut sealed.0,
            )
        }
        .unwrap();
        assert!(!sealed.bytes().windows(32).any(|w| w == key));
        let open = |with: &[u8]| {
            let mut out = Sealed(CRYPT_INTEGER_BLOB::default());
            let r = unsafe {
                CryptUnprotectData(
                    &blob(sealed.bytes()),
                    None,
                    Some(&blob(with)),
                    None,
                    None,
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out.0,
                )
            };
            r.map(|()| out.bytes().to_vec())
        };
        assert_eq!(open(&id).unwrap(), key);
        assert!(open(&[8u8; 16]).is_err(), "another vault's id");
    }
}
