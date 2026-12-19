use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use anyhow::{Context, Result, bail};
use windows_sys::Win32::Foundation::{
    ERROR_MORE_DATA, ERROR_SUCCESS, ERROR_WRITE_FAULT, WIN32_ERROR,
};
use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
use windows_sys::Win32::System::RestartManager::{
    CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources,
    RmStartSession,
};

use crate::util::wide_path;

/// Restart Manager rejects resource paths at the legacy Win32 limit even when they use a
/// verbatim `\\?\` prefix. This is MAX_PATH - 1 because MAX_PATH includes the terminating NUL.
pub(crate) const RESTART_MANAGER_MAX_PATH: usize = 259;

pub(crate) fn path_units(path: &Path) -> usize {
    path.as_os_str().encode_wide().count()
}

pub(crate) struct ResourceProcess {
    pub(crate) pid: u32,
    pub(crate) app_name: String,
}

struct RestartManagerSession(u32);

impl RestartManagerSession {
    fn start() -> Result<Self> {
        let mut session = 0;
        let mut key = vec![0u16; CCH_RM_SESSION_KEY as usize + 1];
        let code = unsafe { RmStartSession(&mut session, 0, key.as_mut_ptr()) };
        if code != ERROR_SUCCESS {
            return Err(error_code(code))
                .context("couldn't start a Restart Manager session for the Ferro installation");
        }
        Ok(Self(session))
    }
}

impl Drop for RestartManagerSession {
    fn drop(&mut self) {
        unsafe {
            RmEndSession(self.0);
        }
    }
}

/// Returns the real processes Restart Manager reports as holding one of `files` open.
/// Every error is fatal to the caller: setup must not fall back to guessing from image
/// names or sharing modes when this authoritative query is unavailable.
pub(crate) fn processes_using_files(files: &[PathBuf]) -> Result<Vec<ResourceProcess>> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let session = RestartManagerSession::start()?;
    let mut compatible_files = Vec::with_capacity(files.len());
    for path in files {
        compatible_files.push(restart_manager_compatible_path(path)?);
    }
    let wide_files: Vec<Vec<u16>> = compatible_files
        .iter()
        .map(|path| wide_path(path))
        .collect();
    let file_ptrs: Vec<*const u16> = wide_files.iter().map(|path| path.as_ptr()).collect();
    let file_count = u32::try_from(file_ptrs.len())
        .context("too many installation files to register with Restart Manager")?;
    let code = unsafe {
        RmRegisterResources(
            session.0,
            file_count,
            file_ptrs.as_ptr(),
            0,
            null(),
            0,
            null(),
        )
    };
    if code == ERROR_WRITE_FAULT {
        return Err(error_code(code)).context(
            "Windows Restart Manager rejected an installation path as too long; setup will not skip running-process detection",
        );
    }
    if code != ERROR_SUCCESS {
        return Err(error_code(code)).context(
            "couldn't register the installation files with Restart Manager; refusing to guess what is using them",
        );
    }

    let mut needed = 0u32;
    let mut count = 0u32;
    let mut reboot_reasons = 0u32;
    let code = unsafe {
        RmGetList(
            session.0,
            &mut needed,
            &mut count,
            null_mut(),
            &mut reboot_reasons,
        )
    };
    if code != ERROR_SUCCESS && code != ERROR_MORE_DATA {
        return Err(error_code(code)).context(
            "couldn't query Restart Manager for processes using the installation; refusing to guess",
        );
    }
    if needed == 0 {
        return Ok(Vec::new());
    }

    // Processes can start while the list is being read. Grow the buffer a bounded number of
    // times; if it still does not stabilise, fail rather than acting on a truncated list.
    for _ in 0..4 {
        let capacity = needed.max(1);
        let mut processes = vec![RM_PROCESS_INFO::default(); capacity as usize];
        let mut count = capacity;
        let code = unsafe {
            RmGetList(
                session.0,
                &mut needed,
                &mut count,
                processes.as_mut_ptr(),
                &mut reboot_reasons,
            )
        };
        if code == ERROR_MORE_DATA {
            continue;
        }
        if code != ERROR_SUCCESS {
            return Err(error_code(code)).context(
                "couldn't read Restart Manager's process list for the installation; refusing to guess",
            );
        }
        let filled = count.min(capacity) as usize;
        return Ok(processes[..filled]
            .iter()
            .map(|process| ResourceProcess {
                pid: process.Process.dwProcessId,
                app_name: fixed_wide_string(&process.strAppName),
            })
            .collect());
    }
    bail!(
        "Restart Manager's process list kept growing; refusing to guess what is using the installation"
    )
}

