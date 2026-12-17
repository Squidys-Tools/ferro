//! Which Minecraft versions can actually start on this host.
//!
//! This is the v1 policy gate of the macOS arm64 port. The gate is **metadata-driven, never a hardcoded
//! version list**: a version is playable natively on Apple Silicon exactly when its own metadata ships
//! arm64-native libraries (`natives-macos-arm64` artifacts, which Mojang first published for 1.19 when it
//! moved to LWJGL 3.3.x). That rule covers the version-numbering change (`1.x` to the `26.x` series),
//! snapshots and any future versioning scheme, because it reads what the game needs rather than what it
//! is called.
//!
//! Why pre-1.19 cannot work natively, for the record: LWJGL 3.2.x and older were never published with
//! macOS arm64 natives, so those versions only exist as an x86_64 stack (x64 Java + x64 dylibs). Mixing an
//! arm64 JVM with x64 dylibs cannot work, and the x64 JVM under Rosetta 2 is a *translated* launch — which
//! is the planned fast-follow, not this v1.
//!
//! **Rosetta fast-follow design note.** The follow-up extends this module instead of replacing it: rather
//! than refusing [`MacosNatives::X64Only`] versions, ferro will evaluate rules and natives for the x86_64
//! JVM the plan targets (`Env { arch: "x86_64", .. }` — the env is already plain data for exactly this
//! reason), download the x86_64 (`mac-os`) Mojang runtime instead of `mac-os-arm64`, and the refusal below
//! disappears behind a mode choice. Callers of [`check_launchable`] do not change.

use serde::Serialize;

use crate::meta::VersionJson;
use crate::rules::{self, Env};

/// What native-library coverage a version ships for macOS, read from its own metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacosNatives {
    /// At least one allowed library is a `natives-macos-arm64` artifact: arm64-native play is possible.
    Arm64,
    /// No arm64 artifacts. Either the legacy extraction scheme (`natives`/`classifiers` blocks, always
    /// x86_64 dylibs) or modern macOS artifacts in their x86_64-only form. Native arm64 play is impossible.
    X64Only,
}

/// Reads the version's own library metadata: does it ship macOS arm64 natives?
///
/// Evaluated with the same `Env` as the launch itself, so a library whose rules exclude it on this host
/// never counts as coverage. (In practice the native artifacts are gated on `os.name` only and their jars
/// are internally arch-aware — see the scan's §5 — but the rule evaluation is the authoritative answer.)
pub fn macos_natives(version: &VersionJson, env: &Env) -> MacosNatives {
    let arm64 = version
        .libraries
        .iter()
        .filter(|lib| rules::allowed(&lib.rules, env))
        .any(|lib| lib.name.ends_with(":natives-macos-arm64"));
    if arm64 { MacosNatives::Arm64 } else { MacosNatives::X64Only }
}

/// A version that ferro refuses to launch on this host, with the user-facing explanation. The title and
/// detail are shared verbatim by the launch-time hard refusal and the preflight blocking problem, so both
/// surfaces tell the user the same thing.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct VersionRefusal {
    pub minecraft: String,
    pub title: String,
    pub detail: String,
}

impl std::fmt::Display for VersionRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} — {}", self.title, self.detail)
    }
}

impl std::error::Error for VersionRefusal {}

fn refusal(version: &VersionJson) -> VersionRefusal {
    VersionRefusal {
        minecraft: version.id.clone(),
        title: format!("Minecraft {} can't run natively on this Mac", version.id),
        detail: format!(
            "Minecraft {} ships only x64 native libraries: its metadata has no natives-macos-arm64 artifacts, which Mojang publishes for 1.19 and later. \
             An Apple Silicon game needs those, so this version cannot start here. \
             Playing it through Rosetta 2 translation is planned for a future ferro version.",
            version.id
        ),
    }
}

/// Whether the launch gate can ever refuse anything on this host. Exactly one host class — arm64 macOS —
/// has unsupported versions; callers use this to skip even *gathering* the facts elsewhere (e.g. instance
/// creation must not fetch version metadata on Windows, where the answer is always "fine").
pub fn gate_active() -> bool {
    cfg!(target_os = "macos") && cfg!(target_arch = "aarch64")
}

