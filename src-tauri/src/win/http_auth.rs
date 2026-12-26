//! `http_auth` for Windows: WebView2 says that a server wants a name and
//! password (BasicAuthenticationRequested: Basic, Digest, NTLM) and waits
//! for the answer, which comes from a dialog of Foxlite's.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use tauri::AppHandle;
use url::Url;
use webview2_com::BasicAuthenticationRequestedEventHandler;
use webview2_com::Microsoft::Web::WebView2::Win32::*;

use super::dialogs::{self, SignIn, Typed};
use super::{after, later, nav, text, top_window, view, View, Wide};
use crate::http_auth::{wording, Refusals, Space};
use crate::passwords::{self, vault::Secret};

/// Nobody tells when a frame or a script's request got its answer: accepted
/// if the server hasn't asked again by then.
const TAKEN_AFTER: Duration = Duration::from_secs(20);

/// The end of a load comes right after the proxy's question.
const PROXY_SAYS_SO: Duration = Duration::from_millis(250);

/// One of WebView2's questions.
struct Waits(
    ICoreWebView2BasicAuthenticationRequestedEventArgs,
    ICoreWebView2Deferral,
);

impl Waits {
    fn answer(&self, login: Option<(&str, &Secret)>) {
        let r = unsafe {
            match login {
                Some((user, pass)) => self.0.Response().and_then(|r| {
                    r.SetUserName(Wide::new(user).p())?;
                    r.SetPassword(Wide::new(pass.show()).p())
                }),
                None => self.0.SetCancel(true),
            }
            .and_then(|()| self.1.Complete())
        };
        if let Err(e) = r {
            crate::dbg_log!("answer to a login prompt: {e}");
        }
    }
}

/// A question of a page, with every request that waits for its answer.
struct Asked {
    id: u64,
    label: String,
    space: Space,
    /// The host of the page the owner is on, as the address bar has it.
    page: String,
    /// The page itself is behind this login, not something in it.
    main: bool,
    failed: bool,
    user: String,
    pass: Option<Secret>,
    /// There is a saved password for this, behind Windows Hello.
    locked: bool,
    keep: bool,
    waits: Vec<Waits>,
    now: Now,
}

#[derive(PartialEq, Clone, Copy)]
enum Now {
    /// Looking for a saved login.
    Soon,
    /// Waits for its tab to be on screen, or another dialog to go.
    Waiting,
    /// On this window.
    Up(isize),
}

/// A login that was sent.
struct Tried {
    id: u64,
    label: String,
    space: Space,
    user: String,
    /// To save once the server has taken it.
    pass: Option<Secret>,
    main: bool,
    due: bool,
}

thread_local! {
    static ASKED: RefCell<Vec<Asked>> = const { RefCell::new(Vec::new()) };
    static REFUSED: RefCell<Refusals> = const { RefCell::new(Refusals::new()) };
    static TRIED: RefCell<Vec<Tried>> = const { RefCell::new(Vec::new()) };
    static SEQ: Cell<u64> = const { Cell::new(0) };
}

pub fn init(_app: &AppHandle) {}

pub fn attach(v: &Rc<View>) {
    let Some(core) = v.as_::<ICoreWebView2_10>() else {
        return; // WebView2's own prompt, then
    };
    let label = v.label.clone();
    let handler = BasicAuthenticationRequestedEventHandler::create(Box::new(move |_, args| {
        if let (Some(v), Some(args)) = (view(&label), args) {
            let waits = Waits(args.clone(), unsafe { args.GetDeferral() }?);
            let url = text(|p| unsafe { args.Uri(p) });
            // Someone other than the site the tab is on its way to: that it
            // is a proxy is only known once the load has ended.
            let other = v.nav.heading().is_some_and(|to| !nav::same(&to, &url));
            if other && v.nav.asked_for().is_none() {
                let label = label.clone();
                after(PROXY_SAYS_SO, move || {
                    if let Some(v) = view(&label) {
                        challenged(&v, waits, &url);
                    }
                });
            } else {
                challenged(&v, waits, &url);
            }
        }
        Ok(())
    }));
    let mut token = 0;
    if let Err(e) = unsafe { core.add_BasicAuthenticationRequested(&handler, &mut token) } {
        crate::dbg_log!("login prompts of {}: {e}", v.label);
    }
}

