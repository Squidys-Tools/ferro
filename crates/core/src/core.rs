use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::auth::{self, Account, AccountStore};
use crate::blocked::{self, Watch};
use crate::curseforge::{self, CurseForge};
use crate::content::{self, ContentKind, ContentManifest, UpdateReport};
use crate::demo::{self, Catalog};
use crate::diagnostics::{self, DiagnosticsReport, ErrorLog};
use crate::duplicate;
use crate::download::{ProgressFn, Verify};
use crate::instance::{self, Instance, InstanceConfig, Loader, LoaderKind, version_component};
use crate::java_manage;
use crate::launch::{self, Launched};
use crate::meta::{JavaVersion, LoaderVersion, Manifest, Meta};
use crate::gc::{self, CleanReport};
use crate::icons;
use crate::local_content::{self, LocalInstall};
use crate::launcher_import::{self, ImportCandidate, ImportIssue, ImportReport};
use crate::logs;
use crate::saves;
use crate::servers;
use crate::skins::{self, SkinEntry, SkinLibrary, SkinModel};
use crate::modrinth::{Modrinth, Project, SearchFilter, SearchResults, Version};
use crate::mrpack::{self, ExportOptions, ModpackUpdate};
use crate::paths::Paths;
use crate::preflight::{self, JavaFacts, JavaSource, LaunchCheck, ModFacts};
use crate::settings::{self, InstanceChanges};
use crate::source::{Source, Sources};

/// Runs an operation that may need files CurseForge won't let us download. `$op` is an async block that takes the
/// locks it needs; when it stops with `NeedFiles` (before changing anything), the files are waited for with no locks
/// held, so other content operations, launches and cleanup carry on, and then `$op` runs again. Running it again
/// re-resolves its plan under the locks, so a plan that changed meanwhile is handled like any other run (if it now
/// needs different files, those are waited for too). Copies found while waiting are staged outside the store, so
/// cleanup can't remove them, and any left unused are discarded. A macro rather than an `AsyncFnMut` because those
/// futures aren't provably `Send` for `tokio::spawn` yet.
macro_rules! with_blocked_files {
    ($core:expr, $watch:expr, $op:expr) => {{
        let mut waited = Vec::new();
        // Keeps startup cleanup in any ferro process away from the copies this operation is waiting with.
        let mut hold = None;
        let mut round = 0;
        let result = loop {
            round += 1;
            match $op.await {
                Err(e) => {
                    if let Err(e) = $core.wait_for_blocked(e, round, $watch, &mut waited, &mut hold).await {
                        break Err(e);
                    }
                }
                ok => break ok,
            }
        };
        $core.discard_staged(waited).await;
        drop(hold);
        result
    }};
}

/// Folder inside `instances/` that deleted instances are moved to before removal.
const TRASH: &str = ".trash";


fn is_java_executable(path: &std::path::Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    crate::java::is_java_exe_name(&name)
}

fn valid_launch_plan(instance: &Instance) -> Option<launch::LaunchPlan> {
    crate::meta::read_json::<launch::LaunchPlan>(&instance.plan_path())
        .ok()
        .filter(|plan| plan.key == launch::plan_key(instance))
}

fn cached_java_requirement(paths: &Paths, demo: bool, minecraft: &str) -> Option<JavaVersion> {
    if demo {
        return demo::java_requirement(minecraft).ok();
    }
    crate::meta::cached_vanilla(paths, minecraft)
        .map(|version| version.java_version.unwrap_or(JavaVersion { component: "jre-legacy".into(), major_version: 8 }))
}

fn runtime_component(paths: &Paths, java: &std::path::Path) -> Option<String> {
    let runtime = crate::java::runtime_root_of_exe(java)?;
    (runtime.parent() == Some(paths.runtimes().as_path()))
        .then(|| runtime.file_name().map(|n| n.to_string_lossy().into_owned()))
        .flatten()
}

/// Launcher-wide settings from `<root>/config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Azure app (client) id override for Microsoft sign-in; runtime env wins, then this, then the compiled-in id.
    pub msa_client_id: Option<String>,
    /// UI theme file stem (`themes/<theme>.json`).
    pub theme: Option<String>,
    pub on_launch: OnLaunch,
    /// Panel and dialog transition length in milliseconds (0 = instant).
    pub animation_ms: u32,
    /// Demo data root (`ferro demo`): Modrinth, Mojang and loader queries come from `demo/catalog.json`, installs
    /// write fake files, and launches start a short-lived stand-in process instead of the game.
    pub demo: bool,
    /// How the Instances page sorts its grid.
    pub instances_sort: InstancesSort,
    /// Check for launcher updates automatically (hourly on Nightly, daily on Stable) and download them in the
    /// background; installing waits for "Restart to update".
    #[serde(default = "default_check_updates")]
    pub check_updates: bool,
    /// Release channel; unset follows the running build (a nightly build follows Nightly).
    pub update_channel: Option<crate::self_update::Channel>,
    /// Overrides the CurseForge API key built into this binary. `FERRO_CURSEFORGE_API_KEY` overrides both.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub curseforge_api_key: Option<String>,
}

fn default_check_updates() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Self {
            msa_client_id: None,
            theme: None,
            on_launch: OnLaunch::default(),
            animation_ms: 0,
            demo: false,
            instances_sort: InstancesSort::default(),
            check_updates: default_check_updates(),
            update_channel: None,
            curseforge_api_key: None,
        }
    }
}

/// Instances page ordering. Everything but name sorts newest/most first.
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InstancesSort {
    #[default]
    Name,
    LastPlayed,
    DateCreated,
    PlayTime,
}

/// What the launcher window does once the game is running.
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OnLaunch {
    /// Stay open.
    KeepOpen,
    /// Release the window and GPU resources until the game exits, leaving only a tray icon.
    #[default]
    Hide,
    /// Quit the launcher; the game keeps running.
    Exit,
}

/// What to search Modrinth for.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SearchKind {
    Mod,
    Resourcepack,
    Shader,
    Modpack,
}

#[derive(Debug, Clone, Serialize)]
pub struct VersionSummary {
    pub id: String,
    pub kind: String,
    pub release_time: String,
}

const MAX_DIAGNOSTICS_SNAPSHOTS: usize = 8;

#[derive(Default)]
struct DiagnosticsSnapshots {
    next_id: u64,
    entries: std::collections::VecDeque<(String, DiagnosticsReport)>,
}

impl DiagnosticsSnapshots {
    fn insert(&mut self, report: DiagnosticsReport) -> String {
        self.next_id += 1;
        let id = format!("diag-{}", self.next_id);
        if self.entries.len() >= MAX_DIAGNOSTICS_SNAPSHOTS {
            self.entries.pop_front();
        }
        self.entries.push_back((id.clone(), report));
        id
    }

    fn get(&self, id: &str) -> Option<DiagnosticsReport> {
        self.entries.iter().rev().find(|(k, _)| k == id).map(|(_, r)| r.clone())
    }
}

#[derive(Debug)]
pub(crate) struct PreparedAuth {
    pub auth: auth::LaunchAuth,
    pub reauth: Option<auth::ReauthRequired>,
}

struct LoginCancelGuard<'a> {
    core: &'a Core,
}

impl Drop for LoginCancelGuard<'_> {
    fn drop(&mut self) {
        self.core.login_cancel.lock().expect("login cancel lock").take();
    }
}

/// The one interactive sign-in allowed at a time: the cancellation sender, and — only for the first-party
/// flow — the state and delivery endpoint of the paste-back step. `paste` is installed mid-flow, when sisu
/// has answered and the state the paste must match is known; `LoginPaste` validation lives here so the UI
/// and the CLI share one implementation.
struct LoginSlot {
    tag: u64,
    cancel: tokio::sync::watch::Sender<bool>,
    paste: Option<PasteSlot>,
}

struct PasteSlot {
    state: String,
    tx: crate::first_party::PasteTx,
}

fn persist_account(store: &mut AccountStore, paths: &Paths, account: &Account) -> Result<()> {
    match store.accounts.iter_mut().find(|a| a.uuid == account.uuid) {
        Some(existing) => *existing = account.clone(),
        None => store.upsert(account.clone()),
    }
    store.save(paths)
}

/// Adds a successful interactive sign-in. A re-authentication target is only replaced when it is the same
/// Minecraft account; signing in as a different account must not delete the original one.
fn upsert_signed_in_account(store: &mut AccountStore, replace: Option<&str>, account: &Account) {
    let target = replace.and_then(|target| store.accounts.iter().find(|a| a.uuid == target || a.name.eq_ignore_ascii_case(target)).map(|a| a.uuid.clone()));
    if let Some(target) = target.filter(|target| *target != account.uuid)
        && let Some(existing) = store.accounts.iter_mut().find(|a| a.uuid == target)
        && let Some(mut ms) = existing.microsoft()
    {
        ms.needs_reauth = true;
        ms.reauth_reason.get_or_insert_with(|| "Microsoft sign-in must be renewed".into());
        existing.set_microsoft(ms);
    }
    store.upsert(account.clone());
}

/// Everything the CLI and the UI can do. Owns the HTTP client so connections are reused across operations.
pub struct Core {
    pub paths: Paths,
    http: std::sync::OnceLock<reqwest::Client>,
    /// CurseForge client, `None` when no API key is available (CurseForge is then simply unavailable).
    curseforge: std::sync::OnceLock<Option<CurseForge>>,
    config: std::sync::Mutex<Config>,
    accounts_lock: tokio::sync::Mutex<()>,
    /// Remote auth endpoints; production uses the defaults, tests point them at loopback.
    auth_endpoints: auth::AuthEndpoints,
    /// Opens the browser sign-in page; tests replace it so no real browser appears.
    browser_opener: auth::BrowserOpener,
    /// Sender for the one interactive sign-in allowed at a time, tagged by the caller's sign-in request id.
    login_cancel: std::sync::Mutex<Option<LoginSlot>>,
    /// Serialises edits to instance content manifests.
    content_lock: tokio::sync::Mutex<()>,
    /// Serialises edits to `servers.dat` files.
    servers_lock: tokio::sync::Mutex<()>,
    /// Serialises edits to the skin library index.
    skins_lock: tokio::sync::Mutex<()>,
    /// Anything that downloads into the shared store or game files holds this for reading; cleanup holds it for
    /// writing, so it never deletes a file that's downloaded but not linked or recorded in a plan yet.
    storage_lock: tokio::sync::RwLock<()>,
    /// Serialises launch preparation with modpack replacement for each instance.
    instance_locks: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Set for demo data roots; replaces every network source.
    demo: Option<Catalog>,
    /// Recent launcher errors for built-in diagnostics reports.
    error_log: ErrorLog,
    /// Collected diagnostics snapshots keyed by id so saving and URL generation use the exact reviewed report.
    diagnostics_snapshots: std::sync::Mutex<DiagnosticsSnapshots>,
    /// Launcher self-update state (`updater.rs`).
    pub(crate) updater: Arc<std::sync::Mutex<crate::updater::UpdateStatus>>,
    pub(crate) update_busy: std::sync::atomic::AtomicBool,
    /// Games started through this core that haven't exited; restarting into an update waits for them.
    pub(crate) games_running: std::sync::atomic::AtomicUsize,
    /// Long or file-changing commands in progress (`Core::begin_operation`); restarting into an update waits.
    pub(crate) ops_pending: std::sync::atomic::AtomicUsize,
}

impl Core {
    pub fn new(root: Option<PathBuf>) -> Result<Self> {
        Self::new_with_auth_endpoints(root, auth::AuthEndpoints::default())
    }

    pub(crate) fn new_with_auth_endpoints(root: Option<PathBuf>, auth_endpoints: auth::AuthEndpoints) -> Result<Self> {
        let paths = Paths::resolve(root)?;
        std::fs::create_dir_all(&paths.root).with_context(|| format!("creating {}", paths.root.display()))?;
        let config: Config = match std::fs::read_to_string(paths.config()) {
            Ok(text) => toml::from_str(&text).context("parsing config.toml")?,
            Err(_) => Config::default(),
        };
        let demo = if config.demo && paths.root.join(demo::MARKER).exists() { Some(Catalog::load(&paths)?) } else { None };
        mrpack::recover_updates(&paths)?;
        // Blocked CurseForge files staged by an operation that never finished (skipped while one is waiting).
        blocked::clean_stale(&paths);
        Ok(Self {
            paths,
            http: Default::default(),
            curseforge: Default::default(),
            config: std::sync::Mutex::new(config),
            accounts_lock: Default::default(),
            auth_endpoints,
            browser_opener: Arc::new(crate::sys::open_url),
            login_cancel: Default::default(),
            content_lock: Default::default(),
            servers_lock: Default::default(),
            skins_lock: Default::default(),
            storage_lock: Default::default(),
            instance_locks: Default::default(),
            demo,
            error_log: ErrorLog::default(),
            diagnostics_snapshots: Default::default(),
            updater: Default::default(),
            update_busy: Default::default(),
            games_running: Default::default(),
            ops_pending: Default::default(),
        })
    }

    pub fn is_demo(&self) -> bool {
        self.demo.is_some()
    }

    pub(crate) fn http(&self) -> &reqwest::Client {
        self.http.get_or_init(crate::download::client)
    }

    fn curseforge(&self) -> Option<&CurseForge> {
        self.curseforge
            .get_or_init(|| curseforge::resolve_key(self.config().curseforge_api_key.as_deref()).map(CurseForge::new))
            .as_ref()
    }

    /// True when CurseForge can be browsed (a key is available, or demo data answers offline).
    pub fn curseforge_available(&self) -> bool {
        self.demo.is_some() || self.curseforge().is_some()
    }

    /// Where blocked CurseForge files are looked for when the caller didn't say: the demo root's fake Downloads
    /// folder on demo data, otherwise the user's Downloads folder.
    pub fn default_downloads_dir(&self) -> Option<PathBuf> {
        if self.demo.is_some() { Some(demo::downloads_dir(&self.paths)) } else { blocked::downloads_dir() }
    }

    fn watch_with_defaults(&self, watch: &Watch) -> Watch {
        let mut watch = watch.clone();
        if watch.dirs.is_empty() {
            watch.dirs.extend(self.default_downloads_dir());
        }
        watch
    }

    fn sources<'a>(&'a self, watch: &'a Watch) -> Sources<'a> {
        Sources { http: self.http(), cf: self.curseforge(), watch }
    }

    /// After an operation stopped with `NeedFiles`: waits for the files (no locks are held here) and says whether to run
    /// the operation again. Anything else ends the run.
    async fn wait_for_blocked(&self, err: anyhow::Error, round: usize, watch: &Watch, waited: &mut Vec<blocked::BlockedFile>, hold: &mut Option<blocked::StagingHold>) -> Result<()> {
        const ROUNDS: usize = 4;
        match err.downcast::<blocked::NeedFiles>() {
            Ok(need) if round < ROUNDS => {
                if hold.is_none() {
                    *hold = Some(blocked::hold_staging(&self.paths)?);
                }
                let mut files = need.0;
                let waiting = blocked::wait(&self.paths, &mut files, watch).await;
                waited.extend(files);
                waiting
            }
            Ok(need) => Err(anyhow::anyhow!("{need}")),
            Err(e) => Err(e),
        }
    }

