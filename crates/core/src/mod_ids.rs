//! Mod ids declared inside mod jars (`fabric.mod.json`, `quilt.mod.json`, `META-INF/mods.toml`,
//! `META-INF/neoforge.mods.toml`). Projects on Modrinth and CurseForge have unrelated ids, but the same mod has the
//! same mod id in its jar wherever it was downloaded, so this is how a CurseForge Sodium is recognised as the
//! Modrinth Sodium already installed, and how a dependency declared by one source is found installed from the other.

use std::collections::BTreeSet;
use std::io::{Cursor, Read, Seek};
use std::path::Path;

/// Ids the loader or the game provide; never satisfied (or needed) by another mod file.
const PLATFORM: &[&str] =
    &["minecraft", "java", "fabricloader", "fabric-loader", "quilt_loader", "quilt_base", "forge", "neoforge", "javafml", "lowcodefml", "mixinextras"];

/// Largest metadata file or nested jar read; real ones are a few KB and a few MB.
const MAX_ENTRY: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JarMods {
    /// The jar's own mod ids. Two files sharing one of these are the same mod.
    pub ids: BTreeSet<String>,
    /// Ids this jar also satisfies: `provides` aliases and mods bundled inside it (jar-in-jar).
    pub provides: BTreeSet<String>,
    /// Mod ids the jar says it needs, without platform ids. `None` when the metadata has no dependency section at
    /// all, so nothing can be concluded from it.
    pub requires: Option<BTreeSet<String>>,
}

impl JarMods {
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Everything this jar makes available to other mods.
    pub fn available(&self) -> impl Iterator<Item = &String> {
        self.ids.iter().chain(&self.provides)
    }
}

/// Reads a mod file's metadata. Unreadable files and archives without mod metadata give an empty result.
pub fn read(path: &Path) -> JarMods {
    std::fs::File::open(path).ok().map(|f| read_archive(std::io::BufReader::new(f), 1)).unwrap_or_default()
}

fn read_archive<R: Read + Seek>(reader: R, nested_depth: u8) -> JarMods {
    let Ok(mut zip) = zip::ZipArchive::new(reader) else { return JarMods::default() };
    let mut out = JarMods::default();
    let text = |zip: &mut zip::ZipArchive<R>, name: &str| -> Option<String> {
        let entry = zip.by_name(name).ok()?;
        let mut s = String::new();
        entry.take(MAX_ENTRY).read_to_string(&mut s).ok()?;
        Some(s)
    };
    if let Some(json) = text(&mut zip, "fabric.mod.json") {
        merge(&mut out, fabric(&json));
    }
    if let Some(json) = text(&mut zip, "quilt.mod.json") {
        merge(&mut out, quilt(&json));
    }
    for name in ["META-INF/mods.toml", "META-INF/neoforge.mods.toml"] {
        if let Some(toml) = text(&mut zip, name) {
            merge(&mut out, forge(&toml));
        }
    }
    if nested_depth > 0 {
        let nested: Vec<String> = zip
            .file_names()
            .filter_map(|n| n.ok().map(|n| n.into_owned()))
            .filter(|n| (n.starts_with("META-INF/jars/") || n.starts_with("META-INF/jarjar/")) && n.ends_with(".jar"))
            .collect();
        for name in nested {
            let Ok(entry) = zip.by_name(&name) else { continue };
            let mut bytes = Vec::new();
            if entry.take(MAX_ENTRY).read_to_end(&mut bytes).is_err() {
                continue;
            }
            let inner = read_archive(Cursor::new(bytes), nested_depth - 1);
            out.provides.extend(inner.ids);
            out.provides.extend(inner.provides);
        }
    }
    for id in &out.ids {
        out.provides.remove(id);
    }
    if let Some(requires) = out.requires.as_mut() {
        let own: BTreeSet<String> = out.ids.iter().chain(&out.provides).cloned().collect();
        requires.retain(|r| !own.contains(r));
    }
    out
}

fn merge(out: &mut JarMods, more: JarMods) {
    out.ids.extend(more.ids);
    out.provides.extend(more.provides);
    if let Some(r) = more.requires {
        out.requires.get_or_insert_with(BTreeSet::new).extend(r);
    }
}

fn id(s: &str) -> Option<String> {
    let s = s.trim().to_ascii_lowercase();
    (!s.is_empty()).then_some(s)
}

fn needed(ids: impl IntoIterator<Item = String>) -> BTreeSet<String> {
    ids.into_iter().filter(|i| !PLATFORM.contains(&i.as_str())).collect()
}

fn fabric(json: &str) -> JarMods {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else { return JarMods::default() };
    let mut out = JarMods::default();
    out.ids.extend(v.get("id").and_then(|i| i.as_str()).and_then(id));
    if let Some(p) = v.get("provides").and_then(|p| p.as_array()) {
        out.provides.extend(p.iter().filter_map(|p| p.as_str()).filter_map(id));
    }
    if let Some(d) = v.get("depends") {
        out.requires = Some(needed(d.as_object().into_iter().flat_map(|o| o.keys()).filter_map(|k| id(k))));
    }
    out
}

