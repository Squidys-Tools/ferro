use std::io::Write;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_INVALID_FUNCTION, ERROR_LOCK_VIOLATION, ERROR_NOT_SUPPORTED, ERROR_SHARING_VIOLATION, ERROR_SUCCESS, HLOCAL,
    LocalFree,
};
use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT, SetSecurityInfo};
use windows_sys::Win32::Security::{
    ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation, DACL_SECURITY_INFORMATION, GetAce, GetAclInformation,
    GetSecurityDescriptorControl, INHERITED_ACE, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    PSID, SE_DACL_PROTECTED, UNPROTECTED_DACL_SECURITY_INFORMATION,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FileAttributeTagInfo, GetDiskFreeSpaceExW, GetFileInformationByHandleEx, GetFinalPathNameByHandleW, GetFullPathNameW, GetLongPathNameW,
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW, READ_CONTROL, VOLUME_NAME_DOS, WRITE_DAC, WRITE_OWNER,
};

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let target = extended_path(path)?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = temp_path(&target)?;
    let written = write_then_rename(&tmp, &target, bytes);
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Windows file lookups are case-insensitive. Match `CompareStringOrdinal(..., TRUE)`: uppercase each UTF-16
/// code unit with Windows' simple 1:1 table rather than Rust's Unicode lowercase (which folds `ß` to `ss`).
/// The folded key is only for comparison, never for the name shown or written.
pub(crate) fn windows_uppercase(text: &str) -> String {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    windows_uppercase_units(&mut wide);
    String::from_utf16(&wide).expect("1:1 UTF-16 uppercasing keeps valid surrogate pairs")
}

/// `windows_uppercase` over raw UTF-16, for names that may hold unpaired surrogates (NTFS allows them).
pub(crate) fn windows_uppercase_units(units: &mut [u16]) {
    use windows_sys::Wdk::System::SystemServices::RtlUpcaseUnicodeChar;
    for unit in units {
        *unit = unsafe { RtlUpcaseUnicodeChar(*unit) };
    }
}

pub(crate) fn extended_path(path: &Path) -> std::io::Result<PathBuf> {
    use std::path::{Component, Prefix};
    let verbatim = matches!(
        path.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Verbatim(_) | Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(..))
    );
    if verbatim {
        return Ok(path.to_path_buf());
    }
    let input = wide_null(path);
    let mut capacity = 512usize;
    let absolute = loop {
        let mut output = vec![0u16; capacity];
        let len = unsafe { GetFullPathNameW(input.as_ptr(), output.len() as u32, output.as_mut_ptr(), std::ptr::null_mut()) } as usize;
        if len == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if len < output.len() {
            output.truncate(len);
            break output;
        }
        capacity = len.saturating_add(1);
    };
    Ok(path_from_wide(&add_verbatim_prefix(&absolute)))
}

/// The long-file-name spelling of an existing path. Unlike `canonicalize`, this expands 8.3 aliases without
/// resolving junctions or symbolic links, so callers can tell spelling aliases apart from reparse traversal.
pub(crate) fn long_path_name(path: &Path) -> std::io::Result<PathBuf> {
    let input = wide_null(path);
    let mut capacity = 512usize;
    loop {
        let mut output = vec![0u16; capacity];
        let len = unsafe { GetLongPathNameW(input.as_ptr(), output.as_mut_ptr(), output.len() as u32) } as usize;
        if len == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if len < output.len() {
            output.truncate(len);
            return Ok(path_from_wide(&output));
        }
        capacity = len.saturating_add(1);
    }
}

#[cfg(test)]
pub(crate) fn short_path_name(path: &Path) -> std::io::Result<PathBuf> {
    let input = wide_null(path);
    let mut capacity = 512usize;
    loop {
        let mut output = vec![0u16; capacity];
        let len = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetShortPathNameW(input.as_ptr(), output.as_mut_ptr(), output.len() as u32)
        } as usize;
        if len == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if len < output.len() {
            output.truncate(len);
            return Ok(path_from_wide(&output));
        }
        capacity = len.saturating_add(1);
    }
}