    async fn discard_staged(&self, waited: Vec<blocked::BlockedFile>) {
        if !waited.is_empty() {
            let paths = self.paths.clone();
            let _ = tokio::task::spawn_blocking(move || blocked::discard_staged(&paths, &waited)).await;
        }
    }

    fn instance_lock(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.instance_locks
            .lock()
            .expect("instance lock map")
            .entry(id.to_string())
            .or_default()
            .clone()
    }

    fn meta(&self) -> Meta<'_> {
        Meta { http: self.http(), paths: &self.paths }
    }

    async fn manifest(&self) -> Result<Manifest> {
        match &self.demo {
            Some(cat) => Ok(cat.manifest()),
            None => self.meta().manifest(false).await,
        }
    }

    async fn latest_loader(&self, kind: LoaderKind, minecraft: &str) -> Result<String> {
        match &self.demo {
            Some(cat) => demo::newest_stable(&cat.loader_versions(kind, minecraft)).with_context(|| format!("{} has no loader for Minecraft {minecraft}", kind.as_str())),
            None => self.meta().latest_loader(kind, minecraft).await,
        }
    }

    /// Vanilla version metadata for the version gate: demo roots synthesize it offline (truthful about Java
    /// components and macOS native coverage — see `demo::vanilla_json`), real roots fetch it and fail open
    /// when it can't be fetched, so the launch-time gate stays the authoritative refusal.
    async fn vanilla_metadata(&self, entry: &crate::meta::ManifestEntry) -> Option<crate::meta::VersionJson> {
        match &self.demo {
            Some(_) => Some(demo::vanilla_json(&entry.id)),
            None => self.meta().vanilla(entry).await.ok(),
        }
    }

    pub fn msa_client_id(&self) -> Option<String> {
        auth::resolve_client_id(self.config().msa_client_id)
    }

    /// True when Microsoft sign-in can be started. Always true in practice: a configured application id
    /// uses the third-party chain, and every other build falls back to the first-party device-key flow
    /// (demo roots use a deterministic local sign-in). The config event keeps the field for wire compat.
    pub fn msa_available(&self) -> bool {
        true
    }

    pub fn config(&self) -> Config {
        self.config.lock().expect("config lock").clone()
    }

    /// Applies `edit` and writes `config.toml`.
    pub fn update_config(&self, edit: impl FnOnce(&mut Config)) -> Result<Config> {
        let mut config = self.config.lock().expect("config lock");
        edit(&mut config);
        let bytes = toml::to_string_pretty(&*config)?;
        crate::fs::write_atomic(&self.paths.config(), bytes.as_bytes())?;
        Ok(config.clone())
    }

    pub async fn versions(&self, snapshots: bool) -> Result<Vec<VersionSummary>> {
        let manifest = self.manifest().await?;
        Ok(manifest
            .versions
            .into_iter()
            .filter(|v| snapshots || v.kind == "release")
            .map(|v| VersionSummary { id: v.id, kind: v.kind, release_time: v.release_time })
            .collect())
    }

    pub async fn loader_versions(&self, kind: LoaderKind, minecraft: &str) -> Result<Vec<LoaderVersion>> {
        version_component("Minecraft", minecraft)?;
        match &self.demo {
            Some(cat) => Ok(cat.loader_versions(kind, minecraft)),
            None => self.meta().loader_versions(kind, minecraft).await,
        }
    }

    /// Creates an instance. `minecraft` may be `latest`/`snapshot`; a missing loader version picks the newest stable one.
    pub async fn create_instance(
        &self,
        name: &str,
        minecraft: &str,
        loader: Option<LoaderKind>,
        loader_version: Option<String>,
    ) -> Result<Instance> {
        version_component("Minecraft", minecraft)?;
        if let Some(version) = loader_version.as_deref() {
            version_component("loader", version)?;
        }
        let manifest = self.manifest().await?;
        let entry = manifest.find(minecraft)?;
        let minecraft = entry.id.clone();
        // The macOS-arm64 launch gate applies here too: creating an instance for a version that can never
        // start on this host is refused outright when metadata proves it. The proof is best-effort — an
        // offline client that can't fetch the version JSON still creates the instance, and the launch-time
        // gate in `prepare` remains the authoritative refusal. Demo roots are *not* exempt: their metadata
        // is synthesized truthfully (see `demo::vanilla_json`), so an unsupported version is proven
        // deterministic offline and the refusal is the same one a real user would see — the demo's value
        // for the unsupported-version UI story depends on it.
        if crate::version_support::gate_active()
            && let Some(vanilla) = self.vanilla_metadata(entry).await
        {
            let env = crate::rules::Env::current();
            crate::version_support::check_launchable(&vanilla, &env)?;
        }
        let loader = match loader {
            None => Loader::Vanilla,
            Some(kind) => {
                let version = match loader_version {
                    Some(v) => v,
                    None => self.latest_loader(kind, &minecraft).await?,
                };
                kind.with_version(version)
            }
        };
        let config = InstanceConfig { name: name.to_string(), minecraft, loader, java: Default::default(), window: None, modpack: None, group: None, created: 0 };
        instance::create(&self.paths, config)
    }

    pub fn instances(&self) -> Result<Vec<Instance>> {
        instance::list(&self.paths)
    }

    pub fn accounts(&self) -> Result<AccountStore> {
        AccountStore::load(&self.paths)
    }

    async fn update_accounts<T>(&self, f: impl FnOnce(&mut AccountStore) -> Result<T>) -> Result<T> {
        let _guard = self.accounts_lock.lock().await;
        let _file = auth::lock_account_store(&self.paths).await?;
        let mut store = AccountStore::load(&self.paths)?;
        let out = f(&mut store)?;
        store.save(&self.paths)?;
        Ok(out)
    }

    pub async fn login_microsoft(&self, cancel_tag: u64, on_prompt: impl FnOnce(&auth::LoginPrompt) + Send) -> Result<Account> {
        self.login_microsoft_replacing(cancel_tag, None, on_prompt).await
    }

    /// Interactive sign-in for a re-authentication prompt. Only after the new sign-in succeeds does the target change;
    /// when it is the same Minecraft account this is simply a credential replacement.
    ///
    /// Which chain runs is decided here: a configured application id (env, config or compile-time) uses the
    /// standard third-party browser/device-code race unchanged; otherwise sign-in falls back to the
    /// first-party device-key flow (`first_party.rs`), so Microsoft sign-in works on every build.
    pub async fn login_microsoft_replacing(&self, cancel_tag: u64, replace: Option<&str>, on_prompt: impl FnOnce(&auth::LoginPrompt) + Send) -> Result<Account> {
        let rx = {
            let mut active = self.login_cancel.lock().expect("login cancel lock");
            if active.is_some() {
                anyhow::bail!("a Microsoft sign-in is already in progress");
            }
            let (tx, rx) = tokio::sync::watch::channel(false);
            *active = Some(LoginSlot { tag: cancel_tag, cancel: tx, paste: None });
            rx
        };
        // If this future is dropped, the guard still frees the slot for a later sign-in.
        let _cancel_guard = LoginCancelGuard { core: self };
        let account = if self.demo.is_some() {
            auth::demo_sign_in(on_prompt, rx).await?
        } else if let Some(client_id) = self.msa_client_id() {
            auth::sign_in(self.http(), &self.auth_endpoints, &client_id, on_prompt, rx, self.browser_opener.clone()).await?
        } else {
            let (paste_tx, paste_rx) = crate::first_party::paste_channel();
            let paste_ready = {
                move |state: &str| {
                    if let Ok(mut active) = self.login_cancel.lock()
                        && let Some(slot) = active.as_mut()
                    {
                        slot.paste = Some(PasteSlot { state: state.to_string(), tx: paste_tx });
                    }
                }
            };
            crate::first_party::sign_in(self.http(), &self.auth_endpoints, &self.paths, on_prompt, paste_ready, paste_rx, rx, self.browser_opener.clone()).await?
        };
        self.update_accounts(|s| {
            upsert_signed_in_account(s, replace, &account);
            Ok(())
        })
        .await?;
        Ok(account)
    }

    /// Delivers the pasted redirect text to the first-party sign-in waiting for it. Validation — no code,
    /// a state from another session, a decline — is answered here, so both the UI dialog and the CLI can
    /// show exactly why a paste was refused. `Err` is the user-facing rejection; `Ok(false)` means no
    /// sign-in is waiting for a paste right now (never started, wrong flow, or the paste was already
    /// accepted); `Ok(true)` means the paste was accepted and sign-in is finishing.
    pub fn login_paste(&self, cancel_tag: u64, text: &str) -> std::result::Result<bool, String> {
        let active = self.login_cancel.lock().expect("login cancel lock");
        let Some(slot) = active.as_ref() else {
            return Ok(false);
        };
        if cancel_tag != 0 && slot.tag != cancel_tag {
            return Ok(false);
        }
        let Some(paste) = slot.paste.as_ref() else {
            return Ok(false);
        };
        let outcome = crate::first_party::parse_login_paste(text, &paste.state)?;
        let _ = paste.tx.send(outcome);
        Ok(true)
    }

    /// Cancels the interactive sign-in with this tag. A cancel for an older request must never hit a later sign-in.
    pub fn cancel_login(&self, cancel_tag: u64) -> bool {
        self.login_cancel.lock().expect("login cancel lock").as_ref().is_some_and(|slot| slot.tag == cancel_tag && slot.cancel.send(true).is_ok())
    }

    /// UI commands are concurrent, so a fast Cancel can reach the core just before its sign-in command registers.
    /// Wait briefly for that sign-in rather than losing the cancellation; a stale click simply times out harmlessly.
    pub async fn cancel_login_wait(&self, cancel_tag: u64) -> bool {
        for _ in 0..100 {
            if self.cancel_login(cancel_tag) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    }

    pub async fn add_offline(&self, name: &str) -> Result<Account> {
        let demo = self.demo.is_some();
        let account = auth::offline(name);
        self.update_accounts(|s| {
            if !auth::offline_accounts_allowed(s, demo) {
                anyhow::bail!(auth::OFFLINE_GATE_MESSAGE);
            }
            s.upsert(account.clone());
            Ok(())
        })
        .await?;
        Ok(account)
    }

    pub fn offline_accounts_allowed(&self) -> Result<bool> {
        let store = AccountStore::load(&self.paths)?;
        Ok(auth::offline_accounts_allowed(&store, self.demo.is_some()))
    }

    /// Loads and, when needed, renews launch credentials. The account lock serialises refresh-token use because
    /// Microsoft rotates the token on every refresh; a rotated token is persisted before the Minecraft chain starts.
    pub(crate) async fn prepare_auth(&self, account_selector: Option<&str>) -> Result<PreparedAuth> {
        let client_id = self.msa_client_id();
        let demo = self.demo.is_some();
        let _guard = self.accounts_lock.lock().await;
        let _file = auth::lock_account_store(&self.paths).await?;
        let mut store = AccountStore::load(&self.paths)?;
        let mut account = store.select(account_selector)?.clone();
        if matches!(account.kind, auth::AccountKind::Offline) {
            if !auth::offline_accounts_allowed(&store, demo) {
                anyhow::bail!(auth::OFFLINE_GATE_MESSAGE);
            }
            return Ok(PreparedAuth { auth: auth::launch_auth(&account), reauth: None });
        }
        if demo {
            return Ok(PreparedAuth { auth: auth::launch_auth(&account), reauth: None });
        }
        let Some(mut ms) = account.microsoft() else {
            anyhow::bail!("account is neither Microsoft nor offline");
        };

        // Refresh dispatch keys off the application id recorded on the account, because a Microsoft
        // refresh token is bound to the application that issued it: first-party accounts refresh through
        // the device-key chain, everything else through the configured application's v2 chain.
        let first_party = ms.client_id.as_deref() == Some(crate::first_party::FIRST_PARTY_CLIENT_ID);
        let mismatch = !first_party
            && match (&ms.client_id, &client_id) {
                (Some(stored), Some(current)) => stored != current,
                // No current application id is unavailable sign-in configuration, not proof of a mismatch.
                (Some(_), None) | (None, _) => false,
            };
        if mismatch {
            let reason = "this account was signed in with a different Microsoft application id".to_string();
            ms.needs_reauth = true;
            ms.reauth_reason = Some(reason);
            account.set_microsoft(ms.clone());
            persist_account(&mut store, &self.paths, &account)?;
        } else if ms.expires_at < auth::now() + 300 && !ms.needs_reauth {
            // Both chains hand back the MS access token and its rotation as one `MsToken`. The v2 grant
            // goes to the application the token belongs to: a refresh token is bound to the id that issued
            // it, so the account's own recorded id is usable even when this build configures none (or a
            // different one — a mismatch is flagged before we get here).
            let v2_id = client_id.as_deref().or(ms.client_id.as_deref());
            let grant: Option<(String, auth::AuthResult<auth::MsToken>)> = if first_party {
                let grant = crate::first_party::refresh_grant(self.http(), &self.auth_endpoints, &ms.refresh_token).await.map(|g| g.ms);
                Some((crate::first_party::FIRST_PARTY_CLIENT_ID.to_string(), grant))
            } else if let Some(id) = v2_id {
                let grant = auth::refresh_ms_token(self.http(), &self.auth_endpoints, id, &ms.refresh_token).await;
                Some((id.to_string(), grant))
            } else {
                None
            };
            if let Some((id, grant)) = grant {
                match grant {
                    Ok(token) => {
                        let ms_access_token = token.access_token.clone();
                        ms.refresh_token = token.refresh_token.clone();
                        ms.client_id = Some(id);
                        account.set_microsoft(ms.clone());
                        // The old refresh token is dead now. Save the rotation before any later step can lose it.
                        persist_account(&mut store, &self.paths, &account)?;
                        let session = if first_party {
                            crate::first_party::refresh_minecraft_session(self.http(), &self.auth_endpoints, &self.paths, &ms_access_token).await
                        } else {
                            auth::minecraft_session(self.http(), &self.auth_endpoints, &ms_access_token).await
                        };
                        match session {
                            Ok(session) => {
                                account.uuid = session.uuid;
                                account.name = session.name;
                                ms.access_token = session.access_token;
                                ms.expires_at = session.expires_at;
                                ms.ownership_verified = Some(session.ownership_verified);
                                ms.needs_reauth = false;
                                ms.reauth_reason = None;
                                account.set_microsoft(ms.clone());
                                persist_account(&mut store, &self.paths, &account)?;
                            }
                            Err(err) if err.kind().is_transient() && ms.expires_at > auth::now() + 30 => {}
                            Err(err) => {
                                if err.kind().revokes_ownership() {
                                    ms.ownership_verified = None;
                                    account.set_microsoft(ms.clone());
                                    persist_account(&mut store, &self.paths, &account)?;
                                }
                                return Err(err.into());
                            }
                        }
                    }
                    Err(err) if err.kind() == auth::AuthErrorKind::InvalidGrant => {
                        ms.needs_reauth = true;
                        ms.reauth_reason = Some(err.to_string());
                        account.set_microsoft(ms.clone());
                        persist_account(&mut store, &self.paths, &account)?;
                    }
                    Err(err) => {
                        // A token that is still usable may launch now; refresh is retried on a later launch.
                        if ms.expires_at <= auth::now() + 30 {
                            return Err(err.into());
                        }
                    }
                }
            } else {
                // Legacy accounts predate recorded application ids. With nothing configured there is no way
                // to refresh them, but sign-in itself is always available (first-party fallback), so this
                // renews interactively instead of being a dead end.
                ms.needs_reauth = true;
                ms.reauth_reason = Some("this account was signed in before ferro recorded the Microsoft application id, so it must sign in once more".to_string());
                account.set_microsoft(ms.clone());
                persist_account(&mut store, &self.paths, &account)?;
            }
        }

        if ms.needs_reauth {
            let required = auth::ReauthRequired {
                account: account.uuid.clone(),
                name: account.name.clone(),
                reason: ms.reauth_reason.clone().unwrap_or_else(|| "Microsoft sign-in must be renewed".into()),
            };
            if ms.expires_at > auth::now() + 30 {
                return Ok(PreparedAuth { auth: auth::launch_auth(&account), reauth: Some(required) });
            }
            return Err(required.into());
        }
        Ok(PreparedAuth { auth: auth::launch_auth(&account), reauth: None })
    }

    pub async fn set_default_account(&self, which: &str) -> Result<()> {
        self.update_accounts(|s| {
            let uuid = s.select(Some(which))?.uuid.clone();
            s.default = Some(uuid);
            Ok(())
        })
        .await
    }

    pub async fn remove_account(&self, uuid: &str) -> Result<()> {
        self.update_accounts(|s| s.remove(uuid)).await
    }

    pub fn skin_library(&self) -> Result<SkinLibrary> {
        skins::load(&self.paths)
    }

    async fn update_skins<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let _guard = self.skins_lock.lock().await;
        f()
    }

    pub async fn import_skin(&self, path: &std::path::Path) -> Result<(SkinLibrary, SkinEntry)> {
        self.update_skins(|| skins::import(&self.paths, path)).await
    }

    pub async fn rename_skin(&self, skin: &str, name: &str) -> Result<(SkinLibrary, SkinEntry)> {
        self.update_skins(|| skins::rename(&self.paths, skin, name)).await
    }

    pub async fn set_skin_model(&self, skin: &str, model: SkinModel) -> Result<(SkinLibrary, SkinEntry)> {
        self.update_skins(|| skins::set_model(&self.paths, skin, model)).await
    }

    pub async fn select_skin(&self, account: &str, skin: &str) -> Result<(SkinLibrary, SkinEntry)> {
        let store = self.accounts()?;
        if !store.accounts.iter().any(|a| a.uuid == account) {
            anyhow::bail!("no account with id {account}");
        }
        self.update_skins(|| skins::select(&self.paths, account, skin)).await
    }

    pub async fn delete_skin(&self, skin: &str) -> Result<(SkinLibrary, SkinEntry)> {
        self.update_skins(|| skins::delete(&self.paths, skin)).await
    }

    pub async fn skin_preview(&self, skin: &str) -> Result<(u32, u32, Vec<u8>)> {
        let _guard = self.skins_lock.lock().await;
        skins::preview(&self.paths, skin)
    }

    /// Records a session: `seconds` = None when the game starts, Some(played) when it exits.
    pub fn record_play(&self, instance: &str, seconds: Option<u64>) -> Result<()> {
        let instance = self.instance(instance)?;
        instance.update_stats(|s| match seconds {
            None => {
                s.last_played = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
                s.sessions += 1;
            }
            Some(played) => s.play_seconds += played,
        })?;
        Ok(())
    }

    /// Runs the offline pre-launch checks for one instance. Every fact is local: the Java requirement comes from
    /// a valid launch plan or already-cached metadata, content is reconciled with the filesystem without writes,
    /// and unknown facts skip their check instead of touching the network.
    pub async fn launch_check(&self, id: &str) -> Result<LaunchCheck> {
        let instance = self.instance(id)?;
        let plan = valid_launch_plan(&instance);
        let cached_requirement = cached_java_requirement(&self.paths, self.demo.is_some(), &instance.config.minecraft);
        // Host-compatibility gate, offline-only like every other preflight fact: evaluate it only from
        // already-known metadata — cached real version JSONs, or the demo catalog's synthesized equivalents.
        // Unknown metadata skips the check; launch's hard refusal in `prepare` stays authoritative.
        let version_refusal = if !crate::version_support::gate_active() {
            None
        } else {
            let metadata = if self.demo.is_some() {
                Some(demo::vanilla_json(&instance.config.minecraft))
            } else {
                crate::meta::cached_vanilla(&self.paths, &instance.config.minecraft)
            };
            metadata.and_then(|v| {
                let mut env = crate::rules::Env::current();
                if instance.config.window.is_some() {
                    env.features.insert("has_custom_resolution");
                }
                crate::version_support::refusal_if_blocked(&v, &env)
            })
        };
        let required_java_major = plan.as_ref().map(|p| p.java_major).or(cached_requirement.as_ref().map(|r| r.major_version));
        let java = match &instance.config.java.path {
            Some(path) => {
                // Launch spawns this path verbatim, so only that exact java.exe/javaw.exe file is usable. Demo roots
                // additionally stay self-contained and treat host paths as unavailable.
                let contained = self.demo.is_none() || std::path::absolute(path).is_ok_and(|p| p.starts_with(&self.paths.root));
                let present = contained && is_java_executable(path) && path.is_file();
                let install = present.then(|| java_manage::inspect_java(path, "Instance setting")).flatten();
                JavaFacts {
                    source: JavaSource::Custom { path: path.clone(), present },
                    major: install.and_then(|i| (i.major > 0).then_some(i.major)),
                }
            }
            None => {
                let component = cached_requirement
                    .as_ref()
                    .map(|r| r.component.clone())
                    .or_else(|| plan.as_ref().and_then(|p| runtime_component(&self.paths, &p.java)))
                    .unwrap_or_else(|| "managed runtime".into());
                let exe = plan
                    .as_ref()
                    .map(|p| p.java.clone())
                    .or_else(|| cached_requirement.as_ref().map(|r| crate::java::runtime_exe(&self.paths.runtimes().join(&r.component))));
                let (installed, major) = match exe.as_ref() {
                    Some(exe) => {
                        let install = java_manage::inspect_java(exe, "Mojang runtime");
                        (exe.is_file(), install.and_then(|i| (i.major > 0).then_some(i.major)))
                    }
                    None => (false, None),
                };
                JavaFacts { source: JavaSource::Managed { component, installed }, major }
            }
        };
        let manifest = content::reconcile_for_preflight(&instance)?;
        let mut project_names = BTreeMap::new();
        if let Some(cat) = &self.demo {
            project_names.extend(cat.projects.iter().map(|p| (p.hit.project_id.clone(), p.hit.title.clone())));
        }
        let mut mods: Vec<ModFacts> = manifest.entries.iter().filter_map(ModFacts::from_entry).collect();
        if preflight::needs_jar_facts(&mods, &instance.config.loader) {
            // Read-only: a requirement recorded with one source's project id may be installed from the other source.
            let files: Vec<Option<PathBuf>> = manifest
                .entries
                .iter()
                .filter(|e| e.kind == ContentKind::Mod)
                .map(|e| e.enabled.then(|| e.path(&instance.game_dir())))
                .collect();
            let jars = tokio::task::spawn_blocking(move || {
                files.into_iter().map(|f| f.map(|p| preflight::JarFacts::from(crate::mod_ids::read(&p)))).collect::<Vec<_>>()
            })
            .await?;
            for (m, jar) in mods.iter_mut().zip(jars) {
                m.jar = jar;
            }
        }
        let facts = preflight::LaunchFacts {
            required_java_major,
            java,
            memory_min_mb: instance.config.java.memory_min_mb,
            memory_max_mb: instance.config.java.memory_max_mb,
            total_memory_mb: self.physical_memory_mb(),
            instance_loader: instance.config.loader.clone(),
            minecraft: instance.config.minecraft.clone(),
            mods,
            free_disk_bytes: self.free_disk_bytes(),
            project_names,
            version_refusal,
        };
        Ok(preflight::evaluate(&facts))
    }

    pub async fn launch(&self, instance: &str, account: Option<&str>, server: Option<&str>, verify: Verify, ignore_checks: bool, progress: &ProgressFn) -> Result<Launched> {
        let requested = instance::find(&self.paths, instance)?;
        let server = server.map(servers::ServerAddress::parse).transpose()?;
        let instance_lock = self.instance_lock(&requested.id);
        let _instance_guard = instance_lock.lock().await;
        let instance = instance::find(&self.paths, &requested.id)?;
        let operation_lock = if instance.config.modpack.is_some() || mrpack::has_update_journal(&instance.dir) {
            Some(mrpack::lock_instance_operation(&instance)?)
        } else {
            None
        };
        if operation_lock.is_some() {
            mrpack::recover_instance_updates(&instance.dir)?;
        }
        let instance = if operation_lock.is_some() {
            instance::find(&self.paths, &instance.id)?
        } else {
            instance
        };
        let mut check = None;
        if !ignore_checks {
            let gathered = self.launch_check(&instance.id).await?;
            if gathered.has_blocking() {
                return Err(preflight::LaunchCheckError {
                    instance_id: instance.id.clone(),
                    instance_name: instance.config.name.clone(),
                    check: gathered,
                }
                .into());
            }
            check = Some(gathered);
        }
        let prepared = self.prepare_auth(account).await?;
        let auth = prepared.auth;
        let mut launched = if let Some(cat) = &self.demo {
            demo::launch(cat, &instance, server.as_ref(), progress).await?
        } else {
            let _storage = self.storage_lock.read().await;
            launch::launch(self.http(), &self.paths, &instance, &auth, server.as_ref(), verify, progress).await?
        };
        launched.check = check;
        launched.auth_required = prepared.reauth;
        let pid = launched.child.id();
        if let Err(e) = instance::note_launch(&instance, pid) {
            let _ = launched.child.kill();
            return Err(e);
        }
        Ok(launched)
    }
}

