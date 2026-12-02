//! ZephBar (闪念) 主程序入口
//!
//! 实现流程：
//! 1. Release 模式下声明 `windows_subsystem = "windows"` 做到零黑框静默驻留；Debug 模式保留控制台便于看微秒级耗时日志；
//! 2. 启动顺序严格遵守 Windows 原生初始化约束：
//!    - Per-Monitor DPI V2 声明（必须在首个窗口前）；
//!    - COM 单线程套间（STA）初始化；
//!    - 单实例命名互斥锁检查（防重复启动抢占热键）；
//!    - WinRT `DispatcherQueueController` 创建（`Windows.UI.Composition` 硬前提）；
//! 3. 启动 `app::run()` 主事件循环，退出时通过 RAII 守卫按逆序释放资源。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod core;
mod error;
mod platform;
mod storage;
mod ui;

use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

use crate::error::ZephError;
use crate::platform::SingleInstanceGuard;
use crate::platform::window::{enable_per_monitor_dpi_v2, init_dispatcher_queue};

/// COM STA 生命周期守卫，确保退出时配对调用 `CoUninitialize`
struct ComStaGuard;

impl ComStaGuard {
    fn init() -> Result<Self, ZephError> {
        // SAFETY: 在主 UI 线程初始化单线程套间（STA），供 Shell/DirectWrite/Composition 使用。
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        }
        Ok(Self)
    }
}

impl Drop for ComStaGuard {
    fn drop(&mut self) {
        // SAFETY: 与 CoInitializeEx 成功调用配对。
        unsafe {
            CoUninitialize();
        }
    }
}

fn main() {
    enable_per_monitor_dpi_v2();

    let _com_guard = match ComStaGuard::init() {
        Ok(g) => g,
        Err(err) => {
            eprintln!("COM 初始化失败: {err}");
            return;
        }
    };

    let _single_instance = match SingleInstanceGuard::acquire() {
        Ok(g) => g,
        Err(ZephError::AlreadyRunning) => {
            #[cfg(debug_assertions)]
            println!("[ZephBar] 检测到已有实例运行，本次启动静默退出。");
            return;
        }
        Err(err) => {
            eprintln!("单实例锁初始化失败: {err}");
            return;
        }
    };

    let _dispatcher_queue = match init_dispatcher_queue() {
        Ok(dq) => dq,
        Err(err) => {
            eprintln!("WinRT DispatcherQueue 初始化失败: {err}");
            return;
        }
    };

    if let Err(err) = app::run() {
        eprintln!("ZephBar 运行异常: {err}");
    }
}
