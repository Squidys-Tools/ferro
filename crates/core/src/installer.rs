//! Forge-style installer profiles (Forge and NeoForge).
//!
//! Modern installers carry an `install_profile.json` whose processors patch the vanilla client jar. Running them is
//! expensive, so the result is cached per Minecraft/loader version; the patched jar lives in the shared Maven-style
//! `libraries/` tree and every later instance reuses it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha1::Digest;

use crate::download::{self, Download, ProgressFn, Verify};
use crate::instance::{LoaderKind, version_component};
use crate::meta::{self, Artifact, Library, VersionJson, read_json, write_json};
use crate::paths::Paths;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const EXECUTABLE_HOSTS: &[&str] = &[
    "maven.neoforged.net",
    "maven.minecraftforge.net",
    "libraries.minecraft.net",
    "maven.fabricmc.net",
    "maven.quiltmc.org",
    "piston-data.mojang.com",
    "piston-meta.mojang.com",
    "launcher.mojang.com",
    "launchermeta.mojang.com",
    "resources.download.minecraft.net",
];
static INSTALL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub struct InstalledLoader {
    pub version: VersionJson,
    /// Runtime files the version JSON doesn't reference itself (the patched client jar on modern installers).
    pub extra_files: Vec<PathBuf>,
}

#[derive(Clone, Copy)]
pub(crate) struct InstallRequest<'a> {
    pub kind: LoaderKind,
    pub minecraft: &'a str,
    pub loader: &'a str,
    pub java: &'a Path,
    pub minecraft_jar: &'a Path,
}

