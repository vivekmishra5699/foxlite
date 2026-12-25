//! macOS pieces of the web-app feature: fetching a manifest or icon with
//! NSURLSession, finding Foxlite through LaunchServices, registering a new
//! app, the running copies of an app, and the install / uninstall sheets.

use std::cell::Cell;
use std::path::Path;
use std::sync::mpsc::SyncSender;
use std::sync::Mutex;
use std::time::Duration;

use block2::{Block, RcBlock};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{class, define_class, msg_send, sel, AllocAnyThread, DefinedClass};
use objc2_foundation::{ns_string, NSPoint, NSRect, NSSize, NSString};

unsafe fn string(obj: Option<Retained<NSString>>) -> Option<String> {
    obj.map(|s| s.to_string()).filter(|s| !s.is_empty())
}

// ---- fetching -------------------------------------------------------------------

type Reply = Result<Vec<u8>, String>;

/// One fetch's state, filled in on the session's delegate queue.
pub struct FetchIvars {
    cap: usize,
    body: Mutex<Vec<u8>>,
    /// Why the transfer was stopped by us (status, size), if it was.
    stopped: Mutex<Option<String>>,
    tx: Mutex<Option<SyncSender<Reply>>>,
}

define_class!(
    /// NSURLSession delegate that keeps at most `cap` bytes: the transfer
    /// is cancelled as soon as the body (or its announced length) passes
    /// the cap, so a huge response never sits in memory.
    #[unsafe(super(NSObject))]
    #[name = "FoxliteWebAppFetchDelegate"]
    #[ivars = FetchIvars]
    struct FetchDelegate;

    impl FetchDelegate {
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
            let why = unsafe { refuse_response(response, self.ivars().cap) };
            let verdict = match why {
                Some(why) => {
                    *lock(&self.ivars().stopped) = Some(why);
                    CANCEL
                }
                None => ALLOW,
            };
            handler.call((verdict,));
        }

        #[unsafe(method(URLSession:dataTask:didReceiveData:))]
        fn did_receive_data(&self, _session: &AnyObject, task: &AnyObject, data: &AnyObject) {
            let ivars = self.ivars();
            let mut body = lock(&ivars.body);
            let len: usize = unsafe { msg_send![data, length] };
            if body.len().saturating_add(len) > ivars.cap {
                body.clear();
                drop(body);
                *lock(&ivars.stopped) = Some("too large".into());
                let _: () = unsafe { msg_send![task, cancel] };
                return;
            }
            let bytes: *const std::ffi::c_void = unsafe { msg_send![data, bytes] };
            if !bytes.is_null() && len > 0 {
                body.extend_from_slice(unsafe { std::slice::from_raw_parts(bytes as *const u8, len) });
            }
        }

        #[unsafe(method(URLSession:task:didCompleteWithError:))]
        fn did_complete(&self, _session: &AnyObject, _task: &AnyObject, error: *mut AnyObject) {
            let ivars = self.ivars();
            let body = std::mem::take(&mut *lock(&ivars.body));
            let reply = if let Some(why) = lock(&ivars.stopped).take() {
                Err(why)
            } else if let Some(error) = unsafe { error.as_ref() } {
                let text: Option<Retained<NSString>> =
                    unsafe { msg_send![error, localizedDescription] };
                Err(unsafe { string(text) }.unwrap_or_else(|| "network error".into()))
            } else if body.is_empty() {
                Err("empty".into())
            } else {
                Ok(body)
            };
            if let Some(tx) = lock(&ivars.tx).take() {
                let _ = tx.send(reply);
            }
        }
    }

    unsafe impl NSObjectProtocol for FetchDelegate {}
);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Why a response is refused before its body is read: not a 2xx, or a
/// `Content-Length` over the cap.
unsafe fn refuse_response(response: &AnyObject, cap: usize) -> Option<String> {
    let http: bool = msg_send![response, respondsToSelector: sel!(statusCode)];
    if http {
        let code: isize = msg_send![response, statusCode];
        if !(200..300).contains(&code) {
            return Some(format!("status {code}"));
        }
    }
    // -1 (NSURLResponseUnknownLength) when the server doesn't say.
    let expected: i64 = msg_send![response, expectedContentLength];
    (expected > cap as i64).then(|| "too large".into())
}

