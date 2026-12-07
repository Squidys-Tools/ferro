use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::null_mut;

use anyhow::{Context, Result, bail};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetFinalPathNameByHandleW, GetFullPathNameW, VOLUME_NAME_DOS,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows_sys::core::GUID;

use crate::util::{string_from_wide, wide_path};

pub(crate) fn known_folder(id: &GUID) -> Result<PathBuf> {
    let mut raw = null_mut();
    let hr = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT as u32, null_mut(), &mut raw) };
    if hr < 0 {
        bail!(
            "couldn't find a known shell folder (HRESULT 0x{:08x})",
            hr as u32
        );
    }
    let text = unsafe { string_from_wide(raw) };
    unsafe { CoTaskMemFree(raw.cast()) };
    Ok(PathBuf::from(text))
}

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
    let absolute = canonicalize_path(path)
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

/// Canonicalises a path without changing which object it names.
///
/// Verbatim paths (`\\?\`, including `\\?\UNC\` and volume-GUID roots) are already absolute and are
/// never passed through Win32 path normalisation. Their components are kept literally; `.` and `..`
/// components are rejected instead of being collapsed, because collapsing them can select a different
/// directory. When the path or one of its parents exists, the existing part is canonicalised from its
/// handle with `GetFinalPathNameByHandleW` and `FILE_NAME_NORMALIZED | VOLUME_NAME_DOS`, which expands
/// 8.3 names and returns the on-disk casing. Missing trailing components are then appended unchanged.
///
/// Non-verbatim paths use ordinary Win32 resolution to become absolute and resolve `.` and `..`.
/// Components ending in a dot or an ASCII space are rejected before that resolution: Win32 silently
/// trims those characters, so accepting them could select a sibling directory. Reserved DOS device
/// components are rejected for the same reason. Use a verbatim path for a literal trailing dot,
/// trailing space, or device-like file name. `\\.\` device-namespace paths and unsupported `\\?\` roots are
/// rejected. Volume-GUID paths are resolved through handles and never against the working directory;
/// if their volume cannot be opened and given a DOS or UNC name, they are rejected with that error.
/// If another absolute path cannot be opened at all (for example because its share is offline), its
/// already absolute components are kept literal rather than resolved against the working directory.
///
/// The result uses ordinary Win32 syntax when that syntax round-trips to the same object. It keeps the
/// verbatim prefix when plain syntax would be lossy, such as for trailing dots or spaces, reserved DOS
/// device names, or paths too long for legacy Win32 APIs.
pub fn canonicalize_path(path: &Path) -> Result<PathBuf> {
    match path_namespace(path)? {
        PathNamespace::Ordinary => {
            refuse_win32_soft_components(path)?;
            let full = full_path_name(path)
                .with_context(|| format!("couldn't get the full path for {}", path.display()))?;
            canonicalize_existing(&full, true)
        }
        PathNamespace::Verbatim => {
            validate_verbatim_components(path)?;
            canonicalize_existing(path, true)
        }
        PathNamespace::VerbatimVolumeGuid => {
            validate_verbatim_components(path)?;
            canonicalize_existing(path, false)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathNamespace {
    Ordinary,
    Verbatim,
    VerbatimVolumeGuid,
}

fn path_namespace(path: &Path) -> Result<PathNamespace> {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return Ok(PathNamespace::Ordinary);
    };
    match prefix.kind() {
        Prefix::VerbatimDisk(_) => Ok(PathNamespace::Verbatim),
        Prefix::VerbatimUNC(server, share) => {
            if server.is_empty() || share.is_empty() {
                bail!(
                    "malformed verbatim UNC path {}; use \\\\?\\UNC\\server\\share",
                    path.display()
                );
            }
            Ok(PathNamespace::Verbatim)
        }
        Prefix::Verbatim(root) if is_volume_guid_root(root) => {
            Ok(PathNamespace::VerbatimVolumeGuid)
        }
        Prefix::Verbatim(root) => bail!(
            "unsupported verbatim path root {} in {}; use a verbatim disk, \\\\?\\UNC\\server\\share, or \\\\?\\Volume{{guid}} path",
            root.to_string_lossy(),
            path.display()
        ),
        Prefix::DeviceNS(_) => bail!(
            "device namespace paths like \\\\.\\... are not supported: {}",
            path.display()
        ),
        Prefix::Disk(_) | Prefix::UNC(_, _) => Ok(PathNamespace::Ordinary),
    }
}

fn is_volume_guid_root(root: &OsStr) -> bool {
    let wide: Vec<u16> = root.encode_wide().collect();
    const PREFIX: &[u16] = &[
        'V' as u16, 'o' as u16, 'l' as u16, 'u' as u16, 'm' as u16, 'e' as u16,
    ];
    if wide.len() != 44
        || !wide[..6]
            .iter()
            .zip(PREFIX)
            .all(|(left, right)| ascii_lower(*left) == ascii_lower(*right))
        || wide[6] != '{' as u16
        || wide[43] != '}' as u16
    {
        return false;
    }
    for (index, unit) in wide.iter().enumerate().take(43).skip(7) {
        let valid = match index {
            15 | 20 | 25 | 30 => *unit == '-' as u16,
            _ => matches!(*unit, 48..=57 | 65..=70 | 97..=102),
        };
        if !valid {
            return false;
        }
    }
    true
}

fn ascii_lower(unit: u16) -> u16 {
    if matches!(unit, 65..=90) {
        unit + 32
    } else {
        unit
    }
}

fn validate_verbatim_components(path: &Path) -> Result<()> {
    for component in path.components().skip(1) {
        match component {
            Component::Prefix(_) | Component::RootDir => {}
            Component::Normal(name) => {
                if name.encode_wide().any(|unit| unit == '/' as u16) {
                    bail!(
                        "verbatim paths must use backslash separators: {}",
                        path.display()
                    );
                }
            }
            Component::CurDir | Component::ParentDir => bail!(
                "verbatim paths cannot contain . or .. components; remove them or use a non-verbatim path so Win32 can resolve them: {}",
                path.display()
            ),
        }
    }
    Ok(())
}

fn refuse_win32_soft_components(path: &Path) -> Result<()> {
    for component in path.components() {
        if let Component::Normal(name) = component {
            if ends_in_dot_or_space(name) {
                bail!(
                    "path component {} ends in a dot or space; Win32 would silently trim it, so use a verbatim \\\\?\\ path for the literal name",
                    name.to_string_lossy()
                );
            }
            if is_reserved_dos_name(name) {
                bail!(
                    "path component {} is a reserved DOS device name, so use a verbatim \\\\?\\ path for the literal name",
                    name.to_string_lossy()
                );
            }
        }
    }
    Ok(())
}

fn ends_in_dot_or_space(name: &OsStr) -> bool {
    matches!(
        name.encode_wide().last(),
        Some(unit) if unit == '.' as u16 || unit == ' ' as u16
    )
}

fn full_path_name(path: &Path) -> Result<PathBuf> {
    let input = wide_path(path);
    let mut capacity = 260usize;
    loop {
        let mut buffer = vec![0u16; capacity];
        let len = unsafe {
            GetFullPathNameW(
                input.as_ptr(),
                buffer.len() as u32,
                buffer.as_mut_ptr(),
                null_mut(),
            )
        };
        if len == 0 {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("couldn't resolve {}", path.display()));
        }
        if len as usize >= buffer.len() {
            capacity = len as usize + 1;
            continue;
        }
        return Ok(path_from_wide(&buffer[..len as usize]));
    }
}

fn canonicalize_existing(path: &Path, allow_unresolvable_fallback: bool) -> Result<PathBuf> {
    let mut missing: Vec<OsString> = Vec::new();
    let mut existing = path.to_path_buf();
    loop {
        match open_for_final_path(&existing, missing.is_empty()) {
            Ok(file) => {
                let mut out = final_path_by_handle(&file).with_context(|| {
                    format!("couldn't canonicalise existing path {}", existing.display())
                })?;
                for component in missing.iter().rev() {
                    out.push(component);
                }
                return Ok(canonical_output_form(out));
            }
            Err(error) if is_missing(&error) => {
                let Some(name) = existing.file_name() else {
                    if allow_unresolvable_fallback {
                        return Ok(canonical_output_form(path.to_path_buf()));
                    }
                    return Err(error).with_context(|| {
                        format!("couldn't find an existing parent for {}", path.display())
                    });
                };
                missing.push(name.to_os_string());
                if !existing.pop() {
                    if allow_unresolvable_fallback {
                        return Ok(canonical_output_form(path.to_path_buf()));
                    }
                    return Err(error).with_context(|| {
                        format!("couldn't find an existing parent for {}", path.display())
                    });
                }
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("couldn't open {} for canonicalisation", existing.display())
                });
            }
        }
    }
}

