//! NTFS MFT / USN Journal 只读全盘文件索引引擎（仅运行在 `ZephIndexSvc` 独立服务进程内）
//!
//! 实现流程：
//! 1. 枚举本机固定 NTFS 分区（`A:`..`Z:`，经 `GetDriveTypeW` 与 `GetVolumeInformationW` 确认文件系统为 `"NTFS"`）；
//! 2. 以只读句柄打开盘卷（`\\.\C:`），调用 `FSCTL_QUERY_USN_JOURNAL` 与 `FSCTL_ENUM_USN_DATA` 将 MFT 记录快速构建为
//!    按盘符分区的轻量父子哈希表（仅保留 48-bit File Reference Number、父节点 FRN、UTF-8 文件名与目录标志）；
//! 3. 启动轻量监听线程通过 `FSCTL_READ_USN_JOURNAL` 消费创建/删除/重命名事件实现毫秒级热更新；
//! 4. 收到 `QUERY` 请求时直接线性匹配文件名，仅对命中的 Top-N 结果回溯父链路拼接完整路径。

use std::collections::HashMap;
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

use crate::core::files::compact_index::find_bytes_ascii_ci;
use crate::ipc::protocol::IpcFileHit;

const DRIVE_FIXED_TYPE: u32 = 3;
const GENERIC_READ_FLAG: u32 = 0x8000_0000;
const FRN_MASK_48: u64 = 0x0000_FFFF_FFFF_FFFF;

#[derive(Debug, Clone)]
struct UsnNode {
    parent_frn: u64,
    name: String,
    is_dir: bool,
}

#[derive(Debug)]
struct VolumeTable {
    drive_letter: char,
    root_prefix: String,
    journal_id: u64,
    next_usn: i64,
    nodes: HashMap<u64, UsnNode>,
}

impl VolumeTable {
    fn full_path(&self, frn: u64) -> String {
        let mut parts: Vec<&str> = Vec::with_capacity(8);
        let mut cur = frn & FRN_MASK_48;
        let mut steps = 0usize;
        while let Some(node) = self.nodes.get(&cur) {
            parts.push(&node.name);
            let parent = node.parent_frn & FRN_MASK_48;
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
        let count: usize = guard.iter().map(|v| v.nodes.len()).sum();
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

    /// 按关键词与类型过滤查询（零堆分配字节快筛，仅对最终 Top-K 命中回溯完整路径）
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

        let scan_cap = limit.saturating_mul(6).max(48);
        let mut candidates: Vec<(i32, usize, u64)> = Vec::with_capacity(scan_cap);
        let mut min_score = i32::MIN;

        for (vol_idx, vol) in guard.iter().enumerate() {
            for (&frn, node) in &vol.nodes {
                if filter == 1 && node.is_dir {
                    continue;
                }
                if filter == 2 && !node.is_dir {
                    continue;
                }
                let name_bytes = node.name.as_bytes();
                if name_bytes.len() < q_len {
                    continue;
                }
                let Some(pos) = find_bytes_ascii_ci(name_bytes, q_bytes) else {
                    continue;
                };
                let score = if pos == 0 && name_bytes.len() == q_len {
                    1000
                } else if pos == 0 {
                    850 - (name_bytes.len() as i32).min(40)
                } else {
                    (650 - (pos as i32) * 3).max(400)
                };

                if candidates.len() < scan_cap {
                    candidates.push((score, vol_idx, frn));
                    if candidates.len() == scan_cap {
                        candidates.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
                        min_score = candidates[scan_cap - 1].0;
                    }
                } else if score > min_score {
                    candidates[scan_cap - 1] = (score, vol_idx, frn);
                    candidates.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
                    min_score = candidates[scan_cap - 1].0;
                }
            }
        }

        candidates.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
        let mut scored: Vec<(i32, IpcFileHit)> = candidates
            .into_iter()
            .take(limit.saturating_mul(2))
            .filter_map(|(score, vol_idx, frn)| {
                let vol = guard.get(vol_idx)?;
                let node = vol.nodes.get(&frn)?;
                Some((
                    score,
                    IpcFileHit {
                        name: node.name.clone(),
                        full_path: vol.full_path(frn),
                        is_dir: node.is_dir,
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
                        } => {
                            vol.nodes.insert(
                                frn,
                                UsnNode {
                                    parent_frn,
                                    name,
                                    is_dir,
                                },
                            );
                        }
                        UsnDelta::Delete { frn } => {
                            vol.nodes.remove(&frn);
                        }
                    }
                }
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

    let mut nodes: HashMap<u64, UsnNode> = HashMap::with_capacity(65_536);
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
            nodes.insert(
                frn,
                UsnNode {
                    parent_frn,
                    name,
                    is_dir,
                },
            );
        });
    }

    Some(VolumeTable {
        drive_letter: letter,
        root_prefix: format!(r"{letter}:\"),
        journal_id: journal.UsnJournalID,
        next_usn: journal.NextUsn,
        nodes,
    })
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