fn add_verbatim_prefix(absolute: &[u16]) -> Vec<u16> {
    const SEP: u16 = b'\\' as u16;
    const QUERY: u16 = b'?' as u16;
    const DOT: u16 = b'.' as u16;
    const COLON: u16 = b':' as u16;
    const U: u16 = b'U' as u16;
    const N: u16 = b'N' as u16;
    const C: u16 = b'C' as u16;
    const VERBATIM_PREFIX: &[u16] = &[SEP, SEP, QUERY, SEP];
    const NT_PREFIX: &[u16] = &[SEP, QUERY, QUERY, SEP];
    const UNC_PREFIX: &[u16] = &[SEP, SEP, QUERY, SEP, U, N, C, SEP];

    if absolute.starts_with(VERBATIM_PREFIX) || absolute.starts_with(NT_PREFIX) {
        return absolute.to_vec();
    }
    let (prefix, rest) = match absolute {
        [_, COLON, SEP, ..] => (VERBATIM_PREFIX, absolute),
        [SEP, SEP, DOT, SEP, ..] => (VERBATIM_PREFIX, &absolute[4..]),
        [SEP, SEP, ..] => (UNC_PREFIX, &absolute[2..]),
        _ => (&[][..], absolute),
    };
    let mut path = Vec::with_capacity(prefix.len() + rest.len());
    path.extend_from_slice(prefix);
    path.extend_from_slice(rest);
    path
}

fn wide_null(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

pub(crate) fn free_disk_space(path: &Path) -> std::io::Result<u64> {
    let path = wide_null(path);
    let mut free = 0u64;
    if unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(free)
}

fn path_from_wide(wide: &[u16]) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    PathBuf::from(std::ffi::OsString::from_wide(wide))
}

pub(crate) fn open_file_no_reparse(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

pub(crate) fn file_attribute_tag(file: &std::fs::File) -> std::io::Result<FILE_ATTRIBUTE_TAG_INFO> {
    use std::os::windows::io::AsRawHandle;
    let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle() as _,
            FileAttributeTagInfo,
            &mut info as *mut _ as *mut _,
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(info)
}

pub(crate) fn final_path_by_handle(file: &std::fs::File) -> std::io::Result<PathBuf> {
    use std::os::windows::io::AsRawHandle;
    let mut capacity = 1024usize;
    loop {
        let mut buffer = vec![0u16; capacity];
        let len = unsafe {
            GetFinalPathNameByHandleW(file.as_raw_handle() as _, buffer.as_mut_ptr(), buffer.len() as u32, FILE_NAME_NORMALIZED | VOLUME_NAME_DOS)
        };
        if len == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if len as usize >= buffer.len() {
            capacity = len as usize + 1;
            continue;
        }
        return Ok(path_from_wide(&buffer[..len as usize]));
    }
}

fn temp_path(path: &Path) -> std::io::Result<PathBuf> {
    let Some(file_name) = path.file_name() else {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "atomic write target has no file name"));
    };
    let mut name = file_name.to_os_string();
    name.push(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
    Ok(path.with_file_name(name))
}

fn write_then_rename(tmp: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    copy_existing_security(tmp, path)?;
    rename_write_through(tmp, path)
}

fn copy_existing_security(tmp: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    let target_file = match open_metadata(target, READ_CONTROL) {
        Ok(file) => file,
        Err(_) => return Ok(()),
    };
    let security = match read_security(&target_file) {
        Ok(security) => security,
        Err(_) => return Ok(()),
    };
    if !security.dacl_protected {
        let explicit_aces = match dacl_has_explicit_aces(security.dacl) {
            Ok(explicit_aces) => explicit_aces,
            Err(_) => return Ok(()),
        };
        if !explicit_aces && !security.dacl.is_null() {
            return Ok(());
        }
    }

    let owner_access = READ_CONTROL | WRITE_DAC | WRITE_OWNER;
    let (tmp_file, can_write_owner) = match open_metadata(tmp, owner_access) {
        Ok(file) => (file, true),
        Err(error) if os_error_is(&error, &[ERROR_ACCESS_DENIED]) => {
            match open_metadata(tmp, READ_CONTROL | WRITE_DAC) {
                Ok(file) => (file, false),
                Err(error) if os_error_is(&error, &[ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED]) => return Ok(()),
                Err(error) => return Err(error),
            }
        }
        Err(error) if os_error_is(&error, &[ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED]) => return Ok(()),
        Err(error) => return Err(error),
    };
    if can_write_owner && !security.owner.is_null() {
        let _ = set_owner(tmp_file.as_raw_handle(), &security);
    }
    let result = set_dacl(tmp_file.as_raw_handle(), &security);
    if result != ERROR_SUCCESS {
        if matches!(result, ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED) {
            return Ok(());
        }
        return Err(std::io::Error::from_raw_os_error(result as i32));
    }
    Ok(())
}

