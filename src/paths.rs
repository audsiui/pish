use anyhow::{Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// All pish-owned state lives under one profile directory.
#[derive(Debug, Clone)]
pub struct PishPaths {
    pub home: PathBuf,
    pub config: PathBuf,
    pub db: PathBuf,
    pub lock: PathBuf,
    pub socket: PathBuf,
    pub logs: PathBuf,
    pub memories: PathBuf,
    pub skills: PathBuf,
    pub attachments: PathBuf,
}

impl PishPaths {
    pub fn resolve() -> Result<Self> {
        let home = match std::env::var_os("PISH_HOME") {
            Some(path) => {
                std::path::absolute(PathBuf::from(path)).context("无法解析 PISH_HOME 为绝对路径")?
            }
            None => dirs::home_dir()
                .context("无法确定用户主目录；请设置 PISH_HOME")?
                .join(".pish"),
        };

        Ok(Self {
            config: home.join("config.json"),
            db: home.join("state.db"),
            lock: home.join("pish.lock"),
            socket: home.join("pish.sock"),
            logs: home.join("logs"),
            memories: home.join("memories"),
            skills: home.join("skills"),
            attachments: home.join("attachments"),
            home,
        })
    }

    pub fn ensure(&self) -> Result<()> {
        let presets = self.home.join("presets");
        for dir in [
            &self.home,
            &self.logs,
            &self.memories,
            &self.skills,
            &presets,
            &self.attachments,
        ] {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("创建目录失败: {}", dir.display()))?;
            restrict_dir(dir);
        }
        let refs = self.memory_refs();
        std::fs::create_dir_all(&refs)
            .with_context(|| format!("创建目录失败: {}", refs.display()))?;
        restrict_dir(&refs);
        self.ensure_default_preset()?;
        Ok(())
    }

    fn ensure_default_preset(&self) -> Result<()> {
        let path = self
            .home
            .join("presets")
            .join(crate::preset::DEFAULT_NAME)
            .with_extension("json");
        if path.exists() {
            return Ok(());
        }
        write_private(&path, crate::defaults::PRESET_DEFAULT.as_bytes())
            .with_context(|| format!("写入默认预设失败: {}", path.display()))
    }

    /// Flat directory of on-demand memory references (`refs/<name>.md`).
    pub fn memory_refs(&self) -> PathBuf {
        self.memories.join("refs")
    }

    #[cfg(windows)]
    pub fn ipc_token(&self) -> PathBuf {
        self.home.join("ipc.token")
    }

    pub fn webui_token(&self) -> PathBuf {
        self.home.join("webui.token")
    }

    /// Persisted WebUI login sessions, keyed by a fingerprint of the active
    /// login token so rotating the token invalidates old sessions.
    pub fn webui_sessions(&self) -> PathBuf {
        self.home.join("webui.sessions.json")
    }

    pub fn pid_file(&self) -> PathBuf {
        self.home.join("daemon.pid")
    }
}

/// Write a file with 0600 permissions and a temp-file rename. The caller must
/// serialize concurrent writers; this only prevents torn/partial visible files.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    write_private_with(path, bytes, |temp, target| std::fs::rename(temp, target))
}

fn write_private_with(
    path: &Path,
    bytes: &[u8],
    rename: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<()> {
    let parent = path
        .parent()
        .with_context(|| format!("无法确定文件目录: {}", path.display()))?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("创建目录失败: {}", parent.display()))?;
    restrict_dir(parent);
    let temp = parent.join(format!(".pish-tmp-{}", Uuid::new_v4().simple()));
    let result = (|| -> Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)
            .with_context(|| format!("写入文件失败: {}", temp.display()))?;
        restrict_file(&file);
        file.write_all(bytes)
            .with_context(|| format!("写入文件失败: {}", temp.display()))?;
        file.sync_all()
            .with_context(|| format!("同步文件失败: {}", temp.display()))?;
        drop(file);
        // 失败时绝不删除目标：瞬时 rename 失败（临时文件被占用等）必须保留旧文件。
        rename(&temp, path).with_context(|| format!("替换文件失败: {}", path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

#[cfg(unix)]
pub fn restrict_dir(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
pub fn restrict_dir(_path: &Path) {}

#[cfg(unix)]
pub fn restrict_path(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
pub fn restrict_path(_path: &Path) {}

#[cfg(unix)]
fn restrict_file(file: &std::fs::File) {
    use std::os::unix::fs::PermissionsExt;
    let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict_file(_file: &std::fs::File) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_write_replaces_existing_content() {
        let dir = std::env::temp_dir().join(format!("pish-paths-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.json");
        write_private(&file, b"one").unwrap();
        write_private(&file, b"two").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"two");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn private_write_keeps_existing_file_when_rename_fails() {
        let dir = std::env::temp_dir().join(format!("pish-paths-fail-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.json");
        std::fs::write(&file, b"old").unwrap();

        let error = write_private_with(&file, b"new", |_, _| {
            Err(std::io::Error::other("injected rename failure"))
        })
        .unwrap_err();

        assert!(error.to_string().contains("替换文件失败"), "{error:#}");
        assert_eq!(std::fs::read(&file).unwrap(), b"old", "旧文件必须保留");
        let leftovers = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".pish-tmp-")
            })
            .count();
        assert_eq!(leftovers, 0, "临时文件必须清理");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn permission_policy_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("pish-perm-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        restrict_dir(&dir);
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o077,
            0
        );
        let file = dir.join("secret");
        std::fs::write(&file, b"secret").unwrap();
        restrict_path(&file);
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o077,
            0
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
