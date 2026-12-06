//! Local Minecraft skin library: PNG import, legacy-skin conversion, model detection, selection and 2D previews.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use image::{Rgba, RgbaImage};
use serde::{Deserialize, Serialize};

use crate::meta::write_json;
use crate::paths::Paths;

/// Player arm shape. Slim arms are three texture pixels wide, classic arms four.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SkinModel {
    Classic,
    Slim,
}

impl SkinModel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::Slim => "slim",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkinEntry {
    pub id: String,
    pub name: String,
    /// Bare file name inside `<root>/skins` (always the processed 64x64 PNG).
    pub file: String,
    pub model: SkinModel,
    /// Imported from the legacy 64x32 layout.
    pub legacy: bool,
    pub imported_at: u64,
}

/// `<root>/skins/index.json`. `selected` is account uuid -> skin id.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SkinLibrary {
    pub skins: Vec<SkinEntry>,
    pub selected: HashMap<String, String>,
}

fn dir(paths: &Paths) -> PathBuf {
    paths.root.join("skins")
}

fn index_path(paths: &Paths) -> PathBuf {
    dir(paths).join("index.json")
}

pub fn load(paths: &Paths) -> Result<SkinLibrary> {
    let path = index_path(paths);
    if !path.exists() {
        return Ok(SkinLibrary::default());
    }
    let bytes = std::fs::read(&path)?;
    serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))
}

pub fn save(paths: &Paths, library: &SkinLibrary) -> Result<()> {
    write_json(&index_path(paths), library)
}

fn entry_path(paths: &Paths, entry: &SkinEntry) -> Result<PathBuf> {
    let file = Path::new(&entry.file);
    if file.file_name().is_none_or(|n| n != file.as_os_str()) {
        bail!("invalid skin file name `{}`", entry.file);
    }
    Ok(dir(paths).join(file))
}

fn clean_name(name: &str, fallback: &str) -> String {
    let clean: String = name.trim().chars().take(64).collect();
    let clean = clean.trim();
    if clean.is_empty() { fallback.to_string() } else { clean.to_string() }
}

/// Imports a raw 64x64 or 64x32 skin image, normalises it the way the game does and adds it to the library.
pub fn add_image(paths: &Paths, name: &str, image: &RgbaImage, model: Option<SkinModel>, id: Option<String>) -> Result<(SkinLibrary, SkinEntry)> {
    let legacy = image.height() == 32;
    if image.width() != 64 || (image.height() != 64 && image.height() != 32) {
        bail!("Minecraft skins must be 64x64 PNGs (legacy 64x32 PNGs are converted)");
    }
    let model = model.unwrap_or(if legacy || !detect_slim(image) { SkinModel::Classic } else { SkinModel::Slim });
    let processed = process_skin(image)?;
    let id = id.unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
    let mut library = load(paths)?;
    if library.skins.iter().any(|s| s.id == id) {
        bail!("a skin with id `{id}` already exists");
    }
    let entry = SkinEntry {
        id: id.clone(),
        name: clean_name(name, "Imported skin"),
        file: format!("{id}.png"),
        model,
        legacy,
        imported_at: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs(),
    };
    let out = entry_path(paths, &entry)?;
    std::fs::create_dir_all(out.parent().expect("skin path has a parent"))?;
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(processed).write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)?;
    crate::fs::write_atomic(&out, &png).with_context(|| format!("writing {}", out.display()))?;
    library.skins.push(entry.clone());
    save(paths, &library)?;
    Ok((library, entry))
}

/// Imports a PNG file picked or dropped by the user.
pub fn import(paths: &Paths, path: &Path) -> Result<(SkinLibrary, SkinEntry)> {
    if !path.extension().is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("png")) {
        bail!("{} is not a PNG skin", path.display());
    }
    let meta = std::fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
    if meta.len() > 1024 * 1024 {
        bail!("{} is too large to be a Minecraft skin", path.display());
    }
    let mut reader = image::ImageReader::open(path).with_context(|| format!("opening {}", path.display()))?.with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(64);
    limits.max_image_height = Some(64);
    reader.limits(limits);
    let img = reader.decode().with_context(|| format!("{} is not a 64x64 or 64x32 skin", path.display()))?.to_rgba8();
    let name = path.file_stem().map(|s| s.to_string_lossy()).unwrap_or_default();
    add_image(paths, &name, &img, None, None)
}

