//! In-app launcher updates: release checks on a Stable or Nightly channel, background download and staging of the
//! release zip next to the install, and an in-place swap that only renames files.
//!
//! The swap renames every payload file the running launcher uses (`ferro-ui.exe`, `ferro.dll`, `ferro.exe`, ...)
//! to `<name>.old-<stamp>` and moves the staged files into place. Windows allows renaming a running exe or loaded
//! DLL on the same volume, so this takes milliseconds. A journal (`.ferro-update/swap.json`) records the plan before
//! anything moves, so a failed rename, a new version that doesn't start, or a crash mid-swap can all be rolled
//! back. The old files are deleted only after the new version confirms it drew its first frame.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const RELEASES_URL: &str = "https://git.cafe/api/repos/squidllee/ferro/releases?limit=50";
pub const RELEASES_PAGE_URL: &str = "https://git.cafe/squidllee/ferro/releases";
/// Testing hook: another releases endpoint (same JSON shape). Downloads from `http://127.0.0.1` are then allowed.
pub const RELEASES_URL_ENV: &str = "FERRO_UPDATE_URL";
/// Folder inside the install that holds downloads, the staged payload and the swap journal.
pub const UPDATE_DIR: &str = ".ferro-update";
/// Files every release payload must contain at its root.
pub const REQUIRED_FILES: [&str; 3] = ["ferro-ui.exe", "ferro.dll", "ferro.exe"];
const INSTALL_MANIFEST: &str = ".ferro-install.json";
const UNINSTALL_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Ferro";
const DOWNLOAD_HOSTS: &[&str] = &["github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com", "git.cafe"];
const MAX_PAYLOAD_BYTES: u64 = 512 * 1024 * 1024;
const MAX_PAYLOAD_ENTRIES: usize = 2000;

// Environment handed to the relaunched process.
pub const ENV_HANDOFF: &str = "FERRO_UPDATE_HANDOFF";
pub const ENV_STATE: &str = "FERRO_UPDATE_STATE";
pub const ENV_PARENT: &str = "FERRO_UPDATE_PARENT";
pub const ENV_FROM: &str = "FERRO_UPDATE_FROM";

// ---------------------------------------------------------------------------------------------------------------
// Versions

/// A semantic version with prerelease ordering (`0.1.1-nightly.20261208.2 < 0.1.1`). Build metadata is ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<Ident>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ident {
    Num(u64),
    Alpha(String),
}

impl Ord for Ident {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Ident::Num(a), Ident::Num(b)) => a.cmp(b),
            (Ident::Num(_), Ident::Alpha(_)) => Ordering::Less,
            (Ident::Alpha(_), Ident::Num(_)) => Ordering::Greater,
            (Ident::Alpha(a), Ident::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for Ident {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Version {
    /// Parses `v1.2.3`, `1.2.3-nightly.20261208.1` or `1.2.3+build`. Anything else is `None`, never a guess.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().trim_start_matches(['v', 'V']);
        let text = text.split('+').next()?;
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (text, None),
        };
        let mut parts = core.split('.');
        let mut number = || -> Option<u64> {
            let part = parts.next()?;
            (!part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())).then(|| part.parse().ok()).flatten()
        };
        let (major, minor, patch) = (number()?, number()?, number()?);
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre {
            None => Vec::new(),
            Some(pre) => pre
                .split('.')
                .map(|id| {
                    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                        None
                    } else if id.bytes().all(|b| b.is_ascii_digit()) {
                        id.parse().ok().map(Ident::Num)
                    } else {
                        Some(Ident::Alpha(id.to_string()))
                    }
                })
                .collect::<Option<Vec<_>>>()?,
        };
        Some(Self { major, minor, patch, pre })
    }

    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)).then_with(|| {
            match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            }
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        for (i, id) in self.pre.iter().enumerate() {
            f.write_str(if i == 0 { "-" } else { "." })?;
            match id {
                Ident::Num(n) => write!(f, "{n}")?,
                Ident::Alpha(s) => f.write_str(s)?,
            }
        }
        Ok(())
    }
}

/// Numeric comparison kept for callers that only have tag strings; unparsable versions are never newer.
pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    matches!((Version::parse(candidate), Version::parse(current)), (Some(a), Some(b)) if a > b)
}

// ---------------------------------------------------------------------------------------------------------------
// Channels and releases

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    Stable,
    Nightly,
}

impl Channel {
    /// A nightly build follows nightlies unless the user picks otherwise; a stable build follows stable releases.
    pub fn default_for(current: &str) -> Self {
        match Version::parse(current) {
            Some(v) if v.is_prerelease() => Channel::Nightly,
            _ => Channel::Stable,
        }
    }

    pub fn check_interval(self) -> Duration {
        match self {
            Channel::Stable => Duration::from_secs(24 * 60 * 60),
            Channel::Nightly => Duration::from_secs(60 * 60),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Channel::Stable => "stable",
            Channel::Nightly => "nightly",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub tag: String,
    pub version: String,
    pub prerelease: bool,
    pub assets: Vec<Asset>,
}

impl Release {
    pub fn parsed(&self) -> Option<Version> {
        Version::parse(&self.version)
    }

    pub fn zip_name(&self) -> String {
        format!("ferro-{}-windows-x64.zip", self.version)
    }

    pub fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| a.name.eq_ignore_ascii_case(name))
    }

    /// The zip and its checksum list; a release without both can only be linked, never installed.
    pub fn installable(&self) -> Option<(&Asset, &Asset)> {
        Some((self.asset(&self.zip_name())?, self.asset("SHA256SUMS")?))
    }

