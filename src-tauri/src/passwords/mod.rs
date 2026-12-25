//! Saved passwords.
//!
//! - `vault.rs`: the logins and their encrypted file; its key lives in the
//!   macOS Keychain (`mac.rs`).
//! - `site.rs`: which page may be offered which login.
//! - `page.js` (in Foxlite's isolated world, `page_world`): notices a
//!   focused login field and a login being sent, and fills one in.
//! - `native_panel`: the list under the field and the "Save this password?"
//!   question — native, so a page can neither fake nor read them.
//! - `commands.rs`: Settings ▸ Passwords.
//!
//! The rules this module keeps:
//! - nothing is filled without a click (or a menu choice) of the owner on
//!   Foxlite's own list, and only into the origin it belongs to — decided
//!   here from what WebKit says the frame's origin is, checked again by the
//!   script right before it fills;
//! - a private tab can fill, but never saves or remembers anything;
//! - agents' tabs, installed web apps and the chrome never see any of it;
//! - no password is logged, put in an event, or sent to a page of ours
//!   except the one the owner asked Settings to show.
//!
//! The Keychain is first touched when there is something to read or save,
//! and never on the main thread (macOS may ask the owner first).

pub mod commands;
mod csv;
mod generate;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(not(target_os = "macos"))]
#[path = "stub.rs"]
mod mac;
pub mod site;
pub mod vault;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;
use tauri::{AppHandle, Manager};

use crate::native_panel::{self as panel, Answer, Question, Row};
use crate::page_world::{self, FromPage};
use crate::{state, store, tabs};
use mac::KeyError;
use site::Site;
use vault::{Change, OpenError, Secret, Vault};

/// The login script. Empty (nothing injected) while both passwords settings
/// are off.
const PAGE_JS: &str = include_str!("page.js");

/// How long a sent login waits for the page to accept it.
const PENDING: Duration = Duration::from_secs(180);
/// How long the name typed in a two-step login's first step is kept.
const NAME_KEPT: Duration = Duration::from_secs(600);
/// Rows in the list under a field.
const MAX_ROWS: usize = 6;

// ---- the vault -----------------------------------------------------------------

/// Why the saved passwords can't be used right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Locked {
    /// macOS didn't hand out the key (the owner said no; Keychain locked).
    Refused,
    /// There is a file but no key for it, or the file is damaged.
    Unreadable,
    /// The file or folder can't be read.
    Disk(String),
}

impl Locked {
    /// A sentence for the owner.
    pub fn message(&self) -> String {
        match self {
            Locked::Refused => "Foxlite wasn't allowed to use its key in your Keychain, so \
                                your saved passwords stay locked."
                .into(),
            Locked::Unreadable => "Your saved passwords can't be opened: the key in your \
                                   Keychain is missing or doesn't match."
                .into(),
            Locked::Disk(e) => format!("Your saved passwords can't be read: {e}"),
        }
    }
}

type Then = Box<dyn FnOnce(&AppHandle, Result<(), Locked>) + Send>;

enum State {
    Closed,
    /// Being opened on another thread; these run after.
    Opening(Vec<Then>),
    Open(Box<Vault>),
    Locked(Locked),
}

static STATE: Mutex<State> = Mutex::new(State::Closed);

fn state_lock() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Use the open vault; `None` while it isn't open.
fn with<R>(f: impl FnOnce(&mut Vault) -> R) -> Option<R> {
    match &mut *state_lock() {
        State::Open(v) => Some(f(v)),
        _ => None,
    }
}

fn file(app: &AppHandle) -> Option<PathBuf> {
    store::data_dir(app).map(|d| d.join(vault::FILE))
}

/// Self-tests must not touch the owner's Keychain.
#[cfg(debug_assertions)]
fn test_key() -> Option<vault::Key> {
    std::env::var_os("FOXLITE_SELFTEST").map(|_| zeroize::Zeroizing::new([42; 32]))
}
#[cfg(not(debug_assertions))]
fn test_key() -> Option<vault::Key> {
    None
}

