//! The page a tab or pop-up shows when an address can't be opened: no such
//! server, no internet, no answer, a bad certificate — or when the page there
//! keeps crashing. It says what happened and offers to try again; nothing
//! else, and nothing by itself (but for "You're offline", which loads the
//! page once WebKit tells it that the network is back).
//!
//! It is WebKit's own error-page load, like the HTTPS-first question
//! (`https_first.rs`, which asks first when an upgrade failed): the address
//! bar keeps the address that failed, Reload tries it again, Back leads to
//! the page before. It comes from an origin of its own ([`PAGE`]), so it is
//! neither a page of the site nor one of Foxlite's that may call into the
//! app. Its button goes to an address nothing answers for; the policy hook
//! ([`pressed`]) sees that and reloads the tab.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};
use url::Url;

/// Where the page comes from, as far as WebKit knows (see
/// `https_first::OWN_PAGE`).
#[cfg_attr(windows, allow(dead_code))]
pub const PAGE: &str = "foxlite-page://error/";
/// Where Try Again leads. Never loaded.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub(crate) const AGAIN: &str = "foxlite-page://error/again";

/// What went wrong, as far as it changes what one can do about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// No server of that name.
    NoServer,
    Offline,
    TimedOut,
    /// Nothing listens there.
    Refused,
    CutOff,
    /// Not proven to be the site.
    Certificate,
    /// The same, and it is a matter of dates.
    CertificateDate,
    /// No common way to talk securely.
    NotSecure,
    Circles,
    /// One of the block lists has it (`blocklist`).
    Blocked,
    /// An answer that is no page.
    Unreadable,
    NoFile,
    Other(isize),
    /// The page's process died twice in a short while.
    Crashes,
}

/// What a failed main-frame load means; `None`: nothing went wrong — another
/// load took its place, or it became a download.
pub fn problem(domain: &str, code: isize) -> Option<Problem> {
    use Problem::*;
    Some(match (domain, code) {
        (_, -999) => return None,
        // Frame load interrupted; a plug-in or the media player shows it.
        ("WebKitErrorDomain", 102 | 204) => return None,
        ("WebKitErrorDomain", 104) => Blocked,
        ("WebKitErrorDomain", 304) => Circles,
        // (CFNetwork has the same numbers under its own name.)
        ("NSURLErrorDomain" | "kCFErrorDomainCFNetwork", code) => match code {
            -1003 | -1006 | 2 => NoServer,
            -1009 | -1018 | -1019 | -1020 => Offline,
            -1001 => TimedOut,
            -1004 => Refused,
            -1005 => CutOff,
            -1201 | -1204 => CertificateDate,
            -1202 | -1203 => Certificate,
            -1200 | -1205 | -1206 | -1022 => NotSecure,
            -9899..=-9800 => NotSecure,
            -1007 => Circles,
            -1017..=-1014 | -1011 => Unreadable,
            -1102..=-1100 => NoFile,
            _ => Other(code),
        },
        ("NSOSStatusErrorDomain", -9899..=-9800) => NotSecure,
        ("NSPOSIXErrorDomain", 50 | 51) => Offline, // ENETDOWN, ENETUNREACH
        ("NSPOSIXErrorDomain", 60) => TimedOut,
        ("NSPOSIXErrorDomain", 61 | 64 | 65) => Refused, // …, EHOSTDOWN, EHOSTUNREACH
        ("NSPOSIXErrorDomain", 53 | 54 | 57) => CutOff,
        _ => Other(code),
    })
}

/// Only what the owner sees as an address gets the page.
pub(crate) fn has_page(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https" | "file"))
}

// ---- the page ---------------------------------------------------------------------

/// Whose page it was to be: the host, with a port that isn't the usual one;
/// a file's name.
fn whose(url: &str) -> String {
    let Ok(u) = Url::parse(url) else {
        return String::new();
    };
    let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
    match u.host_str() {
        Some(h) if !h.is_empty() => format!("{h}{port}"),
        _ => {
            let path = u.to_file_path().unwrap_or_default();
            let name = path.file_name().unwrap_or(path.as_os_str());
            name.to_string_lossy().into_owned()
        }
    }
}

