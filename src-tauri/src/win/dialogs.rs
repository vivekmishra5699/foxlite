//! Questions in windows of their own. Each runs on a thread of its own — its
//! browser window is disabled meanwhile, the others go on — and answers on
//! the main thread. None is made inside one of WebView2's callbacks
//! (`in_background` sees to it).

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use windows::core::{Interface, HRESULT, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, S_OK, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateFontIndirectW, DeleteObject, HFONT, LOGFONTW};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetActiveWindow, GetFocus, SetFocus,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileOpenDialog, FileSaveDialog, IFileDialog, IFileOpenDialog, IFileSaveDialog, IShellItem,
    SHCreateItemFromParsingName, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST,
    FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use zeroize::Zeroizing;

use super::{in_background, Wide};
use crate::passwords::vault::Secret;

/// A yes-or-no question.
pub struct Question {
    /// The view it is about ("": none).
    pub label: String,
    pub title: String,
    pub text: String,
    pub yes: String,
    pub no: String,
    /// A box to tick, and whether it is.
    pub tick: Option<(String, bool)>,
}

/// What came of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Said {
    pub yes: bool,
    pub ticked: bool,
    /// Put away without an answer of the owner's.
    pub put_away: bool,
}

/// A question on screen.
struct Up {
    /// The view it is about.
    label: String,
    window: isize,
    /// A window of ours (`on_sign_in`), not one of Windows' questions.
    ours: bool,
}

static UP: Mutex<Vec<Up>> = Mutex::new(Vec::new());

fn up() -> std::sync::MutexGuard<'static, Vec<Up>> {
    UP.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn up_for(label: &str) -> bool {
    up().iter().any(|q| q.label == label)
}

/// End those about `label`, unanswered.
pub fn put_away(label: &str) {
    let of_it: Vec<Up> = {
        let mut up = up();
        let (of_it, rest) = up.drain(..).partition(|q| q.label == label);
        *up = rest;
        of_it
    };
    for q in of_it {
        let (message, button) = match q.ours {
            true => (PUT_AWAY, 0),
            false => (TDM_CLICK_BUTTON.0 as u32, IDCANCEL.0 as usize),
        };
        let window = Some(HWND(q.window as *mut _));
        let _ = unsafe { PostMessageW(window, message, WPARAM(button), LPARAM(0)) };
    }
}

/// Self-tests: press a button of the one about `label`.
#[cfg(debug_assertions)]
pub fn press(label: &str, yes: bool) {
    let window = up()
        .iter()
        .find(|q| q.label == label)
        .map(|q| (q.window, q.ours));
    if let Some((w, ours)) = window {
        crate::dbg_log!("pressing {} about {label}", if yes { "yes" } else { "no" });
        let (click, button) = match (ours, yes) {
            (true, true) => (WM_COMMAND, IDOK.0),
            (true, false) => (WM_COMMAND, IDCANCEL.0),
            (false, true) => (TDM_CLICK_BUTTON.0 as u32, YES),
            (false, false) => (TDM_CLICK_BUTTON.0 as u32, NO),
        };
        let window = Some(HWND(w as *mut _));
        let _ = unsafe { PostMessageW(window, click, WPARAM(button as usize), LPARAM(0)) };
    }
}

const YES: i32 = 100;
const NO: i32 = 101;

/// A page can time its question for a click or a Return meant for it: "yes"
/// can't be pressed right away.
const NOT_AT_ONCE_MS: usize = 700;

/// Ask over the window `owner`.
pub fn ask(owner: HWND, q: Question, done: impl FnOnce(Said) + 'static) {
    let owner = owner.0 as isize;
    in_background(move || ask_here(HWND(owner as *mut _), q), done);
}

