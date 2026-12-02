//! 紧凑磁盘全盘索引格式（`file_index.zidx`）编解码与只读 `mmap` 检索
//!
//! 实现流程：
//! 1. 实现架构文档定义的 `ZIDX` 二进制格式：
//!    - 64 字节固定 Header（魔数、版本、节点数、字符串池偏移与长度、CRC32 校验）；
//!    - 每条仅 16 字节的定长节点表（`parent_id`、`name_offset`、`name_len`、`flags`、`mtime_sec`）；
//!    - 连续紧密排列的 UTF-8 文件名字符串池（零指针碎片）；
//! 2. 运行期通过只读 `memmap2::Mmap` 映射文件，平时不计入主程序私有工作集内存；
//! 3. 搜索时直接线性扫描定长数组与字符串池匹配（支持全量/仅文件/仅目录及拼音/子串打分），
//!    仅对 Top-K 命中结果沿 `parent_id` 回溯拼出完整 Windows 路径。

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use memmap2::Mmap;

use crate::core::files::{FileFilter, FileMatch};
use crate::core::fuzzy::fuzzy_match_score;
use crate::error::{ZephError, ZephResult};

const MAGIC: &[u8; 4] = b"ZIDX";
const FORMAT_VERSION: u16 = 1;
const HEADER_SIZE: usize = 64;
const ENTRY_SIZE: usize = 16;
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
}

impl IndexBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// 添加一个文件或目录节点，返回分配的节点 ID
    pub fn push_node(&mut self, parent_id: u32, name: &str, is_dir: bool, mtime_sec: u32) -> u32 {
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
        });
        id
    }

    /// 原子写出 `file_index.zidx`（先写 `.tmp` 并校验 CRC32，再重命名替换）
    pub fn write_atomic(&self, path: &Path) -> ZephResult<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| ZephError::Init(format!("创建索引目录失败: {e}")))?;
        }

        let node_count = self.nodes.len() as u32;
        let string_pool_offset = (HEADER_SIZE + self.nodes.len() * ENTRY_SIZE) as u64;
        let string_pool_len = self.string_pool.len() as u64;

        let mut payload =
            Vec::with_capacity(self.nodes.len() * ENTRY_SIZE + self.string_pool.len());
        for node in &self.nodes {
            payload.extend_from_slice(&node.parent_id.to_le_bytes());
            payload.extend_from_slice(&node.name_offset.to_le_bytes());
            payload.extend_from_slice(&node.name_len.to_le_bytes());
            payload.extend_from_slice(&node.flags.to_le_bytes());
            payload.extend_from_slice(&node.mtime_sec.to_le_bytes());
        }
        payload.extend_from_slice(&self.string_pool);

        let crc = crc32_ieee(&payload);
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
            let mut file = File::create(&tmp).map_err(|e| {
                ZephError::Init(format!("创建临时索引 {} 失败: {e}", tmp.display()))
            })?;
            file.write_all(&header)
                .and_then(|_| file.write_all(&payload))
                .and_then(|_| file.sync_all())
                .map_err(|e| ZephError::Init(format!("写入索引失败: {e}")))?;
        }

        // Windows 上目标已存在时 fs::rename 行为受版本影响，先移除再重命名或直接替换
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        fs::rename(&tmp, path)
            .map_err(|e| ZephError::Init(format!("替换索引 {} 失败: {e}", path.display())))?;
        Ok(())
    }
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

    /// 按关键词快速检索匹配的文件或文件夹（仅在命中 Top-K 后回溯拼出完整路径）
    pub fn search(&self, query: &str, filter: FileFilter, limit: usize) -> Vec<FileMatch> {
        let q = query.trim();
        if q.is_empty() || limit == 0 {
            return Vec::new();
        }
        let q_lower = q.to_lowercase();
        let is_ascii_q = q_lower.is_ascii();

        // 收集候选 (score, mtime, node_id)，保留 4 倍容量做路径深度修正
        let scan_cap = limit.saturating_mul(4).max(40);
        let mut hits: Vec<(i32, u32, usize)> = Vec::new();

        for idx in 0..self.node_count {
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
            // 快速预筛：ASCII 纯文本查询先做不区分大小写字节/子串快筛或放过模糊匹配
            let score = if is_ascii_q {
                if let Some(s) = fast_ascii_name_score(&q_lower, name) {
                    s
                } else if q_lower.len() <= 8 {
                    match fuzzy_match_score(&q_lower, name) {
                        Some(s) if s >= 520 => s,
                        _ => continue,
                    }
                } else {
                    continue;
                }
            } else {
                match fuzzy_match_score(&q_lower, name) {
                    Some(s) if s >= 450 => s,
                    _ => continue,
                }
            };

            if hits.len() < scan_cap {
                hits.push((score, entry.mtime_sec, idx));
                if hits.len() == scan_cap {
                    hits.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
                }
            } else if score > hits[hits.len() - 1].0 {
                let last = hits.len() - 1;
                hits[last] = (score, entry.mtime_sec, idx);
                hits.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
            }
        }

        hits.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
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

    fn read_node(&self, idx: usize) -> RawNode {
        let base = HEADER_SIZE + idx * ENTRY_SIZE;
        let b = &self.mmap[base..base + ENTRY_SIZE];
        RawNode {
            parent_id: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            name_offset: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            name_len: u16::from_le_bytes([b[8], b[9]]),
            flags: u16::from_le_bytes([b[10], b[11]]),
            mtime_sec: u32::from_le_bytes([b[12], b[13], b[14], b[15]]),
        }
    }

    fn read_name(&self, node: RawNode) -> Option<&str> {
        let rel_start = node.name_offset as usize;
        let rel_end = rel_start.checked_add(node.name_len as usize)?;
        if rel_end > self.string_pool_len {
            return None;
        }
        let abs_start = self.string_pool_offset + rel_start;
        let abs_end = self.string_pool_offset + rel_end;
        std::str::from_utf8(&self.mmap[abs_start..abs_end]).ok()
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

fn fast_ascii_name_score(q_lower: &str, name: &str) -> Option<i32> {
    let name_lower = name.to_ascii_lowercase();
    if name_lower == q_lower {
        return Some(900);
    }
    if name_lower.starts_with(q_lower) {
        return Some(750 - (name.len() as i32).min(40));
    }
    name_lower
        .find(q_lower)
        .map(|pos| (560 - (pos as i32) * 4).max(380))
}

/// 标准 IEEE 802.3 CRC32（无需额外依赖）
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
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
}
