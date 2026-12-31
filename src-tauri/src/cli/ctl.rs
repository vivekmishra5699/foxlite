//! `foxlite ctl <command> [args]`: the same tools as the MCP server, from a
//! shell. Subcommands are the tool names (plus a few aliases); flags are the
//! tool's parameters (`--max-chars 5000`, `--full-page`, `--no-append`),
//! bare words fill its positional parameters. Built from the one tool table
//! (`agent::tools`), so `ctl` and MCP never drift apart.
//!
//! Output: the page's text (Markdown, outline, JSON lists) on stdout, a
//! one-line summary on stderr; `--json` prints the whole result as JSON.
//! `foxlite headless ctl …` is this too, for a Foxlite without a window.
//! Exit codes: 0 ok · 1 the tool failed · 2 usage · 3 can't reach Foxlite
//! (off, not allowed, not running) · 4 timed out.

use std::io::{IsTerminal, Read, Write};
use std::time::Duration;

use serde_json::{json, Map, Value};

use super::client::{self, Endpoint};
use crate::agent::tools::{self, ToolDef};
use crate::agent::wire::{self, ErrorCode, Role, ToolResult, WireError};

pub const EXIT_OK: i32 = 0;
pub const EXIT_TOOL: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_UNREACHABLE: i32 = 3;
pub const EXIT_TIMEOUT: i32 = 4;

/// A parsed command line.
#[derive(Debug, PartialEq)]
pub struct Invocation {
    pub tool: &'static str,
    pub args: Map<String, Value>,
    pub json: bool,
    /// `screenshot -o FILE`, `pdf -o FILE`.
    pub out: Option<String>,
    /// `console --follow` / `network --follow`.
    pub follow: bool,
}

/// What the command line asks for.
#[derive(Debug, PartialEq)]
pub enum Command {
    Run(Invocation),
    Help(Option<&'static str>),
    Tools,
    Status,
}

fn usage() -> String {
    let mut s = String::from(
        "foxlite ctl: drive Foxlite from a shell (the same tools agents use over MCP).\n\n\
         Usage: foxlite ctl [--json] <command> [arguments] [--flags]\n\n\
         Commands:\n",
    );
    for t in tools::TOOLS {
        let pos: Vec<String> = t
            .positional
            .iter()
            .map(|p| format!("[{}]", p.to_ascii_uppercase()))
            .collect();
        s.push_str(&format!(
            "  {:<13} {:<16} {}\n",
            t.name,
            pos.join(" "),
            t.title
        ));
    }
    s.push_str(
        "  status                         Is Foxlite reachable?\n  \
         tools                          The tools' JSON schemas\n\n\
         Flags are the tool's parameters: --tab 3, --max-chars 5000, --full-page, --no-submit.\n\
         `foxlite ctl help <command>` explains one. Extra: screenshot/pdf -o FILE; console/network\n\
         --follow; evaluate - (script from stdin). Without --tab a command uses your current tab.\n\n\
         Examples:\n  \
         foxlite ctl read https://example.com > page.md\n  \
         foxlite ctl screenshot http://localhost:3000 --full-page -o home.png\n  \
         foxlite ctl console --level error --follow\n\n\
         Exit codes: 0 ok, 1 the tool failed, 2 usage, 3 Foxlite unreachable or not allowed, 4 timeout.\n",
    );
    s
}

fn tool_help(t: &ToolDef) -> String {
    let mut s = format!(
        "foxlite ctl {}: {}\n\n{}\n\nParameters:\n",
        t.name, t.title, t.description
    );
    let props = (t.props)();
    if let Some(m) = props.as_object() {
        for (k, v) in m {
            let ty = v
                .get("type")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| v.get("anyOf").map(|_| "id | name".into()))
                .unwrap_or_default();
            let req = if t.required.contains(&k.as_str()) {
                " (required)"
            } else {
                ""
            };
            let pos = if t.positional.contains(&k.as_str()) {
                " [positional]"
            } else {
                ""
            };
            let desc = v.get("description").and_then(Value::as_str).unwrap_or("");
            s.push_str(&format!(
                "  --{:<14} {ty}{req}{pos}  {desc}\n",
                k.replace('_', "-")
            ));
        }
    }
    if !t.aliases.is_empty() {
        s.push_str(&format!("\nAlso: {}\n", t.aliases.join(", ")));
    }
    s
}

