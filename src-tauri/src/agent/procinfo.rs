//! Who is on the other end of a Unix socket, and which programs are running
//! — straight from the kernel (`LOCAL_PEERTOKEN`, `getpeereid`,
//! `proc_pidpath_audittoken`, `proc_pidinfo`, `KERN_PROCARGS2`) and the
//! code signature (Security.framework), never from what a process says
//! about itself. Used by the app (who is connecting? — [`identify`]) and by
//! the clients (is that really Foxlite listening? is Foxlite running?).
//! No Tauri, AppKit or WebKit here: the clients run without the GUI.
//!
//! On Windows the facts come from `win/processes.rs`; what is made of them
//! ([`identify`]) is the same.

#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

#[cfg(windows)]
pub use crate::win::processes::{
    exe_of, exe_of_token, file_id, parent_and_uid, peer_of, peer_token, signature_of, AuditToken,
};

/// The process id and user id of a connected Unix socket's peer.
#[cfg(target_os = "macos")]
pub fn peer_of(sock: &impl AsRawFd) -> Option<(i32, u32)> {
    let fd = sock.as_raw_fd();
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: `pid`/`len` are valid out-parameters of the right size.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut pid as *mut libc::pid_t).cast(),
            &mut len,
        )
    };
    if rc != 0 || pid <= 0 {
        return None;
    }
    let (mut uid, mut gid): (libc::uid_t, libc::gid_t) = (0, 0);
    // SAFETY: valid out-parameters.
    if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } != 0 {
        return None;
    }
    Some((pid, uid))
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn peer_of(_sock: &impl AsRawFd) -> Option<(i32, u32)> {
    None
}

