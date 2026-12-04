use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};

use crate::archive::{PayloadEntry, target_path};
use crate::manifest::{
    InstallManifest, MANIFEST_NAME, UNINSTALLER_NAME, obsolete_files, read_manifest, write_manifest,
};
use crate::paths::{
    data_root, is_plausible_ferro_data_root, same_process_path, validate_install_dir,
};
use crate::processes::refuse_if_running;
use crate::registry;
use crate::shortcuts;
use crate::util::{string_from_wide, wide, wide_path};

pub type Progress<'a> = dyn FnMut(&str, usize, usize) + 'a;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileInstallOutcome {
    pub upgraded_from: Option<String>,
    pub files: Vec<String>,
    pub installed_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallOutcome {
    pub target: PathBuf,
    pub upgraded_from: Option<String>,
    pub installed_files: usize,
    pub installed_bytes: u64,
}

fn is_reparse_point(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("couldn't inspect {}", path.display())),
    }
}

fn first_reparse_point(target: &Path, path: &Path, include_leaf: bool) -> Result<Option<PathBuf>> {
    if !path.starts_with(target) {
        bail!(
            "{} is not inside install folder {}",
            path.display(),
            target.display()
        );
    }
    let mut current = target.to_path_buf();
    if is_reparse_point(&current)? {
        return Ok(Some(current));
    }
    let components: Vec<_> = path
        .strip_prefix(target)
        .expect("path checked inside target")
        .components()
        .collect();
    for (index, component) in components.iter().enumerate() {
        current.push(component.as_os_str());
        let leaf = index + 1 == components.len();
        if (include_leaf || !leaf) && is_reparse_point(&current)? {
            return Ok(Some(current));
        }
    }
    Ok(None)
}

fn ensure_no_reparse_points(target: &Path, path: &Path) -> Result<()> {
    if let Some(point) = first_reparse_point(target, path, true)? {
        bail!(
            "refusing to write or delete {} because {} is a junction or symbolic link",
            path.display(),
            point.display()
        );
    }
    Ok(())
}

fn directory_removal_is_safe(target: &Path, dir: &Path) -> bool {
    matches!(first_reparse_point(target, dir, false), Ok(None))
}

fn write_file_inside(target: &Path, path: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        ensure_no_reparse_points(target, parent)?;
        std::fs::create_dir_all(parent)
            .with_context(|| format!("couldn't create {}", parent.display()))?;
        ensure_no_reparse_points(target, parent)?;
    }
    ensure_no_reparse_points(target, path)?;
    std::fs::write(path, data).with_context(|| format!("couldn't write {}", path.display()))
}

/// Writes payload files, the uninstaller copy and the install manifest. This function performs no registry or shell integration,
/// which keeps it testable without touching the user machine.
pub fn install_files(
    payload: &[PayloadEntry],
    target: &Path,
    uninstaller_source: &Path,
    version: &str,
    progress: &mut Progress<'_>,
) -> Result<FileInstallOutcome> {
    if payload.is_empty() {
        bail!("this setup executable contains no payload; build it with scripts/release.ps1");
    }
    let target = validate_install_dir(target)?;
    std::fs::create_dir_all(&target)
        .with_context(|| format!("couldn't create install folder {}", target.display()))?;
    ensure_no_reparse_points(&target, &target)?;

    let old = read_manifest(&target)?;
    let mut files: Vec<String> = payload.iter().map(|entry| entry.path.clone()).collect();
    files.push(UNINSTALLER_NAME.to_string());
    files.sort();
    files.dedup();

    if let Some(old) = &old {
        let obsolete = obsolete_files(&old.files, &files);
        for file in &obsolete {
            remove_listed_file(&target, file)?;
        }
        cleanup_empty_dirs(&target, obsolete.iter().map(String::as_str));
    }

    let total = payload.len() + 2;
    let mut done = 0;
    let mut installed_bytes = 0u64;
    for entry in payload {
        progress(&format!("Installing {}", entry.path), done, total);
        let path = target_path(&target, &entry.path).map_err(anyhow::Error::msg)?;
        write_file_inside(&target, &path, &entry.data)?;
        installed_bytes += entry.data.len() as u64;
        done += 1;
    }

    progress("Installing uninstaller", done, total);
    let uninstaller = target.join(UNINSTALLER_NAME);
    if uninstaller_source != uninstaller {
        ensure_no_reparse_points(&target, &uninstaller)?;
        std::fs::copy(uninstaller_source, &uninstaller).with_context(|| {
            format!("couldn't copy the uninstaller to {}", uninstaller.display())
        })?;
        installed_bytes += std::fs::metadata(&uninstaller)
            .map(|m| m.len())
            .unwrap_or(0);
    }
    done += 1;

    progress("Writing install manifest", done, total);
    ensure_no_reparse_points(&target, &target.join(MANIFEST_NAME))?;
    write_manifest(&target, version, &files)?;
    progress("Installation complete", total, total);

    Ok(FileInstallOutcome {
        upgraded_from: old.map(|m: InstallManifest| m.version),
        files,
        installed_bytes,
    })
}