#[derive(Debug, Deserialize)]
struct InstallProfile {
    spec: Option<u32>,
    version: Option<String>,
    minecraft: Option<String>,
    json: Option<String>,
    path: Option<String>,
    install: Option<LegacyInstall>,
    #[serde(rename = "versionInfo")]
    version_info: Option<Box<VersionJson>>,
    #[serde(default)]
    libraries: Vec<Library>,
    #[serde(default)]
    data: HashMap<String, DataFile>,
    #[serde(default)]
    processors: Vec<Processor>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyInstall {
    target: String,
    path: String,
    file_path: String,
    minecraft: String,
}

#[derive(Debug, Deserialize)]
struct DataFile {
    client: String,
}

#[derive(Debug, Deserialize)]
struct Processor {
    #[serde(default)]
    sides: Vec<String>,
    jar: String,
    #[serde(default)]
    classpath: Vec<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    outputs: HashMap<String, String>,
    mainclass: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct InstallCache {
    format: u32,
    version: VersionJson,
    files: Vec<CachedFile>,
}

#[derive(Debug, Serialize, Deserialize)]
struct CachedFile {
    rel: String,
    sha1: String,
}

fn cache_path(paths: &Paths, kind: LoaderKind, minecraft: &str, loader: &str) -> PathBuf {
    paths.meta().join("loaders").join(format!(
        "{}-{loader}-{minecraft}.install.json",
        kind.as_str()
    ))
}

fn installer_url(kind: LoaderKind, minecraft: &str, loader: &str) -> String {
    let loader = meta::url_path_segment(loader);
    match kind {
        LoaderKind::NeoForge => format!(
            "https://maven.neoforged.net/releases/net/neoforged/neoforge/{loader}/neoforge-{loader}-installer.jar"
        ),
        LoaderKind::Forge => {
            let full = format!("{}-{loader}", meta::url_path_segment(minecraft));
            format!(
                "https://maven.minecraftforge.net/net/minecraftforge/forge/{full}/forge-{full}-installer.jar"
            )
        }
        _ => unreachable!("installer loaders only"),
    }
}

fn cache_valid(paths: &Paths, path: &Path) -> Option<InstalledLoader> {
    let cache: InstallCache = read_json(path).ok()?;
    if cache.format != 3 || version_component("loader profile", &cache.version.id).is_err() {
        return None;
    }
    let mut files = Vec::new();
    for file in &cache.files {
        let path = paths.libraries().join(&file.rel);
        if !path.is_file() || download::sha1_file(&path).ok()?.ne(&file.sha1) {
            return None;
        }
        files.push(path);
    }
    Some(InstalledLoader {
        version: cache.version,
        extra_files: files,
    })
}

fn uses_client_processors(profile: &InstallProfile) -> bool {
    profile.processors.iter().any(|p| p.sides.is_empty() || p.sides.iter().any(|s| s == "client"))
}

/// Downloads and runs a Forge/NeoForge installer, or returns its cached result.
pub(crate) async fn install(paths: &Paths, request: &InstallRequest<'_>, progress: &ProgressFn) -> Result<InstalledLoader> {
    let InstallRequest { kind, minecraft, loader, java, minecraft_jar } = *request;
    version_component("Minecraft", minecraft)?;
    version_component(kind.as_str(), loader)?;
    let cache_path = cache_path(paths, kind, minecraft, loader);
    if let Some(cached) = cache_valid(paths, &cache_path) {
        return Ok(cached);
    }
    // Two instances with the same loader often launch together; only the first one runs the processors.
    let _guard = INSTALL_LOCK.lock().await;
    if let Some(cached) = cache_valid(paths, &cache_path) {
        return Ok(cached);
    }

    let http = executable_client();
    let url = installer_url(kind, minecraft, loader);
    let file_name = url.rsplit('/').next().expect("url has a file name");
    let installer = paths.meta().join("installers").join(format!(
        "{}-{minecraft}-{loader}-{file_name}",
        kind.as_str()
    ));
    let sha1 = sha1_sidecar(http, &url).await?;
    http.ensure_all(
        "loader installer",
        vec![Download {
            url: url.clone(),
            path: installer.clone(),
            sha1: Some(sha1),
            sha512: None,
            size: None,
            max_size: None,
        }],
        Verify::Hash,
        1,
        progress,
    )
    .await?;

    let mut archive = zip::ZipArchive::new(std::fs::File::open(&installer)?)
        .with_context(|| format!("reading {}", installer.display()))?;
    let profile: InstallProfile = read_zip_json(&mut archive, "install_profile.json")?;
    let legacy = profile.install.as_ref();
    let profile_minecraft = legacy
        .map(|l| l.minecraft.as_str())
        .or(profile.minecraft.as_deref())
        .context("installer does not say its Minecraft version")?;
    let profile_version = legacy
        .map(|l| l.target.as_str())
        .or(profile.version.as_deref())
        .unwrap_or(file_name);
    if profile_minecraft != minecraft {
        bail!("{profile_version} is for Minecraft {profile_minecraft}, not {minecraft}");
    }
    let mut version: VersionJson = if let Some(info) = profile.version_info.as_ref() {
        (**info).clone()
    } else {
        let json = profile.json.as_deref().context("installer does not name its version json")?;
        let json_name = json.trim_start_matches('/');
        read_zip_json(&mut archive, json_name).with_context(|| format!("{file_name} has no usable {json_name}"))?
    };
    version_component("loader profile", &version.id)?;

    if let Some(legacy) = legacy {
        extract_legacy_universal(&mut archive, paths, legacy)?;
    }
    extract_embedded_libraries(&mut archive, paths, &profile, &version)?;
    let extra_files = if uses_client_processors(&profile) {
        let mut files = run_processors(
            http,
            paths,
            &installer,
            &profile,
            java,
            minecraft_jar,
            progress,
        )
        .await?;
        for coord in runtime_profile_jars(&profile, &version).into_iter().chain(embedded_version_jars(&version)) {
            let path = paths.libraries().join(meta::maven_path(&coord)?);
            if !path.is_file() {
                bail!("installer did not provide runtime library {}", path.display());
            }
            files.push(path);
        }
        files.sort();
        files.dedup();
        files
    } else if let Some(legacy) = legacy {
        legacy_files(paths, &legacy.path)?
    } else {
        match profile.spec {
            Some(0) => {
                let coord = profile.path.as_deref().context("legacy installer does not name its forge artifact")?;
                legacy_files(paths, coord)?
            }
            spec => bail!(
                "{} uses unsupported installer spec {}",
                profile_version,
                spec.map_or_else(|| "pre-1.8".to_string(), |s| s.to_string())
            ),
        }
    };

    let mut files = Vec::new();
    for path in &extra_files {
        let rel = path
            .strip_prefix(paths.libraries())
            .ok()
            .and_then(|p| p.to_str())
            .context("loader output outside libraries")?
            .replace('\\', "/");
        files.push(CachedFile {
            rel,
            sha1: download::sha1_file(path)?,
        });
    }
    write_json(
        &cache_path,
        &InstallCache {
            format: 3,
            version: version.clone(),
            files,
        },
    )?;
    version
        .inherits_from
        .get_or_insert_with(|| minecraft.to_string());
    Ok(InstalledLoader {
        version,
        extra_files,
    })
}

fn valid_sha1(hash: &str) -> bool {
    hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse_sha1_sidecar(text: &str) -> Option<String> {
    let hash = text.split_whitespace().next()?.trim();
    valid_sha1(hash).then(|| hash.to_string())
}

async fn sha1_sidecar(http: &ExecutableClient, url: &str) -> Result<String> {
    let sidecar = format!("{url}.sha1");
    let safe = download::redacted_url(&sidecar);
    let text = http.text(&sidecar).await.with_context(|| format!("fetching {safe}"))?;
    parse_sha1_sidecar(&text).with_context(|| format!("{safe} does not contain a valid sha1"))
}

fn embedded_sha1(artifact: &Artifact) -> Result<Option<String>> {
    let Some(sha1) = &artifact.sha1 else { return Ok(None) };
    if valid_sha1(sha1) {
        return Ok(Some(sha1.clone()));
    }
    bail!("{} has invalid sha1 `{sha1}`", download::redacted_url(&artifact.url));
}

fn executable_url_allowed(url: &reqwest::Url) -> bool {
    url.scheme() == "https" && url.host_str().is_some_and(|host| EXECUTABLE_HOSTS.contains(&host))
}

fn validate_executable_url(url: &str) -> Result<()> {
    let safe = download::redacted_url(url);
    let parsed = reqwest::Url::parse(url).with_context(|| format!("invalid executable download URL `{safe}`"))?;
    if !executable_url_allowed(&parsed) {
        bail!("unsupported executable download URL `{safe}`");
    }
    Ok(())
}

/// HTTP client for files the game or an installer will execute or load. Every request method validates the
/// initial URL, and the underlying client validates every redirect target.
pub(crate) struct ExecutableClient {
    inner: reqwest::Client,
}

impl ExecutableClient {
    pub(crate) async fn ensure_all(
        &self,
        stage: &str,
        items: Vec<Download>,
        verify: Verify,
        concurrency: usize,
        progress: &ProgressFn,
    ) -> Result<()> {
        for item in &items {
            validate_executable_url(&item.url)?;
        }
        download::ensure_all(&self.inner, stage, items, verify, concurrency, progress).await
    }

    pub(crate) async fn get_json<T: serde::de::DeserializeOwned>(&self, url: &str) -> Result<T> {
        validate_executable_url(url)?;
        download::get_json(&self.inner, url).await
    }

    pub(crate) async fn get_json_sha1<T: serde::de::DeserializeOwned>(&self, url: &str, sha1: &str) -> Result<T> {
        validate_executable_url(url)?;
        download::get_json_sha1(&self.inner, url, sha1).await
    }

    async fn text(&self, url: &str) -> Result<String> {
        validate_executable_url(url)?;
        download::get_text(&self.inner, url).await
    }
}

pub(crate) fn executable_client() -> &'static ExecutableClient {
    static CLIENT: OnceLock<ExecutableClient> = OnceLock::new();
    CLIENT.get_or_init(|| {
        let inner = download::client_builder()
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                let url = attempt.url().clone();
                if executable_url_allowed(&url) {
                    reqwest::redirect::Policy::default().redirect(attempt)
                } else {
                    attempt.error(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!("unsupported executable redirect target `{}`", download::redacted_url(url.as_str())),
                    ))
                }
            }))
            .build()
            .expect("http client");
        ExecutableClient { inner }
    })
}

