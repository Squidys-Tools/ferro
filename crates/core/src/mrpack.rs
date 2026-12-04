//! Modrinth modpacks (`.mrpack`): a zip with `modrinth.index.json` listing files to download, plus `overrides/`
//! (and `client-overrides/`) copied over the game directory.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};

use crate::content::{self, ContentKind, link_from_store, store_path};
use crate::download::{self, Download, ProgressFn, Verify};
use crate::instance::{self, Instance, InstanceConfig, Loader, ModpackInfo, version_component};
use crate::modrinth::{Modrinth, pick_version};
use crate::paths::Paths;

const INDEX: &str = "modrinth.index.json";
/// The format only allows downloads from these hosts.
const ALLOWED_HOSTS: [&str; 4] = ["cdn.modrinth.com", "github.com", "raw.githubusercontent.com", "gitlab.com"];
/// Folders exported as overrides besides content that didn't come from Modrinth.
const EXPORT_DIRS: [&str; 4] = ["config", "defaultconfigs", "kubejs", "scripts"];

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Index {
    pub format_version: u32,
    pub game: String,
    pub version_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub files: Vec<IndexFile>,
    pub dependencies: HashMap<String, String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexFile {
    pub path: String,
    pub hashes: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<Env>,
    pub downloads: Vec<String>,
    pub file_size: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Env {
    pub client: String,
    pub server: String,
}

/// A path inside the game directory. Rejects absolute paths, drive letters and `..`, so a pack can't write
/// anywhere outside its instance.
pub fn safe_relative(path: &str) -> Option<PathBuf> {
    if path.contains(':') {
        return None;
    }
    let mut out = PathBuf::new();
    for c in Path::new(path).components() {
        match c {
            Component::Normal(s) => out.push(s),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

pub fn allowed_url(url: &str) -> bool {
    url.strip_prefix("https://").and_then(|rest| rest.split('/').next()).is_some_and(|host| ALLOWED_HOSTS.contains(&host))
}

fn read_index(mrpack: &Path) -> Result<Index> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(mrpack).with_context(|| format!("opening {}", mrpack.display()))?)?;
    let mut text = String::new();
    zip.by_name(INDEX).context("not a Modrinth modpack (no modrinth.index.json)")?.read_to_string(&mut text)?;
    let index: Index = serde_json::from_str(&text).context("parsing modrinth.index.json")?;
    if index.format_version != 1 || index.game != "minecraft" {
        bail!("unsupported modpack format {} for {}", index.format_version, index.game);
    }
    Ok(index)
}

fn loader_of(deps: &HashMap<String, String>) -> Result<Loader> {
    if let Some(v) = deps.get("neoforge") {
        version_component("neoforge", v)?;
        return Ok(Loader::NeoForge { version: v.clone() });
    }
    if let Some(v) = deps.get("forge") {
        version_component("forge", v)?;
        return Ok(Loader::Forge { version: v.clone() });
    }
    if let Some(v) = deps.get("fabric-loader") {
        version_component("fabric", v)?;
        return Ok(Loader::Fabric { version: v.clone() });
    }
    if let Some(v) = deps.get("quilt-loader") {
        version_component("quilt", v)?;
        return Ok(Loader::Quilt { version: v.clone() });
    }
    Ok(Loader::Vanilla)
}

fn extract_overrides(mrpack: &Path, game_dir: &Path) -> Result<()> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(mrpack)?)?;
    // client-overrides are applied after overrides so they win.
    for prefix in ["overrides/", "client-overrides/"] {
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i)?;
            let name = entry.name()?.into_owned();
            let Some(rel) = name.strip_prefix(prefix).map(str::to_string) else { continue };
            if entry.is_dir() || rel.is_empty() {
                continue;
            }
            let rel = safe_relative(&rel).ok_or_else(|| anyhow!("modpack override has an unsafe path: {rel}"))?;
            let out = game_dir.join(rel);
            std::fs::create_dir_all(out.parent().expect("joined path has a parent"))?;
            std::io::copy(&mut entry, &mut std::fs::File::create(&out)?)?;
        }
    }
    Ok(())
}

