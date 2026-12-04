//! 结构化查询 AST 分级求值器（惰性路径拼接、线性时间通配符、全字匹配与有界流式全文扫描）
//!
//! 实现流程：
//! 1. 接收已由 `parser` 完成成本重排的 `QueryExpr` AST，短路求值 `And`/`Or`/`Not`；
//! 2. `Cost 0`（`folder:`/`size:`/`dm:`/`dc:`/`ext:`/宏）零字符串分配即时判定；
//! 3. `Cost 1`（字面/通配符 `*`/`?`/全字 `ww:`/`case:`/`regex:`/`pinyin:`）在文件名上求值；
//! 4. 仅当节点通过前期低成本过滤且表达式包含 `path:` 或 `content:` 时，才惰性回调 `get_path()` 回溯路径或流式读盘扫描正文。

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use memchr::memmem;

use crate::core::files::compact_index::find_bytes_ascii_ci;
use crate::core::pinyin_data::pinyin_match_score;
use crate::core::query::parser::{QueryExpr, QueryTerm, TextModifiers};

/// `content:` 全文扫描安全护栏：跳过 > 4MB 文件，单次查询最多触盘 500 个候选文件
const MAX_CONTENT_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CONTENT_FILES_PER_QUERY: usize = 500;
const CONTENT_CHUNK_BYTES: usize = 64 * 1024;

/// 跨并发工作线程共享的磁盘正文扫描预算计数器
#[derive(Debug, Default)]
pub struct ContentScanBudget {
    scanned: AtomicUsize,
}

impl ContentScanBudget {
    pub fn new() -> Self {
        Self::default()
    }

    /// 申请 1 次磁盘正文扫描配额；超过单次查询上限返回 `false`
    pub fn try_acquire(&self) -> bool {
        let prev = self.scanned.fetch_add(1, Ordering::Relaxed);
        prev < MAX_CONTENT_FILES_PER_QUERY
    }
}

/// 待评估的单个文件节点元数据视图（全内存只读）
#[derive(Debug, Clone, Copy)]
pub struct FileMetaView<'a> {
    pub name: &'a str,
    pub is_dir: bool,
    pub mtime_sec: u32,
    pub ctime_sec: u32,
    pub file_size: u64,
}

/// 求值上下文（包含取消令牌与 `content:` 磁盘扫描预算）
pub struct EvalContext<'a> {
    pub is_cancelled: &'a (dyn Fn() -> bool + Sync),
    pub content_budget: &'a ContentScanBudget,
}

/// 求值结果：是否命中与综合相关性打分
#[derive(Debug, Clone, Copy)]
pub struct EvalResult {
    pub matched: bool,
    pub score: i32,
}

/// 对单个文件节点执行结构化 AST 求值（按需惰性回溯完整路径）
pub fn evaluate_query<F>(
    expr: &QueryExpr,
    meta: FileMetaView<'_>,
    ctx: &EvalContext<'_>,
    mut get_path: F,
) -> EvalResult
where
    F: FnMut() -> Option<String>,
{
    let mut cached_path: Option<String> = None;
    let mut score_acc: i32 = 300;
    let matched = eval_node(
        expr,
        meta,
        ctx,
        &mut get_path,
        &mut cached_path,
        &mut score_acc,
    );
    EvalResult {
        matched,
        score: score_acc,
    }
}

fn eval_node<F>(
    expr: &QueryExpr,
    meta: FileMetaView<'_>,
    ctx: &EvalContext<'_>,
    get_path: &mut F,
    cached_path: &mut Option<String>,
    score_acc: &mut i32,
) -> bool
where
    F: FnMut() -> Option<String>,
{
    match expr {
        QueryExpr::And(items) => {
            for item in items {
                if !eval_node(item, meta, ctx, get_path, cached_path, score_acc) {
                    return false;
                }
            }
            true
        }
        QueryExpr::Or(items) => {
            for item in items {
                let mut branch_score = *score_acc;
                if eval_node(item, meta, ctx, get_path, cached_path, &mut branch_score) {
                    *score_acc = branch_score;
                    return true;
                }
            }
            false
        }
        QueryExpr::Not(inner) => {
            let mut dummy = 0;
            !eval_node(inner, meta, ctx, get_path, cached_path, &mut dummy)
        }
        QueryExpr::Term(term) => eval_term(term, meta, ctx, get_path, cached_path, score_acc),
    }
}