fn ask_here(owner: HWND, q: Question) -> Said {
    let Some(said) = task_dialog(owner, &q) else {
        // (No themed controls, as in a test: a plain box.)
        let text = Wide::new(&format!("{}\n\n{}", q.title, q.text));
        let title = Wide::new("Foxlite");
        let r = unsafe {
            MessageBoxW(
                Some(owner),
                text.p(),
                title.p(),
                MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
            )
        };
        return Said {
            yes: r == IDYES,
            ticked: false,
            put_away: false,
        };
    };
    // (`put_away` has taken it off the list.)
    let mut up = up();
    let at = up.iter().position(|u| u.label == q.label);
    let put_away = at.map(|i| up.remove(i)).is_none();
    Said {
        yes: said.yes && !put_away,
        put_away,
        ..said
    }
}

type TaskDialogIndirectFn = unsafe extern "system" fn(
    *const TASKDIALOGCONFIG,
    *mut i32,
    *mut i32,
    *mut windows::core::BOOL,
) -> HRESULT;

unsafe extern "system" fn on_dialog(
    hwnd: HWND,
    msg: TASKDIALOG_NOTIFICATIONS,
    wparam: WPARAM,
    _lparam: LPARAM,
    data: isize,
) -> HRESULT {
    let enable = |on: bool| {
        SendMessageW(
            hwnd,
            TDM_ENABLE_BUTTON.0 as u32,
            Some(WPARAM(YES as usize)),
            Some(LPARAM(isize::from(on))),
        );
    };
    match msg {
        TDN_CREATED => {
            let label = &*(data as *const String);
            up().push(Up {
                label: label.clone(),
                window: hwnd.0 as isize,
                ours: false,
            });
            enable(false);
        }
        TDN_TIMER if wparam.0 >= NOT_AT_ONCE_MS => enable(true),
        _ => {}
    }
    S_OK
}

fn task_dialog(owner: HWND, q: &Question) -> Option<Said> {
    unsafe {
        // Looked up as it runs: only a program with a manifest that asks for
        // the themed controls has it, and tests have none.
        let name = Wide::new("comctl32.dll");
        let module = GetModuleHandleW(name.p())
            .or_else(|_| LoadLibraryW(name.p()))
            .ok()?;
        let f = GetProcAddress(module, windows::core::s!("TaskDialogIndirect"))?;
        let f: TaskDialogIndirectFn = std::mem::transmute(f);
        let window_title = Wide::new("Foxlite");
        let (title, text) = (Wide::new(&q.title), Wide::new(&q.text));
        let (yes, no) = (Wide::new(&q.yes), Wide::new(&q.no));
        let tick = q.tick.as_ref().map(|(t, _)| Wide::new(t));
        let buttons = [
            TASKDIALOG_BUTTON {
                nButtonID: YES,
                pszButtonText: yes.p(),
            },
            TASKDIALOG_BUTTON {
                nButtonID: NO,
                pszButtonText: no.p(),
            },
        ];
        let mut flags = TDF_ALLOW_DIALOG_CANCELLATION | TDF_CALLBACK_TIMER | TDF_SIZE_TO_CONTENT;
        // (A minimised window is nowhere: in the middle of the screen then.)
        if !super::system::shown_as(owner).0 {
            flags |= TDF_POSITION_RELATIVE_TO_WINDOW;
        }
        if q.tick.as_ref().is_some_and(|(_, on)| *on) {
            flags |= TDF_VERIFICATION_FLAG_CHECKED;
        }
        let config = TASKDIALOGCONFIG {
            cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
            hwndParent: owner,
            dwFlags: flags,
            pszWindowTitle: window_title.p(),
            pszMainInstruction: title.p(),
            pszContent: text.p(),
            cButtons: buttons.len() as u32,
            pButtons: buttons.as_ptr(),
            nDefaultButton: NO,
            pszVerificationText: tick.as_ref().map_or(PCWSTR::null(), Wide::p),
            pfCallback: Some(on_dialog),
            lpCallbackData: std::ptr::from_ref(&q.label) as isize,
            ..Default::default()
        };
        let mut pressed = 0;
        let mut ticked = windows::core::BOOL::default();
        f(&config, &mut pressed, std::ptr::null_mut(), &mut ticked)
            .ok()
            .ok()?;
        Some(Said {
            yes: pressed == YES,
            ticked: ticked.as_bool(),
            put_away: false,
        })
    }
}

