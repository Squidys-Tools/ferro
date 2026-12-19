//! Modpacks. Modrinth's `.mrpack` is a zip with `modrinth.index.json` listing files to download, plus `overrides/`
//! (and `client-overrides/`) copied over the game directory; CurseForge zips (`cfpack`) resolve into the same `Pack`,
//! so install, import and updates (which replace only files in the old/new pack file sets) are shared.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};

use crate::cfpack;
use crate::content::{self, ContentKind, ContentManifest, Fetch, link_from_store, store_path};
use crate::curseforge::is_curseforge;
use crate::download::{self, ProgressFn};
use crate::instance::{self, Instance, InstanceConfig, Loader, ModpackInfo, version_component};
use crate::modrinth::{Project, Version, pick_version};
use crate::paths::Paths;
use crate::source::Sources;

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

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ChangeAction {
    Add,
    Update,
    Remove,
    /// The new pack wants this path, but an existing file there belongs to the user, so it stays untouched.
    Conflict,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModpackChange {
    pub action: ChangeAction,
    pub path: String,
}

/// A newer Modrinth pack version, with the files that applying it adds, replaces or removes.
#[derive(Debug, Clone, Serialize)]
pub struct ModpackUpdate {
    pub project_id: String,
    pub title: String,
    pub current_version: String,
    pub new_version_id: String,
    pub new_version_number: String,
    pub minecraft: String,
    pub loader: String,
    pub changes: Vec<ModpackChange>,
}

/// Choices for an export. Empty name/version fall back to the instance name and its pack version (or 1.0.0).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportOptions {
    pub name: String,
    pub version: String,
    /// config, defaultconfigs, kubejs and scripts.
    pub include_configs: bool,
    /// Files in mods/resourcepacks/shaderpacks that aren't referenced from Modrinth.
    pub include_local_files: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self { name: String::new(), version: String::new(), include_configs: true, include_local_files: true }
    }
}

