//! Small native panels over a page (macOS): the list of saved logins under
//! a login field, and the "Save this password?" question in the page's
//! top-right corner. AppKit views in the window, above the page's view: the
//! page can't draw one, cover one or see that one is there, and none ever
//! takes the keyboard from the page. A pop-up, which has no toolbar for
//! notices, gets them as a third one (`say`).
//!
//! One list at most (there is one focused field); one question per tab,
//! which hides and comes back with its tab. Nothing is allocated while no
//! panel shows, and `sync` (called after every layout pass) then returns at
//! once.

/// One row of the list.
pub struct Row {
    pub title: String,
    /// SF Symbol name.
    pub symbol: &'static str,
}

/// What the question panel says.
#[derive(Clone)]
pub struct Question {
    pub title: String,
    pub detail: String,
    /// The user name, which can be corrected before saving.
    pub user: String,
    pub yes: &'static str,
    /// "Never for This Site"; empty = no such button.
    pub never: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Yes, with the (corrected) user name.
    Yes(String),
    NotNow,
    Never,
}

/// A list row was clicked (its index).
pub type Pick = Box<dyn Fn(usize)>;
pub type Answered = Box<dyn FnOnce(Answer)>;

/// Clicks this soon after the list or a question appeared weren't meant for
/// it (a page can time either to land under the pointer). One that comes too
/// soon starts the wait again: fast clicking never gets through.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub(crate) const TOO_SOON_MS: u64 = 500;

/// The same for one that appears right under the pointer.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub(crate) const UNDER_POINTER_MS: u64 = 1200;

const GAP: f64 = 4.0;

/// Where a panel of `size` goes for the field at `field` (x, y, w, h) in a
/// page of `page` (all from the page's top left): under the field, over it
/// when there is no room below, always inside the page.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub(crate) fn drop_at(field: [f64; 4], size: (f64, f64), page: (f64, f64)) -> (f64, f64) {
    let [fx, fy, _, fh] = field;
    let below = fy + fh + GAP;
    let above = fy - GAP - size.1;
    let y = if below + size.1 <= page.1 || above < 0.0 {
        below
    } else {
        above
    };
    let inside = |v: f64, len: f64, room: f64| v.min(room - len - GAP).max(GAP);
    (inside(fx, size.0, page.0), inside(y, size.1, page.1))
}

