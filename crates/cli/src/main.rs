use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use ferro_core::Core;
use ferro_core::blocked::{BlockedFile, Watch};
use ferro_core::source::Source;
use ferro_core::content::{ContentKind, ContentManifest};
use ferro_core::core::SearchKind;
use ferro_core::download::{ProgressFn, Verify};
use ferro_core::instance::LoaderKind;
use ferro_core::launcher_import::{ImportCandidate, ImportSource, display_path};

mod ui_control;

#[derive(Parser)]
#[command(name = "ferro", version, about = "A fast, light Minecraft launcher")]
struct Cli {
    /// Data directory (defaults to %APPDATA%\ferro on Windows, ~/Library/Application Support/ferro elsewhere, or FERRO_HOME).
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List Minecraft versions.
    Versions {
        #[arg(long)]
        snapshots: bool,
    },
    /// List loader versions for a Minecraft version.
    Loaders { loader: LoaderArg, minecraft: String },
    /// Create an instance.
    Create {
        name: String,
        /// Minecraft version, `latest` or `snapshot`.
        #[arg(long, default_value = "latest")]
        mc: String,
        #[arg(long, value_enum, default_value_t = LoaderChoice::Vanilla)]
        loader: LoaderChoice,
        /// Loader version; defaults to the newest stable one.
        #[arg(long)]
        loader_version: Option<String>,
    },
    /// List instances.
    List,
    /// Manage accounts.
    Account {
        #[command(subcommand)]
        command: AccountCmd,
    },
    /// Launch an instance by id or name.
    Launch {
        instance: String,
        #[arg(long)]
        account: Option<String>,
        /// Re-hash every file and rebuild the launch plan.
        #[arg(long)]
        verify: bool,
        /// Join this multiplayer server directly (`host` or `host:port`).
        #[arg(long)]
        server: Option<String>,
        /// Return as soon as the game starts instead of waiting for it to exit.
        #[arg(long)]
        detach: bool,
        /// Launch even when blocking pre-launch problems are found.
        #[arg(long)]
        ignore_checks: bool,
    },
    /// Run the pre-launch checks for an instance.
    Check { instance: String },
    /// Search Modrinth or CurseForge.
    Search {
        #[arg(default_value = "")]
        query: String,
        #[arg(long, value_enum, default_value_t = SourceArg::Modrinth)]
        source: SourceArg,
        #[arg(long, value_enum, default_value_t = KindArg::Mod)]
        kind: KindArg,
        /// Only show results compatible with this instance.
        #[arg(long)]
        instance: Option<String>,
    },
    /// List an instance's mods, resource packs and shaders.
    Content { instance: String },
    /// Install a project (slug or id) and its required dependencies into an instance.
    Install {
        instance: String,
        project: String,
        #[arg(long)]
        version: Option<String>,
        /// Where the project comes from. CurseForge also takes a numeric project id.
        #[arg(long, value_enum, default_value_t = SourceArg::Modrinth)]
        source: SourceArg,
        /// Folder to watch for files CurseForge won't let launchers download (default: your Downloads folder).
        #[arg(long)]
        downloads: Option<PathBuf>,
    },
    /// Remove a file from an instance (plus dependencies nothing else needs).
    Remove {
        instance: String,
        file: String,
        #[arg(long, value_enum, default_value_t = ContentArg::Mod)]
        kind: ContentArg,
    },
    /// Enable or disable a file.
    Toggle {
        instance: String,
        file: String,
        #[arg(long, value_enum, default_value_t = ContentArg::Mod)]
        kind: ContentArg,
        #[arg(long)]
        off: bool,
    },
    /// Check for updates; `--apply` installs them.
    Updates {
        instance: String,
        #[arg(long)]
        apply: bool,
        /// Folder to watch for files CurseForge won't let launchers download (default: your Downloads folder).
        #[arg(long)]
        downloads: Option<PathBuf>,
    },
    /// Delete an instance (worlds included) and the files only it used.
    Delete {
        instance: String,
        /// Required: deleting can't be undone.
        #[arg(long)]
        yes: bool,
    },
    /// Remove unused mods, libraries, assets and Java runtimes.
    Clean,
    /// Check for, download and install launcher updates (the install this ferro.exe runs from).
    Update {
        #[command(subcommand)]
        command: UpdateCmd,
    },
    /// List and manage Java runtimes and detected Java installations.
    Java {
        #[command(subcommand)]
        command: JavaCmd,
    },
    /// Write an offline demo data folder (fake instances, content, catalog, logs) for testing.
    Demo {
        /// Folder to create; only an existing demo folder can be replaced.
        #[arg(default_value = ".dev-data/demo")]
        dir: PathBuf,
        /// Replace existing demo data.
        #[arg(long)]
        force: bool,
    },
    /// Show or change an instance's settings.
    Settings {
        instance: String,
        #[arg(long)]
        name: Option<String>,
        /// Group shown on the Instances page; "" clears it.
        #[arg(long)]
        group: Option<String>,
        /// Minecraft version (`latest` works too).
        #[arg(long)]
        mc: Option<String>,
        #[arg(long, value_enum)]
        loader: Option<LoaderChoice>,
        /// Loader version; defaults to the newest stable one.
        #[arg(long)]
        loader_version: Option<String>,
        #[arg(long)]
        memory_max: Option<u32>,
        #[arg(long)]
        memory_min: Option<u32>,
        /// Path to the java executable, or "" for the bundled Mojang runtime.
        #[arg(long)]
        java: Option<String>,
        /// Extra JVM arguments, e.g. "-XX:+UseZGC".
        #[arg(long, allow_hyphen_values = true)]
        jvm_args: Option<String>,
        /// Window size as WIDTHxHEIGHT, or "default".
        #[arg(long)]
        window: Option<String>,
    },
    /// List a Modrinth project's versions (filtered for an instance if given).
    ProjectVersions {
        project: String,
        #[arg(long)]
        instance: Option<String>,
    },
    /// Import instances from other launchers.
    Import {
        #[command(subcommand)]
        command: ImportCmd,
    },
    /// Modpacks (.mrpack).
    Modpack {
        #[command(subcommand)]
        command: ModpackCmd,
    },
    /// Collect redacted diagnostics (preview markdown/JSON, save a zip bundle, or build a GitCafe issue URL).
    Diagnostics {
        /// Instance id or name to include (config, loader, mods, logs, newest crash report).
        #[arg(long)]
        instance: Option<String>,
        /// Write a redacted `.zip` bundle to this path.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Custom issue title (defaults to a suggested title from analysis/context).
        #[arg(long)]
        title: Option<String>,
        /// Short description of what happened.
        #[arg(long, default_value = "")]
        description: String,
        /// Print structured JSON instead of markdown.
        #[arg(long)]
        json: bool,
        /// Print the prefilled GitCafe new-issue URL (bounded for browser URL limits).
        #[arg(long)]
        url: bool,
    },
    /// Drive a running ferro-ui window by widget name (list widgets, click, type, press keys, read state).
    Ui {
        /// The ferro-ui process; optional when only one window is running.
        #[arg(long)]
        pid: Option<u32>,
        #[command(subcommand)]
        command: ui_control::UiCmd,
    },
}

