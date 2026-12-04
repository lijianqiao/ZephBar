//! 普通权限多线程全盘遍历 + `ReadDirectoryChangesW` 增量监听（三层搜索兜底引擎）
//!
//! 实现流程：
//! 1. 启动时先立即尝试只读 `mmap` 加载已有的 `file_index.zidx` 实现开机秒级可用；
//! 2. 随后在 `THREAD_PRIORITY_BELOW_NORMAL` 后台线程并发调用 Win32 `FindFirstFileExW`
//!    （`FindExInfoBasic` + `FIND_FIRST_EX_LARGE_FETCH`）枚举全部固定盘符的用户可读目录，
//!    自动跳过无权系统目录与黑名单，原子写回磁盘并热替换内存映射；
//! 3. 建完初始索引后对各盘符根目录启动 `ReadDirectoryChangesW(bWatchSubtree = TRUE)` 实时捕获增删改，
//!    写进内存小 Delta 表供检索瞬间合并；当 Delta 超过 2,000 条或收到溢出通知时自动重建 `.zidx`。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;

use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_REMOVED,
    FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_INFORMATION,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FIND_FIRST_EX_LARGE_FETCH, FindClose,
    FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, GetDriveTypeW,
    GetLogicalDrives, OPEN_EXISTING, ReadDirectoryChangesW, WIN32_FIND_DATAW,
};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::core::HSTRING;

use crate::core::files::compact_index::{
    IndexBuilder, MappedFileIndex, NO_PARENT, find_bytes_ascii_ci,
};
use crate::core::files::{FileFilter, FileMatch, FileSearchBackend};
use crate::core::query::{
    CompiledQuery, ContentScanBudget, EvalContext, FileMetaView, evaluate_query,
};

const DRIVE_FIXED: u32 = 3;
const DELTA_REBUILD_THRESHOLD: usize = 2000;

/// `(local_parent, name, is_dir, mtime_sec, ctime_sec, file_size)`
type WalkedNode = (u32, String, bool, u32, u32, u64);

#[derive(Debug, Clone)]
struct DeltaEntry {
    name: String,
    full_path: String,
    is_dir: bool,
    mtime_sec: u32,
    ctime_sec: u32,
    file_size: u64,
}

/// 内存轻量增量变更表（合并于只读 mmap 主索引之上）
#[derive(Debug, Default)]
struct DeltaIndex {
    /// full_path (lowercase key) -> DeltaEntry
    added: HashMap<String, DeltaEntry>,
    removed_lower: HashSet<String>,
}

/// 普通权限全盘文件索引引擎
pub struct LocalWalkBackend {
    index_path: PathBuf,
    exclude_dirs: RwLock<HashSet<String>>,
    mapped: RwLock<Option<MappedFileIndex>>,
    delta: RwLock<DeltaIndex>,
    indexed_count: AtomicUsize,
    rebuilding: AtomicBool,
}

impl LocalWalkBackend {
    /// 创建本地索引后端并立即尝试挂载上次持久化好的 `file_index.zidx`
    pub fn new(index_path: PathBuf, exclude_dirs: Vec<String>) -> Arc<Self> {
        let mapped = if index_path.is_file() {
            MappedFileIndex::open(&index_path).ok()
        } else {
            None
        };
        let count = mapped.as_ref().map_or(0, MappedFileIndex::node_count);
        let exclude_set = exclude_dirs
            .into_iter()
            .map(|s| s.to_lowercase())
            .collect::<HashSet<_>>();

        Arc::new(Self {
            index_path,
            exclude_dirs: RwLock::new(exclude_set),
            mapped: RwLock::new(mapped),
            delta: RwLock::new(DeltaIndex::default()),
            indexed_count: AtomicUsize::new(count),
            rebuilding: AtomicBool::new(false),
        })
    }

    pub fn update_excludes(&self, exclude_dirs: Vec<String>) {
        if let Ok(mut guard) = self.exclude_dirs.write() {
            *guard = exclude_dirs.into_iter().map(|s| s.to_lowercase()).collect();
        }
    }

    pub fn indexed_count(&self) -> usize {
        self.indexed_count.load(Ordering::Relaxed)
    }

