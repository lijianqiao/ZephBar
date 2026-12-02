//! Everything IPC 桥接后端（三层全盘搜索的第 2 级）
//!
//! 实现流程：
//! 1. 优先探测 Everything 1.5 Alpha 通知窗口 `EVERYTHING_TASKBAR_NOTIFICATION_(1.5a)`，
//!    未命中再回退至 Everything 1.4 的 `EVERYTHING_TASKBAR_NOTIFICATION`；
//! 2. 构造标准 `EVERYTHING_IPC_QUERY2W` 内存块通过隐藏消息接收窗 + `SendMessageTimeoutW(WM_COPYDATA)` 查询；
//! 3. 若因 Everything 以管理员权限运行导致普通进程发 `WM_COPYDATA` 返回 `ERROR_ACCESS_DENIED (5)`，
//!    自动静默标记降级，由第 3 级普通权限全盘索引无缝接管。

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, GetLastError, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, FindWindowW, GWLP_USERDATA, GetWindowLongPtrW,
    HWND_MESSAGE, RegisterClassW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, SetWindowLongPtrW,
    WM_COPYDATA, WNDCLASSW,
};
use windows::core::w;

use crate::core::files::{FileFilter, FileMatch, FileSearchBackend};

const EVERYTHING_IPC_COPYDATA_QUERY2W: usize = 18;
const EVERYTHING_IPC_QUERY2_REQUEST_NAME: u32 = 0x0000_0001;
const EVERYTHING_IPC_QUERY2_REQUEST_PATH: u32 = 0x0000_0002;
const EVERYTHING_IPC_ITEM_FLAG_FOLDER: u32 = 0x0000_0001;
const EVERYTHING_IPC_SORT_DATE_MODIFIED_DESCENDING: u32 = 14;
const REPLY_COPYDATA_ID: usize = 1;

#[repr(C, packed)]
struct Query2Header {
    reply_hwnd: u32,
    reply_copydata_message: u32,
    search_flags: u32,
    offset: u32,
    max_results: u32,
    request_flags: u32,
    sort_type: u32,
}

#[repr(C, packed)]
struct List2Header {
    totitems: u32,
    numitems: u32,
    offset: u32,
}

#[repr(C, packed)]
struct Item2Header {
    flags: u32,
    data_offset: u32,
}

/// Everything IPC 客户端
#[derive(Debug, Default)]
pub struct EverythingBackend {
    /// 探测到高权限拒绝（ERROR_ACCESS_DENIED）后短暂静默跳过 IPC
    access_denied: AtomicBool,
}

impl EverythingBackend {
    pub fn new() -> Self {
        Self::default()
    }

    fn find_window() -> Option<HWND> {
        // SAFETY: FindWindowW 为只读窗口类名查找，先探测 1.5a 再回退 1.4。
        unsafe {
            if let Ok(hwnd) = FindWindowW(w!("EVERYTHING_TASKBAR_NOTIFICATION_(1.5a)"), None)
                && !hwnd.0.is_null()
            {
                return Some(hwnd);
            }
            if let Ok(hwnd) = FindWindowW(w!("EVERYTHING_TASKBAR_NOTIFICATION"), None)
                && !hwnd.0.is_null()
            {
                return Some(hwnd);
            }
            None
        }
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
        Self::find_window().is_some()
    }

