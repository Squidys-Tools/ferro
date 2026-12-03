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
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModpackInfo {
    pub name: String,
    pub version: String,
    /// Modrinth project and version, when installed from Modrinth rather than a local `.mrpack`.
    pub project_id: Option<String>,
    pub version_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Loader {
    #[default]
    Vanilla,
    Fabric { version: String },
    Quilt { version: String },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LoaderKind {
    Fabric,
    Quilt,
}

impl LoaderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LoaderKind::Fabric => "fabric",
            LoaderKind::Quilt => "quilt",
        }
    }

    pub fn with_version(self, version: String) -> Loader {
        match self {
            LoaderKind::Fabric => Loader::Fabric { version },
            LoaderKind::Quilt => Loader::Quilt { version },
        }
    }
}

impl Loader {
    pub fn kind_and_version(&self) -> Option<(LoaderKind, &str)> {
        match self {
            Loader::Vanilla => None,
            Loader::Fabric { version } => Some((LoaderKind::Fabric, version)),
            Loader::Quilt { version } => Some((LoaderKind::Quilt, version)),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct JavaSettings {
    /// Use this `javaw.exe` instead of the Mojang runtime the version asks for.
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
        let config = toml::from_str(&text).with_context(|| format!("parsing {}", dir.join(CONFIG_FILE).display()))?;
        let id = dir.file_name().and_then(|n| n.to_str()).context("instance dir name")?.to_string();
        Ok(Self { id, dir: dir.to_path_buf(), config })
    }

    pub fn save(&self) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        std::fs::write(self.dir.join(CONFIG_FILE), toml::to_string_pretty(&self.config)?)?;
        Ok(())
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

pub fn create(paths: &Paths, config: InstanceConfig) -> Result<Instance> {
    let base = slug(&config.name);
    if base.is_empty() {
        bail!("instance name must contain a letter or digit");
    }
    let root = paths.instances();
    let id = (1..)
        .map(|n| if n == 1 { base.clone() } else { format!("{base}-{n}") })
        .find(|id| !root.join(id).exists())
        .expect("unbounded");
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
        } else if !out.ends_with('-') && !out.is_empty() {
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
        };
        let text = toml::to_string_pretty(&config).unwrap();
        assert!(text.contains("kind = \"fabric\""), "{text}");
        assert_eq!(toml::from_str::<InstanceConfig>(&text).unwrap(), config);
        assert_eq!(toml::from_str::<InstanceConfig>("name = \"a\"\nminecraft = \"1.21\"").unwrap().loader, Loader::Vanilla);
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Fabric 26.3 (perf)"), "fabric-26-3-perf");
        assert_eq!(slug("  !!"), "");
    }
}