    pub fn page_url(&self) -> String {
        format!("{RELEASES_PAGE_URL}/tag/{}", self.tag)
    }
}

#[derive(Deserialize)]
struct ReleaseList {
    items: Vec<RawRelease>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRelease {
    tag_name: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    assets: Vec<RawAsset>,
    #[serde(default)]
    github_assets: Vec<RawAsset>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAsset {
    #[serde(default)]
    name: String,
    #[serde(default, alias = "browserDownloadUrl")]
    download_url: Option<String>,
    #[serde(default)]
    size: Option<u64>,
}

/// Parses GitCafe's release list. GitCafe-hosted assets win over the GitHub mirror's copies of the same name.
pub fn parse_releases(json: &str) -> Result<Vec<Release>> {
    let list: ReleaseList = serde_json::from_str(json).context("parsing the release list")?;
    Ok(list
        .items
        .into_iter()
        .filter(|r| !r.draft)
        .filter_map(|r| {
            let version = Version::parse(&r.tag_name)?.to_string();
            let mut assets: Vec<Asset> = Vec::new();
            for a in r.assets.into_iter().chain(r.github_assets) {
                let Some(url) = a.download_url.filter(|u| !u.is_empty()) else { continue };
                if a.name.is_empty() || assets.iter().any(|b| b.name.eq_ignore_ascii_case(&a.name)) {
                    continue;
                }
                assets.push(Asset { name: a.name, url, size: a.size });
            }
            Some(Release { tag: r.tag_name, version, prerelease: r.prerelease, assets })
        })
        .collect())
}

/// The newest release newer than `current` on `channel`. Nightly also offers newer stable releases.
pub fn pick<'a>(releases: &'a [Release], channel: Channel, current: &str) -> Option<&'a Release> {
    let current = Version::parse(current)?;
    releases
        .iter()
        .filter_map(|r| Some((r.parsed()?, r)))
        .filter(|(v, r)| channel == Channel::Nightly || (!r.prerelease && !v.is_prerelease()))
        .filter(|(v, _)| *v > current)
        .max_by(|(a, _), (b, _)| a.cmp(b))
        .map(|(_, r)| r)
}

pub fn releases_url() -> (String, bool) {
    match std::env::var(RELEASES_URL_ENV) {
        Ok(url) if !url.is_empty() => (url, true),
        _ => (RELEASES_URL.to_string(), false),
    }
}

/// Release assets come only from GitCafe and GitHub over HTTPS (or a local test server when the endpoint is overridden).
pub fn allowed_download(url: &str, test_override: bool) -> bool {
    if test_override && (url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:")) {
        return true;
    }
    url.strip_prefix("https://")
        .and_then(|rest| rest.split(['/', '?']).next())
        .is_some_and(|host| DOWNLOAD_HOSTS.contains(&host))
}

pub async fn fetch_releases(http: &reqwest::Client, url: &str) -> Result<Vec<Release>> {
    let response = http.get(url).header("accept", "application/json").send().await?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(Vec::new());
    }
    let text = response.error_for_status()?.text().await?;
    parse_releases(&text)
}

