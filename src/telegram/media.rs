use std::path::{Path, PathBuf};

use anyhow::Result;
use teloxide::net::Download;
use teloxide::prelude::*;
use teloxide::types::{Document, FileMeta, PhotoSize};

use crate::paths::PishPaths;
use crate::session::Session;

use super::sending::{MAX_DOWNLOAD_BYTES, ensure_file_size};

pub(crate) fn append_media_note(input: &mut String, kind: &str, path: &Path) {
    if input.trim().is_empty() {
        input.push_str("请查看这个附件。");
    }
    input.push_str(&format!("\n[{kind}: {}]", path.display()));
}

pub(crate) fn image_document_mime(document: &Document) -> Option<&'static str> {
    if let Some(mime) = &document.mime_type {
        let mime = mime.essence_str().to_ascii_lowercase();
        match mime.as_str() {
            "image/png" => return Some("image/png"),
            "image/jpeg" | "image/jpg" => return Some("image/jpeg"),
            "image/webp" => return Some("image/webp"),
            "image/gif" => return Some("image/gif"),
            _ => {}
        }
    }
    let extension = Path::new(document.file_name.as_deref()?)
        .extension()
        .and_then(|extension| extension.to_str())?
        .to_ascii_lowercase();
    match extension.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

pub(crate) async fn download_media_file(
    bot: &Bot,
    paths: &PishPaths,
    session: &Session,
    file: &FileMeta,
    default_name: &str,
) -> Result<PathBuf> {
    ensure_file_size(u64::from(file.size), MAX_DOWNLOAD_BYTES, "Telegram 下载")?;
    let remote = bot.get_file(file.id.clone()).await?;
    let dir = paths.attachments.join(&session.id);
    tokio::fs::create_dir_all(&dir).await?;
    let safe_name = safe_file_name(default_name);
    // Prefix the Telegram file id so two files with the same display name do
    // not overwrite each other in one session.
    let unique_id = file.unique_id.to_string();
    let name = if safe_name.contains(&unique_id) {
        safe_name
    } else {
        format!("{unique_id}-{safe_name}")
    };
    let path = dir.join(name);
    let mut dst = tokio::fs::File::create(&path).await?;
    bot.download_file(&remote.path, &mut dst).await?;
    Ok(path)
}

pub(crate) async fn download_photo(
    bot: &Bot,
    paths: &PishPaths,
    session: &Session,
    photo: &PhotoSize,
) -> Result<PathBuf> {
    ensure_file_size(
        u64::from(photo.file.size),
        MAX_DOWNLOAD_BYTES,
        "Telegram 下载",
    )?;
    let file = bot.get_file(photo.file.id.clone()).await?;
    let dir = paths.attachments.join(&session.id);
    tokio::fs::create_dir_all(&dir).await?;
    let path = dir.join(format!("{}.jpg", photo.file.unique_id));
    let mut dst = tokio::fs::File::create(&path).await?;
    bot.download_file(&file.path, &mut dst).await?;
    Ok(path)
}

pub(crate) async fn download_document(
    bot: &Bot,
    paths: &PishPaths,
    session: &Session,
    document: &Document,
) -> Result<PathBuf> {
    ensure_file_size(
        u64::from(document.file.size),
        MAX_DOWNLOAD_BYTES,
        "Telegram 下载",
    )?;
    let file = bot.get_file(document.file.id.clone()).await?;
    let dir = paths.attachments.join(&session.id);
    tokio::fs::create_dir_all(&dir).await?;
    let name = document
        .file_name
        .clone()
        .unwrap_or_else(|| document.file.unique_id.to_string());
    let name = safe_file_name(&name);
    let unique_id = document.file.unique_id.to_string();
    let name = if name.contains(&unique_id) {
        name
    } else {
        format!("{unique_id}-{name}")
    };
    let path = dir.join(name);
    let mut dst = tokio::fs::File::create(&path).await?;
    bot.download_file(&file.path, &mut dst).await?;
    Ok(path)
}

pub(crate) fn safe_file_name(name: &str) -> String {
    let name = Path::new(name)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("file");
    if name.is_empty() || name == "." || name == ".." {
        "file".to_string()
    } else {
        name.to_string()
    }
}
