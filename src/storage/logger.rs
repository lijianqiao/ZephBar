//! 轻量零依赖运行诊断日志与敏感凭据脱敏轮转器
//!
//! 实现流程：
//! 1. 针对 Release 构建启用了 `#![windows_subsystem = "windows"]` 无控制台输出的场景，
//!    将启动与关键运行异常追加写入 `%LOCALAPPDATA%\ZephBar\logs\zephbar.log`（便携模式下写 `data/local/logs/zephbar.log`）；
//! 2. 落盘前强制扫描并脱敏 `Bearer `、`DeepL-Auth-Key `、`sk-` 等敏感凭据片段，确保日志绝不含明文密钥；
//! 3. 单文件超过 1 MB 时自动原子轮转为 `zephbar.log.old`，防止长期常驻膨胀磁盘。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::storage::paths::AppPaths;

const MAX_LOG_BYTES: u64 = 1024 * 1024;

/// 记录一条运行错误日志（在 Debug 模式下同步打印到 stderr，Release 下静默落盘）
pub fn log_error(scope: &str, message: &str) {
    write_entry("ERROR", scope, message);
}

fn write_entry(level: &str, scope: &str, message: &str) {
    let safe_msg = redact_sensitive(message);
    #[cfg(debug_assertions)]
    eprintln!("[ZephBar][{level}][{scope}] {safe_msg}");

    let log_path = resolve_default_log_file();
    let _ = append_log_to_file(&log_path, level, scope, &safe_msg);
}

fn resolve_default_log_file() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let roaming = std::env::var_os("APPDATA").map(PathBuf::from);
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let paths =
        AppPaths::resolve_with_roots(exe_dir.as_deref(), roaming.as_deref(), local.as_deref());
    paths.logs_dir().join("zephbar.log")
}

/// 向指定日志文件追加一行脱敏记录，并在超过 `MAX_LOG_BYTES` 时自动轮转 `.old`
pub fn append_log_to_file(
    log_path: &Path,
    level: &str,
    scope: &str,
    safe_msg: &str,
) -> std::io::Result<()> {
    if let Some(parent) = log_path.parent() {
        fs::create_dir_all(parent)?;
    }

    if let Ok(meta) = fs::metadata(log_path)
        && meta.len() >= MAX_LOG_BYTES
    {
        let backup = log_path.with_extension("log.old");
        let _ = fs::remove_file(&backup);
        let _ = fs::rename(log_path, &backup);
    }

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let clean_line = safe_msg.replace(['\r', '\n'], " ");

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)?;
    writeln!(file, "{ts} [{level}] [{scope}] {clean_line}")
}

/// 脱敏日志文本中可能意外混入的 API 令牌（Bearer / DeepL-Auth-Key / sk-*）
pub fn redact_sensitive(input: &str) -> String {
    let mut text = input.to_string();
    for prefix in ["Bearer ", "bearer ", "DeepL-Auth-Key ", "deepl-auth-key "] {
        text = mask_token_after_prefix(&text, prefix);
    }
    mask_sk_tokens(&text)
}

fn mask_token_after_prefix(input: &str, prefix: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find(prefix) {
        let after_prefix = pos + prefix.len();
        out.push_str(&rest[..after_prefix]);
        let token_area = &rest[after_prefix..];
        let token_len = token_area
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')'))
            .unwrap_or(token_area.len());
        out.push_str("***REDACTED***");
        rest = &token_area[token_len..];
    }
    out.push_str(rest);
    out
}

fn mask_sk_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find("sk-") {
        out.push_str(&rest[..pos]);
        let candidate = &rest[pos..];
        let token_len = candidate
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .unwrap_or(candidate.len());
        if token_len >= 10 {
            out.push_str("sk-***REDACTED***");
        } else {
            out.push_str(&candidate[..token_len]);
        }
        rest = &candidate[token_len..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_sensitive_should_mask_bearer_deepl_and_sk_tokens() {
        let raw = "Header Authorization: Bearer sk-proj-AbCdEf1234567890 failed; DeepL-Auth-Key 99887766:fx";
        let safe = redact_sensitive(raw);
        assert!(!safe.contains("AbCdEf1234567890"));
        assert!(!safe.contains("99887766:fx"));
        assert!(safe.contains("Bearer ***REDACTED***"));
        assert!(safe.contains("DeepL-Auth-Key ***REDACTED***"));

        let standalone = "key=sk-1234567890abcdef token";
        assert_eq!(redact_sensitive(standalone), "key=sk-***REDACTED*** token");
    }
}
