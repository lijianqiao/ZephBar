//! 结构化查询词法分析器、递归下降 AST 解析器与基于代价的查询重排优化器（Pure Safe Rust）
//!
//! 实现流程：
//! 1. 词法切分：精确区分独立分组符 `<...>` / `(...)` 与 `size:>10mb` / `dm:<2026-12-01` 中的比较符，
//!    支持双引号短语（含 `content:"hello world"` 附着前缀）、`|`、前置 `!`；
//! 2. 语法解析：遵循 `NOT (!)` > `AND (空格)` > `OR (|)` 优先级构建 `QueryExpr` AST，支持任意嵌套分组；
//! 3. 代价重排：将合取/析取子节点按 `Cost 0 (元数据/宏/ext) < Cost 1 (文件名/通配/正则/拼音) < Cost 2 (path:) < Cost 3 (content:)` 重排。

use regex_lite::{Regex, RegexBuilder};

use crate::core::devtools::parse_datetime_to_unix;

/// 内置文件类型宏（Preset Macros）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileMacro {
    Doc,
    Image,
    Video,
    Audio,
    Zip,
    Exe,
}

impl FileMacro {
    pub const fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Doc => &[
                "doc", "docx", "pdf", "txt", "md", "markdown", "rtf", "xls", "xlsx", "csv", "ppt",
                "pptx", "odt", "ods", "odp", "epub", "wps", "et", "dps",
            ],
            Self::Image => &[
                "png", "jpg", "jpeg", "gif", "bmp", "webp", "svg", "ico", "tif", "tiff", "heic",
                "heif", "avif", "psd", "raw",
            ],
            Self::Video => &[
                "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "ts", "mpg", "mpeg",
                "rmvb",
            ],
            Self::Audio => &[
                "mp3", "wav", "flac", "aac", "ogg", "m4a", "wma", "opus", "ape", "alac",
            ],
            Self::Zip => &[
                "zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "xz", "zst", "cab", "iso",
            ],
            Self::Exe => &["exe", "msi", "bat", "cmd", "ps1", "com", "msix", "appx"],
        }
    }

    pub fn matches_ext(self, ext_lower: &str) -> bool {
        self.extensions().contains(&ext_lower)
    }

    /// 供 Everything IPC 后端转译为原生 `ext:...` 查询
    pub fn to_everything_ext(self) -> String {
        format!("ext:{}", self.extensions().join(";"))
    }
}

/// 文本匹配修饰符（可自由叠加，如 `case:ww:Main`）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextModifiers {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub pinyin: bool,
}

/// 文件体积比较谓词（单位：字节）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizePredicate {
    Eq(u64),
    Gt(u64),
    Ge(u64),
    Lt(u64),
    Le(u64),
    Range(u64, u64),
}

impl SizePredicate {
    #[inline]
    pub const fn matches(self, size: u64) -> bool {
        match self {
            Self::Eq(v) => size == v,
            Self::Gt(v) => size > v,
            Self::Ge(v) => size >= v,
            Self::Lt(v) => size < v,
            Self::Le(v) => size <= v,
            Self::Range(lo, hi) => size >= lo && size <= hi,
        }
    }
}

/// 文件时间戳比较谓词（单位：Unix 秒）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimePredicate {
    Gt(i64),
    Ge(i64),
    Lt(i64),
    Le(i64),
    Range(i64, i64),
}

impl TimePredicate {
    #[inline]
    pub const fn matches(self, ts: i64) -> bool {
        if ts <= 0 {
            return false;
        }
        match self {
            Self::Gt(v) => ts > v,
            Self::Ge(v) => ts >= v,
            Self::Lt(v) => ts < v,
            Self::Le(v) => ts <= v,
            Self::Range(lo, hi) => ts >= lo && ts <= hi,
        }
    }
}

