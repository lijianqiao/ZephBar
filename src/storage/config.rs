//! ZephBar TOML 配置模型与变更热重载
//!
//! 实现流程：
//! 1. 定义人类可读、向后兼容（所有字段附带 `#[serde(default)]`）的 `AppConfig`；
//! 2. 启动时自动加载或生成 `config.toml`，并记录文件修改时间戳 `SystemTime`；
//! 3. 在呼出窗口等低频节点检查文件是否被外部编辑器改动，若变更自动热重载新配置。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::error::{ZephError, ZephResult};

/// 用户自定义 `/` 斜杠快捷指令配置项
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomCommandConfig {
    /// 触发关键词（不含前导 `/`），如 `"bing"`
    pub trigger: String,
    /// 下拉菜单中展示的功能名称，如 `"必应搜索"`
    pub title: String,
    /// 目标地址：支持 URL（可用 `{q}` 表示查询词占位符）或本地文件/目录路径
    pub target: String,
}

/// 全局可配置项（存放在 `%APPDATA%\ZephBar\config.toml`，支持热重载）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// 全局呼出热键描述（支持界面点击录制修改）
    pub hotkey: String,
    /// 剪贴板历史独立呼出热键描述（支持界面点击录制修改）
    pub clipboard_hotkey: String,
    /// 全屏游戏/全屏视频免打扰开关（默认开启，不弹窗不吞键）
    pub dnd_enabled: bool,
    /// 全屏免打扰放行白名单（进程名，如 windowsterminal.exe）
    pub dnd_whitelist: Vec<String>,
    /// 强制静默黑名单
    pub dnd_blacklist: Vec<String>,
    /// 是否开启顶部极窄常驻灵动岛胶囊
    pub island_persistent: bool,
    /// 是否随 Windows 开机自启（HKCU Run，免管理员）
    pub auto_start: bool,
    /// 启动后是否自动检查并在后台静默下载已校验的更新包（默认开启，不会强杀当前工作）
    pub auto_update: bool,
    /// 闪念快捕默认文件格式："txt"（默认，记事本秒开）| "md"（Markdown 列表兼容）
    pub quick_note_format: String,
    /// 闪念快捕自定义文件路径（为空时默认写至用户数据目录 Inbox.txt / Inbox.md）
    pub quick_note_path: Option<String>,
    /// 默认网页搜索引擎 URL 模板（使用 `{q}` 代表查询词，全局无本地命中时兜底）
    pub default_search_url: String,
    /// 用户自定义 `/` 斜杠指令列表
    pub custom_commands: Vec<CustomCommandConfig>,
    /// CSS px ↔ rem 换算基准根字号（默认 16.0）
    pub rem_base_px: f32,
    /// 剪贴板选中后是否尝试自动模拟 Ctrl+V 粘贴
    pub auto_paste: bool,
    /// 剪贴板历史最大保留条目数
    pub clipboard_max_items: usize,
    /// 剪贴板历史最长保留天数
    pub clipboard_max_days: u32,
    /// 剪贴板图片缓存磁盘上限（MB）
    pub clipboard_max_image_mb: u64,
    /// 剪贴板监听排除应用进程名黑名单
    pub clipboard_excluded_apps: Vec<String>,
    /// 在线翻译引擎策略："auto"（有密钥走云端，无密钥走免费公共接口）| "free" | "cloud"
    pub translate_mode: String,
    /// 云端翻译服务类型："openai" | "deepl" | "custom"
    pub translate_provider: String,
    /// 在线翻译接口 URL（API Key 严禁写在此文件，统一存 Windows 凭据管理器）
    pub translate_api_url: String,
    /// OpenAI 兼容模式下的模型名
    pub translate_model: String,
    /// 普通权限全盘扫描排除目录名（大小写不敏感）
    pub index_exclude_dirs: Vec<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            hotkey: "Alt+Space".to_string(),
            clipboard_hotkey: "Ctrl+Shift+V".to_string(),
            dnd_enabled: true,
            dnd_whitelist: vec!["windowsterminal.exe".to_string()],
            dnd_blacklist: Vec::new(),
            island_persistent: false,
            auto_start: false,
            auto_update: true,
            quick_note_format: "txt".to_string(),
            quick_note_path: None,
            default_search_url: "https://www.bing.com/search?q={q}".to_string(),
            custom_commands: Vec::new(),
            rem_base_px: 16.0,
            auto_paste: true,
            clipboard_max_items: 500,
            clipboard_max_days: 30,
            clipboard_max_image_mb: 200,
            clipboard_excluded_apps: vec![
                "1password.exe".to_string(),
                "bitwarden.exe".to_string(),
                "keepass.exe".to_string(),
                "keepassxc.exe".to_string(),
            ],
            translate_mode: "auto".to_string(),
            translate_provider: "openai".to_string(),
            translate_api_url: "https://api.openai.com/v1/chat/completions".to_string(),
            translate_model: "gpt-4o-mini".to_string(),
            index_exclude_dirs: vec![
                "$Recycle.Bin".to_string(),
                "System Volume Information".to_string(),
                "WinSxS".to_string(),
                "node_modules".to_string(),
                ".git".to_string(),
                "target".to_string(),
            ],
        }
    }
}

