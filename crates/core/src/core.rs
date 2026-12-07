use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::auth::{self, Account, AccountStore, DeviceCode};
use crate::content::{self, ContentKind, ContentManifest, Update};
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
use crate::launcher_update::{self, LauncherUpdate};
use crate::logs;
use crate::saves;
use crate::servers;
use crate::skins::{self, SkinEntry, SkinLibrary, SkinModel};
use crate::modrinth::{Modrinth, SearchFilter, SearchResults, Version};
use crate::mrpack::{self, ExportOptions, ModpackUpdate};
use crate::paths::Paths;
use crate::settings::{self, InstanceChanges};

/// Folder inside `instances/` that deleted instances are moved to before removal.
const TRASH: &str = ".trash";

/// Launcher-wide settings from `<root>/config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Azure app (client) id used for Microsoft sign-in. `FERRO_MSA_CLIENT_ID` overrides it.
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
    /// Check GitCafe once when the UI starts; only a link is shown, nothing is downloaded.
    #[serde(default = "default_check_updates")]
    pub check_updates: bool,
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

/// Everything the CLI and the UI can do. Owns the HTTP client so connections are reused across operations.
pub struct Core {
    pub paths: Paths,
    http: std::sync::OnceLock<reqwest::Client>,
    config: std::sync::Mutex<Config>,
    accounts_lock: tokio::sync::Mutex<()>,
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
}

impl Core {
    pub fn new(root: Option<PathBuf>) -> Result<Self> {
        let paths = Paths::resolve(root)?;
        std::fs::create_dir_all(&paths.root).with_context(|| format!("creating {}", paths.root.display()))?;
        let config: Config = match std::fs::read_to_string(paths.config()) {
            Ok(text) => toml::from_str(&text).context("parsing config.toml")?,
            Err(_) => Config::default(),
        };
        let demo = if config.demo { Some(Catalog::load(&paths)?) } else { None };
        mrpack::recover_updates(&paths)?;
        Ok(Self {
            paths,
            http: Default::default(),
            config: std::sync::Mutex::new(config),
            accounts_lock: Default::default(),
            content_lock: Default::default(),
            servers_lock: Default::default(),
            skins_lock: Default::default(),
            storage_lock: Default::default(),
            instance_locks: Default::default(),
            demo,
            error_log: ErrorLog::default(),
            diagnostics_snapshots: Default::default(),
        })
    }

    pub fn is_demo(&self) -> bool {
        self.demo.is_some()
    }

