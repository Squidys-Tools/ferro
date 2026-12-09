//! Where content comes from. Ids decide the source: `cf:<id>` is CurseForge, anything else is Modrinth. CurseForge
//! is optional (a build without an API key simply doesn't have it); everything else keeps working without it.

use anyhow::{Result, anyhow};

use crate::blocked::Watch;
use crate::curseforge::{self, CurseForge, is_curseforge, numeric_id};
use crate::modrinth::{Modrinth, Project, Version};

/// Shown wherever CurseForge would be needed in a build that has no key.
pub const CURSEFORGE_UNAVAILABLE: &str = "CurseForge isn't available in this build of ferro (it was built without a CurseForge API key). Set FERRO_CURSEFORGE_API_KEY or `curseforge_api_key` in config.toml to use your own.";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    #[default]
    Modrinth,
    Curseforge,
}

impl Source {
    pub fn of(id: &str) -> Self {
        if is_curseforge(id) { Source::Curseforge } else { Source::Modrinth }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Source::Modrinth => "modrinth",
            Source::Curseforge => "curseforge",
        }
    }
}

pub struct Sources<'a> {
    pub http: &'a reqwest::Client,
    pub cf: Option<&'a CurseForge>,
    /// How to wait for files CurseForge won't let us download.
    pub watch: &'a Watch,
}

impl<'a> Sources<'a> {
    pub fn modrinth(&self) -> Modrinth<'a> {
        Modrinth { http: self.http }
    }

    pub fn curseforge(&self) -> Result<&'a CurseForge> {
        self.cf.ok_or_else(|| anyhow!(CURSEFORGE_UNAVAILABLE))
    }

    pub async fn project(&self, id: &str) -> Result<Project> {
        if is_curseforge(id) {
            Ok(self.curseforge()?.get_mod(numeric_id(id)?).await?.to_project())
        } else {
            self.modrinth().project(id).await
        }
    }

    pub async fn version(&self, id: &str) -> Result<Version> {
        if is_curseforge(id) {
            Ok(self.curseforge()?.file(numeric_id(id)?).await?.to_version())
        } else {
            self.modrinth().version(id).await
        }
    }

    /// Versions of a project, newest first, limited to `loaders` (empty = any) and `game_version`.
    pub async fn versions(&self, project: &str, loaders: &[&str], game_version: Option<&str>) -> Result<Vec<Version>> {
        if is_curseforge(project) {
            // CurseForge filters by one loader; with several (Quilt also runs Fabric mods) filter locally instead.
            let api_loader = if loaders.len() == 1 { curseforge::loader_type(loaders[0]).map(|_| loaders[0]) } else { None };
            let files = self.curseforge()?.mod_files(numeric_id(project)?, game_version, api_loader).await?;
            Ok(files.iter().map(|f| f.to_version()).filter(|v| curseforge::compatible(v, loaders, game_version)).collect())
        } else {
            let games: Vec<&str> = game_version.into_iter().collect();
            self.modrinth().project_versions(project, loaders, &games).await
        }
    }
}
