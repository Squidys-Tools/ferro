//! CurseForge modpacks: a zip with `manifest.json` naming CurseForge project and file ids, plus an overrides folder
//! (usually `overrides/`) copied over the game directory. Files are resolved through the API into the same `Pack`
//! shape as `.mrpack`s, so install, import and updates share one implementation (see `mrpack`).

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;

use crate::blocked::BlockedFile;
use crate::content::Fetch;
use crate::curseforge::{CfMod, CurseForge, class, prefixed};
use crate::instance::{Loader, version_component};
use crate::mrpack::{Pack, PackFile, safe_relative};

pub const MANIFEST: &str = "manifest.json";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub minecraft: Minecraft,
    #[serde(default)]
    pub manifest_type: String,
    #[serde(default)]
    pub manifest_version: u32,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub files: Vec<ManifestFile>,
    #[serde(default)]
    pub overrides: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Minecraft {
    pub version: String,
    #[serde(default)]
    pub mod_loaders: Vec<ModLoader>,
}

#[derive(Debug, Deserialize)]
pub struct ModLoader {
    pub id: String,
    #[serde(default)]
    pub primary: bool,
}

#[derive(Debug, Deserialize)]
pub struct ManifestFile {
    #[serde(rename = "projectID")]
    pub project_id: u32,
    #[serde(rename = "fileID")]
    pub file_id: u32,
    #[serde(default = "yes")]
    pub required: bool,
}

fn yes() -> bool {
    true
}

/// True when `archive` is a CurseForge modpack (has `manifest.json` and no `modrinth.index.json`).
pub fn is_curseforge_pack(archive: &Path) -> bool {
    let Ok(file) = std::fs::File::open(archive) else { return false };
    let Ok(zip) = zip::ZipArchive::new(file) else { return false };
    zip.index_for_name(MANIFEST).is_some() && zip.index_for_name("modrinth.index.json").is_none()
}

pub fn read_manifest(archive: &Path) -> Result<Manifest> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(archive).with_context(|| format!("opening {}", archive.display()))?)?;
    let mut text = String::new();
    zip.by_name(MANIFEST).context("not a CurseForge modpack (no manifest.json)")?.take(4 * 1024 * 1024).read_to_string(&mut text)?;
    let manifest: Manifest = serde_json::from_str(text.trim_start_matches('\u{feff}')).context("parsing manifest.json")?;
    if manifest.manifest_type != "minecraftModpack" || manifest.manifest_version != 1 {
        bail!("unsupported CurseForge modpack format {} version {}", manifest.manifest_type, manifest.manifest_version);
    }
    version_component("Minecraft", &manifest.minecraft.version)?;
    Ok(manifest)
}

/// The loader a manifest asks for (`forge-47.2.0`, `neoforge-20.4.80`, `fabric-0.16.9`, `quilt-0.27.1`).
pub fn loader_of(manifest: &Manifest) -> Result<Loader> {
    let Some(loader) = manifest.minecraft.mod_loaders.iter().find(|l| l.primary).or(manifest.minecraft.mod_loaders.first()) else {
        return Ok(Loader::Vanilla);
    };
    let (kind, version) = loader.id.split_once('-').ok_or_else(|| anyhow!("unknown mod loader `{}`", loader.id))?;
    let version = version.to_string();
    match kind.to_ascii_lowercase().as_str() {
        "forge" => {
            version_component("forge", &version)?;
            Ok(Loader::Forge { version })
        }
        "neoforge" => {
            version_component("neoforge", &version)?;
            Ok(Loader::NeoForge { version })
        }
        "fabric" => {
            version_component("fabric", &version)?;
            Ok(Loader::Fabric { version })
        }
        "quilt" => {
            version_component("quilt", &version)?;
            Ok(Loader::Quilt { version })
        }
        _ => bail!("unsupported mod loader `{}`", loader.id),
    }
}

/// The overrides folder inside the zip, validated like any other pack path.
pub fn overrides_dir(manifest: &Manifest) -> Result<String> {
    let dir = manifest.overrides.as_deref().filter(|d| !d.trim().is_empty()).unwrap_or("overrides");
    let rel = safe_relative(dir).ok_or_else(|| anyhow!("modpack overrides folder has an unsafe path: {dir}"))?;
    Ok(rel.to_string_lossy().replace('\\', "/"))
}