// ---- files -----------------------------------------------------------------------

/// COM on this thread, for as long as this lives.
pub struct Com(bool);

impl Com {
    pub fn new() -> Com {
        let r = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        Com(r.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn path_of(item: &IShellItem) -> Option<PathBuf> {
    unsafe {
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = p.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(p.0 as *const _));
        path
    }
}

/// The browser window in front, for a dialog that names none.
pub(super) fn front() -> HWND {
    unsafe {
        let focus = GetFocus();
        let own = if focus.is_invalid() {
            GetActiveWindow()
        } else {
            GetAncestor(focus, GA_ROOT)
        };
        if !own.is_invalid() {
            return own;
        }
        // On another thread than the windows', those two say nothing.
        let front = GetForegroundWindow();
        let mut process = 0;
        GetWindowThreadProcessId(front, Some(&mut process));
        if process == std::process::id() {
            front
        } else {
            HWND::default()
        }
    }
}

pub fn choose_folder() -> Option<PathBuf> {
    let _com = Com::new();
    unsafe {
        let d: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        d.SetOptions(d.GetOptions().ok()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
            .ok()?;
        d.Show(Some(front())).ok()?;
        path_of(&d.GetResult().ok()?)
    }
}

/// Kinds of files by the names macOS has for them (`incoming::choose_file`).
fn patterns(kinds: &[&str]) -> Vec<&'static str> {
    kinds
        .iter()
        .flat_map(|k| match *k {
            "public.text" => &[
                "*.html", "*.htm", "*.xhtml", "*.txt", "*.md", "*.json", "*.xml", "*.css", "*.js",
                "*.csv", "*.log",
            ][..],
            "com.adobe.pdf" => &["*.pdf"],
            "public.image" => &[
                "*.png", "*.jpg", "*.jpeg", "*.gif", "*.webp", "*.svg", "*.avif", "*.bmp", "*.ico",
            ],
            "public.audiovisual-content" => &[
                "*.mp4", "*.webm", "*.mov", "*.mp3", "*.m4a", "*.ogg", "*.wav", "*.flac",
            ],
            "com.apple.webarchive" => &["*.mhtml", "*.mht"],
            _ => &[],
        })
        .copied()
        .collect()
}

pub fn open_file(kinds: &[&str]) -> Option<PathBuf> {
    let _com = Com::new();
    let list = patterns(kinds).join(";");
    let (name, spec) = (Wide::new("Pages, pictures and documents"), Wide::new(&list));
    let (all, any) = (Wide::new("All files"), Wide::new("*.*"));
    let filters = [
        COMDLG_FILTERSPEC {
            pszName: name.p(),
            pszSpec: spec.p(),
        },
        COMDLG_FILTERSPEC {
            pszName: all.p(),
            pszSpec: any.p(),
        },
    ];
    unsafe {
        let d: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        d.SetOptions(d.GetOptions().ok()? | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
            .ok()?;
        let filters = if list.is_empty() {
            &filters[1..]
        } else {
            &filters[..]
        };
        let _ = d.SetFileTypes(filters);
        d.Show(Some(front())).ok()?;
        path_of(&d.GetResult().ok()?)
    }
}

/// Where to save a file suggested as `at` (a name, or a whole path).
pub fn save_file(owner: Option<HWND>, at: &Path) -> Option<PathBuf> {
    let _com = Com::new();
    unsafe {
        let d: IFileSaveDialog =
            CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        d.SetOptions(
            d.GetOptions().ok()? | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT | FOS_PATHMUSTEXIST,
        )
        .ok()?;
        let base: IFileDialog = d.cast().ok()?;
        if let Some(name) = at.file_name() {
            let _ = base.SetFileName(Wide::path(Path::new(name)).p());
        }
        if let Some(ext) = at.extension().and_then(|e| e.to_str()) {
            let (name, spec) = (
                Wide::new(&format!("{} file", ext.to_uppercase())),
                Wide::new(&format!("*.{ext}")),
            );
            let (all, any) = (Wide::new("All files"), Wide::new("*.*"));
            let _ = base.SetFileTypes(&[
                COMDLG_FILTERSPEC {
                    pszName: name.p(),
                    pszSpec: spec.p(),
                },
                COMDLG_FILTERSPEC {
                    pszName: all.p(),
                    pszSpec: any.p(),
                },
            ]);
            let _ = base.SetDefaultExtension(Wide::new(ext).p());
        }
        if let Some(dir) = at.parent().filter(|p| p.is_dir()) {
            let folder: windows::core::Result<IShellItem> =
                SHCreateItemFromParsingName(Wide::path(dir).p(), None);
            if let Ok(folder) = folder {
                let _ = base.SetFolder(&folder);
            }
        }
        d.Show(Some(owner.unwrap_or_else(front))).ok()?;
        path_of(&d.GetResult().ok()?)
    }
}

// ---- a bookmark's name and address -------------------------------------------------

const NAME: i32 = 1001;
const ADDRESS: i32 = 1002;

struct Fields {
    title: Wide,
    url: Wide,
    out: Option<(String, String)>,
}

unsafe extern "system" fn on_edit(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    match msg {
        WM_INITDIALOG => {
            SetWindowLongPtrW(hwnd, WINDOW_LONG_PTR_INDEX(DWLP_USER as i32), lparam.0);
            let f = &*(lparam.0 as *const Fields);
            let _ = SetDlgItemTextW(hwnd, NAME, f.title.p());
            let _ = SetDlgItemTextW(hwnd, ADDRESS, f.url.p());
            1
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xffff) as i32;
            if id == IDOK.0 {
                let f =
                    GetWindowLongPtrW(hwnd, WINDOW_LONG_PTR_INDEX(DWLP_USER as i32)) as *mut Fields;
                let read = |id| {
                    let mut buf = vec![0u16; 8192];
                    let n = GetDlgItemTextW(hwnd, id, &mut buf) as usize;
                    String::from_utf16_lossy(&buf[..n])
                };
                if let Some(f) = f.as_mut() {
                    f.out = Some((read(NAME), read(ADDRESS)));
                }
                let _ = EndDialog(hwnd, 1);
                return 1;
            }
            if id == IDCANCEL.0 {
                let _ = EndDialog(hwnd, 0);
                return 1;
            }
            0
        }
        _ => 0,
    }
}

/// DWLP_USER: after the dialog procedure and its result.
const DWLP_USER: usize = 2 * std::mem::size_of::<isize>();

/// A dialog template in memory: Windows' own controls, laid out in dialog
/// units.
struct Template(Vec<u16>);

impl Template {
    fn new(title: &str, w: i16, h: i16, items: u16) -> Template {
        let mut t = Template(Vec::new());
        let style = (DS_MODALFRAME | DS_SETFONT | DS_CENTER) as u32
            | WS_POPUP.0
            | WS_CAPTION.0
            | WS_SYSMENU.0;
        t.long(style);
        t.long(0);
        t.0.push(items);
        t.shorts(&[0, 0, w, h]);
        t.0.extend([0, 0]); // no menu, the usual class
        t.text(title);
        t.0.push(9);
        t.text("Segoe UI");
        t
    }

    fn long(&mut self, v: u32) {
        self.0.extend([v as u16, (v >> 16) as u16]);
    }

    fn shorts(&mut self, v: &[i16]) {
        self.0.extend(v.iter().map(|v| *v as u16));
    }

    fn text(&mut self, s: &str) {
        self.0.extend(s.encode_utf16().chain(Some(0)));
    }

    /// `class`: 0x80 a button, 0x81 a field, 0x82 text.
    fn item(&mut self, class: u16, style: u32, at: [i16; 4], id: i32, text: &str) {
        if self.0.len() % 2 == 1 {
            self.0.push(0);
        }
        self.long(style | WS_CHILD.0 | WS_VISIBLE.0);
        self.long(0);
        self.shorts(&at);
        self.0.push(id as u16);
        self.0.extend([0xffff, class]);
        self.text(text);
        self.0.push(0);
    }

    /// Show it over `owner` until it is done with. `data` is for its
    /// procedure, and outlives it.
    fn run(
        &self,
        owner: HWND,
        procedure: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> isize,
        data: LPARAM,
    ) {
        // (A template starts on a 4-byte boundary.)
        let words = &self.0;
        let mut aligned = vec![0u32; words.len().div_ceil(2)];
        unsafe {
            let to = aligned.as_mut_ptr().cast::<u16>();
            std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len());
            let template = aligned.as_ptr().cast();
            DialogBoxIndirectParamW(None, template, Some(owner), Some(procedure), data);
        }
    }
}

/// Edit a bookmark: its new name and address on "Save".
pub fn edit_bookmark(owner: HWND, title: &str, url: &str) -> Option<(String, String)> {
    const FIELD: u32 = WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32;
    let mut t = Template::new("Edit Bookmark", 260, 92, 6);
    t.item(0x82, 0, [10, 10, 40, 9], -1, "&Name");
    t.item(0x81, FIELD, [54, 8, 196, 13], NAME, "");
    t.item(0x82, 0, [10, 31, 40, 9], -1, "&Address");
    t.item(0x81, FIELD, [54, 29, 196, 13], ADDRESS, "");
    let button = WS_TABSTOP.0;
    t.item(
        0x80,
        button | BS_DEFPUSHBUTTON as u32,
        [142, 68, 52, 15],
        IDOK.0,
        "Save",
    );
    t.item(0x80, button, [198, 68, 52, 15], IDCANCEL.0, "Cancel");
    let mut fields = Fields {
        title: Wide::new(title),
        url: Wide::new(url),
        out: None,
    };
    t.run(
        owner,
        on_edit,
        LPARAM(std::ptr::from_mut(&mut fields) as isize),
    );
    fields.out
}

// ---- a name and password for a server -----------------------------------------------

/// A login prompt (`http_auth.rs`).
pub struct SignIn {
    /// The view that asks.
    pub label: String,
    pub title: String,
    pub text: String,
    pub user: String,
    pub pass: Secret,
    /// "Save this password", and whether that is ticked; `None`: no such box.
    pub save: Option<bool>,
    /// There is a saved one, for "Use Saved Password".
    pub saved: bool,
}

/// What the owner did, with what was in the fields: (name, password, save).
pub enum Typed {
    SignIn(String, Secret, bool),
    UseSaved(String, Secret, bool),
    /// The prompt went with its tab, not by the owner's hand.
    PutAway(String, Secret, bool),
    Cancel,
}

const HEAD: i32 = 1003;
const TEXT: i32 = 1004;
const USER: i32 = 1005;
const PASSWORD: i32 = 1006;
const SAVE: i32 = 1007;
const SAVED: i32 = 1008;
/// Sent to a prompt that is to go.
const PUT_AWAY: u32 = WM_APP + 1;

struct Prompt {
    ask: SignIn,
    font: HFONT,
    /// It has been there long enough to have been read.
    ready: bool,
    out: Typed,
}

unsafe extern "system" fn on_sign_in(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    let slot = WINDOW_LONG_PTR_INDEX(DWLP_USER as i32);
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(hwnd, slot, lparam.0);
    }
    let Some(p) = (GetWindowLongPtrW(hwnd, slot) as *mut Prompt).as_mut() else {
        return 0;
    };
    let field = |id| GetDlgItem(Some(hwnd), id).unwrap_or_default();
    match msg {
        WM_INITDIALOG => {
            up().push(Up {
                label: p.ask.label.clone(),
                window: hwnd.0 as isize,
                ours: true,
            });
            p.font = headline(hwnd);
            // (Not in the template: that one takes `&` for an underline.)
            for (id, text) in [
                (HEAD, p.ask.title.as_str()),
                (TEXT, p.ask.text.as_str()),
                (USER, p.ask.user.as_str()),
                (PASSWORD, p.ask.pass.show()),
            ] {
                let _ = SetDlgItemTextW(hwnd, id, Wide::new(text).p());
            }
            if p.ask.save == Some(true) {
                let _ = CheckDlgButton(hwnd, SAVE, BST_CHECKED);
            }
            let _ = EnableWindow(field(IDOK.0), false);
            SetTimer(Some(hwnd), 1, NOT_AT_ONCE_MS as u32, None);
            let first = if p.ask.user.is_empty() {
                USER
            } else {
                PASSWORD
            };
            let _ = SetFocus(Some(field(first)));
            0
        }
        WM_TIMER => {
            let _ = KillTimer(Some(hwnd), 1);
            p.ready = true;
            let _ = EnableWindow(field(IDOK.0), true);
            1
        }
        WM_COMMAND | PUT_AWAY => {
            let id = if msg == PUT_AWAY {
                0
            } else {
                (wparam.0 & 0xffff) as i32
            };
            if !(id == 0 && msg == PUT_AWAY
                || id == IDCANCEL.0
                || p.ready && (id == IDOK.0 || id == SAVED))
            {
                return 0;
            }
            let read = |id| {
                let mut buf = Zeroizing::new(vec![0u16; 4096]);
                let n = GetDlgItemTextW(hwnd, id, &mut buf) as usize;
                Zeroizing::new(String::from_utf16_lossy(&buf[..n]))
            };
            let user = read(USER).to_string();
            let pass = Secret::new(&read(PASSWORD));
            let keep = IsDlgButtonChecked(hwnd, SAVE) == BST_CHECKED.0;
            p.out = match id {
                x if x == IDOK.0 => Typed::SignIn(user, pass, keep),
                SAVED => Typed::UseSaved(user, pass, keep),
                0 => Typed::PutAway(user, pass, keep),
                _ => Typed::Cancel,
            };
            let _ = SetDlgItemTextW(hwnd, PASSWORD, windows::core::w!(""));
            let _ = EndDialog(hwnd, 1);
            1
        }
        _ => 0,
    }
}

