//! Importing instances from other launchers.
//!
//! Detection and parsing are read-only. Importing copies the game data into a fresh ferro instance; content files
//! go through the hash-addressed store and are then hash-matched against Modrinth by the normal content sync.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
#[cfg(windows)]
use std::path::Prefix;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT};

use crate::content::{self, ContentEntry, ContentKind, link_from_store, store_path};
use crate::download::{self, ProgressFn};
use crate::instance::{self, Instance, InstanceConfig, JavaSettings, Loader, LoaderKind, Resolution};
use crate::local_content;
use crate::paths::Paths;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum ImportSource {
    Prism,
    Multimc,
    Curseforge,
    Official,
    Modrinth,
}

impl ImportSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Prism => "Prism Launcher",
            Self::Multimc => "MultiMC",
            Self::Curseforge => "CurseForge",
            Self::Official => "Minecraft Launcher",
            Self::Modrinth => "Modrinth App",
        }
    }
}

/// A directory or file link whose target is outside the root ferro follows automatically. `path` is relative to
/// the instance's game folder; `size` is the target tree's size unless the target is one ferro always refuses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportExternalLink {
    pub path: String,
    pub target: PathBuf,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub size_capped: bool,
    #[serde(default)]
    pub refused: bool,
}

/// One detected importable instance. `path`, `source_root` and `profile` are the locator; the rest is display data
/// for detection results and is parsed again at import time.
#[derive(Debug, Clone, Serialize)]
pub struct ImportCandidate {
    pub source: ImportSource,
    pub path: PathBuf,
    #[serde(default)]
    pub source_root: Option<PathBuf>,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub minecraft: String,
    #[serde(default)]
    pub loader: String,
    #[serde(default)]
    pub loader_version: Option<String>,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub external_links: Vec<ImportExternalLink>,
    #[serde(skip)]
    #[doc(hidden)]
    pub external_links_detected: bool,
    /// The exact external links the user approved, with the targets detection resolved. Importing never follows
    /// `include_external_links` alone: a link must be present here and still resolve to the same target.
    #[serde(default)]
    pub approved_external_links: Vec<ImportExternalLink>,
    #[serde(default)]
    pub include_external_links: bool,
    #[serde(default)]
    pub error: Option<String>,
}

impl<'de> Deserialize<'de> for ImportCandidate {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Wire {
            source: ImportSource,
            path: PathBuf,
            #[serde(default)]
            source_root: Option<PathBuf>,
            #[serde(default)]
            profile: Option<String>,
            #[serde(default)]
            name: String,
            #[serde(default)]
            minecraft: String,
            #[serde(default)]
            loader: String,
            #[serde(default)]
            loader_version: Option<String>,
            #[serde(default)]
            size: u64,
            #[serde(default)]
            warnings: Vec<String>,
            external_links: Option<Vec<ImportExternalLink>>,
            #[serde(default)]
            approved_external_links: Vec<ImportExternalLink>,
            #[serde(default)]
            include_external_links: bool,
            #[serde(default)]
            error: Option<String>,
        }

        let wire = Wire::deserialize(deserializer)?;
        let external_links_detected = wire.external_links.is_some();
        Ok(Self {
            source: wire.source,
            path: wire.path,
            source_root: wire.source_root,
            profile: wire.profile,
            name: wire.name,
            minecraft: wire.minecraft,
            loader: wire.loader,
            loader_version: wire.loader_version,
            size: wire.size,
            warnings: wire.warnings,
            external_links: wire.external_links.unwrap_or_default(),
            external_links_detected,
            approved_external_links: wire.approved_external_links,
            include_external_links: wire.include_external_links,
            error: wire.error,
        })
    }
}

impl ImportCandidate {
    /// Approves exactly the non-refused links detection found in this candidate. CLI callers use this immediately
    /// after their own detection run; UI selections serialize the same set explicitly.
    pub fn approve_detected_external_links(&mut self) {
        self.include_external_links = true;
        self.approved_external_links = self.external_links.iter().filter(|link| !link.refused).cloned().collect();
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportIssue {
    pub instance: String,
    pub message: String,
}

#[derive(Debug)]
pub struct ImportedInstance {
    pub instance: Instance,
    pub warnings: Vec<String>,
}

#[derive(Debug, Default)]
pub struct ImportReport {
    pub imported: Vec<ImportedInstance>,
    pub errors: Vec<ImportIssue>,
}

#[derive(Debug)]
struct ParsedImport {
    config: InstanceConfig,
    game_dir: Option<PathBuf>,
    cleanup: Option<ImportTempDir>,
    icon: Option<IconInput>,
    warnings: Vec<String>,
    size: u64,
    external_links: Vec<ImportExternalLink>,
}

/// Extraction scratch space for zip imports. Dropping it removes the directory on every success and error path.
#[derive(Debug)]
struct ImportTempDir {
    path: PathBuf,
}

impl ImportTempDir {
    fn new() -> Self {
        Self { path: std::env::temp_dir().join(format!("ferro-import-{}", uuid::Uuid::new_v4().simple())) }
    }
}

impl Drop for ImportTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[derive(Debug)]
enum IconInput {
    Path(PathBuf),
    Bytes(Vec<u8>),
}

pub(crate) fn loader_name(loader: &Loader) -> String {
    loader.kind_and_version().map_or("vanilla".into(), |(k, _)| k.as_str().into())
}

fn loader_version(loader: &Loader) -> Option<String> {
    loader.kind_and_version().map(|(_, v)| v.to_string())
}

fn candidate(source: ImportSource, path: PathBuf, source_root: Option<PathBuf>, profile: Option<String>, parsed: &ParsedImport) -> ImportCandidate {
    ImportCandidate {
        source,
        path,
        source_root,
        profile,
        name: parsed.config.name.clone(),
        minecraft: parsed.config.minecraft.clone(),
        loader: loader_name(&parsed.config.loader),
        loader_version: loader_version(&parsed.config.loader),
        size: parsed.size,
        warnings: parsed.warnings.clone(),
        external_links: parsed.external_links.clone(),
        external_links_detected: true,
        approved_external_links: Vec::new(),
        include_external_links: false,
        error: None,
    }
}

fn error_candidate(source: ImportSource, path: PathBuf, source_root: Option<PathBuf>, profile: Option<String>, message: &str) -> ImportCandidate {
    let name = if path.is_file() { path.file_stem() } else { path.file_name() }.and_then(|n| n.to_str()).unwrap_or("unknown").to_string();
    ImportCandidate {
        source,
        path,
        source_root,
        profile,
        name,
        minecraft: String::new(),
        loader: String::new(),
        loader_version: None,
        size: 0,
        warnings: Vec::new(),
        external_links: Vec::new(),
        external_links_detected: true,
        approved_external_links: Vec::new(),
        include_external_links: false,
        error: Some(message.to_string()),
    }
}

fn base_config(name: String, minecraft: String, loader: Loader) -> InstanceConfig {
    InstanceConfig { name, minecraft, loader, java: JavaSettings::default(), window: None, modpack: None, group: None, created: 0 }
}

const MAX_CONFIG_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ICON_BYTES: u64 = 1024 * 1024;
const ZIP_BOMB_MIN_SIZE: u64 = 16 * 1024 * 1024;
const ZIP_BOMB_RATIO: u64 = 200;
const MAX_ZIP_IMPORT_BYTES: u64 = 32 * 1024 * 1024 * 1024;
const FREE_SPACE_MARGIN_BYTES: u64 = 512 * 1024 * 1024;
const MEASURE_LINK_MAX_ENTRIES: usize = 10_000;
const MEASURE_LINK_MAX_DURATION: Duration = Duration::from_secs(2);
const LARGE_OFFICIAL_IMPORT_BYTES: u64 = 2 * 1024 * 1024 * 1024;

fn read_bytes_limited(path: &Path, limit: u64, what: &str) -> Result<Vec<u8>> {
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", display_path(path)))?;
    if file.metadata().with_context(|| format!("inspecting {}", display_path(path)))?.len() > limit {
        bail!("{what} {} is larger than {} MiB", display_path(path), limit / (1024 * 1024));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).with_context(|| format!("reading {}", display_path(path)))?;
    if bytes.len() as u64 > limit {
        bail!("{what} {} is larger than {} MiB", display_path(path), limit / (1024 * 1024));
    }
    Ok(bytes)
}

fn read_text_limited(path: &Path, limit: u64, what: &str) -> Result<String> {
    let bytes = read_bytes_limited(path, limit, what)?;
    String::from_utf8(bytes).with_context(|| format!("{what} {} is not UTF-8", display_path(path)))
}

/// Links imported content to the CurseForge projects the CurseForge app recorded in `minecraftinstance.json`
/// (`installedAddons[].addonID` and `installedFile.{id,fileName}`), matched by file name. Entries already linked to
/// a project are left alone. Returns how many entries were linked.
pub fn link_curseforge_addons(instance: &Instance, source_dir: &Path) -> Result<usize> {
    let path = source_dir.join("minecraftinstance.json");
    if !path.is_file() {
        return Ok(0);
    }
    let v: serde_json::Value = serde_json::from_str(&config_text(&path)?).context("parsing minecraftinstance.json")?;
    let mut addons = std::collections::HashMap::new();
    for addon in v.get("installedAddons").and_then(|a| a.as_array()).into_iter().flatten() {
        let file = addon.get("installedFile");
        let project = addon.get("addonID").and_then(|x| x.as_u64()).and_then(|x| u32::try_from(x).ok());
        let file_id = file.and_then(|f| f.get("id")).and_then(|x| x.as_u64()).and_then(|x| u32::try_from(x).ok());
        let name = file.and_then(|f| f.get("fileName")).and_then(|x| x.as_str());
        if let (Some(project), Some(file_id), Some(name)) = (project, file_id, name) {
            let display = file.and_then(|f| f.get("displayName")).and_then(|x| x.as_str()).map(str::to_string);
            addons.insert(name.to_lowercase(), (project, file_id, display));
        }
    }
    if addons.is_empty() {
        return Ok(0);
    }
    let mut manifest = content::list(instance);
    let mut linked = 0;
    for e in manifest.entries.iter_mut().filter(|e| e.project_id.is_none()) {
        if let Some((project, file_id, display)) = addons.get(&e.file_name.to_lowercase()) {
            e.project_id = Some(crate::curseforge::prefixed(*project));
            e.version_id = Some(crate::curseforge::prefixed(*file_id));
            e.version_number = display.clone().or_else(|| e.version_number.clone());
            e.identified = true;
            linked += 1;
        }
    }
    if linked > 0 {
        content::save(instance, &manifest)?;
    }
    Ok(linked)
}

fn config_text(path: &Path) -> Result<String> {
    read_text_limited(path, MAX_CONFIG_BYTES, "launcher metadata")
}

/// Windows can't create these as file or folder names. Zip entries and launcher-configured paths are untrusted,
/// so reject them before joining anything to an instance directory.
fn valid_windows_name(name: &str) -> bool {
    if name.is_empty() || name.ends_with(' ') || name.ends_with('.') {
        return false;
    }
    if name.chars().any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*')) {
        return false;
    }
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ').to_ascii_uppercase();
    let reserved_device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].into_iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|suffix| suffix.len() == 1 && suffix.bytes().all(|b| b.is_ascii_digit() && b != b'0'))
        });
    !reserved_device
}

/// A relative path from an untrusted config. Rooted, drive-relative, UNC and parent traversing paths are all
/// rejected; `foo/bar` and `./foo` are fine.
fn config_relative_path(value: &str) -> Option<PathBuf> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    // The value is config data written by Windows launchers: backslashes are separators and drive/UNC spellings
    // must be refused on every host, so separators are normalized before parsing (see `mrpack::safe_relative`).
    let normalized = value.replace('\\', "/");
    let mut out = PathBuf::new();
    for component in Path::new(&normalized).components() {
        match component {
            Component::Normal(part) => {
                let part = part.to_str()?;
                if !valid_windows_name(part) {
                    return None;
                }
                out.push(part);
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

fn zip_windows_relative(path: &str) -> Option<PathBuf> {
    let rel = crate::mrpack::safe_relative(path)?;
    for component in rel.components() {
        let Component::Normal(part) = component else { return None };
        if !valid_windows_name(part.to_str()?) {
            return None;
        }
    }
    Some(rel)
}

fn canonical_or_absolute(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut missing = Vec::new();
    let mut existing = absolute.clone();
    loop {
        if let Ok(canonical) = std::fs::canonicalize(&existing) {
            let mut resolved = canonical;
            for component in missing.iter().rev() {
                resolved.push(component);
            }
            return resolved;
        }
        let Some(component) = existing.file_name().map(|name| name.to_os_string()) else { break };
        missing.push(component);
        if !existing.pop() {
            break;
        }
    }
    absolute
}

/// True when `path` itself is a symlink or junction (a name-surrogate reparse point). Such a folder never defines a
/// follow boundary: its target would silently become "inside the launcher".
fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// One filesystem location in the only representation import policy may compare. `locate` is the only resolving
/// constructor: it resolves the deepest existing ancestor to its final path (expanding 8.3 aliases and reparse
/// points), then re-appends the missing tail. `key` is the Windows case-folded form used for identity checks. Keep
/// this type private: serialized candidates and user input stay paths at the boundary, while every policy decision
/// inside the module receives an already-located value.
#[derive(Clone, Debug)]
struct Location {
    path: PathBuf,
    key: PathBuf,
}

impl Location {
    fn path(&self) -> &Path {
        &self.path
    }

    fn key(&self) -> &Path {
        &self.key
    }

    /// Joins below an already-located path without resolving the joined tail. Resolving it here would let a
    /// junction in the tail move the joined location somewhere else, so a boundary built with `join` would cover
    /// whatever the junction points at.
    fn join(&self, path: impl AsRef<Path>) -> Self {
        locate_final(&self.path.join(path))
    }
}

impl PartialEq for Location {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

impl Eq for Location {}

impl AsRef<Path> for Location {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}

impl std::hash::Hash for Location {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.key.hash(state);
    }
}

fn locate(path: &Path) -> Location {
    let path = canonical_or_absolute(path);
    let key = path_key(&path);
    Location { path, key }
}

/// Normalizes a path that is already a final detected/canonical target without resolving it again. This is only
/// for serialized approval fingerprints: resolving a stored target at import time would follow a replacement
/// junction and erase precisely the retargeting those fingerprints exist to reject.
fn locate_final(path: &Path) -> Location {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let key = path_key(&path);
    Location { path, key }
}

/// True when `link` is a symlink the platform itself ships: directly below `/` and owned by root. macOS
/// aliases `/var` → `/private/var`, `/etc` → `/private/etc` and `/tmp` → `/private/tmp`; modern Linux
/// distributions merge `/bin`/`/sbin`/`lib` into `/usr` the same way. These are the platform's own canonical
/// spellings, not user-controlled indirection: treating them as reparse points would mark every path spelled
/// through `$TMPDIR` (`/var/folders/…`) as a link, which is both wrong and noisy. A user cannot create or
/// replace root-owned entries in `/` without already having root, so ownership is the distinguishing test.
/// Deeper symlinks still count as reparse points even when root-owned (an installer-created link is exactly
/// the indirection the policy exists to surface).
#[cfg(unix)]
fn is_os_alias(link: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let is_root_child = link.parent().is_some_and(|parent| parent == Path::new("/"));
    is_root_child && std::fs::symlink_metadata(link).is_ok_and(|m| m.file_type().is_symlink() && m.uid() == 0)
}

/// The path with any OS-alias components replaced by their canonical targets, resolving aliases outermost-
/// first so `/var/x` becomes `/private/var/x`. Only direct children of `/` are expanded; everything else —
/// including user symlinks — is preserved, because this spelling feeds the reparse comparison.
#[cfg(unix)]
fn expand_os_aliases(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        out.push(component.as_os_str());
        if is_os_alias(&out)
            && let Ok(target) = std::fs::canonicalize(&out)
        {
            out = target;
        }
    }
    out
}

/// Whether a known link counts as user-controlled indirection. On Windows every symlink/junction counts.
/// On unix, platform-shipped root aliases do not (see `is_os_alias`). Kept as separate cfg'd helpers
/// rather than cfg'd blocks inside one function: with the unix block compiled out, the Windows shape
/// degenerates into a bool-literal branch that clippy's `needless_bool` fires on.
#[cfg(unix)]
fn link_is_user_indirection(link: &Path) -> bool {
    !is_os_alias(link)
}

#[cfg(windows)]
fn link_is_user_indirection(_link: &Path) -> bool {
    true
}

/// Whether an ancestor path component counts as user-controlled indirection for reparse detection.
fn counts_as_reparse_ancestor(ancestor: &Path) -> bool {
    is_link(ancestor) && link_is_user_indirection(ancestor)
}

/// Reparse detection intentionally compares the user-visible spelling with the final located target. This is the
/// one place where spelling is semantic: resolving the input would erase the junction/symlink being detected and
/// weaken the import security policy. `long_path_name` expands only spelling aliases, so `locate_final` preserves
/// the reparse spelling while normalising identity casing and separators. POSIX addition: platform-shipped root
/// aliases (`/var` → `/private/var`) are spelling, not indirection — they are expanded on both sides of the
/// comparison so an ordinary `$TMPDIR` path is not reported as going through a link.
fn uses_reparse_path(path: &Path, target: &Location) -> bool {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(unix)]
    let absolute = expand_os_aliases(&absolute);
    if absolute.ancestors().any(counts_as_reparse_ancestor) {
        return true;
    }
    let spelling = crate::fs::long_path_name(&absolute).unwrap_or(absolute);
    !same_path(&locate_final(&spelling), target)
}

/// Display text preserves a plain user-facing spelling rather than the canonical verbatim representation. It is
/// never used for identity or policy decisions.
pub fn display_path(path: &Path) -> String {
    let expanded = if path.is_absolute() {
        crate::fs::long_path_name(path).unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    };
    let text = expanded.to_string_lossy();
    let stripped = if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        text.into_owned()
    };
    #[cfg(windows)]
    {
        stripped.replace('/', "\\")
    }
    #[cfg(unix)]
    {
        stripped
    }
}

/// The logical name of a game root in `ImportExternalLink::path`: `.minecraft` for MultiMC/Prism, the profile or
/// instance folder name where the game folder is the instance folder itself.
fn game_root_logical(game: &Path) -> String {
    game.file_name().map_or_else(|| ".".to_string(), |n| n.to_string_lossy().into_owned())
}

/// Windows path identity uses the same simple UTF-16 uppercase folding as NTFS/`CompareStringOrdinal`, not Unicode
/// lowercase expansion. The key stays UTF-16 so names with unpaired surrogates (valid on NTFS) keep distinct keys.
/// `\\?\C:\` and `\\?\UNC\server` are spellings of `C:\` and `\\server`, so those prefixes are dropped. Other verbatim
/// prefixes such as `\\?\Volume{GUID}\` are the volume's only name and stay, so the key still parses as a prefix.
#[cfg(windows)]
fn path_key(path: &Path) -> PathBuf {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let backslash = u16::from(b'\\');
    let mut key: Vec<u16> =
        path.as_os_str().encode_wide().map(|unit| if unit == u16::from(b'/') { backslash } else { unit }).collect();
    crate::sys::windows_uppercase_units(&mut key);
    let verbatim: Vec<u16> = r"\\?\".encode_utf16().collect();
    let verbatim_unc: Vec<u16> = r"\\?\UNC\".encode_utf16().collect();
    if key.starts_with(&verbatim_unc) {
        // `\\?\UNC\server` -> `\\server`: keep two separators in place of the eight-unit prefix.
        key.splice(..verbatim_unc.len(), [backslash, backslash]);
    } else if key.starts_with(&verbatim)
        && key.get(4).is_some_and(|&unit| u8::try_from(unit).is_ok_and(|b| b.is_ascii_alphabetic()))
        && key.get(5) == Some(&u16::from(b':'))
    {
        key.drain(..verbatim.len());
    }
    PathBuf::from(std::ffi::OsString::from_wide(&key))
}

/// POSIX path identity: the platform case-fold key over the raw byte form. There are no verbatim or UNC
/// prefixes. Names that are not valid UTF-8 fold per valid span with invalid bytes passed through unchanged
/// (see `sys::fold_key_bytes`), so distinct byte strings keep distinct keys instead of collapsing into one
/// lossy replacement-character key. On macOS the non-UTF-8 case is armor only: APFS rejects such names.
#[cfg(unix)]
fn path_key(path: &Path) -> PathBuf {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let folded = crate::sys::fold_key_bytes(path.as_os_str().as_bytes());
    PathBuf::from(std::ffi::OsString::from_vec(folded))
}

fn same_path(a: &Location, b: &Location) -> bool {
    a.key() == b.key()
}

fn path_within(path: &Location, root: &Location) -> bool {
    path.key().starts_with(root.key())
}

/// A case-insensitive relative path for policy checks. Both sides are already located; the key still strips the
/// canonical verbatim prefix because `Path` treats that prefix as part of the path.
fn relative_path_within(path: &Location, root: &Location) -> Option<PathBuf> {
    path.key().strip_prefix(root.key()).ok().map(Path::to_path_buf)
}

fn path_overlaps(a: &Location, b: &Location) -> bool {
    path_within(a, b) || path_within(b, a)
}

#[cfg(windows)]
fn volume_key(path: &Location) -> String {
    let Some(Component::Prefix(prefix)) = path.key().components().next() else {
        return path.key().to_string_lossy().into_owned();
    };
    match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => format!("disk:{}", (letter as char).to_ascii_lowercase()),
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            format!("unc:{}\\{}", crate::sys::windows_uppercase(&server.to_string_lossy()), crate::sys::windows_uppercase(&share.to_string_lossy()))
        }
        other => format!("prefix:{other:?}"),
    }
}

/// Volume identity for hard-link and free-space decisions. POSIX has no drive letters; the honest test is the
/// filesystem id (`st_dev`) of the deepest existing ancestor of the located (already canonical) path. Two
/// caveats, both erring toward the safe direction: a mount point inside the not-yet-existing tail would make
/// the real device differ (then the keys compare *equal* while the volumes differ — hard links fail and fall
/// back to copying, and free-space validation double-checks one volume instead of splitting, never the
/// reverse); and a path with no existing ancestor falls back to the root device.
#[cfg(unix)]
fn volume_key(path: &Location) -> String {
    use std::os::unix::fs::MetadataExt;
    let mut probe = path.path().to_path_buf();
    loop {
        if let Ok(metadata) = std::fs::metadata(&probe) {
            #[cfg(target_os = "macos")]
            {
                return format!("dev:{}:{}", libc::major(metadata.dev() as libc::dev_t), libc::minor(metadata.dev() as libc::dev_t));
            }
            #[cfg(not(target_os = "macos"))]
            {
                return format!("dev:{}", metadata.dev());
            }
        }
        if !probe.pop() {
            return "dev:?".to_string();
        }
    }
}

fn same_volume(a: &Location, b: &Location) -> bool {
    volume_key(a) == volume_key(b)
}

fn free_space_near(path: &Path) -> Result<u64> {
    let mut probe = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    loop {
        if probe.exists() {
            if probe.is_file() && !probe.pop() {
                break;
            }
            return crate::fs::free_disk_space(&probe).with_context(|| format!("checking free disk space near {}", display_path(&probe)));
        }
        if !probe.pop() {
            break;
        }
    }
    crate::fs::free_disk_space(&probe).with_context(|| format!("checking free disk space near {}", display_path(&probe)))
}

/// True only for a volume's own root. Windows: a prefix followed by the root directory (`C:\`, `\\?\C:\`,
/// `\\server\share\`). POSIX: exactly `/` — the only shape with nothing but the root component.
fn is_volume_root(path: &Location) -> bool {
    let mut prefix = false;
    let mut root = false;
    for component in path.key().components() {
        match component {
            Component::Prefix(_) if !prefix && !root => prefix = true,
            Component::RootDir if !root => root = true,
            _ => return false,
        }
    }
    // Windows needs the prefix (a bare `\` is an incomplete root); POSIX has no prefixes, so the root alone
    // is the volume root. The cfg-free formulation: `prefix` is simply never true on unix.
    if cfg!(windows) { prefix && root } else { !prefix && root }
}

/// The shared shape of the sensitive-root tables: dedup by located key.
fn dedupe_locations(paths: Vec<PathBuf>) -> Vec<Location> {
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .map(|p| locate(&p))
        .filter(|p| seen.insert(p.key().to_path_buf()))
        .collect()
}

#[cfg(windows)]
fn user_root_paths() -> Vec<Location> {
    let mut roots = vec![PathBuf::from(r"C:\Users")];
    if let Some(profile) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
        if let Some(parent) = profile.parent() {
            roots.push(parent.to_path_buf());
        }
        roots.push(profile);
    }
    dedupe_locations(roots)
}

/// macOS equivalent of the Windows user-root table: `/Users` (the multi-user root) and the user's own home
/// directory. These must never be copied wholesale into an instance and never become follow boundaries.
/// (macOS has no `USERPROFILE`; `$HOME` is the one spelling.)
#[cfg(unix)]
fn user_root_paths() -> Vec<Location> {
    let mut roots = vec![PathBuf::from("/Users")];
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        if let Some(parent) = home.parent() {
            roots.push(parent.to_path_buf());
        }
        roots.push(home);
    }
    dedupe_locations(roots)
}

#[cfg(windows)]
fn system_root_paths() -> Vec<Location> {
    let mut roots = Vec::new();
    for (var, fallback) in [
        ("WINDIR", r"C:\Windows"),
        ("ProgramFiles", r"C:\Program Files"),
        ("ProgramFiles(x86)", r"C:\Program Files (x86)"),
        ("ProgramData", r"C:\ProgramData"),
    ] {
        roots.push(std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(fallback)));
    }
    dedupe_locations(roots)
}

/// macOS equivalent of the Windows system-directory table: OS-owned trees plus `/Applications` (the closest
/// analog of Program Files — user-managed, but copying it wholesale into an instance is never legitimate).
/// `/private` covers `/private/etc`, `/private/var` and `/private/tmp` at once; the `/etc`, `/var` and `/tmp`
/// spellings resolve into it, so one entry is enough. Exact-match semantics like on Windows: a target *inside*
/// these trees is not refused by this table (the boundary rules and launcher-state rules govern those).
#[cfg(unix)]
fn system_root_paths() -> Vec<Location> {
    dedupe_locations(
        ["/System", "/Library", "/private", "/usr", "/bin", "/sbin", "/Applications", "/opt"].iter().map(PathBuf::from).collect(),
    )
}

/// Returns true when `boundary` is equal to or an ancestor of a root that must never become an automatic-follow
/// boundary. Descendants of those roots are still valid boundaries; the target policy decides the rest.
fn forbidden_boundary_ancestor(boundary: &Location, ferro_root: Option<&Location>, destination: Option<&Location>) -> bool {
    if is_volume_root(boundary) {
        return true;
    }
    for root in user_root_paths() {
        if path_within(&root, boundary) {
            return true;
        }
    }
    for sensitive in [ferro_root, destination].into_iter().flatten() {
        if path_within(sensitive, boundary) {
            return true;
        }
    }
    false
}

/// Targets in this list are never copied or measured, even when the user explicitly asks for external links.
/// `destination` is absent during detection because the ferro instance has not been created yet.
fn forbidden_target_reason(target: &Location, ferro_root: Option<&Location>, destination: Option<&Location>, demo_root: Option<&Location>) -> Option<String> {
    if is_volume_root(target) {
        #[cfg(windows)]
        return Some("a drive or share root".into());
        #[cfg(unix)]
        return Some("the filesystem root".into());
    }
    #[cfg(windows)]
    let (multi_user, multi_user_reason, user_reason, system_reason) =
        (locate(Path::new(r"C:\Users")), "the Windows Users directory", "the Windows user profile root", "a Windows system directory");
    #[cfg(unix)]
    let (multi_user, multi_user_reason, user_reason, system_reason) =
        (locate(Path::new("/Users")), "the shared Users directory", "the user home directory", "an operating system directory");
    for root in user_root_paths() {
        if same_path(target, &root) {
            if same_path(&root, &multi_user) {
                return Some(multi_user_reason.into());
            }
            return Some(user_reason.into());
        }
    }
    for root in system_root_paths() {
        if same_path(target, &root) {
            return Some(system_reason.into());
        }
    }
    // Demo launcher fixtures live inside the demo ferro root so the offline demo can be self-contained. That one
    // tree is exempt from the ferro-root rule; real source links into ferro data remain forbidden.
    let demo_fixture = demo_root.is_some_and(|demo| path_within(target, &demo.join("import-sources")));
    if !demo_fixture
        && let Some(root) = ferro_root
        && path_overlaps(target, root) {
            return Some("the ferro data root".into());
        }
    if let Some(destination) = destination
        && path_overlaps(target, destination) {
            return Some("the destination instance".into());
        }
    None
}

const LAUNCHER_OR_BROWSER_STATE_REASON: &str = "a launcher application data root, browser state, or account data";

/// Chromium/Electron profile roots carry cookies, tokens and session databases. They use this pair of markers even
/// when the enclosing launcher is portable or installed somewhere outside the well-known `%APPDATA%` names.
fn chromium_profile_root(path: &Path) -> bool {
    path.join("Local State").is_file() && path.join("Local Storage").is_dir()
}

/// Application data roots for the launchers this module knows how to detect. The official launcher's `.minecraft`
/// is deliberately absent: it is a game root, not an Electron/launcher account store, and the file exclusions
/// below cover its credential files. CurseForge instance roots are `<app>/minecraft/Instances`, so the application
/// root is two levels up; Prism/MultiMC and Modrinth instance roots sit directly below theirs.
fn launcher_application_roots(demo_root: Option<&Path>) -> Vec<Location> {
    let (mmc_roots, cf_roots, _, modrinth_roots) = default_locations(demo_root);
    let mut roots = Vec::new();
    for (instances, _) in mmc_roots {
        if let Some(root) = instances.parent() {
            roots.push(root.to_path_buf());
        }
    }
    for instances in cf_roots {
        if let Some(root) = instances.parent().and_then(Path::parent) {
            roots.push(root.to_path_buf());
        }
    }
    for profiles in modrinth_roots {
        if let Some(root) = profiles.parent() {
            roots.push(root.to_path_buf());
        }
    }
    let mut seen = HashSet::new();
    roots
        .into_iter()
        .map(|p| locate(&p))
        .filter(|p| seen.insert(p.key().to_path_buf()))
        .collect()
}

/// A custom/portable Modrinth App root. `app.db` holds account/session state and `profiles` holds the instances
/// this module imports, so the pair is a much stronger signal than either name on its own.
fn modrinth_launcher_root(path: &Path) -> bool {
    path.join("app.db").is_file() && path.join("profiles").is_dir()
}

/// Browser or launcher state markers that corroborate a portable/custom application root. CurseForge is
/// deliberately absent here: its instance-container shape is the ambiguous part being corroborated.
fn chromium_or_launcher_state_root(path: &Path) -> bool {
    mmc_launcher_root(path) || chromium_profile_root(path) || modrinth_launcher_root(path)
}