/// Run `then` once the vault is open — or known not to open. `ask`: the
/// owner wants this now, so a vault that stayed locked is tried again (macOS
/// may show its question again); otherwise a refusal is final until quit.
fn open(app: &AppHandle, ask: bool, then: Then) {
    let known = {
        let mut state = state_lock();
        match &mut *state {
            State::Opening(waiting) => {
                waiting.push(then);
                return;
            }
            State::Open(_) => Some(Ok(())),
            State::Locked(why) if !ask => Some(Err(why.clone())),
            State::Closed | State::Locked(_) => None,
        }
    };
    if let Some(known) = known {
        then(app, known);
        return;
    }
    let Some(path) = file(app) else {
        then(app, Err(Locked::Disk("no data folder".into())));
        return;
    };
    // No file: nothing saved, so no reason to ask for a key.
    if matches!(path.try_exists(), Ok(false)) {
        *state_lock() = State::Open(Box::new(Vault::empty(path)));
        then(app, Ok(()));
        return;
    }
    *state_lock() = State::Opening(vec![then]);
    let app = app.clone();
    std::thread::spawn(move || {
        let opened = match test_key().map_or_else(mac::read_key, Ok) {
            Ok(key) => Vault::open(path, key).map_err(|e| match e {
                OpenError::Unreadable => Locked::Unreadable,
                OpenError::Io(e) => Locked::Disk(e),
            }),
            Err(KeyError::Missing) => Err(Locked::Unreadable),
            Err(KeyError::Refused(status)) => {
                crate::dbg_log!("passwords: no key (status {status})");
                Err(Locked::Refused)
            }
        };
        let inner = app.clone();
        let _ = app.run_on_main_thread(move || {
            let (now, result) = match opened {
                Ok(v) => (State::Open(Box::new(v)), Ok(())),
                Err(why) => (State::Locked(why.clone()), Err(why)),
            };
            let before = std::mem::replace(&mut *state_lock(), now);
            if let State::Opening(waiting) = before {
                for then in waiting {
                    then(&inner, result.clone());
                }
            }
        });
    });
}

/// Like `open`, and with a key to write with: the first save makes one.
fn open_to_write(app: &AppHandle, then: Then) {
    open(
        app,
        true,
        Box::new(move |app, opened| {
            if opened.is_err() || with(|v| v.has_key()) == Some(true) {
                then(app, opened);
                return;
            }
            let app = app.clone();
            std::thread::spawn(move || {
                let key = test_key().map_or_else(mac::read_or_make_key, Ok);
                let inner = app.clone();
                let _ = app.run_on_main_thread(move || {
                    let result = match key {
                        Ok(key) => {
                            with(|v| {
                                if !v.has_key() {
                                    v.set_key(key)
                                }
                            });
                            Ok(())
                        }
                        Err(_) => Err(Locked::Refused),
                    };
                    then(&inner, result);
                });
            });
        }),
    );
}

/// Settings ▸ Passwords ▸ Start Over: put a file that can't be opened aside
/// (never deleted) and begin with an empty one.
fn start_over(app: &AppHandle) -> Result<(), String> {
    let path = file(app).ok_or("no data folder")?;
    let mut state = state_lock();
    if !matches!(&*state, State::Locked(Locked::Unreadable)) {
        return Err("Your saved passwords are fine.".into());
    }
    let aside = path.with_file_name(format!("passwords-unreadable-{}.enc", store::now_secs()));
    std::fs::rename(&path, aside).map_err(|e| e.to_string())?;
    *state = State::Open(Box::new(Vault::empty(path)));
    Ok(())
}

// ---- pages ---------------------------------------------------------------------

/// What `page.js` says.
#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum Said {
    /// A login field has the focus.
    Field {
        token: u64,
        kind: Kind,
        at: [f64; 4],
        #[serde(default)]
        max: usize,
    },
    /// It lost it, or the page scrolled.
    Hide,
    /// The first step of a two-step login was sent.
    User { user: String },
    /// A login was sent.
    Sent {
        user: String,
        pass: Secret,
        #[serde(default)]
        fresh: bool,
    },
    /// The form that was sent is gone.
    Gone,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
