//! Foxlite's own corner of the owner's pages (`page_world.rs`): an isolated
//! world, made and spoken to over the DevTools protocol.
//!
//! `Runtime.enable` stays off: pages can tell, and some take the browser for
//! a robot then. So the scripts say themselves which frame they are in
//! (`world.js`). A function that a script calls to reach Foxlite is only put
//! into the pages that are there already then, so `connect` does it for every
//! new one. Frames of another site live in a process of their own that
//! this doesn't reach; they never had anything to say here.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tauri::Webview;
use zeroize::Zeroizing;

use super::{adblock, agent, cdp, view, with, View};
use crate::page_world::{Args, FromPage, Handler, Reply, MAX_MESSAGE, TYPED_JS};
use crate::passwords::site::Site;

const WORLD: &str = "foxlite";
/// What `world.js` calls.
const TELL: &str = "foxliteTell";

/// Frames remembered per tab (the last ones that sent something), and for
/// having been typed in.
const FRAMES_KEPT: usize = 4;
const TYPED_KEPT: usize = 8;

#[derive(Default)]
pub struct World(RefCell<State>);

#[derive(Default)]
struct State {
    /// The main frame's context.
    top: Option<i64>,
    /// A page has come up that hasn't said its context yet, and what is to
    /// run there then.
    coming: bool,
    waiting: Vec<Waiting>,
    /// How many pages have come up.
    page: u64,
    /// (its number, context)
    frames: Vec<(u64, i64)>,
    typed: Vec<i64>,
    /// The scripts added, to take them away again.
    scripts: Vec<String>,
    /// Grows with every `install`: what an older one adds late isn't wanted.
    round: u64,
}

struct Waiting {
    body: &'static str,
    args: Args,
    done: Pending,
}

/// How long a new page may take to say its context (a PDF never does).
const SAYS_SO: Duration = Duration::from_secs(3);

thread_local! {
    static ON_MESSAGE: RefCell<Option<Rc<Handler>>> = const { RefCell::new(None) };
    static SEQ: Cell<u64> = const { Cell::new(0) };
}

pub fn set_handler(handler: Handler) {
    ON_MESSAGE.with(|h| *h.borrow_mut() = Some(Rc::new(handler)));
}

/// Hear the scripts of all of Foxlite's worlds in this view.
pub fn listen(v: &Rc<View>) {
    let label = v.label.clone();
    cdp::on(v, "Runtime.bindingCalled", move |e| {
        let Some(v) = view(&label) else {
            return;
        };
        let said = e["payload"].as_str().unwrap_or_default();
        let context = e["executionContextId"].as_i64().unwrap_or_default();
        match e["name"].as_str() {
            Some(TELL) => heard(&v, said, context),
            Some(adblock::TELLS) => adblock::seen(&v, said, context),
            Some(agent::TELLS) => agent::caught(&v, said),
            _ => {}
        }
    });
    let label = v.label.clone();
    cdp::on(v, "Page.frameNavigated", move |_| {
        if let Some(v) = view(&label) {
            connect(&v);
        }
    });
}

/// Give the scripts of the pages that are there now their way to Foxlite
/// (`channel.js`). Those that have one are given it again.
fn connect(v: &View) {
    let own = match v.is_agents() {
        true => (agent::TELLS, agent::WORLD),
        false => (TELL, WORLD),
    };
    for (name, world) in [own, (adblock::TELLS, adblock::WORLD)] {
        cdp::tell(v, "Runtime.removeBinding", json!({ "name": name }));
        cdp::tell(
            v,
            "Runtime.addBinding",
            json!({ "name": name, "executionContextName": world }),
        );
    }
}

/// `script` with what it needs to reach Foxlite.
pub fn with_channel(scripts: &[&str]) -> String {
    [&[include_str!("channel.js")], scripts]
        .concat()
        .join("\n;\n")
}

impl State {
    /// Nothing of the page before is left.
    fn clear(&mut self) {
        self.top = None;
        self.coming = false;
        self.frames.clear();
        self.typed.clear();
    }
}