/// A CurseForge application root in the real layout this module scans. The `minecraft\Instances` shape alone is
/// not enough: copied or backed-up instance trees have the same shape, and every copied instance carries its own
/// `minecraftinstance.json`, so that metadata is not independent evidence either. Require browser/launcher state
/// next to it. The default CurseForge location is covered separately by `launcher_application_roots`. A bare
/// `Instances` child remains too ambiguous to recognise structurally on a case-insensitive filesystem
/// (Prism/MultiMC use lowercase `instances`).
fn curseforge_launcher_root(path: &Path) -> bool {
    path.join("minecraft").join("Instances").is_dir() && chromium_or_launcher_state_root(path)
}

/// Broad roots are never recognised as launcher application roots, no matter what launcher markers they appear to
/// carry. They are already forbidden as link targets; treating them as overlapping launcher roots would make most
/// of the machine sensitive.
fn launcher_application_root_allowed(path: &Location) -> bool {
    !is_volume_root(path) && !user_root_paths().iter().any(|user_root| same_path(path, user_root))
}

/// Launcher application roots that can be recognised from their on-disk shape, without relying on the well-known
/// installation locations.
fn structural_launcher_application_root(path: &Path) -> bool {
    let location = locate(path);
    launcher_application_root_allowed(&location)
        && (chromium_or_launcher_state_root(location.path()) || curseforge_launcher_root(location.path()))
}

/// Any component that is browser profile state or a launcher account/credential file. Unlike a basename check,
/// this also catches files inside `Local Storage`, `IndexedDB`, and the other Chromium state directories.
fn path_has_browser_or_account_state_component(path: &Path) -> bool {
    path.components().any(|component| {
        let Component::Normal(name) = component else { return false };
        let name = name.to_string_lossy();
        chromium_state_dir(&name) || launcher_credential_file(&name)
    })
}

/// The canonical target of a reparse point must never cross into launcher accounts or browser/session state.
/// Inspect every component (so a link to `Local Storage\leveldb` or directly to `Local State` is caught) and
/// every ancestor (so portable launcher installs do not need to live at their hard-coded locations). Both sides
/// of a known launcher root overlap are sensitive: descending into the root exposes its state, while a target
/// above the root would recursively reach it. The official launcher's `.minecraft` remains a game root and is
/// deliberately not an application root here.
fn path_is_in_launcher_or_browser_state(canonical: &Location, launcher_roots: &[Location]) -> bool {
    path_has_browser_or_account_state_component(canonical.path())
        || canonical.path().ancestors().any(structural_launcher_application_root)
        || launcher_roots.iter().any(|root| path_overlaps(canonical, root))
}

fn push_launcher_root(roots: &mut Vec<Location>, root: Location) {
    if !roots.iter().any(|existing| same_path(existing, &root)) {
        roots.push(root);
    }
}

fn modrinth_root_from_profiles(path: &Path) -> Option<PathBuf> {
    if !path.file_name().is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("profiles")) {
        return None;
    }
    let root = path.parent()?;
    modrinth_launcher_root(root).then(|| root.to_path_buf())
}

fn mmc_root_from_instances(path: &Path) -> Option<PathBuf> {
    if !path.file_name().is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("instances")) {
        return None;
    }
    let root = path.parent()?;
    mmc_launcher_root(root).then(|| root.to_path_buf())
}

fn curseforge_root_from_instances(path: &Path) -> Option<PathBuf> {
    if !path.file_name().is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("instances")) {
        return None;
    }
    let parent = path.parent()?;
    let (root, real_shape) = if parent.file_name().is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("minecraft")) {
        (parent.parent()?, true)
    } else {
        (parent, false)
    };
    let corroborated = if real_shape {
        curseforge_launcher_root(root)
    } else {
        chromium_or_launcher_state_root(root)
    };
    corroborated.then(|| root.to_path_buf())
}

/// Custom scans know which container shape they found, but that fact is otherwise lost by the time a candidate is
/// imported. Re-infer the application root next to the candidate's container/profile path only when launcher files
/// corroborate it, and carry that root into scan and copy policies. Without corroboration the container stays an
/// ordinary boundary, so sibling folders use the normal external-link approval policy.
fn inferred_custom_launcher_roots<P>(source: ImportSource, paths: impl IntoIterator<Item = P>) -> Vec<Location>
where
    P: AsRef<Path>,
{
    let mut roots = Vec::new();
    for path in paths {
        let path = locate(path.as_ref());
        for ancestor in path.path().ancestors() {
            let inferred = match source {
                ImportSource::Prism | ImportSource::Multimc => mmc_root_from_instances(ancestor),
                ImportSource::Modrinth => modrinth_root_from_profiles(ancestor),
                ImportSource::Curseforge => curseforge_root_from_instances(ancestor),
                ImportSource::Official => None,
            };
            if let Some(root) = inferred.filter(|root| launcher_application_root_allowed(&locate(root))) {
                push_launcher_root(&mut roots, locate(&root));
            }
        }
    }
    roots
}

#[derive(Debug, Clone)]
struct ScanContext {
    boundary_roots: Vec<Location>,
    ferro_root: Option<Location>,
    demo_root: Option<Location>,
    launcher_roots: Vec<Location>,
}

impl ScanContext {
    fn new(boundary_roots: Vec<PathBuf>, ferro_root: Option<Location>, demo_root: Option<Location>) -> Self {
        Self::new_with_launcher_roots(boundary_roots, ferro_root, demo_root, Vec::new())
    }

    fn new_with_launcher_roots(
        boundary_roots: Vec<PathBuf>,
        ferro_root: Option<Location>,
        demo_root: Option<Location>,
        extra_launcher_roots: Vec<Location>,
    ) -> Self {
        let mut seen = HashSet::new();
        let boundary_roots: Vec<Location> = boundary_roots
            .into_iter()
            .filter(|p| !is_link(p))
            .map(|p| locate(&p))
            .filter(|p| seen.insert(p.key().to_path_buf()))
            .filter(|p| !forbidden_boundary_ancestor(p, ferro_root.as_ref(), None))
            .collect();
        let mut launcher_roots = launcher_application_roots(demo_root.as_ref().map(Location::path));
        for root in extra_launcher_roots {
            push_launcher_root(&mut launcher_roots, root);
        }
        Self {
            boundary_roots,
            ferro_root,
            demo_root,
            launcher_roots,
        }
    }

    fn follows_automatically(&self, target: &Location) -> bool {
        follows_within(&self.boundary_roots, target)
    }

    fn forbidden(&self, target: &Location) -> Option<String> {
        forbidden_target_reason(target, self.ferro_root.as_ref(), None, self.demo_root.as_ref())
    }

    fn in_launcher_or_browser_state(&self, target: &Location) -> bool {
        path_is_in_launcher_or_browser_state(target, &self.launcher_roots)
    }
}

#[derive(Default)]
struct GameScan {
    size: u64,
    external_links: Vec<ImportExternalLink>,
}

struct GameScanState<'a> {
    ctx: &'a ScanContext,
    size: u64,
    external_links: Vec<ImportExternalLink>,
    visited: HashSet<PathBuf>,
}

fn logical_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

impl<'a> GameScanState<'a> {
    fn visit_target(&mut self, target: &Path, logical: &Path) {
        let Ok(metadata) = std::fs::metadata(target) else { return };
        if metadata.is_dir() {
            self.visit_dir(target, logical);
        } else if metadata.is_file() {
            self.size = self.size.saturating_add(metadata.len());
        }
    }

    fn visit_link(&mut self, link: &Path, logical: &Path) {
        let Ok(target) = std::fs::canonicalize(link).map(|target| locate(&target)) else { return };
        let target_path = target.path().to_path_buf();
        let forbidden = self.ctx.forbidden(&target);
        if forbidden.is_some() {
            if !self.ctx.follows_automatically(&target) {
                self.external_links.push(ImportExternalLink { path: logical_path(logical), target: target_path.clone(), size: 0, size_capped: false, refused: true });
            }
            return;
        }
        if self.ctx.in_launcher_or_browser_state(&target) {
            self.external_links.push(ImportExternalLink { path: logical_path(logical), target: target_path.clone(), size: 0, size_capped: false, refused: true });
            return;
        }
        if self.ctx.follows_automatically(&target) {
            self.visit_target(target.path(), logical);
            return;
        }
        let measured = measure_link_target(&target, self.ctx);
        self.external_links.push(ImportExternalLink { path: logical_path(logical), target: target_path, size: measured.size, size_capped: measured.capped, refused: false });
    }

    fn visit_dir(&mut self, actual_dir: &Path, logical_dir: &Path) {
        if !self.visited.insert(locate(actual_dir).key().to_path_buf()) {
            return;
        }
        let Ok(read) = std::fs::read_dir(actual_dir) else { return };
        for entry in read.flatten() {
            let name = entry.file_name();
            let logical = if logical_dir.as_os_str().is_empty() { PathBuf::from(&name) } else { logical_dir.join(&name) };
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else { continue };
            if file_type.is_symlink() {
                self.visit_link(&path, &logical);
            } else if file_type.is_dir() {
                self.visit_dir(&path, &logical);
            } else if file_type.is_file()
                && let Ok(metadata) = entry.metadata() {
                    self.size = self.size.saturating_add(metadata.len());
                }
        }
    }
}

/// Measures the game tree as the default import policy sees it: real files plus links whose targets stay inside
/// the source launcher's root. External links are reported separately and are not part of the default total.
fn scan_game_dir(game: &Location, ctx: &ScanContext) -> GameScan {
    let mut state = GameScanState { ctx, size: 0, external_links: Vec::new(), visited: HashSet::new() };
    state.visit_dir(game.path(), Path::new(""));
    GameScan { size: state.size, external_links: state.external_links }
}

/// Scans a real, non-reparse game root directly even when it is the boundary root itself. When the root (or the
/// instance folder that holds it) is a junction or symlink, the root is reported as one external link instead, and
/// forbidden targets are reported as refused without being measured.
fn scan_game_root(game: &Path, ctx: &ScanContext) -> GameScan {
    let Ok(target) = std::fs::canonicalize(game).map(|target| locate(&target)) else {
        return GameScan::default();
    };
    let target_path = target.path().to_path_buf();
    let path = game_root_logical(game);
    if ctx.forbidden(&target).is_some() {
        return GameScan {
            size: 0,
            external_links: vec![ImportExternalLink { path, target: target_path, size: 0, size_capped: false, refused: true }],
        };
    }
    if !uses_reparse_path(game, &target) {
        return scan_game_dir(&target, ctx);
    }
    if ctx.in_launcher_or_browser_state(&target) {
        return GameScan {
            size: 0,
            external_links: vec![ImportExternalLink { path, target: target_path, size: 0, size_capped: false, refused: true }],
        };
    }
    let measured = measure_link_target(&target, ctx);
    GameScan {
        size: 0,
        external_links: vec![ImportExternalLink { path, target: target_path, size: measured.size, size_capped: measured.capped, refused: false }],
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct LinkMeasure {
    size: u64,
    capped: bool,
}

struct MeasureState<'a> {
    ctx: &'a ScanContext,
    visited: HashSet<PathBuf>,
    entries: usize,
    max_entries: usize,
    started: Instant,
    max_duration: Duration,
    capped: bool,
    progress: Option<ProgressFn>,
}

impl<'a> MeasureState<'a> {
    fn hit_cap(&mut self) -> bool {
        if self.entries >= self.max_entries || self.started.elapsed() >= self.max_duration {
            self.capped = true;
        }
        self.capped
    }

    fn measure_target(&mut self, target: &Path) -> u64 {
        if self.hit_cap() {
            return 0;
        }
        let Ok(metadata) = std::fs::metadata(target) else { return 0 };
        if metadata.is_file() {
            return metadata.len();
        }
        if metadata.is_dir() {
            return self.measure_dir(target);
        }
        0
    }

    fn measure_dir(&mut self, dir: &Path) -> u64 {
        if self.hit_cap() {
            return 0;
        }
        if !self.visited.insert(locate(dir).key().to_path_buf()) {
            return 0;
        }
        let Ok(read) = std::fs::read_dir(dir) else { return 0 };
        let mut size = 0u64;
        for entry in read {
            if self.hit_cap() {
                break;
            }
            self.entries += 1;
            if self.entries.is_multiple_of(128)
                && let Some(progress) = &self.progress {
                    progress("measuring", self.entries as u64, 0);
                }
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else { continue };
            if file_type.is_symlink() {
                if let Ok(target) = std::fs::canonicalize(&path).map(|target| locate(&target))
                    && self.ctx.forbidden(&target).is_none()
                    && !self.ctx.in_launcher_or_browser_state(&target) {
                        size = size.saturating_add(self.measure_target(target.path()));
                    }
            } else if file_type.is_dir() {
                size = size.saturating_add(self.measure_dir(&path));
            } else if file_type.is_file()
                && let Ok(metadata) = entry.metadata() {
                    size = size.saturating_add(metadata.len());
                }
        }
        size
    }
}

fn measure_link_target_with_limit_and_progress(target: &Location, ctx: &ScanContext, max_entries: usize, max_duration: Duration, progress: Option<ProgressFn>) -> LinkMeasure {
    if ctx.forbidden(target).is_some() {
        return LinkMeasure::default();
    }
    let mut state = MeasureState { ctx, visited: HashSet::new(), entries: 0, max_entries, started: Instant::now(), max_duration, capped: false, progress };
    let size = state.measure_target(target.path());
    LinkMeasure { size, capped: state.capped }
}

fn measure_link_target_with_limit(target: &Location, ctx: &ScanContext, max_entries: usize, max_duration: Duration) -> LinkMeasure {
    measure_link_target_with_limit_and_progress(target, ctx, max_entries, max_duration, None)
}

fn measure_link_target_uncapped(target: &Location, ctx: &ScanContext, progress: &ProgressFn) -> LinkMeasure {
    measure_link_target_with_limit_and_progress(target, ctx, usize::MAX, Duration::MAX, Some(progress.clone()))
}

/// Sizes an external link by following it. Forbidden roots are not entered even here: measuring `C:\` would scan
/// the user's whole drive, which is precisely the behaviour this policy exists to prevent. Large trees are capped;
/// their size is a lower bound and the UI shows it as such.
fn measure_link_target(target: &Location, ctx: &ScanContext) -> LinkMeasure {
    measure_link_target_with_limit(target, ctx, MEASURE_LINK_MAX_ENTRIES, MEASURE_LINK_MAX_DURATION)
}

/// Resolves a file inside `base`, following symlinks, and accepts it only when the final file is still inside
/// the same base. Used for paths read from another launcher's config files.
fn contained_file(base: &Path, candidate: &Path) -> Option<PathBuf> {
    if !candidate.is_file() {
        return None;
    }
    let base = locate(base);
    let target = locate(candidate);
    path_within(&target, &base).then(|| candidate.to_path_buf())
}

fn dedupe_warnings(warnings: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    warnings.into_iter().filter(|w| seen.insert(w.clone())).collect()
}

fn parse_bool(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "yes"))
}

fn parse_u32(value: Option<&str>) -> Option<u32> {
    value.and_then(|v| v.parse::<u32>().ok()).filter(|v| *v > 0)
}

fn ini(text: &str) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') || line.starts_with('[') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let mut value = value.trim().to_string();
        if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
            value = value[1..value.len() - 1].replace("\\\"", "\"").replace("\\\\", "\\");
        }
        out.insert(key.trim().to_string(), value);
    }
    out
}

