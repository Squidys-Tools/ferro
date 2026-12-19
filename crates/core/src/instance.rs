use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::paths::Paths;

const CONFIG_FILE: &str = "instance.toml";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InstanceConfig {
    pub name: String,
    pub minecraft: String,
    #[serde(default)]
    pub loader: Loader,
    #[serde(default)]
    pub java: JavaSettings,
    #[serde(default)]
    pub window: Option<Resolution>,
    /// Set when the instance was created from a modpack.
    #[serde(default)]
    pub modpack: Option<ModpackInfo>,
    /// Optional user-chosen group on the Instances page.
    #[serde(default)]
    pub group: Option<String>,
    /// Unix seconds when the instance was created; 0 for instances from before this was recorded.
    #[serde(default)]
    pub created: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModpackInfo {
    pub name: String,
    pub version: String,
    /// Modrinth project and version, when installed from Modrinth rather than a local `.mrpack`.
    pub project_id: Option<String>,
    pub version_id: Option<String>,
    #[serde(default)]
    pub icon_url: Option<String>,
    /// Instance-relative paths the pack actually placed; older instances without this only own files that still match the old pack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_paths: Option<Vec<String>>,
}

const STATS_FILE: &str = "stats.json";

/// Play history, kept apart from `instance.toml` so recording a session never rewrites the user's settings.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PlayStats {
    /// Unix seconds of the last launch; 0 = never played.
    pub last_played: u64,
    pub play_seconds: u64,
    pub sessions: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Loader {
    #[default]
    Vanilla,
    Fabric { version: String },
    Quilt { version: String },
    NeoForge { version: String },
    Forge { version: String },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LoaderKind {
    Fabric,
    Quilt,
    NeoForge,
    Forge,
}

impl LoaderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LoaderKind::Fabric => "fabric",
            LoaderKind::Quilt => "quilt",
            LoaderKind::NeoForge => "neoforge",
            LoaderKind::Forge => "forge",
        }
    }

    pub fn with_version(self, version: String) -> Loader {
        match self {
            LoaderKind::Fabric => Loader::Fabric { version },
            LoaderKind::Quilt => Loader::Quilt { version },
            LoaderKind::NeoForge => Loader::NeoForge { version },
            LoaderKind::Forge => Loader::Forge { version },
        }
    }
}

impl Loader {
    pub fn kind_and_version(&self) -> Option<(LoaderKind, &str)> {
        match self {
            Loader::Vanilla => None,
            Loader::Fabric { version } => Some((LoaderKind::Fabric, version)),
            Loader::Quilt { version } => Some((LoaderKind::Quilt, version)),
            Loader::NeoForge { version } => Some((LoaderKind::NeoForge, version)),
            Loader::Forge { version } => Some((LoaderKind::Forge, version)),
        }
    }
}

/// A version that can be used as one literal path or URL component.
pub(crate) fn version_component(kind: &str, value: &str) -> Result<()> {
    const MAX_LEN: usize = 128;
    let stem = value.split('.').next().unwrap_or(value).trim_end_matches(' ').to_ascii_uppercase();
    let reserved_device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].into_iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|suffix| suffix.len() == 1 && suffix.bytes().all(|b| b.is_ascii_digit() && b != b'0'))
        });
    let safe = !value.is_empty()
        && value.len() <= MAX_LEN
        && value.trim() == value
        && !value.starts_with('.')
        && !value.ends_with('.')
        && !value.contains("..")
        && !reserved_device
        && value.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '+' | '-'));
    if !safe {
        bail!("unsafe {kind} version `{value}`");
    }
    Ok(())
}

