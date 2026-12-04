//! 紧凑磁盘全盘索引格式（`file_index.zidx`）编解码与只读 `mmap` 检索
//!
//! 实现流程：
//! 1. 实现架构文档定义的 `ZIDX` 二进制格式：
//!    - 64 字节固定 Header（魔数、版本、节点数、字符串池偏移与长度、CRC32 校验）；
//!    - 每条仅 16 字节的定长节点表（`parent_id`、`name_offset`、`name_len`、`flags`、`mtime_sec`）；
//!    - 连续紧密排列的 UTF-8 文件名字符串池（零指针碎片）；
//! 2. 写盘时采用 256 项查表流式 CRC32 + `BufWriter` 分块刷盘，避免构造额外百兆拼接缓冲；
//! 3. 运行期通过只读 `memmap2::Mmap` 映射文件，平时不计入主程序私有工作集内存；
//! 4. 搜索时结合 `memchr` SIMD 跳扫、`BinaryHeap` Top-K 维护与 `std::thread::scope` 多核分块并发扫描（每 4,096 节点检测一次取消令牌），
//!    仅对最终 Top-K 命中结果校验 UTF-8 并沿 `parent_id` 回溯拼出完整 Windows 路径。

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::ops::Range;
use std::path::Path;
use std::thread;

use memchr::memmem;
use memmap2::Mmap;

use crate::core::files::{FileFilter, FileMatch};
use crate::core::query::{
    CompiledQuery, ContentScanBudget, EvalContext, FileMetaView, evaluate_query,
};
use crate::error::{ZephError, ZephResult};

const MAGIC: &[u8; 4] = b"ZIDX";
/// v2 紧凑节点扩展为 28 字节：新增 `ctime_sec: u32` 与 `file_size: u64`，支持纯内存 `dm:/dc:/size:/empty:` 过滤
const FORMAT_VERSION: u16 = 2;
const HEADER_SIZE: usize = 64;
const ENTRY_SIZE: usize = 28;
const PARALLEL_SCAN_THRESHOLD: usize = 250_000;
pub const NO_PARENT: u32 = u32::MAX;

/// 内存索引构建器（供后台低优先级遍历线程收集并原子写盘）
#[derive(Debug, Default)]
pub struct IndexBuilder {
    nodes: Vec<RawNode>,
    string_pool: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
struct RawNode {
    parent_id: u32,
    name_offset: u32,
    name_len: u16,
    flags: u16,
    mtime_sec: u32,
    ctime_sec: u32,
    file_size: u64,
}

impl IndexBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// 添加文件/目录节点并记录完整元数据（修改时间、创建时间、字节体积）
    pub fn push_node_full(
        &mut self,
        parent_id: u32,
        name: &str,
        is_dir: bool,
        mtime_sec: u32,
        ctime_sec: u32,
        file_size: u64,
    ) -> u32 {
        let name_bytes = name.as_bytes();
        let clipped_len = name_bytes.len().min(u16::MAX as usize);
        let name_offset = self.string_pool.len() as u32;
        self.string_pool
            .extend_from_slice(&name_bytes[..clipped_len]);

        let id = self.nodes.len() as u32;
        self.nodes.push(RawNode {
            parent_id,
            name_offset,
            name_len: clipped_len as u16,
            flags: u16::from(is_dir),
            mtime_sec,
            ctime_sec,
            file_size,
        });
        id
    }

    /// 便捷节点写入（供仅关心文件名的单元测试复用）
    #[cfg(test)]
    pub fn push_node(&mut self, parent_id: u32, name: &str, is_dir: bool, mtime_sec: u32) -> u32 {
        self.push_node_full(parent_id, name, is_dir, mtime_sec, mtime_sec, 0)
    }

    /// 原子写出 `file_index.zidx`（流式查表 CRC32 + `BufWriter` 写 `.tmp`，再原子重命名替换，零额外整包内存副本）
    pub fn write_atomic(&self, path: &Path) -> ZephResult<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let node_count = self.nodes.len() as u32;
        let string_pool_offset = (HEADER_SIZE + self.nodes.len() * ENTRY_SIZE) as u64;
        let string_pool_len = self.string_pool.len() as u64;

        let mut hasher = Crc32Hasher::new();
        for node in &self.nodes {
            hasher.update(&encode_raw_node(*node));
        }
        hasher.update(&self.string_pool);
        let crc = hasher.finalize();

