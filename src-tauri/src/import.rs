//! Import bookmarks and history from other browsers (Settings ▸ Bookmarks).
//!
//! - Chromium family (Chrome, Brave, Edge, Arc, Vivaldi, Chromium):
//!   `Bookmarks` (JSON) and `History` (SQLite).
//! - Firefox: `places.sqlite` of the most recently used profile.
//! - Safari (on a Mac): `Bookmarks.plist` and `History.db` (macOS only lets apps read
//!   these with Full Disk Access — the error says so).
//! - Any browser's exported bookmarks file (HTML).
//!
//! SQLite files are read with macOS's own `/usr/bin/sqlite3` (Windows: its
//! own `winsqlite3.dll`) from a copy (the browser may be running and holding
//! locks) — no database library in the app. Imported bookmarks land in an "Imported from …" folder on the
//! bookmarks bar; history merges into ours.

use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::Command;

use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Manager};

use crate::store::{self, Dirty, HistoryEntry, Store};
use crate::{bookmarks, native, tabs};

/// Seconds between 1601-01-01 (Chromium's epoch) and 1970-01-01.
const CHROMIUM_EPOCH_OFFSET: i64 = 11_644_473_600;
/// Seconds between 1970-01-01 and 2001-01-01 (Safari's epoch).
const SAFARI_EPOCH_OFFSET: f64 = 978_307_200.0;
/// At most this many history entries per import.
const HISTORY_LIMIT: usize = 5000;

/// A browser found on this computer.
#[derive(Serialize, Clone)]
pub struct Source {
    pub id: &'static str,
    pub name: &'static str,
}

/// What an import brought in.
#[derive(Serialize, Clone, Default)]
pub struct ImportResult {
    pub bookmarks: usize,
    pub history: usize,
    pub error: Option<String>,
}

/// (id, name, profile dir under ~/Library/Application Support)
#[cfg(not(windows))]
const CHROMIUM: [(&str, &str, &str); 6] = [
    ("chrome", "Google Chrome", "Google/Chrome/Default"),
    ("brave", "Brave", "BraveSoftware/Brave-Browser/Default"),
    ("edge", "Microsoft Edge", "Microsoft Edge/Default"),
    ("arc", "Arc", "Arc/User Data/Default"),
    ("vivaldi", "Vivaldi", "Vivaldi/Default"),
    ("chromium", "Chromium", "Chromium/Default"),
];

/// (id, name, profile dir under %LOCALAPPDATA%)
#[cfg(windows)]
const CHROMIUM: [(&str, &str, &str); 6] = [
    (
        "chrome",
        "Google Chrome",
        r"Google\Chrome\User Data\Default",
    ),
    (
        "edge",
        "Microsoft Edge",
        r"Microsoft\Edge\User Data\Default",
    ),
    (
        "brave",
        "Brave",
        r"BraveSoftware\Brave-Browser\User Data\Default",
    ),
    ("vivaldi", "Vivaldi", r"Vivaldi\User Data\Default"),
    (
        "opera",
        "Opera",
        r"..\Roaming\Opera Software\Opera Stable\Default",
    ),
    ("chromium", "Chromium", r"Chromium\User Data\Default"),
];

fn home(app: &AppHandle) -> PathBuf {
    // (Self-tests: a pretend one, `store::root_dir`.)
    #[cfg(all(windows, debug_assertions))]
    if let Some(dir) = crate::store::scratch_home() {
        return dir;
    }
    app.path().home_dir().unwrap_or_else(|_| PathBuf::from("/"))
}

/// Where other apps keep their data.
fn app_support(app: &AppHandle) -> PathBuf {
    if cfg!(windows) {
        home(app).join(r"AppData\Local")
    } else {
        home(app).join("Library/Application Support")
    }
}

/// The most recently used Firefox profile's `places.sqlite`.
fn firefox_places(app: &AppHandle) -> Option<PathBuf> {
    let dir = if cfg!(windows) {
        home(app).join(r"AppData\Roaming\Mozilla\Firefox\Profiles")
    } else {
        app_support(app).join("Firefox/Profiles")
    };
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("places.sqlite"))
        .filter(|p| p.exists())
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())
}

