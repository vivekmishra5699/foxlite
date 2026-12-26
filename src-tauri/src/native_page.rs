//! What a page expects of a browser around it, at WebKit's level: dropping
//! things into it, its own Print button, windows it opens blank or on a
//! `blob:`, files sent as attachments — and what a tab that is put to sleep
//! keeps (`tabs::discard_tabs`). Installed with the other page hooks
//! (`native::install_page_hooks`), on the classes wry made.

/// The address a waking tab's web view is built on. It never loads: its
/// policy callout says the view is ready for the state it slept with
/// (`wakes`), and a page asking for it gets nothing.
pub const WAKE: &str = "foxlite-wake:tab";

/// Longest state kept for a sleeping or closed tab (a page can put a lot in
/// its history). A tab with more comes back by its address.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub(crate) const STATE_CAP: usize = 2 * 1024 * 1024;

/// Does `window.open(url)` get a real window, which keeps its link to the
/// page (`tabs::open_popup`)? One of a given size does ("Sign in with …").
/// So does, on the owner's click, a blank one (the page fills it later) and
/// a `blob:` (a PDF the page made): only this page can put anything there.
/// Every other address opens in a tab.
pub fn keeps_opener(url: &url::Url, sized: bool, by_owner: bool) -> bool {
    match url.scheme() {
        "http" | "https" => sized,
        "about" => sized || by_owner,
        "blob" => by_owner,
        _ => false,
    }
}