/// GET `url` (blocking; never call on the main thread): the body, at most
/// `cap` bytes — the transfer stops as soon as it would pass that. An
/// ephemeral session — no cookies, no cache shared with anything — like a
/// first visit.
pub fn fetch(url: &str, cap: usize, timeout_secs: f64) -> Result<Vec<u8>, String> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<Reply>(1);
    let task = autoreleasepool(|_| unsafe {
        let ns_url: Option<Retained<AnyObject>> =
            msg_send![class!(NSURL), URLWithString: &*NSString::from_str(url)];
        let Some(ns_url) = ns_url else {
            let _ = tx.send(Err("bad address".into()));
            return None;
        };
        let config: Retained<AnyObject> = msg_send![
            class!(NSURLSessionConfiguration),
            ephemeralSessionConfiguration
        ];
        let _: () = msg_send![&*config, setTimeoutIntervalForRequest: timeout_secs];
        let _: () = msg_send![&*config, setTimeoutIntervalForResource: timeout_secs * 2.0];
        let _: () = msg_send![&*config, setHTTPShouldSetCookies: false];
        let delegate = FetchDelegate::alloc().set_ivars(FetchIvars {
            cap,
            body: Mutex::new(Vec::new()),
            stopped: Mutex::new(None),
            tx: Mutex::new(Some(tx)),
        });
        let delegate: Retained<FetchDelegate> = msg_send![super(delegate), init];
        // The session keeps its delegate until it is invalidated, which
        // `finishTasksAndInvalidate` does once the task is over.
        let session: Retained<AnyObject> = msg_send![
            class!(NSURLSession),
            sessionWithConfiguration: &*config,
            delegate: &*delegate,
            delegateQueue: std::ptr::null::<AnyObject>()
        ];
        let request: Retained<AnyObject> =
            msg_send![class!(NSURLRequest), requestWithURL: &*ns_url];
        let task: Option<Retained<AnyObject>> =
            msg_send![&*session, dataTaskWithRequest: &*request];
        if let Some(task) = &task {
            let _: () = msg_send![&**task, resume];
        }
        let _: () = msg_send![&*session, finishTasksAndInvalidate];
        task
    });
    let reply = rx
        .recv_timeout(Duration::from_secs_f64(timeout_secs * 2.0 + 2.0))
        .unwrap_or_else(|_| Err("timed out".into()));
    if reply.is_err() {
        if let Some(task) = task {
            // Gave up waiting: don't let it keep downloading.
            let _: () = unsafe { msg_send![&*task, cancel] };
        }
    }
    reply
}

// ---- bundles and LaunchServices ---------------------------------------------------
//
// (Foxlite is never looked up by its bundle identifier: Foxlite is signed
// ad-hoc, so any app on the Mac could claim that identifier. A web app only
// copies Foxlite from the path the running Foxlite recorded — see
// `super::current_source`.)

unsafe fn bundle_at(path: &Path) -> Option<Retained<AnyObject>> {
    msg_send![
        class!(NSBundle),
        bundleWithPath: &*NSString::from_str(&path.to_string_lossy())
    ]
}

/// `CFBundleShortVersionString` of the bundle holding executable `exe`
/// (`None` for an executable outside a bundle).
pub fn version_of_exe(exe: &Path) -> Option<String> {
    let app = exe.parent()?.parent()?.parent()?;
    if app.extension().is_none_or(|x| x != "app") {
        return None;
    }
    autoreleasepool(|_| unsafe {
        let b = bundle_at(app)?;
        let v: *mut AnyObject = msg_send![
            &*b,
            objectForInfoDictionaryKey: ns_string!("CFBundleShortVersionString")
        ];
        let v = v.as_ref()?;
        let is_str: bool = msg_send![v, isKindOfClass: class!(NSString)];
        is_str.then(|| (*(v as *const AnyObject as *const NSString)).to_string())
    })
}

/// The running app's bundle identifier (`None` for a bare executable).
pub fn own_bundle_id() -> Option<String> {
    autoreleasepool(|_| unsafe {
        let b: Option<Retained<AnyObject>> = msg_send![class!(NSBundle), mainBundle];
        let id: Option<Retained<NSString>> = msg_send![&*b?, bundleIdentifier];
        string(id)
    })
}

#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    /// `LSRegisterURL(CFURLRef, Boolean)`.
    fn LSRegisterURL(url: *const std::ffi::c_void, update: u8) -> i32;
}

/// Tell LaunchServices about a new app now, so Launchpad and Spotlight list
/// it without waiting to come across it.
pub fn register(app: &Path) {
    autoreleasepool(|_| unsafe {
        let url: Option<Retained<AnyObject>> = msg_send![
            class!(NSURL),
            fileURLWithPath: &*NSString::from_str(&app.to_string_lossy())
        ];
        if let Some(url) = url {
            // NSURL and CFURLRef are toll-free bridged.
            let status = LSRegisterURL(Retained::as_ptr(&url) as *const std::ffi::c_void, 1);
            crate::dbg_log!("web app: registered {} ({status})", app.display());
        }
    })
}

