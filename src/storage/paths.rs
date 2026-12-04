//! ZephBar 标准 Windows 目录解析、引导重定向与安全目录迁移
//!
//! 实现流程：
//! 1. 按确定优先级解析用户数据目录与本地缓存目录：
//!    - 若 `ZephBar.exe` 同级存在 `portable` 标记文件，切换便携模式 `data/user` 与 `data/local`；
//!    - 否则读取固定位置 `%APPDATA%\ZephBar\bootstrap.toml` 中的自定义重定向路径；
//!    - 未重定向时回落至 Windows 标准目录 `%APPDATA%\ZephBar` 与 `%LOCALAPPDATA%\ZephBar`；
//! 2. 严格拆分“轻量纯文本用户资产”（可云盘同步）与“高频大体积索引/SQLite”（留本地盘）；
//! 3. 目录迁移采用保守状态机（嵌套校验 → 可写校验 → 完整复制并核对大小 → 原子重命名写 `bootstrap.toml`），绝不先删后拷。

use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{ZephError, ZephResult};

/// 固定存放在 `%APPDATA%\ZephBar\bootstrap.toml` 的目录指针配置
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BootstrapConfig {
    pub user_data_dir: Option<PathBuf>,
    pub cache_data_dir: Option<PathBuf>,
}

/// ZephBar 解析后的两类核心目录路径
#[derive(Debug, Clone)]
pub struct AppPaths {
    /// 用户轻资产目录（config.toml、scripts/、Inbox.md），云同步友好
    pub user_data_dir: PathBuf,
    /// 本地高速缓存与索引目录（SQLite、file_index.zidx、图标、图片缓存、词典、日志）
    pub cache_data_dir: PathBuf,
    /// 固定引导配置文件路径
    pub bootstrap_file: PathBuf,
    /// 是否正处于便携模式（检测到 exe 同级 `portable` 哨兵文件）
    pub is_portable: bool,
}

impl AppPaths {
    /// 按环境变量与便携标记自动解析运行目录并确保子目录存在
    pub fn resolve_and_init() -> ZephResult<Self> {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let roaming = env_dir("APPDATA");
        let local = env_dir("LOCALAPPDATA");

        let paths =
            Self::resolve_with_roots(exe_dir.as_deref(), roaming.as_deref(), local.as_deref());
        paths.ensure_dirs()?;
        Ok(paths)
    }

    /// 供测试和可控场景注入根目录的纯解析入口
    pub fn resolve_with_roots(
        exe_dir: Option<&Path>,
        roaming_appdata: Option<&Path>,
        local_appdata: Option<&Path>,
    ) -> Self {
        let default_user = roaming_appdata
            .map(|p| p.join("ZephBar"))
            .unwrap_or_else(|| PathBuf::from("data").join("user"));
        let default_local = local_appdata
            .map(|p| p.join("ZephBar"))
            .unwrap_or_else(|| PathBuf::from("data").join("local"));
        let bootstrap_file = default_user.join("bootstrap.toml");

        if let Some(dir) = exe_dir
            && dir.join("portable").is_file()
        {
            return Self {
                user_data_dir: dir.join("data").join("user"),
                cache_data_dir: dir.join("data").join("local"),
                bootstrap_file,
                is_portable: true,
            };
        }

        let boot = read_bootstrap(&bootstrap_file).unwrap_or_default();
        Self {
            user_data_dir: boot.user_data_dir.unwrap_or(default_user),
            cache_data_dir: boot.cache_data_dir.unwrap_or(default_local),
            bootstrap_file,
            is_portable: false,
        }
    }

    /// 确保两类目录及其所有子目录完整存在
    pub fn ensure_dirs(&self) -> ZephResult<()> {
        for dir in [
            self.user_data_dir.clone(),
            self.scripts_dir(),
            self.cache_data_dir.clone(),
            self.index_dir(),
            self.clipboard_images_dir(),
            self.icons_cache_dir(),
            self.updates_cache_dir(),
            self.dict_dir(),
            self.logs_dir(),
        ] {
            fs::create_dir_all(&dir)
                .map_err(|e| ZephError::Init(format!("创建目录 {} 失败: {e}", dir.display())))?;
        }
        Ok(())
    }

    pub fn config_file(&self) -> PathBuf {
        self.user_data_dir.join("config.toml")
    }