/// Returns a path spelling Restart Manager accepts. Existing long installations cannot always be
/// moved, so use the file system's 8.3 alias when that brings the path inside Restart Manager's
/// legacy limit. Without a usable alias, fail closed with remediation instead of skipping process
/// detection or letting RmRegisterResources fail later with the opaque ERROR_WRITE_FAULT.
fn restart_manager_compatible_path(path: &Path) -> Result<PathBuf> {
    restart_manager_compatible_path_with_lookup(path, short_path_name)
}

fn restart_manager_compatible_path_with_lookup(
    path: &Path,
    short_path_lookup: impl Fn(&Path) -> Option<PathBuf>,
) -> Result<PathBuf> {
    if path_units(path) <= RESTART_MANAGER_MAX_PATH {
        return Ok(path.to_path_buf());
    }
    if let Some(short) = short_path_lookup(path)
        && path_units(&short) <= RESTART_MANAGER_MAX_PATH
    {
        return Ok(short);
    }
    bail!(
        "Windows Restart Manager cannot inspect installation paths longer than {} characters, and Windows did not provide a usable short 8.3 name for {}. Move the installation to a shorter folder and run `<moved>\\uninstall.exe /uninstall /D=<moved>` to uninstall it, or delete the folder manually. Setup will not skip running-process detection.",
        RESTART_MANAGER_MAX_PATH,
        path.display()
    )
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
    if written == 0 || written as usize >= buffer.len() {
        return None;
    }
    Some(PathBuf::from(OsString::from_wide(
        &buffer[..written as usize],
    )))
}

fn fixed_wide_string(value: &[u16]) -> String {
    let len = value
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(value.len());
    String::from_utf16_lossy(&value[..len])
}

fn error_code(code: WIN32_ERROR) -> std::io::Error {
    std::io::Error::from_raw_os_error(code as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_test_dir;

    fn verbatim_path(path: &Path) -> PathBuf {
        let text = path.as_os_str().to_string_lossy();
        if text.starts_with(r"\\?\") || !path.is_absolute() {
            path.to_path_buf()
        } else {
            PathBuf::from(format!(r"\\?\{text}"))
        }
    }

    struct LongPathCleanup {
        root: PathBuf,
        long_dir: PathBuf,
        file: PathBuf,
    }

    impl Drop for LongPathCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.file);
            let _ = std::fs::remove_dir(&self.long_dir);
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn over_limit_resource_without_a_short_name_fails_closed_deterministically() {
        let path = PathBuf::from(format!(r"C:\{}\ferro-ui.exe", "a".repeat(270)));
        assert!(path_units(&path) > RESTART_MANAGER_MAX_PATH);

        let error = restart_manager_compatible_path_with_lookup(&path, |_| None).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("259"), "{message}");
        assert!(message.contains("short 8.3"), "{message}");
        assert!(message.contains("Move the installation"), "{message}");
        assert!(message.contains("uninstall"), "{message}");
    }

    #[test]
    fn over_limit_resource_uses_the_short_name_lookup_result() {
        let path = PathBuf::from(format!(r"C:\{}\ferro-ui.exe", "a".repeat(270)));
        let short = PathBuf::from(r"C:\short\ferro-ui.exe");
        let got = restart_manager_compatible_path_with_lookup(&path, |_| Some(short.clone()))
            .expect("a usable short resource path should be accepted");
        assert_eq!(got, short);
    }

    #[test]
    fn long_resource_path_uses_a_short_name_or_fails_closed_with_remediation() {
        let root = temp_test_dir("restart-manager-long-path");
        let long_dir = verbatim_path(&root.join("a".repeat(190)));
        let file = long_dir.join("ferro-ui.exe");
        let _cleanup = LongPathCleanup {
            root: root.clone(),
            long_dir: long_dir.clone(),
            file: file.clone(),
        };
        std::fs::create_dir_all(&long_dir).unwrap();
        std::fs::write(&file, b"ui").unwrap();
        assert!(
            path_units(&file) > RESTART_MANAGER_MAX_PATH,
            "test path must exceed Restart Manager's limit: {}",
            file.display()
        );

        let usable_short =
            short_path_name(&file).filter(|short| path_units(short) <= RESTART_MANAGER_MAX_PATH);
        let result = processes_using_files(std::slice::from_ref(&file));
        match usable_short {
            Some(short) => {
                assert_ne!(
                    short, file,
                    "the long resource should be registered by its 8.3 alias"
                );
                assert!(
                    result.is_ok(),
                    "a short 8.3 resource path should be accepted: {:?}",
                    result.err()
                );
            }
            None => {
                let error = match result {
                    Ok(_) => {
                        panic!("without an 8.3 alias the over-limit resource path must fail closed")
                    }
                    Err(error) => error,
                };
                let message = format!("{error:#}");
                assert!(message.contains("259"), "{message}");
                assert!(message.contains("short 8.3"), "{message}");
                assert!(message.contains("Move the installation"), "{message}");
                assert!(message.contains("uninstall"), "{message}");
            }
        }
    }
}