enum Kind {
    /// The name or password field of a login.
    Login,
    /// The name field of a login that asks for the password later.
    User,
    /// A field for a new password.
    New,
}

/// The field the list belongs to.
#[derive(Clone)]
struct Field {
    label: String,
    /// `page_world` frame (`None` = the main frame).
    frame: Option<u64>,
    token: u64,
    site: Site,
    kind: Kind,
    at: [f64; 4],
    max: usize,
    private: bool,
}

/// A login that was sent, until the page shows whether it was right.
struct Pending {
    site: Site,
    user: String,
    pass: Secret,
    at: Instant,
    /// Where the form was (without its query).
    page: String,
    /// The tab has moved to another document since.
    moved: bool,
}

static FIELD: Mutex<Option<Field>> = Mutex::new(None);
static SENT: Mutex<Option<HashMap<String, Pending>>> = Mutex::new(None);
/// A name typed in a two-step login's first step: site, name, when.
type Name = (Site, String, Instant);
/// By tab.
static NAMES: Mutex<Option<HashMap<String, Name>>> = Mutex::new(None);

fn locked<T>(m: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy)]
struct Prefs {
    offer: bool,
    fill: bool,
    confirm: bool,
}

fn prefs(app: &AppHandle) -> Prefs {
    let s = store::lock(app);
    Prefs {
        offer: s.settings.offer_passwords,
        fill: s.settings.fill_passwords,
        confirm: s.settings.confirm_fill,
    }
}

/// The script the owner's pages get, for the settings as they are.
fn script(p: Prefs) -> &'static str {
    if p.offer || p.fill {
        PAGE_JS
    } else {
        ""
    }
}

/// A tab of the owner's was built: its pages get Foxlite's world.
pub fn attach(app: &AppHandle, view: &tauri::Webview) {
    if !crate::webapp::active() {
        page_world::install(view, script(prefs(app)));
    }
}

/// The settings changed: every open tab's next page follows.
pub fn settings_changed(app: &AppHandle) {
    for view in tabs::tab_webviews(app) {
        if !view.label().starts_with(state::AGENT_LABEL_PREFIX) {
            attach(app, &view);
        }
    }
    if !prefs(app).fill {
        *locked(&FIELD) = None;
        panel::hide_list();
    }
}

/// A message from `page.js`. Runs inside a WebKit callout: only bookkeeping
/// here, the rest on a later turn.
pub fn on_message(app: &AppHandle, m: FromPage) {
    let Ok(said) = serde_json::from_str::<Said>(&m.body) else {
        return;
    };
    let p = prefs(app);
    match said {
        Said::Field {
            token,
            kind,
            at,
            max,
        } => {
            if !p.fill || at.iter().any(|v| !v.is_finite()) {
                return;
            }
            let field = Field {
                label: m.label,
                frame: Some(m.frame),
                token,
                site: m.site,
                kind,
                at,
                max,
                private: m.private,
            };
            *locked(&FIELD) = Some(field.clone());
            tabs::defer_main(app, move |app| offer(app, field));
        }
        Said::Hide => {
            *locked(&FIELD) = None;
            tabs::defer_main(app, |_| {
                if locked(&FIELD).is_none() {
                    panel::hide_list();
                }
            });
        }
        Said::User { user } => {
            if p.offer && !m.private {
                locked(&NAMES)
                    .get_or_insert_with(HashMap::new)
                    .insert(m.label, (m.site, cut(&user), Instant::now()));
            }
        }
        Said::Sent { user, pass, fresh } => {
            if !p.offer || m.private || pass.is_empty() {
                return;
            }
            crate::dbg_log!("passwords: a login was sent (new password: {fresh})");
            let user = if user.is_empty() {
                name_typed_before(&m.label, &m.site).unwrap_or_default()
            } else {
                cut(&user)
            };
            let page = address(app, &m.label);
            locked(&SENT).get_or_insert_with(HashMap::new).insert(
                m.label,
                Pending {
                    site: m.site,
                    user,
                    pass,
                    at: Instant::now(),
                    page,
                    moved: false,
                },
            );
        }
        Said::Gone => {
            let label = m.label;
            tabs::defer_main(app, move |app| settle(app, &label));
        }
    }
}

