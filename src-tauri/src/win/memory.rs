//! Less memory for pages nobody looks at: a tab behind others, or anything in
//! a minimised window, is told so after a moment, and Chromium then drops what
//! it can make again (decoded pictures, caches, garbage of scripts). The page
//! itself goes on running; it is told the opposite before it shows again.
//! (Tabs left alone for longer go to sleep altogether: `tabs::discard_idle`.)

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use tauri::Webview;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

use super::{after, view, views, with, View};

/// Someone going back and forth between two tabs shouldn't notice.
const A_MOMENT: Duration = Duration::from_secs(8);

/// The PC is short of memory: this much of it is taken, in percent.
const SHORT: u32 = 85;

/// What a view was told.
#[derive(Default)]
pub struct Told {
    low: Cell<bool>,
    /// It is looked at again in `A_MOMENT`.
    soon: Cell<bool>,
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
    } else if !v.memory.low.get() && !v.memory.soon.replace(true) {
        let label = v.label.clone();
        after(A_MOMENT, move || {
            // (Closed meanwhile, or another by its name.)
            if let Some(v) = view(&label) {
                v.memory.soon.set(false);
                tell(&v, !needed(&v));
            }
        });
    }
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

/// After how many minutes idle tabs go to sleep: sooner than Settings says
/// while the PC is short of memory.
pub fn sleep_after(minutes: u64) -> u64 {
    let mut now = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    let known = unsafe { GlobalMemoryStatusEx(&mut now) }.is_ok();
    if known && now.dwMemoryLoad >= SHORT {
        minutes.min(5)
    } else {
        minutes
    }
}

/// A window was minimised or is back.
pub fn check_all() {
    for v in views() {
        check(&v);
    }
}