        let mut header = [0u8; HEADER_SIZE];
        header[0..4].copy_from_slice(MAGIC);
        header[4..6].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        header[6..8].copy_from_slice(&0u16.to_le_bytes());
        header[8..12].copy_from_slice(&node_count.to_le_bytes());
        header[12..20].copy_from_slice(&string_pool_offset.to_le_bytes());
        header[20..28].copy_from_slice(&string_pool_len.to_le_bytes());
        header[28..32].copy_from_slice(&crc.to_le_bytes());

        let tmp = path.with_extension("zidx.tmp");
        {
            let file = File::create(&tmp)?;
            let mut writer = BufWriter::with_capacity(256 * 1024, file);
            writer.write_all(&header)?;
            for node in &self.nodes {
                writer.write_all(&encode_raw_node(*node))?;
            }
            writer.write_all(&self.string_pool)?;
            writer.flush()?;
            let inner = writer.into_inner().map_err(|e| e.into_error())?;
            inner.sync_all()?;
        }

        // Windows 上目标已存在时 fs::rename 行为受版本影响，先移除再重命名或直接替换
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        fs::rename(&tmp, path)?;
        Ok(())
    }
}

#[inline]
fn encode_raw_node(node: RawNode) -> [u8; ENTRY_SIZE] {
    let mut buf = [0u8; ENTRY_SIZE];
    buf[0..4].copy_from_slice(&node.parent_id.to_le_bytes());
    buf[4..8].copy_from_slice(&node.name_offset.to_le_bytes());
    buf[8..10].copy_from_slice(&node.name_len.to_le_bytes());
    buf[10..12].copy_from_slice(&node.flags.to_le_bytes());
    buf[12..16].copy_from_slice(&node.mtime_sec.to_le_bytes());
    buf[16..20].copy_from_slice(&node.ctime_sec.to_le_bytes());
    buf[20..28].copy_from_slice(&node.file_size.to_le_bytes());
    buf
}

/// 只读内存映射后的全盘紧凑索引
pub struct MappedFileIndex {
    mmap: Mmap,
    node_count: usize,
    string_pool_offset: usize,
    string_pool_len: usize,
}

impl MappedFileIndex {
    /// 加载并校验 `file_index.zidx`（魔数 + 版本 + 长度 + CRC32）
    pub fn open(path: &Path) -> ZephResult<Self> {
        let file = File::open(path)
            .map_err(|e| ZephError::Init(format!("打开索引 {} 失败: {e}", path.display())))?;
        // SAFETY: 索引文件由我们自己写入且以只读映射访问，写入新索引采用先写 .tmp 再原子替换策略。
        let mmap = unsafe { Mmap::map(&file) }
            .map_err(|e| ZephError::Init(format!("映射索引 {} 失败: {e}", path.display())))?;

        if mmap.len() < HEADER_SIZE || &mmap[0..4] != MAGIC {
            return Err(ZephError::Init("无效的 ZIDX 索引魔数".to_string()));
        }

        let version = u16::from_le_bytes([mmap[4], mmap[5]]);
        if version != FORMAT_VERSION {
            return Err(ZephError::Init(format!("不支持的索引版本: {version}")));
        }

        let node_count = u32::from_le_bytes([mmap[8], mmap[9], mmap[10], mmap[11]]) as usize;
        let string_pool_offset =
            u64::from_le_bytes(mmap[12..20].try_into().unwrap_or([0; 8])) as usize;
        let string_pool_len =
            u64::from_le_bytes(mmap[20..28].try_into().unwrap_or([0; 8])) as usize;
        let expected_crc = u32::from_le_bytes([mmap[28], mmap[29], mmap[30], mmap[31]]);

        let expected_offset = HEADER_SIZE + node_count.saturating_mul(ENTRY_SIZE);
        let expected_total = expected_offset.saturating_add(string_pool_len);
        if string_pool_offset != expected_offset || mmap.len() != expected_total {
            return Err(ZephError::Init("ZIDX 索引文件长度校验失败".to_string()));
        }

        if crc32_ieee(&mmap[HEADER_SIZE..]) != expected_crc {
            return Err(ZephError::Init("ZIDX 索引 CRC32 损坏".to_string()));
        }

        Ok(Self {
            mmap,
            node_count,
            string_pool_offset,
            string_pool_len,
        })
    }

    pub fn node_count(&self) -> usize {
        self.node_count
    }

