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
    pub backup_count: usize,
    pub backup_size: u64,
    pub backups: Vec<Backup>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Backup {
    /// File name in `backups/`; also the id.
    pub name: String,
    pub size: u64,
    /// Unix seconds the zip last changed.
    pub created: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RestoreMode {
    Copy,
    Replace,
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

/// The `<date time>` suffix `backup_world` uses: `2026-12-03 22-41-05`.
fn valid_stamp(stamp: &str) -> bool {
    let b = stamp.as_bytes();
    b.len() == 19
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 | 13 | 16 => *c == b'-',
            10 => *c == b' ',
            _ => c.is_ascii_digit(),
        })
}

/// The world a backup zip belongs to, from its `<world> <date time>.zip` name.
fn backup_owner(file_name: &str) -> Option<&str> {
    let stem = file_name.strip_suffix(".zip")?;
    if stem.len() <= 20 {
        return None;
    }
    let (world, rest) = stem.split_at_checked(stem.len() - 20)?;
    (rest.starts_with(' ') && valid_stamp(&rest[1..])).then_some(world)
}

/// Backup zips with their owner world, newest first.
fn backup_list(instance: &Instance) -> Vec<(String, Backup)> {
    let Ok(entries) = std::fs::read_dir(backups_dir(instance)) else { return vec![] };
    let mut out: Vec<(String, Backup)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let owner = backup_owner(&name)?.to_string();
            let meta = e.metadata().ok()?;
            meta.is_file().then(|| (owner, Backup { name, size: meta.len(), created: unix(meta.modified()) }))
        })
        .collect();
    out.sort_by(|a, b| b.1.name.cmp(&a.1.name));
    out
}

