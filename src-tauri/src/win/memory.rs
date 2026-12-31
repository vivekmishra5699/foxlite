//! Less memory for pages nobody looks at: a tab behind others, or anything in
//! a minimised window, is told so after a moment, and Chromium then drops what
//! it can make again (decoded pictures, caches, garbage of scripts). The page
//! itself goes on running; it is told the opposite before it shows again.
//!
//! After some minutes a tab stands still: its scripts and timers stop, so it
//! can't fill the memory again that it gave back. WebView2 wakes it when it
//! shows, as it was, without loading. (Tabs left alone for longer go to sleep
//! altogether: `tabs::discard_idle`.)
//!
//! And a page needs far more to load than to be there. Chromium keeps all of
//! it for as long as the PC has plenty: a video page 700 MB, of which it
//! touches 250 while it plays. So once a page has settled, its garbage is
//! collected and what is left is handed back to Windows, which returns what is
//! used at the first touch and has the rest for other programs. The same goes
//! for all of Foxlite when someone pauses, to read or to do something else.
//! Once in each pause: doing it over and over would only make work.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager, Webview};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2_19, ICoreWebView2_3, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
};
use webview2_com::TrySuspendCompletedHandler;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

use super::{after, post, view, views, with, View};

/// Someone going back and forth between two tabs shouldn't notice.
const A_MOMENT: Duration = Duration::from_secs(8);

/// A tab nobody has looked at for so long stands still.
const STILL: Duration = Duration::from_secs(5 * 60);

/// The PC is short of memory: this much of it is taken, in percent.
const SHORT: u32 = 85;

/// So many tabs behind others stay ready for longer; the ones used before
/// them go to sleep after `SOON` minutes.
const READY: usize = 6;
const SOON: u64 = 10;

/// What a view was told.
#[derive(Default)]
pub struct Told {
    low: Cell<bool>,
    /// It is looked at again in `A_MOMENT`.
    soon: Cell<bool>,
    /// It stands still.
    still: Cell<bool>,
    /// How many pages it has loaded.
    loads: Cell<u32>,
    /// When it was tidied up last, and what it had committed then.
    tidied: Cell<Option<(Instant, u64)>>,
}

/// Someone sees or hears it, or an agent works in it.
fn needed(v: &View) -> bool {
    v.is_shown() || v.nav.audible() || super::agent::working(&v.label)
}

fn tell(v: &View, low: bool) {
    if v.memory.low.get() == low {
        return;
    }
    let Some(core) = v.as_::<ICoreWebView2_19>() else {
        return;
    };
    let level = if low {
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
    } else {
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
    };
    if unsafe { core.SetMemoryUsageTargetLevel(level) }.is_ok() {
        v.memory.low.set(low);
    }
}

/// Something about `v` has changed that may matter here.
pub fn check(v: &Rc<View>) {
    if needed(v) {
        tell(v, false);
        wake(v);
        return;
    }
    if !v.memory.low.get() && !v.memory.soon.replace(true) {
        let label = v.label.clone();
        after(A_MOMENT, move || {
            // (Closed meanwhile, or another by its name.)
            if let Some(v) = view(&label) {
                v.memory.soon.set(false);
                let low = !needed(&v);
                tell(&v, low);
                if low {
                    // (It drops what it can first.)
                    after(DROPPED, move || give_back_if(label, |v| v.memory.low.get()));
                }
            }
        });
    }
}

// ---- standing still ----------------------------------------------------------------

/// How long until a tab stands still. (A test can't wait that long.)
fn patience() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(s) = std::env::var("FOXLITE_STILL_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
    {
        return Duration::from_secs(s);
    }
    STILL
}

/// Every half minute: the tabs that were left alone for long enough stand
/// still, unless they have something left to do.
pub fn still_the_idle(app: &AppHandle) {
    still_those_idle_for(app, patience());
}

pub fn still_those_idle_for(app: &AppHandle, patience: Duration) {
    for label in may_stand_still(app) {
        let idle = crate::state::lock(app)
            .all_tabs()
            .find(|t| t.label() == label)
            .and_then(|t| t.last_active)
            .is_some_and(|last| last.elapsed() >= patience);
        let v = view(&label).filter(|v| idle && !v.memory.still.get() && !busy(v));
        let (Some(_), Some(webview)) = (v, app.get_webview(&label)) else {
            continue;
        };
        // What is typed would stay in it; a file it was given may still be on
        // its way, though.
        let app = app.clone();
        let done = move |unsent: bool| {
            if !unsent {
                post(move || {
                    let still = may_stand_still(&app).contains(&label);
                    if let Some(v) = view(&label).filter(|v| still && !busy(v)) {
                        stand_still(&v);
                    }
                });
            }
        };
        crate::page_world::unsent(&webview, Box::new(done));
    }
}