    fn search(&self, query: &str, filter: FileFilter, limit: usize) -> Vec<FileMatch> {
        let Some(target_hwnd) = Self::find_window() else {
            return Vec::new();
        };

        let effective_query = match filter {
            FileFilter::All => query.trim().to_string(),
            FileFilter::FilesOnly => format!("file: {}", query.trim()),
            FileFilter::DirsOnly => format!("folder: {}", query.trim()),
        };

        let mut results: Vec<FileMatch> = Vec::new();
        let results_ptr: *mut Vec<FileMatch> = &raw mut results;

        // SAFETY: 在调用线程创建一次性 HWND_MESSAGE 接收窗，在 SendMessageTimeoutW 同步返回期间接收 WM_COPYDATA 并立即销毁。
        unsafe {
            let Ok(instance) = GetModuleHandleW(None) else {
                return Vec::new();
            };
            let class_name = w!("ZephBar_EverythingReply");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(reply_wnd_proc),
                hInstance: instance.into(),
                lpszClassName: class_name,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let Ok(reply_hwnd) = CreateWindowExW(
                Default::default(),
                class_name,
                w!(""),
                Default::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(instance.into()),
                None,
            ) else {
                return Vec::new();
            };
            let _ = SetWindowLongPtrW(reply_hwnd, GWLP_USERDATA, results_ptr as isize);

            let query_w: Vec<u16> = effective_query
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let header = Query2Header {
                reply_hwnd: reply_hwnd.0 as usize as u32,
                reply_copydata_message: REPLY_COPYDATA_ID as u32,
                search_flags: 0,
                offset: 0,
                max_results: limit.min(100) as u32,
                request_flags: EVERYTHING_IPC_QUERY2_REQUEST_NAME
                    | EVERYTHING_IPC_QUERY2_REQUEST_PATH,
                sort_type: EVERYTHING_IPC_SORT_DATE_MODIFIED_DESCENDING,
            };

            let mut packet =
                Vec::with_capacity(std::mem::size_of::<Query2Header>() + query_w.len() * 2);
            let hdr_bytes = core::slice::from_raw_parts(
                (&raw const header).cast::<u8>(),
                std::mem::size_of::<Query2Header>(),
            );
            packet.extend_from_slice(hdr_bytes);
            for unit in &query_w {
                packet.extend_from_slice(&unit.to_le_bytes());
            }

            let cds = COPYDATASTRUCT {
                dwData: EVERYTHING_IPC_COPYDATA_QUERY2W,
                cbData: packet.len() as u32,
                lpData: packet.as_mut_ptr().cast(),
            };

            let mut sent_res = 0usize;
            let ok = SendMessageTimeoutW(
                target_hwnd,
                WM_COPYDATA,
                WPARAM(reply_hwnd.0 as usize),
                LPARAM((&raw const cds) as isize),
                SMTO_ABORTIFHUNG,
                800,
                Some(&raw mut sent_res),
            );
            if ok.0 == 0 && GetLastError() == ERROR_ACCESS_DENIED {
                // Everything 以高权限独立运行时，普通权限进程被 UIPI 拒绝，静默降级至第 3 层
                self.access_denied.store(true, Ordering::Relaxed);
            }

            let _ = SetWindowLongPtrW(reply_hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(reply_hwnd);
        }

        // Everything 有时会返回同时带文件夹和文件的结果，做一次安全过滤兜底
        match filter {
            FileFilter::All => results,
            FileFilter::FilesOnly => results.into_iter().filter(|m| !m.is_dir).collect(),
            FileFilter::DirsOnly => results.into_iter().filter(|m| m.is_dir).collect(),
        }
    }
}

unsafe extern "system" fn reply_wnd_proc(
    hwnd: HWND,
    msg: u32,
    _wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_COPYDATA {
        // SAFETY: 同步调用期间 GWLP_USERDATA 指向有效 Vec<FileMatch>，lparam 指向系统封送的 COPYDATASTRUCT。
        unsafe {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Vec<FileMatch>;
            if !ptr.is_null() && lparam.0 != 0 {
                let cds = &*(lparam.0 as *const COPYDATASTRUCT);
                if cds.dwData == REPLY_COPYDATA_ID && !cds.lpData.is_null() {
                    let bytes =
                        core::slice::from_raw_parts(cds.lpData.cast::<u8>(), cds.cbData as usize);
                    parse_list2_response(bytes, &mut *ptr);
                }
                return LRESULT(1);
            }
        }
    }
    // SAFETY: 默认消息处理。
    unsafe { DefWindowProcW(hwnd, msg, _wparam, lparam) }
}

fn parse_list2_response(buf: &[u8], out: &mut Vec<FileMatch>) {
    let list_hdr_size = std::mem::size_of::<List2Header>();
    let item_hdr_size = std::mem::size_of::<Item2Header>();
    if buf.len() < list_hdr_size {
        return;
    }

    // SAFETY: 已校验 buf.len() >= size_of::<List2Header>()，使用 read_unaligned 安全读取 packed 结构。
    let list_hdr = unsafe { core::ptr::read_unaligned(buf.as_ptr().cast::<List2Header>()) };
    let num_items = list_hdr.numitems as usize;
    let items_base = list_hdr_size;

    for i in 0..num_items {
        let item_pos = items_base + i * item_hdr_size;
        if item_pos + item_hdr_size > buf.len() {
            break;
        }
        // SAFETY: 边界已验证，read_unaligned 读取 packed Item2Header。
        let item =
            unsafe { core::ptr::read_unaligned(buf[item_pos..].as_ptr().cast::<Item2Header>()) };
        let is_dir = (item.flags & EVERYTHING_IPC_ITEM_FLAG_FOLDER) != 0;
        let mut cursor = item.data_offset as usize;

        let Some((name, next_cursor)) = read_utf16_z(buf, cursor) else {
            continue;
        };
        cursor = next_cursor;
        let Some((dir_path, _)) = read_utf16_z(buf, cursor) else {
            continue;
        };

        let full_path = if dir_path.ends_with('\\') {
            format!("{dir_path}{name}")
        } else {
            format!("{dir_path}\\{name}")
        };
        out.push(FileMatch {
            name,
            full_path,
            is_dir,
            mtime_sec: 0,
        });
    }
}

fn read_utf16_z(buf: &[u8], offset: usize) -> Option<(String, usize)> {
    if offset >= buf.len() {
        return None;
    }
    let mut units = Vec::new();
    let mut pos = offset;
    while pos + 1 < buf.len() {
        let u = u16::from_le_bytes([buf[pos], buf[pos + 1]]);
        pos += 2;
        if u == 0 {
            return Some((String::from_utf16_lossy(&units), pos));
        }
        units.push(u);
    }
    None
}
