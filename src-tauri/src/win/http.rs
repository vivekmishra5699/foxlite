//! One `https` GET with the system's WinHTTP — the filter lists, the update
//! check, a web app's icon: no cookies, no cache, no stored logins, and
//! `https` all the way, redirects included. Blocks; call it off the main thread.

use std::ffi::c_void;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::*;

use super::Wide;
use crate::blocklist::fetch::{refuse, Reply, Validators};

struct Handle(*mut c_void);

impl Handle {
    fn new(h: *mut c_void) -> Result<Handle, String> {
        if h.is_null() {
            Err(why(&windows::core::Error::from_win32()))
        } else {
            Ok(Handle(h))
        }
    }

    fn set(&self, option: u32, value: u32) {
        let _ = unsafe { WinHttpSetOption(Some(self.0), option, Some(&value.to_ne_bytes())) };
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// WinHTTP's errors, for people.
fn why(e: &windows::core::Error) -> String {
    match e.code().0 as u32 & 0xffff {
        12002 => "The server took too long to answer.".into(),
        12007 => "The server could not be found.".into(),
        12029 | 12030 => "Could not connect to the server.".into(),
        12175 | 12037 | 12038 | 12044 | 12045 | 12157 | 12169 => {
            "The connection to the server isn't secure.".into()
        }
        n => format!("Network error {n}"),
    }
}

struct Ask<'a> {
    url: &'a str,
    headers: &'a [(&'a str, &'a str)],
    /// No data for this long: give up.
    idle: Duration,
    /// And at most this long in all.
    total: Duration,
    /// An address without encryption will do (a site that has none; the
    /// local server of a test).
    plain_http: bool,
}

struct Head {
    status: u32,
    /// -1: the server doesn't say.
    length: i64,
    etag: String,
    modified: String,
}

/// `head` sees the answer's status before any of the body is read, and may
/// refuse it or say there is no need for the body; `body` gets the bytes.
fn get_with(
    ask: &Ask,
    head: impl FnOnce(&Head) -> Result<bool, String>,
    mut body: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<Head, String> {
    let started = Instant::now();
    let url = url::Url::parse(ask.url).map_err(|_| "Not a web address".to_string())?;
    let secure = url.scheme() == "https";
    if !secure && !(ask.plain_http && url.scheme() == "http") {
        return Err("Not a secure address".into());
    }
    let host = url.host_str().ok_or("Not a web address")?;
    let port = url.port_or_known_default().unwrap_or(443);
    let mut path = url.path().to_string();
    if let Some(q) = url.query() {
        path.push('?');
        path.push_str(q);
    }
    let agent = ask
        .headers
        .iter()
        .find(|(k, _)| *k == "User-Agent")
        .map_or("Foxlite", |(_, v)| v);
    unsafe {
        let session = Handle::new(WinHttpOpen(
            Wide::new(agent).p(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))?;
        let idle = ask.idle.as_millis() as i32;
        let _ = WinHttpSetTimeouts(session.0, idle, idle, idle, idle);
        // gzip and deflate, undone by WinHTTP.
        session.set(WINHTTP_OPTION_DECOMPRESSION, 3);
        let connection = Handle::new(WinHttpConnect(session.0, Wide::new(host).p(), port, 0))?;
        let request = Handle::new(WinHttpOpenRequest(
            connection.0,
            windows::core::w!("GET"),
            Wide::new(&path).p(),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            if secure {
                WINHTTP_FLAG_SECURE
            } else {
                WINHTTP_OPEN_REQUEST_FLAGS(0)
            },
        ))?;
        request.set(
            WINHTTP_OPTION_DISABLE_FEATURE,
            WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION,
        );
        // A redirect away from https isn't followed: it is the answer then.
        request.set(
            WINHTTP_OPTION_REDIRECT_POLICY,
            WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
        );
        for (k, v) in ask.headers {
            // (A line break in one would start another.)
            if *k == "User-Agent" || v.contains(['\r', '\n']) {
                continue;
            }
            let line: Vec<u16> = format!("{k}: {v}").encode_utf16().collect();
            WinHttpAddRequestHeaders(
                request.0,
                &line,
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            )
            .map_err(|e| why(&e))?;
        }
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(|e| why(&e))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|e| why(&e))?;

        let answer = Head {
            status: header(&request, WINHTTP_QUERY_STATUS_CODE)
                .parse()
                .unwrap_or(0),
            length: header(&request, WINHTTP_QUERY_CONTENT_LENGTH)
                .parse()
                .unwrap_or(-1),
            etag: header(&request, WINHTTP_QUERY_ETAG),
            modified: header(&request, WINHTTP_QUERY_LAST_MODIFIED),
        };
        if !head(&answer)? {
            return Ok(answer);
        }
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            if started.elapsed() > ask.total {
                return Err("The server took too long to answer.".into());
            }
            let mut n = 0u32;
            WinHttpReadData(
                request.0,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
                &mut n,
            )
            .map_err(|e| why(&e))?;
            if n == 0 {
                return Ok(answer);
            }
            body(&buf[..n as usize])?;
        }
    }
}

/// A header of the answer ("" if it has none).
unsafe fn header(request: &Handle, which: u32) -> String {
    let mut bytes = 0u32;
    let _ = WinHttpQueryHeaders(
        request.0,
        which,
        PCWSTR::null(),
        None,
        &mut bytes,
        std::ptr::null_mut(),
    );
    if bytes == 0 || bytes > 64 * 1024 {
        return String::new();
    }
    let mut buf = vec![0u16; bytes as usize / 2 + 1];
    let got = WinHttpQueryHeaders(
        request.0,
        which,
        PCWSTR::null(),
        Some(buf.as_mut_ptr() as *mut c_void),
        &mut bytes,
        std::ptr::null_mut(),
    );
    match got {
        Ok(()) => String::from_utf16_lossy(&buf[..bytes as usize / 2])
            .trim()
            .to_string(),
        Err(_) => String::new(),
    }
}

// ---- filter lists ----------------------------------------------------------------

/// `blocklist::fetch::get`: the list at `url` into the file `to`, never more
/// than `cap` bytes.
pub fn get_list(
    url: &str,
    have: Option<&Validators>,
    to: &Path,
    cap: u64,
) -> Result<Reply, String> {
    list(url, have, to, cap, false)
}

fn list(
    url: &str,
    have: Option<&Validators>,
    to: &Path,
    cap: u64,
    plain_http: bool,
) -> Result<Reply, String> {
    let mut headers = vec![
        ("User-Agent", "Foxlite filter-list updater"),
        ("Accept-Language", "en"),
    ];
    let mut conditional = false;
    if let Some(have) = have {
        for (field, value) in [
            ("If-None-Match", &have.etag),
            ("If-Modified-Since", &have.modified),
        ] {
            if !value.is_empty() {
                headers.push((field, value));
                conditional = true;
            }
        }
    }
    let ask = Ask {
        url,
        headers: &headers,
        idle: Duration::from_secs(30),
        total: Duration::from_secs(180),
        plain_http,
    };
    let mut file = std::fs::File::create(to).map_err(|e| e.to_string())?;
    let mut len = 0u64;
    let answer = get_with(
        &ask,
        |h| match refuse(h.status as isize, h.length, cap, conditional) {
            Some(no) => Err(no),
            None => Ok(h.status == 200),
        },
        |bytes| {
            len += bytes.len() as u64;
            if len > cap {
                return Err("the list is too large".into());
            }
            file.write_all(bytes).map_err(|e| e.to_string())
        },
    )?;
    if answer.status == 304 {
        return Ok(Reply::NotModified);
    }
    file.flush().map_err(|e| e.to_string())?;
    let short = |s: String| if s.len() <= 256 { s } else { String::new() };
    Ok(Reply::List(Validators {
        etag: short(answer.etag),
        modified: short(answer.modified),
    }))
}

// ---- a site's manifest and icon --------------------------------------------------

/// What a site that is being installed has at `url`: at most `cap` bytes.
pub fn get_small(url: &str, cap: usize, idle: Duration) -> Result<Vec<u8>, String> {
    let ask = Ask {
        url,
        headers: &[("User-Agent", "Mozilla/5.0"), ("Accept", "*/*")],
        idle,
        total: idle * 2,
        plain_http: true,
    };
    let mut all = Vec::new();
    get_with(
        &ask,
        |h| match h.status {
            200..=299 if h.length > cap as i64 => Err("too large".into()),
            200..=299 => Ok(true),
            code => Err(format!("status {code}")),
        },
        |bytes| {
            all.extend_from_slice(bytes);
            if all.len() > cap {
                return Err("too large".into());
            }
            Ok(())
        },
    )?;
    Ok(all)
}

// ---- the update check -------------------------------------------------------------

/// `update::fetch`: GitHub's answer at `url`, on a thread of its own.
pub fn get_release_list(
    url: &str,
    max: usize,
    done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>,
) {
    let url = url.to_string();
    let _ = std::thread::Builder::new()
        .name("foxlite-update".into())
        .spawn(move || {
            let agent = format!("Foxlite/{} (update check)", env!("CARGO_PKG_VERSION"));
            let ask = Ask {
                url: &url,
                headers: &[
                    ("Accept", "application/vnd.github+json"),
                    ("X-GitHub-Api-Version", "2022-11-28"),
                    ("User-Agent", &agent),
                ],
                idle: Duration::from_secs(20),
                total: Duration::from_secs(60),
                // (The self-test's stand-in for GitHub is on this machine.)
                plain_http: cfg!(debug_assertions),
            };
            let mut all = Vec::new();
            let got = get_with(
                &ask,
                |h| match h.status {
                    200..=299 => Ok(true),
                    code => Err(format!("GitHub answered with status {code}")),
                },
                |bytes| {
                    all.extend_from_slice(bytes);
                    if all.len() > max {
                        return Err("Reply too large".into());
                    }
                    Ok(())
                },
            );
            done(match got {
                Ok(_) if all.is_empty() => Err("Empty reply".into()),
                Ok(_) => Ok(all),
                Err(e) => Err(e),
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;

    /// A server for one request: (its address, what it was asked).
    fn serve(answer: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}/list.txt?a=1", l.local_addr().unwrap());
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = s.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
            }
            let _ = s.write_all(answer.as_bytes());
            String::from_utf8_lossy(&got).into_owned()
        });
        (at, t)
    }

    fn file(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("foxlite-http-{name}-{}", std::process::id()))
    }

