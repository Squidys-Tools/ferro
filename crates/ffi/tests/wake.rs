//! End-to-end validation of the unix wake contract the UI depends on: `ferro_wait_handle` returns a pipe read
//! fd that becomes readable when events are queued, `ferro_poll` drains it *before* popping, and a fully
//! drained pipe goes quiet (no busy loop) until the next event.
//!
//! These tests exercise the exact exported ABI the Odin UI binds (`ferro_create`/`ferro_send`/`ferro_poll`/
//! `ferro_wait_handle`), not the internals — same code, same ordering, same fds.

#![cfg(unix)]

use std::ffi::{CStr, CString};
use std::os::unix::io::RawFd;
use std::time::{Duration, Instant};

/// poll(2) readability probe: `timeout_ms < 0` means block forever.
fn readable(fd: RawFd, timeout_ms: i32) -> bool {
    let mut fds = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    let rc = unsafe { libc::poll(&mut fds, 1, timeout_ms) };
    assert!(rc >= 0, "poll failed: {}", std::io::Error::last_os_error());
    rc > 0 && fds.revents & libc::POLLIN != 0
}

struct TestCore {
    ferro: *mut ferro::Ferro,
    fd: RawFd,
}

impl TestCore {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("ferro-ffi-wake-{name}-{}", uuid_simple()));
        std::fs::create_dir_all(&root).unwrap();
        // No network in tests: update checks would emit nondeterministic noise events.
        std::fs::write(root.join("config.toml"), "check_updates = false\n").unwrap();
        let root_c = CString::new(root.to_str().unwrap()).unwrap();
        let mut error: *mut std::ffi::c_char = std::ptr::null_mut();
        let ferro = unsafe { ferro::ferro_create(root_c.as_ptr(), &mut error) };
        if ferro.is_null() {
            let msg = if error.is_null() { "unknown".to_string() } else { unsafe { CStr::from_ptr(error) }.to_string_lossy().into_owned() };
            panic!("ferro_create failed: {msg}");
        }
        let handle = unsafe { ferro::ferro_wait_handle(ferro) };
        assert!(!handle.is_null(), "the wait handle must exist");
        let fd = handle as usize as RawFd;
        assert!(fd >= 0);
        Self { ferro, fd }
    }

    /// Drains the wake pipe and pops one queued event (the pairing the UI uses), or None when the queue is empty.
    fn poll(&self) -> Option<serde_json::Value> {
        let raw = unsafe { ferro::ferro_poll(self.ferro) };
        if raw.is_null() {
            return None;
        }
        let text = unsafe { CStr::from_ptr(raw) }.to_string_lossy().into_owned();
        unsafe { ferro::ferro_free_string(raw) };
        Some(serde_json::from_str(&text).expect("events are json"))
    }

    fn poll_all(&self) -> Vec<serde_json::Value> {
        let mut out = Vec::new();
        while let Some(event) = self.poll() {
            out.push(event);
        }
        out
    }

    fn send(&self, json: &str) -> u64 {
        let json = CString::new(json).unwrap();
        unsafe { ferro::ferro_send(self.ferro, json.as_ptr()) }
    }
}

impl Drop for TestCore {
    fn drop(&mut self) {
        unsafe { ferro::ferro_destroy(self.ferro) };
    }
}

fn uuid_simple() -> String {
    // Good enough for a unique test dir without pulling uuid into the ffi crate.
    format!("{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos())
}

/// Waits until `fd` is readable and then pops events until one satisfies `want`, returning it. Fails the test
/// after `timeout`.
fn wait_for_event(core: &TestCore, timeout: Duration, want: impl Fn(&serde_json::Value) -> bool, what: &str) -> serde_json::Value {
    let deadline = Instant::now() + timeout;
    loop {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        assert!(readable(core.fd, 1000), "the wake fd must report readable while events are queued ({what})");
        if let Some(event) = core.poll_all().into_iter().find(|e| want(e)) {
            return event;
        }
    }
}

#[test]
fn events_signal_the_pipe_and_poll_drains_before_popping() {
    let core = TestCore::new("signal");
    core.poll_all();

    // A garbage command produces an error event synchronously inside ferro_send, so the pipe must already be
    // readable when it returns — no thread timing involved.
    let id = core.send("not json");
    assert!(id != 0);
    assert!(readable(core.fd, 0), "an unread pipe after a synchronous emit means the UI would sleep forever");

    let event = wait_for_event(&core, Duration::from_secs(5), |e| {
        e["type"] == "error" && e["request"] == id
    }, "the bad-command error event");
    assert!(event["message"].as_str().unwrap().contains("bad command"), "{event}");

    // Everything popped and the pipe drained: the fd must go quiet. Noise events (the startup update status)
    // can legitimately re-signal once, so drain again and then require sustained quiet — a byte left behind
    // would re-report readable immediately and forever (the busy loop this test exists to catch).
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        core.poll_all();
        let mut quiet = true;
        for _ in 0..6 {
            if readable(core.fd, 50) {
                quiet = false;
                break;
            }
        }
        if quiet {
            break;
        }
        assert!(Instant::now() < deadline, "the pipe never stayed quiet after a full drain — bytes are being leaked");
    }
}

