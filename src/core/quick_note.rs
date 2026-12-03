//! 闪念快捕（Quick Note）：带时间戳原子追加写入本地文本/Markdown 速记本
//!
//! 实现流程：
//! 1. 使用 Windows 原生 `GetLocalTime` 获取本地年月日时分秒（零第三方日期 crate 体积开销）；
//! 2. 自动创建目标笔记父目录，按文件扩展名选择格式：默认 `.txt` 写 `[YYYY-MM-DD HH:MM:SS] 内容\n`（记事本双击秒开），
//!    若指向 `.md` / `.markdown` 则兼容写入 `- [YYYY-MM-DD HH:MM:SS] 内容\n`；
//! 3. 写入成功后由主程序弹出顶部灵动岛微胶囊反馈，无需打开外部编辑器。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::SystemInformation::GetLocalTime;

use crate::error::{ZephError, ZephResult};

/// 单条已落盘的闪念记录（供速记模式空态展示与一键复制）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickNoteEntry {
    pub timestamp: String,
    pub body: String,
}

/// 判断目标路径是否应使用 Markdown 列表语法
pub fn is_markdown_note_path(target_path: &Path) -> bool {
    target_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown"))
}

/// 按目标文件类型格式化单条闪念行（`.md` 写列表项，`.txt` 写纯文本时间戳行）
pub fn format_note_line(timestamp: &str, note: &str, markdown: bool) -> String {
    if markdown {
        format!("- [{timestamp}] {}\n", note.trim())
    } else {
        format!("[{timestamp}] {}\n", note.trim())
    }
}

/// 读取本地速记本中最新的若干条闪念记录（同时兼容 `.txt` 与 `.md`，按时间倒序返回）
pub fn read_recent_notes(target_path: &Path, limit: usize) -> Vec<QuickNoteEntry> {
    if limit == 0 {
        return Vec::new();
    }
    let Ok(content) = fs::read_to_string(target_path) else {
        return Vec::new();
    };
    content
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(limit)
        .map(parse_note_line)
        .collect()
}

fn parse_note_line(line: &str) -> QuickNoteEntry {
    let stripped = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .unwrap_or(line)
        .trim();
    if let Some(rest) = stripped.strip_prefix('[')
        && let Some((ts, body)) = rest.split_once(']')
    {
        let clean_body = body.trim();
        if !clean_body.is_empty() {
            return QuickNoteEntry {
                timestamp: ts.trim().to_string(),
                body: clean_body.to_string(),
            };
        }
    }
    QuickNoteEntry {
        timestamp: String::new(),
        body: stripped.to_string(),
    }
}

/// 获取本地时间字符串 `YYYY-MM-DD HH:MM:SS`
pub fn current_local_timestamp() -> String {
    // SAFETY: GetLocalTime 写入有效局部栈结构体 SYSTEMTIME。
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}

/// 将闪念文本带时间戳追加写入指定速记文件（自动适配 `.txt` 与 `.md`），返回写入的时间戳
pub fn append_quick_note(target_path: &Path, note: &str) -> ZephResult<String> {
    let trimmed = note.trim();
    if trimmed.is_empty() {
        return Err(ZephError::Init("闪念内容不能为空".to_string()));
    }

    if let Some(parent) = target_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| ZephError::Init(format!("创建笔记目录失败: {e}")))?;
    }

    let ts = current_local_timestamp();
    let line = format_note_line(&ts, trimmed, is_markdown_note_path(target_path));

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(target_path)
        .map_err(|e| ZephError::Init(format!("打开笔记 {} 失败: {e}", target_path.display())))?;
    file.write_all(line.as_bytes())
        .and_then(|_| file.flush())
        .map_err(|e| ZephError::Init(format!("写入笔记 {} 失败: {e}", target_path.display())))?;

    Ok(ts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_quick_note_should_support_both_plain_txt_and_markdown_formats() {
        let dir = std::env::temp_dir().join(format!("zephbar_note_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        // 1. 默认纯文本 Inbox.txt 格式（无 `- ` 前缀，记事本直接秒开）
        let txt_inbox = dir.join("nested").join("Inbox.txt");
        assert!(append_quick_note(&txt_inbox, "   ").is_err());

        let ts1 = append_quick_note(&txt_inbox, "下午三点记得确认服务器续费").unwrap();
        let ts2 = append_quick_note(&txt_inbox, "整理 ZephBar 发布清单").unwrap();

        let content = fs::read_to_string(&txt_inbox).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], format!("[{ts1}] 下午三点记得确认服务器续费"));
        assert_eq!(lines[1], format!("[{ts2}] 整理 ZephBar 发布清单"));

        let recent = read_recent_notes(&txt_inbox, 5);
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].body, "整理 ZephBar 发布清单");
        assert_eq!(recent[0].timestamp, ts2);
        assert_eq!(recent[1].body, "下午三点记得确认服务器续费");

        // 2. 自定义 Markdown Inbox.md 路径自动保持 `- [时间戳] 内容` 兼容格式
        let md_inbox = dir.join("Inbox.md");
        let ts_md = append_quick_note(&md_inbox, "Obsidian 灵感记录").unwrap();
        let md_content = fs::read_to_string(&md_inbox).unwrap();
        assert_eq!(md_content.trim(), format!("- [{ts_md}] Obsidian 灵感记录"));
        let recent_md = read_recent_notes(&md_inbox, 5);
        assert_eq!(recent_md.len(), 1);
        assert_eq!(recent_md[0].body, "Obsidian 灵感记录");

        let _ = fs::remove_dir_all(&dir);
    }
}
