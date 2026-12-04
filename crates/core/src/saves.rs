//! Worlds and screenshots inside an instance: listing them, thumbnails for the UI, world backups, and deleting
//! (to the Recycle Bin, so it can be undone).

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use image::imageops::FilterType;
use serde::Serialize;

use crate::instance::Instance;

#[derive(Debug, Clone, Serialize)]
pub struct World {
    /// Folder name under `saves/`; also the id.
    pub name: String,
    pub size: u64,
    /// Unix seconds `level.dat` last changed, i.e. when it was last played.
    pub last_played: u64,
    pub has_icon: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Screenshot {
    pub name: String,
    pub size: u64,
    pub taken: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    World,
    Screenshot,
}

fn saves(instance: &Instance) -> PathBuf {
    instance.game_dir().join("saves")
}

fn screenshots(instance: &Instance) -> PathBuf {
    instance.game_dir().join("screenshots")
}

pub fn backups_dir(instance: &Instance) -> PathBuf {
    instance.game_dir().join("backups")
}

fn unix(t: std::io::Result<std::time::SystemTime>) -> u64 {
    t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

fn dir_size(dir: &Path) -> u64 {
    walkdir::WalkDir::new(dir).into_iter().flatten().filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).sum()
}

/// Worlds, most recently played first.
pub fn worlds(instance: &Instance) -> Vec<World> {
    let Ok(entries) = std::fs::read_dir(saves(instance)) else { return vec![] };
    let mut out: Vec<World> = entries
        .flatten()
        .filter(|e| e.path().join("level.dat").is_file())
        .map(|e| {
            let path = e.path();
            World {
                name: e.file_name().to_string_lossy().into_owned(),
                size: dir_size(&path),
                last_played: unix(std::fs::metadata(path.join("level.dat")).and_then(|m| m.modified())),
                has_icon: path.join("icon.png").is_file(),
            }
        })
        .collect();
    out.sort_by_key(|w| std::cmp::Reverse(w.last_played));
    out
}

/// Screenshots, newest first.
pub fn screenshots_list(instance: &Instance) -> Vec<Screenshot> {
    let Ok(entries) = std::fs::read_dir(screenshots(instance)) else { return vec![] };
    let mut out: Vec<Screenshot> = entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().to_lowercase().ends_with(".png"))
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            Some(Screenshot { name: e.file_name().to_string_lossy().into_owned(), size: meta.len(), taken: unix(meta.modified()) })
        })
        .collect();
    // Names are timestamps, so they sort the same way and don't depend on file times.
    out.sort_by(|a, b| b.name.cmp(&a.name));
    out
}

/// The file or folder for a world or screenshot name. Names come from the UI, so anything that isn't a plain
/// existing entry of the right folder is refused.
pub fn resolve(instance: &Instance, kind: Kind, name: &str) -> Result<PathBuf> {
    if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
        bail!("bad name `{name}`");
    }
    let path = match kind {
        Kind::World => saves(instance).join(name),
        Kind::Screenshot => screenshots(instance).join(name),
    };
    let ok = match kind {
        Kind::World => path.join("level.dat").is_file(),
        Kind::Screenshot => path.is_file(),
    };
    if !ok {
        bail!("no {} named `{name}` in {}", if kind == Kind::World { "world" } else { "screenshot" }, instance.config.name);
    }
    Ok(path)
}

/// `width` x `height` RGBA, cropped to fill (no letterboxing). Worlds use their `icon.png`.
pub fn thumbnail(instance: &Instance, kind: Kind, name: &str, width: u32, height: u32) -> Result<Vec<u8>> {
    let path = resolve(instance, kind, name)?;
    let file = if kind == Kind::World { path.join("icon.png") } else { path };
    let img = image::open(&file).with_context(|| format!("reading {}", file.display()))?;
    let (w, h) = (width.clamp(16, 512), height.clamp(16, 512));
    Ok(img.resize_to_fill(w, h, FilterType::Triangle).to_rgba8().into_raw())
}

