//! `foxlite headless`: Foxlite without a window (`crate::headless`), started
//! for one page, for a shell session or for an agent, and gone afterwards.
//!
//! ```text
//! foxlite headless <url> [options]    open a page, take what was asked for
//! foxlite headless ctl <command> …    the commands of `foxlite ctl`
//! foxlite headless mcp                the server of `foxlite mcp`
//! foxlite headless stop               end the session of `headless ctl`
//! ```
//!
//! What was asked for goes to stdout or into files, all else to stderr. Exit
//! codes are those of `foxlite ctl`.

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use super::client::{Conn, Endpoint};
use super::ctl::{self, EXIT_OK, EXIT_TOOL, EXIT_UNREACHABLE, EXIT_USAGE};
use crate::agent::policy;
use crate::agent::wire::{self, ErrorCode, ToolResult, WireError};
use crate::headless::{self, For, Plan, There, SIZE};

const HELP: &str = "foxlite headless: Foxlite without a window, for scripts and agents.

It starts a Foxlite of its own, with none of your tabs, logins or settings, blocks ads as
Foxlite does, and leaves nothing behind. Your own Foxlite may stay open, and the switch in
Settings needn't be on.

Usage:
  foxlite headless <url> [options]        Open a page and take something from it
  foxlite headless ctl <command> ...      The commands of `foxlite ctl`, one after the other
                                          (tabs stay open in between; ends after 10 idle minutes)
  foxlite headless mcp                    A server for an AI agent (MCP, over stdio)
  foxlite headless stop                   End what `headless ctl` has open

What to take (without any of these: the main text, as Markdown):
  --screenshot FILE    A picture (PNG; - for stdout)
  --full-page          ... of the whole page, not only of what fits the window
  --pdf FILE           The page on A4 paper (- for stdout)
  --markdown, --text   The main text; with --whole all of the page's
  --html               The page's HTML as it is now, after its scripts ran
  --eval SCRIPT        What a script in the page gives: \"document.title\", or \"...; return x\"
  --json               All of it as JSON, with the address, title and HTTP status

The page:
  --size WxH           Window size (1280x800)    --scale N          Pixels per CSS pixel, 1 to 3
  --dark               Ask for its dark look     --user-agent UA    Pass for another browser
  --no-blocking        Let ads and trackers in

When it is ready (without any of these: once it has loaded and come to rest):
  --wait-for SELECTOR  Wait for this element     --wait-text TEXT   Wait for this text
  --delay SECONDS      Wait this much longer     --timeout SECONDS  Give up after this (30)

Examples:
  foxlite headless https://example.com > page.md
  foxlite headless http://localhost:3000 --screenshot home.png --full-page --dark
  foxlite headless https://example.com --pdf page.pdf --json

Exit codes: 0 ok, 1 it didn't work, 2 usage, 3 Foxlite couldn't start, 4 timeout.
";

/// What to write to stdout.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Take {
    Markdown,
    Text,
    Html,
    Eval,
}

impl Take {
    fn key(self) -> &'static str {
        match self {
            Take::Markdown => "markdown",
            Take::Text => "text",
            Take::Html => "html",
            Take::Eval => "eval",
        }
    }
}

/// One page, as the command line asks for it.
#[derive(Clone, PartialEq, Debug)]
struct Job {
    url: String,
    take: Vec<Take>,
    script: String,
    whole: bool,
    screenshot: Option<String>,
    full_page: bool,
    pdf: Option<String>,
    json: bool,
    size: (u32, u32),
    scale: f64,
    dark: bool,
    user_agent: Option<String>,
    wait_for: Option<String>,
    wait_text: Option<String>,
    delay: Duration,
    timeout: Duration,
    blocking: bool,
}

