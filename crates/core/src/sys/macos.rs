//! macOS implementation of the `crate::sys` surface: sysctl/statvfs/libproc glue plus a few CoreFoundation and
//! IOKit calls. Everything here is a thin query or action; policy stays in the modules that call it.

use anyhow::{Result, bail};
use std::ffi::CString;

/// Unix file descriptors are `CLOEXEC` by the time Rust hands them to a spawned child, so the Windows concern
/// (a detached game holding the launcher's std handles open) does not exist. Kept so launch code reads the same
/// on every platform.
pub fn stop_inheriting_std_handles() {}

// ---------------------------------------------------------------------------------------------------------------
// Process identity

const PROC_PIDTBSDINFO: i32 = 3;

#[repr(C)]
struct proc_bsdinfo_prefix {
    pbi_flags: u32,
    pbi_status: u32,
    pbi_xstatus: u32,
    pbi_pid: u32,
    pbi_ppid: u32,
    pbi_uid: libc::uid_t,
    pbi_gid: libc::gid_t,
    pbi_ruid: libc::uid_t,
    pbi_rgid: libc::gid_t,
    pbi_svuid: libc::uid_t,
    pbi_svgid: libc::gid_t,
    rfu_1: u32,
    pbi_comm: [u8; 16],
    pbi_name: [u8; 32],
    pbi_nfiles: u32,
    pbi_pgid: u32,
    pbi_pjobc: u32,
    e_tdev: u32,
    e_tpgid: u32,
    pbi_nice: i32,
    pbi_start_tvsec: u64,
    pbi_start_tvusec: u64,
}

unsafe extern "C" {
    fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, buffer: *mut core::ffi::c_void, buffersize: i32) -> i32;
}

/// The process's start time as `unix_seconds * 1_000_000 + microseconds`, or None when the process doesn't
/// exist or can't be queried. Pairing this with the pid makes a stale pid file safe against pid reuse: start
/// times differ across a reuse with microseconds resolution.
fn start_time(pid: u32) -> Option<(u64, u32)> {
    // Sized for the full struct as xnu defines it today, zeroed so prefix parsing is safe if the layout grows.
    let mut storage = [0u8; 256];
    let size = unsafe { proc_pidinfo(pid as i32, PROC_PIDTBSDINFO, 0, storage.as_mut_ptr().cast(), storage.len() as i32) };
    if size < size_of::<proc_bsdinfo_prefix>() as i32 {
        return None;
    }
    let info: proc_bsdinfo_prefix = unsafe { std::ptr::read(storage.as_ptr().cast()) };
    if info.pbi_start_tvsec == 0 {
        return None;
    }
    Some((info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec, info.pbi_status))
}

/// The process creation time as an opaque comparable value, or None when the process doesn't exist (or can't
/// be queried). Pairing this with the pid makes a stale pid file safe against pid reuse. Unlike Windows, a
/// zombie child not yet reaped is reported as gone: `SZOMB` means the process has exited, so callers checking
/// "is the game still up" must not treat it as running. The game-exit watcher reaps children quickly, so the
/// window is small either way.
pub fn process_creation_time(pid: u32) -> Option<u64> {
    let (key, status) = start_time(pid)?;
    const SZOMB: u32 = 5;
    (status != SZOMB).then_some(key)
}

/// True while the process `pid` created at `created` (see `process_creation_time`) is still running.
pub fn process_running(pid: u32, created: u64) -> bool {
    process_creation_time(pid) == Some(created)
}

// ---------------------------------------------------------------------------------------------------------------
// Shell integration

/// Moves a file or folder to the Trash, so deleting a world or screenshot can be undone. Uses NSFileManager's
/// `trashItemAtURL` (via the `trash` crate): no Finder/AppleScript permission prompt, unlike the default.
pub fn recycle(path: &std::path::Path) -> Result<()> {
    use trash::macos::TrashContextExtMacos;
    let mut context = trash::TrashContext::default();
    context.set_delete_method(trash::macos::DeleteMethod::NsFileManager);
    context
        .delete(std::path::absolute(path)?)
        .map_err(|e| anyhow::anyhow!("couldn't move {} to the Trash: {e}", path.display()))
}

