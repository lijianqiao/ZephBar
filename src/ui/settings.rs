//! 原生四分栏极简配置中心模型、矢量控件描述与滚动窗口导航（Pure Safe Rust）
//!
//! 实现流程：
//! 1. 按「常规 · 快捷键 · 搜索语法 · 引擎」四个顶部分栏组织配置与语法速查，去掉冗长解释小字，
//!    用原生矢量开关（Toggle）、紧凑动作药丸（ActionPill）与分组分隔线实现自解释布局；
//! 2. 支持 `Up`/`Down`、鼠标滚轮翻页，`Left`/`Right`/`Tab`/`Ctrl+1~4` 或鼠标单击切分栏，`Enter`/`Click` 触发对应 `SettingsAction`；
//! 3. 在「快捷键」分栏支持点击就地录制组合键与管理自定义 `/` 指令，在「搜索语法」分栏点击任意条目即可一键回填示例体验。

use crate::core::updater::{CURRENT_VERSION, UpdateUiState};
use crate::service::ServiceStateKind;
use crate::storage::config::CustomCommandConfig;

/// 设置面板单屏幕最多展示的行数（移除底部常驻提示条后可舒适展示 7 行）
pub const SETTINGS_VISIBLE_ROWS: usize = 7;

/// 配置中心顶部分栏
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Shortcuts,
    SearchSyntax,
    Engines,
}

/// 顶部分栏定义（顺序与界面胶囊渲染严格一致）
pub const SETTINGS_TABS: &[(SettingsTab, &str)] = &[
    (SettingsTab::General, "常规"),
    (SettingsTab::Shortcuts, "快捷键"),
    (SettingsTab::SearchSyntax, "搜索语法"),
    (SettingsTab::Engines, "引擎"),
];

impl SettingsTab {
    pub const fn index(self) -> usize {
        match self {
            Self::General => 0,
            Self::Shortcuts => 1,
            Self::SearchSyntax => 2,
            Self::Engines => 3,
        }
    }

    pub const fn from_index(idx: usize) -> Option<Self> {
        match idx {
            0 => Some(Self::General),
            1 => Some(Self::Shortcuts),
            2 => Some(Self::SearchSyntax),
            3 => Some(Self::Engines),
            _ => None,
        }
    }
}

/// 当前正在录制按键的全局热键目标
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyTarget {
    Toggle,
    Clipboard,
}

/// 设置行右侧自解释控件形态
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsControl {
    /// 原生矢量胶囊开关（布尔状态一目了然，无需文字说明）
    Toggle(bool),
    /// 可点击动作药丸（`accent = true` 时使用蓝色柔光强调）
    ActionPill { label: String, accent: bool },
    /// 紧凑状态/热键徽章（`highlight = true` 时高亮，如热键录制态）
    ValueBadge { label: String, highlight: bool },
}

/// 设置行可触发的原子操作
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsAction {
    ToggleDnd,
    ToggleIslandPersistent,
    ToggleAutoStart,
    ToggleAutoUpdate,
    CheckForUpdates,
    DownloadAvailableUpdate,
    ApplyReadyUpdate,
    OpenReleasePage(String),
    ToggleAutoPaste,
    ToggleQuickNoteFormat,
    CycleDefaultSearchEngine,
    StartRecordHotkey(HotkeyTarget),
    DeleteCustomCommand(String),
    PrefillCommand(String),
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
    InfoOnly,
}

/// 单行设置项展示模型（无冗长说明段落，仅必要动态路径/状态/语法样本）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsRow {
    pub title: String,
    pub subtitle: String,
    pub control: SettingsControl,
    /// 若该行为新分组首项，提供极轻分组标示（用于行间细分隔与视觉呼吸）
    pub group_start: bool,
    pub action: SettingsAction,
}

