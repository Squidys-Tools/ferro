//! Files the launcher may not download itself. Some CurseForge authors disable third-party distribution, so the API
//! returns no download URL. The user downloads those files in a browser from the listed CurseForge pages, and the
//! launcher watches a folder (normally Downloads) for them.
//!
//! The watched folder is read-only to us: only files with the expected name (or a browser's `name (1).jar` rename)
//! and exact size are opened, CurseForge's 32-bit fingerprint only picks out candidates, and a file is accepted only
//! when its SHA-1 or MD5 matches what CurseForge publishes. Accepted files are copied, never moved.
//!
//! Waiting happens with no launcher locks held: an operation that needs blocked files stops with `NeedFiles` before
//! it changes anything, the core waits (`wait`) while other operations, launches and cleanup carry on, and then runs
//! the operation again, which re-resolves its plan and takes the files (`take`). Until then accepted copies live in
//! `staging/blocked`, outside the store, so store cleanup can't remove them; leftovers are discarded afterwards.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use md5::Digest;
use serde::Serialize;

use crate::content::store_path;
use crate::paths::Paths;

/// How long to keep waiting when no new file turns up.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, Serialize)]
pub struct BlockedFile {
    pub project_id: String,
    pub file_id: String,
    pub title: String,
    pub file_name: String,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    #[serde(skip)]
    pub md5: Option<String>,
    #[serde(skip)]
    pub fingerprint: Option<u32>,
    /// CurseForge page with the file's download button.
    pub page_url: String,
    /// The file was found and verified.
    pub found: bool,
}

impl BlockedFile {
    /// CurseForge published a checksum a manual download can be verified against.
    pub fn verifiable(&self) -> bool {
        self.sha1.is_some() || self.md5.is_some()
    }
}

pub type Report = Arc<dyn Fn(&[BlockedFile], &[PathBuf]) + Send + Sync>;

/// How to wait for blocked files. `dirs` empty means "use the default" (the core fills it in).
#[derive(Clone)]
pub struct Watch {
    pub dirs: Vec<PathBuf>,
    pub poll: Duration,
    /// Give up after this long without a new file turning up.
    pub idle: Duration,
    cancel: Arc<AtomicBool>,
    /// Called with the full list whenever it changes (first call lists everything as missing).
    pub report: Report,
}

impl Watch {
    pub fn new(report: Report) -> Self {
        Self { dirs: vec![], poll: Duration::from_secs(1), idle: IDLE_TIMEOUT, cancel: Arc::default(), report }
    }

    /// A watch for callers that can't wait (nothing will ever be found, so blocked files fail immediately).
    pub fn none() -> Self {
        Self::new(Arc::new(|_, _| {}))
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    pub fn can_wait(&self) -> bool {
        !self.dirs.is_empty()
    }
}

/// Returned when the user cancels while files are still missing.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cancelled while waiting for manually downloaded files; nothing was installed")
    }
}

impl std::error::Error for Cancelled {}

pub fn is_cancelled(err: &anyhow::Error) -> bool {
    err.downcast_ref::<Cancelled>().is_some()
}

/// An operation stopped before changing anything because these files must be downloaded by hand first. The core
/// waits for them without holding its locks and then runs the operation again.
#[derive(Debug)]
pub struct NeedFiles(pub Vec<BlockedFile>);

impl std::fmt::Display for NeedFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let list: Vec<String> = self.0.iter().map(|b| format!("{} ({})", b.file_name, b.page_url)).collect();
        write!(f, "{} file(s) must be downloaded from CurseForge by hand: {}", self.0.len(), list.join(", "))
    }
}

impl std::error::Error for NeedFiles {}

/// The user's Downloads folder.
#[cfg(windows)]
pub fn downloads_dir() -> Option<PathBuf> {
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_Downloads, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

    let mut raw = std::ptr::null_mut();
    let hr = unsafe { SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT as u32, std::ptr::null_mut(), &mut raw) };
    if hr < 0 || raw.is_null() {
        return None;
    }
    let len = (0..).take_while(|&i| unsafe { *raw.add(i) } != 0).count();
    let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(raw, len) });
    unsafe { CoTaskMemFree(raw.cast()) };
    Some(PathBuf::from(text))
}

