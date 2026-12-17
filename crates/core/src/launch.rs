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

    let mut env = Env::current();
    if cfg.window.is_some() {
        env.features.insert("has_custom_resolution");
    }

    let libraries = paths.libraries();
    let mut files = Vec::new();
    let mut classpath = Vec::new();
    let mut natives = Vec::new();
    for lib in version.libraries.iter().filter(|l| rules::allowed(&l.rules, &env)) {
        if let Some(classifier) = lib.natives.as_ref().and_then(|n| n.get("windows")) {
            let classifier = classifier.replace("${arch}", if cfg!(target_pointer_width = "64") { "64" } else { "32" });
            if let Some(art) = lib.downloads.as_ref().and_then(|d| d.classifiers.as_ref()).and_then(|c| c.get(&classifier)) {
                let rel = match &art.path {
                    Some(p) => {
                        meta::contained_path(p)?;
                        p.clone()
                    }
                    None => meta::maven_path(&format!("{}:{classifier}", lib.name))?,
                };
                let path = libraries.join(rel);
                files.push(Download { url: art.url.clone(), path: path.clone(), sha1: art.sha1.clone(), sha512: None, size: art.size, max_size: None });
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
            files.push(Download { url, path: path.clone(), sha1, sha512: None, size, max_size: None });
        }
        classpath.push(path);
    }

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

    let eval = |args: &[Arg]| -> Vec<String> {
        args.iter()
            .flat_map(|a| match a {
                Arg::Plain(s) => vec![s.clone()],
                Arg::Conditional { rules, value } if rules::allowed(rules, &env) => value.iter().cloned().collect(),
                Arg::Conditional { .. } => vec![],
            })
            .map(|a| substitute(&a, &vars))
            .collect()
    };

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
}
