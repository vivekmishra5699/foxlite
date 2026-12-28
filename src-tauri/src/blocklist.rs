//! Built-in ad & tracker blocking, compiled by WebKit into content rule lists
//! (`native::blocker_init`). Blocking happens inside the network layer before
//! a request is made — ads/trackers are never fetched, parsed, or executed —
//! which is by far the biggest single win for page RAM, CPU, and load time.
//!
//! The rules are the standard filter lists (EasyList, EasyPrivacy, Peter
//! Lowe's — the same lists uBlock Origin ships), converted at build time by
//! `tools/blocklist/build.mjs` into WebKit's declarative rule JSON and
//! embedded brotli-compressed (~1 MB for ~120k rules). WebKit compiles them
//! once (a few seconds) and caches the compiled lists on disk, so later
//! launches just look them up. Element hiding (`##selector`) is included so
//! blocked ads don't leave empty boxes; scriptlets and other JavaScript-based
//! uBO features have no WebKit equivalent and are not part of this.
//!
//! Between builds the app keeps the lists fresh itself: `refresh.rs`
//! downloads them now and then, `convert.rs` turns them into the same kind of
//! rules file, kept in the data folder. At launch the newer of the two is
//! used (`refresh::startup_set`).
//!
//! `DOMAINS` below is a small hand-picked list kept only as a **fallback** for
//! the (unlikely) case that WebKit rejects the generated rules.
//!
//! All that is a Mac's way. On Windows the filters stay as the lists have
//! them (`filters.rs`) and Foxlite does the blocking itself, with Brave's
//! engine (`win/engine.rs`) — and with the scripts and stand-ins a list can
//! ask for (`page/`). The rest is the same: a file of filters in the build,
//! refreshed ones in the data folder.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::OnceLock;

#[cfg(any(not(windows), test))]
pub mod convert;
pub(crate) mod fetch;
#[cfg(windows)]
mod filters;
#[cfg(windows)]
pub mod page;
pub mod refresh;
mod text;

use text::Text;

/// The generated rule set: line 1 = meta JSON, then one JSON array per chunk.
#[cfg(not(windows))]
static RULES_BR: &[u8] = include_bytes!("../blocklist/rules.jsonl.br");
#[cfg(windows)]
static RULES_BR: &[u8] = include_bytes!("../blocklist/filters.jsonl.br");

/// Rule categories the user can toggle separately (see `Settings`).
pub const CATEGORY_ADS: &str = "ads";
pub const CATEGORY_PRIVACY: &str = "privacy";
pub const CATEGORY_SECURITY: &str = "security";
pub const CATEGORY_ANNOYANCES: &str = "annoyances";
/// All of them, in the order their rules are in a rules file.
pub const CATEGORIES: [&str; 4] = [
    CATEGORY_ADS,
    CATEGORY_PRIVACY,
    CATEGORY_SECURITY,
    CATEGORY_ANNOYANCES,
];

/// Where the rules came from (shown in Settings).
#[derive(Clone, serde::Serialize, serde::Deserialize, Default, PartialEq, Debug)]
#[serde(default)]
pub struct Source {
    pub category: String,
    pub name: String,
    pub url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub home: String,
    pub license: String,
}

#[derive(Clone, serde::Serialize, serde::Deserialize, Default, PartialEq, Debug)]
#[serde(default)]
pub struct ChunkMeta {
    pub category: String,
    pub rules: usize,
}

#[derive(Clone, serde::Serialize, serde::Deserialize, Default, PartialEq, Debug)]
#[serde(default)]
pub struct CategoryCount {
    pub block: usize,
    pub hide: usize,
    pub rules: usize,
    /// Hosts by name only (Windows, `filters::Converter::add_names`).
    #[serde(skip_serializing_if = "none")]
    pub names: usize,
}

fn none(n: &usize) -> bool {
    *n == 0
}

#[derive(Clone, serde::Serialize, serde::Deserialize, Default, PartialEq, Debug)]
#[serde(default)]
pub struct Meta {
    /// The day the lists were downloaded, "2026-08-20".
    pub generated: String,
    pub rules: usize,
    pub network: usize,
    pub hide: usize,
    pub exceptions: usize,
    pub categories: std::collections::HashMap<String, CategoryCount>,
    pub chunks: Vec<ChunkMeta>,
    pub sources: Vec<Source>,
    /// Hash of the lines after this one, in a file made by a refresh ("" in
    /// the embedded one). Names the compiled lists, so the same rules never
    /// compile twice, and gives a damaged file away.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub content: String,
}