/// The user's Downloads folder: `~/Downloads`, the fixed macOS location (it is not user-configurable).
#[cfg(unix)]
pub fn downloads_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Downloads"))
}

/// `name.jar`, or the browser's duplicate spellings `name (1).jar` / `name(1).jar`. Case-insensitive.
fn name_matches(candidate: &str, expected: &str) -> bool {
    let (candidate, expected) = (candidate.to_lowercase(), expected.to_lowercase());
    if candidate == expected {
        return true;
    }
    let (stem, ext) = match expected.rfind('.') {
        Some(i) => (&expected[..i], &expected[i..]),
        None => (expected.as_str(), ""),
    };
    let Some(middle) = candidate.strip_prefix(stem).and_then(|rest| rest.strip_suffix(ext)) else { return false };
    let middle = middle.trim_start();
    middle.len() > 2 && middle.starts_with('(') && middle.ends_with(')') && middle[1..middle.len() - 1].chars().all(|c| c.is_ascii_digit())
}

type SeenKey = (PathBuf, u64, Option<SystemTime>);

fn candidates(dirs: &[PathBuf], file: &BlockedFile) -> Vec<(PathBuf, SeenKey)> {
    let mut out = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !name_matches(name, &file.file_name) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() || meta.len() != file.size {
                continue;
            }
            let path = entry.path();
            out.push((path.clone(), (path, meta.len(), meta.modified().ok())));
        }
    }
    out
}

/// The file's SHA-1 when `bytes` are exactly that file: right size, matching fingerprint (when known) and a matching
/// SHA-1 or MD5. The fingerprint is only 32 bits, so it never decides on its own.
fn verify(bytes: &[u8], file: &BlockedFile) -> Result<Option<String>> {
    if !file.verifiable() || bytes.len() as u64 != file.size {
        return Ok(None);
    }
    if file.fingerprint.is_some_and(|fp| crate::curseforge::fingerprint(bytes) != fp) {
        return Ok(None);
    }
    let sha1 = crate::download::sha1_reader(bytes)?;
    let matches = match (&file.sha1, &file.md5) {
        (Some(expected), _) => expected.eq_ignore_ascii_case(&sha1),
        (None, Some(expected)) => expected.eq_ignore_ascii_case(&md5_hex(bytes)),
        (None, None) => false,
    };
    Ok(matches.then_some(sha1))
}

pub(crate) fn md5_hex(bytes: &[u8]) -> String {
    hex::encode(md5::Md5::digest(bytes))
}

/// Where accepted copies wait until the operation that needs them runs again. Store cleanup never looks here.
pub fn staging_dir(paths: &Paths) -> PathBuf {
    paths.root.join("staging").join("blocked")
}

fn staged_path(paths: &Paths, file: &BlockedFile) -> PathBuf {
    let key: String = file.file_id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '_' }).collect();
    staging_dir(paths).join(key)
}

/// Verifies a candidate and copies it into staging. `Ok(false)` means "not this file".
fn verify_and_stage(paths: &Paths, path: &Path, file: &BlockedFile) -> Result<bool> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    if verify(&bytes, file)?.is_none() {
        return Ok(false);
    }
    let dest = staged_path(paths, file);
    std::fs::create_dir_all(dest.parent().expect("staging path has a parent"))?;
    let part = dest.with_extension(format!("{}.part", uuid::Uuid::new_v4().simple()));
    std::fs::write(&part, &bytes)?;
    if let Err(e) = std::fs::rename(&part, &dest) {
        let _ = std::fs::remove_file(&part);
        return Err(e.into());
    }
    Ok(true)
}

