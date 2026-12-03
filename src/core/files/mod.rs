//! 三层全盘文件搜索调度器（USN 服务 → Everything IPC → 内置普通权限索引）
//!
//! 实现流程：
//! 1. 定义统一 `FileSearchBackend` Trait 与 `FileFilter` / `FileMatch` 模型；
//! 2. `TieredFileSearch` 按严格优先级自动择优：
//!    - 第 1 级：自有只读 `ZephIndexSvc` USN 后台服务（Phase 4 挂载插槽）；
//!    - 第 2 级：Everything IPC（1.5a/1.4，高权限拒绝自动降级）；
//!    - 第 3 级：普通权限 `LocalWalkBackend`（紧凑 `mmap` + `ReadDirectoryChangesW`）；
//! 3. 向设置页和路由器暴露当前生效后端名称与触发重建接口。

pub mod compact_index;
pub mod everything;
pub mod local_walk;
pub mod usn_client;

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use crate::core::files::everything::EverythingBackend;
use crate::core::files::local_walk::LocalWalkBackend;
use crate::core::files::usn_client::UsnServiceBackend;

/// 文件检索过滤条件
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileFilter {
    All,
    FilesOnly,
    DirsOnly,
}

/// 统一文件搜索命中结构
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMatch {
    pub name: String,
    pub full_path: String,
    pub is_dir: bool,
    pub mtime_sec: u32,
}

/// 文件搜索后端抽象 Trait
pub trait FileSearchBackend: Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn is_available(&self) -> bool;
    fn search(&self, query: &str, filter: FileFilter, limit: usize) -> Vec<FileMatch>;
}

/// 三层自动择优全盘文件搜索引擎
pub struct TieredFileSearch {
    usn_backend: RwLock<Option<Arc<dyn FileSearchBackend>>>,
    everything: EverythingBackend,
    local: Arc<LocalWalkBackend>,
}

impl TieredFileSearch {
    pub fn new(index_path: PathBuf, exclude_dirs: Vec<String>) -> Self {
        let local = LocalWalkBackend::new(index_path, exclude_dirs);
        let mgr = Self {
            usn_backend: RwLock::new(None),
            everything: EverythingBackend::new(),
            local,
        };
        mgr.attach_usn_backend(Arc::new(UsnServiceBackend::new()));
        mgr
    }

    /// 供 Phase 4 挂载第 1 级自有 USN 服务客户端
    pub fn attach_usn_backend(&self, backend: Arc<dyn FileSearchBackend>) {
        if let Ok(mut guard) = self.usn_backend.write() {
            *guard = Some(backend);
        }
    }

    /// 启动本地普通权限兜底索引服务（若前两级不可用则自动后台建索）
    pub fn start_local_index(&self, force_rebuild: bool) {
        self.local.start_background_services(force_rebuild);
    }

    pub fn trigger_local_rebuild(&self) {
        self.local.trigger_rebuild();
    }

    pub fn update_excludes(&self, exclude_dirs: Vec<String>) {
        self.local.update_excludes(exclude_dirs);
    }

    pub fn local_indexed_count(&self) -> usize {
        self.local.indexed_count()
    }

    /// 返回当前实际生效的搜索引擎名称（供设置页展示）
    pub fn active_backend_name(&self) -> &'static str {
        if let Ok(guard) = self.usn_backend.read()
            && let Some(usn) = guard.as_ref()
            && usn.is_available()
        {
            return usn.backend_name();
        }
        if self.everything.is_available() {
            return self.everything.backend_name();
        }
        self.local.backend_name()
    }

    /// 按 1 → 2 → 3 优先级可中断检索全盘文件（输入变化时立刻中止本地百万级扫描）
    pub fn search_cancellable(
        &self,
        query: &str,
        filter: FileFilter,
        limit: usize,
        is_cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Vec<FileMatch> {
        if query.trim().is_empty() || limit == 0 || is_cancelled() {
            return Vec::new();
        }

        if let Ok(guard) = self.usn_backend.read()
            && let Some(usn) = guard.as_ref()
            && usn.is_available()
        {
            if is_cancelled() {
                return Vec::new();
            }
            let hits = usn.search(query, filter, limit);
            if !hits.is_empty() {
                return hits;
            }
        }

        if is_cancelled() {
            return Vec::new();
        }

        if self.everything.is_available() {
            let hits = self.everything.search(query, filter, limit);
            // 若 Everything 返回结果，或仍在正常可用态未因权限降级，则直接采用
            if !hits.is_empty() || self.everything.is_available() {
                return hits;
            }
        }

        self.local
            .search_cancellable(query, filter, limit, is_cancelled)
    }
}