/// `SHA256SUMS` lines: `<hex>  <name>` (or `<hex> *<name>` in binary mode).
pub fn parse_sums(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let (hash, name) = line.trim().split_once(char::is_whitespace)?;
            let name = name.trim_start().trim_start_matches('*').trim();
            (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) && !name.is_empty()).then(|| (name.to_string(), hash.to_ascii_lowercase()))
        })
        .collect()
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Fails closed: a zip that isn't listed, or whose hash differs, is deleted and refused.
pub fn verify_sha256(zip: &Path, name: &str, sums: &str) -> Result<()> {
    let sums = parse_sums(sums);
    let expected = sums.get(name).ok_or_else(|| anyhow!("SHA256SUMS doesn't list {name}"))?;
    let actual = sha256_file(zip)?;
    if &actual != expected {
        let _ = std::fs::remove_file(zip);
        bail!("{name} doesn't match SHA256SUMS (expected {expected}, got {actual}); the download was discarded");
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// The install being updated

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallKind {
    /// Installed by `ferro-setup.exe`: has `.ferro-install.json` and maybe the HKCU uninstall entry.
    Installer,
    /// The portable zip extracted somewhere.
    Portable,
    /// The fake install inside a demo data root.
    Demo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Install {
    pub dir: PathBuf,
    pub kind: InstallKind,
}

impl Install {
    pub fn update_dir(&self) -> PathBuf {
        self.dir.join(UPDATE_DIR)
    }
    fn ready_dir(&self) -> PathBuf {
        self.update_dir().join("ready")
    }
    fn journal_path(&self) -> PathBuf {
        self.update_dir().join("swap.json")
    }

    /// Version recorded by the install itself (demo installs only; real ones are the running binary).
    pub fn recorded_version(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.dir.join(INSTALL_MANIFEST)).ok()?;
        let value: serde_json::Value = serde_json::from_str(&text).ok()?;
        value.get("version")?.as_str().map(str::to_string)
    }
}

/// Where the running binaries live, if that folder may update itself. A build inside a Cargo workspace (anything
/// run from `target/`) never may, and neither may a folder that isn't a ferro install.
pub fn detect_install(exe_dir: &Path) -> std::result::Result<Install, String> {
    if exe_dir.ancestors().any(|dir| dir.join("Cargo.toml").is_file()) {
        return Err("This is a development build, so it never updates itself.".into());
    }
    if let Some(missing) = REQUIRED_FILES.iter().find(|f| !exe_dir.join(f).is_file()) {
        return Err(format!("{} has no {missing}, so it can't be updated in place.", exe_dir.display()));
    }
    let kind = if exe_dir.join(INSTALL_MANIFEST).is_file() {
        InstallKind::Installer
    } else if exe_dir.join("README.txt").is_file() {
        InstallKind::Portable
    } else {
        return Err(format!("{} doesn't look like a ferro install or portable zip.", exe_dir.display()));
    };
    Ok(Install { dir: exe_dir.to_path_buf(), kind })
}

// ---------------------------------------------------------------------------------------------------------------
// Staging

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Staged {
    pub version: String,
    /// Payload files relative to the staged folder, `/`-separated.
    pub files: Vec<String>,
    pub sha256: String,
}

fn rel_path(rel: &str) -> PathBuf {
    rel.split('/').collect()
}

/// The staged update waiting in `.ferro-update/ready`, if it is complete.
pub fn staged(install: &Install) -> Option<Staged> {
    let staged: Staged = crate::meta::read_json(&install.ready_dir().join("staged.json")).ok()?;
    staged.files.iter().all(|f| install.ready_dir().join(rel_path(f)).is_file()).then_some(staged)
}

pub fn discard_staged(install: &Install) {
    let _ = std::fs::remove_dir_all(install.ready_dir());
}

/// Runs the staged binaries once, in place: `ferro.exe --version` and `ferro-ui.exe --update-probe <version>` (loads
/// the staged ferro.dll, checks its version, exits without a window). This proves the download runs before it is
/// offered, and it moves the on-access virus scan of the new files (seconds on a cold file) from the Restart click to
/// the background download; a file stays scanned when the swap later renames it.
pub fn probe_staged(install: &Install, version: &str) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let dir = install.ready_dir();
    let out = std::process::Command::new(dir.join("ferro.exe"))
        .arg("--version")
        .current_dir(&dir)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("running the downloaded ferro.exe")?;
    let text = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || text.split_whitespace().last() != Some(version) {
        bail!("the downloaded ferro.exe reported {:?} instead of {version}", text.trim());
    }
    let mut child = std::process::Command::new(dir.join("ferro-ui.exe"))
        .args(["--update-probe", version])
        .current_dir(&dir)
        .env_remove(ENV_HANDOFF)
        .env_remove(ENV_STATE)
        .spawn()
        .context("running the downloaded ferro-ui.exe")?;
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                bail!("the downloaded ferro-ui.exe failed its start check ({status})");
            }
            return Ok(());
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("the downloaded ferro-ui.exe did not finish its start check");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A zip entry name that stays inside the payload folder; `None` for anything absolute, `..`, drive-relative or
/// otherwise odd.
pub fn safe_entry(name: &str) -> Option<String> {
    let name = name.replace('\\', "/");
    if name.starts_with('/') || name.contains(':') || name.contains('\0') {
        return None;
    }
    let mut parts = Vec::new();
    for part in name.split('/') {
        match part {
            "" | "." => continue,
            ".." => return None,
            p if p.ends_with('.') || p.ends_with(' ') => return None,
            p => parts.push(p),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Extracts a verified release zip into `.ferro-update/staging-*`, checks it, and renames it to `ready` only when
/// complete. Installer installs also get a regenerated `.ferro-install.json` so the swap updates it with the rest.
pub fn stage_zip(install: &Install, zip_path: &Path, version: &str, sha256: &str) -> Result<Staged> {
    let update = install.update_dir();
    std::fs::create_dir_all(&update)?;
    let staging = update.join(format!("staging-{}", uuid::Uuid::new_v4().simple()));
    let result = (|| -> Result<Staged> {
        let mut zip = zip::ZipArchive::new(std::fs::File::open(zip_path)?).context("reading the update zip")?;
        if zip.len() > MAX_PAYLOAD_ENTRIES {
            bail!("the update zip has {} entries; refusing it", zip.len());
        }
        let mut files = BTreeSet::new();
        let mut total = 0u64;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i)?;
            let raw = entry.name()?.into_owned();
            if entry.is_dir() {
                continue;
            }
            if entry.is_symlink() {
                bail!("the update zip has a link entry ({raw}); refusing it");
            }
            let rel = safe_entry(&raw).ok_or_else(|| anyhow!("the update zip has an unsafe path: {raw}"))?;
            if rel.eq_ignore_ascii_case(INSTALL_MANIFEST) || rel.to_ascii_lowercase().starts_with(&format!("{UPDATE_DIR}/")) || rel.contains(".old-") {
                bail!("the update zip has a reserved path: {raw}");
            }
            if !files.insert(rel.clone()) {
                bail!("the update zip lists {rel} twice");
            }
            total += entry.size();
            if total > MAX_PAYLOAD_BYTES {
                bail!("the update zip is larger than {} MB unpacked", MAX_PAYLOAD_BYTES >> 20);
            }
            let out = staging.join(rel_path(&rel));
            std::fs::create_dir_all(out.parent().expect("joined path has a parent"))?;
            let mut file = std::fs::File::create(&out)?;
            let copied = std::io::copy(&mut (&mut entry).take(MAX_PAYLOAD_BYTES), &mut file)?;
            if copied != entry.size() {
                bail!("{rel} in the update zip is truncated");
            }
            file.sync_all()?;
        }
        for required in REQUIRED_FILES {
            if !files.contains(required) {
                bail!("the update zip has no {required}");
            }
        }
        if install.kind == InstallKind::Installer || install.kind == InstallKind::Demo {
            let manifest = installer_manifest(install, version, &files)?;
            std::fs::write(staging.join(INSTALL_MANIFEST), manifest)?;
            files.insert(INSTALL_MANIFEST.to_string());
        }
        let staged = Staged { version: version.to_string(), files: files.into_iter().collect(), sha256: sha256.to_string() };
        crate::meta::write_json(&staging.join("staged.json"), &staged)?;
        Ok(staged)
    })();
    match result {
        Ok(staged) => {
            let ready = install.ready_dir();
            let _ = std::fs::remove_dir_all(&ready);
            std::fs::rename(&staging, &ready).context("moving the staged update into place")?;
            Ok(staged)
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            Err(e)
        }
    }
}

/// The installer's manifest for the new version: every new payload file plus files setup itself owns
/// (`uninstall.exe`) that are still present.
fn installer_manifest(install: &Install, version: &str, payload: &BTreeSet<String>) -> Result<String> {
    let mut files: BTreeSet<String> = payload.clone();
    if let Ok(text) = std::fs::read_to_string(install.dir.join(INSTALL_MANIFEST))
        && let Ok(old) = serde_json::from_str::<serde_json::Value>(&text)
    {
        for f in old.get("files").and_then(|f| f.as_array()).into_iter().flatten().filter_map(|f| f.as_str()) {
            if f.eq_ignore_ascii_case("uninstall.exe") && install.dir.join(f).is_file() {
                files.insert(f.to_string());
            }
        }
    }
    Ok(serde_json::to_string_pretty(&serde_json::json!({ "version": version, "files": files }))?)
}

/// Payload files of the current install that the new version no longer ships (from the old installer manifest).
fn obsolete_files(install: &Install, new_files: &[String]) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(install.dir.join(INSTALL_MANIFEST)) else { return Vec::new() };
    let Ok(old) = serde_json::from_str::<serde_json::Value>(&text) else { return Vec::new() };
    let new: BTreeSet<String> = new_files.iter().map(|f| f.to_ascii_lowercase()).collect();
    old.get("files")
        .and_then(|f| f.as_array())
        .into_iter()
        .flatten()
        .filter_map(|f| f.as_str())
        .filter_map(safe_entry)
        .filter(|f| !new.contains(&f.to_ascii_lowercase()) && !f.eq_ignore_ascii_case("uninstall.exe") && !f.eq_ignore_ascii_case(INSTALL_MANIFEST))
        .filter(|f| install.dir.join(rel_path(f)).is_file())
        .collect()
}

// ---------------------------------------------------------------------------------------------------------------
// Swap

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwapState {
    /// Files are moving; a crash here is rolled back on the next start.
    Swapping,
    /// The new files are in place; the old ones wait for the new version to confirm it started.
    Swapped,
    /// The new version is healthy; the `.old-*` files can go.
    Confirmed,
    /// Restored to the old version.
    RolledBack,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwapJournal {
    pub stamp: String,
    pub from: String,
    pub to: String,
    pub state: SwapState,
    /// New payload files (moved from `ready/` into the install).
    pub files: Vec<String>,
    /// Of `files`, the ones that didn't exist before (removed again on rollback).
    pub added: Vec<String>,
    /// Old files the new version doesn't ship (moved aside only).
    pub obsolete: Vec<String>,
}

impl SwapJournal {
    pub fn old_name(&self, rel: &str) -> String {
        format!("{rel}.old-{}", self.stamp)
    }
}

pub fn read_journal(install: &Install) -> Option<SwapJournal> {
    crate::meta::read_json(&install.journal_path()).ok()
}

fn write_journal(install: &Install, journal: &SwapJournal) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(journal)?;
    crate::fs::write_atomic(&install.journal_path(), &bytes).context("writing the update journal")
}

fn rename(from: &Path, to: &Path) -> Result<()> {
    crate::fs::rename_replace(from, to).with_context(|| format!("renaming {} to {}", from.display(), to.display()))
}

/// Renames every current payload file aside and moves the staged files into place. Any failure rolls everything
/// back before returning the error, so the install is never left half-updated.
pub fn swap(install: &Install, staged: &Staged, from: &str, stamp: &str) -> Result<SwapJournal> {
    if let Some(j) = read_journal(install)
        && matches!(j.state, SwapState::Swapping | SwapState::Swapped)
    {
        bail!("an earlier update ({} to {}) hasn't finished yet; restart ferro once and try again", j.from, j.to);
    }
    let ready = install.ready_dir();
    let added = staged.files.iter().filter(|f| !install.dir.join(rel_path(f)).exists()).cloned().collect();
    let mut journal = SwapJournal {
        stamp: stamp.to_string(),
        from: from.to_string(),
        to: staged.version.clone(),
        state: SwapState::Swapping,
        files: staged.files.clone(),
        added,
        obsolete: obsolete_files(install, &staged.files),
    };
    write_journal(install, &journal)?;
    let moved = (|| -> Result<()> {
        for rel in &journal.files {
            let target = install.dir.join(rel_path(rel));
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if target.exists() {
                rename(&target, &install.dir.join(rel_path(&journal.old_name(rel))))?;
            }
            rename(&ready.join(rel_path(rel)), &target)?;
        }
        for rel in &journal.obsolete {
            rename(&install.dir.join(rel_path(rel)), &install.dir.join(rel_path(&journal.old_name(rel))))?;
        }
        Ok(())
    })();
    if let Err(e) = moved {
        return Err(match rollback(install, &mut journal) {
            Ok(()) => e.context("the update couldn't replace the launcher files; nothing was changed"),
            Err(r) => e.context(format!("the update failed and rolling back also failed ({r:#}); reinstall ferro if it doesn't start")),
        });
    }
    journal.state = SwapState::Swapped;
    write_journal(install, &journal)?;
    Ok(journal)
}

/// Puts the old files back. Idempotent: it works from what is on disk, so it can resume after a crash.
pub fn rollback(install: &Install, journal: &mut SwapJournal) -> Result<()> {
    let ready = install.ready_dir();
    let mut first_error = None;
    let mut note = |r: Result<()>| {
        if let Err(e) = r
            && first_error.is_none()
        {
            first_error = Some(e);
        }
    };
    for rel in journal.files.iter().chain(&journal.obsolete).rev() {
        let target = install.dir.join(rel_path(rel));
        let old = install.dir.join(rel_path(&journal.old_name(rel)));
        let is_new = journal.files.contains(rel);
        if old.exists() {
            if target.exists() && is_new {
                let back = ready.join(rel_path(rel));
                note(back.parent().map_or(Ok(()), |p| std::fs::create_dir_all(p).map_err(Into::into)));
                note(rename(&target, &back));
            }
            note(rename(&old, &target));
        } else if is_new && journal.added.contains(rel) && target.exists() {
            let back = ready.join(rel_path(rel));
            note(back.parent().map_or(Ok(()), |p| std::fs::create_dir_all(p).map_err(Into::into)));
            note(rename(&target, &back));
        }
    }
    if let Some(e) = first_error {
        return Err(e);
    }
    journal.state = SwapState::RolledBack;
    write_journal(install, journal)
}

/// The running version is healthy: mark the swap confirmed so the old files can be removed.
pub fn confirm(install: &Install, running: &str) -> Option<SwapJournal> {
    let mut journal = read_journal(install)?;
    if journal.state != SwapState::Swapped || journal.to != running {
        return None;
    }
    journal.state = SwapState::Confirmed;
    write_journal(install, &journal).ok()?;
    discard_staged(install);
    Some(journal)
}

/// Startup tidy-up: finish or undo an interrupted swap, delete `.old-*` files of a confirmed one (files still
/// locked by an exiting process stay for next time), and remove abandoned staging folders and downloads.
pub fn cleanup(install: &Install, running: &str) {
    let mut keep_old = false;
    if let Some(mut journal) = read_journal(install) {
        match journal.state {
            SwapState::Swapping => {
                let _ = rollback(install, &mut journal);
            }
            // We are the new version but never confirmed (the old process vanished while waiting): we started,
            // which is what the check was for.
            SwapState::Swapped if journal.to == running => {
                journal.state = SwapState::Confirmed;
                let _ = write_journal(install, &journal);
            }
            SwapState::Swapped => keep_old = true,
            SwapState::Confirmed | SwapState::RolledBack => {}
        }
    }
    if !keep_old {
        remove_old_files(&install.dir);
        if let Some(journal) = read_journal(install)
            && matches!(journal.state, SwapState::Confirmed | SwapState::RolledBack)
            && !old_files_remain(&install.dir)
        {
            let _ = std::fs::remove_file(install.journal_path());
        }
    }
    if let Ok(entries) = std::fs::read_dir(install.update_dir()) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("staging-") {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    // A staged update the running version already has (or passed) is stale.
    if let Some(staged) = staged(install)
        && !is_newer_version(&staged.version, running)
    {
        discard_staged(install);
    }
}

fn is_old_name(name: &str) -> bool {
    name.rsplit_once(".old-").is_some_and(|(base, stamp)| !base.is_empty() && !stamp.is_empty() && stamp.bytes().all(|b| b.is_ascii_digit()))
}

/// `.old-*` files at the install root and in its payload sub-folders (never the data folder of a portable install).
fn old_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().is_ok_and(|t| t.is_dir()) && name == "licenses" {
                dirs.push(entry.path());
            }
        }
    }
    for d in dirs {
        for entry in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|t| t.is_file()) && is_old_name(&entry.file_name().to_string_lossy()) {
                out.push(entry.path());
            }
        }
    }
    out
}

