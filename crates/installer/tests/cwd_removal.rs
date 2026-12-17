// Removal behavior is exercised through the Win32 install pipeline; there is nothing unix-specific
// to test here until the macOS installer stream lands.
#![cfg(windows)]

use std::path::{Path, PathBuf};

use ferro_installer::archive::PayloadEntry;
use ferro_installer::install::{install_files, remove_installed_files};
use ferro_installer::manifest::MANIFEST_NAME;

fn temp_test_dir(name: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_UNIQUE_SUFFIX: AtomicU64 = AtomicU64::new(0);

    let unique = format!(
        "ferro-installer-{name}-{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        NEXT_UNIQUE_SUFFIX.fetch_add(1, Ordering::Relaxed)
    );
    std::env::temp_dir().join(unique)
}

fn entry(path: &str, data: &str) -> PayloadEntry {
    PayloadEntry {
        path: path.to_string(),
        data: data.as_bytes().to_vec(),
    }
}

struct CwdGuard(PathBuf);

impl Drop for CwdGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.0);
    }
}

fn remove_tree_if_present(path: &Path) {
    if path.exists() {
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn removal_with_the_install_folder_as_cwd_still_removes_every_file() {
    let target = temp_test_dir("cwd-remove");
    let source_dir = temp_test_dir("cwd-remove-source");
    let source = source_dir.join("setup.exe");
    std::fs::create_dir_all(&source_dir).unwrap();
    std::fs::write(&source, b"tiny uninstaller").unwrap();
    let mut progress = |_: &str, _: usize, _: usize| {};
    let payload = vec![
        entry("ferro-ui.exe", "ui"),
        entry("licenses/a.txt", "a"),
        entry("licenses/nested/b.txt", "b"),
    ];
    let installed = install_files(&payload, &target, &source, "0.1.0", &mut progress).unwrap();

    let original_cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(&target).unwrap();
    let guard = CwdGuard(original_cwd);
    let result = remove_installed_files(&target, &installed.files, &mut progress);
    drop(guard);

    result.unwrap();
    for file in &installed.files {
        assert!(
            !target.join(file).exists(),
            "{file} should have been removed"
        );
    }
    assert!(!target.join(MANIFEST_NAME).exists());
    assert!(!target.join("licenses").exists());

    remove_tree_if_present(&target);
    remove_tree_if_present(&source_dir);
}
