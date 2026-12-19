//! POSIX filesystem mechanics. Nearly everything the Windows side contends with simply doesn't exist here:
//! no MAX_PATH (so no verbatim extended paths), no sharing violations on open files (rename is atomic and
//! replacing), no ACL inheritance to preserve across atomic-write replacement, no 8.3 aliases, and symlinks are
//! the only reparse-like object.

use std::path::{Path, PathBuf};

/// The absolute form of the path with `.`/`..` components resolved lexically. There is no extended-path
/// encoding on POSIX; callers that used it for lock keys or comparisons get the same canonical-spelling
/// benefits from `std::path::absolute` (which does not resolve symlinks, matching the Windows semantics).
pub(crate) fn normalized_absolute(path: &Path) -> std::io::Result<PathBuf> {
    std::path::absolute(path)
}

/// POSIX file systems have no 8.3 aliases, so the spelling of a path is already its long name. Resolving
/// symlinks here would be wrong in exactly the way it is on Windows: callers use this to tell spelling aliases
/// apart from link traversal.
pub(crate) fn long_path_name(path: &Path) -> std::io::Result<PathBuf> {
    std::path::absolute(path)
}

pub(crate) fn free_disk_space(path: &Path) -> std::io::Result<u64> {
    crate::sys::free_disk_bytes(path).ok_or_else(std::io::Error::last_os_error)
}

/// Opens a file for reading without following a final-component symlink. `O_NOFOLLOW` makes the open itself
/// fail with `ELOOP` when the scanned entry was swapped for a link, which is the security property the Windows
/// reparse-point flag provides.
pub(crate) fn open_file_no_reparse(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::{FromRawFd, RawFd};
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains a NUL byte")
    })?;
    let fd: RawFd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}

/// The authoritative on-disk path of an open file descriptor (`fcntl F_GETPATH`). No second namespace lookup,
/// same as the Windows handle query. Note the path is meaningless if the file has since been unlinked; callers
/// compare it against a scanned tree, where that can't happen.
#[cfg(target_os = "macos")]
pub(crate) fn final_path_by_handle(file: &std::fs::File) -> std::io::Result<PathBuf> {
    use std::os::unix::io::AsRawFd;
    let mut buf = vec![0u8; libc::MAXPATHLEN as usize];
    let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) };
    if result != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    buf.truncate(len);
    use std::os::unix::ffi::OsStringExt;
    Ok(PathBuf::from(std::ffi::OsString::from_vec(buf)))
}

/// POSIX permissions don't travel with a replacement file the way an inherited DACL does on Windows: the new
/// file simply gets the creator's default mode, which is the correct behavior here. Kept as a named no-op so
/// the shared write path documents the difference at the exact step where Windows does its copying.
pub(crate) fn copy_existing_security(_tmp: &Path, _target: &Path) -> std::io::Result<()> {
    Ok(())
}

/// `rename(2)` is atomic and replaces an existing destination file on POSIX. There are no sharing violations
/// or transient access denials from readers, so the Windows retry loop has nothing to wait out.
pub(crate) fn rename_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_file_no_reparse_refuses_a_symlink() {
        let dir = std::env::temp_dir().join(format!("ferro-nofollow-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real.txt");
        std::fs::write(&real, b"real").unwrap();
        let link = dir.join("link.txt");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        // A plain file opens; a symlink fails with ELOOP instead of silently following.
        let file = open_file_no_reparse(&real).unwrap();
        use std::io::Read;
        let mut text = String::new();
        let mut file = file;
        file.read_to_string(&mut text).unwrap();
        assert_eq!(text, "real");
        let err = open_file_no_reparse(&link).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ELOOP), "{err:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn final_path_by_handle_reports_the_real_path() {
        let dir = std::env::temp_dir().join(format!("ferro-getpath-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("file.txt");
        std::fs::write(&file_path, b"x").unwrap();
        let file = std::fs::File::open(&file_path).unwrap();
        let resolved = final_path_by_handle(&file).unwrap();
        // /tmp is a symlink to /private/tmp on macOS; F_GETPATH reports the kernel spelling.
        assert!(resolved.ends_with(file_path.file_name().unwrap()), "{resolved:?}");
        assert!(resolved.is_absolute());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rename_replaces_an_existing_file() {
        let dir = std::env::temp_dir().join(format!("ferro-rename-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let from = dir.join("from");
        let to = dir.join("to");
        std::fs::write(&from, b"new").unwrap();
        std::fs::write(&to, b"old").unwrap();
        rename_replace(&from, &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"new");
        assert!(!from.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