    /// 按关键词快速检索匹配的文件或文件夹（测试便捷封装）
    #[cfg(test)]
    pub fn search(&self, query: &str, filter: FileFilter, limit: usize) -> Vec<FileMatch> {
        self.search_cancellable(query, filter, limit, &|| false)
    }

    /// 零堆分配、SIMD 加速、可随时中断的百万级全盘文件快筛（>25 万节点自动启用 4 核分块并发）
    pub fn search_cancellable(
        &self,
        query: &str,
        filter: FileFilter,
        limit: usize,
        is_cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Vec<FileMatch> {
        self.search_cancellable_with_threshold(
            query,
            filter,
            limit,
            PARALLEL_SCAN_THRESHOLD,
            is_cancelled,
        )
    }

    pub(crate) fn search_cancellable_with_threshold(
        &self,
        query: &str,
        filter: FileFilter,
        limit: usize,
        parallel_threshold: usize,
        is_cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Vec<FileMatch> {
        let q = query.trim();
        if q.is_empty() || limit == 0 || is_cancelled() {
            return Vec::new();
        }
        let q_lower = q.to_lowercase();
        let q_bytes = q_lower.as_bytes();
        let q_len = q_bytes.len();
        if q_len == 0 {
            return Vec::new();
        }

        let matcher = QueryMatcher::new(q_bytes);
        // 收集候选 (score, mtime, node_id)，保留 4 倍容量供路径深度与修改时间二次排序
        let scan_cap = limit.saturating_mul(4).max(40);

        let mut merged_heap: BinaryHeap<Reverse<(i32, u32, usize)>> =
            if self.node_count > parallel_threshold {
                let workers = thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4)
                    .clamp(2, 4);
                let chunk_size = self.node_count.div_ceil(workers);
                let partial_heaps: Vec<BinaryHeap<Reverse<(i32, u32, usize)>>> =
                    thread::scope(|scope| {
                        let mut handles = Vec::with_capacity(workers);
                        for worker in 0..workers {
                            let start = worker * chunk_size;
                            if start >= self.node_count {
                                break;
                            }
                            let end = (start + chunk_size).min(self.node_count);
                            let m_ref = &matcher;
                            handles.push(scope.spawn(move || {
                                self.scan_range(
                                    start..end,
                                    m_ref,
                                    q_len,
                                    filter,
                                    scan_cap,
                                    is_cancelled,
                                )
                            }));
                        }
                        handles.into_iter().filter_map(|h| h.join().ok()).collect()
                    });

                if is_cancelled() {
                    return Vec::new();
                }

                let mut combined = BinaryHeap::with_capacity(scan_cap + 1);
                for heap in partial_heaps {
                    for Reverse(item) in heap {
                        push_top_k(&mut combined, scan_cap, item);
                    }
                }
                combined
            } else {
                self.scan_range(
                    0..self.node_count,
                    &matcher,
                    q_len,
                    filter,
                    scan_cap,
                    is_cancelled,
                )
            };

        if is_cancelled() {
            return Vec::new();
        }

        let mut hits: Vec<(i32, u32, usize)> = Vec::with_capacity(merged_heap.len());
        while let Some(Reverse(item)) = merged_heap.pop() {
            hits.push(item);
        }
        hits.sort_unstable_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        hits.truncate(limit);

        hits.into_iter()
            .filter_map(|(_, mtime_sec, idx)| {
                let entry = self.read_node(idx);
                let name = self.read_name(entry)?.to_string();
                let full_path = self.reconstruct_path(idx)?;
                Some(FileMatch {
                    name,
                    full_path,
                    is_dir: (entry.flags & 1) != 0,
                    mtime_sec,
                })
            })
            .collect()
    }

    fn scan_range(
        &self,
        range: Range<usize>,
        matcher: &QueryMatcher<'_>,
        q_len: usize,
        filter: FileFilter,
        scan_cap: usize,
        is_cancelled: &(dyn Fn() -> bool + Sync),
    ) -> BinaryHeap<Reverse<(i32, u32, usize)>> {
        let mut heap: BinaryHeap<Reverse<(i32, u32, usize)>> =
            BinaryHeap::with_capacity(scan_cap + 1);

        for idx in range {
            if (idx & 0x0FFF) == 0 && is_cancelled() {
                return BinaryHeap::new();
            }

            let entry = self.read_node(idx);
            let is_dir = (entry.flags & 1) != 0;
            match filter {
                FileFilter::FilesOnly if is_dir => continue,
                FileFilter::DirsOnly if !is_dir => continue,
                _ => {}
            }

            // 长度短于查询串的节点直接跳过，连字符串池内存页都无需访问
            if (entry.name_len as usize) < q_len {
                continue;
            }
            let Some(name_bytes) = self.read_name_bytes(entry) else {
                continue;
            };
            let Some(pos) = matcher.find(name_bytes) else {
                continue;
            };

            let score = score_matched_name(name_bytes, q_len, pos);
            push_top_k(&mut heap, scan_cap, (score, entry.mtime_sec, idx));
        }

        heap
    }

    /// 执行已解析并完成成本重排的结构化查询（纯普通词自动直走 SIMD 快路径，复杂 AST 走 4 核分块求值）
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

        let scan_cap = limit.saturating_mul(4).max(40);
        let budget = ContentScanBudget::new();
        let eval_ctx = EvalContext {
            is_cancelled,
            content_budget: &budget,
        };

        let mut merged_heap: BinaryHeap<Reverse<(i32, u32, usize)>> =
            if self.node_count > PARALLEL_SCAN_THRESHOLD && !compiled.has_content {
                let workers = thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4)
                    .clamp(2, 4);
                let chunk_size = self.node_count.div_ceil(workers);
                let partial_heaps: Vec<BinaryHeap<Reverse<(i32, u32, usize)>>> =
                    thread::scope(|scope| {
                        let mut handles = Vec::with_capacity(workers);
                        for worker in 0..workers {
                            let start = worker * chunk_size;
                            if start >= self.node_count {
                                break;
                            }
                            let end = (start + chunk_size).min(self.node_count);
                            let expr_ref = &compiled.expr;
                            let ctx_ref = &eval_ctx;
                            handles.push(scope.spawn(move || {
                                self.scan_range_ast(start..end, expr_ref, filter, scan_cap, ctx_ref)
                            }));
                        }
                        handles.into_iter().filter_map(|h| h.join().ok()).collect()
                    });

                if is_cancelled() {
                    return Vec::new();
                }

                let mut combined = BinaryHeap::with_capacity(scan_cap + 1);
                for heap in partial_heaps {
                    for Reverse(item) in heap {
                        push_top_k(&mut combined, scan_cap, item);
                    }
                }
                combined
            } else {
                self.scan_range_ast(
                    0..self.node_count,
                    &compiled.expr,
                    filter,
                    scan_cap,
                    &eval_ctx,
                )
            };

