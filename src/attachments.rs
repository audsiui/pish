use anyhow::{Context, Result, bail};
use base64::Engine;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

use crate::paths::PishPaths;
use crate::turn::ImageData;

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StoredImage {
    pub mime: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    /// Legacy rows only; new rows never write a path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// One replay image with its data URL encoded once when it enters the cache.
#[derive(Debug, Clone)]
pub(crate) struct ReplayImage {
    pub(crate) image: ImageData,
    pub(crate) data_url: String,
}

impl ReplayImage {
    pub(crate) fn new(image: ImageData) -> Self {
        let encoded_len = image.data.len().div_ceil(3) * 4;
        let mut data_url = String::with_capacity(22 + image.mime.len() + encoded_len);
        data_url.push_str("data:");
        data_url.push_str(&image.mime);
        data_url.push_str(";base64,");
        base64::engine::general_purpose::STANDARD.encode_string(&image.data, &mut data_url);
        Self { image, data_url }
    }
}

impl StoredImage {
    /// Text marker left in the transcript when the pixels are not replayed.
    pub fn marker(&self) -> String {
        if !self.sha256.is_empty() {
            format!("[image attached: sha256:{}]", self.sha256)
        } else if let Some(path) = &self.path {
            format!("[image attached: {path}]")
        } else {
            "[image attached]".to_string()
        }
    }

    /// Stable identity for the message payload: `sha256:<hex>` for new rows,
    /// the legacy path otherwise.
    pub fn reference(&self) -> String {
        if !self.sha256.is_empty() {
            format!("sha256:{}", self.sha256)
        } else {
            self.path.clone().unwrap_or_default()
        }
    }
}

pub const MAX_IMAGE_SIDE: u32 = 2048;
pub const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
/// Display/model placeholder for an attachment-only user message. It is kept
/// derived instead of persisted so editing or retrying never treats it as the
/// user's own words.
pub const ATTACHMENT_ONLY_TEXT: &str = "请查看附件";
/// Reject absurd images before the decoder allocates their full pixel buffer.
const MAX_DECODE_SIDE: u32 = 8192;
const MAX_DECODE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;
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

/// Read the pixel dimensions straight from the header. Cheap enough to run on
/// every attachment, unlike a full decode. `None` means "unknown format or
/// malformed header" and the caller must decode to learn the size.
pub fn probe_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if data.len() >= 24 && data[..8] == PNG_SIGNATURE {
        let width = u32::from_be_bytes(data[16..20].try_into().ok()?);
        let height = u32::from_be_bytes(data[20..24].try_into().ok()?);
        return (width > 0 && height > 0).then_some((width, height));
    }
    if data.len() >= 10 && (data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")) {
        let width = u16::from_le_bytes(data[6..8].try_into().ok()?) as u32;
        let height = u16::from_le_bytes(data[8..10].try_into().ok()?) as u32;
        return (width > 0 && height > 0).then_some((width, height));
    }
    if data.len() >= 4 && data[0] == 0xff && data[1] == 0xd8 {
        return probe_jpeg(data);
    }
    None
}

/// Walk the JPEG marker chain to the frame header, which carries the size.
fn probe_jpeg(data: &[u8]) -> Option<(u32, u32)> {
    let mut offset = 2usize;
    while offset + 9 <= data.len() {
        if data[offset] != 0xff {
            return None;
        }
        let marker = data[offset + 1];
        // Standalone markers carry no length.
        if (0xd0..=0xd9).contains(&marker) || marker == 0x01 {
            offset += 2;
            continue;
        }
        let length = u16::from_be_bytes(data[offset + 2..offset + 4].try_into().ok()?) as usize;
        if length < 2 {
            return None;
        }
        // SOF0..SOF15 minus the DHT/JPG/DAC markers.
        let is_sof = matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf);
        if is_sof {
            let height = u16::from_be_bytes(data[offset + 5..offset + 7].try_into().ok()?) as u32;
            let width = u16::from_be_bytes(data[offset + 7..offset + 9].try_into().ok()?) as u32;
            return (width > 0 && height > 0).then_some((width, height));
        }
        offset = offset.checked_add(2 + length)?;
    }
    None
}

/// Decode, downscale and re-encode one image so it always fits the provider's
/// per-image byte budget. A format the decoder cannot read is an error, never a
/// silent pass-through of the original bytes.
///
/// An image already inside both limits is returned untouched: decoding and
/// re-encoding costs milliseconds per picture and changes the bytes for no gain.
fn image_within_limits(image: &ImageData) -> bool {
    image.data.len() <= MAX_IMAGE_BYTES
        && probe_dimensions(&image.data)
            .is_some_and(|(width, height)| width.max(height) <= MAX_IMAGE_SIDE)
}

pub fn prepare_image(image: ImageData) -> Result<ImageData> {
    if image_within_limits(&image) {
        return Ok(image);
    }
    let format =
        image::guess_format(&image.data).map_err(|err| anyhow::anyhow!("图片解码失败: {err}"))?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    limits.max_image_width = Some(MAX_DECODE_SIDE);
    limits.max_image_height = Some(MAX_DECODE_SIDE);
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(&image.data), format);
    reader.limits(limits);
    let mut decoded = reader
        .decode()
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

fn extension_for(mime: &str) -> Result<&'static str> {
    match mime {
        "image/png" => Ok("png"),
        "image/jpeg" => Ok("jpg"),
        "image/webp" => Ok("webp"),
        "image/gif" => Ok("gif"),
        other => bail!("不支持的图片类型: {other}"),
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    crate::cron::store::hex(&hasher.finalize())
}

fn valid_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id.len() <= 128
        && session_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

fn image_dir(attachments_dir: &Path, session_id: &str) -> PathBuf {
    attachments_dir.join(session_id).join("images")
}