#[test]
fn a_queued_unpopped_event_keeps_the_pipe_readable() {
    let core = TestCore::new("level");
    core.poll_all();
    // Level-triggered safety: as long as at least one event sits in the queue unpopped, the fd must report
    // readable — otherwise a UI that waits before draining could sleep with events pending. Emit several.
    let first = core.send("bad json one");
    core.send("bad json two");
    wait_for_event(&core, Duration::from_secs(5), |e| e["type"] == "error" && e["request"] == first, "first error");
    // Exactly one event was popped above (poll_all drains everything, so check with a fresh emission):
    // send one more, pop nothing, and confirm the fd is and stays readable.
    core.send("bad json three");
    for _ in 0..5 {
        assert!(readable(core.fd, 100), "an unpopped event must keep the pipe readable");
    }
}

#[test]
fn signals_from_core_worker_threads_wake_a_blocked_waiter() {
    let core = TestCore::new("threaded");
    core.poll_all();
    // `list_instances` completes on a tokio worker thread, unlike the synchronous bad-command path: the
    // notify closure — and therefore the pipe write — runs off the calling thread, which is the real UI
    // scenario (the UI thread is parked in poll() while core workers produce events).
    let id = core.send(r#"{"op":"list_instances"}"#);
    assert!(id != 0);
    let event = wait_for_event(&core, Duration::from_secs(10), |e| {
        e["type"] == "instances" && e["request"] == id
    }, "the async list_instances result");
    assert!(event["instances"].is_array(), "{event}");
}

#[test]
fn the_wait_handle_is_a_valid_cloexec_pipe_fd() {
    let core = TestCore::new("fdshape");
    // fcntl F_GETFD succeeds on the fd and reports close-on-exec, so a spawned game never inherits the wake pipe.
    let flags = unsafe { libc::fcntl(core.fd, libc::F_GETFD) };
    assert!(flags >= 0, "the wait handle must be a valid open fd");
    assert!(flags & libc::FD_CLOEXEC != 0, "the wake fd must be close-on-exec");
    // And it is a pipe: filling it is what EAGAIN-nonblocking writes protect against, so confirm the read end
    // is not blocking-tolerant garbage by checking it reports as a pipe via fstat.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::fstat(core.fd, &mut stat) }, 0);
    assert!(stat.st_mode & libc::S_IFMT == libc::S_IFIFO, "the wait handle must be a pipe fd");
}

/// The shipped artifact itself: `libferro.dylib` must dlopen, export the ABI, and its pipe must carry a signal.
/// (The other tests link the rlib; this one guards the cdylib linkage the UI actually consumes.)
#[test]
fn the_dylib_exports_a_working_abi() {
    let dylib = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/debug/libferro.dylib");
    if !std::path::Path::new(dylib).exists() {
        // Cargo does not build the cdylib for `cargo test` in every configuration; build it here.
        let status = std::process::Command::new(env!("CARGO"))
            .args(["build", "-p", "ferro-ffi"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .status()
            .expect("build the cdylib");
        assert!(status.success());
    }
    let path = CString::new(dylib).unwrap();
    let lib = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    assert!(!lib.is_null(), "dlopen failed: {:?}", unsafe { CStr::from_ptr(libc::dlerror()) }.to_str());
    macro_rules! sym {
        ($name:literal, $ty:ty) => {{
            let name = concat!($name, "\0");
            let ptr = unsafe { libc::dlsym(lib, name.as_ptr().cast()) };
            assert!(!ptr.is_null(), concat!("missing export: ", $name));
            unsafe { std::mem::transmute::<*mut core::ffi::c_void, $ty>(ptr) }
        }};
    }
    let create: unsafe extern "C" fn(*const std::ffi::c_char, *mut *mut std::ffi::c_char) -> *mut core::ffi::c_void = sym!("ferro_create", _);
    let wait_handle: unsafe extern "C" fn(*const core::ffi::c_void) -> *mut core::ffi::c_void = sym!("ferro_wait_handle", _);
    let send: unsafe extern "C" fn(*const core::ffi::c_void, *const std::ffi::c_char) -> u64 = sym!("ferro_send", _);
    let poll_fn: unsafe extern "C" fn(*const core::ffi::c_void) -> *mut std::ffi::c_char = sym!("ferro_poll", _);
    let destroy: unsafe extern "C" fn(*mut core::ffi::c_void) = sym!("ferro_destroy", _);
    let version: unsafe extern "C" fn() -> *const std::ffi::c_char = sym!("ferro_version", _);
    let v = unsafe { CStr::from_ptr(version()) }.to_string_lossy().into_owned();
    assert!(!v.is_empty());

    let root = std::env::temp_dir().join(format!("ferro-ffi-dylib-{}", uuid_simple()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("config.toml"), "check_updates = false\n").unwrap();
    let root_c = CString::new(root.to_str().unwrap()).unwrap();
    let ferro = unsafe { create(root_c.as_ptr(), std::ptr::null_mut()) };
    assert!(!ferro.is_null(), "ferro_create through the dylib");
    let fd = unsafe { wait_handle(ferro) } as usize as RawFd;
    assert!(fd >= 0);
    // Drain anything queued at startup, then confirm a send signals the pipe.
    while !unsafe { poll_fn(ferro) }.is_null() {
        // Leak the handful of startup-event strings; this is a test process.
    }
    let garbage = CString::new("junk").unwrap();
    assert!(unsafe { send(ferro, garbage.as_ptr()) } != 0);
    assert!(readable(fd, 3000), "the dylib's pipe must signal the queued error event");
    let mut saw_error = false;
    for _ in 0..16 {
        let raw = unsafe { poll_fn(ferro) };
        if raw.is_null() {
            break;
        }
        let text = unsafe { CStr::from_ptr(raw) }.to_string_lossy().into_owned();
        if text.contains("bad command") {
            saw_error = true;
        }
    }
    assert!(saw_error, "the error event must come back through the dylib");
    unsafe { destroy(ferro) };
}
