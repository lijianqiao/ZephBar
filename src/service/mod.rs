//! 可选只读 Windows 后台索引服务 (`ZephIndexSvc`) 管理与 SCM 入口
//!
//! 实现流程：
//! 1. `--service` 入口直接挂载 Windows Service Control Manager (`StartServiceCtrlDispatcherW`)：
//!    只读枚举 NTFS MFT + 监听 USN Journal，并启动 `\\.\pipe\ZephIndexSvc`，
//!    **严禁加载任何 UI、网络请求、剪贴板监听或脚本执行器**；
//! 2. `--install-service` / `--uninstall-service` 由用户在设置中主动确认后经单次 UAC 提权执行：
//!    注册或注销自动延迟启动服务 `ZephIndexSvc`（镜像路径 `"<ZephBar.exe>" --service`）；
//! 3. 普通权限主程序可调用 `query_service_status()` 查看服务是否已安装/运行中。

mod pipe_server;
mod usn;

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use windows::Win32::Foundation::NO_ERROR;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, CloseServiceHandle, ControlService, CreateServiceW, DeleteService,
    OpenSCManagerW, OpenServiceW, QueryServiceStatus, RegisterServiceCtrlHandlerExW, SC_HANDLE,
    SC_MANAGER_ALL_ACCESS, SERVICE_ALL_ACCESS, SERVICE_AUTO_START,
    SERVICE_CONFIG_DELAYED_AUTO_START_INFO, SERVICE_CONFIG_DESCRIPTION, SERVICE_CONTROL_SHUTDOWN,
    SERVICE_CONTROL_STOP, SERVICE_DELAYED_AUTO_START_INFO, SERVICE_DESCRIPTIONW,
    SERVICE_ERROR_NORMAL, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS,
    SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING, SERVICE_STOPPED,
    SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus, StartServiceCtrlDispatcherW,
    StartServiceW,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

use crate::error::{ZephError, ZephResult};
use crate::ipc::protocol::ZEPH_INDEX_PIPE_NAME;
use crate::service::usn::UsnIndex;

const SERVICE_NAME: &str = "ZephIndexSvc";
const SERVICE_DISPLAY: &str = "ZephBar 极速全盘索引服务 (只读)";
const SERVICE_DESC: &str = "为 ZephBar 提供本地 NTFS MFT/USN Journal 只读文件名索引加速服务，不访问网络、剪贴板或文件内容。";

static SERVICE_STOP_FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static mut SERVICE_STATUS_HANDLE_RAW: isize = 0;

/// 当前系统服务安装与运行状态（供设置面板展示）
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceStateKind {
    NotInstalled,
    Stopped,
    Running,
}

struct ScHandleGuard(SC_HANDLE);

impl Drop for ScHandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: CloseServiceHandle 成对释放 SCM 或服务句柄。
            unsafe {
                let _ = CloseServiceHandle(self.0);
            }
        }
    }
}

/// `--service` 专用进程入口（在 `main()` 最顶部直接进入，不触碰任何 UI / COM / 网络 / 剪贴板）
pub fn run_service() -> ZephResult<()> {
    let mut name_wide: Vec<u16> = SERVICE_NAME.encode_utf16().chain(Some(0)).collect();
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(name_wide.as_mut_ptr()),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];

    // SAFETY: 符合 Windows SCM 服务主入口约定，由服务控制管理器调度进入 service_main。
    unsafe {
        StartServiceCtrlDispatcherW(table.as_ptr())
            .map_err(|e| ZephError::Init(format!("启动 SCM 服务分发器失败: {e}")))?;
    }
    Ok(())
}

