//! Passwords in and out as CSV: what Chrome, Edge, Brave, Firefox, Safari /
//! Apple Passwords, 1Password and Bitwarden export and import. Columns are
//! found by their header names, so their order doesn't matter.

use zeroize::Zeroizing;

use super::site::Site;
use super::vault::{Login, Secret};

/// One password from a file.
pub struct Row {
    pub site: Site,
    /// A browser prompt's login: its realm (Foxlite's own exports only).
    pub realm: Option<String>,
    pub user: String,
    pub pass: Secret,
}

/// A read file: the usable rows and how many weren't (no password, no web
/// address…).
pub struct Import {
    pub rows: Vec<Row>,
    pub skipped: usize,
}

/// How the export marks a browser prompt's login in its note column.
const PROMPT: &str = "Login prompt: ";

/// Larger files than this aren't password exports.
pub const MAX_BYTES: u64 = 20 * 1024 * 1024;

/// Split CSV text into records (RFC 4180: quoted fields may hold commas,
/// quotes and line breaks). `None`: a quoted field doesn't end where a field
/// ends — the file is cut off, or a quote mark in it isn't doubled. Reading on
/// would put the rest of the file, other sites' passwords included, into one
/// login's password.
fn records(text: &str) -> Option<Vec<Zeroizing<Vec<String>>>> {
    let mut out = Vec::new();
    let (mut row, mut field) = (Zeroizing::new(Vec::new()), String::new());
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' if quoted => {
                if !matches!(chars.peek(), None | Some(',' | '\n' | '\r')) {
                    return None;
                }
                quoted = false;
            }
            '"' if field.is_empty() => quoted = true,
            ',' if !quoted => row.push(std::mem::take(&mut field)),
            '\r' if !quoted && chars.peek() == Some(&'\n') => {}
            '\n' if !quoted => {
                row.push(std::mem::take(&mut field));
                out.push(std::mem::replace(&mut row, Zeroizing::new(Vec::new())));
            }
            c => field.push(c),
        }
    }
    if quoted {
        return None;
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        out.push(row);
    }
    out.retain(|r| r.iter().any(|f| !f.trim().is_empty()));
    Some(out)
}

/// Read a password export. An error is a sentence for the user.
pub fn read(text: &str) -> Result<Import, String> {
    let records = records(text.trim_start_matches('\u{feff}')).ok_or(
        "The file is damaged or cut off (a quoted field doesn't end). Nothing \
         was imported: export it again.",
    )?;
    let Some((header, rows)) = records.split_first() else {
        return Err("The file is empty.".into());
    };
    let column = |names: &[&str]| {
        header.iter().position(|h| {
            let h = h.trim().to_lowercase();
            names.contains(&h.as_str())
        })
    };
    let (Some(url), Some(pass)) = (
        column(&["url", "website", "login_uri", "web site", "origin", "urls"]),
        column(&["password", "login_password"]),
    ) else {
        return Err(
            "This doesn't look like a password export: it needs a header line \
                    with “url”, “username” and “password” columns."
                .into(),
        );
    };
    let user = column(&[
        "username",
        "login_username",
        "user name",
        "user",
        "login",
        "email",
    ]);
    let note = column(&["note"]);
    let mut out = Import {
        rows: Vec::new(),
        skipped: 0,
    };
    for r in rows {
        let get = |i: usize| r.get(i).map(String::as_str).unwrap_or_default();
        // Bitwarden puts several addresses in one field.
        let site = get(url).split([',', '\n']).find_map(|u| {
            Site::parse(u).or_else(|| Site::typed(u).filter(|s| s.name().contains('.')))
        });
        match site {
            Some(site) if !get(pass).is_empty() => out.rows.push(Row {
                site,
                realm: note
                    .and_then(|n| get(n).strip_prefix(PROMPT))
                    .map(str::to_string),
                user: user.map(get).unwrap_or_default().trim().to_string(),
                pass: Secret::new(get(pass)),
            }),
            _ => out.skipped += 1,
        }
    }
    Ok(out)
}

/// Append one field, quoted when it has to be.
fn put(out: &mut Secret, s: &str) {
    if s.contains([',', '"', '\n', '\r']) || s.starts_with(' ') || s.ends_with(' ') {
        out.push("\"");
        for (i, part) in s.split('"').enumerate() {
            if i > 0 {
                out.push("\"\"");
            }
            out.push(part);
        }
        out.push("\"");
    } else {
        out.push(s);
    }
}