/// Zips a world into `backups/<world> <date time>.zip` and returns the file.
pub fn backup_world(instance: &Instance, name: &str) -> Result<PathBuf> {
    let world = resolve(instance, Kind::World, name)?;
    let dir = backups_dir(instance);
    std::fs::create_dir_all(&dir)?;
    let stamp = chrono_like_stamp();
    let out = dir.join(format!("{name} {stamp}.zip"));
    let tmp = out.with_extension("zip.tmp");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?);
    let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for entry in walkdir::WalkDir::new(&world).into_iter().flatten() {
        let rel = entry.path().strip_prefix(&world)?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        // The world folder itself is the top level of the zip, as Minecraft expects when restoring.
        let inside = format!("{name}/{}", rel.to_string_lossy().replace('\\', "/"));
        if entry.file_type().is_dir() {
            zip.add_directory(inside, options)?;
        } else if entry.file_name() != "session.lock" {
            zip.start_file(inside, options)?;
            zip.write_all(&std::fs::read(entry.path())?)?;
        }
    }
    zip.finish()?;
    std::fs::rename(&tmp, &out)?;
    Ok(out)
}

/// Local date and time as `2026-12-03 22-41-05`, safe for a file name.
fn chrono_like_stamp() -> String {
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let t = unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        t
    };
    format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

pub fn delete(instance: &Instance, kind: Kind, name: &str) -> Result<()> {
    crate::win::recycle(&resolve(instance, kind, name)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instance::{InstanceConfig, JavaSettings, Loader};

    fn instance() -> Instance {
        let dir = std::env::temp_dir().join(format!("ferro-saves-{}", uuid::Uuid::new_v4().simple()));
        let config = InstanceConfig { name: "t".into(), minecraft: "1".into(), loader: Loader::Vanilla, java: JavaSettings::default(), window: None, modpack: None, group: None, created: 0 };
        Instance { id: "t".into(), dir, config }
    }

    #[test]
    fn lists_worlds_and_backs_them_up() {
        let inst = instance();
        let world = inst.game_dir().join("saves").join("My World");
        std::fs::create_dir_all(world.join("region")).unwrap();
        std::fs::write(world.join("level.dat"), b"level").unwrap();
        std::fs::write(world.join("region").join("r.0.0.mca"), b"chunks").unwrap();
        std::fs::create_dir_all(inst.game_dir().join("saves").join("not a world")).unwrap();
        let list = worlds(&inst);
        assert_eq!(list.len(), 1);
        assert_eq!((list[0].name.as_str(), list[0].size, list[0].has_icon), ("My World", 11, false));

        let zip_path = backup_world(&inst, "My World").unwrap();
        let mut zip = zip::ZipArchive::new(std::fs::File::open(&zip_path).unwrap()).unwrap();
        let mut names: Vec<String> = (0..zip.len()).map(|i| zip.by_index(i).unwrap().name().unwrap().to_string()).collect();
        names.sort();
        assert_eq!(names, ["My World/level.dat", "My World/region/", "My World/region/r.0.0.mca"]);
        std::fs::remove_dir_all(&inst.dir).unwrap();
    }

    #[test]
    fn refuses_paths_outside_the_folders() {
        let inst = instance();
        for bad in ["..", "../x", "a\\b", ""] {
            assert!(resolve(&inst, Kind::Screenshot, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn thumbnails_fill_the_requested_size() {
        let inst = instance();
        let dir = inst.game_dir().join("screenshots");
        std::fs::create_dir_all(&dir).unwrap();
        image::RgbaImage::from_pixel(64, 20, image::Rgba([10, 20, 30, 255])).save(dir.join("a.png")).unwrap();
        assert_eq!(screenshots_list(&inst)[0].name, "a.png");
        assert_eq!(thumbnail(&inst, Kind::Screenshot, "a.png", 32, 18).unwrap().len(), 32 * 18 * 4);
        std::fs::remove_dir_all(&inst.dir).unwrap();
    }
}