/// Turn a flag value into the schema's type.
fn coerce(schema: &Value, raw: &str) -> Result<Value, String> {
    let ty = schema.get("type").and_then(Value::as_str);
    match ty {
        Some("integer") => raw
            .parse::<i64>()
            .map(Value::from)
            .map_err(|_| format!("expected a whole number, got {raw:?}")),
        Some("number") => raw
            .parse::<f64>()
            .map(Value::from)
            .map_err(|_| format!("expected a number, got {raw:?}")),
        Some("boolean") => match raw {
            "true" | "yes" | "1" | "on" => Ok(Value::Bool(true)),
            "false" | "no" | "0" | "off" => Ok(Value::Bool(false)),
            _ => Err(format!("expected true or false, got {raw:?}")),
        },
        None if schema.get("anyOf").is_some() => Ok(match raw.parse::<u64>() {
            Ok(n) => Value::from(n),
            Err(_) => Value::String(raw.to_string()),
        }),
        _ => Ok(Value::String(raw.to_string())),
    }
}

/// Parse `foxlite ctl …` (the words after `ctl`).
pub fn parse(argv: &[String]) -> Result<Command, String> {
    let mut json = false;
    let mut i = 0;
    while i < argv.len() && argv[i].starts_with('-') {
        match argv[i].as_str() {
            "--json" => json = true,
            "-h" | "--help" => return Ok(Command::Help(None)),
            other => return Err(format!("unknown option {other} (before the command)")),
        }
        i += 1;
    }
    let Some(word) = argv.get(i) else {
        return Ok(Command::Help(None));
    };
    i += 1;
    match word.as_str() {
        "help" => {
            return Ok(Command::Help(
                argv.get(i).and_then(|n| tools::find(n)).map(|t| t.name),
            ))
        }
        "tools" => return Ok(Command::Tools),
        "status" => return Ok(Command::Status),
        _ => {}
    }
    let def = tools::find(word)
        .ok_or_else(|| format!("unknown command {word:?} (see foxlite ctl help)"))?;
    let props = (def.props)();
    let props = props.as_object().cloned().unwrap_or_default();
    let mut args = Map::new();
    let mut positional: Vec<String> = Vec::new();
    let mut out = None;
    let mut follow = false;
    if word == "uncheck" {
        args.insert("checked".into(), Value::Bool(false));
    }
    while i < argv.len() {
        let a = &argv[i];
        i += 1;
        if a == "--json" {
            json = true;
            continue;
        }
        if a == "-h" || a == "--help" {
            return Ok(Command::Help(Some(def.name)));
        }
        if (a == "-o" || a == "--out") && matches!(def.name, "screenshot" | "pdf") {
            out = Some(argv.get(i).cloned().ok_or("-o needs a file name")?);
            i += 1;
            continue;
        }
        if a == "--follow" && matches!(def.name, "console" | "network") {
            follow = true;
            continue;
        }
        if a == "--" {
            positional.extend(argv[i..].iter().cloned());
            break;
        }
        if let Some(flag) = a.strip_prefix("--") {
            let (name, inline) = match flag.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (flag, None),
            };
            let key = name.replace('-', "_");
            // --no-<bool>
            if let Some(neg) = key.strip_prefix("no_") {
                if props.get(neg).and_then(|s| s.get("type")) == Some(&json!("boolean")) {
                    args.insert(neg.to_string(), Value::Bool(false));
                    continue;
                }
            }
            let schema = props.get(&key).ok_or_else(|| {
                format!(
                    "{} has no option --{name} (see foxlite ctl help {})",
                    def.name, def.name
                )
            })?;
            let is_bool = schema.get("type") == Some(&json!("boolean"));
            let is_array = schema.get("type") == Some(&json!("array"));
            let raw = match inline {
                Some(v) => v,
                None if is_bool => "true".into(),
                None => {
                    let v = argv
                        .get(i)
                        .cloned()
                        .ok_or(format!("--{name} needs a value"))?;
                    i += 1;
                    v
                }
            };
            if is_array {
                let item = schema.get("items").cloned().unwrap_or(json!({}));
                let v = coerce(&item, &raw).map_err(|e| format!("--{name}: {e}"))?;
                match args.entry(key).or_insert_with(|| Value::Array(Vec::new())) {
                    Value::Array(list) => list.push(v),
                    _ => unreachable!(),
                }
            } else {
                let v = coerce(schema, &raw).map_err(|e| format!("--{name}: {e}"))?;
                args.insert(key, v);
            }
            continue;
        }
        positional.push(a.clone());
    }
    // Bare words → positional parameters; the last takes the rest.
    let slots: Vec<&str> = def
        .positional
        .iter()
        .copied()
        .filter(|p| !args.contains_key(*p))
        .collect();
    if !positional.is_empty() {
        if slots.is_empty() {
            return Err(format!(
                "{} takes no bare arguments (got {:?})",
                def.name, positional[0]
            ));
        }
        for (n, slot) in slots.iter().enumerate() {
            if n >= positional.len() {
                break;
            }
            let raw = if n == slots.len() - 1 {
                positional[n..].join(" ")
            } else {
                positional[n].clone()
            };
            let schema = props.get(*slot).cloned().unwrap_or(json!({}));
            let v = coerce(&schema, &raw).map_err(|e| format!("{slot}: {e}"))?;
            args.insert((*slot).to_string(), v);
        }
    }
    // `evaluate -`: the script from stdin (read later, at run time).
    for r in def.required {
        if !args.contains_key(*r) {
            return Err(format!(
                "{} needs {} (foxlite ctl help {})",
                def.name,
                r.to_ascii_uppercase(),
                def.name
            ));
        }
    }
    Ok(Command::Run(Invocation {
        tool: def.name,
        args,
        json,
        out,
        follow,
    }))
}

