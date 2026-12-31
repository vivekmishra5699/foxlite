//! Which of Foxlite's own pages a tab shows, and what each may ask the app.
//!
//! The address doesn't say it: a page can put another's there
//! (`history.replaceState`). What counts is the document WebKit brought up —
//! also when Back brings a page out of WebKit's cache, still running and
//! still under the address it gave itself (`native::document_of`).
//!
//! So if one of them were ever tricked into running a stranger's script, that
//! script could do what this page does and no more: the home page can't change
//! a setting, and only Settings gets near the saved passwords.

use std::collections::HashMap;
use std::sync::Mutex;

use tauri::Webview;
use url::Url;

use crate::url_util::{self, INTERNAL_PAGES, NEW_TAB_PAGE};
use crate::{native, state};

pub const SETTINGS: &str = "settings.html";
/// A page on Foxlite's address that is none of `INTERNAL_PAGES`, or one that
/// isn't what its address says. It may ask for nothing.
pub const OTHER: &str = "?";

/// Tab label → the page of Foxlite's in it. A tab with a web page isn't here.
static SHOWN: Mutex<Option<HashMap<String, &'static str>>> = Mutex::new(None);

/// What the home page calls (newtab.js, home_*.js, suggest.js).
const NEW_TAB_CALLS: &[&str] = &[
    "add_home_site",
    "customise_home",
    "delete_theme",
    "get_settings",
    "hide_home_site",
    "home_sites",
    "navigate",
    "open_url_new_tab",
    "remove_home_site",
    "save_theme",
    "search_pages",
    "select_tab",
    "set_home_background",
    "set_look",
    "suggest",
    "suggestions",
    "try_theme",
];

/// history.js
const HISTORY_CALLS: &[&str] = &[
    "clear_history_range",
    "delete_history_entry",
    "forget_read_page",
    "get_history",
    "get_settings",
    "navigate",
    "open_url_new_tab",
    "search_pages",
];

/// source.js
const SOURCE_CALLS: &[&str] = &["get_settings", "get_view_source"];

/// settings.js and the scripts of its sections.
const SETTINGS_CALLS: &[&str] = &[
    "add_bookmark_folder",
    "add_profile",
    "agent_copy",
    "agent_disconnect",
    "agent_forget",
    "agent_install_cli",
    "agent_status",
    "agent_stop_all",
    "blocker_status",
    "blocklist_info",
    "blocklist_status",
    "capture_shortcut",
    "check_for_updates",
    "choose_download_dir",
    "clear_history",
    "clear_site_data",
    "default_browser_status",
    "delete_bookmark",
    "delete_bookmark_folder",
    "delete_profile",
    "delete_theme",
    "download_update",
    "edit_bookmark",
    "export_bookmarks",
    "forget_read_pages",
    "forget_site",
    "free_memory",
    "get_bookmark_tree",
    "get_settings",
    "get_shortcuts",
    "get_sites",
    "import_browser_data",
    "import_sources",
    "list_bangs",
    "list_profiles",
    "make_default_browser",
    "memory_report",
    "move_bookmark",
    "new_incognito_tab",
    "open_profile",
    "open_update_page",
    "open_url_new_tab",
    "pages_kept",
    "passwords_add",
    "passwords_ask_again",
    "passwords_ask_first",
    "passwords_copy",
    "passwords_delete",
    "passwords_delete_all",
    "passwords_edit",
    "passwords_export",
    "passwords_import",
    "passwords_list",
    "passwords_restore",
    "passwords_show",
    "passwords_start_over",
    "privacy_status",
    "rename_bookmark_folder",
    "rename_profile",
    "reset_shortcuts",
    "reveal_path",
    "save_theme",
    "set_profile_color",
    "set_settings",
    "set_shortcut",
    "set_site_app",
    "set_site_blocking",
    "set_site_permission",
    "set_wallpaper",
    "settings_section",
    "system_reduce_transparency",
    "translate_info",
    "try_theme",
    "update_blocklists_now",
    "update_status",
    "webapp_list",
    "webapp_open",
    "webapp_uninstall",
];

