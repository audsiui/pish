use anyhow::{Result, anyhow, bail};
use globset::{Glob, GlobSet, GlobSetBuilder};
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkMatch};
use ignore::WalkBuilder;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use super::fs::resolve_path;
use super::{ToolRuntime, parse_args, result_json};

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ListFilesArgs {
    /// Directory or file path; defaults to the workspace.
    pub path: Option<String>,
    /// Optional glob such as `*.rs` or `src/**`.
    pub glob: Option<String>,
    /// Maximum number of files to return (default 1000, max 5000).
    pub limit: Option<usize>,
    /// `discovery` (default) is fast traversal order; `modified` sorts newest
    /// first and scans the whole tree.
    pub order: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SearchFilesArgs {
    /// Regular expression to search for.
    pub pattern: String,
    /// Directory or file path; defaults to the workspace.
    pub path: Option<String>,
    /// Optional glob such as `*.rs` or `src/**`.
    pub glob: Option<String>,
    /// Maximum matches in content mode, or files in count mode (default 200,
    /// max 1000).
    pub limit: Option<usize>,
    /// `content` (default) returns matching lines; `count` returns per-file
    /// hit counts.
    pub output_mode: Option<String>,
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
    let order = match args.order.as_deref().unwrap_or("discovery") {
        "discovery" => ListOrder::Discovery,
        "modified" => ListOrder::Modified,
        other => bail!("order 无效: {other}（支持 discovery/modified）"),
    };
    let glob = args.glob;
    tokio::task::spawn_blocking(move || {
        list_files_blocking(&workspace, &base, glob.as_deref(), limit, order)
    })
    .await
    .map_err(|err| anyhow!("list_files 任务失败: {err}"))?
}

fn list_files_blocking(
    workspace: &Path,
    base: &Path,
    glob: Option<&str>,
    limit: usize,
    order: ListOrder,
) -> Result<Value> {
    let globset = build_glob(glob)?;

    if base.is_file() {
        return Ok(json!({
            "files": [display_path(workspace, base)],
            "total_count": 1,
            "truncated": false,
        }));
    }

    // Discovery can stop one past the limit: that is enough to prove more
    // files exist. Modified order needs the whole tree to sort correctly.
    let scan_all = order == ListOrder::Modified;
    let cap = if scan_all {
        usize::MAX
    } else {
        limit.saturating_add(1)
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
        entries.sort_by(|left, right| right.0.cmp(&left.0));
    }
    let truncated = total_count > limit;
    entries.truncate(limit);
    let files: Vec<String> = entries.into_iter().map(|(_, path)| path).collect();

    let mut result = json!({
        "files": files,
        "total_count": total_count,
        "truncated": truncated,
    });
    if truncated {
        result["limit_reason"] = json!("result_limit");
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
    let output = match args.output_mode.as_deref().unwrap_or("content") {
        "content" => SearchOutput::Content,
        "count" => SearchOutput::Count,
        other => bail!("output_mode 无效: {other}（支持 content/count）"),
    };
    let pattern = args.pattern;
    let glob = args.glob;
    tokio::task::spawn_blocking(move || {
        search_files_blocking(&workspace, &base, &pattern, glob.as_deref(), limit, output)
    })
    .await
    .map_err(|err| anyhow!("search_files 任务失败: {err}"))?
}

fn search_files_blocking(
    workspace: &Path,
    base: &Path,
    pattern: &str,
    glob: Option<&str>,
    limit: usize,
    output: SearchOutput,
) -> Result<Value> {
    let matcher = RegexMatcherBuilder::new()
        .build(pattern)
        .map_err(|err| anyhow!("正则无效: {err}"))?;
    let globset = build_glob(glob)?;
    let mut searcher = SearcherBuilder::new()
        .line_number(true)
        .binary_detection(BinaryDetection::quit(b'\0'))
        .build();
    // One past the limit proves more results exist without over-reading.
    let cap = limit.saturating_add(1);
    let mut content_matches = Vec::new();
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
                let mut sink = MatchSink {
                    display: &display,
                    out: &mut content_matches,
                    cap,
                };
                if let Err(err) = searcher.search_path(&matcher, entry.path(), &mut sink) {
                    log::warn!("搜索 {} 失败: {err}", entry.path().display());
                    failed += 1;
                    if failed_paths.len() < 3 {
                        failed_paths.push(display.clone());
                    }
                }
                if content_matches.len() >= cap {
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
        SearchOutput::Content => content_matches.len() > limit,
        SearchOutput::Count => file_counts.len() > limit,
    };

    let mut result = match output {
        SearchOutput::Content => {
            let total_count = content_matches.len();
            content_matches.truncate(limit);
            let rows: Vec<String> = content_matches.iter().map(SearchMatch::row).collect();
            json!({
                "matches": rows,
                "total_count": total_count,
                "truncated": truncated,
            })
        }
        SearchOutput::Count => {
            file_counts.truncate(limit);
            let total_count: usize = file_counts.iter().map(|(_, count)| *count).sum();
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

struct SearchMatch {
    path: String,
    line: u64,
    content: String,
}

impl SearchMatch {
    fn row(&self) -> String {
        format!("{}:{}:{}", self.path, self.line, self.content)
    }
}

struct MatchSink<'a> {
    display: &'a str,
    out: &'a mut Vec<SearchMatch>,
    cap: usize,
}

impl Sink for MatchSink<'_> {
    type Error = std::io::Error;

    fn matched(
        &mut self,
        _searcher: &Searcher,
        mat: &SinkMatch<'_>,
    ) -> std::result::Result<bool, Self::Error> {
        let line = String::from_utf8_lossy(mat.bytes());
        self.out.push(SearchMatch {
            path: self.display.to_string(),
            line: mat.line_number().unwrap_or(0),
            content: line.trim_end().to_string(),
        });
        Ok(self.out.len() < self.cap)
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
            list_files_blocking(&workspace, &workspace, None, 100, ListOrder::Discovery).unwrap();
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

        let found =
            search_files_blocking(&workspace, &workspace, "hit", None, 10, SearchOutput::Count)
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
        let found =
            search_files_blocking(&workspace, &workspace, "hit", None, 1, SearchOutput::Count)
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

        let found =
            search_files_blocking(&workspace, &workspace, "hit", None, 1, SearchOutput::Count)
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
            list_files_blocking(&workspace, &workspace, None, 2, ListOrder::Discovery).unwrap();
        assert_eq!(listed["total_count"], 2, "{listed}");
        assert_eq!(listed["truncated"], false, "{listed}");
        assert!(listed.get("limit_reason").is_none(), "{listed}");

        let _ = fs::remove_dir_all(workspace);
    }

    #[test]
    fn list_discovery_truncation_reports_lower_bound() {
        let workspace = temp_workspace("list-truncated");
        for name in ["a.txt", "b.txt", "c.txt"] {
            fs::write(workspace.join(name), "x").unwrap();
        }

        let listed =
            list_files_blocking(&workspace, &workspace, None, 2, ListOrder::Discovery).unwrap();
        assert_eq!(listed["total_count"], 3, "{listed}");
        assert_eq!(listed["truncated"], true, "{listed}");
        assert_eq!(listed["total_count_is_lower_bound"], true, "{listed}");
        assert_eq!(listed["limit_reason"], "result_limit", "{listed}");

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
            list_files_blocking(&workspace, &workspace, None, 10, ListOrder::Modified).unwrap();
        assert_eq!(listed["files"], json!(["new.txt", "old.txt"]), "{listed}");
        assert_eq!(listed["total_count"], 2, "{listed}");
        assert_eq!(listed["truncated"], false, "{listed}");

        let _ = fs::remove_dir_all(workspace);
    }

    fn set_mtime(path: &Path, secs: u64) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(UNIX_EPOCH + std::time::Duration::from_secs(secs))
            .unwrap();
    }
}
