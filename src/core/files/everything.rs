//! Everything IPC 桥接后端（三层全盘搜索的第 2 级）
//!
//! 实现流程：
//! 1. 通过 `platform::everything_ipc` 探测本机在线的 Everything 1.5a / 1.4 实例；
//! 2. 按文件/目录筛选条件组装查询词，委托平台层发送带超时的 `WM_COPYDATA` 请求；
//! 3. 若探测到 Everything 以管理员权限运行导致 UIPI 拒绝（`AccessDenied`），
//!    自动静默标记降级，由第 3 级普通权限全盘索引无缝接管。

use std::sync::atomic::{AtomicBool, Ordering};

use crate::core::files::{FileFilter, FileMatch, FileSearchBackend};
use crate::platform::everything_ipc::{
    QueryOutcome, is_everything_window_present, query_everything_ipc,
};

/// Everything IPC 客户端（纯 Safe Rust 业务层）
#[derive(Debug, Default)]
pub struct EverythingBackend {
    /// 探测到高权限拒绝（ERROR_ACCESS_DENIED）后静默跳过 IPC
    access_denied: AtomicBool,
}

impl EverythingBackend {
    pub fn new() -> Self {
        Self::default()
    }
}

impl FileSearchBackend for EverythingBackend {
    fn backend_name(&self) -> &'static str {
        "Everything IPC"
    }

    fn is_available(&self) -> bool {
        if self.access_denied.load(Ordering::Relaxed) {
            return false;
        }
        is_everything_window_present()
    }

    fn search(&self, query: &str, filter: FileFilter, limit: usize) -> Vec<FileMatch> {
        if self.access_denied.load(Ordering::Relaxed) {
            return Vec::new();
        }

        let effective_query = match filter {
            FileFilter::All => query.trim().to_string(),
            FileFilter::FilesOnly => format!("file: {}", query.trim()),
            FileFilter::DirsOnly => format!("folder: {}", query.trim()),
        };

        let results = match query_everything_ipc(&effective_query, limit) {
            QueryOutcome::Results(items) => items,
            QueryOutcome::AccessDenied => {
                self.access_denied.store(true, Ordering::Relaxed);
                return Vec::new();
            }
        };

        // Everything 有时会返回同时带文件夹和文件的结果，做一次安全过滤兜底
        match filter {
            FileFilter::All => results,
            FileFilter::FilesOnly => results.into_iter().filter(|m| !m.is_dir).collect(),
            FileFilter::DirsOnly => results.into_iter().filter(|m| m.is_dir).collect(),
        }
    }
}