unsafe fn running_apps(bundle_id: &str) -> Vec<Retained<AnyObject>> {
    let list: Option<Retained<AnyObject>> = msg_send![
        class!(NSRunningApplication),
        runningApplicationsWithBundleIdentifier: &*NSString::from_str(bundle_id)
    ];
    let Some(list) = list else {
        return Vec::new();
    };
    let n: usize = msg_send![&*list, count];
    (0..n)
        .filter_map(|i| {
            let a: *mut AnyObject = msg_send![&*list, objectAtIndex: i];
            Retained::retain(a)
        })
        .collect()
}

/// Process ids of running copies of app `bundle_id`.
pub fn running(bundle_id: &str) -> Vec<i32> {
    autoreleasepool(|_| unsafe {
        running_apps(bundle_id)
            .iter()
            .map(|a| msg_send![&**a, processIdentifier])
            .collect()
    })
}

/// Ask running copies of app `bundle_id` to quit (`force`: right away).
pub fn terminate(bundle_id: &str, force: bool) {
    autoreleasepool(|_| unsafe {
        for a in running_apps(bundle_id) {
            let _: bool = if force {
                msg_send![&*a, forceTerminate]
            } else {
                msg_send![&*a, terminate]
            };
        }
    })
}

// ---- sheets -----------------------------------------------------------------------

unsafe fn image_from_png(png: &[u8]) -> Option<Retained<AnyObject>> {
    let data: Retained<AnyObject> = msg_send![
        class!(NSData),
        dataWithBytes: png.as_ptr() as *const std::ffi::c_void,
        length: png.len()
    ];
    msg_send![msg_send![class!(NSImage), alloc], initWithData: &*data]
}

unsafe fn alert(
    icon_png: Option<&[u8]>,
    message: &str,
    text: &str,
    buttons: &[&str],
) -> Option<Retained<AnyObject>> {
    let alert: Option<Retained<AnyObject>> = msg_send![class!(NSAlert), new];
    let alert = alert?;
    let _: () = msg_send![&*alert, setMessageText: &*NSString::from_str(message)];
    let _: () = msg_send![&*alert, setInformativeText: &*NSString::from_str(text)];
    for b in buttons {
        let _: *mut AnyObject = msg_send![&*alert, addButtonWithTitle: &*NSString::from_str(b)];
    }
    if let Some(image) = icon_png.and_then(|p| image_from_png(p)) {
        let _: () = msg_send![&*alert, setIcon: &*image];
    }
    Some(alert)
}

/// "Install … as an app?": the icon, an editable name, what it means.
/// `done(Some(name))` on Install, `done(None)` on Cancel.
pub fn install_sheet(
    window: &tauri::Window,
    icon_png: Option<&[u8]>,
    name: &str,
    message: &str,
    text: &str,
    done: Box<dyn FnOnce(Option<String>)>,
) {
    let Ok(ns_window) = window.ns_window() else {
        done(None);
        return;
    };
    unsafe {
        let Some(alert) = alert(icon_png, message, text, &["Install", "Cancel"]) else {
            done(None);
            return;
        };
        let field: Option<Retained<AnyObject>> =
            msg_send![class!(NSTextField), textFieldWithString: &*NSString::from_str(name)];
        let Some(field) = field else {
            done(None);
            return;
        };
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(300.0, 24.0));
        let _: () = msg_send![&*field, setFrame: frame];
        let _: () = msg_send![&*field, setPlaceholderString: ns_string!("App name")];
        let _: () = msg_send![&*alert, setAccessoryView: &*field];
        let panel: *mut AnyObject = msg_send![&*alert, window];
        if let Some(panel) = panel.as_ref() {
            let _: () = msg_send![panel, setInitialFirstResponder: &*field];
        }
        let pending = Cell::new(Some(done));
        let read = field.clone();
        let on_end = RcBlock::new(move |response: isize| {
            // NSAlertFirstButtonReturn = 1000.
            let name = (response == 1000).then(|| {
                let s: Option<Retained<NSString>> = msg_send![&*read, stringValue];
                s.map(|s| s.to_string()).unwrap_or_default()
            });
            if let Some(done) = pending.take() {
                done(name);
            }
        });
        let _: () = msg_send![
            &*alert,
            beginSheetModalForWindow: &*(ns_window as *mut AnyObject),
            completionHandler: &*on_end
        ];
    }
}

