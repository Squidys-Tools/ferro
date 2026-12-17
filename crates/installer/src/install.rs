use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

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
use crate::processes::{ProcessEntry, scan_processes};
use crate::registry;
use crate::restart_manager::{RESTART_MANAGER_MAX_PATH, processes_using_files};
use crate::shortcuts;
use crate::util::{string_from_wide, wide, wide_path};
use crate::winfs::{DeleteFileOutcome, SecureDir, is_backup_file_name, is_write_temp_file_name};

/// Progress callbacks receive a label plus completed/total units. A zero total is a status-only
/// update: progress bars should not move for it.
pub type Progress<'a> = dyn FnMut(&str, usize, usize) + 'a;

pub const UPGRADE_JOURNAL_WAIT_MESSAGE: &str =
    "Waiting for a scanner to release upgrade journal files";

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

fn write_manifest_value_secure_with_retry(
    secure: &SecureDir,
    manifest: &InstallManifest,
    budget: TransientRetryBudget,
) -> Result<()> {
    retry_transient_sharing(budget, || write_manifest_value_secure(secure, manifest))
}

const UPGRADE_JOURNAL_NAME: &str = ".ferro-upgrade.json";
const UPGRADE_JOURNAL_GENERATION_PREFIX: &str = ".ferro-upgrade-";
const UPGRADE_JOURNAL_GENERATION_SUFFIX: &str = ".json";
const UPGRADE_JOURNAL_GENERATION_WIDTH: usize = 6;
const UPGRADE_JOURNAL_FORMAT: u32 = 1;

const TRANSIENT_RETRY_TIMEOUT: Duration = Duration::from_secs(15);
const TRANSIENT_RETRY_INITIAL_DELAY: Duration = Duration::from_millis(100);
const TRANSIENT_RETRY_MAX_DELAY: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TransientRetryBudget {
    timeout: Duration,
}

impl TransientRetryBudget {
    fn production() -> Self {
        Self {
            timeout: TRANSIENT_RETRY_TIMEOUT,
        }
    }
}

struct TransientRetry {
    deadline: Instant,
    delay: Duration,
}

impl TransientRetry {
    fn start(budget: TransientRetryBudget) -> Self {
        Self {
            deadline: Instant::now() + budget.timeout,
            delay: TRANSIENT_RETRY_INITIAL_DELAY,
        }
    }

    fn wait(&mut self) -> bool {
        let now = Instant::now();
        if now >= self.deadline {
            return false;
        }
        let remaining = self.deadline.saturating_duration_since(now);
        std::thread::sleep(self.delay.min(remaining));
        self.delay = (self.delay * 2).min(TRANSIENT_RETRY_MAX_DELAY);
        true
    }
}

fn is_transient_sharing_failure(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| matches!(error.raw_os_error(), Some(5 | 32 | 33)))
    })
}

fn retry_transient_sharing<T>(
    budget: TransientRetryBudget,
    mut operation: impl FnMut() -> Result<T>,
) -> Result<T> {
    let mut retry = TransientRetry::start(budget);
    loop {
        match operation() {
            Err(error) if is_transient_sharing_failure(&error) => {
                if retry.wait() {
                    continue;
                }
                return Err(error);
            }
            result => return result,
        }
    }
}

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

fn upgrade_journal_generation_name(generation: u64) -> String {
    if generation == 0 {
        return UPGRADE_JOURNAL_NAME.to_string();
    }
    format!(
        "{UPGRADE_JOURNAL_GENERATION_PREFIX}{generation:0UPGRADE_JOURNAL_GENERATION_WIDTH$}{UPGRADE_JOURNAL_GENERATION_SUFFIX}"
    )
}

fn parse_upgrade_journal_name(name: &str) -> Option<u64> {
    if name == UPGRADE_JOURNAL_NAME {
        return Some(0);
    }
    let digits = name
        .strip_prefix(UPGRADE_JOURNAL_GENERATION_PREFIX)?
        .strip_suffix(UPGRADE_JOURNAL_GENERATION_SUFFIX)?;
    if digits.is_empty() || !digits.bytes().all(|unit| unit.is_ascii_digit()) {
        return None;
    }
    let generation = digits.parse::<u64>().ok()?;
    if generation == 0 || upgrade_journal_generation_name(generation) != name {
        return None;
    }
    Some(generation)
}

fn upgrade_journal_generations(secure: &SecureDir) -> Result<Vec<u64>> {
    let mut generations: Vec<u64> = secure
        .root_entry_names()?
        .into_iter()
        .filter_map(|name| parse_upgrade_journal_name(&name))
        .collect();
    generations.sort_unstable();
    Ok(generations)
}

fn read_upgrade_journal_with_generation(
    secure: &SecureDir,
) -> Result<Option<(u64, UpgradeJournal)>> {
    let generations = upgrade_journal_generations(secure)?;
    let Some(generation) = generations.last().copied() else {
        return Ok(None);
    };
    let name = upgrade_journal_generation_name(generation);
    let Some(bytes) = secure.read_file(&name)? else {
        bail!("upgrade journal {name} disappeared while setup was reading it");
    };
    let text =
        String::from_utf8(bytes).with_context(|| format!("upgrade journal {name} is not UTF-8"))?;
    let journal: UpgradeJournal = serde_json::from_str(&text)
        .with_context(|| format!("upgrade journal {name} is invalid"))?;
    validate_upgrade_journal(&journal)?;
    Ok(Some((generation, journal)))
}

#[cfg(test)]
fn read_upgrade_journal(secure: &SecureDir) -> Result<Option<UpgradeJournal>> {
    Ok(read_upgrade_journal_with_generation(secure)?.map(|(_, journal)| journal))
}

/// Publishes the next journal generation without replacing any existing file.
///
/// Generations are the ordering mechanism for crash recovery: the legacy `.ferro-upgrade.json`
/// file written by older installers is generation zero, and every write by this installer creates
/// the next numbered file. Each generation is fully written and flushed under a temporary name and
/// then published with a no-replace rename. A crash can therefore leave an incomplete temporary
/// file, but never a partially written generation. Because the newest visible generation is always
/// complete, an invalid newest generation is corruption and reading fails closed instead of
/// falling back to an older state that could resurrect superseded recovery decisions.
fn write_upgrade_journal(secure: &SecureDir, journal: &UpgradeJournal) -> Result<()> {
    let text =
        serde_json::to_string_pretty(journal).context("couldn't serialize the upgrade journal")?;
    let generations = upgrade_journal_generations(secure)?;
    let generation = generations
        .last()
        .copied()
        .unwrap_or(0)
        .checked_add(1)
        .context("upgrade journal generation counter overflowed")?;
    let name = upgrade_journal_generation_name(generation);
    secure.write_new_file(&name, text.as_bytes())
}

#[derive(Debug)]
struct UpgradeJournalCleanupStop {
    message: String,
    transient: bool,
    not_deletable: bool,
}

#[derive(Debug)]
struct UpgradeJournalCleanupOutcome {
    warnings: Vec<String>,
    stop: Option<UpgradeJournalCleanupStop>,
}

impl UpgradeJournalCleanupOutcome {
    fn transiently_stopped(&self) -> bool {
        self.stop.as_ref().is_some_and(|stop| stop.transient)
    }
}

/// Deletes journal generations oldest-first and stops at the first failure. This ordering is the
/// invariant that makes leftovers safe: whenever any generation cannot be removed, every newer
/// generation is left in place too, so the highest-numbered survivor still describes the latest
/// recovery decision. A leftover can repeat an idempotent rollback or roll-forward on the next
/// setup run, but it can never resurrect an older decision after a newer one was deleted.
fn cleanup_upgrade_journals_once(secure: &SecureDir) -> UpgradeJournalCleanupOutcome {
    let generations = match upgrade_journal_generations(secure) {
        Ok(generations) => generations,
        Err(error) => {
            let message = format!("couldn't list upgrade journal generations: {error:#}");
            return UpgradeJournalCleanupOutcome {
                warnings: vec![format!("{message}; setup will finish cleanup later")],
                stop: Some(UpgradeJournalCleanupStop {
                    transient: is_transient_sharing_failure(&error),
                    message,
                    not_deletable: false,
                }),
            };
        }
    };
    cleanup_upgrade_journal_generations_once(secure, &generations)
}

fn cleanup_upgrade_journal_generations_once(
    secure: &SecureDir,
    generations: &[u64],
) -> UpgradeJournalCleanupOutcome {
    let mut outcome = UpgradeJournalCleanupOutcome {
        warnings: Vec::new(),
        stop: None,
    };
    for generation in generations {
        let name = upgrade_journal_generation_name(*generation);
        match secure.delete_file_or_link(&name) {
            Ok(DeleteFileOutcome::Deleted | DeleteFileOutcome::Missing) => {}
            Ok(DeleteFileOutcome::NotDeletable) => {
                let message = format!("upgrade journal {name} is not a deletable file");
                outcome.warnings.push(format!(
                    "{message}; cleanup stopped so newer journal state stays visible"
                ));
                outcome.stop = Some(UpgradeJournalCleanupStop {
                    message,
                    transient: false,
                    not_deletable: true,
                });
                break;
            }
            Err(error) => {
                let transient = is_transient_sharing_failure(&error);
                let message = format!("couldn't remove upgrade journal {name}: {error:#}");
                outcome
                    .warnings
                    .push(format!("{message}; setup will finish cleanup later"));
                outcome.stop = Some(UpgradeJournalCleanupStop {
                    message,
                    transient,
                    not_deletable: false,
                });
                break;
            }
        }
    }
    outcome
}