/// Splits a JVM argument string the way launcher settings are normally written: whitespace separates args and
/// double quotes keep paths with spaces together.
pub(crate) fn split_args(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut escape = false;
    for c in text.chars() {
        if escape {
            current.push(c);
            escape = false;
        } else if c == '\\' {
            escape = true;
        } else if c == '"' {
            quoted = !quoted;
        } else if c.is_whitespace() && !quoted {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
        } else {
            current.push(c);
        }
    }
    if escape {
        current.push('\\');
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn component_version(pack: &serde_json::Value, uid: &str) -> Option<String> {
    pack.get("components")?.as_array()?.iter().find(|c| c.get("uid").and_then(|u| u.as_str()) == Some(uid)).and_then(|c| {
        c.get("version").and_then(|v| v.as_str()).or_else(|| c.get("cachedVersion").and_then(|v| v.as_str())).map(str::to_string)
    })
}

fn mmc_loader(pack: &serde_json::Value, warnings: &mut Vec<String>) -> Loader {
    const LOADERS: [(&str, LoaderKind); 4] = [
        ("net.fabricmc.fabric-loader", LoaderKind::Fabric),
        ("org.quiltmc.quilt-loader", LoaderKind::Quilt),
        ("net.neoforged", LoaderKind::NeoForge),
        ("net.minecraftforge", LoaderKind::Forge),
    ];
    for (uid, kind) in LOADERS {
        if let Some(version) = component_version(pack, uid) {
            return kind.with_version(version);
        }
    }
    if let Some(components) = pack.get("components").and_then(|c| c.as_array()) {
        for c in components {
            let uid = c.get("uid").and_then(|u| u.as_str()).unwrap_or("");
            if matches!(uid, "org.lwjgl3" | "net.minecraft" | "net.fabricmc.intermediary" | "org.quiltmc.hashed") || c.get("dependencyOnly").and_then(|d| d.as_bool()) == Some(true) {
                continue;
            }
            if uid.contains("liteloader") || uid.contains("rift") || uid.contains("cleanroom") {
                warnings.push(format!("loader component {uid} isn't supported; imported as vanilla"));
            }
        }
    }
    Loader::Vanilla
}

fn mmc_icon(dir: &Path, icon_key: Option<&str>) -> Option<IconInput> {
    const EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "webp", "gif"];
    for ext in EXTENSIONS {
        let direct = dir.join(format!("icon.{ext}"));
        if let Some(icon) = contained_file(dir, &direct) {
            return Some(IconInput::Path(icon));
        }
    }
    let key = icon_key?.trim();
    if key.is_empty() || key.contains('/') || key.contains("\\") || !valid_windows_name(key) {
        return None;
    }
    for ext in EXTENSIONS {
        let exported = dir.join(format!("{key}.{ext}"));
        if let Some(icon) = contained_file(dir, &exported) {
            return Some(IconInput::Path(icon));
        }
    }
    // Instance dirs are normally <launcher root>/instances/<name>; custom icons live in the root's IconsDir.
    let root = dir.parent()?.parent()?;
    let mut icons_dir = root.join("icons");
    for cfg_name in ["prismlauncher.cfg", "multimc.cfg"] {
        if let Ok(text) = config_text(&root.join(cfg_name))
            && let Some(configured) = ini(&text).get("IconsDir").and_then(|p| config_relative_path(p)) {
                icons_dir = root.join(configured);
            }
    }
    for ext in EXTENSIONS {
        let icon = icons_dir.join(format!("{key}.{ext}"));
        if let Some(icon) = contained_file(root, &icon) {
            return Some(IconInput::Path(icon));
        }
    }
    let exact = icons_dir.join(key);
    contained_file(root, &exact).map(IconInput::Path)
}

fn read_mmc(dir: &Path, cfg_text: &str, pack_text: &str, game_dir: Option<PathBuf>, size: u64) -> Result<ParsedImport> {
    let ini = ini(cfg_text);
    let pack: serde_json::Value = serde_json::from_str(pack_text).context("parsing mmc-pack.json")?;
    let minecraft = component_version(&pack, "net.minecraft").context("mmc-pack.json has no net.minecraft component")?;
    let mut warnings = Vec::new();
    let loader = mmc_loader(&pack, &mut warnings);
    let name = ini.get("name").filter(|n| !n.trim().is_empty()).cloned().or_else(|| dir.file_name().and_then(|n| n.to_str()).map(str::to_string)).context("instance has no name")?;
    let mut config = base_config(name, minecraft, loader);
    if parse_bool(ini.get("OverrideMemory").map(String::as_str)) {
        if let Some(min) = parse_u32(ini.get("MinMemAlloc").map(String::as_str)) {
            config.java.memory_min_mb = min;
        }
        if let Some(max) = parse_u32(ini.get("MaxMemAlloc").map(String::as_str)) {
            config.java.memory_max_mb = max;
        }
    }
    if parse_bool(ini.get("OverrideJavaArgs").map(String::as_str))
        && let Some(args) = ini.get("JvmArgs").filter(|a| !a.trim().is_empty()) {
            config.java.extra_args = split_args(args);
        }
    if parse_bool(ini.get("OverrideJavaLocation").map(String::as_str))
        && let Some(path) = ini.get("JavaPath").filter(|p| !p.trim().is_empty()) {
            config.java.path = Some(PathBuf::from(path));
        }
    if parse_bool(ini.get("OverrideWindow").map(String::as_str))
        && let (Some(width), Some(height)) = (parse_u32(ini.get("MinecraftWinWidth").map(String::as_str)), parse_u32(ini.get("MinecraftWinHeight").map(String::as_str))) {
            config.window = Some(Resolution { width, height });
        }
    if game_dir.is_none() {
        warnings.push("game folder is missing; imported settings only".into());
    }
    let icon = mmc_icon(dir, ini.get("iconKey").map(String::as_str));
    Ok(ParsedImport { config, game_dir, cleanup: None, icon, warnings, size, external_links: Vec::new() })
}

fn mmc_game_dir(dir: &Path) -> Option<PathBuf> {
    for name in [".minecraft", "minecraft"] {
        let game = dir.join(name);
        if game.is_dir() {
            return Some(game);
        }
    }
    None
}

fn parse_mmc_folder_with_context(dir: &Path, ctx: &ScanContext) -> Result<ParsedImport> {
    let cfg = config_text(&dir.join("instance.cfg"))?;
    let pack = config_text(&dir.join("mmc-pack.json"))?;
    let game = mmc_game_dir(dir);
    let scan = game.as_deref().map(|game| scan_game_root(game, ctx)).unwrap_or_default();
    let mut parsed = read_mmc(dir, &cfg, &pack, game, scan.size)?;
    parsed.external_links = scan.external_links;
    Ok(parsed)
}

#[cfg(test)]
fn parse_mmc_folder(dir: &Path) -> Result<ParsedImport> {
    let ctx = ScanContext::new(vec![dir.to_path_buf()], None, None);
    parse_mmc_folder_with_context(dir, &ctx)
}

fn zip_text(zip: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Result<String> {
    let entry = zip.by_name(name)?;
    let mut bytes = Vec::new();
    entry.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        bail!("{name} in the exported zip is larger than {} MiB", MAX_CONFIG_BYTES / (1024 * 1024));
    }
    String::from_utf8(bytes).with_context(|| format!("{name} in the exported zip is not UTF-8"))
}

fn mmc_zip_prefix(zip: &mut zip::ZipArchive<std::fs::File>) -> Option<String> {
    let mut names = HashSet::new();
    for i in 0..zip.len() {
        if let Ok(entry) = zip.by_index(i)
            && let Ok(name) = entry.name() {
                names.insert(name.replace('\\', "/"));
            }
    }
    if names.contains("instance.cfg") && names.contains("mmc-pack.json") {
        return Some(String::new());
    }
    let mut found = None;
    for name in &names {
        if !name.ends_with("/instance.cfg") {
            continue;
        }
        let prefix = name.trim_end_matches("instance.cfg");
        if prefix.matches('/').count() == 1 && names.contains(&format!("{prefix}mmc-pack.json")) {
            if found.is_some() {
                return None;
            }
            found = Some(prefix.to_string());
        }
    }
    found
}

fn validate_zip_extract_size(size: u64, compressed: u64) -> Result<()> {
    if size > MAX_ZIP_IMPORT_BYTES {
        bail!("the exported zip declares {size} bytes of game data, more than the {MAX_ZIP_IMPORT_BYTES} byte import limit; refusing to extract it");
    }
    let ratio = (size as u128) / (compressed.max(1) as u128);
    if size >= ZIP_BOMB_MIN_SIZE && ratio >= ZIP_BOMB_RATIO as u128 {
        bail!("the exported zip compresses {size} bytes into {compressed} bytes and looks like a compression bomb; refusing to extract it");
    }
    Ok(())
}

fn required_with_margin(bytes: u64) -> u128 {
    bytes as u128 + FREE_SPACE_MARGIN_BYTES.max(bytes / 20) as u128
}

fn validate_copy_free_space(size: u64, free: u64, what: &str) -> Result<()> {
    if size == 0 {
        return Ok(());
    }
    let required = required_with_margin(size);
    if (free as u128) < required {
        bail!("{what} needs {size} bytes of game data plus safety margin, but only {free} bytes of free disk space are available");
    }
    Ok(())
}

fn check_zip_copy_space(size: u64, temp_root: &Path, destination_root: Option<&Path>) -> Result<()> {
    let temp_free = free_space_near(temp_root)?;
    let Some(destination_root) = destination_root else {
        return validate_copy_free_space(size, temp_free, "extracting the exported zip");
    };
    let destination_free = free_space_near(destination_root)?;
    if same_volume(&locate(temp_root), &locate(destination_root)) {
        validate_copy_free_space(size.saturating_mul(2), temp_free.min(destination_free), "extracting and copying the exported zip")
    } else {
        validate_copy_free_space(size, temp_free, "extracting the exported zip")?;
        validate_copy_free_space(size, destination_free, "copying the exported zip into ferro")
    }
}

fn parse_mmc_zip(path: &Path, extract: bool, destination_root: Option<&Path>) -> Result<ParsedImport> {
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", display_path(path)))?;
    let mut zip = zip::ZipArchive::new(file).context("not a readable zip")?;
    let prefix = mmc_zip_prefix(&mut zip).context("zip has no single MultiMC/Prism instance")?;
    let cfg = zip_text(&mut zip, &format!("{prefix}instance.cfg"))?;
    let pack = zip_text(&mut zip, &format!("{prefix}mmc-pack.json"))?;

    // Read the central directory once. Names that are not usable UTF-8 stay attached to their index so the
    // extraction pass can skip them with a warning instead of failing the whole import.
    struct EntryMeta {
        index: usize,
        name: Option<String>,
        dir: bool,
        size: u64,
        compressed: u64,
    }
    let mut meta = Vec::new();
    for i in 0..zip.len() {
        let entry = zip.by_index(i)?;
        meta.push(EntryMeta {
            index: i,
            name: entry.name().ok().map(|n| n.replace('\\', "/")),
            dir: entry.is_dir(),
            size: entry.size(),
            compressed: entry.compressed_size(),
        });
    }
    let game_prefix = [".minecraft/", "minecraft/"].into_iter().map(|g| format!("{prefix}{g}")).find(|p| {
        meta.iter().any(|e| e.name.as_ref().is_some_and(|n| n.starts_with(p)))
    });
    let mut size = 0u64;
    let mut compressed = 0u64;
    for e in &meta {
        if !e.dir && e.name.as_ref().is_some_and(|n| game_prefix.as_ref().is_some_and(|p| n.starts_with(p))) {
            size += e.size;
            compressed += e.compressed;
        }
    }
    if extract {
        validate_zip_extract_size(size, compressed)?;
        check_zip_copy_space(size, &std::env::temp_dir(), destination_root)?;
    }
    let folder_name = prefix.trim_end_matches('/').rsplit('/').next().unwrap_or("imported");
    let detected_game = game_prefix.as_ref().map(|_| PathBuf::from("minecraft"));
    let mut parsed = read_mmc(Path::new(folder_name), &cfg, &pack, detected_game, size)?;
    parsed.icon = None;
    if extract {
        let Some(game_prefix) = game_prefix else {
            parsed.warnings.push("zip has no .minecraft folder; imported settings only".into());
            return Ok(parsed);
        };
        let temp = ImportTempDir::new();
        let game = temp.path.join("minecraft");
        let mut skipped: Vec<String> = Vec::new();
        for e in &meta {
            if e.dir {
                continue;
            }
            let Some(name) = e.name.clone() else {
                skipped.push(format!("entry #{}", e.index));
                continue;
            };
            let Some(rel_text) = name.strip_prefix(&game_prefix) else { continue };
            let Some(rel) = zip_windows_relative(rel_text) else {
                skipped.push(rel_text.to_string());
                continue;
            };
            let mut entry = zip.by_index(e.index)?;
            let dest = game.join(rel);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut out = std::fs::File::create(&dest)?;
            std::io::copy(&mut entry, &mut out)?;
        }
        if !skipped.is_empty() {
            let shown = skipped.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
            let more = if skipped.len() > 3 { ", ..." } else { "" };
            parsed.warnings.push(format!(
                "skipped {} zip entr{} Windows can't create or that escaped the instance: {shown}{more}",
                skipped.len(),
                if skipped.len() == 1 { "y" } else { "ies" }
            ));
        }
        // Prism exports custom icons beside instance.cfg, usually as <iconKey>.png.
        let mut icon_names = vec![format!("{prefix}icon.png"), format!("{prefix}icon.jpg"), format!("{prefix}icon.webp")];
        if let Some(key) = ini(&cfg).get("iconKey").filter(|k| !k.contains('/') && !k.contains("\\") && valid_windows_name(k)) {
            for ext in ["png", "jpg", "jpeg", "webp", "gif"] {
                icon_names.push(format!("{prefix}{key}.{ext}"));
            }
        }
        for icon_name in icon_names {
            if let Ok(icon) = zip.by_name(&icon_name) {
                let mut bytes = Vec::new();
                icon.take(MAX_ICON_BYTES + 1).read_to_end(&mut bytes)?;
                if bytes.len() as u64 > MAX_ICON_BYTES {
                    parsed.warnings.push("the exported instance icon is larger than 1 MiB; skipped it".into());
                } else {
                    parsed.icon = Some(IconInput::Bytes(bytes));
                }
                break;
            }
        }
        parsed.game_dir = Some(game);
        parsed.cleanup = Some(temp);
    }
    Ok(parsed)
}

fn parse_cf_loader(name: &str, game_version: &str) -> Result<(LoaderKind, String)> {
    let (loader, version) = name.split_once('-').unwrap_or((name, ""));
    let kind = match loader {
        "forge" => LoaderKind::Forge,
        "neoforge" => LoaderKind::NeoForge,
        "fabric" => LoaderKind::Fabric,
        "quilt" => LoaderKind::Quilt,
        _ => bail!("unsupported CurseForge loader {name}"),
    };
    let version = version.strip_prefix(game_version).and_then(|v| v.strip_prefix('-')).unwrap_or(version);
    let version = version.strip_suffix(game_version).and_then(|v| v.strip_suffix('-')).unwrap_or(version);
    if version.is_empty() {
        bail!("CurseForge loader {name} has no version");
    }
    Ok((kind, version.to_string()))
}

fn parse_curseforge_folder_with_context(dir: &Path, ctx: &ScanContext) -> Result<ParsedImport> {
    let text = config_text(&dir.join("minecraftinstance.json"))?;
    let v: serde_json::Value = serde_json::from_str(&text).context("parsing minecraftinstance.json")?;
    let minecraft = v.get("gameVersion").and_then(|x| x.as_str()).context("minecraftinstance.json has no gameVersion")?.to_string();
    let mut warnings = Vec::new();
    let loader = match v.get("baseModLoader").and_then(|b| b.get("name")).and_then(|n| n.as_str()) {
        Some(name) => match parse_cf_loader(name, &minecraft) {
            Ok((kind, version)) => kind.with_version(version),
            Err(e) => {
                warnings.push(format!("{e:#}; imported as vanilla"));
                Loader::Vanilla
            }
        },
        None => Loader::Vanilla,
    };
    let name = v.get("name").and_then(|x| x.as_str()).filter(|n| !n.trim().is_empty()).map(str::to_string).or_else(|| dir.file_name().and_then(|n| n.to_str()).map(str::to_string)).context("instance has no name")?;
    let mut config = base_config(name, minecraft, loader);
    if v.get("isMemoryOverride").and_then(|x| x.as_bool()).unwrap_or(false)
        && let Some(memory) = v.get("allocatedMemory").and_then(|x| x.as_u64()).filter(|m| *m > 0) {
            config.java.memory_max_mb = memory.min(u32::MAX as u64) as u32;
        }
    if let Some(args) = v.get("javaArgsOverride").and_then(|x| x.as_str()).filter(|a| !a.trim().is_empty()) {
        config.java.extra_args = split_args(args);
    }
    let icon = v
        .get("profileImagePath")
        .and_then(|x| x.as_str())
        .and_then(config_relative_path)
        .map(|p| dir.join(p))
        .and_then(|p| contained_file(dir, &p))
        .map(IconInput::Path);
    let scan = scan_game_root(dir, ctx);
    Ok(ParsedImport { config, game_dir: Some(dir.to_path_buf()), cleanup: None, icon, warnings, size: scan.size, external_links: scan.external_links })
}

#[cfg(test)]
fn parse_curseforge_folder(dir: &Path) -> Result<ParsedImport> {
    let ctx = ScanContext::new(vec![dir.to_path_buf()], None, None);
    parse_curseforge_folder_with_context(dir, &ctx)
}

fn minecraft_version_boundary(rest: &str) -> Option<usize> {
    for (index, _) in rest.match_indices('-') {
        let minecraft = &rest[index + 1..];
        let first = minecraft.split(['-', ' ']).next().unwrap_or(minecraft);
        if first.chars().next().is_some_and(|c| c.is_ascii_digit())
            && (first.contains('.') || (first.len() >= 5 && first[..2].chars().all(|c| c.is_ascii_digit()) && first.contains('w')))
        {
            return Some(index);
        }
    }
    None
}

fn parse_version_id(root: &Path, id: &str, warnings: &mut Vec<String>) -> Result<(String, Loader)> {
    let version_json = root.join("versions").join(id).join(format!("{id}.json"));
    let inherits = config_text(&version_json).ok().and_then(|text| {
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        v.get("inheritsFrom").and_then(|x| x.as_str()).map(str::to_string)
    });
    // Fabric/Quilt ids are <loader>-loader-<loader version>-<minecraft id>. Minecraft prerelease ids contain
    // hyphens themselves, so the loader version is the first component (or the inherited-version suffix when the
    // metadata provides one), never the result of splitting at the last hyphen.
    for (prefix, kind) in [("fabric-loader-", LoaderKind::Fabric), ("quilt-loader-", LoaderKind::Quilt)] {
        if let Some(rest) = id.strip_prefix(prefix) {
            let inherited_suffix = inherits.as_deref().map(|mc| format!("-{mc}"));
            let loader = inherited_suffix
                .as_deref()
                .and_then(|suffix| rest.strip_suffix(suffix))
                .or_else(|| minecraft_version_boundary(rest).map(|index| &rest[..index]))
                .filter(|v| !v.is_empty());
            if let Some(loader) = loader {
                let minecraft = inherits.clone().or_else(|| rest.strip_prefix(loader).and_then(|r| r.strip_prefix('-')).map(str::to_string)).context("loader id has no Minecraft version")?;
                return Ok((minecraft, kind.with_version(loader.to_string())));
            }
        }
    }
    if let Some((id_mc, rest)) = id.split_once("-forge") {
        let minecraft = inherits.clone().unwrap_or_else(|| id_mc.to_string());
        // Modern ids are <mc>-forge-<forge>; legacy installer ids are <mc>-forge<mc>-<forge maven version>.
        // Legacy Maven versions legitimately repeat the Minecraft version at the end and must be kept whole.
        let loader = if let Some(loader) = rest.strip_prefix('-') {
            Some(loader)
        } else {
            rest.strip_prefix(&format!("{id_mc}-"))
        };
        if let Some(loader) = loader.filter(|v| !v.is_empty()) {
            return Ok((minecraft, Loader::Forge { version: loader.to_string() }));
        }
    }
    if let Some(loader) = id.strip_prefix("neoforge-") {
        let mc = inherits.context("NeoForge version metadata has no Minecraft version")?;
        return Ok((mc, Loader::NeoForge { version: loader.to_string() }));
    }
    if let Some(mc) = inherits {
        if mc != id {
            warnings.push(format!("{id} uses a modded launcher ferro doesn't understand; imported as vanilla"));
        }
        return Ok((mc, Loader::Vanilla));
    }
    if id.contains("liteloader") || id.contains("rift") {
        warnings.push(format!("{id} uses an unsupported loader; imported as vanilla"));
        return Ok((id.to_string(), Loader::Vanilla));
    }
    Ok((id.to_string(), Loader::Vanilla))
}

fn parse_launcher_icon(icon: Option<&str>) -> Option<IconInput> {
    let icon = icon?;
    let data = icon.strip_prefix("data:image/png;base64,").or_else(|| icon.strip_prefix("data:image/jpeg;base64,"))?;
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(data).ok().map(IconInput::Bytes)
}

fn official_game_dir(root: &Path, profile: &serde_json::Value) -> Option<PathBuf> {
    let raw = profile.get("gameDir").and_then(|g| g.as_str()).filter(|g| !g.trim().is_empty())?;
    let path = PathBuf::from(raw);
    let rooted = path.is_absolute() || matches!(path.components().next(), Some(Component::Prefix(_) | Component::RootDir));
    Some(if rooted { path } else { root.join(path) })
}

fn official_game_dir_warnings(size: u64) -> Vec<String> {
    if size >= LARGE_OFFICIAL_IMPORT_BYTES {
        return vec![format!("the game folder is very large ({:.1} GiB); copying it may take a while", size as f64 / 1024.0 / 1024.0 / 1024.0)];
    }
    Vec::new()
}

fn scan_official(root: &Path, ferro_root: Option<&Location>, demo_root: Option<&Location>) -> Vec<ImportCandidate> {
    if std::fs::metadata(root.join("launcher_profiles.json")).is_ok_and(|m| m.len() > MAX_CONFIG_BYTES) {
        return vec![error_candidate(ImportSource::Official, root.to_path_buf(), Some(root.to_path_buf()), None, "metadata too large")];
    }
    let text = match config_text(&root.join("launcher_profiles.json")) {
        Ok(t) => t,
        Err(_) => return vec![],
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return vec![] };
    let Some(profiles) = v.get("profiles").and_then(|p| p.as_object()) else { return vec![] };
    let mut out = Vec::new();
    for (id, profile) in profiles {
        let Some(game_dir) = official_game_dir(root, profile) else { continue };
        if !game_dir.is_dir() {
            continue;
        }
        let name = profile.get("name").and_then(|n| n.as_str()).filter(|n| !n.trim().is_empty()).unwrap_or(id).to_string();
        let Some(version_id) = profile.get("lastVersionId").and_then(|x| x.as_str()) else { continue };
        let mut warnings = Vec::new();
        let Ok((minecraft, loader)) = parse_version_id(root, version_id, &mut warnings) else { continue };
        let mut config = base_config(name, minecraft, loader);
        if let Some(args) = profile.get("javaArgs").and_then(|x| x.as_str()).filter(|a| !a.trim().is_empty()) {
            config.java.extra_args = split_args(args);
        }
        if let Some(java) = profile.get("javaDir").and_then(|x| x.as_str()).filter(|j| !j.trim().is_empty()) {
            config.java.path = Some(PathBuf::from(java));
        }
        if let Some(res) = profile.get("resolution") {
            let width = res.get("width").and_then(|x| x.as_u64()).filter(|x| *x > 0);
            let height = res.get("height").and_then(|x| x.as_u64()).filter(|x| *x > 0);
            if let (Some(width), Some(height)) = (width, height) {
                config.window = Some(Resolution { width: width as u32, height: height as u32 });
            }
        }
        let icon_text = profile.get("icon").and_then(|x| x.as_str());
        let icon = parse_launcher_icon(icon_text);
        if icon.is_none() && icon_text.is_some_and(|i| !i.is_empty()) {
            warnings.push("the launcher's built-in icon can't be copied".into());
        }
        let ctx = ScanContext::new(vec![root.to_path_buf(), game_dir.clone()], ferro_root.cloned(), demo_root.cloned());
        let scan = scan_game_root(&game_dir, &ctx);
        if scan.external_links.iter().any(|link| link.refused && link.path == game_root_logical(&game_dir)) {
            warnings.push("the game folder is a forbidden root; its size was not measured".into());
        }
        let parsed = ParsedImport { config, game_dir: Some(game_dir.clone()), cleanup: None, icon, warnings, size: scan.size, external_links: scan.external_links };
        out.push(candidate(ImportSource::Official, game_dir, Some(root.to_path_buf()), Some(id.clone()), &parsed));
    }
    out
}

fn parse_modrinth_profile_with_context(dir: &Path, ctx: &ScanContext) -> Result<ParsedImport> {
    let text = config_text(&dir.join("profile.json"))?;
    let v: serde_json::Value = serde_json::from_str(&text).context("parsing profile.json")?;
    if v.get("install_stage").and_then(|x| x.as_str()).is_some_and(|s| s != "installed") {
        bail!("profile is not fully installed");
    }
    let meta = v.get("metadata").cloned().unwrap_or(v.clone());
    let minecraft = meta.get("game_version").and_then(|x| x.as_str()).context("profile.json has no game_version")?.to_string();
    let mut warnings = Vec::new();
    let loader_name = meta.get("loader").and_then(|x| x.as_str()).unwrap_or("vanilla").to_ascii_lowercase();
    let loader_version = meta
        .get("loader_version")
        .and_then(|x| x.as_str().map(str::to_string).or_else(|| x.get("id").and_then(|id| id.as_str()).map(str::to_string)));
    let loader = match loader_name.as_str() {
        "vanilla" | "" => Loader::Vanilla,
        "fabric" => Loader::Fabric { version: loader_version.clone().context("Fabric profile has no loader_version")? },
        "quilt" => Loader::Quilt { version: loader_version.clone().context("Quilt profile has no loader_version")? },
        "neoforge" => Loader::NeoForge { version: loader_version.clone().context("NeoForge profile has no loader_version")? },
        "forge" => {
            let version = loader_version.clone().context("Forge profile has no loader_version")?;
            // The Modrinth App often writes Forge as Maven's <minecraft>-<forge> pair; ferro stores only the
            // Forge part because the installer URL adds the Minecraft version itself.
            let version = version.strip_prefix(&format!("{minecraft}-")).unwrap_or(&version).to_string();
            Loader::Forge { version }
        }
        other => {
            warnings.push(format!("loader {other} isn't supported; imported as vanilla"));
            Loader::Vanilla
        }
    };
    let name = meta.get("name").and_then(|x| x.as_str()).filter(|n| !n.trim().is_empty()).map(str::to_string).unwrap_or_else(|| dir.file_name().and_then(|n| n.to_str()).unwrap_or("Modrinth profile").to_string());
    let mut config = base_config(name, minecraft, loader);
    if let Some(max) = v.get("memory").and_then(|m| m.get("maximum")).and_then(|x| x.as_u64()).filter(|x| *x > 0) {
        config.java.memory_max_mb = max.min(u32::MAX as u64) as u32;
    }
    let args = v.get("extra_launch_args").and_then(|x| x.as_array()).or_else(|| v.get("java").and_then(|j| j.get("extra_arguments")).and_then(|x| x.as_array()));
    if let Some(args) = args {
        config.java.extra_args = args.iter().filter_map(|a| a.as_str().map(str::to_string)).collect();
    }
    let java = v.get("java_path").and_then(|x| x.as_str()).or_else(|| v.get("java").and_then(|j| j.get("override_version")).and_then(|x| x.get("path")).and_then(|x| x.as_str()));
    if let Some(java) = java {
        config.java.path = Some(PathBuf::from(java));
    }
    if let Some(res) = v.get("game_resolution").or_else(|| v.get("resolution")) {
        let width = res.get(0).and_then(|x| x.as_u64());
        let height = res.get(1).and_then(|x| x.as_u64());
        if let (Some(width), Some(height)) = (width, height) {
            config.window = Some(Resolution { width: width as u32, height: height as u32 });
        }
    }
    let icon_path = v.get("icon_path").and_then(|x| x.as_str()).or_else(|| meta.get("icon").and_then(|x| x.as_str()));
    let icon = icon_path
        .and_then(config_relative_path)
        .map(|p| dir.join(p))
        .and_then(|p| contained_file(dir, &p))
        .or_else(|| [dir.join("icon.png"), dir.join("icon.jpg"), dir.join("icon.webp")].into_iter().find_map(|p| contained_file(dir, &p)))
        .map(IconInput::Path);
    let scan = scan_game_root(dir, ctx);
    Ok(ParsedImport { config, game_dir: Some(dir.to_path_buf()), cleanup: None, icon, warnings, size: scan.size, external_links: scan.external_links })
}

#[cfg(test)]
fn parse_modrinth_profile(dir: &Path) -> Result<ParsedImport> {
    let ctx = ScanContext::new(vec![dir.to_path_buf()], None, None);
    parse_modrinth_profile_with_context(dir, &ctx)
}

type ParseWithContext = fn(&Path, &ScanContext) -> Result<ParsedImport>;

fn oversized_metadata(dir: &Path, source: ImportSource) -> bool {
    let files: &[&str] = match source {
        ImportSource::Prism | ImportSource::Multimc => &["instance.cfg", "mmc-pack.json"],
        ImportSource::Curseforge => &["minecraftinstance.json"],
        ImportSource::Modrinth => &["profile.json"],
        ImportSource::Official => &["launcher_profiles.json"],
    };
    files.iter().any(|name| std::fs::metadata(dir.join(name)).is_ok_and(|m| m.len() > MAX_CONFIG_BYTES))
}

fn mmc_launcher_root(path: &Path) -> bool {
    path.join("prismlauncher.cfg").is_file() || path.join("multimc.cfg").is_file()
}

fn official_launcher_root(path: &Path) -> bool {
    path.join("launcher_profiles.json").is_file()
}

/// A scan root may be its own boundary because it only holds candidate instance folders. A parent of an
/// `instances` folder is much broader, so it is a boundary only when launcher metadata proves it is the launcher
/// root; otherwise each instance folder is its own boundary.
fn scan_boundary_valid(source: ImportSource, boundary: &Path, scan_root: &Path, ferro_root: Option<&Location>) -> bool {
    let boundary_location = locate(boundary);
    if forbidden_boundary_ancestor(&boundary_location, ferro_root, None) {
        return false;
    }
    if same_path(&boundary_location, &locate(scan_root)) {
        return true;
    }
    match source {
        ImportSource::Prism | ImportSource::Multimc => mmc_launcher_root(boundary),
        ImportSource::Official => official_launcher_root(boundary),
        ImportSource::Curseforge | ImportSource::Modrinth => false,
    }
}

fn candidate_boundary_valid(sel: &ImportCandidate, boundary: &Path, ferro_root: Option<&Location>, destination: Option<&Location>) -> bool {
    let boundary_location = locate(boundary);
    if forbidden_boundary_ancestor(&boundary_location, ferro_root, destination) {
        return false;
    }
    if sel.path.is_dir() && same_path(&boundary_location, &locate(&sel.path)) {
        return true;
    }
    match sel.source {
        ImportSource::Prism | ImportSource::Multimc => mmc_launcher_root(boundary),
        ImportSource::Curseforge | ImportSource::Modrinth => false,
        ImportSource::Official => official_launcher_root(boundary),
    }
}

fn scan_instance_dirs(root: &Path, source: ImportSource, boundary_root: Option<&Path>, ferro_root: Option<&Location>, demo_root: Option<&Location>, parse: ParseWithContext) -> Vec<ImportCandidate> {
    let Ok(entries) = std::fs::read_dir(root) else { return vec![] };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let boundary = boundary_root
            .filter(|boundary| scan_boundary_valid(source, boundary, root, ferro_root))
            .map(Path::to_path_buf)
            .unwrap_or_else(|| dir.clone());
        let scan_roots = vec![boundary.clone(), dir.clone()];
        let custom_launcher_roots = inferred_custom_launcher_roots(source, scan_roots.iter());
        let ctx = ScanContext::new_with_launcher_roots(
            scan_roots,
            ferro_root.cloned(),
            demo_root.cloned(),
            custom_launcher_roots,
        );
        match parse(&dir, &ctx) {
            Ok(parsed) => out.push(candidate(source, dir, Some(boundary.to_path_buf()), None, &parsed)),
            Err(_) if oversized_metadata(&dir, source) => out.push(error_candidate(source, dir, Some(boundary.to_path_buf()), None, "metadata too large")),
            Err(_) => {}
        }
    }
    out
}

type DefaultLocations = (Vec<(PathBuf, ImportSource)>, Vec<PathBuf>, Vec<PathBuf>, Vec<PathBuf>);

fn default_locations(demo_root: Option<&Path>) -> DefaultLocations {
    if let Some(root) = demo_root {
        let base = root.join("import-sources");
        return (
            vec![(base.join("prism/instances"), ImportSource::Prism), (base.join("multimc/instances"), ImportSource::Multimc)],
            vec![base.join("curseforge/minecraft/Instances")],
            vec![base.join("official/.minecraft")],
            vec![base.join("modrinth/profiles")],
        );
    }
    // Tests build their own fixture roots and pass them explicitly; they must never read real launcher folders.
    if cfg!(test) {
        return Default::default();
    }
    #[cfg(windows)]
    {
        let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
        let profile = std::env::var_os("USERPROFILE").map(PathBuf::from);
        let mut mmc = Vec::new();
        let mut cf = Vec::new();
        let mut official = Vec::new();
        let mut modrinth = Vec::new();
        if let Some(appdata) = &appdata {
            mmc.push((appdata.join("PrismLauncher/instances"), ImportSource::Prism));
            mmc.push((appdata.join("MultiMC/instances"), ImportSource::Multimc));
            cf.push(appdata.join("CurseForge/minecraft/Instances"));
            official.push(appdata.join(".minecraft"));
            modrinth.push(appdata.join("ModrinthApp/profiles"));
            modrinth.push(appdata.join("com.modrinth.theseus/profiles"));
        }
        if let Some(profile) = &profile {
            mmc.push((profile.join("MultiMC/instances"), ImportSource::Multimc));
            cf.push(profile.join("curseforge/minecraft/Instances"));
        }
        mmc.push((PathBuf::from("C:/MultiMC/instances"), ImportSource::Multimc));
        (mmc, cf, official, modrinth)
    }
    // macOS application-support locations, mirroring the Windows table. There is no `%APPDATA%` equivalent;
    // everything keys off `$HOME`. MultiMC's macOS build keeps its data inside the .app bundle next to the
    // executable, so it has no well-known location here (custom scan covers it); Prism follows the XDG-ish
    // `~/Library/Application Support` convention, the official launcher uses `~/Library/Application
    // Support/minecraft`, and the CurseForge/Modrinth apps use their bundle-id or product folders.
    #[cfg(unix)]
    {
        let mut mmc = Vec::new();
        let mut cf = Vec::new();
        let mut official = Vec::new();
        let mut modrinth = Vec::new();
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            let support = home.join("Library/Application Support");
            mmc.push((support.join("PrismLauncher/instances"), ImportSource::Prism));
            cf.push(support.join("CurseForge/minecraft/Instances"));
            cf.push(support.join("curseforge/minecraft/Instances"));
            official.push(support.join("minecraft"));
            modrinth.push(support.join("ModrinthApp/profiles"));
            modrinth.push(support.join("com.modrinth.theseus/profiles"));
        }
        (mmc, cf, official, modrinth)
    }
}

fn scan_direct_instance(path: &Path, source: ImportSource, ferro_root: Option<&Location>, demo_root: Option<&Location>, parse: ParseWithContext, out: &mut Vec<ImportCandidate>) {
    let scan_roots = vec![path.to_path_buf()];
    let custom_launcher_roots = inferred_custom_launcher_roots(source, scan_roots.iter());
    let ctx = ScanContext::new_with_launcher_roots(
        scan_roots,
        ferro_root.cloned(),
        demo_root.cloned(),
        custom_launcher_roots,
    );
    match parse(path, &ctx) {
        Ok(parsed) => out.push(candidate(source, path.to_path_buf(), Some(path.to_path_buf()), None, &parsed)),
        Err(_) if oversized_metadata(path, source) => out.push(error_candidate(source, path.to_path_buf(), Some(path.to_path_buf()), None, "metadata too large")),
        Err(_) => {}
    }
}

fn scan_custom(path: &Path, ferro_root: Option<&Location>, demo_root: Option<&Location>) -> Vec<ImportCandidate> {
    let mut out = Vec::new();
    if path.is_file() && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) {
        if let Ok(parsed) = parse_mmc_zip(path, false, None) {
            out.push(candidate(ImportSource::Prism, path.to_path_buf(), None, None, &parsed));
        }
        return out;
    }
    if !path.is_dir() {
        return out;
    }
    if path.join("instance.cfg").is_file() && path.join("mmc-pack.json").is_file() {
        scan_direct_instance(path, ImportSource::Prism, ferro_root, demo_root, parse_mmc_folder_with_context, &mut out);
        return out;
    }
    if path.join("minecraftinstance.json").is_file() {
        scan_direct_instance(path, ImportSource::Curseforge, ferro_root, demo_root, parse_curseforge_folder_with_context, &mut out);
        return out;
    }
    if path.join("profile.json").is_file() {
        scan_direct_instance(path, ImportSource::Modrinth, ferro_root, demo_root, parse_modrinth_profile_with_context, &mut out);
        return out;
    }
    if path.join("launcher_profiles.json").is_file() {
        return scan_official(path, ferro_root, demo_root);
    }
    fn mmc_source(root: &Path) -> ImportSource {
        let named = root.file_name().is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().contains("multimc"));
        if named || root.join("multimc.cfg").is_file() { ImportSource::Multimc } else { ImportSource::Prism }
    }
    if path.file_name().is_some_and(|n| n == "instances") {
        let source = path.parent().map_or(ImportSource::Prism, mmc_source);
        let boundary = path.parent().unwrap_or(path);
        out.extend(scan_instance_dirs(path, source, Some(boundary), ferro_root, demo_root, parse_mmc_folder_with_context));
        return out;
    }
    if path.file_name().is_some_and(|n| n == "profiles") {
        out.extend(scan_instance_dirs(path, ImportSource::Modrinth, Some(path), ferro_root, demo_root, parse_modrinth_profile_with_context));
        return out;
    }
    let instances = path.join("instances");
    if instances.is_dir() {
        out.extend(scan_instance_dirs(&instances, mmc_source(path), Some(path), ferro_root, demo_root, parse_mmc_folder_with_context));
    }
    for container in [path.join("Instances"), path.join("minecraft/Instances")] {
        if container.is_dir() {
            out.extend(scan_instance_dirs(&container, ImportSource::Curseforge, Some(&container), ferro_root, demo_root, parse_curseforge_folder_with_context));
        }
    }
    let profiles = path.join("profiles");
    if profiles.is_dir() {
        out.extend(scan_instance_dirs(&profiles, ImportSource::Modrinth, Some(&profiles), ferro_root, demo_root, parse_modrinth_profile_with_context));
    }
    out.extend(scan_instance_dirs(path, ImportSource::Prism, None, ferro_root, demo_root, parse_mmc_folder_with_context));
    out.extend(scan_instance_dirs(path, ImportSource::Curseforge, None, ferro_root, demo_root, parse_curseforge_folder_with_context));
    out.extend(scan_instance_dirs(path, ImportSource::Modrinth, None, ferro_root, demo_root, parse_modrinth_profile_with_context));
    out
}

pub fn detect(extra_paths: &[PathBuf], demo_root: Option<&Path>, ferro_root: &Path) -> Result<Vec<ImportCandidate>> {
    let ferro_root = locate(ferro_root);
    let demo_root = demo_root.map(locate);
    let (mmc_roots, cf_roots, official_roots, modrinth_roots) = default_locations(demo_root.as_ref().map(Location::path));
    let mut out = Vec::new();
    for (root, source) in mmc_roots {
        let boundary = root.parent().unwrap_or(&root).to_path_buf();
        out.extend(scan_instance_dirs(&root, source, Some(&boundary), Some(&ferro_root), demo_root.as_ref(), parse_mmc_folder_with_context));
    }
    for root in cf_roots {
        out.extend(scan_instance_dirs(&root, ImportSource::Curseforge, Some(&root), Some(&ferro_root), demo_root.as_ref(), parse_curseforge_folder_with_context));
    }
    for root in official_roots {
        out.extend(scan_official(&root, Some(&ferro_root), demo_root.as_ref()));
    }
    for root in modrinth_roots {
        out.extend(scan_instance_dirs(&root, ImportSource::Modrinth, Some(&root), Some(&ferro_root), demo_root.as_ref(), parse_modrinth_profile_with_context));
    }
    for path in extra_paths {
        out.extend(scan_custom(path, Some(&ferro_root), demo_root.as_ref()));
    }
    let mut seen = HashSet::new();
    out.retain(|c| seen.insert((c.source, locate(&c.path).key().to_path_buf(), c.profile.clone())));
    out.sort_by_key(|c| (c.source, c.name.to_lowercase()));
    Ok(out)
}

fn candidate_boundary_roots(sel: &ImportCandidate) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(root) = &sel.source_root {
        roots.push(root.clone());
    }
    if sel.path.is_dir() {
        roots.push(sel.path.clone());
    }
    roots
}

/// A link is followed without approval only when it points strictly inside a boundary root. A
/// target that is a boundary root itself, or an ancestor of one (such as the launcher root, which
/// contains the instance and the launcher's own `accounts.json`), always needs approval.
fn follows_within(boundary_roots: &[Location], target: &Location) -> bool {
    boundary_roots.iter().any(|root| path_within(target, root))
        && !boundary_roots.iter().any(|root| path_within(root, target))
}

/// The demo exemption needs both the generator's marker and `demo = true` in `config.toml`, the
/// same flag `Core` uses, so a stray marker file can't expose a real data root.
fn demo_root_of(paths: &Paths) -> Option<PathBuf> {
    let demo_config = std::fs::read_to_string(paths.config())
        .ok()
        .and_then(|text| toml::from_str::<crate::core::Config>(&text).ok())
        .is_some_and(|config| config.demo);
    (demo_config && paths.root.join(crate::demo::MARKER).is_file()).then(|| paths.root.clone())
}

fn candidate_scan_context(sel: &ImportCandidate, paths: &Paths) -> ScanContext {
    let ferro_root = locate(&paths.root);
    let demo_root = demo_root_of(paths).map(|root| locate(&root));
    let roots: Vec<PathBuf> = candidate_boundary_roots(sel)
        .into_iter()
        .filter(|root| candidate_boundary_valid(sel, root, Some(&ferro_root), None))
        .collect();
    let custom_launcher_roots = inferred_custom_launcher_roots(sel.source, roots.iter());
    ScanContext::new_with_launcher_roots(roots, Some(ferro_root), demo_root, custom_launcher_roots)
}

fn parse_candidate(paths: &Paths, sel: &ImportCandidate, extract_zip: bool) -> Result<ParsedImport> {
    let ctx = candidate_scan_context(sel, paths);
    match sel.source {
        ImportSource::Prism | ImportSource::Multimc => {
            if sel.path.is_file() {
                parse_mmc_zip(&sel.path, extract_zip, Some(&paths.root))
            } else {
                parse_mmc_folder_with_context(&sel.path, &ctx)
            }
        }
        ImportSource::Curseforge => parse_curseforge_folder_with_context(&sel.path, &ctx),
        ImportSource::Official => {
            let root = sel.source_root.clone().context("official launcher import is missing its launcher root")?;
            let profile_id = sel.profile.clone().context("official launcher import is missing its profile id")?;
            let text = config_text(&root.join("launcher_profiles.json"))?;
            let v: serde_json::Value = serde_json::from_str(&text)?;
            let profile = v.get("profiles").and_then(|p| p.get(&profile_id)).context("official launcher profile no longer exists")?;
            scan_official(&root, ctx.ferro_root.as_ref(), ctx.demo_root.as_ref()).into_iter().find(|c| c.profile.as_deref() == Some(profile_id.as_str())).context("official launcher profile is not importable")?;
            let version_id = profile.get("lastVersionId").and_then(|x| x.as_str()).context("profile has no lastVersionId")?;
            let mut warnings = Vec::new();
            let (minecraft, loader) = parse_version_id(&root, version_id, &mut warnings)?;
            let name = profile.get("name").and_then(|n| n.as_str()).filter(|n| !n.trim().is_empty()).unwrap_or(&profile_id).to_string();
            let mut config = base_config(name, minecraft, loader);
            if let Some(args) = profile.get("javaArgs").and_then(|x| x.as_str()).filter(|a| !a.trim().is_empty()) {
                config.java.extra_args = split_args(args);
            }
            if let Some(java) = profile.get("javaDir").and_then(|x| x.as_str()).filter(|j| !j.trim().is_empty()) {
                config.java.path = Some(PathBuf::from(java));
            }
            if let Some(res) = profile.get("resolution") {
                let width = res.get("width").and_then(|x| x.as_u64()).filter(|x| *x > 0);
                let height = res.get("height").and_then(|x| x.as_u64()).filter(|x| *x > 0);
                if let (Some(width), Some(height)) = (width, height) {
                    config.window = Some(Resolution { width: width as u32, height: height as u32 });
                }
            }
            let icon_text = profile.get("icon").and_then(|x| x.as_str());
            let icon = parse_launcher_icon(icon_text);
            if icon.is_none() && icon_text.is_some_and(|i| !i.is_empty()) {
                warnings.push("the launcher's built-in icon can't be copied".into());
            }
            let game_dir = official_game_dir(&root, profile).context("profile has no gameDir")?;
            // Official profiles address their game folder indirectly through launcher_profiles.json, while the
            // detected candidate's `path` is the folder the user approved. Compare canonical locations rather
            // than link fingerprints so a profile edited after detection cannot silently retarget the import from
            // a real folder A to a real folder B. This applies equally when either spelling is a junction: both
            // sides are compared after resolving links.
            let detected_root = locate(&sel.path);
            let current_root = locate(&game_dir);
            if !same_path(&detected_root, &current_root) {
                bail!(
                    "the official launcher profile changed since it was detected ({} is now {}); refresh the import list and retry",
                    display_path(detected_root.path()),
                    display_path(current_root.path())
                );
            }
            if !game_dir.is_dir() {
                bail!("official profile game folder {} does not exist", display_path(&game_dir));
            }
            {
                let scan = scan_game_root(&game_dir, &ctx);
                Ok(ParsedImport { config, game_dir: Some(game_dir.clone()), cleanup: None, icon, warnings, size: scan.size, external_links: scan.external_links })
            }
        }
        ImportSource::Modrinth => parse_modrinth_profile_with_context(&sel.path, &ctx),
    }
}