/// Executable path of process `pid`.
#[cfg(target_os = "macos")]
pub fn exe_of(pid: i32) -> Option<String> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buf` is as large as we say.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    String::from_utf8(buf).ok()
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn exe_of(pid: i32) -> Option<String> {
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

/// (parent pid, user id) of process `pid`.
#[cfg(target_os = "macos")]
pub fn parent_and_uid(pid: i32) -> Option<(i32, u32)> {
    // SAFETY: a zeroed proc_bsdinfo is a valid out-buffer of the size given.
    unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        let n = libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        );
        (n == size).then_some((info.pbi_ppid as i32, info.pbi_uid))
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn parent_and_uid(_pid: i32) -> Option<(i32, u32)> {
    None
}

/// The arguments process `pid` was started with (argv), if readable.
#[cfg(target_os = "macos")]
pub fn args_of(pid: i32) -> Option<Vec<String>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    // SAFETY: size query with a null buffer, then a read into a buffer of
    // the reported size.
    unsafe {
        if libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        ) != 0
        {
            return None;
        }
        let mut buf = vec![0u8; size];
        if libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        ) != 0
        {
            return None;
        }
        buf.truncate(size);
        parse_procargs(&buf)
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn args_of(_pid: i32) -> Option<Vec<String>> {
    None
}

/// `KERN_PROCARGS2` layout: argc (i32), the exec path, NUL padding, then
/// argc NUL-terminated arguments (then the environment).
#[cfg(any(unix, test))]
pub fn parse_procargs(buf: &[u8]) -> Option<Vec<String>> {
    let argc = i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?) as usize;
    let mut i = 4;
    // Exec path.
    while i < buf.len() && buf[i] != 0 {
        i += 1;
    }
    // Padding NULs.
    while i < buf.len() && buf[i] == 0 {
        i += 1;
    }
    let mut args = Vec::with_capacity(argc.min(64));
    for _ in 0..argc.min(4096) {
        let start = i;
        while i < buf.len() && buf[i] != 0 {
            i += 1;
        }
        if start >= buf.len() {
            break;
        }
        args.push(String::from_utf8_lossy(&buf[start..i]).into_owned());
        i += 1;
    }
    Some(args)
}

/// Every process id (best effort).
#[cfg(target_os = "macos")]
pub fn all_pids() -> Vec<i32> {
    // SAFETY: first call sizes, second fills a buffer of that size.
    unsafe {
        let n = libc::proc_listallpids(std::ptr::null_mut(), 0);
        if n <= 0 {
            return Vec::new();
        }
        let mut pids = vec![0i32; n as usize + 64];
        let bytes = (pids.len() * std::mem::size_of::<i32>()) as i32;
        let got = libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes);
        if got <= 0 {
            return Vec::new();
        }
        pids.truncate(got as usize);
        pids.retain(|&p| p > 0);
        pids
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn all_pids() -> Vec<i32> {
    Vec::new()
}

#[cfg(unix)]
pub fn own_uid() -> u32 {
    // SAFETY: getuid cannot fail.
    unsafe { libc::getuid() }
}

/// (Accounts have no numbers on Windows: this one is 0, any other 1.)
#[cfg(windows)]
pub fn own_uid() -> u32 {
    crate::win::processes::ME
}

/// Resolve symlinks (the `foxlite` command is a link to the app's binary).
pub fn canonical(p: &Path) -> PathBuf {
    let p = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    // Windows answers with the long form, which programs and people don't
    // know what to do with: \\?\C:\… is C:\….
    #[cfg(windows)]
    if let Some(rest) = p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        if rest.as_bytes().get(1) == Some(&b':') {
            return PathBuf::from(rest);
        }
    }
    p
}

/// The `.app` bundle an executable sits in (`…/X.app/Contents/MacOS/x`).
pub fn bundle_of(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    let ok = macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()?.eq_ignore_ascii_case("app");
    ok.then(|| bundle.to_path_buf())
}

/// Is `exe` a Foxlite executable, loosely: the same file as `own` (this
/// process's executable), or the executable of a bundle whose Info.plist
/// names Foxlite's identifier? (An installed web app is a Foxlite binary
/// in another bundle with another identifier — it is not the browser.)
/// Anyone can write such a plist: this only decides what to *call* a
/// program ("is Foxlite running?", replacing our own `foxlite` link);
/// trust goes through [`same_program`].
pub fn is_foxlite_exe(exe: &Path, own: &Path) -> bool {
    if canonical(exe) == canonical(own) {
        return true;
    }
    #[cfg(windows)]
    if is_named(exe, "foxlite") {
        return crate::win::processes::about(exe).product == "Foxlite";
    }
    let Some(bundle) = bundle_of(exe) else {
        return false;
    };
    let Ok(plist) = std::fs::read_to_string(bundle.join("Contents/Info.plist")) else {
        return false;
    };
    plist_identifier(&plist).as_deref() == Some(super::wire::APP_IDENTIFIER)
}

/// `CFBundleIdentifier` of an XML property list.
pub fn plist_identifier(plist: &str) -> Option<String> {
    let at = plist.find("<key>CFBundleIdentifier</key>")?;
    let rest = &plist[at + "<key>CFBundleIdentifier</key>".len()..];
    let start = rest.find("<string>")? + "<string>".len();
    let end = rest[start..].find("</string>")?;
    Some(rest[start..start + end].trim().to_string())
}

/// Is `exe` (a peer's executable) this very program — the same file as
/// `own` (path, or device + inode), or code with the same code directory
/// hash as ours (`peer_cdhash`, from the peer's audit token)? Debug builds
/// also take any bundle that says it is Foxlite ([`is_foxlite_exe`]), so a
/// development build and an installed app can talk to each other.
pub fn same_program(exe: &Path, own: &Path, peer_cdhash: Option<&str>) -> bool {
    if canonical(exe) == canonical(own) {
        return true;
    }
    if let (Some(a), Some(b)) = (file_id(exe), file_id(own)) {
        if a == b {
            return true;
        }
    }
    // (Our own code hash stands for `own` only when `own` is us.)
    let own_is_me = std::env::current_exe().is_ok_and(|me| canonical(&me) == canonical(own));
    if let (true, Some(peer), Some(mine)) = (own_is_me, peer_cdhash, own_cdhash()) {
        if peer == mine {
            return true;
        }
    }
    cfg!(debug_assertions) && is_foxlite_exe(exe, own)
}

/// (device, inode) of a file.
#[cfg(unix)]
fn file_id(p: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(p).ok()?;
    Some((m.dev(), m.ino()))
}

/// A process's audit token (`audit_token_t`): its pid *and* pid version,
/// which changes when it execs — so it names one executable image of one
/// process, and goes stale if the peer execs another program or exits.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct AuditToken(pub [u32; 8]);

#[cfg(unix)]
impl AuditToken {
    pub fn pid(&self) -> i32 {
        self.0[5] as i32
    }
}

#[cfg(target_os = "macos")]
extern "C" {
    fn proc_pidpath_audittoken(token: *mut AuditToken, buf: *mut libc::c_void, size: u32) -> i32;
}

/// The audit token of a connected Unix socket's peer, as the kernel took it
/// when the connection was made.
#[cfg(target_os = "macos")]
pub fn peer_token(sock: &impl AsRawFd) -> Option<AuditToken> {
    let mut t = AuditToken([0; 8]);
    let mut len = std::mem::size_of::<AuditToken>() as libc::socklen_t;
    // SAFETY: `t`/`len` are valid out-parameters of the right size.
    let rc = unsafe {
        libc::getsockopt(
            sock.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERTOKEN,
            (&mut t as *mut AuditToken).cast(),
            &mut len,
        )
    };
    (rc == 0 && len as usize == std::mem::size_of::<AuditToken>() && t.pid() > 0).then_some(t)
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn peer_token(_sock: &impl AsRawFd) -> Option<AuditToken> {
    None
}

/// The executable of the process `token` names — `None` once it has exec'd
/// something else or exited (the kernel checks the pid version).
#[cfg(target_os = "macos")]
pub fn exe_of_token(token: &AuditToken) -> Option<String> {
    let mut t = *token;
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buf` is as large as we say; `t` is a copy we own.
    let n = unsafe { proc_pidpath_audittoken(&mut t, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    String::from_utf8(buf).ok()
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn exe_of_token(token: &AuditToken) -> Option<String> {
    exe_of(token.pid())
}

// ---- code signatures -------------------------------------------------------------

/// What a running program's code signature says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Signature {
    /// Validly signed with a certificate from Apple: the team (`apple` for
    /// Apple's own code), the signing identifier, the signing certificate's
    /// name, and the bundle's name (from its sealed Info.plist). On Windows,
    /// with a certificate Windows trusts: the publisher (its name and where
    /// it is), the product and file name it gives the program, the
    /// certificate's name, and the program's description.
    pub signed: Option<Signed>,
    /// The running code's code-directory hash (hex), when it has one
    /// (ad-hoc and linker-signed code too — every arm64 program). On
    /// Windows, the SHA-256 of an unsigned program's file.
    pub cdhash: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signed {
    pub team: String,
    pub identifier: String,
    pub signer: String,
    pub bundle_name: Option<String>,
}

/// Whose signature to read.
#[derive(Clone, Copy, Debug)]
pub enum Guest {
    Token(AuditToken),
    Pid(i32),
}

#[cfg(target_os = "macos")]
mod sec {
    use std::ffi::{c_char, c_void, CStr, CString};

    use super::{Guest, Signature, Signed};

    type CFTypeRef = *const c_void;
    const UTF8: u32 = 0x0800_0100; // kCFStringEncodingUTF8
    const SIGNING_INFO: u32 = 1 << 1; // kSecCSSigningInformation

    #[repr(C)]
    struct Callbacks([usize; 6]);

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFTypeDictionaryKeyCallBacks: Callbacks;
        static kCFTypeDictionaryValueCallBacks: Callbacks;
        fn CFRelease(cf: CFTypeRef);
        fn CFGetTypeID(cf: CFTypeRef) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFDataGetTypeID() -> usize;
        fn CFArrayGetTypeID() -> usize;
        fn CFDictionaryGetTypeID() -> usize;
        fn CFDictionaryCreate(
            alloc: CFTypeRef,
            keys: *const CFTypeRef,
            values: *const CFTypeRef,
            n: isize,
            kcb: *const Callbacks,
            vcb: *const Callbacks,
        ) -> CFTypeRef;
        fn CFDictionaryGetValue(d: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
        fn CFDataCreate(alloc: CFTypeRef, bytes: *const u8, len: isize) -> CFTypeRef;
        fn CFDataGetLength(d: CFTypeRef) -> isize;
        fn CFDataGetBytePtr(d: CFTypeRef) -> *const u8;
        fn CFNumberCreate(alloc: CFTypeRef, kind: isize, value: *const c_void) -> CFTypeRef;
        fn CFArrayGetCount(a: CFTypeRef) -> isize;
        fn CFArrayGetValueAtIndex(a: CFTypeRef, i: isize) -> CFTypeRef;
        fn CFStringCreateWithCString(alloc: CFTypeRef, s: *const c_char, enc: u32) -> CFTypeRef;
        fn CFStringGetLength(s: CFTypeRef) -> isize;
        fn CFStringGetMaximumSizeForEncoding(len: isize, enc: u32) -> isize;
        fn CFStringGetCString(s: CFTypeRef, buf: *mut c_char, size: isize, enc: u32) -> bool;
    }

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        static kSecGuestAttributeAudit: CFTypeRef;
        static kSecGuestAttributePid: CFTypeRef;
        static kSecCodeInfoIdentifier: CFTypeRef;
        static kSecCodeInfoTeamIdentifier: CFTypeRef;
        static kSecCodeInfoUnique: CFTypeRef;
        static kSecCodeInfoCertificates: CFTypeRef;
        static kSecCodeInfoPList: CFTypeRef;
        fn SecCodeCopySelf(flags: u32, code: *mut CFTypeRef) -> i32;
        fn SecCodeCopyGuestWithAttributes(
            host: CFTypeRef,
            attrs: CFTypeRef,
            flags: u32,
            guest: *mut CFTypeRef,
        ) -> i32;
        fn SecCodeCopySigningInformation(code: CFTypeRef, flags: u32, info: *mut CFTypeRef) -> i32;
        fn SecCodeCheckValidity(code: CFTypeRef, flags: u32, req: CFTypeRef) -> i32;
        fn SecRequirementCreateWithString(text: CFTypeRef, flags: u32, req: *mut CFTypeRef) -> i32;
        fn SecCertificateCopySubjectSummary(cert: CFTypeRef) -> CFTypeRef;
    }

    /// A +1 CF reference, released when dropped.
    struct Owned(CFTypeRef);
    impl Drop for Owned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: we own this reference.
                unsafe { CFRelease(self.0) }
            }
        }
    }

    unsafe fn string(cf: CFTypeRef) -> Option<String> {
        if cf.is_null() || CFGetTypeID(cf) != CFStringGetTypeID() {
            return None;
        }
        let size = CFStringGetMaximumSizeForEncoding(CFStringGetLength(cf), UTF8) + 1;
        let mut buf = vec![0 as c_char; size.clamp(1, 1 << 16) as usize];
        if !CFStringGetCString(cf, buf.as_mut_ptr(), buf.len() as isize, UTF8) {
            return None;
        }
        Some(CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned())
    }

    unsafe fn cfstr(s: &str) -> Owned {
        let c = CString::new(s).unwrap_or_default();
        Owned(CFStringCreateWithCString(
            std::ptr::null(),
            c.as_ptr(),
            UTF8,
        ))
    }

    unsafe fn hex(cf: CFTypeRef) -> Option<String> {
        if cf.is_null() || CFGetTypeID(cf) != CFDataGetTypeID() {
            return None;
        }
        let n = CFDataGetLength(cf).max(0) as usize;
        let p = CFDataGetBytePtr(cf);
        if p.is_null() || n == 0 {
            return None;
        }
        let bytes = std::slice::from_raw_parts(p, n);
        Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
    }

    /// Does `code` satisfy the requirement `text` (dynamically valid)?
    unsafe fn satisfies(code: CFTypeRef, text: &str) -> bool {
        let t = cfstr(text);
        let mut req: CFTypeRef = std::ptr::null();
        if SecRequirementCreateWithString(t.0, 0, &mut req) != 0 || req.is_null() {
            return false;
        }
        let req = Owned(req);
        SecCodeCheckValidity(code, 0, req.0) == 0
    }

    unsafe fn guest(g: Guest) -> Option<Owned> {
        let (key, value) = match g {
            Guest::Token(t) => (
                kSecGuestAttributeAudit,
                Owned(CFDataCreate(
                    std::ptr::null(),
                    t.0.as_ptr().cast(),
                    std::mem::size_of_val(&t.0) as isize,
                )),
            ),
            Guest::Pid(pid) => (
                kSecGuestAttributePid,
                // kCFNumberSInt32Type = 3
                Owned(CFNumberCreate(
                    std::ptr::null(),
                    3,
                    (&pid as *const i32).cast(),
                )),
            ),
        };
        if value.0.is_null() {
            return None;
        }
        let attrs = Owned(CFDictionaryCreate(
            std::ptr::null(),
            &key,
            &value.0,
            1,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        ));
        let mut code: CFTypeRef = std::ptr::null();
        if attrs.0.is_null()
            || SecCodeCopyGuestWithAttributes(std::ptr::null(), attrs.0, 0, &mut code) != 0
            || code.is_null()
        {
            return None;
        }
        Some(Owned(code))
    }

    unsafe fn read(code: &Owned) -> Signature {
        let mut info: CFTypeRef = std::ptr::null();
        if SecCodeCopySigningInformation(code.0, SIGNING_INFO, &mut info) != 0 || info.is_null() {
            return Signature::default();
        }
        let info = Owned(info);
        if CFGetTypeID(info.0) != CFDictionaryGetTypeID() {
            return Signature::default();
        }
        let get = |k: CFTypeRef| CFDictionaryGetValue(info.0, k);
        let cdhash = hex(get(kSecCodeInfoUnique));
        let identifier = string(get(kSecCodeInfoIdentifier));
        let team = string(get(kSecCodeInfoTeamIdentifier));
        let apple = satisfies(code.0, "anchor apple");
        let team = if apple {
            Some("apple".to_string())
        } else if team.is_some() && satisfies(code.0, "anchor apple generic") {
            team
        } else {
            None
        };
        let signer = {
            let certs = get(kSecCodeInfoCertificates);
            if !certs.is_null()
                && CFGetTypeID(certs) == CFArrayGetTypeID()
                && CFArrayGetCount(certs) > 0
            {
                let leaf = CFArrayGetValueAtIndex(certs, 0);
                let summary = Owned(SecCertificateCopySubjectSummary(leaf));
                string(summary.0)
            } else {
                None
            }
        };
        let bundle_name = {
            let plist = get(kSecCodeInfoPList);
            if !plist.is_null() && CFGetTypeID(plist) == CFDictionaryGetTypeID() {
                ["CFBundleDisplayName", "CFBundleName"]
                    .iter()
                    .find_map(|k| {
                        let key = cfstr(k);
                        string(CFDictionaryGetValue(plist, key.0)).filter(|s| !s.trim().is_empty())
                    })
            } else {
                None
            }
        };
        let signed = match (team, identifier) {
            (Some(team), Some(identifier)) if !identifier.is_empty() => Some(Signed {
                team,
                identifier,
                signer: signer.unwrap_or_default(),
                bundle_name,
            }),
            _ => None,
        };
        Signature { signed, cdhash }
    }

    pub fn of(g: Guest) -> Signature {
        // SAFETY: CF / Security calls with references we own or borrow for
        // the call.
        unsafe { guest(g).map(|c| read(&c)).unwrap_or_default() }
    }

    pub fn own() -> Signature {
        // SAFETY: as above.
        unsafe {
            let mut code: CFTypeRef = std::ptr::null();
            if SecCodeCopySelf(0, &mut code) != 0 || code.is_null() {
                return Signature::default();
            }
            read(&Owned(code))
        }
    }
}