fn cleanup_upgrade_journals(secure: &SecureDir) -> Vec<String> {
    cleanup_upgrade_journals_once(secure).warnings
}

fn cleanup_upgrade_journals_with_retry(
    secure: &SecureDir,
    budget: TransientRetryBudget,
    progress: &mut Progress<'_>,
) -> UpgradeJournalCleanupOutcome {
    let mut outcome = cleanup_upgrade_journals_once(secure);
    if !outcome.transiently_stopped() {
        return outcome;
    }

    progress(UPGRADE_JOURNAL_WAIT_MESSAGE, 0, 0);
    let mut retry = TransientRetry::start(budget);
    while outcome.transiently_stopped() && retry.wait() {
        outcome = cleanup_upgrade_journals_once(secure);
    }
    if outcome.stop.is_none() {
        progress("Upgrade journal files removed", 0, 0);
    }
    outcome
}

fn backup_path(target: &str, id: &str, index: usize) -> String {
    let name = format!(".ferro-backup-{id}-{index}.tmp");
    if let Some((parent, _)) = target.rsplit_once('/') {
        format!("{parent}/{name}")
    } else {
        name
    }
}

fn utf16_units_text(text: &str) -> usize {
    wide(text).len() - 1
}

fn utf16_units_path(path: &Path) -> usize {
    wide_path(path).len() - 1
}

fn decimal_digits(mut value: usize) -> usize {
    let mut digits = 1;
    while value >= 10 {
        value /= 10;
        digits += 1;
    }
    digits
}

const TRANSACTION_ID_UNITS: usize = 10 + 1 + 16;

fn backup_leaf_units(index_digits: usize) -> usize {
    ".ferro-backup-".len() + TRANSACTION_ID_UNITS + 1 + index_digits + ".tmp".len()
}

fn restart_manager_backup_path_units(target: &Path, relative: &str, index_digits: usize) -> usize {
    let relative_units = utf16_units_text(relative);
    let leaf = relative.rsplit('/').next().unwrap_or(relative);
    let parent_units = relative_units - utf16_units_text(leaf);
    utf16_units_path(target) + 1 + parent_units + backup_leaf_units(index_digits)
}

fn longest_restart_manager_backup_path_units(target: &Path, files: &[String]) -> usize {
    let index_digits = decimal_digits(files.len().saturating_sub(1));
    files
        .iter()
        .map(|file| restart_manager_backup_path_units(target, file, index_digits))
        .max()
        .unwrap_or(0)
}

fn has_existing_install_file(target: &Path, files: &[String]) -> bool {
    target.join(MANIFEST_NAME).is_file()
        || files
            .iter()
            .any(|file| install_relative_path(target, file).is_file())
}

/// Restart Manager cannot inspect paths past the legacy Win32 limit, even in verbatim form. A
/// fresh long install appears to succeed because there are no files to register yet, then every
/// later upgrade and uninstall fails permanently. Reject that target before creating the install
/// folder or writing a single payload file. Existing installs are not rejected here: they are
/// inspected through 8.3 aliases when possible, and otherwise fail with remediation before any
/// file transaction starts.
fn ensure_fresh_install_restart_manager_compatible(target: &Path, files: &[String]) -> Result<()> {
    if has_existing_install_file(target, files) {
        return Ok(());
    }
    let required = longest_restart_manager_backup_path_units(target, files);
    if required <= RESTART_MANAGER_MAX_PATH {
        return Ok(());
    }
    bail!(
        "install location {} is too long for Windows Restart Manager: upgrade backup paths there can be {} characters long, but Restart Manager accepts at most {} characters (MAX_PATH - 1). Choose a shorter install folder.",
        target.display(),
        required,
        RESTART_MANAGER_MAX_PATH
    )
}

fn new_transaction_id() -> String {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let id = format!("{:010}-{timestamp:016x}", std::process::id());
    debug_assert_eq!(id.len(), TRANSACTION_ID_UNITS);
    id
}

/// Refuses processes that Restart Manager reports as using files setup is about to replace or
/// remove. The registered file set contains the live transaction/manifest paths and every
/// `.ferro-backup-*.tmp` currently inside the install root, so an executable whose image was moved
/// aside is still resolved to the real process ID. This deliberately does not infer owners from
/// executable basenames or sharing-mode probes: either Restart Manager names the process or setup
/// fails closed with its error. A process can still start after this preflight; Windows permits
/// late-running images to be renamed aside, so setup treats their undeletable backups as deferred
/// cleanup rather than failing the committed upgrade. Setup never terminates another process.
fn refuse_running_from_target(
    secure: &SecureDir,
    file_candidates: &BTreeSet<String>,
) -> Result<()> {
    let entries = scan_processes()?;
    let excluded = process_exclusions(&entries, secure.path(), std::process::id());
    let running = running_install_processes(secure, file_candidates, &entries, &excluded)?;
    if running.is_empty() {
        return Ok(());
    }
    bail!(
        "Ferro is currently running from this installation: {}. Close it, then run setup again.",
        running.join("; ")
    )
}

/// The temporary uninstaller copy is a child of the real uninstall.exe it replaces. That parent
/// can still be inside the install tree for a few moments after spawning the copy, so exclude it
/// by PID. Do not exclude arbitrary parents: if Ferro ever starts setup itself, a ferro-ui.exe
/// parent must still block the upgrade.
fn process_exclusions(entries: &[ProcessEntry], target: &Path, current_pid: u32) -> BTreeSet<u32> {
    let mut excluded = BTreeSet::from([current_pid]);
    let Some(current) = entries.iter().find(|entry| entry.pid == current_pid) else {
        return excluded;
    };
    let parent_pid = current.parent_pid;
    let parent_is_uninstaller = entries
        .iter()
        .find(|entry| entry.pid == parent_pid)
        .and_then(|entry| entry.image.as_deref())
        .is_some_and(|image| same_process_path(image, &target.join(UNINSTALLER_NAME)));
    if parent_is_uninstaller {
        excluded.insert(parent_pid);
    }
    excluded
}

fn running_install_processes(
    secure: &SecureDir,
    file_candidates: &BTreeSet<String>,
    entries: &[ProcessEntry],
    excluded: &BTreeSet<u32>,
) -> Result<Vec<String>> {
    let resources = restart_manager_resources(secure, file_candidates)?;
    let users = processes_using_files(&resources)?;
    let mut running = Vec::new();
    for process in users {
        if excluded.contains(&process.pid) {
            continue;
        }
        let label = entries
            .iter()
            .find(|entry| entry.pid == process.pid)
            .and_then(|entry| entry.image.as_ref())
            .map(|image| image.display().to_string())
            .unwrap_or_else(|| {
                if process.app_name.is_empty() {
                    "an inaccessible process".to_string()
                } else {
                    process.app_name.clone()
                }
            });
        running.push(format!("{label} (pid {})", process.pid));
    }
    running.sort();
    running.dedup();
    Ok(running)
}

fn restart_manager_resources(
    secure: &SecureDir,
    file_candidates: &BTreeSet<String>,
) -> Result<Vec<PathBuf>> {
    let mut relative = BTreeSet::new();
    for file in file_candidates {
        if secure.plain_file_exists(file)? {
            relative.insert(file.clone());
        }
    }
    relative.extend(secure.installer_backup_files()?);
    Ok(relative
        .into_iter()
        .map(|file| install_relative_path(secure.path(), &file))
        .collect())
}

fn install_relative_path(root: &Path, relative: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    for part in relative.split('/') {
        path.push(part);
    }
    path
}

fn ensure_files_replaceable(secure: &SecureDir, targets: &BTreeSet<String>) -> Result<()> {
    for file in targets.iter().map(String::as_str).chain([MANIFEST_NAME]) {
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

fn rollback_journal(secure: &SecureDir, journal: &UpgradeJournal) -> Result<Vec<String>> {
    rollback_journal_impl(secure, journal, None)
}

fn rollback_journal_impl(
    secure: &SecureDir,
    journal: &UpgradeJournal,
    failure: Option<FailureInjection>,
) -> Result<Vec<String>> {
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
    Ok(cleanup_upgrade_journals(secure))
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
    warnings.extend(cleanup_upgrade_journals(secure));
    cleanup_empty_dirs(
        secure,
        journal.entries.iter().map(|entry| entry.target.as_str()),
    );
    warnings
}

fn canonical_manifest(manifest: &InstallManifest) -> InstallManifest {
    let mut canonical = manifest.clone();
    canonical.files.sort();
    canonical.files.dedup();
    canonical
}

fn same_manifest(left: Option<&InstallManifest>, right: Option<&InstallManifest>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => canonical_manifest(left) == canonical_manifest(right),
        _ => false,
    }
}

const MANIFEST_CONFLICT_MESSAGE: &str = "the installation was changed by another installer; uninstall Ferro (Settings > Apps, or `ferro-setup.exe /uninstall`) and install again — your data folder is kept";

#[derive(Debug)]
struct UpgradeJournalManifestConflict {
    live_manifest: Option<InstallManifest>,
    old_manifest: Option<InstallManifest>,
    new_manifest: InstallManifest,
}

impl UpgradeJournalManifestConflict {
    fn removal_files(&self) -> Vec<String> {
        let mut files = BTreeSet::new();
        for manifest in [self.live_manifest.as_ref(), self.old_manifest.as_ref()]
            .into_iter()
            .flatten()
        {
            files.extend(manifest.files.iter().cloned());
        }
        files.extend(self.new_manifest.files.iter().cloned());
        files.into_iter().collect()
    }
}

impl std::fmt::Display for UpgradeJournalManifestConflict {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(MANIFEST_CONFLICT_MESSAGE)
    }
}

