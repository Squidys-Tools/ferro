//! Java runtime care and system Java detection.
//!
//! Detection never runs `java`: a Java installation's `release` file carries its version, vendor and
//! architecture. Directory scanning only collects candidate homes; anything without the platform's java
//! executable (`crate::java::JAVA_EXE_NAMES`) is discarded. Detection also never checks the execute bit: on
//! POSIX a copied or hand-extracted JDK can lack it, and then the install is still worth *reporting* (and the
//! version is still readable) — executability is enforced by [`validate_custom_java`] at the settings
//! boundary, which does run the binary.
//!
//! macOS candidate sources (Windows keeps its registry/Program Files scan):
//! - `/Library/Java/JavaVirtualMachines` and `~/Library/Java/JavaVirtualMachines` — `.jdk` bundles, whose home
//!   is `<bundle>.jdk/Contents/Home`. Entries are often symlinks (Homebrew links its kegs here); dedup keys are
//!   canonicalized so every alias collapses to one install.
//! - `/usr/libexec/java_home -V` — Apple's picker enumerating registered JVMs, including brew casks.
//! - Homebrew `/opt/homebrew/opt/openjdk*` (and `/usr/local/opt` — x86_64 brew still matters once Rosetta
//!   Java is a fast-follow consideration).
//! - `JAVA_HOME` and `PATH` as everywhere. `/usr/bin` PATH entries are skipped: Apple's `java` there is a
//!   trampoline binary that re-execs a registered JVM, not a Java home, so treating `/usr` as a home would be
//!   a false positive on every stock Mac.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;

// ---------------------------------------------------------------------------------------------------------------
// The platform Java layout (executable names, runtime bundle shape, CDS location) lives in `crate::java` —
// the canonical layout API this module consumes.


use crate::gc::CleanReport;
use crate::instance::{self, Instance};
use crate::java;
use crate::launch::LaunchPlan;
use crate::meta::read_json;
use crate::paths::Paths;

#[derive(Debug, Clone, Serialize)]
pub struct JavaRuntimeInfo {
    pub component: String,
    pub dir: PathBuf,
    pub version: String,
    pub major: u32,
    pub vendor: String,
    pub arch: String,
    pub size_bytes: u64,
    /// Display names of instances whose launch plan or explicit Java setting uses this runtime.
    pub used_by: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct JavaInstall {
    /// The executable to use (the console-less variant where the platform has one).
    pub path: PathBuf,
    pub home: PathBuf,
    pub version: String,
    pub major: u32,
    pub vendor: String,
    pub arch: String,
    /// Where it was found: JAVA_HOME, PATH, a registry vendor, a JVMs directory, or an instance setting.
    pub source: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct JavaOverview {
    pub runtimes: Vec<JavaRuntimeInfo>,
    pub installs: Vec<JavaInstall>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub major: u32,
    pub vendor: String,
    pub arch: String,
}

/// Inputs are separate so tests and demo data can exercise the same merging and de-duplication without touching
/// the real machine.
#[derive(Debug, Clone, Default)]
pub struct DetectionInput {
    pub java_home: Option<PathBuf>,
    pub path_entries: Vec<PathBuf>,
    /// `(home, vendor)` pairs read from the registry (or the demo stand-ins for registry entries).
    /// Windows-only in practice; the label is built from the vendor name.
    pub registry_homes: Vec<(PathBuf, String)>,
    /// macOS-shaped scan roots: directories whose children are JDK bundles with a `Contents/Home`, like
    /// `/Library/Java/JavaVirtualMachines` or Homebrew's `libexec`. The label is the display source.
    /// Injecting the roots (rather than scanning inside `detect`) keeps detection testable and lets the
    /// demo root exercise the real scan paths without touching the host machine.
    pub jvm_roots: Vec<(PathBuf, String)>,
    /// `(home, label)` pairs already resolved to homes by a platform source — macOS `/usr/libexec/java_home -V`.
    /// The label is the source exactly as shown.
    pub sourced_homes: Vec<(PathBuf, String)>,
    pub common_roots: Vec<PathBuf>,
    /// Explicit executable paths, e.g. an instance's custom Java. The string is the source label.
    pub explicit: Vec<(PathBuf, String)>,
}

pub fn parse_release(text: &str) -> ReleaseInfo {
    let mut out = ReleaseInfo::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = unquote(value.trim());
        match key.trim() {
            "JAVA_VERSION" => {
                out.major = java_major(&value);
                out.version = value;
            }
            "IMPLEMENTOR" => out.vendor = value,
            "OS_ARCH" => out.arch = value,
            _ => {}
        }
    }
    out
}

fn unquote(value: &str) -> String {
    let inner = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(value);
    inner.replace("\\\"", "\"").replace("\\\\", "\\")
}

fn java_major(version: &str) -> u32 {
    let version = version.trim().trim_matches('"');
    if version.starts_with("1.") {
        return 8;
    }
    version.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0)
}

fn release_info(home: &Path) -> ReleaseInfo {
    std::fs::read_to_string(home.join("release")).ok().map_or_else(ReleaseInfo::default, |text| parse_release(&text))
}

