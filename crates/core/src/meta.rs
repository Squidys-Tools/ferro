//! Version metadata: Mojang's manifest and version JSONs, plus Fabric/Quilt loader profiles.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::download::{self, get_json};
use crate::instance::{Loader, LoaderKind, version_component};
use crate::paths::Paths;
use crate::rules::Rule;

const MANIFEST_URL: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const MANIFEST_MAX_AGE: Duration = Duration::from_secs(60 * 30);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub latest: Latest,
    pub versions: Vec<ManifestEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Latest {
    pub release: String,
    pub snapshot: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestEntry {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub url: String,
    pub sha1: String,
    pub release_time: String,
}

impl Manifest {
    pub fn find(&self, id: &str) -> Result<&ManifestEntry> {
        let id = match id {
            "latest" | "release" => &self.latest.release,
            "snapshot" => &self.latest.snapshot,
            other => other,
        };
        self.versions.iter().find(|v| v.id == id).ok_or_else(|| anyhow!("unknown Minecraft version `{id}`"))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionJson {
    pub id: String,
    pub inherits_from: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub main_class: Option<String>,
    /// Pre-1.13 versions use a single space-separated string instead of `arguments`.
    pub minecraft_arguments: Option<String>,
    pub arguments: Option<Arguments>,
    #[serde(default)]
    pub libraries: Vec<Library>,
    pub asset_index: Option<AssetIndexRef>,
    pub downloads: Option<Downloads>,
    pub java_version: Option<JavaVersion>,
    pub logging: Option<Logging>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Arguments {
    #[serde(default)]
    pub game: Vec<Arg>,
    #[serde(default)]
    pub jvm: Vec<Arg>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Arg {
    Plain(String),
    Conditional { rules: Vec<Rule>, value: OneOrMany },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

impl OneOrMany {
    pub fn iter(&self) -> impl Iterator<Item = &String> {
        match self {
            OneOrMany::One(s) => std::slice::from_ref(s).iter(),
            OneOrMany::Many(v) => v.iter(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Library {
    pub name: String,
    pub downloads: Option<LibraryDownloads>,
    /// Maven repository base, used by loader profiles that omit `downloads`.
    pub url: Option<String>,
    pub sha1: Option<String>,
    pub size: Option<u64>,
    #[serde(default)]
    pub rules: Vec<Rule>,
    /// Pre-1.19 native classifiers, e.g. `{"windows": "natives-windows"}`.
    pub natives: Option<HashMap<String, String>>,
    pub extract: Option<Extract>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryDownloads {
    pub artifact: Option<Artifact>,
    pub classifiers: Option<HashMap<String, Artifact>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Artifact {
    pub path: Option<String>,
    pub sha1: Option<String>,
    pub size: Option<u64>,
    pub url: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Extract {
    #[serde(default)]
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetIndexRef {
    pub id: String,
    pub sha1: String,
    pub size: u64,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Downloads {
    pub client: Option<FileRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileRef {
    pub sha1: String,
    pub size: u64,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JavaVersion {
    pub component: String,
    pub major_version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Logging {
    pub client: Option<LoggingClient>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoggingClient {
    pub argument: String,
    pub file: LogFile,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogFile {
    pub id: String,
    pub sha1: String,
    pub size: u64,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetIndex {
    pub objects: HashMap<String, AssetObject>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetObject {
    pub hash: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoaderVersion {
    pub version: String,
    pub stable: bool,
}

/// A repository/archive-relative path that cannot escape the directory it is joined into.
pub(crate) fn contained_path(path: &str) -> Result<PathBuf> {
    let unsafe_path = path.is_empty()
        || path.starts_with(['/', '\\'])
        || path.contains(':')
        || path.split(['/', '\\']).any(|part| part.is_empty() || part == "." || part == "..");
    if unsafe_path {
        bail!("unsafe relative path `{path}`");
    }
    Ok(PathBuf::from(path))
}

pub(crate) fn url_path_segment(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for &b in value.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

pub(crate) fn url_path(path: &str) -> String {
    path.split('/').map(url_path_segment).collect::<Vec<_>>().join("/")
}

/// Maven coordinate `group:artifact:version[:classifier][@ext]` to its repository-relative path.
pub fn maven_path(coord: &str) -> Result<String> {
    let (coord, ext) = coord.split_once('@').unwrap_or((coord, "jar"));
    let parts: Vec<&str> = coord.split(':').collect();
    let (group, artifact, version, classifier) = match parts.as_slice() {
        [g, a, v] => (g, a, v, None),
        [g, a, v, c] => (g, a, v, Some(c)),
        _ => bail!("bad maven coordinate `{coord}`"),
    };
    let file = match classifier {
        Some(c) => format!("{artifact}-{version}-{c}.{ext}"),
        None => format!("{artifact}-{version}.{ext}"),
    };
    let path = format!("{}/{artifact}/{version}/{file}", group.replace('.', "/"));
    contained_path(&path)?;
    Ok(path)
}

/// `group:artifact[:classifier]`, used to let loader libraries replace vanilla ones.
pub fn library_key(coord: &str) -> String {
    let parts: Vec<&str> = coord.split('@').next().unwrap_or(coord).split(':').collect();
    match parts.as_slice() {
        [g, a, _, c, ..] => format!("{g}:{a}:{c}"),
        [g, a, ..] => format!("{g}:{a}"),
        _ => coord.to_string(),
    }
}

/// Merges a loader profile into the vanilla version it inherits from.
pub fn merge(parent: VersionJson, child: VersionJson) -> VersionJson {
    let mut libraries = child.libraries;
    let overridden: std::collections::HashSet<String> = libraries.iter().map(|l| library_key(&l.name)).collect();
    libraries.extend(parent.libraries.into_iter().filter(|l| !overridden.contains(&library_key(&l.name))));
    let arguments = match (parent.arguments, child.arguments) {
        (Some(mut p), Some(c)) => {
            p.game.extend(c.game);
            p.jvm.extend(c.jvm);
            Some(p)
        }
        (p, c) => p.or(c),
    };
    VersionJson {
        id: child.id,
        inherits_from: None,
        kind: child.kind.or(parent.kind),
        main_class: child.main_class.or(parent.main_class),
        minecraft_arguments: child.minecraft_arguments.or(parent.minecraft_arguments),
        arguments,
        libraries,
        asset_index: child.asset_index.or(parent.asset_index),
        downloads: child.downloads.or(parent.downloads),
        java_version: child.java_version.or(parent.java_version),
        logging: child.logging.or(parent.logging),
    }
}

pub struct Meta<'a> {
    pub http: &'a reqwest::Client,
    pub paths: &'a Paths,
}

/// Reads the already-cached vanilla metadata for `minecraft` without refreshing or downloading anything.
/// Pre-launch checks use this because a missing cache means "unknown", not a reason to touch the network.
pub fn cached_vanilla(paths: &Paths, minecraft: &str) -> Option<VersionJson> {
    let manifest: Manifest = read_json(&paths.meta().join("version_manifest_v2.json")).ok()?;
    let entry = manifest.find(minecraft).ok()?;
    read_json(&paths.meta().join("versions").join(format!("{}.json", entry.id))).ok()
}

impl Meta<'_> {
    pub async fn manifest(&self, refresh: bool) -> Result<Manifest> {
        let path = self.paths.meta().join("version_manifest_v2.json");
        let fresh = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().unwrap_or(Duration::MAX) < MANIFEST_MAX_AGE);
        if fresh && !refresh
            && let Ok(m) = read_json(&path) {
                return Ok(m);
            }
        match get_json::<Manifest>(self.http, MANIFEST_URL).await {
            Ok(m) => {
                write_json(&path, &m)?;
                Ok(m)
            }
            // Offline: fall back to whatever we cached last.
            Err(e) => read_json(&path).map_err(|_| e),
        }
    }

    /// Vanilla version JSON, cached by its content hash.
    pub async fn vanilla(&self, entry: &ManifestEntry) -> Result<VersionJson> {
        let path = self.paths.meta().join("versions").join(format!("{}.json", entry.id));
        let item = download::Download { url: entry.url.clone(), path: path.clone(), sha1: Some(entry.sha1.clone()), sha512: None, size: None, max_size: None };
        let noop: download::ProgressFn = std::sync::Arc::new(|_, _, _| {});
        download::ensure_all(self.http, "metadata", vec![item], download::Verify::Hash, 1, &noop).await?;
        read_json(&path)
    }

    /// Full version JSON for `minecraft` with `loader` applied.
    pub async fn resolve(&self, manifest: &Manifest, minecraft: &str, loader: &Loader) -> Result<VersionJson> {
        let entry = manifest.find(minecraft)?;
        let vanilla = self.vanilla(entry).await?;
        let Some((kind, version)) = loader.kind_and_version() else { return Ok(vanilla) };
        let profile = self.loader_profile(kind, &entry.id, version).await?;
        Ok(merge(vanilla, profile))
    }

    pub(crate) async fn loader_profile(&self, kind: LoaderKind, minecraft: &str, version: &str) -> Result<VersionJson> {
        if !matches!(kind, LoaderKind::Fabric | LoaderKind::Quilt) {
            bail!("{} installs through its installer profile", kind.as_str());
        }
        version_component("Minecraft", minecraft)?;
        version_component(kind.as_str(), version)?;
        let path = self.paths.meta().join("loaders").join(format!("{}-{version}-{minecraft}.json", kind.as_str()));
        if let Ok(p) = read_json(&path) {
            return Ok(p);
        }
        let minecraft_url = url_path_segment(minecraft);
        let version_url = url_path_segment(version);
        let url = format!("{}/{minecraft_url}/{version_url}/profile/json", kind.meta_base());
        let profile: VersionJson = get_json(self.http, &url).await.with_context(|| format!("{} {version} for {minecraft}", kind.as_str()))?;
        write_json(&path, &profile)?;
        Ok(profile)
    }

    pub async fn loader_versions(&self, kind: LoaderKind, minecraft: &str) -> Result<Vec<LoaderVersion>> {
        match kind {
            LoaderKind::Fabric | LoaderKind::Quilt => self.simple_loader_versions(kind, minecraft).await,
            LoaderKind::NeoForge => self.neoforge_versions(minecraft).await,
            LoaderKind::Forge => self.forge_versions(minecraft).await,
        }
    }

    async fn simple_loader_versions(&self, kind: LoaderKind, minecraft: &str) -> Result<Vec<LoaderVersion>> {
        #[derive(Deserialize)]
        struct Entry {
            loader: LoaderVersionRaw,
        }
        #[derive(Deserialize)]
        struct LoaderVersionRaw {
            version: String,
            #[serde(default)]
            stable: Option<bool>,
        }
        let url = format!("{}/{}", kind.meta_base(), url_path_segment(minecraft));
        let entries: Vec<Entry> = get_json(self.http, &url).await?;
        let mut versions: Vec<LoaderVersion> = entries
            .into_iter()
            .map(|e| LoaderVersion {
                // Quilt omits `stable`; its betas carry a pre-release suffix instead.
                stable: e.loader.stable.unwrap_or(!e.loader.version.contains('-')),
                version: e.loader.version,
            })
            .collect();
        // Quilt's meta is not ordered, so sort newest first.
        versions.sort_by_key(|v| std::cmp::Reverse(version_order(&v.version)));
        Ok(versions)
    }

    async fn neoforge_versions(&self, minecraft: &str) -> Result<Vec<LoaderVersion>> {
        #[derive(Deserialize)]
        struct Releases {
            versions: Vec<String>,
        }
        let releases: Releases = get_json(self.http, "https://maven.neoforged.net/api/maven/versions/releases/net/neoforged/neoforge").await?;
        Ok(neoforge_versions_for(minecraft, releases.versions))
    }

    async fn forge_versions(&self, minecraft: &str) -> Result<Vec<LoaderVersion>> {
        let xml = download::get_text(self.http, "https://maven.minecraftforge.net/net/minecraftforge/forge/maven-metadata.xml").await?;
        #[derive(Deserialize)]
        struct Promotions {
            promos: HashMap<String, String>,
        }
        let promos: Promotions = get_json(self.http, "https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json").await.unwrap_or(Promotions { promos: HashMap::new() });
        let recommended = promos.promos.get(&format!("{minecraft}-recommended")).map(String::as_str);
        let latest = promos.promos.get(&format!("{minecraft}-latest")).map(String::as_str);
        Ok(forge_versions_for(&xml, minecraft, recommended, latest))
    }

    pub async fn latest_loader(&self, kind: LoaderKind, minecraft: &str) -> Result<String> {
        let versions = self.loader_versions(kind, minecraft).await?;
        versions
            .iter()
            .find(|v| v.stable)
            .or(versions.first())
            .map(|v| v.version.clone())
            .ok_or_else(|| anyhow!("{} has no loader for Minecraft {minecraft}", kind.as_str()))
    }
}

impl LoaderKind {
    fn meta_base(self) -> &'static str {
        match self {
            LoaderKind::Fabric => "https://meta.fabricmc.net/v2/versions/loader",
            LoaderKind::Quilt => "https://meta.quiltmc.org/v3/versions/loader",
            _ => unreachable!("installer loaders have no simple meta endpoint"),
        }
    }
}

/// Sort key for loader versions like `0.25.0`, `0.25.0-beta.3`, `0.17.5+build.1`: release beats its pre-releases.
fn version_order(v: &str) -> (Vec<u64>, bool, Vec<u64>) {
    let nums = |s: &str| s.split(|c: char| !c.is_ascii_digit()).filter_map(|p| p.parse().ok()).collect::<Vec<u64>>();
    let v = v.split('+').next().unwrap_or(v);
    match v.split_once('-') {
        Some((core, pre)) => (nums(core), false, nums(pre)),
        None => (nums(v), true, vec![]),
    }
}


/// The NeoForge version series for a Minecraft version: 1.21.1 -> 21.1, 26.3 -> 26.3.0.
pub(crate) fn neoforge_series(minecraft: &str) -> Option<String> {
    let parts: Vec<&str> = minecraft.split('.').collect();
    if parts.len() < 2 || !parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    if parts[0] == "1" {
        let minor: u32 = parts.get(1)?.parse().ok()?;
        let patch: u32 = match parts.get(2) {
            Some(p) => p.parse().ok()?,
            None => 0,
        };
        if minor < 20 || (minor == 20 && patch < 2) {
            return None;
        }
        Some(format!("{minor}.{patch}"))
    } else {
        let patch = parts.get(2).copied().unwrap_or("0");
        Some(format!("{}.{}.{}", parts[0], parts[1], patch))
    }
}

fn neoforge_versions_for(minecraft: &str, all: Vec<String>) -> Vec<LoaderVersion> {
    let Some(series) = neoforge_series(minecraft) else { return vec![] };
    let prefix = format!("{series}.");
    let mut versions: Vec<LoaderVersion> = all
        .into_iter()
        .filter(|v| v.starts_with(&prefix))
        .map(|v| LoaderVersion { stable: !v.contains('-'), version: v })
        .collect();
    versions.sort_by_key(|v| std::cmp::Reverse(version_order(&v.version)));
    versions
}

/// Forge's Maven metadata versions look like `1.20.1-47.4.29`; old ones repeat the Minecraft version at the end.
fn parse_forge_metadata(xml: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<version>") {
        rest = &rest[start + "<version>".len()..];
        let Some(end) = rest.find("</version>") else { break };
        let full = rest[..end].trim();
        rest = &rest[end + "</version>".len()..];
        let Some((minecraft, loader)) = full.split_once('-') else { continue };
        out.push((minecraft.to_string(), loader.to_string()));
    }
    out
}

fn forge_versions_for(xml: &str, minecraft: &str, recommended: Option<&str>, latest: Option<&str>) -> Vec<LoaderVersion> {
    let mut versions: Vec<LoaderVersion> = parse_forge_metadata(xml)
        .into_iter()
        .filter(|(mc, _)| mc == minecraft)
        .map(|(_, version)| {
            let promoted = version.strip_suffix(&format!("-{minecraft}")).unwrap_or(&version);
            let stable = recommended == Some(promoted) || (recommended.is_none() && latest == Some(promoted));
            LoaderVersion { version, stable }
        })
        .collect();
    versions.sort_by_key(|v| std::cmp::Reverse(version_order(&v.version)));
    versions.dedup_by(|a, b| a.version == b.version);
    // Maven metadata has no per-build stability; without promotions, treat the newest build as the stable choice.
    if !versions.iter().any(|v| v.stable) && let Some(first) = versions.first_mut() {
        first.stable = true;
    }
    versions
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = std::fs::read(path)?;
    serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))
}

pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    crate::fs::write_atomic(path, &bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maven_paths() {
        assert_eq!(maven_path("net.fabricmc:fabric-loader:0.20.1").unwrap(), "net/fabricmc/fabric-loader/0.20.1/fabric-loader-0.20.1.jar");
        assert_eq!(
            maven_path("org.lwjgl:lwjgl:3.4.3:natives-windows").unwrap(),
            "org/lwjgl/lwjgl/3.4.3/lwjgl-3.4.3-natives-windows.jar"
        );
        assert_eq!(maven_path("a.b:c:1@zip").unwrap(), "a/b/c/1/c-1.zip");
        assert_eq!(library_key("org.ow2.asm:asm:9.10.1"), "org.ow2.asm:asm");
        assert_eq!(library_key("org.lwjgl:lwjgl:3.4.3:natives-windows"), "org.lwjgl:lwjgl:natives-windows");
        assert!(maven_path("a.b:..:1").is_err());
        assert!(maven_path("a.b:c:../1").is_err());
        assert!(contained_path("../escaped").is_err());
        assert!(contained_path("C:/escaped").is_err());
        assert!(contained_path("safe/path.jar").is_ok());
    }

    #[test]
    fn url_path_segments_escape_spaces_and_url_syntax() {
        assert_eq!(url_path_segment("1.14 Pre-Release 1"), "1.14%20Pre-Release%201");
        assert_eq!(url_path_segment("3D Shareware v1.34"), "3D%20Shareware%20v1.34");
        assert_eq!(url_path_segment("x/y?#%"), "x%2Fy%3F%23%25");
        assert_eq!(url_path("net/example/lib/1.14 Pre-Release 1/lib.jar"), "net/example/lib/1.14%20Pre-Release%201/lib.jar");
    }

    #[test]
    fn loader_versions_sort_newest_first() {
        let mut v = vec!["0.20.0-beta.9", "0.24.0", "0.25.0-beta.10", "0.25.0-beta.3", "0.23.1", "0.25.0"];
        v.sort_by(|a, b| version_order(b).cmp(&version_order(a)));
        assert_eq!(v, ["0.25.0", "0.25.0-beta.10", "0.25.0-beta.3", "0.24.0", "0.23.1", "0.20.0-beta.9"]);
    }

    #[test]
    fn neoforge_series_and_versions() {
        assert_eq!(neoforge_series("1.20.1"), None);
        assert_eq!(neoforge_series("1.20.2").as_deref(), Some("20.2"));
        assert_eq!(neoforge_series("1.21.1").as_deref(), Some("21.1"));
        assert_eq!(neoforge_series("26.3").as_deref(), Some("26.3.0"));
        assert_eq!(neoforge_series("26.1.2").as_deref(), Some("26.1.2"));
        let all = vec!["21.1.268".into(), "21.1.300-beta".into(), "21.0.167".into(), "21.1.267".into()];
        let versions = neoforge_versions_for("1.21.1", all);
        assert_eq!(versions.iter().map(|v| v.version.as_str()).collect::<Vec<_>>(), ["21.1.300-beta", "21.1.268", "21.1.267"]);
        assert!(versions[1].stable && !versions[0].stable);
    }

    #[test]
    fn forge_metadata_and_promotions() {
        let xml = "<metadata><versioning><versions><version>1.20.1-47.4.28</version><version>1.20.1-47.4.29</version><version>1.8.9-11.15.1.2318-1.8.9</version></versions></versioning></metadata>";
        assert_eq!(parse_forge_metadata(xml), [("1.20.1".into(), "47.4.28".into()), ("1.20.1".into(), "47.4.29".into()), ("1.8.9".into(), "11.15.1.2318-1.8.9".into())]);
        let versions = forge_versions_for(xml, "1.20.1", Some("47.4.28"), Some("47.4.29"));
        assert_eq!(versions.iter().map(|v| (v.version.as_str(), v.stable)).collect::<Vec<_>>(), [("47.4.29", false), ("47.4.28", true)]);
        let legacy = forge_versions_for(xml, "1.8.9", Some("11.15.1.2318"), Some("11.15.1.2318"));
        assert_eq!(legacy.iter().map(|v| (v.version.as_str(), v.stable)).collect::<Vec<_>>(), [("11.15.1.2318-1.8.9", true)]);
    }

    #[test]
    fn loader_libraries_replace_vanilla() {
        let lib = |name: &str| Library { name: name.into(), downloads: None, url: None, sha1: None, size: None, rules: vec![], natives: None, extract: None };
        let parent = VersionJson { id: "26.3".into(), main_class: Some("vanilla".into()), libraries: vec![lib("org.ow2.asm:asm:9.6"), lib("com.mojang:brigadier:1")], ..Default::default() };
        let child = VersionJson { id: "fabric".into(), main_class: Some("knot".into()), libraries: vec![lib("org.ow2.asm:asm:9.10.1")], ..Default::default() };
        let merged = merge(parent, child);
        let names: Vec<_> = merged.libraries.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["org.ow2.asm:asm:9.10.1", "com.mojang:brigadier:1"]);
        assert_eq!(merged.main_class.as_deref(), Some("knot"));
    }


    #[test]
    fn cached_vanilla_reads_only_complete_local_metadata() {
        let root = std::env::temp_dir().join(format!("ferro-meta-cache-{}", uuid::Uuid::new_v4().simple()));
        let paths = crate::paths::Paths { root: root.clone() };
        assert!(cached_vanilla(&paths, "26.3").is_none());

        let manifest = Manifest {
            latest: Latest { release: "26.3".into(), snapshot: "26.4-snapshot-2".into() },
            versions: vec![ManifestEntry { id: "26.3".into(), kind: "release".into(), url: "https://example.invalid/version.json".into(), sha1: "00".into(), release_time: String::new() }],
        };
        write_json(&paths.meta().join("version_manifest_v2.json"), &manifest).unwrap();
        assert!(cached_vanilla(&paths, "26.3").is_none(), "the version json itself is missing");

        let version = VersionJson { id: "26.3".into(), java_version: Some(JavaVersion { component: "java-runtime-epsilon".into(), major_version: 25 }), ..Default::default() };
        write_json(&paths.meta().join("versions").join("26.3.json"), &version).unwrap();
        assert_eq!(cached_vanilla(&paths, "26.3").unwrap().java_version.unwrap().major_version, 25);
        std::fs::remove_dir_all(root).unwrap();
    }
}
