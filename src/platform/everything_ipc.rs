//! Everything 窗口 IPC 底层桥接封装（`HWND_MESSAGE` + `WM_COPYDATA`）
//!
//! 实现流程：
//! 1. 探测 Everything 1.5 Alpha 通知窗 `EVERYTHING_TASKBAR_NOTIFICATION_(1.5a)`，未命中再回退 1.4 通知窗；
//! 2. 在当前调用线程创建一次性 `HWND_MESSAGE` 隐藏接收窗，拼装 `EVERYTHING_IPC_QUERY2W` 请求结构；
//! 3. 通过 `SendMessageTimeoutW(WM_COPYDATA)` 发送同步带超时（800ms）请求，在回调中按严格边界检查解码 `List2Header`；
//! 4. 若因 Everything 以管理员运行触发 UIPI 拦截（`ERROR_ACCESS_DENIED`），向上层返回 `QueryOutcome::AccessDenied` 以静默降级。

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

use crate::core::files::FileMatch;

const EVERYTHING_IPC_COPYDATA_QUERY2W: usize = 18;
const EVERYTHING_IPC_QUERY2_REQUEST_NAME: u32 = 0x0000_0001;
const EVERYTHING_IPC_QUERY2_REQUEST_PATH: u32 = 0x0000_0002;
const EVERYTHING_IPC_ITEM_FLAG_FOLDER: u32 = 0x0000_0001;
const EVERYTHING_IPC_SORT_DATE_MODIFIED_DESCENDING: u32 = 14;
const REPLY_COPYDATA_ID: usize = 1;
const MAX_IPC_ITEMS: usize = 1024;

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

/// Everything `WM_COPYDATA` 查询结果状态
pub enum QueryOutcome {
    /// 正常完成（含目标窗口未运行时的空结果）
    Results(Vec<FileMatch>),
    /// 目标 Everything 窗口处于高完整性级别，被系统 UIPI 拒绝访问
    AccessDenied,
}

/// 检测本机当前是否有 Everything（1.5a 或 1.4）后台通知窗口在线
pub fn is_everything_window_present() -> bool {
    find_everything_window().is_some()
}

