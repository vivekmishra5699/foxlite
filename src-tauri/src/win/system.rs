//! What Windows is set to, its clipboard, and how much memory pages use.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use webview2_com::GetProcessExtendedInfosCompletedHandler;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::core::Interface;
use windows::Win32::Foundation::{
    CloseHandle, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, RECT, WPARAM,
};
use windows::Win32::Globalization::{
    GetLocaleInfoEx, GetUserPreferredUILanguages, LOCALE_ITIME, LOCALE_RETURN_NUMBER,
    MUI_LANGUAGE_NAME,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::System::ProcessStatus::{
    EmptyWorkingSet, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::System::Threading::{
    GetCurrentThread, OpenProcess, SetThreadPriority, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SET_QUOTA, THREAD_MODE_BACKGROUND_BEGIN,
};

use super::{flag, native, value, view, Wide};

// ---- settings -----------------------------------------------------------------------

/// A number of the owner's in the registry.
pub fn number(key: &str, name: &str) -> Option<u32> {
    let mut v = 0u32;
    let mut size = 4u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            Wide::new(key).p(),
            Wide::new(name).p(),
            RRF_RT_REG_DWORD,
            None,
            Some(std::ptr::from_mut(&mut v).cast()),
            Some(&mut size),
        )
    };
    r.is_ok().then_some(v)
}

/// Bring a window to the front. When Windows won't have it (another program
/// is being used) its taskbar button asks for attention instead.
pub fn to_front(hwnd: HWND) {
    use windows::Win32::UI::Input::KeyboardAndMouse::SetActiveWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        FlashWindowEx, IsIconic, SetForegroundWindow, ShowWindow, FLASHWINFO, FLASHW_TIMERNOFG,
        FLASHW_TRAY, SW_RESTORE,
    };
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        if SetForegroundWindow(hwnd).as_bool() {
            return;
        }
        // In front among Foxlite's own, at least.
        let _ = SetActiveWindow(hwnd);
        let _ = FlashWindowEx(&FLASHWINFO {
            cbSize: size_of::<FLASHWINFO>() as u32,
            hwnd,
            dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
            uCount: 3,
            dwTimeout: 0,
        });
    }
}

const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

pub fn system_dark() -> bool {
    number(PERSONALIZE, "AppsUseLightTheme") == Some(0)
}

pub fn system_reduce_transparency() -> bool {
    number(PERSONALIZE, "EnableTransparency") == Some(0)
}

/// Does this PC show 13:00 or 1 PM?
pub fn hour24() -> Option<bool> {
    let mut buf = [0u16; 2];
    let n = unsafe { GetLocaleInfoEx(None, LOCALE_ITIME | LOCALE_RETURN_NUMBER, Some(&mut buf)) };
    (n > 0).then_some(buf[0] == 1)
}

/// The owner's first language ("de-DE").
pub fn language() -> String {
    let (mut count, mut len) = (0u32, 0u32);
    unsafe {
        let _ = GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, None, &mut len);
        let mut buf = vec![0u16; len as usize];
        let list = windows::core::PWSTR(buf.as_mut_ptr());
        let r = GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, Some(list), &mut len);
        let first = buf.split(|c| *c == 0).next().unwrap_or_default();
        if r.is_ok() && !first.is_empty() {
            return String::from_utf16_lossy(first);
        }
    }
    "en".into()
}

/// This thread works behind everything else.
pub fn low_priority() {
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
}

/// A drag that just ended without a target: was it called off (Esc), not
/// dropped? A drop is a mouse button let go.
pub fn drag_cancelled() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON};
    let down = |k: u16| unsafe { GetAsyncKeyState(i32::from(k)) } < 0;
    down(VK_LBUTTON.0) || down(VK_ESCAPE.0)
}

// ---- clipboard -------------------------------------------------------------------------

const CF_UNICODETEXT: u32 = 13;

/// The clipboard, open. (Another program may have it for a moment.)
struct Clipboard;