/// The SHA-1 of a blocked file that is already available, moving a staged copy into the store. `None` when it still
/// has to be downloaded by hand.
fn claim(paths: &Paths, file: &BlockedFile) -> Result<Option<String>> {
    if let Some(sha1) = &file.sha1
        && store_path(paths, sha1).is_file()
    {
        return Ok(Some(sha1.clone()));
    }
    let staged = staged_path(paths, file);
    let Ok(bytes) = std::fs::read(&staged) else { return Ok(None) };
    let Some(sha1) = verify(&bytes, file)? else {
        let _ = std::fs::remove_file(&staged);
        return Ok(None);
    };
    let dest = store_path(paths, &sha1);
    if dest.is_file() {
        let _ = std::fs::remove_file(&staged);
    } else {
        std::fs::create_dir_all(dest.parent().expect("store path has a parent"))?;
        std::fs::rename(&staged, &dest)?;
    }
    Ok(Some(sha1))
}

fn is_available(paths: &Paths, file: &BlockedFile) -> bool {
    file.sha1.as_ref().is_some_and(|sha1| store_path(paths, sha1).is_file()) || staged_path(paths, file).is_file()
}

fn unverifiable_error(files: &[&BlockedFile]) -> anyhow::Error {
    let list: Vec<String> = files.iter().map(|f| format!("{} ({})", f.file_name, f.page_url)).collect();
    anyhow::anyhow!("CurseForge publishes no checksum for {}, so a manual download can't be verified; nothing was installed", list.join(", "))
}

/// Puts every blocked file in the store and returns their SHA-1s (in order) when all of them are available: already
/// in the store, or found and staged by an earlier `wait`. Otherwise nothing moves and the error is `NeedFiles`
/// listing what is missing (or, when the watch can't wait, a plain error naming the pages).
pub fn take(paths: &Paths, files: &[BlockedFile], watch: &Watch) -> Result<Vec<String>> {
    let missing: Vec<BlockedFile> = files.iter().filter(|f| !is_available(paths, f)).cloned().collect();
    if !missing.is_empty() {
        let unverifiable: Vec<&BlockedFile> = missing.iter().filter(|f| !f.verifiable()).collect();
        if !unverifiable.is_empty() {
            return Err(unverifiable_error(&unverifiable));
        }
        if !watch.can_wait() {
            bail!("{}", NeedFiles(missing));
        }
        return Err(NeedFiles(missing).into());
    }
    let mut hashes = Vec::with_capacity(files.len());
    let mut lost = Vec::new();
    for f in files {
        match claim(paths, f)? {
            Some(sha1) => hashes.push(sha1),
            None => lost.push(f.clone()),
        }
    }
    if !lost.is_empty() {
        return Err(NeedFiles(lost).into());
    }
    Ok(hashes)
}

/// Waits until every file has been found in the watched folders and staged. Call it with no launcher locks held.
/// Errors with `Cancelled` when the watch is cancelled first, and gives up after `watch.idle` without a new file.
pub async fn wait(paths: &Paths, files: &mut [BlockedFile], watch: &Watch) -> Result<()> {
    let unverifiable: Vec<&BlockedFile> = files.iter().filter(|f| !f.verifiable()).collect();
    if !unverifiable.is_empty() {
        return Err(unverifiable_error(&unverifiable));
    }
    if !watch.can_wait() {
        bail!("{}", NeedFiles(files.to_vec()));
    }
    for f in files.iter_mut() {
        f.found = staged_path(paths, f).is_file();
    }
    (watch.report)(files, &watch.dirs);
    let mut rejected: HashSet<SeenKey> = HashSet::new();
    let mut last_progress = tokio::time::Instant::now();
    loop {
        if watch.is_cancelled() {
            return Err(Cancelled.into());
        }
        let mut changed = false;
        for file in files.iter_mut().filter(|f| !f.found) {
            let (dirs, probe) = (watch.dirs.clone(), file.clone());
            let found = tokio::task::spawn_blocking(move || candidates(&dirs, &probe)).await?;
            for (path, key) in found {
                if rejected.contains(&key) {
                    continue;
                }
                let (p, f, store_paths) = (path.clone(), file.clone(), paths.clone());
                // A file still being written or locked by the browser just gets another look next time.
                match tokio::task::spawn_blocking(move || verify_and_stage(&store_paths, &p, &f)).await? {
                    Ok(true) => {
                        file.found = true;
                        changed = true;
                        break;
                    }
                    Ok(false) => {
                        rejected.insert(key);
                    }
                    Err(_) => {}
                }
            }
        }
        if changed {
            last_progress = tokio::time::Instant::now();
            (watch.report)(files, &watch.dirs);
        }
        if files.iter().all(|f| f.found) {
            return Ok(());
        }
        if last_progress.elapsed() >= watch.idle {
            bail!(
                "stopped waiting for manually downloaded files after {} minute(s) without a new one; nothing was installed",
                watch.idle.as_secs().div_ceil(60)
            );
        }
        let deadline = tokio::time::Instant::now() + watch.poll;
        while tokio::time::Instant::now() < deadline && !watch.is_cancelled() {
            tokio::time::sleep(watch.poll.min(Duration::from_millis(100))).await;
        }
    }
}