/// User names are short; a page can put anything in its fields.
fn cut(user: &str) -> String {
    user.chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect::<String>()
        .trim()
        .to_string()
}

fn name_typed_before(label: &str, site: &Site) -> Option<String> {
    let names = locked(&NAMES);
    let (at, name, when) = names.as_ref()?.get(label)?;
    (at.fits(site).is_some() && when.elapsed() < NAME_KEPT).then(|| name.clone())
}

/// The page a tab shows, without query and fragment.
fn address(app: &AppHandle, label: &str) -> String {
    app.get_webview(label)
        .and_then(|v| v.url().ok())
        .map(|u| u[..url::Position::AfterPath].to_string())
        .unwrap_or_default()
}

fn is_current(field: &Field) -> bool {
    locked(&FIELD)
        .as_ref()
        .is_some_and(|f| (&f.label, f.frame, f.token) == (&field.label, field.frame, field.token))
}

// ---- offering and filling ----------------------------------------------------------

/// What a row of the list does.
#[derive(Clone)]
enum Choice {
    Login(u64),
    /// A new, strong password.
    New(Secret),
    Manage,
}

/// The rows for `field`, empty when there is nothing to offer.
fn choices(app: &AppHandle, field: &Field) -> Vec<(Row, Choice)> {
    let mut out = Vec::new();
    if field.kind == Kind::New {
        // Suggest a password only where it would then be saved.
        if prefs(app).offer && !field.private {
            let max = (field.max > 0).then_some(field.max);
            if let Ok(Some(p)) = generate::password(max) {
                let row = Row {
                    title: format!("Use Strong Password:  {p}"),
                    symbol: "key.fill",
                };
                out.push((row, Choice::New(Secret::new(&p))));
            }
        }
        return out;
    }
    let logins: Vec<(u64, String)> = with(|v| {
        v.for_page(&field.site)
            .into_iter()
            .map(|l| (l.id, l.user.clone()))
            .collect()
    })
    .unwrap_or_default();
    for (id, user) in logins.into_iter().take(MAX_ROWS) {
        let title = if user.is_empty() {
            "Saved password (no user name)".to_string()
        } else {
            user
        };
        let row = Row {
            title,
            symbol: "person.crop.circle",
        };
        out.push((row, Choice::Login(id)));
    }
    if !out.is_empty() {
        let row = Row {
            title: "Manage Passwords…".into(),
            symbol: "gearshape",
        };
        out.push((row, Choice::Manage));
    }
    out
}

/// Show the list for the focused field, if there is something to offer.
fn offer(app: &AppHandle, field: Field) {
    open(
        app,
        false,
        Box::new(move |app, _| {
            // (Opening took a moment, or the owner tabbed on.)
            if !is_current(&field) {
                return;
            }
            let Some(view) = app.get_webview(&field.label) else {
                return;
            };
            let (rows, choices): (Vec<Row>, Vec<Choice>) = choices(app, &field).into_iter().unzip();
            if rows.is_empty() {
                panel::hide_list();
                return;
            }
            let (h, at) = (app.clone(), field.at);
            panel::show_list(
                &view,
                at,
                rows,
                Box::new(move |i| {
                    if let Some(c) = choices.get(i).cloned() {
                        let field = field.clone();
                        tabs::defer_main(&h, move |app| choose(app, field, c));
                    }
                }),
            );
        }),
    );
}

fn choose(app: &AppHandle, field: Field, choice: Choice) {
    match choice {
        Choice::Manage => tabs::open_settings(app, "passwords"),
        Choice::New(pass) => fill(app, field, None, String::new(), pass),
        Choice::Login(id) => {
            if !prefs(app).confirm {
                fill_login(app, field, id);
                return;
            }
            let h = app.clone();
            let reason = format!("fill in your password for {}", field.site.name());
            mac::confirm_owner(
                &reason,
                Box::new(move |ok| {
                    if ok {
                        let field = field.clone();
                        let inner = h.clone();
                        let _ = h.run_on_main_thread(move || fill_login(&inner, field, id));
                    }
                }),
            );
        }
    }
}

