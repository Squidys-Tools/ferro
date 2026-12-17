//! Mojang-published Java runtimes, installed once per component and shared by all instances.
//!
//! # Platform layout (`JavaLayout`)
//!
//! Everything about how a Java installation is shaped on disk is platform-dependent, and this module is the
//! one place that knows it:
//!
//! | piece | Windows | macOS |
//! |---|---|---|
//! | runtime index key | `windows-x64` / `windows-arm64` | `mac-os-arm64` |
//! | runtime unpack root | `<runtimes>/<component>/` itself | `<runtimes>/<component>/jre.bundle/Contents/Home/` |
//! | java executable | `bin/javaw.exe` (game) / `bin/java.exe` (console) | `bin/java` (there is no javaw — that is a Windows console-suppression artifact) |
//! | CDS archive dir | `bin/server/` | `lib/server/` |
//!
//! Callers use [`home_exe`], [`runtime_home`], [`runtime_exe`], [`cds_dir`] and friends instead of joining
//! `bin/javaw.exe` themselves. The layout is a property of the OS family, *not* the CPU architecture: an
//! x86_64 `mac-os` runtime downloaded for a future Rosetta fast-follow unpacks to exactly the same
//! `jre.bundle/Contents/Home` shape, so adding it later is only a runtime-index-key change (see
//! [`runtime_platform`]), never a layout change.
//!
//! # Pre-1.19 components on Apple Silicon
//!
//! Verified against the live runtime index (2026-12): `mac-os-arm64` carries only `java-runtime-gamma`/17,
//! `-delta`/21 and `-epsilon`/25 — covering Minecraft 1.19+, which is also the oldest version with arm64
//! LWJGL natives. `jre-legacy` (Java 8), `java-runtime-alpha` (16) and `java-runtime-beta` (17 as shipped
//! for 1.18.x) do not exist for arm64 macOS, so [`download_plan`] fails with a clear, specific error. The
//! launcher's version gate refuses pre-1.19 Minecraft before this is normally reached; the error here is the
//! backstop for hand-edited metadata and import edge cases, and the two layers compose: the gate explains
//! the version is unsupported, this layer explains the runtime is missing.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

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

// ---------------------------------------------------------------------------------------------------------------
// JavaLayout: what a Java installation looks like on this platform

/// Executable file names a java binary can have on this platform, most-preferred first. Windows ships a
/// console-less twin (`javaw.exe`) next to `java.exe`; POSIX platforms have only `java`. Compared
/// case-insensitively because both NTFS and APFS are case-insensitive by default.
#[cfg(windows)]
pub(crate) const JAVA_EXE_NAMES: &[&str] = &["javaw.exe", "java.exe"];
#[cfg(not(windows))]
pub(crate) const JAVA_EXE_NAMES: &[&str] = &["java"];

/// Whether `name` (a file name, not a path) is a java executable name on this platform.
pub(crate) fn is_java_exe_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    JAVA_EXE_NAMES.iter().any(|n| *n == lower)
}

/// The preferred java executable of an installation rooted at `home` (the directory holding `bin/`): the
/// console-less variant where the platform has one, since the game never needs a console.
pub(crate) fn home_exe(home: &Path) -> PathBuf {
    home.join("bin").join(JAVA_EXE_NAMES[0])
}

/// The console variant of `exe` (a java executable path) for processes whose output must be captured, such as
/// loader installer processors. On Windows `javaw.exe` suppresses the console, so the sibling `java.exe` is
/// used when it exists; on POSIX there is no console concept and `java` is the only executable.
pub(crate) fn console_exe(exe: &Path) -> PathBuf {
    if cfg!(windows) && exe.file_name().is_some_and(|n| n == "javaw.exe") {
        let console = exe.with_file_name("java.exe");
        if console.is_file() {
            return console;
        }
    }
    exe.to_path_buf()
}

/// The home of a Mojang runtime unpacked into `dir` (`<runtimes>/<component>`). Windows and Linux runtimes
/// unpack flat into the component dir; macOS runtimes unpack as the `jre.bundle` bundle whose home is three
/// levels down. The bundle carries no `Info.plist` — only `Contents/Home` — so nothing else in ferro treats
/// it as a bundle.
pub(crate) fn runtime_home(dir: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        dir.join("jre.bundle").join("Contents").join("Home")
    } else {
        dir.to_path_buf()
    }
}

/// The java executable the runtime in `dir` provides once installed. Existence is *not* checked: callers use
/// this both for the fast path (where existence is the test) and for paths a plan will reference later.
pub(crate) fn runtime_exe(dir: &Path) -> PathBuf {
    home_exe(&runtime_home(dir))
}

