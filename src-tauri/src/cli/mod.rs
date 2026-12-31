//! The command-line faces of the Foxlite executable: `foxlite mcp` (an MCP
//! server for AI agents, over stdio) and `foxlite ctl` (the same tools from
//! a shell). Both are clients of the running browser's control socket.
//! `foxlite headless` is one of a Foxlite it starts itself, without a window.
//!
//! They are dispatched at the very top of `run()`, before any window, store,
//! web view or Tauri setup, and nothing in here touches Tauri, AppKit or
//! WebKit: the process stays a plain command-line program.

pub(crate) mod client;
mod ctl;
mod headless;
mod mcp;

#[cfg(windows)]
pub use crate::win::command::{start, Started};

/// A Foxlite this one has started.
#[cfg(unix)]
pub struct Started(std::process::Child);

#[cfg(unix)]
impl Started {
    pub fn ended(&mut self) -> bool {
        !matches!(self.0.try_wait(), Ok(None))
    }
}

/// Start the Foxlite at `exe` with `args`. It gets nothing of ours, nor, if it
/// `stays`, our place in the terminal's group of processes (which may be ended
/// with it).
#[cfg(unix)]
pub fn start(exe: &std::path::Path, args: &[String], stays: bool) -> Result<Started, String> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if stays {
        cmd.process_group(0);
    }
    cmd.spawn()
        .map(Started)
        .map_err(|e| format!("could not start Foxlite ({}): {e}", exe.display()))
}

/// `foxlite mcp …` / `foxlite ctl …` / `foxlite headless …`: run that and
/// return its exit code; anything else (`None`) is the browser starting.
pub fn maybe_run() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let which = args.first().map(String::as_str)?;
    #[cfg(windows)]
    match which {
        "mcp" | "ctl" | "headless" | "--headless" => crate::win::command::join_terminal(),
        // The uninstaller asks for this (`installer.nsh`).
        "--remove-command" => {
            let exe = std::env::current_exe().ok()?;
            crate::win::command::remove(&crate::agent::procinfo::canonical(&exe));
            return Some(0);
        }
        _ => {}
    }
    match which {
        "mcp" => Some(mcp::main(&args[1..])),
        "ctl" => Some(ctl::main(&args[1..])),
        // (`--headless=…` is the browser's side: `crate::headless`.)
        "headless" | "--headless" => Some(headless::main(&args[1..])),
        _ => None,
    }
}