/// `foxlite headless …`.
pub fn main(argv: &[String]) -> i32 {
    let rest = argv.get(1..).unwrap_or_default();
    match argv.first().map(String::as_str) {
        None | Some("help" | "-h" | "--help") => {
            print!("{HELP}");
            EXIT_OK
        }
        Some("ctl") => {
            let (blocking, words) = without_blocking(rest);
            let plan = Plan::new(For::Shell, blocking);
            ctl::run(&words, "foxlite headless ctl", &Endpoint::headless(plan))
        }
        Some("mcp") => {
            if rest.iter().any(|a| a == "-h" || a == "--help") {
                print!("{}", mcp_help());
                return EXIT_OK;
            }
            let (blocking, words) = without_blocking(rest);
            if let Some(w) = words.first() {
                return usage(&format!("mcp takes no {w:?}"));
            }
            super::mcp::run(Endpoint::headless(Plan::new(For::Agent, blocking)))
        }
        Some("stop") => stop(),
        // (Started by a headless Foxlite that ends, to clean up after it.)
        Some("sweep") => {
            if let Some(name) = rest.first().filter(|n| headless::is_name(n)) {
                headless::clear_away(name, Duration::from_secs(60));
            }
            headless::sweep();
            EXIT_OK
        }
        Some(_) => match parse(argv) {
            Ok(None) => {
                print!("{HELP}");
                EXIT_OK
            }
            Ok(Some(job)) => one_page(&job),
            Err(e) => usage(&e),
        },
    }
}

fn usage(why: &str) -> i32 {
    eprintln!("foxlite headless: {why}\n(foxlite headless help says how to use it.)");
    EXIT_USAGE
}

fn mcp_help() -> String {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "foxlite".into());
    format!(
        "foxlite headless mcp: the server of `foxlite mcp`, with a Foxlite of its own that has no \
         window.\n\n\
         Register it with your agent, e.g.\n  \
         claude mcp add --scope user foxlite-headless -- \"{exe}\" headless mcp\n  \
         codex mcp add foxlite-headless -- \"{exe}\" headless mcp\n\n\
         --no-blocking leaves ads and trackers in. The switch in Settings needn't be on: your own \
         tabs and logins aren't there.\n"
    )
}

/// Is blocking on, and the words but for that?
fn without_blocking(words: &[String]) -> (bool, Vec<String>) {
    // (Only before a command: what follows is the command's.)
    let n = words.iter().take_while(|w| w.starts_with("--")).count();
    let (own, rest) = words.split_at(n);
    let kept = own.iter().filter(|w| *w != "--no-blocking");
    let kept: Vec<String> = kept.chain(rest).cloned().collect();
    (kept.len() == words.len(), kept)
}

// ---- the command line -------------------------------------------------------------------

