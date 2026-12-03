//! `/` 斜杠指令下拉菜单、用户自定义快捷指令解析与网页搜索 URL 构建（Pure Safe Rust）
//!
//! 实现流程：
//! 1. 识别以 `/` 开头的查询输入，区分为「浏览/过滤指令列表（无空格）」与「带参执行指令（含空格）」两类场景；
//! 2. 聚合内置模式指令、内置管理指令、常用网页搜索别名、用户自定义指令（`config.custom_commands`）与自定义脚本，
//!    每条候选附带清晰的 `/指令名`、中文名称与用途说明，支持英文/中文/拼音首字母模糊过滤；
//! 3. 支持 `/add <指令名> [名称] <网址或路径>` 快捷创建自定义指令与 `/del <指令名>` 删除；
//!    当网址模板包含 `{q}` 时，空参自动回退根域名打开首页，带参则执行标准百分号 URL 编码后直达搜索页。

use std::collections::HashMap;
use std::path::PathBuf;

use crate::core::fuzzy::fuzzy_match_score;
use crate::core::router::{ItemAction, SearchItem, SearchMode, SubActionItem, SubActionKind};
use crate::core::scripts::{ScriptEntry, ScriptMode};
use crate::storage::config::CustomCommandConfig;

/// 对查询词执行 RFC 3986 兼容的 UTF-8 百分号编码（用于拼接网页搜索 URL）
pub fn percent_encode_url_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else if *b == b' ' {
            out.push('+');
        } else {
            out.push('%');
            out.push(hex_digit(b >> 4));
            out.push(hex_digit(b & 0x0F));
        }
    }
    out
}

const fn hex_digit(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        _ => (b'A' + (nibble - 10)) as char,
    }
}

/// 从 URL 模板提取根域名首页（例如 `https://www.bing.com/search?q={q}` → `https://www.bing.com`）
pub fn extract_url_origin(url: &str) -> String {
    let trimmed = url.trim();
    let Some(scheme_end) = trimmed.find("://") else {
        return trimmed.to_string();
    };
    let host_start = scheme_end + 3;
    match trimmed[host_start..].find(['/', '?', '#']) {
        Some(rel_end) => trimmed[..host_start + rel_end].to_string(),
        None => trimmed.to_string(),
    }
}

/// 将目标模板与可选查询词组装为最终动作（支持 `{q}` 网页搜索、空参首页回退或本地路径打开）
pub fn build_target_action(target: &str, query: Option<&str>) -> ItemAction {
    let trimmed = target.trim();
    let is_http = trimmed
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        || trimmed
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("http://"));

    if is_http {
        if trimmed.contains("{q}") {
            let arg = query.map(str::trim).unwrap_or("");
            if arg.is_empty() {
                ItemAction::OpenUrl(extract_url_origin(trimmed))
            } else {
                let encoded = percent_encode_url_query(arg);
                ItemAction::OpenUrl(trimmed.replace("{q}", &encoded))
            }
        } else {
            ItemAction::OpenUrl(trimmed.to_string())
        }
    } else {
        ItemAction::OpenFile(PathBuf::from(trimmed))
    }
}

/// 生成全局搜索底部的「浏览器搜索兜底」候选条目
pub fn build_web_fallback_item(query: &str, default_search_url: &str) -> SearchItem {
    let trimmed = query.trim();
    let engine_name = detect_engine_name(default_search_url);
    SearchItem {
        id: format!("web:fallback:{trimmed}"),
        title: format!("用 {engine_name} 搜索「{trimmed}」"),
        subtitle: "回车在默认浏览器打开网页搜索结果".to_string(),
        tag: "网页".to_string(),
        score: 20,
        color_rgba: None,
        pinned: false,
        action: build_target_action(default_search_url, Some(trimmed)),
        sub_actions: Vec::new(),
    }
}

fn detect_engine_name(url: &str) -> &'static str {
    let lower = url.to_ascii_lowercase();
    if lower.contains("google.com") {
        "Google"
    } else if lower.contains("baidu.com") {
        "百度"
    } else if lower.contains("bing.com") {
        "必应"
    } else {
        "浏览器"
    }
}