impl std::error::Error for UpgradeJournalManifestConflict {}

fn upgrade_journal_manifest_conflict(
    error: &anyhow::Error,
) -> Option<&UpgradeJournalManifestConflict> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<UpgradeJournalManifestConflict>())
}

// Manifest equality is the consistency check; an older pre-generations installer interleaving is
// out of scope because no pre-generations Ferro installer was ever released. If the live manifest
// is not one the newest journal state can explain, recovery cannot prove whether rolling back or
// rolling forward is correct, so it refuses and leaves the journal in place instead of guessing or
// discarding it.
fn ensure_journal_manifest_consistent(
    live: &Option<InstallManifest>,
    journal: &UpgradeJournal,
) -> Result<()> {
    let live_is_old = same_manifest(live.as_ref(), journal.old_manifest.as_ref());
    let live_is_new = same_manifest(live.as_ref(), Some(&journal.new_manifest));
    let consistent = match journal.state {
        UpgradeJournalState::Switching | UpgradeJournalState::RollingBack => live_is_old,
        UpgradeJournalState::FilesSwitched => live_is_old || live_is_new,
    };
    if consistent {
        return Ok(());
    }

    Err(UpgradeJournalManifestConflict {
        live_manifest: live.clone(),
        old_manifest: journal.old_manifest.clone(),
        new_manifest: journal.new_manifest.clone(),
    }
    .into())
}

fn recover_interrupted_upgrade(secure: &SecureDir) -> Result<Vec<String>> {
    recover_interrupted_upgrade_with_retry(secure, TransientRetryBudget::production())
}

