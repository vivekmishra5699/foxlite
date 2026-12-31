//! Which program is behind a process: its file, who runs it, what started
//! it, and whose signature it carries — from Windows, never from what the
//! process says about itself. (`agent/procinfo.rs` asks the same of macOS.)
//!
//! Used by `foxlite mcp` / `ctl` too, which have no window: nothing in here
//! needs Tauri or WebView2.

use std::collections::HashMap;
use std::io::Read;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::Mutex;

use windows::core::{GUID, PCSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HWND, INVALID_HANDLE_VALUE};
use windows::Win32::Security::Cryptography::{
    szOID_COUNTRY_NAME, szOID_LOCALITY_NAME, szOID_ORGANIZATION_NAME, szOID_STATE_OR_PROVINCE_NAME,
    BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData, CertGetNameStringW,
    BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALG_HANDLE, CERT_CONTEXT, CERT_NAME_ATTR_TYPE,
    CERT_NAME_SIMPLE_DISPLAY_TYPE,
};
use windows::Win32::Security::WinTrust::{
    WTHelperGetProvCertFromChain, WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData,
    WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0,
    WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_REVOCATION_CHECK_NONE,
    WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
};
use windows::Win32::Security::{EqualSid, GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
use windows::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, GetFileVersionInfoExW, GetFileVersionInfoSizeExW, VerQueryValueW,
    BY_HANDLE_FILE_INFORMATION, FILE_VER_GET_NEUTRAL,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

use super::Wide;
use crate::agent::procinfo::{Guest, Signature, Signed};
use crate::agent::sock::Stream;

/// A handle of ours, closed when dropped.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// From now on, what this process starts ends with it, however it ends: for
/// a headless Foxlite, whose engine is its own. (Left to itself WebView2 stays
/// for a minute after a page whose server wasn't found, and for good when
/// Foxlite was killed at a bad moment.) Only what is started to stay
/// (`command::start`) does.
pub fn end_all_with_this() {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
    let job = unsafe {
        let Ok(job) = CreateJobObjectW(None, None) else {
            return;
        };
        let job = Handle(job);
        let set = SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        );
        if set.is_err() || AssignProcessToJobObject(job.0, GetCurrentProcess()).is_err() {
            return;
        }
        job
    };
    // (Windows closes it, with the process.)
    std::mem::forget(job);
}

fn open(pid: i32) -> Option<Handle> {
    let pid = u32::try_from(pid).ok().filter(|p| *p > 0)?;
    unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
        .ok()
        .map(Handle)
}

// ---- which process -------------------------------------------------------------------

/// A process: its number and when it started, because Windows gives a number
/// out again once its process has ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuditToken {
    pid: i32,
    started: u64,
}

impl AuditToken {
    pub fn pid(&self) -> i32 {
        self.pid
    }

    /// This process.
    #[cfg(test)]
    pub fn mine() -> AuditToken {
        let pid = std::process::id() as i32;
        AuditToken {
            pid,
            started: open(pid).and_then(|p| started(&p)).expect("own start"),
        }
    }

    /// The same number, of another process.
    #[cfg(test)]
    pub fn other(mut self) -> AuditToken {
        self.started += 1;
        self
    }
}

fn started(p: &Handle) -> Option<u64> {
    let (mut made, mut a, mut b, mut c) = Default::default();
    unsafe { GetProcessTimes(p.0, &mut made, &mut a, &mut b, &mut c) }.ok()?;
    let FILETIME {
        dwLowDateTime: low,
        dwHighDateTime: high,
    } = made;
    Some(u64::from(high) << 32 | u64::from(low))
}

fn image(p: &Handle) -> Option<String> {
    let mut buf = vec![0u16; 32768];
    let mut len = buf.len() as u32;
    let to = PWSTR(buf.as_mut_ptr());
    unsafe { QueryFullProcessImageNameW(p.0, PROCESS_NAME_WIN32, to, &mut len) }.ok()?;
    String::from_utf16(&buf[..len as usize]).ok()
}

