//! 搜索路由器、前缀胶囊解析、结果模型与 Frecency 综合排序
//!
//! 实现流程：
//! 1. 解析输入框前缀触发词（`f `、`dir `、`tr `、`fy `、`cc `、`n `），转为独立 `SearchMode` 胶囊；
//! 2. 根据当前模式调度计算器、剪贴板历史、10 秒智能上下文建议、应用与自定义脚本、三层文件引擎与双模翻译；
//! 3. 结合 `fuzzy_match_score` 与 SQLite Frecency 记忆进行综合排序并产出统一 `SearchItem` 列表。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use crate::core::apps::{AppEntry, AppLaunchTarget};
use crate::core::calc::{RateTable, evaluate_calc_mode_items, evaluate_query};
use crate::core::clipboard_mgr::{ContextSuggestion, parse_hex_color};
use crate::core::commands::{
    build_port_lookup_items, build_web_fallback_item, query_slash_commands,
};
use crate::core::converter::{ConvertTarget, suggest_conversions};
use crate::core::devtools::evaluate_timestamp_query;
use crate::core::files::{FileFilter, TieredFileSearch};
use crate::core::fuzzy::{PreparedQuery, fuzzy_match_precomputed, fuzzy_match_score};
use crate::core::query::has_structured_syntax;
use crate::core::quick_note::QuickNoteEntry;
use crate::core::scripts::{ScriptEntry, ScriptMode};
use crate::core::translate::OfflineDictionary;
use crate::storage::config::CustomCommandConfig;
use crate::storage::db::{ClipKind, ClipRecord};
use crate::ui::theme::ColorRgba;

/// 搜索模式（对应顶部模式选择胶囊条与前缀指令）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchMode {
    Global,
    Files,
    Dirs,
    Calc,
    Translate,
    Commands,
    Clipboard,
    QuickNote,
}

/// 呼出界面顶部常驻展示的 5 枚模式选择胶囊
pub const MODE_BAR_TABS: &[(SearchMode, &str)] = &[
    (SearchMode::Global, "搜索"),
    (SearchMode::Calc, "计算"),
    (SearchMode::Translate, "翻译"),
    (SearchMode::Commands, "指令"),
    (SearchMode::QuickNote, "速记"),
];

/// 全局空态温和轮播的语义占位提示（输入首字或 `/` 时立即消失，零常驻文字噪点）
pub const GLOBAL_PLACEHOLDER_HINTS: &[&str] = &[
    "搜索应用或文件，或输入 / 指令、=128*4、fy 翻译",
    "试试计算：=128*4 · 1024 mb to gb · 72 usd to cny",
    "试试翻译：fy 效率 · Ctrl+V 粘贴截图识图翻译",
    "试试精搜：doc: dm:last7days · <*.rs | *.toml> !target",
];

impl SearchMode {
    /// 仅对未出现在 5 枚顶部模式条中的子模式展示输入框内联前缀胶囊，避免视觉重复
    pub const fn inline_badge_label(self) -> Option<&'static str> {
        match self {
            Self::Files => Some("文件"),
            Self::Dirs => Some("文件夹"),
            Self::Clipboard => Some("剪贴板"),
            Self::Global | Self::Calc | Self::Translate | Self::Commands | Self::QuickNote => None,
        }
    }

    /// 各模式对应的极简动态语义占位符（Global 模式按 `step` 轮播核心语法示例）
    pub const fn placeholder_at(self, step: usize) -> &'static str {
        match self {
            Self::Global => GLOBAL_PLACEHOLDER_HINTS[step % GLOBAL_PLACEHOLDER_HINTS.len()],
            Self::Files => "搜索文件，如 report_*.pdf 或 doc: dm:today",
            Self::Dirs => "搜索文件夹...",
            Self::Calc => "128 * 4 · 1024 mb to gb · 0xff + 1",
            Self::Translate => "输入中英文，或 Ctrl+V 粘贴截图翻译",
            Self::Commands => "运行内置指令或自定义脚本...",
            Self::Clipboard => "搜索剪贴板历史...",
            Self::QuickNote => "输入闪念速记，回车写入 Inbox",
        }
    }

    /// 映射到顶部模式选择条中应高亮的标签索引
    pub const fn mode_bar_index(self) -> Option<usize> {
        match self {
            Self::Global | Self::Files | Self::Dirs => Some(0),
            Self::Calc => Some(1),
            Self::Translate => Some(2),
            Self::Commands => Some(3),
            Self::QuickNote => Some(4),
            Self::Clipboard => None,
        }
    }
}

/// 内置系统快捷控制指令类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemCommandKind {
    Lock,
    Sleep,
    Shutdown,
    Restart,
    EmptyRecycleBin,
    ToggleMute,
    OpenHosts,
    OpenEnvVars,
}

/// 候选条目的主键动作
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemAction {
    LaunchApp(AppLaunchTarget),
    OpenFile(PathBuf),
    CopyText(String),
    AppendNote(String),
    PasteClipboardItem {
        id: i64,
        kind: ClipKind,
        content: String,
        image_path: Option<PathBuf>,
    },
    RunScript {
        path: PathBuf,
        title: String,
        ext: String,
        mode: ScriptMode,
        accepts_args: bool,
        user_args: Option<String>,
        confirm: bool,
    },
    TriggerOnlineTranslate {
        text: String,
    },
    OpenUrl(String),
    OpenSettings,
    TriggerRebuildIndex,
    OpenUserDataDir,
    OpenQuickNoteFile,
    ClearUnpinnedClipboard,
    /// 从 `/` 指令菜单切入目标搜索模式并带入初始查询词（不隐藏窗口）
    SwitchMode {
        mode: SearchMode,
        query: String,
    },
    /// 向搜索框预填文本以便用户继续输入参数（如 `/add `、`/bing `，不隐藏窗口）
    PrefillInput(String),
    /// 新增或更新用户自定义 `/` 指令
    SaveCustomCommand(CustomCommandConfig),
    /// 删除用户自定义 `/` 指令
    DeleteCustomCommand(String),
    /// 系统快捷控制动作（高危动作带二次确认标志）
    SystemCommand {
        kind: SystemCommandKind,
        title: String,
        confirm: bool,
    },
    /// 启动灵动岛后台倒计时提醒
    StartTimer {
        secs: u64,
        label: String,
    },
    /// 取消指定 ID 的活跃倒计时
    CancelTimer(u64),
    /// 将指定桌面窗口还原并前置聚焦
    SwitchWindow {
        hwnd: isize,
        title: String,
    },
    /// 结束占用指定端口的进程（默认需二次确认）
    KillProcess {
        pid: u32,
        name: String,
        confirm: bool,
    },
    /// 调用 Windows 原生离线 OCR 识别剪贴板截图（可选串联翻译引擎）
    OcrClipboardImage {
        translate: bool,
    },
    /// 后台执行离线格式转换（图片互转 / 图片↔PDF / 本机 Office & WPS 文档转 PDF）
    ConvertFiles {
        sources: Vec<PathBuf>,
        target: ConvertTarget,
        label: String,
    },
}

