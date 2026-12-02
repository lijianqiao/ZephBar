//! 双模翻译引擎（外置 `ZDCT` 紧凑 `mmap` 离线词典 + 免费公共/云端大模型双轨在线翻译）与实时汇率更新
//!
//! 实现流程：
//! 1. **离线极速词典 (`en_zh.zdict`)**：
//!    - 定义紧凑只读排序索引格式 `ZDCT`（64B Header + `u32` 偏移表 + 连续 UTF-8 `word\tphonetic\tmeaning` 池），
//!      通过 `memmap2::Mmap` 按需二分查找，实现 0ms 离线出音标与释义且零内存常驻；
//!    - 若磁盘尚无词典文件，自动将精简开发高频种子词表写出初始 `en_zh.zdict`，用户也可替换为更大外部词库；
//! 2. **双轨异步在线长句翻译**：
//!    - **免费免 Key 轨道**：优先使用 Microsoft Edge 免费翻译端点（短期匿名令牌内存缓存），失败自动回退至 MyMemory 官方公开 API；
//!    - **云端自定义轨道**：支持 OpenAI 兼容大模型（DeepSeek/通义/OpenAI/Ollama 等）与 DeepL，API Key 仅存 Windows 凭据管理器；
//!    - 默认 `auto` 模式下，配置了 API Key 自动走云端，未配置自动走免费公共接口，也可在设置中手动锁定；
//! 3. **免费公开汇率缓存更新**：
//!    - 请求 `open.er-api.com/v6/latest/USD`，写入 `%LOCALAPPDATA%\ZephBar\cache\rates.json` 供计算器使用。

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use memmap2::Mmap;
use serde_json::{Value, json};

use crate::core::calc::RateTable;
use crate::core::quick_note::current_local_timestamp;
use crate::error::{ZephError, ZephResult};
use crate::platform::credential::load_translate_api_key;
use crate::platform::http::http_request;

const ZDCT_MAGIC: &[u8; 4] = b"ZDCT";
const ZDCT_VERSION: u16 = 1;
const ZDCT_HEADER_SIZE: usize = 64;

/// 词典命中结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictEntry {
    pub word: String,
    pub phonetic: String,
    pub meaning: String,
}

/// 外置 `mmap` 离线词典
pub struct OfflineDictionary {
    mmap: Mmap,
    entry_count: usize,
    offsets_base: usize,
    pool_base: usize,
}

impl OfflineDictionary {
    /// 打开或自动生成初始高频开发词汇 `en_zh.zdict`
    pub fn open_or_seed(path: &Path) -> ZephResult<Self> {
        if !path.is_file() {
            write_seed_dictionary(path)?;
        }
        Self::open(path)
    }

    pub fn open(path: &Path) -> ZephResult<Self> {
        let file = File::open(path)
            .map_err(|e| ZephError::Init(format!("打开离线词典 {} 失败: {e}", path.display())))?;
        // SAFETY: 词典文件为只读映射，不会在运行中被局部覆写。
        let mmap = unsafe { Mmap::map(&file) }
            .map_err(|e| ZephError::Init(format!("映射离线词典失败: {e}")))?;

        if mmap.len() < ZDCT_HEADER_SIZE || &mmap[0..4] != ZDCT_MAGIC {
            return Err(ZephError::Init("无效的 ZDCT 词典文件".to_string()));
        }
        let version = u16::from_le_bytes([mmap[4], mmap[5]]);
        if version != ZDCT_VERSION {
            return Err(ZephError::Init(format!("不支持的词典版本: {version}")));
        }

        let entry_count = u32::from_le_bytes([mmap[8], mmap[9], mmap[10], mmap[11]]) as usize;
        let offsets_base = ZDCT_HEADER_SIZE;
        let pool_base = offsets_base + (entry_count + 1) * 4;
        if mmap.len() < pool_base {
            return Err(ZDCT_HEADER_SIZE_ERR());
        }

        Ok(Self {
            mmap,
            entry_count,
            offsets_base,
            pool_base,
        })
    }

