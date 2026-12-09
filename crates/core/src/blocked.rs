//! Files the launcher may not download itself. Some CurseForge authors disable third-party distribution, so the API
//! returns no download URL. The user downloads those files in a browser from the listed CurseForge pages, and the
//! launcher watches a folder (normally Downloads) for them.
//!
//! The watched folder is read-only to us: only files with the expected name (or a browser's `name (1).jar` rename)
//! and exact size are opened, a file is accepted only when its CurseForge fingerprint (and SHA-1, when published)
//! matches, and accepted files are copied into the store, never moved. Nothing is placed in an instance until every
//! blocked file is present, so cancelling leaves nothing half-installed.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::content::store_path;
use crate::paths::Paths;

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
    pub fingerprint: Option<u32>,
    /// CurseForge page with the file's download button.
    pub page_url: String,
    /// The file was found and verified.
    pub found: bool,
}

pub type Report = Arc<dyn Fn(&[BlockedFile], &[PathBuf]) + Send + Sync>;

/// How to wait for blocked files. `dirs` empty means "use the default" (the core fills it in).
#[derive(Clone)]
pub struct Watch {
    pub dirs: Vec<PathBuf>,
    pub poll: Duration,
    cancel: Arc<AtomicBool>,
    /// Called with the full list whenever it changes (first call lists everything as missing).
    pub report: Report,
}