/// 选中条目的二级动作（按 Tab / Ctrl+Enter 展开）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubActionItem {
    pub label: String,
    pub action: SubActionKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubActionKind {
    OpenDefault,
    RevealInExplorer(PathBuf),
    CopyPath(String),
    RunAsAdmin(PathBuf),
    TogglePinClipboard(i64),
    DeleteClipboard(i64),
    ClearUnpinnedClipboard,
    ShowPreview {
        title: String,
        text: String,
    },
    PrefillInput(String),
    DeleteCustomCommand(String),
    ConvertFile {
        source: PathBuf,
        target: ConvertTarget,
        label: String,
    },
}

/// 候选条目语义类别（用于左侧 24×24 纯矢量图标差异化绘制，零位图占用）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    App,
    File,
    Folder,
    Calc,
    Translate,
    Clipboard,
    Note,
    Command,
    Settings,
}

/// 统一呈现在灵动岛候选列表中的搜索结果
#[derive(Debug, Clone)]
pub struct SearchItem {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub tag: String,
    pub score: i32,
    pub color_rgba: Option<ColorRgba>,
    pub pinned: bool,
    pub action: ItemAction,
    pub sub_actions: Vec<SubActionItem>,
}

impl SearchItem {
    /// 推断候选条目的语义类别（驱动左侧极简矢量图标）
    pub fn kind(&self) -> ItemKind {
        match &self.action {
            ItemAction::LaunchApp(_) => ItemKind::App,
            ItemAction::OpenFile(_) => {
                if self.tag == "文件夹" {
                    ItemKind::Folder
                } else {
                    ItemKind::File
                }
            }
            ItemAction::PasteClipboardItem { .. } => ItemKind::Clipboard,
            ItemAction::AppendNote(_) | ItemAction::OpenQuickNoteFile => ItemKind::Note,
            ItemAction::TriggerOnlineTranslate { .. } | ItemAction::OcrClipboardImage { .. } => {
                ItemKind::Translate
            }
            ItemAction::OpenSettings => ItemKind::Settings,
            ItemAction::CopyText(_) => {
                if self.id.starts_with("calc:") || self.id.starts_with("ts:") {
                    ItemKind::Calc
                } else if self.id.starts_with("tr:")
                    || self.id.starts_with("dict:")
                    || self.tag.contains("词典")
                    || self.tag.contains("翻译")
                {
                    ItemKind::Translate
                } else {
                    ItemKind::Command
                }
            }
            _ => ItemKind::Command,
        }
    }

    /// 回车主键动作的 2 字主动语态动词（供渐进式键帽渲染，如 `↵ 打开` / `↵ 复制`）
    pub fn primary_verb(&self) -> &'static str {
        match &self.action {
            ItemAction::LaunchApp(_)
            | ItemAction::OpenFile(_)
            | ItemAction::OpenUrl(_)
            | ItemAction::OpenSettings
            | ItemAction::OpenUserDataDir
            | ItemAction::OpenQuickNoteFile => "打开",
            ItemAction::CopyText(_) => "复制",
            ItemAction::PasteClipboardItem { .. } => "粘贴",
            ItemAction::AppendNote(_) => "写入",
            ItemAction::RunScript { .. }
            | ItemAction::SystemCommand { .. }
            | ItemAction::TriggerRebuildIndex
            | ItemAction::ClearUnpinnedClipboard => "运行",
            ItemAction::TriggerOnlineTranslate { .. } | ItemAction::OcrClipboardImage { .. } => {
                "翻译"
            }
            ItemAction::ConvertFiles { .. } => "转换",
            ItemAction::SwitchWindow { .. } => "切换",
            ItemAction::KillProcess { .. } => "结束",
            ItemAction::StartTimer { .. } => "开始",
            ItemAction::CancelTimer(_) => "取消",
            ItemAction::SwitchMode { .. } | ItemAction::PrefillInput(_) => "选用",
            ItemAction::SaveCustomCommand(_) => "保存",
            ItemAction::DeleteCustomCommand(_) => "删除",
        }
    }

    /// 是否存在可在选中行内部展开的次级元数据
    pub fn has_expandable_subtitle(&self) -> bool {
        !self.subtitle.trim().is_empty()
    }
}

/// 尝试将输入开头识别为已注册前缀指令（例如 `"=128*4"` → `(Calc, "128*4")`，`"f 报告"` → `(Files, "报告")`）
pub fn parse_prefix(raw: &str) -> Option<(SearchMode, &str)> {
    // 仅当 `=` 或 `>` 位于输入最开头时触发对应模式，绝不误伤中间位置的比较符（如 `size:>10mb`、`a=b`）
    if let Some(rest) = raw.strip_prefix('=') {
        return Some((SearchMode::Calc, rest.trim_start()));
    }
    if let Some(rest) = raw.strip_prefix('>') {
        return Some((SearchMode::Commands, rest.trim_start()));
    }
    let lower = raw.to_ascii_lowercase();
    let prefixes: &[(&str, SearchMode)] = &[
        ("f ", SearchMode::Files),
        ("dir ", SearchMode::Dirs),
        ("calc ", SearchMode::Calc),
        ("tr ", SearchMode::Translate),
        ("fy ", SearchMode::Translate),
        ("cmd ", SearchMode::Commands),
        ("cc ", SearchMode::Clipboard),
        ("n ", SearchMode::QuickNote),
    ];
    for &(prefix, mode) in prefixes {
        if lower.starts_with(prefix) {
            return Some((mode, &raw[prefix.len()..]));
        }
    }
    None
}

/// 搜索上下文引用包（避免传递过多零散参数）
pub struct SearchContext<'a> {
    pub apps: &'a [AppEntry],
    pub scripts: &'a [ScriptEntry],
    pub custom_commands: &'a [CustomCommandConfig],
    pub default_search_url: &'a str,
    pub files: Option<&'a Arc<TieredFileSearch>>,
    pub clipboard_items: &'a [ClipRecord],
    pub recent_notes: &'a [QuickNoteEntry],
    pub recent_context: Option<&'a ContextSuggestion>,
    pub offline_dict: Option<&'a Arc<OfflineDictionary>>,
    pub online_translation: Option<(&'a str, &'a str, &'a str)>,
    pub frecency: &'a HashMap<String, i32>,
    pub rem_base_px: f32,
    pub rates: &'a RateTable,
    pub now_ts: i64,
    pub tz_offset_secs: i64,
    pub own_hwnd_raw: isize,
    /// 当前活跃倒计时快照：`(timer_id, label, remaining_secs)`
    pub active_timers: &'a [(u64, String, u64)],
    pub limit: usize,
}

/// 阶段 1 即时搜索输出（0~1ms 完成，指示是否还需异步补充全盘文件结果）
#[derive(Debug, Clone)]
pub struct FastSearchResult {
    pub items: Vec<SearchItem>,
    pub need_file_supplement: bool,
}

/// 执行完整搜索（同步封装 Stage 1 + Stage 2，供单元测试使用）
#[cfg(test)]
pub fn run_search(mode: SearchMode, query: &str, ctx: &SearchContext<'_>) -> Vec<SearchItem> {
    let fast = run_search_fast(mode, query, ctx);
    if fast.need_file_supplement {
        supplement_file_results(mode, query, ctx, fast.items, &|| false).unwrap_or_default()
    } else {
        fast.items
    }
}

