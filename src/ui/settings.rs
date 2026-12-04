//! 原生四分栏配置中心模型、热键按键录制状态与滚动窗口导航（Pure Safe Rust）
//!
//! 实现流程：
//! 1. 按「常规 · 快捷键 · 搜索语法 · 引擎」四个顶部分栏清晰归类全部配置项与语法速查，保持 Linear 式克制排版；
//! 2. 支持 `Up`/`Down`、鼠标滚轮翻页，`Left`/`Right`/`Tab`/`Ctrl+1~4` 或鼠标单击切换顶部分栏，`Enter`/`Click` 触发对应 `SettingsAction`；
//! 3. 在「快捷键」分栏支持点击录制组合键与自定义 `/` 指令，在「搜索语法」分栏点击任意语法条目可直接回填示例到搜索框体验。

use crate::core::updater::{CURRENT_VERSION, UpdateUiState};
use crate::service::ServiceStateKind;
use crate::storage::config::CustomCommandConfig;

/// 设置面板单屏幕最多展示的行数
pub const SETTINGS_VISIBLE_ROWS: usize = 6;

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

/// 单行设置项展示模型
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsRow {
    pub title: String,
    pub subtitle: String,
    pub value_label: String,
    pub highlight_value: bool,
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
    let portable_tag = if snap.is_portable {
        "便携模式锁定"
    } else {
        "选择目录迁移"
    };
    let note_fmt_label = if snap.quick_note_format.trim().eq_ignore_ascii_case("md") {
        "Markdown (.md)"
    } else {
        "纯文本 (.txt)"
    };
    let (upd_subtitle, upd_label, upd_highlight, upd_action) = match &snap.update_state {
        UpdateUiState::Idle => (
            "从 GitHub Releases 检查新版本并强制校验 SHA-256 完整性".to_string(),
            "立即检查".to_string(),
            false,
            SettingsAction::CheckForUpdates,
        ),
        UpdateUiState::Checking => (
            "正在连接 GitHub Releases 获取最新版本信息...".to_string(),
            "检查中...".to_string(),
            true,
            SettingsAction::InfoOnly,
        ),
        UpdateUiState::UpToDate => (
            format!("当前 v{CURRENT_VERSION} 已是最新版本"),
            "已是最新".to_string(),
            false,
            SettingsAction::CheckForUpdates,
        ),
        UpdateUiState::Downloading { version } => (
            format!("已发现 v{version}，正在后台流式下载并校验 SHA-256..."),
            "下载中...".to_string(),
            true,
            SettingsAction::InfoOnly,
        ),
        UpdateUiState::Available { info } => {
            if info.sha256sums_url.is_some() {
                (
                    format!("发现新版本 v{}，点击下载并校验更新包", info.version),
                    "下载更新".to_string(),
                    true,
                    SettingsAction::DownloadAvailableUpdate,
                )
            } else {
                (
                    format!(
                        "发现新版本 v{}（缺少校验清单，请前往发布页手动下载）",
                        info.version
                    ),
                    "打开发布页".to_string(),
                    true,
                    SettingsAction::OpenReleasePage(info.html_url.clone()),
                )
            }
        }
        UpdateUiState::Ready { info, .. } => (
            format!("v{} 已通过 SHA-256 校验，点击重启并升级", info.version),
            "一键升级".to_string(),
            true,
            SettingsAction::ApplyReadyUpdate,
        ),
        UpdateUiState::Failed(msg) => (
            msg.clone(),
            "重试检查".to_string(),
            false,
            SettingsAction::CheckForUpdates,
        ),
    };

    vec![
        SettingsRow {
            title: "开机自动启动".to_string(),
            subtitle: "通过 HKCU\\Run 注册当前用户自启，无需管理员权限".to_string(),
            value_label: on_off(snap.auto_start).to_string(),
            highlight_value: false,
            action: SettingsAction::ToggleAutoStart,
        },
        SettingsRow {
            title: format!("检查更新（当前 v{CURRENT_VERSION}）"),
            subtitle: upd_subtitle,
            value_label: upd_label,
            highlight_value: upd_highlight,
            action: upd_action,
        },
        SettingsRow {
            title: "自动更新".to_string(),
            subtitle: "启动后静默检查并在后台下载校验新版本，就绪后提示一键升级".to_string(),
            value_label: on_off(snap.auto_update).to_string(),
            highlight_value: false,
            action: SettingsAction::ToggleAutoUpdate,
        },
        SettingsRow {
            title: "常驻顶栏灵动岛".to_string(),
            subtitle: "桌面顶部显示 148×28 极窄玻璃微胶囊，全屏时自动隐藏".to_string(),
            value_label: on_off(snap.island_persistent).to_string(),
            highlight_value: false,
            action: SettingsAction::ToggleIslandPersistent,
        },
        SettingsRow {
            title: "全屏免打扰".to_string(),
            subtitle: "游戏或全屏视频时自动注销热键并隐藏，绝不误触吞键".to_string(),
            value_label: on_off(snap.dnd_enabled).to_string(),
            highlight_value: false,
            action: SettingsAction::ToggleDnd,
        },
        SettingsRow {
            title: "剪贴板选中自动粘贴".to_string(),
            subtitle: "写回剪贴板后归还焦点并模拟 Ctrl+V，受 UIPI 拦截时静默降级".to_string(),
            value_label: on_off(snap.auto_paste).to_string(),
            highlight_value: false,
            action: SettingsAction::ToggleAutoPaste,
        },
        SettingsRow {
            title: "速记默认文件格式".to_string(),
            subtitle: "默认纯文本 Inbox.txt（记事本秒开），支持切换 Markdown Inbox.md".to_string(),
            value_label: note_fmt_label.to_string(),
            highlight_value: false,
            action: SettingsAction::ToggleQuickNoteFormat,
        },
        SettingsRow {
            title: "清空未置顶剪贴板历史".to_string(),
            subtitle: "保留所有已置顶条目并同步删除过期缩略图文件".to_string(),
            value_label: "立即清理".to_string(),
            highlight_value: false,
            action: SettingsAction::ClearUnpinnedClipboard,
        },
        SettingsRow {
            title: "用户数据目录（配置 / 脚本 / 速记）".to_string(),
            subtitle: snap.user_data_dir.clone(),
            value_label: portable_tag.to_string(),
            highlight_value: false,
            action: SettingsAction::MigrateUserDir,
        },
        SettingsRow {
            title: "本地缓存与索引目录（SQLite / 词典 / 图片）".to_string(),
            subtitle: snap.cache_data_dir.clone(),
            value_label: portable_tag.to_string(),
            highlight_value: false,
            action: SettingsAction::MigrateCacheDir,
        },
        SettingsRow {
            title: "打开配置文件 config.toml".to_string(),
            subtitle: "修改后下次呼出热键即刻热重载生效".to_string(),
            value_label: "打开文件".to_string(),
            highlight_value: false,
            action: SettingsAction::OpenConfigFile,
        },
        SettingsRow {
            title: "打开自定义脚本目录 scripts/".to_string(),
            subtitle: "放入 .bat/.cmd/.ps1/.py/.exe 后呼出即可运行".to_string(),
            value_label: "打开目录".to_string(),
            highlight_value: false,
            action: SettingsAction::OpenScriptsDir,
        },
    ]
}