/// Accepts an install home, a `bin` directory, or a java executable path, and returns the home. `.jdk` bundles
/// (`<name>.jdk` or their `Contents`) resolve to the home inside them — that shape is a property of the data,
/// so it resolves the same on every host and the scanner can be exercised in tests anywhere.
fn java_home(path: &Path) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if java::is_java_exe_name(&name) {
        return path.parent().and_then(Path::parent).unwrap_or(path).to_path_buf();
    }
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if name == "bin" {
        return path.parent().unwrap_or(path).to_path_buf();
    }
    if name == "contents" {
        return path.join("Home");
    }
    if path.extension().is_some_and(|e| e == "jdk") {
        return path.join("Contents").join("Home");
    }
    path.to_path_buf()
}

/// Describes the Java installation at `path` (a home, `bin`, executable, or `.jdk` bundle), if one is there.
pub fn inspect_java(path: &Path, source: &str) -> Option<JavaInstall> {
    let home = java_home(path);
    let bin = home.join("bin");
    // First executable name that exists wins, most-preferred first (javaw over java on Windows).
    let exe = java::JAVA_EXE_NAMES.iter().map(|name| bin.join(name)).find(|p| p.is_file())?;
    let release = release_info(&home);
    Some(JavaInstall {
        path: exe,
        home,
        version: release.version,
        major: release.major,
        vendor: release.vendor,
        arch: release.arch,
        source: source.to_string(),
    })
}

#[cfg(windows)]
fn key(path: &Path) -> String {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut key = absolute.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    if let Some(rest) = key.strip_prefix(r"\\?\") {
        key = rest.to_string();
    }
    key
}

// macOS JVMs are symlinked into several places at once (Homebrew links its keg into /Library/Java, java_home
// reports the Cellar path, PATH carries opt/), so dedup resolves symlinks before folding — otherwise the same
// install is listed three times. Keys still go through the shared fold helper because APFS is
// normalization-insensitive.
#[cfg(not(windows))]
fn key(path: &Path) -> String {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let resolved = std::fs::canonicalize(&absolute).unwrap_or(absolute);
    crate::sys::fold_key(&resolved.to_string_lossy())
}

#[cfg(windows)]
fn inside(path: &Path, dir: &Path) -> bool {
    let (path, dir) = (key(path), key(dir));
    path == dir || path.strip_prefix(&dir).is_some_and(|rest| rest.starts_with('\\'))
}

#[cfg(not(windows))]
fn inside(path: &Path, dir: &Path) -> bool {
    let (path, dir) = (key(path), key(dir));
    path == dir || path.strip_prefix(&dir).is_some_and(|rest| rest.starts_with('/'))
}

fn add_install(out: &mut Vec<JavaInstall>, seen: &mut HashSet<String>, path: &Path, source: &str) {
    if let Some(install) = inspect_java(path, source) {
        let key = key(&install.home);
        if seen.insert(key) {
            out.push(install);
        }
    }
}

fn scan_common_root(root: &Path, out: &mut Vec<JavaInstall>, seen: &mut HashSet<String>) {
    add_install(out, seen, root, "Program Files");
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for child in entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
        add_install(out, seen, &child, "Program Files");
        let name = child.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        let looks_nested = ["java", "jdk", "jre", "zulu", "liberica", "temurin", "adoptium"].iter().any(|n| name.contains(n));
        if looks_nested && let Ok(children) = std::fs::read_dir(&child) {
            for grandchild in children.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
                add_install(out, seen, &grandchild, "Program Files");
            }
        }
    }
}

/// Scans a directory of JDK bundles (`<child>.jdk/Contents/Home` — or `*.bundle` for Mojang-style runtimes).
/// The child's suffix doesn't matter: having `Contents/Home` is what makes it a bundle. Symlinked children
/// (Homebrew's `openjdk` aliases) resolve naturally. Directories nested one level deep cover Homebrew's
/// `libexec` layout (`<cellar>/libexec/openjdk.jdk`).
fn scan_jvm_root(root: &Path, source: &str, out: &mut Vec<JavaInstall>, seen: &mut HashSet<String>) {
    add_install(out, seen, root, source);
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for child in entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
        if child.join("Contents").join("Home").is_dir() {
            add_install(out, seen, &child, source);
            continue;
        }
        // Homebrew puts its bundle in `libexec/` (or one folder down in a versioned cellar layout).
        if let Ok(grandchildren) = std::fs::read_dir(&child) {
            for grandchild in grandchildren.flatten().map(|e| e.path()).filter(|p| p.is_dir() && p.join("Contents").join("Home").is_dir()) {
                add_install(out, seen, &grandchild, source);
            }
        }
    }
}