const NOISE_DIRS: [&str; 12] = ["logs", "crash-reports", "cache", ".cache", ".fabric", "libraries", "assets", "versions", "natives", "runtime", "temp", "tmp"];
const METADATA_FILES: [&str; 5] = ["minecraftinstance.json", "profile.json", "manifest.json", "instance.cfg", "mmc-pack.json"];

fn chromium_credential_file(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "cookies"
            | "cookies-journal"
            | "cookies-wal"
            | "cookies-shm"
            | "login data"
            | "login data-journal"
            | "login data-wal"
            | "login data-shm"
            | "web data"
            | "web data-journal"
            | "web data-wal"
            | "web data-shm"
            | "trust tokens"
            | "trust tokens-journal"
            | "trust tokens-wal"
            | "trust tokens-shm"
            | "login data for account"
            | "login data for account-journal"
            | "login data for account-wal"
            | "login data for account-shm"
    )
}

fn launcher_credential_file(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name == "accounts.json"
        || name == "lastlogin"
        || name == "auth.json"
        || name == "minecraft_auth.json"
        || name == "app.db"
        || name.starts_with("app.db-")
        || (name.starts_with("launcher_accounts") && name.ends_with(".json"))
        || (name.starts_with("launcher_profiles") && name.ends_with(".json"))
        || name.starts_with("launcher_msa_credentials")
        || name == "local state"
        || chromium_credential_file(&name)
        || name == "network persistent state"
}

/// Chromium/Electron state directories are never copied, even inside an approved external link. `Network` looks
/// broad for a game folder, but Minecraft state lives in clearly named game directories; a top-level or nested
/// browser profile directory by this name is far more likely to hold cookies, cache and local storage.
fn chromium_state_dir(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "local storage" | "session storage" | "indexeddb" | "network" | "partitions" | "gpucache" | "code cache"
    )
}

fn path_has_chromium_state_dir_component(path: &Path) -> bool {
    path.components().any(|component| {
        let Component::Normal(name) = component else { return false };
        chromium_state_dir(&name.to_string_lossy())
    })
}

fn browser_data_skip_warning(path: &Path) -> String {
    format!("{} looks like browser data; skipped it", path.display())
}

fn logical_link_key(path: &str) -> String {
    crate::sys::windows_uppercase(&path.replace('\\', "/"))
}

/// An approval fingerprint: the logical link path and the target's identity key, kept lossless.
type LinkKey = (String, PathBuf);

fn approved_link_key(path: &str, target: &Location) -> LinkKey {
    (logical_link_key(path), target.key().to_path_buf())
}

fn approved_wire_link_key(path: &str, target: &Path) -> LinkKey {
    approved_link_key(path, &locate_final(target))
}

fn approved_link_keys(links: &[ImportExternalLink]) -> HashSet<LinkKey> {
    links.iter().filter(|link| !link.refused).map(|link| approved_wire_link_key(&link.path, &link.target)).collect()
}

#[derive(Debug, Clone)]
struct LinkPolicy {
    boundary_roots: Vec<Location>,
    approved_external: HashSet<LinkKey>,
    ferro_root: Location,
    destination: Location,
    demo_root: Option<Location>,
    launcher_roots: Vec<Location>,
}

impl LinkPolicy {
    fn new(paths: &Paths, destination: &Path, sel: &ImportCandidate) -> Self {
        let demo_root = demo_root_of(paths).map(|root| locate(&root));
        let ferro_root = locate(&paths.root);
        let destination = locate(destination);
        let candidate_roots = candidate_boundary_roots(sel);
        let custom_launcher_roots = inferred_custom_launcher_roots(sel.source, candidate_roots.iter());
        let boundary_roots: Vec<Location> = candidate_roots
            .into_iter()
            .filter(|root| !is_link(root))
            .filter(|root| candidate_boundary_valid(sel, root, Some(&ferro_root), Some(&destination)))
            .map(|p| locate(&p))
            .collect();
        let mut launcher_roots = launcher_application_roots(demo_root.as_ref().map(Location::path));
        for root in custom_launcher_roots {
            push_launcher_root(&mut launcher_roots, root);
        }
        Self {
            boundary_roots,
            approved_external: approved_link_keys(&sel.approved_external_links),
            ferro_root,
            destination,
            launcher_roots,
            demo_root,
        }
    }

    fn follows_automatically(&self, target: &Location) -> bool {
        follows_within(&self.boundary_roots, target)
    }

    fn forbidden(&self, target: &Location) -> Option<String> {
        forbidden_target_reason(target, Some(&self.ferro_root), Some(&self.destination), self.demo_root.as_ref())
    }

    fn in_launcher_or_browser_state(&self, target: &Location) -> bool {
        path_is_in_launcher_or_browser_state(target, &self.launcher_roots)
    }

    fn approved(&self, logical: &str, target: &Location) -> bool {
        self.approved_external.contains(&approved_link_key(logical, target))
    }

    fn approved_path_has_other_target(&self, logical: &str, target: &Location) -> bool {
        let logical = logical_link_key(logical);
        let target = target.key();
        self.approved_external.iter().any(|(path, approved_target)| path.as_str() == logical && approved_target.as_path() != target)
    }
}

fn followed_link_target(label: &Path, path: &Path, policy: &LinkPolicy, warnings: &mut Vec<String>) -> Option<Location> {
    let target = match std::fs::canonicalize(path).map(|target| locate(&target)) {
        Ok(target) => target,
        Err(e) => {
            warnings.push(format!("{} is a link, but its target can't be resolved: {e}", label.display()));
            return None;
        }
    };
    let shown = display_path(target.path());
    if let Some(reason) = policy.forbidden(&target) {
        warnings.push(format!("{} is a link to {shown}; refusing to follow it because it is {reason}", label.display()));
        return None;
    }
    let logical = logical_path(label);
    if policy.in_launcher_or_browser_state(&target) {
        warnings.push(format!(
            "{} is a link to {shown}; refusing to follow it because it is {LAUNCHER_OR_BROWSER_STATE_REASON}",
            label.display()
        ));
        return None;
    }
    if policy.follows_automatically(&target) || policy.approved(&logical, &target) {
        warnings.push(format!("{} is a link to {shown}; copied its contents", label.display()));
        return Some(target);
    }
    if policy.approved_path_has_other_target(&logical, &target) {
        warnings.push(format!("{} is a link to {shown}; its target changed since detection, so it was skipped", label.display()));
    } else {
        warnings.push(format!("{} is a link to {shown} outside the launcher's folder; skipped it", label.display()));
    }
    None
}

/// The one game root an import copies from, resolved and checked once. Both the game-tree copy and the content
/// import use this exact path and never resolve the source folder again.
///
/// This is still a path pin, not an open directory handle. Revalidating it before every scan closes the practical
/// junction-swap race, but a root swapped after that revalidation can still influence which entries the scan sees;
/// file copies are then handle-verified against their allowed source roots, so the residual risk is unwanted
/// metadata scanning, not copying files from outside the approved tree.
struct PinnedRoot {
    location: Location,
}

fn revalidate_pinned_root(root: &PinnedRoot) -> Result<()> {
    let path = root.location.path();
    if is_link(path) {
        bail!(
            "the game folder {} changed into a link during the import; refusing to continue",
            display_path(path)
        );
    }
    let current = std::fs::canonicalize(path)
        .map(|current| locate(&current))
        .with_context(|| format!("revalidating the game folder {}", display_path(path)))?;
    if !same_path(&current, &root.location) {
        bail!(
            "the game folder {} now resolves to {} during the import; refusing to continue",
            display_path(path),
            display_path(current.path())
        );
    }
    Ok(())
}

/// Resolves the parsed game folder against the link policy. A real, non-reparse root is accepted explicitly; a
/// reparse-rooted folder is copied only when it exactly matches an approved external link. The classification is
/// recomputed at import time, compared with detection when the client round-tripped it, and an unapproved external
/// or refused root is skipped with a warning (settings-only import).
fn root_link<'a>(links: &'a [ImportExternalLink], logical: &str) -> Option<&'a ImportExternalLink> {
    let logical = logical_link_key(logical);
    links.iter().find(|link| logical_link_key(&link.path) == logical)
}

fn root_link_fingerprint(link: &ImportExternalLink) -> (String, PathBuf, bool) {
    let (logical, target) = approved_wire_link_key(&link.path, &link.target);
    (logical, target, link.refused)
}

fn resolve_game_root(
    game_dir: &Path,
    sel: &ImportCandidate,
    current_links: &[ImportExternalLink],
    policy: &LinkPolicy,
    zip_temp: Option<&Path>,
    warnings: &mut Vec<String>,
) -> Result<Option<PinnedRoot>> {
    let target = std::fs::canonicalize(game_dir)
        .map(|target| locate(&target))
        .with_context(|| format!("resolving the game folder {}", display_path(game_dir)))?;
    let shown = display_path(target.path());
    if let Some(temp) = zip_temp {
        let temp = std::fs::canonicalize(temp).map(|temp| locate(&temp)).context("resolving the zip extraction folder")?;
        if path_within(&target, &temp) {
            return Ok(Some(PinnedRoot { location: target }));
        }
        bail!(
            "the extracted game folder resolves to {shown}, outside the extraction folder; refusing to import it"
        );
    }
    let logical = game_root_logical(game_dir);
    let detected_root = root_link(&sel.external_links, &logical).map(root_link_fingerprint);
    let current_root_link = root_link(current_links, &logical);
    let current_root = current_root_link.map(root_link_fingerprint);
    if sel.external_links_detected && detected_root != current_root {
        bail!("the game folder {logical} changed since detection; detect again and retry");
    }
    let linked_root = uses_reparse_path(game_dir, &target);
    let skip_warning = |reason: &str| {
        if linked_root {
            format!(
                "the game folder {logical} links to {shown}, which is {reason}; skipped it and imported settings only"
            )
        } else {
            format!("the game folder {shown} is {reason}; skipped it and imported settings only")
        }
    };
    if let Some(reason) = policy.forbidden(&target) {
        if current_root_link.is_some() {
            warnings.push(skip_warning(&reason));
            return Ok(None);
        }
        bail!(
            "the game folder {logical} now resolves to {shown}, which is {reason}; refusing to import it"
        );
    }
    if linked_root && policy.in_launcher_or_browser_state(&target) {
        if current_root_link.is_some() {
            warnings.push(skip_warning(LAUNCHER_OR_BROWSER_STATE_REASON));
            return Ok(None);
        }
        bail!(
            "the game folder {logical} now resolves to {shown}, which is {LAUNCHER_OR_BROWSER_STATE_REASON}; refusing to import it"
        );
    }
    if !linked_root || policy.approved(&logical, &target) {
        return Ok(Some(PinnedRoot { location: target }));
    }
    if current_root_link.is_some() {
        warnings.push(skip_warning("outside the launcher's folder"));
        return Ok(None);
    }
    bail!(
        "the game folder {logical} changed since detection and now resolves to {shown}, outside the launcher's folder; detect again and retry"
    )
}

#[derive(Debug)]
struct CopyFile {
    source: PathBuf,
    rel: PathBuf,
    allowed_root: Location,
}

#[derive(Debug)]
enum CopyFileError {
    Policy(String),
    Io(std::io::Error),
}

impl From<std::io::Error> for CopyFileError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

struct VerifiedSource {
    file: std::fs::File,
    len: u64,
}

#[cfg(windows)]
fn open_verified_source(
    path: &Path,
    allowed_root: &Location,
    label: &Path,
) -> std::result::Result<VerifiedSource, CopyFileError> {
    let file = crate::fs::open_file_no_reparse(path)?;
    let attributes = crate::fs::file_attribute_tag(&file)?;
    if attributes.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(CopyFileError::Policy(format!(
            "{} changed into a link after scanning; skipped it",
            label.display()
        )));
    }
    if attributes.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        return Err(CopyFileError::Policy(format!(
            "{} changed into a folder after scanning; skipped it",
            label.display()
        )));
    }
    // The handle's final path is already authoritative. Resolving it again would be a second namespace lookup that
    // need not reach the object this handle has open.
    let final_path = locate_final(&crate::fs::final_path_by_handle(&file)?);
    if !path_within(&final_path, allowed_root) {
        return Err(CopyFileError::Policy(format!(
            "{} now resolves outside its approved source; skipped it",
            label.display()
        )));
    }
    if relative_path_within(&final_path, allowed_root).is_some_and(|rel| path_has_browser_or_account_state_component(&rel)) {
        return Err(CopyFileError::Policy(format!(
            "{} resolves to launcher or browser state; skipped it",
            label.display()
        )));
    }
    let len = file.metadata()?.len();
    Ok(VerifiedSource { file, len })
}

/// POSIX version of the verified-open: `open_file_no_reparse` fails with `ELOOP` when the final component is a
/// symlink, which is the same "changed into a link" policy refusal the Windows reparse-point flag expresses. The
/// directory test is `fstat` on the already-open descriptor, and the final path comes from the handle (`F_GETPATH`),
/// so no step re-resolves the namespace. One POSIX difference: a hard-linked file can resolve to a sibling name
/// outside the scanned tree even though the entry itself never moved; that fails closed as "outside its approved
/// source", which is the safe direction for an import copy.
#[cfg(unix)]
fn open_verified_source(
    path: &Path,
    allowed_root: &Location,
    label: &Path,
) -> std::result::Result<VerifiedSource, CopyFileError> {
    let file = match crate::fs::open_file_no_reparse(path) {
        Ok(file) => file,
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Err(CopyFileError::Policy(format!(
                "{} changed into a link after scanning; skipped it",
                label.display()
            )));
        }
        Err(error) => return Err(CopyFileError::Io(error)),
    };
    if file.metadata()?.is_dir() {
        return Err(CopyFileError::Policy(format!(
            "{} changed into a folder after scanning; skipped it",
            label.display()
        )));
    }
    // The handle's final path is already authoritative. Resolving it again would be a second namespace lookup that
    // need not reach the object this handle has open.
    let final_path = locate_final(&crate::fs::final_path_by_handle(&file)?);
    if !path_within(&final_path, allowed_root) {
        return Err(CopyFileError::Policy(format!(
            "{} now resolves outside its approved source; skipped it",
            label.display()
        )));
    }
    if relative_path_within(&final_path, allowed_root).is_some_and(|rel| path_has_browser_or_account_state_component(&rel)) {
        return Err(CopyFileError::Policy(format!(
            "{} resolves to launcher or browser state; skipped it",
            label.display()
        )));
    }
    let len = file.metadata()?.len();
    Ok(VerifiedSource { file, len })
}

fn rewind_source(file: &mut std::fs::File) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(0)).map(|_| ())
}

fn copy_from_verified_source(source: &mut std::fs::File, target: &Path) -> std::io::Result<()> {
    rewind_source(source)?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut out = std::fs::File::create(target)?;
    std::io::copy(source, &mut out)?;
    Ok(())
}

fn copy_verified_file(
    path: &Path,
    target: &Path,
    allowed_root: &Location,
    label: &Path,
) -> std::result::Result<(), CopyFileError> {
    let mut verified = open_verified_source(path, allowed_root, label)?;
    copy_from_verified_source(&mut verified.file, target)?;
    Ok(())
}

struct CopyScan<'a> {
    files: Vec<CopyFile>,
    warnings: Vec<String>,
    visited: HashSet<PathBuf>,
    policy: &'a LinkPolicy,
}

impl<'a> CopyScan<'a> {
    fn visit_dir(&mut self, actual_dir: &Path, logical_dir: &Path, allowed_root: &Location) {
        if !self.visited.insert(locate(actual_dir).key().to_path_buf()) {
            if !logical_dir.as_os_str().is_empty() {
                self.warnings.push(format!("{} reaches a directory that was already copied; skipped it to avoid a link cycle", logical_dir.display()));
            }
            return;
        }
        let read = match std::fs::read_dir(actual_dir) {
            Ok(read) => read,
            Err(e) => {
                self.warnings
                    .push(format!("couldn't read {}: {e}", display_path(actual_dir)));
                return;
            }
        };
        let mut entries = Vec::new();
        for entry in read {
            match entry {
                Ok(entry) => entries.push(entry),
                Err(e) => self.warnings.push(format!(
                    "couldn't read an entry in {}: {e}",
                    display_path(actual_dir)
                )),
            }
        }
        entries.sort_by_key(|a| a.file_name());
        let mut linked = Vec::new();
        let mut real = Vec::new();
        for entry in entries {
            if entry.file_type().is_ok_and(|t| t.is_symlink()) {
                linked.push(entry)
            } else {
                real.push(entry)
            }
        }
        real.extend(linked);
        for entry in real {
            let name = entry.file_name();
            let rel = if logical_dir.as_os_str().is_empty() {
                PathBuf::from(&name)
            } else {
                logical_dir.join(&name)
            };
            let first = rel
                .components()
                .next()
                .and_then(|c| c.as_os_str().to_str())
                .unwrap_or("");
            let depth = rel.components().count();
            let mut path = entry.path();
            let mut entry_allowed_root = allowed_root.clone();
            let file_type = match entry.file_type() {
                Ok(t) => t,
                Err(e) => {
                    self.warnings
                        .push(format!("couldn't inspect {}: {e}", display_path(&path)));
                    continue;
                }
            };
            if file_type.is_symlink() {
                let Some(target) =
                    followed_link_target(&rel, &path, self.policy, &mut self.warnings)
                else {
                    continue;
                };
                path = target.path().to_path_buf();
                entry_allowed_root = target;
            }
            let metadata = match std::fs::metadata(&path) {
                Ok(metadata) => metadata,
                Err(e) => {
                    self.warnings
                        .push(format!("couldn't inspect {}: {e}", display_path(&path)));
                    continue;
                }
            };
            if metadata.is_dir() {
                // Reparse targets have already passed the full canonical launcher/browser-state policy. For the
                // real tree below the pinned root, inspect the logical components instead: legitimate launcher
                // instances themselves live inside launcher roots, so the launcher-root half of that policy cannot
                // apply here. Browser-shaped directories are user-visible skips because mods can legitimately use
                // names such as Network or IndexedDB for their own data.
                let target_state_dir = path.file_name().is_some_and(|name| chromium_state_dir(&name.to_string_lossy()));
                if path_has_chromium_state_dir_component(&rel) || target_state_dir {
                    self.warnings.push(browser_data_skip_warning(&rel));
                    continue;
                }
                if depth == 1 && NOISE_DIRS.contains(&first) {
                    continue;
                }
                self.visit_dir(&path, &rel, &entry_allowed_root);
                continue;
            }
            if !metadata.is_file() {
                continue;
            }
            let target_credential_file = path.file_name().is_some_and(|name| launcher_credential_file(&name.to_string_lossy()));
            if path_has_browser_or_account_state_component(&rel) || target_credential_file {
                self.warnings.push(browser_data_skip_warning(&rel));
                continue;
            }
            if depth == 1 && METADATA_FILES.contains(&first) {
                continue;
            }
            if depth == 2 && ContentKind::ALL.iter().any(|k| k.dir() == first) {
                let name = entry.file_name().to_string_lossy().into_owned();
                if content_file_name(&name).is_some() {
                    continue;
                }
            }
            self.files.push(CopyFile {
                source: path,
                rel,
                allowed_root: entry_allowed_root,
            });
        }
    }
}

/// Copies the pinned game root. Every file is opened without following reparse points and its final path is checked
/// against the root it was scanned under, so a folder or file swapped for a link mid-copy is skipped.
///
/// Known limit: a file swapped mid-copy for a *hard link* to a file outside the source is still copied. A hard link
/// has no target to resolve; its final path is the in-source name, so no path check can tell it apart. Counting
/// `nNumberOfLinks` doesn't help either, because files that legitimately carry several links (other launchers'
/// stores, deduplicating tools) look identical, and recording a per-file baseline would mean opening every file
/// during scanning too. Creating that hard link needs write access to the source folder and read access to the
/// outside file, i.e. a process already running as this user.
fn copy_game_tree(
    root: &PinnedRoot,
    dest: &Path,
    progress: &ProgressFn,
    policy: &LinkPolicy,
) -> Result<Vec<String>> {
    revalidate_pinned_root(root)?;
    let mut scan = CopyScan {
        files: Vec::new(),
        warnings: Vec::new(),
        visited: HashSet::new(),
        policy,
    };
    scan.visit_dir(root.location.path(), Path::new(""), &root.location);
    let files = scan.files;
    let total = files.len() as u64;
    progress("copying", 0, total);
    let mut warnings = scan.warnings;
    for (done, file) in files.into_iter().enumerate() {
        let target = dest.join(&file.rel);
        match copy_verified_file(&file.source, &target, &file.allowed_root, &file.rel) {
            Ok(()) => {}
            Err(CopyFileError::Policy(warning)) => warnings.push(warning),
            Err(CopyFileError::Io(e)) => {
                return Err(e)
                    .with_context(|| format!("copying {} into the instance", file.rel.display()));
            }
        }
        progress("copying", done as u64 + 1, total);
    }
    Ok(warnings)
}

fn content_file_name(name: &str) -> Option<(&str, bool)> {
    if let Some(enabled) = name.strip_suffix(".disabled") {
        if enabled.ends_with(".jar") || enabled.ends_with(".zip") {
            return Some((enabled, false));
        }
        return None;
    }
    if name.ends_with(".jar") || name.ends_with(".zip") {
        return Some((name, true));
    }
    None
}

fn ensure_store(
    paths: &Paths,
    source: &mut std::fs::File,
    len: u64,
    sha1: &str,
) -> Result<(PathBuf, bool)> {
    let store = store_path(paths, sha1);
    if store.is_file() && std::fs::metadata(&store).is_ok_and(|m| m.len() == len) {
        return Ok((store, false));
    }
    std::fs::create_dir_all(store.parent().expect("store path has a parent"))?;
    let tmp = store.with_file_name(format!(
        "{}.{}",
        store.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        uuid::Uuid::new_v4().simple()
    ));
    let copied = (|| -> std::io::Result<()> {
        rewind_source(source)?;
        let mut out = std::fs::File::create(&tmp)?;
        std::io::copy(source, &mut out)?;
        Ok(())
    })();
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    match std::fs::rename(&tmp, &store) {
        Ok(()) => Ok((store, true)),
        Err(_) if store.is_file() => {
            let _ = std::fs::remove_file(&tmp);
            Ok((store, false))
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e.into())
        }
    }
}

fn import_content_files(
    paths: &Paths,
    root: &PinnedRoot,
    instance: &Instance,
    progress: &ProgressFn,
    policy: &LinkPolicy,
    created_store: &mut Vec<PathBuf>,
) -> Result<Vec<String>> {
    revalidate_pinned_root(root)?;
    struct SourceFile {
        path: PathBuf,
        disk_name: String,
        file_name: String,
        enabled: bool,
        kind: ContentKind,
        allowed_root: Location,
    }

    let mut warnings = Vec::new();
    let mut entries = Vec::new();
    let game = instance.game_dir();
    let mut source_files = Vec::new();
    let source_root = root.location.clone();
    for folder_kind in ContentKind::ALL {
        let mut folder = root.location.path().join(folder_kind.dir());
        if !folder.exists() {
            continue;
        }
        let mut folder_allowed_root = source_root.clone();
        if std::fs::symlink_metadata(&folder).is_ok_and(|m| m.file_type().is_symlink()) {
            let Some(target) =
                followed_link_target(Path::new(folder_kind.dir()), &folder, policy, &mut warnings)
            else {
                continue;
            };
            folder = target.path().to_path_buf();
            folder_allowed_root = target;
        }
        if !folder.is_dir() {
            continue;
        }
        let Ok(read) = std::fs::read_dir(&folder) else {
            continue;
        };
        for file in read.flatten() {
            let disk_name = file.file_name().to_string_lossy().into_owned();
            let Some((file_name, enabled)) =
                content_file_name(&disk_name).map(|(name, enabled)| (name.to_string(), enabled))
            else {
                continue;
            };
            let mut path = file.path();
            let mut allowed_root = folder_allowed_root.clone();
            let file_type = match file.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if file_type.is_symlink() {
                let label = Path::new(folder_kind.dir()).join(&disk_name);
                let Some(target) = followed_link_target(&label, &path, policy, &mut warnings)
                else {
                    continue;
                };
                path = target.path().to_path_buf();
                allowed_root = target;
            }
            if !std::fs::metadata(&path).is_ok_and(|m| m.is_file()) {
                continue;
            }
            source_files.push(SourceFile {
                path,
                disk_name,
                file_name,
                enabled,
                kind: folder_kind,
                allowed_root,
            });
        }
    }
    // Deterministic order also makes duplicate handling stable: an enabled file wins over a `.disabled` copy of
    // the same content file.
    source_files.sort_by_key(|a| (a.kind as u8, a.disk_name.to_lowercase(), !a.enabled));
    let mut seen_destinations = HashSet::new();
    let mut seen_manifest_names = HashSet::new();
    for file in source_files {
        let mut verified = match open_verified_source(&file.path, &file.allowed_root, &Path::new(file.kind.dir()).join(&file.disk_name)) {
            Ok(verified) => verified,
            Err(CopyFileError::Policy(warning)) => {
                warnings.push(warning);
                continue;
            }
            Err(CopyFileError::Io(e)) => {
                return Err(e)
                    .with_context(|| format!("opening {} for import", display_path(&file.path)));
            }
        };
        rewind_source(&mut verified.file)
            .with_context(|| format!("reading {}", display_path(&file.path)))?;
        match local_content::detect_kind_reader(&mut verified.file, &file.path) {
            Ok(_) => {
                // The folder the file came from is authoritative. Some old Forge jars also look like resource
                // packs because they carry pack.mcmeta; they must never move out of mods/.
                let kind = file.kind;
                let file_name = file.file_name.clone();
                let title = Path::new(&file_name)
                    .file_stem()
                    .map_or(file_name.clone(), |s| s.to_string_lossy().into_owned());
                let probe = ContentEntry {
                    file_name: file_name.clone(),
                    kind,
                    title: title.clone(),
                    enabled: file.enabled,
                    ..content::blank(kind)
                };
                let dest = probe.path(&game);
                let dest_key = dest.to_string_lossy().replace('\\', "/").to_lowercase();
                let manifest_key = (kind as u8, file_name.to_lowercase());
                if !seen_destinations.insert(dest_key) || !seen_manifest_names.insert(manifest_key)
                {
                    warnings.push(format!(
                        "{} is a duplicate content file; skipped it before writing anything",
                        file.disk_name
                    ));
                    continue;
                }
                rewind_source(&mut verified.file)
                    .with_context(|| format!("hashing {}", display_path(&file.path)))?;
                let sha1 = download::sha1_reader(&mut verified.file)
                    .with_context(|| format!("hashing {}", display_path(&file.path)))?;
                let size = verified.len;
                let (store, created) = ensure_store(paths, &mut verified.file, size, &sha1)
                    .with_context(|| format!("storing {}", display_path(&file.path)))?;
                if created {
                    created_store.push(store.clone());
                }
                let entry = ContentEntry {
                    file_name,
                    kind,
                    title,
                    sha1,
                    size,
                    enabled: file.enabled,
                    ..content::blank(kind)
                };
                link_from_store(&store, &entry.path(&game)).with_context(|| {
                    format!("linking {} into the instance", display_path(&file.path))
                })?;
                entries.push(entry);
            }
            Err(e) => {
                warnings.push(format!("{} wasn't recognised as a mod, resource pack or shader pack; copied without content tracking: {e:#}", display_path(&file.path)));
                let dest = game.join(file.kind.dir()).join(&file.disk_name);
                copy_from_verified_source(&mut verified.file, &dest).with_context(|| {
                    format!("copying {} into the instance", display_path(&file.path))
                })?;
            }
        }
    }
    entries.sort_by_key(|e| (e.kind as u8, e.title.to_lowercase()));
    progress("content", 0, entries.len() as u64);
    content::save(
        instance,
        &content::ContentManifest {
            entries: entries.clone(),
        },
    )?;
    progress("content", entries.len() as u64, entries.len() as u64);
    Ok(warnings)
}

fn install_icon(instance: &Instance, icon: Option<IconInput>, warnings: &mut Vec<String>) {
    let Some(icon) = icon else { return };
    let bytes = match icon {
        IconInput::Path(path) => match read_bytes_limited(&path, MAX_ICON_BYTES, "instance icon") {
            Ok(bytes) => bytes,
            Err(e) => {
                warnings.push(format!("couldn't read the instance icon {}: {e:#}", display_path(&path)));
                return;
            }
        },
        IconInput::Bytes(bytes) => bytes,
    };
    if bytes.len() as u64 > MAX_ICON_BYTES {
        warnings.push("the instance icon is larger than 1 MiB; skipped it".into());
        return;
    }
    let format = match image::guess_format(&bytes) {
        Ok(format) => format,
        Err(_) => {
            warnings.push("the instance icon isn't a PNG, JPEG, WebP or GIF image".into());
            return;
        }
    };
    if !matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP | image::ImageFormat::Gif) {
        warnings.push("the instance icon format isn't supported".into());
        return;
    }
    let decoded = match image::load_from_memory(&bytes) {
        Ok(decoded) => decoded,
        Err(e) => {
            warnings.push(format!("couldn't decode the instance icon: {e}"));
            return;
        }
    };
    let mut png = Vec::new();
    if let Err(e) = decoded.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png) {
        warnings.push(format!("couldn't convert the instance icon: {e}"));
        return;
    }
    if let Err(e) = crate::fs::write_atomic(&instance.dir.join("icon.png"), &png) {
        warnings.push(format!("couldn't save the instance icon: {e}"));
    }
}

fn sanitise_imported_memory(config: &mut InstanceConfig, warnings: &mut Vec<String>, total_memory_mb: u32) {
    let original = (config.java.memory_min_mb, config.java.memory_max_mb);
    let ceiling = crate::settings::memory_ceiling(total_memory_mb);
    config.java.memory_max_mb = config.java.memory_max_mb.clamp(crate::settings::MIN_MEMORY_MB, ceiling);
    config.java.memory_min_mb = config.java.memory_min_mb.clamp(128, config.java.memory_max_mb);
    if (config.java.memory_min_mb, config.java.memory_max_mb) != original {
        warnings.push(format!(
            "imported memory settings were adjusted to {}-{} MB so they fit this PC",
            config.java.memory_min_mb, config.java.memory_max_mb
        ));
    }
}

fn warn_uninstallable_loader(config: &InstanceConfig, warnings: &mut Vec<String>) {
    if matches!(config.loader, Loader::NeoForge { .. }) && crate::meta::neoforge_series(&config.minecraft).is_none() {
        warnings.push(format!("NeoForge has no installable series for Minecraft {}; the instance was imported but ferro can't install that loader combination", config.minecraft));
    }
}

