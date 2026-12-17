//! Message protocol for front-ends (the Odin UI talks to this through `ferro-ffi`).
//!
//! A front-end sends JSON `Command`s and gets back a request id. Results arrive later as JSON `Event`s carrying
//! that id. The host calls `notify` whenever an event is queued so the UI can sleep until there is work.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::Core;
use crate::auth::{Account, AccountKind};
use crate::blocked::{BlockedFile, Watch};
use crate::content::{ContentEntry, ContentKind, ContentManifest, SkippedUpdate, Update};
use crate::core::{InstancesSort, OnLaunch, SearchKind, VersionSummary};
use crate::diagnostics::{self, DiagnosticsPreview};
use crate::gc::CleanReport;
use crate::instance::InstanceConfig;
use crate::settings::InstanceChanges;
use crate::download::{ProgressFn, Verify};
use crate::instance::{Instance, LoaderKind, PlayStats};
use crate::java_manage::{JavaInstall, JavaRuntimeInfo};
use crate::launcher_import::{ImportCandidate, ImportIssue};
use crate::launch::Timings;
use crate::logs::{LogChunk, LogSource};
use crate::preflight::Problem;
use crate::saves::{Kind as SaveKind, RestoreMode, Screenshot, World};
use crate::servers::ServerStatus;
use crate::skins::{SkinEntry, SkinLibrary, SkinModel};
use crate::meta::LoaderVersion;
use crate::modrinth::SearchHit;
use crate::mrpack::{ExportOptions, ModpackUpdate};
use crate::self_update::Channel;
use crate::updater::{AlreadyChecking, StatusFn, UpdateStatus};
use crate::source::Source;

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Command {
    ListInstances,
    ListVersions {
        #[serde(default)]
        snapshots: bool,
    },
    ListLoaderVersions {
        loader: LoaderKind,
        minecraft: String,
    },
    CreateInstance {
        name: String,
        minecraft: String,
        #[serde(default)]
        loader: Option<LoaderKind>,
        #[serde(default)]
        loader_version: Option<String>,
    },
    ListAccounts,
    LoginMicrosoft {
        #[serde(default)]
        account: Option<String>,
    },
    CancelLogin {
        #[serde(default)]
        target: u64,
    },
    /// Delivers the pasted final-redirect address (or bare code) to a first-party Microsoft sign-in waiting
    /// for it. `target` is the login request id (0 tolerates any active one). Answers `ok` when accepted, an
    /// `error` event with the user-facing reason when the paste is invalid or no sign-in is waiting.
    LoginPaste {
        #[serde(default)]
        target: u64,
        text: String,
    },
    AddOfflineAccount {
        name: String,
    },
    SetDefaultAccount {
        account: String,
    },
    RemoveAccount {
        account: String,
    },
    /// Local skin library (`<root>/skins`).
    ListSkins,
    ImportSkin {
        path: PathBuf,
    },
    RenameSkin {
        skin: String,
        name: String,
    },
    DeleteSkin {
        skin: String,
    },
    SetSkinModel {
        skin: String,
        model: SkinModel,
    },
    /// Marks one skin as selected for one account (account uuid).
    SelectSkin {
        account: String,
        skin: String,
    },
    /// Front+back previews; each arrives as its own `skin_preview` event.
    GetSkinPreviews {
        ids: Vec<String>,
    },
    Launch {
        instance: String,
        #[serde(default)]
        account: Option<String>,
        /// Multiplayer server address (`host` or `host:port`) to join directly.
        #[serde(default)]
        server: Option<String>,
        #[serde(default)]
        verify: bool,
        /// Allow launching despite blocking pre-launch problems.
        #[serde(default)]
        ignore_checks: bool,
    },
    /// Runs the pre-launch checks without starting the game.
    CheckLaunch {
        instance: String,
    },
    GetConfig,
    SetConfig {
        #[serde(default)]
        theme: Option<String>,
        #[serde(default)]
        on_launch: Option<OnLaunch>,
        #[serde(default)]
        animation_ms: Option<u32>,
        #[serde(default)]
        instances_sort: Option<InstancesSort>,
        #[serde(default)]
        check_updates: Option<bool>,
        #[serde(default)]
        update_channel: Option<Channel>,
    },
    /// Launcher self-update status (answers with `launcher_update`).
    GetLauncherUpdate,
    /// Checks the update channel now and downloads/stages a newer version in the background.
    CheckLauncherUpdate,
    /// Debug: pretend a newer version is ready; restarting then only relaunches.
    SimulateLauncherUpdate,
    /// Swaps in the staged update and relaunches the UI with `state` (opaque UI state: page, window placement, ...).
    /// On success the caller should exit at once; on failure the old version stays and an error is reported.
    RestartToUpdate {
        #[serde(default)]
        state: serde_json::Value,
    },
    /// Sent by the UI after its first frame; in a relaunched process it completes the update handoff.
    ConfirmLauncherUpdate,
    Search {
        /// `modrinth` (default) or `curseforge`.
        #[serde(default)]
        source: Source,
        #[serde(default)]
        query: String,
        kind: SearchKind,
        #[serde(default)]
        instance: Option<String>,
        #[serde(default)]
        offset: u32,
    },
    ListContent {
        instance: String,
    },
    InstallContent {
        instance: String,
        project_id: String,
        #[serde(default)]
        version_id: Option<String>,
    },
    RemoveContent {
        instance: String,
        kind: ContentKind,
        file_name: String,
    },
    SetContentEnabled {
        instance: String,
        kind: ContentKind,
        file_name: String,
        enabled: bool,
    },
    CheckUpdates {
        instance: String,
    },
    ApplyUpdates {
        instance: String,
    },
    ApplyUpdate {
        instance: String,
        project_id: String,
        version_id: String,
    },
    CheckModpackUpdate {
        instance: String,
    },
    ApplyModpackUpdate {
        instance: String,
        version_id: String,
    },
    /// Detects importable instances from other launchers; `paths` are optional user-chosen instance folders,
    /// instances roots, launcher roots or exported MultiMC/Prism zips.
    ImportDetect {
        #[serde(default)]
        paths: Vec<PathBuf>,
    },
    /// Imports selected instances. Each candidate's source/path/profile fields locate the source; parsing happens again.
    ImportInstances {
        instances: Vec<ImportCandidate>,
    },
    ImportModpack {
        path: PathBuf,
    },
    InstallModpack {
        project_id: String,
        #[serde(default)]
        version_id: Option<String>,
    },
    ExportModpack {
        instance: String,
        path: PathBuf,
        #[serde(default)]
        options: ExportOptions,
    },
    DeleteInstance {
        instance: String,
    },
    DuplicateInstance {
        instance: String,
        include_worlds: bool,
    },
    /// A local `.jar`/`.zip` dropped into an instance; the kind is detected from the archive contents.
    InstallLocalContent {
        instance: String,
        path: PathBuf,
    },
    /// Removes unused store files, libraries, assets and Java runtimes.
    CleanStorage,
    /// Stops waiting for manually downloaded files in request `target`; nothing from it is installed.
    CancelBlocked {
        target: u64,
    },
    ListProjectVersions {
        project_id: String,
        /// Only versions that run in this instance.
        #[serde(default)]
        instance: Option<String>,
    },
    GetInstance {
        instance: String,
    },
    ListLogs {
        instance: String,
    },
    /// From `offset` to the end of the log (0 = all of it, or its tail when large).
    ReadLog {
        instance: String,
        source: String,
        #[serde(default)]
        offset: u64,
    },
    ClearLog {
        instance: String,
        source: String,
    },
    /// Servers from `servers.dat`, with live status.
    ListServers {
        instance: String,
    },
    AddServer {
        instance: String,
        name: String,
        address: String,
    },
    UpdateServer {
        instance: String,
        index: usize,
        name: String,
        address: String,
    },
    RemoveServer {
        instance: String,
        index: usize,
    },
    /// Worlds and screenshots of an instance.
    ListSaves {
        instance: String,
    },
    /// Cropped-to-fill thumbnails; each arrives as its own `thumbnail` event.
    GetThumbnails {
        instance: String,
        kind: SaveKind,
        names: Vec<String>,
        width: u32,
        height: u32,
    },
    BackupWorld {
        instance: String,
        world: String,
    },
    RestoreBackup {
        instance: String,
        world: String,
        backup: String,
        mode: RestoreMode,
    },
    /// Moves one backup zip to the Recycle Bin.
    DeleteBackup {
        instance: String,
        world: String,
        backup: String,
    },
    /// Moves a world or screenshot to the Recycle Bin.
    DeleteSave {
        instance: String,
        kind: SaveKind,
        name: String,
    },
    UpdateInstance {
        instance: String,
        changes: InstanceChanges,
    },
    /// Installed Mojang runtimes and Java installations found on this machine.
    ListJava,
    RepairJavaRuntime {
        component: String,
    },
    RemoveJavaRuntime {
        component: String,
    },
    /// Reads the `release` file beside one user-chosen java executable.
    InspectJava {
        path: PathBuf,
    },
    /// The runtime component and Java major version a Minecraft version needs.
    GetJavaRequirement {
        minecraft: String,
    },
    /// Fetches icons; each one arrives as its own `icon` event.
    /// Decodes an image from the themes folder, scaled to fit `max_size`; arrives as an `image` event.
    DecodeImage {
        path: PathBuf,
        max_size: u32,
    },
    GetIcons {
        urls: Vec<String>,
        size: u32,
    },
    /// Collects redacted diagnostics for previewing and reporting a problem.
    CollectDiagnostics {
        #[serde(default)]
        instance: Option<String>,
        #[serde(default)]
        extra_errors: Vec<String>,
    },
    /// Saves a redacted diagnostics `.zip` bundle from a collected snapshot.
    SaveDiagnosticsBundle {
        snapshot_id: String,
        path: PathBuf,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        description: Option<String>,
    },
    /// Builds a bounded GitCafe new-issue URL (plus full markdown body for clipboard) from a collected snapshot.
    BuildDiagnosticsIssueUrl {
        snapshot_id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        description: Option<String>,
    },
}

