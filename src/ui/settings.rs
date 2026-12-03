//! 原生设置中心模型、极简配置项列表与滚动窗口导航（Pure Safe Rust）
//!
//! 实现流程：
//! 1. 遵循 Linear / 苹果备忘录极简准则：仅呈现必要设置开关、数据目录与服务操作行，零多余标语文案；
//! 2. 支持 `Up`/`Down` 滑动窗口遍历全部设置项，`Enter`/`Click` 触发对应 `SettingsAction`；
//! 3. 完整包含独立开发者高频诉求：全屏免打扰、常驻灵动岛、开机自启、`ZephIndexSvc` 安装/卸载、
//!    目录安全迁移以及 Windows 凭据管理器 API Key 加密写入/清除（绝不明文显示密钥）。

use crate::service::ServiceStateKind;

/// 设置面板单屏幕最多展示的行数
pub const SETTINGS_VISIBLE_ROWS: usize = 6;

/// 设置行可触发的原子操作
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsAction {
    ToggleDnd,
    ToggleIslandPersistent,
    ToggleAutoStart,
    ToggleAutoPaste,
    ToggleUsnService,
    RebuildLocalIndex,
    MigrateUserDir,
    MigrateCacheDir,
    CycleTranslateMode,
    SaveApiKeyFromClipboard,
    DeleteApiKey,
    ClearUnpinnedClipboard,
    OpenConfigFile,
    OpenScriptsDir,
}

/// 单行设置项展示模型
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsRow {
    pub title: String,
    pub subtitle: String,
    pub value_label: String,
    pub action: SettingsAction,
}

/// 组装设置界面所需的实时状态快照
#[derive(Debug, Clone)]
pub struct SettingsSnapshot {
    pub dnd_enabled: bool,
    pub island_persistent: bool,
    pub auto_start: bool,
    pub auto_paste: bool,
    pub active_backend: String,
    pub service_state: ServiceStateKind,
    pub user_data_dir: String,
    pub cache_data_dir: String,
    pub is_portable: bool,
    pub has_api_key: bool,
    pub translate_mode: String,
    pub translate_provider: String,
    pub translate_model: String,
}

/// 原生设置中心状态机
#[derive(Debug, Default)]
pub struct SettingsState {
    pub rows: Vec<SettingsRow>,
    pub selected: usize,
    pub scroll_offset: usize,
}