/// `None`: help is asked for.
fn parse(argv: &[String]) -> Result<Option<Job>, String> {
    let mut job = Job {
        url: String::new(),
        take: Vec::new(),
        script: String::new(),
        whole: false,
        screenshot: None,
        full_page: false,
        pdf: None,
        json: false,
        size: (SIZE.0 as u32, SIZE.1 as u32),
        scale: headless::SCALE,
        dark: false,
        user_agent: None,
        wait_for: None,
        wait_text: None,
        delay: Duration::ZERO,
        timeout: Duration::from_secs(30),
        blocking: true,
    };
    let mut words = argv.iter().cloned();
    while let Some(word) = words.next() {
        let Some(flag) = word.strip_prefix("--") else {
            if word.starts_with('-') && word != "-" {
                return match word.as_str() {
                    "-h" => Ok(None),
                    _ => Err(format!("there is no option {word}")),
                };
            }
            if !job.url.is_empty() {
                return Err(format!("one page at a time: {} or {word}?", job.url));
            }
            job.url = word;
            continue;
        };
        let (name, inline) = match flag.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (flag.to_string(), None),
        };
        let plain = |on: &mut bool| match &inline {
            None => {
                *on = true;
                Ok(())
            }
            Some(_) => Err(format!("--{name} takes no value")),
        };
        let mut value = || {
            let v = inline.clone().or_else(|| words.next());
            v.filter(|v| !v.is_empty())
                .ok_or(format!("--{name} needs a value"))
        };
        let mut take = None;
        match name.as_str() {
            "help" => return Ok(None),
            "json" => plain(&mut job.json)?,
            "whole" => plain(&mut job.whole)?,
            "full-page" => plain(&mut job.full_page)?,
            "dark" => plain(&mut job.dark)?,
            "no-blocking" => {
                let mut off = false;
                plain(&mut off)?;
                job.blocking = !off;
            }
            "markdown" => take = Some(Take::Markdown),
            "text" => take = Some(Take::Text),
            "html" => take = Some(Take::Html),
            "eval" => {
                job.script = value()?;
                take = Some(Take::Eval);
            }
            "screenshot" => job.screenshot = Some(file(&name, value()?, "png")?),
            "pdf" => job.pdf = Some(file(&name, value()?, "pdf")?),
            "size" => job.size = size(&value()?)?,
            "scale" => job.scale = number(&name, &value()?, 1.0, 3.0)?,
            "user-agent" => job.user_agent = Some(value()?),
            "wait-for" => job.wait_for = Some(value()?),
            "wait-text" => job.wait_text = Some(value()?),
            "delay" => {
                job.delay = Duration::from_secs_f64(number(&name, &value()?, 0.0, 60.0)?);
            }
            "timeout" => {
                job.timeout = Duration::from_secs_f64(number(&name, &value()?, 1.0, 60.0)?);
            }
            _ => return Err(format!("there is no option --{name}")),
        }
        if let Some(take) = take {
            if take != Take::Eval {
                plain(&mut false)?;
            }
            if !job.take.contains(&take) {
                job.take.push(take);
            }
        }
    }
    if job.url.is_empty() {
        return Err("which page?".into());
    }
    if is_file(&job.url) {
        return Err(format!(
            "{} is a file: serve its folder (python -m http.server) and open it from there",
            job.url
        ));
    }
    policy::check_url(&job.url).map_err(|e| format!("{}: {e}", job.url))?;
    if job.full_page && job.screenshot.is_none() {
        return Err("--full-page goes with --screenshot".into());
    }
    if job.take.is_empty() && job.screenshot.is_none() && job.pdf.is_none() {
        job.take.push(Take::Markdown);
    }
    if job.take.len() > 1 && !job.json {
        return Err("only one of --markdown, --text, --html and --eval, or --json for all".into());
    }
    let to_stdout = |f: &Option<String>| f.as_deref() == Some("-");
    let files = [&job.screenshot, &job.pdf];
    let n = files.into_iter().filter(|f| to_stdout(f)).count();
    if n > 1 || (n == 1 && (job.json || !job.take.is_empty())) {
        return Err("only one thing can go to stdout".into());
    }
    Ok(Some(job))
}

/// Is that a file on this computer, not an address? (`example.com` may be
/// both.)
fn is_file(word: &str) -> bool {
    let path = Path::new(word);
    let page = path.extension().is_some_and(|e| {
        ["html", "htm", "svg", "pdf"]
            .iter()
            .any(|x| e.eq_ignore_ascii_case(x))
    });
    word.starts_with("file:") || path.is_absolute() || (page && path.is_file())
}

/// A file to write: of the kind it says it is, in a folder that is there.
fn file(option: &str, name: String, kind: &str) -> Result<String, String> {
    if name == "-" {
        return Ok(name);
    }
    let path = Path::new(&name);
    const OTHERS: [&str; 8] = ["png", "pdf", "jpg", "jpeg", "webp", "gif", "bmp", "avif"];
    let ends = path.extension().and_then(|e| e.to_str()).unwrap_or(kind);
    let ends = ends.to_ascii_lowercase();
    if ends != kind && OTHERS.contains(&ends.as_str()) {
        return Err(format!("--{option} makes a {kind} file, not {name}"));
    }
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
    if folder.is_some_and(|f| !f.is_dir()) || path.is_dir() {
        return Err(format!("--{option}: {name} can't be written there"));
    }
    Ok(name)
}

fn size(text: &str) -> Result<(u32, u32), String> {
    let sides = text.split_once(['x', 'X', ',']);
    let side = |s: &str| s.trim().parse().ok().filter(|n| (200..=4000).contains(n));
    sides
        .and_then(|(w, h)| Some((side(w)?, side(h)?)))
        .ok_or(format!(
            "--size is like 1280x800, from 200 to 4000 each, not {text:?}"
        ))
}

fn number(option: &str, text: &str, least: f64, most: f64) -> Result<f64, String> {
    let n = text.parse().ok().filter(|n| (least..=most).contains(n));
    n.ok_or(format!(
        "--{option} is a number from {least} to {most}, not {text:?}"
    ))
}

