//! Win32 系统剪贴板零轮询监听、隐私防火墙、图片捕获与尽力自动粘贴
//!
//! 实现流程：
//! 1. 通过 `AddClipboardFormatListener` 注册零轮询 `WM_CLIPBOARDUPDATE` 通知；
//! 2. 捕获前严格执行三道隐私防火墙：
//!    - 序列号去重（跳过 ZephBar 自身回填引起的剪贴板事件）；
//!    - 检测 Windows 官方敏感标记格式（`ExcludeClipboardContentFromMonitorProcessing`、
//!      `CanIncludeInClipboardHistory`、`Clipboard Viewer Ignore`），命中密码管理器复制内容立即静默丢弃；
//!    - 比对 `GetClipboardOwner` 进程名，命中用户黑名单即跳过；
//! 3. 支持读取 `CF_UNICODETEXT` 文本、`CF_HDROP` 文件列表及 `CF_BITMAP` 图片原始 BGRA 像素；
//! 4. 选中历史回填时先写入剪贴板（保底必成功），归还焦点至原活跃窗口后通过 `SendInput` 尽力发送 `Ctrl+V`。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    GetDIBits, GetObjectW, HBITMAP,
};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
    GetClipboardOwner, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, RemoveClipboardFormatListener, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
    VK_CONTROL, VK_MENU, VK_SHIFT, VK_V,
};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, SetForegroundWindow};
use windows::core::{PWSTR, w};

use crate::error::{ZephError, ZephResult};
use crate::platform::ocr::OcrImageSource;
use crate::platform::wic::BgraImage;

const CF_BITMAP_ID: u32 = 2;
const CF_UNICODETEXT_ID: u32 = 13;
const CF_HDROP_ID: u32 = 15;

/// 记录上一次 ZephBar 主动写入后的剪贴板序列号，避免自身回填被重复录制
static LAST_SELF_SEQ: AtomicU32 = AtomicU32::new(0);

/// 从系统剪贴板捕获到的原始载荷
#[derive(Debug, Clone)]
pub enum ClipboardPayload {
    Text(String),
    Files(Vec<String>),
    Image(BgraImage),
}

/// 剪贴板零轮询监听守卫（Drop 时自动注销）
pub struct ClipboardListener {
    hwnd: HWND,
    active: bool,
}

impl ClipboardListener {
    pub fn register(hwnd: HWND) -> Self {
        // SAFETY: hwnd 为 UI 主线程持有的有效窗口。
        let ok = unsafe { AddClipboardFormatListener(hwnd) }.is_ok();
        Self { hwnd, active: ok }
    }
}

impl Drop for ClipboardListener {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: 与 AddClipboardFormatListener 成对注销。
            unsafe {
                let _ = RemoveClipboardFormatListener(self.hwnd);
            }
            self.active = false;
        }
    }
}

struct ClipboardOpenGuard;

