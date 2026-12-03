//! C ABI over `ferro_core::api::Host`. Every string crossing the boundary is UTF-8 JSON;
//! strings returned by ferro must be released with `ferro_free_string`.

#![allow(clippy::missing_safety_doc)] // the contract is the same for every export; see the module docs

use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::ptr::{null, null_mut};

use ferro_core::api::Host;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

pub struct Ferro {
    host: Host,
    event: HANDLE,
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
/// may still signal it during shutdown, and closing it would let Windows recycle the handle value.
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

/// Next queued JSON event, or null when the queue is empty.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ferro_poll(ferro: *const Ferro) -> *mut c_char {
    if ferro.is_null() {
        return null_mut();
    }
    let host = unsafe { &(*ferro).host };
    catch_unwind(AssertUnwindSafe(|| host.poll())).ok().flatten().map_or(null_mut(), to_c)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ferro_free_string(s: *mut c_char) {
    if !s.is_null() {
        drop(unsafe { CString::from_raw(s) });
    }
}

/// Win32 event handle signalled when events are queued. Wait on it with `MsgWaitForMultipleObjects`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ferro_wait_handle(ferro: *const Ferro) -> *mut c_void {
    if ferro.is_null() { null_mut() } else { unsafe { (*ferro).event } }
}

#[unsafe(no_mangle)]
pub extern "C" fn ferro_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast()
}
