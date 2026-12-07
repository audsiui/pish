use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

use crate::paths::PishPaths;
use crate::turn::ImageData;

/// Where an image the model was shown lives on disk, so a restored session can
/// replay the same pixels instead of a dead `[image attached]` marker.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StoredImage {
    pub mime: String,
    pub path: String,
}

pub const MAX_IMAGE_SIDE: u32 = 2048;
pub const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
const FALLBACK_IMAGE_SIDE: u32 = 1536;

fn fit(width: u32, height: u32, max_side: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= max_side {
        return (width, height);
    }
    let scale = max_side as f64 / longest as f64;
    (
        ((width as f64 * scale).round() as u32).max(1),
        ((height as f64 * scale).round() as u32).max(1),
    )
}

fn resize_to(image: &image::DynamicImage, width: u32, height: u32) -> image::DynamicImage {
    image::DynamicImage::ImageRgba8(image::imageops::resize(
        image,
        width,
        height,
        image::imageops::FilterType::Lanczos3,
    ))
}

fn encode_png(image: &image::DynamicImage) -> Result<Vec<u8>> {
    let mut buffer = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut buffer, image::ImageFormat::Png)
        .context("PNG 编码失败")?;
    Ok(buffer.into_inner())
}

fn encode_jpeg(image: &image::DynamicImage, quality: u8) -> Result<Vec<u8>> {
    let rgb = image.to_rgb8();
    let (width, height) = rgb.dimensions();
    let mut buffer = std::io::Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buffer, quality)
        .encode(rgb.as_raw(), width, height, image::ExtendedColorType::Rgb8)
        .context("JPEG 编码失败")?;
    Ok(buffer.into_inner())
}

/// Decode, downscale and re-encode one image so it always fits the provider's
/// per-image byte budget. A format the decoder cannot read is an error, never a
/// silent pass-through of the original bytes.
pub fn prepare_image(image: ImageData) -> Result<ImageData> {
    let format =
        image::guess_format(&image.data).map_err(|err| anyhow::anyhow!("图片解码失败: {err}"))?;
    let mut decoded = image::load_from_memory_with_format(&image.data, format)
        .map_err(|err| anyhow::anyhow!("图片解码失败: {err}"))?;
    if decoded.width() == 0 || decoded.height() == 0 {
        bail!("图片解码失败: 宽高为 0");
    }
    let (width, height) = fit(decoded.width(), decoded.height(), MAX_IMAGE_SIDE);
    if (width, height) != (decoded.width(), decoded.height()) {
        decoded = resize_to(&decoded, width, height);
    }

    if decoded.color().has_alpha() {
        let png = encode_png(&decoded)?;
        if png.len() <= MAX_IMAGE_BYTES {
            return Ok(ImageData {
                mime: "image/png".to_string(),
                data: png,
            });
        }
    }

    for quality in [85u8, 75u8] {
        let jpeg = encode_jpeg(&decoded, quality)?;
        if jpeg.len() <= MAX_IMAGE_BYTES {
            return Ok(ImageData {
                mime: "image/jpeg".to_string(),
                data: jpeg,
            });
        }
    }

    let (width, height) = fit(decoded.width(), decoded.height(), FALLBACK_IMAGE_SIDE);
    if (width, height) != (decoded.width(), decoded.height()) {
        decoded = resize_to(&decoded, width, height);
        let jpeg = encode_jpeg(&decoded, 80)?;
        if jpeg.len() <= MAX_IMAGE_BYTES {
            return Ok(ImageData {
                mime: "image/jpeg".to_string(),
                data: jpeg,
            });
        }
    }

    bail!("图片压缩后仍超过 {} MiB", MAX_IMAGE_BYTES / (1024 * 1024))
}

pub fn prepare_images(images: &[ImageData]) -> Result<Vec<ImageData>> {
    images
        .iter()
        .map(|image| {
            prepare_image(ImageData {
                mime: image.mime.clone(),
                data: image.data.clone(),
            })
        })
        .collect()
}

fn image_dir(attachments_dir: &Path, session_id: &str) -> PathBuf {
    attachments_dir.join(session_id).join("images")
}

pub fn save_prepared_images(
    paths: &PishPaths,
    session_id: &str,
    images: &[ImageData],
) -> Result<Vec<StoredImage>> {
    if images.is_empty() {
        return Ok(Vec::new());
    }
    let dir = image_dir(&paths.attachments, session_id);
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("创建图片附件目录失败: {}", dir.display()))?;
    crate::paths::restrict_dir(&dir);
    let mut stored = Vec::with_capacity(images.len());
    for image in images {
        let extension = match image.mime.as_str() {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            other => bail!("不支持的图片类型: {other}"),
        };
        let path = dir.join(format!("{}.{extension}", uuid::Uuid::new_v4()));
        crate::paths::write_private(&path, &image.data)
            .with_context(|| format!("写入图片附件失败: {}", path.display()))?;
        stored.push(StoredImage {
            mime: image.mime.clone(),
            path: path.display().to_string(),
        });
    }
    Ok(stored)
}

pub fn save_images(
    paths: &PishPaths,
    session_id: &str,
    images: &[ImageData],
) -> Result<Vec<StoredImage>> {
    let prepared = prepare_images(images)?;
    save_prepared_images(paths, session_id, &prepared)
}