fn recover_interrupted_upgrade_with_retry(
    secure: &SecureDir,
    retry_budget: TransientRetryBudget,
) -> Result<Vec<String>> {
    let Some((_generation, journal)) = read_upgrade_journal_with_generation(secure)? else {
        return Ok(Vec::new());
    };
    let live = read_manifest_secure(secure)
        .context("couldn't verify the live install manifest before journal recovery")?;
    ensure_journal_manifest_consistent(&live, &journal)?;
    match journal.state {
        UpgradeJournalState::Switching | UpgradeJournalState::RollingBack => {
            rollback_journal(secure, &journal)
                .context("couldn't finish restoring the previous installation")
        }
        UpgradeJournalState::FilesSwitched => {
            if !same_manifest(live.as_ref(), Some(&journal.new_manifest)) {
                write_manifest_value_secure_with_retry(secure, &journal.new_manifest, retry_budget)
                    .context("couldn't finish writing the install manifest")?;
            }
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
        Ok(warnings) if warnings.is_empty() => {
            anyhow!("{error:#}\nThe previous installation was restored.")
        }
        Ok(warnings) => anyhow!(
            "{error:#}\nThe previous installation was restored.\nCleanup warnings: {}",
            warnings.join("; ")
        ),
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
fn hold_file_for_test(secure: &SecureDir, relative: &str) -> Option<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

    let mut path = secure.path().to_path_buf();
    for part in relative.split('/') {
        path.push(part);
    }
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)
        .ok()
}

#[cfg(test)]
fn hold_backup_for_test(secure: &SecureDir, backup: &str) -> Option<std::fs::File> {
    hold_file_for_test(secure, backup)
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
    let mut files: Vec<String> = payload.iter().map(|entry| entry.path.clone()).collect();
    files.push(UNINSTALLER_NAME.to_string());
    files.sort();
    files.dedup();
    ensure_fresh_install_restart_manager_compatible(target, &files)?;
    let transaction_id = new_transaction_id();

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

    ensure_files_replaceable(&secure, &transaction_targets)?;
    refuse_running_from_target(&secure, &transaction_targets)?;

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

    if let Err(error) = ensure_files_replaceable(&secure, &transaction_targets)
        .and_then(|()| refuse_running_from_target(&secure, &transaction_targets))
    {
        cleanup_staged_paths(&secure, &staged, &transaction_targets);
        return Err(error);
    }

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

fn uninstall_file_candidates(secure: &SecureDir, target: &Path) -> BTreeSet<String> {
    let mut candidates = BTreeSet::from([
        "ferro.exe".to_string(),
        "ferro-ui.exe".to_string(),
        UNINSTALLER_NAME.to_string(),
    ]);
    // files_for_uninstall also covers the registered-install fallback, where a missing or broken
    // manifest means the embedded payload list is the authoritative set of installed files.
    if let Ok(files) = files_for_uninstall(secure, target) {
        candidates.extend(files);
    }
    candidates
}

pub fn uninstall_now(target: &Path, delete_data: bool, progress: &mut Progress<'_>) -> Result<()> {
    uninstall_now_impl(
        target,
        delete_data,
        progress,
        TransientRetryBudget::production(),
    )
}

fn uninstall_now_impl(
    target: &Path,
    delete_data: bool,
    progress: &mut Progress<'_>,
    retry_budget: TransientRetryBudget,
) -> Result<()> {
    let target = validate_install_dir(target)?;
    let _lock = InstallLock::acquire(&target)?;
    let secure = SecureDir::open_for_removal(&target)?;
    let target = secure.path().to_path_buf();
    let file_candidates = uninstall_file_candidates(&secure, &target);
    refuse_running_from_target(&secure, &file_candidates)?;
    let conflicted_files = match recover_interrupted_upgrade_with_retry(&secure, retry_budget) {
        Ok(_) => None,
        Err(error) => match upgrade_journal_manifest_conflict(&error) {
            // Recovery cannot choose between the old and new installation here, but uninstall does
            // not need to choose: it removes every file either manifest set could have installed.
            Some(conflict) => Some(conflict.removal_files()),
            None => return Err(error),
        },
    };
    let cleanup = secure
        .cleanup_installer_temps()
        .context("couldn't clean installer temporary files")?;
    cleanup_empty_dirs(&secure, cleanup.removed_files.iter().map(String::as_str));
    let journal_cleanup = cleanup_upgrade_journals_with_retry(&secure, retry_budget, progress);
    if !upgrade_journal_generations(&secure)?.is_empty() {
        match journal_cleanup.stop.as_ref() {
            Some(stop) if stop.transient => bail!(
                "{}; a scanner or another program is still holding the file. Wait a few seconds, then run uninstall again. The installation was left in place so a later uninstall can finish cleanup.",
                stop.message
            ),
            Some(stop) if stop.not_deletable => bail!(
                "{}; the installation was left in place because a journal generation is not a file setup can remove",
                stop.message
            ),
            Some(stop) => bail!(
                "{}; the installation was left in place because setup cannot safely remove its upgrade journals",
                stop.message
            ),
            None => bail!(
                "upgrade journal generations reappeared while setup was cleaning them; the installation was left in place so a later uninstall can finish cleanup"
            ),
        }
    }

    let remove_registry_entry = registry::registered_install_matches(&target);
    let files = match conflicted_files {
        Some(files) => {
            let candidates: BTreeSet<String> = files.iter().cloned().collect();
            refuse_running_from_target(&secure, &candidates)?;
            files
        }
        None => files_for_uninstall(&secure, &target)?,
    };

    // The launcher's in-app updater keeps downloads, the staged payload and its journal in `.ferro-update` and
    // leaves `<file>.old-<stamp>` copies until a new version has started. Neither is in the manifest, so remove
    // them too or the folder never becomes empty. A copy still locked by an exiting process only stays behind.
    let _ = secure.remove_in_app_update_leftovers();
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
    use crate::install_lock::with_lock_base_override_for_tests;
    use crate::testutil::temp_test_dir;
    use crate::util::create_junction;

    fn entry(path: &str, data: &str) -> PayloadEntry {
        PayloadEntry {
            path: path.to_string(),
            data: data.as_bytes().to_vec(),
        }
    }

    #[test]
    fn in_app_update_leftovers_are_removed_without_following_links() {
        let root = temp_test_dir("in-app-leftovers");
        let target = root.join("Ferro");
        let outside = root.join("outside");
        std::fs::create_dir_all(target.join(".ferro-update").join("ready").join("licenses")).unwrap();
        std::fs::create_dir_all(target.join("licenses")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep.txt"), "not ferro's").unwrap();
        std::fs::write(outside.join("keep.exe.old-1"), "not ferro's either").unwrap();
        std::fs::write(target.join(".ferro-update").join("swap.json"), "{}").unwrap();
        std::fs::write(target.join(".ferro-update").join("ready").join("licenses").join("a.txt"), "x").unwrap();
        create_junction(&target.join(".ferro-update").join("escape"), &outside);
        create_junction(&target.join("linked"), &outside);
        std::fs::write(target.join("ferro.exe"), "new").unwrap();
        std::fs::write(target.join("ferro.exe.old-1733670000123"), "old").unwrap();
        std::fs::write(target.join("licenses").join("a.txt.old-5"), "old").unwrap();
        std::fs::write(target.join("notes.old-draft"), "not an update leftover").unwrap();

        let secure = SecureDir::open_for_removal(&target).unwrap();
        let warnings = secure.remove_in_app_update_leftovers();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(!target.join(".ferro-update").exists());
        assert!(!target.join("ferro.exe.old-1733670000123").exists());
        assert!(!target.join("licenses").join("a.txt.old-5").exists());
        assert!(target.join("ferro.exe").exists());
        assert!(target.join("notes.old-draft").exists());
        // Nothing behind a junction is touched.
        assert!(outside.join("keep.txt").exists());
        assert!(outside.join("keep.exe.old-1").exists());
        drop(secure);
        let _ = std::fs::remove_dir(target.join("linked"));
        let _ = std::fs::remove_dir_all(root);
    }

    fn test_uninstaller() -> PathBuf {
        let path = temp_test_dir("source").join("setup.exe");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"tiny uninstaller").unwrap();
        path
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

    struct ChildGuard(std::process::Child);

    impl ChildGuard {
        fn id(&self) -> u32 {
            self.0.id()
        }

        fn stop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn spawn_test_image(image: &Path) -> ChildGuard {
        let child = std::process::Command::new(image)
            .args(["127.0.0.1", "-n", "30"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        ChildGuard(child)
    }

    fn copy_ping_as(path: &Path) {
        let ping = PathBuf::from(std::env::var_os("windir").unwrap())
            .join("System32")
            .join("ping.exe");
        std::fs::copy(&ping, path).unwrap();
    }

    fn test_lock_base(root: &Path) -> PathBuf {
        root.join("locks root").join("Ferro Setup").join("locks")
    }

    fn verbatim_path(path: &Path) -> PathBuf {
        let mut text = String::new();
        for unit in [92u8, 92, 63, 92] {
            text.push(char::from(unit));
        }
        text.push_str(&path.as_os_str().to_string_lossy());
        PathBuf::from(text)
    }

    fn long_test_target(root: &Path) -> PathBuf {
        verbatim_path(&root.join("a".repeat(190)).join("Ferro"))
    }

    fn cleanup_long_test_target(root: &Path, target: &Path) {
        let _ = std::fs::remove_dir_all(target);
        if let Some(parent) = target.parent() {
            let _ = std::fs::remove_dir(parent);
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn restart_manager_length_boundary_uses_fixed_width_transaction_overhead() {
        let files = vec!["ferro-ui.exe".to_string(), UNINSTALLER_NAME.to_string()];
        let index_digits = decimal_digits(files.len().saturating_sub(1));
        let transaction_id = new_transaction_id();
        assert_eq!(transaction_id.len(), TRANSACTION_ID_UNITS);
        assert!(
            transaction_id[..10]
                .bytes()
                .all(|unit| unit.is_ascii_digit()),
            "the process id portion must be fixed-width decimal: {transaction_id}"
        );
        assert_eq!(transaction_id.as_bytes()[10], b'-');
        assert!(
            transaction_id[11..]
                .bytes()
                .all(|unit| unit.is_ascii_hexdigit()),
            "the timestamp portion must be fixed-width hexadecimal: {transaction_id}"
        );
        let widest_leaf = backup_path("ferro-ui.exe", &transaction_id, files.len() - 1);
        assert_eq!(
            utf16_units_text(&widest_leaf),
            backup_leaf_units(index_digits),
            "the budget must match the real widest backup leaf"
        );

        let target_units = RESTART_MANAGER_MAX_PATH - 1 - backup_leaf_units(index_digits);
        let accepted = PathBuf::from(format!(r"C:\{}", "a".repeat(target_units - 3)));
        assert_eq!(utf16_units_path(&accepted), target_units);
        assert_eq!(
            longest_restart_manager_backup_path_units(&accepted, &files),
            RESTART_MANAGER_MAX_PATH
        );
        assert!(ensure_fresh_install_restart_manager_compatible(&accepted, &files).is_ok());

        let rejected = PathBuf::from(format!(r"C:\{}", "a".repeat(target_units - 2)));
        assert_eq!(
            longest_restart_manager_backup_path_units(&rejected, &files),
            RESTART_MANAGER_MAX_PATH + 1
        );
        let error = ensure_fresh_install_restart_manager_compatible(&rejected, &files).unwrap_err();
        assert!(format!("{error:#}").contains("260"), "{error:#}");
    }

    #[test]
    fn too_long_fresh_install_target_is_rejected_before_anything_is_written() {
        let root = temp_test_dir("fresh-long-target");
        let target = long_test_target(&root);
        let lock_base = test_lock_base(&root);
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let payload = vec![entry("ferro-ui.exe", "ui")];

        let result = with_lock_base_override_for_tests(&lock_base, || {
            install_files(&payload, &target, &source, "0.1.0", &mut progress)
        });
        let error = match result {
            Ok(_) => panic!("a too-long fresh install target must be rejected"),
            Err(error) => error,
        };
        let message = format!("{error:#}");
        assert!(message.contains("259"), "{message}");
        assert!(message.contains("MAX_PATH - 1"), "{message}");
        assert!(message.contains("shorter install folder"), "{message}");
        assert!(
            !target.exists(),
            "the rejected fresh install must not create its target"
        );
        assert!(
            target.parent().is_some_and(|parent| !parent.exists()),
            "the rejected fresh install must not create target parents"
        );
        assert!(
            !lock_base.exists(),
            "the temporary test lock tree should be empty after the lock is released"
        );

        cleanup_long_test_target(&root, &target);
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn short_junction_to_a_too_long_real_target_is_rejected_before_creation() {
        let root = temp_test_dir("junction-long-target");
        let real_parent_plain = root.join("a".repeat(190));
        let real_parent_verbatim = verbatim_path(&real_parent_plain);
        std::fs::create_dir_all(&real_parent_verbatim).unwrap();
        let link = root.join("link");
        create_junction(&link, &real_parent_plain);
        let link_target = link.join("Ferro");
        let real_target_verbatim = real_parent_verbatim.join("Ferro");
        let files = vec!["ferro-ui.exe".to_string(), UNINSTALLER_NAME.to_string()];
        assert!(
            longest_restart_manager_backup_path_units(&real_target_verbatim, &files)
                > RESTART_MANAGER_MAX_PATH,
            "the junction target must really exceed Restart Manager's limit"
        );
        let lock_base = test_lock_base(&root);
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let payload = vec![entry("ferro-ui.exe", "ui")];

        let result = with_lock_base_override_for_tests(&lock_base, || {
            install_files(&payload, &link_target, &source, "0.1.0", &mut progress)
        });
        let error = match result {
            Ok(_) => panic!("a short junction must not hide a too-long real install target"),
            Err(error) => error,
        };
        let message = format!("{error:#}");
        assert!(message.contains("259"), "{message}");
        assert!(message.contains("MAX_PATH - 1"), "{message}");
        assert!(
            !link_target.exists(),
            "the rejected install must not create the target through the junction"
        );

        std::fs::remove_dir(&link).unwrap();
        std::fs::remove_dir_all(&real_parent_verbatim).unwrap();
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn existing_long_install_uses_short_names_or_fails_closed_with_remediation() {
        let root = temp_test_dir("existing-long-install");
        let target = long_test_target(&root);
        let lock_base = test_lock_base(&root);
        std::fs::create_dir_all(&target).unwrap();
        let installed_files = vec!["ferro-ui.exe".to_string(), UNINSTALLER_NAME.to_string()];
        std::fs::write(target.join("ferro-ui.exe"), b"ui-v1").unwrap();
        std::fs::write(target.join(UNINSTALLER_NAME), b"uninstaller").unwrap();
        let manifest = manifest_text("0.1.0", &installed_files).unwrap();
        std::fs::write(target.join(MANIFEST_NAME), manifest).unwrap();
        let probe = target.join("ferro-ui.exe");
        assert!(
            crate::restart_manager::path_units(&probe) > RESTART_MANAGER_MAX_PATH,
            "test install must exceed Restart Manager's limit"
        );
        let usable_short = short_path_name(&probe)
            .filter(|short| crate::restart_manager::path_units(short) <= RESTART_MANAGER_MAX_PATH);

        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let payload = vec![entry("ferro-ui.exe", "ui-v2")];
        let result = with_lock_base_override_for_tests(&lock_base, || {
            install_files(&payload, &target, &source, "0.2.0", &mut progress)
        });

        match usable_short {
            Some(short) => {
                assert_ne!(short, probe);
                assert!(
                    result.is_ok(),
                    "an existing long install with 8.3 aliases should upgrade: {:?}",
                    result.err()
                );
                assert_eq!(
                    std::fs::read(target.join("ferro-ui.exe")).unwrap(),
                    b"ui-v2"
                );
            }
            None => {
                let error = match result {
                    Ok(_) => panic!(
                        "an existing long install without 8.3 aliases must not skip detection"
                    ),
                    Err(error) => error,
                };
                let message = format!("{error:#}");
                assert!(message.contains("259"), "{message}");
                assert!(message.contains("short 8.3"), "{message}");
                assert!(message.contains("Move the installation"), "{message}");
                assert!(message.contains("uninstall"), "{message}");
                assert_eq!(
                    std::fs::read(target.join("ferro-ui.exe")).unwrap(),
                    b"ui-v1"
                );
            }
        }

        cleanup_long_test_target(&root, &target);
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    struct DenyWriteGuard {
        path: PathBuf,
        user: String,
    }

    impl Drop for DenyWriteGuard {
        fn drop(&mut self) {
            let _ = std::process::Command::new("icacls")
                .arg(&self.path)
                .arg("/remove:d")
                .arg(&self.user)
                .status();
        }
    }

    fn deny_write_on_folder(path: &Path) -> Option<DenyWriteGuard> {
        let output = std::process::Command::new("whoami").output().ok()?;
        if !output.status.success() {
            return None;
        }
        let user = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if user.is_empty() {
            return None;
        }
        let status = std::process::Command::new("icacls")
            .arg(path)
            .arg("/deny")
            .arg(format!("{user}:(WD,AD)"))
            .status()
            .ok()?;
        if !status.success() {
            return None;
        }
        Some(DenyWriteGuard {
            path: path.to_path_buf(),
            user,
        })
    }

    #[test]
    fn upgrade_works_when_the_install_parent_is_read_only() {
        let root = temp_test_dir("read-only-parent-upgrade");
        let parent = root.join("Apps");
        let target = parent.join("Ferro");
        let lock_base = test_lock_base(&root);
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let v1 = vec![entry("ferro-ui.exe", "ui-v1")];
        with_lock_base_override_for_tests(&lock_base, || {
            install_files(&v1, &target, &source, "0.1.0", &mut progress)
        })
        .unwrap();

        let Some(_guard) = deny_write_on_folder(&parent) else {
            eprintln!("skipping read-only-parent upgrade check: couldn't apply a test-only ACL");
            remove_tree_if_present(&root);
            std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
            return;
        };
        if std::fs::File::create(parent.join("acl-probe")).is_ok() {
            let _ = std::fs::remove_file(parent.join("acl-probe"));
            eprintln!("skipping read-only-parent upgrade check: the deny ACL did not block writes");
            remove_tree_if_present(&root);
            std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
            return;
        }

        let v2 = vec![entry("ferro-ui.exe", "ui-v2")];
        let result = with_lock_base_override_for_tests(&lock_base, || {
            install_files(&v2, &target, &source, "0.2.0", &mut progress)
        });
        assert!(
            result.is_ok(),
            "locking must not need write access to the install parent: {:?}",
            result.err()
        );
        assert_eq!(
            std::fs::read(target.join("ferro-ui.exe")).unwrap(),
            b"ui-v2"
        );

        remove_tree_if_present(&root);
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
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
                if parse_upgrade_journal_name(&name).is_some()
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

    fn journal_for_test(id: &str, state: UpgradeJournalState) -> UpgradeJournal {
        UpgradeJournal {
            format: UPGRADE_JOURNAL_FORMAT,
            state,
            id: id.to_string(),
            entries: vec![UpgradeJournalEntry {
                target: "foo.dll".to_string(),
                staged: None,
                backup: ".ferro-backup-test-0.tmp".to_string(),
                had_target: true,
            }],
            old_manifest: None,
            new_manifest: InstallManifest {
                version: "0.2.0".to_string(),
                files: vec!["foo.dll".to_string()],
            },
        }
    }

    fn manifest_for_test(version: &str) -> InstallManifest {
        InstallManifest {
            version: version.to_string(),
            files: vec!["foo.dll".to_string()],
        }
    }

    fn test_retry_budget(timeout: Duration) -> TransientRetryBudget {
        TransientRetryBudget { timeout }
    }

    fn write_journal_generation_for_test(
        secure: &SecureDir,
        generation: u64,
        journal: &UpgradeJournal,
    ) {
        let text = serde_json::to_string_pretty(journal).unwrap();
        secure
            .write_new_file(
                &upgrade_journal_generation_name(generation),
                text.as_bytes(),
            )
            .unwrap();
    }

    #[test]
    fn upgrade_journal_generation_names_parse_numerically() {
        let valid = [
            (0, ".ferro-upgrade.json"),
            (1, ".ferro-upgrade-000001.json"),
            (999_999, ".ferro-upgrade-999999.json"),
            (1_000_000, ".ferro-upgrade-1000000.json"),
        ];
        for (generation, name) in valid {
            assert_eq!(upgrade_journal_generation_name(generation), name);
            assert_eq!(parse_upgrade_journal_name(name), Some(generation));
        }
        for invalid in [
            ".ferro-upgrade-000000.json",
            ".ferro-upgrade-1.json",
            ".ferro-upgrade-0000001.json",
            ".ferro-upgrade-00000a.json",
            ".ferro-upgrade-000001.json.extra",
            ".ferro-upgrade-.json",
        ] {
            assert_eq!(parse_upgrade_journal_name(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn journal_writes_use_the_next_numeric_generation() {
        let target = temp_test_dir("journal-generation-numbering");
        std::fs::create_dir_all(&target).unwrap();
        let secure = SecureDir::create_or_open(&target).unwrap();
        for generation in [1, 2, 10] {
            write_journal_generation_for_test(
                &secure,
                generation,
                &journal_for_test(
                    &format!("generation-{generation}"),
                    UpgradeJournalState::Switching,
                ),
            );
        }

        write_upgrade_journal(
            &secure,
            &journal_for_test("next", UpgradeJournalState::FilesSwitched),
        )
        .unwrap();
        assert_eq!(
            upgrade_journal_generations(&secure).unwrap(),
            vec![1, 2, 10, 11]
        );
        assert!(target.join(".ferro-upgrade-000011.json").is_file());
        let persisted = read_upgrade_journal(&secure).unwrap().unwrap();
        assert_eq!(persisted.id, "next");
        assert_eq!(persisted.state, UpgradeJournalState::FilesSwitched);

        drop(secure);
        std::fs::remove_dir_all(target).unwrap();
    }

    #[test]
    fn newest_journal_generation_wins_and_an_invalid_newest_fails_closed() {
        let target = temp_test_dir("journal-newest-valid");
        std::fs::create_dir_all(&target).unwrap();
        let secure = SecureDir::create_or_open(&target).unwrap();
        write_journal_generation_for_test(
            &secure,
            1,
            &journal_for_test("older", UpgradeJournalState::Switching),
        );
        secure
            .write_new_file(".ferro-upgrade-000002.json", b"not json")
            .unwrap();
        write_journal_generation_for_test(
            &secure,
            10,
            &journal_for_test("newer", UpgradeJournalState::FilesSwitched),
        );

        let persisted = read_upgrade_journal(&secure).unwrap().unwrap();
        assert_eq!(persisted.id, "newer");

        secure
            .write_new_file(".ferro-upgrade-000011.json", b"not json")
            .unwrap();
        let error = read_upgrade_journal(&secure).unwrap_err();
        assert!(
            format!("{error:#}").contains(".ferro-upgrade-000011.json"),
            "{error:#}"
        );

        drop(secure);
        std::fs::remove_dir_all(target).unwrap();
    }

    #[test]
    fn journal_cleanup_stops_when_a_journal_name_is_not_a_deletable_file() {
        let target = temp_test_dir("journal-cleanup-not-file");
        std::fs::create_dir_all(&target).unwrap();
        let secure = SecureDir::create_or_open(&target).unwrap();
        let first = upgrade_journal_generation_name(1);
        let second = upgrade_journal_generation_name(2);
        std::fs::create_dir(target.join(&first)).unwrap();
        write_journal_generation_for_test(
            &secure,
            2,
            &journal_for_test("newer", UpgradeJournalState::FilesSwitched),
        );

        let outcome = cleanup_upgrade_journals_once(&secure);
        let stop = outcome.stop.as_ref().expect("cleanup should stop");
        assert!(stop.not_deletable);
        assert!(!outcome.transiently_stopped());
        assert!(
            outcome
                .warnings
                .iter()
                .any(|warning| warning.contains("not a deletable file")),
            "expected a not-deletable warning, got {:?}",
            outcome.warnings
        );
        assert!(target.join(&first).is_dir());
        assert!(target.join(&second).is_file());
        assert_eq!(upgrade_journal_generations(&secure).unwrap(), vec![1, 2]);

        drop(secure);
        std::fs::remove_dir_all(target).unwrap();
    }

    #[test]
    fn journal_cleanup_continues_when_a_generation_is_already_missing() {
        let target = temp_test_dir("journal-cleanup-missing");
        std::fs::create_dir_all(&target).unwrap();
        let secure = SecureDir::create_or_open(&target).unwrap();
        let second = upgrade_journal_generation_name(2);
        write_journal_generation_for_test(
            &secure,
            2,
            &journal_for_test("newer", UpgradeJournalState::FilesSwitched),
        );

        let outcome = cleanup_upgrade_journal_generations_once(&secure, &[1, 2]);
        assert!(outcome.stop.is_none(), "{:?}", outcome.stop);
        assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
        assert!(!target.join(&second).exists());
        assert!(upgrade_journal_generations(&secure).unwrap().is_empty());

        drop(secure);
        std::fs::remove_dir_all(target).unwrap();
    }

    #[test]
    fn manifest_consistency_ignores_file_order_and_duplicates() {
        let live = InstallManifest {
            version: "0.1.0".to_string(),
            files: vec![
                "b.dll".to_string(),
                "a.dll".to_string(),
                "a.dll".to_string(),
            ],
        };
        let mut journal = journal_for_test("canonical", UpgradeJournalState::Switching);
        journal.old_manifest = Some(InstallManifest {
            version: "0.1.0".to_string(),
            files: vec!["a.dll".to_string(), "b.dll".to_string()],
        });

        ensure_journal_manifest_consistent(&Some(live), &journal)
            .expect("canonically equal manifests must not conflict");
    }

    #[test]
    fn recovery_refuses_a_stale_numbered_journal_when_a_legacy_journal_is_newer() {
        let target = temp_test_dir("journal-conflict-legacy-newer");
        std::fs::create_dir_all(&target).unwrap();
        let secure = SecureDir::create_or_open(&target).unwrap();
        let v1 = manifest_for_test("0.1.0");
        let v2 = manifest_for_test("0.2.0");
        let v3 = manifest_for_test("0.3.0");
        write_manifest_value_secure(&secure, &v3).unwrap();

        let mut numbered = journal_for_test("numbered-stale", UpgradeJournalState::FilesSwitched);
        numbered.old_manifest = Some(v1);
        numbered.new_manifest = v2;
        write_journal_generation_for_test(&secure, 1, &numbered);
        let mut legacy = journal_for_test("legacy-newer", UpgradeJournalState::Switching);
        legacy.old_manifest = Some(v3.clone());
        legacy.new_manifest = manifest_for_test("0.4.0");
        write_journal_generation_for_test(&secure, 0, &legacy);
        assert_eq!(upgrade_journal_generations(&secure).unwrap(), vec![0, 1]);

        let error = recover_interrupted_upgrade(&secure).unwrap_err();
        assert!(upgrade_journal_manifest_conflict(&error).is_some());
        assert_eq!(format!("{error:#}"), MANIFEST_CONFLICT_MESSAGE);
        assert_eq!(read_manifest_secure(&secure).unwrap(), Some(v3));
        assert!(target.join(UPGRADE_JOURNAL_NAME).is_file());
        assert!(target.join(upgrade_journal_generation_name(1)).is_file());

        drop(secure);
        std::fs::remove_dir_all(target).unwrap();
    }

    #[test]
    fn recovery_refuses_a_stale_numbered_journal_after_an_older_installer_writes_a_newer_manifest()
    {
        let target = temp_test_dir("journal-conflict-older-installer");
        std::fs::create_dir_all(&target).unwrap();
        let secure = SecureDir::create_or_open(&target).unwrap();
        let v1 = manifest_for_test("0.1.0");
        let v2 = manifest_for_test("0.2.0");
        let v3 = manifest_for_test("0.3.0");
        write_manifest_value_secure(&secure, &v3).unwrap();

        let mut numbered = journal_for_test("numbered-stale", UpgradeJournalState::FilesSwitched);
        numbered.old_manifest = Some(v1);
        numbered.new_manifest = v2;
        write_journal_generation_for_test(&secure, 1, &numbered);

        let error = recover_interrupted_upgrade(&secure).unwrap_err();
        assert!(upgrade_journal_manifest_conflict(&error).is_some());
        assert_eq!(format!("{error:#}"), MANIFEST_CONFLICT_MESSAGE);
        assert_eq!(read_manifest_secure(&secure).unwrap(), Some(v3));
        assert!(target.join(upgrade_journal_generation_name(1)).is_file());

        drop(secure);
        std::fs::remove_dir_all(target).unwrap();
    }

    #[test]
    fn recovery_refuses_when_an_existing_install_manifest_is_missing() {
        let target = temp_test_dir("journal-conflict-missing-manifest");
        std::fs::create_dir_all(&target).unwrap();
        let secure = SecureDir::create_or_open(&target).unwrap();
        let mut journal = journal_for_test("missing-manifest", UpgradeJournalState::Switching);
        journal.old_manifest = Some(manifest_for_test("0.1.0"));
        journal.new_manifest = manifest_for_test("0.2.0");
        write_journal_generation_for_test(&secure, 1, &journal);

        let error = recover_interrupted_upgrade(&secure).unwrap_err();
        assert!(upgrade_journal_manifest_conflict(&error).is_some());
        assert_eq!(format!("{error:#}"), MANIFEST_CONFLICT_MESSAGE);
        assert!(target.join(upgrade_journal_generation_name(1)).is_file());

        drop(secure);
        std::fs::remove_dir_all(target).unwrap();
    }

    #[test]
    fn write_new_file_never_replaces_an_existing_file() {
        let target = temp_test_dir("write-new-file-no-replace");
        std::fs::create_dir_all(&target).unwrap();
        let secure = SecureDir::create_or_open(&target).unwrap();
        secure.write_new_file("file.txt", b"first").unwrap();
        let error = secure.write_new_file("file.txt", b"second").unwrap_err();
        assert!(
            matches!(
                error
                    .downcast_ref::<std::io::Error>()
                    .map(|error| error.kind()),
                Some(std::io::ErrorKind::AlreadyExists)
            ) || format!("{error:#}").contains("exists"),
            "{error:#}"
        );
        assert_eq!(std::fs::read(target.join("file.txt")).unwrap(), b"first");

        drop(secure);
        std::fs::remove_dir_all(target).unwrap();
    }

    #[test]
    fn journal_write_succeeds_when_replacing_the_previous_generation_is_denied() {
        let target = temp_test_dir("journal-replace-denied");
        std::fs::create_dir_all(&target).unwrap();
        let secure = SecureDir::create_or_open(&target).unwrap();
        write_upgrade_journal(
            &secure,
            &journal_for_test("first", UpgradeJournalState::Switching),
        )
        .unwrap();
        let first_name = upgrade_journal_generation_name(1);
        let held = hold_file_for_test(&secure, &first_name).unwrap();
        assert!(
            secure.delete_file_or_link(&first_name).is_err(),
            "the test handle must make deleting or replacing the first generation impossible"
        );

        write_upgrade_journal(
            &secure,
            &journal_for_test("second", UpgradeJournalState::FilesSwitched),
        )
        .unwrap();
        let first_bytes = secure.read_file(&first_name).unwrap().unwrap();
        let first: UpgradeJournal = serde_json::from_slice(&first_bytes).unwrap();
        assert_eq!(first.id, "first");
        assert!(target.join(upgrade_journal_generation_name(2)).is_file());
        let persisted = read_upgrade_journal(&secure).unwrap().unwrap();
        assert_eq!(persisted.id, "second");

        drop(held);
        drop(secure);
        std::fs::remove_dir_all(target).unwrap();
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

    fn prepare_locked_uninstall_journal(test_name: &str) -> (PathBuf, PathBuf, std::fs::File) {
        let target = temp_test_dir(test_name);
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let payload = vec![entry("ferro-ui.exe", "ui-v1")];
        install_files(&payload, &target, &source, "0.1.0", &mut progress).unwrap();

        let secure = SecureDir::create_or_open(&target).unwrap();
        let live = read_manifest_secure(&secure).unwrap().unwrap();
        let mut journal = journal_for_test("uninstall-cleanup", UpgradeJournalState::Switching);
        journal.old_manifest = Some(live.clone());
        journal.new_manifest = live;
        journal.entries[0].target = "ferro-ui.exe".to_string();
        write_upgrade_journal(&secure, &journal).unwrap();
        let journal_name = upgrade_journal_generation_name(1);
        let held = hold_file_for_test(&secure, &journal_name).unwrap();
        assert!(
            secure.delete_file_or_link(&journal_name).is_err(),
            "the test handle must deny delete sharing"
        );
        drop(secure);
        (target, source, held)
    }

    #[test]
    fn uninstall_waits_for_a_locked_journal_generation_released_mid_wait() {
        let (target, source, held) = prepare_locked_uninstall_journal("uninstall-journal-released");
        let (waiting_tx, waiting_rx) = std::sync::mpsc::channel();
        let releaser = std::thread::spawn(move || {
            if waiting_rx.recv_timeout(Duration::from_secs(2)).is_ok() {
                std::thread::sleep(Duration::from_millis(50));
            }
            drop(held);
        });

        let mut messages = Vec::new();
        let result = {
            let mut progress = |text: &str, done: usize, total: usize| {
                if text.contains("Waiting for a scanner") {
                    assert_eq!((done, total), (0, 0));
                    let _ = waiting_tx.send(());
                }
                if text == "Upgrade journal files removed" {
                    assert_eq!((done, total), (0, 0));
                }
                messages.push(text.to_string());
            };
            uninstall_now_impl(
                &target,
                false,
                &mut progress,
                test_retry_budget(Duration::from_secs(5)),
            )
        };
        releaser.join().unwrap();
        result.unwrap();
        assert!(
            messages
                .iter()
                .any(|message| message.contains("Waiting for a scanner")),
            "uninstall should report the journal cleanup wait: {messages:?}"
        );
        assert!(
            !target.exists(),
            "the uninstall should remove the install root"
        );

        remove_tree_if_present(&target);
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn uninstall_locked_journal_generation_times_out_with_a_clear_retry_message() {
        let (target, source, held) = prepare_locked_uninstall_journal("uninstall-journal-held");
        let mut progress = |_: &str, _: usize, _: usize| {};
        let error = uninstall_now_impl(
            &target,
            false,
            &mut progress,
            test_retry_budget(Duration::from_millis(250)),
        )
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("Wait a few seconds"), "{message}");
        assert!(message.contains("run uninstall again"), "{message}");
        assert!(
            target.exists(),
            "a locked journal must leave the installation in place"
        );

        drop(held);
        remove_tree_if_present(&target);
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn uninstall_removes_every_journal_generation_after_recovery() {
        let target = temp_test_dir("uninstall-journal-generations");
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
        assert_eq!(upgrade_journal_generations(&secure).unwrap(), vec![1, 2, 3]);
        drop(secure);

        uninstall_now(&target, false, &mut progress).unwrap();
        assert!(
            !target.exists(),
            "the uninstall should remove the install root"
        );
        assert_no_installer_artifacts(&target);

        remove_tree_if_present(&target);
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn conflicted_journal_uninstall_removes_all_manifest_file_sets_and_allows_reinstall() {
        let target = temp_test_dir("journal-conflict-uninstall");
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let v1 = vec![
            entry("ferro-ui.exe", "ui-v1"),
            entry("shared.dll", "shared"),
            entry("old-only.dll", "old"),
        ];
        install_files(&v1, &target, &source, "0.1.0", &mut progress).unwrap();

        let secure = SecureDir::create_or_open(&target).unwrap();
        let old_manifest = read_manifest_secure(&secure).unwrap().unwrap();
        let mut new_files = old_manifest.files.clone();
        new_files.retain(|file| file != "old-only.dll");
        new_files.push("new-only.dll".to_string());
        let new_manifest = InstallManifest {
            version: "0.2.0".to_string(),
            files: new_files,
        };
        let mut live_files = old_manifest.files.clone();
        live_files.retain(|file| file != "old-only.dll");
        live_files.push("live-only.dll".to_string());
        let live_manifest = InstallManifest {
            version: "0.3.0".to_string(),
            files: live_files,
        };
        std::fs::write(target.join("new-only.dll"), b"new").unwrap();
        std::fs::write(target.join("live-only.dll"), b"live").unwrap();
        write_manifest_value_secure(&secure, &live_manifest).unwrap();

        let mut journal = journal_for_test("conflicted", UpgradeJournalState::FilesSwitched);
        journal.old_manifest = Some(old_manifest);
        journal.new_manifest = new_manifest;
        journal.entries[0].target = "shared.dll".to_string();
        for generation in [0, 1, 2] {
            write_journal_generation_for_test(&secure, generation, &journal);
        }
        drop(secure);

        let backup = target.join(".ferro-backup-conflict-0.tmp");
        std::fs::write(&backup, b"backup").unwrap();
        std::fs::write(target.join("user-note.txt"), b"keep me").unwrap();

        let error = install_files(
            &[entry("ferro-ui.exe", "ui-fresh")],
            &target,
            &source,
            "0.4.0",
            &mut progress,
        )
        .unwrap_err();
        assert!(upgrade_journal_manifest_conflict(&error).is_some());
        assert_eq!(format!("{error:#}"), MANIFEST_CONFLICT_MESSAGE);
        assert!(target.join("old-only.dll").is_file());

        uninstall_now(&target, false, &mut progress).unwrap();
        for file in [
            "ferro-ui.exe",
            "shared.dll",
            "old-only.dll",
            "new-only.dll",
            "live-only.dll",
            UNINSTALLER_NAME,
            MANIFEST_NAME,
        ] {
            assert!(
                !target.join(file).exists(),
                "{file} should have been removed"
            );
        }
        for artifact in [
            UPGRADE_JOURNAL_NAME.to_string(),
            upgrade_journal_generation_name(1),
            upgrade_journal_generation_name(2),
            ".ferro-backup-conflict-0.tmp".to_string(),
        ] {
            assert!(
                !target.join(&artifact).exists(),
                "{artifact} should have been removed"
            );
        }
        assert!(installer_artifacts(&target).is_empty());
        assert!(target.join("user-note.txt").is_file());

        let fresh = install_files(
            &[entry("ferro-ui.exe", "ui-fresh")],
            &target,
            &source,
            "0.4.0",
            &mut progress,
        )
        .unwrap();
        assert_eq!(fresh.upgraded_from, None);
        assert_eq!(
            std::fs::read(target.join("ferro-ui.exe")).unwrap(),
            b"ui-fresh"
        );
        assert!(target.join("user-note.txt").is_file());

        remove_tree_if_present(&target);
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn interrupted_upgrade_at_each_crash_step_recovers_from_multiple_generations() {
        let source = test_uninstaller();
        let cases = vec![
            (
                FailurePoint::CrashBackup(0),
                vec![1],
                UpgradeJournalState::Switching,
                false,
            ),
            (
                FailurePoint::CrashBackup(1),
                vec![1],
                UpgradeJournalState::Switching,
                false,
            ),
            (
                FailurePoint::CrashInstall(0),
                vec![1, 2],
                UpgradeJournalState::Switching,
                false,
            ),
            (
                FailurePoint::CrashInstall(1),
                vec![1, 2],
                UpgradeJournalState::Switching,
                false,
            ),
            (
                FailurePoint::CrashAfterFilesSwitched,
                vec![1, 2, 3],
                UpgradeJournalState::FilesSwitched,
                true,
            ),
            (
                FailurePoint::CrashAfterManifest,
                vec![1, 2, 3],
                UpgradeJournalState::FilesSwitched,
                true,
            ),
        ];

        for (point, expected_generations, expected_state, expect_new) in cases {
            let target = temp_test_dir(&format!("journal-crash-{point:?}"));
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
            assert_eq!(
                upgrade_journal_generations(&secure).unwrap(),
                expected_generations,
                "{point:?}"
            );
            let journal = read_upgrade_journal(&secure).unwrap().unwrap();
            assert_eq!(journal.state, expected_state, "{point:?}");
            recover_interrupted_upgrade(&secure).unwrap();
            drop(secure);

            if expect_new {
                assert_eq!(
                    std::fs::read(target.join("ferro-ui.exe")).unwrap(),
                    b"ui-v2"
                );
                assert!(target.join("new.dll").is_file());
                assert!(!target.join("old.dll").exists());
                let manifest = crate::manifest::read_manifest(&target).unwrap().unwrap();
                assert_eq!(manifest.version, "0.2.0");
            } else {
                assert_small_v1_intact(&target);
            }
            assert_no_installer_artifacts(&target);
            std::fs::remove_dir_all(target).unwrap();
        }
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn legacy_journal_from_an_interrupted_upgrade_is_recovered() {
        let target = temp_test_dir("legacy-journal-recovery");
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
        let first_generation = upgrade_journal_generation_name(1);
        let second_generation = upgrade_journal_generation_name(2);
        let journal_bytes = secure.read_file(&second_generation).unwrap().unwrap();
        assert_eq!(
            secure.delete_file_or_link(&first_generation).unwrap(),
            DeleteFileOutcome::Deleted
        );
        assert_eq!(
            secure.delete_file_or_link(&second_generation).unwrap(),
            DeleteFileOutcome::Deleted
        );
        secure
            .write_new_file(UPGRADE_JOURNAL_NAME, &journal_bytes)
            .unwrap();
        assert_eq!(upgrade_journal_generations(&secure).unwrap(), vec![0]);
        let legacy = read_upgrade_journal(&secure).unwrap().unwrap();
        assert_eq!(legacy.state, UpgradeJournalState::Switching);

        recover_interrupted_upgrade(&secure).unwrap();
        drop(secure);
        assert_small_v1_intact(&target);
        assert_no_installer_artifacts(&target);

        std::fs::remove_dir_all(target).unwrap();
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn recovery_finishes_journal_cleanup_after_an_old_generation_is_released() {
        let target = temp_test_dir("journal-generation-cleanup-later");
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
        let first_generation = upgrade_journal_generation_name(1);
        let held = hold_file_for_test(&secure, &first_generation).unwrap();
        let warnings = recover_interrupted_upgrade(&secure).unwrap();
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains(&first_generation)),
            "expected a journal cleanup warning, got {warnings:?}"
        );
        assert_eq!(
            upgrade_journal_generations(&secure).unwrap(),
            vec![1, 2, 3],
            "cleanup must stop at the first undeletable generation so newer state cannot be lost"
        );
        assert_eq!(
            std::fs::read(target.join("ferro-ui.exe")).unwrap(),
            b"ui-v2"
        );

        drop(held);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let _ = recover_interrupted_upgrade(&secure).unwrap();
            if upgrade_journal_generations(&secure).unwrap().is_empty() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the released journal generations should be cleaned by a later recovery run"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        drop(secure);
        assert_no_installer_artifacts(&target);

        std::fs::remove_dir_all(target).unwrap();
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn fresh_install_crash_before_manifest_recovers_with_a_missing_old_manifest() {
        let target = temp_test_dir("fresh-crash-before-manifest");
        let source = test_uninstaller();
        let mut progress = |_: &str, _: usize, _: usize| {};
        let payload = vec![entry("ferro-ui.exe", "ui")];

        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = install_files_impl(
                &payload,
                &target,
                &source,
                "0.1.0",
                &mut progress,
                Some(FailureInjection::at(FailurePoint::CrashAfterFilesSwitched)),
            );
        }));
        assert!(crashed.is_err(), "crash injection should panic");

        let secure = SecureDir::create_or_open(&target).unwrap();
        let journal = read_upgrade_journal(&secure).unwrap().unwrap();
        assert_eq!(journal.state, UpgradeJournalState::FilesSwitched);
        assert_eq!(journal.old_manifest, None);
        assert_eq!(read_manifest_secure(&secure).unwrap(), None);
        recover_interrupted_upgrade(&secure).unwrap();
        drop(secure);

        let manifest = crate::manifest::read_manifest(&target).unwrap().unwrap();
        assert_eq!(manifest.version, "0.1.0");
        assert_eq!(std::fs::read(target.join("ferro-ui.exe")).unwrap(), b"ui");
        assert_no_installer_artifacts(&target);

        std::fs::remove_dir_all(target).unwrap();
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }

    #[test]
    fn files_switched_recovery_skips_a_manifest_rewrite_when_content_already_matches() {
        let target = temp_test_dir("recovery-skips-matching-manifest");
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
        let held = hold_file_for_test(&secure, MANIFEST_NAME).unwrap();
        recover_interrupted_upgrade_with_retry(
            &secure,
            test_retry_budget(Duration::from_millis(250)),
        )
        .expect("a matching live manifest must not be rewritten while it is locked");
        drop(held);
        assert!(upgrade_journal_generations(&secure).unwrap().is_empty());
        drop(secure);

        let manifest = crate::manifest::read_manifest(&target).unwrap().unwrap();
        assert_eq!(manifest.version, "0.2.0");
        assert_no_installer_artifacts(&target);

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
        assert_eq!(
            upgrade_journal_generations(&secure).unwrap(),
            vec![1, 2, 3, 4]
        );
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
        let secure = SecureDir::create_or_open(&target).unwrap();
        assert!(upgrade_journal_generations(&secure).unwrap().is_empty());
        drop(secure);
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
    fn install_lock_rejects_a_concurrent_setup_through_a_junction() {
        let root = temp_test_dir("junction-install-lock");
        let real = root.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = root.join("link");
        create_junction(&link, &real);
        let link_target = link.join("missing");
        let real_target = real.join("missing");
        let lock_base = test_lock_base(&root);
        let source = test_uninstaller();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel();
        let holder_lock_base = lock_base.clone();
        let holder = std::thread::spawn(move || {
            with_lock_base_override_for_tests(&holder_lock_base, || {
                let canonical = validate_install_dir(&link_target).unwrap();
                let lock = InstallLock::acquire(&canonical);
                ready_tx.send(lock.is_ok()).unwrap();
                let Ok(_lock) = lock else {
                    return;
                };
                let _ = stop_rx.recv();
            });
        });
        assert!(
            ready_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
            "the first setup thread should acquire the install lock"
        );

        let payload = vec![entry("ferro-ui.exe", "ui")];
        let mut progress = |_: &str, _: usize, _: usize| {};
        let result = with_lock_base_override_for_tests(&lock_base, || {
            install_files(&payload, &real_target, &source, "0.1.0", &mut progress)
        });
        stop_tx.send(()).unwrap();
        holder.join().unwrap();
        let error = result.unwrap_err();
        assert!(
            format!("{error:#}").contains("another Ferro setup operation is already running"),
            "{error:#}"
        );
        assert!(!real_target.join("ferro-ui.exe").exists());

        std::fs::remove_dir(&link).unwrap();
        remove_tree_if_present(&root);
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
    fn uninstall_relaunch_excludes_only_an_uninstaller_parent() {
        let target = Path::new("C:/Apps/Ferro");
        let copied = ProcessEntry {
            pid: 200,
            parent_pid: 100,
            image: Some(PathBuf::from("C:/Temp/ferro-uninstall-copy.exe")),
        };
        let parent_uninstaller = ProcessEntry {
            pid: 100,
            parent_pid: 50,
            image: Some(target.join(UNINSTALLER_NAME)),
        };
        let excluded = process_exclusions(&[copied.clone(), parent_uninstaller], target, 200);
        assert!(excluded.contains(&200));
        assert!(excluded.contains(&100));

        let parent_ferro = ProcessEntry {
            pid: 100,
            parent_pid: 50,
            image: Some(target.join("ferro-ui.exe")),
        };
        let excluded = process_exclusions(&[copied, parent_ferro], target, 200);
        assert!(excluded.contains(&200));
        assert!(
            !excluded.contains(&100),
            "a ferro-ui.exe parent must keep blocking setup"
        );
    }

    #[test]
    fn excluded_uninstaller_parent_holding_uninstall_exe_does_not_block() {
        let target = temp_test_dir("excluded-uninstaller-owner");
        std::fs::create_dir_all(&target).unwrap();
        let helper = target.join(UNINSTALLER_NAME);
        copy_ping_as(&helper);
        let mut child = spawn_test_image(&helper);
        std::thread::sleep(std::time::Duration::from_millis(100));

        let secure = SecureDir::create_or_open(&target).unwrap();
        let candidates = BTreeSet::from([UNINSTALLER_NAME.to_string()]);
        let copied = ProcessEntry {
            pid: 200,
            parent_pid: child.id(),
            image: Some(PathBuf::from("C:/Temp/ferro-uninstall-copy.exe")),
        };
        let parent = ProcessEntry {
            pid: child.id(),
            parent_pid: 50,
            image: Some(secure.path().join(UNINSTALLER_NAME)),
        };
        let entries = vec![copied, parent];
        let excluded = process_exclusions(&entries, secure.path(), 200);
        assert!(excluded.contains(&child.id()));

        let running = running_install_processes(&secure, &candidates, &entries, &excluded).unwrap();
        assert!(
            running.is_empty(),
            "the verified uninstaller parent should be excluded: {running:?}"
        );
        let unexcluded =
            running_install_processes(&secure, &candidates, &entries, &BTreeSet::new()).unwrap();
        assert!(
            unexcluded
                .iter()
                .any(|process| process.contains(&child.id().to_string())),
            "the same helper must really be detected without the exclusion: {unexcluded:?}"
        );

        child.stop();
        drop(secure);
        std::fs::remove_dir_all(target).unwrap();
    }

    /// Restart Manager sees a process's image a moment after it starts and
    /// drops it a moment after it exits, so poll instead of checking once.
    fn wait_for_running_check(
        secure: &SecureDir,
        candidates: &BTreeSet<String>,
        expect: impl Fn(&Result<()>) -> bool,
    ) -> Result<()> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let result = refuse_running_from_target(secure, candidates);
            if expect(&result) || std::time::Instant::now() >= deadline {
                return result;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    #[test]
    fn running_process_is_detected_after_its_image_is_renamed() {
        let target = temp_test_dir("running-renamed-image");
        std::fs::create_dir_all(&target).unwrap();
        let helper = target.join("ferro-ui.exe");
        copy_ping_as(&helper);
        let mut child = spawn_test_image(&helper);
        let pid = child.id().to_string();

        let secure = SecureDir::create_or_open(&target).unwrap();
        let candidates = BTreeSet::from(["ferro-ui.exe".to_string()]);
        let names_pid = |result: &Result<()>| {
            result
                .as_ref()
                .err()
                .is_some_and(|error| format!("{error:#}").contains(&pid))
        };
        let error = wait_for_running_check(&secure, &candidates, names_pid).unwrap_err();
        assert!(
            format!("{error:#}").contains("currently running from this installation"),
            "{error:#}"
        );
        assert!(
            format!("{error:#}").contains(&pid),
            "Restart Manager should identify the real pid: {error:#}"
        );

        std::fs::rename(&helper, target.join(".ferro-backup-running-0.tmp")).unwrap();
        let error = wait_for_running_check(&secure, &candidates, names_pid).unwrap_err();
        assert!(
            format!("{error:#}").contains("currently running from this installation"),
            "{error:#}"
        );
        assert!(
            format!("{error:#}").contains(&pid),
            "the moved-aside image should identify the same real pid: {error:#}"
        );

        child.stop();
        drop(child);
        wait_for_running_check(&secure, &candidates, |result| result.is_ok()).unwrap();
        drop(secure);
        std::fs::remove_dir_all(target).unwrap();
    }
}
