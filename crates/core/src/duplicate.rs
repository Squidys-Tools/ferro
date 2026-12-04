//! Copying an instance. Content files that live in the shared store become new hard links to the same store
//! file; everything else in `minecraft/` is copied, so editing or deleting one instance never edits the other.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::content::{self, link_from_store, store_path};
use crate::instance::{self, Instance};
use crate::paths::Paths;

/// Creates a copy of `source` with a fresh id and creation time. Its `minecraft/` folder is copied; `saves/`
/// and world backups are included only when `include_worlds` is set. Play history, logs outside the game folder,
/// launch plans and caches start fresh.
pub fn duplicate(paths: &Paths, source: &Instance, include_worlds: bool) -> Result<Instance> {
    let mut config = source.config.clone();
    config.name = format!("{} (copy)", source.config.name);
    config.created = 0; // instance::create stamps the copy as newly created.
    let copy = instance::create(paths, config)?;
    match copy_game(paths, source, &copy, include_worlds) {
        Ok(()) => Ok(copy),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&copy.dir);
            Err(e)
        }
    }
}

fn copy_game(paths: &Paths, source: &Instance, copy: &Instance, include_worlds: bool) -> Result<()> {
    let src_game = source.game_dir();
    let dest_game = copy.game_dir();

    // Files recorded in content.json normally live in the store. Link from the store again when it's there;
    // hand-dropped files (which have no store copy) are copied below like any other file.
    let mut store_files: HashMap<PathBuf, PathBuf> = HashMap::new();
    for entry in content::list(source).entries {
        let src = entry.path(&src_game);
        let store = store_path(paths, &entry.sha1);
        if src.is_file() && store.is_file()
            && let Ok(rel) = src.strip_prefix(&src_game) {
                store_files.insert(rel.to_path_buf(), store);
            }
    }

    if src_game.is_dir() {
        for item in walkdir::WalkDir::new(&src_game).into_iter().filter_map(|e| e.ok()) {
            let rel = item.path().strip_prefix(&src_game).expect("walked inside game dir");
            if rel.as_os_str().is_empty() {
                continue;
            }
            if !include_worlds && matches!(rel.components().next().and_then(|c| c.as_os_str().to_str()), Some("saves" | "backups")) {
                continue;
            }
            let dest = dest_game.join(rel);
            if item.file_type().is_dir() {
                std::fs::create_dir_all(&dest)?;
                continue;
            }
            if !item.file_type().is_file() {
                continue;
            }
            if let Some(store) = store_files.get(rel) {
                link_from_store(store, &dest)?;
            } else {
                copy_file(item.path(), &dest)?;
            }
        }
    }

    let manifest = source.dir.join("content.json");
    if manifest.is_file() {
        std::fs::copy(&manifest, copy.dir.join("content.json")).with_context(|| format!("copying {}", manifest.display()))?;
    }
    Ok(())
}

fn copy_file(src: &Path, dest: &Path) -> Result<()> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(src, dest).with_context(|| format!("copying {} to {}", src.display(), dest.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instance::{InstanceConfig, Loader};

    #[test]
    fn duplicates_content_and_options_without_worlds() {
        let root = std::env::temp_dir().join(format!("ferro-dupe-{}", uuid::Uuid::new_v4().simple()));
        let paths = Paths { root: root.clone() };
        let config = InstanceConfig {
            name: "Survival".into(),
            minecraft: "26.3".into(),
            loader: Loader::Vanilla,
            java: Default::default(),
            window: None,
            modpack: None,
            group: Some("Playing".into()),
            created: 10,
        };
        let source = instance::create(&paths, config).unwrap();
        let game = source.game_dir();
        std::fs::create_dir_all(game.join("mods")).unwrap();
        std::fs::create_dir_all(game.join("saves/World")).unwrap();
        std::fs::create_dir_all(game.join("backups")).unwrap();
        std::fs::write(game.join("options.txt"), "fov:80").unwrap();
        std::fs::write(game.join("saves/World/level.dat"), "world").unwrap();
        std::fs::write(game.join("backups/world.zip"), "backup").unwrap();
        std::fs::write(source.dir.join("content.json"), r#"{"entries":[]}"#).unwrap();

        // A store-backed content file is hard-linked into the copy, not copied byte by byte.
        let sha1 = "0123456789abcdef0123456789abcdef01234567";
        let store = store_path(&paths, sha1);
        std::fs::create_dir_all(store.parent().unwrap()).unwrap();
        std::fs::write(&store, "mod").unwrap();
        link_from_store(&store, &game.join("mods/a.jar")).unwrap();
        std::fs::write(
            source.dir.join("content.json"),
            format!(r#"{{"entries":[{{"file_name":"a.jar","kind":"mod","title":"A","project_id":null,"version_id":null,"version_number":null,"sha1":"{sha1}","sha512":null,"size":3,"url":null,"enabled":true,"dependency":false,"requires":[],"identified":true,"icon_url":null}}]}}"#),
        )
        .unwrap();

        let copy = duplicate(&paths, &source, false).unwrap();
        assert_ne!(copy.id, source.id);
        assert_eq!(copy.config.name, "Survival (copy)");
        assert_eq!(copy.config.group.as_deref(), Some("Playing"));
        assert!(copy.config.created >= instance::unix_now() - 5);
        assert_eq!(std::fs::read_to_string(copy.game_dir().join("options.txt")).unwrap(), "fov:80");
        assert_eq!(std::fs::read_to_string(copy.dir.join("content.json")).unwrap(), std::fs::read_to_string(source.dir.join("content.json")).unwrap());
        assert!(!copy.game_dir().join("saves/World").exists());
        assert!(!copy.game_dir().join("backups/world.zip").exists());
        assert_eq!(std::fs::read(copy.game_dir().join("mods/a.jar")).unwrap(), b"mod");
        let with_worlds = duplicate(&paths, &source, true).unwrap();
        assert_eq!(std::fs::read_to_string(with_worlds.game_dir().join("saves/World/level.dat")).unwrap(), "world");
        std::fs::remove_dir_all(root).unwrap();
    }
}