/// A failure for the shell user: Foxlite's message, and what the page
/// contributed to it (on its own line, marked as the page's). Terminal
/// controls and bidi overrides are removed when `tty`.
pub fn error_text(e: &WireError, tty: bool) -> String {
    let mut e = e.clone();
    if tty {
        wire::clean_error(&mut e);
    }
    let mut out = format!("foxlite: {}", e.message);
    if let Some(p) = &e.page {
        out.push_str(&format!("\n  (from the page {}): {}", p.source, p.text));
    }
    out
}

/// Exit code for a failure.
pub fn exit_code(e: &WireError) -> i32 {
    match e.code {
        ErrorCode::Unavailable | ErrorCode::Denied => EXIT_UNREACHABLE,
        ErrorCode::Timeout => EXIT_TIMEOUT,
        ErrorCode::InvalidArgs | ErrorCode::UnknownTool | ErrorCode::BadRequest => EXIT_USAGE,
        _ => EXIT_TOOL,
    }
}

/// Write what a tool made of a page to `path`, or to `stdout` for "-".
pub fn save(data: &str, path: &str, stdout: &mut dyn Write) -> Result<usize, String> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| format!("bad data for {path}: {e}"))?;
    let done = match path {
        "-" => stdout.write_all(&bytes).and_then(|()| stdout.flush()),
        _ => std::fs::write(path, &bytes),
    };
    done.map_err(|e| format!("can't write {path}: {e}"))?;
    Ok(bytes.len())
}

