//! In-app launcher updates: release checks on a Stable or Nightly channel, background download and staging of the
//! release zip next to the install, and an in-place swap that only renames files.
//!
//! The swap renames every payload file the running launcher uses (`ferro-ui.exe`, `ferro.dll`, `ferro.exe`, ...)
//! to `<name>.old-<stamp>` and moves the staged files into place. Windows allows renaming a running exe or loaded
//! DLL on the same volume, so this takes milliseconds. A journal (`.ferro-update/swap.json`) records the plan before
//! anything moves, so a failed rename, a new version that doesn't start, or a crash mid-swap can all be rolled
//! back. The old files are deleted only after the new version confirms it drew its first frame.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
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
/// Only debug builds and builds compiled with `FERRO_UPDATE_TEST` honour it; release builds ignore it.
pub const RELEASES_URL_ENV: &str = "FERRO_UPDATE_URL";
/// Set at compile time by `scripts/release.ps1` (and so by CI): only such builds may update themselves.
pub const RELEASE_BUILD: bool = option_env!("FERRO_RELEASE_BUILD").is_some();
/// Set at compile time for local end-to-end update tests: trusts the test signing key and `FERRO_UPDATE_URL`.
pub const TEST_BUILD: bool = option_env!("FERRO_UPDATE_TEST").is_some();
/// Folder inside the install that holds downloads, the staged payload and the swap journal.
pub const UPDATE_DIR: &str = ".ferro-update";
/// Files every release payload must contain at its root.
pub const REQUIRED_FILES: [&str; 3] = ["ferro-ui.exe", "ferro.dll", "ferro.exe"];
const INSTALL_MANIFEST: &str = ".ferro-install.json";
#[cfg(windows)]
const UNINSTALL_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Ferro";
/// Where a release asset download may start.
const ASSET_PREFIXES: &[(&str, &str)] = &[
    ("github.com", "/Squidys-Tools/ferro/releases/download/"),
    ("git.cafe", "/squidllee/ferro/releases/download/"),
    ("git.cafe", "/api/repos/squidllee/ferro/releases/"),
];
/// Hosts a download may be redirected to (GitHub's release storage), besides the starting prefixes.
const REDIRECT_HOSTS: &[&str] = &["objects.githubusercontent.com", "release-assets.githubusercontent.com"];
pub const SUMS_NAME: &str = "SHA256SUMS";
/// The update's signature: an ed25519 signature over the exact `SHA256SUMS` bytes, as hex.
pub const SIG_NAME: &str = "SHA256SUMS.sig";
/// Windows reserves these names in every folder, with any extension.
const DOS_DEVICES: &[&str] = &["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "CLOCK$"];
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
    pub fn zip_name(&self) -> String {
        format!("ferro-{}-windows-x64.zip", self.version)
    }

    pub fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| a.name.eq_ignore_ascii_case(name))
    }

    pub fn setup_name(&self) -> String {
        format!("ferro-{}-setup.exe", self.version)
    }

    /// The zip, its checksum list and the list's signature. A release without all three can only be linked; the
    /// error says why, for the UI.
    pub fn installable(&self) -> std::result::Result<Installable<'_>, String> {
        let (Some(zip), Some(sums)) = (self.asset(&self.zip_name()), self.asset(SUMS_NAME)) else {
            return Err(format!("ferro {} has no Windows zip with SHA256SUMS, so it can't be installed from the app.", self.version));
        };
        let sig = self.asset(SIG_NAME).ok_or_else(|| format!("ferro {} isn't signed, so it can't be installed from the app.", self.version))?;
        Ok(Installable { zip, sums, sig, setup: self.asset(&self.setup_name()) })
    }

    pub fn page_url(&self) -> String {
        format!("{RELEASES_PAGE_URL}/tag/{}", self.tag)
    }
}

/// Assets of an installable release. `setup` (the installer, which doubles as `uninstall.exe`) is optional.
#[derive(Debug, Clone, Copy)]
pub struct Installable<'a> {
    pub zip: &'a Asset,
    pub sums: &'a Asset,
    pub sig: &'a Asset,
    pub setup: Option<&'a Asset>,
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
        .filter_map(|r| Some((Version::parse(&r.version)?, r)))
        .filter(|(v, r)| channel == Channel::Nightly || (!r.prerelease && !v.is_prerelease()))
        .filter(|(v, _)| *v > current)
        .max_by(|(a, _), (b, _)| a.cmp(b))
        .map(|(_, r)| r)
}

/// The release list URL, and whether it is a test override (which also allows local `http` downloads).
pub fn releases_url() -> (String, bool) {
    releases_url_from(std::env::var(RELEASES_URL_ENV).ok(), cfg!(debug_assertions) || TEST_BUILD)
}

fn releases_url_from(env: Option<String>, overridable: bool) -> (String, bool) {
    match env {
        Some(url) if overridable && !url.is_empty() => (url, true),
        _ => (RELEASES_URL.to_string(), false),
    }
}

fn is_local_test_url(url: &reqwest::Url) -> bool {
    url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "localhost")) && url.username().is_empty() && url.password().is_none()
}

fn is_plain_https(url: &reqwest::Url) -> bool {
    url.scheme() == "https" && url.username().is_empty() && url.password().is_none() && url.port().is_none()
}

/// Where a release asset download may start: this project's release download paths on GitHub or GitCafe over
/// HTTPS (or a local test server when the endpoint is overridden).
pub fn allowed_download(url: &str, test_override: bool) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else { return false };
    if test_override && is_local_test_url(&url) {
        return true;
    }
    is_plain_https(&url) && ASSET_PREFIXES.iter().any(|(host, path)| url.host_str() == Some(*host) && url.path().starts_with(path))
}

/// Every hop of an update request (release list or asset) must stay on HTTPS and on the release hosts.
pub fn allowed_redirect(url: &reqwest::Url, test_override: bool) -> bool {
    if test_override && is_local_test_url(url) {
        return true;
    }
    is_plain_https(url)
        && (url.host_str().is_some_and(|h| REDIRECT_HOSTS.contains(&h))
            || allowed_download(url.as_str(), false)
            || (url.host_str() == Some("git.cafe") && url.path() == "/api/repos/squidllee/ferro/releases"))
}

/// The HTTP client for update checks and downloads: no redirect may leave HTTPS or the release hosts.
pub fn update_client(test_override: bool) -> Result<reqwest::Client> {
    let policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 10 {
            attempt.error("too many redirects")
        } else if allowed_redirect(attempt.url(), test_override) {
            attempt.follow()
        } else {
            let url = attempt.url().to_string();
            attempt.error(format!("refusing a redirect to {url}"))
        }
    });
    reqwest::Client::builder()
        .user_agent(concat!("ferro/", env!("CARGO_PKG_VERSION"), " (in-app update)"))
        .redirect(policy)
        .connect_timeout(Duration::from_secs(20))
        .build()
        .context("creating the update HTTP client")
}