/// `--install-service` 提权命令：创建或更新 `ZephIndexSvc` 并设置自动延迟启动且立即拉起
pub fn install_service() -> ZephResult<()> {
    let exe_path = std::env::current_exe()
        .map_err(|e| ZephError::Init(format!("获取当前程序路径失败: {e}")))?;
    let bin_cmd = format!("\"{}\" --service", exe_path.display());

    // SAFETY: 在提权进程内操作本地 SCM 创建或配置只读索引服务。
    unsafe {
        let scm = OpenSCManagerW(None, None, SC_MANAGER_ALL_ACCESS)
            .map_err(|e| ZephError::Init(format!("打开服务控制管理器失败（需管理员权限）: {e}")))?;
        let scm_guard = ScHandleGuard(scm);

        let name_h = HSTRING::from(SERVICE_NAME);
        let svc = match OpenServiceW(scm_guard.0, &name_h, SERVICE_ALL_ACCESS) {
            Ok(existing) => existing,
            Err(_) => {
                let display_h = HSTRING::from(SERVICE_DISPLAY);
                let bin_h = HSTRING::from(bin_cmd);
                CreateServiceW(
                    scm_guard.0,
                    &name_h,
                    &display_h,
                    SERVICE_ALL_ACCESS,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    &bin_h,
                    None,
                    None,
                    None,
                    None, // LocalSystem (SYSTEM)
                    None,
                )
                .map_err(|e| ZephError::Init(format!("创建系统服务失败: {e}")))?
            }
        };
        let svc_guard = ScHandleGuard(svc);

        let delayed = SERVICE_DELAYED_AUTO_START_INFO {
            fDelayedAutostart: true.into(),
        };
        let _ = ChangeServiceConfig2W(
            svc_guard.0,
            SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
            Some((&raw const delayed).cast()),
        );

        let mut desc_w: Vec<u16> = SERVICE_DESC.encode_utf16().chain(Some(0)).collect();
        let desc = SERVICE_DESCRIPTIONW {
            lpDescription: PWSTR(desc_w.as_mut_ptr()),
        };
        let _ = ChangeServiceConfig2W(
            svc_guard.0,
            SERVICE_CONFIG_DESCRIPTION,
            Some((&raw const desc).cast()),
        );

        let _ = StartServiceW(svc_guard.0, None);
    }
    Ok(())
}