/// Another page has come up in `v`: it says its context in a moment.
pub fn new_page(v: &View) {
    let (old, page) = {
        let mut w = v.world.0.borrow_mut();
        w.clear();
        w.coming = true;
        w.page += 1;
        (std::mem::take(&mut w.waiting), w.page)
    };
    for w in old {
        answer(&w.done, None);
    }
    let label = v.label.clone();
    super::after(SAYS_SO, move || {
        let Some(v) = view(&label) else {
            return;
        };
        let silent = {
            let mut w = v.world.0.borrow_mut();
            if w.page != page || !w.coming {
                return;
            }
            w.coming = false;
            std::mem::take(&mut w.waiting)
        };
        for w in silent {
            answer(&w.done, None);
        }
    });
}

fn heard(v: &Rc<View>, said: &str, context: i64) {
    if said.len() > MAX_MESSAGE * 2 {
        return;
    }
    let Ok((origin, body)) = serde_json::from_str::<(String, String)>(said) else {
        return;
    };
    let body = Zeroizing::new(body);
    {
        let mut w = v.world.0.borrow_mut();
        match body.as_str() {
            "top" => {
                w.clear();
                w.top = Some(context);
                let waiting = std::mem::take(&mut w.waiting);
                drop(w);
                for Waiting { body, args, done } in waiting {
                    run(v, context, body, &args, move |r| answer(&done, r));
                }
                return;
            }
            "frame" => return,
            b if b.starts_with("link ") || b.starts_with("link!") => {
                drop(w);
                return super::links::clicked(v, &body[5..], body.starts_with("link!"));
            }
            b if b.starts_with("away ") => {
                drop(w);
                crate::webapp::link_leaves_app(&v.nav.page(), &body[5..]);
                return;
            }
            "typed" | "left" => {
                w.typed.retain(|c| *c != context);
                if w.typed.len() >= TYPED_KEPT {
                    w.typed.remove(0);
                }
                if body.as_str() == "typed" {
                    w.typed.push(context);
                }
                return;
            }
            _ => {}
        }
    }
    if body.len() > MAX_MESSAGE {
        return;
    }
    let (Some(site), Some(page)) = (Site::parse(&origin), Site::parse(&v.nav.page())) else {
        return;
    };
    if site != page {
        crate::dbg_log!("page world: a frame of another site spoke up; ignored");
        return;
    }
    let Some(handler) = ON_MESSAGE.with(|h| h.borrow().clone()) else {
        return;
    };
    let seq = SEQ.with(|s| {
        s.set(s.get() + 1);
        s.get()
    });
    {
        let mut w = v.world.0.borrow_mut();
        if w.frames.len() >= FRAMES_KEPT {
            w.frames.remove(0);
        }
        w.frames.push((seq, context));
    }
    handler(FromPage {
        label: v.label.clone(),
        private: v.private,
        site,
        frame: seq,
        body,
    });
}

/// In an installed site's window: the site, for `world.js` (else `null`).
fn app_of(label: &str) -> serde_json::Value {
    match crate::webapp::mode() {
        Some(m) if crate::state::is_tab_label(label) => m.config.site.clone().into(),
        _ => serde_json::Value::Null,
    }
}

/// Give `webview`'s pages (from the next document on) `script`.
pub fn install(webview: &Webview, script: &'static str) {
    with(webview, move |v| install_in(v, script));
}

pub fn install_in(v: &Rc<View>, script: &str) {
    let (old, round) = {
        let mut w = v.world.0.borrow_mut();
        w.round += 1;
        (std::mem::take(&mut w.scripts), w.round)
    };
    for id in old {
        cdp::tell(
            v,
            "Page.removeScriptToEvaluateOnNewDocument",
            json!({ "identifier": id }),
        );
    }
    // One script, so they run in this order.
    let app = format!("const foxliteApp = {};", app_of(&v.label));
    let source = with_channel(&[&app, include_str!("world.js"), script, TYPED_JS]);
    let label = v.label.clone();
    cdp::call(
        v,
        "Page.addScriptToEvaluateOnNewDocument",
        json!({ "source": source, "worldName": WORLD }),
        move |r| {
            let (Some(v), Some(r)) = (view(&label), r) else {
                return;
            };
            let id = r["identifier"].as_str().unwrap_or_default().to_string();
            let current = {
                let mut w = v.world.0.borrow_mut();
                let current = w.round == round;
                if current {
                    w.scripts.push(id.clone());
                }
                current
            };
            if !current {
                cdp::tell(
                    &v,
                    "Page.removeScriptToEvaluateOnNewDocument",
                    json!({ "identifier": id }),
                );
            }
        },
    );
}

