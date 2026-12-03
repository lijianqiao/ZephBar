//! ZephBar (闪念) 主程序与可选只读系统服务统一二进制入口
//!
//! 实现流程：
//! 1. 最顶部优先检查 CLI 模式参数（必须在任何 DPI/COM/互斥锁/WinRT 初始化前）：
//!    - `--service`：作为 `ZephIndexSvc` 独立系统服务进入 Session 0，绝不加载 UI、网络、剪贴板或脚本；
//!    - `--install-service` / `--uninstall-service`：经 UAC 提权注册或注销服务后立即退出；
//! 2. 常规桌面启动严格遵守 Windows 原生初始化顺序：
//!    - Per-Monitor DPI V2 → COM STA → 单实例命名互斥锁 → WinRT `DispatcherQueueController` → `app::run()`。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod core;
mod error;
mod ipc;
mod platform;
mod service;
mod storage;
mod ui;

use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

use crate::error::ZephError;
use crate::platform::SingleInstanceGuard;
use crate::platform::window::{enable_per_monitor_dpi_v2, init_dispatcher_queue};
use crate::storage::logger::log_error;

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
    if let Some(mode_arg) = std::env::args().nth(1) {
        match mode_arg.as_str() {
            "--service" => {
                if let Err(err) = service::run_service() {
                    log_error("service", &format!("ZephIndexSvc 运行失败: {err}"));
                }
                return;
            }
            "--install-service" => {
                if let Err(err) = service::install_service() {
                    log_error("service", &format!("安装服务失败: {err}"));
                }
                return;
            }
            "--uninstall-service" => {
                if let Err(err) = service::uninstall_service() {
                    log_error("service", &format!("卸载服务失败: {err}"));
                }
                return;
            }
            _ => {}
        }
    }

    enable_per_monitor_dpi_v2();

    let _com_guard = match ComStaGuard::init() {
        Ok(g) => g,
        Err(err) => {
            log_error("startup", &format!("COM 初始化失败: {err}"));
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
            log_error("startup", &format!("单实例锁初始化失败: {err}"));
            return;
        }
    };

    let _dispatcher_queue = match init_dispatcher_queue() {
        Ok(dq) => dq,
        Err(err) => {
            log_error(
                "startup",
                &format!("WinRT DispatcherQueue 初始化失败: {err}"),
            );
            return;
        }
    };

    if let Err(err) = app::run() {
        log_error("runtime", &format!("ZephBar 运行异常: {err}"));
    }
}