/// `title` with its middle left out, `keep` characters long: both ends of
/// an address say whose it is.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub(crate) fn shorten(title: &str, keep: usize) -> String {
    let chars: Vec<char> = title.chars().collect();
    if chars.len() <= keep {
        return title.to_string();
    }
    let left = keep.saturating_sub(1).div_ceil(2);
    let right = keep.saturating_sub(1) - left;
    let mut out: String = chars[..left].iter().collect();
    out.push('…');
    out.extend(&chars[chars.len() - right..]);
    out
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject};
    use objc2::{class, define_class, msg_send, sel, DefinedClass, MainThreadMarker};
    use objc2_app_kit::NSView;
    use objc2_foundation::{NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
    use objc2_web_kit::WKWebView;
    use tauri::Webview;

    use super::{
        drop_at, shorten, Answer, Answered, Pick, Question, Row, TOO_SOON_MS, UNDER_POINTER_MS,
    };
    use crate::native::with_view;

    const ROW: f64 = 28.0;
    const PAD: f64 = 6.0;
    const ASK_W: f64 = 330.0;
    /// How long a message stays.
    const SAY_SECS: f64 = 5.0;

    /// Is a click on a panel meant for it?
    #[derive(Clone)]
    struct Guard(Rc<Cell<(Instant, Duration)>>);

    impl Guard {
        fn new() -> Self {
            let wait = Duration::from_millis(TOO_SOON_MS);
            Guard(Rc::new(Cell::new((Instant::now(), wait))))
        }

        /// The panel `card` came on screen.
        unsafe fn shown(&self, card: &AnyObject) {
            let ms = if under_pointer(card) {
                UNDER_POINTER_MS
            } else {
                TOO_SOON_MS
            };
            self.0.set((Instant::now(), Duration::from_millis(ms)));
        }

        fn lets_through(&self) -> bool {
            let (since, wait) = self.0.get();
            let ready = since.elapsed() >= wait;
            if !ready {
                self.0.set((Instant::now(), wait));
            }
            ready
        }
    }

    unsafe fn under_pointer(card: &AnyObject) -> bool {
        let window: Option<Retained<AnyObject>> = msg_send![card, window];
        window.is_some_and(|window| {
            let at: NSPoint = msg_send![class!(NSEvent), mouseLocation];
            let at: NSPoint = msg_send![&*window, convertPointFromScreen: at];
            let none = std::ptr::null::<AnyObject>();
            let at: NSPoint = msg_send![card, convertPoint: at, fromView: none];
            let b: NSRect = msg_send![card, bounds];
            (0.0..=b.size.width).contains(&at.x) && (0.0..=b.size.height).contains(&at.y)
        })
    }

    struct Panel {
        view: Retained<AnyObject>,
        page: objc2::rc::Weak<WKWebView>,
        guard: Guard,
        /// Buttons hold their target weakly.
        _target: Retained<Target>,
    }

    struct List {
        label: String,
        panel: Panel,
    }

    thread_local! {
        static LIST: RefCell<Option<List>> = const { RefCell::new(None) };
        static ASKS: RefCell<HashMap<String, Panel>> = RefCell::new(HashMap::new());
        /// The message showing; its window keeps it.
        static SAID: RefCell<objc2::rc::Weak<AnyObject>> = RefCell::default();
    }

    pub struct TargetIvars {
        act: Box<dyn Fn(isize)>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = objc2::MainThreadOnly]
        #[name = "FoxlitePanelTarget"]
        #[ivars = TargetIvars]
        pub struct Target;

        impl Target {
            #[unsafe(method(act:))]
            fn act(&self, sender: &AnyObject) {
                let tag: isize = unsafe { msg_send![sender, tag] };
                (self.ivars().act)(tag);
            }
        }

        unsafe impl NSObjectProtocol for Target {}
    );

    fn target(act: Box<dyn Fn(isize)>) -> Option<Retained<Target>> {
        let mtm = MainThreadMarker::new()?;
        let this = mtm.alloc::<Target>().set_ivars(TargetIvars { act });
        Some(unsafe { msg_send![super(this), init] })
    }

    fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
    }

    /// A rounded, bordered, opaque box with a shadow, in the window's own
    /// colours.
    pub(crate) unsafe fn card(w: f64, h: f64) -> Retained<AnyObject> {
        let b: Retained<AnyObject> =
            msg_send![msg_send![class!(NSBox), alloc], initWithFrame: rect(0.0, 0.0, w, h)];
        let _: () = msg_send![&*b, setBoxType: 4usize]; // NSBoxCustom
        let _: () = msg_send![&*b, setTitlePosition: 0usize]; // NSNoTitle
        let _: () = msg_send![&*b, setBorderWidth: 1.0f64];
        let _: () = msg_send![&*b, setCornerRadius: 9.0f64];
        let _: () = msg_send![&*b, setContentViewMargins: NSSize::new(0.0, 0.0)];
        let fill: Retained<AnyObject> = msg_send![class!(NSColor), windowBackgroundColor];
        let line: Retained<AnyObject> = msg_send![class!(NSColor), separatorColor];
        let _: () = msg_send![&*b, setFillColor: &*fill];
        let _: () = msg_send![&*b, setBorderColor: &*line];
        let _: () = msg_send![&*b, setWantsLayer: true];
        let shadow: Retained<AnyObject> = msg_send![class!(NSShadow), new];
        let _: () = msg_send![&*shadow, setShadowBlurRadius: 14.0f64];
        let _: () = msg_send![&*shadow, setShadowOffset: NSSize::new(0.0, -4.0)];
        let dark: Retained<AnyObject> =
            msg_send![class!(NSColor), colorWithWhite: 0.0f64, alpha: 0.3f64];
        let _: () = msg_send![&*shadow, setShadowColor: &*dark];
        let _: () = msg_send![&*b, setShadow: &*shadow];
        b
    }

    /// Add `child` to `card` at (x, y from the card's top).
    pub(crate) unsafe fn put(
        card: &AnyObject,
        child: &AnyObject,
        x: f64,
        top: f64,
        w: f64,
        h: f64,
    ) {
        let bounds: NSRect = msg_send![card, frame];
        let _: () = msg_send![child, setFrame: rect(x, bounds.size.height - top - h, w, h)];
        let content: Retained<AnyObject> = msg_send![card, contentView];
        let _: () = msg_send![&*content, addSubview: child];
    }

    pub(crate) unsafe fn text(s: &str, size: f64, bold: bool, dim: bool) -> Retained<AnyObject> {
        let t: Retained<AnyObject> =
            msg_send![class!(NSTextField), labelWithString: &*NSString::from_str(s)];
        let font: Retained<AnyObject> = if bold {
            msg_send![class!(NSFont), boldSystemFontOfSize: size]
        } else {
            msg_send![class!(NSFont), systemFontOfSize: size]
        };
        let _: () = msg_send![&*t, setFont: &*font];
        let _: () = msg_send![&*t, setLineBreakMode: 5isize]; // truncate in the middle
        if dim {
            let c: Retained<AnyObject> = msg_send![class!(NSColor), secondaryLabelColor];
            let _: () = msg_send![&*t, setTextColor: &*c];
        }
        t
    }

    unsafe fn button(title: &str, target: &Target, tag: isize) -> Retained<AnyObject> {
        let b: Retained<AnyObject> = msg_send![
            class!(NSButton),
            buttonWithTitle: &*NSString::from_str(title),
            target: target,
            action: sel!(act:)
        ];
        let _: () = msg_send![&*b, setTag: tag];
        // The page keeps the keyboard.
        let _: () = msg_send![&*b, setRefusesFirstResponder: true];
        b
    }

    /// A menu-like row: symbol, title, highlighted under the mouse.
    unsafe fn list_row(row: &Row, width: f64, target: &Target, tag: isize) -> Retained<AnyObject> {
        let b = button(&row.title, target, tag);
        let _: () = msg_send![&*b, setBezelStyle: 13usize]; // accessory bar
        let _: () = msg_send![&*b, setShowsBorderOnlyWhileMouseInside: true];
        let _: () = msg_send![&*b, setAlignment: 0isize]; // left
        let symbol: Option<Retained<AnyObject>> = msg_send![
            class!(NSImage),
            imageWithSystemSymbolName: &*NSString::from_str(row.symbol),
            accessibilityDescription: std::ptr::null::<NSString>()
        ];
        if let Some(symbol) = symbol {
            let _: () = msg_send![&*b, setImage: &*symbol];
            let _: () = msg_send![&*b, setImagePosition: 7isize]; // leading
        }
        // As dark as a menu's items.
        let ink: Retained<AnyObject> = msg_send![class!(NSColor), labelColor];
        let _: () = msg_send![&*b, setContentTintColor: &*ink];
        // A title that doesn't fit is shortened here: left to AppKit, it
        // would push the symbol out of line with the other rows'.
        let mut keep = row.title.chars().count();
        loop {
            let size: NSSize = msg_send![&*b, intrinsicContentSize];
            if size.width <= width || keep <= 8 {
                break;
            }
            keep = ((keep as f64 * width / size.width) as usize).clamp(8, keep - 1);
            let short = NSString::from_str(&shorten(&row.title, keep));
            let _: () = msg_send![&*b, setTitle: &*short];
        }
        if keep < row.title.chars().count() {
            let full = NSString::from_str(&row.title);
            let _: () = msg_send![&*b, setToolTip: &*full];
            let _: () = msg_send![&*b, setAccessibilityLabel: &*full];
        }
        b
    }

    /// The list's card for `rows` and its size.
    pub(crate) unsafe fn list_card(
        rows: &[Row],
        width: f64,
        target: &Target,
    ) -> (Retained<AnyObject>, f64, f64) {
        let w = width.clamp(240.0, 380.0);
        let h = rows.len() as f64 * ROW + 2.0 * PAD;
        let card = card(w, h);
        for (i, row) in rows.iter().enumerate() {
            let b = list_row(row, w - 2.0 * PAD, target, i as isize);
            let top = PAD + i as f64 * ROW;
            put(&card, &b, PAD, top + 2.0, w - 2.0 * PAD, ROW - 4.0);
        }
        let name = NSString::from_str("Saved passwords");
        let _: () = msg_send![&*card, setAccessibilityLabel: &*name];
        (card, w, h)
    }

    /// Put `card` over `page` with its top left at (x, y) in the page. It is
    /// (re-)added only when it isn't in the page's window yet: a new view
    /// goes on top, and re-adding would take an edited field's keyboard.
    unsafe fn attach(page: &WKWebView, card: &AnyObject, x: f64, y: f64) {
        let Some(superview) = page.superview() else {
            return;
        };
        let size: NSRect = msg_send![card, frame];
        let bounds: NSRect = msg_send![page, bounds];
        let flipped: bool = msg_send![page, isFlipped];
        let y = if flipped {
            y
        } else {
            bounds.size.height - y - size.size.height
        };
        let at: NSRect = msg_send![
            page,
            convertRect: rect(x, y, size.size.width, size.size.height),
            toView: &*superview
        ];
        let _: () = msg_send![card, setFrame: at];
        let current: *mut AnyObject = msg_send![card, superview];
        let there = &*superview as *const NSView as *const AnyObject;
        if !std::ptr::eq(current, there) {
            let _: () = msg_send![&*superview, addSubview: card];
        }
    }

    unsafe fn page_size(page: &WKWebView) -> (f64, f64) {
        let b: NSRect = msg_send![page, bounds];
        (b.size.width, b.size.height)
    }

    /// Show the list for tab `webview` under the field at `field` (CSS
    /// pixels of the page area); an earlier list goes.
    pub fn show_list(webview: &Webview, field: [f64; 4], rows: Vec<Row>, pick: Pick) {
        let label = webview.label().to_string();
        let pick = MainOnly(pick);
        with_view(webview, move |page| {
            let pick = pick; // the whole wrapper, not its field
            unsafe { list_over(page, label, field, &rows, pick.0) }
        });
    }

    pub(crate) unsafe fn list_over(
        page: &WKWebView,
        label: String,
        field: [f64; 4],
        rows: &[Row],
        pick: Pick,
    ) {
        hide_list();
        let hidden: bool = msg_send![page, isHiddenOrHasHiddenAncestor];
        if hidden || rows.is_empty() || field.iter().any(|v| !v.is_finite()) {
            return;
        }
        let zoom: f64 = msg_send![page, pageZoom];
        let field = field.map(|v| v * zoom);
        let Some(target) = target(Box::new(move |i| {
            // One click, meant for this list.
            let ready = LIST.with(|l| {
                l.borrow()
                    .as_ref()
                    .is_some_and(|l| l.panel.guard.lets_through())
            });
            if ready {
                hide_list_soon();
                pick(i.max(0) as usize);
            }
        })) else {
            return;
        };
        let (card, w, h) = list_card(rows, field[2], &target);
        let (x, y) = drop_at(field, (w, h), page_size(page));
        attach(page, &card, x, y);
        let guard = Guard::new();
        guard.shown(&card);
        LIST.with(|l| {
            *l.borrow_mut() = Some(List {
                label,
                panel: Panel {
                    view: card,
                    page: objc2::rc::Weak::new(page),
                    guard,
                    _target: target,
                },
            })
        });
    }

    /// `with_view` wants `Send`; it runs its closure right here on the main
    /// thread (see there), so nothing crosses a thread.
    struct MainOnly<T>(T);
    unsafe impl<T> Send for MainOnly<T> {}

    pub fn hide_list() {
        if let Some(list) = LIST.with(|l| l.borrow_mut().take()) {
            unsafe {
                let _: () = msg_send![&*list.panel.view, removeFromSuperview];
            }
        }
    }

    /// From a click on one of its own buttons: AppKit is still using them.
    fn hide_list_soon() {
        if let Some(list) = LIST.with(|l| l.borrow_mut().take()) {
            unsafe {
                let _: () = msg_send![&*list.panel.view, setHidden: true];
            }
            drop_later(list.panel);
        }
    }

    /// Take a panel out of the window on the next run-loop turn.
    fn drop_later(panel: Panel) {
        let panel = MainOnly(Cell::new(Some(panel)));
        let block = block2::RcBlock::new(move || {
            if let Some(p) = panel.0.take() {
                unsafe {
                    let _: () = msg_send![&*p.view, removeFromSuperview];
                }
            }
        });
        unsafe {
            let queue: Retained<AnyObject> = msg_send![class!(NSOperationQueue), mainQueue];
            let _: () = msg_send![&*queue, addOperationWithBlock: &*block];
        }
    }

    /// The question's card: title, site, user name, buttons. Tags: 1 yes,
    /// 0 not now, 2 never. Also returns the user-name field.
    pub(crate) unsafe fn ask_card(
        q: &Question,
        target: &Target,
    ) -> (Retained<AnyObject>, Retained<AnyObject>) {
        let h = 138.0;
        let card = card(ASK_W, h);
        let inner = ASK_W - 28.0;
        put(
            &card,
            &text(&q.title, 13.0, true, false),
            14.0,
            12.0,
            inner,
            18.0,
        );
        put(
            &card,
            &text(&q.detail, 11.5, false, true),
            14.0,
            31.0,
            inner,
            16.0,
        );
        let user: Retained<AnyObject> =
            msg_send![class!(NSTextField), textFieldWithString: &*NSString::from_str(&q.user)];
        let hint = NSString::from_str("User name");
        let _: () = msg_send![&*user, setPlaceholderString: &*hint];
        let _: () = msg_send![&*user, setAccessibilityLabel: &*hint];
        put(&card, &user, 14.0, 57.0, inner, 24.0);
        // Buttons by what one sees of them: older systems draw them smaller
        // than their frame.
        let place = |b: &AnyObject, left: Option<f64>, right: f64| -> f64 {
            let _: () = msg_send![b, sizeToFit];
            let frame: NSRect = msg_send![b, frame];
            let seen: NSRect = msg_send![b, alignmentRectForFrame: frame];
            let w = seen.size.width.max(74.0);
            let x = left.unwrap_or(right - w);
            let want = rect(x, 14.0, w.min(right - x), seen.size.height);
            let _: () = msg_send![b, setFrame: {
                let f: NSRect = msg_send![b, frameForAlignmentRect: want];
                f
            }];
            let content: Retained<AnyObject> = msg_send![&*card, contentView];
            let _: () = msg_send![&*content, addSubview: b];
            x
        };
        let mut right = ASK_W - 14.0;
        for (title, tag) in [(q.yes, 1), ("Not Now", 0)] {
            right = place(&button(title, target, tag), None, right) - 8.0;
        }
        if !q.never.is_empty() {
            place(&button(q.never, target, 2), Some(14.0), right);
        }
        let _: () = msg_send![&*card, setAccessibilityLabel: &*NSString::from_str(&q.title)];
        (card, user)
    }

    /// Ask in tab `webview`; an unanswered earlier question of that tab is
    /// dropped (its `done` never runs).
    pub fn ask(webview: &Webview, q: Question, done: Answered) {
        let label = webview.label().to_string();
        let done = MainOnly(done);
        with_view(webview, move |page| {
            let done = done;
            unsafe { ask_over(page, label, &q, done.0) }
        });
    }

    pub(crate) unsafe fn ask_over(page: &WKWebView, label: String, q: &Question, done: Answered) {
        type Read = RefCell<Option<Retained<AnyObject>>>;
        drop_ask(&label);
        let done = Cell::new(Some(done));
        let field: std::rc::Rc<Read> = std::rc::Rc::default();
        let (read, whose) = (field.clone(), label.clone());
        let guard = Guard::new();
        let meant = guard.clone();
        let Some(target) = target(Box::new(move |tag| {
            if !meant.lets_through() {
                return;
            }
            let Some(done) = done.take() else { return };
            let user: Option<Retained<NSString>> = read
                .borrow_mut()
                .take()
                .and_then(|f| msg_send![&*f, stringValue]);
            let user = user.map(|s| s.to_string()).unwrap_or_default();
            if let Some(p) = ASKS.with(|a| a.borrow_mut().remove(&whose)) {
                let _: () = msg_send![&*p.view, setHidden: true];
                drop_later(p);
            }
            done(match tag {
                1 => Answer::Yes(user.trim().to_string()),
                2 => Answer::Never,
                _ => Answer::NotNow,
            });
        })) else {
            return;
        };
        let (card, user) = ask_card(q, &target);
        *field.borrow_mut() = Some(user);
        let panel = Panel {
            view: card,
            page: objc2::rc::Weak::new(page),
            guard,
            _target: target,
        };
        place_ask(&panel, page);
        panel.guard.shown(&panel.view);
        ASKS.with(|a| a.borrow_mut().insert(label, panel));
    }

    unsafe fn place_ask(p: &Panel, page: &WKWebView) {
        let hidden: bool = msg_send![page, isHiddenOrHasHiddenAncestor];
        let was_hidden: bool = msg_send![&*p.view, isHidden];
        let _: () = msg_send![&*p.view, setHidden: hidden];
        if !hidden {
            let (w, _) = page_size(page);
            attach(page, &p.view, (w - ASK_W - 12.0).max(4.0), 10.0);
            if was_hidden {
                p.guard.shown(&p.view);
            }
        }
    }

    /// Drop tab `label`'s unanswered question.
    pub fn drop_ask(label: &str) {
        if let Some(p) = ASKS.with(|a| a.borrow_mut().remove(label)) {
            unsafe {
                let _: () = msg_send![&*p.view, removeFromSuperview];
            }
        }
    }

    /// Say `what` in the corner of the pop-up `webview` for a moment. The
    /// next message takes its place.
    pub fn say(webview: &Webview, what: &str) {
        let what = what.to_string();
        with_view(webview, move |page| {
            unsafe { say_over(page, &what) };
        });
    }

    pub(crate) unsafe fn say_over(page: &WKWebView, what: &str) -> Retained<AnyObject> {
        if let Some(earlier) = SAID.with(|s| s.borrow().load()) {
            let _: () = msg_send![&*earlier, removeFromSuperview];
        }
        let label: Retained<AnyObject> =
            msg_send![class!(NSTextField), wrappingLabelWithString: &*NSString::from_str(what)];
        let font: Retained<AnyObject> = msg_send![class!(NSFont), systemFontOfSize: 12.5f64];
        let _: () = msg_send![&*label, setFont: &*font];
        // The page keeps the keyboard.
        let _: () = msg_send![&*label, setSelectable: false];
        let (page_w, _) = page_size(page);
        let w = ASK_W.min(page_w - 24.0).max(120.0);
        let fits: NSSize = msg_send![&*label, sizeThatFits: NSSize::new(w - 28.0, 1e4)];
        let h = fits.height.ceil();
        let card = card(w, h + 20.0);
        put(&card, &label, 14.0, 10.0, w - 28.0, h);
        let _: () = msg_send![&*card, setAccessibilityLabel: &*NSString::from_str(what)];
        attach(page, &card, (page_w - w - 12.0).max(4.0), 10.0);
        let _: () = msg_send![
            &*card,
            performSelector: sel!(removeFromSuperview),
            withObject: std::ptr::null::<AnyObject>(),
            afterDelay: SAY_SECS
        ];
        SAID.with(|s| *s.borrow_mut() = objc2::rc::Weak::from_retained(&card));
        card
    }

    /// `webkit_probe` only: the panels' views (list, question of `label`).
    #[cfg(debug_assertions)]
    pub(crate) fn views_for_probe(label: &str) -> [Option<Retained<AnyObject>>; 2] {
        [
            LIST.with(|l| l.borrow().as_ref().map(|l| l.panel.view.clone())),
            ASKS.with(|a| a.borrow().get(label).map(|p| p.view.clone())),
        ]
    }

    /// After a layout pass: questions follow their page's place and
    /// visibility; the list goes with any change.
    pub fn sync() {
        let gone = LIST.with(|l| {
            l.borrow().as_ref().is_some_and(|l| {
                l.panel
                    .page
                    .load()
                    .is_none_or(|page| unsafe { msg_send![&*page, isHiddenOrHasHiddenAncestor] })
            })
        });
        if gone {
            hide_list();
        }
        ASKS.with(|a| {
            for p in a.borrow().values() {
                if let Some(page) = p.page.load() {
                    unsafe { place_ask(p, &page) };
                }
            }
        });
    }

    /// The tab (or pop-up) `label` is going.
    pub fn forget(label: &str) {
        let ours = LIST.with(|l| l.borrow().as_ref().is_some_and(|l| l.label == label));
        if ours {
            hide_list();
        }
        drop_ask(label);
    }

    /// The same choice as a real menu at the field, for the keyboard
    /// (Edit ▸ Fill Password). Returns once it is closed; call it with no
    /// lock held.
    pub fn pop_menu(webview: &Webview, field: [f64; 4], rows: Vec<Row>, pick: Pick) {
        let pick = MainOnly(pick);
        with_view(webview, move |page| unsafe {
            let pick = pick;
            let chosen: std::rc::Rc<Cell<isize>> = std::rc::Rc::new(Cell::new(-1));
            let c = chosen.clone();
            let Some(target) = target(Box::new(move |i| c.set(i))) else {
                return;
            };
            let menu: Retained<AnyObject> = msg_send![class!(NSMenu), new];
            let _: () = msg_send![&*menu, setAutoenablesItems: false];
            for (i, row) in rows.iter().enumerate() {
                let item: Retained<AnyObject> = msg_send![
                    msg_send![class!(NSMenuItem), alloc],
                    initWithTitle: &*NSString::from_str(&row.title),
                    action: sel!(act:),
                    keyEquivalent: &*NSString::from_str("")
                ];
                let _: () = msg_send![&*item, setTarget: &*target];
                let _: () = msg_send![&*item, setTag: i as isize];
                let _: () = msg_send![&*menu, addItem: &*item];
            }
            let zoom: f64 = msg_send![page, pageZoom];
            let (_, h) = page_size(page);
            let flipped: bool = msg_send![page, isFlipped];
            let y = (field[1] + field[3]) * zoom + 2.0;
            let at = NSPoint::new(field[0] * zoom, if flipped { y } else { h - y });
            let _: bool = msg_send![
                &*menu,
                popUpMenuPositioningItem: std::ptr::null::<AnyObject>(),
                atLocation: at,
                inView: page
            ];
            if chosen.get() >= 0 {
                (pick.0)(chosen.get() as usize);
            }
        });
    }
}

