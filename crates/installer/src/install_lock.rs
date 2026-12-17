#[cfg(test)]
use std::cell::RefCell;
use std::fs::File;
use std::io::ErrorKind;
use std::os::windows::io::FromRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use anyhow::{Context, Result, bail};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_SHARING_VIOLATION, INVALID_HANDLE_VALUE, WAIT_ABANDONED, WAIT_FAILED,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, OPEN_ALWAYS, SYNCHRONIZE,
};
use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData;

use crate::paths::{known_folder, normalize_process_path};
use crate::util::{wide, wide_path};

#[cfg(test)]
thread_local! {
    static LOCK_BASE_OVERRIDE: RefCell<Option<PathBuf>> = RefCell::new(None);
}

/// Runs `run` with the install-lock base directory pointed at `base` on this thread.
/// This is test infrastructure: production locking must use the per-user LocalAppData location so
/// installer copies in every logon session contend for the same file.
#[cfg(test)]
pub fn with_lock_base_override_for_tests<T>(base: &Path, run: impl FnOnce() -> T) -> T {
    struct Reset(Option<PathBuf>);

    impl Drop for Reset {
        fn drop(&mut self) {
            LOCK_BASE_OVERRIDE.with(|cell| {
                let _ = cell.replace(self.0.take());
            });
        }
    }

    let previous = LOCK_BASE_OVERRIDE.with(|cell| cell.replace(Some(base.to_path_buf())));
    let _reset = Reset(previous);
    run()
}

#[cfg(test)]
fn test_lock_base_override() -> Option<PathBuf> {
    LOCK_BASE_OVERRIDE.with(|cell| cell.borrow().clone())
}

#[cfg(not(test))]
fn test_lock_base_override() -> Option<PathBuf> {
    None
}

fn lock_base_dir() -> Result<PathBuf> {
    if let Some(base) = test_lock_base_override() {
        return Ok(base);
    }
    Ok(known_folder(&FOLDERID_LocalAppData)?
        .join("Ferro Setup")
        .join("locks"))
}

/// Serialises setup transactions for one install directory.
///
/// The primary lock is an exclusively opened file in a short per-user lock directory. Its name is
/// keyed to the canonical install path, so every logon session for this user races for the same
/// file regardless of terminal-services object-namespace availability, and setup does not need
/// write access to the install directory's parent. It is opened with FILE_FLAG_DELETE_ON_CLOSE:
/// process death closes the handle and removes the lock file, so a crash cannot leave a stale lock
/// behind. There is deliberately no weaker fallback; failure to acquire this lock fails setup
/// closed.
///
/// The legacy `Local\ferro-setup-<hash>` mutex is then acquired for compatibility with older
/// Ferro installers, which know only that mutex. New installers always use this fixed order (lock
/// file, then legacy mutex); older installers never wait on the lock file, so the ordering cannot
/// deadlock. Windows mutex ownership is thread-relative, so this guard must not be moved to
/// another thread after acquisition.
pub(crate) struct InstallLock {
    _lock_file: LockFile,
    legacy_mutex: windows_sys::Win32::Foundation::HANDLE,
}

impl InstallLock {
    pub(crate) fn acquire(target: &Path) -> Result<Self> {
        let hash = install_lock_hash(target);
        let lock_base = lock_base_dir()?;
        let lock_path = install_lock_file_path(&lock_base, hash);
        let legacy_name = legacy_install_lock_name(hash);
        Self::acquire_parts(target, &lock_base, &lock_path, &legacy_name)
    }

