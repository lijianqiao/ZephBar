//! 搜索路由器、前缀胶囊解析、结果模型与 Frecency 综合排序
//!
//! 实现流程：
//! 1. 解析输入框前缀触发词（`f `、`dir `、`tr `、`fy `、`cc `、`n `），转为独立 `SearchMode` 胶囊；
//! 2. 根据当前模式并发/按需调度计算器、应用索引、三层全盘文件引擎、闪念快捕及内置指令；
//! 3. 结合 `fuzzy_match_score` 与 SQLite Frecency 记忆进行综合排序并产出统一 `SearchItem` 列表。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use crate::core::apps::{AppEntry, AppLaunchTarget};
use crate::core::calc::{RateTable, evaluate_query};
use crate::core::files::{FileFilter, TieredFileSearch};
use crate::core::fuzzy::fuzzy_match_score;

/// 搜索模式（对应输入框左侧前缀胶囊）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchMode {
    Global,
    Files,
    Dirs,
    Translate,
    Clipboard,
    QuickNote,
}

impl SearchMode {
    pub const fn badge_label(self) -> Option<&'static str> {
        match self {
            Self::Global => None,
            Self::Files => Some("文件"),
            Self::Dirs => Some("文件夹"),
            Self::Translate => Some("翻译"),
            Self::Clipboard => Some("剪贴板"),
            Self::QuickNote => Some("闪念"),
        }
    }
}

/// 候选条目的主键动作
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemAction {
    LaunchApp(AppLaunchTarget),
    OpenFile(PathBuf),
    CopyText(String),
    AppendNote(String),
    OpenSettings,
    TriggerRebuildIndex,
    OpenUserDataDir,
    None,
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
}

/// 统一呈现在灵动岛候选列表中的搜索结果
#[derive(Debug, Clone)]
pub struct SearchItem {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub tag: String,
    pub score: i32,
    pub action: ItemAction,
    pub sub_actions: Vec<SubActionItem>,
}

/// 尝试将输入开头识别为已注册前缀指令（例如 `"f 报告"` → `(Files, "报告")`）
pub fn parse_prefix(raw: &str) -> Option<(SearchMode, &str)> {
    let lower = raw.to_ascii_lowercase();
    let prefixes: &[(&str, SearchMode)] = &[
        ("f ", SearchMode::Files),
        ("dir ", SearchMode::Dirs),
        ("tr ", SearchMode::Translate),
        ("fy ", SearchMode::Translate),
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
    pub files: Option<&'a Arc<TieredFileSearch>>,
    pub frecency: &'a HashMap<String, i32>,
    pub rem_base_px: f32,
    pub rates: &'a RateTable,
    pub limit: usize,
}

/// 执行一轮搜索（供 Search Worker 或单元测试调用）
pub fn run_search(mode: SearchMode, query: &str, ctx: &SearchContext<'_>) -> Vec<SearchItem> {
    let apps = ctx.apps;
    let files = ctx.files;
    let frecency = ctx.frecency;
    let rem_base_px = ctx.rem_base_px;
    let rates = ctx.rates;
    let limit = ctx.limit;
    let trimmed = query.trim();

    match mode {
        SearchMode::QuickNote => {
            let note_title = if trimmed.is_empty() {
                "输入闪念内容后回车，自动追加至 Inbox.md".to_string()
            } else {
                format!("记录闪念：{trimmed}")
            };
            return vec![SearchItem {
                id: "quick_note".to_string(),
                title: note_title,
                subtitle: "回车带时间戳追加写入本地 Markdown 笔记".to_string(),
                tag: "闪念".to_string(),
                score: 2000,
                action: if trimmed.is_empty() {
                    ItemAction::None
                } else {
                    ItemAction::AppendNote(trimmed.to_string())
                },
                sub_actions: Vec::new(),
            }];
        }
        SearchMode::Files | SearchMode::Dirs => {
            if trimmed.is_empty() {
                return Vec::new();
            }
            let filter = if mode == SearchMode::Files {
                FileFilter::FilesOnly
            } else {
                FileFilter::DirsOnly
            };
            return query_file_items(files, trimmed, filter, frecency, limit);
        }
        SearchMode::Translate => {
            // Phase 3 接入离线/在线双模翻译；Phase 2 先占位提示
            if trimmed.is_empty() {
                return Vec::new();
            }
            return vec![SearchItem {
                id: "tr:pending".to_string(),
                title: trimmed.to_string(),
                subtitle: "翻译引擎将在下一阶段接入".to_string(),
                tag: "翻译".to_string(),
                score: 900,
                action: ItemAction::CopyText(trimmed.to_string()),
                sub_actions: Vec::new(),
            }];
        }
        SearchMode::Clipboard => {
            return Vec::new();
        }
        SearchMode::Global => {}
    }

    if trimmed.is_empty() {
        return Vec::new();
    }

    let mut results: Vec<SearchItem> = Vec::new();

    // 1. 数学表达式与单位/进制/汇率换算（命中即高优置顶）
    if let Some(calc_out) = evaluate_query(trimmed, rem_base_px, rates) {
        results.push(SearchItem {
            id: "calc:result".to_string(),
            title: calc_out.formatted.clone(),
            subtitle: calc_out.subtitle,
            tag: "计算".to_string(),
            score: 5000,
            action: ItemAction::CopyText(calc_out.formatted),
            sub_actions: Vec::new(),
        });
    }

    // 2. 内置系统命令（settings / reindex / data）
    append_builtin_commands(trimmed, &mut results);

    // 3. 本地应用索引（拼音首字母 + 模糊匹配 + Frecency 加权）
    for app in apps {
        if let Some(base_score) = fuzzy_match_score(trimmed, &app.name) {
            let bonus = frecency.get(&app.id).copied().unwrap_or(0);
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
                action: ItemAction::LaunchApp(app.launch.clone()),
                sub_actions,
            });
        }
    }

    // 4. 全盘文件秒搜补充（当输入至少 2 个字符或包含扩展名点号时，避免单字母噪点过多）
    if trimmed.chars().count() >= 2 || trimmed.contains('.') {
        let file_hits = query_file_items(files, trimmed, FileFilter::All, frecency, 8);
        results.extend(file_hits);
    }

    results.sort_unstable_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
    results.truncate(limit);
    results
}

