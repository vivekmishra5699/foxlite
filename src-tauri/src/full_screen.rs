//! A page that takes the whole screen — a video, a game, any element — also
//! takes the address bar away, and could draw one of its own. So Foxlite says
//! whose page it is: a short notice at the top of the screen, by the address
//! WebKit committed, once the page is there and again when another site's
//! page is, for as long as it is full screen.
//!
//! The notice is an AppKit view over the page's: the page can't cover it or
//! see it, and it lets clicks through and never has the keyboard.
//!
//! WebKit tells of full screen by `WKWebView.fullscreenState`, which can be
//! observed (macOS 13). Before that, by the notifications of the window it
//! makes for it.

/// How long the notice stays.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub(crate) const STAYS: f64 = 3.0;

/// What it says: whose page, and the rest of the sentence.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub(crate) fn wording(url: &str) -> (String, &'static str) {
    let who = if crate::url_util::is_internal(url) && !url.is_empty() {
        "Foxlite".to_string()
    } else {
        crate::url_util::whose(url)
    };
    (who, "is full screen: press Esc to leave")
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::ptr::null_mut;

    use block2::RcBlock;
    use objc2::rc::{Retained, Weak};
    use objc2::runtime::{AnyClass, AnyObject, NSObject};
    use objc2::{
        class, define_class, msg_send, sel, AllocAnyThread, DefinedClass, MainThreadMarker,
    };
    use objc2_app_kit::NSView;
    use objc2_foundation::{
        ns_string, NSDictionary, NSKeyValueChangeKey, NSKeyValueObservingOptions,
        NSObjectNSKeyValueObserverRegistration, NSObjectProtocol, NSPoint, NSRect, NSSize,
        NSString,
    };
    use objc2_web_kit::WKWebView;
    use tauri::Webview;

    use super::{wording, STAYS};
    use crate::native::{addresses, with_view};
    use crate::native_panel::{card, put, text};

    /// `WKFullscreenStateInFullscreen`
    const IN_FULL_SCREEN: isize = 2;
    /// From the top of the screen.
    const TOP: f64 = 28.0;
    const HEIGHT: f64 = 38.0;
    /// Room for the card's shadow.
    const AROUND: f64 = 20.0;

    define_class!(
        /// Holds the card, and isn't there for the mouse.
        #[unsafe(super(NSView))]
        #[thread_kind = objc2::MainThreadOnly]
        #[name = "FoxliteFullScreenNotice"]
        struct Notice;

        impl Notice {
            #[unsafe(method(hitTest:))]
            fn hit_test(&self, _at: NSPoint) -> *mut AnyObject {
                null_mut()
            }
        }

        unsafe impl NSObjectProtocol for Notice {}
    );

    struct Ivars {
        view: Retained<WKWebView>,
        /// WebKit has `fullscreenState`.
        state: bool,
        /// Else: its window said so.
        entered: Cell<bool>,
        /// Whose page the last notice named; empty while not full screen.
        told: RefCell<String>,
        notice: RefCell<Weak<Notice>>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "FoxliteFullScreenObserver"]
        #[ivars = Ivars]
        struct Observer;

        impl Observer {
            #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
            fn observe_value(
                &self,
                _key_path: Option<&NSString>,
                _of_object: Option<&AnyObject>,
                _change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>,
                _context: *mut c_void,
            ) {
                unsafe { self.look() };
            }

            #[unsafe(method(windowEntered:))]
            fn window_entered(&self, note: &AnyObject) {
                unsafe {
                    if self.is_ours(note) {
                        self.ivars().entered.set(true);
                        self.look();
                    }
                }
            }

            #[unsafe(method(windowLeaves:))]
            fn window_leaves(&self, note: &AnyObject) {
                unsafe {
                    if self.ivars().entered.get() && self.is_ours(note) {
                        self.ivars().entered.set(false);
                        self.look();
                    }
                }
            }
        }

        unsafe impl NSObjectProtocol for Observer {}
    );

    impl Observer {
        fn new(view: Retained<WKWebView>, state: bool) -> Retained<Self> {
            let this = Self::alloc().set_ivars(Ivars {
                view,
                state,
                entered: Cell::new(false),
                told: RefCell::default(),
                notice: RefCell::default(),
            });
            let this: Retained<Self> = unsafe { msg_send![super(this), init] };
            let view = &this.ivars().view;
            unsafe {
                if state {
                    view.addObserver_forKeyPath_options_context(
                        &this,
                        ns_string!("fullscreenState"),
                        NSKeyValueObservingOptions::empty(),
                        null_mut(),
                    );
                } else {
                    let center: Retained<AnyObject> =
                        msg_send![class!(NSNotificationCenter), defaultCenter];
                    for (act, name) in [
                        (
                            sel!(windowEntered:),
                            ns_string!("NSWindowDidEnterFullScreenNotification"),
                        ),
                        (
                            sel!(windowLeaves:),
                            ns_string!("NSWindowWillExitFullScreenNotification"),
                        ),
                    ] {
                        let _: () = msg_send![
                            &*center,
                            addObserver: &*this,
                            selector: act,
                            name: name,
                            object: std::ptr::null::<AnyObject>()
                        ];
                    }
                }
            }
            this
        }

        /// Is this about the window WebKit made for our page? (Foxlite's own
        /// windows go full screen, too, address bar and all.)
        unsafe fn is_ours(&self, note: &AnyObject) -> bool {
            let window: *mut AnyObject = msg_send![note, object];
            let of_page: *mut AnyObject = msg_send![&*self.ivars().view, window];
            if window.is_null() || !std::ptr::eq(window, of_page) {
                return false;
            }
            AnyClass::get(c"WebCoreFullScreenWindow")
                .is_some_and(|c| msg_send![window, isKindOfClass: c])
        }

        /// Something changed: say whose page it is if that isn't said yet.
        unsafe fn look(&self) {
            let ivars = self.ivars();
            let full = if ivars.state {
                let state: isize = msg_send![&*ivars.view, fullscreenState];
                state == IN_FULL_SCREEN
            } else {
                ivars.entered.get()
            };
            if !full {
                if !ivars.told.borrow().is_empty() {
                    ivars.told.borrow_mut().clear();
                    self.hide();
                }
                return;
            }
            let (who, rest) = wording(&addresses(&ivars.view).1);
            if *ivars.told.borrow() != who {
                self.hide();
                let notice = show(&ivars.view, &who, rest);
                *ivars.notice.borrow_mut() = notice;
                *ivars.told.borrow_mut() = who;
            }
        }

        fn hide(&self) {
            if let Some(n) = self.ivars().notice.take().load() {
                n.removeFromSuperview();
            }
        }
    }

    impl Drop for Observer {
        fn drop(&mut self) {
            let ivars = self.ivars();
            unsafe {
                if ivars.state {
                    let key = ns_string!("fullscreenState");
                    ivars.view.removeObserver_forKeyPath(self, key);
                } else {
                    let center: Retained<AnyObject> =
                        msg_send![class!(NSNotificationCenter), defaultCenter];
                    let _: () = msg_send![&*center, removeObserver: &*self];
                }
            }
            self.hide();
        }
    }

    unsafe fn later(secs: f64, then: impl Fn() + 'static) {
        let then = RcBlock::new(move |_: *mut AnyObject| then());
        let _: *mut AnyObject = msg_send![
            class!(NSTimer),
            scheduledTimerWithTimeInterval: secs,
            repeats: false,
            block: &*then
        ];
    }

    /// The notice over `page`, top centre. It goes by itself.
    unsafe fn show(page: &WKWebView, who: &str, rest: &str) -> Weak<Notice> {
        let Some((notice, size)) = draw(who, rest) else {
            return Weak::default();
        };
        // Beside the page, above it: where WebKit put it on the full screen.
        let window: Option<Retained<AnyObject>> = msg_send![page, window];
        let above: Option<Retained<NSView>> = match page.superview() {
            Some(s) => Some(s),
            None => window.and_then(|w| msg_send![&*w, contentView]),
        };
        let Some(above) = above else {
            return Weak::default();
        };
        let b: NSRect = msg_send![&*above, bounds];
        let flipped: bool = msg_send![&*above, isFlipped];
        let x = ((b.size.width - size.width) / 2.0).round();
        let y = TOP - AROUND;
        let y = if flipped {
            y
        } else {
            b.size.height - y - size.height
        };
        let at = NSPoint::new(b.origin.x + x, b.origin.y + y);
        let _: () = msg_send![&*notice, setFrame: NSRect::new(at, size)];
        // Left, right and below give way: NSViewMinXMargin (1), MaxX (4),
        // MinY (8) or, upside down, MaxY (32).
        let mask: usize = 1 | 4 | if flipped { 32 } else { 8 };
        let _: () = msg_send![&*notice, setAutoresizingMask: mask];
        above.addSubview(&notice);
        let there = Weak::from_retained(&notice);
        let it = there.clone();
        later(STAYS, move || {
            let Some(n) = it.load() else { return };
            let fading: Retained<AnyObject> = msg_send![&*n, animator];
            let _: () = msg_send![&*fading, setAlphaValue: 0.0f64];
            let it = it.clone();
            later(0.3, move || {
                if let Some(n) = it.load() {
                    n.removeFromSuperview();
                }
            });
        });
        there
    }

    /// The card with its words, and the size of all of it.
    unsafe fn draw(who: &str, rest: &str) -> Option<(Retained<Notice>, NSSize)> {
        let mtm = MainThreadMarker::new()?;
        let (who, rest) = (text(who, 13.0, true, false), text(rest, 13.0, false, false));
        let width = |t: &AnyObject| -> NSSize { msg_send![t, fittingSize] };
        let (a, b) = (width(&who), width(&rest));
        let (aw, bw) = (a.width.ceil(), b.width.ceil());
        let w = 16.0 + aw + bw + 16.0;
        let card = card(w, HEIGHT);
        let _: () = msg_send![&*card, setCornerRadius: HEIGHT / 2.0];
        let top = ((HEIGHT - a.height) / 2.0).round();
        put(&card, &who, 16.0, top, aw, a.height);
        put(&card, &rest, 16.0 + aw, top, bw, b.height);
        let size = NSSize::new(w + 2.0 * AROUND, HEIGHT + 2.0 * AROUND);
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), size);
        let notice = mtm.alloc::<Notice>();
        let notice: Retained<Notice> = msg_send![notice, initWithFrame: frame];
        let _: () = msg_send![&*card, setFrameOrigin: NSPoint::new(AROUND, AROUND)];
        let _: () = msg_send![&*notice, addSubview: &*card];
        Some((notice, size))
    }

    thread_local! {
        /// By web view label; each keeps its web view (see `forget`).
        static WATCHED: RefCell<HashMap<String, Retained<Observer>>> =
            RefCell::new(HashMap::new());
    }

    /// Tell whose page it is whenever `webview` is full screen. Ends with
    /// `forget`, which has to come before the web view can go.
    pub fn watch(webview: &Webview) {
        let label = webview.label().to_string();
        with_view(webview, move |view| {
            let state = view.respondsToSelector(sel!(fullscreenState));
            watch_view(label, view, state);
        });
    }

    pub(crate) fn watch_view(label: String, view: &WKWebView, state: bool) {
        // SAFETY: a live object.
        let view = unsafe { Retained::retain(view as *const _ as *mut WKWebView) };
        if let Some(view) = view {
            let observer = Observer::new(view, state);
            let old = WATCHED.with(|w| w.borrow_mut().insert(label, observer));
            drop(old);
        }
    }

    /// Web view `label` has a new page (WebKit's commit). Free while it isn't
    /// full screen.
    pub fn moved(label: &str) {
        let observer = WATCHED.with(|w| w.borrow().get(label).cloned());
        if let Some(o) = observer {
            unsafe { o.look() };
        }
    }

    pub fn forget(label: &str) {
        let gone = WATCHED.with(|w| w.borrow_mut().remove(label));
        drop(gone);
    }

    /// `webkit_probe` only: the notice that is up for `label`.
    #[cfg(debug_assertions)]
    pub(crate) fn notice_for_probe(label: &str) -> Option<Retained<AnyObject>> {
        WATCHED.with(|w| {
            let w = w.borrow();
            let n = w.get(label)?.ivars().notice.borrow().load()?;
            let up: *mut AnyObject = unsafe { msg_send![&*n, superview] };
            (!up.is_null()).then(|| Retained::into_super(Retained::into_super(n)).into())
        })
    }
}

#[cfg(windows)]
use crate::win::full_screen as imp;

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    pub fn watch(_webview: &tauri::Webview) {}
    pub fn moved(_label: &str) {}
}

pub use imp::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_names_the_page() {
        let who = |u: &str| wording(u).0;
        assert_eq!(who("https://evil.example/bank.com"), "evil.example");
        assert_eq!(who("http://evil.example/"), "http://evil.example");
        assert_eq!(who("blob:null/1-2"), "blob:");
        assert_eq!(who("blob:https://evil.example/1"), "evil.example");
        assert_eq!(who(""), "about:blank");
        assert_eq!(who("https://bank.com@evil.example/"), "evil.example");
        assert!(
            who("https://bank.com.signin.secure.verify.evil.example/").ends_with(".evil.example")
        );
    }
}