pub fn detect(input: DetectionInput) -> Vec<JavaInstall> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    if let Some(home) = input.java_home {
        add_install(&mut out, &mut seen, &home, "JAVA_HOME");
    }
    for entry in input.path_entries {
        add_install(&mut out, &mut seen, &entry, "PATH");
    }
    for (home, vendor) in input.registry_homes {
        add_install(&mut out, &mut seen, &home, &format!("Registry · {vendor}"));
    }
    for (root, source) in input.jvm_roots {
        scan_jvm_root(&root, &source, &mut out, &mut seen);
    }
    for (home, label) in input.sourced_homes {
        add_install(&mut out, &mut seen, &home, &label);
    }
    for root in input.common_roots {
        scan_common_root(&root, &mut out, &mut seen);
    }
    for (path, source) in input.explicit {
        add_install(&mut out, &mut seen, &path, &source);
    }
    out.sort_by(|a, b| {
        b.major
            .cmp(&a.major)
            .then_with(|| a.vendor.to_lowercase().cmp(&b.vendor.to_lowercase()))
            .then_with(|| key(&a.home).cmp(&key(&b.home)))
    });
    out
}

/// Environment, registry and Program Files candidates on this machine.
#[cfg(windows)]
pub fn system_detection_input() -> DetectionInput {
    let java_home = std::env::var_os("JAVA_HOME").map(PathBuf::from).filter(|p| !p.as_os_str().is_empty());
    let path_entries = std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).collect())
        .unwrap_or_default();
    DetectionInput { java_home, path_entries, ..DetectionInput::default() }
}

/// Environment, registry and Program Files candidates on this machine.
#[cfg(windows)]
pub fn system_detection_input() -> DetectionInput {
    let mut input = environment_input();
    let mut common_roots = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(base) = std::env::var_os(var).map(PathBuf::from) {
            for vendor in ["Java", "Eclipse Adoptium", "Microsoft", "Zulu", "BellSoft"] {
                common_roots.push(base.join(vendor));
            }
        }
    }
    if common_roots.is_empty() {
        for vendor in ["Java", "Eclipse Adoptium", "Microsoft", "Zulu", "BellSoft"] {
            common_roots.push(PathBuf::from(r"C:\Program Files").join(vendor));
        }
    }
    DetectionInput { java_home, path_entries, registry_homes: registry_java_homes(), jvm_roots: vec![], sourced_homes: vec![], common_roots, explicit: vec![] }
}

/// JAVA_HOME, PATH, Apple's `java_home` picker, the JavaVirtualMachines directories and Homebrew kegs.
/// Everything is best-effort: a missing directory or a picker that finds no JVMs is normal, not an error.
/// Scanning is shallow directory reading and one tiny subprocess; java itself is never executed.
#[cfg(target_os = "macos")]
pub fn system_detection_input() -> DetectionInput {
    let java_home = std::env::var_os("JAVA_HOME").map(PathBuf::from).filter(|p| !p.as_os_str().is_empty());
    let mut path_entries: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).collect())
        .unwrap_or_default();
    // Apple's /usr/bin/java is a trampoline that re-execs a JVM registered with the system; /usr itself is
    // not a Java home and nothing valid can be inferred from the entry, while every stock Mac has it.
    path_entries.retain(|entry| entry != Path::new("/usr/bin"));

    let mut sourced = Vec::new();
    // java_home -V lists every registered JVM ("<version> (<arch>) "<implementor>" - "<name>" <home>"), one
    // per line after a header. It exits non-zero when no JVM is registered at all; either way the picker
    // itself is optional input, so failures are simply no candidates.
    if let Ok(output) = std::process::Command::new("/usr/libexec/java_home").arg("-V").output()
        && output.status.success()
    {
        for line in String::from_utf8_lossy(&output.stderr).lines().chain(String::from_utf8_lossy(&output.stdout).lines()) {
            if let Some(home) = parse_java_home_v_line(line) {
                sourced.push((home, "java_home".to_string()));
            }
        }
    }
    // Scan roots: the machine and user JavaVirtualMachines folders (installer JDKs and brew casks register
    // there as .jdk bundles, often symlinks — dedup keys are canonicalized, so aliases collapse later), and
    // Homebrew's version-stable opt/ symlinks, whose libexec/openjdk.jdk the scan's grandchild pass finds.
    // /usr/local is x86_64 brew — worth listing because an x64 Java is exactly what a future Rosetta
    // fast-follow will want to find.
    let mut jvm_roots = vec![(PathBuf::from("/Library/Java/JavaVirtualMachines"), "JavaVirtualMachines".to_string())];
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        jvm_roots.push((PathBuf::from(home).join("Library/Java/JavaVirtualMachines"), "JavaVirtualMachines".to_string()));
    }
    for opt in [Path::new("/opt/homebrew/opt"), Path::new("/usr/local/opt")] {
        if let Ok(entries) = std::fs::read_dir(opt) {
            for entry in entries.flatten().map(|e| e.path()) {
                let name = entry.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
                if name.starts_with("openjdk") || name.starts_with("jdk") || name.starts_with("java") {
                    jvm_roots.push((entry, "Homebrew".to_string()));
                }
            }
        }
    }
    DetectionInput { java_home, path_entries, registry_homes: vec![], jvm_roots, sourced_homes: sourced, common_roots: vec![], explicit: vec![] }
}

