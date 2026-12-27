//! The context menu of a page: Chromium's own, with what Foxlite can do with
//! a link or a selection put in.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{ContextMenuRequestedEventHandler, CustomItemSelectedEventHandler};
use windows::core::Interface;

use super::{flag, later, native, text, value, view, Kind, View, Wide};

type Available = Box<dyn Fn(&str) -> bool>;
type Run = Box<dyn Fn(&str)>;

thread_local! {
    static TRANSLATE: RefCell<Option<Rc<(Available, Run)>>> = const { RefCell::new(None) };
    /// The items of the last menu, for the self-test.
    static TITLES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static ONLY_NOTE: Cell<bool> = const { Cell::new(false) };
}

pub fn set_translate_hook(available: Available, run: Run) {
    TRANSLATE.with(|t| *t.borrow_mut() = Some(Rc::new((available, run))));
}

/// Self-tests: from now on menus are only taken note of, not shown.
#[cfg(debug_assertions)]
pub fn only_note() {
    ONLY_NOTE.with(|o| o.set(true));
    TITLES.with(|t| t.borrow_mut().clear());
}

#[cfg(debug_assertions)]
pub fn titles() -> Vec<String> {
    // (Without the marks of the letters that pick them.)
    TITLES.with(|t| t.borrow().iter().map(|t| t.replace('&', "")).collect())
}

/// Items of Edge's that lead to things Foxlite hasn't, or that ours replace.
const OUT: &[&str] = &[
    "openLinkInNewWindow",
    "webCapture",
    "webSelect",
    "createQrCode",
    "share",
    "copyLinkToHighlight",
    "addToCollections",
    "sendTabToSelf",
    "readAloud",
    "translate",
];

pub fn attach(v: &Rc<View>) {
    let Some(core) = v.as_::<ICoreWebView2_11>() else {
        return;
    };
    let label = v.label.clone();
    let handler = ContextMenuRequestedEventHandler::create(Box::new(move |_, args| {
        if let (Some(v), Some(args)) = (view(&label), args) {
            if let Err(e) = fill(&v, &args) {
                crate::dbg_log!("context menu of {label}: {e}");
            }
        }
        Ok(())
    }));
    let mut token = 0;
    let _ = unsafe { core.add_ContextMenuRequested(&handler, &mut token) };
}

/// How wide `menu` will be over `window` (logical px): its widest title and
/// widest shortcut in the menu font, and the room Windows leaves round them.
pub fn width(window: &tauri::Window, menu: &tauri::menu::Menu<tauri::Wry>) -> f64 {
    use tauri::menu::ContextMenu;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{
        CreateFontIndirectW, DeleteObject, GetDC, GetTextExtentPoint32W, ReleaseDC, SelectObject,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetMenuItemCount, GetMenuItemInfoW, HMENU, MENUITEMINFOW, MIIM_STRING, NONCLIENTMETRICSW,
        SPI_GETNONCLIENTMETRICS,
    };

    let (Ok(hwnd), Ok(menu)) = (window.hwnd(), menu.hpopupmenu()) else {
        return 260.0;
    };
    let menu = HMENU(menu as _);
    unsafe {
        let dpi = GetDpiForWindow(hwnd).max(96);
        let mut metrics = NONCLIENTMETRICSW {
            cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        let _ = SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            metrics.cbSize,
            Some(std::ptr::from_mut(&mut metrics).cast()),
            0,
            dpi,
        );
        let dc = GetDC(Some(hwnd));
        let font = CreateFontIndirectW(&metrics.lfMenuFont);
        let before = SelectObject(dc, font.into());
        let measure = |s: &str| {
            let s: Vec<u16> = s.replace('&', "").encode_utf16().collect();
            let mut size = SIZE::default();
            let _ = GetTextExtentPoint32W(dc, &s, &mut size);
            size.cx
        };
        let (mut title, mut keys) = (0, 0);
        for i in 0..GetMenuItemCount(Some(menu)).max(0) {
            let mut text = [0u16; 256];
            let mut item = MENUITEMINFOW {
                cbSize: size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_STRING,
                dwTypeData: PWSTR(text.as_mut_ptr()),
                cch: text.len() as u32,
                ..Default::default()
            };
            if GetMenuItemInfoW(menu, i as u32, true, &mut item).is_err() {
                continue;
            }
            let text = String::from_utf16_lossy(&text[..(item.cch as usize).min(text.len())]);
            let (a, b) = text.split_once('\t').unwrap_or((&text, ""));
            title = title.max(measure(a));
            keys = keys.max(measure(b));
        }
        SelectObject(dc, before);
        let _ = DeleteObject(font.into());
        ReleaseDC(Some(hwnd), dc);
        let scale = f64::from(dpi) / 96.0;
        f64::from(title + keys) / scale + ROUND_THE_TEXT
    }
}

/// Left of the titles (ticks), between them and the shortcuts, and right of
/// those (the arrows of submenus).
const ROUND_THE_TEXT: f64 = 84.0;

/// `text` as a menu shows it: short, `&` being just that.
fn shown(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut short: String = text.chars().take(30).collect();
    if short.len() < text.len() {
        short.push('…');
    }
    short.replace('&', "&&")
}