/// Checks `SHA256SUMS.sig` (a hex ed25519 signature over the exact `SHA256SUMS` bytes) against `keys` (hex public
/// keys). Fails closed: no keys, a malformed signature or a mismatch are all errors.
pub fn verify_signature(sums: &[u8], sig_hex: &str, keys: &[String]) -> Result<()> {
    if keys.is_empty() {
        bail!("this build has no release signing key, so it can't verify updates");
    }
    let sig: [u8; 64] = hex::decode(sig_hex.trim()).ok().and_then(|b| b.try_into().ok()).ok_or_else(|| anyhow!("SHA256SUMS.sig isn't a valid signature; the update was refused"))?;
    let sig = ed25519_dalek::Signature::from_bytes(&sig);
    for key in keys {
        let Some(bytes) = hex::decode(key).ok().and_then(|b| <[u8; 32]>::try_from(b).ok()) else { continue };
        if let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(&bytes)
            && key.verify_strict(sums, &sig).is_ok()
        {
            return Ok(());
        }
    }
    bail!("SHA256SUMS isn't signed by a trusted ferro release key; the update was refused")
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
        self.manifest()?.version
    }

    fn manifest(&self) -> Option<InstallManifest> {
        crate::meta::read_json(&self.dir.join(INSTALL_MANIFEST)).ok()
    }
}

/// `.ferro-install.json`, written by `ferro-setup.exe` (and by staging, for the new version).
#[derive(Debug, Default, Serialize, Deserialize)]
struct InstallManifest {
    version: Option<String>,
    #[serde(default)]
    files: Vec<String>,
}

/// Where the running binaries live, if that folder may update itself. Only release builds (compiled by
/// `scripts/release.ps1` with `FERRO_RELEASE_BUILD`) may, and only from a folder that is a ferro install.
pub fn detect_install(exe_dir: &Path) -> std::result::Result<Install, String> {
    detect_install_as(exe_dir, RELEASE_BUILD)
}