fn build_shortcut_rows(
    snap: &SettingsSnapshot,
    recording: Option<HotkeyTarget>,
) -> Vec<SettingsRow> {
    let toggle_recording = recording == Some(HotkeyTarget::Toggle);
    let clip_recording = recording == Some(HotkeyTarget::Clipboard);

    let mut rows = vec![
        SettingsRow {
            title: "全局呼出热键".to_string(),
            subtitle: if toggle_recording {
                "请直接按下新的组合键（如 Alt+Space / Ctrl+Q），按 Esc 取消".to_string()
            } else {
                "点击或回车后直接按键录制，冲突时自动保留原热键".to_string()
            },
            value_label: if toggle_recording {
                "请按键...".to_string()
            } else {
                format!("{} · 修改", snap.hotkey)
            },
            highlight_value: toggle_recording,
            action: SettingsAction::StartRecordHotkey(HotkeyTarget::Toggle),
        },
        SettingsRow {
            title: "剪贴板历史热键".to_string(),
            subtitle: if clip_recording {
                "请直接按下新的组合键（如 Ctrl+Shift+V），按 Esc 取消".to_string()
            } else {
                "随时直达隐私优先剪贴板历史流（支持文本/色块/图片）".to_string()
            },
            value_label: if clip_recording {
                "请按键...".to_string()
            } else {
                format!("{} · 修改", snap.clipboard_hotkey)
            },
            highlight_value: clip_recording,
            action: SettingsAction::StartRecordHotkey(HotkeyTarget::Clipboard),
        },
        SettingsRow {
            title: "+ 新增自定义 / 快捷指令".to_string(),
            subtitle: "示例：/add bing 必应 https://www.bing.com/search?q={q}".to_string(),
            value_label: "去输入 /add".to_string(),
            highlight_value: false,
            action: SettingsAction::PrefillCommand("/add ".to_string()),
        },
    ];

    for cmd in &snap.custom_commands {
        rows.push(SettingsRow {
            title: format!("/{} · {}", cmd.trigger, cmd.title),
            subtitle: cmd.target.clone(),
            value_label: "点击删除".to_string(),
            highlight_value: false,
            action: SettingsAction::DeleteCustomCommand(cmd.trigger.clone()),
        });
    }

    // 面板内置操作快捷键与核心 `/` 指令速查表
    let quick_refs: &[(&str, &str, &str, Option<&str>)] = &[
        (
            "面板快捷键 · 模式与设置",
            "Ctrl+1~5 切换顶栏模式 · Ctrl+, 打开配置页 · Tab 展开二级菜单",
            "快捷键",
            None,
        ),
        (
            "面板快捷键 · 编辑与识图",
            "Ctrl+A 全选 · Ctrl+C/X/V 复制剪切粘贴 · 粘贴截图直接 OCR 翻译",
            "快捷键",
            None,
        ),
        (
            "/ — 全部指令下拉菜单",
            "在搜索框输入 / 查看所有内置指令、系统操作与自定义快捷指令",
            "去体验",
            Some("/"),
        ),
        (
            "/f · /dir — 文件与文件夹精搜",
            "按扩展名或目录精准筛选全盘文件（兼容 f / dir 前缀）",
            "指令",
            Some("/f "),
        ),
        (
            "/tr · /ocr — 翻译与截图取字",
            "中英互译、粘贴截图翻译，或用 /ocr 直接提取剪贴板截图文字",
            "指令",
            Some("/tr "),
        ),
        (
            "/conv — 离线格式转换器",
            "图片互转、图片↔PDF、调用本机 Office/WPS 静默导出 PDF",
            "指令",
            Some("/conv"),
        ),
        (
            "/timer · /w · /port — 实用工具",
            "灵动岛倒计时 (/timer 15m 泡茶)、窗口切换 (/w)、端口查杀 (/port 8080)",
            "指令",
            Some("/timer "),
        ),
        (
            "/lock · /sleep · /mute · /ip",
            "一键锁屏、睡眠、静音切换、查本机 IP、清空回收站与关机重启",
            "系统",
            Some("/"),
        ),
    ];

    for &(title, subtitle, tag, prefill) in quick_refs {
        rows.push(SettingsRow {
            title: title.to_string(),
            subtitle: subtitle.to_string(),
            value_label: tag.to_string(),
            highlight_value: false,
            action: match prefill {
                Some(p) => SettingsAction::PrefillCommand(p.to_string()),
                None => SettingsAction::InfoOnly,
            },
        });
    }

    rows
}