/// The dialog's own font, larger, for its headline (`HEAD`).
unsafe fn headline(hwnd: HWND) -> HFONT {
    use windows::Win32::Graphics::Gdi::{GetObjectW, HGDIOBJ};
    let own = SendMessageW(hwnd, WM_GETFONT, None, None);
    let mut font = LOGFONTW::default();
    let size = size_of::<LOGFONTW>() as i32;
    let into = std::ptr::from_mut(&mut font).cast();
    if GetObjectW(HGDIOBJ(own.0 as *mut _), size, Some(into)) == 0 {
        return HFONT::default();
    }
    font.lfHeight = font.lfHeight * 4 / 3;
    let larger = CreateFontIndirectW(&font);
    if let Ok(head) = GetDlgItem(Some(hwnd), HEAD) {
        let (font, now) = (WPARAM(larger.0 as usize), LPARAM(1));
        SendMessageW(head, WM_SETFONT, Some(font), Some(now));
    }
    larger
}

/// Lines `text` takes where `room` letters fit in one.
fn lines(text: &str, room: usize) -> i16 {
    let of = |l: &str| l.chars().count().div_ceil(room).max(1);
    if text.is_empty() {
        0
    } else {
        text.lines().map(of).sum::<usize>() as i16
    }
}

/// Ask for a name and password over the window `owner`.
pub fn sign_in(owner: HWND, ask: SignIn, done: impl FnOnce(Typed) + 'static) {
    let owner = owner.0 as isize;
    in_background(move || sign_in_here(HWND(owner as *mut _), ask), done);
}

