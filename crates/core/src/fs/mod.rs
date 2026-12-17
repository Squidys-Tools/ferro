//! Filesystem mechanics shared by every module: atomic writes, rename-with-replace, free-space checks and
//! path normalization. The public surface here is platform-shaped; `windows.rs` carries the verbatim-path, ACL
//! and sharing-violation machinery, `unix.rs` the POSIX equivalents.

use std::io::Write;
use std::path::{Path, PathBuf};

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

pub(crate) use imp::free_disk_space;
pub(crate) use imp::rename_replace;
pub(crate) use imp::normalized_absolute;
pub(crate) use imp::long_path_name;
pub(crate) use imp::open_file_no_reparse;
pub(crate) use imp::final_path_by_handle;

#[cfg(windows)]
use windows as imp;
#[cfg(unix)]
use unix as imp;

#[cfg(all(test, windows))]
pub(crate) use imp::short_path_name;

// Windows-only reparse metadata, re-exported for launcher_import's verified-source check. The unix port of that
// check uses plain file metadata instead, so these don't exist there.
#[cfg(windows)]
pub(crate) use imp::file_attribute_tag;

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let target = normalized_absolute(path)?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = temp_path(&target)?;
    let written = write_then_rename(&tmp, &target, bytes);
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

fn temp_path(path: &Path) -> std::io::Result<PathBuf> {
    let Some(file_name) = path.file_name() else {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "atomic write target has no file name"));
    };
    let mut name = file_name.to_os_string();
    name.push(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
    Ok(path.with_file_name(name))
}

fn write_then_rename(tmp: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    // Windows: copy an existing target's owner/DACL onto the temp file so permissions survive the swap.
    // POSIX permissions don't inherit through a replacement, so this is a no-op there.
    imp::copy_existing_security(tmp, path)?;
    rename_replace(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ferro-{name}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tmp_files(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| path.file_name().is_some_and(|name| name.to_string_lossy().ends_with(".tmp")))
            .collect()
    }

    #[test]
    fn write_atomic_round_trips_bytes() {
        let dir = test_dir("atomic-round-trip");
        let path = dir.join("state.json");
        write_atomic(&path, br#"{"ok":true}"#).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), br#"{"ok":true}"#);
        assert_eq!(tmp_files(&dir), Vec::<PathBuf>::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn write_atomic_overwrites_an_existing_file() {
        let dir = test_dir("atomic-overwrite");
        let path = dir.join("state.toml");
        write_atomic(&path, b"before").unwrap();
        write_atomic(&path, b"after").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"after");
        assert_eq!(tmp_files(&dir), Vec::<PathBuf>::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn write_atomic_normalizes_a_trailing_dot_component_like_std() {
        let dir = test_dir("atomic-trailing-dot");
        let mut dotted_name = dir.file_name().unwrap().to_os_string();
        dotted_name.push(".");
        let dotted_dir = dir.with_file_name(dotted_name);
        let path = dotted_dir.join("state.json");
        write_atomic(&path, b"dot normalized").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"dot normalized");
        assert_eq!(std::fs::read(dir.join("state.json")).unwrap(), b"dot normalized");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// POSIX file names are byte strings: `dir.` and `dir` are different entries, and neither the kernel nor
    /// std normalizes the dot away. write_atomic must write exactly where asked.
    #[cfg(unix)]
    #[test]
    fn write_atomic_treats_a_trailing_dot_as_a_distinct_component() {
        let dir = test_dir("atomic-trailing-dot");
        let mut dotted_name = dir.file_name().unwrap().to_os_string();
        dotted_name.push(".");
        let dotted_dir = dir.with_file_name(dotted_name);
        std::fs::create_dir_all(&dotted_dir).unwrap();
        let path = dotted_dir.join("state.json");
        write_atomic(&path, b"dot kept").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"dot kept");
        assert!(!dir.join("state.json").exists(), "POSIX does not normalize trailing-dot names");
        std::fs::remove_dir_all(&dotted_dir).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn write_atomic_supports_paths_longer_than_max_path() {
        let dir = test_dir("atomic-long-path");
        let mut long_dir = dir.clone();
        while long_dir.as_os_str().len() < 245 {
            long_dir.push("segment-01234567890123456789");
        }
        let path = long_dir.join("state.json");
        assert!(path.as_os_str().len() > 260);
        write_atomic(&path, b"long path").unwrap();
        write_atomic(&path, b"long path update").unwrap();
        let extended = normalized_absolute(&path).unwrap();
        assert_eq!(std::fs::read(&extended).unwrap(), b"long path update");
        assert_eq!(tmp_files(&normalized_absolute(&long_dir).unwrap()), Vec::<PathBuf>::new());
        std::fs::remove_dir_all(normalized_absolute(&dir).unwrap()).unwrap();
    }

    /// There is no MAX_PATH on POSIX; this exercises a deep tree that would exceed it.
    #[cfg(unix)]
    #[test]
    fn write_atomic_supports_deep_paths() {
        let dir = test_dir("atomic-deep-path");
        let mut long_dir = dir.clone();
        while long_dir.as_os_str().len() < 245 {
            long_dir.push("segment-01234567890123456789");
        }
        let path = long_dir.join("state.json");
        write_atomic(&path, b"deep path").unwrap();
        write_atomic(&path, b"deep path update").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"deep path update");
        assert_eq!(tmp_files(&long_dir), Vec::<PathBuf>::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_writes_leave_valid_content_and_no_temp_files() {
        let dir = test_dir("atomic-concurrent");
        let path = dir.join("state.json");
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for writer in 0..8 {
                let path = &path;
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    for round in 0..20 {
                        let bytes = format!(r#"{{"writer":{writer},"round":{round}}}"#);
                        write_atomic(path, bytes.as_bytes()).unwrap();
                    }
                });
            }
        });
        let final_bytes = std::fs::read(&path).unwrap();
        let expected: Vec<Vec<u8>> = (0..8)
            .flat_map(|writer| (0..20).map(move |round| format!(r#"{{"writer":{writer},"round":{round}}}"#).into_bytes()))
            .collect();
        assert!(expected.contains(&final_bytes), "final content is one complete write: {}", String::from_utf8_lossy(&final_bytes));
        assert_eq!(tmp_files(&dir), Vec::<PathBuf>::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_rename_removes_the_temp_file() {
        let dir = test_dir("atomic-failure");
        let target = dir.join("target");
        std::fs::create_dir_all(&target).unwrap();
        assert!(write_atomic(&target, b"state").is_err());
        assert_eq!(tmp_files(&dir), Vec::<PathBuf>::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn free_disk_space_reports_the_temp_volume() {
        let dir = test_dir("free-space");
        let free = free_disk_space(&dir).unwrap();
        assert!(free > 0);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