/// 阶段 1：0~1ms 本地即时检索（计算器、内置指令、脚本、应用、剪贴板、离线词典）
pub fn run_search_fast(mode: SearchMode, query: &str, ctx: &SearchContext<'_>) -> FastSearchResult {
    let trimmed = query.trim();

    match mode {
        SearchMode::Calc => {
            let items = evaluate_calc_mode_items(trimmed, ctx.rem_base_px, ctx.rates)
                .into_iter()
                .enumerate()
                .map(|(idx, out)| SearchItem {
                    id: format!("calc:{idx}"),
                    title: out.formatted.clone(),
                    subtitle: out.subtitle,
                    tag: if idx == 0 { "计算" } else { "进制" }.to_string(),
                    score: 5000 - idx as i32 * 10,
                    color_rgba: None,
                    pinned: false,
                    action: ItemAction::CopyText(out.formatted),
                    sub_actions: Vec::new(),
                })
                .collect();
            return FastSearchResult {
                items,
                need_file_supplement: false,
            };
        }
        SearchMode::Commands => {
            return FastSearchResult {
                items: query_command_items(trimmed, ctx.scripts, ctx.frecency, ctx.limit),
                need_file_supplement: false,
            };
        }
        SearchMode::QuickNote => {
            return FastSearchResult {
                items: query_quick_note_items(trimmed, ctx.recent_notes, ctx.limit),
                need_file_supplement: false,
            };
        }
        SearchMode::Files | SearchMode::Dirs => {
            return FastSearchResult {
                items: Vec::new(),
                need_file_supplement: !trimmed.is_empty() && ctx.files.is_some(),
            };
        }
        SearchMode::Translate => {
            return FastSearchResult {
                items: query_translate_items(
                    trimmed,
                    ctx.offline_dict,
                    ctx.online_translation,
                    ctx.recent_context,
                    ctx.limit,
                ),
                need_file_supplement: false,
            };
        }
        SearchMode::Clipboard => {
            return FastSearchResult {
                items: query_clipboard_items(trimmed, ctx.clipboard_items, ctx.limit),
                need_file_supplement: false,
            };
        }
        SearchMode::Global => {}
    }

    // 全局空态：按「10 秒剪贴板智能建议 → 最近剪贴板 → 高频应用」呈现紧凑自解释推荐流（0 磁盘 I/O）
    if trimmed.is_empty() {
        return FastSearchResult {
            items: build_empty_global_feed(ctx),
            need_file_supplement: false,
        };
    }

    // `/` 斜杠指令下拉菜单：即时列出所有内置与自定义指令（零文件扫描阻塞）
    if trimmed.starts_with('/') {
        return FastSearchResult {
            items: query_slash_commands(trimmed, ctx),
            need_file_supplement: false,
        };
    }

    // 快捷端口查杀语法：输入 `:8080` 直接反查端口占用进程
    if let Some(port_str) = trimmed.strip_prefix(':')
        && !port_str.is_empty()
        && let Ok(port) = port_str.parse::<u16>()
        && port > 0
    {
        return FastSearchResult {
            items: build_port_lookup_items(port),
            need_file_supplement: false,
        };
    }

    let mut results: Vec<SearchItem> = Vec::new();
    let mut has_calc_hit = false;

    // 0. 时间戳快查：输入 `now` 或 10/13 位纯数字时间戳立即置顶转换结果
    let is_ts_shortcut = trimmed.eq_ignore_ascii_case("now")
        || ((trimmed.len() == 10 || trimmed.len() == 13)
            && trimmed.bytes().all(|b| b.is_ascii_digit()));
    if is_ts_shortcut {
        let ts_hits = evaluate_timestamp_query(trimmed, ctx.now_ts, ctx.tz_offset_secs);
        if !ts_hits.is_empty() {
            has_calc_hit = true;
            for (idx, (val, desc)) in ts_hits.into_iter().enumerate() {
                results.push(SearchItem {
                    id: format!("ts:{idx}"),
                    title: val.clone(),
                    subtitle: desc,
                    tag: "时间".to_string(),
                    score: 4900 - idx as i32 * 10,
                    color_rgba: None,
                    pinned: false,
                    action: ItemAction::CopyText(val),
                    sub_actions: Vec::new(),
                });
            }
        }
    }

    // 1. 数学表达式与单位/进制/汇率换算（命中即高优置顶，结构化文件查询如 `dm:2026-11-01` 跳过计算器防误触）
    let is_structured_file_q = has_structured_syntax(trimmed);
    if !is_structured_file_q
        && let Some(calc_out) = evaluate_query(trimmed, ctx.rem_base_px, ctx.rates)
    {
        has_calc_hit = true;
        results.push(SearchItem {
            id: "calc:result".to_string(),
            title: calc_out.formatted.clone(),
            subtitle: calc_out.subtitle,
            tag: "计算".to_string(),
            score: 5000,
            color_rgba: None,
            pinned: false,
            action: ItemAction::CopyText(calc_out.formatted),
            sub_actions: Vec::new(),
        });
    }

    // 2. 内置系统命令（settings / reindex / data）
    append_builtin_commands(trimmed, &mut results);

    // 3. 自定义小脚本匹配（支持 "关键字 参数" 传参）
    append_script_items(trimmed, ctx.scripts, ctx.frecency, &mut results);

    // 4. 本地应用索引（预计算小写名 + 拼音首字母零堆分配匹配 + Frecency 加权）
    let prepared_query = PreparedQuery::new(trimmed);
    for app in ctx.apps {
        if let Some(base_score) =
            fuzzy_match_precomputed(&prepared_query, &app.name_lower, &app.initials)
        {
            let bonus = ctx.frecency.get(&app.id).copied().unwrap_or(0);
            let sub_actions = match &app.launch {
                AppLaunchTarget::Path(p) => vec![
                    SubActionItem {
                        label: "打开".to_string(),
                        action: SubActionKind::OpenDefault,
                    },
                    SubActionItem {
                        label: "定位文件夹".to_string(),
                        action: SubActionKind::RevealInExplorer(p.clone()),
                    },
                    SubActionItem {
                        label: "复制路径".to_string(),
                        action: SubActionKind::CopyPath(p.display().to_string()),
                    },
                    SubActionItem {
                        label: "管理员运行".to_string(),
                        action: SubActionKind::RunAsAdmin(p.clone()),
                    },
                ],
                AppLaunchTarget::UwpAumid(_) => vec![SubActionItem {
                    label: "打开".to_string(),
                    action: SubActionKind::OpenDefault,
                }],
            };

            results.push(SearchItem {
                id: app.id.clone(),
                title: app.name.clone(),
                subtitle: app.subtitle.clone(),
                tag: "应用".to_string(),
                score: base_score + bonus + 120,
                color_rgba: None,
                pinned: false,
                action: ItemAction::LaunchApp(app.launch.clone()),
                sub_actions,
            });
        }
    }

    // 5. 离线词典低优先兜底：仅当输入为纯英文单词且本地应用/脚本均无高分匹配时追加
    let has_high_local_hit = results.iter().any(|r| r.score >= 700);
    if !has_high_local_hit
        && is_ascii_english_word(trimmed)
        && let Some(dict) = ctx.offline_dict
    {
        for entry in dict.lookup(trimmed, 2) {
            let formatted = if entry.phonetic.is_empty() {
                format!("{} — {}", entry.word, entry.meaning)
            } else {
                format!("{} {} — {}", entry.word, entry.phonetic, entry.meaning)
            };
            results.push(SearchItem {
                id: format!("dict:{}", entry.word),
                title: entry.meaning.clone(),
                subtitle: format!("{} {}", entry.word, entry.phonetic)
                    .trim()
                    .to_string(),
                tag: "词典".to_string(),
                score: 360,
                color_rgba: None,
                pinned: false,
                action: ItemAction::CopyText(formatted.clone()),
                sub_actions: vec![SubActionItem {
                    label: "展开详情".to_string(),
                    action: SubActionKind::ShowPreview {
                        title: entry.word,
                        text: formatted,
                    },
                }],
            });
        }
    }

    // 6. 网页搜索兜底（非纯数学表达式时以低优先级置于末尾，无本地命中时自动成为第 1 项）
    if !has_calc_hit && !ctx.default_search_url.trim().is_empty() {
        results.push(build_web_fallback_item(trimmed, ctx.default_search_url));
    }

    results.sort_unstable_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
    results.truncate(ctx.limit);

    // 命中纯数学/换算时不触发全盘文件扫描；结构化文件查询或 >= 2 字符/包含 '.' 时进入阶段 2
    let need_file_supplement = !has_calc_hit
        && ctx.files.is_some()
        && (is_structured_file_q || trimmed.chars().count() >= 2 || trimmed.contains('.'));

    FastSearchResult {
        items: results,
        need_file_supplement,
    }
}