fn read_zip_json<T: serde::de::DeserializeOwned>(
    archive: &mut zip::ZipArchive<std::fs::File>,
    name: &str,
) -> Result<T> {
    let mut entry = archive
        .by_name(name)
        .with_context(|| format!("missing {name}"))?;
    let mut bytes = Vec::new();
    std::io::copy(&mut entry, &mut bytes)?;
    serde_json::from_slice(&bytes).with_context(|| format!("parsing {name}"))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp = path.to_path_buf().into_os_string();
    tmp.push(".part");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn zip_member_path(value: &str) -> Result<(String, PathBuf)> {
    let mut name = value.trim_start_matches('/');
    while let Some(rest) = name.strip_prefix("./") {
        name = rest;
    }
    meta::contained_path(name)?;
    let zip_name = name.replace('\\', "/");
    Ok((zip_name.clone(), PathBuf::from(zip_name)))
}

/// Early installers carry the universal jar at the archive root; it becomes the plain forge artifact in `libraries/`.
fn extract_legacy_universal(
    archive: &mut zip::ZipArchive<std::fs::File>,
    paths: &Paths,
    legacy: &LegacyInstall,
) -> Result<()> {
    let target = paths.libraries().join(meta::maven_path(&legacy.path)?);
    let mut entry = archive
        .by_name(&legacy.file_path)
        .with_context(|| format!("installer is missing {}", legacy.file_path))?;
    let mut bytes = Vec::new();
    std::io::copy(&mut entry, &mut bytes)?;
    write_atomic(&target, &bytes)
}

/// Spec-0 installers embed the universal jar (and sometimes other artifacts) under `maven/` because their version
/// JSON has no downloadable URL for it.
fn extract_embedded_libraries(
    archive: &mut zip::ZipArchive<std::fs::File>,
    paths: &Paths,
    profile: &InstallProfile,
    version: &VersionJson,
) -> Result<()> {
    let mut coords = Vec::new();
    coords.extend(profile.libraries.iter().map(|l| l.name.clone()));
    coords.extend(version.libraries.iter().map(|l| l.name.clone()));
    coords.sort();
    coords.dedup();
    for coord in coords {
        let rel = meta::maven_path(&coord)?;
        let source = format!("maven/{rel}");
        let target = paths.libraries().join(&rel);
        let wanted = version
            .libraries
            .iter()
            .chain(profile.libraries.iter())
            .find(|l| l.name == coord)
            .and_then(|l| l.downloads.as_ref())
            .and_then(|d| d.artifact.as_ref())
            .and_then(|a| a.sha1.clone());
        if target.is_file()
            && wanted.as_ref().is_none_or(|sha| {
                download::sha1_file(&target).is_ok_and(|h| h.eq_ignore_ascii_case(sha))
            })
        {
            continue;
        }
        let Ok(mut entry) = archive.by_name(&source) else {
            continue;
        };
        let mut bytes = Vec::new();
        std::io::copy(&mut entry, &mut bytes)?;
        if let Some(sha) =
            wanted.filter(|sha| !sha.eq_ignore_ascii_case(&hex::encode(sha1::Sha1::digest(&bytes))))
        {
            bail!("embedded {coord} has the wrong sha1 (expected {sha})");
        }
        write_atomic(&target, &bytes)?;
    }
    Ok(())
}

fn legacy_files(paths: &Paths, coord: &str) -> Result<Vec<PathBuf>> {
    let path = paths.libraries().join(meta::maven_path(coord)?);
    if !path.is_file() {
        bail!("legacy installer did not provide {}", path.display());
    }
    Ok(vec![path])
}

async fn run_processors(
    http: &ExecutableClient,
    paths: &Paths,
    installer: &Path,
    profile: &InstallProfile,
    java: &Path,
    minecraft_jar: &Path,
    progress: &ProgressFn,
) -> Result<Vec<PathBuf>> {
    // Everything a processor can need is in the profile's library list, including the processor jars themselves.
    let mut downloads = Vec::new();
    for lib in &profile.libraries {
        if let Some(artifact) = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref()) {
            if artifact.url.is_empty() {
                continue;
            }
            let sha1 = embedded_sha1(artifact)?;
            let rel = match &artifact.path {
                Some(path) => meta::contained_path(path)?,
                None => PathBuf::from(meta::maven_path(&lib.name)?),
            };
            downloads.push(Download {
                url: artifact.url.clone(),
                path: paths.libraries().join(rel),
                sha1,
                sha512: None,
                size: artifact.size,
                max_size: None,
            });
        }
    }
    http.ensure_all(
        "loader libraries",
        downloads,
        Verify::Hash,
        12,
        progress,
    )
    .await?;

    let temp =
        std::env::temp_dir().join(format!("ferro-installer-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&temp)?;
    let result = run_processors_in(
        paths,
        installer,
        profile,
        java,
        minecraft_jar,
        &temp,
        progress,
    )
    .await;
    let _ = std::fs::remove_dir_all(&temp);
    result
}

async fn run_processors_in(
    paths: &Paths,
    installer: &Path,
    profile: &InstallProfile,
    java: &Path,
    minecraft_jar: &Path,
    temp: &Path,
    progress: &ProgressFn,
) -> Result<Vec<PathBuf>> {
    let libraries = paths.libraries();
    let mut data = HashMap::new();
    {
        let mut archive = zip::ZipArchive::new(std::fs::File::open(installer)?)?;
        for (key, file) in &profile.data {
            let value = file.client.as_str();
            let resolved = if value.starts_with('[') && value.ends_with(']') {
                libraries
                    .join(meta::maven_path(&value[1..value.len() - 1])?)
                    .display()
                    .to_string()
            } else if value.starts_with('\'') && value.ends_with('\'') {
                value[1..value.len() - 1].to_string()
            } else {
                let (name, rel) = zip_member_path(value)?;
                let target = temp.join(rel);
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut entry = archive
                    .by_name(&name)
                    .with_context(|| format!("installer is missing {name}"))?;
                let mut bytes = Vec::new();
                std::io::copy(&mut entry, &mut bytes)?;
                std::fs::write(&target, bytes)?;
                target.display().to_string()
            };
            data.insert(key.clone(), resolved);
        }
    }
    for (key, value) in [
        ("SIDE", "client".to_string()),
        ("MINECRAFT_JAR", minecraft_jar.display().to_string()),
        ("MINECRAFT_VERSION", profile.minecraft.clone().expect("modern installers name their Minecraft version")),
        ("ROOT", paths.root.display().to_string()),
        ("INSTALLER", installer.display().to_string()),
        ("LIBRARY_DIR", libraries.display().to_string()),
    ] {
        data.insert(key.to_string(), value);
    }

    let processors: Vec<&Processor> = profile
        .processors
        .iter()
        .filter(|p| p.sides.is_empty() || p.sides.iter().any(|s| s == "client"))
        .collect();
    for (index, processor) in processors.iter().enumerate() {
        progress("loader processors", index as u64, processors.len() as u64);
        let outputs = processor
            .outputs
            .iter()
            .map(|(key, value)| {
                let key =
                    artifact_path(key, &libraries).unwrap_or_else(|| substitute_tokens(key, &data));
                (key, substitute_tokens(value, &data))
            })
            .collect::<Vec<_>>();
        if !outputs.is_empty() && outputs_valid(&outputs)? {
            continue;
        }

        let jar = libraries.join(meta::maven_path(&processor.jar)?);
        if !jar.is_file() {
            bail!("missing processor jar {}", jar.display());
        }
        let main_class = match &processor.mainclass {
            Some(main) => main.clone(),
            None => main_class(&jar)
                .with_context(|| format!("reading the main class of {}", jar.display()))?,
        };
        let mut classpath = vec![jar.clone()];
        for dep in &processor.classpath {
            let dep = libraries.join(meta::maven_path(dep)?);
            if !dep.is_file() {
                bail!("missing processor dependency {}", dep.display());
            }
            classpath.push(dep);
        }
        let args: Vec<String> = processor
            .args
            .iter()
            .map(|arg| {
                artifact_path(arg, &libraries).unwrap_or_else(|| substitute_tokens(arg, &data))
            })
            .collect();
        let cp = classpath
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(crate::sys::CLASSPATH_SEPARATOR.to_string().as_str());
        let mut command = tokio::process::Command::new(java);
        command
            .arg("-cp")
            .arg(cp)
            .arg(&main_class)
            .args(&args)
            .stdin(std::process::Stdio::null());
        // Windows-only console suppression; there is no console window on POSIX.
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);
        let output = command
            .output()
            .await
            .with_context(|| format!("running installer processor {}", processor.jar))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let text = if stderr.trim().is_empty() {
                stdout
            } else {
                stderr
            };
            bail!(
                "installer processor {} failed with {}: {}",
                processor.jar,
                output.status,
                tail(&text, 1200)
            );
        }
        validate_outputs(&outputs)?;
    }
    progress(
        "loader processors",
        processors.len() as u64,
        processors.len() as u64,
    );

    let files = runtime_data_paths(&libraries, profile)?;
    let patched = files[0].clone();
    for path in &files {
        if !path.is_file() {
            bail!("installer processors did not produce {}", path.display());
        }
    }
    if let Some(expected) = data.get("PATCHED_SHA") {
        let actual = download::sha1_file(&patched)?;
        if !actual.eq_ignore_ascii_case(expected) {
            let _ = std::fs::remove_file(&patched);
            bail!(
                "{} has sha1 {actual}, expected {expected}",
                patched.display()
            );
        }
    }
    Ok(files)
}