impl SettingsState {
    pub fn rebuild(&mut self, snap: &SettingsSnapshot) {
        let svc_label = match snap.service_state {
            ServiceStateKind::Running => "运行中 · 卸载",
            ServiceStateKind::Stopped => "已安装 · 卸载",
            ServiceStateKind::NotInstalled => "未安装 · 启用",
        };
        let portable_tag = if snap.is_portable {
            "便携模式锁定"
        } else {
            "选择目录迁移"
        };

        self.rows = vec![
            SettingsRow {
                title: "全屏免打扰".to_string(),
                subtitle: "游戏或全屏视频时自动注销热键并隐藏，绝不误触吞键".to_string(),
                value_label: on_off(snap.dnd_enabled).to_string(),
                action: SettingsAction::ToggleDnd,
            },
            SettingsRow {
                title: "常驻顶栏灵动岛".to_string(),
                subtitle: "桌面顶部显示 148×28 极窄玻璃微胶囊，全屏时自动隐藏".to_string(),
                value_label: on_off(snap.island_persistent).to_string(),
                action: SettingsAction::ToggleIslandPersistent,
            },
            SettingsRow {
                title: "开机自动启动".to_string(),
                subtitle: "通过 HKCU\\Run 注册当前用户自启，无需管理员权限".to_string(),
                value_label: on_off(snap.auto_start).to_string(),
                action: SettingsAction::ToggleAutoStart,
            },
            SettingsRow {
                title: "剪贴板选中自动粘贴".to_string(),
                subtitle: "写回剪贴板后归还焦点并模拟 Ctrl+V，受 UIPI 拦截时静默降级".to_string(),
                value_label: on_off(snap.auto_paste).to_string(),
                action: SettingsAction::ToggleAutoPaste,
            },
            SettingsRow {
                title: "全盘极速索引服务 (ZephIndexSvc)".to_string(),
                subtitle: format!("当前生效引擎：{}", snap.active_backend),
                value_label: svc_label.to_string(),
                action: SettingsAction::ToggleUsnService,
            },
            SettingsRow {
                title: "重建本地全盘索引".to_string(),
                subtitle: "低优先级重扫本地固定盘符并更新紧凑 mmap 索引".to_string(),
                value_label: "立即重建".to_string(),
                action: SettingsAction::RebuildLocalIndex,
            },
            SettingsRow {
                title: "用户数据目录（配置 / 脚本 / 闪念）".to_string(),
                subtitle: snap.user_data_dir.clone(),
                value_label: portable_tag.to_string(),
                action: SettingsAction::MigrateUserDir,
            },
            SettingsRow {
                title: "本地缓存与索引目录（SQLite / 词典 / 图片）".to_string(),
                subtitle: snap.cache_data_dir.clone(),
                value_label: portable_tag.to_string(),
                action: SettingsAction::MigrateCacheDir,
            },
            SettingsRow {
                title: "在线翻译引擎模式".to_string(),
                subtitle: "无 API Key 自动走免密公共翻译，配置后切换云端大模型 / DeepL".to_string(),
                value_label: translate_mode_label(&snap.translate_mode).to_string(),
                action: SettingsAction::CycleTranslateMode,
            },
            SettingsRow {
                title: "在线翻译 API Key（从剪贴板导入）".to_string(),
                subtitle: format!(
                    "接口：{} · 模型：{}（加密存 Windows 凭据管理器）",
                    snap.translate_provider, snap.translate_model
                ),
                value_label: if snap.has_api_key {
                    "已加密保存 · 更新".into()
                } else {
                    "未配置 · 导入".into()
                },
                action: SettingsAction::SaveApiKeyFromClipboard,
            },
            SettingsRow {
                title: "清除已保存的翻译 API Key".to_string(),
                subtitle: "从 Windows 凭据管理器移除密钥".to_string(),
                value_label: if snap.has_api_key {
                    "清除密钥".into()
                } else {
                    "无密钥".into()
                },
                action: SettingsAction::DeleteApiKey,
            },
            SettingsRow {
                title: "清空未置顶剪贴板历史".to_string(),
                subtitle: "保留所有已置顶条目并同步删除过期缩略图文件".to_string(),
                value_label: "立即清理".to_string(),
                action: SettingsAction::ClearUnpinnedClipboard,
            },
            SettingsRow {
                title: "打开配置文件 config.toml".to_string(),
                subtitle: "修改后下次呼出热键即刻热重载生效".to_string(),
                value_label: "打开文件".to_string(),
                action: SettingsAction::OpenConfigFile,
            },
            SettingsRow {
                title: "打开自定义脚本目录 scripts/".to_string(),
                subtitle: "放入 .bat/.cmd/.ps1/.py/.exe 后呼出即可运行".to_string(),
                value_label: "打开目录".to_string(),
                action: SettingsAction::OpenScriptsDir,
            },
        ];

        if !self.rows.is_empty() {
            self.selected = self.selected.min(self.rows.len() - 1);
            self.sync_scroll();
        } else {
            self.selected = 0;
            self.scroll_offset = 0;
        }
    }

    pub fn move_up(&mut self) {
        if self.rows.is_empty() {
            return;
        }
        self.selected = if self.selected == 0 {
            self.rows.len() - 1
        } else {
            self.selected - 1
        };
        self.sync_scroll();
    }

    pub fn move_down(&mut self) {
        if self.rows.is_empty() {
            return;
        }
        self.selected = (self.selected + 1) % self.rows.len();
        self.sync_scroll();
    }