fn fill(
    v: &Rc<View>,
    args: &ICoreWebView2ContextMenuRequestedEventArgs,
) -> windows::core::Result<()> {
    unsafe {
        let items = args.MenuItems()?;
        let target = args.ContextMenuTarget()?;
        let mut i = 0;
        while i < value(|p| items.Count(p)) {
            let item = items.GetValueAtIndex(i)?;
            if OUT.contains(&text(|p| item.Name(p)).as_str()) {
                items.RemoveValueAtIndex(i)?;
            } else {
                i += 1;
            }
        }
        let mut menu = Menu {
            env: v.env.cast()?,
            items: items.clone(),
        };
        let agent = v.label.starts_with(crate::state::AGENT_LABEL_PREFIX);
        let ours = crate::own_pages::shown(&v.label).is_some();
        super::tools::menu_opens(v);
        let (Some(hk), false, false) = (native::hooks(), agent, ours) else {
            return Ok(());
        };
        let link = text(|p| target.LinkUri(p));
        let web = link.starts_with("https:") || link.starts_with("http:");
        if flag(|p| target.HasLinkUri(p)) && web {
            let mut at = 0;
            type Pick = Box<dyn Fn(&str, String)>;
            let mut add = |menu: &mut Menu, title: &str, f: Pick| {
                let (label, link) = (v.label.clone(), link.clone());
                let r = menu.insert(at, title, move || f(&label, link.clone()));
                at += 1;
                r
            };
            let h = hk.clone();
            add(
                &mut menu,
                "Open Link in New Tab",
                Box::new(move |l, u| (h.open_link)(l, u, false)),
            )?;
            let h = hk.clone();
            add(
                &mut menu,
                "Open Link in New Window",
                Box::new(move |l, u| (h.open_link_elsewhere)(l, u, false)),
            )?;
            let h = hk.clone();
            add(
                &mut menu,
                "Open Link in Private Tab",
                Box::new(move |l, u| (h.open_link_elsewhere)(l, u, true)),
            )?;
            if v.kind == Kind::Tab {
                let h = hk.clone();
                add(
                    &mut menu,
                    "Open Link in Split View",
                    Box::new(move |l, u| (h.open_link_split)(l, u)),
                )?;
            }
            menu.line(at)?;
        } else if flag(|p| target.HasSelection(p)) && !flag(|p| target.IsEditable(p)) {
            let words = text(|p| target.SelectionText(p));
            if !words.trim().is_empty() {
                let title = format!(
                    "Search with {} for “{}”",
                    (hk.search_engine)(),
                    shown(&words)
                );
                let (label, h) = (v.label.clone(), hk.clone());
                let at = menu.after("copy");
                menu.insert(at, &title, move || (h.search)(&label, words.clone()))?;
            }
        } else if value(|p| target.Kind(p)) == COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND_PAGE
            && v.kind == Kind::Tab
        {
            let translate = TRANSLATE.with(|t| t.borrow().clone());
            if let Some(t) = translate.filter(|t| (t.0)(&v.label)) {
                let label = v.label.clone();
                let at = menu.after("print");
                menu.insert(at, "Translate Page", move || (t.1)(&label))?;
            }
        }
        tidy(&items)?;
        if cfg!(debug_assertions) {
            let all = (0..value(|p| items.Count(p)))
                .filter_map(|i| items.GetValueAtIndex(i).ok())
                .map(|x| text(|p| x.Label(p)))
                .collect();
            TITLES.with(|t| *t.borrow_mut() = all);
            if ONLY_NOTE.with(Cell::get) {
                args.SetHandled(true)?;
            }
        }
        Ok(())
    }
}

struct Menu {
    env: ICoreWebView2Environment9,
    items: ICoreWebView2ContextMenuItemCollection,
}

impl Menu {
    unsafe fn insert(
        &mut self,
        at: u32,
        title: &str,
        run: impl Fn() + 'static,
    ) -> windows::core::Result<()> {
        let title = Wide::new(title);
        let item = self.env.CreateContextMenuItem(
            title.p(),
            None,
            COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND,
        )?;
        let run = Rc::new(run);
        let mut token = 0;
        item.add_CustomItemSelected(
            &CustomItemSelectedEventHandler::create(Box::new(move |_, _| {
                let run = run.clone();
                later(move || run());
                Ok(())
            })),
            &mut token,
        )?;
        self.items.InsertValueAtIndex(at, &item)
    }

    unsafe fn line(&mut self, at: u32) -> windows::core::Result<()> {
        let none = Wide::new("");
        let item = self.env.CreateContextMenuItem(
            none.p(),
            None,
            COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR,
        )?;
        self.items.InsertValueAtIndex(at, &item)
    }

    /// The place under the item `name`; the end if there is none.
    unsafe fn after(&self, name: &str) -> u32 {
        let count = value(|p| self.items.Count(p));
        (0..count)
            .find(|i| {
                let item = self.items.GetValueAtIndex(*i);
                item.is_ok_and(|x| text(|p| x.Name(p)) == name)
            })
            .map_or(count, |i| i + 1)
    }
}

/// No line at either end, or right under another.
unsafe fn tidy(items: &ICoreWebView2ContextMenuItemCollection) -> windows::core::Result<()> {
    let is_line = |i: u32| {
        items
            .GetValueAtIndex(i)
            .is_ok_and(|x| value(|p| x.Kind(p)) == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR)
    };
    let mut i = 0;
    while i < value(|p| items.Count(p)) {
        let last = i + 1 == value(|p| items.Count(p));
        if is_line(i) && (i == 0 || last || is_line(i + 1)) {
            items.RemoveValueAtIndex(i)?;
            i = i.saturating_sub(1);
        } else {
            i += 1;
        }
    }
    Ok(())
}