fn runtime_data_paths(libraries: &Path, profile: &InstallProfile) -> Result<Vec<PathBuf>> {
    let mut files = vec![data_artifact_path(
        libraries,
        profile.data.get("PATCHED").context("modern installer has no PATCHED output")?,
        "PATCHED",
    )?];
    for key in ["MC_SRG", "MC_EXTRA"] {
        if let Some(file) = profile.data.get(key) {
            files.push(data_artifact_path(libraries, file, key)?);
        }
    }
    Ok(files)
}

fn data_artifact_path(libraries: &Path, file: &DataFile, key: &str) -> Result<PathBuf> {
    let coord = file
        .client
        .strip_prefix('[')
        .and_then(|p| p.strip_suffix(']'))
        .with_context(|| format!("{key} is not a maven coordinate"))?;
    Ok(libraries.join(meta::maven_path(coord)?))
}

fn coordinate_without_extension(coord: &str) -> &str {
    coord.split_once('@').map_or(coord, |(coord, _)| coord)
}

fn coordinate_extension(coord: &str) -> &str {
    coord.split_once('@').map_or("jar", |(_, ext)| ext)
}

fn embedded_version_jars(version: &VersionJson) -> Vec<String> {
    version
        .libraries
        .iter()
        .filter(|l| l.downloads.as_ref().and_then(|d| d.artifact.as_ref()).is_some_and(|a| a.url.is_empty()))
        .map(|l| l.name.clone())
        .collect()
}

