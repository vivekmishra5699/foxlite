//! Downloading one filter list with the system's NSURLSession: ephemeral (no
//! cookies, no cache, no stored logins), HTTPS all the way — redirects
//! included, the lists decide what loads — and straight to a file, never more
//! than a set number of bytes. The request says "a filter-list updater" and nothing
//! about the user; even the language header NSURLSession would add is fixed.

/// What a server said about the copy it sent, to ask "anything newer?" with.
#[derive(Clone, Default, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Validators {
    pub etag: String,
    pub modified: String,
}

#[derive(Debug, PartialEq)]
pub enum Reply {
    /// The list is in the file; what to ask with next time.
    List(Validators),
    /// Nothing newer than the copy we have.
    NotModified,
}

/// The status line's part of the decision, before any body is read: `None` =
/// go on.
pub(crate) fn refuse(status: isize, expected: i64, cap: u64, conditional: bool) -> Option<String> {
    match status {
        // (`expected` is -1 when the server doesn't say.)
        200 => (expected > cap as i64).then(|| "the list is too large".into()),
        304 if conditional => None,
        _ => Some(format!("the server answered with status {status}")),
    }
}

#[cfg(target_os = "macos")]
pub use mac::get;

#[cfg(windows)]
pub use crate::win::http::get_list as get;

#[cfg(not(any(target_os = "macos", windows)))]
pub fn get(
    _url: &str,
    _have: Option<&Validators>,
    _to: &std::path::Path,
    _cap: u64,
) -> Result<Reply, String> {
    Err("only available on macOS for now".into())
}

#[cfg(target_os = "macos")]
mod mac {
    use std::fs::File;
    use std::io::Write;
    use std::path::Path;
    use std::sync::mpsc::SyncSender;
    use std::sync::Mutex;
    use std::time::Duration;

    use block2::Block;
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
    use objc2::{class, define_class, msg_send, sel, AllocAnyThread, DefinedClass};
    use objc2_foundation::NSString;

    use super::{refuse, Reply, Validators};

    /// No data for this long = give up; and at most this long in all.
    const IDLE_SECS: f64 = 30.0;
    const TOTAL_SECS: f64 = 180.0;

    /// One download's state, filled in on the session's delegate queue.
    struct Ivars {
        cap: u64,
        /// The request asked for "newer than…": 304 is an answer.
        conditional: bool,
        /// (Unit tests talk to a local server.)
        plain_http: bool,
        got: Mutex<Got>,
        tx: Mutex<Option<SyncSender<Result<Reply, String>>>>,
    }

    #[derive(Default)]
    struct Got {
        status: isize,
        validators: Validators,
        file: Option<File>,
        len: u64,
        /// Why we stopped the transfer ourselves, if we did.
        stopped: Option<String>,
    }

    fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }

    define_class!(
        /// Writes at most `cap` bytes: the transfer ends as soon as the list
        /// (or its announced length) passes that.
        #[unsafe(super(NSObject))]
        #[name = "FoxliteBlocklistFetchDelegate"]
        #[ivars = Ivars]
        struct Delegate;

        impl Delegate {
            /// Follow redirects to other HTTPS addresses only. (Refused, the
            /// redirect itself becomes the response: a 3xx status.)
            #[unsafe(method(URLSession:task:willPerformHTTPRedirection:newRequest:completionHandler:))]
            fn will_redirect(
                &self,
                _session: &AnyObject,
                _task: &AnyObject,
                _response: &AnyObject,
                request: &AnyObject,
                handler: &Block<dyn Fn(*const AnyObject)>,
            ) {
                let secure = unsafe {
                    let url: Option<Retained<AnyObject>> = msg_send![request, URL];
                    let scheme: Option<Retained<NSString>> =
                        url.and_then(|u| msg_send![&*u, scheme]);
                    scheme.is_some_and(|s| s.to_string().eq_ignore_ascii_case("https"))
                };
                let next: *const AnyObject = if secure || self.ivars().plain_http {
                    request
                } else {
                    std::ptr::null()
                };
                handler.call((next,));
            }

            #[unsafe(method(URLSession:dataTask:didReceiveResponse:completionHandler:))]
            fn did_receive_response(
                &self,
                _session: &AnyObject,
                _task: &AnyObject,
                response: &AnyObject,
                handler: &Block<dyn Fn(isize)>,
            ) {
                // NSURLSessionResponseCancel / …Allow.
                const CANCEL: isize = 0;
                const ALLOW: isize = 1;
                let ivars = self.ivars();
                let mut got = lock(&ivars.got);
                unsafe {
                    let http: bool = msg_send![response, respondsToSelector: sel!(statusCode)];
                    if http {
                        got.status = msg_send![response, statusCode];
                        got.validators = Validators {
                            etag: header(response, "ETag"),
                            modified: header(response, "Last-Modified"),
                        };
                    }
                    let expected: i64 = msg_send![response, expectedContentLength];
                    got.stopped = refuse(got.status, expected, ivars.cap, ivars.conditional);
                }
                let verdict = if got.stopped.is_some() { CANCEL } else { ALLOW };
                drop(got);
                handler.call((verdict,));
            }

            #[unsafe(method(URLSession:dataTask:didReceiveData:))]
            fn did_receive_data(&self, _session: &AnyObject, task: &AnyObject, data: &AnyObject) {
                let mut got = lock(&self.ivars().got);
                let len: usize = unsafe { msg_send![data, length] };
                let bytes: *const std::ffi::c_void = unsafe { msg_send![data, bytes] };
                if bytes.is_null() || len == 0 {
                    return;
                }
                got.len = got.len.saturating_add(len as u64);
                if got.len > self.ivars().cap {
                    got.stopped = Some("the list is too large".into());
                } else if let Some(file) = &mut got.file {
                    // SAFETY: NSData's own `length` bytes, used before we return.
                    let bytes = unsafe { std::slice::from_raw_parts(bytes as *const u8, len) };
                    if let Err(e) = file.write_all(bytes) {
                        got.stopped = Some(format!("can't write to disk: {e}"));
                    }
                }
                if got.stopped.is_some() {
                    drop(got);
                    let _: () = unsafe { msg_send![task, cancel] };
                }
            }

            #[unsafe(method(URLSession:task:didCompleteWithError:))]
            fn did_complete(&self, _session: &AnyObject, _task: &AnyObject, error: *mut AnyObject) {
                let got = std::mem::take(&mut *lock(&self.ivars().got));
                let reply = if let Some(why) = got.stopped {
                    Err(why)
                } else if let Some(error) = unsafe { error.as_ref() } {
                    let text: Option<Retained<NSString>> =
                        unsafe { msg_send![error, localizedDescription] };
                    Err(text.map_or_else(|| "network error".into(), |t| t.to_string()))
                } else if got.status == 304 {
                    Ok(Reply::NotModified)
                } else {
                    Ok(Reply::List(got.validators))
                };
                if let Some(tx) = lock(&self.ivars().tx).take() {
                    let _ = tx.send(reply);
                }
            }
        }

        unsafe impl NSObjectProtocol for Delegate {}
    );

    /// A response header ("" = not there, or too long to be worth keeping).
    unsafe fn header(response: &AnyObject, name: &str) -> String {
        let value: Option<Retained<NSString>> =
            msg_send![response, valueForHTTPHeaderField: &*NSString::from_str(name)];
        value
            .map(|v| v.to_string())
            .filter(|v| v.len() <= 256)
            .unwrap_or_default()
    }

    /// GET a list into the file `to` (blocking — for a background thread), at
    /// most `cap` bytes; after an error the file is worth nothing. `have`:
    /// what the server said about the copy we already have.
    pub fn get(url: &str, have: Option<&Validators>, to: &Path, cap: u64) -> Result<Reply, String> {
        if !url.starts_with("https://") {
            return Err("not an https address".into());
        }
        get_from(url, have, to, cap, false)
    }

    pub(super) fn get_from(
        url: &str,
        have: Option<&Validators>,
        to: &Path,
        cap: u64,
        plain_http: bool,
    ) -> Result<Reply, String> {
        let file = File::create(to).map_err(|e| format!("can't write to disk: {e}"))?;
        let have = have.filter(|v| !v.etag.is_empty() || !v.modified.is_empty());
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let task = autoreleasepool(|_| unsafe {
            let ns_url: Option<Retained<AnyObject>> =
                msg_send![class!(NSURL), URLWithString: &*NSString::from_str(url)];
            let ns_url = ns_url?;
            let config: Retained<AnyObject> = msg_send![
                class!(NSURLSessionConfiguration),
                ephemeralSessionConfiguration
            ];
            let none = std::ptr::null::<AnyObject>();
            let _: () = msg_send![&*config, setTimeoutIntervalForRequest: IDLE_SECS];
            let _: () = msg_send![&*config, setTimeoutIntervalForResource: TOTAL_SECS];
            let _: () = msg_send![&*config, setHTTPShouldSetCookies: false];
            let _: () = msg_send![&*config, setHTTPCookieStorage: none];
            let _: () = msg_send![&*config, setURLCredentialStorage: none];
            let _: () = msg_send![&*config, setURLCache: none];
            let request: Retained<AnyObject> =
                msg_send![class!(NSMutableURLRequest), requestWithURL: &*ns_url];
            let mut headers = vec![
                ("User-Agent", "Foxlite filter-list updater"),
                ("Accept-Language", "en"),
            ];
            if let Some(v) = have {
                headers.push(("If-None-Match", &v.etag));
                headers.push(("If-Modified-Since", &v.modified));
            }
            for (field, value) in headers.into_iter().filter(|(_, v)| !v.is_empty()) {
                let _: () = msg_send![
                    &*request,
                    setValue: &*NSString::from_str(value),
                    forHTTPHeaderField: &*NSString::from_str(field)
                ];
            }
            let delegate = Delegate::alloc().set_ivars(Ivars {
                cap,
                conditional: have.is_some(),
                plain_http,
                got: Mutex::new(Got {
                    file: Some(file),
                    ..Default::default()
                }),
                tx: Mutex::new(Some(tx)),
            });
            let delegate: Retained<Delegate> = msg_send![super(delegate), init];
            // The session keeps its delegate until it is invalidated, which
            // `finishTasksAndInvalidate` does once the task is over.
            let session: Retained<AnyObject> = msg_send![
                class!(NSURLSession),
                sessionWithConfiguration: &*config,
                delegate: &*delegate,
                delegateQueue: none
            ];
            let task: Option<Retained<AnyObject>> =
                msg_send![&*session, dataTaskWithRequest: &*request];
            if let Some(task) = &task {
                let _: () = msg_send![&**task, resume];
            }
            let _: () = msg_send![&*session, finishTasksAndInvalidate];
            task
        });
        let Some(task) = task else {
            return Err("bad address".into());
        };
        rx.recv_timeout(Duration::from_secs_f64(TOTAL_SECS + 5.0))
            .unwrap_or_else(|_| {
                let _: () = unsafe { msg_send![&*task, cancel] };
                Err("timed out".into())
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_proper_answer_is_read() {
        assert_eq!(refuse(200, -1, 10, false), None);
        assert_eq!(refuse(200, 10, 10, false), None);
        assert!(refuse(200, 11, 10, false).is_some(), "announced too large");
        assert_eq!(refuse(304, -1, 10, true), None);
        assert!(refuse(304, -1, 10, false).is_some(), "we never asked");
        for status in [0, 204, 206, 301, 403, 404, 500] {
            assert!(refuse(status, -1, 10, true).is_some(), "{status}");
        }
    }

    #[cfg(target_os = "macos")]
    mod local_server {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::mpsc::{channel, Receiver};

        use super::super::mac::get_from;
        use super::super::*;

        /// Answers one request per entry of `answers`; hands the requests on.
        fn serve(answers: Vec<String>) -> (String, Receiver<String>) {
            let server = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/list.txt", server.local_addr().unwrap());
            let (tx, rx) = channel();
            std::thread::spawn(move || {
                for answer in answers {
                    let (mut client, _) = server.accept().unwrap();
                    let mut request = Vec::new();
                    let mut buf = [0; 4096];
                    while !request.ends_with(b"\r\n\r\n") {
                        match client.read(&mut buf) {
                            Ok(n) if n > 0 => request.extend_from_slice(&buf[..n]),
                            _ => break,
                        }
                    }
                    let _ = tx.send(String::from_utf8_lossy(&request).into_owned());
                    let _ = client.write_all(answer.as_bytes());
                }
            });
            (url, rx)
        }

        fn answer(head: &str, body: &str) -> String {
            let len = body.len();
            format!("HTTP/1.1 {head}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}")
        }

        #[test]
        fn asks_only_for_news_and_says_nothing_about_the_user() {
            let (url, requests) = serve(vec![
                answer(
                    "200 OK\r\nETag: \"v1\"\r\nLast-Modified: Tue, 18 Aug 2026 20:26:00 GMT\r\nSet-Cookie: id=1",
                    "! list",
                ),
                answer("304 Not Modified", ""),
            ]);
            let file = std::env::temp_dir().join(format!("foxlite-news-{}", std::process::id()));
            let first = get_from(&url, None, &file, 100, true).unwrap();
            assert_eq!(std::fs::read(&file).unwrap(), b"! list");
            let have = Validators {
                etag: "\"v1\"".into(),
                modified: "Tue, 18 Aug 2026 20:26:00 GMT".into(),
            };
            assert_eq!(first, Reply::List(have.clone()));
            let second = get_from(&url, Some(&have), &file, 100, true);
            assert_eq!(second, Ok(Reply::NotModified));
            let _ = std::fs::remove_file(&file);

            let names = |request: String| -> Vec<String> {
                let mut names: Vec<String> = request
                    .lines()
                    .skip(1)
                    .filter_map(|l| Some(l.split_once(':')?.0.to_ascii_lowercase()))
                    .collect();
                names.sort();
                names
            };
            let first = requests.recv().unwrap();
            assert!(first.contains("User-Agent: Foxlite filter-list updater\r\n"));
            assert!(first.contains("Accept-Language: en\r\n"), "{first}");
            let plain = [
                "accept",
                "accept-encoding",
                "accept-language",
                "connection",
                "host",
            ];
            let mut expected: Vec<&str> = plain.into_iter().chain(["user-agent"]).collect();
            assert_eq!(names(first), expected);
            // The second time only the validators are new — no cookie.
            expected.extend(["if-modified-since", "if-none-match"]);
            expected.sort_unstable();
            assert_eq!(names(requests.recv().unwrap()), expected);
        }

        #[test]
        fn refuses_what_is_not_the_list() {
            let big = "x".repeat(200);
            let (url, _requests) = serve(vec![
                answer("200 OK", &big),
                // No length announced: found out while it comes in.
                format!("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{big}"),
                answer("404 Not Found", "<html>"),
                answer("302 Found\r\nLocation: http://127.0.0.1:1/elsewhere", ""),
            ]);
            let file = std::env::temp_dir().join(format!("foxlite-no-{}", std::process::id()));
            let get = |https_only: bool| get_from(&url, None, &file, 100, !https_only).unwrap_err();
            assert!(get(false).contains("too large"));
            assert!(get(false).contains("too large"));
            assert!(get(false).contains("404"));
            assert!(get(true).contains("302"), "a redirect off https");
            assert!(std::fs::read(&file).unwrap().len() <= 100);
            assert!(
                super::super::get(&url, None, &file, 100).is_err(),
                "plain http"
            );
            let _ = std::fs::remove_file(&file);
        }
    }
}