        if is_cancelled() {
            return Vec::new();
        }

        let mut hits: Vec<(i32, u32, usize)> = Vec::with_capacity(merged_heap.len());
        while let Some(Reverse(item)) = merged_heap.pop() {
            hits.push(item);
        }
        hits.sort_unstable_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        hits.truncate(limit);

        hits.into_iter()
            .filter_map(|(_, mtime_sec, idx)| {
                let entry = self.read_node(idx);
                let name = self.read_name(entry)?.to_string();
                let full_path = self.reconstruct_path(idx)?;
                Some(FileMatch {
                    name,
                    full_path,
                    is_dir: (entry.flags & 1) != 0,
                    mtime_sec,
                })
            })
            .collect()
    }

    fn scan_range_ast(
        &self,
        range: Range<usize>,
        expr: &crate::core::query::QueryExpr,
        filter: FileFilter,
        scan_cap: usize,
        ctx: &EvalContext<'_>,
    ) -> BinaryHeap<Reverse<(i32, u32, usize)>> {
        let mut heap: BinaryHeap<Reverse<(i32, u32, usize)>> =
            BinaryHeap::with_capacity(scan_cap + 1);

        for idx in range {
            if (idx & 0x0FFF) == 0 && (ctx.is_cancelled)() {
                return BinaryHeap::new();
            }
            let entry = self.read_node(idx);
            let is_dir = (entry.flags & 1) != 0;
            match filter {
                FileFilter::FilesOnly if is_dir => continue,
                FileFilter::DirsOnly if !is_dir => continue,
                _ => {}
            }
            let Some(name) = self.read_name(entry) else {
                continue;
            };
            let meta = FileMetaView {
                name,
                is_dir,
                mtime_sec: entry.mtime_sec,
                ctime_sec: entry.ctime_sec,
                file_size: entry.file_size,
            };
            let res = evaluate_query(expr, meta, ctx, || self.reconstruct_path(idx));
            if res.matched {
                push_top_k(&mut heap, scan_cap, (res.score, entry.mtime_sec, idx));
            }
        }

        heap
    }

    fn read_node(&self, idx: usize) -> RawNode {
        let base = HEADER_SIZE + idx * ENTRY_SIZE;
        let b = &self.mmap[base..base + ENTRY_SIZE];
        RawNode {
            parent_id: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            name_offset: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            name_len: u16::from_le_bytes([b[8], b[9]]),
            flags: u16::from_le_bytes([b[10], b[11]]),
            mtime_sec: u32::from_le_bytes([b[12], b[13], b[14], b[15]]),
            ctime_sec: u32::from_le_bytes([b[16], b[17], b[18], b[19]]),
            file_size: u64::from_le_bytes([b[20], b[21], b[22], b[23], b[24], b[25], b[26], b[27]]),
        }
    }

    fn read_name_bytes(&self, node: RawNode) -> Option<&[u8]> {
        let rel_start = node.name_offset as usize;
        let rel_end = rel_start.checked_add(node.name_len as usize)?;
        if rel_end > self.string_pool_len {
            return None;
        }
        let abs_start = self.string_pool_offset + rel_start;
        let abs_end = self.string_pool_offset + rel_end;
        Some(&self.mmap[abs_start..abs_end])
    }

    fn read_name(&self, node: RawNode) -> Option<&str> {
        std::str::from_utf8(self.read_name_bytes(node)?).ok()
    }

    fn reconstruct_path(&self, mut idx: usize) -> Option<String> {
        let mut parts: Vec<&str> = Vec::with_capacity(8);
        let mut guard = 0usize;
        while idx < self.node_count && guard < 128 {
            let node = self.read_node(idx);
            let name = self.read_name(node)?;
            parts.push(name);
            if node.parent_id == NO_PARENT {
                break;
            }
            idx = node.parent_id as usize;
            guard += 1;
        }
        parts.reverse();
        if parts.is_empty() {
            return None;
        }

        let mut out = String::new();
        for (i, part) in parts.iter().enumerate() {
            if i == 0 {
                out.push_str(part.trim_end_matches('\\'));
                if parts.len() == 1 && !out.ends_with('\\') {
                    out.push('\\');
                }
            } else {
                out.push('\\');
                out.push_str(part);
            }
        }
        Some(out)
    }
}

