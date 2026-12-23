use super::*;

const LOG_TAIL_BYTES: u64 = 256 * 1024;
const CLI_TAIL_LINES: usize = 100;

pub(crate) fn logs(paths: &PishPaths, follow: bool) -> Result<()> {
    let Some(path) = latest_log(paths)? else {
        if !follow {
            println!("暂无日志。");
            return Ok(());
        }
        println!("等待日志...");
        return follow_log(paths, None);
    };
    let truncated = print_log_tail(&path, CLI_TAIL_LINES)?;
    println!("(日志: {})", path.display());
    if truncated {
        println!("(已截断，完整日志见上述路径)");
    }
    if follow {
        println!("(跟随中，Ctrl-C 退出)");
        follow_log(paths, Some(path))?;
    }
    Ok(())
}

/// Read at most the last 256 KiB and `limit` lines of a log file. Returns
/// whether anything was cut off from the beginning.
pub(crate) fn read_log_tail(path: &Path, limit: usize) -> Result<(String, bool)> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(LOG_TAIL_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    let mut truncated = start > 0;
    if truncated && let Some(index) = text.find('\n') {
        text.drain(..=index);
    }
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() > limit {
        text = lines[lines.len() - limit..].join("\n");
        truncated = true;
    }
    Ok((text, truncated))
}

pub(crate) fn print_log_tail(path: &Path, limit: usize) -> Result<bool> {
    let (content, truncated) = read_log_tail(path, limit)?;
    if !content.is_empty() {
        println!("{content}");
    }
    Ok(truncated)
}

pub(crate) fn follow_log(paths: &PishPaths, mut current: Option<PathBuf>) -> Result<()> {
    let mut offset = current
        .as_ref()
        .and_then(|path| std::fs::metadata(path).ok())
        .map(|meta| meta.len())
        .unwrap_or(0);
    loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let Some(latest) = latest_log(paths)? else {
            continue;
        };
        if current.as_ref() != Some(&latest) {
            current = Some(latest);
            offset = 0;
        }
        let path = current.as_ref().context("日志路径缺失")?;
        let mut file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        if len < offset {
            offset = 0;
        }
        if len == offset {
            continue;
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut chunk = String::new();
        file.read_to_string(&mut chunk)?;
        if !chunk.is_empty() {
            print!("{chunk}");
            io::stdout().flush().ok();
            offset += chunk.len() as u64;
        }
    }
}

pub(crate) fn latest_log(paths: &PishPaths) -> Result<Option<PathBuf>> {
    let mut latest: Option<(std::time::SystemTime, PathBuf)> = None;
    let entries = match std::fs::read_dir(&paths.logs) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|v| v.to_str()) != Some("log") {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        if latest.as_ref().is_none_or(|(time, _)| modified > *time) {
            latest = Some((modified, path));
        }
    }
    Ok(latest.map(|(_, path)| path))
}
