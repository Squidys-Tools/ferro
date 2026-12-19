use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::archive::validate_archive_path;

pub const MANIFEST_NAME: &str = ".ferro-install.json";
pub const UNINSTALLER_NAME: &str = "uninstall.exe";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstallManifest {
    pub version: String,
    pub files: Vec<String>,
}

pub fn manifest_path(target: &Path) -> PathBuf {
    target.join(MANIFEST_NAME)
}

pub fn read_manifest(target: &Path) -> Result<Option<InstallManifest>> {
    let path = manifest_path(target);
    if !path.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("couldn't read install manifest {}", path.display()))?;
    parse_manifest(&text, &path.display().to_string()).map(Some)
}

pub fn parse_manifest(text: &str, source: &str) -> Result<InstallManifest> {
    let manifest: InstallManifest = serde_json::from_str(text)
        .with_context(|| format!("install manifest {source} is invalid"))?;
    for file in &manifest.files {
        validate_archive_path(file).map_err(|error| {
            anyhow::anyhow!("install manifest {source} has an unsafe file entry: {error}")
        })?;
    }
    Ok(manifest)
}

pub fn manifest_text(version: &str, files: &[String]) -> Result<String> {
    let mut files = files.to_vec();
    files.sort();
    files.dedup();
    let manifest = InstallManifest {
        version: version.to_string(),
        files,
    };
    serde_json::to_string_pretty(&manifest).context("couldn't serialize install manifest")
}

/// Files an older installed manifest had that the new payload no longer ships.
pub fn obsolete_files(old: &[String], new: &[String]) -> Vec<String> {
    let new: BTreeSet<&str> = new.iter().map(String::as_str).collect();
    old.iter()
        .filter(|file| !new.contains(file.as_str()))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_test_dir;

    #[test]
    fn upgrade_plan_removes_only_files_no_longer_shipped() {
        let old = vec![
            "ferro-ui.exe".to_string(),
            "old.dll".to_string(),
            "licenses/old.txt".to_string(),
        ];
        let new = vec![
            "ferro-ui.exe".to_string(),
            "licenses/old.txt".to_string(),
            "new.dll".to_string(),
        ];
        assert_eq!(obsolete_files(&old, &new), vec!["old.dll"]);
    }

    #[test]
    fn manifest_round_trips() {
        let root = temp_test_dir("manifest");
        std::fs::create_dir_all(&root).unwrap();
        let text = manifest_text("1.2.3", &["ferro-ui.exe".into(), "licenses/a.txt".into()])
            .unwrap();
        std::fs::write(manifest_path(&root), text).unwrap();
        let manifest = read_manifest(&root).unwrap().unwrap();
        assert_eq!(manifest.version, "1.2.3");
        assert_eq!(manifest.files, vec!["ferro-ui.exe", "licenses/a.txt"]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn manifest_rejects_drive_prefixed_entries() {
        let root = temp_test_dir("manifest-tampered");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            manifest_path(&root),
            r#"{"version":"1.0.0","files":["x/C:notes.txt"]}"#,
        )
        .unwrap();
        let error = read_manifest(&root).unwrap_err().to_string();
        assert!(error.contains("unsafe file entry"), "{error}");
        std::fs::remove_dir_all(root).unwrap();
    }
}
