//! Toolbar customisation (Settings ▸ Tabs & layout ▸ Toolbar).
//!
//! The toolbar is an ordered list of item ids in `Settings::toolbar`. The
//! address field (`"address"`) is always in it — the user only chooses where
//! — and the ☰ menu always ends the row, outside the list. Everything about
//! how an item looks and what it does lives in the chrome (`src/toolbar.js`),
//! which lays the same list out in each layout's shape and collapses what
//! doesn't fit into the ☰ menu (`menu::build_popup`'s overflow items, which
//! route back to the chrome as `tb-<item>`). The backend only keeps the list
//! sane: known ids, no repeats, the address field present.

use serde::Deserialize;

/// The address field's id.
pub const ADDRESS: &str = "address";

/// A flexible gap; the only item that may appear more than once.
pub const SPACER: &str = "spacer";

/// Every item the toolbar can hold (src/toolbar.js has their icons and
/// actions).
pub const ITEMS: &[&str] = &[
    "back",
    "forward",
    "reload",
    "home",
    ADDRESS,
    "star",
    "downloads",
    "newtab",
    "sidebar",
    "split",
    "translate",
    "copylink",
    "print",
    "find",
    "history",
    "bookmarksbar",
    "private",
    "zoom",
    SPACER,
];

/// Most spacers a toolbar keeps.
const MAX_SPACERS: usize = 3;

/// Today's toolbar — what settings files from before customisation get.
pub fn default_items() -> Vec<String> {
    ["back", "forward", "reload", ADDRESS, "star", "downloads"]
        .into_iter()
        .map(String::from)
        .collect()
}

/// Known ids only, each once (spacers up to `MAX_SPACERS`), with the address
/// field put back where the default has it if it went missing.
pub fn sanitize(list: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(list.len() + 1);
    let mut spacers = 0;
    for id in list {
        let id = id.trim().to_ascii_lowercase();
        if !ITEMS.contains(&id.as_str()) {
            continue;
        }
        if id == SPACER {
            if spacers == MAX_SPACERS {
                continue;
            }
            spacers += 1;
        } else if out.contains(&id) {
            continue;
        }
        out.push(id);
    }
    if !out.iter().any(|i| i == ADDRESS) {
        // After the navigation buttons it has, like the default.
        let at = out
            .iter()
            .take_while(|i| matches!(i.as_str(), "back" | "forward" | "reload" | "home"))
            .count();
        out.insert(at, ADDRESS.to_string());
    }
    out
}

/// serde `deserialize_with` for `Settings::toolbar`: a list of strings,
/// sanitized; anything else (hand-edited file) is the default toolbar
/// rather than an error that would reset every other setting.
pub fn lenient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        List(Vec<serde_json::Value>),
        Other(serde::de::IgnoredAny),
    }
    Ok(match Raw::deserialize(d)? {
        Raw::List(items) => sanitize(
            items
                .into_iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect(),
        ),
        Raw::Other(_) => default_items(),
    })
}

/// One extra row of the ☰ menu for a toolbar button that didn't fit: its
/// menu id (`tb-<item>`, routed back to the chrome) and title.
#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct Overflow {
    pub id: String,
    pub text: String,
}

/// What of the chrome's overflow list the ☰ menu shows: well-formed ids
/// only, short titles, a handful of rows.
pub fn overflow_items(list: Vec<Overflow>) -> Vec<Overflow> {
    list.into_iter()
        .filter(|o| {
            o.id.strip_prefix("tb-").is_some_and(|rest| {
                !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            })
        })
        .map(|o| Overflow {
            text: o.text.chars().take(40).collect(),
            id: o.id,
        })
        .filter(|o| !o.text.trim().is_empty())
        .take(20)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn default_is_todays_toolbar() {
        assert_eq!(
            default_items(),
            v(&["back", "forward", "reload", "address", "star", "downloads"])
        );
        assert_eq!(sanitize(default_items()), default_items());
        for id in default_items() {
            assert!(ITEMS.contains(&id.as_str()));
        }
    }

    #[test]
    fn sanitize_keeps_known_unique_items_and_the_address() {
        assert_eq!(
            sanitize(v(&["home", "Print", "bogus", "home", "address", "print"])),
            v(&["home", "print", "address"])
        );
        // The address field comes back after the navigation buttons.
        assert_eq!(
            sanitize(v(&["back", "reload", "star"])),
            v(&["back", "reload", "address", "star"])
        );
        assert_eq!(sanitize(vec![]), v(&["address"]));
        // Spacers may repeat, a few times.
        assert_eq!(
            sanitize(v(&["spacer"; 5])),
            v(&["address", "spacer", "spacer", "spacer"])
        );
    }

    #[test]
    fn reads_leniently() {
        #[derive(Deserialize)]
        struct T {
            #[serde(deserialize_with = "lenient")]
            t: Vec<String>,
        }
        let read = |j: &str| serde_json::from_str::<T>(j).unwrap().t;
        assert_eq!(
            read(r#"{"t":["print",3,"address",null]}"#),
            v(&["print", "address"])
        );
        assert_eq!(read(r#"{"t":"everything"}"#), default_items());
        assert_eq!(read(r#"{"t":{"a":1}}"#), default_items());
    }

    #[test]
    fn overflow_rows_are_checked() {
        let o = |id: &str, text: &str| Overflow {
            id: id.into(),
            text: text.into(),
        };
        let out = overflow_items(vec![
            o("tb-print", "Print…"),
            o("print", "No prefix"),
            o("tb-", "Empty"),
            o("tb-a b", "Space"),
            o("tb-zoom-in", &"x".repeat(80)),
            o("tb-home", "  "),
        ]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], o("tb-print", "Print…"));
        assert_eq!(out[1].text.chars().count(), 40);
    }
}