/// Meta line only (streamed; does not decompress the rules themselves).
pub fn meta() -> &'static Meta {
    static META: OnceLock<Meta> = OnceLock::new();
    META.get_or_init(|| read_meta(RULES_BR).unwrap_or_default())
}

/// The first line of a (compressed) rules file; reads no further.
fn read_meta(file: impl Read) -> Option<Meta> {
    // (The line is a few KB.)
    let text = brotli::Decompressor::new(file, 16 * 1024).take(256 * 1024);
    let mut line = String::new();
    BufReader::new(text).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

/// All of a rules file, chunk by chunk (`each`), so nobody has to hold more
/// than one. An error — also one found only at the end, when the contents
/// don't add up to `Meta::content` — means: use nothing of it.
fn read_rules(
    file: impl Read,
    each: &mut dyn FnMut(usize, Text) -> Result<(), String>,
) -> Result<Meta, String> {
    let text = brotli::Decompressor::new(file, 64 * 1024).take(512 * 1024 * 1024);
    let mut text = BufReader::with_capacity(64 * 1024, text);
    let mut next = || match Text::read_line(&mut text) {
        Ok(Some(line)) => Ok(line),
        Ok(None) => Err("the rules file is cut short".to_string()),
        Err(e) => Err(e.to_string()),
    };
    let meta: Meta = serde_json::from_str(&next()?).map_err(|e| e.to_string())?;
    let mut hash = Fnv::default();
    for i in 0..meta.chunks.len() {
        let chunk = next()?;
        let _ = hash.write_all(chunk.as_bytes());
        let _ = hash.write_all(b"\n");
        each(i, chunk)?;
    }
    if !meta.content.is_empty() && meta.content != hash.hex() {
        return Err("the rules file is damaged".into());
    }
    Ok(meta)
}

/// Where a rule set's rules are.
#[derive(Clone, PartialEq, Debug)]
enum Origin {
    /// In this program.
    Embedded,
    /// In a rules file made by a refresh.
    File(PathBuf),
    /// Compiled by the browser; an installed web app only looks them up.
    #[cfg(not(windows))]
    Browser,
}

/// Everything `native::blocker_init` needs.
#[derive(Clone)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct RuleSet {
    /// Identifier prefix for the compiled lists (`<prefix>-<n>`); embeds a hash
    /// of the rules so a rule update compiles fresh while an unchanged set is
    /// loaded from WebKit's cache.
    pub identifier: String,
    /// Category of each chunk, in order (also the chunk count).
    pub categories: Vec<String>,
    origin: Origin,
    /// The set to use when this one isn't there or doesn't compile. `None`
    /// for the embedded one, which has the fallback below.
    pub otherwise: Option<Box<RuleSet>>,
    pub fallback_identifier: String,
    pub fallback_json: fn() -> String,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl RuleSet {
    fn new(identifier: String, meta: &Meta, origin: Origin) -> RuleSet {
        RuleSet {
            identifier,
            categories: meta.chunks.iter().map(|c| c.category.clone()).collect(),
            origin,
            otherwise: None,
            fallback_identifier: format!(
                "foxlite-fallback-{:016x}",
                Fnv::of(fallback_json().as_bytes())
            ),
            fallback_json,
        }
    }

    /// The rules this build ships with.
    pub fn embedded() -> RuleSet {
        let id = format!("foxlite-rules-{:016x}", Fnv::of(RULES_BR));
        RuleSet::new(id, meta(), Origin::Embedded)
    }

    /// The rule chunks as JSON strings (full decompression; only needed when
    /// WebKit has no cached compile of this set). Empty when they can't be
    /// had — a damaged file, or a set that isn't ours to compile.
    pub fn chunks(&self) -> Vec<Text> {
        let mut chunks = Vec::with_capacity(self.categories.len());
        let mut keep = |_: usize, json: Text| {
            chunks.push(json);
            Ok(())
        };
        let read = match &self.origin {
            Origin::Embedded => read_rules(RULES_BR, &mut keep),
            Origin::File(path) => std::fs::File::open(path)
                .map_err(|e| e.to_string())
                .and_then(|f| read_rules(f, &mut keep)),
            #[cfg(not(windows))]
            Origin::Browser => return Vec::new(),
        };
        match read {
            Ok(_) => chunks,
            Err(e) => {
                crate::dbg_log!("blocklist: can't read {}: {e}", self.identifier);
                Vec::new()
            }
        }
    }
}

/// FNV-1a: tiny, stable, no extra dependency.
struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
}

