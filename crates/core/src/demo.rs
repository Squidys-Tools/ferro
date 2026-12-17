//! Demo data: a complete, offline data root for testing the launcher (by people and by agents) without touching
//! real data or the network.
//!
//! `generate` writes instances (from realistic to worst-case), content, play stats, logs and crash reports, worlds,
//! screenshots, offline accounts, themes and a fake Modrinth catalog with pre-cached icons. A root whose
//! `config.toml` says `demo = true` then answers Modrinth, Mojang and loader queries from `demo/catalog.json`,
//! installs fake files, and "launches" a short-lived hidden process instead of the game.

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha1::{Digest, Sha1};

use crate::auth::{self, AccountStore};
use crate::blocked::{self, BlockedFile, Watch};
use crate::cfpack;
use crate::curseforge;
use crate::content::{self, ContentEntry, ContentKind, ContentManifest, Update, link_from_store, store_path};
use crate::core::{Config, OnLaunch};
use crate::download::ProgressFn;
use crate::instance::{self, Instance, InstanceConfig, JavaSettings, Loader, LoaderKind, ModpackInfo, Resolution};
use crate::java_manage::DetectionInput;
use crate::launch::{FileCheck, LaunchPlan, Launched, Timings};
use crate::meta::{JavaVersion, Latest, LoaderVersion, Manifest, ManifestEntry, VersionJson, read_json, write_json};
use crate::modrinth::{Dependency, DependencyType, Hashes, Project, SearchHit, SearchResults, Version, VersionFile};
use crate::mrpack::{self, ChangeAction, ModpackChange, ModpackUpdate};
use crate::paths::Paths;
use crate::servers::{self, Server, ServerAddress};
use crate::skins::{self, SkinModel};
use crate::source::Source;

/// Present in every generated root; `generate` refuses to replace a folder without it.
pub const MARKER: &str = ".ferro-demo";
/// `.invalid` never resolves, so nothing here can reach the network even if a demo URL leaks out.
const HOST: &str = "https://demo.ferro.invalid";
const GAME_VERSIONS: [&str; 6] = ["26.3", "26.2", "26.1.2", "1.21.11", "1.21.1", "1.20.1"];
const DAY: u64 = 86_400;
/// Fixed physical memory reported in demo mode, so memory checks are deterministic.
pub const TOTAL_MEMORY_MB: u32 = 8192;
/// Fixed free disk space reported in demo mode, so disk checks are deterministic too.
pub const FREE_DISK_BYTES: u64 = 64 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Catalog {
    pub minecraft: Vec<ManifestEntry>,
    pub latest: Latest,
    /// Loader versions by loader id (`fabric`, `quilt`), newest first.
    pub loaders: HashMap<String, Vec<LoaderVersion>>,
    pub projects: Vec<CatalogProject>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogProject {
    #[serde(flatten)]
    pub hit: SearchHit,
    /// Newest first.
    pub versions: Vec<Version>,
}

pub fn catalog_path(paths: &Paths) -> PathBuf {
    paths.root.join("demo").join("catalog.json")
}

impl Catalog {
    pub fn load(paths: &Paths) -> Result<Self> {
        read_json(&catalog_path(paths)).context("demo mode is on but demo/catalog.json is missing; run `ferro demo` again")
    }

    pub fn manifest(&self) -> Manifest {
        Manifest { latest: self.latest.clone(), versions: self.minecraft.clone() }
    }

    /// Fabric/Quilt exist for Minecraft 1.14+; NeoForge starts at 1.20.2. Forge covers the old versions too.
    pub fn loader_versions(&self, kind: LoaderKind, minecraft: &str) -> Vec<LoaderVersion> {
        let minor = minecraft.strip_prefix("1.").and_then(|r| r.split('.').next()).and_then(|m| m.parse::<u32>().ok());
        let patch = minecraft.split('.').nth(2).and_then(|p| p.parse::<u32>().ok()).unwrap_or(0);
        let unsupported = match kind {
            LoaderKind::Fabric | LoaderKind::Quilt => minor.is_some_and(|m| m < 14),
            LoaderKind::NeoForge => minor.is_some_and(|m| m < 20 || (m == 20 && patch < 2)),
            LoaderKind::Forge => false,
        };
        if unsupported { vec![] } else { self.loaders.get(kind.as_str()).cloned().unwrap_or_default() }
    }

    pub fn project(&self, id_or_slug: &str) -> Result<&CatalogProject> {
        self.projects
            .iter()
            .find(|p| p.hit.project_id == id_or_slug || p.hit.slug == id_or_slug)
            .ok_or_else(|| anyhow!("no demo project `{id_or_slug}`"))
    }

    /// One source's project by id or slug. CurseForge also takes its bare numeric id.
    pub fn find_project(&self, source: Source, id_or_slug: &str) -> Result<&CatalogProject> {
        let id = match (source, id_or_slug.parse::<u32>()) {
            (Source::Curseforge, Ok(n)) => curseforge::prefixed(n),
            _ => id_or_slug.to_string(),
        };
        self.projects
            .iter()
            .filter(|p| p.source() == source)
            .find(|p| p.hit.project_id == id || p.hit.slug == id_or_slug)
            .ok_or_else(|| anyhow!("no demo {} project `{id_or_slug}`", source.as_str()))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn search(&self, source: Source, query: &str, project_type: &str, game_version: Option<&str>, loaders: &[&str], offset: u32, limit: u32) -> SearchResults {
        let q = query.trim().to_lowercase();
        let mut hits: Vec<&CatalogProject> = self
            .projects
            .iter()
            .filter(|p| p.source() == source && p.hit.project_type == project_type)
            .filter(|p| q.is_empty() || [&p.hit.title, &p.hit.description, &p.hit.author].iter().any(|s| s.to_lowercase().contains(&q)))
            .filter(|p| !compatible(p, loaders, game_version).is_empty())
            .collect();
        hits.sort_by_key(|p| (!q.is_empty() && !p.hit.title.to_lowercase().starts_with(&q), std::cmp::Reverse(p.hit.downloads)));
        let total_hits = hits.len() as u32;
        let hits = hits.into_iter().skip(offset as usize).take(limit as usize).map(|p| p.hit.clone()).collect();
        SearchResults { hits, offset, limit, total_hits }
    }

    pub fn versions(&self, project: &str, loaders: &[&str], game_version: Option<&str>) -> Result<Vec<Version>> {
        Ok(compatible(self.project(project)?, loaders, game_version).into_iter().cloned().collect())
    }
}

impl CatalogProject {
    pub fn source(&self) -> Source {
        Source::of(&self.hit.project_id)
    }

    pub fn to_project(&self) -> Project {
        Project {
            id: self.hit.project_id.clone(),
            slug: self.hit.slug.clone(),
            title: self.hit.title.clone(),
            project_type: self.hit.project_type.clone(),
            icon_url: self.hit.icon_url.clone(),
            website: (self.source() == Source::Curseforge).then(|| format!("{HOST}/cf/{}", self.hit.slug)),
        }
    }
}

/// Where demo mode "downloads" files CurseForge won't distribute: copy them here from `demo/blocked`.
pub fn downloads_dir(paths: &Paths) -> PathBuf {
    paths.root.join("demo").join("downloads")
}

/// The files a browser would download from CurseForge for the demo's blocked project.
pub fn blocked_source_dir(paths: &Paths) -> PathBuf {
    paths.root.join("demo").join("blocked")
}

/// Versions that run with any of `loaders` (empty = any) on `game_version` (None = any), newest first.
fn compatible<'a>(p: &'a CatalogProject, loaders: &[&str], game_version: Option<&str>) -> Vec<&'a Version> {
    p.versions
        .iter()
        .filter(|v| loaders.is_empty() || v.loaders.iter().any(|l| loaders.contains(&l.as_str())))
        .filter(|v| game_version.is_none_or(|g| v.game_versions.iter().any(|x| x == g)))
        .collect()
}

/// Newest release, or newest of anything when there's no release.
fn pick<'a>(versions: &[&'a Version]) -> Option<&'a Version> {
    versions.iter().find(|v| v.version_type == "release").or(versions.first()).copied()
}

// ---------------------------------------------------------------------------------------------------------------
// Demo-mode operations (the core calls these instead of the network)

/// Installs a project (or a specific version) and its required dependencies from the catalog. `explicit` is true
/// when a user asked for this project itself, rather than for an update or a transitive dependency.
pub fn install(cat: &Catalog, paths: &Paths, instance: &Instance, project: &str, version: Option<&str>, explicit: bool) -> Result<ContentManifest> {
    let mut manifest = content::sync_local(instance)?;
    add(cat, paths, instance, &mut manifest, project, version, if explicit { InstallCause::Explicit } else { InstallCause::Root })?;
    finish(instance, manifest)
}

#[derive(Clone, Copy)]
enum InstallCause {
    Explicit,
    Root,
    Dependency,
}

/// Adds a project to the manifest. For a dependency that turns out to be installed already as another project (the
/// same mod id inside the jar, usually the same mod from the other source), nothing is added and the installed entry's
/// project id comes back so the dependent can point at it instead.
fn add(cat: &Catalog, paths: &Paths, instance: &Instance, manifest: &mut ContentManifest, project: &str, version: Option<&str>, cause: InstallCause) -> Result<Option<String>> {
    let dependency = matches!(cause, InstallCause::Dependency);
    let explicit = matches!(cause, InstallCause::Explicit);
    let p = cat.project(project)?;
    let kind = ContentKind::from_project_type(&p.hit.project_type)
        .ok_or_else(|| anyhow!("{} is a {}, not something that installs into an instance", p.hit.title, p.hit.project_type))?;
    if kind == ContentKind::Mod && instance.config.loader == Loader::Vanilla {
        bail!("{} is a mod; vanilla instances can't load mods (create a Fabric or Quilt instance)", p.hit.title);
    }
    let existing = manifest.entries.iter().position(|e| e.project_id.as_deref() == Some(p.hit.project_id.as_str()));
    if let Some(old) = existing.map(|i| &manifest.entries[i])
        && old.duplicate_disabled
    {
        return Err(content::conflict_error(old.kind, &old.file_name));
    }
    let v = choose_version(p, kind, &instance.config.loader, &instance.config.minecraft, version)?;
    let game = instance.game_dir();
    let file = v.primary_file().context("demo version without a file")?;
    let store = store_path(paths, &file.hashes.sha1);
    if !store.exists() {
        if file.url.is_empty() {
            bail!("{} must be downloaded by hand from CurseForge ({})", file.filename, blocked_source_dir(paths).display());
        }
        std::fs::create_dir_all(store.parent().expect("store path has a parent"))?;
        std::fs::write(&store, fake_file(&p.hit.slug, &v.version_number, &p.hit.project_type))?;
    }
    let duplicates = content::find_duplicates(
        &manifest.entries,
        &game,
        &[(p.hit.project_id.clone(), kind, store.clone(), dependency, p.hit.title.clone())],
    );
    if let Some((_, decision)) = duplicates.into_iter().next() {
        return match decision {
            content::Duplicate::UseInstalled(installed) => Ok(installed),
            content::Duplicate::Refuse(e) => Err(e.into()),
        };
    }
    let (dependency, enabled) = match existing {
        Some(i) => {
            let old = manifest.entries.remove(i);
            let _ = std::fs::remove_file(old.path(&game));
            (old.dependency && (dependency || !explicit), old.enabled || (explicit && !dependency))
        }
        None => (dependency, true),
    };
    let requires: Vec<String> = content::required_dependencies(v);
    let entry = ContentEntry {
        file_name: file.filename.clone(),
        kind,
        title: p.hit.title.clone(),
        project_id: Some(p.hit.project_id.clone()),
        version_id: Some(v.id.clone()),
        version_number: Some(v.version_number.clone()),
        sha1: file.hashes.sha1.clone(),
        sha512: None,
        size: file.size,
        url: (!file.url.is_empty()).then(|| file.url.clone()),
        enabled,
        duplicate_disabled: false,
        dependency,
        requires: requires.clone(),
        loaders: v.loaders.clone(),
        identified: true,
        icon_url: Some(p.hit.icon_url.clone().unwrap_or_default()),
    };
    link_from_store(&store, &entry.path(&game))?;
    let id = entry.project_id.clone();
    manifest.entries.push(entry);
    for dep in requires {
        if let Some(installed) = add(cat, paths, instance, manifest, &dep, None, InstallCause::Dependency)?
            && let Some(e) = manifest.entries.iter_mut().find(|e| e.project_id == id)
        {
            e.requires.retain(|r| r != &dep);
            if !e.requires.contains(&installed) {
                e.requires.push(installed);
            }
        }
    }
    Ok(None)
}

/// The version `add` installs: the requested one, or the newest release that runs on `minecraft` with `loader`.
fn choose_version<'a>(p: &'a CatalogProject, kind: ContentKind, loader: &Loader, minecraft: &str, version: Option<&str>) -> Result<&'a Version> {
    match version {
        Some(id) => p.versions.iter().find(|v| v.id == id).ok_or_else(|| anyhow!("{} has no version {id}", p.hit.title)),
        None => pick(&compatible(p, kind.loaders(loader), Some(minecraft)))
            .ok_or_else(|| anyhow!("{} has no version for Minecraft {minecraft} with this loader", p.hit.title)),
    }
}

/// A demo file CurseForge "won't distribute". Its "page" is the `demo/blocked` folder, which holds the real bytes:
/// copying a file from there into `demo/downloads` stands in for downloading it in a browser.
fn blocked_file(paths: &Paths, p: &CatalogProject, v: &Version, file: &VersionFile) -> BlockedFile {
    BlockedFile {
        project_id: p.hit.project_id.clone(),
        file_id: v.id.clone(),
        title: p.hit.title.clone(),
        file_name: file.filename.clone(),
        size: file.size,
        sha1: Some(file.hashes.sha1.clone()),
        md5: file.hashes.md5.clone(),
        fingerprint: file.fingerprint,
        page_url: blocked_source_dir(paths).to_string_lossy().into_owned(),
        found: false,
    }
}

/// Finds the blocked files an operation needs (mirroring `add`'s version choice and dependency walk) so they can be
/// waited for before anything is written. Unknown projects are skipped here; the operation itself reports them.
struct BlockedScan<'a> {
    cat: &'a Catalog,
    paths: &'a Paths,
    loader: Loader,
    minecraft: String,
    seen: HashSet<String>,
    files: Vec<BlockedFile>,
}

impl<'a> BlockedScan<'a> {
    fn new(cat: &'a Catalog, paths: &'a Paths, loader: &Loader, minecraft: &str) -> Self {
        Self { cat, paths, loader: loader.clone(), minecraft: minecraft.to_string(), seen: HashSet::new(), files: Vec::new() }
    }

    fn project(&mut self, project: &str, version: Option<&str>) {
        if !self.seen.insert(format!("{project}@{}", version.unwrap_or_default())) {
            return;
        }
        let Ok(p) = self.cat.project(project) else { return };
        let Some(kind) = ContentKind::from_project_type(&p.hit.project_type) else { return };
        let Ok(v) = choose_version(p, kind, &self.loader, &self.minecraft, version) else { return };
        let Some(file) = v.primary_file() else { return };
        if file.url.is_empty() && !store_path(self.paths, &file.hashes.sha1).exists() && !self.files.iter().any(|b| b.file_id == v.id) {
            self.files.push(blocked_file(self.paths, p, v, file));
        }
        for dep in content::required_dependencies(v) {
            self.project(&dep, None);
        }
    }

    /// Moves every blocked file into the store, or stops with `blocked::NeedFiles` (before anything is written) so
    /// the core can wait for them without holding its locks and run the operation again.
    async fn acquire(self, watch: &Watch) -> Result<()> {
        if !self.files.is_empty() {
            blocked::take(self.paths, &self.files, watch)?;
        }
        Ok(())
    }
}

/// `install`, after waiting for any files that must be downloaded by hand.
pub async fn install_watched(cat: &Catalog, paths: &Paths, instance: &Instance, project: &str, version: Option<&str>, explicit: bool, watch: &Watch) -> Result<ContentManifest> {
    let mut scan = BlockedScan::new(cat, paths, &instance.config.loader, &instance.config.minecraft);
    scan.project(project, version);
    scan.acquire(watch).await?;
    install(cat, paths, instance, project, version, explicit)
}

/// `apply_updates`, after waiting for any files that must be downloaded by hand.
pub async fn apply_updates_watched(cat: &Catalog, paths: &Paths, instance: &Instance, watch: &Watch, progress: &ProgressFn) -> Result<content::UpdateReport> {
    let mut scan = BlockedScan::new(cat, paths, &instance.config.loader, &instance.config.minecraft);
    for u in check_update_sources(cat, paths, instance)?.updates.iter().filter(|u| !u.duplicate_disabled) {
        scan.project(&u.project_id, Some(&u.new_version_id));
    }
    scan.acquire(watch).await?;
    apply_updates(cat, paths, instance, progress)
}

/// `install_modpack`, after waiting for any files that must be downloaded by hand.
pub async fn install_modpack_watched(cat: &Catalog, paths: &Paths, project: &str, version: Option<&str>, watch: &Watch, progress: &ProgressFn) -> Result<Instance> {
    let p = cat.project(project)?;
    let v = pack_version(p, version)?;
    let minecraft = v.game_versions.first().cloned().context("modpack without a Minecraft version")?;
    let loader = loader_kind(&v.loaders).with_version(String::new());
    let mut scan = BlockedScan::new(cat, paths, &loader, &minecraft);
    for m in pack_mods(cat, v, &loader, &minecraft) {
        scan.project(&m, None);
    }
    scan.acquire(watch).await?;
    install_modpack(cat, paths, project, version, progress)
}

/// `apply_modpack_update`, after waiting for any files that must be downloaded by hand.
pub(crate) async fn apply_modpack_update_watched(cat: &Catalog, paths: &Paths, instance: &Instance, new_version_id: &str, watch: &Watch, progress: &ProgressFn) -> Result<Instance> {
    let info = instance.config.modpack.as_ref().context("not a modpack instance")?;
    let project = cat.project(info.project_id.as_deref().context("only modpacks installed from Modrinth or CurseForge can be updated")?)?;
    let newest = project.versions.iter().find(|v| v.id == new_version_id).context("unknown modpack version")?;
    let minecraft = newest.game_versions.first().cloned().context("modpack version has no Minecraft version")?;
    let loader = loader_kind(&newest.loaders).with_version(String::new());
    let manifest = content::sync_local(instance)?;
    let (install, conflicts) = pack_update_projects(cat, &manifest, &instance.game_dir(), newest, &loader, &minecraft);
    let mut scan = BlockedScan::new(cat, paths, &loader, &minecraft);
    for dep in install.difference(&conflicts) {
        scan.project(dep, None);
    }
    scan.acquire(watch).await?;
    apply_modpack_update(cat, paths, instance, new_version_id, progress)
}

/// Imports a `.mrpack` or a CurseForge modpack zip offline, waiting for blocked files before creating the instance.
pub(crate) async fn import_modpack_watched(cat: &Catalog, paths: &Paths, archive: &Path, watch: &Watch, progress: &ProgressFn) -> Result<Instance> {
    if !cfpack::is_curseforge_pack(archive) {
        return import_modpack(cat, paths, archive, progress);
    }
    let manifest = cfpack::read_manifest(archive)?;
    let loader = cfpack::loader_of(&manifest)?;
    let overrides = cfpack::overrides_dir(&manifest)?;
    let mut files = Vec::new();
    let mut missing = Vec::new();
    for f in manifest.files.iter().filter(|f| f.required) {
        let (project_id, file_id) = (curseforge::prefixed(f.project_id), curseforge::prefixed(f.file_id));
        let p = cat.project(&project_id).with_context(|| format!("CurseForge project {} is not in the offline demo catalog", f.project_id))?;
        let v = p.versions.iter().find(|v| v.id == file_id).ok_or_else(|| anyhow!("{} has no file {}", p.hit.title, f.file_id))?;
        let file = v.primary_file().context("demo version without a file")?;
        let kind = ContentKind::from_project_type(&p.hit.project_type).with_context(|| format!("{} is not instance content", p.hit.title))?;
        let rel = mrpack::safe_relative(&format!("{}/{}", kind.dir(), file.filename)).ok_or_else(|| anyhow!("unsafe modpack file name: {}", file.filename))?;
        if file.url.is_empty() && !store_path(paths, &file.hashes.sha1).exists() {
            missing.push(blocked_file(paths, p, v, file));
        }
        files.push((rel, p, v, file));
    }
    if !missing.is_empty() {
        blocked::take(paths, &missing, watch)?;
    }
    progress("reading modpack", 0, 2);
    let name = if manifest.name.trim().is_empty() { "CurseForge modpack".to_string() } else { manifest.name.clone() };
    let config = InstanceConfig {
        name: name.clone(),
        minecraft: manifest.minecraft.version.clone(),
        loader,
        java: JavaSettings::default(),
        window: None,
        modpack: Some(ModpackInfo { name, version: manifest.version.clone(), project_id: None, version_id: None, icon_url: None, installed_paths: None }),
        group: None,
        created: 0,
    };
    let instance = instance::create(paths, config)?;
    let game = instance.game_dir();
    let result = (|| -> Result<()> {
        mrpack::extract_overrides(archive, &[overrides], &game)?;
        for (rel, p, v, file) in &files {
            if game.join(rel).exists() {
                continue;
            }
            let src = store_path(paths, &file.hashes.sha1);
            if !src.exists() {
                std::fs::create_dir_all(src.parent().expect("store path has parent"))?;
                std::fs::write(&src, fake_file(&p.hit.slug, &v.version_number, &p.hit.project_type))?;
            }
            link_from_store(&src, &game.join(rel))?;
        }
        Ok(())
    })();
    if let Err(err) = result {
        let _ = std::fs::remove_dir_all(paths.instances().join(&instance.id));
        return Err(err);
    }
    progress("reading modpack", 2, 2);
    sync_catalog(cat, &instance)?;
    Ok(instance)
}