    /// 0ms 二分精确查词，若无精确命中则尝试前缀最接近词条（最多 3 条）
    pub fn lookup(&self, query: &str, max_prefix_hits: usize) -> Vec<DictEntry> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() || self.entry_count == 0 {
            return Vec::new();
        }

        let idx_res = self.binary_search(&q);
        match idx_res {
            Ok(idx) => self.read_entry(idx).into_iter().collect(),
            Err(insert_pos) => {
                let mut out = Vec::new();
                for idx in insert_pos..(insert_pos + max_prefix_hits).min(self.entry_count) {
                    if let Some(entry) = self.read_entry(idx) {
                        if entry.word.starts_with(&q) {
                            out.push(entry);
                        } else {
                            break;
                        }
                    }
                }
                out
            }
        }
    }

    fn binary_search(&self, q: &str) -> Result<usize, usize> {
        let mut lo = 0usize;
        let mut hi = self.entry_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let Some(word) = self.read_word(mid) else {
                return Err(lo);
            };
            match word.cmp(q) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Ok(mid),
            }
        }
        Err(lo)
    }

    fn read_slice(&self, idx: usize) -> Option<&str> {
        if idx >= self.entry_count {
            return None;
        }
        let off_pos = self.offsets_base + idx * 4;
        let start = u32::from_le_bytes(self.mmap[off_pos..off_pos + 4].try_into().ok()?) as usize;
        let end = u32::from_le_bytes(self.mmap[off_pos + 4..off_pos + 8].try_into().ok()?) as usize;
        let abs_start = self.pool_base.checked_add(start)?;
        let abs_end = self.pool_base.checked_add(end)?;
        if abs_end > self.mmap.len() || abs_start > abs_end {
            return None;
        }
        std::str::from_utf8(&self.mmap[abs_start..abs_end]).ok()
    }

    fn read_word(&self, idx: usize) -> Option<&str> {
        let line = self.read_slice(idx)?;
        Some(line.split('\t').next().unwrap_or(line))
    }

    fn read_entry(&self, idx: usize) -> Option<DictEntry> {
        let line = self.read_slice(idx)?;
        let mut parts = line.splitn(3, '\t');
        let word = parts.next()?.to_string();
        let phonetic = parts.next().unwrap_or_default().to_string();
        let meaning = parts.next().unwrap_or_default().to_string();
        Some(DictEntry {
            word,
            phonetic,
            meaning,
        })
    }
}

#[allow(non_snake_case)]
fn ZDCT_HEADER_SIZE_ERR() -> ZephError {
    ZephError::Init("ZDCT 词典头部偏移越界".to_string())
}

/// 将 `(word, phonetic, meaning)` 集合按字母序排序并原子写入 `ZDCT` 文件
pub fn build_zdict_file(path: &Path, entries: &[(&str, &str, &str)]) -> ZephResult<()> {
    let mut sorted: Vec<(String, &str, &str)> = entries
        .iter()
        .map(|&(w, p, m)| (w.trim().to_ascii_lowercase(), p.trim(), m.trim()))
        .filter(|(w, _, _)| !w.is_empty())
        .collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    sorted.dedup_by(|a, b| a.0 == b.0);

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| ZephError::Init(format!("创建词典目录失败: {e}")))?;
    }

    let mut offsets: Vec<u32> = Vec::with_capacity(sorted.len() + 1);
    let mut pool = Vec::new();
    for (w, p, m) in &sorted {
        offsets.push(pool.len() as u32);
        pool.extend_from_slice(w.as_bytes());
        pool.push(b'\t');
        pool.extend_from_slice(p.as_bytes());
        pool.push(b'\t');
        pool.extend_from_slice(m.as_bytes());
    }
    offsets.push(pool.len() as u32);

    let mut header = [0u8; ZDCT_HEADER_SIZE];
    header[0..4].copy_from_slice(ZDCT_MAGIC);
    header[4..6].copy_from_slice(&ZDCT_VERSION.to_le_bytes());
    header[8..12].copy_from_slice(&(sorted.len() as u32).to_le_bytes());

    let tmp = path.with_extension("zdict.tmp");
    {
        let mut f =
            File::create(&tmp).map_err(|e| ZephError::Init(format!("创建临时词典失败: {e}")))?;
        f.write_all(&header)
            .map_err(|e| ZephError::Init(format!("写词典头失败: {e}")))?;
        for off in offsets {
            f.write_all(&off.to_le_bytes())
                .map_err(|e| ZephError::Init(format!("写词典偏移失败: {e}")))?;
        }
        f.write_all(&pool)
            .and_then(|_| f.sync_all())
            .map_err(|e| ZephError::Init(format!("写词典数据失败: {e}")))?;
    }
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path).map_err(|e| ZephError::Init(format!("替换词典失败: {e}")))?;
    Ok(())
}

