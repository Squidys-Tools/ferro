//! Mods, resource packs and shader packs inside an instance.
//!
//! Files are downloaded once into a hash-addressed store (`<root>/store/ab/abcdef...`) and hard-linked into each
//! instance, so ten instances with Sodium share one copy on disk. `content.json` next to the instance records where
//! every file came from; files dropped in by hand are picked up and identified against Modrinth by hash.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use windows_sys::Wdk::System::SystemServices::RtlUpcaseUnicodeChar;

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
    #[serde(skip)]
    pub duplicate_disabled: bool,
    /// Installed automatically because another entry requires it; removed again when nothing needs it.
    pub dependency: bool,
    /// Project ids this entry requires.
    #[serde(default)]
    pub requires: Vec<String>,
    /// Loaders the installed version is published for; empty means unknown.
    #[serde(default)]
    pub loaders: Vec<String>,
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
    pub duplicate_disabled: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkippedUpdate {
    pub file_name: String,
    pub title: String,
    pub kind: ContentKind,
    pub project_id: String,
    pub reason: String,
}

#[derive(Debug)]
pub struct UpdateReport {
    pub manifest: ContentManifest,
    pub skipped: Vec<SkippedUpdate>,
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

/// Windows file lookups are case-insensitive. Match `CompareStringOrdinal(..., TRUE)`: uppercase each UTF-16
/// code unit with Windows' simple 1:1 table rather than Rust's Unicode lowercase (which folds `ß` to `ss`).
/// The folded key is only for comparison, never for the name shown or written.
fn file_key(name: &str) -> String {
    let wide: Vec<u16> = name.encode_utf16().map(|c| unsafe { RtlUpcaseUnicodeChar(c) }).collect();
    String::from_utf16(&wide).expect("1:1 UTF-16 uppercasing keeps valid surrogate pairs")
}

const DISABLED_KEY: &str = ".DISABLED";
const JAR_KEY: &str = ".JAR";
const ZIP_KEY: &str = ".ZIP";

pub(crate) fn has_disabled_suffix(name: &str) -> bool {
    file_key(name).ends_with(DISABLED_KEY)
}

#[derive(Debug)]
struct DiskFile {
    /// The real on-disk base name, without `.disabled` and without case folding it.
    file_name: String,
    /// The real on-disk file name, including `.disabled` when present.
    actual_name: String,
    enabled: bool,
    size: u64,
}

impl DiskFile {
    fn path(&self, game: &Path, kind: ContentKind) -> PathBuf {
        game.join(kind.dir()).join(&self.actual_name)
    }
}

fn file_title(file_name: &str) -> String {
    Path::new(file_name).file_stem().map_or_else(|| file_name.to_string(), |s| s.to_string_lossy().into_owned())
}

fn clear_identity(entry: &mut ContentEntry) {
    entry.title = file_title(&entry.file_name);
    entry.project_id = None;
    entry.version_id = None;
    entry.version_number = None;
    entry.sha512 = None;
    entry.url = None;
    entry.dependency = false;
    entry.requires.clear();
    entry.loaders.clear();
    entry.identified = false;
    entry.icon_url = None;
}

fn copy_identity(entry: &mut ContentEntry, source: &ContentEntry) {
    entry.title = source.title.clone();
    entry.project_id = source.project_id.clone();
    entry.version_id = source.version_id.clone();
    entry.version_number = source.version_number.clone();
    entry.sha512 = source.sha512.clone();
    entry.url = source.url.clone();
    entry.requires = source.requires.clone();
    entry.loaders = source.loaders.clone();
    entry.identified = source.identified;
    entry.icon_url = source.icon_url.clone();
}

fn hash_matches(entry: &ContentEntry, sha1: &str) -> bool {
    !entry.sha1.is_empty() && entry.sha1.eq_ignore_ascii_case(sha1)
}

fn manifest_identity<'a>(entries: &'a [ContentEntry], sha1: &str) -> Option<&'a ContentEntry> {
    entries.iter().find(|e| e.project_id.is_some() && hash_matches(e, sha1))
}

#[derive(Debug)]
pub(crate) struct ContentConflictError {
    kind: ContentKind,
    file_name: String,
}

impl std::fmt::Display for ContentConflictError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", conflict_message(self.kind, &self.file_name))
    }
}