    #[test]
    fn downloads_a_list_and_says_little_about_itself() {
        let (at, server) = serve(
            "HTTP/1.1 200 OK\r\nETag: \"abc\"\r\nLast-Modified: Mon, 01 Jan 2024 00:00:00 GMT\r\n\
             Set-Cookie: id=1\r\nContent-Length: 11\r\nConnection: close\r\n\r\n||ads.test^",
        );
        let to = file("ok");
        let got = list(&at, None, &to, 100, true).unwrap();
        assert_eq!(
            got,
            Reply::List(Validators {
                etag: "\"abc\"".into(),
                modified: "Mon, 01 Jan 2024 00:00:00 GMT".into(),
            })
        );
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "||ads.test^");
        let asked = server.join().unwrap();
        assert!(asked.starts_with("GET /list.txt?a=1 HTTP/1.1"), "{asked}");
        assert!(asked.contains("User-Agent: Foxlite filter-list updater"));
        assert!(asked.contains("Accept-Language: en\r\n"));
        assert!(!asked.contains("Cookie"));
        let _ = std::fs::remove_file(to);
    }

    #[test]
    fn asks_for_newer_only_and_stops_at_the_limit() {
        let have = Validators {
            etag: "\"abc\"".into(),
            modified: String::new(),
        };
        let to = file("304");
        let (at, server) = serve("HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n");
        assert_eq!(
            list(&at, Some(&have), &to, 100, true),
            Ok(Reply::NotModified)
        );
        assert!(server.join().unwrap().contains("If-None-Match: \"abc\""));

        let (at, _s) =
            serve("HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n||ads.test^");
        let said = list(&at, None, &to, 5, true).unwrap_err();
        assert_eq!(said, "the list is too large");
        // …also when the server doesn't say how long it is.
        let (at, _s) = serve("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n||ads.test^");
        let said = list(&at, None, &to, 5, true).unwrap_err();
        assert_eq!(said, "the list is too large");
        let _ = std::fs::remove_file(to);
    }

    #[test]
    fn plain_http_is_refused() {
        assert!(get_list("http://127.0.0.1:9/x", None, &file("no"), 5).is_err());
        assert!(get_list("file:///c:/x", None, &file("no"), 5).is_err());
        let _ = std::fs::remove_file(file("no"));
    }
}