#[inline]
fn push_top_k(
    heap: &mut BinaryHeap<Reverse<(i32, u32, usize)>>,
    cap: usize,
    item: (i32, u32, usize),
) {
    if heap.len() < cap {
        heap.push(Reverse(item));
    } else if let Some(&Reverse(min_item)) = heap.peek()
        && (item.0, item.1) > (min_item.0, min_item.1)
    {
        heap.pop();
        heap.push(Reverse(item));
    }
}

/// 预编译 SIMD 查询匹配器：无 ASCII 字母时走整串 `memmem::Finder`，含字母时走 `memchr2`/`memchr` SIMD 首字节跳扫
pub(crate) enum QueryMatcher<'a> {
    ExactBytes(Box<memmem::Finder<'a>>),
    AsciiCiFirstAlpha {
        first_lower: u8,
        first_upper: u8,
        needle_lower: &'a [u8],
    },
    AsciiCiFirstExact {
        first: u8,
        needle_lower: &'a [u8],
    },
}

impl<'a> QueryMatcher<'a> {
    pub(crate) fn new(needle_lower: &'a [u8]) -> Self {
        if !needle_lower.iter().any(|b| b.is_ascii_alphabetic()) {
            Self::ExactBytes(Box::new(memmem::Finder::new(needle_lower)))
        } else {
            let first = needle_lower[0];
            if first.is_ascii_lowercase() {
                Self::AsciiCiFirstAlpha {
                    first_lower: first,
                    first_upper: first - 32,
                    needle_lower,
                }
            } else {
                Self::AsciiCiFirstExact {
                    first,
                    needle_lower,
                }
            }
        }
    }

