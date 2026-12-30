use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::Path;

use super::{ToolRuntime, parse_args, result_json};
use crate::attachments::StoredImage;
use crate::turn::ImageData;

const VISION_PROMPT: &str = "Describe this image for another agent. Include visible text, UI layout, errors, and anything actionable. Be concise but complete.";

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ViewImageArgs {
    /// Image path, absolute or relative to the workspace; must be a regular
    /// file with extension png/jpg/jpeg/webp/gif.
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
        // Share the turn loop's transient-error retry and `stream_options`
        // capability fallback instead of calling the provider bare.
        let (text, _) =
            crate::turn_loop::retry::complete_with_retry(vision, messages, &runtime.cancel)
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
    fn accepts_large_image_for_later_compression() {
        let dir = temp_dir();
        let path = dir.join("big.png");
        let bytes = vec![b'x'; 10 * 1024 * 1024 + 1];
        std::fs::write(&path, &bytes).unwrap();
        let image = load_image(&path).unwrap();
        assert_eq!(image.data.len(), bytes.len());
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn aux_vision_retries_without_stream_options() {
        let rejection = r#"{"error":{"message":"Unrecognized request argument supplied: stream_options","type":"invalid_request_error"}}"#;
        let mut server = crate::turn_loop::test_support::spawn(vec![
            (
                "400 Bad Request".to_string(),
                "application/json".to_string(),
                rejection.to_string(),
            ),
            (
                "200 OK".to_string(),
                "text/event-stream".to_string(),
                crate::turn_loop::test_support::text_stream("a red square"),
            ),
        ])
        .await;
        let harness = crate::turn_loop::test_support::harness(server.port, |_| {}).await;
        let dir = temp_dir();
        let path = dir.join("shot.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255]))
            .save(&path)
            .unwrap();
        let mut runtime = harness.runtime();
        runtime.vision = Some(crate::daemon::provider_for(&harness.state, "vision-model"));
        let result = view_image(
            &runtime,
            serde_json::json!({"path": path.display().to_string()}),
        )
        .await;
        let value: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(value["ok"], true, "{value}");
        assert_eq!(value["mode"], "aux", "{value}");
        assert_eq!(value["description"], "a red square", "{value}");
        let first = server
            .requests
            .recv()
            .await
            .expect("initial vision request");
        assert!(first.contains("\"stream_options\""), "{first}");
        let retry = server
            .requests
            .recv()
            .await
            .expect("retry after the endpoint rejects stream_options");
        assert!(!retry.contains("\"stream_options\""), "{retry}");
        let _ = std::fs::remove_dir_all(dir);
        harness.cleanup();
    }
}
