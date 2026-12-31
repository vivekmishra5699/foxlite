//! The block lists at work: Brave's engine (`adblock`), which reads the lists
//! as uBlock Origin and Adblock Plus do. It is asked about every request a
//! page makes (`requests.rs`), what to hide in it and which scripts to give
//! it (`adblock.rs`).
//!
//! One [`List`] per chunk of a rules file (`blocklist::filters`): what can be
//! switched on and off by itself.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::LazyLock;

use adblock::lists::{FilterSet, ParseOptions};
use adblock::request::Request;
use adblock::resources::{InMemoryResourceStorage, ResourceImpl, ResourceStorageBackend};
use adblock::Engine;

use crate::blocklist::page;

/// What a request is for, as the lists name it.
pub mod kind {
    pub const DOCUMENT: &str = "document";
    pub const FRAME: &str = "sub_frame";
    pub const POPUP: &str = "popup";
    pub const SCRIPT: &str = "script";
    pub const IMAGE: &str = "image";
    pub const STYLE: &str = "stylesheet";
    pub const FONT: &str = "font";
    pub const MEDIA: &str = "media";
    pub const FETCH: &str = "xmlhttprequest";
    pub const SOCKET: &str = "websocket";
    pub const PING: &str = "ping";
    pub const OTHER: &str = "other";
}

/// What pages get from us, once for all lists.
static OURS: LazyLock<InMemoryResourceStorage> = LazyLock::new(|| {
    InMemoryResourceStorage::from_resources(page::scriptlets().into_iter().chain(page::standins()))
});

struct Ours;

impl ResourceStorageBackend for Ours {
    fn get_resource(&self, name: &str) -> Option<ResourceImpl> {
        OURS.get_resource(name)
    }
}

pub struct List {
    pub category: String,
    engine: Engine,
    names: Names,
    filters: usize,
}

/// Hosts that are there for ads and trackers alone: a hundred thousand in
/// under a megabyte, for only their hashes are kept.
#[derive(Default)]
struct Names(Vec<u64>);

fn hash(host: &str) -> u64 {
    let mut h = DefaultHasher::new();
    host.hash(&mut h);
    h.finish()
}

impl Names {
    fn read(text: &str) -> Names {
        let mut all: Vec<u64> = text.lines().map(hash).collect();
        all.sort_unstable();
        all.dedup();
        all.shrink_to_fit();
        Names(all)
    }

    /// Is `host`, or a domain it is in, one of them?
    fn has(&self, host: &str) -> bool {
        let mut at = Some(host);
        while let Some(host) = at.filter(|_| !self.0.is_empty()) {
            if self.0.binary_search(&hash(host)).is_ok() {
                return true;
            }
            at = host.split_once('.').map(|(_, rest)| rest);
        }
        false
    }
}

/// What becomes of a request.
#[derive(Clone, PartialEq, Debug)]
pub enum Verdict {
    Pass,
    Refuse,
    /// Answered with this instead: a `data:` address.
    StandIn(String),
}

/// What a page (or frame) is to have.
#[derive(Default)]
pub struct Page {
    /// Selectors of what is hidden.
    pub hide: Vec<String>,
    /// Filters that need a look at the page, as JSON.
    pub procedures: Vec<String>,
    /// Selectors that aren't to be hidden, whichever list says so.
    pub spared: HashSet<String>,
    /// Nothing is hidden here by a filter for every site.
    pub no_generic: bool,
}

/// Our own filters, which are there with every set of lists.
const ALWAYS: &str = include_str!("../blocklist/page/always.txt");

impl List {
    /// From a chunk of a rules file.
    pub fn read(category: &str, json: &str) -> Result<List, String> {
        let text: Vec<String> = serde_json::from_str(json).map_err(|e| e.to_string())?;
        let filters = text.iter().map(|t| t.lines().count()).sum();
        let mut text = text.into_iter();
        let (Some(plain), Some(mut trusted)) = (text.next(), text.next()) else {
            return Err("half a chunk".into());
        };
        let names = Names::read(&text.next().unwrap_or_default());
        let mut set = FilterSet::new(false);
        // (They go with the ads' list, however old that is.)
        if trusted.contains("youtube.com##+js(") {
            trusted.push('\n');
            trusted.push_str(ALWAYS);
        }
        set.add_filter_list(plain, ParseOptions::default());
        set.add_filter_list(
            trusted,
            ParseOptions {
                permissions: page::TRUSTED,
                ..Default::default()
            },
        );
        let mut engine = Engine::new_with_filter_set(set);
        engine.use_resource_storage(Ours);
        Ok(List {
            category: category.into(),
            engine,
            names,
            filters,
        })
    }