#[derive(Subcommand)]
enum UpdateCmd {
    /// Show the installed version, channel, last check and any staged update.
    Status,
    /// Check the release channel (and download/stage a newer version when this install can update itself).
    Check {
        /// Switch the saved channel first.
        #[arg(long, value_enum)]
        channel: Option<ChannelArg>,
    },
    /// Same as `check`: downloads and stages the newest version for `apply`.
    Download,
    /// Swap the staged version into place, prove the new ferro.exe runs, and remove the old files.
    Apply,
}

#[derive(Clone, Copy, ValueEnum)]
enum ChannelArg {
    Stable,
    Nightly,
}

fn print_update_status(s: &ferro_core::updater::UpdateStatus) {
    let channel = s.channel.map_or("-", |c| c.as_str());
    let last = if s.last_check == 0 { "never".to_string() } else { format!("{} (unix)", s.last_check) };
    println!("installed {}  channel {channel}  last check {last}", s.current);
    let version = s.version.as_deref().unwrap_or("-");
    match s.phase {
        ferro_core::updater::UpdatePhase::UpToDate => println!("up to date"),
        ferro_core::updater::UpdatePhase::Available => println!("{version} is available: {}", s.url.as_deref().unwrap_or("")),
        ferro_core::updater::UpdatePhase::Ready => println!("{version} is downloaded and ready; run `ferro update apply` or restart ferro-ui"),
        ferro_core::updater::UpdatePhase::Error => println!("couldn't check for updates: {}", s.message.as_deref().unwrap_or("")),
        ferro_core::updater::UpdatePhase::Failed => println!("{version} failed to start and was rolled back; it won't be offered again: {}", s.message.as_deref().unwrap_or("")),
        _ => {}
    }
    if let Some(reason) = &s.reason {
        println!("this install can't update itself: {reason}");
    }
}

#[derive(Subcommand)]
enum JavaCmd {
    /// List Mojang runtimes Ferro installed and Java found on this PC.
    List,
    /// Re-verify and re-download a Mojang runtime.
    Repair { component: String },
    /// Remove a Mojang runtime no instance uses.
    Remove { component: String },
}

#[derive(Subcommand)]
enum ImportCmd {
    /// List instances found in the other launchers (plus optional extra instance folders/exports).
    List {
        /// Extra instance folder, instances root, launcher root or exported Prism/MultiMC zip.
        #[arg(long = "path")]
        paths: Vec<PathBuf>,
    },
    /// Import one Prism Launcher instance by name or path.
    Prism {
        target: String,
        /// Copy detected linked folders outside the launcher's folder.
        #[arg(long)]
        include_external_links: bool,
    },
    /// Import one MultiMC instance by name or path.
    Multimc {
        target: String,
        /// Copy detected linked folders outside the launcher's folder.
        #[arg(long)]
        include_external_links: bool,
    },
    /// Import one CurseForge instance by name or path.
    Curseforge {
        target: String,
        /// Copy detected linked folders outside the launcher's folder.
        #[arg(long)]
        include_external_links: bool,
    },
    /// Import one official Minecraft Launcher profile by name or path.
    Official {
        target: String,
        /// Copy detected linked folders outside the launcher's folder.
        #[arg(long)]
        include_external_links: bool,
    },
    /// Import one Modrinth App profile by name or path.
    Modrinth {
        target: String,
        /// Copy detected linked folders outside the launcher's folder.
        #[arg(long)]
        include_external_links: bool,
    },
}

