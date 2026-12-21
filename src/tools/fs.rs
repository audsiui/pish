use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};

use super::{ToolRuntime, parse_args, result_json};

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ReadFileArgs {
    /// File path, absolute or relative to the workspace; must be an existing
    /// regular file (symlinks to regular files are allowed).
    pub path: String,
    /// 1-based line number to start at (default 1; values below 1 are treated as
    /// 1).
    pub offset: Option<usize>,
    /// Maximum number of lines to return (default 2000, clamped 1-5000).
    pub limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WriteFileArgs {
    /// File path, absolute or relative to the workspace; creates parent
    /// directories. Existing files must have been fully read and unmodified
    /// since.
    pub path: String,
    /// Full UTF-8 file content; new files are written as UTF-8, existing files
    /// keep their encoding (UTF-8/UTF-8 BOM/UTF-16) and line-ending style. Max
    /// 32 MiB after encoding.
    pub content: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct PatchArgs {
    /// File path, absolute or relative to the workspace; must be an existing
    /// regular UTF-8/UTF-16 text file (binary and legacy 8-bit encodings are
    /// refused).
    pub path: String,
    /// Exact non-empty text to replace; must exist even when replace_all=true.
    /// LF/CRLF differences are normalized against the file's line-ending style
    /// before failing.
    pub old: String,
    /// Replacement text; LF/CRLF are aligned to the file's existing line-ending
    /// style. The resulting file must stay <=32 MiB.
    pub new: String,
    /// Replace every occurrence instead of failing when old matches more than
    /// once (default false).
    pub replace_all: Option<bool>,
}

pub fn resolve_path(workspace: &Path, path: &str) -> PathBuf {
    let candidate = Path::new(path);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        workspace.join(candidate)
    };
    std::path::absolute(&joined).unwrap_or(joined)
}

fn content_hash(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

const MAX_READ_CHARS: usize = 100_000;

/// Bound the whole file, not just the rendered window: a read loads every byte
/// before it can page through lines, so an unbounded file would be an unbounded
/// allocation.
const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;

fn guard_regular_file_with_limit(path: &Path, limit: u64) -> Result<u64> {
    let metadata =
        std::fs::metadata(path).with_context(|| format!("读取文件失败: {}", path.display()))?;
    if !metadata.is_file() {
        bail!("只支持普通文件: {}", path.display());
    }
    if metadata.len() > limit {
        bail!(
            "文件超过 {limit} 字节上限，请用 terminal 分段处理: {}",
            path.display()
        );
    }
    Ok(metadata.len())
}

/// `std::fs::metadata` follows symlinks, so a link to a regular file is allowed
/// and a link to a directory is not.
fn guard_regular_file(path: &Path) -> Result<u64> {
    guard_regular_file_with_limit(path, MAX_FILE_BYTES)
}

/// Check the size that actually reaches the disk, after line-ending alignment
/// and encoding can expand the input.
fn guard_write_size(path: &Path, bytes: usize) -> Result<()> {
    if bytes > MAX_FILE_BYTES as usize {
        bail!(
            "写入后文件超过 {MAX_FILE_BYTES} 字节上限，请用 terminal 分段处理: {}",
            path.display()
        );
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextEncoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    /// A legacy 8-bit encoding (GBK/Big5/...). Read-only; writes are refused.
    Legacy,
}

impl TextEncoding {
    fn decode(bytes: &[u8]) -> Result<(String, Self)> {
        if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
            let text = std::str::from_utf8(rest)
                .map_err(|_| anyhow!("文件带 UTF-8 BOM，但内容不是合法 UTF-8"))?;
            return Ok((text.to_string(), Self::Utf8Bom));
        }
        if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
            return Ok((decode_utf16(rest, true)?, Self::Utf16Le));
        }
        if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
            return Ok((decode_utf16(rest, false)?, Self::Utf16Be));
        }
        if let Some(little_endian) = sniff_utf16(bytes) {
            return Ok((
                decode_utf16(bytes, little_endian)?,
                if little_endian {
                    Self::Utf16Le
                } else {
                    Self::Utf16Be
                },
            ));
        }
        if bytes.contains(&0) {
            bail!("文件包含二进制内容");
        }
        match std::str::from_utf8(bytes) {
            Ok(text) => Ok((text.to_string(), Self::Utf8)),
            Err(_) => bail!(
                "文件不是 UTF-8/UTF-16 编码（可能是 GBK/Big5）。为避免写回乱码，拒绝写入；请先转成 UTF-8"
            ),
        }
    }

    /// Read-only decode: legacy 8-bit text is shown with replacement
    /// characters instead of being rejected. Binary content still fails.
    fn decode_for_read(bytes: &[u8]) -> Result<(String, Self)> {
        match Self::decode(bytes) {
            Ok(decoded) => Ok(decoded),
            Err(err) => {
                if bytes.contains(&0) {
                    return Err(err);
                }
                Ok((String::from_utf8_lossy(bytes).into_owned(), Self::Legacy))
            }
        }
    }

    fn encode(self, text: &str) -> Vec<u8> {
        match self {
            Self::Utf8 => text.as_bytes().to_vec(),
            Self::Utf8Bom => {
                let mut out = vec![0xEF, 0xBB, 0xBF];
                out.extend_from_slice(text.as_bytes());
                out
            }
            Self::Utf16Le => encode_utf16(text, true),
            Self::Utf16Be => encode_utf16(text, false),
            Self::Legacy => unreachable!("legacy encodings are read-only"),
        }
    }
}