/// One line of `java_home -V` output: `<version> (<arch>) "<implementor>" - "<title>" <home path>`.
/// The home is everything after the last quote; returns `None` for the header and malformed lines.
#[cfg(target_os = "macos")]
fn parse_java_home_v_line(line: &str) -> Option<PathBuf> {
    let line = line.trim();
    // The path cannot contain a quote in practice, so everything after the last one is the path.
    let home = line.rsplit_once('"')?.1.trim();
    if home.is_empty() || !line.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    Some(PathBuf::from(home))
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn system_detection_input() -> DetectionInput {
    let java_home = std::env::var_os("JAVA_HOME").map(PathBuf::from).filter(|p| !p.as_os_str().is_empty());
    let path_entries = std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).collect())
        .unwrap_or_default();
    DetectionInput { java_home, path_entries, registry_homes: vec![], jvm_roots: vec![], sourced_homes: vec![], common_roots: vec![], explicit: vec![] }
}

/// Validates a user-chosen java executable for an instance's custom Java setting, returning the executable
/// launch should spawn (the console-less sibling where the platform has one). On POSIX this *does* run the
/// binary (`-version`): the macOS traps a file check cannot see are a missing execute bit (downloads and
/// copies lose it) and a wrong-architecture or corrupt binary that dies at spawn — both surface as a clear
/// error here instead of a game that never starts. Output is captured, so the probe never reaches the user's
/// console regardless of the executable variant. Windows keeps its file-only validation: the traps are
/// POSIX-shaped (no execute bit, no unsigned-binary refusal), and probing there would also reject the inert
/// fake executables the demo root ships, which POSIX avoids by making its demo java a working script.
pub fn validate_custom_java(path: &Path) -> Result<PathBuf> {
    let file_name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    if !java::is_java_exe_name(&file_name) {
        bail!("{} is not a java executable ({})", path.display(), java::JAVA_EXE_NAMES.join(" or "));
    }
    if !path.is_file() {
        bail!("{} is not an existing java executable file", path.display());
    }
    let exe = preferred_sibling(path);
    probe_java(&exe)?;
    Ok(exe)
}

/// The console-less sibling executable when the platform has one and it exists (Windows javaw), otherwise
/// the chosen path unchanged.
fn preferred_sibling(path: &Path) -> PathBuf {
    if cfg!(windows) {
        let javaw = path.with_file_name("javaw.exe");
        if javaw != path && javaw.is_file() {
            return javaw;
        }
    }
    path.to_path_buf()
}

/// Runs `<exe> -version` and fails unless it starts and exits successfully. Every JVM prints its version to
/// stderr (HotSpot convention) or stdout and exits 0; the exact text is vendor-shaped, so the probe asserts
/// process success, not the output format.
#[cfg(unix)]
fn probe_java(exe: &Path) -> Result<()> {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::metadata(exe).is_ok_and(|m| m.permissions().mode() & 0o111 == 0) {
            bail!("{} is not executable (missing the execute bit — `chmod +x` would fix it)", exe.display());
        }
    }

    let mut command = Command::new(exe);
    command.arg("-version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().with_context(|| format!("{} does not start", exe.display()))?;
    // `-version` returns in well under a second for a working JVM; the timeout is only for a binary that
    // hangs (broken install, interference). std::process has no timed wait, so poll briefly.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match child.try_wait() {
            Ok(Some(_status)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                bail!("{} -version did not finish within 15 seconds", exe.display());
            }
            Err(e) => {
                let _ = child.kill();
                return Err(e).context(format!("waiting for {} -version", exe.display()));
            }
        }
    }
    let output = child.wait_with_output().context(format!("reading {} -version output", exe.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let text = if stderr.trim().is_empty() { stdout } else { stderr };
        let tail: String = text.trim().chars().take(300).collect();
        bail!("{} -version failed ({}): {}", exe.display(), output.status, tail);
    }
    Ok(())
}

/// Windows validation is file-only: see [`validate_custom_java`].
#[cfg(not(unix))]
fn probe_java(_exe: &Path) -> Result<()> {
    Ok(())
}

