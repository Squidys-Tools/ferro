pub mod archive;
pub mod args;
pub mod install;
mod install_lock;
pub mod manifest;
pub mod paths;
pub mod processes;
pub mod registry;
mod restart_manager;
pub mod shortcuts;
pub mod ui;
pub mod util;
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
