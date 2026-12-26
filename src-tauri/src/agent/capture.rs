//! Console and network records of an agent tab: bounded buffers, the
//! parsing of what the in-page capture scripts report (untrusted — a page
//! can post anything to the handler if it ever finds its name), and the
//! "since your last call" reads. Pure; `agent::mod` keeps one per tab.

use std::collections::VecDeque;

use serde::Serialize;
use serde_json::Value;

/// Records kept per tab and kind (oldest dropped first).
pub const MAX_ENTRIES: usize = 1000;
/// Longest console message / URL kept.
pub const MAX_TEXT: usize = 4000;
pub const MAX_URL: usize = 2048;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ConsoleEntry {
    /// Sequence number (per tab).
    pub seq: u64,
    /// ms since the epoch.
    pub time: u64,
    /// "debug" | "info" | "log" | "warn" | "error"
    pub level: String,
    pub text: String,
    /// Where: script URL and line:column, when known.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub source: String,
    /// "console" (console.*), "exception" (uncaught), "rejection"
    /// (unhandled promise rejection), "csp" (blocked by the page's policy).
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct NetEntry {
    pub seq: u64,
    pub time: u64,
    pub method: String,
    pub url: String,
    /// HTTP status (0 = none / unknown).
    pub status: u16,
    /// "document" | "fetch" | "xhr" | "script" | "stylesheet" | "img" | …
    #[serde(rename = "type")]
    pub kind: String,
    /// Bytes over the network (transfer size), when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Why it failed (network error, blocked, refused download…).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    /// Who saw it: [`ENGINE`] (native), "page" (fetch/XHR wrappers), "timing"
    /// (Resource Timing).
    pub via: String,
}

/// What the engine itself reported comes "via" this.
const ENGINE: &str = if cfg!(windows) { "webview2" } else { "webkit" };

impl NetEntry {
    pub fn failed(&self) -> bool {
        !self.error.is_empty() || self.status >= 400
    }
}

/// One tab's records and read cursors.
#[derive(Default, Debug)]
pub struct Capture {
    console: VecDeque<ConsoleEntry>,
    net: VecDeque<NetEntry>,
    seq: u64,
    /// Everything up to these was handed to the client already.
    console_read: u64,
    net_read: u64,
    /// Messages dropped for being malformed or over the rate
    /// (`agent::on_capture`).
    pub dropped: u64,
    /// `dropped` as of the last `take_dropped`.
    dropped_told: u64,
}

fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

fn str_field<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl Capture {
    fn next(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    pub fn push_console(&mut self, level: &str, text: &str, source: &str, kind: &str) {
        let seq = self.next();
        self.console.push_back(ConsoleEntry {
            seq,
            time: now_ms(),
            level: level.to_string(),
            text: clip(text, MAX_TEXT),
            source: clip(source, MAX_URL),
            kind: kind.to_string(),
        });
        while self.console.len() > MAX_ENTRIES {
            self.console.pop_front();
        }
    }

    pub fn push_net(&mut self, mut e: NetEntry) {
        e.seq = self.next();
        if e.time == 0 {
            e.time = now_ms();
        }
        e.url = clip(&e.url, MAX_URL);
        e.error = clip(&e.error, 500);
        // Resource Timing also reports fetch/XHR the page wrappers saw, and
        // the pages of frames, which the engine did: fold its size and timing
        // into that record instead of a second one.
        let seen_by = match e.kind.as_str() {
            "fetch" | "xhr" => "page",
            "subdocument" => ENGINE,
            _ => "",
        };
        if e.via == "timing" && !seen_by.is_empty() {
            if let Some(prev) = self
                .net
                .iter_mut()
                .rev()
                .take(200)
                .find(|p| p.via == seen_by && p.url == e.url && p.size.is_none())
            {
                prev.size = e.size;
                if prev.duration_ms.is_none() {
                    prev.duration_ms = e.duration_ms;
                }
                if prev.status == 0 {
                    prev.status = e.status;
                }
                return;
            }
        }
        self.net.push_back(e);
        while self.net.len() > MAX_ENTRIES {
            self.net.pop_front();
        }
    }

    /// A message from the capture scripts (JSON text). Malformed ones are
    /// counted and ignored.
    pub fn ingest(&mut self, body: &str) {
        if body.len() > MAX_TEXT * 4 {
            self.dropped += 1;
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(body) else {
            self.dropped += 1;
            return;
        };
        match str_field(&v, "t") {
            "console" => {
                let level = match str_field(&v, "level") {
                    l @ ("debug" | "info" | "log" | "warn" | "error") => l,
                    _ => "log",
                };
                let kind = match str_field(&v, "kind") {
                    k @ ("console" | "exception" | "rejection" | "csp") => k,
                    _ => "console",
                };
                self.push_console(level, str_field(&v, "text"), str_field(&v, "source"), kind);
            }
            "net" => {
                let via = match str_field(&v, "via") {
                    "timing" => "timing",
                    _ => "page",
                };
                let method = str_field(&v, "method").to_ascii_uppercase();
                let method = if method.is_empty()
                    || method.len() > 12
                    || !method.chars().all(|c| c.is_ascii_alphabetic())
                {
                    "GET".to_string()
                } else {
                    method
                };
                let kind: String = str_field(&v, "kind")
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                    .take(24)
                    .collect();
                self.push_net(NetEntry {
                    seq: 0,
                    time: 0,
                    method,
                    url: str_field(&v, "url").to_string(),
                    status: v
                        .get("status")
                        .and_then(Value::as_u64)
                        .filter(|s| *s < 1000)
                        .unwrap_or(0) as u16,
                    kind: if kind.is_empty() {
                        "other".into()
                    } else {
                        kind
                    },
                    size: v.get("size").and_then(Value::as_u64),
                    duration_ms: v
                        .get("ms")
                        .and_then(Value::as_f64)
                        .map(|d| d.max(0.0) as u64),
                    error: str_field(&v, "error").to_string(),
                    via: via.into(),
                });
            }
            _ => self.dropped += 1,
        }
    }

    /// Console records since the last read (or all kept, with `keep`), at
    /// least `level` severe, newest `limit`. Marks them read unless `keep`.
    pub fn read_console(&mut self, level: &str, keep: bool, limit: usize) -> Vec<ConsoleEntry> {
        let rank = |l: &str| match l {
            "debug" => 0,
            "info" | "log" => 1,
            "warn" => 2,
            "error" => 3,
            _ => 0,
        };
        let min = match level {
            "debug" | "all" | "" => 0,
            "info" => 1,
            l => rank(l),
        };
        let from = self.console_read;
        let mut out: Vec<ConsoleEntry> = self
            .console
            .iter()
            .filter(|e| e.seq > from && rank(&e.level) >= min)
            .cloned()
            .collect();
        if out.len() > limit {
            out.drain(..out.len() - limit);
        }
        if !keep {
            self.console_read = self.console.back().map_or(from, |e| e.seq.max(from));
        }
        out
    }

    /// Network records since the last read, filtered.
    pub fn read_net(
        &mut self,
        filter: &str,
        failed: bool,
        keep: bool,
        limit: usize,
    ) -> Vec<NetEntry> {
        let from = self.net_read;
        let f = filter.to_ascii_lowercase();
        let mut out: Vec<NetEntry> = self
            .net
            .iter()
            .filter(|e| e.seq > from)
            .filter(|e| f.is_empty() || e.url.to_ascii_lowercase().contains(&f))
            .filter(|e| !failed || e.failed())
            .cloned()
            .collect();
        if out.len() > limit {
            out.drain(..out.len() - limit);
        }
        if !keep {
            self.net_read = self.net.back().map_or(from, |e| e.seq.max(from));
        }
        out
    }

    /// Messages dropped since the last call.
    pub fn take_dropped(&mut self) -> u64 {
        let n = self.dropped - self.dropped_told;
        self.dropped_told = self.dropped;
        n
    }

    #[cfg(test)]
    pub fn counts(&self) -> (usize, usize) {
        (self.console.len(), self.net.len())
    }
}

/// Network records arriving from WebKit itself (a document's response, a
/// failed load, a refused download).
pub fn native_entry(method: &str, url: &str, status: u16, kind: &str, error: &str) -> NetEntry {
    NetEntry {
        seq: 0,
        time: 0,
        method: method.to_string(),
        url: url.to_string(),
        status,
        kind: kind.to_string(),
        size: None,
        duration_ms: None,
        error: error.to_string(),
        via: ENGINE.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_reads_are_since_the_last_call() {
        let mut c = Capture::default();
        c.ingest(r#"{"t":"console","level":"log","text":"hello"}"#);
        c.ingest(r#"{"t":"console","level":"error","text":"boom","source":"https://a/x.js:3:9","kind":"exception"}"#);
        let first = c.read_console("all", false, 100);
        assert_eq!(first.len(), 2);
        assert_eq!(first[1].kind, "exception");
        assert!(c.read_console("all", false, 100).is_empty());
        c.ingest(r#"{"t":"console","level":"warn","text":"careful"}"#);
        c.ingest(r#"{"t":"console","level":"info","text":"fyi"}"#);
        // keep leaves them; level filters.
        assert_eq!(c.read_console("warn", true, 100).len(), 1);
        assert_eq!(c.read_console("all", false, 1).len(), 1);
        assert!(c.read_console("all", false, 100).is_empty());
    }

    #[test]
    fn hostile_messages_are_contained() {
        let mut c = Capture::default();
        for bad in ["not json", r#"{"t":"exec","cmd":"rm"}"#, r#"[1,2]"#] {
            c.ingest(bad);
        }
        assert_eq!(c.dropped, 3);
        assert_eq!(c.take_dropped(), 3);
        assert_eq!(c.take_dropped(), 0);
        let huge = format!(r#"{{"t":"console","text":"{}"}}"#, "a".repeat(MAX_TEXT * 5));
        c.ingest(&huge);
        assert_eq!(c.dropped, 4);
        let long = format!(
            r#"{{"t":"console","level":"sudo","text":"{}"}}"#,
            "b".repeat(MAX_TEXT + 50)
        );
        c.ingest(&long);
        let e = &c.read_console("all", false, 10)[0];
        assert_eq!(e.level, "log");
        assert!(e.text.len() <= MAX_TEXT + 4);
        c.ingest(r#"{"t":"net","method":"DROP TABLE","url":"https://a/","status":99999,"kind":"<script>"}"#);
        let n = &c.read_net("", false, false, 10)[0];
        assert_eq!(
            (n.method.as_str(), n.status, n.kind.as_str()),
            ("GET", 0, "script")
        );
        for _ in 0..MAX_ENTRIES + 10 {
            c.push_console("log", "x", "", "console");
        }
        assert_eq!(c.counts().0, MAX_ENTRIES);
    }

    #[test]
    fn timing_folds_into_fetch_records() {
        let mut c = Capture::default();
        c.ingest(r#"{"t":"net","via":"page","method":"post","url":"https://api.example/x","status":201,"kind":"fetch","ms":12}"#);
        c.ingest(r#"{"t":"net","via":"timing","url":"https://api.example/x","kind":"fetch","size":512,"ms":30}"#);
        c.ingest(r#"{"t":"net","via":"timing","url":"https://cdn.example/a.css","kind":"stylesheet","size":900,"ms":5}"#);
        c.push_net(native_entry("GET", "https://example/", 404, "document", ""));
        c.push_net(native_entry(
            "GET",
            "https://down.example/",
            0,
            "document",
            "could not connect",
        ));
        let all = c.read_net("", false, true, 100);
        assert_eq!(all.len(), 4);
        assert_eq!(
            (all[0].method.as_str(), all[0].status, all[0].size),
            ("POST", 201, Some(512))
        );
        let failed = c.read_net("", true, true, 100);
        assert_eq!(failed.len(), 2);
        assert_eq!(c.read_net("cdn.", false, false, 100).len(), 1);
        assert!(c.read_net("", false, false, 100).is_empty());
    }

    #[test]
    fn timing_folds_into_the_pages_of_frames() {
        let mut c = Capture::default();
        c.push_net(native_entry(
            "GET",
            "https://f.example/",
            200,
            "subdocument",
            "",
        ));
        for size in [300, 400] {
            c.ingest(&format!(
                r#"{{"t":"net","via":"timing","url":"https://f.example/","kind":"subdocument","size":{size},"ms":3}}"#
            ));
        }
        let all = c.read_net("", false, true, 100);
        let seen: Vec<_> = all.iter().map(|e| (e.status, e.size)).collect();
        assert_eq!(seen, [(200, Some(300)), (0, Some(400))]);
    }
}