    fn acquire_parts(
        target: &Path,
        lock_base: &Path,
        lock_path: &Path,
        legacy_name: &str,
    ) -> Result<Self> {
        let file = match open_lock_file_with_retry(lock_path) {
            Ok(file) => file,
            Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {
                remove_empty_lock_dirs(lock_base);
                bail!(
                    "another Ferro setup operation is already running for {}; wait for it to finish, then run setup again",
                    target.display()
                )
            }
            Err(error) => {
                remove_empty_lock_dirs(lock_base);
                return Err(error).with_context(|| {
                    format!(
                        "couldn't acquire the cross-session Ferro setup lock {}; setup will not continue without it",
                        lock_path.display()
                    )
                });
            }
        };
        let lock_file = LockFile::new(file, lock_base);

        let legacy_wide = wide(legacy_name);
        let legacy_mutex = create_mutex(&legacy_wide).context(
            "couldn't create or open the compatibility Ferro setup mutex; setup will not continue without cross-session locking",
        )?;
        match wait_for_mutex(legacy_mutex) {
            MutexWait::Acquired => Ok(Self {
                _lock_file: lock_file,
                legacy_mutex,
            }),
            MutexWait::Busy => {
                unsafe { CloseHandle(legacy_mutex) };
                bail!(
                    "another Ferro setup operation is already running for {}; wait for it to finish, then run setup again",
                    target.display()
                )
            }
            MutexWait::Failed(error) => {
                unsafe { CloseHandle(legacy_mutex) };
                Err(error).context("couldn't lock the Ferro install location")
            }
            MutexWait::Unexpected(status) => {
                unsafe { CloseHandle(legacy_mutex) };
                bail!("locking the Ferro install location returned unexpected wait status {status}")
            }
        }
    }
}

impl Drop for InstallLock {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.legacy_mutex);
            CloseHandle(self.legacy_mutex);
        }
    }
}

struct LockFile {
    file: Option<File>,
    cleanup_dirs: Vec<PathBuf>,
}

impl LockFile {
    fn new(file: File, lock_base: &Path) -> Self {
        Self {
            file: Some(file),
            cleanup_dirs: lock_cleanup_dirs(lock_base),
        }
    }
}

impl Drop for LockFile {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            drop(file);
        }
        for dir in &self.cleanup_dirs {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

fn lock_cleanup_dirs(lock_base: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![lock_base.to_path_buf()];
    if lock_base
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("locks"))
        && let Some(parent) = lock_base.parent()
        && parent
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("Ferro Setup"))
    {
        dirs.push(parent.to_path_buf());
    }
    dirs
}

fn remove_empty_lock_dirs(lock_base: &Path) {
    for dir in lock_cleanup_dirs(lock_base) {
        let _ = std::fs::remove_dir(dir);
    }
}

fn install_lock_file_path(lock_base: &Path, hash: u64) -> PathBuf {
    lock_base.join(format!("{hash:016x}.lock"))
}

fn legacy_install_lock_name(hash: u64) -> String {
    format!(r"Local\ferro-setup-{hash:016x}")
}

fn install_lock_hash(target: &Path) -> u64 {
    let normalized = normalize_process_path(target);
    let mut hash = 0xcbf29ce484222325u64;
    for byte in normalized.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn open_lock_file_with_retry(path: &Path) -> std::io::Result<File> {
    let mut first_not_found = None;
    for attempt in 0..4 {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        match open_lock_file(path) {
            Ok(file) => return Ok(file),
            Err(error) if attempt < 3 && error.kind() == ErrorKind::NotFound => {
                first_not_found = Some(error);
            }
            Err(error) => return Err(error),
        }
    }
    Err(first_not_found.unwrap_or_else(|| {
        std::io::Error::new(ErrorKind::NotFound, "the setup lock folder is missing")
    }))
}

fn open_lock_file(path: &Path) -> std::io::Result<File> {
    let path = wide_path(path);
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            0,
            null(),
            OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_handle(handle as _) })
}

fn create_mutex(
    name: &[u16],
) -> std::result::Result<windows_sys::Win32::Foundation::HANDLE, std::io::Error> {
    let handle = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    Ok(handle)
}

enum MutexWait {
    Acquired,
    Busy,
    Failed(std::io::Error),
    Unexpected(u32),
}