    pub fn scripts_dir(&self) -> PathBuf {
        self.user_data_dir.join("scripts")
    }

    /// 默认速记本路径（默认纯文本 `Inbox.txt`，选择 Markdown 时返回 `Inbox.md`）
    pub fn default_inbox_file_for_format(&self, format: &str) -> PathBuf {
        if format.trim().eq_ignore_ascii_case("md") {
            self.user_data_dir.join("Inbox.md")
        } else {
            self.user_data_dir.join("Inbox.txt")
        }
    }

    pub fn index_dir(&self) -> PathBuf {
        self.cache_data_dir.join("index")
    }

    pub fn file_index_file(&self) -> PathBuf {
        self.index_dir().join("file_index.zidx")
    }

    pub fn sqlite_db_file(&self) -> PathBuf {
        self.cache_data_dir.join("clipboard").join("history.db")
    }

    pub fn clipboard_images_dir(&self) -> PathBuf {
        self.cache_data_dir.join("clipboard").join("images")
    }

    pub fn icons_cache_dir(&self) -> PathBuf {
        self.cache_data_dir.join("cache").join("icons")
    }

    pub fn updates_cache_dir(&self) -> PathBuf {
        self.cache_data_dir.join("cache").join("updates")
    }

    pub fn rates_cache_file(&self) -> PathBuf {
        self.cache_data_dir.join("cache").join("rates.json")
    }

    pub fn dict_dir(&self) -> PathBuf {
        self.cache_data_dir.join("dict")
    }

    pub fn dict_file(&self) -> PathBuf {
        self.dict_dir().join("en_zh.zdict")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.cache_data_dir.join("logs")
    }
}

/// 原子写入 `bootstrap.toml` 重定向指针（先写临时文件再重命名替换）
pub fn write_bootstrap_atomic(bootstrap_path: &Path, cfg: &BootstrapConfig) -> ZephResult<()> {
    if let Some(parent) = bootstrap_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| ZephError::Init(format!("创建引导目录失败: {e}")))?;
    }
    let body = toml::to_string_pretty(cfg)
        .map_err(|e| ZephError::Init(format!("序列化引导文件失败: {e}")))?;
    let tmp_path = bootstrap_path.with_extension("toml.tmp");
    {
        let mut f = fs::File::create(&tmp_path)
            .map_err(|e| ZephError::Init(format!("写入临时引导文件失败: {e}")))?;
        f.write_all(body.as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(|e| ZephError::Init(format!("刷盘引导文件失败: {e}")))?;
    }
    fs::rename(&tmp_path, bootstrap_path)
        .map_err(|e| ZephError::Init(format!("原子替换引导文件失败: {e}")))?;
    Ok(())
}

/// 安全迁移目录数据：校验无嵌套与可写权限 → 逐文件复制并校验大小 → 保留原目录供回滚
pub fn migrate_directory(old_dir: &Path, new_dir: &Path) -> ZephResult<usize> {
    let old_norm = normalize_path(old_dir);
    let new_norm = normalize_path(new_dir);

    if old_norm == new_norm {
        return Err(ZephError::Init(
            "目标目录与当前目录相同，无需迁移".to_string(),
        ));
    }
    if new_norm.starts_with(&old_norm) || old_norm.starts_with(&new_norm) {
        return Err(ZephError::Init(
            "目标目录不能与当前目录存在父子包含关系".to_string(),
        ));
    }

    fs::create_dir_all(new_dir)
        .map_err(|e| ZephError::Init(format!("无法创建目标目录 {}: {e}", new_dir.display())))?;

    // 写入并删除探测文件以验证可写权限
    let probe = new_dir.join(".zephbar_write_probe");
    fs::write(&probe, b"ok")
        .map_err(|e| ZephError::Init(format!("目标目录不可写 {}: {e}", new_dir.display())))?;
    let _ = fs::remove_file(&probe);

    if !old_dir.exists() {
        return Ok(0);
    }

    copy_dir_verified(old_dir, new_dir)
}

