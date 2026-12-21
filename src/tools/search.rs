use anyhow::{Result, anyhow, bail};
use globset::{Glob, GlobSet, GlobSetBuilder};
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{
    BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkContextKind, SinkMatch,
};
use ignore::WalkBuilder;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use super::fs::resolve_path;
use super::{ToolRuntime, parse_args, result_json};

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ListFilesArgs {
    /// Directory or file path, absolute or relative to the workspace; defaults
    /// to the workspace. An explicit file path is returned even when hidden or
    /// ignored; directory walks skip hidden entries and ignored paths
    /// (.gitignore/.ignore/Git excludes).
    pub path: Option<String>,
    /// Optional glob such as `*.rs` or `src/**`, matched against
    /// workspace-relative and absolute paths; invalid globs error. Filters
    /// directory walks; an explicit file path bypasses it.
    pub glob: Option<String>,
    /// Maximum number of files to return (default 1000, clamped 1-5000).
    pub limit: Option<usize>,
    /// Files to skip before applying `limit` (default 0, capped at 100000).
    pub offset: Option<usize>,
    /// `discovery` (default) is fast traversal order; `modified` sorts newest
    /// first and scans the whole tree.
    pub order: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SearchFilesArgs {
    /// Rust regular expression to search for; line-based (no multi-line matches,
    /// look-around, or backreferences).
    pub pattern: String,
    /// Directory or file path, absolute or relative to the workspace; defaults
    /// to the workspace. An explicit file path is searched even when hidden or
    /// ignored; directory walks skip hidden entries and ignored paths
    /// (.gitignore/.ignore/Git excludes).
    pub path: Option<String>,
    /// Optional glob such as `*.rs` or `src/**`, matched against
    /// workspace-relative and absolute paths; invalid globs error. Applies to
    /// directory walks and explicit file paths.
    pub glob: Option<String>,
    /// Maximum matches in content mode, or files in count mode (default 200,
    /// clamped 1-1000).
    pub limit: Option<usize>,
    /// `content` (default) returns matching lines; `count` returns per-file hit
    /// counts and the total hits counted.
    pub output_mode: Option<String>,
    /// Content mode only: lines of context before and after each match (default
    /// 0, capped at 10). Context rows use `path-line-text`.
    pub context: Option<usize>,
    /// Results to skip before applying `limit`: matches in content mode, files in
    /// count mode (default 0, capped at 100000).
    pub offset: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListOrder {
    Discovery,
    Modified,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchOutput {
    Content,
    Count,
}

pub async fn list_files(runtime: &ToolRuntime, args: Value) -> String {
    result_json(list_files_task(runtime, args).await)
}

async fn list_files_task(runtime: &ToolRuntime, args: Value) -> Result<Value> {
    let args: ListFilesArgs = parse_args(args).map_err(anyhow::Error::msg)?;
    let workspace = runtime.workspace.clone();
    let base = args
        .path
        .as_deref()
        .map(|path| resolve_path(&workspace, path))
        .unwrap_or_else(|| workspace.clone());
    let limit = args.limit.unwrap_or(1000).clamp(1, 5000);
    let offset = args.offset.unwrap_or(0).min(100_000);
    let order = match args.order.as_deref().unwrap_or("discovery") {
        "discovery" => ListOrder::Discovery,
        "modified" => ListOrder::Modified,
        other => bail!("order 无效: {other}（支持 discovery/modified）"),
    };
    let glob = args.glob;
    tokio::task::spawn_blocking(move || {
        list_files_blocking(&workspace, &base, glob.as_deref(), limit, offset, order)
    })
    .await
    .map_err(|err| anyhow!("list_files 任务失败: {err}"))?
}

fn list_files_blocking(
    workspace: &Path,
    base: &Path,
    glob: Option<&str>,
    limit: usize,
    offset: usize,
    order: ListOrder,
) -> Result<Value> {
    let globset = build_glob(glob)?;

    if base.is_file() {
        let files = if offset == 0 {
            vec![display_path(workspace, base)]
        } else {
            Vec::new()
        };
        return Ok(json!({
            "files": files,
            "total_count": 1,
            "truncated": false,
        }));
    }

    // Discovery can stop one past the requested page: that is enough to prove
    // more files exist. Modified order needs the whole tree to sort correctly.
    let scan_all = order == ListOrder::Modified;
    let cap = if scan_all {
        usize::MAX
    } else {
        offset.saturating_add(limit).saturating_add(1)
    };
    let mut entries: Vec<(SystemTime, String)> = Vec::new();
    let mut walk_errors = 0usize;

    for entry in WalkBuilder::new(base).hidden(true).git_ignore(true).build() {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                log::warn!("遍历 {} 失败: {err}", base.display());
                walk_errors += 1;
                continue;
            }
        };
        if !entry
            .file_type()
            .map(|kind| kind.is_file())
            .unwrap_or(false)
        {
            continue;
        }
        if !glob_matches(globset.as_ref(), workspace, entry.path()) {
            continue;
        }
        let modified = if scan_all {
            entry
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .unwrap_or(UNIX_EPOCH)
        } else {
            UNIX_EPOCH
        };
        entries.push((modified, display_path(workspace, entry.path())));
        if entries.len() >= cap {
            break;
        }
    }

    let total_count = entries.len();
    if scan_all {
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    }
    let truncated = total_count > offset.saturating_add(limit);
    entries.drain(..offset.min(entries.len()));
    entries.truncate(limit);
    let files: Vec<String> = entries.into_iter().map(|(_, path)| path).collect();
    let next_offset = truncated.then_some(offset.saturating_add(files.len()));

    let mut result = json!({
        "files": files,
        "total_count": total_count,
        "truncated": truncated,
    });
    if truncated {
        result["limit_reason"] = json!("result_limit");
        result["next_offset"] = json!(next_offset);
    }
    // A capped discovery walk only knows more files exist; walk errors mean
    // the count may be missing files in either order.
    if walk_errors > 0 || (truncated && !scan_all) {
        result["total_count_is_lower_bound"] = json!(true);
    }
    if walk_errors > 0 {
        result["warning"] = json!(format!("{walk_errors} 个路径遍历失败，结果可能不完整"));
    }
    Ok(result)
}

pub async fn search_files(runtime: &ToolRuntime, args: Value) -> String {
    result_json(search_files_task(runtime, args).await)
}

async fn search_files_task(runtime: &ToolRuntime, args: Value) -> Result<Value> {
    let args: SearchFilesArgs = parse_args(args).map_err(anyhow::Error::msg)?;
    let workspace = runtime.workspace.clone();
    let base = args
        .path
        .as_deref()
        .map(|path| resolve_path(&workspace, path))
        .unwrap_or_else(|| workspace.clone());
    let limit = args.limit.unwrap_or(200).clamp(1, 1000);
    let context = args.context.unwrap_or(0).min(10);
    let offset = args.offset.unwrap_or(0).min(100_000);
    let output = match args.output_mode.as_deref().unwrap_or("content") {
        "content" => SearchOutput::Content,
        "count" => SearchOutput::Count,
        other => bail!("output_mode 无效: {other}（支持 content/count）"),
    };
    let pattern = args.pattern;
    let glob = args.glob;
    tokio::task::spawn_blocking(move || {
        search_files_blocking(
            &workspace,
            &base,
            &pattern,
            glob.as_deref(),
            limit,
            output,
            context,
            offset,
        )
    })
    .await
    .map_err(|err| anyhow!("search_files 任务失败: {err}"))?
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper; a parameter struct would only rename the same values without a second call site to justify it"
)]
fn search_files_blocking(
    workspace: &Path,
    base: &Path,
    pattern: &str,
    glob: Option<&str>,
    limit: usize,
    output: SearchOutput,
    context: usize,
    offset: usize,
) -> Result<Value> {
    let matcher = RegexMatcherBuilder::new()
        .build(pattern)
        .map_err(|err| anyhow!("正则无效: {err}"))?;
    let globset = build_glob(glob)?;
    let mut searcher = SearcherBuilder::new()
        .line_number(true)
        .before_context(context)
        .after_context(context)
        .binary_detection(BinaryDetection::quit(b'\0'))
        .build();
    // One past the requested page proves more results exist without over-reading.
    let cap = offset.saturating_add(limit).saturating_add(1);
    let mut content_blocks: Vec<ContentBlock> = Vec::new();
    let mut file_counts: Vec<(String, usize)> = Vec::new();
    let mut failed = 0usize;
    let mut failed_paths = Vec::new();
    let mut walk_errors = 0usize;

    for entry in WalkBuilder::new(base).hidden(true).git_ignore(true).build() {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                log::warn!("遍历 {} 失败: {err}", base.display());
                walk_errors += 1;
                continue;
            }
        };
        if !entry
            .file_type()
            .map(|kind| kind.is_file())
            .unwrap_or(false)
        {
            continue;
        }
        if !glob_matches(globset.as_ref(), workspace, entry.path()) {
            continue;
        }

        let display = display_path(workspace, entry.path());
        match output {
            SearchOutput::Content => {
                let mut sink = ContentSink {
                    display: &display,
                    blocks: &mut content_blocks,
                    cap,
                    current: None,
                    pending: Vec::new(),
                };
                if let Err(err) = searcher.search_path(&matcher, entry.path(), &mut sink) {
                    log::warn!("搜索 {} 失败: {err}", entry.path().display());
                    failed += 1;
                    if failed_paths.len() < 3 {
                        failed_paths.push(display.clone());
                    }
                }
                if content_blocks.len() >= cap {
                    break;
                }
            }
            SearchOutput::Count => {
                let mut sink = CountSink { count: 0 };
                match searcher.search_path(&matcher, entry.path(), &mut sink) {
                    Ok(()) => {
                        if sink.count > 0 {
                            file_counts.push((display, sink.count));
                            if file_counts.len() >= cap {
                                break;
                            }
                        }
                    }
                    Err(err) => {
                        log::warn!("搜索 {} 失败: {err}", entry.path().display());
                        failed += 1;
                        if failed_paths.len() < 3 {
                            failed_paths.push(display);
                        }
                    }
                }
            }
        }
    }

    let truncated = match output {
        SearchOutput::Content => content_blocks.len() > offset.saturating_add(limit),
        SearchOutput::Count => file_counts.len() > offset.saturating_add(limit),
    };
    let mut clipped_lines = 0usize;

    let mut result = match output {
        SearchOutput::Content => {
            let total_count = content_blocks.len();
            let start = offset.min(content_blocks.len());
            // The skipped match emitted the lines between it and this page's
            // first match as its own after-context; copy them back so the page
            // still starts with the context its match had.
            if context > 0
                && start > 0
                && start < content_blocks.len()
                && !content_blocks[start].has_before
                && content_blocks[start - 1].file == content_blocks[start].file
            {
                let (before_page, page) = content_blocks.split_at_mut(start);
                let previous = &before_page[start - 1];
                let after = &previous.rows[previous.match_index + 1..];
                let mut rows = after[after.len().saturating_sub(context)..].to_vec();
                rows.append(&mut page[0].rows);
                page[0].rows = rows;
            }
            content_blocks.drain(..start);
            content_blocks.truncate(limit);
            let rows: Vec<String> = content_blocks
                .into_iter()
                .flat_map(|block| block.rows)
                .collect();
            clipped_lines = rows
                .iter()
                .filter(|row| row.contains("[… line truncated]"))
                .count();
            json!({
                "matches": rows,
                "total_count": total_count,
                "truncated": truncated,
            })
        }
        SearchOutput::Count => {
            let total_count: usize = file_counts.iter().map(|(_, count)| *count).sum();
            file_counts.drain(..offset.min(file_counts.len()));
            file_counts.truncate(limit);
            let counts: BTreeMap<&str, usize> = file_counts
                .iter()
                .map(|(path, count)| (path.as_str(), *count))
                .collect();
            json!({
                "counts": counts,
                "total_count": total_count,
                "truncated": truncated,
            })
        }
    };
    if truncated {
        result["limit_reason"] = json!("result_limit");
    }
    let mut hints = Vec::new();
    if clipped_lines > 0 {
        result["clipped_lines"] = json!(clipped_lines);
        hints.push(
            "匹配行超过 4000 字符已裁剪；用 read_file path=<匹配行的路径> offset=<行号> limit=1 读取完整行。",
        );
    }
    if truncated && offset >= 100_000 {
        result["offset_limit_reached"] = json!(true);
        hints.push("offset 已达 100000 上限；请用 path 或 glob 缩小范围继续搜索。");
    }
    if !hints.is_empty() {
        result["hint"] = json!(hints.join(" "));
    }
    // A capped scan or any skipped path means the count is incomplete.
    if truncated || failed > 0 || walk_errors > 0 {
        result["total_count_is_lower_bound"] = json!(true);
    }
    let mut warnings = Vec::new();
    if failed > 0 {
        let mut detail = String::new();
        if !failed_paths.is_empty() {
            detail = format!("（{}", failed_paths.join(", "));
            if failed > failed_paths.len() {
                detail.push_str(" 等");
            }
            detail.push('）');
        }
        warnings.push(format!("{failed} 个文件搜索失败{detail}"));
    }
    if walk_errors > 0 {
        warnings.push(format!("{walk_errors} 个路径遍历失败"));
    }
    if !warnings.is_empty() {
        result["warning"] = json!(format!("{}，结果可能不完整", warnings.join("；")));
    }
    Ok(result)
}

