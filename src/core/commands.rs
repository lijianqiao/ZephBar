//! `/` 斜杠指令下拉菜单、用户自定义快捷指令解析与网页搜索 URL 构建（Pure Safe Rust）
//!
//! 实现流程：
//! 1. 识别以 `/` 开头的查询输入，区分为「浏览/过滤指令列表（无空格）」与「带参执行指令（含空格）」两类场景；
//! 2. 聚合内置模式指令、内置管理指令、常用网页搜索别名、用户自定义指令（`config.custom_commands`）与自定义脚本，
//!    每条候选附带清晰的 `/指令名`、中文名称与用途说明，支持英文/中文/拼音首字母模糊过滤；
//! 3. 支持 `/add <指令名> [名称] <网址或路径>` 快捷创建自定义指令与 `/del <指令名>` 删除；
//!    当网址模板包含 `{q}` 时，空参自动回退根域名打开首页，带参则执行标准百分号 URL 编码后直达搜索页。

use std::path::PathBuf;

use windows::Win32::Foundation::HWND;

use crate::core::converter::suggest_conversions;
use crate::core::devtools::{
    base64_decode, base64_encode, evaluate_timestamp_query, format_json_pretty_and_compact,
    format_remaining_secs, format_uuid_v4, generate_strong_password, parse_timer_args,
    url_decode_text, url_encode_text,
};
use crate::core::fuzzy::fuzzy_match_score;
use crate::core::router::{
    ItemAction, SearchContext, SearchItem, SearchMode, SubActionItem, SubActionKind,
    SystemCommandKind,
};
use crate::core::scripts::ScriptMode;
use crate::platform::clipboard::{get_clipboard_files, get_clipboard_text};
use crate::platform::system_ops::{
    enumerate_switchable_windows, fill_os_random, find_port_owners, query_local_ipv4_addresses,
};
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
    System {
        kind: SystemCommandKind,
        confirm: bool,
    },
    PrefillArg,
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
        trigger: "ocr",
        title: "截图取字 / 识图翻译",
        description: "离线识别剪贴板截图文字并复制（输入 /ocr tr 识别并翻译）",
        keywords: "ocr shitu quzi jietu 截图 取字 识图 文字识别",
        tag: "识图",
        kind: BuiltinSlashKind::PrefillArg,
    },
    BuiltinSlashSpec {
        trigger: "conv",
        title: "离线格式转换器",
        description: "读取刚复制的图片/PDF/Office 文件，互转 PNG/JPG/ICO/PDF（原目录输出）",
        keywords: "conv convert zhuanhuan geshi pdf jpg png word 转换 格式",
        tag: "转换",
        kind: BuiltinSlashKind::PrefillArg,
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
    BuiltinSlashSpec {
        trigger: "timer",
        title: "灵动岛倒计时提醒",
        description: "用法：/timer 15m 泡茶 或 /timer 90s（到点顶部玻璃胶囊提示）",
        keywords: "timer countdown daojishi 倒计时 定时 番茄钟 提醒",
        tag: "工具",
        kind: BuiltinSlashKind::PrefillArg,
    },
    BuiltinSlashSpec {
        trigger: "w",
        title: "快速切换已打开窗口",
        description: "输入 /w 关键字 模糊匹配桌面所有打开窗口并一键聚焦",
        keywords: "w win window chuangkou 窗口 切换",
        tag: "工具",
        kind: BuiltinSlashKind::PrefillArg,
    },
    BuiltinSlashSpec {
        trigger: "port",
        title: "端口占用查杀",
        description: "用法：/port 8080（或直接输入 :8080），毫秒级查进程并一键结束",
        keywords: "port duankou kill 端口 占用 进程 杀进程",
        tag: "开发",
        kind: BuiltinSlashKind::PrefillArg,
    },
    BuiltinSlashSpec {
        trigger: "ts",
        title: "时间戳与日期互转",
        description: "用法：/ts now 或 /ts 1733212800 或 /ts 2026-12-03 16:00:00",
        keywords: "ts time timestamp shijianchuo 时间戳 日期",
        tag: "开发",
        kind: BuiltinSlashKind::PrefillArg,
    },
    BuiltinSlashSpec {
        trigger: "uuid",
        title: "生成 UUID v4",
        description: "基于系统加密随机源即时生成标准 UUID，回车复制",
        keywords: "uuid guid suiji 随机 唯一标识",
        tag: "开发",
        kind: BuiltinSlashKind::PrefillArg,
    },
    BuiltinSlashSpec {
        trigger: "pwd",
        title: "生成高强度随机密码",
        description: "默认 16 位（可指定长度如 /pwd 24），回车直接复制",
        keywords: "pwd password mima 密码 随机密码",
        tag: "开发",
        kind: BuiltinSlashKind::PrefillArg,
    },
    BuiltinSlashSpec {
        trigger: "json",
        title: "格式化剪贴板 JSON",
        description: "自动读取剪贴板或行内 JSON，回车复制美化结果，Tab 全文预览",
        keywords: "json format meihua 格式化 美化 压缩",
        tag: "开发",
        kind: BuiltinSlashKind::PrefillArg,
    },
    BuiltinSlashSpec {
        trigger: "b64",
        title: "Base64 编码",
        description: "用法：/b64 文本（留空则自动编码剪贴板文本）",
        keywords: "b64 base64 encode 编码",
        tag: "开发",
        kind: BuiltinSlashKind::PrefillArg,
    },
    BuiltinSlashSpec {
        trigger: "b64d",
        title: "Base64 解码",
        description: "用法：/b64d 密文（留空则自动解码剪贴板内容）",
        keywords: "b64d base64 decode 解码",
        tag: "开发",
        kind: BuiltinSlashKind::PrefillArg,
    },
    BuiltinSlashSpec {
        trigger: "url",
        title: "URL 百分号编码",
        description: "用法：/url 文本（留空则自动编码剪贴板文本）",
        keywords: "url urlencode 编码",
        tag: "开发",
        kind: BuiltinSlashKind::PrefillArg,
    },
    BuiltinSlashSpec {
        trigger: "urld",
        title: "URL 百分号解码",
        description: "用法：/urld 链接（留空则自动解码剪贴板文本）",
        keywords: "urld urldecode 解码",
        tag: "开发",
        kind: BuiltinSlashKind::PrefillArg,
    },
    BuiltinSlashSpec {
        trigger: "ip",
        title: "查看本机局域网 IPv4",
        description: "列出本机全部有效网卡 IPv4 地址，回车直接复制",
        keywords: "ip ipv4 network wangluo 本机 地址 网卡",
        tag: "系统",
        kind: BuiltinSlashKind::PrefillArg,
    },
    BuiltinSlashSpec {
        trigger: "lock",
        title: "锁定电脑屏幕",
        description: "立即锁定当前 Windows 会话（等同 Win+L）",
        keywords: "lock suoping 锁屏 锁定",
        tag: "系统",
        kind: BuiltinSlashKind::System {
            kind: SystemCommandKind::Lock,
            confirm: false,
        },
    },
    BuiltinSlashSpec {
        trigger: "sleep",
        title: "系统进入睡眠",
        description: "立即让电脑进入低功耗睡眠状态",
        keywords: "sleep shuimian 睡眠 休眠 待机",
        tag: "系统",
        kind: BuiltinSlashKind::System {
            kind: SystemCommandKind::Sleep,
            confirm: false,
        },
    },
    BuiltinSlashSpec {
        trigger: "mute",
        title: "切换系统静音",
        description: "一键静音或恢复系统音量",
        keywords: "mute volume jingyin 静音 音量",
        tag: "系统",
        kind: BuiltinSlashKind::System {
            kind: SystemCommandKind::ToggleMute,
            confirm: false,
        },
    },
    BuiltinSlashSpec {
        trigger: "hosts",
        title: "定位系统 hosts 文件",
        description: "在资源管理器中选中 C:\\Windows\\System32\\drivers\\etc\\hosts",
        keywords: "hosts dns 域名",
        tag: "系统",
        kind: BuiltinSlashKind::System {
            kind: SystemCommandKind::OpenHosts,
            confirm: false,
        },
    },
    BuiltinSlashSpec {
        trigger: "env",
        title: "打开系统环境变量面板",
        description: "直接呼出 Windows 环境变量编辑对话框",
        keywords: "env path huanjingbianliang 环境变量",
        tag: "系统",
        kind: BuiltinSlashKind::System {
            kind: SystemCommandKind::OpenEnvVars,
            confirm: false,
        },
    },
    BuiltinSlashSpec {
        trigger: "trash",
        title: "清空回收站",
        description: "清空全部盘符回收站（执行前进行二次确认防误触）",
        keywords: "trash recycle huishouzhan 回收站 清空",
        tag: "系统",
        kind: BuiltinSlashKind::System {
            kind: SystemCommandKind::EmptyRecycleBin,
            confirm: true,
        },
    },
    BuiltinSlashSpec {
        trigger: "restart",
        title: "重启电脑",
        description: "立即重启 Windows（执行前进行二次确认防误触）",
        keywords: "restart reboot chongqi 重启",
        tag: "系统",
        kind: BuiltinSlashKind::System {
            kind: SystemCommandKind::Restart,
            confirm: true,
        },
    },
    BuiltinSlashSpec {
        trigger: "shutdown",
        title: "关闭电脑",
        description: "立即关闭 Windows（执行前进行二次确认防误触）",
        keywords: "shutdown poweroff guanji 关机",
        tag: "系统",
        kind: BuiltinSlashKind::System {
            kind: SystemCommandKind::Shutdown,
            confirm: true,
        },
    },
];

