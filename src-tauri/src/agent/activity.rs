//! Who may connect and what agents did: the approval memory (allowed this
//! run / always / refused for a while), the connected-clients list and the
//! recent-activity log Settings shows. Pure (times are passed in); kept in
//! memory only — the log never holds page content and never touches disk.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use serde::Serialize;

/// Entries the activity log keeps.
pub const LOG_CAP: usize = 300;
/// After "Deny", the same program is refused without asking for this long.
pub const DENY_QUIET: Duration = Duration::from_secs(120);
/// After any "Deny", no prompt at all for this long — doubled with each
/// refusal in a row, up to `BACKOFF_MAX`; forgotten after `BACKOFF_RESET`
/// without one.
pub const BACKOFF_START: Duration = Duration::from_secs(15);
pub const BACKOFF_MAX: Duration = Duration::from_secs(600);
pub const BACKOFF_RESET: Duration = Duration::from_secs(1800);
/// At most this many prompts in `PROMPT_WINDOW` (a stream of programs
/// with new names can't keep one up).
pub const PROMPTS_PER_WINDOW: usize = 4;
pub const PROMPT_WINDOW: Duration = Duration::from_secs(60);

/// One thing an agent did.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Activity {
    /// Seconds since the epoch.
    pub time: u64,
    /// The client's display name.
    pub client: String,
    pub tool: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab: Option<usize>,
    /// The page's address (never its content).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// "ok" or the error code.
    pub outcome: String,
}

#[derive(Default, Debug)]
pub struct Log {
    entries: VecDeque<Activity>,
}

impl Log {
    pub fn push(&mut self, a: Activity) {
        self.entries.push_back(a);
        while self.entries.len() > LOG_CAP {
            self.entries.pop_front();
        }
    }
    /// Newest first.
    pub fn recent(&self, n: usize) -> Vec<Activity> {
        self.entries.iter().rev().take(n).cloned().collect()
    }
}

/// What to do with a program that connects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Deny,
    Ask,
}

/// The owner's answers (by identity key — `procinfo::Identity::key`).
/// "Always" answers live in the settings (`agents_trusted`) and are passed
/// in.
#[derive(Default, Debug)]
pub struct Approvals {
    /// Allowed until Foxlite quits.
    session: Vec<String>,
    /// Refused at this time.
    denied: HashMap<String, Instant>,
    /// The last refusal (of anyone) and how many came in a row.
    last_deny: Option<Instant>,
    denials: u32,
    /// When recent prompts were shown.
    prompts: VecDeque<Instant>,
}

impl Approvals {
    pub fn verdict(&self, exe: &str, trusted: &[String], now: Instant) -> Verdict {
        if let Some(at) = self.denied.get(exe) {
            if now.saturating_duration_since(*at) < DENY_QUIET {
                return Verdict::Deny;
            }
        }
        if trusted.iter().any(|t| t == exe) || self.session.iter().any(|t| t == exe) {
            Verdict::Allow
        } else {
            Verdict::Ask
        }
    }
    pub fn allow_session(&mut self, exe: &str) {
        self.denied.remove(exe);
        if !self.session.iter().any(|t| t == exe) {
            self.session.push(exe.to_string());
        }
    }
    pub fn deny(&mut self, exe: &str, now: Instant) {
        self.session.retain(|t| t != exe);
        self.denied.insert(exe.to_string(), now);
        let in_a_row = self
            .last_deny
            .is_some_and(|t| now.saturating_duration_since(t) < BACKOFF_RESET);
        self.denials = if in_a_row { self.denials + 1 } else { 1 };
        self.last_deny = Some(now);
    }
    /// May a prompt be shown now? `Err`: how long Foxlite stays quiet yet.
    pub fn prompt_gate(&self, now: Instant) -> Result<(), Duration> {
        if let Some(at) = self.last_deny {
            let shift = self.denials.saturating_sub(1).min(8);
            let quiet = (BACKOFF_START * 2u32.pow(shift)).min(BACKOFF_MAX);
            let since = now.saturating_duration_since(at);
            if since < quiet {
                return Err(quiet - since);
            }
        }
        let recent = self
            .prompts
            .iter()
            .filter(|t| now.saturating_duration_since(**t) < PROMPT_WINDOW)
            .count();
        if recent >= PROMPTS_PER_WINDOW {
            return Err(PROMPT_WINDOW);
        }
        Ok(())
    }
    pub fn note_prompt(&mut self, now: Instant) {
        self.prompts.push_back(now);
        while self.prompts.len() > PROMPTS_PER_WINDOW {
            self.prompts.pop_front();
        }
    }
    /// Forget everything about `exe` (Settings ▸ Disconnect / Forget).
    pub fn forget(&mut self, exe: &str) {
        self.session.retain(|t| t != exe);
        self.denied.remove(exe);
    }
    pub fn clear(&mut self) {
        self.session.clear();
        self.denied.clear();
        self.last_deny = None;
        self.denials = 0;
        self.prompts.clear();
    }
}

