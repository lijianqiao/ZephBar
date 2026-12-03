//! 全局剪贴板历史业务管理、颜色解析、SHA-256 去重与 10 秒上下文感知识别
//!
//! 实现流程：
//! 1. 内置紧凑纯 Rust SHA-256（零额外 crypto 依赖体积）对文本、文件路径及图像缩略图做内容去重；
//! 2. 解析常见十六进制颜色代码（`#RGB` / `#RRGGBB`），自动归类为 `ClipKind::Color` 供预览色块；
//! 3. 处理异步落盘后的图片与文本，写入 `StorageDb` 并自动执行条数/天数/磁盘空间 LRU 淘汰；
//! 4. 维护最近 10 秒内刚复制的短文本快照（`RecentContextSnapshot`），呼出空搜索框时自动识别
//!    数学表达式、英文单词或 URL 呈现轻量推荐操作胶囊。

use std::fs;
use std::path::Path;

use crate::core::calc::{RateTable, evaluate_query};
use crate::platform::clipboard::ClipboardPayload;
use crate::platform::wic::save_bgra_as_png;
use crate::storage::db::{ClipKind, NewClipItem, StorageDb, now_unix_secs};
use crate::ui::theme::ColorRgba;

/// 最近 10 秒内剪贴板捕获内容识别出的上下文意图
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextSuggestion {
    MathResult { expr: String, result: String },
    Url(String),
    EnglishWord(String),
    RecentImage,
    RecentFiles(Vec<String>),
}

/// 内存中缓存的最近一条剪贴板上下文快照（用于呼出瞬间 0ms 感知，无需扫其他窗口）
#[derive(Debug, Clone, Default)]
pub struct RecentClipboardContext {
    pub text: String,
    pub captured_at: i64,
    pub last_image_at: i64,
    pub last_files: Vec<String>,
    pub last_files_at: i64,
}

impl RecentClipboardContext {
    pub fn record_text(&mut self, text: &str, now_ts: i64) {
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 160 || trimmed.contains('\n') {
            return;
        }
        self.text = trimmed.to_string();
        self.captured_at = now_ts;
    }

    pub fn record_image(&mut self, now_ts: i64) {
        self.last_image_at = now_ts;
    }

    pub fn record_files(&mut self, files: Vec<String>, now_ts: i64) {
        if files.is_empty() {
            return;
        }
        self.last_files = files;
        self.last_files_at = now_ts;
    }

    pub fn detect(
        &self,
        now_ts: i64,
        rem_base_px: f32,
        rates: &RateTable,
    ) -> Option<ContextSuggestion> {
        let latest_ts = self
            .captured_at
            .max(self.last_image_at)
            .max(self.last_files_at);
        if latest_ts == 0 || (now_ts - latest_ts) > 10 {
            return None;
        }
        if self.last_image_at == latest_ts && self.last_image_at > 0 {
            return Some(ContextSuggestion::RecentImage);
        }
        if self.last_files_at == latest_ts && !self.last_files.is_empty() {
            return Some(ContextSuggestion::RecentFiles(self.last_files.clone()));
        }
        if !self.text.is_empty() && self.captured_at == latest_ts {
            return detect_context_suggestion(&self.text, rem_base_px, rates);
        }
        None
    }
}

/// 识别剪贴板短文本的语义推荐（URL / 数学计算 / 英文单词）
pub fn detect_context_suggestion(
    text: &str,
    rem_base_px: f32,
    rates: &RateTable,
) -> Option<ContextSuggestion> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 160 || trimmed.contains('\n') {
        return None;
    }

    let lower = trimmed.to_ascii_lowercase();
    if (lower.starts_with("https://") || lower.starts_with("http://")) && !lower.contains(' ') {
        return Some(ContextSuggestion::Url(trimmed.to_string()));
    }

    if let Some(calc) = evaluate_query(trimmed, rem_base_px, rates) {
        return Some(ContextSuggestion::MathResult {
            expr: trimmed.to_string(),
            result: calc.formatted,
        });
    }

    if trimmed.len() >= 2
        && trimmed.len() <= 32
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphabetic() || b == b'-')
    {
        return Some(ContextSuggestion::EnglishWord(trimmed.to_string()));
    }

    None
}

/// 解析 `#RGB` 或 `#RRGGBB` 十六进制颜色值为归一化 `ColorRgba` 与规范大写字符串
pub fn parse_hex_color(input: &str) -> Option<(String, ColorRgba)> {
    let s = input.trim();
    let hex = s.strip_prefix('#')?;
    if hex.len() == 3 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
        let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
        let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
        return Some((
            format!("#{r:02X}{g:02X}{b:02X}"),
            ColorRgba::from_rgb8(r, g, b, 1.0),
        ));
    }
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        return Some((
            format!("#{r:02X}{g:02X}{b:02X}"),
            ColorRgba::from_rgb8(r, g, b, 1.0),
        ));
    }
    None
}