/// Lock file inside the staging folder: operations waiting for blocked files hold it shared (in any ferro process),
/// and startup cleanup only runs when it can take it exclusively.
const STAGING_LOCK: &str = ".lock";

/// Held by an operation from its first wait for blocked files until its leftovers are discarded.
pub struct StagingHold(#[allow(dead_code)] std::fs::File);

fn open_staging_lock(paths: &Paths) -> Result<std::fs::File> {
    let dir = staging_dir(paths);
    std::fs::create_dir_all(&dir)?;
    Ok(std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join(STAGING_LOCK))?)
}

/// Marks staged copies as in use until the returned hold is dropped. Waits briefly if startup cleanup is running.
pub fn hold_staging(paths: &Paths) -> Result<StagingHold> {
    let file = open_staging_lock(paths)?;
    file.lock_shared()?;
    Ok(StagingHold(file))
}

/// Startup: removes copies left in `staging/blocked` by an operation that never finished (a crash or a killed
/// process), but only when no operation in any ferro process is waiting on them. Only plain files directly in that
/// folder are removed; nothing else is touched. Returns how many were removed.
pub fn clean_stale(paths: &Paths) -> usize {
    let dir = staging_dir(paths);
    if !dir.is_dir() {
        return 0;
    }
    let Ok(lock) = open_staging_lock(paths) else { return 0 };
    if lock.try_lock().is_err() {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(&dir) else { return 0 };
    let mut removed = 0;
    for entry in entries.flatten() {
        if entry.file_name() == STAGING_LOCK {
            continue;
        }
        // `file_type` doesn't follow links, so a link or junction placed here is never followed.
        if entry.file_type().is_ok_and(|t| t.is_file()) && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Removes staged copies an operation no longer needs (after it finished, failed or was cancelled). The originals in
/// the watched folder are untouched.
pub fn discard_staged(paths: &Paths, files: &[BlockedFile]) {
    for f in files {
        let _ = std::fs::remove_file(staged_path(paths, f));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ferro-blocked-{name}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn blocked(bytes: &[u8], sha1: bool) -> BlockedFile {
        BlockedFile {
            project_id: "cf:1".into(),
            file_id: "cf:2".into(),
            title: "Blocked Mod".into(),
            file_name: "blocked-1.0.jar".into(),
            size: bytes.len() as u64,
            sha1: sha1.then(|| crate::download::sha1_reader(bytes).unwrap()),
            md5: None,
            fingerprint: Some(crate::curseforge::fingerprint(bytes)),
            page_url: "https://www.curseforge.com/minecraft/mc-mods/blocked/files/2".into(),
            found: false,
        }
    }

    fn watching(dir: &Path) -> Watch {
        let mut watch = Watch::none();
        watch.dirs = vec![dir.to_path_buf()];
        watch.poll = Duration::from_millis(10);
        watch
    }

    #[test]
    fn browser_duplicate_names_match() {
        assert!(name_matches("blocked-1.0.jar", "blocked-1.0.jar"));
        assert!(name_matches("Blocked-1.0 (2).JAR", "blocked-1.0.jar"));
        assert!(name_matches("blocked-1.0(13).jar", "blocked-1.0.jar"));
        assert!(!name_matches("blocked-1.0.jar.crdownload", "blocked-1.0.jar"));
        assert!(!name_matches("blocked-1.0 (x).jar", "blocked-1.0.jar"));
        assert!(!name_matches("blocked-1.0-extra.jar", "blocked-1.0.jar"));
        assert!(!name_matches("blocked-1.0 ().jar", "blocked-1.0.jar"));
    }

    #[test]
    fn waits_for_the_right_file_stages_it_and_take_moves_it_into_the_store() {
        let root = temp("root");
        let downloads = temp("downloads");
        let paths = Paths { root: root.clone() };
        let real = b"the real jar bytes".to_vec();
        let mut files = vec![blocked(&real, true)];
        // Same name and size but different bytes: rejected, never copied.
        let mut fake = real.clone();
        fake[0] ^= 1;
        std::fs::write(downloads.join("blocked-1.0.jar"), &fake).unwrap();

        let reports = Arc::new(Mutex::new(Vec::<usize>::new()));
        let log = reports.clone();
        let mut watch = Watch::new(Arc::new(move |files, _| log.lock().unwrap().push(files.iter().filter(|f| f.found).count())));
        watch.dirs = vec![downloads.clone()];
        watch.poll = Duration::from_millis(20);

        // Before the wait, `take` asks for the file and moves nothing.
        let err = take(&paths, &files, &watch).unwrap_err();
        assert_eq!(err.downcast_ref::<NeedFiles>().map(|n| n.0.len()), Some(1), "{err:#}");

        let real_copy = real.clone();
        let dl = downloads.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            std::fs::write(dl.join("blocked-1.0 (1).jar"), &real_copy).unwrap();
        });
        crate::curseforge::tests::run(wait(&paths, &mut files, &watch)).unwrap();
        assert!(files[0].found);
        assert!(!root.join("store").exists(), "waiting only stages; the store is untouched until the operation runs again");
        assert!(staging_dir(&paths).read_dir().unwrap().count() == 1);
        // Store cleanup only walks `store/`, so it can't take the staged copy while the operation is unlocked.
        crate::gc::clean_store(&paths).unwrap();
        assert_eq!(staging_dir(&paths).read_dir().unwrap().count(), 1);

        let hashes = take(&paths, &files, &watch).unwrap();
        assert_eq!(hashes, [crate::download::sha1_reader(real.as_slice()).unwrap()]);
        assert_eq!(std::fs::read(store_path(&paths, &hashes[0])).unwrap(), real);
        assert_eq!(staging_dir(&paths).read_dir().unwrap().count(), 0, "the staged copy moved into the store");
        assert!(downloads.join("blocked-1.0 (1).jar").exists(), "the Downloads copy is left alone");
        assert_eq!(std::fs::read(downloads.join("blocked-1.0.jar")).unwrap(), fake, "the impostor is left alone too");
        assert_eq!(*reports.lock().unwrap(), [0, 1], "reported missing first, then found");
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(downloads);
    }

    #[test]
    fn a_fingerprint_match_alone_is_never_enough() {
        let root = temp("root-fp");
        let downloads = temp("downloads-fp");
        let paths = Paths { root: root.clone() };
        let bytes = b"fingerprint only".to_vec();
        let path = downloads.join("blocked-1.0.jar");
        std::fs::write(&path, &bytes).unwrap();

        // No SHA-1 and no MD5: the right name, size and fingerprint still aren't accepted, and nobody is asked to wait.
        let unverifiable = blocked(&bytes, false);
        assert!(!verify_and_stage(&paths, &path, &unverifiable).unwrap());
        let err = take(&paths, std::slice::from_ref(&unverifiable), &watching(&downloads)).unwrap_err().to_string();
        assert!(err.contains("no checksum") && err.contains("/files/2"), "{err}");
        let err = crate::curseforge::tests::run(wait(&paths, &mut [unverifiable.clone()], &watching(&downloads))).unwrap_err().to_string();
        assert!(err.contains("no checksum"), "{err}");

        // With the MD5 CurseForge publishes, the file is accepted; a wrong MD5 is rejected even with a matching fingerprint.
        let mut with_md5 = unverifiable.clone();
        with_md5.md5 = Some(md5_hex(&bytes).to_uppercase());
        assert!(verify_and_stage(&paths, &path, &with_md5).unwrap());
        assert_eq!(take(&paths, &[with_md5.clone()], &watching(&downloads)).unwrap(), [crate::download::sha1_reader(bytes.as_slice()).unwrap()]);
        let mut wrong_md5 = with_md5.clone();
        wrong_md5.md5 = Some(md5_hex(b"something else"));
        assert!(!verify_and_stage(&paths, &path, &wrong_md5).unwrap());

        // A matching SHA-1 with a mismatching fingerprint is rejected too: every published check has to agree.
        let mut wrong_fp = blocked(&bytes, true);
        wrong_fp.fingerprint = Some(wrong_fp.fingerprint.unwrap() ^ 1);
        assert!(!verify_and_stage(&paths, &path, &wrong_fp).unwrap());
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(downloads);
    }

    #[test]
    fn cancel_stops_waiting_and_without_a_folder_it_fails_with_the_pages() {
        let root = temp("root-cancel");
        let downloads = temp("downloads-cancel");
        let paths = Paths { root: root.clone() };
        let mut files = vec![blocked(b"never arrives", true)];
        let mut watch = watching(&downloads);
        watch.poll = Duration::from_secs(30);
        let w = watch.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            w.cancel();
        });
        let started = std::time::Instant::now();
        let err = crate::curseforge::tests::run(wait(&paths, &mut files, &watch)).unwrap_err();
        assert!(is_cancelled(&err), "{err:#}");
        assert!(started.elapsed() < Duration::from_secs(5), "cancel interrupts the poll wait");
        assert!(!root.join("store").exists() && !staging_dir(&paths).exists(), "nothing was stored");

        let err = take(&paths, &files, &Watch::none()).unwrap_err();
        assert!(err.downcast_ref::<NeedFiles>().is_none(), "a watch that can't wait fails plainly");
        let err = err.to_string();
        assert!(err.contains("blocked-1.0.jar") && err.contains("/files/2"), "{err}");
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(downloads);
    }

    #[test]
    fn startup_cleans_stale_staged_copies_only_when_nobody_waits() {
        let root = temp("root-stale");
        let paths = Paths { root: root.clone() };
        assert_eq!(clean_stale(&paths), 0, "no folder, nothing to do");
        let dir = staging_dir(&paths);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("cf_2"), b"left over").unwrap();
        std::fs::write(dir.join("cf_3.abc.part"), b"half").unwrap();
        std::fs::write(dir.join("sub").join("keep"), b"x").unwrap();
        std::fs::write(root.join("outside"), b"x").unwrap();

        // An operation (here or in another ferro process) is waiting: nothing is touched.
        let hold = hold_staging(&paths).unwrap();
        assert_eq!(clean_stale(&paths), 0);
        assert!(dir.join("cf_2").is_file());
        // Two waiters at once are fine.
        let second = hold_staging(&paths).unwrap();
        drop((hold, second));

        assert_eq!(clean_stale(&paths), 2);
        assert!(!dir.join("cf_2").exists() && !dir.join("cf_3.abc.part").exists());
        assert!(dir.join("sub").join("keep").is_file(), "folders are left alone");
        assert!(root.join("outside").is_file(), "nothing outside staging/blocked is touched");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn gives_up_after_the_idle_timeout() {
        let root = temp("root-idle");
        let downloads = temp("downloads-idle");
        let paths = Paths { root: root.clone() };
        let mut watch = watching(&downloads);
        watch.idle = Duration::from_millis(150);
        let err = crate::curseforge::tests::run(wait(&paths, &mut [blocked(b"never arrives", true)], &watch)).unwrap_err();
        assert!(!is_cancelled(&err) && err.to_string().contains("stopped waiting"), "{err:#}");
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(downloads);
    }
}