/// One match plus its context rows. `match_index` locates the match row so a
/// later page can borrow before-context from the block it skipped.
struct ContentBlock {
    file: String,
    rows: Vec<String>,
    match_index: usize,
    has_before: bool,
}

/// One minified line must not blow up a result page: the path prefix is extra.
const MAX_RESULT_LINE_CHARS: usize = 4_000;

fn clip_result_line(line: &str) -> String {
    let mut clipped: String = line.chars().take(MAX_RESULT_LINE_CHARS).collect();
    if line.chars().count() > MAX_RESULT_LINE_CHARS {
        clipped.push_str(" [… line truncated]");
    }
    clipped
}

/// Content-mode output: one block per match, so a page can be cut at match
/// boundaries and each match keeps its context after paging.
struct ContentSink<'a> {
    display: &'a str,
    blocks: &'a mut Vec<ContentBlock>,
    /// Stop after this many matches (page end plus one to detect truncation).
    cap: usize,
    /// Block receiving after-context lines of the current match.
    current: Option<usize>,
    /// Before-context lines waiting for their match.
    pending: Vec<String>,
}

impl Sink for ContentSink<'_> {
    type Error = std::io::Error;

    fn matched(
        &mut self,
        _searcher: &Searcher,
        mat: &SinkMatch<'_>,
    ) -> std::result::Result<bool, Self::Error> {
        if self.blocks.len() >= self.cap {
            return Ok(false);
        }
        let line = String::from_utf8_lossy(mat.bytes());
        let line = clip_result_line(line.trim_end());
        let mut rows = std::mem::take(&mut self.pending);
        let match_index = rows.len();
        let has_before = match_index > 0;
        rows.push(format!(
            "{}:{}:{}",
            self.display,
            mat.line_number().unwrap_or(0),
            line
        ));
        self.blocks.push(ContentBlock {
            file: self.display.to_string(),
            rows,
            match_index,
            has_before,
        });
        self.current = Some(self.blocks.len() - 1);
        Ok(self.blocks.len() < self.cap)
    }

    fn context(
        &mut self,
        _searcher: &Searcher,
        ctx: &SinkContext<'_>,
    ) -> std::result::Result<bool, Self::Error> {
        if self.blocks.len() >= self.cap {
            return Ok(false);
        }
        let line = String::from_utf8_lossy(ctx.bytes());
        let line = clip_result_line(line.trim_end());
        let row = format!(
            "{}-{}-{}",
            self.display,
            ctx.line_number().unwrap_or(0),
            line
        );
        // Before-context belongs to the match that follows it.
        match ctx.kind() {
            SinkContextKind::Before => self.pending.push(row),
            _ => match self.current {
                Some(index) => self.blocks[index].rows.push(row),
                None => self.pending.push(row),
            },
        }
        Ok(true)
    }

    fn context_break(&mut self, _searcher: &Searcher) -> std::result::Result<bool, Self::Error> {
        self.current = None;
        Ok(true)
    }
}

