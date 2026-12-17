//! C ABI over `ferro_core::api::Host`. Every string crossing the boundary is UTF-8 JSON;
//! strings returned by ferro must be released with `ferro_free_string`.

#![allow(clippy::missing_safety_doc)] // the contract is the same for every export; see the module docs

use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
#[cfg(windows)]
use std::ptr::null;
use std::ptr::null_mut;

use ferro_core::api::Host;
#[cfg(windows)]
use windows_sys::Win32::Foundation::HANDLE;
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

/// The wake object the UI waits on. Windows: an auto-reset Win32 event handle. POSIX: a pipe whose read end is
/// handed out as the "handle"; the write end is non-blocking so a core worker never stalls signalling a pipe
/// nobody has drained yet.
pub struct Ferro {
    host: Host,
    #[cfg(windows)]
    event: HANDLE,
    #[cfg(unix)]
    pipe: PipeWake,
}

/// A self-pipe wake channel: `signal` writes one byte (never blocking), `drain` empties the read side. Both fds
/// are deliberately never closed — see `ferro_destroy`.
#[cfg(unix)]
struct PipeWake {
    read_fd: std::os::unix::io::RawFd,
    write_fd: std::os::unix::io::RawFd,
}

#[cfg(unix)]
impl PipeWake {
    fn new() -> std::io::Result<Self> {
        // macOS has no pipe2; set CLOEXEC and NONBLOCK with fcntl after the fact.
        let mut fds = [-1 as std::os::unix::io::RawFd; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let [read_fd, write_fd] = fds;
        for fd in [read_fd, write_fd] {
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        if unsafe { libc::fcntl(write_fd, libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self { read_fd, write_fd })
    }

    /// Wakes a waiting UI. A full pipe is already readable, which is itself the signal, so `EAGAIN` is success.
    fn signal(write_fd: std::os::unix::io::RawFd) {
        let byte = 0u8;
        unsafe { libc::write(write_fd, (&byte as *const u8).cast(), 1) };
    }

    /// Empties the pipe; called from `ferro_poll` *before* popping the queue. Drain-then-pop ordering is what
    /// makes the level-triggered pipe race-free: a write that lands between the drain and the pop either belongs
    /// to an event the pop will still see (the push happened before the write), or it stays in the pipe and
    /// triggers one more spurious-but-harmless wakeup that pops the event next round. The reverse order could
    /// consume a byte whose event was never popped and sleep forever with events pending.
    fn drain(&self) {
        unsafe { libc::fcntl(self.read_fd, libc::F_SETFL, libc::O_NONBLOCK) };
        let mut buf = [0u8; 256];
        loop {
            let read = unsafe { libc::read(self.read_fd, buf.as_mut_ptr().cast(), buf.len()) };
            if read <= 0 {
                break;
            }
        }
    }
}

fn to_c(s: String) -> *mut c_char {
    CString::new(s).map_or(null_mut(), CString::into_raw)
}

/// Creates the core. `root` may be null for the default data directory.
/// On failure returns null and, if `error` is non-null, stores a message there.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ferro_create(root: *const c_char, error: *mut *mut c_char) -> *mut Ferro {
    let result = catch_unwind(|| -> Result<*mut Ferro, String> {
        let root = match root.is_null() {
            true => None,
            false => Some(PathBuf::from(unsafe { CStr::from_ptr(root) }.to_str().map_err(|e| e.to_string())?)),
        };
        #[cfg(windows)]
        {
            // Auto-reset event the UI waits on; set whenever an event is queued.
            let event = unsafe { CreateEventW(null(), 0, 0, null()) };
            if event.is_null() {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let raw = event as usize;
            let host = Host::new(root, Box::new(move || unsafe {
                SetEvent(raw as HANDLE);
            }))
            .map_err(|e| format!("{e:#}"))?;
            Ok(Box::into_raw(Box::new(Ferro { host, event })))
        }
        #[cfg(unix)]
        {
            let pipe = PipeWake::new().map_err(|e| e.to_string())?;
            let write_fd = pipe.write_fd;
            let host = Host::new(root, Box::new(move || PipeWake::signal(write_fd))).map_err(|e| format!("{e:#}"))?;
            Ok(Box::into_raw(Box::new(Ferro { host, pipe })))
        }
    });
    let msg = match result {
        Ok(Ok(ferro)) => return ferro,
        Ok(Err(msg)) => msg,
        Err(_) => "ferro panicked during startup".to_string(),
    };
    if !error.is_null() {
        unsafe { *error = to_c(msg) };
    }
    null_mut()
}

/// Destroys the core. The wait handle is intentionally not closed: blocking tasks (such as a game-exit watcher)
/// may still signal it during shutdown, and closing it would let the OS recycle the handle or fd value into a
/// different object another thread then signals by mistake. The leak is one handle/pipe pair per process
/// lifetime in practice.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ferro_destroy(ferro: *mut Ferro) {
    if !ferro.is_null() {
        drop(unsafe { Box::from_raw(ferro) });
    }
}

/// Queues a JSON command; returns its request id, or 0 if the arguments are invalid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ferro_send(ferro: *const Ferro, json: *const c_char) -> u64 {
    if ferro.is_null() || json.is_null() {
        return 0;
    }
    let Ok(json) = unsafe { CStr::from_ptr(json) }.to_str() else { return 0 };
    let host = unsafe { &(*ferro).host };
    catch_unwind(AssertUnwindSafe(|| host.send(json))).unwrap_or(0)
}

/// Next queued JSON event, or null when the queue is empty. On POSIX this also drains the wake pipe first (see
/// `PipeWake::drain` for the ordering argument), so a UI that waits on the fd and then polls until null never
/// sleeps with events pending.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ferro_poll(ferro: *const Ferro) -> *mut c_char {
    if ferro.is_null() {
        return null_mut();
    }
    let ferro_ref = unsafe { &*ferro };
    #[cfg(unix)]
    ferro_ref.pipe.drain();
    catch_unwind(AssertUnwindSafe(|| ferro_ref.host.poll())).ok().flatten().map_or(null_mut(), to_c)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ferro_free_string(s: *mut c_char) {
    if !s.is_null() {
        drop(unsafe { CString::from_raw(s) });
    }
}

/// The wake object signalled when events are queued. Windows: a Win32 event handle, wait with
/// `MsgWaitForMultipleObjects`. POSIX: the pipe's read end as a file descriptor (cast through the pointer),
/// wait with `poll`/`select`/`kqueue` and drain it by calling `ferro_poll` until null — do not read it
/// directly, draining is part of `ferro_poll`'s ordering.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ferro_wait_handle(ferro: *const Ferro) -> *mut c_void {
    if ferro.is_null() {
        return null_mut();
    }
    #[cfg(windows)]
    {
        unsafe { (*ferro).event }
    }
    #[cfg(unix)]
    {
        unsafe { (*ferro).pipe.read_fd as *mut c_void }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ferro_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast()
}