/// A path inside the game directory. Rejects absolute paths, drive letters and `..`, so a pack can't write
/// anywhere outside its instance.
pub fn safe_relative(path: &str) -> Option<PathBuf> {
    // These paths are data from a modpack or launcher config, not host input: they are separator-agnostic, so a
    // backslash means a separator on every platform (exactly what Windows parsing already does). Without that,
    // `mods\..\evil` is a single harmless-looking component on POSIX and the traversal check below never sees
    // the `..`.
    if path.contains(':') {
        return None;
    }
    let normalized = path.replace('\\', "/");
    let mut out = PathBuf::new();
    for c in Path::new(&normalized).components() {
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

fn normalized_relative(path: &str) -> Result<String> {
    let rel = safe_relative(path).ok_or_else(|| anyhow!("unsafe modpack path: {path}"))?;
    Ok(rel.to_string_lossy().replace('\\', "/"))
}

fn diff_files(old: &HashMap<String, String>, new: &HashMap<String, String>) -> Vec<ModpackChange> {
    let mut changes = Vec::new();
    for (path, hash) in new {
        match old.get(path) {
            None => changes.push(ModpackChange { action: ChangeAction::Add, path: path.clone() }),
            Some(old) if old != hash => changes.push(ModpackChange { action: ChangeAction::Update, path: path.clone() }),
            Some(_) => {}
        }
    }
    for path in old.keys().filter(|p| !new.contains_key(*p)) {
        changes.push(ModpackChange { action: ChangeAction::Remove, path: path.clone() });
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    changes
}

fn is_content_path(path: &str) -> bool {
    safe_relative(path)
        .and_then(|rel| {
            rel.components()
                .next()
                .and_then(|c| c.as_os_str().to_str())
                .map(str::to_string)
        })
        .and_then(|d| ContentKind::from_dir(&d))
        .is_some()
}

fn entry_path(entry: &crate::content::ContentEntry) -> Option<String> {
    normalized_relative(&format!("{}/{}", entry.kind.dir(), entry.file_name)).ok()
}

fn disabled_path(path: &Path) -> PathBuf {
    let mut disabled = path.as_os_str().to_os_string();
    disabled.push(".disabled");
    PathBuf::from(disabled)
}

/// Paths an update may change. `owned` is the old pack's file set plus current content entries for projects the old
/// pack shipped (the file name may have changed when that mod was updated on its own). New-pack paths that already
/// exist without being owned are user files: they win, and the pack file is not installed there.
#[derive(Default)]
struct FilePlan {
    owned: HashSet<String>,
    install: HashSet<String>,
    conflicts: HashSet<String>,
}

impl FilePlan {
    fn touched(&self) -> HashSet<String> {
        self.owned.union(&self.install).cloned().collect()
    }
}

fn plan_update_files(
    game: &Path,
    old_files: &HashMap<String, String>,
    new_files: &HashMap<String, String>,
    manifest: &ContentManifest,
    pack_projects: &HashSet<String>,
) -> FilePlan {
    let mut plan = FilePlan {
        owned: old_files.keys().cloned().collect(),
        ..FilePlan::default()
    };
    for entry in &manifest.entries {
        if entry
            .project_id
            .as_ref()
            .is_some_and(|p| pack_projects.contains(p))
            && let Some(rel) = entry_path(entry)
        {
            plan.owned.insert(rel);
        }
    }
    for path in new_files.keys() {
        if plan.owned.contains(path) {
            plan.install.insert(path.clone());
            continue;
        }
        let Some(rel) = safe_relative(path) else {
            continue;
        };
        if game.join(&rel).exists() || game.join(disabled_path(&rel)).exists() {
            plan.conflicts.insert(path.clone());
        } else {
            plan.install.insert(path.clone());
        }
    }
    plan
}

fn mark_conflicts(changes: &mut [ModpackChange], plan: &FilePlan) {
    for change in changes {
        if change.action == ChangeAction::Add && plan.conflicts.contains(&change.path) {
            change.action = ChangeAction::Conflict;
        }
    }
}

/// Projects whose files the old pack shipped. The hash lookup is what still recognizes a pack mod after the user
/// updated that mod on its own and its file name changed; CurseForge packs name their projects outright.
async fn pack_projects(
    src: &Sources<'_>,
    old_pack: &Pack,
    old_files: &HashMap<String, String>,
    manifest: &ContentManifest,
) -> Result<HashSet<String>> {
    let mut projects: HashSet<String> = manifest
        .entries
        .iter()
        .filter(|e| entry_path(e).is_some_and(|rel| old_files.contains_key(&rel)))
        .filter_map(|e| e.project_id.clone())
        .collect();
    projects.extend(old_pack.files.iter().filter_map(|f| f.project.clone()));
    let hashes: Vec<String> = old_files
        .iter()
        .filter(|(path, hash)| is_content_path(path) && hash.len() == 40)
        .map(|(_, hash)| hash.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if !hashes.is_empty() {
        projects.extend(src.modrinth().versions_by_hash(&hashes).await?.into_values().map(|v| v.project_id));
    }
    Ok(projects)
}

fn legacy_pack_file_on_disk(game: &Path, path: &str, hash: &str) -> bool {
    let Some(rel) = safe_relative(path) else {
        return false;
    };
    [game.join(&rel), game.join(disabled_path(&rel))].iter().any(|candidate| {
        candidate.is_file()
            && download::sha1_file(candidate).is_ok_and(|disk| disk.eq_ignore_ascii_case(hash))
    })
}

fn owned_pack_files(
    game: &Path,
    old_files: &HashMap<String, String>,
    installed_paths: Option<&[String]>,
) -> HashMap<String, String> {
    let Some(paths) = installed_paths else {
        return old_files
            .iter()
            .filter(|(path, hash)| legacy_pack_file_on_disk(game, path, hash))
            .map(|(path, hash)| (path.clone(), hash.clone()))
            .collect();
    };
    let installed: HashSet<&str> = paths.iter().map(String::as_str).collect();
    old_files
        .iter()
        .filter(|(path, _)| installed.contains(path.as_str()))
        .map(|(path, hash)| (path.clone(), hash.clone()))
        .collect()
}

async fn owned_pack_files_async(game: PathBuf, old_files: HashMap<String, String>, installed: Option<Vec<String>>) -> Result<HashMap<String, String>> {
    Ok(tokio::task::spawn_blocking(move || owned_pack_files(&game, &old_files, installed.as_deref())).await?)
}

fn installed_paths(new_files: &HashMap<String, String>, plan: &FilePlan) -> Vec<String> {
    let mut paths: Vec<String> = new_files
        .keys()
        .filter(|path| plan.install.contains(*path))
        .cloned()
        .collect();
    paths.sort();
    paths
}

fn newer_pack_version<'a>(versions: &'a [Version], current_id: &str) -> Option<&'a Version> {
    let newest = pick_version(versions)?;
    (newest.id != current_id && content::version_is_newer(versions, current_id, newest))
        .then_some(newest)
}

fn content_mutation_paths(paths: &HashSet<String>) -> HashSet<PathBuf> {
    paths
        .iter()
        .filter(|path| is_content_path(path))
        .filter_map(|path| safe_relative(path))
        .collect()
}

const BACKUP_PREFIX: &str = ".pack-update-";
const JOURNAL_SUFFIX: &str = ".journal";
const OPERATION_LOCK_FILE: &str = ".pack-update.lock";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UpdateJournal {
    committed: bool,
    files: Vec<(String, bool)>,
    metadata: Vec<(String, bool)>,
}

fn normalized_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/")
}

fn journal_files(game: &Path, touched: &HashSet<String>) -> Result<Vec<(String, bool)>> {
    let mut paths: Vec<&String> = touched.iter().collect();
    paths.sort();
    let mut out = Vec::new();
    for path in paths {
        let rel = safe_relative(path).ok_or_else(|| anyhow!("unsafe modpack path: {path}"))?;
        for rel in [rel.clone(), disabled_path(&rel)] {
            out.push((normalized_path(&rel), game.join(&rel).exists()));
        }
    }
    Ok(out)
}

fn remove_if_exists(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn restore_entry(base: &Path, backup_root: &Path, path: &str, existed: bool) -> Result<()> {
    let rel = safe_relative(path)
        .ok_or_else(|| anyhow!("unsafe modpack path in update journal: {path}"))?;
    let target = base.join(&rel);
    let backup = backup_root.join(&rel);
    if existed {
        if backup.exists() {
            // Rename replaces an existing file in one step, so the target is never briefly missing. Never copy over
            // the target: that is not atomic and would write through a store hard link. On failure the backup stays.
            match std::fs::symlink_metadata(&target) {
                Ok(m) if m.is_dir() => remove_if_exists(&target)?,
                Ok(m) if m.permissions().readonly() => {
                    let mut perms = m.permissions();
                    #[allow(clippy::permissions_set_readonly_false)]
                    perms.set_readonly(false);
                    std::fs::set_permissions(&target, perms)?;
                }
                _ => {}
            }
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::rename(&backup, &target).with_context(|| format!("restoring `{path}`"))?;
        } else if !target.exists() {
            bail!("original `{path}` is missing from both the instance and the backup");
        }
    } else {
        remove_if_exists(&target)?;
    }
    Ok(())
}

fn rollback_entries(
    instance_dir: &Path,
    game_dir: &Path,
    backup_dir: &Path,
    journal: &UpdateJournal,
) -> Result<()> {
    let mut errors = Vec::new();
    for (path, existed) in &journal.metadata {
        if let Err(e) = restore_entry(instance_dir, &backup_dir.join("meta"), path, *existed) {
            errors.push(format!("{path}: {e:#}"));
        }
    }
    for (path, existed) in journal.files.iter().rev() {
        if let Err(e) = restore_entry(game_dir, &backup_dir.join("files"), path, *existed) {
            errors.push(format!("{path}: {e:#}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(anyhow!(
            "rollback did not fully restore the instance: {}. The backup was kept at {}",
            errors.join("; "),
            backup_dir.display()
        ))
    }
}

fn cleanup_backup(backup_dir: &Path, journal_path: &Path) -> Result<()> {
    if backup_dir.exists() {
        std::fs::remove_dir_all(backup_dir)
            .with_context(|| format!("removing {}", backup_dir.display()))?;
    }
    remove_if_exists(journal_path)
}

pub(crate) struct InstanceOperationLock {
    _file: crate::filelock::FileLock,
}

pub(crate) fn try_lock_instance_operation(instance_dir: &Path) -> Result<Option<InstanceOperationLock>> {
    let path = instance_dir.join(OPERATION_LOCK_FILE);
    crate::filelock::try_lock_file(&path)
        .map(|lock| lock.map(|lock| InstanceOperationLock { _file: lock }))
        .with_context(|| format!("opening {}", path.display()))
}

pub(crate) fn lock_instance_operation(instance: &Instance) -> Result<InstanceOperationLock> {
    try_lock_instance_operation(&instance.dir)?.ok_or_else(|| {
        anyhow!(
            "another launcher process is updating or launching `{}`; try again when it finishes",
            instance.config.name
        )
    })
}

fn update_journals(instance_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(instance_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(BACKUP_PREFIX) && n.ends_with(JOURNAL_SUFFIX))
        })
        .collect()
}

pub(crate) fn has_update_journal(instance_dir: &Path) -> bool {
    !update_journals(instance_dir).is_empty()
}

fn backup_dir_for_journal(instance_dir: &Path, journal_path: &Path) -> Option<PathBuf> {
    let file_name = journal_path.file_name()?.to_str()?;
    let backup_name = file_name
        .strip_suffix(JOURNAL_SUFFIX)
        .filter(|name| name.starts_with(BACKUP_PREFIX))?;
    Some(instance_dir.join(backup_name))
}

struct UpdateBackup {
    dir: PathBuf,
    journal_path: PathBuf,
    instance_dir: PathBuf,
    game_dir: PathBuf,
    journal: UpdateJournal,
}

impl UpdateBackup {
    /// Writes a recovery journal, then moves every file the update may replace or remove aside. A locked destination
    /// fails here, before any replacement is written; anything already moved is put straight back.
    fn create(instance: &Instance, touched: &HashSet<String>) -> Result<Self> {
        let backup_name = format!("{BACKUP_PREFIX}{}", uuid::Uuid::new_v4().simple());
        let dir = instance.dir.join(&backup_name);
        std::fs::create_dir_all(dir.join("files"))?;
        std::fs::create_dir_all(dir.join("meta"))?;
        let journal_path = instance.dir.join(format!("{backup_name}{JOURNAL_SUFFIX}"));
        let journal = UpdateJournal {
            committed: false,
            files: journal_files(&instance.game_dir(), touched)?,
            metadata: ["content.json", "instance.toml"]
                .into_iter()
                .map(|name| (name.to_string(), instance.dir.join(name).exists()))
                .collect(),
        };
        crate::meta::write_json(&journal_path, &journal)?;
        let mut backup = Self {
            dir,
            journal_path,
            instance_dir: instance.dir.clone(),
            game_dir: instance.game_dir(),
            journal,
        };
        let result = (|| -> Result<()> {
            for (name, existed) in &backup.journal.metadata {
                if *existed {
                    let src = backup.instance_dir.join(name);
                    let dst = backup.dir.join("meta").join(name);
                    let bytes = std::fs::read(&src)?;
                    crate::fs::write_atomic(&dst, &bytes)?;
                }
            }
            let mut paths: Vec<&String> = touched.iter().collect();
            paths.sort();
            for path in paths {
                let rel =
                    safe_relative(path).ok_or_else(|| anyhow!("unsafe modpack path: {path}"))?;
                backup.move_out(rel.clone())?;
                backup.move_out(disabled_path(&rel))?;
            }
            Ok(())
        })();
        match result {
            Ok(()) => Ok(backup),
            Err(e) => Err(with_rollback(e, backup)),
        }
    }

    fn move_out(&mut self, rel: PathBuf) -> Result<()> {
        let src = self.game_dir.join(&rel);
        if src.exists() {
            if !src.is_file() {
                bail!("{} is a directory, not a pack file", src.display());
            }
            let backup = self.dir.join("files").join(&rel);
            std::fs::create_dir_all(backup.parent().expect("backup path has a parent"))?;
            std::fs::rename(&src, &backup).with_context(|| {
                format!(
                    "can't update `{}` while {} is in use; close the game first",
                    rel.display(),
                    src.display()
                )
            })?;
        }
        Ok(())
    }

    fn rollback(self) -> Result<()> {
        let result = rollback_entries(&self.instance_dir, &self.game_dir, &self.dir, &self.journal);
        if result.is_ok() {
            let _ = cleanup_backup(&self.dir, &self.journal_path);
        }
        result
    }

    fn mark_committed(&mut self) -> Result<()> {
        self.journal.committed = true;
        crate::meta::write_json(&self.journal_path, &self.journal)
    }

    fn commit(self) {
        let _ = cleanup_backup(&self.dir, &self.journal_path);
    }
}

fn with_rollback(error: anyhow::Error, backup: UpdateBackup) -> anyhow::Error {
    match backup.rollback() {
        Ok(()) => error,
        Err(rollback) => anyhow!("{error:#}; rollback failed: {rollback:#}"),
    }
}

fn recover_journal(instance_dir: &Path, journal_path: &Path) -> Result<()> {
    if !journal_path.is_file() {
        return Ok(());
    }
    let Some(backup_dir) = backup_dir_for_journal(instance_dir, journal_path) else {
        return Ok(());
    };
    let journal: UpdateJournal = crate::meta::read_json(journal_path)?;
    if !journal.committed {
        rollback_entries(
            instance_dir,
            &instance_dir.join("minecraft"),
            &backup_dir,
            &journal,
        )?;
    }
    cleanup_backup(&backup_dir, journal_path)
}

/// Recovers every interrupted update in one instance. The caller must hold the instance operation lock.
pub(crate) fn recover_instance_updates(instance_dir: &Path) -> Result<()> {
    for journal in update_journals(instance_dir) {
        let backup = backup_dir_for_journal(instance_dir, &journal).unwrap_or_else(|| journal.clone());
        if let Err(e) = recover_journal(instance_dir, &journal) {
            return Err(e.context(format!(
                "an interrupted modpack update could not be recovered; the backup is at {}",
                backup.display()
            )));
        }
    }
    Ok(())
}

/// Finishes interrupted modpack updates. Anything not marked committed is rolled back; committed updates only need
/// their backup cleaned up. Both directions are safe to repeat after a partially recovered crash. Journals whose
/// operation lock is still held belong to a live updater and are left alone.
pub(crate) fn recover_updates(paths: &Paths) -> Result<()> {
    let Ok(instances) = std::fs::read_dir(paths.instances()) else {
        return Ok(());
    };
    for instance in instances.flatten() {
        let dir = instance.path();
        if !dir.is_dir() || instance.file_name() == ".trash" || !has_update_journal(&dir) {
            continue;
        }
        let Some(_lock) = try_lock_instance_operation(&dir)? else {
            continue;
        };
        recover_instance_updates(&dir)?;
    }
    Ok(())
}

fn loader_text(loader: &Loader) -> String {
    match loader.kind_and_version() {
        Some((kind, version)) => format!("{} {version}", kind.as_str()),
        None => "vanilla".into(),
    }
}

/// A modpack resolved to concrete files, whatever its format (`.mrpack` or a CurseForge zip).
pub(crate) struct Pack {
    pub name: String,
    pub version: String,
    pub minecraft: String,
    pub loader: Loader,
    pub files: Vec<PackFile>,
    /// The zip holding the overrides.
    pub archive: PathBuf,
    /// Folders inside `archive` copied over the game directory, in order (later ones win).
    pub overrides: Vec<String>,
}

pub(crate) struct PackFile {
    /// Normalized game-relative path.
    pub path: String,
    /// What identifies the file when two pack versions are compared: its SHA-1, or `cf:<fileId>` when CurseForge
    /// publishes no hash.
    pub key: String,
    /// The project it comes from, when the pack says so (CurseForge packs do).
    pub project: Option<String>,
    /// What the file is, when the pack says so; recorded in `content.json` instead of looking it up by hash.
    pub identity: Option<Version>,
    pub fetch: Fetch,
}

const MRPACK_OVERRIDES: [&str; 2] = ["overrides", "client-overrides"];

/// The `.mrpack` index as a `Pack`: client files only, downloads only from the hosts the format allows.
fn mrpack_pack(index: Index, archive: &Path) -> Result<Pack> {
    let minecraft = index.dependencies.get("minecraft").context("modpack doesn't say which Minecraft version it needs")?.clone();
    version_component("Minecraft", &minecraft)?;
    let loader = loader_of(&index.dependencies)?;
    let mut files = Vec::new();
    for f in index.files.into_iter().filter(|f| f.env.as_ref().is_none_or(|e| e.client != "unsupported")) {
        let path = normalized_relative(&f.path)?;
        let url = f.downloads.iter().find(|u| allowed_url(u)).ok_or_else(|| anyhow!("{} has no download from an allowed host", f.path))?;
        let sha1 = f.hashes.get("sha1").ok_or_else(|| anyhow!("{} has no sha1", f.path))?.clone();
        let fetch = Fetch { url: url.clone(), sha1: sha1.clone(), sha512: f.hashes.get("sha512").cloned(), md5: None, fingerprint: None, size: f.file_size, blocked: None };
        files.push(PackFile { path, key: sha1, project: None, identity: None, fetch });
    }
    Ok(Pack {
        name: index.name,
        version: index.version_id,
        minecraft,
        loader,
        files,
        archive: archive.to_path_buf(),
        overrides: MRPACK_OVERRIDES.iter().map(|s| s.to_string()).collect(),
    })
}

/// Reads a pack archive of either format. CurseForge packs need the API to resolve their files.
pub(crate) async fn read_pack(src: &Sources<'_>, archive: &Path) -> Result<Pack> {
    let path = archive.to_path_buf();
    let format = tokio::task::spawn_blocking(move || -> Result<Result<Index, cfpack::Manifest>> {
        if cfpack::is_curseforge_pack(&path) { Ok(Err(cfpack::read_manifest(&path)?)) } else { Ok(Ok(read_index(&path)?)) }
    })
    .await??;
    match format {
        Ok(index) => mrpack_pack(index, archive),
        Err(manifest) => cfpack::resolve(src.curseforge()?, &manifest, archive).await,
    }
}

/// Final client-visible files of a pack (path -> key): listed files first, overrides winning.
async fn pack_files(pack: &Pack) -> Result<HashMap<String, String>> {
    let mut files: HashMap<String, String> = pack.files.iter().map(|f| (f.path.clone(), f.key.clone())).collect();
    let (archive, prefixes) = (pack.archive.clone(), pack.overrides.clone());
    let overrides = tokio::task::spawn_blocking(move || override_hashes(&archive, &prefixes)).await??;
    files.extend(overrides);
    Ok(files)
}

fn override_hashes(archive: &Path, prefixes: &[String]) -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    let mut zip = zip::ZipArchive::new(std::fs::File::open(archive)?)?;
    for prefix in prefixes {
        let prefix = format!("{}/", prefix.trim_end_matches('/'));
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i)?;
            let name = entry.name()?.into_owned();
            let Some(rel) = name.strip_prefix(&prefix).map(str::to_string) else { continue };
            if entry.is_dir() || rel.is_empty() {
                continue;
            }
            let rel = normalized_relative(&rel)?;
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            out.push((rel, hex::encode(sha1::Sha1::digest(&bytes))));
        }
    }
    Ok(out)
}