fn old_files_remain(dir: &Path) -> bool {
    !old_files(dir).is_empty()
}

fn remove_old_files(dir: &Path) {
    for path in old_files(dir) {
        let _ = std::fs::remove_file(path);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Add/Remove Programs

/// Keeps the HKCU uninstall entry's DisplayVersion right, but only when the entry points at this install.
pub fn set_display_version(install: &Install, version: &str) -> Result<()> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW};
    if install.kind != InstallKind::Installer {
        return Ok(());
    }
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let subkey = wide(UNINSTALL_SUBKEY);
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let code = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, subkey.as_ptr(), wide("InstallLocation").as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut len)
    };
    if code != 0 {
        return Ok(()); // no entry: an install setup didn't register, nothing to keep in sync
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let registered = PathBuf::from(String::from_utf16_lossy(&buf[..n]));
    let same = match (std::fs::canonicalize(&registered), std::fs::canonicalize(&install.dir)) {
        (Ok(a), Ok(b)) => a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()),
        _ => false,
    };
    if !same {
        return Ok(());
    }
    let value = wide(version);
    let code = unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, subkey.as_ptr(), wide("DisplayVersion").as_ptr(), REG_SZ, value.as_ptr().cast(), (value.len() * 2) as u32)
    };
    if code != 0 {
        bail!("updating the Windows Apps entry failed with Windows error {code}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// Relaunch handshake

/// A named event the relaunched process sets once it has drawn its first frame.
pub struct Handoff {
    pub token: String,
    event: windows_sys::Win32::Foundation::HANDLE,
}

unsafe impl Send for Handoff {}

impl Handoff {
    pub fn new() -> Result<Self> {
        use windows_sys::Win32::System::Threading::CreateEventW;
        let token = uuid::Uuid::new_v4().simple().to_string();
        let name = event_name(&token);
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) };
        if event.is_null() {
            return Err(std::io::Error::last_os_error()).context("creating the update handoff event");
        }
        Ok(Self { token, event })
    }

    /// Waits for the signal, the child exiting, or the timeout.
    pub fn wait(&self, child: &mut std::process::Child, timeout: Duration) -> Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::WaitForMultipleObjects;
        let handles = [self.event, child.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE];
        let ms = timeout.as_millis().min(u32::MAX as u128 - 1) as u32;
        let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, ms) };
        match wait {
            w if w == WAIT_OBJECT_0 => Ok(()),
            w if w == WAIT_OBJECT_0 + 1 => {
                let code = child.try_wait().ok().flatten().and_then(|s| s.code());
                bail!("the new version exited during startup{}", code.map(|c| format!(" (code {c})")).unwrap_or_default())
            }
            WAIT_TIMEOUT => bail!("the new version didn't finish starting within {} seconds", timeout.as_secs()),
            _ => Err(std::io::Error::last_os_error()).context("waiting for the new version"),
        }
    }
}