pub fn rename(paths: &Paths, skin: &str, name: &str) -> Result<(SkinLibrary, SkinEntry)> {
    let name = clean_name(name, "");
    if name.is_empty() {
        bail!("skin names can't be empty");
    }
    let mut library = load(paths)?;
    let entry = library.skins.iter_mut().find(|s| s.id == skin).with_context(|| format!("unknown skin `{skin}`"))?;
    entry.name = name;
    let entry = entry.clone();
    save(paths, &library)?;
    Ok((library, entry))
}

pub fn set_model(paths: &Paths, skin: &str, model: SkinModel) -> Result<(SkinLibrary, SkinEntry)> {
    let mut library = load(paths)?;
    let entry = library.skins.iter_mut().find(|s| s.id == skin).with_context(|| format!("unknown skin `{skin}`"))?;
    entry.model = model;
    let entry = entry.clone();
    save(paths, &library)?;
    Ok((library, entry))
}

pub fn select(paths: &Paths, account: &str, skin: &str) -> Result<(SkinLibrary, SkinEntry)> {
    let mut library = load(paths)?;
    let entry = library.skins.iter().find(|s| s.id == skin).with_context(|| format!("unknown skin `{skin}`"))?.clone();
    library.selected.insert(account.to_string(), skin.to_string());
    save(paths, &library)?;
    Ok((library, entry))
}

pub fn delete(paths: &Paths, skin: &str) -> Result<(SkinLibrary, SkinEntry)> {
    let mut library = load(paths)?;
    let index = library.skins.iter().position(|s| s.id == skin).with_context(|| format!("unknown skin `{skin}`"))?;
    let entry = library.skins.remove(index);
    library.selected.retain(|_, id| id != skin);
    if let Ok(path) = entry_path(paths, &entry) {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    save(paths, &library)?;
    Ok((library, entry))
}

/// Vanilla's `SkinTextureDownloader.processLegacySkin`: extend 64x32 skins with mirrored left limbs, apply the
/// hat transparency hack, and make every base-layer texel opaque. Modern 64x64 skins keep their overlay alpha.
pub fn process_skin(src: &RgbaImage) -> Result<RgbaImage> {
    if src.width() != 64 || (src.height() != 64 && src.height() != 32) {
        bail!("Minecraft skins must be 64x64 or legacy 64x32 pixels");
    }
    let legacy = src.height() == 32;
    let mut img = RgbaImage::new(64, 64);
    for y in 0..src.height() {
        for x in 0..64 {
            img.put_pixel(x, y, *src.get_pixel(x, y));
        }
    }
    if legacy {
        // (source x/y, offset x/y, width/height); the copy is mirrored horizontally. These are Mojang's own
        // right-leg and right-arm face copies into the modern left-leg and left-arm areas.
        const COPIES: &[(i32, i32, i32, i32, u32, u32)] = &[
            (4, 16, 16, 32, 4, 4),
            (8, 16, 16, 32, 4, 4),
            (0, 20, 24, 32, 4, 12),
            (4, 20, 16, 32, 4, 12),
            (8, 20, 8, 32, 4, 12),
            (12, 20, 16, 32, 4, 12),
            (44, 16, -8, 32, 4, 4),
            (48, 16, -8, 32, 4, 4),
            (40, 20, 0, 32, 4, 12),
            (44, 20, -8, 32, 4, 12),
            (48, 20, -16, 32, 4, 12),
            (52, 20, -8, 32, 4, 12),
        ];
        for &(sx, sy, ox, oy, w, h) in COPIES {
            copy_rect_mirrored(&mut img, sx, sy, ox, oy, w, h);
        }
    }
    set_opaque(&mut img, 0, 0, 32, 16);
    if legacy {
        notch_transparency_hack(&mut img, 32, 0, 64, 32);
    }
    set_opaque(&mut img, 0, 16, 64, 32);
    set_opaque(&mut img, 16, 48, 48, 64);
    Ok(img)
}

fn copy_rect_mirrored(img: &mut RgbaImage, sx: i32, sy: i32, ox: i32, oy: i32, w: u32, h: u32) {
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let src = *img.get_pixel((sx + x) as u32, (sy + y) as u32);
            let dx = sx + ox + (w as i32 - 1 - x);
            let dy = sy + oy + y;
            img.put_pixel(dx as u32, dy as u32, src);
        }
    }
}