#[cfg(windows)]
use crate::win::panel as imp;

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use super::{Answered, Pick, Question, Row};
    use tauri::Webview;

    pub fn show_list(_webview: &Webview, _field: [f64; 4], _rows: Vec<Row>, _pick: Pick) {}
    pub fn hide_list() {}
    pub fn ask(_webview: &Webview, _q: Question, _done: Answered) {}
    pub fn drop_ask(_label: &str) {}
    pub fn say(_webview: &Webview, _what: &str) {}
    pub fn sync() {}
    pub fn forget(_label: &str) {}
    pub fn pop_menu(_webview: &Webview, _field: [f64; 4], _rows: Vec<Row>, _pick: Pick) {}
}

pub use imp::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_names_keep_both_ends() {
        assert_eq!(shorten("me@example.com", 20), "me@example.com");
        assert_eq!(shorten("me@example.com", 14), "me@example.com");
        assert_eq!(shorten("somebody@example.com", 9), "some….com");
        assert_eq!(shorten("ünïcödé nâme", 5), "ün…me");
        for keep in 1..12 {
            assert_eq!(shorten("abcdefghijklm", keep).chars().count(), keep);
        }
    }

    #[test]
    fn the_list_opens_under_its_field_and_stays_in_the_page() {
        let page = (1000.0, 600.0);
        let size = (300.0, 100.0);
        // Under the field.
        assert_eq!(
            drop_at([50.0, 80.0, 200.0, 30.0], size, page),
            (50.0, 114.0)
        );
        // No room below: above it.
        assert_eq!(
            drop_at([50.0, 550.0, 200.0, 30.0], size, page),
            (50.0, 446.0)
        );
        // At the right edge: pushed in.
        assert_eq!(drop_at([950.0, 80.0, 40.0, 30.0], size, page).0, 696.0);
        // A page too small for either: still inside.
        let (x, y) = drop_at([5.0, 40.0, 50.0, 20.0], size, (200.0, 90.0));
        assert_eq!((x, y), (GAP, GAP));
        // A field scrolled off to the left.
        assert_eq!(drop_at([-500.0, 80.0, 200.0, 30.0], size, page).0, GAP);
    }
}