/// 在线翻译返回结果（附带实际命中的来源引擎标签）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnlineTranslation {
    pub text: String,
    pub engine_label: String,
}

/// 翻译路由决策结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslateRoute {
    FreePublic,
    CloudApi,
}

/// 根据配置模式与凭据状态决定本轮走免费公共接口还是云端 API
pub fn resolve_translate_route(mode: &str, has_api_key: bool, api_url: &str) -> TranslateRoute {
    match mode.trim().to_ascii_lowercase().as_str() {
        "free" => TranslateRoute::FreePublic,
        "cloud" => TranslateRoute::CloudApi,
        _ => {
            if has_api_key && !api_url.trim().is_empty() {
                TranslateRoute::CloudApi
            } else {
                TranslateRoute::FreePublic
            }
        }
    }
}

/// 发起双轨在线长句翻译（由 IO 线程调用，自动按 `mode` 在免费公共接口与云端 API 之间择优）
pub fn translate_online(
    text: &str,
    mode: &str,
    provider: &str,
    api_url: &str,
    model: &str,
) -> ZephResult<OnlineTranslation> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(ZephError::Init("翻译内容为空".to_string()));
    }

    let is_cjk = trimmed
        .chars()
        .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));

    let maybe_key = load_translate_api_key();
    match resolve_translate_route(mode, maybe_key.is_some(), api_url) {
        TranslateRoute::FreePublic => translate_free_public(trimmed, is_cjk),
        TranslateRoute::CloudApi => {
            let Some(api_key) = maybe_key else {
                return Err(ZephError::Init(
                    "当前已锁定云端翻译，请先在设置中导入 API Key 或切回自动/免费模式".to_string(),
                ));
            };
            translate_cloud_api(trimmed, is_cjk, provider, api_url, model, &api_key)
        }
    }
}

fn translate_free_public(text: &str, is_cjk: bool) -> ZephResult<OnlineTranslation> {
    match translate_via_edge_free(text, is_cjk) {
        Ok(res) => Ok(res),
        Err(edge_err) => translate_via_mymemory(text, is_cjk).map_err(|mm_err| {
            ZephError::Init(format!("免费翻译均不可用（{edge_err} / {mm_err}）"))
        }),
    }
}

fn edge_token_cache() -> &'static Mutex<Option<(String, Instant)>> {
    static CACHE: OnceLock<Mutex<Option<(String, Instant)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn fetch_edge_auth_token(force_refresh: bool) -> ZephResult<String> {
    if !force_refresh
        && let Ok(guard) = edge_token_cache().lock()
        && let Some((tok, ts)) = guard.as_ref()
        && ts.elapsed() < Duration::from_secs(480)
    {
        return Ok(tok.clone());
    }

    let resp = http_request(
        "GET",
        "https://edge.microsoft.com/translate/auth",
        &[],
        None,
        6000,
    )?;
    if resp.status >= 400 {
        return Err(ZephError::Init(format!("Edge Auth HTTP {}", resp.status)));
    }
    let token = resp.body.trim().to_string();
    if token.is_empty() {
        return Err(ZephError::Init("Edge 认证令牌为空".to_string()));
    }
    if let Ok(mut guard) = edge_token_cache().lock() {
        *guard = Some((token.clone(), Instant::now()));
    }
    Ok(token)
}