/// Opens `url` in the user's default browser via the always-present `/usr/bin/open`.
pub fn open_url(url: &str) -> Result<()> {
    let status = std::process::Command::new("/usr/bin/open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    match status {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => bail!("macOS couldn't open the browser (`open` exited with {status})"),
        Err(e) => bail!("macOS couldn't open the browser: {e}"),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Machine facts

fn sysctl_string(name: &str) -> Option<String> {
    let name = CString::new(name).ok()?;
    let mut len = 0usize;
    if unsafe { libc::sysctlbyname(name.as_ptr(), std::ptr::null_mut(), &mut len, std::ptr::null_mut(), 0) } != 0 || len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len];
    if unsafe { libc::sysctlbyname(name.as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) } != 0 {
        return None;
    }
    buf.truncate(len);
    while buf.last() == Some(&0) {
        buf.pop();
    }
    let text = String::from_utf8_lossy(&buf).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn sysctl_u64(name: &str) -> Option<u64> {
    let name = CString::new(name).ok()?;
    let mut value: u64 = 0;
    let mut len = size_of::<u64>();
    let ok = unsafe { libc::sysctlbyname(name.as_ptr(), (&mut value as *mut u64).cast(), &mut len, std::ptr::null_mut(), 0) } == 0;
    (ok && len == size_of::<u64>()).then_some(value)
}

/// Physical memory installed, in MiB; `None` when the system cannot report it.
pub fn physical_memory_mb() -> Option<u32> {
    Some((sysctl_u64("hw.memsize")? / (1024 * 1024)) as u32)
}

/// Physical memory with a conservative fallback for UI-side memory clamps. Checks that make factual statements
/// about the machine must use `physical_memory_mb` instead and treat `None` as unknown.
pub fn total_memory_mb() -> u32 {
    physical_memory_mb().unwrap_or(8192)
}

/// Free bytes available to the current user on the volume containing `path` (`statvfs` `f_bavail`, the same
/// "available to an unprivileged user" semantics as `GetDiskFreeSpaceExW`).
pub fn free_disk_bytes(path: &std::path::Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let absolute = std::path::absolute(path).ok()?;
    let c_path = CString::new(absolute.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    Some(stat.f_bavail as u64 * stat.f_frsize as u64)
}

/// Number of hard links to a file.
pub fn link_count(path: &std::path::Path) -> std::io::Result<u32> {
    use std::os::unix::fs::MetadataExt;
    Ok(std::fs::metadata(path)?.nlink() as u32)
}

// ---------------------------------------------------------------------------------------------------------------
// Secrets
//
// Windows uses DPAPI; the real macOS backend is Keychain-backed encryption, a deferred port stream (stream 4).
// The production failure mode is an explicit error rather than storing secrets in plaintext.
//
// For development and tests there is a compile-time-only dev backend, mirroring `auth::dev_offline_override`:
// enabled in debug builds (or when `FERRO_DEV_SECRETS=1` at compile time), never in release builds, and never to
// be enabled by nightly/release workflows. It is a reversible encoding, not encryption: its only purpose is to
// let the account-store round trip run while exercising dev and demo flows whose tokens are worthless. A blob
// written by Windows DPAPI (or by a future Keychain backend) does not carry the dev prefix, so `unprotect`
// fails it loudly instead of producing garbage.

/// Compile-time-only escape hatch for development builds. Release builds must not ship this enabled.
pub(crate) fn dev_secrets_override() -> bool {
    cfg!(debug_assertions) || matches!(option_env!("FERRO_DEV_SECRETS"), Some("1"))
}

const DEV_PREFIX: &[u8] = b"ferro-dev-secret-v1\0";

/// Symmetric position-dependent XOR: obfuscation, not encryption. The point is the format is distinguishable
/// from a real backend's blob and never mistaken for plaintext.
fn dev_xor(data: &[u8]) -> Vec<u8> {
    data.iter()
        .enumerate()
        .map(|(index, byte)| {
            let mut key = 0xcbf2_9ce4_8422_2325u64 ^ (index as u64).wrapping_mul(0x100_0000_01b3);
            key ^= key >> 32;
            byte ^ (key & 0xff) as u8
        })
        .collect()
}

fn dev_encode(data: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(DEV_PREFIX.len() + data.len());
    bytes.extend_from_slice(DEV_PREFIX);
    bytes.extend_from_slice(&dev_xor(data));
    bytes
}

fn dev_decode(data: &[u8]) -> Result<Vec<u8>> {
    if !data.starts_with(DEV_PREFIX) {
        bail!("these accounts were encrypted with Windows DPAPI or a Keychain backend this build can't read; sign in again");
    }
    Ok(dev_xor(&data[DEV_PREFIX.len()..]))
}

pub fn protect(data: &[u8]) -> Result<Vec<u8>> {
    if dev_secrets_override() {
        return Ok(dev_encode(data));
    }
    bail!("macOS keychain-backed secret storage isn't implemented yet (port stream 4)")
}

pub fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
    if dev_secrets_override() {
        return dev_decode(data);
    }
    bail!("these accounts were encrypted with Windows DPAPI or macOS Keychain support is missing; sign in again (port stream 4)")
}

// ---------------------------------------------------------------------------------------------------------------
// OS and hardware strings

/// macOS version as (major, minor, patch), from `kern.osproductversion` ("14.2.1", or "26.x" on newer majors).
/// Missing components are 0.
pub fn os_version() -> (u32, u32, u32) {
    let text = sysctl_string("kern.osproductversion").unwrap_or_default();
    let mut parts = text.split('.').map(|part| part.parse().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0), parts.next().unwrap_or(0))
}

/// CPU marketing name. `machdep.cpu.brand_string` does not exist on Apple Silicon, where the SoC *is* the chip
/// identity, so fall back to the hardware model string (e.g. "Mac14,2" — not marketing, but stable diagnostics).
pub fn cpu_name() -> Option<String> {
    sysctl_string("machdep.cpu.brand_string").or_else(|| sysctl_string("hw.model"))
}

/// GPU names from the IORegistry (`IOAccelerator` entries). On Apple Silicon the GPU is part of the SoC and
/// commonly surfaces as e.g. "Apple M1" or a service class name; an empty list just means "unknown".
pub fn gpu_names() -> Vec<String> {
    gpu_names_ioreg()
}

type CFTypeRef = *const core::ffi::c_void;
type CFStringRef = *const core::ffi::c_void;
type CFMutableDictionaryRef = *mut core::ffi::c_void;
type IoIterator = u32;
type IoService = u32;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceGetMatchingServices(main_port: u32, matching: CFMutableDictionaryRef, existing: *mut IoIterator) -> i32;
    fn IOServiceMatching(name: *const core::ffi::c_char) -> CFMutableDictionaryRef;
    fn IOIteratorNext(iterator: IoIterator) -> IoService;
    fn IOObjectRelease(object: u32) -> i32;
    fn IORegistryEntryCreateCFProperty(entry: u32, key: CFStringRef, allocator: CFTypeRef, options: u32) -> CFTypeRef;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithCString(alloc: CFTypeRef, c_str: *const core::ffi::c_char, encoding: u32) -> CFStringRef;
    fn CFStringGetCString(the_string: CFStringRef, buffer: *mut core::ffi::c_char, buffer_size: isize, encoding: u32) -> bool;
    fn CFRelease(cf: CFTypeRef);
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
}

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