fn open_metadata(path: &Path, access: u32) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .access_mode(access)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(path)
}

struct SourceSecurity {
    owner: PSID,
    dacl: *mut ACL,
    dacl_protected: bool,
    descriptor: PSECURITY_DESCRIPTOR,
}

impl Drop for SourceSecurity {
    fn drop(&mut self) {
        if !self.descriptor.is_null() {
            unsafe { LocalFree(self.descriptor as HLOCAL) };
        }
    }
}

fn read_security(file: &std::fs::File) -> std::io::Result<SourceSecurity> {
    use std::os::windows::io::AsRawHandle;
    let mut owner: PSID = std::ptr::null_mut();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let result = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if result != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(result as i32));
    }
    let mut security = SourceSecurity { owner, dacl, dacl_protected: false, descriptor };
    let mut control = 0u16;
    let mut revision = 0u32;
    if unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    security.dacl_protected = control & SE_DACL_PROTECTED != 0;
    Ok(security)
}

fn dacl_has_explicit_aces(dacl: *mut ACL) -> std::io::Result<bool> {
    if dacl.is_null() {
        return Ok(false);
    }
    let mut size = ACL_SIZE_INFORMATION::default();
    if unsafe { GetAclInformation(dacl, &mut size as *mut _ as *mut core::ffi::c_void, size_of::<ACL_SIZE_INFORMATION>() as u32, AclSizeInformation) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    for index in 0..size.AceCount {
        let mut ace = std::ptr::null_mut();
        if unsafe { GetAce(dacl, index, &mut ace) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let header = unsafe { &*(ace as *const ACE_HEADER) };
        if header.AceFlags as u32 & INHERITED_ACE == 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

fn set_owner(handle: windows_sys::Win32::Foundation::HANDLE, security: &SourceSecurity) -> u32 {
    unsafe {
        SetSecurityInfo(handle, SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION, security.owner, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut())
    }
}

fn set_dacl(handle: windows_sys::Win32::Foundation::HANDLE, security: &SourceSecurity) -> u32 {
    let information = DACL_SECURITY_INFORMATION
        | if security.dacl_protected { PROTECTED_DACL_SECURITY_INFORMATION } else { UNPROTECTED_DACL_SECURITY_INFORMATION };
    unsafe { SetSecurityInfo(handle, SE_FILE_OBJECT, information, std::ptr::null_mut(), std::ptr::null_mut(), security.dacl, std::ptr::null_mut()) }
}

fn os_error_is(error: &std::io::Error, codes: &[u32]) -> bool {
    error.raw_os_error().is_some_and(|code| codes.contains(&(code as u32)))
}

pub(crate) fn rename_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    rename_write_through(from, to)
}

fn rename_write_through(from: &Path, to: &Path) -> std::io::Result<()> {
    let from = extended_path(from)?;
    let to = extended_path(to)?;
    let from = wide_null(&from);
    let to = wide_null(&to);
    let flags = MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH;
    for attempt in 0..200 {
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), flags) } != 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        let transient = error.raw_os_error().is_some_and(|code| matches!(code as u32, ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION));
        if !transient || attempt == 199 {
            return Err(error);
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ferro-{name}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tmp_files(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| path.file_name().is_some_and(|name| name.to_string_lossy().ends_with(".tmp")))
            .collect()
    }

    #[test]
    fn write_atomic_round_trips_bytes() {
        let dir = test_dir("atomic-round-trip");
        let path = dir.join("state.json");
        write_atomic(&path, br#"{"ok":true}"#).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), br#"{"ok":true}"#);
        assert_eq!(tmp_files(&dir), Vec::<PathBuf>::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn write_atomic_overwrites_an_existing_file() {
        let dir = test_dir("atomic-overwrite");
        let path = dir.join("state.toml");
        write_atomic(&path, b"before").unwrap();
        write_atomic(&path, b"after").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"after");
        assert_eq!(tmp_files(&dir), Vec::<PathBuf>::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn write_atomic_normalizes_a_trailing_dot_component_like_std() {
        let dir = test_dir("atomic-trailing-dot");
        let mut dotted_name = dir.file_name().unwrap().to_os_string();
        dotted_name.push(".");
        let dotted_dir = dir.with_file_name(dotted_name);
        let path = dotted_dir.join("state.json");
        write_atomic(&path, b"dot normalized").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"dot normalized");
        assert_eq!(std::fs::read(dir.join("state.json")).unwrap(), b"dot normalized");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn write_atomic_supports_paths_longer_than_max_path() {
        let dir = test_dir("atomic-long-path");
        let mut long_dir = dir.clone();
        while long_dir.as_os_str().len() < 245 {
            long_dir.push("segment-01234567890123456789");
        }
        let path = long_dir.join("state.json");
        assert!(path.as_os_str().len() > 260);
        write_atomic(&path, b"long path").unwrap();
        write_atomic(&path, b"long path update").unwrap();
        let extended = extended_path(&path).unwrap();
        assert_eq!(std::fs::read(&extended).unwrap(), b"long path update");
        assert_eq!(tmp_files(&extended_path(&long_dir).unwrap()), Vec::<PathBuf>::new());
        std::fs::remove_dir_all(extended_path(&dir).unwrap()).unwrap();
    }

    #[test]
    fn extended_paths_normalize_before_adding_the_prefix() {
        assert_eq!(extended_path(Path::new(r"C:\foo\..\bar/./baz")).unwrap(), PathBuf::from(r"\\?\C:\bar\baz"));
        assert_eq!(extended_path(Path::new(r"\\server\share\foo\..\bar")).unwrap(), PathBuf::from(r"\\?\UNC\server\share\bar"));
        let verbatim = Path::new(r"\\?\C:\foo\..\bar");
        assert_eq!(extended_path(verbatim).unwrap(), verbatim);
    }

    #[test]
    fn write_atomic_preserves_an_unprotected_inherited_dacl() {
        let dir = test_dir("atomic-inherited-acl");
        let path = dir.join("state.json");
        std::fs::write(&path, b"before").unwrap();
        let before = dacl_sddl(&path);
        write_atomic(&path, b"after").unwrap();
        let after = dacl_sddl(&path);
        assert_eq!(before, after);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn write_atomic_preserves_a_protected_owner_only_dacl() {
        let dir = test_dir("atomic-acl");
        let path = dir.join("accounts.dat");
        std::fs::write(&path, b"before").unwrap();
        apply_owner_only_dacl(&path);
        let before = dacl_sddl(&path);
        assert!(before.starts_with("D:P"), "test DACL is protected: {before}");
        write_atomic(&path, b"after").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"after");
        let after = dacl_sddl(&path);
        assert_eq!(before, after);
        assert!(!after.contains("S-1-5-32-545"), "BUILTIN\\Users did not enter the DACL: {after}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn write_atomic_preserves_explicit_aces_in_an_unprotected_dacl() {
        let dir = test_dir("atomic-explicit-acl");
        let path = dir.join("state.json");
        std::fs::write(&path, b"before").unwrap();
        let owner = owner_sid(&path, false);
        let sddl = format!("D:(A;;FA;;;{owner})");
        apply_sddl_dacl(&path, &sddl, false, false);
        assert!(dacl_has_explicit_aces_at_path(&path));
        let before = dacl_sddl(&path);
        write_atomic(&path, b"after").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"after");
        assert!(dacl_has_explicit_aces_at_path(&path));
        assert_eq!(before, dacl_sddl(&path));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn write_atomic_repeatedly_saves_where_owner_rights_remove_write_dac() {
        let dir = test_dir("atomic-owner-rights");
        let restricted = dir.join("restricted");
        std::fs::create_dir_all(&restricted).unwrap();
        apply_owner_rights_no_write_dac_dacl(&restricted);
        let path = restricted.join("state.json");
        write_atomic(&path, b"before").unwrap();
        let inherited = dacl_sddl(&path);
        assert!(inherited.contains("WDWO") && (inherited.contains("S-1-3-4") || inherited.contains("OW")), "test file inherited OWNER_RIGHTS: {inherited}");
        write_atomic(&path, b"after").unwrap();
        write_atomic(&path, b"again").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"again");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_writes_leave_valid_content_and_no_temp_files() {
        let dir = test_dir("atomic-concurrent");
        let path = dir.join("state.json");
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for writer in 0..8 {
                let path = &path;
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    for round in 0..20 {
                        let bytes = format!(r#"{{"writer":{writer},"round":{round}}}"#);
                        write_atomic(path, bytes.as_bytes()).unwrap();
                    }
                });
            }
        });
        let final_bytes = std::fs::read(&path).unwrap();
        let expected: Vec<Vec<u8>> = (0..8)
            .flat_map(|writer| (0..20).map(move |round| format!(r#"{{"writer":{writer},"round":{round}}}"#).into_bytes()))
            .collect();
        assert!(expected.contains(&final_bytes), "final content is one complete write: {}", String::from_utf8_lossy(&final_bytes));
        assert_eq!(tmp_files(&dir), Vec::<PathBuf>::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_rename_removes_the_temp_file() {
        let dir = test_dir("atomic-failure");
        let target = dir.join("target");
        std::fs::create_dir_all(&target).unwrap();
        assert!(write_atomic(&target, b"state").is_err());
        assert_eq!(tmp_files(&dir), Vec::<PathBuf>::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn dacl_has_explicit_aces_at_path(path: &Path) -> bool {
        let file = open_metadata(path, READ_CONTROL).unwrap();
        let security = read_security(&file).unwrap();
        dacl_has_explicit_aces(security.dacl).unwrap()
    }

    fn apply_owner_only_dacl(path: &Path) {
        let owner = owner_sid(path, false);
        let sddl = format!("D:P(A;;FA;;;{owner})");
        apply_sddl_dacl(path, &sddl, true, false);
    }

    fn apply_owner_rights_no_write_dac_dacl(path: &Path) {
        let owner = owner_sid(path, true);
        let sddl = format!("D:P(D;OICI;WDWO;;;S-1-3-4)(A;OICI;FA;;;{owner})");
        apply_sddl_dacl(path, &sddl, true, true);
    }

    fn owner_sid(path: &Path, directory: bool) -> String {
        let file = open_securable(path, READ_CONTROL, directory);
        let security = read_security(&file).unwrap();
        sid_string(security.owner)
    }

    fn open_securable(path: &Path, access: u32, directory: bool) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
        let mut options = std::fs::OpenOptions::new();
        options.access_mode(access).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
        if directory {
            options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
        }
        options.open(path).unwrap()
    }

    fn apply_sddl_dacl(path: &Path, sddl: &str, protected: bool, directory: bool) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
        use windows_sys::Win32::Security::{GetSecurityDescriptorDacl, PROTECTED_DACL_SECURITY_INFORMATION, UNPROTECTED_DACL_SECURITY_INFORMATION};
        let mut wide: Vec<u16> = sddl.encode_utf16().collect();
        wide.push(0);
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let mut size = 0u32;
        assert_ne!(unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(wide.as_ptr(), SDDL_REVISION_1, &mut descriptor, &mut size) }, 0);
        let mut present = 0;
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut defaulted = 0;
        assert_ne!(unsafe { GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted) }, 0);
        assert_ne!(present, 0);
        assert!(!dacl.is_null());
        let target = open_securable(path, READ_CONTROL | WRITE_DAC, directory);
        let protection = if protected { PROTECTED_DACL_SECURITY_INFORMATION } else { UNPROTECTED_DACL_SECURITY_INFORMATION };
        let result = unsafe {
            SetSecurityInfo(
                target.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | protection,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null_mut(),
            )
        };
        assert_eq!(result, ERROR_SUCCESS, "SetSecurityInfo failed with {result}");
        unsafe { LocalFree(descriptor as HLOCAL) };
    }

    fn dacl_sddl(path: &Path) -> String {
        use windows_sys::Win32::Security::Authorization::{ConvertSecurityDescriptorToStringSecurityDescriptorW, SDDL_REVISION_1};
        let file = open_metadata(path, READ_CONTROL).unwrap();
        let security = read_security(&file).unwrap();
        let mut text: windows_sys::core::PWSTR = std::ptr::null_mut();
        let mut len = 0u32;
        assert_ne!(
            unsafe { ConvertSecurityDescriptorToStringSecurityDescriptorW(security.descriptor, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut text, &mut len) },
            0
        );
        let value = pwstr_string(text);
        unsafe { LocalFree(text as HLOCAL) };
        value
    }

    fn sid_string(sid: PSID) -> String {
        use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
        let mut text: windows_sys::core::PWSTR = std::ptr::null_mut();
        assert_ne!(unsafe { ConvertSidToStringSidW(sid, &mut text) }, 0);
        let value = pwstr_string(text);
        unsafe { LocalFree(text as HLOCAL) };
        value
    }

    fn pwstr_string(text: windows_sys::core::PWSTR) -> String {
        let len = (0..).find(|index| unsafe { *text.add(*index) } == 0).unwrap();
        String::from_utf16(unsafe { std::slice::from_raw_parts(text, len) }).unwrap()
    }
}