fn import_id_fallback(sel: &ImportCandidate) -> Option<String> {
    let name = if sel.path.is_file() { sel.path.file_stem() } else { sel.path.file_name() };
    name.and_then(|n| n.to_str()).map(str::to_string)
}

fn estimated_copy_bytes(parsed: &ParsedImport, sel: &ImportCandidate) -> u64 {
    let approved = approved_link_keys(&sel.approved_external_links);
    let external = parsed
        .external_links
        .iter()
        .filter(|link| approved.contains(&approved_wire_link_key(&link.path, &link.target)))
        .fold(0u64, |total, link| total.saturating_add(link.size));
    parsed.size.saturating_add(external)
}

fn remeasure_capped_approved_links(
    paths: &Paths,
    parsed: &mut ParsedImport,
    sel: &ImportCandidate,
    progress: &ProgressFn,
) {
    let approved = approved_link_keys(&sel.approved_external_links);
    let capped_at_detection: HashSet<_> = sel
        .approved_external_links
        .iter()
        .filter(|link| !link.refused && link.size_capped)
        .map(|link| approved_wire_link_key(&link.path, &link.target))
        .collect();
    let total = parsed
        .external_links
        .iter()
        .filter(|link| {
            let key = approved_wire_link_key(&link.path, &link.target);
            approved.contains(&key) && (link.size_capped || capped_at_detection.contains(&key))
        })
        .count();
    if total == 0 {
        return;
    }
    progress("measuring", 0, total as u64);
    let demo_root = paths
        .root
        .join(crate::demo::MARKER)
        .is_file()
        .then(|| paths.root.clone());
    let ctx = ScanContext::new(Vec::new(), Some(locate(&paths.root)), demo_root.map(|root| locate(&root)));
    let mut done = 0u64;
    for link in &mut parsed.external_links {
        let key = approved_wire_link_key(&link.path, &link.target);
        if approved.contains(&key) && (link.size_capped || capped_at_detection.contains(&key)) {
            let measured = measure_link_target_uncapped(&locate(&link.target), &ctx, progress);
            link.size = measured.size;
            link.size_capped = measured.capped;
            done += 1;
            progress("measuring", done, total as u64);
        }
    }
}

fn check_final_copy_space(paths: &Paths, parsed: &ParsedImport, sel: &ImportCandidate) -> Result<()> {
    let size = estimated_copy_bytes(parsed, sel);
    let free = free_space_near(&paths.root)?;
    validate_copy_free_space(size, free, "copying imported game data into ferro")
}

const ROLLBACK_ATTEMPTS: u32 = 5;
const ROLLBACK_RETRY_DELAY: Duration = Duration::from_millis(200);

/// Removes the half-imported instance. It is renamed into `.trash` first so a folder that can't be fully deleted
/// (an antivirus scanner holding a handle, for example) never stays visible as a broken instance. The rename is
/// retried briefly; if it keeps failing the folder is deleted in place, and if that fails too the error names the
/// folder that was left behind.
fn rollback_failed_import(paths: &Paths, instance: &Instance) -> Result<()> {
    rollback_dir(&paths.instances().join(".trash"), &instance.id, &instance.dir, ROLLBACK_ATTEMPTS, ROLLBACK_RETRY_DELAY)
}

fn rollback_dir(trash: &Path, id: &str, dir: &Path, attempts: u32, delay: Duration) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    let mut last_error = None;
    if std::fs::create_dir_all(trash).is_ok() {
        for attempt in 0..attempts {
            let target = trash.join(format!("{id}-{}", uuid::Uuid::new_v4().simple()));
            match std::fs::rename(dir, &target) {
                Ok(()) => {
                    // A leftover inside .trash is invisible and is retried by the next instance cleanup.
                    let _ = std::fs::remove_dir_all(&target);
                    return Ok(());
                }
                Err(e) => last_error = Some(e),
            }
            if attempt + 1 < attempts {
                std::thread::sleep(delay);
            }
        }
    }
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(_) if !dir.exists() => Ok(()),
        Err(e) => {
            let rename = last_error.map(|r| format!(" (moving it to the trash failed: {r})")).unwrap_or_default();
            Err(anyhow::anyhow!(
                "couldn't remove the partly imported instance at {}: {e}{rename}; delete that folder manually",
                display_path(dir)
            ))
        }
    }
}

/// Removes store files this import created that nothing links to any more (link count 1 means only the store copy
/// is left). Files that existed before the import, or that something else linked meanwhile, stay.
fn remove_orphaned_store_files(created: &[PathBuf]) {
    for store in created {
        if crate::sys::link_count(store).is_ok_and(|links| links == 1) {
            let _ = std::fs::remove_file(store);
        }
    }
}

/// Marker error: the import was refused because a probe found the source instance is in use. unix-only
/// because Windows never needs it — there the copy itself fails with a sharing violation.
#[cfg(unix)]
#[derive(Debug)]
struct InstanceInUse;

#[cfg(unix)]
impl std::fmt::Display for InstanceInUse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a world session lock is held by another process")
    }
}

#[cfg(unix)]
impl std::error::Error for InstanceInUse {}

/// True when another process holds a POSIX byte-range lock on `path`. This is the lock protocol java's
/// `FileChannel.lock()` (and therefore Minecraft's `session.lock`) uses. Note `flock` — what ferro's own
/// file locks use — would *not* see these on every unix, so the probe must be `fcntl F_GETLK`: it reports
/// the first conflicting lock's type, or `F_UNLCK` when nothing conflicts. Unknown answers fail open,
/// mirroring the "unknown facts skip their check" rule in preflight: a probe failure must not block imports.
// `l_type`/`l_whence` are `c_short` in the POSIX spec, but libc typedefs differ across unices (on macOS the
// constants are already `i16`, making the cast a same-type no-op clippy flags; on other unices it is required).
#[cfg(unix)]
#[allow(clippy::unnecessary_cast)]
fn posix_file_locked(path: &Path) -> bool {
    use std::os::unix::io::AsRawFd;
    let Ok(file) = std::fs::File::open(path) else { return false };
    let mut fl: libc::flock = unsafe { std::mem::zeroed() };
    fl.l_type = libc::F_WRLCK as i16;
    fl.l_whence = libc::SEEK_SET as i16;
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut fl) } != 0 {
        return false;
    }
    fl.l_type != libc::F_UNLCK as i16
}

/// The running-instance probe for unix. POSIX copies never fail with sharing violations, so without this a
/// world would be copied while the game is actively writing it. Minecraft holds a POSIX byte-range lock on
/// each loaded world's `session.lock` (plus the root one in some layouts); probing exactly those files costs
/// one open per world instead of doubling the opens of the copy itself, and they are the only files the game
/// locks. (Launchers like Prism/MultiMC never locked files even on Windows — the sharer was always the game.)
#[cfg(unix)]
fn game_instance_running(game_dir: &Path) -> bool {
    let mut candidates = vec![game_dir.join("session.lock")];
    if let Ok(entries) = std::fs::read_dir(game_dir.join("saves")) {
        for entry in entries.flatten() {
            candidates.push(entry.path().join("session.lock"));
        }
    }
    candidates.iter().any(|candidate| posix_file_locked(candidate))
}

fn is_sharing_violation(error: &anyhow::Error) -> bool {
    // ERROR_SHARING_VIOLATION (32) and ERROR_LOCK_VIOLATION (33): the source launcher or the game holds the file.
    // (Matched only on Windows; these raw codes mean EPIPE/ERANGE on unix, where sharing violations do not
    // exist — the `InstanceInUse` probe marker plays this role instead.)
    #[cfg(windows)]
    {
        error
            .chain()
            .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
            .any(|io| matches!(io.raw_os_error(), Some(32 | 33)))
    }
    #[cfg(unix)]
    {
        error.chain().any(|cause| cause.is::<InstanceInUse>())
    }
}

fn friendly_import_error(error: anyhow::Error, sel: &ImportCandidate) -> anyhow::Error {
    if !is_sharing_violation(&error) {
        return error;
    }
    let name = if sel.name.trim().is_empty() { import_id_fallback(sel).unwrap_or_else(|| "the instance".into()) } else { sel.name.clone() };
    error.context(format!("a file is in use; close {} and the instance \"{name}\" (including the game) and try again", sel.source.label()))
}

/// Parses one candidate, creates the ferro instance and copies all data into it. No network work happens here.
pub fn prepare_import(paths: &Paths, sel: &ImportCandidate, progress: &ProgressFn) -> Result<(Instance, Vec<String>)> {
    prepare_import_inner(paths, sel, progress).map_err(|e| friendly_import_error(e, sel))
}

