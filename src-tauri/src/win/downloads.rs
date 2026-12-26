//! Downloads: WebView2 does them, Foxlite's manager (`downloads.rs`) says
//! where they go and shows them.
//!
//! There is no call for "download this address". Where Foxlite wants that
//! (a retry, an update) the tab is sent there, and whatever the server says
//! is marked as an attachment on its way in: then it is a download, and the
//! tab stays on its page.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager, Webview};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{DownloadStartingEventHandler, StateChangedEventHandler};
use windows::Win32::Foundation::HWND;

use super::{
    after, cdp, dialogs, flag, in_background, later, native, nav, text, top_window, value, view,
    View, Wide,
};
use crate::native::{DownloadDest, DownloadHooks, StoreKind};

struct Running {
    op: ICoreWebView2DownloadOperation,
    /// The tab or pop-up it started in,
    label: String,
    /// and which was opened for it only.
    empty: bool,
    private: bool,
    /// Stopped where it can go on.
    stopped: bool,
    /// Windows holds it back; the owner decides (`look`).
    held: bool,
}

/// A download Foxlite asked for: the next one of this tab.
struct Wanted {
    label: String,
    /// It is this one again.
    id: Option<u64>,
    since: Instant,
}

/// How long a server may take to start sending.
const WAIT: Duration = Duration::from_secs(60);

