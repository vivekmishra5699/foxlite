//! Passwords in and out as CSV: what Chrome, Edge, Brave, Firefox, Safari /
//! Apple Passwords, 1Password and Bitwarden export and import. Columns are
//! found by their header names, so their order doesn't matter.

use super::site::Site;
use super::vault::Secret;

/// One password from a file.
pub struct Row {
    pub site: Site,
    pub user: String,
    pub pass: Secret,
}

/// A read file: the usable rows and how many weren't (no password, no web
/// address…).
pub struct Import {
    pub rows: Vec<Row>,
    pub skipped: usize,
}

/// Larger files than this aren't password exports.
pub const MAX_BYTES: u64 = 20 * 1024 * 1024;

/// Split CSV text into records (RFC 4180: quoted fields may hold commas,
/// quotes and line breaks).
fn records(text: &str) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    let (mut row, mut field) = (Vec::new(), String::new());
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' if quoted => quoted = false,
            '"' if field.is_empty() => quoted = true,
            ',' if !quoted => row.push(std::mem::take(&mut field)),
            '\r' if !quoted && chars.peek() == Some(&'\n') => {}
            '\n' if !quoted => {
                row.push(std::mem::take(&mut field));
                out.push(std::mem::take(&mut row));
            }
            c => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        out.push(row);
    }
    out.retain(|r| r.iter().any(|f| !f.trim().is_empty()));
    out
}

/// Read a password export. An error is a sentence for the user.
pub fn read(text: &str) -> Result<Import, String> {
    let records = records(text.trim_start_matches('\u{feff}'));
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
                user: user.map(get).unwrap_or_default().trim().to_string(),
                pass: Secret::new(get(pass)),
            }),
            _ => out.skipped += 1,
        }
    }
    Ok(out)
}

/// One field, quoted when it has to be.
fn quote(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) || s.starts_with(' ') || s.ends_with(' ') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// The export (Chrome's columns, which the others import too).
pub fn write<'a>(rows: impl Iterator<Item = (&'a Site, &'a str, &'a Secret)>) -> Secret {
    let mut out = Secret::new("name,url,username,password\n");
    for (site, user, pass) in rows {
        out.push(&quote(&site.name()));
        out.push(",");
        out.push(&format!("{}/", site.origin()));
        out.push(",");
        out.push(&quote(user));
        out.push(",");
        out.push(&quote(pass.show()));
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

    #[test]
    fn an_export_reads_back() {
        let site = Site::parse("https://example.com").unwrap();
        let odd = Secret::new(" a\"b,c\nd ");
        let text = write([(&site, "=me", &odd)].into_iter());
        assert_eq!(
            flat(&read(text.show()).unwrap()),
            [t("https://example.com", "=me", " a\"b,c\nd ")]
        );
    }
}