/// The process at the other end of a connection, and whose it is.
pub fn peer_of(s: &Stream) -> Option<(i32, u32)> {
    let pid = i32::try_from(s.peer_pid()?).ok()?;
    Some((pid, owner_of(pid)?))
}

pub fn peer_token(s: &Stream) -> Option<AuditToken> {
    let pid = i32::try_from(s.peer_pid()?).ok()?;
    let started = started(&open(pid)?)?;
    Some(AuditToken { pid, started })
}

/// The program of process `pid`.
pub fn exe_of(pid: i32) -> Option<String> {
    image(&open(pid)?)
}

/// The program of the process `t` names: `None` once that has ended.
pub fn exe_of_token(t: &AuditToken) -> Option<String> {
    let p = open(t.pid)?;
    (started(&p)? == t.started).then(|| image(&p)).flatten()
}

/// (what started process `pid`, whose `pid` is). What started it is 0 when
/// that has ended, or is a service of Windows (which nobody may look at).
pub fn parent_and_uid(pid: i32) -> Option<(i32, u32)> {
    let whose = owner_of(pid)?;
    let child = started(&open(pid)?)?;
    let parent = parent_of(pid)
        // (The number may have gone to a younger process since.)
        .filter(|p| {
            open(*p)
                .and_then(|p| started(&p))
                .is_some_and(|t| t <= child)
        })
        .unwrap_or(0);
    Some((parent, whose))
}

fn parent_of(pid: i32) -> Option<i32> {
    let all = Handle(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.ok()?);
    let mut e = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut more = unsafe { Process32FirstW(all.0, &mut e) };
    while more.is_ok() {
        if e.th32ProcessID == pid as u32 {
            return i32::try_from(e.th32ParentProcessID).ok().filter(|p| *p > 0);
        }
        more = unsafe { Process32NextW(all.0, &mut e) };
    }
    None
}

// ---- whose ---------------------------------------------------------------------------

/// This account, and any other: Windows has no numbers for them.
pub const ME: u32 = 0;
const SOMEONE_ELSE: u32 = 1;

fn owner_of(pid: i32) -> Option<u32> {
    let p = open(pid)?;
    let mine = match user(p.0) {
        Some(theirs) => {
            let me = user(unsafe { GetCurrentProcess() })?;
            unsafe { EqualSid(sid(&theirs), sid(&me)) }.is_ok()
        }
        // One that runs as administrator doesn't tell a program that
        // doesn't. The owner's, if it is on the owner's desktop.
        None => same_session(pid),
    };
    Some(if mine { ME } else { SOMEONE_ELSE })
}

/// The account a process runs as (a `TOKEN_USER` and what it points to).
fn user(process: HANDLE) -> Option<Vec<u64>> {
    unsafe {
        let mut t = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut t).ok()?;
        let t = Handle(t);
        let mut len = 0u32;
        let _ = GetTokenInformation(t.0, TokenUser, None, 0, &mut len);
        // (u64s: it must be aligned like the pointer in it.)
        let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
        GetTokenInformation(t.0, TokenUser, Some(buf.as_mut_ptr().cast()), len, &mut len).ok()?;
        (len as usize >= size_of::<TOKEN_USER>()).then_some(buf)
    }
}

fn sid(user: &[u64]) -> windows::Win32::Security::PSID {
    unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid }
}

/// This account's name for permissions (`S-1-5-21-…`).
pub fn own_sid() -> Option<String> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    unsafe {
        let me = user(GetCurrentProcess())?;
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(sid(&me), &mut text).ok()?;
        let s = text.to_string().ok();
        LocalFree(Some(HLOCAL(text.0.cast())));
        s
    }
}

/// (Session 0 is no desktop: the services are there, whoever they run as.)
fn same_session(pid: i32) -> bool {
    let of = |pid: u32| {
        let mut s = 0u32;
        unsafe { ProcessIdToSessionId(pid, &mut s) }
            .ok()
            .map(|()| s)
    };
    let mine = of(std::process::id());
    mine.is_some_and(|s| s != 0) && of(pid as u32) == mine
}