fn cf_string(text: &str) -> Option<CFStringRef> {
    let c = CString::new(text).ok()?;
    let cf = unsafe { CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), K_CF_STRING_ENCODING_UTF8) };
    (!cf.is_null()).then_some(cf)
}

fn cf_string_value(value: CFTypeRef) -> Option<String> {
    if value.is_null() || unsafe { CFGetTypeID(value) != CFStringGetTypeID() } {
        return None;
    }
    let mut buf = [0i8; 256];
    if unsafe { CFStringGetCString(value.cast(), buf.as_mut_ptr(), buf.len() as isize, K_CF_STRING_ENCODING_UTF8) } {
        let text = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().trim().to_string();
        (!text.is_empty()).then_some(text)
    } else {
        None
    }
}

fn gpu_names_ioreg() -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let matching = IOServiceMatching(c"IOAccelerator".as_ptr());
        if matching.is_null() {
            return out;
        }
        // kIOMainPortDefault is 0 on modern macOS.
        let mut iterator: IoIterator = 0;
        if IOServiceGetMatchingServices(0, matching, &mut iterator) != 0 {
            return out; // `matching` is consumed either way
        }
        let keys = ["IOVARendererName", "IOPCIMatch", "model", "IOClass"];
        loop {
            let service = IOIteratorNext(iterator);
            if service == 0 {
                break;
            }
            'name: for key in keys {
                if let Some(key) = cf_string(key) {
                    let value = IORegistryEntryCreateCFProperty(service, key, std::ptr::null(), 0);
                    CFRelease(key.cast());
                    if let Some(name) = cf_string_value(value) {
                        CFRelease(value);
                        // IOClass values like "AppleM2SGXRenderer..." are internal; skip them unless nothing else.
                        if !out.contains(&name) {
                            out.push(name);
                        }
                        break 'name;
                    }
                    if !value.is_null() {
                        CFRelease(value);
                    }
                }
            }
            IOObjectRelease(service);
        }
        IOObjectRelease(iterator);
    }
    out
}

/// Current login name. `getpwuid_r` is the authoritative answer; `$USER` is only the fallback.
pub fn current_username() -> Option<String> {
    unsafe {
        let mut pwd: libc::passwd = std::mem::zeroed();
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let mut buf = vec![0i8; 4096];
        let rc = libc::getpwuid_r(libc::getuid(), &mut pwd, buf.as_mut_ptr(), buf.len(), &mut result);
        if rc == 0 && !result.is_null() && !pwd.pw_name.is_null() {
            let name = std::ffi::CStr::from_ptr(pwd.pw_name).to_string_lossy().trim().to_string();
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    std::env::var("USER").ok().filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exited_process_is_not_running() {
        let mut child = std::process::Command::new("sh").args(["-c", "exit 0"]).spawn().unwrap();
        let pid = child.id();
        let created = process_creation_time(pid).unwrap();
        child.wait().unwrap();
        // Reaped children vanish from the process table entirely.
        assert_eq!(process_creation_time(pid), None);
        assert!(!process_running(pid, created));
        let me = std::process::id();
        assert!(process_running(me, process_creation_time(me).unwrap()));
    }

    #[test]
    fn machine_facts_are_reported() {
        assert!(physical_memory_mb().is_some_and(|mb| mb > 0));
        let (major, minor, _) = os_version();
        assert!(major >= 14, "macOS {major}.{minor} is at least the supported floor");
        assert!(current_username().is_some());
        assert!(cpu_name().is_some());
    }

    #[test]
    fn free_disk_bytes_reports_the_boot_volume() {
        assert!(free_disk_bytes(std::path::Path::new("/")).is_some_and(|b| b > 0));
    }
}