/// Count every match in one file: `rg -c` semantics, no per-file cap.
struct CountSink {
    count: usize,
}

impl Sink for CountSink {
    type Error = std::io::Error;

    fn matched(
        &mut self,
        _searcher: &Searcher,
        _mat: &SinkMatch<'_>,
    ) -> std::result::Result<bool, Self::Error> {
        self.count += 1;
        Ok(true)
    }
}

fn build_glob(glob: Option<&str>) -> Result<Option<GlobSet>> {
    let Some(glob) = glob else {
        return Ok(None);
    };
    let mut builder = GlobSetBuilder::new();
    builder.add(Glob::new(glob).map_err(|err| anyhow!("glob 无效: {err}"))?);
    Ok(Some(builder.build()?))
}

fn glob_matches(globset: Option<&GlobSet>, workspace: &Path, path: &Path) -> bool {
    let Some(globset) = globset else {
        return true;
    };
    let relative = path.strip_prefix(workspace).unwrap_or(path);
    globset.is_match(relative) || globset.is_match(path)
}

fn display_path(workspace: &Path, path: &Path) -> String {
    path.strip_prefix(workspace)
        .unwrap_or(path)
        .display()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn temp_workspace(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("pish-search-test-{name}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn list_and_search_skip_hidden_git_and_ignored_files() {
        let workspace = temp_workspace("hidden");
        fs::create_dir_all(workspace.join(".git")).unwrap();
        fs::write(workspace.join(".git/config"), "secret").unwrap();
        fs::create_dir_all(workspace.join(".hidden")).unwrap();
        fs::write(workspace.join(".hidden/secret.txt"), "secret").unwrap();
        fs::write(workspace.join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(workspace.join("ignored.txt"), "secret").unwrap();
        fs::write(workspace.join("visible.txt"), "secret").unwrap();

        let listed =
            list_files_blocking(&workspace, &workspace, None, 100, 0, ListOrder::Discovery)
                .unwrap();
        let files = listed["files"].as_array().unwrap();
        assert!(files.iter().any(|file| file == "visible.txt"), "{listed}");
        assert!(
            files.iter().all(|file| {
                let file = file.as_str().unwrap_or("");
                file != ".git/config" && file != ".hidden/secret.txt" && file != "ignored.txt"
            }),
            "{listed}"
        );

        let found = search_files_blocking(
            &workspace,
            &workspace,
            "secret",
            None,
            100,
            SearchOutput::Content,
            0,
            0,
        )
        .unwrap();
        let matches = found["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 1, "{found}");
        assert!(matches[0].as_str().unwrap().contains("visible.txt"));

        let _ = fs::remove_dir_all(workspace);
    }

    #[test]
    fn explicit_file_still_works_for_hidden_paths() {
        let workspace = temp_workspace("explicit");
        fs::create_dir_all(workspace.join(".git")).unwrap();
        fs::write(workspace.join(".git/config"), "secret").unwrap();

        let listed = list_files_blocking(
            &workspace,
            &workspace.join(".git/config"),
            None,
            100,
            0,
            ListOrder::Discovery,
        )
        .unwrap();
        assert_eq!(listed["files"][0], ".git/config");

        let _ = fs::remove_dir_all(workspace);
    }

    #[test]
    fn search_truncation_reports_lower_bound() {
        let workspace = temp_workspace("search-truncated");
        for name in ["a.txt", "b.txt", "c.txt"] {
            fs::write(workspace.join(name), "hit\n").unwrap();
        }

        let found = search_files_blocking(
            &workspace,
            &workspace,
            "hit",
            None,
            2,
            SearchOutput::Content,
            0,
            0,
        )
        .unwrap();
        assert_eq!(found["matches"].as_array().unwrap().len(), 2, "{found}");
        assert_eq!(found["total_count"], 3, "{found}");
        assert_eq!(found["truncated"], true, "{found}");
        assert_eq!(found["total_count_is_lower_bound"], true, "{found}");
        assert_eq!(found["limit_reason"], "result_limit", "{found}");

        let _ = fs::remove_dir_all(workspace);
    }

    #[test]
    fn search_at_limit_is_not_truncated() {
        let workspace = temp_workspace("search-exact");
        fs::write(workspace.join("a.txt"), "hit\n").unwrap();
        fs::write(workspace.join("b.txt"), "hit\n").unwrap();

        let found = search_files_blocking(
            &workspace,
            &workspace,
            "hit",
            None,
            2,
            SearchOutput::Content,
            0,
            0,
        )
        .unwrap();
        assert_eq!(found["total_count"], 2, "{found}");
        assert_eq!(found["truncated"], false, "{found}");
        assert!(found.get("limit_reason").is_none(), "{found}");
        assert!(found.get("total_count_is_lower_bound").is_none(), "{found}");

        let _ = fs::remove_dir_all(workspace);
    }

    #[test]
    fn search_count_mode_aggregates_by_file() {
        let workspace = temp_workspace("search-count");
        fs::write(workspace.join("a.txt"), "hit\nhit\n").unwrap();
        fs::write(workspace.join("b.txt"), "hit\n").unwrap();

        let found = search_files_blocking(
            &workspace,
            &workspace,
            "hit",
            None,
            10,
            SearchOutput::Count,
            0,
            0,
        )
        .unwrap();
        assert_eq!(found["counts"]["a.txt"], 2, "{found}");
        assert_eq!(found["counts"]["b.txt"], 1, "{found}");
        assert_eq!(found["total_count"], 3, "{found}");
        assert!(found.get("matches").is_none(), "{found}");

        let _ = fs::remove_dir_all(workspace);
    }

    #[test]
    fn count_mode_counts_every_hit_in_a_file() {
        let workspace = temp_workspace("search-count-all");
        fs::write(workspace.join("a.txt"), "hit\nhit\nhit\n").unwrap();

        // limit=1 is one file in count mode, not one match.
        let found = search_files_blocking(
            &workspace,
            &workspace,
            "hit",
            None,
            1,
            SearchOutput::Count,
            0,
            0,
        )
        .unwrap();
        assert_eq!(found["counts"]["a.txt"], 3, "{found}");
        assert_eq!(found["total_count"], 3, "{found}");
        assert_eq!(found["truncated"], false, "{found}");

        let _ = fs::remove_dir_all(workspace);
    }

    #[test]
    fn count_mode_truncates_by_file_count() {
        let workspace = temp_workspace("search-count-truncated");
        fs::write(workspace.join("a.txt"), "hit\n").unwrap();
        fs::write(workspace.join("b.txt"), "hit\n").unwrap();

        let found = search_files_blocking(
            &workspace,
            &workspace,
            "hit",
            None,
            1,
            SearchOutput::Count,
            0,
            0,
        )
        .unwrap();
        assert_eq!(found["counts"].as_object().unwrap().len(), 1, "{found}");
        assert_eq!(found["truncated"], true, "{found}");
        assert_eq!(found["total_count_is_lower_bound"], true, "{found}");
        assert_eq!(found["limit_reason"], "result_limit", "{found}");

        let _ = fs::remove_dir_all(workspace);
    }

    #[test]
    fn list_at_limit_is_not_truncated() {
        let workspace = temp_workspace("list-exact");
        fs::write(workspace.join("a.txt"), "a").unwrap();
        fs::write(workspace.join("b.txt"), "b").unwrap();

        let listed =
            list_files_blocking(&workspace, &workspace, None, 2, 0, ListOrder::Discovery).unwrap();
        assert_eq!(listed["total_count"], 2, "{listed}");
        assert_eq!(listed["truncated"], false, "{listed}");
        assert!(listed.get("limit_reason").is_none(), "{listed}");

        let _ = fs::remove_dir_all(workspace);
    }

    #[test]
    fn list_discovery_truncation_reports_lower_bound_and_next_offset() {
        let workspace = temp_workspace("list-truncated");
        for name in ["a.txt", "b.txt", "c.txt"] {
            fs::write(workspace.join(name), "x").unwrap();
        }

        let listed =
            list_files_blocking(&workspace, &workspace, None, 2, 0, ListOrder::Discovery).unwrap();
        assert_eq!(listed["total_count"], 3, "{listed}");
        assert_eq!(listed["truncated"], true, "{listed}");
        assert_eq!(listed["total_count_is_lower_bound"], true, "{listed}");
        assert_eq!(listed["limit_reason"], "result_limit", "{listed}");
        assert_eq!(listed["next_offset"], 2, "{listed}");

        let page =
            list_files_blocking(&workspace, &workspace, None, 2, 2, ListOrder::Discovery).unwrap();
        assert_eq!(page["files"].as_array().unwrap().len(), 1, "{page}");
        assert_eq!(page["truncated"], false, "{page}");
        assert!(page.get("next_offset").is_none(), "{page}");

        let collect = |offset| {
            let value = list_files_blocking(
                &workspace,
                &workspace,
                None,
                2,
                offset,
                ListOrder::Discovery,
            )
            .unwrap();
            (
                value["files"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|file| file.as_str().unwrap().to_string())
                    .collect::<Vec<_>>(),
                value["next_offset"].as_u64().map(|value| value as usize),
            )
        };
        let (first, next) = collect(0);
        let (second, rest) = collect(next.unwrap());
        let mut all = first;
        all.extend(second);
        all.sort();
        assert_eq!(
            all,
            vec!["a.txt", "b.txt", "c.txt"],
            "paging covers every file"
        );
        assert!(rest.is_none());

        let _ = fs::remove_dir_all(workspace);
    }

    #[test]
    fn list_modified_offset_pages_sorted_results() {
        let workspace = temp_workspace("list-modified-offset");
        for (name, mtime) in [("a.txt", 1_000), ("b.txt", 2_000), ("c.txt", 3_000)] {
            fs::write(workspace.join(name), "x").unwrap();
            set_mtime(&workspace.join(name), mtime);
        }
        let page =
            list_files_blocking(&workspace, &workspace, None, 2, 1, ListOrder::Modified).unwrap();
        assert_eq!(page["files"], json!(["b.txt", "a.txt"]), "{page}");
        assert_eq!(page["total_count"], 3, "{page}");
        assert_eq!(page["truncated"], false, "{page}");
        let _ = fs::remove_dir_all(workspace);
    }

    #[test]
    fn list_modified_sorts_newest_first() {
        let workspace = temp_workspace("list-modified");
        let old = workspace.join("old.txt");
        let new = workspace.join("new.txt");
        fs::write(&old, "old").unwrap();
        fs::write(&new, "new").unwrap();
        set_mtime(&old, 1_000);
        set_mtime(&new, 2_000);

        let listed =
            list_files_blocking(&workspace, &workspace, None, 10, 0, ListOrder::Modified).unwrap();
        assert_eq!(listed["files"], json!(["new.txt", "old.txt"]), "{listed}");
        assert_eq!(listed["total_count"], 2, "{listed}");
        assert_eq!(listed["truncated"], false, "{listed}");

        let _ = fs::remove_dir_all(workspace);
    }

    #[test]
    fn long_match_line_is_clipped() {
        let workspace = temp_workspace("search-long-line");
        let long = "x".repeat(20_000);
        fs::write(workspace.join("long.txt"), format!("{long}\n")).unwrap();
        fs::write(workspace.join("context.txt"), format!("{long}\nhit\n")).unwrap();

        let found = search_files_blocking(
            &workspace,
            &workspace,
            "x",
            None,
            10,
            SearchOutput::Content,
            0,
            0,
        )
        .unwrap();
        let rendered = found.to_string();
        assert!(rendered.contains("line truncated"), "{rendered}");
        assert!(found["clipped_lines"].as_u64().unwrap() >= 1, "{found}");
        assert!(
            found["hint"].as_str().unwrap().contains("read_file"),
            "{found}"
        );
        assert!(
            !rendered.contains(&"x".repeat(20_000)),
            "an unbounded line must not reach the result"
        );
        let rows = found["matches"].as_array().unwrap();
        assert_eq!(rows.len(), 2, "both files hold the long line: {found}");
        assert!(
            rows.iter()
                .all(|row| row.as_str().unwrap().chars().count() <= MAX_RESULT_LINE_CHARS + 100),
            "the clip bound applies to the line itself"
        );

        let found = search_files_blocking(
            &workspace,
            &workspace,
            "hit",
            None,
            10,
            SearchOutput::Content,
            1,
            0,
        )
        .unwrap();
        let rendered = found.to_string();
        assert!(
            rendered.contains("line truncated"),
            "context lines are clipped too: {rendered}"
        );
        assert!(!rendered.contains(&"x".repeat(20_000)), "{rendered}");
        let _ = fs::remove_dir_all(workspace);
    }

    #[test]
    fn content_mode_includes_context_lines() {
        let workspace = temp_workspace("search-context");
        fs::write(workspace.join("a.txt"), "one\ntwo\nhit\nfour\nfive\n").unwrap();

        let found = search_files_blocking(
            &workspace,
            &workspace,
            "hit",
            None,
            10,
            SearchOutput::Content,
            1,
            0,
        )
        .unwrap();
        assert_eq!(
            found["matches"],
            json!(["a.txt-2-two", "a.txt:3:hit", "a.txt-4-four"]),
            "{found}"
        );
        assert_eq!(found["total_count"], 1, "{found}");

        let _ = fs::remove_dir_all(workspace);
    }

    #[test]
    fn content_offset_skips_matches() {
        let workspace = temp_workspace("search-offset");
        fs::write(workspace.join("a.txt"), "hit one\nhit two\nhit three\n").unwrap();

        let found = search_files_blocking(
            &workspace,
            &workspace,
            "hit",
            None,
            1,
            SearchOutput::Content,
            0,
            1,
        )
        .unwrap();
        assert_eq!(found["matches"], json!(["a.txt:2:hit two"]), "{found}");
        assert_eq!(found["total_count"], 3, "{found}");
        assert_eq!(found["truncated"], true, "{found}");

        let _ = fs::remove_dir_all(workspace);
    }

    #[test]
    fn content_offset_keeps_shared_before_context() {
        let workspace = temp_workspace("search-offset-context");
        fs::write(workspace.join("a.txt"), "hit\nx\nhit\n").unwrap();

        // `x` is emitted as the first match's after-context; the second page
        // must still show it above its own match.
        let found = search_files_blocking(
            &workspace,
            &workspace,
            "hit",
            None,
            1,
            SearchOutput::Content,
            1,
            1,
        )
        .unwrap();
        let matches = found["matches"].as_array().unwrap();
        assert_eq!(
            matches.first().and_then(Value::as_str),
            Some("a.txt-2-x"),
            "{found}"
        );
        assert_eq!(
            matches.last().and_then(Value::as_str),
            Some("a.txt:3:hit"),
            "{found}"
        );
        assert_eq!(found["total_count"], 2, "{found}");
        assert_eq!(found["truncated"], false, "{found}");

        let _ = fs::remove_dir_all(workspace);
    }

    #[test]
    fn content_offset_does_not_leak_previous_file_context() {
        let workspace = temp_workspace("search-cross-file-context");
        fs::write(workspace.join("a.txt"), "hit\nA1\nA2\n").unwrap();
        fs::write(workspace.join("b.txt"), "hit\nB1\nB2\n").unwrap();

        let found = search_files_blocking(
            &workspace,
            &workspace,
            "hit",
            None,
            10,
            SearchOutput::Content,
            2,
            1,
        )
        .unwrap();
        let rows = found["matches"].as_array().unwrap();
        let match_row = rows
            .iter()
            .find(|row| row.as_str().unwrap().contains(":1:"))
            .unwrap();
        let prefix = match_row.as_str().unwrap().split(":1:").next().unwrap();
        assert!(
            rows.iter()
                .all(|row| row.as_str().unwrap().starts_with(prefix)),
            "previous file context leaked into the page: {found}"
        );
        assert_eq!(found["total_count"], 2, "{found}");
        let _ = fs::remove_dir_all(workspace);
    }

    #[test]
    fn count_offset_keeps_the_total_across_skipped_files() {
        let workspace = temp_workspace("search-count-offset");
        for name in ["a.txt", "b.txt", "c.txt"] {
            fs::write(workspace.join(name), "hit\n").unwrap();
        }

        let found = search_files_blocking(
            &workspace,
            &workspace,
            "hit",
            None,
            1,
            SearchOutput::Count,
            0,
            1,
        )
        .unwrap();
        assert_eq!(found["counts"].as_object().unwrap().len(), 1, "{found}");
        assert_eq!(found["total_count"], 3, "{found}");
        assert_eq!(found["truncated"], true, "{found}");

        let _ = fs::remove_dir_all(workspace);
    }

    fn set_mtime(path: &Path, secs: u64) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(UNIX_EPOCH + std::time::Duration::from_secs(secs))
            .unwrap();
    }
}