/// UTF-16 without a BOM is common on Windows. ASCII text has a zero high byte
/// on every other byte; require a clear majority before guessing.
fn sniff_utf16(bytes: &[u8]) -> Option<bool> {
    if bytes.len() < 4 || !bytes.len().is_multiple_of(2) {
        return None;
    }
    let sample = &bytes[..bytes.len().min(4096)];
    let pairs = sample.len() / 2;
    if pairs == 0 {
        return None;
    }
    let even_zero = sample.iter().step_by(2).filter(|byte| **byte == 0).count();
    let odd_zero = sample
        .iter()
        .skip(1)
        .step_by(2)
        .filter(|byte| **byte == 0)
        .count();
    if odd_zero * 10 >= pairs * 3 && even_zero * 10 < pairs {
        return Some(true); // UTF-16LE: high bytes in odd positions
    }
    if even_zero * 10 >= pairs * 3 && odd_zero * 10 < pairs {
        return Some(false); // UTF-16BE: high bytes in even positions
    }
    None
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> Result<String> {
    let (pairs, rest) = bytes.as_chunks::<2>();
    if !rest.is_empty() {
        bail!("UTF-16 内容长度为奇数，文件可能已损坏");
    }
    let units: Vec<u16> = pairs
        .iter()
        .map(|pair| {
            if little_endian {
                u16::from_le_bytes(*pair)
            } else {
                u16::from_be_bytes(*pair)
            }
        })
        .collect();
    String::from_utf16(&units).map_err(|_| anyhow!("UTF-16 内容包含非法代理对"))
}

fn encode_utf16(text: &str, little_endian: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 2 + 2);
    let mark = if little_endian {
        [0xFF, 0xFE]
    } else {
        [0xFE, 0xFF]
    };
    out.extend_from_slice(&mark);
    for unit in text.encode_utf16() {
        let bytes = if little_endian {
            unit.to_le_bytes()
        } else {
            unit.to_be_bytes()
        };
        out.extend_from_slice(&bytes);
    }
    out
}

/// Write a complete replacement atomically: temp file in the same directory,
/// flush, then rename over the target. A crash leaves either the old file or
/// the new one, never a half-written file.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    // Editing through a symlink must update its target, not replace the link
    // with a regular file. Resolve first so the temp file and rename land in
    // the target's directory.
    let target = match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => std::fs::canonicalize(path)
            .with_context(|| format!("解析符号链接失败: {}", path.display()))?,
        _ => path.to_path_buf(),
    };
    write_atomic_direct(&target, bytes)
}