#[derive(Debug, Serialize)]
pub struct VersionInfo {
    pub id: String,
    pub name: String,
    pub version_number: String,
    pub version_type: String,
    pub game_versions: Vec<String>,
    pub loaders: Vec<String>,
    pub date_published: String,
}

#[derive(Debug, Serialize)]
pub struct ContentSummary {
    pub file_name: String,
    pub kind: ContentKind,
    pub title: String,
    pub version: Option<String>,
    pub project_id: Option<String>,
    pub enabled: bool,
    pub dependency: bool,
    /// Project ids this entry requires; the UI uses them to explain removal consequences.
    pub requires: Vec<String>,
    pub duplicate_disabled: bool,
    pub icon_url: Option<String>,
    /// `modrinth` or `curseforge` for content linked to a project; none for local files.
    pub source: Option<&'static str>,
}

impl From<&ContentEntry> for ContentSummary {
    fn from(e: &ContentEntry) -> Self {
        Self {
            file_name: e.file_name.clone(),
            kind: e.kind,
            title: e.title.clone(),
            version: e.version_number.clone(),
            project_id: e.project_id.clone(),
            enabled: e.enabled,
            dependency: e.dependency,
            requires: e.requires.clone(),
            duplicate_disabled: e.duplicate_disabled,
            icon_url: e.icon_url.clone().filter(|u| !u.is_empty()),
            source: e.project_id.as_deref().map(|id| Source::of(id).as_str()),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ServerSummary {
    pub index: usize,
    pub name: String,
    pub address: String,
    pub has_icon: bool,
    pub accept_textures: Option<bool>,
    pub hidden: bool,
    #[serde(flatten)]
    pub status: ServerStatus,
}

#[derive(Debug, Serialize)]
pub struct ImportedSummary {
    pub instance: InstanceSummary,
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct InstanceSummary {
    pub id: String,
    pub name: String,
    pub minecraft: String,
    pub loader: &'static str,
    pub loader_version: Option<String>,
    pub dir: PathBuf,
    pub modpack: Option<String>,
    pub icon_url: Option<String>,
    pub group: Option<String>,
    pub created: u64,
    #[serde(flatten)]
    pub stats: PlayStats,
}

impl From<&Instance> for InstanceSummary {
    fn from(i: &Instance) -> Self {
        let lv = i.config.loader.kind_and_version();
        Self {
            icon_url: i.config.modpack.as_ref().and_then(|m| m.icon_url.clone()).or_else(|| i.dir.join("icon.png").is_file().then(|| format!("instance-icon://{}", i.id))),
            group: i.config.group.clone(),
            created: i.config.created,
            stats: i.stats(),
            id: i.id.clone(),
            name: i.config.name.clone(),
            minecraft: i.config.minecraft.clone(),
            loader: lv.map_or("vanilla", |(k, _)| k.as_str()),
            loader_version: lv.map(|(_, v)| v.to_string()),
            dir: i.dir.clone(),
            modpack: i.config.modpack.as_ref().map(|m| format!("{} {}", m.name, m.version)),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct AccountSummary {
    pub uuid: String,
    pub name: String,
    pub kind: &'static str,
    pub needs_reauth: bool,
    pub ownership_verified: bool,
}

impl From<&Account> for AccountSummary {
    fn from(a: &Account) -> Self {
        let (kind, needs_reauth) = match &a.kind {
            AccountKind::Microsoft { needs_reauth, .. } => ("microsoft", *needs_reauth),
            AccountKind::Offline => ("offline", false),
        };
        Self { uuid: a.uuid.clone(), name: a.name.clone(), kind, needs_reauth, ownership_verified: a.verified_ownership() }
    }
}

#[derive(Debug, Serialize)]
pub struct SkinSummary {
    pub id: String,
    pub name: String,
    pub model: SkinModel,
    pub legacy: bool,
    pub imported_at: u64,
}

impl From<&SkinEntry> for SkinSummary {
    fn from(s: &SkinEntry) -> Self {
        Self { id: s.id.clone(), name: s.name.clone(), model: s.model, legacy: s.legacy, imported_at: s.imported_at }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Instances { request: u64, instances: Vec<InstanceSummary> },
    Versions { request: u64, versions: Vec<VersionSummary> },
    LoaderVersions { request: u64, versions: Vec<LoaderVersion> },
    InstanceCreated { request: u64, instance: InstanceSummary },
    ImportCandidates { request: u64, instances: Vec<ImportCandidate> },
    InstancesImported { request: u64, instances: Vec<ImportedSummary>, errors: Vec<ImportIssue> },
    ModpackUpdate { request: u64, instance: String, update: Option<ModpackUpdate> },
    Accounts { request: u64, accounts: Vec<AccountSummary>, default: Option<String>, offline_allowed: bool },
    DeviceCode { request: u64, user_code: String, verification_uri: String, message: String },
    /// First-party sign-in: the URL the user signs in at. The core already opened it in the browser; the UI
    /// displays it for manual copying and then takes the pasted final-redirect address back via `login_paste`.
    LoginUrl { request: u64, url: String },
    AccountAdded { request: u64, account: AccountSummary },
    /// This account must be signed in interactively again. `launched` says whether the game still started with its current valid token.
    AuthRequired { request: u64, account: String, name: String, reason: String, launched: bool },
    /// `selected` maps account uuid to skin id. `message` is a short user-visible result for library edits.
    Skins { request: u64, skins: Vec<SkinSummary>, selected: std::collections::HashMap<String, String>, #[serde(skip_serializing_if = "Option::is_none")] message: Option<String> },
    /// `rgba` is base64 of `width` x `height` RGBA8 pixels; empty when the skin couldn't be read.
    SkinPreview { request: u64, skin: String, width: u32, height: u32, rgba: String },
    Ok { request: u64 },
    Progress { request: u64, stage: String, done: u64, total: u64 },
    Launched { request: u64, pid: u32, timings: Timings },
    LaunchCheck { request: u64, instance: String, problems: Vec<Problem> },
    GameExited { request: u64, code: Option<i32> },
    /// `themes_dir` is where user theme files live (created if missing).
    /// `curseforge` is false in a build without a CurseForge API key (and no key configured).
    Config { request: u64, theme: Option<String>, on_launch: OnLaunch, animation_ms: u32, instances_sort: InstancesSort, check_updates: bool, update_channel: Channel, themes_dir: PathBuf, root: PathBuf, demo: bool, curseforge: bool, msa: bool },
    /// Launcher self-update state; `request` is 0 for background checks.
    LauncherUpdate {
        request: u64,
        #[serde(flatten)]
        status: UpdateStatus,
    },
    /// `rgba` is base64 of `width` x `height` RGBA8 pixels.
    Image { request: u64, path: PathBuf, width: u32, height: u32, rgba: String },
    SearchResults { request: u64, hits: Vec<SearchHit>, offset: u32, total_hits: u32 },
    Content {
        request: u64,
        instance: String,
        entries: Vec<ContentSummary>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        skipped_updates: Vec<SkippedUpdate>,
        /// Sources whose updates couldn't be checked (and so weren't applied).
        #[serde(skip_serializing_if = "Vec::is_empty")]
        update_warnings: Vec<String>,
    },
    LocalContentInstalled { request: u64, instance: String, file_name: String, kind: ContentKind, title: String },
    Updates {
        request: u64,
        instance: String,
        updates: Vec<Update>,
        /// One per source that couldn't be checked; the other sources' updates are still listed.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        warnings: Vec<String>,
    },
    InstanceDeleted { request: u64, instance: String, freed: CleanReport },
    InstanceSettings { request: u64, instance: String, config: InstanceConfig, total_memory_mb: u32 },
    /// `message` is a user-facing result when this event answers a repair/remove request.
    JavaInfo { request: u64, runtimes: Vec<JavaRuntimeInfo>, installs: Vec<JavaInstall>, message: String },
    JavaInstallInfo { request: u64, install: JavaInstall },
    JavaRequirement { request: u64, minecraft: String, component: String, major: u32 },
    Cleaned { request: u64, freed: CleanReport },
    ProjectVersions { request: u64, project_id: String, versions: Vec<VersionInfo> },
    /// `rgba` is base64 of `size` x `size` RGBA8 pixels; empty when the icon couldn't be loaded.
    Icon { request: u64, url: String, size: u32, rgba: String },
    Logs { request: u64, instance: String, sources: Vec<LogSource> },
    Saves { request: u64, instance: String, worlds: Vec<World>, screenshots: Vec<Screenshot> },
    Servers { request: u64, instance: String, servers: Vec<ServerSummary> },
    /// `rgba` is base64 of `width` x `height` RGBA8 pixels; empty when the image couldn't be read.
    Thumbnail { request: u64, instance: String, kind: SaveKind, name: String, width: u32, height: u32, rgba: String },
    WorldBackedUp { request: u64, instance: String, world: String, path: PathBuf },
    /// `name` is the folder the backup was restored as (`world` again when replacing).
    WorldRestored { request: u64, instance: String, world: String, backup: String, name: String, mode: RestoreMode },
    LogChunk {
        request: u64,
        instance: String,
        source: String,
        #[serde(flatten)]
        chunk: LogChunk,
    },
    Diagnostics {
        request: u64,
        #[serde(flatten)]
        preview: DiagnosticsPreview,
    },
    DiagnosticsSaved {
        request: u64,
        path: PathBuf,
        bytes: u64,
    },
    DiagnosticsIssueUrl {
        request: u64,
        url: String,
        truncated: bool,
        body: String,
    },
    /// Files request `request` waits for: CurseForge won't let launchers download them, so the user downloads each
    /// from its `page_url` into one of `folders`. Sent again whenever one is found (`found`).
    BlockedFiles { request: u64, files: Vec<BlockedFile>, folders: Vec<PathBuf> },
    /// `kind` is a stable machine-readable auth error code when the failure came from Microsoft sign-in/refresh.
    Error { request: u64, message: String, #[serde(skip_serializing_if = "Option::is_none")] kind: Option<String> },
}

impl Command {
    /// Long or file-changing work that restarting into a launcher update must not cut short.
    fn blocks_update_restart(&self) -> bool {
        matches!(
            self,
            Command::CreateInstance { .. }
                | Command::LoginMicrosoft { .. }
                | Command::Launch { .. }
                | Command::InstallContent { .. }
                | Command::RemoveContent { .. }
                | Command::SetContentEnabled { .. }
                | Command::ApplyUpdates { .. }
                | Command::ApplyUpdate { .. }
                | Command::ApplyModpackUpdate { .. }
                | Command::ImportInstances { .. }
                | Command::ImportModpack { .. }
                | Command::InstallModpack { .. }
                | Command::ExportModpack { .. }
                | Command::DeleteInstance { .. }
                | Command::DuplicateInstance { .. }
                | Command::InstallLocalContent { .. }
                | Command::CleanStorage
                | Command::BackupWorld { .. }
                | Command::RestoreBackup { .. }
                | Command::UpdateInstance { .. }
                | Command::RepairJavaRuntime { .. }
                | Command::RemoveJavaRuntime { .. }
                | Command::ImportSkin { .. }
                | Command::SaveDiagnosticsBundle { .. }
        )
    }
}

pub type Notify = Box<dyn Fn() + Send + Sync>;

#[derive(Clone)]
struct Sink {
    tx: mpsc::Sender<String>,
    notify: Arc<Notify>,
}

impl Sink {
    fn emit(&self, event: Event) {
        if let Ok(json) = serde_json::to_string(&event)
            && self.tx.send(json).is_ok() {
                (self.notify)();
            }
    }
}

pub struct Host {
    rt: Option<tokio::runtime::Runtime>,
    core: Arc<Core>,
    sink: Sink,
    rx: Mutex<mpsc::Receiver<String>>,
    next_id: AtomicU64,
    watches: Watches,
}

/// Requests that may be waiting for manually downloaded files, so `cancel_blocked` can stop them.
type Watches = Arc<Mutex<HashMap<u64, Watch>>>;

/// A watch for request `request` that reports blocked files as events; removed from `watches` when dropped.
struct RequestWatch {
    watch: Watch,
    request: u64,
    watches: Watches,
}

impl RequestWatch {
    fn new(sink: &Sink, watches: &Watches, request: u64) -> Self {
        let sink = sink.clone();
        let watch = Watch::new(Arc::new(move |files: &[BlockedFile], folders: &[PathBuf]| {
            sink.emit(Event::BlockedFiles { request, files: files.to_vec(), folders: folders.to_vec() });
        }));
        if let Ok(mut map) = watches.lock() {
            map.insert(request, watch.clone());
        }
        Self { watch, request, watches: watches.clone() }
    }
}

impl Drop for RequestWatch {
    fn drop(&mut self) {
        if let Ok(mut map) = self.watches.lock() {
            map.remove(&self.request);
        }
    }
}

impl Host {
    pub fn new(root: Option<PathBuf>, notify: Notify) -> Result<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).max_blocking_threads(64).thread_name("ferro-core").enable_all().build()?;
        let core = Arc::new(Core::new(root)?);
        let (tx, rx) = mpsc::channel();
        let sink = Sink { tx, notify: Arc::new(notify) };
        rt.spawn(update_loop(core.clone(), sink.clone()));
        Ok(Self { rt: Some(rt), core, sink, rx: Mutex::new(rx), next_id: AtomicU64::new(1), watches: Watches::default() })
    }

    /// Queues a command and returns its request id. Parse errors are reported as an `error` event.
    pub fn send(&self, json: &str) -> u64 {
        let request = self.next_id.fetch_add(1, Ordering::Relaxed);
        let sink = self.sink.clone();
        let command = match serde_json::from_str::<Command>(json) {
            Ok(c) => c,
            Err(e) => {
                sink.emit(Event::Error { request, message: format!("bad command: {e}"), kind: None });
                return request;
            }
        };
        let core = self.core.clone();
        // Counted from the moment it is queued, so a restart into an update can't slip in before it starts.
        let operation = command.blocks_update_restart().then(|| core.begin_operation());
        let watches = self.watches.clone();
        self.rt.as_ref().expect("runtime alive").spawn(async move {
            let _operation = operation;
            if let Err(e) = run(&core, &sink, &watches, request, command).await {
                let message = format!("{e:#}");
                let auth_error = e.downcast_ref::<crate::auth::AuthError>();
                let diagnostic = if let Some(err) = auth_error {
                    let status = err.status().map(|status| format!(", status={status}")).unwrap_or_default();
                    format!("{message}\nauth error: kind={}{status}", err.kind().as_str())
                } else {
                    message.clone()
                };
                core.record_error("command", diagnostic);
                let kind = auth_error.map(|err| err.kind().as_str().to_string());
                sink.emit(Event::Error { request, message, kind });
            }
        });
        request
    }

    pub fn poll(&self) -> Option<String> {
        self.rx.lock().ok()?.try_recv().ok()
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_timeout(Duration::from_secs(10));
        }
    }
}

/// Coalesces progress so a 4000-file asset download produces ~30 events per second, not 4000.
fn throttled_progress(sink: Sink, request: u64) -> ProgressFn {
    let last = Mutex::new(Instant::now() - Duration::from_secs(1));
    Arc::new(move |stage, done, total| {
        let mut last = last.lock().expect("progress lock");
        if done == 0 || done == total || last.elapsed() >= Duration::from_millis(33) {
            *last = Instant::now();
            sink.emit(Event::Progress { request, stage: stage.to_string(), done, total });
        }
    })
}

async fn run(core: &Arc<Core>, sink: &Sink, watches: &Watches, request: u64, command: Command) -> Result<()> {
    let watch = || RequestWatch::new(sink, watches, request);
    match command {
        Command::ListInstances => {
            let instances = core.instances()?.iter().map(InstanceSummary::from).collect();
            sink.emit(Event::Instances { request, instances });
        }
        Command::ListVersions { snapshots } => {
            sink.emit(Event::Versions { request, versions: core.versions(snapshots).await? });
        }
        Command::ListLoaderVersions { loader, minecraft } => {
            sink.emit(Event::LoaderVersions { request, versions: core.loader_versions(loader, &minecraft).await? });
        }
        Command::CreateInstance { name, minecraft, loader, loader_version } => {
            let instance = core.create_instance(&name, &minecraft, loader, loader_version).await?;
            sink.emit(Event::InstanceCreated { request, instance: (&instance).into() });
        }
        Command::ListAccounts => {
            let store = core.accounts()?;
            let offline_allowed = crate::auth::offline_accounts_allowed(&store, core.is_demo());
            let accounts = store.accounts.iter().map(AccountSummary::from).collect();
            sink.emit(Event::Accounts { request, accounts, default: store.default, offline_allowed });
        }
        Command::LoginMicrosoft { account: replace_account } => {
            let code_sink = sink.clone();
            let account = core
                .login_microsoft_replacing(request, replace_account.as_deref(), move |prompt| {
                    match prompt {
                        crate::auth::LoginPrompt::Device(code) => code_sink.emit(Event::DeviceCode {
                            request,
                            user_code: code.user_code.clone(),
                            verification_uri: code.verification_uri.clone(),
                            message: code.message.clone(),
                        }),
                        crate::auth::LoginPrompt::Url { url } => code_sink.emit(Event::LoginUrl { request, url: url.clone() }),
                    }
                })
                .await?;
            sink.emit(Event::AccountAdded { request, account: (&account).into() });
        }
        Command::LoginPaste { target, text } => {
            match core.login_paste(target, &text) {
                Ok(true) => sink.emit(Event::Ok { request }),
                Ok(false) => sink.emit(Event::Error { request, message: "no Microsoft sign-in is waiting for a pasted address".into(), kind: None }),
                Err(message) => sink.emit(Event::Error { request, message, kind: None }),
            }
        }
        Command::CancelLogin { target } => {
            core.cancel_login_wait(target).await;
            sink.emit(Event::Ok { request });
        }
        Command::AddOfflineAccount { name } => {
            let account = core.add_offline(&name).await?;
            sink.emit(Event::AccountAdded { request, account: (&account).into() });
        }
        Command::SetDefaultAccount { account } => {
            core.set_default_account(&account).await?;
            sink.emit(Event::Ok { request });
        }
        Command::RemoveAccount { account } => {
            core.remove_account(&account).await?;
            sink.emit(Event::Ok { request });
        }
        Command::ListSkins => {
            emit_skins(sink, request, core.skin_library()?, None);
        }
        Command::ImportSkin { path } => {
            let (library, entry) = core.import_skin(&path).await?;
            emit_skins(sink, request, library, Some(format!("Imported {}", entry.name)));
        }
        Command::RenameSkin { skin, name } => {
            let (library, entry) = core.rename_skin(&skin, &name).await?;
            emit_skins(sink, request, library, Some(format!("Renamed to {}", entry.name)));
        }
        Command::DeleteSkin { skin } => {
            let (library, entry) = core.delete_skin(&skin).await?;
            emit_skins(sink, request, library, Some(format!("Deleted {}", entry.name)));
        }
        Command::SetSkinModel { skin, model } => {
            let (library, entry) = core.set_skin_model(&skin, model).await?;
            emit_skins(sink, request, library, Some(format!("{} uses {} arms", entry.name, entry.model.as_str())));
        }
        Command::SelectSkin { account, skin } => {
            let (library, entry) = core.select_skin(&account, &skin).await?;
            emit_skins(sink, request, library, Some(format!("Selected {}", entry.name)));
        }
        Command::GetSkinPreviews { ids } => {
            use base64::Engine;
            for skin in ids {
                let preview = core.skin_preview(&skin).await.ok();
                let (width, height, rgba) = preview
                    .map(|(w, h, p)| (w, h, base64::engine::general_purpose::STANDARD.encode(p)))
                    .unwrap_or((32, 32, String::new()));
                sink.emit(Event::SkinPreview { request, skin, width, height, rgba });
            }
        }
        Command::CheckLaunch { instance } => {
            let check = core.launch_check(&instance).await?;
            sink.emit(Event::LaunchCheck { request, instance, problems: check.problems });
        }
        Command::Launch { instance, account, server, verify, ignore_checks } => {
            core.refuse_while_restarting()?;
            let progress = throttled_progress(sink.clone(), request);
            let verify = if verify { Verify::Strict } else { Verify::Size };
            let launched = match core.launch(&instance, account.as_deref(), server.as_deref(), verify, ignore_checks, &progress).await {
                Ok(launched) => launched,
                Err(err) => {
                    if let Some(check) = err.downcast_ref::<crate::preflight::LaunchCheckError>() {
                        sink.emit(Event::LaunchCheck { request, instance: check.instance_id.clone(), problems: check.check.problems.clone() });
                        return Ok(());
                    }
                    if let Some(required) = err.downcast_ref::<crate::auth::ReauthRequired>() {
                        sink.emit(Event::AuthRequired {
                            request,
                            account: required.account.clone(),
                            name: required.name.clone(),
                            reason: required.reason.clone(),
                            launched: false,
                        });
                        return Ok(());
                    }
                    return Err(err);
                }
            };
            let mut launched = launched;
            let auth_required = launched.auth_required.clone();
            core.note_game_started();
            // Stats are a nicety: failing to write them never fails the launch.
            let _ = core.record_play(&instance, None);
            sink.emit(Event::Launched { request, pid: launched.child.id(), timings: launched.timings });
            if let Some(required) = auth_required {
                sink.emit(Event::AuthRequired {
                    request,
                    account: required.account,
                    name: required.name,
                    reason: required.reason,
                    launched: true,
                });
            }
            let (sink, core) = (sink.clone(), core.clone());
            tokio::task::spawn_blocking(move || {
                let started = Instant::now();
                let code = launched.child.wait().ok().and_then(|s| s.code());
                core.note_game_exited();
                let _ = core.record_play(&instance, Some(started.elapsed().as_secs()));
                if let Some(c) = code
                    && c != 0
                {
                    core.record_error("game", format!("Instance `{instance}` exited with code {c}"));
                }
                sink.emit(Event::GameExited { request, code });
            });
        }
        Command::GetConfig => emit_config(sink, core, request, core.config()),
        Command::SetConfig { theme, on_launch, animation_ms, instances_sort, check_updates, update_channel } => {
            let channel_changed = update_channel.is_some_and(|c| c != core.update_channel());
            let config = core.update_config(|c| {
                if theme.is_some() {
                    c.theme = theme;
                }
                if let Some(o) = on_launch {
                    c.on_launch = o;
                }
                if let Some(ms) = animation_ms {
                    c.animation_ms = ms.min(400);
                }
                if let Some(sort) = instances_sort {
                    c.instances_sort = sort;
                }
                if let Some(check) = check_updates {
                    c.check_updates = check;
                }
                if update_channel.is_some() {
                    c.update_channel = update_channel;
                }
            })?;
            emit_config(sink, core, request, config);
            // A new channel may offer a different version right away.
            if channel_changed && core.config().check_updates {
                let (core, sink) = (core.clone(), sink.clone());
                tokio::spawn(async move { run_update_check(&core, &sink, 0).await });
            }
        }
        Command::GetLauncherUpdate => sink.emit(Event::LauncherUpdate { request, status: core.update_status() }),
        Command::CheckLauncherUpdate => run_update_check(core, sink, request).await,
        Command::SimulateLauncherUpdate => sink.emit(Event::LauncherUpdate { request, status: core.simulate_launcher_update() }),
        Command::RestartToUpdate { state } => {
            let c = core.clone();
            let restarting = tokio::task::spawn_blocking(move || c.restart_to_update(&state)).await?;
            match restarting {
                Ok(_) => sink.emit(Event::LauncherUpdate { request, status: core.update_status() }),
                Err(e) => {
                    sink.emit(Event::LauncherUpdate { request: 0, status: core.update_status() });
                    return Err(e);
                }
            }
        }
        Command::ConfirmLauncherUpdate => {
            let c = core.clone();
            let status = tokio::task::spawn_blocking(move || c.confirm_launcher_update()).await?;
            sink.emit(Event::LauncherUpdate { request, status });
        }
        Command::Search { source, query, kind, instance, offset } => {
            let r = core.search(source, &query, kind, instance.as_deref(), offset).await?;
            sink.emit(Event::SearchResults { request, hits: r.hits, offset: r.offset, total_hits: r.total_hits });
        }
        Command::ListContent { instance } => {
            let manifest = core.content(&instance).await?;
            emit_content(sink, request, instance, &manifest);
        }
        Command::InstallContent { instance, project_id, version_id } => {
            let progress = throttled_progress(sink.clone(), request);
            let w = watch();
            let manifest = core.install_content(&instance, &project_id, version_id.as_deref(), &w.watch, &progress).await?;
            emit_content(sink, request, instance, &manifest);
        }
        Command::RemoveContent { instance, kind, file_name } => {
            let manifest = core.remove_content(&instance, kind, &file_name).await?;
            emit_content(sink, request, instance, &manifest);
        }
        Command::SetContentEnabled { instance, kind, file_name, enabled } => {
            let manifest = core.set_content_enabled(&instance, kind, &file_name, enabled).await?;
            emit_content(sink, request, instance, &manifest);
        }
        Command::CheckUpdates { instance } => {
            let check = core.check_updates(&instance).await?;
            sink.emit(Event::Updates { request, instance, updates: check.updates, warnings: check.warnings });
        }
        Command::ApplyUpdates { instance } => {
            let progress = throttled_progress(sink.clone(), request);
            let w = watch();
            let report = core.apply_updates(&instance, &w.watch, &progress).await?;
            emit_content_with_skips(sink, request, instance, &report.manifest, &report.skipped, &report.warnings);
        }
        Command::ApplyUpdate { instance, project_id, version_id } => {
            let progress = throttled_progress(sink.clone(), request);
            let w = watch();
            let manifest = core.apply_update(&instance, &project_id, &version_id, &w.watch, &progress).await?;
            emit_content(sink, request, instance, &manifest);
        }
        Command::CheckModpackUpdate { instance } => {
            let progress = throttled_progress(sink.clone(), request);
            let update = core.check_modpack_update(&instance, &progress).await?;
            sink.emit(Event::ModpackUpdate { request, instance, update });
        }
        Command::ApplyModpackUpdate { instance, version_id } => {
            let progress = throttled_progress(sink.clone(), request);
            let w = watch();
            let instance = core.apply_modpack_update(&instance, &version_id, &w.watch, &progress).await?;
            sink.emit(Event::InstanceCreated { request, instance: (&instance).into() });
        }
        Command::ImportDetect { paths } => {
            sink.emit(Event::ImportCandidates { request, instances: core.detect_imports(paths).await? });
        }
        Command::ImportInstances { instances } => {
            let progress = throttled_progress(sink.clone(), request);
            let report = core.import_instances(instances, &progress).await?;
            let instances = report.imported.iter().map(|i| ImportedSummary { instance: (&i.instance).into(), warnings: i.warnings.clone() }).collect();
            sink.emit(Event::InstancesImported { request, instances, errors: report.errors });
        }
        Command::ImportModpack { path } => {
            let progress = throttled_progress(sink.clone(), request);
            let w = watch();
            let instance = core.import_modpack(&path, &w.watch, &progress).await?;
            sink.emit(Event::InstanceCreated { request, instance: (&instance).into() });
        }
        Command::InstallModpack { project_id, version_id } => {
            let progress = throttled_progress(sink.clone(), request);
            let w = watch();
            let instance = core.install_modpack(&project_id, version_id.as_deref(), &w.watch, &progress).await?;
            sink.emit(Event::InstanceCreated { request, instance: (&instance).into() });
        }
        Command::ExportModpack { instance, path, options } => {
            core.export_modpack(&instance, &path, options).await?;
            sink.emit(Event::Ok { request });
        }
        Command::DeleteInstance { instance } => {
            let freed = core.delete_instance(&instance).await?;
            sink.emit(Event::InstanceDeleted { request, instance, freed });
        }
        Command::DuplicateInstance { instance, include_worlds } => {
            let instance = core.duplicate_instance(&instance, include_worlds).await?;
            sink.emit(Event::InstanceCreated { request, instance: (&instance).into() });
        }
        Command::InstallLocalContent { instance, path } => {
            let (manifest, install) = core.install_local_content(&instance, &path).await?;
            emit_content(sink, request, instance.clone(), &manifest);
            sink.emit(Event::LocalContentInstalled { request, instance, file_name: install.file_name, kind: install.kind, title: install.title });
        }
        Command::CancelBlocked { target } => {
            if let Some(w) = watches.lock().ok().and_then(|map| map.get(&target).cloned()) {
                w.cancel();
            }
            sink.emit(Event::Ok { request });
        }
        Command::CleanStorage => {
            let freed = core.clean_all().await?;
            sink.emit(Event::Cleaned { request, freed });
        }
        Command::ListProjectVersions { project_id, instance } => {
            let versions = core
                .project_versions(&project_id, instance.as_deref())
                .await?
                .into_iter()
                .map(|v| VersionInfo {
                    id: v.id,
                    name: v.name,
                    version_number: v.version_number,
                    version_type: v.version_type,
                    game_versions: v.game_versions,
                    loaders: v.loaders,
                    date_published: v.date_published,
                })
                .collect();
            sink.emit(Event::ProjectVersions { request, project_id, versions });
        }
        Command::ListLogs { instance } => {
            let sources = core.logs(&instance)?;
            sink.emit(Event::Logs { request, instance, sources });
        }
        Command::ReadLog { instance, source, offset } => {
            let (core, i, s) = (core.clone(), instance.clone(), source.clone());
            let chunk = tokio::task::spawn_blocking(move || core.read_log(&i, &s, offset)).await??;
            sink.emit(Event::LogChunk { request, instance, source, chunk });
        }
        Command::ClearLog { instance, source } => {
            core.clear_log(&instance, &source)?;
            let chunk = core.read_log(&instance, &source, 0)?;
            sink.emit(Event::LogChunk { request, instance, source, chunk });
        }
        Command::ListServers { instance } => emit_servers(sink, core, request, instance).await?,
        Command::AddServer { instance, name, address } => {
            core.add_server(&instance, &name, &address).await?;
            emit_servers(sink, core, request, instance).await?;
        }
        Command::UpdateServer { instance, index, name, address } => {
            core.update_server(&instance, index, &name, &address).await?;
            emit_servers(sink, core, request, instance).await?;
        }
        Command::RemoveServer { instance, index } => {
            core.remove_server(&instance, index).await?;
            emit_servers(sink, core, request, instance).await?;
        }
        Command::ListSaves { instance } => emit_saves(sink, core, request, instance).await?,
        Command::GetThumbnails { instance, kind, names, width, height } => {
            use base64::Engine;
            use futures_util::StreamExt;
            futures_util::stream::iter(names)
                .for_each_concurrent(4, |name| {
                    let (core, instance) = (core.clone(), instance.clone());
                    async move {
                        let (c, i, n) = (core.clone(), instance.clone(), name.clone());
                        let rgba = tokio::task::spawn_blocking(move || c.thumbnail(&i, kind, &n, width, height)).await.ok().and_then(|r| r.ok());
                        let rgba = rgba.map(|p| base64::engine::general_purpose::STANDARD.encode(p)).unwrap_or_default();
                        sink.emit(Event::Thumbnail { request, instance, kind, name, width: width.clamp(16, 512), height: height.clamp(16, 512), rgba });
                    }
                })
                .await;
        }
        Command::BackupWorld { instance, world } => {
            let (c, i, w) = (core.clone(), instance.clone(), world.clone());
            let path = tokio::task::spawn_blocking(move || c.backup_world(&i, &w)).await??;
            sink.emit(Event::WorldBackedUp { request, instance, world, path });
        }
        Command::RestoreBackup { instance, world, backup, mode } => {
            let (c, i, w, b) = (core.clone(), instance.clone(), world.clone(), backup.clone());
            let name = tokio::task::spawn_blocking(move || c.restore_backup(&i, &w, &b, mode)).await??;
            sink.emit(Event::WorldRestored { request, instance: instance.clone(), world, backup, name, mode });
            emit_saves(sink, core, request, instance).await?;
        }
        Command::DeleteBackup { instance, world, backup } => {
            core.delete_backup(&instance, &world, &backup)?;
            emit_saves(sink, core, request, instance).await?;
        }
        Command::DeleteSave { instance, kind, name } => {
            core.delete_save(&instance, kind, &name)?;
            emit_saves(sink, core, request, instance).await?;
        }
        Command::GetInstance { instance } => {
            let config = core.instance_config(&instance)?;
            sink.emit(Event::InstanceSettings { request, instance, config, total_memory_mb: core.total_memory_mb() });
        }
        Command::UpdateInstance { instance, changes } => {
            let config = core.update_instance(&instance, changes).await?;
            sink.emit(Event::InstanceSettings { request, instance, config, total_memory_mb: core.total_memory_mb() });
        }
        Command::ListJava => emit_java_info(sink, core, request, "").await?,
        Command::RepairJavaRuntime { component } => {
            let progress = throttled_progress(sink.clone(), request);
            core.repair_java_runtime(&component, &progress).await?;
            emit_java_info(sink, core, request, &format!("Repaired {component}")).await?;
        }
        Command::RemoveJavaRuntime { component } => {
            let freed = core.remove_java_runtime(&component).await?;
            let mb = freed.bytes as f64 / (1024.0 * 1024.0);
            emit_java_info(sink, core, request, &format!("Removed {component}, freed {mb:.1} MB")).await?;
        }
        Command::InspectJava { path } => {
            let install = core.inspect_java(&path)?;
            sink.emit(Event::JavaInstallInfo { request, install });
        }
        Command::GetJavaRequirement { minecraft } => {
            let requirement = core.java_requirement(&minecraft).await?;
            sink.emit(Event::JavaRequirement { request, minecraft, component: requirement.component, major: requirement.major_version });
        }
        Command::DecodeImage { path, max_size } => {
            let themes = std::path::absolute(core.paths.root.join("themes"))?;
            let path = std::path::absolute(&path)?;
            // Themes can only reference images inside the themes folder.
            if !path.starts_with(&themes) {
                anyhow::bail!("theme images must be inside {}", themes.display());
            }
            let max = max_size.clamp(64, 2048);
            let p = path.clone();
            let img = tokio::task::spawn_blocking(move || -> Result<image::RgbaImage> {
                let img = image::open(&p)?;
                let img = if img.width() > max || img.height() > max { img.resize(max, max, image::imageops::FilterType::Triangle) } else { img };
                Ok(img.to_rgba8())
            })
            .await??;
            use base64::Engine;
            let (width, height) = img.dimensions();
            let rgba = base64::engine::general_purpose::STANDARD.encode(img.into_raw());
            sink.emit(Event::Image { request, path, width, height, rgba });
        }
        Command::GetIcons { urls, size } => {
            use base64::Engine;
            use futures_util::StreamExt;
            futures_util::stream::iter(urls)
                .for_each_concurrent(8, |url| async move {
                    let rgba = match core.icon(&url, size).await {
                        Ok(icon) => base64::engine::general_purpose::STANDARD.encode(icon.rgba),
                        Err(_) => String::new(),
                    };
                    sink.emit(Event::Icon { request, url, size: size.clamp(16, 256), rgba });
                })
                .await;
        }
        Command::CollectDiagnostics { instance, extra_errors } => {
            let (snapshot_id, report) = core.collect_diagnostics_snapshot(instance.as_deref(), &extra_errors).await?;
            sink.emit(Event::Diagnostics { request, preview: diagnostics::preview(snapshot_id, &report) });
        }
        Command::SaveDiagnosticsBundle { snapshot_id, path, title, description } => {
            let bytes = core
                .save_diagnostics_bundle(&snapshot_id, &path, title.as_deref(), description.as_deref())
                .await?;
            sink.emit(Event::DiagnosticsSaved { request, path, bytes });
        }
        Command::BuildDiagnosticsIssueUrl { snapshot_id, title, description } => {
            let (issue, body) = core.build_diagnostics_issue_url(&snapshot_id, title.as_deref(), description.as_deref())?;
            sink.emit(Event::DiagnosticsIssueUrl { request, url: issue.url, truncated: issue.truncated, body });
        }
    }
    Ok(())
}

fn emit_config(sink: &Sink, core: &Core, request: u64, config: crate::core::Config) {
    let themes_dir = core.paths.root.join("themes");
    let _ = std::fs::create_dir_all(&themes_dir);
    let root = std::path::absolute(&core.paths.root).unwrap_or_else(|_| core.paths.root.clone());
    sink.emit(Event::Config { request, theme: config.theme, on_launch: config.on_launch, animation_ms: config.animation_ms, instances_sort: config.instances_sort, check_updates: config.check_updates, update_channel: core.update_channel(), themes_dir, root, demo: core.is_demo(), curseforge: core.curseforge_available(), msa: core.msa_available() });
}

/// Startup tidy-up, then the automatic check: at start and whenever the channel's interval has passed (hourly on
/// Nightly, daily on Stable). Installs that can't update themselves (dev builds) never check automatically.
async fn update_loop(core: Arc<Core>, sink: Sink) {
    let c = core.clone();
    if let Ok(status) = tokio::task::spawn_blocking(move || c.update_startup()).await {
        sink.emit(Event::LauncherUpdate { request: 0, status });
    }
    loop {
        if core.config().check_updates && core.update_install().is_ok() && core.update_due() {
            run_update_check(&core, &sink, 0).await;
        }
        tokio::time::sleep(Duration::from_secs(5 * 60)).await;
    }
}

async fn run_update_check(core: &Arc<Core>, sink: &Sink, request: u64) {
    let on: StatusFn = {
        let sink = sink.clone();
        let last = Mutex::new(Instant::now() - Duration::from_secs(1));
        Arc::new(move |status: &UpdateStatus| {
            // Download progress is coalesced like other progress; phase changes always go out.
            let downloading = status.phase == crate::updater::UpdatePhase::Downloading && status.done > 0 && status.done < status.total;
            let mut last = last.lock().expect("progress lock");
            if !downloading || last.elapsed() >= Duration::from_millis(100) {
                *last = Instant::now();
                sink.emit(Event::LauncherUpdate { request, status: status.clone() });
            }
        })
    };
    match core.check_launcher_update(on).await {
        Ok(_) => {}
        Err(e) if e.is::<AlreadyChecking>() => {
            let mut status = core.update_status();
            status.message = Some(AlreadyChecking.to_string());
            sink.emit(Event::LauncherUpdate { request, status });
        }
        Err(e) => sink.emit(Event::Error { request, message: format!("{e:#}"), kind: None }),
    }
}

async fn emit_servers(sink: &Sink, core: &Arc<Core>, request: u64, instance: String) -> Result<()> {
    use futures_util::StreamExt;
    let entries = core.servers(&instance)?;
    let addresses: Vec<String> = entries.iter().map(|server| server.address.clone()).collect();
    let statuses: Vec<ServerStatus> = futures_util::stream::iter(addresses.into_iter().map(|address| {
        let core = core.clone();
        async move { core.server_status(&address).await }
    }))
    .buffered(12)
    .collect()
    .await;
    let servers = entries
        .into_iter()
        .enumerate()
        .map(|(index, server)| ServerSummary {
            index,
            has_icon: server.icon.is_some(),
            accept_textures: server.accept_textures,
            hidden: server.hidden,
            name: server.name,
            address: server.address,
            status: statuses.get(index).cloned().unwrap_or_default(),
        })
        .collect();
    sink.emit(Event::Servers { request, instance, servers });
    Ok(())
}

async fn emit_saves(sink: &Sink, core: &Arc<Core>, request: u64, instance: String) -> Result<()> {
    let (c, i) = (core.clone(), instance.clone());
    // Sizing worlds walks every file, so keep it off the async threads.
    let (worlds, screenshots) = tokio::task::spawn_blocking(move || c.saves(&i)).await??;
    sink.emit(Event::Saves { request, instance, worlds, screenshots });
    Ok(())
}

fn emit_skins(sink: &Sink, request: u64, library: SkinLibrary, message: Option<String>) {
    let skins = library.skins.iter().map(SkinSummary::from).collect();
    sink.emit(Event::Skins { request, skins, selected: library.selected, message });
}
async fn emit_java_info(sink: &Sink, core: &Arc<Core>, request: u64, message: &str) -> Result<()> {
    let overview = core.java_overview().await?;
    sink.emit(Event::JavaInfo { request, runtimes: overview.runtimes, installs: overview.installs, message: message.to_string() });
    Ok(())
}

fn emit_content(sink: &Sink, request: u64, instance: String, manifest: &ContentManifest) {
    emit_content_with_skips(sink, request, instance, manifest, &[], &[]);
}

fn emit_content_with_skips(sink: &Sink, request: u64, instance: String, manifest: &ContentManifest, skipped_updates: &[SkippedUpdate], update_warnings: &[String]) {
    let entries = manifest.entries.iter().map(ContentSummary::from).collect();
    sink.emit(Event::Content { request, instance, entries, skipped_updates: skipped_updates.to_vec(), update_warnings: update_warnings.to_vec() });
}


#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for(host: &Host, request: u64) -> serde_json::Value {
        for _ in 0..500 {
            if let Some(raw) = host.poll() {
                let event: serde_json::Value = serde_json::from_str(&raw).unwrap();
                if event["request"].as_u64() == Some(request) && event["type"] != "progress" {
                    return event;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for request {request}");
    }

    #[test]
    fn launch_reports_blocking_checks_and_ignore_checks_overrides() {
        let root = std::env::temp_dir().join(format!("ferro-api-preflight-{}", uuid::Uuid::new_v4().simple()));
        crate::demo::generate(&root, false).unwrap();
        let host = Host::new(Some(root.clone()), Box::new(|| {})).unwrap();

        let request = host.send(r#"{"op":"check_launch","instance":"crash-test"}"#);
        let event = wait_for(&host, request);
        assert_eq!(event["type"], "launch_check");
        let missing = event["problems"].as_array().unwrap().iter().find(|p| p["id"] == "missing_mod_dependency" && p["severity"] == "blocking").unwrap();
        assert_eq!(missing["action"]["name"], "Loom API", "{missing}");

        let request = host.send(r#"{"op":"check_launch","instance":"custom-java"}"#);
        let event = wait_for(&host, request);
        let problem = event["problems"].as_array().unwrap().iter().find(|p| p["id"] == "java_too_old").unwrap();
        assert_eq!(problem["action"]["type"], "pick_java", "{problem}");

        let request = host.send(r#"{"op":"launch","instance":"crash-test"}"#);
        let event = wait_for(&host, request);
        assert_eq!(event["type"], "launch_check", "{event}");
        assert_eq!(event["instance"], "crash-test");
        assert!(event["problems"].as_array().unwrap().iter().any(|p| p["severity"] == "blocking"), "{event}");

        let request = host.send(r#"{"op":"launch","instance":"crash-test","ignore_checks":true}"#);
        let event = wait_for(&host, request);
        assert_eq!(event["type"], "launched", "{event}");
        crate::testutil::kill_process_tree(event["pid"].as_u64().unwrap() as u32);
        let _ = std::fs::remove_dir_all(root);
    }
}