/// 查询指定端口的占用进程并构造成候选卡片（供 `/port 8080` 与 `:8080` 共用）
pub fn build_port_lookup_items(port: u16) -> Vec<SearchItem> {
    let owners = find_port_owners(port);
    if owners.is_empty() {
        return vec![SearchItem {
            id: format!("port:free:{port}"),
            title: format!("端口 {port} 当前未被占用"),
            subtitle: "TCP / UDP 本地监听表中无活跃记录".to_string(),
            tag: "端口".to_string(),
            score: 3000,
            color_rgba: None,
            pinned: false,
            action: ItemAction::CopyText(port.to_string()),
            sub_actions: Vec::new(),
        }];
    }
    owners
        .into_iter()
        .enumerate()
        .map(|(idx, o)| SearchItem {
            id: format!("port:{}:{}:{}", o.proto, o.port, o.pid),
            title: format!("{}  (PID {})", o.process_name, o.pid),
            subtitle: format!(
                "{} {}:{} [{}] · 回车结束进程（二次确认）· Tab 复制 PID",
                o.proto, o.local_addr, o.port, o.state
            ),
            tag: "端口".to_string(),
            score: 4000 - idx as i32 * 10,
            color_rgba: None,
            pinned: false,
            action: ItemAction::KillProcess {
                pid: o.pid,
                name: o.process_name.clone(),
                confirm: true,
            },
            sub_actions: vec![SubActionItem {
                label: format!("复制 PID ({})", o.pid),
                action: SubActionKind::CopyPath(o.pid.to_string()),
            }],
        })
        .collect()
}