impl std::error::Error for ContentConflictError {}

pub(crate) fn conflict_message(kind: ContentKind, file_name: &str) -> String {
    format!("Both {file_name} and {file_name}.disabled exist in {}; delete one of them in the folder first.", kind.dir())
}

pub(crate) fn conflict_error(kind: ContentKind, file_name: &str) -> anyhow::Error {
    ContentConflictError { kind, file_name: file_name.to_string() }.into()
}

fn ensure_not_conflicted(entry: &ContentEntry) -> Result<()> {
    if entry.duplicate_disabled {
        return Err(conflict_error(entry.kind, &entry.file_name));
    }
    Ok(())
}

pub(crate) fn is_content_conflict(err: &anyhow::Error) -> bool {
    err.downcast_ref::<ContentConflictError>().is_some()
}

fn place_on_disk(entry: &mut ContentEntry, disk: &DiskFile, sha1: Option<&str>, keep_identity: bool) {
    entry.file_name = disk.file_name.clone();
    entry.enabled = disk.enabled;
    entry.duplicate_disabled = false;
    entry.size = disk.size;
    if let Some(sha1) = sha1 {
        entry.sha1 = sha1.to_string();
    }
    if !keep_identity {
        clear_identity(entry);
    }
}

fn unknown_entry(kind: ContentKind, disk: &DiskFile, sha1: Option<&str>) -> ContentEntry {
    let mut entry = blank(kind);
    entry.file_name = disk.file_name.clone();
    entry.title = file_title(&disk.file_name);
    entry.enabled = disk.enabled;
    entry.sha1 = sha1.unwrap_or_default().to_string();
    entry.size = disk.size;
    entry
}

/// Reconciles the manifest with what's on disk: picks up new files, drops deleted ones, notices renames to/from
/// `.disabled`. Never touches the network or writes the manifest. When `x.jar` and `x.jar.disabled` both exist,
/// the enabled copy is the one row because that is what the game loads; it keeps the manifest identity only when
/// its own hash matches, and the stray disabled copy is only recorded as a conflict on that row.
fn reconcile_local(instance: &Instance, hash_new: bool) -> Result<ContentManifest> {
    let game = instance.game_dir();
    let manifest = load(instance);
    let mut on_disk: HashMap<(ContentKind, String, bool), DiskFile> = HashMap::new();
    let mut disk_states: HashMap<(ContentKind, String), u8> = HashMap::new();
    for kind in ContentKind::ALL {
        let Ok(entries) = std::fs::read_dir(game.join(kind.dir())) else { continue };
        for e in entries.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_file())) {
            let name = e.file_name();
            let Some(actual_name) = name.to_str().map(ToOwned::to_owned) else { continue };
            let (file_name, enabled) = if has_disabled_suffix(&actual_name) {
                (actual_name[..actual_name.len() - DISABLED.len()].to_string(), false)
            } else {
                (actual_name.clone(), true)
            };
            let key = file_key(&file_name);
            if !(key.ends_with(JAR_KEY) || key.ends_with(ZIP_KEY)) {
                continue;
            }
            let size = e.metadata().map(|m| m.len()).unwrap_or(0);
            on_disk.insert((kind, key.clone(), enabled), DiskFile { file_name, actual_name, enabled, size });
            *disk_states.entry((kind, key)).or_insert(0) |= if enabled { 1 } else { 2 };
        }
    }

    let original = manifest.entries;
    let mut enabled_rows = HashSet::new();
    for entry in original.iter().filter(|e| e.enabled) {
        enabled_rows.insert((entry.kind, file_key(&entry.file_name)));
    }

    let mut reconciled = Vec::new();
    let mut conflicts_done = HashSet::new();
    for entry in &original {
        let base = (entry.kind, file_key(&entry.file_name));
        let states = disk_states.get(&base).copied().unwrap_or(0);
        if states == 0 {
            continue;
        }
        if states == 3 {
            if conflicts_done.contains(&base) || (!entry.enabled && enabled_rows.contains(&base)) {
                continue;
            }
            let Some(disk) = on_disk.remove(&(base.0, base.1.clone(), true)) else { continue };
            on_disk.remove(&(base.0, base.1.clone(), false));
            let sha1 = download::sha1_file(&disk.path(&game, base.0))?;
            let keep_identity = hash_matches(entry, &sha1);
            let mut entry = entry.clone();
            place_on_disk(&mut entry, &disk, Some(&sha1), keep_identity);
            entry.duplicate_disabled = true;
            conflicts_done.insert(base);
            reconciled.push(entry);
            continue;
        }
        // With only one copy on disk, a manual rename keeps the row's identity as before.
        let state_bit = if entry.enabled { 1 } else { 2 };
        let wanted = if states & state_bit != 0 { entry.enabled } else { !entry.enabled };
        let Some(disk) = on_disk.remove(&(base.0, base.1.clone(), wanted)) else { continue };
        let mut entry = entry.clone();
        place_on_disk(&mut entry, &disk, None, true);
        reconciled.push(entry);
    }

    for ((kind, key, _), disk) in on_disk {
        let both = disk_states.get(&(kind, key)).copied().unwrap_or(0) == 3;
        if both && !disk.enabled {
            continue;
        }
        let sha1 = if hash_new || both { Some(download::sha1_file(&disk.path(&game, kind))?) } else { None };
        let mut entry = unknown_entry(kind, &disk, sha1.as_deref());
        entry.duplicate_disabled = both;
        if !disk.enabled
            && let Some(hash) = sha1.as_deref()
            && let Some(source) = manifest_identity(&original, hash)
        {
            copy_identity(&mut entry, source);
        }
        reconciled.push(entry);
    }
    reconciled.sort_by_key(|e| (e.kind as u8, e.title.to_lowercase()));
    Ok(ContentManifest { entries: reconciled })
}