/// 将捕获到的剪贴板载荷（文本/文件/WIC 图片缩略图）落盘并执行 LRU 清理
pub fn persist_clipboard_payload(
    db: &StorageDb,
    images_dir: &Path,
    payload: ClipboardPayload,
    max_items: usize,
    max_days: u32,
    max_image_mb: u64,
) {
    let now = now_unix_secs();
    let new_item = match payload {
        ClipboardPayload::Text(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return;
            }
            let hash = sha256_hex(text.as_bytes());
            let preview = single_line_preview(trimmed, 120);
            if let Some((hex_norm, _)) = parse_hex_color(trimmed) {
                NewClipItem {
                    kind: ClipKind::Color,
                    content_hash: hash,
                    text_content: Some(text),
                    preview_text: preview,
                    image_path: None,
                    image_bytes: 0,
                    color_hex: Some(hex_norm),
                }
            } else {
                NewClipItem {
                    kind: ClipKind::Text,
                    content_hash: hash,
                    text_content: Some(text),
                    preview_text: preview,
                    image_path: None,
                    image_bytes: 0,
                    color_hex: None,
                }
            }
        }
        ClipboardPayload::Files(files) => {
            if files.is_empty() {
                return;
            }
            let joined = files.join("\n");
            let hash = sha256_hex(joined.as_bytes());
            let preview = if files.len() == 1 {
                files[0].clone()
            } else {
                format!("{} 等 {} 个文件", files[0], files.len())
            };
            NewClipItem {
                kind: ClipKind::Files,
                content_hash: hash,
                text_content: Some(joined),
                preview_text: preview,
                image_path: None,
                image_bytes: 0,
                color_hex: None,
            }
        }
        ClipboardPayload::Image(img) => {
            // 先按宽高 + 采样像素算哈希去重
            let mut hash_input = Vec::with_capacity(16 + img.pixels.len().min(65_536));
            hash_input.extend_from_slice(&img.width.to_le_bytes());
            hash_input.extend_from_slice(&img.height.to_le_bytes());
            let step = (img.pixels.len() / 8192).max(1);
            for b in img.pixels.iter().step_by(step) {
                hash_input.push(*b);
            }
            let hash = sha256_hex(&hash_input);
            let file_path = images_dir.join(format!("{}.png", &hash[..16]));
            let Ok((w, h, bytes)) = save_bgra_as_png(&img, &file_path, 480) else {
                return;
            };
            NewClipItem {
                kind: ClipKind::Image,
                content_hash: hash,
                text_content: None,
                preview_text: format!("[图片] {w}×{h} ({:.1} KB)", bytes as f64 / 1024.0),
                image_path: Some(file_path.display().to_string()),
                image_bytes: bytes,
                color_hex: None,
            }
        }
    };

    if db.upsert_clipboard_item(&new_item, now).is_ok()
        && let Ok(removed_imgs) =
            db.prune_clipboard(now, max_items, max_days, max_image_mb * 1024 * 1024)
    {
        for p in removed_imgs {
            let _ = fs::remove_file(p);
        }
    }
}

fn single_line_preview(text: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(max_chars.min(text.len()).saturating_add(4));
    let mut char_count = 0usize;
    let mut prev_space = false;
    for ch in text.chars() {
        if char_count >= max_chars {
            out.push('…');
            break;
        }
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                char_count += 1;
                prev_space = true;
            }
        } else {
            out.push(ch);
            char_count += 1;
            prev_space = false;
        }
    }
    out.trim().to_string()
}

/// 标准纯 Rust SHA-256（无外部依赖，保持核心 exe 极小）
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in w[..16].iter_mut().enumerate() {
            *word = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut hex = String::with_capacity(64);
    for val in h {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{val:08x}");
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_and_hex_color_parsing_should_be_exact() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let (norm3, _) = parse_hex_color("#f0a").unwrap();
        assert_eq!(norm3, "#FF00AA");
        let (norm6, rgba) = parse_hex_color("#1a6cf5").unwrap();
        assert_eq!(norm6, "#1A6CF5");
        assert!((rgba.b - 245.0 / 255.0).abs() < 1e-4);
        assert!(parse_hex_color("hello").is_none());
    }

    #[test]
    fn context_detection_should_recognize_math_url_word_and_expire_after_10s() {
        let rates = RateTable::default();
        assert_eq!(
            detect_context_suggestion("https://github.com/rust-lang", 16.0, &rates),
            Some(ContextSuggestion::Url(
                "https://github.com/rust-lang".into()
            ))
        );
        assert_eq!(
            detect_context_suggestion("128 * 2", 16.0, &rates),
            Some(ContextSuggestion::MathResult {
                expr: "128 * 2".into(),
                result: "256".into()
            })
        );
        assert_eq!(
            detect_context_suggestion("concurrency", 16.0, &rates),
            Some(ContextSuggestion::EnglishWord("concurrency".into()))
        );

        let mut ctx = RecentClipboardContext::default();
        ctx.record_text("concurrency", 100);
        assert!(ctx.detect(108, 16.0, &rates).is_some());
        assert!(ctx.detect(115, 16.0, &rates).is_none());
    }
}