fn fill_login(app: &AppHandle, field: Field, id: u64) {
    let login = with(|v| {
        // It still is one for this very site.
        v.for_page(&field.site)
            .into_iter()
            .find(|l| l.id == id)
            .map(|l| (l.user.clone(), l.pass.clone()))
    });
    if let Some((user, pass)) = login.flatten() {
        fill(app, field, Some(id), user, pass);
    }
}

fn fill(app: &AppHandle, field: Field, id: Option<u64>, user: String, pass: Secret) {
    let Some(view) = app.get_webview(&field.label) else {
        return;
    };
    let args = vec![
        ("token", field.token.to_string()),
        ("origin", field.site.origin()),
        ("user", user),
        ("pass", pass.show().to_string()),
    ];
    let h = app.clone();
    page_world::call(
        &view,
        field.frame,
        "return foxliteLogin.fill(Number(token), origin, user, pass);",
        args,
        Box::new(move |filled| {
            let ok = filled.as_deref() == Some("true");
            tabs::defer_main(&h, move |app| {
                if !ok {
                    tabs::notice(app, "The page changed — nothing was filled in");
                    return;
                }
                match id {
                    Some(id) => {
                        let _ = with(|v| v.used(id, store::now_secs()));
                    }
                    // A new password must not get lost: if the page never
                    // tells that it was sent, leaving the form offers to
                    // save it all the same.
                    None => {
                        let page = address(app, &field.label);
                        locked(&SENT).get_or_insert_with(HashMap::new).insert(
                            field.label,
                            Pending {
                                site: field.site,
                                user: String::new(),
                                pass,
                                at: Instant::now(),
                                page,
                                moved: false,
                            },
                        );
                    }
                }
            });
        }),
    );
}

/// Edit ▸ Fill Password: the same choice as a menu at the login field, for
/// the keyboard — also when the lists are switched off.
pub fn fill_from_menu(app: &AppHandle) {
    let Some((label, private)) = ({
        let state = state::lock(app);
        state
            .active_tab()
            .filter(|t| t.agent.is_none() && !t.discarded)
            .map(|t| (t.label(), t.incognito))
    }) else {
        return;
    };
    let Some(view) = app.get_webview(&label) else {
        return;
    };
    let site = view.url().ok().and_then(|u| Site::parse(u.as_str()));
    let Some(site) = site.filter(|_| !crate::webapp::active()) else {
        tabs::notice(app, "There's no login on this page");
        return;
    };
    let h = app.clone();
    page_world::call(
        &view,
        None,
        "return globalThis.foxliteLogin ? foxliteLogin.request() : '';",
        Vec::new(),
        Box::new(move |found| {
            tabs::defer_main(&h, move |app| {
                let said = found.and_then(|j| serde_json::from_str::<Said>(&j).ok());
                let Some(Said::Field {
                    token,
                    kind,
                    at,
                    max,
                }) = said
                else {
                    tabs::notice(app, "There's no login on this page");
                    return;
                };
                let field = Field {
                    label,
                    frame: None,
                    token,
                    site,
                    kind,
                    at,
                    max,
                    private,
                };
                open(
                    app,
                    true,
                    Box::new(move |app, opened| menu_at(app, field, opened)),
                );
            });
        }),
    );
}

fn menu_at(app: &AppHandle, field: Field, opened: Result<(), Locked>) {
    if let Err(why) = opened {
        tabs::notice(app, &why.message());
        return;
    }
    let (rows, choices): (Vec<Row>, Vec<Choice>) = choices(app, &field).into_iter().unzip();
    let Some(view) = app.get_webview(&field.label) else {
        return;
    };
    if rows.is_empty() {
        let site = field.site.name();
        tabs::notice(app, &format!("No saved password for {site}"));
        return;
    }
    let (h, at) = (app.clone(), field.at);
    panel::pop_menu(
        &view,
        at,
        rows,
        Box::new(move |i| {
            if let Some(c) = choices.get(i).cloned() {
                let field = field.clone();
                tabs::defer_main(&h, move |app| choose(app, field, c));
            }
        }),
    );
}