fn write_atomic_direct(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(".pish-tmp-{}", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut file = std::fs::File::create(&tmp)
            .with_context(|| format!("创建临时文件失败: {}", tmp.display()))?;
        file.write_all(bytes)
            .with_context(|| format!("写入临时文件失败: {}", tmp.display()))?;
        file.sync_all()
            .with_context(|| format!("同步临时文件失败: {}", tmp.display()))?;
        #[cfg(unix)]
        if let Ok(metadata) = std::fs::metadata(path) {
            std::fs::set_permissions(&tmp, metadata.permissions())
                .with_context(|| format!("保留文件权限失败: {}", tmp.display()))?;
        }
        std::fs::rename(&tmp, path).with_context(|| format!("替换文件失败: {}", path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

pub async fn read_file(runtime: &ToolRuntime, args: Value) -> String {
    let workspace = runtime.workspace.clone();
    let session = runtime.session.clone();
    match tokio::task::spawn_blocking(move || read_file_ctx(&workspace, &session, args)).await {
        Ok(result) => result_json(result),
        Err(err) => result_json(Err(anyhow!("读取文件任务失败: {err}"))),
    }
}

#[cfg(test)]
fn read_file_inner(runtime: &ToolRuntime, args: Value) -> Result<Value> {
    read_file_ctx(&runtime.workspace, &runtime.session, args)
}

fn read_file_ctx(
    workspace: &Path,
    session: &crate::session::Session,
    args: Value,
) -> Result<Value> {
    let args: ReadFileArgs = parse_args(args).map_err(anyhow::Error::msg)?;
    let path = resolve_path(workspace, &args.path);
    guard_regular_file(&path)?;
    let bytes =
        std::fs::read(&path).with_context(|| format!("读取文件失败: {}", path.display()))?;
    let (text, encoding) = TextEncoding::decode_for_read(&bytes)
        .with_context(|| format!("读取文件失败: {}", path.display()))?;
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();

    let offset = args.offset.unwrap_or(1).max(1);
    let limit = args.limit.unwrap_or(2000).clamp(1, 5000);
    let start = offset.saturating_sub(1).min(total);
    let end = (start + limit).min(total);
    let (content, truncated, rendered, clipped_line) = render_lines(&lines, start, end);
    // Every page accounts for the lines it fully rendered, so reading all
    // pages authorizes a later overwrite exactly like one full read did.
    let full_read = session.mark_read(&path, content_hash(&bytes), start, start + rendered, total);
    let next_offset =
        (clipped_line.is_none() && start + rendered < total).then_some(start + rendered + 1);

    let mut result = json!({
        "path": path.display().to_string(),
        "content": content,
        "total_lines": total,
        "truncated": truncated,
        "full_read": full_read,
        "encoding": match encoding {
            TextEncoding::Utf8 => "utf-8",
            TextEncoding::Utf8Bom => "utf-8-bom",
            TextEncoding::Utf16Le => "utf-16le",
            TextEncoding::Utf16Be => "utf-16be",
            TextEncoding::Legacy => "legacy",
        },
    });
    if let Some(next) = next_offset {
        result["next_offset"] = json!(next);
    }
    if let Some(line) = clipped_line {
        result["hint"] = json!(format!(
            "第 {line} 行超过单次 {} 字符上限，read_file 无法继续翻这一行；请改用 terminal 分段读取该行。",
            MAX_READ_CHARS
        ));
    }
    Ok(result)
}

fn render_lines(lines: &[&str], start: usize, end: usize) -> (String, bool, usize, Option<usize>) {
    let mut content = String::new();
    let mut used = 0usize;
    let mut rendered = 0usize;
    let mut truncated = end < lines.len();
    let mut clipped_line = None;
    for (index, line) in lines[start..end].iter().enumerate() {
        let line_number = start + index + 1;
        let entry = format!("{line_number:>6}\t{line}\n");
        let width = entry.chars().count();
        let remaining = MAX_READ_CHARS.saturating_sub(used);
        if width > remaining {
            content.extend(entry.chars().take(remaining));
            content.push_str("\n[truncated]\n");
            truncated = true;
            clipped_line = Some(line_number);
            break;
        }
        used += width;
        content.push_str(&entry);
        rendered += 1;
    }
    (content, truncated, rendered, clipped_line)
}

pub async fn write_file(runtime: &ToolRuntime, args: Value) -> String {
    let workspace = runtime.workspace.clone();
    let session = runtime.session.clone();
    match tokio::task::spawn_blocking(move || write_file_ctx(&workspace, &session, args)).await {
        Ok(result) => result_json(result),
        Err(err) => result_json(Err(anyhow!("写入文件任务失败: {err}"))),
    }
}

#[cfg(test)]
fn write_file_inner(runtime: &ToolRuntime, args: Value) -> Result<Value> {
    write_file_ctx(&runtime.workspace, &runtime.session, args)
}

fn write_file_ctx(
    workspace: &Path,
    session: &crate::session::Session,
    args: Value,
) -> Result<Value> {
    let args: WriteFileArgs = parse_args(args).map_err(anyhow::Error::msg)?;
    let path = resolve_path(workspace, &args.path);
    guard_write_size(&path, args.content.len())?;
    let existed = path.exists();
    if existed {
        guard_regular_file(&path)?;
    }
    let old_bytes = if existed {
        Some(std::fs::read(&path).with_context(|| format!("读取文件失败: {}", path.display()))?)
    } else {
        None
    };
    let old_text = old_bytes
        .as_deref()
        .map(TextEncoding::decode)
        .transpose()
        .with_context(|| format!("拒绝写入：无法识别原文件编码 {}", path.display()))?;
    if let Some(bytes) = &old_bytes {
        let current = content_hash(bytes);
        match session.read_baseline(&path) {
            Some((seen, true)) if seen == current => {}
            Some((_, true)) => {
                bail!("write_file 拒绝：文件在完整读取后已变化，请重新完整 read_file 后再写")
            }
            Some((_, false)) => {
                bail!("write_file 拒绝：文件尚未完整读取（请分页读到文件末尾），再重试")
            }
            None => bail!("write_file 拒绝：请先完整 read_file 读取该文件，再重试"),
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("创建目录失败: {}", parent.display()))?;
    }
    // read_file hides CRLF (`str::lines` drops the `\r`), so a model rewriting
    // a Windows file would otherwise silently convert it to LF.
    let eol = old_text
        .as_ref()
        .and_then(|(text, _)| file_line_ending_text(text));
    let content = align_line_endings(&args.content, eol).unwrap_or(args.content);
    let encoding = old_text
        .as_ref()
        .map(|(_, encoding)| *encoding)
        .unwrap_or(TextEncoding::Utf8);
    let bytes = encoding.encode(&content);
    guard_write_size(&path, bytes.len())?;
    write_atomic(&path, &bytes).with_context(|| format!("写入文件失败: {}", path.display()))?;
    session.mark_written(&path, content_hash(&bytes));
    log::info!(
        "写入文件: 会话={} 路径={} 已存在={existed} 字节数={}",
        session.id,
        path.display(),
        bytes.len(),
    );
    let old_text = old_text.as_ref().map(|(text, _)| text.as_str());
    let syntax_error = syntax_error(&path, old_text, &content);
    Ok(json!({
        "path": path.display().to_string(),
        "bytes": bytes.len(),
        "syntax_error": syntax_error,
    }))
}

/// Only report a syntax error the write introduced: a file that was already
/// broken (or a non-structured format) never triggers a warning.
fn syntax_error(path: &Path, old: Option<&str>, new: &str) -> Option<String> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    let parse: fn(&str) -> std::result::Result<(), String> = match extension.as_str() {
        "json" => |text| {
            serde_json::from_str::<serde_json::Value>(text)
                .map(|_| ())
                .map_err(|err| err.to_string())
        },
        "yaml" | "yml" => |text| {
            serde_yaml::from_str::<serde_yaml::Value>(text)
                .map(|_| ())
                .map_err(|err| err.to_string())
        },
        _ => return None,
    };
    if let Some(old_text) = old
        && parse(old_text).is_err()
    {
        return None;
    }
    parse(new)
        .err()
        .map(|err| format!("{extension} 语法错误: {err}"))
}

pub async fn patch(runtime: &ToolRuntime, args: Value) -> String {
    let workspace = runtime.workspace.clone();
    let session = runtime.session.clone();
    match tokio::task::spawn_blocking(move || patch_ctx(&workspace, &session, args)).await {
        Ok(result) => result_json(result),
        Err(err) => result_json(Err(anyhow!("修改文件任务失败: {err}"))),
    }
}

fn patch_ctx(workspace: &Path, session: &crate::session::Session, args: Value) -> Result<Value> {
    let args: PatchArgs = parse_args(args).map_err(anyhow::Error::msg)?;
    if args.old.is_empty() {
        return Err(anyhow!("old 不能为空"));
    }
    let path = resolve_path(workspace, &args.path);
    guard_write_size(&path, args.new.len())?;
    guard_regular_file(&path)?;
    let bytes =
        std::fs::read(&path).with_context(|| format!("读取文件失败: {}", path.display()))?;
    let (text, encoding) = TextEncoding::decode(&bytes)
        .with_context(|| format!("读取文件失败: {}", path.display()))?;
    let patch = apply_patch(
        &text,
        &args.old,
        &args.new,
        args.replace_all.unwrap_or(false),
        &path,
    )?;
    let bytes = encoding.encode(&patch.text);
    guard_write_size(&path, bytes.len())?;
    write_atomic(&path, &bytes).with_context(|| format!("写入文件失败: {}", path.display()))?;
    // The model now holds a patched view, not the full file: it must read the
    // file again before write_file may overwrite it.
    session.clear_read(&path);
    log::info!(
        "文件补丁: 会话={} 路径={} 替换次数={} 全部替换={}",
        session.id,
        path.display(),
        patch.replacements,
        args.replace_all.unwrap_or(false),
    );

    Ok(json!({
        "path": path.display().to_string(),
        "replacements": patch.replacements,
    }))
}

#[derive(Debug)]
struct AppliedPatch {
    text: String,
    replacements: usize,
}

/// Replace `old` with `new`, tolerating line-ending differences. `read_file`
/// strips `\r`, so on a CRLF checkout the model only ever sees LF and sends LF
/// multi-line edits; retry in the file's own EOL style before giving up.
fn apply_patch(
    text: &str,
    old: &str,
    new: &str,
    replace_all: bool,
    path: &Path,
) -> Result<AppliedPatch> {
    let eol = file_line_ending(text.as_bytes());
    let mut old = Cow::Borrowed(old);
    let mut count = text.matches(old.as_ref()).count();
    if count == 0 {
        // Retry the needle in the file's own EOL style: a LF-only old string
        // must still match the CRLF bytes on disk.
        old = Cow::Owned(convert_newlines(old.as_ref(), eol == Some("\r\n")));
        count = text.matches(old.as_ref()).count();
        if count == 0 {
            bail!("{}", not_found_message(text, old.as_ref(), path));
        }
    }
    if count > 1 && !replace_all {
        bail!(
            "找到 {count} 处匹配: {}；请提供更多上下文，或设置 replace_all=true",
            path.display()
        );
    }
    let updated = if replace_all {
        text.replace(old.as_ref(), new)
    } else {
        text.replacen(old.as_ref(), new, 1)
    };
    // model-supplied `new` is LF-only; keep the file's existing convention.
    let updated = align_line_endings(&updated, eol).unwrap_or(updated);
    Ok(AppliedPatch {
        text: updated,
        replacements: if replace_all { count } else { 1 },
    })
}

/// Rewrite line endings to the target style. CRLF input is normalized to LF
/// first so converting an already-CRLF needle is idempotent.
fn convert_newlines(text: &str, crlf: bool) -> String {
    let lf = text.replace("\r\n", "\n");
    if crlf { lf.replace('\n', "\r\n") } else { lf }
}

/// Normalize `content` to the file's line ending; None when it already fits.
fn align_line_endings(content: &str, eol: Option<&str>) -> Option<String> {
    match eol {
        Some("\r\n") if has_lone_lf(content) => Some(convert_newlines(content, true)),
        Some("\n") if content.contains("\r\n") => Some(convert_newlines(content, false)),
        _ => None,
    }
}

/// True when some `\n` is not part of a `\r\n` pair.
fn has_lone_lf(content: &str) -> bool {
    let bytes = content.as_bytes();
    bytes
        .iter()
        .enumerate()
        .any(|(index, &byte)| byte == b'\n' && (index == 0 || bytes[index - 1] != b'\r'))
}

/// Dominant line ending of the first 4 KiB: CRLF if any, else LF; None for an
/// empty or single-line file.
fn file_line_ending(bytes: &[u8]) -> Option<&'static str> {
    file_line_ending_text(&String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]))
}

