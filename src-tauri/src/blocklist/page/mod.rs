//! What the blocker puts into pages and in the place of what it refuses, for
//! the engine that asks for it by name: the scripts (`scriptlets.js`) and the
//! stand-ins (`standins.js`, `standins/`).

use adblock::resources::{MimeType, PermissionMask, Resource, ResourceType};
use base64::{prelude::BASE64_STANDARD, Engine as _};

/// What only lists we trust may use: scripts that put values, text or cookies
/// of the list's choosing into a page.
pub const TRUSTED: PermissionMask = PermissionMask::from_bits(1);

const SCRIPTLETS: &str = include_str!("scriptlets.js");
const STANDINS: &str = include_str!("standins.js");

/// The stand-ins that aren't scripts. (The media are our own: a pixel, half a
/// second of silence, a second of black.)
const FILES: [(&[&str], MimeType, &[u8]); 14] = [
    (&["nooptext", "noop.txt", "empty"], MimeType::TextPlain, b""),
    (&["noopcss", "noop.css"], MimeType::TextCss, b""),
    (&["noopjson", "noop.json"], MimeType::ApplicationJson, b"{}"),
    (
        &["noopframe", "noop.html"],
        MimeType::TextHtml,
        b"<!DOCTYPE html><title></title>",
    ),
    (
        &["noopvast-2.0", "noop-vast2.xml"],
        MimeType::TextXml,
        b"<VAST version=\"2.0\"></VAST>",
    ),
    (
        &["noopvast-3.0", "noop-vast3.xml"],
        MimeType::TextXml,
        b"<VAST version=\"3.0\"></VAST>",
    ),
    (
        &["noopvast-4.0", "noop-vast4.xml"],
        MimeType::TextXml,
        b"<VAST version=\"4.0\"></VAST>",
    ),
    (
        &["noopvmap-1.0", "noop-vmap1.xml"],
        MimeType::TextXml,
        b"<vmap:VMAP xmlns:vmap=\"http://www.iab.net/videosuite/vmap\" version=\"1.0\"></vmap:VMAP>",
    ),
    (
        &["1x1.gif", "1x1-transparent.gif"],
        MimeType::ImageGif,
        include_bytes!("standins/1x1.gif"),
    ),
    (
        &["2x2.png", "2x2-transparent.png"],
        MimeType::ImagePng,
        include_bytes!("standins/2x2.png"),
    ),
    (
        &["3x2.png", "3x2-transparent.png"],
        MimeType::ImagePng,
        include_bytes!("standins/3x2.png"),
    ),
    (
        &["32x32.png", "32x32-transparent.png"],
        MimeType::ImagePng,
        include_bytes!("standins/32x32.png"),
    ),
    (
        &["noopmp3-0.1s", "noop-0.1s.mp3", "abp-resource:blank-mp3"],
        MimeType::AudioMp3,
        include_bytes!("standins/silence.mp3"),
    ),
    (
        &["noopmp4-1s", "noop-1s.mp4", "abp-resource:blank-mp4"],
        MimeType::VideoMp4,
        include_bytes!("standins/second.mp4"),
    ),
];

/// The parts of a file, each after a line `//# name other-name…`.
fn parts(file: &str) -> impl Iterator<Item = (Vec<&str>, String)> {
    file.split("\n//# ").skip(1).map(|part| {
        let (names, code) = part.split_once('\n').unwrap_or((part, ""));
        // (The headings between the parts belong to none.)
        let code: Vec<&str> = code
            .lines()
            .map(str::trim_end)
            .skip_while(|l| l.is_empty())
            .collect();
        let end = code
            .iter()
            .rposition(|l| !l.is_empty() && !l.starts_with("//"))
            .map_or(0, |i| i + 1);
        (names.split_whitespace().collect(), code[..end].join("\n"))
    })
}