/// Inverse of [`runtime_exe`]: the runtime install dir (`<runtimes>/<component>`) an executable inside it
/// belongs to. Returns `None` when the path is not shaped like a runtime executable for this platform, so a
/// custom Java that merely sits inside `runtimes/` is never mistaken for one. The candidate is verified by
/// round-tripping through [`runtime_exe`], which is what rejects a system `.jdk` bundle on macOS: its
/// `<x>.jdk/Contents/Home/bin/java` has the same depth as the runtime layout but not the `jre.bundle` name.
pub(crate) fn runtime_root_of_exe(exe: &Path) -> Option<PathBuf> {
    let name = exe.file_name()?.to_str()?;
    if !is_java_exe_name(name) {
        return None;
    }
    // Windows/other: <root>/bin/<exe>. macOS: <root>/jre.bundle/Contents/Home/bin/<exe>.
    let mut dir = exe.parent()?.parent()?; // <root> or <root>/jre.bundle/Contents/Home
    if cfg!(target_os = "macos") {
        // Home → Contents → jre.bundle → <root>
        for _ in 0..3 {
            dir = dir.parent()?;
        }
    }
    let root = dir.to_path_buf();
    (runtime_exe(&root) == exe).then_some(root)
}

/// The directory the JVM's CDS archives live in: `bin/server` in the Windows layout, `lib/server` in the
/// POSIX (macOS/Linux) layout. `home` is a Java home as in [`home_exe`].
pub(crate) fn cds_dir(home: &Path) -> PathBuf {
    if cfg!(windows) { home.join("bin").join("server") } else { home.join("lib").join("server") }
}