fn open_for_final_path(path: &Path, preserve_reparse_point: bool) -> io::Result<File> {
    let mut flags = FILE_FLAG_BACKUP_SEMANTICS;
    if preserve_reparse_point {
        flags |= FILE_FLAG_OPEN_REPARSE_POINT;
    }
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(flags)
        .open(path)
}

fn is_missing(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound
        || matches!(error.raw_os_error(), Some(2 | 3 | 53 | 67 | 1231))
}

fn final_path_by_handle(file: &File) -> io::Result<PathBuf> {
    let mut capacity = 1024usize;
    loop {
        let mut buffer = vec![0u16; capacity];
        let len = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle() as _,
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
            )
        };
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        if len as usize >= buffer.len() {
            capacity = len as usize + 1;
            continue;
        }
        return Ok(path_from_wide(&buffer[..len as usize]));
    }
}

fn canonical_output_form(path: PathBuf) -> PathBuf {
    without_extended_prefix(&path)
}

fn strip_supported_verbatim_prefix(path: &Path) -> Option<PathBuf> {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return None;
    };
    if !matches!(
        prefix.kind(),
        Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(_, _)
    ) {
        return None;
    }
    strip_verbatim_prefix_text(path)
}

fn strip_verbatim_prefix_text(path: &Path) -> Option<PathBuf> {
    const BACKSLASH: u16 = '\\' as u16;
    const PREFIX: [u16; 4] = [BACKSLASH, BACKSLASH, '?' as u16, BACKSLASH];
    const UNC: [u16; 4] = ['U' as u16, 'N' as u16, 'C' as u16, BACKSLASH];

    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if !wide.starts_with(&PREFIX) {
        return None;
    }
    let rest = &wide[PREFIX.len()..];
    let stripped = if rest.starts_with(&UNC) {
        let mut out = vec![BACKSLASH, BACKSLASH];
        out.extend_from_slice(&rest[UNC.len()..]);
        out
    } else {
        rest.to_vec()
    };
    Some(path_from_wide(&stripped))
}