/// Persist one already-prepared image under its content hash. Writing the same
/// bytes twice is a no-op.
pub fn store_image(paths: &PishPaths, session_id: &str, image: &ImageData) -> Result<StoredImage> {
    if !valid_session_id(session_id) {
        bail!("非法会话 ID");
    }
    let dir = image_dir(&paths.attachments, session_id);
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("创建图片附件目录失败: {}", dir.display()))?;
    crate::paths::restrict_dir(&dir);
    let sha256 = sha256_hex(&image.data);
    let extension = extension_for(&image.mime)?;
    let path = dir.join(format!("{sha256}.{extension}"));
    if !path.is_file() {
        crate::paths::write_private(&path, &image.data)
            .with_context(|| format!("写入图片附件失败: {}", path.display()))?;
    }
    let (width, height) = probe_dimensions(&image.data).unwrap_or((0, 0));
    Ok(StoredImage {
        mime: image.mime.clone(),
        sha256,
        bytes: image.data.len() as u64,
        width,
        height,
        path: None,
    })
}

/// Persist images that already satisfy the provider limits.
/// Best-effort removal of a stored image file that ended up unreferenced
/// after a rolled-back steer delivery.
pub(crate) fn remove_stored_image_file(paths: &PishPaths, session_id: &str, image: &StoredImage) {
    if image.sha256.is_empty() || !valid_session_id(session_id) {
        return;
    }
    let Ok(extension) = extension_for(&image.mime) else {
        return;
    };
    let dir = image_dir(&paths.attachments, session_id);
    let path = dir.join(format!("{}.{}", image.sha256, extension));
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_dir(&dir);
}

pub fn store_images(
    paths: &PishPaths,
    session_id: &str,
    images: &[ImageData],
) -> Result<Vec<StoredImage>> {
    images
        .iter()
        .map(|image| store_image(paths, session_id, image))
        .collect()
}

/// Persist images, shrinking only the ones that exceed the provider limits.
pub fn save_images(
    paths: &PishPaths,
    session_id: &str,
    images: &[ImageData],
) -> Result<Vec<StoredImage>> {
    let mut stored = Vec::with_capacity(images.len());
    for image in images {
        if image_within_limits(image) {
            stored.push(store_image(paths, session_id, image)?);
        } else {
            let prepared = prepare_image(image.clone())?;
            stored.push(store_image(paths, session_id, &prepared)?);
        }
    }
    Ok(stored)
}

/// Parse one stored attachment list. Malformed JSON still yields one placeholder
/// entry so the token accounting and the transcript marker agree on the count.
pub fn parse_stored_images(json: Option<&str>) -> Vec<StoredImage> {
    let Some(raw) = json else {
        return Vec::new();
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "[]" {
        return Vec::new();
    }
    match serde_json::from_str::<Vec<StoredImage>>(trimmed) {
        Ok(items) => items,
        Err(_) => match serde_json::from_str::<serde_json::Value>(trimmed) {
            Ok(serde_json::Value::Array(items)) => items
                .into_iter()
                .map(|item| serde_json::from_value(item).unwrap_or_default())
                .collect(),
            Ok(_) | Err(_) => vec![StoredImage::default()],
        },
    }
}

/// Concatenate the attachment lists of two rows the transcript repair merges.
///
/// The merged row replays both image sets in stored order, so a second prompt
/// sent in the same breath never drops the pictures of the first.
pub(crate) fn merge_stored_images(first: Option<&str>, second: Option<&str>) -> Option<String> {
    let mut stored = parse_stored_images(first);
    stored.extend(parse_stored_images(second));
    if stored.is_empty() {
        return None;
    }
    Some(serde_json::to_string(&stored).expect("StoredImage is serializable"))
}

/// Merge two stored-file lists without duplicating the same attachment id.
pub(crate) fn merge_stored_files(first: Option<&str>, second: Option<&str>) -> Option<String> {
    let mut files = parse_stored_files(first);
    for file in parse_stored_files(second) {
        if !files.iter().any(|existing| existing.id == file.id) {
            files.push(file);
        }
    }
    stored_files_json(&files)
}

/// How many images one stored attachment list holds. Pure JSON parsing: no disk
/// access, so a 300-image session can budget a whole request in microseconds.
pub fn count_images(json: Option<&str>) -> usize {
    parse_stored_images(json).len()
}

/// Images across the whole replayed history, computed without touching disk.
pub fn count_history_images<M: crate::store::MessageRef>(history: &[M]) -> usize {
    history
        .iter()
        .map(|row| row.message().resolved_image_count())
        .sum()
}

/// Read one content-addressed image and verify its hash before handing the bytes
/// to the model; a truncated file must never be sent as a different picture.
fn load_by_sha_in(attachments_dir: &Path, session_id: &str, sha: &str) -> Result<ImageData> {
    if !valid_session_id(session_id) {
        bail!("非法会话 ID");
    }
    if sha.is_empty() || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("图片附件哈希非法: {sha}");
    }
    let dir = image_dir(attachments_dir, session_id);
    let lower = sha.to_ascii_lowercase();
    let load_verified = |path: &Path, mime: &str| -> Result<ImageData> {
        let data =
            std::fs::read(path).with_context(|| format!("读取图片附件失败: {}", path.display()))?;
        if sha256_hex(&data) != lower {
            bail!("图片附件损坏: {}", path.display());
        }
        #[cfg(test)]
        crate::perf::bump_image_load(data.len() as u64);
        Ok(ImageData {
            mime: mime.to_string(),
            data,
        })
    };
    for extension in ["png", "jpg", "jpeg", "webp", "gif"] {
        let path = dir.join(format!("{lower}.{extension}"));
        if path.is_file() {
            let mime = mime_for_extension(extension).unwrap_or("image/png");
            return load_verified(&path, mime);
        }
    }
    let entries = std::fs::read_dir(&dir)
        .with_context(|| format!("图片附件目录不存在: {}", dir.display()))?;
    for entry in entries {
        let entry = entry.with_context(|| format!("读取图片附件目录失败: {}", dir.display()))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(stem) = name.split('.').next() else {
            continue;
        };
        if !stem.eq_ignore_ascii_case(sha) {
            continue;
        }
        let mime = mime_for_extension(&name).unwrap_or("image/png");
        return load_verified(&entry.path(), mime);
    }
    bail!("图片附件不存在: {sha}")
}

