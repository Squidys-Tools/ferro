//! CurseForge API v1 client (https://docs.curseforge.com/rest-api/).
//!
//! Projects and files are mapped onto the Modrinth shapes the rest of the launcher already speaks, with prefixed ids
//! (`cf:<modId>`, `cf:<fileId>`) so content, updates and modpacks can tell the sources apart without a second schema.
//! A file whose author disallows third-party distribution has no download URL; it maps to an empty `url` and is
//! fetched by the user in a browser (see `blocked`).
//!
//! The API needs an organisation key. It is compiled in from `CURSEFORGE_API_KEY` and can be overridden by
//! `FERRO_CURSEFORGE_API_KEY` or `curseforge_api_key` in `config.toml`. It is only ever sent as the `x-api-key`
//! header, over https, to CurseForge's own hosts; the client refuses to follow redirects anywhere else.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::modrinth::{Dependency, DependencyType, Hashes, Project, SearchHit, SearchResults, Version, VersionFile};

const API: &str = "https://api.curseforge.com";
/// Minecraft's game id on CurseForge.
pub const GAME_ID: u32 = 432;
pub const PREFIX: &str = "cf:";
/// The search API refuses `index + pageSize` above this.
const SEARCH_WINDOW: u32 = 10_000;
const PAGE: u32 = 50;
/// Upper bound on files fetched for one project (some have thousands of unfiltered files).
const MAX_FILES: u32 = 1_000;
/// Environment override for the compiled-in key.
pub const KEY_ENV: &str = "FERRO_CURSEFORGE_API_KEY";

/// CurseForge class ids for the kinds of content the launcher handles.
pub mod class {
    pub const MOD: u32 = 6;
    pub const RESOURCE_PACK: u32 = 12;
    pub const MODPACK: u32 = 4471;
    pub const SHADER: u32 = 6552;
}

/// The key built into this binary (`CURSEFORGE_API_KEY` at compile time), if any.
pub(crate) fn compiled_key() -> Option<&'static str> {
    option_env!("CURSEFORGE_API_KEY").map(str::trim).filter(|k| !k.is_empty())
}

/// The effective key: `FERRO_CURSEFORGE_API_KEY`, then `config.toml`, then the compiled-in one. Blank values are
/// ignored so an empty Actions secret builds a launcher that simply has no CurseForge.
pub fn resolve_key(config: Option<&str>) -> Option<String> {
    let env = std::env::var(KEY_ENV).ok();
    [env.as_deref(), config, compiled_key()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|k| !k.is_empty())
        .map(str::to_string)
}

pub fn is_curseforge(id: &str) -> bool {
    id.starts_with(PREFIX)
}

/// The numeric id behind `cf:<id>`.
pub fn numeric_id(id: &str) -> Result<u32> {
    id.strip_prefix(PREFIX)
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| anyhow!("`{id}` is not a CurseForge id"))
}

pub fn prefixed(id: u32) -> String {
    format!("{PREFIX}{id}")
}

/// Hosts the key may be sent to and redirects may lead to.
fn host_allowed(host: &str) -> bool {
    host == "curseforge.com" || host.ends_with(".curseforge.com") || host.ends_with(".forgecdn.net")
}

/// True when a request to `url` may carry the key: https to a CurseForge host. Tests also allow their loopback mock.
pub(crate) fn key_allowed(url: &reqwest::Url) -> bool {
    match (url.scheme(), url.host_str()) {
        ("https", Some(host)) => host_allowed(host),
        #[cfg(test)]
        ("http", Some("127.0.0.1")) => true,
        _ => false,
    }
}

/// Where a CurseForge file may be downloaded from (no key is sent for downloads).
pub fn download_allowed(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| u.scheme() == "https" && u.host_str().is_some_and(host_allowed))
}

/// CurseForge's file fingerprint: 32-bit MurmurHash2 (seed 1) of the file with tab, LF, CR and space bytes removed.
pub fn fingerprint(bytes: &[u8]) -> u32 {
    let filtered: Vec<u8> = bytes.iter().copied().filter(|b| !matches!(b, 9 | 10 | 13 | 32)).collect();
    murmur2(&filtered, 1)
}

