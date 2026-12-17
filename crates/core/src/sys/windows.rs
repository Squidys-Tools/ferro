//! Thin wrappers over the few Win32 APIs the core needs.

use anyhow::{Result, bail};
use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, HLOCAL, LocalFree, SetHandleInformation};
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};

/// Stops child processes from inheriting this process's console/pipe handles. The game gets its own stdio, and
/// without this a detached game keeps the launcher's terminal pipe open until it exits.
pub fn stop_inheriting_std_handles() {
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        unsafe {
            let h = GetStdHandle(which);
            if !h.is_null() {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

/// The process creation time as a raw Win32 FILETIME value, or None when the process doesn't exist (or can't be
/// queried). Pairing this with the pid makes a stale pid file safe against pid reuse.
pub fn process_creation_time(pid: u32) -> Option<u64> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() { return None; }
        let mut creation: FILETIME = std::mem::zeroed();
        let mut ignored: FILETIME = std::mem::zeroed();
        let ok = GetProcessTimes(process, &mut creation, &mut ignored, &mut ignored, &mut ignored);
        CloseHandle(process);
        (ok != 0).then_some(((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64)
    }
}

/// True while the process `pid` created at `created` (see `process_creation_time`) is still running. A process
/// that has exited stays openable while anything holds a handle to it, so this also checks it hasn't signalled.
pub fn process_running(pid: u32, created: u64) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid);
        if process.is_null() { return false; }
        let mut creation: FILETIME = std::mem::zeroed();
        let mut ignored: FILETIME = std::mem::zeroed();
        let same = GetProcessTimes(process, &mut creation, &mut ignored, &mut ignored, &mut ignored) != 0
            && (((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64) == created;
        let running = same && WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
        CloseHandle(process);
        running
    }
}

/// Moves a file or folder to the Recycle Bin, so deleting a world or screenshot can be undone.
pub fn recycle(path: &std::path::Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW, SHFileOperationW};
    // The API takes a list of paths, each NUL-terminated, ending with an empty one.
    let mut from: Vec<u16> = std::path::absolute(path)?.as_os_str().encode_wide().collect();
    from.extend([0, 0]);
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = from.as_ptr();
    op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT) as u16;
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 || op.fAnyOperationsAborted != 0 {
        bail!("couldn't move {} to the Recycle Bin (error {code}); is it open in another program?", path.display());
    }
    Ok(())
}

/// Opens `url` in the user's default browser. ShellExecute returns a legacy HINSTANCE error code (values <= 32).
pub fn open_url(url: &str) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    let wide: Vec<u16> = std::ffi::OsStr::new(url).encode_wide().chain(std::iter::once(0)).collect();
    let operation: Vec<u16> = std::ffi::OsStr::new("open").encode_wide().chain(std::iter::once(0)).collect();
    let result = unsafe { ShellExecuteW(std::ptr::null_mut(), operation.as_ptr(), wide.as_ptr(), std::ptr::null(), std::ptr::null(), 1) };
    if result as usize <= 32 {
        bail!("Windows couldn't open the browser (ShellExecute error {})", result as usize);
    }
    Ok(())
}

/// Physical memory installed, in MiB; `None` when Windows cannot report it.
pub fn physical_memory_mb() -> Option<u32> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return None;
    }
    Some((status.ullTotalPhys / (1024 * 1024)) as u32)
}

/// Physical memory with a conservative fallback for UI-side memory clamps. Checks that make factual statements
/// about the machine must use `physical_memory_mb` instead and treat `None` as unknown.
pub fn total_memory_mb() -> u32 {
    physical_memory_mb().unwrap_or(8192)
}

/// Free bytes available to the current user on the volume containing `path`.
pub fn free_disk_bytes(path: &std::path::Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let absolute = std::path::absolute(path).ok()?;
    let wide: Vec<u16> = absolute.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut free = 0u64;
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

/// Number of hard links to a file.
pub fn link_count(path: &std::path::Path) -> std::io::Result<u32> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
    let file = std::fs::File::open(path)?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(info.nNumberOfLinks)
}

/// Encrypts `data` with DPAPI so only the current Windows user can read it. The `root` is unused: DPAPI keys
/// are per-user, so protection doesn't depend on which data root the bytes belong to (unlike the macOS
/// backend, which keeps a different format for demo roots).
pub fn protect(data: &[u8], _root: &std::path::Path) -> Result<Vec<u8>> {
    dpapi(data, true)
}

pub fn unprotect(data: &[u8], _root: &std::path::Path) -> Result<Vec<u8>> {
    dpapi(data, false)
}