fn sign_in_here(owner: HWND, ask: SignIn) -> Typed {
    const FIELD: u32 = WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32;
    // SS_NOPREFIX | SS_EDITCONTROL: as it is, broken anywhere if need be.
    const PLAIN: u32 = 0x80 | 0x2000;
    const W: i16 = 244;
    let button = WS_TABSTOP.0;
    let head = 13 * lines(&ask.title, 34);
    let text = 9 * lines(&ask.text, 46);
    let fields = 10 + head + 4 + text + if text > 0 { 9 } else { 5 };
    let below = fields + 36 + if ask.save.is_some() { 16 } else { 0 };
    let count = 8 + u16::from(ask.save.is_some()) + u16::from(ask.saved);
    let mut t = Template::new("Foxlite", W, below + 29, count);
    t.item(0x82, PLAIN, [12, 10, W - 24, head], HEAD, "");
    t.item(0x82, PLAIN, [12, 14 + head, W - 24, text], TEXT, "");
    t.item(0x82, 0, [12, fields + 2, 48, 9], -1, "&User name");
    t.item(0x81, FIELD, [62, fields, W - 74, 13], USER, "");
    t.item(0x82, 0, [12, fields + 20, 48, 9], -1, "&Password");
    let secret = FIELD | ES_PASSWORD as u32;
    t.item(0x81, secret, [62, fields + 18, W - 74, 13], PASSWORD, "");
    if ask.save.is_some() {
        let tick = button | BS_AUTOCHECKBOX as u32;
        let at = [62, fields + 36, W - 74, 11];
        t.item(0x80, tick, at, SAVE, "&Save this password in Foxlite");
    }
    if ask.saved {
        t.item(
            0x80,
            button,
            [12, below + 7, 92, 15],
            SAVED,
            "U&se Saved Password…",
        );
    }
    let go = button | BS_DEFPUSHBUTTON as u32;
    t.item(0x80, go, [W - 120, below + 7, 52, 15], IDOK.0, "Sign In");
    t.item(
        0x80,
        button,
        [W - 64, below + 7, 52, 15],
        IDCANCEL.0,
        "Cancel",
    );
    let label = ask.label.clone();
    let mut prompt = Prompt {
        ask,
        font: HFONT::default(),
        ready: false,
        out: Typed::Cancel,
    };
    t.run(
        owner,
        on_sign_in,
        LPARAM(std::ptr::from_mut(&mut prompt) as isize),
    );
    up().retain(|q| !(q.ours && q.label == label));
    if !prompt.font.is_invalid() {
        let _ = unsafe { DeleteObject(prompt.font.into()) };
    }
    prompt.out
}