/// Dominant line ending of the first 4 KiB of decoded text.
fn file_line_ending_text(text: &str) -> Option<&'static str> {
    let head: String = text.chars().take(4096).collect();
    if head.contains("\r\n") {
        Some("\r\n")
    } else if head.contains('\n') {
        Some("\n")
    } else {
        None
    }
}

fn not_found_message(text: &str, old: &str, path: &Path) -> String {
    let eol = if file_line_ending_text(text) == Some("\r\n") {
        "CRLF"
    } else {
        "LF"
    };
    let mut message = format!(
        "未找到要替换的文本: {}（文件换行符: {eol}；已按该换行符归一化后重试）",
        path.display()
    );
    if let Some(first) = old.lines().next().filter(|line| !line.trim().is_empty()) {
        if text.contains(first) {
            message.push_str("；old 首行存在，但后续内容或空白/缩进不一致");
        } else if let Some(file_line) = text.lines().find(|line| line.trim() == first.trim()) {
            message.push_str(&format!(
                "；old 首行空白不同：file {:?} / old {:?}（→=tab, ·=space）",
                visible_leading_whitespace(file_line),
                visible_leading_whitespace(first),
            ));
        } else {
            message.push_str("；old 首行不存在，检查空行、缩进、行号前缀或文件是否已变化");
        }
    }
    message
}