impl Fnv {
    fn of(bytes: &[u8]) -> u64 {
        let mut h = Fnv::default();
        let _ = h.write_all(bytes);
        h.0
    }

    fn hex(&self) -> String {
        format!("{:016x}", self.0)
    }
}

impl Write for Fnv {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        for b in bytes {
            self.0 ^= u64::from(*b);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Third-party ad / tracking hosts (registrable domains; subdomains match).
const DOMAINS: &[&str] = &[
    // -- ad exchanges / SSPs / DSPs --
    "doubleclick.net",
    "googlesyndication.com",
    "googleadservices.com",
    "adservice.google.com",
    "adnxs.com",
    "adsrvr.org",
    "rubiconproject.com",
    "pubmatic.com",
    "openx.net",
    "criteo.com",
    "criteo.net",
    "casalemedia.com",
    "indexww.com",
    "33across.com",
    "sharethrough.com",
    "smartadserver.com",
    "teads.tv",
    "yieldmo.com",
    "triplelift.com",
    "bidswitch.net",
    "adform.net",
    "amazon-adsystem.com",
    "media.net",
    "medianet.com",
    "gumgum.com",
    "sovrn.com",
    "lijit.com",
    "spotxchange.com",
    "spotx.tv",
    "undertone.com",
    "conversantmedia.com",
    "contextweb.com",
    "improvedigital.com",
    "adcolony.com",
    "inmobi.com",
    "unityads.unity3d.com",
    "applovin.com",
    "ironsrc.com",
    "vungle.com",
    "chartboost.com",
    "mopub.com",
    "adtelligent.com",
    "onetag-sys.com",
    "rhythmone.com",
    "emxdgt.com",
    "sonobi.com",
    "yieldlab.net",
    "adition.com",
    "advertising.com",
    "adtech.de",
    "zedo.com",
    "adroll.com",
    "adsymptotic.com",
    "serving-sys.com",
    "sizmek.com",
    "flashtalking.com",
    "innovid.com",
    "tremorhub.com",
    "springserve.com",
    "stickyadstv.com",
    "freewheel.tv",
    "fwmrm.net",
    "ads.yahoo.com",
    "analytics.yahoo.com",
    "adtechus.com",
    "bidr.io",
    "eyeota.net",
    "semasio.net",
    "adscale.de",
    "ligadx.com",
    "richaudience.com",
    "seedtag.com",
    "smilewanted.com",
    "adyoulike.com",
    "vidoomy.com",
    "adkernel.com",
    "loopme.me",
    "pubnative.net",
    "smaato.net",
    "bidtellect.com",
    "kargo.com",
    "nativo.com",
    "trafficjunky.net",
    "exoclick.com",
    "exosrv.com",
    "juicyads.com",
    "adcash.com",
    "propellerads.com",
    "propellerclick.com",
    "popads.net",
    "popcash.net",
    "hilltopads.net",
    "onclickads.net",
    "adsterra.com",
    "clickadu.com",
    "adshares.net",
    "revcontent.com",
    "mgid.com",
    "taboola.com",
    "outbrain.com",
    "zemanta.com",
    "content.ad",
    "plista.com",
    "ligatus.com",
    "adblade.com",
    // -- ad verification / viewability --
    "moatads.com",
    "doubleverify.com",
    "adsafeprotected.com",
    "iasds01.com",
    "adlightning.com",
    "confiant-integrations.net",
    // -- analytics / trackers / data brokers --
    "google-analytics.com",
    "analytics.google.com",
    "scorecardresearch.com",
    "quantserve.com",
    "quantcount.com",
    "demdex.net",
    "everesttech.net",
    "omtrdc.net",
    "krxd.net",
    "bluekai.com",
    "exelator.com",
    "agkn.com",
    "mathtag.com",
    "tapad.com",
    "rlcdn.com",
    "liadm.com",
    "id5-sync.com",
    "crwdcntrl.net",
    "lotame.com",
    "dotomi.com",
    "turn.com",
    "amplitude.com",
    "mixpanel.com",
    "segment.io",
    "segment.com",
    "chartbeat.com",
    "chartbeat.net",
    "parsely.com",
    "parse.ly",
    "nr-data.net",
    "bat.bing.com",
    "clarity.ms",
    "hotjar.com",
    "hotjar.io",
    "fullstory.com",
    "mouseflow.com",
    "crazyegg.com",
    "luckyorange.com",
    "inspectlet.com",
    "smartlook.com",
    "logrocket.com",
    "heapanalytics.com",
    "kissmetrics.com",
    "kissmetrics.io",
    "optimizely.com",
    "branch.io",
    "adjust.com",
    "appsflyer.com",
    "kochava.com",
    "singular.net",
    "tynt.com",
    "addthis.com",
    "sharethis.com",
    "po.st",
    "pixel.wp.com",
    "stats.wp.com",
    "mc.yandex.ru",
    "cxense.com",
    "permutive.com",
    "permutive.app",
    "adobedtm.com",
    "tealiumiq.com",
    "ensighten.com",
    "bounceexchange.com",
    "bouncex.net",
    "wunderkind.co",
    "sail-horizon.com",
    "sailthru.com",
    "braze.com",
    "iterable.com",
    "onesignal.com",
    "pushwoosh.com",
    "pushcrew.com",
    "sumo.com",
    "sumome.com",
    "getsitecontrol.com",
    "trustarc.com",
    "yieldify.com",
    "clicktale.net",
    "sessioncam.com",
    "quantummetric.com",
    "glassboxdigital.io",
    "contentsquare.net",
    "trackjs.com",
    "bugsnag.com",
    "connect.facebook.net",
    "pixel.facebook.com",
    "an.facebook.com",
    "ads.linkedin.com",
    "px.ads.linkedin.com",
    "snap.licdn.com",
    "analytics.twitter.com",
    "static.ads-twitter.com",
    "ads.pinterest.com",
    "ct.pinterest.com",
    "analytics.tiktok.com",
    "ads.tiktok.com",
    "business-api.tiktok.com",
    "ads.reddit.com",
    "alb.reddit.com",
    "pixel.quora.com",
    "sp.analytics.yahoo.com",
    "adx.mail.ru",
    "top-fwz1.mail.ru",
    "counter.yadro.ru",
    "hit.gemius.pl",
    "gemius.pl",
    "ivwbox.de",
    "ioam.de",
    "wcfbc.net",
    "webtrekk.net",
    "etracker.com",
    "matomo.cloud",
    "piwik.pro",
    "sitestat.com",
    "nedstat.com",
    "statcounter.com",
    "histats.com",
    "clicky.com",
    "getclicky.com",
    "gosquared.com",
    "woopra.com",
    "track.hubspot.com",
    "js.hs-analytics.net",
    "js.hs-banner.com",
    "pardot.com",
    "marketo.net",
    "mktoresp.com",
    "eloqua.com",
    "en25.com",
    "bizible.com",
    "6sc.co",
    "6sense.com",
    "demandbase.com",
    "clearbit.com",
    "leadfeeder.com",
    "albacross.com",
    "ws.zoominfo.com",
    "intentiq.com",
    "adnium.com",
    "cpmstar.com",
    "adplxmd.com",
    "ad-delivery.net",
    "adsco.re",
    "acuityplatform.com",
    "adgrx.com",
    "adhigh.net",
    "admedo.com",
    "admixer.net",
    "adotmob.com",
    "adpushup.com",
    "adriver.ru",
    "adfox.ru",
    "betweendigital.com",
    "buzzoola.com",
    "relap.io",
    "yieldbird.com",
    "yieldlove.com",
    "yieldoptimizer.com",
    "yieldone.com",
];

/// The same few hosts, as a chunk of `filters.rs`.
#[cfg(windows)]
pub fn fallback_json() -> String {
    let filters: String = DOMAINS
        .iter()
        .map(|host| format!("||{host}^$third-party\n"))
        .collect();
    serde_json::json!([filters, ""]).to_string()
}

/// Escape a hostname for WebKit's content-blocker `url-filter` grammar, ready
/// to be embedded in a JSON string (so the regex `\.` is written `\\.`).
#[cfg(not(windows))]
fn escape(host: &str) -> String {
    host.replace('.', "\\\\.")
}

/// Fallback rule list JSON. Each host becomes one third-party block rule
/// matching `scheme://[sub.]host[/:...]`. (WebKit's filter grammar has no `|`
/// alternation, so the host boundary is the `[/:]` class — URLs always carry a
/// path, so a bare host is still matched.)
#[cfg(not(windows))]
pub fn fallback_json() -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(DOMAINS.len() * 160);
    out.push('[');
    for (i, host) in DOMAINS.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        // `^https?://([^/]+\.)?host[/:]` — anchored so `evil-doubleclick.net`
        // and `doubleclick.net.evil.com` do not match; `sub.doubleclick.net` does.
        let _ = write!(
            out,
            "{{\"trigger\":{{\"url-filter\":\"^https?://([^/]+\\\\.)?{}[/:]\",\"load-type\":[\"third-party\"]}},\"action\":{{\"type\":\"block\"}}}}",
            escape(host)
        );
    }
    out.push(']');
    out
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn what_the_build_ships_with() {
        let meta = super::meta();
        assert!(!meta.sources.is_empty());
        for (category, rules) in [
            ("ads", 50_000),
            ("privacy", 40_000),
            ("security", 10_000),
            ("annoyances", 10_000),
        ] {
            let n = meta.categories[category].rules;
            assert!(n > rules, "{category}: {n} filters");
        }
        let set = super::RuleSet::embedded();
        let chunks = set.chunks();
        assert_eq!(set.categories, ["ads", "security", "annoyances"]);
        assert_eq!(chunks.len(), 3);
        for chunk in &chunks {
            let [plain, _]: [String; 2] = serde_json::from_str(chunk).unwrap();
            assert!(plain.lines().count() > 10_000);
        }
        assert!(set.identifier.starts_with("foxlite-rules-"));
    }