/// Legacy hat behaviour: when the whole checked region is opaque, treat it as transparent. The lower half of
/// that region is base skin and is forced opaque again immediately afterwards, so only the hat stays transparent.
fn notch_transparency_hack(img: &mut RgbaImage, x0: u32, y0: u32, x1: u32, y1: u32) {
    for y in y0..y1 {
        for x in x0..x1 {
            if img.get_pixel(x, y).0[3] < 128 {
                return;
            }
        }
    }
    for y in y0..y1 {
        for x in x0..x1 {
            let mut p = *img.get_pixel(x, y);
            p.0[3] = 0;
            img.put_pixel(x, y, p);
        }
    }
}

fn set_opaque(img: &mut RgbaImage, x0: u32, y0: u32, x1: u32, y1: u32) {
    for y in y0..y1 {
        for x in x0..x1 {
            let mut p = *img.get_pixel(x, y);
            p.0[3] = 255;
            img.put_pixel(x, y, p);
        }
    }
}

/// Infers the arm model from pixels a slim skin leaves unused. The PNG itself carries no authoritative model
/// flag, so this is only the initial guess; users can override it.
pub fn detect_slim(img: &RgbaImage) -> bool {
    if img.width() != 64 || img.height() != 64 {
        return false;
    }
    let alpha = |x: u32, y: u32| img.get_pixel(x, y).0[3];
    let any = |x: u32, y: u32, w: u32, h: u32| (y..y + h).any(|yy| (x..x + w).any(|xx| alpha(xx, yy) >= 8));
    // Columns only a classic (4 px wide) arm can use: backs and undersides of both base arms.
    let classic_only = any(54, 20, 2, 12) || any(50, 16, 2, 4) || any(46, 52, 2, 12) || any(42, 48, 2, 4);
    if classic_only {
        return false;
    }
    // The adjacent columns are painted by both models; without any arm paint at all, classic is the safer default.
    any(52, 20, 2, 12) || any(48, 16, 2, 4) || any(44, 52, 2, 12) || any(40, 48, 2, 4)
}

fn alpha_over(dst: Rgba<u8>, src: Rgba<u8>) -> Rgba<u8> {
    let sa = src.0[3] as f32 / 255.0;
    let da = dst.0[3] as f32 / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 0.0 {
        return Rgba([0, 0, 0, 0]);
    }
    let mut out = [0u8; 4];
    for (c, channel) in out.iter_mut().enumerate().take(3) {
        *channel = ((src.0[c] as f32 * sa + dst.0[c] as f32 * da * (1.0 - sa)) / out_a).round() as u8;
    }
    out[3] = (out_a * 255.0).round() as u8;
    Rgba(out)
}

#[allow(clippy::too_many_arguments)]
fn copy_face(dst: &mut RgbaImage, src: &RgbaImage, sx: u32, sy: u32, w: u32, h: u32, dx: u32, dy: u32, blend: bool) {
    for y in 0..h {
        for x in 0..w {
            if dx + x >= dst.width() || dy + y >= dst.height() {
                continue;
            }
            let p = *src.get_pixel(sx + x, sy + y);
            if blend {
                let old = *dst.get_pixel(dx + x, dy + y);
                dst.put_pixel(dx + x, dy + y, alpha_over(old, p));
            } else {
                dst.put_pixel(dx + x, dy + y, p);
            }
        }
    }
}

fn arm_width(model: SkinModel) -> u32 {
    match model {
        SkinModel::Classic => 4,
        SkinModel::Slim => 3,
    }
}

// Arm faces in the standard unwrapped box layout. Depth stays four pixels even on slim arms; the narrower width
// shifts the inner side and back faces left.
fn arm_face(base_x: u32, base_y: u32, width: u32, back: bool) -> (u32, u32) {
    if back { (base_x + 8 + width, base_y + 4) } else { (base_x + 4, base_y + 4) }
}