fn finish(instance: &Instance, mut manifest: ContentManifest) -> Result<ContentManifest> {
    manifest.entries.sort_by_key(|e| (e.kind as u8, e.title.to_lowercase()));
    content::save(instance, &manifest)?;
    Ok(manifest)
}

pub fn check_updates(cat: &Catalog, instance: &Instance) -> Result<Vec<Update>> {
    let manifest = content::sync_local(instance)?;
    // The catalog lookup stands in for the version fetches update checks already perform; use it to backfill
    // metadata missing from older manifests without adding any lookup for preflight.
    let mut backfills = Vec::new();
    for entry in &manifest.entries {
        if let Some(project) = entry.project_id.as_deref().and_then(|id| cat.project(id).ok())
            && let Some(version) = entry.version_id.as_deref().and_then(|id| project.versions.iter().find(|v| v.id == id))
            && let Some(patch) = content::metadata_backfill(entry, version)
        {
            backfills.push(patch);
        }
    }
    content::save_metadata_backfills(instance, &backfills)?;
    let mut updates = Vec::new();
    for e in &manifest.entries {
        let Some(p) = e.project_id.as_deref().and_then(|id| cat.project(id).ok()) else { continue };
        let newest = pick(&compatible(p, e.kind.loaders(&instance.config.loader), Some(&instance.config.minecraft)));
        if let Some(v) = newest.filter(|v| Some(&v.id) != e.version_id.as_ref()) {
            let newer = e.version_id.as_deref().is_none_or(|current| content::version_is_newer(&p.versions, current, v));
            if newer {
                updates.push(Update {
                    file_name: e.file_name.clone(),
                    title: e.title.clone(),
                    kind: e.kind,
                    project_id: p.hit.project_id.clone(),
                    current: e.version_number.clone(),
                    new_version_id: v.id.clone(),
                    new_version_number: v.version_number.clone(),
                    duplicate_disabled: e.duplicate_disabled,
                });
            }
        }
    }
    Ok(updates)
}

/// Marker file: while it exists, the demo answers as if CurseForge were down (update checks warn and skip it).
pub fn curseforge_outage_marker(paths: &Paths) -> PathBuf {
    paths.root.join("demo").join("curseforge-outage")
}

/// `check_updates`, split by source like the real check: during a simulated CurseForge outage the Modrinth
/// results still come back, with a warning for CurseForge.
pub fn check_update_sources(cat: &Catalog, paths: &Paths, instance: &Instance) -> Result<content::UpdateCheck> {
    let all = check_updates(cat, instance)?;
    if !curseforge_outage_marker(paths).exists() {
        return Ok(content::UpdateCheck { updates: all, warnings: vec![] });
    }
    let has_cf = content::list(instance).entries.iter().any(|e| e.source() == Some(Source::Curseforge));
    let (cf, mr): (Vec<Update>, Vec<Update>) = all.into_iter().partition(|u| u.project_id.starts_with("cf:"));
    drop(cf);
    let mut results = vec![(Source::Modrinth, Ok(mr))];
    if has_cf {
        results.push((Source::Curseforge, Err(anyhow!("CurseForge returned 503 Service Unavailable (demo outage)"))));
    }
    content::combine_update_results(results)
}

pub fn apply_updates(cat: &Catalog, paths: &Paths, instance: &Instance, progress: &ProgressFn) -> Result<content::UpdateReport> {
    let content::UpdateCheck { updates, warnings } = check_update_sources(cat, paths, instance)?;
    let mut manifest = content::sync_local(instance)?;
    let total = updates.len() as u64;
    let mut skipped = Vec::new();
    for (i, u) in updates.iter().enumerate() {
        progress("updating", i as u64, total);
        if u.duplicate_disabled {
            skipped.push(content::SkippedUpdate {
                file_name: u.file_name.clone(),
                title: u.title.clone(),
                kind: u.kind,
                project_id: u.project_id.clone(),
                reason: content::conflict_message(u.kind, &u.file_name),
            });
            continue;
        }
        match add(cat, paths, instance, &mut manifest, &u.project_id, Some(&u.new_version_id), InstallCause::Root).map(|_| ()) {
            Ok(()) => {}
            Err(e) if content::is_content_conflict(&e) => skipped.push(content::SkippedUpdate {
                file_name: u.file_name.clone(),
                title: u.title.clone(),
                kind: u.kind,
                project_id: u.project_id.clone(),
                reason: e.to_string(),
            }),
            Err(e) => return Err(e),
        }
    }
    progress("updating", total, total);
    let manifest = finish(instance, manifest)?;
    Ok(content::UpdateReport { manifest, skipped, warnings })
}

/// A modpack from the catalog becomes a new instance with its mods.
pub fn install_modpack(cat: &Catalog, paths: &Paths, project: &str, version: Option<&str>, progress: &ProgressFn) -> Result<Instance> {
    let p = cat.project(project)?;
    let v = pack_version(p, version)?;
    let minecraft = v.game_versions.first().cloned().context("modpack without a Minecraft version")?;
    let kind = loader_kind(&v.loaders);
    let loader_version = newest_stable(&cat.loader_versions(kind, &minecraft)).context("no loader for this Minecraft version")?;
    let config = InstanceConfig {
        name: p.hit.title.clone(),
        minecraft,
        loader: kind.with_version(loader_version),
        java: JavaSettings::default(),
        window: None,
        modpack: Some(ModpackInfo {
            name: p.hit.title.clone(),
            version: v.version_number.clone(),
            project_id: Some(p.hit.project_id.clone()),
            version_id: Some(v.id.clone()),
            icon_url: p.hit.icon_url.clone(),
            installed_paths: None,
        }),
        group: None,
        created: 0,
    };
    let instance = instance::create(paths, config)?;
    let mods = pack_mods(cat, v, &instance.config.loader, &instance.config.minecraft);
    let mut manifest = ContentManifest::default();
    for (i, m) in mods.iter().enumerate() {
        progress("modpack files", i as u64, mods.len() as u64);
        add(cat, paths, &instance, &mut manifest, m, None, InstallCause::Root)?;
    }
    progress("modpack files", mods.len() as u64, mods.len() as u64);
    finish(&instance, manifest)?;
    write_pack_config(&instance, &p.hit.slug, &v.version_number)?;
    Ok(instance)
}

fn pack_version<'a>(p: &'a CatalogProject, version: Option<&str>) -> Result<&'a Version> {
    if p.hit.project_type != "modpack" {
        bail!("{} is a {}, not a modpack", p.hit.title, p.hit.project_type);
    }
    match version {
        Some(id) => p.versions.iter().find(|v| v.id == id).ok_or_else(|| anyhow!("{} has no version {id}", p.hit.title)),
        None => pick(&p.versions.iter().collect::<Vec<_>>()).context("modpack has no versions"),
    }
}

/// Packs are built from generated mod lists; keep the ones that actually run on the pack's version and loader.
fn pack_mods(cat: &Catalog, v: &Version, loader: &Loader, minecraft: &str) -> Vec<String> {
    let loaders = ContentKind::Mod.loaders(loader);
    v.dependencies
        .iter()
        .filter_map(|d| d.project_id.clone())
        .filter(|m| cat.project(m).is_ok_and(|p| !compatible(p, loaders, Some(minecraft)).is_empty()))
        .collect()
}

/// The projects a pack version installs, and those of them that a file the user added already occupies (left alone).
fn pack_update_projects(cat: &Catalog, manifest: &ContentManifest, game: &Path, newest: &Version, loader: &Loader, minecraft: &str) -> (HashSet<String>, HashSet<String>) {
    let loaders = ContentKind::Mod.loaders(loader);
    let install: HashSet<String> = pack_mods(cat, newest, loader, minecraft).into_iter().collect();
    let conflicts = install
        .iter()
        .filter(|dep| {
            !manifest.entries.iter().any(|e| e.project_id.as_deref() == Some(dep.as_str()))
                && project_file_path(cat, dep, minecraft, loaders).ok().and_then(|path| mrpack::safe_relative(&path).map(|rel| game.join(rel).exists())).unwrap_or(false)
        })
        .cloned()
        .collect();
    (install, conflicts)
}

fn catalog_file<'a>(cat: &'a Catalog, sha1: &str) -> Option<(&'a CatalogProject, &'a Version, &'a VersionFile)> {
    for project in &cat.projects {
        for version in &project.versions {
            if let Some(file) = version.files.iter().find(|f| f.hashes.sha1 == sha1) {
                return Some((project, version, file));
            }
        }
    }
    None
}

/// Re-identifies files against the demo catalog. Hashing is local and catalog lookups are in-memory.
pub(crate) fn sync_catalog(cat: &Catalog, instance: &Instance) -> Result<ContentManifest> {
    let mut manifest = content::sync_local(instance)?;
    // Entries already linked (by a CurseForge app import, say) keep their project.
    for entry in manifest.entries.iter_mut().filter(|e| e.project_id.is_none()) {
        if let Some((project, version, file)) = catalog_file(cat, &entry.sha1) {
            entry.project_id = Some(project.hit.project_id.clone());
            entry.version_id = Some(version.id.clone());
            entry.version_number = Some(version.version_number.clone());
            entry.loaders = version.loaders.clone();
            entry.requires = content::required_dependencies(version);
            entry.title = project.hit.title.clone();
            entry.url = (!file.url.is_empty()).then(|| file.url.clone());
            entry.icon_url = project.hit.icon_url.clone();
            entry.identified = true;
        }
    }
    content::save(instance, &manifest)?;
    Ok(manifest)
}

fn loader_kind(loaders: &[String]) -> LoaderKind {
    if loaders.iter().any(|l| l == "neoforge") {
        LoaderKind::NeoForge
    } else if loaders.iter().any(|l| l == "forge") {
        LoaderKind::Forge
    } else if loaders.iter().any(|l| l == "quilt") {
        LoaderKind::Quilt
    } else {
        LoaderKind::Fabric
    }
}

fn write_pack_config(instance: &Instance, slug: &str, version: &str) -> Result<()> {
    write_lines(&instance.game_dir().join("config").join(format!("{slug}.toml")), &[format!("pack_version = \"{version}\"")])
}

fn project_file_path(cat: &Catalog, project_id: &str, minecraft: &str, loaders: &[&str]) -> Result<String> {
    let project = cat.project(project_id)?;
    let versions = compatible(project, loaders, Some(minecraft));
    let version = pick(&versions).ok_or_else(|| anyhow!("{} has no version for {} {}", project.hit.title, minecraft, loaders.join("/")))?;
    let file = version.primary_file().ok_or_else(|| anyhow!("{} has no file", project.hit.title))?;
    let kind = ContentKind::from_project_type(&project.hit.project_type).ok_or_else(|| anyhow!("{} is not instance content", project.hit.title))?;
    Ok(format!("{}/{}", kind.dir(), file.filename))
}

fn remove_project(manifest: &mut ContentManifest, game: &Path, project: &str) {
    while let Some(pos) = manifest.entries.iter().position(|e| e.project_id.as_deref() == Some(project)) {
        let e = manifest.entries.remove(pos);
        let path = game.join(e.kind.dir()).join(&e.file_name);
        let _ = std::fs::remove_file(&path);
        let mut disabled = path.as_os_str().to_os_string();
        disabled.push(".disabled");
        let _ = std::fs::remove_file(PathBuf::from(disabled));
    }
}

/// Imports a .mrpack without network access. Indexed files are matched to catalog files by hash; plain files stay local.
pub(crate) fn import_modpack(cat: &Catalog, paths: &Paths, mrpack_path: &Path, progress: &ProgressFn) -> Result<Instance> {
    let index = mrpack::read_index(mrpack_path)?;
    let loader = mrpack::loader_of(&index.dependencies)?;
    let minecraft = index.dependencies.get("minecraft").context("modpack doesn't say which Minecraft version it needs")?.clone();
    progress("reading modpack", 0, 2);
    let config = InstanceConfig {
        name: index.name.clone(),
        minecraft,
        loader,
        java: JavaSettings::default(),
        window: None,
        modpack: Some(ModpackInfo { name: index.name.clone(), version: index.version_id.clone(), project_id: None, version_id: None, icon_url: None, installed_paths: None }),
        group: None,
        created: 0,
    };
    let instance = instance::create(paths, config)?;
    let game = instance.game_dir();
    let result = (|| -> Result<()> {
        mrpack::extract_overrides(mrpack_path, &["overrides".to_string(), "client-overrides".to_string()], &game)?;
        for f in index.files.iter().filter(|f| f.env.as_ref().is_none_or(|e| e.client != "unsupported")) {
            let rel = mrpack::safe_relative(&f.path).ok_or_else(|| anyhow!("unsafe modpack path: {}", f.path))?;
            if game.join(&rel).exists() { continue; }
            let sha = f.hashes.get("sha1").context("modpack file has no sha1")?;
            let (project, version, _) = catalog_file(cat, sha).ok_or_else(|| anyhow!("{} is not in the offline demo catalog", f.path))?;
            let src = store_path(paths, sha);
            if !src.exists() {
                std::fs::create_dir_all(src.parent().expect("store path has parent"))?;
                std::fs::write(&src, fake_file(&project.hit.slug, &version.version_number, &project.hit.project_type))?;
            }
            link_from_store(&src, &game.join(&rel))?;
        }
        Ok(())
    })();
    if let Err(err) = result {
        let _ = std::fs::remove_dir_all(paths.instances().join(&instance.id));
        return Err(err);
    }
    progress("reading modpack", 2, 2);
    sync_catalog(cat, &instance)?;
    Ok(instance)
}

pub(crate) fn check_modpack_update(cat: &Catalog, instance: &Instance) -> Result<Option<ModpackUpdate>> {
    let info = instance.config.modpack.as_ref().context("not a modpack instance")?;
    let Some(project_id) = info.project_id.clone() else { bail!("only modpacks installed from Modrinth can be updated") };
    let project = cat.project(&project_id)?;
    let versions = project.versions.iter().collect::<Vec<_>>();
    let newest = pick(&versions).ok_or_else(|| anyhow!("{} has no versions", project.hit.title))?;
    let current_id = info.version_id.as_deref().context("installed modpack version is not recorded")?;
    if newest.id == current_id || !content::version_is_newer(&project.versions, current_id, newest) { return Ok(None) }
    let current = project.versions.iter().find(|v| Some(v.id.as_str()) == info.version_id.as_deref()).context("installed modpack version is missing from the demo catalog")?;
    let mc = newest.game_versions.first().cloned().unwrap_or_else(|| instance.config.minecraft.clone());
    let target_kind = loader_kind(&newest.loaders);
    let loaders = ContentKind::Mod.loaders(&target_kind.with_version(String::new()));
    let old_mc = current.game_versions.first().cloned().unwrap_or_else(|| mc.clone());
    let loadable = |dep: &String, mc: &str| cat.project(dep).is_ok_and(|p| !compatible(p, loaders, Some(mc)).is_empty());
    let old: HashSet<String> = current.dependencies.iter().filter_map(|d| d.project_id.clone()).filter(|d| loadable(d, &old_mc)).collect();
    let new: HashSet<String> = newest.dependencies.iter().filter_map(|d| d.project_id.clone()).filter(|d| loadable(d, &mc)).collect();
    let mut changes = Vec::new();
    for dep in old.difference(&new) {
        changes.push(ModpackChange { action: ChangeAction::Remove, path: project_file_path(cat, dep, &mc, loaders).unwrap_or_else(|_| format!("mods/{dep}.jar")) });
    }
    let manifest = content::sync_local(instance)?;
    for dep in new.difference(&old) {
        let path = project_file_path(cat, dep, &mc, loaders)?;
        let owned = manifest.entries.iter().any(|e| e.project_id.as_deref() == Some(dep.as_str()));
        let conflict = !owned && mrpack::safe_relative(&path).is_some_and(|rel| instance.game_dir().join(rel).exists());
        changes.push(ModpackChange { action: if conflict { ChangeAction::Conflict } else { ChangeAction::Add }, path });
    }
    for dep in old.intersection(&new) {
        let before = project_file_path(cat, dep, &old_mc, loaders);
        let after = project_file_path(cat, dep, &mc, loaders);
        if let (Ok(before), Ok(after)) = (before, after)
            && before != after {
                changes.push(ModpackChange { action: ChangeAction::Update, path: after });
        }
    }
    changes.push(ModpackChange { action: ChangeAction::Update, path: format!("config/{}.toml", project.hit.slug) });
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    changes.dedup_by(|a, b| a.path == b.path);
    let loader = match &instance.config.loader {
        Loader::Fabric { version } => format!("fabric {version}"),
        Loader::Quilt { version } => format!("quilt {version}"),
        Loader::NeoForge { version } => format!("neoforge {version}"),
        Loader::Forge { version } => format!("forge {version}"),
        Loader::Vanilla => "vanilla".into(),
    };
    Ok(Some(ModpackUpdate {
        project_id: project.hit.project_id.clone(),
        title: project.hit.title.clone(),
        current_version: info.version.clone(),
        new_version_id: newest.id.clone(),
        new_version_number: newest.version_number.clone(),
        minecraft: mc,
        loader,
        changes,
    }))
}

pub(crate) fn apply_modpack_update(cat: &Catalog, paths: &Paths, instance: &Instance, new_version_id: &str, progress: &ProgressFn) -> Result<Instance> {
    let info = instance.config.modpack.as_ref().context("not a modpack instance")?.clone();
    let project_id = info.project_id.clone().context("only modpacks installed from Modrinth can be updated")?;
    let project = cat.project(&project_id)?;
    let newest = project.versions.iter().find(|v| v.id == new_version_id).context("unknown modpack version")?.clone();
    let old_version = project.versions.iter().find(|v| Some(v.id.as_str()) == info.version_id.as_deref()).cloned();
    let minecraft = newest.game_versions.first().cloned().context("modpack version has no Minecraft version")?;
    if newest.loaders.is_empty() { bail!("modpack version has no loader") }
    let kind = loader_kind(&newest.loaders);
    let loader_version = newest_stable(&cat.loader_versions(kind, &minecraft)).context("no loader for this Minecraft version")?;
    let mut updated = instance.clone();
    updated.config.minecraft = minecraft;
    updated.config.loader = kind.with_version(loader_version);
    updated.config.modpack = Some(ModpackInfo {
        name: project.hit.title.clone(),
        version: newest.version_number.clone(),
        project_id: Some(project.hit.project_id.clone()),
        version_id: Some(newest.id.clone()),
        icon_url: project.hit.icon_url.clone(),
        installed_paths: None,
    });

    let mut manifest = content::sync_local(instance)?;
    let game = instance.game_dir();
    let (new_projects, conflicts) = pack_update_projects(cat, &manifest, &game, &newest, &updated.config.loader, &updated.config.minecraft);
    let old_projects: HashSet<String> = old_version.iter().flat_map(|v| v.dependencies.iter()).filter_map(|d| d.project_id.clone()).collect();
    for dep in old_projects.difference(&new_projects) { remove_project(&mut manifest, &game, dep); }
    for dep in new_projects.iter().filter(|dep| !conflicts.contains(*dep)) { remove_project(&mut manifest, &game, dep); }
    progress("updating modpack", 0, new_projects.len() as u64);
    for (i, dep) in new_projects.iter().filter(|dep| !conflicts.contains(*dep)).enumerate() {
        add(cat, paths, &updated, &mut manifest, dep, None, InstallCause::Root)?;
        progress("updating modpack", (i + 1) as u64, new_projects.len() as u64);
    }
    loop {
        let used: HashSet<String> = manifest.entries.iter().flat_map(|e| e.requires.iter().cloned()).collect();
        let Some(orphan) = manifest.entries.iter().find(|e| e.dependency && e.project_id.as_ref().is_some_and(|p| !used.contains(p))).map(|e| e.project_id.clone().expect("checked above")) else { break };
        remove_project(&mut manifest, &game, &orphan);
    }
    finish(&updated, manifest)?;
    write_pack_config(&updated, &project.hit.slug, &newest.version_number)?;
    updated.save()?;
    Ok(updated)
}

pub fn newest_stable(versions: &[LoaderVersion]) -> Option<String> {
    versions.iter().find(|v| v.stable).or(versions.first()).map(|v| v.version.clone())
}

/// Deterministic server-list statuses in demo mode. Hosts with `offline` in their name are the offline case;
/// everything else is online without a single network packet.
pub fn server_status(address: &str) -> servers::ServerStatus {
    let Ok(parsed) = ServerAddress::parse(address) else { return servers::ServerStatus::default() };
    if parsed.host.contains("offline") {
        return servers::ServerStatus::default();
    }
    let h = seed(address);
    let motds = [
        "A friendly survival community",
        "Minigames, events and weekly builds",
        "Creative plots open all weekend",
        "Hardcore chaos - bring food",
        "Small community, big farms",
    ];
    let online = 3 + (h % 97) as u32;
    servers::ServerStatus {
        online: true,
        motd: motds[(h as usize / 7) % motds.len()].into(),
        players_online: online,
        players_max: online + 20 + (h % 180) as u32,
        version: if h.is_multiple_of(3) { "1.21.1" } else { "26.3" }.into(),
        latency_ms: 18 + (h % 145) as u32,
    }
}

/// A required mod that isn't installed (and enabled): (needed by title, needed by id, missing title, missing id).
type Missing = (String, String, String, String);