    /// 在后台低优先级线程启动首次建索（若无磁盘索引则立刻扫，否则先启增量监听并可按需重建）
    pub fn start_background_services(self: &Arc<Self>, force_rebuild: bool) {
        let should_scan = force_rebuild || self.mapped.read().map(|g| g.is_none()).unwrap_or(true);
        if should_scan {
            self.trigger_rebuild();
        }
        self.spawn_drive_watchers();
    }

    /// 触发一次异步低优先级全盘重建
    pub fn trigger_rebuild(self: &Arc<Self>) {
        if self.rebuilding.swap(true, Ordering::AcqRel) {
            return;
        }
        let me = Arc::clone(self);
        thread::spawn(move || {
            set_current_thread_below_normal();
            me.rebuild_blocking();
            me.rebuilding.store(false, Ordering::Release);
        });
    }

    fn rebuild_blocking(&self) {
        let excludes = self
            .exclude_dirs
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let drives = enumerate_fixed_drives();
        if drives.is_empty() {
            return;
        }

        // 每个固定盘符并行扫描到独立子树，再拼入同一份紧凑索引
        let per_drive: Vec<(String, Vec<WalkedNode>)> = thread::scope(|scope| {
            let handles: Vec<_> = drives
                .into_iter()
                .map(|drive| {
                    let ex = &excludes;
                    scope.spawn(move || {
                        let nodes = walk_drive(&drive, ex);
                        (drive, nodes)
                    })
                })
                .collect();

            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });

        let mut builder = IndexBuilder::new();
        for (drive_root, nodes) in per_drive {
            // 挂入该盘符局部节点（第 0 项为盘符根）
            let mut id_map = Vec::with_capacity(nodes.len());
            for (local_parent, name, is_dir, mtime, ctime, file_size) in nodes {
                let global_parent = if local_parent == NO_PARENT {
                    NO_PARENT
                } else {
                    id_map
                        .get(local_parent as usize)
                        .copied()
                        .unwrap_or(NO_PARENT)
                };
                let global_id =
                    builder.push_node_full(global_parent, &name, is_dir, mtime, ctime, file_size);
                id_map.push(global_id);
            }
            let _ = drive_root;
        }

        // Windows 下正在被 Mmap 映射的文件禁止覆盖重命名，先写出 .tmp，再短暂卸载旧映射原子替换并立即重挂载
        let tmp_idx = self.index_path.with_extension("zidx.new");
        if builder.write_atomic(&tmp_idx).is_ok()
            && let Ok(mut m_guard) = self.mapped.write()
        {
            *m_guard = None;
            if self.index_path.exists() {
                let _ = std::fs::remove_file(&self.index_path);
            }
            if std::fs::rename(&tmp_idx, &self.index_path).is_ok()
                && let Ok(new_mapped) = MappedFileIndex::open(&self.index_path)
            {
                self.indexed_count
                    .store(new_mapped.node_count(), Ordering::Relaxed);
                *m_guard = Some(new_mapped);
                if let Ok(mut d_guard) = self.delta.write() {
                    d_guard.added.clear();
                    d_guard.removed_lower.clear();
                }
            }
        }
    }