impl Clipboard {
    fn open() -> Option<Clipboard> {
        for i in 0..10 {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(10));
            }
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Some(Clipboard);
            }
        }
        None
    }

    unsafe fn put(&self, format: u32, bytes: &[u8]) -> bool {
        let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, bytes.len()) else {
            return false;
        };
        let p = GlobalLock(memory).cast::<u8>();
        if p.is_null() {
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(memory);
        // (Windows owns it from now on, unless it didn't take it.)
        let taken = SetClipboardData(format, Some(HANDLE(memory.0))).is_ok();
        if !taken {
            let _ = GlobalFree(Some(memory));
        }
        taken
    }

    unsafe fn put_text(&self, text: &str) -> bool {
        let units: Vec<u8> = text
            .encode_utf16()
            .chain(Some(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        self.put(CF_UNICODETEXT, &units)
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

pub fn clipboard_text() -> Option<String> {
    let _open = Clipboard::open()?;
    unsafe {
        let data = GetClipboardData(CF_UNICODETEXT).ok()?;
        let memory = HGLOBAL(data.0);
        let p = GlobalLock(memory).cast::<u16>();
        if p.is_null() {
            return None;
        }
        let units = std::slice::from_raw_parts(p, GlobalSize(memory) / 2);
        let text = units.split(|c| *c == 0).next().unwrap_or_default();
        let text = String::from_utf16_lossy(text);
        let _ = GlobalUnlock(memory);
        Some(text)
    }
}

pub fn set_clipboard_text(text: &str) -> bool {
    let Some(open) = Clipboard::open() else {
        return false;
    };
    unsafe { EmptyClipboard().is_ok() && open.put_text(text) }
}

/// Put a password there, marked so that the clipboard's history and the
/// owner's other devices don't get it. Returns what `clear_clipboard` needs.
pub fn copy_secret(text: &str) -> Option<isize> {
    let open = Clipboard::open()?;
    unsafe {
        EmptyClipboard().ok()?;
        if !open.put_text(text) {
            return None;
        }
        for name in [
            "ExcludeClipboardContentFromMonitorProcessing",
            "CanIncludeInClipboardHistory",
            "CanUploadToCloudClipboard",
        ] {
            let format = RegisterClipboardFormatW(Wide::new(name).p());
            if format != 0 {
                open.put(format, &0u32.to_le_bytes());
            }
        }
    }
    drop(open);
    Some(unsafe { GetClipboardSequenceNumber() } as isize)
}

/// Empty it if it still holds what `copy_secret` put there.
pub fn clear_clipboard(count: isize) {
    if unsafe { GetClipboardSequenceNumber() } as isize == count {
        if let Some(_open) = Clipboard::open() {
            let _ = unsafe { EmptyClipboard() };
        }
    }
}

// ---- memory --------------------------------------------------------------------------------

pub fn own_pid() -> i32 {
    std::process::id() as i32
}

/// What a process has to itself in memory, as Task Manager counts it.
pub fn phys_footprint(pid: i32) -> Option<u64> {
    counters(pid).map(|m| match m.PrivateWorkingSetSize {
        0 => m.PrivateUsage as u64,
        n => n as u64,
    })
}

/// …and with what Windows has moved out of the RAM.
pub fn committed(pid: i32) -> Option<u64> {
    counters(pid).map(|m| m.PrivateUsage as u64)
}

fn counters(pid: i32) -> Option<PROCESS_MEMORY_COUNTERS_EX2> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid as u32).ok()?;
        let mut m = PROCESS_MEMORY_COUNTERS_EX2::default();
        let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
        let r = GetProcessMemoryInfo(
            process,
            std::ptr::from_mut(&mut m).cast::<PROCESS_MEMORY_COUNTERS>(),
            size,
        );
        let _ = CloseHandle(process);
        r.ok()?;
        Some(m)
    }
}

/// All that `pid` has in the RAM goes back to Windows, which returns each page
/// of it when it is used.
pub fn empty_working_set(pid: i32) {
    unsafe {
        let how = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA;
        if let Ok(process) = OpenProcess(how, false, pid as u32) {
            let _ = EmptyWorkingSet(process);
            let _ = CloseHandle(process);
        }
    }
}

/// How long ago someone last used the keyboard or the mouse, in any program.
pub fn since_input() -> Duration {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut last = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetLastInputInfo(&mut last) }.as_bool() {
        return Duration::MAX;
    }
    let ago = unsafe { GetTickCount() }.wrapping_sub(last.dwTime);
    Duration::from_millis(ago.into())
}

/// Is the window in front one of Foxlite's?
pub fn in_front() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
    pid == std::process::id()
}