fn build_search_syntax_rows() -> Vec<SettingsRow> {
    let entries: &[(&str, &str, &str, Option<&str>)] = &[
        (
            "布尔逻辑：空格(与) · |(或) · !(非)",
            "例：rust cargo | *.rs | *.toml | !target（优先级：! > 与 > |）",
            "试用示例",
            Some("<*.rs | *.toml> !target"),
        ),
        (
            "精确短语与分组：\"...\" · <...> · (...)",
            "双引号匹配含空格完整串，尖括号或圆括号控制布尔优先级",
            "试用示例",
            Some("<doc: | img:> !\"temp\""),
        ),
        (
            "通配符与正则：* · ? · regex:",
            "* 匹配任意字符、? 匹配单字符，regex:^report_\\d{4} 支持正则匹配",
            "试用示例",
            Some("report_*.pdf"),
        ),
        (
            "文件类型宏：doc: img: video: audio:",
            "内置后缀快捷前缀，还支持 image: zip: exe: folder:（仅目录）",
            "试用示例",
            Some("doc: "),
        ),
        (
            "时间过滤：dm:(修改) · dc:(创建)",
            "支持 today / yesterday / last7days、比较符 >2026-11-01 与区间 a..b",
            "试用示例",
            Some("dm:last7days"),
        ),
        (
            "体积与空文件：size: · empty:",
            "支持 >100mb / <500kb / 10mb..50mb 区间，empty: 筛空文件",
            "试用示例",
            Some("size:>10mb"),
        ),
        (
            "路径、后缀与正文：path: ext: content:",
            "path: 匹配完整路径 · ext:rs;py 精确多后缀 · content: 全文扫描",
            "试用示例",
            Some("ext:rs;toml "),
        ),
        (
            "匹配修饰符与拼音：case: · ww: · pinyin:",
            "可叠加前缀：区分大小写 / 全字匹配 / 中文首字母与全拼（如 pinyin:sn）",
            "试用示例",
            Some("pinyin:"),
        ),
        (
            "查询执行优先级优化（自动生效）",
            "按代价升序重排：内存属性/宏 → 文件名/拼音 → 路径 → 磁盘 content:",
            "自动优化",
            None,
        ),
    ];

    entries
        .iter()
        .map(|&(title, subtitle, label, prefill)| SettingsRow {
            title: title.to_string(),
            subtitle: subtitle.to_string(),
            value_label: label.to_string(),
            highlight_value: false,
            action: match prefill {
                Some(p) => SettingsAction::PrefillCommand(p.to_string()),
                None => SettingsAction::InfoOnly,
            },
        })
        .collect()
}

