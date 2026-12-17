// The payload format and manifest are platform-neutral (the archive is how the payload travels). Everything
// else is the Win32 installer proper; macOS installation is a deferred port stream and gets no stub behavior.
pub mod archive;
pub mod args;
#[cfg(windows)]
pub mod install;
#[cfg(windows)]
mod install_lock;
pub mod manifest;
#[cfg(windows)]
pub mod paths;
#[cfg(windows)]
pub mod processes;
#[cfg(windows)]
pub mod registry;
#[cfg(windows)]
mod restart_manager;
#[cfg(test)]
pub mod testutil;
#[cfg(windows)]
pub mod shortcuts;
#[cfg(windows)]
pub mod ui;
#[cfg(windows)]
pub mod util;
#[cfg(windows)]
pub mod winfs;

use anyhow::{Result, bail};

use crate::archive::PayloadEntry;

static PAYLOAD: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/payload.bin"));

pub fn payload_entries() -> Result<Vec<PayloadEntry>> {
    let entries = archive::decode(PAYLOAD).map_err(anyhow::Error::msg)?;
    if entries.is_empty() {
        bail!("this setup executable contains no payload; build it with scripts/release.ps1");
    }
    Ok(entries)
}

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