/// 解析 `/add` 参数，兼容两种极简写法：
/// - 3 段：`/add bing 必应搜索 https://www.bing.com/search?q={q}`
/// - 2 段：`/add bing https://www.bing.com/search?q={q}`（自动提取域名或文件名作为名称）
pub fn parse_add_custom_command(raw_args: &str) -> Result<CustomCommandConfig, &'static str> {
    let trimmed = raw_args.trim();
    if trimmed.is_empty() {
        return Err("格式：/add 指令名 [显示名称] 网址或本地路径");
    }

    let mut parts = trimmed.splitn(3, char::is_whitespace);
    let raw_trigger = parts.next().unwrap_or("").trim();
    let trigger = raw_trigger.trim_start_matches('/').to_ascii_lowercase();
    if trigger.is_empty()
        || trigger.len() > 24
        || !trigger
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("指令名仅支持 1~24 位字母、数字、- 或 _");
    }

    let second = parts.next().map(str::trim).unwrap_or("");
    let third = parts.next().map(str::trim).unwrap_or("");
    if second.is_empty() {
        return Err("请补充目标网址或本地路径，如 /add bing https://www.bing.com");
    }

    let (title, raw_target) = if third.is_empty() {
        let normalized_target = normalize_target(second);
        let auto_title = infer_title_from_target(&normalized_target, &trigger);
        (auto_title, normalized_target)
    } else {
        let normalized_target = normalize_target(third);
        (second.to_string(), normalized_target)
    };

    if raw_target.is_empty() {
        return Err("目标地址不能为空");
    }

    Ok(CustomCommandConfig {
        trigger,
        title,
        target: raw_target,
    })
}

fn normalize_target(raw: &str) -> String {
    let t = raw.trim().trim_matches('"');
    if t.starts_with("https://") || t.starts_with("http://") {
        return t.to_string();
    }
    // 允许用户省略 https:// 直接写 www.bing.com 或 bing.com/search?q={q}
    if !t.contains('\\')
        && !t.contains(':')
        && t.contains('.')
        && !t.starts_with('.')
        && !t.contains(' ')
    {
        return format!("https://{t}");
    }
    t.to_string()
}

fn infer_title_from_target(target: &str, fallback: &str) -> String {
    if let Some(rest) = target
        .strip_prefix("https://")
        .or_else(|| target.strip_prefix("http://"))
    {
        let host = rest.split(['/', '?', '#']).next().unwrap_or(fallback);
        let clean = host.strip_prefix("www.").unwrap_or(host);
        if !clean.is_empty() {
            return clean.to_string();
        }
    }
    PathBuf::from(target)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| fallback.to_string())
}

struct BuiltinSlashSpec {
    trigger: &'static str,
    title: &'static str,
    description: &'static str,
    keywords: &'static str,
    tag: &'static str,
    kind: BuiltinSlashKind,
}

#[derive(Clone, Copy)]
enum BuiltinSlashKind {
    Mode(SearchMode),
    WebSearch {
        url_template: &'static str,
        engine_name: &'static str,
    },
    Direct(DirectBuiltin),
    AddCustom,
    DelCustom,
}

#[derive(Clone, Copy)]
enum DirectBuiltin {
    Settings,
    Reindex,
    Inbox,
    DataDir,
    ClearClipboard,
}