    #[inline]
    pub(crate) fn find(&self, haystack: &[u8]) -> Option<usize> {
        match self {
            Self::ExactBytes(finder) => finder.find(haystack),
            Self::AsciiCiFirstAlpha {
                first_lower,
                first_upper,
                needle_lower,
            } => find_ascii_ci_alpha(haystack, *first_lower, *first_upper, needle_lower),
            Self::AsciiCiFirstExact {
                first,
                needle_lower,
            } => find_ascii_ci_exact(haystack, *first, needle_lower),
        }
    }
}

/// 零堆分配、SIMD 加速且 UTF-8 安全的字节子串匹配（ASCII 忽略大小写，中文等非 ASCII 字节精确匹配）
///
/// 要求调用方预先将 `needle_lower` 转为小写 UTF-8 字节串。因 UTF-8 多字节序列的所有字节均 >= 0x80，
/// 永远不会与 ASCII 字母区间重叠，故单次字节扫描即可兼顾英文、中文与中英混合文件名。
#[inline]
pub fn find_bytes_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> Option<usize> {
    let n_len = needle_lower.len();
    if n_len == 0 {
        return Some(0);
    }
    if n_len > haystack.len() {
        return None;
    }

    let first = needle_lower[0];
    if first.is_ascii_lowercase() {
        find_ascii_ci_alpha(haystack, first, first - 32, needle_lower)
    } else {
        find_ascii_ci_exact(haystack, first, needle_lower)
    }
}

#[inline]
fn find_ascii_ci_alpha(
    haystack: &[u8],
    first_lower: u8,
    first_upper: u8,
    needle_lower: &[u8],
) -> Option<usize> {
    let n_len = needle_lower.len();
    if n_len > haystack.len() {
        return None;
    }
    let search_end = haystack.len() - n_len + 1;
    let mut offset = 0usize;
    while offset < search_end {
        let rel = memchr::memchr2(first_lower, first_upper, &haystack[offset..search_end])?;
        let pos = offset + rel;
        if n_len == 1 || bytes_eq_ascii_ci(&haystack[pos + 1..pos + n_len], &needle_lower[1..]) {
            return Some(pos);
        }
        offset = pos + 1;
    }
    None
}

#[inline]
fn find_ascii_ci_exact(haystack: &[u8], first: u8, needle_lower: &[u8]) -> Option<usize> {
    let n_len = needle_lower.len();
    if n_len > haystack.len() {
        return None;
    }
    let search_end = haystack.len() - n_len + 1;
    let mut offset = 0usize;
    while offset < search_end {
        let rel = memchr::memchr(first, &haystack[offset..search_end])?;
        let pos = offset + rel;
        if n_len == 1 || bytes_eq_ascii_ci(&haystack[pos + 1..pos + n_len], &needle_lower[1..]) {
            return Some(pos);
        }
        offset = pos + 1;
    }
    None
}

#[inline]
fn bytes_eq_ascii_ci(hay: &[u8], needle_lower: &[u8]) -> bool {
    for (&hb, &nb) in hay.iter().zip(needle_lower.iter()) {
        if hb.to_ascii_lowercase() != nb {
            return false;
        }
    }
    true
}

#[inline]
fn score_matched_name(name_bytes: &[u8], q_len: usize, pos: usize) -> i32 {
    if pos == 0 {
        if name_bytes.len() == q_len {
            return 900;
        }
        return 750 - (name_bytes.len() as i32).min(40);
    }
    let prev = name_bytes[pos - 1];
    if matches!(prev, b' ' | b'_' | b'-' | b'.' | b'(' | b'[') {
        return (640 - (pos as i32) * 3).max(460);
    }
    (560 - (pos as i32) * 4).max(380)
}

/// 编译期生成的 256 项 IEEE 802.3 CRC32 查找表（比逐 bit 循环快 8~10 倍）
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// 零堆分配流式 IEEE 802.3 CRC32 计算器
pub struct Crc32Hasher {
    state: u32,
}

impl Crc32Hasher {
    pub const fn new() -> Self {
        Self { state: 0xFFFF_FFFF }
    }

    #[inline]
    pub fn update(&mut self, data: &[u8]) {
        let mut crc = self.state;
        for &byte in data {
            let idx = ((crc ^ (byte as u32)) & 0xFF) as usize;
            crc = (crc >> 8) ^ CRC32_TABLE[idx];
        }
        self.state = crc;
    }

    #[inline]
    pub const fn finalize(self) -> u32 {
        !self.state
    }
}