impl ClipboardOpenGuard {
    fn open(hwnd: Option<HWND>) -> ZephResult<Self> {
        for attempt in 0..3 {
            // SAFETY: OpenClipboard 成对由 Drop 关闭。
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
        // SAFETY: 与 OpenClipboard 成功调用配对。
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// RAII 全局堆内存守卫：在 `SetClipboardData` 成功接管所有权前，若中途失败则自动 `GlobalFree` 防泄漏
struct GlobalMemGuard {
    hmem: HGLOBAL,
    owned: bool,
}

impl GlobalMemGuard {
    fn new(hmem: HGLOBAL) -> Self {
        Self { hmem, owned: true }
    }

    fn disarm(&mut self) {
        self.owned = false;
    }
}

impl Drop for GlobalMemGuard {
    fn drop(&mut self) {
        if self.owned && !self.hmem.0.is_null() {
            // SAFETY: 仅在 SetClipboardData 未成功接管前释放本进程 GlobalAlloc 分配的句柄。
            unsafe {
                let _ = GlobalFree(Some(self.hmem));
            }
        }
    }
}

/// 将 UTF-8 文本以 `CF_UNICODETEXT` 格式写入系统剪贴板，并标记自身序列号防自捕获
pub fn set_clipboard_text(text: &str) -> ZephResult<()> {
    let _guard = ClipboardOpenGuard::open(None)?;
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * std::mem::size_of::<u16>();

    // SAFETY: GlobalMemGuard 保证 GlobalLock 或 SetClipboardData 失败时自动释放 HGLOBAL；
    // SetClipboardData 成功后立刻 disarm 将句柄所有权移交系统剪贴板。
    unsafe {
        EmptyClipboard().map_err(|e| ZephError::Init(format!("清空剪贴板失败: {e}")))?;
        let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, byte_len)?;
        let mut mem_guard = GlobalMemGuard::new(hmem);
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            return Err(ZephError::Init("锁定剪贴板内存失败".to_string()));
        }
        core::ptr::copy_nonoverlapping(wide.as_ptr(), ptr.cast::<u16>(), wide.len());
        let _ = GlobalUnlock(hmem);
        SetClipboardData(CF_UNICODETEXT_ID, Some(HANDLE(hmem.0)))?;
        mem_guard.disarm();
        LAST_SELF_SEQ.store(GetClipboardSequenceNumber(), Ordering::Release);
    }
    Ok(())
}

/// 将文本列表以普通换行路径写入或回填（目前复用文本回填并尽力自动粘贴）
pub fn paste_text_to_previous_window(
    text: &str,
    prev_hwnd: HWND,
    auto_paste: bool,
) -> ZephResult<()> {
    set_clipboard_text(text)?;
    if auto_paste && !prev_hwnd.0.is_null() {
        // SAFETY: 归还焦点到呼出前的原前台窗口，短暂等待确保输入队列切换完毕后模拟 Ctrl+V。
        unsafe {
            let _ = SetForegroundWindow(prev_hwnd);
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
        send_ctrl_v();
    }
    Ok(())
}

/// 读取当前剪贴板中的纯文本
pub fn get_clipboard_text() -> Option<String> {
    // SAFETY: IsClipboardFormatAvailable 为无副作用只读系统查询。
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT_ID) }.is_err() {
        return None;
    }
    let _guard = ClipboardOpenGuard::open(None).ok()?;
    // SAFETY: 当前持有 ClipboardOpenGuard，剪贴板锁处于有效打开状态。
    unsafe { read_unicode_text_locked() }
}

/// 读取当前剪贴板中的文件列表（`CF_HDROP`，供 `/conv` 离线格式转换器使用）
pub fn get_clipboard_files() -> Option<Vec<String>> {
    // SAFETY: IsClipboardFormatAvailable 为无副作用只读系统查询。
    if unsafe { IsClipboardFormatAvailable(CF_HDROP_ID) }.is_err() {
        return None;
    }
    let _guard = ClipboardOpenGuard::open(None).ok()?;
    // SAFETY: 当前持有 ClipboardOpenGuard，剪贴板锁处于有效打开状态。
    unsafe { read_hdrop_files_locked() }
}

/// 读取当前剪贴板中的截图位图（`CF_BITMAP`）或单个复制的图片文件路径（供截图翻译与 `/ocr` 使用）
pub fn read_clipboard_image_source() -> Option<OcrImageSource> {
    let _guard = ClipboardOpenGuard::open(None).ok()?;
    // SAFETY: 均在持有 ClipboardOpenGuard 期间读取并立即拷贝到自有缓冲区。
    unsafe {
        if IsClipboardFormatAvailable(CF_BITMAP_ID).is_ok()
            && let Some(img) = read_bitmap_bgra_locked()
        {
            return Some(OcrImageSource::Bitmap(img));
        }
        if IsClipboardFormatAvailable(CF_HDROP_ID).is_ok()
            && let Some(files) = read_hdrop_files_locked()
            && files.len() == 1
        {
            let pb = PathBuf::from(&files[0]);
            if is_supported_image_ext(&pb) {
                return Some(OcrImageSource::File(pb));
            }
        }
    }
    None
}

fn is_supported_image_ext(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "bmp" | "tif" | "tiff" | "gif"
            )
        })
}