/// Puts a pack version's archive in the store (it may itself be a file CurseForge won't let us download).
async fn download_pack(src: &Sources<'_>, paths: &Paths, version: &Version, project: &Project, progress: &ProgressFn) -> Result<PathBuf> {
    let file = version
        .files
        .iter()
        .find(|f| f.filename.ends_with(".mrpack"))
        .or_else(|| is_curseforge(&version.id).then(|| version.primary_file()).flatten())
        .context("modpack version has no pack file")?;
    let fetch = Fetch::of_file(version, file, &project.title, project.website.as_deref());
    let sha1 = content::fetch_all(src, paths, vec![fetch], progress).await?.remove(0);
    Ok(store_path(paths, &sha1))
}

pub(crate) fn read_index(mrpack: &Path) -> Result<Index> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(mrpack).with_context(|| format!("opening {}", mrpack.display()))?)?;
    let mut text = String::new();
    zip.by_name(INDEX).context("not a Modrinth or CurseForge modpack (no modrinth.index.json or manifest.json)")?.read_to_string(&mut text)?;
    let index: Index = serde_json::from_str(&text).context("parsing modrinth.index.json")?;
    if index.format_version != 1 || index.game != "minecraft" {
        bail!("unsupported modpack format {} for {}", index.format_version, index.game);
    }
    Ok(index)
}