/// What a real loader would refuse to start over: enabled mods whose requirements aren't installed and enabled.
fn missing_requirements(cat: &Catalog, manifest: &ContentManifest) -> Vec<Missing> {
    let present: HashSet<&str> = manifest.entries.iter().filter(|e| e.enabled).filter_map(|e| e.project_id.as_deref()).collect();
    let title = |id: &str| cat.project(id).map_or(id.to_string(), |p| p.hit.title.clone());
    let mut out = Vec::new();
    for e in manifest.entries.iter().filter(|e| e.enabled && e.kind == ContentKind::Mod) {
        for r in e.requires.iter().filter(|r| !present.contains(r.as_str())) {
            out.push((e.title.clone(), e.project_id.clone().unwrap_or_default(), title(r), r.clone()));
        }
    }
    out
}

/// Whether Mojang ships `natives-macos-arm64` libraries for this Minecraft version: first true for 1.19
/// (LWJGL 3.3.x), true for the whole year-based `26.x` series, false for the beta/alpha/april-fools naming
/// schemes. This is the *data* the demo's synthesized metadata carries; the decision about what runs on this
/// host is never made here — `crate::version_support`'s metadata-driven gate reads the synthesized libraries
/// exactly like real ones, so the demo exercises the same single mechanism as the production launch path.
fn ships_macos_arm64_natives(minecraft: &str) -> bool {
    let id = minecraft.split_whitespace().next().unwrap_or(minecraft);
    let mut numeric = id.split('.');
    let major = numeric.next().and_then(|p| p.parse::<u32>().ok());
    let minor = numeric.next().and_then(|p| p.parse::<u32>().ok()).unwrap_or(0);
    match major {
        Some(1) => minor >= 19,
        Some(n) => n >= 26,
        None => false,
    }
}

/// The vanilla version metadata the demo catalog would carry if it had full version JSONs. Synthesized to be
/// truthful about the two facts the macOS port keys on: the Java component (`java_requirement`) and the
/// native-library coverage — versions with arm64 LWJGL ship a `natives-macos-arm64` artifact, older ones only
/// the x64 legacy extraction classifiers. That is what lets the real version gate, preflight check and
/// creation refusal operate on demo instances unchanged instead of needing a demo-shaped duplicate.
pub fn vanilla_json(minecraft: &str) -> VersionJson {
    use crate::meta::Library;
    let library = |name: &str, natives: bool| Library {
        name: name.into(),
        downloads: None,
        url: None,
        sha1: None,
        size: None,
        rules: vec![],
        natives: natives.then(|| HashMap::from([("osx".to_string(), "natives-macos".to_string())])),
        extract: None,
    };
    let libraries = if ships_macos_arm64_natives(minecraft) {
        // 1.19+ / 26.x shape: LWJGL 3.3.x artifacts, the macOS ones in both arches like the real metadata.
        vec![
            library("org.lwjgl:lwjgl:3.3.3", false),
            library("org.lwjgl:lwjgl:3.3.3:natives-macos", false),
            library("org.lwjgl:lwjgl:3.3.3:natives-macos-arm64", false),
            library("org.lwjgl:lwjgl-glfw:3.3.3:natives-macos-arm64", false),
        ]
    } else {
        // Pre-1.19 shape: the legacy extraction scheme, x64-only — exactly why the gate refuses it.
        vec![
            library("org.lwjgl.lwjgl:lwjgl:2.9.1", false),
            library("org.lwjgl.lwjgl:lwjgl-platform:2.9.1", true),
        ]
    };
    VersionJson {
        id: minecraft.to_string(),
        inherits_from: None,
        kind: Some("release".into()),
        main_class: Some("ferro.demo.Game".into()),
        minecraft_arguments: None,
        arguments: None,
        libraries,
        asset_index: None,
        downloads: None,
        java_version: java_requirement(minecraft).ok(),
        logging: None,
    }
}

/// Pretends to prepare and start the game: progress events, a game log, and a hidden process that stays up for
/// a while. Like a real loader, it exits with code 1 (and a crash log naming them) when required mods are missing.
pub async fn launch(cat: &Catalog, instance: &Instance, server: Option<&ServerAddress>, progress: &ProgressFn) -> Result<Launched> {
    #[cfg(windows)]
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // The same launch gate the production path enforces in `launch::prepare`: the demo's stand-in process
    // plays the game, so it is refused for exactly the versions the real game cannot start on this host —
    // as a hard refusal (not a check), unaffected by --ignore-checks, just like production.
    crate::version_support::check_launchable(&vanilla_json(&instance.config.minecraft), &crate::rules::Env::current())?;
    let start = Instant::now();
    for (stage, total) in [("checking files", 60u64), ("libraries", 12), ("assets", 30)] {
        for done in 0..=total {
            progress(stage, done, total);
            tokio::time::sleep(Duration::from_millis(12)).await;
        }
    }
    let manifest = content::list(instance);
    let missing = missing_requirements(cat, &manifest);
    let crash = !missing.is_empty();
    let log_path = instance.log_path();
    std::fs::create_dir_all(log_path.parent().expect("log has a parent"))?;
    let mut lines = if crash { crash_log(instance, &missing, now()) } else { game_log(instance, &manifest, now()) };
    if let Some(server) = server {
        lines.insert(1, format!("[{}] [main/INFO]: Quick play multiplayer {}", clock(now(), 0), server.host_port()));
    }
    std::fs::write(&log_path, lines.join("\n") + "\n")?;
    // Windows: a hidden cmd pinging localhost. POSIX: a shell sleeping. Both stay up about 45 seconds (or exit
    // 1 quickly for the crash fixture) with no console attachment, so "game running" behaves like the real thing.
    #[cfg(windows)]
    let script = if crash { "ping -n 4 127.0.0.1 >nul & exit /b 1" } else { "ping -n 46 127.0.0.1 >nul" };
    #[cfg(unix)]
    let script = if crash { "sleep 3; exit 1" } else { "sleep 45" };
    let spawn = Instant::now();
    #[cfg(windows)]
    let mut command = Command::new("cmd");
    #[cfg(unix)]
    let mut command = Command::new("sh");
    #[cfg(windows)]
    command.args(["/d", "/c", script]);
    #[cfg(unix)]
    command.args(["-c", script]);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let child = command.spawn().context("starting the demo game process")?;
    let prepare_ms = (spawn - start).as_millis() as u64;
    Ok(Launched { child, timings: Timings { fast_path: false, prepare_ms, spawn_ms: spawn.elapsed().as_millis() as u64 }, check: None, auth_required: None })
}

// ---------------------------------------------------------------------------------------------------------------
// Demo Java runtimes and system installations

fn runtime_spec(component: &str) -> Option<(&'static str, u32, &'static str)> {
    match component {
        "java-runtime-epsilon" => Some(("25.0.1", 25, "Microsoft")),
        "java-runtime-delta" => Some(("21.0.8", 21, "Microsoft")),
        "java-runtime-gamma" => Some(("17.0.16", 17, "Microsoft")),
        "java-runtime-beta" => Some(("17.0.3", 17, "Microsoft")),
        "java-runtime-alpha" => Some(("16.0.2", 16, "Microsoft")),
        "jre-legacy" => Some(("1.8.0_202", 8, "Oracle Corporation")),
        _ => None,
    }
}

fn release_parts(id: &str) -> Option<(u32, u32, u32)> {
    let base = id.split('-').next()?;
    let mut parts = base.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().map_or(Ok(0), str::parse).ok()?;
    let patch = parts.next().map_or(Ok(0), str::parse).ok()?;
    Some((major, minor, patch))
}

fn component_for_minecraft(minecraft: &str) -> (&'static str, u32) {
    let Some((major, minor, patch)) = release_parts(minecraft) else { return ("jre-legacy", 8) };
    match (major, minor, patch) {
        (26.., _, _) => ("java-runtime-epsilon", 25),
        (1, m, p) if m > 20 || (m == 20 && p >= 5) => ("java-runtime-delta", 21),
        (1, m, _) if m >= 19 => ("java-runtime-gamma", 17),
        (1, 18, _) => ("java-runtime-beta", 17),
        (1, 17, _) => ("java-runtime-alpha", 16),
        _ => ("jre-legacy", 8),
    }
}

/// The javaVersion metadata the demo catalog would carry if it had full version JSONs.
pub fn java_requirement(minecraft: &str) -> Result<JavaVersion> {
    let (component, major) = component_for_minecraft(minecraft);
    Ok(JavaVersion { component: component.into(), major_version: major })
}

fn java_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        out.push((seed.wrapping_add(i as u64).wrapping_mul(31) % 251) as u8);
    }
    out
}

/// The OS a Java `release` file on this platform reports (`OS_NAME="Darwin"` on macOS) and its arch —
/// the port is arm64-only, so the demo's macOS JDKs are all aarch64.
fn release_os() -> (&'static str, &'static str) {
    if cfg!(windows) { ("Windows", "x86_64") } else if cfg!(target_os = "macos") { ("Darwin", "aarch64") } else { ("Linux", "amd64") }
}

fn write_release(home: &Path, version: &str, vendor: &str) -> Result<()> {
    let (os, arch) = release_os();
    std::fs::create_dir_all(home)?;
    std::fs::write(home.join("release"), format!("JAVA_VERSION=\"{version}\"\nIMPLEMENTOR=\"{vendor}\"\nOS_ARCH=\"{arch}\"\nOS_NAME=\"{os}\"\n"))?;
    Ok(())
}