/// Does this process run as administrator while the desktop doesn't?
pub fn elevated() -> bool {
    use windows::Win32::Security::{TokenElevation, TOKEN_ELEVATION};
    let mut e = TOKEN_ELEVATION::default();
    let mut len = 0u32;
    unsafe {
        let mut t = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut t).is_err() {
            return false;
        }
        let t = Handle(t);
        let to = std::ptr::from_mut(&mut e).cast();
        let size = size_of::<TOKEN_ELEVATION>() as u32;
        GetTokenInformation(t.0, TokenElevation, Some(to), size, &mut len).is_ok()
            && e.TokenIsElevated != 0
    }
}

// ---- which file ----------------------------------------------------------------------

fn info(f: &std::fs::File) -> Option<BY_HANDLE_FILE_INFORMATION> {
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut i) }.ok()?;
    Some(i)
}

/// (disk, file) — the same for every name a file has.
pub fn file_id(p: &Path) -> Option<(u64, u64)> {
    let i = info(&std::fs::File::open(p).ok()?)?;
    Some((i.dwVolumeSerialNumber.into(), index(&i)))
}

fn index(i: &BY_HANDLE_FILE_INFORMATION) -> u64 {
    u64::from(i.nFileIndexHigh) << 32 | u64::from(i.nFileIndexLow)
}

/// What a program says it is (its version resource; only worth something
/// when the file is signed).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct About {
    pub product: String,
    pub description: String,
    /// The file name it was built with.
    pub original: String,
}

pub fn about(exe: &Path) -> About {
    let name = Wide::new(&exe.to_string_lossy());
    let mut none = 0u32;
    let mut data: Vec<u8> = Vec::new();
    // (Neutral: not in the owner's language, which would change what a
    // remembered program is called.)
    unsafe {
        let len = GetFileVersionInfoSizeExW(FILE_VER_GET_NEUTRAL, name.p(), &mut none);
        data.resize(len as usize, 0);
        let to = data.as_mut_ptr().cast();
        if len == 0 || GetFileVersionInfoExW(FILE_VER_GET_NEUTRAL, name.p(), None, len, to).is_err()
        {
            return About::default();
        }
    }
    let value = |key: &str| -> Option<(*const u16, usize)> {
        let (mut at, mut len) = (std::ptr::null_mut(), 0u32);
        let found = unsafe {
            VerQueryValueW(data.as_ptr().cast(), Wide::new(key).p(), &mut at, &mut len).as_bool()
        };
        (found && !at.is_null() && len > 0).then_some((at as *const u16, len as usize))
    };
    // The first language it lists, then the usual ones.
    let mut tables = Vec::new();
    if let Some((at, len)) = value(r"\VarFileInfo\Translation") {
        if len >= 4 {
            let (lang, page) = unsafe { (at.read_unaligned(), at.add(1).read_unaligned()) };
            tables.push(format!("{lang:04x}{page:04x}"));
        }
    }
    tables.extend(["040904b0", "040904e4", "000004b0"].map(String::from));
    let text = |key: &str| {
        tables.iter().find_map(|t| {
            let (at, len) = value(&format!(r"\StringFileInfo\{t}\{key}"))?;
            let s = unsafe { std::slice::from_raw_parts(at, len) };
            let s = String::from_utf16_lossy(s);
            let s = s.split('\0').next().unwrap_or_default().trim();
            (!s.is_empty()).then(|| s.to_string())
        })
    };
    About {
        product: text("ProductName").unwrap_or_default(),
        description: text("FileDescription").unwrap_or_default(),
        original: text("OriginalFilename").unwrap_or_default(),
    }
}

/// The signature of a running program — of its file, which can't be changed
/// while it runs.
pub fn signature_of(g: Guest) -> Signature {
    let exe = match g {
        Guest::Token(t) => exe_of_token(&t),
        Guest::Pid(pid) => exe_of(pid),
    };
    exe.map(|e| signature(Path::new(&e))).unwrap_or_default()
}

