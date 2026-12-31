//! Bookmarks: folders (nested; folder 0 is the bookmarks bar), editing,
//! moving, the bookmarks bar's folder menus and right-click menus, and
//! export to the standard bookmarks HTML file every browser can import.
//! Importing from other browsers is in `import.rs`.

use serde::Serialize;
use tauri::{AppHandle, LogicalPosition, Manager};
use url::Url;

use crate::store::{self, Bookmark, BookmarkFolder, Dirty, Store};
use crate::{menu, native, tabs, url_util};

/// The bookmarks bar is folder 0.
pub const BAR: u64 = 0;

impl Store {
    /// Next unused id among bookmarks and folders.
    pub fn next_bookmark_id(&self) -> u64 {
        let b = self.bookmarks.iter().map(|b| b.id).max().unwrap_or(0);
        let f = self.folders.iter().map(|f| f.id).max().unwrap_or(0);
        b.max(f) + 1
    }

    /// Add a bookmark to `folder`; returns its id.
    pub fn add_bookmark_in(&mut self, title: &str, url: &str, folder: u64) -> u64 {
        let id = self.next_bookmark_id();
        self.bookmarks.push(Bookmark {
            id,
            title: title.to_string(),
            url: url_util::plain(url).into_owned(),
            folder,
        });
        id
    }

    pub fn add_folder(&mut self, title: &str, parent: u64) -> u64 {
        let id = self.next_bookmark_id();
        self.folders.push(BookmarkFolder {
            id,
            title: title.to_string(),
            parent,
        });
        id
    }

    pub fn edit_bookmark(&mut self, id: u64, title: &str, url: &str) -> bool {
        match self.bookmarks.iter_mut().find(|b| b.id == id) {
            Some(b) => {
                b.title = title.to_string();
                b.url = url_util::plain(url).into_owned();
                true
            }
            None => false,
        }
    }

    pub fn remove_bookmark_id(&mut self, id: u64) {
        self.bookmarks.retain(|b| b.id != id);
    }

    pub fn rename_folder(&mut self, id: u64, title: &str) {
        if let Some(f) = self.folders.iter_mut().find(|f| f.id == id) {
            f.title = title.to_string();
        }
    }

    /// Is `id` (a folder) `ancestor` or inside it?
    fn folder_within(&self, mut id: u64, ancestor: u64) -> bool {
        for _ in 0..1000 {
            if id == ancestor {
                return true;
            }
            match self.folders.iter().find(|f| f.id == id) {
                Some(f) if id != BAR => id = f.parent,
                _ => return false,
            }
        }
        false
    }

    /// Remove a folder with everything inside it.
    pub fn remove_folder(&mut self, id: u64) {
        if id == BAR {
            return;
        }
        let doomed: Vec<u64> = self
            .folders
            .iter()
            .filter(|f| self.folder_within(f.id, id))
            .map(|f| f.id)
            .collect();
        self.folders.retain(|f| !doomed.contains(&f.id));
        self.bookmarks.retain(|b| !doomed.contains(&b.folder));
    }

    /// Move bookmark `id` into `folder`, before the bookmark `before` (or
    /// to the end).
    pub fn move_bookmark(&mut self, id: u64, folder: u64, before: Option<u64>) -> bool {
        if folder != BAR && !self.folders.iter().any(|f| f.id == folder) {
            return false;
        }
        let Some(i) = self.bookmarks.iter().position(|b| b.id == id) else {
            return false;
        };
        let mut b = self.bookmarks.remove(i);
        b.folder = folder;
        let at = before
            .and_then(|x| self.bookmarks.iter().position(|o| o.id == x))
            .unwrap_or(self.bookmarks.len());
        self.bookmarks.insert(at, b);
        true
    }

    /// Move folder `id` into `parent` (not into itself or its own subfolders).
    pub fn move_folder(&mut self, id: u64, parent: u64) -> bool {
        if id == BAR || self.folder_within(parent, id) {
            return false;
        }
        match self.folders.iter_mut().find(|f| f.id == id) {
            Some(f) => {
                f.parent = parent;
                true
            }
            None => false,
        }
    }
}