/// The java executables of a fake installation, in this platform's shape: on Windows the `java.exe`/`javaw.exe`
/// pair as inert bytes, elsewhere a single `bin/java` — a *working* shell script, because POSIX custom-java
/// validation probes the binary (`java -version`), so a demo install must actually run to be pickable.
fn write_demo_java_exes(home: &Path, version: &str) -> Result<()> {
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin)?;
    #[cfg(windows)]
    {
        let _ = version;
        std::fs::write(bin.join("java.exe"), b"ferro demo java\r\n")?;
        std::fs::write(bin.join("javaw.exe"), b"ferro demo javaw\r\n")?;
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = format!("#!/bin/sh\nif [ \"$1\" = \"-version\" ]; then echo 'openjdk version \"{version}\" ferro-demo' 1>&2; exit 0; fi\nexit 0\n");
        std::fs::write(bin.join("java"), script)?;
        std::fs::set_permissions(bin.join("java"), std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

fn write_demo_runtime(paths: &Paths, component: &str) -> Result<()> {
    let Some((version, _major, vendor)) = runtime_spec(component) else { bail!("no demo runtime `{component}`") };
    let dir = paths.runtimes().join(component);
    // Runtime files live in the platform's runtime home — on macOS that is inside jre.bundle/Contents/Home,
    // which the real extraction layout shares, so every path consumer sees a truthful tree.
    let home = crate::java::runtime_home(&dir);
    write_release(&home, version, vendor)?;
    write_demo_java_exes(&home, version)?;
    let h = seed(component);
    let modules = 1_100_000 + (h % 1_400_000) as usize;
    std::fs::create_dir_all(home.join("lib"))?;
    std::fs::write(home.join("lib").join("modules"), java_bytes(h, modules))?;
    std::fs::write(home.join("lib").join("jvm.cfg"), "-server KNOWN\n")?;
    let server = crate::java::cds_dir(&home);
    std::fs::create_dir_all(&server)?;
    // Seven files per runtime either way (the cleanup test counts them): Windows pairs two executables where
    // POSIX instead ships jspawnhelper, which the real manifests mark executable.
    #[cfg(windows)]
    std::fs::write(server.join("jvm.dll"), java_bytes(h + 7, 500_000 + (h % 500_000) as usize))?;
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(server.join("libjvm.dylib"), java_bytes(h + 7, 500_000 + (h % 500_000) as usize))?;
        std::fs::write(home.join("lib").join("jspawnhelper"), java_bytes(h + 3, 30_000))?;
        std::fs::set_permissions(home.join("lib").join("jspawnhelper"), std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::write(dir.join(".ferro-manifest"), format!("demo-{component}\n"))?;
    Ok(())
}

fn write_demo_install(home: &Path, version: &str, vendor: &str) -> Result<()> {
    write_release(home, version, vendor)?;
    write_demo_java_exes(home, version)?;
    Ok(())
}

/// The runtime components the demo generates: everything Mojang offers for the platform. macOS arm64 has no
/// `jre-legacy`/`alpha`/`beta` (no Java 8 or 16 — scan §4), which is exactly why pre-1.19 Minecraft is refused
/// there, so generating them would fake a runtime that can never exist.
fn demo_components() -> &'static [&'static str] {
    if cfg!(windows) {
        &["java-runtime-epsilon", "java-runtime-delta", "java-runtime-gamma", "java-runtime-beta", "java-runtime-alpha", "jre-legacy"]
    } else {
        &["java-runtime-epsilon", "java-runtime-delta", "java-runtime-gamma"]
    }
}

fn generate_java(paths: &Paths) -> Result<()> {
    for component in demo_components() {
        write_demo_runtime(paths, component)?;
    }
    // The same installs `java_detection_input` points at, in the layout each platform's real JDKs use.
    #[cfg(windows)]
    generate_windows_java_installs(paths)?;
    #[cfg(not(windows))]
    generate_macos_java_installs(paths)?;
    Ok(())
}

/// Windows fixtures: a JAVA_HOME JDK, one on PATH, two registry vendors and one in Program Files — mirroring
/// the sources `system_detection_input` reads on Windows.
#[cfg(windows)]
fn generate_windows_java_installs(paths: &Paths) -> Result<()> {
    let base = paths.root.join("demo").join("system-java");
    write_demo_install(&base.join("java-home").join("microsoft-jdk-25"), "25.0.1", "Microsoft")?;
    write_demo_install(&base.join("path").join("azul-zulu-21"), "21.0.9", "Azul Systems, Inc.")?;
    write_demo_install(&base.join("registry").join("eclipse-adoptium").join("jdk-17"), "17.0.13", "Eclipse Adoptium")?;
    write_demo_install(&base.join("registry").join("oracle").join("jdk-11"), "11.0.29", "Oracle JavaSoft")?;
    write_demo_install(&base.join("program-files").join("BellSoft").join("LibericaJDK-8"), "1.8.0_482", "BellSoft")?;
    Ok(())
}

/// macOS fixtures: JAVA_HOME and PATH are plain homes, but everything else lives in `*.jdk/Contents/Home`
/// bundles where the real system scan looks — the machine's `/Library/Java/JavaVirtualMachines`, the user's
/// own, and Homebrew's `Cellar/openjdk/<version>/libexec`. (Oracle ships no arm64 macOS JDK 11 — Corretto 11
/// plays the Java 11 role instead; Zulu 8 is the realistic arm64 Java 8.)
#[cfg(not(windows))]
fn generate_macos_java_installs(paths: &Paths) -> Result<()> {
    let base = paths.root.join("demo").join("system-java");
    let bundle = |under: PathBuf| under.join("Contents").join("Home");
    write_demo_install(&base.join("java-home").join("microsoft-jdk-25"), "25.0.1", "Microsoft")?;
    write_demo_install(&base.join("path").join("azul-zulu-21"), "21.0.9", "Azul Systems, Inc.")?;
    write_demo_install(&bundle(base.join("library-jvms").join("temurin-17.jdk")), "17.0.13", "Eclipse Adoptium")?;
    write_demo_install(&bundle(base.join("library-jvms").join("zulu-8.jdk")), "1.8.0_482", "Azul Systems, Inc.")?;
    write_demo_install(&bundle(base.join("user-jvms").join("amazon-corretto-11.jdk")), "11.0.29", "Amazon.com Inc.")?;
    write_demo_install(&bundle(base.join("homebrew").join("libexec").join("openjdk.jdk")), "23.0.2", "Homebrew")?;
    Ok(())
}

/// Candidates inside the demo root, arranged exactly like the machine sources detection reads on a real root:
/// the demo root never scans the host's real Java folders, only these.
pub fn java_detection_input(paths: &Paths) -> DetectionInput {
    let base = paths.root.join("demo").join("system-java");
    #[cfg(windows)]
    {
        DetectionInput {
            java_home: Some(base.join("java-home").join("microsoft-jdk-25")),
            path_entries: vec![base.join("path").join("azul-zulu-21").join("bin")],
            registry_homes: vec![
                (base.join("registry").join("eclipse-adoptium").join("jdk-17"), "Eclipse Adoptium".into()),
                (base.join("registry").join("oracle").join("jdk-11"), "Oracle JavaSoft".into()),
            ],
            jvm_roots: vec![],
            sourced_homes: vec![],
            common_roots: vec![base.join("program-files").join("BellSoft")],
            explicit: vec![],
        }
    }
    #[cfg(not(windows))]
    {
        DetectionInput {
            java_home: Some(base.join("java-home").join("microsoft-jdk-25")),
            path_entries: vec![base.join("path").join("azul-zulu-21").join("bin")],
            registry_homes: vec![],
            jvm_roots: vec![
                (base.join("library-jvms"), "JavaVirtualMachines".into()),
                (base.join("user-jvms"), "JavaVirtualMachines".into()),
                (base.join("homebrew").join("libexec"), "Homebrew".into()),
            ],
            // `/usr/libexec/java_home -V` reports registered JVMs as already-resolved homes in production;
            // the demo models it with the same installs spelled differently, so canonicalizing dedup is
            // what collapses each pair into one install.
            sourced_homes: vec![
                (base.join("library-jvms").join("temurin-17.jdk").join("Contents").join("Home"), "java_home".into()),
                (base.join("user-jvms").join("amazon-corretto-11.jdk").join("Contents").join("Home"), "java_home".into()),
            ],
            common_roots: vec![],
            explicit: vec![],
        }
    }
}


/// Demo repair is deterministic regeneration: missing files return and changed bytes are overwritten.
pub fn repair_runtime(paths: &Paths, component: &str, progress: &ProgressFn) -> Result<()> {
    progress("java", 0, 1);
    write_demo_runtime(paths, component)?;
    progress("java", 1, 1);
    Ok(())
}

fn write_launch_plan(paths: &Paths, instance: &Instance) -> Result<()> {
    let requirement = java_requirement(&instance.config.minecraft)?;
    let java = instance
        .config
        .java
        .path
        .clone()
        .unwrap_or_else(|| crate::java::runtime_exe(&paths.runtimes().join(&requirement.component)));
    let plan = LaunchPlan {
        key: crate::launch::plan_key(instance),
        java: java.clone(),
        java_major: requirement.major_version,
        main_class: "ferro.demo.Game".into(),
        jvm_args: vec![],
        game_args: vec![],
        quick_play_multiplayer: true,
        natives: vec![],
        check: vec![FileCheck { path: java, size: None }],
    };
    write_json(&instance.plan_path(), &plan)
}

// ---------------------------------------------------------------------------------------------------------------
// Generation

pub struct Summary {
    pub root: PathBuf,
    pub instances: usize,
    pub projects: usize,
    pub accounts: usize,
}

/// Writes a fresh demo root at `root`. An existing folder is only replaced when it carries the demo marker and
/// `force` is set, so this can never wipe real data.
pub fn generate(root: &Path, force: bool) -> Result<Summary> {
    let root = std::path::absolute(root)?;
    if root.exists() && std::fs::read_dir(&root)?.next().is_some() {
        if !root.join(MARKER).exists() {
            bail!("{} isn't empty and isn't a demo folder; refusing to touch it", root.display());
        }
        if !force {
            bail!("{} already has demo data; pass --force to regenerate it", root.display());
        }
        std::fs::remove_dir_all(&root).with_context(|| format!("removing {} (is the launcher still using it?)", root.display()))?;
    }
    std::fs::create_dir_all(&root)?;
    std::fs::write(root.join(MARKER), "Generated by `ferro demo`. Safe to delete or regenerate.\n")?;
    let paths = Paths { root: root.clone() };
    generate_java(&paths)?;

    let cat = build_catalog();
    write_json(&catalog_path(&paths), &cat)?;
    for p in &cat.projects {
        if let Some(url) = &p.hit.icon_url {
            cache_icon(&paths, url, &icon_png(seed(&p.hit.slug), 96))?;
        }
    }

    let config = Config { demo: true, on_launch: OnLaunch::KeepOpen, ..Config::default() };
    let config_text = toml::to_string_pretty(&config)?;
    crate::fs::write_atomic(&paths.config(), config_text.as_bytes())?;

    let names = ["DemoPlayer", "Alex_Builds", "x", "Sixteen_Chars_16"];
    let accounts: Vec<auth::Account> = names.iter().map(|n| auth::offline(n)).collect();
    let store = AccountStore { default: Some(accounts[0].uuid.clone()), accounts };
    store.save(&paths)?;

    generate_curseforge_files(&paths, &cat)?;
    let instances = generate_instances(&paths, &cat)?;
    generate_import_sources(&paths, &cat)?;
    generate_skins(&paths, &store.accounts)?;
    generate_themes(&paths)?;
    generate_cleanup_debris(&paths)?;
    // The fake-install/update-release fixtures model the Windows distribution (loose exes, uninstall.exe,
    // `*-windows-x64.zip`). Launcher self-update is deferred on macOS and the eventual `.app`-zip shape isn't
    // implemented anywhere yet, so generating Windows-shaped fixtures there would make the demo lie: a macOS
    // demo root shows updates as unavailable/deferred instead.
    #[cfg(windows)]
    generate_launcher_update(&paths)?;
    Ok(Summary { root, instances, projects: cat.projects.len(), accounts: names.len() })
}

/// The blocked project's files (what a browser would download from CurseForge), an empty demo Downloads folder for
/// them, and a CurseForge modpack zip to import.
fn generate_curseforge_files(paths: &Paths, cat: &Catalog) -> Result<()> {
    let blocked = cat.project(BLOCKED_SLUG)?;
    let dir = blocked_source_dir(paths);
    std::fs::create_dir_all(&dir)?;
    for v in &blocked.versions {
        let file = v.primary_file().context("blocked demo version has no file")?;
        std::fs::write(dir.join(&file.filename), fake_file(&blocked.hit.slug, &v.version_number, &blocked.hit.project_type))?;
    }
    std::fs::create_dir_all(downloads_dir(paths))?;
    // A copy staged by an install that never finished (the process died while waiting): the next start removes it.
    let staging = blocked::staging_dir(paths);
    std::fs::create_dir_all(&staging)?;
    std::fs::write(staging.join(DEMO_STALE_STAGED), b"left over by an install that never finished")?;
    write_lines(&dir.join("README.txt"), &[
        "Demo mode stands in for CurseForge's download page here.".into(),
        "Copy the file ferro asks for into ../downloads to \"download\" it.".into(),
    ])?;

    // A CurseForge pack zip (manifest.json + overrides) built from the newest Cobble Quest release.
    let pack = cat.project("cobble-quest")?;
    let version = pick(&pack.versions.iter().collect::<Vec<_>>()).context("demo pack has no versions")?;
    let minecraft = version.game_versions.first().context("demo pack has no Minecraft version")?;
    let fabric = newest_stable(&cat.loader_versions(LoaderKind::Fabric, minecraft)).context("demo loader")?;
    let loader = Loader::Fabric { version: fabric.clone() };
    let mut files = Vec::new();
    for m in pack_mods(cat, version, &loader, minecraft) {
        let p = cat.project(&m)?;
        let v = choose_version(p, ContentKind::Mod, &loader, minecraft, None)?;
        files.push(json!({"projectID": curseforge::numeric_id(&p.hit.project_id)?, "fileID": curseforge::numeric_id(&v.id)?, "required": true}));
    }
    let manifest = json!({
        "minecraft": {"version": minecraft, "modLoaders": [{"id": format!("fabric-{fabric}"), "primary": true}]},
        "manifestType": "minecraftModpack",
        "manifestVersion": 1,
        "name": "Cobble Quest (zip)",
        "version": version.version_number,
        "author": pack.hit.author,
        "files": files,
        "overrides": "overrides"
    });
    let mut zip = zip::ZipWriter::new(std::fs::File::create(paths.root.join("demo").join("cobble-quest-curseforge.zip"))?);
    let options = zip::write::SimpleFileOptions::default();
    {
        use std::io::Write;
        zip.start_file("manifest.json", options)?;
        zip.write_all(serde_json::to_string_pretty(&manifest)?.as_bytes())?;
        zip.start_file("overrides/config/cobble-quest.toml", options)?;
        zip.write_all(b"pack = \"cobble-quest\"\n")?;
        zip.start_file("overrides/options.txt", options)?;
        zip.write_all(b"renderDistance:10\n")?;
    }
    zip.finish()?;
    Ok(())
}

/// The newest catalog file for a project, written with the exact bytes the catalog hashes. Imported demo content
/// therefore gets hash-matched offline just like content downloaded by ferro.
fn write_catalog_content(cat: &Catalog, folder: &Path, slug: &str, minecraft: &str, loaders: &[&str]) -> Result<()> {
    let project = cat.project(slug)?;
    let version = pick(&compatible(project, loaders, Some(minecraft))).or_else(|| project.versions.first()).context("demo catalog content has no versions")?;
    let file = version.primary_file().context("demo catalog version has no file")?;
    std::fs::create_dir_all(folder)?;
    std::fs::write(folder.join(&file.filename), fake_file(&project.hit.slug, &version.version_number, &project.hit.project_type))?;
    Ok(())
}

fn demo_game_bits(game: &Path) -> Result<()> {
    write_lines(&game.join("options.txt"), &["fov:80".into(), "fullscreen:false".into()])?;
    write_lines(&game.join("servers.dat"), &["demo server list placeholder".into()])?;
    write_lines(&game.join("saves").join("Imported World").join("level.dat"), &["demo world data".into()])?;
    write_bytes(&game.join("screenshots").join("base.png"), &icon_png(1234, 320))?;
    write_lines(&game.join("config").join("imported.toml"), &["imported = true".into()])?;
    Ok(())
}

fn demo_junction(link: &Path, target: &Path) -> Result<()> {
    std::fs::create_dir_all(target)?;
    demo_junction_at(link, target)
}

#[cfg(windows)]
fn demo_junction_at(link: &Path, target: &Path) -> Result<()> {
    // `cmd` treats forward slashes in these arguments as switches, so normalize the paths before handing them over.
    let link = link.to_string_lossy().replace('/', "\\");
    let target = target.to_string_lossy().replace('/', "\\");
    let output = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&target).output()?;
    if !output.status.success() {
        anyhow::bail!("couldn't create demo junction {}: {}", link, String::from_utf8_lossy(&output.stderr));
    }
    Ok(())
}

/// POSIX has no junctions; the import machinery's reparse-point detection treats symlinks as the same class of
/// indirection, so a symlink exercises the same scan paths.
#[cfg(unix)]
fn demo_junction_at(link: &Path, target: &Path) -> Result<()> {
    std::os::unix::fs::symlink(target, link).with_context(|| format!("creating demo link {}", link.display()))
}

fn write_demo_prism_metadata(instance: &Path, name: &str) -> Result<()> {
    write_lines(&instance.join("instance.cfg"), &[format!("name={name}")])?;
    write_lines(&instance.join("mmc-pack.json"), &[serde_json::to_string_pretty(&json!({
        "components": [{"uid":"net.minecraft","version":"1.21.1"}]
    }))?])?;
    Ok(())
}

/// Fake installations of other launchers inside the demo root. Import detection uses these paths only when
/// `demo = true`, so demo mode never reads real `%APPDATA%` launchers.
fn generate_import_sources(paths: &Paths, cat: &Catalog) -> Result<()> {
    let base = paths.root.join("import-sources");

    // Prism Launcher / MultiMC layout.
    write_lines(&base.join("prism/prismlauncher.cfg"), &["[General]".into()])?;
    let prism = base.join("prism/instances/Prism Import");
    let game = prism.join(".minecraft");
    std::fs::create_dir_all(&game)?;
    write_lines(&prism.join("instance.cfg"), &[
        "[General]".into(),
        "name=Prism Import".into(),
        "OverrideMemory=true".into(),
        "MinMemAlloc=1024".into(),
        "MaxMemAlloc=6144".into(),
        "OverrideJavaArgs=true".into(),
        "JvmArgs=-XX:+UseZGC -Ddemo=true".into(),
        "OverrideWindow=true".into(),
        "MinecraftWinWidth=1280".into(),
        "MinecraftWinHeight=720".into(),
    ])?;
    write_lines(&prism.join("mmc-pack.json"), &[serde_json::to_string_pretty(&json!({
        "components": [
            {"uid":"net.minecraft","version":"1.21.1"},
            {"uid":"net.fabricmc.fabric-loader","version":"0.20.1"}
        ]
    }))?])?;
    demo_game_bits(&game)?;
    write_catalog_content(cat, &game.join("mods"), "swiftlight", "1.21.1", &["fabric"])?;
    write_catalog_content(cat, &game.join("resourcepacks"), "faithful-remix-32x", "1.21.1", &["minecraft"])?;
    write_catalog_content(cat, &game.join("shaderpacks"), "solar-shaders", "1.21.1", &[])?;
    write_bytes(&prism.join("icon.png"), &icon_png(42, 64))?;

    // One external link exercises the opt-in row without crowding the dialog.
    let one = base.join("prism/instances/Prism One Link");
    let game = one.join(".minecraft");
    std::fs::create_dir_all(&game)?;
    write_demo_prism_metadata(&one, "Prism One Link")?;
    demo_junction(&game.join("screenshots"), &base.join("shared-one/screenshots"))?;
    demo_game_bits(&game)?;

    // Three external links exercise scrolling and make sure the two checkboxes cannot overlap.
    let many = base.join("prism/instances/Prism Three Links");
    let game = many.join(".minecraft");
    std::fs::create_dir_all(&game)?;
    write_demo_prism_metadata(&many, "Prism Three Links")?;
    for folder in ["saves", "screenshots", "config"] {
        demo_junction(&game.join(folder), &base.join("shared-three").join(folder))?;
    }
    demo_game_bits(&game)?;

    // CurseForge stores metadata beside the game folders in the instance root.
    let cf = base.join("curseforge/minecraft/Instances/CurseForge Import");
    std::fs::create_dir_all(&cf)?;
    write_bytes(&cf.join("icon.png"), &icon_png(55, 64))?;
    // The app records the CurseForge project and file behind each mod; import links the mod to that project.
    let anvil = cat.project(CF_LIBRARY)?;
    let anvil_version = pick(&compatible(anvil, &["forge"], Some("1.20.1"))).context("demo library has no 1.20.1 forge version")?;
    let anvil_file = anvil_version.primary_file().context("demo library version has no file")?;
    write_catalog_content(cat, &cf.join("mods"), CF_LIBRARY, "1.20.1", &["forge"])?;
    write_lines(&cf.join("minecraftinstance.json"), &[serde_json::to_string_pretty(&json!({
        "name": "CurseForge Import",
        "gameVersion": "1.20.1",
        "profileImagePath": "icon.png",
        "baseModLoader": {"name": "forge-47.4.28"},
        "isMemoryOverride": true,
        "allocatedMemory": 8192,
        "javaArgsOverride": "-XX:+UseG1GC -Dcf=demo",
        "installedAddons": [{
            "addonID": curseforge::numeric_id(&anvil.hit.project_id)?,
            "name": anvil.hit.title,
            "installedFile": {"id": curseforge::numeric_id(&anvil_version.id)?, "fileName": anvil_file.filename, "displayName": anvil_version.version_number}
        }]
    }))?])?;
    demo_game_bits(&cf)?;
    write_catalog_content(cat, &cf.join("mods"), "loom-api", "1.20.1", &["forge"])?;
    write_catalog_content(cat, &cf.join("mods"), "hopper-tuner", "1.20.1", &["forge"])?;
    write_catalog_content(cat, &cf.join("resourcepacks"), "soft-vanilla", "1.20.1", &["minecraft"])?;

    // The official launcher: only profiles with a custom gameDir are importable.
    let official_root = base.join("official/.minecraft");
    let official_game = official_root.join("profiles/Official Import");
    std::fs::create_dir_all(&official_game)?;
    demo_game_bits(&official_game)?;
    write_catalog_content(cat, &official_game.join("mods"), "pocket-map", "1.21.1", &["fabric"])?;
    let version_id = "fabric-loader-0.20.1-1.21.1";
    write_lines(&official_root.join("versions").join(version_id).join(format!("{version_id}.json")), &[serde_json::to_string_pretty(&json!({
        "id": version_id,
        "inheritsFrom": "1.21.1",
        "type": "release"
    }))?])?;
    let icon = {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(icon_png(77, 64))
    };
    // Outside import-sources but inside the demo data root, so the ferro-root safety policy refuses it. Importing
    // this profile exercises the settings-only path without ever touching a real launcher folder.
    let refused_game = paths.root.join("official-refused-game");
    std::fs::create_dir_all(&refused_game)?;
    write_lines(&refused_game.join("do-not-copy.txt"), &["this folder must stay out of imports".into()])?;
    write_lines(&official_root.join("launcher_profiles.json"), &[serde_json::to_string_pretty(&json!({
        "profiles": {
            "official-demo": {
                "name": "Official Import",
                "type": "custom",
                "lastVersionId": version_id,
                "gameDir": official_game.to_string_lossy(),
                "javaArgs": "-XX:+UseZGC",
                "resolution": {"width": 1600, "height": 900},
                "icon": format!("data:image/png;base64,{icon}")
            },
            "official-refused": {
                "name": "Official Refused Import",
                "type": "custom",
                "lastVersionId": version_id,
                "gameDir": refused_game.to_string_lossy(),
                "javaArgs": "-XX:+UseZGC -Drefused=demo",
                "resolution": {"width": 1280, "height": 720}
            },
            "not-importable": {
                "name": "Default profile",
                "lastVersionId": "1.21.1"
            }
        }
    }))?])?;

    // Older Modrinth App profile.json layout (newer app installs use app.db and are intentionally not guessed).
    let modrinth = base.join("modrinth/profiles/Modrinth Import");
    std::fs::create_dir_all(&modrinth)?;
    demo_game_bits(&modrinth)?;
    write_catalog_content(cat, &modrinth.join("mods"), "tidy-inventory", "1.21.1", &["quilt", "fabric"])?;
    write_lines(&modrinth.join("profile.json"), &[serde_json::to_string_pretty(&json!({
        "install_stage": "installed",
        "metadata": {
            "name": "Modrinth Import",
            "game_version": "1.21.1",
            "loader": "quilt",
            "loader_version": {"id": "0.30.2"}
        },
        "memory": {"maximum": 5120},
        "java": {"extra_arguments": ["-XX:+UseZGC", "-Dmodrinth=demo"]},
        "resolution": [1366, 768]
    }))?])?;
    write_bytes(&modrinth.join("icon.png"), &icon_png(99, 64))?;
    Ok(())
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn seed(s: &str) -> u64 {
    // FNV-1a, so the same name always gives the same "random" choices.
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

fn slugify(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() { format!("project-{:x}", seed(title) % 0xffff) } else { out }
}

fn fake_file(slug: &str, version: &str, project_type: &str) -> Vec<u8> {
    // Real launchers store archives, and import detection inspects archive metadata. Keep the bytes deterministic.
    let mut cursor = Cursor::new(Vec::new());
    {
        use std::io::Write;
        let mut zip = zip::ZipWriter::new(&mut cursor);
        let options = zip::write::SimpleFileOptions::default();
        let marker = format!("ferro demo file\nproject: {slug}\nversion: {version}\n");
        match project_type {
            "mod" => {
                zip.start_file("fabric.mod.json", options).unwrap();
                let (id, depends) = fake_mod_meta(slug);
                zip.write_all(format!("{{\"id\":\"{id}\",\"version\":\"{version}\"{}}}", depends.unwrap_or_default()).as_bytes()).unwrap();
                zip.start_file("META-INF/mods.toml", options).unwrap();
                zip.write_all(marker.as_bytes()).unwrap();
            }
            "shader" => {
                zip.start_file("shaders/demo.txt", options).unwrap();
                zip.write_all(marker.as_bytes()).unwrap();
            }
            "resourcepack" => {
                zip.start_file("pack.mcmeta", options).unwrap();
                zip.write_all(br#"{"pack":{"pack_format":15,"description":"ferro demo pack"}}"#).unwrap();
                zip.start_file("assets/demo.txt", options).unwrap();
                zip.write_all(marker.as_bytes()).unwrap();
            }
            _ => {
                zip.start_file("demo.txt", options).unwrap();
                zip.write_all(marker.as_bytes()).unwrap();
            }
        }
        zip.finish().unwrap();
    }
    cursor.into_inner()
}
fn sha1_hex(bytes: &[u8]) -> String {
    hex::encode(Sha1::digest(bytes))
}

struct Spec {
    title: String,
    project_type: &'static str,
    description: String,
    requires: Vec<String>,
}

const AUTHORS: [&str; 14] = [
    "moddev42", "ferriswheel", "cobblecraft", "Lumen", "pixelpine", "quietfox", "Ana_Builds", "redstoneRay", "greyhaven", "TheOakTeam",
    "mint", "Kestrel Studios", "voxelvera", "an-author-with-a-really-long-handle-for-testing",
];

const MODS: [(&str, &str); 44] = [
    ("Swiftlight", "A rendering engine replacement that makes chunk rendering several times faster."),
    ("Ferrite Render", "Memory and rendering optimisations for low-end machines."),
    ("Calm Chunks", "Smoother chunk loading with fewer stutters when you fly fast."),
    ("Better Sprint", "Toggle sprint, sprint while eating, and a configurable sprint key."),
    ("Quiet Nights", "Tones down cave noises and ambient sounds at night."),
    ("Hopper Tuner", "Faster, cheaper hoppers for big storage systems."),
    ("Clear Skies", "Removes the horizon fog line and cleans up the sky renderer."),
    ("Pocket Map", "A light minimap with waypoints and death markers."),
    ("Tidy Inventory", "Sort chests and your inventory with a middle click."),
    ("Mob Nameplates", "Health bars and names above mobs."),
    ("Starlit Sky", "Prettier stars, constellations and a moon with phases."),
    ("Deep Caves Expanded", "Larger, deeper cave systems with new underground biomes."),
    ("Crop Rotation", "Right-click to harvest and replant crops."),
    ("Smooth Zoom", "A spyglass-style zoom key with smooth scrolling."),
    ("Item Tooltips+", "Durability, food values and enchantment descriptions in tooltips."),
    ("Sound Physics Lite", "Simple echo and muffling depending on the space around you."),
    ("Redstone Lens", "Shows signal strength and update order on redstone dust."),
    ("Fast Leaves", "Culls hidden leaf faces for a big frame-rate boost in forests."),
    ("Lazy Entities", "Ticks far-away entities less often."),
    ("Biome Compass", "A compass that points to the nearest biome you pick."),
    ("Villager Ledger", "Remembers every villager's trades."),
    ("Chat Heads Mini", "Player heads next to chat messages."),
    ("Armor HUD", "Your armour and its durability on screen."),
    ("Waystones Lite", "Craftable waystones to teleport between."),
    ("Copper Age", "More copper blocks, tools and oxidisation."),
    ("Cozy Furniture", "Chairs, tables, lamps and shelves."),
    ("Fishing Tales", "Dozens of new fish and a fishing journal."),
    ("Torch Hit", "Set mobs on fire by hitting them with a torch in your off hand."),
    ("Better Signs", "Edit signs after placing them and copy their text."),
    ("Clean F3", "A tidier debug screen you can configure."),
    ("Elytra Trails", "Cosmetic particle trails while gliding."),
    ("Ore Glow", "Ores faintly glow in the dark."),
    ("Recipe Book Plus", "Search and favourites for the recipe book."),
    ("Snowy Pines", "Snow-covered spruce forests and frozen lakes."),
    ("Ambient Birds", "Birds that fly around forests and plains."),
    ("Packet Saver", "Reduces network traffic on servers."),
    ("Mod List Menu", "Adds a list of installed mods to the title screen."),
    ("Server Pinger", "Pings servers in the background so the list loads instantly."),
    ("Durability Alert", "Warns you before a tool breaks."),
    ("Coordinates HUD", "Coordinates, direction and biome in a corner of the screen."),
    ("Light Overlay", "Shows where mobs can spawn."),
    ("Bundle Preview", "Hover a bundle to see what's inside."),
    ("Shulker Peek", "Shows the contents of shulker boxes in tooltips."),
    ("Horse Stats", "Speed, jump height and health of horses at a glance."),
];

const PREFIXES: [&str; 10] = ["Tiny", "Better", "Smooth", "Lazy", "Quick", "Clear", "Cozy", "Deep", "Bright", "Silent"];
const NOUNS: [&str; 15] = ["Chests", "Lanterns", "Bees", "Rails", "Maps", "Boats", "Doors", "Clouds", "Fog", "Particles", "Beds", "Farms", "Rivers", "Bridges", "Ladders"];

const PACKS: [(&str, &str); 14] = [
    ("Faithful Remix 32x", "The vanilla look at twice the resolution."),
    ("Soft Vanilla", "Gentler colours for every block."),
    ("Dark UI", "Dark menus, inventories and tooltips."),
    ("Clear Glass", "Connected, borderless glass."),
    ("Low Fire", "Lowers the fire overlay so you can see."),
    ("Fresh Animations Lite", "Livelier mob animations."),
    ("Better Leaves Pack", "Bushy leaves for every tree type."),
    ("Crisp Fonts", "A sharper font for high-DPI screens."),
    ("Short Swords", "Smaller held items."),
    ("Quiet Menus", "Removes menu button click sounds."),
    ("Pastel Ores", "Colour-coded ores that are easy to spot."),
    ("Retro 8x", "Everything at 8x8."),
    ("Night Mode", "Darker nights with brighter torches."),
    ("Vanilla Tweaks Bundle", "A curated set of small fixes to vanilla textures."),
];

const SHADERS: [(&str, &str); 9] = [
    ("Solar Shaders", "Realistic light, soft shadows and volumetric clouds."),
    ("Mellow", "Warm, soft lighting that runs on laptops."),
    ("Prism Lite", "Waving plants, water reflections and a light performance cost."),
    ("Nocturne", "Moody nights and fog."),
    ("Crystal Water", "Only changes water, nothing else."),
    ("Toon Ink", "Cel-shaded outlines."),
    ("Dawn", "Long golden hours."),
    ("Potato Shaders", "Barely any cost; just nicer shadows."),
    ("Overcast", "Grey skies and rain."),
];

const MODPACKS: [(&str, &str); 9] = [
    ("Skyblock Remastered", "Start on an island in the sky with quests and a custom progression."),
    ("Optimised Vanilla", "Vanilla, but faster: performance mods only."),
    ("Cozy Village Life", "Farming, furniture and friendly villagers."),
    ("Deep Dark Expedition", "Cave exploration with new biomes and bosses."),
    ("Redstone Lab", "Tools for redstone engineers."),
    ("Pocket Adventures", "A small pack for adventuring with friends."),
    ("Speedrun Kit", "Practice tools for speedrunners."),
    ("Builder's Toolbox", "Building helpers and decoration blocks."),
    ("Kitchen Sink", "Everything at once, for testing big packs."),
];

fn specs() -> Vec<Spec> {
    let mut out = Vec::new();
    let lib = |title: &str, description: &str| Spec { title: title.into(), project_type: "mod", description: description.into(), requires: vec![] };
    out.push(lib("Loom API", "Core library most mods need."));
    out.push(lib("Config Screens", "Settings screens for other mods."));
    out.push(lib("Kotlin for Loom", "Lets mods written in Kotlin run."));
    for (i, (title, description)) in MODS.iter().enumerate() {
        let mut requires = vec!["loom-api".to_string()];
        if i % 3 == 0 {
            requires.push("config-screens".into());
        }
        if i % 11 == 5 {
            requires.push("kotlin-for-loom".into());
        }
        out.push(Spec { title: (*title).into(), project_type: "mod", description: (*description).into(), requires });
    }
    for p in PREFIXES {
        for n in NOUNS {
            out.push(Spec {
                title: format!("{p} {n}"),
                project_type: "mod",
                description: format!("{} {} for anyone who wants their {} a little {}.", p, n.to_lowercase(), n.to_lowercase(), p.to_lowercase()),
                requires: vec!["loom-api".into()],
            });
        }
    }
    // Worst cases for layout: a very long title and description, a one-letter title, non-ASCII, no description.
    out.push(Spec {
        title: "An Extraordinarily Long Mod Name That Definitely Will Not Fit On A Single Card Line".into(),
        project_type: "mod",
        description: "This description goes on and on so that every place it's shown has to wrap or cut it: it mentions performance, rendering, chunk loading, entity culling, memory use, the title screen, configuration files and more besides, and still keeps going well past two lines.".into(),
        requires: vec!["loom-api".into()],
    });
    out.push(Spec { title: "X".into(), project_type: "mod", description: "A one-letter mod.".into(), requires: vec![] });
    out.push(Spec { title: "Überwelt Ünïcode ✨".into(), project_type: "mod", description: "Accents, umlauts and an emoji in the name.".into(), requires: vec![] });
    out.push(Spec { title: "No Description".into(), project_type: "mod", description: String::new(), requires: vec![] });
    for (t, d) in PACKS {
        out.push(Spec { title: t.into(), project_type: "resourcepack", description: d.into(), requires: vec![] });
    }
    for (t, d) in SHADERS {
        out.push(Spec { title: t.into(), project_type: "shader", description: d.into(), requires: vec![] });
    }
    let mod_slugs: Vec<String> = out.iter().filter(|s| s.project_type == "mod").map(|s| slugify(&s.title)).collect();
    for (i, (t, d)) in MODPACKS.iter().enumerate() {
        let count = if *t == "Kitchen Sink" { 90 } else { 8 + (seed(t) % 18) as usize };
        let start = (seed(t) as usize) % mod_slugs.len();
        let mut requires: Vec<String> = (0..count).map(|k| mod_slugs[(start + k * 7 + i) % mod_slugs.len()].clone()).collect::<HashSet<_>>().into_iter().collect();
        requires.sort();
        out.push(Spec { title: (*t).into(), project_type: "modpack", description: (*d).into(), requires });
    }
    out
}

/// The demo's CurseForge-only project with downloads disabled: installing it asks for a manual download.
pub const BLOCKED_SLUG: &str = "hand-delivered";
/// A leftover in `staging/blocked` that startup cleanup removes.
pub const DEMO_STALE_STAGED: &str = "cf_demo-stale";
/// CurseForge's library (most demo CurseForge mods need it).
const CF_LIBRARY: &str = "anvil-lib";
/// CurseForge's build of the demo's Modrinth Loom API: different project and bytes, same mod id (`loom_api`) inside
/// the jar. Installing it next to the Modrinth one is refused as a duplicate.
pub const CF_LOOM: &str = "loom-api-curseforge-build";
/// A CurseForge mod that depends on CurseForge's Loom API; where Modrinth's Loom API is installed, that satisfies it.
pub const CF_LOOM_BRIDGE: &str = "loom-bridge";

/// The mod id a demo jar declares (`fabric.mod.json`), and the mod ids it says it needs.
fn fake_mod_meta(slug: &str) -> (String, Option<&'static str>) {
    match slug {
        CF_LOOM => ("loom_api".into(), None),
        CF_LOOM_BRIDGE => (slug.replace('-', "_"), Some(r#","depends":{"minecraft":"*","loom_api":"*"}"#)),
        _ => (slug.replace('-', "_"), None),
    }
}

const CF_MODS: [(&str, &str); 14] = [
    ("Lantern Lights", "Hanging lanterns in every wood type, with soft flicker."),
    ("Trail Markers", "Place cairns and signposts that show up on your map."),
    ("Quarry Works", "A slow but steady automated quarry."),
    ("Glider Wings", "Craftable gliders for early-game travel."),
    ("Better Barrels", "Barrels that hold a single item type in bulk."),
    ("Night Owl HUD", "Shows the moon phase and time until morning."),
    ("Stack Counter", "Counts every item of a kind across your inventory."),
    ("Fern and Moss", "Mossy ruins and lush ferns in old forests."),
    ("Harbor Boats", "Bigger boats with chests and room for friends."),
    ("Echo Bells", "Bells that ring across the whole village."),
    ("Smelter Plus", "A furnace that smelts two stacks at once."),
    ("Hearth Stones", "Teleport home once a day."),
    ("Wanderer Maps", "Treasure maps from wandering traders."),
    ("Sky Island Gen", "Floating islands above the clouds."),
];

/// CurseForge projects for the demo catalog (ids `cf:<n>`), keyed by slug in `requires` until `build_catalog` maps them.
fn cf_specs() -> Vec<Spec> {
    let mut out = vec![
        Spec { title: "Anvil Lib".into(), project_type: "mod", description: "The shared library most CurseForge demo mods need.".into(), requires: vec![] },
        Spec {
            title: "Hand Delivered".into(),
            project_type: "mod",
            description: "Its author doesn't allow launchers to download it, so you download it in your browser.".into(),
            requires: vec![CF_LIBRARY.into()],
        },
    ];
    for (title, description) in CF_MODS {
        out.push(Spec { title: title.into(), project_type: "mod", description: description.into(), requires: vec![CF_LIBRARY.into()] });
    }
    for (title, description) in [("Weathered Stone", "Older, cracked stone textures."), ("Candlelight UI", "Warm parchment menus."), ("Mossy Bricks 16x", "Moss on every brick.")] {
        out.push(Spec { title: title.into(), project_type: "resourcepack", description: description.into(), requires: vec![] });
    }
    for (title, description) in [("Ember Glow", "Warm torchlight and glowing embers."), ("Lagoon Water", "Clear tropical water.")] {
        out.push(Spec { title: title.into(), project_type: "shader", description: description.into(), requires: vec![] });
    }
    let mods: Vec<String> = CF_MODS.iter().map(|(t, _)| slugify(t)).collect();
    let modpacks_at = out.len();
    out.push(Spec {
        title: "Forgotten Frontier".into(),
        project_type: "modpack",
        description: "A CurseForge pack whose newest version needs a file you download by hand.".into(),
        requires: mods.iter().take(9).cloned().collect(),
    });
    out.push(Spec {
        title: "Cobble Quest".into(),
        project_type: "modpack",
        description: "A small CurseForge pack for a cosy survival world.".into(),
        requires: mods.iter().skip(6).cloned().collect(),
    });
    debug_assert_eq!(out.len(), modpacks_at + 2);
    // Appended last so the other projects keep their ids.
    out.push(Spec { title: "Loom API (CurseForge build)".into(), project_type: "mod", description: "The same Loom API, uploaded to CurseForge as its own project.".into(), requires: vec![] });
    out.push(Spec { title: "Loom Bridge".into(), project_type: "mod", description: "Connects Loom machines across dimensions.".into(), requires: vec![CF_LOOM.into()] });
    out
}

/// CurseForge-style catalog entries: numeric `cf:` ids, file ids that grow with each release, fingerprints, and an
/// empty download URL for the blocked project.
fn build_cf_projects() -> Vec<CatalogProject> {
    let specs = cf_specs();
    let ids: HashMap<String, String> = specs.iter().enumerate().map(|(n, s)| (slugify(&s.title), curseforge::prefixed(310_000 + n as u32 * 7))).collect();
    let mut out = Vec::new();
    for (n, spec) in specs.iter().enumerate() {
        let slug = slugify(&spec.title);
        let h = seed(&format!("cf/{slug}"));
        let id = ids[&slug].clone();
        let extra = if slug == "forgotten-frontier" { BLOCKED_SLUG } else { CF_LIBRARY };
        let mut versions = build_versions(&slug, spec, h, extra);
        let count = versions.len();
        for (i, v) in versions.iter_mut().enumerate() {
            v.id = curseforge::prefixed(5_000_000 + n as u32 * 1000 + (count - i) as u32);
            v.project_id = id.clone();
            if spec.project_type == "modpack" {
                v.loaders = vec!["fabric".into()];
            }
            for d in &mut v.dependencies {
                d.project_id = d.project_id.as_ref().map(|slug| ids.get(slug).cloned().unwrap_or_else(|| slug.clone()));
            }
            for f in &mut v.files {
                let bytes = fake_file(&slug, &v.version_number, spec.project_type);
                f.fingerprint = Some(curseforge::fingerprint(&bytes));
                f.url = if slug == BLOCKED_SLUG { String::new() } else { format!("{HOST}/cf-files/{}", f.filename) };
            }
        }
        let hit = SearchHit {
            project_id: id,
            slug: slug.clone(),
            title: spec.title.clone(),
            description: spec.description.clone(),
            author: AUTHORS[(h % AUTHORS.len() as u64) as usize].to_string(),
            downloads: 10f64.powf(3.0 + (h % 500) as f64 / 100.0) as u64,
            project_type: spec.project_type.to_string(),
            icon_url: Some(format!("{HOST}/icons/cf-{slug}.png")),
        };
        out.push(CatalogProject { hit, versions });
    }
    out
}

fn build_catalog() -> Catalog {
    let mut projects = Vec::new();
    for spec in specs() {
        let slug = slugify(&spec.title);
        let h = seed(&slug);
        // Downloads spread over several orders of magnitude, like the real thing.
        let downloads = 10f64.powf(2.0 + (h % 650) as f64 / 100.0) as u64;
        let hit = SearchHit {
            project_id: slug.clone(),
            slug: slug.clone(),
            title: spec.title.clone(),
            description: spec.description.clone(),
            author: AUTHORS[(h % AUTHORS.len() as u64) as usize].to_string(),
            downloads,
            project_type: spec.project_type.to_string(),
            icon_url: Some(format!("{HOST}/icons/{slug}.png")),
        };
        let versions = build_versions(&slug, &spec, h, "x");
        projects.push(CatalogProject { hit, versions });
    }
    projects.extend(build_cf_projects());

    let releases = [
        "26.3", "26.2", "26.1.2", "26.1.1", "26.1", "1.21.11", "1.21.10", "1.21.8", "1.21.5", "1.21.4", "1.21.1", "1.21", "1.20.6", "1.20.4", "1.20.1",
        "1.19.4", "1.19.2", "1.18.2", "1.17.1", "1.16.5", "1.12.2", "1.8.9", "1.7.10",
    ];
    let mut minecraft = vec![entry("26.4-snapshot-2", "snapshot", 0), entry("26.4-snapshot-1", "snapshot", 6)];
    minecraft.extend(releases.iter().enumerate().map(|(i, id)| entry(id, "release", 14 + i as u64 * 40)));
    minecraft.push(entry("1.14.2 Pre-Release 4", "snapshot", 2500));
    minecraft.push(entry("3D Shareware v1.34", "snapshot", 2600));
    minecraft.push(entry("b1.7.3", "old_beta", 5000));
    let stable = |v: &str, s: bool| LoaderVersion { version: v.into(), stable: s };
    let loaders = HashMap::from([
        ("fabric".to_string(), vec![stable("0.20.2-beta.1", false), stable("0.20.1", true), stable("0.20.0", true), stable("0.19.2", true)]),
        ("quilt".to_string(), vec![stable("0.31.0-beta.2", false), stable("0.30.2", true), stable("0.30.1", true)]),
        ("neoforge".to_string(), vec![stable("21.1.300-beta", false), stable("21.1.268", true), stable("21.1.267", true), stable("21.0.167", true)]),
        ("forge".to_string(), vec![stable("47.4.29", false), stable("47.4.28", true), stable("47.4.27", true), stable("14.23.5.2864", true)]),
    ]);
    Catalog { minecraft, latest: Latest { release: "26.3".into(), snapshot: "26.4-snapshot-2".into() }, loaders, projects }
}

fn entry(id: &str, kind: &str, days_ago: u64) -> ManifestEntry {
    ManifestEntry {
        id: id.into(),
        kind: kind.into(),
        url: format!("{HOST}/versions/{}.json", crate::meta::url_path_segment(id)),
        sha1: sha1_hex(id.as_bytes()),
        release_time: date(days_ago),
    }
}

/// An ISO date `days_ago` days before 2026-12-01.
fn date(days_ago: u64) -> String {
    let base = 1_796_083_200u64; // 2026-12-01T00:00:00Z
    let t = base.saturating_sub(days_ago * DAY);
    let days = t / DAY;
    // Civil-from-days (Howard Hinnant), good for any date after 1970.
    let z = days as i64 + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{}-{m:02}-{d:02}T12:00:00Z", if m <= 2 { y + 1 } else { y })
}

/// `pack_extra` is the project a modpack's newest release adds.
fn build_versions(slug: &str, spec: &Spec, h: u64, pack_extra: &str) -> Vec<Version> {
    // Libraries run everywhere, since so much depends on them.
    let libraries = ["loom-api", "config-screens", "kotlin-for-loom", "x", CF_LIBRARY, BLOCKED_SLUG, CF_LOOM, CF_LOOM_BRIDGE];
    let (loaders, ext): (Vec<&str>, &str) = match spec.project_type {
        "resourcepack" => (vec!["minecraft"], "zip"),
        "shader" => (vec!["iris", "optifine"], "zip"),
        "modpack" if h.is_multiple_of(11) => (vec!["neoforge"], "mrpack"),
        "modpack" if h.is_multiple_of(5) => (vec!["forge"], "mrpack"),
        "modpack" => (if h.is_multiple_of(3) { vec!["quilt"] } else { vec!["fabric"] }, "mrpack"),
        _ if libraries.contains(&slug) => (vec!["fabric", "quilt", "neoforge", "forge"], "jar"),
        _ if h.is_multiple_of(11) => (vec!["neoforge", "fabric"], "jar"),
        _ if h.is_multiple_of(5) => (vec!["forge", "fabric"], "jar"),
        _ if h.is_multiple_of(7) => (vec!["quilt"], "jar"),
        _ if h.is_multiple_of(3) => (vec!["fabric", "quilt"], "jar"),
        _ => (vec!["fabric"], "jar"),
    };
    // Most projects support the newest Minecraft; a quarter stop one version short, so filters have work to do.
    let first = if h.is_multiple_of(4) && !libraries.contains(&slug) { 1 } else { 0 };
    let span = if libraries.contains(&slug) { GAME_VERSIONS.len() } else { 2 + (h % 5) as usize };
    let major = 1 + h % 4;
    let mut minor = 2 + span as u64 * 2;
    let mut versions = Vec::new();
    let mut age = h % 20;
    for (gi, gv) in GAME_VERSIONS.iter().enumerate().skip(first).take(span) {
        // The newest Minecraft version gets two releases, so instances holding the older one see an update.
        let count = if gi == first { 2 } else { 1 };
        for k in 0..count {
            let number = format!("{major}.{minor}.{}+{gv}", (h >> 8) % 5 + (count - k) as u64);
            minor -= 1;
            let filename = format!("{slug}-{number}.{ext}");
            let bytes = fake_file(slug, &number, spec.project_type);
            let version_type = if gi == first && k == 0 && h.is_multiple_of(5) { "beta" } else { "release" };
            let mut requires = spec.requires.clone();
            if spec.project_type == "modpack" {
                // The version `pick` chooses (the first release) differs from the one before it; beta or not.
                let newest_release = gi == first && k == usize::from(h.is_multiple_of(5));
                if newest_release {
                    if let Some(removed) = requires.first().cloned() {
                        requires.retain(|r| r != &removed);
                    }
                    if !requires.iter().any(|r| r == pack_extra) {
                        requires.push(pack_extra.into());
                    }
                } else {
                    requires.retain(|r| r != pack_extra);
                }
                requires.sort();
            }
            versions.push(Version {
                id: format!("{slug}-{number}"),
                project_id: slug.to_string(),
                name: number.clone(),
                version_number: number,
                version_type: version_type.into(),
                game_versions: vec![gv.to_string()],
                loaders: loaders.iter().map(|l| l.to_string()).collect(),
                files: vec![VersionFile {
                    url: format!("{HOST}/files/{filename}"),
                    filename,
                    primary: true,
                    size: bytes.len() as u64,
                    hashes: Hashes { sha1: sha1_hex(&bytes), sha512: None, md5: None },
                    fingerprint: None,
                }],
                dependencies: requires
                    .iter()
                    .map(|r| Dependency { version_id: None, project_id: Some(r.clone()), dependency_type: DependencyType::Required })
                    .collect(),
                date_published: date(age),
            });
            age += 9 + h % 30;
        }
    }
    versions
}

// ---------------------------------------------------------------------------------------------------------------
// Instances

struct Plan<'a> {
    name: &'a str,
    minecraft: &'a str,
    loader: Option<LoaderKind>,
    /// Projects to install; `older` ones get their previous version, so updates show up.
    content: Vec<String>,
    older: usize,
    disabled: usize,
    /// (days since last played, total hours, sessions); None = never played.
    played: Option<(u64, f64, u32)>,
    modpack: Option<&'a str>,
}

fn generate_instances(paths: &Paths, cat: &Catalog) -> Result<usize> {
    let mods_for = |loader: LoaderKind, minecraft: &str, skip: usize, count: usize| -> Vec<String> {
        cat.projects
            .iter()
            .filter(|p| p.source() == Source::Modrinth && p.hit.project_type == "mod" && !["loom-api", "config-screens", "kotlin-for-loom"].contains(&p.hit.slug.as_str()))
            .filter(|p| !compatible(p, ContentKind::Mod.loaders(&loader.with_version(String::new())), Some(minecraft)).is_empty())
            .skip(skip)
            .take(count)
            .map(|p| p.hit.slug.clone())
            .collect()
    };
    let of_type = |t: &str, count: usize| -> Vec<String> {
        cat.projects.iter().filter(|p| p.source() == Source::Modrinth && p.hit.project_type == t).take(count).map(|p| p.hit.slug.clone()).collect()
    };
    // CurseForge mods for the mixed-source instance (never the blocked one, which needs a manual download).
    let cf_mods = |minecraft: &str, count: usize| -> Vec<String> {
        cat.projects
            .iter()
            .filter(|p| p.source() == Source::Curseforge && p.hit.project_type == "mod" && ![CF_LIBRARY, BLOCKED_SLUG, CF_LOOM, CF_LOOM_BRIDGE].contains(&p.hit.slug.as_str()))
            .filter(|p| !compatible(p, &["fabric"], Some(minecraft)).is_empty())
            .take(count)
            .map(|p| p.hit.slug.clone())
            .collect()
    };
    let cf_of_type = |t: &str, count: usize| -> Vec<String> {
        cat.projects.iter().filter(|p| p.source() == Source::Curseforge && p.hit.project_type == t).take(count).map(|p| p.hit.slug.clone()).collect()
    };
    let long_name = "The Extremely Long Instance Name That Keeps Going To Test Truncation Everywhere In The Launcher";
    let mut plans = vec![
        Plan { name: "Survival Plus", minecraft: "26.3", loader: Some(LoaderKind::Fabric), content: [mods_for(LoaderKind::Fabric, "26.3", 0, 38), of_type("resourcepack", 2)].concat(), older: 6, disabled: 3, played: Some((0, 37.4, 64)), modpack: None },
        Plan { name: "Creative Builds", minecraft: "26.3", loader: None, content: of_type("resourcepack", 4), older: 1, disabled: 1, played: Some((1, 12.1, 20)), modpack: None },
        Plan { name: "Speedrun Practice", minecraft: "1.21.11", loader: Some(LoaderKind::Fabric), content: mods_for(LoaderKind::Fabric, "1.21.11", 3, 6), older: 0, disabled: 0, played: Some((12, 3.2, 41)), modpack: None },
        Plan { name: "NeoForge Adventures", minecraft: "1.21.1", loader: Some(LoaderKind::NeoForge), content: mods_for(LoaderKind::NeoForge, "1.21.1", 0, 8), older: 1, disabled: 1, played: Some((1, 4.6, 8)), modpack: None },
        Plan { name: "Forge Classics", minecraft: "1.20.1", loader: Some(LoaderKind::Forge), content: mods_for(LoaderKind::Forge, "1.20.1", 0, 8), older: 1, disabled: 0, played: Some((8, 16.2, 24)), modpack: None },
        Plan { name: "Shader Showcase", minecraft: "26.3", loader: Some(LoaderKind::Fabric), content: [mods_for(LoaderKind::Fabric, "26.3", 0, 3), of_type("shader", 7)].concat(), older: 2, disabled: 2, played: Some((4, 6.8, 9)), modpack: None },
        Plan { name: "Crash Test", minecraft: "26.3", loader: Some(LoaderKind::Fabric), content: mods_for(LoaderKind::Fabric, "26.3", 10, 5), older: 0, disabled: 0, played: Some((2, 0.1, 5)), modpack: None },
        Plan { name: "Empty Instance", minecraft: "26.3", loader: None, content: vec![], older: 0, disabled: 0, played: None, modpack: None },
        Plan { name: long_name, minecraft: "26.2", loader: Some(LoaderKind::Quilt), content: mods_for(LoaderKind::Quilt, "26.2", 0, 9), older: 1, disabled: 0, played: Some((40, 1.5, 3)), modpack: None },
        Plan { name: "Ünïcödé Wörld ✨", minecraft: "1.20.1", loader: None, content: vec![], older: 0, disabled: 0, played: Some((200, 22.0, 30)), modpack: None },
        Plan { name: "Mod Hoarder", minecraft: "26.3", loader: Some(LoaderKind::Fabric), content: mods_for(LoaderKind::Fabric, "26.3", 0, 400), older: 25, disabled: 12, played: Some((95, 412.0, 380)), modpack: None },
        Plan { name: "Old School", minecraft: "1.8.9", loader: None, content: vec![], older: 0, disabled: 0, played: Some((730, 150.0, 210)), modpack: None },
        Plan { name: "Snapshot Testing", minecraft: "26.4-snapshot-2", loader: None, content: vec![], older: 0, disabled: 0, played: Some((0, 0.4, 1)), modpack: None },
        Plan { name: "Custom Java", minecraft: "26.3", loader: Some(LoaderKind::Quilt), content: mods_for(LoaderKind::Quilt, "26.3", 5, 4), older: 0, disabled: 0, played: Some((7, 2.0, 4)), modpack: None },
        Plan { name: "Memory Hog", minecraft: "26.3", loader: None, content: vec![], older: 0, disabled: 0, played: Some((5, 1.2, 3)), modpack: None },
        Plan { name: "A", minecraft: "26.3", loader: None, content: vec![], older: 0, disabled: 0, played: None, modpack: None },
        Plan { name: "", minecraft: "", loader: None, content: vec![], older: 0, disabled: 0, played: Some((3, 18.5, 27)), modpack: Some("skyblock-remastered") },
        Plan { name: "", minecraft: "", loader: None, content: vec![], older: 0, disabled: 0, played: None, modpack: Some("kitchen-sink") },
        // Mods from both sources in one instance; the CurseForge ones come first and are one version behind.
        Plan { name: "Mixed Sources", minecraft: "26.3", loader: Some(LoaderKind::Fabric), content: [cf_mods("26.3", 6), mods_for(LoaderKind::Fabric, "26.3", 20, 5), cf_of_type("resourcepack", 1), cf_of_type("shader", 1)].concat(), older: 3, disabled: 0, played: Some((6, 9.5, 14)), modpack: None },
        // A CurseForge pack one version behind; its update adds the blocked file.
        Plan { name: "", minecraft: "", loader: None, content: vec![], older: 0, disabled: 0, played: None, modpack: Some("forgotten-frontier") },
    ];
    let count = plans.len();
    let silent: ProgressFn = std::sync::Arc::new(|_, _, _| {});
    for plan in plans.drain(..) {
        let mut instance = match plan.modpack {
            Some(pack) => {
                let older = ["kitchen-sink", "skyblock-remastered", "forgotten-frontier"].contains(&pack)
                    .then(|| cat.project(pack).ok())
                    .flatten()
                    .and_then(|p| {
                        let versions = p.versions.iter().collect::<Vec<_>>();
                        let newest = pick(&versions)?;
                        let pos = p.versions.iter().position(|v| v.id == newest.id)?;
                        p.versions.get(pos + 1)
                    })
                    .map(|v| v.id.as_str());
                install_modpack(cat, paths, pack, older, &silent)?
            }
            None => {
                let loader = match plan.loader {
                    None => Loader::Vanilla,
                    Some(kind) => kind.with_version(newest_stable(&cat.loader_versions(kind, plan.minecraft)).context("demo loader")?),
                };
                let config = InstanceConfig { name: plan.name.into(), minecraft: plan.minecraft.into(), loader, java: JavaSettings::default(), window: None, modpack: None, group: None, created: 0 };
                instance::create(paths, config)?
            }
        };
        // Exercise grouping and date-created sorting. Ages are stable relative ordering without depending on
        // wall-clock exact values, and regeneration keeps the same groups every time.
        let group = match instance.config.name.as_str() {
            "Survival Plus" | "Shader Showcase" | "Mod Hoarder" => Some("Survival"),
            "Creative Builds" | "The Extremely Long Instance Name That Keeps Going To Test Truncation Everywhere In The Launcher" => Some("Creative"),
            "Speedrun Practice" | "Old School" => Some("Challenges"),
            "Crash Test" | "Snapshot Testing" | "Custom Java" | "Memory Hog" => Some("Testing"),
            _ if instance.config.modpack.is_some() => Some("Modpacks"),
            _ => None,
        };
        instance.config.group = group.map(str::to_string);
        instance.config.created = now().saturating_sub((1 + seed(&instance.config.name) % 90) * DAY);
        instance.save()?;
        let mut manifest = content::sync_local(&instance)?;
        let loaders_for = |kind: ContentKind| kind.loaders(&instance.config.loader);
        for (i, slug) in plan.content.iter().enumerate() {
            let p = cat.project(slug)?;
            let kind = ContentKind::from_project_type(&p.hit.project_type).context("demo content kind")?;
            let options = compatible(p, loaders_for(kind), Some(&instance.config.minecraft));
            let version = if i < plan.older { options.get(1).map(|v| v.id.as_str()) } else { None };
            if options.is_empty() {
                continue;
            }
            add(cat, paths, &instance, &mut manifest, slug, version, InstallCause::Root)?;
        }
        let manifest = finish(&instance, manifest)?;
        let disable: Vec<(ContentKind, String)> =
            manifest.entries.iter().filter(|e| !e.dependency).rev().take(plan.disabled).map(|e| (e.kind, e.file_name.clone())).collect();
        for (kind, file) in disable {
            content::set_enabled(&instance, kind, &file, false)?;
        }
        if let Some((days, hours, sessions)) = plan.played {
            instance.update_stats(|s| {
                s.last_played = now() - days * DAY - 3600;
                s.play_seconds = (hours * 3600.0) as u64;
                s.sessions = sessions;
            })?;
        }
        extras(paths, cat, &instance, plan.played.is_some())?;
    }
    Ok(count)
}

/// Per-instance details: settings, logs, crash reports, worlds and screenshots.
fn extras(paths: &Paths, cat: &Catalog, instance: &Instance, played: bool) -> Result<()> {
    let mut instance = instance.clone();
    let game = instance.game_dir();
    let name = instance.config.name.clone();
    match name.as_str() {
        "Survival Plus" => {
            let updates = check_updates(cat, &instance)?;
            let manifest = content::list(&instance);
            if let Some(entry) = manifest.entries.iter().find(|e| {
                e.kind == ContentKind::Mod && e.enabled && !e.dependency && !updates.iter().any(|u| u.kind == e.kind && u.file_name == e.file_name)
            }) {
                let source = entry.path(&game);
                let conflict = game.join(entry.kind.dir()).join(format!("{}.disabled", entry.file_name));
                std::fs::copy(source, conflict)?;
            }
        }
        "Custom Java" => {
            // The demo's Java-17 install in the shape the host platform's detection arranges: the registry
            // tree on Windows, the machine-wide JavaVirtualMachines bundle on macOS.
            let custom_java = if cfg!(windows) {
                paths.root.join("demo").join("system-java").join("registry").join("eclipse-adoptium").join("jdk-17").join("bin").join("javaw.exe")
            } else {
                paths.root.join("demo").join("system-java").join("library-jvms").join("temurin-17.jdk").join("Contents").join("Home").join("bin").join("java")
            };
            instance.config.java = JavaSettings {
                // Deliberately too old for Minecraft 26.3 (which asks for Java 25), so pre-launch checks have a
                // deterministic custom-Java case. The picker still offers the newer Microsoft and Azul installs.
                path: Some(custom_java),
                memory_min_mb: 2048,
                memory_max_mb: 8192,
                extra_args: vec!["-XX:+UseZGC".into(), "-XX:+ZGenerational".into()],
                class_data_sharing: false,
            };
            instance.config.window = Some(Resolution { width: 1920, height: 1080 });
            instance.save()?;
        }
        "Memory Hog" => {
            // Hand-edited settings can bypass the settings form's clamp. The demo reports a fixed 8 GB of RAM,
            // so this deterministically trips the memory-above-physical-RAM check.
            instance.config.java.memory_max_mb = 12_288;
            instance.save()?;
        }
        "Crash Test" => {
            // Its required library is missing, so it really fails to start (until the Logs tab's fix installs it).
            let manifest = content::list(&instance);
            if let Some(lib) = manifest.entries.iter().find(|e| e.project_id.as_deref() == Some("loom-api")) {
                content::remove(&instance, lib.kind, &lib.file_name).ok();
                let _ = std::fs::remove_file(lib.path(&game));
            }
            write_lines(&game.join("crash-reports").join("crash-2026-11-29_18.44.10-client.txt"), &crash_report(&instance, "npe"))?;
        }
        "Mod Hoarder" => {
            write_lines(&game.join("crash-reports").join("crash-2026-09-02_22.10.51-client.txt"), &crash_report(&instance, "oom"))?;
        }
        "NeoForge Adventures" => {
            write_lines(&game.join("crash-reports").join("crash-2026-10-04_20.15.30-client.txt"), &crash_report(&instance, "neoforge-pipes"))?;
        }
        "Forge Classics" => {
            write_lines(&game.join("crash-reports").join("crash-2026-10-05_21.16.31-client.txt"), &crash_report(&instance, "forge-modern"))?;
            write_lines(&game.join("crash-reports").join("crash-2026-10-06_21.16.31-client.txt"), &crash_report(&instance, "forge-112"))?;
        }
        "Kitchen Sink" | "Skyblock Remastered" => {
            write_lines(&game.join("config").join("user-added.toml"), &["# written by the player, not the pack".into(), "keep_me = true".into()])?;
        }
        _ => {}
    }
    if played {
        write_launch_plan(paths, &instance)?;
        let manifest = content::list(&instance);
        let missing = missing_requirements(cat, &manifest);
        let log = if missing.is_empty() { game_log(&instance, &manifest, now() - 3600) } else { crash_log(&instance, &missing, now() - 2 * DAY) };
        write_lines(&instance.log_path(), &log)?;
        write_lines(&game.join("logs").join("latest.log"), &log)?;
        // Older runs, as the game keeps them.
        for d in 1..=(seed(&name) % 3) {
            write_lines(&game.join("logs").join(format!("2026-11-{:02}-1.log", 28 - d)), &game_log(&instance, &manifest, now() - d * DAY))?;
        }
    }
    if played {
        let h = seed(&name);
        let worlds = ["New World", "Survival Base", "Creative Flat", "Hardcore Attempt 3", "Map Test (1)"];
        for w in worlds.iter().take(1 + (h % worlds.len() as u64) as usize) {
            let dir = game.join("saves").join(w);
            std::fs::create_dir_all(&dir)?;
            std::fs::write(dir.join("level.dat"), format!("ferro demo world: {w}\n"))?;
            std::fs::write(dir.join("icon.png"), landscape_png(seed(w), 64, 64))?;
        }
        for i in 0..(h % 7) {
            let shot = game.join("screenshots").join(format!("2026-11-{:02}_2{}.1{}.0{}.png", 1 + (h + i) % 28, i % 4, i % 6, i % 10));
            std::fs::create_dir_all(shot.parent().expect("has parent"))?;
            std::fs::write(shot, landscape_png(h.wrapping_add(i * 7919), 480, 270))?;
        }
        if name == "Mod Hoarder" {
            demo_world_backup(&game, "New World", "2026-11-28 21-10-03")?;
            demo_world_backup(&game, "New World", "2026-11-30 22-04-45")?;
            demo_world_backup(&game, "Creative Flat", "2026-11-29 12-30-00")?;
        }
    }
    write_demo_servers(&instance)?;
    Ok(())
}

fn write_demo_servers(instance: &Instance) -> Result<()> {
    use base64::Engine;
    let icon = |key: &str| base64::engine::general_purpose::STANDARD.encode(icon_png(seed(key), 64));
    let server = |name: &str, address: &str, icon_key: Option<&str>, accept, hidden| Server {
        name: name.into(),
        address: address.into(),
        icon: icon_key.map(icon),
        accept_textures: accept,
        hidden,
    };
    let entries = match instance.config.name.as_str() {
        "Survival Plus" => vec![
            server("Demo Survival", "play.demo-survival.net", Some("survival"), Some(true), false),
            server("Weekend Minigames", "minigames.demo.net:25570", Some("minigames"), None, false),
            server("Offline Club", "offline.demo.net", None, None, false),
            server("LAN Test World", "lan.demo.net:25566", Some("lan"), Some(false), true),
        ],
        "Creative Builds" => vec![
            server("Plot Square", "plots.demo.net", Some("plots"), Some(true), false),
            server("Build Battle", "offline.demo.net:25571", None, None, false),
        ],
        "Old School" => vec![server("Beta Nostalgia", "beta.demo.net", Some("beta"), None, false)],
        "Ünïcödé Wörld ✨" => vec![server("Unicöde Server ✨", "unicode.demo.net", Some("unicode"), None, false)],
        _ => vec![],
    };
    if entries.is_empty() { Ok(()) } else { servers::write_entries(instance, &entries) }
}
/// A small backup zip in the same `<world> <date time>.zip` shape `Back up` makes, with a fixed demo timestamp.
fn demo_world_backup(game: &Path, world: &str, stamp: &str) -> Result<()> {
    let source = game.join("saves").join(world);
    let out = game.join("backups").join(format!("{world} {stamp}.zip"));
    std::fs::create_dir_all(out.parent().expect("zip has a parent"))?;
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&out)?);
    let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for entry in walkdir::WalkDir::new(&source).into_iter().flatten() {
        let rel = entry.path().strip_prefix(&source)?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        let inside = format!("{world}/{}", rel.to_string_lossy().replace('\\', "/"));
        if entry.file_type().is_dir() {
            zip.add_directory(inside, options)?;
        } else {
            zip.start_file(inside, options)?;
            std::io::Write::write_all(&mut zip, &std::fs::read(entry.path())?)?;
        }
    }
    zip.finish()?;
    Ok(())
}

fn write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    std::fs::create_dir_all(path.parent().expect("file has a parent"))?;
    std::fs::write(path, bytes)?;
    Ok(())
}

fn write_lines(path: &Path, lines: &[String]) -> Result<()> {
    std::fs::create_dir_all(path.parent().expect("file has a parent"))?;
    std::fs::write(path, lines.join("\n") + "\n")?;
    Ok(())
}

fn clock(start: u64, offset: u64) -> String {
    let t = (start + offset) % DAY;
    format!("{:02}:{:02}:{:02}", t / 3600, t % 3600 / 60, t % 60)
}

fn loader_line(instance: &Instance) -> String {
    match instance.config.loader.kind_and_version() {
        Some((LoaderKind::Fabric, v)) => format!("Loading Minecraft {} with Fabric Loader {v}", instance.config.minecraft),
        Some((LoaderKind::Quilt, v)) => format!("Loading Minecraft {} with Quilt Loader {v}", instance.config.minecraft),
        Some((LoaderKind::NeoForge, v)) => format!("Loading Minecraft {} with NeoForge {v}", instance.config.minecraft),
        Some((LoaderKind::Forge, v)) => format!("Loading Minecraft {} with Forge {v}", instance.config.minecraft),
        None => format!("Starting Minecraft {}", instance.config.minecraft),
    }
}

fn game_log(instance: &Instance, manifest: &ContentManifest, start: u64) -> Vec<String> {
    let t = |s: u64| clock(start, s);
    let mods: Vec<&ContentEntry> = manifest.entries.iter().filter(|e| e.kind == ContentKind::Mod && e.enabled).collect();
    let mut out = vec![format!("[{}] [main/INFO]: {}", t(0), loader_line(instance))];
    if !mods.is_empty() {
        out.push(format!("[{}] [main/INFO]: Loading {} mods:", t(0), mods.len()));
        out.extend(mods.iter().map(|m| format!("\t- {} {}", m.project_id.as_deref().unwrap_or("?"), m.version_number.as_deref().unwrap_or("?"))));
    }
    out.extend([
        format!("[{}] [main/DEBUG]: Loaded mappings in 412ms", t(1)),
        format!("[{}] [Render thread/INFO]: Environment: Environment[sessionHost=https://sessionserver.mojang.com, name=PROD]", t(2)),
        format!("[{}] [Render thread/INFO]: Environment: authHost='https://authserver.mojang.com', accountsHost='https://api.mojang.com', sessionHost='https://sessionserver.mojang.com', servicesHost='https://api.minecraftservices.com', name='PROD'", t(2)),
        format!("[{}] [Render thread/INFO]: Setting user: DemoPlayer", t(2)),
        format!("[{}] [Render thread/INFO]: Backend library: LWJGL version 3.3.3+5", t(3)),
        format!("[{}] [Render thread/DEBUG]: GL_VENDOR: {}, GL_RENDERER: {}", t(3), if cfg!(windows) { "NVIDIA Corporation" } else { "Apple" }, if cfg!(windows) { "NVIDIA GeForce RTX 4070/PCIe/SSE2" } else { "Apple M4" }),
        format!("[{}] [Render thread/WARN]: Missing sound for event: minecraft:item.goat_horn.play", t(5)),
        format!("[{}] [Render thread/INFO]: Reloading ResourceManager: vanilla, file/Soft Vanilla.zip", t(6)),
        format!("[{}] [Render thread/WARN]: Shader rendertype_entity_translucent_emissive could not find sampler named Sampler2", t(8)),
        format!("[{}] [Render thread/INFO]: Sound engine started", t(9)),
        format!("[{}] [Server thread/INFO]: Starting integrated minecraft server version {}", t(31), instance.config.minecraft),
        format!("[{}] [Server thread/INFO]: Preparing level \"New World\"", t(32)),
        format!("[{}] [Server thread/WARN]: Can't keep up! Is the server overloaded? Running 2043ms or 40 ticks behind", t(40)),
        format!("[{}] [Render thread/INFO]: [CHAT] DemoPlayer joined the game", t(41)),
        format!("[{}] [Render thread/ERROR]: Failed to load texture: modid:textures/item/missing.png", t(97)),
        "java.io.FileNotFoundException: modid:textures/item/missing.png".into(),
        "\tat net.minecraft.server.packs.resources.ResourceProvider.getResourceOrThrow(ResourceProvider.java:24)".into(),
        "\tat net.minecraft.client.renderer.texture.SimpleTexture.load(SimpleTexture.java:41)".into(),
    ]);
    // A long session: big modded instances produce thousands of lines, which the log view has to keep fast.
    let noise = 40 + mods.len() * 12;
    for i in 0..noise {
        let s = 100 + i as u64 * 3;
        out.push(match i % 9 {
            0 => format!("[{}] [Server thread/WARN]: Can't keep up! Is the server overloaded? Running {}ms or {} ticks behind", t(s), 2000 + i * 7 % 900, 40 + i % 20),
            1 | 2 => format!("[{}] [Render thread/DEBUG]: Uploaded chunk section at {} {} {}", t(s), i * 16 % 512, 64 - i as i64 % 70, i * 48 % 768),
            3 => format!("[{}] [Render thread/INFO]: [CHAT] <Alex_Builds> message {i}", t(s)),
            4 => format!("[{}] [Server thread/INFO]: Saving chunks for level 'ServerLevel[New World]'/minecraft:overworld", t(s)),
            5 => format!("[{}] [Worker-Main-{}/WARN]: Ambiguous mixin target in {} for method render", t(s), i % 8, mods.get(i % mods.len().max(1)).map_or("minecraft", |m| m.title.as_str())),
            _ => format!("[{}] [Server thread/INFO]: DemoPlayer has made the advancement [Advancement {i}]", t(s)),
        });
    }
    out.push(format!("[{}] [Render thread/INFO]: Stopping!", t(3600)));
    out
}

fn crash_log(instance: &Instance, missing: &[Missing], start: u64) -> Vec<String> {
    let t = |s: u64| clock(start, s);
    let mut out = vec![
        format!("[{}] [main/INFO]: {}", t(0), loader_line(instance)),
        format!("[{}] [main/ERROR]: Incompatible mods found!", t(1)),
        "net.fabricmc.loader.impl.FormattedException: Some of your mods are incompatible with the game or each other!".into(),
        "A potential solution has been determined, this may resolve your problem:".into(),
    ];
    let mut wanted: Vec<&str> = missing.iter().map(|m| m.3.as_str()).collect();
    wanted.sort_unstable();
    wanted.dedup();
    out.extend(wanted.iter().map(|id| format!("\t - Install {id}, any version.")));
    out.push("More details:".into());
    out.extend(missing.iter().map(|(by, by_id, name, id)| format!("\t - Mod '{by}' ({by_id}) requires any version of mod '{name}' ({id}), which is missing!")));
    out.extend([
        "\tat net.fabricmc.loader.impl.FormattedException.ofLocalized(FormattedException.java:51)".into(),
        "\tat net.fabricmc.loader.impl.FabricLoaderImpl.load(FabricLoaderImpl.java:202)".into(),
        "\tat net.fabricmc.loader.impl.launch.knot.Knot.init(Knot.java:146)".into(),
        "\tat net.fabricmc.loader.impl.launch.knot.KnotClient.main(KnotClient.java:23)".into(),
        format!("[{}] [main/INFO]: Exiting with code 1", t(2)),
    ]);
    out
}

fn crash_report(instance: &Instance, kind: &str) -> Vec<String> {
    let (description, exception, frames) = match kind {
        "oom" => (
            "Unexpected error",
            "java.lang.OutOfMemoryError: Java heap space",
            vec!["\tat java.base/java.util.Arrays.copyOf(Arrays.java:3541)", "\tat net.minecraft.client.renderer.chunk.SectionRenderDispatcher.rebuild(SectionRenderDispatcher.java:211)"],
        ),
        _ => (
            "Rendering overlay",
            "java.lang.NullPointerException: Cannot invoke \"net.minecraft.client.renderer.texture.TextureAtlasSprite.contents()\" because \"sprite\" is null",
            vec![
                "\tat com.example.oreglow.render.GlowRenderer.render(GlowRenderer.java:88)",
                "\tat net.minecraft.client.renderer.LevelRenderer.renderLevel(LevelRenderer.java:1312)",
                "\tat com.mojang.authlib.yggdrasil.YggdrasilMinecraftSessionService.fillProfileProperties(YggdrasilMinecraftSessionService.java:214)",
            ],
        ),
    };
    let mut out = vec![
        "---- Minecraft Crash Report ----".into(),
        "// Who set us up the TNT?".into(),
        String::new(),
        "Time: 2026-11-29 18:44:10".into(),
        format!("Description: {description}"),
        String::new(),
        exception.into(),
    ];
    out.extend(frames.iter().map(|f| f.to_string()));
    out.extend([
        String::new(),
        if kind == "oom" { "Suspected Mods: None".into() } else { "Suspected Mods: Ore Glow (ore-glow)".into() },
        String::new(),
    ]);
    match kind {
        "neoforge-pipes" => out.extend([
            "Mod List:".into(),
            "	example.jar |Example |examplemod |0.92.2+1.21.1 |Manifest: NOSIGNATURE".into(),
            "	jei-1.21.1-neoforge-19.21.0.247.jar |Just Enough Items |jei |19.21.0.247 |Manifest: NOSIGNATURE".into(),
            String::new(),
        ]),
        "forge-modern" => out.extend([
            "Mod List:".into(),
            "	example.jar |Example |examplemod |mc1.20.1-0.5.8 |COMMON_SET|Manifest: NOSIGNATURE".into(),
            "	jei-1.20.1-forge-15.3.0.4.jar |Just Enough Items |jei |15.3.0.4 |COMMON_SET|Manifest: NOSIGNATURE".into(),
            String::new(),
        ]),
        "forge-112" => out.extend([
            "-- Mod List --".into(),
            "	| State | ID | Version | Source | Signature |".into(),
            "	|:-----|:-----|:--------|:-------|:----------|".into(),
            "	| LCHIJA | FML | 8.0.99.99 | forge.jar | None |".into(),
            "	| LCHIJA | examplemod | mc1.12.2-1.0.0 | example.jar | NONE |".into(),
            String::new(),
        ]),
        _ if instance.config.loader.kind_and_version().is_some_and(|(k, _)| k == LoaderKind::Fabric) => out.extend([
            "Fabric Mods:".into(),
            "	examplemod: Example Mod 0.92.2+1.20.1".into(),
            "	imm_ptl_core: Immersive Portals 4.0.0-beta.3+build.12".into(),
            String::new(),
            "MixinApplyError: Mixin [imm_ptl_core.mixins.json:common.entity_mixin.MixinEntity] from phase: DEFAULT cannot apply to method: move (Lnet/minecraft/world/entity/Entity;)V".into(),
            String::new(),
        ]),
        _ => {}
    }
    // The crash report's host flavor follows the machine the demo is generated on; everything else in the
    // fixture is loader-shaped and identical on both platforms.
    let os_line = if cfg!(windows) { "Operating System: Windows 11 (amd64) version 10.0" } else if cfg!(target_os = "macos") { "Operating System: Mac OS X (aarch64) version 26.1" } else { "Operating System: Linux (amd64) version 6.12" };
    out.extend([
        "-- System Details --".into(),
        format!("\tMinecraft Version: {}", instance.config.minecraft),
        format!("\t{os_line}"),
        "\tJava Version: 25, Microsoft".into(),
        format!("\tMemory: 512 MB / {} MB up to {} MB", instance.config.java.memory_max_mb / 2, instance.config.java.memory_max_mb),
    ]);
    out
}


// ---------------------------------------------------------------------------------------------------------------
// Skin library demo data

fn rgba(c: [u8; 3], a: u8) -> image::Rgba<u8> {
    image::Rgba([c[0], c[1], c[2], a])
}

fn shade(c: [u8; 3], k: f32) -> [u8; 3] {
    std::array::from_fn(|i| (c[i] as f32 * k).clamp(0.0, 255.0) as u8)
}

fn fill_rect(img: &mut image::RgbaImage, x: u32, y: u32, w: u32, h: u32, color: [u8; 3]) {
    for yy in y..(y + h).min(img.height()) {
        for xx in x..(x + w).min(img.width()) {
            img.put_pixel(xx, yy, rgba(color, 255));
        }
    }
}

/// Paints every face of one unwrapped skin box; the UV layout matches the game's head/body/limb boxes.
fn paint_box(img: &mut image::RgbaImage, x: u32, y: u32, w: u32, d: u32, h: u32, color: [u8; 3]) {
    fill_rect(img, x + d, y, w, d, shade(color, 1.08));
    fill_rect(img, x + d + w, y, w, d, shade(color, 0.72));
    fill_rect(img, x, y + d, d, h, shade(color, 0.86));
    fill_rect(img, x + d, y + d, w, h, color);
    fill_rect(img, x + d + w, y + d, d, h, shade(color, 0.78));
    fill_rect(img, x + 2 * d + w, y + d, w, h, shade(color, 0.66));
}

fn stripes(img: &mut image::RgbaImage, x: u32, y: u32, w: u32, h: u32, color: [u8; 3], pattern: u64) {
    for yy in 0..h {
        for xx in 0..w {
            let on = match pattern {
                0 => (yy / 2) % 3 == 1,
                1 => (xx + yy) % 6 < 2,
                _ => (xx / 2 + yy / 2) % 2 == 0,
            };
            if on {
                img.put_pixel(x + xx, y + yy, rgba(color, 255));
            }
        }
    }
}

/// A small but valid skin sheet with distinct colours, face details and second-layer accents.
fn demo_skin_png(seed: u64, model: SkinModel, legacy: bool) -> image::RgbaImage {
    let mut img = image::RgbaImage::new(64, if legacy { 32 } else { 64 });
    let hue = (seed % 360) as f32;
    let skin = hsv((hue + 25.0) % 360.0, 0.36, 0.88);
    let shirt = hsv(hue, 0.62, 0.68);
    let accent = hsv((hue + 150.0) % 360.0, 0.70, 0.92);
    let pants = hsv((hue + 215.0) % 360.0, 0.55, 0.36);
    let dark = shade(pants, 0.42);
    let arms = if model == SkinModel::Slim { 3 } else { 4 };

    paint_box(&mut img, 0, 0, 8, 8, 8, skin);
    paint_box(&mut img, 16, 16, 8, 4, 12, shirt);
    paint_box(&mut img, 40, 16, arms, 4, 12, shirt);
    paint_box(&mut img, 0, 16, 4, 4, 12, pants);
    stripes(&mut img, 20, 20, 8, 12, accent, (seed >> 5) % 3);
    stripes(&mut img, 32, 20, 8, 12, accent, (seed >> 5) % 3);

    // Face, buttons and shoes make the flat front/back previews easy to tell apart.
    for x in [10, 13] {
        fill_rect(&mut img, x, 12, 1, 1, [24, 32, 42]);
    }
    fill_rect(&mut img, 11, 14, 2, 1, shade(skin, 0.65));
    for y in [22, 26, 30] {
        fill_rect(&mut img, 23, y, 2, 1, dark);
    }
    fill_rect(&mut img, 4, 29, 4, 3, dark);
    fill_rect(&mut img, 44, 29, arms, 3, skin);

    if !legacy {
        paint_box(&mut img, 32, 48, arms, 4, 12, shirt);
        paint_box(&mut img, 16, 48, 4, 4, 12, pants);
        fill_rect(&mut img, 20, 61, 4, 3, dark);
        fill_rect(&mut img, 36, 61, arms, 3, skin);
    }

    // Second-layer accents: a hat band, collar/hem, cuffs and trouser cuffs. Everything else in those layers
    // stays transparent, so the preview exercises alpha compositing rather than a flat repaint.
    fill_rect(&mut img, 40, 8, 8, 2, accent);
    fill_rect(&mut img, 56, 8, 8, 2, accent);
    fill_rect(&mut img, 20, 36, 8, 2, accent);
    fill_rect(&mut img, 32, 36, 8, 2, accent);
    fill_rect(&mut img, 20, 46, 8, 2, shade(accent, 0.72));
    fill_rect(&mut img, 32, 46, 8, 2, shade(accent, 0.72));
    if !legacy {
        fill_rect(&mut img, 44, 45, arms, 2, accent);
        fill_rect(&mut img, 52, 61, arms, 2, accent);
        fill_rect(&mut img, 4, 45, 4, 2, shade(accent, 0.8));
        fill_rect(&mut img, 4, 61, 4, 2, shade(accent, 0.8));
    }
    img
}

fn generate_skins(paths: &Paths, accounts: &[auth::Account]) -> Result<()> {
    let specs = [
        ("demo-citrus", "Citrus Explorer", SkinModel::Classic, false, 24),
        ("demo-nebula", "Nebula Slim", SkinModel::Slim, false, 205),
        ("demo-legacy", "Legacy Miner", SkinModel::Classic, true, 318),
        ("demo-forest", "Forest Builder", SkinModel::Classic, false, 128),
    ];
    for (id, name, model, legacy, hue) in specs {
        let img = demo_skin_png(hue, model, legacy);
        skins::add_image(paths, name, &img, Some(model), Some(id.to_string()))?;
    }
    if let Some(account) = accounts.first() {
        skins::select(paths, &account.uuid, "demo-citrus")?;
    }
    if let Some(account) = accounts.get(1) {
        skins::select(paths, &account.uuid, "demo-nebula")?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// Themes and images

fn generate_themes(paths: &Paths) -> Result<()> {
    let dir = paths.root.join("themes");
    std::fs::create_dir_all(&dir)?;
    let themes = [
        (
            "ink",
            json!({
                "name": "Ink", "canvas": "#f1ece1", "accent": "#1d1d1b",
                "font": { "title_family": "georgia.ttf" },
                "slots": {
                    "window": { "effect": "paper", "strength": 1.0 },
                    "hero": { "fill": "#e9e2d2", "border": "#f1ece1", "effect": "gradient", "strength": 0.0 },
                    "logo": { "fill": "#1d1d1b", "effect": "enso" },
                    "button.primary": { "fill": "#1d1d1b", "effect": "brush" },
                    "tab:selected": { "fill": "#1d1d1b", "effect": "brush" },
                    "content": { "fill": "#1d1d1b", "effect": "mountains", "strength": 0.08 },
                    "icon": { "effect": "greyscale" }
                }
            }),
        ),
        (
            "neon",
            json!({
                "name": "Neon", "canvas": "#0b0f1a", "accent": "#ff3bd4", "radius": 14,
                "slots": {
                    "card:hover": { "border": "#ff3bd4", "border_width": 1.5 },
                    "card:selected": { "border": "#39f3ff", "border_width": 2 },
                    "topbar": { "border": "#ff3bd455" },
                    "hero": { "fill": "#2a0b3a", "border": "#0b0f1a", "effect": "gradient", "strength": 0.35 }
                }
            }),
        ),
        (
            // Deliberately bad choices: low contrast, huge radius, thick borders. Text must stay readable.
            "worst-case",
            json!({
                "name": "Worst case (contrast and extremes)", "canvas": "#777777", "accent": "#7a7a7a", "radius": 24, "spacing": 24,
                "colors": { "text": "#808080", "text_muted": "#7d7d7d" },
                "font": { "size": 22, "title_size": 40, "family": "not-a-real-font.ttf" },
                "slots": { "button": { "border_width": 8, "radius": 999 }, "card": { "strength": 1.0 }, "dialog": { "radius": 0 } }
            }),
        ),
        (
            "photo",
            json!({
                "name": "Photo background", "canvas": "#101418", "accent": "#5fb3ff",
                "slots": {
                    "hero": { "image": "demo-background.png", "image_opacity": 0.55 },
                    "panel": { "fill": "#101418cc" }
                }
            }),
        ),
    ];
    for (id, theme) in themes {
        std::fs::write(dir.join(format!("{id}.json")), serde_json::to_vec_pretty(&theme)?)?;
    }
    std::fs::write(dir.join("broken.json"), "{ \"name\": \"Broken theme\", \"canvas\": ")?;
    std::fs::write(dir.join("demo-background.png"), landscape_png(42, 1280, 720))?;
    Ok(())
}

// Orphaned shared files, so Storage cleanup has something real but harmless to reclaim.
/// Version the demo's fake install starts at, and the fake newer release it is offered.
pub const DEMO_INSTALLED_VERSION: &str = "0.1.0";
pub const DEMO_RELEASE_VERSION: &str = "0.2.0";
/// A newer nightly in the demo release list that has no signature, so it is only ever linked.
pub const DEMO_UNSIGNED_NIGHTLY: &str = "0.2.1-nightly.20261209.1";

/// Launcher self-update without a real install or the network: `demo/fake-install` plays the installed launcher
/// (stub payload files plus a setup manifest), and `demo/releases.json` lists one newer release whose zip and
/// `SHA256SUMS` sit in `demo/releases/`. "Restart to update" swaps the fake install and relaunches the real UI.
///
/// Windows-only for now: see the call site in `generate`. When macOS self-update lands (`.app` zip per
/// `spike/reports/phase1-build-macos.md`), generate macOS-shaped fixtures here instead of dropping the gate.
#[cfg(windows)]
fn generate_launcher_update(paths: &Paths) -> Result<()> {
    use std::io::Write;
    let install = paths.root.join(crate::updater::DEMO_INSTALL);
    std::fs::create_dir_all(install.join("licenses"))?;
    let payload = |version: &str| -> Vec<(String, String)> {
        vec![
            ("ferro-ui.exe".into(), format!("demo ferro-ui {version}\n")),
            ("ferro.dll".into(), format!("demo ferro.dll {version}\n")),
            ("ferro.exe".into(), format!("demo ferro.exe {version}\n")),
            ("README.txt".into(), format!("ferro {version} (demo stand-in files, not a real launcher)\n")),
            ("licenses/HUGEICONS-LICENSE.txt".into(), "demo licence text\n".into()),
        ]
    };
    let mut files: Vec<String> = Vec::new();
    for (name, text) in payload(DEMO_INSTALLED_VERSION) {
        std::fs::write(install.join(name.replace('/', "\\")), text)?;
        files.push(name);
    }
    std::fs::write(install.join("uninstall.exe"), "demo uninstaller\n")?;
    files.push("uninstall.exe".into());
    write_json(&install.join(".ferro-install.json"), &json!({ "version": DEMO_INSTALLED_VERSION, "files": files }))?;

    let assets = paths.root.join(crate::updater::DEMO_ASSETS);
    std::fs::create_dir_all(&assets)?;
    let zip_name = format!("ferro-{DEMO_RELEASE_VERSION}-windows-x64.zip");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(assets.join(&zip_name))?);
    for (name, text) in payload(DEMO_RELEASE_VERSION) {
        zip.start_file(name, zip::write::SimpleFileOptions::default())?;
        zip.write_all(text.as_bytes())?;
    }
    zip.finish()?;
    let hash = crate::self_update::sha256_file(&assets.join(&zip_name))?;
    // The installer doubles as uninstall.exe, so the update replaces the fake uninstaller too.
    let setup_name = format!("ferro-{DEMO_RELEASE_VERSION}-setup.exe");
    std::fs::write(assets.join(&setup_name), format!("demo uninstaller {DEMO_RELEASE_VERSION}\n"))?;
    let setup_hash = crate::self_update::sha256_file(&assets.join(&setup_name))?;
    // Signed with the published test key, which only demo installs (and test builds) trust.
    let sums = format!("{hash}  {zip_name}\n{setup_hash}  {setup_name}\n");
    std::fs::write(assets.join("SHA256SUMS"), &sums)?;
    std::fs::write(assets.join("SHA256SUMS.sig"), format!("{}\n", crate::update_key::test_sign(sums.as_bytes())))?;
    // A newer nightly without a signature: on the Nightly channel it is only linked, never installed.
    let nightly = DEMO_UNSIGNED_NIGHTLY;
    let nightly_zip = format!("ferro-{nightly}-windows-x64.zip");
    std::fs::copy(assets.join(&zip_name), assets.join(&nightly_zip))?;
    std::fs::write(assets.join("SHA256SUMS-nightly"), format!("{hash}  {nightly_zip}\n"))?;
    let asset = |name: &str| json!({ "name": name, "downloadUrl": format!("{}{name}", crate::updater::DEMO_URL_PREFIX) });
    let renamed = |name: &str, file: &str| json!({ "name": name, "downloadUrl": format!("{}{file}", crate::updater::DEMO_URL_PREFIX) });
    let releases = json!({ "items": [
        { "tagName": format!("v{nightly}"), "prerelease": true, "draft": false, "githubAssets": [asset(&nightly_zip), renamed("SHA256SUMS", "SHA256SUMS-nightly")] },
        { "tagName": format!("v{DEMO_RELEASE_VERSION}"), "prerelease": false, "draft": false, "githubAssets": [asset(&zip_name), asset(&setup_name), asset("SHA256SUMS"), asset("SHA256SUMS.sig")] },
        { "tagName": format!("v{DEMO_INSTALLED_VERSION}"), "prerelease": false, "draft": false, "githubAssets": [] }
    ], "next": null });
    write_json(&paths.root.join(crate::updater::DEMO_RELEASES), &releases)?;
    Ok(())
}

fn generate_cleanup_debris(paths: &Paths) -> Result<()> {
    let orphan_java = crate::java::runtime_exe(&paths.runtimes().join("orphan-runtime"));
    let files = [
        (paths.root.join("store").join("zz").join("orphan-mod.jar"), b"orphaned demo store file".as_slice()),
        (paths.libraries().join("demo").join("orphan-library.jar"), b"orphaned demo library".as_slice()),
        (paths.root.join("versions").join("demo-unused").join("demo-unused.jar"), b"orphaned demo client".as_slice()),
        (orphan_java, b"orphaned demo runtime".as_slice()),
    ];
    for (path, bytes) in files {
        std::fs::create_dir_all(path.parent().expect("debris path has a parent"))?;
        std::fs::write(path, bytes)?;
    }
    Ok(())
}

fn cache_icon(paths: &Paths, url: &str, png: &[u8]) -> Result<()> {
    let path = paths.root.join("cache").join("icons").join(hex::encode(Sha1::digest(url.as_bytes())));
    std::fs::create_dir_all(path.parent().expect("cache path has a parent"))?;
    std::fs::write(path, png)?;
    Ok(())
}

fn hsv(h: f32, s: f32, v: f32) -> [u8; 3] {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0..60 => (c, x, 0.0),
        60..120 => (x, c, 0.0),
        120..180 => (0.0, c, x),
        180..240 => (0.0, x, c),
        240..300 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    [((r + m) * 255.0) as u8, ((g + m) * 255.0) as u8, ((b + m) * 255.0) as u8]
}

fn encode(img: image::RgbaImage) -> Vec<u8> {
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img).write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png).expect("PNG encoding to memory");
    out
}

/// A project icon: a coloured rounded square with one of a few simple shapes on it.
fn icon_png(seed: u64, size: u32) -> Vec<u8> {
    let hue = (seed % 360) as f32;
    let bg = hsv(hue, 0.55, 0.75);
    let fg = hsv((hue + 180.0) % 360.0, 0.25, 0.97);
    let shape = (seed >> 9) % 4;
    let n = size as f32;
    let img = image::RgbaImage::from_fn(size, size, |x, y| {
        let (fx, fy) = ((x as f32 + 0.5) / n - 0.5, (y as f32 + 0.5) / n - 0.5);
        // Rounded-square mask.
        let (qx, qy) = ((fx.abs() - 0.32).max(0.0), (fy.abs() - 0.32).max(0.0));
        if (qx * qx + qy * qy).sqrt() > 0.16 {
            return image::Rgba([0, 0, 0, 0]);
        }
        let r = (fx * fx + fy * fy).sqrt();
        let on = match shape {
            0 => r < 0.22,
            1 => fx.abs() + fy.abs() < 0.26,
            2 => ((fx + fy) * 10.0).rem_euclid(2.0) < 1.0 && r < 0.36,
            _ => (r - 0.2).abs() < 0.05 || r < 0.07,
        };
        let c = if on { fg } else { bg };
        image::Rgba([c[0], c[1], c[2], 255])
    });
    encode(img)
}

/// A simple landscape (sky, two ridges of hills, water) for screenshots, world icons and theme backgrounds.
fn landscape_png(seed: u64, w: u32, h: u32) -> Vec<u8> {
    let hue = (seed % 360) as f32;
    let sky_top = hsv((hue + 200.0) % 360.0, 0.55, 0.55);
    let sky_low = hsv((hue + 30.0) % 360.0, 0.35, 0.95);
    let far = hsv((hue + 150.0) % 360.0, 0.35, 0.45);
    let near = hsv((hue + 120.0) % 360.0, 0.55, 0.30);
    let phase = (seed % 1000) as f32 / 100.0;
    let lerp = |a: [u8; 3], b: [u8; 3], t: f32| -> [u8; 3] { std::array::from_fn(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t) as u8) };
    let img = image::RgbaImage::from_fn(w, h, |x, y| {
        let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
        let ridge_far = 0.55 + 0.08 * (u * 9.0 + phase).sin() + 0.04 * (u * 23.0 + phase * 2.0).sin();
        let ridge_near = 0.70 + 0.07 * (u * 5.0 + phase * 3.0).sin() + 0.03 * (u * 17.0).sin();
        let c = if v > ridge_near { near } else if v > ridge_far { far } else { lerp(sky_top, sky_low, v / ridge_far) };
        image::Rgba([c[0], c[1], c[2], 255])
    });
    encode(img)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_a_complete_offline_root_and_refuses_real_folders() {
        let root = std::env::temp_dir().join(format!("ferro-demo-{}", uuid::Uuid::new_v4().simple()));
        let summary = generate(&root, false).unwrap();
        assert!(summary.instances >= 14 && summary.projects > 200);
        let paths = Paths { root: root.clone() };
        let instances = instance::list(&paths).unwrap();
        assert_eq!(instances.len(), summary.instances);
        let stale = blocked::staging_dir(&paths).join(DEMO_STALE_STAGED);
        assert!(stale.is_file(), "the demo has a stale staged CurseForge copy");
        assert_eq!(blocked::clean_stale(&paths), 1, "startup cleanup removes it");
        assert!(!stale.exists());
        let survival = instances.iter().find(|i| i.config.name == "Survival Plus").unwrap();
        assert_eq!(crate::servers::list(survival).unwrap().len(), 4);
        assert!(!server_status("offline.demo.net").online);
        let synced = content::sync_local(survival).unwrap();
        assert_eq!(synced.entries.iter().filter(|e| e.duplicate_disabled).count(), 1, "Survival Plus exercises one conflicted pair");
        let silent: ProgressFn = std::sync::Arc::new(|_, _, _| {});
        let cat = Catalog::load(&paths).unwrap();
        let target = check_updates(&cat, survival).unwrap().into_iter().find(|u| !u.duplicate_disabled).expect("an updatable mod");
        let enabled = survival.game_dir().join(target.kind.dir()).join(&target.file_name);
        std::fs::copy(&enabled, survival.game_dir().join(target.kind.dir()).join(format!("{}.disabled", target.file_name))).unwrap();
        assert!(check_updates(&cat, survival).unwrap().iter().any(|u| u.file_name == target.file_name && u.duplicate_disabled));
        let disabled = survival.game_dir().join(target.kind.dir()).join(format!("{}.disabled", target.file_name));
        let enabled_before = std::fs::read(&enabled).unwrap();
        let disabled_before = std::fs::read(&disabled).unwrap();
        let err = install(&cat, &paths, survival, &target.project_id, Some(&target.new_version_id), false).unwrap_err();
        assert!(err.to_string().contains("Both "), "{err:#}");
        assert_eq!(std::fs::read(&enabled).unwrap(), enabled_before);
        assert_eq!(std::fs::read(&disabled).unwrap(), disabled_before);
        let report = apply_updates(&cat, &paths, survival, &silent).unwrap();
        assert!(report.skipped.iter().any(|u| u.file_name == target.file_name && u.reason.contains("Both ")), "{:?}", report.skipped.iter().map(|u| (&u.file_name, &u.reason)).collect::<Vec<_>>());
        assert!(enabled.exists() && survival.game_dir().join(target.kind.dir()).join(format!("{}.disabled", target.file_name)).exists());
        let hoarder = instances.iter().find(|i| i.config.name == "Mod Hoarder").unwrap();
        assert!(content::list(hoarder).entries.len() > 100);
        assert_eq!(crate::saves::worlds(hoarder).iter().find(|w| w.name == "New World").map(|w| w.backup_count), Some(2));
        // The content on disk matches the manifest, so a local sync keeps every entry.
        assert_eq!(content::sync_local(hoarder).unwrap().entries.len(), content::list(hoarder).entries.len());
        assert!(!check_updates(&cat, hoarder).unwrap().is_empty(), "some content is one version behind");
        assert!(cat.search(Source::Modrinth, "", "mod", Some("26.3"), &["fabric"], 0, 20).total_hits > 50);
        // Crash Test's log explains its crash, and the fix (installing the library) is offered.
        let crash = instances.iter().find(|i| i.config.name == "Crash Test").unwrap();
        let problems = crate::logs::read(crash, "logs/game-output.log", 0).unwrap().problems;
        assert!(problems.iter().any(|p| p.action == Some(crate::logs::Action::InstallProject { project_id: "loom-api".into(), name: "Loom API".into() })));
        assert!(crate::logs::list(crash).iter().any(|s| s.kind == "crash"));
        // The pre-launch demo cases are deterministic: an old custom Java, too much memory for the fixed fake
        // 8 GB machine, and Crash Test's missing required library.
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let core = crate::Core::new(Some(paths.root.clone())).unwrap();
        let missing = runtime.block_on(core.launch_check("crash-test")).unwrap();
        assert!(missing.problems.iter().any(|p| p.id == crate::preflight::CheckId::MissingModDependency));
        install(&cat, &paths, crash, "loom-api", None, true).unwrap();
        assert!(missing_requirements(&cat, &content::list(crash)).is_empty(), "installing the library fixes the crash");
        let loom = content::list(crash).entries.into_iter().find(|e| e.project_id.as_deref() == Some("loom-api")).expect("loom installed");
        content::set_enabled(crash, loom.kind, &loom.file_name, false).unwrap();
        install(&cat, &paths, crash, "loom-api", None, true).unwrap();
        let loom = content::list(crash).entries.into_iter().find(|e| e.project_id.as_deref() == Some("loom-api")).expect("loom still installed");
        assert!(loom.enabled, "an explicit reinstall re-enables the requested project");
        content::set_enabled(crash, loom.kind, &loom.file_name, false).unwrap();
        let dependent = content::list(crash)
            .entries
            .into_iter()
            .find(|e| e.project_id.as_deref() != Some("loom-api") && e.requires.iter().any(|r| r == "loom-api"))
            .expect("a demo mod requires loom");
        install(&cat, &paths, crash, dependent.project_id.as_deref().unwrap(), None, true).unwrap();
        let loom = content::list(crash).entries.into_iter().find(|e| e.project_id.as_deref() == Some("loom-api")).expect("loom still installed");
        assert!(!loom.enabled, "a transitive dependency keeps the user's disabled state");
        install(&cat, &paths, crash, "loom-api", None, true).unwrap();
        assert!(missing_requirements(&cat, &content::list(crash)).is_empty(), "explicitly installing it again fixes the crash");

        let custom = runtime.block_on(core.launch_check("custom-java")).unwrap();
        assert!(custom.problems.iter().any(|p| p.id == crate::preflight::CheckId::JavaTooOld));
        let hog = runtime.block_on(core.launch_check("memory-hog")).unwrap();
        assert!(hog.problems.iter().any(|p| p.id == crate::preflight::CheckId::MemoryAboveRam));
        assert!(runtime.block_on(core.launch_check("empty-instance")).unwrap().problems.is_empty(), "a healthy instance launches without a dialog");

        // Java management is fully exercised offline: every Mojang runtime the platform offers, and the
        // system-style installs in the layout that platform's real JDKs use.
        for component in demo_components() {
            let home = crate::java::runtime_home(&root.join("runtimes").join(component));
            assert!(home.join("release").exists(), "{component}");
            let java = crate::java::runtime_exe(&root.join("runtimes").join(component));
            assert!(java.is_file(), "{component} java at {}", java.display());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert!(java.metadata().unwrap().permissions().mode() & 0o111 != 0, "demo runtime java carries the exec bit, like a real downloaded runtime");
            }
        }
        // Mojang publishes no jre-legacy/alpha/beta for macOS arm64, so the demo generates none there.
        assert_eq!(root.join("runtimes/jre-legacy").exists(), cfg!(windows), "legacy runtimes exist exactly on Windows");
        let detected = crate::java_manage::detect(java_detection_input(&paths));
        assert!(detected.len() >= 5, "{detected:?}");
        assert!(detected.iter().any(|j| j.major == 25 && j.source == "JAVA_HOME"));
        assert!(detected.iter().any(|j| j.major == 8), "a Java 8 JDK (Zulu 8 on macOS, Liberica on Windows): {detected:?}");
        assert_eq!(java_requirement("1.8.9").unwrap().major_version, 8);
        assert_eq!(java_requirement("26.4-snapshot-2").unwrap().component, "java-runtime-epsilon");
        // The first cleanup removes the 4 debris files, plus on Windows the two demo runtimes no instance uses
        // (7 files each). macOS only generates the runtimes its instances actually reference.
        let mut freed = crate::gc::clean_store(&paths).unwrap();
        freed += crate::gc::clean_game_files(&paths).unwrap();
        assert_eq!(freed.files, if cfg!(windows) { 4 + 2 * 7 } else { 4 });
        assert!(!root.join("store/zz/orphan-mod.jar").exists());
        assert!(!root.join("runtimes/orphan-runtime").exists());
        assert!(root.join("runtimes/java-runtime-epsilon").exists(), "a referenced runtime survives cleanup");
        if cfg!(windows) {
            assert!(!root.join("runtimes/java-runtime-alpha").exists() && !root.join("runtimes/java-runtime-beta").exists());
        }

        // Generated pack instances start one pack version behind; updating replaces pack files but not user files.
        let kitchen = instances.iter().find(|i| i.config.name == "Kitchen Sink").unwrap();
        let user_mod = kitchen.game_dir().join("mods/user-choice.jar");
        std::fs::write(&user_mod, b"user jar").unwrap();
        let update = check_modpack_update(&cat, kitchen).unwrap().expect("generated kitchen sink is behind");
        assert!(update.changes.iter().any(|c| c.action == ChangeAction::Add));
        assert!(update.changes.iter().any(|c| c.action == ChangeAction::Remove));
        let updated = apply_modpack_update(&cat, &paths, kitchen, &update.new_version_id, &silent).unwrap();
        assert_eq!(updated.config.modpack.as_ref().unwrap().version, update.new_version_number);
        assert!(user_mod.exists(), "a mod the user added is kept");
        assert!(updated.game_dir().join("config/user-added.toml").exists(), "a config the user added is kept");

        // A demo .mrpack round-trip still identifies catalog files locally instead of asking Modrinth.
        let pack = root.join("kitchen.mrpack");
        crate::mrpack::export(&updated, &pack, &crate::mrpack::ExportOptions::default()).unwrap();
        let imported = import_modpack(&cat, &paths, &pack, &silent).unwrap();
        assert!(content::list(&imported).entries.iter().any(|e| e.project_id.is_some() && e.version_id.is_some()));

        assert!(generate(&root, false).is_err(), "existing demo data needs --force");
        generate(&root, true).unwrap();
        std::fs::remove_file(root.join(MARKER)).unwrap();
        assert!(generate(&root, true).is_err(), "never replaces a folder without the marker");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn curseforge_demo_flows_work_offline() {
        let root = std::env::temp_dir().join(format!("ferro-demo-cf-{}", uuid::Uuid::new_v4().simple()));
        generate(&root, false).unwrap();
        let paths = Paths { root: root.clone() };
        let cat = Catalog::load(&paths).unwrap();
        let silent: ProgressFn = std::sync::Arc::new(|_, _, _| {});
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();

        // Search and lookups are per source.
        let cf = cat.search(Source::Curseforge, "", "mod", Some("26.3"), &["fabric"], 0, 50);
        assert!(cf.total_hits >= 3 && cf.hits.iter().all(|h| h.project_id.starts_with("cf:")), "{cf:?}");
        assert!(cat.search(Source::Modrinth, "", "mod", None, &[], 0, 1000).hits.iter().all(|h| !h.project_id.starts_with("cf:")));
        assert_eq!(cat.search(Source::Curseforge, "", "modpack", None, &[], 0, 20).total_hits, 2);
        let anvil = cat.find_project(Source::Curseforge, CF_LIBRARY).unwrap();
        let numeric = curseforge::numeric_id(&anvil.hit.project_id).unwrap().to_string();
        assert_eq!(cat.find_project(Source::Curseforge, &numeric).unwrap().hit.slug, CF_LIBRARY);
        assert!(cat.find_project(Source::Modrinth, CF_LIBRARY).is_err());
        assert!(anvil.to_project().website.is_some());

        // A mixed instance: CurseForge updates are found and applied like Modrinth ones.
        let instances = instance::list(&paths).unwrap();
        let mixed = instances.iter().find(|i| i.config.name == "Mixed Sources").expect("mixed instance");
        let entries = content::list(mixed).entries;
        assert!(entries.iter().any(|e| e.source() == Some(Source::Curseforge)) && entries.iter().any(|e| e.source() == Some(Source::Modrinth) && e.project_id.is_some()));
        assert!(entries.iter().any(|e| e.project_id.as_deref() == Some(anvil.hit.project_id.as_str()) && e.dependency), "the CurseForge library came in as a dependency");
        assert!(check_updates(&cat, mixed).unwrap().iter().any(|u| u.project_id.starts_with("cf:")));
        rt.block_on(apply_updates_watched(&cat, &paths, mixed, &Watch::none(), &silent)).unwrap();
        assert!(!check_updates(&cat, mixed).unwrap().iter().any(|u| u.project_id.starts_with("cf:")));

        // The blocked project: without a folder to watch it fails with its page, and nothing changes.
        let blocked = cat.project(BLOCKED_SLUG).unwrap();
        let before = content::list(mixed).entries;
        let err = rt.block_on(install_watched(&cat, &paths, mixed, BLOCKED_SLUG, None, true, &Watch::none())).unwrap_err().to_string();
        assert!(err.contains("hand-delivered-") && err.contains("blocked"), "{err}");
        assert_eq!(content::list(mixed).entries.len(), before.len());

        // The demo operations stop with `NeedFiles` when a folder could be watched; the core does the waiting.
        let downloads = downloads_dir(&paths);
        let mut watch = Watch::none();
        watch.dirs = vec![downloads.clone()];
        let err = rt.block_on(install_watched(&cat, &paths, mixed, BLOCKED_SLUG, None, true, &watch)).unwrap_err();
        assert!(err.downcast_ref::<blocked::NeedFiles>().is_some_and(|n| n.0.len() == 1), "{err:#}");
        let core = crate::core::Core::new(Some(root.clone())).unwrap();

        // Cancelling while waiting leaves nothing behind.
        let mut watch = Watch::new(std::sync::Arc::new(|_, _| {}));
        watch.dirs = vec![downloads.clone()];
        watch.poll = Duration::from_millis(20);
        let canceller = watch.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            canceller.cancel();
        });
        let err = rt.block_on(core.install_content(&mixed.id, BLOCKED_SLUG, None, &watch, &silent)).unwrap_err();
        assert!(blocked::is_cancelled(&err), "{err:#}");
        assert!(std::fs::read_dir(blocked::staging_dir(&paths)).map(|d| d.flatten().all(|e| e.file_name() == ".lock")).unwrap_or(true), "only the staging lock file is left");
        assert_eq!(content::list(mixed).entries.len(), before.len());
        assert!(!std::fs::read_dir(mixed.game_dir().join("mods")).unwrap().flatten().any(|f| f.file_name().to_string_lossy().starts_with("hand-delivered")));

        // "Downloading" it (copying from demo/blocked into the watched folder) lets the install finish.
        let reports = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(usize, usize)>::new()));
        let log = reports.clone();
        let mut watch = Watch::new(std::sync::Arc::new(move |files: &[BlockedFile], _: &[PathBuf]| {
            log.lock().unwrap().push((files.len(), files.iter().filter(|f| f.found).count()));
        }));
        watch.dirs = vec![downloads.clone()];
        watch.poll = Duration::from_millis(20);
        let (from, to) = (blocked_source_dir(&paths), downloads.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            for f in std::fs::read_dir(&from).unwrap().flatten().filter(|f| f.file_name().to_string_lossy().ends_with(".jar")) {
                std::fs::copy(f.path(), to.join(f.file_name())).unwrap();
            }
        });
        let manifest = rt.block_on(core.install_content(&mixed.id, BLOCKED_SLUG, None, &watch, &silent)).unwrap();
        let entry = manifest.entries.iter().find(|e| e.project_id.as_deref() == Some(blocked.hit.project_id.as_str())).expect("blocked mod installed");
        assert!(entry.url.is_none() && entry.path(&mixed.game_dir()).exists());
        assert_eq!(*reports.lock().unwrap(), [(1, 0), (1, 1)]);
        assert!(std::fs::read_dir(&downloads).unwrap().count() > 0, "the downloads folder is only read");

        // The generated CurseForge pack is one version behind; its update adds the blocked file.
        let frontier = instances.iter().find(|i| i.config.name == "Forgotten Frontier").expect("CurseForge pack instance");
        assert!(frontier.config.modpack.as_ref().and_then(|m| m.project_id.as_deref()).is_some_and(curseforge::is_curseforge));
        let update = check_modpack_update(&cat, frontier).unwrap().expect("pack update");
        assert!(update.changes.iter().any(|c| c.action == ChangeAction::Add && c.path.contains("hand-delivered")), "{:?}", update.changes);
        let updated = rt.block_on(core.apply_modpack_update(&frontier.id, &update.new_version_id, &watch, &silent)).unwrap();
        assert!(content::list(&updated).entries.iter().any(|e| e.project_id.as_deref() == Some(blocked.hit.project_id.as_str())));

        // CurseForge modpacks install from the catalog and import from a CurseForge zip.
        let quest = rt.block_on(install_modpack_watched(&cat, &paths, "cobble-quest", None, &Watch::none(), &silent)).unwrap();
        assert!(content::list(&quest).entries.iter().all(|e| e.source() == Some(Source::Curseforge)));
        let zip = root.join("demo").join("cobble-quest-curseforge.zip");
        let imported = rt.block_on(import_modpack_watched(&cat, &paths, &zip, &Watch::none(), &silent)).unwrap();
        assert_eq!(imported.config.name, "Cobble Quest (zip)");
        assert!(imported.game_dir().join("config/cobble-quest.toml").exists() && imported.game_dir().join("options.txt").exists());
        let imported_entries = content::list(&imported).entries;
        assert!(!imported_entries.is_empty() && imported_entries.iter().all(|e| e.source() == Some(Source::Curseforge) && e.version_id.is_some()));

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dates_are_civil() {
        assert_eq!(date(0), "2026-12-01T12:00:00Z");
        assert_eq!(date(1), "2026-11-30T12:00:00Z");
        assert_eq!(date(335), "2025-12-31T12:00:00Z");
    }

    #[test]
    fn synthesized_vanilla_metadata_carries_truthful_macos_native_coverage() {
        use std::collections::HashSet;
        let env = crate::rules::Env { os_name: "osx", arch: "aarch64", os_version: (26, 1, 0), features: HashSet::new() };
        // Versions Mojang ships arm64 LWJGL natives for synthesize arm64 coverage, so the metadata-driven
        // gate passes them; everything pre-1.19 synthesizes x64-only metadata and is refused — through
        // `check_launchable` itself, the same mechanism the production launch path uses (host-gated).
        for supported in ["1.21.11", "1.19.2", "1.20.4", "26.3", "26.4-snapshot-2"] {
            assert_eq!(crate::version_support::macos_natives(&vanilla_json(supported), &env), crate::version_support::MacosNatives::Arm64, "{supported}");
        }
        for unsupported in ["1.18.2", "1.12.2", "1.8.9", "1.7.10", "b1.7.3", "3D Shareware v1.34", "1.14.2 Pre-Release 4"] {
            assert_eq!(crate::version_support::macos_natives(&vanilla_json(unsupported), &env), crate::version_support::MacosNatives::X64Only, "{unsupported}");
        }
        // Java requirements ride along: pre-1.19 versions reference the components Mojang never published
        // for Apple Silicon, which is why demo runtimes don't include them either.
        assert_eq!(vanilla_json("1.21.11").java_version.unwrap().component, "java-runtime-delta");
        assert_eq!(vanilla_json("1.8.9").java_version.unwrap().component, "jre-legacy");
    }

    /// On arm64 macOS the demo instances exercise the real version gate end to end: Old School is a
    /// blocking pre-launch problem (not a silent pass), and pre-1.19 instance creation is refused.
    #[cfg(target_os = "macos")]
    #[test]
    fn demo_instances_hit_the_real_version_gate() {
        let root = std::env::temp_dir().join(format!("ferro-demo-gate-{}", uuid::Uuid::new_v4().simple()));
        generate(&root, false).unwrap();
        let core = crate::Core::new(Some(root.clone())).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();

        let check = runtime.block_on(core.launch_check("old-school")).unwrap();
        let problem = check.problems.iter().find(|p| p.id == crate::preflight::CheckId::UnsupportedVersion).expect("1.8.9 is a blocking preflight problem");
        assert_eq!(problem.severity, crate::preflight::Severity::Blocking);
        assert!(problem.title.contains("1.8.9"), "{problem:?}");
        assert!(check.has_blocking());
        // Supported versions produce no refusal.
        let check = runtime.block_on(core.launch_check("speedrun-practice")).unwrap();
        assert!(check.problems.iter().all(|p| p.id != crate::preflight::CheckId::UnsupportedVersion), "{:?}", check.problems);

        // Creation is refused for proven-unsupported versions (the demo metadata always proves it offline)
        // and succeeds otherwise — the same behavior a real user sees, which is the point of the demo.
        let err = runtime.block_on(core.create_instance("GateCheck", "1.18.2", None, None)).unwrap_err();
        assert!(err.to_string().contains("can't run natively"), "{err:#}");
        assert!(runtime.block_on(core.create_instance("GateFine", "1.21.11", None, None)).is_ok());

        std::fs::remove_dir_all(root).unwrap();
    }
}