    fn spawn_drive_watchers(self: &Arc<Self>) {
        for drive in enumerate_fixed_drives() {
            let me = Arc::clone(self);
            thread::spawn(move || {
                set_current_thread_below_normal();
                watch_drive_loop(me, &drive);
            });
        }
    }
    /// 支持取消令牌的本地索引检索（新按键到达时可毫秒级中止扫描）
    pub fn search_cancellable(
        &self,
        query: &str,
        filter: FileFilter,
        limit: usize,
        is_cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Vec<FileMatch> {
        let q = query.trim();
        if q.is_empty() || limit == 0 || is_cancelled() {
            return Vec::new();
        }
        let q_lower = q.to_lowercase();
        let q_bytes = q_lower.as_bytes();

        let mut results = if let Ok(guard) = self.mapped.read()
            && let Some(idx) = guard.as_ref()
        {
            idx.search_cancellable(q, filter, limit.saturating_add(16), is_cancelled)
        } else {
            Vec::new()
        };

        if is_cancelled() {
            return Vec::new();
        }

        if let Ok(d_guard) = self.delta.read() {
            if !d_guard.removed_lower.is_empty() {
                results.retain(|m| !d_guard.removed_lower.contains(&m.full_path.to_lowercase()));
            }
            for entry in d_guard.added.values() {
                match filter {
                    FileFilter::FilesOnly if entry.is_dir => continue,
                    FileFilter::DirsOnly if !entry.is_dir => continue,
                    _ => {}
                }
                if find_bytes_ascii_ci(entry.name.as_bytes(), q_bytes).is_some() {
                    results.push(FileMatch {
                        name: entry.name.clone(),
                        full_path: entry.full_path.clone(),
                        is_dir: entry.is_dir,
                        mtime_sec: entry.mtime_sec,
                    });
                }
            }
        }

        results.truncate(limit);
        results
    }

    /// 执行结构化编译查询（纯普通词自动走 SIMD 快路径，复杂 AST 走 v2 元数据成本重排扫描 + Delta 增量合并）
    pub fn search_compiled(
        &self,
        compiled: &CompiledQuery,
        filter: FileFilter,
        limit: usize,
        is_cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Vec<FileMatch> {
        if let Some(plain) = &compiled.plain_fast_term {
            return self.search_cancellable(plain, filter, limit, is_cancelled);
        }
        if limit == 0 || is_cancelled() {
            return Vec::new();
        }

        let mut results = if let Ok(guard) = self.mapped.read()
            && let Some(idx) = guard.as_ref()
        {
            idx.search_compiled(compiled, filter, limit.saturating_add(16), is_cancelled)
        } else {
            Vec::new()
        };

        if is_cancelled() {
            return Vec::new();
        }

        if let Ok(d_guard) = self.delta.read() {
            if !d_guard.removed_lower.is_empty() {
                results.retain(|m| !d_guard.removed_lower.contains(&m.full_path.to_lowercase()));
            }
            let budget = ContentScanBudget::new();
            let eval_ctx = EvalContext {
                is_cancelled,
                content_budget: &budget,
            };
            for entry in d_guard.added.values() {
                if is_cancelled() {
                    return Vec::new();
                }
                match filter {
                    FileFilter::FilesOnly if entry.is_dir => continue,
                    FileFilter::DirsOnly if !entry.is_dir => continue,
                    _ => {}
                }
                let meta = FileMetaView {
                    name: &entry.name,
                    is_dir: entry.is_dir,
                    mtime_sec: entry.mtime_sec,
                    ctime_sec: entry.ctime_sec,
                    file_size: entry.file_size,
                };
                if evaluate_query(&compiled.expr, meta, &eval_ctx, || {
                    Some(entry.full_path.clone())
                })
                .matched
                {
                    results.push(FileMatch {
                        name: entry.name.clone(),
                        full_path: entry.full_path.clone(),
                        is_dir: entry.is_dir,
                        mtime_sec: entry.mtime_sec,
                    });
                }
            }
        }

        results.truncate(limit);
        results
    }
}

impl FileSearchBackend for LocalWalkBackend {
    fn backend_name(&self) -> &'static str {
        "内置普通权限全盘索引"
    }

    fn is_available(&self) -> bool {
        true
    }

    fn search(&self, query: &str, filter: FileFilter, limit: usize) -> Vec<FileMatch> {
        self.search_cancellable(query, filter, limit, &|| false)
    }
}

fn watch_drive_loop(backend: Arc<LocalWalkBackend>, drive_root: &str) {
    let root_with_slash = if drive_root.ends_with('\\') {
        drive_root.to_string()
    } else {
        format!("{drive_root}\\")
    };
    let wide_root = HSTRING::from(root_with_slash.as_str());

    // SAFETY: 以共享只读目录监听方式打开盘符根目录，失败则静默退出该盘符监听线程。
    let dir_handle: HANDLE = unsafe {
        CreateFileW(
            &wide_root,
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .unwrap_or(INVALID_HANDLE_VALUE)
    };
    if dir_handle == INVALID_HANDLE_VALUE {
        return;
    }

    struct DirGuard(HANDLE);
    impl Drop for DirGuard {
        fn drop(&mut self) {
            // SAFETY: dir_handle 由 CreateFileW 成功打开。
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    let _dir_guard = DirGuard(dir_handle);

    // 使用 u32 数组确保底层缓冲严格满足 4 字节对齐（64KB = 16384 * 4 bytes）
    let mut aligned_words = vec![0u32; 16 * 1024];
    let byte_cap = aligned_words.len() * std::mem::size_of::<u32>();
    loop {
        let mut bytes_returned = 0u32;
        // SAFETY: aligned_words 满足 FILE_NOTIFY_INFORMATION 所需的 4 字节对齐，且阻塞期间独占可写。
        let res = unsafe {
            ReadDirectoryChangesW(
                dir_handle,
                aligned_words.as_mut_ptr().cast(),
                byte_cap as u32,
                true,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME,
                Some(&raw mut bytes_returned),
                None,
                None,
            )
        };
        if res.is_err() {
            // 发生内核缓冲溢出或设备拔出时清理并按需重建
            if bytes_returned == 0 {
                backend.trigger_rebuild();
            }
            thread::sleep(std::time::Duration::from_secs(2));
            continue;
        }
        if bytes_returned == 0 {
            continue;
        }

        let valid_len = (bytes_returned as usize).min(byte_cap);
        // SAFETY: aligned_words 连续有效且长度为 byte_cap 字节，仅读取内核实际写回的前 valid_len 字节。
        let buffer: &[u8] =
            unsafe { core::slice::from_raw_parts(aligned_words.as_ptr().cast::<u8>(), valid_len) };

        let mut need_rebuild = false;
        if let Ok(mut delta) = backend.delta.write() {
            let mut offset = 0usize;
            let hdr_size = std::mem::size_of::<FILE_NOTIFY_INFORMATION>();
            while offset.saturating_add(hdr_size) <= buffer.len() {
                // SAFETY: 已校验 offset + hdr_size <= buffer.len()，使用 read_unaligned 彻底消除引用对齐假设。
                let info = unsafe {
                    core::ptr::read_unaligned(
                        buffer[offset..].as_ptr().cast::<FILE_NOTIFY_INFORMATION>(),
                    )
                };
                let name_byte_len = info.FileNameLength as usize;
                let name_start = offset + std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName);
                if let Some(name_end) = name_start.checked_add(name_byte_len)
                    && name_end <= buffer.len()
                    && name_byte_len.is_multiple_of(2)
                {
                    let (pairs, _) = buffer[name_start..name_end].as_chunks::<2>();
                    let mut wide = Vec::with_capacity(pairs.len());
                    for &[lo, hi] in pairs {
                        wide.push(u16::from_le_bytes([lo, hi]));
                    }
                    let rel = String::from_utf16_lossy(&wide);
                    let full_path = format!("{root_with_slash}{rel}");
                    let lower_full = full_path.to_lowercase();
                    let file_name = Path::new(&full_path)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(&rel)
                        .to_string();

                    match info.Action {
                        FILE_ACTION_REMOVED | FILE_ACTION_RENAMED_OLD_NAME => {
                            delta.added.remove(&lower_full);
                            delta.removed_lower.insert(lower_full);
                        }
                        FILE_ACTION_ADDED | FILE_ACTION_RENAMED_NEW_NAME | FILE_ACTION_MODIFIED => {
                            let md = std::fs::metadata(&full_path).ok();
                            let is_dir = md
                                .as_ref()
                                .map(|m| m.is_dir())
                                .unwrap_or_else(|| Path::new(&full_path).is_dir());
                            let mtime_sec = md
                                .as_ref()
                                .and_then(|m| m.modified().ok())
                                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                                .map(|d| d.as_secs().min(u32::MAX as u64) as u32)
                                .unwrap_or(0);
                            let ctime_sec = md
                                .as_ref()
                                .and_then(|m| m.created().ok())
                                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                                .map(|d| d.as_secs().min(u32::MAX as u64) as u32)
                                .unwrap_or(mtime_sec);
                            let file_size = if is_dir {
                                0
                            } else {
                                md.as_ref().map(|m| m.len()).unwrap_or(0)
                            };
                            delta.removed_lower.remove(&lower_full);
                            delta.added.insert(
                                lower_full,
                                DeltaEntry {
                                    name: file_name,
                                    full_path,
                                    is_dir,
                                    mtime_sec,
                                    ctime_sec,
                                    file_size,
                                },
                            );
                        }
                        _ => {}
                    }
                }

                if info.NextEntryOffset == 0 {
                    break;
                }
                offset += info.NextEntryOffset as usize;
            }

            if delta.added.len() + delta.removed_lower.len() >= DELTA_REBUILD_THRESHOLD {
                need_rebuild = true;
            }
        }

        if need_rebuild {
            backend.trigger_rebuild();
        }
    }
}

fn walk_drive(drive_root: &str, excludes: &HashSet<String>) -> Vec<WalkedNode> {
    let mut nodes = Vec::with_capacity(65_536);
    let root_clean = drive_root.trim_end_matches('\\');
    nodes.push((NO_PARENT, root_clean.to_string(), true, 0, 0, 0));

    let mut stack: Vec<(u32, String)> = vec![(0, root_clean.to_string())];
    let mut find_data = WIN32_FIND_DATAW::default();

    while let Some((parent_id, dir_path)) = stack.pop() {
        let pattern = HSTRING::from(format!("{dir_path}\\*"));
        // SAFETY: FindFirstFileExW 使用 FindExInfoBasic + LARGE_FETCH 高速枚举目录项。
        let handle = unsafe {
            FindFirstFileExW(
                &pattern,
                FindExInfoBasic,
                (&raw mut find_data).cast(),
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_LARGE_FETCH,
            )
        };
        let Ok(handle) = handle else {
            continue;
        };

        loop {
            let name_end = find_data
                .cFileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(find_data.cFileName.len());
            let name = String::from_utf16_lossy(&find_data.cFileName[..name_end]);
            if name != "." && name != ".." {
                let is_dir = (find_data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                let is_reparse = (find_data.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;
                if is_dir && (is_reparse || excludes.contains(&name.to_lowercase())) {
                    // 跳过重解析点（软链/目录联接点）与黑名单垃圾目录，防止重复索引膨胀
                } else {
                    let mtime_sec = filetime_to_unix_u32(
                        find_data.ftLastWriteTime.dwLowDateTime,
                        find_data.ftLastWriteTime.dwHighDateTime,
                    );
                    let ctime_sec = filetime_to_unix_u32(
                        find_data.ftCreationTime.dwLowDateTime,
                        find_data.ftCreationTime.dwHighDateTime,
                    );
                    let file_size = if is_dir {
                        0
                    } else {
                        ((find_data.nFileSizeHigh as u64) << 32) | (find_data.nFileSizeLow as u64)
                    };
                    let id = nodes.len() as u32;
                    nodes.push((
                        parent_id,
                        name.clone(),
                        is_dir,
                        mtime_sec,
                        ctime_sec,
                        file_size,
                    ));
                    if is_dir {
                        stack.push((id, format!("{dir_path}\\{name}")));
                    }
                }
            }

            // SAFETY: handle 为 FindFirstFileExW 返回的有效枚举句柄。
            if unsafe { FindNextFileW(handle, &raw mut find_data) }.is_err() {
                break;
            }
        }

        // SAFETY: 枚举结束关闭查找句柄。
        unsafe {
            let _ = FindClose(handle);
        }
    }

    nodes
}

fn enumerate_fixed_drives() -> Vec<String> {
    // SAFETY: GetLogicalDrives 与 GetDriveTypeW 均为只读盘符枚举。
    let mask = unsafe { GetLogicalDrives() };
    let mut drives = Vec::new();
    for bit in 0..26 {
        if (mask & (1 << bit)) != 0 {
            let letter = (b'A' + bit as u8) as char;
            let root = format!("{letter}:\\");
            let wide = HSTRING::from(root.as_str());
            // SAFETY: wide 为合法以 NUL 结尾的盘符根路径字符串，GetDriveTypeW 为只读查询。
            let dtype = unsafe { GetDriveTypeW(&wide) };
            if dtype == DRIVE_FIXED {
                drives.push(format!("{letter}:"));
            }
        }
    }
    drives
}

fn filetime_to_unix_u32(low: u32, high: u32) -> u32 {
    let ticks = ((high as u64) << 32) | (low as u64);
    const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
    let unix = ticks.saturating_sub(EPOCH_DIFF_100NS) / 10_000_000;
    unix.min(u32::MAX as u64) as u32
}

fn set_current_thread_below_normal() {
    // SAFETY: 降低当前后台扫描线程优先级，绝不抢占前台 UI 与游戏。
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}