fn mime_for_extension(name: &str) -> Option<&'static str> {
    let extension = name.rsplit('.').next()?.to_ascii_lowercase();
    match extension.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

/// Read the images attached to one stored message. Content-addressed rows are
/// hash-verified; legacy path rows stay confined to the session's image
/// directory. Anything else is refused.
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
    let mut images = Vec::with_capacity(stored.len());
    let mut expected_dir: Option<PathBuf> = None;
    for item in stored {
        if !item.sha256.is_empty() {
            images.push(load_by_sha_in(attachments_dir, session_id, &item.sha256)?);
            continue;
        }
        let Some(path) = &item.path else {
            bail!("图片附件缺少定位信息");
        };
        if expected_dir.is_none() {
            let expected = image_dir(attachments_dir, session_id);
            expected_dir = Some(
                expected
                    .canonicalize()
                    .with_context(|| format!("图片附件目录不存在: {}", expected.display()))?,
            );
        }
        let expected = expected_dir.as_ref().expect("expected dir initialized");
        let canonical = PathBuf::from(path)
            .canonicalize()
            .with_context(|| format!("图片附件不存在: {path}"))?;
        if !canonical.starts_with(expected) {
            bail!("图片附件路径越界: {path}");
        }
        let data =
            std::fs::read(&canonical).with_context(|| format!("读取图片附件失败: {path}"))?;
        #[cfg(test)]
        crate::perf::bump_image_load(data.len() as u64);
        images.push(ImageData {
            mime: item.mime,
            data,
        });
    }
    Ok(images)
}

/// User- or agent-visible file attachment metadata.
///
/// `path` is an absolute local path for generic files so the model transcript
/// can tell the agent what it received. The WebUI protocol never serializes it;
/// browser clients only receive a session-scoped download URL.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct StoredFile {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    #[serde(default)]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

impl StoredFile {
    pub fn is_image(&self) -> bool {
        self.kind == "image"
    }
}

pub fn parse_stored_files(json: Option<&str>) -> Vec<StoredFile> {
    let Some(raw) = json.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<StoredFile>>(raw).unwrap_or_default()
}

pub fn stored_files_json(files: &[StoredFile]) -> Option<String> {
    (!files.is_empty())
        .then(|| serde_json::to_string(files).expect("StoredFile is always serializable"))
}

fn uploads_dir(attachments_dir: &Path, session_id: &str) -> PathBuf {
    attachments_dir.join(session_id).join("uploads")
}

fn valid_upload_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

fn sanitize_upload_name(name: &str) -> String {
    let base = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("attachment")
        .trim();
    let cleaned: String = base
        .chars()
        .map(|ch| if ch.is_control() { '_' } else { ch })
        .take(200)
        .collect();
    let cleaned = cleaned.trim().to_string();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "attachment".to_string()
    } else {
        cleaned
    }
}

/// How the WebUI can display an attachment in place instead of downloading it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    Image,
    Audio,
    Video,
    Text,
    Pdf,
    Docx,
    Spreadsheet,
}

fn extension_of(name: &str) -> String {
    let file_name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    file_name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default()
}

pub fn upload_mime(name: &str) -> String {
    let file_name = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .to_ascii_lowercase();
    if matches!(
        file_name.as_str(),
        "dockerfile" | "containerfile" | "makefile" | "gnumakefile"
    ) {
        return "text/plain".to_string();
    }
    let extension = extension_of(name);
    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" | "jpe" | "jfif" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "svg" => "image/svg+xml",

        "mp3" => "audio/mpeg",
        "wav" | "wave" => "audio/wav",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        "weba" => "audio/webm",

        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "ogv" => "video/ogg",

        "pdf" => "application/pdf",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "doc" => "application/msword",
        "rtf" => "application/rtf",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "xlsm" => "application/vnd.ms-excel.sheet.macroEnabled.12",
        "xlsb" => "application/vnd.ms-excel.sheet.binary.macroEnabled.12",
        "xls" => "application/vnd.ms-excel",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "odt" => "application/vnd.oasis.opendocument.text",
        "odp" => "application/vnd.oasis.opendocument.presentation",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "ppt" => "application/vnd.ms-powerpoint",

        "txt" | "text" | "log" | "ini" | "cfg" | "conf" | "properties" | "env" | "lock"
        | "gitignore" | "dockerignore" | "editorconfig" | "gitattributes" | "gitmodules"
        | "srt" | "ass" | "sub" => "text/plain",
        "md" | "markdown" => "text/markdown",
        "csv" => "text/csv",
        "tsv" => "text/tab-separated-values",
        "json" => "application/json",
        "jsonl" | "ndjson" => "application/x-ndjson",
        "yaml" | "yml" => "application/yaml",
        "toml" => "application/toml",
        "xml" => "application/xml",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "scss" => "text/x-scss",
        "sass" => "text/x-sass",
        "less" => "text/x-less",
        "js" | "mjs" | "cjs" => "text/javascript",
        "jsx" => "text/jsx",
        "ts" => "text/typescript",
        "tsx" => "text/tsx",
        "vue" => "text/x-vue",
        "svelte" => "text/x-svelte",
        "astro" => "text/x-astro",
        "py" | "pyw" => "text/x-python",
        "rs" => "text/x-rust",
        "go" => "text/x-go",
        "java" => "text/x-java",
        "c" | "h" => "text/x-c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => "text/x-c++",
        "cs" => "text/x-csharp",
        "rb" => "text/x-ruby",
        "php" => "text/x-php",
        "swift" => "text/x-swift",
        "kt" | "kts" => "text/x-kotlin",
        "scala" => "text/x-scala",
        "lua" => "text/x-lua",
        "pl" | "pm" => "text/x-perl",
        "r" => "text/x-r",
        "jl" => "text/x-julia",
        "dart" => "text/x-dart",
        "ex" | "exs" => "text/x-elixir",
        "erl" | "hrl" => "text/x-erlang",
        "hs" => "text/x-haskell",
        "clj" | "cljs" | "cljc" => "text/x-clojure",
        "fs" | "fsx" => "text/x-fsharp",
        "vb" => "text/x-vb",
        "sql" => "text/x-sql",
        "graphql" | "gql" => "application/graphql",
        "proto" => "text/x-protobuf",
        "sh" | "bash" | "zsh" | "fish" | "ksh" => "text/x-shellscript",
        "ps1" | "psm1" | "psd1" => "text/x-powershell",
        "bat" | "cmd" => "text/x-batch",
        "rst" => "text/x-rst",
        "adoc" | "asciidoc" => "text/x-asciidoc",
        "tex" => "text/x-tex",
        "diff" | "patch" => "text/x-diff",
        "vtt" => "text/vtt",
        "asm" | "s" => "text/x-assembly",
        "groovy" | "gradle" => "text/x-groovy",

        "zip" => "application/zip",
        "tar" => "application/x-tar",
        "gz" | "gzip" | "tgz" => "application/gzip",
        "bz2" => "application/x-bzip2",
        "xz" => "application/x-xz",
        "7z" => "application/x-7z-compressed",
        "rar" => "application/vnd.rar",
        _ => "application/octet-stream",
    }
    .to_string()
}