/// (headline, text); `{}` stands for [`whose`].
fn wording(problem: Problem) -> (&'static str, &'static str) {
    use Problem::*;
    match problem {
        NoServer => (
            "Can’t find the server",
            "There is no site at {}, or it can’t be found right now. Check the address for typing mistakes.",
        ),
        Offline => (
            "You’re offline",
            if cfg!(windows) {
                "This PC isn’t connected to the internet. {} opens by itself once it is."
            } else {
                "This Mac isn’t connected to the internet. {} opens by itself once it is."
            },
        ),
        TimedOut => (
            "The site took too long to answer",
            "Nothing came from {} in time. It may be busy, or the connection slow.",
        ),
        Refused => (
            "Can’t connect to the site",
            "{} isn’t taking connections. It may be down for a moment.",
        ),
        CutOff => (
            "The connection was cut off",
            "The connection to {} ended before the page was here.",
        ),
        Certificate => (
            "The connection isn’t private",
            "{} couldn’t prove that it is the real one: its certificate isn’t valid. Someone could be posing as this site, so Foxlite didn’t open it.",
        ),
        CertificateDate => (
            "The connection isn’t private",
            if cfg!(windows) {
                "The certificate of {} is out of date, so Foxlite can’t tell whether it is the real one. If the date on this PC is wrong, set it and try again."
            } else {
                "The certificate of {} is out of date, so Foxlite can’t tell whether it is the real one. If the date on this Mac is wrong, set it and try again."
            },
        ),
        NotSecure => (
            "Can’t connect securely",
            "Foxlite and {} couldn’t set up a secure connection, so nothing was sent.",
        ),
        Circles => (
            "This page goes round in circles",
            "{} keeps sending Foxlite on without ever showing a page. Clearing its cookies may help.",
        ),
        Blocked => (
            "Foxlite blocked this page",
            "{} is on one of Foxlite’s block lists, most likely because it is known for scams or malware.",
        ),
        Unreadable => (
            "The page can’t be shown",
            "{} answered, but not with a page that Foxlite can read.",
        ),
        NoFile => (
            "Can’t open the file",
            "{} may have been moved or deleted, or Foxlite isn’t allowed to read it.",
        ),
        Other(_) => (
            "The page didn’t open",
            if cfg!(windows) {
                "Something went wrong between this PC and {}."
            } else {
                "Something went wrong between this Mac and {}."
            },
        ),
        Crashes => (
            "This page keeps crashing",
            "The page at {} crashed again right after it was reloaded, so Foxlite stopped there.",
        ),
    }
}

