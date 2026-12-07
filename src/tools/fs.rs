use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use super::{ToolRuntime, parse_args, result_json};

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ReadFileArgs {
    /// File path, absolute or relative to the workspace.
    pub path: String,
    /// 1-based line number to start at.
    pub offset: Option<usize>,
    /// Maximum number of lines to return (default 2000, max 5000).
    pub limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WriteFileArgs {
    /// File path, absolute or relative to the workspace.
    pub path: String,
    /// Full file content.
    pub content: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct PatchArgs {
    /// File path, absolute or relative to the workspace.
    pub path: String,
    /// Exact text to replace.
    pub old: String,
    /// Replacement text.
    pub new: String,
    /// Replace every occurrence instead of requiring a unique match.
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

pub async fn read_file(runtime: &ToolRuntime, args: Value) -> String {
    result_json(read_file_inner(runtime, args))
}

fn read_file_inner(runtime: &ToolRuntime, args: Value) -> Result<Value> {
    let args: ReadFileArgs = parse_args(args).map_err(anyhow::Error::msg)?;
    let path = resolve_path(&runtime.workspace, &args.path);
    let bytes =
        std::fs::read(&path).with_context(|| format!("读取文件失败: {}", path.display()))?;
    if bytes.contains(&0) {
        return Err(anyhow!("文件包含二进制内容: {}", path.display()));
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();

    let offset = args.offset.unwrap_or(1).max(1);
    let limit = args.limit.unwrap_or(2000).clamp(1, 5000);
    let start = offset.saturating_sub(1).min(total);
    let end = (start + limit).min(total);
    let (content, truncated) = render_lines(&lines, start, end);
    // Only a read that covered the whole file authorizes a later overwrite.
    let full_read = offset <= 1 && start == 0 && end == total && !truncated;
    runtime
        .session
        .mark_read(&path, content_hash(&bytes), full_read);

    Ok(json!({
        "path": path.display().to_string(),
        "content": content,
        "total_lines": total,
        "truncated": truncated,
        "full_read": full_read,
    }))
}

fn render_lines(lines: &[&str], start: usize, end: usize) -> (String, bool) {
    let mut content = String::new();
    let mut used = 0usize;
    let mut truncated = end < lines.len();
    for (index, line) in lines[start..end].iter().enumerate() {
        let entry = format!("{:>6}\t{}\n", start + index + 1, line);
        let width = entry.chars().count();
        let remaining = MAX_READ_CHARS.saturating_sub(used);
        if width > remaining {
            content.extend(entry.chars().take(remaining));
            content.push_str("\n[truncated]\n");
            truncated = true;
            break;
        }
        used += width;
        content.push_str(&entry);
    }
    (content, truncated)
}

pub async fn write_file(runtime: &ToolRuntime, args: Value) -> String {
    result_json(write_file_inner(runtime, args))
}

fn write_file_inner(runtime: &ToolRuntime, args: Value) -> Result<Value> {
    let args: WriteFileArgs = parse_args(args).map_err(anyhow::Error::msg)?;
    let path = resolve_path(&runtime.workspace, &args.path);
    let existed = path.exists();
    let old_bytes = if existed {
        Some(std::fs::read(&path).with_context(|| format!("读取文件失败: {}", path.display()))?)
    } else {
        None
    };
    if let Some(bytes) = &old_bytes {
        let current = content_hash(bytes);
        match runtime.session.read_hash(&path) {
            Some(seen) if seen == current => {}
            Some(_) => {
                bail!("write_file 拒绝：文件在完整读取后已变化，请重新完整 read_file 后再写")
            }
            None => bail!(
                "write_file 拒绝：请先完整 read_file 读取该文件（offset=1 且读到文件末尾），再重试"
            ),
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("创建目录失败: {}", parent.display()))?;
    }
    // read_file hides CRLF (`str::lines` drops the `\r`), so a model rewriting
    // a Windows file would otherwise silently convert it to LF.
    let eol = old_bytes.as_deref().and_then(file_line_ending);
    let content = align_line_endings(&args.content, eol).unwrap_or(args.content);
    std::fs::write(&path, content.as_bytes())
        .with_context(|| format!("写入文件失败: {}", path.display()))?;
    runtime
        .session
        .mark_read(&path, content_hash(content.as_bytes()), true);
    let syntax_error = syntax_error(&path, old_bytes.as_deref(), &content);
    Ok(json!({
        "path": path.display().to_string(),
        "bytes": content.len(),
        "syntax_error": syntax_error,
    }))
}

/// Only report a syntax error the write introduced: a file that was already
/// broken (or a non-structured format) never triggers a warning.
fn syntax_error(path: &Path, old: Option<&[u8]>, new: &str) -> Option<String> {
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
    if let Some(bytes) = old {
        let old_text = String::from_utf8_lossy(bytes);
        if parse(old_text.as_ref()).is_err() {
            return None;
        }
    }
    parse(new)
        .err()
        .map(|err| format!("{extension} 语法错误: {err}"))
}

pub async fn patch(runtime: &ToolRuntime, args: Value) -> String {
    result_json(patch_inner(runtime, args))
}

fn patch_inner(runtime: &ToolRuntime, args: Value) -> Result<Value> {
    let args: PatchArgs = parse_args(args).map_err(anyhow::Error::msg)?;
    if args.old.is_empty() {
        return Err(anyhow!("old 不能为空"));
    }
    let path = resolve_path(&runtime.workspace, &args.path);
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("读取文件失败: {}", path.display()))?;
    let patch = apply_patch(
        &text,
        &args.old,
        &args.new,
        args.replace_all.unwrap_or(false),
        &path,
    )?;
    std::fs::write(&path, patch.text.as_bytes())
        .with_context(|| format!("写入文件失败: {}", path.display()))?;
    // The model now holds a patched view, not the full file: it must read the
    // file again before write_file may overwrite it.
    runtime.session.clear_read(&path);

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
/// empty or single-line file. Matches hermes' heuristic and keeps writes from
/// silently converting a CRLF checkout to LF.
fn file_line_ending(bytes: &[u8]) -> Option<&'static str> {
    let head = &bytes[..bytes.len().min(4096)];
    if head.windows(2).any(|pair| pair == b"\r\n") {
        Some("\r\n")
    } else if head.contains(&b'\n') {
        Some("\n")
    } else {
        None
    }
}

fn not_found_message(text: &str, old: &str, path: &Path) -> String {
    let eol = if file_line_ending(text.as_bytes()) == Some("\r\n") {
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
            syntax_error(path, Some(&br#"{"a":1}"#[..]), r#"{"a":"#).is_some(),
            "a new JSON error must be reported"
        );
        assert!(
            syntax_error(path, Some(&b"{broken"[..]), r#"{"a":"#).is_none(),
            "a file that was already broken is not a new error"
        );
        assert!(
            syntax_error(Path::new("x.txt"), Some(b"old"), "new").is_none(),
            "only JSON/YAML are checked"
        );
        assert!(syntax_error(Path::new("x.yaml"), None, "a: [1,").is_some());
        assert!(syntax_error(Path::new("x.yml"), None, "a: 1").is_none());
    }

    #[test]
    fn read_file_caps_returned_content() {
        let big = "x".repeat(60_000);
        let lines = vec![big.as_str(), big.as_str(), big.as_str()];
        let (content, truncated) = render_lines(&lines, 0, lines.len());
        assert!(truncated);
        assert!(content.ends_with("[truncated]\n"));
        assert!(content.chars().count() <= MAX_READ_CHARS + 16);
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