fn runtime_profile_jars(profile: &InstallProfile, version: &VersionJson) -> Vec<String> {
    let version_libs: std::collections::HashSet<_> = version
        .libraries
        .iter()
        .filter(|l| l.downloads.as_ref().and_then(|d| d.artifact.as_ref()).is_none_or(|a| !a.url.is_empty()))
        .map(|l| meta::library_key(&l.name))
        .collect();
    let processor_coords: std::collections::HashSet<_> = profile
        .processors
        .iter()
        .flat_map(|p| std::iter::once(&p.jar).chain(p.classpath.iter()))
        .map(|coord| coordinate_without_extension(coord).to_string())
        .collect();
    let mut runtime: Vec<_> = profile
        .libraries
        .iter()
        .map(|l| &l.name)
        .filter(|coord| coordinate_extension(coord) == "jar")
        .filter(|coord| !version_libs.contains(&meta::library_key(coord)))
        .filter(|coord| !processor_coords.contains(coordinate_without_extension(coord)))
        .cloned()
        .collect();
    runtime.sort();
    runtime.dedup();
    runtime
}

fn artifact_path(arg: &str, libraries: &Path) -> Option<String> {
    arg.strip_prefix('[')
        .and_then(|a| a.strip_suffix(']'))
        .and_then(|coord| meta::maven_path(coord).ok())
        .map(|rel| libraries.join(rel).display().to_string())
}

