//! Split view's native pieces (macOS): the **divider** between the two
//! panes — drag to resize, double-click for 50/50, a resize cursor on hover
//! — and the focused pane's accent **ring**. The divider sits in the gap
//! between the two tab webviews, where neither the chrome webview nor a page
//! reaches, so it has to be a view of the window's own: two small plain
//! NSViews in the content view (made once per window, hidden while no split
//! shows). They draw a few pixels with AppKit only when something changes —
//! no layers to animate, nothing running while idle, no webview.
//!
//! Plus the hook that makes a click in a pane focus it: child webviews never
//! take focus by themselves, but a click does make the clicked one the first
//! responder, and wry's WKWebView class tells us (`becomeFirstResponder`,
//! swizzled once like the page hooks in native.rs).

/// Callbacks into the split controller (`split.rs`). They run on the main
/// thread from AppKit event handling, never inside a WebKit callout — but
/// `focused` runs inside `makeFirstResponder:`, so it must defer real work.
pub struct Hooks {
    /// The divider of window `label` was dragged to window x (logical px).
    pub drag: DragHook,
    /// A divider drag ended (window label).
    pub drag_end: Box<dyn Fn(&str)>,
    /// The divider was double-clicked: back to 50/50 (window label).
    pub reset: Box<dyn Fn(&str)>,
    /// Tab webview `label` became the first responder (a click in it).
    pub focused: Box<dyn Fn(&str)>,
}

/// (window label, window x).
pub type DragHook = Box<dyn Fn(&str, f64)>;

/// The chrome's colours, for the ring and the divider's grip: the accent
/// (sRGB 0…1) and whether the theme is dark.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub accent: (f64, f64, f64),
    pub dark: bool,
}

impl Default for Style {
    /// Foxlite's dark accent until the chrome reports the real one.
    fn default() -> Self {
        Style {
            accent: (
                0xf2 as f64 / 255.0,
                0x8c as f64 / 255.0,
                0x45 as f64 / 255.0,
            ),
            dark: true,
        }
    }
}