/// 单个原子过滤条件
#[derive(Debug, Clone)]
pub enum QueryTerm {
    /// `folder:` (`true`) 或 `file:` (`false`)
    IsFolder(bool),
    /// 预设文件类型宏（`doc:`/`img:`/`video:`/`audio:`/`zip:`/`exe:`）
    Macro(FileMacro),
    /// 精确扩展名集合（如 `ext:rs;py`）
    Ext(Vec<String>),
    /// 文件体积过滤（`size:...` / `empty:`）
    Size(SizePredicate),
    /// 修改时间过滤（`dm:...`）
    ModifiedTime(TimePredicate),
    /// 创建时间过滤（`dc:...`）
    CreatedTime(TimePredicate),
    /// 内存文本/通配符/拼音匹配（可指定匹配完整路径 `path:`）
    Text {
        pattern: String,
        pattern_lower: String,
        has_wildcard: bool,
        match_in_path: bool,
        mods: TextModifiers,
    },
    /// 正则表达式匹配（`regex:...`，可选叠加 `case:` / `path:`）
    Regex { regex: Regex, match_in_path: bool },
    /// 磁盘文件内容全文检索（`content:...`）
    Content {
        needle: String,
        needle_lower: String,
        case_sensitive: bool,
    },
}

/// 结构化查询抽象语法树（AST）
#[derive(Debug, Clone)]
pub enum QueryExpr {
    And(Vec<QueryExpr>),
    Or(Vec<QueryExpr>),
    Not(Box<QueryExpr>),
    Term(QueryTerm),
}

impl QueryExpr {
    /// 计算 AST 节点评估成本（数值越小越优先执行）
    /// - 0..=9：纯内存定长属性（`folder:` / `size:` / `dm:` / `dc:` / `ext:` / 宏）
    /// - 10..=19：内存文件名匹配（字面 < 通配 < 全字 < 正则 < 拼音）
    /// - 20..=29：需沿 `parent_id` 回溯路径的 `path:` 匹配
    /// - 100：需磁盘 I/O 读取文件正文的 `content:` 扫描
    pub fn cost(&self) -> u8 {
        match self {
            Self::Term(t) => t.cost(),
            Self::Not(inner) => inner.cost(),
            Self::And(items) => items.iter().map(Self::cost).max().unwrap_or(0),
            Self::Or(items) => items.iter().map(Self::cost).max().unwrap_or(0),
        }
    }

    pub fn uses_pinyin(&self) -> bool {
        match self {
            Self::Term(QueryTerm::Text { mods, .. }) => mods.pinyin,
            Self::Term(_) => false,
            Self::Not(inner) => inner.uses_pinyin(),
            Self::And(items) | Self::Or(items) => items.iter().any(Self::uses_pinyin),
        }
    }
}

impl QueryTerm {
    pub fn cost(&self) -> u8 {
        match self {
            Self::IsFolder(_) => 0,
            Self::Size(_) => 1,
            Self::ModifiedTime(_) | Self::CreatedTime(_) => 2,
            Self::Ext(_) => 3,
            Self::Macro(_) => 4,
            Self::Text {
                has_wildcard,
                match_in_path,
                mods,
                ..
            } => {
                let base = if *match_in_path { 20 } else { 10 };
                if mods.pinyin {
                    base + 8
                } else if mods.whole_word {
                    base + 4
                } else if *has_wildcard {
                    base + 2
                } else {
                    base
                }
            }
            Self::Regex { match_in_path, .. } => {
                if *match_in_path {
                    26
                } else {
                    16
                }
            }
            Self::Content { .. } => 100,
        }
    }
}

/// 已解析且完成成本重排的查询对象
#[derive(Debug, Clone)]
pub struct CompiledQuery {
    pub raw: String,
    pub expr: QueryExpr,
    /// 若为纯单普通词（无特殊操作符/宏/属性/通配/修饰符），直接保留原词以走 10ms SIMD 快路径
    pub plain_fast_term: Option<String>,
    pub has_content: bool,
    pub uses_pinyin: bool,
}