fn eval_term<F>(
    term: &QueryTerm,
    meta: FileMetaView<'_>,
    ctx: &EvalContext<'_>,
    get_path: &mut F,
    cached_path: &mut Option<String>,
    score_acc: &mut i32,
) -> bool
where
    F: FnMut() -> Option<String>,
{
    match term {
        QueryTerm::IsFolder(want_dir) => meta.is_dir == *want_dir,
        QueryTerm::Macro(m) => {
            if meta.is_dir {
                return false;
            }
            let Some(ext) = extract_ext_lower(meta.name) else {
                return false;
            };
            m.matches_ext(&ext)
        }
        QueryTerm::Ext(exts) => {
            if meta.is_dir {
                return false;
            }
            let Some(ext) = extract_ext_lower(meta.name) else {
                return false;
            };
            exts.iter().any(|e| e == &ext)
        }
        QueryTerm::Size(pred) => !meta.is_dir && pred.matches(meta.file_size),
        QueryTerm::ModifiedTime(pred) => pred.matches(meta.mtime_sec as i64),
        QueryTerm::CreatedTime(pred) => pred.matches(meta.ctime_sec as i64),
        QueryTerm::Text {
            pattern,
            pattern_lower,
            has_wildcard,
            match_in_path,
            mods,
        } => {
            let target_str: &str = if *match_in_path {
                if cached_path.is_none() {
                    *cached_path = get_path();
                }
                let Some(p) = cached_path.as_deref() else {
                    return false;
                };
                p
            } else {
                meta.name
            };
            match eval_text_match(pattern, pattern_lower, *has_wildcard, *mods, target_str) {
                Some(bonus) => {
                    *score_acc = (*score_acc).max(bonus);
                    true
                }
                None => false,
            }
        }
        QueryTerm::Regex {
            regex,
            match_in_path,
        } => {
            let target_str: &str = if *match_in_path {
                if cached_path.is_none() {
                    *cached_path = get_path();
                }
                let Some(p) = cached_path.as_deref() else {
                    return false;
                };
                p
            } else {
                meta.name
            };
            if let Some(m) = regex.find(target_str) {
                let bonus = if m.start() == 0 { 680 } else { 520 };
                *score_acc = (*score_acc).max(bonus);
                true
            } else {
                false
            }
        }
        QueryTerm::Content {
            needle,
            needle_lower,
            case_sensitive,
        } => {
            if meta.is_dir
                || meta.file_size == 0
                || meta.file_size > MAX_CONTENT_FILE_BYTES
                || is_binary_ext(meta.name)
                || (ctx.is_cancelled)()
                || !ctx.content_budget.try_acquire()
            {
                return false;
            }
            if cached_path.is_none() {
                *cached_path = get_path();
            }
            let Some(full_path) = cached_path.as_deref() else {
                return false;
            };
            let hit = scan_file_content(
                Path::new(full_path),
                needle,
                needle_lower,
                *case_sensitive,
                ctx.is_cancelled,
            );
            if hit {
                *score_acc = (*score_acc).max(600);
            }
            hit
        }
    }
}

fn eval_text_match(
    pattern: &str,
    pattern_lower: &str,
    has_wildcard: bool,
    mods: TextModifiers,
    haystack: &str,
) -> Option<i32> {
    if pattern.is_empty() {
        return Some(300);
    }

    if mods.pinyin {
        return pinyin_match_score(pattern_lower, haystack);
    }

    if has_wildcard {
        return wildcard_match(
            if mods.case_sensitive {
                pattern
            } else {
                pattern_lower
            },
            haystack,
            mods.case_sensitive,
        )
        .then_some(620);
    }

    if mods.whole_word {
        return find_whole_word(
            if mods.case_sensitive {
                pattern
            } else {
                pattern_lower
            },
            haystack,
            mods.case_sensitive,
        )
        .map(|pos| if pos == 0 { 760 } else { 600 });
    }

    if mods.case_sensitive {
        return haystack
            .find(pattern)
            .map(|pos| score_pos(haystack.len(), pattern.len(), pos));
    }

    // 纯 ASCII 查询零分配快路径
    if pattern_lower.is_ascii() {
        return find_bytes_ascii_ci(haystack.as_bytes(), pattern_lower.as_bytes())
            .map(|pos| score_pos(haystack.len(), pattern_lower.len(), pos));
    }

    let hay_lower = haystack.to_lowercase();
    hay_lower
        .find(pattern_lower)
        .map(|pos| score_pos(hay_lower.len(), pattern_lower.len(), pos))
}