impl Core {
    fn instance(&self, id: &str) -> Result<Instance> {
        instance::find(&self.paths, id)
    }

    /// Searches Modrinth or CurseForge. With an instance, results are limited to its Minecraft version and loader.
    pub async fn search(&self, source: Source, query: &str, kind: SearchKind, instance: Option<&str>, offset: u32) -> Result<SearchResults> {
        let instance = instance.map(|i| self.instance(i)).transpose()?;
        let (project_type, loaders): (&str, &[&str]) = match (kind, &instance) {
            (SearchKind::Modpack, _) => ("modpack", &["fabric", "quilt", "neoforge", "forge"]),
            (SearchKind::Mod, Some(i)) => ("mod", ContentKind::Mod.loaders(&i.config.loader)),
            (SearchKind::Mod, None) => ("mod", &["fabric", "quilt", "neoforge", "forge"]),
            (SearchKind::Resourcepack, _) => ("resourcepack", &[]),
            (SearchKind::Shader, _) => ("shader", &[]),
        };
        let game_version = instance.as_ref().filter(|_| kind != SearchKind::Modpack).map(|i| i.config.minecraft.as_str());
        if let Some(cat) = &self.demo {
            return Ok(cat.search(source, query, project_type, game_version, loaders, offset, 20));
        }
        if source == Source::Curseforge {
            let cf = self.curseforge().context(crate::source::CURSEFORGE_UNAVAILABLE)?;
            let class = curseforge::class_for(project_type).context("unknown project type")?;
            // CurseForge filters by one loader. A Quilt instance's list ends with Fabric, which has far more mods.
            let loader = if kind == SearchKind::Mod && game_version.is_some() { loaders.last().copied() } else { None };
            return cf.search(query, class, game_version, loader, offset, 20).await;
        }
        let filter = SearchFilter { project_type, game_version, loaders };
        Modrinth { http: self.http() }.search(query, &filter, offset, 20).await
    }

    pub async fn content(&self, instance: &str) -> Result<ContentManifest> {
        let instance = self.instance(instance)?;
        let _guard = self.content_lock.lock().await;
        if self.demo.is_some() {
            let manifest = content::sync_local(&instance)?;
            content::save(&instance, &manifest)?;
            return Ok(manifest);
        }
        let watch = Watch::none();
        content::sync(&self.sources(&watch), &instance).await
    }

    pub async fn install_content(&self, instance: &str, project: &str, version: Option<&str>, watch: &Watch, progress: &ProgressFn) -> Result<ContentManifest> {
        let instance = self.instance(instance)?;
        let watch = self.watch_with_defaults(watch);
        let manifest = with_blocked_files!(self, &watch, async {
                let _storage = self.storage_lock.read().await;
                let _guard = self.content_lock.lock().await;
                match &self.demo {
                    Some(cat) => demo::install_watched(cat, &self.paths, &instance, project, version, true, &watch).await,
                    None => content::install(&self.sources(&watch), &self.paths, &instance, Some(project), version, true, progress).await,
                }
            })?;
        self.clean_store().await?;
        Ok(manifest)
    }

    pub async fn remove_content(&self, instance: &str, kind: ContentKind, file_name: &str) -> Result<ContentManifest> {
        let instance = self.instance(instance)?;
        let manifest = {
            let _guard = self.content_lock.lock().await;
            content::remove(&instance, kind, file_name)?
        };
        self.clean_store().await?;
        Ok(manifest)
    }

    pub async fn set_content_enabled(&self, instance: &str, kind: ContentKind, file_name: &str, enabled: bool) -> Result<ContentManifest> {
        let instance = self.instance(instance)?;
        let _guard = self.content_lock.lock().await;
        content::set_enabled(&instance, kind, file_name, enabled)
    }

    pub async fn check_updates(&self, instance: &str) -> Result<content::UpdateCheck> {
        let instance = self.instance(instance)?;
        let _guard = self.content_lock.lock().await;
        match &self.demo {
            Some(cat) => demo::check_update_sources(cat, &self.paths, &instance),
            None => content::check_updates(&self.sources(&Watch::none()), &instance).await,
        }
    }

