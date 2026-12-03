use std::path::PathBuf;

use anyhow::{Context, Result};

/// On-disk layout. Libraries, assets, client jars and Java runtimes are shared by every instance.
#[derive(Clone, Debug)]
pub struct Paths {
    pub root: PathBuf,
}

impl Paths {
    /// Explicit root, then `FERRO_HOME`, then portable mode (`portable.txt` next to the exe), then `%APPDATA%\ferro`.
    /// The root is made absolute because the game runs with its own working directory.
    pub fn resolve(root: Option<PathBuf>) -> Result<Self> {
        if let Some(root) = root.or_else(|| std::env::var_os("FERRO_HOME").map(PathBuf::from)) {
            return Ok(Self { root: std::path::absolute(&root).with_context(|| format!("resolving {}", root.display()))? });
        }
        if let Some(dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(PathBuf::from))
            && dir.join("portable.txt").exists() {
                return Ok(Self { root: dir.join("data") });
            }
        let appdata = std::env::var_os("APPDATA").context("APPDATA is not set")?;
        Ok(Self { root: PathBuf::from(appdata).join("ferro") })
    }

    pub fn meta(&self) -> PathBuf {
        self.root.join("meta")
    }
    pub fn libraries(&self) -> PathBuf {
        self.root.join("libraries")
    }
    pub fn assets(&self) -> PathBuf {
        self.root.join("assets")
    }
    pub fn client_jar(&self, version: &str) -> PathBuf {
        self.root.join("versions").join(version).join(format!("{version}.jar"))
    }
    pub fn runtimes(&self) -> PathBuf {
        self.root.join("runtimes")
    }
    pub fn instances(&self) -> PathBuf {
        self.root.join("instances")
    }
    pub fn accounts(&self) -> PathBuf {
        self.root.join("accounts.dat")
    }
    pub fn config(&self) -> PathBuf {
        self.root.join("config.toml")
    }
}