/// Creates a new instance from a `.mrpack` file. On failure the half-made instance is removed again.
pub async fn import(http: &reqwest::Client, paths: &Paths, mrpack: &Path, name: Option<&str>, offline: bool, progress: &ProgressFn) -> Result<Instance> {
    let path = mrpack.to_path_buf();
    let index = tokio::task::spawn_blocking(move || read_index(&path)).await??;
    let minecraft = index.dependencies.get("minecraft").context("modpack doesn't say which Minecraft version it needs")?.clone();
    version_component("Minecraft", &minecraft)?;
    let config = InstanceConfig {
        name: name.unwrap_or(&index.name).to_string(),
        minecraft,
        loader: loader_of(&index.dependencies)?,
        java: Default::default(),
        window: None,
        modpack: Some(ModpackInfo { name: index.name.clone(), version: index.version_id.clone(), project_id: None, version_id: None, icon_url: None }),
        group: None,
        created: 0,
    };
    let instance = instance::create(paths, config)?;
    match populate(http, paths, &instance, &index, mrpack, offline, progress).await {
        Ok(()) => Ok(instance),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&instance.dir);
            Err(e)
        }
    }
}

async fn populate(http: &reqwest::Client, paths: &Paths, instance: &Instance, index: &Index, mrpack: &Path, offline: bool, progress: &ProgressFn) -> Result<()> {
    let mut placements = Vec::new();
    let mut downloads = Vec::new();
    for f in index.files.iter().filter(|f| f.env.as_ref().is_none_or(|e| e.client != "unsupported")) {
        let rel = safe_relative(&f.path).ok_or_else(|| anyhow!("modpack file has an unsafe path: {}", f.path))?;
        let url = f.downloads.iter().find(|u| allowed_url(u)).ok_or_else(|| anyhow!("{} has no download from an allowed host", f.path))?;
        let sha1 = f.hashes.get("sha1").ok_or_else(|| anyhow!("{} has no sha1", f.path))?;
        downloads.push(Download { url: url.clone(), path: store_path(paths, sha1), sha1: Some(sha1.clone()), size: Some(f.file_size) });
        placements.push((store_path(paths, sha1), instance.game_dir().join(rel)));
    }
    if offline && !downloads.is_empty() {
        bail!("demo data is offline, so modpacks with downloaded files can't be imported");
    }
    download::ensure_all(http, "modpack files", downloads, Verify::Size, 16, progress).await?;
    let game = instance.game_dir();
    let pack = mrpack.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<()> {
        for (src, dest) in placements {
            link_from_store(&src, &dest)?;
        }
        extract_overrides(&pack, &game)
    })
    .await??;
    // Identifies every file on Modrinth by hash, so updates and export work for pack content too. Demo roots
    // stay offline and only record the local files.
    if offline {
        let instance = instance.clone();
        tokio::task::spawn_blocking(move || {
            let manifest = content::sync_local(&instance)?;
            content::save(&instance, &manifest)
        })
        .await??;
    } else {
        content::sync(http, instance).await?;
    }
    Ok(())
}

/// Downloads a modpack from Modrinth (latest release unless a version is given) and creates an instance from it.
pub async fn install_from_modrinth(
    http: &reqwest::Client,
    paths: &Paths,
    project: &str,
    version: Option<&str>,
    progress: &ProgressFn,
) -> Result<Instance> {
    let mr = Modrinth { http };
    let project = mr.project(project).await?;
    if project.project_type != "modpack" {
        bail!("{} is a {}, not a modpack", project.title, project.project_type);
    }
    let version = match version {
        Some(v) => mr.version(v).await?,
        None => pick_version(&mr.project_versions(&project.id, &[], &[]).await?).cloned().context("modpack has no versions")?,
    };
    let file = version.files.iter().find(|f| f.filename.ends_with(".mrpack")).context("modpack version has no .mrpack file")?;
    let pack = store_path(paths, &file.hashes.sha1);
    let item = Download { url: file.url.clone(), path: pack.clone(), sha1: Some(file.hashes.sha1.clone()), size: Some(file.size) };
    download::ensure_all(http, "modpack", vec![item], Verify::Size, 1, progress).await?;
    let mut instance = import(http, paths, &pack, Some(&project.title), false, progress).await?;
    if let Some(info) = instance.config.modpack.as_mut() {
        info.project_id = Some(project.id);
        info.version_id = Some(version.id);
        info.icon_url = project.icon_url;
    }
    instance.save()?;
    Ok(instance)
}