fn valid_component(component: &str) -> bool {
    !component.is_empty() && component.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

pub fn check_component(component: &str) -> Result<()> {
    if valid_component(component) {
        Ok(())
    } else {
        bail!("bad Java runtime component `{component}`")
    }
}

fn disk_usage(dir: &Path) -> (u64, u64) {
    let mut files = 0;
    let mut bytes = 0;
    for entry in walkdir::WalkDir::new(dir).into_iter().filter_map(|e| e.ok()).filter(|e| e.file_type().is_file()) {
        files += 1;
        bytes += entry.metadata().map_or(0, |m| m.len());
    }
    (files, bytes)
}

fn runtime_users(instances: &[Instance], dir: &Path) -> Vec<String> {
    let mut users = Vec::new();
    for inst in instances {
        let explicit = inst.config.java.path.as_ref().is_some_and(|p| inside(p, dir));
        let planned = read_json::<LaunchPlan>(&inst.plan_path()).ok().is_some_and(|plan| inside(&plan.java, dir));
        if explicit || planned {
            users.push(inst.config.name.clone());
        }
    }
    users.sort_by_key(|n| n.to_lowercase());
    users
}

/// Mojang runtimes present under `<root>/runtimes`, including broken ones (so Repair can fix them).
pub fn installed_runtimes(paths: &Paths) -> Result<Vec<JavaRuntimeInfo>> {
    let instances = instance::list(paths).unwrap_or_default();
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(paths.runtimes()) {
        for dir in entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
            let Some(component) = dir.file_name().and_then(|n| n.to_str()).map(str::to_string) else { continue };
            if component == ".trash" {
                continue;
            }
            // The release file lives in the runtime's home, which is inside jre.bundle on macOS.
            let release = release_info(&crate::java::runtime_home(&dir));
            let (_, bytes) = disk_usage(&dir);
            out.push(JavaRuntimeInfo {
                component,
                used_by: runtime_users(&instances, &dir),
                dir,
                version: release.version,
                major: release.major,
                vendor: release.vendor,
                arch: release.arch,
                size_bytes: bytes,
            });
        }
    }
    out.sort_by(|a, b| a.component.cmp(&b.component));
    Ok(out)
}

pub fn overview(paths: &Paths, input: DetectionInput) -> Result<JavaOverview> {
    Ok(JavaOverview { runtimes: installed_runtimes(paths)?, installs: detect(input) })
}

/// Removes a runtime that no instance references. The folder is first renamed aside, so a file locked by another
/// program never leaves a half-deleted runtime behind under its original name.
pub fn remove_runtime(paths: &Paths, component: &str) -> Result<CleanReport> {
    check_component(component)?;
    let dir = paths.runtimes().join(component);
    if !dir.is_dir() {
        bail!("Java runtime `{component}` isn't installed");
    }
    let users = runtime_users(&instance::list(paths).unwrap_or_default(), &dir);
    if !users.is_empty() {
        bail!("{component} is used by {}; remove those instances or change their Java first", users.join(", "));
    }
    let (files, bytes) = disk_usage(&dir);
    let trash_root = paths.runtimes().join(".trash");
    std::fs::create_dir_all(&trash_root)?;
    let trash = trash_root.join(format!("{component}-{}", uuid::Uuid::new_v4().simple()));
    std::fs::rename(&dir, &trash).with_context(|| format!("moving {component} aside before removal"))?;
    std::fs::remove_dir_all(&trash).with_context(|| format!("removing {}", trash.display()))?;
    Ok(CleanReport { files, bytes })
}

#[cfg(windows)]
fn expand_environment_strings(text: &str) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;

    let src: Vec<u16> = std::ffi::OsStr::new(text).encode_wide().chain(std::iter::once(0)).collect();
    let len = unsafe { ExpandEnvironmentStringsW(src.as_ptr(), std::ptr::null_mut(), 0) };
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    let written = unsafe { ExpandEnvironmentStringsW(src.as_ptr(), buf.as_mut_ptr(), len) };
    if written == 0 || written > len {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..written.saturating_sub(1) as usize]))
}