fn copy_dir_verified(src: &Path, dst: &Path) -> ZephResult<usize> {
    fs::create_dir_all(dst)
        .map_err(|e| ZephError::Init(format!("创建子目录 {} 失败: {e}", dst.display())))?;
    let mut copied_files = 0usize;

    let entries = fs::read_dir(src)
        .map_err(|e| ZephError::Init(format!("读取原目录 {} 失败: {e}", src.display())))?;
    for entry in entries {
        let entry = entry.map_err(|e| ZephError::Init(format!("遍历目录失败: {e}")))?;
        let name = entry.file_name();
        // 迁移时不复制重定向自身和临时锁文件
        if name == "bootstrap.toml" || name == "bootstrap.toml.tmp" {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let file_type = entry
            .file_type()
            .map_err(|e| ZephError::Init(format!("读取文件类型失败: {e}")))?;

        if file_type.is_dir() {
            copied_files += copy_dir_verified(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            let src_len = entry
                .metadata()
                .map_err(|e| ZephError::Init(format!("读取文件属性失败: {e}")))?
                .len();
            fs::copy(&src_path, &dst_path).map_err(|e| {
                ZephError::Init(format!(
                    "复制 {} 至 {} 失败: {e}",
                    src_path.display(),
                    dst_path.display()
                ))
            })?;
            let dst_len = fs::metadata(&dst_path)
                .map_err(|e| ZephError::Init(format!("校验目标文件失败: {e}")))?
                .len();
            if src_len != dst_len {
                return Err(ZephError::Init(format!(
                    "迁移校验不一致: {}",
                    dst_path.display()
                )));
            }
            copied_files += 1;
        }
    }

    Ok(copied_files)
}

fn read_bootstrap(path: &Path) -> Option<BootstrapConfig> {
    let raw = fs::read_to_string(path).ok()?;
    toml::from_str::<BootstrapConfig>(&raw).ok()
}

fn env_dir(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

fn normalize_path(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    // Windows 路径大小写不敏感，统一转小写便于嵌套判断
    PathBuf::from(out.to_string_lossy().to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_sentinel_should_override_standard_and_bootstrap_dirs() {
        let root = std::env::temp_dir().join(format!("zephbar_paths_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let exe_dir = root.join("app");
        let roaming = root.join("roaming");
        let local = root.join("local");
        fs::create_dir_all(&exe_dir).unwrap();
        fs::create_dir_all(roaming.join("ZephBar")).unwrap();
        fs::write(exe_dir.join("portable"), b"").unwrap();

        let paths = AppPaths::resolve_with_roots(Some(&exe_dir), Some(&roaming), Some(&local));
        assert!(paths.is_portable);
        assert_eq!(paths.user_data_dir, exe_dir.join("data").join("user"));
        assert_eq!(paths.cache_data_dir, exe_dir.join("data").join("local"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn bootstrap_redirect_and_safe_migration_should_preserve_old_files() {
        let root = std::env::temp_dir().join(format!("zephbar_mig_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let old_dir = root.join("old_user");
        let new_dir = root.join("new_user");
        let nested_dir = old_dir.join("sub");
        fs::create_dir_all(old_dir.join("scripts")).unwrap();
        fs::write(old_dir.join("config.toml"), b"hotkey = \"Alt+Space\"").unwrap();
        fs::write(old_dir.join("scripts").join("hello.ps1"), b"echo ok").unwrap();

        // 嵌套目录必须被拒绝
        assert!(migrate_directory(&old_dir, &nested_dir).is_err());

        // 正常迁移应复制全部文件且保留原文件不变
        let copied = migrate_directory(&old_dir, &new_dir).unwrap();
        assert_eq!(copied, 2);
        assert!(old_dir.join("config.toml").is_file());
        assert_eq!(
            fs::read(new_dir.join("scripts").join("hello.ps1")).unwrap(),
            b"echo ok"
        );

        let boot_path = old_dir.join("bootstrap.toml");
        write_bootstrap_atomic(
            &boot_path,
            &BootstrapConfig {
                user_data_dir: Some(new_dir.clone()),
                cache_data_dir: None,
            },
        )
        .unwrap();

        let roaming = root.join("roaming_base");
        fs::create_dir_all(roaming.join("ZephBar")).unwrap();
        fs::copy(&boot_path, roaming.join("ZephBar").join("bootstrap.toml")).unwrap();
        let resolved = AppPaths::resolve_with_roots(None, Some(&roaming), Some(&root));
        assert_eq!(resolved.user_data_dir, new_dir);

        let _ = fs::remove_dir_all(&root);
    }
}
