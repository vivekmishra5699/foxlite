//! Links that don't open where they are: with Ctrl or the middle button (a
//! new tab), to another app, in a window a page asks for.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use tauri::AppHandle;
use url::Url;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{LaunchingExternalUriSchemeEventHandler, NewWindowRequestedEventHandler};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::{dialogs, flag, later, native, text, top_window, view, View, Wide};
use crate::external_links::Link;

type OnLink = Rc<dyn Fn(Link)>;

thread_local! {
    static ON_LINK: RefCell<Option<OnLink>> = const { RefCell::new(None) };
    /// The last window a page asked for: was it on the owner's click?
    static ASKED: RefCell<Option<(String, bool, Instant)>> = const { RefCell::new(None) };
}

pub fn attach(v: &Rc<View>) {
    let mut token = 0;
    // wry's own handler makes the window once this event is over; it isn't
    // told who asked.
    let label = v.label.clone();
    let handler = NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
        if let Some(args) = args {
            let user = flag(|p| unsafe { args.IsUserInitiated(p) });
            ASKED.with(|a| *a.borrow_mut() = Some((label.clone(), user, Instant::now())));
        }
        Ok(())
    }));
    let _ = unsafe { v.core.add_NewWindowRequested(&handler, &mut token) };

    let Some(core) = v.as_::<ICoreWebView2_18>() else {
        return;
    };
    let label = v.label.clone();
    let handler = LaunchingExternalUriSchemeEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else {
            return Ok(());
        };
        // Never by itself: Foxlite asks in its own words, and remembers.
        unsafe { args.SetCancel(true)? };
        let url = text(|p| unsafe { args.Uri(p) });
        let origin = Url::parse(&text(|p| unsafe { args.InitiatingOrigin(p) })).ok();
        let user = flag(|p| unsafe { args.IsUserInitiated(p) });
        let Some(v) = view(&label) else {
            return Ok(());
        };
        if v.is_agents() || crate::external_links::app_scheme(&url).is_none() {
            return Ok(());
        }
        let link = Link {
            label: label.clone(),
            url,
            host: origin
                .as_ref()
                .and_then(|o| o.host_str().map(str::to_string))
                .unwrap_or_default(),
            secure: origin.is_some_and(|o| o.scheme() == "https"),
            user: user || super::nav::owner_started(&label),
            clicked: user,
            private: v.private,
        };
        later(move || {
            if let Some(f) = ON_LINK.with(|f| f.borrow().clone()) {
                f(link);
            }
        });
        Ok(())
    }));
    let _ = unsafe { core.add_LaunchingExternalUriScheme(&handler, &mut token) };
}

/// Was the window that a page has just asked for on the owner's click?
pub fn opened_by_owner() -> bool {
    ASKED
        .with(|a| a.borrow().clone())
        .is_some_and(|(_, user, at)| user && at.elapsed() < Duration::from_secs(3))
}

/// Is it (at `url`) one that `label` may not have: nobody clicked for it, or
/// it is an ad's (those wait for a click on anything)?
pub fn unwanted(label: &str, url: &str) -> bool {
    let Some(v) = view(label) else {
        return false;
    };
    let last = ASKED.with(|a| a.borrow().clone());
    let by_itself = last.is_some_and(|(l, user, _)| l == label && !user);
    (by_itself && v.block_popups.get()) || super::adblock::refuses_window(&v, url)
}

/// A link was clicked with Ctrl or the middle button (`world.js`).
pub fn clicked(v: &View, url: &str, foreground: bool) {
    // (Whatever else a page writes into a link.)
    let web = Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"));
    if let (true, Some(h)) = (web, native::hooks()) {
        (h.open_link)(&v.label, url.to_string(), foreground);
    }
}

// ---- other apps (`external_links.rs`) ---------------------------------------------

pub fn on_link(f: Box<dyn Fn(Link)>) {
    ON_LINK.with(|o| *o.borrow_mut() = Some(Rc::from(f)));
}

fn key(label: &str) -> String {
    format!("link:{label}")
}

pub fn asking(label: &str) -> bool {
    dialogs::up_for(&key(label))
}

pub fn put_away(label: &str) {
    dialogs::put_away(&key(label));
}

/// Ask about a link to another app; `done(yes, always)`.
pub fn ask(
    app: &AppHandle,
    label: &str,
    (title, detail): (String, String),
    always: Option<String>,
    done: impl FnOnce(bool, bool) + 'static,
) {
    // A page in the background may not ask.
    if view(label).is_some_and(|v| !v.on_screen()) {
        return;
    }
    let owner = view(label).map(|v| top_window(&v)).or_else(|| {
        use tauri::Manager;
        let w = app.get_window(&crate::tabs::focused_win(app))?;
        w.hwnd().ok()
    });
    dialogs::ask(
        owner.unwrap_or_default(),
        dialogs::Question {
            label: key(label),
            title,
            text: detail,
            yes: "Open".into(),
            no: "Cancel".into(),
            tick: always.map(|a| (a, false)),
        },
        move |said| {
            if !said.put_away {
                done(said.yes, said.ticked);
            }
        },
    );
}

/// Show a file in its folder, selected.
pub fn reveal(path: std::path::PathBuf) {
    use windows::Win32::UI::Shell::{ILFree, SHOpenFolderAndSelectItems, SHParseDisplayName};
    super::in_background(
        move || {
            let _com = dialogs::Com::new();
            let mut item = std::ptr::null_mut();
            unsafe {
                SHParseDisplayName(Wide::path(&path).p(), None, &mut item, 0, None)?;
                let shown = SHOpenFolderAndSelectItems(item, None, 0);
                ILFree(Some(item));
                shown
            }
        },
        |r: windows::core::Result<()>| crate::dbg_log!("showed a file in its folder: {r:?}"),
    );
}

/// Have Windows open `url` (or a file) with the app it has for it.
pub fn open(url: &str) {
    let url = url.to_string();
    super::in_background(
        move || {
            let _com = dialogs::Com::new();
            let (verb, url) = (Wide::new("open"), Wide::new(&url));
            let r = unsafe { ShellExecuteW(None, verb.p(), url.p(), None, None, SW_SHOWNORMAL) };
            r.0 as isize
        },
        |r| crate::dbg_log!("opened a link with another app: {r}"),
    );
}