/// 空输入全局推荐流（0 磁盘 I/O）：10 秒内剪贴板智能建议 → 最近 1~2 条剪贴板 → 高频应用（上限 5 条）
fn build_empty_global_feed(ctx: &SearchContext<'_>) -> Vec<SearchItem> {
    const EMPTY_FEED_CAP: usize = 5;
    let mut items = build_recent_context_items(ctx.recent_context, ctx.offline_dict);
    if items.len() >= EMPTY_FEED_CAP {
        items.truncate(EMPTY_FEED_CAP);
        return items;
    }

    // 1. 补充最近 1~2 条剪贴板历史（若与智能建议重复则跳过，保证零信息冗余）
    let clip_budget = (EMPTY_FEED_CAP - items.len()).min(2);
    if clip_budget > 0 && !ctx.clipboard_items.is_empty() {
        let recent_clips = query_clipboard_items("", ctx.clipboard_items, clip_budget);
        for clip in recent_clips {
            if !items.iter().any(|existing| existing.id == clip.id) {
                items.push(clip);
            }
            if items.len() >= EMPTY_FEED_CAP {
                return items;
            }
        }
    }

    // 2. 剩余槽位按全局 Frecency 高频排序补齐常用应用（无记录时保留初始扫描前几项）
    let app_budget = EMPTY_FEED_CAP.saturating_sub(items.len());
    if app_budget > 0 && !ctx.apps.is_empty() {
        let mut ranked_apps: Vec<(i32, usize, &AppEntry)> = ctx
            .apps
            .iter()
            .enumerate()
            .map(|(idx, app)| (ctx.frecency.get(&app.id).copied().unwrap_or(0), idx, app))
            .collect();
        ranked_apps.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

        for (bonus, _, app) in ranked_apps.into_iter().take(app_budget) {
            let sub_actions = match &app.launch {
                AppLaunchTarget::Path(p) => vec![
                    SubActionItem {
                        label: "打开".to_string(),
                        action: SubActionKind::OpenDefault,
                    },
                    SubActionItem {
                        label: "定位文件夹".to_string(),
                        action: SubActionKind::RevealInExplorer(p.clone()),
                    },
                    SubActionItem {
                        label: "复制路径".to_string(),
                        action: SubActionKind::CopyPath(p.display().to_string()),
                    },
                    SubActionItem {
                        label: "管理员运行".to_string(),
                        action: SubActionKind::RunAsAdmin(p.clone()),
                    },
                ],
                AppLaunchTarget::UwpAumid(_) => vec![SubActionItem {
                    label: "打开".to_string(),
                    action: SubActionKind::OpenDefault,
                }],
            };
            items.push(SearchItem {
                id: app.id.clone(),
                title: app.name.clone(),
                subtitle: app.subtitle.clone(),
                tag: "常用".to_string(),
                score: 400 + bonus,
                color_rgba: None,
                pinned: false,
                action: ItemAction::LaunchApp(app.launch.clone()),
                sub_actions,
            });
        }
    }

    items
}

