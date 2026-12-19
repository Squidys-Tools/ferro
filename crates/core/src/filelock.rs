//! Exclusive cross-process file locks (operation lock, account-store lock, update lock). Windows expresses
//! exclusivity by opening the lock file with `share_mode(0)` — the open itself fails while anyone else holds
//! the file. POSIX has no share modes at all: opening a file someone else holds always succeeds, so exclusion
//! comes from `flock` (what `std::fs::File::try_lock` uses on macOS) instead.
//!
//! Two semantic differences matter and are handled here:
//!
//! - `flock`/`fcntl` locks are advisory. A non-cooperating process can still open or write the locked file;
//!   locking only works between ferro processes, which is the same practical guarantee the Windows share modes
//!   gave (they only ever blocked cooperating opens too — ferro itself is the only process that opens these
//!   files for writing).
//! - Depending on the platform's lock implementation, a second lock attempt on the same path *within one
//!   process* may succeed where Windows would fail. ferro's operation/account/update locks are always meant to
//!   be exclusive process-wide as well, so this module layers a small in-process registry under the OS lock
//!   on every platform. That also makes the tests deterministic across OSes: two acquisitions of the same lock
//!   path never coexist in one process.
//!
//! `try_lock_file` returns `Ok(None)` for "held by someone else" — callers keep their existing wait/retry
//! loops unchanged — and `Err` only for real I/O failures.

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

/// A held exclusive lock. The file and the OS-level lock are released when it is dropped (or when the process
/// dies, whichever comes first).
pub(crate) struct FileLock {
    _file: std::fs::File,
    key: String,
}

impl Drop for FileLock {
    fn drop(&mut self) {
        release_registry_key(&self.key);
    }
}

struct LockRegistry {
    // Presence means the lock is held by this process. Values are unit; entries are inserted before the OS
    // lock attempt and removed by `FileLock::drop`.
    held: Mutex<HashMap<String, ()>>,
}

fn registry() -> &'static LockRegistry {
    static REGISTRY: OnceLock<LockRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| LockRegistry { held: Mutex::new(HashMap::new()) })
}

fn lock_key(path: &Path) -> String {
    // Identity for in-process exclusion only, so a consistent absolute spelling is enough (no case folding:
    // the OS lock is the authority across processes, and within one process every locker uses the same path).
    crate::fs::normalized_absolute(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn release_registry_key(key: &str) {
    registry()
        .held
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(key);
}

/// Opens (creating) `path` and tries to take the exclusive lock. `Ok(None)` means another process — or this
/// process, through a different acquisition — already holds it.
pub(crate) fn try_lock_file(path: &Path) -> io::Result<Option<FileLock>> {
    let key = lock_key(path);
    {
        let mut held = registry().held.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if held.contains_key(&key) {
            return Ok(None);
        }
        // Reserve before touching the OS so a racing acquisition in this process loses even if the OS lock
        // would let both through.
        held.insert(key.clone(), ());
    }
    let outcome = open_and_lock(path);
    match outcome {
        Ok(Some(file)) => Ok(Some(FileLock { _file: file, key })),
        Ok(None) => {
            release_registry_key(&key);
            Ok(None)
        }
        Err(error) => {
            release_registry_key(&key);
            Err(error)
        }
    }
}

#[cfg(windows)]
fn open_and_lock(path: &Path) -> io::Result<Option<std::fs::File>> {
    // On Windows the exclusive open is the lock: share_mode(0) makes any second open fail while the file is
    // held. ERROR_ACCESS_DENIED is treated as contention too, matching the previous call sites (an open of a
    // locking process's file can surface as 5 rather than 32/33 in some configurations).
    use std::os::windows::fs::OpenOptionsExt;
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    match std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).share_mode(0).open(path) {
        Ok(file) => Ok(Some(file)),
        Err(e) if matches!(e.raw_os_error(), Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)) => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(unix)]
fn open_and_lock(path: &Path) -> io::Result<Option<std::fs::File>> {
    // POSIX: the open always succeeds; exclusion is the flock.
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ferro-lock-{name}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_second_acquisition_in_the_same_process_fails_while_held() {
        let dir = test_dir("in-process");
        let path = dir.join("op.lock");
        let first = try_lock_file(&path).unwrap().expect("first lock");
        assert!(try_lock_file(&path).unwrap().is_none(), "the lock is exclusive across opens in one process");
        drop(first);
        assert!(try_lock_file(&path).unwrap().is_some(), "dropping releases the lock");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn two_processes_cannot_hold_the_lock() {
        let dir = test_dir("cross-process");
        let path = dir.join("op.lock");
        let lock = try_lock_file(&path).unwrap().expect("first lock");
        // Probe from a second copy of this test binary: it must fail to acquire the same lock.
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["filelock::tests::cross_process_lock_probe", "--ignored", "--nocapture"])
            .env("FERRO_LOCK_PROBE", &path)
            .output()
            .expect("spawn the probe copy of the test binary");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("probe-contended"),
            "the probe process must see the lock as held (stdout: {stdout}, stderr: {})",
            String::from_utf8_lossy(&output.stderr)
        );
        drop(lock);

        // After release, the same probe acquires it.
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["filelock::tests::cross_process_lock_probe", "--ignored", "--nocapture"])
            .env("FERRO_LOCK_PROBE", &path)
            .output()
            .expect("spawn the probe copy of the test binary");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("probe-acquired"),
            "the probe acquires once the holder dropped the lock"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Helper entry point for `two_processes_cannot_hold_the_lock`; prints what a fresh process observes.
    #[test]
    #[ignore = "probe child; only runs as a spawned subprocess"]
    fn cross_process_lock_probe() {
        let Some(path) = std::env::var_os("FERRO_LOCK_PROBE") else { return };
        match try_lock_file(Path::new(&path)) {
            Ok(None) => println!("probe-contended"),
            Ok(Some(_lock)) => println!("probe-acquired"),
            Err(e) => println!("probe-error: {e}"),
        }
    }
}
