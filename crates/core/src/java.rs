//! Mojang-published Java runtimes, installed once per component and shared by all instances.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;

use crate::download::{Download, ProgressFn, Verify};
use crate::installer::ExecutableClient;
use crate::paths::Paths;

const RUNTIME_INDEX: &str =
    "https://launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json";
const MARKER: &str = ".ferro-manifest";
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Deserialize)]
struct RuntimeEntry {
    manifest: ManifestRef,
}

#[derive(Deserialize)]
struct ManifestRef {
    sha1: String,
    url: String,
}

#[derive(Deserialize)]
struct RuntimeManifest {
    files: HashMap<String, RuntimeFile>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum RuntimeFile {
    File { downloads: RuntimeDownloads },
    Directory,
    Link,
}

#[derive(Deserialize)]
struct RuntimeDownloads {
    raw: RawDownload,
}

#[derive(Deserialize)]
struct RawDownload {
    sha1: String,
    size: u64,
    url: String,
}

fn platform() -> &'static str {
    if cfg!(target_arch = "aarch64") { "windows-arm64" } else { "windows-x64" }
}

async fn download_plan(http: &ExecutableClient, paths: &Paths, component: &str) -> Result<(PathBuf, String, Vec<Download>)> {
    crate::java_manage::check_component(component)?;
    let dir = paths.runtimes().join(component);
    let index: HashMap<String, HashMap<String, Vec<RuntimeEntry>>> = http.get_json(RUNTIME_INDEX).await?;
    let entry = index
        .get(platform())
        .and_then(|p| p.get(component))
        .and_then(|v| v.first())
        .ok_or_else(|| anyhow!("Mojang has no `{component}` runtime for {}", platform()))?;
    let manifest: RuntimeManifest = http.get_json_sha1(&entry.manifest.url, &entry.manifest.sha1).await.context("java runtime manifest")?;

    let mut files = Vec::new();
    for (rel, file) in manifest.files {
        match file {
            RuntimeFile::File { downloads } => files.push(Download {
                url: downloads.raw.url,
                path: dir.join(&rel),
                sha1: Some(downloads.raw.sha1),
                sha512: None,
                size: Some(downloads.raw.size),
                max_size: None,
            }),
            RuntimeFile::Directory => std::fs::create_dir_all(dir.join(&rel))?,
            RuntimeFile::Link => {}
        }
    }
    Ok((dir, entry.manifest.sha1.clone(), files))
}

/// Returns the `javaw.exe` for `component`, downloading the runtime if it isn't installed.
pub(crate) async fn ensure_runtime(http: &ExecutableClient, paths: &Paths, component: &str, progress: &ProgressFn) -> Result<PathBuf> {
    crate::java_manage::check_component(component)?;
    let dir = paths.runtimes().join(component);
    let javaw = dir.join("bin").join("javaw.exe");
    let marker = dir.join(MARKER);
    if javaw.exists() && marker.exists() {
        return Ok(javaw);
    }

    let (dir, manifest_sha, files) = download_plan(http, paths, component).await?;
    http.ensure_all("java", files, Verify::Hash, 32, progress).await?;
    crate::fs::write_atomic(&dir.join(MARKER), manifest_sha.as_bytes())?;
    Ok(javaw)
}

/// Re-verifies every file of an installed runtime and downloads replacements for missing or corrupt ones.
pub(crate) async fn repair_runtime(http: &ExecutableClient, paths: &Paths, component: &str, progress: &ProgressFn) -> Result<()> {
    let (dir, manifest_sha, files) = download_plan(http, paths, component).await?;
    http.ensure_all("java", files, Verify::Hash, 32, progress).await?;
    crate::fs::write_atomic(&dir.join(MARKER), manifest_sha.as_bytes())?;
    Ok(())
}

/// Mojang's runtimes ship without the JDK's base class-data-sharing archive, which makes the JVM start slower and
/// disables per-instance dynamic archives. Generating it is a one-off ~2 s step per runtime and header layout.
pub async fn ensure_base_cds(javaw: &Path, compact_headers: bool) -> Result<()> {
    let bin = javaw.parent().context("java has no parent dir")?;
    let name = if compact_headers { "classes_coh.jsa" } else { "classes.jsa" };
    if bin.join("server").join(name).exists() {
        return Ok(());
    }
    let mut cmd = tokio::process::Command::new(bin.join("java.exe"));
    if compact_headers {
        cmd.arg("-XX:+UseCompactObjectHeaders");
    }
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let out = cmd.arg("-Xshare:dump").output().await.context("running -Xshare:dump")?;
    if !out.status.success() {
        bail!("-Xshare:dump failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    Ok(())
}
