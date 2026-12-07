use std::path::{Path, PathBuf};
use std::ptr::null;

use anyhow::{Result, bail};
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegGetValueW, RegSetValueExW,
};

use crate::paths::{canonicalize_path, quiet_uninstall_command, same_process_path, uninstall_command};
use crate::util::{string_from_wide, wide};

pub const UNINSTALL_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Ferro";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UninstallEntry {
    pub display_name: String,
    pub display_version: String,
    pub publisher: String,
    pub display_icon: String,
    pub install_location: String,
    pub uninstall_string: String,
    pub quiet_uninstall_string: String,
    pub estimated_size_kb: u32,
}

pub fn uninstall_entry(target: &Path, version: &str, installed_bytes: u64) -> UninstallEntry {
    UninstallEntry {
        display_name: "Ferro".to_string(),
        display_version: version.to_string(),
        publisher: "squidllee".to_string(),
        display_icon: format!("{},0", target.join("ferro-ui.exe").display()),
        install_location: target.display().to_string(),
        uninstall_string: uninstall_command(target),
        quiet_uninstall_string: quiet_uninstall_command(target),
        estimated_size_kb: installed_bytes.div_ceil(1024).max(1) as u32,
    }
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

fn reg_error(action: &str, code: u32) -> anyhow::Error {
    anyhow::anyhow!("registry {action} failed with Windows error {code}")
}

pub fn write_uninstall_entry(target: &Path, version: &str, installed_bytes: u64) -> Result<()> {
    let target = canonicalize_path(target)?;
    let entry = uninstall_entry(&target, version, installed_bytes);
    let subkey = wide(UNINSTALL_SUBKEY);
    let mut raw: HKEY = std::ptr::null_mut();
    let code = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            null(),
            &mut raw,
            std::ptr::null_mut(),
        )
    };
    if code != ERROR_SUCCESS {
        return Err(reg_error("key creation", code));
    }
    let key = Key(raw);

    for (name, value) in [
        ("DisplayName", entry.display_name),
        ("DisplayVersion", entry.display_version),
        ("Publisher", entry.publisher),
        ("DisplayIcon", entry.display_icon),
        ("InstallLocation", entry.install_location),
        ("UninstallString", entry.uninstall_string),
        ("QuietUninstallString", entry.quiet_uninstall_string),
        (
            "URLInfoAbout",
            "https://git.cafe/squidllee/ferro".to_string(),
        ),
    ] {
        set_string(key.0, name, &value)?;
    }
    set_dword(key.0, "EstimatedSize", entry.estimated_size_kb)?;
    set_dword(key.0, "NoModify", 1)?;
    set_dword(key.0, "NoRepair", 1)?;
    Ok(())
}

fn set_string(key: HKEY, name: &str, value: &str) -> Result<()> {
    let name = wide(name);
    let value = wide(value);
    let bytes = unsafe { std::slice::from_raw_parts(value.as_ptr().cast::<u8>(), value.len() * 2) };
    let code = unsafe {
        RegSetValueExW(
            key,
            name.as_ptr(),
            0,
            REG_SZ,
            bytes.as_ptr(),
            bytes.len() as u32,
        )
    };
    if code != ERROR_SUCCESS {
        return Err(reg_error("value write", code));
    }
    Ok(())
}

fn set_dword(key: HKEY, name: &str, value: u32) -> Result<()> {
    let name = wide(name);
    let code = unsafe {
        RegSetValueExW(
            key,
            name.as_ptr(),
            0,
            REG_DWORD,
            (&value as *const u32).cast::<u8>(),
            4,
        )
    };
    if code != ERROR_SUCCESS {
        return Err(reg_error("value write", code));
    }
    Ok(())
}

pub fn registered_install_matches(target: &Path) -> bool {
    registered_install_location()
        .is_some_and(|registered| same_process_path(&registered, target))
}

pub fn remove_uninstall_entry() -> Result<()> {
    let subkey = wide(UNINSTALL_SUBKEY);
    let code = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, subkey.as_ptr()) };
    if code != ERROR_SUCCESS && code != 2 {
        bail!("registry uninstall entry removal failed with Windows error {code}");
    }
    Ok(())
}


pub fn registered_install_location() -> Option<PathBuf> {
    let subkey = wide(UNINSTALL_SUBKEY);
    let value = wide("InstallLocation");
    let mut len = 0u32;
    let mut kind = 0u32;
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            &mut kind,
            std::ptr::null_mut(),
            &mut len,
        )
    };
    if code != ERROR_SUCCESS || len < 2 {
        return None;
    }
    let mut data = vec![0u16; len.div_ceil(2) as usize + 1];
    let mut actual = len;
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            &mut kind,
            data.as_mut_ptr().cast(),
            &mut actual,
        )
    };
    if code != ERROR_SUCCESS {
        return None;
    }
    let text = unsafe { string_from_wide(data.as_ptr()) };
    (!text.is_empty()).then_some(PathBuf::from(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uninstall_entry_has_windows_apps_values() {
        let target = Path::new("C:\\Users\\A User\\Programs\\Ferro");
        let entry = uninstall_entry(target, "0.1.0", 2049);
        assert_eq!(entry.display_name, "Ferro");
        assert_eq!(entry.display_version, "0.1.0");
        assert_eq!(entry.publisher, "squidllee");
        assert!(entry.display_icon.ends_with("ferro-ui.exe,0"));
        assert_eq!(entry.install_location, target.display().to_string());
        assert!(
            entry
                .uninstall_string
                .contains("uninstall.exe\" /uninstall")
        );
        assert!(entry.quiet_uninstall_string.ends_with("/uninstall /S"));
        assert_eq!(entry.estimated_size_kb, 3);
    }
}