fn query_file_items(
    files: Option<&Arc<TieredFileSearch>>,
    query: &str,
    filter: FileFilter,
    frecency: &HashMap<String, i32>,
    limit: usize,
) -> Vec<SearchItem> {
    let Some(engine) = files else {
        return Vec::new();
    };
    engine
        .search(query, filter, limit)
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
                action: ItemAction::OpenFile(pb),
                sub_actions,
            }
        })
        .collect()
}

fn append_builtin_commands(query: &str, out: &mut Vec<SearchItem>) {
    let builtins = [
        (
            "cmd:settings",
            "ZephBar 设置",
            "打开偏好设置与全盘索引管理 (settings)",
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
            "cmd:datadir",
            "打开配置与脚本目录",
            "在资源管理器中查看 config.toml 与 scripts/ (config)",
            "config datadir 配置目录",
            ItemAction::OpenUserDataDir,
        ),
    ];

    for (id, title, subtitle, keywords, action) in builtins {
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
                action,
                sub_actions: Vec::new(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_prefix_should_detect_registered_modes() {
        assert_eq!(parse_prefix("f 报告"), Some((SearchMode::Files, "报告")));
        assert_eq!(parse_prefix("dir 项目"), Some((SearchMode::Dirs, "项目")));
        assert_eq!(
            parse_prefix("n 三点开会"),
            Some((SearchMode::QuickNote, "三点开会"))
        );
        assert_eq!(parse_prefix("hello"), None);
    }

    #[test]
    fn calc_should_rank_top_and_frecency_should_reorder_apps() {
        let apps = vec![
            AppEntry {
                id: "app:wxdevtools".into(),
                name: "微信开发者工具".into(),
                launch: AppLaunchTarget::UwpAumid("dev".into()),
                subtitle: "dev".into(),
            },
            AppEntry {
                id: "app:wechat".into(),
                name: "微信".into(),
                launch: AppLaunchTarget::UwpAumid("wx".into()),
                subtitle: "wx".into(),
            },
        ];
        let rates = RateTable::default();

        // 计算表达式必置顶
        let calc_ctx = SearchContext {
            apps: &apps,
            files: None,
            frecency: &HashMap::new(),
            rem_base_px: 16.0,
            rates: &rates,
            limit: 8,
        };
        let calc_hits = run_search(SearchMode::Global, "12 + 30", &calc_ctx);
        assert_eq!(calc_hits[0].tag, "计算");
        assert_eq!(calc_hits[0].title, "42");

        // Frecency 加权提升“微信开发者工具”或“微信”排序
        let mut frec = HashMap::new();
        frec.insert("app:wxdevtools".to_string(), 400);
        let frec_ctx = SearchContext {
            apps: &apps,
            files: None,
            frecency: &frec,
            rem_base_px: 16.0,
            rates: &rates,
            limit: 8,
        };
        let hits = run_search(SearchMode::Global, "wx", &frec_ctx);
        assert_eq!(hits[0].id, "app:wxdevtools");
    }
}