    pub fn len(&self) -> usize {
        self.filters
    }

    /// The scripts for pages of `url`'s host ("" = none).
    pub fn scripts(&self, url: &str) -> String {
        self.engine.url_cosmetic_resources(url).injected_script
    }

    /// Add what this list has to say about `url`.
    pub fn look_up(&self, url: &str, into: &mut Page) {
        let found = self.engine.url_cosmetic_resources(url);
        into.hide.extend(found.hide_selectors);
        into.procedures.extend(found.procedural_actions);
        into.spared.extend(found.exceptions);
        into.no_generic |= found.generichide;
    }

    /// Selectors of what is hidden because these classes and ids are there.
    pub fn hide_named(&self, page: &Page, classes: &[&str], ids: &[&str]) -> Vec<String> {
        self.engine
            .hidden_class_id_selectors(classes, ids, &page.spared)
    }
}

/// Is `kind` at `url`, asked for by a page at `from`, to be had? Where one
/// list makes an exception it holds for all of them: sites are kept working
/// together. Of the hosts known by name only, pages and windows are to be had
/// (somebody may want to see one), and what their own pages ask for.
pub fn check(lists: &[&List], url: &str, from: &str, kind: &str) -> Verdict {
    let Ok(request) = Request::new(url, from, kind, "") else {
        return Verdict::Pass;
    };
    let (mut matched, mut spared, mut stand_in) = (false, false, None);
    for list in lists {
        let r = list
            .engine
            .check_network_request_subset(&request, false, true);
        matched |= r.filter.is_some();
        spared |= r.exception.is_some();
        stand_in = stand_in.or(r.redirect);
        if r.important {
            spared = false;
            break;
        }
    }
    if !matched
        && !spared
        && request.is_third_party
        && !matches!(kind, kind::DOCUMENT | kind::POPUP)
    {
        matched = lists.iter().any(|l| l.names.has(&request.hostname));
    }
    match (matched && !spared, stand_in) {
        (false, _) => Verdict::Pass,
        (true, Some(data)) => Verdict::StandIn(data),
        (true, None) => Verdict::Refuse,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(plain: &str, trusted: &str) -> List {
        List::read("ads", &serde_json::to_string(&[plain, trusted]).unwrap()).unwrap()
    }

    const PAGE: &str = "https://news.example/story";

    fn ask(lists: &[List], url: &str, kind: &str) -> Verdict {
        check(&lists.iter().collect::<Vec<_>>(), url, PAGE, kind)
    }

    #[test]
    fn requests() {
        let lists = [
            list("||ads.example^\n||both.example^$script,third-party\n/banner/*$image\n||own.example^$domain=other.example\n||hard.example^$important", ""),
            list("@@||both.example/ok.js$script\n@@||hard.example^", ""),
        ];
        for (url, k, verdict) in [
            ("https://ads.example/a.js", kind::SCRIPT, Verdict::Refuse),
            ("https://sub.ads.example/a", kind::IMAGE, Verdict::Refuse),
            ("https://notads.example/a", kind::IMAGE, Verdict::Pass),
            ("https://both.example/no.js", kind::SCRIPT, Verdict::Refuse),
            ("https://both.example/ok.js", kind::SCRIPT, Verdict::Pass),
            ("https://both.example/no.js", kind::IMAGE, Verdict::Pass),
            (
                "https://news.example/banner/1.png",
                kind::IMAGE,
                Verdict::Refuse,
            ),
            ("https://own.example/x", kind::SCRIPT, Verdict::Pass),
            ("https://hard.example/x", kind::SCRIPT, Verdict::Refuse),
            ("data:text/plain,x", kind::OTHER, Verdict::Pass),
        ] {
            assert_eq!(ask(&lists, url, k), verdict, "{url} {k}");
        }
    }

    #[test]
    fn hosts_by_name() {
        let names = "tell.example\nmetrics.shop.example\n";
        let json = serde_json::to_string(&["", "@@||tell.example/ok.js", names]).unwrap();
        let lists = [List::read("ads", &json).unwrap()];
        assert_eq!(lists[0].len(), 3);
        for (url, k, verdict) in [
            ("https://tell.example/x", kind::FETCH, Verdict::Refuse),
            ("https://a.b.tell.example/x", kind::FRAME, Verdict::Refuse),
            ("https://tell.example/ok.js", kind::SCRIPT, Verdict::Pass),
            ("https://nottell.example/x", kind::FETCH, Verdict::Pass),
            ("https://shop.example/x", kind::FETCH, Verdict::Pass),
            (
                "https://metrics.shop.example/",
                kind::IMAGE,
                Verdict::Refuse,
            ),
            // Opened by somebody.
            ("https://tell.example/", kind::DOCUMENT, Verdict::Pass),
            ("https://tell.example/", kind::POPUP, Verdict::Pass),
        ] {
            assert_eq!(ask(&lists, url, k), verdict, "{url} {k}");
        }
        // The site's own.
        let own = check(
            &[&lists[0]],
            "https://metrics.shop.example/",
            "https://shop.example/",
            kind::FETCH,
        );
        assert_eq!(own, Verdict::Pass);
        assert!(List::read("ads", "[\"\"]").is_err());
    }

    /// The part of our own for YouTube is on its pages whatever the lists
    /// have for them, with all it calls, and on no other site's.
    #[test]
    fn our_own_part_for_youtube() {
        let old = "www.youtube.com##+js(set, ytInitialPlayerResponse.adSlots, undefined)";
        let list = list("", old);
        for url in [
            "https://www.youtube.com/watch?v=x",
            "https://m.youtube.com/",
            "https://www.youtube-nocookie.com/embed/x",
        ] {
            let code = list.scripts(url);
            assert_eq!(
                code.matches("function foxliteVideoAds(").count(),
                1,
                "{url}"
            );
            assert!(code.contains("function kit("), "{url}");
            assert!(code.contains("\nfoxliteVideoAds("), "{url}: {code}");
        }
        assert_eq!(list.scripts(PAGE), "");
    }

    #[test]
    fn stand_ins() {
        let lists = [list(
            "||tag.example/gpt.js$script,redirect=noopjs\n||pic.example^$image,redirect-rule=1x1.gif\n||what.example^$script,redirect=no-such-thing",
            "",
        )];
        let Verdict::StandIn(data) = ask(&lists, "https://tag.example/gpt.js", kind::SCRIPT) else {
            panic!("no stand-in");
        };
        assert!(
            data.starts_with("data:application/javascript;base64,"),
            "{data}"
        );
        // One that only holds if something else refuses the request.
        assert_eq!(
            ask(&lists, "https://pic.example/a", kind::IMAGE),
            Verdict::Pass
        );
        assert_eq!(
            ask(&lists, "https://what.example/a", kind::SCRIPT),
            Verdict::Refuse
        );
    }

    #[test]
    fn pages() {
        let l = list(
            "##.ad-box\n##div[data-ad]\nnews.example#@#.ad-box\nnews.example##.promo\nnews.example##.row:has(> .sponsored)\nnews.example#?#.x:-abp-has(> .y)\nnews.example##.z:has-text(Ad)\n@@||quiet.example^$generichide",
            "",
        );
        let at = |url: &str| {
            let mut p = Page::default();
            l.look_up(url, &mut p);
            p.hide.sort();
            p
        };
        let p = at(PAGE);
        assert!(p.hide.contains(&".promo".to_string()), "{:?}", p.hide);
        assert!(
            p.hide.contains(&".row:has(> .sponsored)".to_string()),
            "{:?}",
            p.hide
        );
        assert!(p.hide.contains(&"div[data-ad]".to_string()), "{:?}", p.hide);
        assert!(
            p.procedures.iter().any(|p| p.contains("has-text")),
            "{:?}",
            p.procedures
        );
        assert!(l.hide_named(&p, &["ad-box"], &[]).is_empty(), "spared");
        let other = at("https://other.example/");
        assert_eq!(l.hide_named(&other, &["ad-box", "x"], &[]), [".ad-box"]);
        assert!(at("https://quiet.example/").no_generic);
    }

    #[test]
    fn only_trusted_lists_get_the_strong_scripts() {
        let filters = "news.example##+js(trusted-set-cookie, a, b)\nnews.example##+js(set-cookie, a, 1)\nnews.example##+js(rpnt, script, a, b)";
        let weak = list(filters, "").scripts(PAGE);
        assert!(weak.contains("setCookie(\"a\", \"1\")"), "{weak}");
        assert!(!weak.contains("trustedSetCookie(") && !weak.contains("replaceNodeText("));
        let strong = list("", filters).scripts(PAGE);
        assert!(strong.contains("trustedSetCookie(\"a\", \"b\")"));
        assert!(strong.contains("replaceNodeText(\"script\", \"a\", \"b\")"));
        assert_eq!(list(filters, "").scripts("https://other.example/"), "");
    }
}