/// Parse a CSS colour as the chrome computes it ("rgb(242, 140, 69)",
/// "rgba(…)", or "#f28c45") into sRGB 0…1.
pub fn parse_color(css: &str) -> Option<(f64, f64, f64)> {
    let s = css.trim();
    if let Some(hex) = s.strip_prefix('#') {
        if hex.len() == 6 {
            let c = |i: usize| {
                u8::from_str_radix(&hex[i..i + 2], 16)
                    .ok()
                    .map(|v| v as f64 / 255.0)
            };
            return Some((c(0)?, c(2)?, c(4)?));
        }
        return None;
    }
    let inner = s
        .strip_prefix("rgba(")
        .or_else(|| s.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let mut parts = inner
        .split([',', ' ', '/'])
        .filter(|p| !p.is_empty())
        .map(|p| p.trim().parse::<f64>().ok());
    let mut channel = || -> Option<f64> { Some((parts.next()??).clamp(0.0, 255.0) / 255.0) };
    Some((channel()?, channel()?, channel()?))
}

pub use imp::*;

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::ptr::null_mut;
    use std::rc::Rc;
    use std::sync::OnceLock;

    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, NSObject, Sel};
    use objc2::{class, define_class, msg_send, sel, DefinedClass, MainThreadMarker};
    use objc2_app_kit::{NSEvent, NSView};
    use objc2_foundation::{NSObjectProtocol, NSPoint, NSRect, NSSize};
    use objc2_web_kit::WKWebView;
    use tauri::Webview;

    use super::{Hooks, Style};
    use crate::layout::Rect;
    use crate::native::{label_of, with_view};

    /// Width of the ring's stroke and of the divider's grip (points).
    const RING_LINE: f64 = 1.5;
    const GRIP_W: f64 = 2.0;
    /// Grip length at rest / under the pointer or dragging.
    const GRIP_H: f64 = 28.0;
    const GRIP_H_HOT: f64 = 44.0;

    /// A window's divider and focus ring.
    type Views = (Retained<SplitDivider>, Retained<FocusRing>);

    thread_local! {
        static HOOKS: RefCell<Option<Rc<Hooks>>> = const { RefCell::new(None) };
        static STYLE: Cell<Style> = Cell::new(Style::default());
        /// Window label → its divider and ring.
        static VIEWS: RefCell<HashMap<String, Views>> = RefCell::new(HashMap::new());
    }

    /// Run a hook (cloned out first, so it may re-enter this module).
    fn call(f: impl FnOnce(&Hooks)) {
        if let Some(h) = HOOKS.with(|h| h.borrow().clone()) {
            f(&h);
        }
    }

    unsafe fn srgb(c: (f64, f64, f64), alpha: f64) -> Retained<AnyObject> {
        msg_send![class!(NSColor), colorWithSRGBRed: c.0, green: c.1, blue: c.2, alpha: alpha]
    }

    unsafe fn rounded(r: NSRect, radius: f64) -> Retained<AnyObject> {
        msg_send![class!(NSBezierPath), bezierPathWithRoundedRect: r, xRadius: radius, yRadius: radius]
    }

    fn set_resize_cursor() {
        unsafe {
            let c: Retained<AnyObject> = msg_send![class!(NSCursor), resizeLeftRightCursor];
            let _: () = msg_send![&*c, set];
        }
    }

    pub struct DividerIvars {
        window: RefCell<String>,
        hover: Cell<bool>,
        drag: Cell<bool>,
    }

    define_class!(
        // The divider: the gap between the panes. Takes clicks (and the
        // first click in an inactive window), never moves the window.
        #[unsafe(super(NSView, objc2_app_kit::NSResponder, NSObject))]
        #[thread_kind = objc2::MainThreadOnly]
        #[name = "FoxliteSplitDivider"]
        #[ivars = DividerIvars]
        pub struct SplitDivider;

        impl SplitDivider {
            #[unsafe(method(mouseDownCanMoveWindow))]
            fn can_move_window(&self) -> bool {
                false
            }

            #[unsafe(method(acceptsFirstMouse:))]
            fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
                true
            }

            #[unsafe(method(mouseDown:))]
            fn mouse_down(&self, event: &NSEvent) {
                let clicks: isize = unsafe { msg_send![event, clickCount] };
                let label = self.ivars().window.borrow().clone();
                if clicks >= 2 {
                    call(|h| (h.reset)(&label));
                    return;
                }
                self.ivars().drag.set(true);
                set_resize_cursor();
                self.redraw();
            }

            #[unsafe(method(mouseDragged:))]
            fn mouse_dragged(&self, event: &NSEvent) {
                if !self.ivars().drag.get() {
                    return;
                }
                // Over a page WebKit would set its own cursor.
                set_resize_cursor();
                let p: NSPoint = unsafe { msg_send![event, locationInWindow] };
                let label = self.ivars().window.borrow().clone();
                call(|h| (h.drag)(&label, p.x));
            }

            #[unsafe(method(mouseUp:))]
            fn mouse_up(&self, _event: &NSEvent) {
                if self.ivars().drag.replace(false) {
                    self.redraw();
                    let label = self.ivars().window.borrow().clone();
                    call(|h| (h.drag_end)(&label));
                }
            }

            #[unsafe(method(mouseEntered:))]
            fn mouse_entered(&self, _event: &NSEvent) {
                self.ivars().hover.set(true);
                self.redraw();
            }

            #[unsafe(method(mouseExited:))]
            fn mouse_exited(&self, _event: &NSEvent) {
                self.ivars().hover.set(false);
                self.redraw();
            }

            #[unsafe(method(cursorUpdate:))]
            fn cursor_update(&self, _event: &NSEvent) {
                set_resize_cursor();
            }

            #[unsafe(method(resetCursorRects))]
            fn reset_cursor_rects(&self) {
                unsafe {
                    let b: NSRect = msg_send![self, bounds];
                    let c: Retained<AnyObject> = msg_send![class!(NSCursor), resizeLeftRightCursor];
                    let _: () = msg_send![self, addCursorRect: b, cursor: &*c];
                }
            }

            /// A short grip in the middle: faint at rest, stronger under the
            /// pointer, the accent while dragging.
            #[unsafe(method(drawRect:))]
            fn draw_rect(&self, _dirty: NSRect) {
                let style = STYLE.with(|s| s.get());
                let (hover, drag) = (self.ivars().hover.get(), self.ivars().drag.get());
                unsafe {
                    let b: NSRect = msg_send![self, bounds];
                    let h = if hover || drag { GRIP_H_HOT } else { GRIP_H }.min(b.size.height);
                    let r = NSRect::new(
                        NSPoint::new(
                            ((b.size.width - GRIP_W) / 2.0).round(),
                            ((b.size.height - h) / 2.0).round(),
                        ),
                        NSSize::new(GRIP_W, h),
                    );
                    let ink = if style.dark { (1.0, 1.0, 1.0) } else { (0.0, 0.0, 0.0) };
                    let color = if drag {
                        srgb(style.accent, 1.0)
                    } else if hover {
                        srgb(ink, if style.dark { 0.55 } else { 0.45 })
                    } else {
                        srgb(ink, if style.dark { 0.22 } else { 0.18 })
                    };
                    let _: () = msg_send![&*color, setFill];
                    let _: () = msg_send![&*rounded(r, GRIP_W / 2.0), fill];
                }
            }
        }

        unsafe impl NSObjectProtocol for SplitDivider {}
    );

    impl SplitDivider {
        fn new(mtm: MainThreadMarker, window: &str) -> Retained<Self> {
            let this = mtm.alloc::<Self>().set_ivars(DividerIvars {
                window: RefCell::new(window.to_string()),
                hover: Cell::new(false),
                drag: Cell::new(false),
            });
            let this: Retained<Self> =
                unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
            // Enter / exit (the grip) and the cursor, wherever the view is.
            // NSTrackingMouseEnteredAndExited | CursorUpdate | ActiveAlways
            // | InVisibleRect.
            let options: usize = 0x01 | 0x04 | 0x80 | 0x200;
            unsafe {
                let area: Retained<AnyObject> = msg_send![
                    msg_send![class!(NSTrackingArea), alloc],
                    initWithRect: NSRect::ZERO,
                    options: options,
                    owner: &*this,
                    userInfo: std::ptr::null::<AnyObject>()
                ];
                let _: () = msg_send![&*this, addTrackingArea: &*area];
            }
            this
        }

        fn redraw(&self) {
            let _: () = unsafe { msg_send![self, setNeedsDisplay: true] };
        }
    }

    pub struct RingIvars;

    define_class!(
        // The focused pane's ring: drawn in the gap round the pane, never
        // takes a click.
        #[unsafe(super(NSView, objc2_app_kit::NSResponder, NSObject))]
        #[thread_kind = objc2::MainThreadOnly]
        #[name = "FoxliteSplitFocusRing"]
        #[ivars = RingIvars]
        pub struct FocusRing;

        impl FocusRing {
            #[unsafe(method(hitTest:))]
            fn hit_test(&self, _point: NSPoint) -> *mut NSView {
                null_mut()
            }

            #[unsafe(method(drawRect:))]
            fn draw_rect(&self, _dirty: NSRect) {
                let style = STYLE.with(|s| s.get());
                unsafe {
                    let b: NSRect = msg_send![self, bounds];
                    // The stroke's centre line half a line in from the edge:
                    // the ring fills the band's outer 1.5 of its 2 points,
                    // a hair clear of the page.
                    let inset = RING_LINE / 2.0;
                    let r = NSRect::new(
                        NSPoint::new(b.origin.x + inset, b.origin.y + inset),
                        NSSize::new(b.size.width - RING_LINE, b.size.height - RING_LINE),
                    );
                    let color = srgb(style.accent, if style.dark { 0.9 } else { 0.8 });
                    let _: () = msg_send![&*color, setStroke];
                    let path = rounded(r, 4.0);
                    let _: () = msg_send![&*path, setLineWidth: RING_LINE];
                    let _: () = msg_send![&*path, stroke];
                }
            }
        }

        unsafe impl NSObjectProtocol for FocusRing {}
    );

    impl FocusRing {
        fn new(mtm: MainThreadMarker) -> Retained<Self> {
            let this = mtm.alloc::<Self>().set_ivars(RingIvars);
            unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] }
        }
    }

    /// Show `view` at `frame` (window coordinates, bottom-left origin), or
    /// hide it — touching only what changed.
    unsafe fn place(view: &NSView, frame: Option<NSRect>) {
        let hidden: bool = msg_send![view, isHidden];
        match frame {
            Some(f) => {
                let now: NSRect = msg_send![view, frame];
                if now != f {
                    let _: () = msg_send![view, setFrame: f];
                    let _: () = msg_send![view, setNeedsDisplay: true];
                }
                if hidden {
                    let _: () = msg_send![view, setHidden: false];
                }
            }
            None if !hidden => {
                let _: () = msg_send![view, setHidden: true];
            }
            None => {}
        }
    }

    /// Put window `win`'s divider and focus ring at these frames (window
    /// logical px, top-left origin; `None` hides them). `chrome` is the
    /// window's chrome webview: its superview is the content view the tab
    /// webviews live in. The views are made on first use, just below the
    /// chrome (above the window's vibrancy view, which sits at the bottom);
    /// they never overlap a page, so their order among the tab views
    /// doesn't matter, and the chrome is raised over them for an overlay.
    pub fn sync(chrome: &Webview, win: &str, divider: Option<Rect>, ring: Option<Rect>) {
        // The common case — a window that never showed a split — costs a
        // map lookup.
        if divider.is_none() && ring.is_none() && VIEWS.with(|v| !v.borrow().contains_key(win)) {
            return;
        }
        let win = win.to_string();
        with_view(chrome, move |view| unsafe {
            let (Some(superview), Some(mtm)) = (view.superview(), MainThreadMarker::new()) else {
                return;
            };
            let b: NSRect = msg_send![&*superview, bounds];
            let flipped: bool = msg_send![&*superview, isFlipped];
            let to_ns = |r: Rect| {
                let y = if flipped {
                    r.y
                } else {
                    b.size.height - r.y - r.h
                };
                NSRect::new(NSPoint::new(r.x, y), NSSize::new(r.w, r.h))
            };
            let made = VIEWS.with(|v| v.borrow().get(&win).cloned());
            let (div, ring_view) = match made {
                Some(v) => v,
                None if divider.is_none() && ring.is_none() => return,
                None => {
                    let div = SplitDivider::new(mtm, &win);
                    let ring_view = FocusRing::new(mtm);
                    for v in [&**ring_view as &NSView, &**div as &NSView] {
                        let _: () = msg_send![v, setHidden: true];
                        let _: () = msg_send![
                            &*superview,
                            addSubview: v,
                            positioned: -1isize, // NSWindowBelow
                            relativeTo: view
                        ];
                    }
                    VIEWS.with(|m| {
                        m.borrow_mut()
                            .insert(win.clone(), (div.clone(), ring_view.clone()))
                    });
                    (div, ring_view)
                }
            };
            place(&div, divider.map(to_ns));
            place(&ring_view, ring.map(to_ns));
        });
    }

    /// Window `win` is gone: drop its views.
    pub fn forget(win: &str) {
        if let Some((div, ring)) = VIEWS.with(|v| v.borrow_mut().remove(win)) {
            div.removeFromSuperview();
            ring.removeFromSuperview();
        }
    }

    /// New accent / theme from the chrome: repaint what shows.
    pub fn set_style(style: Style) {
        if STYLE.with(|s| s.replace(style)) == style {
            return;
        }
        VIEWS.with(|v| {
            for (div, ring) in v.borrow().values() {
                unsafe {
                    let _: () = msg_send![&**div, setNeedsDisplay: true];
                    let _: () = msg_send![&**ring, setNeedsDisplay: true];
                }
            }
        });
    }

    // ---- a click in a pane focuses it ------------------------------------------

    type BecomeImp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> Bool;
    static SUPER_BECOME: OnceLock<BecomeImp> = OnceLock::new();

    unsafe extern "C-unwind" fn become_first_responder(this: *mut AnyObject, sel: Sel) -> Bool {
        let ok = match SUPER_BECOME.get() {
            Some(f) => f(this, sel),
            None => Bool::YES,
        };
        if ok.as_bool() {
            if let Some(label) = (this as *mut WKWebView).as_ref().and_then(label_of) {
                call(|h| (h.focused)(&label));
            }
        }
        ok
    }

    /// Wire the hooks and, once, hook `becomeFirstResponder` on wry's
    /// WKWebView class (the class of `chrome`'s view — every tab shares it).
    pub fn install(chrome: &Webview, hooks: Hooks) {
        HOOKS.with(|h| *h.borrow_mut() = Some(Rc::new(hooks)));
        if SUPER_BECOME.get().is_some() {
            return;
        }
        with_view(chrome, |view| unsafe {
            let cls: *const AnyClass = msg_send![view, class];
            let Some(cls) = cls.as_ref() else {
                return;
            };
            let sel = sel!(becomeFirstResponder);
            let Some(m) = cls.instance_method(sel) else {
                return;
            };
            if SUPER_BECOME
                .set(std::mem::transmute::<Imp, BecomeImp>(m.implementation()))
                .is_err()
            {
                return;
            }
            let types = if cfg!(target_arch = "aarch64") {
                c"B@:"
            } else {
                c"c@:"
            };
            objc2::ffi::class_replaceMethod(
                cls as *const AnyClass as *mut AnyClass,
                sel,
                std::mem::transmute::<BecomeImp, Imp>(become_first_responder as BecomeImp),
                types.as_ptr(),
            );
            crate::dbg_log!(
                "split: pane focus hook installed on {}",
                cls.name().to_string_lossy()
            );
        });
    }

    /// Debug/self-test only: (divider shown, its frame; ring shown, its
    /// frame) for window `win`, in window coordinates (bottom-left origin).
    #[cfg(debug_assertions)]
    pub fn report(win: &str) -> Option<(bool, [f64; 4], bool, [f64; 4])> {
        VIEWS.with(|v| {
            let v = v.borrow();
            let (div, ring) = v.get(win)?;
            unsafe {
                let r4 = |r: NSRect| [r.origin.x, r.origin.y, r.size.width, r.size.height];
                let dh: bool = msg_send![&**div, isHidden];
                let rh: bool = msg_send![&**ring, isHidden];
                let df: NSRect = msg_send![&**div, frame];
                let rf: NSRect = msg_send![&**ring, frame];
                Some((!dh, r4(df), !rh, r4(rf)))
            }
        })
    }

    /// Debug/self-test only: drive the divider like a mouse would — a drag
    /// to window x, or a double-click.
    #[cfg(debug_assertions)]
    pub fn simulate(win: &str, drag_to: Option<f64>) {
        let label = win.to_string();
        match drag_to {
            Some(x) => {
                call(|h| (h.drag)(&label, x));
                call(|h| (h.drag_end)(&label));
            }
            None => call(|h| (h.reset)(&label)),
        }
    }
}