/// 处理以 `/` 开头的斜杠指令查询：支持空 `/` 全量菜单、关键词过滤、带参执行与用户自定义指令
pub fn query_slash_commands(raw_query: &str, ctx: &SearchContext<'_>) -> Vec<SearchItem> {
    let custom_commands = ctx.custom_commands;
    let scripts = ctx.scripts;
    let frecency = ctx.frecency;
    let limit = ctx.limit;

    let body = raw_query.trim().strip_prefix('/').unwrap_or("");
    let (cmd_token, arg_opt) = match body.split_once(char::is_whitespace) {
        Some((head, tail)) => (head.trim(), Some(tail.trim())),
        None => (body.trim(), None),
    };

    // 1. 对无需空格即可直接出实时结果的工具指令（如 `/uuid`、`/pwd`、`/json`、`/ip`、`/ts`、`/w`、`/timer`）精准即时响应
    let lower_tok = cmd_token.to_ascii_lowercase();
    if arg_opt.is_none()
        && matches!(
            lower_tok.as_str(),
            "ocr"
                | "conv"
                | "uuid"
                | "pwd"
                | "json"
                | "ip"
                | "ts"
                | "w"
                | "timer"
                | "b64"
                | "b64d"
                | "url"
                | "urld"
        )
    {
        let instant = dispatch_slash_with_args(&lower_tok, "", ctx);
        if !instant.is_empty() {
            return instant;
        }
    }

    // 2. 带空格进入「指令参数态」：精准分发到对应指令处理
    if let Some(arg) = arg_opt
        && !cmd_token.is_empty()
    {
        let direct_items = dispatch_slash_with_args(cmd_token, arg, ctx);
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
            BuiltinSlashKind::System { kind, confirm } => (
                ItemAction::SystemCommand {
                    kind,
                    title: spec.title.to_string(),
                    confirm,
                },
                Vec::new(),
            ),
            BuiltinSlashKind::PrefillArg => (
                ItemAction::PrefillInput(format!("/{} ", spec.trigger)),
                Vec::new(),
            ),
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
    ctx: &SearchContext<'_>,
) -> Vec<SearchItem> {
    let custom_commands = ctx.custom_commands;
    let scripts = ctx.scripts;
    let frecency = ctx.frecency;
    let lower = cmd_token.to_ascii_lowercase();

    // 0. 实时交互工具指令（ocr / timer / w / port / ts / uuid / pwd / json / b64 / url / ip）
    match lower.as_str() {
        "ocr" => {
            let wants_tr = arg.trim().eq_ignore_ascii_case("tr")
                || arg.trim().eq_ignore_ascii_case("fy")
                || arg.trim().contains("译");
            let mut items = vec![
                SearchItem {
                    id: "slash:ocr:extract".to_string(),
                    title: "提取剪贴板截图中的文字 (OCR)".to_string(),
                    subtitle: "使用 Windows 原生离线 OCR 识别图片文字并复制".to_string(),
                    tag: "OCR".to_string(),
                    score: if wants_tr { 3800 } else { 4000 },
                    color_rgba: None,
                    pinned: false,
                    action: ItemAction::OcrClipboardImage { translate: false },
                    sub_actions: Vec::new(),
                },
                SearchItem {
                    id: "slash:ocr:translate".to_string(),
                    title: "识别剪贴板截图并翻译".to_string(),
                    subtitle: "离线提取截图文字后自动翻译，支持译文与原文对照".to_string(),
                    tag: "识图".to_string(),
                    score: if wants_tr { 4000 } else { 3800 },
                    color_rgba: None,
                    pinned: false,
                    action: ItemAction::OcrClipboardImage { translate: true },
                    sub_actions: Vec::new(),
                },
            ];
            items.sort_unstable_by_key(|a| std::cmp::Reverse(a.score));
            return items;
        }
        "conv" => return build_convert_items(arg),
        "timer" => return build_timer_items(arg, ctx.active_timers),
        "w" => return build_window_switch_items(arg, ctx.own_hwnd_raw, ctx.limit),
        "port" => {
            let clean = arg.trim().trim_start_matches(':');
            return if let Ok(port) = clean.parse::<u16>()
                && port > 0
            {
                build_port_lookup_items(port)
            } else {
                vec![SearchItem {
                    id: "slash:port:hint".to_string(),
                    title: "请输入端口号（如 /port 8080）".to_string(),
                    subtitle: "毫秒级查询 TCP/UDP 占用进程并支持二次确认结束".to_string(),
                    tag: "端口".to_string(),
                    score: 3000,
                    color_rgba: None,
                    pinned: false,
                    action: ItemAction::PrefillInput("/port ".to_string()),
                    sub_actions: Vec::new(),
                }]
            };
        }
        "ts" => {
            let hits = evaluate_timestamp_query(arg, ctx.now_ts, ctx.tz_offset_secs);
            if !hits.is_empty() {
                return hits
                    .into_iter()
                    .enumerate()
                    .map(|(idx, (val, desc))| SearchItem {
                        id: format!("slash:ts:{idx}"),
                        title: val.clone(),
                        subtitle: desc,
                        tag: "时间".to_string(),
                        score: 4000 - idx as i32 * 10,
                        color_rgba: None,
                        pinned: false,
                        action: ItemAction::CopyText(val),
                        sub_actions: Vec::new(),
                    })
                    .collect();
            }
            return vec![SearchItem {
                id: "slash:ts:hint".to_string(),
                title: "时间戳格式未识别".to_string(),
                subtitle: "支持 /ts now、10/13 位时间戳或 YYYY-MM-DD HH:MM:SS".to_string(),
                tag: "时间".to_string(),
                score: 3000,
                color_rgba: None,
                pinned: false,
                action: ItemAction::PrefillInput("/ts ".to_string()),
                sub_actions: Vec::new(),
            }];
        }
        "uuid" => {
            let mut buf = [0u8; 16];
            let _ = fill_os_random(&mut buf);
            let uuid_lower = format_uuid_v4(buf);
            let uuid_upper = uuid_lower.to_uppercase();
            let uuid_simple = uuid_lower.replace('-', "");
            return vec![
                SearchItem {
                    id: "slash:uuid:lower".to_string(),
                    title: uuid_lower.clone(),
                    subtitle: "UUID v4（标准小写）· 回车复制".to_string(),
                    tag: "UUID".to_string(),
                    score: 4000,
                    color_rgba: None,
                    pinned: false,
                    action: ItemAction::CopyText(uuid_lower),
                    sub_actions: Vec::new(),
                },
                SearchItem {
                    id: "slash:uuid:upper".to_string(),
                    title: uuid_upper.clone(),
                    subtitle: "UUID v4（大写）· 回车复制".to_string(),
                    tag: "UUID".to_string(),
                    score: 3900,
                    color_rgba: None,
                    pinned: false,
                    action: ItemAction::CopyText(uuid_upper),
                    sub_actions: Vec::new(),
                },
                SearchItem {
                    id: "slash:uuid:simple".to_string(),
                    title: uuid_simple.clone(),
                    subtitle: "UUID v4（无连字符 32 位）· 回车复制".to_string(),
                    tag: "UUID".to_string(),
                    score: 3800,
                    color_rgba: None,
                    pinned: false,
                    action: ItemAction::CopyText(uuid_simple),
                    sub_actions: Vec::new(),
                },
            ];
        }
        "pwd" => {
            let len = arg.trim().parse::<usize>().unwrap_or(16).clamp(8, 64);
            let mut buf = vec![0u8; len];
            let _ = fill_os_random(&mut buf);
            let pwd = generate_strong_password(len, &buf);
            return vec![SearchItem {
                id: "slash:pwd:gen".to_string(),
                title: pwd.clone(),
                subtitle: format!("{len} 位加密随机强密码 · 回车复制（可输入 /pwd 24 指定长度）"),
                tag: "密码".to_string(),
                score: 4000,
                color_rgba: None,
                pinned: false,
                action: ItemAction::CopyText(pwd),
                sub_actions: Vec::new(),
            }];
        }
        "json" => return build_json_items(arg),
        "b64" | "b64d" | "url" | "urld" => return build_codec_items(&lower, arg),
        "ip" => return build_ip_items(),
        _ => {}
    }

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
            BuiltinSlashKind::System { kind, confirm } => {
                return vec![SearchItem {
                    id: format!("slash:sys:{lower}"),
                    title: format!("/{}  {}", spec.trigger, spec.title),
                    subtitle: spec.description.to_string(),
                    tag: spec.tag.to_string(),
                    score: 4000,
                    color_rgba: None,
                    pinned: false,
                    action: ItemAction::SystemCommand {
                        kind,
                        title: spec.title.to_string(),
                        confirm,
                    },
                    sub_actions: Vec::new(),
                }];
            }
            BuiltinSlashKind::PrefillArg
            | BuiltinSlashKind::AddCustom
            | BuiltinSlashKind::DelCustom => {}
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

fn build_timer_items(arg: &str, active_timers: &[(u64, String, u64)]) -> Vec<SearchItem> {
    let mut out = Vec::new();
    if let Some((secs, label)) = parse_timer_args(arg) {
        out.push(SearchItem {
            id: format!("timer:start:{secs}"),
            title: format!("启动倒计时：{}（{}）", label, format_remaining_secs(secs)),
            subtitle: "回车开始静默计时，到点由顶部灵动岛微胶囊轻音提醒".to_string(),
            tag: "倒计时".to_string(),
            score: 4000,
            color_rgba: None,
            pinned: false,
            action: ItemAction::StartTimer { secs, label },
            sub_actions: Vec::new(),
        });
    } else if arg.is_empty() {
        out.push(SearchItem {
            id: "timer:quick:25m".to_string(),
            title: "快速启动 25 分钟番茄专注倒计时".to_string(),
            subtitle: "也可输入自定义时长，如 /timer 15m 泡茶 或 /timer 90s".to_string(),
            tag: "倒计时".to_string(),
            score: 3600,
            color_rgba: None,
            pinned: false,
            action: ItemAction::StartTimer {
                secs: 25 * 60,
                label: "专注番茄钟".to_string(),
            },
            sub_actions: Vec::new(),
        });
    } else {
        out.push(SearchItem {
            id: "timer:hint".to_string(),
            title: "请输入有效时长，如 /timer 15m 泡茶".to_string(),
            subtitle: "支持单位：h/时、m/分、s/秒（纯数字默认分钟）".to_string(),
            tag: "倒计时".to_string(),
            score: 3000,
            color_rgba: None,
            pinned: false,
            action: ItemAction::PrefillInput(format!("/timer {arg}")),
            sub_actions: Vec::new(),
        });
    }

    for (idx, (id, label, rem_secs)) in active_timers.iter().enumerate() {
        out.push(SearchItem {
            id: format!("timer:active:{id}"),
            title: format!(
                "进行中：{label}（剩余 {}）",
                format_remaining_secs(*rem_secs)
            ),
            subtitle: "回车取消此倒计时".to_string(),
            tag: "取消".to_string(),
            score: 3200 - idx as i32 * 10,
            color_rgba: None,
            pinned: false,
            action: ItemAction::CancelTimer(*id),
            sub_actions: Vec::new(),
        });
    }
    out
}

fn build_window_switch_items(arg: &str, own_hwnd_raw: isize, limit: usize) -> Vec<SearchItem> {
    let own = HWND(own_hwnd_raw as *mut core::ffi::c_void);
    let windows = enumerate_switchable_windows(own);
    let needle = arg.trim();
    let mut scored = Vec::new();

    for (idx, w) in windows.into_iter().enumerate() {
        let score = if needle.is_empty() {
            3000 - idx as i32 * 10
        } else {
            let Some(s) = fuzzy_match_score(needle, &w.title)
                .or_else(|| fuzzy_match_score(needle, &w.process_name))
            else {
                continue;
            };
            s + 200
        };
        let subtitle = if w.process_name.is_empty() {
            "回车切换到此窗口".to_string()
        } else {
            format!("{} · 回车切换到此窗口", w.process_name)
        };
        scored.push(SearchItem {
            id: format!("win:{}", w.hwnd),
            title: w.title.clone(),
            subtitle,
            tag: "窗口".to_string(),
            score,
            color_rgba: None,
            pinned: false,
            action: ItemAction::SwitchWindow {
                hwnd: w.hwnd,
                title: w.title,
            },
            sub_actions: Vec::new(),
        });
    }
    scored.sort_unstable_by_key(|a| std::cmp::Reverse(a.score));
    scored.truncate(limit);
    if scored.is_empty() {
        scored.push(SearchItem {
            id: "win:empty".to_string(),
            title: "未找到匹配的已打开窗口".to_string(),
            subtitle: "输入 /w 后跟窗口标题或进程名筛选".to_string(),
            tag: "窗口".to_string(),
            score: 2000,
            color_rgba: None,
            pinned: false,
            action: ItemAction::PrefillInput("/w ".to_string()),
            sub_actions: Vec::new(),
        });
    }
    scored
}

fn build_json_items(arg: &str) -> Vec<SearchItem> {
    let source = if !arg.trim().is_empty() {
        arg.trim().to_string()
    } else if let Some(clip) = get_clipboard_text()
        && !clip.trim().is_empty()
    {
        clip
    } else {
        return vec![SearchItem {
            id: "json:empty".to_string(),
            title: "剪贴板为空，请先复制 JSON 文本".to_string(),
            subtitle: "或直接输入 /json {\"a\":1}".to_string(),
            tag: "JSON".to_string(),
            score: 3000,
            color_rgba: None,
            pinned: false,
            action: ItemAction::PrefillInput("/json ".to_string()),
            sub_actions: Vec::new(),
        }];
    };

    match format_json_pretty_and_compact(&source) {
        Ok((pretty, compact)) => {
            let line_count = pretty.lines().count();
            vec![
                SearchItem {
                    id: "json:pretty".to_string(),
                    title: format!("美化 JSON（{line_count} 行）· 回车复制"),
                    subtitle: "按 Tab 可在灵动岛内嵌面板查看完整格式化结果".to_string(),
                    tag: "JSON".to_string(),
                    score: 4000,
                    color_rgba: None,
                    pinned: false,
                    action: ItemAction::CopyText(pretty.clone()),
                    sub_actions: vec![SubActionItem {
                        label: "展开美化全文".to_string(),
                        action: SubActionKind::ShowPreview {
                            title: "JSON 格式化预览".to_string(),
                            text: pretty,
                        },
                    }],
                },
                SearchItem {
                    id: "json:compact".to_string(),
                    title: format!(
                        "压缩为单行 JSON（{} 字符）· 回车复制",
                        compact.chars().count()
                    ),
                    subtitle: compact.chars().take(80).collect(),
                    tag: "JSON".to_string(),
                    score: 3800,
                    color_rgba: None,
                    pinned: false,
                    action: ItemAction::CopyText(compact),
                    sub_actions: Vec::new(),
                },
            ]
        }
        Err(err) => vec![SearchItem {
            id: "json:err".to_string(),
            title: "内容不是合法 JSON".to_string(),
            subtitle: err,
            tag: "JSON".to_string(),
            score: 3000,
            color_rgba: None,
            pinned: false,
            action: ItemAction::PrefillInput("/json ".to_string()),
            sub_actions: Vec::new(),
        }],
    }
}

fn build_codec_items(cmd: &str, arg: &str) -> Vec<SearchItem> {
    let src = if !arg.trim().is_empty() {
        arg.trim().to_string()
    } else if let Some(clip) = get_clipboard_text()
        && !clip.trim().is_empty()
    {
        clip.trim().to_string()
    } else {
        return vec![SearchItem {
            id: format!("codec:{cmd}:empty"),
            title: format!("请输入文本或先复制内容再运行 /{cmd}"),
            subtitle: "支持行内参数与自动读取当前剪贴板文本".to_string(),
            tag: "编码".to_string(),
            score: 3000,
            color_rgba: None,
            pinned: false,
            action: ItemAction::PrefillInput(format!("/{cmd} ")),
            sub_actions: Vec::new(),
        }];
    };

    let (title, result) = match cmd {
        "b64" => (
            "Base64 编码结果 · 回车复制",
            Ok(base64_encode(src.as_bytes())),
        ),
        "b64d" => (
            "Base64 解码结果 · 回车复制",
            base64_decode(&src)
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .ok_or_else(|| "输入不是有效的 UTF-8 Base64 字符串".to_string()),
        ),
        "url" => ("URL 编码结果 · 回车复制", Ok(url_encode_text(&src))),
        "urld" => (
            "URL 解码结果 · 回车复制",
            url_decode_text(&src).ok_or_else(|| "输入包含无效的百分号编码序列".to_string()),
        ),
        _ => return Vec::new(),
    };

    match result {
        Ok(text) => vec![SearchItem {
            id: format!("codec:{cmd}:ok"),
            title: text.clone(),
            subtitle: title.to_string(),
            tag: "编码".to_string(),
            score: 4000,
            color_rgba: None,
            pinned: false,
            action: ItemAction::CopyText(text.clone()),
            sub_actions: vec![SubActionItem {
                label: "展开全文".to_string(),
                action: SubActionKind::ShowPreview {
                    title: format!("/{cmd} 结果"),
                    text,
                },
            }],
        }],
        Err(err) => vec![SearchItem {
            id: format!("codec:{cmd}:err"),
            title: "解码失败".to_string(),
            subtitle: err,
            tag: "编码".to_string(),
            score: 3000,
            color_rgba: None,
            pinned: false,
            action: ItemAction::PrefillInput(format!("/{cmd} ")),
            sub_actions: Vec::new(),
        }],
    }
}

fn build_convert_items(arg: &str) -> Vec<SearchItem> {
    let trimmed = arg.trim().trim_matches('"');
    let paths: Vec<PathBuf> = if !trimmed.is_empty() {
        vec![PathBuf::from(trimmed)]
    } else if let Some(files) = get_clipboard_files() {
        files.into_iter().map(PathBuf::from).collect()
    } else {
        Vec::new()
    };

    let suggestions = suggest_conversions(&paths);
    if suggestions.is_empty() {
        return vec![SearchItem {
            id: "conv:hint".to_string(),
            title: "请先在文件夹中 Ctrl+C 复制图片、PDF 或 Office 文档".to_string(),
            subtitle: "支持图片互转 / 多图合并 PDF / PDF 导出图片 / Word·Excel·PPT 转 PDF"
                .to_string(),
            tag: "转换".to_string(),
            score: 3000,
            color_rgba: None,
            pinned: false,
            action: ItemAction::PrefillInput("/conv ".to_string()),
            sub_actions: Vec::new(),
        }];
    }

    suggestions
        .into_iter()
        .enumerate()
        .map(|(idx, sug)| SearchItem {
            id: format!("conv:{idx}"),
            title: sug.title.clone(),
            subtitle: sug.subtitle,
            tag: "转换".to_string(),
            score: 4000 - idx as i32 * 10,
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

fn build_ip_items() -> Vec<SearchItem> {
    let ips = query_local_ipv4_addresses();
    if ips.is_empty() {
        return vec![SearchItem {
            id: "ip:none".to_string(),
            title: "未检测到活跃局域网 IPv4 地址".to_string(),
            subtitle: "请检查本机网络连接状态".to_string(),
            tag: "网络".to_string(),
            score: 3000,
            color_rgba: None,
            pinned: false,
            action: ItemAction::CopyText("127.0.0.1".to_string()),
            sub_actions: Vec::new(),
        }];
    }
    ips.into_iter()
        .enumerate()
        .map(|(idx, ip)| SearchItem {
            id: format!("ip:{idx}"),
            title: ip.clone(),
            subtitle: "本机活跃局域网 IPv4 · 回车复制".to_string(),
            tag: "网络".to_string(),
            score: 4000 - idx as i32 * 10,
            color_rgba: None,
            pinned: false,
            action: ItemAction::CopyText(ip),
            sub_actions: Vec::new(),
        })
        .collect()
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
        use std::collections::HashMap;
        let customs = vec![CustomCommandConfig {
            trigger: "bing".into(),
            title: "我的必应".into(),
            target: "https://cn.bing.com/search?q={q}".into(),
        }];
        let empty_frec = HashMap::new();
        let rates = crate::core::calc::RateTable::default();
        let ctx = SearchContext {
            apps: &[],
            scripts: &[],
            custom_commands: &customs,
            default_search_url: "https://www.bing.com/search?q={q}",
            files: None,
            clipboard_items: &[],
            recent_notes: &[],
            recent_context: None,
            offline_dict: None,
            online_translation: None,
            frecency: &empty_frec,
            rem_base_px: 16.0,
            rates: &rates,
            now_ts: 1_733_212_800,
            tz_offset_secs: 28_800,
            own_hwnd_raw: 0,
            active_timers: &[],
            limit: 30,
        };

        // 输入 `/` 立即展示下拉指令清单，且自定义 /bing 覆盖同名内置指令
        let all = query_slash_commands("/", &ctx);
        assert!(all.len() >= 15);
        let bing_hits: Vec<_> = all
            .iter()
            .filter(|i| i.title.starts_with("/bing "))
            .collect();
        assert_eq!(bing_hits.len(), 1);
        assert!(bing_hits[0].title.contains("我的必应"));

        // 中文/拼音模糊过滤 `/翻` 命中 `/tr`
        let filtered = query_slash_commands("/翻", &ctx);
        assert!(filtered.iter().any(|i| i.id == "slash:tr"));

        // 带参 `/bing rust` 直接构造编码搜索链接
        let search_hit = query_slash_commands("/bing rust", &ctx);
        assert_eq!(
            search_hit[0].action,
            ItemAction::OpenUrl("https://cn.bing.com/search?q=rust".into())
        );

        // `/timer 10m 休息` 构造倒计时动作
        let timer_hit = query_slash_commands("/timer 10m 休息", &ctx);
        assert_eq!(
            timer_hit[0].action,
            ItemAction::StartTimer {
                secs: 600,
                label: "休息".into()
            }
        );
    }
}