// ---- a name for something new (a site installed as an app) ---------------------------

/// "Install as an App": what it is, its picture, and a name to change.
pub struct Naming {
    pub title: String,
    pub text: String,
    pub name: String,
    /// A PNG ("": none).
    pub icon: Vec<u8>,
    pub yes: String,
}

const ICON: i32 = 1009;

struct Named {
    ask: Naming,
    font: HFONT,
    icon: HICON,
    ready: bool,
    out: Option<String>,
}

unsafe extern "system" fn on_naming(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    let slot = WINDOW_LONG_PTR_INDEX(DWLP_USER as i32);
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(hwnd, slot, lparam.0);
    }
    let Some(p) = (GetWindowLongPtrW(hwnd, slot) as *mut Named).as_mut() else {
        return 0;
    };
    let field = |id| GetDlgItem(Some(hwnd), id).unwrap_or_default();
    match msg {
        WM_INITDIALOG => {
            p.font = headline(hwnd);
            let side = (48.0 * super::scale_of(hwnd)).round() as i32;
            if let Ok(icon) = CreateIconFromResourceEx(
                &p.ask.icon,
                true,
                0x0003_0000,
                side,
                side,
                LR_DEFAULTCOLOR,
            ) {
                p.icon = icon;
                let keep = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE;
                let _ = SetWindowPos(field(ICON), None, 0, 0, side, side, keep);
                SendMessageW(
                    field(ICON),
                    STM_SETICON,
                    Some(WPARAM(icon.0 as usize)),
                    None,
                );
            }
            for (id, text) in [
                (HEAD, p.ask.title.as_str()),
                (TEXT, p.ask.text.as_str()),
                (NAME, p.ask.name.as_str()),
            ] {
                let _ = SetDlgItemTextW(hwnd, id, Wide::new(text).p());
            }
            SendMessageW(field(NAME), EM_SETLIMITTEXT, Some(WPARAM(200)), None);
            let _ = EnableWindow(field(IDOK.0), false);
            SetTimer(Some(hwnd), 1, NOT_AT_ONCE_MS as u32, None);
            // The name is there to be typed over.
            let _ = SetFocus(Some(field(NAME)));
            SendMessageW(field(NAME), EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            0
        }
        WM_TIMER => {
            let _ = KillTimer(Some(hwnd), 1);
            p.ready = true;
            let _ = EnableWindow(field(IDOK.0), true);
            1
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xffff) as i32;
            if id == IDOK.0 && p.ready {
                let mut buf = [0u16; 512];
                let n = GetDlgItemTextW(hwnd, NAME, &mut buf) as usize;
                p.out = Some(String::from_utf16_lossy(&buf[..n]));
            } else if id != IDCANCEL.0 {
                return 0;
            }
            let _ = EndDialog(hwnd, 1);
            1
        }
        _ => 0,
    }
}