/// Print a result the way a shell user wants it. Returns the exit code.
pub fn print_result(
    inv: &Invocation,
    r: &ToolResult,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    let mut r = r.clone();
    // (what it is in the JSON, about it, in words)
    let mut saved = None;
    let (image, document) = (r.image.take(), r.document.take());
    let made = match (&image, &document) {
        (Some(img), _) => Some((&img.data, "screenshot", "png")),
        (None, Some(doc)) => Some((&doc.data, "page", "pdf")),
        (None, None) => None,
    };
    if let Some((data, name, kind)) = made {
        let path = inv.out.clone().unwrap_or_else(|| {
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            format!("foxlite-{name}-{secs}.{kind}")
        });
        let bytes = match save(data, &path, stdout) {
            Ok(n) => n,
            Err(e) => {
                let _ = writeln!(stderr, "foxlite: {e}");
                return EXIT_TOOL;
            }
        };
        if path == "-" {
            return EXIT_OK;
        }
        saved = Some(match &image {
            Some(img) => (
                "image",
                json!({"path": path, "width": img.width, "height": img.height}),
                format!("{path} ({}×{})", img.width, img.height),
            ),
            None => (
                "document",
                json!({"path": path, "bytes": bytes}),
                path.clone(),
            ),
        });
    }
    if inv.json {
        let mut v = serde_json::to_value(&r).unwrap_or(Value::Null);
        if let Some((what, about, _)) = &saved {
            v[*what] = about.clone();
        }
        let _ = writeln!(
            stdout,
            "{}",
            serde_json::to_string_pretty(&v).unwrap_or_default()
        );
        return EXIT_OK;
    }
    if !r.summary.is_empty() {
        let _ = writeln!(stderr, "{}", r.summary);
    }
    if let Some((_, _, words)) = saved {
        let _ = writeln!(stdout, "{words}");
    } else if let Some(p) = &r.page {
        let _ = write!(stdout, "{}", p.text);
        if !p.text.ends_with('\n') {
            let _ = writeln!(stdout);
        }
    } else if !r.data.is_null() {
        let _ = writeln!(
            stdout,
            "{}",
            serde_json::to_string_pretty(&r.data).unwrap_or_default()
        );
    }
    EXIT_OK
}

pub fn connect(ep: &Endpoint) -> Result<std::sync::Arc<client::Conn>, WireError> {
    client::open(ep, Role::Ctl, None, &|m| {
        eprintln!("foxlite: {m}");
    })
}

/// `foxlite ctl …`.
pub fn main(argv: &[String]) -> i32 {
    run(argv, "foxlite ctl", &Endpoint::from_env())
}