// ---- offering to save -----------------------------------------------------------------

/// A tab or pop-up committed (`finished` = false) or finished a load: was a
/// login that was sent from it accepted? Free while none is waiting.
pub fn on_load(app: &AppHandle, label: &str, finished: bool) {
    let page = {
        let mut sent = locked(&SENT);
        let Some(p) = sent.as_mut().and_then(|s| s.get_mut(label)) else {
            return;
        };
        if !finished {
            p.moved = true;
            return;
        }
        if !p.moved {
            return; // the end of the load the form was on
        }
        p.page.clone()
    };
    let Some(view) = app.get_webview(label) else {
        return;
    };
    let h = app.clone();
    let label = label.to_string();
    page_world::call(
        &view,
        None,
        "return !!globalThis.foxliteLogin && foxliteLogin.asks();",
        Vec::new(),
        Box::new(move |asks| {
            tabs::defer_main(&h, move |app| {
                if asks.as_deref() != Some("true") {
                    settle(app, &label);
                } else if address(app, &label) == page {
                    // The same form again: it was wrong.
                    if let Some(s) = locked(&SENT).as_mut() {
                        s.remove(&label);
                    }
                }
                // Another page with a password field (a one-time code, a
                // next step): wait for what comes after it.
            });
        }),
    );
}

/// The login sent from `label` seems to have worked: save it?
fn settle(app: &AppHandle, label: &str) {
    let sent = locked(&SENT).as_mut().and_then(|s| s.remove(label));
    if let Some(sent) = sent.filter(|p| p.at.elapsed() < PENDING) {
        ask_to_save(app, label.to_string(), sent);
    }
}

fn ask_to_save(app: &AppHandle, label: String, sent: Pending) {
    open(
        app,
        false,
        Box::new(move |app, opened| {
            if let Err(why) = opened {
                crate::dbg_log!("passwords: not offering to save ({why:?})");
                return;
            }
            let found = with(|v| {
                if v.is_never(&sent.site) {
                    return None;
                }
                let user = |id| v.get(id).map(|l| l.user.clone()).unwrap_or_default();
                match v.compare(&sent.site, None, &sent.user, sent.pass.show()) {
                    Change::Known(_) => None,
                    Change::Update(id) => Some((true, user(id))),
                    Change::New => Some((false, sent.user.clone())),
                }
            });
            let Some(Some((update, user))) = found else {
                return;
            };
            let Some(view) = app.get_webview(&label) else {
                return;
            };
            let h = app.clone();
            let question = Question {
                title: if update {
                    "Update the saved password?".into()
                } else {
                    "Save this password?".into()
                },
                detail: format!("for {}", sent.site.name()),
                user,
                yes: if update { "Update" } else { "Save" },
                never: if update { "" } else { "Never for This Site" },
            };
            panel::ask(
                &view,
                question,
                Box::new(move |answer| answered(&h, sent.site, sent.pass, answer)),
            );
        }),
    );
}

fn answered(app: &AppHandle, site: Site, pass: Secret, answer: Answer) {
    if answer == Answer::NotNow {
        return;
    }
    open_to_write(
        app,
        Box::new(move |app, opened| {
            let done = match opened {
                Err(why) => Err(why.message()),
                Ok(()) => with(|v| match &answer {
                    Answer::Yes(user) => v
                        .save(&site, None, user, pass, store::now_secs())
                        .map(|_| "Password saved".to_string()),
                    _ => v
                        .set_never(&site.origin(), true)
                        .map(|_| format!("Foxlite won't ask on {} again", site.name())),
                })
                .unwrap_or_else(|| Err("the saved passwords are locked".into())),
            };
            commands::changed(app);
            tabs::notice(app, &done.unwrap_or_else(|e| format!("Not saved: {e}")));
        }),
    );
}

/// A tab's web view is going.
pub fn forget(label: &str) {
    if let Some(s) = locked(&SENT).as_mut() {
        s.remove(label);
    }
    if let Some(n) = locked(&NAMES).as_mut() {
        n.remove(label);
    }
    let mut field = locked(&FIELD);
    if field.as_ref().is_some_and(|f| f.label == label) {
        *field = None;
    }
}