/// Browsers whose data we can find.
pub fn sources(app: &AppHandle) -> Vec<Source> {
    let support = app_support(app);
    let mut out: Vec<Source> = CHROMIUM
        .iter()
        .filter(|(_, _, dir)| {
            let d = support.join(dir);
            d.join("Bookmarks").exists() || d.join("History").exists()
        })
        .map(|(id, name, _)| Source { id, name })
        .collect();
    if firefox_places(app).is_some() {
        out.push(Source {
            id: "firefox",
            name: "Firefox",
        });
    }
    if cfg!(target_os = "macos") && home(app).join("Library/Safari").exists() {
        out.push(Source {
            id: "safari",
            name: "Safari",
        });
    }
    out
}

/// Import from `source` ("chrome", …, "firefox", "safari", or "html" to
/// pick an exported bookmarks file), history into `profile`.
pub fn run(app: &AppHandle, source: &str, profile: u64) -> ImportResult {
    let result = match source {
        "firefox" => import_firefox(app),
        "safari" => import_safari(app),
        "html" => import_html(app),
        id => match CHROMIUM.iter().find(|(i, _, _)| *i == id) {
            Some((_, name, dir)) => import_chromium(app, name, &app_support(app).join(dir)),
            None => Err(format!("Unknown browser “{id}”.")),
        },
    };
    match result {
        Ok((name, nodes, history)) => {
            let mut r = ImportResult::default();
            {
                let mut s = store::lock(app);
                if !nodes.is_empty() {
                    let folder = s.add_folder(&format!("Imported from {name}"), bookmarks::BAR);
                    r.bookmarks = add_nodes(&mut s, folder, nodes);
                }
                r.history = s.import_history(profile, history);
            }
            store::touch(app, Dirty::Settings);
            store::touch(app, Dirty::History);
            tabs::emit_chrome_data(app);
            crate::dbg_log!(
                "import from {source}: {} bookmarks, {} history",
                r.bookmarks,
                r.history
            );
            r
        }
        Err(e) => ImportResult {
            error: Some(e),
            ..Default::default()
        },
    }
}

/// A bookmark or folder being imported.
#[derive(Debug, PartialEq)]
pub enum Imported {
    Folder(String, Vec<Imported>),
    Bookmark(String, String),
}

fn add_nodes(s: &mut Store, folder: u64, nodes: Vec<Imported>) -> usize {
    let mut n = 0;
    for node in nodes {
        match node {
            Imported::Bookmark(title, url) => {
                if url.starts_with("http://")
                    || url.starts_with("https://")
                    || url.starts_with("file:")
                {
                    s.add_bookmark_in(&title, &url, folder);
                    n += 1;
                }
            }
            Imported::Folder(title, children) => {
                if children.is_empty() {
                    continue;
                }
                let sub = s.add_folder(&title, folder);
                n += add_nodes(s, sub, children);
            }
        }
    }
    n
}