fn quilt(json: &str) -> JarMods {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else { return JarMods::default() };
    let Some(q) = v.get("quilt_loader") else { return JarMods::default() };
    let mut out = JarMods::default();
    out.ids.extend(q.get("id").and_then(|i| i.as_str()).and_then(id));
    if let Some(p) = q.get("provides").and_then(|p| p.as_array()) {
        out.provides.extend(p.iter().filter_map(|p| p.as_str().or_else(|| p.get("id").and_then(|i| i.as_str()))).filter_map(id));
    }
    if let Some(d) = q.get("depends").and_then(|d| d.as_array()) {
        let required = d.iter().filter_map(|d| match d {
            serde_json::Value::String(s) => Some(s.as_str()),
            serde_json::Value::Object(o) if !o.get("optional").and_then(|x| x.as_bool()).unwrap_or(false) => o.get("id").and_then(|i| i.as_str()),
            _ => None,
        });
        // Quilt ids may carry a Maven group (`org.quiltmc:qsl`); the mod id is the part after the colon.
        out.requires = Some(needed(required.filter_map(|r| id(r.rsplit(':').next().unwrap_or(r)))));
    }
    out
}

fn forge(text: &str) -> JarMods {
    let Ok(v) = toml::from_str::<toml::Value>(text) else { return JarMods::default() };
    let mut out = JarMods::default();
    if let Some(mods) = v.get("mods").and_then(|m| m.as_array()) {
        out.ids.extend(mods.iter().filter_map(|m| m.get("modId").and_then(|i| i.as_str())).filter_map(id));
    }
    if let Some(deps) = v.get("dependencies").and_then(|d| d.as_table()) {
        let required = deps.values().filter_map(|list| list.as_array()).flatten().filter(|d| {
            // Old Forge: `mandatory = true`; NeoForge and newer Forge: `type = "required"` (the default).
            match (d.get("mandatory").and_then(|m| m.as_bool()), d.get("type").and_then(|t| t.as_str())) {
                (Some(mandatory), _) => mandatory,
                (None, Some(t)) => t.eq_ignore_ascii_case("required"),
                (None, None) => true,
            }
        });
        out.requires = Some(needed(required.filter_map(|d| d.get("modId").and_then(|i| i.as_str())).filter_map(id)));
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    pub(crate) fn jar(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            for (name, bytes) in entries {
                zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
                zip.write_all(bytes).unwrap();
            }
            zip.finish().unwrap();
        }
        cursor.into_inner()
    }

    fn set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn reads_ids_provides_requirements_and_bundled_mods() {
        let bundled = jar(&[("fabric.mod.json", br#"{"id":"cloth-config"}"#)]);
        let bytes = jar(&[
            (
                "fabric.mod.json",
                br#"{"id":"Sodium","provides":["indium"],"depends":{"minecraft":">=1.21","fabricloader":"*","fabric-api":"*","cloth-config":"*"},"jars":[{"file":"META-INF/jars/cloth.jar"}]}"#,
            ),
            ("META-INF/jars/cloth.jar", &bundled),
        ]);
        let m = read_archive(Cursor::new(bytes), 1);
        assert_eq!(m.ids, set(&["sodium"]));
        assert_eq!(m.provides, set(&["indium", "cloth-config"]));
        assert_eq!(m.requires, Some(set(&["fabric-api"])), "platform ids and bundled mods are not requirements");
    }

    #[test]
    fn reads_quilt_and_forge_metadata() {
        let q = jar(&[("quilt.mod.json", br#"{"quilt_loader":{"id":"qmod","depends":["minecraft",{"id":"org.quiltmc:qsl"},{"id":"extra","optional":true}]}}"#)]);
        let m = read_archive(Cursor::new(q), 1);
        assert_eq!((m.ids, m.requires), (set(&["qmod"]), Some(set(&["qsl"]))));

        let toml = br#"
modLoader = "javafml"
[[mods]]
modId = "jei"
[[dependencies.jei]]
modId = "forge"
mandatory = true
[[dependencies.jei]]
modId = "architectury"
type = "required"
[[dependencies.jei]]
modId = "optional_thing"
type = "optional"
"#;
        let m = read_archive(Cursor::new(jar(&[("META-INF/neoforge.mods.toml", toml)])), 1);
        assert_eq!((m.ids, m.requires), (set(&["jei"]), Some(set(&["architectury"]))));
    }

    #[test]
    fn missing_or_broken_metadata_concludes_nothing() {
        // No dependency section: unknown, not "needs nothing".
        let m = read_archive(Cursor::new(jar(&[("fabric.mod.json", br#"{"id":"plain"}"#)])), 1);
        assert_eq!((m.ids, m.requires), (set(&["plain"]), None));
        // A resource pack, a broken file and not-a-zip all read as empty.
        assert!(read_archive(Cursor::new(jar(&[("pack.mcmeta", b"{}")])), 1).is_empty());
        assert!(read_archive(Cursor::new(jar(&[("META-INF/mods.toml", b"not = [toml")])), 1).is_empty());
        assert!(read_archive(Cursor::new(b"not a zip".to_vec()), 1).is_empty());
        assert!(read(Path::new(r"C:\definitely\missing.jar")).is_empty());
    }
}