/// The tabs behind others that may, for all Foxlite knows of them. Not a
/// pinned one: that is how one keeps a chat going. Not an installed app, and
/// nothing at all if tabs aren't to sleep: whoever set that wants them to go on.
fn may_stand_still(app: &AppHandle) -> Vec<String> {
    let never = crate::store::lock(app).settings.discard_after_min == 0;
    if never || crate::webapp::active() {
        return Vec::new();
    }
    let state = crate::state::lock(app);
    let may = |t: &&crate::state::Tab| {
        !state.is_shown(t.id)
            && !t.discarded
            && !t.pinned
            && t.agent.is_none()
            && !crate::url_util::is_internal(&t.url)
    };
    state.all_tabs().filter(may).map(|t| t.label()).collect()
}

/// Something goes on in it that someone waits for, or that others need: it
/// loads or plays, is in a call, saves a file, or a pop-up is open (a sign-in
/// answers to the page it came from).
fn busy(v: &View) -> bool {
    needed(v)
        || v.nav.is_loading()
        || super::permissions::capturing(&v.label)
        || super::downloads::downloading(&v.label)
        || super::tools::shown(&v.label)
        || views().iter().any(|v| v.kind == super::Kind::Popup)
}

fn stand_still(v: &View) {
    let Some(core) = v.as_::<ICoreWebView2_3>() else {
        return;
    };
    let label = v.label.clone();
    let done = TrySuspendCompletedHandler::create(Box::new(move |result, yes| {
        crate::dbg_log!("{label} stands still: {yes} {result:?}");
        if yes {
            let label = label.clone();
            after(DROPPED, move || {
                give_back_if(label, |v| v.memory.still.get())
            });
        } else if let Some(v) = view(&label) {
            v.memory.still.set(false);
        }
        Ok(())
    }));
    // (From now on: what is asked of it meanwhile has to wake it.)
    if unsafe { core.TrySuspend(&done) }.is_ok() {
        v.memory.still.set(true);
    }
}

/// It is needed again, or Foxlite wants something of the page itself, which
/// has to run for that. (In the back it stands still again after a while.)
pub fn wake(v: &View) {
    if !v.memory.still.replace(false) {
        return;
    }
    if let Some(core) = v.as_::<ICoreWebView2_3>() {
        let _ = unsafe { core.Resume() };
    }
}

/// Does it stand still? (For the self-test.)
#[cfg(debug_assertions)]
pub fn is_still(label: &str) -> bool {
    let core = view(label).and_then(|v| v.as_::<ICoreWebView2_3>());
    core.is_some_and(|core| super::flag(|p| unsafe { core.IsSuspended(p) }))
}

/// `layout` shows or hides this view.
pub fn shown_or_hidden(webview: &Webview) {
    with(webview, check);
}

/// What WebView2 says it was told (for the self-test).
#[cfg(debug_assertions)]
pub fn is_low(label: &str) -> Option<bool> {
    let core = view(label)?.as_::<ICoreWebView2_19>()?;
    let mut level = COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL;
    unsafe { core.MemoryUsageTargetLevel(&mut level) }.ok()?;
    Some(level == COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW)
}

// ---- what was only needed for a while ----------------------------------------------

/// How long a page goes on building itself after it has loaded.
const SETTLED: Duration = Duration::from_secs(8);

/// How long a page takes to drop what it was told to.
const DROPPED: Duration = Duration::from_secs(2);

/// Not while someone types or scrolls: this long after they last did…
const AT_REST: Duration = Duration::from_millis(1200);
/// …or after so many looks, a second apart.
const LOOKS: u32 = 60;

/// Nobody typed, clicked or scrolled in Foxlite for so long.
const UNUSED: Duration = Duration::from_secs(30);

/// A page that went on growing (videos one after another, a feed without an
/// end) is tidied up again: when it has so many bytes more, and a third more,
/// than the last time, and not all the time.
const GROWN: u64 = 100 << 20;
const AGAIN: Duration = Duration::from_secs(3 * 60);

/// `v` has loaded a page.
pub fn loaded(v: &Rc<View>) {
    let load = v.memory.loads.get().wrapping_add(1);
    v.memory.loads.set(load);
    let label = v.label.clone();
    after(SETTLED, move || tidy_at_rest(label, load, LOOKS));
}

fn tidy_at_rest(label: String, load: u32, looks: u32) {
    // (Closed, on its way elsewhere, or in the back, where it was told to
    // save memory anyway.)
    let Some(v) = view(&label).filter(|v| v.memory.loads.get() == load) else {
        return;
    };
    if !v.is_shown() || v.nav.is_loading() {
        return;
    }
    if looks > 0 && super::system::since_input() < AT_REST {
        after(Duration::from_secs(1), move || {
            tidy_at_rest(label, load, looks - 1);
        });
        return;
    }
    tidy(&v);
}

