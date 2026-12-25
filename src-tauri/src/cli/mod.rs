//! The command-line faces of the Foxlite executable: `foxlite mcp` (an MCP
//! server for AI agents, over stdio) and `foxlite ctl` (the same tools from
//! a shell). Both are clients of the running browser's control socket.
//!
//! They are dispatched at the very top of `run()`, before any window, store,
//! web view or Tauri setup, and nothing in here touches Tauri, AppKit or
//! WebKit: the process stays a plain command-line program.

pub(crate) mod client;
mod ctl;
mod mcp;

/// `foxlite mcp …` / `foxlite ctl …`: run that and return its exit code;
/// anything else (`None`) is the browser starting.
pub fn maybe_run() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("mcp") => Some(mcp::main(&args[1..])),
        Some("ctl") => Some(ctl::main(&args[1..])),
        _ => None,
    }
}