const BUILTIN_SLASH_COMMANDS: &[BuiltinSlashSpec] = &[
    BuiltinSlashSpec {
        trigger: "f",
        title: "精准搜索文件",
        description: "仅匹配全盘文件，支持扩展名与路径片段",
        keywords: "f file wenjian 文件 搜文件",
        tag: "模式",
        kind: BuiltinSlashKind::Mode(SearchMode::Files),
    },
    BuiltinSlashSpec {
        trigger: "dir",
        title: "精准搜索文件夹",
        description: "仅匹配全盘目录，回车直接在资源管理器打开",
        keywords: "dir folder mulu 文件夹 目录",
        tag: "模式",
        kind: BuiltinSlashKind::Mode(SearchMode::Dirs),
    },
    BuiltinSlashSpec {
        trigger: "tr",
        title: "中英互译与截图翻译",
        description: "切入翻译模式，支持文本互译与粘贴截图识图翻译",
        keywords: "tr fy translate fanyi 翻译 词典",
        tag: "模式",
        kind: BuiltinSlashKind::Mode(SearchMode::Translate),
    },
    BuiltinSlashSpec {
        trigger: "cc",
        title: "剪贴板历史流",
        description: "检索复制过的文本、颜色色块与图片，支持置顶防误删",
        keywords: "cc clip clipboard jiantieban 剪贴板",
        tag: "模式",
        kind: BuiltinSlashKind::Mode(SearchMode::Clipboard),
    },
    BuiltinSlashSpec {
        trigger: "n",
        title: "闪念速记",
        description: "附带时间戳追加写入 Inbox.txt，无需打开编辑器",
        keywords: "n note suji shannian 速记 闪念 笔记",
        tag: "模式",
        kind: BuiltinSlashKind::Mode(SearchMode::QuickNote),
    },
    BuiltinSlashSpec {
        trigger: "calc",
        title: "科学计算与进制换算",
        description: "四则/三角函数、单位与汇率换算、HEX/BIN/OCT 展开",
        keywords: "calc math jisuan 计算 换算 进制",
        tag: "模式",
        kind: BuiltinSlashKind::Mode(SearchMode::Calc),
    },
    BuiltinSlashSpec {
        trigger: "add",
        title: "新增自定义 / 快捷指令",
        description: "用法：/add 指令名 [显示名称] 网址或本地路径（支持 {q} 搜索）",
        keywords: "add custom zidingyi 新增 添加 自定义 指令",
        tag: "管理",
        kind: BuiltinSlashKind::AddCustom,
    },
    BuiltinSlashSpec {
        trigger: "del",
        title: "删除自定义 / 指令",
        description: "用法：/del 指令名（也可在配置页「快捷键与指令」中一键删除）",
        keywords: "del delete remove shanchu 删除 移除 自定义",
        tag: "管理",
        kind: BuiltinSlashKind::DelCustom,
    },
    BuiltinSlashSpec {
        trigger: "bing",
        title: "必应搜索",
        description: "回车直达必应首页，输入 /bing 关键词 直接网页搜索",
        keywords: "bing biying 必应 搜索 网页",
        tag: "网页",
        kind: BuiltinSlashKind::WebSearch {
            url_template: "https://www.bing.com/search?q={q}",
            engine_name: "必应",
        },
    },
    BuiltinSlashSpec {
        trigger: "g",
        title: "Google 搜索",
        description: "回车直达 Google 首页，输入 /g 关键词 直接搜索",
        keywords: "g google guge 谷歌 搜索 网页",
        tag: "网页",
        kind: BuiltinSlashKind::WebSearch {
            url_template: "https://www.google.com/search?q={q}",
            engine_name: "Google",
        },
    },
    BuiltinSlashSpec {
        trigger: "bd",
        title: "百度搜索",
        description: "回车直达百度首页，输入 /bd 关键词 直接搜索",
        keywords: "bd baidu 百度 搜索 网页",
        tag: "网页",
        kind: BuiltinSlashKind::WebSearch {
            url_template: "https://www.baidu.com/s?wd={q}",
            engine_name: "百度",
        },
    },
    BuiltinSlashSpec {
        trigger: "gh",
        title: "GitHub 搜索",
        description: "回车直达 GitHub 首页，输入 /gh 仓库名 检索开源项目",
        keywords: "gh github 开源 代码 仓库",
        tag: "网页",
        kind: BuiltinSlashKind::WebSearch {
            url_template: "https://github.com/search?q={q}",
            engine_name: "GitHub",
        },
    },
    BuiltinSlashSpec {
        trigger: "bili",
        title: "哔哩哔哩搜索",
        description: "回车直达 B 站首页，输入 /bili 关键词 搜索视频",
        keywords: "bili bilibili bzhan b站 哔哩哔哩 视频",
        tag: "网页",
        kind: BuiltinSlashKind::WebSearch {
            url_template: "https://search.bilibili.com/all?keyword={q}",
            engine_name: "哔哩哔哩",
        },
    },
    BuiltinSlashSpec {
        trigger: "settings",
        title: "打开 ZephBar 配置中心",
        description: "快捷键录制、全屏免打扰、翻译引擎与自定义指令管理",
        keywords: "settings config peizhi shezhi 设置 配置",
        tag: "系统",
        kind: BuiltinSlashKind::Direct(DirectBuiltin::Settings),
    },
    BuiltinSlashSpec {
        trigger: "reindex",
        title: "重建本地全盘索引",
        description: "后台低优先级重新扫描固定盘符并刷新本地索引",
        keywords: "reindex suoyin 重建 索引",
        tag: "系统",
        kind: BuiltinSlashKind::Direct(DirectBuiltin::Reindex),
    },
    BuiltinSlashSpec {
        trigger: "inbox",
        title: "打开速记本文件",
        description: "使用系统默认编辑器打开本地速记文件（默认 Inbox.txt）",
        keywords: "inbox note suji 速记本 笔记",
        tag: "系统",
        kind: BuiltinSlashKind::Direct(DirectBuiltin::Inbox),
    },
    BuiltinSlashSpec {
        trigger: "datadir",
        title: "打开配置与脚本目录",
        description: "在资源管理器中查看 config.toml 与 scripts/ 目录",
        keywords: "datadir scripts config 目录 脚本",
        tag: "系统",
        kind: BuiltinSlashKind::Direct(DirectBuiltin::DataDir),
    },
    BuiltinSlashSpec {
        trigger: "clear",
        title: "清空未置顶剪贴板历史",
        description: "保留所有已置顶剪贴板记录，一键清理其余历史",
        keywords: "clear clean qingkong 清空 清理 剪贴板",
        tag: "系统",
        kind: BuiltinSlashKind::Direct(DirectBuiltin::ClearClipboard),
    },
];

