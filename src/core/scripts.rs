//! 自定义小脚本托管扫描、头部元数据解析与安全执行调度
//!
//! 实现流程：
//! 1. 扫描用户数据目录 `scripts/` 下的 `.bat`、`.cmd`、`.ps1`、`.py`、`.exe`；
//! 2. 读取脚本前 20 行注释声明解析元数据协议（兼容 `#`、`REM`、`::`、`//` 注释头）：
//!    - `@zeph.title <展示名称>`
//!    - `@zeph.mode silent | inline`（静默执行微胶囊反馈 / 下拉面板内嵌输出预览）
//!    - `@zeph.args true | false`（是否支持将输入关键字后的文本作为参数传入）
//!    - `@zeph.confirm true | false`（高危操作二次确认开关）
//! 3. 统一由 `platform/process.rs` 隐藏黑框并绑定 Job Object 超时执行，返回统一输出供 UI 展示或微胶囊提示。

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::core::fuzzy::extract_initials;
use crate::error::ZephResult;
use crate::platform::process::{ProcessOutput, run_hidden_process};

/// 脚本执行展示模式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptMode {
    Silent,
    Inline,
}

/// 单个被托管的自定义脚本条目（预计算小写关键字/标题与拼音首字母，按键匹配时零堆分配）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptEntry {
    pub id: String,
    pub keyword: String,
    pub keyword_lower: String,
    pub keyword_initials: String,
    pub title: String,
    pub title_lower: String,
    pub title_initials: String,
    pub path: PathBuf,
    pub ext: String,
    pub mode: ScriptMode,
    pub accepts_args: bool,
    pub require_confirm: bool,
}

impl ScriptEntry {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        keyword: String,
        title: String,
        path: PathBuf,
        ext: String,
        mode: ScriptMode,
        accepts_args: bool,
        require_confirm: bool,
    ) -> Self {
        let keyword_lower = keyword.to_lowercase();
        let keyword_initials = extract_initials(&keyword);
        let title_lower = title.to_lowercase();
        let title_initials = extract_initials(&title);
        Self {
            id,
            keyword,
            keyword_lower,
            keyword_initials,
            title,
            title_lower,
            title_initials,
            path,
            ext,
            mode,
            accepts_args,
            require_confirm,
        }
    }
}

/// 扫描 `scripts/` 目录并解析所有可执行脚本元数据
pub fn scan_scripts(scripts_dir: &Path) -> Vec<ScriptEntry> {
    if !scripts_dir.is_dir() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(scripts_dir) else {
        return Vec::new();
    };

    let mut scripts = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(ext) = path
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase)
        else {
            continue;
        };
        if !matches!(ext.as_str(), "bat" | "cmd" | "ps1" | "py" | "exe") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };

        let header = if ext == "exe" {
            String::new()
        } else {
            read_head_text(&path, 4096)
        };
        let meta = parse_script_metadata(stem, &header);

        scripts.push(ScriptEntry::new(
            format!("script:{}", path.to_string_lossy().to_lowercase()),
            stem.to_string(),
            meta.title,
            path,
            ext,
            meta.mode,
            meta.accepts_args,
            meta.require_confirm,
        ));
    }

    scripts.sort_by(|a, b| a.keyword.cmp(&b.keyword));
    scripts
}

/// 纯逻辑解析脚本头部元数据（读取前 20 行）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedScriptMeta {
    pub title: String,
    pub mode: ScriptMode,
    pub accepts_args: bool,
    pub require_confirm: bool,
}