fn translate_via_edge_free(text: &str, is_cjk: bool) -> ZephResult<OnlineTranslation> {
    let target = if is_cjk { "en" } else { "zh-Hans" };
    let url = format!(
        "https://api-edge.cognitive.microsofttranslator.com/translate?api-version=3.0&to={target}"
    );
    let payload = json!([{ "Text": text }]).to_string();

    for attempt in 0..2 {
        let token = fetch_edge_auth_token(attempt > 0)?;
        let auth = format!("Bearer {token}");
        let resp = http_request(
            "POST",
            &url,
            &[
                ("Authorization", &auth),
                ("Content-Type", "application/json"),
            ],
            Some(payload.as_bytes()),
            8000,
        )?;
        if (resp.status == 401 || resp.status == 403) && attempt == 0 {
            continue;
        }
        if resp.status >= 400 {
            return Err(ZephError::Init(format!("Edge HTTP {}", resp.status)));
        }
        let translated = parse_edge_response(&resp.body)?;
        return Ok(OnlineTranslation {
            text: translated,
            engine_label: "免费翻译 · Edge".to_string(),
        });
    }

    Err(ZephError::Init("Edge 令牌鉴权失败".to_string()))
}

fn translate_via_mymemory(text: &str, is_cjk: bool) -> ZephResult<OnlineTranslation> {
    let langpair = if is_cjk { "zh-CN|en" } else { "en|zh-CN" };
    let url = format!(
        "https://api.mymemory.translated.net/get?q={}&langpair={}",
        percent_encode(text),
        percent_encode(langpair)
    );
    let resp = http_request("GET", &url, &[], None, 8000)?;
    if resp.status >= 400 {
        return Err(ZephError::Init(format!("MyMemory HTTP {}", resp.status)));
    }
    let translated = parse_mymemory_response(&resp.body)?;
    Ok(OnlineTranslation {
        text: translated,
        engine_label: "免费翻译 · MyMemory".to_string(),
    })
}

fn translate_cloud_api(
    trimmed: &str,
    is_cjk: bool,
    provider: &str,
    api_url: &str,
    model: &str,
    api_key: &str,
) -> ZephResult<OnlineTranslation> {
    if api_url.trim().is_empty() {
        return Err(ZephError::Init("未配置在线翻译 API 地址".to_string()));
    }

    if provider.eq_ignore_ascii_case("deepl") {
        let target_lang = if is_cjk { "EN" } else { "ZH" };
        let payload = json!({
            "text": [trimmed],
            "target_lang": target_lang
        })
        .to_string();
        let auth = format!("DeepL-Auth-Key {api_key}");
        let resp = http_request(
            "POST",
            api_url,
            &[
                ("Authorization", &auth),
                ("Content-Type", "application/json"),
            ],
            Some(payload.as_bytes()),
            8000,
        )?;
        if resp.status >= 400 {
            return Err(ZephError::Init(format!("DeepL HTTP {}", resp.status)));
        }
        return Ok(OnlineTranslation {
            text: parse_deepl_response(&resp.body)?,
            engine_label: "云端翻译 · DeepL".to_string(),
        });
    }

    // 默认按 OpenAI 兼容 Chat Completions 协议请求
    let sys_prompt = if is_cjk {
        "Translate the user's Chinese text into natural, concise English. Output only the translation."
    } else {
        "将用户输入精准简洁地翻译为简体中文，只输出译文。"
    };
    let payload = json!({
        "model": model,
        "temperature": 0.2,
        "messages": [
            {"role": "system", "content": sys_prompt},
            {"role": "user", "content": trimmed}
        ]
    })
    .to_string();
    let auth = format!("Bearer {api_key}");
    let resp = http_request(
        "POST",
        api_url,
        &[
            ("Authorization", &auth),
            ("Content-Type", "application/json"),
        ],
        Some(payload.as_bytes()),
        10_000,
    )?;
    if resp.status >= 400 {
        return Err(ZephError::Init(format!("翻译接口 HTTP {}", resp.status)));
    }
    Ok(OnlineTranslation {
        text: parse_openai_response(&resp.body)?,
        engine_label: format!("云端大模型 · {model}"),
    })
}

