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

/// Counts a long or file-changing operation (launch preparation, installs, Java repairs ...) for as long as it
/// runs; restarting into an update waits until none is left.
pub struct Operation(Arc<Core>);

impl Drop for Operation {
    fn drop(&mut self) {
        self.0.ops_pending.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Core {
    /// Starts counting an operation that a restart into an update must not interrupt.
    pub fn begin_operation(self: &Arc<Self>) -> Operation {
        self.ops_pending.fetch_add(1, Ordering::SeqCst);
        Operation(self.clone())
    }

    /// Launches and other operations are refused while the launcher is swapping itself for an update.
    pub fn refuse_while_restarting(&self) -> Result<()> {
        if self.updater.lock().expect("updater lock").phase == UpdatePhase::Restarting {
            bail!("ferro is restarting to install an update");
        }
        Ok(())
    }

    /// Why the launcher can't restart into an update right now, if anything stops it: a game started by this
    /// process or any other ferro process, or an operation in progress here.
    fn restart_blocker(&self) -> Option<String> {
        if self.games_running.load(Ordering::SeqCst) > 0 {
            return Some("Minecraft is still running. Restart to update after it closes.".into());
        }
        if let Ok(instances) = self.instances()
            && let Some(running) = instances.iter().find(|i| crate::instance::game_is_running(i))
        {
            return Some(format!("{} is still running. Restart to update after it closes.", running.config.name));
        }
        if self.ops_pending.load(Ordering::SeqCst) > 0 {
            return Some("ferro is still working (a launch, download or install). Restart to update when it finishes.".into());
        }
        None
    }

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

    fn edit_check_state(&self, edit: impl FnOnce(&mut su::CheckState)) {
        let mut state = self.check_state();
        edit(&mut state);
        let _ = crate::meta::write_json(&self.check_state_path(), &state);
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

    /// True when the automatic check is due: hourly on Nightly, daily on Stable, and after a failed check
    /// (offline) again after 5 min, then 10, 20, ... up to that interval.
    pub fn update_due(&self) -> bool {
        self.check_state().due(self.update_channel().check_interval(), su::now_unix())
    }

    /// Removes the staged update if this process can take the update lock (it is left for later otherwise).
    fn discard_staged_update(&self, install: &Install) {
        if let Ok(_lock) = su::lock(install, Duration::from_secs(2)) {
            su::discard_staged(install);
        }
    }

    /// Startup work: finish or undo an interrupted swap, tidy `.old-*` files, and pick up an already staged update
    /// (one the current channel wouldn't offer, such as a nightly after switching to Stable, is discarded).
    pub fn update_startup(&self) -> UpdateStatus {
        if let Ok(install) = self.update_install() {
            // The relaunched process tidies after confirming, once the old process has exited.
            if std::env::var_os(su::ENV_HANDOFF).is_none() {
                su::cleanup(&install, &self.update_current());
            }
            if let Some(staged) = su::staged(&install) {
                if staged.offered(self.update_channel(), &self.update_current()) {
                    return self.set_update(|s| {
                        s.phase = UpdatePhase::Ready;
                        s.version = Some(staged.version);
                        s.message = None;
                    });
                }
                self.discard_staged_update(&install);
            }
        }
        self.update_status()
    }

    /// Checks the channel and, when the install can update itself, downloads and stages the new version.
    /// `on` sees every state change. Returns `AlreadyChecking` if a check (or a restart) is running.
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
        self.edit_check_state(|s| s.last_attempt = su::now_unix());
        let status = match self.run_check(&on).await {
            Ok(status) => {
                self.edit_check_state(|s| {
                    s.last_check = su::now_unix();
                    s.failures = 0;
                });
                status
            }
            Err(e) => {
                let message = format!("{e:#}");
                self.record_error("update", &message);
                self.edit_check_state(|s| s.failures = s.failures.saturating_add(1));
                self.set_update(|s| {
                    if previous.phase == UpdatePhase::Ready && staged_still_ready(self, &previous) {
                        // The staged update stays usable, and a failed check while it waits says nothing:
                        // being offline with an update ready isn't worth an error every few minutes.
                        *s = UpdateStatus { message: None, ..previous.clone() };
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
        let Some(release) = su::pick(&releases, self.update_channel(), &current).cloned() else {
            // Nothing newer on this channel: a staged version (say a nightly, now on Stable) is dropped too.
            if let Ok(install) = self.update_install()
                && su::staged(&install).is_some()
            {
                self.discard_staged_update(&install);
            }
            return Ok(self.set_update(|s| {
                s.phase = UpdatePhase::UpToDate;
                s.version = None;
                s.url = None;
                s.message = None;
                s.simulated = false;
            }));
        };
        let install = match self.update_install() {
            Ok(install) => install,
            Err(_) => return Ok(self.linked(&release, None)),
        };
        if release.installable().is_none() {
            return Ok(self.linked(&release, Some(release.not_installable_reason())));
        }
        if let Some(staged) = su::staged(&install)
            && staged.version == release.version
        {
            return Ok(self.set_update(|s| {
                s.phase = UpdatePhase::Ready;
                s.version = Some(release.version.clone());
                s.message = None;
                s.simulated = false;
            }));
        }
        on(&self.set_update(|s| {
            s.phase = UpdatePhase::Downloading;
            s.version = Some(release.version.clone());
            s.message = None;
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

    fn linked(&self, release: &Release, reason: Option<String>) -> UpdateStatus {
        self.set_update(|s| {
            s.phase = UpdatePhase::Available;
            s.version = Some(release.version.clone());
            s.url = Some(release.page_url());
            s.message = reason;
            s.simulated = false;
        })
    }

    async fn fetch_update_releases(&self) -> Result<(Vec<Release>, bool)> {
        if self.is_demo() {
            let text = std::fs::read_to_string(self.paths.root.join(DEMO_RELEASES)).context("reading the demo release list")?;
            return Ok((su::parse_releases(&text)?, false));
        }
        let (url, test_override) = su::releases_url();
        let http = su::update_client(test_override)?;
        Ok((su::fetch_releases(&http, &url).await.context("Couldn't reach GitCafe")?, test_override))
    }

    async fn download_and_stage(&self, install: &Install, release: &Release, test_override: bool, on: &StatusFn) -> Result<()> {
        let assets = release.installable().ok_or_else(|| anyhow!("{}", release.not_installable_reason()))?;
        // The installer doubles as uninstall.exe, so installer installs take it too (when the release has it).
        let setup = assets.setup.filter(|_| matches!(install.kind, InstallKind::Installer | InstallKind::Demo));
        let downloads = install.update_dir().join("download");
        std::fs::create_dir_all(&downloads)?;
        let zip = downloads.join(&assets.zip.name);
        let setup_path = setup.map(|a| downloads.join(&a.name));
        let keys = crate::update_key::trusted_keys(install.kind == InstallKind::Demo);
        let sums = if self.is_demo() {
            // Demo assets are local files; copy them in steps so the progress can be watched.
            let src = |a: &su::Asset| self.paths.root.join(DEMO_ASSETS).join(a.url.trim_start_matches(DEMO_URL_PREFIX));
            let sums = std::fs::read_to_string(src(assets.sums))?;
            su::verify_signature(sums.as_bytes(), &std::fs::read_to_string(src(assets.sig))?, &keys)?;
            let bytes = std::fs::read(src(assets.zip))?;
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
            if let (Some(asset), Some(path)) = (setup, &setup_path) {
                std::fs::copy(src(asset), path)?;
            }
            sums
        } else {
            for asset in [Some(assets.zip), Some(assets.sums), Some(assets.sig), setup].into_iter().flatten() {
                if !su::allowed_download(&asset.url, test_override) {
                    bail!("refusing to download {} from {}", asset.name, asset.url);
                }
            }
            let http = su::update_client(test_override)?;
            let sums = download::get_text(&http, &assets.sums.url).await.context("downloading SHA256SUMS")?;
            let sig = download::get_text(&http, &assets.sig.url).await.context("downloading SHA256SUMS.sig")?;
            // Nothing else is downloaded, let alone run, unless the checksum list is signed by a release key.
            su::verify_signature(sums.as_bytes(), &sig, &keys)?;
            // One connection, size-checked by the shared downloader; never touches game files.
            let size = assets.zip.size.unwrap_or(0) + setup.and_then(|a| a.size).unwrap_or(0);
            let progress: ProgressFn = {
                let on = on.clone();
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
            let mut items = vec![Download { url: assets.zip.url.clone(), path: zip.clone(), sha1: None, sha512: None, size: assets.zip.size, max_size: Some(256 * 1024 * 1024) }];
            if let (Some(asset), Some(path)) = (setup, &setup_path) {
                items.push(Download { url: asset.url.clone(), path: path.clone(), sha1: None, sha512: None, size: asset.size, max_size: Some(128 * 1024 * 1024) });
            }
            download::ensure_all(&http, "Downloading ferro update", items, Verify::Size, 1, &progress).await?;
            sums
        };
        let (install, zip_name, setup_name) = (install.clone(), assets.zip.name.clone(), setup.map(|a| a.name.clone()));
        let staged_release = su::StagedRelease { version: release.version.clone(), prerelease: release.prerelease, sha256: String::new() };
        let zip_path = zip.clone();
        let probe = install.kind != InstallKind::Demo;
        tokio::task::spawn_blocking(move || -> Result<()> {
            let cleanup_downloads = || {
                let _ = std::fs::remove_file(&zip_path);
                if let Some(p) = &setup_path {
                    let _ = std::fs::remove_file(p);
                }
            };
            let result = (|| -> Result<()> {
                su::verify_sha256(&zip_path, &zip_name, &sums)?;
                if let (Some(name), Some(path)) = (&setup_name, &setup_path) {
                    su::verify_sha256(path, name, &sums)?;
                }
                let release = su::StagedRelease { sha256: su::sha256_file(&zip_path)?, ..staged_release };
                // Staging and the start check hold the update lock, so no other ferro process swaps meanwhile.
                let lock = su::lock(&install, Duration::from_secs(30))?;
                su::stage_zip(&lock, &install, &zip_path, &release, setup_path.as_deref())?;
                // Demo payloads are stubs, not programs.
                if probe && let Err(e) = su::probe_staged(&install, &release.version) {
                    su::discard_staged(&install);
                    return Err(e);
                }
                Ok(())
            })();
            cleanup_downloads();
            result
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
        // Checks and downloads hold the same flag, so none of them can stage while this swaps.
        if self.update_busy.swap(true, Ordering::SeqCst) {
            bail!("ferro is still checking for or downloading an update; try again when it finishes");
        }
        let _busy = Busy(&self.update_busy);
        let status = self.update_status();
        if status.phase != UpdatePhase::Ready {
            bail!("No update is ready to install");
        }
        if let Some(blocker) = self.restart_blocker() {
            bail!(blocker);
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
        // A launch or install that started just before the phase changed: give way to it.
        if let Some(blocker) = self.restart_blocker() {
            self.set_update(|s| s.phase = UpdatePhase::Ready);
            bail!(blocker);
        }
        let result = (|| -> Result<()> {
            let handoff = su::Handoff::new()?;
            let mut journal = None;
            if let Some(install) = &install {
                let lock = su::lock(install, Duration::from_secs(10))?;
                let staged = su::staged(install).context("the downloaded update is missing; check for updates again")?;
                let swapped = su::swap(&lock, install, &staged, &current, &su::stamp(), su::Owner::current(), Some(&handoff.token))?;
                // Released so the new process can confirm; the journal names this process as the owner, so no
                // other ferro process resolves the swap while this one waits.
                drop(lock);
                journal = Some((install, swapped));
            }
            let state_path = self.paths.root.join("cache").join("update-handoff.json");
            let mut child = None;
            let relaunch = (|| -> Result<()> {
                crate::fs::write_atomic(&state_path, serde_json::to_string(ui_state)?.as_bytes())?;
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
                let spawned = child.insert(command.spawn().with_context(|| format!("starting {}", exe.display()))?);
                handoff.wait(spawned, HANDOFF_TIMEOUT)
            })();
            let Err(e) = relaunch else { return Ok(()) };
            let Some((install, mut journal)) = journal else {
                if let Some(mut child) = child {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                return Err(e);
            };
            // The new process may have confirmed just as the wait gave up: then it is running and stays.
            let lock = su::lock(install, Duration::from_secs(30)).context("restoring the old version")?;
            if su::read_journal(install).is_some_and(|j| j.stamp == journal.stamp && j.state == su::SwapState::Confirmed) {
                return Ok(());
            }
            if let Some(mut child) = child {
                let _ = child.kill();
                let _ = child.wait();
            }
            su::rollback(&lock, install, &mut journal).context("restoring the old version")?;
            Err(e)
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

    /// Sent by the UI after its first frame. In a relaunched process this marks the swap healthy, releases the old
    /// process and removes the old files once it has exited. Any other process only reports its status: it may
    /// not confirm a swap another running process is waiting on.
    pub fn confirm_launcher_update(self: &Arc<Self>) -> UpdateStatus {
        let token = std::env::var(su::ENV_HANDOFF).ok();
        let current = self.update_current();
        let from = std::env::var(su::ENV_FROM).ok().filter(|from| *from != current);
        let install = self.update_install().ok();
        let confirmed = match (&install, &token) {
            (Some(install), Some(token)) => su::confirm(install, &current, Some(token)).ok().flatten().is_some(),
            _ => false,
        };
        // The old process waits for this signal (a simulated update has no swap to confirm).
        if let Some(token) = &token {
            su::signal_handoff(token);
        }
        if let Some(install) = install
            && (confirmed || token.is_some())
        {
            let parent = std::env::var(su::ENV_PARENT).ok().and_then(|p| p.parse::<u32>().ok());
            let current = current.clone();
            std::thread::spawn(move || {
                if let Some(pid) = parent {
                    su::wait_for_exit(pid, Duration::from_secs(60));
                }
                su::cleanup(&install, &current);
            });
        }
        self.set_update(|s| {
            if s.phase == UpdatePhase::Idle {
                s.updated_from = from.clone();
            }
        })
    }

    /// CLI: swap in the staged version without a UI, then prove the new `ferro.exe` runs before keeping it.
    pub fn apply_update_offline(&self) -> Result<String> {
        if let Some(blocker) = self.restart_blocker() {
            bail!(blocker);
        }
        let install = self.update_install().map_err(|e| anyhow!(e))?;
        let current = self.update_current();
        let lock = su::lock(&install, Duration::from_secs(10))?;
        let staged = su::staged(&install).context("no update is downloaded; run `ferro update download` first")?;
        if !staged.offered(self.update_channel(), &current) {
            su::discard_staged(&install);
            bail!("the staged update ({}) isn't offered on the {} channel for {current}", staged.version, self.update_channel().as_str());
        }
        let mut journal = su::swap(&lock, &install, &staged, &current, &su::stamp(), su::Owner::current(), None)?;
        let healthy = if install.kind == InstallKind::Demo {
            Ok(())
        } else {
            (|| -> Result<()> {
                let out = std::process::Command::new(install.dir.join("ferro.exe")).arg("--version").output().context("running the new ferro.exe")?;
                let text = String::from_utf8_lossy(&out.stdout);
                if !out.status.success() || text.split_whitespace().last() != Some(journal.to.as_str()) {
                    bail!("the new ferro.exe reported {:?} instead of {}", text.trim(), journal.to);
                }
                Ok(())
            })()
        };
        if let Err(e) = healthy {
            su::rollback(&lock, &install, &mut journal)?;
            return Err(e.context(format!("rolled back to {current}")));
        }
        drop(lock);
        su::confirm(&install, &journal.to, None)?.context("confirming the update")?;
        su::cleanup(&install, &journal.to);
        Ok(journal.to)
    }

    fn updater_handle(&self) -> Arc<std::sync::Mutex<UpdateStatus>> {
        self.updater.clone()
    }
}

/// The Ready status from before a failed check still has its staged files (a simulated one has none to lose).
fn staged_still_ready(core: &Core, previous: &UpdateStatus) -> bool {
    previous.simulated || core.update_install().ok().and_then(|i| su::staged(&i)).is_some_and(|s| Some(&s.version) == previous.version.as_ref())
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

        // A running game blocks the restart, including one started by another ferro process, and so does a
        // pending operation (launch preparation, an install ...).
        core.note_game_started();
        assert!(core.restart_to_update(&serde_json::Value::Null).unwrap_err().to_string().contains("still running"));
        assert!(core.apply_update_offline().unwrap_err().to_string().contains("still running"));
        core.note_game_exited();
        let instance = core.instances().unwrap().into_iter().next().unwrap();
        let pid = std::process::id();
        crate::meta::write_json(&instance.dir.join("game-running.json"), &serde_json::json!({ "pid": pid, "creation_time": crate::win::process_creation_time(pid).unwrap() })).unwrap();
        assert!(core.restart_to_update(&serde_json::Value::Null).unwrap_err().to_string().contains("still running"));
        assert!(core.apply_update_offline().unwrap_err().to_string().contains("still running"));
        std::fs::remove_file(instance.dir.join("game-running.json")).unwrap();
        let operation = core.begin_operation();
        assert!(core.restart_to_update(&serde_json::Value::Null).unwrap_err().to_string().contains("still working"));
        drop(operation);
        assert_eq!(core.update_status().phase, UpdatePhase::Ready);

        let to = core.apply_update_offline().unwrap();
        assert_eq!(to, crate::demo::DEMO_RELEASE_VERSION);
        assert_eq!(core.update_current(), crate::demo::DEMO_RELEASE_VERSION);
        let install = core.update_install().unwrap();
        assert!(std::fs::read_to_string(install.dir.join("ferro-ui.exe")).unwrap().contains(crate::demo::DEMO_RELEASE_VERSION));
        assert!(std::fs::read_to_string(install.dir.join("uninstall.exe")).unwrap().contains(crate::demo::DEMO_RELEASE_VERSION), "the uninstaller is updated too");
        assert_eq!(su::read_journal(&install), None, "confirmed and tidied");
        let leftovers: Vec<_> = std::fs::read_dir(&install.dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains(".old-")).collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let up_to_date = rt.block_on(core.check_launcher_update(Arc::new(|_| {}))).unwrap();
        assert_eq!(up_to_date.phase, UpdatePhase::UpToDate);
        let _ = std::fs::remove_dir_all(root);
    }

    fn demo_core(name: &str) -> (PathBuf, Arc<Core>, tokio::runtime::Runtime) {
        let root = std::env::temp_dir().join(format!("ferro-{name}-{}", uuid::Uuid::new_v4().simple()));
        crate::demo::generate(&root, false).unwrap();
        let core = Arc::new(Core::new(Some(root.clone())).unwrap());
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        (root, core, rt)
    }

    fn check(core: &Core, rt: &tokio::runtime::Runtime) -> UpdateStatus {
        rt.block_on(core.check_launcher_update(Arc::new(|_| {}))).unwrap()
    }

    /// Review finding 4: a staged nightly must not be installed after switching to Stable.
    #[test]
    fn channel_switch_discards_a_staged_version_it_would_not_offer() {
        let (root, core, rt) = demo_core("channel");
        // The newer nightly is unsigned: Nightly only links it.
        core.update_config(|c| c.update_channel = Some(Channel::Nightly)).unwrap();
        let nightly = check(&core, &rt);
        assert_eq!(nightly.phase, UpdatePhase::Available, "{nightly:?}");
        assert_eq!(nightly.version.as_deref(), Some(crate::demo::DEMO_UNSIGNED_NIGHTLY));
        assert!(nightly.message.as_deref().unwrap_or("").contains("isn't signed"), "{nightly:?}");
        let install = core.update_install().unwrap();
        assert!(su::staged(&install).is_none());

        core.update_config(|c| c.update_channel = Some(Channel::Stable)).unwrap();
        assert_eq!(check(&core, &rt).phase, UpdatePhase::Ready);
        // Pretend what is staged is a nightly (as if staged before switching): startup drops it on Stable.
        let staged_json = install.update_dir().join("ready").join("staged.json");
        let mut staged: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&staged_json).unwrap()).unwrap();
        staged["prerelease"] = true.into();
        std::fs::write(&staged_json, staged.to_string()).unwrap();
        let fresh = Core::new(Some(root.clone())).unwrap();
        assert_eq!(fresh.update_startup().phase, UpdatePhase::Idle);
        assert!(su::staged(&install).is_none(), "a staged nightly isn't kept on Stable");

        // A check that finds nothing newer on the channel also drops what is staged.
        assert_eq!(check(&core, &rt).phase, UpdatePhase::Ready);
        std::fs::write(root.join(DEMO_RELEASES), r#"{"items":[],"next":null}"#).unwrap();
        assert_eq!(check(&core, &rt).phase, UpdatePhase::UpToDate);
        assert!(su::staged(&install).is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    /// Review finding 5: offline with an update ready, every automatic check used to raise an error toast.
    #[test]
    fn failed_checks_back_off_and_stay_quiet_while_ready() {
        let (root, core, rt) = demo_core("offline");
        assert_eq!(check(&core, &rt).phase, UpdatePhase::Ready);
        std::fs::write(root.join(DEMO_RELEASES), "not json").unwrap();
        std::fs::write(root.join("update.json"), r#"{"last_check":0}"#).unwrap();
        assert!(core.update_due());
        let status = check(&core, &rt);
        assert_eq!(status.phase, UpdatePhase::Ready);
        assert_eq!(status.message, None, "no error while the update waits");
        assert!(!core.update_due(), "the next automatic attempt backs off");
        assert_eq!(core.check_state().failures, 1);
        // Without a staged update the failure is reported.
        let install = core.update_install().unwrap();
        su::discard_staged(&install);
        core.set_update(|s| s.phase = UpdatePhase::Idle);
        assert_eq!(check(&core, &rt).phase, UpdatePhase::Error);
        assert_eq!(core.check_state().failures, 2);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Review finding 2: an update whose SHA256SUMS signature doesn't verify is never staged.
    #[test]
    fn bad_signature_is_refused_before_staging() {
        let (root, core, rt) = demo_core("badsig");
        let sig = root.join(DEMO_ASSETS).join("SHA256SUMS.sig");
        std::fs::write(&sig, crate::update_key::test_sign(b"something else")).unwrap();
        let status = check(&core, &rt);
        assert_eq!(status.phase, UpdatePhase::Error, "{status:?}");
        assert!(status.message.as_deref().unwrap_or("").contains("isn't signed by a trusted"), "{status:?}");
        let install = core.update_install().unwrap();
        assert!(su::staged(&install).is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn launches_are_refused_while_restarting() {
        let (root, core, _rt) = demo_core("restarting");
        core.set_update(|s| s.phase = UpdatePhase::Restarting);
        assert!(core.refuse_while_restarting().is_err());
        core.set_update(|s| s.phase = UpdatePhase::Idle);
        assert!(core.refuse_while_restarting().is_ok());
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