fn plain_win32_round_trip(path: &Path) -> bool {
    // MAX_PATH is 260 UTF-16 code units including the terminating NUL.
    if path.as_os_str().encode_wide().count() >= 259 {
        return false;
    }
    path.components().all(|component| match component {
        Component::Normal(name) => !ends_in_dot_or_space(name) && !is_reserved_dos_name(name),
        Component::CurDir | Component::ParentDir => false,
        Component::Prefix(_) | Component::RootDir => true,
    })
}

fn is_reserved_dos_name(name: &OsStr) -> bool {
    let mut stem = String::new();
    for unit in name.encode_wide() {
        if unit == '.' as u16 {
            break;
        }
        if unit > 0x7f {
            return false;
        }
        stem.push((unit as u8 as char).to_ascii_lowercase());
    }
    matches!(
        stem.as_str(),
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "conin$"
            | "conout$"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    )
}

fn path_from_wide(wide: &[u16]) -> PathBuf {
    PathBuf::from(OsString::from_wide(wide))
}

/// Removes a verbatim prefix only when the plain Win32 spelling still names the same object.
pub fn without_extended_prefix(path: &Path) -> PathBuf {
    let Some(plain) = strip_supported_verbatim_prefix(path) else {
        return path.to_path_buf();
    };
    if plain_win32_round_trip(&plain) {
        plain
    } else {
        path.to_path_buf()
    }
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
    let path = without_extended_prefix(path);
    let mut text = path.to_string_lossy().replace('/', "\\");
    while text.ends_with('\\') && text.len() > 3 {
        text.pop();
    }
    text.to_lowercase()
}