fn tidy(v: &Rc<View>) {
    v.memory.tidied.set(Some((Instant::now(), u64::MAX)));
    let label = v.label.clone();
    // 20 ms for a news site.
    let garbage = "HeapProfiler.collectGarbage";
    super::cdp::call(v, garbage, serde_json::json!({}), move |_| {
        after(DROPPED, move || {
            if let Some(v) = view(&label) {
                let committed = committed(&v);
                v.memory.tidied.set(Some((Instant::now(), committed)));
            }
            give_back(vec![label]);
        });
    });
}

fn committed(v: &View) -> u64 {
    let its = super::native::frame_processes(&v.label);
    its.into_iter()
        .filter_map(super::system::committed)
        .sum::<u64>()
}

/// …unless someone came back to it.
fn give_back_if(label: String, unused: impl Fn(&View) -> bool) {
    if view(&label).is_some_and(|v| unused(&v)) {
        give_back(vec![label]);
    }
}

/// What the processes of these tabs don't use goes back to Windows. With one
/// that shows, so does that of the processes all tabs have in common.
fn give_back(labels: Vec<String>) {
    super::system::page_processes();
    // (WebView2 takes a moment to say which there are.)
    after(Duration::from_millis(400), move || {
        let shown = |label: &String| view(label).is_some_and(|v| v.is_shown());
        let front = labels.iter().any(shown);
        let all = super::native::engine();
        let mut which = theirs(&all, &labels, front, shown);
        if front {
            which.push(super::system::own_pid());
        }
        hand_over(which);
    });
}

/// Of `all` (each process and the tabs in it): those with one of `labels` in
/// them. In the `front`, those without a tab as well; behind it, none that
/// has another in it that someone looks at.
fn theirs(
    all: &[(i32, Vec<String>)],
    labels: &[String],
    front: bool,
    shown: impl Fn(&String) -> bool,
) -> Vec<i32> {
    let its = |tabs: &[String]| {
        let one = tabs.iter().any(|t| labels.contains(t));
        let other = tabs.iter().any(|t| !labels.contains(t) && shown(t));
        if front {
            one || tabs.is_empty()
        } else {
            one && !other
        }
    };
    let which = all.iter().filter(|(_, tabs)| its(tabs));
    which.map(|(pid, _)| *pid).collect()
}

fn hand_over(which: Vec<i32>) {
    if which.is_empty() {
        return;
    }
    crate::dbg_log!("memory of {which:?} is handed back");
    #[cfg(debug_assertions)]
    HANDED_OVER.with(|h| h.borrow_mut().extend(&which));
    // (A process waits while it is done, and so would the window.)
    tauri::async_runtime::spawn_blocking(move || {
        which.into_iter().for_each(super::system::empty_working_set);
    });
}