/// The launch-policy gate: `Err` when this version cannot start on this host.
///
/// On every target except arm64 macOS every version ferro can assemble is playable, so this is a no-op —
/// Windows behavior is byte-identical to before. On arm64 macOS a version without `natives-macos-arm64`
/// coverage is refused before anything is downloaded for it. `env` must be the same evaluation
/// environment the launch plan uses.
pub fn check_launchable(version: &VersionJson, env: &Env) -> Result<(), VersionRefusal> {
    // The gate applies to exactly one host class. Compiling the analysis everywhere keeps it testable on
    // Windows CI and reusable for the Rosetta follow-up; the host-shape decision is the cfg.
    if !gate_active() {
        return Ok(());
    }
    match macos_natives(version, env) {
        MacosNatives::Arm64 => Ok(()),
        MacosNatives::X64Only => Err(refusal(version)),
    }
}

/// The preflight-facing half of the gate: `Some` refusal when the launch gate would fire for a version
/// described by already-cached metadata. Kept separate from [`check_launchable`] so preflight's "unknown
/// facts skip their check" rule stays mechanical — the caller decides whether metadata is known at all.
pub fn refusal_if_blocked(version: &VersionJson, env: &Env) -> Option<VersionRefusal> {
    check_launchable(version, env).err()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn env() -> Env {
        Env { os_name: "osx", arch: "aarch64", os_version: (26, 6, 2), features: HashSet::new() }
    }

    fn fixture(id: &str) -> VersionJson {
        let text = match id {
            "1.21.11" => include_str!("../fixtures/version_meta/1.21.11.json"),
            "1.18.2" => include_str!("../fixtures/version_meta/1.18.2.json"),
            other => panic!("no fixture for {other}"),
        };
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn modern_versions_ship_macos_arm64_natives() {
        let v = fixture("1.21.11");
        assert_eq!(macos_natives(&v, &env()), MacosNatives::Arm64);
    }

    #[test]
    fn legacy_scheme_versions_are_x64_only() {
        let v = fixture("1.18.2");
        assert_eq!(macos_natives(&v, &env()), MacosNatives::X64Only);
    }

    /// The metadata-driven gate must not be a disguised version-number comparison: a version id is
    /// arbitrary (snapshots, the `26.x` series, `1.14 Pre-Release 1`). If Mojang ships arm64 artifacts the
    /// version is playable whatever it is called — and vice versa.
    #[test]
    fn classification_reads_artifacts_not_version_numbers() {
        let mut v: VersionJson = serde_json::from_str(r#"{
            "id": "99w99z",
            "libraries": [
                {"name": "org.lwjgl:lwjgl-glfw:9.9.9:natives-macos-arm64", "rules": [{"action": "allow", "os": {"name": "osx"}}]}
            ]
        }"#)
        .unwrap();
        assert_eq!(macos_natives(&v, &env()), MacosNatives::Arm64, "the name is irrelevant; the artifact decides");

        // An arm64 artifact whose rules exclude macOS (or this arch) is not coverage.
        v.libraries[0].rules = serde_json::from_str(r#"[{"action": "allow"}, {"action": "disallow", "os": {"name": "osx"}}]"#).unwrap();
        assert_eq!(macos_natives(&v, &env()), MacosNatives::X64Only);

        // Legacy extraction-scheme libraries never count as arm64 coverage even when allowed on osx.
        let legacy: VersionJson = serde_json::from_str(r#"{
            "id": "1.12.2",
            "libraries": [
                {"name": "org.lwjgl.lwjgl:lwjgl:2.9.4-nightly-20150209", "natives": {"osx": "natives-osx"}, "rules": [{"action": "allow", "os": {"name": "osx"}}]}
            ]
        }"#)
        .unwrap();
        assert_eq!(macos_natives(&legacy, &env()), MacosNatives::X64Only);
    }

    #[test]
    fn the_gate_is_exactly_the_macos_arm64_host() {
        let modern = fixture("1.21.11");
        let legacy = fixture("1.18.2");
        // Host-independent truth table, driven by the cfg of wherever this test compiles.
        if cfg!(target_os = "macos") && cfg!(target_arch = "aarch64") {
            assert!(check_launchable(&modern, &env()).is_ok());
            let err = check_launchable(&legacy, &env()).unwrap_err();
            assert_eq!(err.minecraft, "1.18.2");
            assert!(err.detail.contains("natives-macos-arm64"), "{}", err.detail);
            assert!(err.detail.contains("Rosetta"), "the way forward must be visible: {}", err.detail);
        } else {
            assert!(check_launchable(&modern, &env()).is_ok());
            assert!(check_launchable(&legacy, &env()).is_ok(), "nothing changes off the arm64 macOS host");
        }
    }
}
