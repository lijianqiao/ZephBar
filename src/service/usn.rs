//! NTFS MFT / USN Journal 只读全盘文件索引引擎（仅运行在 `ZephIndexSvc` 独立服务进程内）
//!
//! 实现流程：
//! 1. 枚举本机固定 NTFS 分区（`A:`..`Z:`，经 `GetDriveTypeW` 与 `GetVolumeInformationW` 确认文件系统为 `"NTFS"`）；
//! 2. 以只读句柄打开盘卷（`\\.\C:`），调用 `FSCTL_QUERY_USN_JOURNAL` 与 `FSCTL_ENUM_USN_DATA` 将 MFT 记录构建为
//!    扁平连续存储结构（`Vec<UsnSlot>` + 连续 `name_pool: Vec<u8>` + `frn_to_slot: HashMap<u64, u32>`），
//!    消除百万级独立 `String` 堆碎片并将服务常驻内存压低一半以上；
//! 3. 启动轻量监听线程通过 `FSCTL_READ_USN_JOURNAL` 消费创建/删除/重命名事件，墓碑比例超阈时自动原地紧缩；
//! 4. 收到 `QUERY` 请求时顺序扫描连续槽位并结合 `memchr` SIMD 匹配与 `BinaryHeap` Top-K，仅对最终命中回溯完整路径。

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    FSCTL_ENUM_USN_DATA, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL, MFT_ENUM_DATA_V0,
    READ_USN_JOURNAL_DATA_V0, USN_JOURNAL_DATA_V0, USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE,
    USN_REASON_RENAME_NEW_NAME, USN_REASON_RENAME_OLD_NAME, USN_RECORD_V2,
};
use windows::core::{HSTRING, PCWSTR};

use crate::core::files::compact_index::QueryMatcher;
use crate::ipc::protocol::IpcFileHit;

const DRIVE_FIXED_TYPE: u32 = 3;
const GENERIC_READ_FLAG: u32 = 0x8000_0000;
const FRN_MASK_48: u64 = 0x0000_FFFF_FFFF_FFFF;

#[derive(Debug, Clone, Copy)]
struct UsnSlot {
    frn: u64,
    parent_frn: u64,
    name_offset: u32,
    name_len: u16,
    is_dir: bool,
    alive: bool,
}

#[derive(Debug)]
struct VolumeTable {
    drive_letter: char,
    root_prefix: String,
    journal_id: u64,
    next_usn: i64,
    slots: Vec<UsnSlot>,
    name_pool: Vec<u8>,
    frn_to_slot: HashMap<u64, u32>,
    alive_count: usize,
    dead_pool_bytes: usize,
}