/// Stored MIME if usable; otherwise infer it from the file name. Legacy rows
/// written before the MIME table grew still carry `application/octet-stream`.
pub fn resolved_mime(name: &str, mime: &str) -> String {
    let base = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if base.is_empty() || base == "application/octet-stream" {
        upload_mime(name)
    } else {
        base
    }
}

/// Browser-native or frontend-rendered preview category. Unknown formats,
/// legacy Office binaries and downloads fall through to `None`.
pub fn preview_kind(name: &str, mime: &str) -> Option<PreviewKind> {
    match extension_of(name).as_str() {
        "docx" => return Some(PreviewKind::Docx),
        "xlsx" | "xlsm" | "xlsb" | "xls" | "ods" | "csv" | "tsv" => {
            return Some(PreviewKind::Spreadsheet);
        }
        _ => {}
    }
    let mime = resolved_mime(name, mime);
    match mime.as_str() {
        "image/png"
        | "image/jpeg"
        | "image/gif"
        | "image/webp"
        | "image/avif"
        | "image/bmp"
        | "image/x-icon"
        | "image/vnd.microsoft.icon"
        | "image/svg+xml" => Some(PreviewKind::Image),
        "audio/mpeg" | "audio/mp3" | "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/ogg"
        | "audio/mp4" | "audio/x-m4a" | "audio/aac" | "audio/flac" | "audio/webm" => {
            Some(PreviewKind::Audio)
        }
        "video/mp4" | "video/x-m4v" | "video/webm" | "video/ogg" => Some(PreviewKind::Video),
        "application/pdf" => Some(PreviewKind::Pdf),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => {
            Some(PreviewKind::Docx)
        }
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        | "application/vnd.ms-excel.sheet.macroEnabled.12"
        | "application/vnd.ms-excel.sheet.binary.macroEnabled.12"
        | "application/vnd.ms-excel"
        | "application/vnd.oasis.opendocument.spreadsheet"
        | "text/csv"
        | "text/tab-separated-values" => Some(PreviewKind::Spreadsheet),
        "application/json"
        | "application/xml"
        | "application/x-ndjson"
        | "application/yaml"
        | "application/x-yaml"
        | "application/toml"
        | "application/javascript"
        | "application/x-javascript"
        | "application/typescript"
        | "application/graphql" => Some(PreviewKind::Text),
        _ if mime.starts_with("text/") => Some(PreviewKind::Text),
        _ => None,
    }
}

fn normalize_mime(raw: Option<&str>) -> Option<String> {
    let mime = raw?.split(';').next()?.trim().to_ascii_lowercase();
    if mime.is_empty() || mime.len() > 100 {
        return None;
    }
    let valid = mime
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '+' | '-' | '_'));
    valid.then_some(mime)
}

fn sniff_image_mime(data: &[u8]) -> Option<&'static str> {
    match image::guess_format(data).ok()? {
        image::ImageFormat::Png => Some("image/png"),
        image::ImageFormat::Jpeg => Some("image/jpeg"),
        image::ImageFormat::Gif => Some("image/gif"),
        image::ImageFormat::WebP => Some("image/webp"),
        _ => None,
    }
}

