//! Pre-launch checks: problems a launcher can know about before the game crashes or runs badly.
//!
//! `evaluate` is deliberately pure: the gatherer in `Core::launch_check` reads instance files, Java `release`
//! files and Windows counters once, and every decision is tested here without touching the filesystem.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::Serialize;

use crate::content::{ContentEntry, ContentKind};
use crate::instance::{Loader, LoaderKind};

/// Free space below which downloading or expanding game files is likely to fail soon.
pub const LOW_DISK_SPACE_BYTES: u64 = 1024 * 1024 * 1024;
/// A heavily modded instance with less heap than this usually spends its time garbage-collecting or crashes.
pub const LOW_MODDED_MEMORY_MB: u32 = 2048;
/// What "heavily modded" means for the memory check.
pub const MANY_MODS: usize = 20;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Blocking,
    Warning,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum CheckId {
    JavaMissing,
    JavaTooOld,
    MemoryMinAboveMax,
    MemoryAboveRam,
    MemoryHighShare,
    MemoryLowForMods,
    MissingModDependency,
    ModLoaderMismatch,
    LowDiskSpace,
    /// The version itself cannot start on this host (macOS arm64: pre-arm64-natives Minecraft).
    UnsupportedVersion,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PreflightAction {
    /// Install a missing required mod (the id is a Modrinth slug/id where one is known).
    InstallProject { project_id: String, name: String },
    /// The fix is in the instance settings (usually memory).
    OpenSettings,
    /// Choose another Java executable in the instance settings.
    PickJava,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Problem {
    pub id: CheckId,
    pub severity: Severity,
    pub title: String,
    pub detail: String,
    pub action: Option<PreflightAction>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JavaSource {
    /// The exact `java.exe`/`javaw.exe` launch will spawn. `present` means that exact file exists.
    Custom { path: PathBuf, present: bool },
    /// The Mojang runtime the Minecraft version asks for. A missing one is fine: launch downloads it.
    Managed { component: String, installed: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JavaFacts {
    pub source: JavaSource,
    /// Parsed from the installation's `release` file; `None` when it couldn't be read.
    pub major: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModFacts {
    pub title: String,
    pub project_id: Option<String>,
    pub enabled: bool,
    /// Loaders recorded for the installed version. Empty means unknown (old manifests and local files).
    pub loaders: Vec<String>,
    pub requires: Vec<String>,
    /// What the jar itself declares; read only when a requirement isn't met by project id (see `needs_jar_facts`).
    pub jar: Option<JarFacts>,
}

/// Mod ids from a jar's own metadata. Project ids differ between Modrinth and CurseForge, mod ids don't.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JarFacts {
    /// The jar's mod ids, `provides` aliases and bundled mods.
    pub available: BTreeSet<String>,
    /// Mod ids the jar needs; `None` when it declares no dependency section (nothing can be concluded).
    pub requires: Option<BTreeSet<String>>,
}

impl From<crate::mod_ids::JarMods> for JarFacts {
    fn from(m: crate::mod_ids::JarMods) -> Self {
        Self { available: m.available().cloned().collect(), requires: m.requires }
    }
}

impl ModFacts {
    pub fn from_entry(entry: &ContentEntry) -> Option<Self> {
        (entry.kind == ContentKind::Mod).then(|| Self {
            title: entry.title.clone(),
            project_id: entry.project_id.clone(),
            enabled: entry.enabled,
            loaders: entry.loaders.clone(),
            requires: entry.requires.clone(),
            jar: None,
        })
    }
}

/// True when some enabled mod requires a project id that no enabled mod has. Only then are jars read, because a
/// dependency recorded by one source (`cf:306612`) can be installed from the other (Modrinth's Fabric API).
pub fn needs_jar_facts(mods: &[ModFacts], instance_loader: &Loader) -> bool {
    let present: std::collections::HashSet<&str> = mods.iter().filter(|m| m.enabled).filter_map(|m| m.project_id.as_deref()).collect();
    mods.iter().filter(|m| m.enabled).flat_map(|m| &m.requires).any(|r| !dependency_satisfied(instance_loader, r, &present))
}

/// A requirement the project ids don't satisfy still counts as met when the requiring jar names its dependencies and
/// every one of them is provided by an enabled mod's jar.
fn satisfied_by_jars(m: &ModFacts, available: &BTreeSet<&str>) -> bool {
    m.jar.as_ref().and_then(|j| j.requires.as_ref()).is_some_and(|needed| needed.iter().all(|id| available.contains(id.as_str())))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchFacts {
    /// Java major this Minecraft version needs; `None` when no valid plan or cached metadata can tell us offline.
    pub required_java_major: Option<u32>,
    pub java: JavaFacts,
    pub memory_min_mb: u32,
    pub memory_max_mb: u32,
    /// Physical RAM reported by Windows; `None` means memory comparisons are unknown and skipped.
    pub total_memory_mb: Option<u32>,
    pub instance_loader: Loader,
    pub minecraft: String,
    pub mods: Vec<ModFacts>,
    /// Free bytes available to this user on the data-root volume; `None` when Windows couldn't tell us.
    pub free_disk_bytes: Option<u64>,
    /// Display names known offline for project ids (installed entries and the demo catalog).
    pub project_names: BTreeMap<String, String>,
    /// `Some` when cached metadata proves the version cannot start on this host at all — unknown metadata
    /// means `None`, which skips the check like every other unknown fact (launch itself still refuses).
    pub version_refusal: Option<crate::version_support::VersionRefusal>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LaunchCheck {
    pub problems: Vec<Problem>,
}

impl LaunchCheck {
    pub fn has_blocking(&self) -> bool {
        self.problems.iter().any(|p| p.severity == Severity::Blocking)
    }

    pub fn blocking_lines(&self) -> Vec<String> {
        self.problems
            .iter()
            .filter(|p| p.severity == Severity::Blocking)
            .map(|p| format!("{} — {}", p.title, p.detail))
            .collect()
    }
}

/// The launch refused to start because preflight found blocking problems. Keeping the whole check in the error lets
/// callers print or present the problems without gathering every fact a second time.
#[derive(Debug, Clone)]
pub struct LaunchCheckError {
    pub instance_id: String,
    pub instance_name: String,
    pub check: LaunchCheck,
}

impl std::fmt::Display for LaunchCheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "pre-launch checks failed for `{}`:\n- {}", self.instance_name, self.check.blocking_lines().join("\n- "))
    }
}

impl std::error::Error for LaunchCheckError {}

/// A dependency project that can stand in for another one. Keep this table tiny and explicit: substitutions are
/// ecosystem facts, not a general aliasing mechanism. Modrinth ids: Fabric API is `P7dR8mSH`; Quilted Fabric
/// API/QSL is `qvIfYCYJ` and implements the Fabric API surface when the instance runs Quilt.
struct DependencySubstitution {
    loader: LoaderKind,
    required_project: &'static str,
    substitute_project: &'static str,
}

const DEPENDENCY_SUBSTITUTIONS: &[DependencySubstitution] = &[DependencySubstitution {
    loader: LoaderKind::Quilt,
    required_project: "P7dR8mSH",
    substitute_project: "qvIfYCYJ",
}];

fn dependency_satisfied(instance_loader: &Loader, required: &str, present: &std::collections::HashSet<&str>) -> bool {
    if present.contains(required) {
        return true;
    }
    let Some((kind, _)) = instance_loader.kind_and_version() else { return false };
    DEPENDENCY_SUBSTITUTIONS
        .iter()
        .any(|s| s.loader == kind && s.required_project == required && present.contains(s.substitute_project))
}

fn loader_compatible(instance_loader: &Loader, loaders: &[String], minecraft: &str) -> bool {
    if loaders.is_empty() {
        return true;
    }
    let has = |wanted: &str| loaders.iter().any(|l| l == wanted);
    match instance_loader {
        Loader::Vanilla => false,
        Loader::Fabric { .. } => has("fabric"),
        // Quilt runs most Fabric mods, matching the install/search compatibility rules.
        Loader::Quilt { .. } => has("quilt") || has("fabric"),
        // NeoForge kept Forge binary compatibility for the 1.20.1 line only; later versions require NeoForge files.
        Loader::NeoForge { .. } => has("neoforge") || (minecraft == "1.20.1" && has("forge")),
        Loader::Forge { .. } => has("forge"),
    }
}

fn loader_name(instance_loader: &Loader) -> &'static str {
    match instance_loader {
        Loader::Vanilla => "Vanilla",
        Loader::Fabric { .. } => "Fabric",
        Loader::Quilt { .. } => "Quilt",
        Loader::NeoForge { .. } => "NeoForge",
        Loader::Forge { .. } => "Forge",
    }
}

/// Evaluates every check once. Blocking means the game is very unlikely to start; warnings never block.
pub fn evaluate(facts: &LaunchFacts) -> LaunchCheck {
    let mut problems = Vec::new();

    // Host incompatibility comes first: every other check is pointless when the game can never start.
    if let Some(refusal) = &facts.version_refusal {
        problems.push(Problem {
            id: CheckId::UnsupportedVersion,
            severity: Severity::Blocking,
            title: refusal.title.clone(),
            detail: refusal.detail.clone(),
            action: None,
        });
    }

    match &facts.java.source {
        JavaSource::Custom { path, present } => {
            if !present {
                problems.push(Problem {
                    id: CheckId::JavaMissing,
                    severity: Severity::Blocking,
                    title: "The selected Java isn't there".into(),
                    detail: format!("{} is not an existing java.exe or javaw.exe file.", path.display()),
                    action: Some(PreflightAction::PickJava),
                });
            } else if let (Some(major), Some(required)) = (facts.java.major, facts.required_java_major)
                && major < required
            {
                problems.push(Problem {
                    id: CheckId::JavaTooOld,
                    severity: Severity::Blocking,
                    title: format!("Java {major} is too old"),
                    detail: format!("This Minecraft version needs Java {required} or newer."),
                    action: Some(PreflightAction::PickJava),
                });
            }
        }
        JavaSource::Managed { component, installed } => {
            if *installed
                && let (Some(major), Some(required)) = (facts.java.major, facts.required_java_major)
                && major < required
            {
                problems.push(Problem {
                    id: CheckId::JavaTooOld,
                    severity: Severity::Blocking,
                    title: format!("The {component} runtime is too old"),
                    detail: format!(
                        "This Minecraft version needs Java {required}, but the installed runtime reports Java {major}. Repair the runtime or pick another Java."
                    ),
                    action: Some(PreflightAction::PickJava),
                });
            }
        }
    }

    if facts.memory_min_mb > facts.memory_max_mb {
        problems.push(Problem {
            id: CheckId::MemoryMinAboveMax,
            severity: Severity::Blocking,
            title: "Minimum memory is above maximum memory".into(),
            detail: format!("The instance asks for at least {} MB but at most {} MB.", facts.memory_min_mb, facts.memory_max_mb),
            action: Some(PreflightAction::OpenSettings),
        });
    }
    if let Some(total_memory_mb) = facts.total_memory_mb {
        if facts.memory_max_mb > total_memory_mb {
            problems.push(Problem {
                id: CheckId::MemoryAboveRam,
                // -Xmx is a cap rather than a reservation: paging may make the game slow, but it can still start.
                severity: Severity::Warning,
                title: "The game is allowed more memory than this PC has".into(),
                detail: format!("Maximum memory is {} MB, but this PC reports {} MB of physical RAM.", facts.memory_max_mb, total_memory_mb),
                action: Some(PreflightAction::OpenSettings),
            });
        } else if u64::from(facts.memory_max_mb) * 4 > u64::from(total_memory_mb) * 3 {
            problems.push(Problem {
                id: CheckId::MemoryHighShare,
                severity: Severity::Warning,
                title: "The game can use most of this PC's memory".into(),
                detail: format!(
                    "Maximum memory is {} MB, over three quarters of the {} MB installed. Windows and other apps may become slow.",
                    facts.memory_max_mb, total_memory_mb
                ),
                action: Some(PreflightAction::OpenSettings),
            });
        }
    }

    let enabled_mods: Vec<&ModFacts> = facts.mods.iter().filter(|m| m.enabled).collect();
    if enabled_mods.len() >= MANY_MODS && facts.memory_max_mb < LOW_MODDED_MEMORY_MB {
        problems.push(Problem {
            id: CheckId::MemoryLowForMods,
            severity: Severity::Warning,
            title: "Very little memory for this many mods".into(),
            detail: format!(
                "{} enabled mods share only {} MB of heap. Less than {} MB with {} or more mods often means stutter or an out-of-memory crash.",
                enabled_mods.len(), facts.memory_max_mb, LOW_MODDED_MEMORY_MB, MANY_MODS
            ),
            action: Some(PreflightAction::OpenSettings),
        });
    }

    let present: std::collections::HashSet<&str> = enabled_mods.iter().filter_map(|m| m.project_id.as_deref()).collect();
    let available_mod_ids: BTreeSet<&str> =
        enabled_mods.iter().filter_map(|m| m.jar.as_ref()).flat_map(|j| j.available.iter().map(String::as_str)).collect();
    let mut names: std::collections::HashMap<&str, &str> = facts.project_names.iter().map(|(id, name)| (id.as_str(), name.as_str())).collect();
    for m in &facts.mods {
        if let Some(id) = m.project_id.as_deref() {
            names.insert(id, m.title.as_str());
        }
    }
    let mut missing: BTreeMap<&str, Vec<&ModFacts>> = BTreeMap::new();
    for m in &enabled_mods {
        if satisfied_by_jars(m, &available_mod_ids) {
            continue;
        }
        for required in m.requires.iter().filter(|r| !dependency_satisfied(&facts.instance_loader, r, &present)) {
            missing.entry(required.as_str()).or_default().push(m);
        }
    }
    for (required, needed_by) in missing {
        let first = needed_by.first().map(|m| m.title.as_str()).unwrap_or("A mod");
        let detail = if needed_by.len() == 1 {
            format!("{first} requires it, but it isn't installed and enabled.")
        } else {
            format!("{first} and {} other mods require it, but it isn't installed and enabled.", needed_by.len() - 1)
        };
        let display = names.get(required).copied().unwrap_or(required);
        problems.push(Problem {
            id: CheckId::MissingModDependency,
            severity: Severity::Blocking,
            title: format!("Missing required mod: {display}"),
            detail,
            action: Some(PreflightAction::InstallProject { project_id: required.to_string(), name: display.to_string() }),
        });
    }

    let instance_loader = loader_name(&facts.instance_loader);
    for m in enabled_mods.iter().filter(|m| !loader_compatible(&facts.instance_loader, &m.loaders, &facts.minecraft)) {
        problems.push(Problem {
            id: CheckId::ModLoaderMismatch,
            severity: Severity::Warning,
            title: format!("{} isn't for {instance_loader}", m.title),
            detail: format!("The installed version is marked for {}.", m.loaders.join(", ")),
            action: None,
        });
    }

    if facts.free_disk_bytes.is_some_and(|free| free < LOW_DISK_SPACE_BYTES) {
        problems.push(Problem {
            id: CheckId::LowDiskSpace,
            severity: Severity::Warning,
            title: "Very little disk space is free".into(),
            detail: format!(
                "The launcher's data drive has under {} GB free; game files, logs and screenshots may fail to write.",
                LOW_DISK_SPACE_BYTES / (1024 * 1024 * 1024)
            ),
            action: None,
        });
    }

    LaunchCheck { problems }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> LaunchFacts {
        LaunchFacts {
            required_java_major: Some(21),
            java: JavaFacts { source: JavaSource::Custom { path: PathBuf::from(r"C:\java\21\bin\javaw.exe"), present: true }, major: Some(21) },
            memory_min_mb: 512,
            memory_max_mb: 4096,
            total_memory_mb: Some(16_384),
            instance_loader: Loader::Fabric { version: "0.20.1".into() },
            minecraft: "1.20.5".into(),
            mods: vec![],
            free_disk_bytes: Some(8 * 1024 * 1024 * 1024),
            project_names: BTreeMap::new(),
            version_refusal: None,
        }
    }

    fn problem(facts: &LaunchFacts, id: CheckId) -> Option<Problem> {
        evaluate(facts).problems.into_iter().find(|p| p.id == id)
    }

    fn mods(count: usize, enabled: bool) -> Vec<ModFacts> {
        (0..count)
            .map(|i| ModFacts {
                title: format!("Mod {i}"),
                project_id: Some(format!("mod-{i}")),
                enabled,
                loaders: vec!["fabric".into()],
                requires: vec![],
                jar: None,
            })
            .collect()
    }

    #[test]
    fn healthy_facts_have_no_problems() {
        assert!(evaluate(&facts()).problems.is_empty());
    }

    #[test]
    fn missing_or_invalid_custom_java_blocks() {
        let mut f = facts();
        f.java.source = JavaSource::Custom { path: PathBuf::from(r"C:\missing\javaw.exe"), present: false };
        let p = problem(&f, CheckId::JavaMissing).unwrap();
        assert_eq!(p.severity, Severity::Blocking);
        assert_eq!(p.action, Some(PreflightAction::PickJava));
    }

    #[test]
    fn java_major_boundary_is_exact() {
        let mut f = facts();
        for (major, blocking) in [(20, true), (21, false), (22, false)] {
            f.java.major = Some(major);
            assert_eq!(problem(&f, CheckId::JavaTooOld).is_some(), blocking, "Java {major}");
        }
        let p = problem(&{
            let mut old = facts();
            old.java.major = Some(17);
            old
        }, CheckId::JavaTooOld)
        .unwrap();
        assert_eq!(p.severity, Severity::Blocking);
    }

    #[test]
    fn unknown_java_facts_skip_the_version_check() {
        let mut f = facts();
        f.java.major = None;
        assert!(evaluate(&f).problems.iter().all(|p| p.id != CheckId::JavaTooOld));

        f.java.major = Some(8);
        f.required_java_major = None;
        assert!(evaluate(&f).problems.iter().all(|p| p.id != CheckId::JavaTooOld));
    }

    #[test]
    fn managed_runtime_checks_only_an_installed_runtime() {
        let mut f = facts();
        f.java = JavaFacts { source: JavaSource::Managed { component: "java-runtime-delta".into(), installed: true }, major: Some(17) };
        assert_eq!(problem(&f, CheckId::JavaTooOld).unwrap().severity, Severity::Blocking);
        f.java = JavaFacts { source: JavaSource::Managed { component: "java-runtime-delta".into(), installed: false }, major: None };
        assert!(problem(&f, CheckId::JavaTooOld).is_none(), "a missing managed runtime is downloaded during launch");
    }

    #[test]
    fn memory_min_above_max_boundary_is_exact() {
        let mut f = facts();
        f.memory_min_mb = 4096;
        f.memory_max_mb = 4096;
        assert!(problem(&f, CheckId::MemoryMinAboveMax).is_none());
        f.memory_min_mb = 4097;
        assert_eq!(problem(&f, CheckId::MemoryMinAboveMax).unwrap().severity, Severity::Blocking);
    }

    #[test]
    fn memory_physical_ram_boundary_is_exact() {
        let mut f = facts();
        f.total_memory_mb = Some(8192);
        f.memory_max_mb = 8192;
        assert!(problem(&f, CheckId::MemoryAboveRam).is_none());
        f.memory_max_mb = 8193;
        assert_eq!(problem(&f, CheckId::MemoryAboveRam).unwrap().severity, Severity::Warning);
    }

    #[test]
    fn memory_high_share_boundary_is_exact() {
        let mut f = facts();
        f.total_memory_mb = Some(8192);
        f.memory_max_mb = 6144; // exactly 75%, still fine
        assert!(problem(&f, CheckId::MemoryHighShare).is_none());
        f.memory_max_mb = 6145;
        assert_eq!(problem(&f, CheckId::MemoryHighShare).unwrap().severity, Severity::Warning);
    }

    #[test]
    fn low_memory_warning_needs_many_enabled_mods() {
        let mut f = facts();
        f.memory_max_mb = LOW_MODDED_MEMORY_MB - 1;
        f.mods = mods(MANY_MODS - 1, true);
        assert!(problem(&f, CheckId::MemoryLowForMods).is_none());
        f.mods = mods(MANY_MODS, true);
        assert_eq!(problem(&f, CheckId::MemoryLowForMods).unwrap().severity, Severity::Warning);
        f.mods = mods(MANY_MODS, false);
        assert!(problem(&f, CheckId::MemoryLowForMods).is_none(), "disabled mods don't count");
        f.memory_max_mb = LOW_MODDED_MEMORY_MB;
        f.mods = mods(MANY_MODS, true);
        assert!(problem(&f, CheckId::MemoryLowForMods).is_none());
    }

    #[test]
    fn missing_dependencies_block_and_disabled_entries_do_not_count() {
        let mut f = facts();
        f.mods = vec![
            ModFacts { title: "Dependent".into(), project_id: Some("dependent".into()), enabled: true, loaders: vec!["fabric".into()], requires: vec!["library".into()], jar: None },
            ModFacts { title: "Library".into(), project_id: Some("library".into()), enabled: false, loaders: vec!["fabric".into()], requires: vec![], jar: None },
        ];
        let p = problem(&f, CheckId::MissingModDependency).unwrap();
        assert_eq!(p.severity, Severity::Blocking);
        assert!(p.detail.contains("Dependent requires it"), "{}", p.detail);
        assert_eq!(p.action, Some(PreflightAction::InstallProject { project_id: "library".into(), name: "Library".into() }));

        f.mods[1].enabled = true;
        assert!(problem(&f, CheckId::MissingModDependency).is_none());
    }

    #[test]
    fn missing_dependencies_are_grouped_by_required_project() {
        let mut f = facts();
        for title in ["One", "Two"] {
            f.mods.push(ModFacts { title: title.into(), project_id: Some(title.to_lowercase()), enabled: true, loaders: vec!["fabric".into()], requires: vec!["library".into()], jar: None });
        }
        let check = evaluate(&f);
        let matches: Vec<_> = check.problems.iter().filter(|p| p.id == CheckId::MissingModDependency).collect();
        assert_eq!(matches.len(), 1);
        assert!(matches[0].detail.contains("and 1 other mod"), "{}", matches[0].detail);
    }


    #[test]
    fn a_dependency_installed_from_the_other_source_is_found_by_mod_id() {
        let jar = |available: &[&str], requires: Option<&[&str]>| {
            Some(JarFacts {
                available: available.iter().map(|s| s.to_string()).collect(),
                requires: requires.map(|r| r.iter().map(|s| s.to_string()).collect()),
            })
        };
        let mut f = facts();
        // A CurseForge mod records CurseForge's Fabric API project; Fabric API came from Modrinth.
        f.mods = vec![
            ModFacts { title: "CF Mod".into(), project_id: Some("cf:1".into()), enabled: true, loaders: vec!["fabric".into()], requires: vec!["cf:306612".into()], jar: None },
            ModFacts { title: "Fabric API".into(), project_id: Some("P7dR8mSH".into()), enabled: true, loaders: vec!["fabric".into()], requires: vec![], jar: None },
        ];
        assert!(needs_jar_facts(&f.mods, &f.instance_loader));
        assert!(problem(&f, CheckId::MissingModDependency).is_some(), "without jar facts only project ids count");

        f.mods[0].jar = jar(&["cf_mod"], Some(&["fabric-api"]));
        f.mods[1].jar = jar(&["fabric-api", "fabric"], None);
        assert!(problem(&f, CheckId::MissingModDependency).is_none(), "the jar's fabric-api is installed");

        // Disabled, or a jar that needs something nobody provides, or a jar without a dependency list: still missing.
        f.mods[1].enabled = false;
        assert!(problem(&f, CheckId::MissingModDependency).is_some());
        f.mods[1].enabled = true;
        f.mods[0].jar = jar(&["cf_mod"], Some(&["fabric-api", "cloth-config"]));
        assert!(problem(&f, CheckId::MissingModDependency).is_some());
        f.mods[0].jar = jar(&["cf_mod"], None);
        assert!(problem(&f, CheckId::MissingModDependency).is_some());

        f.mods[0].requires = vec!["P7dR8mSH".into()];
        assert!(!needs_jar_facts(&f.mods, &f.instance_loader), "met by project id: no jars are read");
    }

    #[test]
    fn quilted_fabric_api_satisfies_fabric_api_only_on_quilt() {
        let mut f = facts();
        f.instance_loader = Loader::Quilt { version: "0.30.2".into() };
        f.mods = vec![
            ModFacts { title: "Dependent".into(), project_id: Some("dependent".into()), enabled: true, loaders: vec!["quilt".into()], requires: vec!["P7dR8mSH".into()], jar: None },
            ModFacts { title: "Quilted Fabric API".into(), project_id: Some("qvIfYCYJ".into()), enabled: true, loaders: vec!["quilt".into()], requires: vec![], jar: None },
        ];
        assert!(problem(&f, CheckId::MissingModDependency).is_none(), "QSL implements Fabric API on Quilt");

        f.instance_loader = Loader::Fabric { version: "0.20.1".into() };
        assert!(problem(&f, CheckId::MissingModDependency).is_some(), "the substitution is not a general alias");

        f.instance_loader = Loader::Quilt { version: "0.30.2".into() };
        f.mods[1].enabled = false;
        assert!(problem(&f, CheckId::MissingModDependency).is_some(), "a disabled substitute does not count");
    }

    #[test]
    fn loader_mismatch_is_a_warning_and_unknown_loaders_are_ignored() {
        let mut f = facts();
        f.mods = vec![ModFacts { title: "Forge Only".into(), project_id: Some("forge-only".into()), enabled: true, loaders: vec!["forge".into()], requires: vec![], jar: None }];
        let p = problem(&f, CheckId::ModLoaderMismatch).unwrap();
        assert_eq!(p.severity, Severity::Warning);

        f.mods[0].loaders.clear();
        assert!(problem(&f, CheckId::ModLoaderMismatch).is_none());

        f.mods[0].loaders = vec!["fabric".into()];
        assert!(problem(&f, CheckId::ModLoaderMismatch).is_none());

        f.instance_loader = Loader::Quilt { version: "0.30.2".into() };
        assert!(problem(&f, CheckId::ModLoaderMismatch).is_none(), "Quilt accepts Fabric mods");
    }

    #[test]
    fn vanilla_never_matches_a_recorded_mod_loader() {
        let mut f = facts();
        f.instance_loader = Loader::Vanilla;
        f.mods = vec![ModFacts { title: "Fabric Only".into(), project_id: Some("fabric-only".into()), enabled: true, loaders: vec!["fabric".into()], requires: vec![], jar: None }];
        assert_eq!(problem(&f, CheckId::ModLoaderMismatch).unwrap().severity, Severity::Warning);
    }


    #[test]
    fn neoforge_accepts_forge_mods_only_on_minecraft_1_20_1() {
        let mut f = facts();
        f.instance_loader = Loader::NeoForge { version: "47.1.0".into() };
        f.mods = vec![ModFacts { title: "Forge Only".into(), project_id: Some("forge-only".into()), enabled: true, loaders: vec!["forge".into()], requires: vec![], jar: None }];

        f.minecraft = "1.20.1".into();
        assert!(problem(&f, CheckId::ModLoaderMismatch).is_none());

        f.minecraft = "1.21.1".into();
        assert_eq!(problem(&f, CheckId::ModLoaderMismatch).unwrap().severity, Severity::Warning);
    }

    #[test]
    fn unknown_physical_memory_skips_ram_comparisons() {
        let mut f = facts();
        f.total_memory_mb = None;
        f.memory_max_mb = u32::MAX;
        assert!(problem(&f, CheckId::MemoryAboveRam).is_none());
        assert!(problem(&f, CheckId::MemoryHighShare).is_none());
    }

    #[test]
    fn disk_space_boundary_is_exact() {
        let mut f = facts();
        f.free_disk_bytes = Some(LOW_DISK_SPACE_BYTES);
        assert!(problem(&f, CheckId::LowDiskSpace).is_none());
        f.free_disk_bytes = Some(LOW_DISK_SPACE_BYTES - 1);
        assert_eq!(problem(&f, CheckId::LowDiskSpace).unwrap().severity, Severity::Warning);
        f.free_disk_bytes = None;
        assert!(problem(&f, CheckId::LowDiskSpace).is_none());
    }

    #[test]
    fn a_version_the_host_cannot_run_is_blocking() {
        let mut f = facts();
        assert!(evaluate(&f).problems.iter().all(|p| p.id != CheckId::UnsupportedVersion), "no refusal means no problem");
        f.version_refusal = Some(crate::version_support::VersionRefusal {
            minecraft: "1.18.2".into(),
            title: "Minecraft 1.18.2 can't run natively on this Mac".into(),
            detail: "detail".into(),
        });
        let p = problem(&f, CheckId::UnsupportedVersion).unwrap();
        assert_eq!(p.severity, Severity::Blocking);
        assert!(p.action.is_none(), "there is no in-launcher fix for host incompatibility");
    }

    #[test]
    fn entries_only_contribute_mod_facts() {
        let entry = ContentEntry {
            kind: ContentKind::Resourcepack,
            file_name: "pack.zip".into(),
            title: "Pack".into(),
            ..crate::content::blank(ContentKind::Resourcepack)
        };
        assert!(ModFacts::from_entry(&entry).is_none());
    }
}