/// Read the images attached to one stored message. Paths are confined to the
/// session's image directory; anything else is refused.
pub fn load_images(
    attachments_dir: &Path,
    session_id: &str,
    json: Option<&str>,
) -> Result<Vec<ImageData>> {
    let Some(json) = json else {
        return Ok(Vec::new());
    };
    if json.trim().is_empty() {
        return Ok(Vec::new());
    }
    let stored: Vec<StoredImage> = serde_json::from_str(json).context("解析图片附件失败")?;
    if stored.is_empty() {
        return Ok(Vec::new());
    }
    let expected = image_dir(attachments_dir, session_id);
    let expected = expected
        .canonicalize()
        .with_context(|| format!("图片附件目录不存在: {}", expected.display()))?;
    let mut images = Vec::with_capacity(stored.len());
    for item in stored {
        let path = PathBuf::from(&item.path);
        let canonical = path
            .canonicalize()
            .with_context(|| format!("图片附件不存在: {}", item.path))?;
        if !canonical.starts_with(&expected) {
            bail!("图片附件路径越界: {}", item.path);
        }
        let data = std::fs::read(&canonical)
            .with_context(|| format!("读取图片附件失败: {}", item.path))?;
        images.push(ImageData {
            mime: item.mime,
            data,
        });
    }
    Ok(images)
}

/// Best-effort cleanup; a missing file is not an error.
pub fn delete_images(paths: &PishPaths, session_id: &str, stored: &[StoredImage]) {
    let expected = image_dir(&paths.attachments, session_id);
    let expected = match expected.canonicalize() {
        Ok(dir) => dir,
        Err(_) => return,
    };
    for item in stored {
        let path = PathBuf::from(&item.path);
        if let Ok(canonical) = path.canonicalize()
            && canonical.starts_with(&expected)
        {
            let _ = std::fs::remove_file(canonical);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_paths(dir: &Path) -> PishPaths {
        PishPaths {
            home: dir.to_path_buf(),
            config: dir.join("config.json"),
            db: dir.join("state.db"),
            lock: dir.join("pish.lock"),
            socket: dir.join("pish.sock"),
            logs: dir.join("logs"),
            memories: dir.join("memories"),
            skills: dir.join("skills"),
            attachments: dir.join("attachments"),
        }
    }

    fn sample_png(width: u32, height: u32) -> Vec<u8> {
        let mut buffer = image::RgbaImage::new(width, height);
        for (x, y, pixel) in buffer.enumerate_pixels_mut() {
            let noise = ((x * 7 + y * 13) % 251) as u8;
            *pixel = image::Rgba([noise, (x % 256) as u8, (y % 256) as u8, 255]);
        }
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(buffer)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    #[test]
    fn attachments_prepare_downscales_large_images() {
        let prepared = prepare_image(ImageData {
            mime: "image/png".to_string(),
            data: sample_png(3000, 2000),
        })
        .unwrap();
        let decoded = image::load_from_memory(&prepared.data).unwrap();
        assert!(decoded.width().max(decoded.height()) <= MAX_IMAGE_SIDE);
        assert!(
            prepared.data.len() <= MAX_IMAGE_BYTES,
            "{}",
            prepared.data.len()
        );
        assert!(
            prepared.mime == "image/png" || prepared.mime == "image/jpeg",
            "{}",
            prepared.mime
        );
    }

    #[test]
    fn attachments_reject_undecodable_bytes() {
        let err = prepare_image(ImageData {
            mime: "image/png".to_string(),
            data: b"\x89PNG\r\n\x1a\n".to_vec(),
        })
        .unwrap_err();
        assert!(err.to_string().contains("图片解码失败"), "{err}");
    }

    #[test]
    fn attachments_save_and_load_round_trip() {
        let dir = std::env::temp_dir().join(format!("pish-attach-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = test_paths(&dir);
        let image = ImageData {
            mime: "image/png".to_string(),
            data: sample_png(16, 16),
        };
        let stored = save_images(&paths, "s1", &[image.clone()]).unwrap();
        assert_eq!(stored.len(), 1);
        assert!(std::path::Path::new(&stored[0].path).is_file());
        let json = serde_json::to_string(&stored).unwrap();

        let loaded = load_images(&paths.attachments, "s1", Some(&json)).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].mime, "image/png");
        assert_eq!(loaded[0].data, image.data);

        delete_images(&paths, "s1", &stored);
        assert!(!std::path::Path::new(&stored[0].path).exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn attachments_refuse_paths_outside_the_session_dir() {
        let dir = std::env::temp_dir().join(format!("pish-attach-esc-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = test_paths(&dir);
        let session_dir = paths.attachments.join("s1");
        std::fs::create_dir_all(session_dir.join("images")).unwrap();
        std::fs::create_dir_all(session_dir.join("other")).unwrap();
        let outside = session_dir.join("other").join("secret.png");
        std::fs::write(&outside, sample_png(4, 4)).unwrap();
        let json = serde_json::json!([{
            "mime": "image/png",
            "path": outside.display().to_string(),
        }])
        .to_string();
        let err = load_images(&paths.attachments, "s1", Some(&json)).unwrap_err();
        assert!(err.to_string().contains("越界"), "{err}");

        let missing = serde_json::json!([{
            "mime": "image/png",
            "path": session_dir.join("images").join("gone.png").display().to_string(),
        }])
        .to_string();
        let err = load_images(&paths.attachments, "s1", Some(&missing)).unwrap_err();
        assert!(err.to_string().contains("图片附件不存在"), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