/// Render leading whitespace visibly so indentation drift is obvious.
fn visible_leading_whitespace(line: &str) -> String {
    let trimmed = line.trim_start();
    let mut out = String::with_capacity(line.len());
    for ch in line[..line.len() - trimmed.len()].chars() {
        out.push(match ch {
            '\t' => '→',
            ' ' => '·',
            other => other,
        });
    }
    out.push_str(trimmed);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syntax_check_reports_new_json_error() {
        let path = Path::new("x.json");
        assert!(
            syntax_error(path, Some(r#"{"a":1}"#), r#"{"a":"#).is_some(),
            "a new JSON error must be reported"
        );
        assert!(
            syntax_error(path, Some("{broken"), r#"{"a":"#).is_none(),
            "a file that was already broken is not a new error"
        );
        assert!(
            syntax_error(Path::new("x.txt"), Some("old"), "new").is_none(),
            "only JSON/YAML are checked"
        );
        assert!(syntax_error(Path::new("x.yaml"), None, "a: [1,").is_some());
        assert!(syntax_error(Path::new("x.yml"), None, "a: 1").is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn paged_read_allows_write() {
        use crate::turn_loop::test_support::{harness, spawn};
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        let runtime = harness.runtime();
        let dir = runtime.workspace.clone();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("paged.txt");
        let content: String = (1..=6000).map(|line| format!("line {line}\n")).collect();
        std::fs::write(&path, &content).unwrap();

        let first = read_file_inner(
            &runtime,
            json!({"path": "paged.txt", "offset": 1, "limit": 5000}),
        )
        .unwrap();
        assert_eq!(first["full_read"], json!(false), "{first}");
        assert_eq!(first["total_lines"], json!(6000), "{first}");
        assert_eq!(first["next_offset"], json!(5001), "{first}");

        let refused = write_file_inner(
            &runtime,
            json!({"path": "paged.txt", "content": "too soon\n"}),
        )
        .unwrap_err()
        .to_string();
        assert!(refused.contains("尚未完整读取"), "{refused}");

        let second = read_file_inner(
            &runtime,
            json!({"path": "paged.txt", "offset": 5001, "limit": 5000}),
        )
        .unwrap();
        assert_eq!(second["full_read"], json!(true), "{second}");

        let written = write_file_inner(
            &runtime,
            json!({"path": "paged.txt", "content": "replaced\n"}),
        );
        assert!(written.is_ok(), "{:?}", written.err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "replaced\n");

        let long_path = dir.join("long.txt");
        std::fs::write(&long_path, "x".repeat(120_000)).unwrap();
        let long = read_file_inner(&runtime, json!({"path": "long.txt"})).unwrap();
        assert_eq!(long["truncated"], json!(true), "{long}");
        assert!(long.get("next_offset").is_none(), "{long}");
        assert!(
            long["hint"].as_str().unwrap().contains("terminal"),
            "{long}"
        );
        harness.cleanup();
    }

    #[test]
    fn guard_regular_file_rejects_non_regular_and_oversized() {
        let root = std::env::temp_dir().join(format!("pish-fs-guard-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("small.txt");
        std::fs::write(&file, b"0123456789").unwrap();

        let err = guard_regular_file_with_limit(&file, 4).unwrap_err();
        assert!(err.to_string().contains("上限"), "{err:#}");
        let err = guard_regular_file(&root).unwrap_err();
        assert!(err.to_string().contains("普通文件"), "{err:#}");
        assert_eq!(guard_regular_file_with_limit(&file, 10).unwrap(), 10);
        assert_eq!(guard_regular_file(&file).unwrap(), 10);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn binary_content_is_refused_for_read() {
        let err = TextEncoding::decode_for_read(b"a\0b").unwrap_err();
        assert!(err.to_string().contains("二进制"), "{err}");
        assert!(TextEncoding::decode(b"a\0b").is_err());
        assert!(TextEncoding::decode(&[0xff, 0xfe, 0x41]).is_err());
    }

    #[test]
    fn read_file_caps_returned_content() {
        let big = "x".repeat(60_000);
        let lines = vec![big.as_str(), big.as_str(), big.as_str()];
        let (content, truncated, rendered, clipped) = render_lines(&lines, 0, lines.len());
        assert!(truncated);
        assert!(content.ends_with("[truncated]\n"));
        assert!(content.chars().count() <= MAX_READ_CHARS + 16);
        assert_eq!(rendered, 1, "the clipped line does not count as read");
        assert_eq!(clipped, Some(2), "the clipped line number is reported");
    }

    #[test]
    fn patch_matches_lf_needle_in_crlf_file() {
        let text = "fn a() {\r\n    old();\r\n}\r\n";
        let patch = apply_patch(
            text,
            "    old();\n}",
            "    new();\n}",
            false,
            Path::new("x.rs"),
        )
        .unwrap();
        assert_eq!(patch.replacements, 1);
        assert_eq!(patch.text, "fn a() {\r\n    new();\r\n}\r\n");
    }

    #[test]
    fn patch_matches_crlf_needle_in_lf_file() {
        let text = "a\nb\n";
        let patch = apply_patch(text, "a\r\nb", "A\r\nB", false, Path::new("x.txt")).unwrap();
        assert_eq!(patch.replacements, 1);
        assert_eq!(patch.text, "A\nB\n");
    }

    #[test]
    fn patch_replace_all_adapts_every_occurrence() {
        let text = "x\r\ny\r\nx\r\ny\r\n";
        let patch = apply_patch(text, "x\ny", "z", true, Path::new("x.txt")).unwrap();
        assert_eq!(patch.replacements, 2);
        assert_eq!(patch.text, "z\r\nz\r\n");
    }

    #[test]
    fn patch_rejects_ambiguous_match_without_replace_all() {
        assert!(apply_patch("x x", "x", "y", false, Path::new("x.txt")).is_err());
    }

    #[test]
    fn patch_mismatch_reports_crlf_and_first_line_state() {
        let error = apply_patch(
            "a\r\nb\r\n",
            "a\nc",
            "d",
            false,
            Path::new("src/telegram.rs"),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("CRLF"), "{error}");
        assert!(error.contains("old 首行存在"), "{error}");
        assert!(error.contains("src/telegram.rs"), "{error}");
    }

    #[test]
    fn file_line_ending_uses_first_4k() {
        assert_eq!(file_line_ending(b"a\r\nb\r\n"), Some("\r\n"));
        assert_eq!(file_line_ending(b"a\nb\n"), Some("\n"));
        assert_eq!(file_line_ending(b"single line"), None);
        assert_eq!(file_line_ending(b""), None);
    }

    #[test]
    fn align_line_endings_only_changes_mismatched_content() {
        assert!(align_line_endings("a\r\nb", Some("\r\n")).is_none());
        assert_eq!(
            align_line_endings("a\nb", Some("\r\n")).as_deref(),
            Some("a\r\nb")
        );
        assert_eq!(
            align_line_endings("a\r\nb", Some("\n")).as_deref(),
            Some("a\nb")
        );
        assert!(align_line_endings("a\nb", None).is_none());
    }

    #[test]
    fn utf16_round_trips_with_bom() {
        let text = "中文\r\nline two\n";
        for encoding in [TextEncoding::Utf16Le, TextEncoding::Utf16Be] {
            let bytes = encoding.encode(text);
            let (decoded, detected) = TextEncoding::decode(&bytes).unwrap();
            assert_eq!(decoded, text);
            assert_eq!(detected, encoding);
        }
    }

    #[test]
    fn utf16_without_bom_is_sniffed() {
        let text = "hello world\nsecond line\n";
        let mut bytes = Vec::new();
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let (decoded, detected) = TextEncoding::decode(&bytes).unwrap();
        assert_eq!(decoded, text);
        assert_eq!(detected, TextEncoding::Utf16Le);
    }

    #[test]
    fn legacy_8bit_is_rejected_instead_of_lossy_decoded() {
        // "中文" in GBK; not valid UTF-8 and not UTF-16.
        let error = TextEncoding::decode(&[0xD6, 0xD0, 0xCE, 0xC4]).unwrap_err();
        assert!(error.to_string().contains("GBK"), "{error}");
    }

    #[test]
    fn legacy_8bit_is_read_lossily_but_never_rewritten() {
        let bytes = [0xD6, 0xD0, 0xCE, 0xC4];
        let (text, encoding) = TextEncoding::decode_for_read(&bytes).unwrap();
        assert_eq!(encoding, TextEncoding::Legacy);
        assert!(text.contains('\u{FFFD}'));
        assert!(TextEncoding::decode(&bytes).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_follows_a_symlink_target() {
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!("pish-symlink-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target.txt");
        let link = dir.join("link.txt");
        std::fs::write(&target, "old").unwrap();
        symlink(&target, &link).unwrap();
        write_atomic(&link, b"new content").unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new content");
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the link itself must not be replaced"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn atomic_write_replaces_complete_file() {
        let dir = std::env::temp_dir().join(format!("pish-atomic-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("x.txt");
        std::fs::write(&path, "old").unwrap();
        write_atomic(&path, b"new content").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new content");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn patch_mismatch_points_at_indentation_drift() {
        let error = apply_patch(
            "\tif x {\n\t\ty();\n}\n",
            "    if x {\n        y();",
            "x",
            false,
            Path::new("x.rs"),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("空白不同"), "{error}");
        assert!(error.contains('→'), "{error}");
    }
}