fn draw_arm(out: &mut RgbaImage, skin: &RgbaImage, model: SkinModel, left: bool, back_view: bool, dx: u32) {
    let width = arm_width(model);
    let (base_x, base_y, overlay_x, overlay_y) = if left { (32, 48, 48, 48) } else { (40, 16, 40, 32) };
    let (sx, sy) = arm_face(base_x, base_y, width, back_view);
    copy_face(out, skin, sx, sy, width, 12, dx, 8, false);
    let (ox, oy) = arm_face(overlay_x, overlay_y, width, back_view);
    copy_face(out, skin, ox, oy, width, 12, dx, 8, true);
}

fn draw_leg(out: &mut RgbaImage, skin: &RgbaImage, left: bool, back_view: bool, dx: u32) {
    let (base_x, base_y, overlay_x, overlay_y) = if left { (16, 48, 0, 48) } else { (0, 16, 0, 32) };
    let bx = base_x + if back_view { 12 } else { 4 };
    copy_face(out, skin, bx, base_y + 4, 4, 12, dx, 20, false);
    let ox = overlay_x + if back_view { 12 } else { 4 };
    copy_face(out, skin, ox, overlay_y + 4, 4, 12, dx, 20, true);
}

/// An orthographic flat elevation (not a perspective render): 16x32 skin pixels, either front or back.
pub fn render_player(skin: &RgbaImage, model: SkinModel, back_view: bool) -> RgbaImage {
    let mut out = RgbaImage::new(16, 32);
    let width = arm_width(model);
    let body_x = 4;
    // In front the character's right side is on the viewer's left; from behind the order reverses.
    let (viewer_left_arm, viewer_right_arm) = if back_view { (true, false) } else { (false, true) };
    draw_arm(&mut out, skin, model, viewer_left_arm, back_view, body_x - width);
    draw_arm(&mut out, skin, model, viewer_right_arm, back_view, body_x + 8);

    let (head_x, hat_x) = if back_view { (24, 56) } else { (8, 40) };
    copy_face(&mut out, skin, head_x, 8, 8, 8, body_x, 0, false);
    copy_face(&mut out, skin, hat_x, 8, 8, 8, body_x, 0, true);

    let body_src = if back_view { 32 } else { 20 };
    copy_face(&mut out, skin, body_src, 20, 8, 12, body_x, 8, false);
    copy_face(&mut out, skin, body_src, 36, 8, 12, body_x, 8, true);

    let (viewer_left_leg, viewer_right_leg) = if back_view { (true, false) } else { (false, true) };
    draw_leg(&mut out, skin, viewer_left_leg, back_view, body_x);
    draw_leg(&mut out, skin, viewer_right_leg, back_view, body_x + 4);
    out
}

/// Front and back elevations side by side in one 32x32 image, at the skin's native texel scale.
pub fn render_preview(skin: &RgbaImage, model: SkinModel) -> RgbaImage {
    let mut out = RgbaImage::new(32, 32);
    let front = render_player(skin, model, false);
    let back = render_player(skin, model, true);
    copy_face(&mut out, &front, 0, 0, 16, 32, 0, 0, false);
    copy_face(&mut out, &back, 0, 0, 16, 32, 16, 0, false);
    out
}