fn find_everything_window() -> Option<HWND> {
    // SAFETY: FindWindowW 为只读窗口类名探测，先查 1.5a 再回退 1.4。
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

/// 向在线的 Everything 实例发送 `QUERY2W` 检索请求并解析返回列表
pub fn query_everything_ipc(effective_query: &str, max_results: usize) -> QueryOutcome {
    let Some(target_hwnd) = find_everything_window() else {
        return QueryOutcome::Results(Vec::new());
    };

    let mut results: Vec<FileMatch> = Vec::new();
    let results_ptr: *mut Vec<FileMatch> = &raw mut results;
    let mut denied = false;

    // SAFETY: 在当前线程创建一次性 HWND_MESSAGE 接收窗，在 SendMessageTimeoutW 同步阻塞期间接收 WM_COPYDATA，
    // 返回前先清空 GWLP_USERDATA 再销毁窗口，确保回调绝不会解引用悬垂指针。
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else {
            return QueryOutcome::Results(Vec::new());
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
            return QueryOutcome::Results(Vec::new());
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
            max_results: max_results.min(100) as u32,
            request_flags: EVERYTHING_IPC_QUERY2_REQUEST_NAME | EVERYTHING_IPC_QUERY2_REQUEST_PATH,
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
            denied = true;
        }

        let _ = SetWindowLongPtrW(reply_hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(reply_hwnd);
    }

    if denied {
        QueryOutcome::AccessDenied
    } else {
        QueryOutcome::Results(results)
    }
}

unsafe extern "system" fn reply_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_COPYDATA {
        // SAFETY: SendMessageTimeoutW 同步阻塞期间 GWLP_USERDATA 指向栈上有效 Vec<FileMatch>，
        // lparam 由内核封送为有效 COPYDATASTRUCT。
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
    // SAFETY: 未拦截消息交由系统默认窗口过程处理。
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// 解析 Everything `IPC_LIST2W` 二进制响应包（带跨进程不可信数据溢出与越界防护）
pub(crate) fn parse_list2_response(buf: &[u8], out: &mut Vec<FileMatch>) {
    let list_hdr_size = std::mem::size_of::<List2Header>();
    let item_hdr_size = std::mem::size_of::<Item2Header>();
    if buf.len() < list_hdr_size {
        return;
    }

    // SAFETY: 已验证 buf.len() >= size_of::<List2Header>()，使用 read_unaligned 读取 packed 头部。
    let list_hdr = unsafe { core::ptr::read_unaligned(buf.as_ptr().cast::<List2Header>()) };
    let num_items = (list_hdr.numitems as usize).min(MAX_IPC_ITEMS);
    let items_base = list_hdr_size;

    for i in 0..num_items {
        let Some(offset_in_table) = i.checked_mul(item_hdr_size) else {
            break;
        };
        let Some(item_pos) = items_base.checked_add(offset_in_table) else {
            break;
        };
        let Some(item_end) = item_pos.checked_add(item_hdr_size) else {
            break;
        };
        if item_end > buf.len() {
            break;
        }

        // SAFETY: 已通过 checked_add 验证 item_pos..item_end 完整落在 buf 内，read_unaligned 安全读取 packed 项头。
        let item =
            unsafe { core::ptr::read_unaligned(buf[item_pos..].as_ptr().cast::<Item2Header>()) };
        let is_dir = (item.flags & EVERYTHING_IPC_ITEM_FLAG_FOLDER) != 0;
        let cursor = item.data_offset as usize;

        let Some((name, next_cursor)) = read_utf16_z(buf, cursor) else {
            continue;
        };
        let Some((dir_path, _)) = read_utf16_z(buf, next_cursor) else {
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
    let tail = buf.get(offset..)?;
    let mut units = Vec::new();
    let mut consumed = 0usize;
    for &[lo, hi] in tail.as_chunks::<2>().0 {
        consumed += 2;
        let u = u16::from_le_bytes([lo, hi]);
        if u == 0 {
            return Some((String::from_utf16_lossy(&units), offset + consumed));
        }
        units.push(u);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_list2_response_should_safely_handle_malformed_and_valid_buffers() {
        // 1. 截断头部不得 panic
        let mut out = Vec::new();
        parse_list2_response(&[1, 2, 3], &mut out);
        assert!(out.is_empty());

        // 2. 恶意声称 u32::MAX 条目与越界 data_offset 必须安全退出且不 panic
        let mut malformed = Vec::new();
        malformed.extend_from_slice(&u32::MAX.to_le_bytes()); // totitems
        malformed.extend_from_slice(&u32::MAX.to_le_bytes()); // numitems
        malformed.extend_from_slice(&0u32.to_le_bytes()); // offset
        malformed.extend_from_slice(&0u32.to_le_bytes()); // item[0].flags
        malformed.extend_from_slice(&u32::MAX.to_le_bytes()); // item[0].data_offset 越界
        parse_list2_response(&malformed, &mut out);
        assert!(out.is_empty());

        // 3. 合法 LIST2W 响应包应精确解码文件名、目录标志与完整路径
        let mut valid = Vec::new();
        valid.extend_from_slice(&1u32.to_le_bytes()); // totitems
        valid.extend_from_slice(&1u32.to_le_bytes()); // numitems
        valid.extend_from_slice(&0u32.to_le_bytes()); // offset
        let data_offset =
            (std::mem::size_of::<List2Header>() + std::mem::size_of::<Item2Header>()) as u32;
        valid.extend_from_slice(&EVERYTHING_IPC_ITEM_FLAG_FOLDER.to_le_bytes());
        valid.extend_from_slice(&data_offset.to_le_bytes());
        for ch in "报告归档\0".encode_utf16() {
            valid.extend_from_slice(&ch.to_le_bytes());
        }
        for ch in "D:\\Work\0".encode_utf16() {
            valid.extend_from_slice(&ch.to_le_bytes());
        }

        parse_list2_response(&valid, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].name, "报告归档");
        assert_eq!(out[0].full_path, r"D:\Work\报告归档");
        assert!(out[0].is_dir);
    }
}