/// 组装设置界面所需的实时状态快照
#[derive(Debug, Clone)]
pub struct SettingsSnapshot {
    pub hotkey: String,
    pub clipboard_hotkey: String,
    pub dnd_enabled: bool,
    pub island_persistent: bool,
    pub auto_start: bool,
    pub auto_update: bool,
    pub update_state: UpdateUiState,
    pub auto_paste: bool,
    pub quick_note_format: String,
    pub default_search_url: String,
    pub custom_commands: Vec<CustomCommandConfig>,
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

/// 原生配置中心状态机
#[derive(Debug, Default)]
pub struct SettingsState {
    pub active_tab: SettingsTab,
    pub recording_hotkey: Option<HotkeyTarget>,
    pub rows: Vec<SettingsRow>,
    pub selected: usize,
    pub scroll_offset: usize,
}

impl SettingsState {
    /// 切换顶部分栏并刷新对应行列表
    pub fn set_tab(&mut self, tab: SettingsTab, snap: &SettingsSnapshot) {
        self.recording_hotkey = None;
        if self.active_tab != tab {
            self.active_tab = tab;
            self.selected = 0;
            self.scroll_offset = 0;
        }
        self.rebuild(snap);
    }

    /// 按方向循环切换四个顶部分栏
    pub fn cycle_tab(&mut self, delta: isize, snap: &SettingsSnapshot) {
        let len = SETTINGS_TABS.len() as isize;
        let cur = self.active_tab.index() as isize;
        let next_idx = ((cur + delta) % len + len) % len;
        if let Some(tab) = SettingsTab::from_index(next_idx as usize) {
            self.set_tab(tab, snap);
        }
    }

    /// 进入或退出全局热键录制状态
    pub fn set_recording(&mut self, target: Option<HotkeyTarget>, snap: &SettingsSnapshot) {
        self.recording_hotkey = target;
        self.rebuild(snap);
    }

    pub fn rebuild(&mut self, snap: &SettingsSnapshot) {
        self.rows = match self.active_tab {
            SettingsTab::General => build_general_rows(snap),
            SettingsTab::Shortcuts => build_shortcut_rows(snap, self.recording_hotkey),
            SettingsTab::SearchSyntax => build_search_syntax_rows(),
            SettingsTab::Engines => build_engine_rows(snap),
        };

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
        self.rows.get(self.selected).map(|r| r.action.clone())
    }

