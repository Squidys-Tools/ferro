use std::path::Path;
use std::ptr::null;

use anyhow::{Context, Result, bail};
use windows_sys::Win32::Foundation::{
    CloseHandle, WAIT_ABANDONED, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

use crate::paths::normalize_process_path;
use crate::util::wide;

/// A per-install-directory mutex that serialises setup transactions in this session.
///
/// The guard is deliberately bound to the thread that acquired it: Windows mutex ownership is
/// thread-relative, so this type must not be moved to another thread after acquisition.
pub(crate) struct InstallLock {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

impl InstallLock {
    pub(crate) fn acquire(target: &Path) -> Result<Self> {
        let normalized = normalize_process_path(target);
        let mut hash = 0xcbf29ce484222325u64;
        for byte in normalized.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        let name = wide(&format!("Local\\ferro-setup-{hash:016x}"));
        let handle = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error())
                .context("couldn't create the Ferro setup mutex");
        }

        let wait = unsafe { WaitForSingleObject(handle, 0) };
        match wait {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Self { handle }),
            WAIT_TIMEOUT => {
                unsafe { CloseHandle(handle) };
                bail!(
                    "another Ferro setup operation is already running for {}; wait for it to finish, then run setup again",
                    target.display()
                )
            }
            WAIT_FAILED => {
                let error = std::io::Error::last_os_error();
                unsafe { CloseHandle(handle) };
                Err(error).context("couldn't lock the Ferro install location")
            }
            other => {
                unsafe { CloseHandle(handle) };
                bail!("locking the Ferro install location returned unexpected wait status {other}")
            }
        }
    }
}

impl Drop for InstallLock {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.handle);
            CloseHandle(self.handle);
        }
    }
}