/// Who asks, by the address and the server's `WWW-Authenticate`.
fn space_of(url: &str, challenge: &str, proxy: bool) -> Option<Space> {
    let u = Url::parse(url).ok()?;
    let (scheme, rest) = challenge.trim().split_once(' ').unwrap_or((challenge, ""));
    // realm="…", with \" for a quote in it
    let realm = rest
        .to_ascii_lowercase()
        .find("realm=")
        .map(|i| rest[i + 6..].trim_start())
        .map(|r| match r.strip_prefix('"') {
            None => r.split([',', ' ']).next().unwrap_or_default().to_string(),
            Some(r) => {
                let (mut out, mut escaped) = (String::new(), false);
                for c in r.chars() {
                    match c {
                        _ if escaped => {
                            out.push(c);
                            escaped = false;
                        }
                        '\\' => escaped = true,
                        '"' => break,
                        c => out.push(c),
                    }
                }
                out
            }
        })
        .unwrap_or_default();
    Some(Space {
        https: matches!(u.scheme(), "https" | "wss"),
        host: u.host_str()?.to_ascii_lowercase(),
        port: u.port_or_known_default().map_or(0, i64::from),
        realm,
        proxy,
        plain: scheme.trim().eq_ignore_ascii_case("basic"),
    })
}

fn challenged(v: &Rc<View>, waits: Waits, url: &str) {
    let challenge = text(|p| unsafe { waits.0.Challenge(p) });
    // An agent's page never asks: it gets the site's own "401".
    if v.label.starts_with(crate::state::AGENT_LABEL_PREFIX) {
        return waits.answer(None);
    }
    let (main, proxy) = match v.nav.asked_for() {
        Some((_, true)) => (true, true),
        // (Usually it asks before the load is said to have failed for it.)
        asked => {
            let page = asked.map(|(page, _)| page).or_else(|| v.nav.heading());
            (page.is_some_and(|p| nav::same(&p, url)), false)
        }
    };
    let Some(space) = space_of(url, &challenge, proxy) else {
        return waits.answer(None);
    };
    crate::dbg_log!(
        "{} is asked to sign in to {}:{} (page itself: {main}, proxy: {proxy})",
        v.label,
        space.host,
        space.port
    );
    let label = v.label.clone();
    // The same question again: what was tried wasn't accepted.
    let before = TRIED.with(|t| {
        let mut t = t.borrow_mut();
        let i = t.iter().position(|t| t.label == label && t.space == space);
        i.map(|i| t.remove(i))
    });
    if REFUSED.with(|r| r.borrow().covers(&label, &space)) {
        return waits.answer(None);
    }
    let failed = before.is_some();
    let keep = before.as_ref().is_some_and(|t| t.pass.is_some());
    let site = crate::passwords::site::Site::parse(&v.nav.page());
    let mut waits = Some(waits);
    let id = ASKED.with(|a| {
        let mut a = a.borrow_mut();
        // The same question from another frame of the page.
        if let Some(same) = a.iter_mut().find(|q| q.label == label && q.space == space) {
            same.waits.extend(waits.take());
            return None;
        }
        let id = SEQ.with(|s| {
            s.set(s.get() + 1);
            s.get()
        });
        a.push(Asked {
            id,
            label,
            space: space.clone(),
            page: if main {
                space.host.clone()
            } else {
                site.as_ref()
                    .map(|s| s.host().to_string())
                    .unwrap_or_default()
            },
            main,
            failed,
            user: before.map(|t| t.user).unwrap_or_default(),
            pass: None,
            locked: false,
            keep,
            waits: waits.take().into_iter().collect(),
            now: Now::Soon,
        });
        Some(id)
    });
    let (Some(id), Some(app)) = (id, super::app()) else {
        return;
    };
    // A saved login is filled in for the owner to send — not after it was
    // just refused, and only for the site they are on: a page could frame
    // any other, and a habitual ↵ would log in there.
    let theirs = space
        .site()
        .filter(|s| !failed && (main || site.as_ref() == Some(s)));
    match theirs {
        Some(site) => {
            let then = move |_: &AppHandle, found: Option<(String, Option<Secret>)>| {
                super::post(move || ready(id, found));
            };
            passwords::for_prompt(app, site, space.realm, Box::new(then));
        }
        None => later(move || ready(id, None)),
    }
}

fn with_asked<T>(id: u64, f: impl FnOnce(&mut Asked) -> T) -> Option<T> {
    ASKED.with(|a| a.borrow_mut().iter_mut().find(|q| q.id == id).map(f))
}

/// Question `id` can be shown, when its tab is — with a `saved` login, or
/// just its name while the password is behind Windows Hello.
fn ready(id: u64, saved: Option<(String, Option<Secret>)>) {
    with_asked(id, |q| {
        q.now = Now::Waiting;
        if let Some((user, pass)) = saved {
            q.user = user;
            q.locked = pass.is_none();
            q.pass = pass;
        }
    });
    present();
}