/// The code signature of a running program.
#[cfg(target_os = "macos")]
pub fn signature_of(g: Guest) -> Signature {
    sec::of(g)
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn signature_of(_g: Guest) -> Signature {
    Signature::default()
}

/// This process's code-directory hash (computed once).
pub fn own_cdhash() -> Option<&'static str> {
    static OWN: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    OWN.get_or_init(|| {
        #[cfg(target_os = "macos")]
        {
            sec::own().cdhash
        }
        #[cfg(windows)]
        {
            crate::win::processes::hash_of(&std::env::current_exe().ok()?)
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            None
        }
    })
    .as_deref()
}

// ---- who is the client? -----------------------------------------------------------

/// Programs that only run other programs: shells, interpreters, launchers.
/// When one of them started `foxlite`, the program behind it can't be told
/// apart from anything else run there — so it is named, but never
/// remembered.
pub fn is_generic(exe: &str) -> bool {
    const NAMES: &[&str] = &[
        // shells
        "sh",
        "bash",
        "zsh",
        "fish",
        "dash",
        "tcsh",
        "csh",
        "ksh",
        "mksh",
        "yash",
        "nu",
        "xonsh",
        "elvish",
        "pwsh",
        "osh",
        "rc",
        "es",
        // launchers and wrappers
        "env",
        "nohup",
        "sudo",
        "su",
        "doas",
        "login",
        "time",
        "nice",
        "caffeinate",
        "script",
        "xargs",
        "exec",
        "timeout",
        "gtimeout",
        "command",
        "make",
        "gmake",
        "just",
        "watch",
        "entr",
        "parallel",
        "flock",
        "launchctl",
        "open",
        "arch",
        "direnv",
        "mise",
        "asdf",
        "rtx",
        "nix",
        "devbox",
        "tmux",
        "screen",
        "zellij",
        "sshd",
        "mosh-server",
        // interpreters, runtimes and their package runners
        "node",
        "nodejs",
        "bun",
        "bunx",
        "deno",
        "npx",
        "npm",
        "pnpm",
        "yarn",
        "corepack",
        "python",
        "pythonw",
        "pypy",
        "uv",
        "uvx",
        "pipx",
        "poetry",
        "ruby",
        "irb",
        "bundle",
        "perl",
        "php",
        "lua",
        "luajit",
        "java",
        "osascript",
        "tclsh",
        "wish",
        "rscript",
        "julia",
        "swift",
        "dotnet",
        "guile",
        "racket",
        "sbcl",
        "ocaml",
        "erl",
        "escript",
        "elixir",
        "groovy",
        "kotlin",
        "scala",
        "jshell",
        "cargo",
        "go",
        // Windows' own
        "cmd",
        "powershell",
        "conhost",
        "openconsole",
        "wscript",
        "cscript",
        "mshta",
        "rundll32",
        "runas",
        "forfiles",
        "wsl",
        "wslhost",
        "py",
        "pyw",
        "winpty",
        "winpty-agent",
        "busybox",
        "gsudo",
    ];
    let file = file_name(exe).to_ascii_lowercase();
    let file = if cfg!(windows) {
        let bare = file.strip_suffix(".exe").or(file.strip_suffix(".com"));
        bare.map(String::from).unwrap_or(file)
    } else {
        file
    };
    // python3.12 → python, node22 → node, perl5.34 → perl, ruby-3.3 → ruby
    let base = file.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.' || c == '-');
    let base = if base.is_empty() { file.as_str() } else { base };
    NAMES.contains(&base) || NAMES.contains(&file.as_str())
}