/// 纯 Rust 零依赖 URL 百分号编码（RFC 3986 非保留字符原样保留）
pub fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len() * 2);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

pub fn parse_edge_response(body: &str) -> ZephResult<String> {
    let val: Value = serde_json::from_str(body)
        .map_err(|e| ZephError::Init(format!("解析 Edge 翻译响应失败: {e}")))?;
    val.pointer("/0/translations/0/text")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ZephError::Init("Edge 翻译响应缺少译文".to_string()))
}

pub fn parse_mymemory_response(body: &str) -> ZephResult<String> {
    let val: Value = serde_json::from_str(body)
        .map_err(|e| ZephError::Init(format!("解析 MyMemory 响应失败: {e}")))?;
    let status_ok = match val.get("responseStatus") {
        Some(Value::Number(n)) => n.as_u64() == Some(200),
        Some(Value::String(s)) => s == "200",
        _ => false,
    };
    if !status_ok {
        return Err(ZephError::Init("MyMemory 响应状态非 200".to_string()));
    }
    let raw = val
        .pointer("/responseData/translatedText")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ZephError::Init("MyMemory 响应缺少译文".to_string()))?;
    if raw.contains("QUERY LENGTH LIMIT") {
        return Err(ZephError::Init("文本超过免费接口单次长度上限".to_string()));
    }
    Ok(decode_basic_html_entities(raw))
}

fn decode_basic_html_entities(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// 刷新本地汇率缓存文件 `rates.json`
pub fn refresh_exchange_rates(cache_path: &Path) -> ZephResult<RateTable> {
    let resp = http_request(
        "GET",
        "https://open.er-api.com/v6/latest/USD",
        &[],
        None,
        6000,
    )?;
    if resp.status >= 400 {
        return Err(ZephError::Init(format!("汇率接口 HTTP {}", resp.status)));
    }
    let val: Value = serde_json::from_str(&resp.body)
        .map_err(|e| ZephError::Init(format!("解析汇率 JSON 失败: {e}")))?;
    let rates_obj = val
        .get("rates")
        .and_then(Value::as_object)
        .ok_or_else(|| ZephError::Init("汇率响应缺少 rates 字段".to_string()))?;

    let mut map = HashMap::new();
    for (cur, v) in rates_obj {
        if let Some(num) = v.as_f64() {
            map.insert(cur.to_ascii_uppercase(), num);
        }
    }
    if let Some(&cny) = map.get("CNY") {
        map.insert("RMB".to_string(), cny);
    }

    let date_only = current_local_timestamp()
        .split(' ')
        .next()
        .unwrap_or("2026-12-02")
        .to_string();
    let table = RateTable {
        updated_at: date_only,
        rates_to_usd: map,
    };

    if let Some(parent) = cache_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| ZephError::Init(format!("创建汇率缓存目录失败: {e}")))?;
    }
    let text = serde_json::to_string_pretty(&table)
        .map_err(|e| ZephError::Init(format!("序列化汇率失败: {e}")))?;
    fs::write(cache_path, text).map_err(|e| ZephError::Init(format!("保存汇率缓存失败: {e}")))?;
    Ok(table)
}