    pub async fn apply_updates(&self, instance: &str, watch: &Watch, progress: &ProgressFn) -> Result<UpdateReport> {
        let instance = self.instance(instance)?;
        let watch = self.watch_with_defaults(watch);
        let report = with_blocked_files!(self, &watch, async {
                let _storage = self.storage_lock.read().await;
                let _guard = self.content_lock.lock().await;
                match &self.demo {
                    Some(cat) => demo::apply_updates_watched(cat, &self.paths, &instance, &watch, progress).await,
                    None => content::apply_updates(&self.sources(&watch), &self.paths, &instance, progress).await,
                }
            })?;
        self.clean_store().await?;
        Ok(report)
    }

    /// Applies one update; dependencies stay dependencies.
    pub async fn apply_update(&self, instance: &str, project: &str, version: &str, watch: &Watch, progress: &ProgressFn) -> Result<ContentManifest> {
        let instance = self.instance(instance)?;
        let watch = self.watch_with_defaults(watch);
        let manifest = with_blocked_files!(self, &watch, async {
                let _storage = self.storage_lock.read().await;
                let _guard = self.content_lock.lock().await;
                match &self.demo {
                    Some(cat) => demo::install_watched(cat, &self.paths, &instance, project, Some(version), false, &watch).await,
                    None => content::install(&self.sources(&watch), &self.paths, &instance, Some(project), Some(version), false, progress).await,
                }
            })?;
        self.clean_store().await?;
        Ok(manifest)
    }

    /// Creates an instance from a `.mrpack` or a CurseForge modpack zip.
    pub async fn import_modpack(&self, path: &std::path::Path, watch: &Watch, progress: &ProgressFn) -> Result<Instance> {
        let watch = self.watch_with_defaults(watch);
        with_blocked_files!(self, &watch, async {
            let _storage = self.storage_lock.read().await;
            match &self.demo {
                Some(cat) => demo::import_modpack_watched(cat, &self.paths, path, &watch, progress).await,
                None => mrpack::import(&self.sources(&watch), &self.paths, path, None, progress).await,
            }
        })
    }

    /// Finds instances from other launchers. Demo roots scan only the fake launcher data inside the demo root.
    pub async fn detect_imports(&self, extra_paths: Vec<PathBuf>) -> Result<Vec<ImportCandidate>> {
        let demo_root = self.demo.is_some().then(|| self.paths.root.clone());
        let ferro_root = self.paths.root.clone();
        tokio::task::spawn_blocking(move || launcher_import::detect(&extra_paths, demo_root.as_deref(), &ferro_root)).await?
    }

    /// Imports the selected launcher instances one at a time. A bad selection is reported in the result and does
    /// not stop the rest of the batch.
    pub async fn import_instances(&self, selections: Vec<ImportCandidate>, progress: &ProgressFn) -> Result<ImportReport> {
        if selections.is_empty() {
            anyhow::bail!("select at least one instance to import");
        }
        let total = selections.len() as u64;
        progress("importing", 0, total);
        let mut report = ImportReport::default();
        for (index, selection) in selections.into_iter().enumerate() {
            let display = selection.name.clone();
            let outcome = {
                let _storage = self.storage_lock.read().await;
                let _content = self.content_lock.lock().await;
                let paths = self.paths.clone();
                let item_progress = progress.clone();
                let sel = selection.clone();
                let prepared = match tokio::task::spawn_blocking(move || launcher_import::prepare_import(&paths, &sel, &item_progress)).await {
                    Ok(Ok(prepared)) => Ok(prepared),
                    Ok(Err(e)) => Err(e),
                    Err(e) => Err(anyhow::anyhow!("import worker failed: {e}")),
                };
                match prepared {
                    Ok((instance, mut warnings)) => {
                        // The CurseForge app records which project and file each mod came from; keep that link.
                        if selection.source == crate::launcher_import::ImportSource::Curseforge && selection.path.is_dir()
                            && let Err(e) = launcher_import::link_curseforge_addons(&instance, &selection.path)
                        {
                            warnings.push(format!("couldn't read the CurseForge app's mod list: {e:#}"));
                        }
                        let sync = match &self.demo {
                            Some(cat) => demo::sync_catalog(cat, &instance),
                            None => content::sync(&self.sources(&Watch::none()), &instance).await,
                        };
                        if let Err(e) = sync {
                            warnings.push(format!("couldn't match imported files against Modrinth or CurseForge: {e:#}"));
                        }
                        Ok((instance, warnings))
                    }
                    Err(e) => Err(e),
                }
            };
            match outcome {
                Ok((instance, warnings)) => report.imported.push(crate::launcher_import::ImportedInstance { instance, warnings }),
                Err(e) => report.errors.push(ImportIssue { instance: display, message: format!("{e:#}") }),
            }
            progress("importing", index as u64 + 1, total);
        }
        Ok(report)
    }

    /// Copies an instance. Worlds (and their backups) are optional; store-backed content is hard-linked.
    pub async fn duplicate_instance(&self, id: &str, include_worlds: bool) -> Result<Instance> {
        let instance = self.instance(id)?;
        let _storage = self.storage_lock.read().await;
        let _guard = self.content_lock.lock().await;
        let paths = self.paths.clone();
        tokio::task::spawn_blocking(move || duplicate::duplicate(&paths, &instance, include_worlds)).await?
    }

    /// Installs a local `.jar` or `.zip` dropped onto the UI, detecting mod/resourcepack/shader from its contents.
    pub async fn install_local_content(&self, id: &str, path: &std::path::Path) -> Result<(ContentManifest, LocalInstall)> {
        let instance = self.instance(id)?;
        let _guard = self.content_lock.lock().await;
        let (inst, source) = (instance.clone(), path.to_path_buf());
        // Dropped files stay local entries: syncing them against Modrinth would make a hand-installed file look
        // like a managed Modrinth install just because its hash matches.
        let (manifest, install) = tokio::task::spawn_blocking(move || local_content::install(&inst, &source)).await??;
        Ok((manifest, install))
    }

    pub async fn install_modpack(&self, project: &str, version: Option<&str>, watch: &Watch, progress: &ProgressFn) -> Result<Instance> {
        let watch = self.watch_with_defaults(watch);
        let instance = with_blocked_files!(self, &watch, async {
                let _storage = self.storage_lock.read().await;
                match &self.demo {
                    Some(cat) => demo::install_modpack_watched(cat, &self.paths, project, version, &watch, progress).await,
                    None => mrpack::install_from_source(&self.sources(&watch), &self.paths, project, version, progress).await,
                }
            })?;
        // The downloaded pack archive itself is no longer needed.
        self.clean_store().await?;
        Ok(instance)
    }

    pub async fn export_modpack(&self, instance: &str, out: &std::path::Path, options: ExportOptions) -> Result<()> {
        let instance = self.instance(instance)?;
        let out = out.to_path_buf();
        let _guard = self.content_lock.lock().await;
        tokio::task::spawn_blocking(move || mrpack::export(&instance, &out, &options)).await?
    }

    pub async fn check_modpack_update(&self, instance: &str, progress: &ProgressFn) -> Result<Option<ModpackUpdate>> {
        let instance = self.instance(instance)?;
        match &self.demo {
            Some(cat) => demo::check_modpack_update(cat, &instance),
            None => mrpack::check_update(&self.sources(&Watch::none()), &self.paths, &instance, progress).await,
        }
    }

    pub async fn apply_modpack_update(&self, instance: &str, version: &str, watch: &Watch, progress: &ProgressFn) -> Result<Instance> {
        let id = self.instance(instance)?.id;
        let watch = self.watch_with_defaults(watch);
        let instance_lock = self.instance_lock(&id);
        let updated = with_blocked_files!(self, &watch, async {
                let _instance_guard = instance_lock.lock().await;
                let instance = instance::find(&self.paths, &id)?;
                if instance::game_is_running(&instance) {
                    anyhow::bail!("close `{}` before updating its modpack", instance.config.name);
                }
                let _operation_lock = mrpack::lock_instance_operation(&instance)?;
                mrpack::recover_instance_updates(&instance.dir)?;
                let instance = instance::find(&self.paths, &instance.id)?;
                let _storage = self.storage_lock.read().await;
                let _guard = self.content_lock.lock().await;
                match &self.demo {
                    Some(cat) => demo::apply_modpack_update_watched(cat, &self.paths, &instance, version, &watch, progress).await,
                    None => mrpack::apply_update(&self.sources(&watch), &self.paths, &instance, version, progress).await,
                }
            })?;
        self.clean_store().await?;
        Ok(updated)
    }
}

impl Core {
    /// Removes store files that no instance links to.
    pub async fn clean_store(&self) -> Result<CleanReport> {
        let _storage = self.storage_lock.write().await;
        let paths = self.paths.clone();
        tokio::task::spawn_blocking(move || gc::clean_store(&paths)).await?
    }

    /// Store cleanup plus libraries, client jars, assets and Java runtimes that no launch plan needs.
    pub async fn clean_all(&self) -> Result<CleanReport> {
        let _storage = self.storage_lock.write().await;
        let paths = self.paths.clone();
        tokio::task::spawn_blocking(move || {
            let trash = paths.instances().join(TRASH);
            if trash.exists() {
                let _ = std::fs::remove_dir_all(&trash);
            }
            let mut report = gc::clean_store(&paths)?;
            report += gc::clean_game_files(&paths)?;
            Ok(report)
        })
        .await?
    }

    /// Deletes an instance's folder (worlds included) and the store files only it used.
    ///
    /// The folder is first renamed into `instances/.trash`. That either succeeds as a whole or fails while the game
    /// (or a helper it started) still has files open, so a failed delete never leaves half an instance behind.
    /// Anything the final removal can't delete stays in the trash and is swept by `clean_all`.
    pub async fn delete_instance(&self, id: &str) -> Result<CleanReport> {
        let instance = self.instance(id)?;
        {
            let _guard = self.content_lock.lock().await;
            let trash = self.paths.instances().join(TRASH);
            std::fs::create_dir_all(&trash)?;
            let target = trash.join(format!("{}-{}", instance.id, uuid::Uuid::new_v4().simple()));
            std::fs::rename(&instance.dir, &target)
                .with_context(|| format!("can't delete `{}` while its files are in use; close the game first", instance.config.name))?;
            let _ = std::fs::remove_dir_all(&target);
        }
        self.clean_store().await
    }

    /// Versions of a project, newest first. With an instance, only versions that run in it.
    pub async fn project_versions(&self, project: &str, instance: Option<&str>) -> Result<Vec<Version>> {
        if let Some(cat) = &self.demo {
            let Some(instance) = instance.map(|i| self.instance(i)).transpose()? else { return cat.versions(project, &[], None) };
            let p = cat.project(project)?;
            let loaders = ContentKind::from_project_type(&p.hit.project_type).map_or(&[][..], |k| k.loaders(&instance.config.loader));
            return cat.versions(project, loaders, Some(&instance.config.minecraft));
        }
        let watch = Watch::none();
        let src = self.sources(&watch);
        let Some(instance) = instance.map(|i| self.instance(i)).transpose()? else {
            return src.versions(project, &[], None).await;
        };
        let p = src.project(project).await?;
        let loaders = ContentKind::from_project_type(&p.project_type).map_or(&[][..], |k| k.loaders(&instance.config.loader));
        src.versions(&p.id, loaders, Some(&instance.config.minecraft)).await
    }

    /// Finds a project by id or slug on one source (`cf:<id>`, a numeric CurseForge id, or a slug).
    pub async fn resolve_project(&self, source: Source, id_or_slug: &str) -> Result<Project> {
        let id_or_slug = id_or_slug.trim();
        if let Some(cat) = &self.demo {
            return cat.find_project(source, id_or_slug).map(|p| p.to_project());
        }
        let watch = Watch::none();
        let src = self.sources(&watch);
        match source {
            Source::Modrinth => src.project(id_or_slug).await,
            Source::Curseforge => {
                if curseforge::is_curseforge(id_or_slug) {
                    return src.project(id_or_slug).await;
                }
                if let Ok(id) = id_or_slug.parse::<u32>() {
                    return src.project(&curseforge::prefixed(id)).await;
                }
                let cf = src.curseforge()?;
                Ok(cf.find_slug(id_or_slug).await?.with_context(|| format!("CurseForge has no project `{id_or_slug}`"))?.to_project())
            }
        }
    }

    pub async fn icon(&self, url: &str, size: u32) -> Result<icons::Icon> {
        if let Some(id) = url.strip_prefix("instance-icon://") {
            let instance = self.instance(id)?;
            let path = instance.dir.join("icon.png");
            if !path.is_file() {
                anyhow::bail!("instance has no icon");
            }
            let bytes = tokio::fs::read(path).await?;
            return tokio::task::spawn_blocking(move || icons::decode(&bytes, size)).await?;
        }
        if let Some(rest) = url.strip_prefix("server-icon://") {
            let rest = rest.split_once('#').map_or(rest, |(key, _)| key);
            let (id, index) = rest.rsplit_once('/').context("bad server icon key")?;
            let index: usize = index.parse().context("bad server icon index")?;
            let instance = self.instance(id)?;
            return tokio::task::spawn_blocking(move || servers::icon(&instance, index, size)).await?;
        }
        icons::load(self.http(), &self.paths, url, size).await
    }
}

impl Core {
    /// Installed Mojang runtimes plus Java installations detected on this machine (or in the demo root).
    pub async fn java_overview(&self) -> Result<java_manage::JavaOverview> {
        let paths = self.paths.clone();
        let demo = self.demo.is_some();
        tokio::task::spawn_blocking(move || {
            let mut input = if demo { demo::java_detection_input(&paths) } else { java_manage::system_detection_input() };
            if let Ok(instances) = instance::list(&paths) {
                input.explicit.extend(
                    instances
                        .iter()
                        .filter_map(|i| i.config.java.path.clone())
                        .map(|p| (p, "Instance setting".to_string())),
                );
            }
            java_manage::overview(&paths, input)
        })
        .await?
    }

    /// Describes one Java executable chosen by the user. Demo roots stay self-contained even here.
    pub fn inspect_java(&self, path: &std::path::Path) -> Result<java_manage::JavaInstall> {
        let path = std::path::absolute(path)?;
        if self.demo.is_some() && !path.starts_with(&self.paths.root) {
            anyhow::bail!("demo mode only inspects Java inside the demo root");
        }
        java_manage::inspect_java(&path, "Custom path").with_context(|| format!("{} is not a Java installation", path.display()))
    }

    /// The Mojang runtime component and Java major version a Minecraft version asks for.
    pub async fn java_requirement(&self, minecraft: &str) -> Result<JavaVersion> {
        if self.demo.is_some() {
            return demo::java_requirement(minecraft);
        }
        let manifest = self.manifest().await?;
        let version = self.meta().vanilla(manifest.find(minecraft)?).await?;
        Ok(version.java_version.unwrap_or(JavaVersion { component: "jre-legacy".into(), major_version: 8 }))
    }