// ---- one page ---------------------------------------------------------------------------

fn one_page(job: &Job) -> i32 {
    let ep = Endpoint::headless(Plan::new(For::Page, job.blocking));
    let said = ctl::connect(&ep).and_then(|conn| {
        let said = Page { conn: &conn, job }.take();
        if let Some(plan) = &ep.headless {
            finish(&conn, plan);
        }
        said
    });
    match said {
        Ok(code) => code,
        Err(e) => {
            eprintln!("{}", ctl::error_text(&e, std::io::stderr().is_terminal()));
            match e.code {
                // (No more than a file that couldn't be written, or a page
                // that had nothing to give.)
                ErrorCode::Denied | ErrorCode::InvalidArgs => EXIT_TOOL,
                _ => ctl::exit_code(&e),
            }
        }
    }
}

/// A headless Foxlite has done its work: end it and clean up after it.
pub fn finish(conn: &Conn, plan: &Plan) {
    conn.quit();
    // (The next page has a folder of its own, the next command of a session
    // has not.)
    let patience = if plan.what == For::Page { 2 } else { 5 };
    if !headless::clear_away(plan.name(), Duration::from_secs(patience)) {
        // (Somebody else may wait for that.)
        if let Ok(exe) = std::env::current_exe() {
            let args = ["headless", "sweep", plan.name()].map(str::to_string);
            let _ = super::start(&exe, &args, true);
        }
    }
}

/// `foxlite headless stop`.
fn stop() -> i32 {
    let ep = Endpoint {
        may_launch: false,
        ..Endpoint::headless(Plan::new(For::Shell, true))
    };
    let Some(plan) = ep.headless.clone() else {
        return EXIT_OK;
    };
    if !plan.runs() {
        headless::sweep();
        eprintln!("foxlite: nothing to stop");
        return EXIT_OK;
    }
    match ctl::connect(&ep) {
        Ok(conn) => finish(&conn, &plan),
        Err(_) if plan.there() != There::Running => {}
        Err(e) => {
            eprintln!("{}", ctl::error_text(&e, std::io::stderr().is_terminal()));
            return EXIT_UNREACHABLE;
        }
    }
    eprintln!("foxlite: stopped");
    EXIT_OK
}

struct Page<'a> {
    conn: &'a Conn,
    job: &'a Job,
}

type R<T> = Result<T, WireError>;

fn failed(why: impl Into<String>) -> WireError {
    WireError::new(ErrorCode::PageError, why)
}

/// `--json`: what page it was, and what was taken from it.
fn tell(about: &Value, mut taken: Map<String, Value>) {
    let mut all = Map::new();
    for key in ["url", "title", "status", "load_state", "error"] {
        if let Some(v) = about.get(key) {
            all.insert(key.into(), v.clone());
        }
    }
    all.append(&mut taken);
    let text = serde_json::to_string_pretty(&all).unwrap_or_default();
    let _ = writeln!(std::io::stdout(), "{text}");
}

