//! Local `.jar` and `.zip` files dropped into an instance. The kind is detected from the archive contents and
//! the file is copied into the matching game folder, then recorded in `content.json` like any other local file.

use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::content::{self, ContentKind, ContentManifest};
use crate::download;
use crate::instance::Instance;

#[derive(Debug, Clone)]
pub struct LocalInstall {
    pub file_name: String,
    pub kind: ContentKind,
    pub title: String,
}

/// What the archive is, from its contents: loader metadata makes it a mod, a top-level `shaders/` folder a
/// shader pack, and `pack.mcmeta` a resource pack. Mod markers win because shader and resource pack metadata can
/// both appear inside a mod jar; `shaders/` beats `pack.mcmeta` because shader packs often carry one too.
pub(crate) fn detect_kind_reader<R: std::io::Read + std::io::Seek>(reader: R, path: &Path) -> Result<ContentKind> {
    let mut zip = zip::ZipArchive::new(reader)?;
    let mut is_mod = false;
    let mut is_resourcepack = false;
    let mut is_shader = false;
    for i in 0..zip.len() {
        let entry = zip.by_index(i)?;
        let name = entry.name()?.replace('\\', "/").to_ascii_lowercase();
        if matches!(name.as_str(), "fabric.mod.json" | "quilt.mod.json" | "mcmod.info" | "meta-inf/mods.toml" | "meta-inf/neoforge.mods.toml") {
            is_mod = true;
        } else if name == "pack.mcmeta" {
            is_resourcepack = true;
        } else if name.starts_with("shaders/") {
            is_shader = true;
        }
    }
    if is_mod {
        Ok(ContentKind::Mod)
    } else if is_shader {
        Ok(ContentKind::Shader)
    } else if is_resourcepack {
        Ok(ContentKind::Resourcepack)
    } else {
        bail!("{} is not a mod, resource pack or shader pack (no loader metadata, pack.mcmeta or shaders folder)", path.display())
    }
}

pub fn detect_kind(path: &Path) -> Result<ContentKind> {
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    detect_kind_reader(file, path)
}

