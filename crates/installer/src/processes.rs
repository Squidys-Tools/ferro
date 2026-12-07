use std::path::Path;

use anyhow::{Context, Result, bail};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};

use crate::paths::{process_path_is_within, same_process_path};
use crate::util::string_from_wide;

#[derive(Clone, Debug)]
pub(crate) struct ProcessEntry {
    pub(crate) pid: u32,
    pub(crate) parent_pid: u32,
    /// None means the process exists but this logon session may not query its image path.
    /// That is expected for a same-user process in another terminal session: the process
    /// snapshot is machine-wide even though its process object can deny cross-session access.
    pub(crate) image: Option<std::path::PathBuf>,
}

pub fn running_processes_using(exe: &Path) -> Result<Vec<u32>> {
    Ok(running_processes_using_any(&[exe])?
        .into_iter()
        .map(|(_, pid)| pid)
        .collect())
}

pub fn running_processes_using_any(exes: &[&Path]) -> Result<Vec<(usize, u32)>> {
    let mut out = Vec::new();
    for entry in scan_processes()? {
        let Some(image) = entry.image else {
            continue;
        };
        for (index, exe) in exes.iter().enumerate() {
            if same_process_path(&image, exe) {
                out.push((index, entry.pid));
            }
        }
    }
    Ok(out)
}

pub fn running_processes_under(root: &Path) -> Result<Vec<(u32, std::path::PathBuf)>> {
    Ok(scan_processes()?
        .into_iter()
        .filter_map(|entry| {
            entry
                .image
                .filter(|image| process_path_is_within(image, root))
                .map(|image| (entry.pid, image))
        })
        .collect())
}

pub(crate) fn scan_processes() -> Result<Vec<ProcessEntry>> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error()).context("couldn't list running processes");
    }
    let snapshot = Handle(snapshot);

    let mut out = Vec::new();
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut has_entry = unsafe { Process32FirstW(snapshot.0, &mut entry) } != 0;
    while has_entry {
        out.push(ProcessEntry {
            pid: entry.th32ProcessID,
            parent_pid: entry.th32ParentProcessID,
            image: process_image(entry.th32ProcessID),
        });
        has_entry = unsafe { Process32NextW(snapshot.0, &mut entry) } != 0;
    }
    Ok(out)
}

pub fn refuse_if_running(exe: &Path) -> Result<()> {
    let running = running_processes_using(exe)?;
    if running.is_empty() {
        return Ok(());
    }
    bail!(
        "Ferro is currently running from this installation ({}). Close ferro-ui.exe, then run setup again.",
        exe.display()
    );
}

fn process_image(pid: u32) -> Option<std::path::PathBuf> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    let process = Handle(process);
    let mut buffer = vec![0u16; 1024];
    let mut len = buffer.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, buffer.as_mut_ptr(), &mut len)
    };
    if ok == 0 || len == 0 {
        return None;
    }
    Some(std::path::PathBuf::from(unsafe {
        string_from_wide(buffer.as_ptr())
    }))
}

struct Handle(windows_sys::Win32::Foundation::HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_scan_reports_the_parent_pid() {
        let ping = std::path::PathBuf::from(std::env::var_os("windir").unwrap())
            .join("System32")
            .join("ping.exe");
        let mut child = std::process::Command::new(ping)
            .args(["127.0.0.1", "-n", "5"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let entries = scan_processes().unwrap();
        let _ = child.kill();
        child.wait().unwrap();

        let entry = entries
            .iter()
            .find(|entry| entry.pid == pid)
            .expect("the process snapshot should include the child");
        assert_eq!(entry.parent_pid, std::process::id());
    }
}