/// Terminals and their kin: what was run "from" them is the owner typing
/// (or anything started there).
fn terminal_name(exe: &str, sig: &Signature) -> Option<&'static str> {
    const BY_ID: &[(&str, &str)] = &[
        ("com.apple.Terminal", "Terminal"),
        ("com.googlecode.iterm2", "iTerm"),
        ("com.mitchellh.ghostty", "Ghostty"),
        ("com.github.wez.wezterm", "WezTerm"),
        ("org.alacritty", "Alacritty"),
        ("io.alacritty", "Alacritty"),
        ("net.kovidgoyal.kitty", "kitty"),
        ("dev.warp.Warp-Stable", "Warp"),
        ("co.zeit.hyper", "Hyper"),
        ("dev.zed.Zed", "Zed"),
    ];
    if let Some(s) = &sig.signed {
        if let Some((_, n)) = BY_ID.iter().find(|(id, _)| *id == s.identifier) {
            return Some(n);
        }
    }
    #[cfg(windows)]
    {
        const BY_FILE: &[(&str, &str)] = &[
            ("windowsterminal", "Windows Terminal"),
            ("mintty", "mintty"),
            ("conemu", "ConEmu"),
            ("conemu64", "ConEmu"),
            ("alacritty", "Alacritty"),
            ("wezterm-gui", "WezTerm"),
            ("hyper", "Hyper"),
            ("warp", "Warp"),
            ("tabby", "Tabby"),
            ("rio", "Rio"),
            ("sshd", "a remote login (SSH)"),
            ("sshd-session", "a remote login (SSH)"),
        ];
        let of = BY_FILE.iter().find(|(f, _)| is_named(Path::new(exe), f));
        if let Some((_, n)) = of {
            return Some(n);
        }
    }
    let file = Path::new(exe).file_name().and_then(|f| f.to_str())?;
    match file {
        "tmux" => Some("tmux"),
        "screen" => Some("screen"),
        "zellij" => Some("zellij"),
        "sshd" | "sshd-session" | "mosh-server" => Some("a remote login (SSH)"),
        _ => None,
    }
}

