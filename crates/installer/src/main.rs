#![cfg_attr(windows, windows_subsystem = "windows")]

//! `ferro-setup`: the per-user Win32 installer/uninstaller. macOS installation is a deferred port stream; the
//! binary built there does nothing but explain itself, so the workspace compiles for every target.

#[cfg(windows)]
mod win;

#[cfg(windows)]
fn main() {
    std::process::exit(win::real_main());
}

#[cfg(not(windows))]
fn main() {
    eprintln!("ferro-setup is the Windows installer; there is no installer on this platform yet");
    std::process::exit(1);
}