/// 响应 `WM_CLIPBOARDUPDATE`：严格执行三道隐私防火墙后读取剪贴板载荷
pub fn capture_clipboard_payload(excluded_apps: &[String]) -> Option<ClipboardPayload> {
    // 1. 序列号校验：跳过由 ZephBar 自己刚写入的剪贴板变化
    // SAFETY: 只读查询系统剪贴板序列号。
    let seq = unsafe { GetClipboardSequenceNumber() };
    if seq != 0 && seq == LAST_SELF_SEQ.load(Ordering::Acquire) {
        return None;
    }

    // 2. 密码管理器官方敏感标记格式检查（命中任意一项即刻静默丢弃，绝不落盘、绝不打日志）
    if has_sensitive_clipboard_marker() {
        return None;
    }

    // 3. 进程黑名单过滤
    if !excluded_apps.is_empty()
        && let Some(owner_exe) = get_clipboard_owner_basename()
    {
        let lower = owner_exe.to_lowercase();
        if excluded_apps.iter().any(|b| b.eq_ignore_ascii_case(&lower)) {
            return None;
        }
    }

    let _guard = ClipboardOpenGuard::open(None).ok()?;

    // 优先判断文件列表 (CF_HDROP) -> 文本 (CF_UNICODETEXT) -> 图片 (CF_BITMAP)
    // SAFETY: 均在持有 ClipboardOpenGuard 期间读取系统剪贴板数据并立刻拷贝到自有 Vec/String。
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP_ID).is_ok()
            && let Some(files) = read_hdrop_files_locked()
        {
            return Some(ClipboardPayload::Files(files));
        }

        if IsClipboardFormatAvailable(CF_UNICODETEXT_ID).is_ok()
            && let Some(text) = read_unicode_text_locked()
            && !text.is_empty()
        {
            return Some(ClipboardPayload::Text(text));
        }

        if IsClipboardFormatAvailable(CF_BITMAP_ID).is_ok()
            && let Some(img) = read_bitmap_bgra_locked()
        {
            return Some(ClipboardPayload::Image(img));
        }
    }

    None
}

/// 检测剪贴板中是否带有密码管理器/隐私工具约定的排除标记格式
fn has_sensitive_clipboard_marker() -> bool {
    let sensitive_formats = [
        w!("ExcludeClipboardContentFromMonitorProcessing"),
        w!("CanIncludeInClipboardHistory"),
        w!("Clipboard Viewer Ignore"),
    ];
    for fmt_name in sensitive_formats {
        // SAFETY: RegisterClipboardFormatW 注册/查询系统全局格式 ID，IsClipboardFormatAvailable 只读判断是否存在。
        unsafe {
            let id = RegisterClipboardFormatW(fmt_name);
            if id != 0 && IsClipboardFormatAvailable(id).is_ok() {
                if fmt_name == w!("CanIncludeInClipboardHistory") {
                    // 按微软规范 CanIncludeInClipboardHistory 值为 DWORD 0 时表示禁止历史记录；先核验 GlobalSize >= 4
                    if let Ok(_guard) = ClipboardOpenGuard::open(None)
                        && let Ok(handle) = GetClipboardData(id)
                    {
                        let hmem = HGLOBAL(handle.0);
                        if GlobalSize(hmem) >= std::mem::size_of::<u32>() {
                            let ptr = GlobalLock(hmem);
                            if !ptr.is_null() {
                                let val = core::ptr::read_unaligned(ptr.cast::<u32>());
                                let _ = GlobalUnlock(hmem);
                                if val == 0 {
                                    return true;
                                }
                            }
                        }
                    }
                    continue;
                }
                return true;
            }
        }
    }
    false
}

fn get_clipboard_owner_basename() -> Option<String> {
    // SAFETY: 获取当前剪贴板所有者窗口并受限读取进程文件名。
    unsafe {
        let owner = GetClipboardOwner().ok()?;
        if owner.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        let _ = GetWindowThreadProcessId(owner, Some(&raw mut pid));
        if pid == 0 {
            return None;
        }
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &raw mut len,
        )
        .is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(handle);
        if !ok || len == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        full.rsplit('\\').next().map(ToOwned::to_owned)
    }
}

