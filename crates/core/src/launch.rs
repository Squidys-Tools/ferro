//! Turns an instance into a running game.
//!
//! The slow path (`prepare`) resolves metadata, downloads everything and writes a `LaunchPlan` next to the instance.
//! Later launches take the fast path: read the plan, `stat` the files it lists, substitute the account and spawn.

use std::collections::HashMap;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::auth::LaunchAuth;
use crate::download::{Download, ProgressFn, Verify};
use crate::instance::{Instance, LoaderKind};
use crate::meta::{self, Arg, AssetIndex, Meta, read_json, write_json};
use crate::paths::Paths;
use crate::rules::{self, Env};
use crate::servers::ServerAddress;
use crate::{LAUNCHER_NAME, LAUNCHER_VERSION, java};

/// Bump when the plan layout or argument construction changes, so old plans are rebuilt.
const PLAN_FORMAT: u32 = 4;
const RESOURCES_URL: &str = "https://resources.download.minecraft.net";
#[cfg(windows)]
const DETACHED_PROCESS: u32 = 0x0000_0008;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

#[derive(Debug, Serialize, Deserialize)]
pub struct LaunchPlan {
    pub key: String,
    pub java: PathBuf,
    pub java_major: u32,
    pub main_class: String,
    /// Still contains per-launch placeholders such as `${auth_access_token}`; tokens are never written to disk.
    pub jvm_args: Vec<String>,
    pub game_args: Vec<String>,
    /// The version JSON has a conditional `--quickPlayMultiplayer` argument (Minecraft 1.20+).
    pub quick_play_multiplayer: bool,
    pub natives: Vec<NativeJar>,
    pub check: Vec<FileCheck>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct NativeJar {
    pub path: PathBuf,
    pub exclude: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FileCheck {
    pub path: PathBuf,
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Timings {
    /// True when a cached plan was used and nothing was resolved or downloaded.
    pub fast_path: bool,
    pub prepare_ms: u64,
    pub spawn_ms: u64,
}

pub struct Launched {
    pub child: Child,
    pub timings: Timings,
    pub check: Option<crate::preflight::LaunchCheck>,
    pub auth_required: Option<crate::auth::ReauthRequired>,
}

pub(crate) fn plan_key(instance: &Instance) -> String {
    let c = &instance.config;
    serde_json::to_string(&(PLAN_FORMAT, &c.minecraft, &c.loader, &c.java, &c.window, &instance.dir)).expect("serializable")
}

pub async fn launch(
    http: &reqwest::Client,
    paths: &Paths,
    instance: &Instance,
    auth: &LaunchAuth,
    server: Option<&ServerAddress>,
    verify: Verify,
    progress: &ProgressFn,
) -> Result<Launched> {
    let start = Instant::now();
    let key = plan_key(instance);
    let cached = read_json::<LaunchPlan>(&instance.plan_path())
        .ok()
        .filter(|p| verify == Verify::Size && p.key == key && p.check.iter().all(is_present));
    let fast_path = cached.is_some();
    let plan = match cached {
        Some(plan) => plan,
        None => {
            let plan = prepare(http, paths, instance, key, verify, progress).await?;
            write_json(&instance.plan_path(), &plan)?;
            plan
        }
    };
    extract_natives(&plan, instance)?;
    let prepare_ms = start.elapsed().as_millis() as u64;

    let spawn_start = Instant::now();
    let vars = auth_vars(auth);
    let server_args = server.map(|s| multiplayer_args(plan.quick_play_multiplayer, s)).unwrap_or_default();
    let args = plan
        .jvm_args
        .iter()
        .map(|a| substitute(a, &vars))
        .chain(std::iter::once(plan.main_class.clone()))
        .chain(plan.game_args.iter().map(|a| substitute(a, &vars)))
        .chain(server_args);

    for dir in [instance.game_dir(), instance.cache_dir(), instance.natives_dir()] {
        std::fs::create_dir_all(dir)?;
    }
    let log_path = instance.log_path();
    std::fs::create_dir_all(log_path.parent().expect("log has a parent"))?;
    // The game writes straight to a file rather than a pipe, so it keeps running if the launcher exits.
    let log = std::fs::File::create(&log_path)?;
    crate::sys::stop_inheriting_std_handles();
    let mut command = Command::new(&plan.java);
    command
        .args(args)
        .current_dir(instance.game_dir())
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    // Windows: no console window, and an independent process group so Ctrl+C in the launcher's terminal never
    // reaches the game. POSIX equivalent of the group: the game leads its own process group, so a terminal
    // SIGINT aimed at the launcher doesn't hit it. There is no console concept to suppress.
    #[cfg(windows)]
    command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let child = command.spawn().with_context(|| format!("starting {}", plan.java.display()))?;

    Ok(Launched { child, timings: Timings { fast_path, prepare_ms, spawn_ms: spawn_start.elapsed().as_millis() as u64 }, check: None, auth_required: None })
}

fn auth_vars(auth: &LaunchAuth) -> HashMap<&'static str, String> {
    [
        ("auth_player_name", auth.name.clone()),
        ("auth_uuid", auth.uuid.clone()),
        ("auth_access_token", auth.access_token.clone()),
        // Very old versions expect the legacy session form, not the bare token.
        ("auth_session", format!("token:{}:{}", auth.access_token, auth.uuid)),
        ("user_type", auth.user_type.to_string()),
        ("auth_xuid", "0".to_string()),
        ("clientid", String::new()),
    ]
    .into()
}

fn is_present(f: &FileCheck) -> bool {
    std::fs::metadata(&f.path).is_ok_and(|m| f.size.is_none_or(|s| s == m.len()))
}

/// What the version's libraries resolve to on one platform: files to download, the classpath order, and
/// legacy native jars to extract. Pure assembly — nothing is downloaded — so fixtures can assert exactly
/// which artifacts a real version JSON selects on each OS.
pub(crate) struct LibrarySelection {
    pub downloads: Vec<Download>,
    pub classpath: Vec<PathBuf>,
    /// Pre-1.19 extraction-scheme native jars. Modern versions leave this empty: their natives stay on
    /// the classpath as ordinary artifacts and LWJGL picks the right dylib inside them.
    pub natives: Vec<NativeJar>,
}

/// Resolves the rule-filtered libraries of `version` against the `env` platform. Two selection schemes:
///
/// - **Legacy** (≤ 1.18): a library's `natives` map keys the host OS in Mojang's rule spelling (`windows`,
///   `osx`, `linux`) onto a classifier name, and that classifier jar is extracted into the natives
///   directory at launch. macOS keys are always `osx`; the classifier *value* varies (`natives-macos` vs
///   `natives-osx`) and is taken verbatim from the JSON.
/// - **Modern** (1.19+): no `natives` blocks. Native-carrying jars are ordinary artifact entries whose
///   Maven coordinate ends in a classifier (`natives-macos-arm64`), gated only by `os.name` rules, and
///   they simply join the classpath. The rule filter does the entire selection — there is deliberately no
///   arch filtering here, because Mojang ships both x64 and arm64 macOS artifacts and LWJGL 3.3.x jars lay
///   their dylibs out arch-aware internally.
pub(crate) fn select_libraries(version: &meta::VersionJson, env: &Env, libraries: &Path) -> Result<LibrarySelection> {
    let mut downloads = Vec::new();
    let mut classpath = Vec::new();
    let mut natives = Vec::new();
    for lib in version.libraries.iter().filter(|l| rules::allowed(&l.rules, env)) {
        // `${arch}` substitution is Mojang's JVM-bitness spelling ("32"/"64"), which no macOS legacy key
        // ever uses; kept generic because Linux/Windows keys do. It follows the *env* arch (the JVM the
        // plan targets), not the host's compile-time width — those differ under translation.
        if let Some(classifier) = lib.natives.as_ref().and_then(|n| n.get(env.os_name)) {
            let bitness = if env.arch == "x86" { "32" } else { "64" };
            let classifier = classifier.replace("${arch}", bitness);
            if let Some(art) = lib.downloads.as_ref().and_then(|d| d.classifiers.as_ref()).and_then(|c| c.get(&classifier)) {
                let rel = match &art.path {
                    Some(p) => {
                        meta::contained_path(p)?;
                        p.clone()
                    }
                    None => meta::maven_path(&format!("{}:{classifier}", lib.name))?,
                };
                let path = libraries.join(rel);
                downloads.push(Download { url: art.url.clone(), path: path.clone(), sha1: art.sha1.clone(), sha512: None, size: art.size, max_size: None });
                natives.push(NativeJar { path, exclude: lib.extract.clone().unwrap_or_default().exclude });
            }
        }
        let artifact = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref());
        let (url, rel, sha1, size) = match artifact {
            Some(a) => {
                if let Some(path) = &a.path {
                    meta::contained_path(path)?;
                }
                (a.url.clone(), a.path.clone().map_or_else(|| meta::maven_path(&lib.name), Ok)?, a.sha1.clone(), a.size)
            }
            // Old native-only entries (e.g. lwjgl-platform) have no main artifact.
            None if lib.natives.is_some() => continue,
            None => {
                let rel = meta::maven_path(&lib.name)?;
                let base = lib.url.as_deref().unwrap_or("https://libraries.minecraft.net/");
                (format!("{}/{}", base.trim_end_matches('/'), meta::url_path(&rel)), rel, lib.sha1.clone(), lib.size)
            }
        };
        let path = libraries.join(rel);
        if !url.is_empty() {
            downloads.push(Download { url, path: path.clone(), sha1, sha512: None, size, max_size: None });
        }
        classpath.push(path);
    }
    Ok(LibrarySelection { downloads, classpath, natives })
}

async fn prepare(
    http: &reqwest::Client,
    paths: &Paths,
    instance: &Instance,
    key: String,
    verify: Verify,
    progress: &ProgressFn,
) -> Result<LaunchPlan> {
    let cfg = &instance.config;
    let meta = Meta { http, paths };
    let file_http = crate::installer::executable_client();
    progress("metadata", 0, 1);
    let manifest = meta.manifest(false).await?;
    let vanilla_entry = manifest.find(&cfg.minecraft)?;
    let vanilla_id = vanilla_entry.id.clone();
    let vanilla_version = meta.vanilla(vanilla_entry).await?;

    let mut env = Env::current();
    if cfg.window.is_some() {
        env.features.insert("has_custom_resolution");
    }
    // The v1 macOS-arm64 gate: vanilla metadata decides native coverage in practice (loaders do not repack
    // LWJGL), so refuse before spending bandwidth on a client jar, a runtime or installer files for a game
    // that cannot start on this host. The assembled version is re-checked below for exactness.
    crate::version_support::check_launchable(&vanilla_version, &env)?;

    let mut extra_files = Vec::new();
    let mut client_override = None;
    let version = match cfg.loader.kind_and_version() {
        None => vanilla_version.clone(),
        Some((kind @ (LoaderKind::Fabric | LoaderKind::Quilt), loader_version)) => {
            let loader = meta.loader_profile(kind, &cfg.minecraft, loader_version).await?;
            meta::merge(vanilla_version.clone(), loader)
        }
        Some((kind @ (LoaderKind::NeoForge | LoaderKind::Forge), loader_version)) => {
            let (component, _) = vanilla_version.java_version.as_ref().map_or(("jre-legacy".to_string(), 8), |j| (j.component.clone(), j.major_version));
            let game_java = match &cfg.java.path {
                Some(path) => path.clone(),
                None => java::ensure_runtime(file_http, paths, &component, progress).await?,
            };
            // Processors need console output for diagnostics; java.exe is the same runtime as javaw.exe.
            let processor_java = if game_java.file_name().is_some_and(|n| n == "javaw.exe") {
                let console = game_java.with_file_name("java.exe");
                if console.is_file() { console } else { game_java.clone() }
            } else {
                game_java.clone()
            };
            let client = vanilla_version.downloads.as_ref().and_then(|d| d.client.as_ref()).context("version has no client download")?;
            let client_jar = paths.client_jar(&vanilla_id);
            file_http.ensure_all(
                "game files",
                vec![Download { url: client.url.clone(), path: client_jar.clone(), sha1: Some(client.sha1.clone()), sha512: None, size: Some(client.size), max_size: None }],
                Verify::Hash,
                1,
                progress,
            )
            .await?;
            let installed = crate::installer::install(
                paths,
                &crate::installer::InstallRequest { kind, minecraft: &cfg.minecraft, loader: loader_version, java: &processor_java, minecraft_jar: &client_jar },
                progress,
            )
            .await?;
            // FML's ignoreList uses `${version_name}.jar`; give the client jar the loader version's file name.
            let loader_jar = paths.root.join("versions").join(&installed.version.id).join(format!("{}.jar", installed.version.id));
            if let Some(parent) = loader_jar.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(&client_jar, &loader_jar).with_context(|| format!("copying the client jar to {}", loader_jar.display()))?;
            extra_files = installed.extra_files;
            extra_files.push(loader_jar.clone());
            client_override = Some(loader_jar);
            meta::merge(vanilla_version.clone(), installed.version)
        }
    };
    progress("metadata", 1, 1);

    // Exactness check on the assembled version (in practice identical to the vanilla check above; loaders
    // do not ship LWJGL replacements). Kept as the final authority so the gate does not depend on the
    // early-exit shortcut.
    crate::version_support::check_launchable(&version, &env)?;

    let libraries = paths.libraries();
    let selection = select_libraries(&version, &env, &libraries)?;
    let mut files = selection.downloads;
    let mut classpath = selection.classpath;
    let natives = selection.natives;

    let client = version.downloads.as_ref().and_then(|d| d.client.as_ref()).context("version has no client download")?;
    let client_jar = paths.client_jar(&vanilla_id);
    files.push(Download { url: client.url.clone(), path: client_jar.clone(), sha1: Some(client.sha1.clone()), sha512: None, size: Some(client.size), max_size: None });
    classpath.push(client_override.unwrap_or(client_jar));

    let mut logging_arg = None;
    if let Some(log) = version.logging.as_ref().and_then(|l| l.client.as_ref()) {
        let path = paths.assets().join("log_configs").join(&log.file.id);
        logging_arg = Some(log.argument.replace("${path}", &path.display().to_string()));
        files.push(Download { url: log.file.url.clone(), path, sha1: Some(log.file.sha1.clone()), sha512: None, size: Some(log.file.size), max_size: None });
    }

    let index_ref = version.asset_index.as_ref().context("version has no asset index")?;
    let index_path = paths.assets().join("indexes").join(format!("{}.json", index_ref.id));
    let index_file = Download { url: index_ref.url.clone(), path: index_path.clone(), sha1: Some(index_ref.sha1.clone()), sha512: None, size: Some(index_ref.size), max_size: None };
    file_http.ensure_all("metadata", vec![index_file.clone()], Verify::Hash, 1, progress).await?;
    let index: AssetIndex = read_json(&index_path)?;
    let objects = paths.assets().join("objects");
    let assets = index.objects.values().map(|o| {
        let prefix = &o.hash[..2];
        Download {
            url: format!("{RESOURCES_URL}/{prefix}/{}", o.hash),
            path: objects.join(prefix).join(&o.hash),
            sha1: Some(o.hash.clone()),
            sha512: None,
            size: Some(o.size),
            max_size: None,
        }
    });

    let (component, java_major) = version
        .java_version
        .as_ref()
        .map_or(("jre-legacy".to_string(), 8), |j| (j.component.clone(), j.major_version));

    let mut check: Vec<FileCheck> = files.iter().map(|d| FileCheck { path: d.path.clone(), size: d.size }).collect();
    check.push(FileCheck { path: index_path, size: Some(index_ref.size) });
    for path in extra_files {
        let size = std::fs::metadata(&path).ok().map(|m| m.len());
        check.push(FileCheck { path, size });
    }
    let mut all = files;
    all.extend(assets);

    let java_task = async {
        match &cfg.java.path {
            Some(p) => Ok(p.clone()),
            None => java::ensure_runtime(file_http, paths, &component, progress).await,
        }
    };
    let (java, ()) = tokio::try_join!(java_task, file_http.ensure_all("game files", all, verify, 48, progress))?;
    check.push(FileCheck { path: java.clone(), size: None });

    let compact_headers = java_major >= 25;
    let mut base_cds = cfg.java.path.is_some();
    if !base_cds && java_major >= 17 {
        progress("optimizing java", 0, 1);
        base_cds = java::ensure_base_cds(&java, compact_headers).await.is_ok();
        progress("optimizing java", 1, 1);
    }
    let cds = base_cds && cfg.java.class_data_sharing && java_major >= 19;

    let assets_root = paths.assets().display().to_string();
    let separator = crate::sys::CLASSPATH_SEPARATOR.to_string();
    let cp = classpath.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(&separator);
    let (width, height) = cfg.window.map_or((0, 0), |w| (w.width, w.height));
    let vars: HashMap<&str, String> = [
        ("version_name", version.id.clone()),
        ("version_type", version.kind.clone().unwrap_or_else(|| "release".into())),
        ("game_directory", instance.game_dir().display().to_string()),
        ("assets_root", assets_root.clone()),
        ("game_assets", assets_root),
        ("assets_index_name", index_ref.id.clone()),
        ("natives_directory", instance.natives_dir().display().to_string()),
        ("library_directory", libraries.display().to_string()),
        ("launcher_name", LAUNCHER_NAME.to_string()),
        ("launcher_version", LAUNCHER_VERSION.to_string()),
        ("classpath", cp),
        ("classpath_separator", separator),
        ("user_properties", "{}".to_string()),
        ("resolution_width", width.to_string()),
        ("resolution_height", height.to_string()),
    ]
    .into();

    let eval = |args: &[Arg]| -> Vec<String> { eval_args(args, &env, &vars) };

    let java_cfg = &cfg.java;
    if java_cfg.memory_min_mb > java_cfg.memory_max_mb {
        bail!("memory_min_mb ({}) is larger than memory_max_mb ({})", java_cfg.memory_min_mb, java_cfg.memory_max_mb);
    }
    let mut jvm_args = vec![format!("-Xms{}M", java_cfg.memory_min_mb), format!("-Xmx{}M", java_cfg.memory_max_mb)];
    if compact_headers {
        // Smaller object headers: roughly 10% less heap for the same world.
        jvm_args.push("-XX:+UseCompactObjectHeaders".into());
    }
    if cds {
        jvm_args.push("-XX:+AutoCreateSharedArchive".into());
        jvm_args.push(format!("-XX:SharedArchiveFile={}", instance.cache_dir().join("classes.jsa").display()));
    }
    let game_args = match &version.arguments {
        Some(a) if !a.jvm.is_empty() => {
            jvm_args.extend(eval(&a.jvm));
            eval(&a.game)
        }
        _ => {
            jvm_args.extend(eval(&[
                Arg::Plain("-Djava.library.path=${natives_directory}".into()),
                Arg::Plain("-cp".into()),
                Arg::Plain("${classpath}".into()),
            ]));
            let legacy = version.minecraft_arguments.as_deref().unwrap_or_default();
            legacy.split_whitespace().map(|a| substitute(a, &vars)).collect()
        }
    };
    jvm_args.extend(logging_arg);
    jvm_args.extend(java_cfg.extra_args.iter().cloned());

    Ok(LaunchPlan {
        key,
        java,
        java_major,
        main_class: version.main_class.clone().context("version has no main class")?,
        jvm_args,
        game_args,
        quick_play_multiplayer: supports_quick_play_multiplayer(&version),
        natives,
        check,
    })
}

/// Whether the version JSON carries the conditional quick-play argument Mojang added in 1.20.
fn supports_quick_play_multiplayer(version: &meta::VersionJson) -> bool {
    version.arguments.as_ref().is_some_and(|arguments| {
        arguments.game.iter().any(|arg| match arg {
            Arg::Conditional { rules, value } => {
                value.iter().any(|v| v == "--quickPlayMultiplayer")
                    && rules.iter().any(|rule| rule.features.as_ref().is_some_and(|features| features.get("is_quick_play_multiplayer") == Some(&true)))
            }
            Arg::Plain(_) => false,
        })
    })
}

fn multiplayer_args(quick_play: bool, server: &ServerAddress) -> Vec<String> {
    if quick_play {
        vec!["--quickPlayMultiplayer".into(), server.host_port()]
    } else {
        vec!["--server".into(), server.host.clone(), "--port".into(), server.port.to_string()]
    }
}

/// Expands one version-JSON argument list: conditional entries survive only when their rules allow them in
/// `env`, then every `${...}` placeholder is substituted. Pure, so fixtures assert exactly which arguments a
/// real version JSON emits per OS (notably `-XstartOnFirstThread` on macOS and nothing Windows-shaped).
pub(crate) fn eval_args(args: &[Arg], env: &Env, vars: &HashMap<&str, String>) -> Vec<String> {
    args.iter()
        .flat_map(|a| match a {
            Arg::Plain(s) => vec![s.clone()],
            Arg::Conditional { rules, value } if rules::allowed(rules, env) => value.iter().cloned().collect(),
            Arg::Conditional { .. } => vec![],
        })
        .map(|a| substitute(&a, vars))
        .collect()
}

fn substitute(arg: &str, vars: &HashMap<&str, String>) -> String {
    if !arg.contains("${") {
        return arg.to_string();
    }
    let mut out = arg.to_string();
    for (k, v) in vars {
        out = out.replace(&format!("${{{k}}}"), v);
    }
    out
}

/// Extracts pre-1.19 native jars once per plan; modern versions load natives from the classpath.
fn extract_natives(plan: &LaunchPlan, instance: &Instance) -> Result<()> {
    let dir = instance.natives_dir();
    let marker = dir.join(".ferro-plan");
    if plan.natives.is_empty() || std::fs::read_to_string(&marker).is_ok_and(|k| k == plan.key) {
        return Ok(());
    }
    std::fs::create_dir_all(&dir)?;
    for jar in &plan.natives {
        extract_jar(&jar.path, &dir, &jar.exclude).with_context(|| format!("extracting {}", jar.path.display()))?;
    }
    crate::fs::write_atomic(&marker, plan.key.as_bytes())?;
    Ok(())
}

fn extract_jar(jar: &Path, dest: &Path, exclude: &[String]) -> Result<()> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(jar)?)?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let Some(name) = entry.enclosed_name() else { continue };
        let name_str = name.to_string_lossy().replace('\\', "/");
        if entry.is_dir() || exclude.iter().any(|e| name_str.starts_with(e.as_str())) {
            continue;
        }
        let out = dest.join(name);
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::io::copy(&mut entry, &mut std::fs::File::create(out)?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substitutes_known_placeholders_only() {
        let vars: HashMap<&str, String> = [("version_name", "26.3".to_string())].into();
        assert_eq!(substitute("--version=${version_name}", &vars), "--version=26.3");
        assert_eq!(substitute("${auth_access_token}", &vars), "${auth_access_token}");
    }

    #[test]
    fn msa_auth_session_uses_legacy_token_form() {
        let auth = LaunchAuth { name: "Player".into(), uuid: "uuid-1".into(), access_token: "access-1".into(), user_type: "msa" };
        let vars = auth_vars(&auth);
        assert_eq!(vars["auth_session"], "token:access-1:uuid-1");
        assert_eq!(vars["user_type"], "msa");
    }

    #[test]
    fn quick_play_support_comes_from_the_version_json() {
        let modern: meta::VersionJson = serde_json::from_str(
            r#"{
                "id":"1.20.1",
                "arguments":{"game":[
                    "--demo",
                    {"rules":[{"action":"allow","features":{"is_quick_play_multiplayer":true}}],"value":["--quickPlayMultiplayer","${quickPlayMultiplayer}"]}
                ]}
            }"#,
        )
        .unwrap();
        let old: meta::VersionJson = serde_json::from_str(r#"{"id":"1.19.4","arguments":{"game":["--demo"]}}"#).unwrap();
        assert!(supports_quick_play_multiplayer(&modern));
        assert!(!supports_quick_play_multiplayer(&old));
    }

    #[tokio::test]
    async fn fully_present_cached_launch_does_not_touch_the_network() {
        let root = std::env::temp_dir().join(format!("ferro-offline-launch-{}", uuid::Uuid::new_v4().simple()));
        let paths = Paths { root: root.clone() };
        let instance = crate::instance::create(
            &paths,
            crate::instance::InstanceConfig {
                name: "offline".into(),
                minecraft: "1.20.1".into(),
                loader: crate::instance::Loader::Vanilla,
                java: crate::instance::JavaSettings::default(),
                window: None,
                modpack: None,
                group: None,
                created: 0,
            },
        )
        .unwrap();

        let manifest = meta::Manifest {
            latest: meta::Latest { release: "1.20.1".into(), snapshot: "1.20.1".into() },
            versions: vec![meta::ManifestEntry {
                id: "1.20.1".into(),
                kind: "release".into(),
                url: "http://127.0.0.1:9/version.json".into(),
                sha1: "0".repeat(40),
                release_time: String::new(),
            }],
        };
        write_json(&paths.meta().join("version_manifest_v2.json"), &manifest).unwrap();

        let checked = root.join("checked.bin");
        std::fs::write(&checked, b"ok").unwrap();
        // Any executable that starts and exits quietly stands in for the JVM; the test is about skipping the
        // network, not about the child.
        #[cfg(windows)]
        let (cmd, exit_args) = (
            std::env::var_os("COMSPEC").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\cmd.exe")),
            vec!["/c".to_string(), "exit".to_string(), "0".to_string()],
        );
        #[cfg(unix)]
        let (cmd, exit_args) = (PathBuf::from("/bin/sh"), vec!["-c".to_string(), "exit 0".to_string()]);
        let plan = LaunchPlan {
            key: plan_key(&instance),
            java: cmd,
            java_major: 17,
            main_class: "offline.Main".into(),
            jvm_args: exit_args,
            game_args: vec![],
            quick_play_multiplayer: false,
            natives: vec![],
            check: vec![FileCheck { path: checked, size: Some(2) }],
        };
        write_json(&instance.plan_path(), &plan).unwrap();
        let progress: ProgressFn = std::sync::Arc::new(|_, _, _| {});
        let auth = LaunchAuth { name: "Offline".into(), uuid: "0".repeat(32), access_token: String::new(), user_type: "offline" };
        let launched = launch(&crate::download::client(), &paths, &instance, &auth, None, Verify::Size, &progress).await.unwrap();
        assert!(launched.timings.fast_path);
        let mut child = launched.child;
        let _ = child.kill();
        let _ = child.wait();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn multiplayer_arguments_pick_quick_play_or_legacy() {
        let server = ServerAddress { host: "example.com".into(), port: 25566 };
        assert_eq!(multiplayer_args(true, &server), ["--quickPlayMultiplayer", "example.com:25566"]);
        assert_eq!(multiplayer_args(false, &server), ["--server", "example.com", "--port", "25566"]);
    }

    // -------------------------------------------------------------------------------------------------------------
    // Real-metadata fixtures: actual Mojang version JSONs evaluated as each OS would. These are the stream-2
    // acceptance tests for rules/natives selection; they run on every platform because the evaluation is
    // env-driven, which is exactly what they prove.

    fn fixture_version(id: &str) -> meta::VersionJson {
        let text = match id {
            "1.21.11" => include_str!("../fixtures/version_meta/1.21.11.json"),
            "1.18.2" => include_str!("../fixtures/version_meta/1.18.2.json"),
            other => panic!("no fixture for {other}"),
        };
        serde_json::from_str(text).unwrap()
    }

    fn env_for(os_name: &'static str, arch: &'static str) -> Env {
        let os_version = if os_name == "osx" { (26, 6, 2) } else { (10, 0, 26100) };
        Env { os_name, arch, os_version, features: std::collections::HashSet::new() }
    }

    fn file_names(paths: &[PathBuf]) -> Vec<String> {
        paths.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn modern_fixture_selects_macos_arm64_classpath_natives_on_osx() {
        let version = fixture_version("1.21.11");
        let selection = select_libraries(&version, &env_for("osx", "aarch64"), Path::new("libraries")).unwrap();
        let cp = file_names(&selection.classpath);

        // 1.19+ has no extraction scheme at all: natives are plain classpath artifacts.
        assert!(selection.natives.is_empty(), "modern versions extract nothing");
        // Every LWJGL module's macOS arm64 artifact is on the classpath — 8 modules plus Mojang's jtracy
        // profiler binding, the only non-LWJGL library with arm64 mac natives.
        let arm64: Vec<_> = cp.iter().filter(|n| n.contains("natives-macos-arm64")).collect();
        assert_eq!(arm64.len(), 9, "8 LWJGL modules + jtracy: {arm64:?}");
        for module in ["lwjgl-3.3.3", "lwjgl-glfw-3.3.3", "lwjgl-opengl-3.3.3", "lwjgl-openal-3.3.3", "lwjgl-stb-3.3.3", "lwjgl-jemalloc-3.3.3", "lwjgl-tinyfd-3.3.3", "lwjgl-freetype-3.3.3", "jtracy-1.0.37"] {
            assert!(cp.iter().any(|n| n == &format!("{module}-natives-macos-arm64.jar")), "missing {module} natives-macos-arm64");
        }
        // … alongside the x64 macOS jars, which Mojang ships under the same osx-only rule and which are
        // harmless because LWJGL 3.3.x loads dylibs arch-aware from inside the jar.
        assert_eq!(cp.iter().filter(|n| n.ends_with("-natives-macos.jar")).count(), 8, "the x64 macOS jars ride along");
        assert!(cp.iter().any(|n| n == "lwjgl-freetype-3.3.3-natives-macos-patch.jar"), "the freetype mac patch artifact is selected too");
        // … but never another OS's or arch's natives.
        for banned in ["natives-windows", "natives-linux"] {
            assert!(!cp.iter().any(|n| n.contains(banned)), "{banned} must never be selected on macOS");
        }
        // macOS-only companions and the arch-matched netty transport.
        assert!(cp.iter().any(|n| n == "java-objc-bridge-1.1.jar"), "the objc bridge is part of the macOS classpath");
        assert!(cp.iter().any(|n| n == "netty-transport-native-kqueue-4.2.7.Final-osx-aarch_64.jar"));
        assert!(!cp.iter().any(|n| n.contains("linux-aarch_64") || n.contains("linux-x86_64")), "linux natives never selected");
        // (netty-transport-classes-epoll IS present — it is pure Java shipped everywhere; the linux-native
        // epoll jars are what must stay out.)
        // Every artifact resolves inside the libraries tree.
        assert!(selection.downloads.iter().all(|d| d.path.starts_with("libraries")), "no maven path escapes");
    }

    #[test]
    fn modern_fixture_selects_windows_natives_on_windows() {
        let version = fixture_version("1.21.11");
        let selection = select_libraries(&version, &env_for("windows", "x86_64"), Path::new("libraries")).unwrap();
        let cp = file_names(&selection.classpath);
        assert!(cp.iter().any(|n| n.contains("natives-windows.jar")), "x64 windows natives selected");
        assert!(!cp.iter().any(|n| n.contains("natives-macos")), "no macOS natives on Windows");
        assert!(!cp.iter().any(|n| n.contains("java-objc-bridge")), "the objc bridge is osx-only");
    }

    #[test]
    fn modern_fixture_emits_start_on_first_thread_only_on_osx() {
        let version = fixture_version("1.21.11");
        let args = version.arguments.as_ref().unwrap();
        let empty: HashMap<&str, String> = HashMap::new();

        let osx_jvm = eval_args(&args.jvm, &env_for("osx", "aarch64"), &empty);
        assert!(osx_jvm.iter().any(|a| a == "-XstartOnFirstThread"), "GLFW on macOS cannot start without it: {osx_jvm:?}");
        assert!(!osx_jvm.iter().any(|a| a.contains("MojangTricksIntelDriversForPerformance")), "Windows driver workaround never applies");
        assert!(!osx_jvm.iter().any(|a| a.contains("UseBASE64Intrinsics")), "the x86-only bundle never applies to arm64");

        let windows_jvm = eval_args(&args.jvm, &env_for("windows", "x86_64"), &empty);
        assert!(!windows_jvm.iter().any(|a| a == "-XstartOnFirstThread"), "first-thread is osx-only");
        assert!(windows_jvm.iter().any(|a| a.contains("MojangTricksIntelDriversForPerformance")), "Windows keeps its heapdump workaround");

        // The `-Xss1M`/BASE64 bundle gates on 32-bit x86 only — real arch coverage for the x86 rule.
        let x86_jvm = eval_args(&args.jvm, &env_for("windows", "x86"), &empty);
        assert!(x86_jvm.iter().any(|a| a == "-Xss1M"));
        assert!(x86_jvm.iter().any(|a| a.contains("UseBASE64Intrinsics")));
    }

    #[test]
    fn legacy_fixture_picks_osx_extraction_classifiers() {
        let version = fixture_version("1.18.2");
        let selection = select_libraries(&version, &env_for("osx", "aarch64"), Path::new("libraries")).unwrap();
        let jars = file_names(&selection.natives.iter().map(|n| n.path.clone()).collect::<Vec<_>>());

        // 1.13–1.18 use the extraction scheme. On osx the classifier *keys* are all `osx`, but the values
        // Mojang chose differ per library: `natives-macos` for LWJGL, `natives-osx` for the objc bridge.
        assert_eq!(jars.len(), 8, "7 LWJGL modules + the objc bridge: {jars:?}");
        assert_eq!(jars.iter().filter(|n| n.ends_with("-natives-macos.jar")).count(), 7);
        assert!(jars.iter().any(|n| n == "java-objc-bridge-1.0.0-natives-osx.jar"));
        // The paired 3.2.2 entries carry `[allow, disallow osx]` rules: they must be completely absent.
        assert!(!jars.iter().any(|n| n.contains("3.2.2")), "the non-osx LWJGL line is excluded");
        // The objc bridge's own extraction exclude survives into the plan.
        let bridge = selection.natives.iter().find(|n| n.path.to_string_lossy().contains("java-objc-bridge")).unwrap();
        assert_eq!(bridge.exclude, ["META-INF/"]);
        // The bridge also has a main artifact (the Java side) which stays on the classpath; LWJGL's macOS
        // fork line 3.2.1 is there and 3.2.2 is not.
        let cp = file_names(&selection.classpath);
        assert!(cp.iter().any(|n| n == "java-objc-bridge-1.0.0.jar"));
        assert!(cp.iter().any(|n| n == "lwjgl-3.2.1.jar"));
        assert!(!cp.iter().any(|n| n.contains("3.2.2")));
    }

    #[test]
    fn legacy_fixture_picks_windows_extraction_classifiers_on_windows() {
        let version = fixture_version("1.18.2");
        let selection = select_libraries(&version, &env_for("windows", "x86_64"), Path::new("libraries")).unwrap();
        let jars = file_names(&selection.natives.iter().map(|n| n.path.clone()).collect::<Vec<_>>());
        assert!(jars.iter().all(|n| n.ends_with("-natives-windows.jar")), "windows classifiers only: {jars:?}");
        assert!(jars.iter().any(|n| n == "lwjgl-3.2.2-natives-windows.jar"));
        assert!(!jars.iter().any(|n| n.contains("natives-osx") || n.contains("natives-macos")));
    }

    #[test]
    fn legacy_fixture_still_emits_start_on_first_thread_on_osx() {
        let version = fixture_version("1.18.2");
        let args = version.arguments.as_ref().unwrap();
        let empty: HashMap<&str, String> = HashMap::new();
        let osx_jvm = eval_args(&args.jvm, &env_for("osx", "aarch64"), &empty);
        assert!(osx_jvm.iter().any(|a| a == "-XstartOnFirstThread"), "present since the arguments format exists");
        // The `-Dos.name=Windows 10` spoof is os=windows+version^10. scoped: absent on a 26.x Mac.
        assert!(!osx_jvm.iter().any(|a| a.contains("os.name=Windows 10")));
        let windows_jvm = eval_args(&args.jvm, &env_for("windows", "x86_64"), &empty);
        assert!(windows_jvm.iter().any(|a| a.contains("os.name=Windows 10")), "the Windows 10 spoof survives on Windows 10/11");
    }

    /// The legacy extraction layout on disk: dylibs land in the instance's natives dir mirroring jar paths,
    /// excludes are honored, and re-running with a matching plan key is a no-op.
    #[test]
    fn legacy_natives_extract_into_the_natives_dir() {
        let root = std::env::temp_dir().join(format!("ferro-natives-extract-{}", uuid::Uuid::new_v4().simple()));
        let paths = Paths { root: root.clone() };
        let instance = crate::instance::create(
            &paths,
            crate::instance::InstanceConfig {
                name: "natives".into(),
                minecraft: "1.18.2".into(),
                loader: crate::instance::Loader::Vanilla,
                java: crate::instance::JavaSettings::default(),
                window: None,
                modpack: None,
                group: None,
                created: 0,
            },
        )
        .unwrap();

        // A jar shaped like a real legacy natives jar: root-level dylibs plus META-INF.
        let jar_path = root.join("lwjgl-3.2.1-natives-macos.jar");
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&jar_path).unwrap());
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("liblwjgl.dylib", opts).unwrap();
            std::io::Write::write_all(&mut zip, b"dylib-bytes").unwrap();
            zip.start_file("libglfw.dylib", opts).unwrap();
            std::io::Write::write_all(&mut zip, b"glfw-bytes").unwrap();
            zip.start_file("META-INF/MANIFEST.MF", opts).unwrap();
            std::io::Write::write_all(&mut zip, b"manifest").unwrap();
            zip.start_file("osx/libnested.dylib", opts).unwrap();
            std::io::Write::write_all(&mut zip, b"nested").unwrap();
            zip.finish().unwrap();
        }

        let plan = LaunchPlan {
            key: plan_key(&instance),
            java: PathBuf::from("java"),
            java_major: 17,
            main_class: "net.minecraft.client.main.Main".into(),
            jvm_args: vec![],
            game_args: vec![],
            quick_play_multiplayer: false,
            natives: vec![NativeJar { path: jar_path, exclude: vec!["META-INF/".into()] }],
            check: vec![],
        };
        extract_natives(&plan, &instance).unwrap();
        let dir = instance.natives_dir();
        assert_eq!(std::fs::read(dir.join("liblwjgl.dylib")).unwrap(), b"dylib-bytes", "dylibs land flat at the natives root");
        assert_eq!(std::fs::read(dir.join("osx").join("libnested.dylib")).unwrap(), b"nested", "jar directory structure is mirrored");
        assert!(!dir.join("META-INF").exists(), "excludes are honored");
        assert!(dir.join(".ferro-plan").exists(), "the extraction marker is written");

        // A second extraction for the same plan is a no-op: delete a file and confirm it stays deleted.
        std::fs::remove_file(dir.join("liblwjgl.dylib")).unwrap();
        extract_natives(&plan, &instance).unwrap();
        assert!(!dir.join("liblwjgl.dylib").exists(), "the marker suppresses re-extraction");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Stream-2 real-network acceptance: assemble and validate an actual 1.21.x launch plan against Mojang's
    /// live metadata and CDN in a persistent scratch root (kept across runs so re-runs are seconds instead of
    /// a full ~1 GB re-download; delete it manually to redo from scratch). The java binary is a stub shell
    /// script — the runtime is stream 3's domain — but metadata, rules, natives, downloads, classpath and
    /// process spawning are all real. Run explicitly:
    ///
    /// `cargo test -p ferro-core launch::tests::real_network_macos_launch_plan -- --ignored --nocapture`
    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "downloads the real 1.21.11 game files (~1 GB first run); run explicitly"]
    async fn real_network_macos_launch_plan() {
        let root = std::env::temp_dir().join("ferro-stream2-launch-it");
        std::fs::create_dir_all(&root).unwrap();
        let paths = Paths { root: root.clone() };
        let instance = crate::instance::create(
            &paths,
            crate::instance::InstanceConfig {
                name: format!("it-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
                minecraft: "1.21.11".into(),
                loader: crate::instance::Loader::Vanilla,
                java: crate::instance::JavaSettings::default(),
                window: None,
                modpack: None,
                group: None,
                created: 0,
            },
        )
        .unwrap();

        // The java stand-in records its argv, one argument per line, then exits like a fast-quitting game.
        let out_file = instance.dir.join("argv.txt");
        let java_stub = instance.dir.join("java");
        std::fs::write(
            &java_stub,
            format!("#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > '{}'\nexit 0\n", out_file.display()),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&java_stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut instance = instance;
        instance.config.java.path = Some(java_stub.clone());

        let progress: ProgressFn = std::sync::Arc::new(|what, done, total| {
            if done == total && total > 1 {
                eprintln!("[it] {what}: done");
            }
        });
        let auth = LaunchAuth { name: "ItPlayer".into(), uuid: "0".repeat(32), access_token: String::new(), user_type: "offline" };
        let launched = launch(&crate::download::client(), &paths, &instance, &auth, None, Verify::Size, &progress).await.unwrap();
        let mut child = launched.child;
        let status = child.wait().unwrap();
        assert!(status.success());

        // The plan on disk is the authoritative artifact: validate it, then the substituted argv.
        let plan: LaunchPlan = crate::meta::read_json(&instance.plan_path()).unwrap();
        assert_eq!(plan.java_major, 21, "1.21.x needs Java 21");
        assert!(plan.natives.is_empty(), "1.21.x extracts no natives");
        assert!(plan.check.iter().all(is_present), "every file the plan depends on is really on disk");
        assert!(plan.jvm_args.iter().any(|a| a == "-XstartOnFirstThread"));
        let cp_pos = plan.jvm_args.iter().position(|a| a == "-cp").expect("a classpath argument pair");
        let cp = &plan.jvm_args[cp_pos + 1];
        assert!(cp.contains(':') , "posix classpath separator");
        assert!(!cp.contains(';'), "no windows separator in the classpath");
        let entries: Vec<&str> = cp.split(':').collect();
        assert!(entries.len() > 50, "a real 1.21.x classpath is long: {}", entries.len());
        assert!(entries.iter().all(|e| Path::new(e).is_file()), "every classpath entry exists on disk");
        assert!(entries.iter().any(|e| e.ends_with("lwjgl-glfw-3.3.3-natives-macos-arm64.jar")), "arm64 glfw natives on the classpath: {}", cp);
        assert!(!entries.iter().any(|e| e.contains("natives-windows") || e.contains("natives-linux")));
        assert!(entries.iter().any(|e| e.ends_with("versions/1.21.11/1.21.11.jar")), "the client jar is on the classpath");
        assert_eq!(plan.main_class, "net.minecraft.client.main.Main");

        let argv: Vec<String> = std::fs::read_to_string(&out_file).unwrap().lines().map(str::to_string).collect();
        eprintln!("[it] assembled command line ({} args):", argv.len());
        eprintln!("[it]   java {}", argv.join(" "));
        assert!(argv.iter().any(|a| a == "-XstartOnFirstThread"), "the stub received the GLFW flag");
        assert!(!argv.iter().any(|a| a.contains("${")), "no placeholder survived substitution: {argv:?}");
        assert!(argv.iter().any(|a| a == "net.minecraft.client.main.Main"));
        assert!(argv.iter().any(|a| a == "--accessToken"), "game arguments substituted too");
        eprintln!("[it] PASS — plan fast_path={}, prepare={} ms", launched.timings.fast_path, launched.timings.prepare_ms);
    }
}
