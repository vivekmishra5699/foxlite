//! The small panels over a page on Windows: saved logins under a login
//! field, "Save this password?" in the page's top right corner, and what a
//! pop-up has to say. What they are for and when a click counts:
//! `native_panel`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use tauri::Webview;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, EM_SETLIMITTEXT, ODS_FOCUS, ODS_SELECTED, WM_MOUSELEAVE,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::pane::{self, Font, Pane};
use super::{scale_of, View, Wide};
use crate::native_panel::{
    drop_at, shorten, Answer, Answered, Pick, Question, Row, TOO_SOON_MS, UNDER_POINTER_MS,
};

const ROW: f64 = 28.0;
const PAD: f64 = 6.0;
const ASK_W: f64 = 330.0;
/// How long a message stays.
const SAY: Duration = Duration::from_secs(5);
/// Letters of a login in the list.
const KEEP: usize = 44;

/// Is a click on a panel meant for it?
#[derive(Clone, Default)]
struct Guard(Rc<Cell<Option<(Instant, Duration)>>>);

impl Guard {
    fn shown(&self, hwnd: HWND) {
        let ms = if pane::under_pointer(hwnd) {
            UNDER_POINTER_MS
        } else {
            TOO_SOON_MS
        };
        self.0
            .set(Some((Instant::now(), Duration::from_millis(ms))));
    }

    fn lets_through(&self) -> bool {
        match self.0.get() {
            Some((since, wait)) if since.elapsed() >= wait => true,
            Some((_, wait)) => {
                self.0.set(Some((Instant::now(), wait)));
                false
            }
            None => false,
        }
    }
}

struct List {
    label: String,
    _pane: Pane,
}

struct Ask {
    pane: Pane,
    guard: Guard,
    size: (i32, i32),
}

thread_local! {
    static LIST: RefCell<Option<List>> = const { RefCell::new(None) };
    static ASKS: RefCell<HashMap<String, Ask>> = RefCell::new(HashMap::new());
    static SAID: RefCell<Option<(u32, Pane)>> = const { RefCell::new(None) };
}

/// Foxlite quits.
pub(super) fn leave() {
    drop(LIST.take());
    drop(ASKS.take());
    drop(SAID.take());
}

/// Drop a pane once its own message (if this is one) is over.
fn drop_later<T: 'static>(pane: T) {
    super::later(move || drop(pane));
}

/// Is the page of this web view on screen?
fn page_shows(label: &str) -> bool {
    super::view(label).is_some_and(|v| unsafe { IsWindowVisible(v.container()) }.as_bool())
}

fn symbol(name: &str) -> &'static str {
    match name {
        "key.fill" => "\u{E8D7}",
        "person.crop.circle" => "\u{E77B}",
        _ => "\u{E713}",
    }
}

// ---- the list ----------------------------------------------------------------------

