//! End-to-end validation of `ferro ui` against a reference control-socket server: the real CLI binary driving
//! the unix socket the way it will drive the Odin UI's window.

#![cfg(unix)]

use std::process::{Command, Stdio};

#[path = "ui_harness/mod.rs"]
mod harness;

fn test_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("ferro-ui-e2e-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn ferro(args: &[&str], tmp: &std::path::Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_ferro"))
        .args(args)
        // The client discovers sockets in `$TMPDIR`; point it at the private test dir so the scan is
        // deterministic regardless of what else runs on this machine.
        .env("TMPDIR", tmp)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run ferro")
}

#[test]
fn cli_drives_a_control_socket_end_to_end() {
    let dir = test_dir("roundtrip");
    let server = harness::Harness::serve(&dir, 4242, true).unwrap();

    let out = ferro(&["ui", "--pid", "4242", "state"], &dir);
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"page\": \"instance\""), "{stdout}");

    let out = ferro(&["ui", "--pid", "4242", "click", "button:Launch"], &dir);
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    for _ in 0..50 {
        if !server.recorded().is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(server.recorded(), vec!["click:button:Launch".to_string()]);

    // widgets formatting comes from the CLI, fed by the server's reply.
    let out = ferro(&["ui", "--pid", "4242", "widgets"], &dir);
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("button:Launch"), "{stdout}");
    assert!(stdout.contains("top:Instances"), "{stdout}");

    // Discovery without --pid: exactly one socket means no ambiguity.
    let out = ferro(&["ui", "state"], &dir);
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    drop(server);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The full unix contract at the harness level: one JSON line per request, peer-verified connections, canned
/// replies — exactly the server shape the Odin UI implements (see `spike/reports/phase1-stream67-ffi-tail.md`).
#[test]
fn harness_round_trips_the_protocol() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    let dir = test_dir("harness");
    let server = harness::Harness::serve(&dir, 4242, true).unwrap();

    let mut stream = UnixStream::connect(&server.path).unwrap();
    writeln!(stream, r#"{{"op":"state"}}"#).unwrap();
    let mut line = String::new();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    reader.read_line(&mut line).unwrap();
    let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["ok"], true);
    assert_eq!(reply["page"], "instance");

    // One connection serves many request/reply pairs, in order.
    writeln!(stream, r#"{{"op":"click","name":"button:Launch","double":false}}"#).unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["ok"], true);
    writeln!(stream, r#"{{"op":"explode"}}"#).unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["ok"], false);
    assert!(reply["error"].as_str().unwrap().contains("unknown op"), "{reply}");

    for _ in 0..50 {
        if !server.recorded().is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(server.recorded(), vec!["click:button:Launch".to_string()]);
    let sock_path = server.path.clone();
    drop(server);
    // The server unlinks its socket on shutdown.
    assert!(!sock_path.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `LOCAL_PEERCRED` actually reports credentials on macOS unix sockets: the server must observe this user's
/// uid for a connection made by this process, which is what makes the enforcement hook meaningful (a broken
/// implementation would refuse everyone or no one, and the negative case can't be tested without root).
#[test]
fn peer_credentials_are_visible_to_the_server() {
    use std::os::unix::net::UnixStream;
    let dir = test_dir("peercred");
    let server = harness::Harness::serve(&dir, 4343, true).unwrap();
    let stream = UnixStream::connect(&server.path).unwrap();
    let uid = harness::peer_uid(&stream);
    assert_eq!(uid, Some(unsafe { libc::getuid() }), "the server side must see the connecting user's uid");
    drop(server);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn discovery_errors_are_helpful() {
    let dir = test_dir("discovery");
    // No sockets at all.
    let out = ferro(&["ui", "state"], &dir);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no ferro-ui window is running"), "{}", String::from_utf8_lossy(&out.stderr));

    // Two windows: ambiguity is reported with the pids.
    let _one = harness::Harness::serve(&dir, 1111, false).unwrap();
    let _two = harness::Harness::serve(&dir, 2222, false).unwrap();
    let out = ferro(&["ui", "state"], &dir);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("several ferro-ui windows") && stderr.contains("--pid"), "{stderr}");

    // A stale socket (no server behind it) surfaces as a connection failure, not a hang.
    let sock = std::os::unix::net::UnixListener::bind(dir.join("ferro-ui-9999.sock")).unwrap();
    drop(sock);
    let out = ferro(&["ui", "--pid", "9999", "state"], &dir);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("connecting to"), "{}", String::from_utf8_lossy(&out.stderr));
    drop((_one, _two));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Crashed windows leave their socket files behind. Discovery must ignore them: one live window plus any
/// number of stale sockets still means exactly one window is running — otherwise every `kill -9` of a test
/// window would poison `ferro ui` for the rest of the login session.
#[test]
fn stale_sockets_are_not_windows() {
    let dir = test_dir("stale");
    // Two stale sockets: bound, then the listener dropped — the file stays, nothing accepts.
    for pid in [5551u32, 5552] {
        let sock = std::os::unix::net::UnixListener::bind(dir.join(format!("ferro-ui-{pid}.sock"))).unwrap();
        drop(sock);
    }
    let out = ferro(&["ui", "state"], &dir);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no ferro-ui window is running"), "{}", String::from_utf8_lossy(&out.stderr));

    // With one real server among the stale sockets there is no ambiguity.
    let server = harness::Harness::serve(&dir, 5553, false).unwrap();
    let out = ferro(&["ui", "state"], &dir);
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("\"page\": \"instance\""));
    drop(server);

    // Two live servers are still ambiguous, and the message lists only live pids.
    let one = harness::Harness::serve(&dir, 5554, false).unwrap();
    let two = harness::Harness::serve(&dir, 5555, false).unwrap();
    let out = ferro(&["ui", "state"], &dir);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("5554") && stderr.contains("5555"), "{stderr}");
    assert!(!stderr.contains("5551"), "stale pids must not appear: {stderr}");
    drop((one, two));
    let _ = std::fs::remove_dir_all(&dir);
}