pub(crate) fn sync_local(instance: &Instance) -> Result<ContentManifest> {
    reconcile_local(instance, true)
}

/// The read-only reconciliation preflight uses: deleted files disappear, `.disabled` renames are honoured, and
/// newly dropped files stay unknown (and therefore unwarned about). Only the `x.jar`/`x.jar.disabled` ambiguity
/// is hashed, because that hash decides which identity is honest.
pub(crate) fn reconcile_for_preflight(instance: &Instance) -> Result<ContentManifest> {
    reconcile_local(instance, false)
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
        duplicate_disabled: false,
        dependency: false,
        requires: vec![],
        loaders: vec![],
        identified: false,
        icon_url: None,
    }
}


/// Required project dependencies of a version, using the same rule as installation: required dependencies are
/// recorded/installed; optional, embedded and incompatible entries are not requirements. `requires` stores project
/// ids, so a rare dependency pinned only by version id cannot be represented without another lookup.
pub(crate) fn required_dependencies(version: &Version) -> Vec<String> {
    version
        .dependencies
        .iter()
        .filter(|d| d.dependency_type == DependencyType::Required)
        .filter_map(|d| d.project_id.clone())
        .collect()
}

/// Dependency metadata learned as a side effect of an update check. `None` fields mean the installed manifest
/// already had a value; concurrent writers keep their newer value either way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MetadataBackfill {
    file_name: String,
    sha1: String,
    project_id: String,
    version_id: String,
    requires: Option<Vec<String>>,
    loaders: Option<Vec<String>>,
}

/// Finds loaders/requirements missing from a manifest written before they were recorded. The version must be the
/// exact installed one; update checks already fetch those versions opportunistically, so preflight itself never
/// has to ask Modrinth.
pub(crate) fn metadata_backfill(entry: &ContentEntry, version: &Version) -> Option<MetadataBackfill> {
    if entry.project_id.as_deref() != Some(version.project_id.as_str()) || entry.version_id.as_deref() != Some(version.id.as_str()) {
        return None;
    }
    let requires = if entry.requires.is_empty() {
        let requires = required_dependencies(version);
        (!requires.is_empty()).then_some(requires)
    } else {
        None
    };
    let loaders = (entry.loaders.is_empty() && !version.loaders.is_empty()).then(|| version.loaders.clone());
    if requires.is_none() && loaders.is_none() {
        return None;
    }
    Some(MetadataBackfill {
        file_name: entry.file_name.clone(),
        sha1: entry.sha1.clone(),
        project_id: version.project_id.clone(),
        version_id: version.id.clone(),
        requires,
        loaders,
    })
}