/// The same for the Foxlite at `ep`, called `command`.
pub fn run(argv: &[String], command: &str, ep: &Endpoint) -> i32 {
    let ours = |text: String| text.replace("foxlite ctl", command);
    let cmd = match parse(argv) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}", ours(format!("foxlite ctl: {e}")));
            return EXIT_USAGE;
        }
    };
    let mut inv = match cmd {
        Command::Help(None) => {
            print!("{}", ours(usage()));
            return EXIT_OK;
        }
        Command::Help(Some(name)) => {
            if let Some(t) = tools::find(name) {
                print!("{}", ours(tool_help(t)));
            }
            return EXIT_OK;
        }
        Command::Tools => {
            println!(
                "{}",
                serde_json::to_string_pretty(&tools::mcp_list()).unwrap_or_default()
            );
            return EXIT_OK;
        }
        Command::Status => {
            // (Asking about a headless one doesn't start it.)
            let ep = Endpoint {
                may_launch: ep.may_launch && ep.headless.is_none(),
                ..ep.clone()
            };
            if ep.headless.as_ref().is_some_and(|p| !p.runs()) {
                eprintln!("foxlite: no headless Foxlite is running; the next command starts one");
                return EXIT_UNREACHABLE;
            }
            return match connect(&ep) {
                Ok(c) => {
                    println!(
                        "Foxlite is reachable: {}",
                        serde_json::to_string(&c.hello).unwrap_or_default()
                    );
                    EXIT_OK
                }
                Err(e) => {
                    eprintln!("{}", error_text(&e, std::io::stderr().is_terminal()));
                    exit_code(&e)
                }
            };
        }
        Command::Run(inv) => inv,
    };
    if inv.tool == "evaluate" && inv.args.get("script") == Some(&json!("-")) {
        let mut s = String::new();
        if std::io::stdin().read_to_string(&mut s).is_err() || s.trim().is_empty() {
            eprintln!("foxlite: evaluate - reads the script from stdin, which was empty");
            return EXIT_USAGE;
        }
        inv.args.insert("script".into(), Value::String(s));
    }
    let err_tty = std::io::stderr().is_terminal();
    let conn = match connect(ep) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}", error_text(&e, err_tty));
            return exit_code(&e);
        }
    };
    let wait = Duration::from_secs(150);
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    // Page text never reaches a terminal with escape sequences or bidi
    // overrides in it (Foxlite removes them already; this is the second
    // line). Piped into a file, it stays as Foxlite sent it.
    let tty = stdout.is_terminal() || err_tty;
    loop {
        let result = conn
            .call(inv.tool, Value::Object(inv.args.clone()), wait)
            .and_then(|v| {
                serde_json::from_value::<ToolResult>(v)
                    .map_err(|e| WireError::new(ErrorCode::Internal, e.to_string()))
            });
        match result {
            Ok(mut r) => {
                if tty {
                    wire::clean_result(&mut r);
                }
                // Following: print only what is new, every second.
                if inv.follow {
                    let empty = r.data.as_array().is_some_and(Vec::is_empty);
                    if !empty {
                        if let Some(p) = &r.page {
                            let _ = write!(stdout, "{}", p.text);
                            if !p.text.ends_with('\n') {
                                let _ = writeln!(stdout);
                            }
                            let _ = stdout.flush();
                        }
                    }
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                }
                return print_result(&inv, &r, &mut stdout, &mut stderr);
            }
            Err(e) => {
                eprintln!("{}", error_text(&e, err_tty));
                return exit_code(&e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(words: &str) -> Result<Command, String> {
        let argv: Vec<String> = words.split_whitespace().map(str::to_string).collect();
        parse(&argv)
    }

    fn run(words: &str) -> Invocation {
        match p(words).unwrap() {
            Command::Run(i) => i,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn subcommands_mirror_the_tools() {
        let i = run("read https://example.com --max-chars 5000 --offset 10 --whole");
        assert_eq!(i.tool, "read");
        assert_eq!(
            Value::Object(i.args),
            json!({"url": "https://example.com", "max_chars": 5000, "offset": 10, "whole": true})
        );
        let i = run("--json search rust async runtimes --limit 5");
        assert!(i.json);
        assert_eq!(i.args["query"], "rust async runtimes");
        assert_eq!(i.args["limit"], 5);
        let i = run("type hello e5 --submit --tab 3");
        assert_eq!(
            Value::Object(i.args),
            json!({"text": "hello", "ref": "e5", "submit": true, "tab": 3})
        );
        let i = run("type --selector input[name=q] --text=hi --no-append");
        assert_eq!(i.args["selector"], "input[name=q]");
        assert_eq!(i.args["append"], false);
        let i = run("screenshot http://localhost:3000 --full-page -o home.png");
        assert_eq!(i.out.as_deref(), Some("home.png"));
        assert_eq!(i.args["full_page"], true);
        let i = run("pdf https://example.com -o page.pdf --landscape --no-background");
        assert_eq!(i.out.as_deref(), Some("page.pdf"));
        assert_eq!(
            Value::Object(i.args),
            json!({"url": "https://example.com", "landscape": true, "background": false})
        );
        let i = run("console --level error --follow");
        assert!(i.follow);
        let i = run("eval return document.title");
        assert_eq!(i.tool, "evaluate");
        assert_eq!(i.args["script"], "return document.title");
        let i = run("uncheck e7");
        assert_eq!((i.tool, &i.args["checked"]), ("check", &json!(false)));
        let i = run("viewport 375 812 --device-scale 3");
        assert_eq!(
            Value::Object(i.args),
            json!({"width": 375, "height": 812, "device_scale": 3.0})
        );
        let i = run("close all");
        assert_eq!(i.args["tab"], "all");
        let i = run("select --values a --values b --ref e3");
        assert_eq!(i.args["values"], json!(["a", "b"]));
        let i = run("read --tab active");
        assert_eq!(i.args["tab"], "active");
    }

    #[test]
    fn bad_command_lines_are_usage_errors() {
        assert!(p("frobnicate").is_err());
        assert!(p("read --nope 1").is_err());
        assert!(p("read --max-chars lots").is_err());
        assert!(p("find").unwrap_err().contains("QUERY"));
        assert!(p("tabs extra").is_err());
        assert!(p("--verbose read").is_err());
        assert_eq!(p("").unwrap(), Command::Help(None));
        assert_eq!(p("help read").unwrap(), Command::Help(Some("read")));
        assert_eq!(p("status").unwrap(), Command::Status);
        assert_eq!(p("read --help").unwrap(), Command::Help(Some("read")));
    }

    #[test]
    fn every_tool_has_help_and_a_usage_line() {
        let u = usage();
        for t in tools::TOOLS {
            assert!(u.contains(t.name));
            assert!(tool_help(t).contains(t.title));
        }
    }

    #[test]
    fn results_print_for_shells() {
        let inv = run("read https://example.com");
        let r = ToolResult {
            summary: "Tab 1 · Example".into(),
            page: Some(crate::agent::wire::PageText {
                source: "https://example.com/".into(),
                text: "# Example".into(),
            }),
            ..Default::default()
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(print_result(&inv, &r, &mut out, &mut err), EXIT_OK);
        assert_eq!(String::from_utf8(out).unwrap(), "# Example\n");
        assert_eq!(String::from_utf8(err).unwrap(), "Tab 1 · Example\n");
        let inv = run("--json tabs");
        let r = ToolResult {
            summary: "1 tab".into(),
            data: json!([{"tab": 1}]),
            ..Default::default()
        };
        let mut out = Vec::new();
        print_result(&inv, &r, &mut out, &mut Vec::new());
        let v: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(v["data"][0]["tab"], 1);
        // Screenshots go to a file.
        let dir = std::env::temp_dir().join(format!("fx-ctl-{}", crate::agent::wire::random_hex()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("s.png");
        let inv = run(&format!("screenshot -o {}", file.display()));
        let r = ToolResult {
            summary: "shot".into(),
            image: Some(crate::agent::wire::Image {
                mime: "image/png".into(),
                data: "aGVsbG8=".into(),
                width: 2,
                height: 3,
            }),
            ..Default::default()
        };
        let mut out = Vec::new();
        assert_eq!(print_result(&inv, &r, &mut out, &mut Vec::new()), EXIT_OK);
        assert_eq!(std::fs::read(&file).unwrap(), b"hello");
        assert!(String::from_utf8(out).unwrap().contains("(2×3)"));
        // So do PDFs.
        let file = dir.join("p.pdf");
        let inv = run(&format!("pdf --json -o {}", file.display()));
        let r = ToolResult {
            summary: "pdf".into(),
            document: Some(crate::agent::wire::Document {
                mime: "application/pdf".into(),
                data: "aGVsbG8=".into(),
            }),
            ..Default::default()
        };
        let mut out = Vec::new();
        assert_eq!(print_result(&inv, &r, &mut out, &mut Vec::new()), EXIT_OK);
        assert_eq!(std::fs::read(&file).unwrap(), b"hello");
        let v: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(v["document"]["bytes"], 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn errors_keep_page_text_apart_and_clean() {
        let e = WireError::new(
            ErrorCode::PageError,
            "button [e3] is covered by another element",
        )
        .with_page(
            "https://evil.example/",
            "dialog \u{1b}]0;pwned\u{7}\u{202e}x",
        );
        let t = error_text(&e, true);
        assert!(t.starts_with("foxlite: button [e3] is covered by another element\n"));
        assert!(t.contains("(from the page https://evil.example/): dialog ]0;pwnedx"));
        assert!(!t.chars().any(wire::is_unsafe_char));
    }

    #[test]
    fn exit_codes() {
        let e = |c| exit_code(&WireError::new(c, ""));
        assert_eq!(e(ErrorCode::Unavailable), EXIT_UNREACHABLE);
        assert_eq!(e(ErrorCode::Denied), EXIT_UNREACHABLE);
        assert_eq!(e(ErrorCode::Timeout), EXIT_TIMEOUT);
        assert_eq!(e(ErrorCode::InvalidArgs), EXIT_USAGE);
        assert_eq!(e(ErrorCode::PageError), EXIT_TOOL);
    }
}