/// Is the program at `exe` called `name` (without `.exe`)?
#[cfg(windows)]
fn is_named(exe: &Path, name: &str) -> bool {
    exe.file_stem()
        .and_then(|f| f.to_str())
        .is_some_and(|f| f.eq_ignore_ascii_case(name))
}

/// What the owner calls a shell on Windows.
#[cfg(windows)]
fn shell_name(exe: &str) -> String {
    let name = [
        ("cmd", "Command Prompt"),
        ("powershell", "Windows PowerShell"),
        ("pwsh", "PowerShell"),
        ("bash", "Bash"),
    ]
    .into_iter()
    .find(|(f, _)| is_named(Path::new(exe), f));
    match name {
        Some((_, n)) => n.into(),
        None => super::policy::display_text(&file_name(exe), 40),
    }
}

/// A program that only runs others, by its file's name or by the name its
/// publisher gave the file (a renamed copy is still one); a terminal too,
/// when it runs `foxlite` itself (`wt foxlite …`).
fn runs_others(exe: &str, sig: &Signature) -> bool {
    if is_generic(exe) {
        return true;
    }
    #[cfg(windows)]
    {
        let built_as = crate::win::processes::about(Path::new(exe)).original;
        !built_as.is_empty() && is_generic(&built_as) || terminal_name(exe, sig).is_some()
    }
    #[cfg(not(windows))]
    {
        let _ = sig;
        false
    }
}