thread_local! {
    static HOOKS: RefCell<Option<Rc<DownloadHooks>>> = const { RefCell::new(None) };
    static NEXT: Cell<u64> = const { Cell::new(1) };
    static RUNNING: RefCell<HashMap<u64, Running>> = RefCell::new(HashMap::new());
    static WANTED: RefCell<Vec<Wanted>> = const { RefCell::new(Vec::new()) };
    /// A question about one that is held back is on screen.
    static ASKING: Cell<bool> = const { Cell::new(false) };
    /// Closed tabs and pop-ups that are still here for their downloads.
    static PARKED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Foxlite quits.
pub(super) fn leave() {
    drop(RUNNING.take());
    drop(WANTED.take());
    drop(PARKED.take());
}

// ---- closed tabs with downloads ---------------------------------------------------
// A download ends with the web view it started in. So that one stays, out of
// sight and empty, until its downloads have ended.

/// `webview` is about to close: true if it has to stay for a download.
pub fn park(webview: &Webview) -> bool {
    let label = webview.label();
    if !downloading(label) {
        return false;
    }
    let _ = webview.hide();
    if let Some(v) = view(label) {
        native::set_muted(webview, true);
        let _ = unsafe { v.core.Navigate(Wide::new("about:blank").p()) };
    }
    crate::dbg_log!("{label} closed; it stays for its download");
    PARKED.with(|p| p.borrow_mut().push(label.to_string()));
    true
}

/// The window `from` goes: what is parked there moves to `to`.
pub fn move_parked(app: &AppHandle, from: &str, to: &str) {
    let Some(to) = app.get_window(to) else {
        return;
    };
    for label in PARKED.with(|p| p.borrow().clone()) {
        let view = app.get_webview(&label);
        if let Some(v) = view.filter(|v| v.window().label() == from) {
            let moved = v.reparent(&to);
            let _ = v.hide();
            crate::dbg_log!("{label} moved to {}: {moved:?}", to.label());
        }
    }
}

/// Close what was only here for downloads that have ended.
fn release() {
    let over: Vec<String> = PARKED.with(|p| {
        let (stay, over) = p.take().into_iter().partition(|l| downloading(l));
        *p.borrow_mut() = stay;
        over
    });
    if over.is_empty() {
        return;
    }
    // (Not from within one of its own calls.)
    later(move || {
        let Some(app) = super::app() else {
            return;
        };
        for label in over {
            crate::dbg_log!("{label} goes, its download is over");
            if let Some(popup) = app.get_webview_window(&label) {
                let _ = popup.close();
            } else if let Some(v) = app.get_webview(&label) {
                let _ = v.close();
            }
        }
    });
}

pub fn set_hooks(hooks: DownloadHooks) {
    HOOKS.with(|h| *h.borrow_mut() = Some(Rc::new(hooks)));
}

pub fn set_start_id(next: u64) {
    NEXT.with(|n| n.set(next));
}

fn hooks() -> Option<Rc<DownloadHooks>> {
    HOOKS.with(|h| h.borrow().clone())
}

pub fn attach(v: &Rc<View>) {
    let Some(core) = v.as_::<ICoreWebView2_4>() else {
        return;
    };
    let label = v.label.clone();
    let handler = DownloadStartingEventHandler::create(Box::new(move |_, args| {
        if let (Some(v), Some(args)) = (view(&label), args) {
            starting(&v, &args)?;
        }
        Ok(())
    }));
    let mut token = 0;
    let _ = unsafe { core.add_DownloadStarting(&handler, &mut token) };
}

fn starting(
    v: &Rc<View>,
    args: &ICoreWebView2DownloadStartingEventArgs,
) -> windows::core::Result<()> {
    unsafe {
        args.SetHandled(true)?; // (no window of WebView2's about it)
        if v.is_agents() {
            let op = args.DownloadOperation()?;
            crate::agent::on_download_refused(&v.label, &text(|p| op.Uri(p)));
            v.nav.refuse(false);
            return args.SetCancel(true);
        }
        let Some(hk) = hooks() else {
            return args.SetCancel(true);
        };
        let op = args.DownloadOperation()?;
        let url = text(|p| op.Uri(p));
        let suggested = PathBuf::from(text(|p| args.ResultFilePath(p)))
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let wanted = WANTED.with(|w| {
            let mut w = w.borrow_mut();
            w.retain(|w| w.since.elapsed() < WAIT);
            let i = w.iter().position(|w| w.label == v.label);
            i.map(|i| w.remove(i))
        });
        let again = wanted.as_ref().and_then(|w| w.id);
        let id = again.unwrap_or_else(|| {
            NEXT.with(|n| {
                n.set(n.get() + 1);
                n.get() - 1
            })
        });
        crate::dbg_log!("download {id} in {}: {suggested}", v.label);
        let run = Running {
            op: op.clone(),
            label: v.label.clone(),
            empty: wanted.is_none() && v.nav.is_blank(),
            private: v.private,
            stopped: false,
            held: false,
        };
        match (hk.destination)(id, &url, &suggested) {
            DownloadDest::Save(path) => {
                begin(&hk, id, run, args, &url, path, again.is_some(), store(v))?;
            }
            DownloadDest::Ask(path) => {
                let deferral = args.GetDeferral()?;
                let (args, store) = (args.clone(), store(v));
                let owner = top_window(v).0 as isize;
                in_background(
                    move || dialogs::save_file(Some(HWND(owner as *mut _)), &path),
                    move |chosen| {
                        let _ = match chosen {
                            Some(path) => {
                                begin(&hk, id, run, &args, &url, path, again.is_some(), store)
                            }
                            None => {
                                let label = run.empty.then(|| run.label.clone());
                                if let Some(label) = label {
                                    empty(&label);
                                }
                                if again.is_some() {
                                    (hk.failed)(id, false);
                                }
                                args.SetCancel(true)
                            }
                        };
                        let _ = deferral.Complete();
                    },
                );
            }
        }
        Ok(())
    }
}

fn store(v: &View) -> StoreKind {
    StoreKind {
        private: v.private,
        id: v.store,
    }
}

/// It goes to `path`.
#[allow(clippy::too_many_arguments)]
unsafe fn begin(
    hk: &Rc<DownloadHooks>,
    id: u64,
    run: Running,
    args: &ICoreWebView2DownloadStartingEventArgs,
    url: &str,
    path: PathBuf,
    again: bool,
    store: StoreKind,
) -> windows::core::Result<()> {
    let to = (hk.place)(id, path.clone());
    args.SetResultFilePath(Wide::path(&to).p())?;
    let mut token = 0;
    run.op.add_StateChanged(
        &StateChangedEventHandler::create(Box::new(move |op, _| {
            if let Some(op) = op {
                changed(id, &op);
            }
            Ok(())
        })),
        &mut token,
    )?;
    let settled = (run.empty && !run.private).then(|| run.label.clone());
    RUNNING.with(|r| r.borrow_mut().insert(id, run));
    look(id, path.clone(), 0);
    (hk.started)(
        id,
        url.to_string(),
        path.to_string_lossy().into_owned(),
        store,
    );
    if again {
        (hk.resumed)(id);
    }
    if let Some(label) = settled {
        empty(&label);
    }
    Ok(())
}

// ---- files Windows doesn't trust ------------------------------------------------
// SmartScreen holds back a program that it thinks harmful, or that few people
// have: all of it is there, and WebView2 waits for "Keep" in a window of its
// own, which Foxlite doesn't show. Nothing tells of it, and nothing but that
// window can answer. So Foxlite notices, asks, and keeps a copy — which stays
// marked as from the Internet: Windows checks it once more when it is opened.

const LOOK: Duration = Duration::from_secs(1);
/// All there, but not done for this many looks: it is held back. (Asking
/// SmartScreen takes a moment.)
const HELD_AFTER: u32 = 4;

/// Is download `id`, all there `times` looks ago, still not done?
fn look(id: u64, path: PathBuf, times: u32) {
    after(LOOK, move || {
        let run = RUNNING.with(|r| {
            let r = r.borrow();
            let x = r.get(&id).filter(|x| !x.held)?;
            Some((x.op.clone(), x.stopped, x.label.clone()))
        });
        let Some((op, stopped, label)) = run else {
            return;
        };
        let got = value(|p| unsafe { op.BytesReceived(p) });
        let all = value(|p| unsafe { op.TotalBytesToReceive(p) });
        let running = value(|p| unsafe { op.State(p) }) == COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS;
        if stopped || !running || all <= 0 || got < all {
            look(id, path, 0);
        } else if times < HELD_AFTER || ASKING.with(Cell::get) {
            look(id, path, times + 1);
        } else {
            ask_about(id, path, &label);
        }
    });
}

/// (The label of the question about a file that is held back.)
pub const HELD: &str = "held-download";

fn ask_about(id: u64, path: PathBuf, label: &str) {
    ASKING.with(|a| a.set(true));
    RUNNING.with(|r| {
        if let Some(x) = r.borrow_mut().get_mut(&id) {
            x.held = true;
        }
    });
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    crate::dbg_log!("download {id}: Windows holds {name} back");
    let question = dialogs::Question {
        label: HELD.into(),
        title: format!("Keep “{name}”?"),
        text: "Windows doesn’t know this file, or thinks it could harm this PC. \
               Keep it only if you trust where it came from."
            .into(),
        yes: "Keep".into(),
        no: "Delete".into(),
        tick: None,
    };
    let owner = view(label).map_or_else(dialogs::front, |v| top_window(&v));
    dialogs::ask(owner, question, move |said| {
        ASKING.with(|a| a.set(false));
        // (Windows may have made up its mind by now.)
        if !RUNNING.with(|r| r.borrow().contains_key(&id)) {
            return;
        }
        if said.yes {
            keep(id, path);
        } else {
            cancel(id);
        }
    });
}

/// Take the file out of WebView2's hands: it deletes what isn't kept there.
fn keep(id: u64, path: PathBuf) {
    let mut copy = path.clone().into_os_string();
    copy.push(".keep");
    let (from, copy) = (path.clone(), PathBuf::from(copy));
    in_background(
        move || std::fs::copy(&from, &copy).map(|_| copy),
        move |copied| {
            let Some(run) = RUNNING.with(|r| r.borrow_mut().remove(&id)) else {
                return;
            };
            let _ = unsafe { run.op.Cancel() };
            in_background(
                move || {
                    let copy = copied?;
                    // The original goes in its own time.
                    let gone = Instant::now() + Duration::from_secs(3);
                    while path.exists() && Instant::now() < gone {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    std::fs::rename(&copy, &path).inspect_err(|_| {
                        let _ = std::fs::remove_file(&copy);
                    })
                },
                move |kept: std::io::Result<()>| {
                    crate::dbg_log!("download {id}: kept {kept:?}");
                    release();
                    if let Some(hk) = hooks() {
                        match kept {
                            Ok(()) => (hk.finished)(id),
                            Err(_) => (hk.failed)(id, false),
                        }
                    }
                },
            );
        },
    );
}

/// The tab or pop-up `label` has nothing to show.
fn empty(label: &str) {
    let label = label.to_string();
    later(move || {
        if let (Some(h), true) = (
            native::hooks(),
            view(&label).is_some_and(|v| v.nav.is_blank()),
        ) {
            (h.empty_page)(&label);
        }
    });
}

fn changed(id: u64, op: &ICoreWebView2DownloadOperation) {
    let state = value(|p| unsafe { op.State(p) });
    if state == COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS {
        return;
    }
    let done = state == COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED;
    let why = value(|p| unsafe { op.InterruptReason(p) });
    let can_resume = !done
        && why != COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED
        && flag(|p| unsafe { op.CanResume(p) });
    crate::dbg_log!(
        "download {id}: done {done}, reason {}, resumable {can_resume}",
        why.0
    );
    if !RUNNING.with(|r| r.borrow().contains_key(&id)) {
        return; // kept (`keep`), or forgotten
    }
    if RUNNING.with(|r| r.borrow().get(&id).is_some_and(|x| x.held)) {
        dialogs::put_away(HELD); // Windows has made up its mind
    }
    let closes = RUNNING.with(|r| {
        let mut r = r.borrow_mut();
        let label = r
            .get(&id)
            .filter(|x| x.empty && x.private)
            .map(|x| x.label.clone());
        if can_resume {
            if let Some(x) = r.get_mut(&id) {
                x.stopped = true;
            }
        } else {
            r.remove(&id);
        }
        label
    });
    later(move || {
        if let Some(hk) = hooks() {
            if done {
                (hk.finished)(id);
            } else {
                (hk.failed)(id, can_resume);
            }
        }
    });
    release();
    if let Some(label) = closes {
        empty(&label);
    }
}

/// Is a download that started in `label` still running, or could it go on?
pub fn downloading(label: &str) -> bool {
    RUNNING.with(|r| r.borrow().values().any(|x| x.label == label))
}

/// (id, bytes there, bytes in all or -1)
pub fn progress() -> Vec<(u64, i64, i64)> {
    let ops: Vec<(u64, ICoreWebView2DownloadOperation)> = RUNNING.with(|r| {
        let r = r.borrow();
        let running = r.iter().filter(|(_, x)| !x.stopped);
        running.map(|(id, x)| (*id, x.op.clone())).collect()
    });
    ops.into_iter()
        .map(|(id, op)| {
            let got = value(|p| unsafe { op.BytesReceived(p) });
            let mut all = -1;
            let _ = unsafe { op.TotalBytesToReceive(&mut all) };
            (id, got, if all > 0 { all } else { -1 })
        })
        .collect()
}

pub fn cancel(id: u64) {
    let op = RUNNING.with(|r| r.borrow().get(&id).map(|x| (x.op.clone(), x.stopped)));
    if let Some((op, stopped)) = op {
        let _ = unsafe { op.Cancel() };
        if stopped {
            // (It has nothing more to say about itself.)
            forget(id);
            if let Some(hk) = hooks() {
                (hk.failed)(id, false);
            }
        }
    }
}

pub fn forget(id: u64) {
    RUNNING.with(|r| r.borrow_mut().remove(&id));
    release();
}

/// Download `id` again: on from where it stopped, or from the start in a tab
/// with the same logins.
pub fn retry(id: u64, url: &str, store: StoreKind) -> bool {
    let stopped = RUNNING.with(|r| {
        let mut r = r.borrow_mut();
        let x = r.get_mut(&id).filter(|x| x.stopped)?;
        x.stopped = false;
        Some(x.op.clone())
    });
    if let Some(op) = stopped {
        if unsafe { op.Resume() }.is_ok() {
            if let Some(hk) = hooks() {
                (hk.resumed)(id);
            }
            return true;
        }
        forget(id);
    }
    let views: Vec<Rc<View>> = super::views()
        .into_iter()
        .filter(|v| v.kind == super::Kind::Tab)
        .collect();
    let kinds: Vec<StoreKind> = views.iter().map(|v| self::store(v)).collect();
    let Some(i) = store.retry_in(&kinds) else {
        crate::dbg_log!("download {id}: no tab to retry it in ({store:?})");
        return false;
    };
    want(&views[i], url, Some(id));
    true
}

/// Download `url` in tab `label`.
pub fn start_in(label: &str, url: &str) {
    if let Some(v) = view(label) {
        want(&v, url, None);
    }
}

fn want(v: &Rc<View>, url: &str, id: Option<u64>) {
    WANTED.with(|w| {
        let mut w = w.borrow_mut();
        w.retain(|w| w.label != v.label && w.since.elapsed() < WAIT);
        w.push(Wanted {
            label: v.label.clone(),
            id,
            since: Instant::now(),
        });
    });
    let label = v.label.clone();
    cdp::on(v, "Fetch.requestPaused", move |e| {
        if let Some(v) = view(&label) {
            answered(&v, e);
        }
    });
    let label = v.label.clone();
    let url = url.to_string();
    cdp::call(
        v,
        "Fetch.enable",
        json!({ "patterns": [{
            "urlPattern": "*", "resourceType": "Document", "requestStage": "Response",
        }] }),
        move |_| {
            let label = label.clone();
            later(move || {
                if let Some(v) = view(&label) {
                    nav::owner_follows(&v.label, &url);
                    nav::load(&v, &url, 0.0);
                }
            });
        },
    );
    let label = v.label.clone();
    after(WAIT, move || give_up(&label));
}

/// Nothing came of it.
fn give_up(label: &str) {
    let late = WANTED.with(|w| {
        let mut w = w.borrow_mut();
        let i = w
            .iter()
            .position(|w| w.label == label && w.since.elapsed() >= WAIT);
        i.map(|i| w.remove(i))
    });
    if let Some(w) = late {
        failed(&w);
        if let Some(v) = view(label) {
            cdp::tell(&v, "Fetch.disable", json!({}));
        }
    }
}

fn failed(w: &Wanted) {
    if let (Some(id), Some(hk)) = (w.id, hooks()) {
        (hk.failed)(id, false);
    }
}

/// The server's answer to the address `v` was sent to.
fn answered(v: &Rc<View>, e: &Value) {
    let request = &e["requestId"];
    let status = e["responseStatusCode"].as_i64().unwrap_or_default();
    if (300..400).contains(&status) {
        cdp::tell(v, "Fetch.continueResponse", json!({ "requestId": request }));
        return;
    }
    let ours = WANTED.with(|w| w.borrow().iter().any(|w| w.label == v.label));
    if !ours {
        // (The page went somewhere itself meanwhile.)
        cdp::tell(v, "Fetch.continueRequest", json!({ "requestId": request }));
    } else if (200..300).contains(&status) {
        let mut headers: Vec<Value> = e["responseHeaders"].as_array().cloned().unwrap_or_default();
        let is = |h: &Value| {
            h["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case("content-disposition"))
        };
        let attached = headers.iter().any(|h| {
            is(h)
                && h["value"]
                    .as_str()
                    .is_some_and(crate::native_page::is_attachment)
        });
        if !attached {
            headers.retain(|h| !is(h));
            headers.push(json!({ "name": "Content-Disposition", "value": "attachment" }));
        }
        cdp::tell(
            v,
            "Fetch.continueResponse",
            json!({ "requestId": request, "responseCode": status, "responseHeaders": headers }),
        );
    } else {
        let w = WANTED.with(|w| {
            let mut w = w.borrow_mut();
            let i = w.iter().position(|w| w.label == v.label);
            i.map(|i| w.remove(i))
        });
        cdp::tell(
            v,
            "Fetch.failRequest",
            json!({ "requestId": request, "errorReason": "Aborted" }),
        );
        if let Some(w) = w {
            failed(&w);
        }
    }
    cdp::tell(v, "Fetch.disable", json!({}));
}