fn import_candidate_lines(c: &ImportCandidate) -> Vec<String> {
    let loader = match &c.loader_version {
        Some(v) => format!("{} {v}", c.loader),
        None => c.loader.clone(),
    };
    let mut lines = vec![format!("{:<18} {:<28} {:<10} {:<18} {:>9}  {}", c.source.label(), c.name, c.minecraft, loader, human(c.size), display_path(&c.path))];
    for link in &c.external_links {
        let mut size = human(link.size);
        if link.size_capped {
            size = format!(">= {size}");
        }
        let status = if link.refused { "refused" } else { "approval needed" };
        lines.push(format!(
            "  external link ({status}): {} -> {} ({size})",
            display_path(Path::new(&link.path)),
            display_path(&link.target)
        ));
    }
    lines
}

fn print_import_candidates(candidates: &[ImportCandidate]) {
    for c in candidates {
        for line in import_candidate_lines(c) {
            println!("{line}");
        }
    }
}

async fn resolve_import(core: &Core, source: ImportSource, target: &str) -> Result<ImportCandidate> {
    let target_path = PathBuf::from(target);
    let extra = if target_path.exists() { vec![target_path.clone()] } else { vec![] };
    let candidates = core.detect_imports(extra).await?;
    let mut matches: Vec<ImportCandidate> = candidates.into_iter().filter(|c| c.source == source).collect();
    if target_path.exists() {
        let target_abs = std::path::absolute(&target_path).unwrap_or(target_path);
        matches.retain(|c| std::path::absolute(&c.path).unwrap_or_else(|_| c.path.clone()) == target_abs);
    } else {
        let needle = target.to_lowercase();
        matches.retain(|c| c.name.to_lowercase() == needle || c.path.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase() == needle));
    }
    match matches.len() {
        0 => anyhow::bail!("no {} instance named or at `{target}`", source.label()),
        1 => Ok(matches.remove(0)),
        _ => anyhow::bail!("`{target}` matches several {} instances; use the exact instance path", source.label()),
    }
}

async fn run_import(core: &Core, source: ImportSource, target: &str, include_external_links: bool) -> Result<()> {
    let mut candidate = resolve_import(core, source, target).await?;
    if include_external_links {
        // Detection happened in resolve_import above, so this approves exactly the links and targets seen in the
        // same run; links added or retargeted afterwards are skipped by the core.
        candidate.approve_detected_external_links();
    }
    let report = core.import_instances(vec![candidate], &progress_bar()).await?;
    eprintln!();
    for imported in &report.imported {
        println!("imported `{}` as `{}` at {}", imported.instance.config.name, imported.instance.id, imported.instance.dir.display());
        for warning in &imported.warnings {
            eprintln!("warning: {warning}");
        }
    }
    for error in &report.errors {
        eprintln!("error importing {}: {}", error.instance, error.message);
    }
    if report.imported.is_empty() {
        anyhow::bail!("nothing was imported");
    }
    Ok(())
}