// Registry scanning is deliberately narrow: only the vendor roots launchers and JDK installers actually use, and
// only values that are documented install-home values. Anything found is still validated as a Java home on disk.
#[cfg(windows)]
fn registry_java_homes() -> Vec<(PathBuf, String)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, REG_EXPAND_SZ, REG_SZ, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
    };

    fn wide(text: &str) -> Vec<u16> {
        std::ffi::OsStr::new(text).encode_wide().chain(std::iter::once(0)).collect()
    }

    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe { RegCloseKey(self.0) };
        }
    }

    fn open(root: HKEY, path: &str, access: u32) -> Option<Key> {
        let path = wide(path);
        let mut key = std::ptr::null_mut();
        (unsafe { RegOpenKeyExW(root, path.as_ptr(), 0, access, &mut key) } == 0 && !key.is_null()).then_some(Key(key))
    }

    fn query_string(key: HKEY, name: &str) -> Option<String> {
        let name = wide(name);
        let mut kind = 0;
        let mut len = 0;
        if unsafe { RegQueryValueExW(key, name.as_ptr(), std::ptr::null(), &mut kind, std::ptr::null_mut(), &mut len) } != 0
            || (kind != REG_SZ && kind != REG_EXPAND_SZ)
            || len < 2 {
                return None;
            }
        let mut data = vec![0u8; len as usize];
        if unsafe { RegQueryValueExW(key, name.as_ptr(), std::ptr::null(), &mut kind, data.as_mut_ptr(), &mut len) } != 0 {
            return None;
        }
        let mut wide: Vec<u16> = data.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        while wide.last() == Some(&0) {
            wide.pop();
        }
        let value = String::from_utf16_lossy(&wide);
        if kind == REG_EXPAND_SZ { expand_environment_strings(&value) } else { Some(value) }
    }

    fn subkeys(key: HKEY) -> Vec<String> {
        let mut out = Vec::new();
        for index in 0..512u32 {
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            let err = unsafe {
                RegEnumKeyExW(key, index, buf.as_mut_ptr(), &mut len, std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut())
            };
            if err != 0 {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
        out
    }

    fn scan(key: HKEY, access: u32, depth: u32, vendor: &str, out: &mut Vec<(PathBuf, String)>) {
        for value in ["JavaHome", "InstallHome", "InstallDir", "Path", "Home"] {
            if let Some(home) = query_string(key, value).filter(|p| !p.trim().is_empty()) {
                out.push((PathBuf::from(home), vendor.to_string()));
            }
        }
        if depth == 0 {
            return;
        }
        for subkey in subkeys(key) {
            if let Some(child) = open(key, &subkey, access) {
                scan(child.0, access, depth - 1, vendor, out);
            }
        }
    }

    let roots = [
        (r"SOFTWARE\Eclipse Adoptium\JDK", "Eclipse Adoptium"),
        (r"SOFTWARE\Eclipse Adoptium\JRE", "Eclipse Adoptium"),
        (r"SOFTWARE\Microsoft\JDK", "Microsoft"),
        (r"SOFTWARE\Microsoft\Java", "Microsoft"),
        (r"SOFTWARE\Azul Systems\Zulu", "Azul Zulu"),
        (r"SOFTWARE\Azul Systems\Zulu 64-bit", "Azul Zulu"),
        (r"SOFTWARE\BellSoft\Liberica", "BellSoft Liberica"),
        (r"SOFTWARE\JavaSoft\JDK", "Oracle JavaSoft"),
        (r"SOFTWARE\JavaSoft\Java Development Kit", "Oracle JavaSoft"),
    ];
    let mut out = Vec::new();
    for access in [KEY_READ, KEY_READ | KEY_WOW64_32KEY] {
        for (root, vendor) in roots {
            if let Some(key) = open(HKEY_LOCAL_MACHINE, root, access) {
                scan(key.0, access, 5, vendor, &mut out);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instance::{InstanceConfig, Loader};

    #[cfg(windows)]
    #[test]
    fn expands_registry_environment_references() {
        let program_files = std::env::var("ProgramFiles").expect("ProgramFiles is set on Windows");
        let expanded = expand_environment_strings("%ProgramFiles%\\Vendor\\jdk-21").unwrap();
        assert_eq!(expanded, format!("{}\\Vendor\\jdk-21", program_files));
    }

    #[test]
    fn parses_release_files() {
        let release = parse_release(
            r#"
# a JDK release file
JAVA_VERSION="17.0.13"
IMPLEMENTOR="Eclipse Adoptium"
IMPLEMENTOR_VERSION="17.0.13+11"
OS_ARCH="x86_64"
OS_NAME="Windows"
"#,
        );
        assert_eq!(release.version, "17.0.13");
        assert_eq!(release.major, 17);
        assert_eq!(release.vendor, "Eclipse Adoptium");
        assert_eq!(release.arch, "x86_64");

        let old = parse_release("JAVA_VERSION=\"1.8.0_462\"\nIMPLEMENTOR=\"Oracle Corporation\"\nOS_ARCH=\"amd64\"\n");
        assert_eq!((old.version.as_str(), old.major, old.vendor.as_str(), old.arch.as_str()), ("1.8.0_462", 8, "Oracle Corporation", "amd64"));

        let plus_build = parse_release("JAVA_VERSION=\"25+36\"\n");
        assert_eq!(plus_build.major, 25);
    }

    /// Writes a fake install in the shape this platform's real installations have: on Windows `java.exe` and
    /// `javaw.exe`, elsewhere a lone `java` — plus the `release` file detection reads.
    fn write_install(home: &Path, version: &str, vendor: &str, arch: &str) {
        std::fs::create_dir_all(home.join("bin")).unwrap();
        if cfg!(windows) {
            std::fs::write(home.join("bin").join("java.exe"), b"java").unwrap();
            std::fs::write(home.join("bin").join("javaw.exe"), b"javaw").unwrap();
        } else {
            std::fs::write(home.join("bin").join("java"), b"java").unwrap();
        }
        std::fs::write(
            home.join("release"),
            format!("JAVA_VERSION=\"{version}\"\nIMPLEMENTOR=\"{vendor}\"\nOS_ARCH=\"{arch}\"\n"),
        )
        .unwrap();
    }

    #[test]
    fn detects_from_temp_dirs_and_deduplicates() {
        let root = std::env::temp_dir().join(format!("ferro-java-detect-{}", uuid::Uuid::new_v4().simple()));
        let adoptium = root.join("java-home").join("adoptium-17");
        let zulu = root.join("path").join("zulu-21");
        let microsoft = root.join("program-files").join("Microsoft").join("jdk-25");
        write_install(&adoptium, "17.0.13", "Eclipse Adoptium", "x86_64");
        write_install(&zulu, "21.0.7", "Azul Systems, Inc.", "x86_64");
        write_install(&microsoft, "25.0.1", "Microsoft", "x86_64");

        let input = DetectionInput {
            java_home: Some(adoptium.clone()),
            path_entries: vec![zulu.join("bin")],
            registry_homes: vec![(adoptium.clone(), "Eclipse Adoptium".into())],
            jvm_roots: vec![],
            common_roots: vec![root.join("program-files").join("Microsoft")],
            explicit: vec![(zulu.join("bin").join(java::JAVA_EXE_NAMES[0]), "Instance setting".into())],
            ..Default::default()
        };
        let installs = detect(input);
        assert_eq!(installs.len(), 3, "{installs:?}");
        assert_eq!(installs[0].major, 25, "sorted newest first");
        let adoptium = installs.iter().find(|i| i.home == adoptium).unwrap();
        assert_eq!(adoptium.major, 17);
        assert_eq!(adoptium.source, "JAVA_HOME", "the first source wins after de-duplication");
        assert!(adoptium.path.ends_with(java::JAVA_EXE_NAMES[0]));
        let zulu = installs.iter().find(|i| i.major == 21).unwrap();
        assert_eq!(zulu.vendor, "Azul Systems, Inc.");
        assert_eq!(zulu.arch, "x86_64");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn runtime_listing_sizes_and_usage() {
        let root = std::env::temp_dir().join(format!("ferro-java-runtimes-{}", uuid::Uuid::new_v4().simple()));
        let paths = Paths { root: root.clone() };
        // A runtime unpacks into <runtimes>/<component> with the platform's layout inside.
        let runtime = root.join("runtimes").join("java-runtime-epsilon");
        let home = crate::java::runtime_home(&runtime);
        write_install(&home, "25", "Microsoft", "x86_64");
        let inst = crate::instance::create(
            &paths,
            InstanceConfig { name: "Uses Java".into(), minecraft: "26.3".into(), loader: Loader::Vanilla, java: Default::default(), window: None, modpack: None, group: None, created: 0 },
        )
        .unwrap();
        let exe = crate::java::runtime_exe(&runtime);
        crate::meta::write_json(
            &inst.plan_path(),
            &LaunchPlan { key: "test".into(), java: exe, java_major: 25, main_class: "x".into(), jvm_args: vec![], game_args: vec![], quick_play_multiplayer: false, natives: vec![], check: vec![] },
        )
        .unwrap();

        let runtimes = installed_runtimes(&paths).unwrap();
        assert_eq!(runtimes.len(), 1);
        assert_eq!(runtimes[0].major, 25);
        assert!(runtimes[0].size_bytes > 0);
        assert_eq!(runtimes[0].used_by, ["Uses Java"]);
        assert!(remove_runtime(&paths, "java-runtime-epsilon").is_err(), "a used runtime can't be removed");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn inside_ignores_case_and_separators() {
        assert!(inside(Path::new(r"C:\Data\Runtimes\java-runtime\bin\javaw.exe"), Path::new("c:/data/runtimes/JAVA-RUNTIME")));
        assert!(!inside(Path::new(r"C:\Data\Runtimes\java-runtime-extra\bin\javaw.exe"), Path::new(r"C:\Data\Runtimes\java-runtime")));
    }

    #[cfg(not(windows))]
    #[test]
    fn inside_ignores_case_on_unix() {
        assert!(inside(Path::new("/x/runtimes/java-runtime/bin/java"), Path::new("/x/runtimes/java-runtime")));
        assert!(!inside(Path::new("/x/runtimes/java-runtime-extra/bin/java"), Path::new("/x/runtimes/java-runtime")));
    }

    // Keys collapse symlinks only off Windows: that is what makes the Homebrew `opt` symlink, the
    // JavaVirtualMachines alias and the Cellar path of one macOS install a single detected entry.
    #[cfg(not(windows))]
    #[test]
    fn symlinked_aliases_of_one_install_deduplicate() {
        let root = std::env::temp_dir().join(format!("ferro-java-alias-{}", uuid::Uuid::new_v4().simple()));
        let cellar = root.join("cellar").join("openjdk-21");
        write_install(&cellar, "21.0.7", "Homebrew", "aarch64");
        let alias = root.join("jvms").join("openjdk.jdk");
        std::fs::create_dir_all(alias.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&cellar, &alias).unwrap();

        let input = DetectionInput {
            sourced_homes: vec![(cellar.clone(), "Homebrew".into()), (alias, "JavaVirtualMachines".into())],
            ..Default::default()
        };
        let installs = detect(input);
        assert_eq!(installs.len(), 1, "both spellings are the same install: {installs:?}");
        assert_eq!(installs[0].source, "Homebrew", "the first source wins");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn parses_java_home_v_listing_lines() {
        // Shape copied from a real /usr/libexec/java_home -V run.
        let line = r#"    17.0.20.1 (arm64) "Homebrew" - "OpenJDK 17.0.20.1" /opt/homebrew/Cellar/openjdk@17/17.0.20.1/libexec/openjdk.jdk/Contents/Home"#;
        assert_eq!(
            parse_java_home_v_line(line),
            Some(PathBuf::from("/opt/homebrew/Cellar/openjdk@17/17.0.20.1/libexec/openjdk.jdk/Contents/Home"))
        );
        assert_eq!(parse_java_home_v_line("Matching Java Virtual Machines (1):"), None);
        assert_eq!(parse_java_home_v_line(""), None);
        // A path with spaces still parses: only quotes delimit it.
        let spaced = r#"    21.0.5 (arm64) "Oracle Corporation" - "Java SE 21" /Library/Java/JavaVirtualMachines/jdk 21.jdk/Contents/Home"#;
        assert_eq!(parse_java_home_v_line(spaced), Some(PathBuf::from("/Library/Java/JavaVirtualMachines/jdk 21.jdk/Contents/Home")));
    }

    #[test]
    fn java_home_resolves_bundle_shapes() {
        if cfg!(target_os = "macos") {
            assert_eq!(java_home(Path::new("/Library/Java/JavaVirtualMachines/openjdk.jdk")), Path::new("/Library/Java/JavaVirtualMachines/openjdk.jdk/Contents/Home"));
            assert_eq!(java_home(Path::new("/Library/Java/JavaVirtualMachines/openjdk.jdk/Contents")), Path::new("/Library/Java/JavaVirtualMachines/openjdk.jdk/Contents/Home"));
        }
        let exe = Path::new("/x/home/bin").join(java::JAVA_EXE_NAMES[0]);
        assert_eq!(java_home(&exe), Path::new("/x/home"));
        assert_eq!(java_home(Path::new("/x/home/bin")), Path::new("/x/home"));
    }

    #[test]
    fn custom_java_validation_rejects_missing_and_wrong_names() {
        let root = std::env::temp_dir().join(format!("ferro-java-validate-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        assert!(validate_custom_java(&root.join("bin").join(java::JAVA_EXE_NAMES[0])).is_err(), "missing file");
        let wrong_name = root.join("bin").join("javac");
        std::fs::create_dir_all(wrong_name.parent().unwrap()).unwrap();
        std::fs::write(&wrong_name, b"x").unwrap();
        assert!(validate_custom_java(&wrong_name).is_err(), "javac is not a java executable");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn custom_java_validation_probes_and_requires_the_execute_bit() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("ferro-java-probe-{}", uuid::Uuid::new_v4().simple()));
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        // A shell script standing in for java: prints a HotSpot-shaped version line to stderr and exits 0.
        let java = bin.join("java");
        std::fs::write(&java, "#!/bin/sh\necho 'openjdk version \"21.0.7\" test' 1>&2\n").unwrap();
        std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = validate_custom_java(&java).unwrap_err().to_string();
        assert!(err.contains("execute bit"), "{err}");
        std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(validate_custom_java(&java).unwrap(), java);

        // A binary that runs but fails is still rejected.
        std::fs::write(&java, "#!/bin/sh\nexit 1\n").unwrap();
        assert!(validate_custom_java(&java).is_err(), "a crashing java is not valid");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The macOS JDK shape: `*.jdk/Contents/Home` bundles under a scan root, plus Homebrew's `libexec` nesting.
    /// On Windows nothing produces `jvm_roots`, but the scan itself is platform-neutral.
    #[test]
    fn jvm_roots_scan_bundles_and_deduplicate() {
        let root = std::env::temp_dir().join(format!("ferro-java-jvms-{}", uuid::Uuid::new_v4().simple()));
        let jvms = root.join("jvms");
        let temurin = jvms.join("temurin-17.jdk").join("Contents").join("Home");
        write_install(&temurin, "17.0.13", "Eclipse Adoptium", "aarch64");
        let zulu = jvms.join("zulu-8.jdk").join("Contents").join("Home");
        write_install(&zulu, "1.8.0_482", "Azul Systems, Inc.", "aarch64");
        let cellar = root.join("cellar").join("libexec");
        let brewed = cellar.join("openjdk.jdk").join("Contents").join("Home");
        write_install(&brewed, "23.0.2", "Homebrew", "aarch64");
        // Not a bundle: no Contents/Home, must be skipped (and the plain folder must not swallow the scan).
        std::fs::create_dir_all(jvms.join("not-a-jdk")).unwrap();

        let input = DetectionInput {
            jvm_roots: vec![(jvms.clone(), "JavaVirtualMachines".into()), (cellar, "Homebrew".into())],
            // The bundle root itself counts as a home reference too.
            explicit: vec![(jvms.join("temurin-17.jdk"), "Instance setting".into())],
            ..DetectionInput::default()
        };
        let installs = detect(input);
        assert_eq!(installs.len(), 3, "{installs:?}");
        assert!(installs.iter().all(|i| i.home.ends_with("Home")), "{installs:?}");
        let temurin = installs.iter().find(|i| i.vendor == "Eclipse Adoptium").unwrap();
        assert_eq!(temurin.source, "JavaVirtualMachines", "the scan root wins over the later explicit duplicate");
        if cfg!(windows) {
            assert!(temurin.path.ends_with("javaw.exe"));
        } else {
            assert!(temurin.path.ends_with("bin/java"));
        }
        assert!(installs.iter().any(|i| i.major == 8 && i.source == "JavaVirtualMachines"));
        assert!(installs.iter().any(|i| i.major == 23 && i.source == "Homebrew"));
        std::fs::remove_dir_all(root).unwrap();
    }
}