    /// 供鼠标滚轮或翻页键平滑滚动设置项列表
    pub fn scroll_by(&mut self, delta_rows: isize) -> bool {
        if self.rows.is_empty() || delta_rows == 0 {
            return false;
        }
        let prev_sel = self.selected;
        let prev_off = self.scroll_offset;
        let max_offset = self.rows.len().saturating_sub(SETTINGS_VISIBLE_ROWS);
        let steps = delta_rows.unsigned_abs();

        if delta_rows > 0 {
            if self.scroll_offset < max_offset {
                self.scroll_offset = (self.scroll_offset + steps).min(max_offset);
                if self.selected < self.scroll_offset {
                    self.selected = self.scroll_offset;
                }
            } else {
                self.selected = (self.selected + steps).min(self.rows.len() - 1);
            }
        } else if self.scroll_offset > 0 {
            self.scroll_offset = self.scroll_offset.saturating_sub(steps);
            let max_vis = (self.scroll_offset + SETTINGS_VISIBLE_ROWS - 1).min(self.rows.len() - 1);
            if self.selected > max_vis {
                self.selected = max_vis;
            }
        } else {
            self.selected = self.selected.saturating_sub(steps);
        }

        self.selected != prev_sel || self.scroll_offset != prev_off
    }

    pub fn visible_window(&self) -> (usize, &[SettingsRow]) {
        if self.rows.is_empty() {
            return (0, &[]);
        }
        let end = (self.scroll_offset + SETTINGS_VISIBLE_ROWS).min(self.rows.len());
        (self.scroll_offset, &self.rows[self.scroll_offset..end])
    }

    pub fn selected_action(&self) -> Option<SettingsAction> {
        self.rows.get(self.selected).map(|r| r.action)
    }

    pub fn action_at_visible(&mut self, visible_idx: usize) -> Option<SettingsAction> {
        let abs = self.scroll_offset + visible_idx;
        if abs < self.rows.len() {
            self.selected = abs;
            self.sync_scroll();
            Some(self.rows[abs].action)
        } else {
            None
        }
    }

    fn sync_scroll(&mut self) {
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        } else if self.selected >= self.scroll_offset + SETTINGS_VISIBLE_ROWS {
            self.scroll_offset = self.selected + 1 - SETTINGS_VISIBLE_ROWS;
        }
    }
}

const fn on_off(v: bool) -> &'static str {
    if v { "已开启" } else { "已关闭" }
}

fn translate_mode_label(mode: &str) -> &'static str {
    match mode.trim().to_ascii_lowercase().as_str() {
        "free" => "仅免费公共接口",
        "cloud" => "仅云端 API",
        _ => "自动（云端优先 / 免费兜底）",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot() -> SettingsSnapshot {
        SettingsSnapshot {
            dnd_enabled: true,
            island_persistent: false,
            auto_start: true,
            auto_paste: true,
            active_backend: "内置普通权限全盘索引".into(),
            service_state: ServiceStateKind::NotInstalled,
            user_data_dir: r"C:\Users\demo\AppData\Roaming\ZephBar".into(),
            cache_data_dir: r"C:\Users\demo\AppData\Local\ZephBar".into(),
            is_portable: false,
            has_api_key: false,
            translate_mode: "auto".into(),
            translate_provider: "openai".into(),
            translate_model: "gpt-4o-mini".into(),
        }
    }

    #[test]
    fn settings_state_should_scroll_and_wrap_cleanly() {
        let mut s = SettingsState::default();
        s.rebuild(&sample_snapshot());
        assert_eq!(s.rows.len(), 14);
        assert_eq!(s.selected, 0);
        assert_eq!(s.scroll_offset, 0);

        for _ in 0..8 {
            s.move_down();
        }
        assert_eq!(s.selected, 8);
        assert!(s.scroll_offset > 0);
        let (start, vis) = s.visible_window();
        assert_eq!(vis.len(), SETTINGS_VISIBLE_ROWS);
        assert!(s.selected >= start && s.selected < start + vis.len());

        // 回到第 0 项后再向上应回绕到末尾
        s.selected = 0;
        s.sync_scroll();
        s.move_up();
        assert_eq!(s.selected, s.rows.len() - 1);
    }
}
