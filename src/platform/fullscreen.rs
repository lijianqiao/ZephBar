//! 全屏游戏 / 全屏视频免打扰检测与事件监听
//!
//! 实现流程：
//! 1. 通过 `SetWinEventHook` 零轮询监听系统前台窗口切换与尺寸变更，向主窗口发送检测信号；
//! 2. 收到信号后执行微秒级双重判定：
//!    - 先查 `SHQueryUserNotificationState()`，命中独占全屏（D3D）或演示模式直接判定全屏；
//!    - 针对无边框游戏与浏览器全屏视频（常返回 `QUNS_BUSY`），再核对当前前台窗口是否无标题栏且
//!      完整覆盖所在显示器物理边界 `rcMonitor`（普通最大化窗口只占工作区 `rcWork`，绝不误判）；
//! 3. 仅检测当前前台窗口（天然兼容双屏：左屏全屏视频、右屏写代码时不受影响），并排除桌面与白名单应用。

use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::{
    QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_FOREGROUND, GWL_STYLE, GetClassNameW,
    GetForegroundWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, OBJID_WINDOW,
    PostMessageW, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WS_CAPTION,
};
use windows::core::PWSTR;

/// 自定义窗口消息：通知 UI 主线程重新评估全屏免打扰状态
pub const WM_APP_FULLSCREEN_CHECK: u32 = 0x8000 + 0x10;

/// 用于事件钩子回调转发目标 HWND（仅由 UI 主线程注册与清理）
static TARGET_HWND: AtomicIsize = AtomicIsize::new(0);

/// 纯逻辑矩形与桌面类名判定（不依赖 Win32 API，便于单元测试）
///
/// 判定规则：
/// - 排除桌面与系统外壳窗口（`Progman`、`WorkerW`、`Shell_TrayWnd`）；
/// - 窗口外框需完整覆盖所在显示器物理区域 `monitor_rect`（而非仅工作区 `rcWork`）。
pub fn is_window_covering_monitor(
    window_rect: (i32, i32, i32, i32),
    monitor_rect: (i32, i32, i32, i32),
    class_name: &str,
) -> bool {
    if matches!(
        class_name,
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    ) {
        return false;
    }

    let (wl, wt, wr, wb) = window_rect;
    let (ml, mt, mr, mb) = monitor_rect;
    if mr <= ml || mb <= mt {
        return false;
    }

    wl <= ml && wt <= mt && wr >= mr && wb >= mb
}

/// 检查当前前台窗口是否处于应触发免打扰的全屏游戏或全屏视频状态
///
/// `self_hwnd`: ZephBar 自身主窗口句柄，用于避免把自身当成外部全屏窗口。
/// `whitelist_exes`: 允许全屏呼出的进程名白名单（小写，如 `["windowsterminal.exe"]`）。
pub fn is_foreground_fullscreen(self_hwnd: HWND, whitelist_exes: &[&str]) -> bool {
    // SAFETY: GetForegroundWindow 是线程安全的只读 Win32 查询，无需额外前置条件。
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() || fg == self_hwnd {
        return false;
    }

    // 命中白名单进程时始终放行呼出
    if let Some(exe_name) = get_window_process_basename(fg) {
        let lower = exe_name.to_lowercase();
        if whitelist_exes
            .iter()
            .any(|w| w.eq_ignore_ascii_case(&lower))
        {
            return false;
        }
    }

    // 第一步：查询 Windows 官方用户通知状态（可精准捕获独占 Direct3D 游戏与演示模式）
    // SAFETY: SHQueryUserNotificationState 为只读系统状态查询。
    let quns = unsafe { SHQueryUserNotificationState() }.ok();
    if matches!(
        quns,
        Some(QUNS_RUNNING_D3D_FULL_SCREEN) | Some(QUNS_PRESENTATION_MODE)
    ) {
        return true;
    }

    // 第二步：针对无边框全屏游戏及浏览器全屏视频，核对前景窗是否完全覆盖显示器物理边界
    let class_name = get_window_class_name(fg);
    let mut win_rect = RECT::default();
    // SAFETY: fg 非空且 win_rect 为有效可写内存。
    if unsafe { GetWindowRect(fg, &mut win_rect) }.is_err() {
        return false;
    }

    // SAFETY: MonitorFromWindow 与 GetMonitorInfoW 仅读取显示器几何信息。
    let monitor = unsafe { MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST) };
    if monitor.0.is_null() {
        return false;
    }
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: mi.cbSize 已正确初始化为结构体大小。
    if !unsafe { GetMonitorInfoW(monitor, &mut mi) }.as_bool() {
        return false;
    }

    let covers_monitor = is_window_covering_monitor(
        (win_rect.left, win_rect.top, win_rect.right, win_rect.bottom),
        (
            mi.rcMonitor.left,
            mi.rcMonitor.top,
            mi.rcMonitor.right,
            mi.rcMonitor.bottom,
        ),
        &class_name,
    );
    if !covers_monitor {
        return false;
    }

    // QUNS_BUSY + 覆盖全屏物理边界（如无边框游戏/浏览器视频全屏），或无标题栏全屏弹窗
    if matches!(quns, Some(QUNS_BUSY)) {
        return true;
    }

    // SAFETY: GetWindowLongW 只读查询窗口样式位。
    let style = unsafe { GetWindowLongW(fg, GWL_STYLE) } as u32;
    (style & WS_CAPTION.0) == 0
}

