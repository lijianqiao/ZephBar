//! 零依赖开发与办公文本工具箱（时间戳互转、UUID v4、强密码、JSON、Base64、URL 编解码与倒计时解析）
//!
//! 实现流程：
//! 1. 使用 Howard Hinnant 历法纯算法完成 Unix 秒/毫秒时间戳与本地 `YYYY-MM-DD HH:MM:SS` 双向转换（免引入 `chrono` 体积）；
//! 2. 实现标准 RFC 4122 UUID v4、高强度随机密码、RFC 4648 Base64 编解码、URL 百分号编解码与 `serde_json` 美化/压缩；
//! 3. 提供灵动岛 `/timer` 自然时长解析器（如 `15m 泡茶`、`1h30m 开会`、`90s`），全部为 100% Pure Safe Rust。

use crate::core::commands::percent_encode_url_query;

/// 将 Unix 秒时间戳结合本地时区偏移（秒，如东八区 `+28800`）转为 `YYYY-MM-DD HH:MM:SS`
pub fn unix_secs_to_datetime(unix_secs: i64, tz_offset_secs: i64) -> String {
    let local = unix_secs.saturating_add(tz_offset_secs);
    let days = local.div_euclid(86_400);
    let secs_of_day = local.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
}

/// 将本地日期时间字符串（`YYYY-MM-DD` 或 `YYYY-MM-DD HH:MM[:SS]`）解析为 Unix 秒时间戳
pub fn parse_datetime_to_unix(input: &str, tz_offset_secs: i64) -> Option<i64> {
    let trimmed = input.trim().replace(['/', 'T'], " ");
    let mut parts = trimmed.split_whitespace();
    let date_part = parts.next()?;
    let time_part = parts.next().unwrap_or("00:00:00");

    let mut d_iter = date_part.split('-');
    let year: i64 = d_iter.next()?.parse().ok()?;
    let month: u32 = d_iter.next()?.parse().ok()?;
    let day: u32 = d_iter.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    let mut t_iter = time_part.split(':');
    let hour: i64 = t_iter.next()?.parse().ok()?;
    let minute: i64 = t_iter.next().unwrap_or("0").parse().ok()?;
    let second: i64 = t_iter.next().unwrap_or("0").parse().ok()?;
    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=59).contains(&second) {
        return None;
    }

    let days = days_from_civil(year, month, day);
    let local_secs = days * 86_400 + hour * 3_600 + minute * 60 + second;
    Some(local_secs - tz_offset_secs)
}

/// 识别 `now`、10 位秒级时间戳、13 位毫秒级时间戳或 `YYYY-MM-DD ...` 日期，返回 `(主值, 说明)` 卡片对
pub fn evaluate_timestamp_query(
    raw: &str,
    now_unix: i64,
    tz_offset_secs: i64,
) -> Vec<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("now") {
        let dt = unix_secs_to_datetime(now_unix, tz_offset_secs);
        return vec![
            (dt, "当前本地时间 · 回车复制".to_string()),
            (
                now_unix.to_string(),
                "当前 Unix 秒级时间戳 (10位) · 回车复制".to_string(),
            ),
            (
                format!("{}", now_unix * 1000),
                "当前 Unix 毫秒时间戳 (13位) · 回车复制".to_string(),
            ),
        ];
    }

    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        if trimmed.len() == 10
            && let Ok(secs) = trimmed.parse::<i64>()
        {
            let local = unix_secs_to_datetime(secs, tz_offset_secs);
            let utc = unix_secs_to_datetime(secs, 0);
            return vec![
                (local, format!("10位秒级时间戳 → 本地时间 (UTC: {utc})")),
                (utc, "10位秒级时间戳 → UTC 标准时间 · 回车复制".to_string()),
            ];
        }
        if trimmed.len() == 13
            && let Ok(ms) = trimmed.parse::<i64>()
        {
            let secs = ms.div_euclid(1000);
            let rem_ms = ms.rem_euclid(1000);
            let local = format!(
                "{}.{rem_ms:03}",
                unix_secs_to_datetime(secs, tz_offset_secs)
            );
            let utc = format!("{}.{rem_ms:03}", unix_secs_to_datetime(secs, 0));
            return vec![
                (local, format!("13位毫秒时间戳 → 本地时间 (UTC: {utc})")),
                (
                    secs.to_string(),
                    "对应 10 位秒级时间戳 · 回车复制".to_string(),
                ),
            ];
        }
    }

    if let Some(secs) = parse_datetime_to_unix(trimmed, tz_offset_secs) {
        return vec![
            (
                secs.to_string(),
                format!("{trimmed} → Unix 秒级时间戳 (10位)"),
            ),
            (
                format!("{}", secs * 1000),
                format!("{trimmed} → Unix 毫秒时间戳 (13位)"),
            ),
        ];
    }

    Vec::new()
}