pub(crate) fn validate_versions(config: &InstanceConfig) -> Result<()> {
    version_component("Minecraft", &config.minecraft)?;
    if let Some((kind, version)) = config.loader.kind_and_version() {
        version_component(kind.as_str(), version)?;
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct JavaSettings {
    /// Use this java executable instead of the Mojang runtime the version asks for.
    pub path: Option<PathBuf>,
    pub memory_min_mb: u32,
    pub memory_max_mb: u32,
    pub extra_args: Vec<String>,
    /// Experimental: dynamic class-data sharing archive per instance (Java 19+). Off by default because creating the
    /// archive at exit has been seen to hang the JVM with Mojang's Java 25 runtime.
    pub class_data_sharing: bool,
}

impl Default for JavaSettings {
    fn default() -> Self {
        Self { path: None, memory_min_mb: 512, memory_max_mb: 4096, extra_args: vec![], class_data_sharing: false }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Resolution {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct Instance {
    /// Directory name under `instances/`; stable even if the display name changes.
    pub id: String,
    pub dir: PathBuf,
    pub config: InstanceConfig,
}

const RUNNING_FILE: &str = "game-running.json";

#[derive(Debug, Serialize, Deserialize)]
struct RunningGame {
    pid: u32,
    creation_time: u64,
}

/// Records which process a launch started. The creation time keeps the record from matching a reused pid later.
pub fn note_launch(instance: &Instance, pid: u32) -> Result<()> {
    let Some(creation_time) = crate::sys::process_creation_time(pid) else { return Ok(()) };
    crate::meta::write_json(&instance.dir.join(RUNNING_FILE), &RunningGame { pid, creation_time })
}

/// Whether the process recorded by `note_launch` is still the same live process.
pub fn game_is_running(instance: &Instance) -> bool {
    let Ok(running) = crate::meta::read_json::<RunningGame>(&instance.dir.join(RUNNING_FILE)) else { return false };
    crate::sys::process_creation_time(running.pid) == Some(running.creation_time)
}

impl Instance {
    pub fn game_dir(&self) -> PathBuf {
        self.dir.join("minecraft")
    }
    pub fn plan_path(&self) -> PathBuf {
        self.dir.join("launch-plan.json")
    }
    pub fn natives_dir(&self) -> PathBuf {
        self.dir.join("natives")
    }
    pub fn cache_dir(&self) -> PathBuf {
        self.dir.join("cache")
    }
    pub fn log_path(&self) -> PathBuf {
        self.dir.join("logs").join("game-output.log")
    }

    pub fn load(dir: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(dir.join(CONFIG_FILE))?;
        let config: InstanceConfig = toml::from_str(&text).with_context(|| format!("parsing {}", dir.join(CONFIG_FILE).display()))?;
        validate_versions(&config).with_context(|| format!("unsafe versions in {}", dir.join(CONFIG_FILE).display()))?;
        let id = dir.file_name().and_then(|n| n.to_str()).context("instance dir name")?.to_string();
        Ok(Self { id, dir: dir.to_path_buf(), config })
    }

    pub fn save(&self) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        // Replace by rename so a crash mid-write never leaves an unreadable `instance.toml` that hides the instance.
        // Each save gets its own temp file so two writers can't publish each other's half-written file.
        let text = toml::to_string_pretty(&self.config)?;
        crate::fs::write_atomic(&self.dir.join(CONFIG_FILE), text.as_bytes())?;
        Ok(())
    }

    /// Missing or unreadable stats count as never played.
    pub fn stats(&self) -> PlayStats {
        std::fs::read(self.dir.join(STATS_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn update_stats(&self, edit: impl FnOnce(&mut PlayStats)) -> Result<PlayStats> {
        let mut stats = self.stats();
        edit(&mut stats);
        let bytes = serde_json::to_vec(&stats)?;
        crate::fs::write_atomic(&self.dir.join(STATS_FILE), &bytes)?;
        Ok(stats)
    }
}

pub fn list(paths: &Paths) -> Result<Vec<Instance>> {
    let Ok(entries) = std::fs::read_dir(paths.instances()) else { return Ok(vec![]) };
    let mut out: Vec<Instance> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.path().join(CONFIG_FILE).exists())
        .filter_map(|e| Instance::load(&e.path()).ok())
        .collect();
    out.sort_by_key(|a| a.config.name.to_lowercase());
    Ok(out)
}

pub fn find(paths: &Paths, id_or_name: &str) -> Result<Instance> {
    let all = list(paths)?;
    all.iter()
        .find(|i| i.id == id_or_name)
        .or_else(|| all.iter().find(|i| i.config.name.eq_ignore_ascii_case(id_or_name)))
        .cloned()
        .with_context(|| format!("no instance named `{id_or_name}`"))
}

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()
}

pub fn create(paths: &Paths, config: InstanceConfig) -> Result<Instance> {
    create_with_id_fallback(paths, config, None)
}

fn import_slug_unusable(slug: &str) -> bool {
    slug.is_empty() || slug.chars().all(|c| c.is_ascii_digit())
}

/// Creates an instance, using `fallback` only to derive the directory name when the display name has no usable
/// letters or digits. The display name itself is never rewritten.
pub(crate) fn create_with_id_fallback(paths: &Paths, mut config: InstanceConfig, fallback: Option<&str>) -> Result<Instance> {
    validate_versions(&config)?;
    if config.created == 0 {
        config.created = unix_now();
    }
    let mut base = slug(&config.name);
    if fallback.is_some() && import_slug_unusable(&base)
        && let Some(fallback) = fallback {
            base = slug(fallback);
        }
    let numbered_import_fallback = fallback.is_some() && import_slug_unusable(&base);
    if numbered_import_fallback {
        base = "imported".into();
    }
    if base.is_empty() {
        bail!("instance name must contain a letter or digit");
    }
    let root = paths.instances();
    let id = if numbered_import_fallback {
        (1..)
            .map(|n| format!("{base}-{n}"))
            .find(|id| !root.join(id).exists())
            .expect("unbounded")
    } else {
        (1..)
            .map(|n| if n == 1 { base.clone() } else { format!("{base}-{n}") })
            .find(|id| !root.join(id).exists())
            .expect("unbounded")
    };
    let instance = Instance { dir: root.join(&id), id, config };
    instance.save()?;
    std::fs::create_dir_all(instance.game_dir())?;
    Ok(instance)
}

fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if c.is_ascii() && !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trips_through_toml() {
        let config = InstanceConfig {
            name: "Fabric 26.3".into(),
            minecraft: "26.3".into(),
            loader: Loader::Fabric { version: "0.20.1".into() },
            java: JavaSettings::default(),
            window: None,
            modpack: None,
            group: None,
            created: 0,
        };
        let text = toml::to_string_pretty(&config).unwrap();
        assert!(text.contains("kind = \"fabric\""), "{text}");
        assert_eq!(toml::from_str::<InstanceConfig>(&text).unwrap(), config);
        assert_eq!(toml::from_str::<InstanceConfig>("name = \"a\"\nminecraft = \"1.21\"").unwrap().loader, Loader::Vanilla);
    }

    #[test]
    fn version_components_are_single_safe_components() {
        for good in [
            "1.21.1",
            "47.4.29",
            "11.15.1.2318-1.8.9",
            "21.1.268",
            "0.16.10+build.1",
            "1.14 Pre-Release 1",
            "1.14.2 Pre-Release 4",
            "3D Shareware v1.34",
        ] {
            assert!(version_component("test", good).is_ok(), "{good}");
        }
        let absurdly_long = "x".repeat(129);
        for bad in [
            "",
            " ",
            ".hidden",
            "trailing ",
            "trailing.",
            "..",
            "../x",
            "x..y",
            "x/y",
            "COM\u{00B9}",
            "LPT\u{00B2}",
            "LPT\u{00B3}",
            "1.21\u{2024}1",
            "caf\u{00E9}",
            r"x\y",
            "x:y",
            "x?y",
            "x;y",
            "${classpath}",
            "x\0y",
            "x\ny",
            "CON",
            "com1.txt",
            absurdly_long.as_str(),
            r"x\..\..\..\instances\seed\minecraft\seed",
        ] {
            assert!(version_component("test", bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn create_accepts_mojang_versions_with_spaces() {
        let root = std::env::temp_dir().join(format!("ferro-create-space-{}", uuid::Uuid::new_v4().simple()));
        let paths = Paths { root: root.clone() };
        for minecraft in ["1.14 Pre-Release 1", "3D Shareware v1.34"] {
            let config = InstanceConfig {
                name: format!("space {minecraft}"),
                minecraft: minecraft.into(),
                loader: Loader::Vanilla,
                java: JavaSettings::default(),
                window: None,
                modpack: None,
                group: None,
                created: 0,
            };
            let instance = create(&paths, config).unwrap();
            assert_eq!(instance.config.minecraft, minecraft);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn create_rejects_unsafe_loader_versions_before_writing() {
        let root = std::env::temp_dir().join(format!("ferro-create-{}", uuid::Uuid::new_v4().simple()));
        let paths = Paths { root: root.clone() };
        let config = InstanceConfig {
            name: "seed".into(),
            minecraft: "1.21.1".into(),
            loader: Loader::Forge { version: r"x\..\..\..\instances\seed\minecraft\seed".into() },
            java: JavaSettings::default(),
            window: None,
            modpack: None,
            group: None,
            created: 0,
        };
        let err = create(&paths, config).unwrap_err();
        assert!(err.to_string().contains("unsafe forge version"), "{err}");
        assert!(!root.join("instances").join("seed").exists());
    }

    #[test]
    fn load_rejects_unsafe_versions_in_instance_toml() {
        let dir = std::env::temp_dir().join(format!("ferro-load-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(CONFIG_FILE),
            r#"name = "seed"
minecraft = "1.21.1"

[loader]
kind = "forge"
version = 'x\..\..\..\instances\seed\minecraft\seed'
"#,
        )
        .unwrap();
        let err = Instance::load(&dir).unwrap_err();
        assert!(err.to_string().contains("unsafe versions"), "{err}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn play_stats_accumulate_and_default_when_missing() {
        let dir = std::env::temp_dir().join(format!("ferro-stats-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = InstanceConfig { name: "a".into(), minecraft: "1".into(), loader: Loader::Vanilla, java: JavaSettings::default(), window: None, modpack: None, group: None, created: 0 };
        let instance = Instance { id: "a".into(), dir: dir.clone(), config };
        assert_eq!(instance.stats(), PlayStats::default());
        instance.update_stats(|s| { s.sessions += 1; s.last_played = 10 }).unwrap();
        instance.update_stats(|s| s.play_seconds += 90).unwrap();
        assert_eq!(instance.stats(), PlayStats { last_played: 10, play_seconds: 90, sessions: 1 });
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn non_import_ids_keep_the_original_ascii_slugs() {
        let root = std::env::temp_dir().join(format!("ferro-unicode-slug-{}", uuid::Uuid::new_v4().simple()));
        let paths = Paths { root: root.clone() };
        let config = InstanceConfig {
            name: "Ünïcödé Wörld ✨".into(),
            minecraft: "1.21.1".into(),
            loader: Loader::Vanilla,
            java: JavaSettings::default(),
            window: None,
            modpack: None,
            group: None,
            created: 0,
        };
        let instance = create(&paths, config).unwrap();
        assert_eq!(instance.id, "ncd-wrld");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn import_fallback_slugs_prefer_the_folder_name_and_keep_single_letters() {
        let root = std::env::temp_dir().join(format!("ferro-import-slug-{}", uuid::Uuid::new_v4().simple()));
        let paths = Paths { root: root.clone() };
        let config = |name: &str| InstanceConfig {
            name: name.into(),
            minecraft: "1.21.1".into(),
            loader: Loader::Vanilla,
            java: JavaSettings::default(),
            window: None,
            modpack: None,
            group: None,
            created: 0,
        };
        let cyrillic = create_with_id_fallback(&paths, config("Сервер2"), Some("ModPack")).unwrap();
        assert_eq!(cyrillic.id, "modpack");
        let one_letter = create_with_id_fallback(&paths, config("X"), Some("OtherFolder")).unwrap();
        assert_eq!(one_letter.id, "x");
        let numeric = create_with_id_fallback(&paths, config("123"), Some("2024")).unwrap();
        assert_eq!(numeric.id, "imported-1");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Fabric 26.3 (perf)"), "fabric-26-3-perf");
        assert_eq!(slug("Ünïcödé Wörld ✨"), "ncd-wrld");
        assert_eq!(slug("Мой сервер"), "");
        assert_eq!(slug("  !!"), "");
    }
}
