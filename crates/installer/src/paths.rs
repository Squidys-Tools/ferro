use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

pub fn default_target_from(local_app_data: &Path) -> PathBuf {
    local_app_data.join("Programs").join("Ferro")
}

pub fn default_target() -> Result<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?;
    Ok(default_target_from(&PathBuf::from(local)))
}

/// A previously registered install wins over the default so running a newer setup upgrades in place.
pub fn choose_install_target(
    explicit: Option<PathBuf>,
    registered: Option<PathBuf>,
    default: PathBuf,
) -> PathBuf {
    explicit.or(registered).unwrap_or(default)
}

pub fn choose_uninstall_target(
    explicit: Option<PathBuf>,
    registered: Option<PathBuf>,
    current_exe: &Path,
    default: PathBuf,
) -> PathBuf {
    explicit
        .or(registered)
        .or_else(|| {
            (current_exe
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("uninstall.exe")))
            .then(|| current_exe.parent().map(Path::to_path_buf))
            .flatten()
        })
        .unwrap_or(default)
}

pub fn validate_install_dir(path: &Path) -> Result<PathBuf> {
    if path.as_os_str().is_empty() {
        bail!("choose an install location");
    }
    let absolute = std::path::absolute(path)
        .with_context(|| format!("couldn't resolve install location {}", path.display()))?;
    if !absolute.is_absolute() {
        bail!("install location {} is not absolute", path.display());
    }
    if absolute.file_name().is_none() {
        bail!(
            "install location {} must be a folder, not a drive root",
            absolute.display()
        );
    }
    Ok(absolute)
}

pub fn data_root() -> Result<PathBuf> {
    if let Some(root) = std::env::var_os("FERRO_HOME") {
        return Ok(PathBuf::from(root));
    }
    let roaming = std::env::var_os("APPDATA").context("APPDATA is not set")?;
    Ok(PathBuf::from(roaming).join("ferro"))
}

/// Delete-data is intentionally conservative when FERRO_HOME points at a custom folder.
pub fn is_plausible_ferro_data_root(path: &Path) -> bool {
    if !path.is_dir() {
        return false;
    }
    path.file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("ferro"))
        || path.join("config.toml").is_file()
        || path.join("instances").is_dir()
        || path.join("accounts.dat").is_file()
}

pub fn quote_arg(path: &Path) -> String {
    format!("\"{}\"", path.display())
}

pub fn uninstall_command(target: &Path) -> String {
    format!("{} /uninstall", quote_arg(&target.join("uninstall.exe")))
}

pub fn quiet_uninstall_command(target: &Path) -> String {
    format!("{} /uninstall /S", quote_arg(&target.join("uninstall.exe")))
}

pub fn normalize_process_path(path: &Path) -> String {
    let mut text = path.to_string_lossy().replace('/', "\\");
    for prefix in ["\\\\?\\UNC\\", "\\\\?\\"] {
        if text
            .to_ascii_lowercase()
            .starts_with(&prefix.to_ascii_lowercase())
        {
            if prefix.ends_with("UNC\\") {
                text = format!("\\\\{}", &text[prefix.len()..]);
            } else {
                text = text[prefix.len()..].to_string();
            }
            break;
        }
    }
    while text.ends_with('\\') && text.len() > 3 {
        text.pop();
    }
    text.to_lowercase()
}

pub fn same_process_path(a: &Path, b: &Path) -> bool {
    normalize_process_path(a) == normalize_process_path(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_target_prefers_explicit_then_registered() {
        let explicit = PathBuf::from("C:\\explicit");
        let registered = PathBuf::from("C:\\registered");
        let default = PathBuf::from("C:\\default");
        assert_eq!(
            choose_install_target(
                Some(explicit.clone()),
                Some(registered.clone()),
                default.clone()
            ),
            explicit
        );
        assert_eq!(
            choose_install_target(None, Some(registered.clone()), default.clone()),
            registered
        );
        assert_eq!(choose_install_target(None, None, default.clone()), default);
    }

    #[test]
    fn uninstall_target_can_come_from_the_uninstaller_location() {
        let exe = PathBuf::from("C:\\Programs\\Ferro\\uninstall.exe");
        let got = choose_uninstall_target(None, None, &exe, PathBuf::from("C:\\default"));
        assert_eq!(got, PathBuf::from("C:\\Programs\\Ferro"));
    }

    #[test]
    fn uninstall_entry_commands_quote_paths() {
        let target = PathBuf::from("C:\\Users\\A User\\Programs\\Ferro");
        assert_eq!(
            uninstall_command(&target),
            "\"C:\\Users\\A User\\Programs\\Ferro\\uninstall.exe\" /uninstall"
        );
        assert!(quiet_uninstall_command(&target).ends_with("/uninstall /S"));
    }

    #[test]
    fn process_paths_compare_normally() {
        assert!(same_process_path(
            Path::new("C:/Apps/Ferro/ferro-ui.exe"),
            Path::new("c:\\apps\\ferro\\ferro-ui.exe")
        ));
        assert!(!same_process_path(
            Path::new("C:\\Apps\\Ferro\\ferro-ui.exe"),
            Path::new("C:\\Other\\ferro-ui.exe")
        ));
    }

    #[test]
    fn data_root_detection_needs_ferro_evidence() {
        let root = temp_test_dir("data-root");
        assert!(!is_plausible_ferro_data_root(&root));
        std::fs::create_dir_all(root.join("instances")).unwrap();
        assert!(is_plausible_ferro_data_root(&root));
        std::fs::remove_dir_all(root).unwrap();
    }

    pub fn temp_test_dir(name: &str) -> PathBuf {
        let unique = format!(
            "ferro-installer-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        std::env::temp_dir().join(unique)
    }
}