pub(crate) fn substitute_tokens(arg: &str, data: &HashMap<String, String>) -> String {
    if !arg.contains('{') {
        return arg.to_string();
    }
    let mut out = arg.to_string();
    for (key, value) in data {
        out = out.replace(&format!("{{{key}}}"), value);
    }
    out
}

fn outputs_valid(outputs: &[(String, String)]) -> Result<bool> {
    let mut all = true;
    for (path, expected) in outputs {
        let path = Path::new(path);
        let valid = path.is_file()
            && download::sha1_file(path).is_ok_and(|sha| sha.eq_ignore_ascii_case(expected));
        if !valid {
            all = false;
            if path.exists() {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    Ok(all)
}

fn validate_outputs(outputs: &[(String, String)]) -> Result<()> {
    for (path, expected) in outputs {
        let path = Path::new(path);
        if !path.is_file() {
            bail!("installer processor did not produce {}", path.display());
        }
        let actual = download::sha1_file(path)?;
        if !actual.eq_ignore_ascii_case(expected) {
            let _ = std::fs::remove_file(path);
            bail!("{} has sha1 {actual}, expected {expected}", path.display());
        }
    }
    Ok(())
}

fn main_class(jar: &Path) -> Result<String> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(jar)?)?;
    let mut entry = archive.by_name("META-INF/MANIFEST.MF")?;
    let mut bytes = Vec::new();
    std::io::copy(&mut entry, &mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines() {
        if let Some(main) = line.strip_prefix("Main-Class:") {
            return Ok(main.trim().to_string());
        }
    }
    Err(anyhow!("{} has no Main-Class", jar.display()))
}

fn tail(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.len() <= max {
        text.to_string()
    } else {
        text[text.len() - max..].to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_install_profile_embeds_its_version() {
        let profile: InstallProfile = serde_json::from_str(r#"{
            "install": {"target":"1.8.9-forge","path":"net.minecraftforge:forge:1.8.9-11.15.1.2318-1.8.9","filePath":"forge-universal.jar","minecraft":"1.8.9"},
            "versionInfo": {"id":"1.8.9-forge","inheritsFrom":"1.8.9","mainClass":"net.minecraft.launchwrapper.Launch","minecraftArguments":"--tweakClass net.minecraftforge.fml.common.launcher.FMLTweaker","libraries":[{"name":"net.minecraftforge:forge:1.8.9-11.15.1.2318-1.8.9"}]}
        }"#).unwrap();
        let install = profile.install.unwrap();
        assert_eq!(install.minecraft, "1.8.9");
        assert_eq!(profile.version_info.unwrap().inherits_from.as_deref(), Some("1.8.9"));
    }

    #[test]
    fn spec0_profiles_with_processors_use_processors() {
        let with_processors: InstallProfile = serde_json::from_str(r#"{
            "spec": 0,
            "processors": [{"jar":"net.minecraftforge:jarsplitter:1.1.4","classpath":[]}]
        }"#).unwrap();
        assert!(uses_client_processors(&with_processors));

        let without_processors: InstallProfile = serde_json::from_str(r#"{"spec": 0}"#).unwrap();
        assert!(!uses_client_processors(&without_processors));

        let server_only: InstallProfile = serde_json::from_str(r#"{
            "spec": 1,
            "processors": [{"jar":"net.minecraftforge:jarsplitter:1.1.4","classpath":[],"sides":["server"]}]
        }"#).unwrap();
        assert!(!uses_client_processors(&server_only));
    }

    #[test]
    fn empty_url_version_libraries_are_runtime_files() {
        let version: VersionJson = serde_json::from_str(r#"{
            "id":"forge",
            "libraries":[
                {"name":"net.minecraftforge:forge:1.16.5-36.2.42","downloads":{"artifact":{"url":""}}},
                {"name":"org.ow2.asm:asm:9.1","downloads":{"artifact":{"url":"https://libraries.minecraft.net/asm.jar"}}}
            ]
        }"#).unwrap();
        assert_eq!(embedded_version_jars(&version), ["net.minecraftforge:forge:1.16.5-36.2.42"]);
    }

    #[test]
    fn token_substitution_replaces_every_known_token() {
        let data = HashMap::from([
            ("SIDE".to_string(), "client".to_string()),
            ("ROOT".to_string(), r"C:\root".to_string()),
            (
                "MC_SLIM".to_string(),
                r"C:\root\libraries\slim.jar".to_string(),
            ),
        ]);
        assert_eq!(substitute_tokens("--side", &data), "--side");
        assert_eq!(
            substitute_tokens("{ROOT}\\x-{SIDE}-{MC_SLIM}", &data),
            r"C:\root\x-client-C:\root\libraries\slim.jar"
        );
        assert_eq!(substitute_tokens("{UNKNOWN}", &data), "{UNKNOWN}");
    }

    #[test]
    fn artifact_paths_need_a_full_bracketed_coordinate() {
        let libs = Path::new(r"C:\libs");
        let path = artifact_path("[net.neoforged:neoforge:21.1.1:client]", libs)
            .unwrap()
            .replace('/', "\\");
        assert!(
            path.ends_with(r"neoforge\21.1.1\neoforge-21.1.1-client.jar"),
            "{path}"
        );
        assert_eq!(
            artifact_path("x[net.neoforged:neoforge:21.1.1:client]", libs),
            None
        );
    }

    #[test]
    fn sha1_sidecar_parsing_requires_a_full_hash() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(parse_sha1_sidecar(&format!("{hash}  neoforge-installer.jar\n")).as_deref(), Some(hash));
        assert_eq!(parse_sha1_sidecar("not-a-sha\n"), None);
        assert_eq!(parse_sha1_sidecar("0123456789abcdef\n"), None);
    }

    #[test]
    fn malformed_processor_artifact_sha1_is_rejected() {
        let artifact = Artifact {
            path: None,
            sha1: Some("not-a-sha".into()),
            size: None,
            url: "https://maven.neoforged.net/releases/example.jar".into(),
        };
        let err = embedded_sha1(&artifact).unwrap_err();
        assert!(err.to_string().contains("invalid sha1"), "{err}");
    }

    #[test]
    fn executable_download_urls_are_limited_to_expected_https_hosts() {
        assert!(validate_executable_url("https://maven.neoforged.net/releases/x.jar").is_ok());
        assert!(validate_executable_url("https://maven.minecraftforge.net/x.jar").is_ok());
        assert!(validate_executable_url("https://libraries.minecraft.net/x.jar").is_ok());
        assert!(validate_executable_url("http://maven.neoforged.net/releases/x.jar").is_err());
        assert!(validate_executable_url("https://evil.example/x.jar").is_err());
        assert!(validate_executable_url("https://maven.neoforged.net.evil.example/x.jar").is_err());
    }

    #[tokio::test]
    async fn executable_downloads_validate_every_initial_url() {
        let root = std::env::temp_dir().join(format!("ferro-urls-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("present");
        std::fs::write(&path, b"").unwrap();
        let progress: ProgressFn = std::sync::Arc::new(|_, _, _| {});
        let sources = [
            ("client jar", "piston-data.mojang.com/v1/objects/hash/client.jar"),
            ("logging config", "launcher.mojang.com/v1/objects/hash/log4j2.xml"),
            ("asset index", "piston-meta.mojang.com/v1/packages/hash/1.21.json"),
            ("asset object", "resources.download.minecraft.net/ab/hash"),
            ("runtime index", "launchermeta.mojang.com/v1/products/java-runtime/all.json"),
            ("runtime file", "piston-data.mojang.com/v1/objects/hash/java.exe"),
            ("library", "libraries.minecraft.net/org/example/lib.jar"),
            ("installer", "maven.minecraftforge.net/net/minecraftforge/forge/installer.jar"),
            ("processor artifact", "maven.neoforged.net/releases/processor.jar"),
        ];
        for (source, rest) in sources {
            for url in [format!("http://{rest}"), format!("https://evil.example/{rest}")] {
                let item = Download { url: url.clone(), path: path.clone(), sha1: None, sha512: None, size: None, max_size: None };
                let err = executable_client().ensure_all("test", vec![item], Verify::Size, 1, &progress).await.unwrap_err();
                assert!(err.to_string().contains("unsupported executable download URL"), "{source}: {err}");
            }
            let item = Download { url: format!("https://{rest}"), path: path.clone(), sha1: None, sha512: None, size: None, max_size: None };
            executable_client().ensure_all("test", vec![item], Verify::Size, 1, &progress).await.unwrap();
        }
        let err = executable_client()
            .get_json::<serde_json::Value>("http://launchermeta.mojang.com/v1/products/java-runtime/all.json")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("unsupported executable download URL"), "{err}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn installer_zip_paths_cannot_escape_their_target() {
        assert_eq!(zip_member_path("/data/client.lzma").unwrap().0, "data/client.lzma");
        assert_eq!(zip_member_path("./data/client.lzma").unwrap().0, "data/client.lzma");
        assert!(zip_member_path("data/../../escaped.txt").is_err());
        assert!(zip_member_path("..\\escaped.txt").is_err());
        assert!(zip_member_path("C:/temp/escaped.txt").is_err());
        assert!(zip_member_path("\\\\server\\share\\escaped.txt").is_err());
    }

    #[test]
    fn legacy_universal_is_reextracted_instead_of_reusing_invalid_bytes() {
        use std::io::Write;

        let root = std::env::temp_dir().join(format!("ferro-legacy-{}", uuid::Uuid::new_v4().simple()));
        let paths = Paths { root: root.clone() };
        let coord = "net.minecraftforge:forge:1.8.9-11.15.1.2318-1.8.9";
        let target = paths.libraries().join(meta::maven_path(coord).unwrap());
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, b"tampered").unwrap();

        let installer = root.join("installer.jar");
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&installer).unwrap());
            zip.start_file("forge-universal.jar", zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(b"verified").unwrap();
            zip.finish().unwrap();
        }
        let mut archive = zip::ZipArchive::new(std::fs::File::open(&installer).unwrap()).unwrap();
        let legacy = LegacyInstall {
            target: "1.8.9-forge".into(),
            path: coord.into(),
            file_path: "forge-universal.jar".into(),
            minecraft: "1.8.9".into(),
        };
        extract_legacy_universal(&mut archive, &paths, &legacy).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"verified");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn runtime_data_paths_include_the_srg_and_extra_client_jars() {
        let profile: InstallProfile = serde_json::from_str(r#"{
            "data": {
                "PATCHED": {"client":"[net.neoforged:neoforge:21.1.268:client]"},
                "MC_SRG": {"client":"[net.minecraft:client:1.21.1-20240808.144430:srg]"},
                "MC_EXTRA": {"client":"[net.minecraft:client:1.21.1-20240808.144430:extra]"}
            }
        }"#).unwrap();
        let paths = runtime_data_paths(Path::new("libraries"), &profile).unwrap();
        assert_eq!(
            paths.iter().map(|p| p.to_string_lossy().replace('\\', "/")).collect::<Vec<_>>(),
            [
                "libraries/net/neoforged/neoforge/21.1.268/neoforge-21.1.268-client.jar",
                "libraries/net/minecraft/client/1.21.1-20240808.144430/client-1.21.1-20240808.144430-srg.jar",
                "libraries/net/minecraft/client/1.21.1-20240808.144430/client-1.21.1-20240808.144430-extra.jar",
            ]
        );
    }

    #[test]
    fn runtime_profile_jars_keep_loader_runtime_not_processor_tools() {
        let profile: InstallProfile = serde_json::from_str(r#"{
            "libraries": [
                {"name":"net.neoforged:neoforge:21.1.93:universal"},
                {"name":"net.neoforged:neoform:1.21.1-20240808.144430@zip"},
                {"name":"net.neoforged.installertools:installertools:2.1.2@jar"},
                {"name":"net.minecraftforge:fmlcore:1.20.1-47.4.29"},
                {"name":"cpw.mods:securejarhandler:3.0.8@jar"}
            ],
            "processors": [{"jar":"net.neoforged.installertools:installertools:2.1.2","classpath":[]}]
        }"#).unwrap();
        let version: VersionJson = serde_json::from_str(r#"{
            "id":"neoforge-21.1.93",
            "libraries": [
                {"name":"cpw.mods:securejarhandler:3.0.8@jar"},
                {"name":"net.neoforged:neoforge:21.1.93:universal","downloads":{"artifact":{"url":""}}}
            ]
        }"#).unwrap();
        assert_eq!(
            runtime_profile_jars(&profile, &version),
            [
                "net.minecraftforge:fmlcore:1.20.1-47.4.29".to_string(),
                "net.neoforged:neoforge:21.1.93:universal".to_string(),
            ]
        );
    }

    #[test]
    fn forge_installer_url_preserves_legacy_minecraft_suffixes() {
        assert_eq!(
            installer_url(LoaderKind::Forge, "1.8.9", "11.15.1.2318-1.8.9"),
            "https://maven.minecraftforge.net/net/minecraftforge/forge/1.8.9-11.15.1.2318-1.8.9/forge-1.8.9-11.15.1.2318-1.8.9-installer.jar"
        );
    }

    #[test]
    fn installer_urls_escape_version_spaces() {
        assert_eq!(
            installer_url(LoaderKind::Forge, "1.14 Pre-Release 1", "47 example"),
            "https://maven.minecraftforge.net/net/minecraftforge/forge/1.14%20Pre-Release%201-47%20example/forge-1.14%20Pre-Release%201-47%20example-installer.jar"
        );
        assert_eq!(
            installer_url(LoaderKind::NeoForge, "1.21.1", "21.1 beta"),
            "https://maven.neoforged.net/releases/net/neoforged/neoforge/21.1%20beta/neoforge-21.1%20beta-installer.jar"
        );
    }
}
