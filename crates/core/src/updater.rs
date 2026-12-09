//! `Core`'s launcher-update state machine on top of `self_update`: periodic and manual checks, background
//! download and staging, the restart handshake, and confirmation by the relaunched process.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;

use crate::Core;
use crate::download::{self, Download, ProgressFn, Verify};
use crate::self_update::{self as su, Channel, Install, InstallKind, Release};

/// How long the old process waits for the new one to draw its first frame before rolling back.
const HANDOFF_TIMEOUT: Duration = Duration::from_secs(30);
/// Folder of a demo root that plays the role of the installed launcher.
pub const DEMO_INSTALL: &str = "demo/fake-install";
/// Demo release list (GitCafe's JSON shape) and its assets.
pub const DEMO_RELEASES: &str = "demo/releases.json";
pub const DEMO_ASSETS: &str = "demo/releases";
/// Asset URLs in the demo release list point at files in `DEMO_ASSETS`.
pub const DEMO_URL_PREFIX: &str = "demo:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum UpdatePhase {
    #[default]
    Idle,
    Checking,
    UpToDate,
    /// Newer release exists but can't be installed here (dev build, or the release lacks its zip/SHA256SUMS).
    Available,
    Downloading,
    Ready,
    Restarting,
    Error,
}

/// Everything the UI shows about launcher updates. Sent as the `launcher_update` event.
#[derive(Debug, Clone, Serialize, Default)]
pub struct UpdateStatus {
    pub phase: UpdatePhase,
    pub current: String,
    pub channel: Option<Channel>,
    /// The newer version (available, downloading or ready).
    pub version: Option<String>,
    /// Release page for a version that is only linked.
    pub url: Option<String>,
    /// Error text, or a one-off notice such as "Already checking for updates".
    pub message: Option<String>,
    pub done: u64,
    pub total: u64,
    /// Unix seconds of the last finished check (0 = never).
    pub last_check: u64,
    /// "Simulate update available": restart only relaunches, nothing is downloaded or swapped.
    pub simulated: bool,
    /// Whether this install can update itself; `reason` says why not.
    pub supported: bool,
    pub reason: Option<String>,
    /// Set in the relaunched process: the version it replaced.
    pub updated_from: Option<String>,
}

pub type StatusFn = Arc<dyn Fn(&UpdateStatus) + Send + Sync>;

#[derive(Debug)]
pub struct AlreadyChecking;

impl std::fmt::Display for AlreadyChecking {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Already checking for updates")
    }
}

impl std::error::Error for AlreadyChecking {}