/// 处理以 `/` 开头的斜杠指令查询：支持空 `/` 全量菜单、关键词过滤、带参执行与用户自定义指令
pub fn query_slash_commands(
    raw_query: &str,
    custom_commands: &[CustomCommandConfig],
    scripts: &[ScriptEntry],
    frecency: &HashMap<String, i32>,
    limit: usize,
) -> Vec<SearchItem> {
    let body = raw_query.trim().strip_prefix('/').unwrap_or("");
    let (cmd_token, arg_opt) = match body.split_once(char::is_whitespace) {
        Some((head, tail)) => (head.trim(), Some(tail.trim())),
        None => (body.trim(), None),
    };

    // 带空格进入「指令参数态」：精准分发到对应指令处理
    if let Some(arg) = arg_opt
        && !cmd_token.is_empty()
    {
        let direct_items =
            dispatch_slash_with_args(cmd_token, arg, custom_commands, scripts, frecency);
        if !direct_items.is_empty() {
            return direct_items;
        }
    }

    // 浏览或过滤 `/` 指令下拉菜单
    let filter_q = cmd_token;
    let mut out = Vec::new();

    // 1. 用户自定义指令优先于同名内置别名（允许用户用 /bing 覆盖默认行为）
    for (idx, custom) in custom_commands.iter().enumerate() {
        let score = if filter_q.is_empty() {
            2400 - idx as i32 * 5
        } else {
            let Some(s) = fuzzy_match_score(filter_q, &custom.trigger)
                .or_else(|| fuzzy_match_score(filter_q, &custom.title))
                .or_else(|| fuzzy_match_score(filter_q, &custom.target))
            else {
                continue;
            };
            s + 300
        };

        let has_placeholder = custom.target.contains("{q}");
        let subtitle = if has_placeholder {
            format!(
                "自定义指令 · 回车直达首页 · Tab 输入关键词 ({})",
                custom.target
            )
        } else {
            format!("自定义指令 · {}", custom.target)
        };
        let mut sub_actions = Vec::new();
        if has_placeholder {
            sub_actions.push(SubActionItem {
                label: format!("输入 /{} 搜索词", custom.trigger),
                action: SubActionKind::PrefillInput(format!("/{} ", custom.trigger)),
            });
        }
        sub_actions.push(SubActionItem {
            label: "删除此自定义指令".to_string(),
            action: SubActionKind::DeleteCustomCommand(custom.trigger.clone()),
        });

        out.push(SearchItem {
            id: format!("slash:custom:{}", custom.trigger),
            title: format!("/{}  {}", custom.trigger, custom.title),
            subtitle,
            tag: "自定义".to_string(),
            score,
            color_rgba: None,
            pinned: false,
            action: build_target_action(&custom.target, None),
            sub_actions,
        });
    }

    // 2. 内置 `/` 指令列表
    for (idx, spec) in BUILTIN_SLASH_COMMANDS.iter().enumerate() {
        // 若用户自定义了同名 trigger，不再重复展示内置同名条目
        if custom_commands
            .iter()
            .any(|c| c.trigger.eq_ignore_ascii_case(spec.trigger))
        {
            continue;
        }

        let score = if filter_q.is_empty() {
            2200 - idx as i32 * 10
        } else {
            let Some(s) = fuzzy_match_score(filter_q, spec.trigger)
                .or_else(|| fuzzy_match_score(filter_q, spec.title))
                .or_else(|| fuzzy_match_score(filter_q, spec.keywords))
                .or_else(|| fuzzy_match_score(filter_q, spec.description))
            else {
                continue;
            };
            let exact_bonus = if spec.trigger.eq_ignore_ascii_case(filter_q) {
                400
            } else {
                0
            };
            s + 200 + exact_bonus
        };

        let (action, sub_actions) = match spec.kind {
            BuiltinSlashKind::Mode(mode) => (
                ItemAction::SwitchMode {
                    mode,
                    query: String::new(),
                },
                vec![SubActionItem {
                    label: format!("输入 /{} 参数", spec.trigger),
                    action: SubActionKind::PrefillInput(format!("/{} ", spec.trigger)),
                }],
            ),
            BuiltinSlashKind::WebSearch { url_template, .. } => (
                build_target_action(url_template, None),
                vec![SubActionItem {
                    label: format!("输入 /{} 搜索词", spec.trigger),
                    action: SubActionKind::PrefillInput(format!("/{} ", spec.trigger)),
                }],
            ),
            BuiltinSlashKind::Direct(d) => (direct_builtin_action(d), Vec::new()),
            BuiltinSlashKind::AddCustom => {
                (ItemAction::PrefillInput("/add ".to_string()), Vec::new())
            }
            BuiltinSlashKind::DelCustom => {
                (ItemAction::PrefillInput("/del ".to_string()), Vec::new())
            }
        };

        out.push(SearchItem {
            id: format!("slash:{}", spec.trigger),
            title: format!("/{}  {}", spec.trigger, spec.title),
            subtitle: spec.description.to_string(),
            tag: spec.tag.to_string(),
            score,
            color_rgba: None,
            pinned: false,
            action,
            sub_actions,
        });
    }

    // 3. 用户 scripts/ 目录下的自定义脚本同样出现在 `/` 下拉菜单中
    for (idx, script) in scripts.iter().enumerate() {
        let score = if filter_q.is_empty() {
            1600 - idx as i32 * 5
        } else {
            let Some(s) = fuzzy_match_score(filter_q, &script.keyword)
                .or_else(|| fuzzy_match_score(filter_q, &script.title))
            else {
                continue;
            };
            s + 140
        };
        let bonus = frecency.get(&script.id).copied().unwrap_or(0);
        let mode_label = match script.mode {
            ScriptMode::Silent => "静默执行",
            ScriptMode::Inline => "内嵌输出",
        };
        let mut sub_actions = vec![SubActionItem {
            label: "定位脚本".to_string(),
            action: SubActionKind::RevealInExplorer(script.path.clone()),
        }];
        if script.accepts_args {
            sub_actions.insert(
                0,
                SubActionItem {
                    label: format!("传入 /{} 参数", script.keyword),
                    action: SubActionKind::PrefillInput(format!("/{} ", script.keyword)),
                },
            );
        }
        out.push(SearchItem {
            id: script.id.clone(),
            title: format!("/{}  {}", script.keyword, script.title),
            subtitle: format!("自定义脚本 · {mode_label} · {}", script.path.display()),
            tag: "脚本".to_string(),
            score: score + bonus,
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
            sub_actions,
        });
    }

    out.sort_unstable_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
    out.truncate(limit);
    out
}