pub fn install_now(
    payload: &[PayloadEntry],
    target: &Path,
    desktop_shortcut: bool,
    version: &str,
    progress: &mut Progress<'_>,
) -> Result<InstallOutcome> {
    let target = validate_install_dir(target)?;
    refuse_if_running(&target.join("ferro-ui.exe"))?;
    let current_exe =
        std::env::current_exe().context("couldn't locate the running setup executable")?;
    let files = install_files(payload, &target, &current_exe, version, progress)?;
    shortcuts::create_shortcuts(&target, desktop_shortcut).context("couldn't create shortcuts")?;
    registry::write_uninstall_entry(&target, version, files.installed_bytes)
        .context("couldn't write the Windows Apps uninstall entry")?;
    Ok(InstallOutcome {
        installed_files: files.files.len(),
        installed_bytes: files.installed_bytes,
        upgraded_from: files.upgraded_from,
        target,
    })
}

fn remove_listed_file(target: &Path, file: &str) -> Result<()> {
    let path = target_path(target, file).map_err(anyhow::Error::msg)?;
    ensure_no_reparse_points(target, &path)?;
    if path.is_file() || path.is_symlink() {
        std::fs::remove_file(&path)
            .with_context(|| format!("couldn't remove {}", path.display()))?;
    }
    Ok(())
}

