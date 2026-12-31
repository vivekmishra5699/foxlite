//! A tab's list of pages while it sleeps, and giving it back.
//!
//! WebView2 can't hand out a list, nor take one. So a waking tab's new web
//! view goes through its old addresses once more: each is answered with an
//! empty page that has only the title (`requests.rs`), which takes a few
//! milliseconds and asks no site for anything. Then it loads the page it was
//! on. Nothing of this shows: until that load the tab hears nothing
//! (`nav.rs`). A page Back leads to is loaded when it does.

use std::rc::Rc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;
use url::Url;

use super::nav::{self, Nav};
use super::{after, cdp, later, view, View, Wide};
use crate::url_util;

/// Pages kept on either side of the one a tab is on. (Each takes its moment
/// when the tab wakes.)
const BEFORE: usize = 15;
const AFTER: usize = 10;

/// Longer than an empty page can take: go on without it.
const STEP: Duration = Duration::from_millis(1500);

/// What a sleeping tab keeps.
#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Kept {
    /// (address, title), the first page first.
    pages: Vec<(String, String)>,
    /// Which of them the tab is on.
    at: usize,
    /// Where that one was scrolled to.
    scroll: Option<(f64, f64)>,
}

/// The way through the old addresses.
pub struct Rebuild {
    /// All of them have an empty page to go through, but the last if that
    /// is where the tab ends up.
    steps: Vec<(String, String)>,
    next: usize,
    /// The page to end up on, and how far before the last step it is.
    page: String,
    back: usize,
    scroll: Option<(f64, f64)>,
    /// The step under way.
    load: Option<u64>,
    over: bool,
    /// The tab hasn't been on `page` yet: the empty one is only in between.
    new: bool,
}

impl Rebuild {
    fn new(kept: Kept) -> Option<Rebuild> {
        let Kept {
            mut pages,
            at,
            scroll,
        } = kept;
        let (page, _) = pages.get(at)?.clone();
        let back = pages.len() - 1 - at;
        if back == 0 {
            pages.pop();
        }
        Some(Rebuild {
            steps: pages,
            next: 0,
            page,
            back,
            scroll,
            load: None,
            over: false,
            new: false,
        })
    }

    /// The address of the step under way.
    fn here(&self) -> Option<&(String, String)> {
        self.next.checked_sub(1).and_then(|i| self.steps.get(i))
    }

    /// The load that starts is the step under way.
    pub fn starts(&mut self, url: &str, id: u64) -> bool {
        let ours = self.here().is_some_and(|(u, _)| nav::same_address(u, url));
        if ours {
            self.load = Some(id);
        }
        ours
    }

    /// Load `id` brought its page, or ended without one: is that the step
    /// under way? (Once.)
    pub fn came(&mut self, id: u64) -> bool {
        self.load.take_if(|l| *l == id).is_some()
    }

    /// Is `url` the address of the step under way?
    pub fn is_at(&self, url: &str) -> bool {
        self.load.is_none() && self.here().is_some_and(|(u, _)| nav::same_address(u, url))
    }

    /// All of them are there: the next load is the tab's page.
    pub fn is_over(&self) -> bool {
        self.over
    }

    /// The empty page for `url`.
    pub fn stand_in(&self, url: &str) -> Option<String> {
        let (_, title) = self.here().filter(|(u, _)| nav::same(u, url))?;
        let title = title
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        Some(format!("<!doctype html><title>{title}</title>"))
    }
}