fn dispatch_slash_with_args(
    cmd_token: &str,
    arg: &str,
    custom_commands: &[CustomCommandConfig],
    scripts: &[ScriptEntry],
    frecency: &HashMap<String, i32>,
) -> Vec<SearchItem> {
    let lower = cmd_token.to_ascii_lowercase();

    // 1. `/add <指令名> [名称] <网址或路径>`
    if lower == "add" {
        return match parse_add_custom_command(arg) {
            Ok(cfg) => vec![SearchItem {
                id: format!("slash:add:{}", cfg.trigger),
                title: format!("保存自定义指令：/{} → {}", cfg.trigger, cfg.title),
                subtitle: format!("目标：{} · 回车立即生效", cfg.target),
                tag: "新增".to_string(),
                score: 4000,
                color_rgba: None,
                pinned: false,
                action: ItemAction::SaveCustomCommand(cfg),
                sub_actions: Vec::new(),
            }],
            Err(hint) => vec![SearchItem {
                id: "slash:add:hint".to_string(),
                title: "新增自定义 / 快捷指令".to_string(),
                subtitle: hint.to_string(),
                tag: "用法".to_string(),
                score: 3000,
                color_rgba: None,
                pinned: false,
                action: ItemAction::PrefillInput(format!("/add {arg}")),
                sub_actions: Vec::new(),
            }],
        };
    }

    // 2. `/del <指令名>`
    if lower == "del" {
        let needle = arg.trim().trim_start_matches('/');
        let mut items = Vec::new();
        for cmd in custom_commands {
            if needle.is_empty()
                || cmd.trigger.eq_ignore_ascii_case(needle)
                || fuzzy_match_score(needle, &cmd.trigger).is_some()
            {
                items.push(SearchItem {
                    id: format!("slash:del:{}", cmd.trigger),
                    title: format!("删除自定义指令 /{} ({})", cmd.trigger, cmd.title),
                    subtitle: format!("原目标：{} · 回车删除", cmd.target),
                    tag: "删除".to_string(),
                    score: 3500,
                    color_rgba: None,
                    pinned: false,
                    action: ItemAction::DeleteCustomCommand(cmd.trigger.clone()),
                    sub_actions: Vec::new(),
                });
            }
        }
        if items.is_empty() {
            items.push(SearchItem {
                id: "slash:del:empty".to_string(),
                title: "未找到匹配的自定义指令".to_string(),
                subtitle: "可在配置页「快捷键与指令」查看全部已添加的自定义指令".to_string(),
                tag: "提示".to_string(),
                score: 2000,
                color_rgba: None,
                pinned: false,
                action: ItemAction::OpenSettings,
                sub_actions: Vec::new(),
            });
        }
        return items;
    }

    // 3. 用户自定义指令带参触发
    if let Some(custom) = custom_commands
        .iter()
        .find(|c| c.trigger.eq_ignore_ascii_case(&lower))
    {
        let title = if arg.is_empty() {
            format!("打开 {}", custom.title)
        } else if custom.target.contains("{q}") {
            format!("{}：{}", custom.title, arg)
        } else {
            format!("打开 {}", custom.title)
        };
        return vec![SearchItem {
            id: format!("slash:custom:run:{}", custom.trigger),
            title,
            subtitle: format!("自定义指令 /{} · 回车执行", custom.trigger),
            tag: "自定义".to_string(),
            score: 4000,
            color_rgba: None,
            pinned: false,
            action: build_target_action(&custom.target, Some(arg)),
            sub_actions: Vec::new(),
        }];
    }

    // 4. 内置模式与网页搜索指令带参触发
    if let Some(spec) = BUILTIN_SLASH_COMMANDS
        .iter()
        .find(|s| s.trigger.eq_ignore_ascii_case(&lower))
    {
        match spec.kind {
            BuiltinSlashKind::Mode(mode) => {
                return vec![SearchItem {
                    id: format!("slash:mode:{lower}"),
                    title: if arg.is_empty() {
                        format!("切换到「{}」", spec.title)
                    } else {
                        format!("{}：{}", spec.title, arg)
                    },
                    subtitle: "回车立即进入对应模式并检索".to_string(),
                    tag: spec.tag.to_string(),
                    score: 4000,
                    color_rgba: None,
                    pinned: false,
                    action: ItemAction::SwitchMode {
                        mode,
                        query: arg.to_string(),
                    },
                    sub_actions: Vec::new(),
                }];
            }
            BuiltinSlashKind::WebSearch {
                url_template,
                engine_name,
            } => {
                let title = if arg.is_empty() {
                    format!("打开 {engine_name} 首页")
                } else {
                    format!("用 {engine_name} 搜索「{arg}」")
                };
                return vec![SearchItem {
                    id: format!("slash:web:{lower}:{arg}"),
                    title,
                    subtitle: "回车在默认浏览器打开".to_string(),
                    tag: "网页".to_string(),
                    score: 4000,
                    color_rgba: None,
                    pinned: false,
                    action: build_target_action(url_template, Some(arg)),
                    sub_actions: Vec::new(),
                }];
            }
            BuiltinSlashKind::Direct(d) => {
                return vec![SearchItem {
                    id: format!("slash:direct:{lower}"),
                    title: format!("/{}  {}", spec.trigger, spec.title),
                    subtitle: spec.description.to_string(),
                    tag: spec.tag.to_string(),
                    score: 4000,
                    color_rgba: None,
                    pinned: false,
                    action: direct_builtin_action(d),
                    sub_actions: Vec::new(),
                }];
            }
            BuiltinSlashKind::AddCustom | BuiltinSlashKind::DelCustom => {}
        }
    }

    // 5. 脚本带参触发（如 `/flushdns --all`）
    if let Some(script) = scripts
        .iter()
        .find(|s| s.keyword.eq_ignore_ascii_case(&lower))
    {
        let bonus = frecency.get(&script.id).copied().unwrap_or(0);
        let user_args = if script.accepts_args && !arg.is_empty() {
            Some(arg.to_string())
        } else {
            None
        };
        return vec![SearchItem {
            id: script.id.clone(),
            title: format!("/{}  {}", script.keyword, script.title),
            subtitle: match &user_args {
                Some(a) => format!("运行脚本 · 参数: {a}"),
                None => format!("运行脚本 · {}", script.path.display()),
            },
            tag: "脚本".to_string(),
            score: 3600 + bonus,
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
            sub_actions: Vec::new(),
        }];
    }

    Vec::new()
}