pub fn parse_script_metadata(default_title: &str, header_content: &str) -> ParsedScriptMeta {
    let mut meta = ParsedScriptMeta {
        title: default_title.to_string(),
        mode: ScriptMode::Silent,
        accepts_args: false,
        require_confirm: false,
    };

    for line in header_content.lines().take(20) {
        let trimmed = line.trim();
        let comment_body = strip_comment_prefix(trimmed);
        let Some(rest) = comment_body else {
            continue;
        };
        let Some(tag_body) = rest.strip_prefix("@zeph.") else {
            continue;
        };

        if let Some(val) = tag_body.strip_prefix("title ") {
            let t = val.trim();
            if !t.is_empty() {
                meta.title = t.to_string();
            }
        } else if let Some(val) = tag_body.strip_prefix("mode ") {
            match val.trim().to_ascii_lowercase().as_str() {
                "inline" => meta.mode = ScriptMode::Inline,
                "silent" => meta.mode = ScriptMode::Silent,
                _ => {}
            }
        } else if let Some(val) = tag_body.strip_prefix("args ") {
            meta.accepts_args = matches!(
                val.trim().to_ascii_lowercase().as_str(),
                "true" | "1" | "yes"
            );
        } else if let Some(val) = tag_body.strip_prefix("confirm ") {
            meta.require_confirm = matches!(
                val.trim().to_ascii_lowercase().as_str(),
                "true" | "1" | "yes"
            );
        }
    }

    meta
}

fn strip_comment_prefix(line: &str) -> Option<&str> {
    if let Some(s) = line.strip_prefix('#') {
        return Some(s.trim_start());
    }
    if let Some(s) = line.strip_prefix("::") {
        return Some(s.trim_start());
    }
    if let Some(s) = line.strip_prefix("//") {
        return Some(s.trim_start());
    }
    let lower = line.to_ascii_lowercase();
    if lower.starts_with("rem ") || lower.starts_with("rem\t") {
        return Some(line[3..].trim_start());
    }
    None
}

/// 按脚本类型构造解释器并执行，静默模式限 30 秒、内嵌模式限 10 秒
pub fn execute_script(script: &ScriptEntry, user_arg: Option<&str>) -> ZephResult<ProcessOutput> {
    let path_str = script.path.to_string_lossy().into_owned();
    let timeout_ms = match script.mode {
        ScriptMode::Silent => 30_000,
        ScriptMode::Inline => 10_000,
    };

    let extra_arg = if script.accepts_args {
        user_arg.map(str::trim).filter(|s| !s.is_empty())
    } else {
        None
    };

    let (program, mut args): (&str, Vec<String>) = match script.ext.as_str() {
        "ps1" => (
            "powershell.exe",
            vec![
                "-NoProfile".into(),
                "-ExecutionPolicy".into(),
                "Bypass".into(),
                "-File".into(),
                path_str,
            ],
        ),
        "bat" | "cmd" => ("cmd.exe", vec!["/C".into(), path_str]),
        "py" => ("python.exe", vec![path_str]),
        _ => (path_str.as_str(), Vec::new()),
    };

    if script.ext == "exe" {
        let mut exe_args = Vec::new();
        if let Some(a) = extra_arg {
            exe_args.push(a.to_string());
        }
        return run_hidden_process(
            &script.path.to_string_lossy(),
            &exe_args,
            script.path.parent(),
            timeout_ms,
        );
    }

    if let Some(a) = extra_arg {
        args.push(a.to_string());
    }
    run_hidden_process(program, &args, script.path.parent(), timeout_ms)
}

fn read_head_text(path: &Path, max_bytes: usize) -> String {
    let Ok(file) = File::open(path) else {
        return String::new();
    };
    let mut buf = Vec::with_capacity(max_bytes.min(4096));
    let _ = file.take(max_bytes as u64).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_script_metadata_should_support_hash_rem_and_defaults() {
        let ps1 = "\
# @zeph.title 切换系统代理
# @zeph.mode silent
# @zeph.confirm true
Write-Host 'ok'
";
        let m1 = parse_script_metadata("proxy", ps1);
        assert_eq!(m1.title, "切换系统代理");
        assert_eq!(m1.mode, ScriptMode::Silent);
        assert!(m1.require_confirm);
        assert!(!m1.accepts_args);

        let bat = "\
@echo off
REM @zeph.title 本机 IP 与 UUID
:: @zeph.mode inline
:: @zeph.args true
ipconfig
";
        let m2 = parse_script_metadata("net", bat);
        assert_eq!(m2.title, "本机 IP 与 UUID");
        assert_eq!(m2.mode, ScriptMode::Inline);
        assert!(m2.accepts_args);
        assert!(!m2.require_confirm);
    }
}
