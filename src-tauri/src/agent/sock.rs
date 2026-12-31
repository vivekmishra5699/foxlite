//! The control socket's plumbing: a Unix domain socket on both systems.
//! Windows has had them since 2018, but Rust's standard library only offers
//! them on Unix; [`Listener`] and [`Stream`] are that small part of it.
//!
//! What differs on Windows, and is dealt with here or by the callers:
//!
//!   - Shutting a socket down doesn't wake a thread of ours that is waiting
//!     to read from it: [`Stream::shutdown`] cancels that read too.
//!   - Clones share one handle (there, cancelling and closing are about
//!     handles).
//!   - Who may connect is decided by the folder's permissions alone.

#[cfg(unix)]
pub use std::os::unix::net::{UnixListener as Listener, UnixStream as Stream};

#[cfg(windows)]
pub use on_windows::{Listener, Stream};

#[cfg(windows)]
mod on_windows {
    use std::io::{self, Read, Write};
    use std::net::Shutdown;
    use std::os::windows::io::{AsRawSocket, FromRawSocket, OwnedSocket, RawSocket};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::time::Duration;

    use windows::Win32::Foundation::{
        SetHandleInformation, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT,
    };
    use windows::Win32::Networking::WinSock::{
        accept, bind, connect, listen, recv, send, setsockopt, shutdown, WSAGetLastError, WSAIoctl,
        WSASocketW, WSAStartup, ADDRESS_FAMILY, AF_UNIX, SD_BOTH, SD_RECEIVE, SD_SEND,
        SEND_RECV_FLAGS, SOCKADDR, SOCKADDR_UN, SOCKET, SOCK_STREAM, SOL_SOCKET, SOMAXCONN,
        SO_RCVTIMEO, SO_SNDTIMEO, WSADATA, WSA_FLAG_NO_HANDLE_INHERIT, WSA_FLAG_OVERLAPPED,
    };
    use windows::Win32::System::IO::CancelIoEx;

    /// `SIO_AF_UNIX_GETPEERPID` (afunix.h): the process at the other end.
    const GET_PEER_PID: u32 = 0x5800_0100;

    fn last_error() -> io::Error {
        io::Error::from_raw_os_error(unsafe { WSAGetLastError() }.0)
    }

    /// A new socket; closed by its owner, and never handed to a program we
    /// start.
    fn socket() -> io::Result<OwnedSocket> {
        static STARTED: OnceLock<i32> = OnceLock::new();
        // (For the process's whole life: never cleaned up.)
        let failed = *STARTED.get_or_init(|| {
            let mut data = WSADATA::default();
            unsafe { WSAStartup(0x0202, &mut data) }
        });
        if failed != 0 {
            return Err(io::Error::from_raw_os_error(failed));
        }
        let flags = WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT;
        let s = unsafe { WSASocketW(AF_UNIX as i32, SOCK_STREAM.0, 0, None, 0, flags) }
            .map_err(|_| last_error())?;
        Ok(own(s))
    }

    fn own(s: SOCKET) -> OwnedSocket {
        unsafe { OwnedSocket::from_raw_socket(s.0 as RawSocket) }
    }

    fn raw(s: &OwnedSocket) -> SOCKET {
        SOCKET(s.as_raw_socket() as usize)
    }