    #[cfg(not(windows))]
    #[test]
    fn fallback_json_is_valid_and_escaped() {
        let v: serde_json::Value = serde_json::from_str(&super::fallback_json()).unwrap();
        let rules = v.as_array().unwrap();
        assert_eq!(rules.len(), super::DOMAINS.len());
        let first = rules[0]["trigger"]["url-filter"].as_str().unwrap();
        assert_eq!(first, r"^https?://([^/]+\.)?doubleclick\.net[/:]");
    }

    #[cfg(not(windows))]
    #[test]
    fn generated_rules_parse() {
        let meta = super::meta();
        assert!(meta.rules > 10_000, "meta: {} rules", meta.rules);
        assert!(!meta.sources.is_empty());
        let set = super::RuleSet::embedded();
        let chunks = set.chunks();
        assert_eq!(chunks.len(), meta.chunks.len());
        assert!(meta.categories.contains_key("ads") && meta.categories.contains_key("security"));
        let mut total = 0;
        for (c, chunk) in chunks.iter().zip(&meta.chunks) {
            let v: serde_json::Value = serde_json::from_str(c).unwrap();
            let arr = v.as_array().unwrap();
            assert!(arr.len() <= 150_000);
            assert_eq!(arr.len(), chunk.rules);
            // Every chunk additionally carries the global exception rules,
            // but no list can excuse a malware or phishing host.
            let exceptions = arr
                .iter()
                .rev()
                .take_while(|r| r["action"]["type"] == "ignore-previous-rules")
                .count();
            let security = chunk.category == super::CATEGORY_SECURITY;
            assert_eq!(exceptions, if security { 0 } else { meta.exceptions });
            total += arr.len() - exceptions;
            // Every rule has a trigger with a url-filter and an action type.
            for r in arr.iter().take(200) {
                assert!(r["trigger"]["url-filter"].is_string());
                assert!(r["action"]["type"].is_string());
            }
        }
        // `meta.rules` counts all others.
        assert_eq!(total, meta.rules);
        assert!(set.identifier.starts_with("foxlite-rules-"));
        assert_eq!(set.categories.len(), chunks.len());
    }
}