fn wait_for_mutex(handle: windows_sys::Win32::Foundation::HANDLE) -> MutexWait {
    let wait = unsafe { WaitForSingleObject(handle, 0) };
    match wait {
        // WAIT_ABANDONED means the previous owning thread died without releasing the lock.
        // Ownership has been transferred to this thread; the journaled install transaction
        // recovery below decides what on-disk state is safe to roll forward or restore.
        WAIT_OBJECT_0 | WAIT_ABANDONED => MutexWait::Acquired,
        WAIT_TIMEOUT => MutexWait::Busy,
        WAIT_FAILED => MutexWait::Failed(std::io::Error::last_os_error()),
        other => MutexWait::Unexpected(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::validate_install_dir;
    use crate::testutil::temp_test_dir;
    use crate::util::create_junction;

    fn test_lock_base(name: &str) -> (PathBuf, PathBuf) {
        let root = temp_test_dir(name);
        let base = root.join("Ferro Setup").join("locks");
        (root, base)
    }

    #[test]
    fn lock_names_are_keyed_to_the_normalized_install_path() {
        let mixed = install_lock_hash(Path::new("C:/Users/Me/AppData/Local/Programs/Ferro/"));
        let lower = install_lock_hash(Path::new(r"c:\users\me\appdata\local\programs\ferro"));
        let other = install_lock_hash(Path::new(r"c:\users\me\appdata\local\programs\other"));
        assert_eq!(mixed, lower);
        assert_ne!(mixed, other);

        let target = Path::new("C:/Users/Me/AppData/Local/Programs/Ferro");
        let hash = install_lock_hash(target);
        let legacy = legacy_install_lock_name(hash);
        assert!(legacy.starts_with(r"Local\ferro-setup-"));
        let lock_base = Path::new(r"C:\Users\Me\AppData\Local\Ferro Setup\locks");
        let lock_path = install_lock_file_path(lock_base, hash);
        assert_eq!(lock_path.parent().unwrap(), lock_base);
        assert_eq!(
            lock_path.file_name().unwrap().to_string_lossy(),
            format!("{hash:016x}.lock")
        );
    }

    #[test]
    fn junction_spellings_share_one_lock_identity_as_the_target_is_created() {
        let root = temp_test_dir("junction-lock-identity");
        let real = root.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = root.join("link");
        create_junction(&link, &real);
        let link_target = link.join("missing").join("Ferro");
        let real_target = real.join("missing").join("Ferro");

        let assert_one_identity = || {
            let through_link = validate_install_dir(&link_target).unwrap();
            let through_real = validate_install_dir(&real_target).unwrap();
            assert_eq!(through_link, through_real);
            assert_eq!(
                install_lock_hash(&through_link),
                install_lock_hash(&through_real)
            );
        };

        assert_one_identity();
        std::fs::create_dir_all(real.join("missing")).unwrap();
        assert_one_identity();
        std::fs::create_dir_all(&real_target).unwrap();
        assert_one_identity();

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_too_long_install_path_still_gets_a_short_per_user_lock_path() {
        let (root, lock_base) = test_lock_base("long-target-lock-path");
        // The old beside-the-install lock name added 34 characters to this parent. At a legal
        // 231-character target the old lock path is exactly at the MAX_PATH boundary and any
        // slightly longer target put it past CreateFileW's limit.
        let target = PathBuf::from(format!(r"C:\{}\abcde", "a".repeat(222)));
        assert_eq!(wide_path(&target).len() - 1, 231);
        let old_lock_len = wide_path(&target.parent().unwrap().join("x")).len() - 1 - 1 + 34;
        assert_eq!(old_lock_len, 260);

        let hash = install_lock_hash(&target);
        let lock_path = install_lock_file_path(&lock_base, hash);
        assert!(
            wide_path(&lock_path).len() - 1 <= 259,
            "the per-user lock path itself must stay inside MAX_PATH: {}",
            lock_path.display()
        );

        with_lock_base_override_for_tests(&lock_base, || {
            let first = InstallLock::acquire(&target).unwrap();
            assert!(lock_path.is_file());
            drop(first);
        });
        assert!(
            !lock_path.exists(),
            "the delete-on-close setup lock should disappear when released"
        );
        assert!(
            !lock_base.exists(),
            "the empty per-user lock directory should be removed"
        );
        assert!(
            !lock_base.parent().unwrap().exists(),
            "the empty Ferro Setup lock parent should be removed"
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn lock_file_contention_fails_closed() {
        let (root, lock_base) = test_lock_base("install-lock-contention");
        with_lock_base_override_for_tests(&lock_base, || {
            let target = temp_test_dir("install-lock-contention-target");
            let first = InstallLock::acquire(&target).unwrap();
            let hash = install_lock_hash(&target);
            let lock_path = install_lock_file_path(&lock_base, hash);
            assert!(lock_path.is_file());

            let second = InstallLock::acquire(&target);
            let error = match second {
                Ok(_) => panic!("the contended setup lock should not be acquired"),
                Err(error) => error,
            };
            assert!(
                format!("{error:#}").contains("another Ferro setup operation is already running"),
                "{error:#}"
            );

            drop(first);
            assert!(
                !lock_path.exists(),
                "the delete-on-close setup lock should disappear when released"
            );
            let third = InstallLock::acquire(&target).unwrap();
            drop(third);
        });
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn held_legacy_local_mutex_blocks_the_new_installer() {
        let (root, lock_base) = test_lock_base("legacy-install-lock");
        with_lock_base_override_for_tests(&lock_base, || {
            let target = temp_test_dir("legacy-install-lock-target");
            let hash = install_lock_hash(&target);
            let name = legacy_install_lock_name(hash);
            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            let (stop_tx, stop_rx) = std::sync::mpsc::channel();
            let holder = std::thread::spawn(move || {
                let wide_name = wide(&name);
                let handle = create_mutex(&wide_name).unwrap();
                let wait = unsafe { WaitForSingleObject(handle, 0) };
                assert!(matches!(wait, WAIT_OBJECT_0 | WAIT_ABANDONED));
                ready_tx.send(()).unwrap();
                let _ = stop_rx.recv();
                unsafe {
                    ReleaseMutex(handle);
                    CloseHandle(handle);
                }
            });
            ready_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();

            let result = InstallLock::acquire(&target);
            stop_tx.send(()).unwrap();
            holder.join().unwrap();
            let error = match result {
                Ok(_) => panic!("a held legacy mutex should block the new installer"),
                Err(error) => error,
            };
            assert!(
                format!("{error:#}").contains("another Ferro setup operation is already running"),
                "{error:#}"
            );

            let lock = InstallLock::acquire(&target).unwrap();
            drop(lock);
        });
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn abandoned_legacy_mutex_is_acquired_instead_of_looking_like_a_live_setup() {
        let target = temp_test_dir("abandoned-install-lock");
        let hash = install_lock_hash(&target);
        let name = legacy_install_lock_name(hash);
        let holder_name = name.clone();
        std::thread::spawn(move || {
            let wide_name = wide(&holder_name);
            let handle = create_mutex(&wide_name).unwrap();
            let wait = unsafe { WaitForSingleObject(handle, 0) };
            assert!(matches!(wait, WAIT_OBJECT_0 | WAIT_ABANDONED));
            // HANDLE is a raw pointer with no destructor, so the kernel object stays open while
            // this owning thread exits; mutex ownership is nevertheless abandoned.
        })
        .join()
        .unwrap();

        let wide_name = wide(&name);
        let handle = create_mutex(&wide_name).unwrap();
        let wait = unsafe { WaitForSingleObject(handle, 0) };
        assert_eq!(
            wait, WAIT_ABANDONED,
            "an abandoned setup mutex should transfer ownership"
        );
        unsafe {
            ReleaseMutex(handle);
            CloseHandle(handle);
        }
    }
}