    fn address(path: &Path) -> io::Result<SOCKADDR_UN> {
        let mut a = SOCKADDR_UN {
            sun_family: ADDRESS_FAMILY(AF_UNIX),
            ..Default::default()
        };
        // UTF-8, and one byte for the end.
        let text = path
            .to_str()
            .filter(|t| !t.is_empty() && t.len() < a.sun_path.len() && !t.contains('\0'))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "not a usable socket path")
            })?;
        for (to, from) in a.sun_path.iter_mut().zip(text.bytes()) {
            *to = from as _;
        }
        Ok(a)
    }

    #[derive(Debug)]
    pub struct Listener(OwnedSocket);

    impl Listener {
        pub fn bind(path: impl AsRef<Path>) -> io::Result<Listener> {
            let a = address(path.as_ref())?;
            let s = socket()?;
            unsafe {
                if bind(raw(&s), sockaddr(&a), size_of::<SOCKADDR_UN>() as i32) != 0 {
                    return Err(last_error());
                }
                if listen(raw(&s), SOMAXCONN as i32) != 0 {
                    let e = last_error();
                    let _ = std::fs::remove_file(path);
                    return Err(e);
                }
            }
            Ok(Listener(s))
        }

        pub fn accept(&self) -> io::Result<Stream> {
            let s = unsafe { accept(raw(&self.0), None, None) }.map_err(|_| last_error())?;
            let s = own(s);
            let _ =
                unsafe { SetHandleInformation(handle(&s), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) };
            Ok(Stream::new(s))
        }

        pub fn incoming(&self) -> impl Iterator<Item = io::Result<Stream>> + '_ {
            std::iter::repeat_with(|| self.accept())
        }
    }

    fn sockaddr(a: &SOCKADDR_UN) -> *const SOCKADDR {
        std::ptr::from_ref(a).cast()
    }

    fn handle(s: &OwnedSocket) -> HANDLE {
        HANDLE(s.as_raw_socket() as *mut _)
    }

    /// What a call that moves bytes answered: how many, or -1.
    fn moved(n: i32) -> io::Result<usize> {
        usize::try_from(n).map_err(|_| last_error())
    }

    /// How long reading (`SO_RCVTIMEO`) or writing (`SO_SNDTIMEO`) may wait.
    fn set_timeout(s: &OwnedSocket, which: i32, t: Option<Duration>) -> io::Result<()> {
        // In milliseconds; 0 is no limit.
        let ms = t.map_or(0, |t| t.as_millis().clamp(1, u32::MAX.into()) as u32);
        match unsafe { setsockopt(raw(s), SOL_SOCKET, which, Some(&ms.to_ne_bytes())) } {
            0 => Ok(()),
            _ => Err(last_error()),
        }
    }

    #[derive(Debug)]
    struct Shared {
        socket: OwnedSocket,
        /// We stopped reading (`shutdown`).
        closed: AtomicBool,
    }

    #[derive(Debug)]
    pub struct Stream(Arc<Shared>);

    impl Stream {
        fn new(socket: OwnedSocket) -> Stream {
            Stream(Arc::new(Shared {
                socket,
                closed: AtomicBool::new(false),
            }))
        }

        pub fn connect(path: impl AsRef<Path>) -> io::Result<Stream> {
            let a = address(path.as_ref())?;
            let s = socket()?;
            if unsafe { connect(raw(&s), sockaddr(&a), size_of::<SOCKADDR_UN>() as i32) } != 0 {
                return Err(last_error());
            }
            Ok(Stream::new(s))
        }

        pub fn try_clone(&self) -> io::Result<Stream> {
            Ok(Stream(self.0.clone()))
        }

        pub fn set_read_timeout(&self, t: Option<Duration>) -> io::Result<()> {
            set_timeout(&self.0.socket, SO_RCVTIMEO, t)
        }

        pub fn set_write_timeout(&self, t: Option<Duration>) -> io::Result<()> {
            set_timeout(&self.0.socket, SO_SNDTIMEO, t)
        }

        pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
            let reading = how != Shutdown::Write;
            if reading {
                self.0.closed.store(true, Ordering::SeqCst);
            }
            let how = match how {
                Shutdown::Read => SD_RECEIVE,
                Shutdown::Write => SD_SEND,
                Shutdown::Both => SD_BOTH,
            };
            let done = match unsafe { shutdown(raw(&self.0.socket), how) } {
                0 => Ok(()),
                _ => Err(last_error()),
            };
            if reading {
                // A read that began before; one that begins now ends at once.
                let _ = unsafe { CancelIoEx(handle(&self.0.socket), None) };
            }
            done
        }

        /// The process that made (or accepted) the connection.
        pub fn peer_pid(&self) -> Option<u32> {
            let mut pid = 0u32;
            let mut got = 0u32;
            let failed = unsafe {
                WSAIoctl(
                    raw(&self.0.socket),
                    GET_PEER_PID,
                    None,
                    0,
                    Some(std::ptr::from_mut(&mut pid).cast()),
                    size_of::<u32>() as u32,
                    &mut got,
                    None,
                    None,
                )
            };
            // (`got` stays 0 even when it answered.)
            (failed == 0 && pid != 0).then_some(pid)
        }

        /// Two ends of one connection (for tests).
        #[cfg(debug_assertions)]
        pub fn pair() -> io::Result<(Stream, Stream)> {
            let path = std::env::temp_dir().join(format!("fx-{}.sock", unique()));
            let l = Listener::bind(&path)?;
            let a = Stream::connect(&path)?;
            let b = l.accept()?;
            let _ = std::fs::remove_file(&path);
            Ok((a, b))
        }
    }

    /// A name nothing else has.
    #[cfg(debug_assertions)]
    fn unique() -> String {
        static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let now = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
        format!("{}-{:x}-{n}", std::process::id(), now.as_nanos() as u64)
    }

    impl Read for &Stream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let closed = || self.0.closed.load(Ordering::SeqCst);
            if closed() {
                return Ok(0);
            }
            let n = unsafe { recv(raw(&self.0.socket), buf, SEND_RECV_FLAGS(0)) };
            match moved(n) {
                Err(_) if closed() => Ok(0),
                r => r,
            }
        }
    }

    impl Write for &Stream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            moved(unsafe { send(raw(&self.0.socket), buf, SEND_RECV_FLAGS(0)) })
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Read for Stream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            (&*self).read(buf)
        }
    }

    impl Write for Stream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            (&*self).write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::time::Instant;

        fn scratch(name: &str) -> std::path::PathBuf {
            let d = std::env::temp_dir().join(format!("fx-{}{name}", unique()));
            std::fs::create_dir_all(&d).unwrap();
            d
        }

        #[test]
        fn both_ends_talk_and_say_who_they_are() {
            // (An account name needn't be ASCII.)
            let dir = scratch("-Zoë-ключ");
            let path = dir.join("s.sock");
            let l = Listener::bind(&path).unwrap();
            let mut a = Stream::connect(&path).unwrap();
            let mut b = l.incoming().next().unwrap().unwrap();
            a.write_all(b"hello").unwrap();
            let mut got = [0u8; 5];
            b.read_exact(&mut got).unwrap();
            assert_eq!(&got, b"hello");
            assert_eq!(a.peer_pid(), Some(std::process::id()));
            assert_eq!(b.peer_pid(), Some(std::process::id()));
            // The other end is gone: the end of the stream.
            drop(a);
            assert_eq!(b.read(&mut got).unwrap(), 0);
            // Nobody listens any more, though the file is still there.
            drop((b, l));
            assert!(path.exists() && Stream::connect(&path).is_err());
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn waiting_ends_with_time_and_with_shutdown() {
            let (a, b) = Stream::pair().unwrap();
            a.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
            let e = (&a).read(&mut [0u8; 4]).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::TimedOut);
            a.set_read_timeout(None).unwrap();
            let waiting = a.try_clone().unwrap();
            let t = std::thread::spawn(move || (&waiting).read(&mut [0u8; 4]));
            std::thread::sleep(Duration::from_millis(100));
            let started = Instant::now();
            a.shutdown(Shutdown::Both).unwrap();
            assert_eq!(t.join().unwrap().unwrap(), 0);
            assert!(started.elapsed() < Duration::from_secs(5));
            assert_eq!((&a).read(&mut [0u8; 4]).unwrap(), 0);
            assert_eq!((&b).read(&mut [0u8; 4]).unwrap(), 0);
        }

        #[test]
        fn paths_that_dont_fit_are_refused() {
            let long = std::env::temp_dir().join("x".repeat(110));
            let e = Listener::bind(long).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
        }
    }
}