/// 全屏状态事件钩子守卫（Drop 时自动卸载 WinEventHook）
pub struct FullscreenHook {
    foreground_hook: HWINEVENTHOOK,
    location_hook: HWINEVENTHOOK,
}

impl FullscreenHook {
    /// 在 UI 主线程安装前台切换与窗口位置变更监听钩子
    pub fn install(target_hwnd: HWND) -> Option<Self> {
        TARGET_HWND.store(target_hwnd.0 as isize, Ordering::Release);

        // SAFETY: WINEVENT_OUTOFCONTEXT 钩子在当前 UI 消息循环线程回调，不向其他进程注入 DLL。
        let foreground_hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        // SAFETY: 同上，监听全屏切换引发的窗口尺寸/边界变更。
        let location_hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_LOCATIONCHANGE,
                EVENT_OBJECT_LOCATIONCHANGE,
                None,
                Some(win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };

        if foreground_hook.0.is_null() && location_hook.0.is_null() {
            TARGET_HWND.store(0, Ordering::Release);
            return None;
        }

        Some(Self {
            foreground_hook,
            location_hook,
        })
    }
}

impl Drop for FullscreenHook {
    fn drop(&mut self) {
        TARGET_HWND.store(0, Ordering::Release);
        // SAFETY: 句柄由本实例通过 SetWinEventHook 创建且仅卸载一次。
        unsafe {
            if !self.foreground_hook.0.is_null() {
                let _ = UnhookWinEvent(self.foreground_hook);
            }
            if !self.location_hook.0.is_null() {
                let _ = UnhookWinEvent(self.location_hook);
            }
        }
    }
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    // 对高频率 LOCATIONCHANGE 事件只关注顶层前台窗口本身，过滤子控件与后台窗口保持 0% CPU 负担
    if event == EVENT_OBJECT_LOCATIONCHANGE {
        if id_object != OBJID_WINDOW.0 || hwnd.0.is_null() {
            return;
        }
        // SAFETY: 只读查询当前前台窗口句柄。
        let fg = unsafe { GetForegroundWindow() };
        if fg != hwnd {
            return;
        }
    }

    let raw = TARGET_HWND.load(Ordering::Acquire);
    if raw != 0 {
        let target = HWND(raw as *mut core::ffi::c_void);
        // SAFETY: 仅向主窗口异步投递轻量通知消息，不阻塞系统钩子分发。
        unsafe {
            let _ = PostMessageW(Some(target), WM_APP_FULLSCREEN_CHECK, WPARAM(0), LPARAM(0));
        }
    }
}

fn get_window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: buf 提供固定有效可写空间。
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

fn get_window_process_basename(hwnd: HWND) -> Option<String> {
    let mut pid: u32 = 0;
    // SAFETY: GetWindowThreadProcessId 只读获取窗口所属 PID。
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return None;
    }

    // SAFETY: 仅申请受限查询权限 PROCESS_QUERY_LIMITED_INFORMATION 读取进程路径。
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    // SAFETY: handle 为有效进程句柄，buf 与 len 指向栈上 512 个 u16 的可写缓冲区。
    let ok = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .is_ok();
    // SAFETY: 关闭刚打开的进程句柄，防止泄漏。
    unsafe {
        let _ = windows::Win32::Foundation::CloseHandle(handle);
    }

    if !ok || len == 0 {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    full.rsplit('\\').next().map(ToOwned::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_maximized_window_leaving_taskbar_visible_should_not_trigger() {
        // 1920x1080 屏幕，任务栏高 48px，普通最大化窗口底边停在 1032
        let monitor = (0, 0, 1920, 1080);
        let maximized = (0, 0, 1920, 1032);
        assert!(!is_window_covering_monitor(
            maximized,
            monitor,
            "Chrome_WidgetWin_1"
        ));
    }

    #[test]
    fn borderless_game_or_fullscreen_video_covering_monitor_should_trigger() {
        let monitor = (0, 0, 2560, 1440);
        let fullscreen = (0, 0, 2560, 1440);
        assert!(is_window_covering_monitor(
            fullscreen,
            monitor,
            "Chrome_WidgetWin_1"
        ));
    }

    #[test]
    fn desktop_shell_windows_should_always_be_excluded() {
        let monitor = (0, 0, 1920, 1080);
        assert!(!is_window_covering_monitor(monitor, monitor, "Progman"));
        assert!(!is_window_covering_monitor(monitor, monitor, "WorkerW"));
    }

    #[test]
    fn secondary_monitor_with_negative_coordinates_should_work() {
        // 副屏在主屏左侧：X 为 -1920..0
        let left_monitor = (-1920, 0, 0, 1080);
        let left_fullscreen = (-1920, 0, 0, 1080);
        let right_window = (100, 100, 1200, 800);

        assert!(is_window_covering_monitor(
            left_fullscreen,
            left_monitor,
            "UnrealWindow"
        ));
        assert!(!is_window_covering_monitor(
            right_window,
            left_monitor,
            "Code"
        ));
    }
}