#[cfg(debug_assertions)]
thread_local! {
    /// The processes this was ever done for (for the self-test).
    pub static HANDED_OVER: std::cell::RefCell<Vec<i32>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// When Foxlite was used last, and whether its memory went back since.
type Use = (Instant, bool);

thread_local! {
    static USED: Cell<Option<Use>> = const { Cell::new(None) };
}

/// Every half minute: is there something to give back?
pub fn give_back_the_unused() {
    let now = Instant::now();
    // (Keys and clicks are ours while a window of ours is in front.)
    let front = super::system::in_front();
    let input = front.then(|| now.checked_sub(super::system::since_input()));
    let (seen, due) = pause(now, USED.with(Cell::get), input.flatten());
    USED.with(|u| u.set(Some(seen)));
    if due {
        super::system::page_processes();
        after(Duration::from_millis(400), || {
            let all = super::native::engine_processes().into_iter();
            hand_over(all.chain([super::system::own_pid()]).collect());
        });
    } else if front {
        grown();
    }
}

/// `input`: when Foxlite got a key or a click last, if that is known. Is this
/// a pause in which its memory is to go back? (Once in each.)
fn pause(now: Instant, seen: Option<Use>, input: Option<Instant>) -> (Use, bool) {
    let (before, done) = seen.unwrap_or((now, false));
    let last = input.map_or(before, |i| i.max(before));
    // (The same moment, asked for twice, may be some milliseconds apart.)
    let done = done && last.duration_since(before) < Duration::from_secs(1);
    let due = !done && now.duration_since(last) >= UNUSED;
    ((last, done || due), due)
}

fn grown() {
    super::system::page_processes();
    for v in views().into_iter().filter(|v| v.is_shown()) {
        let Some((when, before)) = v.memory.tidied.get() else {
            continue;
        };
        if when.elapsed() >= AGAIN && has_grown(before, committed(&v)) {
            tidy_at_rest(v.label.clone(), v.memory.loads.get(), LOOKS / 3);
        }
    }
}

fn has_grown(before: u64, now: u64) -> bool {
    now > before.saturating_add(GROWN.max(before / 3))
}

/// After how many minutes a tab goes to sleep that `newer` others behind the
/// front one were used after: sooner than Settings says if they are many, or
/// while the PC is short of memory.
pub fn sleep_after(minutes: u64, newer: usize) -> u64 {
    sleep_after_if(minutes, newer, is_short())
}

fn sleep_after_if(minutes: u64, newer: usize, short: bool) -> u64 {
    if short {
        minutes.min(5)
    } else if newer >= READY {
        minutes.min(SOON)
    } else {
        minutes
    }
}

fn is_short() -> bool {
    let mut now = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    let known = unsafe { GlobalMemoryStatusEx(&mut now) }.is_ok();
    known && now.dwMemoryLoad >= SHORT
}

/// A window was minimised or is back.
pub fn check_all() {
    for v in views() {
        check(&v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_nobody_looks_at_is_handed_back() {
        let s = |l: &str| l.to_string();
        let all = [
            (1, vec![]),               // the browser's own
            (2, vec![s("a")]),         // a tab
            (3, vec![s("b"), s("c")]), // two of one site
            (4, vec![s("a"), s("c")]), // a frame that two pages have
        ];
        let of = |labels: &[&str], front, seen: &'static str| {
            let labels: Vec<String> = labels.iter().map(|l| s(l)).collect();
            theirs(&all, &labels, front, |l| l == seen)
        };
        // "a" is in front, and has loaded.
        assert_eq!(of(&["a"], true, "a"), [1, 2, 4]);
        // "c" goes to the back: its frame is the front tab's, too.
        assert_eq!(of(&["c"], false, "a"), [3]);
        assert_eq!(of(&["b"], false, "c"), [0; 0]);
        // Two of one site, side by side.
        assert_eq!(of(&["b"], true, "c"), [1, 3]);
    }

    #[test]
    fn what_is_handed_back_is_out_of_the_ram_until_it_is_used() {
        use crate::win::system::{empty_working_set, own_pid, phys_footprint};
        const MB: u64 = 1 << 20;
        let much: Vec<u8> = (0..64 * MB).map(|i| i as u8).collect();
        let before = phys_footprint(own_pid()).unwrap();
        empty_working_set(own_pid());
        let after = phys_footprint(own_pid()).unwrap();
        assert!(after + 48 * MB < before, "{before} {after}");

        assert_eq!(much[300], 44);
    }

    #[test]
    fn memory_goes_back_once_in_each_pause() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        // Used until 10 s: once, not before half a minute is over.
        let (seen, due) = pause(at(10), None, Some(at(0)));
        assert!(!due);
        let (seen, due) = pause(at(41), Some(seen), Some(at(10)));
        assert!(due);
        let (seen, due) = pause(at(71), Some(seen), Some(at(10)));
        assert!(!due);
        // Used again at 80 s, then another program is in front.
        let (seen, due) = pause(at(101), Some(seen), Some(at(80)));
        assert!(!due);
        let (seen, due) = pause(at(131), Some(seen), None);
        assert!(due);
        let (_, due) = pause(at(500), Some(seen), None);
        assert!(!due);
    }

    #[test]
    fn a_page_is_tidied_again_when_it_has_grown() {
        const MB: u64 = 1 << 20;
        assert!(!has_grown(100 * MB, 190 * MB));
        assert!(has_grown(100 * MB, 210 * MB));
        // A big one has to grow by more.
        assert!(!has_grown(600 * MB, 750 * MB));
        assert!(has_grown(600 * MB, 810 * MB));
        // Not known yet.
        assert!(!has_grown(u64::MAX, 5000 * MB));
    }

    #[test]
    fn tabs_sleep_sooner_when_there_are_many_or_memory_is_short() {
        // The tabs used last keep to the setting, those before them don't.
        assert_eq!(sleep_after_if(30, 0, false), 30);
        assert_eq!(sleep_after_if(30, READY - 1, false), 30);
        assert_eq!(sleep_after_if(30, READY, false), SOON);
        // Short of memory, all of them go sooner.
        assert_eq!(sleep_after_if(30, 0, true), 5);
        assert_eq!(sleep_after_if(60, READY, true), 5);
        // Never later than the setting says.
        assert_eq!(sleep_after_if(1, READY, false), 1);
        assert_eq!(sleep_after_if(1, 0, true), 1);
    }
}