fn dpapi(data: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    use std::ptr::{null, null_mut};
    let ok = unsafe {
        if encrypt {
            CryptProtectData(&input, null(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        } else {
            CryptUnprotectData(&input, null_mut(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        }
    };
    if ok == 0 {
        bail!("DPAPI {} failed: {}", if encrypt { "encrypt" } else { "decrypt" }, std::io::Error::last_os_error());
    }
    let bytes = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe { LocalFree(output.pbData as HLOCAL) };
    Ok(bytes)
}

#[repr(C)]
struct OsVersionInfoW {
    size: u32,
    major: u32,
    minor: u32,
    build: u32,
    platform: u32,
    csd: [u16; 128],
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlGetVersion(info: *mut OsVersionInfoW) -> i32;
}

/// The real Windows version (GetVersionEx lies without a manifest).
pub fn os_version() -> (u32, u32, u32) {
    let mut info = OsVersionInfoW { size: size_of::<OsVersionInfoW>() as u32, major: 0, minor: 0, build: 0, platform: 0, csd: [0; 128] };
    unsafe { RtlGetVersion(&mut info) };
    (info.major, info.minor, info.build)
}

/// CPU marketing name from the registry (`ProcessorNameString`), if available.
pub fn cpu_name() -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };
    let subkey: Vec<u16> = std::ffi::OsStr::new(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let value: Vec<u16> = std::ffi::OsStr::new("ProcessorNameString")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut key = std::ptr::null_mut();
    if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey.as_ptr(), 0, KEY_READ, &mut key) } != 0 || key.is_null() {
        return None;
    }
    let mut kind = 0;
    let mut len = 0;
    let res = unsafe { RegQueryValueExW(key, value.as_ptr(), std::ptr::null(), &mut kind, std::ptr::null_mut(), &mut len) };
    if res != 0 || kind != REG_SZ || len < 2 {
        unsafe { RegCloseKey(key) };
        return None;
    }
    let mut data = vec![0u8; len as usize];
    let ok = unsafe { RegQueryValueExW(key, value.as_ptr(), std::ptr::null(), &mut kind, data.as_mut_ptr(), &mut len) } == 0;
    unsafe { RegCloseKey(key) };
    if !ok {
        return None;
    }
    let mut wide: Vec<u16> = data.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    while wide.last() == Some(&0) {
        wide.pop();
    }
    let name = String::from_utf16_lossy(&wide).trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// Active display adapter names via `EnumDisplayDevicesW` (cheap, no process spawn).
pub fn gpu_names() -> Vec<String> {
    use windows_sys::Win32::Graphics::Gdi::{
        DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICE_MIRRORING_DRIVER, DISPLAY_DEVICEW, EnumDisplayDevicesW,
    };
    let mut attached = Vec::new();
    let mut fallback = Vec::new();
    for i in 0..32u32 {
        let mut dev: DISPLAY_DEVICEW = unsafe { std::mem::zeroed() };
        dev.cb = size_of::<DISPLAY_DEVICEW>() as u32;
        if unsafe { EnumDisplayDevicesW(std::ptr::null(), i, &mut dev, 0) } == 0 {
            break;
        }
        if (dev.StateFlags & DISPLAY_DEVICE_MIRRORING_DRIVER) != 0 {
            continue;
        }
        let end = dev.DeviceString.iter().position(|&c| c == 0).unwrap_or(dev.DeviceString.len());
        let name = String::from_utf16_lossy(&dev.DeviceString[..end]).trim().to_string();
        if name.is_empty() {
            continue;
        }
        if (dev.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP) != 0 {
            if !attached.contains(&name) {
                attached.push(name);
            }
        } else if !fallback.contains(&name) {
            fallback.push(name);
        }
    }
    if attached.is_empty() { fallback } else { attached }
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn GetUserNameW(buffer: *mut u16, size: *mut u32) -> i32;
}

/// Current Windows account name via `GetUserNameW`, if available.
pub fn current_username() -> Option<String> {
    let mut buf = [0u16; 257];
    let mut len = buf.len() as u32;
    if unsafe { GetUserNameW(buf.as_mut_ptr(), &mut len) } == 0 || len <= 1 {
        return None;
    }
    let end = (len as usize).saturating_sub(1).min(buf.len());
    let name = String::from_utf16_lossy(&buf[..end]).trim().to_string();
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exited_process_is_not_running_while_its_handle_is_held() {
        let mut child = std::process::Command::new("cmd").args(["/c", "exit 0"]).spawn().unwrap();
        let pid = child.id();
        let created = process_creation_time(pid).unwrap();
        child.wait().unwrap();
        // `child` still holds the process handle, so the process can still be opened and queried.
        assert_eq!(process_creation_time(pid), Some(created));
        assert!(!process_running(pid, created));
        let me = std::process::id();
        assert!(process_running(me, process_creation_time(me).unwrap()));
        drop(child);
    }
}
