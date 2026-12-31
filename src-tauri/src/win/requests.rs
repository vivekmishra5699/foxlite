//! Every request of a web page, before it is made: Foxlite's own pages about
//! an address are its answer (`nav.rs`), and what the block lists have is
//! refused, or answered with something harmless (`adblock.rs`).

use std::rc::Rc;

use base64::{prelude::BASE64_STANDARD, Engine as _};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::WebResourceRequestedEventHandler;
use windows::Win32::UI::Shell::SHCreateMemStream;

use super::engine::{kind, Verdict};
use super::{adblock, nav, text, value, view, View, Wide};

pub fn attach(v: &Rc<View>) {
    let label = v.label.clone();
    let handler = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
        if let (Some(v), Some(args)) = (view(&label), args) {
            requested(&v, Asked { args, held: None })?;
        }
        Ok(())
    }));
    let mut token = 0;
    let all = Wide::new("*");
    let result = unsafe {
        v.core
            .add_WebResourceRequested(&handler, &mut token)
            .and_then(|()| match v.as_::<ICoreWebView2_22>() {
                // Workers' requests, too.
                Some(core) => core.AddWebResourceRequestedFilterWithRequestSourceKinds(
                    all.p(),
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
                ),
                None => v
                    .core
                    .AddWebResourceRequestedFilter(all.p(), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL),
            })
    };
    if let Err(e) = result {
        crate::dbg_log!("requests of {}: {e}", v.label);
    }
}

/// A request that may have to wait for its answer. It goes on its way when
/// this is dropped.
struct Asked {
    args: ICoreWebView2WebResourceRequestedEventArgs,
    held: Option<ICoreWebView2Deferral>,
}

impl Asked {
    /// Look at it again when the lists are read.
    fn hold(mut self, v: &View) -> windows::core::Result<()> {
        if self.held.is_none() {
            self.held = Some(unsafe { self.args.GetDeferral()? });
        }
        let label = v.label.clone();
        adblock::when_loaded(Box::new(move || {
            if let Some(v) = view(&label) {
                let _ = requested(&v, self);
            }
        }));
        Ok(())
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        if let Some(held) = self.held.take() {
            let _ = unsafe { held.Complete() };
        }
    }
}

/// (Not of a document: that is one of three.)
fn kind_of(context: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> &'static str {
    match context {
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET => kind::STYLE,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE => kind::IMAGE,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA => kind::MEDIA,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT => kind::FONT,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT => kind::SCRIPT,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST
        | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH
        | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_EVENT_SOURCE => kind::FETCH,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_WEBSOCKET => kind::SOCKET,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING
        | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_CSP_VIOLATION_REPORT => kind::PING,
        _ => kind::OTHER,
    }
}

/// The frame a request comes from, if it says so. (What a style sheet asks
/// for comes from the sheet.)
fn asker(args: &ICoreWebView2WebResourceRequestedEventArgs, what: &str) -> Option<String> {
    if matches!(what, kind::IMAGE | kind::FONT | kind::STYLE) {
        return None;
    }
    header(args, "Referer").filter(|r| r.starts_with("http"))
}

fn header(args: &ICoreWebView2WebResourceRequestedEventArgs, name: &str) -> Option<String> {
    let name = Wide::new(name);
    let headers = unsafe { args.Request().and_then(|r| r.Headers()) }.ok()?;
    let value = text(|p| unsafe { headers.GetHeader(name.p(), p) });
    Some(value).filter(|v| !v.is_empty())
}

fn requested(v: &Rc<View>, asked: Asked) -> windows::core::Result<()> {
    let args = &asked.args;
    let url = text(|p| unsafe { args.Request().and_then(|r| r.Uri(p)) });
    let context = value(|p| unsafe { args.ResourceContext(p) });
    let document = context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT;
    if document {
        if let Some(html) = v.nav.take_answer(&url) {
            return answer(v, args, &html);
        }
        // An old address of a tab that wakes (`history.rs`).
        if let Some(html) = v.nav.rebuilding(|r| r.stand_in(&url)).flatten() {
            return answer(v, args, &html);
        }
    }
    // (Tauri answers those.)
    if nav::is_app_address(&url) && !v.is_agents() {
        return Ok(());
    }
    let verdict = if nav::is_app_address(&url) || super::agent::local_request(v, &url) {
        Verdict::Refuse
    } else {
        // Nothing slips past lists that aren't read yet.
        if adblock::loading(v) {
            return asked.hold(v);
        }
        let own = document && v.nav.heading().is_some_and(|h| nav::same(&h, &url));
        let what = match (document, own) {
            (true, true) => kind::DOCUMENT,
            (true, false) => kind::FRAME,
            _ => kind_of(context),
        };
        adblock::check(v, &url, asker(args, what).as_deref(), what, own)
    };
    if verdict == Verdict::Pass {
        return Ok(());
    }
    crate::dbg_log!(
        "blocked in {}: {}",
        v.label,
        url.chars().take(120).collect::<String>()
    );
    if let Verdict::StandIn(data) = &verdict {
        if !(kind_of(context) == kind::FETCH && unread(v, args, &url)) {
            if let Some(done) = stand_in(v, args, data) {
                return done;
            }
        }
    }
    let mut frame = document;
    if document {
        // The page itself: say so.
        if v.is_agents() {
            if v.nav.answered(&url) {
                v.nav.refuse(true);
                frame = false;
            }
        } else if let Some(html) = v.nav.blocked(&url) {
            let html = super::own_look::dress(html, v.kind == super::Kind::Tab);
            return answer(v, args, &html);
        }
    }
    // A frame that is told there is nothing stays as it was, in the page's own
    // process. With an error it gets a document at the refused address, empty
    // but in a process of its own: tens of MB for an ad nobody sees.
    if !frame {
        return fail(args);
    }
    adblock::refused_frame(v, &url);
    let (reason, headers) = (Wide::new("Blocked"), Wide::new(""));
    unsafe {
        let response = v
            .env
            .CreateWebResourceResponse(None, 204, reason.p(), headers.p())?;
        args.SetResponse(&response)
    }
}