/// Applies metadata patches to a fresh read of content.json and returns whether it wrote anything. Update checks
/// spend seconds in network requests after their first manifest read; merging here keeps another process's enabled,
/// dependency, title, or file-list changes instead of writing the stale in-memory manifest back over them.
pub(crate) fn save_metadata_backfills(instance: &Instance, backfills: &[MetadataBackfill]) -> Result<bool> {
    if backfills.is_empty() {
        return Ok(false);
    }
    let mut manifest = load(instance);
    let mut changed = false;
    for patch in backfills {
        let Some(entry) = manifest.entries.iter_mut().find(|e| {
            e.project_id.as_deref() == Some(patch.project_id.as_str())
                && e.version_id.as_deref() == Some(patch.version_id.as_str())
                && file_key(&e.file_name) == file_key(&patch.file_name)
                && e.sha1 == patch.sha1
        }) else {
            continue;
        };
        if entry.requires.is_empty()
            && let Some(requires) = &patch.requires
        {
            entry.requires = requires.clone();
            changed = true;
        }
        if entry.loaders.is_empty()
            && let Some(loaders) = &patch.loaders
        {
            entry.loaders = loaders.clone();
            changed = true;
        }
    }
    if changed {
        save(instance, &manifest)?;
    }
    Ok(changed)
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
                    e.loaders = v.loaders.clone();
                    e.requires = required_dependencies(v);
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

    for p in &planned {
        if let Some(old) = manifest.entries.iter().find(|e| e.project_id.as_ref() == Some(&p.version.project_id)) {
            ensure_not_conflicted(old)?;
        }
    }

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
        // Replacing an entry keeps how it was installed unless the user explicitly asked for it now. An explicit
        // install of the requested project is also the fix offered for a disabled dependency, so it re-enables that
        // file; transitive dependencies and updates deliberately keep the user's enabled/disabled choice.
        let (dependency, enabled) = match existing {
            Some(i) => {
                let old = manifest.entries.remove(i);
                let _ = std::fs::remove_file(old.path(&game));
                (old.dependency && (p.dependency || !explicit), old.enabled || (explicit && !p.dependency))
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
            duplicate_disabled: false,
            dependency,
            requires: p.requires,
            loaders: p.version.loaders.clone(),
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
    let matches = |e: &ContentEntry| e.kind == kind && e.file_name == file_name;
    // The enabled copy is the logical entry; a conflicted pair must be resolved in the folder first.
    let i = manifest
        .entries
        .iter()
        .position(|e| matches(e) && e.enabled)
        .or_else(|| manifest.entries.iter().position(matches))
        .with_context(|| format!("{file_name} is not installed"))?;
    ensure_not_conflicted(&manifest.entries[i])?;
    let mut removed = vec![manifest.entries.remove(i)];
    loop {
        let needed: HashSet<&String> = manifest.entries.iter().flat_map(|e| &e.requires).collect();
        let orphan = manifest.entries.iter().position(|e| e.dependency && e.project_id.as_ref().is_some_and(|p| !needed.contains(p)));
        match orphan {
            Some(i) => removed.push(manifest.entries.remove(i)),
            None => break,
        }
    }
    if let Some(conflicted) = removed.iter().find(|e| e.duplicate_disabled) {
        return Err(conflict_error(conflicted.kind, &conflicted.file_name));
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
    let index = manifest
        .entries
        .iter()
        .position(|e| e.kind == kind && e.file_name == file_name && e.enabled != enabled)
        .or_else(|| manifest.entries.iter().position(|e| e.kind == kind && e.file_name == file_name))
        .with_context(|| format!("{file_name} is not installed"))?;
    let entry = &mut manifest.entries[index];
    ensure_not_conflicted(entry)?;
    if entry.enabled != enabled {
        let from = entry.path(&game);
        entry.enabled = enabled;
        let to = entry.path(&game);
        if to.exists() {
            let name = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| file_name.to_string());
            bail!("{name} already exists; remove one copy first");
        }
        std::fs::rename(&from, &to)?;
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
    let mut latest_versions = HashMap::new();
    for kind in ContentKind::ALL {
        let entries: Vec<&ContentEntry> = manifest.entries.iter().filter(|e| e.kind == kind && e.project_id.is_some()).collect();
        let hashes: Vec<String> = entries.iter().map(|e| e.sha1.clone()).collect();
        let latest = mr.latest_by_hash(&hashes, kind.loaders(&instance.config.loader), &[game_version]).await?;
        for e in entries {
            if let Some(v) = latest.get(&e.sha1).filter(|v| Some(&v.id) != e.version_id.as_ref()) {
                candidates.push((e.clone(), v.clone()));
            }
        }
        latest_versions.extend(latest);
    }
    let projects: HashSet<String> = candidates.iter().map(|(_, v)| v.project_id.clone()).collect();
    let mut version_lists = HashMap::new();
    for project in projects {
        version_lists.insert(project.clone(), mr.project_versions(&project, &[], &[]).await?);
    }

    // These responses are already here for update checking. When one describes the exact installed version, use it
    // to fill fields missing from older manifests instead of making preflight fetch metadata later. Merge those
    // patches into a fresh manifest read: the network window above is far too long to write the stale one back.
    let mut backfills = Vec::new();
    for entry in &manifest.entries {
        if let Some(version) = latest_versions.get(&entry.sha1)
            && let Some(patch) = metadata_backfill(entry, version)
        {
            backfills.push(patch);
        }
        if let Some(versions) = entry.project_id.as_ref().and_then(|id| version_lists.get(id))
            && let Some(version) = entry.version_id.as_deref().and_then(|id| versions.iter().find(|v| v.id == id))
            && let Some(patch) = metadata_backfill(entry, version)
        {
            backfills.push(patch);
        }
    }
    save_metadata_backfills(instance, &backfills)?;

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
                duplicate_disabled: e.duplicate_disabled,
            });
        }
    }
    Ok(updates)
}

