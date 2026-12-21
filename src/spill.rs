use anyhow::{Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Character budget for one spilled tool output file. The full output is
/// preserved up to this bound; beyond it the file gets an explicit truncation
/// marker so a reader never mistakes a capped file for complete output.
pub(crate) const SPILL_CAP: usize = 5_000_000;
pub(crate) const SPILL_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

/// Append-only spill file shared by tools whose inline result is bounded.
pub(crate) struct Spill {
    file: std::fs::File,
    path: PathBuf,
    chars: usize,
    capped: bool,
}

impl Spill {
    /// Create a uniquely named spill file under `dir`, e.g. `out-<uuid>.log`.
    pub(crate) fn new(dir: &Path) -> Result<Self> {
        let name = format!("out-{}.log", uuid::Uuid::new_v4().simple());
        Self::create(dir, &name)
    }

    /// Create a named spill file for a background process (`proc-<id>.log`).
    pub(crate) fn for_process(dir: &Path, process_id: &str) -> Result<Self> {
        Self::create(dir, &format!("proc-{process_id}.log"))
    }

    fn create(dir: &Path, name: &str) -> Result<Self> {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("无法创建输出目录: {}", dir.display()))?;
        crate::paths::restrict_dir(dir);
        let path = dir.join(name);
        let file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("无法创建输出文件: {}", path.display()))?;
        crate::paths::restrict_file(&file);
        Ok(Self {
            file,
            path,
            chars: 0,
            capped: false,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn write(&mut self, text: &str) {
        if self.capped {
            return;
        }
        let count = text.chars().count();
        if self.chars.saturating_add(count) > SPILL_CAP {
            let _ = self.file.write_all(b"\n[output file truncated]\n");
            let _ = self.file.flush();
            self.capped = true;
            return;
        }
        if let Err(err) = self.file.write_all(text.as_bytes()) {
            log::warn!("写入输出落盘文件失败: {err}");
            self.capped = true;
            return;
        }
        self.chars += count;
    }

    pub(crate) fn flush(&mut self) {
        let _ = self.file.flush();
    }

    pub(crate) fn finish(mut self) -> PathBuf {
        self.flush();
        self.path
    }
}

/// Remove spill files older than [`SPILL_MAX_AGE`].
pub(crate) fn prune_spills(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if let Ok(age) = now.duration_since(modified)
            && age > SPILL_MAX_AGE
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pish-spill-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn spill_keeps_full_text_and_marks_the_cap() {
        let dir = temp_dir("cap");
        let mut spill = Spill::new(&dir).unwrap();
        let path = spill.path().to_path_buf();
        spill.write("abc");
        spill.write("def");
        drop(spill);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "abcdef");

        let mut capped = Spill::for_process(&dir, "proc-1").unwrap();
        let process_path = capped.path().to_path_buf();
        capped.write(&"x".repeat(SPILL_CAP));
        capped.write("extra");
        drop(capped);
        let text = std::fs::read_to_string(&process_path).unwrap();
        assert!(text.ends_with("[output file truncated]\n"), "{text}");
        assert!(!text.contains("extra"));
        assert_eq!(
            text.chars().count(),
            SPILL_CAP + "\n[output file truncated]\n".chars().count()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn prune_removes_only_old_files() {
        let dir = temp_dir("prune");
        let old = dir.join("out-old.log");
        let fresh = dir.join("out-fresh.log");
        std::fs::write(&old, "old").unwrap();
        std::fs::write(&fresh, "fresh").unwrap();
        // Backdate the old file beyond the retention window.
        let old_time = SystemTime::now() - SPILL_MAX_AGE - Duration::from_secs(60);
        let file = std::fs::OpenOptions::new().write(true).open(&old).unwrap();
        file.set_modified(old_time).unwrap();
        prune_spills(&dir);
        assert!(!old.exists());
        assert!(fresh.exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