/// Is a file with this `Content-Disposition` one to save, not to show?
pub fn is_attachment(disposition: &str) -> bool {
    let kind = disposition.split(';').next().unwrap_or("").trim();
    kind.eq_ignore_ascii_case("attachment")
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Imp, NSObject, Sel};
    use objc2::{class, define_class, msg_send, sel, AllocAnyThread};
    use objc2_foundation::{ns_string, NSObjectProtocol, NSString, NSURLRequest, NSURL};
    use objc2_web_kit::{WKNavigationAction, WKWebView};
    use tauri::Webview;

    use super::{is_attachment, STATE_CAP, WAKE};
    use crate::native::{committed, view_label, with_view};

    // ---- drops ------------------------------------------------------------------

    /// `draggingUpdated:` (an NSDragOperation).
    type DragImp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> usize;
    type DropActionsImp =
        unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> usize;

    static WRY_DRAGGING: OnceLock<DragImp> = OnceLock::new();
    static WEBKIT_DRAGGING: OnceLock<DragImp> = OnceLock::new();

    /// wry says "copy" wherever the page takes nothing, so the pointer
    /// promises a drop that does nothing. A page's own answer stands; the
    /// chrome's keeps wry's.
    unsafe extern "C-unwind" fn dragging_updated(
        this: *mut AnyObject,
        sel: Sel,
        info: *mut AnyObject,
    ) -> usize {
        let page = (this as *mut WKWebView)
            .as_ref()
            .is_some_and(|v| view_label(v).is_some());
        let answer = if page {
            &WEBKIT_DRAGGING
        } else {
            &WRY_DRAGGING
        };
        answer.get().map_or(0, |f| f(this, sel, info))
    }

    /// `_webView:dragDestinationActionMaskForDraggingInfo:`: what is dropped
    /// goes to the page's script or into a field. Never in the page's place
    /// (WebKit would open the file there, and what was typed is gone).
    unsafe extern "C-unwind" fn drop_actions(
        _this: *mut AnyObject,
        _sel: Sel,
        _view: *mut AnyObject,
        _info: *mut AnyObject,
    ) -> usize {
        const LOAD: usize = 4; // WKDragDestinationActionLoad
        usize::MAX & !LOAD
    }

    // ---- a page's own Print button ------------------------------------------------

    type PrintImp =
        unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut WKWebView, *mut AnyObject);

    /// `window.print()`: as ⌘P (wry's `print`), or only the frame that asked
    /// (receipts are often printed from a hidden one). Not for an agent's
    /// page, nor one that isn't on screen.
    unsafe extern "C-unwind" fn print_frame(
        _this: *mut AnyObject,
        _sel: Sel,
        view: *mut WKWebView,
        frame: *mut AnyObject,
    ) {
        let (Some(view), Some(frame)) = (Retained::retain(view), Retained::retain(frame)) else {
            return;
        };
        if !may_print(&view) {
            return;
        }
        // Not inside the callout: the page waits for it, and has to lay
        // itself out for the paper.
        next_turn(move || {
            if may_print(&view) {
                print(&view, &frame);
            }
        });
    }

    #[cfg(debug_assertions)]
    thread_local! {
        /// `webkit_probe` counts the jobs instead of showing the panel.
        pub(crate) static PRINTED: Cell<Option<u32>> = const { Cell::new(None) };
    }

    /// One sheet at a time, on the page the owner sees.
    pub(crate) unsafe fn may_print(view: &WKWebView) -> bool {
        if crate::agent::mac::is_agent_view(view) || view_label(view).is_none() {
            return false;
        }
        let hidden: bool = msg_send![view, isHiddenOrHasHiddenAncestor];
        let window: Option<Retained<AnyObject>> = msg_send![view, window];
        let Some(window) = window.filter(|_| !hidden) else {
            return false;
        };
        let visible: bool = msg_send![&*window, isVisible];
        let sheet: *mut AnyObject = msg_send![&*window, attachedSheet];
        visible && sheet.is_null()
    }

    unsafe fn print(view: &WKWebView, frame: &AnyObject) {
        let window: Option<Retained<AnyObject>> = msg_send![view, window];
        let (Some(window), Some(job)) = (window, print_job(view, frame)) else {
            return;
        };
        #[cfg(debug_assertions)]
        if PRINTED
            .with(|p| p.get().map(|n| p.set(Some(n + 1))))
            .is_some()
        {
            return;
        }
        let _: () = msg_send![&*job, setCanSpawnSeparateThread: true];
        let _: () = msg_send![
            &*job,
            runOperationModalForWindow: &*window,
            delegate: std::ptr::null::<AnyObject>(),
            didRunSelector: None::<Sel>,
            contextInfo: std::ptr::null_mut::<std::ffi::c_void>()
        ];
    }

    pub(crate) unsafe fn print_job(
        view: &WKWebView,
        frame: &AnyObject,
    ) -> Option<Retained<AnyObject>> {
        let info: Retained<AnyObject> = msg_send![class!(NSPrintInfo), sharedPrintInfo];
        let _: () = msg_send![&*info, setTopMargin: 0.0f64];
        let _: () = msg_send![&*info, setRightMargin: 0.0f64];
        let _: () = msg_send![&*info, setBottomMargin: 0.0f64];
        let _: () = msg_send![&*info, setLeftMargin: 0.0f64];
        if view.respondsToSelector(sel!(_printOperationWithPrintInfo:forFrame:)) {
            msg_send![view, _printOperationWithPrintInfo: &*info, forFrame: frame]
        } else {
            msg_send![view, printOperationWithPrintInfo: &*info]
        }
    }

    /// Run `f` on the next turn of the main loop, out of WebKit's callout.
    fn next_turn(f: impl FnOnce() + 'static) {
        let f = Cell::new(Some(f));
        let block = RcBlock::new(move || {
            if let Some(f) = f.take() {
                f();
            }
        });
        unsafe {
            let queue: Retained<AnyObject> = msg_send![class!(NSOperationQueue), mainQueue];
            let _: () = msg_send![&*queue, addOperationWithBlock: &*block];
        }
    }

    // ---- windows a page opens -----------------------------------------------------

    type CreateImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut WKWebView,
        *mut AnyObject,
        *mut AnyObject,
        *mut AnyObject,
    ) -> *mut AnyObject;
    type LoadImp =
        unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> *mut AnyObject;

    static WRY_CREATE: OnceLock<CreateImp> = OnceLock::new();
    static WEBKIT_LOAD: OnceLock<LoadImp> = OnceLock::new();

    thread_local! {
        /// The window being asked for: did a click or a key open it?
        static BY_OWNER: Cell<bool> = const { Cell::new(false) };
        /// A pop-up's web view is being made (`making_popup`).
        static MAKING: Cell<bool> = const { Cell::new(false) };
    }

    define_class!(
        /// A navigation action as far as wry reads it, for `window.open()`
        /// without an address: Tauri can't parse an empty one and says no.
        #[unsafe(super(NSObject))]
        #[name = "FoxliteBlankAction"]
        struct BlankAction;

        impl BlankAction {
            #[unsafe(method_id(request))]
            fn request(&self) -> Retained<NSURLRequest> {
                let url = NSURL::URLWithString(ns_string!("about:blank")).expect("about:blank");
                NSURLRequest::requestWithURL(&url)
            }
        }

        unsafe impl NSObjectProtocol for BlankAction {}
    );

    /// In front of wry's `createWebViewWithConfiguration…`: notes who opens
    /// the window, for `on_new_window`.
    unsafe extern "C-unwind" fn create_window(
        this: *mut AnyObject,
        sel: Sel,
        view: *mut WKWebView,
        config: *mut AnyObject,
        action: *mut AnyObject,
        features: *mut AnyObject,
    ) -> *mut AnyObject {
        let (Some(wry), Some(a)) = (
            WRY_CREATE.get(),
            (action as *mut WKNavigationAction).as_ref(),
        ) else {
            return std::ptr::null_mut();
        };
        let blank = a
            .request()
            .URL()
            .is_none_or(|u| u.absoluteString().is_none_or(|s| s.is_empty()));
        let stand_in: Option<Retained<BlankAction>> =
            blank.then(|| msg_send![super(BlankAction::alloc().set_ivars(())), init]);
        let action = stand_in
            .as_deref()
            .map_or(action, |b| b as *const BlankAction as *mut AnyObject);
        BY_OWNER.with(|b| b.set(crate::native::user_initiated(a)));
        let made = wry(this, sel, view, config, action, features);
        BY_OWNER.with(|b| b.set(false));
        made
    }

    /// Did the owner's click or key open the window `on_new_window` is being
    /// asked about, rather than a script by itself?
    pub fn opened_by_owner() -> bool {
        BY_OWNER.with(Cell::get)
    }

    /// Make a pop-up's web view (`f`) without Tauri's first load. WebKit
    /// loads what the page asked for into it, and the page may write there
    /// at once: a blank page loaded on top would take the place of both.
    pub fn making_popup<T>(f: impl FnOnce() -> T) -> T {
        MAKING.with(|m| m.set(true));
        let made = f();
        MAKING.with(|m| m.set(false));
        made
    }

    unsafe extern "C-unwind" fn load_request(
        this: *mut AnyObject,
        sel: Sel,
        request: *mut AnyObject,
    ) -> *mut AnyObject {
        if MAKING.with(Cell::get) {
            return std::ptr::null_mut();
        }
        WEBKIT_LOAD
            .get()
            .map_or(std::ptr::null_mut(), |f| f(this, sel, request))
    }

    // ---- attachments ----------------------------------------------------------------

    /// Is it a file the site sent to be saved, not shown (`decide_response`)?
    /// Not in an agent's tab: nothing downloads there.
    pub(crate) unsafe fn to_be_saved(view: &WKWebView, response: *mut AnyObject) -> bool {
        let Some(response) = response.as_ref() else {
            return false;
        };
        if crate::agent::mac::is_agent_view(view) {
            return false;
        }
        let http: Option<Retained<AnyObject>> = msg_send![response, response];
        http.is_some_and(|r| {
            let is: bool = msg_send![&*r, isKindOfClass: class!(NSHTTPURLResponse)];
            let header: Option<Retained<NSString>> = if is {
                msg_send![&*r, valueForHTTPHeaderField: ns_string!("Content-Disposition")]
            } else {
                None
            };
            header.is_some_and(|h| is_attachment(&h.to_string()))
        })
    }

    /// Has `view` never had a page on screen (a blank one doesn't count)?
    pub(crate) unsafe fn never_showed(view: &WKWebView) -> bool {
        let list: Retained<AnyObject> = msg_send![view, backForwardList];
        let current: Option<Retained<AnyObject>> = msg_send![&*list, currentItem];
        let back: *mut AnyObject = msg_send![&*list, backItem];
        back.is_null()
            && current.is_none_or(|item| {
                let url: Option<Retained<NSURL>> = msg_send![&*item, URL];
                url.and_then(|u| u.absoluteString())
                    .is_none_or(|u| u.to_string() == "about:blank")
            })
    }

    // ---- sleeping tabs ----------------------------------------------------------------

    /// Is the page using the camera or the microphone (muted counts: the
    /// call goes on), or showing the screen to somebody?
    pub fn capturing(webview: &Webview) -> bool {
        let out = Arc::new(AtomicBool::new(false));
        let o = out.clone();
        with_view(webview, move |v| {
            o.store(unsafe { captures(v) }, Ordering::SeqCst);
        });
        out.load(Ordering::SeqCst)
    }

    pub(crate) unsafe fn captures(view: &WKWebView) -> bool {
        // WKMediaCaptureStateNone = 0; macOS 12+, the screen's is private.
        let mut state: isize = 0;
        if view.respondsToSelector(sel!(cameraCaptureState)) {
            let camera: isize = msg_send![view, cameraCaptureState];
            let microphone: isize = msg_send![view, microphoneCaptureState];
            state = camera | microphone;
        }
        if view.respondsToSelector(sel!(_displayCaptureState)) {
            let screen: isize = msg_send![view, _displayCaptureState];
            state |= screen;
        }
        state != 0
    }

    /// Back/forward list, scroll position and half-filled fields of
    /// `webview`'s page, as WebKit keeps them (`interactionState`, macOS
    /// 12+). For memory only: it is what the tab visited.
    pub fn page_state(webview: &Webview) -> Option<Vec<u8>> {
        let out = Arc::new(Mutex::new(None));
        let put = out.clone();
        with_view(webview, move |v| {
            *put.lock().unwrap_or_else(|e| e.into_inner()) = unsafe { state_of(v) };
        });
        let state = out.lock().unwrap_or_else(|e| e.into_inner()).take();
        state
    }

    pub(crate) unsafe fn state_of(view: &WKWebView) -> Option<Vec<u8>> {
        if !view.respondsToSelector(sel!(interactionState)) {
            return None;
        }
        let state: Option<Retained<AnyObject>> = msg_send![view, interactionState];
        let state = state?;
        let data: bool = msg_send![&*state, isKindOfClass: class!(NSData)];
        if !data {
            return None;
        }
        let len: usize = msg_send![&*state, length];
        let bytes: *const std::ffi::c_void = msg_send![&*state, bytes];
        if bytes.is_null() || len > STATE_CAP {
            return None;
        }
        Some(std::slice::from_raw_parts(bytes.cast::<u8>(), len).to_vec())
    }

    /// Give a new web view the `state` a tab slept with: it goes to the page
    /// it was on, by history (so through `native::decide_policy`). False
    /// when WebKit makes nothing of it.
    pub fn restore(webview: &Webview, state: Vec<u8>) -> bool {
        let label = webview.label().to_string();
        let out = Arc::new(AtomicBool::new(false));
        let o = out.clone();
        with_view(webview, move |v| {
            o.store(unsafe { restore_in(v, &label, &state) }, Ordering::SeqCst);
        });
        out.load(Ordering::SeqCst)
    }

    pub(crate) unsafe fn restore_in(view: &WKWebView, label: &str, state: &[u8]) -> bool {
        if !view.respondsToSelector(sel!(setInteractionState:)) {
            return false;
        }
        let data: Retained<AnyObject> = msg_send![
            class!(NSData),
            dataWithBytes: state.as_ptr().cast::<std::ffi::c_void>(),
            length: state.len()
        ];
        let _: () = msg_send![view, setInteractionState: &*data];
        crate::native::name_entries(view);
        let list: Retained<AnyObject> = msg_send![view, backForwardList];
        let item: Option<Retained<AnyObject>> = msg_send![&*list, currentItem];
        let Some(item) = item else { return false };
        let url: Option<Retained<NSURL>> = msg_send![&*item, URL];
        if let Some(url) = url.and_then(|u| u.absoluteString()) {
            crate::native::comes_back(label, &url.to_string());
        }
        true
    }

    /// Is `action` the load a waking tab's view was built with? Then the
    /// view is ready for its state (and `WAKE` itself never loads).
    pub(crate) unsafe fn wakes(action: &WKNavigationAction) -> bool {
        let url = action.request().URL().and_then(|u| u.absoluteString());
        url.is_some_and(|u| u.to_string() == WAKE)
    }

    /// Would `action` send a form again (WKNavigationTypeFormResubmitted, in
    /// the tab's whole page)? Going back to the answer of a form does, when
    /// WebKit no longer has that page — always so in a tab that slept.
    pub(crate) unsafe fn sends_again(action: &WKNavigationAction) -> bool {
        let frame: *mut AnyObject = msg_send![action, targetFrame];
        action.navigationType().0 == 4 && !frame.is_null() && msg_send![frame, isMainFrame]
    }

    /// Nothing on screen yet: a tab that has just woken.
    pub(crate) fn blank(view: &WKWebView) -> bool {
        committed(view).is_none_or(|c| c.is_empty())
    }

    // ---- installing -------------------------------------------------------------------

    /// On wry's web view class (the class of `view`).
    ///
    /// # Safety
    /// `view` is a live web view of the class wry gives every page; once.
    pub(crate) unsafe fn install_view_methods(view: &WKWebView) {
        let cls: *const AnyClass = msg_send![view, class];
        let Some(cls) = cls.as_ref() else { return };
        let Some(webkit) = cls.superclass() else {
            return;
        };
        let dragging = sel!(draggingUpdated:);
        if let (Some(ours), Some(theirs)) = (
            cls.instance_method(dragging),
            webkit.instance_method(dragging),
        ) {
            let _ = WRY_DRAGGING.set(std::mem::transmute::<Imp, DragImp>(ours.implementation()));
            let _ =
                WEBKIT_DRAGGING.set(std::mem::transmute::<Imp, DragImp>(theirs.implementation()));
            objc2::ffi::class_replaceMethod(
                cls as *const AnyClass as *mut AnyClass,
                dragging,
                std::mem::transmute::<DragImp, Imp>(dragging_updated as DragImp),
                c"Q@:@".as_ptr(),
            );
        }
        let load = sel!(loadRequest:);
        if let Some(theirs) = cls.instance_method(load) {
            let _ = WEBKIT_LOAD.set(std::mem::transmute::<Imp, LoadImp>(theirs.implementation()));
            objc2::ffi::class_replaceMethod(
                cls as *const AnyClass as *mut AnyClass,
                load,
                std::mem::transmute::<LoadImp, Imp>(load_request as LoadImp),
                c"@@:@".as_ptr(),
            );
        }
    }

    /// On wry's UI delegate class.
    ///
    /// # Safety
    /// `cls` is that class; once, before the first tab gets its delegate.
    pub(crate) unsafe fn install_ui_methods(cls: *mut AnyClass) {
        objc2::ffi::class_addMethod(
            cls,
            sel!(_webView:dragDestinationActionMaskForDraggingInfo:),
            std::mem::transmute::<DropActionsImp, Imp>(drop_actions as DropActionsImp),
            c"Q@:@@".as_ptr(),
        );
        objc2::ffi::class_addMethod(
            cls,
            sel!(_webView:printFrame:),
            std::mem::transmute::<PrintImp, Imp>(print_frame as PrintImp),
            c"v@:@@".as_ptr(),
        );
        let create =
            sel!(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:);
        if let Some(m) = cls.as_ref().and_then(|c| c.instance_method(create)) {
            let ours = std::mem::transmute::<CreateImp, Imp>(create_window as CreateImp);
            let wry = m.set_implementation(ours);
            let _ = WRY_CREATE.set(std::mem::transmute::<Imp, CreateImp>(wry));
        }
        crate::dbg_log!("page hooks: drops, printing and new windows installed");
    }
}