/// `--uninstall-service` 提权命令：停止并删除 `ZephIndexSvc`
pub fn uninstall_service() -> ZephResult<()> {
    // SAFETY: 在提权进程内停止并从 SCM 移除服务。
    unsafe {
        let scm = OpenSCManagerW(None, None, SC_MANAGER_ALL_ACCESS)
            .map_err(|e| ZephError::Init(format!("打开服务控制管理器失败（需管理员权限）: {e}")))?;
        let scm_guard = ScHandleGuard(scm);

        let name_h = HSTRING::from(SERVICE_NAME);
        let Ok(svc) = OpenServiceW(scm_guard.0, &name_h, SERVICE_ALL_ACCESS) else {
            return Ok(());
        };
        let svc_guard = ScHandleGuard(svc);

        let mut status = SERVICE_STATUS::default();
        let _ = ControlService(svc_guard.0, SERVICE_CONTROL_STOP, &raw mut status);
        for _ in 0..20 {
            if QueryServiceStatus(svc_guard.0, &raw mut status).is_ok()
                && status.dwCurrentState == SERVICE_STOPPED
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        DeleteService(svc_guard.0)
            .map_err(|e| ZephError::Init(format!("删除系统服务失败: {e}")))?;
    }
    Ok(())
}

/// 普通权限主程序只读查询服务安装与运行状态
#[allow(dead_code)]
pub fn query_service_status() -> ServiceStateKind {
    // SAFETY: 只读查询本地 SCM 中 `ZephIndexSvc` 状态，不需要管理员权限。
    unsafe {
        let Ok(scm) = OpenSCManagerW(None, None, 0x0001 /* SC_MANAGER_CONNECT */) else {
            return ServiceStateKind::NotInstalled;
        };
        let scm_guard = ScHandleGuard(scm);
        let name_h = HSTRING::from(SERVICE_NAME);
        let Ok(svc) = OpenServiceW(scm_guard.0, &name_h, SERVICE_QUERY_STATUS) else {
            return ServiceStateKind::NotInstalled;
        };
        let svc_guard = ScHandleGuard(svc);
        let mut status = SERVICE_STATUS::default();
        if QueryServiceStatus(svc_guard.0, &raw mut status).is_err() {
            return ServiceStateKind::NotInstalled;
        }
        if status.dwCurrentState == SERVICE_RUNNING {
            ServiceStateKind::Running
        } else {
            ServiceStateKind::Stopped
        }
    }
}

/// 普通权限 UI 通过一次 UAC 授权拉起安装或卸载服务子进程
#[allow(dead_code)]
pub fn request_elevated_service_action(install: bool) -> ZephResult<()> {
    let exe = std::env::current_exe()
        .map_err(|e| ZephError::Init(format!("获取当前可执行文件路径失败: {e}")))?;
    let exe_h = HSTRING::from(exe.as_os_str());
    let arg_h = HSTRING::from(if install {
        "--install-service"
    } else {
        "--uninstall-service"
    });
    // SAFETY: 调用标准 ShellExecuteW("runas") 触发一次 Windows UAC 提权执行服务注册或卸载。
    let hinst =
        unsafe { ShellExecuteW(None, w!("runas"), &exe_h, &arg_h, PCWSTR::null(), SW_HIDE) };
    if (hinst.0 as usize) <= 32 {
        return Err(ZephError::Init("已取消或未能启动管理员授权".to_string()));
    }
    Ok(())
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let stop_flag = SERVICE_STOP_FLAG
        .get_or_init(|| Arc::new(AtomicBool::new(false)))
        .clone();
    stop_flag.store(false, Ordering::Release);

    let name_h = HSTRING::from(SERVICE_NAME);
    // SAFETY: 注册 SCM 控制回调并回报服务运行状态。
    let Ok(status_handle) =
        (unsafe { RegisterServiceCtrlHandlerExW(&name_h, Some(service_ctrl_handler), None) })
    else {
        return;
    };
    unsafe {
        SERVICE_STATUS_HANDLE_RAW = status_handle.0 as isize;
    }

    report_service_status(status_handle, SERVICE_RUNNING, NO_ERROR.0);

    let index = Arc::new(UsnIndex::new());
    let build_index = Arc::clone(&index);
    let build_stop = Arc::clone(&stop_flag);
    std::thread::spawn(move || {
        build_index.build_and_watch(build_stop);
    });

    let _ = pipe_server::serve_named_pipe(index, stop_flag);
    report_service_status(status_handle, SERVICE_STOPPED, NO_ERROR.0);
}

unsafe extern "system" fn service_ctrl_handler(
    dwcontrol: u32,
    _dweventtype: u32,
    _lpeventdata: *mut c_void,
    _lpcontext: *mut c_void,
) -> u32 {
    if dwcontrol == SERVICE_CONTROL_STOP || dwcontrol == SERVICE_CONTROL_SHUTDOWN {
        if let Some(flag) = SERVICE_STOP_FLAG.get() {
            flag.store(true, Ordering::Release);
        }
        // SAFETY: 仅在 service_main 设置后的句柄上更新停止状态，并用一次短连接唤醒阻塞中的 ConnectNamedPipe。
        let raw = unsafe { SERVICE_STATUS_HANDLE_RAW };
        if raw != 0 {
            report_service_status(
                SERVICE_STATUS_HANDLE(raw as *mut c_void),
                SERVICE_STOP_PENDING,
                NO_ERROR.0,
            );
        }
        wake_local_pipe_once();
        return NO_ERROR.0;
    }
    NO_ERROR.0
}

fn wake_local_pipe_once() {
    let pipe_h = HSTRING::from(ZEPH_INDEX_PIPE_NAME);
    // SAFETY: 服务自身发起一次只开即关的本地唤醒连接，促使 ConnectNamedPipe 立刻感知停止标志。
    unsafe {
        if let Ok(h) = CreateFileW(
            &pipe_h,
            0x8000_0000,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        ) && !h.is_invalid()
        {
            let _ = windows::Win32::Foundation::CloseHandle(h);
        }
    }
}

fn report_service_status(
    handle: SERVICE_STATUS_HANDLE,
    state: SERVICE_STATUS_CURRENT_STATE,
    exit_code: u32,
) {
    let controls_accepted = if state == SERVICE_RUNNING {
        0x1 | 0x4
    } else {
        0
    };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: controls_accepted,
        dwWin32ExitCode: exit_code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: 2000,
    };
    // SAFETY: handle 为 RegisterServiceCtrlHandlerExW 返回的有效 SCM 句柄。
    unsafe {
        let _ = SetServiceStatus(handle, &raw const status);
    }
}