pub fn fingerprint_file(path: &Path) -> Result<u32> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(fingerprint(&bytes))
}

/// MurmurHash2, 32-bit, as published by Austin Appleby (little-endian blocks).
fn murmur2(data: &[u8], seed: u32) -> u32 {
    const M: u32 = 0x5bd1_e995;
    let mut h = seed ^ data.len() as u32;
    let (blocks, tail) = data.as_chunks::<4>();
    for block in blocks {
        let mut k = u32::from_le_bytes(*block);
        k = k.wrapping_mul(M);
        k ^= k >> 24;
        k = k.wrapping_mul(M);
        h = h.wrapping_mul(M) ^ k;
    }
    if !tail.is_empty() {
        if tail.len() >= 3 {
            h ^= u32::from(tail[2]) << 16;
        }
        if tail.len() >= 2 {
            h ^= u32::from(tail[1]) << 8;
        }
        h ^= u32::from(tail[0]);
        h = h.wrapping_mul(M);
    }
    h ^= h >> 13;
    h = h.wrapping_mul(M);
    h ^ (h >> 15)
}

// ---------------------------------------------------------------------------------------------------------------
// API types

#[derive(Debug, Deserialize)]
struct Data<T> {
    data: T,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Paged<T> {
    data: Vec<T>,
    pagination: Pagination,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pagination {
    index: u32,
    #[serde(default)]
    total_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfMod {
    pub id: u32,
    pub name: String,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub download_count: f64,
    #[serde(default)]
    pub links: Option<Links>,
    #[serde(default)]
    pub class_id: Option<u32>,
    #[serde(default)]
    pub authors: Vec<Author>,
    #[serde(default)]
    pub logo: Option<Logo>,
    #[serde(default)]
    pub latest_files_indexes: Vec<FileIndex>,
    #[serde(default)]
    pub allow_mod_distribution: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Links {
    #[serde(default)]
    pub website_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Author {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Logo {
    #[serde(default)]
    pub thumbnail_url: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileIndex {
    pub game_version: String,
    pub file_id: u32,
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub release_type: u8,
    #[serde(default)]
    pub mod_loader: Option<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfFile {
    pub id: u32,
    pub mod_id: u32,
    #[serde(default)]
    pub display_name: String,
    pub file_name: String,
    #[serde(default)]
    pub release_type: u8,
    #[serde(default)]
    pub hashes: Vec<FileHash>,
    #[serde(default)]
    pub file_date: String,
    #[serde(default)]
    pub file_length: u64,
    #[serde(default)]
    pub download_url: Option<String>,
    #[serde(default)]
    pub game_versions: Vec<String>,
    #[serde(default)]
    pub dependencies: Vec<FileDependency>,
    #[serde(default)]
    pub file_fingerprint: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileHash {
    pub value: String,
    pub algo: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDependency {
    pub mod_id: u32,
    pub relation_type: u8,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FingerprintMatches {
    #[serde(default)]
    exact_matches: Vec<FingerprintMatch>,
}

#[derive(Debug, Deserialize)]
struct FingerprintMatch {
    file: CfFile,
}

// ---------------------------------------------------------------------------------------------------------------
// Mapping onto the shared (Modrinth-shaped) model

/// Launcher project type for a CurseForge class id.
pub fn project_type(class_id: Option<u32>) -> &'static str {
    match class_id {
        Some(class::RESOURCE_PACK) => "resourcepack",
        Some(class::SHADER) => "shader",
        Some(class::MODPACK) => "modpack",
        _ => "mod",
    }
}

pub fn class_for(project_type: &str) -> Option<u32> {
    match project_type {
        "mod" => Some(class::MOD),
        "resourcepack" => Some(class::RESOURCE_PACK),
        "shader" => Some(class::SHADER),
        "modpack" => Some(class::MODPACK),
        _ => None,
    }
}

/// CurseForge `ModLoaderType` for a launcher loader name.
pub fn loader_type(loader: &str) -> Option<u8> {
    match loader {
        "forge" => Some(1),
        "fabric" => Some(4),
        "quilt" => Some(5),
        "neoforge" => Some(6),
        _ => None,
    }
}

fn loader_name(loader_type: u8) -> Option<&'static str> {
    match loader_type {
        1 => Some("forge"),
        4 => Some("fabric"),
        5 => Some("quilt"),
        6 => Some("neoforge"),
        _ => None,
    }
}

fn release_type(t: u8) -> &'static str {
    match t {
        2 => "beta",
        3 => "alpha",
        _ => "release",
    }
}

impl CfMod {
    pub fn project_id(&self) -> String {
        prefixed(self.id)
    }

    pub fn icon(&self) -> Option<String> {
        self.logo.as_ref().and_then(|l| l.thumbnail_url.clone().or_else(|| l.url.clone())).filter(|u| !u.is_empty())
    }

    /// The project page (the API's `websiteUrl` when it is an https CurseForge page).
    pub fn website(&self) -> String {
        self.links
            .as_ref()
            .and_then(|l| l.website_url.clone())
            .filter(|u| download_allowed(u))
            .unwrap_or_else(|| {
                let section = match self.class_id {
                    Some(class::RESOURCE_PACK) => "texture-packs",
                    Some(class::SHADER) => "shaders",
                    Some(class::MODPACK) => "modpacks",
                    _ => "mc-mods",
                };
                format!("https://www.curseforge.com/minecraft/{section}/{}", self.slug)
            })
            .trim_end_matches('/')
            .to_string()
    }

    /// The page where a user can download one file by hand.
    pub fn file_page(&self, file_id: u32) -> String {
        format!("{}/files/{file_id}", self.website())
    }

    pub fn to_hit(&self) -> SearchHit {
        SearchHit {
            project_id: self.project_id(),
            slug: self.slug.clone(),
            title: self.name.clone(),
            description: self.summary.clone(),
            author: self.authors.first().map(|a| a.name.clone()).unwrap_or_default(),
            downloads: self.download_count.max(0.0) as u64,
            project_type: project_type(self.class_id).to_string(),
            icon_url: self.icon(),
        }
    }

    pub fn to_project(&self) -> Project {
        Project {
            id: self.project_id(),
            slug: self.slug.clone(),
            title: self.name.clone(),
            project_type: project_type(self.class_id).to_string(),
            icon_url: self.icon(),
            website: Some(self.website()),
        }
    }
}

impl CfFile {
    pub fn sha1(&self) -> Option<String> {
        self.hashes.iter().find(|h| h.algo == 1).map(|h| h.value.to_ascii_lowercase()).filter(|h| h.len() == 40)
    }

    /// CurseForge's MD5 (`algo` 2), which it publishes for files that have no SHA-1 too.
    pub fn md5(&self) -> Option<String> {
        self.hashes.iter().find(|h| h.algo == 2).map(|h| h.value.to_ascii_lowercase()).filter(|h| h.len() == 32)
    }

    /// The download URL, or `None` when the author doesn't allow third-party downloads (or it points somewhere
    /// unexpected, which is treated the same way rather than trusted).
    pub fn url(&self) -> Option<&str> {
        self.download_url.as_deref().filter(|u| download_allowed(u))
    }

    pub fn loaders(&self) -> Vec<String> {
        self.game_versions.iter().filter_map(|g| loader_type(&g.to_ascii_lowercase()).and_then(loader_name)).map(str::to_string).collect()
    }

    pub fn minecraft_versions(&self) -> Vec<String> {
        self.game_versions.iter().filter(|g| g.starts_with(|c: char| c.is_ascii_digit())).cloned().collect()
    }

    pub fn to_version(&self) -> Version {
        Version {
            id: prefixed(self.id),
            project_id: prefixed(self.mod_id),
            name: if self.display_name.is_empty() { self.file_name.clone() } else { self.display_name.clone() },
            version_number: if self.display_name.is_empty() { self.file_name.clone() } else { self.display_name.clone() },
            version_type: release_type(self.release_type).to_string(),
            game_versions: self.minecraft_versions(),
            loaders: self.loaders(),
            files: vec![VersionFile {
                url: self.url().unwrap_or_default().to_string(),
                filename: self.file_name.clone(),
                primary: true,
                size: self.file_length,
                hashes: Hashes { sha1: self.sha1().unwrap_or_default(), sha512: None, md5: self.md5() },
                fingerprint: u32::try_from(self.file_fingerprint).ok(),
            }],
            dependencies: self
                .dependencies
                .iter()
                .map(|d| Dependency {
                    version_id: None,
                    project_id: Some(prefixed(d.mod_id)),
                    dependency_type: match d.relation_type {
                        3 => DependencyType::Required,
                        5 => DependencyType::Incompatible,
                        1 | 6 => DependencyType::Embedded,
                        _ => DependencyType::Optional,
                    },
                })
                .collect(),
            date_published: self.file_date.clone(),
        }
    }
}

impl CfMod {
    /// The newest file for `game_version` that runs with any of `loaders` (empty = any), from the project's
    /// `latestFilesIndexes`: the newest release, else the newest beta/alpha.
    pub fn latest_file(&self, game_version: &str, loaders: &[&str]) -> Option<u32> {
        let fits = |i: &&FileIndex| {
            i.game_version == game_version
                && (loaders.is_empty() || i.mod_loader.and_then(loader_name).is_none_or(|l| loaders.contains(&l)))
        };
        let candidates: Vec<&FileIndex> = self.latest_files_indexes.iter().filter(fits).collect();
        candidates
            .iter()
            .filter(|i| i.release_type <= 1)
            .map(|i| i.file_id)
            .max()
            .or_else(|| candidates.iter().map(|i| i.file_id).max())
    }
}

/// True when `v` runs with any of `loaders` (empty = any) on `game_version`. Files that list no loader (resource
/// packs, shaders, old mods) pass the loader filter.
pub fn compatible(v: &Version, loaders: &[&str], game_version: Option<&str>) -> bool {
    let loader_ok = loaders.is_empty() || v.loaders.is_empty() || v.loaders.iter().any(|l| loaders.contains(&l.as_str()));
    let game_ok = game_version.is_none_or(|g| v.game_versions.iter().any(|x| x == g));
    loader_ok && game_ok
}

// ---------------------------------------------------------------------------------------------------------------
// Client

#[derive(Clone)]
pub struct CurseForge {
    http: reqwest::Client,
    key: String,
    base: String,
}

impl std::fmt::Debug for CurseForge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the key.
        f.debug_struct("CurseForge").field("base", &self.base).finish_non_exhaustive()
    }
}

/// A client that only follows redirects to hosts the key may go to, so it can never be carried elsewhere.
fn client() -> reqwest::Client {
    crate::download::client_builder()
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                attempt.error("too many redirects")
            } else if key_allowed(attempt.url()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()
        .expect("CurseForge http client")
}

impl CurseForge {
    pub fn new(key: String) -> Self {
        Self { http: client(), key, base: API.to_string() }
    }

    #[cfg(test)]
    pub(crate) fn with_base(key: &str, base: &str) -> Self {
        Self { http: client(), key: key.to_string(), base: base.trim_end_matches('/').to_string() }
    }

    fn url(&self, path: &str) -> Result<reqwest::Url> {
        let url = reqwest::Url::parse(&format!("{}{path}", self.base))?;
        if !key_allowed(&url) {
            bail!("refusing to send the CurseForge key to {}", crate::download::redacted_url(url.as_str()));
        }
        Ok(url)
    }

    fn explain(error: anyhow::Error) -> anyhow::Error {
        let text = format!("{error:#}");
        if text.contains("403") || text.contains("401") {
            anyhow!("CurseForge refused this launcher's API key ({text})")
        } else {
            error
        }
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str, query: &[(&str, String)]) -> Result<T> {
        let url = self.url(path)?;
        let text = url.to_string();
        crate::download::json_with(&text, || self.http.get(url.clone()).query(query).header("x-api-key", &self.key))
            .await
            .map_err(Self::explain)
            .context("CurseForge")
    }

    async fn post<T: serde::de::DeserializeOwned>(&self, path: &str, body: &serde_json::Value) -> Result<T> {
        let url = self.url(path)?;
        let text = url.to_string();
        crate::download::json_with(&text, || self.http.post(url.clone()).json(body).header("x-api-key", &self.key))
            .await
            .map_err(Self::explain)
            .context("CurseForge")
    }

    /// Popular-first search. `loader` needs `game_version` (CurseForge ignores it otherwise).
    pub async fn search(&self, query: &str, class_id: u32, game_version: Option<&str>, loader: Option<&str>, offset: u32, limit: u32) -> Result<SearchResults> {
        let limit = limit.clamp(1, PAGE);
        if offset >= SEARCH_WINDOW {
            return Ok(SearchResults { hits: vec![], offset, limit, total_hits: SEARCH_WINDOW });
        }
        let limit = limit.min(SEARCH_WINDOW - offset);
        let mut q = vec![
            ("gameId", GAME_ID.to_string()),
            ("classId", class_id.to_string()),
            ("sortField", "2".to_string()),
            ("sortOrder", "desc".to_string()),
            ("index", offset.to_string()),
            ("pageSize", limit.to_string()),
        ];
        if !query.trim().is_empty() {
            q.push(("searchFilter", query.trim().to_string()));
        }
        if let Some(v) = game_version {
            q.push(("gameVersion", v.to_string()));
            if let Some(t) = loader.and_then(loader_type) {
                q.push(("modLoaderType", t.to_string()));
            }
        }
        let page: Paged<CfMod> = self.get("/v1/mods/search", &q).await?;
        Ok(SearchResults {
            hits: page.data.iter().map(CfMod::to_hit).collect(),
            offset: page.pagination.index,
            limit,
            total_hits: page.pagination.total_count.min(SEARCH_WINDOW),
        })
    }

    /// The Minecraft project with this slug, if any (slugs are unique per class, so mods come first).
    pub async fn find_slug(&self, slug: &str) -> Result<Option<CfMod>> {
        let q = [("gameId", GAME_ID.to_string()), ("slug", slug.to_string()), ("pageSize", "50".to_string())];
        let page: Paged<CfMod> = self.get("/v1/mods/search", &q).await?;
        let mut found: Vec<CfMod> = page.data.into_iter().filter(|m| m.slug.eq_ignore_ascii_case(slug)).collect();
        found.sort_by_key(|m| (m.class_id != Some(class::MOD), m.class_id));
        Ok(found.into_iter().next())
    }

    pub async fn get_mod(&self, id: u32) -> Result<CfMod> {
        Ok(self.get::<Data<CfMod>>(&format!("/v1/mods/{id}"), &[]).await?.data)
    }

    pub async fn mods(&self, ids: &[u32]) -> Result<Vec<CfMod>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        Ok(self.post::<Data<Vec<CfMod>>>("/v1/mods", &json!({ "modIds": ids, "filterPcOnly": true })).await?.data)
    }

    pub async fn files(&self, ids: &[u32]) -> Result<Vec<CfFile>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let mut out = Vec::new();
        for chunk in ids.chunks(500) {
            out.extend(self.post::<Data<Vec<CfFile>>>("/v1/mods/files", &json!({ "fileIds": chunk })).await?.data);
        }
        Ok(out)
    }

    pub async fn file(&self, id: u32) -> Result<CfFile> {
        self.files(&[id]).await?.into_iter().find(|f| f.id == id).ok_or_else(|| anyhow!("CurseForge has no file {id}"))
    }

    /// Files of a project, newest first, optionally limited to one Minecraft version and loader.
    pub async fn mod_files(&self, mod_id: u32, game_version: Option<&str>, loader: Option<&str>) -> Result<Vec<CfFile>> {
        let mut files = Vec::new();
        let mut index = 0;
        loop {
            let mut q = vec![("index", index.to_string()), ("pageSize", PAGE.to_string())];
            if let Some(v) = game_version {
                q.push(("gameVersion", v.to_string()));
            }
            if let Some(t) = loader.and_then(loader_type) {
                q.push(("modLoaderType", t.to_string()));
            }
            let page: Paged<CfFile> = self.get(&format!("/v1/mods/{mod_id}/files"), &q).await?;
            let got = page.data.len() as u32;
            files.extend(page.data);
            index += got;
            if got == 0 || index >= page.pagination.total_count || index >= MAX_FILES {
                break;
            }
        }
        files.sort_by(|a, b| b.file_date.cmp(&a.file_date).then(b.id.cmp(&a.id)));
        Ok(files)
    }

    /// Exact fingerprint matches: fingerprint → the file it belongs to.
    pub async fn fingerprints(&self, fingerprints: &[u32]) -> Result<HashMap<u32, CfFile>> {
        let mut out = HashMap::new();
        for chunk in fingerprints.chunks(1000) {
            let found: Data<FingerprintMatches> = self.post(&format!("/v1/fingerprints/{GAME_ID}"), &json!({ "fingerprints": chunk })).await?;
            for m in found.data.exact_matches {
                if let Ok(fp) = u32::try_from(m.file.file_fingerprint) {
                    out.insert(fp, m.file);
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Clone)]
    pub(crate) struct Seen {
        pub method: String,
        pub target: String,
        pub key: Option<String>,
        pub body: String,
    }

    /// A loopback HTTP server answering each request with `respond(method, target, body) -> (status, json)`.
    pub(crate) fn mock(respond: impl Fn(&str, &str, &str) -> (u16, String) + Send + Sync + 'static) -> (String, Arc<Mutex<Vec<Seen>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock");
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                let header_end = loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break None;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break Some(p + 4);
                    }
                };
                let Some(header_end) = header_end else { continue };
                let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let length = head
                    .lines()
                    .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                    .unwrap_or(0);
                while buf.len() < header_end + length {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let body = String::from_utf8_lossy(&buf[header_end..]).to_string();
                let mut first = head.lines().next().unwrap_or_default().split(' ');
                let method = first.next().unwrap_or_default().to_string();
                let target = first.next().unwrap_or_default().to_string();
                let key = head.lines().find_map(|l| l.to_ascii_lowercase().starts_with("x-api-key:").then(|| l[10..].trim().to_string()));
                let (status, reply) = respond(&method, &target, &body);
                log.lock().unwrap().push(Seen { method, target, key, body });
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        (base, seen)
    }

    pub(crate) fn run<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(future)
    }

    pub(crate) fn file_json(id: u32, mod_id: u32, name: &str, url: Option<&str>, sha1: &str, deps: &[(u32, u8)], versions: &[&str]) -> serde_json::Value {
        json!({
            "id": id, "modId": mod_id, "displayName": name, "fileName": name, "releaseType": 1,
            "hashes": [{"value": sha1, "algo": 1}, {"value": "ignored", "algo": 2}],
            "fileDate": format!("2026-11-{:02}T00:00:00Z", 1 + id % 28), "fileLength": 12,
            "downloadUrl": url, "gameVersions": versions,
            "dependencies": deps.iter().map(|(m, r)| json!({"modId": m, "relationType": r})).collect::<Vec<_>>(),
            "fileFingerprint": 1234
        })
    }

    #[test]
    fn murmur2_matches_reference_vectors() {
        // Values from Austin Appleby's reference C MurmurHash2 (smhasher), compiled and run separately.
        assert_eq!(murmur2(b"", 0), 0);
        assert_eq!(murmur2(b"", 1), 0x5bd1_5e36);
        assert_eq!(murmur2(b"a", 1), 0x2550_b18c);
        assert_eq!(murmur2(b"abc", 1), 0x60a4_fcc1);
        assert_eq!(murmur2(b"abcd", 1), 0xc93f_7a16);
        assert_eq!(murmur2(b"hello world", 1), 0x83ea_5dee);
        // Whitespace (tab, LF, CR, space) is ignored by the fingerprint, other bytes are not.
        assert_eq!(fingerprint(b"hello world"), 0xa85c_bded);
        assert_eq!(fingerprint(b"a\tb\nc\rd e"), fingerprint(b"abcde"));
        assert_ne!(fingerprint(b"abcde"), fingerprint(b"abcdf"));
    }

    #[test]
    fn key_resolution_prefers_env_then_config_and_ignores_blanks() {
        // Only this test touches the variable.
        unsafe { std::env::set_var(KEY_ENV, "  ") };
        assert_eq!(resolve_key(Some(" from-config ")).as_deref(), Some("from-config"));
        unsafe { std::env::set_var(KEY_ENV, "from-env") };
        assert_eq!(resolve_key(Some("from-config")).as_deref(), Some("from-env"));
        unsafe { std::env::remove_var(KEY_ENV) };
        assert_eq!(resolve_key(Some("")), compiled_key().map(str::to_string));
    }

    #[test]
    fn key_only_goes_to_curseforge_over_https() {
        let ok = |u: &str| key_allowed(&reqwest::Url::parse(u).unwrap());
        assert!(ok("https://api.curseforge.com/v1/mods/1"));
        assert!(ok("https://www.curseforge.com/x"));
        assert!(ok("https://edge.forgecdn.net/files/1/2/a.jar"));
        assert!(!ok("http://api.curseforge.com/v1/mods/1"), "never over plain http");
        assert!(!ok("https://api.curseforge.com.evil.example/v1"));
        assert!(!ok("https://evilcurseforge.com/v1"));
        assert!(!ok("https://cdn.modrinth.com/data/x"));
        assert!(download_allowed("https://mediafilez.forgecdn.net/files/1/2/a.jar"));
        assert!(!download_allowed("https://example.com/a.jar"));
        assert!(!download_allowed("http://edge.forgecdn.net/a.jar"));
        let cf = CurseForge::with_base("secret", "https://example.com");
        let err = run(cf.get_mod(1)).unwrap_err().to_string();
        assert!(err.contains("refusing"), "{err}");
        assert!(!format!("{cf:?}").contains("secret"));
    }

    #[test]
    fn redirects_off_curseforge_are_not_followed() {
        // The mock is a loopback "CurseForge" that redirects to an outside host; the client must stop there instead
        // of carrying the key along.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming().take(4) {
                let Ok(mut s) = stream else { break };
                let mut b = [0u8; 4096];
                let _ = s.read(&mut b);
                let _ = write!(s, "HTTP/1.1 302 Found\r\nlocation: https://example.com/steal\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
            }
        });
        let cf = CurseForge::with_base("secret", &base);
        let err = format!("{:#}", run(cf.get_mod(1)).unwrap_err());
        assert!(err.contains("302"), "{err}");
        assert!(!err.contains("secret"));
    }

    #[test]
    fn search_files_and_fingerprints_map_onto_the_shared_model() {
        let (base, seen) = mock(|method, target, _| {
            let path = target.split('?').next().unwrap();
            match (method, path) {
                ("GET", "/v1/mods/search") => (200, json!({
                    "data": [{"id": 10, "name": "Sodium", "slug": "sodium", "summary": "Fast", "downloadCount": 1234.0, "classId": 6,
                              "authors": [{"name": "jelly"}], "logo": {"thumbnailUrl": "https://media.forgecdn.net/a.png"},
                              "links": {"websiteUrl": "https://www.curseforge.com/minecraft/mc-mods/sodium"}}],
                    "pagination": {"index": 0, "pageSize": 20, "resultCount": 1, "totalCount": 50000}
                }).to_string()),
                ("GET", "/v1/mods/10/files") => (200, json!({
                    "data": [
                        file_json(100, 10, "sodium-1.jar", Some("https://edge.forgecdn.net/files/1/0/sodium-1.jar"), "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", &[(20, 3), (30, 2), (40, 5)], &["26.3", "Fabric", "Client", "Java 21"]),
                        file_json(101, 10, "sodium-blocked.jar", None, "", &[], &["26.3", "NeoForge"]),
                    ],
                    "pagination": {"index": 0, "pageSize": 50, "resultCount": 2, "totalCount": 2}
                }).to_string()),
                ("POST", "/v1/fingerprints/432") => (200, json!({
                    "data": {"isCacheBuilt": true, "exactMatches": [{"id": 10, "file": file_json(100, 10, "sodium-1.jar", None, "", &[], &[]), "latestFiles": []}],
                             "exactFingerprints": [1234], "unmatchedFingerprints": [9]}
                }).to_string()),
                _ => (404, "{}".to_string()),
            }
        });
        let cf = CurseForge::with_base("test-key", &base);
        let results = run(cf.search("sod", class::MOD, Some("26.3"), Some("fabric"), 0, 20)).unwrap();
        assert_eq!(results.total_hits, SEARCH_WINDOW, "capped to what the API can page through");
        let hit = &results.hits[0];
        assert_eq!((hit.project_id.as_str(), hit.title.as_str(), hit.author.as_str(), hit.downloads), ("cf:10", "Sodium", "jelly", 1234));
        assert_eq!(hit.icon_url.as_deref(), Some("https://media.forgecdn.net/a.png"));

        let files = run(cf.mod_files(10, Some("26.3"), Some("fabric"))).unwrap();
        let v = files.iter().find(|f| f.id == 100).unwrap().to_version();
        assert_eq!((v.id.as_str(), v.project_id.as_str()), ("cf:100", "cf:10"));
        assert_eq!(v.loaders, ["fabric"]);
        assert_eq!(v.game_versions, ["26.3"]);
        assert_eq!(v.files[0].hashes.sha1, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "sha1 (algo 1) only, lowercased");
        let deps: Vec<_> = v.dependencies.iter().map(|d| (d.project_id.clone().unwrap(), d.dependency_type)).collect();
        assert_eq!(deps, [("cf:20".to_string(), DependencyType::Required), ("cf:30".into(), DependencyType::Optional), ("cf:40".into(), DependencyType::Incompatible)]);
        let blocked = files.iter().find(|f| f.id == 101).unwrap().to_version();
        assert!(blocked.files[0].url.is_empty(), "no downloadUrl means the user has to fetch it");
        assert_eq!(blocked.files[0].fingerprint, Some(1234));

        let found = run(cf.fingerprints(&[1234, 9])).unwrap();
        assert_eq!(found.get(&1234).map(|f| f.mod_id), Some(10));
        assert!(!found.contains_key(&9));

        let seen = seen.lock().unwrap();
        assert!(seen.iter().all(|s| s.key.as_deref() == Some("test-key")), "every API call carries the key header");
        let search = &seen[0].target;
        for part in ["gameId=432", "classId=6", "gameVersion=26.3", "modLoaderType=4", "searchFilter=sod", "pageSize=20"] {
            assert!(search.contains(part), "{search} lacks {part}");
        }
        assert_eq!(seen[2].method, "POST");
        assert!(seen[2].body.contains("1234"));
    }

    #[test]
    fn rejected_key_is_explained() {
        let (base, _) = mock(|_, _, _| (403, r#"{"error":"forbidden"}"#.to_string()));
        let cf = CurseForge::with_base("bad", &base);
        let err = format!("{:#}", run(cf.get_mod(1)).unwrap_err());
        assert!(err.contains("refused this launcher's API key"), "{err}");
        assert!(!err.contains("bad\""));
    }
}
