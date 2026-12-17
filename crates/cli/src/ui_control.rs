//! Client for ferro-ui's control pipe (`ui/control.odin`): drives a running window by widget name instead of
//! synthetic mouse input at pixel coordinates.

use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::path::Path;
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
/// Settled contract (macOS port stream 6): `$TMPDIR/ferro-ui-<pid>.sock`. The location must be independent of
/// which `--root` the window uses — the CLI driving a window does not know that window's root — and `$TMPDIR`
/// is the only per-user directory satisfying that on macOS. macOS per-user temp dirs are already `drwx------`,
/// so only the same user can even see the socket; the server additionally verifies peer credentials (see
/// `spike/reports/phase1-stream67-ffi-tail.md` for the full contract the UI implements). Note several roots
/// mean several windows are distinguishable only by pid, same as on Windows.
#[cfg(unix)]
fn pipe_path(pid: u32) -> PathBuf {
    socket_dir().join(format!("{PIPE_PREFIX}{pid}.sock"))
}

#[cfg(unix)]
fn socket_dir() -> PathBuf {
    std::env::temp_dir()
}

/// Pids of every control socket in `dir`, sorted. Stale sockets (the process exited without unlinking)
/// are the normal unix-socket failure mode — the filesystem entry outlives the listener, unlike a Windows
/// named pipe — so each candidate is probed with a real connection: a refused connect is a dead listener
/// by definition (pid reuse cannot resurrect a unix socket), the file is unlinked so it stops confusing
/// the scan, and the pid is left out of the result.
#[cfg(unix)]
fn scan_socket_pids(dir: &Path) -> Vec<u32> {
    use std::os::unix::net::UnixStream;
    let mut pids: Vec<u32> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_string();
            name.strip_prefix(PIPE_PREFIX)?.strip_suffix(".sock")?.parse().ok()
        })
        .collect();
    pids.sort_unstable();
    pids.retain(|pid| {
        let path = dir.join(format!("{PIPE_PREFIX}{pid}.sock"));
        match UnixStream::connect(&path) {
            Ok(_) => true, // live listener; the probe connection is dropped unused
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                // Nobody is listening: a ferro-ui that died without control_stop. Reaping is safe —
                // only the owning pid ever binds this exact path, and it is provably not alive.
                let _ = std::fs::remove_file(&path);
                false
            }
            Err(_) => true, // permission or transient errors are not proof of death; keep the entry
        }
    });
    pids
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
    let pids = scan_socket_pids(&socket_dir());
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

/// Sends one request line to the socket at `path` and reads one reply line. The protocol is deliberately
/// identical to the Windows pipe's: one JSON object per line in each direction, exactly one reply per request.
#[cfg(unix)]
pub fn call_at(path: &Path, request: &Value) -> Result<Value> {
    use std::os::unix::net::UnixStream;
    let mut socket = UnixStream::connect(path).with_context(|| format!("connecting to {}", path.display()))?;
    writeln!(socket, "{request}")?;
    let mut line = String::new();
    BufReader::new(socket).read_line(&mut line)?;
    serde_json::from_str(&line).with_context(|| format!("bad reply: {line:?}"))
}

/// Sends one request line and reads one reply line.
#[cfg(unix)]
pub fn call(pid: Option<u32>, request: &Value) -> Result<Value> {
    let path = find_pipe(pid)?;
    call_at(&path, request)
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

    #[cfg(unix)]
    #[test]
    fn scan_socket_pids_finds_control_sockets() {
        use std::os::unix::net::UnixListener;
        let dir = std::env::temp_dir().join(format!("ferro-scan-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(scan_socket_pids(&dir).is_empty());
        // Noise files don't parse.
        std::fs::write(dir.join("ferro-ui-abc.sock"), "").unwrap();
        std::fs::write(dir.join("ferro-ui-1.txt"), "").unwrap();
        std::fs::write(dir.join("other-5.sock"), "").unwrap();
        assert!(scan_socket_pids(&dir).is_empty());
        let mut listeners = Vec::new();
        for pid in [4242u32, 1234, 7777] {
            listeners.push(UnixListener::bind(dir.join(format!("ferro-ui-{pid}.sock"))).unwrap());
        }
        assert_eq!(scan_socket_pids(&dir), vec![1234, 4242, 7777]);
        drop(listeners);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn scan_socket_pids_reaps_stale_sockets() {
        use std::os::unix::net::UnixListener;
        let dir = std::env::temp_dir().join(format!("ferro-reap-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // A live listener survives the scan.
        let live = UnixListener::bind(dir.join("ferro-ui-1111.sock")).unwrap();
        // A dead one — bound, then the listener dropped, exactly what a crashed ferro-ui leaves
        // behind — is unlinked by the scan and stops being reported.
        let stale_path = dir.join("ferro-ui-2222.sock");
        drop(UnixListener::bind(&stale_path).unwrap());
        assert!(stale_path.exists());
        assert_eq!(scan_socket_pids(&dir), vec![1111]);
        assert!(!stale_path.exists(), "the scan reaps the stale socket file");
        assert!(dir.join("ferro-ui-1111.sock").exists());
        drop(live);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