pub(crate) fn loader_of(deps: &HashMap<String, String>) -> Result<Loader> {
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

pub(crate) fn extract_overrides(archive: &Path, prefixes: &[String], game_dir: &Path) -> Result<()> {
    extract_overrides_except(archive, prefixes, game_dir, &HashSet::new())
}

fn extract_overrides_except(archive: &Path, prefixes: &[String], game_dir: &Path, skip: &HashSet<String>) -> Result<()> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(archive)?)?;
    // Later prefixes are applied after earlier ones so they win (client-overrides over overrides).
    for prefix in prefixes {
        let prefix = format!("{}/", prefix.trim_end_matches('/'));
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i)?;
            let name = entry.name()?.into_owned();
            let Some(rel) = name.strip_prefix(&prefix).map(str::to_string) else {
                continue;
            };
            if entry.is_dir() || rel.is_empty() {
                continue;
            }
            let normalized = normalized_relative(&rel)?;
            if skip.contains(&normalized) {
                continue;
            }
            let rel = safe_relative(&normalized)
                .ok_or_else(|| anyhow!("modpack override has an unsafe path: {rel}"))?;
            let out = game_dir.join(rel);
            std::fs::create_dir_all(out.parent().expect("joined path has a parent"))?;
            // Never truncate a hard link in place: the other link is often the shared store file.
            let _ = std::fs::remove_file(&out);
            std::io::copy(&mut entry, &mut std::fs::File::create(&out)?)?;
        }
    }
    Ok(())
}