/// The window `label` is on screen in.
fn on_screen(label: &str) -> Option<isize> {
    let v = view(label)?;
    v.on_screen().then(|| top_window(&v).0 as isize)
}

/// Show the questions of tabs on screen, one per window at a time.
fn present() {
    loop {
        let next = ASKED.with(|a| {
            let a = a.borrow();
            let busy = |w: isize| a.iter().any(|q| q.now == Now::Up(w));
            a.iter()
                .filter(|q| q.now == Now::Waiting)
                .find_map(|q| on_screen(&q.label).filter(|w| !busy(*w)).map(|w| (q.id, w)))
        });
        let Some((id, window)) = next else {
            return;
        };
        show(id, window);
    }
}

fn show(id: u64, window: isize) {
    let ask = with_asked(id, |q| {
        q.now = Now::Up(window);
        let (title, text) = wording(&q.space, &q.page, q.failed);
        let private = view(&q.label).is_none_or(|v| v.private);
        let can_save = q.space.site().is_some()
            && super::app().is_some_and(|app| passwords::can_remember(app, private));
        SignIn {
            label: q.label.clone(),
            title,
            text,
            user: q.user.clone(),
            pass: q.pass.take().unwrap_or_default(),
            save: can_save.then_some(q.keep),
            saved: q.locked,
        }
    });
    if let Some(ask) = ask {
        let owner = windows::Win32::Foundation::HWND(window as *mut _);
        dialogs::sign_in(owner, ask, move |typed| match typed {
            Typed::SignIn(user, pass, keep) => answer(id, Some((user, pass, keep))),
            Typed::UseSaved(user, pass, keep) => unlock(id, (user, pass, keep)),
            Typed::PutAway(user, pass, keep) => put_back(id, (user, pass, keep)),
            Typed::Cancel => answer(id, None),
        });
    }
}

/// The dialog was put away with its tab: it comes back with it.
fn put_back(id: u64, (user, pass, keep): (String, Secret, bool)) {
    with_asked(id, |q| {
        q.now = Now::Waiting;
        (q.user, q.pass, q.keep) = (user, Some(pass), keep);
    });
    present();
}

/// "Use Saved Password": Windows Hello, then the dialog comes back with it —
/// or as it was.
fn unlock(id: u64, (user, pass, keep): (String, Secret, bool)) {
    let space = with_asked(id, |q| {
        q.now = Now::Soon;
        (q.user, q.pass, q.keep) = (user, Some(pass), keep);
        q.space.clone()
    });
    let (Some(app), Some(space)) = (super::app(), space) else {
        return;
    };
    let Some(site) = space.site() else {
        return ready(id, None);
    };
    let then = move |_: &AppHandle, found: Option<(String, Option<Secret>)>| {
        super::post(move || ready(id, found));
    };
    passwords::unlock_prompt(app, site, space.realm, Box::new(then));
}

/// The dialog of question `id` closed: a login, or `None` = Cancel.
fn answer(id: u64, login: Option<(String, Secret, bool)>) {
    let q = ASKED.with(|a| {
        let mut a = a.borrow_mut();
        let i = a.iter().position(|q| q.id == id)?;
        Some(a.remove(i))
    });
    // (`None`: the page went away while the dialog was up.)
    if let Some(q) = q {
        match login {
            Some((user, pass, keep)) => {
                TRIED.with(|t| {
                    t.borrow_mut().push(Tried {
                        id,
                        label: q.label.clone(),
                        space: q.space,
                        user: user.clone(),
                        pass: keep.then(|| pass.clone()),
                        main: q.main,
                        due: false,
                    })
                });
                if q.main {
                    // (WebView2 loads the page again with it.)
                    if let Some(v) = view(&q.label) {
                        v.nav.signs_in();
                    }
                } else {
                    after(TAKEN_AFTER, move || time_is_up(id));
                }
                q.waits.iter().for_each(|w| w.answer(Some((&user, &pass))));
            }
            None => {
                // The same host's other questions here too, and all of the
                // tab's when it was the last straw.
                let too = ASKED.with(|a| {
                    REFUSED.with(|r| {
                        let (mut a, mut r) = (a.borrow_mut(), r.borrow_mut());
                        r.add(&q.label, &q.space);
                        let (too, stay): (Vec<_>, Vec<_>) = a
                            .drain(..)
                            .partition(|o| o.label == q.label && r.covers(&o.label, &o.space));
                        *a = stay;
                        too
                    })
                });
                for q in std::iter::once(&q).chain(&too) {
                    q.waits.iter().for_each(|w| w.answer(None));
                }
            }
        }
    }
    present();
}