impl Drop for Handoff {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.event) };
    }
}

fn event_name(token: &str) -> Vec<u16> {
    format!("Local\\ferro-update-{token}").encode_utf16().chain(std::iter::once(0)).collect()
}

/// Called by the relaunched process: tells the old one it can exit.
pub fn signal_handoff(token: &str) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
    let name = event_name(token);
    unsafe {
        let event = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if event.is_null() {
            return false;
        }
        let ok = SetEvent(event) != 0;
        CloseHandle(event);
        ok
    }
}

/// Waits (bounded) for a process to exit, so its locked `.old-*` files can be deleted.
pub fn wait_for_exit(pid: u32, timeout: Duration) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if process.is_null() {
            return;
        }
        WaitForSingleObject(process, timeout.as_millis().min(u32::MAX as u128 - 1) as u32);
        CloseHandle(process);
    }
}

/// `YYYYMMDDhhmmss`-style stamp (UTC seconds since 1970 is enough to be unique and sortable).
pub fn stamp() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("{}{:03}", now.as_secs(), now.subsec_millis())
}

// ---------------------------------------------------------------------------------------------------------------
// Persistent check state (`<root>/update.json`)

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckState {
    /// Unix seconds of the last finished release check.
    pub last_check: u64,
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap_or_else(|| panic!("{s} parses"))
    }

    #[test]
    fn semver_prerelease_ordering() {
        // The order from the semver spec, plus nightly tags.
        let ordered = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
            "1.0.1-nightly.20261208.1",
            "1.0.1-nightly.20261208.2",
            "1.0.1-nightly.20261209.1",
            "1.0.1",
        ];
        for pair in ordered.windows(2) {
            assert!(v(pair[0]) < v(pair[1]), "{} < {}", pair[0], pair[1]);
        }
        assert_eq!(v("v1.2.3+build.5"), v("1.2.3"));
        assert_eq!(v("0.1.1-nightly.20261208.1").to_string(), "0.1.1-nightly.20261208.1");
        assert!(Version::parse("1.2").is_none());
        assert!(Version::parse("1.2.3.4").is_none());
        assert!(Version::parse("1.2.3-").is_none());
        assert!(Version::parse("release-notes").is_none());
        assert!(is_newer_version("v0.2.0", "0.1.0"));
        assert!(!is_newer_version("0.1.1-nightly.20261208.1", "0.1.1"));
        assert!(is_newer_version("0.1.1-nightly.20261208.1", "0.1.0"));
    }

    fn release(tag: &str, pre: bool) -> Release {
        let version = Version::parse(tag).unwrap().to_string();
        let zip = format!("ferro-{version}-windows-x64.zip");
        Release {
            tag: tag.into(),
            version,
            prerelease: pre,
            assets: vec![Asset { name: zip, url: "https://github.com/x.zip".into(), size: None }, Asset { name: "SHA256SUMS".into(), url: "https://github.com/s".into(), size: None }],
        }
    }

    #[test]
    fn channels_pick_the_right_release() {
        let releases = vec![release("v0.1.0", false), release("v0.1.1-nightly.20261208.1", true), release("v0.1.1-nightly.20261209.3", true), release("v0.2.0", false), release("v0.2.1-nightly.20261210.1", true)];
        assert_eq!(pick(&releases, Channel::Stable, "0.1.0").unwrap().version, "0.2.0");
        assert_eq!(pick(&releases, Channel::Nightly, "0.1.0").unwrap().version, "0.2.1-nightly.20261210.1");
        // Nightly offers a newer stable release over older nightlies.
        let without_newest = &releases[..4];
        assert_eq!(pick(without_newest, Channel::Nightly, "0.1.1-nightly.20261209.3").unwrap().version, "0.2.0");
        assert!(pick(&releases, Channel::Stable, "0.2.0").is_none());
        // Stable never offers a prerelease, even one not flagged as such.
        let unflagged = vec![release("v0.3.0-rc.1", false)];
        assert!(pick(&unflagged, Channel::Stable, "0.2.0").is_none());
        assert_eq!(Channel::default_for("0.1.1-nightly.20261208.1"), Channel::Nightly);
        assert_eq!(Channel::default_for("0.1.0"), Channel::Stable);
    }

    #[test]
    fn parses_gitcafe_release_list() {
        let json = r#"{"items":[
            {"tagName":"v0.1.1-nightly.20261208.1","draft":false,"prerelease":true,"assets":[],"githubAssets":[
                {"name":"SHA256SUMS","downloadUrl":"https://github.com/Squidys-Tools/ferro/releases/download/v0.1.1-nightly.20261208.1/SHA256SUMS","size":220},
                {"name":"ferro-0.1.1-nightly.20261208.1-windows-x64.zip","downloadUrl":"https://github.com/Squidys-Tools/ferro/releases/download/v0.1.1-nightly.20261208.1/ferro-0.1.1-nightly.20261208.1-windows-x64.zip","size":8061968}]},
            {"tagName":"v0.0.9","draft":true,"prerelease":false},
            {"tagName":"notes","prerelease":false}
        ],"next":null}"#;
        let releases = parse_releases(json).unwrap();
        assert_eq!(releases.len(), 1);
        let (zip, sums) = releases[0].installable().unwrap();
        assert_eq!(zip.size, Some(8061968));
        assert!(sums.url.ends_with("/SHA256SUMS"));
        assert!(allowed_download(&zip.url, false));
        assert!(!allowed_download("http://github.com/x", false));
        assert!(!allowed_download("https://evil.example/x", false));
        assert!(!allowed_download("http://127.0.0.1:9/x", false));
        assert!(allowed_download("http://127.0.0.1:9/x", true));
    }

    #[test]
    fn sums_and_entries() {
        let sums = parse_sums("ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef0123456789  ferro-1.zip\nbad line\n0000000000000000000000000000000000000000000000000000000000000000 *other.exe\n");
        assert_eq!(sums["ferro-1.zip"], "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789");
        assert!(sums.contains_key("other.exe"));
        assert_eq!(safe_entry("licenses\\a.txt").as_deref(), Some("licenses/a.txt"));
        assert_eq!(safe_entry("./ferro.exe").as_deref(), Some("ferro.exe"));
        for bad in ["../x", "/abs", "C:/x", "a/../../b", "x/..", "dir/name. ", "name."] {
            assert!(safe_entry(bad).is_none(), "{bad}");
        }
        assert!(is_old_name("ferro-ui.exe.old-1733670000123"));
        assert!(!is_old_name("ferro-ui.exe.old-"));
        assert!(!is_old_name("notes.old-draft"));
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ferro-selfupdate-{name}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_zip(path: &Path, files: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, bytes) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut zip, bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    fn fake_install(dir: &Path, version: &str, kind: InstallKind) -> Install {
        for f in REQUIRED_FILES {
            std::fs::write(dir.join(f), format!("{f} {version}")).unwrap();
        }
        std::fs::create_dir_all(dir.join("licenses")).unwrap();
        std::fs::write(dir.join("licenses").join("old-only.txt"), "gone in the new version").unwrap();
        std::fs::write(dir.join("README.txt"), "readme").unwrap();
        if kind == InstallKind::Installer {
            let manifest = serde_json::json!({"version": version, "files": ["ferro-ui.exe", "ferro.dll", "ferro.exe", "README.txt", "licenses/old-only.txt", "uninstall.exe"]});
            std::fs::write(dir.join(INSTALL_MANIFEST), manifest.to_string()).unwrap();
            std::fs::write(dir.join("uninstall.exe"), "uninstaller").unwrap();
        }
        Install { dir: dir.to_path_buf(), kind }
    }

    fn new_zip(dir: &Path) -> PathBuf {
        let zip = dir.join("ferro-0.2.0-windows-x64.zip");
        write_zip(&zip, &[("ferro-ui.exe", b"ui 0.2.0"), ("ferro.dll", b"dll 0.2.0"), ("ferro.exe", b"cli 0.2.0"), ("README.txt", b"readme 2"), ("licenses/new.txt", b"new licence")]);
        zip
    }

    #[test]
    fn stage_swap_confirm_and_cleanup() {
        let root = temp("swap");
        let dir = root.join("Ferro");
        std::fs::create_dir_all(&dir).unwrap();
        let install = fake_install(&dir, "0.1.0", InstallKind::Installer);
        let zip = new_zip(&root);
        let staged = stage_zip(&install, &zip, "0.2.0", "hash").unwrap();
        assert!(staged.files.contains(&".ferro-install.json".to_string()));
        assert_eq!(super::staged(&install).unwrap(), staged);

        let journal = swap(&install, &staged, "0.1.0", "100").unwrap();
        assert_eq!(journal.state, SwapState::Swapped);
        assert_eq!(std::fs::read_to_string(dir.join("ferro-ui.exe")).unwrap(), "ui 0.2.0");
        assert_eq!(std::fs::read_to_string(dir.join("ferro-ui.exe.old-100")).unwrap(), "ferro-ui.exe 0.1.0");
        assert!(!dir.join("licenses/old-only.txt").exists());
        assert!(dir.join("licenses/old-only.txt.old-100").exists());
        assert!(dir.join("licenses/new.txt").exists());
        assert_eq!(install.recorded_version().as_deref(), Some("0.2.0"));
        let manifest: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join(INSTALL_MANIFEST)).unwrap()).unwrap();
        assert!(manifest["files"].as_array().unwrap().iter().any(|f| f == "uninstall.exe"));
        // A second swap is refused while the first one waits for confirmation.
        assert!(swap(&install, &staged, "0.1.0", "101").is_err());
        // Unconfirmed: cleanup from the old version keeps the old files.
        cleanup(&install, "0.1.0");
        assert!(dir.join("ferro-ui.exe.old-100").exists());

        assert!(confirm(&install, "0.2.0").is_some());
        cleanup(&install, "0.2.0");
        assert!(old_files(&dir).is_empty());
        assert!(!install.journal_path().exists());
        assert!(dir.join("uninstall.exe").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn rollback_restores_old_files() {
        let root = temp("rollback");
        let dir = root.join("Ferro");
        std::fs::create_dir_all(&dir).unwrap();
        let install = fake_install(&dir, "0.1.0", InstallKind::Portable);
        let staged = stage_zip(&install, &new_zip(&root), "0.2.0", "hash").unwrap();
        let mut journal = swap(&install, &staged, "0.1.0", "200").unwrap();
        rollback(&install, &mut journal).unwrap();
        for f in REQUIRED_FILES {
            assert_eq!(std::fs::read_to_string(dir.join(f)).unwrap(), format!("{f} 0.1.0"));
        }
        assert!(!dir.join("licenses/new.txt").exists(), "a file only the new version had is removed again");
        assert!(old_files(&dir).is_empty());
        // The staged payload is back, so the update can be retried.
        assert!(super::staged(&install).is_some());
        let journal = swap(&install, &staged, "0.1.0", "201").unwrap();
        assert_eq!(journal.state, SwapState::Swapped);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn failed_rename_rolls_back_everything() {
        let root = temp("locked");
        let dir = root.join("Ferro");
        std::fs::create_dir_all(&dir).unwrap();
        let install = fake_install(&dir, "0.1.0", InstallKind::Portable);
        let staged = stage_zip(&install, &new_zip(&root), "0.2.0", "hash").unwrap();
        // ferro.exe sorts after ferro.dll and ferro-ui.exe; holding it open without delete sharing blocks its rename.
        let locked = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().read(true).share_mode(1).open(dir.join("ferro.exe")).unwrap()
        };
        let err = swap(&install, &staged, "0.1.0", "300").unwrap_err();
        assert!(format!("{err:#}").contains("nothing was changed"), "{err:#}");
        drop(locked);
        for f in REQUIRED_FILES {
            assert_eq!(std::fs::read_to_string(dir.join(f)).unwrap(), format!("{f} 0.1.0"));
        }
        assert!(old_files(&dir).is_empty());
        assert_eq!(read_journal(&install).unwrap().state, SwapState::RolledBack);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn interrupted_swap_is_rolled_back_on_start() {
        let root = temp("crash");
        let dir = root.join("Ferro");
        std::fs::create_dir_all(&dir).unwrap();
        let install = fake_install(&dir, "0.1.0", InstallKind::Portable);
        let staged = stage_zip(&install, &new_zip(&root), "0.2.0", "hash").unwrap();
        let mut journal = swap(&install, &staged, "0.1.0", "400").unwrap();
        journal.state = SwapState::Swapping; // as if the process died mid-swap
        write_journal(&install, &journal).unwrap();
        cleanup(&install, "0.1.0");
        assert_eq!(std::fs::read_to_string(dir.join("ferro-ui.exe")).unwrap(), "ferro-ui.exe 0.1.0");
        assert!(old_files(&dir).is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn unsafe_or_incomplete_zips_are_refused() {
        let root = temp("zips");
        let dir = root.join("Ferro");
        std::fs::create_dir_all(&dir).unwrap();
        let install = fake_install(&dir, "0.1.0", InstallKind::Portable);
        for (name, files) in [
            ("escape.zip", vec![("ferro-ui.exe", &b"x"[..]), ("ferro.dll", b"x"), ("ferro.exe", b"x"), ("../evil.txt", b"x")]),
            ("missing.zip", vec![("ferro-ui.exe", &b"x"[..]), ("ferro.exe", b"x")]),
            ("reserved.zip", vec![("ferro-ui.exe", &b"x"[..]), ("ferro.dll", b"x"), ("ferro.exe", b"x"), (".ferro-update/swap.json", b"x")]),
        ] {
            let zip = root.join(name);
            write_zip(&zip, &files);
            assert!(stage_zip(&install, &zip, "0.2.0", "h").is_err(), "{name}");
        }
        assert!(!root.join("evil.txt").exists());
        assert!(staged(&install).is_none());
        let leftovers: Vec<_> = std::fs::read_dir(install.update_dir()).unwrap().flatten().collect();
        assert!(leftovers.is_empty(), "staging folders are removed on failure");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn checksum_mismatch_fails_closed() {
        let root = temp("sums");
        let zip = root.join("ferro-0.2.0-windows-x64.zip");
        std::fs::write(&zip, b"payload").unwrap();
        let good = sha256_file(&zip).unwrap();
        verify_sha256(&zip, "ferro-0.2.0-windows-x64.zip", &format!("{good}  ferro-0.2.0-windows-x64.zip\n")).unwrap();
        assert!(verify_sha256(&zip, "ferro-0.2.0-windows-x64.zip", "").is_err());
        assert!(zip.exists(), "an unlisted zip is refused but not a mismatch");
        let wrong = "0".repeat(64);
        assert!(verify_sha256(&zip, "ferro-0.2.0-windows-x64.zip", &format!("{wrong}  ferro-0.2.0-windows-x64.zip")).is_err());
        assert!(!zip.exists(), "a mismatching download is deleted");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn dev_builds_and_strangers_never_update() {
        let here = std::env::current_exe().unwrap();
        assert!(detect_install(here.parent().unwrap()).unwrap_err().contains("development build"));
        let root = temp("detect");
        assert!(detect_install(&root).is_err());
        let install = fake_install(&root, "0.1.0", InstallKind::Portable);
        assert_eq!(detect_install(&root).unwrap(), install);
        let _ = std::fs::remove_dir_all(root);
    }
}