/// Show `rows` under the field at `field` of the page (its pixels, from its
/// top left), in place of an earlier list.
pub fn show_list(webview: &Webview, field: [f64; 4], rows: Vec<Row>, pick: Pick) {
    hide_list();
    let Some(v) = super::of(webview) else { return };
    let Some((top, page)) = pane::frame_in_parent(v.container()) else {
        return;
    };
    let s = scale_of(top);
    let px = move |x: f64| (x * s).round() as i32;
    let font = Font::new(13.0 * s, FW_NORMAL, pane::TEXT);
    let symbols = Font::new(14.0 * s, FW_NORMAL, pane::SYMBOLS);
    let titles: Vec<(String, &'static str)> = rows
        .iter()
        .map(|r| (shorten(&r.title, KEEP), symbol(r.symbol)))
        .collect();
    let widest = titles
        .iter()
        .map(|(t, _)| pane::measure(&font, t, 1 << 14).0)
        .max()
        .unwrap_or(0);
    let page_size = (
        f64::from(page.right - page.left) / s,
        f64::from(page.bottom - page.top) / s,
    );
    let text_left = PAD + 32.0;
    let w = (f64::from(widest) / s + text_left + PAD + 12.0)
        .max(field[2].min(320.0))
        .max(200.0)
        .min((page_size.0 - 8.0).max(120.0));
    let h = ROW * titles.len() as f64 + 2.0 * PAD;
    let (x, y) = drop_at(field, (w, h), page_size);

    let hot = Cell::new(None::<usize>);
    let watched = Cell::new(false);
    let guard = Guard::default();
    let meant = guard.clone();
    let count = titles.len();
    let row_at = move |y: i32| -> Option<usize> {
        let i = (f64::from(y) / s - PAD) / ROW;
        (i >= 0.0 && (i as usize) < count).then_some(i as usize)
    };
    let name = titles
        .iter()
        .map(|(t, _)| t.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let pane = Pane::new(
        top,
        &format!("Saved logins: {name}"),
        WINDOW_EX_STYLE(0),
        move |hwnd, message, _, lparam| match message {
            WM_PAINT => pane::paint(hwnd, |dc, r| {
                let look = pane::look();
                pane::fill(dc, r, look.back);
                pane::round(dc, r, px(10.0), look.back, look.line);
                for (i, (title, symbol)) in titles.iter().enumerate() {
                    let row = RECT {
                        left: px(PAD),
                        top: px(PAD + ROW * i as f64),
                        right: r.right - px(PAD),
                        bottom: px(PAD + ROW * (i + 1) as f64),
                    };
                    if hot.get() == Some(i) {
                        pane::round(dc, row, px(6.0), look.hover, look.hover);
                    }
                    let one = DT_SINGLELINE | DT_VCENTER;
                    let icon = RECT {
                        right: px(text_left),
                        ..row
                    };
                    pane::write(dc, &symbols, look.faint, symbol, icon, one | DT_CENTER);
                    let text = RECT {
                        left: px(text_left),
                        right: row.right - px(6.0),
                        ..row
                    };
                    pane::write(dc, &font, look.text, title, text, one | DT_END_ELLIPSIS);
                }
            }),
            WM_MOUSEMOVE => {
                if !watched.replace(true) {
                    super::split::watch_leave(hwnd);
                }
                let now = row_at(pane::point(lparam).1);
                if hot.replace(now) != now {
                    pane::redraw(hwnd);
                }
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                watched.set(false);
                hot.set(None);
                pane::redraw(hwnd);
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                if let Some(i) = row_at(pane::point(lparam).1) {
                    if meant.lets_through() {
                        let gone = LIST.with(|l| l.borrow_mut().take());
                        drop_later(gone);
                        pick(i);
                    }
                }
                Some(LRESULT(0))
            }
            _ => None,
        },
    );
    let Some(pane) = pane else { return };
    let (w, h) = (px(w), px(h));
    pane.shape(pane::rounded(w, h, px(10.0)));
    let (left, from_top) = (page.left + px(x), page.top + px(y));
    pane.show(
        RECT {
            left,
            top: from_top,
            right: left + w,
            bottom: from_top + h,
        },
        None,
    );
    guard.shown(pane.hwnd());
    LIST.with(|l| {
        *l.borrow_mut() = Some(List {
            label: v.label.clone(),
            _pane: pane,
        })
    });
}

pub fn hide_list() {
    let gone = LIST.with(|l| l.borrow_mut().take());
    if gone.is_some() {
        drop_later(gone);
    }
}

// ---- the question ------------------------------------------------------------------

const USER: i32 = 10;
const YES: i32 = 11;
const NO: i32 = 12;
const NEVER: i32 = 13;

pub fn ask(webview: &Webview, q: Question, done: Answered) {
    let Some(v) = super::of(webview) else { return };
    drop_ask(&v.label);
    let Some(ask) = ask_pane(&v, &q, done) else {
        return;
    };
    place_ask(&v, &ask, true);
    ASKS.with(|a| a.borrow_mut().insert(v.label.clone(), ask));
}

fn ask_pane(v: &Rc<View>, q: &Question, done: Answered) -> Option<Ask> {
    let (top, _) = pane::frame_in_parent(v.container())?;
    let s = scale_of(top);
    let px = move |x: f64| (x * s).round() as i32;
    let title_font = Font::new(14.0 * s, FW_SEMIBOLD, pane::TEXT);
    let text_font = Rc::new(Font::new(13.0 * s, FW_NORMAL, pane::TEXT));
    let (w, pad) = (px(ASK_W), px(16.0));
    let inner = w - 2 * pad;
    let title_h = pane::measure(&title_font, &q.title, inner).1;
    let detail_h = pane::measure(&text_font, &q.detail, inner).1;
    let detail_top = pad + title_h + px(4.0);
    let user_top = detail_top + detail_h + px(12.0);
    let user_h = px(32.0);
    let buttons_top = user_top + user_h + px(14.0);
    let button_h = px(30.0);
    let h = buttons_top + button_h + pad;

    let guard = Guard::default();
    let meant = guard.clone();
    let done = Cell::new(Some(done));
    let label = v.label.clone();
    let (title, detail) = (q.title.clone(), q.detail.clone());
    let font = text_font.clone();
    let field_brush = Cell::new(HBRUSH::default());
    let pane = Pane::new(
        top,
        &format!("{} {}", q.title, q.detail),
        WS_EX_CONTROLPARENT,
        move |hwnd, message, wparam, lparam| match message {
            WM_PAINT => pane::paint(hwnd, |dc, r| {
                let look = pane::look();
                pane::fill(dc, r, look.back);
                pane::round(dc, r, px(12.0), look.back, look.line);
                let at = |top, h| RECT {
                    left: pad,
                    top,
                    right: pad + inner,
                    bottom: top + h,
                };
                pane::write(
                    dc,
                    &title_font,
                    look.text,
                    &title,
                    at(pad, title_h),
                    DT_WORDBREAK,
                );
                let (color, d) = (look.faint, at(detail_top, detail_h));
                pane::write(dc, &font, color, &detail, d, DT_WORDBREAK);
                pane::round(
                    dc,
                    at(user_top, user_h),
                    px(8.0),
                    field_back(&look),
                    look.line,
                );
            }),
            // The user name's own colours.
            WM_CTLCOLOREDIT => {
                let look = pane::look();
                let dc = HDC(wparam.0 as *mut _);
                unsafe {
                    SetTextColor(dc, look.text);
                    SetBkColor(dc, field_back(&look));
                    let before = field_brush.replace(CreateSolidBrush(field_back(&look)));
                    let _ = DeleteObject(before.into());
                }
                Some(LRESULT(field_brush.get().0 as isize))
            }
            WM_DRAWITEM => {
                let d = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
                draw_button(d, &font, px(8.0));
                Some(LRESULT(1))
            }
            WM_DESTROY => {
                let _ = unsafe { DeleteObject(field_brush.take().into()) };
                None
            }
            WM_COMMAND => {
                // (0: a button was clicked; the field says other things too.)
                let (id, what) = ((wparam.0 & 0xffff) as i32, wparam.0 >> 16);
                if what != 0 || !matches!(id, YES | NO | NEVER) || !meant.lets_through() {
                    return Some(LRESULT(0));
                }
                let user = unsafe { GetDlgItem(Some(hwnd), USER) }
                    .map(window_text)
                    .unwrap_or_default();
                if let Some(done) = done.take() {
                    let gone = ASKS.with(|a| a.borrow_mut().remove(&label));
                    if let Some(a) = &gone {
                        a.pane.hide();
                    }
                    drop_later(gone);
                    done(match id {
                        YES => Answer::Yes(user.trim().to_string()),
                        NEVER => Answer::Never,
                        _ => Answer::NotNow,
                    });
                }
                Some(LRESULT(0))
            }
            _ => None,
        },
    )?;
    pane.shape(pane::rounded(w, h, px(12.0)));

    let hwnd = pane.hwnd();
    let font_of = text_font.handle();
    let control = |class: PCWSTR, text: &str, style: u32, id: i32, at: RECT| unsafe {
        let c = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            Wide::new(text).p(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(style),
            at.left,
            at.top,
            at.right - at.left,
            at.bottom - at.top,
            Some(hwnd),
            Some(HMENU(id as isize as *mut _)),
            None,
            None,
        )
        .ok()?;
        let font = Some(WPARAM(font_of.0 as usize));
        SendMessageW(c, WM_SETFONT, font, Some(LPARAM(1)));
        Some(c)
    };
    let line = pane::measure(&text_font, "Ag", inner).1;
    let edit_top = user_top + (user_h - line) / 2;
    let user = control(
        w!("EDIT"),
        &q.user,
        ES_AUTOHSCROLL as u32,
        USER,
        RECT {
            left: pad + px(10.0),
            top: edit_top,
            right: pad + inner - px(10.0),
            bottom: edit_top + line,
        },
    )?;
    unsafe { SendMessageW(user, EM_SETLIMITTEXT, Some(WPARAM(256)), None) };

    // Yes on the right, "Not Now" next to it, "Never" at the other end.
    let wide = |t: &str| pane::measure(&text_font, t, inner).0 + px(26.0);
    let mut right = pad + inner;
    for (id, text) in [(YES, q.yes), (NO, "Not Now")] {
        let left = right - wide(text);
        let at = RECT {
            left,
            top: buttons_top,
            right,
            bottom: buttons_top + button_h,
        };
        control(w!("BUTTON"), text, BS_OWNERDRAW as u32, id, at)?;
        right = left - px(8.0);
    }
    if !q.never.is_empty() {
        let at = RECT {
            left: pad,
            top: buttons_top,
            right: (pad + wide(q.never)).min(right),
            bottom: buttons_top + button_h,
        };
        control(w!("BUTTON"), q.never, BS_OWNERDRAW as u32, NEVER, at)?;
    }
    // The font lives as long as the pane's closure, which has it too.
    Some(Ask {
        pane,
        guard,
        size: (w, h),
    })
}

fn field_back(look: &pane::Look) -> windows::Win32::Foundation::COLORREF {
    pane::mix(look.back, look.text, if look.dark { 0.06 } else { 0.03 })
}

fn window_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

fn draw_button(d: &DRAWITEMSTRUCT, font: &Font, radius: i32) {
    let look = pane::look();
    let main = d.CtlID == YES as u32;
    let pressed = d.itemState.0 & ODS_SELECTED.0 != 0;
    let mut back = if main { look.accent } else { look.hover };
    if pressed {
        back = pane::mix(back, look.text, 0.16);
    }
    let line = if d.itemState.0 & ODS_FOCUS.0 != 0 {
        look.text
    } else {
        back
    };
    pane::fill(d.hDC, d.rcItem, look.back);
    pane::round(d.hDC, d.rcItem, radius, back, line);
    unsafe { SetBkMode(d.hDC, TRANSPARENT) };
    let color = if main { look.on_accent } else { look.text };
    let how = DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_END_ELLIPSIS;
    pane::write(d.hDC, font, color, &window_text(d.hwndItem), d.rcItem, how);
}

fn place_ask(v: &Rc<View>, a: &Ask, new: bool) {
    if !unsafe { IsWindowVisible(v.container()) }.as_bool() {
        a.pane.hide();
        return;
    }
    let Some((top, page)) = pane::frame_in_parent(v.container()) else {
        return;
    };
    let s = scale_of(top);
    let was = a.pane.visible();
    let (w, h) = a.size;
    let left = (page.right - w - (12.0 * s) as i32).max(page.left + 4);
    let from_top = page.top + (10.0 * s) as i32;
    a.pane.show(
        RECT {
            left,
            top: from_top,
            right: left + w,
            bottom: from_top + h,
        },
        None,
    );
    if new || !was {
        a.guard.shown(a.pane.hwnd());
    }
}

/// Drop tab `label`'s unanswered question.
pub fn drop_ask(label: &str) {
    let gone = ASKS.with(|a| a.borrow_mut().remove(label));
    if gone.is_some() {
        drop_later(gone);
    }
}

// ---- messages ------------------------------------------------------------------------

/// Say `what` in the corner of the pop-up `webview` for a moment. The next
/// message takes its place.
pub fn say(webview: &Webview, what: &str) {
    let what = what.to_string();
    super::with(webview, move |v| {
        let Some((top, page)) = pane::frame_in_parent(v.container()) else {
            return;
        };
        let s = scale_of(top);
        let px = move |x: f64| (x * s).round() as i32;
        let font = Font::new(13.0 * s, FW_NORMAL, pane::TEXT);
        let w = px(ASK_W)
            .min(page.right - page.left - px(24.0))
            .max(px(120.0));
        let (pad_x, pad_y) = (px(14.0), px(10.0));
        let h = pane::measure(&font, &what, w - 2 * pad_x).1 + 2 * pad_y;
        let name = what.clone();
        let made = Pane::new(
            top,
            &name,
            WS_EX_TRANSPARENT,
            move |hwnd, message, _, _| match message {
                WM_NCHITTEST => Some(LRESULT(HTTRANSPARENT as isize)),
                WM_PAINT => pane::paint(hwnd, |dc, r| {
                    let look = pane::look();
                    pane::fill(dc, r, look.back);
                    pane::round(dc, r, px(10.0), look.back, look.line);
                    let at = RECT {
                        left: pad_x,
                        top: pad_y,
                        right: r.right - pad_x,
                        bottom: r.bottom - pad_y,
                    };
                    pane::write(dc, &font, look.text, &what, at, DT_WORDBREAK);
                }),
                _ => None,
            },
        );
        let Some(made) = made else { return };
        made.shape(pane::rounded(w, h, px(10.0)));
        let left = (page.right - w - px(12.0)).max(page.left + 4);
        let from_top = page.top + px(10.0);
        made.show(
            RECT {
                left,
                top: from_top,
                right: left + w,
                bottom: from_top + h,
            },
            None,
        );
        let turn = SAID.with(|s| s.borrow().as_ref().map_or(0, |(t, _)| *t)) + 1;
        let before = SAID.with(|s| s.borrow_mut().replace((turn, made)));
        drop(before);
        super::after(SAY, move || {
            let ours = SAID.with(|s| s.borrow().as_ref().is_some_and(|(t, _)| *t == turn));
            if ours {
                let gone = SAID.with(|s| s.borrow_mut().take());
                drop(gone);
            }
        });
    });
}

// ---- following the page ----------------------------------------------------------------

/// After a layout pass: questions follow their page's place and visibility;
/// the list goes with any change.
pub fn sync() {
    if !super::is_main() {
        super::post(sync);
        return;
    }
    let gone = LIST.with(|l| l.borrow().as_ref().is_some_and(|l| !page_shows(&l.label)));
    if gone {
        hide_list();
    }
    ASKS.with(|a| {
        for (label, ask) in a.borrow().iter() {
            if let Some(v) = super::view(label) {
                place_ask(&v, ask, false);
            }
        }
    });
}

/// The tab (or pop-up) `label` is going.
pub fn forget(label: &str) {
    if LIST.with(|l| l.borrow().as_ref().is_some_and(|l| l.label == label)) {
        hide_list();
    }
    drop_ask(label);
}

/// The same choice as a real menu at the field, for the keyboard (Edit ▸
/// Fill Password). Returns once it is closed; call it with no lock held.
pub fn pop_menu(webview: &Webview, field: [f64; 4], rows: Vec<Row>, pick: Pick) {
    let Some(v) = super::of(webview) else { return };
    let Some((top, page)) = pane::frame_in_parent(v.container()) else {
        return;
    };
    let s = scale_of(top);
    let mut at = POINT {
        x: page.left + (field[0] * s) as i32,
        y: page.top + ((field[1] + field[3] + 4.0) * s) as i32,
    };
    let chosen = unsafe {
        let _ = ClientToScreen(top, &mut at);
        let Ok(menu) = CreatePopupMenu() else { return };
        for (i, row) in rows.iter().enumerate() {
            // (`&` underlines the next letter of a menu.)
            let title = shorten(&row.title, KEEP).replace('&', "&&");
            let _ = AppendMenuW(menu, MF_STRING, i + 1, Wide::new(&title).p());
        }
        let how = TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | TPM_TOPALIGN;
        let chosen = TrackPopupMenu(menu, how, at.x, at.y, None, top, None);
        let _ = DestroyMenu(menu);
        chosen.0
    };
    if chosen > 0 {
        pick(chosen as usize - 1);
    }
}