fn prepare_import_inner(paths: &Paths, sel: &ImportCandidate, progress: &ProgressFn) -> Result<(Instance, Vec<String>)> {
    let mut parsed = parse_candidate(paths, sel, true)?;
    // Refuse copying a live game directory before anything is created. unix-only: on Windows the copy itself
    // fails with a sharing violation, which `friendly_import_error` phrases the same way.
    #[cfg(unix)]
    if let Some(game_dir) = &parsed.game_dir
        && game_instance_running(game_dir)
    {
        return Err(anyhow::Error::new(InstanceInUse).context(format!(
            "the game folder {} has a world in use",
            display_path(game_dir)
        )));
    }
    remeasure_capped_approved_links(paths, &mut parsed, sel, progress);
    // Zip parsing already accounts for temporary extraction plus the destination copy; checking the destination
    // again here would count the same copy twice. Folder imports still need their final-copy check.
    if !sel.path.is_file() {
        check_final_copy_space(paths, &parsed, sel)?;
    }
    let zip_temp = parsed.cleanup.as_ref().map(|temp| temp.path.clone());
    let _cleanup = parsed.cleanup;
    let mut config = parsed.config;
    let mut warnings = parsed.warnings;
    sanitise_imported_memory(&mut config, &mut warnings, crate::sys::total_memory_mb());
    warn_uninstallable_loader(&config, &mut warnings);
    let fallback = import_id_fallback(sel);
    let instance = instance::create_with_id_fallback(paths, config, fallback.as_deref())?;
    let mut created_store = Vec::new();
    let result = (|| -> Result<()> {
        install_icon(&instance, parsed.icon, &mut warnings);
        if let Some(game_dir) = &parsed.game_dir {
            if sel.source == ImportSource::Official {
                warnings.extend(official_game_dir_warnings(parsed.size));
            }
            let policy = LinkPolicy::new(paths, &instance.game_dir(), sel);
            if let Some(root) = resolve_game_root(game_dir, sel, &parsed.external_links, &policy, zip_temp.as_deref(), &mut warnings)? {
                warnings.extend(copy_game_tree(&root, &instance.game_dir(), progress, &policy)?);
                warnings.extend(import_content_files(paths, &root, &instance, progress, &policy, &mut created_store)?);
            }
        }
        Ok(())
    })();
    if let Err(e) = result {
        let rollback = rollback_failed_import(paths, &instance);
        // The instance's hard links are gone now, so store files this import added have a link count of 1.
        remove_orphaned_store_files(&created_store);
        return Err(match rollback {
            Ok(()) => e,
            Err(rollback) => e.context(format!("{rollback:#}")),
        });
    }
    Ok((instance, dedupe_warnings(warnings)))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Tests deliberately exercise the same raw spellings users and launcher configs can supply. These adapters
    // perform the production boundary conversion once; policy code itself remains typed over Location.
    #[test]
    fn curseforge_app_addons_link_imported_content_to_curseforge_projects() {
        let root = std::env::temp_dir().join(format!("ferro-cf-addons-{}", uuid::Uuid::new_v4().simple()));
        let paths = Paths { root: root.join("data") };
        let config = InstanceConfig {
            name: "Linked".into(),
            minecraft: "1.20.1".into(),
            loader: Loader::Forge { version: "47.4.28".into() },
            java: JavaSettings::default(),
            window: None,
            modpack: None,
            group: None,
            created: 0,
        };
        let instance = instance::create(&paths, config).unwrap();
        let entry = |name: &str| ContentEntry { file_name: name.into(), title: name.into(), sha1: "00".repeat(20), ..content::blank(ContentKind::Mod) };
        let mut already = entry("modrinth-one.jar");
        already.project_id = Some("AANobbMI".into());
        content::save(&instance, &content::ContentManifest { entries: vec![entry("Tracked-1.0.jar"), entry("local.jar"), already] }).unwrap();
        let source = root.join("cf-instance");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(
            source.join("minecraftinstance.json"),
            r#"{"name":"Linked","gameVersion":"1.20.1","installedAddons":[
                {"addonID":238222,"installedFile":{"id":4712345,"fileName":"tracked-1.0.jar","displayName":"Tracked 1.0"}},
                {"addonID":1,"installedFile":{"id":2,"fileName":"modrinth-one.jar"}},
                {"addonID":"bad","installedFile":{"id":3,"fileName":"local.jar"}}
            ]}"#,
        )
        .unwrap();
        assert_eq!(link_curseforge_addons(&instance, &source).unwrap(), 1);
        let manifest = content::list(&instance);
        let get = |n: &str| manifest.entries.iter().find(|e| e.file_name == n).unwrap().clone();
        let tracked = get("Tracked-1.0.jar");
        assert_eq!(tracked.project_id.as_deref(), Some("cf:238222"));
        assert_eq!(tracked.version_id.as_deref(), Some("cf:4712345"));
        assert_eq!(tracked.version_number.as_deref(), Some("Tracked 1.0"));
        assert!(get("local.jar").project_id.is_none(), "malformed addon entries are ignored");
        assert_eq!(get("modrinth-one.jar").project_id.as_deref(), Some("AANobbMI"), "existing links are kept");
        assert_eq!(link_curseforge_addons(&instance, &root.join("missing")).unwrap(), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    fn test_same_path(a: impl AsRef<Path>, b: impl AsRef<Path>) -> bool {
        same_path(&locate(a.as_ref()), &locate(b.as_ref()))
    }
    fn test_launcher_state<P: AsRef<Path>>(path: impl AsRef<Path>, roots: &[P]) -> bool {
        let roots: Vec<Location> = roots.iter().map(|root| locate(root.as_ref())).collect();
        path_is_in_launcher_or_browser_state(&locate(path.as_ref()), &roots)
    }
    fn test_launcher_root_allowed(path: impl AsRef<Path>) -> bool {
        launcher_application_root_allowed(&locate(path.as_ref()))
    }
    fn test_forbidden_boundary(
        boundary: impl AsRef<Path>,
        ferro_root: Option<&PathBuf>,
        destination: Option<&PathBuf>,
    ) -> bool {
        let ferro = ferro_root.map(|p| locate(p));
        let destination = destination.map(|p| locate(p));
        forbidden_boundary_ancestor(&locate(boundary.as_ref()), ferro.as_ref(), destination.as_ref())
    }
    fn test_candidate_boundary_valid(
        sel: &ImportCandidate,
        boundary: impl AsRef<Path>,
        ferro_root: Option<&PathBuf>,
        destination: Option<&PathBuf>,
    ) -> bool {
        let ferro = ferro_root.map(|p| locate(p));
        let destination = destination.map(|p| locate(p));
        candidate_boundary_valid(sel, boundary.as_ref(), ferro.as_ref(), destination.as_ref())
    }
    fn test_scan_official(root: &Path, ferro_root: Option<&PathBuf>, demo_root: Option<&PathBuf>) -> Vec<ImportCandidate> {
        let ferro = ferro_root.map(|p| locate(p));
        let demo = demo_root.map(|p| locate(p));
        scan_official(root, ferro.as_ref(), demo.as_ref())
    }

    struct TestDir(PathBuf);

    impl std::ops::Deref for TestDir {
        type Target = Path;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl AsRef<Path> for TestDir {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp(name: &str) -> TestDir {
        let dir = std::env::temp_dir().join(format!("ferro-import-test-{name}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        // Note these roots intentionally keep the plain `$TMPDIR` spelling (`/var/folders/…` on macOS, where
        // `/var` is an OS-owned alias): the production reparse detection now treats such aliases as spelling,
        // so the tests exercise exactly what a user-scanned path looks like.
        TestDir(dir)
    }

    fn quiet_progress() -> ProgressFn {
        std::sync::Arc::new(|_, _, _| {})
    }

    fn write_prism_instance(source: &Path, name: &str) {
        std::fs::create_dir_all(source.join(".minecraft")).unwrap();
        std::fs::write(source.join("instance.cfg"), format!("name={name}
")).unwrap();
        std::fs::write(source.join("mmc-pack.json"), r#"{"components":[{"uid":"net.minecraft","version":"1.20.1"}]}"#).unwrap();
    }

    fn import_prism(paths: &Paths, source: &Path) -> (Instance, Vec<String>) {
        let mut found = detect(&[source.to_path_buf()], None, &paths.root).unwrap();
        assert_eq!(found.len(), 1);
        prepare_import(paths, &found.remove(0), &quiet_progress()).unwrap()
    }

    fn write_copyable_prism_instance(source: &Path, name: &str) {
        write_prism_instance(source, name);
        std::fs::write(source.join(".minecraft/options.txt"), "fov:80\n").unwrap();
    }

    fn assert_plain_prism_import(paths: &Paths, scan_path: &Path) {
        let mut found = detect(&[scan_path.to_path_buf()], None, &paths.root).unwrap();
        assert_eq!(found.len(), 1);
        assert!(found[0].external_links.is_empty(), "{:?}", found[0].external_links);
        let (instance, warnings) = prepare_import(paths, &found.remove(0), &quiet_progress()).unwrap();
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(std::fs::read_to_string(instance.game_dir().join("options.txt")).unwrap(), "fov:80\n");
    }

    /// The platform's reparse object: a junction on Windows, a symlink on POSIX. The import scanner treats both
    /// as the same class of indirection, so either exercises the link policy.
    #[cfg(windows)]
    fn junction(link: &Path, target: &Path) {
        let status = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).status().unwrap();
        assert!(status.success());
    }

    #[cfg(unix)]
    fn junction(link: &Path, target: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    /// Removes the link object itself (not its target): `remove_dir` for a Windows junction, `remove_file` for a
    /// POSIX symlink, which is not a directory for unlink purposes.
    fn remove_link(link: &Path) {
        #[cfg(windows)]
        std::fs::remove_dir(link).unwrap();
        #[cfg(unix)]
        std::fs::remove_file(link).unwrap();
    }

    #[cfg(windows)]
    fn file_link(link: &Path, target: &Path) {
        std::os::windows::fs::symlink_file(target, link).unwrap();
    }

    #[cfg(unix)]
    fn file_link(link: &Path, target: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, bytes) in entries {
            zip.start_file(*name, options).unwrap();
            use std::io::Write;
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn parses_prism_settings_and_loader() {
        let dir = temp("prism");
        std::fs::write(dir.join("instance.cfg"), include_str!("../fixtures/launcher_import/prism/instance.cfg")).unwrap();
        std::fs::write(dir.join("mmc-pack.json"), include_str!("../fixtures/launcher_import/prism/mmc-pack.json")).unwrap();
        let parsed = parse_mmc_folder(&dir).unwrap();
        assert_eq!(parsed.config.minecraft, "1.20.1");
        assert_eq!(parsed.config.loader, Loader::Fabric { version: "0.16.9".into() });
        assert_eq!(parsed.config.java.memory_min_mb, 1024);
        assert_eq!(parsed.config.java.memory_max_mb, 6144);
        assert_eq!(parsed.config.java.extra_args, ["-XX:+UseZGC", "-Dfoo=a b"]);
        assert_eq!(parsed.config.window, Some(Resolution { width: 1280, height: 720 }));
    }

    #[test]
    fn malformed_prism_metadata_is_an_error() {
        let dir = temp("bad-prism");
        std::fs::write(dir.join("instance.cfg"), "name=x").unwrap();
        std::fs::write(dir.join("mmc-pack.json"), include_str!("../fixtures/launcher_import/prism/mmc-pack-malformed.json")).unwrap();
        assert!(parse_mmc_folder(&dir).is_err());
    }

    #[test]
    fn parses_curseforge_loader_spellings() {
        assert_eq!(parse_cf_loader("forge-47.2.0", "1.20.1").unwrap(), (LoaderKind::Forge, "47.2.0".into()));
        assert_eq!(parse_cf_loader("fabric-0.16.9-1.21.1", "1.21.1").unwrap(), (LoaderKind::Fabric, "0.16.9".into()));
        assert_eq!(parse_cf_loader("neoforge-1.20.1-47.1.106", "1.20.1").unwrap(), (LoaderKind::NeoForge, "47.1.106".into()));
        assert!(parse_cf_loader("liteloader-1.12.2", "1.12.2").is_err());
    }

    #[test]
    fn parses_prism_export_zip_and_rejects_bad_paths() {
        let dir = temp("zip");
        let zip_path = dir.join("export.zip");
        write_zip(&zip_path, &[
            ("Instance/instance.cfg", b"name=Zipped"),
            ("Instance/mmc-pack.json", br#"{"components":[{"uid":"net.minecraft","version":"1.20.1"}]}"#),
            ("Instance/.minecraft/options.txt", b"fov:80"),
            ("Instance/.minecraft/../evil.txt", b"evil"),
        ]);
        let parsed = parse_mmc_zip(&zip_path, true, Some(&dir)).unwrap();
        assert_eq!(parsed.config.name, "Zipped");
        assert!(parsed.game_dir.as_ref().unwrap().join("options.txt").exists());
        assert!(!parsed.warnings.iter().any(|w| w.contains("game folder is missing")));
        assert!(!parsed.game_dir.as_ref().unwrap().join("evil.txt").exists());
    }

    #[test]
    fn full_prism_import_copies_game_data_and_preserves_disabled_content() {
        let dir = temp("full");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        let game = source.join(".minecraft");
        std::fs::create_dir_all(game.join("mods")).unwrap();
        std::fs::create_dir_all(game.join("resourcepacks")).unwrap();
        std::fs::create_dir_all(game.join("saves/World")).unwrap();
        std::fs::write(source.join("instance.cfg"), "name=Full Import\nOverrideMemory=true\nMinMemAlloc=1024\nMaxMemAlloc=4096\n").unwrap();
        std::fs::write(source.join("mmc-pack.json"), r#"{"components":[{"uid":"net.minecraft","version":"1.20.1"},{"uid":"net.minecraftforge","version":"47.2.0"}]}"#).unwrap();
        std::fs::write(game.join("options.txt"), "fov:80\n").unwrap();
        std::fs::write(game.join("servers.dat"), "servers").unwrap();
        std::fs::write(game.join("saves/World/level.dat"), "world").unwrap();
        std::fs::create_dir_all(game.join("config")).unwrap();
        std::fs::write(game.join("config/test.toml"), "x=1\n").unwrap();
        write_zip(&game.join("mods/test-mod.jar"), &[("fabric.mod.json", br#"{"id":"test"}"#)]);
        write_zip(&game.join("mods/disabled-mod.jar.disabled"), &[("fabric.mod.json", br#"{"id":"disabled"}"#)]);
        write_zip(&game.join("resourcepacks/pack.zip"), &[("pack.mcmeta", br#"{"pack":{"pack_format":15}}"#)]);
        let mut found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1);
        let progress: ProgressFn = std::sync::Arc::new(|_, _, _| {});
        let (instance, warnings) = prepare_import(&paths, &found.remove(0), &progress).unwrap();
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(instance.config.loader, Loader::Forge { version: "47.2.0".into() });
        assert_eq!(instance.config.java.memory_max_mb, 4096);
        let imported_game = instance.game_dir();
        assert_eq!(std::fs::read_to_string(imported_game.join("options.txt")).unwrap(), "fov:80\n");
        assert!(imported_game.join("servers.dat").exists());
        assert!(imported_game.join("saves/World/level.dat").exists());
        assert!(imported_game.join("config/test.toml").exists());
        assert!(imported_game.join("mods/test-mod.jar").exists());
        assert!(imported_game.join("mods/disabled-mod.jar.disabled").exists());
        assert!(imported_game.join("resourcepacks/pack.zip").exists());
        assert!(game.join("mods/test-mod.jar").exists(), "source must never be moved");
        let manifest: crate::content::ContentManifest = crate::meta::read_json(&instance.dir.join("content.json")).unwrap();
        assert_eq!(manifest.entries.len(), 3);
        assert!(manifest.entries.iter().any(|e| e.file_name == "disabled-mod.jar" && !e.enabled));
        assert!(manifest.entries.iter().all(|e| !e.sha1.is_empty() && store_path(&paths, &e.sha1).exists()));
    }

    // Windows-domain policy: import accepts a source root in short path form has no meaning on a platform without these path shapes.
    #[cfg(windows)]
    #[test]
    fn import_accepts_a_source_root_in_short_path_form() {
        let dir = temp("short-root");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_copyable_prism_instance(&source, "Short Root");
        let short = match crate::fs::short_path_name(&source) {
            Ok(short) => short,
            Err(e) => {
                eprintln!("skipping short-path import regression: short names are unavailable on this volume: {e}");
                return;
            }
        };
        if short.as_os_str() == source.as_os_str() {
            eprintln!("skipping short-path import regression: the volume did not return an 8.3 name for {}", display_path(&source));
            return;
        }
        assert_plain_prism_import(&paths, &short);
    }

    #[test]
    fn canonical_or_absolute_resolves_missing_paths_through_their_deepest_existing_ancestor() {
        let dir = temp("canonical-missing");
        let real = dir.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let canonical_real = std::fs::canonicalize(&real).unwrap();

        let link = dir.join("link");
        junction(&link, &real);
        let through_link = link.join("missing/child");
        let final_link = canonical_real.join("missing").join("child");
        assert_eq!(canonical_or_absolute(&through_link), final_link);
        assert_eq!(locate(&through_link), locate(&final_link));

        #[cfg(windows)]
        if let Ok(short) = crate::fs::short_path_name(&real) {
            let through_short = short.join("missing");
            let final_short = canonical_real.join("missing");
            assert_eq!(canonical_or_absolute(&through_short), final_short);
            assert_eq!(locate(&through_short), locate(&final_short));
        }

        let file = real.join("file.txt");
        std::fs::write(&file, "x").unwrap();
        let through_file = file.join("missing");
        let final_file = canonical_real.join("file.txt").join("missing");
        assert_eq!(canonical_or_absolute(&through_file), final_file);
        assert_eq!(locate(&through_file), locate(&final_file));
    }

    #[test]
    fn import_accepts_a_source_root_in_a_different_case() {
        let dir = temp("case-root");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_copyable_prism_instance(&source, "Case Root");
        let upper = PathBuf::from(source.to_string_lossy().to_uppercase());
        assert_ne!(upper.as_os_str(), source.as_os_str());
        assert!(upper.is_dir(), "the test volume did not resolve the differently-cased path");
        assert_plain_prism_import(&paths, &upper);
    }

    #[test]
    fn parses_official_profiles_with_custom_game_dirs() {
        let root = temp("official");
        let game = root.join("profiles/Fabric Game");
        std::fs::create_dir_all(&game).unwrap();
        let version = "fabric-loader-0.16.9-1.20.1";
        std::fs::create_dir_all(root.join("versions").join(version)).unwrap();
        std::fs::write(root.join("versions").join(version).join(format!("{version}.json")), include_str!("../fixtures/launcher_import/official/fabric-loader-0.16.9-1.20.1.json")).unwrap();
        let game_json = game.to_string_lossy().replace("\\", "\\\\");
        let profiles = include_str!("../fixtures/launcher_import/official/launcher_profiles.json").replace("{{GAME_DIR}}", &game_json);
        std::fs::write(root.join("launcher_profiles.json"), profiles).unwrap();
        let found = test_scan_official(&root, None, None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "Fabric Game");
        assert_eq!(found[0].minecraft, "1.20.1");
        assert_eq!(found[0].loader, "fabric");
        assert_eq!(found[0].loader_version.as_deref(), Some("0.16.9"));
        assert_eq!(found[0].profile.as_deref(), Some("fabric"));
    }

    #[test]
    fn parses_modrinth_profile_and_rejects_malformed_metadata() {
        let dir = temp("modrinth");
        std::fs::write(dir.join("profile.json"), include_str!("../fixtures/launcher_import/modrinth/profile.json")).unwrap();
        let parsed = parse_modrinth_profile(&dir).unwrap();
        assert_eq!(parsed.config.loader, Loader::Quilt { version: "0.30.2".into() });
        assert_eq!(parsed.config.java.memory_max_mb, 5120);
        assert_eq!(parsed.config.java.extra_args, ["-XX:+UseZGC"]);
        assert_eq!(parsed.config.window, Some(Resolution { width: 1366, height: 768 }));
        std::fs::write(dir.join("profile.json"), include_str!("../fixtures/launcher_import/modrinth/profile-malformed.json")).unwrap();
        assert!(parse_modrinth_profile(&dir).is_err());
    }

    #[test]
    fn custom_launcher_root_scans_instances_container_as_multimc() {
        let root = temp("multimc-root");
        let instance = root.join("instances/Portable Instance");
        std::fs::create_dir_all(&instance).unwrap();
        std::fs::write(root.join("multimc.cfg"), "").unwrap();
        std::fs::write(instance.join("instance.cfg"), "name=Portable Instance").unwrap();
        std::fs::write(instance.join("mmc-pack.json"), r#"{"components":[{"uid":"net.minecraft","version":"1.20.1"}]}"#).unwrap();
        let found = scan_custom(&root, None, None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].source, ImportSource::Multimc);
        assert_eq!(found[0].name, "Portable Instance");
    }

    #[test]
    fn parses_current_modrinth_profile_layout() {
        let dir = temp("modrinth-current");
        std::fs::write(dir.join("profile.json"), include_str!("../fixtures/launcher_import/modrinth/profile-current.json")).unwrap();
        std::fs::write(dir.join("icon.png"), b"png").unwrap();
        let parsed = parse_modrinth_profile(&dir).unwrap();
        assert_eq!(parsed.config.name, "Current Modrinth");
        assert_eq!(parsed.config.loader, Loader::Fabric { version: "0.16.9".into() });
        assert_eq!(parsed.config.java.memory_max_mb, 4096);
        assert_eq!(parsed.config.java.extra_args, ["-XX:+UseG1GC", "-Dcurrent=true"]);
        assert_eq!(parsed.config.java.path, Some(PathBuf::from("C:\\Java\\bin\\javaw.exe")));
        assert_eq!(parsed.config.window, Some(Resolution { width: 1280, height: 720 }));
        assert!(parsed.icon.is_some());
    }

    #[test]
    fn parses_curseforge_instance_metadata_fixture() {
        let dir = temp("curseforge-fixture");
        std::fs::write(dir.join("minecraftinstance.json"), include_str!("../fixtures/launcher_import/curseforge/minecraftinstance.json")).unwrap();
        let parsed = parse_curseforge_folder(&dir).unwrap();
        assert_eq!(parsed.config.name, "CurseForge Fixture");
        assert_eq!(parsed.config.loader, Loader::Forge { version: "47.2.0".into() });
        assert_eq!(parsed.config.java.memory_max_mb, 6144);
        assert_eq!(parsed.config.java.extra_args, ["-XX:+UseG1GC", "-Dcf=fixture"]);
    }

    #[test]
    fn malformed_curseforge_metadata_is_an_error() {
        let dir = temp("bad-cf");
        std::fs::write(dir.join("minecraftinstance.json"), include_str!("../fixtures/launcher_import/curseforge/minecraftinstance-malformed.json")).unwrap();
        assert!(parse_curseforge_folder(&dir).is_err());
        std::fs::write(dir.join("minecraftinstance.json"), r#"{"name":"No version"}"#).unwrap();
        assert!(parse_curseforge_folder(&dir).is_err());
    }

    #[test]
    fn junctioned_saves_import_their_worlds_and_warn() {
        let dir = temp("junction-saves");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_prism_instance(&source, "Junction Saves");
        let shared = dir.join("shared-saves");
        std::fs::create_dir_all(shared.join("World")).unwrap();
        std::fs::write(shared.join("World/level.dat"), "world").unwrap();
        junction(&source.join(".minecraft").join("saves"), &shared);

        let mut found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        found[0].approve_detected_external_links();
        let (instance, warnings) = prepare_import(&paths, &found[0], &quiet_progress()).unwrap();
        assert_eq!(std::fs::read_to_string(instance.game_dir().join("saves/World/level.dat")).unwrap(), "world");
        assert!(warnings.iter().any(|w| w.contains("saves is a link to") && w.contains("copied its contents")), "{warnings:?}");
    }

    #[test]
    fn link_cycles_terminate_with_a_warning() {
        let dir = temp("link-cycle");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_prism_instance(&source, "Cycle");
        std::fs::create_dir_all(source.join(".minecraft/real")).unwrap();
        std::fs::write(source.join(".minecraft/real/file.txt"), "ok").unwrap();
        junction(&source.join(".minecraft").join("loop"), &source.join(".minecraft"));

        let (instance, warnings) = import_prism(&paths, &source);
        assert!(instance.game_dir().join("real/file.txt").exists());
        assert!(warnings.iter().any(|w| w.contains("already copied") || w.contains("link cycle")), "{warnings:?}");
    }

    #[test]
    fn links_into_the_ferro_root_are_refused_with_a_warning() {
        let dir = temp("link-ferro-root");
        let paths = Paths { root: dir.join("ferro") };
        let inside_root = paths.root.join("shared-worlds");
        std::fs::create_dir_all(inside_root.join("World")).unwrap();
        std::fs::write(inside_root.join("World/level.dat"), "secret").unwrap();
        let source = dir.join("source");
        write_prism_instance(&source, "Forbidden Link");
        junction(&source.join(".minecraft").join("saves"), &inside_root);

        let (instance, warnings) = import_prism(&paths, &source);
        assert!(!instance.game_dir().join("saves/World/level.dat").exists());
        assert!(warnings.iter().any(|w| w.contains("refusing to follow") && w.contains("ferro data root")), "{warnings:?}");
    }

    #[test]
    fn duplicate_content_is_skipped_before_any_file_is_written() {
        let dir = temp("duplicate-content");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_prism_instance(&source, "Duplicates");
        std::fs::create_dir_all(source.join(".minecraft/mods")).unwrap();
        write_zip(&source.join(".minecraft/mods/foo.jar"), &[("fabric.mod.json", br#"{"id":"foo"}"#)]);
        write_zip(&source.join(".minecraft/mods/foo.jar.disabled"), &[("fabric.mod.json", br#"{"id":"foo"}"#)]);

        let (instance, warnings) = import_prism(&paths, &source);
        let manifest: crate::content::ContentManifest = crate::meta::read_json(&instance.dir.join("content.json")).unwrap();
        assert_eq!(manifest.entries.iter().filter(|e| e.file_name == "foo.jar").count(), 1);
        assert!(instance.game_dir().join("mods/foo.jar").exists());
        assert!(!instance.game_dir().join("mods/foo.jar.disabled").exists());
        assert!(warnings.iter().any(|w| w.contains("duplicate content file")), "{warnings:?}");
    }

    #[test]
    fn legacy_forge_mods_stay_in_mods_even_with_pack_metadata() {
        let dir = temp("legacy-forge-content");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_prism_instance(&source, "Legacy Forge");
        std::fs::create_dir_all(source.join(".minecraft/mods")).unwrap();
        write_zip(&source.join(".minecraft/mods/legacy.jar"), &[("mcmod.info", b"[]"), ("pack.mcmeta", br#"{"pack":{"pack_format":4}}"#)]);

        let (instance, _) = import_prism(&paths, &source);
        assert!(instance.game_dir().join("mods/legacy.jar").exists());
        assert!(!instance.game_dir().join("resourcepacks/legacy.jar").exists());
        let manifest: crate::content::ContentManifest = crate::meta::read_json(&instance.dir.join("content.json")).unwrap();
        assert!(manifest.entries.iter().any(|e| e.file_name == "legacy.jar" && e.kind == ContentKind::Mod));
    }

    fn write_inherited_version(root: &Path, id: &str, inherits: &str) {
        let dir = root.join("versions").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{id}.json")), format!(r#"{{"inheritsFrom":"{inherits}"}}"#)).unwrap();
    }

    #[test]
    fn official_version_ids_use_inherits_and_known_loader_patterns() {
        let root = temp("official-version-ids");
        for (id, inherits) in [
            ("fabric-loader-0.16.9-1.21-pre1", "1.21-pre1"),
            ("quilt-loader-0.26.0-1.20.5-rc1", "1.20.5-rc1"),
            ("1.8.9-forge1.8.9-11.15.1.2318-1.8.9", "1.8.9"),
            ("1.20.1-OptiFine_HD_U_I6", "1.20.1"),
        ] {
            write_inherited_version(&root, id, inherits);
        }
        let mut warnings = Vec::new();
        assert_eq!(parse_version_id(&root, "fabric-loader-0.16.9-1.21-pre1", &mut warnings).unwrap(), ("1.21-pre1".into(), Loader::Fabric { version: "0.16.9".into() }));
        assert_eq!(parse_version_id(&root, "quilt-loader-0.26.0-1.20.5-rc1", &mut warnings).unwrap(), ("1.20.5-rc1".into(), Loader::Quilt { version: "0.26.0".into() }));
        assert_eq!(parse_version_id(&root, "1.8.9-forge1.8.9-11.15.1.2318-1.8.9", &mut warnings).unwrap(), ("1.8.9".into(), Loader::Forge { version: "11.15.1.2318-1.8.9".into() }));
        assert_eq!(parse_version_id(&root, "1.20.1-OptiFine_HD_U_I6", &mut warnings).unwrap(), ("1.20.1".into(), Loader::Vanilla));
        assert!(warnings.iter().any(|w| w.contains("OptiFine") && w.contains("imported as vanilla")), "{warnings:?}");
    }

    #[test]
    fn curseforge_memory_is_clamped_at_import_with_a_warning() {
        let dir = temp("memory-validation");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("cf");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("minecraftinstance.json"), r#"{"name":"Memory","gameVersion":"1.20.1","isMemoryOverride":true,"allocatedMemory":4294967295}"#).unwrap();
        let mut found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        let (instance, warnings) = prepare_import(&paths, &found.remove(0), &quiet_progress()).unwrap();
        assert!(instance.config.java.memory_max_mb < u32::MAX);
        assert!(instance.config.java.memory_min_mb <= instance.config.java.memory_max_mb);
        assert!(warnings.iter().any(|w| w.contains("memory settings were adjusted")), "{warnings:?}");
    }

    #[test]
    fn non_latin_names_are_preserved_and_empty_slugs_use_a_fallback() {
        let dir = temp("nonlatin-names");
        let paths = Paths { root: dir.join("ferro") };
        let cyrillic = dir.join("CyrillicFolder");
        write_prism_instance(&cyrillic, "Мой сервер");
        let (first, _) = import_prism(&paths, &cyrillic);
        assert_eq!(first.config.name, "Мой сервер");

        let emoji = dir.join("PlainFolder");
        write_prism_instance(&emoji, "✨✨");
        let (second, _) = import_prism(&paths, &emoji);
        assert_eq!(second.config.name, "✨✨");
        assert_eq!(second.id, "plainfolder");
    }

    #[test]
    fn modrinth_forge_versions_are_normalised_and_bad_neoforge_pairs_warn() {
        let dir = temp("modrinth-forge");
        std::fs::write(dir.join("profile.json"), r#"{"metadata":{"name":"Forge App","game_version":"1.20.1","loader":"forge","loader_version":"1.20.1-47.2.0"}}"#).unwrap();
        let parsed = parse_modrinth_profile(&dir).unwrap();
        assert_eq!(parsed.config.loader, Loader::Forge { version: "47.2.0".into() });

        std::fs::write(dir.join("profile.json"), r#"{"metadata":{"name":"NeoForge Old","game_version":"1.20.1","loader":"neoforge","loader_version":"47.1.106"}}"#).unwrap();
        let paths = Paths { root: dir.join("ferro") };
        let mut found = detect(&[dir.to_path_buf()], None, &paths.root).unwrap();
        let (_, warnings) = prepare_import(&paths, &found.remove(0), &quiet_progress()).unwrap();
        assert!(warnings.iter().any(|w| w.contains("NeoForge") && w.contains("can't install")), "{warnings:?}");
    }

    #[test]
    fn zip_import_skips_windows_invalid_names_and_cleans_its_temp_dir() {
        let dir = temp("zip-invalid-clean");
        let zip_path = dir.join("export.zip");
        write_zip(&zip_path, &[
            ("Instance/instance.cfg", b"name=Zipped"),
            ("Instance/mmc-pack.json", br#"{"components":[{"uid":"net.minecraft","version":"1.20.1"}]}"#),
            ("Instance/.minecraft/options.txt", b"fov:80"),
            ("Instance/.minecraft/CON.txt", b"bad"),
            ("Instance/.minecraft/bad?.txt", b"bad"),
            ("Instance/.minecraft/../evil.txt", b"bad"),
        ]);
        let parsed = parse_mmc_zip(&zip_path, true, Some(&dir)).unwrap();
        assert!(parsed.game_dir.as_ref().unwrap().join("options.txt").exists());
        assert!(parsed.warnings.iter().any(|w| w.contains("Windows can't create") && w.contains("CON.txt")), "{:?}", parsed.warnings);
        let extracted = parsed.cleanup.as_ref().unwrap().path.clone();
        drop(parsed);
        assert!(!extracted.exists(), "the extraction temp dir must be removed on drop");
    }

    #[test]
    fn zip_import_rejects_compression_bombs() {
        let dir = temp("zip-bomb");
        let zip_path = dir.join("bomb.zip");
        let payload = vec![0u8; 17 * 1024 * 1024];
        let entries: [(&str, &[u8]); 3] = [
            ("Instance/instance.cfg", b"name=Bomb"),
            ("Instance/mmc-pack.json", br#"{"components":[{"uid":"net.minecraft","version":"1.20.1"}]}"#),
            ("Instance/.minecraft/huge.bin", &payload),
        ];
        write_zip(&zip_path, &entries);
        let err = parse_mmc_zip(&zip_path, true, Some(&dir)).unwrap_err();
        assert!(format!("{err:#}").contains("compression bomb"), "{err:#}");
    }

    #[test]
    fn config_reads_are_bounded() {
        let dir = temp("bounded-config");
        let big = dir.join("big.json");
        std::fs::write(&big, vec![b'x'; (MAX_CONFIG_BYTES + 1) as usize]).unwrap();
        let err = config_text(&big).unwrap_err();
        assert!(format!("{err:#}").contains("larger than 64 MiB"), "{err:#}");
    }

    #[test]
    fn large_official_game_dirs_warn_before_copying() {
        assert!(official_game_dir_warnings(LARGE_OFFICIAL_IMPORT_BYTES - 1).is_empty());
        let warnings = official_game_dir_warnings(LARGE_OFFICIAL_IMPORT_BYTES);
        assert!(warnings.iter().any(|w| w.contains("very large")), "{warnings:?}");
    }

    #[test]
    fn official_import_with_a_refused_game_dir_imports_settings_only() {
        let dir = temp("official-refused-game-dir");
        let paths = Paths { root: dir.join("ferro") };
        let launcher = dir.join("launcher");
        let game = paths.root.join("refused-game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("secret.txt"), "do not copy").unwrap();
        let version = "fabric-loader-0.16.9-1.20.1";
        write_inherited_version(&launcher, version, "1.20.1");
        let game_json = game.to_string_lossy().replace('\\', "\\\\");
        let profiles = include_str!("../fixtures/launcher_import/official/launcher_profiles.json").replace("{{GAME_DIR}}", &game_json);
        std::fs::write(launcher.join("launcher_profiles.json"), profiles).unwrap();

        let found = test_scan_official(&launcher, Some(&paths.root), None);
        assert_eq!(found.len(), 1);
        assert!(found[0].external_links.iter().any(|link| link.refused), "{:?}", found[0].external_links);
        let (instance, warnings) = prepare_import(&paths, &found[0], &quiet_progress()).unwrap();

        assert_eq!(instance.config.minecraft, "1.20.1");
        assert_eq!(instance.config.loader, Loader::Fabric { version: "0.16.9".into() });
        assert_eq!(instance.config.java.extra_args, ["-XX:+UseZGC"]);
        assert_eq!(instance.config.window, Some(Resolution { width: 1280, height: 720 }));
        assert!(!instance.game_dir().join("secret.txt").exists());
        assert!(game.join("secret.txt").exists(), "the source folder must not be changed");
        let warning = warnings.iter().find(|w| w.contains("settings only")).unwrap_or_else(|| panic!("missing settings-only warning: {warnings:?}"));
        assert!(warning.contains("ferro data root"), "{warning}");
        assert!(warning.contains(&display_path(&game)), "{warning}");
        assert!(warning.contains("skipped"), "{warning}");
    }

    #[test]
    fn ui_shaped_refused_official_selection_imports_settings_only() {
        let dir = temp("official-refused-ui-shape");
        let paths = Paths {
            root: dir.join("ferro"),
        };
        let launcher = dir.join("launcher");
        let game = paths.root.join("refused-game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("secret.txt"), "do not copy").unwrap();
        let version = "fabric-loader-0.16.9-1.20.1";
        write_inherited_version(&launcher, version, "1.20.1");
        let game_json = game.to_string_lossy().replace('\\', "\\\\");
        let profiles = include_str!("../fixtures/launcher_import/official/launcher_profiles.json")
            .replace("{{GAME_DIR}}", &game_json);
        std::fs::write(launcher.join("launcher_profiles.json"), profiles).unwrap();

        let found = test_scan_official(&launcher, Some(&paths.root), None);
        assert_eq!(found.len(), 1);
        let detected = &found[0];
        let link = detected
            .external_links
            .iter()
            .find(|link| link.refused)
            .unwrap();
        let wire = serde_json::json!({
            "source": "official",
            "path": detected.path,
            "source_root": detected.source_root,
            "profile": detected.profile,
            "name": detected.name,
            "external_links": [{
                "path": link.path,
                "target": link.target,
                "size": link.size,
                "size_capped": link.size_capped,
                "refused": link.refused,
            }],
            "approved_external_links": [],
            "include_external_links": false,
        });
        let command_wire = serde_json::json!({
            "op": "import_instances",
            "instances": [wire],
        });
        let crate::api::Command::ImportInstances { mut instances } = serde_json::from_value(command_wire).unwrap() else {
            panic!("the UI import command must deserialize");
        };
        let selection = instances.remove(0);
        assert!(selection.external_links_detected);
        assert!(selection.minecraft.is_empty() && selection.loader.is_empty());

        let (instance, warnings) = prepare_import(&paths, &selection, &quiet_progress()).unwrap();
        assert!(!instance.game_dir().join("secret.txt").exists());
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("ferro data root") && w.contains("settings only")),
            "{warnings:?}"
        );
        std::fs::remove_dir_all(&instance.dir).unwrap();

        let legacy_wire = serde_json::json!({
            "source": "official",
            "path": detected.path,
            "source_root": detected.source_root,
            "profile": detected.profile,
            "approved_external_links": [],
            "include_external_links": false,
        });
        let legacy: ImportCandidate = serde_json::from_value(legacy_wire).unwrap();
        assert!(!legacy.external_links_detected);
        let (instance, warnings) = prepare_import(&paths, &legacy, &quiet_progress()).unwrap();
        assert!(!instance.game_dir().join("secret.txt").exists());
        assert!(
            warnings.iter().any(|w| w.contains("settings only")),
            "{warnings:?}"
        );
    }


    #[test]
    fn real_game_roots_are_not_external_links_to_themselves() {
        let dir = temp("real-game-roots");
        let paths = Paths {
            root: dir.join("ferro"),
        };

        let curseforge = dir.join("cf-real");
        std::fs::create_dir_all(curseforge.join("saves/World")).unwrap();
        std::fs::write(
            curseforge.join("minecraftinstance.json"),
            r#"{"name":"CF Real","gameVersion":"1.20.1"}"#,
        )
        .unwrap();
        std::fs::write(curseforge.join("options.txt"), "cf").unwrap();
        std::fs::write(curseforge.join("saves/World/level.dat"), "cf world").unwrap();
        let mut found = detect(std::slice::from_ref(&curseforge), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1);
        assert!(
            found[0].external_links.is_empty(),
            "{:?}",
            found[0].external_links
        );
        let (instance, warnings) =
            prepare_import(&paths, &found.remove(0), &quiet_progress()).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            std::fs::read_to_string(instance.game_dir().join("options.txt")).unwrap(),
            "cf"
        );
        assert_eq!(
            std::fs::read_to_string(instance.game_dir().join("saves/World/level.dat")).unwrap(),
            "cf world"
        );

        let modrinth = dir.join("mod-real");
        std::fs::create_dir_all(&modrinth).unwrap();
        std::fs::write(
            modrinth.join("profile.json"),
            r#"{"metadata":{"name":"Mod Real","game_version":"1.20.1","loader":"vanilla"}}"#,
        )
        .unwrap();
        std::fs::write(modrinth.join("options.txt"), "modrinth").unwrap();
        let mut found = detect(std::slice::from_ref(&modrinth), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1);
        assert!(
            found[0].external_links.is_empty(),
            "{:?}",
            found[0].external_links
        );
        let (instance, _) = prepare_import(&paths, &found.remove(0), &quiet_progress()).unwrap();
        assert_eq!(
            std::fs::read_to_string(instance.game_dir().join("options.txt")).unwrap(),
            "modrinth"
        );

        let launcher = dir.join("official");
        let game = launcher.join("profiles/Official Real");
        std::fs::create_dir_all(game.join("saves/World")).unwrap();
        std::fs::write(game.join("options.txt"), "official").unwrap();
        std::fs::write(game.join("saves/World/level.dat"), "official world").unwrap();
        let version = "fabric-loader-0.16.9-1.20.1";
        write_inherited_version(&launcher, version, "1.20.1");
        let game_json = game.to_string_lossy().replace('\\', "\\\\");
        let profiles = include_str!("../fixtures/launcher_import/official/launcher_profiles.json")
            .replace("{{GAME_DIR}}", &game_json);
        std::fs::write(launcher.join("launcher_profiles.json"), profiles).unwrap();
        let found = test_scan_official(&launcher, Some(&paths.root), None);
        assert_eq!(found.len(), 1);
        assert!(
            found[0].external_links.is_empty(),
            "{:?}",
            found[0].external_links
        );
        let (instance, _) = prepare_import(&paths, &found[0], &quiet_progress()).unwrap();
        assert_eq!(
            std::fs::read_to_string(instance.game_dir().join("options.txt")).unwrap(),
            "official"
        );
        assert_eq!(
            std::fs::read_to_string(instance.game_dir().join("saves/World/level.dat")).unwrap(),
            "official world"
        );
    }


    #[test]
    fn official_import_rejects_a_candidate_path_that_does_not_match_the_profile() {
        let root = temp("official-own-gamedir");
        let game = root.join("profiles/Fabric Game");
        std::fs::create_dir_all(&game).unwrap();
        let version = "fabric-loader-0.16.9-1.20.1";
        write_inherited_version(&root, version, "1.20.1");
        let game_json = game.to_string_lossy().replace('\\', "\\\\");
        let profiles = include_str!("../fixtures/launcher_import/official/launcher_profiles.json").replace("{{GAME_DIR}}", &game_json);
        std::fs::write(root.join("launcher_profiles.json"), profiles).unwrap();
        let mut found = test_scan_official(&root, None, None);
        assert_eq!(found.len(), 1);
        let mut selected = found.remove(0);
        selected.path = root.join("wrong-path");
        let paths = Paths { root: root.join("ferro-root") };
        let err = parse_candidate(&paths, &selected, false).unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("changed since it was detected"), "{message}");
        assert!(message.contains("refresh the import list"), "{message}");
    }

    #[test]
    fn official_profile_game_dir_retargeting_after_detection_fails() {
        let dir = temp("official-profile-retarget");
        let paths = Paths { root: dir.join("ferro") };
        let launcher = dir.join("launcher");
        let first = dir.join("game-a");
        let second = dir.join("game-b");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(first.join("options.txt"), "first").unwrap();
        std::fs::write(second.join("secret.txt"), "second").unwrap();
        let version = "fabric-loader-0.16.9-1.20.1";
        write_inherited_version(&launcher, version, "1.20.1");
        let first_json = first.to_string_lossy().replace('\\', "\\\\");
        let profiles = include_str!("../fixtures/launcher_import/official/launcher_profiles.json").replace("{{GAME_DIR}}", &first_json);
        let profiles_path = launcher.join("launcher_profiles.json");
        std::fs::write(&profiles_path, profiles).unwrap();

        let found = test_scan_official(&launcher, Some(&paths.root), None);
        assert_eq!(found.len(), 1);
        assert!(found[0].external_links.is_empty(), "a real game root carries no link fingerprint: {:?}", found[0].external_links);
        // This is the UI's round trip: path A and an empty external-link list come back exactly as detection
        // serialised them. Editing launcher_profiles.json afterwards must not turn that into a silent copy of B.
        let wire = serde_json::to_value(&found[0]).unwrap();
        let selected: ImportCandidate = serde_json::from_value(wire).unwrap();
        let mut launcher_json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&profiles_path).unwrap()).unwrap();
        launcher_json["profiles"]["fabric"]["gameDir"] = serde_json::Value::String(second.to_string_lossy().into_owned());
        std::fs::write(&profiles_path, serde_json::to_string_pretty(&launcher_json).unwrap()).unwrap();

        let err = prepare_import(&paths, &selected, &quiet_progress()).unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("profile changed since it was detected"), "{message}");
        assert!(message.contains("refresh the import list"), "{message}");
        assert!(!paths.instances().join("fabric-game").exists(), "the refused import must not leave an instance");
    }

    #[test]
    fn icon_paths_from_configs_must_be_relative_and_contained() {
        for bad in [r"C:\icons\x.png", r"C:x.png", r"\\server\share\x.png", "../x.png", "/x.png"] {
            assert_eq!(config_relative_path(bad), None, "{bad}");
        }
        assert_eq!(config_relative_path("icons/custom/x.png"), Some(PathBuf::from("icons").join("custom").join("x.png")));

        let dir = temp("cf-icon-path");
        let outside = temp("cf-icon-outside");
        std::fs::write(outside.join("x.png"), b"png").unwrap();
        let absolute = outside.join("x.png").to_string_lossy().replace('\\', "\\\\");
        std::fs::write(dir.join("minecraftinstance.json"), format!(r#"{{"name":"Icon","gameVersion":"1.20.1","profileImagePath":"{absolute}"}}"#)).unwrap();
        assert!(parse_curseforge_folder(&dir).unwrap().icon.is_none());
        std::fs::create_dir_all(dir.join("icons")).unwrap();
        std::fs::write(dir.join("icons/x.png"), b"png").unwrap();
        std::fs::write(dir.join("minecraftinstance.json"), r#"{"name":"Icon","gameVersion":"1.20.1","profileImagePath":"icons/x.png"}"#).unwrap();
        assert!(parse_curseforge_folder(&dir).unwrap().icon.is_some());
    }


    #[test]
    fn external_links_are_reported_skipped_by_default_and_copied_with_opt_in() {
        let dir = temp("external-link-opt-in");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_prism_instance(&source, "Linked");
        let outside = dir.join("outside-saves");
        std::fs::create_dir_all(outside.join("World")).unwrap();
        std::fs::write(outside.join("World/level.dat"), "world").unwrap();
        junction(&source.join(".minecraft").join("saves"), &outside);

        let mut found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].external_links.len(), 1, "{:?}", found[0].external_links);
        assert!(!found[0].external_links[0].refused);
        assert!(found[0].external_links[0].size >= 5, "{:?}", found[0].external_links[0]);
        assert!(!found[0].external_links[0].path.is_empty());

        let (first, warnings) = prepare_import(&paths, &found[0], &quiet_progress()).unwrap();
        assert!(!first.game_dir().join("saves/World/level.dat").exists());
        assert!(warnings.iter().any(|w| w.contains("outside the launcher's folder")), "{warnings:?}");

        let mut opted_in = found.remove(0);
        opted_in.approve_detected_external_links();
        let (second, _) = prepare_import(&paths, &opted_in, &quiet_progress()).unwrap();
        assert_eq!(std::fs::read_to_string(second.game_dir().join("saves/World/level.dat")).unwrap(), "world");
    }

    // Windows-domain policy: drive roots don't exist on unix; the unix variant
    // (`filesystem_root_links_are_refused_even_with_opt_in`) covers the `/` refusal.
    #[cfg(windows)]
    #[test]
    fn drive_root_links_are_refused_even_with_opt_in() {
        let dir = temp("drive-root-link");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_prism_instance(&source, "Drive Link");
        junction(&source.join(".minecraft").join("drive"), Path::new(r"C:\"));
        let mut found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1);
        assert!(found[0].external_links.iter().any(|l| l.refused), "{:?}", found[0].external_links);
        let mut selected = found.remove(0);
        selected.approve_detected_external_links();
        let (instance, warnings) = prepare_import(&paths, &selected, &quiet_progress()).unwrap();
        assert!(!instance.game_dir().join("drive").exists());
        assert!(warnings.iter().any(|w| w.contains("refusing to follow") && w.contains("drive or share root")), "{warnings:?}");
    }

    #[test]
    fn links_inside_a_prism_data_dir_are_refused_even_with_approval() {
        let dir = temp("internal-prism-link");
        let paths = Paths { root: dir.join("ferro") };
        let prism = dir.join("prism");
        let source = prism.join("instances").join("Shared");
        write_prism_instance(&source, "Shared");
        std::fs::write(prism.join("prismlauncher.cfg"), "").unwrap();
        std::fs::create_dir_all(prism.join("shared-saves/World")).unwrap();
        std::fs::write(prism.join("shared-saves/World/level.dat"), "shared").unwrap();
        junction(&source.join(".minecraft").join("saves"), &prism.join("shared-saves"));

        let mut found = detect(std::slice::from_ref(&prism), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].external_links.len(), 1, "{:?}", found[0].external_links);
        assert!(found[0].external_links[0].refused, "{:?}", found[0].external_links[0]);
        assert_eq!(found[0].external_links[0].size, 0);
        let mut selected = found.remove(0);
        selected.include_external_links = true;
        selected.approved_external_links = selected.external_links.iter().cloned().map(|mut link| {
            link.refused = false;
            link
        }).collect();
        let (instance, warnings) = prepare_import(&paths, &selected, &quiet_progress()).unwrap();
        assert!(!instance.game_dir().join("saves/World/level.dat").exists());
        assert!(warnings.iter().any(|w| w.contains("refusing to follow") && w.contains("launcher application data root")), "{warnings:?}");
    }

    #[test]
    fn links_to_the_launcher_root_itself_need_approval() {
        let dir = temp("link-to-launcher-root");
        let paths = Paths { root: dir.join("ferro") };
        let prism = dir.join("prism");
        let source = prism.join("instances").join("Greedy");
        write_prism_instance(&source, "Greedy");
        std::fs::write(prism.join("prismlauncher.cfg"), "").unwrap();
        std::fs::write(prism.join("accounts.json"), "tokens").unwrap();
        junction(&source.join(".minecraft").join("everything"), &prism);
        junction(&source.join(".minecraft").join("instances"), &prism.join("instances"));

        let found = detect(std::slice::from_ref(&prism), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1);
        let links: Vec<_> = found[0].external_links.iter().map(|l| l.path.as_str()).collect();
        assert!(links.contains(&"everything") && links.contains(&"instances"), "{links:?}");
        let (instance, warnings) = prepare_import(&paths, &found[0], &quiet_progress()).unwrap();
        assert!(!instance.game_dir().join("everything").exists(), "{warnings:?}");
        assert!(!instance.game_dir().join("instances").exists(), "{warnings:?}");
    }

    #[test]
    fn approved_links_never_copy_launcher_credential_files() {
        let dir = temp("approved-link-credentials");
        let paths = Paths {
            root: dir.join("ferro"),
        };
        let prism = dir.join("prism");
        let source = prism.join("instances").join("Greedy");
        write_prism_instance(&source, "Greedy");
        std::fs::write(prism.join("prismlauncher.cfg"), "").unwrap();
        let shared = dir.join("shared-creds");
        let nested = shared.join("nested/deep");
        std::fs::create_dir_all(&nested).unwrap();
        for (path, contents) in [
            (shared.join("accounts.json"), "prism token"),
            (
                shared.join("LAUNCHER_ACCOUNTS_MICROSOFT_STORE.JSON"),
                "official token",
            ),
            (shared.join("launcher_msa_credentials.bin"), "msa token"),
            (nested.join("launcher_profiles.json"), "legacy token"),
            (nested.join("accounts.json"), "nested token"),
            (nested.join("auth.json"), "modrinth token"),
            (nested.join("minecraft_auth.json"), "modrinth token"),
            (nested.join("app.db"), "modrinth token"),
            (nested.join("app.db-wal"), "modrinth token"),
            (nested.join("cookies"), "curseforge cookies"),
            (nested.join("Network Persistent State"), "curseforge state"),
            (nested.join("lastlogin"), "legacy password"),
        ] {
            std::fs::write(path, contents).unwrap();
        }
        std::fs::write(nested.join("ordinary.txt"), "ordinary").unwrap();
        junction(&source.join(".minecraft").join("everything"), &shared);

        let mut found = detect(std::slice::from_ref(&prism), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1);
        let mut selected = found.remove(0);
        selected.approve_detected_external_links();
        let (instance, _) = prepare_import(&paths, &selected, &quiet_progress()).unwrap();
        let copied = instance.game_dir().join("everything");
        assert_eq!(
            std::fs::read_to_string(copied.join("nested/deep/ordinary.txt")).unwrap(),
            "ordinary"
        );
        for rel in [
            "accounts.json",
            "LAUNCHER_ACCOUNTS_MICROSOFT_STORE.JSON",
            "launcher_msa_credentials.bin",
            "nested/deep/launcher_profiles.json",
            "nested/deep/accounts.json",
            "nested/deep/auth.json",
            "nested/deep/minecraft_auth.json",
            "nested/deep/app.db",
            "nested/deep/app.db-wal",
            "nested/deep/cookies",
            "nested/deep/Network Persistent State",
            "nested/deep/lastlogin",
        ] {
            assert!(!copied.join(rel).exists(), "{rel} must not be copied");
        }
    }


    #[test]
    fn chromium_credential_file_names_are_exact() {
        for name in [
            "Cookies",
            "Cookies-journal",
            "Cookies-wal",
            "Cookies-shm",
            "Login Data",
            "Login Data-journal",
            "Login Data-wal",
            "Login Data-shm",
            "Web Data",
            "Web Data-journal",
            "Web Data-wal",
            "Web Data-shm",
            "Trust Tokens",
            "Trust Tokens-journal",
            "Trust Tokens-wal",
            "Trust Tokens-shm",
            "Login Data For Account",
            "Login Data For Account-journal",
            "Login Data For Account-wal",
            "Login Data For Account-shm",
            "COOKIES",
        ] {
            assert!(launcher_credential_file(name), "{name}");
        }
        for name in [
            "cookies.json",
            "cookiesandsugar.json",
            "Cookies backup",
            "Login Data.json",
            "Login Data backup",
            "Web Data-old",
            "Trust Tokens.xml",
            "Login Data For Accountants",
        ] {
            assert!(!launcher_credential_file(name), "{name}");
        }
    }

    #[test]
    fn cookie_like_mod_configs_copy_and_exact_chromium_files_warn() {
        let dir = temp("cookie-like-mod-configs");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_prism_instance(&source, "Cookie Configs");
        std::fs::create_dir_all(source.join(".minecraft/config")).unwrap();
        std::fs::write(source.join(".minecraft/config/cookies.json"), "mod config").unwrap();
        std::fs::write(source.join(".minecraft/config/cookiesandsugar.json"), "mod config").unwrap();
        let shared = dir.join("shared-browser-copy");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(shared.join("ordinary.txt"), "ordinary").unwrap();
        std::fs::write(shared.join("Cookies"), "browser cookies").unwrap();
        std::fs::write(shared.join("Cookies-journal"), "browser cookie journal").unwrap();
        junction(&source.join(".minecraft").join("shared"), &shared);

        let mut found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1);
        let mut selected = found.remove(0);
        selected.approve_detected_external_links();
        let (instance, warnings) = prepare_import(&paths, &selected, &quiet_progress()).unwrap();
        assert_eq!(std::fs::read_to_string(instance.game_dir().join("config/cookies.json")).unwrap(), "mod config");
        assert_eq!(std::fs::read_to_string(instance.game_dir().join("config/cookiesandsugar.json")).unwrap(), "mod config");
        assert_eq!(std::fs::read_to_string(instance.game_dir().join("shared/ordinary.txt")).unwrap(), "ordinary");
        for file in ["Cookies", "Cookies-journal"] {
            assert!(!instance.game_dir().join("shared").join(file).exists(), "{file} must not be copied");
            let expected = format!("{} looks like browser data; skipped it", Path::new("shared").join(file).display());
            assert_eq!(warnings.iter().filter(|warning| warning.as_str() == expected).count(), 1, "{expected}: {warnings:?}");
        }
    }

    #[test]
    fn launcher_application_roots_are_recognised() {
        let dir = temp("launcher-app-roots");
        let base = dir.join("import-sources");
        let roots = launcher_application_roots(Some(&dir));
        for expected in [
            base.join("prism"),
            base.join("multimc"),
            base.join("curseforge"),
            base.join("modrinth"),
        ] {
            assert!(roots.iter().any(|root| test_same_path(root, &expected)), "{expected:?} not in {roots:?}");
        }
        assert!(!roots.iter().any(|root| test_same_path(root, base.join("official/.minecraft"))), "the official game root is not launcher application state");

        let prism = dir.join("portable-prism");
        std::fs::create_dir_all(&prism).unwrap();
        std::fs::write(prism.join("prismlauncher.cfg"), "").unwrap();
        assert!(structural_launcher_application_root(&prism));
        assert!(test_launcher_state(prism.join("shared-game"), &[] as &[PathBuf]), "any linked descendant of a launcher root is refused");

        let electron = dir.join("portable-electron");
        std::fs::create_dir_all(electron.join("Local Storage")).unwrap();
        std::fs::write(electron.join("Local State"), "{}").unwrap();
        assert!(structural_launcher_application_root(&electron));
        assert!(test_launcher_state(electron.join("Local Storage/leveldb/000003.log"), &[] as &[PathBuf]));

        let modrinth = dir.join("portable-modrinth");
        std::fs::create_dir_all(modrinth.join("profiles")).unwrap();
        std::fs::write(modrinth.join("app.db"), "accounts").unwrap();
        assert!(modrinth_launcher_root(&modrinth));
        assert!(test_launcher_state(modrinth.join("profiles/Custom MR"), &[] as &[PathBuf]));

        let curseforge = dir.join("portable-curseforge");
        let curseforge_instance = curseforge.join("minecraft/Instances/Game");
        std::fs::create_dir_all(&curseforge_instance).unwrap();
        assert!(!curseforge_launcher_root(&curseforge), "the instance-container shape alone is too ambiguous");
        std::fs::write(curseforge_instance.join("minecraftinstance.json"), r#"{"name":"Game","gameVersion":"1.20.1"}"#).unwrap();
        assert!(
            !curseforge_launcher_root(&curseforge),
            "a copied instance tree carries its own metadata, so that is not corroboration"
        );
        assert!(!test_launcher_state(curseforge.join("shared-saves"), &[] as &[PathBuf]));
        std::fs::create_dir_all(curseforge.join("Local Storage")).unwrap();
        std::fs::write(curseforge.join("Local State"), "{}").unwrap();
        assert!(curseforge_launcher_root(&curseforge));
        assert!(test_launcher_state(curseforge.join("minecraft/Instances/Game"), &[] as &[PathBuf]));

        let known = dir.join("known-launcher");
        let known_roots = vec![known.clone()];
        assert!(test_launcher_state(&known, &known_roots));
        assert!(test_launcher_state(&dir, &known_roots), "a parent of a launcher root contains it");
        assert!(test_launcher_state(known.join("shared-game"), &known_roots), "a descendant of a launcher root is sensitive");
        assert!(!test_launcher_state(dir.join("unrelated/shared-game"), &known_roots));

        assert!(test_launcher_root_allowed(&dir));
        // Windows-domain policy: drive and profile roots. The POSIX equivalents (`/`, `$HOME`) are launcher-import
        // stream 7 work; these paths mean nothing as roots on unix.
        #[cfg(windows)]
        {
            assert!(!test_launcher_root_allowed(Path::new(r"C:\")));
            if let Some(profile) = std::env::var_os("USERPROFILE") {
                assert!(!test_launcher_root_allowed(Path::new(&profile)));
            }
        }
    }

    #[test]
    fn curseforge_launcher_root_links_are_refused_and_chromium_state_is_never_copied() {
        let dir = temp("curseforge-electron-state");
        let paths = Paths { root: dir.join("ferro") };
        let app = dir.join("curseforge");
        let source = app.join("minecraft/Instances/Session Link");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("minecraftinstance.json"), r#"{"name":"Session Link","gameVersion":"1.20.1"}"#).unwrap();

        // The real CurseForge app is an Electron shell. These markers make its application root recognisable even
        // in this portable test layout.
        std::fs::create_dir_all(app.join("Local Storage/leveldb")).unwrap();
        std::fs::write(app.join("Local State"), "electron state").unwrap();
        std::fs::write(app.join("Local Storage/leveldb/session.log"), "session").unwrap();
        std::fs::write(app.join("ordinary.txt"), "ordinary").unwrap();
        junction(&source.join("app"), &app);

        // A non-launcher external folder may still be approved, but browser state inside it must be filtered out
        // no matter where it sits in that tree.
        let shared = dir.join("shared-copy");
        for folder in [
            "Session Storage",
            "IndexedDB",
            "Network",
            "Partitions",
            "GPUCache",
            "Code Cache",
            "nested/deep/Local Storage",
        ] {
            std::fs::create_dir_all(shared.join(folder)).unwrap();
            std::fs::write(shared.join(folder).join("secret.bin"), "secret").unwrap();
        }
        for file in [
            "Local State",
            "Login Data",
            "Login Data-journal",
            "Web Data",
            "Web Data-journal",
            "Cookies",
            "Cookies-journal",
            "Trust Tokens",
            "Trust Tokens-journal",
            "Network Persistent State",
        ] {
            std::fs::write(shared.join(file), "secret").unwrap();
        }
        std::fs::create_dir_all(shared.join("nested/deep")).unwrap();
        std::fs::write(shared.join("ordinary.txt"), "ordinary").unwrap();
        std::fs::write(shared.join("nested/deep/ok.txt"), "ok").unwrap();
        junction(&source.join("shared"), &shared);

        let mut found = detect(std::slice::from_ref(&app), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        let app_link = found[0].external_links.iter().find(|link| link.path == "app").unwrap_or_else(|| panic!("missing app link: {:?}", found[0].external_links));
        assert!(app_link.refused, "{app_link:?}");
        assert_eq!(app_link.size, 0, "launcher application roots must not even be measured");
        let shared_link = found[0].external_links.iter().find(|link| link.path == "shared").unwrap();
        assert!(!shared_link.refused, "{shared_link:?}");

        // Even a stale or hand-built approval cannot make a launcher application root copyable.
        let mut selected = found.remove(0);
        selected.include_external_links = true;
        selected.approved_external_links = selected
            .external_links
            .iter()
            .cloned()
            .map(|mut link| {
                link.refused = false;
                link
            })
            .collect();
        let (instance, warnings) = prepare_import(&paths, &selected, &quiet_progress()).unwrap();
        assert!(warnings.iter().any(|w| w.contains("refusing to follow") && w.contains("launcher application data root")), "{warnings:?}");
        assert!(!instance.game_dir().join("app").exists(), "the launcher application root link must not be copied at all");

        let copied = instance.game_dir().join("shared");
        assert_eq!(std::fs::read_to_string(copied.join("ordinary.txt")).unwrap(), "ordinary");
        assert_eq!(std::fs::read_to_string(copied.join("nested/deep/ok.txt")).unwrap(), "ok");
        for rel in [
            "Session Storage/secret.bin",
            "IndexedDB/secret.bin",
            "Network/secret.bin",
            "Partitions/secret.bin",
            "GPUCache/secret.bin",
            "Code Cache/secret.bin",
            "nested/deep/Local Storage/secret.bin",
            "Local State",
            "Login Data",
            "Login Data-journal",
            "Web Data",
            "Web Data-journal",
            "Cookies",
            "Cookies-journal",
            "Trust Tokens",
            "Trust Tokens-journal",
            "Network Persistent State",
        ] {
            assert!(!copied.join(rel).exists(), "{rel} must not be copied");
        }
    }


    #[test]
    fn links_into_browser_or_launcher_state_are_refused_in_both_copy_paths() {
        let dir = temp("browser-state-links");
        let paths = Paths { root: dir.join("ferro") };
        let app = dir.join("curseforge");
        let source = app.join("minecraft/Instances/Session Links");
        std::fs::create_dir_all(source.join("mods")).unwrap();
        std::fs::write(source.join("minecraftinstance.json"), r#"{"name":"Session Links","gameVersion":"1.20.1"}"#).unwrap();
        std::fs::write(source.join("ordinary.txt"), "ordinary").unwrap();
        let leveldb = app.join("Local Storage/leveldb");
        std::fs::create_dir_all(&leveldb).unwrap();
        std::fs::write(app.join("Local State"), "electron state").unwrap();
        std::fs::write(leveldb.join("000003.log"), "session").unwrap();
        let app_subfolder = app.join("ordinary-subfolder");
        std::fs::create_dir_all(&app_subfolder).unwrap();
        std::fs::write(app_subfolder.join("data.txt"), "launcher data").unwrap();

        junction(&source.join("browser-child"), &leveldb);
        file_link(&source.join("state-file"), &app.join("Local State"));
        file_link(&source.join("mods/state.jar"), &leveldb.join("000003.log"));
        junction(&source.join("app-subfolder"), &app_subfolder);

        let mut found = detect(std::slice::from_ref(&app), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        for logical in ["browser-child", "state-file", "mods/state.jar", "app-subfolder"] {
            let link = found[0]
                .external_links
                .iter()
                .find(|link| link.path == logical)
                .unwrap_or_else(|| panic!("missing {logical}: {:?}", found[0].external_links));
            assert!(link.refused, "{link:?}");
            assert_eq!(link.size, 0, "{link:?}");
        }

        let mut selected = found.remove(0);
        selected.include_external_links = true;
        selected.approved_external_links = selected.external_links.iter().cloned().map(|mut link| {
            link.refused = false;
            link
        }).collect();
        let (instance, warnings) = prepare_import(&paths, &selected, &quiet_progress()).unwrap();
        assert_eq!(std::fs::read_to_string(instance.game_dir().join("ordinary.txt")).unwrap(), "ordinary");
        for rel in ["browser-child", "state-file", "mods/state.jar", "app-subfolder"] {
            assert!(!instance.game_dir().join(rel).exists(), "{rel} must not be copied");
        }
        for label in ["browser-child", "state-file", "app-subfolder"] {
            assert!(
                warnings.iter().any(|w| w.contains(&format!("{label} is a link")) && w.contains("refusing to follow")),
                "{label}: {warnings:?}"
            );
        }
        let content_label = Path::new("mods").join("state.jar").display().to_string();
        assert!(
            warnings.iter().any(|w| w.contains(&format!("{content_label} is a link")) && w.contains("refusing to follow")),
            "content link warning missing: {warnings:?}"
        );
    }

    #[test]
    fn custom_modrinth_application_root_links_are_refused() {
        let dir = temp("custom-modrinth-root");
        let outside = temp("custom-modrinth-outside");
        let paths = Paths { root: dir.join("ferro") };
        let custom = outside.join("custom-modrinth");
        let profile = custom.join("profiles/Custom MR");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(custom.join("app.db"), "accounts").unwrap();
        std::fs::write(profile.join("profile.json"), include_str!("../fixtures/launcher_import/modrinth/profile.json")).unwrap();
        std::fs::write(profile.join("options.txt"), "options").unwrap();
        junction(&profile.join("appdata"), &custom);
        junction(&profile.join("parent"), &outside);

        let mut found = detect(std::slice::from_ref(&custom), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].source, ImportSource::Modrinth);
        for logical in ["appdata", "parent"] {
            let link = found[0]
                .external_links
                .iter()
                .find(|link| link.path == logical)
                .unwrap_or_else(|| panic!("missing {logical} link: {:?}", found[0].external_links));
            assert!(link.refused, "{link:?}");
            assert_eq!(link.size, 0, "{link:?}");
        }

        let policy = LinkPolicy::new(&paths, &dir.join("destination"), &found[0]);
        assert!(
            policy.launcher_roots.iter().any(|root| test_same_path(root, &custom)),
            "custom Modrinth root was not carried into the link policy: {:?}",
            policy.launcher_roots
        );

        let mut selected = found.remove(0);
        selected.include_external_links = true;
        selected.approved_external_links = selected.external_links.iter().cloned().map(|mut link| {
            link.refused = false;
            link
        }).collect();
        let (instance, warnings) = prepare_import(&paths, &selected, &quiet_progress()).unwrap();
        assert!(instance.game_dir().join("options.txt").exists());
        assert!(!instance.game_dir().join("appdata").exists());
        assert!(!instance.game_dir().join("parent").exists());
        for logical in ["appdata", "parent"] {
            assert!(
                warnings.iter().any(|w| w.contains(&format!("{logical} is a link")) && w.contains("launcher application data root")),
                "{logical}: {warnings:?}"
            );
        }
    }

    #[test]
    fn plain_modrinth_container_links_use_normal_approval_policy() {
        let dir = temp("plain-modrinth-container");
        let paths = Paths { root: dir.join("ferro") };
        let container = dir.join("plain-mr-container");
        let profile = container.join("profiles/Copied MR");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("profile.json"), include_str!("../fixtures/launcher_import/modrinth/profile.json")).unwrap();
        let shared = container.join("shared-saves");
        std::fs::create_dir_all(shared.join("World")).unwrap();
        std::fs::write(shared.join("World/level.dat"), "shared world").unwrap();
        junction(&profile.join("saves"), &shared);

        let mut found = detect(std::slice::from_ref(&container), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].source, ImportSource::Modrinth);
        let link = found[0]
            .external_links
            .iter()
            .find(|link| link.path == "saves")
            .unwrap_or_else(|| panic!("missing saves link: {:?}", found[0].external_links));
        assert!(!link.refused, "{link:?}");

        let (unapproved, warnings) = prepare_import(&paths, &found[0], &quiet_progress()).unwrap();
        assert!(!unapproved.game_dir().join("saves/World/level.dat").exists());
        assert!(warnings.iter().any(|w| w.contains("outside the launcher's folder")), "{warnings:?}");

        let mut selected = found.remove(0);
        selected.approve_detected_external_links();
        let (approved, _) = prepare_import(&paths, &selected, &quiet_progress()).unwrap();
        assert_eq!(std::fs::read_to_string(approved.game_dir().join("saves/World/level.dat")).unwrap(), "shared world");
    }

    #[test]
    fn bare_curseforge_instances_container_links_use_normal_approval_policy() {
        let dir = temp("bare-curseforge-container");
        let paths = Paths { root: dir.join("ferro") };
        let container = dir.join("plain-cf-container");
        let source = container.join("Instances/Copied CF");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("minecraftinstance.json"), r#"{"name":"Copied CF","gameVersion":"1.20.1"}"#).unwrap();
        let shared = container.join("shared-saves");
        std::fs::create_dir_all(shared.join("World")).unwrap();
        std::fs::write(shared.join("World/level.dat"), "shared world").unwrap();
        junction(&source.join("saves"), &shared);

        let mut found = detect(std::slice::from_ref(&container), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].source, ImportSource::Curseforge);
        let link = found[0]
            .external_links
            .iter()
            .find(|link| link.path == "saves")
            .unwrap_or_else(|| panic!("missing saves link: {:?}", found[0].external_links));
        assert!(!link.refused, "{link:?}");

        let mut selected = found.remove(0);
        selected.approve_detected_external_links();
        let (approved, _) = prepare_import(&paths, &selected, &quiet_progress()).unwrap();
        assert_eq!(std::fs::read_to_string(approved.game_dir().join("saves/World/level.dat")).unwrap(), "shared world");
    }

    #[test]
    fn corroborated_modrinth_container_refuses_sibling_links() {
        let dir = temp("corroborated-modrinth-container");
        let paths = Paths { root: dir.join("ferro") };
        let container = dir.join("real-mr-container");
        let profile = container.join("profiles/Copied MR");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(container.join("app.db"), "accounts").unwrap();
        std::fs::write(profile.join("profile.json"), include_str!("../fixtures/launcher_import/modrinth/profile.json")).unwrap();
        let shared = container.join("shared-saves");
        std::fs::create_dir_all(shared.join("World")).unwrap();
        std::fs::write(shared.join("World/level.dat"), "shared world").unwrap();
        junction(&profile.join("saves"), &shared);

        let mut found = detect(std::slice::from_ref(&container), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        let link = found[0]
            .external_links
            .iter()
            .find(|link| link.path == "saves")
            .unwrap_or_else(|| panic!("missing saves link: {:?}", found[0].external_links));
        assert!(link.refused, "{link:?}");

        let mut selected = found.remove(0);
        selected.include_external_links = true;
        selected.approved_external_links = selected.external_links.iter().cloned().map(|mut link| {
            link.refused = false;
            link
        }).collect();
        let (instance, warnings) = prepare_import(&paths, &selected, &quiet_progress()).unwrap();
        assert!(!instance.game_dir().join("saves/World/level.dat").exists());
        assert!(
            warnings.iter().any(|w| w.contains("saves is a link") && w.contains("launcher application data root")),
            "{warnings:?}"
        );
    }

    #[test]
    fn real_browser_named_directories_warn_when_they_are_skipped() {
        let dir = temp("browser-named-real-dirs");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_prism_instance(&source, "Browser Names");
        for folder in ["Network", "IndexedDB"] {
            std::fs::create_dir_all(source.join(".minecraft/config").join(folder)).unwrap();
            std::fs::write(source.join(".minecraft/config").join(folder).join("data.bin"), "mod data").unwrap();
        }
        std::fs::write(source.join(".minecraft/config/ordinary.toml"), "ordinary = true").unwrap();

        let (instance, warnings) = import_prism(&paths, &source);
        assert!(instance.game_dir().join("config/ordinary.toml").exists());
        for folder in ["Network", "IndexedDB"] {
            assert!(!instance.game_dir().join("config").join(folder).exists(), "{folder} must not be copied");
            let expected = format!("{} looks like browser data; skipped it", Path::new("config").join(folder).display());
            assert_eq!(warnings.iter().filter(|warning| warning.as_str() == expected).count(), 1, "{expected}: {warnings:?}");
        }
    }

    #[test]
    fn a_stray_demo_marker_without_demo_config_is_not_a_demo_root() {
        let dir = temp("stray-demo-marker");
        let paths = Paths { root: dir.join("ferro") };
        std::fs::create_dir_all(&paths.root).unwrap();
        std::fs::write(paths.root.join(crate::demo::MARKER), "").unwrap();
        assert!(demo_root_of(&paths).is_none());
        std::fs::write(paths.config(), "demo = true\n").unwrap();
        assert_eq!(demo_root_of(&paths), Some(paths.root.clone()));
    }

    #[test]
    fn real_directories_win_over_links_that_sort_first() {
        let dir = temp("real-dir-before-link");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_prism_instance(&source, "Ordering");
        std::fs::create_dir_all(source.join(".minecraft").join("saves").join("World")).unwrap();
        std::fs::write(source.join(".minecraft/saves/World/level.dat"), "real").unwrap();
        junction(&source.join(".minecraft").join("World shortcut"), &source.join(".minecraft").join("saves").join("World"));

        let found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        let (instance, warnings) = prepare_import(&paths, &found[0], &quiet_progress()).unwrap();
        assert_eq!(std::fs::read_to_string(instance.game_dir().join("saves/World/level.dat")).unwrap(), "real");
        assert!(warnings.iter().any(|w| w.contains("already copied")), "{warnings:?}");
    }

    #[test]
    fn six_mib_curseforge_metadata_is_detected_and_oversized_metadata_is_an_error_candidate() {
        let dir = temp("large-curseforge-metadata");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("large");
        std::fs::create_dir_all(&source).unwrap();
        let prefix = r#"{"name":"Large","gameVersion":"1.20.1","filler":""#;
        let suffix = r#""}"#;
        let filler = vec![b'x'; 6 * 1024 * 1024];
        let mut json = String::from(prefix);
        json.push_str(&String::from_utf8(filler).unwrap());
        json.push_str(suffix);
        std::fs::write(source.join("minecraftinstance.json"), json).unwrap();
        let found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].error, None);
        assert_eq!(found[0].name, "Large");

        let too_big = dir.join("too-big");
        std::fs::create_dir_all(&too_big).unwrap();
        let file = std::fs::File::create(too_big.join("minecraftinstance.json")).unwrap();
        file.set_len(MAX_CONFIG_BYTES + 1).unwrap();
        drop(file);
        let found = detect(std::slice::from_ref(&too_big), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].error.as_deref(), Some("metadata too large"));
    }

    #[test]
    fn quilt_beta_loader_ids_without_inherits_parse() {
        let dir = temp("quilt-beta-id");
        let mut warnings = Vec::new();
        let (minecraft, loader) = parse_version_id(&dir, "quilt-loader-0.19.0-beta.18-1.20.1", &mut warnings).unwrap();
        assert_eq!(minecraft, "1.20.1");
        assert_eq!(loader, Loader::Quilt { version: "0.19.0-beta.18".into() });
    }

    #[test]
    fn instances_folder_without_a_launcher_marker_keeps_the_instance_boundary() {
        let dir = temp("instances-boundary");
        let paths = Paths { root: dir.join("ferro") };
        let launcher = dir.join("t");
        let instances = launcher.join("instances");
        let source = instances.join("Inst");
        write_prism_instance(&source, "Boundary");
        let documents = launcher.join("Documents");
        std::fs::create_dir_all(&documents).unwrap();
        std::fs::write(documents.join("diary.txt"), "private").unwrap();
        junction(&source.join(".minecraft").join("docs"), &documents);

        let found = detect(std::slice::from_ref(&instances), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].source_root.as_ref(), Some(&source));
        assert_eq!(found[0].external_links.len(), 1, "{:?}", found[0].external_links);
        let (instance, warnings) = prepare_import(&paths, &found[0], &quiet_progress()).unwrap();
        assert!(!instance.game_dir().join("docs/diary.txt").exists());
        assert!(warnings.iter().any(|w| w.contains("outside the launcher's folder")), "{warnings:?}");

        let mut opted_in = found[0].clone();
        opted_in.approve_detected_external_links();
        let (approved, _) = prepare_import(&paths, &opted_in, &quiet_progress()).unwrap();
        assert_eq!(std::fs::read_to_string(approved.game_dir().join("docs/diary.txt")).unwrap(), "private");
    }

    #[test]
    fn unsafe_boundary_roots_are_never_automatic_follow_boundaries() {
        let dir = temp("unsafe-boundaries");
        let ferro = dir.join("ferro");
        let destination = dir.join("destination");
        #[cfg(windows)]
        {
            assert!(test_forbidden_boundary(Path::new(r"C:\\"), None, None));
            assert!(test_forbidden_boundary(Path::new(r"C:\Users"), None, None));
            if let Some(profile) = std::env::var_os("USERPROFILE") {
                assert!(test_forbidden_boundary(Path::new(&profile), None, None));
            }
        }
        #[cfg(unix)]
        {
            assert!(test_forbidden_boundary(Path::new("/"), None, None));
            assert!(test_forbidden_boundary(Path::new("/Users"), None, None));
            if let Some(home) = std::env::var_os("HOME") {
                assert!(test_forbidden_boundary(Path::new(&home), None, None));
            }
        }
        assert!(test_forbidden_boundary(&dir, Some(&ferro), None));
        assert!(test_forbidden_boundary(&ferro, Some(&ferro), None));
        assert!(test_forbidden_boundary(&dir, None, Some(&destination)));
        assert!(!test_forbidden_boundary(dir.join("ordinary"), Some(&ferro), Some(&destination)));
    }

    #[test]
    fn external_link_opt_in_is_exact_and_retargeting_or_adding_links_does_not_copy() {
        let dir = temp("external-link-retarget");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_prism_instance(&source, "Retargeted");
        let first = dir.join("first");
        let second = dir.join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(first.join("one.txt"), "one").unwrap();
        std::fs::write(second.join("two.txt"), "two").unwrap();
        let docs = source.join(".minecraft").join("docs");
        junction(&docs, &first);

        let mut found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        let mut bool_only = found.remove(0);
        bool_only.include_external_links = true;
        let (boolean, _) = prepare_import(&paths, &bool_only, &quiet_progress()).unwrap();
        assert!(!boolean.game_dir().join("docs/one.txt").exists(), "the boolean alone must not approve links");

        let mut found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        let mut selected = found.remove(0);
        selected.approve_detected_external_links();
        remove_link(&docs);
        junction(&docs, &second);
        junction(&source.join(".minecraft").join("added"), &first);
        let (instance, warnings) = prepare_import(&paths, &selected, &quiet_progress()).unwrap();
        assert!(!instance.game_dir().join("docs/two.txt").exists());
        assert!(!instance.game_dir().join("added/one.txt").exists());
        assert!(warnings.iter().any(|w| w.contains("target changed since detection")), "{warnings:?}");
        assert!(warnings.iter().any(|w| w.contains("added is a link") && w.contains("outside the launcher's folder")), "{warnings:?}");
    }

    #[test]
    fn approved_external_target_cannot_be_swapped_after_approval() {
        let dir = temp("approved-target-swap");
        let paths = Paths {
            root: dir.join("ferro"),
        };
        let source = dir.join("source");
        write_prism_instance(&source, "Target Swap");
        let ext = dir.join("ext");
        let data = ext.join("data");
        let private = dir.join("private");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&private).unwrap();
        std::fs::write(data.join("public.txt"), "public").unwrap();
        std::fs::write(private.join("secret.txt"), "secret").unwrap();
        junction(&source.join(".minecraft").join("docs"), &data);

        let mut found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        let mut selected = found.remove(0);
        selected.approve_detected_external_links();
        std::fs::rename(&data, ext.join("data-away")).unwrap();
        junction(&data, &private);

        let (instance, warnings) = prepare_import(&paths, &selected, &quiet_progress()).unwrap();
        assert!(!instance.game_dir().join("docs/secret.txt").exists());
        assert!(!instance.game_dir().join("docs/public.txt").exists());
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("target changed since detection")),
            "{warnings:?}"
        );
    }


    #[test]
    fn copy_rechecks_that_scanned_files_stay_inside_their_allowed_roots() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = temp("copy-toctou-link");
        let paths = Paths {
            root: dir.join("ferro"),
        };
        let source = dir.join("source");
        write_prism_instance(&source, "Copy Swap");
        let docs = source.join(".minecraft").join("docs");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(docs.join("public.txt"), "public").unwrap();
        std::fs::write(outside.join("public.txt"), "secret").unwrap();

        let found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        let swapped = std::sync::Arc::new(AtomicBool::new(false));
        let progress_swap = swapped.clone();
        let progress: ProgressFn = std::sync::Arc::new(move |stage, done, _| {
            if stage == "copying" && done == 0 && !progress_swap.swap(true, Ordering::SeqCst) {
                std::fs::remove_dir_all(&docs).unwrap();
                junction(&docs, &outside);
            }
        });
        let (instance, warnings) = prepare_import(&paths, &found[0], &progress).unwrap();
        assert!(!instance.game_dir().join("docs/public.txt").exists());
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("outside its approved source")),
            "{warnings:?}"
        );
    }


    #[test]
    fn pinned_root_revalidation_rejects_a_junction_swap_before_scanning() {
        let dir = temp("pinned-root-swap");
        let real = dir.join("real-root");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(real.join("ordinary.txt"), "ordinary").unwrap();
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();
        let pinned = PinnedRoot { location: locate(&std::fs::canonicalize(&real).unwrap()) };

        std::fs::remove_dir_all(&real).unwrap();
        junction(&real, &outside);

        let ferro_root = dir.join("ferro");
        let destination = dir.join("destination");
        let policy = LinkPolicy {
            boundary_roots: Vec::new(),
            approved_external: HashSet::new(),
            ferro_root: locate(&ferro_root),
            destination: locate(&destination),
            demo_root: None,
            launcher_roots: Vec::new(),
        };
        let err = copy_game_tree(&pinned, &destination, &quiet_progress(), &policy).unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("during the import"), "{message}");
        assert!(message.contains("refusing to continue"), "{message}");
        assert!(!destination.join("secret.txt").exists());
    }


    #[test]
    fn copy_io_errors_abort_and_roll_back_the_instance() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = temp("copy-io-rollback");
        let paths = Paths {
            root: dir.join("ferro"),
        };
        let source = dir.join("source");
        write_prism_instance(&source, "Rollback");
        std::fs::write(source.join(".minecraft/a.txt"), "a").unwrap();
        std::fs::write(source.join(".minecraft/z.txt"), "z").unwrap();
        let found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        let blocked = std::sync::Arc::new(AtomicBool::new(false));
        let progress_block = blocked.clone();
        let blocker = paths.instances().join("rollback/minecraft/z.txt");
        let progress: ProgressFn = std::sync::Arc::new(move |stage, done, _| {
            if stage == "copying" && done == 0 && !progress_block.swap(true, Ordering::SeqCst) {
                std::fs::create_dir_all(&blocker).unwrap();
            }
        });
        let err = prepare_import(&paths, &found[0], &progress).unwrap_err();
        assert!(format!("{err:#}").contains("copying z.txt"), "{err:#}");
        assert!(!paths.instances().join("rollback").exists());
    }


    #[test]
    fn capped_approved_link_measurements_are_remeasured_without_a_cap() {
        let dir = temp("remeasure-capped-link");
        let paths = Paths {
            root: dir.join("ferro"),
        };
        let source = dir.join("source");
        write_prism_instance(&source, "Measured");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("one.txt"), "12345").unwrap();
        std::fs::write(outside.join("two.txt"), "1234567").unwrap();
        junction(&source.join(".minecraft").join("docs"), &outside);

        let mut found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        found[0].external_links[0].size = 1;
        found[0].external_links[0].size_capped = true;
        let mut selected = found.remove(0);
        selected.approve_detected_external_links();
        let mut parsed = parse_candidate(&paths, &selected, true).unwrap();
        let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, u64, u64)>::new()));
        let record = events.clone();
        let progress: ProgressFn = std::sync::Arc::new(move |stage, done, total| {
            record.lock().unwrap().push((stage.into(), done, total))
        });
        remeasure_capped_approved_links(&paths, &mut parsed, &selected, &progress);
        assert_eq!(parsed.external_links[0].size, 12);
        assert!(!parsed.external_links[0].size_capped);
        assert_eq!(estimated_copy_bytes(&parsed, &selected), parsed.size + 12);
        assert!(
            events
                .lock()
                .unwrap()
                .iter()
                .any(|(stage, _, _)| stage == "measuring")
        );
    }


    #[test]
    fn import_time_curseforge_and_modrinth_boundaries_match_detection() {
        let dir = temp("boundary-validation-parity");
        let ferro = dir.join("ferro");
        let destination = dir.join("destination");
        for (source, container) in [
            (ImportSource::Curseforge, "Instances"),
            (ImportSource::Modrinth, "profiles"),
        ] {
            let boundary = dir.join(container);
            let instance_path = boundary.join("inst");
            std::fs::create_dir_all(&instance_path).unwrap();
            let sel = ImportCandidate {
                source,
                path: instance_path.clone(),
                source_root: Some(boundary.clone()),
                profile: None,
                name: "Boundary".into(),
                minecraft: String::new(),
                loader: String::new(),
                loader_version: None,
                size: 0,
                warnings: Vec::new(),
                external_links: Vec::new(),
                external_links_detected: true,
                approved_external_links: Vec::new(),
                include_external_links: false,
                error: None,
            };
            assert!(
                !test_candidate_boundary_valid(&sel, &boundary, Some(&ferro), Some(&destination)),
                "{container}"
            );
            assert!(
                test_candidate_boundary_valid(&sel, &instance_path, Some(&ferro), Some(&destination)),
                "{container}"
            );
        }
    }



    #[test]
    fn external_link_measurement_is_capped_to_a_lower_bound() {
        let dir = temp("measure-cap");
        let target = dir.join("target");
        std::fs::create_dir_all(&target).unwrap();
        for index in 0..6 {
            std::fs::write(target.join(format!("{index}.txt")), "x").unwrap();
        }
        let ctx = ScanContext::new(vec![dir.to_path_buf()], None, None);
        let measured = measure_link_target_with_limit(&locate(&target), &ctx, 3, Duration::from_secs(60));
        assert!(measured.capped);
        assert!(measured.size <= 3, "{measured:?}");
    }

    // Windows-domain policy: path keys use windows simple case folding has no meaning on a platform without these path shapes.
    #[cfg(windows)]
    #[test]
    fn path_keys_use_windows_simple_case_folding() {
        assert_eq!(path_key(Path::new(r"C:\Game")), path_key(Path::new(r"c:\game")));
        assert_eq!(path_key(Path::new(r"C:\Game")), path_key(Path::new(r"\\?\C:\GAME")));
        assert_ne!(path_key(Path::new(r"C:\ß")), path_key(Path::new(r"C:\ss")), "Unicode lowercase expansion must not fold ß to ss");
        assert_eq!(path_key(Path::new(r"\\?\UNC\Server\Share\x")), path_key(Path::new(r"\\server\share\X")));
        assert_eq!(path_key(Path::new("C:/Game/Mods")), path_key(Path::new(r"C:\GAME\MODS")));
    }

    // Windows-domain policy: path keys keep unpaired surrogates distinct has no meaning on a platform without these path shapes.
    #[cfg(windows)]
    #[test]
    fn path_keys_keep_unpaired_surrogates_distinct() {
        use std::os::windows::ffi::OsStringExt;
        let name = |unit: u16| {
            let mut wide: Vec<u16> = r"C:\Launcher\".encode_utf16().collect();
            wide.push(unit);
            PathBuf::from(std::ffi::OsString::from_wide(&wide))
        };
        assert_ne!(path_key(&name(0xD800)), path_key(&name(0xD801)));
        let root = locate_final(&name(0xD800));
        assert!(!path_within(&locate_final(&name(0xD801).join("mods")), &root));
    }

    // Windows-domain policy: volume guid paths keep their volume prefix has no meaning on a platform without these path shapes.
    #[cfg(windows)]
    #[test]
    fn volume_guid_paths_keep_their_volume_prefix() {
        let root = locate_final(Path::new(r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\"));
        assert!(is_volume_root(&root), "{}", root.key().display());
        let a = locate_final(Path::new(r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\a"));
        let b = locate_final(Path::new(r"\\?\volume{01234567-89AB-CDEF-0123-456789ABCDEF}\b"));
        assert!(same_volume(&a, &b));
        assert!(!same_volume(&a, &locate_final(Path::new(r"C:\a"))));
        assert!(is_volume_root(&locate_final(Path::new(r"\\?\C:\"))));
        assert!(is_volume_root(&locate_final(Path::new(r"\\server\share\"))));
    }

    #[test]
    fn a_junctioned_demo_fixture_root_does_not_exempt_ferro_data() {
        let dir = temp("junctioned-demo-fixture");
        let root = dir.join("demo");
        std::fs::create_dir_all(root.join("instances").join("secret")).unwrap();
        junction(&root.join("import-sources"), &root.join("instances"));
        let root = locate(&root);
        let target = locate(&root.path().join("import-sources").join("secret"));
        assert!(path_within(&target, &root.join("instances")), "the link target resolves into ferro data");
        assert_eq!(
            forbidden_target_reason(&target, Some(&root), None, Some(&root)).as_deref(),
            Some("the ferro data root")
        );
    }

    // Windows-domain policy: windows system roots are refused external targets has no meaning on a platform without these path shapes.
    #[cfg(windows)]
    #[test]
    fn windows_system_roots_are_refused_external_targets() {
        for root in system_root_paths() {
            assert!(forbidden_target_reason(&root, None, None, None).is_some(), "{}", root.path().display());
        }
    }

    #[test]
    fn unusable_import_slugs_fall_back_to_the_folder_name() {
        let dir = temp("numeric-import-slug");
        let paths = Paths {
            root: dir.join("ferro"),
        };
        let source = dir.join("ModPack");
        write_prism_instance(&source, "Сервер2");
        let (instance, _) = import_prism(&paths, &source);
        assert_eq!(instance.id, "modpack");
    }

    #[test]
    fn zip_size_validation_has_an_absolute_cap_and_copy_space_has_a_margin() {
        let gib = 1024 * 1024 * 1024;
        validate_zip_extract_size(5 * gib, 5 * gib).unwrap();
        let err = validate_zip_extract_size(33 * gib, 33 * gib).unwrap_err();
        assert!(format!("{err:#}").contains("import limit"), "{err:#}");
        let err = validate_zip_extract_size(17 * 1024 * 1024, 1).unwrap_err();
        assert!(format!("{err:#}").contains("compression bomb"), "{err:#}");

        validate_copy_free_space(100, 100 + FREE_SPACE_MARGIN_BYTES, "copying test data").unwrap();
        let err = validate_copy_free_space(100, 100 + FREE_SPACE_MARGIN_BYTES - 1, "copying test data").unwrap_err();
        assert!(format!("{err:#}").contains("free disk space"), "{err:#}");
    }

    fn store_files(paths: &Paths) -> Vec<PathBuf> {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            let Ok(read) = std::fs::read_dir(dir) else { return };
            for entry in read.flatten() {
                let path = entry.path();
                if path.is_dir() { walk(&path, out) } else { out.push(path) }
            }
        }
        let mut out = Vec::new();
        walk(&paths.root.join("store"), &mut out);
        out
    }

    fn assert_no_verbatim_prefix(warnings: &[String]) {
        assert!(warnings.iter().all(|w| !w.contains(r"\\?\")), "{warnings:?}");
    }

    #[test]
    fn junctioned_game_root_is_an_external_link_not_a_silent_copy() {
        let dir = temp("game-root-junction");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_prism_instance(&source, "Junction Root");
        std::fs::remove_dir(source.join(".minecraft")).unwrap();
        let documents = dir.join("Documents");
        std::fs::create_dir_all(&documents).unwrap();
        std::fs::write(documents.join("tax-return.pdf"), "private").unwrap();
        junction(&source.join(".minecraft"), &documents);

        let mut found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1);
        let links = &found[0].external_links;
        assert_eq!(links.len(), 1, "{links:?}");
        assert_eq!(links[0].path, ".minecraft");
        assert!(test_same_path(&links[0].target, &documents), "{links:?}");
        assert!(!links[0].refused);
        assert_eq!(links[0].size, 7);
        assert_eq!(found[0].size, 0, "the external root is not part of the default total");

        let (instance, warnings) = prepare_import(&paths, &found[0], &quiet_progress()).unwrap();
        assert!(!instance.game_dir().join("tax-return.pdf").exists());
        assert!(warnings.iter().any(|w| w.contains(".minecraft links to") && w.contains("settings only")), "{warnings:?}");
        assert_no_verbatim_prefix(&warnings);

        let mut approved = found.remove(0);
        approved.approve_detected_external_links();
        let (instance, _) = prepare_import(&paths, &approved, &quiet_progress()).unwrap();
        assert_eq!(std::fs::read_to_string(instance.game_dir().join("tax-return.pdf")).unwrap(), "private");
    }

    #[test]
    fn junctioned_game_root_inside_the_launcher_is_refused_even_with_approval() {
        let dir = temp("game-root-junction-inside-launcher");
        let paths = Paths { root: dir.join("ferro") };
        let prism = dir.join("prism");
        std::fs::create_dir_all(prism.join("instances")).unwrap();
        std::fs::write(prism.join("prismlauncher.cfg"), "").unwrap();
        let instance_dir = prism.join("instances").join("Inside Link");
        write_prism_instance(&instance_dir, "Inside Link");
        std::fs::remove_dir(instance_dir.join(".minecraft")).unwrap();
        let shared = prism.join("shared-game");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(shared.join("options.txt"), "options").unwrap();
        junction(&instance_dir.join(".minecraft"), &shared);

        let mut found = detect(std::slice::from_ref(&prism), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].external_links.len(), 1, "{:?}", found[0].external_links);
        assert_eq!(found[0].external_links[0].path, ".minecraft");
        assert!(found[0].external_links[0].refused, "{:?}", found[0].external_links[0]);

        let (instance, warnings) = prepare_import(&paths, &found[0], &quiet_progress()).unwrap();
        assert!(!instance.game_dir().join("options.txt").exists());
        assert!(warnings.iter().any(|w| w.contains("settings only")), "{warnings:?}");

        let mut approved = found.remove(0);
        approved.include_external_links = true;
        approved.approved_external_links = approved.external_links.iter().cloned().map(|mut link| {
            link.refused = false;
            link
        }).collect();
        let (instance, warnings) = prepare_import(&paths, &approved, &quiet_progress()).unwrap();
        assert!(!instance.game_dir().join("options.txt").exists());
        assert!(warnings.iter().any(|w| w.contains("settings only") && w.contains("launcher application data root")), "{warnings:?}");
    }

    #[test]
    fn game_root_swapped_for_a_junction_after_detection_fails_the_import() {
        let dir = temp("game-root-swap");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_prism_instance(&source, "Swapped Root");
        std::fs::write(source.join(".minecraft/options.txt"), "options").unwrap();
        let documents = dir.join("Documents");
        std::fs::create_dir_all(&documents).unwrap();
        std::fs::write(documents.join("tax-return.pdf"), "private").unwrap();

        let found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        assert!(found[0].external_links.is_empty());
        std::fs::remove_dir_all(source.join(".minecraft")).unwrap();
        junction(&source.join(".minecraft"), &documents);

        let err = prepare_import(&paths, &found[0], &quiet_progress()).unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("changed since detection"), "{message}");
        assert!(!message.contains(r"\\?\"), "{message}");
        assert!(!paths.instances().join("swapped-root").exists(), "the failed import must be rolled back");

        // Approving the (empty) detected link set doesn't help: the root must match an approved link exactly.
        let mut approved = found[0].clone();
        approved.approve_detected_external_links();
        assert!(prepare_import(&paths, &approved, &quiet_progress()).is_err());
    }

    #[test]
    fn junctioned_instance_folder_never_defines_the_boundary() {
        let dir = temp("instance-folder-junction");
        let paths = Paths { root: dir.join("ferro") };
        let prism = dir.join("prism");
        std::fs::create_dir_all(prism.join("instances")).unwrap();
        std::fs::write(prism.join("prismlauncher.cfg"), "").unwrap();
        // A fake user profile that happens to contain instance metadata.
        let profile = dir.join("Users").join("someone");
        write_prism_instance(&profile, "Profile");
        std::fs::create_dir_all(profile.join(".minecraft/Documents")).unwrap();
        std::fs::write(profile.join(".minecraft/Documents/tax-return.pdf"), "private").unwrap();
        let linked = prism.join("instances").join("Linked");
        junction(&linked, &profile);

        for scan_path in [prism.clone(), linked.clone()] {
            let found = detect(std::slice::from_ref(&scan_path), None, &paths.root).unwrap();
            assert_eq!(found.len(), 1, "{scan_path:?}");
            let links = &found[0].external_links;
            assert_eq!(links.len(), 1, "{scan_path:?}: {links:?}");
            assert_eq!(links[0].path, ".minecraft");
            assert!(test_same_path(&links[0].target, profile.join(".minecraft")), "{links:?}");
            let (instance, warnings) = prepare_import(&paths, &found[0], &quiet_progress()).unwrap();
            assert!(!instance.game_dir().join("Documents/tax-return.pdf").exists(), "{scan_path:?}");
            assert!(warnings.iter().any(|w| w.contains("settings only")), "{warnings:?}");
        }

        let ctx = ScanContext::new(vec![linked.clone()], None, None);
        assert!(ctx.boundary_roots.is_empty(), "{:?}", ctx.boundary_roots);
    }

    // Windows-domain policy: the unix variant (`game_root_symlink_to_the_filesystem_root_is_refused`) covers `/`.
    #[cfg(windows)]
    #[test]
    fn game_root_junction_to_a_drive_root_is_refused() {
        let dir = temp("game-root-drive");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_prism_instance(&source, "Drive Root");
        std::fs::remove_dir(source.join(".minecraft")).unwrap();
        junction(&source.join(".minecraft"), Path::new("C:\\"));

        let mut found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        let links = &found[0].external_links;
        assert_eq!(links.len(), 1, "{links:?}");
        assert!(links[0].refused);
        assert_eq!(links[0].size, 0);
        let mut selected = found.remove(0);
        selected.approve_detected_external_links();
        let (instance, warnings) = prepare_import(&paths, &selected, &quiet_progress()).unwrap();
        assert!(std::fs::read_dir(instance.game_dir()).map_or(true, |mut r| r.next().is_none()), "nothing may be copied from the drive root");
        assert!(warnings.iter().any(|w| w.contains("drive or share root") && w.contains("settings only")), "{warnings:?}");
        assert_no_verbatim_prefix(&warnings);
    }

    #[test]
    fn failed_import_removes_the_store_files_it_created() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = temp("store-cleanup");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_prism_instance(&source, "Store Cleanup");
        std::fs::create_dir_all(source.join(".minecraft/mods")).unwrap();
        write_zip(&source.join(".minecraft/mods/a.jar"), &[("fabric.mod.json", br#"{"id":"a"}"#)]);
        write_zip(&source.join(".minecraft/mods/b.jar"), &[("fabric.mod.json", br#"{"id":"b"}"#)]);
        // A store file that existed before the import must survive.
        let kept = paths.root.join("store").join("kept.bin");
        std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
        std::fs::write(&kept, "kept").unwrap();

        let found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        let blocked = std::sync::Arc::new(AtomicBool::new(false));
        let flag = blocked.clone();
        let blocker = paths.instances().join("store-cleanup/minecraft/mods/b.jar");
        let progress: ProgressFn = std::sync::Arc::new(move |stage, done, total| {
            if stage == "copying" && done == total && !flag.swap(true, Ordering::SeqCst) {
                std::fs::create_dir_all(blocker.join("x")).unwrap();
            }
        });
        let err = prepare_import(&paths, &found[0], &progress).unwrap_err();
        assert!(format!("{err:#}").contains("b.jar"), "{err:#}");
        assert!(!paths.instances().join("store-cleanup").exists());
        assert_eq!(store_files(&paths), vec![kept]);
    }

    #[test]
    fn rollback_retries_then_deletes_in_place_and_names_leftovers() {
        let dir = temp("rollback-retry");
        let trash = dir.join(".trash");
        let partial = dir.join("partial");
        std::fs::create_dir_all(partial.join("sub")).unwrap();
        std::fs::write(partial.join("sub/held.txt"), "x").unwrap();
        // The obstruction is platform-shaped but blocks the same two operations (renaming the folder aside and
        // deleting it in place): Windows holds a file inside open with no sharing at all; POSIX has no share
        // modes, so the folder itself is marked user-immutable instead.
        #[cfg(windows)]
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().read(true).share_mode(0).open(partial.join("sub/held.txt")).unwrap()
        };
        #[cfg(unix)]
        let held = crate::testutil::HeldFile::hold(&partial);
        let err = rollback_dir(&trash, "partial", &partial, 2, Duration::from_millis(10)).unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains(&display_path(&partial)) && message.contains("delete that folder manually"), "{message}");
        drop(held);
        rollback_dir(&trash, "partial", &partial, 2, Duration::from_millis(10)).unwrap();
        assert!(!partial.exists());
        rollback_dir(&trash, "partial", &partial, 2, Duration::from_millis(10)).unwrap();
    }

    // Windows flavor of the running-instance test: the friendly "close it" error keys on
    // ERROR_SHARING_VIOLATION surfacing mid-copy. unix never produces sharing violations, so its variant
    // (further down) exercises the `session.lock` POSIX-lock probe instead; both expect the same message.
    #[cfg(windows)]
    #[test]
    fn importing_a_running_instance_says_to_close_it() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp("running-instance");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_prism_instance(&source, "Running");
        std::fs::create_dir_all(source.join(".minecraft/saves/World")).unwrap();
        std::fs::write(source.join(".minecraft/saves/World/session.lock"), "lock").unwrap();
        let found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        let held = std::fs::OpenOptions::new().read(true).write(true).share_mode(0).open(source.join(".minecraft/saves/World/session.lock")).unwrap();
        let err = prepare_import(&paths, &found[0], &quiet_progress()).unwrap_err();
        drop(held);
        let message = format!("{err:#}");
        assert!(message.contains("close Prism Launcher and the instance \"Running\""), "{message}");
        assert!(message.contains("try again"), "{message}");
        assert!(!paths.instances().join("running").exists());
    }

    // Windows-domain policy: user facing paths hide the verbatim prefix has no meaning on a platform without these path shapes.
    #[cfg(windows)]
    #[test]
    fn user_facing_paths_hide_the_verbatim_prefix() {
        assert_eq!(display_path(Path::new(r"\\?\C:\Games\mc")), r"C:\Games\mc");
        assert_eq!(display_path(Path::new(r"\\?\UNC\server\share\mc")), r"\\server\share\mc");
        assert_eq!(display_path(Path::new(r"D:\plain")), r"D:\plain");
        assert_eq!(display_path(Path::new(r"D:\mixed/separators\mc")), r"D:\mixed\separators\mc");
    }

    // -------------------------------------------------------------------------------------------------------
    // unix variants of the Windows-domain policy tests above (port stream 7)

    #[cfg(unix)]
    #[test]
    fn path_keys_use_normalization_aware_case_folding() {
        // Same name, different case: one key, because APFS is case-insensitive (and the key must stay correct
        // even on case-sensitive volumes, where folding only ever merges names the user means as the same
        // launcher data — never files both present at once, since the scan resolves what is really there).
        assert_eq!(path_key(Path::new("/Game/Mods")), path_key(Path::new("/game/mods")));
        // NFC vs NFD spellings of the same name are the same file on APFS.
        let nfc = "/tmp/\u{00fc}nion"; // ü as U+00FC
        let nfd = "/tmp/u\u{0308}nion"; // ü as u + combining diaeresis
        assert_eq!(path_key(Path::new(nfc)), path_key(Path::new(nfd)));
        // Simple-case-fold shape: ß must not expand to ss.
        assert_ne!(path_key(Path::new("/ß")), path_key(Path::new("/ss")));
        // Distinct names keep distinct keys.
        assert_ne!(path_key(Path::new("/a.jar")), path_key(Path::new("/b.jar")));
    }

    #[cfg(unix)]
    #[test]
    fn path_keys_keep_invalid_utf8_names_distinct() {
        use std::os::unix::ffi::OsStringExt;
        let name = |byte: u8| {
            let mut bytes = b"/x/".to_vec();
            bytes.extend_from_slice(&[0xff, byte]);
            PathBuf::from(std::ffi::OsString::from_vec(bytes))
        };
        // Two names differing only in the invalid byte must not collapse to one lossy key.
        assert_ne!(path_key(&name(1)), path_key(&name(2)));
        // The valid spans around the invalid byte still fold case.
        let lower = PathBuf::from(std::ffi::OsString::from_vec(b"/x/\xffabc".to_vec()));
        let upper = PathBuf::from(std::ffi::OsString::from_vec(b"/x/\xffABC".to_vec()));
        assert_eq!(path_key(&lower), path_key(&upper));
    }

    #[cfg(unix)]
    #[test]
    fn filesystem_root_links_are_refused_even_with_opt_in() {
        let dir = temp("fs-root-link");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_prism_instance(&source, "Root Link");
        junction(&source.join(".minecraft").join("root"), Path::new("/"));
        let mut found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1);
        assert!(found[0].external_links.iter().any(|l| l.refused), "{:?}", found[0].external_links);
        let mut selected = found.remove(0);
        selected.approve_detected_external_links();
        let (instance, warnings) = prepare_import(&paths, &selected, &quiet_progress()).unwrap();
        assert!(!instance.game_dir().join("root").exists());
        assert!(warnings.iter().any(|w| w.contains("refusing to follow") && w.contains("filesystem root")), "{warnings:?}");
    }

    #[cfg(unix)]
    #[test]
    fn game_root_symlink_to_the_filesystem_root_is_refused() {
        let dir = temp("game-root-fs");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_prism_instance(&source, "Filesystem Root");
        std::fs::remove_dir(source.join(".minecraft")).unwrap();
        junction(&source.join(".minecraft"), Path::new("/"));

        let mut found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        let links = &found[0].external_links;
        assert_eq!(links.len(), 1, "{links:?}");
        assert!(links[0].refused);
        assert_eq!(links[0].size, 0);
        let mut selected = found.remove(0);
        selected.approve_detected_external_links();
        let (instance, warnings) = prepare_import(&paths, &selected, &quiet_progress()).unwrap();
        assert!(std::fs::read_dir(instance.game_dir()).map_or(true, |mut r| r.next().is_none()), "nothing may be copied from the filesystem root");
        assert!(warnings.iter().any(|w| w.contains("filesystem root") && w.contains("settings only")), "{warnings:?}");
    }

    #[cfg(unix)]
    #[test]
    fn unix_system_and_user_roots_are_refused_external_targets() {
        for root in system_root_paths() {
            assert!(forbidden_target_reason(&root, None, None, None).is_some(), "{}", root.path().display());
        }
        assert_eq!(
            forbidden_target_reason(&locate(Path::new("/")), None, None, None).as_deref(),
            Some("the filesystem root")
        );
        assert_eq!(
            forbidden_target_reason(&locate(Path::new("/Users")), None, None, None).as_deref(),
            Some("the shared Users directory")
        );
        assert!(test_forbidden_boundary(Path::new("/"), None, None));
        assert!(test_forbidden_boundary(Path::new("/Users"), None, None));
        // Not forbidden: ordinary user folders and *descendants* of the sensitive roots.
        let dir = temp("unix-roots-ordinary");
        assert!(!test_forbidden_boundary(dir.join("ordinary"), None, None));
    }

    #[cfg(unix)]
    #[test]
    fn volume_keys_follow_the_filesystem_device() {
        // Everything under one mount shares a key; the key is shaped from st_dev, not a constant, so a second
        // filesystem would differ. `/` always exists, which exercises the fallback-free path.
        let root_key = volume_key(&locate(Path::new("/")));
        assert!(root_key.starts_with("dev:"), "{root_key}");
        assert_ne!(root_key, "dev:?");
        let tmp = temp("volume-key");
        assert_eq!(volume_key(&locate(tmp.as_ref())), volume_key(&locate(&tmp.join("sub/dir"))),
            "a not-yet-existing tail resolves to its deepest existing ancestor's device");
        assert_eq!(volume_key(&locate(Path::new("/"))), volume_key(&locate(Path::new("/System"))),
            "the boot volume root and /System share a device on every supported macOS layout");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn os_aliases_are_spelling_not_indirection() {
        // macOS ships /var -> /private/var. A scan root spelled through the alias must scan as a plain
        // directory: no external links, no reparse boundary. This is what makes the plain `$TMPDIR` spelling
        // (`/var/folders/…`) behave like the canonical one.
        if !is_os_alias(Path::new("/var")) {
            return; // not macOS-like: the test's premise doesn't hold
        }
        let uncanonical = std::env::temp_dir();
        assert!(uncanonical.starts_with("/var/") || !uncanonical.starts_with("/private/"), "test premise: $TMPDIR is alias-spelled, got {uncanonical:?}");
        let dir = uncanonical.join(format!("ferro-alias-test-{}", uuid::Uuid::new_v4().simple()));
        let source = dir.join("source");
        write_prism_instance(&source, "Aliased");
        std::fs::write(source.join(".minecraft/options.txt"), "fov:80\n").unwrap();
        let paths = Paths { root: dir.join("ferro") };

        let found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        assert_eq!(found.len(), 1);
        assert!(found[0].external_links.is_empty(), "alias spellings are not links: {:?}", found[0].external_links);
        assert!(!uses_reparse_path(&source.join(".minecraft"), &locate(&source.join(".minecraft"))),
            "an ordinary alias-spelled game root must not count as a reparse path");
        // A user symlink inside that tree still counts as indirection.
        junction(&source.join(".minecraft").join("linked"), &dir.join("elsewhere"));
        assert!(uses_reparse_path(&source.join(".minecraft").join("linked"), &locate(&dir.join("elsewhere"))),
            "user symlinks are still reparse points");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// unix variant: the game (or anything using java-style POSIX byte-range locking) holding
    /// `session.lock` refuses the import with the same friendly message Windows' sharing violation produces.
    /// The lock is held by a spawned copy of this test binary because POSIX locks are per-process: a lock
    /// taken by this process would not conflict with its own probe.
    #[cfg(unix)]
    #[test]
    fn importing_a_running_instance_says_to_close_it() {
        let dir = temp("running-instance-unix");
        let paths = Paths { root: dir.join("ferro") };
        let source = dir.join("source");
        write_prism_instance(&source, "Running");
        let lock_file = source.join(".minecraft/saves/World/session.lock");
        std::fs::create_dir_all(lock_file.parent().unwrap()).unwrap();
        std::fs::write(&lock_file, "lock").unwrap();
        let ready = dir.join("lock-ready");
        let mut holder = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["launcher_import::tests::posix_session_lock_holder", "--ignored", "--nocapture"])
            .env("FERRO_SESSION_LOCK", &lock_file)
            .env("FERRO_SESSION_LOCK_READY", &ready)
            .spawn()
            .expect("spawn the lock holder copy of the test binary");
        for _ in 0..100 {
            if ready.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(ready.exists(), "the lock holder never signalled readiness");

        // Sanity: the probe itself sees the held lock, and not the absence of one.
        assert!(posix_file_locked(&lock_file));
        let found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        let err = prepare_import(&paths, &found[0], &quiet_progress()).unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("close Prism Launcher and the instance \"Running\""), "{message}");
        assert!(message.contains("try again"), "{message}");
        assert!(!paths.instances().join("running").exists());
        holder.kill().unwrap();
        let _ = holder.wait();

        // Once the game exits the same import succeeds.
        assert!(!posix_file_locked(&lock_file));
        let found = detect(std::slice::from_ref(&source), None, &paths.root).unwrap();
        let (instance, _) = prepare_import(&paths, &found[0], &quiet_progress()).unwrap();
        assert_eq!(std::fs::read_to_string(instance.game_dir().join("saves/World/session.lock")).unwrap(), "lock");
    }

    /// Helper entry point for the running-instance test: takes a POSIX byte-range write lock on
    /// `FERRO_SESSION_LOCK` the way java's `FileChannel.lock()` does, signals readiness, then sleeps.
    #[cfg(unix)]
    #[test]
    #[ignore = "lock-holder child; only runs as a spawned subprocess"]
    #[allow(clippy::unnecessary_cast)] // see posix_file_locked: the i16 cast is required on some unices
    fn posix_session_lock_holder() {
        use std::os::unix::io::AsRawFd;
        let (Some(path), Some(ready)) = (std::env::var_os("FERRO_SESSION_LOCK"), std::env::var_os("FERRO_SESSION_LOCK_READY")) else { return };
        let file = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        let mut fl: libc::flock = unsafe { std::mem::zeroed() };
        fl.l_type = libc::F_WRLCK as i16;
        fl.l_whence = libc::SEEK_SET as i16;
        assert_eq!(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &fl) }, 0, "the holder must acquire the lock");
        std::fs::write(&ready, "").unwrap();
        std::thread::sleep(Duration::from_secs(60));
    }
}