/// Worlds, most recently played first.
pub fn worlds(instance: &Instance) -> Vec<World> {
    let Ok(entries) = std::fs::read_dir(saves(instance)) else { return vec![] };
    let backup_files = backup_list(instance);
    let mut out: Vec<World> = entries
        .flatten()
        .filter(|e| e.path().join("level.dat").is_file())
        .map(|e| {
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            let backups: Vec<Backup> = backup_files.iter().filter(|(owner, _)| owner == &name).map(|(_, b)| b.clone()).collect();
            World {
                backup_count: backups.len(),
                backup_size: backups.iter().map(|b| b.size).sum(),
                backups,
                name,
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

fn plain_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\']) && name != "." && name != ".."
}

/// The file or folder for a world or screenshot name. Names come from the UI, so anything that isn't a plain
/// existing entry of the right folder is refused.
pub fn resolve(instance: &Instance, kind: Kind, name: &str) -> Result<PathBuf> {
    if !plain_name(name) {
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

fn resolve_backup(instance: &Instance, world: &str, name: &str) -> Result<PathBuf> {
    if !plain_name(world) || !plain_name(name) || backup_owner(name) != Some(world) {
        bail!("bad backup `{name}` for world `{world}`");
    }
    let path = backups_dir(instance).join(name);
    if !path.is_file() {
        bail!("no backup `{name}` for {world} in {}", instance.config.name);
    }
    Ok(path)
}

/// Checks every entry before anything is extracted: paths must stay inside one top-level world folder, and that
/// folder must contain `level.dat` (otherwise this isn't a world backup at all).
fn validate_backup_zip(path: &Path, world: &str) -> Result<()> {
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file).with_context(|| format!("reading {}", path.display()))?;
    let mut has_level = false;
    for i in 0..zip.len() {
        let entry = zip.by_index(i)?;
        let name = entry.name()?.into_owned();
        let Some(enclosed) = entry.enclosed_name() else {
            bail!("backup entry `{name}` would escape the world folder");
        };
        let mut parts = enclosed.components();
        let root = parts.next().map(|c| c.as_os_str());
        if root != Some(std::ffi::OsStr::new(world)) {
            bail!("backup entry `{name}` is outside the `{world}` world folder");
        }
        let rest: Vec<_> = parts.collect();
        if rest.len() == 1 && rest[0].as_os_str() == "level.dat" && !entry.is_dir() {
            has_level = true;
        }
    }
    if !has_level {
        bail!("{} isn't a backup of the world `{world}` (no `{world}/level.dat` inside)", path.display());
    }
    Ok(())
}

fn extract_backup_zip(path: &Path, world: &str, staging: &Path) -> Result<()> {
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file).with_context(|| format!("reading {}", path.display()))?;
    std::fs::create_dir_all(staging)?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let Some(enclosed) = entry.enclosed_name() else {
            bail!("backup entry {} would escape the world folder", entry.name()?);
        };
        let mut parts = enclosed.components();
        if parts.next().map(|c| c.as_os_str()) != Some(std::ffi::OsStr::new(world)) {
            bail!("backup entry {} is outside the `{world}` world folder", entry.name()?);
        }
        let mut target = staging.to_path_buf();
        for part in parts {
            target.push(part.as_os_str());
        }
        if target == staging {
            continue;
        }
        if entry.is_dir() {
            std::fs::create_dir_all(&target)?;
        } else {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut out = std::fs::File::create(&target).with_context(|| format!("creating {}", target.display()))?;
            std::io::copy(&mut entry, &mut out).with_context(|| format!("extracting {}", target.display()))?;
        }
    }
    Ok(())
}

fn unique_restore_name(dir: &Path, world: &str) -> Result<String> {
    for n in 0..1000 {
        let name = if n == 0 { format!("{world} restored") } else { format!("{world} restored {}", n + 1) };
        if !dir.join(&name).exists() {
            return Ok(name);
        }
    }
    bail!("too many restored copies of `{world}`")
}

/// Restores a backup zip. `Copy` extracts it as a new `<world> restored` folder (numbered when that exists);
/// `Replace` first moves the current world folder to the Recycle Bin, then puts the backup in its place. Returns
/// the folder name the backup was restored as.
pub fn restore_backup(instance: &Instance, world: &str, backup: &str, mode: RestoreMode) -> Result<String> {
    if !plain_name(world) {
        bail!("bad world name `{world}`");
    }
    if mode == RestoreMode::Replace {
        resolve(instance, Kind::World, world)?;
    }
    let zip_path = resolve_backup(instance, world, backup)?;
    validate_backup_zip(&zip_path, world)?;
    let dir = saves(instance);
    let staging = dir.join(format!(".restore-{}", uuid::Uuid::new_v4().simple()));
    if let Err(e) = extract_backup_zip(&zip_path, world, &staging) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    let name = match mode {
        RestoreMode::Copy => unique_restore_name(&dir, world)?,
        RestoreMode::Replace => world.to_string(),
    };
    let target = dir.join(&name);
    if mode == RestoreMode::Replace
        && let Err(e) = crate::sys::recycle(&target)
    {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&staging, &target) {
        let _ = std::fs::remove_dir_all(&staging);
        bail!("couldn't move the restored world into place: {e}");
    }
    Ok(name)
}

pub fn delete_backup(instance: &Instance, world: &str, name: &str) -> Result<()> {
    crate::sys::recycle(&resolve_backup(instance, world, name)?)
}

/// Local date and time as `2026-12-03 22-41-05`, safe for a file name.
#[cfg(windows)]
fn chrono_like_stamp() -> String {
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let t = unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        t
    };
    format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// Local date and time as `2026-12-03 22-41-05`, safe for a file name.
#[cfg(unix)]
fn chrono_like_stamp() -> String {
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() {
            // Essentially unreachable; a zeroed tm formats as 1900-01-00, which is still a valid unique-ish stamp.
            tm = std::mem::zeroed();
        }
        format!(
            "{:04}-{:02}-{:02} {:02}-{:02}-{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    }
}

pub fn delete(instance: &Instance, kind: Kind, name: &str) -> Result<()> {
    crate::sys::recycle(&resolve(instance, kind, name)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instance::{InstanceConfig, JavaSettings, Loader};
    use std::path::Path;

    fn instance() -> Instance {
        let dir = std::env::temp_dir().join(format!("ferro-saves-{}", uuid::Uuid::new_v4().simple()));
        let config = InstanceConfig { name: "t".into(), minecraft: "1".into(), loader: Loader::Vanilla, java: JavaSettings::default(), window: None, modpack: None, group: None, created: 0 };
        Instance { id: "t".into(), dir, config }
    }

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        for (name, bytes) in entries {
            zip.start_file(*name, options).unwrap();
            std::io::Write::write_all(&mut zip, bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    fn backup_name(path: &Path) -> String {
        path.file_name().unwrap().to_string_lossy().into_owned()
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
        let with_backup = worlds(&inst);
        assert_eq!((with_backup[0].backup_count, with_backup[0].backup_size > 0, with_backup[0].backups.len()), (1, true, 1));
        let mut zip = zip::ZipArchive::new(std::fs::File::open(&zip_path).unwrap()).unwrap();
        let mut names: Vec<String> = (0..zip.len()).map(|i| zip.by_index(i).unwrap().name().unwrap().to_string()).collect();
        names.sort();
        assert_eq!(names, ["My World/level.dat", "My World/region/", "My World/region/r.0.0.mca"]);
        std::fs::remove_dir_all(&inst.dir).unwrap();
    }

    #[test]
    fn restores_a_backup_as_a_new_world() {
        let inst = instance();
        let world = inst.game_dir().join("saves").join("My World");
        std::fs::create_dir_all(&world).unwrap();
        std::fs::write(world.join("level.dat"), b"before").unwrap();
        let backup = backup_name(&backup_world(&inst, "My World").unwrap());
        std::fs::write(world.join("level.dat"), b"after").unwrap();
        std::fs::write(world.join("newer.txt"), b"after").unwrap();

        let first = restore_backup(&inst, "My World", &backup, RestoreMode::Copy).unwrap();
        assert_eq!(first, "My World restored");
        let copy = world.parent().unwrap().join(&first);
        assert_eq!(std::fs::read(copy.join("level.dat")).unwrap(), b"before");
        assert!(!copy.join("newer.txt").exists());
        let second = restore_backup(&inst, "My World", &backup, RestoreMode::Copy).unwrap();
        assert_eq!(second, "My World restored 2");
        assert!(world.parent().unwrap().join(second).join("level.dat").is_file());
        std::fs::remove_dir_all(&inst.dir).unwrap();
    }

    #[test]
    fn replacing_a_world_restores_the_backup() {
        let inst = instance();
        let world = inst.game_dir().join("saves").join("My World");
        std::fs::create_dir_all(&world).unwrap();
        std::fs::write(world.join("level.dat"), b"before").unwrap();
        let backup = backup_name(&backup_world(&inst, "My World").unwrap());
        std::fs::write(world.join("level.dat"), b"after").unwrap();
        std::fs::write(world.join("newer.txt"), b"after").unwrap();

        let name = restore_backup(&inst, "My World", &backup, RestoreMode::Replace).unwrap();
        assert_eq!(name, "My World");
        assert_eq!(std::fs::read(world.join("level.dat")).unwrap(), b"before");
        assert!(!world.join("newer.txt").exists());
        std::fs::remove_dir_all(&inst.dir).unwrap();
    }

    #[test]
    fn restore_refuses_traversal_and_non_world_zips() {
        let inst = instance();
        let backups = inst.game_dir().join("backups");
        let traversal = backups.join("My World 2026-01-01 00-00-00.zip");
        write_zip(&traversal, &[("My World/level.dat", b"level"), ("My World/../../evil.txt", b"evil")]);
        let err = restore_backup(&inst, "My World", backup_name(&traversal).as_str(), RestoreMode::Copy).unwrap_err();
        assert!(err.to_string().contains("escape"), "{err}");
        assert!(!inst.game_dir().join("evil.txt").exists());
        assert!(!inst.game_dir().join("saves").join("My World restored").exists());

        let not_world = backups.join("My World 2026-01-01 00-00-01.zip");
        write_zip(&not_world, &[("My World/readme.txt", b"not a world")]);
        let err = restore_backup(&inst, "My World", backup_name(&not_world).as_str(), RestoreMode::Copy).unwrap_err();
        assert!(err.to_string().contains("level.dat"), "{err}");
        std::fs::remove_dir_all(&inst.dir).unwrap();
    }

    #[test]
    fn backup_names_with_wide_characters_are_ignored_not_split() {
        assert_eq!(backup_owner("2026-12-03 22-41-05界界界界界界界界.zip"), None);
        assert_eq!(backup_owner("Wörld ✨ 2026-12-03 22-41-05.zip"), Some("Wörld ✨"));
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