pub fn parse_openai_response(body: &str) -> ZephResult<String> {
    let val: Value = serde_json::from_str(body)
        .map_err(|e| ZephError::Init(format!("解析翻译响应失败: {e}")))?;
    val.pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ZephError::Init("翻译响应缺少译文内容".to_string()))
}

pub fn parse_deepl_response(body: &str) -> ZephResult<String> {
    let val: Value = serde_json::from_str(body)
        .map_err(|e| ZephError::Init(format!("解析 DeepL 响应失败: {e}")))?;
    val.pointer("/translations/0/text")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ZephError::Init("DeepL 响应缺少译文".to_string()))
}

fn write_seed_dictionary(path: &Path) -> ZephResult<()> {
    const SEED: &[(&str, &str, &str)] = &[
        ("abstract", "/ˈæbstrækt/", "adj. 抽象的；n. 摘要"),
        ("async", "/əˈsɪŋk/", "adj. 异步的"),
        ("await", "/əˈweɪt/", "v. 等待（异步操作完成）"),
        ("buffer", "/ˈbʌfər/", "n. 缓冲区；v. 缓冲"),
        ("cache", "/kæʃ/", "n. 缓存，高速缓冲存储器"),
        ("callback", "/ˈkɔːlbæk/", "n. 回调函数"),
        ("channel", "/ˈtʃænl/", "n. 通道，信道"),
        ("clipboard", "/ˈklɪpbɔːrd/", "n. 剪贴板"),
        ("closure", "/ˈkləʊʒər/", "n. 闭包"),
        ("compile", "/kəmˈpaɪl/", "v. 编译"),
        ("concurrency", "/kənˈkʌrənsi/", "n. 并发，并发性"),
        ("config", "/kənˈfɪɡ/", "n. 配置"),
        ("context", "/ˈkɒntekst/", "n. 上下文，语境"),
        ("credential", "/krɪˈdenʃl/", "n. 凭据，证书"),
        ("daemon", "/ˈdiːmən/", "n. 守护进程，后台服务"),
        ("debounce", "/diːˈbaʊns/", "v./n. 防抖"),
        ("debug", "/ˌdiːˈbʌɡ/", "v./n. 调试，排错"),
        ("default", "/dɪˈfɔːlt/", "n. 默认值；adj. 缺省的"),
        ("delegate", "/ˈdelɪɡət/", "v. 委托，委派"),
        ("deprecated", "/ˈdeprəkeɪtɪd/", "adj. 已弃用的"),
        ("dispatch", "/dɪˈspætʃ/", "v. 分发，调度"),
        ("duration", "/djuˈreɪʃn/", "n. 持续时间"),
        ("elapsed", "/ɪˈlæpst/", "adj. 经过的，耗时的"),
        ("encrypt", "/ɪnˈkrɪpt/", "v. 加密"),
        ("enumerate", "/ɪˈnjuːməreɪt/", "v. 枚举，列举"),
        ("exception", "/ɪkˈsepʃn/", "n. 异常"),
        ("fallback", "/ˈfɔːlbæk/", "n. 回退，降级兜底方案"),
        ("feature", "/ˈfiːtʃər/", "n. 特性，功能"),
        ("filter", "/ˈfɪltər/", "v./n. 过滤，筛选器"),
        ("flush", "/flʌʃ/", "v. 刷新，刷盘"),
        ("foreground", "/ˈfɔːɡraʊnd/", "n. 前台"),
        ("generic", "/dʒəˈnerɪk/", "adj. 通用的，泛型的"),
        ("handle", "/ˈhændl/", "n. 句柄；v. 处理"),
        ("hash", "/hæʃ/", "n./v. 哈希，散列"),
        ("heap", "/hiːp/", "n. 堆内存"),
        ("hello", "/həˈləʊ/", "int. 你好"),
        ("hook", "/hʊk/", "n. 钩子，挂钩"),
        ("immutable", "/ɪˈmjuːtəbl/", "adj. 不可变的"),
        ("index", "/ˈɪndeks/", "n. 索引；v. 编入索引"),
        ("inherit", "/ɪnˈherɪt/", "v. 继承"),
        ("instance", "/ˈɪnstəns/", "n. 实例"),
        ("interface", "/ˈɪntərfeɪs/", "n. 接口"),
        ("invalid", "/ɪnˈvælɪd/", "adj. 无效的"),
        ("invoke", "/ɪnˈvəʊk/", "v. 调用，唤起"),
        ("latency", "/ˈleɪtənsi/", "n. 延迟"),
        ("layout", "/ˈleɪaʊt/", "n. 布局"),
        ("lifecycle", "/ˈlaɪfsaɪkl/", "n. 生命周期"),
        ("manifest", "/ˈmænɪfest/", "n. 清单文件"),
        ("memory", "/ˈmeməri/", "n. 内存，记忆"),
        ("metadata", "/ˈmetədeɪtə/", "n. 元数据"),
        ("migrate", "/maɪˈɡreɪt/", "v. 迁移"),
        ("mutex", "/ˈmjuːteks/", "n. 互斥锁"),
        ("native", "/ˈneɪtɪv/", "adj. 原生的，本机的"),
        ("null", "/nʌl/", "adj. 空的，无效的"),
        ("offset", "/ˈɒfset/", "n. 偏移量"),
        ("opacity", "/əʊˈpæsəti/", "n. 不透明度"),
        ("overflow", "/ˌəʊvərˈfləʊ/", "n./v. 溢出"),
        ("override", "/ˌəʊvərˈraɪd/", "v. 重写，覆盖"),
        ("panic", "/ˈpænɪk/", "n./v. 恐慌，运行时崩溃"),
        ("parse", "/pɑːrz/", "v. 解析"),
        ("payload", "/ˈpeɪləʊd/", "n. 有效载荷"),
        ("permission", "/pərˈmɪʃn/", "n. 权限"),
        ("persistent", "/pərˈsɪstənt/", "adj. 持久的，常驻的"),
        ("pipe", "/paɪp/", "n. 管道"),
        ("pointer", "/ˈpɔɪntər/", "n. 指针"),
        ("prefix", "/ˈpriːfɪks/", "n. 前缀"),
        ("privilege", "/ˈprɪvəlɪdʒ/", "n. 特权，权限"),
        ("process", "/ˈprəʊses/", "n. 进程；v. 处理"),
        ("proxy", "/ˈprɒksi/", "n. 代理"),
        ("query", "/ˈkwɪəri/", "n./v. 查询"),
        ("queue", "/kjuː/", "n. 队列"),
        ("recursion", "/rɪˈkɜːrʒn/", "n. 递归"),
        ("redirect", "/ˌriːdaɪˈrekt/", "v. 重定向"),
        ("render", "/ˈrendər/", "v. 渲染，绘制"),
        ("resolve", "/rɪˈzɒlv/", "v. 解析，解决"),
        ("response", "/rɪˈspɒns/", "n. 响应"),
        ("runtime", "/ˈrʌntaɪm/", "n. 运行时"),
        ("sandbox", "/ˈsændbɒks/", "n. 沙箱"),
        ("schema", "/ˈskiːmə/", "n. 结构定义，模式"),
        ("serialize", "/ˈsɪəriəlaɪz/", "v. 序列化"),
        ("service", "/ˈsɜːrvɪs/", "n. 服务"),
        ("snapshot", "/ˈsnæpʃɒt/", "n. 快照"),
        ("socket", "/ˈsɒkɪt/", "n. 套接字"),
        ("stack", "/stæk/", "n. 栈"),
        ("status", "/ˈsteɪtəs/", "n. 状态"),
        ("stream", "/striːm/", "n. 流"),
        ("surface", "/ˈsɜːrfɪs/", "n. 表面，绘图表面"),
        ("sync", "/sɪŋk/", "v./n. 同步"),
        ("syntax", "/ˈsɪntæks/", "n. 语法"),
        ("target", "/ˈtɑːrɡɪt/", "n. 目标"),
        ("thread", "/θred/", "n. 线程"),
        ("throttle", "/ˈθrɒtl/", "v./n. 节流"),
        ("timeout", "/ˈtaɪmaʊt/", "n. 超时"),
        ("token", "/ˈtəʊkən/", "n. 令牌，词元"),
        ("trait", "/treɪt/", "n. 特征，接口特质"),
        ("translate", "/trænzˈleɪt/", "v. 翻译"),
        ("trigger", "/ˈtrɪɡər/", "v./n. 触发，触发器"),
        ("truncate", "/trʌŋˈkeɪt/", "v. 截断"),
        ("volume", "/ˈvɒljuːm/", "n. 磁盘卷，体积"),
        ("worker", "/ˈwɜːrkər/", "n. 工作线程"),
        ("world", "/wɜːrld/", "n. 世界"),
        ("zephyr", "/ˈzefər/", "n. 微风，和风"),
    ];
    build_zdict_file(path, SEED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zdict_roundtrip_and_binary_search_should_work() {
        let dir = std::env::temp_dir().join(format!("zephbar_zdict_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let dict_path = dir.join("en_zh.zdict");

        let dict = OfflineDictionary::open_or_seed(&dict_path).unwrap();
        let exact = dict.lookup("Concurrency", 3);
        assert_eq!(exact.len(), 1);
        assert_eq!(exact[0].word, "concurrency");
        assert!(exact[0].meaning.contains("并发"));

        let prefix = dict.lookup("con", 3);
        assert!(!prefix.is_empty());
        assert!(prefix.iter().all(|e| e.word.starts_with("con")));

        assert!(dict.lookup("zzzznotfound", 3).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn online_translate_response_parsers_should_extract_text() {
        let openai_json = r#"{"choices":[{"message":{"content":"  并发编程  "}}]}"#;
        assert_eq!(parse_openai_response(openai_json).unwrap(), "并发编程");

        let deepl_json = r#"{"translations":[{"text":"Hello World"}]}"#;
        assert_eq!(parse_deepl_response(deepl_json).unwrap(), "Hello World");

        let edge_json = r#"[{"translations":[{"text":"并发编程","to":"zh-Hans"}]}]"#;
        assert_eq!(parse_edge_response(edge_json).unwrap(), "并发编程");

        let mm_json =
            r#"{"responseData":{"translatedText":"Hello &quot;World&quot;"},"responseStatus":200}"#;
        assert_eq!(parse_mymemory_response(mm_json).unwrap(), "Hello \"World\"");
    }

    #[test]
    fn percent_encode_and_dual_track_route_should_work() {
        assert_eq!(percent_encode("hello world"), "hello%20world");
        assert_eq!(percent_encode("en|zh-CN"), "en%7Czh-CN");
        assert_eq!(percent_encode("你好"), "%E4%BD%A0%E5%A5%BD");

        // 自动模式：无 Key 走免费公共接口，有 Key + URL 走云端 API
        assert_eq!(
            resolve_translate_route("auto", false, "https://api.openai.com/v1/chat/completions"),
            TranslateRoute::FreePublic
        );
        assert_eq!(
            resolve_translate_route("auto", true, "https://api.openai.com/v1/chat/completions"),
            TranslateRoute::CloudApi
        );
        assert_eq!(
            resolve_translate_route("free", true, "https://api.openai.com/v1/chat/completions"),
            TranslateRoute::FreePublic
        );
        assert_eq!(
            resolve_translate_route("cloud", false, "https://api.openai.com/v1/chat/completions"),
            TranslateRoute::CloudApi
        );
    }
}