/// A pop-up closed itself: for a sign-in window that is what success looks
/// like, so its login is asked about in the tab in front.
pub fn popup_closed(app: &AppHandle, label: &str) {
    let sent = locked(&SENT).as_mut().and_then(|s| s.remove(label));
    forget(label);
    let Some(sent) = sent.filter(|p| p.at.elapsed() < PENDING) else {
        return;
    };
    let front = {
        let state = state::lock(app);
        state
            .active_tab()
            .filter(|t| t.owners() && !t.discarded)
            .map(|t| t.label())
    };
    if let Some(front) = front {
        ask_to_save(app, front, sent);
    }
}

// ---- browser login prompts (`http_auth`) ---------------------------------------------------

/// Gets the saved user name and password, if there are any.
pub type Found = Box<dyn FnOnce(&AppHandle, Option<(String, Secret)>) + Send>;

/// The saved login for a browser prompt of `site` / `realm`, once the vault
/// is open. Not while filling needs the owner's Touch ID: a prompt is
/// answered by typing then.
pub fn for_prompt(app: &AppHandle, site: Site, realm: String, then: Found) {
    let p = prefs(app);
    if !p.fill || p.confirm || crate::webapp::active() {
        then(app, None);
        return;
    }
    open(
        app,
        false,
        Box::new(move |app, _| {
            let found = with(|v| {
                v.for_realm(&site, &realm)
                    .map(|l| (l.user.clone(), l.pass.clone()))
            });
            then(app, found.flatten());
        }),
    );
}

/// May a browser prompt offer "Remember"?
pub fn can_remember(app: &AppHandle, private: bool) -> bool {
    !private && prefs(app).offer && !crate::webapp::active()
}

/// Save what was typed in a browser prompt (its "Remember" was ticked).
pub fn remember_prompt(app: &AppHandle, site: Site, realm: String, user: String, pass: Secret) {
    open_to_write(
        app,
        Box::new(move |app, opened| {
            let saved = match opened {
                Err(why) => Err(why.message()),
                Ok(()) => with(|v| v.save(&site, Some(&realm), &user, pass, store::now_secs()))
                    .unwrap_or_else(|| Err("the saved passwords are locked".into()))
                    .map(|_| ()),
            };
            commands::changed(app);
            if let Err(e) = saved {
                tabs::notice(app, &format!("Password not saved: {e}"));
            }
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(json: &str) -> Option<Said> {
        serde_json::from_str(json).ok()
    }

    #[test]
    fn page_messages_are_read_strictly() {
        assert!(matches!(
            said(r#"{"t":"field","token":3,"kind":"new","at":[1,2,3,4],"max":16}"#),
            Some(Said::Field {
                token: 3,
                kind: Kind::New,
                max: 16,
                ..
            })
        ));
        assert!(matches!(said(r#"{"t":"hide"}"#), Some(Said::Hide)));
        assert!(matches!(
            said(r#"{"t":"sent","user":"a","pass":"b"}"#),
            Some(Said::Sent { fresh: false, .. })
        ));
        for bad in [
            r#"{"t":"field","token":-1,"kind":"login","at":[1,2,3,4]}"#,
            r#"{"t":"field","token":1,"kind":"card","at":[1,2,3,4]}"#,
            r#"{"t":"field","token":1,"kind":"login","at":[1,2]}"#,
            r#"{"t":"open"}"#,
            "[]",
            "",
        ] {
            assert!(said(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn user_names_from_pages_are_tamed() {
        assert_eq!(cut("  me@x.example\n"), "me@x.example");
        assert_eq!(cut(&"x".repeat(5000)).len(), 200);
        assert_eq!(cut("a\u{0}b\u{7}"), "ab");
    }

    #[test]
    fn the_script_is_only_there_while_it_is_needed() {
        let p = |offer, fill| Prefs {
            offer,
            fill,
            confirm: false,
        };
        assert!(script(p(false, false)).is_empty());
        assert!(!script(p(true, false)).is_empty());
        assert!(!script(p(false, true)).is_empty());
    }
}