/// The export (Chrome's columns, which the others import too).
pub fn write<'a>(logins: impl Iterator<Item = (Site, &'a Login)>) -> Secret {
    let mut out = Secret::new("name,url,username,password,note\n");
    for (site, l) in logins {
        let note = l.realm.as_ref().map(|r| format!("{PROMPT}{r}"));
        let url = format!("{}/", site.origin());
        let fields = [&site.name(), &url, &l.user, l.pass.show()];
        for f in fields {
            put(&mut out, f);
            out.push(",");
        }
        put(&mut out, note.as_deref().unwrap_or_default());
        out.push("\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(i: &Import) -> Vec<(String, String, String)> {
        i.rows
            .iter()
            .map(|r| (r.site.origin(), r.user.clone(), r.pass.show().to_string()))
            .collect()
    }

    fn t(a: &str, b: &str, c: &str) -> (String, String, String) {
        (a.into(), b.into(), c.into())
    }

    #[test]
    fn reads_the_common_exports() {
        // Chrome.
        let i = read("name,url,username,password,note\r\nExample,https://example.com/login,me@x.example,\"a,\"\"b\"\"\",\r\n").unwrap();
        assert_eq!(
            flat(&i),
            [t("https://example.com", "me@x.example", "a,\"b\"")]
        );
        // Safari / Apple Passwords.
        let i = read("\u{feff}Title,URL,Username,Password,Notes,OTPAuth\nEx,https://example.com/,me,pw,\"two\nlines\",\n").unwrap();
        assert_eq!(flat(&i), [t("https://example.com", "me", "pw")]);
        // Firefox.
        let i = read("\"url\",\"username\",\"password\",\"httpRealm\",\"formActionOrigin\"\n\"http://router.local\",\"admin\",\"x\",,\"\"").unwrap();
        assert_eq!(flat(&i), [t("http://router.local", "admin", "x")]);
        // Bitwarden.
        let i = read("folder,favorite,type,name,notes,fields,reprompt,login_uri,login_username,login_password,login_totp\n,,login,Ex,,,0,\"example.com,https://b.example\",me,pw,\n,,note,Card,,,0,,,,\n").unwrap();
        assert_eq!(flat(&i), [t("https://example.com", "me", "pw")]);
        assert_eq!(i.skipped, 1);
    }

    #[test]
    fn refuses_what_is_not_an_export() {
        assert!(read("").is_err());
        assert!(read("hello world\nfoo,bar").is_err());
        let i =
            read("url,username,password\nandroid://abc@com.app/,me,pw\nhttps://a.example,me,\n")
                .unwrap();
        assert!(i.rows.is_empty());
        assert_eq!(i.skipped, 2);
    }

    /// It would put other sites' passwords into one login.
    #[test]
    fn a_cut_off_or_misquoted_file_is_an_error() {
        // An exporter that didn't quote a password starting with a quote
        // mark: everything after it is swallowed.
        let text = "url,username,password\nhttps://a.example,me,\"abc\nhttps://b.example,me,pw2\nhttps://c.example,me,pw3\n";
        let r = read(text).map(|i| (flat(&i), i.skipped));
        assert!(r.is_err(), "{r:?}");
        // Cut off in the last row; and swallowed up to the next quoted field.
        for bad in [
            "url,username,password\nhttps://a.example,me,\"a,b\"\nhttps://b.example,me,\"pw",
            "url,username,password\nhttps://a.example,me,\"abc\nhttps://b.example,me,\"p,w\"\n",
        ] {
            assert!(read(bad).is_err(), "{bad}");
        }
        assert_eq!(
            read("url,password\r\nhttps://a.example,\"\"\"\"\r\n")
                .unwrap()
                .rows
                .len(),
            1
        );
    }

    #[test]
    fn an_export_reads_back() {
        let login = |id, realm: Option<&str>, user: &str, pass: &str| Login {
            id,
            site: "https://example.com".into(),
            realm: realm.map(str::to_string),
            user: user.into(),
            pass: Secret::new(pass),
            changed: 0,
            used: 0,
            old: None,
        };
        let logins = [
            login(1, None, "=me", " a\"b,c\nd "),
            login(2, Some("The \"Router\""), "admin", "pw"),
        ];
        let text = write(logins.iter().map(|l| (l.site().unwrap(), l)));
        let back = read(text.show()).unwrap();
        assert_eq!(
            flat(&back),
            [
                t("https://example.com", "=me", " a\"b,c\nd "),
                t("https://example.com", "admin", "pw")
            ]
        );
        assert_eq!(back.rows[0].realm, None);
        assert_eq!(back.rows[1].realm.as_deref(), Some("The \"Router\""));
    }
}