/// 生成标准 RFC 4122 UUID v4 字符串
pub fn format_uuid_v4(mut bytes: [u8; 16]) -> String {
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

/// 根据随机字节生成指定长度（8~64）高强度随机密码（去除易混淆字符 `0O1lI`）
pub fn generate_strong_password(len: usize, random_bytes: &[u8]) -> String {
    const CHARSET: &[u8] = b"abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789!@#$%^&*_-+=";
    let clamped = len.clamp(8, 64);
    let mut out = String::with_capacity(clamped);
    for i in 0..clamped {
        let b = random_bytes.get(i).copied().unwrap_or(i as u8);
        out.push(CHARSET[(b as usize) % CHARSET.len()] as char);
    }
    out
}

/// 美化或压缩 JSON 字符串
pub fn format_json_pretty_and_compact(input: &str) -> Result<(String, String), String> {
    let val: serde_json::Value =
        serde_json::from_str(input.trim()).map_err(|e| format!("JSON 解析失败: {e}"))?;
    let pretty = serde_json::to_string_pretty(&val).map_err(|e| format!("JSON 序列化失败: {e}"))?;
    let compact = serde_json::to_string(&val).map_err(|e| format!("JSON 压缩失败: {e}"))?;
    Ok((pretty, compact))
}

/// 标准 RFC 4648 Base64 编码
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// 标准 Base64 解码（自动忽略空白符并兼容 URL-Safe `-` / `_`）
pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    for b in input.bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

/// URL 编码（直接复用统一百分号编码实现）
pub fn url_encode_text(input: &str) -> String {
    percent_encode_url_query(input)
}

/// URL 百分号解码（支持 `%XX` 与 `+` 还原为空格）
pub fn url_decode_text(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = from_hex(bytes[i + 1])?;
                let lo = from_hex(bytes[i + 2])?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

const fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// 解析 `/timer` 自然时长与备注，如 `"15m 泡茶"` → `(900, "泡茶")`，`"1h30m 周会"` → `(5400, "周会")`
pub fn parse_timer_args(raw: &str) -> Option<(u64, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (dur_token, label_rest) = match trimmed.split_once(char::is_whitespace) {
        Some((d, l)) => (d.trim(), l.trim()),
        None => (trimmed, ""),
    };

    let secs = parse_duration_token(dur_token)?;
    if secs == 0 || secs > 86_400 * 7 {
        return None;
    }
    let label = if label_rest.is_empty() {
        "倒计时".to_string()
    } else {
        label_rest.to_string()
    };
    Some((secs, label))
}

fn parse_duration_token(token: &str) -> Option<u64> {
    let lower = token.to_ascii_lowercase();
    // 纯数字默认按分钟计（如 `/timer 25 番茄钟`）
    if lower.bytes().all(|b| b.is_ascii_digit()) {
        let mins: u64 = lower.parse().ok()?;
        return mins.checked_mul(60);
    }

    let mut total: u64 = 0;
    let mut num_buf: u64 = 0;
    let mut has_digit = false;
    for ch in lower.chars() {
        if let Some(d) = ch.to_digit(10) {
            num_buf = num_buf.checked_mul(10)?.checked_add(d as u64)?;
            has_digit = true;
        } else {
            if !has_digit {
                return None;
            }
            let mult = match ch {
                'h' | '时' => 3_600,
                'm' | '分' => 60,
                's' | '秒' => 1,
                _ => return None,
            };
            total = total.checked_add(num_buf.checked_mul(mult)?)?;
            num_buf = 0;
            has_digit = false;
        }
    }
    if has_digit {
        // 允许类似 `1m30` 末尾省去 s
        total = total.checked_add(num_buf)?;
    }
    Some(total)
}

/// 格式化剩余秒数为 `MM:SS` 或 `H:MM:SS`
pub fn format_remaining_secs(secs: u64) -> String {
    let h = secs / 3_600;
    let m = (secs % 3_600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Howard Hinnant 民用历法算法：Unix 天数 → `(年, 月, 日)`
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

/// Howard Hinnant 民用历法逆算法：`(年, 月, 日)` → Unix 天数
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_roundtrip_should_match_known_utc8_epoch() {
        let tz_utc8 = 8 * 3600;
        // 2024-12-03 16:00:00 UTC+8 == 1733212800
        assert_eq!(
            unix_secs_to_datetime(1_733_212_800, tz_utc8),
            "2024-12-03 16:00:00"
        );
        assert_eq!(
            parse_datetime_to_unix("2024-12-03 16:00:00", tz_utc8),
            Some(1_733_212_800)
        );
        let hits = evaluate_timestamp_query("1733212800000", 1_733_212_800, tz_utc8);
        assert_eq!(hits[0].0, "2024-12-03 16:00:00.000");
    }

    #[test]
    fn uuid_password_base64_url_and_json_should_work() {
        let uuid = format_uuid_v4([0xAB; 16]);
        assert_eq!(uuid.len(), 36);
        assert_eq!(&uuid[14..15], "4");

        let pwd =
            generate_strong_password(16, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        assert_eq!(pwd.len(), 16);

        let b64 = base64_encode("ZephBar 闪念".as_bytes());
        assert_eq!(
            String::from_utf8(base64_decode(&b64).unwrap()).unwrap(),
            "ZephBar 闪念"
        );

        let enc = url_encode_text("rust 异步");
        assert_eq!(url_decode_text(&enc).as_deref(), Some("rust 异步"));

        let (pretty, compact) = format_json_pretty_and_compact(r#"{"a":1,"b":[2,3]}"#).unwrap();
        assert!(pretty.contains('\n'));
        assert_eq!(compact, r#"{"a":1,"b":[2,3]}"#);
    }

    #[test]
    fn parse_timer_args_should_handle_common_units() {
        assert_eq!(parse_timer_args("15m 泡茶"), Some((900, "泡茶".into())));
        assert_eq!(parse_timer_args("1h30m 周会"), Some((5400, "周会".into())));
        assert_eq!(parse_timer_args("90s"), Some((90, "倒计时".into())));
        assert_eq!(parse_timer_args("25 专注"), Some((1500, "专注".into())));
        assert_eq!(format_remaining_secs(3665), "1:01:05");
        assert_eq!(format_remaining_secs(75), "01:15");
    }
}