/// Applies every available update (new required dependencies come along too).
pub async fn apply_updates(http: &reqwest::Client, paths: &Paths, instance: &Instance, progress: &ProgressFn) -> Result<UpdateReport> {
    let updates = check_updates(http, instance).await?;
    let total = updates.len() as u64;
    let mut skipped = Vec::new();
    for (i, u) in updates.iter().enumerate() {
        progress("updating", i as u64, total);
        if u.duplicate_disabled {
            skipped.push(SkippedUpdate {
                file_name: u.file_name.clone(),
                title: u.title.clone(),
                kind: u.kind,
                project_id: u.project_id.clone(),
                reason: conflict_message(u.kind, &u.file_name),
            });
            continue;
        }
        match install(http, paths, instance, Some(&u.project_id), Some(&u.new_version_id), false, progress).await {
            Ok(_) => {}
            Err(e) if is_content_conflict(&e) => skipped.push(SkippedUpdate {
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
    let manifest = sync(http, instance).await?;
    Ok(UpdateReport { manifest, skipped })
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
    fn version_metadata_records_required_dependencies_and_backfills_only_the_exact_version() {
        let dependency = |project_id: Option<&str>, dependency_type: DependencyType| crate::modrinth::Dependency {
            version_id: None,
            project_id: project_id.map(str::to_string),
            dependency_type,
        };
        let mut v = version("v1", "2026-11-20T00:00:00Z");
        v.loaders = vec!["fabric".into()];
        v.dependencies = vec![
            dependency(Some("required-lib"), DependencyType::Required),
            dependency(Some("optional-lib"), DependencyType::Optional),
            dependency(Some("embedded-lib"), DependencyType::Embedded),
            dependency(Some("incompatible-lib"), DependencyType::Incompatible),
            dependency(None, DependencyType::Required),
        ];
        assert_eq!(required_dependencies(&v), ["required-lib"]);

        let e = ContentEntry { project_id: Some("project".into()), version_id: Some("v1".into()), ..blank(ContentKind::Mod) };
        let patch = metadata_backfill(&e, &v).expect("exact installed version backfills");
        assert_eq!(patch.requires.as_deref(), Some(&["required-lib".to_string()][..]));
        assert_eq!(patch.loaders.as_deref(), Some(&["fabric".to_string()][..]));

        let other = ContentEntry { project_id: Some("project".into()), version_id: Some("v0".into()), ..blank(ContentKind::Mod) };
        assert!(metadata_backfill(&other, &v).is_none(), "never copy facts from a different installed version");
    }

    #[test]
    fn metadata_backfill_merges_into_a_concurrently_changed_manifest() {
        let dir = std::env::temp_dir().join(format!("ferro-content-backfill-{}", uuid::Uuid::new_v4().simple()));
        let inst = instance(&dir);
        let mut installed = entry("mod.jar", "project", false, &[]);
        installed.version_id = Some("v1".into());
        installed.sha1 = "abc".into();
        save(&inst, &ContentManifest { entries: vec![installed.clone()] }).unwrap();

        let mut v = version("v1", "2026-11-20T00:00:00Z");
        v.loaders = vec!["fabric".into()];
        v.dependencies = vec![crate::modrinth::Dependency { version_id: None, project_id: Some("required-lib".into()), dependency_type: DependencyType::Required }];
        let patch = metadata_backfill(&installed, &v).unwrap();

        // Another process writes the manifest between the update check's first read and its post-network save.
        let mut concurrent = load(&inst);
        concurrent.entries[0].enabled = false;
        concurrent.entries[0].dependency = true;
        concurrent.entries[0].title = "Concurrent title".into();
        concurrent.entries[0].version_number = Some("concurrent".into());
        save(&inst, &concurrent).unwrap();

        assert!(save_metadata_backfills(&inst, std::slice::from_ref(&patch)).unwrap());
        let merged = load(&inst);
        assert_eq!(merged.entries[0].requires, ["required-lib"]);
        assert_eq!(merged.entries[0].loaders, ["fabric"]);
        assert!(!merged.entries[0].enabled, "the concurrent enabled state is not clobbered");
        assert!(merged.entries[0].dependency, "the concurrent dependency state is not clobbered");
        assert_eq!(merged.entries[0].title, "Concurrent title");
        assert_eq!(merged.entries[0].version_number.as_deref(), Some("concurrent"));
        assert!(!save_metadata_backfills(&inst, &[patch]).unwrap(), "a second merge has nothing to write");
        std::fs::remove_dir_all(dir).unwrap();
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
    fn file_key_matches_windows_ordinal_ignore_case() {
        use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};

        fn equal_ordinal_ignore_case(a: &str, b: &str) -> bool {
            let a: Vec<u16> = a.encode_utf16().collect();
            let b: Vec<u16> = b.encode_utf16().collect();
            unsafe { CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1) == CSTR_EQUAL }
        }

        for (a, b) in [
            ("ẞ-mod.jar", "ß-mod.jar"),
            ("loom-api.jar", "LOOM-API.JAR"),
            ("loom-api-ünïcode.jar", "LOOM-API-ÜNÏCODE.JAR"),
        ] {
            assert_eq!(file_key(a) == file_key(b), equal_ordinal_ignore_case(a, b), "{a} vs {b}");
        }
        assert_ne!(file_key("ẞ-mod.jar"), file_key("ß-mod.jar"));
        assert_eq!(file_key("loom-api.jar"), file_key("LOOM-API.JAR"));
        assert_eq!(file_key("loom-api-ünïcode.jar"), file_key("LOOM-API-ÜNÏCODE.JAR"));
    }

    fn both_copies_instance(name: &str) -> (PathBuf, Instance, PathBuf) {
        let dir = std::env::temp_dir().join(format!("ferro-content-{name}-{}", uuid::Uuid::new_v4().simple()));
        let inst = instance(&dir);
        let mods = inst.game_dir().join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::write(mods.join("x.jar"), b"enabled").unwrap();
        std::fs::write(mods.join("x.jar.disabled"), b"disabled").unwrap();
        (dir, inst, mods)
    }

    #[test]
    fn local_sync_conflicted_copies_are_one_enabled_row() {
        let (dir, inst, mods) = both_copies_instance("conflict-row");
        let mut manifest_entry = entry("x.jar", "x", false, &["library"]);
        manifest_entry.loaders = vec!["fabric".into()];
        manifest_entry.sha1 = download::sha1_file(&mods.join("x.jar.disabled")).unwrap();
        save(&inst, &ContentManifest { entries: vec![manifest_entry] }).unwrap();

        let synced = sync_local(&inst).unwrap();
        assert_eq!(synced.entries.len(), 1, "the conflict is one row, not two");
        let row = &synced.entries[0];
        assert_eq!(row.file_name, "x.jar");
        assert!(row.enabled);
        assert!(row.duplicate_disabled);
        assert_eq!(row.sha1, download::sha1_file(&mods.join("x.jar")).unwrap());
        assert_eq!(row.project_id, None, "different bytes cannot keep the manifest identity");
        assert!(row.requires.is_empty() && row.loaders.is_empty());

        std::fs::write(mods.join("x.jar"), b"disabled").unwrap();
        let synced = sync_local(&inst).unwrap();
        assert_eq!(synced.entries.len(), 1);
        assert!(synced.entries[0].duplicate_disabled);
        assert_eq!(synced.entries[0].project_id.as_deref(), Some("x"), "matching enabled bytes keep the manifest identity");
        assert_eq!(synced.entries[0].requires, ["library"]);
        assert_eq!(synced.entries[0].loaders, ["fabric"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn conflicted_toggle_and_remove_are_refused_without_touching_either_copy() {
        let (dir, inst, mods) = both_copies_instance("toggle-remove");
        save(&inst, &ContentManifest { entries: vec![entry("x.jar", "x", false, &[])] }).unwrap();
        let want = conflict_message(ContentKind::Mod, "x.jar");

        let err = set_enabled(&inst, ContentKind::Mod, "x.jar", false).unwrap_err();
        assert_eq!(err.to_string(), want, "{err:#}");
        assert_eq!(std::fs::read(mods.join("x.jar")).unwrap(), b"enabled");
        assert_eq!(std::fs::read(mods.join("x.jar.disabled")).unwrap(), b"disabled");

        let err = remove(&inst, ContentKind::Mod, "x.jar").unwrap_err();
        assert_eq!(err.to_string(), want, "{err:#}");
        assert_eq!(std::fs::read(mods.join("x.jar")).unwrap(), b"enabled");
        assert_eq!(std::fs::read(mods.join("x.jar.disabled")).unwrap(), b"disabled");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn non_unicode_file_names_are_skipped_by_reconciliation() {
        use std::os::windows::ffi::OsStringExt;

        let dir = std::env::temp_dir().join(format!("ferro-content-surrogate-{}", uuid::Uuid::new_v4().simple()));
        let inst = instance(&dir);
        let mods = inst.game_dir().join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::write(mods.join("ok.jar"), b"ok").unwrap();
        let bad = std::ffi::OsString::from_wide(&[0xd800, 0x002e, 0x006a, 0x0061, 0x0072]);
        std::fs::write(mods.join(PathBuf::from(bad)), b"not unicode").unwrap();

        for manifest in [sync_local(&inst).unwrap(), reconcile_for_preflight(&inst).unwrap()] {
            assert_eq!(manifest.entries.len(), 1);
            assert_eq!(manifest.entries[0].file_name, "ok.jar");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn local_sync_matches_case_insensitively_and_keeps_the_disk_spelling() {
        let dir = std::env::temp_dir().join(format!("ferro-content-case-{}", uuid::Uuid::new_v4().simple()));
        let inst = instance(&dir);
        let mods = inst.game_dir().join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        let manifest_name = "loom-api-ünïcode-2.0.0.jar";
        let disk_name = "LOOM-API-ÜNÏCODE-2.0.0.JAR";
        std::fs::write(mods.join(disk_name), b"library").unwrap();
        save(&inst, &ContentManifest { entries: vec![entry(manifest_name, "loom-api", false, &[])] }).unwrap();

        let synced = sync_local(&inst).unwrap();
        assert_eq!(synced.entries.len(), 1, "a case-only rename must not drop the manifest entry");
        assert_eq!(synced.entries[0].file_name, disk_name, "comparison folding never rewrites the real name");
        assert_eq!(synced.entries[0].project_id.as_deref(), Some("loom-api"));
        assert!(synced.entries[0].enabled);

        std::fs::rename(mods.join(disk_name), mods.join(format!("{disk_name}.DISABLED"))).unwrap();
        let synced = sync_local(&inst).unwrap();
        assert_eq!(synced.entries.len(), 1);
        assert!(!synced.entries[0].enabled, "the disabled suffix is case-insensitive too");
        std::fs::remove_dir_all(dir).unwrap();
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