/// A node of the bookmarks tree (Settings ▸ Bookmarks, folder menus).
#[derive(Serialize, Clone, Debug)]
pub struct Node {
    pub id: u64,
    /// "folder" | "bookmark"
    pub kind: &'static str,
    pub title: String,
    pub url: String,
    pub favicon: String,
    pub children: Vec<Node>,
}

/// The tree under `folder`: subfolders first (in creation order), then
/// bookmarks (in their order).
pub fn tree(s: &Store, folder: u64) -> Vec<Node> {
    let mut out: Vec<Node> = s
        .folders
        .iter()
        .filter(|f| f.parent == folder && f.id != folder)
        .map(|f| Node {
            id: f.id,
            kind: "folder",
            title: f.title.clone(),
            url: String::new(),
            favicon: String::new(),
            children: tree(s, f.id),
        })
        .collect();
    out.extend(
        s.bookmarks
            .iter()
            .filter(|b| b.folder == folder)
            .map(|b| Node {
                id: b.id,
                kind: "bookmark",
                title: b.title.clone(),
                url: b.url.clone(),
                favicon: s.favicon_for(&b.url).unwrap_or_default(),
                children: Vec::new(),
            }),
    );
    out
}

/// What the bookmarks bar shows: its folders and bookmarks (one level).
pub fn bar_items(s: &Store) -> Vec<Node> {
    tree(s, BAR)
        .into_iter()
        .map(|mut n| {
            n.children.clear();
            n
        })
        .collect()
}

/// What is right in `folder`, for a page of the ☰ panel.
#[cfg(windows)]
pub fn listed(s: &Store, folder: u64) -> Vec<Node> {
    let mut nodes = tree(s, folder);
    for n in &mut nodes {
        n.children.clear();
    }
    nodes
}

/// Is there a bookmarks bar? Not without anything on it.
pub fn bar_shown(s: &Store) -> bool {
    s.settings.show_bookmarks_bar && !bar_items(s).is_empty()
}

fn changed(app: &AppHandle) {
    store::touch(app, Dirty::Settings);
    tabs::emit_chrome_data(app);
}

// ---- edits from the UI ---------------------------------------------------------

pub fn add_folder(app: &AppHandle, title: &str, parent: u64) -> u64 {
    let id = store::lock(app).add_folder(title, parent);
    changed(app);
    id
}

pub fn edit(app: &AppHandle, id: u64, title: &str, url: &str) {
    let ok = !url.trim().is_empty() && store::lock(app).edit_bookmark(id, title.trim(), url.trim());
    if ok {
        changed(app);
    }
}

pub fn remove(app: &AppHandle, id: u64) {
    store::lock(app).remove_bookmark_id(id);
    changed(app);
}

pub fn rename_folder(app: &AppHandle, id: u64, title: &str) {
    store::lock(app).rename_folder(id, title.trim());
    changed(app);
}

pub fn remove_folder(app: &AppHandle, id: u64) {
    store::lock(app).remove_folder(id);
    changed(app);
}

pub fn move_bookmark(app: &AppHandle, id: u64, folder: u64, before: Option<u64>) {
    if store::lock(app).move_bookmark(id, folder, before) {
        changed(app);
    }
}

pub fn move_folder(app: &AppHandle, id: u64, parent: u64) {
    if store::lock(app).move_folder(id, parent) {
        changed(app);
    }
}

// ---- bookmarks bar menus ---------------------------------------------------------

/// A folder on the bookmarks bar was clicked: its contents as a native menu
/// (subfolders as submenus) under the folder.
pub fn show_folder_menu(app: &AppHandle, folder: u64, x: f64, y: f64) {
    let nodes = tree(&store::lock(app), folder);
    let Some(window) = app.get_window(&tabs::focused_win(app)) else {
        return;
    };
    if let Ok(m) = menu::build_bookmark_folder_menu(app, folder, &nodes) {
        let _ = window.popup_menu_at(&m, LogicalPosition::new(x, y));
    }
}