fn is_name(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// Does `code` call `name(`?
fn calls(code: &str, name: &str) -> bool {
    code.match_indices(name).any(|(i, _)| {
        let before = i.checked_sub(1).map(|i| code.as_bytes()[i]);
        let after = code[i + name.len()..].starts_with('(');
        after && before.is_none_or(|b| !is_name(b) && b != b'.')
    })
}

pub fn scriptlets() -> Vec<Resource> {
    let parts: Vec<_> = parts(SCRIPTLETS).collect();
    // Those that only other parts use have no name of the lists'.
    let inner: Vec<&str> = parts
        .iter()
        .filter_map(|(names, _)| match names[..] {
            ["kit"] => Some("kit"),
            [name] => name.strip_suffix(".fn"),
            _ => None,
        })
        .collect();
    let file = |name: &str| match inner.contains(&name) {
        true => format!("{name}.fn"),
        false => format!("{name}.js"),
    };
    parts
        .iter()
        .map(|(names, code)| {
            let own = names[0].trim_end_matches('!').trim_end_matches(".fn");
            let trusted = names[0].ends_with('!');
            let mut others = names[1..]
                .iter()
                .map(|n| file(n.trim_end_matches('!')))
                .collect::<Vec<_>>();
            others.dedup();
            Resource {
                name: file(own),
                aliases: others,
                kind: ResourceType::Mime(if inner.contains(&own) {
                    MimeType::FnJavascript
                } else {
                    MimeType::ApplicationJavascript
                }),
                content: BASE64_STANDARD.encode(code),
                dependencies: inner
                    .iter()
                    .filter(|n| **n != own && calls(code, n))
                    .map(|n| file(n))
                    .collect(),
                permission: if trusted {
                    TRUSTED
                } else {
                    PermissionMask::default()
                },
            }
        })
        .collect()
}

/// What a refused request is answered with, where a filter says so.
pub fn standins() -> Vec<Resource> {
    let one = |names: &[&str], kind: MimeType, content: &[u8]| Resource {
        name: names[0].into(),
        aliases: names[1..].iter().map(ToString::to_string).collect(),
        kind: ResourceType::Mime(kind),
        content: BASE64_STANDARD.encode(content),
        dependencies: Vec::new(),
        permission: PermissionMask::default(),
    };
    let scripts = parts(STANDINS)
        .map(|(names, code)| one(&names, MimeType::ApplicationJavascript, code.as_bytes()));
    let files = FILES
        .into_iter()
        .map(|(names, kind, content)| one(names, kind, content));
    scripts.chain(files).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use super::*;

    #[test]
    fn every_name_is_there_once() {
        let all: Vec<Resource> = scriptlets().into_iter().chain(standins()).collect();
        let mut seen = HashSet::new();
        for r in &all {
            for name in r.aliases.iter().chain([&r.name]) {
                assert!(seen.insert(name.clone()), "{name} twice");
            }
            assert!(BASE64_STANDARD.decode(&r.content).is_ok());
        }
        for r in &all {
            for d in &r.dependencies {
                assert!(d.ends_with(".fn") && seen.contains(d), "{}: {d}", r.name);
            }
        }
        assert!(all.len() > 100, "{} parts", all.len());
    }

    #[test]
    fn who_needs_what() {
        let all: HashMap<String, Resource> = scriptlets()
            .into_iter()
            .map(|r| (r.name.clone(), r))
            .collect();
        let is_strong = |r: &Resource| {
            let json = |p: &PermissionMask| serde_json::to_string(p).unwrap();
            json(&r.permission) == json(&TRUSTED)
        };
        let set = &all["set-constant.js"];
        assert_eq!(set.aliases, ["set.js"]);
        assert!(set.dependencies.contains(&"constant.fn".to_string()));
        assert!(!is_strong(set));
        assert!(is_strong(&all["trusted-set-constant.js"]));
        assert_eq!(
            all["kit.fn"].kind,
            ResourceType::Mime(MimeType::FnJavascript)
        );
    }

    /// What the real lists ask for is there (all but a few odd ones):
    /// `FOXLITE_REFRESH_DIR=…` is the folder `real_refresh` filled.
    #[test]
    #[ignore = "needs the downloaded lists"]
    fn what_the_lists_ask_for() {
        let dir = std::env::var_os("FOXLITE_REFRESH_DIR").expect("FOXLITE_REFRESH_DIR");
        let names: HashSet<String> = scriptlets()
            .into_iter()
            .chain(standins())
            .flat_map(|r| r.aliases.into_iter().chain([r.name]))
            .collect();
        let (mut asked, mut missing) = (0, HashMap::<String, usize>::new());
        for file in std::fs::read_dir(std::path::Path::new(&dir).join("lists")).unwrap() {
            let text = std::fs::read(file.unwrap().path()).unwrap();
            for line in String::from_utf8_lossy(&text).lines() {
                let name = if let Some((_, call)) = line.split_once("##+js(") {
                    let name = call.split([',', ')']).next().unwrap_or_default().trim();
                    format!("{}.js", name.trim_end_matches(".js"))
                } else if let (Some((_, r)), false) = (
                    line.split_once("redirect=")
                        .or_else(|| line.split_once("redirect-rule=")),
                    line.contains("##"),
                ) {
                    let name = r.split(',').next().unwrap_or_default();
                    match name.rsplit_once(':') {
                        Some((n, p)) if p.parse::<i32>().is_ok() => n.to_string(),
                        _ => name.to_string(),
                    }
                } else {
                    continue;
                };
                asked += 1;
                if name != ".js" && !names.contains(&name) {
                    *missing.entry(name).or_default() += 1;
                }
            }
        }
        let n: usize = missing.values().sum();
        eprintln!("{n} of {asked} can't be had: {missing:?}");
        assert!(asked > 5_000 && n * 100 < asked);
    }
}