fn sha512_file(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha512::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Writes the instance as a `.mrpack`. Modrinth-hosted content is referenced by URL; everything else that matters
/// (config folders, hand-added mods) goes into `overrides/`.
pub fn export(instance: &Instance, out: &Path) -> Result<()> {
    let game = instance.game_dir();
    let manifest = content::sync_local(instance)?;
    let mut files = Vec::new();
    let mut referenced = std::collections::HashSet::new();
    for e in manifest.entries.iter().filter(|e| e.enabled) {
        let Some(url) = e.url.as_ref().filter(|u| allowed_url(u)) else { continue };
        let sha512 = match &e.sha512 {
            Some(h) => h.clone(),
            None => sha512_file(&e.path(&game))?,
        };
        let path = format!("{}/{}", e.kind.dir(), e.file_name);
        referenced.insert(path.clone());
        files.push(IndexFile {
            path,
            hashes: [("sha1".to_string(), e.sha1.clone()), ("sha512".to_string(), sha512)].into(),
            env: Some(Env { client: "required".into(), server: "required".into() }),
            downloads: vec![url.clone()],
            file_size: e.size,
        });
    }

    let cfg = &instance.config;
    let mut dependencies: HashMap<String, String> = [("minecraft".to_string(), cfg.minecraft.clone())].into();
    let loader = match &cfg.loader {
        Loader::Fabric { version } => Some(("fabric-loader", version)),
        Loader::Quilt { version } => Some(("quilt-loader", version)),
        Loader::NeoForge { version } => Some(("neoforge", version)),
        Loader::Forge { version } => Some(("forge", version)),
        Loader::Vanilla => None,
    };
    if let Some((key, version)) = loader {
        dependencies.insert(key.to_string(), version.clone());
    }
    let index = Index {
        format_version: 1,
        game: "minecraft".into(),
        version_id: cfg.modpack.as_ref().map_or("1.0.0".into(), |m| m.version.clone()),
        name: cfg.name.clone(),
        summary: None,
        files,
        dependencies,
    };

    let tmp = out.with_extension("mrpack.part");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?);
    let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    zip.start_file(INDEX, options)?;
    zip.write_all(&serde_json::to_vec_pretty(&index)?)?;

    let mut overrides: Vec<PathBuf> = Vec::new();
    for dir in EXPORT_DIRS.iter().map(|d| game.join(d)).chain(ContentKind::ALL.iter().map(|k| game.join(k.dir()))) {
        for entry in walkdir::WalkDir::new(&dir).into_iter().filter_map(|e| e.ok()).filter(|e| e.file_type().is_file()) {
            let rel = entry.path().strip_prefix(&game).expect("walked inside game dir").to_path_buf();
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if !referenced.contains(&rel_str) && !rel_str.ends_with(".disabled") {
                overrides.push(rel);
            }
        }
    }
    for rel in overrides {
        zip.start_file(format!("overrides/{}", rel.to_string_lossy().replace('\\', "/")), options)?;
        std::io::copy(&mut std::fs::File::open(game.join(&rel))?, &mut zip)?;
    }
    zip.finish()?;
    std::fs::rename(&tmp, out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_paths_outside_the_instance() {
        assert_eq!(safe_relative("mods/a.jar"), Some(PathBuf::from("mods").join("a.jar")));
        assert_eq!(safe_relative("./config/x.json"), Some(PathBuf::from("config").join("x.json")));
        for bad in ["../evil.jar", "mods/../../evil", "/etc/passwd", "C:\\Windows\\evil.dll", "mods\\..\\..\\x", "\\\\server\\share\\x", ""] {
            assert_eq!(safe_relative(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_allowed_hosts() {
        assert!(allowed_url("https://cdn.modrinth.com/data/x/y.jar"));
        assert!(allowed_url("https://github.com/a/b/releases/download/c.jar"));
        assert!(!allowed_url("http://cdn.modrinth.com/x.jar"));
        assert!(!allowed_url("https://cdn.modrinth.com.evil.net/x.jar"));
        assert!(!allowed_url("https://example.com/x.jar"));
    }

    #[test]
    fn modpack_loader_versions_cannot_escape_into_instance_files() {
        let deps = HashMap::from([
            ("minecraft".to_string(), "1.21.1".to_string()),
            ("forge".to_string(), r"x\..\..\..\instances\seed\minecraft\seed".to_string()),
        ]);
        let err = loader_of(&deps).unwrap_err();
        assert!(err.to_string().contains("unsafe forge version"), "{err}");
    }
}