/// A sheet that only informs (one OK button).
pub fn info_sheet(window: &tauri::Window, message: &str, text: &str) {
    let Ok(ns_window) = window.ns_window() else {
        return;
    };
    unsafe {
        let Some(alert) = alert(None, message, text, &["OK"]) else {
            return;
        };
        let on_end = RcBlock::new(|_response: isize| {});
        let _: () = msg_send![
            &*alert,
            beginSheetModalForWindow: &*(ns_window as *mut AnyObject),
            completionHandler: &*on_end
        ];
    }
}

/// A yes/no sheet; `done(true)` when `ok` was chosen.
pub fn confirm_sheet(
    window: &tauri::Window,
    icon_png: Option<&[u8]>,
    message: &str,
    text: &str,
    ok: &str,
    done: Box<dyn FnOnce(bool)>,
) {
    let Ok(ns_window) = window.ns_window() else {
        done(false);
        return;
    };
    unsafe {
        let Some(alert) = alert(icon_png, message, text, &[ok, "Cancel"]) else {
            done(false);
            return;
        };
        // A destructive default reads in red on macOS 11+.
        let buttons: Retained<AnyObject> = msg_send![&*alert, buttons];
        let first: *mut AnyObject = msg_send![&*buttons, firstObject];
        if let Some(first) = first.as_ref() {
            let can: bool = msg_send![first, respondsToSelector: sel!(setHasDestructiveAction:)];
            if can {
                let _: () = msg_send![first, setHasDestructiveAction: true];
            }
        }
        let pending = Cell::new(Some(done));
        let on_end = RcBlock::new(move |response: isize| {
            if let Some(done) = pending.take() {
                done(response == 1000);
            }
        });
        let _: () = msg_send![
            &*alert,
            beginSheetModalForWindow: &*(ns_window as *mut AnyObject),
            completionHandler: &*on_end
        ];
    }
}

#[cfg(test)]
mod tests {
    use super::fetch;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// A local server: `/small` (10 bytes), `/declared` (announces 10 MB),
    /// `/stream` (50 MB, length not announced; counts what it got out),
    /// `/missing` (404).
    fn serve() -> (u16, Arc<AtomicUsize>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let sent = Arc::new(AtomicUsize::new(0));
        let counter = sent.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let counter = counter.clone();
                std::thread::spawn(move || {
                    let mut conn = conn;
                    let mut buf = [0u8; 4096];
                    let n = conn.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let chunk = vec![b'x'; 64 * 1024];
                    match path.as_str() {
                        "/small" => {
                            let _ = conn.write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123456789",
                            );
                        }
                        "/declared" => {
                            let _ = conn.write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 10000000\r\nConnection: close\r\n\r\n",
                            );
                            for _ in 0..160 {
                                if conn.write_all(&chunk).is_err() {
                                    break;
                                }
                            }
                        }
                        "/stream" => {
                            let _ = conn.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
                            for _ in 0..800 {
                                if conn.write_all(&chunk).is_err() {
                                    break;
                                }
                                counter.fetch_add(chunk.len(), Ordering::SeqCst);
                            }
                        }
                        _ => {
                            let _ = conn.write_all(
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                        }
                    }
                });
            }
        });
        (port, sent)
    }

    #[test]
    fn fetch_stops_at_the_cap() {
        let (port, sent) = serve();
        let url = |p: &str| format!("http://127.0.0.1:{port}{p}");
        assert_eq!(fetch(&url("/small"), 1024, 5.0), Ok(b"0123456789".to_vec()));
        assert_eq!(
            fetch(&url("/small"), 9, 5.0),
            Err("too large".to_string()),
            "announced length over the cap"
        );
        assert_eq!(
            fetch(&url("/declared"), 1 << 20, 5.0),
            Err("too large".to_string())
        );
        assert_eq!(
            fetch(&url("/missing"), 1024, 5.0),
            Err("status 404".to_string())
        );
        // Length not announced: the transfer is cut off once past the cap,
        // long before the server is done.
        let started = std::time::Instant::now();
        assert_eq!(
            fetch(&url("/stream"), 1 << 20, 5.0),
            Err("too large".to_string())
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        std::thread::sleep(std::time::Duration::from_millis(500));
        let out = sent.load(Ordering::SeqCst);
        assert!(out < 20 << 20, "the server got {out} bytes out of 50 MB");
    }
}