#[cfg(windows)]
use crate::win::split as imp;

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use super::{Hooks, Style};
    use crate::layout::Rect;
    use tauri::Webview;

    pub fn sync(_chrome: &Webview, _win: &str, _divider: Option<Rect>, _ring: Option<Rect>) {}
    pub fn forget(_win: &str) {}
    pub fn set_style(_style: Style) {}
    pub fn install(_chrome: &Webview, _hooks: Hooks) {}
    #[cfg(debug_assertions)]
    pub fn report(_win: &str) -> Option<(bool, [f64; 4], bool, [f64; 4])> {
        None
    }
    #[cfg(debug_assertions)]
    pub fn simulate(_win: &str, _drag_to: Option<f64>) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_computed_colours() {
        let near = |a: (f64, f64, f64), b: (f64, f64, f64)| {
            (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9 && (a.2 - b.2).abs() < 1e-9
        };
        let fox = (242.0 / 255.0, 140.0 / 255.0, 69.0 / 255.0);
        assert!(near(parse_color("rgb(242, 140, 69)").unwrap(), fox));
        assert!(near(parse_color(" rgba(242, 140, 69, 0.5) ").unwrap(), fox));
        assert!(near(parse_color("rgb(242 140 69 / 50%)").unwrap(), fox));
        assert!(near(parse_color("#f28c45").unwrap(), fox));
        assert!(parse_color("#f28").is_none());
        assert!(parse_color("color(display-p3 1 0 0)").is_none());
        assert!(parse_color("rgb(1, 2)").is_none());
        assert_eq!(Style::default().accent, fox);
    }
}
