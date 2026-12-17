//! Reclaims disk space.
//!
//! - The content store: every file is hard-linked into the instances that use it, so a store file whose link
//!   count is 1 is no longer used anywhere.
//! - Game files (libraries, client jars, assets, Java runtimes): kept only if some instance's launch plan needs
//!   them. An instance that has never been launched has no plan; its files are simply downloaded again on launch.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::Serialize;

use crate::instance;
use crate::launch::LaunchPlan;
use crate::meta::{AssetIndex, read_json};
use crate::paths::Paths;

#[derive(Debug, Default, Clone, Copy, Serialize)]
pub struct CleanReport {
    pub files: u64,
    pub bytes: u64,
}

impl std::ops::AddAssign for CleanReport {
    fn add_assign(&mut self, other: Self) {
        self.files += other.files;
        self.bytes += other.bytes;
    }
}

fn remove(path: &Path, report: &mut CleanReport) {
    let size = std::fs::metadata(path).map_or(0, |m| m.len());
    // Files in use (e.g. by a running game) can't be deleted on Windows; they're left for next time.
    if std::fs::remove_file(path).is_ok() {
        report.files += 1;
        report.bytes += size;
    }
}

fn files_under(dir: &Path) -> impl Iterator<Item = PathBuf> {
    walkdir::WalkDir::new(dir).into_iter().filter_map(|e| e.ok()).filter(|e| e.file_type().is_file()).map(|e| e.into_path())
}

fn remove_empty_dirs(dir: &Path) {
    let dirs: Vec<PathBuf> = walkdir::WalkDir::new(dir)
        .contents_first(true)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_dir() && e.path() != dir)
        .map(|e| e.into_path())
        .collect();
    for d in dirs {
        let _ = std::fs::remove_dir(d); // only succeeds when empty
    }
}

pub fn clean_store(paths: &Paths) -> Result<CleanReport> {
    let store = paths.root.join("store");
    let mut report = CleanReport::default();
    for path in files_under(&store) {
        if crate::sys::link_count(&path).is_ok_and(|n| n <= 1) {
            remove(&path, &mut report);
        }
    }
    remove_empty_dirs(&store);
    Ok(report)
}

/// Comparable form of a path: plans mix `/` and `\` separators and the default file systems on both
/// platforms are case-insensitive. Keys are built and compared only inside gc; they still route through the
/// one platform fold helper so the separator/case rule lives in a single place.
fn key(path: &Path) -> String {
    crate::sys::fold_key(&path.to_string_lossy().replace('/', "\\"))
}

pub fn clean_game_files(paths: &Paths) -> Result<CleanReport> {
    let mut keep = HashSet::new();
    let mut runtimes = HashSet::new();
    for inst in instance::list(paths)? {
        let Ok(plan) = read_json::<LaunchPlan>(&inst.plan_path()) else { continue };
        for f in &plan.check {
            keep.insert(key(&f.path));
            if f.path.extension().is_some_and(|e| e == "json") && f.path.parent().is_some_and(|p| p.ends_with("indexes"))
                && let Ok(index) = read_json::<AssetIndex>(&f.path) {
                    let objects = paths.assets().join("objects");
                    keep.extend(index.objects.values().map(|o| key(&objects.join(&o.hash[..2]).join(&o.hash))));
                }
        }
        // The plan's java is `<runtimes>/<component>/…` at whatever depth the platform layout puts it
        // (`bin/javaw.exe` on Windows, `jre.bundle/Contents/Home/bin/java` on macOS) — keep the component
        // folder it lives in.
        if let Some(component) = plan.java.ancestors().find(|a| a.parent() == Some(paths.runtimes().as_path())) {
            runtimes.insert(key(component));
        }
    }

    let mut report = CleanReport::default();
    let assets = paths.assets();
    for dir in [paths.libraries(), paths.root.join("versions"), assets.join("objects"), assets.join("indexes"), assets.join("log_configs")] {
        for path in files_under(&dir) {
            if !keep.contains(&key(&path)) {
                remove(&path, &mut report);
            }
        }
        remove_empty_dirs(&dir);
    }
    if let Ok(entries) = std::fs::read_dir(paths.runtimes()) {
        for dir in entries.flatten().map(|e| e.path()).filter(|p| p.is_dir() && !runtimes.contains(&key(p))) {
            for path in files_under(&dir) {
                remove(&path, &mut report);
            }
            remove_empty_dirs(&dir);
            let _ = std::fs::remove_dir(&dir);
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_files_without_other_links_are_removed() {
        let root = std::env::temp_dir().join(format!("ferro-gc-{}", uuid::Uuid::new_v4().simple()));
        let paths = Paths { root: root.clone() };
        let store = root.join("store").join("ab");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::create_dir_all(root.join("instances")).unwrap();
        std::fs::write(store.join("used"), b"12345").unwrap();
        std::fs::write(store.join("unused"), b"123").unwrap();
        std::fs::hard_link(store.join("used"), root.join("instances").join("mod.jar")).unwrap();

        let report = clean_store(&paths).unwrap();
        assert_eq!((report.files, report.bytes), (1, 3));
        assert!(store.join("used").exists() && !store.join("unused").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn path_keys_ignore_separators_and_case() {
        assert_eq!(key(Path::new("C:\\Data\\libraries\\org/ow2/asm.jar")), key(Path::new("c:\\data\\Libraries\\org\\ow2\\asm.jar")));
    }
}