/// Who a connection is, as the owner is asked about it and as approvals
/// are remembered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// Approval key: `sig:<team>:<identifier>` (validly signed),
    /// `file:<code hash>:<path>` (not signed by a known developer: this
    /// exact build at this path), or `session:…` (can't be pinned down —
    /// a shell, an interpreter, a background process: allowed until
    /// Foxlite quits at most).
    pub key: String,
    /// Short name (tab group, Settings, the activity log).
    pub name: String,
    /// The prompt's question.
    pub title: String,
    /// The prompt's explanation: signer or path, how it was started.
    pub detail: String,
    /// Executable of the program named.
    pub path: String,
    /// The `foxlite mcp` / `ctl` in between, if any.
    pub via: Option<String>,
    /// "Always Allow" may be offered.
    pub remember: bool,
}

fn file_name(p: &str) -> String {
    Path::new(p)
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or(p)
        .to_string()
}

/// (name, the line saying where it is from) for a real program.
fn describe(exe: &str, sig: &Signature) -> (String, String) {
    let clean = |s: &str, n: usize| super::policy::display_text(s, n);
    match &sig.signed {
        Some(s) => {
            // The sealed Info.plist's name, else the signing identifier (a
            // versioned file name like `2.1.3` says nothing).
            let name = s
                .bundle_name
                .clone()
                .unwrap_or_else(|| s.identifier.clone());
            let who = if s.team == "apple" {
                "Apple".to_string()
            } else if s.signer.is_empty() {
                format!("developer team {}", s.team)
            } else {
                s.signer.clone()
            };
            (
                clean(&name, 60),
                format!(
                    "Signed by {} ({}).\nProgram: {}",
                    clean(&who, 120),
                    clean(&s.identifier, 120),
                    clean(exe, 300)
                ),
            )
        }
        None => (
            clean(&file_name(exe), 60),
            format!(
                "Not signed by a known developer — the program at this path:\n{}",
                clean(exe, 300)
            ),
        ),
    }
}

/// Walk up from `pid` past shells, interpreters and launchers: the first
/// real program (pid, exe) — `None` at launchd.
fn responsible(mut pid: i32) -> Option<(i32, String)> {
    for _ in 0..16 {
        if pid <= 1 {
            return None;
        }
        let exe = exe_of(pid)?;
        if !is_generic(&exe) {
            return Some((pid, exe));
        }
        let (ppid, uid) = parent_and_uid(pid)?;
        if uid != own_uid() {
            return None;
        }
        pid = ppid;
    }
    None
}

