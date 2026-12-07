//! Mods, resource packs and shader packs inside an instance.
//!
//! Files are downloaded once into a hash-addressed store (`<root>/store/ab/abcdef...`) and hard-linked into each
//! instance, so ten instances with Sodium share one copy on disk. `content.json` next to the instance records where
//! every file came from; files dropped in by hand are picked up and identified against Modrinth by hash.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::download::{self, Download, ProgressFn, Verify};
use crate::instance::{Instance, Loader};
use crate::meta::{read_json, write_json};
use crate::modrinth::{DependencyType, Modrinth, Version, pick_version};
use crate::paths::Paths;

const MANIFEST: &str = "content.json";
const DISABLED: &str = ".disabled";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum ContentKind {
    Mod,
    Resourcepack,
    Shader,
}

impl ContentKind {
    pub const ALL: [ContentKind; 3] = [ContentKind::Mod, ContentKind::Resourcepack, ContentKind::Shader];

    pub fn dir(self) -> &'static str {
        match self {
            ContentKind::Mod => "mods",
            ContentKind::Resourcepack => "resourcepacks",
            ContentKind::Shader => "shaderpacks",
        }
    }

    /// Modrinth's `project_type`.
    pub fn project_type(self) -> &'static str {
        match self {
            ContentKind::Mod => "mod",
            ContentKind::Resourcepack => "resourcepack",
            ContentKind::Shader => "shader",
        }
    }

    pub fn from_project_type(t: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.project_type() == t)
    }

    pub fn from_dir(d: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.dir() == d)
    }

    /// Modrinth loaders whose files work in an instance with `loader`. Empty means "don't filter".
    pub fn loaders(self, loader: &Loader) -> &'static [&'static str] {
        match (self, loader) {
            (ContentKind::Mod, Loader::Fabric { .. }) => &["fabric"],
            // Quilt runs most Fabric mods.
            (ContentKind::Mod, Loader::Quilt { .. }) => &["quilt", "fabric"],
            (ContentKind::Mod, Loader::NeoForge { .. }) => &["neoforge"],
            (ContentKind::Mod, Loader::Forge { .. }) => &["forge"],
            (ContentKind::Mod, Loader::Vanilla) => &[],
            (ContentKind::Resourcepack, _) => &["minecraft"],
            (ContentKind::Shader, _) => &[],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContentEntry {
    pub file_name: String,
    pub kind: ContentKind,
    pub title: String,
    pub project_id: Option<String>,
    pub version_id: Option<String>,
    pub version_number: Option<String>,
    pub sha1: String,
    pub sha512: Option<String>,
    pub size: u64,
    /// Download URL, when the file came from (or was identified on) Modrinth.
    pub url: Option<String>,
    pub enabled: bool,
    /// Installed automatically because another entry requires it; removed again when nothing needs it.
    pub dependency: bool,
    /// Project ids this entry requires.
    #[serde(default)]
    pub requires: Vec<String>,
    /// Already looked up on Modrinth by hash (so unknown local files aren't re-queried on every refresh).
    #[serde(default)]
    pub identified: bool,
    /// Project icon; `Some("")` when the project has none (so it isn't looked up again).
    #[serde(default)]
    pub icon_url: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ContentManifest {
    #[serde(default)]
    pub entries: Vec<ContentEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Update {
    pub file_name: String,
    pub title: String,
    pub kind: ContentKind,
    pub project_id: String,
    pub current: Option<String>,
    pub new_version_id: String,
    pub new_version_number: String,
}

pub fn store_path(paths: &Paths, sha1: &str) -> PathBuf {
    paths.root.join("store").join(&sha1[..2]).join(sha1)
}

/// Places a store file at `dest` as a hard link (falls back to a copy across volumes).
pub fn link_from_store(src: &Path, dest: &Path) -> Result<()> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _ = std::fs::remove_file(dest);
    if std::fs::hard_link(src, dest).is_err() {
        std::fs::copy(src, dest).with_context(|| format!("copying {} to {}", src.display(), dest.display()))?;
    }
    Ok(())
}

impl ContentEntry {
    pub fn path(&self, game_dir: &Path) -> PathBuf {
        let name = if self.enabled { self.file_name.clone() } else { format!("{}{DISABLED}", self.file_name) };
        game_dir.join(self.kind.dir()).join(name)
    }
}

fn manifest_path(instance: &Instance) -> PathBuf {
    instance.dir.join(MANIFEST)
}

fn load(instance: &Instance) -> ContentManifest {
    read_json(&manifest_path(instance)).unwrap_or_default()
}

pub(crate) fn save(instance: &Instance, manifest: &ContentManifest) -> Result<()> {
    write_json(&manifest_path(instance), manifest)
}

/// Reconciles the manifest with what's on disk: picks up new files, drops deleted ones, notices renames to/from
/// `.disabled`. Never touches the network.
pub(crate) fn sync_local(instance: &Instance) -> Result<ContentManifest> {
    let game = instance.game_dir();
    let mut manifest = load(instance);
    let mut on_disk: HashMap<(ContentKind, String), bool> = HashMap::new();
    for kind in ContentKind::ALL {
        let Ok(entries) = std::fs::read_dir(game.join(kind.dir())) else { continue };
        for e in entries.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_file())) {
            let name = e.file_name().to_string_lossy().into_owned();
            let (name, enabled) = match name.strip_suffix(DISABLED) {
                Some(n) => (n.to_string(), false),
                None => (name, true),
            };
            if name.ends_with(".jar") || name.ends_with(".zip") {
                on_disk.insert((kind, name), enabled);
            }
        }
    }
    manifest.entries.retain_mut(|e| match on_disk.remove(&(e.kind, e.file_name.clone())) {
        Some(enabled) => {
            e.enabled = enabled;
            true
        }
        None => false,
    });
    for ((kind, file_name), enabled) in on_disk {
        let entry = ContentEntry { file_name: file_name.clone(), kind, title: file_name, enabled, ..blank(kind) };
        let path = entry.path(&game);
        let sha1 = download::sha1_file(&path)?;
        let size = std::fs::metadata(&path)?.len();
        let title = Path::new(&entry.file_name).file_stem().map_or(entry.title.clone(), |s| s.to_string_lossy().into_owned());
        manifest.entries.push(ContentEntry { sha1, size, title, ..entry });
    }
    manifest.entries.sort_by_key(|e| (e.kind as u8, e.title.to_lowercase()));
    Ok(manifest)
}

pub(crate) fn blank(kind: ContentKind) -> ContentEntry {
    ContentEntry {
        file_name: String::new(),
        kind,
        title: String::new(),
        project_id: None,
        version_id: None,
        version_number: None,
        sha1: String::new(),
        sha512: None,
        size: 0,
        url: None,
        enabled: true,
        dependency: false,
        requires: vec![],
        identified: false,
        icon_url: None,
    }
}

/// Local sync, then identifies unknown files on Modrinth by hash. Saves the result.
pub async fn sync(http: &reqwest::Client, instance: &Instance) -> Result<ContentManifest> {
    let inst = instance.clone();
    let mut manifest = tokio::task::spawn_blocking(move || sync_local(&inst)).await??;
    let mr = Modrinth { http };
    let unknown: Vec<String> = manifest.entries.iter().filter(|e| !e.identified && e.project_id.is_none()).map(|e| e.sha1.clone()).collect();
    // Offline is fine throughout: files stay unidentified (or iconless) and are retried next time.
    if !unknown.is_empty()
        && let Ok(found) = mr.versions_by_hash(&unknown).await {
            for e in manifest.entries.iter_mut().filter(|e| !e.identified && e.project_id.is_none()) {
                e.identified = true;
                if let Some(v) = found.get(&e.sha1) {
                    let file = v.files.iter().find(|f| f.hashes.sha1 == e.sha1);
                    e.project_id = Some(v.project_id.clone());
                    e.version_id = Some(v.id.clone());
                    e.version_number = Some(v.version_number.clone());
                    e.url = file.map(|f| f.url.clone());
                    e.sha512 = file.and_then(|f| f.hashes.sha512.clone());
                }
            }
        }
    // Titles for newly identified files and icons for anything that doesn't have one yet, in one request.
    let missing: Vec<String> = manifest
        .entries
        .iter()
        .filter(|e| e.icon_url.is_none())
        .filter_map(|e| e.project_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if let Ok(projects) = mr.projects(&missing).await {
        let projects: HashMap<String, crate::modrinth::Project> = projects.into_iter().map(|p| (p.id.clone(), p)).collect();
        for e in manifest.entries.iter_mut().filter(|e| e.icon_url.is_none()) {
            if let Some(p) = e.project_id.as_ref().and_then(|id| projects.get(id)) {
                if e.title == e.file_name || Path::new(&e.file_name).file_stem().is_some_and(|s| s.to_string_lossy() == e.title) {
                    e.title = p.title.clone();
                }
                e.icon_url = Some(p.icon_url.clone().unwrap_or_default());
            }
        }
    }
    save(instance, &manifest)?;
    Ok(manifest)
}

struct Planned {
    version: Version,
    title: String,
    icon_url: Option<String>,
    kind: ContentKind,
    dependency: bool,
    requires: Vec<String>,
}

/// Installs a Modrinth project (or a specific version) plus its required dependencies.
/// Already-installed dependencies are kept as they are. `explicit` marks the root as chosen by the user; updates
/// pass `false` so an auto-installed dependency stays one. Returns the updated manifest.
pub async fn install(
    http: &reqwest::Client,
    paths: &Paths,
    instance: &Instance,
    project: Option<&str>,
    version: Option<&str>,
    explicit: bool,
    progress: &ProgressFn,
) -> Result<ContentManifest> {
    let mr = Modrinth { http };
    let loader = &instance.config.loader;
    let game_version = instance.config.minecraft.as_str();
    let mut manifest = sync(http, instance).await?;
    let installed: HashSet<String> = manifest.entries.iter().filter_map(|e| e.project_id.clone()).collect();

    progress("resolving", 0, 1);
    let mut planned: Vec<Planned> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    // (project id, pinned version id, parent index in `planned`)
    let mut stack: Vec<(Option<String>, Option<String>, Option<usize>)> = vec![(project.map(str::to_string), version.map(str::to_string), None)];
    while let Some((project_id, version_id, parent)) = stack.pop() {
        let pinned = match &version_id {
            Some(v) => Some(mr.version(v).await?),
            None => None,
        };
        let project_id = match (project_id, &pinned) {
            (Some(p), _) => p,
            (None, Some(v)) => v.project_id.clone(),
            (None, None) => bail!("nothing to install"),
        };
        let project = mr.project(&project_id).await?;
        if let Some(parent) = parent {
            planned[parent].requires.push(project.id.clone());
        }
        let is_dependency = parent.is_some();
        if !seen.insert(project.id.clone()) || (is_dependency && installed.contains(&project.id)) {
            continue;
        }
        let kind = ContentKind::from_project_type(&project.project_type)
            .ok_or_else(|| anyhow!("{} is a {}, not something that installs into an instance", project.title, project.project_type))?;
        if kind == ContentKind::Mod && *loader == Loader::Vanilla {
            bail!("{} is a mod; vanilla instances can't load mods (create a Fabric or Quilt instance)", project.title);
        }
        let version = match pinned {
            Some(v) => v,
            None => {
                let versions = mr.project_versions(&project.id, kind.loaders(loader), &[game_version]).await?;
                pick_version(&versions)
                    .cloned()
                    .ok_or_else(|| anyhow!("{} has no version for Minecraft {game_version} with this loader", project.title))?
            }
        };
        let index = planned.len();
        for dep in &version.dependencies {
            match dep.dependency_type {
                DependencyType::Required => stack.push((dep.project_id.clone(), dep.version_id.clone(), Some(index))),
                DependencyType::Incompatible => {
                    if let Some(other) = dep.project_id.as_ref().and_then(|p| manifest.entries.iter().find(|e| e.project_id.as_ref() == Some(p))) {
                        bail!("{} is incompatible with {}, which is installed", project.title, other.title);
                    }
                }
                DependencyType::Optional | DependencyType::Embedded => {}
            }
        }
        planned.push(Planned { version, title: project.title, icon_url: project.icon_url, kind, dependency: is_dependency, requires: vec![] });
    }
    progress("resolving", 1, 1);

    let files: Vec<Download> = planned
        .iter()
        .map(|p| {
            let f = p.version.primary_file().ok_or_else(|| anyhow!("{} {} has no files", p.title, p.version.version_number))?;
            Ok(Download { url: f.url.clone(), path: store_path(paths, &f.hashes.sha1), sha1: Some(f.hashes.sha1.clone()), sha512: f.hashes.sha512.clone(), size: Some(f.size), max_size: None })
        })
        .collect::<Result<_>>()?;
    download::ensure_all(http, "downloading", files, Verify::Hash, 16, progress).await?;

    let game = instance.game_dir();
    for p in planned {
        let file = p.version.primary_file().expect("checked above");
        let existing = manifest.entries.iter().position(|e| e.project_id.as_ref() == Some(&p.version.project_id));
        // Replacing an entry (an update) keeps whether it's enabled, and how it was installed unless the user
        // explicitly asked for it now.
        let (dependency, enabled) = match existing {
            Some(i) => {
                let old = manifest.entries.remove(i);
                let _ = std::fs::remove_file(old.path(&game));
                (old.dependency && (p.dependency || !explicit), old.enabled)
            }
            None => (p.dependency, true),
        };
        let entry = ContentEntry {
            file_name: file.filename.clone(),
            kind: p.kind,
            title: p.title,
            project_id: Some(p.version.project_id.clone()),
            version_id: Some(p.version.id.clone()),
            version_number: Some(p.version.version_number.clone()),
            sha1: file.hashes.sha1.clone(),
            sha512: file.hashes.sha512.clone(),
            size: file.size,
            url: Some(file.url.clone()),
            enabled,
            dependency,
            requires: p.requires,
            identified: true,
            icon_url: Some(p.icon_url.unwrap_or_default()),
        };
        link_from_store(&store_path(paths, &entry.sha1), &entry.path(&game))?;
        manifest.entries.push(entry);
    }
    manifest.entries.sort_by_key(|e| (e.kind as u8, e.title.to_lowercase()));
    save(instance, &manifest)?;
    Ok(manifest)
}

/// Removes a file and any automatically installed dependencies that nothing needs any more.
pub fn remove(instance: &Instance, kind: ContentKind, file_name: &str) -> Result<ContentManifest> {
    let game = instance.game_dir();
    let mut manifest = sync_local(instance)?;
    let i = manifest
        .entries
        .iter()
        .position(|e| e.kind == kind && e.file_name == file_name)
        .with_context(|| format!("{file_name} is not installed"))?;
    let mut removed = vec![manifest.entries.remove(i)];
    loop {
        let needed: HashSet<&String> = manifest.entries.iter().flat_map(|e| &e.requires).collect();
        let orphan = manifest.entries.iter().position(|e| e.dependency && e.project_id.as_ref().is_some_and(|p| !needed.contains(p)));
        match orphan {
            Some(i) => removed.push(manifest.entries.remove(i)),
            None => break,
        }
    }
    for e in removed {
        let _ = std::fs::remove_file(e.path(&game));
    }
    save(instance, &manifest)?;
    Ok(manifest)
}

/// Enables or disables a file by renaming it to/from `<name>.disabled`, the convention most launchers share.
pub fn set_enabled(instance: &Instance, kind: ContentKind, file_name: &str, enabled: bool) -> Result<ContentManifest> {
    let game = instance.game_dir();
    let mut manifest = sync_local(instance)?;
    let entry = manifest
        .entries
        .iter_mut()
        .find(|e| e.kind == kind && e.file_name == file_name)
        .with_context(|| format!("{file_name} is not installed"))?;
    if entry.enabled != enabled {
        let from = entry.path(&game);
        entry.enabled = enabled;
        std::fs::rename(&from, entry.path(&game))?;
    }
    save(instance, &manifest)?;
    Ok(manifest)
}

/// True when `candidate` is published after `current_id`. The project version list is newest first, so positions
/// are the primary ordering; publication dates are the fallback when one side is no longer listed.
pub(crate) fn version_is_newer(versions: &[Version], current_id: &str, candidate: &Version) -> bool {
    let current_pos = versions.iter().position(|v| v.id == current_id);
    let candidate_pos = versions.iter().position(|v| v.id == candidate.id);
    if let (Some(current), Some(candidate)) = (current_pos, candidate_pos) { return candidate < current; }
    let Some(current) = versions.iter().find(|v| v.id == current_id) else { return true };
    !candidate.date_published.is_empty() && candidate.date_published > current.date_published
}

pub async fn check_updates(http: &reqwest::Client, instance: &Instance) -> Result<Vec<Update>> {
    let manifest = sync(http, instance).await?;
    let mr = Modrinth { http };
    let game_version = instance.config.minecraft.as_str();
    let mut candidates = Vec::new();
    for kind in ContentKind::ALL {
        let entries: Vec<&ContentEntry> = manifest.entries.iter().filter(|e| e.kind == kind && e.project_id.is_some()).collect();
        let hashes: Vec<String> = entries.iter().map(|e| e.sha1.clone()).collect();
        let latest = mr.latest_by_hash(&hashes, kind.loaders(&instance.config.loader), &[game_version]).await?;
        for e in entries {
            if let Some(v) = latest.get(&e.sha1).filter(|v| Some(&v.id) != e.version_id.as_ref()) {
                candidates.push((e.clone(), v.clone()));
            }
        }
    }
    let projects: HashSet<String> = candidates.iter().map(|(_, v)| v.project_id.clone()).collect();
    let mut version_lists = HashMap::new();
    for project in projects {
        version_lists.insert(project.clone(), mr.project_versions(&project, &[], &[]).await?);
    }
    let mut updates = Vec::new();
    for (e, v) in candidates {
        let newer = e.version_id.as_deref().is_none_or(|current| {
            version_lists.get(&v.project_id).is_some_and(|versions| version_is_newer(versions, current, &v))
        });
        if newer {
            updates.push(Update {
                file_name: e.file_name.clone(),
                title: e.title.clone(),
                kind: e.kind,
                project_id: v.project_id.clone(),
                current: e.version_number.clone(),
                new_version_id: v.id.clone(),
                new_version_number: v.version_number.clone(),
            });
        }
    }
    Ok(updates)
}

/// Applies every available update (new required dependencies come along too).
pub async fn apply_updates(http: &reqwest::Client, paths: &Paths, instance: &Instance, progress: &ProgressFn) -> Result<ContentManifest> {
    let updates = check_updates(http, instance).await?;
    let total = updates.len() as u64;
    for (i, u) in updates.iter().enumerate() {
        progress("updating", i as u64, total);
        install(http, paths, instance, Some(&u.project_id), Some(&u.new_version_id), false, progress).await?;
    }
    progress("updating", total, total);
    sync(http, instance).await
}

/// Forgets the manifest entries for instance-relative paths (for example `mods/a.jar`), so the next sync
/// treats those files as new and hashes/identifies them again.
pub(crate) fn forget_paths(instance: &Instance, paths: &HashSet<PathBuf>) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut manifest = load(instance);
    manifest.entries.retain(|e| !paths.contains(&Path::new(e.kind.dir()).join(&e.file_name)));
    save(instance, &manifest)
}

pub fn list(instance: &Instance) -> ContentManifest {
    load(instance)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instance::InstanceConfig;

    fn instance(dir: &Path) -> Instance {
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
        Instance { id: "t".into(), dir: dir.to_path_buf(), config }
    }

    fn entry(name: &str, project: &str, dependency: bool, requires: &[&str]) -> ContentEntry {
        ContentEntry {
            file_name: name.into(),
            title: name.into(),
            project_id: Some(project.into()),
            sha1: "00".into(),
            dependency,
            requires: requires.iter().map(|s| s.to_string()).collect(),
            identified: true,
            ..blank(ContentKind::Mod)
        }
    }

    fn version(id: &str, date_published: &str) -> Version {
        Version {
            id: id.into(), project_id: "project".into(), name: id.into(), version_number: id.into(), version_type: "release".into(),
            game_versions: vec![], loaders: vec![], files: vec![], dependencies: vec![], date_published: date_published.into(),
        }
    }

    #[test]
    fn update_candidates_must_be_newer_than_the_installed_version() {
        let beta = version("beta", "2026-11-20T00:00:00Z");
        let release = version("release", "2026-11-10T00:00:00Z");
        let versions = vec![beta.clone(), release.clone()];
        assert!(!version_is_newer(&versions, "beta", &release), "the latest release must not downgrade a newer beta");
        assert!(version_is_newer(&versions, "release", &beta));
    }

    #[test]
    fn local_sync_toggle_and_orphan_removal() {
        let dir = std::env::temp_dir().join(format!("ferro-content-{}", uuid::Uuid::new_v4().simple()));
        let inst = instance(&dir);
        let mods = inst.game_dir().join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        for f in ["iris.jar", "sodium.jar", "lib.jar", "mine.jar"] {
            std::fs::write(mods.join(f), f).unwrap();
        }
        // iris requires sodium (installed as a dependency); sodium requires lib.
        let manifest = ContentManifest {
            entries: vec![
                entry("iris.jar", "iris", false, &["sodium"]),
                entry("sodium.jar", "sodium", true, &["lib"]),
                entry("lib.jar", "lib", true, &[]),
            ],
        };
        save(&inst, &manifest).unwrap();

        let synced = sync_local(&inst).unwrap();
        let mine = synced.entries.iter().find(|e| e.file_name == "mine.jar").expect("hand-dropped file picked up");
        assert_eq!(mine.sha1, download::sha1_file(&mods.join("mine.jar")).unwrap());
        save(&inst, &synced).unwrap();

        set_enabled(&inst, ContentKind::Mod, "mine.jar", false).unwrap();
        assert!(mods.join("mine.jar.disabled").exists());
        assert!(!sync_local(&inst).unwrap().entries.iter().find(|e| e.file_name == "mine.jar").unwrap().enabled);

        let after = remove(&inst, ContentKind::Mod, "iris.jar").unwrap();
        let names: Vec<_> = after.entries.iter().map(|e| e.file_name.as_str()).collect();
        assert_eq!(names, ["mine.jar"], "sodium and lib were only there for iris");
        assert!(!mods.join("sodium.jar").exists() && !mods.join("lib.jar").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