thread_local! {
    static ASKED: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// How many times WebView2 has said which processes there are.
static ANSWERS: AtomicUsize = AtomicUsize::new(0);

/// From another thread than the main one: ask, and give the answer a moment.
pub fn learn_processes() {
    let before = ANSWERS.load(Ordering::SeqCst);
    super::post(page_processes);
    for _ in 0..20 {
        if ANSWERS.load(Ordering::SeqCst) != before {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Learn which process runs which tab. WebView2 says so with a delay: the
/// answer is there for the next question.
pub fn page_processes() {
    const FRESH: Duration = Duration::from_millis(900);
    if ASKED.with(|a| a.get().is_some_and(|t| t.elapsed() < FRESH)) {
        return;
    }
    ASKED.with(|a| a.set(Some(Instant::now())));
    // One question per browser process; each knows only its own profile's.
    let mut asked: Vec<u32> = Vec::new();
    let found = std::rc::Rc::new(std::cell::RefCell::new(Processes::default()));
    for v in super::views() {
        let browser = value(|p| unsafe { v.core.BrowserProcessId(p) });
        if asked.contains(&browser) {
            continue;
        }
        let Ok(env) = v.env.cast::<ICoreWebView2Environment13>() else {
            return;
        };
        asked.push(browser);
        let found = found.clone();
        let handler = GetProcessExtendedInfosCompletedHandler::create(Box::new(move |_, list| {
            if let Some(list) = list {
                unsafe { read(&list, browser, &mut found.borrow_mut()) };
                let f = found.borrow();
                native::note_processes(f.pages.clone(), f.all.clone());
            }
            ANSWERS.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }));
        let _ = unsafe { env.GetProcessExtendedInfos(&handler) };
    }
}

#[derive(Default)]
struct Processes {
    /// Tab → where its page runs.
    pages: HashMap<String, i32>,
    /// Every one → the tabs with a frame in it.
    all: HashMap<i32, Vec<String>>,
}

/// The number of the page `frame` is in: its outermost frame's.
unsafe fn page_of(frame: ICoreWebView2FrameInfo2) -> u32 {
    let mut frame = frame;
    // (Frames don't nest deeper than that; a loop would be WebView2's bug.)
    for _ in 0..64 {
        let outer = frame.ParentFrameInfo();
        match outer.and_then(|f| f.cast::<ICoreWebView2FrameInfo2>()) {
            Ok(f) => frame = f,
            Err(_) => break,
        }
    }
    value(|p| frame.FrameId(p))
}

unsafe fn read(
    list: &ICoreWebView2ProcessExtendedInfoCollection,
    browser: u32,
    found: &mut Processes,
) {
    // The main frame's number → the tab.
    let tabs: HashMap<u32, String> = super::views()
        .iter()
        .filter(|v| value(|p| v.core.BrowserProcessId(p)) == browser)
        .filter_map(|v| {
            let core = v.as_::<ICoreWebView2_20>()?;
            Some((value(|p| core.FrameId(p)), v.label.clone()))
        })
        .collect();
    for i in 0..value(|p| list.Count(p)) {
        let Ok(info) = list.GetValueAtIndex(i) else {
            continue;
        };
        let (Ok(process), Ok(frames)) = (info.ProcessInfo(), info.AssociatedFrameInfos()) else {
            continue;
        };
        let pid = value(|p| process.ProcessId(p));
        let its = found.all.entry(pid).or_default();
        let Ok(it) = frames.GetIterator() else {
            continue;
        };
        while flag(|p| it.HasCurrent(p)) {
            let frame = it
                .GetCurrent()
                .and_then(|f| f.cast::<ICoreWebView2FrameInfo2>());
            if let Ok(f) = frame {
                if let Some(label) = tabs.get(&value(|p| f.FrameId(p))) {
                    found.pages.insert(label.clone(), pid);
                }
                if let Some(label) = tabs.get(&page_of(f)) {
                    if !its.contains(label) {
                        its.push(label.clone());
                    }
                }
            }
            if !flag(|p| it.MoveNext(p)) {
                break;
            }
        }
    }
    found.pages.retain(|label, _| view(label).is_some());
}

/// Windows 11 or later (it rounds windows).
pub fn windows_11() -> bool {
    use windows::Win32::System::SystemInformation::{
        VerSetConditionMask, VerifyVersionInfoW, OSVERSIONINFOEXW, VER_BUILDNUMBER,
    };
    thread_local! {
        static IS: bool = unsafe {
            const AT_LEAST: u8 = 3; // VER_GREATER_EQUAL
            let mut want = OSVERSIONINFOEXW {
                dwOSVersionInfoSize: size_of::<OSVERSIONINFOEXW>() as u32,
                dwBuildNumber: 22000,
                ..Default::default()
            };
            let how = VerSetConditionMask(0, VER_BUILDNUMBER, AT_LEAST);
            VerifyVersionInfoW(&mut want, VER_BUILDNUMBER, how).is_ok()
        };
    }
    IS.with(|is| *is)
}

/// Colour the title bar of `window` like the frame below it.
pub fn paint_title_bar(window: HWND, (r, g, b): (u8, u8, u8), dark: bool) {
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    };
    let colour = u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16;
    let dark = i32::from(dark);
    unsafe {
        let _ = DwmSetWindowAttribute(
            window,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            std::ptr::from_ref(&dark).cast(),
            4,
        );
        let coloured = DwmSetWindowAttribute(
            window,
            DWMWA_CAPTION_COLOR,
            std::ptr::from_ref(&colour).cast(),
            4,
        );
        if coloured.is_err() {
            // Windows 10: the title bar is just dark or light, and that only
            // once it is drawn again.
            use windows::Win32::UI::WindowsAndMessaging::{
                DefWindowProcW, GetForegroundWindow, WM_NCACTIVATE,
            };
            let active = GetForegroundWindow() == window;
            for on in [!active, active] {
                DefWindowProcW(window, WM_NCACTIVATE, WPARAM(usize::from(on)), LPARAM(0));
            }
        }
    }
}

/// Is `window` minimised; is it maximised? (The window library knows only a
/// moment after it has told us that the window moved.)
pub fn shown_as(window: HWND) -> (bool, bool) {
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsZoomed};
    unsafe { (IsIconic(window).as_bool(), IsZoomed(window).as_bool()) }
}

/// What the taskbar leaves of the screen `window` is on.
fn work_area(window: HWND) -> Option<RECT> {
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    let mut screen = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        GetMonitorInfoW(monitor, &mut screen).as_bool()
    }
    .then_some(screen.rcWork)
}

/// Can something in `window` be given the keyboard? (Not while it is
/// minimised, or a dialog of its own is in front of it.)
pub fn takes_keyboard(window: &tauri::Window) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    window
        .hwnd()
        .is_ok_and(|w| !shown_as(w).0 && unsafe { IsWindowEnabled(w) }.as_bool())
}