    pub fn action_at_visible(&mut self, visible_idx: usize) -> Option<SettingsAction> {
        let abs = self.scroll_offset + visible_idx;
        if abs < self.rows.len() {
            self.selected = abs;
            self.sync_scroll();
            Some(self.rows[abs].action.clone())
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

fn build_general_rows(snap: &SettingsSnapshot) -> Vec<SettingsRow> {
    let migrate_label = if snap.is_portable {
        "便携锁定"
    } else {
        "迁移"
    };
    let note_fmt_label = if snap.quick_note_format.trim().eq_ignore_ascii_case("md") {
        "Inbox.md"
    } else {
        "Inbox.txt"
    };
    let (upd_subtitle, upd_control, upd_action) = match &snap.update_state {
        UpdateUiState::Idle => (
            format!("当前 v{CURRENT_VERSION}"),
            SettingsControl::ActionPill {
                label: "立即检查".into(),
                accent: false,
            },
            SettingsAction::CheckForUpdates,
        ),
        UpdateUiState::Checking => (
            format!("当前 v{CURRENT_VERSION} · 检查中"),
            SettingsControl::ValueBadge {
                label: "检查中...".into(),
                highlight: true,
            },
            SettingsAction::InfoOnly,
        ),
        UpdateUiState::UpToDate => (
            format!("当前 v{CURRENT_VERSION} · 已是最新"),
            SettingsControl::ActionPill {
                label: "重检".into(),
                accent: false,
            },
            SettingsAction::CheckForUpdates,
        ),
        UpdateUiState::Downloading { version } => (
            format!("v{version} 校验下载中"),
            SettingsControl::ValueBadge {
                label: "下载中...".into(),
                highlight: true,
            },
            SettingsAction::InfoOnly,
        ),
        UpdateUiState::Available { info } => {
            if info.sha256sums_url.is_some() {
                (
                    format!("发现新版本 v{}", info.version),
                    SettingsControl::ActionPill {
                        label: "下载更新".into(),
                        accent: true,
                    },
                    SettingsAction::DownloadAvailableUpdate,
                )
            } else {
                (
                    format!("发现新版本 v{}", info.version),
                    SettingsControl::ActionPill {
                        label: "发布页".into(),
                        accent: true,
                    },
                    SettingsAction::OpenReleasePage(info.html_url.clone()),
                )
            }
        }
        UpdateUiState::Ready { info, .. } => (
            format!("v{} 已通过 SHA-256 校验", info.version),
            SettingsControl::ActionPill {
                label: "一键升级".into(),
                accent: true,
            },
            SettingsAction::ApplyReadyUpdate,
        ),
        UpdateUiState::Failed(msg) => (
            msg.clone(),
            SettingsControl::ActionPill {
                label: "重试".into(),
                accent: false,
            },
            SettingsAction::CheckForUpdates,
        ),
    };

    vec![
        // 分组 1：系统与更新
        SettingsRow {
            title: "开机自动启动".into(),
            subtitle: String::new(),
            control: SettingsControl::Toggle(snap.auto_start),
            group_start: false,
            action: SettingsAction::ToggleAutoStart,
        },
        SettingsRow {
            title: "检查更新".into(),
            subtitle: upd_subtitle,
            control: upd_control,
            group_start: false,
            action: upd_action,
        },
        SettingsRow {
            title: "自动更新".into(),
            subtitle: String::new(),
            control: SettingsControl::Toggle(snap.auto_update),
            group_start: false,
            action: SettingsAction::ToggleAutoUpdate,
        },
        // 分组 2：交互与速记
        SettingsRow {
            title: "常驻顶栏灵动岛".into(),
            subtitle: String::new(),
            control: SettingsControl::Toggle(snap.island_persistent),
            group_start: true,
            action: SettingsAction::ToggleIslandPersistent,
        },
        SettingsRow {
            title: "全屏免打扰".into(),
            subtitle: String::new(),
            control: SettingsControl::Toggle(snap.dnd_enabled),
            group_start: false,
            action: SettingsAction::ToggleDnd,
        },
        SettingsRow {
            title: "剪贴板自动粘贴".into(),
            subtitle: String::new(),
            control: SettingsControl::Toggle(snap.auto_paste),
            group_start: false,
            action: SettingsAction::ToggleAutoPaste,
        },
        SettingsRow {
            title: "速记文件格式".into(),
            subtitle: String::new(),
            control: SettingsControl::ValueBadge {
                label: note_fmt_label.into(),
                highlight: false,
            },
            group_start: false,
            action: SettingsAction::ToggleQuickNoteFormat,
        },
        SettingsRow {
            title: "清空未置顶剪贴板".into(),
            subtitle: String::new(),
            control: SettingsControl::ActionPill {
                label: "清理".into(),
                accent: false,
            },
            group_start: false,
            action: SettingsAction::ClearUnpinnedClipboard,
        },
        // 分组 3：数据位置与配置
        SettingsRow {
            title: "用户数据目录".into(),
            subtitle: snap.user_data_dir.clone(),
            control: SettingsControl::ActionPill {
                label: migrate_label.into(),
                accent: false,
            },
            group_start: true,
            action: SettingsAction::MigrateUserDir,
        },
        SettingsRow {
            title: "本地缓存目录".into(),
            subtitle: snap.cache_data_dir.clone(),
            control: SettingsControl::ActionPill {
                label: migrate_label.into(),
                accent: false,
            },
            group_start: false,
            action: SettingsAction::MigrateCacheDir,
        },
        SettingsRow {
            title: "配置文件 config.toml".into(),
            subtitle: String::new(),
            control: SettingsControl::ActionPill {
                label: "打开".into(),
                accent: false,
            },
            group_start: false,
            action: SettingsAction::OpenConfigFile,
        },
        SettingsRow {
            title: "自定义脚本目录 scripts/".into(),
            subtitle: String::new(),
            control: SettingsControl::ActionPill {
                label: "打开".into(),
                accent: false,
            },
            group_start: false,
            action: SettingsAction::OpenScriptsDir,
        },
    ]
}

fn build_shortcut_rows(
    snap: &SettingsSnapshot,
    recording: Option<HotkeyTarget>,
) -> Vec<SettingsRow> {
    let toggle_rec = recording == Some(HotkeyTarget::Toggle);
    let clip_rec = recording == Some(HotkeyTarget::Clipboard);

    let mut rows = vec![
        SettingsRow {
            title: "全局呼出热键".into(),
            subtitle: if toggle_rec {
                "按下新组合键，Esc 取消".into()
            } else {
                String::new()
            },
            control: SettingsControl::ValueBadge {
                label: if toggle_rec {
                    "请按键...".into()
                } else {
                    snap.hotkey.clone()
                },
                highlight: toggle_rec,
            },
            group_start: false,
            action: SettingsAction::StartRecordHotkey(HotkeyTarget::Toggle),
        },
        SettingsRow {
            title: "剪贴板历史热键".into(),
            subtitle: if clip_rec {
                "按下新组合键，Esc 取消".into()
            } else {
                String::new()
            },
            control: SettingsControl::ValueBadge {
                label: if clip_rec {
                    "请按键...".into()
                } else {
                    snap.clipboard_hotkey.clone()
                },
                highlight: clip_rec,
            },
            group_start: false,
            action: SettingsAction::StartRecordHotkey(HotkeyTarget::Clipboard),
        },
        SettingsRow {
            title: "新增自定义 / 指令".into(),
            subtitle: "/add bing 必应 https://www.bing.com/search?q={q}".into(),
            control: SettingsControl::ActionPill {
                label: "去输入".into(),
                accent: true,
            },
            group_start: true,
            action: SettingsAction::PrefillCommand("/add ".into()),
        },
    ];

    for cmd in &snap.custom_commands {
        rows.push(SettingsRow {
            title: format!("/{} · {}", cmd.trigger, cmd.title),
            subtitle: cmd.target.clone(),
            control: SettingsControl::ActionPill {
                label: "删除".into(),
                accent: false,
            },
            group_start: false,
            action: SettingsAction::DeleteCustomCommand(cmd.trigger.clone()),
        });
    }

    let quick_refs: &[(&str, &str, &str)] = &[
        ("/  全部指令菜单", "浏览所有内置与自定义指令", "/"),
        (
            "/tr · /ocr  翻译与识图",
            "双轨翻译 / 剪贴板截图取字",
            "/tr ",
        ),
        ("/conv  离线格式转换", "图片互转 · PDF · Office", "/conv"),
        (
            "/timer · /w · /port",
            "倒计时 · 切窗口 · 端口查杀",
            "/timer ",
        ),
        ("/lock · /sleep · /ip", "锁屏 · 睡眠 · 静音 · 本机 IP", "/"),
    ];

    for (idx, &(title, subtitle, prefill)) in quick_refs.iter().enumerate() {
        rows.push(SettingsRow {
            title: title.into(),
            subtitle: subtitle.into(),
            control: SettingsControl::ActionPill {
                label: "试用".into(),
                accent: false,
            },
            group_start: idx == 0,
            action: SettingsAction::PrefillCommand(prefill.into()),
        });
    }

    rows
}

fn build_search_syntax_rows() -> Vec<SettingsRow> {
    let entries: &[(&str, &str, Option<&str>, bool)] = &[
        (
            "布尔逻辑  空格(与) · |(或) · !(非)",
            "rust cargo · *.rs | *.toml · !target",
            Some("<*.rs | *.toml> !target"),
            false,
        ),
        (
            "短语与分组  \"...\" · <...> · (...)",
            "<doc: | img:> !\"temp\"",
            Some("<doc: | img:> !\"temp\""),
            false,
        ),
        (
            "通配符与正则  * · ? · regex:",
            "report_*.pdf · regex:^report_\\d{4}",
            Some("report_*.pdf"),
            false,
        ),
        (
            "文件类型宏  doc: img: video: audio:",
            "另支持 image: zip: exe: folder:",
            Some("doc: "),
            true,
        ),
        (
            "时间过滤  dm:(修改) · dc:(创建)",
            "today · yesterday · last7days · a..b",
            Some("dm:last7days"),
            false,
        ),
        (
            "体积与空文件  size: · empty:",
            "size:>100mb · size:10mb..50mb · empty:",
            Some("size:>10mb"),
            false,
        ),
        (
            "路径、后缀与正文  path: ext: content:",
            "path:src · ext:rs;py · content:TODO",
            Some("ext:rs;toml "),
            false,
        ),
        (
            "匹配修饰符  case: · ww: · pinyin:",
            "区分大小写 · 全字匹配 · 首字母/全拼",
            Some("pinyin:"),
            true,
        ),
        (
            "查询执行优先级自动优化",
            "内存属性/宏 → 文件名/拼音 → 路径 → content:",
            None,
            false,
        ),
    ];

    entries
        .iter()
        .map(|&(title, subtitle, prefill, group_start)| SettingsRow {
            title: title.into(),
            subtitle: subtitle.into(),
            control: match prefill {
                Some(_) => SettingsControl::ActionPill {
                    label: "试用".into(),
                    accent: false,
                },
                None => SettingsControl::ValueBadge {
                    label: "自动优化".into(),
                    highlight: false,
                },
            },
            group_start,
            action: match prefill {
                Some(p) => SettingsAction::PrefillCommand(p.into()),
                None => SettingsAction::InfoOnly,
            },
        })
        .collect()
}

fn build_engine_rows(snap: &SettingsSnapshot) -> Vec<SettingsRow> {
    let (svc_label, svc_accent) = match snap.service_state {
        ServiceStateKind::Running => ("运行中 · 卸载", false),
        ServiceStateKind::Stopped => ("已停止 · 卸载", false),
        ServiceStateKind::NotInstalled => ("启用服务", true),
    };
    vec![
        SettingsRow {
            title: "全盘极速服务 ZephIndexSvc".into(),
            subtitle: snap.active_backend.clone(),
            control: SettingsControl::ActionPill {
                label: svc_label.into(),
                accent: svc_accent,
            },
            group_start: false,
            action: SettingsAction::ToggleUsnService,
        },
        SettingsRow {
            title: "重建本地全盘索引".into(),
            subtitle: String::new(),
            control: SettingsControl::ActionPill {
                label: "重建".into(),
                accent: false,
            },
            group_start: false,
            action: SettingsAction::RebuildLocalIndex,
        },
        SettingsRow {
            title: "默认网页搜索引擎".into(),
            subtitle: snap.default_search_url.clone(),
            control: SettingsControl::ValueBadge {
                label: search_engine_label(&snap.default_search_url).into(),
                highlight: false,
            },
            group_start: true,
            action: SettingsAction::CycleDefaultSearchEngine,
        },
        SettingsRow {
            title: "在线翻译模式".into(),
            subtitle: String::new(),
            control: SettingsControl::ValueBadge {
                label: translate_mode_label(&snap.translate_mode).into(),
                highlight: false,
            },
            group_start: false,
            action: SettingsAction::CycleTranslateMode,
        },
        SettingsRow {
            title: "翻译 API Key（剪贴板导入）".into(),
            subtitle: format!("{} · {}", snap.translate_provider, snap.translate_model),
            control: SettingsControl::ActionPill {
                label: if snap.has_api_key {
                    "更新密钥".into()
                } else {
                    "导入密钥".into()
                },
                accent: !snap.has_api_key,
            },
            group_start: false,
            action: SettingsAction::SaveApiKeyFromClipboard,
        },
        SettingsRow {
            title: "清除翻译 API Key".into(),
            subtitle: String::new(),
            control: SettingsControl::ActionPill {
                label: if snap.has_api_key {
                    "清除".into()
                } else {
                    "未配置".into()
                },
                accent: false,
            },
            group_start: false,
            action: SettingsAction::DeleteApiKey,
        },
    ]
}

fn translate_mode_label(mode: &str) -> &'static str {
    match mode.trim().to_ascii_lowercase().as_str() {
        "free" => "免费公共",
        "cloud" => "云端 API",
        _ => "自动择优",
    }
}

fn search_engine_label(url: &str) -> &'static str {
    let lower = url.to_ascii_lowercase();
    if lower.contains("google.com") {
        "Google"
    } else if lower.contains("baidu.com") {
        "百度"
    } else if lower.contains("bing.com") {
        "Bing"
    } else {
        "自定义"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot() -> SettingsSnapshot {
        SettingsSnapshot {
            hotkey: "Alt+Space".into(),
            clipboard_hotkey: "Ctrl+Shift+V".into(),
            dnd_enabled: true,
            island_persistent: false,
            auto_start: true,
            auto_update: true,
            update_state: UpdateUiState::Idle,
            auto_paste: true,
            quick_note_format: "txt".into(),
            default_search_url: "https://www.bing.com/search?q={q}".into(),
            custom_commands: vec![CustomCommandConfig {
                trigger: "bing".into(),
                title: "必应搜索".into(),
                target: "https://www.bing.com/search?q={q}".into(),
            }],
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
    fn settings_tabs_and_recording_should_work_cleanly() {
        let snap = sample_snapshot();
        let mut s = SettingsState::default();
        s.rebuild(&snap);
        assert_eq!(s.active_tab, SettingsTab::General);
        assert_eq!(s.rows.len(), 12);
        assert_eq!(s.rows[0].control, SettingsControl::Toggle(true));
        assert_eq!(s.rows[1].action, SettingsAction::CheckForUpdates);
        assert_eq!(s.rows[2].action, SettingsAction::ToggleAutoUpdate);
        assert_eq!(s.rows[2].control, SettingsControl::Toggle(true));

        for _ in 0..8 {
            s.move_down();
        }
        assert_eq!(s.selected, 8);
        assert!(s.scroll_offset > 0);
        let (start, vis) = s.visible_window();
        assert_eq!(vis.len(), SETTINGS_VISIBLE_ROWS);
        assert!(s.selected >= start && s.selected < start + vis.len());

        // 切换到「快捷键」分栏并进入热键录制态
        s.cycle_tab(1, &snap);
        assert_eq!(s.active_tab, SettingsTab::Shortcuts);
        assert_eq!(s.selected, 0);
        assert!(s.rows.iter().any(
            |r| matches!(r.action, SettingsAction::DeleteCustomCommand(ref t) if t == "bing")
        ));

        s.set_recording(Some(HotkeyTarget::Toggle), &snap);
        assert_eq!(
            s.rows[0].control,
            SettingsControl::ValueBadge {
                label: "请按键...".into(),
                highlight: true,
            }
        );

        // 切换到「搜索语法」分栏，验证 6 类语法说明与点击回填示例
        s.cycle_tab(1, &snap);
        assert_eq!(s.active_tab, SettingsTab::SearchSyntax);
        assert_eq!(s.recording_hotkey, None);
        assert_eq!(s.rows.len(), 9);
        assert_eq!(
            s.rows
                .iter()
                .filter(|r| matches!(r.action, SettingsAction::PrefillCommand(_)))
                .count(),
            8
        );

        // 切换到「引擎」分栏
        s.cycle_tab(1, &snap);
        assert_eq!(s.active_tab, SettingsTab::Engines);
        assert_eq!(s.rows.len(), 6);
    }
}
