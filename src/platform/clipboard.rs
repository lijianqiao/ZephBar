//! Win32 系统剪贴板原生读写封装
//!
//! 实现流程：
//! 1. 使用 `OpenClipboard` + `EmptyClipboard` + `GlobalAlloc(GMEM_MOVEABLE)` + `SetClipboardData(CF_UNICODEXT)`
//!    写入带结尾空字符的 UTF-16LE 文本，确保所有 Windows 程序无乱码粘贴；
//! 2. 封装只读 `get_clipboard_text()` 读取当前剪贴板文本（供后续智能上下文感知与历史监听使用）。

use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};

use crate::error::{ZephError, ZephResult};

const CF_UNICODETEXT_ID: u32 = 13;

/// RAII 剪贴板锁守卫，确保无论早退还是失败都配对关闭剪贴板
struct ClipboardOpenGuard;

impl ClipboardOpenGuard {
    fn open(hwnd: Option<HWND>) -> ZephResult<Self> {
        // 剪贴板可能被其他进程毫秒级占用，短重试 3 次以提升成功率
        for attempt in 0..3 {
            // SAFETY: OpenClipboard 传入有效窗口句柄或 None；成功后由 Drop 关闭。
            if unsafe { OpenClipboard(hwnd) }.is_ok() {
                return Ok(Self);
            }
            if attempt < 2 {
                std::thread::sleep(std::time::Duration::from_millis(8));
            }
        }
        Err(ZephError::Init("打开系统剪贴板失败".to_string()))
    }
}

impl Drop for ClipboardOpenGuard {
    fn drop(&mut self) {
        // SAFETY: 仅在 OpenClipboard 成功后销毁。
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// 将 UTF-8 文本以 `CF_UNICODETEXT` 格式写入系统剪贴板
pub fn set_clipboard_text(text: &str) -> ZephResult<()> {
    let _guard = ClipboardOpenGuard::open(None)?;

    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * std::mem::size_of::<u16>();

    // SAFETY: 分配可移动全局内存并写入 UTF-16 文本；SetClipboardData 成功后所有权转交系统。
    unsafe {
        EmptyClipboard().map_err(|e| ZephError::Init(format!("清空剪贴板失败: {e}")))?;
        let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, byte_len)?;
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            return Err(ZephError::Init("锁定剪贴板全局内存失败".to_string()));
        }
        core::ptr::copy_nonoverlapping(wide.as_ptr(), ptr.cast::<u16>(), wide.len());
        let _ = GlobalUnlock(hmem);

        SetClipboardData(CF_UNICODETEXT_ID, Some(HANDLE(hmem.0)))?;
    }

    Ok(())
}

/// 读取当前剪贴板中的纯文本（若当前非文本格式则返回 `None`）
#[allow(dead_code)]
pub fn get_clipboard_text() -> Option<String> {
    // SAFETY: IsClipboardFormatAvailable 为只读检查。
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT_ID) }.is_err() {
        return None;
    }
    let _guard = ClipboardOpenGuard::open(None).ok()?;
    // SAFETY: GetClipboardData 返回系统托管句柄，读取期间不得释放并在解锁后尽快结束。
    unsafe {
        let handle = GetClipboardData(CF_UNICODETEXT_ID).ok()?;
        let hmem = HGLOBAL(handle.0);
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            return None;
        }
        let wide_ptr = ptr.cast::<u16>();
        let mut len = 0usize;
        while *wide_ptr.add(len) != 0 && len < 2_000_000 {
            len += 1;
        }
        let slice = core::slice::from_raw_parts(wide_ptr, len);
        let text = String::from_utf16_lossy(slice);
        let _ = GlobalUnlock(hmem);
        Some(text)
    }
}