/// Can this address be gone through again?
fn keeps(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

/// The pages around `at` that a tab keeps; those beside it that are its
/// very address are the same page.
fn kept(list: &[(String, String)], at: usize) -> Option<(Vec<(String, String)>, usize)> {
    let (here, _) = list.get(at).filter(|(u, _)| keeps(u))?;
    let mut pages: Vec<(String, String)> = Vec::new();
    let mut new_at = 0;
    for (i, page) in list.iter().enumerate() {
        let near = i + BEFORE >= at && i <= at + AFTER;
        if !near || !keeps(&page.0) {
            continue;
        }
        if pages.last().is_some_and(|p| p.0 == page.0) {
            if i == at {
                new_at = pages.len() - 1;
            }
            continue;
        }
        if i == at {
            new_at = pages.len();
        }
        pages.push(page.clone());
    }
    debug_assert_eq!(&pages[new_at].0, here);
    Some((pages, new_at))
}

/// What the tab in `v` is to keep, about to lose its web view.
pub fn state_of(v: &View) -> Option<Vec<u8>> {
    let (list, at) = v.nav.pages();
    let (pages, at) = kept(&list, at)?;
    let scroll = v.nav.scrolled();
    if pages.len() == 1 && scroll.is_none() {
        return None; // its address says it all
    }
    let state = serde_json::to_vec(&Kept { pages, at, scroll }).ok()?;
    (state.len() <= crate::native_page::STATE_CAP).then_some(state)
}

/// Give the new web view in `v` what the tab kept. False: it is of no use.
pub fn restore(v: &Rc<View>, state: &[u8]) -> bool {
    let kept = serde_json::from_slice::<Kept>(state).ok();
    let Some(r) = kept.and_then(Rebuild::new) else {
        return false;
    };
    crate::dbg_log!(
        "{} goes through {} pages again, for {}",
        v.label,
        r.steps.len(),
        r.page
    );
    v.nav.rebuild(r);
    // (Its page is to have the scripts of the block lists: `nav.rs`.)
    if super::adblock::loading(v) {
        let label = v.label.clone();
        super::adblock::when_loaded(Box::new(move || go_on(&label)));
    } else {
        go_on(&v.label);
    }
    true
}

/// Where the empty page is that a tab only goes through. (There is no such
/// server, and no service worker that would answer first.)
const NOWHERE: &str = "https://foxlite.invalid/";

/// Go to `url`, through an empty page (`page_scripts.rs` has why).
pub fn go_through(v: &Rc<View>, url: String) {
    v.nav.rebuild(Rebuild {
        steps: vec![(NOWHERE.into(), String::new())],
        next: 0,
        page: url,
        back: 0,
        scroll: None,
        load: None,
        over: false,
        new: true,
    });
    go_on(&v.label);
}

/// The step under way is done with: the next one. (Not from inside the event
/// that told of it.)
pub fn go_on(label: &str) {
    let label = label.to_string();
    later(move || step(&label));
}

enum Next {
    Step(usize, String),
    End(String, usize, Option<(f64, f64)>),
    New(String),
}

fn step(label: &str) {
    let Some(v) = view(label) else {
        return;
    };
    let next = v.nav.rebuilding(|r| {
        r.load = None;
        match r.steps.get(r.next) {
            Some((url, _)) => {
                r.next += 1;
                Next::Step(r.next, url.clone())
            }
            None => {
                r.over = true;
                match r.new {
                    true => Next::New(r.page.clone()),
                    false => Next::End(r.page.clone(), r.back, r.scroll),
                }
            }
        }
    });
    match next {
        None => {} // called off
        Some(Next::Step(n, url)) => {
            if let Ok(u) = Url::parse(&url).as_ref() {
                if url_util::is_internal(&url) {
                    nav::expect_app_load(label, u);
                }
            }
            let to = Wide::new(&url);
            if unsafe { v.core.Navigate(to.p()) }.is_err() {
                return go_on(label);
            }
            let label = label.to_string();
            after(STEP, move || {
                let stuck = view(&label)
                    .and_then(|v| v.nav.rebuilding(|r| r.next == n))
                    .unwrap_or_default();
                if stuck {
                    crate::dbg_log!("{label}: page {n} takes too long to go through");
                    go_on(&label);
                }
            });
        }
        Some(Next::New(page)) => {
            v.nav.is_first();
            nav::load(&v, &page, 0.0);
        }
        Some(Next::End(page, back, scroll)) => {
            v.nav.scroll_to(&page, scroll);
            end(&v, page, back);
        }
    }
}

/// All are there: go to the page the tab was on.
fn end(v: &Rc<View>, page: String, back: usize) {
    let load = |v: &Rc<View>, page: &str| {
        let app_page = Url::parse(page)
            .ok()
            .filter(|_| url_util::is_internal(page));
        if let Some(u) = app_page {
            nav::expect_app_load(&v.label, &u);
        }
        nav::comes_back(&v.label, page);
        nav::load(v, page, 0.0);
    };
    if back == 0 {
        return load(v, &page);
    }
    let label = v.label.clone();
    cdp::call(v, "Page.getNavigationHistory", json!({}), move |list| {
        let Some(v) = view(&label) else {
            return;
        };
        let entries = list.as_ref().and_then(|l| l["entries"].as_array());
        let id = entries.and_then(|e| {
            let it = e.get(e.len().checked_sub(1 + back)?)?;
            nav::same_address(it["url"].as_str()?, &page).then(|| it["id"].as_i64())?
        });
        match id {
            Some(id) => {
                nav::comes_back(&label, &page);
                let id = json!({ "entryId": id });
                cdp::tell(&v, "Page.navigateToHistoryEntry", id);
            }
            None => load(&v, &page),
        }
    });
}

/// The tab is about to be hidden, which is where it may go to sleep: ask how
/// far its page is scrolled.
pub fn note_scroll(v: &Rc<View>) {
    let (label, page) = (v.label.clone(), v.nav.page());
    if !keeps(&page) || v.private {
        return;
    }
    const ASK: &str = "return JSON.stringify([scrollX, scrollY])";
    super::world::ask(v, ASK, move |said| {
        crate::dbg_log!("{label} is hidden, scrolled to {said:?}");
        let at = said.and_then(|s| serde_json::from_str::<(f64, f64)>(&s).ok());
        if let (Some(v), Some(at)) = (view(&label), at) {
            v.nav.note_scroll(&page, at);
        }
    });
}

/// The page a woken tab was on is there (again): scroll it to where it was,
/// unless the owner has been at it by now.
pub fn scroll_back(v: &Rc<View>, (x, y): (f64, f64)) {
    if x.is_finite() && y.is_finite() {
        const GO: &str = "if (scrollX === 0 && scrollY === 0) \
             scrollTo({ left: +x, top: +y, behavior: \"instant\" }); return \"\"";
        let args = [("x", x), ("y", y)].map(|(n, v)| (n, zeroize::Zeroizing::new(v.to_string())));
        super::world::ask_with(v, GO, args.into(), |_| {});
    }
}

impl Nav {
    /// Is the tab going through its old addresses?
    pub fn is_rebuilding(&self) -> bool {
        self.rebuilding(|_| ()).is_some()
    }
}

/// Is this tab going through its old addresses?
pub fn busy(label: &str) -> bool {
    view(label).is_some_and(|v| v.nav.is_rebuilding())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(urls: &[&str]) -> Vec<(String, String)> {
        urls.iter().map(|u| (u.to_string(), "t".into())).collect()
    }

    #[test]
    fn a_tab_keeps_the_pages_around_the_one_it_is_on() {
        let l = list(&["https://a/", "https://b/", "https://c/"]);
        assert_eq!(kept(&l, 1), Some((l.clone(), 1)));
        // What can't be asked for again is left out.
        let l = list(&["about:blank", "blob:https://a/1", "https://b/", "data:,x"]);
        assert_eq!(kept(&l, 2), Some((list(&["https://b/"]), 0)));
        assert_eq!(kept(&l, 1), None);
        assert_eq!(kept(&l, 9), None);
        // One address twice in a row would replace itself.
        let l = list(&["https://a/", "https://b/", "https://b/", "https://c/"]);
        let one = list(&["https://a/", "https://b/", "https://c/"]);
        assert_eq!(kept(&l, 1), Some((one.clone(), 1)));
        assert_eq!(kept(&l, 2), Some((one.clone(), 1)));
        assert_eq!(kept(&l, 3), Some((one, 2)));
        // Not endlessly many.
        let many: Vec<_> = (0..100)
            .map(|i| (format!("https://a/{i}"), "".into()))
            .collect();
        let (pages, at) = kept(&many, 50).unwrap();
        assert_eq!((pages.len(), at), (BEFORE + AFTER + 1, BEFORE));
        assert_eq!(pages[at].0, "https://a/50");
    }

    #[test]
    fn the_way_through_ends_where_the_tab_was() {
        let kept = |at| Kept {
            pages: list(&["https://a/", "https://b/", "https://c/"]),
            at,
            scroll: None,
        };
        // On the last page: that one is loaded, not gone through.
        let mut r = Rebuild::new(kept(2)).unwrap();
        assert_eq!(
            (r.steps.len(), r.back, r.page.as_str()),
            (2, 0, "https://c/")
        );
        assert!(!r.starts("https://a/", 1), "no step is under way");
        r.next = 1;
        assert!(r.is_at("https://a/") && r.starts("https://a/", 1));
        assert!(!r.is_at("https://a/"), "its page is yet to come");
        assert!(!r.came(2) && r.came(1) && !r.came(1));
        assert!(!r.starts("https://elsewhere/", 2));
        assert!(r.stand_in("https://a/").is_some() && r.stand_in("https://b/").is_none());
        // Pages after it: all of them, then back.
        let r = Rebuild::new(kept(0)).unwrap();
        assert_eq!(
            (r.steps.len(), r.back, r.page.as_str()),
            (3, 2, "https://a/")
        );
        assert!(Rebuild::new(kept(3)).is_none());
    }

    #[test]
    fn a_title_stays_a_title() {
        let mut r = Rebuild::new(Kept {
            pages: vec![
                ("https://a/".into(), "</title><script>&".into()),
                ("https://b/".into(), String::new()),
            ],
            at: 1,
            scroll: Some((0.0, 9.0)),
        })
        .unwrap();
        r.next = 1;
        assert_eq!(
            r.stand_in("https://a/").unwrap(),
            "<!doctype html><title>&lt;/title&gt;&lt;script&gt;&amp;</title>"
        );
    }
}