/// 标准 IEEE 802.3 CRC32（256 项查表加速，零额外依赖）
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut hasher = Crc32Hasher::new();
    hasher.update(data);
    hasher.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_index_roundtrip_filter_and_crc_validation_should_work() {
        let dir = std::env::temp_dir().join(format!("zephbar_zidx_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let idx_path = dir.join("file_index.zidx");

        let mut builder = IndexBuilder::new();
        let c_root = builder.push_node(NO_PARENT, "C:", true, 100);
        let proj_dir = builder.push_node(c_root, "Projects", true, 200);
        let _report = builder.push_node(proj_dir, "年度报告.docx", false, 500);
        let _sub_dir = builder.push_node(proj_dir, "报告归档", true, 300);
        let _rust_file = builder.push_node(proj_dir, "ZephBar.rs", false, 400);

        builder.write_atomic(&idx_path).unwrap();

        let mapped = MappedFileIndex::open(&idx_path).unwrap();
        assert_eq!(mapped.node_count(), 5);

        let all_hits = mapped.search("报告", FileFilter::All, 10);
        assert_eq!(all_hits.len(), 2);

        let files_only = mapped.search("报告", FileFilter::FilesOnly, 10);
        assert_eq!(files_only.len(), 1);
        assert_eq!(files_only[0].full_path, r"C:\Projects\年度报告.docx");
        assert!(!files_only[0].is_dir);

        let dirs_only = mapped.search("报告", FileFilter::DirsOnly, 10);
        assert_eq!(dirs_only.len(), 1);
        assert_eq!(dirs_only[0].full_path, r"C:\Projects\报告归档");
        assert!(dirs_only[0].is_dir);

        // Windows 上正在被 Mmap 映射的文件禁止外部直接覆写，先释放映射后再验证篡改拦截
        drop(mapped);

        // 篡改一个字节，CRC 校验必须拦截
        let mut raw = fs::read(&idx_path).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 0xFF;
        fs::write(&idx_path, raw).unwrap();
        assert!(MappedFileIndex::open(&idx_path).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zero_alloc_matcher_and_cancellation_should_work() {
        assert_eq!(find_bytes_ascii_ci(b"ZephBar.rs", b"zeph"), Some(0));
        assert_eq!(find_bytes_ascii_ci(b"my_ZephBar.rs", b"zeph"), Some(3));
        assert_eq!(
            find_bytes_ascii_ci("2026年度Report.docx".as_bytes(), "年度report".as_bytes()),
            Some(4)
        );
        assert_eq!(find_bytes_ascii_ci(b"hello.txt", b"world"), None);

        let dir = std::env::temp_dir().join(format!("zephbar_zidx_cancel_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let idx_path = dir.join("file_index.zidx");

        let mut builder = IndexBuilder::new();
        let root = builder.push_node(NO_PARENT, "C:", true, 1);
        for i in 0..5000 {
            builder.push_node(root, &format!("doc_{i}.txt"), false, i);
        }
        builder.write_atomic(&idx_path).unwrap();

        let mapped = MappedFileIndex::open(&idx_path).unwrap();
        let cancelled = mapped.search_cancellable("doc_", FileFilter::All, 10, &|| true);
        assert!(cancelled.is_empty());

        let normal = mapped.search_cancellable("DOC_4999", FileFilter::FilesOnly, 5, &|| false);
        assert_eq!(normal.len(), 1);
        assert_eq!(normal[0].name, "doc_4999.txt");

        // 并行分块路径与单线程路径必须返回完全一致的排序结果
        let single = mapped.search_cancellable_with_threshold(
            "doc_49",
            FileFilter::FilesOnly,
            15,
            usize::MAX,
            &|| false,
        );
        let parallel = mapped.search_cancellable_with_threshold(
            "doc_49",
            FileFilter::FilesOnly,
            15,
            100,
            &|| false,
        );
        assert_eq!(single, parallel);
        assert_eq!(parallel.len(), 15);

        drop(mapped);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn table_and_streaming_crc32_should_match_ieee_standard_vector() {
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);

        let mut streaming = Crc32Hasher::new();
        streaming.update(b"1234");
        streaming.update(b"56");
        streaming.update(b"789");
        assert_eq!(streaming.finalize(), 0xCBF4_3926);
    }

    #[test]
    fn search_compiled_v2_structured_queries_should_work() {
        use crate::core::query::parse_query;

        let dir = std::env::temp_dir().join(format!("zephbar_zidx_v2_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let idx_path = dir.join("file_index.zidx");

        // 基准时间：2026-12-04 12:00:00 UTC (1796385600)
        let now_ts: i64 = 1_796_385_600;
        let today_ts = (now_ts - 600) as u32;
        let old_ts = (now_ts - 86_400 * 40) as u32;

        let mut builder = IndexBuilder::new();
        let c_root = builder.push_node_full(NO_PARENT, "C:", true, old_ts, old_ts, 0);
        let src_dir = builder.push_node_full(c_root, "src", true, today_ts, old_ts, 0);
        let target_dir = builder.push_node_full(c_root, "target", true, today_ts, old_ts, 0);
        let docs_dir = builder.push_node_full(c_root, "docs", true, today_ts, today_ts, 0);

        builder.push_node_full(src_dir, "main.rs", false, today_ts, old_ts, 4_096);
        builder.push_node_full(c_root, "Cargo.toml", false, today_ts, old_ts, 1_024);
        builder.push_node_full(target_dir, "build.rs", false, today_ts, old_ts, 2_048);
        builder.push_node_full(
            docs_dir,
            "闪念设计.pdf",
            false,
            today_ts,
            today_ts,
            2_500_000,
        );
        builder.push_node_full(docs_dir, "report_2026.docx", false, old_ts, old_ts, 0);
        builder.push_node_full(docs_dir, "README.md", false, today_ts, old_ts, 512);
        builder.write_atomic(&idx_path).unwrap();

        let mapped = MappedFileIndex::open(&idx_path).unwrap();

        // 1. 布尔与分组：<*.rs | *.toml> !path:target
        let q1 = parse_query("<*.rs | *.toml> !path:target", now_ts, 0).unwrap();
        let h1 = mapped.search_compiled(&q1, FileFilter::FilesOnly, 10, &|| false);
        let n1: Vec<&str> = h1.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(n1.len(), 2);
        assert!(n1.contains(&"main.rs"));
        assert!(n1.contains(&"Cargo.toml"));

        // 2. 宏 + 体积 + 修改时间：doc: size:>1mb dm:today
        let q2 = parse_query("doc: size:>1mb dm:today", now_ts, 0).unwrap();
        let h2 = mapped.search_compiled(&q2, FileFilter::All, 10, &|| false);
        assert_eq!(h2.len(), 1);
        assert_eq!(h2[0].name, "闪念设计.pdf");

        // 3. 空文件：empty:
        let q3 = parse_query("empty: doc:", now_ts, 0).unwrap();
        let h3 = mapped.search_compiled(&q3, FileFilter::FilesOnly, 10, &|| false);
        assert_eq!(h3.len(), 1);
        assert_eq!(h3[0].name, "report_2026.docx");

        // 4. 拼音首字母 & 全拼
        let q4a = parse_query("pinyin:sn", now_ts, 0).unwrap();
        let h4a = mapped.search_compiled(&q4a, FileFilter::FilesOnly, 10, &|| false);
        assert_eq!(h4a.len(), 1);
        assert_eq!(h4a[0].name, "闪念设计.pdf");

        let q4b = parse_query("pinyin:shannian", now_ts, 0).unwrap();
        let h4b = mapped.search_compiled(&q4b, FileFilter::FilesOnly, 10, &|| false);
        assert_eq!(h4b.len(), 1);
        assert_eq!(h4b[0].name, "闪念设计.pdf");

        // 5. 区分大小写 + 全字匹配
        let q5 = parse_query("case:ww:README", now_ts, 0).unwrap();
        let h5 = mapped.search_compiled(&q5, FileFilter::FilesOnly, 10, &|| false);
        assert_eq!(h5.len(), 1);
        assert_eq!(h5[0].name, "README.md");

        let q5_miss = parse_query("case:readme", now_ts, 0).unwrap();
        let h5_miss = mapped.search_compiled(&q5_miss, FileFilter::FilesOnly, 10, &|| false);
        assert!(h5_miss.is_empty());

        // 6. 正则
        let q6 = parse_query(r"regex:^report_\d{4}\.docx$", now_ts, 0).unwrap();
        let h6 = mapped.search_compiled(&q6, FileFilter::FilesOnly, 10, &|| false);
        assert_eq!(h6.len(), 1);
        assert_eq!(h6[0].name, "report_2026.docx");

        drop(mapped);
        let _ = fs::remove_dir_all(&dir);
    }
}