#[cfg(windows)]
use crate::win::page as imp;

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use tauri::Webview;

    pub fn opened_by_owner() -> bool {
        false
    }
    pub fn making_popup<T>(f: impl FnOnce() -> T) -> T {
        f()
    }
    pub fn capturing(_webview: &Webview) -> bool {
        false
    }
    pub fn page_state(_webview: &Webview) -> Option<Vec<u8>> {
        None
    }
    pub fn restore(_webview: &Webview, _state: Vec<u8>) -> bool {
        false
    }
}

pub use imp::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_windows_keep_their_opener() {
        let keeps = |url: &str, sized, owner| keeps_opener(&url.parse().unwrap(), sized, owner);
        assert!(keeps("https://id.example/login", true, false));
        assert!(!keeps("https://a.example/", false, true), "a tab");
        for url in ["about:blank", "blob:https://a.example/1"] {
            assert!(keeps(url, false, true), "{url}");
            assert!(!keeps(url, false, false), "{url}: a script by itself");
        }
        for url in [
            "tauri://localhost/settings.html",
            "data:text/html,x",
            "file:///etc/hosts",
        ] {
            assert!(!keeps(url, true, true), "{url}");
        }
    }

    #[test]
    fn attachments() {
        assert!(is_attachment("attachment"));
        assert!(is_attachment("Attachment; filename=\"a; b.csv\""));
        assert!(!is_attachment("inline; filename=\"attachment.pdf\""));
        assert!(!is_attachment("filename=attachment"));
        assert!(!is_attachment(""));
    }
}