/// The commands `page` may call.
fn calls(page: &str) -> &'static [&'static str] {
    match page {
        NEW_TAB_PAGE => NEW_TAB_CALLS,
        "history.html" => HISTORY_CALLS,
        "source.html" => SOURCE_CALLS,
        SETTINGS => SETTINGS_CALLS,
        _ => &[],
    }
}

/// The page of ours `url` is the address of (`OTHER` for one we don't have);
/// `None` for the web.
pub(crate) fn page_at(url: &str) -> Option<&'static str> {
    if url.is_empty() || !url_util::is_internal(url) {
        return None;
    }
    let url = Url::parse(url).ok()?;
    let name = url.path().strip_prefix('/').unwrap_or_default();
    Some(
        INTERNAL_PAGES
            .into_iter()
            .find(|p| *p == name)
            .unwrap_or(OTHER),
    )
}

/// A new document came up in the tab `view` (WebKit's commit, which it reports
/// before anything that document asks for).
pub fn committed(view: &Webview, url: &str) {
    let label = view.label();
    let page = native::document_of(view, shown(label), url);
    note(label, page);
}

pub(crate) fn note(label: &str, page: Option<&'static str>) {
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    let shown = shown.get_or_insert_default();
    match page {
        Some(p) => shown.insert(label.to_string(), p),
        None => shown.remove(label),
    };
}

/// The tab's web view is gone (closed, or asleep).
pub fn forget(label: &str) {
    note(label, None);
}

/// The page of ours in tab `label`.
pub fn shown(label: &str) -> Option<&'static str> {
    let shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    shown.as_ref()?.get(label).copied()
}

/// May the web view `label` call `command`? A tab: what the page in it needs.
/// The chrome: everything. (Who else may call at all: `state::may_invoke`.)
pub fn may_call(label: &str, command: &str) -> bool {
    !state::is_tab_label(label) || shown(label).is_some_and(|p| calls(p).contains(&command))
}

