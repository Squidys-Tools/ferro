//! Client for ferro-ui's control pipe (`ui/control.odin`): drives a running window by widget name instead of
//! synthetic mouse input at pixel coordinates.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use serde_json::{Value, json};

const PIPE_PREFIX: &str = "ferro-ui-";

#[derive(Subcommand)]
pub enum UiCmd {
    /// List the interactive widgets on screen (name, rect, layer, state).
    Widgets {
        /// Only names containing this text.
        filter: Option<String>,
    },
    /// Show the page, tab, dialog, menu, selected instance, toasts and running operation.
    State,
    /// Activate a widget by name, e.g. `button:Launch` or `top:Instances`.
    Click {
        name: String,
        #[arg(long)]
        double: bool,
    },
    /// Give a widget keyboard focus, e.g. `field:Search instances`.
    Focus { name: String },
    /// Type text into the focused field.
    Type { text: String },
    /// Press a key: tab, enter, space, escape, backspace, left/right/up/down, f5, or a letter/digit.
    Key {
        key: String,
        #[arg(long)]
        ctrl: bool,
        #[arg(long)]
        shift: bool,
    },
}

impl UiCmd {
    pub fn request(&self) -> Value {
        match self {
            UiCmd::Widgets { .. } => json!({"op": "widgets"}),
            UiCmd::State => json!({"op": "state"}),
            UiCmd::Click { name, double } => json!({"op": "click", "name": name, "double": double}),
            UiCmd::Focus { name } => json!({"op": "focus", "name": name}),
            UiCmd::Type { text } => json!({"op": "type", "text": text}),
            UiCmd::Key { key, ctrl, shift } => json!({"op": "key", "key": key, "ctrl": ctrl, "shift": shift}),
        }
    }
}

#[cfg(windows)]
fn pipe_path(pid: u32) -> PathBuf {
    PathBuf::from(format!(r"\\.\pipe\{PIPE_PREFIX}{pid}"))
}

/// POSIX has no named pipes in the Windows sense; the control channel is a unix socket in the user's temp dir.
/// Provisional (port stream 6 owns the UI side and may move it, e.g. under the data root): the location must be
/// independent of which `--root` the window uses, and `$TMPDIR` is the only per-user directory a client can find
/// without knowing the root. Note several roots mean several windows are distinguishable only by pid, same as
/// on Windows.
#[cfg(unix)]
fn pipe_path(pid: u32) -> PathBuf {
    std::env::temp_dir().join(format!("{PIPE_PREFIX}{pid}.sock"))
}

/// The control socket of the only running ferro-ui, or of `pid`.
#[cfg(windows)]
fn find_pipe(pid: Option<u32>) -> Result<PathBuf> {
    if let Some(pid) = pid {
        return Ok(pipe_path(pid));
    }
    let mut pids: Vec<u32> = std::fs::read_dir(r"\\.\pipe\")
        .context("listing named pipes")?
        .filter_map(|e| e.ok()?.file_name().to_str()?.strip_prefix(PIPE_PREFIX)?.parse().ok())
        .collect();
    pids.sort_unstable();
    match pids.as_slice() {
        [] => bail!("no ferro-ui window is running"),
        [pid] => Ok(pipe_path(*pid)),
        _ => bail!("several ferro-ui windows are running ({pids:?}); pick one with --pid"),
    }
}

/// The control socket of the only running ferro-ui, or of `pid`.
#[cfg(unix)]
fn find_pipe(pid: Option<u32>) -> Result<PathBuf> {
    if let Some(pid) = pid {
        return Ok(pipe_path(pid));
    }
    let mut pids: Vec<u32> = std::fs::read_dir(std::env::temp_dir())
        .context("listing control sockets")?
        .filter_map(|e| {
            let name = e.ok()?.file_name().to_str()?.to_string();
            name.strip_prefix(PIPE_PREFIX)?.strip_suffix(".sock")?.parse().ok()
        })
        .collect();
    pids.sort_unstable();
    match pids.as_slice() {
        [] => bail!("no ferro-ui window is running"),
        [pid] => Ok(pipe_path(*pid)),
        _ => bail!("several ferro-ui windows are running ({pids:?}); pick one with --pid"),
    }
}

/// Sends one request line and reads one reply line.
#[cfg(windows)]
pub fn call(pid: Option<u32>, request: &Value) -> Result<Value> {
    let path = find_pipe(pid)?;
    let mut pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .with_context(|| format!("connecting to {}", path.display()))?;
    writeln!(pipe, "{request}")?;
    let mut line = String::new();
    BufReader::new(pipe).read_line(&mut line)?;
    serde_json::from_str(&line).with_context(|| format!("bad reply: {line:?}"))
}

/// Sends one request line and reads one reply line.
#[cfg(unix)]
pub fn call(pid: Option<u32>, request: &Value) -> Result<Value> {
    use std::os::unix::net::UnixStream;
    let path = find_pipe(pid)?;
    let mut socket = UnixStream::connect(&path).with_context(|| format!("connecting to {}", path.display()))?;
    writeln!(socket, "{request}")?;
    let mut line = String::new();
    BufReader::new(socket).read_line(&mut line)?;
    serde_json::from_str(&line).with_context(|| format!("bad reply: {line:?}"))
}

pub fn run(pid: Option<u32>, cmd: UiCmd) -> Result<()> {
    let reply = call(pid, &cmd.request())?;
    if reply["ok"] != true {
        bail!("{}", reply["error"].as_str().unwrap_or("request failed"));
    }
    match cmd {
        UiCmd::Widgets { filter } => {
            for w in reply["widgets"].as_array().into_iter().flatten() {
                let name = w["name"].as_str().unwrap_or_default();
                if filter.as_deref().is_some_and(|f| !name.contains(f)) {
                    continue;
                }
                let flags = [
                    (w["focused"] == true, "focused"),
                    (w["enabled"] != true, "blocked"),
                    (w["visible"] != true, "offscreen"),
                ]
                .iter()
                .filter(|(on, _)| *on)
                .map(|(_, f)| *f)
                .collect::<Vec<_>>()
                .join(",");
                println!("{name:<48} {:>5},{:<5} {:>4}x{:<4} layer {} {flags}", w["x"], w["y"], w["w"], w["h"], w["layer"]);
            }
        }
        UiCmd::State => println!("{}", serde_json::to_string_pretty(&reply)?),
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_match_the_ui_protocol() {
        let click = UiCmd::Click { name: "button:Launch".into(), double: false }.request();
        assert_eq!(click, json!({"op": "click", "name": "button:Launch", "double": false}));
        let key = UiCmd::Key { key: "1".into(), ctrl: true, shift: false }.request();
        assert_eq!(key, json!({"op": "key", "key": "1", "ctrl": true, "shift": false}));
    }
}