unsafe fn read_unicode_text_locked() -> Option<String> {
    // SAFETY: 调用方已持有 ClipboardOpenGuard；通过 GlobalSize 限制最大可读 u16 单元数，防止外部未终止字符串越界。
    unsafe {
        let handle = GetClipboardData(CF_UNICODETEXT_ID).ok()?;
        let hmem = HGLOBAL(handle.0);
        let max_units = (GlobalSize(hmem) / std::mem::size_of::<u16>()).min(2_000_000);
        if max_units == 0 {
            return None;
        }
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            return None;
        }
        let wide_ptr = ptr.cast::<u16>();
        let mut len = 0usize;
        while len < max_units && core::ptr::read_unaligned(wide_ptr.add(len)) != 0 {
            len += 1;
        }
        let mut units = Vec::with_capacity(len);
        for i in 0..len {
            units.push(core::ptr::read_unaligned(wide_ptr.add(i)));
        }
        let _ = GlobalUnlock(hmem);
        Some(String::from_utf16_lossy(&units))
    }
}

unsafe fn read_hdrop_files_locked() -> Option<Vec<String>> {
    // SAFETY: 调用方已持有 ClipboardOpenGuard；DragQueryFileW 按固定栈缓冲区 [u16; 512] 读取路径。
    unsafe {
        let handle = GetClipboardData(CF_HDROP_ID).ok()?;
        let hdrop = HDROP(handle.0);
        let count = DragQueryFileW(hdrop, u32::MAX, None);
        if count == 0 {
            return None;
        }
        let mut files = Vec::with_capacity(count.min(32) as usize);
        let mut buf = [0u16; 512];
        for i in 0..count.min(32) {
            let len = DragQueryFileW(hdrop, i, Some(&mut buf));
            if len > 0 {
                files.push(String::from_utf16_lossy(
                    &buf[..(len as usize).min(buf.len())],
                ));
            }
        }
        (!files.is_empty()).then_some(files)
    }
}

unsafe fn read_bitmap_bgra_locked() -> Option<BgraImage> {
    // SAFETY: 调用方已持有 ClipboardOpenGuard；限制位图最大 4096x4096 并使用 checked_mul 防整数溢出或超大分配。
    unsafe {
        let handle = GetClipboardData(CF_BITMAP_ID).ok()?;
        let hbmp = HBITMAP(handle.0);
        let mut bmp = BITMAP::default();
        if GetObjectW(
            hbmp.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some((&raw mut bmp).cast()),
        ) == 0
        {
            return None;
        }
        if bmp.bmWidth <= 0 || bmp.bmHeight <= 0 || bmp.bmWidth > 4096 || bmp.bmHeight > 4096 {
            return None;
        }

        let width = bmp.bmWidth as u32;
        let height = bmp.bmHeight as u32;
        let byte_len = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: bmp.bmWidth,
                biHeight: -bmp.bmHeight, // top-down BGRA
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut pixels = vec![0u8; byte_len];
        let lines = GetDIBits(
            dc,
            hbmp,
            0,
            height,
            Some(pixels.as_mut_ptr().cast()),
            &raw mut bmi,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(dc);

        if lines == 0 {
            return None;
        }
        Some(BgraImage {
            width,
            height,
            pixels,
        })
    }
}

fn send_ctrl_v() {
    let inputs = [
        // 保险起见确保 Shift / Alt 未处于卡键状态
        key_input(VK_SHIFT, true),
        key_input(VK_MENU, true),
        key_input(VK_CONTROL, false),
        key_input(VK_V, false),
        key_input(VK_V, true),
        key_input(VK_CONTROL, true),
    ];
    // SAFETY: SendInput 传入静态大小连续 INPUT 数组；若目标窗为管理员权限，系统 UIPI 会安全忽略不报错。
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn key_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if key_up {
                    KEYEVENTF_KEYUP
                } else {
                    Default::default()
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}
