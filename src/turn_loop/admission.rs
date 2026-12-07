use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::paths::PishPaths;
use crate::turn::ImageData;

#[derive(Debug, Serialize, Deserialize)]
struct StoredImage {
    mime: String,
    path: String,
}

/// Persist queued turn images before the admission row is written, so a restart
/// can rebuild the exact prompt the user submitted.
pub(crate) fn persist_queue_images(
    paths: &PishPaths,
    session_id: &str,
    admission_id: &str,
    images: &[ImageData],
) -> Result<String> {
    if images.is_empty() {
        return Ok("[]".to_string());
    }
    let dir = queue_dir(paths, session_id);
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("创建队列附件目录失败: {}", dir.display()))?;
    crate::paths::restrict_dir(&dir);

    let mut stored = Vec::with_capacity(images.len());
    for (index, image) in images.iter().enumerate() {
        let extension = extension_for(&image.mime);
        let path = dir.join(format!("{admission_id}-{index}.{extension}"));
        crate::paths::write_private(&path, &image.data)
            .with_context(|| format!("写入队列图片失败: {}", path.display()))?;
        stored.push(StoredImage {
            mime: image.mime.clone(),
            path: path.display().to_string(),
        });
    }
    serde_json::to_string(&stored).context("序列化队列图片失败")
}

pub(crate) fn load_queue_images(
    _paths: &PishPaths,
    _session_id: &str,
    images_json: &str,
) -> Result<Vec<ImageData>> {
    let stored: Vec<StoredImage> =
        serde_json::from_str(images_json).context("解析队列图片元数据失败")?;
    let mut images = Vec::with_capacity(stored.len());
    for entry in stored {
        let path = PathBuf::from(&entry.path);
        let data = std::fs::read(&path)
            .map_err(|err| anyhow!("queued image missing: {} ({err})", path.display()))?;
        images.push(ImageData {
            mime: entry.mime,
            data,
        });
    }
    Ok(images)
}

/// Best-effort cleanup after the admission reaches a terminal state.
pub(crate) fn delete_queue_images(paths: &PishPaths, session_id: &str, admission_id: &str) {
    let dir = queue_dir(paths, session_id);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(&format!("{admission_id}-")) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    if let Ok(entries) = std::fs::read_dir(&dir)
        && entries.flatten().next().is_none()
    {
        let _ = std::fs::remove_dir(dir);
    }
}

fn queue_dir(paths: &PishPaths, session_id: &str) -> PathBuf {
    paths.attachments.join(session_id).join("queue")
}

fn extension_for(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "bin",
    }
}
