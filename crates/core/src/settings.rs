//! Editing an instance's settings. Changes arrive from the UI or CLI as optional fields; everything is validated
//! here, at the boundary, before `instance.toml` is written.

use std::path::PathBuf;

use anyhow::{Result, bail};
use serde::Deserialize;

use crate::instance::{InstanceConfig, LoaderKind, Resolution};

/// Every field is optional: `None` leaves the setting as it is.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct InstanceChanges {
    pub name: Option<String>,
    /// Group on the Instances page; an empty string clears it.
    pub group: Option<String>,
    /// A Minecraft version id, `latest` or `snapshot`.
    pub minecraft: Option<String>,
    pub loader: Option<LoaderChoice>,
    pub memory_min_mb: Option<u32>,
    pub memory_max_mb: Option<u32>,
    /// Path to the java executable (`javaw.exe` on Windows, `java` elsewhere); an empty string goes back to
    /// the Mojang runtime.
    pub java_path: Option<String>,
    /// Extra JVM arguments, separated by whitespace.
    pub jvm_args: Option<String>,
    /// Window size; `0 x 0` means the game's default.
    pub window_width: Option<u32>,
    pub window_height: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LoaderChoice {
    /// `None` is vanilla.
    pub kind: Option<LoaderKind>,
    /// `None` picks the newest stable version for the Minecraft version.
    pub version: Option<String>,
}

pub const MIN_MEMORY_MB: u32 = 512;

/// Highest allocation the settings UI accepts: physical memory minus room for the OS and launcher.
pub(crate) fn memory_ceiling(total_memory_mb: u32) -> u32 {
    total_memory_mb.saturating_sub(1024).max(MIN_MEMORY_MB)
}

/// Applies the parts of `changes` that need no network lookups (Minecraft and loader versions are resolved by
/// the caller and already applied to `config`).
pub fn apply_local(mut config: InstanceConfig, changes: &InstanceChanges, total_memory_mb: u32) -> Result<InstanceConfig> {
    if let Some(name) = &changes.name {
        let name = name.trim();
        if name.is_empty() {
            bail!("the instance needs a name");
        }
        config.name = name.to_string();
    }
    if let Some(group) = &changes.group {
        let group = group.trim();
        config.group = (!group.is_empty()).then(|| group.to_string());
    }

    let java = &mut config.java;
    if let Some(max) = changes.memory_max_mb {
        java.memory_max_mb = max;
    }
    if let Some(min) = changes.memory_min_mb {
        java.memory_min_mb = min;
    }
    // Leave the OS and the launcher some room.
    let ceiling = memory_ceiling(total_memory_mb);
    if java.memory_max_mb < MIN_MEMORY_MB || java.memory_max_mb > ceiling {
        bail!("maximum memory must be between {MIN_MEMORY_MB} MB and {ceiling} MB");
    }
    if java.memory_min_mb < 128 || java.memory_min_mb > java.memory_max_mb {
        bail!("minimum memory must be between 128 MB and the maximum ({} MB)", java.memory_max_mb);
    }

    if let Some(path) = &changes.java_path {
        java.path = match path.trim() {
            "" => None,
            p => {
                let p = PathBuf::from(p);
                // The probe spawns the java binary, so it only runs when the path actually changes;
                // otherwise every settings save would pay a JVM startup. Hand-edited configs that store a
                // dead path are still caught by the pre-launch checks, which is the existing safety net.
                // validate_custom_java checks the name, existence, the javaw sibling pair on Windows and
                // probes the binary, so no separate executable check is needed here.
                let unchanged = java.path.as_ref().is_some_and(|current| current == &p);
                if unchanged {
                    Some(p)
                } else {
                    Some(crate::java_manage::validate_custom_java(&p)?)
                }
            }
        };
    }
    if let Some(args) = &changes.jvm_args {
        java.extra_args = args.split_whitespace().map(str::to_string).collect();
        if let Some(bad) = java.extra_args.iter().find(|a| !a.starts_with('-')) {
            bail!("JVM arguments start with `-` (got `{bad}`)");
        }
    }

    match (changes.window_width, changes.window_height) {
        (None, None) => {}
        (Some(0), _) | (_, Some(0)) => config.window = None,
        (w, h) => {
            let current = config.window.unwrap_or(Resolution { width: 854, height: 480 });
            let window = Resolution { width: w.unwrap_or(current.width), height: h.unwrap_or(current.height) };
            if window.width < 320 || window.height < 240 || window.width > 15360 || window.height > 8640 {
                bail!("window size {}x{} is out of range", window.width, window.height);
            }
            config.window = Some(window);
        }
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instance::Loader;

    fn config() -> InstanceConfig {
        InstanceConfig {
            name: "Test".into(),
            minecraft: "26.3".into(),
            loader: Loader::Vanilla,
            java: Default::default(),
            window: None,
            modpack: None,
            group: None,
            created: 0,
        }
    }

    #[test]
    fn applies_and_validates() {
        let changes = InstanceChanges {
            name: Some("  Renamed ".into()),
            group: Some("  Playing ".into()),
            memory_max_mb: Some(6144),
            memory_min_mb: Some(1024),
            jvm_args: Some("-XX:+UseZGC   -Dfoo=bar".into()),
            window_width: Some(1280),
            window_height: Some(720),
            ..Default::default()
        };
        let c = apply_local(config(), &changes, 16384).unwrap();
        assert_eq!(c.name, "Renamed");
        assert_eq!(c.group.as_deref(), Some("Playing"));
        assert_eq!((c.java.memory_min_mb, c.java.memory_max_mb), (1024, 6144));
        assert_eq!(c.java.extra_args, ["-XX:+UseZGC", "-Dfoo=bar"]);
        assert_eq!(c.window, Some(Resolution { width: 1280, height: 720 }));

        let reset = apply_local(c, &InstanceChanges { group: Some(String::new()), window_width: Some(0), window_height: Some(0), ..Default::default() }, 16384).unwrap();
        assert_eq!(reset.window, None);
        assert_eq!(reset.group, None);
    }

    #[test]
    fn rejects_bad_values() {
        let bad = [
            InstanceChanges { name: Some("   ".into()), ..Default::default() },
            InstanceChanges { memory_max_mb: Some(256), ..Default::default() },
            InstanceChanges { memory_max_mb: Some(16000), ..Default::default() },
            InstanceChanges { memory_min_mb: Some(8192), ..Default::default() },
            InstanceChanges { jvm_args: Some("-Xmx2G oops".into()), ..Default::default() },
            InstanceChanges { java_path: Some("C:\\nope\\javaw.exe".into()), ..Default::default() },
            InstanceChanges { window_width: Some(100), window_height: Some(100), ..Default::default() },
        ];
        for changes in bad {
            assert!(apply_local(config(), &changes, 16384).is_err(), "{changes:?}");
        }
    }
}