/// The key of `component`'s section in Mojang's runtime index for the runtime architecture being installed.
///
/// Today this is always the host architecture. It is deliberately a *key*, not a constant baked into the
/// download code: the Rosetta fast-follow for pre-1.19 Minecraft will download the x86_64 `mac-os` runtime
/// instead — same layout, same extraction, only this key differs — so the arch decision lands here and
/// nowhere else when that work happens.
fn runtime_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") { "mac-os-arm64" } else { "mac-os" }
    } else if cfg!(windows) {
        if cfg!(target_arch = "aarch64") { "windows-arm64" } else { "windows-x64" }
    } else {
        // Not a supported host: downloads are keyed like x64 Linux so the lookup shape is exercised in dev,
        // but launcher support for Linux is out of scope.
        "linux"
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Runtime download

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
    File {
        downloads: RuntimeDownloads,
        /// Present on every file entry in current manifests: whether the JVM expects the execute bit.
        /// Windows ignores it (NTFS has no concept); POSIX extraction must honor it or spawn fails with
        /// "permission denied" — the runtime files download as plain bytes with default permissions.
        #[serde(default)]
        executable: bool,
    },
    Directory,
    /// License-text deduplication symlinks (`legal/<module>/*` → the one real copy in `legal/java.base/`).
    /// Skipped everywhere: nothing functional is linked, and symlinks would need their own validation pass.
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

struct RuntimeDownload {
    dir: PathBuf,
    manifest_sha: String,
    files: Vec<Download>,
    /// Runtime-relative paths that must end up executable (`bin/*` plus `lib/jspawnhelper` on POSIX).
    executables: Vec<PathBuf>,
}

fn missing_component_error(component: &str, platform: &str) -> anyhow::Error {
    let mut message = format!("Mojang has no `{component}` runtime for {platform}");
    if cfg!(target_os = "macos") {
        // Verified against the live index: mac-os-arm64 carries gamma/17, delta/21 and epsilon/25 only.
        // beta is the odd one out — it is *also* Java 17, just the transitional build Mojang pinned for
        // 1.18.x before gamma shipped, and was never published for arm64.
        let reason = match component {
            "jre-legacy" => Some("Java 8 covers Minecraft 1.16.5 and older"),
            "java-runtime-alpha" => Some("Java 16 covers Minecraft 1.17.x"),
            "java-runtime-beta" => Some("this transitional Java 17 build covers Minecraft 1.18.x"),
            _ => None,
        };
        if let Some(reason) = reason {
            message = format!(
                "Mojang never published `{component}` for Apple Silicon ({reason}). \
                 Minecraft before 1.19 is not supported by this build; versions that old also lack arm64 \
                 game libraries, so a custom Java installation cannot rescue them."
            );
        }
    }
    anyhow!(message)
}

/// Runtime-relative manifest paths are data from the network (sha1-pinned, but defense in depth): they must
/// be plain relative paths so extraction can never escape the runtime dir.
fn checked_rel(dir: &Path, rel: &str) -> Result<PathBuf> {
    let path = Path::new(rel);
    if rel.is_empty() || path.components().any(|c| !matches!(c, Component::Normal(_))) {
        bail!("java runtime manifest has a bad path `{rel}`");
    }
    Ok(dir.join(path))
}

async fn download_plan(http: &ExecutableClient, paths: &Paths, component: &str) -> Result<RuntimeDownload> {
    crate::java_manage::check_component(component)?;
    let dir = paths.runtimes().join(component);
    let index: HashMap<String, HashMap<String, Vec<RuntimeEntry>>> = http.get_json(RUNTIME_INDEX).await?;
    let entry = index
        .get(runtime_platform())
        .and_then(|p| p.get(component))
        .and_then(|v| v.first())
        .ok_or_else(|| missing_component_error(component, runtime_platform()))?;
    let manifest: RuntimeManifest = http.get_json_sha1(&entry.manifest.url, &entry.manifest.sha1).await.context("java runtime manifest")?;

    let mut files = Vec::new();
    let mut executables = Vec::new();
    for (rel, file) in manifest.files {
        match file {
            RuntimeFile::File { downloads, executable } => {
                files.push(Download {
                    url: downloads.raw.url,
                    path: checked_rel(&dir, &rel)?,
                    sha1: Some(downloads.raw.sha1),
                    sha512: None,
                    size: Some(downloads.raw.size),
                    max_size: None,
                });
                if executable {
                    executables.push(checked_rel(&dir, &rel)?);
                }
            }
            RuntimeFile::Directory => std::fs::create_dir_all(checked_rel(&dir, &rel)?)?,
            RuntimeFile::Link => {}
        }
    }
    Ok(RuntimeDownload { dir, manifest_sha: entry.manifest.sha1.clone(), files, executables })
}

/// Sets the execute bit on every file the manifest marks executable. Runs on every install *and* repair so a
/// runtime extracted before this step existed (or copied in by hand) is fixed rather than failing at spawn
/// with a permission error. The manifest carries the authoritative flag; nothing else is guessed.
#[cfg(unix)]
fn apply_executable_bits(plan: &RuntimeDownload) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for path in &plan.executables {
        if path.is_file() {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
                .with_context(|| format!("making {} executable", path.display()))?;
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn apply_executable_bits(plan: &RuntimeDownload) -> Result<()> {
    // NTFS has no execute bit; the field only exists so extraction records what POSIX needs.
    let _ = &plan.executables;
    Ok(())
}

async fn install_runtime(http: &ExecutableClient, paths: &Paths, component: &str, progress: &ProgressFn) -> Result<()> {
    let plan = download_plan(http, paths, component).await?;
    http.ensure_all("java", plan.files.clone(), Verify::Hash, 32, progress).await?;
    // After the downloads, not before: files the hash check skipped (already present) still need their bits
    // re-applied, and partially downloaded files do not exist yet at plan time.
    apply_executable_bits(&plan)?;
    crate::fs::write_atomic(&plan.dir.join(MARKER), plan.manifest_sha.as_bytes())?;
    Ok(())
}

/// Returns the java executable for `component`, downloading the runtime if it isn't installed.
pub(crate) async fn ensure_runtime(http: &ExecutableClient, paths: &Paths, component: &str, progress: &ProgressFn) -> Result<PathBuf> {
    crate::java_manage::check_component(component)?;
    let dir = paths.runtimes().join(component);
    let exe = runtime_exe(&dir);
    let marker = dir.join(MARKER);
    if exe.is_file() && marker.exists() {
        return Ok(exe);
    }

    install_runtime(http, paths, component, progress).await?;
    Ok(exe)
}

/// Re-verifies every file of an installed runtime and downloads replacements for missing or corrupt ones.
pub(crate) async fn repair_runtime(http: &ExecutableClient, paths: &Paths, component: &str, progress: &ProgressFn) -> Result<()> {
    install_runtime(http, paths, component, progress).await
}

/// Mojang's runtimes ship without the JDK's base class-data-sharing archive, which makes the JVM start slower and
/// disables per-instance dynamic archives. Generating it is a one-off ~2 s step per runtime and header layout.
pub async fn ensure_base_cds(java_exe: &Path, compact_headers: bool) -> Result<()> {
    let home = java_exe.parent().and_then(Path::parent).context("java has no home dir")?;
    let name = if compact_headers { "classes_coh.jsa" } else { "classes.jsa" };
    if cds_dir(home).join(name).exists() {
        return Ok(());
    }
    let mut cmd = tokio::process::Command::new(console_exe(java_exe));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_home_follows_the_platform_layout() {
        let dir = Path::new("/x/runtimes/java-runtime-delta");
        if cfg!(target_os = "macos") {
            assert_eq!(runtime_home(dir), Path::new("/x/runtimes/java-runtime-delta/jre.bundle/Contents/Home"));
            assert_eq!(runtime_exe(dir), Path::new("/x/runtimes/java-runtime-delta/jre.bundle/Contents/Home/bin/java"));
        } else if cfg!(windows) {
            assert_eq!(runtime_home(dir), dir);
            assert_eq!(runtime_exe(dir), Path::new("/x/runtimes/java-runtime-delta/bin/javaw.exe"));
        }
    }

    #[test]
    fn runtime_root_inverts_runtime_exe() {
        let dir = PathBuf::from("/x/runtimes/java-runtime-delta");
        let exe = runtime_exe(&dir);
        assert_eq!(runtime_root_of_exe(&exe).as_deref(), Some(dir.as_path()));
        assert!(runtime_root_of_exe(Path::new("/x/runtimes")).is_none(), "a bare dir is not an executable");
        assert!(runtime_root_of_exe(Path::new("java")).is_none(), "no parents to walk");
        if cfg!(target_os = "macos") {
            // A system-style .jdk bundle has the same depth but not the jre.bundle name: not a runtime.
            let jdk = Path::new("/Library/Java/JavaVirtualMachines/openjdk.jdk/Contents/Home/bin/java");
            assert!(runtime_root_of_exe(jdk).is_none());
        }
    }

    #[test]
    fn exe_names_are_platform_shaped() {
        assert!(is_java_exe_name(JAVA_EXE_NAMES[0]));
        if cfg!(windows) {
            assert!(is_java_exe_name("JAVAW.EXE"), "NTFS is case-insensitive");
            assert!(is_java_exe_name("java.exe"));
            assert!(!is_java_exe_name("java"));
        } else {
            assert!(is_java_exe_name("java"));
            assert!(!is_java_exe_name("javaw.exe"), "there is no javaw off Windows");
        }
    }

    #[test]
    fn cds_dir_lives_in_bin_on_windows_and_lib_elsewhere() {
        let home = Path::new("/x/home");
        if cfg!(windows) {
            assert_eq!(cds_dir(home), Path::new("/x/home/bin/server"));
        } else {
            assert_eq!(cds_dir(home), Path::new("/x/home/lib/server"));
        }
    }

    #[test]
    fn manifest_paths_must_be_plain_relative() {
        let dir = Path::new("/x/runtime");
        assert!(checked_rel(dir, "bin/java").is_ok());
        for bad in ["../escape", "/absolute", "bin/../../escape", "", "./bin/java"] {
            assert!(checked_rel(dir, bad).is_err(), "{bad}");
        }
        if cfg!(windows) {
            assert!(checked_rel(dir, "C:\\absolute").is_err());
        }
    }

    #[test]
    fn missing_component_explains_apple_silicon_gaps() {
        if cfg!(target_os = "macos") {
            let message = missing_component_error("jre-legacy", "mac-os-arm64").to_string();
            assert!(message.contains("never published"), "{message}");
            assert!(message.contains("Java 8"), "{message}");
        } else {
            let message = missing_component_error("jre-legacy", "windows-x64").to_string();
            assert!(message.starts_with("Mojang has no `jre-legacy` runtime"), "{message}");
        }
    }

    #[test]
    fn manifest_entries_parse_executable_flags() {
        // Shape copied from the live mac-os-arm64 java-runtime-delta manifest.
        let manifest: RuntimeManifest = serde_json::from_str(
            r#"{"files":{
                "jre.bundle/Contents/Home/bin/java":{"type":"file","executable":true,"downloads":{"raw":{"sha1":"aa","size":1,"url":"https://x/java"}}},
                "jre.bundle/Contents/Home/lib/server/libjvm.dylib":{"type":"file","executable":false,"downloads":{"raw":{"sha1":"bb","size":2,"url":"https://x/libjvm"}}},
                "jre.bundle/Contents/Home/legal/java.desktop/LICENSE":{"type":"link","target":"../java.base/LICENSE"},
                "jre.bundle/Contents/Home/bin":{"type":"directory"}
            }}"#,
        )
        .unwrap();
        let exe = manifest.files.values().filter(|f| matches!(f, RuntimeFile::File { executable: true, .. })).count();
        let plain = manifest.files.values().filter(|f| matches!(f, RuntimeFile::File { executable: false, .. })).count();
        assert_eq!((exe, plain), (1, 1));
    }
}