/// Creates a new instance from a `.mrpack` or CurseForge modpack zip. On failure the half-made instance is removed
/// again (including when the user cancels waiting for files CurseForge won't let us download).
pub async fn import(src: &Sources<'_>, paths: &Paths, archive: &Path, name: Option<&str>, progress: &ProgressFn) -> Result<Instance> {
    let pack = read_pack(src, archive).await?;
    let mut installed_paths: Vec<String> = pack_files(&pack).await?.into_keys().collect();
    installed_paths.sort();
    let config = InstanceConfig {
        name: name.unwrap_or(&pack.name).to_string(),
        minecraft: pack.minecraft.clone(),
        loader: pack.loader.clone(),
        java: Default::default(),
        window: None,
        modpack: Some(ModpackInfo { name: pack.name.clone(), version: pack.version.clone(), project_id: None, version_id: None, icon_url: None, installed_paths: Some(installed_paths) }),
        group: None,
        created: 0,
    };
    // Everything is fetched before the instance exists, so a cancelled or failed download leaves nothing behind.
    let hashes = content::fetch_all(src, paths, pack.files.iter().map(|f| f.fetch.clone()).collect(), progress).await?;
    let instance = instance::create(paths, config)?;
    match populate(src, paths, &instance, &pack, &hashes).await {
        Ok(()) => Ok(instance),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&instance.dir);
            Err(e)
        }
    }
}

/// SHA-1 → what the pack says that file is.
fn known_identities(pack: &Pack, hashes: &[String]) -> HashMap<String, Version> {
    pack.files.iter().zip(hashes).filter_map(|(f, h)| f.identity.clone().map(|v| (h.clone(), v))).collect()
}

async fn populate(src: &Sources<'_>, paths: &Paths, instance: &Instance, pack: &Pack, hashes: &[String]) -> Result<()> {
    let game = instance.game_dir();
    let mut placements = Vec::new();
    for (f, sha1) in pack.files.iter().zip(hashes) {
        let rel = safe_relative(&f.path).ok_or_else(|| anyhow!("modpack file has an unsafe path: {}", f.path))?;
        placements.push((store_path(paths, sha1), game.join(rel)));
    }
    let (archive, prefixes) = (pack.archive.clone(), pack.overrides.clone());
    tokio::task::spawn_blocking(move || -> Result<()> {
        for (src, dest) in placements {
            link_from_store(&src, &dest)?;
        }
        extract_overrides(&archive, &prefixes, &game)
    })
    .await??;
    // Identifies every file (from the pack's own ids, else by hash), so updates and export work for pack content too.
    content::sync_known(src, instance, &known_identities(pack, hashes)).await?;
    Ok(())
}

/// Downloads a modpack from Modrinth or CurseForge (latest release unless a version is given) and creates an
/// instance from it.
pub async fn install_from_source(src: &Sources<'_>, paths: &Paths, project: &str, version: Option<&str>, progress: &ProgressFn) -> Result<Instance> {
    let project = src.project(project).await?;
    if project.project_type != "modpack" {
        bail!("{} is a {}, not a modpack", project.title, project.project_type);
    }
    let version = match version {
        Some(v) => src.version(v).await?,
        None => pick_version(&src.versions(&project.id, &[], None).await?).cloned().context("modpack has no versions")?,
    };
    if version.project_id != project.id {
        bail!("{} is not a version of {}", version.id, project.title);
    }
    let pack = download_pack(src, paths, &version, &project, progress).await?;
    let mut instance = import(src, paths, &pack, Some(&project.title), progress).await?;
    if let Some(info) = instance.config.modpack.as_mut() {
        info.project_id = Some(project.id);
        info.version_id = Some(version.id);
        info.icon_url = project.icon_url;
    }
    instance.save()?;
    Ok(instance)
}

/// The modpack project and current version id of an instance installed from Modrinth or CurseForge.
fn pack_origin(instance: &Instance) -> Result<(ModpackInfo, String, String)> {
    let info = instance.config.modpack.as_ref().context("not a modpack instance")?.clone();
    let (Some(project_id), Some(current_id)) = (info.project_id.clone(), info.version_id.clone()) else {
        bail!("only modpacks installed from Modrinth or CurseForge can be updated");
    };
    Ok((info, project_id, current_id))
}

/// Finds the newest release of the instance's modpack and compares its files with the installed version.
pub async fn check_update(src: &Sources<'_>, paths: &Paths, instance: &Instance, progress: &ProgressFn) -> Result<Option<ModpackUpdate>> {
    let (info, project_id, current_id) = pack_origin(instance)?;
    let project = src.project(&project_id).await?;
    if project.project_type != "modpack" {
        bail!("{} is a {}, not a modpack", project.title, project.project_type);
    }
    let versions = src.versions(&project.id, &[], None).await?;
    if versions.is_empty() {
        bail!("modpack has no versions");
    }
    let Some(newest) = newer_pack_version(&versions, &current_id).cloned() else {
        return Ok(None);
    };
    let current = src.version(&current_id).await?;
    let new_pack = read_pack(src, &download_pack(src, paths, &newest, &project, progress).await?).await?;
    let old_pack = read_pack(src, &download_pack(src, paths, &current, &project, progress).await?).await?;
    let (old_files, new_files) = (pack_files(&old_pack).await?, pack_files(&new_pack).await?);
    let manifest = content::sync(src, instance).await?;
    let old_files = owned_pack_files_async(instance.game_dir(), old_files, info.installed_paths.clone()).await?;
    let projects = pack_projects(src, &old_pack, &old_files, &manifest).await?;
    let plan = plan_update_files(&instance.game_dir(), &old_files, &new_files, &manifest, &projects);
    let mut changes = diff_files(&old_files, &new_files);
    mark_conflicts(&mut changes, &plan);
    Ok(Some(ModpackUpdate {
        project_id: project.id,
        title: project.title,
        current_version: info.version.clone(),
        new_version_id: newest.id,
        new_version_number: newest.version_number,
        minecraft: new_pack.minecraft.clone(),
        loader: loader_text(&new_pack.loader),
        changes,
    }))
}