#[inline]
fn score_pos(hay_len: usize, needle_len: usize, pos: usize) -> i32 {
    if hay_len == needle_len {
        920
    } else if pos == 0 {
        760 - (hay_len as i32).min(120)
    } else {
        540 - (pos as i32 * 4).min(160)
    }
}

/// 线性时间双指针通配符匹配（支持 `*` 任意长度字符与 `?` 单个 Unicode 字符，绝不指数回溯）
pub fn wildcard_match(pattern: &str, text: &str, case_sensitive: bool) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let txt: Vec<char> = if case_sensitive {
        text.chars().collect()
    } else {
        text.to_lowercase().chars().collect()
    };

    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < txt.len() {
        if pi < pat.len() && (pat[pi] == '?' || pat[pi] == txt[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == '*' {
        pi += 1;
    }
    pi == pat.len()
}

/// 全字匹配（`ww:`）：命中范围前后必须是非单词字符或字符串起止边界
pub fn find_whole_word(needle: &str, haystack: &str, case_sensitive: bool) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    let hay_owned;
    let hay: &str = if case_sensitive {
        haystack
    } else {
        hay_owned = haystack.to_lowercase();
        &hay_owned
    };

    let mut search_from = 0usize;
    while let Some(rel) = hay[search_from..].find(needle) {
        let start = search_from + rel;
        let end = start + needle.len();
        let left_ok = hay[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_word_char(c));
        let right_ok = hay[end..].chars().next().is_none_or(|c| !is_word_char(c));
        if left_ok && right_ok {
            return Some(start);
        }
        let step = hay[start..].chars().next().map_or(1, char::len_utf8);
        search_from = start + step;
    }
    None
}

#[inline]
fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn extract_ext_lower(name: &str) -> Option<String> {
    let dot = name.rfind('.')?;
    let ext = &name[dot + 1..];
    if ext.is_empty() || ext.len() > 16 {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

fn is_binary_ext(name: &str) -> bool {
    let Some(ext) = extract_ext_lower(name) else {
        return false;
    };
    matches!(
        ext.as_str(),
        "exe"
            | "dll"
            | "sys"
            | "pdb"
            | "lib"
            | "obj"
            | "o"
            | "a"
            | "so"
            | "rlib"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "bmp"
            | "webp"
            | "ico"
            | "mp4"
            | "mkv"
            | "avi"
            | "mov"
            | "mp3"
            | "wav"
            | "flac"
            | "zip"
            | "7z"
            | "rar"
            | "gz"
            | "tar"
            | "xz"
            | "zst"
            | "iso"
            | "pdf"
            | "zidx"
            | "zdict"
            | "db"
            | "sqlite"
            | "woff"
            | "woff2"
            | "ttf"
            | "otf"
    )
}

/// 64 KB 流式块读文件内容检索（带跨块重叠区、取消令牌与大小写不敏感支持）
fn scan_file_content(
    path: &Path,
    needle: &str,
    needle_lower: &str,
    case_sensitive: bool,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> bool {
    if needle.is_empty() {
        return true;
    }
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    if let Ok(md) = file.metadata()
        && md.len() > MAX_CONTENT_FILE_BYTES
    {
        return false;
    }

    let pat_bytes = if case_sensitive {
        needle.as_bytes()
    } else {
        needle_lower.as_bytes()
    };
    let finder = if case_sensitive || !pat_bytes.iter().any(|b| b.is_ascii_alphabetic()) {
        Some(memmem::Finder::new(pat_bytes))
    } else {
        None
    };

    let overlap = pat_bytes.len().saturating_sub(1).min(4096);
    let mut buf = vec![0u8; CONTENT_CHUNK_BYTES + overlap];
    let mut carry = 0usize;

    loop {
        if is_cancelled() {
            return false;
        }
        let Ok(n) = file.read(&mut buf[carry..carry + CONTENT_CHUNK_BYTES]) else {
            return false;
        };
        if n == 0 {
            return false;
        }
        let valid_len = carry + n;
        let valid = &buf[..valid_len];
        // 首块检测到明显 NUL 字节（非 UTF-16 BOM）时视作二进制文件立即跳过
        if carry == 0
            && !valid.starts_with(&[0xFF, 0xFE])
            && valid.iter().take(512).any(|&b| b == 0)
        {
            return false;
        }

        let matched = if let Some(ref f) = finder {
            f.find(valid).is_some()
        } else if pat_bytes.is_ascii() {
            find_bytes_ascii_ci(valid, pat_bytes).is_some()
        } else {
            String::from_utf8_lossy(valid)
                .to_lowercase()
                .contains(needle_lower)
        };
        if matched {
            return true;
        }

        if overlap > 0 && valid_len >= overlap {
            buf.copy_within(valid_len - overlap..valid_len, 0);
            carry = overlap;
        } else {
            carry = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::query::parse_query;
    use std::fs;

    const NOW: i64 = 1_796_320_000;
    const TZ8: i64 = 8 * 3600;

    #[test]
    fn wildcard_and_whole_word_should_match_accurately() {
        assert!(wildcard_match("report_*.pdf", "report_2026_q4.pdf", false));
        assert!(wildcard_match("a?c.txt", "abc.txt", false));
        assert!(!wildcard_match("a?c.txt", "abbc.txt", false));

        assert!(find_whole_word("main", "src/main.rs", false).is_some());
        assert!(find_whole_word("main", "domain.rs", false).is_none());
        assert!(find_whole_word("Main", "src/main.rs", true).is_none());
    }

    #[test]
    fn ast_eval_should_support_all_six_capabilities_including_content_and_pinyin() {
        let dir = std::env::temp_dir().join(format!("zephbar_query_eval_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let nested = dir.join("nested_proj");
        fs::create_dir_all(&nested).unwrap();
        let file_path = nested.join("闪念_report_2026.md");
        fs::write(&file_path, "ZephBar 液态玻璃架构说明：Hello World").unwrap();

        let meta = FileMetaView {
            name: "闪念_report_2026.md",
            is_dir: false,
            mtime_sec: NOW as u32,
            ctime_sec: NOW as u32,
            file_size: 46,
        };
        let budget = ContentScanBudget::new();
        let ctx = EvalContext {
            is_cancelled: &|| false,
            content_budget: &budget,
        };
        let p_str = file_path.display().to_string();

        // 1. 宏 + 扩展名 + 时间 + 体积 + 拼音首字母 + 全文内容组合
        let q1 = parse_query(
            "doc: ext:md;txt dm:today size:>10b pinyin:sn content:\"Hello World\"",
            NOW,
            TZ8,
        )
        .unwrap();
        assert!(evaluate_query(&q1.expr, meta, &ctx, || Some(p_str.clone())).matched);

        // 2. 全拼匹配 `pinyin:shannian` + 路径匹配 `path:nested_proj` + NOT 排除 `!target`
        let q2 = parse_query("pinyin:shannian path:nested_proj !target", NOW, TZ8).unwrap();
        assert!(evaluate_query(&q2.expr, meta, &ctx, || Some(p_str.clone())).matched);

        // 3. 正则 + 区分大小写
        let q3 = parse_query(r"case:regex:report_\d{4}\.md$", NOW, TZ8).unwrap();
        assert!(evaluate_query(&q3.expr, meta, &ctx, || Some(p_str.clone())).matched);
        let q4 = parse_query(r"case:regex:REPORT_\d{4}\.md$", NOW, TZ8).unwrap();
        assert!(!evaluate_query(&q4.expr, meta, &ctx, || Some(p_str.clone())).matched);

        // 4. `empty:` 排除非空文件
        let q5 = parse_query("empty:", NOW, TZ8).unwrap();
        assert!(!evaluate_query(&q5.expr, meta, &ctx, || Some(p_str.clone())).matched);

        let _ = fs::remove_dir_all(&dir);
    }
}