/// Port 1 is one of those no page may reach: the engine gives up at once,
/// before it looks for the host (and there is none of that name).
const NOWHERE: &str = "https://blocked.invalid:1/";

/// As if there were no connection. An answer won't do, not even "403": a page
/// that asks without CORS can't tell it from the real thing, and goes on as if
/// the ad or tracker were there. WebView2 has no call for this, but it lets
/// the address be another; the page only sees its own.
fn fail(args: &ICoreWebView2WebResourceRequestedEventArgs) -> windows::core::Result<()> {
    let nowhere = Wide::new(NOWHERE);
    unsafe { args.Request()?.SetUri(nowhere.p()) }
}

/// Is this a request whose answer the page can't read, for it asks another
/// site without CORS? A stand-in is no use to it then, and makes what is
/// blocked look as if it had come through.
fn unread(v: &View, args: &ICoreWebView2WebResourceRequestedEventArgs, url: &str) -> bool {
    let method = text(|p| unsafe { args.Request().and_then(|r| r.Method(p)) });
    let from = header(args, "Referer").unwrap_or_else(|| v.nav.page());
    header(args, "Origin").is_none()
        && !same_origin(&from, url)
        && !looks_for_blockers(&method, url)
}

fn same_origin(a: &str, b: &str) -> bool {
    let origin = |url| url::Url::parse(url).map(|u| u.origin());
    matches!((origin(a), origin(b)), (Ok(a), Ok(b)) if a == b)
}

/// How pages find out about ad blockers: they ask for an ad script, or for
/// the head of whatever an ad server has. Those are better told that all is
/// well.
fn looks_for_blockers(method: &str, url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let file = path
        .split_once("://")
        .and_then(|(_, rest)| rest.rsplit_once('/'))
        .map_or("", |(_, file)| file);
    method != "GET" || (file.contains('.') && !matches!(file, "favicon.ico" | "robots.txt"))
}

/// Something harmless for a page that doesn't work without an answer
/// (`data`: a `data:` address).
fn stand_in(
    v: &View,
    args: &ICoreWebView2WebResourceRequestedEventArgs,
    data: &str,
) -> Option<windows::core::Result<()>> {
    let (kind, body) = data.strip_prefix("data:")?.split_once(";base64,")?;
    let body = BASE64_STANDARD.decode(body).ok()?;
    // Whoever asks may read it: there is nothing in it.
    let allow = match header(args, "Origin") {
        Some(origin) => format!(
            "Access-Control-Allow-Origin: {origin}\r\nAccess-Control-Allow-Credentials: true"
        ),
        None => "Access-Control-Allow-Origin: *".into(),
    };
    let (reason, headers) = (
        Wide::new("OK"),
        Wide::new(&format!(
            "Content-Type: {kind}\r\nCache-Control: no-store\r\n{allow}"
        )),
    );
    Some(unsafe {
        let body = SHCreateMemStream(Some(&body));
        v.env
            .CreateWebResourceResponse(body.as_ref(), 200, reason.p(), headers.p())
            .and_then(|r| args.SetResponse(&r))
    })
}

/// One of Foxlite's pages: in an origin of its own, so it is none of the
/// site's, and with nothing in it that could load anything.
fn answer(
    v: &View,
    args: &ICoreWebView2WebResourceRequestedEventArgs,
    html: &str,
) -> windows::core::Result<()> {
    let (reason, headers) = (
        Wide::new("OK"),
        Wide::new(
            "Content-Type: text/html; charset=utf-8\r\n\
             Cache-Control: no-store\r\n\
             Content-Security-Policy: sandbox allow-scripts allow-top-navigation \
             allow-top-navigation-to-custom-protocols; default-src 'none'; \
             style-src 'unsafe-inline'; script-src 'unsafe-inline'; \
             font-src data:; img-src data:",
        ),
    );
    unsafe {
        let body = SHCreateMemStream(Some(html.as_bytes()));
        let response =
            v.env
                .CreateWebResourceResponse(body.as_ref(), 200, reason.p(), headers.p())?;
        args.SetResponse(&response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_looks_for_blockers() {
        for (method, url, looks) in [
            ("GET", "https://ads.example/pagead/ads.js?x=1", true),
            ("HEAD", "https://ads.example", true),
            ("GET", "https://ads.example", false),
            ("GET", "https://ads.example/?v=1.2/a.js", false),
            ("GET", "https://ads.example/favicon.ico", false),
            ("GET", "https://ads.example/v1.0/ads?x=y.z", false),
        ] {
            assert_eq!(looks_for_blockers(method, url), looks, "{method} {url}");
        }
    }

    #[test]
    fn origins() {
        let page = "https://news.example/story";
        assert!(same_origin(page, "https://news.example:443/ads"));
        assert!(!same_origin(page, "https://ads.news.example/ads"));
        assert!(!same_origin(page, "http://news.example/ads"));
        assert!(!same_origin("", ""));
    }
}
