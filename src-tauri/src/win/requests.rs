//! Every request of a web page, before it is made: Foxlite's own pages about
//! an address are its answer (`nav.rs`), and what the block lists have is
//! refused (`adblock.rs`).

use std::rc::Rc;

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::WebResourceRequestedEventHandler;
use windows::Win32::UI::Shell::SHCreateMemStream;

use super::matcher::kind;
use super::{adblock, nav, text, value, view, View, Wide};

pub fn attach(v: &Rc<View>) {
    let label = v.label.clone();
    let handler = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
        if let (Some(v), Some(args)) = (view(&label), args) {
            requested(&v, &args)?;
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

fn kind_of(context: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> u16 {
    match context {
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT => kind::DOCUMENT,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET => kind::STYLE,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE => kind::IMAGE,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_TEXT_TRACK => {
            kind::MEDIA
        }
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT => kind::FONT,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT => kind::SCRIPT,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST
        | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH
        | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_EVENT_SOURCE
        | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_WEBSOCKET => kind::RAW,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING
        | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_CSP_VIOLATION_REPORT => kind::PING,
        _ => kind::OTHER,
    }
}

fn requested(
    v: &Rc<View>,
    args: &ICoreWebView2WebResourceRequestedEventArgs,
) -> windows::core::Result<()> {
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
    let local = nav::is_app_address(&url) || super::agent::local_request(v, &url);
    if !local && !adblock::blocks(v, &url, kind_of(context)) {
        return Ok(());
    }
    crate::dbg_log!(
        "blocked in {}: {}",
        v.label,
        url.chars().take(120).collect::<String>()
    );
    if document {
        // The page itself: say so.
        if v.is_agents() {
            if v.nav.answered(&url) {
                v.nav.refuse(true);
            }
        } else if let Some(html) = v.nav.blocked(&url) {
            return answer(v, args, &html);
        }
    }
    let (reason, headers) = (Wide::new("Blocked"), Wide::new(""));
    unsafe {
        let response = v
            .env
            .CreateWebResourceResponse(None, 403, reason.p(), headers.p())?;
        args.SetResponse(&response)
    }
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
             style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src data:",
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