/// Who is connecting, from the peer's audit token. The peer is usually
/// `foxlite mcp` / `ctl` — this same program — and then the client is the
/// program that started it: the agent (Claude Code, Codex…) when it ran
/// `foxlite` itself; when a shell or an interpreter did, the program behind
/// that (Terminal, an editor) is named, and the answer can't be remembered.
/// `Err`: the executable can't be read — refused without asking.
pub fn identify(token: &AuditToken, own: &Path) -> Result<Identity, String> {
    let peer = exe_of_token(token).ok_or("the connecting program can't be identified")?;
    // (The signature is read only when the path doesn't settle it.)
    let mut peer_sig = None;
    let ours = same_program(Path::new(&peer), own, None) || {
        let sig = signature_of(Guest::Token(*token));
        let same = same_program(Path::new(&peer), own, sig.cdhash.as_deref());
        peer_sig = Some(sig);
        same
    };
    let (direct_pid, direct, direct_sig, via) = if ours {
        let (ppid, uid) = parent_and_uid(token.pid()).ok_or("the connecting program is gone")?;
        // Still the same process (not exited, not exec'd since): then its
        // parent is the one read above.
        if exe_of_token(token).as_deref() != Some(peer.as_str()) {
            return Err("the connecting program changed while connecting".into());
        }
        if ppid <= 1 {
            let path = super::policy::display_text(&peer, 300);
            return Ok(Identity {
                key: format!("session:background:{peer}"),
                name: "background process".into(),
                title: "Allow a background process to control Foxlite?".into(),
                detail: if cfg!(windows) {
                    format!(
                        "{path} was started by Windows, or by a program that has ended — \
                         Foxlite can't tell what asked for it."
                    )
                } else {
                    format!(
                        "{path} was started by macOS (launchd), not by a program you are \
                         using — Foxlite can't tell what asked for it."
                    )
                },
                path: peer.clone(),
                via: Some(peer),
                remember: false,
            });
        }
        if uid != own_uid() {
            return Err("the connecting program belongs to another user".into());
        }
        let exe = exe_of(ppid).ok_or("the program that started foxlite can't be identified")?;
        let sig = if is_generic(&exe) {
            Signature::default()
        } else {
            signature_of(Guest::Pid(ppid))
        };
        (ppid, exe, sig, Some(peer))
    } else {
        let sig = peer_sig.unwrap_or_else(|| signature_of(Guest::Token(*token)));
        (token.pid(), peer, sig, None)
    };
    if runs_others(&direct, &direct_sig) {
        // A shell or interpreter ran it: name what is behind it, for this
        // run of Foxlite only.
        let up = if is_generic(&direct) || terminal_name(&direct, &direct_sig).is_none() {
            parent_and_uid(direct_pid)
                .filter(|(_, uid)| *uid == own_uid())
                .and_then(|(ppid, _)| responsible(ppid))
        } else {
            Some((direct_pid, direct.clone()))
        };
        let what = super::policy::display_text(&file_name(&direct), 40);
        let (title, name, key_tail) = match &up {
            // (Started from the desktop: that is no program of the owner's.)
            #[cfg(windows)]
            Some((_, exe)) if is_named(Path::new(exe), "explorer") => {
                let shell = shell_name(&direct);
                (
                    format!("Allow programs run from {shell} to control Foxlite?"),
                    shell,
                    exe.clone(),
                )
            }
            Some((pid, exe)) => {
                let sig = signature_of(Guest::Pid(*pid));
                let (app, _) = describe(exe, &sig);
                match terminal_name(exe, &sig) {
                    Some(t) => (
                        format!("Allow programs run from {t} to control Foxlite?"),
                        t.to_string(),
                        exe.clone(),
                    ),
                    None => (
                        format!("Allow programs started by “{app}” to control Foxlite?"),
                        app,
                        exe.clone(),
                    ),
                }
            }
            None => (
                "Allow a background process to control Foxlite?".to_string(),
                "background process".to_string(),
                "none".to_string(),
            ),
        };
        return Ok(Identity {
            key: format!("session:{direct}|{key_tail}"),
            name,
            title,
            detail: format!(
                "The request comes from {what} ({}), a shell, interpreter or launcher{} — \
                 Foxlite can't tell which program asked, so it can only be allowed until Foxlite quits.",
                super::policy::display_text(&direct, 300),
                match &up {
                    Some((_, exe)) => format!(
                        ", started from {}",
                        super::policy::display_text(exe, 300)
                    ),
                    None => String::new(),
                }
            ),
            path: direct,
            via,
            remember: false,
        });
    }
    let (name, detail) = describe(&direct, &direct_sig);
    let key = match (&direct_sig.signed, &direct_sig.cdhash) {
        (Some(s), _) => Some(format!("sig:{}:{}", s.team, s.identifier)),
        (None, Some(h)) => Some(format!("file:{h}:{direct}")),
        (None, None) => None,
    };
    Ok(Identity {
        title: format!("Allow “{name}” to control Foxlite?"),
        remember: key.is_some(),
        key: key.unwrap_or_else(|| format!("session:{direct}")),
        name,
        detail,
        path: direct,
        via,
    })
}

