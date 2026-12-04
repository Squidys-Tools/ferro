pub mod api;
pub mod auth;
pub mod content;
pub mod core;
pub mod demo;
pub mod download;
pub mod gc;
pub mod icons;
pub mod instance;
pub mod java;
pub mod launch;
pub mod logs;
pub mod meta;
pub mod modrinth;
pub mod mrpack;
pub mod nbt;
pub mod paths;
pub mod rules;
pub mod saves;
pub mod servers;
pub mod settings;
mod win;

pub use crate::core::Core;

pub const LAUNCHER_NAME: &str = "ferro";
pub const LAUNCHER_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const USER_AGENT: &str = concat!("ferro-launcher/", env!("CARGO_PKG_VERSION"));