/// Clears the busy flag however the check ends.
struct Busy<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl Core {
    /// The folder this launcher would update: the fake install in a demo root, else the running exe's folder.
    pub fn update_install(&self) -> std::result::Result<Install, String> {
        if self.is_demo() {
            let dir = self.paths.root.join(DEMO_INSTALL);
            return if dir.is_dir() { Ok(Install { dir, kind: InstallKind::Demo }) } else { Err("This demo root has no fake install; regenerate it with `ferro demo --force`.".into()) };
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        su::detect_install(exe.parent().ok_or("the launcher has no folder")?)
    }

    /// The installed version: the running binary, or the fake install's recorded version in a demo root.
    pub fn update_current(&self) -> String {
        if self.is_demo()
            && let Ok(install) = self.update_install()
            && let Some(v) = install.recorded_version()
        {
            return v;
        }
        crate::LAUNCHER_VERSION.to_string()
    }

    pub fn update_channel(&self) -> Channel {
        self.config().update_channel.unwrap_or_else(|| Channel::default_for(&self.update_current()))
    }

    fn check_state_path(&self) -> PathBuf {
        self.paths.root.join("update.json")
    }

    fn check_state(&self) -> su::CheckState {
        crate::meta::read_json(&self.check_state_path()).unwrap_or_default()
    }

    /// Current status with the always-fresh fields filled in.
    pub fn update_status(&self) -> UpdateStatus {
        let mut status = self.updater.lock().expect("updater lock").clone();
        status.current = self.update_current();
        status.channel = Some(self.update_channel());
        status.last_check = self.check_state().last_check;
        match self.update_install() {
            Ok(_) => {
                status.supported = true;
                status.reason = None;
            }
            Err(reason) => {
                status.supported = false;
                status.reason = Some(reason);
            }
        }
        status
    }

    fn set_update(&self, edit: impl FnOnce(&mut UpdateStatus)) -> UpdateStatus {
        {
            let mut status = self.updater.lock().expect("updater lock");
            edit(&mut status);
        }
        self.update_status()
    }

    /// True when the automatic check is due for the chosen channel (hourly on Nightly, daily on Stable).
    pub fn update_due(&self) -> bool {
        let last = self.check_state().last_check;
        let now = su::now_unix();
        last > now || now - last >= self.update_channel().check_interval().as_secs()
    }

    /// Startup work: finish or undo an interrupted swap, tidy `.old-*` files, and pick up an already staged update.
    pub fn update_startup(&self) -> UpdateStatus {
        if let Ok(install) = self.update_install() {
            // The relaunched process tidies after confirming, once the old process has exited.
            if std::env::var_os(su::ENV_HANDOFF).is_none() {
                su::cleanup(&install, &self.update_current());
            }
            if let Some(staged) = su::staged(&install)
                && su::is_newer_version(&staged.version, &self.update_current())
            {
                return self.set_update(|s| {
                    s.phase = UpdatePhase::Ready;
                    s.version = Some(staged.version);
                    s.message = None;
                });
            }
        }
        self.update_status()
    }

    /// Checks the channel and, when the install can update itself, downloads and stages the new version.
    /// `on` sees every state change. Returns `AlreadyChecking` if a check is running.
    pub async fn check_launcher_update(&self, on: StatusFn) -> Result<UpdateStatus> {
        if self.update_busy.swap(true, Ordering::SeqCst) {
            return Err(AlreadyChecking.into());
        }
        let _busy = Busy(&self.update_busy);
        let previous = self.updater.lock().expect("updater lock").clone();
        if matches!(previous.phase, UpdatePhase::Restarting) {
            return Ok(self.update_status());
        }
        on(&self.set_update(|s| {
            s.phase = UpdatePhase::Checking;
            s.message = None;
        }));
        let status = match self.run_check(&on).await {
            Ok(status) => status,
            Err(e) => {
                let message = format!("{e:#}");
                self.record_error("update", &message);
                // A staged update stays usable even when a later check fails.
                self.set_update(|s| {
                    if previous.phase == UpdatePhase::Ready {
                        *s = UpdateStatus { message: Some(message), ..previous.clone() };
                    } else {
                        s.phase = UpdatePhase::Error;
                        s.message = Some(message);
                    }
                })
            }
        };
        on(&status);
        Ok(status)
    }

    async fn run_check(&self, on: &StatusFn) -> Result<UpdateStatus> {
        let current = self.update_current();
        let (releases, test_override) = self.fetch_update_releases().await?;
        let mut state = self.check_state();
        state.last_check = su::now_unix();
        crate::meta::write_json(&self.check_state_path(), &state)?;
        let Some(release) = su::pick(&releases, self.update_channel(), &current).cloned() else {
            return Ok(self.set_update(|s| {
                s.phase = UpdatePhase::UpToDate;
                s.version = None;
                s.url = None;
                s.simulated = false;
            }));
        };
        let install = match self.update_install() {
            Ok(install) => install,
            Err(_) => return Ok(self.linked(&release)),
        };
        if release.installable().is_none() {
            return Ok(self.linked(&release));
        }
        if let Some(staged) = su::staged(&install)
            && staged.version == release.version
        {
            return Ok(self.set_update(|s| {
                s.phase = UpdatePhase::Ready;
                s.version = Some(release.version.clone());
                s.simulated = false;
            }));
        }
        on(&self.set_update(|s| {
            s.phase = UpdatePhase::Downloading;
            s.version = Some(release.version.clone());
            s.done = 0;
            s.total = 0;
            s.simulated = false;
        }));
        self.download_and_stage(&install, &release, test_override, on).await?;
        Ok(self.set_update(|s| {
            s.phase = UpdatePhase::Ready;
            s.version = Some(release.version.clone());
            s.done = s.total;
        }))
    }

    fn linked(&self, release: &Release) -> UpdateStatus {
        self.set_update(|s| {
            s.phase = UpdatePhase::Available;
            s.version = Some(release.version.clone());
            s.url = Some(release.page_url());
            s.simulated = false;
        })
    }

    async fn fetch_update_releases(&self) -> Result<(Vec<Release>, bool)> {
        if self.is_demo() {
            let text = std::fs::read_to_string(self.paths.root.join(DEMO_RELEASES)).context("reading the demo release list")?;
            return Ok((su::parse_releases(&text)?, false));
        }
        let (url, test_override) = su::releases_url();
        Ok((su::fetch_releases(self.http(), &url).await.context("Couldn't reach GitCafe")?, test_override))
    }

    async fn download_and_stage(&self, install: &Install, release: &Release, test_override: bool, on: &StatusFn) -> Result<()> {
        let (zip_asset, sums_asset) = release.installable().ok_or_else(|| anyhow!("release {} has no zip and SHA256SUMS", release.version))?;
        let downloads = install.update_dir().join("download");
        std::fs::create_dir_all(&downloads)?;
        let zip = downloads.join(&zip_asset.name);
        let sums = if self.is_demo() {
            // Demo assets are local files; copy them in steps so the progress can be watched.
            let src = |a: &su::Asset| self.paths.root.join(DEMO_ASSETS).join(a.url.trim_start_matches(DEMO_URL_PREFIX));
            let bytes = std::fs::read(src(zip_asset))?;
            let total = bytes.len() as u64;
            let steps = 20u64;
            for i in 1..=steps {
                tokio::time::sleep(Duration::from_millis(60)).await;
                on(&self.set_update(|s| {
                    s.done = total * i / steps;
                    s.total = total;
                }));
            }
            std::fs::write(&zip, &bytes)?;
            std::fs::read_to_string(src(sums_asset))?
        } else {
            for asset in [zip_asset, sums_asset] {
                if !su::allowed_download(&asset.url, test_override) {
                    bail!("refusing to download {} from {}", asset.name, asset.url);
                }
            }
            let sums = download::get_text(self.http(), &sums_asset.url).await.context("downloading SHA256SUMS")?;
            // One connection, size-checked by the shared downloader; never touches game files.
            let progress: ProgressFn = {
                let (on, size) = (on.clone(), zip_asset.size.unwrap_or(0));
                let core_status = self.updater_handle();
                Arc::new(move |_stage, done, total| {
                    let status = {
                        let mut s = core_status.lock().expect("updater lock");
                        s.done = (size * done).checked_div(total).unwrap_or(0);
                        s.total = size;
                        s.clone()
                    };
                    on(&status);
                })
            };
            let item = Download { url: zip_asset.url.clone(), path: zip.clone(), sha1: None, sha512: None, size: zip_asset.size, max_size: Some(256 * 1024 * 1024) };
            download::ensure_all(self.http(), "Downloading ferro update", vec![item], Verify::Size, 1, &progress).await?;
            sums
        };
        let (install, zip_name, version) = (install.clone(), zip_asset.name.clone(), release.version.clone());
        let zip_path = zip.clone();
        let probe = install.kind != InstallKind::Demo;
        tokio::task::spawn_blocking(move || -> Result<()> {
            su::verify_sha256(&zip_path, &zip_name, &sums)?;
            let hash = su::sha256_file(&zip_path)?;
            su::stage_zip(&install, &zip_path, &version, &hash)?;
            let _ = std::fs::remove_file(&zip_path);
            // Demo payloads are stubs, not programs.
            if probe && let Err(e) = su::probe_staged(&install, &version) {
                su::discard_staged(&install);
                return Err(e);
            }
            Ok(())
        })
        .await??;
        Ok(())
    }

    /// Debug path: pretend a newer version is staged. Restarting then only relaunches; nothing is downloaded.
    pub fn simulate_launcher_update(&self) -> UpdateStatus {
        let current = su::Version::parse(&self.update_current()).unwrap_or(su::Version { major: 0, minor: 0, patch: 0, pre: Vec::new() });
        let next = su::Version { patch: current.patch + 1, pre: Vec::new(), ..current };
        self.set_update(|s| {
            s.phase = UpdatePhase::Ready;
            s.version = Some(next.to_string());
            s.simulated = true;
            s.message = None;
        })
    }

    pub fn note_game_started(&self) {
        self.games_running.fetch_add(1, Ordering::SeqCst);
    }

    pub fn note_game_exited(&self) {
        let mut n = self.games_running.load(Ordering::SeqCst);
        while n > 0 {
            match self.games_running.compare_exchange_weak(n, n - 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => break,
                Err(actual) => n = actual,
            }
        }
    }

    /// Swaps in the staged version, starts the new launcher with the UI's saved state, and waits until it has
    /// drawn its first frame. Any failure rolls back to the old files; the caller keeps running then. Blocking.
    pub fn restart_to_update(&self, ui_state: &serde_json::Value) -> Result<String> {
        if self.games_running.load(Ordering::SeqCst) > 0 {
            bail!("Minecraft is still running. Restart to update after it closes.");
        }
        let status = self.update_status();
        if status.phase != UpdatePhase::Ready {
            bail!("No update is ready to install");
        }
        let target = status.version.clone().unwrap_or_default();
        let current = self.update_current();
        let exe = std::env::current_exe().context("finding the launcher exe")?;
        let install = if status.simulated { None } else { Some(self.update_install().map_err(|e| anyhow!(e))?) };
        if let Some(install) = &install
            && install.kind != InstallKind::Demo
            && exe.parent() != Some(install.dir.as_path())
        {
            bail!("only ferro-ui.exe in {} can restart into the update", install.dir.display());
        }
        self.set_update(|s| s.phase = UpdatePhase::Restarting);
        let result = (|| -> Result<()> {
            let mut journal = None;
            if let Some(install) = &install {
                let staged = su::staged(install).context("the downloaded update is missing; check for updates again")?;
                let swapped = su::swap(install, &staged, &current, &su::stamp())?;
                let _ = su::set_display_version(install, &swapped.to);
                journal = Some((install, swapped));
            }
            let relaunch = (|| -> Result<()> {
                let state_path = self.paths.root.join("cache").join("update-handoff.json");
                crate::fs::write_atomic(&state_path, serde_json::to_string(ui_state)?.as_bytes())?;
                let handoff = su::Handoff::new()?;
                let mut command = std::process::Command::new(&exe);
                command
                    .args(std::env::args_os().skip(1))
                    .env(su::ENV_HANDOFF, &handoff.token)
                    .env(su::ENV_STATE, &state_path)
                    .env(su::ENV_PARENT, std::process::id().to_string());
                // A simulated update only relaunches, so the new process has nothing to announce.
                if status.simulated {
                    command.env_remove(su::ENV_FROM);
                } else {
                    command.env(su::ENV_FROM, &current);
                }
                let mut child = command
                    .spawn()
                    .with_context(|| format!("starting {}", exe.display()))?;
                if let Err(e) = handoff.wait(&mut child, HANDOFF_TIMEOUT) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e);
                }
                Ok(())
            })();
            if let Err(e) = relaunch {
                if let Some((install, mut journal)) = journal {
                    su::rollback(install, &mut journal).context("restoring the old version")?;
                    let _ = su::set_display_version(install, &current);
                }
                return Err(e);
            }
            Ok(())
        })();
        match result {
            Ok(()) => Ok(target),
            Err(e) => {
                let message = format!("{:#}", e.context(format!("Update to {target} failed; still on {current}")));
                self.record_error("update", &message);
                self.set_update(|s| {
                    s.phase = if install.as_ref().is_some_and(|i| su::staged(i).is_some()) || status.simulated { UpdatePhase::Ready } else { UpdatePhase::Error };
                    s.message = Some(message.clone());
                });
                Err(anyhow!(message))
            }
        }
    }

    /// Sent by the UI after its first frame. In a relaunched process this releases the old one, marks the swap
    /// healthy and removes the old files once the old process has exited.
    pub fn confirm_launcher_update(self: &Arc<Self>) -> UpdateStatus {
        let token = std::env::var(su::ENV_HANDOFF).ok();
        if let Some(token) = &token {
            su::signal_handoff(token);
        }
        let current = self.update_current();
        let from = std::env::var(su::ENV_FROM).ok().filter(|from| *from != current);
        if let Ok(install) = self.update_install() {
            let confirmed = su::confirm(&install, &current).is_some();
            if confirmed || token.is_some() {
                let parent = std::env::var(su::ENV_PARENT).ok().and_then(|p| p.parse::<u32>().ok());
                let current = current.clone();
                std::thread::spawn(move || {
                    if let Some(pid) = parent {
                        su::wait_for_exit(pid, Duration::from_secs(60));
                    }
                    su::cleanup(&install, &current);
                });
            }
        }
        self.set_update(|s| {
            if s.phase == UpdatePhase::Idle {
                s.updated_from = from.clone();
            }
        })
    }

    /// CLI: swap in the staged version without a UI, then prove the new `ferro.exe` runs before keeping it.
    pub fn apply_update_offline(&self) -> Result<String> {
        if self.games_running.load(Ordering::SeqCst) > 0 {
            bail!("a game started by this process is still running");
        }
        let install = self.update_install().map_err(|e| anyhow!(e))?;
        let staged = su::staged(&install).context("no update is downloaded; run `ferro update download` first")?;
        let current = self.update_current();
        if !su::is_newer_version(&staged.version, &current) {
            su::discard_staged(&install);
            bail!("the staged update ({}) isn't newer than {current}", staged.version);
        }
        let mut journal = su::swap(&install, &staged, &current, &su::stamp())?;
        let healthy = if install.kind == InstallKind::Demo {
            Ok(())
        } else {
            (|| -> Result<()> {
                let out = std::process::Command::new(install.dir.join("ferro.exe")).arg("--version").output().context("running the new ferro.exe")?;
                let text = String::from_utf8_lossy(&out.stdout);
                if !out.status.success() || !text.contains(&journal.to) {
                    bail!("the new ferro.exe reported {:?} instead of {}", text.trim(), journal.to);
                }
                Ok(())
            })()
        };
        if let Err(e) = healthy {
            su::rollback(&install, &mut journal)?;
            return Err(e.context(format!("rolled back to {current}")));
        }
        let _ = su::set_display_version(&install, &journal.to);
        su::confirm(&install, &journal.to);
        su::cleanup(&install, &journal.to);
        Ok(journal.to)
    }

    fn updater_handle(&self) -> Arc<std::sync::Mutex<UpdateStatus>> {
        self.updater.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_root_checks_stages_and_applies_offline() {
        let root = std::env::temp_dir().join(format!("ferro-demo-update-{}", uuid::Uuid::new_v4().simple()));
        crate::demo::generate(&root, false).unwrap();
        let core = Arc::new(Core::new(Some(root.clone())).unwrap());
        assert_eq!(core.update_current(), crate::demo::DEMO_INSTALLED_VERSION);
        assert_eq!(core.update_channel(), Channel::Stable);
        assert!(core.update_due());
        let startup = core.update_startup();
        assert_eq!(startup.phase, UpdatePhase::Idle);
        assert!(startup.supported, "{startup:?}");

        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let on: StatusFn = {
            let seen = seen.clone();
            Arc::new(move |s: &UpdateStatus| seen.lock().unwrap().push(s.phase))
        };
        let status = rt.block_on(core.check_launcher_update(on.clone())).unwrap();
        assert_eq!(status.phase, UpdatePhase::Ready, "{status:?}");
        assert_eq!(status.version.as_deref(), Some(crate::demo::DEMO_RELEASE_VERSION));
        let phases = seen.lock().unwrap().clone();
        assert_eq!(phases.first(), Some(&UpdatePhase::Checking));
        assert!(phases.contains(&UpdatePhase::Downloading));
        assert!(!core.update_due(), "the check is recorded");

        // A second check finds the staged version without downloading again.
        let again = rt.block_on(core.check_launcher_update(on)).unwrap();
        assert_eq!(again.phase, UpdatePhase::Ready);

        // A running game blocks the restart.
        core.note_game_started();
        assert!(core.restart_to_update(&serde_json::Value::Null).unwrap_err().to_string().contains("still running"));
        core.note_game_exited();

        let to = core.apply_update_offline().unwrap();
        assert_eq!(to, crate::demo::DEMO_RELEASE_VERSION);
        assert_eq!(core.update_current(), crate::demo::DEMO_RELEASE_VERSION);
        let install = core.update_install().unwrap();
        assert!(std::fs::read_to_string(install.dir.join("ferro-ui.exe")).unwrap().contains(crate::demo::DEMO_RELEASE_VERSION));
        assert!(install.dir.join("uninstall.exe").exists());
        let leftovers: Vec<_> = std::fs::read_dir(&install.dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains(".old-")).collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let up_to_date = rt.block_on(core.check_launcher_update(Arc::new(|_| {}))).unwrap();
        assert_eq!(up_to_date.phase, UpdatePhase::UpToDate);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn simulated_update_is_ready_without_files() {
        let root = std::env::temp_dir().join(format!("ferro-sim-update-{}", uuid::Uuid::new_v4().simple()));
        let core = Core::new(Some(root.clone())).unwrap();
        let status = core.simulate_launcher_update();
        assert_eq!(status.phase, UpdatePhase::Ready);
        assert!(status.simulated);
        assert!(!status.supported, "a test binary is a dev build");
        assert!(su::is_newer_version(status.version.as_deref().unwrap(), crate::LAUNCHER_VERSION));
        let _ = std::fs::remove_dir_all(root);
    }
}