/// The layout changed: a waiting question's tab may be on screen now, or a
/// dialog's tab not any more. Free while nobody asks.
pub fn sync() {
    if ASKED.with(|a| a.borrow().is_empty()) {
        return;
    }
    later(|| {
        let gone: Vec<String> = ASKED.with(|a| {
            a.borrow()
                .iter()
                .filter(|q| matches!(q.now, Now::Up(w) if on_screen(&q.label) != Some(w)))
                .map(|q| q.label.clone())
                .collect()
        });
        gone.iter().for_each(|l| dialogs::put_away(l));
        present();
    });
}

/// A frame's or a script's login `id` hasn't been refused so far.
fn time_is_up(id: u64) {
    save(|t| {
        t.due |= t.id == id;
        t.due && view(&t.label).is_some_and(|v| v.nav.heading().is_none())
    });
}

/// Tab (or pop-up) `label` got the page it was loading: the server took the
/// login given for it.
pub fn taken(label: &str) {
    save(|t| t.main && t.label == label);
}

/// Tab `label` finished loading, frames and all.
pub fn finished(label: &str) {
    save(|t| t.due && t.label == label);
}

/// The main load of tab `label` ended without a page: nothing to save.
pub fn load_failed(label: &str) {
    TRIED.with(|t| t.borrow_mut().retain(|t| !(t.main && t.label == label)));
}

fn save(mut which: impl FnMut(&mut Tried) -> bool) {
    let taken: Vec<Tried> = TRIED.with(|t| {
        let mut t = t.borrow_mut();
        let all = std::mem::take(&mut *t);
        let (taken, stay) = all
            .into_iter()
            .map(|mut one| (which(&mut one), one))
            .partition::<Vec<_>, _>(|(yes, _)| *yes);
        *t = stay.into_iter().map(|(_, one)| one).collect();
        taken.into_iter().map(|(_, one)| one).collect()
    });
    for t in taken {
        if let (Some(app), Some(site), Some(pass)) = (super::app(), t.space.site(), t.pass) {
            crate::dbg_log!("the login for {} is good: saving it", t.space.host);
            later(move || passwords::remember_prompt(app, site, t.space.realm, t.user, pass));
        }
    }
}

/// Tab `label` goes to another page, or away: its questions are void, and
/// logins no server has answered aren't saved. Hosts the owner refused may
/// ask again only when it was the `owner` who went, not the page by itself.
pub fn left(label: &str, owner: bool) {
    TRIED.with(|t| t.borrow_mut().retain(|t| t.label != label));
    if owner {
        REFUSED.with(|r| r.borrow_mut().forget(label));
    }
    let gone: Vec<Asked> = ASKED.with(|a| {
        let mut a = a.borrow_mut();
        let (gone, stay) = a.drain(..).partition(|q| q.label == label);
        *a = stay;
        gone
    });
    if gone.iter().any(|q| matches!(q.now, Now::Up(_))) {
        dialogs::put_away(label);
    }
    for q in gone {
        q.waits.iter().for_each(|w| w.answer(None));
    }
}

/// Foxlite quits.
pub(super) fn leave() {
    drop(ASKED.take());
    drop(TRIED.take());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_asks_is_in_the_challenge() {
        let s = space_of(
            "http://Router.example/x",
            "Basic realm=\"My \\\"Router\\\"\"",
            false,
        );
        let s = s.unwrap();
        assert_eq!((s.host.as_str(), s.port), ("router.example", 80));
        assert_eq!(s.realm, "My \"Router\"");
        assert!(s.plain && !s.https && !s.proxy);

        let digest = "Digest qop=\"auth\", realm=\"a, b\", nonce=\"x\"";
        let s = space_of("https://a.example:8443/", digest, false).unwrap();
        assert_eq!((s.port, s.realm.as_str()), (8443, "a, b"));
        assert!(!s.plain && s.https);

        let s = space_of("https://a.example/", "NTLM", false).unwrap();
        assert!(s.realm.is_empty() && !s.plain);
        let s = space_of(
            "https://a.example/",
            "basic realm=plain, charset=\"UTF-8\"",
            false,
        );
        assert_eq!(s.unwrap().realm, "plain");
        assert!(space_of("about:blank", "Basic", false).is_none());
    }
}