/// A connected client, as Settings lists it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ClientRow {
    pub conn: u64,
    pub name: String,
    /// The controlling program's executable (resolved from the socket's
    /// peer, not self-declared).
    pub path: String,
    /// "mcp" | "ctl"
    pub role: String,
    /// What it says it is (MCP clientInfo) — unverified.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub says: String,
    /// Connected at (epoch seconds).
    pub since: u64,
    pub calls: u64,
    pub trusted: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approvals_remember_answers() {
        let mut a = Approvals::default();
        let now = Instant::now();
        let trusted = vec!["/bin/claude".to_string()];
        assert_eq!(a.verdict("/bin/claude", &trusted, now), Verdict::Allow);
        assert_eq!(a.verdict("/bin/zsh", &trusted, now), Verdict::Ask);
        a.allow_session("/bin/zsh");
        assert_eq!(a.verdict("/bin/zsh", &[], now), Verdict::Allow);
        a.deny("/usr/bin/python3", now);
        assert_eq!(a.verdict("/usr/bin/python3", &[], now), Verdict::Deny);
        // A refusal goes quiet only for a while, then asks again.
        assert_eq!(
            a.verdict(
                "/usr/bin/python3",
                &[],
                now + DENY_QUIET + Duration::from_secs(1)
            ),
            Verdict::Ask
        );
        // Denying beats an earlier "allow this time"; forgetting resets.
        a.deny("/bin/zsh", now);
        assert_eq!(a.verdict("/bin/zsh", &[], now), Verdict::Deny);
        a.forget("/bin/zsh");
        assert_eq!(a.verdict("/bin/zsh", &[], now), Verdict::Ask);
        // Even a trusted program is refused right after a Deny.
        a.deny("/bin/claude", now);
        assert_eq!(a.verdict("/bin/claude", &trusted, now), Verdict::Deny);
    }

    #[test]
    fn prompts_back_off_after_refusals() {
        let mut a = Approvals::default();
        let t0 = Instant::now();
        assert!(a.prompt_gate(t0).is_ok());
        // One refusal: quiet for everyone, for a while.
        a.deny("sig:A:one", t0);
        assert!(a.prompt_gate(t0 + Duration::from_secs(1)).is_err());
        assert!(a.prompt_gate(t0 + BACKOFF_START).is_ok());
        // Refusals in a row double it.
        a.deny("file:ab:/tmp/two", t0 + BACKOFF_START);
        assert!(a
            .prompt_gate(t0 + BACKOFF_START + BACKOFF_START + Duration::from_secs(1))
            .is_err());
        assert!(a.prompt_gate(t0 + BACKOFF_START * 3).is_ok());
        for _ in 0..20 {
            a.deny("x", t0 + BACKOFF_START * 3);
        }
        assert!(a
            .prompt_gate(t0 + BACKOFF_START * 3 + BACKOFF_MAX - Duration::from_secs(1))
            .is_err());
        assert!(a.prompt_gate(t0 + BACKOFF_START * 3 + BACKOFF_MAX).is_ok());
        // And no more than a few prompts a minute, refused or not.
        let mut b = Approvals::default();
        for i in 0..PROMPTS_PER_WINDOW {
            assert!(b.prompt_gate(t0 + Duration::from_secs(i as u64)).is_ok());
            b.note_prompt(t0 + Duration::from_secs(i as u64));
        }
        assert!(b.prompt_gate(t0 + Duration::from_secs(10)).is_err());
        assert!(b
            .prompt_gate(t0 + PROMPT_WINDOW + Duration::from_secs(5))
            .is_ok());
        b.clear();
        assert!(b.prompt_gate(t0).is_ok());
    }

    #[test]
    fn the_log_is_capped_newest_first() {
        let mut l = Log::default();
        for i in 0..LOG_CAP + 20 {
            l.push(Activity {
                time: i as u64,
                client: "c".into(),
                tool: "read".into(),
                tab: Some(1),
                url: "https://a/".into(),
                outcome: "ok".into(),
            });
        }
        let r = l.recent(5);
        assert_eq!(r.len(), 5);
        assert_eq!(r[0].time, (LOG_CAP + 19) as u64);
        assert_eq!(l.recent(10_000).len(), LOG_CAP);
        let json = serde_json::to_value(&r[0]).unwrap();
        assert!(json.get("text").is_none() && json.get("content").is_none());
    }
}