/// The page about `problem` with `url`.
pub fn html(problem: Problem, url: &str) -> String {
    let (title, text) = wording(problem);
    let whose = format!("<b>{}</b>", crate::https_first::escape(&whose(url)));
    let text = text.replace("{}", &whose);
    let code = match problem {
        // (-1: nobody knows.)
        Problem::Other(code) if code != -1 => format!("<small>Error {code}</small>"),
        _ => String::new(),
    };
    // (A moment later: the network says it is there before names resolve.)
    let online = match problem {
        Problem::Offline => "addEventListener('online',()=>setTimeout(again,1000));",
        _ => "",
    };
    format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>{title}</title><style>
:root{{color-scheme:light dark;--bg:#efeef3;--card:#fff;--text:#1b1921;--dim:#625e6c;--accent:#b5520f;--on-accent:#fff;font:15px/1.55 -apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif}}
@media (prefers-color-scheme:dark){{:root{{--bg:#151418;--card:#222127;--text:#f1eff6;--dim:#a7a2b4;--accent:#f28c45;--on-accent:#1e1007}}}}
body{{margin:0;min-height:100vh;display:grid;place-items:center;background:var(--bg);color:var(--text);-webkit-font-smoothing:antialiased}}
main{{box-sizing:border-box;width:min(480px,100% - 48px);margin:24px 0;padding:32px 32px 28px;border-radius:22px;background:var(--card);box-shadow:0 0 0 .5px rgba(127,127,127,.3),0 24px 60px -24px rgba(0,0,0,.4)}}
h1{{font-size:22px;font-weight:650;letter-spacing:-.02em;line-height:1.25;margin:0 0 12px}}
p{{margin:0;color:var(--dim)}}
b{{font-weight:600;color:var(--text);overflow-wrap:anywhere}}
button{{display:inline-flex;align-items:center;height:36px;box-sizing:border-box;margin-top:24px;padding:0 16px;font:inherit;font-size:14px;font-weight:500;border:0;border-radius:999px;background:var(--accent);color:var(--on-accent);cursor:default}}
button:hover{{filter:brightness(1.08)}}
button:focus-visible{{outline:2px solid var(--accent);outline-offset:2px}}
small{{display:block;margin-top:20px;color:var(--dim);font-size:12.5px}}
</style></head><body><main>
<h1>{title}</h1>
<p>{text}</p>
<button id="again" onclick="again()">Try Again</button>{code}
<script>function again(){{location.href='{AGAIN}'}}{online}</script>
</main></body></html>"#
    )
}

// ---- crashes ----------------------------------------------------------------------

/// Two crashes of one tab this close together are a page that will crash
/// again: a reload would go on for ever.
const CRASHES_WITHIN: Duration = Duration::from_secs(60);

/// (tab or pop-up, when its page last crashed)
static CRASHED: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());

/// The page in `label` crashed at `now`: once too often?
fn crashes_again(crashed: &mut Vec<(String, Instant)>, label: &str, now: Instant) -> bool {
    crashed.retain(|(_, at)| now.duration_since(*at) < CRASHES_WITHIN);
    let again = crashed.iter().any(|(l, _)| l == label);
    crashed.retain(|(l, _)| l != label);
    crashed.push((label.to_string(), now));
    again
}

/// The same, from outside.
#[cfg(windows)]
pub fn crashed(label: &str, now: Instant) -> bool {
    let mut crashed = CRASHED.lock().unwrap_or_else(|e| e.into_inner());
    crashes_again(&mut crashed, label, now)
}

// ---- app glue ---------------------------------------------------------------------

/// Try Again was pressed in this tab or pop-up (main thread, inside WebKit's
/// policy callout): the app's answer in [`init`], the probe's own in
/// `webkit_probe`.
pub type Again = Box<dyn Fn(&str)>;

/// Setup, before the first tab.
pub fn init(app: &AppHandle) {
    let app = app.clone();
    on_again(Box::new(move |label| {
        let label = label.to_string();
        crate::tabs::defer_main(&app, move |app| {
            if let Some(view) = app.get_webview(&label) {
                crate::native::reload(&view);
            }
        });
    }));
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::OnceLock;
    use std::time::Instant;

    use block2::Block;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
    use objc2::{msg_send, sel};
    use objc2_foundation::NSURLResponse;
    use objc2_web_kit::{WKNavigationAction, WKWebView};

    use super::{Again, Problem, AGAIN};
    use crate::native;

    thread_local! {
        static ON_AGAIN: RefCell<Option<Rc<Again>>> = const { RefCell::new(None) };
    }

    pub fn on_again(again: Again) {
        ON_AGAIN.with(|h| *h.borrow_mut() = Some(Rc::new(again)));
    }

    /// The main load of `view`, tab or pop-up `label`, failed, and
    /// HTTPS-first has nothing to ask about it. From inside WebKit's failure
    /// callout: the page then takes the place of the load that failed — a
    /// moment later it would be one more entry in the back list, and the
    /// address of the page before would flash up.
    pub fn failed(view: &WKWebView, label: &str, failing: Option<&str>, domain: &str, code: isize) {
        // (Agents are told what went wrong, `agent::on_nav_failed`.)
        if crate::agent::mac::is_agent_view(view) {
            return;
        }
        let what = super::problem(domain, code).zip(failing.filter(|url| super::has_page(url)));
        if let (None, Some(url)) = (what, take_stop(label)) {
            show(view, label, Problem::Crashes, &url);
        }
        if let Some((problem, url)) = what {
            crate::dbg_log!("error page: {problem:?} ({domain} {code})");
            show(view, label, problem, url);
        }
    }

    fn show(view: &WKWebView, label: &str, problem: Problem, url: &str) {
        let html = super::html(problem, url);
        crate::native_privacy::load_in(view, label, url, Some((super::PAGE, &html)), 0.0);
        native::error_page_comes(label, url);
    }

    /// From `native::decide_policy`: a navigation to one of the
    /// `foxlite-page:` addresses, which only names our pages? `true` =
    /// cancel it. Try Again counts from our page in this very view alone.
    ///
    /// # Safety
    /// `view` / `action` are the live objects of the policy callout.
    pub unsafe fn pressed(view: &WKWebView, action: &WKNavigationAction) -> bool {
        let Some(url) = action.request().URL() else {
            return false;
        };
        if !url
            .scheme()
            .is_some_and(|s| s.to_string().eq_ignore_ascii_case("foxlite-page"))
        {
            return false;
        }
        let source: *mut AnyObject = msg_send![action, sourceFrame];
        let ours = source.as_ref().is_some_and(|f| {
            let of: *mut WKWebView = msg_send![f, webView];
            let main: bool = msg_send![f, isMainFrame];
            main && std::ptr::eq(of, view) && native::shows_error_page(view)
        });
        let again = url.absoluteString().is_some_and(|u| u.to_string() == AGAIN);
        let answer = ON_AGAIN.with(|h| h.borrow().clone());
        if let (true, Some(label), Some(again)) = (ours && again, native::view_label(view), answer)
        {
            again(&label);
        }
        true
    }

    type GoneImp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut WKWebView);
    /// wry's: Tauri reloads the view.
    static WRY_GONE: OnceLock<GoneImp> = OnceLock::new();

    /// `webViewWebContentProcessDidTerminate:` — a page that crashes again
    /// and again stops at the error page instead of being reloaded for ever.
    /// (Not Foxlite's own pages: the browser needs them.)
    unsafe extern "C-unwind" fn process_gone(this: *mut AnyObject, sel: Sel, view: *mut WKWebView) {
        let page = view.as_ref().and_then(|v| {
            let label = native::view_label(v)?;
            let url = native::current_item(v).filter(|u| super::has_page(u))?;
            (!crate::agent::mac::is_agent_view(v)).then_some((label, url))
        });
        if let Some((label, url)) = page {
            let now = Instant::now();
            let mut crashed = super::CRASHED.lock().unwrap_or_else(|e| e.into_inner());
            let again = super::crashes_again(&mut crashed, &label, now);
            drop(crashed);
            crate::dbg_log!("page process of {label} gone (again: {again})");
            STOP.with(|s| {
                let mut s = s.borrow_mut();
                s.retain(|(l, _)| *l != label);
                if again {
                    s.push((label, url));
                }
            });
        }
        if let Some(wry) = WRY_GONE.get() {
            wry(this, sel, view);
        }
    }

    thread_local! {
        /// (tab or pop-up, address): crashed too often, and being reloaded.
        /// The page is stopped when its answer comes and fails like any
        /// other: only then does ours take its place in the back list.
        static STOP: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    }

    fn take_stop(label: &str) -> Option<String> {
        STOP.with(|s| {
            let mut s = s.borrow_mut();
            let i = s.iter().position(|(l, _)| l == label)?;
            Some(s.swap_remove(i).1)
        })
    }

    type ResponseImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut WKWebView,
        *mut AnyObject,
        *mut Block<dyn Fn(isize)>,
    );
    static WRY_RESPONSE: OnceLock<ResponseImp> = OnceLock::new();

    /// `webView:decidePolicyForNavigationResponse:decisionHandler:`
    unsafe extern "C-unwind" fn decide_response(
        this: *mut AnyObject,
        sel: Sel,
        view: *mut WKWebView,
        response: *mut AnyObject,
        handler: *mut Block<dyn Fn(isize)>,
    ) {
        if let (Some(v), Some(r), Some(h)) = (view.as_ref(), response.as_ref(), handler.as_ref()) {
            let waits = STOP.with(|s| !s.borrow().is_empty());
            if waits && msg_send![r, isForMainFrame] {
                let label = native::view_label(v);
                let stop = label.and_then(|l| Some((take_stop(&l)?, l)));
                let answer: Retained<NSURLResponse> = msg_send![r, response];
                let from = answer.URL().and_then(|u| u.absoluteString());
                if let Some((url, label)) =
                    stop.filter(|(url, _)| from.is_some_and(|f| f.to_string() == *url))
                {
                    STOP.with(|s| s.borrow_mut().push((label, url)));
                    h.call((0,)); // WKNavigationResponsePolicyCancel
                    return;
                }
            }
        }
        if let Some(wry) = WRY_RESPONSE.get() {
            wry(this, sel, view, response, handler);
        }
    }

    /// # Safety
    /// `nav_class` is wry's live navigation-delegate class.
    pub unsafe fn install(nav_class: *mut AnyClass) {
        let method = nav_class
            .as_ref()
            .and_then(|c| c.instance_method(sel!(webViewWebContentProcessDidTerminate:)));
        if let Some(m) = method.filter(|_| WRY_GONE.get().is_none()) {
            let ours = std::mem::transmute::<GoneImp, Imp>(process_gone as GoneImp);
            let wry = m.set_implementation(ours);
            let _ = WRY_GONE.set(std::mem::transmute::<Imp, GoneImp>(wry));
        }
        let method = nav_class.as_ref().and_then(|c| {
            c.instance_method(sel!(webView:decidePolicyForNavigationResponse:decisionHandler:))
        });
        if let Some(m) = method.filter(|_| WRY_RESPONSE.get().is_none()) {
            let ours = std::mem::transmute::<ResponseImp, Imp>(decide_response as ResponseImp);
            let wry = m.set_implementation(ours);
            let _ = WRY_RESPONSE.set(std::mem::transmute::<Imp, ResponseImp>(wry));
        }
        crate::dbg_log!(
            "page hooks: page crashes {} {}",
            WRY_GONE.get().is_some(),
            WRY_RESPONSE.get().is_some()
        );
    }
}

#[cfg(windows)]
mod imp {
    pub use crate::win::nav::on_again;
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    pub fn on_again(_again: super::Again) {}
}

pub use imp::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_went_wrong() {
        use Problem::*;
        let url = |code| problem("NSURLErrorDomain", code);
        for (code, want) in [
            (-1003, NoServer),
            (-1009, Offline),
            (-1001, TimedOut),
            (-1004, Refused),
            (-1005, CutOff),
            (-1202, Certificate),
            (-1201, CertificateDate),
            (-1200, NotSecure),
            (-1007, Circles),
            (-1100, NoFile),
            (-1000, Other(-1000)),
        ] {
            assert_eq!(url(code), Some(want), "{code}");
            assert_eq!(problem("kCFErrorDomainCFNetwork", code), Some(want));
        }
        assert_eq!(problem("WebKitErrorDomain", 104), Some(Blocked));
        assert_eq!(problem("NSOSStatusErrorDomain", -9807), Some(NotSecure));
        assert_eq!(problem("NSPOSIXErrorDomain", 61), Some(Refused));
        // Another load took its place; it became a download.
        assert_eq!(url(-999), None);
        assert_eq!(problem("WebKitErrorDomain", 102), None);
    }

    #[test]
    fn only_addresses_get_a_page() {
        for u in ["https://a.example/", "http://a.example/", "file:///x.html"] {
            assert!(has_page(u), "{u}");
        }
        for u in [
            "",
            "tauri://localhost/",
            "about:blank",
            "mailto:a@b.c",
            PAGE,
        ] {
            assert!(!has_page(u), "{u}");
        }
    }

    #[test]
    fn it_names_the_host_and_nothing_else_of_the_address() {
        let page = html(
            Problem::NoServer,
            "https://me:secret@exmaple.com:8443/a?token=1#x",
        );
        assert!(page.contains("<b>exmaple.com:8443</b>"));
        assert!(!page.contains("secret") && !page.contains("token"));
        assert_eq!(whose("https://a.example:443/"), "a.example");
        assert_eq!(whose("http://localhost:3000/x"), "localhost:3000");
        let drive = if cfg!(windows) { "/C:" } else { "" };
        let page = html(
            Problem::NoFile,
            &format!("file://{drive}/Users/me/%3Cb%3Ex%20y.html"),
        );
        assert!(page.contains("<b>&lt;b&gt;x y.html</b>"), "{page}");
    }

    #[test]
    fn only_offline_acts_by_itself() {
        let all = [
            Problem::NoServer,
            Problem::Offline,
            Problem::TimedOut,
            Problem::Refused,
            Problem::CutOff,
            Problem::Certificate,
            Problem::CertificateDate,
            Problem::NotSecure,
            Problem::Circles,
            Problem::Blocked,
            Problem::Unreadable,
            Problem::NoFile,
            Problem::Other(-1),
            Problem::Crashes,
        ];
        for p in all {
            let page = html(p, "https://a.example/");
            assert_eq!(page.contains("'online'"), p == Problem::Offline, "{p:?}");
            // No way past it, and the host is named.
            assert!(!page.contains("<a ") && !page.contains("{}"), "{p:?}");
            assert!(page.contains("a.example") && page.contains("Try Again"));
        }
    }

    #[test]
    fn a_page_that_crashes_twice_stops() {
        let (mut c, t) = (Vec::new(), Instant::now());
        let after = |s| t + Duration::from_secs(s);
        assert!(!crashes_again(&mut c, "tab-1", t));
        assert!(!crashes_again(&mut c, "tab-2", after(1)), "another tab");
        assert!(crashes_again(&mut c, "tab-1", after(20)));
        assert!(
            crashes_again(&mut c, "tab-1", after(70)),
            "Try Again, and again"
        );
        assert!(
            !crashes_again(&mut c, "tab-1", after(300)),
            "long after: reloaded"
        );
    }
}