/// Only these raster types go through the image decode/normalize path. Other
/// `image/*` files (SVG, AVIF, ...) stay byte-for-byte attachments.
fn is_image_mime(mime: &str) -> bool {
    matches!(
        mime,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

/// How image bytes are handled when persisting an upload.
enum ImagePolicy {
    /// Re-encode images that exceed the model input limits.
    Normalize,
    /// Store image bytes verbatim.
    Preserve,
}

/// Persist one browser upload under the session's attachment directory.
///
/// Images are validated and normalized through [`prepare_image`] so the model
/// gets a bounded payload; all other files are kept byte-for-byte and exposed
/// to the agent via `path`.
pub fn store_upload(
    paths: &PishPaths,
    session_id: &str,
    name: &str,
    mime_hint: Option<&str>,
    data: &[u8],
) -> Result<StoredFile> {
    store_upload_with(
        paths,
        session_id,
        name,
        mime_hint,
        data,
        ImagePolicy::Normalize,
    )
}

fn store_upload_with(
    paths: &PishPaths,
    session_id: &str,
    name: &str,
    mime_hint: Option<&str>,
    data: &[u8],
    image_policy: ImagePolicy,
) -> Result<StoredFile> {
    if !valid_session_id(session_id) {
        bail!("非法会话 ID");
    }
    let name = sanitize_upload_name(name);
    let hint = normalize_mime(mime_hint);
    let inferred = upload_mime(&name);
    let image_candidate = hint.as_deref().is_some_and(is_image_mime) || is_image_mime(&inferred);
    let id = uuid::Uuid::new_v4().simple().to_string();
    let dir = uploads_dir(&paths.attachments, session_id);
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("创建上传附件目录失败: {}", dir.display()))?;
    crate::paths::restrict_dir(&dir);
    let data_path = dir.join(&id);
    let stored = if image_candidate {
        let Some(sniffed) = sniff_image_mime(data) else {
            bail!("图片格式不支持或文件已损坏: {name}");
        };
        let (mime, size, width, height) = match image_policy {
            ImagePolicy::Normalize => {
                let prepared = prepare_image(ImageData {
                    mime: sniffed.to_string(),
                    data: data.to_vec(),
                })?;
                write_file_private(&data_path, &prepared.data)?;
                let (width, height) = probe_dimensions(&prepared.data).unwrap_or((0, 0));
                let size = prepared.data.len() as u64;
                (prepared.mime, size, width, height)
            }
            ImagePolicy::Preserve => {
                write_file_private(&data_path, data)?;
                let (width, height) = probe_dimensions(data).unwrap_or((0, 0));
                (sniffed.to_string(), data.len() as u64, width, height)
            }
        };
        StoredFile {
            id: id.clone(),
            name,
            mime,
            size,
            kind: "image".to_string(),
            width: (width > 0).then_some(width),
            height: (height > 0).then_some(height),
            path: None,
        }
    } else {
        write_file_private(&data_path, data)?;
        let mime = match hint {
            Some(hint) if hint != "application/octet-stream" => hint,
            _ => inferred,
        };
        StoredFile {
            id: id.clone(),
            name,
            mime,
            size: data.len() as u64,
            kind: "file".to_string(),
            width: None,
            height: None,
            path: Some(absolute_path(&data_path)),
        }
    };
    let sidecar = dir.join(format!("{id}.json"));
    crate::paths::write_private(&sidecar, serde_json::to_vec(&stored)?.as_slice())
        .with_context(|| format!("写入附件元数据失败: {}", sidecar.display()))?;
    Ok(stored)
}

fn write_file_private(path: &Path, data: &[u8]) -> Result<()> {
    crate::paths::write_private(path, data)
        .with_context(|| format!("写入附件失败: {}", path.display()))
}

fn absolute_path(path: &Path) -> String {
    std::path::absolute(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

/// Read only one upload's metadata without loading a non-image file body.
pub fn load_upload_meta(paths: &PishPaths, session_id: &str, id: &str) -> Result<StoredFile> {
    if !valid_session_id(session_id) {
        bail!("非法会话 ID");
    }
    if !valid_upload_id(id) {
        bail!("非法附件 ID");
    }
    let dir = uploads_dir(&paths.attachments, session_id);
    let sidecar = dir.join(format!("{id}.json"));
    let raw = std::fs::read_to_string(&sidecar).with_context(|| format!("附件不存在: {id}"))?;
    let mut stored: StoredFile =
        serde_json::from_str(&raw).with_context(|| format!("附件元数据损坏: {id}"))?;
    stored.id = id.to_string();
    if stored.kind != "image" {
        stored.path = Some(absolute_path(&dir.join(id)));
    }
    Ok(stored)
}

/// Read one upload back with its metadata. The path is recomputed from the
/// current profile home so moved profiles still work.
pub fn load_upload(paths: &PishPaths, session_id: &str, id: &str) -> Result<(StoredFile, Vec<u8>)> {
    let stored = load_upload_meta(paths, session_id, id)?;
    let data_path = uploads_dir(&paths.attachments, session_id).join(id);
    let data = std::fs::read(&data_path).with_context(|| format!("读取附件失败: {id}"))?;
    Ok((stored, data))
}

/// Copy an agent-selected file into the session attachment store so the WebUI
/// can serve it without exposing the workspace path. Bytes are preserved
/// verbatim, including images: sent files go back to the user, not to the model.
pub fn store_sent_file(paths: &PishPaths, session_id: &str, source: &Path) -> Result<StoredFile> {
    let metadata = std::fs::metadata(source)
        .with_context(|| format!("读取待发送文件失败: {}", source.display()))?;
    if !metadata.is_file() {
        bail!("不是普通文件: {}", source.display());
    }
    let name = source
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let data = std::fs::read(source)
        .with_context(|| format!("读取待发送文件失败: {}", source.display()))?;
    let mime = upload_mime(name);
    store_upload_with(
        paths,
        session_id,
        name,
        Some(&mime),
        &data,
        ImagePolicy::Preserve,
    )
}

/// Read a content-addressed stored image for authenticated HTTP preview.
pub fn load_image_by_sha(attachments_dir: &Path, session_id: &str, sha: &str) -> Result<ImageData> {
    load_by_sha_in(attachments_dir, session_id, sha)
}

/// Read either a content-addressed image or a legacy filename-scoped image.
pub fn load_image_by_id(attachments_dir: &Path, session_id: &str, id: &str) -> Result<ImageData> {
    if id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return load_image_by_sha(attachments_dir, session_id, id);
    }
    if !valid_session_id(session_id) {
        bail!("非法会话 ID");
    }
    if id.is_empty()
        || id == "."
        || id == ".."
        || !id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'))
    {
        bail!("非法图片附件名");
    }
    let dir = image_dir(attachments_dir, session_id);
    let expected = dir
        .canonicalize()
        .with_context(|| format!("图片附件目录不存在: {}", dir.display()))?;
    let path = dir.join(id);
    let canonical = path
        .canonicalize()
        .with_context(|| format!("图片附件不存在: {id}"))?;
    if !canonical.starts_with(&expected) {
        bail!("图片附件路径越界: {id}");
    }
    let data = std::fs::read(&canonical).with_context(|| format!("读取图片附件失败: {id}"))?;
    let mime = mime_for_extension(id).unwrap_or("image/png");
    Ok(ImageData {
        mime: mime.to_string(),
        data,
    })
}

/// Which image slots of a history get replayed to the model.
///
/// Every image stays in the transcript as a text marker; only a rolling window
/// of the newest `keep` images is sent as pixels. The window is aligned to whole
/// batches of `keep` images so a growing history does not reshuffle the request
/// bytes in the middle of a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageReplayPlan {
    pub total: usize,
    pub keep: usize,
    pub frontier: usize,
}

impl ImageReplayPlan {
    /// `frontier` is the first slot that is replayed; every earlier slot is a
    /// marker. `keep == 0` disables replay entirely.
    pub fn new(total: usize, keep: usize) -> Self {
        let frontier = if keep == 0 {
            total
        } else if total <= keep {
            0
        } else {
            ((total - keep) / keep) * keep
        };
        Self {
            total,
            keep,
            frontier,
        }
    }

    pub fn should_replay(&self, slot: usize) -> bool {
        self.keep > 0 && slot >= self.frontier && slot < self.total
    }

    /// How many images the plan replays: `keep..=2*keep-1` (or `total` when the
    /// history is still short).
    #[cfg(test)]
    pub fn replay_count(&self) -> usize {
        self.total.saturating_sub(self.frontier)
    }
}

#[cfg(test)]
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn merge_stored_images_preserves_order_and_count() {
        let first = serde_json::to_string(&vec![StoredImage {
            mime: "image/png".to_string(),
            sha256: "a".repeat(64),
            bytes: 4,
            ..Default::default()
        }])
        .unwrap();
        let second = serde_json::to_string(&vec![StoredImage {
            mime: "image/jpeg".to_string(),
            sha256: "b".repeat(64),
            bytes: 5,
            ..Default::default()
        }])
        .unwrap();
        let merged = merge_stored_images(Some(&first), Some(&second)).expect("two lists");
        let stored = parse_stored_images(Some(&merged));
        assert_eq!(stored.len(), 2);
        assert_eq!(stored[0].sha256, "a".repeat(64));
        assert_eq!(stored[1].sha256, "b".repeat(64));
        assert_eq!(count_images(Some(&merged)), 2);
        assert!(merge_stored_images(None, None).is_none());
        assert_eq!(
            parse_stored_images(merge_stored_images(None, Some(&first)).as_deref()).len(),
            1
        );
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
    fn prepare_fast_path_keeps_small_images_byte_identical() {
        let data = sample_png(16, 16);
        let prepared = prepare_image(ImageData {
            mime: "image/png".to_string(),
            data: data.clone(),
        })
        .unwrap();
        assert_eq!(prepared.data, data);
        assert_eq!(prepared.mime, "image/png");
    }

    #[test]
    fn parse_stored_images_keeps_bad_element_placeholder() {
        let json = r#"[{"mime":"image/png","sha256":"abc","bytes":4}, 5]"#;
        let stored = parse_stored_images(Some(json));
        assert_eq!(stored.len(), 2);
        assert_eq!(stored[0].sha256, "abc");
        assert_eq!(stored[1], StoredImage::default());
        assert_eq!(parse_stored_images(Some("not-json")).len(), 1);
        assert_eq!(parse_stored_images(Some("[]")).len(), 0);
        assert_eq!(parse_stored_images(Some(r#"[{}]"#))[0].mime, "");
    }

    #[test]
    fn replay_image_encodes_data_url_once() {
        let image = ReplayImage::new(ImageData {
            mime: "image/png".to_string(),
            data: b"abc".to_vec(),
        });
        assert_eq!(image.data_url, "data:image/png;base64,YWJj");
        assert_eq!(image.image.mime, "image/png");
        assert_eq!(image.image.data, b"abc");
    }

    #[test]
    fn probe_reads_png_gif_and_jpeg_headers() {
        assert_eq!(probe_dimensions(&sample_png(7, 5)), Some((7, 5)));
        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&9u16.to_le_bytes());
        gif.extend_from_slice(&4u16.to_le_bytes());
        gif.extend_from_slice(&[0, 0, 0]);
        assert_eq!(probe_dimensions(&gif), Some((9, 4)));
        let mut jpeg = vec![0xff, 0xd8, 0xff, 0xc0, 0x00, 0x11, 0x08];
        jpeg.extend_from_slice(&12u16.to_be_bytes());
        jpeg.extend_from_slice(&34u16.to_be_bytes());
        jpeg.extend_from_slice(&[0x03, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(probe_dimensions(&jpeg), Some((34, 12)));
        assert_eq!(probe_dimensions(b"not an image"), None);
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
        let stored = save_images(&paths, "s1", std::slice::from_ref(&image)).unwrap();
        assert_eq!(stored.len(), 1);
        assert!(stored[0].path.is_none());
        assert!(!stored[0].sha256.is_empty());
        assert_eq!(stored[0].bytes, image.data.len() as u64);
        assert_eq!((stored[0].width, stored[0].height), (16, 16));
        let json = serde_json::to_string(&stored).unwrap();

        let loaded = load_images(&paths.attachments, "s1", Some(&json)).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].mime, "image/png");
        assert_eq!(loaded[0].data, image.data);

        // Content addressing: storing the same bytes twice reuses one file.
        let again = save_images(&paths, "s1", std::slice::from_ref(&image)).unwrap();
        assert_eq!(again[0].sha256, stored[0].sha256);
        let files = std::fs::read_dir(paths.attachments.join("s1").join("images"))
            .unwrap()
            .count();
        assert_eq!(files, 1);

        // Content addressing means one message's cleanup never removes a file
        // another message still points at; the session directory owns it.
        assert_eq!(
            load_images(&paths.attachments, "s1", Some(&json))
                .unwrap()
                .len(),
            1
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn load_by_sha_rejects_corrupted_bytes() {
        let dir = std::env::temp_dir().join(format!("pish-attach-bad-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = test_paths(&dir);
        let image = ImageData {
            mime: "image/png".to_string(),
            data: sample_png(8, 8),
        };
        let stored = store_image(&paths, "s1", &image).unwrap();
        std::fs::write(
            paths
                .attachments
                .join("s1")
                .join("images")
                .join(format!("{}.png", stored.sha256)),
            b"corrupted",
        )
        .unwrap();
        let err = load_by_sha_in(&paths.attachments, "s1", &stored.sha256).unwrap_err();
        assert!(err.to_string().contains("损坏"), "{err}");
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

    #[test]
    fn replay_plan_keeps_a_bounded_window() {
        let plan = ImageReplayPlan::new(300, 3);
        assert_eq!(plan.frontier, 297);
        let replayed = (0..300).filter(|slot| plan.should_replay(*slot)).count();
        assert_eq!(replayed, 3);

        let plan = ImageReplayPlan::new(2, 3);
        assert_eq!(plan.frontier, 0);
        assert_eq!(plan.replay_count(), 2);

        let plan = ImageReplayPlan::new(300, 0);
        assert_eq!(plan.replay_count(), 0);

        for total in 0..40usize {
            for keep in 1..6usize {
                let plan = ImageReplayPlan::new(total, keep);
                let replayed = (0..total).filter(|slot| plan.should_replay(*slot)).count();
                assert_eq!(replayed, plan.replay_count());
                assert!(plan.frontier <= total);
                if total > keep {
                    assert!(replayed >= keep && replayed < 2 * keep);
                }
            }
        }
    }

    #[test]
    fn count_images_is_pure_and_tolerant() {
        assert_eq!(count_images(None), 0);
        assert_eq!(count_images(Some("[]")), 0);
        assert_eq!(count_images(Some("  ")), 0);
        assert_eq!(count_images(Some(r#"[{"mime":"image/png"}]"#)), 1);
        assert_eq!(count_images(Some(r#"[{"mime":"a"},{"mime":"b"}]"#)), 2);
        assert_eq!(count_images(Some("not-json")), 1);
    }

    #[test]
    fn uploads_roundtrip_sanitize_names_and_validate_images() {
        let dir = std::env::temp_dir().join(format!("pish-upload-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = test_paths(&dir);

        let file = store_upload(
            &paths,
            "s",
            "../../etc/passwd",
            Some("text/plain"),
            b"hello",
        )
        .unwrap();
        assert_eq!(file.name, "passwd");
        assert_eq!(file.kind, "file");
        assert!(file.path.is_some());
        let (loaded_meta, loaded_data) = load_upload(&paths, "s", &file.id).unwrap();
        assert_eq!(loaded_meta.name, "passwd");
        assert_eq!(loaded_data, b"hello");

        let png = sample_png(4, 4);
        let image = store_upload(&paths, "s", "shot.png", Some("image/png"), &png).unwrap();
        assert_eq!(image.kind, "image");
        assert!(image.path.is_none());
        let (image_meta, image_data) = load_upload(&paths, "s", &image.id).unwrap();
        assert_eq!(image_meta.kind, "image");
        assert_eq!(image_data, png);

        assert!(store_upload(&paths, "s", "bad.png", Some("image/png"), b"not-an-image").is_err());

        let source = dir.join("report.pdf");
        std::fs::write(&source, b"%PDF-test").unwrap();
        let sent = store_sent_file(&paths, "s", &source).unwrap();
        assert_eq!(sent.name, "report.pdf");
        let (_, sent_data) = load_upload(&paths, "s", &sent.id).unwrap();
        assert_eq!(sent_data, b"%PDF-test");

        assert!(load_upload(&paths, "s", "../escape").is_err());
        assert!(load_upload(&paths, "../escape", &file.id).is_err());
        assert!(store_upload(&paths, "../escape", "x.txt", Some("text/plain"), b"x").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn browser_preview_classification_and_mime_fallbacks() {
        assert_eq!(upload_mime("song.MP3"), "audio/mpeg");
        assert_eq!(upload_mime("clip.mp4"), "video/mp4");
        assert_eq!(upload_mime("notes.md"), "text/markdown");
        assert_eq!(upload_mime("data.json"), "application/json");
        assert_eq!(upload_mime("Dockerfile"), "text/plain");
        assert_eq!(
            resolved_mime("song.mp3", "application/octet-stream"),
            "audio/mpeg"
        );
        assert_eq!(
            preview_kind("song.mp3", "application/octet-stream"),
            Some(PreviewKind::Audio)
        );
        assert_eq!(
            preview_kind("clip.mp4", "application/octet-stream"),
            Some(PreviewKind::Video)
        );
        assert_eq!(
            preview_kind("report.pdf", "application/pdf"),
            Some(PreviewKind::Pdf)
        );
        assert_eq!(
            preview_kind("report.docx", "application/octet-stream"),
            Some(PreviewKind::Docx)
        );
        assert_eq!(
            preview_kind("sheet.csv", "text/plain"),
            Some(PreviewKind::Spreadsheet)
        );
        assert_eq!(
            preview_kind("data.json", "application/json"),
            Some(PreviewKind::Text)
        );
        assert_eq!(
            preview_kind("page.html", "text/html"),
            Some(PreviewKind::Text)
        );
        assert_eq!(preview_kind("archive.zip", "application/zip"), None);
        assert_eq!(
            preview_kind(
                "slides.pptx",
                "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            ),
            None
        );
        assert_eq!(preview_kind("legacy.doc", "application/msword"), None);

        let dir =
            std::env::temp_dir().join(format!("pish-preview-mime-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = test_paths(&dir);
        let source = dir.join("voice.mp3");
        std::fs::write(&source, b"ID3-test").unwrap();
        let sent = store_sent_file(&paths, "s", &source).unwrap();
        assert_eq!(sent.mime, "audio/mpeg");
        assert_eq!(sent.kind, "file");
        let (_, data) = load_upload(&paths, "s", &sent.id).unwrap();
        assert_eq!(data, b"ID3-test");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sent_images_are_stored_byte_for_byte() {
        let dir =
            std::env::temp_dir().join(format!("pish-sent-image-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = test_paths(&dir);

        let wide = sample_png(MAX_IMAGE_SIDE + 1, 1);
        let wide_source = dir.join("wide.png");
        std::fs::write(&wide_source, &wide).unwrap();
        let sent = store_sent_file(&paths, "s", &wide_source).unwrap();
        assert_eq!(sent.mime, "image/png");
        assert_eq!(sent.size, wide.len() as u64);
        assert_eq!(sent.width, Some(MAX_IMAGE_SIDE + 1));
        assert_eq!(sent.height, Some(1));
        let (_, data) = load_upload(&paths, "s", &sent.id).unwrap();
        assert_eq!(data, wide);

        let mut pixels = image::RgbaImage::new(1024, 1024);
        let mut seed = 0x9e37_79b9u32;
        for pixel in pixels.pixels_mut() {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            *pixel = image::Rgba(seed.to_le_bytes());
        }
        let mut big_buffer = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(pixels)
            .write_to(&mut big_buffer, image::ImageFormat::Png)
            .unwrap();
        let big = big_buffer.into_inner();
        assert!(
            big.len() > MAX_IMAGE_BYTES,
            "test image must exceed the byte budget: {}",
            big.len()
        );
        let big_source = dir.join("big.png");
        std::fs::write(&big_source, &big).unwrap();
        let sent = store_sent_file(&paths, "s", &big_source).unwrap();
        assert_eq!(sent.size, big.len() as u64);
        let (_, data) = load_upload(&paths, "s", &sent.id).unwrap();
        assert_eq!(data, big);

        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

        /// INV-IMAGE-1 / INV-IMAGE-3: the frontier is a whole multiple of the
        /// window, the replayed slots are a suffix, and the count stays bounded.
        #[test]
        fn replay_plan_is_a_bounded_suffix(total in 0usize..600, keep in 0usize..8) {
            let plan = ImageReplayPlan::new(total, keep);
            prop_assert!(plan.frontier <= total);
            let replayed = (0..total).filter(|slot| plan.should_replay(*slot)).count();
            prop_assert_eq!(replayed, plan.replay_count());
            if keep == 0 {
                prop_assert_eq!(replayed, 0);
            } else if total <= keep {
                prop_assert_eq!(plan.frontier, 0);
                prop_assert_eq!(replayed, total);
            } else {
                prop_assert_eq!(plan.frontier % keep, 0);
                prop_assert!(replayed >= keep && replayed < 2 * keep);
            }
            // Whatever is replayed is the newest contiguous run.
            let first = (0..total).find(|slot| plan.should_replay(*slot));
            if let Some(first) = first {
                prop_assert!(first == plan.frontier);
                prop_assert!((first..total).all(|slot| plan.should_replay(slot)));
            }
        }

        /// INV-IMAGE-2: parsing never panics and the cached count agrees with the
        /// list the builder walks, whatever the stored JSON looks like.
        #[test]
        fn attachment_parsing_is_total(json in proptest::option::of(".{0,80}")) {
            let stored = parse_stored_images(json.as_deref());
            prop_assert_eq!(stored.len(), count_images(json.as_deref()));
            for item in &stored {
                let marker = item.marker();
                prop_assert!(marker.starts_with("[image attached"));
            }
        }

        #[test]
        fn stored_images_round_trip(data in proptest::collection::vec(any::<u8>(), 1..2048)) {
            let dir = std::env::temp_dir().join(format!("pish-sha-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let paths = test_paths(&dir);
            let image = ImageData { mime: "image/png".to_string(), data };
            let bytes = image.data.clone();
            let stored = store_image(&paths, "s", &image).unwrap();
            prop_assert!(stored.path.is_none());
            prop_assert_eq!(stored.bytes, image.data.len() as u64);
            let loaded =
                load_by_sha_in(&paths.attachments, "s", &stored.sha256).unwrap();
            prop_assert_eq!(loaded.data, bytes.clone());
            // The same bytes twice never write a second file.
            let again = store_image(&paths, "s", &image).unwrap();
            prop_assert_eq!(again.sha256, stored.sha256);
            let files = std::fs::read_dir(paths.attachments.join("s").join("images"))
                .unwrap()
                .count();
            prop_assert_eq!(files, 1);
            let _ = std::fs::remove_dir_all(dir);
        }

        /// INV-IMAGE-2: a hash that is not a hash is refused, never a panic.
        #[test]
        fn non_hex_hashes_are_refused(sha in ".{0,20}") {
            let dir = std::env::temp_dir().join(format!("pish-sha-bad-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let paths = test_paths(&dir);
            let result = load_by_sha_in(&paths.attachments, "s", &sha);
            if !sha.is_empty() && sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                prop_assert!(result.is_err(), "no file for a hex hash that was never stored");
            } else {
                prop_assert!(result.is_err(), "non-hex hashes must be refused");
            }
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