/// Replaces every file that came from the old pack with the new version's files. Files at other paths - mods and
/// configs the user added - are not touched; when the new pack introduces a path the user already uses, the user's
/// file wins and the conflict is reported in the preview.
pub async fn apply_update(src: &Sources<'_>, paths: &Paths, instance: &Instance, new_version_id: &str, progress: &ProgressFn) -> Result<Instance> {
    if crate::instance::game_is_running(instance) {
        bail!("close `{}` before updating its modpack", instance.config.name);
    }
    let (info, project_id, current_id) = pack_origin(instance)?;
    let project = src.project(&project_id).await?;
    let newest = src.version(new_version_id).await?;
    if newest.project_id != project.id {
        bail!("{new_version_id} is not a version of {}", project.title);
    }
    let current = src.version(&current_id).await?;
    let new_archive = download_pack(src, paths, &newest, &project, progress).await?;
    let new_pack = read_pack(src, &new_archive).await?;
    let old_pack = read_pack(src, &download_pack(src, paths, &current, &project, progress).await?).await?;
    let (old_files, new_files) = (pack_files(&old_pack).await?, pack_files(&new_pack).await?);

    let manifest = content::sync(src, instance).await?;
    let old_files = owned_pack_files_async(instance.game_dir(), old_files, info.installed_paths.clone()).await?;
    let projects = pack_projects(src, &old_pack, &old_files, &manifest).await?;
    let plan = plan_update_files(&instance.game_dir(), &old_files, &new_files, &manifest, &projects);
    let touched = plan.touched();
    let content_paths = content_mutation_paths(&touched);

    // Replacement bytes are all in the store before the first instance file is moved (including files the user has
    // to download by hand; cancelling that leaves the instance as it was).
    let hashes = content::fetch_all(src, paths, new_pack.files.iter().map(|f| f.fetch.clone()).collect(), progress).await?;
    let mut placements = Vec::new();
    for (f, sha1) in new_pack.files.iter().zip(&hashes) {
        let rel = safe_relative(&f.path).ok_or_else(|| anyhow!("modpack file has an unsafe path: {}", f.path))?;
        placements.push((store_path(paths, sha1), instance.game_dir().join(rel), f.path.clone()));
    }
    let known = known_identities(&new_pack, &hashes);

    let block_instance = instance.clone();
    let game = instance.game_dir();
    let (archive, prefixes) = (new_pack.archive.clone(), new_pack.overrides.clone());
    let install = plan.install.clone();
    let conflicts = plan.conflicts.clone();
    let (mut backup, file_result) = tokio::task::spawn_blocking(move || -> Result<(UpdateBackup, Result<()>)> {
        let backup = UpdateBackup::create(&block_instance, &touched)?;
        let result = (|| -> Result<()> {
            for (src, dest, rel) in placements {
                if install.contains(&rel) {
                    link_from_store(&src, &dest)?;
                }
            }
            extract_overrides_except(&archive, &prefixes, &game, &conflicts)
        })();
        Ok((backup, result))
    })
    .await??;
    if let Err(e) = file_result {
        return Err(with_rollback(e, backup));
    }

    let installed_paths = installed_paths(&new_files, &plan);

    let content_result = async {
        content::forget_paths(instance, &content_paths)?;
        content::sync_known(src, instance, &known).await?;
        Ok::<(), anyhow::Error>(())
    }
    .await;
    if let Err(e) = content_result {
        return Err(with_rollback(e, backup));
    }

    let mut updated = instance.clone();
    updated.config.minecraft = new_pack.minecraft.clone();
    updated.config.loader = new_pack.loader.clone();
    updated.config.modpack = Some(crate::instance::ModpackInfo {
        name: project.title,
        version: newest.version_number,
        project_id: Some(project.id),
        version_id: Some(newest.id),
        icon_url: project.icon_url,
        installed_paths: Some(installed_paths),
    });
    if let Err(e) = updated.save().and_then(|_| backup.mark_committed()) {
        return Err(with_rollback(e, backup));
    }
    backup.commit();
    Ok(updated)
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
pub fn export(instance: &Instance, out: &Path, export_options: &ExportOptions) -> Result<()> {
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
        version_id: if export_options.version.is_empty() { cfg.modpack.as_ref().map_or("1.0.0".into(), |m| m.version.clone()) } else { export_options.version.clone() },
        name: if export_options.name.is_empty() { cfg.name.clone() } else { export_options.name.clone() },
        summary: None,
        files,
        dependencies,
    };

    let tmp = out.with_extension("mrpack.part");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?);
    let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    zip.start_file(INDEX, options)?;
    zip.write_all(&serde_json::to_vec_pretty(&index)?)?;

    let mut override_dirs: Vec<PathBuf> = if export_options.include_configs { EXPORT_DIRS.iter().map(|d| game.join(d)).collect() } else { Vec::new() };
    if export_options.include_local_files {
        override_dirs.extend(ContentKind::ALL.iter().map(|k| game.join(k.dir())));
    }
    let mut overrides: Vec<PathBuf> = Vec::new();
    for dir in override_dirs {
        for entry in walkdir::WalkDir::new(&dir).into_iter().filter_map(|e| e.ok()).filter(|e| e.file_type().is_file()) {
            let rel = entry.path().strip_prefix(&game).expect("walked inside game dir").to_path_buf();
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if !referenced.contains(&rel_str) && !content::has_disabled_suffix(&rel_str) {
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

    fn test_instance(root: &Path) -> Instance {
        let config = InstanceConfig {
            name: "t".into(),
            minecraft: "26.3".into(),
            loader: Loader::Fabric {
                version: "0.20.1".into(),
            },
            java: Default::default(),
            window: None,
            modpack: None,
            group: None,
            created: 0,
        };
        Instance {
            id: "t".into(),
            dir: root.join("instance"),
            config,
        }
    }

    #[test]
    fn export_excludes_disabled_files_case_insensitively() {
        let root = std::env::temp_dir().join(format!("ferro-mrpack-export-{}", uuid::Uuid::new_v4().simple()));
        let inst = test_instance(&root);
        let mods = inst.game_dir().join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::write(mods.join("x.jar"), b"enabled").unwrap();
        std::fs::write(mods.join("x.jar.DISABLED"), b"disabled").unwrap();
        let out = root.join("out.mrpack");

        export(&inst, &out, &ExportOptions::default()).unwrap();

        let mut zip = zip::ZipArchive::new(std::fs::File::open(&out).unwrap()).unwrap();
        let names = (0..zip.len()).map(|i| zip.by_index(i).unwrap().name().unwrap().to_string()).collect::<Vec<_>>();
        assert!(names.iter().any(|n| n == "overrides/mods/x.jar"), "{names:?}");
        assert!(!names.iter().any(|n| n.contains("x.jar.DISABLED") || n.contains("x.jar.disabled")), "{names:?}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_replaces_a_read_only_target_without_writing_through_its_hard_link() {
        let root = std::env::temp_dir().join(format!("ferro-mrpack-restore-{}", uuid::Uuid::new_v4().simple()));
        let base = root.join("instance");
        let backup = root.join("backup");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&backup).unwrap();
        std::fs::write(backup.join("instance.toml"), "original").unwrap();
        let store = root.join("store-object");
        std::fs::write(&store, "replacement").unwrap();
        std::fs::hard_link(&store, base.join("instance.toml")).unwrap();
        let mut perms = std::fs::metadata(&store).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&store, perms).unwrap();

        restore_entry(&base, &backup, "instance.toml", true).unwrap();

        assert_eq!(std::fs::read_to_string(base.join("instance.toml")).unwrap(), "original");
        assert_eq!(std::fs::read_to_string(&store).unwrap(), "replacement");
        assert!(!backup.join("instance.toml").exists());
        let mut perms = std::fs::metadata(&store).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        let _ = std::fs::set_permissions(&store, perms);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn update_backup_rolls_back_replacements_and_metadata() {
        let root = std::env::temp_dir().join(format!(
            "ferro-mrpack-backup-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let inst = test_instance(&root);
        let mods = inst.game_dir().join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::write(mods.join("old.jar"), "old bytes").unwrap();
        std::fs::create_dir_all(&inst.dir).unwrap();
        std::fs::write(
            inst.dir.join("instance.toml"),
            "name = 'before'
",
        )
        .unwrap();
        std::fs::write(inst.dir.join("content.json"), r#"{"entries":[]}"#).unwrap();
        let touched = HashSet::from(["mods/old.jar".to_string(), "mods/new.jar".to_string()]);
        let backup = UpdateBackup::create(&inst, &touched).unwrap();
        assert!(
            !mods.join("old.jar").exists(),
            "the original is moved aside before mutation"
        );
        std::fs::write(mods.join("old.jar"), "partial replacement").unwrap();
        std::fs::write(mods.join("new.jar"), "partial addition").unwrap();
        std::fs::write(inst.dir.join("content.json"), r#"{"entries":[broken]"#).unwrap();
        backup.rollback().unwrap();
        assert_eq!(
            std::fs::read_to_string(mods.join("old.jar")).unwrap(),
            "old bytes"
        );
        assert!(!mods.join("new.jar").exists());
        assert_eq!(
            std::fs::read_to_string(inst.dir.join("content.json")).unwrap(),
            r#"{"entries":[]}"#
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn update_plan_owns_a_pack_project_after_its_file_name_changed() {
        let root = std::env::temp_dir().join(format!(
            "ferro-mrpack-plan-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let game = root.join("minecraft");
        let old_files = HashMap::from([("mods/foo-1.jar".to_string(), "old".to_string())]);
        let new_files = HashMap::from([("mods/foo-3.jar".to_string(), "new".to_string())]);
        let entry = crate::content::ContentEntry {
            file_name: "foo-2.jar".into(),
            project_id: Some("foo".into()),
            ..crate::content::blank(ContentKind::Mod)
        };
        let manifest = ContentManifest {
            entries: vec![entry],
        };
        let projects = HashSet::from(["foo".to_string()]);
        let plan = plan_update_files(&game, &old_files, &new_files, &manifest, &projects);
        assert!(
            plan.owned.contains("mods/foo-2.jar"),
            "the individually updated jar is still pack-owned"
        );
        assert!(
            plan.touched().contains("mods/foo-2.jar"),
            "it is removed instead of duplicating foo-3.jar"
        );
        assert!(plan.install.contains("mods/foo-3.jar"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn update_plan_preserves_and_reports_user_files_at_new_pack_paths() {
        let root = std::env::temp_dir().join(format!(
            "ferro-mrpack-conflict-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let game = root.join("minecraft");
        std::fs::create_dir_all(game.join("config")).unwrap();
        std::fs::write(game.join("config/user.toml"), "user").unwrap();
        let old_files = HashMap::new();
        let new_files = HashMap::from([("config/user.toml".to_string(), "pack".to_string())]);
        let plan = plan_update_files(
            &game,
            &old_files,
            &new_files,
            &ContentManifest { entries: vec![] },
            &HashSet::new(),
        );
        assert!(plan.conflicts.contains("config/user.toml"));
        assert!(!plan.install.contains("config/user.toml"));
        let mut changes = diff_files(&old_files, &new_files);
        mark_conflicts(&mut changes, &plan);
        assert_eq!(changes[0].action, ChangeAction::Conflict);
        assert_eq!(
            std::fs::read_to_string(game.join("config/user.toml")).unwrap(),
            "user"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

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

    #[test]
    fn rollback_reports_locked_restores_and_keeps_backup() {
        let root = std::env::temp_dir().join(format!(
            "ferro-mrpack-lock-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let inst = test_instance(&root);
        let mods = inst.game_dir().join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::create_dir_all(&inst.dir).unwrap();
        std::fs::write(mods.join("old.jar"), "old bytes").unwrap();
        std::fs::write(inst.dir.join("instance.toml"), "name = 'before'\n").unwrap();
        std::fs::write(inst.dir.join("content.json"), r#"{"entries":[]}"#).unwrap();
        let touched = HashSet::from(["mods/old.jar".to_string(), "mods/new.jar".to_string()]);
        let backup = UpdateBackup::create(&inst, &touched).unwrap();
        std::fs::write(mods.join("old.jar"), "locked replacement").unwrap();
        let locked = crate::testutil::HeldFile::hold(&mods.join("old.jar"));
        let err = backup.rollback().unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("rollback did not fully restore"), "{text}");
        assert!(text.contains("backup was kept at"), "{text}");
        let journal = std::fs::read_dir(&inst.dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(JOURNAL_SUFFIX))
            })
            .expect("journal is kept");
        let backup_dir = std::fs::read_dir(&inst.dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .find(|p| {
                p.is_dir()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(BACKUP_PREFIX))
            })
            .expect("backup is kept");
        assert!(
            backup_dir
                .join("files")
                .join("mods")
                .join("old.jar")
                .exists()
        );
        drop(locked);
        recover_journal(&inst.dir, &journal).unwrap();
        assert_eq!(
            std::fs::read_to_string(mods.join("old.jar")).unwrap(),
            "old bytes"
        );
        assert!(!mods.join("new.jar").exists());
        assert!(!journal.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn interrupted_update_is_rolled_back_on_recovery() {
        let root = std::env::temp_dir().join(format!(
            "ferro-mrpack-recover-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let inst = test_instance(&root.join("instances"));
        let mods = inst.game_dir().join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::create_dir_all(&inst.dir).unwrap();
        std::fs::write(mods.join("old.jar"), "old bytes").unwrap();
        std::fs::write(inst.dir.join("instance.toml"), "name = 'before'\n").unwrap();
        std::fs::write(inst.dir.join("content.json"), r#"{"entries":[]}"#).unwrap();
        let touched = HashSet::from(["mods/old.jar".to_string(), "mods/new.jar".to_string()]);
        let backup = UpdateBackup::create(&inst, &touched).unwrap();
        std::fs::write(mods.join("old.jar"), "replacement").unwrap();
        std::fs::write(mods.join("new.jar"), "addition").unwrap();
        std::fs::write(inst.dir.join("content.json"), r#"{"entries":[broken]"#).unwrap();
        drop(backup);
        recover_updates(&crate::paths::Paths { root: root.clone() }).unwrap();
        assert_eq!(
            std::fs::read_to_string(mods.join("old.jar")).unwrap(),
            "old bytes"
        );
        assert!(!mods.join("new.jar").exists());
        assert_eq!(
            std::fs::read_to_string(inst.dir.join("content.json")).unwrap(),
            r#"{"entries":[]}"#
        );
        assert!(
            !std::fs::read_dir(&inst.dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .any(|e| {
                    e.file_name()
                        .to_str()
                        .is_some_and(|n| n.starts_with(BACKUP_PREFIX))
                })
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recovery_leaves_a_live_updaters_journal_alone() {
        let root = std::env::temp_dir().join(format!(
            "ferro-mrpack-active-recovery-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let inst = test_instance(&root.join("instances"));
        let mods = inst.game_dir().join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::create_dir_all(&inst.dir).unwrap();
        std::fs::write(mods.join("old.jar"), "old bytes").unwrap();
        std::fs::write(inst.dir.join("instance.toml"), "name = 'before'\n").unwrap();
        std::fs::write(inst.dir.join("content.json"), r#"{"entries":[]}"#).unwrap();
        let touched = HashSet::from(["mods/old.jar".to_string(), "mods/new.jar".to_string()]);
        let backup = UpdateBackup::create(&inst, &touched).unwrap();
        let journal_path = backup.journal_path.clone();
        let backup_dir = backup.dir.clone();
        std::fs::write(mods.join("old.jar"), "replacement").unwrap();
        std::fs::write(mods.join("new.jar"), "addition").unwrap();
        drop(backup);

        let operation_lock = try_lock_instance_operation(&inst.dir).unwrap().expect("first operation lock");
        assert!(try_lock_instance_operation(&inst.dir).unwrap().is_none(), "the lock is exclusive across opens");
        recover_updates(&crate::paths::Paths { root: root.clone() }).unwrap();
        assert_eq!(
            std::fs::read_to_string(mods.join("old.jar")).unwrap(),
            "replacement",
            "recovery must not roll back a journal owned by a live updater"
        );
        assert!(mods.join("new.jar").exists());
        assert!(journal_path.exists());
        assert!(backup_dir.exists());

        drop(operation_lock);
        recover_updates(&crate::paths::Paths { root: root.clone() }).unwrap();
        assert_eq!(
            std::fs::read_to_string(mods.join("old.jar")).unwrap(),
            "old bytes"
        );
        assert!(!mods.join("new.jar").exists());
        assert!(!journal_path.exists());
        assert!(!backup_dir.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn successive_updates_keep_conflicted_paths_user_owned() {
        let root = std::env::temp_dir().join(format!(
            "ferro-mrpack-successive-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let game = root.join("minecraft");
        std::fs::create_dir_all(game.join("config")).unwrap();
        std::fs::write(game.join("config/user.toml"), "user").unwrap();
        let v1 = HashMap::from([("mods/a.jar".to_string(), "a1".to_string())]);
        let mut installed_v1: Vec<String> = v1.keys().cloned().collect();
        installed_v1.sort();
        let v2 = HashMap::from([
            ("mods/a.jar".to_string(), "a2".to_string()),
            ("config/user.toml".to_string(), "pack".to_string()),
        ]);
        let empty = ContentManifest { entries: vec![] };
        let plan12 = plan_update_files(
            &game,
            &owned_pack_files(&game, &v1, Some(&installed_v1)),
            &v2,
            &empty,
            &HashSet::new(),
        );
        assert!(plan12.conflicts.contains("config/user.toml"));
        let installed_v2 = installed_paths(&v2, &plan12);
        assert!(!installed_v2.iter().any(|p| p == "config/user.toml"));
        let v3 = HashMap::from([("mods/a.jar".to_string(), "a3".to_string())]);
        let old_v2 = owned_pack_files(&game, &v2, Some(&installed_v2));
        assert!(!old_v2.contains_key("config/user.toml"));
        let plan23 = plan_update_files(&game, &old_v2, &v3, &empty, &HashSet::new());
        assert!(!plan23.owned.contains("config/user.toml"));
        assert!(
            !diff_files(&old_v2, &v3)
                .iter()
                .any(|c| c.path == "config/user.toml")
        );
        assert_eq!(
            std::fs::read_to_string(game.join("config/user.toml")).unwrap(),
            "user"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_missing_ownership_preserves_user_files_and_updates_unmodified_pack_files() {
        let root = std::env::temp_dir().join(format!(
            "ferro-mrpack-legacy-ownership-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let game = root.join("minecraft");
        std::fs::create_dir_all(game.join("config")).unwrap();
        std::fs::create_dir_all(game.join("mods")).unwrap();
        std::fs::write(game.join("config/user.toml"), "user").unwrap();
        std::fs::write(game.join("mods/a.jar"), "a1").unwrap();
        let sha = |bytes: &[u8]| hex::encode(sha1::Sha1::digest(bytes));
        let old_pack = HashMap::from([
            ("mods/a.jar".to_string(), sha(b"a1")),
            ("config/user.toml".to_string(), sha(b"pack")),
        ]);
        let new_pack = HashMap::from([
            ("mods/a.jar".to_string(), sha(b"a2")),
            ("config/user.toml".to_string(), sha(b"pack2")),
        ]);
        let empty = ContentManifest { entries: vec![] };

        let old_owned = owned_pack_files(&game, &old_pack, None);
        assert!(old_owned.contains_key("mods/a.jar"), "an unmodified legacy pack file stays pack-owned");
        assert!(!old_owned.contains_key("config/user.toml"), "a conflicted user file stays user-owned");
        let plan = plan_update_files(&game, &old_owned, &new_pack, &empty, &HashSet::new());
        assert!(plan.install.contains("mods/a.jar"));
        assert!(plan.conflicts.contains("config/user.toml"));
        assert!(!plan.install.contains("config/user.toml"));
        assert!(
            diff_files(&old_owned, &new_pack)
                .iter()
                .any(|c| c.path == "mods/a.jar" && c.action == ChangeAction::Update)
        );

        let without_config = HashMap::from([("mods/a.jar".to_string(), sha(b"a2"))]);
        assert!(
            !diff_files(&old_owned, &without_config)
                .iter()
                .any(|c| c.path == "config/user.toml"),
            "a user-owned path is not deleted when the pack drops it"
        );
        assert_eq!(
            std::fs::read_to_string(game.join("config/user.toml")).unwrap(),
            "user"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    fn version(id: &str, date: &str, kind: &str) -> Version {
        Version {
            id: id.into(),
            project_id: "pack".into(),
            name: id.into(),
            version_number: id.into(),
            version_type: kind.into(),
            game_versions: vec![],
            loaders: vec![],
            files: vec![],
            dependencies: vec![],
            date_published: date.into(),
        }
    }

    #[test]
    fn modpack_update_candidates_must_be_newer_than_the_installed_version() {
        let beta = version("beta", "2026-02-01T00:00:00Z", "beta");
        let release = version("release", "2026-01-01T00:00:00Z", "release");
        let old = version("old", "2025-12-01T00:00:00Z", "release");
        let versions = vec![beta, release, old];
        assert!(
            newer_pack_version(&versions, "beta").is_none(),
            "an older release must not downgrade a newer beta"
        );
        assert_eq!(
            newer_pack_version(&versions, "old").map(|v| v.id.as_str()),
            Some("release")
        );
    }
}