impl CompiledQuery {
    /// 将查询转译为 Everything IPC 友好字符串（宏自动展开为 `ext:...`）；含 `pinyin:` 时返回 `None` 交由本地引擎处理
    pub fn to_everything_query(&self) -> Option<String> {
        if self.uses_pinyin {
            return None;
        }
        let mut out = self.raw.trim().to_string();
        let macros: &[(&str, FileMacro)] = &[
            ("doc:", FileMacro::Doc),
            ("image:", FileMacro::Image),
            ("img:", FileMacro::Image),
            ("video:", FileMacro::Video),
            ("audio:", FileMacro::Audio),
            ("zip:", FileMacro::Zip),
            ("exe:", FileMacro::Exe),
        ];
        for &(prefix, m) in macros {
            if out.to_ascii_lowercase().contains(prefix) {
                out = replace_ascii_ci_token(&out, prefix, &m.to_everything_ext());
            }
        }
        Some(out)
    }
}

fn replace_ascii_ci_token(src: &str, needle_lower: &str, replacement: &str) -> String {
    let lower = src.to_ascii_lowercase();
    let mut out = String::with_capacity(src.len() + 64);
    let mut cursor = 0;
    while let Some(rel) = lower[cursor..].find(needle_lower) {
        let abs = cursor + rel;
        let boundary_ok = abs == 0
            || matches!(
                src.as_bytes()[abs - 1],
                b' ' | b'\t' | b'(' | b'<' | b'|' | b'!'
            );
        if boundary_ok {
            out.push_str(&src[cursor..abs]);
            out.push_str(replacement);
            // 若紧跟非空词（如 `img:logo`），在展开后补空格确保 Everything 识别为 AND
            let after = abs + needle_lower.len();
            if after < src.len() && !src.as_bytes()[after].is_ascii_whitespace() {
                out.push(' ');
            }
            cursor = after;
        } else {
            out.push_str(&src[cursor..abs + needle_lower.len()]);
            cursor = abs + needle_lower.len();
        }
    }
    out.push_str(&src[cursor..]);
    out
}

/// 快速判断输入串是否包含任意结构化文件查询语法（供全局路由防计算器误触与放行阶段 2）
pub fn has_structured_syntax(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return false;
    }
    if s.contains(['|', '*', '?', '"', '<', '>']) || s.starts_with('!') || s.contains(" !") {
        return true;
    }
    let lower = s.to_ascii_lowercase();
    const PREFIXES: &[&str] = &[
        "doc:", "img:", "image:", "video:", "audio:", "zip:", "exe:", "folder:", "file:", "dm:",
        "dc:", "size:", "empty:", "ext:", "path:", "content:", "regex:", "case:", "ww:", "pinyin:",
    ];
    PREFIXES.iter().any(|p| {
        lower.match_indices(p).any(|(idx, _)| {
            idx == 0
                || matches!(
                    lower.as_bytes()[idx - 1],
                    b' ' | b'\t' | b'(' | b'<' | b'|' | b'!' | b':'
                )
        })
    })
}

/// 解析查询字符串并执行基于成本的 AST 重排优化
pub fn parse_query(raw: &str, now_unix: i64, tz_offset_secs: i64) -> Option<CompiledQuery> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let tokens = tokenize(trimmed);
    if tokens.is_empty() {
        return None;
    }

    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
        now_unix,
        tz_offset_secs,
    };
    let parsed = parser.parse_or()?;
    let optimized = optimize_expr(parsed);

    let plain_fast_term = match &optimized {
        QueryExpr::Term(QueryTerm::Text {
            pattern,
            has_wildcard: false,
            match_in_path: false,
            mods,
            ..
        }) if !mods.case_sensitive && !mods.whole_word && !mods.pinyin => Some(pattern.clone()),
        _ => None,
    };

    let has_content = expr_has_content(&optimized);
    let uses_pinyin = optimized.uses_pinyin();

    Some(CompiledQuery {
        raw: trimmed.to_string(),
        expr: optimized,
        plain_fast_term,
        has_content,
        uses_pinyin,
    })
}