/// A running Foxlite browser (not a `foxlite mcp` / `ctl` client, not an
/// installed web app) of this user, other than this process. (On Windows it
/// is found by its window: `win::incoming::window_for`.)
#[cfg(unix)]
pub fn running_app(own: &Path) -> Option<i32> {
    let me = std::process::id() as i32;
    let uid = own_uid();
    all_pids().into_iter().find(|&pid| {
        if pid == me {
            return false;
        }
        let Some(exe) = exe_of(pid) else {
            return false;
        };
        let name = Path::new(&exe)
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if name != "foxlite" || parent_and_uid(pid).map(|(_, u)| u) != Some(uid) {
            return false;
        }
        if !is_foxlite_exe(Path::new(&exe), own) {
            return false;
        }
        let client = args_of(pid)
            .and_then(|a| a.get(1).cloned())
            .is_some_and(|a| a == "mcp" || a == "ctl");
        !client
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn procargs_layout() {
        let mut buf = 3i32.to_ne_bytes().to_vec();
        buf.extend_from_slice(b"/Applications/Foxlite.app/Contents/MacOS/foxlite\0\0\0\0");
        buf.extend_from_slice(b"foxlite\0mcp\0--x\0HOME=/Users/a\0");
        assert_eq!(
            parse_procargs(&buf).unwrap(),
            vec!["foxlite".to_string(), "mcp".into(), "--x".into()]
        );
        assert!(parse_procargs(&[1, 0]).is_none());
    }

    #[test]
    fn bundles_and_identifiers() {
        assert_eq!(
            bundle_of(Path::new(
                "/Applications/Foxlite.app/Contents/MacOS/foxlite"
            )),
            Some(PathBuf::from("/Applications/Foxlite.app"))
        );
        assert_eq!(bundle_of(Path::new("/usr/local/bin/foxlite")), None);
        let plist = "<plist><dict><key>CFBundleName</key><string>Foxlite</string>\
                     <key>CFBundleIdentifier</key>\n  <string>org.foxlite.app</string></dict></plist>";
        assert_eq!(plist_identifier(plist).as_deref(), Some("org.foxlite.app"));
        assert_eq!(plist_identifier("<plist/>"), None);
    }

    #[cfg(unix)]
    #[test]
    fn this_process_is_visible_to_itself() {
        let me = std::process::id() as i32;
        let exe = exe_of(me).expect("own path");
        assert!(Path::new(&exe).is_absolute());
        let own = std::env::current_exe().unwrap();
        assert!(is_foxlite_exe(Path::new(&exe), &own));
        let (ppid, uid) = parent_and_uid(me).expect("own info");
        assert!(ppid > 0);
        assert_eq!(uid, own_uid());
        assert!(all_pids().contains(&me));
        let args = args_of(me).expect("own args");
        assert!(!args.is_empty());
    }

    #[test]
    fn socket_peers_are_resolved() {
        let (a, b) = crate::agent::sock::Stream::pair().unwrap();
        let (pid, uid) = peer_of(&a).expect("peer");
        assert_eq!(pid, std::process::id() as i32);
        assert_eq!(uid, own_uid());
        drop(b);
    }

    #[cfg(unix)]
    #[test]
    fn audit_tokens_name_this_image() {
        let (a, b) = crate::agent::sock::Stream::pair().unwrap();
        let t = peer_token(&a).expect("token");
        assert_eq!(t.pid(), std::process::id() as i32);
        let exe = exe_of_token(&t).expect("path");
        assert_eq!(Some(exe.clone()), exe_of(t.pid()));
        // A token whose pid version is off names nothing.
        let mut stale = t;
        stale.0[7] = stale.0[7].wrapping_add(1);
        assert_eq!(exe_of_token(&stale), None);
        // Our own code: (at least) a code-directory hash on arm64, and the
        // same one through the token as for ourselves.
        let sig = signature_of(Guest::Token(t));
        if cfg!(target_arch = "aarch64") {
            assert!(sig.cdhash.is_some());
            assert_eq!(sig.cdhash.as_deref(), own_cdhash());
        }
        // The same program by path; another file isn't, whatever its hash.
        let own = std::env::current_exe().unwrap();
        assert!(same_program(Path::new(&exe), &own, None));
        assert!(!same_program(
            Path::new("/bin/zsh"),
            &own,
            Some("0000000000000000000000000000000000000000")
        ));
        drop(b);
    }

    #[test]
    fn shells_interpreters_and_launchers_are_generic() {
        // (However validly signed — /bin/zsh is Apple's own — they only run
        // other programs.)
        assert!(is_generic("/bin/zsh") && is_generic("/usr/bin/env"));
        assert!(is_generic("/opt/homebrew/bin/python3.12"));
        assert!(is_generic("/Users/a/.nvm/versions/node/v22.1.0/bin/node"));
        assert!(is_generic("/Library/Frameworks/Python.framework/Versions/3.12/Resources/Python.app/Contents/MacOS/Python"));
        assert!(is_generic("/usr/bin/ruby") && is_generic("/usr/bin/perl5.34"));
        for real in [
            "/Users/a/.local/share/claude/versions/2.1.3",
            "/opt/homebrew/bin/codex",
            "/Applications/Cursor.app/Contents/MacOS/Cursor",
            "/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal",
        ] {
            assert!(!is_generic(real), "{real}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_programs_are_told_apart_too() {
        for generic in [
            r"C:\Windows\System32\cmd.exe",
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.EXE",
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            r"C:\Program Files\nodejs\node.exe",
            r"C:\Users\a\AppData\Local\Programs\Python\Python313\python3.13.exe",
            r"C:\Program Files\Git\usr\bin\bash.exe",
        ] {
            assert!(is_generic(generic), "{generic}");
        }
        for real in [
            r"C:\Users\a\.local\bin\claude.exe",
            r"C:\Users\a\AppData\Local\Programs\Microsoft VS Code\Code.exe",
            r"C:\Windows\explorer.exe",
        ] {
            assert!(!is_generic(real), "{real}");
        }
        let none = Signature::default();
        let wt = r"C:\Program Files\WindowsApps\Microsoft.WindowsTerminal_1\WindowsTerminal.exe";
        assert_eq!(terminal_name(wt, &none), Some("Windows Terminal"));
        assert!(runs_others(wt, &none) && !is_generic(wt));
        assert_eq!(shell_name(r"C:\Windows\System32\cmd.exe"), "Command Prompt");
        // A copy under another name is still what it was built as.
        let cmd = std::env::temp_dir().join(format!("fx-agent-{}.exe", std::process::id()));
        std::fs::copy(r"C:\Windows\System32\cmd.exe", &cmd).unwrap();
        assert!(runs_others(&cmd.to_string_lossy(), &none));
        let _ = std::fs::remove_file(&cmd);
    }

    #[cfg(windows)]
    #[test]
    fn paths_are_the_ones_people_know() {
        let own = canonical(&std::env::current_exe().unwrap());
        assert!(!own.to_string_lossy().starts_with(r"\\?\"), "{own:?}");
        assert!(own.exists());
        assert!(is_foxlite_exe(&own, &own));
        let other = Path::new(r"C:\Windows\explorer.exe");
        assert!(!is_foxlite_exe(other, &own) && !same_program(other, &own, None));
    }
}