    fn http(&self) -> &reqwest::Client {
        self.http.get_or_init(crate::download::client)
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

    pub fn msa_client_id(&self) -> Option<String> {
        std::env::var("FERRO_MSA_CLIENT_ID").ok().filter(|s| !s.is_empty()).or_else(|| self.config().msa_client_id)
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

    /// Newer launcher release on GitCafe, if one is published. Demo roots never ask the network.
    pub async fn launcher_update(&self) -> Result<Option<LauncherUpdate>> {
        if self.demo.is_some() {
            return Ok(None);
        }
        launcher_update::latest_release(self.http()).await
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
        let minecraft = manifest.find(minecraft)?.id.clone();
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
        let mut store = AccountStore::load(&self.paths)?;
        let out = f(&mut store)?;
        store.save(&self.paths)?;
        Ok(out)
    }

    pub async fn login_microsoft(&self, on_code: impl FnOnce(&DeviceCode)) -> Result<Account> {
        let client_id = self
            .msa_client_id()
            .context("Microsoft sign-in isn't configured: set `msa_client_id` in config.toml (or FERRO_MSA_CLIENT_ID) to your Azure app id")?;
        if self.demo.is_some() {
            anyhow::bail!("Microsoft sign-in isn't available on demo data");
        }
        let account = auth::login_microsoft(self.http(), &client_id, on_code).await?;
        self.update_accounts(|s| {
            s.upsert(account.clone());
            Ok(())
        })
        .await?;
        Ok(account)
    }

    pub async fn add_offline(&self, name: &str) -> Result<Account> {
        let account = auth::offline(name);
        self.update_accounts(|s| {
            s.upsert(account.clone());
            Ok(())
        })
        .await?;
        Ok(account)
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

    pub async fn launch(&self, instance: &str, account: Option<&str>, server: Option<&str>, verify: Verify, progress: &ProgressFn) -> Result<Launched> {
        let requested = instance::find(&self.paths, instance)?;
        let server = server.map(servers::ServerAddress::parse).transpose()?;
        let client_id = self.msa_client_id();
        let auth = {
            let _guard = self.accounts_lock.lock().await;
            let mut store = AccountStore::load(&self.paths)?;
            let account = store.select(account)?;
            let (auth, changed) = auth::launch_auth(self.http(), client_id.as_deref(), account).await?;
            if changed {
                store.save(&self.paths)?;
            }
            auth
        };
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
        let mut launched = if let Some(cat) = &self.demo {
            demo::launch(cat, &instance, server.as_ref(), progress).await?
        } else {
            let _storage = self.storage_lock.read().await;
            launch::launch(self.http(), &self.paths, &instance, &auth, server.as_ref(), verify, progress).await?
        };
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

    /// Searches Modrinth. With an instance, results are limited to its Minecraft version and loader.
    pub async fn search(&self, query: &str, kind: SearchKind, instance: Option<&str>, offset: u32) -> Result<SearchResults> {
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
            return Ok(cat.search(query, project_type, game_version, loaders, offset, 20));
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
        content::sync(self.http(), &instance).await
    }

    pub async fn install_content(&self, instance: &str, project: &str, version: Option<&str>, progress: &ProgressFn) -> Result<ContentManifest> {
        let instance = self.instance(instance)?;
        let manifest = {
            let _storage = self.storage_lock.read().await;
            let _guard = self.content_lock.lock().await;
            match &self.demo {
                Some(cat) => demo::install(cat, &self.paths, &instance, project, version)?,
                None => content::install(self.http(), &self.paths, &instance, Some(project), version, true, progress).await?,
            }
        };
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

    pub async fn check_updates(&self, instance: &str) -> Result<Vec<Update>> {
        let instance = self.instance(instance)?;
        let _guard = self.content_lock.lock().await;
        match &self.demo {
            Some(cat) => demo::check_updates(cat, &instance),
            None => content::check_updates(self.http(), &instance).await,
        }
    }

    pub async fn apply_updates(&self, instance: &str, progress: &ProgressFn) -> Result<ContentManifest> {
        let instance = self.instance(instance)?;
        let manifest = {
            let _storage = self.storage_lock.read().await;
            let _guard = self.content_lock.lock().await;
            match &self.demo {
                Some(cat) => demo::apply_updates(cat, &self.paths, &instance, progress)?,
                None => content::apply_updates(self.http(), &self.paths, &instance, progress).await?,
            }
        };
        self.clean_store().await?;
        Ok(manifest)
    }

    /// Applies one update; dependencies stay dependencies.
    pub async fn apply_update(&self, instance: &str, project: &str, version: &str, progress: &ProgressFn) -> Result<ContentManifest> {
        let instance = self.instance(instance)?;
        let manifest = {
            let _storage = self.storage_lock.read().await;
            let _guard = self.content_lock.lock().await;
            match &self.demo {
                Some(cat) => demo::install(cat, &self.paths, &instance, project, Some(version))?,
                None => content::install(self.http(), &self.paths, &instance, Some(project), Some(version), false, progress).await?,
            }
        };
        self.clean_store().await?;
        Ok(manifest)
    }

    pub async fn import_modpack(&self, path: &std::path::Path, progress: &ProgressFn) -> Result<Instance> {
        let _storage = self.storage_lock.read().await;
        match &self.demo {
            Some(cat) => demo::import_modpack(cat, &self.paths, path, progress),
            None => mrpack::import(self.http(), &self.paths, path, None, false, progress).await,
        }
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
                        let sync = match &self.demo {
                            Some(cat) => demo::sync_catalog(cat, &instance),
                            None => content::sync(self.http(), &instance).await,
                        };
                        if let Err(e) = sync {
                            warnings.push(format!("couldn't match imported files against Modrinth: {e:#}"));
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

    pub async fn install_modpack(&self, project: &str, version: Option<&str>, progress: &ProgressFn) -> Result<Instance> {
        let instance = {
            let _storage = self.storage_lock.read().await;
            match &self.demo {
                Some(cat) => demo::install_modpack(cat, &self.paths, project, version, progress)?,
                None => mrpack::install_from_modrinth(self.http(), &self.paths, project, version, progress).await?,
            }
        };
        // The downloaded .mrpack itself is no longer needed.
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
            None => mrpack::check_update(self.http(), &self.paths, &instance, progress).await,
        }
    }

    pub async fn apply_modpack_update(&self, instance: &str, version: &str, progress: &ProgressFn) -> Result<Instance> {
        let instance = self.instance(instance)?;
        let instance_lock = self.instance_lock(&instance.id);
        let _instance_guard = instance_lock.lock().await;
        if instance::game_is_running(&instance) {
            anyhow::bail!("close `{}` before updating its modpack", instance.config.name);
        }
        let _operation_lock = mrpack::lock_instance_operation(&instance)?;
        mrpack::recover_instance_updates(&instance.dir)?;
        let instance = instance::find(&self.paths, &instance.id)?;
        let updated = {
            let _storage = self.storage_lock.read().await;
            let _guard = self.content_lock.lock().await;
            match &self.demo {
                Some(cat) => demo::apply_modpack_update(cat, &self.paths, &instance, version, progress)?,
                None => mrpack::apply_update(self.http(), &self.paths, &instance, version, progress).await?,
            }
        };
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
        let mr = Modrinth { http: self.http() };
        let Some(instance) = instance.map(|i| self.instance(i)).transpose()? else {
            return mr.project_versions(project, &[], &[]).await;
        };
        let p = mr.project(project).await?;
        let loaders = ContentKind::from_project_type(&p.project_type).map_or(&[][..], |k| k.loaders(&instance.config.loader));
        mr.project_versions(&p.id, loaders, &[&instance.config.minecraft]).await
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

    pub fn total_memory_mb(&self) -> u32 {
        crate::win::total_memory_mb()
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
        if let Some(id) = self.config().msa_client_id
            && !id.trim().is_empty()
        {
            literal_secrets.push(id);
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
            config.minecraft = self.manifest().await?.find(minecraft)?.id.clone();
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
        let backup = instance.dir.join(".pack-update-test");
        let journal = instance.dir.join(".pack-update-test.journal");
        let target = instance.game_dir().join(rel);
        let original = std::fs::read(&target).unwrap();
        let backup_file = backup.join("files").join(rel);
        std::fs::create_dir_all(backup_file.parent().unwrap()).unwrap();
        std::fs::write(&backup_file, &original).unwrap();
        std::fs::write(&target, b"partial replacement").unwrap();
        let journal_json = serde_json::json!({
            "committed": false,
            "files": [[rel, true]],
            "metadata": []
        });
        std::fs::write(&journal, serde_json::to_vec(&journal_json).unwrap()).unwrap();
        (backup, journal, original)
    }

    fn stop_launched(mut launched: Launched) {
        let pid = launched.child.id().to_string();
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid, "/T", "/F"])
            .status();
        let _ = launched.child.kill();
        let _ = launched.child.wait();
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
        use std::os::windows::fs::OpenOptionsExt;
        let locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(instance.game_dir().join(rel))
            .unwrap();

        let err = core
            .apply_modpack_update("kitchen-sink", &update.new_version_id, &silent)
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
            .apply_modpack_update("kitchen-sink", &update.new_version_id, &silent)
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
        use std::os::windows::fs::OpenOptionsExt;
        let locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(instance.game_dir().join(rel))
            .unwrap();

        let result = core
            .launch("kitchen-sink", None, None, Verify::Size, &silent)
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
            .launch("kitchen-sink", None, None, Verify::Size, &silent)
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
                .launch("kitchen-sink", None, None, Verify::Size, &launch_progress)
                .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        let err = core
            .apply_modpack_update("kitchen-sink", &update.new_version_id, &silent)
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
        let pid = launched.child.id().to_string();
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid, "/T", "/F"])
            .status();
        let _ = launched.child.kill();
        let _ = launched.child.wait();
        std::fs::remove_dir_all(root).unwrap();
    }
}