    pub async fn repair_java_runtime(&self, component: &str, progress: &ProgressFn) -> Result<()> {
        java_manage::check_component(component)?;
        let _storage = self.storage_lock.read().await;
        if self.demo.is_some() {
            demo::repair_runtime(&self.paths, component, progress)
        } else {
            crate::java::repair_runtime(crate::installer::executable_client(), &self.paths, component, progress).await
        }
    }

    pub async fn remove_java_runtime(&self, component: &str) -> Result<CleanReport> {
        java_manage::check_component(component)?;
        let _storage = self.storage_lock.write().await;
        let (paths, component) = (self.paths.clone(), component.to_string());
        tokio::task::spawn_blocking(move || java_manage::remove_runtime(&paths, &component)).await?
    }

    fn physical_memory_mb(&self) -> Option<u32> {
        if self.demo.is_some() { Some(demo::TOTAL_MEMORY_MB) } else { crate::sys::physical_memory_mb() }
    }

    /// RAM ceiling used by settings forms and import clamping. The fallback exists only for those clamps;
    /// preflight uses `physical_memory_mb` and skips RAM comparisons when Windows cannot answer.
    pub fn total_memory_mb(&self) -> u32 {
        self.physical_memory_mb().unwrap_or(8192)
    }

    fn free_disk_bytes(&self) -> Option<u64> {
        if self.demo.is_some() { Some(demo::FREE_DISK_BYTES) } else { crate::sys::free_disk_bytes(&self.paths.root) }
    }

    pub fn logs(&self, id: &str) -> Result<Vec<logs::LogSource>> {
        Ok(logs::list(&self.instance(id)?))
    }

    pub fn read_log(&self, id: &str, source: &str, offset: u64) -> Result<logs::LogChunk> {
        logs::read(&self.instance(id)?, source, offset)
    }

    pub fn clear_log(&self, id: &str, source: &str) -> Result<()> {
        logs::clear(&self.instance(id)?, source)
    }

    pub fn record_error(&self, source: impl Into<String>, message: impl Into<String>) {
        self.error_log.record(source, message);
    }