/// The site of the page `webview` shows.
pub fn shown_site(webview: &Webview) -> Option<Site> {
    Site::parse(&super::of(webview)?.nav.page())
}

type Pending = Arc<Mutex<Option<Reply>>>;

fn answer(done: &Pending, value: Option<String>) {
    let done = done.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(done) = done {
        done(value);
    }
}

/// Run `body` (an async function's) in Foxlite's world of `webview`'s main
/// frame, or of `frame`, with `args` as variables.
pub fn call(webview: &Webview, frame: Option<u64>, body: &'static str, args: Args, done: Reply) {
    let done: Pending = Arc::new(Mutex::new(Some(done)));
    let unanswered = done.clone();
    with(webview, move |v| {
        let context = {
            let mut w = v.world.0.borrow_mut();
            match frame {
                None if w.top.is_none() && w.coming => {
                    w.waiting.push(Waiting { body, args, done });
                    return;
                }
                None => w.top,
                Some(seq) => w.frames.iter().find(|(s, _)| *s == seq).map(|(_, c)| *c),
            }
        };
        match context {
            Some(c) => run(v, c, body, &args, move |r| answer(&done, r)),
            None => answer(&done, None),
        }
    });
    // The view is gone: nothing above kept the reply.
    if Arc::strong_count(&unanswered) == 1 {
        answer(&unanswered, None);
    }
}

/// [`call`] in the main frame of `v`, from the main thread.
pub fn ask(v: &Rc<View>, body: &'static str, done: impl FnOnce(Option<String>) + Send + 'static) {
    ask_with(v, body, Args::new(), done);
}

pub fn ask_with(
    v: &Rc<View>,
    body: &'static str,
    args: Args,
    done: impl FnOnce(Option<String>) + Send + 'static,
) {
    let done: Pending = Arc::new(Mutex::new(Some(Box::new(done))));
    let top = {
        let mut w = v.world.0.borrow_mut();
        if w.top.is_none() && w.coming {
            w.waiting.push(Waiting { body, args, done });
            return;
        }
        w.top
    };
    match top {
        Some(c) => run(v, c, body, &args, move |r| answer(&done, r)),
        None => answer(&done, None),
    }
}

fn run(
    v: &View,
    context: i64,
    body: &str,
    args: &Args,
    done: impl FnOnce(Option<String>) + 'static,
) {
    let names: Vec<&str> = args.iter().map(|(name, _)| *name).collect();
    let values: Vec<Value> = args
        .iter()
        .map(|(_, value)| json!({ "value": value.as_str() }))
        .collect();
    cdp::call(
        v,
        "Runtime.callFunctionOn",
        json!({
            "functionDeclaration": format!("async function ({}) {{ {body}\n }}", names.join(", ")),
            "arguments": values,
            "executionContextId": context,
            "awaitPromise": true,
            "returnByValue": true,
            "silent": true,
            "userGesture": false,
        }),
        move |r| {
            let r = r.filter(|r| r["exceptionDetails"].is_null());
            done(r.and_then(|r| match &r["result"]["value"] {
                Value::String(s) => Some(s.clone()),
                Value::Bool(b) => Some(b.to_string()),
                _ => None,
            }));
        },
    );
}

/// Has the owner typed something in `webview`'s page that wasn't sent?
pub fn unsent(webview: &Webview, done: Box<dyn FnOnce(bool) + Send>) {
    const ASK: &str = "return typeof foxliteUnsent === 'function' && foxliteUnsent()";
    let done = Arc::new(Mutex::new(Some(done)));
    let unanswered = done.clone();
    type Asked = Arc<Mutex<Option<Box<dyn FnOnce(bool) + Send>>>>;
    let say = |done: &Asked, yes| {
        let done = done.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(done) = done {
            done(yes);
        }
    };
    with(webview, move |v| {
        let frames = v.world.0.borrow().typed.clone();
        if frames.is_empty() {
            say(&done, false);
        }
        let left = Rc::new(Cell::new(frames.len()));
        for context in frames {
            let (done, left) = (done.clone(), left.clone());
            run(v, context, ASK, &Vec::new(), move |r| {
                left.set(left.get() - 1);
                if r.as_deref() == Some("true") {
                    say(&done, true);
                } else if left.get() == 0 {
                    say(&done, false);
                }
            });
        }
    });
    if Arc::strong_count(&unanswered) == 1 {
        say(&unanswered, false);
    }
}
