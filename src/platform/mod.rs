//! Windows 平台适配层（本项目中唯一的 `unsafe` 边界）
//!
//! 实现流程：
//! 1. 统一封装单实例命名互斥锁（`SingleInstanceGuard`）与真实 Windows Build 号探测（`ntdll!RtlGetVersion`）；
//! 2. 对外导出窗口管理、液态玻璃渲染、IMM32 中文输入法、全局热键、全屏免打扰与系统托盘子模块；
//! 3. 所有 `unsafe` 系统与 COM 调用严格收口在本目录内，每处标注安全不变量。

pub mod autostart;
pub mod clipboard;
pub mod converter;
pub mod credential;
pub mod everything_ipc;
pub mod fullscreen;
pub mod graphics;
pub mod hotkey;
pub mod http;
pub mod ime;
pub mod ocr;
pub mod process;
pub mod system_ops;
pub mod tray;
pub mod wic;
pub mod window;

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, HICON, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW, SM_CXICON, SM_CXSMICON,
    SM_CYICON, SM_CYSMICON,
};
use windows::core::{PCWSTR, s, w};

use crate::error::{ZephError, ZephResult};

/// 嵌入在 `ZephBar.exe` PE 资源中的主图标 ID（与 `assets/zephbar.rc` 一致）
pub const APP_ICON_RESOURCE_ID: usize = 1;

/// 按当前系统 DPI 指标从 `ZephBar.exe` 内嵌资源加载应用图标（调用方负责在适当时机释放 `HICON`）
pub fn load_embedded_app_icon(small: bool) -> Option<HICON> {
    // SAFETY: GetModuleHandleW(None) 返回当前进程模块；LoadImageW 从只读 PE 资源段按像素尺寸实例化独立 HICON。
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let (cx, cy) = if small {
            (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON))
        } else {
            (GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON))
        };
        let handle = LoadImageW(
            Some(module.into()),
            PCWSTR(APP_ICON_RESOURCE_ID as *const u16),
            IMAGE_ICON,
            cx,
            cy,
            LR_DEFAULTCOLOR,
        )
        .ok()?;
        (!handle.0.is_null()).then_some(HICON(handle.0))
    }
}

/// 单实例全局命名互斥锁守卫（Drop 时释放句柄）
pub struct SingleInstanceGuard {
    handle: HANDLE,
}

impl SingleInstanceGuard {
    /// 获取本会话唯一实例锁；若已有 ZephBar 进程运行则返回 `ZephError::AlreadyRunning`
    pub fn acquire() -> ZephResult<Self> {
        // SAFETY: 创建当前登录会话级命名互斥锁并立即核对 GetLastError。
        unsafe {
            let handle = CreateMutexW(None, false, w!("Local\\ZephBar_SingleInstance_Mutex"))?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return Err(ZephError::AlreadyRunning);
            }
            Ok(Self { handle })
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: 句柄由本结构创建且仅释放一次。
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

/// 读取真实 Windows Build 号（直调 `ntdll!RtlGetVersion`，不受兼容清单限制）
pub fn windows_build_number() -> u32 {
    type RtlGetVersionFn = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32;

    // SAFETY: ntdll.dll 在所有 Windows 进程中常驻加载，RtlGetVersion 签名稳定不变。
    unsafe {
        let Ok(ntdll) = GetModuleHandleW(w!("ntdll.dll")) else {
            return 0;
        };
        let Some(proc) = GetProcAddress(ntdll, s!("RtlGetVersion")) else {
            return 0;
        };
        let rtl_get_version: RtlGetVersionFn = core::mem::transmute(proc);
        let mut info = OSVERSIONINFOW {
            dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        if rtl_get_version(&raw mut info) == 0 {
            info.dwBuildNumber
        } else {
            0
        }
    }
}

/// 判断当前系统是否为 Windows 11 及以上（Build >= 22000，支持 `DWMWA_USE_HOSTBACKDROPBRUSH`）
pub fn is_windows_11_or_newer() -> bool {
    windows_build_number() >= 22000
}