    pub async fn collect_diagnostics(&self, instance: Option<&str>, extra_errors: &[String]) -> Result<DiagnosticsReport> {
        let java = self.java_overview().await?;
        let inst = instance
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|id| self.instance(id))
            .transpose()?;
        let demo = self.is_demo();
        let recent = self.error_log.snapshot();
        let extra = extra_errors.to_vec();
        let mut literal_secrets = Vec::new();
        let config = self.config();
        for secret in [config.msa_client_id, config.curseforge_api_key].into_iter().flatten() {
            if !secret.trim().is_empty() {
                literal_secrets.push(secret.trim().to_string());
            }
        }
        tokio::task::spawn_blocking(move || diagnostics::collect(demo, &java, inst.as_ref(), &recent, &extra, &literal_secrets))
            .await
            .context("collecting diagnostics")
    }

    pub async fn collect_diagnostics_snapshot(
        &self,
        instance: Option<&str>,
        extra_errors: &[String],
    ) -> Result<(String, DiagnosticsReport)> {
        let report = self.collect_diagnostics(instance, extra_errors).await?;
        let snapshot_id = self.diagnostics_snapshots.lock().expect("diagnostics snapshots lock").insert(report.clone());
        Ok((snapshot_id, report))
    }

    fn diagnostics_snapshot(&self, snapshot_id: &str) -> Result<DiagnosticsReport> {
        self.diagnostics_snapshots
            .lock()
            .expect("diagnostics snapshots lock")
            .get(snapshot_id)
            .context("diagnostics snapshot expired; reopen Report a problem to collect a fresh report")
    }

    pub async fn save_diagnostics_bundle(
        &self,
        snapshot_id: &str,
        path: &std::path::Path,
        title: Option<&str>,
        description: Option<&str>,
    ) -> Result<u64> {
        let report = self.diagnostics_snapshot(snapshot_id)?;
        let title = title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| diagnostics::suggested_title(&report));
        let description = description.unwrap_or("").to_string();
        let out = path.to_path_buf();
        tokio::task::spawn_blocking(move || diagnostics::write_bundle_zip(&report, &title, &description, &out))
            .await
            .context("writing diagnostics bundle")?
    }

    pub fn build_diagnostics_issue_url(
        &self,
        snapshot_id: &str,
        title: Option<&str>,
        description: Option<&str>,
    ) -> Result<(diagnostics::IssueUrl, String)> {
        let report = self.diagnostics_snapshot(snapshot_id)?;
        let title = title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| diagnostics::suggested_title(&report));
        let description = description.unwrap_or("");
        let full_body = diagnostics::render_issue_markdown(&report, description);
        let issue = diagnostics::build_issue_url(&title, description, &report);
        Ok((issue, full_body))
    }

    pub fn saves(&self, id: &str) -> Result<(Vec<saves::World>, Vec<saves::Screenshot>)> {
        let instance = self.instance(id)?;
        Ok((saves::worlds(&instance), saves::screenshots_list(&instance)))
    }

    pub fn thumbnail(&self, id: &str, kind: saves::Kind, name: &str, width: u32, height: u32) -> Result<Vec<u8>> {
        saves::thumbnail(&self.instance(id)?, kind, name, width, height)
    }

    pub fn backup_world(&self, id: &str, world: &str) -> Result<PathBuf> {
        saves::backup_world(&self.instance(id)?, world)
    }

    pub fn restore_backup(&self, id: &str, world: &str, backup: &str, mode: saves::RestoreMode) -> Result<String> {
        saves::restore_backup(&self.instance(id)?, world, backup, mode)
    }

    pub fn delete_backup(&self, id: &str, world: &str, backup: &str) -> Result<()> {
        saves::delete_backup(&self.instance(id)?, world, backup)
    }

    pub fn delete_save(&self, id: &str, kind: saves::Kind, name: &str) -> Result<()> {
        saves::delete(&self.instance(id)?, kind, name)
    }

    pub fn servers(&self, id: &str) -> Result<Vec<servers::Server>> {
        servers::list(&self.instance(id)?)
    }

    pub async fn add_server(&self, id: &str, name: &str, address: &str) -> Result<()> {
        let instance = self.instance(id)?;
        let _guard = self.servers_lock.lock().await;
        servers::add(&instance, name, address)
    }

    pub async fn update_server(&self, id: &str, index: usize, name: &str, address: &str) -> Result<()> {
        let instance = self.instance(id)?;
        let _guard = self.servers_lock.lock().await;
        servers::update(&instance, index, name, address)
    }

    pub async fn remove_server(&self, id: &str, index: usize) -> Result<()> {
        let instance = self.instance(id)?;
        let _guard = self.servers_lock.lock().await;
        servers::remove(&instance, index)
    }

    /// Status for one server. Demo roots return deterministic fake statuses instead of touching the network;
    /// anything unreachable is simply offline.
    pub async fn server_status(&self, address: &str) -> servers::ServerStatus {
        if self.demo.is_some() {
            return demo::server_status(address);
        }
        servers::ping(address, std::time::Duration::from_secs(3)).await.unwrap_or_default()
    }

    pub fn instance_config(&self, id: &str) -> Result<InstanceConfig> {
        Ok(self.instance(id)?.config)
    }

    /// Validates and saves settings changes. Changing the Minecraft version keeps the loader, moving it to its newest
    /// stable version for the new Minecraft version if the current one doesn't support it.
    pub async fn update_instance(&self, id: &str, changes: InstanceChanges) -> Result<InstanceConfig> {
        let mut instance = self.instance(id)?;
        let mut config = instance.config.clone();
        if let Some(minecraft) = &changes.minecraft {
            version_component("Minecraft", minecraft)?;
            let manifest = self.manifest().await?;
            let entry = manifest.find(minecraft)?.clone();
            // Same best-effort version gate as instance creation: fail open when metadata can't be fetched,
            // never on hosts where every version is playable. The authoritative refusal is at launch.
            if crate::version_support::gate_active()
                && let Some(vanilla) = self.vanilla_metadata(&entry).await
            {
                let env = crate::rules::Env::current();
                crate::version_support::check_launchable(&vanilla, &env)?;
            }
            config.minecraft = entry.id;
        }
        if let Some(version) = changes.loader.as_ref().and_then(|c| c.version.as_deref()) {
            version_component("loader", version)?;
        }
        let minecraft_changed = config.minecraft != instance.config.minecraft;
        let wanted = match &changes.loader {
            Some(choice) => choice.kind.map(|k| (k, choice.version.clone())),
            None => config.loader.kind_and_version().map(|(k, v)| (k, Some(v.to_string()))),
        };
        if changes.loader.is_some() || minecraft_changed {
            config.loader = match wanted {
                None => Loader::Vanilla,
                Some((kind, requested)) => {
                    let available = self.loader_versions(kind, &config.minecraft).await?;
                    let explicit = changes.loader.as_ref().and_then(|c| c.version.clone());
                    let version = match requested {
                        Some(v) if available.iter().any(|a| a.version == v) => v,
                        _ if explicit.is_some() => anyhow::bail!(
                            "{} {} isn't available for Minecraft {}",
                            kind.as_str(),
                            explicit.unwrap_or_default(),
                            config.minecraft
                        ),
                        // None asked for, or the current one doesn't support the new Minecraft: newest stable.
                        _ => available
                            .iter()
                            .find(|v| v.stable)
                            .or(available.first())
                            .map(|v| v.version.clone())
                            .with_context(|| format!("{} has no loader for Minecraft {}", kind.as_str(), config.minecraft))?,
                    };
                    kind.with_version(version)
                }
            };
        }
        let config = settings::apply_local(config, &changes, self.total_memory_mb())?;
        let _guard = self.content_lock.lock().await;
        instance.config = config;
        instance.save()?;
        Ok(instance.config)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn update_checks_are_opt_out() {
        assert!(Config::default().check_updates);
        let config: Config = toml::from_str("").expect("empty config");
        assert!(config.check_updates);
        let config: Config = toml::from_str("check_updates = false").expect("opted-out config");
        assert!(!config.check_updates);
    }

    fn plant_pending_rollback(instance: &Instance, rel: &str) -> (PathBuf, PathBuf, Vec<u8>) {
        plant_pending_rollback_state(instance, rel, false)
    }

    fn plant_pending_rollback_state(instance: &Instance, rel: &str, target_missing: bool) -> (PathBuf, PathBuf, Vec<u8>) {
        let backup = instance.dir.join(".pack-update-test");
        let journal = instance.dir.join(".pack-update-test.journal");
        let target = instance.game_dir().join(rel);
        let original = std::fs::read(&target).unwrap();
        let backup_file = backup.join("files").join(rel);
        std::fs::create_dir_all(backup_file.parent().unwrap()).unwrap();
        std::fs::write(&backup_file, &original).unwrap();
        if target_missing {
            std::fs::remove_file(&target).unwrap();
        } else {
            std::fs::write(&target, b"partial replacement").unwrap();
        }
        let journal_json = serde_json::json!({
            "committed": false,
            "files": [[rel, true]],
            "metadata": []
        });
        std::fs::write(&journal, serde_json::to_vec(&journal_json).unwrap()).unwrap();
        (backup, journal, original)
    }

    fn stop_launched(mut launched: Launched) {
        crate::testutil::kill_launched(&mut launched.child);
    }


    fn preflight_test_instance(root: &std::path::Path, id: &str) -> Instance {
        let config = InstanceConfig {
            name: id.into(),
            minecraft: "26.3".into(),
            loader: Loader::Fabric { version: "0.20.1".into() },
            java: Default::default(),
            window: None,
            modpack: None,
            group: None,
            created: 0,
        };
        let instance = Instance { id: id.into(), dir: root.join("instances").join(id), config };
        instance.save().unwrap();
        instance
    }

    /// Writes a fake Java home in the shape this platform's real installations have. `with_preferred_exe`
    /// controls whether the *preferred* executable (`javaw.exe` on Windows, `java` elsewhere) exists;
    /// Windows always gets the console `java.exe` sibling too, so tests can distinguish the two.
    fn write_fake_java(home: &std::path::Path, version: &str, with_preferred_exe: bool) {
        let bin = home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        #[cfg(windows)]
        {
            std::fs::write(bin.join("java.exe"), b"java").unwrap();
            if with_preferred_exe {
                std::fs::write(bin.join("javaw.exe"), b"javaw").unwrap();
            }
        }
        #[cfg(not(windows))]
        if with_preferred_exe {
            std::fs::write(bin.join("java"), b"java").unwrap();
        }
        std::fs::write(home.join("release"), format!("JAVA_VERSION=\"{version}\"\nIMPLEMENTOR=\"test\"\nOS_ARCH=\"x86_64\"\n")).unwrap();
    }

    #[tokio::test]
    async fn launch_check_without_metadata_cache_skips_java_checks_without_error() {
        let root = std::env::temp_dir().join(format!("ferro-preflight-no-meta-{}", uuid::Uuid::new_v4().simple()));
        preflight_test_instance(&root, "plain");
        let core = Core::new(Some(root.clone())).unwrap();

        let check = core.launch_check("plain").await.unwrap();
        assert!(
            check.problems.iter().all(|p| !matches!(p.id, preflight::CheckId::JavaMissing | preflight::CheckId::JavaTooOld)),
            "missing metadata means the Java requirement is unknown, not an error or a problem: {:?}",
            check.problems
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn launch_check_uses_java_requirement_from_a_valid_launch_plan() {
        let root = std::env::temp_dir().join(format!("ferro-preflight-plan-{}", uuid::Uuid::new_v4().simple()));
        let mut instance = preflight_test_instance(&root, "planned");
        let home = root.join("java17");
        write_fake_java(&home, "17.0.13", true);
        let exe = crate::java::home_exe(&home);
        instance.config.java.path = Some(exe.clone());
        instance.save().unwrap();
        let plan = launch::LaunchPlan {
            key: launch::plan_key(&instance),
            java: exe,
            java_major: 25,
            main_class: "test.Main".into(),
            jvm_args: vec![],
            game_args: vec![],
            quick_play_multiplayer: false,
            natives: vec![],
            check: vec![],
        };
        crate::meta::write_json(&instance.plan_path(), &plan).unwrap();
        let core = Core::new(Some(root.clone())).unwrap();

        let check = core.launch_check("planned").await.unwrap();
        assert!(check.problems.iter().any(|p| p.id == preflight::CheckId::JavaTooOld), "{:?}", check.problems);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn launch_check_reconciles_deleted_disabled_and_unknown_mod_files() {
        let root = std::env::temp_dir().join(format!("ferro-preflight-content-{}", uuid::Uuid::new_v4().simple()));
        let instance = preflight_test_instance(&root, "mods");
        let mods = instance.game_dir().join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::write(mods.join("dependent.jar"), b"dependent").unwrap();
        std::fs::write(mods.join("library.jar"), b"library").unwrap();
        let entry = |file_name: &str, project: &str, requires: &[&str]| content::ContentEntry {
            file_name: file_name.into(),
            title: file_name.into(),
            project_id: Some(project.into()),
            sha1: "00".into(),
            loaders: vec!["fabric".into()],
            requires: requires.iter().map(|r| r.to_string()).collect(),
            identified: true,
            ..content::blank(content::ContentKind::Mod)
        };
        content::save(&instance, &ContentManifest { entries: vec![entry("dependent.jar", "dependent", &["library"]), entry("library.jar", "library", &[])] }).unwrap();
        let core = Core::new(Some(root.clone())).unwrap();
        let has_missing = |check: &LaunchCheck| check.problems.iter().any(|p| p.id == preflight::CheckId::MissingModDependency);

        assert!(!has_missing(&core.launch_check("mods").await.unwrap()));

        std::fs::remove_file(mods.join("library.jar")).unwrap();
        assert!(has_missing(&core.launch_check("mods").await.unwrap()), "an externally deleted dependency no longer counts as installed");

        std::fs::write(mods.join("library.jar"), b"library").unwrap();
        std::fs::rename(mods.join("library.jar"), mods.join("library.jar.disabled")).unwrap();
        assert!(has_missing(&core.launch_check("mods").await.unwrap()), "an externally disabled dependency no longer counts as enabled");

        std::fs::remove_file(mods.join("dependent.jar")).unwrap();
        let check = core.launch_check("mods").await.unwrap();
        assert!(!has_missing(&check), "an externally deleted dependent no longer requires anything");

        std::fs::write(mods.join("dropped.jar"), b"unknown").unwrap();
        let check = core.launch_check("mods").await.unwrap();
        assert!(
            check.problems.iter().all(|p| !matches!(p.id, preflight::CheckId::MissingModDependency | preflight::CheckId::ModLoaderMismatch)),
            "newly dropped unknown files stay unknown and unwarned: {:?}",
            check.problems
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn launch_check_counts_only_an_enabled_identity_matched_copy() {
        let root = std::env::temp_dir().join(format!("ferro-preflight-copies-{}", uuid::Uuid::new_v4().simple()));
        let instance = preflight_test_instance(&root, "copies");
        let mods = instance.game_dir().join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::write(mods.join("dependent.jar"), b"dependent").unwrap();
        std::fs::write(mods.join("library.jar"), b"changed").unwrap();
        std::fs::write(mods.join("library.jar.disabled"), b"library").unwrap();
        let entry = |file_name: &str, project: &str, requires: &[&str]| content::ContentEntry {
            file_name: file_name.into(),
            title: file_name.into(),
            project_id: Some(project.into()),
            sha1: "00".into(),
            loaders: vec!["fabric".into()],
            requires: requires.iter().map(|r| r.to_string()).collect(),
            identified: true,
            ..content::blank(content::ContentKind::Mod)
        };
        let mut library = entry("library.jar", "library", &[]);
        library.sha1 = crate::download::sha1_file(&mods.join("library.jar.disabled")).unwrap();
        content::save(&instance, &ContentManifest { entries: vec![entry("dependent.jar", "dependent", &["library"]), library] }).unwrap();
        let core = Core::new(Some(root.clone())).unwrap();
        let missing = |check: &LaunchCheck| check.problems.iter().any(|p| p.id == preflight::CheckId::MissingModDependency);

        assert!(missing(&core.launch_check("copies").await.unwrap()), "the changed enabled copy cannot satisfy the dependency");
        std::fs::write(mods.join("library.jar"), b"library").unwrap();
        assert!(!missing(&core.launch_check("copies").await.unwrap()), "the matching enabled copy satisfies it even with a stray disabled copy");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn launch_check_requires_the_exact_custom_java_executable() {
        let root = std::env::temp_dir().join(format!("ferro-preflight-java-{}", uuid::Uuid::new_v4().simple()));
        let mut instance = preflight_test_instance(&root, "java");
        let home = root.join("java-home");
        write_fake_java(&home, "21.0.9", false);
        instance.config.java.path = Some(crate::java::home_exe(&home));
        instance.save().unwrap();
        let core = Core::new(Some(root.clone())).unwrap();

        let check = core.launch_check("java").await.unwrap();
        let missing = check.problems.iter().find(|p| p.id == preflight::CheckId::JavaMissing).expect("another file must not satisfy the exact configured executable");
        assert_eq!(missing.severity, preflight::Severity::Blocking);

        std::fs::write(home.join("bin").join(crate::java::JAVA_EXE_NAMES[0]), b"java").unwrap();
        let check = core.launch_check("java").await.unwrap();
        assert!(check.problems.iter().all(|p| p.id != preflight::CheckId::JavaMissing), "{:?}", check.problems);

        instance.config.java.path = Some(home.join("bin"));
        instance.save().unwrap();
        let check = core.launch_check("java").await.unwrap();
        assert!(check.problems.iter().any(|p| p.id == preflight::CheckId::JavaMissing), "a Java directory is not the executable launch spawns");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn modpack_update_recovers_a_pending_journal_before_retrying() {
        let root = std::env::temp_dir().join(format!(
            "ferro-update-pending-journal-{}",
            uuid::Uuid::new_v4().simple()
        ));
        demo::generate(&root, false).unwrap();
        let core = Core::new(Some(root.clone())).unwrap();
        let silent: ProgressFn = Arc::new(|_, _, _| {});
        let update = core
            .check_modpack_update("kitchen-sink", &silent)
            .await
            .unwrap()
            .expect("kitchen sink is behind");
        let added_path = update
            .changes
            .iter()
            .find(|c| c.action == mrpack::ChangeAction::Add)
            .expect("the demo update adds a file")
            .path
            .clone();
        let instance = instance::find(&core.paths, "kitchen-sink").unwrap();
        let rel = "config/user-added.toml";
        let (backup, journal, original) = plant_pending_rollback(&instance, rel);
        let locked = crate::testutil::HeldFile::hold(&instance.game_dir().join(rel));

        let err = core
            .apply_modpack_update("kitchen-sink", &update.new_version_id, &Watch::none(), &silent)
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains(".pack-update-test"),
            "the refused retry names the backup: {err:#}"
        );
        assert!(journal.exists());
        assert!(backup.exists());

        drop(locked);
        let updated = core
            .apply_modpack_update("kitchen-sink", &update.new_version_id, &Watch::none(), &silent)
            .await
            .unwrap();
        assert_eq!(updated.config.modpack.as_ref().unwrap().version, update.new_version_number);
        assert_eq!(
            std::fs::read(instance.game_dir().join(rel)).unwrap(),
            original,
            "the pending rollback is recovered before the retry instead of after it"
        );
        assert!(!journal.exists());
        assert!(!backup.exists());
        assert!(instance.game_dir().join(&added_path).exists(), "the retry installed its new pack file");
        let _restarted = Core::new(Some(root.clone())).unwrap();
        assert!(
            instance.game_dir().join(&added_path).exists(),
            "restart recovery leaves the retried update's files intact"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn launch_recovers_a_missing_dependency_before_preflight() {
        let root = std::env::temp_dir().join(format!("ferro-launch-dependency-journal-{}", uuid::Uuid::new_v4().simple()));
        demo::generate(&root, false).unwrap();
        let core = Core::new(Some(root.clone())).unwrap();
        let silent: ProgressFn = Arc::new(|_, _, _| {});
        let instance = instance::find(&core.paths, "kitchen-sink").unwrap();
        let manifest = content::list(&instance);
        let needed: std::collections::HashSet<&str> = manifest.entries.iter().flat_map(|e| e.requires.iter().map(String::as_str)).collect();
        let dependency = manifest
            .entries
            .iter()
            .find(|e| e.kind == ContentKind::Mod && e.project_id.as_deref().is_some_and(|p| needed.contains(p)))
            .expect("kitchen sink has a required dependency");
        let rel = format!("{}/{}", dependency.kind.dir(), dependency.file_name);
        let (backup, journal, original) = plant_pending_rollback_state(&instance, &rel, true);

        let check = core.launch_check("kitchen-sink").await.unwrap();
        assert!(
            check.problems.iter().any(|p| p.id == preflight::CheckId::MissingModDependency),
            "the read-only check sees the dependency missing before recovery: {:?}",
            check.problems
        );
        let launched = core.launch("kitchen-sink", None, None, Verify::Size, false, &silent).await.unwrap();
        assert_eq!(std::fs::read(instance.game_dir().join(&rel)).unwrap(), original, "launch recovered the backup before preflight");
        assert!(!journal.exists() && !backup.exists());
        stop_launched(launched);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn launch_recovers_a_pending_journal_before_starting() {
        let root = std::env::temp_dir().join(format!(
            "ferro-launch-pending-journal-{}",
            uuid::Uuid::new_v4().simple()
        ));
        demo::generate(&root, false).unwrap();
        let core = Core::new(Some(root.clone())).unwrap();
        let silent: ProgressFn = Arc::new(|_, _, _| {});
        let instance = instance::find(&core.paths, "kitchen-sink").unwrap();
        let rel = "config/user-added.toml";
        let (backup, journal, original) = plant_pending_rollback(&instance, rel);
        let locked = crate::testutil::HeldFile::hold(&instance.game_dir().join(rel));

        let result = core
            .launch("kitchen-sink", None, None, Verify::Size, false, &silent)
            .await;
        let err = match result {
            Ok(launched) => {
                stop_launched(launched);
                panic!("launch must refuse a pending rollback that cannot be recovered");
            }
            Err(err) => err,
        };
        assert!(
            format!("{err:#}").contains(".pack-update-test"),
            "the refused launch names the backup: {err:#}"
        );
        assert!(journal.exists());
        assert!(backup.exists());

        drop(locked);
        let launched = core
            .launch("kitchen-sink", None, None, Verify::Size, false, &silent)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(instance.game_dir().join(rel)).unwrap(),
            original,
            "launching recovers the pending rollback first"
        );
        assert!(!journal.exists());
        assert!(!backup.exists());
        stop_launched(launched);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn modpack_update_waits_for_launch_preparation_and_sees_the_running_game() {
        let root = std::env::temp_dir().join(format!(
            "ferro-launch-update-{}",
            uuid::Uuid::new_v4().simple()
        ));
        demo::generate(&root, false).unwrap();
        let core = Arc::new(Core::new(Some(root.clone())).unwrap());
        let silent: ProgressFn = Arc::new(|_, _, _| {});
        let update = core
            .check_modpack_update("kitchen-sink", &silent)
            .await
            .unwrap()
            .expect("kitchen sink is behind");
        let entered = Arc::new(tokio::sync::Notify::new());
        let entered_launch = entered.clone();
        let launch_progress: ProgressFn = Arc::new(move |_, _, _| entered_launch.notify_one());
        let launch_core = core.clone();
        let launching = tokio::spawn(async move {
            launch_core
                .launch("kitchen-sink", None, None, Verify::Size, false, &launch_progress)
                .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        let err = core
            .apply_modpack_update("kitchen-sink", &update.new_version_id, &Watch::none(), &silent)
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("close `Kitchen Sink` before updating its modpack"),
            "{err:#}"
        );
        let mut launched = tokio::time::timeout(std::time::Duration::from_secs(5), launching)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        crate::testutil::kill_launched(&mut launched.child);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// While an install waits for a file the user has to download by hand, no launcher lock is held: other content
    /// operations, store cleanup (which needs the storage write lock) and launches all go ahead. A file found while
    /// waiting is staged outside the store, so cleanup can't remove it before the install links it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn other_work_proceeds_while_a_blocked_file_is_pending() {
        use std::time::Duration;
        let root = std::env::temp_dir().join(format!("ferro-blocked-pending-{}", uuid::Uuid::new_v4().simple()));
        demo::generate(&root, false).unwrap();
        let core = Arc::new(Core::new(Some(root.clone())).unwrap());
        let silent: ProgressFn = Arc::new(|_, _, _| {});
        let mixed = instance::list(&core.paths).unwrap().into_iter().find(|i| i.config.name == "Mixed Sources").unwrap().id;
        let downloads = root.join("pending-downloads");
        std::fs::create_dir_all(&downloads).unwrap();

        let (missing_tx, mut missing_rx) = tokio::sync::mpsc::unbounded_channel::<usize>();
        let mut watch = Watch::new(Arc::new(move |files: &[blocked::BlockedFile], _: &[PathBuf]| {
            let _ = missing_tx.send(files.iter().filter(|f| !f.found).count());
        }));
        watch.dirs = vec![downloads.clone()];
        watch.poll = Duration::from_millis(20);
        let (install_core, install_watch, install_progress, id) = (core.clone(), watch.clone(), silent.clone(), mixed.clone());
        let installing =
            tokio::spawn(async move { install_core.install_content(&id, demo::BLOCKED_SLUG, None, &install_watch, &install_progress).await });
        let missing = tokio::time::timeout(Duration::from_secs(10), missing_rx.recv()).await.expect("the install starts waiting").unwrap();
        assert_eq!(missing, 1);

        let quick = Duration::from_secs(10);
        tokio::time::timeout(quick, core.content("kitchen-sink")).await.expect("content isn't blocked").unwrap();
        tokio::time::timeout(quick, core.content(&mixed)).await.expect("not even for the waiting instance").unwrap();
        tokio::time::timeout(quick, core.check_updates("kitchen-sink")).await.expect("update checks aren't blocked").unwrap();
        let other = core.content("kitchen-sink").await.unwrap().entries.into_iter().find(|e| e.kind == ContentKind::Mod).unwrap();
        tokio::time::timeout(quick, core.set_content_enabled("kitchen-sink", other.kind, &other.file_name, false))
            .await
            .expect("other content edits aren't blocked")
            .unwrap();
        tokio::time::timeout(quick, core.clean_all()).await.expect("cleanup gets the storage write lock").unwrap();
        let launched = tokio::time::timeout(quick, core.launch("kitchen-sink", None, None, Verify::Size, false, &silent))
            .await
            .expect("launching isn't blocked")
            .unwrap();
        stop_launched(launched);

        // "Download" the file; the install finishes and links it.
        for f in std::fs::read_dir(demo::blocked_source_dir(&core.paths)).unwrap().flatten() {
            std::fs::copy(f.path(), downloads.join(f.file_name())).unwrap();
        }
        let manifest = tokio::time::timeout(quick, installing).await.expect("the install finishes").unwrap().unwrap();
        let entry = manifest.entries.iter().find(|e| e.file_name.starts_with("hand-delivered")).expect("blocked mod installed");
        let game = instance::find(&core.paths, &mixed).unwrap().game_dir();
        assert!(entry.path(&game).is_file());
        let staging = blocked::staging_dir(&core.paths);
        let leftovers = || std::fs::read_dir(&staging).map(|d| d.flatten().filter(|e| e.file_name() != ".lock").count()).unwrap_or(0);
        assert_eq!(leftovers(), 0, "nothing is left in staging");
        // A copy left by a process that died while waiting is removed when ferro next starts.
        std::fs::write(staging.join("cf_99"), b"stale").unwrap();
        drop(Core::new(Some(root.clone())).unwrap());
        assert_eq!(leftovers(), 0, "stale staged copies are cleaned at startup");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Demo data: CurseForge's build of Loom API is the same mod (`loom_api` in the jar) as Modrinth's Loom API.
    #[tokio::test]
    async fn mixed_sources_never_install_the_same_mod_twice_and_preflight_matches_by_mod_id() {
        let root = std::env::temp_dir().join(format!("ferro-mixed-dupes-{}", uuid::Uuid::new_v4().simple()));
        demo::generate(&root, false).unwrap();
        let core = Core::new(Some(root.clone())).unwrap();
        let silent: ProgressFn = Arc::new(|_, _, _| {});
        let mixed = instance::list(&core.paths).unwrap().into_iter().find(|i| i.config.name == "Mixed Sources").unwrap();
        let cat = Catalog::load(&core.paths).unwrap();
        let cf_loom = cat.find_project(Source::Curseforge, demo::CF_LOOM).unwrap().hit.project_id.clone();
        core.install_content(&mixed.id, "loom-api", None, &Watch::none(), &silent).await.unwrap();

        // Asking for CurseForge's copy next to Modrinth's is refused, and nothing changes.
        let before = content::list(&mixed).entries.len();
        let err = core.install_content(&mixed.id, &cf_loom, None, &Watch::none(), &silent).await.unwrap_err();
        assert!(err.to_string().contains("already installed from Modrinth"), "{err:#}");
        assert_eq!(content::list(&mixed).entries.len(), before);

        // A CurseForge mod that needs CurseForge's Loom API uses the Modrinth one instead of a second copy.
        let manifest = core.install_content(&mixed.id, demo::CF_LOOM_BRIDGE, None, &Watch::none(), &silent).await.unwrap();
        assert!(!manifest.entries.iter().any(|e| e.project_id.as_deref() == Some(cf_loom.as_str())), "no second Loom API");
        let bridge = manifest.entries.iter().find(|e| e.file_name.starts_with(demo::CF_LOOM_BRIDGE)).unwrap().clone();
        assert_eq!(bridge.requires, ["loom-api"]);
        let missing = |check: &LaunchCheck| check.problems.iter().any(|p| p.id == preflight::CheckId::MissingModDependency);
        assert!(!missing(&core.launch_check(&mixed.id).await.unwrap()));

        // A file identified by fingerprint records CurseForge's project id; its jar names `loom_api`, which the
        // Modrinth jar provides, so preflight doesn't report a false missing mod.
        let mut stored = content::list(&mixed);
        stored.entries.iter_mut().find(|e| e.file_name == bridge.file_name).unwrap().requires = vec![cf_loom.clone()];
        content::save(&mixed, &stored).unwrap();
        assert!(!missing(&core.launch_check(&mixed.id).await.unwrap()), "satisfied by the jar's mod id");
        let loom = content::list(&mixed).entries.into_iter().find(|e| e.project_id.as_deref() == Some("loom-api")).unwrap();
        core.set_content_enabled(&mixed.id, loom.kind, &loom.file_name, false).await.unwrap();
        assert!(missing(&core.launch_check(&mixed.id).await.unwrap()), "with Loom API disabled it really is missing");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Demo data: a simulated CurseForge outage still lists Modrinth updates, with a warning for CurseForge.
    #[tokio::test]
    async fn a_curseforge_outage_still_lists_modrinth_updates() {
        let root = std::env::temp_dir().join(format!("ferro-cf-outage-{}", uuid::Uuid::new_v4().simple()));
        demo::generate(&root, false).unwrap();
        let core = Core::new(Some(root.clone())).unwrap();
        let silent: ProgressFn = Arc::new(|_, _, _| {});
        let mixed = instance::list(&core.paths).unwrap().into_iter().find(|i| i.config.name == "Mixed Sources").unwrap().id;
        // Mixed Sources' outdated files are CurseForge ones; put one Modrinth mod a version behind too.
        let mut older = None;
        for e in content::list(&instance::find(&core.paths, &mixed).unwrap()).entries {
            if e.source() != Some(Source::Modrinth) || e.dependency {
                continue;
            }
            let Some(project) = e.project_id else { continue };
            let versions = core.project_versions(&project, Some(&mixed)).await.unwrap();
            if versions.len() >= 2 {
                older = Some((project, versions.last().unwrap().id.clone()));
                break;
            }
        }
        let (project, version) = older.expect("a Modrinth mod with an older version");
        core.apply_update(&mixed, &project, &version, &Watch::none(), &silent).await.unwrap();
        let all = core.check_updates(&mixed).await.unwrap();
        assert!(all.warnings.is_empty());
        assert!(all.updates.iter().any(|u| u.project_id.starts_with("cf:")) && all.updates.iter().any(|u| !u.project_id.starts_with("cf:")));

        std::fs::write(demo::curseforge_outage_marker(&core.paths), b"").unwrap();
        let check = core.check_updates(&mixed).await.unwrap();
        assert!(!check.updates.is_empty() && check.updates.iter().all(|u| !u.project_id.starts_with("cf:")), "{:?}", check.updates);
        assert_eq!(check.warnings.len(), 1);
        assert!(check.warnings[0].starts_with("Couldn't check CurseForge for updates"), "{:?}", check.warnings);
        let report = core.apply_updates(&mixed, &Watch::none(), &silent).await.unwrap();
        assert_eq!(report.warnings, check.warnings, "applying reports the skipped source too");

        std::fs::remove_file(demo::curseforge_outage_marker(&core.paths)).unwrap();
        let after = core.check_updates(&mixed).await.unwrap();
        assert!(after.updates.iter().all(|u| u.project_id.starts_with("cf:")), "only the CurseForge updates are left: {:?}", after.updates);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn auth_test_account(refresh: &str, access: &str, expires_at: u64, client_id: &str) -> Account {
        Account {
            uuid: "0123456789abcdef0123456789abcdef".into(),
            name: "PlayerOne".into(),
            kind: auth::AccountKind::Microsoft {
                refresh_token: refresh.into(),
                access_token: access.into(),
                expires_at,
                client_id: Some(client_id.into()),
                ownership_verified: Some(auth::now()),
                needs_reauth: false,
                reauth_reason: None,
            },
        }
    }

    fn seed_auth_root(prefix: &str, account: Account, client_id: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("ferro-{prefix}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("config.toml"), format!("msa_client_id = \"{client_id}\"\n")).unwrap();
        let paths = Paths { root: root.clone() };
        let mut store = AccountStore::default();
        store.upsert(account);
        store.save(&paths).unwrap();
        root
    }

    fn stored_microsoft(root: &std::path::Path) -> auth::MicrosoftAccount {
        let paths = Paths { root: root.to_path_buf() };
        let mut store = AccountStore::load(&paths).unwrap();
        store.select(None).unwrap().microsoft().expect("microsoft account")
    }

    #[tokio::test]
    async fn rotated_refresh_token_is_persisted_before_the_minecraft_chain() {
        use crate::testutil::{MockServer, Response};
        let server = MockServer::start(|req| {
            if req.path == "/token" {
                Response::json(200, r#"{"access_token":"ms-new","refresh_token":"rotated-refresh"}"#)
            } else {
                Response::text(500, "chain unavailable")
            }
        })
        .await;
        let account = auth_test_account("old-refresh", "old-access", auth::now() + 120, "client-test");
        let root = seed_auth_root("refresh-rotation", account, "client-test");
        let endpoints = auth::AuthEndpoints::loopback(server.base());
        let core = Core::new_with_auth_endpoints(Some(root.clone()), endpoints).unwrap();

        let prepared = core.prepare_auth(None).await.expect("the still-valid Minecraft token can launch when the chain fails");
        assert_eq!(prepared.auth.access_token, "old-access");
        assert!(prepared.reauth.is_none());
        let stored = stored_microsoft(&root);
        assert_eq!(stored.refresh_token, "rotated-refresh", "the rotated token survives the later chain failure");
        assert_eq!(stored.access_token, "old-access", "the old Minecraft token is not overwritten by a failed chain");
        assert_eq!(server.requests().iter().filter(|r| r.path == "/token").count(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn lost_ownership_fails_the_launch_and_withdraws_verification() {
        use crate::testutil::{MockServer, Response};
        let xbox = r#"{"Token":"t","DisplayClaims":{"xui":[{"uhs":"uhs-1"}]}}"#;
        let server = MockServer::start(move |req| match req.path.as_str() {
            "/token" => Response::json(200, r#"{"access_token":"ms-new","refresh_token":"rotated-refresh"}"#),
            "/xbl" | "/xsts" => Response::json(200, xbox),
            "/launcher/login" => Response::json(200, r#"{"access_token":"mc-access","expires_in":3600}"#),
            path if path.starts_with("/entitlements/license") => Response::json(200, r#"{"items":[]}"#),
            _ => Response::text(404, "not found"),
        })
        .await;
        let account = auth_test_account("old-refresh", "old-access", auth::now() + 120, "client-test");
        let root = seed_auth_root("lost-ownership", account, "client-test");
        let endpoints = auth::AuthEndpoints::loopback(server.base());
        let core = Core::new_with_auth_endpoints(Some(root.clone()), endpoints).unwrap();

        assert!(core.prepare_auth(None).await.is_err(), "a still-valid token must not hide a lost entitlement");
        let stored = stored_microsoft(&root);
        assert!(stored.ownership_verified.is_none());
        let store = AccountStore::load(&Paths { root: root.clone() }).unwrap();
        assert!(!auth::offline_accounts_allowed_with(&store, false, false), "the offline gate closes once ownership is gone");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn invalid_grant_marks_reauth_and_a_valid_token_can_still_launch() {
        use crate::testutil::{MockServer, Response};
        let server = MockServer::start(|req| {
            if req.path == "/token" {
                Response::json(400, r#"{"error":"invalid_grant","error_description":"refresh token was revoked"}"#)
            } else {
                Response::text(500, "unexpected request")
            }
        })
        .await;
        let account = auth_test_account("revoked-refresh", "still-valid-access", auth::now() + 120, "client-test");
        let root = seed_auth_root("invalid-grant", account, "client-test");
        let endpoints = auth::AuthEndpoints::loopback(server.base());
        let core = Core::new_with_auth_endpoints(Some(root.clone()), endpoints).unwrap();

        let prepared = core.prepare_auth(None).await.expect("the current Minecraft token is still valid");
        assert_eq!(prepared.auth.access_token, "still-valid-access");
        let required = prepared.reauth.expect("re-auth is required");
        assert_eq!(required.name, "PlayerOne");
        assert!(required.reason.contains("refresh token was revoked"), "{}", required.reason);

        let stored = stored_microsoft(&root);
        assert!(stored.needs_reauth);
        assert!(stored.reauth_reason.as_deref().unwrap_or_default().contains("refresh token was revoked"));
        assert_eq!(server.requests().iter().filter(|r| r.path == "/token").count(), 1);

        let again = core.prepare_auth(None).await.expect("flagged but still-valid account launches");
        assert!(again.reauth.is_some());
        assert_eq!(server.requests().iter().filter(|r| r.path == "/token").count(), 1, "a flagged account waits for interactive sign-in");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// First-party accounts refresh through the legacy live.com endpoint and the device-key chain; the v2
    /// endpoint must never see their refresh token, and sisu/authorize runs with a null session id.
    #[tokio::test]
    async fn first_party_accounts_refresh_through_the_device_key_chain() {
        use crate::testutil::{MockServer, Response};
        let server = MockServer::start(|req| match req.path.as_str() {
            "/live/token" => Response::json(200, r#"{"access_token":"fp-ms-access","refresh_token":"fp-rotated"}"#),
            "/device/authenticate" => Response::json(200, r#"{"Token":"device-token","NotAfter":"2999-01-01T00:00:00Z"}"#),
            "/sisu/authorize" => Response::json(200, r#"{"UserToken":{"Token":"user-token"},"TitleToken":{"Token":"title-token"}}"#),
            "/xsts" => Response::json(200, r#"{"Token":"xsts-token","DisplayClaims":{"xui":[{"uhs":"uhs-1"}]}}"#),
            "/launcher/login" => Response::json(200, r#"{"access_token":"fp-mc-access","expires_in":3600}"#),
            path if path.starts_with("/entitlements/license") => Response::json(200, r#"{"items":[{"name":"product_minecraft"}]}"#),
            "/minecraft/profile" => Response::json(200, r#"{"id":"0123456789abcdef0123456789abcdef","name":"PlayerOne"}"#),
            _ => Response::text(404, "not found"),
        })
        .await;
        let account = auth_test_account("fp-old-refresh", "fp-old-access", auth::now() + 120, crate::first_party::FIRST_PARTY_CLIENT_ID);
        let root = seed_auth_root("fp-refresh-dispatch", account, "");
        let endpoints = auth::AuthEndpoints::loopback(server.base());
        let core = Core::new_with_auth_endpoints(Some(root.clone()), endpoints).unwrap();

        let prepared = core.prepare_auth(None).await.expect("the first-party chain refreshes");
        assert_eq!(prepared.auth.access_token, "fp-mc-access");
        let stored = stored_microsoft(&root);
        assert_eq!(stored.refresh_token, "fp-rotated", "the rotation is persisted");
        assert_eq!(stored.client_id.as_deref(), Some(crate::first_party::FIRST_PARTY_CLIENT_ID), "the account stays first-party");
        assert!(!stored.needs_reauth);

        let requests = server.requests();
        assert!(!requests.iter().any(|r| r.path == "/token"), "the v2 endpoint never sees a first-party token");
        let live = requests.iter().find(|r| r.path == "/live/token").expect("the legacy endpoint carries the refresh");
        let form = live.form();
        assert_eq!(form.get("grant_type").map(String::as_str), Some("refresh_token"));
        assert_eq!(form.get("refresh_token").map(String::as_str), Some("fp-old-refresh"));
        let authorize = requests.iter().find(|r| r.path == "/sisu/authorize").expect("sisu authorize");
        assert!(authorize.json()["SessionId"].is_null(), "refresh re-runs sisu without a session");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// invalid_grant on the first-party endpoint flags re-auth exactly like the v2 chain.
    #[tokio::test]
    async fn first_party_invalid_grant_marks_reauth() {
        use crate::testutil::{MockServer, Response};
        let server = MockServer::start(|req| {
            if req.path == "/live/token" {
                Response::json(400, r#"{"error":"invalid_grant","error_description":"revoked by the user"}"#)
            } else {
                Response::text(500, "unexpected request")
            }
        })
        .await;
        let account = auth_test_account("fp-dead-refresh", "fp-valid-access", auth::now() + 120, crate::first_party::FIRST_PARTY_CLIENT_ID);
        let root = seed_auth_root("fp-invalid-grant", account, "");
        let endpoints = auth::AuthEndpoints::loopback(server.base());
        let core = Core::new_with_auth_endpoints(Some(root.clone()), endpoints).unwrap();

        let prepared = core.prepare_auth(None).await.expect("the still-valid Minecraft token launches");
        assert!(prepared.reauth.is_some(), "re-auth is required");
        let stored = stored_microsoft(&root);
        assert!(stored.needs_reauth);
        assert!(stored.reauth_reason.as_deref().unwrap_or_default().contains("revoked by the user"), "{:?}", stored.reauth_reason);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The whole interactive first-party path through Core: the login future waits on a paste, pastes are
    /// validated (wrong state rejected with the user-facing reason, right one accepted), and the signed-in
    /// account lands in the store marked first-party.
    #[tokio::test]
    async fn first_party_login_paste_flow_signs_in_end_to_end() {
        use crate::testutil::{MockServer, Response};
        let server = MockServer::start(|req| match req.path.as_str() {
            "/live/token" => Response::json(200, r#"{"access_token":"fp-ms","refresh_token":"fp-refresh"}"#),
            "/device/authenticate" => Response::json(200, r#"{"Token":"device-token","NotAfter":"2999-01-01T00:00:00Z"}"#),
            "/sisu/authenticate" => {
                let state = req.json()["Query"]["state"].as_str().unwrap_or_default().to_string();
                let mut response = Response::json(200, &format!(r#"{{"MsaOAuthRedirect":"https://login.live.com/oauth20_authorize.srf?state={state}"}}"#));
                response.headers.push(("X-SessionId".into(), "session-1".into()));
                response
            }
            "/sisu/authorize" => Response::json(200, r#"{"UserToken":{"Token":"user-token"},"TitleToken":{"Token":"title-token"}}"#),
            "/xsts" => Response::json(200, r#"{"Token":"xsts-token","DisplayClaims":{"xui":[{"uhs":"uhs-1"}]}}"#),
            "/launcher/login" => Response::json(200, r#"{"access_token":"fp-mc","expires_in":3600}"#),
            path if path.starts_with("/entitlements/license") => Response::json(200, r#"{"items":[{"name":"product_minecraft"}]}"#),
            "/minecraft/profile" => Response::json(200, r#"{"id":"0123456789abcdef0123456789abcdef","name":"PlayerOne"}"#),
            _ => Response::text(404, "not found"),
        })
        .await;
        let root = std::env::temp_dir().join(format!("ferro-fp-login-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        let endpoints = auth::AuthEndpoints::loopback(server.base());
        let core = std::sync::Arc::new(Core::new_with_auth_endpoints(Some(root.clone()), endpoints).unwrap());

        // Nothing is waiting before the flow starts.
        assert_eq!(core.login_paste(0, "anything"), Ok(false));

        let (url_tx, mut url_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let login_core = core.clone();
        let login = tokio::spawn(async move {
            login_core
                .login_microsoft(77, move |prompt| {
                    if let auth::LoginPrompt::Url { url } = prompt {
                        let _ = url_tx.send(url.clone());
                    }
                })
                .await
        });

        // The prompt URL carries the flow's state; that is what a real user sees in the browser, and what the
        // pasted address is validated against.
        let url = tokio::time::timeout(std::time::Duration::from_secs(10), url_rx.recv()).await.expect("prompt arrives").expect("url");
        let parsed_url = reqwest::Url::parse(&url).unwrap();
        let state = parsed_url.query_pairs().find(|(k, _)| k == "state").map(|(_, v)| v.into_owned()).expect("state in the prompt url");

        // Junk and wrong-state pastes are rejected with the exact reason; the flow keeps waiting.
        let junk = core.login_paste(77, "this is not a url").unwrap_err();
        assert!(junk.contains("no sign-in code"), "{junk}");
        let foreign = format!("https://login.live.com/oauth20_desktop.srf?code=abc&state=not-{state}");
        let wrong = core.login_paste(77, &foreign).unwrap_err();
        assert!(wrong.contains("different sign-in attempt"), "{wrong}");

        // The right paste is accepted once, and a second paste finds no waiting flow afterwards.
        let good = format!("https://login.live.com/oauth20_desktop.srf?code=the-code&state={state}");
        assert_eq!(core.login_paste(77, &good), Ok(true));

        let account = tokio::time::timeout(std::time::Duration::from_secs(10), login).await.expect("sign-in finishes").expect("task").expect("account");
        assert_eq!(account.name, "PlayerOne");
        let ms = account.microsoft().expect("microsoft account");
        assert_eq!(ms.client_id.as_deref(), Some(crate::first_party::FIRST_PARTY_CLIENT_ID));
        assert_eq!(core.login_paste(77, &good), Ok(false), "the paste slot is gone once the sign-in finished");

        let stored = stored_microsoft(&root);
        assert_eq!(stored.refresh_token, "fp-refresh");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Accounts written before ferro recorded application ids can't be refreshed on a build with nothing
    /// configured — but sign-in is always available (first-party fallback), so they need re-authentication
    /// instead of being a dead end.
    #[tokio::test]
    async fn legacy_accounts_without_a_client_id_need_reauth_when_nothing_is_configured() {
        use crate::testutil::{MockServer, Response};
        let server = MockServer::start(|_| Response::text(500, "no request expected")).await;
        let mut account = auth_test_account("legacy-refresh", "legacy-access", auth::now() + 120, "client-test");
        account.kind = auth::AccountKind::Microsoft {
            refresh_token: "legacy-refresh".into(),
            access_token: "legacy-access".into(),
            expires_at: auth::now() + 120,
            client_id: None,
            ownership_verified: Some(auth::now()),
            needs_reauth: false,
            reauth_reason: None,
        };
        let root = seed_auth_root("legacy-no-client-id", account, "");
        let endpoints = auth::AuthEndpoints::loopback(server.base());
        let core = Core::new_with_auth_endpoints(Some(root.clone()), endpoints).unwrap();

        let prepared = core.prepare_auth(None).await.expect("the still-valid Minecraft token launches");
        assert_eq!(prepared.auth.access_token, "legacy-access");
        let required = prepared.reauth.expect("re-auth is required");
        assert!(required.reason.contains("must sign in once more"), "{}", required.reason);
        assert!(server.requests().is_empty(), "no refresh is even attempted");
        let stored = stored_microsoft(&root);
        assert!(stored.needs_reauth);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reauth_sign_in_replaces_only_the_target_and_preserves_default() {
        let mut target = auth_test_account("old-refresh", "old-access", auth::now() + 3600, "client-test");
        target.uuid = "target-uuid".into();
        target.name = "OldPlayer".into();
        let mut signed = auth_test_account("new-refresh", "new-access", auth::now() + 3600, "client-test");
        signed.uuid = "signed-uuid".into();
        signed.name = "NewPlayer".into();
        let mut other = auth_test_account("other-refresh", "other-access", auth::now() + 3600, "client-test");
        other.uuid = "other-uuid".into();
        other.name = "OtherPlayer".into();

        let mut store = AccountStore::default();
        store.upsert(target.clone());
        store.upsert(other.clone());
        assert_eq!(store.default.as_deref(), Some("target-uuid"));
        upsert_signed_in_account(&mut store, Some("target-uuid"), &signed);
        assert_eq!(store.accounts.len(), 3);
        assert!(store.accounts.iter().any(|a| a.uuid == "signed-uuid"));
        assert!(store.accounts.iter().any(|a| a.uuid == "other-uuid"));
        let kept = store.accounts.iter().find(|a| a.uuid == "target-uuid").expect("a different sign-in keeps the original account");
        assert!(kept.microsoft().expect("microsoft account").needs_reauth, "the original account still needs re-authentication");
        assert_eq!(store.default.as_deref(), Some("target-uuid"), "the existing default is not silently changed to a different account");

        let mut same = signed.clone();
        same.uuid = "target-uuid".into();
        upsert_signed_in_account(&mut store, Some("target-uuid"), &same);
        assert_eq!(store.accounts.len(), 3);
        let replaced = store.accounts.iter().find(|a| a.uuid == "target-uuid").expect("same-account replacement");
        let ms = replaced.microsoft().expect("microsoft account");
        assert_eq!(ms.refresh_token, "new-refresh");
        assert!(!ms.needs_reauth);

        let mut store = AccountStore::default();
        store.upsert(other.clone());
        store.upsert(target.clone());
        upsert_signed_in_account(&mut store, Some("target-uuid"), &signed);
        assert_eq!(store.default.as_deref(), Some("other-uuid"), "an unrelated default is not stolen");
    }

    #[tokio::test]
    async fn cancel_login_waits_for_a_concurrent_sign_in_to_register() {
        use crate::testutil::{MockServer, Response};
        let server = MockServer::start(|req| {
            if req.path == "/devicecode" {
                Response::json(200, r#"{"device_code":"device","user_code":"CODE-1234","verification_uri":"https://example.test/link","expires_in":900,"interval":1,"message":"sign in"}"#)
            } else {
                Response::json(400, r#"{"error":"authorization_pending"}"#)
            }
        })
        .await;
        let root = std::env::temp_dir().join(format!("ferro-login-cancel-race-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("config.toml"), "msa_client_id = \"client-test\"\n").unwrap();
        let endpoints = auth::AuthEndpoints::loopback(server.base());
        let mut core = Core::new_with_auth_endpoints(Some(root.clone()), endpoints).unwrap();
        core.browser_opener = Arc::new(|_| Ok(()));
        let core = Arc::new(core);

        let waiter_core = core.clone();
        let waiter = tokio::spawn(async move { waiter_core.cancel_login_wait(77).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let login_core = core.clone();
        let login = tokio::spawn(async move { login_core.login_microsoft(77, |_| {}).await });

        assert!(waiter.await.expect("waiter task"), "the cancellation reaches the slightly later sign-in");
        let err = tokio::time::timeout(Duration::from_secs(2), login).await.expect("sign-in stops promptly").expect("login task").expect_err("cancelled");
        assert_eq!(err.downcast_ref::<auth::AuthError>().map(|e| e.kind()), Some(auth::AuthErrorKind::Cancelled));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn stale_login_cancel_does_not_cancel_the_next_sign_in() {
        use crate::testutil::{MockServer, Response};
        let server = MockServer::start(|req| {
            if req.path == "/devicecode" {
                Response::json(200, r#"{"device_code":"device","user_code":"CODE-1234","verification_uri":"https://example.test/link","expires_in":900,"interval":1,"message":"sign in"}"#)
            } else {
                Response::json(400, r#"{"error":"authorization_pending"}"#)
            }
        })
        .await;
        let root = std::env::temp_dir().join(format!("ferro-login-stale-cancel-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("config.toml"), "msa_client_id = \"client-test\"\n").unwrap();
        let endpoints = auth::AuthEndpoints::loopback(server.base());
        let mut core = Core::new_with_auth_endpoints(Some(root.clone()), endpoints).unwrap();
        core.browser_opener = Arc::new(|_| Ok(()));
        let core = Arc::new(core);

        async fn wait_for_device_codes(server: &MockServer, count: usize) {
            tokio::time::timeout(Duration::from_secs(2), async {
                while server.requests().iter().filter(|r| r.path == "/devicecode").count() < count {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("device code requested");
        }

        let first_core = core.clone();
        let first = tokio::spawn(async move { first_core.login_microsoft(77, |_| {}).await });
        wait_for_device_codes(&server, 1).await;
        assert!(core.cancel_login(77));
        tokio::time::timeout(Duration::from_secs(2), first).await.expect("first sign-in stops").expect("first login task").expect_err("first sign-in cancelled");

        let second_core = core.clone();
        let second = tokio::spawn(async move { second_core.login_microsoft(78, |_| {}).await });
        wait_for_device_codes(&server, 2).await;
        assert!(!core.cancel_login(77), "the first sign-in's cancel is stale and must not hit the second");
        assert!(core.cancel_login(78), "the matching cancel still reaches the second sign-in");
        tokio::time::timeout(Duration::from_secs(2), second).await.expect("second sign-in stops").expect("second login task").expect_err("second sign-in cancelled");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn demo_flag_without_the_generated_marker_does_not_enable_demo_mode() {
        let root = std::env::temp_dir().join(format!("ferro-demo-spoof-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("config.toml"), "demo = true\n").unwrap();
        let core = Core::new(Some(root.clone())).unwrap();
        assert!(!core.is_demo(), "a bare config flag must not turn a non-generated root into demo mode");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn demo_written_microsoft_account_does_not_open_the_offline_gate_outside_demo() {
        let root = std::env::temp_dir().join(format!("ferro-demo-account-gate-{}", uuid::Uuid::new_v4().simple()));
        demo::generate(&root, false).unwrap();
        let paths = Paths { root: root.clone() };
        let demo_account = auth::account_from_parts(
            "demo",
            "demo-refresh-token".into(),
            auth::MinecraftSession {
                access_token: "demo-access-token".into(),
                expires_at: auth::now() + 3600,
                uuid: "00000000000000000000000000000001".into(),
                name: "DemoMicrosoft".into(),
                ownership_verified: auth::now(),
            },
        );
        let mut store = AccountStore::load(&paths).unwrap();
        store.upsert(demo_account);
        store.save(&paths).unwrap();

        std::fs::write(root.join("config.toml"), "demo = false\n").unwrap();
        let core = Core::new(Some(root.clone())).unwrap();
        assert!(!core.is_demo());
        let stored = AccountStore::load(&paths).unwrap();
        let account = stored.accounts.iter().find(|a| a.name == "DemoMicrosoft").expect("demo-written account");
        assert!(!account.verified_ownership());
        assert!(!auth::offline_accounts_allowed_with(&stored, false, false), "turning demo off closes the offline-account gate");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn client_id_mismatch_marks_reauth_without_touching_the_refresh_token() {
        use crate::testutil::{MockServer, Response};
        let server = MockServer::start(|_req| Response::text(500, "must not be called")).await;
        let account = auth_test_account("old-client-refresh", "valid-access", auth::now() + 3600, "old-client");
        let root = seed_auth_root("client-mismatch", account, "new-client");
        let endpoints = auth::AuthEndpoints::loopback(server.base());
        let core = Core::new_with_auth_endpoints(Some(root.clone()), endpoints).unwrap();

        let prepared = core.prepare_auth(None).await.expect("the valid token can launch");
        assert!(prepared.reauth.is_some());
        let stored = stored_microsoft(&root);
        assert!(stored.needs_reauth);
        assert!(stored.reauth_reason.as_deref().unwrap_or_default().contains("different Microsoft application id"));
        assert_eq!(stored.refresh_token, "old-client-refresh");
        assert!(server.requests().is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

}