/// The stored 64x64 PNG rendered as a front+back preview.
pub fn preview(paths: &Paths, skin: &str) -> Result<(u32, u32, Vec<u8>)> {
    let library = load(paths)?;
    let entry = library.skins.iter().find(|s| s.id == skin).with_context(|| format!("unknown skin `{skin}`"))?;
    let path = entry_path(paths, entry)?;
    let img = image::open(&path).with_context(|| format!("decoding {}", path.display()))?.to_rgba8();
    let preview = render_preview(&img, entry.model);
    Ok((preview.width(), preview.height(), preview.into_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(r: u8, g: u8, b: u8, a: u8) -> Rgba<u8> {
        Rgba([r, g, b, a])
    }

    #[test]
    fn legacy_conversion_mirrors_right_limbs_into_the_left_side() {
        let mut src = RgbaImage::new(64, 32);
        // Right leg front face starts at (4,20). It becomes the horizontally flipped left-leg front at (20,52).
        src.put_pixel(4, 20, px(255, 0, 0, 255));
        src.put_pixel(5, 20, px(0, 255, 0, 255));
        // Right leg outer side swaps over to the left leg's inner side.
        src.put_pixel(0, 20, px(0, 0, 255, 255));
        // Right arm front becomes left arm front; right arm outer side becomes left arm inner side.
        src.put_pixel(44, 20, px(255, 255, 0, 255));
        src.put_pixel(40, 20, px(0, 255, 255, 255));

        let out = process_skin(&src).unwrap();
        assert_eq!((out.width(), out.height()), (64, 64));
        assert_eq!(*out.get_pixel(23, 52), px(255, 0, 0, 255));
        assert_eq!(*out.get_pixel(22, 52), px(0, 255, 0, 255));
        assert_eq!(*out.get_pixel(27, 52), px(0, 0, 255, 255));
        assert_eq!(*out.get_pixel(39, 52), px(255, 255, 0, 255));
        assert_eq!(*out.get_pixel(43, 52), px(0, 255, 255, 255));
        assert_eq!(out.get_pixel(20, 20).0[3], 255, "base-layer pixels are opaque even when the source was blank");
    }

    #[test]
    fn slim_detection_uses_classic_only_arm_columns() {
        let mut slim = RgbaImage::new(64, 64);
        // Shared right-arm back columns painted, classic-only columns transparent.
        for y in 20..32 {
            slim.put_pixel(52, y, px(10, 20, 30, 255));
            slim.put_pixel(53, y, px(10, 20, 30, 255));
        }
        assert!(detect_slim(&slim));

        let mut classic = slim.clone();
        classic.put_pixel(54, 20, px(10, 20, 30, 255));
        assert!(!detect_slim(&classic));

        assert!(!detect_slim(&RgbaImage::new(64, 64)), "an empty texture defaults to classic");
        assert!(!detect_slim(&RgbaImage::new(64, 32)), "legacy skins are always classic");
    }

    #[test]
    fn preview_draws_front_and_back_at_native_size() {
        let mut skin = RgbaImage::new(64, 64);
        skin.put_pixel(8, 8, px(255, 0, 0, 255));
        skin.put_pixel(24, 8, px(0, 0, 255, 255));
        let preview = render_preview(&skin, SkinModel::Classic);
        assert_eq!((preview.width(), preview.height()), (32, 32));
        assert_eq!(*preview.get_pixel(4, 0), px(255, 0, 0, 255));
        assert_eq!(*preview.get_pixel(20, 0), px(0, 0, 255, 255));
    }

    #[test]
    fn import_refuses_oversized_images_before_decoding() {
        let root = std::env::temp_dir().join(format!("ferro-skins-big-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        let paths = Paths { root: root.clone() };
        let big = root.join("huge.png");
        image::GrayImage::new(4096, 4096).save(&big).unwrap();
        assert!(std::fs::metadata(&big).unwrap().len() < 1024 * 1024, "compresses under the size check");
        assert!(import(&paths, &big).is_err());
        assert!(!root.join("skins").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn library_import_rename_select_and_delete_round_trip() {
        let root = std::env::temp_dir().join(format!("ferro-skins-{}", uuid::Uuid::new_v4().simple()));
        let paths = Paths { root: root.clone() };
        let mut img = RgbaImage::new(64, 64);
        for y in 20..32 {
            for x in 52..54 {
                img.put_pixel(x, y, px(1, 2, 3, 255));
            }
        }
        let (library, entry) = add_image(&paths, "Test skin", &img, None, Some("test-skin".into())).unwrap();
        assert_eq!(entry.model, SkinModel::Slim);
        assert!(root.join("skins").join("test-skin.png").is_file());
        assert_eq!(library.skins.len(), 1);

        let (_, entry) = rename(&paths, "test-skin", "Renamed").unwrap();
        assert_eq!(entry.name, "Renamed");
        let (library, _) = select(&paths, "account", "test-skin").unwrap();
        assert_eq!(library.selected["account"], "test-skin");
        let (w, h, rgba) = preview(&paths, "test-skin").unwrap();
        assert_eq!((w, h, rgba.len()), (32, 32, 32 * 32 * 4));
        let (library, _) = delete(&paths, "test-skin").unwrap();
        assert!(library.skins.is_empty());
        assert!(library.selected.is_empty());
        assert!(!root.join("skins").join("test-skin.png").exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