/// Game folder for a project's files, by CurseForge class.
fn folder(class_id: Option<u32>) -> &'static str {
    match class_id {
        Some(class::RESOURCE_PACK) => "resourcepacks",
        Some(class::SHADER) => "shaderpacks",
        _ => "mods",
    }
}

/// A file name the pack may write: one plain path component.
fn plain_name(name: &str) -> Option<&str> {
    let rel = safe_relative(name)?;
    (rel.components().count() == 1 && !name.contains(['/', '\\'])).then_some(name)
}

/// Resolves every required file of the manifest through the API. Files CurseForge won't let us download become
/// blocked fetches pointing at their download pages.
pub(crate) async fn resolve(cf: &CurseForge, manifest: &Manifest, archive: &Path) -> Result<Pack> {
    let wanted: Vec<&ManifestFile> = manifest.files.iter().filter(|f| f.required).collect();
    let file_ids: Vec<u32> = wanted.iter().map(|f| f.file_id).collect();
    let mut project_ids: Vec<u32> = wanted.iter().map(|f| f.project_id).collect();
    project_ids.sort_unstable();
    project_ids.dedup();
    let files: HashMap<u32, crate::curseforge::CfFile> = cf.files(&file_ids).await?.into_iter().map(|f| (f.id, f)).collect();
    let mods: HashMap<u32, CfMod> = cf.mods(&project_ids).await?.into_iter().map(|m| (m.id, m)).collect();
    let mut out = Vec::with_capacity(wanted.len());
    for w in wanted {
        let file = files.get(&w.file_id).ok_or_else(|| anyhow!("CurseForge no longer has file {} of project {}", w.file_id, w.project_id))?;
        if file.mod_id != w.project_id {
            bail!("CurseForge file {} doesn't belong to project {}", w.file_id, w.project_id);
        }
        let name = plain_name(&file.file_name).ok_or_else(|| anyhow!("modpack file has an unsafe name: {}", file.file_name))?;
        let project = mods.get(&w.project_id);
        let mut version = file.to_version();
        let title = project.map_or_else(|| file.display_name.clone(), |m| m.name.clone());
        let path = format!("{}/{name}", folder(project.and_then(|m| m.class_id)));
        let sha1 = file.sha1();
        let blocked = file.url().is_none().then(|| BlockedFile {
            project_id: prefixed(w.project_id),
            file_id: prefixed(w.file_id),
            title: title.clone(),
            file_name: file.file_name.clone(),
            size: file.file_length,
            sha1: sha1.clone(),
            md5: file.md5(),
            fingerprint: u32::try_from(file.file_fingerprint).ok(),
            page_url: project.map_or_else(|| format!("https://www.curseforge.com/projects/{}", w.project_id), |m| m.file_page(w.file_id)),
            found: false,
        });
        let fetch = Fetch {
            url: file.url().unwrap_or_default().to_string(),
            sha1: sha1.clone().unwrap_or_default(),
            sha512: None,
            md5: file.md5(),
            fingerprint: u32::try_from(file.file_fingerprint).ok(),
            size: file.file_length,
            blocked,
        };
        version.name = title;
        out.push(PackFile { path, key: sha1.unwrap_or_else(|| prefixed(w.file_id)), project: Some(prefixed(w.project_id)), identity: Some(version), fetch });
    }
    Ok(Pack {
        name: manifest.name.clone(),
        version: manifest.version.clone(),
        minecraft: manifest.minecraft.version.clone(),
        loader: loader_of(manifest)?,
        files: out,
        archive: archive.to_path_buf(),
        overrides: vec![overrides_dir(manifest)?],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curseforge::tests::{file_json, mock, run};
    use serde_json::json;
    use std::io::Write;

    pub(crate) fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, bytes) in entries {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    fn manifest(files: serde_json::Value, overrides: &str, loader: &str) -> Vec<u8> {
        json!({
            "minecraft": {"version": "1.20.1", "modLoaders": [{"id": loader, "primary": true}]},
            "manifestType": "minecraftModpack", "manifestVersion": 1, "name": "Pack", "version": "1.0", "author": "a",
            "files": files, "overrides": overrides
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn manifest_paths_and_loaders_are_validated() {
        let dir = std::env::temp_dir().join(format!("ferro-cfpack-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip = dir.join("pack.zip");
        write_zip(&zip, &[("manifest.json", &manifest(json!([]), "overrides", "forge-47.2.0")), ("overrides/config/a.txt", b"a")]);
        assert!(is_curseforge_pack(&zip));
        let m = read_manifest(&zip).unwrap();
        assert!(matches!(loader_of(&m).unwrap(), Loader::Forge { ref version } if version == "47.2.0"));
        assert_eq!(overrides_dir(&m).unwrap(), "overrides");

        write_zip(&zip, &[("manifest.json", &manifest(json!([]), "../escape", "neoforge-20.4.80"))]);
        let m = read_manifest(&zip).unwrap();
        assert!(overrides_dir(&m).is_err(), "overrides can't leave the instance");
        assert!(matches!(loader_of(&m).unwrap(), Loader::NeoForge { .. }));

        write_zip(&zip, &[("manifest.json", &manifest(json!([]), "overrides", "rift-1.0"))]);
        assert!(loader_of(&read_manifest(&zip).unwrap()).is_err());
        assert_eq!(plain_name("a.jar"), Some("a.jar"));
        for bad in ["../a.jar", "mods/a.jar", "C:a.jar", "..", "a\\b.jar"] {
            assert!(plain_name(bad).is_none(), "{bad}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn resolves_files_into_folders_by_class_and_marks_blocked_ones() {
        let (base, _) = mock(|_, target, body| {
            let path = target.split('?').next().unwrap();
            match path {
                "/v1/mods/files" => {
                    assert!(body.contains("100") && body.contains("200") && body.contains("300"), "{body}");
                    (200, json!({"data": [
                        file_json(100, 10, "jei.jar", Some("https://edge.forgecdn.net/files/1/0/jei.jar"), "1111111111111111111111111111111111111111", &[], &["1.20.1", "Forge"]),
                        file_json(200, 20, "faithful.zip", Some("https://edge.forgecdn.net/files/2/0/faithful.zip"), "2222222222222222222222222222222222222222", &[], &["1.20.1"]),
                        file_json(300, 30, "blocked.jar", None, "", &[], &["1.20.1", "Forge"]),
                    ]}).to_string())
                }
                "/v1/mods" => (200, json!({"data": [
                    {"id": 10, "name": "JEI", "slug": "jei", "classId": 6},
                    {"id": 20, "name": "Faithful", "slug": "faithful", "classId": 12},
                    {"id": 30, "name": "Blocked", "slug": "blocked", "classId": 6, "links": {"websiteUrl": "https://www.curseforge.com/minecraft/mc-mods/blocked"}},
                ]}).to_string()),
                _ => (404, "{}".into()),
            }
        });
        let cf = CurseForge::with_base("k", &base);
        let files = json!([
            {"projectID": 10, "fileID": 100, "required": true},
            {"projectID": 20, "fileID": 200, "required": true},
            {"projectID": 30, "fileID": 300, "required": true},
            {"projectID": 40, "fileID": 400, "required": false},
        ]);
        let dir = std::env::temp_dir().join(format!("ferro-cfpack-r-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip = dir.join("pack.zip");
        write_zip(&zip, &[("manifest.json", &manifest(files, "overrides", "forge-47.2.0"))]);
        let m = read_manifest(&zip).unwrap();
        let pack = run(resolve(&cf, &m, &zip)).unwrap();
        let paths: Vec<&str> = pack.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["mods/jei.jar", "resourcepacks/faithful.zip", "mods/blocked.jar"], "optional files are skipped");
        assert_eq!(pack.files[0].project.as_deref(), Some("cf:10"));
        assert_eq!(pack.files[0].key, "1111111111111111111111111111111111111111");
        let blocked = &pack.files[2];
        assert!(blocked.fetch.url.is_empty());
        assert_eq!(blocked.key, "cf:300", "no published hash: the file id identifies it");
        let b = blocked.fetch.blocked.as_ref().unwrap();
        assert_eq!(b.page_url, "https://www.curseforge.com/minecraft/mc-mods/blocked/files/300");
        assert_eq!(b.fingerprint, Some(1234));
        let _ = std::fs::remove_dir_all(dir);
    }
}