/// Right-click on a bookmarks-bar item.
pub fn show_item_menu(app: &AppHandle, id: u64, x: f64, y: f64) {
    let is_folder = store::lock(app).folders.iter().any(|f| f.id == id);
    let Some(window) = app.get_window(&tabs::focused_win(app)) else {
        return;
    };
    if let Ok(m) = menu::build_bookmark_item_menu(app, id, is_folder) {
        let _ = window.popup_menu_at(&m, LogicalPosition::new(x, y));
    }
}

fn url_of(app: &AppHandle, id: u64) -> Option<Url> {
    let s = store::lock(app);
    let b = s.bookmarks.iter().find(|b| b.id == id)?;
    Url::parse(&b.url).ok()
}

/// Every bookmark URL in a folder (and its subfolders).
fn urls_in(s: &Store, folder: u64) -> Vec<Url> {
    let mut out: Vec<Url> = s
        .bookmarks
        .iter()
        .filter(|b| b.folder == folder)
        .filter_map(|b| Url::parse(&b.url).ok())
        .collect();
    for f in s
        .folders
        .iter()
        .filter(|f| f.parent == folder && f.id != folder)
    {
        out.extend(urls_in(s, f.id));
    }
    out
}

/// A `bm…` menu item: `bm-open-<id>` (folder menu), `bm-openall-<folder>`,
/// `bmctx-<action>-<id>` (right-click).
pub fn handle_menu(app: &AppHandle, item: &str) {
    let Some((action, id)) = item
        .rsplit_once('-')
        .and_then(|(a, id)| Some((a, id.parse::<u64>().ok()?)))
    else {
        return;
    };
    match action {
        "bm-open" | "bmctx-open" => {
            if let Some(u) = url_of(app, id) {
                tabs::navigate_active(app, u);
                tabs::focus_page(app);
            }
        }
        // Chrome-level, like a middle-click on the bar: the new tab is
        // private when the tab in front is (`tabs::opens_private`).
        "bmctx-newtab" => {
            if let Some(u) = url_of(app, id) {
                tabs::open_external_as(app, u, tabs::active_private(app));
            }
        }
        "bmctx-newwindow" => {
            if let (Some(u), Some(win)) =
                (url_of(app, id), crate::windows::create_window(app, None))
            {
                tabs::open_url_in(app, &win, u, false);
            }
        }
        "bmctx-private" => {
            if let Some(u) = url_of(app, id) {
                tabs::open_external_as(app, u, true);
            }
        }
        "bmctx-edit" => edit_dialog(app, id),
        "bmctx-delete" => remove(app, id),
        "bm-openall" | "bmfctx-openall" => {
            let urls = urls_in(&store::lock(app), id);
            let private = tabs::active_private(app);
            for u in urls.into_iter().take(50) {
                tabs::open_external_as(app, u, private);
            }
        }
        "bmfctx-delete" => remove_folder(app, id),
        "bmfctx-manage" => crate::profiles::open_settings_at(app, "bookmarks"),
        _ => {}
    }
}

/// "Edit…" on a bookmark: a native sheet with name + address.
fn edit_dialog(app: &AppHandle, id: u64) {
    let current = {
        let s = store::lock(app);
        s.bookmarks
            .iter()
            .find(|b| b.id == id)
            .map(|b| (b.title.clone(), b.url.clone()))
    };
    let Some((title, url)) = current else {
        return;
    };
    let Some(window) = app.get_window(&tabs::focused_win(app)) else {
        return;
    };
    let h = app.clone();
    native::edit_bookmark_sheet(
        &window,
        title,
        url,
        Box::new(move |result| {
            if let Some((t, u)) = result {
                edit(&h, id, &t, &u);
            }
        }),
    );
}