/// May the web view `label` have the owner's wallpaper? The pages that show it:
/// a site could tell by its size who it is talking to.
pub fn shows_wallpaper(label: &str) -> bool {
    matches!(shown(label), Some(NEW_TAB_PAGE | SETTINGS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::url_util::own;
    use std::collections::BTreeSet;
    use std::path::Path;

    fn file(path: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    /// What is between `open` and the next `"`, wherever `open` is.
    fn quoted<'a>(text: &'a str, open: &'a str) -> impl Iterator<Item = &'a str> {
        text.match_indices(open)
            .filter_map(move |(i, _)| text[i + open.len()..].split('"').next())
    }

    /// `script` and all it imports.
    fn scripts(script: &str, found: &mut BTreeSet<String>) {
        if !found.insert(script.to_string()) {
            return;
        }
        let text = file(&format!("../src/{script}"));
        for open in ["from \"./", "import(\"./", "import \"./"] {
            for next in quoted(&text, open) {
                scripts(next, found);
            }
        }
    }

    /// The commands a script calls. Each has to be called by its name, there
    /// and then, or this can't see it.
    fn calls_in(script: &str) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        let text = file(&format!("../src/{script}"));
        let code: String = text
            .lines()
            .map(|l| l.trim_start())
            .filter(|l| {
                !["//", "/*", "* ", "import "]
                    .iter()
                    .any(|c| l.starts_with(c))
            })
            .flat_map(|l| [l, "\n"])
            .collect();
        for (i, word) in code.match_indices("invoke") {
            let part_of_a_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
            let rest = &code[i + word.len()..];
            if code[..i].ends_with(part_of_a_word) || rest.starts_with(part_of_a_word) {
                continue;
            }
            let name = rest
                .strip_prefix('(')
                .and_then(|r| r.trim_start().strip_prefix('"'))
                .and_then(|r| r.split('"').next());
            let line = code[..i].lines().last().unwrap_or_default();
            let name = name.unwrap_or_else(|| panic!("{script}: which command? {line}invoke…"));
            found.insert(name.to_string());
        }
        found
    }

    #[test]
    fn every_page_may_call_what_its_scripts_call_and_no_more() {
        for page in INTERNAL_PAGES {
            let html = file(&format!("../src/{page}"));
            let mut all = BTreeSet::new();
            for tag in html.split("<script").skip(1) {
                let tag = tag.split('>').next().unwrap_or_default();
                let src = quoted(tag, "src=\"").next();
                scripts(src.expect("a script of its own file"), &mut all);
            }
            all.remove("ipc.js"); // where `invoke` comes from
            let called: BTreeSet<String> = all.iter().flat_map(|s| calls_in(s)).collect();
            assert!(!called.is_empty(), "{page}: found no calls in {all:?}");
            let listed: BTreeSet<String> = calls(page).iter().map(|c| c.to_string()).collect();
            let missing: Vec<_> = called.difference(&listed).collect();
            assert!(
                missing.is_empty(),
                "{page} calls {missing:?}: add to its list"
            );
            let extra: Vec<_> = listed.difference(&called).collect();
            assert!(
                extra.is_empty(),
                "{page} never calls {extra:?}: take off its list"
            );
        }
    }

    #[test]
    fn every_command_listed_exists() {
        let lib = file("src/lib.rs");
        let handler = lib.split("generate_handler![").nth(1).expect("the handler");
        let handler = handler.split("])").next().unwrap_or_default();
        let commands: BTreeSet<&str> = handler
            .split(',')
            .filter_map(|c| c.trim().rsplit("::").next())
            .collect();
        for page in INTERNAL_PAGES {
            for c in calls(page) {
                assert!(commands.contains(c), "{page}: there is no command {c}");
            }
        }
    }

    #[test]
    fn a_tab_may_call_what_its_page_needs() {
        assert!(!may_call("tab-801", "get_settings"), "nothing in it yet");
        note("tab-801", page_at(own("newtab.html?incognito=1").as_str()));
        assert!(may_call("tab-801", "get_settings") && may_call("tab-801", "navigate"));
        for c in [
            "set_settings",
            "passwords_list",
            "get_history",
            "reveal_path",
        ] {
            assert!(!may_call("tab-801", c), "{c}");
        }
        assert!(shows_wallpaper("tab-801"));
        note("tab-801", page_at(own("settings.html#passwords").as_str()));
        assert!(may_call("tab-801", "set_settings") && may_call("tab-801", "passwords_list"));
        assert!(!may_call("tab-801", "get_view_source"));
        assert!(shows_wallpaper("tab-801"));
        note("tab-801", page_at(own("history.html").as_str()));
        assert!(may_call("tab-801", "get_history") && !shows_wallpaper("tab-801"));
        // The web, the chrome's own page in a tab, and a tab that is gone.
        for url in [
            "https://a.example/settings.html",
            own("index.html").as_str(),
        ] {
            note("tab-801", page_at(url));
            assert!(!may_call("tab-801", "get_settings"), "{url}");
            assert!(!shows_wallpaper("tab-801"), "{url}");
        }
        note("tab-801", Some(SETTINGS));
        forget("tab-801");
        assert!(!may_call("tab-801", "get_settings"));
        // The chrome calls as it always did.
        assert!(may_call("chrome", "tear_off_tab") && may_call("chrome-2", "navigate"));
    }

    #[test]
    fn a_page_is_named_by_its_whole_path() {
        assert_eq!(page_at(own("settings.html?x#y").as_str()), Some(SETTINGS));
        for u in [
            own("").as_str(),
            own("index.html").as_str(),
            own("x/settings.html").as_str(),
        ] {
            assert_eq!(page_at(u), Some(OTHER), "{u}");
        }
        for u in ["", "about:blank", "https://a.example/settings.html"] {
            assert_eq!(page_at(u), None, "{u}");
        }
        assert!(calls(OTHER).is_empty());
    }
}