fn detect_install_as(exe_dir: &Path, release_build: bool) -> std::result::Result<Install, String> {
    if !release_build {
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
    /// From a release marked as a prerelease (Stable never installs it).
    pub prerelease: bool,
    /// Payload files relative to the staged folder, `/`-separated.
    pub files: Vec<String>,
    /// SHA-256 of every payload file, so a later start can tell whether the new files are all in place.
    pub hashes: BTreeMap<String, String>,
}

impl Staged {
    /// Whether `pick` could offer this version on `channel` to a launcher at `current`.
    pub fn offered(&self, channel: Channel, current: &str) -> bool {
        let prerelease = self.prerelease || Version::parse(&self.version).is_some_and(|v| v.is_prerelease());
        is_newer_version(&self.version, current) && (channel == Channel::Nightly || !prerelease)
    }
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
#[cfg(windows)]
pub fn probe_staged(install: &Install, version: &str) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let dir = install.ready_dir();
    let mut cli = std::process::Command::new(dir.join("ferro.exe"));
    cli.current_dir(&dir).creation_flags(CREATE_NO_WINDOW);
    check_cli_version(cli, "downloaded", version)?;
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

/// macOS self-update is deferred: probing staged binaries is part of the deferred surface. Failing loudly here
/// keeps a hypothetical stage attempt from being treated as verified.
#[cfg(not(windows))]
pub fn probe_staged(_install: &Install, _version: &str) -> Result<()> {
    bail!("launcher self-update isn't supported on this platform yet")
}

/// Runs `cli` (a `ferro.exe`) with `--version` and checks it reports `version`; `which` names it in errors.
pub fn check_cli_version(mut cli: std::process::Command, which: &str, version: &str) -> Result<()> {
    let out = cli.arg("--version").output().with_context(|| format!("running the {which} ferro.exe"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || text.split_whitespace().last() != Some(version) {
        bail!("the {which} ferro.exe reported {:?} instead of {version}", text.trim());
    }
    Ok(())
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
            p if p.ends_with('.') || p.ends_with(' ') || is_dos_device(p) => return None,
            p => parts.push(p),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// `CON`, `nul.txt`, `COM1`, `LPT9.log`, `COM¹` ...: names Windows maps to devices in any folder.
fn is_dos_device(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).trim_end().to_ascii_uppercase();
    if DOS_DEVICES.contains(&stem.as_str()) {
        return true;
    }
    let (prefix, digit) = (stem.get(..3), stem.get(3..));
    matches!(prefix, Some("COM" | "LPT")) && matches!(digit, Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "\u{b9}" | "\u{b2}" | "\u{b3}"))
}

/// Extracts a verified release zip into `.ferro-update/staging-*`, checks it, and renames it to `ready` only when
/// complete. Installer installs also get a regenerated `.ferro-install.json` so the swap updates it with the rest,
/// and `uninstaller` (the release's verified setup exe) as their new `uninstall.exe`. Call with the update lock.
pub fn stage_zip(_lock: &UpdateLock, install: &Install, zip_path: &Path, version: &str, prerelease: bool, uninstaller: Option<&Path>) -> Result<Staged> {
    let update = install.update_dir();
    std::fs::create_dir_all(&update)?;
    let staging = update.join(format!("staging-{}", uuid::Uuid::new_v4().simple()));
    let result = (|| -> Result<Staged> {
        let mut zip = zip::ZipArchive::new(std::fs::File::open(zip_path)?).context("reading the update zip")?;
        if zip.len() > MAX_PAYLOAD_ENTRIES {
            bail!("the update zip has {} entries; refusing it", zip.len());
        }
        let mut files = BTreeSet::new();
        // Windows file names are case-insensitive: `ferro.exe` and `FERRO.EXE` are the same file.
        let mut folded = BTreeSet::new();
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
            let lower = rel.to_lowercase();
            if lower == INSTALL_MANIFEST || lower == "uninstall.exe" || lower.starts_with(&format!("{UPDATE_DIR}/")) || lower.contains(".old-") {
                bail!("the update zip has a reserved path: {raw}");
            }
            // A folder and a file of the same name would also collide.
            if !folded.insert(lower.clone()) || folded.iter().any(|f: &String| f.starts_with(&format!("{lower}/")) || lower.starts_with(&format!("{f}/"))) {
                bail!("the update zip lists {rel} twice");
            }
            files.insert(rel.clone());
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
            // setup.exe copies itself as uninstall.exe, so the release's setup is the new uninstaller.
            if let Some(uninstaller) = uninstaller {
                std::fs::copy(uninstaller, staging.join("uninstall.exe")).context("staging the new uninstaller")?;
                files.insert("uninstall.exe".to_string());
            }
            let manifest = installer_manifest(install, version, &files);
            std::fs::write(staging.join(INSTALL_MANIFEST), serde_json::to_string_pretty(&manifest)?)?;
            files.insert(INSTALL_MANIFEST.to_string());
        }
        let mut hashes = BTreeMap::new();
        for rel in &files {
            hashes.insert(rel.clone(), sha256_file(&staging.join(rel_path(rel)))?);
        }
        let staged = Staged { version: version.to_string(), prerelease, files: files.into_iter().collect(), hashes };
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
fn installer_manifest(install: &Install, version: &str, payload: &BTreeSet<String>) -> InstallManifest {
    let mut files = payload.clone();
    let old = install.manifest().unwrap_or_default().files;
    files.extend(old.into_iter().filter(|f| f.eq_ignore_ascii_case("uninstall.exe") && install.dir.join(f).is_file()));
    InstallManifest { version: Some(version.to_string()), files: files.into_iter().collect() }
}

/// Payload files of the current install that the new version no longer ships (from the old installer manifest).
fn obsolete_files(install: &Install, new_files: &[String]) -> Vec<String> {
    let new: BTreeSet<String> = new_files.iter().map(|f| f.to_ascii_lowercase()).collect();
    install
        .manifest()
        .unwrap_or_default()
        .files
        .iter()
        .filter_map(|f| safe_entry(f))
        .filter(|f| !new.contains(&f.to_ascii_lowercase()) && !f.eq_ignore_ascii_case("uninstall.exe") && !f.eq_ignore_ascii_case(INSTALL_MANIFEST))
        .filter(|f| install.dir.join(rel_path(f)).is_file())
        .collect()
}

// ---------------------------------------------------------------------------------------------------------------
// Lock and ownership

/// Exclusive, cross-process lock on an install's update folder: `.ferro-update/lock` opened without sharing.
/// Staging, swapping, rolling back, confirming and cleaning up all hold it, so two ferro processes (a second
/// window, the CLI) never work on the same install at once. Released when dropped or when the process dies.
pub struct UpdateLock {
    _file: crate::filelock::FileLock,
}

/// Takes the update lock, waiting up to `wait` for another process to release it.
pub fn lock(install: &Install, wait: Duration) -> Result<UpdateLock> {
    let dir = install.update_dir();
    std::fs::create_dir_all(&dir).context("creating the update folder")?;
    let path = dir.join("lock");
    let deadline = std::time::Instant::now() + wait;
    loop {
        match crate::filelock::try_lock_file(&path) {
            Ok(Some(file)) => return Ok(UpdateLock { _file: file }),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    bail!("another ferro window or command is working on the launcher update; try again in a moment");
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(e).context("locking the update folder"),
        }
    }
}

/// A process, identified by pid and creation time so a reused pid isn't mistaken for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    pub pid: u32,
    pub created: u64,
}

impl Owner {
    pub fn current() -> Self {
        let pid = std::process::id();
        Self { pid, created: crate::sys::process_creation_time(pid).unwrap_or(0) }
    }

    pub fn alive(&self) -> bool {
        crate::sys::process_running(self.pid, self.created)
    }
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
    /// The process that swapped. While it runs, only it (or the relaunched process holding `token`) may resolve
    /// the journal; once it has exited, any ferro process may.
    pub owner: Owner,
    /// Handoff token of the relaunched process, which confirms the swap while the owner waits for it.
    pub token: Option<String>,
    /// SHA-256 of every new file, to tell after a crash whether the new version is completely in place.
    pub hashes: BTreeMap<String, String>,
}

impl SwapJournal {
    pub fn old_name(&self, rel: &str) -> String {
        format!("{rel}.old-{}", self.stamp)
    }

    /// Another process that swapped is still running: its update is in flight (or its old files are in use).
    fn other_owner_alive(&self, me: &Owner) -> bool {
        self.owner != *me && self.owner.alive()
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
/// back before returning the error, so the install is never left half-updated. `owner` is the calling process
/// and `token` the handoff token of the process that will confirm the swap (none for the CLI, which confirms
/// itself).
pub fn swap(lock: &UpdateLock, install: &Install, staged: &Staged, from: &str, stamp: &str, owner: Owner, token: Option<&str>) -> Result<SwapJournal> {
    // An earlier swap whose process has exited is resolved first; one still in flight blocks this one.
    cleanup_locked(lock, install, from, &owner);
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
        owner,
        token: token.map(str::to_string),
        hashes: staged.hashes.clone(),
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
        return Err(match rollback(lock, install, &mut journal) {
            Ok(()) => e.context("the update couldn't replace the launcher files; nothing was changed"),
            Err(r) => e.context(format!("the update failed and rolling back also failed ({r:#}); reinstall ferro if it doesn't start")),
        });
    }
    journal.state = SwapState::Swapped;
    write_journal(install, &journal)?;
    Ok(journal)
}

/// Puts the old files back. It works from what is on disk, so it can resume after a crash. It first checks that
/// every old file it needs is still there and refuses (changing nothing, journal untouched) if one is gone, so a
/// swap whose old files were already removed is never reported as rolled back.
pub fn rollback(_lock: &UpdateLock, install: &Install, journal: &mut SwapJournal) -> Result<()> {
    let ready = install.ready_dir();
    let entries: Vec<&String> = journal.files.iter().chain(&journal.obsolete).rev().collect();
    for rel in &entries {
        let target = install.dir.join(rel_path(rel));
        let old = install.dir.join(rel_path(&journal.old_name(rel)));
        let is_new = journal.files.contains(rel);
        if old.exists() || (is_new && journal.added.contains(rel)) {
            continue;
        }
        // Not set aside: fine only when the swap never reached this file (the old file is still in place and,
        // for a new file, its staged copy is still in `ready/`).
        let untouched = target.exists() && (!is_new || ready.join(rel_path(rel)).exists());
        if !untouched {
            bail!("can't restore {rel}: its old copy ({}) is missing", journal.old_name(rel));
        }
    }
    for rel in entries {
        let target = install.dir.join(rel_path(rel));
        let old = install.dir.join(rel_path(&journal.old_name(rel)));
        let is_new = journal.files.contains(rel);
        let back = ready.join(rel_path(rel));
        let stash_new = || -> Result<()> {
            if let Some(parent) = back.parent() {
                std::fs::create_dir_all(parent)?;
            }
            rename(&target, &back)
        };
        if old.exists() {
            if target.exists() && is_new {
                stash_new()?;
            }
            rename(&old, &target)?;
        } else if is_new && journal.added.contains(rel) && target.exists() {
            stash_new()?;
        }
    }
    journal.state = SwapState::RolledBack;
    write_journal(install, journal)
}

/// The relaunched process reports it is healthy: marks the swap confirmed (and sets the Windows Apps version).
/// Only the process holding the swap's handoff `token`, the swapping process itself, or any process once the
/// swapping one has exited may confirm. `Ok(None)` when there is nothing this process may confirm.
pub fn confirm(install: &Install, running: &str, token: Option<&str>) -> Result<Option<SwapJournal>> {
    let lock = lock(install, Duration::from_secs(10))?;
    Ok(confirm_locked(&lock, install, running, token, &Owner::current()))
}

fn confirm_locked(_lock: &UpdateLock, install: &Install, running: &str, token: Option<&str>, me: &Owner) -> Option<SwapJournal> {
    let mut journal = read_journal(install)?;
    if journal.to != running {
        return None;
    }
    match journal.state {
        SwapState::Confirmed => return Some(journal),
        SwapState::Swapped => {}
        SwapState::Swapping | SwapState::RolledBack => return None,
    }
    let designated = token.is_some() && journal.token.as_deref() == token;
    if !designated && (journal.other_owner_alive(me) || (journal.owner != *me && !new_files_in_place(install, &journal))) {
        return None;
    }
    mark_confirmed(install, &mut journal).ok()?;
    Some(journal)
}

fn mark_confirmed(install: &Install, journal: &mut SwapJournal) -> Result<()> {
    journal.state = SwapState::Confirmed;
    write_journal(install, journal)?;
    discard_staged(install);
    // The Windows Apps entry follows the version that is actually installed, so it changes only here.
    let _ = set_display_version(install, &journal.to);
    Ok(())
}

/// Every new file is on disk with the content the journal recorded.
fn new_files_in_place(install: &Install, journal: &SwapJournal) -> bool {
    journal.files.iter().all(|rel| journal.hashes.get(rel).is_some_and(|want| sha256_file(&install.dir.join(rel_path(rel))).is_ok_and(|got| &got == want)))
}

/// Startup tidy-up. Leaves everything alone while another process's swap is in flight. Otherwise it undoes an
/// interrupted swap, resolves one whose process exited before confirming (confirm if every new file is in place,
/// else roll back), deletes `.old-*` files of a finished one (files still locked by an exiting process stay for
/// next time), and removes abandoned staging folders and a staged version that is no longer newer. Does nothing
/// if another process holds the update lock.
pub fn cleanup(install: &Install, running: &str) {
    cleanup_as(install, running, &Owner::current());
}

fn cleanup_as(install: &Install, running: &str, me: &Owner) {
    if let Ok(lock) = lock(install, Duration::ZERO) {
        cleanup_locked(&lock, install, running, me);
    }
}

fn cleanup_locked(lock: &UpdateLock, install: &Install, running: &str, me: &Owner) {
    if let Some(mut journal) = read_journal(install)
        && !journal.other_owner_alive(me)
    {
        let mine = journal.owner == *me;
        match journal.state {
            // Our own swap is still being worked on by this process.
            SwapState::Swapping | SwapState::Swapped if mine => {}
            SwapState::Swapping => {
                let _ = rollback(lock, install, &mut journal);
            }
            SwapState::Swapped => {
                if new_files_in_place(install, &journal) {
                    let _ = mark_confirmed(install, &mut journal);
                } else {
                    let _ = rollback(lock, install, &mut journal);
                }
            }
            SwapState::Confirmed | SwapState::RolledBack => {}
        }
        if matches!(journal.state, SwapState::Confirmed | SwapState::RolledBack) {
            let old = old_files(install, &journal);
            for path in &old {
                let _ = std::fs::remove_file(path);
            }
            if old_files(install, &journal).is_empty() {
                let _ = std::fs::remove_file(install.journal_path());
            }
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

/// `.old-*` files in the folders the journal's swap touched (never anything else, such as the data folder of a
/// portable install).
fn old_files(install: &Install, journal: &SwapJournal) -> Vec<PathBuf> {
    let mut dirs = BTreeSet::new();
    dirs.insert(install.dir.clone());
    for rel in journal.files.iter().chain(&journal.obsolete) {
        if let Some(rel) = safe_entry(rel)
            && let Some(parent) = install.dir.join(rel_path(&rel)).parent()
        {
            dirs.insert(parent.to_path_buf());
        }
    }
    let mut out = Vec::new();
    for d in dirs {
        for entry in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|t| t.is_file()) && is_old_name(&entry.file_name().to_string_lossy()) {
                out.push(entry.path());
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------------------------
// Add/Remove Programs

/// Keeps the HKCU uninstall entry's DisplayVersion right, but only when the entry points at this install.
#[cfg(windows)]
pub fn set_display_version(install: &Install, version: &str) -> Result<()> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW};
    if install.kind != InstallKind::Installer {
        return Ok(());
    }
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

/// There is no uninstall-registry entry on macOS; nothing to keep in sync.
#[cfg(not(windows))]
pub fn set_display_version(_install: &Install, _version: &str) -> Result<()> {
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// Relaunch handshake

/// A named event the relaunched process sets once it has drawn its first frame.
#[cfg(windows)]
pub struct Handoff {
    pub token: String,
    event: windows_sys::Win32::Foundation::HANDLE,
}

/// POSIX counterpart of the named event: a witness file the relaunched process creates next to the handoff
/// state file (both processes derive its location from `ENV_STATE`). There is no cross-process event object on
/// POSIX; an atomic create in a directory only the user's ferro processes write to carries the same information:
/// the child ran its first frame while the token matches.
#[cfg(not(windows))]
pub struct Handoff {
    pub token: String,
}

#[cfg(windows)]
unsafe impl Send for Handoff {}

#[cfg(windows)]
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
        let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, wait_ms(timeout)) };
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

#[cfg(windows)]
impl Drop for Handoff {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.event) };
    }
}

#[cfg(not(windows))]
impl Handoff {
    pub fn new() -> Result<Self> {
        Ok(Self { token: uuid::Uuid::new_v4().simple().to_string() })
    }

    /// The witness file's path, derived from the state path the relaunch passes the child. Falls back to the
    /// system temp directory when the env var is missing (a relaunch that never started carries no signal, so
    /// the timeout path handles it the same way the Windows wait does).
    fn witness(&self) -> std::path::PathBuf {
        let base = std::env::var_os(ENV_STATE)
            .map(std::path::PathBuf::from)
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .unwrap_or_else(std::env::temp_dir);
        base.join(format!("update-confirm-{}", self.token))
    }

    /// Waits for the witness file, the child exiting, or the timeout. POSIX has no waitable handle pair, so this
    /// polls both conditions on a short interval.
    pub fn wait(&self, child: &mut std::process::Child, timeout: Duration) -> Result<()> {
        let deadline = std::time::Instant::now() + timeout;
        let witness = self.witness();
        loop {
            if witness.exists() {
                return Ok(());
            }
            if let Some(status) = child.try_wait().context("watching the new version")? {
                bail!(
                    "the new version exited during startup{}",
                    status.code().map(|c| format!(" (code {c})")).unwrap_or_default()
                );
            }
            if std::time::Instant::now() >= deadline {
                bail!("the new version didn't finish starting within {} seconds", timeout.as_secs());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn event_name(token: &str) -> Vec<u16> {
    wide(&format!("Local\\ferro-update-{token}"))
}

/// A wait timeout in milliseconds, kept below `INFINITE`.
#[cfg(windows)]
fn wait_ms(timeout: Duration) -> u32 {
    timeout.as_millis().min(u32::MAX as u128 - 1) as u32
}

/// Called by the relaunched process: tells the old one it can exit.
#[cfg(windows)]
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

/// Called by the relaunched process: creates the witness file the old one is polling for. The path is derived
/// the same way as in `Handoff::wait`; a missing state env var means there is nobody to signal.
#[cfg(not(windows))]
pub fn signal_handoff(token: &str) -> bool {
    let Some(base) = std::env::var_os(ENV_STATE).map(std::path::PathBuf::from).and_then(|p| p.parent().map(|p| p.to_path_buf())) else {
        return false;
    };
    let witness = base.join(format!("update-confirm-{token}"));
    // create_new: the first writer wins and a stale same-token file can't masquerade as a fresh confirmation
    // (tokens are random uuids, so reuse is already impossible; this also keeps the write atomic).
    std::fs::OpenOptions::new().write(true).create_new(true).open(&witness).is_ok()
}

/// Waits (bounded) for a process to exit, so its locked `.old-*` files can be deleted.
#[cfg(windows)]
pub fn wait_for_exit(pid: u32, timeout: Duration) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if process.is_null() {
            return;
        }
        WaitForSingleObject(process, wait_ms(timeout));
        CloseHandle(process);
    }
}

/// Waits (bounded) for a process to exit. There is no waitable process handle on POSIX without ptrace games, so
/// this polls `kill(pid, 0)`; the timeout granularity is the 25 ms poll.
#[cfg(unix)]
pub fn wait_for_exit(pid: u32, timeout: Duration) {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let alive = unsafe { libc::kill(pid as i32, 0) } == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        if !alive || std::time::Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Swap stamp: Unix milliseconds, unique and sortable.
pub fn stamp() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("{}{:03}", now.as_secs(), now.subsec_millis())
}

// ---------------------------------------------------------------------------------------------------------------
// Persistent check state (`<root>/update.json`)

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckState {
    /// Unix seconds of the last successful release check.
    pub last_check: u64,
    /// Unix seconds of the last attempt, successful or not.
    pub last_attempt: u64,
    /// Failed attempts since the last success; automatic retries back off.
    pub failures: u32,
    /// A version that was installed and rolled back because it didn't start (or failed its health check). It is
    /// never staged or offered again; a strictly newer release is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_version: Option<String>,
    /// Why `failed_version` was rolled back, shown in Settings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_message: Option<String>,
}

impl CheckState {
    /// True when `version` is the one that failed (or older): it must not be offered again.
    pub fn refuses(&self, version: &str) -> bool {
        self.failed_version.as_deref().is_some_and(|failed| !is_newer_version(version, failed))
    }
}

impl CheckState {
    /// Whether an automatic check is due at `now`: the channel's interval after the last success, and after a
    /// failure 5 min, then 10, 20, ... (never longer than the interval) after the last attempt.
    pub fn due(&self, interval: Duration, now: u64) -> bool {
        let interval = interval.as_secs();
        let since = |t: u64| if t > now { u64::MAX } else { now - t };
        if since(self.last_check) < interval {
            return false;
        }
        if self.failures == 0 {
            return true;
        }
        let backoff = (5 * 60u64).saturating_mul(1u64 << (self.failures - 1).min(16)).min(interval);
        since(self.last_attempt) >= backoff
    }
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
        let asset = |name: &str| Asset { name: name.into(), url: format!("https://github.com/Squidys-Tools/ferro/releases/download/{tag}/{name}"), size: None };
        Release { tag: tag.into(), version: version.clone(), prerelease: pre, assets: vec![asset(&zip), asset(SUMS_NAME), asset(SIG_NAME)] }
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
    fn staged_versions_follow_the_channel() {
        let staged = |version: &str, prerelease| Staged { version: version.into(), prerelease, files: Vec::new(), hashes: BTreeMap::new() };
        let nightly = staged("0.1.1-nightly.20261208.1", true);
        assert!(nightly.offered(Channel::Nightly, "0.1.0"));
        assert!(!nightly.offered(Channel::Stable, "0.1.0"), "a staged nightly isn't installed after switching to Stable");
        assert!(!staged("0.3.0-rc.1", false).offered(Channel::Stable, "0.1.0"));
        assert!(staged("0.2.0", false).offered(Channel::Stable, "0.1.0"));
        assert!(!staged("0.2.0", false).offered(Channel::Stable, "0.2.0"));
    }

    #[test]
    fn parses_gitcafe_release_list() {
        let json = r#"{"items":[
            {"tagName":"v0.1.1-nightly.20261208.1","draft":false,"prerelease":true,"assets":[],"githubAssets":[
                {"name":"SHA256SUMS","downloadUrl":"https://github.com/Squidys-Tools/ferro/releases/download/v0.1.1-nightly.20261208.1/SHA256SUMS","size":220},
                {"name":"SHA256SUMS.sig","downloadUrl":"https://github.com/Squidys-Tools/ferro/releases/download/v0.1.1-nightly.20261208.1/SHA256SUMS.sig","size":129},
                {"name":"ferro-0.1.1-nightly.20261208.1-setup.exe","downloadUrl":"https://github.com/Squidys-Tools/ferro/releases/download/v0.1.1-nightly.20261208.1/ferro-0.1.1-nightly.20261208.1-setup.exe","size":20335104},
                {"name":"ferro-0.1.1-nightly.20261208.1-windows-x64.zip","downloadUrl":"https://github.com/Squidys-Tools/ferro/releases/download/v0.1.1-nightly.20261208.1/ferro-0.1.1-nightly.20261208.1-windows-x64.zip","size":8061968}]},
            {"tagName":"v0.1.0","prerelease":false,"githubAssets":[
                {"name":"SHA256SUMS","downloadUrl":"https://github.com/Squidys-Tools/ferro/releases/download/v0.1.0/SHA256SUMS"},
                {"name":"ferro-0.1.0-windows-x64.zip","downloadUrl":"https://github.com/Squidys-Tools/ferro/releases/download/v0.1.0/ferro-0.1.0-windows-x64.zip"}]},
            {"tagName":"v0.0.9","draft":true,"prerelease":false},
            {"tagName":"notes","prerelease":false}
        ],"next":null}"#;
        let releases = parse_releases(json).unwrap();
        assert_eq!(releases.len(), 2);
        let assets = releases[0].installable().unwrap();
        assert_eq!(assets.zip.size, Some(8061968));
        assert!(assets.sums.url.ends_with("/SHA256SUMS"));
        assert!(assets.setup.is_some());
        // Unsigned releases are only linked.
        assert!(releases[1].installable().unwrap_err().contains("isn't signed"));
    }

    #[test]
    fn downloads_and_redirects_stay_on_release_paths() {
        let url = |s: &str| reqwest::Url::parse(s).unwrap();
        assert!(allowed_download("https://github.com/Squidys-Tools/ferro/releases/download/v1/ferro.zip", false));
        assert!(allowed_download("https://git.cafe/squidllee/ferro/releases/download/v1/ferro.zip", false));
        for bad in [
            "http://github.com/Squidys-Tools/ferro/releases/download/v1/x",
            "https://github.com/someone-else/ferro/releases/download/v1/x",
            "https://github.com/Squidys-Tools/ferro/archive/x.zip",
            "https://user@github.com/Squidys-Tools/ferro/releases/download/v1/x",
            "https://github.com:8443/Squidys-Tools/ferro/releases/download/v1/x",
            "https://github.com.evil.example/Squidys-Tools/ferro/releases/download/v1/x",
            "https://objects.githubusercontent.com/x",
            "https://evil.example/x",
            "http://127.0.0.1:9/x",
        ] {
            assert!(!allowed_download(bad, false), "{bad}");
        }
        assert!(allowed_download("http://127.0.0.1:9/x", true));
        // Redirect hops: GitHub's release storage over HTTPS only.
        assert!(allowed_redirect(&url("https://release-assets.githubusercontent.com/github-production-release-asset/1?sig=x"), false));
        assert!(allowed_redirect(&url("https://git.cafe/api/repos/squidllee/ferro/releases?limit=50"), false));
        assert!(!allowed_redirect(&url("http://release-assets.githubusercontent.com/x"), false));
        assert!(!allowed_redirect(&url("https://evil.example/x"), false));
        assert!(!allowed_redirect(&url("http://127.0.0.1:9/x"), false));
        // The endpoint override is ignored unless the build allows it.
        assert_eq!(releases_url_from(Some("http://127.0.0.1:9/r".into()), false), (RELEASES_URL.to_string(), false));
        assert_eq!(releases_url_from(Some("http://127.0.0.1:9/r".into()), true), ("http://127.0.0.1:9/r".to_string(), true));
    }

    #[test]
    fn redirect_policy_refuses_hops_off_the_allowlist() {
        // A local server that redirects to an address outside the allowlist: the client must refuse to follow it.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(2).flatten() {
                let mut stream = stream;
                let mut buf = [0u8; 1024];
                let _ = std::io::Read::read(&mut stream, &mut buf);
                let _ = std::io::Write::write_all(&mut stream, b"HTTP/1.1 302 Found\r\nLocation: http://example.com/evil\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        });
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let client = update_client(true).unwrap();
        let err = rt.block_on(client.get(format!("http://127.0.0.1:{port}/x")).send()).unwrap_err();
        assert!(err.is_redirect() || format!("{err:#}").contains("refusing a redirect"), "{err:#}");
    }

    #[test]
    fn signatures_fail_closed() {
        let sums = b"0000000000000000000000000000000000000000000000000000000000000000  ferro-0.2.0-windows-x64.zip\n";
        let keys = vec![crate::update_key::test_public_key()];
        let sig = crate::update_key::test_sign(sums);
        verify_signature(sums, &sig, &keys).unwrap();
        verify_signature(sums, &format!("{sig}\n"), &keys).unwrap();
        // Tampered list, wrong key, garbage, no keys.
        let mut tampered = sums.to_vec();
        tampered[0] = b'1';
        assert!(verify_signature(&tampered, &sig, &keys).is_err());
        assert!(verify_signature(sums, &sig, &["11".repeat(32)]).is_err());
        assert!(verify_signature(sums, "not hex", &keys).is_err());
        assert!(verify_signature(sums, &sig, &[]).unwrap_err().to_string().contains("no release signing key"));
        // Release builds never trust the test key.
        assert!(!crate::update_key::RELEASE_KEYS.contains(&crate::update_key::test_public_key().as_str()));
    }

    #[test]
    fn check_backoff() {
        let day = Duration::from_secs(24 * 60 * 60);
        let now = 1_000_000;
        assert!(CheckState::default().due(day, now));
        let ok = CheckState { last_check: now - 60, last_attempt: now - 60, failures: 0, ..Default::default() };
        assert!(!ok.due(day, now));
        // Offline: retries after 5 min, then 10, 20, ... instead of on every 5-minute tick.
        let failed = |failures, ago| CheckState { last_check: 0, last_attempt: now - ago, failures, ..Default::default() };
        assert!(!failed(1, 4 * 60).due(day, now));
        assert!(failed(1, 5 * 60).due(day, now));
        assert!(!failed(2, 9 * 60).due(day, now));
        assert!(failed(2, 10 * 60).due(day, now));
        assert!(!failed(30, 23 * 60 * 60).due(day, now));
        assert!(failed(30, 24 * 60 * 60).due(day, now), "never longer than the interval");
    }

    #[test]
    fn sums_and_entries() {
        let sums = parse_sums("ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef0123456789  ferro-1.zip\nbad line\n0000000000000000000000000000000000000000000000000000000000000000 *other.exe\n");
        assert_eq!(sums["ferro-1.zip"], "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789");
        assert!(sums.contains_key("other.exe"));
        assert_eq!(safe_entry("licenses\\a.txt").as_deref(), Some("licenses/a.txt"));
        assert_eq!(safe_entry("./ferro.exe").as_deref(), Some("ferro.exe"));
        assert_eq!(safe_entry("licenses/console.txt").as_deref(), Some("licenses/console.txt"));
        assert_eq!(safe_entry("COM10").as_deref(), Some("COM10"));
        for bad in ["../x", "/abs", "C:/x", "a/../../b", "x/..", "dir/name. ", "name.", "CON", "nul.txt", "licenses/aux", "Com1.dll", "lpt9", "com\u{b9}", "CONIN$"] {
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

    fn stage(install: &Install, zip: &Path, uninstaller: Option<&Path>) -> Result<Staged> {
        let lock = lock(install, Duration::from_secs(5)).unwrap();
        stage_zip(&lock, install, zip, "0.2.0", false, uninstaller)
    }

    fn do_swap(install: &Install, staged: &Staged, stamp: &str, owner: Owner, token: Option<&str>) -> Result<SwapJournal> {
        let lock = lock(install, Duration::from_secs(5)).unwrap();
        swap(&lock, install, staged, "0.1.0", stamp, owner, token)
    }

    fn do_rollback(install: &Install, journal: &mut SwapJournal) -> Result<()> {
        let lock = lock(install, Duration::from_secs(5)).unwrap();
        rollback(&lock, install, journal)
    }

    /// The swapping process (this test process).
    fn me() -> Owner {
        Owner::current()
    }

    /// A ferro process other than the swapping one.
    fn stranger() -> Owner {
        Owner { pid: u32::MAX - 1, created: 1 }
    }

    /// A swapping process that has exited.
    fn dead() -> Owner {
        Owner { pid: std::process::id(), created: 1 }
    }

    fn assert_old(dir: &Path) {
        for f in REQUIRED_FILES {
            assert_eq!(std::fs::read_to_string(dir.join(f)).unwrap(), format!("{f} 0.1.0"), "{f}");
        }
    }

    fn assert_new(dir: &Path) {
        assert_eq!(std::fs::read_to_string(dir.join("ferro-ui.exe")).unwrap(), "ui 0.2.0");
        assert_eq!(std::fs::read_to_string(dir.join("ferro.dll")).unwrap(), "dll 0.2.0");
        assert_eq!(std::fs::read_to_string(dir.join("ferro.exe")).unwrap(), "cli 0.2.0");
    }

    /// A temp root with a 0.1.0 install in `Ferro/`.
    fn installed(name: &str, kind: InstallKind) -> (PathBuf, PathBuf, Install) {
        let root = temp(name);
        let dir = root.join("Ferro");
        std::fs::create_dir_all(&dir).unwrap();
        let install = fake_install(&dir, "0.1.0", kind);
        (root, dir, install)
    }

    fn setup(name: &str, kind: InstallKind) -> (PathBuf, PathBuf, Install, Staged) {
        let (root, dir, install) = installed(name, kind);
        let staged = stage(&install, &new_zip(&root), None).unwrap();
        (root, dir, install, staged)
    }

    /// A swap whose process has since exited.
    fn swapped_by_dead_owner(name: &str, stamp: &str) -> (PathBuf, PathBuf, Install, SwapJournal) {
        let (root, dir, install, staged) = setup(name, InstallKind::Portable);
        let mut journal = do_swap(&install, &staged, stamp, me(), Some("t")).unwrap();
        journal.owner = dead();
        write_journal(&install, &journal).unwrap();
        (root, dir, install, journal)
    }

    #[test]
    fn stage_swap_confirm_and_cleanup() {
        let (root, dir, install) = installed("swap", InstallKind::Installer);
        let setup_exe = root.join("ferro-0.2.0-setup.exe");
        std::fs::write(&setup_exe, "setup 0.2.0").unwrap();
        let staged = stage(&install, &new_zip(&root), Some(&setup_exe)).unwrap();
        assert!(staged.files.contains(&".ferro-install.json".to_string()));
        assert!(staged.files.contains(&"uninstall.exe".to_string()));
        assert_eq!(staged.hashes.len(), staged.files.len());
        assert_eq!(super::staged(&install).unwrap(), staged);

        let journal = do_swap(&install, &staged, "100", me(), Some("token")).unwrap();
        assert_eq!(journal.state, SwapState::Swapped);
        assert_eq!(journal.owner, me());
        assert_new(&dir);
        assert_eq!(std::fs::read_to_string(dir.join("ferro-ui.exe.old-100")).unwrap(), "ferro-ui.exe 0.1.0");
        assert!(!dir.join("licenses/old-only.txt").exists());
        assert!(dir.join("licenses/old-only.txt.old-100").exists());
        assert!(dir.join("licenses/new.txt").exists());
        assert_eq!(install.recorded_version().as_deref(), Some("0.2.0"));
        // The uninstaller is updated with the rest (setup.exe doubles as uninstall.exe).
        assert_eq!(std::fs::read_to_string(dir.join("uninstall.exe")).unwrap(), "setup 0.2.0");
        let manifest: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join(INSTALL_MANIFEST)).unwrap()).unwrap();
        assert!(manifest["files"].as_array().unwrap().iter().any(|f| f == "uninstall.exe"));
        // A second swap is refused while the first one waits for confirmation.
        assert!(do_swap(&install, &staged, "101", me(), None).is_err());
        // Unconfirmed: cleanup by the swapping process itself keeps everything.
        cleanup_as(&install, "0.1.0", &me());
        assert!(dir.join("ferro-ui.exe.old-100").exists());

        // Only the relaunched process holding the token may confirm while the owner runs.
        {
            let lock = lock(&install, Duration::from_secs(5)).unwrap();
            assert!(confirm_locked(&lock, &install, "0.2.0", Some("wrong"), &stranger()).is_none());
            assert!(confirm_locked(&lock, &install, "0.1.0", Some("token"), &stranger()).is_none(), "only the new version confirms");
            assert!(confirm_locked(&lock, &install, "0.2.0", Some("token"), &stranger()).is_some());
        }
        assert_eq!(read_journal(&install).unwrap().state, SwapState::Confirmed);
        // The owner is still alive: its old files stay until it has exited.
        cleanup_as(&install, "0.2.0", &stranger());
        assert!(dir.join("ferro-ui.exe.old-100").exists());
        let mut j = read_journal(&install).unwrap();
        j.owner = dead();
        write_journal(&install, &j).unwrap();
        cleanup_as(&install, "0.2.0", &stranger());
        assert!(old_files(&install, &j).is_empty());
        assert!(!install.journal_path().exists());
        let _ = std::fs::remove_dir_all(root);
    }

    /// Review finding 1: another ferro process started during the restart wait used to confirm the swap and delete
    /// the `.old-*` files, after which rollback restored nothing but still reported success.
    #[test]
    fn other_process_cannot_resolve_a_swap_in_flight() {
        let (root, dir, install, staged) = setup("inflight", InstallKind::Portable);
        let mut journal = do_swap(&install, &staged, "150", me(), Some("token")).unwrap();
        // A second window (new version, no token) starts, cleans up and confirms its first frame.
        cleanup_as(&install, "0.2.0", &stranger());
        {
            let lock = lock(&install, Duration::from_secs(5)).unwrap();
            assert!(confirm_locked(&lock, &install, "0.2.0", None, &stranger()).is_none());
        }
        assert_eq!(read_journal(&install).unwrap().state, SwapState::Swapped);
        assert!(dir.join("ferro-ui.exe.old-150").exists());
        // The new version then fails to start: the owner's rollback restores the old files.
        do_rollback(&install, &mut journal).unwrap();
        assert_old(&dir);
        assert_eq!(read_journal(&install).unwrap().state, SwapState::RolledBack);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn rollback_refuses_when_an_old_file_is_missing() {
        let (root, dir, install, staged) = setup("missing-old", InstallKind::Portable);
        let mut journal = do_swap(&install, &staged, "160", me(), None).unwrap();
        std::fs::remove_file(dir.join("ferro.dll.old-160")).unwrap();
        let err = do_rollback(&install, &mut journal).unwrap_err();
        assert!(err.to_string().contains("ferro.dll"), "{err:#}");
        // Nothing moved and the journal still says Swapped.
        assert_new(&dir);
        assert!(dir.join("ferro-ui.exe.old-160").exists());
        assert_eq!(read_journal(&install).unwrap().state, SwapState::Swapped);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn update_lock_is_exclusive_across_handles() {
        let (root, dir, install, _staged) = setup("lock", InstallKind::Portable);
        let held = lock(&install, Duration::ZERO).unwrap();
        assert!(lock(&install, Duration::from_millis(100)).is_err());
        // Cleanup does nothing while someone else holds the lock.
        std::fs::create_dir_all(install.update_dir().join("staging-x")).unwrap();
        cleanup_as(&install, "0.1.0", &stranger());
        assert!(install.update_dir().join("staging-x").exists());
        drop(held);
        cleanup_as(&install, "0.1.0", &stranger());
        assert!(!install.update_dir().join("staging-x").exists());
        assert!(dir.join("ferro.exe").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    /// Review finding 3: a `Swapped` journal whose process died is resolved from what is on disk.
    #[test]
    fn dead_owner_swaps_are_resolved_from_disk() {
        // Every new file in place: confirmed, even by the old version still running elsewhere.
        let (root, dir, install, journal) = swapped_by_dead_owner("dead-complete", "170");
        cleanup_as(&install, "0.1.0", &stranger());
        assert_new(&dir);
        assert!(!install.journal_path().exists(), "confirmed and tidied");
        assert!(old_files(&install, &journal).is_empty());
        let _ = std::fs::remove_dir_all(root);

        // A new file was changed afterwards (mixed old/new): rolled back instead of confirmed.
        let (root, dir, install, _) = swapped_by_dead_owner("dead-mixed", "171");
        std::fs::write(dir.join("ferro.dll"), "something else").unwrap();
        cleanup_as(&install, "0.1.0", &stranger());
        assert_old(&dir);
        assert!(!install.journal_path().exists());
        // And a swap blocked by it can now run.
        let staged = super::staged(&install).unwrap();
        assert_eq!(do_swap(&install, &staged, "172", me(), None).unwrap().state, SwapState::Swapped);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn rollback_restores_old_files() {
        let (root, dir, install, staged) = setup("rollback", InstallKind::Portable);
        let mut journal = do_swap(&install, &staged, "200", me(), None).unwrap();
        do_rollback(&install, &mut journal).unwrap();
        assert_old(&dir);
        assert!(!dir.join("licenses/new.txt").exists(), "a file only the new version had is removed again");
        assert!(old_files(&install, &journal).is_empty());
        // The staged payload is back, so the update can be retried.
        assert!(super::staged(&install).is_some());
        let journal = do_swap(&install, &staged, "201", me(), None).unwrap();
        assert_eq!(journal.state, SwapState::Swapped);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn failed_rename_rolls_back_everything() {
        let (root, dir, install, staged) = setup("locked", InstallKind::Portable);
        // ferro.exe sorts after ferro.dll and ferro-ui.exe, so blocking its rename exercises the rollback with some
        // files already swapped. The obstruction is platform-shaped (see `testutil::HeldFile`): Windows holds the
        // file open without delete sharing; macOS marks it user-immutable, which blocks the rename the same way.
        #[cfg(windows)]
        let locked = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().read(true).share_mode(1).open(dir.join("ferro.exe")).unwrap()
        };
        #[cfg(unix)]
        let locked = crate::testutil::HeldFile::hold(&dir.join("ferro.exe"));
        let err = do_swap(&install, &staged, "300", me(), None).unwrap_err();
        assert!(format!("{err:#}").contains("nothing was changed"), "{err:#}");
        drop(locked);
        assert_old(&dir);
        assert_eq!(read_journal(&install).unwrap().state, SwapState::RolledBack);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn interrupted_swap_is_rolled_back_on_start() {
        let (root, dir, install, staged) = setup("crash", InstallKind::Portable);
        let mut journal = do_swap(&install, &staged, "400", me(), None).unwrap();
        journal.state = SwapState::Swapping; // as if the process died mid-swap
        journal.owner = dead();
        write_journal(&install, &journal).unwrap();
        cleanup(&install, "0.1.0");
        assert_old(&dir);
        assert!(old_files(&install, &journal).is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn unsafe_or_incomplete_zips_are_refused() {
        let (root, _dir, install) = installed("zips", InstallKind::Portable);
        let base = [("ferro-ui.exe", &b"x"[..]), ("ferro.dll", b"x"), ("ferro.exe", b"x")];
        for (name, extra) in [
            ("escape.zip", vec![("../evil.txt", &b"x"[..])]),
            ("missing.zip", vec![]),
            ("reserved.zip", vec![(".ferro-update/swap.json", &b"x"[..])]),
            ("uninstaller.zip", vec![("Uninstall.exe", &b"x"[..])]),
            ("case-duplicate.zip", vec![("FERRO.EXE", &b"evil"[..])]),
            ("dir-collision.zip", vec![("licenses", &b"x"[..]), ("LICENSES/a.txt", b"x")]),
            ("device.zip", vec![("licenses/CON.txt", &b"x"[..])]),
        ] {
            let mut files: Vec<(&str, &[u8])> = if name == "missing.zip" { vec![base[0], base[2]] } else { base.to_vec() };
            files.extend(extra);
            let zip = root.join(name);
            write_zip(&zip, &files);
            assert!(stage(&install, &zip, None).is_err(), "{name}");
        }
        assert!(!root.join("evil.txt").exists());
        assert!(staged(&install).is_none());
        let leftovers: Vec<_> = std::fs::read_dir(install.update_dir()).unwrap().flatten().filter(|e| e.file_name() != "lock").collect();
        assert!(leftovers.is_empty(), "staging folders are removed on failure: {leftovers:?}");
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
        let root = temp("detect");
        assert!(detect_install_as(&root, true).is_err(), "not an install");
        let install = fake_install(&root, "0.1.0", InstallKind::Portable);
        assert_eq!(detect_install_as(&root, true).unwrap(), install);
        // Without the compile-time release marker nothing updates, wherever it runs from.
        assert!(detect_install_as(&root, false).unwrap_err().contains("development build"));
        if !RELEASE_BUILD {
            assert!(detect_install(&root).is_err());
        }
        let _ = std::fs::remove_dir_all(root);
    }
}