// ---- export ----------------------------------------------------------------------

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The standard "Netscape bookmarks file" every browser imports.
pub fn export_html(s: &Store) -> String {
    fn write(out: &mut String, nodes: &[Node], depth: usize) {
        let pad = "    ".repeat(depth);
        for n in nodes {
            if n.kind == "folder" {
                out.push_str(&format!(
                    "{pad}<DT><H3>{}</H3>\n{pad}<DL><p>\n",
                    escape(&n.title)
                ));
                write(out, &n.children, depth + 1);
                out.push_str(&format!("{pad}</DL><p>\n"));
            } else {
                out.push_str(&format!(
                    "{pad}<DT><A HREF=\"{}\">{}</A>\n",
                    escape(&n.url),
                    escape(&n.title)
                ));
            }
        }
    }
    let mut out = String::from(
        "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n\
         <!-- This is an automatically generated file. It will be read and overwritten. DO NOT EDIT! -->\n\
         <META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n\
         <TITLE>Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n<DL><p>\n",
    );
    out.push_str("    <DT><H3 PERSONAL_TOOLBAR_FOLDER=\"true\">Bookmarks Bar</H3>\n    <DL><p>\n");
    write(&mut out, &tree(s, BAR), 2);
    out.push_str("    </DL><p>\n</DL><p>\n");
    out
}

/// Settings ▸ Bookmarks ▸ Export: save panel, then write the file. Returns
/// the path written.
pub fn export(app: &AppHandle) -> Option<String> {
    let path = native::save_file_dialog("bookmarks.html")?;
    let html = export_html(&store::lock(app));
    std::fs::write(&path, html).ok()?;
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        let mut s = Store::default();
        let dev = s.add_folder("Dev", BAR);
        let rust = s.add_folder("Rust", dev);
        s.add_bookmark_in("Docs", "https://doc.rust-lang.org/", rust);
        s.add_bookmark_in("News", "https://news.ycombinator.com/", BAR);
        s
    }

    #[test]
    fn an_empty_bar_takes_no_room() {
        let mut s = Store::default();
        assert!(s.settings.show_bookmarks_bar && !bar_shown(&s));
        s.add_bookmark("News", "https://news.ycombinator.com/");
        assert!(bar_shown(&s));
        s.settings.show_bookmarks_bar = false;
        assert!(!bar_shown(&s));
    }

    #[test]
    fn folders_nest_and_delete_recursively() {
        let mut s = store();
        let t = tree(&s, BAR);
        assert_eq!(t[0].title, "Dev");
        assert_eq!(t[0].children[0].title, "Rust");
        assert_eq!(
            t[0].children[0].children[0].url,
            "https://doc.rust-lang.org/"
        );
        assert_eq!(t[1].title, "News");
        assert_eq!(bar_items(&s).len(), 2);
        let dev = t[0].id;
        let rust = t[0].children[0].id;
        assert!(
            !s.move_folder(dev, rust),
            "no folder inside its own subfolder"
        );
        s.remove_folder(dev);
        assert!(s.folders.is_empty());
        assert_eq!(s.bookmarks.len(), 1);
    }

    #[test]
    fn bookmarks_move_and_export() {
        let mut s = store();
        let news = s.bookmarks.iter().find(|b| b.title == "News").unwrap().id;
        let docs = s.bookmarks.iter().find(|b| b.title == "Docs").unwrap().id;
        let rust = s.folders.iter().find(|f| f.title == "Rust").unwrap().id;
        assert!(s.move_bookmark(news, rust, Some(docs)));
        let titles: Vec<_> = s.bookmarks.iter().map(|b| b.title.as_str()).collect();
        assert_eq!(titles, ["News", "Docs"]);
        assert!(!s.move_bookmark(news, 999, None), "unknown folder");
        s.edit_bookmark(news, "HN & co", "https://news.ycombinator.com/");
        let html = export_html(&s);
        assert!(html.contains("<DT><H3>Rust</H3>"));
        assert!(html.contains("HN &amp; co"));
        assert!(html.starts_with("<!DOCTYPE NETSCAPE-Bookmark-file-1>"));
    }
}