/// Ask over the window `owner`; `done` gets the name, or `None` on
/// "Cancel".
pub fn name_it(owner: HWND, ask: Naming, done: impl FnOnce(Option<String>) + 'static) {
    let owner = owner.0 as isize;
    in_background(move || name_it_here(HWND(owner as *mut _), ask), done);
}

fn name_it_here(owner: HWND, ask: Naming) -> Option<String> {
    const FIELD: u32 = WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32;
    // SS_NOPREFIX
    const PLAIN: u32 = 0x80;
    // SS_ICON | SS_REALSIZECONTROL
    const PICTURE: u32 = 0x3 | 0x40;
    const W: i16 = 270;
    let text = 8 * lines(&ask.text, 64) + 2;
    let mut t = Template::new("Foxlite", W, 86 + text, 7);
    t.item(0x82, PICTURE, [12, 12, 28, 26], ICON, "");
    t.item(0x82, PLAIN, [50, 10, W - 62, 13], HEAD, "");
    t.item(0x82, 0, [50, 29, 24, 9], -1, "&Name");
    t.item(0x81, FIELD, [76, 27, W - 88, 13], NAME, "");
    t.item(0x82, PLAIN, [12, 50, W - 24, text], TEXT, "");
    let button = WS_TABSTOP.0;
    let go = button | BS_DEFPUSHBUTTON as u32;
    let at = 62 + text;
    t.item(0x80, go, [W - 120, at, 52, 15], IDOK.0, &ask.yes);
    t.item(0x80, button, [W - 64, at, 52, 15], IDCANCEL.0, "Cancel");
    let mut named = Named {
        ask,
        font: HFONT::default(),
        icon: HICON::default(),
        ready: false,
        out: None,
    };
    t.run(
        owner,
        on_naming,
        LPARAM(std::ptr::from_mut(&mut named) as isize),
    );
    unsafe {
        if !named.font.is_invalid() {
            let _ = DeleteObject(named.font.into());
        }
        if !named.icon.is_invalid() {
            let _ = DestroyIcon(named.icon);
        }
    }
    named.out
}

/// Say something over the window `owner`.
pub fn tell(owner: HWND, title: &str, text: &str) {
    let owner = owner.0 as isize;
    let (title, text) = (
        Wide::new("Foxlite"),
        Wide::new(&format!("{title}\n\n{text}")),
    );
    in_background(
        move || {
            let owner = Some(HWND(owner as *mut _));
            unsafe { MessageBoxW(owner, text.p(), title.p(), MB_OK | MB_ICONINFORMATION) };
        },
        |()| {},
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_for_what_a_server_says() {
        assert_eq!(lines("", 10), 0);
        assert_eq!(lines("short", 10), 1);
        assert_eq!(lines("one\ntwo", 10), 2);
        assert_eq!(lines(&"x".repeat(25), 10), 3);
    }
}