/// 配置文件管理器（封装读写与 `mtime` 热重载）
#[derive(Debug)]
pub struct ConfigStore {
    path: PathBuf,
    config: AppConfig,
    last_modified: Option<SystemTime>,
}

impl ConfigStore {
    /// 加载或首次生成默认 `config.toml`
    pub fn load_or_create(path: PathBuf) -> ZephResult<Self> {
        if path.is_file() {
            let raw = fs::read_to_string(&path)
                .map_err(|e| ZephError::Config(format!("读取配置 {} 失败: {e}", path.display())))?;
            let config: AppConfig = toml::from_str(&raw).unwrap_or_default();
            let last_modified = read_mtime(&path);
            return Ok(Self {
                path,
                config,
                last_modified,
            });
        }

        let config = AppConfig::default();
        write_toml(&path, &config)?;
        let last_modified = read_mtime(&path);
        Ok(Self {
            path,
            config,
            last_modified,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn get(&self) -> &AppConfig {
        &self.config
    }

    pub fn update(&mut self, next: AppConfig) -> ZephResult<()> {
        write_toml(&self.path, &next)?;
        self.config = next;
        self.last_modified = read_mtime(&self.path);
        Ok(())
    }

    /// 检查 `config.toml` 是否被外部工具修改；若有更新返回新配置引用
    pub fn reload_if_modified(&mut self) -> Option<&AppConfig> {
        let current_mtime = read_mtime(&self.path)?;
        if Some(current_mtime) == self.last_modified {
            return None;
        }
        let raw = fs::read_to_string(&self.path).ok()?;
        let parsed: AppConfig = toml::from_str(&raw).ok()?;
        self.config = parsed;
        self.last_modified = Some(current_mtime);
        Some(&self.config)
    }
}

fn write_toml(path: &Path, config: &AppConfig) -> ZephResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| ZephError::Config(format!("创建配置目录失败: {e}")))?;
    }
    let text = toml::to_string_pretty(config)
        .map_err(|e| ZephError::Config(format!("序列化配置失败: {e}")))?;
    fs::write(path, text)
        .map_err(|e| ZephError::Config(format!("写入配置 {} 失败: {e}", path.display())))?;
    Ok(())
}

fn read_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_toml_should_fill_missing_fields_with_defaults() {
        let cfg: AppConfig = toml::from_str("rem_base_px = 14.0\nauto_paste = false\n").unwrap();
        assert_eq!(cfg.rem_base_px, 14.0);
        assert!(!cfg.auto_paste);
        assert!(cfg.auto_update);
        assert!(cfg.dnd_enabled);
        assert_eq!(cfg.hotkey, "Alt+Space");
    }

    #[test]
    fn config_store_should_create_and_hot_reload_on_external_edit() {
        let dir = std::env::temp_dir().join(format!("zephbar_cfg_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cfg_path = dir.join("config.toml");

        let mut store = ConfigStore::load_or_create(cfg_path.clone()).unwrap();
        assert!(cfg_path.is_file());
        assert_eq!(store.get().rem_base_px, 16.0);

        // 等待并覆写新时间戳以确保 mtime 变化
        std::thread::sleep(std::time::Duration::from_millis(30));
        let mut modified = store.get().clone();
        modified.rem_base_px = 18.0;
        fs::write(&cfg_path, toml::to_string_pretty(&modified).unwrap()).unwrap();

        let reloaded = store.reload_if_modified();
        assert!(reloaded.is_some());
        assert_eq!(store.get().rem_base_px, 18.0);

        let _ = fs::remove_dir_all(&dir);
    }
}