fn direct_builtin_action(d: DirectBuiltin) -> ItemAction {
    match d {
        DirectBuiltin::Settings => ItemAction::OpenSettings,
        DirectBuiltin::Reindex => ItemAction::TriggerRebuildIndex,
        DirectBuiltin::Inbox => ItemAction::OpenQuickNoteFile,
        DirectBuiltin::DataDir => ItemAction::OpenUserDataDir,
        DirectBuiltin::ClearClipboard => ItemAction::ClearUnpinnedClipboard,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_command_url_should_fallback_to_origin_when_empty_and_encode_query() {
        assert_eq!(
            build_target_action("https://www.bing.com/search?q={q}", None),
            ItemAction::OpenUrl("https://www.bing.com".into())
        );
        assert_eq!(
            build_target_action("https://www.bing.com/search?q={q}", Some("   ")),
            ItemAction::OpenUrl("https://www.bing.com".into())
        );
        assert_eq!(
            build_target_action("https://www.bing.com/search?q={q}", Some("rust 教程")),
            ItemAction::OpenUrl("https://www.bing.com/search?q=rust+%E6%95%99%E7%A8%8B".into())
        );
        assert_eq!(
            build_target_action(r"E:\cowork", None),
            ItemAction::OpenFile(PathBuf::from(r"E:\cowork"))
        );
    }

    #[test]
    fn parse_add_custom_command_should_support_two_and_three_segments() {
        let three =
            parse_add_custom_command("bing 必应搜索 https://www.bing.com/search?q={q}").unwrap();
        assert_eq!(three.trigger, "bing");
        assert_eq!(three.title, "必应搜索");
        assert_eq!(three.target, "https://www.bing.com/search?q={q}");

        let two = parse_add_custom_command("/docs www.rust-lang.org").unwrap();
        assert_eq!(two.trigger, "docs");
        assert_eq!(two.title, "rust-lang.org");
        assert_eq!(two.target, "https://www.rust-lang.org");

        assert!(parse_add_custom_command("bad!cmd https://a.com").is_err());
        assert!(parse_add_custom_command("onlytrigger").is_err());
    }

    #[test]
    fn slash_dropdown_should_list_all_commands_and_override_with_custom() {
        let customs = vec![CustomCommandConfig {
            trigger: "bing".into(),
            title: "我的必应".into(),
            target: "https://cn.bing.com/search?q={q}".into(),
        }];
        let empty_frec = HashMap::new();

        // 输入 `/` 立即展示下拉指令清单，且自定义 /bing 覆盖同名内置指令
        let all = query_slash_commands("/", &customs, &[], &empty_frec, 30);
        assert!(all.len() >= 10);
        let bing_hits: Vec<_> = all
            .iter()
            .filter(|i| i.title.starts_with("/bing "))
            .collect();
        assert_eq!(bing_hits.len(), 1);
        assert!(bing_hits[0].title.contains("我的必应"));

        // 中文/拼音模糊过滤 `/翻` 命中 `/tr`
        let filtered = query_slash_commands("/翻", &customs, &[], &empty_frec, 10);
        assert!(filtered.iter().any(|i| i.id == "slash:tr"));

        // 带参 `/bing rust` 直接构造编码搜索链接
        let search_hit = query_slash_commands("/bing rust", &customs, &[], &empty_frec, 10);
        assert_eq!(
            search_hit[0].action,
            ItemAction::OpenUrl("https://cn.bing.com/search?q=rust".into())
        );
    }
}