/// The signature of a file, or its hash when it has none. Remembered, as
/// long as it is the same file: reading hundreds of megabytes takes a while.
pub fn signature(exe: &Path) -> Signature {
    type Same = (u32, u64, u64, u64);
    static KNOWN: Mutex<Option<HashMap<Same, Signature>>> = Mutex::new(None);
    let Ok(mut file) = std::fs::File::open(exe) else {
        return Signature::default();
    };
    let Some(i) = info(&file) else {
        return Signature::default();
    };
    let when = i.ftLastWriteTime;
    let same: Same = (
        i.dwVolumeSerialNumber,
        index(&i),
        u64::from(i.nFileSizeHigh) << 32 | u64::from(i.nFileSizeLow),
        u64::from(when.dwHighDateTime) << 32 | u64::from(when.dwLowDateTime),
    );
    let known = || KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = known().as_ref().and_then(|k| k.get(&same)) {
        return s.clone();
    }
    let signed = publisher(exe, &file).map(|(team, signer)| {
        let a = about(exe);
        let said: Vec<&str> = [a.product.as_str(), a.original.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
        let file = exe.file_name().unwrap_or_default().to_string_lossy();
        Signed {
            team,
            signer,
            // The publisher's name for it; some don't give it one.
            identifier: if said.is_empty() {
                file.to_lowercase()
            } else {
                said.join(" / ")
            },
            bundle_name: [a.description, a.product]
                .into_iter()
                .find(|s| !s.is_empty()),
        }
    });
    let s = Signature {
        cdhash: if signed.is_none() {
            hash(&mut file)
        } else {
            None
        },
        signed,
    };
    let mut k = known();
    let k = k.get_or_insert_with(HashMap::new);
    if k.len() >= 64 {
        k.clear();
    }
    k.insert(same, s.clone());
    s
}

/// SHA-256 of the rest of a file.
fn hash(file: &mut std::fs::File) -> Option<String> {
    let mut out = [0u8; 32];
    unsafe {
        let mut h = BCRYPT_HASH_HANDLE::default();
        BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut h, None, None, 0)
            .ok()
            .ok()?;
        let mut buf = vec![0u8; 1 << 20];
        let read = loop {
            match file.read(&mut buf) {
                Ok(0) => break true,
                Ok(n) if BCryptHashData(h, &buf[..n], 0).is_ok() => {}
                _ => break false,
            }
        };
        let done = read && BCryptFinishHash(h, &mut out, 0).is_ok();
        let _ = BCryptDestroyHash(h);
        done.then(|| out.iter().map(|b| format!("{b:02x}")).collect())
    }
}

/// The hash of a file.
pub fn hash_of(exe: &Path) -> Option<String> {
    hash(&mut std::fs::File::open(exe).ok()?)
}

/// (who, for telling publishers apart; their name) — when the file carries a
/// signature Windows trusts. Nothing is fetched for it, and nothing shown.
fn publisher(exe: &Path, file: &std::fs::File) -> Option<(String, String)> {
    let name = Wide::new(&exe.to_string_lossy());
    let mut what = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: name.p(),
        hFile: HANDLE(file.as_raw_handle()),
        ..Default::default()
    };
    let mut how = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut what },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE,
        ..Default::default()
    };
    let mut action: GUID = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let nowhere = HWND(INVALID_HANDLE_VALUE.0);
    unsafe {
        let r = WinVerifyTrust(nowhere, &mut action, std::ptr::from_mut(&mut how).cast());
        let who = (r == 0).then(|| signer(how.hWVTStateData)).flatten();
        how.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(nowhere, &mut action, std::ptr::from_mut(&mut how).cast());
        who
    }
}

