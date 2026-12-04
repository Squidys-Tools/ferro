//! Project icons. Downloaded once into `<root>/cache/icons`, then decoded (PNG, WebP, JPEG, GIF) and scaled to the
//! square size the UI asks for, so the UI only ever deals with raw RGBA.

use anyhow::{Result, bail};
use image::imageops::FilterType;
use sha1::{Digest, Sha1};

use crate::paths::Paths;

const MAX_BYTES: usize = 4 * 1024 * 1024;

/// `size` x `size` pixels, RGBA8, straight alpha.
pub struct Icon {
    pub size: u32,
    pub rgba: Vec<u8>,
}

pub async fn load(http: &reqwest::Client, paths: &Paths, url: &str, size: u32) -> Result<Icon> {
    if !url.starts_with("https://") {
        bail!("icon url must be https");
    }
    let size = size.clamp(16, 256);
    let path = paths.root.join("cache").join("icons").join(hex::encode(Sha1::digest(url.as_bytes())));
    let bytes = match tokio::fs::read(&path).await {
        Ok(b) => b,
        Err(_) => {
            let b = http.get(url).send().await?.error_for_status()?.bytes().await?;
            if b.len() > MAX_BYTES {
                bail!("icon is too large ({} bytes)", b.len());
            }
            tokio::fs::create_dir_all(path.parent().expect("cache path has a parent")).await?;
            tokio::fs::write(&path, &b).await?;
            b.to_vec()
        }
    };
    tokio::task::spawn_blocking(move || decode(&bytes, size)).await?
}

pub(crate) fn decode(bytes: &[u8], size: u32) -> Result<Icon> {
    let img = image::load_from_memory(bytes)?;
    // Fit inside the square keeping the aspect ratio, centred on a transparent background.
    let fitted = img.resize(size, size, FilterType::Lanczos3).to_rgba8();
    let mut square = image::RgbaImage::new(size, size);
    let (x, y) = ((size - fitted.width()) / 2, (size - fitted.height()) / 2);
    image::imageops::overlay(&mut square, &fitted, x.into(), y.into());
    Ok(Icon { size, rgba: square.into_raw() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_and_fits_non_square_images() {
        let mut png = Vec::new();
        let img = image::RgbaImage::from_pixel(40, 20, image::Rgba([255, 0, 0, 255]));
        image::DynamicImage::ImageRgba8(img).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let icon = decode(&png, 32).unwrap();
        assert_eq!(icon.rgba.len(), 32 * 32 * 4);
        let alpha = |x: usize, y: usize| icon.rgba[(y * 32 + x) * 4 + 3];
        assert_eq!(alpha(16, 16), 255, "centre is the image");
        assert_eq!(alpha(16, 1), 0, "letterboxed top is transparent");
    }
}