impl Page<'_> {
    fn call(&self, tool: &str, args: Value) -> R<ToolResult> {
        let v = self.conn.call(tool, args, Duration::from_secs(90))?;
        serde_json::from_value(v).map_err(|e| WireError::new(ErrorCode::Internal, e.to_string()))
    }

    fn take(&self) -> R<i32> {
        let job = self.job;
        let start = Instant::now();
        // How the page is to look has to be known before it loads.
        self.call("open", json!({}))?;
        let (w, h) = job.size;
        self.call(
            "set_viewport",
            json!({"width": w, "height": h, "device_scale": job.scale}),
        )?;
        let mut look = Map::new();
        if job.dark {
            look.insert("color_scheme".into(), json!("dark"));
        }
        if let Some(ua) = &job.user_agent {
            look.insert("user_agent".into(), json!(ua));
        }
        if !look.is_empty() {
            self.call("emulate", Value::Object(look))?;
        }
        let ms = job.timeout.as_millis() as u64;
        let loaded = self.call("navigate", json!({"url": job.url, "timeout_ms": ms}))?;
        if let Some(e) = loaded.data["error"].as_str() {
            if job.json {
                tell(&loaded.data, Map::new());
            }
            return Err(failed(format!("{} didn't load: {e}", job.url)));
        }
        if loaded.data["load_state"] == "loading" {
            // Is there a page at all, and does it still listen?
            let answers = loaded.data["status"].as_u64().is_some_and(|n| n > 0)
                && !matches!(self.js("return 1", Duration::from_secs(2)),
                             Err(e) if e.code == ErrorCode::Timeout);
            if !answers {
                let s = job.timeout.as_secs_f64();
                let why = format!("{} gave no answer within {s} s", job.url);
                return Err(WireError::new(ErrorCode::Timeout, why));
            }
        }
        self.wait(job.timeout.saturating_sub(start.elapsed()))?;
        std::thread::sleep(job.delay);

        let mut out = Map::new();
        let mut stdout = std::io::stdout();
        let mut plain = None;
        for take in &job.take {
            let v = match take {
                Take::Markdown => self.read("markdown")?.into(),
                Take::Text => self.read("text")?.into(),
                Take::Html => self.html()?.into(),
                Take::Eval => self.eval()?,
            };
            if job.json {
                out.insert(take.key().into(), v);
            } else {
                plain = Some(v);
            }
        }
        if let Some(path) = &job.screenshot {
            let width = (f64::from(w) * job.scale).min(3000.0);
            let shot = self.call(
                "screenshot",
                json!({"full_page": job.full_page, "width": width as u32}),
            )?;
            let img = shot.image.ok_or_else(|| failed("no picture came"))?;
            ctl::save(&img.data, path, &mut stdout).map_err(failed)?;
            let cut = shot.data["cut"].as_bool() == Some(true);
            if path != "-" {
                let only = if cut {
                    " (only the top: the page is taller)"
                } else {
                    ""
                };
                eprintln!("foxlite: {path}, {}×{}{only}", img.width, img.height);
            }
            out.insert(
                "screenshot".into(),
                json!({"path": path, "width": img.width, "height": img.height, "cut": cut}),
            );
        }
        if let Some(path) = &job.pdf {
            let doc = self.call("pdf", json!({}))?.document;
            let doc = doc.ok_or_else(|| failed("no PDF came"))?;
            let bytes = ctl::save(&doc.data, path, &mut stdout).map_err(failed)?;
            if path != "-" {
                eprintln!("foxlite: {path}, {} KB", bytes.div_ceil(1024));
            }
            out.insert("pdf".into(), json!({"path": path, "bytes": bytes}));
        }

        // (By now it may be elsewhere, or have another title.)
        let about = self.call("page_info", json!({}))?.data;
        if about["load_state"] == "loading" {
            eprintln!("foxlite: the page was still loading");
        }
        if let Some(n) = about["status"].as_u64().filter(|n| *n >= 400) {
            eprintln!("foxlite: the site answered with HTTP {n}");
        }
        if job.json {
            tell(&about, out);
        } else if let Some(v) = plain {
            // (A script's text as it is, anything else as JSON.)
            let mut text = match v {
                Value::String(s) => s,
                v => serde_json::to_string_pretty(&v).unwrap_or_default(),
            };
            if stdout.is_terminal() {
                text = wire::clean_text(&text);
            }
            let end = if text.ends_with('\n') { "" } else { "\n" };
            write!(stdout, "{text}{end}")
                .and_then(|()| stdout.flush())
                .map_err(|e| failed(e.to_string()))?;
        }
        Ok(EXIT_OK)
    }

    /// Until what was named is there, or the page has come to rest.
    fn wait(&self, left: Duration) -> R<()> {
        let job = self.job;
        if job.wait_for.is_some() || job.wait_text.is_some() {
            let mut args = json!({"timeout_ms": left.as_millis().max(500) as u64});
            if let Some(s) = &job.wait_for {
                args["selector"] = json!(s);
            }
            if let Some(t) = &job.wait_text {
                args["text"] = json!(t);
            }
            return self.call("wait", args).map(drop);
        }
        // (Some never do.)
        match self.call("wait", json!({"idle": true, "timeout_ms": 2500})) {
            Err(e) if e.code != ErrorCode::Timeout => Err(e),
            _ => Ok(()),
        }
    }

    /// All of the page's text, however long.
    fn read(&self, mode: &str) -> R<String> {
        let (mut all, mut offset) = (String::new(), 0);
        loop {
            let r = self.call(
                "read",
                json!({"mode": mode, "whole": self.job.whole, "offset": offset,
                       "max_chars": policy::READ_MAX_CHARS}),
            )?;
            let text = r.page.map(|p| p.text).unwrap_or_default();
            let next = r.data["next_offset"].as_u64();
            all.push_str(match next {
                // (It ends with how to go on.)
                Some(_) => text.rfind("\n\n[… ").map_or(&text[..], |at| &text[..at]),
                None => &text,
            });
            match next {
                Some(n) => offset = n,
                None => break,
            }
        }
        // Before the text come title and address: not part of it.
        Ok(match (mode, all.split_once("\n\n")) {
            ("text", Some((_, text))) => text.to_string(),
            _ => all,
        })
    }

    fn js(&self, script: &str, timeout: Duration) -> R<Value> {
        let ms = timeout.as_millis().min(30_000) as u64;
        let r = self.call("evaluate", json!({"script": script, "timeout_ms": ms}))?;
        match r.data {
            Value::Object(mut m) if m.contains_key("result") => {
                Ok(m.remove("result").unwrap_or(Value::Null))
            }
            _ => Err(failed("the script's answer is too large")),
        }
    }

    /// The page's HTML, in parts: an answer isn't as large as a page may be.
    fn html(&self) -> R<String> {
        const KEEP: &str = "const d = document, t = d.doctype; \
             const all = (t ? new XMLSerializer().serializeToString(t) + '\\n' : '') \
                 + d.documentElement.outerHTML; \
             globalThis[Symbol.for('foxlite.html')] = all; return all.length;";
        const PART: usize = 400_000;
        let len = self.js(KEEP, self.job.timeout)?.as_u64().unwrap_or(0) as usize;
        let (mut all, mut at) = (String::new(), 0);
        while at < len {
            // (Not between the two halves of a character.)
            let next = format!(
                "const s = globalThis[Symbol.for('foxlite.html')]; let to = {at} + {PART}; \
                 const c = s.charCodeAt(to - 1); if (c >= 0xd800 && c < 0xdc00) to--; \
                 return s.slice({at}, to);"
            );
            let part = self.js(&next, self.job.timeout)?;
            let part = part.as_str().unwrap_or_default();
            if part.is_empty() {
                return Err(failed("the page changed while it was read"));
            }
            at += part.encode_utf16().count();
            all.push_str(part);
        }
        Ok(all)
    }

    /// The script is an expression, or else the body of a function.
    fn eval(&self) -> R<Value> {
        let (script, timeout) = (&self.job.script, self.job.timeout);
        // (This only finds out which: nothing of it runs.)
        let expression = self.js(&format!("if (0) {{ void (\n{script}\n) }}"), timeout);
        if expression.is_ok() {
            self.js(&format!("return (\n{script}\n)"), timeout)
        } else {
            self.js(script, timeout)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &[&str]) -> Vec<String> {
        line.iter().map(|w| w.to_string()).collect()
    }

    fn job(line: &[&str]) -> Job {
        parse(&words(line)).unwrap().expect("not help")
    }

    fn wrong(line: &[&str]) -> String {
        parse(&words(line)).unwrap_err()
    }

    #[test]
    fn a_page_alone_is_read() {
        let j = job(&["https://example.com"]);
        assert_eq!(j.url, "https://example.com");
        assert_eq!(j.take, [Take::Markdown]);
        assert_eq!((j.size, j.scale), ((1280, 800), 1.0));
        assert!(j.blocking && !j.json && !j.dark);
        // With a file asked for, only that.
        assert!(job(&["example.com", "--pdf", "x.pdf"]).take.is_empty());
        assert_eq!(job(&["example.com", "--json"]).take, [Take::Markdown]);
    }

    #[test]
    fn options_are_understood_in_any_order() {
        let j = job(&[
            "--screenshot=home.png",
            "--full-page",
            "localhost:3000",
            "--size",
            "390x844",
            "--scale",
            "3",
            "--dark",
            "--wait-for",
            "#app .ready",
            "--delay",
            "0.5",
            "--timeout=10",
            "--no-blocking",
            "--user-agent",
            "Test/1",
            "--json",
            "--eval",
            "a = 1",
            "--html",
        ]);
        assert_eq!(j.url, "localhost:3000");
        assert_eq!(j.screenshot.as_deref(), Some("home.png"));
        assert!(j.full_page && j.dark && j.json && !j.blocking);
        assert_eq!((j.size, j.scale), ((390, 844), 3.0));
        assert_eq!(j.wait_for.as_deref(), Some("#app .ready"));
        assert_eq!(
            (j.delay, j.timeout),
            (Duration::from_millis(500), Duration::from_secs(10))
        );
        assert_eq!(j.user_agent.as_deref(), Some("Test/1"));
        assert_eq!(
            (j.take, &j.script[..]),
            (vec![Take::Eval, Take::Html], "a = 1")
        );
        assert_eq!(job(&["a.example", "--size", "800,600"]).size, (800, 600));
        assert_eq!(parse(&words(&["a.example", "--help"])), Ok(None));
    }

    #[test]
    fn slips_are_told_before_anything_starts() {
        assert!(wrong(&["--dark"]).contains("which page"));
        assert!(wrong(&["a.example", "b.example"]).contains("one page"));
        assert!(wrong(&["a.example", "--colour"]).contains("--colour"));
        assert!(wrong(&["a.example", "-x"]).contains("-x"));
        assert!(wrong(&["a.example", "--pdf"]).contains("needs a value"));
        assert!(wrong(&["a.example", "--dark=1"]).contains("no value"));
        assert!(wrong(&["a.example", "--text=1"]).contains("no value"));
        assert!(wrong(&["a.example", "--size", "10x10"]).contains("1280x800"));
        assert!(wrong(&["a.example", "--scale", "NaN"]).contains("--scale"));
        assert!(wrong(&["a.example", "--timeout", "0"]).contains("--timeout"));
        assert!(wrong(&["a.example", "--delay", "-1"]).contains("--delay"));
        assert!(wrong(&["a.example", "--screenshot", "a.jpg"]).contains("png"));
        assert!(wrong(&["a.example", "--pdf", "a.png"]).contains("pdf"));
        assert!(wrong(&["a.example", "--pdf", "no/such/folder/a.pdf"]).contains("can't be"));
        assert!(wrong(&["a.example", "--full-page"]).contains("--screenshot"));
        assert!(wrong(&["a.example", "--text", "--html"]).contains("--json"));
        assert!(wrong(&["a.example", "--screenshot", "-", "--text"]).contains("stdout"));
        assert!(wrong(&["a.example", "--screenshot=-", "--pdf=-"]).contains("stdout"));
        assert!(wrong(&["ftp://a.example/"]).contains("http"));
        assert!(wrong(&["file:///C:/a.html"]).contains("http.server"));
        // A file on this computer: how to go about it.
        let here = std::env::current_exe().unwrap();
        assert!(wrong(&[here.to_str().unwrap()]).contains("http.server"));
    }

    #[test]
    fn blocking_is_switched_off_before_the_command_only() {
        let (on, rest) = without_blocking(&words(&["--no-blocking", "--json", "read", "x"]));
        assert_eq!((on, rest), (false, words(&["--json", "read", "x"])));
        let line = words(&["evaluate", "--no-blocking"]);
        assert_eq!(without_blocking(&line), (true, line));
        assert_eq!(without_blocking(&[]), (true, vec![]));
    }

    #[test]
    fn the_help_names_every_option() {
        for option in [
            "screenshot",
            "full-page",
            "pdf",
            "markdown",
            "text",
            "whole",
            "html",
            "eval",
            "json",
            "size",
            "scale",
            "dark",
            "user-agent",
            "no-blocking",
            "wait-for",
            "wait-text",
            "delay",
            "timeout",
        ] {
            assert!(HELP.contains(&format!("--{option}")), "{option}");
        }
        assert!(HELP.lines().all(|l| l.chars().count() <= 100));
        assert!(mcp_help().contains("headless mcp"));
    }
}
