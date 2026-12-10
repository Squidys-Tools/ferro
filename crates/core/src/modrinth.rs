//! Modrinth API v2 client (https://docs.modrinth.com/api/). Read-only, no auth needed.

use std::collections::HashMap;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;

const API: &str = "https://api.modrinth.com/v2";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResults {
    pub hits: Vec<SearchHit>,
    pub offset: u32,
    pub limit: u32,
    pub total_hits: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub project_id: String,
    pub slug: String,
    pub title: String,
    pub description: String,
    pub author: String,
    pub downloads: u64,
    pub project_type: String,
    pub icon_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub project_type: String,
    pub icon_url: Option<String>,
    /// Project page on the source's website. Filled for CurseForge, which has no canonical URL scheme by slug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub website: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Version {
    pub id: String,
    pub project_id: String,
    pub name: String,
    pub version_number: String,
    pub version_type: String,
    #[serde(default)]
    pub game_versions: Vec<String>,
    #[serde(default)]
    pub loaders: Vec<String>,
    pub files: Vec<VersionFile>,
    #[serde(default)]
    pub dependencies: Vec<Dependency>,
    #[serde(default)]
    pub date_published: String,
}

impl Version {
    pub fn primary_file(&self) -> Option<&VersionFile> {
        self.files.iter().find(|f| f.primary).or(self.files.first())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionFile {
    /// Empty when the file can't be downloaded automatically (a CurseForge project that disallows third-party
    /// distribution); the user downloads it in a browser instead.
    pub url: String,
    pub filename: String,
    pub primary: bool,
    pub size: u64,
    /// `sha1` is empty when the source publishes none (some CurseForge files); it is computed after download.
    pub hashes: Hashes,
    /// CurseForge's MurmurHash2 fingerprint (whitespace-stripped), used to recognise a manually downloaded file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hashes {
    pub sha1: String,
    pub sha512: Option<String>,
    /// CurseForge publishes MD5 (and not always SHA-1); used to verify files it won't let us download.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub md5: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Dependency {
    pub version_id: Option<String>,
    pub project_id: Option<String>,
    pub dependency_type: DependencyType,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DependencyType {
    Required,
    Optional,
    Incompatible,
    Embedded,
}

pub struct Modrinth<'a> {
    pub http: &'a reqwest::Client,
}

/// Search filters. `None` means "don't filter on this".
pub struct SearchFilter<'a> {
    pub project_type: &'a str,
    pub game_version: Option<&'a str>,
    /// Any of these categories (loaders are categories in Modrinth's search index).
    pub loaders: &'a [&'a str],
}

impl Modrinth<'_> {
    async fn get<T: serde::de::DeserializeOwned>(&self, url: &str, query: &[(&str, String)]) -> Result<T> {
        crate::download::get_json_query(self.http, url, query).await.with_context(|| format!("Modrinth {}", crate::download::redacted_url(url)))
    }

    pub async fn search(&self, query: &str, filter: &SearchFilter<'_>, offset: u32, limit: u32) -> Result<SearchResults> {
        let mut facets = vec![vec![format!("project_type:{}", filter.project_type)]];
        if let Some(v) = filter.game_version {
            facets.push(vec![format!("versions:{v}")]);
        }
        if !filter.loaders.is_empty() {
            facets.push(filter.loaders.iter().map(|l| format!("categories:{l}")).collect());
        }
        let index = if query.trim().is_empty() { "downloads" } else { "relevance" };
        self.get(
            &format!("{API}/search"),
            &[
                ("query", query.to_string()),
                ("facets", serde_json::to_string(&facets)?),
                ("index", index.to_string()),
                ("offset", offset.to_string()),
                ("limit", limit.to_string()),
            ],
        )
        .await
    }

    pub async fn project(&self, id_or_slug: &str) -> Result<Project> {
        self.get(&format!("{API}/project/{id_or_slug}"), &[]).await
    }

    pub async fn projects(&self, ids: &[String]) -> Result<Vec<Project>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        self.get(&format!("{API}/projects"), &[("ids", serde_json::to_string(ids)?)]).await
    }

    pub async fn version(&self, id: &str) -> Result<Version> {
        self.get(&format!("{API}/version/{id}"), &[]).await
    }

    /// Versions of a project, newest first. Empty filters are not sent.
    pub async fn project_versions(&self, project: &str, loaders: &[&str], game_versions: &[&str]) -> Result<Vec<Version>> {
        let mut query = Vec::new();
        if !loaders.is_empty() {
            query.push(("loaders", serde_json::to_string(loaders)?));
        }
        if !game_versions.is_empty() {
            query.push(("game_versions", serde_json::to_string(game_versions)?));
        }
        self.get(&format!("{API}/project/{project}/version"), &query).await
    }

    /// Identifies files by SHA-1: hash → the version the file belongs to.
    pub async fn versions_by_hash(&self, hashes: &[String]) -> Result<HashMap<String, Version>> {
        if hashes.is_empty() {
            return Ok(HashMap::new());
        }
        let body = json!({ "hashes": hashes, "algorithm": "sha1" });
        crate::download::post_json(self.http, &format!("{API}/version_files"), &body).await
    }

    /// For each file hash, the newest version compatible with `loaders` and `game_versions`.
    pub async fn latest_by_hash(&self, hashes: &[String], loaders: &[&str], game_versions: &[&str]) -> Result<HashMap<String, Version>> {
        if hashes.is_empty() {
            return Ok(HashMap::new());
        }
        let mut body = json!({ "hashes": hashes, "algorithm": "sha1", "game_versions": game_versions });
        if !loaders.is_empty() {
            body["loaders"] = json!(loaders);
        }
        crate::download::post_json(self.http, &format!("{API}/version_files/update"), &body).await
    }
}

/// The version to install when none is pinned: the newest release, else the newest of any type.
pub fn pick_version(versions: &[Version]) -> Option<&Version> {
    versions.iter().find(|v| v.version_type == "release").or(versions.first())
}