/// The size inside of `window`, which is minimised, once it is back.
pub fn size_when_back(window: HWND) -> Option<(u32, u32)> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowPlacement, WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED,
    };
    let mut place = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(window, &mut place) }.ok()?;
    let mut border = super::frame::borders(window);
    let ours = super::frame::is_ours(window);
    let (w, h) = if place.flags.contains(WPF_RESTORETOMAXIMIZED) {
        // (Its other three borders are off the screen then.)
        let room = work_area(window)?;
        let title = if ours { 0 } else { -border.top - border.bottom };
        (room.right - room.left, room.bottom - room.top - title)
    } else {
        let at = place.rcNormalPosition;
        if ours {
            border.top = 0;
        }
        (
            at.right - at.left - (border.right - border.left),
            at.bottom - at.top - (border.bottom - border.top),
        )
    };
    (w > 0 && h > 0).then_some((w as u32, h as u32))
}

/// A window larger than its screen (a small one, or a large scale) is made
/// to fit.
pub fn fit_on_screen(window: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, IsZoomed, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
    };
    let mut at = RECT::default();
    unsafe {
        let Some(room) = work_area(window) else {
            return;
        };
        if IsZoomed(window).as_bool() || GetWindowRect(window, &mut at).is_err() {
            return;
        }
        let (w, h) = (at.right - at.left, at.bottom - at.top);
        let (most_w, most_h) = (room.right - room.left, room.bottom - room.top);
        if w <= most_w && h <= most_h {
            return;
        }
        let (w, h) = (w.min(most_w), h.min(most_h));
        let x = at.left.min(room.right - w).max(room.left);
        let y = at.top.min(room.bottom - h).max(room.top);
        let _ = SetWindowPos(window, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}