impl VolumeTable {
    fn new(drive_letter: char, journal_id: u64, next_usn: i64, cap: usize) -> Self {
        Self {
            drive_letter,
            root_prefix: format!(r"{drive_letter}:\"),
            journal_id,
            next_usn,
            slots: Vec::with_capacity(cap),
            name_pool: Vec::with_capacity(cap.saturating_mul(24)),
            frn_to_slot: HashMap::with_capacity(cap),
            alive_count: 0,
            dead_pool_bytes: 0,
        }
    }

    fn slot_name_bytes(&self, slot: UsnSlot) -> &[u8] {
        let start = slot.name_offset as usize;
        let end = start.saturating_add(slot.name_len as usize);
        self.name_pool.get(start..end).unwrap_or(&[])
    }

    fn slot_name(&self, slot: UsnSlot) -> &str {
        std::str::from_utf8(self.slot_name_bytes(slot)).unwrap_or("")
    }

    fn upsert(&mut self, frn: u64, parent_frn: u64, name: &str, is_dir: bool) {
        let frn = frn & FRN_MASK_48;
        let parent_frn = parent_frn & FRN_MASK_48;
        let name_bytes = name.as_bytes();
        let clipped_len = name_bytes.len().min(u16::MAX as usize);
        let Ok(name_offset) = u32::try_from(self.name_pool.len()) else {
            return;
        };
        self.name_pool.extend_from_slice(&name_bytes[..clipped_len]);

        if let Some(&slot_idx) = self.frn_to_slot.get(&frn)
            && let Some(slot) = self.slots.get_mut(slot_idx as usize)
        {
            if slot.alive {
                self.dead_pool_bytes = self.dead_pool_bytes.saturating_add(slot.name_len as usize);
            } else {
                self.alive_count += 1;
            }
            slot.parent_frn = parent_frn;
            slot.name_offset = name_offset;
            slot.name_len = clipped_len as u16;
            slot.is_dir = is_dir;
            slot.alive = true;
            return;
        }

        let Ok(slot_idx) = u32::try_from(self.slots.len()) else {
            return;
        };
        self.slots.push(UsnSlot {
            frn,
            parent_frn,
            name_offset,
            name_len: clipped_len as u16,
            is_dir,
            alive: true,
        });
        self.frn_to_slot.insert(frn, slot_idx);
        self.alive_count += 1;
    }

    fn delete(&mut self, frn: u64) {
        let frn = frn & FRN_MASK_48;
        if let Some(slot_idx) = self.frn_to_slot.remove(&frn)
            && let Some(slot) = self.slots.get_mut(slot_idx as usize)
            && slot.alive
        {
            slot.alive = false;
            self.alive_count = self.alive_count.saturating_sub(1);
            self.dead_pool_bytes = self.dead_pool_bytes.saturating_add(slot.name_len as usize);
        }
    }

    fn maybe_compact(&mut self) {
        let dead_slots = self.slots.len().saturating_sub(self.alive_count);
        let need_slot_compact = self.slots.len() > 4096 && dead_slots * 4 > self.slots.len();
        let need_pool_compact =
            self.dead_pool_bytes > 1024 * 1024 && self.dead_pool_bytes * 2 > self.name_pool.len();
        if !need_slot_compact && !need_pool_compact {
            return;
        }

        let mut new_slots = Vec::with_capacity(self.alive_count);
        let mut new_pool =
            Vec::with_capacity(self.name_pool.len().saturating_sub(self.dead_pool_bytes));
        let mut new_map = HashMap::with_capacity(self.alive_count);

        for slot in &self.slots {
            if !slot.alive {
                continue;
            }
            let bytes = self.slot_name_bytes(*slot);
            let Ok(offset) = u32::try_from(new_pool.len()) else {
                break;
            };
            let Ok(new_idx) = u32::try_from(new_slots.len()) else {
                break;
            };
            new_pool.extend_from_slice(bytes);
            new_slots.push(UsnSlot {
                frn: slot.frn,
                parent_frn: slot.parent_frn,
                name_offset: offset,
                name_len: bytes.len().min(u16::MAX as usize) as u16,
                is_dir: slot.is_dir,
                alive: true,
            });
            new_map.insert(slot.frn, new_idx);
        }

        self.slots = new_slots;
        self.name_pool = new_pool;
        self.frn_to_slot = new_map;
        self.alive_count = self.slots.len();
        self.dead_pool_bytes = 0;
    }

    fn full_path(&self, frn: u64) -> String {
        let mut parts: Vec<&str> = Vec::with_capacity(8);
        let mut cur = frn & FRN_MASK_48;
        let mut steps = 0usize;
        while let Some(&slot_idx) = self.frn_to_slot.get(&cur)
            && let Some(&slot) = self.slots.get(slot_idx as usize)
            && slot.alive
        {
            parts.push(self.slot_name(slot));
            let parent = slot.parent_frn & FRN_MASK_48;
            if parent == 0 || parent == cur || parent == 5 || steps > 64 {
                break;
            }
            cur = parent;
            steps += 1;
        }
        let mut full = self.root_prefix.clone();
        for (i, part) in parts.iter().rev().enumerate() {
            if i > 0 && !full.ends_with('\\') {
                full.push('\\');
            }
            full.push_str(part);
        }
        full
    }
}

/// 跨盘符 USN 内存索引管理器
pub struct UsnIndex {
    volumes: RwLock<Vec<VolumeTable>>,
    ready: AtomicBool,
}

impl UsnIndex {
    pub fn new() -> Self {
        Self {
            volumes: RwLock::new(Vec::new()),
            ready: AtomicBool::new(false),
        }
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub fn stats(&self) -> (u64, u32) {
        let Ok(guard) = self.volumes.read() else {
            return (0, 0);
        };
        let count: usize = guard.iter().map(|v| v.alive_count).sum();
        (count as u64, guard.len() as u32)
    }

    /// 执行全盘初始 MFT 枚举，随后启动 USN Journal 增量监听线程
    pub fn build_and_watch(self: &Arc<Self>, stop: Arc<AtomicBool>) {
        let drives = enumerate_ntfs_drives();
        let mut built = Vec::with_capacity(drives.len());
        for letter in drives {
            if stop.load(Ordering::Acquire) {
                break;
            }
            if let Some(vol) = build_volume_table(letter) {
                built.push(vol);
            }
        }
        if let Ok(mut guard) = self.volumes.write() {
            *guard = built;
        }
        self.ready.store(true, Ordering::Release);

        let watcher_self = Arc::clone(self);
        let _ = thread::Builder::new()
            .name("zeph-usn-watch".to_string())
            .spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    watcher_self.poll_journal_updates();
                    thread::sleep(Duration::from_millis(250));
                }
            });
    }

    /// 按关键词与类型过滤查询（顺序扫描连续槽位 + SIMD 匹配 + BinaryHeap Top-K，仅对最终命中回溯完整路径）
    pub fn search(&self, query: &str, filter: u8, limit: usize) -> Vec<IpcFileHit> {
        let q = query.trim().to_lowercase();
        let q_bytes = q.as_bytes();
        let q_len = q_bytes.len();
        if q_len == 0 || limit == 0 {
            return Vec::new();
        }
        let Ok(guard) = self.volumes.read() else {
            return Vec::new();
        };

        let matcher = QueryMatcher::new(q_bytes);
        let scan_cap = limit.saturating_mul(6).max(48);
        let mut heap: BinaryHeap<Reverse<(i32, usize, u32)>> =
            BinaryHeap::with_capacity(scan_cap + 1);

        for (vol_idx, vol) in guard.iter().enumerate() {
            for (slot_idx, &slot) in vol.slots.iter().enumerate() {
                if !slot.alive {
                    continue;
                }
                if filter == 1 && slot.is_dir {
                    continue;
                }
                if filter == 2 && !slot.is_dir {
                    continue;
                }
                if (slot.name_len as usize) < q_len {
                    continue;
                }
                let name_bytes = vol.slot_name_bytes(slot);
                let Some(pos) = matcher.find(name_bytes) else {
                    continue;
                };
                let score = if pos == 0 && name_bytes.len() == q_len {
                    1000
                } else if pos == 0 {
                    850 - (name_bytes.len() as i32).min(40)
                } else {
                    (650 - (pos as i32) * 3).max(400)
                };

                let entry = (score, vol_idx, slot_idx as u32);
                if heap.len() < scan_cap {
                    heap.push(Reverse(entry));
                } else if let Some(&Reverse(min_entry)) = heap.peek()
                    && score > min_entry.0
                {
                    heap.pop();
                    heap.push(Reverse(entry));
                }
            }
        }

        let mut candidates: Vec<(i32, usize, u32)> = Vec::with_capacity(heap.len());
        while let Some(Reverse(item)) = heap.pop() {
            candidates.push(item);
        }
        candidates.sort_unstable_by_key(|a| Reverse(a.0));

        let mut scored: Vec<(i32, IpcFileHit)> = candidates
            .into_iter()
            .take(limit.saturating_mul(2))
            .filter_map(|(score, vol_idx, slot_idx)| {
                let vol = guard.get(vol_idx)?;
                let &slot = vol.slots.get(slot_idx as usize)?;
                if !slot.alive {
                    return None;
                }
                Some((
                    score,
                    IpcFileHit {
                        name: vol.slot_name(slot).to_string(),
                        full_path: vol.full_path(slot.frn),
                        is_dir: slot.is_dir,
                        mtime_sec: 0,
                    },
                ))
            })
            .collect();

        scored.sort_unstable_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.full_path.len().cmp(&b.1.full_path.len()))
        });
        scored.truncate(limit);
        scored.into_iter().map(|(_, hit)| hit).collect()
    }

    fn poll_journal_updates(&self) {
        let snapshot: Vec<(char, u64, i64)> = {
            let Ok(guard) = self.volumes.read() else {
                return;
            };
            guard
                .iter()
                .map(|v| (v.drive_letter, v.journal_id, v.next_usn))
                .collect()
        };

        for (letter, journal_id, next_usn) in snapshot {
            if journal_id == 0 {
                continue;
            }
            let Some((new_next, changes)) = read_usn_changes(letter, journal_id, next_usn) else {
                continue;
            };
            if changes.is_empty() && new_next == next_usn {
                continue;
            }
            if let Ok(mut guard) = self.volumes.write()
                && let Some(vol) = guard.iter_mut().find(|v| v.drive_letter == letter)
            {
                vol.next_usn = new_next;
                for ch in changes {
                    match ch {
                        UsnDelta::Upsert {
                            frn,
                            parent_frn,
                            name,
                            is_dir,
                        } => vol.upsert(frn, parent_frn, &name, is_dir),
                        UsnDelta::Delete { frn } => vol.delete(frn),
                    }
                }
                vol.maybe_compact();
            }
        }
    }
}

