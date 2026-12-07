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

pub fn running_processes_using(exe: &Path) -> Result<Vec<u32>> {
    Ok(running_processes_using_any(&[exe])?
        .into_iter()
        .map(|(_, pid)| pid)
        .collect())
}

pub fn running_processes_using_any(exes: &[&Path]) -> Result<Vec<(usize, u32)>> {
    let mut out = Vec::new();
    for (pid, image) in process_images()? {
        for (index, exe) in exes.iter().enumerate() {
            if same_process_path(&image, exe) {
                out.push((index, pid));
            }
        }
    }
    Ok(out)
}

pub fn running_processes_under(root: &Path) -> Result<Vec<(u32, std::path::PathBuf)>> {
    Ok(process_images()?
        .into_iter()
        .filter(|(_, image)| process_path_is_within(image, root))
        .collect())
}

fn process_images() -> Result<Vec<(u32, std::path::PathBuf)>> {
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
        if let Some(image) = process_image(entry.th32ProcessID) {
            out.push((entry.th32ProcessID, image));
        }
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