fn build_engine_rows(snap: &SettingsSnapshot) -> Vec<SettingsRow> {
    let svc_label = match snap.service_state {
        ServiceStateKind::Running => "运行中 · 卸载",
        ServiceStateKind::Stopped => "已安装 · 卸载",
        ServiceStateKind::NotInstalled => "未安装 · 启用",
    };
    vec![
        SettingsRow {
            title: "全盘极速索引服务 (ZephIndexSvc)".to_string(),
            subtitle: format!("当前生效引擎：{}", snap.active_backend),
            value_label: svc_label.to_string(),
            highlight_value: false,
            action: SettingsAction::ToggleUsnService,
        },
        SettingsRow {
            title: "重建本地全盘索引".to_string(),
            subtitle: "低优先级重扫本地固定盘符并更新紧凑 mmap 索引".to_string(),
            value_label: "立即重建".to_string(),
            highlight_value: false,
            action: SettingsAction::RebuildLocalIndex,
        },
        SettingsRow {
            title: "默认网页搜索引擎".to_string(),
            subtitle: format!("无本地结果时兜底跳转：{}", snap.default_search_url),
            value_label: search_engine_label(&snap.default_search_url).to_string(),
            highlight_value: false,
            action: SettingsAction::CycleDefaultSearchEngine,
        },
        SettingsRow {
            title: "在线翻译引擎模式".to_string(),
            subtitle: "无 API Key 自动走免密公共翻译，配置后切换云端大模型 / DeepL".to_string(),
            value_label: translate_mode_label(&snap.translate_mode).to_string(),
            highlight_value: false,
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
            highlight_value: false,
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
            highlight_value: false,
            action: SettingsAction::DeleteApiKey,
        },
    ]
}

const fn on_off(v: bool) -> &'static str {
    if v { "已开启" } else { "已关闭" }
}

fn translate_mode_label(mode: &str) -> &'static str {
    match mode.trim().to_ascii_lowercase().as_str() {
        "free" => "仅免费公共接口",
        "cloud" => "仅云端 API",
        _ => "自动（云端优先）",
    }
}

fn search_engine_label(url: &str) -> &'static str {
    let lower = url.to_ascii_lowercase();
    if lower.contains("google.com") {
        "Google"
    } else if lower.contains("baidu.com") {
        "百度"
    } else if lower.contains("bing.com") {
        "必应 Bing"
    } else {
        "自定义引擎"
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
        assert_eq!(s.rows[1].action, SettingsAction::CheckForUpdates);
        assert_eq!(s.rows[2].action, SettingsAction::ToggleAutoUpdate);

        for _ in 0..8 {
            s.move_down();
        }
        assert_eq!(s.selected, 8);
        assert!(s.scroll_offset > 0);
        let (start, vis) = s.visible_window();
        assert_eq!(vis.len(), SETTINGS_VISIBLE_ROWS);
        assert!(s.selected >= start && s.selected < start + vis.len());

        // 切换到「快捷键与指令」分栏并进入热键录制态
        s.cycle_tab(1, &snap);
        assert_eq!(s.active_tab, SettingsTab::Shortcuts);
        assert_eq!(s.selected, 0);
        assert!(s.rows.iter().any(
            |r| matches!(r.action, SettingsAction::DeleteCustomCommand(ref t) if t == "bing")
        ));

        s.set_recording(Some(HotkeyTarget::Toggle), &snap);
        assert!(s.rows[0].highlight_value);
        assert_eq!(s.rows[0].value_label, "请按键...");

        // 切换到「搜索语法」分栏，验证 6 类语法说明与点击回填示例
        s.cycle_tab(1, &snap);
        assert_eq!(s.active_tab, SettingsTab::SearchSyntax);
        assert_eq!(s.recording_hotkey, None);
        assert_eq!(s.rows.len(), 9);
        assert!(matches!(
            s.rows[0].action,
            SettingsAction::PrefillCommand(ref p) if p.contains("|")
        ));

        // 切换到「引擎」分栏
        s.cycle_tab(1, &snap);
        assert_eq!(s.active_tab, SettingsTab::Engines);
        assert_eq!(s.rows.len(), 6);
    }
}