enum UsnDelta {
    Upsert {
        frn: u64,
        parent_frn: u64,
        name: String,
        is_dir: bool,
    },
    Delete {
        frn: u64,
    },
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: CloseHandle 关闭有效卷句柄。
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn enumerate_ntfs_drives() -> Vec<char> {
    // SAFETY: GetLogicalDrives 为纯查询 API。
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for bit in 0..26u32 {
        if (mask & (1 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        let root_str = format!(r"{letter}:\");
        let root_w = HSTRING::from(root_str);
        // SAFETY: 传入规范盘符根目录判断固定分区与文件系统名称。
        unsafe {
            if GetDriveTypeW(&root_w) != DRIVE_FIXED_TYPE {
                continue;
            }
            let mut fs_name = [0u16; 32];
            if GetVolumeInformationW(&root_w, None, None, None, None, Some(&mut fs_name)).is_ok() {
                let end = fs_name
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(fs_name.len());
                let fs = String::from_utf16_lossy(&fs_name[..end]);
                if fs.eq_ignore_ascii_case("NTFS") {
                    out.push(letter);
                }
            }
        }
    }
    out
}

fn open_volume_readonly(letter: char) -> Option<HandleGuard> {
    let path = HSTRING::from(format!(r"\\.\{letter}:"));
    // SAFETY: 以只读标志与完全共享标志打开本地 NTFS 卷设备句柄，不执行任何写入操作。
    let handle = unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            GENERIC_READ_FLAG,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .ok()?;
    if handle.is_invalid() {
        return None;
    }
    Some(HandleGuard(handle))
}

fn build_volume_table(letter: char) -> Option<VolumeTable> {
    let handle = open_volume_readonly(letter)?;
    let mut journal = USN_JOURNAL_DATA_V0::default();
    let mut returned = 0u32;

    // SAFETY: FSCTL_QUERY_USN_JOURNAL 仅只读查询当前卷 USN Journal 元数据。
    let ok = unsafe {
        DeviceIoControl(
            handle.0,
            FSCTL_QUERY_USN_JOURNAL,
            None,
            0,
            Some((&raw mut journal).cast()),
            std::mem::size_of::<USN_JOURNAL_DATA_V0>() as u32,
            Some(&raw mut returned),
            None,
        )
    }
    .is_ok();
    if !ok {
        return None;
    }

    let mut volume = VolumeTable::new(letter, journal.UsnJournalID, journal.NextUsn, 65_536);
    let mut enum_data = MFT_ENUM_DATA_V0 {
        StartFileReferenceNumber: 0,
        LowUsn: 0,
        HighUsn: journal.NextUsn,
    };
    let mut buf = vec![0u8; 64 * 1024];

    loop {
        let mut bytes_out = 0u32;
        // SAFETY: FSCTL_ENUM_USN_DATA 从只读卷句柄分页遍历 MFT 文件名记录，首 8 字节为下一页游标。
        let res = unsafe {
            DeviceIoControl(
                handle.0,
                FSCTL_ENUM_USN_DATA,
                Some((&raw const enum_data).cast()),
                std::mem::size_of::<MFT_ENUM_DATA_V0>() as u32,
                Some(buf.as_mut_ptr().cast()),
                buf.len() as u32,
                Some(&raw mut bytes_out),
                None,
            )
        };
        if res.is_err() || bytes_out <= 8 {
            break;
        }
        let Some(&next_frn_bytes) = buf.first_chunk::<8>() else {
            break;
        };
        enum_data.StartFileReferenceNumber = u64::from_le_bytes(next_frn_bytes);
        parse_usn_records(&buf[8..bytes_out as usize], |rec, name| {
            let frn = rec.FileReferenceNumber & FRN_MASK_48;
            let parent_frn = rec.ParentFileReferenceNumber & FRN_MASK_48;
            let is_dir = (rec.FileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
            volume.upsert(frn, parent_frn, &name, is_dir);
        });
    }

    Some(volume)
}

fn read_usn_changes(letter: char, journal_id: u64, start_usn: i64) -> Option<(i64, Vec<UsnDelta>)> {
    let handle = open_volume_readonly(letter)?;
    let read_data = READ_USN_JOURNAL_DATA_V0 {
        StartUsn: start_usn,
        ReasonMask: USN_REASON_FILE_CREATE
            | USN_REASON_FILE_DELETE
            | USN_REASON_RENAME_NEW_NAME
            | USN_REASON_RENAME_OLD_NAME,
        ReturnOnlyOnClose: 0,
        Timeout: 0,
        BytesToWaitFor: 0,
        UsnJournalID: journal_id,
    };
    let mut buf = vec![0u8; 32 * 1024];
    let mut bytes_out = 0u32;

    // SAFETY: FSCTL_READ_USN_JOURNAL 非阻塞只读拉取增量文件变更记录。
    let res = unsafe {
        DeviceIoControl(
            handle.0,
            FSCTL_READ_USN_JOURNAL,
            Some((&raw const read_data).cast()),
            std::mem::size_of::<READ_USN_JOURNAL_DATA_V0>() as u32,
            Some(buf.as_mut_ptr().cast()),
            buf.len() as u32,
            Some(&raw mut bytes_out),
            None,
        )
    };
    if res.is_err() || bytes_out <= 8 {
        return None;
    }

    let next_usn = i64::from_le_bytes(*buf.first_chunk::<8>()?);
    let mut deltas = Vec::new();
    parse_usn_records(&buf[8..bytes_out as usize], |rec, name| {
        let frn = rec.FileReferenceNumber & FRN_MASK_48;
        if (rec.Reason & (USN_REASON_FILE_DELETE | USN_REASON_RENAME_OLD_NAME)) != 0 {
            deltas.push(UsnDelta::Delete { frn });
        }
        if (rec.Reason & (USN_REASON_FILE_CREATE | USN_REASON_RENAME_NEW_NAME)) != 0 {
            deltas.push(UsnDelta::Upsert {
                frn,
                parent_frn: rec.ParentFileReferenceNumber & FRN_MASK_48,
                name,
                is_dir: (rec.FileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0,
            });
        }
    });
    Some((next_usn, deltas))
}

fn parse_usn_records<F>(mut data: &[u8], mut on_record: F)
where
    F: FnMut(&USN_RECORD_V2, String),
{
    let min_hdr = std::mem::size_of::<USN_RECORD_V2>();
    while data.len() >= min_hdr {
        // SAFETY: 使用 read_unaligned 读取可能未对齐的内核返回记录头，并在校验边界后提取 UTF-16 文件名。
        let rec: USN_RECORD_V2 = unsafe { core::ptr::read_unaligned(data.as_ptr().cast()) };
        let rec_len = rec.RecordLength as usize;
        if rec_len < min_hdr || rec_len > data.len() {
            break;
        }
        if rec.MajorVersion == 2 {
            let name_off = rec.FileNameOffset as usize;
            let name_bytes = rec.FileNameLength as usize;
            if name_off >= min_hdr
                && name_off + name_bytes <= rec_len
                && name_bytes.is_multiple_of(2)
            {
                let mut wide = Vec::with_capacity(name_bytes / 2);
                let (pairs, _) = data[name_off..name_off + name_bytes].as_chunks::<2>();
                for chunk in pairs {
                    wide.push(u16::from_le_bytes([chunk[0], chunk[1]]));
                }
                let name = String::from_utf16_lossy(&wide);
                if !name.is_empty() {
                    on_record(&rec, name);
                }
            }
        }
        data = &data[rec_len..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_usn_index_should_support_upsert_delete_compact_and_cycle_guard() {
        let mut vol = VolumeTable::new('D', 1, 100, 16);
        vol.upsert(10, 5, "Projects", true);
        vol.upsert(11, 10, "ZephBar", true);
        vol.upsert(12, 11, "年度报告.docx", false);
        vol.upsert(13, 11, "Temp.log", false);

        assert_eq!(vol.alive_count, 4);
        assert_eq!(vol.full_path(12), r"D:\Projects\ZephBar\年度报告.docx");

        // 原地更新重命名 + 删除墓碑
        vol.upsert(12, 11, "2026年度报告.docx", false);
        vol.delete(13);
        assert_eq!(vol.alive_count, 3);
        assert_eq!(vol.full_path(12), r"D:\Projects\ZephBar\2026年度报告.docx");

        // 构造恶意父节点环路 (20 -> 21 -> 20)，回溯完整路径必须安全中止不死循环
        vol.upsert(20, 21, "loop_a", true);
        vol.upsert(21, 20, "loop_b", true);
        let loop_path = vol.full_path(20);
        assert!(loop_path.starts_with(r"D:\"));

        let index = UsnIndex::new();
        {
            let mut guard = index.volumes.write().unwrap();
            guard.push(vol);
        }
        assert_eq!(index.stats(), (5, 1));

        let files = index.search("报告", 1, 10);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "2026年度报告.docx");
        assert_eq!(files[0].full_path, r"D:\Projects\ZephBar\2026年度报告.docx");

        // 已删除的 Temp.log 不得被检索到
        assert!(index.search("temp", 0, 10).is_empty());

        // 仅搜目录时过滤掉文件
        let dirs = index.search("zeph", 2, 10);
        assert_eq!(dirs.len(), 1);
        assert!(dirs[0].is_dir);
    }
}
