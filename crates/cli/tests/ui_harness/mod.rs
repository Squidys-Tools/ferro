//! Reference implementation of the ferro-ui control socket server, used by the CLI tests to validate the
//! client contract end to end. This is the exact server shape the Odin UI implements (documented in
//! `spike/reports/phase1-stream67-ffi-tail.md`):
//!
//! - a unix domain socket at `$TMPDIR/ferro-ui-<pid>.sock`, unlinked before bind and on shutdown;
//! - each accepted connection is peer-verified (`getsockopt(LOCAL_PEERCRED)` — the uid must match the
//!   server's); non-matching peers are refused before a single byte is read;
//! - one JSON object per line in each direction, exactly one reply line per request line;
//! - replies are `{"ok": true, ...}` or `{"ok": false, "error": "..."}`.
//!
//! The harness answers a fixed `state`/`widgets` document and records `click`/`focus`/`type`/`key` requests so
//! tests can assert the client drove the protocol, mirroring what the real window would do.

#![cfg(unix)]
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// The effective pid of a client, per `LOCAL_PEERCRED`/`LOCAL_PEEREPID`. Returns `None` when the platform
/// cannot report credentials (in which case a server must refuse or fall back to directory permissions —
/// never silently trust).
pub fn peer_uid(stream: &UnixStream) -> Option<libc::uid_t> {
    unsafe {
        let mut cred: libc::xucred = std::mem::zeroed();
        let mut len = size_of::<libc::xucred>() as libc::socklen_t;
        let rc = libc::getsockopt(stream.as_raw_fd(), libc::SOL_LOCAL, libc::LOCAL_PEERCRED, (&mut cred as *mut libc::xucred).cast(), &mut len);
        if rc != 0 {
            return None;
        }
        Some(cred.cr_uid)
    }
}

pub struct Harness {
    pub path: PathBuf,
    shutdown: Arc<AtomicBool>,
    recorded: Arc<Mutex<Vec<String>>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl Harness {
    /// Binds a control socket for `pid` inside `dir` (tests use a private dir; the real UI uses `$TMPDIR`)
    /// and serves requests until dropped. `verify_peer` toggles the credential check so tests can prove it
    /// is wired.
    pub fn serve(dir: &Path, pid: u32, verify_peer: bool) -> std::io::Result<Self> {
        let path = dir.join(format!("ferro-ui-{pid}.sock"));
        // Stale sockets from a crashed previous run are replaced, never connected to.
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let recorded: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let (thread_shutdown, thread_recorded) = (shutdown.clone(), recorded.clone());
        let join = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if thread_shutdown.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let recorded = thread_recorded.clone();
                std::thread::spawn(move || handle_connection(stream, verify_peer, recorded));
            }
        });
        Ok(Self { path, shutdown, recorded, join: Some(join) })
    }

    /// Ops the server received, in order (e.g. `click:button:Launch`).
    pub fn recorded(&self) -> Vec<String> {
        self.recorded.lock().unwrap().clone()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        // Wake the accept loop: connect once, then unlink.
        let _ = UnixStream::connect(&self.path);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        // The server unlinks its socket on shutdown; a crashed server leaves it behind for the next bind.
        let _ = std::fs::remove_file(&self.path);
    }
}

fn reply(stream: &mut UnixStream, value: serde_json::Value) {
    let _ = writeln!(stream, "{value}");
}

fn handle_connection(mut stream: UnixStream, verify_peer: bool, recorded: Arc<Mutex<Vec<String>>>) {
    // The credential check happens before any byte is read or written: connecting proves nothing.
    if verify_peer {
        match peer_uid(&stream) {
            Some(uid) if uid == unsafe { libc::getuid() } => {}
            _ => return,
        }
    }
    let mut reader = BufReader::new(stream.try_clone().expect("clone the socket"));
    let mut line = String::new();
    loop {
        line.clear();
        let Ok(n) = reader.read_line(&mut line) else { break };
        if n == 0 {
            break;
        }
        let Ok(request) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
            reply(&mut stream, serde_json::json!({"ok": false, "error": "bad request"}));
            continue;
        };
        let op = request["op"].as_str().unwrap_or("");
        match op {
            "state" => reply(&mut stream, serde_json::json!({
                "ok": true,
                "page": "instance",
                "instance": "test",
                "tab": "overview",
                "dialog": null,
                "toasts": [],
            })),
            "widgets" => reply(&mut stream, serde_json::json!({
                "ok": true,
                "widgets": [
                    {"name": "button:Launch", "x": 10, "y": 20, "w": 100, "h": 30, "layer": 0, "focused": false, "enabled": true, "visible": true},
                    {"name": "top:Instances", "x": 200, "y": 5, "w": 90, "h": 24, "layer": 0, "focused": false, "enabled": true, "visible": true}
                ]
            })),
            "click" | "focus" | "type" | "key" => {
                let detail = request["name"].as_str().or_else(|| request["text"].as_str()).or_else(|| request["key"].as_str()).unwrap_or("");
                recorded.lock().unwrap().push(format!("{op}:{detail}"));
                reply(&mut stream, serde_json::json!({"ok": true}));
            }
            _ => reply(&mut stream, serde_json::json!({"ok": false, "error": format!("unknown op: {op}")})),
        }
    }
}
