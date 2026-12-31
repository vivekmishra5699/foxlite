//! Agent control's WebKit side on platforms without one yet (Windows /
//! Linux builds are planned): nothing is captured, every page call fails
//! cleanly, and the owner's prompt answers "Don't Allow".

use serde_json::Value;
use tauri::Webview;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Allow,
    Always,
    Deny,
}

pub type ShotDone = Box<dyn FnOnce(Result<(Vec<u8>, u32, u32), String>) + Send>;
pub type UrlGuard = std::sync::Arc<dyn Fn(Option<&str>) -> Result<(), String> + Send + Sync>;

pub fn register_view(
    _webview: &Webview,
    _label: &str,
    _owner_session: bool,
    _capture: Option<(String, String, String)>,
) {
}
pub fn unregister_view(_webview: &Webview) {}
pub fn answer_dialog(_label: &str, _accept: bool, _text: Option<String>) -> bool {
    false
}
pub fn dismiss_dialog_if(_label: &str, _seq: Option<u64>) {}
pub fn call_async(
    _webview: &Webview,
    _body: String,
    _args: Vec<(String, String)>,
    _isolated: bool,
    _gesture: bool,
    _guard: UrlGuard,
    done: Box<dyn FnOnce(Result<Value, String>) + Send>,
) {
    done(Err("not available on this platform yet".into()));
}
pub fn check_tab(_webview: &Webview, _guard: UrlGuard) -> Result<(), String> {
    Err("not available on this platform yet".into())
}
pub fn set_unthrottled(_webview: &Webview, _on: bool) {}
pub fn set_device_scale(_webview: &Webview, _scale: Option<f64>) {}
pub fn set_color_scheme(_webview: &Webview, _dark: Option<bool>) {}
pub fn snapshot(
    _w: &Webview,
    _rect: Option<(f64, f64, f64, f64)>,
    _width: f64,
    _covers: Option<super::policy::Covers>,
    _guard: UrlGuard,
    done: ShotDone,
) {
    done(Err("not available on this platform yet".into()));
}
pub fn full_page(_w: &Webview, _width: f64, _max_height: f64, _guard: UrlGuard, done: ShotDone) {
    done(Err("not available on this platform yet".into()));
}
pub type PdfDone = Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>;
pub fn pdf(_w: &Webview, _print: super::policy::Print, _guard: UrlGuard, done: PdfDone) {
    done(Err("not available on this platform yet".into()));
}
pub fn prepare_local_network_rules() {}
/// No rule lists here: owner-session agent tabs can't be opened.
pub fn local_network_rules_ready() -> Option<bool> {
    Some(false)
}
pub fn hide_app() {}
pub fn ask_owner(
    _window: &tauri::Window,
    _title: String,
    _info: String,
    _always: bool,
    done: Box<dyn FnOnce(Answer)>,
) {
    done(Answer::Deny);
}
