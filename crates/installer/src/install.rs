use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};

use crate::archive::{PayloadEntry, validate_archive_path};
use crate::install_lock::InstallLock;
use crate::manifest::{
    InstallManifest, MANIFEST_NAME, UNINSTALLER_NAME, manifest_text, parse_manifest,
};
use crate::paths::{
    data_root, is_plausible_ferro_data_root, same_process_path, validate_install_dir,
};
use crate::processes::running_processes_under;
use crate::registry;
use crate::shortcuts;
use crate::util::{string_from_wide, wide, wide_path};
use crate::winfs::{SecureDir, is_backup_file_name, is_write_temp_file_name};

pub type Progress<'a> = dyn FnMut(&str, usize, usize) + 'a;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileInstallOutcome {
    pub target: PathBuf,
    pub upgraded_from: Option<String>,
    pub files: Vec<String>,
    pub installed_bytes: u64,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallOutcome {
    pub target: PathBuf,
    pub upgraded_from: Option<String>,
    pub installed_files: usize,
    pub installed_bytes: u64,
    pub warnings: Vec<String>,
}

fn read_manifest_secure(secure: &SecureDir) -> Result<Option<InstallManifest>> {
    let Some(bytes) = secure.read_file(MANIFEST_NAME)? else {
        return Ok(None);
    };
    let text = String::from_utf8(bytes)
        .with_context(|| format!("install manifest {MANIFEST_NAME} is not UTF-8"))?;
    parse_manifest(&text, MANIFEST_NAME).map(Some)
}

fn write_manifest_secure(secure: &SecureDir, version: &str, files: &[String]) -> Result<()> {
    let text = manifest_text(version, files)?;
    secure.write_file(MANIFEST_NAME, text.as_bytes())
}

fn write_manifest_value_secure(secure: &SecureDir, manifest: &InstallManifest) -> Result<()> {
    write_manifest_secure(secure, &manifest.version, &manifest.files)
}

const UPGRADE_JOURNAL_NAME: &str = ".ferro-upgrade.json";
const UPGRADE_JOURNAL_FORMAT: u32 = 1;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum UpgradeJournalState {
    Switching,
    RollingBack,
    FilesSwitched,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct UpgradeJournalEntry {
    target: String,
    staged: Option<String>,
    backup: String,
    had_target: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct UpgradeJournal {
    format: u32,
    state: UpgradeJournalState,
    id: String,
    entries: Vec<UpgradeJournalEntry>,
    old_manifest: Option<InstallManifest>,
    new_manifest: InstallManifest,
}

fn validate_journal_manifest(manifest: &InstallManifest) -> Result<()> {
    for file in &manifest.files {
        validate_archive_path(file)
            .map_err(|error| anyhow!("upgrade journal has an unsafe manifest entry: {error}"))?;
    }
    Ok(())
}

fn validate_upgrade_journal(journal: &UpgradeJournal) -> Result<()> {
    if journal.format != UPGRADE_JOURNAL_FORMAT {
        bail!("upgrade journal has unsupported format {}", journal.format);
    }
    if journal.entries.is_empty() {
        bail!("upgrade journal has no file entries");
    }
    validate_journal_manifest(&journal.new_manifest)?;
    if let Some(old) = &journal.old_manifest {
        validate_journal_manifest(old)?;
    }

    let mut targets = BTreeSet::new();
    let mut temporaries = BTreeSet::new();
    for entry in &journal.entries {
        validate_archive_path(&entry.target)
            .map_err(|error| anyhow!("upgrade journal has an unsafe target entry: {error}"))?;
        validate_archive_path(&entry.backup)
            .map_err(|error| anyhow!("upgrade journal has an unsafe backup entry: {error}"))?;
        if let Some(staged) = &entry.staged {
            validate_archive_path(staged)
                .map_err(|error| anyhow!("upgrade journal has an unsafe staged entry: {error}"))?;
            if !is_write_temp_file_name(archive_leaf(staged)) {
                bail!("upgrade journal staged path {staged:?} is not an installer temporary file");
            }
            if !temporaries.insert(staged.clone()) {
                bail!("upgrade journal uses staged path {staged:?} more than once");
            }
        }
        if !is_backup_file_name(archive_leaf(&entry.backup)) {
            bail!(
                "upgrade journal backup path {:?} is not an installer backup file",
                entry.backup
            );
        }
        if !targets.insert(entry.target.clone()) {
            bail!(
                "upgrade journal mentions target {:?} more than once",
                entry.target
            );
        }
        if !temporaries.insert(entry.backup.clone()) {
            bail!(
                "upgrade journal uses backup path {:?} more than once",
                entry.backup
            );
        }
    }
    Ok(())
}

fn archive_leaf(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn read_upgrade_journal(secure: &SecureDir) -> Result<Option<UpgradeJournal>> {
    let Some(bytes) = secure.read_file(UPGRADE_JOURNAL_NAME)? else {
        return Ok(None);
    };
    let text = String::from_utf8(bytes)
        .with_context(|| format!("upgrade journal {UPGRADE_JOURNAL_NAME} is not UTF-8"))?;
    let journal: UpgradeJournal = serde_json::from_str(&text)
        .with_context(|| format!("upgrade journal {UPGRADE_JOURNAL_NAME} is invalid"))?;
    validate_upgrade_journal(&journal)?;
    Ok(Some(journal))
}

fn write_upgrade_journal(secure: &SecureDir, journal: &UpgradeJournal) -> Result<()> {
    let text =
        serde_json::to_string_pretty(journal).context("couldn't serialize the upgrade journal")?;
    secure.write_file(UPGRADE_JOURNAL_NAME, text.as_bytes())
}

fn backup_path(target: &str, id: &str, index: usize) -> String {
    let name = format!(".ferro-backup-{id}-{index}.tmp");
    if let Some((parent, _)) = target.rsplit_once('/') {
        format!("{parent}/{name}")
    } else {
        name
    }
}

/// Refuses process images running from the install tree. Windows can report a renamed running
/// image by either its original target path or its moved-aside `.ferro-backup-*` path; both are
/// inside the install tree, so this prefix check catches either form. A process can still start
/// after this preflight, and a DLL can be loaded by a host executable outside the install tree;
/// Windows permits those images to be renamed aside, so setup accepts that replace-while-running
/// race and treats their undeletable backups as deferred cleanup rather than failing the committed
/// upgrade. Setup never terminates another process.
fn refuse_running_from_target(target: &Path) -> Result<()> {
    let current = std::process::id();
    let running = running_processes_under(target)?
        .into_iter()
        .filter(|(pid, _)| *pid != current)
        .map(|(pid, image)| format!("{} (pid {pid})", image.display()))
        .collect::<Vec<_>>();
    if running.is_empty() {
        return Ok(());
    }
    bail!(
        "Ferro is currently running from this installation: {}. Close it, then run setup again.",
        running.join("; ")
    )
}

fn ensure_files_replaceable(secure: &SecureDir, targets: &BTreeSet<String>) -> Result<()> {
    for file in targets
        .iter()
        .map(String::as_str)
        .chain([MANIFEST_NAME, UPGRADE_JOURNAL_NAME])
    {
        secure.ensure_replaceable(file).with_context(|| {
            format!(
                "{file} is locked or cannot be replaced; close every running Ferro process, then run setup again"
            )
        })?;
    }
    Ok(())
}

fn cleanup_staged_files(secure: &SecureDir, journal: &UpgradeJournal) {
    for entry in &journal.entries {
        if let Some(staged) = &entry.staged {
            let _ = secure.delete_file_or_link(staged);
        }
    }
    cleanup_empty_dirs(
        secure,
        journal.entries.iter().map(|entry| entry.target.as_str()),
    );
}

fn restore_journal_manifest(secure: &SecureDir, journal: &UpgradeJournal) -> Result<()> {
    let live = read_manifest_secure(secure)?;
    if live == journal.old_manifest {
        return Ok(());
    }
    if let Some(old) = &journal.old_manifest {
        write_manifest_value_secure(secure, old)
    } else {
        secure.delete_file_or_link(MANIFEST_NAME)?;
        Ok(())
    }
}

fn rollback_journal(secure: &SecureDir, journal: &UpgradeJournal) -> Result<()> {
    rollback_journal_impl(secure, journal, None)
}

fn rollback_journal_impl(
    secure: &SecureDir,
    journal: &UpgradeJournal,
    failure: Option<FailureInjection>,
) -> Result<()> {
    let mut errors = Vec::new();
    for (rollback_index, entry) in journal.entries.iter().rev().enumerate() {
        if failure.and_then(|failure| failure.crash_rollback) == Some(rollback_index) {
            panic!("injected upgrade crash during rollback {rollback_index}");
        }
        match secure.rename_file_if_exists(&entry.backup, &entry.target, true) {
            Ok(true) => {}
            Ok(false) => {
                // A missing backup means this target had not been moved yet. If the target did not
                // exist before the upgrade, only a newly installed replacement should be removed.
                if !entry.had_target
                    && entry.staged.is_some()
                    && let Err(error) = secure.delete_file_or_link(&entry.target)
                {
                    errors.push(format!(
                        "couldn't remove new file {}: {error:#}",
                        entry.target
                    ));
                }
            }
            Err(error) => errors.push(format!(
                "couldn't restore {} from {}: {error:#}",
                entry.target, entry.backup
            )),
        }
        if let Some(staged) = &entry.staged
            && let Err(error) = secure.delete_file_or_link(staged)
        {
            errors.push(format!("couldn't remove staged file {staged}: {error:#}"));
        }
    }

    if let Err(error) = restore_journal_manifest(secure, journal) {
        errors.push(format!("couldn't restore the install manifest: {error:#}"));
    }
    cleanup_empty_dirs(
        secure,
        journal.entries.iter().map(|entry| entry.target.as_str()),
    );
    if !errors.is_empty() {
        bail!(errors.join("\n"));
    }
    secure
        .delete_file_or_link(UPGRADE_JOURNAL_NAME)
        .context("couldn't remove the upgrade journal after rollback")?;
    Ok(())
}

fn cleanup_committed_journal(secure: &SecureDir, journal: &UpgradeJournal) -> Vec<String> {
    let mut warnings = Vec::new();
    for entry in &journal.entries {
        if let Err(error) = secure.delete_file_or_link(&entry.backup) {
            warnings.push(format!(
                "couldn't remove backup {}: {error:#}; setup will try again later",
                entry.backup
            ));
        }
        if let Some(staged) = &entry.staged
            && let Err(error) = secure.delete_file_or_link(staged)
        {
            warnings.push(format!(
                "couldn't remove staged file {staged}: {error:#}; setup will try again later"
            ));
        }
    }
    if let Err(error) = secure.delete_file_or_link(UPGRADE_JOURNAL_NAME) {
        warnings.push(format!(
            "couldn't remove the upgrade journal: {error:#}; setup will finish cleanup later"
        ));
    }
    cleanup_empty_dirs(
        secure,
        journal.entries.iter().map(|entry| entry.target.as_str()),
    );
    warnings
}

fn recover_interrupted_upgrade(secure: &SecureDir) -> Result<Vec<String>> {
    let Some(journal) = read_upgrade_journal(secure)? else {
        return Ok(Vec::new());
    };
    match journal.state {
        UpgradeJournalState::Switching | UpgradeJournalState::RollingBack => {
            rollback_journal(secure, &journal)
                .context("couldn't finish restoring the previous installation")?;
            Ok(Vec::new())
        }
        UpgradeJournalState::FilesSwitched => {
            write_manifest_value_secure(secure, &journal.new_manifest)
                .context("couldn't finish writing the install manifest")?;
            Ok(cleanup_committed_journal(secure, &journal))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailurePoint {
    WriteJournal,
    Backup(usize),
    Install(usize),
    WriteFilesSwitched,
    WriteManifest,
    CrashBackup(usize),
    CrashInstall(usize),
    CrashAfterFilesSwitched,
    CrashAfterManifest,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct FailureInjection {
    point: Option<FailurePoint>,
    crash_rollback: Option<usize>,
    lock_backup_after_commit: Option<usize>,
}

#[cfg(test)]
impl FailureInjection {
    fn at(point: FailurePoint) -> Self {
        Self {
            point: Some(point),
            ..Self::default()
        }
    }
}

fn injected_failure(point: FailurePoint) -> anyhow::Error {
    anyhow!("injected test failure at {point:?}")
}

fn failure_hit(failure: Option<FailureInjection>, point: FailurePoint) -> bool {
    failure.and_then(|failure| failure.point) == Some(point)
}

fn switch_files(
    secure: &SecureDir,
    journal: &mut UpgradeJournal,
    failure: Option<FailureInjection>,
) -> Result<()> {
    for (index, entry) in journal.entries.iter_mut().enumerate() {
        if failure_hit(failure, FailurePoint::CrashBackup(index)) {
            panic!("injected upgrade crash at backup {index}");
        }
        if failure_hit(failure, FailurePoint::Backup(index)) {
            return Err(injected_failure(FailurePoint::Backup(index)));
        }
        entry.had_target = secure
            .rename_file_if_exists(&entry.target, &entry.backup, false)
            .with_context(|| format!("couldn't move {} aside as a backup", entry.target))?;
    }

    // A target can appear or disappear between the preflight and its rename. Persist the actual
    // backup results before any new file is exposed at a target. If setup crashes while moving
    // old files aside, no replacement has been installed yet, so the earlier conservative journal
    // is still sufficient; after this write, rollback knows exactly which targets need removal.
    write_upgrade_journal(secure, journal)
        .context("couldn't record the backup results in the upgrade journal")?;

    let mut install_index = 0usize;
    for entry in &journal.entries {
        let Some(staged) = &entry.staged else {
            continue;
        };
        if failure_hit(failure, FailurePoint::CrashInstall(install_index)) {
            panic!("injected upgrade crash at install {install_index}");
        }
        if failure_hit(failure, FailurePoint::Install(install_index)) {
            return Err(injected_failure(FailurePoint::Install(install_index)));
        }
        secure
            .rename_file(staged, &entry.target, true)
            .with_context(|| format!("couldn't move the staged file into {}", entry.target))?;
        install_index += 1;
    }
    Ok(())
}

fn rollback_after_failure(
    secure: &SecureDir,
    journal: &UpgradeJournal,
    error: anyhow::Error,
    failure: Option<FailureInjection>,
) -> anyhow::Error {
    match rollback_journal_impl(secure, journal, failure) {
        Ok(()) => anyhow!("{error:#}\nThe previous installation was restored."),
        Err(rollback) => anyhow!(
            "upgrade failed: {error:#}\nrollback failed: {rollback:#}\nRun setup again after closing Ferro; it will finish restoring the previous installation."
        ),
    }
}

fn rollback_after_committed_failure(
    secure: &SecureDir,
    journal: &UpgradeJournal,
    error: anyhow::Error,
    failure: Option<FailureInjection>,
) -> anyhow::Error {
    let mut rolling_back = journal.clone();
    rolling_back.state = UpgradeJournalState::RollingBack;
    if let Err(mark) = write_upgrade_journal(secure, &rolling_back) {
        return anyhow!(
            "upgrade failed: {error:#}\ncouldn't mark the upgrade journal for rollback: {mark:#}\nThe committed file switch was left in place; run setup again to finish the upgrade."
        );
    }
    rollback_after_failure(secure, &rolling_back, error, failure)
}

#[cfg(test)]
fn hold_backup_for_test(secure: &SecureDir, backup: &str) -> Option<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

    let mut path = secure.path().to_path_buf();
    for part in backup.split('/') {
        path.push(part);
    }
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)
        .ok()
}

#[cfg(not(test))]
fn hold_backup_for_test(_secure: &SecureDir, _backup: &str) -> Option<std::fs::File> {
    None
}

fn execute_upgrade_transaction(
    secure: &SecureDir,
    journal: &UpgradeJournal,
    failure: Option<FailureInjection>,
) -> Result<Vec<String>> {
    let initial_write = if failure_hit(failure, FailurePoint::WriteJournal) {
        Err(injected_failure(FailurePoint::WriteJournal))
    } else {
        write_upgrade_journal(secure, journal)
    };
    if let Err(error) = initial_write {
        cleanup_staged_files(secure, journal);
        return Err(error)
            .context("couldn't prepare the upgrade journal; no installed files were changed");
    }

    let mut working = journal.clone();
    if let Err(error) = switch_files(secure, &mut working, failure) {
        return Err(rollback_after_failure(secure, &working, error, failure));
    }

    let mut switched = working.clone();
    switched.state = UpgradeJournalState::FilesSwitched;
    let switched_write = if failure_hit(failure, FailurePoint::WriteFilesSwitched) {
        Err(injected_failure(FailurePoint::WriteFilesSwitched))
    } else {
        write_upgrade_journal(secure, &switched)
    };
    if let Err(error) = switched_write {
        return Err(rollback_after_failure(secure, &working, error, failure));
    }
    if failure_hit(failure, FailurePoint::CrashAfterFilesSwitched) {
        panic!("injected upgrade crash after the file switch");
    }

    let manifest_write = if failure_hit(failure, FailurePoint::WriteManifest) {
        Err(injected_failure(FailurePoint::WriteManifest))
    } else {
        write_manifest_value_secure(secure, &journal.new_manifest)
    };
    if let Err(error) = manifest_write {
        return Err(rollback_after_committed_failure(
            secure, &working, error, failure,
        ));
    }
    if failure_hit(failure, FailurePoint::CrashAfterManifest) {
        panic!("injected upgrade crash after the manifest write");
    }

    let _backup_lock = failure
        .and_then(|failure| failure.lock_backup_after_commit)
        .and_then(|index| switched.entries.get(index))
        .and_then(|entry| hold_backup_for_test(secure, &entry.backup));
    Ok(cleanup_committed_journal(secure, &switched))
}

fn cleanup_staged_paths(
    secure: &SecureDir,
    staged: &BTreeMap<String, String>,
    targets: &BTreeSet<String>,
) {
    for path in staged.values() {
        let _ = secure.delete_file_or_link(path);
    }
    cleanup_empty_dirs(secure, targets.iter().map(String::as_str));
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
    install_files_impl(payload, target, uninstaller_source, version, progress, None)
}

fn install_files_impl(
    payload: &[PayloadEntry],
    target: &Path,
    uninstaller_source: &Path,
    version: &str,
    progress: &mut Progress<'_>,
    failure: Option<FailureInjection>,
) -> Result<FileInstallOutcome> {
    let target = validate_install_dir(target)?;
    let _lock = InstallLock::acquire(&target)?;
    install_files_transaction(
        payload,
        &target,
        uninstaller_source,
        version,
        progress,
        failure,
    )
}

fn install_files_transaction(
    payload: &[PayloadEntry],
    target: &Path,
    uninstaller_source: &Path,
    version: &str,
    progress: &mut Progress<'_>,
    failure: Option<FailureInjection>,
) -> Result<FileInstallOutcome> {
    if payload.is_empty() {
        bail!("this setup executable contains no payload; build it with scripts/release.ps1");
    }
    let secure = SecureDir::create_or_open(target)?;
    let target = secure.path().to_path_buf();

    // A previous setup may have died after staging or in the middle of the file switch. Finish its
    // rollback or roll-forward before starting a new transaction, then remove pre-journal temp files
    // and committed backups that could not be deleted while their images were still running.
    let mut warnings = recover_interrupted_upgrade(&secure)?;
    let cleanup = secure
        .cleanup_installer_temps()
        .context("couldn't clean installer temporary files")?;
    cleanup_empty_dirs(&secure, cleanup.removed_files.iter().map(String::as_str));
    warnings.extend(cleanup.warnings);

    let old = read_manifest_secure(&secure)?;
    let upgraded_from = old.as_ref().map(|manifest| manifest.version.clone());
    let mut files: Vec<String> = payload.iter().map(|entry| entry.path.clone()).collect();
    files.push(UNINSTALLER_NAME.to_string());
    files.sort();
    files.dedup();

    let mut inputs: BTreeMap<String, &[u8]> = payload
        .iter()
        .map(|entry| (entry.path.clone(), entry.data.as_slice()))
        .collect();
    let uninstaller = target.join(UNINSTALLER_NAME);
    let copy_uninstaller = !same_process_path(uninstaller_source, &uninstaller);
    let uninstaller_data = if copy_uninstaller {
        Some(std::fs::read(uninstaller_source).with_context(|| {
            format!(
                "couldn't read the uninstaller source {}",
                uninstaller_source.display()
            )
        })?)
    } else {
        None
    };
    if let Some(data) = &uninstaller_data {
        inputs.insert(UNINSTALLER_NAME.to_string(), data.as_slice());
    }
    let installed_bytes = inputs.values().map(|data| data.len() as u64).sum();

    let mut transaction_targets: BTreeSet<String> = files.iter().cloned().collect();
    if let Some(old) = &old {
        transaction_targets.extend(old.files.iter().cloned());
    }
    // When uninstall.exe is itself the running setup executable it is deliberately not replaced.
    // Moving it away as a backup would leave the new install without an uninstaller, so that one
    // already-live file is outside the transaction (matching the previous installer's behaviour).
    if !copy_uninstaller && !payload.iter().any(|entry| entry.path == UNINSTALLER_NAME) {
        transaction_targets.remove(UNINSTALLER_NAME);
    }

    refuse_running_from_target(&target)?;
    ensure_files_replaceable(&secure, &transaction_targets)?;

    let total = inputs.len() + 2;
    let mut done = 0usize;
    let mut staged: BTreeMap<String, String> = BTreeMap::new();
    for (path, data) in &inputs {
        progress(&format!("Installing {path}"), done, total);
        match secure.write_temp_file(path, data) {
            Ok(temp) => {
                staged.insert(path.clone(), temp);
                done += 1;
            }
            Err(error) => {
                cleanup_staged_paths(&secure, &staged, &transaction_targets);
                return Err(error);
            }
        }
    }

    if let Err(error) = refuse_running_from_target(&target)
        .and_then(|()| ensure_files_replaceable(&secure, &transaction_targets))
    {
        cleanup_staged_paths(&secure, &staged, &transaction_targets);
        return Err(error);
    }

    let transaction_id = format!(
        "{}-{:x}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let mut entries = Vec::new();
    for (index, target_file) in transaction_targets.iter().enumerate() {
        let had_target = match secure.file_exists(target_file) {
            Ok(exists) => exists,
            Err(error) => {
                cleanup_staged_paths(&secure, &staged, &transaction_targets);
                return Err(error);
            }
        };
        entries.push(UpgradeJournalEntry {
            target: target_file.clone(),
            staged: staged.get(target_file).cloned(),
            backup: backup_path(target_file, &transaction_id, index),
            had_target,
        });
    }

    let journal = UpgradeJournal {
        format: UPGRADE_JOURNAL_FORMAT,
        state: UpgradeJournalState::Switching,
        id: transaction_id,
        entries,
        old_manifest: old.clone(),
        new_manifest: InstallManifest {
            version: version.to_string(),
            files: files.clone(),
        },
    };
    if let Err(error) = validate_upgrade_journal(&journal) {
        cleanup_staged_paths(&secure, &staged, &transaction_targets);
        return Err(error);
    }

    progress("Switching files", done, total);
    warnings.extend(execute_upgrade_transaction(&secure, &journal, failure)?);
    progress("Installation complete", total, total);

    Ok(FileInstallOutcome {
        target,
        upgraded_from,
        files,
        installed_bytes,
        warnings,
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
    let current_exe =
        std::env::current_exe().context("couldn't locate the running setup executable")?;
    let _lock = InstallLock::acquire(&target)?;
    let files = install_files_transaction(payload, &target, &current_exe, version, progress, None)?;
    let target = files.target.clone();
    shortcuts::create_shortcuts(&target, desktop_shortcut).context("couldn't create shortcuts")?;
    registry::write_uninstall_entry(&target, version, files.installed_bytes)
        .context("couldn't write the Windows Apps uninstall entry")?;
    Ok(InstallOutcome {
        installed_files: files.files.len(),
        installed_bytes: files.installed_bytes,
        upgraded_from: files.upgraded_from,
        target,
        warnings: files.warnings,
    })
}

fn remove_listed_file(secure: &SecureDir, file: &str) -> Result<()> {
    secure.delete_file_or_link(file)?;
    Ok(())
}

fn cleanup_empty_dirs<'a>(secure: &SecureDir, files: impl Iterator<Item = &'a str>) {
    let mut dirs = BTreeSet::new();
    for file in files {
        if validate_archive_path(file).is_err() {
            continue;
        }
        let mut parts: Vec<&str> = file.split('/').collect();
        parts.pop();
        while !parts.is_empty() {
            dirs.insert(parts.join("/"));
            parts.pop();
        }
    }
    let mut dirs: Vec<_> = dirs.into_iter().collect();
    dirs.sort_by_key(|dir| std::cmp::Reverse(dir.matches('/').count()));
    for dir in dirs {
        let _ = secure.remove_empty_dir(&dir);
    }
}

fn remove_installed_files_secure(
    secure: SecureDir,
    files: &[String],
    progress: &mut Progress<'_>,
) -> Result<()> {
    let total = files.len() + 1;
    let mut done = 0;
    for file in files {
        progress(&format!("Removing {file}"), done, total);
        remove_listed_file(&secure, file)?;
        done += 1;
    }
    progress("Removing install manifest", done, total);
    secure.delete_file_or_link(MANIFEST_NAME)?;
    cleanup_empty_dirs(&secure, files.iter().map(String::as_str));
    secure.remove_root();
    progress("Program files removed", total, total);
    Ok(())
}

/// Removes exactly the files the manifest says setup installed, then empty directories. Unknown user files in the folder are left alone.
pub fn remove_installed_files(
    target: &Path,
    files: &[String],
    progress: &mut Progress<'_>,
) -> Result<()> {
    let target = validate_install_dir(target)?;
    let _lock = InstallLock::acquire(&target)?;
    let secure = SecureDir::open_for_removal(&target)?;
    remove_installed_files_secure(secure, files, progress)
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

fn files_for_uninstall(secure: &SecureDir, target: &Path) -> Result<Vec<String>> {
    match read_manifest_secure(secure) {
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
    let _lock = InstallLock::acquire(&target)?;
    let secure = SecureDir::open_for_removal(&target)?;
    let target = secure.path().to_path_buf();
    refuse_running_from_target(&target)?;
    recover_interrupted_upgrade(&secure)?;
    let cleanup = secure
        .cleanup_installer_temps()
        .context("couldn't clean installer temporary files")?;
    cleanup_empty_dirs(&secure, cleanup.removed_files.iter().map(String::as_str));

    let remove_registry_entry = registry::registered_install_matches(&target);
    let files = files_for_uninstall(&secure, &target)?;

    remove_installed_files_secure(secure, &files, progress)?;

    let mut errors = Vec::new();
    if let Err(error) = shortcuts::remove_shortcuts(&target) {
        errors.push(format!("couldn't remove shortcuts: {error:#}"));
    }
    if remove_registry_entry && let Err(error) = registry::remove_uninstall_entry() {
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

    fn short_path_name(path: &Path) -> Option<PathBuf> {
        use std::ptr::null_mut;
        use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

        let input = wide_path(path);
        let len = unsafe { GetShortPathNameW(input.as_ptr(), null_mut(), 0) };
        if len == 0 {
            return None;
        }
        let mut buffer = vec![0u16; len as usize];
        let written =
            unsafe { GetShortPathNameW(input.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
        if written == 0 {
            return None;
        }
        use std::os::windows::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_wide(
            &buffer[..written as usize],
        )))
    }

    fn remove_tree_if_present(path: &Path) {
        if path.exists() {
            std::fs::remove_dir_all(path).unwrap();
        }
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
        assert!(same_process_path(&first.target, &target));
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
    fn install_canonicalises_a_short_target_path_before_use() {
        let root = temp_test_dir("short-target");
        let target = root.join("Ferro Install With A Very Long Name");
        std::fs::create_dir_all(&target).unwrap();
        let short = short_path_name(&target).expect("short path query");
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let payload = vec![entry("ferro-ui.exe", "ui")];

        let outcome = install_files(&payload, &short, &source, "0.1.0", &mut progress).unwrap();
        assert_eq!(
            outcome.target,
            crate::paths::canonicalize_path(&target).unwrap()
        );
        assert!(target.join("ferro-ui.exe").is_file());

        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn install_to_a_verbatim_trailing_dot_folder_does_not_touch_its_sibling() {
        let root = temp_test_dir("verbatim-trailing-dot-install");
        let sibling = root.join("install");
        std::fs::create_dir_all(&sibling).unwrap();
        let dot_plain = root.join("install.");
        let dot_verbatim = PathBuf::from(format!(r"\\?\{}", dot_plain.display()));
        std::fs::create_dir(&dot_verbatim).unwrap();
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let payload = vec![entry("ferro-ui.exe", "ui")];

        let outcome =
            install_files(&payload, &dot_verbatim, &source, "0.1.0", &mut progress).unwrap();
        assert_eq!(
            outcome.target.file_name().unwrap().to_string_lossy(),
            "install."
        );
        assert!(!sibling.join("ferro-ui.exe").exists());
        assert_eq!(
            std::fs::read(dot_verbatim.join("ferro-ui.exe")).unwrap(),
            b"ui"
        );

        std::fs::remove_dir_all(&dot_verbatim).unwrap();
        std::fs::remove_dir_all(&sibling).unwrap();
        std::fs::remove_dir(root).unwrap();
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
    fn remove_installed_files_removes_empty_install_root_by_handle() {
        let target = temp_test_dir("remove-empty-root");
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let payload = vec![entry("ferro-ui.exe", "ui")];
        let installed = install_files(&payload, &target, &source, "0.1.0", &mut progress).unwrap();

        remove_installed_files(&target, &installed.files, &mut progress).unwrap();
        assert!(!target.exists(), "install root should be removed");

        remove_tree_if_present(&target);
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
    fn install_refuses_to_write_over_a_leaf_junction() {
        let root = temp_test_dir("junction-leaf-write");
        let target = root.join("install");
        let outside = root.join("outside");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("notes.txt"), b"outside").unwrap();
        create_junction(&target.join("notes.txt"), &outside);
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};

        let payload = vec![entry("notes.txt", "payload")];
        let error = install_files(&payload, &target, &source, "0.1.0", &mut progress).unwrap_err();
        assert!(
            format!("{error:#}").contains("junction or symbolic link"),
            "{error:#}"
        );
        assert_eq!(
            std::fs::read(outside.join("notes.txt")).unwrap(),
            b"outside"
        );

        std::fs::remove_dir(target.join("notes.txt")).unwrap();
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
    fn removal_deletes_a_leaf_junction_without_touching_its_target() {
        let root = temp_test_dir("junction-leaf-delete");
        let target = root.join("install");
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("notes.txt"), b"outside").unwrap();
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let payload = vec![entry("licenses/notes.txt", "payload")];
        let installed = install_files(&payload, &target, &source, "0.1.0", &mut progress).unwrap();

        std::fs::remove_file(target.join("licenses").join("notes.txt")).unwrap();
        create_junction(&target.join("licenses").join("notes.txt"), &outside);
        remove_installed_files(&target, &installed.files, &mut progress).unwrap();

        assert!(!target.join("licenses").join("notes.txt").exists());
        assert_eq!(
            std::fs::read(outside.join("notes.txt")).unwrap(),
            b"outside"
        );

        remove_tree_if_present(&target);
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

    #[test]
    fn removal_with_an_open_file_handle_still_removes_empty_directories() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };

        let target = temp_test_dir("remove-open-handle");
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let payload = vec![entry("ferro-ui.exe", "ui"), entry("licenses/a.txt", "a")];
        let installed = install_files(&payload, &target, &source, "0.1.0", &mut progress).unwrap();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(target.join("licenses").join("a.txt"))
            .unwrap();

        let result = remove_installed_files(&target, &installed.files, &mut progress);
        drop(held);
        result.unwrap();
        assert!(!target.join("licenses").exists());
        assert!(!target.exists(), "install root should be removed");

        remove_tree_if_present(&target);
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn upgrade_replaces_a_hard_link_without_writing_through_it() {
        let root = temp_test_dir("hard-link-upgrade");
        let target = root.join("install");
        let outside = root.join("outside.txt");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&outside, b"outside").unwrap();
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};

        let v1 = vec![entry("ferro-ui.exe", "ui-v1")];
        install_files(&v1, &target, &source, "0.1.0", &mut progress).unwrap();
        std::fs::remove_file(target.join("ferro-ui.exe")).unwrap();
        std::fs::hard_link(&outside, target.join("ferro-ui.exe")).unwrap();

        let v2 = vec![entry("ferro-ui.exe", "ui-v2")];
        install_files(&v2, &target, &source, "0.2.0", &mut progress).unwrap();
        assert_eq!(
            std::fs::read(target.join("ferro-ui.exe")).unwrap(),
            b"ui-v2"
        );
        assert_eq!(std::fs::read(&outside).unwrap(), b"outside");

        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }
    fn installer_artifacts(root: &Path) -> Vec<String> {
        fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) {
            if !dir.is_dir() {
                return;
            }
            for entry in std::fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let name = entry.file_name().to_string_lossy().into_owned();
                let relative = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}/{name}")
                };
                if name == UPGRADE_JOURNAL_NAME
                    || name.starts_with(".ferro-backup-")
                    || is_write_temp_file_name(&name)
                {
                    out.push(relative.clone());
                }
                if entry.file_type().unwrap().is_dir() {
                    walk(&entry.path(), &relative, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(root, "", &mut out);
        out.sort();
        out
    }

    fn assert_no_installer_artifacts(target: &Path) {
        assert_eq!(installer_artifacts(target), Vec::<String>::new());
    }

    fn assert_small_v1_intact(target: &Path) {
        assert_eq!(
            std::fs::read(target.join("ferro-ui.exe")).unwrap(),
            b"ui-v1"
        );
        assert_eq!(std::fs::read(target.join("old.dll")).unwrap(), b"old");
        assert!(!target.join("new.dll").exists());
        assert!(target.join(UNINSTALLER_NAME).is_file());
        let manifest = crate::manifest::read_manifest(target).unwrap().unwrap();
        assert_eq!(manifest.version, "0.1.0");
    }

    #[test]
    fn upgrade_failure_at_every_precommit_step_restores_the_old_version() {
        let source = test_uninstaller();
        let failures = vec![
            FailurePoint::WriteJournal,
            FailurePoint::Backup(1),
            FailurePoint::Install(1),
            FailurePoint::WriteFilesSwitched,
            FailurePoint::WriteManifest,
        ];

        for point in failures {
            let target = temp_test_dir(&format!("rollback-{point:?}"));
            let mut progress = |_: &str, _: usize, _: usize| {};
            let v1 = vec![entry("ferro-ui.exe", "ui-v1"), entry("old.dll", "old")];
            install_files(&v1, &target, &source, "0.1.0", &mut progress).unwrap();
            let v2 = vec![entry("ferro-ui.exe", "ui-v2"), entry("new.dll", "new")];

            let error = install_files_impl(
                &v2,
                &target,
                &source,
                "0.2.0",
                &mut progress,
                Some(FailureInjection::at(point)),
            )
            .unwrap_err();
            assert!(
                format!("{error:#}").contains("injected test failure"),
                "{point:?}: {error:#}"
            );
            assert_small_v1_intact(&target);
            assert_no_installer_artifacts(&target);
            std::fs::remove_dir_all(target).unwrap();
        }
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn upgrade_replaces_read_only_files() {
        let target = temp_test_dir("read-only-upgrade");
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let v1 = vec![entry("ferro-ui.exe", "ui-v1"), entry("old.dll", "old")];
        install_files(&v1, &target, &source, "0.1.0", &mut progress).unwrap();
        for path in [
            target.join("ferro-ui.exe"),
            target.join("old.dll"),
            target.join(MANIFEST_NAME),
        ] {
            let mut permissions = std::fs::metadata(&path).unwrap().permissions();
            permissions.set_readonly(true);
            std::fs::set_permissions(&path, permissions).unwrap();
        }

        let v2 = vec![entry("ferro-ui.exe", "ui-v2"), entry("new.dll", "new")];
        install_files(&v2, &target, &source, "0.2.0", &mut progress).unwrap();
        assert_eq!(
            std::fs::read(target.join("ferro-ui.exe")).unwrap(),
            b"ui-v2"
        );
        assert!(target.join("new.dll").is_file());
        assert!(!target.join("old.dll").exists());
        assert_no_installer_artifacts(&target);

        std::fs::remove_dir_all(target).unwrap();
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn locked_payload_file_fails_before_touching_the_old_install() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        let target = temp_test_dir("locked-upgrade");
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let v1 = vec![entry("ferro-ui.exe", "ui-v1"), entry("old.dll", "old")];
        install_files(&v1, &target, &source, "0.1.0", &mut progress).unwrap();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(target.join("ferro-ui.exe"))
            .unwrap();

        let v2 = vec![entry("ferro-ui.exe", "ui-v2"), entry("new.dll", "new")];
        let error = install_files(&v2, &target, &source, "0.2.0", &mut progress).unwrap_err();
        drop(held);
        assert!(
            format!("{error:#}").contains("locked or cannot be replaced"),
            "{error:#}"
        );
        assert_small_v1_intact(&target);
        assert_no_installer_artifacts(&target);

        std::fs::remove_dir_all(target).unwrap();
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn install_and_uninstall_clean_only_matching_crash_temp_files() {
        let target = temp_test_dir("crash-temp-cleanup");
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let payload = vec![entry("ferro-ui.exe", "ui"), entry("licenses/a.txt", "a")];
        install_files(&payload, &target, &source, "0.1.0", &mut progress).unwrap();
        std::fs::create_dir_all(target.join("licenses/nested")).unwrap();
        let valid = [
            target.join(".ferro-write-123-ab.tmp"),
            target.join("licenses/nested/.ferro-write-1-0.tmp"),
        ];
        let invalid = [
            target.join(".ferro-write-x-ab.tmp"),
            target.join("licenses/nested/.ferro-write-123-zz.tmp"),
        ];
        for path in valid.iter().chain(&invalid) {
            std::fs::write(path, b"leftover").unwrap();
        }

        install_files(&payload, &target, &source, "0.1.1", &mut progress).unwrap();
        for path in &valid {
            assert!(
                !path.exists(),
                "{} should have been cleaned",
                path.display()
            );
        }
        for path in &invalid {
            assert!(
                path.is_file(),
                "unmatched file {} must remain",
                path.display()
            );
        }

        std::fs::write(target.join(".ferro-write-456-feed.tmp"), b"leftover").unwrap();
        uninstall_now(&target, false, &mut progress).unwrap();
        assert!(!target.join(".ferro-write-456-feed.tmp").exists());
        for path in &invalid {
            assert!(
                path.is_file(),
                "unmatched file {} must remain after uninstall",
                path.display()
            );
        }

        std::fs::remove_dir_all(target).unwrap();
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn interrupted_switch_is_rolled_back_on_the_next_run() {
        let target = temp_test_dir("interrupted-switch");
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let v1 = vec![entry("ferro-ui.exe", "ui-v1"), entry("old.dll", "old")];
        install_files(&v1, &target, &source, "0.1.0", &mut progress).unwrap();
        let v2 = vec![entry("ferro-ui.exe", "ui-v2"), entry("new.dll", "new")];

        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = install_files_impl(
                &v2,
                &target,
                &source,
                "0.2.0",
                &mut progress,
                Some(FailureInjection::at(FailurePoint::CrashInstall(1))),
            );
        }));
        assert!(crashed.is_err(), "crash injection should panic");
        let secure = SecureDir::create_or_open(&target).unwrap();
        recover_interrupted_upgrade(&secure).unwrap();
        drop(secure);
        assert_small_v1_intact(&target);
        assert_no_installer_artifacts(&target);

        std::fs::remove_dir_all(target).unwrap();
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn interrupted_commit_is_rolled_forward_and_cleaned_on_the_next_run() {
        for point in [
            FailurePoint::CrashAfterFilesSwitched,
            FailurePoint::CrashAfterManifest,
        ] {
            let target = temp_test_dir(&format!("interrupted-commit-{point:?}"));
            let source = test_uninstaller();
            let mut progress = |_: &str, _: usize, _: usize| {};
            let v1 = vec![entry("ferro-ui.exe", "ui-v1"), entry("old.dll", "old")];
            install_files(&v1, &target, &source, "0.1.0", &mut progress).unwrap();
            let v2 = vec![entry("ferro-ui.exe", "ui-v2"), entry("new.dll", "new")];

            let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = install_files_impl(
                    &v2,
                    &target,
                    &source,
                    "0.2.0",
                    &mut progress,
                    Some(FailureInjection::at(point)),
                );
            }));
            assert!(crashed.is_err(), "crash injection should panic");
            let secure = SecureDir::create_or_open(&target).unwrap();
            recover_interrupted_upgrade(&secure).unwrap();
            drop(secure);
            assert_eq!(
                std::fs::read(target.join("ferro-ui.exe")).unwrap(),
                b"ui-v2"
            );
            assert!(target.join("new.dll").is_file());
            assert!(!target.join("old.dll").exists());
            let manifest = crate::manifest::read_manifest(&target).unwrap().unwrap();
            assert_eq!(manifest.version, "0.2.0");
            assert_no_installer_artifacts(&target);

            std::fs::remove_dir_all(target).unwrap();
            std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
        }
    }

    #[test]
    fn recovery_warns_instead_of_failing_on_an_undeletable_committed_backup() {
        let target = temp_test_dir("recovery-committed-backup-warning");
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let v1 = vec![entry("ferro-ui.exe", "ui-v1"), entry("old.dll", "old")];
        install_files(&v1, &target, &source, "0.1.0", &mut progress).unwrap();
        let v2 = vec![entry("ferro-ui.exe", "ui-v2"), entry("new.dll", "new")];

        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = install_files_impl(
                &v2,
                &target,
                &source,
                "0.2.0",
                &mut progress,
                Some(FailureInjection::at(FailurePoint::CrashAfterManifest)),
            );
        }));
        assert!(crashed.is_err(), "crash injection should panic");

        let secure = SecureDir::create_or_open(&target).unwrap();
        let backup = installer_artifacts(&target)
            .into_iter()
            .find(|name| name.contains(".ferro-backup-"))
            .expect("the interrupted commit should leave a backup");
        let held = hold_backup_for_test(&secure, &backup).unwrap();
        let warnings = recover_interrupted_upgrade(&secure)
            .expect("an undeletable committed backup must not fail recovery");
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("couldn't remove backup")),
            "expected a backup cleanup warning, got {warnings:?}"
        );
        assert!(target.join(&backup).is_file());
        assert_eq!(
            std::fs::read(target.join("ferro-ui.exe")).unwrap(),
            b"ui-v2"
        );

        drop(held);
        secure.cleanup_installer_temps().unwrap();
        drop(secure);
        assert_no_installer_artifacts(&target);

        std::fs::remove_dir_all(target).unwrap();
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn interrupted_post_commit_rollback_continues_rolling_back() {
        let target = temp_test_dir("post-commit-rollback-recovery");
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let v1 = vec![entry("ferro-ui.exe", "ui-v1"), entry("old.dll", "old")];
        install_files(&v1, &target, &source, "0.1.0", &mut progress).unwrap();
        let v2 = vec![entry("ferro-ui.exe", "ui-v2"), entry("new.dll", "new")];
        let failure = FailureInjection {
            point: Some(FailurePoint::WriteManifest),
            crash_rollback: Some(1),
            ..FailureInjection::default()
        };

        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ =
                install_files_impl(&v2, &target, &source, "0.2.0", &mut progress, Some(failure));
        }));
        assert!(crashed.is_err(), "crash injection should panic");

        let secure = SecureDir::create_or_open(&target).unwrap();
        let journal = read_upgrade_journal(&secure).unwrap().unwrap();
        assert_eq!(journal.state, UpgradeJournalState::RollingBack);
        recover_interrupted_upgrade(&secure).unwrap();
        drop(secure);
        assert_small_v1_intact(&target);
        assert_no_installer_artifacts(&target);

        std::fs::remove_dir_all(target).unwrap();
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn undeletable_committed_backup_is_a_warning_and_is_cleaned_later() {
        let target = temp_test_dir("committed-backup-warning");
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let v1 = vec![entry("ferro-ui.exe", "ui-v1"), entry("old.dll", "old")];
        install_files(&v1, &target, &source, "0.1.0", &mut progress).unwrap();
        let v2 = vec![entry("ferro-ui.exe", "ui-v2"), entry("new.dll", "new")];
        let failure = FailureInjection {
            lock_backup_after_commit: Some(0),
            ..FailureInjection::default()
        };

        let outcome =
            install_files_impl(&v2, &target, &source, "0.2.0", &mut progress, Some(failure))
                .expect("an undeletable committed backup must not fail the upgrade");
        assert!(
            outcome
                .warnings
                .iter()
                .any(|warning| warning.contains("couldn't remove backup")),
            "expected a backup cleanup warning, got {:?}",
            outcome.warnings
        );
        assert_eq!(
            std::fs::read(target.join("ferro-ui.exe")).unwrap(),
            b"ui-v2"
        );
        assert!(target.join("new.dll").is_file());
        assert!(!target.join("old.dll").exists());
        assert!(!target.join(UPGRADE_JOURNAL_NAME).exists());
        let backups = installer_artifacts(&target)
            .into_iter()
            .filter(|name| name.contains(".ferro-backup-"))
            .collect::<Vec<_>>();
        assert_eq!(backups.len(), 1, "the locked backup should have been left");

        install_files(&v2, &target, &source, "0.2.0", &mut progress)
            .expect("the next setup run should clean the leftover backup");
        assert_no_installer_artifacts(&target);
        let manifest = crate::manifest::read_manifest(&target).unwrap().unwrap();
        assert_eq!(manifest.version, "0.2.0");

        std::fs::remove_dir_all(target).unwrap();
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn install_lock_rejects_a_concurrent_setup() {
        let target = temp_test_dir("install-lock");
        let source = test_uninstaller();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel();
        let holder_target = target.clone();
        let holder = std::thread::spawn(move || {
            let canonical = validate_install_dir(&holder_target).unwrap();
            let lock = InstallLock::acquire(&canonical);
            ready_tx.send(lock.is_ok()).unwrap();
            let Ok(_lock) = lock else {
                return;
            };
            let _ = stop_rx.recv();
        });
        assert!(
            ready_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
            "the first setup thread should acquire the install lock"
        );

        let payload = vec![entry("ferro-ui.exe", "ui")];
        let mut progress = |_: &str, _: usize, _: usize| {};
        let result = install_files(&payload, &target, &source, "0.1.0", &mut progress);
        stop_tx.send(()).unwrap();
        holder.join().unwrap();
        let error = result.unwrap_err();
        assert!(
            format!("{error:#}").contains("another Ferro setup operation is already running"),
            "{error:#}"
        );
        assert!(!target.join("ferro-ui.exe").exists());

        remove_tree_if_present(&target);
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn rollback_uses_the_actual_backup_rename_result() {
        let target = temp_test_dir("rename-result-rollback");
        std::fs::create_dir_all(&target).unwrap();
        let secure = SecureDir::create_or_open(&target).unwrap();
        std::fs::write(target.join("foo.dll"), b"old").unwrap();
        let staged = secure.write_temp_file("foo.dll", b"new").unwrap();
        let mut journal = UpgradeJournal {
            format: UPGRADE_JOURNAL_FORMAT,
            state: UpgradeJournalState::Switching,
            id: "test".to_string(),
            entries: vec![UpgradeJournalEntry {
                target: "foo.dll".to_string(),
                staged: Some(staged),
                backup: ".ferro-backup-test-0.tmp".to_string(),
                had_target: true,
            }],
            old_manifest: None,
            new_manifest: InstallManifest {
                version: "0.2.0".to_string(),
                files: vec!["foo.dll".to_string()],
            },
        };
        write_upgrade_journal(&secure, &journal).unwrap();

        // The target disappears after the preflight journal was written but before the switch.
        std::fs::remove_file(target.join("foo.dll")).unwrap();
        switch_files(&secure, &mut journal, None).unwrap();
        assert!(!journal.entries[0].had_target);
        let persisted = read_upgrade_journal(&secure).unwrap().unwrap();
        assert!(!persisted.entries[0].had_target);
        assert_eq!(std::fs::read(target.join("foo.dll")).unwrap(), b"new");

        rollback_journal(&secure, &journal).unwrap();
        assert!(!target.join("foo.dll").exists());
        assert_no_installer_artifacts(&target);

        std::fs::remove_dir_all(target).unwrap();
    }

    #[test]
    fn running_process_is_detected_after_its_image_is_renamed() {
        let target = temp_test_dir("running-renamed-image");
        std::fs::create_dir_all(&target).unwrap();
        let ping = PathBuf::from(std::env::var_os("windir").unwrap())
            .join("System32")
            .join("ping.exe");
        let helper = target.join("ferro-ui.exe");
        std::fs::copy(&ping, &helper).unwrap();
        let mut child = std::process::Command::new(&helper)
            .args(["127.0.0.1", "-n", "4"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();

        let error = refuse_running_from_target(&target).unwrap_err();
        assert!(
            format!("{error:#}").contains("currently running from this installation"),
            "{error:#}"
        );
        std::fs::rename(&helper, target.join(".ferro-backup-running-0.tmp")).unwrap();
        let error = refuse_running_from_target(&target).unwrap_err();
        assert!(
            format!("{error:#}").contains("currently running from this installation"),
            "{error:#}"
        );

        child.wait().unwrap();
        std::fs::remove_dir_all(target).unwrap();
    }
}