fn expr_has_content(expr: &QueryExpr) -> bool {
    match expr {
        QueryExpr::Term(QueryTerm::Content { .. }) => true,
        QueryExpr::Term(_) => false,
        QueryExpr::Not(inner) => expr_has_content(inner),
        QueryExpr::And(v) | QueryExpr::Or(v) => v.iter().any(expr_has_content),
    }
}

/// 对 AST 递归执行成本重排：扁平化嵌套 `And`/`Or` 并按计算代价严格升序排列
fn optimize_expr(expr: QueryExpr) -> QueryExpr {
    match expr {
        QueryExpr::Not(inner) => QueryExpr::Not(Box::new(optimize_expr(*inner))),
        QueryExpr::And(children) => {
            let mut flat = Vec::with_capacity(children.len());
            for child in children {
                match optimize_expr(child) {
                    QueryExpr::And(sub) => flat.extend(sub),
                    other => flat.push(other),
                }
            }
            if flat.len() == 1 {
                return flat.pop().unwrap();
            }
            // 使用稳定排序，确保同成本项保持用户书写顺序，低成本项（属性/宏）严格先于高成本项（文件名/路径/正文）
            flat.sort_by_key(QueryExpr::cost);
            QueryExpr::And(flat)
        }
        QueryExpr::Or(children) => {
            let mut flat = Vec::with_capacity(children.len());
            for child in children {
                match optimize_expr(child) {
                    QueryExpr::Or(sub) => flat.extend(sub),
                    other => flat.push(other),
                }
            }
            if flat.len() == 1 {
                return flat.pop().unwrap();
            }
            flat.sort_by_key(QueryExpr::cost);
            QueryExpr::Or(flat)
        }
        QueryExpr::Term(t) => QueryExpr::Term(t),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Or,
    Not,
    LParen,
    RParen,
    /// 词元文本及是否由双引号包裹（双引号短语禁止把内部 `*`/`?` 误判或拆分）
    Atom {
        text: String,
        quoted: bool,
    },
}

fn tokenize(input: &str) -> Vec<Token> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut tokens = Vec::new();
    let mut i = 0;
    let mut angle_depth: usize = 0;

    while i < len {
        // 跳过空白
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }

        match bytes[i] {
            b'|' => {
                tokens.push(Token::Or);
                i += 1;
            }
            b'!' => {
                tokens.push(Token::Not);
                i += 1;
            }
            b'(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            b'<' => {
                tokens.push(Token::LParen);
                angle_depth += 1;
                i += 1;
            }
            b'>' if angle_depth > 0 => {
                tokens.push(Token::RParen);
                angle_depth -= 1;
                i += 1;
            }
            b'"' => {
                i += 1;
                let start = i;
                while i < len && bytes[i] != b'"' {
                    i += 1;
                }
                let text = input[start..i].to_string();
                if i < len && bytes[i] == b'"' {
                    i += 1;
                }
                if !text.is_empty() {
                    tokens.push(Token::Atom { text, quoted: true });
                }
            }
            _ => {
                // 扫描普通词元；允许 `key:"含空格值"` 整体作为一个词元，并在 `angle_depth > 0` 时遇到不在 `:` 后的 `>` 停止
                let mut buf = String::new();
                let mut saw_colon = false;
                let mut quoted_val = false;
                while i < len {
                    let b = bytes[i];
                    if b.is_ascii_whitespace() || b == b'|' || b == b')' {
                        break;
                    }
                    if b == b'(' && !saw_colon {
                        break;
                    }
                    if b == b'>' && angle_depth > 0 {
                        // 仅当 `key:>val` 紧跟值字符（如 `size:>10mb`、`dm:>=2026`）时视作比较符；
                        // 像 `<img: | doc:>` 这种冒号后紧跟 `>` 且后面是空白/结束符的情况，必须闭合 `<...>` 分组
                        let is_cmp_op = buf.ends_with(':')
                            && bytes.get(i + 1).is_some_and(|&next| {
                                !next.is_ascii_whitespace()
                                    && next != b'|'
                                    && next != b')'
                                    && next != b'>'
                            });
                        if !is_cmp_op {
                            break;
                        }
                    }
                    if b == b'"' {
                        quoted_val = true;
                        i += 1;
                        let start = i;
                        while i < len && bytes[i] != b'"' {
                            i += 1;
                        }
                        buf.push_str(&input[start..i]);
                        if i < len && bytes[i] == b'"' {
                            i += 1;
                        }
                        continue;
                    }
                    if b == b':' {
                        saw_colon = true;
                    }
                    // 按 UTF-8 字符推进，避免截断多字节中文
                    let ch = input[i..].chars().next().unwrap();
                    buf.push(ch);
                    i += ch.len_utf8();
                }
                if !buf.is_empty() {
                    tokens.push(Token::Atom {
                        text: buf,
                        quoted: quoted_val && !saw_colon,
                    });
                }
            }
        }
    }

    tokens
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    now_unix: i64,
    tz_offset_secs: i64,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<&'a Token> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn parse_or(&mut self) -> Option<QueryExpr> {
        let mut branches = Vec::new();
        if let Some(first) = self.parse_and() {
            branches.push(first);
        }
        while matches!(self.peek(), Some(Token::Or)) {
            self.next();
            if let Some(rhs) = self.parse_and() {
                branches.push(rhs);
            }
        }
        match branches.len() {
            0 => None,
            1 => branches.pop(),
            _ => Some(QueryExpr::Or(branches)),
        }
    }

    fn parse_and(&mut self) -> Option<QueryExpr> {
        let mut factors = Vec::new();
        while let Some(tok) = self.peek() {
            if matches!(tok, Token::Or | Token::RParen) {
                break;
            }
            if let Some(node) = self.parse_not() {
                factors.push(node);
            } else {
                break;
            }
        }
        match factors.len() {
            0 => None,
            1 => factors.pop(),
            _ => Some(QueryExpr::And(factors)),
        }
    }

    fn parse_not(&mut self) -> Option<QueryExpr> {
        if matches!(self.peek(), Some(Token::Not)) {
            self.next();
            let inner = self.parse_not()?;
            return Some(QueryExpr::Not(Box::new(inner)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Option<QueryExpr> {
        match self.next()? {
            Token::LParen => {
                let inner = self.parse_or();
                if matches!(self.peek(), Some(Token::RParen)) {
                    self.next();
                }
                inner
            }
            Token::Atom { text, quoted } => {
                if *quoted {
                    Some(make_text_expr(text, false, TextModifiers::default(), true))
                } else {
                    self.parse_atom(text)
                }
            }
            Token::Or | Token::RParen | Token::Not => None,
        }
    }

    /// 解析单个原子词元：依次识别叠加修饰符（`case:`/`ww:`/`pinyin:`/`path:`）、宏、元数据键值对与 `regex:`
    fn parse_atom(&self, raw: &str) -> Option<QueryExpr> {
        let mut rest = raw;
        let mut mods = TextModifiers::default();
        let mut match_in_path = false;
        let mut prefix_terms: Vec<QueryExpr> = Vec::new();

        while let Some(colon_idx) = rest.find(':') {
            let key = &rest[..colon_idx];
            let val = &rest[colon_idx + 1..];
            let key_lower = key.to_ascii_lowercase();

            match key_lower.as_str() {
                // 可叠加修饰符
                "case" => {
                    mods.case_sensitive = true;
                    rest = val;
                    continue;
                }
                "ww" => {
                    mods.whole_word = true;
                    rest = val;
                    continue;
                }
                "pinyin" | "py" => {
                    mods.pinyin = true;
                    rest = val;
                    continue;
                }
                "path" => {
                    match_in_path = true;
                    rest = val;
                    continue;
                }
                // 文件类型宏（支持独立 `img:` 或附着 `img:logo`）
                "doc" => {
                    prefix_terms.push(QueryExpr::Term(QueryTerm::Macro(FileMacro::Doc)));
                    rest = val;
                    continue;
                }
                "img" | "image" | "pic" => {
                    prefix_terms.push(QueryExpr::Term(QueryTerm::Macro(FileMacro::Image)));
                    rest = val;
                    continue;
                }
                "video" => {
                    prefix_terms.push(QueryExpr::Term(QueryTerm::Macro(FileMacro::Video)));
                    rest = val;
                    continue;
                }
                "audio" => {
                    prefix_terms.push(QueryExpr::Term(QueryTerm::Macro(FileMacro::Audio)));
                    rest = val;
                    continue;
                }
                "zip" => {
                    prefix_terms.push(QueryExpr::Term(QueryTerm::Macro(FileMacro::Zip)));
                    rest = val;
                    continue;
                }
                "exe" => {
                    prefix_terms.push(QueryExpr::Term(QueryTerm::Macro(FileMacro::Exe)));
                    rest = val;
                    continue;
                }
                "folder" | "dir" => {
                    prefix_terms.push(QueryExpr::Term(QueryTerm::IsFolder(true)));
                    rest = val;
                    continue;
                }
                "file" => {
                    prefix_terms.push(QueryExpr::Term(QueryTerm::IsFolder(false)));
                    rest = val;
                    continue;
                }
                "empty" => {
                    prefix_terms.push(QueryExpr::Term(QueryTerm::IsFolder(false)));
                    prefix_terms.push(QueryExpr::Term(QueryTerm::Size(SizePredicate::Eq(0))));
                    rest = val;
                    continue;
                }
                // 终止性属性过滤（消耗整个剩余 `val`）
                "ext" => {
                    let exts: Vec<String> = val
                        .split([';', ','])
                        .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
                        .filter(|e| !e.is_empty())
                        .collect();
                    if !exts.is_empty() {
                        prefix_terms.push(QueryExpr::Term(QueryTerm::Ext(exts)));
                    }
                    rest = "";
                    break;
                }
                "size" => {
                    if let Some(pred) = parse_size_predicate(val) {
                        prefix_terms.push(QueryExpr::Term(QueryTerm::Size(pred)));
                        rest = "";
                        break;
                    }
                    break;
                }
                "dm" | "datemodified" => {
                    if let Some(pred) =
                        parse_time_predicate(val, self.now_unix, self.tz_offset_secs)
                    {
                        prefix_terms.push(QueryExpr::Term(QueryTerm::ModifiedTime(pred)));
                        rest = "";
                        break;
                    }
                    break;
                }
                "dc" | "datecreated" => {
                    if let Some(pred) =
                        parse_time_predicate(val, self.now_unix, self.tz_offset_secs)
                    {
                        prefix_terms.push(QueryExpr::Term(QueryTerm::CreatedTime(pred)));
                        rest = "";
                        break;
                    }
                    break;
                }
                "regex" => {
                    if !val.is_empty()
                        && let Ok(re) = RegexBuilder::new(val)
                            .case_insensitive(!mods.case_sensitive)
                            .build()
                    {
                        prefix_terms.push(QueryExpr::Term(QueryTerm::Regex {
                            regex: re,
                            match_in_path,
                        }));
                    }
                    rest = "";
                    break;
                }
                "content" => {
                    if !val.is_empty() {
                        prefix_terms.push(QueryExpr::Term(QueryTerm::Content {
                            needle: val.to_string(),
                            needle_lower: val.to_lowercase(),
                            case_sensitive: mods.case_sensitive,
                        }));
                    }
                    rest = "";
                    break;
                }
                _ => break,
            }
        }

        if !rest.is_empty() {
            prefix_terms.push(make_text_expr(rest, match_in_path, mods, false));
        }

        match prefix_terms.len() {
            0 => None,
            1 => prefix_terms.pop(),
            _ => Some(QueryExpr::And(prefix_terms)),
        }
    }
}

fn make_text_expr(
    pattern: &str,
    match_in_path: bool,
    mods: TextModifiers,
    quoted: bool,
) -> QueryExpr {
    let has_wildcard = !quoted && pattern.contains(['*', '?']);
    QueryExpr::Term(QueryTerm::Text {
        pattern: pattern.to_string(),
        pattern_lower: pattern.to_lowercase(),
        has_wildcard,
        match_in_path,
        mods,
    })
}

/// 解析体积过滤条件（如 `>100mb`、`<=512kb`、`10mb..50mb`、`0`、`empty`）
pub fn parse_size_predicate(raw: &str) -> Option<SizePredicate> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    if s == "empty" {
        return Some(SizePredicate::Eq(0));
    }
    if let Some((a, b)) = s.split_once("..") {
        let lo = parse_size_bytes(a)?;
        let hi = parse_size_bytes(b)?;
        return Some(SizePredicate::Range(lo.min(hi), lo.max(hi)));
    }
    if let Some(rest) = s.strip_prefix(">=") {
        return Some(SizePredicate::Ge(parse_size_bytes(rest)?));
    }
    if let Some(rest) = s.strip_prefix("<=") {
        return Some(SizePredicate::Le(parse_size_bytes(rest)?));
    }
    if let Some(rest) = s.strip_prefix('>') {
        return Some(SizePredicate::Gt(parse_size_bytes(rest)?));
    }
    if let Some(rest) = s.strip_prefix('<') {
        return Some(SizePredicate::Lt(parse_size_bytes(rest)?));
    }
    if let Some(rest) = s.strip_prefix('=') {
        return Some(SizePredicate::Eq(parse_size_bytes(rest)?));
    }
    Some(SizePredicate::Eq(parse_size_bytes(&s)?))
}

fn parse_size_bytes(token: &str) -> Option<u64> {
    let s = token.trim();
    if s.is_empty() {
        return None;
    }
    let split = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let num: f64 = s[..split].parse().ok()?;
    if !num.is_finite() || num < 0.0 {
        return None;
    }
    let unit = s[split..].trim();
    let mult: f64 = match unit {
        "" | "b" | "byte" | "bytes" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" | "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((num * mult).round() as u64)
}

/// 解析时间过滤条件（支持 `today`/`yesterday`/`last7days`/`last30days`、`>YYYY-MM-DD` 与区间 `a..b`）
pub fn parse_time_predicate(
    raw: &str,
    now_unix: i64,
    tz_offset_secs: i64,
) -> Option<TimePredicate> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }

    // 计算当前本地零点对应的 Unix 秒时间戳
    let local_now = now_unix.saturating_add(tz_offset_secs);
    let today_start = local_now - local_now.rem_euclid(86_400) - tz_offset_secs;
    let today_end = today_start + 86_400 - 1;

    match s.as_str() {
        "today" => return Some(TimePredicate::Range(today_start, today_end)),
        "yesterday" => {
            return Some(TimePredicate::Range(today_start - 86_400, today_start - 1));
        }
        "last7days" | "7d" | "past7days" | "thisweek" => {
            return Some(TimePredicate::Ge(now_unix - 7 * 86_400));
        }
        "last30days" | "30d" | "past30days" | "thismonth" => {
            return Some(TimePredicate::Ge(now_unix - 30 * 86_400));
        }
        _ => {}
    }

    if let Some((a, b)) = s.split_once("..") {
        let start = parse_datetime_to_unix(a, tz_offset_secs)?;
        let end_base = parse_datetime_to_unix(b, tz_offset_secs)?;
        // 若右边界只写了日期（无时分秒），自动包含当天 23:59:59
        let end = if b.contains(':') {
            end_base
        } else {
            end_base + 86_400 - 1
        };
        return Some(TimePredicate::Range(start.min(end), start.max(end)));
    }
    if let Some(rest) = s.strip_prefix(">=") {
        return Some(TimePredicate::Ge(parse_datetime_to_unix(
            rest,
            tz_offset_secs,
        )?));
    }
    if let Some(rest) = s.strip_prefix("<=") {
        let base = parse_datetime_to_unix(rest, tz_offset_secs)?;
        let end = if rest.contains(':') {
            base
        } else {
            base + 86_400 - 1
        };
        return Some(TimePredicate::Le(end));
    }
    if let Some(rest) = s.strip_prefix('>') {
        let base = parse_datetime_to_unix(rest, tz_offset_secs)?;
        let bound = if rest.contains(':') {
            base
        } else {
            base + 86_400 - 1
        };
        return Some(TimePredicate::Gt(bound));
    }
    if let Some(rest) = s.strip_prefix('<') {
        return Some(TimePredicate::Lt(parse_datetime_to_unix(
            rest,
            tz_offset_secs,
        )?));
    }

    // 单一日期（如 `dm:2026-12-01`）：匹配整天
    let day_start = parse_datetime_to_unix(&s, tz_offset_secs)?;
    Some(TimePredicate::Range(day_start, day_start + 86_400 - 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_796_320_000; // 2026-12-04
    const TZ8: i64 = 8 * 3600;

    #[test]
    fn parser_should_handle_boolean_precedence_groups_and_quotes() {
        let q = parse_query(r#"<*.rs | *.toml> !target "my report""#, NOW, TZ8).unwrap();
        assert!(q.plain_fast_term.is_none());
        match &q.expr {
            QueryExpr::And(items) => assert_eq!(items.len(), 3),
            other => panic!("expected And, got {other:?}"),
        }

        // `a b | c` 应解析为 `Or([And([a, b]), c])`
        let prec = parse_query("rust cargo | toml", NOW, TZ8).unwrap();
        assert!(matches!(prec.expr, QueryExpr::Or(ref v) if v.len() == 2));

        // 纯单普通词保留 SIMD 快路径
        let plain = parse_query("zephbar", NOW, TZ8).unwrap();
        assert_eq!(plain.plain_fast_term.as_deref(), Some("zephbar"));
    }

    #[test]
    fn optimizer_should_reorder_terms_strictly_by_cost() {
        // 故意按最昂贵到最便宜倒序书写：content -> path -> pinyin -> wildcard -> ext -> dm -> size
        let q = parse_query(
            "content:ZephBar path:src pinyin:sn report_*.pdf ext:rs;pdf dm:today size:>10kb",
            NOW,
            TZ8,
        )
        .unwrap();
        let QueryExpr::And(items) = &q.expr else {
            panic!("expected flattened And");
        };
        assert_eq!(items.len(), 7);
        let costs: Vec<u8> = items.iter().map(QueryExpr::cost).collect();
        for pair in costs.windows(2) {
            assert!(pair[0] <= pair[1], "查询重排未满足代价升序: {costs:?}");
        }
        assert!(matches!(items[0], QueryExpr::Term(QueryTerm::Size(_))));
        assert!(matches!(
            items.last(),
            Some(QueryExpr::Term(QueryTerm::Content { .. }))
        ));
    }

    #[test]
    fn size_and_time_predicates_and_angle_groups_should_not_conflict() {
        // `<` 分组与 `size:>10mb` / `dm:<2026-12-01` 同行共存绝不歧义
        let q = parse_query(
            "<img: | doc:> size:>10mb dm:2026-11-01..2026-12-01",
            NOW,
            TZ8,
        )
        .unwrap();
        assert!(q.plain_fast_term.is_none());
        assert!(matches!(&q.expr, QueryExpr::And(items) if items.len() == 3));
        assert!(matches!(
            parse_size_predicate("10mb..50mb"),
            Some(SizePredicate::Range(10_485_760, 52_428_800))
        ));
        assert!(matches!(
            parse_time_predicate("today", NOW, TZ8),
            Some(TimePredicate::Range(a, b)) if b - a == 86_399
        ));
    }
}