/// Copies `source` into the instance and records it as an explicitly installed local file. Installing the same
/// file name again replaces it and re-enables it.
pub fn install(instance: &Instance, source: &Path) -> Result<(ContentManifest, LocalInstall)> {
    if !source.is_file() {
        bail!("{} is not a file", source.display());
    }
    let ext = source.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if ext != "jar" && ext != "zip" {
        bail!("only .jar and .zip files can be installed this way");
    }
    let kind = detect_kind(source)?;
    let file_name = source.file_name().and_then(|n| n.to_str()).filter(|n| !n.is_empty()).context("the dropped file has no usable file name")?.to_string();
    let game = instance.game_dir();
    let dest = game.join(kind.dir()).join(&file_name);
    let disabled = game.join(kind.dir()).join(format!("{file_name}.disabled"));
    if dest.exists() && disabled.exists() {
        return Err(content::conflict_error(kind, &file_name));
    }
    std::fs::create_dir_all(dest.parent().expect("joined path has a parent"))?;

    let same = std::fs::canonicalize(source).ok().is_some_and(|s| std::fs::canonicalize(&dest).ok() == Some(s));
    if !same {
        let tmp = dest.with_file_name(format!("{file_name}.part"));
        std::fs::copy(source, &tmp).with_context(|| format!("copying {} into the instance", source.display()))?;
        let _ = std::fs::remove_file(&dest);
        std::fs::rename(&tmp, &dest)?;
    }
    // Explicitly installing a file brings it back enabled.
    let _ = std::fs::remove_file(disabled);

    let sha1 = download::sha1_file(&dest)?;
    let size = std::fs::metadata(&dest)?.len();
    let title = Path::new(&file_name).file_stem().map_or(file_name.clone(), |s| s.to_string_lossy().into_owned());
    let mut manifest = content::sync_local(instance)?;
    let i = match manifest
        .entries
        .iter()
        .position(|e| e.kind == kind && e.file_name == file_name && e.enabled)
        .or_else(|| manifest.entries.iter().position(|e| e.kind == kind && e.file_name == file_name))
    {
        Some(i) => i,
        None => {
            manifest.entries.push(content::ContentEntry { file_name: file_name.clone(), kind, title: title.clone(), ..content::blank(kind) });
            manifest.entries.len() - 1
        }
    };
    let entry = &mut manifest.entries[i];
    if entry.sha1 != sha1 {
        // A different file under this name is a new local install until Modrinth hash lookup identifies it.
        entry.project_id = None;
        entry.version_id = None;
        entry.version_number = None;
        entry.url = None;
        entry.sha512 = None;
        entry.icon_url = None;
        entry.identified = false;
        entry.title = title.clone();
        entry.requires.clear();
    }
    entry.sha1 = sha1;
    entry.size = size;
    entry.enabled = true;
    entry.dependency = false;
    manifest.entries.sort_by_key(|e| (e.kind as u8, e.title.to_lowercase()));
    content::save(instance, &manifest)?;
    Ok((manifest, LocalInstall { file_name, kind, title }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instance::{InstanceConfig, Loader};

    fn write_zip(path: &Path, names: &[&str]) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        for name in names {
            zip.start_file(*name, options).unwrap();
            use std::io::Write;
            zip.write_all(b"x").unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn detects_content_kinds_from_archive_entries() {
        let dir = std::env::temp_dir().join(format!("ferro-local-detect-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let cases: [(&str, &[&str], Option<ContentKind>); 7] = [
            ("mod.jar", &["fabric.mod.json"], Some(ContentKind::Mod)),
            ("forge.jar", &["META-INF/mods.toml"], Some(ContentKind::Mod)),
            ("legacy-forge.jar", &["mcmod.info"], Some(ContentKind::Mod)),
            ("pack.zip", &["pack.mcmeta"], Some(ContentKind::Resourcepack)),
            ("shader.zip", &["shaders/program.fsh"], Some(ContentKind::Shader)),
            ("shader-meta.zip", &["pack.mcmeta", "shaders/program.fsh"], Some(ContentKind::Shader)),
            ("unknown.zip", &["readme.txt"], None),
        ];
        for (file, names, want) in cases {
            let path = dir.join(file);
            write_zip(&path, names);
            assert_eq!(detect_kind(&path).ok(), want, "{file}");
        }
        // The mod marker wins even when the jar also carries pack metadata.
        let both = dir.join("both.jar");
        write_zip(&both, &["pack.mcmeta", "quilt.mod.json", "shaders/x"]);
        assert_eq!(detect_kind(&both).unwrap(), ContentKind::Mod);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn installs_and_replaces_a_local_file() {
        let dir = std::env::temp_dir().join(format!("ferro-local-inst-{}", uuid::Uuid::new_v4().simple()));
        let source_dir = dir.join("source");
        std::fs::create_dir_all(&source_dir).unwrap();
        let config = InstanceConfig {
            name: "t".into(),
            minecraft: "26.3".into(),
            loader: Loader::Fabric { version: "0.20.1".into() },
            java: Default::default(),
            window: None,
            modpack: None,
            group: None,
            created: 0,
        };
        let inst = Instance { id: "t".into(), dir: dir.join("instance"), config };
        let source = source_dir.join("dropped.jar");
        write_zip(&source, &["fabric.mod.json"]);

        let (_, installed) = install(&inst, &source).unwrap();
        assert_eq!(installed.kind, ContentKind::Mod);
        let dest = inst.game_dir().join("mods/dropped.jar");
        assert!(dest.is_file());
        let manifest = content::list(&inst);
        let entry = manifest.entries.iter().find(|e| e.file_name == "dropped.jar").unwrap();
        assert_eq!(entry.project_id, None);
        assert!(!entry.dependency);
        assert_eq!(entry.sha1, download::sha1_file(&dest).unwrap());

        content::set_enabled(&inst, ContentKind::Mod, "dropped.jar", false).unwrap();
        assert!(inst.game_dir().join("mods/dropped.jar.disabled").exists());
        write_zip(&source_dir.join("dropped.jar"), &["fabric.mod.json", "changed.txt"]);
        let (_, _) = install(&inst, &source).unwrap();
        let entry = content::list(&inst).entries.into_iter().find(|e| e.file_name == "dropped.jar").unwrap();
        assert!(entry.enabled);
        assert_eq!(entry.sha1, download::sha1_file(&dest).unwrap());
        assert!(!inst.game_dir().join("mods/dropped.jar.disabled").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn install_refuses_a_both_present_conflict_without_touching_either_copy() {
        let dir = std::env::temp_dir().join(format!("ferro-local-conflict-{}", uuid::Uuid::new_v4().simple()));
        let source_dir = dir.join("source");
        std::fs::create_dir_all(&source_dir).unwrap();
        let config = InstanceConfig {
            name: "t".into(),
            minecraft: "26.3".into(),
            loader: Loader::Fabric { version: "0.20.1".into() },
            java: Default::default(),
            window: None,
            modpack: None,
            group: None,
            created: 0,
        };
        let inst = Instance { id: "t".into(), dir: dir.join("instance"), config };
        let mods = inst.game_dir().join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::write(mods.join("dropped.jar"), b"enabled").unwrap();
        std::fs::write(mods.join("dropped.jar.disabled"), b"disabled").unwrap();
        let source = source_dir.join("dropped.jar");
        write_zip(&source, &["fabric.mod.json"]);

        let err = install(&inst, &source).unwrap_err();
        assert_eq!(err.to_string(), "Both dropped.jar and dropped.jar.disabled exist in mods; delete one of them in the folder first.");
        assert_eq!(std::fs::read(mods.join("dropped.jar")).unwrap(), b"enabled");
        assert_eq!(std::fs::read(mods.join("dropped.jar.disabled")).unwrap(), b"disabled");
        assert!(!mods.join("dropped.jar.part").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