impl Watch {
    pub fn new(report: Report) -> Self {
        Self { dirs: vec![], poll: Duration::from_secs(1), cancel: Arc::default(), report }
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

    fn can_wait(&self) -> bool {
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

/// The user's Downloads folder.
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

/// Verifies a candidate and copies it into the store. `Ok(None)` means "not this file".
fn verify_and_store(paths: &Paths, path: &Path, file: &BlockedFile) -> Result<Option<String>> {
    if file.fingerprint.is_none() && file.sha1.is_none() {
        // Nothing to check it against, so never trust a name and size alone.
        return Ok(None);
    }
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    if bytes.len() as u64 != file.size {
        return Ok(None);
    }
    if file.fingerprint.is_some_and(|fp| crate::curseforge::fingerprint(&bytes) != fp) {
        return Ok(None);
    }
    let sha1 = crate::download::sha1_reader(bytes.as_slice())?;
    if file.sha1.as_deref().is_some_and(|expected| !expected.eq_ignore_ascii_case(&sha1)) {
        return Ok(None);
    }
    let dest = store_path(paths, &sha1);
    if !dest.is_file() {
        std::fs::create_dir_all(dest.parent().expect("store path has a parent"))?;
        let part = dest.with_extension("part");
        std::fs::write(&part, &bytes)?;
        std::fs::rename(&part, &dest)?;
    }
    Ok(Some(sha1))
}

/// Waits until every file is in the store and returns each file's SHA-1 (in order). Errors with `Cancelled` when
/// the watch is cancelled first.
pub async fn acquire(paths: &Paths, files: &mut [BlockedFile], watch: &Watch) -> Result<Vec<String>> {
    let mut hashes: Vec<Option<String>> = vec![None; files.len()];
    if !watch.can_wait() {
        let list: Vec<String> = files.iter().map(|f| format!("{} ({})", f.file_name, f.page_url)).collect();
        bail!("{} file(s) must be downloaded from CurseForge by hand: {}", files.len(), list.join(", "));
    }
    (watch.report)(files, &watch.dirs);
    let mut rejected: HashSet<SeenKey> = HashSet::new();
    loop {
        if watch.is_cancelled() {
            return Err(Cancelled.into());
        }
        let mut changed = false;
        for (i, file) in files.iter_mut().enumerate().filter(|(_, f)| !f.found) {
            let (dirs, probe) = (watch.dirs.clone(), file.clone());
            let found = tokio::task::spawn_blocking(move || candidates(&dirs, &probe)).await?;
            for (path, key) in found {
                if rejected.contains(&key) {
                    continue;
                }
                let (p, f, store_paths) = (path.clone(), file.clone(), paths.clone());
                // A file still being written or locked by the browser just gets another look next time.
                match tokio::task::spawn_blocking(move || verify_and_store(&store_paths, &p, &f)).await? {
                    Ok(Some(sha1)) => {
                        hashes[i] = Some(sha1);
                        file.found = true;
                        changed = true;
                        break;
                    }
                    Ok(None) => {
                        rejected.insert(key);
                    }
                    Err(_) => {}
                }
            }
        }
        if changed {
            (watch.report)(files, &watch.dirs);
        }
        if files.iter().all(|f| f.found) {
            return Ok(hashes.into_iter().map(|h| h.expect("found files have a hash")).collect());
        }
        let deadline = tokio::time::Instant::now() + watch.poll;
        while tokio::time::Instant::now() < deadline && !watch.is_cancelled() {
            tokio::time::sleep(watch.poll.min(Duration::from_millis(100))).await;
        }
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
            fingerprint: Some(crate::curseforge::fingerprint(bytes)),
            page_url: "https://www.curseforge.com/minecraft/mc-mods/blocked/files/2".into(),
            found: false,
        }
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
    fn waits_for_the_right_file_and_copies_it_into_the_store() {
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

        let real_copy = real.clone();
        let dl = downloads.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            std::fs::write(dl.join("blocked-1.0 (1).jar"), &real_copy).unwrap();
        });
        let hashes = crate::curseforge::tests::run(acquire(&paths, &mut files, &watch)).unwrap();
        assert_eq!(hashes, [crate::download::sha1_reader(real.as_slice()).unwrap()]);
        assert!(files[0].found);
        assert_eq!(std::fs::read(store_path(&paths, &hashes[0])).unwrap(), real);
        assert!(downloads.join("blocked-1.0 (1).jar").exists(), "the Downloads copy is left alone");
        assert_eq!(std::fs::read(downloads.join("blocked-1.0.jar")).unwrap(), fake, "the impostor is left alone too");
        assert_eq!(*reports.lock().unwrap(), [0, 1], "reported missing first, then found");
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(downloads);
    }

    #[test]
    fn fingerprint_alone_is_enough_but_name_and_size_are_not() {
        let root = temp("root-fp");
        let downloads = temp("downloads-fp");
        let paths = Paths { root: root.clone() };
        let bytes = b"fingerprint only".to_vec();
        std::fs::write(downloads.join("blocked-1.0.jar"), &bytes).unwrap();
        let mut watch = Watch::none();
        watch.dirs = vec![downloads.clone()];
        watch.poll = Duration::from_millis(10);

        let mut files = vec![blocked(&bytes, false)];
        assert!(crate::curseforge::tests::run(acquire(&paths, &mut files, &watch)).is_ok());

        let mut unknown = blocked(&bytes, false);
        unknown.fingerprint = None;
        assert!(verify_and_store(&paths, &downloads.join("blocked-1.0.jar"), &unknown).unwrap().is_none());
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(downloads);
    }

    #[test]
    fn cancel_stops_waiting_and_without_a_folder_it_fails_with_the_pages() {
        let root = temp("root-cancel");
        let downloads = temp("downloads-cancel");
        let paths = Paths { root: root.clone() };
        let mut files = vec![blocked(b"never arrives", true)];
        let mut watch = Watch::none();
        watch.dirs = vec![downloads.clone()];
        watch.poll = Duration::from_secs(30);
        let w = watch.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            w.cancel();
        });
        let started = std::time::Instant::now();
        let err = crate::curseforge::tests::run(acquire(&paths, &mut files, &watch)).unwrap_err();
        assert!(is_cancelled(&err), "{err:#}");
        assert!(started.elapsed() < Duration::from_secs(5), "cancel interrupts the poll wait");
        assert!(!root.join("store").exists(), "nothing was stored");

        let err = crate::curseforge::tests::run(acquire(&paths, &mut files, &Watch::none())).unwrap_err().to_string();
        assert!(err.contains("blocked-1.0.jar") && err.contains("/files/2"), "{err}");
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(downloads);
    }
}