type Loaded = (&'static str, Vec<Imported>, Vec<HistoryEntry>);

// ---- SQLite ----------------------------------------------------------------

/// Run `sql` on a copy of the database at `db` (plus its WAL, so recent
/// changes are in), as JSON rows.
fn sqlite_rows(db: &Path, sql: &str) -> Result<Vec<Value>, String> {
    let tmp = std::env::temp_dir().join(format!("foxlite-import-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);
    let copy = tmp.join("db.sqlite");
    std::fs::copy(db, &copy).map_err(|e| {
        if cfg!(windows) {
            format!("Another program has {} open. Close that browser and try again.", db.display())
        } else if e.kind() == std::io::ErrorKind::PermissionDenied {
            "macOS doesn't let Foxlite read this browser's data. Allow it in System Settings ▸ Privacy & Security ▸ Full Disk Access, or export bookmarks from that browser and import the file.".to_string()
        } else {
            format!("Couldn't read {}: {e}", db.display())
        }
    })?;
    for ext in ["-wal", "-shm"] {
        let side = PathBuf::from(format!("{}{ext}", db.display()));
        if side.exists() {
            let _ = std::fs::copy(&side, tmp.join(format!("db.sqlite{ext}")));
        }
    }
    let rows = query(&copy, sql);
    let _ = std::fs::remove_dir_all(&tmp);
    rows
}

#[cfg(windows)]
fn query(db: &Path, sql: &str) -> Result<Vec<Value>, String> {
    crate::win::sqlite::rows(db, sql)
}

#[cfg(not(windows))]
fn query(db: &Path, sql: &str) -> Result<Vec<Value>, String> {
    let out = Command::new("/usr/bin/sqlite3")
        .arg("-json")
        .arg(db)
        .arg(sql)
        .output()
        .map_err(|e| format!("Couldn't run sqlite3: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    if out.stdout.iter().all(u8::is_ascii_whitespace) {
        return Ok(Vec::new());
    }
    serde_json::from_slice::<Vec<Value>>(&out.stdout).map_err(|e| e.to_string())
}

fn text(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn num(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

// ---- Chromium family ------------------------------------------------------------

fn chromium_nodes(node: &Value) -> Vec<Imported> {
    node.get("children")
        .and_then(Value::as_array)
        .map(|kids| {
            kids.iter()
                .filter_map(|k| match k.get("type").and_then(Value::as_str) {
                    Some("url") => Some(Imported::Bookmark(text(k, "name"), text(k, "url"))),
                    Some("folder") => Some(Imported::Folder(text(k, "name"), chromium_nodes(k))),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Bookmarks bar items at the top; "Other" and "Mobile" as folders.
pub fn parse_chromium_bookmarks(json: &str) -> Vec<Imported> {
    let Ok(v) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let roots = &v["roots"];
    let mut out = chromium_nodes(&roots["bookmark_bar"]);
    for (key, title) in [("other", "Other Bookmarks"), ("synced", "Mobile Bookmarks")] {
        let kids = chromium_nodes(&roots[key]);
        if !kids.is_empty() {
            out.push(Imported::Folder(title.into(), kids));
        }
    }
    out
}

fn import_chromium(app: &AppHandle, name: &'static str, dir: &Path) -> Result<Loaded, String> {
    let _ = app;
    let nodes = std::fs::read_to_string(dir.join("Bookmarks"))
        .map(|j| parse_chromium_bookmarks(&j))
        .unwrap_or_default();
    let history = if dir.join("History").exists() {
        sqlite_rows(
            &dir.join("History"),
            &format!(
                "SELECT url, title, last_visit_time AS t FROM urls WHERE hidden = 0 \
                 ORDER BY last_visit_time DESC LIMIT {HISTORY_LIMIT}"
            ),
        )?
        .iter()
        .map(|r| HistoryEntry {
            url: text(r, "url"),
            title: text(r, "title"),
            ts: ((num(r, "t") / 1e6) as i64 - CHROMIUM_EPOCH_OFFSET).max(0) as u64,
            ..Default::default()
        })
        .collect()
    } else {
        Vec::new()
    };
    if nodes.is_empty() && history.is_empty() {
        return Err(format!("Found no bookmarks or history in {name}."));
    }
    Ok((name, nodes, history))
}

// ---- Firefox --------------------------------------------------------------------

/// Build the tree from `moz_bookmarks` rows (type 1 = bookmark, 2 = folder),
/// starting at the toolbar, with the menu and "Other Bookmarks" as folders.
pub fn firefox_tree(rows: &[Value]) -> Vec<Imported> {
    fn children(rows: &[Value], parent: i64) -> Vec<Imported> {
        rows.iter()
            .filter(|r| r.get("parent").and_then(Value::as_i64) == Some(parent))
            .filter_map(|r| {
                let id = r.get("id").and_then(Value::as_i64)?;
                match r.get("type").and_then(Value::as_i64) {
                    Some(1) => Some(Imported::Bookmark(text(r, "title"), text(r, "url"))),
                    Some(2) => Some(Imported::Folder(text(r, "title"), children(rows, id))),
                    _ => None,
                }
            })
            .collect()
    }
    let root_id = |guid: &str| {
        rows.iter()
            .find(|r| text(r, "guid") == guid)
            .and_then(|r| r.get("id").and_then(Value::as_i64))
    };
    let mut out = root_id("toolbar_____")
        .map(|id| children(rows, id))
        .unwrap_or_default();
    for (guid, title) in [
        ("menu________", "Bookmarks Menu"),
        ("unfiled_____", "Other Bookmarks"),
    ] {
        if let Some(id) = root_id(guid) {
            let kids = children(rows, id);
            if !kids.is_empty() {
                out.push(Imported::Folder(title.into(), kids));
            }
        }
    }
    out
}

fn import_firefox(app: &AppHandle) -> Result<Loaded, String> {
    let places = firefox_places(app).ok_or("Found no Firefox profile.")?;
    let rows = sqlite_rows(
        &places,
        "SELECT b.id, b.type, b.parent, b.position, b.title, b.guid, p.url \
         FROM moz_bookmarks b LEFT JOIN moz_places p ON b.fk = p.id \
         ORDER BY b.parent, b.position",
    )?;
    let history = sqlite_rows(
        &places,
        &format!(
            "SELECT url, title, last_visit_date AS t FROM moz_places \
             WHERE last_visit_date IS NOT NULL AND hidden = 0 \
             ORDER BY last_visit_date DESC LIMIT {HISTORY_LIMIT}"
        ),
    )?
    .iter()
    .map(|r| HistoryEntry {
        url: text(r, "url"),
        title: text(r, "title"),
        ts: (num(r, "t") / 1e6) as u64,
        ..Default::default()
    })
    .collect();
    Ok(("Firefox", firefox_tree(&rows), history))
}

// ---- Safari ---------------------------------------------------------------------

fn safari_nodes(list: &Value) -> Vec<Imported> {
    list.get("Children")
        .and_then(Value::as_array)
        .map(|kids| {
            kids.iter()
                .filter_map(|k| match k.get("WebBookmarkType").and_then(Value::as_str) {
                    Some("WebBookmarkTypeLeaf") => Some(Imported::Bookmark(
                        k.get("URIDictionary")
                            .map(|d| text(d, "title"))
                            .unwrap_or_default(),
                        text(k, "URLString"),
                    )),
                    Some("WebBookmarkTypeList") => {
                        let title = text(k, "Title");
                        // Reading List is not bookmarks.
                        (title != "com.apple.ReadingList")
                            .then(|| Imported::Folder(title, safari_nodes(k)))
                    }
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Safari's tree: the Favorites bar ("BookmarksBar") at the top, the rest
/// ("BookmarksMenu", user folders) as folders.
pub fn parse_safari(plist: &Value) -> Vec<Imported> {
    let mut out = Vec::new();
    for node in safari_nodes(plist) {
        match node {
            Imported::Folder(title, kids) if title == "BookmarksBar" => out.extend(kids),
            Imported::Folder(title, kids) if title == "BookmarksMenu" => {
                out.push(Imported::Folder("Bookmarks Menu".into(), kids))
            }
            other => out.push(other),
        }
    }
    out
}

fn import_safari(app: &AppHandle) -> Result<Loaded, String> {
    let dir = home(app).join("Library/Safari");
    let denied = "macOS only lets apps read Safari’s data with Full Disk Access (System Settings ▸ Privacy & Security ▸ Full Disk Access). Or, in Safari, choose File ▸ Export ▸ Bookmarks… and import that file here.";
    let plist = dir.join("Bookmarks.plist");
    if std::fs::File::open(&plist).is_err() {
        return Err(denied.into());
    }
    let nodes = native::read_plist(&plist)
        .map(|v| parse_safari(&v))
        .unwrap_or_default();
    let history = sqlite_rows(
        &dir.join("History.db"),
        &format!(
            "SELECT i.url, v.title, v.visit_time AS t FROM history_visits v \
             JOIN history_items i ON v.history_item = i.id \
             ORDER BY v.visit_time DESC LIMIT {HISTORY_LIMIT}"
        ),
    )
    .unwrap_or_default()
    .iter()
    .map(|r| HistoryEntry {
        url: text(r, "url"),
        title: text(r, "title"),
        ts: (num(r, "t") + SAFARI_EPOCH_OFFSET).max(0.0) as u64,
        ..Default::default()
    })
    .collect();
    Ok(("Safari", nodes, history))
}

// ---- bookmarks HTML file -------------------------------------------------------

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&amp;", "&")
}

/// The value of attribute `name` in a start tag (case-insensitive).
fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let at = lower.find(&format!("{name}=\""))? + name.len() + 2;
    let end = tag[at..].find('"')?;
    Some(unescape(&tag[at..at + end]))
}

/// Parse the "Netscape bookmarks file" every browser exports: `<H3>` names
/// a folder whose `<DL>` follows; `<A HREF>` is a bookmark.
pub fn parse_bookmarks_html(html: &str) -> Vec<Imported> {
    // Stack of (folder title, children); the bottom is the file itself.
    let mut stack: Vec<(String, Vec<Imported>)> = vec![(String::new(), Vec::new())];
    let mut pending: Option<String> = None;
    let lower = html.to_ascii_lowercase();
    let mut i = 0;
    while let Some(off) = lower[i..].find('<') {
        let start = i + off;
        let Some(close) = lower[start..].find('>') else {
            break;
        };
        let end = start + close + 1;
        let tag = &lower[start..end];
        if tag.starts_with("<h3") {
            let text_end = lower[end..].find("</h3>").map_or(end, |e| end + e);
            pending = Some(unescape(html[end..text_end].trim()));
            i = text_end;
            continue;
        } else if tag.starts_with("<dl") {
            stack.push((pending.take().unwrap_or_default(), Vec::new()));
        } else if tag.starts_with("</dl") {
            if stack.len() > 1 {
                let (title, kids) = stack.pop().unwrap_or_default();
                if let Some(parent) = stack.last_mut() {
                    parent.1.push(Imported::Folder(title, kids));
                }
            }
        } else if tag.starts_with("<a ") {
            let text_end = lower[end..].find("</a>").map_or(end, |e| end + e);
            if let Some(href) = attr(&html[start..end], "href") {
                let title = unescape(html[end..text_end].trim());
                if let Some(top) = stack.last_mut() {
                    top.1.push(Imported::Bookmark(title, href));
                }
            }
            i = text_end;
            continue;
        }
        i = end;
    }
    while stack.len() > 1 {
        let (title, kids) = stack.pop().unwrap_or_default();
        if let Some(parent) = stack.last_mut() {
            parent.1.push(Imported::Folder(title, kids));
        }
    }
    // The file's outer <DL> (and an exported "Bookmarks Bar" folder) is not a
    // folder of its own.
    let mut nodes = stack.pop().map(|s| s.1).unwrap_or_default();
    loop {
        match nodes.as_slice() {
            [Imported::Folder(t, _)]
                if t.is_empty() || t == "Bookmarks Bar" || t == "Favorites bar" =>
            {
                if let Some(Imported::Folder(_, kids)) = nodes.pop() {
                    nodes = kids;
                }
            }
            _ => break,
        }
    }
    nodes
}

fn import_html(app: &AppHandle) -> Result<Loaded, String> {
    let _ = app;
    let path = native::open_file_dialog(&[]).ok_or("Cancelled.")?;
    import_html_file(Path::new(&path))
}

pub fn import_html_file(path: &Path) -> Result<Loaded, String> {
    let html = std::fs::read_to_string(path).map_err(|e| format!("Couldn't read the file: {e}"))?;
    let nodes = parse_bookmarks_html(&html);
    if nodes.is_empty() {
        return Err("That file has no bookmarks in it.".into());
    }
    Ok(("a bookmarks file", nodes, Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chromium_bookmarks_parse() {
        let j = r#"{"roots":{"bookmark_bar":{"children":[
            {"type":"url","name":"A","url":"https://a.com/"},
            {"type":"folder","name":"F","children":[{"type":"url","name":"B","url":"https://b.com/"}]}]},
            "other":{"children":[{"type":"url","name":"C","url":"https://c.com/"}]},
            "synced":{"children":[]}}}"#;
        let n = parse_chromium_bookmarks(j);
        assert_eq!(
            n[0],
            Imported::Bookmark("A".into(), "https://a.com/".into())
        );
        assert!(matches!(&n[1], Imported::Folder(t, k) if t == "F" && k.len() == 1));
        assert!(matches!(&n[2], Imported::Folder(t, _) if t == "Other Bookmarks"));
        assert_eq!(n.len(), 3, "empty Mobile folder skipped");
    }

    #[test]
    fn html_bookmarks_parse() {
        let html = r#"<!DOCTYPE NETSCAPE-Bookmark-file-1>
<DL><p>
    <DT><H3 PERSONAL_TOOLBAR_FOLDER="true">Bookmarks Bar</H3>
    <DL><p>
        <DT><A HREF="https://a.com/" ADD_DATE="1">A &amp; co</A>
        <DT><H3>Dev</H3>
        <DL><p>
            <DT><A href="https://b.com/?x=1&amp;y=2">B</A>
        </DL><p>
    </DL><p>
</DL><p>"#;
        let n = parse_bookmarks_html(html);
        assert_eq!(
            n[0],
            Imported::Bookmark("A & co".into(), "https://a.com/".into())
        );
        assert_eq!(
            n[1],
            Imported::Folder(
                "Dev".into(),
                vec![Imported::Bookmark(
                    "B".into(),
                    "https://b.com/?x=1&y=2".into()
                )]
            )
        );
        // Round trip through our own export.
        let mut s = Store::default();
        add_nodes(&mut s, bookmarks::BAR, n);
        let again = parse_bookmarks_html(&bookmarks::export_html(&s));
        assert_eq!(again.len(), 2);
    }

    #[test]
    fn firefox_tree_parse() {
        let rows: Vec<Value> = serde_json::from_str(
            r#"[{"id":1,"type":2,"parent":0,"title":"","guid":"root________","url":null},
                {"id":3,"type":2,"parent":1,"title":"toolbar","guid":"toolbar_____","url":null},
                {"id":5,"type":2,"parent":1,"title":"unfiled","guid":"unfiled_____","url":null},
                {"id":10,"type":1,"parent":3,"title":"A","guid":"x","url":"https://a.com/"},
                {"id":11,"type":2,"parent":3,"title":"F","guid":"y","url":null},
                {"id":12,"type":1,"parent":11,"title":"B","guid":"z","url":"https://b.com/"},
                {"id":13,"type":1,"parent":5,"title":"C","guid":"w","url":"https://c.com/"}]"#,
        )
        .unwrap();
        let n = firefox_tree(&rows);
        assert_eq!(
            n[0],
            Imported::Bookmark("A".into(), "https://a.com/".into())
        );
        assert!(matches!(&n[1], Imported::Folder(t, k) if t == "F" && k.len() == 1));
        assert!(matches!(&n[2], Imported::Folder(t, _) if t == "Other Bookmarks"));
    }

    #[test]
    fn safari_plist_parse() {
        let v: Value = serde_json::from_str(
            r#"{"Children":[
                {"WebBookmarkType":"WebBookmarkTypeList","Title":"BookmarksBar","Children":[
                    {"WebBookmarkType":"WebBookmarkTypeLeaf","URLString":"https://a.com/","URIDictionary":{"title":"A"}}]},
                {"WebBookmarkType":"WebBookmarkTypeList","Title":"com.apple.ReadingList","Children":[]},
                {"WebBookmarkType":"WebBookmarkTypeList","Title":"BookmarksMenu","Children":[
                    {"WebBookmarkType":"WebBookmarkTypeLeaf","URLString":"https://b.com/","URIDictionary":{"title":"B"}}]}]}"#,
        )
        .unwrap();
        let n = parse_safari(&v);
        assert_eq!(
            n[0],
            Imported::Bookmark("A".into(), "https://a.com/".into())
        );
        assert!(matches!(&n[1], Imported::Folder(t, k) if t == "Bookmarks Menu" && k.len() == 1));
        assert_eq!(n.len(), 2, "reading list skipped");
    }
}