fn cleanup_empty_dirs<'a>(target: &Path, files: impl Iterator<Item = &'a str>) {
    let mut dirs = BTreeSet::new();
    for file in files {
        if let Ok(path) = target_path(target, file) {
            let mut parent = path.parent();
            while let Some(dir) = parent {
                if dir == target {
                    break;
                }
                dirs.insert(dir.to_path_buf());
                parent = dir.parent();
            }
        }
    }
    let mut dirs: Vec<_> = dirs.into_iter().collect();
    dirs.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
    for dir in dirs {
        if directory_removal_is_safe(target, &dir) {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

/// Removes exactly the files the manifest says setup installed, then empty directories. Unknown user files in the folder are left alone.
pub fn remove_installed_files(
    target: &Path,
    files: &[String],
    progress: &mut Progress<'_>,
) -> Result<()> {
    let total = files.len() + 1;
    let mut done = 0;
    for file in files {
        progress(&format!("Removing {file}"), done, total);
        remove_listed_file(target, file)?;
        done += 1;
    }
    progress("Removing install manifest", done, total);
    let manifest = target.join(MANIFEST_NAME);
    ensure_no_reparse_points(target, &manifest)?;
    if manifest.is_file() {
        std::fs::remove_file(&manifest)
            .with_context(|| format!("couldn't remove {}", manifest.display()))?;
    }
    cleanup_empty_dirs(target, files.iter().map(String::as_str));
    let _ = std::fs::remove_dir(target);
    progress("Program files removed", total, total);
    Ok(())
}

fn version_file_value(path: &Path, name: &str) -> Option<String> {
    let path_wide = wide_path(path);
    let mut handle = 0;
    let size = unsafe { GetFileVersionInfoSizeW(path_wide.as_ptr(), &mut handle) };
    if size == 0 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    if unsafe { GetFileVersionInfoW(path_wide.as_ptr(), handle, size, data.as_mut_ptr().cast()) }
        == 0
    {
        return None;
    }
    let subblock = wide(&format!("\\StringFileInfo\\040904B0\\{name}"));
    let mut value: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut len = 0;
    let found = unsafe {
        VerQueryValueW(
            data.as_ptr().cast(),
            subblock.as_ptr(),
            &mut value,
            &mut len,
        )
    };
    if found == 0 || value.is_null() {
        return None;
    }
    Some(unsafe { string_from_wide(value.cast()) })
}

fn has_ferro_ui_version_resource(exe: &Path) -> bool {
    version_file_value(exe, "ProductName").is_some_and(|value| value.eq_ignore_ascii_case("ferro"))
        && version_file_value(exe, "InternalName")
            .is_some_and(|value| value.eq_ignore_ascii_case("ferro-ui"))
}

fn is_registered_ferro_install(target: &Path) -> bool {
    registry::registered_install_location()
        .is_some_and(|registered| same_process_path(&registered, target))
        && has_ferro_ui_version_resource(&target.join("ferro-ui.exe"))
}

fn files_for_uninstall(target: &Path) -> Result<Vec<String>> {
    match read_manifest(target) {
        Ok(Some(manifest)) => Ok(manifest.files),
        result => {
            if is_registered_ferro_install(target) {
                let mut files: Vec<String> = crate::payload_entries()?
                    .into_iter()
                    .map(|entry| entry.path)
                    .chain([UNINSTALLER_NAME.to_string()])
                    .collect();
                files.sort();
                files.dedup();
                return Ok(files);
            }
            let reason = match result {
                Ok(None) => "it has no install manifest".to_string(),
                Err(error) => format!("its install manifest is invalid: {error:#}"),
                Ok(Some(_)) => unreachable!(),
            };
            bail!(
                "refusing to uninstall {} because {reason}, and it is not the registered Ferro install with a ferro-ui.exe version resource",
                target.display()
            )
        }
    }
}

pub fn uninstall_now(target: &Path, delete_data: bool, progress: &mut Progress<'_>) -> Result<()> {
    let target = validate_install_dir(target)?;
    refuse_if_running(&target.join("ferro-ui.exe"))?;

    let files = files_for_uninstall(&target)?;

    remove_installed_files(&target, &files, progress)?;

    let mut errors = Vec::new();
    if let Err(error) = shortcuts::remove_shortcuts(&target) {
        errors.push(format!("couldn't remove shortcuts: {error:#}"));
    }
    if let Err(error) = registry::remove_uninstall_entry_for_target(&target) {
        errors.push(format!("couldn't remove the Windows Apps entry: {error:#}"));
    }

    if delete_data {
        progress("Removing ferro data", 0, 1);
        match data_root() {
            Ok(root) if is_plausible_ferro_data_root(&root) => {
                if let Err(error) = std::fs::remove_dir_all(&root) {
                    errors.push(format!(
                        "couldn't remove ferro data {}: {error:#}",
                        root.display()
                    ));
                }
            }
            Ok(root) => errors.push(format!(
                "refusing to delete {} because it does not look like a ferro data folder",
                root.display()
            )),
            Err(error) => errors.push(format!("couldn't find the ferro data folder: {error:#}")),
        }
        progress("ferro data removed", 1, 1);
    }

    if errors.is_empty() {
        Ok(())
    } else {
        bail!(errors.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::temp_test_dir;

    fn entry(path: &str, data: &str) -> PayloadEntry {
        PayloadEntry {
            path: path.to_string(),
            data: data.as_bytes().to_vec(),
        }
    }

    fn test_uninstaller() -> PathBuf {
        let path = temp_test_dir("source").join("setup.exe");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"tiny uninstaller").unwrap();
        path
    }

    fn create_junction(link: &Path, target: &Path) {
        let output = std::process::Command::new("cmd.exe")
            .args([
                "/C",
                "mklink",
                "/J",
                &link.to_string_lossy(),
                &target.to_string_lossy(),
            ])
            .output()
            .expect("run mklink");
        assert!(
            output.status.success(),
            "mklink failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn upgrade_replaces_payload_removes_obsolete_and_keeps_unknown_files() {
        let target = temp_test_dir("upgrade");
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};

        let v1 = vec![
            entry("ferro-ui.exe", "ui-v1"),
            entry("old.dll", "old"),
            entry("licenses/a.txt", "a"),
        ];
        let first =
            install_files(&v1, &target, &source, "0.1.0", &mut progress).expect("first install");
        assert_eq!(first.upgraded_from, None);
        std::fs::write(target.join("user-note.txt"), b"keep me").unwrap();

        let v2 = vec![
            entry("ferro-ui.exe", "ui-v2"),
            entry("new.dll", "new"),
            entry("licenses/a.txt", "a"),
        ];
        let second = install_files(&v2, &target, &source, "0.2.0", &mut progress).expect("upgrade");
        assert_eq!(second.upgraded_from.as_deref(), Some("0.1.0"));
        assert_eq!(
            std::fs::read(target.join("ferro-ui.exe")).unwrap(),
            b"ui-v2"
        );
        assert!(!target.join("old.dll").exists());
        assert!(target.join("new.dll").is_file());
        assert_eq!(
            std::fs::read(target.join("user-note.txt")).unwrap(),
            b"keep me"
        );
        assert!(target.join(UNINSTALLER_NAME).is_file());

        std::fs::remove_dir_all(target).unwrap();
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn remove_installed_files_leaves_unknown_files_and_folder() {
        let target = temp_test_dir("remove");
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let payload = vec![entry("ferro-ui.exe", "ui"), entry("licenses/a.txt", "a")];
        let installed = install_files(&payload, &target, &source, "0.1.0", &mut progress).unwrap();
        std::fs::write(target.join("user-note.txt"), b"keep me").unwrap();

        remove_installed_files(&target, &installed.files, &mut progress).unwrap();
        assert!(!target.join("ferro-ui.exe").exists());
        assert!(!target.join("licenses").exists());
        assert!(target.join("user-note.txt").is_file());
        assert!(target.is_dir());

        std::fs::remove_dir_all(target).unwrap();
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn install_refuses_to_write_through_directory_junction() {
        let root = temp_test_dir("junction-write");
        let target = root.join("install");
        let outside = root.join("outside");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("notes.txt"), b"outside").unwrap();
        create_junction(&target.join("licenses"), &outside);
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};

        let payload = vec![entry("licenses/notes.txt", "payload")];
        let error = install_files(&payload, &target, &source, "0.1.0", &mut progress).unwrap_err();
        assert!(
            format!("{error:#}").contains("junction or symbolic link"),
            "{error:#}"
        );
        assert_eq!(
            std::fs::read(outside.join("notes.txt")).unwrap(),
            b"outside"
        );

        std::fs::remove_dir(target.join("licenses")).unwrap();
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn install_refuses_an_install_folder_junction() {
        let root = temp_test_dir("junction-root");
        let real = root.join("real");
        let target = root.join("install");
        std::fs::create_dir_all(&real).unwrap();
        create_junction(&target, &real);
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};

        let payload = vec![entry("ferro-ui.exe", "ui")];
        let error = install_files(&payload, &target, &source, "0.1.0", &mut progress).unwrap_err();
        assert!(
            format!("{error:#}").contains("junction or symbolic link"),
            "{error:#}"
        );
        assert!(!real.join("ferro-ui.exe").exists());

        std::fs::remove_dir(&target).unwrap();
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn removal_refuses_to_delete_through_directory_junction() {
        let root = temp_test_dir("junction-delete");
        let target = root.join("install");
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("notes.txt"), b"outside").unwrap();
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let payload = vec![entry("licenses/notes.txt", "payload")];
        let installed = install_files(&payload, &target, &source, "0.1.0", &mut progress).unwrap();

        std::fs::remove_dir_all(target.join("licenses")).unwrap();
        create_junction(&target.join("licenses"), &outside);
        let error = remove_installed_files(&target, &installed.files, &mut progress).unwrap_err();
        assert!(
            format!("{error:#}").contains("junction or symbolic link"),
            "{error:#}"
        );
        assert_eq!(
            std::fs::read(outside.join("notes.txt")).unwrap(),
            b"outside"
        );

        std::fs::remove_dir(target.join("licenses")).unwrap();
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn uninstall_refuses_an_unrelated_folder_without_a_manifest() {
        let target = temp_test_dir("uninstall-refuses-unrelated");
        std::fs::create_dir_all(target.join("licenses")).unwrap();
        std::fs::write(target.join("README.txt"), b"not ferro").unwrap();
        std::fs::write(target.join("licenses").join("notes.txt"), b"not ferro").unwrap();
        std::fs::write(target.join(UNINSTALLER_NAME), b"not ferro").unwrap();
        let mut progress = |_: &str, _: usize, _: usize| {};

        let error = uninstall_now(&target, false, &mut progress).unwrap_err();
        assert!(
            format!("{error:#}").contains("refusing to uninstall"),
            "{error:#}"
        );
        assert_eq!(
            std::fs::read(target.join("README.txt")).unwrap(),
            b"not ferro"
        );
        assert_eq!(
            std::fs::read(target.join("licenses").join("notes.txt")).unwrap(),
            b"not ferro"
        );
        assert_eq!(
            std::fs::read(target.join(UNINSTALLER_NAME)).unwrap(),
            b"not ferro"
        );

        std::fs::remove_dir_all(target).unwrap();
    }
}