/// 阶段 2：可随时中断的全盘文件检索补充，与阶段 1 结果合并重排
pub fn supplement_file_results(
    mode: SearchMode,
    query: &str,
    ctx: &SearchContext<'_>,
    mut base_items: Vec<SearchItem>,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<Vec<SearchItem>> {
    let trimmed = query.trim();
    if trimmed.is_empty() || is_cancelled() {
        return None;
    }

    let (filter, file_limit) = match mode {
        SearchMode::Files => (FileFilter::FilesOnly, ctx.limit),
        SearchMode::Dirs => (FileFilter::DirsOnly, ctx.limit),
        SearchMode::Global => (FileFilter::All, ctx.limit.min(24)),
        _ => return None,
    };

    let file_hits = query_file_items_cancellable(
        ctx.files,
        trimmed,
        filter,
        ctx.frecency,
        file_limit,
        ctx.now_ts,
        ctx.tz_offset_secs,
        is_cancelled,
    );
    if is_cancelled() {
        return None;
    }

    if mode == SearchMode::Global {
        // 如果全盘文件已有命中且原本没有高分本地项，合并后按综合分统一排序截断
        base_items.extend(file_hits);
        base_items
            .sort_unstable_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
        base_items.truncate(ctx.limit);
        Some(base_items)
    } else {
        Some(file_hits)
    }
}

fn is_ascii_english_word(s: &str) -> bool {
    s.len() >= 2
        && s.len() <= 32
        && s.bytes()
            .all(|b| b.is_ascii_alphabetic() || b == b'-' || b == b'_')
}

fn build_recent_context_items(
    suggestion: Option<&ContextSuggestion>,
    offline_dict: Option<&Arc<OfflineDictionary>>,
) -> Vec<SearchItem> {
    let Some(ctx) = suggestion else {
        return Vec::new();
    };
    match ctx {
        ContextSuggestion::MathResult { expr, result } => vec![SearchItem {
            id: "ctx:math".to_string(),
            title: format!("{expr} = {result}"),
            subtitle: "检测到 10 秒内复制的计算表达式 · 回车复制结果".to_string(),
            tag: "推荐".to_string(),
            score: 3000,
            color_rgba: None,
            pinned: false,
            action: ItemAction::CopyText(result.clone()),
            sub_actions: Vec::new(),
        }],
        ContextSuggestion::Url(url) => vec![SearchItem {
            id: "ctx:url".to_string(),
            title: format!("在浏览器打开：{url}"),
            subtitle: "检测到 10 秒内复制的链接 · 回车直接访问".to_string(),
            tag: "推荐".to_string(),
            score: 3000,
            color_rgba: None,
            pinned: false,
            action: ItemAction::OpenUrl(url.clone()),
            sub_actions: vec![SubActionItem {
                label: "复制链接".to_string(),
                action: SubActionKind::CopyPath(url.clone()),
            }],
        }],
        ContextSuggestion::EnglishWord(word) => {
            let mut out = Vec::new();
            if let Some(dict) = offline_dict
                && let Some(hit) = dict.lookup(word, 1).into_iter().next()
            {
                let summary = format!("{} {} — {}", hit.word, hit.phonetic, hit.meaning);
                out.push(SearchItem {
                    id: format!("ctx:dict:{}", hit.word),
                    title: hit.meaning.clone(),
                    subtitle: format!("刚复制单词 {} {}", hit.word, hit.phonetic)
                        .trim()
                        .to_string(),
                    tag: "词典".to_string(),
                    score: 3000,
                    color_rgba: None,
                    pinned: false,
                    action: ItemAction::CopyText(summary),
                    sub_actions: Vec::new(),
                });
            }
            out.push(SearchItem {
                id: format!("ctx:tr:{word}"),
                title: format!("在线翻译单词：{word}"),
                subtitle: "检测到 10 秒内复制的英文单词 · 回车发起在线翻译".to_string(),
                tag: "推荐".to_string(),
                score: 2900,
                color_rgba: None,
                pinned: false,
                action: ItemAction::TriggerOnlineTranslate { text: word.clone() },
                sub_actions: Vec::new(),
            });
            out
        }
        ContextSuggestion::RecentImage => vec![
            SearchItem {
                id: "ctx:img:translate".to_string(),
                title: "翻译刚截取的图片".to_string(),
                subtitle: "检测到 10 秒内新截图 · Windows 原生离线 OCR 识图并自动翻译".to_string(),
                tag: "识图".to_string(),
                score: 3100,
                color_rgba: None,
                pinned: false,
                action: ItemAction::OcrClipboardImage { translate: true },
                sub_actions: Vec::new(),
            },
            SearchItem {
                id: "ctx:img:ocr".to_string(),
                title: "提取刚截取图片中的文字 (OCR)".to_string(),
                subtitle: "纯离线提取截图文字并直接复制到剪贴板".to_string(),
                tag: "OCR".to_string(),
                score: 3000,
                color_rgba: None,
                pinned: false,
                action: ItemAction::OcrClipboardImage { translate: false },
                sub_actions: Vec::new(),
            },
        ],
        ContextSuggestion::RecentFiles(files) => {
            let paths: Vec<PathBuf> = files.iter().map(PathBuf::from).collect();
            suggest_conversions(&paths)
                .into_iter()
                .take(4)
                .enumerate()
                .map(|(idx, sug)| SearchItem {
                    id: format!("ctx:conv:{idx}"),
                    title: sug.title.clone(),
                    subtitle: format!("检测到 10 秒内复制的文件 · {}", sug.subtitle),
                    tag: "转换".to_string(),
                    score: 3050 - idx as i32 * 10,
                    color_rgba: None,
                    pinned: false,
                    action: ItemAction::ConvertFiles {
                        sources: sug.sources,
                        target: sug.target,
                        label: sug.title,
                    },
                    sub_actions: Vec::new(),
                })
                .collect()
        }
    }
}

fn query_clipboard_items(query: &str, items: &[ClipRecord], limit: usize) -> Vec<SearchItem> {
    let mut scored: Vec<(i32, usize, &ClipRecord)> = items
        .iter()
        .enumerate()
        .filter_map(|(idx, rec)| {
            if query.is_empty() {
                let s = if rec.pinned { 2000 } else { 1000 } - idx as i32;
                return Some((s, idx, rec));
            }
            let haystack = rec.text_content.as_deref().unwrap_or(&rec.preview_text);
            let s = fuzzy_match_score(query, &rec.preview_text)
                .or_else(|| fuzzy_match_score(query, haystack))?;
            let pin_bonus = if rec.pinned { 300 } else { 0 };
            Some((s + pin_bonus, idx, rec))
        })
        .collect();

    scored.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.truncate(limit);

    scored
        .into_iter()
        .map(|(score, _, rec)| {
            let color_rgba = rec
                .color_hex
                .as_deref()
                .and_then(parse_hex_color)
                .map(|(_, c)| c);
            let kind_tag = match rec.kind {
                ClipKind::Text => "文本",
                ClipKind::Color => "颜色",
                ClipKind::Files => "文件",
                ClipKind::Image => "图片",
            };
            let content = rec
                .text_content
                .clone()
                .unwrap_or_else(|| rec.preview_text.clone());
            let image_path = rec.image_path.as_ref().map(PathBuf::from);
            let subtitle = match rec.kind {
                ClipKind::Image => {
                    if let Some(p) = &rec.image_path {
                        format!("图片缩略图 · {p}")
                    } else {
                        "图片剪贴板记录".to_string()
                    }
                }
                ClipKind::Color => format!(
                    "颜色色值 {} · 回车自动粘贴",
                    rec.color_hex.as_deref().unwrap_or("")
                ),
                ClipKind::Files => "文件列表 · 回车复制".to_string(),
                ClipKind::Text => {
                    let chars = content.chars().count();
                    if rec.pinned {
                        format!("已置顶 · {chars} 字符 · 回车自动粘贴")
                    } else {
                        format!("{chars} 字符 · 回车自动粘贴")
                    }
                }
            };

            let mut sub_actions = vec![
                SubActionItem {
                    label: if rec.pinned {
                        "取消置顶".into()
                    } else {
                        "置顶".into()
                    },
                    action: SubActionKind::TogglePinClipboard(rec.id),
                },
                SubActionItem {
                    label: "删除条目".to_string(),
                    action: SubActionKind::DeleteClipboard(rec.id),
                },
                SubActionItem {
                    label: "清空未置顶".to_string(),
                    action: SubActionKind::ClearUnpinnedClipboard,
                },
            ];
            if rec.kind == ClipKind::Text || rec.kind == ClipKind::Color {
                sub_actions.insert(
                    0,
                    SubActionItem {
                        label: "全文预览".to_string(),
                        action: SubActionKind::ShowPreview {
                            title: "剪贴板全文预览".to_string(),
                            text: content.clone(),
                        },
                    },
                );
            }

            SearchItem {
                id: format!("clip:{}", rec.id),
                title: rec.preview_text.clone(),
                subtitle,
                tag: kind_tag.to_string(),
                score,
                color_rgba,
                pinned: rec.pinned,
                action: ItemAction::PasteClipboardItem {
                    id: rec.id,
                    kind: rec.kind,
                    content,
                    image_path,
                },
                sub_actions,
            }
        })
        .collect()
}

fn query_translate_items(
    query: &str,
    offline_dict: Option<&Arc<OfflineDictionary>>,
    online_translation: Option<(&str, &str, &str)>,
    recent_context: Option<&ContextSuggestion>,
    limit: usize,
) -> Vec<SearchItem> {
    if query.is_empty() {
        if matches!(recent_context, Some(ContextSuggestion::RecentImage)) {
            return build_recent_context_items(recent_context, offline_dict);
        }
        return vec![SearchItem {
            id: "tr:paste_img_hint".to_string(),
            title: "翻译剪贴板截图（支持 Ctrl+V 直接粘贴图片）".to_string(),
            subtitle: "截图后按 Ctrl+V 或回车即可用 Windows 原生 OCR 识图并翻译".to_string(),
            tag: "识图".to_string(),
            score: 2200,
            color_rgba: None,
            pinned: false,
            action: ItemAction::OcrClipboardImage { translate: true },
            sub_actions: vec![SubActionItem {
                label: "仅提取图中文字 (OCR)".to_string(),
                action: SubActionKind::OpenDefault,
            }],
        }];
    }

    let mut out = Vec::new();
    if let Some((src, translated, engine_label)) = online_translation
        && src == query
    {
        out.push(SearchItem {
            id: "tr:online_ready".to_string(),
            title: translated.to_string(),
            subtitle: format!("{engine_label} · 回车复制 · Tab 展开完整预览"),
            tag: "译文".to_string(),
            score: 3000,
            color_rgba: None,
            pinned: false,
            action: ItemAction::CopyText(translated.to_string()),
            sub_actions: vec![SubActionItem {
                label: "展开完整译文".to_string(),
                action: SubActionKind::ShowPreview {
                    title: format!("翻译结果：{query}"),
                    text: translated.to_string(),
                },
            }],
        });
    } else {
        out.push(SearchItem {
            id: "tr:online_trigger".to_string(),
            title: format!("在线翻译：{query}"),
            subtitle: "停顿 300ms 自动请求（免费/云端），或回车立即翻译".to_string(),
            tag: "在线".to_string(),
            score: 2000,
            color_rgba: None,
            pinned: false,
            action: ItemAction::TriggerOnlineTranslate {
                text: query.to_string(),
            },
            sub_actions: Vec::new(),
        });
    }

    if let Some(dict) = offline_dict {
        for entry in dict.lookup(query, 3) {
            let formatted = if entry.phonetic.is_empty() {
                format!("{} — {}", entry.word, entry.meaning)
            } else {
                format!("{} {} — {}", entry.word, entry.phonetic, entry.meaning)
            };
            out.push(SearchItem {
                id: format!("tr:dict:{}", entry.word),
                title: entry.meaning.clone(),
                subtitle: format!("{} {}", entry.word, entry.phonetic)
                    .trim()
                    .to_string(),
                tag: "离线".to_string(),
                score: 1500,
                color_rgba: None,
                pinned: false,
                action: ItemAction::CopyText(formatted.clone()),
                sub_actions: vec![SubActionItem {
                    label: "展开词条".to_string(),
                    action: SubActionKind::ShowPreview {
                        title: entry.word,
                        text: formatted,
                    },
                }],
            });
        }
    }

    out.truncate(limit);
    out
}

fn append_script_items(
    query: &str,
    scripts: &[ScriptEntry],
    frecency: &HashMap<String, i32>,
    out: &mut Vec<SearchItem>,
) {
    let (cmd_part, arg_part) = match query.split_once(' ') {
        Some((head, tail)) => (head.trim(), Some(tail.trim()).filter(|s| !s.is_empty())),
        None => (query, None),
    };
    let prepared_full = PreparedQuery::new(query);
    let prepared_cmd = arg_part.map(|_| PreparedQuery::new(cmd_part));

    for script in scripts {
        let match_query = if script.accepts_args
            && let Some(ref pq) = prepared_cmd
        {
            pq
        } else {
            &prepared_full
        };
        let score =
            fuzzy_match_precomputed(match_query, &script.keyword_lower, &script.keyword_initials)
                .into_iter()
                .chain(fuzzy_match_precomputed(
                    match_query,
                    &script.title_lower,
                    &script.title_initials,
                ))
                .max();

        let Some(base_score) = score else {
            continue;
        };

        let bonus = frecency.get(&script.id).copied().unwrap_or(0);
        let user_args = if script.accepts_args {
            arg_part.map(str::to_string)
        } else {
            None
        };
        let mode_label = match script.mode {
            ScriptMode::Silent => "静默执行",
            ScriptMode::Inline => "内嵌输出",
        };
        let subtitle = match (&user_args, script.require_confirm) {
            (Some(a), true) => format!("{mode_label} · 高危需确认 · 参数: {a}"),
            (Some(a), false) => format!("{mode_label} · 参数: {a}"),
            (None, true) => format!("{mode_label} · 执行前将进行二次确认"),
            (None, false) => format!("{mode_label} · {}", script.path.display()),
        };

        out.push(SearchItem {
            id: script.id.clone(),
            title: script.title.clone(),
            subtitle,
            tag: "脚本".to_string(),
            score: base_score + bonus + 140,
            color_rgba: None,
            pinned: false,
            action: ItemAction::RunScript {
                path: script.path.clone(),
                title: script.title.clone(),
                ext: script.ext.clone(),
                mode: script.mode,
                accepts_args: script.accepts_args,
                user_args,
                confirm: script.require_confirm,
            },
            sub_actions: vec![
                SubActionItem {
                    label: "定位脚本".to_string(),
                    action: SubActionKind::RevealInExplorer(script.path.clone()),
                },
                SubActionItem {
                    label: "复制路径".to_string(),
                    action: SubActionKind::CopyPath(script.path.display().to_string()),
                },
            ],
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn query_file_items_cancellable(
    files: Option<&Arc<TieredFileSearch>>,
    query: &str,
    filter: FileFilter,
    frecency: &HashMap<String, i32>,
    limit: usize,
    now_ts: i64,
    tz_offset_secs: i64,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Vec<SearchItem> {
    let Some(engine) = files else {
        return Vec::new();
    };
    engine
        .search_compiled_cancellable(query, filter, limit, now_ts, tz_offset_secs, is_cancelled)
        .into_iter()
        .enumerate()
        .map(|(rank, m)| {
            let pb = PathBuf::from(&m.full_path);
            let id = format!("file:{}", m.full_path.to_lowercase());
            let bonus = frecency.get(&id).copied().unwrap_or(0);
            let depth = m.full_path.matches('\\').count() as i32;
            let score = 460 - (rank as i32 * 10) - depth * 4 + bonus;

            let mut sub_actions = vec![
                SubActionItem {
                    label: "打开".to_string(),
                    action: SubActionKind::OpenDefault,
                },
                SubActionItem {
                    label: "定位文件夹".to_string(),
                    action: SubActionKind::RevealInExplorer(pb.clone()),
                },
                SubActionItem {
                    label: "复制路径".to_string(),
                    action: SubActionKind::CopyPath(m.full_path.clone()),
                },
            ];
            if !m.is_dir {
                for sug in suggest_conversions(std::slice::from_ref(&pb))
                    .into_iter()
                    .take(2)
                {
                    sub_actions.push(SubActionItem {
                        label: sug.target.short_label().to_string(),
                        action: SubActionKind::ConvertFile {
                            source: pb.clone(),
                            target: sug.target,
                            label: sug.title,
                        },
                    });
                }
                sub_actions.push(SubActionItem {
                    label: "管理员运行".to_string(),
                    action: SubActionKind::RunAsAdmin(pb.clone()),
                });
            }

            SearchItem {
                id,
                title: m.name,
                subtitle: m.full_path,
                tag: if m.is_dir { "文件夹" } else { "文件" }.to_string(),
                score,
                color_rgba: None,
                pinned: false,
                action: ItemAction::OpenFile(pb),
                sub_actions,
            }
        })
        .collect()
}

fn builtin_command_defs() -> [(
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    ItemAction,
); 4] {
    [
        (
            "cmd:settings",
            "ZephBar 设置",
            "偏好设置、翻译引擎、全盘服务与目录迁移 (settings)",
            "settings 设置",
            ItemAction::OpenSettings,
        ),
        (
            "cmd:reindex",
            "重建本地全盘索引",
            "后台低优先级重新扫描固定盘符 (reindex)",
            "reindex 重建索引",
            ItemAction::TriggerRebuildIndex,
        ),
        (
            "cmd:inbox",
            "打开速记本",
            "查看或编辑所有本地闪念速记条目 (默认 Inbox.txt，兼容 .md)",
            "inbox note 速记 闪念",
            ItemAction::OpenQuickNoteFile,
        ),
        (
            "cmd:datadir",
            "打开配置与脚本目录",
            "在资源管理器中查看 config.toml 与 scripts/ (config)",
            "config datadir 配置目录",
            ItemAction::OpenUserDataDir,
        ),
    ]
}

fn append_builtin_commands(query: &str, out: &mut Vec<SearchItem>) {
    for (id, title, subtitle, keywords, action) in builtin_command_defs() {
        if let Some(s) =
            fuzzy_match_score(query, keywords).or_else(|| fuzzy_match_score(query, title))
            && s >= 450
        {
            out.push(SearchItem {
                id: id.to_string(),
                title: title.to_string(),
                subtitle: subtitle.to_string(),
                tag: "指令".to_string(),
                score: s + 80,
                color_rgba: None,
                pinned: false,
                action,
                sub_actions: Vec::new(),
            });
        }
    }
}

fn query_command_items(
    query: &str,
    scripts: &[ScriptEntry],
    frecency: &HashMap<String, i32>,
    limit: usize,
) -> Vec<SearchItem> {
    let mut out = Vec::new();
    if query.is_empty() {
        for (idx, (id, title, subtitle, _, action)) in
            builtin_command_defs().into_iter().enumerate()
        {
            out.push(SearchItem {
                id: id.to_string(),
                title: title.to_string(),
                subtitle: subtitle.to_string(),
                tag: "指令".to_string(),
                score: 2000 - idx as i32 * 10,
                color_rgba: None,
                pinned: false,
                action,
                sub_actions: Vec::new(),
            });
        }
        for (idx, script) in scripts.iter().enumerate() {
            let bonus = frecency.get(&script.id).copied().unwrap_or(0);
            let mode_label = match script.mode {
                ScriptMode::Silent => "静默执行",
                ScriptMode::Inline => "内嵌输出",
            };
            out.push(SearchItem {
                id: script.id.clone(),
                title: script.title.clone(),
                subtitle: format!("{mode_label} · {}", script.path.display()),
                tag: "脚本".to_string(),
                score: 1500 + bonus - idx as i32 * 5,
                color_rgba: None,
                pinned: false,
                action: ItemAction::RunScript {
                    path: script.path.clone(),
                    title: script.title.clone(),
                    ext: script.ext.clone(),
                    mode: script.mode,
                    accepts_args: script.accepts_args,
                    user_args: None,
                    confirm: script.require_confirm,
                },
                sub_actions: vec![
                    SubActionItem {
                        label: "定位脚本".to_string(),
                        action: SubActionKind::RevealInExplorer(script.path.clone()),
                    },
                    SubActionItem {
                        label: "复制路径".to_string(),
                        action: SubActionKind::CopyPath(script.path.display().to_string()),
                    },
                ],
            });
        }
    } else {
        append_builtin_commands(query, &mut out);
        append_script_items(query, scripts, frecency, &mut out);
    }

    out.sort_unstable_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
    out.truncate(limit);
    out
}

fn query_quick_note_items(
    query: &str,
    recent_notes: &[QuickNoteEntry],
    limit: usize,
) -> Vec<SearchItem> {
    let mut out = Vec::new();
    if !query.is_empty() {
        out.push(SearchItem {
            id: "quick_note:save".to_string(),
            title: format!("保存速记：{query}"),
            subtitle: "回车附带时间戳追加写入本地速记本".to_string(),
            tag: "速记".to_string(),
            score: 3000,
            color_rgba: None,
            pinned: false,
            action: ItemAction::AppendNote(query.to_string()),
            sub_actions: Vec::new(),
        });
    }

    let max_recent = if query.is_empty() { 4 } else { 3 };
    for (idx, note) in recent_notes.iter().take(max_recent).enumerate() {
        let subtitle = if note.timestamp.is_empty() {
            "最近记录 · 回车复制".to_string()
        } else {
            format!("{} · 回车复制", note.timestamp)
        };
        out.push(SearchItem {
            id: format!("quick_note:recent:{idx}"),
            title: note.body.clone(),
            subtitle,
            tag: "记录".to_string(),
            score: 2000 - idx as i32 * 10,
            color_rgba: None,
            pinned: false,
            action: ItemAction::CopyText(note.body.clone()),
            sub_actions: vec![SubActionItem {
                label: "全文预览".to_string(),
                action: SubActionKind::ShowPreview {
                    title: "速记详情".to_string(),
                    text: note.body.clone(),
                },
            }],
        });
    }

    if query.is_empty() {
        out.push(SearchItem {
            id: "quick_note:open_file".to_string(),
            title: "打开速记本".to_string(),
            subtitle: "使用系统默认编辑器查看全部闪念速记（默认 Inbox.txt）".to_string(),
            tag: "文件".to_string(),
            score: 1000,
            color_rgba: None,
            pinned: false,
            action: ItemAction::OpenQuickNoteFile,
            sub_actions: Vec::new(),
        });
    }

    out.truncate(limit);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_ctx<'a>(
        apps: &'a [AppEntry],
        rates: &'a RateTable,
        frecency: &'a HashMap<String, i32>,
    ) -> SearchContext<'a> {
        SearchContext {
            apps,
            scripts: &[],
            custom_commands: &[],
            default_search_url: "https://www.bing.com/search?q={q}",
            files: None,
            clipboard_items: &[],
            recent_notes: &[],
            recent_context: None,
            offline_dict: None,
            online_translation: None,
            frecency,
            rem_base_px: 16.0,
            rates,
            now_ts: 1_733_212_800,
            tz_offset_secs: 28_800,
            own_hwnd_raw: 0,
            active_timers: &[],
            limit: 8,
        }
    }

    #[test]
    fn parse_prefix_should_detect_registered_modes() {
        assert_eq!(parse_prefix("f 报告"), Some((SearchMode::Files, "报告")));
        assert_eq!(parse_prefix("dir 项目"), Some((SearchMode::Dirs, "项目")));
        assert_eq!(
            parse_prefix("n 三点开会"),
            Some((SearchMode::QuickNote, "三点开会"))
        );
        assert_eq!(parse_prefix("cc #ff"), Some((SearchMode::Clipboard, "#ff")));
        assert_eq!(parse_prefix("hello"), None);
    }

    #[test]
    fn calc_should_rank_top_and_frecency_should_reorder_apps() {
        let apps = vec![
            AppEntry::new(
                "app:wxdevtools".into(),
                "微信开发者工具".into(),
                "dev".into(),
                AppLaunchTarget::UwpAumid("dev".into()),
            ),
            AppEntry::new(
                "app:wechat".into(),
                "微信".into(),
                "wx".into(),
                AppLaunchTarget::UwpAumid("wx".into()),
            ),
        ];
        let rates = RateTable::default();
        let empty_frec = HashMap::new();

        // 计算表达式必置顶
        let calc_ctx = base_ctx(&apps, &rates, &empty_frec);
        let calc_hits = run_search(SearchMode::Global, "12 + 30", &calc_ctx);
        assert_eq!(calc_hits[0].tag, "计算");
        assert_eq!(calc_hits[0].title, "42");

        // Frecency 加权提升“微信开发者工具”排序
        let mut frec = HashMap::new();
        frec.insert("app:wxdevtools".to_string(), 400);
        let frec_ctx = base_ctx(&apps, &rates, &frec);
        let hits = run_search(SearchMode::Global, "wx", &frec_ctx);
        assert_eq!(hits[0].id, "app:wxdevtools");
    }

    #[test]
    fn clipboard_mode_and_context_suggestions_should_work() {
        let rates = RateTable::default();
        let empty_frec = HashMap::new();
        let clips = vec![
            ClipRecord {
                id: 1,
                kind: ClipKind::Color,
                text_content: Some("#3B82F6".into()),
                preview_text: "#3B82F6".into(),
                image_path: None,
                color_hex: Some("#3B82F6".into()),
                pinned: false,
            },
            ClipRecord {
                id: 2,
                kind: ClipKind::Text,
                text_content: Some("pinned-note".into()),
                preview_text: "pinned-note".into(),
                image_path: None,
                color_hex: None,
                pinned: true,
            },
        ];
        let mut ctx = base_ctx(&[], &rates, &empty_frec);
        ctx.clipboard_items = &clips;
        let res = run_search(SearchMode::Clipboard, "", &ctx);
        assert_eq!(res.len(), 2);
        assert_eq!(res[0].id, "clip:2");
        assert!(res[0].pinned);
        assert!(res[1].color_rgba.is_some());

        let math_ctx = ContextSuggestion::MathResult {
            expr: "19 * 4".into(),
            result: "76".into(),
        };
        ctx.recent_context = Some(&math_ctx);
        let empty_global = run_search(SearchMode::Global, "", &ctx);
        assert_eq!(empty_global[0].tag, "推荐");
        assert_eq!(empty_global[0].title, "19 * 4 = 76");
    }

    #[test]
    fn scripts_and_translate_mode_should_route_correctly() {
        let rates = RateTable::default();
        let empty_frec = HashMap::new();
        let scripts = vec![ScriptEntry::new(
            "script:flush".into(),
            "flushdns".into(),
            "刷新 DNS 缓存".into(),
            PathBuf::from(r"C:\scripts\flush.bat"),
            "bat".into(),
            ScriptMode::Inline,
            true,
            true,
        )];
        let mut ctx = base_ctx(&[], &rates, &empty_frec);
        ctx.scripts = &scripts;

        let hits = run_search(SearchMode::Global, "flushdns --all", &ctx);
        assert_eq!(hits[0].tag, "脚本");
        match &hits[0].action {
            ItemAction::RunScript {
                user_args, confirm, ..
            } => {
                assert_eq!(user_args.as_deref(), Some("--all"));
                assert!(*confirm);
            }
            _ => panic!("expected RunScript"),
        }

        ctx.online_translation = Some(("hello world", "你好，世界", "免费翻译 · Edge"));
        let tr = run_search(SearchMode::Translate, "hello world", &ctx);
        assert_eq!(tr[0].tag, "译文");
        assert_eq!(tr[0].title, "你好，世界");
        assert!(tr[0].subtitle.contains("免费翻译 · Edge"));

        // 独立「指令」模式空态自动列出内置指令与自定义脚本
        let cmd_empty = run_search(SearchMode::Commands, "", &ctx);
        assert!(cmd_empty.iter().any(|i| i.id == "cmd:settings"));
        assert!(cmd_empty.iter().any(|i| i.id == "script:flush"));

        // 独立「计算」模式支持 1+1= 与多进制输出
        let calc_res = run_search(SearchMode::Calc, "1+1=", &ctx);
        assert_eq!(calc_res[0].title, "2");
        assert!(calc_res.iter().any(|i| i.title == "0x2"));

        // 独立「速记」模式空态展示最近记录与打开 Inbox.md 入口
        let notes = vec![QuickNoteEntry {
            timestamp: "2026-12-02 23:00:00".into(),
            body: "检查发版日志".into(),
        }];
        ctx.recent_notes = &notes;
        let qn_empty = run_search(SearchMode::QuickNote, "", &ctx);
        assert_eq!(qn_empty[0].title, "检查发版日志");
        assert!(
            qn_empty
                .iter()
                .any(|i| matches!(i.action, ItemAction::OpenQuickNoteFile))
        );
    }

    #[test]
    fn empty_global_query_should_surface_self_explanatory_feed() {
        let rates = RateTable::default();
        let apps = vec![
            AppEntry::new(
                "app:notepad".into(),
                "记事本".into(),
                "系统工具".into(),
                AppLaunchTarget::Path(PathBuf::from(r"C:\Windows\notepad.exe")),
            ),
            AppEntry::new(
                "app:vscode".into(),
                "Visual Studio Code".into(),
                "编辑器".into(),
                AppLaunchTarget::Path(PathBuf::from(r"C:\Code.exe")),
            ),
        ];
        let mut frec = HashMap::new();
        frec.insert("app:vscode".into(), 600);

        let clips = vec![ClipRecord {
            id: 1,
            kind: ClipKind::Color,
            text_content: Some("#1A6CF5".into()),
            preview_text: "#1A6CF5".into(),
            image_path: None,
            color_hex: Some("#1A6CF5".into()),
            pinned: false,
        }];
        let suggestion = ContextSuggestion::MathResult {
            expr: "12 * 8".into(),
            result: "96".into(),
        };

        let mut ctx = base_ctx(&apps, &rates, &frec);
        ctx.clipboard_items = &clips;
        ctx.recent_context = Some(&suggestion);

        let feed = run_search(SearchMode::Global, "", &ctx);
        assert!(!feed.is_empty() && feed.len() <= 5);
        // 第 1 条为 10 秒内剪贴板智能建议，随后是最近剪贴板色块，再是高频应用（VS Code 排在记事本之前）
        assert_eq!(feed[0].id, "ctx:math");
        assert_eq!(feed[1].id, "clip:1");
        assert_eq!(feed[2].id, "app:vscode");
        assert_eq!(feed[3].id, "app:notepad");
    }
}
