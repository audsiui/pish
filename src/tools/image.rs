use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::Path;

use super::{ToolRuntime, parse_args, result_json};
use crate::attachments::StoredImage;
use crate::turn::ImageData;

const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
const VISION_PROMPT: &str = "Describe this image for another agent. Include visible text, UI layout, errors, and anything actionable. Be concise but complete.";

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ViewImageArgs {
    /// Image path, absolute or relative to the workspace; must be a regular
    /// file with extension png/jpg/jpeg/webp/gif and at most 10 MiB.
    pub path: String,
}

pub async fn view_image(runtime: &ToolRuntime, args: Value) -> String {
    result_json(view_image_inner(runtime, args).await)
}

async fn view_image_inner(runtime: &ToolRuntime, args: Value) -> Result<Value> {
    let args: ViewImageArgs = parse_args(args).map_err(anyhow::Error::msg)?;
    let path = super::fs::resolve_path(&runtime.workspace, &args.path);
    let image = load_image(&path)?;
    let image = crate::attachments::prepare_image(image)?;
    let display = path.display().to_string();

    if let Some(vision) = runtime.vision.as_ref() {
        let messages = vec![crate::provider::user_message_with_images(
            VISION_PROMPT,
            std::slice::from_ref(&image),
        )];
        let (text, _) = vision
            .complete(messages, &runtime.cancel)
            .await
            .map_err(|err| anyhow::anyhow!("vision 模型请求失败: {err}"))?;
        let description = text.trim().to_string();
        if description.is_empty() {
            bail!("vision model returned an empty description");
        }
        return Ok(json!({
            "ok": true,
            "path": display,
            "mode": "aux",
            "description": description,
        }));
    }

    let stored = crate::attachments::store_images(
        &runtime.paths,
        &runtime.session.id,
        std::slice::from_ref(&image),
    )?;
    let stored = stored
        .into_iter()
        .next()
        .context("保存图片附件失败: 没有生成文件")?;
    let attachment = stored.reference();
    let image = stored.clone();
    runtime.queue_image(stored);
    Ok(json!({
        "ok": true,
        "path": display,
        "mode": "main",
        "attachment": attachment,
        "image": image,
        "note": "image attached; you can see it in the next message",
    }))
}

pub(crate) fn image_from_result(content: &str) -> Option<StoredImage> {
    let value: Value = serde_json::from_str(content).ok()?;
    serde_json::from_value(value.get("image")?.clone()).ok()
}

fn load_image(path: &Path) -> Result<ImageData> {
    let metadata =
        std::fs::metadata(path).with_context(|| format!("读取图片失败: {}", path.display()))?;
    if !metadata.is_file() {
        bail!("不是普通文件: {}", path.display());
    }
    if metadata.len() > MAX_IMAGE_BYTES {
        bail!(
            "图片过大（{} 字节），上限 {} 字节",
            metadata.len(),
            MAX_IMAGE_BYTES
        );
    }
    let mime = mime_for(path)?;
    let data = std::fs::read(path).with_context(|| format!("读取图片失败: {}", path.display()))?;
    Ok(ImageData {
        mime: mime.to_string(),
        data,
    })
}

fn mime_for(path: &Path) -> Result<&'static str> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match extension.as_str() {
        "png" => Ok("image/png"),
        "jpg" | "jpeg" => Ok("image/jpeg"),
        "webp" => Ok("image/webp"),
        "gif" => Ok("image/gif"),
        other => bail!("不支持的图片格式: {other}（可用 png/jpg/jpeg/webp/gif）"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn temp_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("pish-image-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn loads_supported_image() {
        let dir = temp_dir();
        let path = dir.join("shot.PNG");
        let bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        std::fs::write(&path, &bytes).unwrap();
        let image = load_image(&path).unwrap();
        assert_eq!(image.mime, "image/png");
        assert_eq!(image.data, bytes);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_unsupported_extension() {
        let dir = temp_dir();
        let path = dir.join("note.txt");
        std::fs::write(&path, b"text").unwrap();
        assert!(load_image(&path).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_oversized_image() {
        let dir = temp_dir();
        let path = dir.join("big.png");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(MAX_IMAGE_BYTES + 1)
            .unwrap();
        assert!(load_image(&path).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