#[derive(Subcommand)]
enum ModpackCmd {
    /// Install a modpack from Modrinth or CurseForge as a new instance.
    Install {
        project: String,
        #[arg(long)]
        version: Option<String>,
        #[arg(long, value_enum, default_value_t = SourceArg::Modrinth)]
        source: SourceArg,
        /// Folder to watch for files CurseForge won't let launchers download (default: your Downloads folder).
        #[arg(long)]
        downloads: Option<PathBuf>,
    },
    /// Create an instance from a local .mrpack or CurseForge modpack .zip.
    Import {
        file: PathBuf,
        #[arg(long)]
        downloads: Option<PathBuf>,
    },
    /// Export an instance as a .mrpack file.
    Export { instance: String, out: PathBuf },
    /// Check a Modrinth or CurseForge modpack instance for a newer pack version; `--apply` installs it.
    Update {
        instance: String,
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        downloads: Option<PathBuf>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum SourceArg {
    Modrinth,
    Curseforge,
}

impl From<SourceArg> for Source {
    fn from(s: SourceArg) -> Self {
        match s {
            SourceArg::Modrinth => Source::Modrinth,
            SourceArg::Curseforge => Source::Curseforge,
        }
    }
}

/// A project id for `source`: Modrinth slugs and ids pass through; CurseForge slugs and numbers become `cf:<id>`.
async fn project_id(core: &Core, source: SourceArg, project: &str) -> Result<String> {
    match source {
        SourceArg::Modrinth => Ok(project.to_string()),
        SourceArg::Curseforge => Ok(core.resolve_project(Source::Curseforge, project).await?.id),
    }
}

/// Lists files CurseForge won't let launchers download and waits for them in `downloads`. Ctrl+C while waiting
/// cancels (nothing is installed); at any other time it quits as usual.
fn blocked_watch(downloads: Option<PathBuf>) -> Watch {
    use std::sync::atomic::{AtomicBool, Ordering};
    let waiting = Arc::new(AtomicBool::new(false));
    let flag = waiting.clone();
    let mut watch = Watch::new(Arc::new(move |files: &[BlockedFile], folders: &[PathBuf]| {
        let missing: Vec<&BlockedFile> = files.iter().filter(|f| !f.found).collect();
        flag.store(!missing.is_empty(), Ordering::SeqCst);
        if missing.is_empty() {
            eprintln!("\nall manually downloaded files found; continuing");
            return;
        }
        let folders: Vec<String> = folders.iter().map(|f| f.display().to_string()).collect();
        eprintln!("\nCurseForge doesn't allow launchers to download these files. Download each into {}:", folders.join(" or "));
        for f in &missing {
            eprintln!("  {} ({}): {}", f.title, f.file_name, f.page_url);
        }
        eprintln!("waiting... (Ctrl+C cancels; nothing is installed until every file is here)");
    }));
    watch.dirs.extend(downloads);
    let cancel = watch.clone();
    tokio::spawn(async move {
        while tokio::signal::ctrl_c().await.is_ok() {
            if waiting.load(Ordering::SeqCst) {
                cancel.cancel();
            } else {
                std::process::exit(130);
            }
        }
    });
    watch
}

#[derive(Clone, Copy, ValueEnum)]
enum KindArg {
    Mod,
    Resourcepack,
    Shader,
    Modpack,
}

#[derive(Clone, Copy, ValueEnum)]
enum ContentArg {
    Mod,
    Resourcepack,
    Shader,
}

impl From<KindArg> for SearchKind {
    fn from(k: KindArg) -> Self {
        match k {
            KindArg::Mod => SearchKind::Mod,
            KindArg::Resourcepack => SearchKind::Resourcepack,
            KindArg::Shader => SearchKind::Shader,
            KindArg::Modpack => SearchKind::Modpack,
        }
    }
}

impl From<ContentArg> for ContentKind {
    fn from(k: ContentArg) -> Self {
        match k {
            ContentArg::Mod => ContentKind::Mod,
            ContentArg::Resourcepack => ContentKind::Resourcepack,
            ContentArg::Shader => ContentKind::Shader,
        }
    }
}

fn human(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b => format!("{:.1} KB", b as f64 / 1024.0),
    }
}

fn print_content(m: &ContentManifest) {
    for e in &m.entries {
        let flags = format!("{}{}{}", if e.enabled { "" } else { " [disabled]" }, if e.dependency { " [dependency]" } else { "" }, if e.duplicate_disabled { " [conflict]" } else { "" });
        println!("{:<13} {:<32} {:<28} {}{flags}", e.kind.dir(), e.title, e.version_number.as_deref().unwrap_or("-"), e.file_name);
    }
}

#[derive(Subcommand)]
enum AccountCmd {
    /// Sign in with a Microsoft account (browser or device code).
    Login,
    /// Add an offline account for local development (singleplayer only).
    Offline { name: String },
    List,
    /// Make an account the default.
    Use { account: String },
}

#[derive(Clone, Copy, ValueEnum)]
enum LoaderArg {
    Fabric,
    Quilt,
    Neoforge,
    Forge,
}

#[derive(Clone, Copy, ValueEnum)]
enum LoaderChoice {
    Vanilla,
    Fabric,
    Quilt,
    Neoforge,
    Forge,
}

impl From<LoaderArg> for LoaderKind {
    fn from(l: LoaderArg) -> Self {
        match l {
            LoaderArg::Fabric => LoaderKind::Fabric,
            LoaderArg::Quilt => LoaderKind::Quilt,
            LoaderArg::Neoforge => LoaderKind::NeoForge,
            LoaderArg::Forge => LoaderKind::Forge,
        }
    }
}

impl LoaderChoice {
    fn kind(self) -> Option<LoaderKind> {
        match self {
            LoaderChoice::Vanilla => None,
            LoaderChoice::Fabric => Some(LoaderKind::Fabric),
            LoaderChoice::Quilt => Some(LoaderKind::Quilt),
            LoaderChoice::Neoforge => Some(LoaderKind::NeoForge),
            LoaderChoice::Forge => Some(LoaderKind::Forge),
        }
    }
}

fn print_launch_check(check: &ferro_core::preflight::LaunchCheck) {
    if check.problems.is_empty() {
        println!("pre-launch checks: no problems");
        return;
    }
    for p in &check.problems {
        let severity = match p.severity {
            ferro_core::preflight::Severity::Blocking => "blocking",
            ferro_core::preflight::Severity::Warning => "warning",
        };
        println!("{severity}: {} — {}", p.title, p.detail);
    }
}

/// One status line covering every stage that is running in parallel, redrawn at most every 50 ms.
fn progress_bar() -> ProgressFn {
    let state = std::sync::Mutex::new((Vec::<(String, u64, u64)>::new(), std::time::Instant::now()));
    Arc::new(move |stage, done, total| {
        let mut state = state.lock().unwrap();
        match state.0.iter_mut().find(|s| s.0 == stage) {
            Some(s) => (s.1, s.2) = (done, total),
            None => state.0.push((stage.to_string(), done, total)),
        }
        if done != total && state.1.elapsed().as_millis() < 50 {
            return;
        }
        state.1 = std::time::Instant::now();
        let line: Vec<String> = state.0.iter().map(|(s, d, t)| format!("{s} {d}/{t}")).collect();
        eprint!("\r{:<100}", line.join("  |  "));
        let _ = std::io::stderr().flush();
    })
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    // Runs before opening a core, which would create the default data folder.
    if let Cmd::Demo { dir, force } = &cli.command {
        let s = ferro_core::demo::generate(dir, *force)?;
        println!("demo data in {}: {} instances, {} catalog projects, {} accounts", s.root.display(), s.instances, s.projects, s.accounts);
        println!("use it with: --root \"{}\" (CLI) or FERRO_HOME=\"{}\" (UI)", s.root.display(), s.root.display());
        return Ok(());
    }
    // Talks to a running window, not to a data folder.
    if let Cmd::Ui { pid, command } = cli.command {
        return ui_control::run(pid, command);
    }
    let core = Core::new(cli.root)?;
    match cli.command {
        Cmd::Demo { .. } | Cmd::Ui { .. } => unreachable!("handled above"),
        Cmd::Versions { snapshots } => {
            for v in core.versions(snapshots).await? {
                println!("{:<24} {}", v.id, v.kind);
            }
        }
        Cmd::Loaders { loader, minecraft } => {
            for v in core.loader_versions(loader.into(), &minecraft).await? {
                println!("{:<24} {}", v.version, if v.stable { "stable" } else { "" });
            }
        }
        Cmd::Create { name, mc, loader, loader_version } => {
            let i = core.create_instance(&name, &mc, loader.kind(), loader_version).await?;
            let loader = i.config.loader.kind_and_version().map_or("vanilla".to_string(), |(k, v)| format!("{} {v}", k.as_str()));
            println!("created `{}` ({} {loader}) at {}", i.id, i.config.minecraft, i.dir.display());
        }
        Cmd::Update { command } => {
            let core = Arc::new(core);
            match command {
                UpdateCmd::Status => print_update_status(&core.update_startup()),
                UpdateCmd::Check { channel: Some(channel) } => {
                    let channel = match channel {
                        ChannelArg::Stable => ferro_core::self_update::Channel::Stable,
                        ChannelArg::Nightly => ferro_core::self_update::Channel::Nightly,
                    };
                    core.update_config(|c| c.update_channel = Some(channel))?;
                    core.update_startup();
                    print_update_status(&core.check_launcher_update(Arc::new(|_| {})).await?);
                }
                UpdateCmd::Check { channel: None } | UpdateCmd::Download => {
                    core.update_startup();
                    let shown = std::sync::Mutex::new(String::new());
                    let status = core
                        .check_launcher_update(Arc::new(move |s| {
                            if s.phase == ferro_core::updater::UpdatePhase::Downloading && s.total > 0 {
                                let line = format!("downloading {} {}%", s.version.as_deref().unwrap_or(""), s.done * 100 / s.total);
                                let mut shown = shown.lock().expect("progress line");
                                if *shown != line {
                                    eprint!("\r{line}");
                                    *shown = line;
                                }
                            }
                        }))
                        .await?;
                    eprintln!();
                    print_update_status(&status);
                    if status.phase == ferro_core::updater::UpdatePhase::Error {
                        std::process::exit(1);
                    }
                }
                UpdateCmd::Apply => {
                    core.update_startup();
                    let to = tokio::task::spawn_blocking(move || core.apply_update_offline()).await??;
                    println!("updated to {to}");
                }
            }
        }
        Cmd::List => {
            for i in core.instances()? {
                let loader = i.config.loader.kind_and_version().map_or("vanilla".to_string(), |(k, v)| format!("{} {v}", k.as_str()));
                println!("{:<24} {:<24} {:<10} {loader}", i.id, i.config.name, i.config.minecraft);
            }
        }
        Cmd::Account { command } => match command {
            AccountCmd::Login => {
                // Prompts arrive mid-flow: the device code of the configured-application flow, or the
                // first-party sign-in URL (after which the flow waits for the pasted redirect address).
                let (prompt_tx, mut prompt_rx) = tokio::sync::mpsc::unbounded_channel::<ferro_core::auth::LoginPrompt>();
                let login = core.login_microsoft(0, move |prompt| {
                    let _ = prompt_tx.send(prompt.clone());
                });
                tokio::pin!(login);
                // Lines from stdin are pasted sign-in redirects. The reader only starts once the first-party
                // flow asks for a paste, so other sign-in methods never consume stdin; piped input works the
                // same as typing.
                let (line_tx, mut line_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
                let mut stdin_started = false;
                // The result is handled rather than propagated: the stdin reader is a blocking task that can
                // never finish (the pipe stays open), and tokio's shutdown waits on blocking tasks forever —
                // this command must exit explicitly once the sign-in future is done with it.
                let outcome: Result<ferro_core::auth::Account> = loop {
                    tokio::select! {
                        result = &mut login => break result,
                        signal = tokio::signal::ctrl_c() => {
                            if let Err(err) = signal {
                                break Err(err).context("listening for Ctrl+C");
                            }
                            eprintln!("\ncancelling sign-in...");
                            core.cancel_login_wait(0).await;
                            // Wait until both sign-in methods have actually stopped before exiting.
                            break login.await;
                        }
                        prompt = prompt_rx.recv() => {
                            match prompt {
                                Some(ferro_core::auth::LoginPrompt::Device(code)) => {
                                    eprintln!("A browser sign-in page opens automatically. If it doesn't work, open {} and enter code {}", code.verification_uri, code.user_code);
                                }
                                Some(ferro_core::auth::LoginPrompt::Url { url }) => {
                                    eprintln!("Sign in with Microsoft in the browser window that opened (or open this address yourself):");
                                    eprintln!("{url}");
                                    eprintln!();
                                    eprintln!("When the browser finishes, it lands on a blank page. Copy that page's full address and paste it here:");
                                    if !stdin_started {
                                        stdin_started = true;
                                        let line_tx = line_tx.clone();
                                        tokio::task::spawn_blocking(move || {
                                            use std::io::BufRead;
                                            let stdin = std::io::stdin();
                                            for line in stdin.lock().lines() {
                                                let Ok(line) = line else { break };
                                                if line_tx.send(line).is_err() {
                                                    break;
                                                }
                                            }
                                        });
                                    }
                                }
                                None => {}
                            }
                        }
                        line = line_rx.recv() => {
                            if let Some(line) = line {
                                match core.login_paste(0, &line) {
                                    Ok(true) => eprintln!("finishing sign-in..."),
                                    Ok(false) => {}
                                    Err(message) => eprintln!("that didn't work: {message}"),
                                }
                            }
                        }
                    }
                };
                // std::process::exit skips destructors, so stdout must be flushed by hand — everything
                // else the exit skips belongs to the runtime that would otherwise hang on the stdin reader.
                match outcome {
                    Ok(account) => {
                        println!("signed in as {}", account.name);
                        let _ = std::io::stdout().flush();
                        std::process::exit(0);
                    }
                    Err(err) => {
                        eprintln!("error: {err:#}");
                        let _ = std::io::stdout().flush();
                        std::process::exit(1);
                    }
                }
            }
            AccountCmd::Offline { name } => {
                let a = core.add_offline(&name).await?;
                println!("added offline account {} ({})", a.name, a.uuid);
            }
            AccountCmd::List => {
                let store = core.accounts()?;
                for a in &store.accounts {
                    let mark = if store.default.as_deref() == Some(&a.uuid) { "*" } else { " " };
                    let kind = match a.kind {
                        ferro_core::auth::AccountKind::Microsoft { .. } => "microsoft",
                        ferro_core::auth::AccountKind::Offline => "offline",
                    };
                    println!("{mark} {:<20} {} {kind}", a.name, a.uuid);
                }
            }
            AccountCmd::Use { account } => {
                core.set_default_account(&account).await?;
                println!("default account set");
            }
        },
        Cmd::Launch { instance, account, server, verify, detach, ignore_checks } => {
            let verify = if verify { Verify::Strict } else { Verify::Size };
            let mut launched = match core.launch(&instance, account.as_deref(), server.as_deref(), verify, ignore_checks, &progress_bar()).await {
                Ok(launched) => launched,
                Err(err) => {
                    if let Some(check) = err.downcast_ref::<ferro_core::preflight::LaunchCheckError>() {
                        print_launch_check(&check.check);
                        anyhow::bail!("launch cancelled by blocking pre-launch problems (use --ignore-checks to override)");
                    }
                    return Err(err);
                }
            };
            let _ = core.record_play(&instance, None);
            if let Some(check) = launched.check.as_ref().filter(|c| !c.problems.is_empty()) {
                print_launch_check(check);
            }
            let t = launched.timings;
            eprintln!(
                "\nlaunched pid {} ({} path, prepare {} ms, spawn {} ms)",
                launched.child.id(),
                if t.fast_path { "fast" } else { "full" },
                t.prepare_ms,
                t.spawn_ms
            );
            if !detach {
                let started = std::time::Instant::now();
                let status = tokio::task::spawn_blocking(move || launched.child.wait()).await??;
                let _ = core.record_play(&instance, Some(started.elapsed().as_secs()));
                eprintln!("game exited: {status}");
            }
        }
        Cmd::Check { instance } => {
            let check = core.launch_check(&instance).await?;
            print_launch_check(&check);
            if check.has_blocking() {
                anyhow::bail!("blocking pre-launch problems found");
            }
        }
        Cmd::Search { query, source, kind, instance } => {
            let r = core.search(source.into(), &query, kind.into(), instance.as_deref(), 0).await?;
            for h in r.hits {
                println!("{:<14} {:<28} {:<36} {:>10} downloads  by {}", h.project_id, h.slug, h.title, h.downloads, h.author);
            }
            eprintln!("{} results", r.total_hits);
        }
        Cmd::Content { instance } => print_content(&core.content(&instance).await?),
        Cmd::Install { instance, project, version, source, downloads } => {
            let project = project_id(&core, source, &project).await?;
            let m = core.install_content(&instance, &project, version.as_deref(), &blocked_watch(downloads), &progress_bar()).await?;
            eprintln!();
            print_content(&m);
        }
        Cmd::Remove { instance, file, kind } => print_content(&core.remove_content(&instance, kind.into(), &file).await?),
        Cmd::Toggle { instance, file, kind, off } => print_content(&core.set_content_enabled(&instance, kind.into(), &file, !off).await?),
        Cmd::Updates { instance, apply, downloads } => {
            let check = core.check_updates(&instance).await?;
            for warning in &check.warnings {
                eprintln!("warning: {warning}");
            }
            let updates = check.updates;
            for u in &updates {
                println!("{:<32} {} -> {}", u.title, u.current.as_deref().unwrap_or("?"), u.new_version_number);
            }
            eprintln!("{} update(s)", updates.len());
            if apply && !updates.is_empty() {
                let report = core.apply_updates(&instance, &blocked_watch(downloads), &progress_bar()).await?;
                for skipped in &report.skipped {
                    eprintln!("\nskipped {}: {}", skipped.title, skipped.reason);
                }
                for warning in &report.warnings {
                    eprintln!("\nwarning: {warning}");
                }
                print_content(&report.manifest);
            }
        }
        Cmd::Delete { instance, yes } => {
            if !yes {
                anyhow::bail!("this deletes `{instance}` and its worlds; pass --yes to confirm");
            }
            let freed = core.delete_instance(&instance).await?;
            println!("deleted `{instance}`; freed {} from the store", human(freed.bytes));
        }
        Cmd::Settings { instance, name, group, mc, loader, loader_version, memory_max, memory_min, java, jvm_args, window } => {
            let (window_width, window_height) = match window.as_deref() {
                None => (None, None),
                Some("default") => (Some(0), Some(0)),
                Some(w) => {
                    let (a, b) = w.split_once('x').context("window size must look like 1280x720")?;
                    (Some(a.trim().parse()?), Some(b.trim().parse()?))
                }
            };
            let loader = match (loader, loader_version) {
                (None, None) => None,
                (kind, version) => Some(ferro_core::settings::LoaderChoice {
                    kind: kind.map_or_else(|| core.instance_config(&instance).ok().and_then(|c| c.loader.kind_and_version().map(|(k, _)| k)), LoaderChoice::kind),
                    version,
                }),
            };
            let changes = ferro_core::settings::InstanceChanges {
                name,
                group,
                minecraft: mc,
                loader,
                memory_min_mb: memory_min,
                memory_max_mb: memory_max,
                java_path: java,
                jvm_args,
                window_width,
                window_height,
            };
            let config = core.update_instance(&instance, changes).await?;
            println!("{}", toml::to_string_pretty(&config)?);
        }
        Cmd::Clean => {
            let freed = core.clean_all().await?;
            println!("removed {} files, freed {}", freed.files, human(freed.bytes));
        }
        Cmd::Java { command } => match command {
            JavaCmd::List => {
                let java = core.java_overview().await?;
                println!("Mojang runtimes:");
                for r in &java.runtimes {
                    let version = if r.version.is_empty() { "unknown version".to_string() } else { format!("Java {}", r.version) };
                    let used = if r.used_by.is_empty() { "unused".into() } else { format!("used by {}", r.used_by.join(", ")) };
                    println!("{:<24} {:<18} {:>9}  {used}", r.component, version, human(r.size_bytes));
                }
                println!("\nJava on this PC:");
                for j in &java.installs {
                    let version = if j.version.is_empty() { "unknown version".to_string() } else { format!("Java {}", j.version) };
                    println!("{:<28} {:<24} {:<28} {}", j.vendor, version, j.source, j.path.display());
                }
            }
            JavaCmd::Repair { component } => {
                core.repair_java_runtime(&component, &progress_bar()).await?;
                eprintln!("\nrepaired {component}");
            }
            JavaCmd::Remove { component } => {
                let freed = core.remove_java_runtime(&component).await?;
                println!("removed {component}: {} files, freed {}", freed.files, human(freed.bytes));
            }
        },
        Cmd::ProjectVersions { project, instance } => {
            for v in core.project_versions(&project, instance.as_deref()).await? {
                println!("{:<10} {:<36} {:<8} {} [{}]", v.id, v.version_number, v.version_type, v.game_versions.join(","), v.loaders.join(","));
            }
        }
        Cmd::Import { command } => match command {
            ImportCmd::List { paths } => {
                let candidates = core.detect_imports(paths).await?;
                print_import_candidates(&candidates);
                eprintln!("{} importable instance(s)", candidates.len());
            }
            ImportCmd::Prism { ref target, include_external_links } => run_import(&core, ImportSource::Prism, target, include_external_links).await?,
            ImportCmd::Multimc { ref target, include_external_links } => run_import(&core, ImportSource::Multimc, target, include_external_links).await?,
            ImportCmd::Curseforge { ref target, include_external_links } => run_import(&core, ImportSource::Curseforge, target, include_external_links).await?,
            ImportCmd::Official { ref target, include_external_links } => run_import(&core, ImportSource::Official, target, include_external_links).await?,
            ImportCmd::Modrinth { ref target, include_external_links } => run_import(&core, ImportSource::Modrinth, target, include_external_links).await?,
        },
        Cmd::Modpack { command } => match command {
            ModpackCmd::Install { project, version, source, downloads } => {
                let project = project_id(&core, source, &project).await?;
                let i = core.install_modpack(&project, version.as_deref(), &blocked_watch(downloads), &progress_bar()).await?;
                eprintln!("
created `{}` at {}", i.id, i.dir.display());
            }
            ModpackCmd::Import { file, downloads } => {
                let i = core.import_modpack(&file, &blocked_watch(downloads), &progress_bar()).await?;
                eprintln!("
created `{}` at {}", i.id, i.dir.display());
            }
            ModpackCmd::Export { instance, out } => {
                core.export_modpack(&instance, &out, Default::default()).await?;
                eprintln!("wrote {}", out.display());
            }
            ModpackCmd::Update { instance, apply, downloads } => {
                let silent: ProgressFn = Arc::new(|_, _, _| {});
                match core.check_modpack_update(&instance, &silent).await? {
                    Some(u) => {
                        println!("{} {} -> {} ({} file change(s))", u.title, u.current_version, u.new_version_number, u.changes.len());
                        if apply {
                            let i = core.apply_modpack_update(&instance, &u.new_version_id, &blocked_watch(downloads), &progress_bar()).await?;
                            eprintln!("updated `{}` to {}", i.id, u.new_version_number);
                        }
                    }
                    None => println!("modpack is up to date"),
                }
            }
        },
        Cmd::Diagnostics { instance, out, title, description, json, url } => {
            let report = core.collect_diagnostics(instance.as_deref(), &[]).await?;
            let effective_title = title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| ferro_core::diagnostics::suggested_title(&report));
            if let Some(path) = out {
                let bytes = ferro_core::diagnostics::write_bundle_zip(&report, &effective_title, &description, &path)?;
                eprintln!("wrote {} ({})", path.display(), human(bytes));
            }
            if json {
                println!("{}", ferro_core::diagnostics::summary_json(&report)?);
            } else if url {
                let issue = ferro_core::diagnostics::build_issue_url(&effective_title, &description, &report);
                println!("{}", issue.url);
                if issue.truncated {
                    eprintln!("note: report exceeded URL length limit; short summary used (save with --out and attach the zip)");
                }
            } else {
                let body = ferro_core::diagnostics::render_issue_markdown(&report, &description);
                println!("# {effective_title}\n\n{body}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferro_core::launcher_import::ImportExternalLink;

    fn import_candidate(path: &str) -> ImportCandidate {
        ImportCandidate {
            source: ImportSource::Prism,
            path: PathBuf::from(path),
            source_root: None,
            profile: None,
            name: "Modded".into(),
            minecraft: "1.20.1".into(),
            loader: "fabric".into(),
            loader_version: Some("0.16.9".into()),
            size: 0,
            warnings: Vec::new(),
            external_links: Vec::new(),
            external_links_detected: true,
            approved_external_links: Vec::new(),
            include_external_links: false,
            error: None,
        }
    }

    // Windows-domain display: separator normalization and verbatim-prefix stripping only apply on Windows,
    // where `\` is a separator. On unix these spellings are literal file names and must display unchanged.
    #[cfg(windows)]
    #[test]
    fn import_list_normalises_windows_separators_and_lists_external_links() {
        let mut candidate = import_candidate(r"C:\launchers\prism/instances/Modded");
        candidate.external_links = vec![
            ImportExternalLink {
                path: "saves/shared".into(),
                target: PathBuf::from(r"\\?\C:\shared/saves"),
                size: 2048,
                size_capped: true,
                refused: false,
            },
            ImportExternalLink {
                path: "drive".into(),
                target: PathBuf::from(r"C:/"),
                size: 0,
                size_capped: false,
                refused: true,
            },
        ];

        let lines = import_candidate_lines(&candidate);
        assert!(lines[0].ends_with(r"C:\launchers\prism\instances\Modded"), "{}", lines[0]);
        assert!(!lines[0].contains("prism/instances"), "{}", lines[0]);
        assert_eq!(lines[1], r"  external link (approval needed): saves\shared -> C:\shared\saves (>= 2.0 KB)");
        assert_eq!(lines[2], r"  external link (refused): drive -> C:\ (0.0 KB)");
    }

    #[cfg(unix)]
    #[test]
    fn import_list_displays_unix_paths_unmodified() {
        let mut candidate = import_candidate("/Users/someone/Library/Application Support/PrismLauncher/instances/Modded");
        candidate.external_links = vec![ImportExternalLink {
            path: "saves/shared".into(),
            target: PathBuf::from("/Volumes/Data/shared/saves"),
            size: 2048,
            size_capped: true,
            refused: false,
        }];

        let lines = import_candidate_lines(&candidate);
        assert!(lines[0].ends_with("/Users/someone/Library/Application Support/PrismLauncher/instances/Modded"), "{}", lines[0]);
        assert_eq!(lines[1], "  external link (approval needed): saves/shared -> /Volumes/Data/shared/saves (>= 2.0 KB)");
    }
}