/// # Safety
/// `state` comes from a `WinVerifyTrust` that isn't closed yet.
unsafe fn signer(state: HANDLE) -> Option<(String, String)> {
    let data = WTHelperProvDataFromStateData(state);
    let signer = (!data.is_null()).then(|| WTHelperGetProvSignerFromChain(data, 0, false, 0))?;
    let cert = (!signer.is_null()).then(|| WTHelperGetProvCertFromChain(signer, 0))?;
    let cert = (!cert.is_null()).then(|| (*cert).pCert)?;
    if cert.is_null() {
        return None;
    }
    let part = |oid: PCSTR| said(cert, CERT_NAME_ATTR_TYPE, Some(oid.0.cast()));
    let name = said(cert, CERT_NAME_SIMPLE_DISPLAY_TYPE, None);
    // Where they are belongs to it: two companies may have the same name.
    let mut who = vec![part(szOID_ORGANIZATION_NAME)];
    if who[0].is_empty() {
        who[0].clone_from(&name);
    }
    who.extend(
        [
            szOID_LOCALITY_NAME,
            szOID_STATE_OR_PROVINCE_NAME,
            szOID_COUNTRY_NAME,
        ]
        .map(part),
    );
    who.retain(|s| !s.is_empty());
    // (':' parts what is remembered: `policy::is_trust_key`.)
    let who = who.join(", ").replace(':', " ");
    (!who.is_empty()).then_some((who, name))
}

unsafe fn said(
    cert: *const CERT_CONTEXT,
    kind: u32,
    which: Option<*const core::ffi::c_void>,
) -> String {
    let mut buf = [0u16; 512];
    let n = CertGetNameStringW(cert, kind, 0, which, Some(&mut buf)) as usize;
    String::from_utf16_lossy(&buf[..n.saturating_sub(1).min(buf.len())])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_and_what_started_it() {
        let me = std::process::id() as i32;
        let own = std::env::current_exe().unwrap();
        let exe = exe_of(me).unwrap();
        assert!(exe.eq_ignore_ascii_case(&own.to_string_lossy()), "{exe}");
        let (parent, whose) = parent_and_uid(me).unwrap();
        assert_eq!(whose, ME);
        assert!(parent > 0 && exe_of(parent).is_some());
        assert!(own_sid().unwrap().starts_with("S-1-5-"));
        // Nothing is process 0; System isn't ours to look at.
        assert_eq!(exe_of(0), None);
        assert_ne!(parent_and_uid(4).map(|(_, w)| w), Some(ME));
    }

    #[test]
    fn a_number_that_was_given_out_again_names_nothing() {
        let t = AuditToken::mine();
        assert!(exe_of_token(&t).is_some());
        assert_eq!(exe_of_token(&t.other()), None);
    }

    #[test]
    fn the_other_end_is_named() {
        let (a, _b) = Stream::pair().unwrap();
        assert_eq!(peer_of(&a), Some((std::process::id() as i32, ME)));
        assert_eq!(peer_token(&a), Some(AuditToken::mine()));
    }

    #[test]
    fn files_are_told_apart() {
        let own = std::env::current_exe().unwrap();
        assert_eq!(file_id(&own), file_id(&own));
        assert!(file_id(&own).is_some());
        assert_ne!(
            file_id(&own),
            file_id(Path::new(r"C:\Windows\explorer.exe"))
        );
        assert_eq!(file_id(Path::new(r"C:\nothing\here.exe")), None);
    }

    #[test]
    fn unsigned_programs_have_a_hash() {
        // (A test program isn't signed.)
        let own = std::env::current_exe().unwrap();
        let s = signature(&own);
        assert_eq!(s.signed, None);
        assert_eq!(s.cdhash.as_deref().map(str::len), Some(64));
        assert_eq!(s.cdhash, hash_of(&own));
        assert_eq!(s, signature(&own));
        // "abc", by the book.
        let f = std::env::temp_dir().join(format!("fx-hash-{}", std::process::id()));
        std::fs::write(&f, "abc").unwrap();
        assert_eq!(
            hash_of(&f).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn signed_programs_have_a_publisher() {
        // Edge is on every PC Foxlite runs on.
        let edge = [r"C:\Program Files (x86)", r"C:\Program Files"]
            .map(|d| Path::new(d).join(r"Microsoft\Edge\Application\msedge.exe"))
            .into_iter()
            .find(|p| p.exists());
        let Some(edge) = edge else { return };
        let s = signature(&edge).signed.expect("signed");
        assert_eq!(s.team, "Microsoft Corporation, Redmond, Washington, US");
        assert_eq!(s.signer, "Microsoft Corporation");
        assert_eq!(s.identifier, "Microsoft Edge / msedge.exe");
        assert_eq!(s.bundle_name.as_deref(), Some("Microsoft Edge"));
    }
}