pub fn same_process_path(a: &Path, b: &Path) -> bool {
    canonical_path_form(a) == canonical_path_form(b)
}

pub fn process_path_is_within(path: &Path, root: &Path) -> bool {
    let path = canonical_path_form(path);
    let root = canonical_path_form(root);
    path.len() > root.len()
        && path.starts_with(&root)
        && path.as_bytes().get(root.len()) == Some(&b'\\')
}

fn canonical_path_form(path: &Path) -> String {
    let canonical = canonicalize_path(path).unwrap_or_else(|_| without_extended_prefix(path));
    normalize_process_path(&canonical)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::create_junction;
    use windows_sys::Win32::Storage::FileSystem::{
        GetShortPathNameW, GetVolumeNameForVolumeMountPointW,
    };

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

    fn short_path_name(path: &Path) -> Option<PathBuf> {
        let input = wide_path(path);
        let len = unsafe { GetShortPathNameW(input.as_ptr(), null_mut(), 0) };
        if len == 0 {
            return None;
        }
        let mut buffer = vec![0u16; len as usize];
        let written =
            unsafe { GetShortPathNameW(input.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
        if written == 0 {
            return None;
        }
        Some(path_from_wide(&buffer[..written as usize]))
    }

    #[test]
    fn short_paths_canonicalise_to_long_paths() {
        let root = temp_test_dir("short-path");
        let long = root.join("Ferro Install With A Very Long Name");
        std::fs::create_dir_all(&long).unwrap();
        let short = short_path_name(&long).expect("short path query");

        assert_eq!(
            canonicalize_path(&short).unwrap(),
            canonicalize_path(&long).unwrap()
        );
        assert!(same_process_path(&short, &long));

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn canonicalisation_resolves_dot_components_before_use() {
        let root = temp_test_dir("dot-components");
        let target = root.join("install");
        std::fs::create_dir_all(&target).unwrap();
        let through_dot = root.join("other").join("..").join("install");
        assert_eq!(
            validate_install_dir(&through_dot).unwrap(),
            validate_install_dir(&target).unwrap()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn canonicalisation_resolves_junctions_in_the_existing_parent_chain() {
        let root = temp_test_dir("junction-parent");
        let real = root.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = root.join("link");
        create_junction(&link, &real);

        assert_eq!(
            canonicalize_path(&link.join("missing")).unwrap(),
            canonicalize_path(&real.join("missing")).unwrap()
        );
        let junction_itself = canonicalize_path(&link).unwrap();
        assert_eq!(
            junction_itself.file_name().unwrap().to_string_lossy(),
            "link"
        );
        assert_ne!(junction_itself, canonicalize_path(&real).unwrap());

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn verbatim_trailing_dot_directory_is_not_confused_with_its_sibling() {
        let root = temp_test_dir("verbatim-trailing-dot");
        std::fs::create_dir_all(&root).unwrap();
        let sibling = root.join("install");
        std::fs::create_dir(&sibling).unwrap();
        let dot_plain = root.join("install.");
        let dot_verbatim = PathBuf::from(format!(r"\\?\{}", dot_plain.display()));
        std::fs::create_dir(&dot_verbatim).unwrap();

        let got = canonicalize_path(&dot_verbatim).unwrap();
        assert_eq!(got.file_name().unwrap().to_string_lossy(), "install.");
        assert!(got.as_os_str().to_string_lossy().starts_with(r"\\?\"));
        assert_eq!(canonicalize_path(&got).unwrap(), got);
        assert_ne!(got, canonicalize_path(&sibling).unwrap());
        assert!(!same_process_path(&got, &sibling));
        assert!(!same_process_path(&got, &dot_plain));

        std::fs::remove_dir(&dot_verbatim).unwrap();
        std::fs::remove_dir(&sibling).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn non_verbatim_trailing_dots_and_spaces_are_rejected() {
        for input in [r"C:\some\install.", r"C:\some\install "] {
            let error = canonicalize_path(Path::new(input)).unwrap_err();
            assert!(
                format!("{error:#}").contains("ends in a dot or space"),
                "{input}: {error:#}"
            );
        }
    }

    #[test]
    fn non_verbatim_reserved_device_names_are_rejected() {
        let error = canonicalize_path(Path::new(r"C:\some\NUL")).unwrap_err();
        assert!(
            format!("{error:#}").contains("reserved DOS device name"),
            "{error:#}"
        );
    }

    #[test]
    fn verbatim_dot_components_are_rejected_instead_of_collapsed() {
        let error = canonicalize_path(Path::new(r"\\?\C:\a\..\install")).unwrap_err();
        assert!(
            format!("{error:#}").contains("cannot contain . or .."),
            "{error:#}"
        );
    }

    #[test]
    fn unsupported_verbatim_roots_are_rejected() {
        let error = canonicalize_path(Path::new(r"\\?\server\share")).unwrap_err();
        assert!(
            format!("{error:#}").contains("unsupported verbatim path root"),
            "{error:#}"
        );
    }

    fn volume_name_for_mount_point(root: &Path) -> Option<PathBuf> {
        let input = wide_path(root);
        let mut buffer = vec![0u16; 128];
        let ok = unsafe {
            GetVolumeNameForVolumeMountPointW(
                input.as_ptr(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
            )
        };
        if ok == 0 {
            return None;
        }
        let len = buffer.iter().position(|unit| *unit == 0)?;
        Some(path_from_wide(&buffer[..len]))
    }

    #[test]
    fn an_unresolvable_volume_guid_path_does_not_fall_back_to_the_cwd() {
        let path =
            Path::new(r"\\?\Volume{00000000-0000-0000-0000-000000000000}\missing-install-root");
        assert!(canonicalize_path(path).is_err());
        assert!(
            canonical_path_form(path)
                .starts_with(r"\\?\volume{00000000-0000-0000-0000-000000000000}\"),
            "{}",
            canonical_path_form(path)
        );
    }

    #[test]
    fn volume_guid_paths_canonicalise_to_the_same_directory() {
        let temp = std::env::temp_dir();
        let root = temp.ancestors().last().expect("temp drive root");
        let volume = volume_name_for_mount_point(root).expect("temp drive volume GUID");
        let relative = temp.strip_prefix(root).expect("temp below drive root");
        let through_volume = PathBuf::from(volume).join(relative);

        assert_eq!(
            canonicalize_path(&through_volume).unwrap(),
            canonicalize_path(&temp).unwrap()
        );
    }

    #[test]
    fn verbatim_unc_paths_use_the_unc_share_not_the_cwd() {
        let missing_ordinary = Path::new(r"\\localhost\ferro-no-such-share\install");
        let missing_verbatim = Path::new(r"\\?\UNC\localhost\ferro-no-such-share\install");
        assert_eq!(
            canonicalize_path(missing_verbatim).unwrap(),
            missing_ordinary.to_path_buf()
        );

        let temp = std::env::temp_dir();
        let root = temp.ancestors().last().expect("temp drive root");
        let drive = root.as_os_str().to_string_lossy();
        if !drive
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
        {
            return;
        }
        let relative = temp.strip_prefix(root).expect("temp below drive root");
        let ordinary = PathBuf::from(format!(
            r"\\localhost\{}$\{}",
            &drive[..1],
            relative.display()
        ));
        if !ordinary.is_dir() {
            return;
        }
        let verbatim = PathBuf::from(format!(
            r"\\?\UNC\localhost\{}$\{}",
            &drive[..1],
            relative.display()
        ));
        assert_eq!(
            canonicalize_path(&verbatim).unwrap(),
            canonicalize_path(&ordinary).unwrap()
        );
    }

    #[test]
    fn plain_and_trailing_slash_paths_canonicalise_as_before() {
        let root = temp_test_dir("trailing-slash");
        let target = root.join("install");
        std::fs::create_dir_all(&target).unwrap();
        let with_slash = PathBuf::from(format!(r"{}\", target.display()));

        let plain = canonicalize_path(&target).unwrap();
        assert_eq!(canonicalize_path(&with_slash).unwrap(), plain);
        assert!(!plain.as_os_str().to_string_lossy().starts_with(r"\\?\"));

        std::fs::remove_dir_all(root).unwrap();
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
