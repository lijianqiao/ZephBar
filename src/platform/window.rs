//! Win32 分形态窗口管理、Per-Monitor DPI V2 适配与高精度呼出计时器
//!
//! 实现流程：
//! 1. 进程启动前声明 `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2` 并创建 WinRT `DispatcherQueueController`；
//! 2. 主交互窗口使用 `WS_POPUP` + `WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP`，
//!    不占任务栏、零冗余 GDI 重定向表面；呼出时自动检测鼠标所在显示器并居中贴顶放置；
//! 3. 独立微胶囊窗（`ToastWindow`）使用 `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`，
//!    保证 100% 跨进程鼠标穿透且永不抢走用户当前输入焦点；
//! 4. 提供基于 `QueryPerformanceCounter` 的微秒级高精度计时器，验证热呼出 ≤ 16ms 红线。

use std::path::PathBuf;

use windows::System::DispatcherQueueController;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Shell::{
    FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    GWLP_USERDATA, GetCursorPos, GetWindowLongPtrW, HWND_TOPMOST, IDC_ARROW, IDC_HAND,
    IsWindowVisible, LoadCursorW, PostMessageW, RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_LBUTTONUP, WM_NCCREATE, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::error::ZephResult;
use crate::platform::load_embedded_app_icon;
use crate::ui::layout::{
    PILL_IDLE_HEIGHT, PILL_IDLE_WIDTH, TOAST_HEIGHT, TOAST_WIDTH, WINDOW_LOGICAL_HEIGHT,
    WINDOW_LOGICAL_WIDTH,
};

const MAIN_CLASS_NAME: PCWSTR = w!("ZephBar_MainWindow");
const TOAST_CLASS_NAME: PCWSTR = w!("ZephBar_ToastPill");
const PILL_CLASS_NAME: PCWSTR = w!("ZephBar_PillIdle");

/// 点击常驻灵动岛胶囊时向主窗口投递的自定义消息
pub const WM_APP_PILL_CLICK: u32 = 0x8000 + 0x22;

/// 启用每显示器高 DPI V2 感知（需在创建任何窗口前调用）
pub fn enable_per_monitor_dpi_v2() {
    // SAFETY: 进程级一次性只写配置，兼容 Win10 1703+ 与 Win11。
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// 为当前 UI STA 线程初始化 WinRT DispatcherQueue（Windows.UI.Composition 的硬前提）
pub fn init_dispatcher_queue() -> ZephResult<DispatcherQueueController> {
    let options = DispatcherQueueOptions {
        dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
        threadType: DQTYPE_THREAD_CURRENT,
        apartmentType: DQTAT_COM_NONE,
    };
    // SAFETY: 在 UI 主线程创建线程绑定的调度队列控制器，由调用方持有直至退出。
    let controller = unsafe { CreateDispatcherQueueController(options)? };
    Ok(controller)
}

/// 创建主灵动岛交互窗口（固定透明合成容器，初始隐藏）
pub fn create_main_window(
    wnd_proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    user_data: *mut core::ffi::c_void,
) -> ZephResult<(HWND, u32)> {
    // SAFETY: 在当前进程注册唯一窗口类并创建无边框置顶 DirectComposition 宿主窗。
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let app_icon_lg = load_embedded_app_icon(false).unwrap_or_default();
        let app_icon_sm = load_embedded_app_icon(true).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            hIcon: app_icon_lg,
            hIconSm: app_icon_sm,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: MAIN_CLASS_NAME,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);

        let (x, y, w, h, dpi) =
            compute_cursor_monitor_rect(WINDOW_LOGICAL_WIDTH, WINDOW_LOGICAL_HEIGHT);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
            MAIN_CLASS_NAME,
            w!("ZephBar"),
            WS_POPUP,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(instance.into()),
            Some(user_data),
        )?;
        Ok((hwnd, dpi))
    }
}

/// 定位主窗口到当前鼠标所在屏幕的顶部居中位置，返回目标屏幕 DPI
pub fn position_main_on_cursor_monitor(hwnd: HWND) -> u32 {
    let (x, y, w, h, dpi) =
        compute_cursor_monitor_rect(WINDOW_LOGICAL_WIDTH, WINDOW_LOGICAL_HEIGHT);
    // SAFETY: 仅在呼出瞬间一次性把隐藏窗口放到目标屏顶部居中，动画期间不再调 SetWindowPos。
    unsafe {
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
    dpi
}

/// 显示并激活主搜索窗口以获取键盘与中文输入法焦点
pub fn show_and_focus(hwnd: HWND) {
    // SAFETY: 窗口句柄有效，ShowWindow + SetForegroundWindow 协同激活。
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetForegroundWindow(hwnd);
    }
}

/// 立即隐藏窗口（隐藏后不占渲染与前台焦点）
pub fn hide_window(hwnd: HWND) {
    // SAFETY: 窗口句柄有效。
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

/// 独立顶部状态微胶囊窗口（100% 跨进程鼠标穿透、永不抢焦点）
pub struct ToastWindow {
    pub hwnd: HWND,
    pub dpi: u32,
}

impl ToastWindow {
    pub fn create() -> ZephResult<Self> {
        // SAFETY: 创建极轻独立的分层鼠标穿透窗口，仅处理默认消息。
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(toast_wnd_proc),
                hInstance: instance.into(),
                lpszClassName: TOAST_CLASS_NAME,
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);

            let (x, y, w, h, dpi) =
                compute_cursor_monitor_rect(TOAST_WIDTH + 24.0, TOAST_HEIGHT + 16.0);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW,
                TOAST_CLASS_NAME,
                w!("ZephBar Toast"),
                WS_POPUP,
                x,
                y,
                w,
                h,
                None,
                None,
                Some(instance.into()),
                None,
            )?;
            Ok(Self { hwnd, dpi })
        }
    }

    /// 计算当前鼠标所在屏幕顶部居中的物理位置与 DPI（先渲染再置顶展示，避免旧内容闪一帧）
    pub fn target_rect(&mut self) -> (i32, i32, i32, i32, u32) {
        let rect = compute_cursor_monitor_rect(TOAST_WIDTH + 24.0, TOAST_HEIGHT + 16.0);
        self.dpi = rect.4;
        rect
    }

    /// 定位到目标坐标并强制置于 `HWND_TOPMOST` Z 序最前（严格浮于已呼出的主窗口/设置页之上，绝不抢焦点）
    pub fn show_topmost_at(&self, x: i32, y: i32, w: i32, h: i32) {
        // SAFETY: 去掉 SWP_NOZORDER 并指定 HWND_TOPMOST + SWP_NOACTIVATE | SWP_SHOWWINDOW，
        // 确保即使主窗口本身是前台 TOPMOST 窗口，微胶囊依然严格排在其前方且不夺取输入焦点。
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    /// 若当前微胶囊正在显示，将其重新拉回 `HWND_TOPMOST` Z 序最前（防止主窗聚焦或点击时盖住提示）
    pub fn raise_if_visible(&self) {
        // SAFETY: 仅在窗口可见时调整 Z 序，不移动、不改尺寸、不抢焦点。
        unsafe {
            if IsWindowVisible(self.hwnd).as_bool() {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }

    pub fn hide(&self) {
        hide_window(self.hwnd);
    }
}

impl Drop for ToastWindow {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            // SAFETY: 句柄由本结构创建且仅销毁一次。
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

unsafe extern "system" fn toast_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: 默认消息处理。
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// 可选顶部极窄常驻灵动岛窗口（静态停靠在主屏顶部居中，单击唤醒主交互栏）
pub struct PillIdleWindow {
    pub hwnd: HWND,
    pub dpi: u32,
}

impl PillIdleWindow {
    pub fn create(owner_hwnd: HWND) -> ZephResult<Self> {
        // SAFETY: 创建极轻独立的分层可点击微胶囊，通过 GWLP_USERDATA 持有主窗口句柄以便回传点击消息。
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(pill_wnd_proc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_HAND)?,
                lpszClassName: PILL_CLASS_NAME,
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);

            let (x, y, w, h, dpi) = compute_monitor_rect_at(
                POINT { x: 0, y: 0 },
                PILL_IDLE_WIDTH + 16.0,
                PILL_IDLE_HEIGHT + 16.0,
            );
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                PILL_CLASS_NAME,
                w!("ZephBar Pill"),
                WS_POPUP,
                x,
                y,
                w,
                h,
                None,
                None,
                Some(instance.into()),
                Some(owner_hwnd.0),
            )?;
            Ok(Self { hwnd, dpi })
        }
    }

    pub fn reposition_and_show(&mut self) -> u32 {
        let (x, y, w, h, dpi) = compute_monitor_rect_at(
            POINT { x: 0, y: 0 },
            PILL_IDLE_WIDTH + 16.0,
            PILL_IDLE_HEIGHT + 16.0,
        );
        self.dpi = dpi;
        // SAFETY: SWP_NOACTIVATE + SW_SHOWNOACTIVATE 展示常驻微胶囊，绝不抢焦点。
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
        dpi
    }

    pub fn hide(&self) {
        hide_window(self.hwnd);
    }
}

impl Drop for PillIdleWindow {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            // SAFETY: 句柄由本结构创建且仅销毁一次。
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

unsafe extern "system" fn pill_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        // SAFETY: 保存主窗口句柄供后续左键点击事件转发。
        unsafe {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
    }
    if msg == WM_LBUTTONUP {
        // SAFETY: GWLP_USERDATA 保存的是主窗口 HWND。
        unsafe {
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
            if raw != 0 {
                let owner = HWND(raw as *mut core::ffi::c_void);
                let _ = PostMessageW(Some(owner), WM_APP_PILL_CLICK, WPARAM(0), LPARAM(0));
            }
        }
        return LRESULT(0);
    }
    // SAFETY: 其余窗口消息交由系统默认窗口过程处理。
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// 根据当前鼠标所在显示器，计算顶部居中窗口的物理坐标 `(x, y, w, h, dpi)`
pub fn compute_cursor_monitor_rect(logical_w: f32, logical_h: f32) -> (i32, i32, i32, i32, u32) {
    let mut pt = POINT::default();
    // SAFETY: 只读获取鼠标屏幕坐标。
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    compute_monitor_rect_at(pt, logical_w, logical_h)
}

/// 根据指定屏幕点所在显示器，计算顶部居中窗口的物理坐标 `(x, y, w, h, dpi)`
pub fn compute_monitor_rect_at(
    pt: POINT,
    logical_w: f32,
    logical_h: f32,
) -> (i32, i32, i32, i32, u32) {
    // SAFETY: 只读获取指定点所在显示器边界与有效 DPI。
    unsafe {
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);

        let mut dpi_x: u32 = 96;
        let mut dpi_y: u32 = 96;
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut dpi_x, &raw mut dpi_y);
        let dpi = dpi_x.max(96);
        let scale = dpi as f32 / 96.0;

        let phys_w = (logical_w * scale).ceil() as i32;
        let phys_h = (logical_h * scale).ceil() as i32;

        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut mi).as_bool() {
            let mon_w = mi.rcMonitor.right - mi.rcMonitor.left;
            let x = mi.rcMonitor.left + (mon_w - phys_w) / 2;
            let y = mi.rcMonitor.top;
            (x, y, phys_w, phys_h, dpi)
        } else {
            (200, 0, phys_w, phys_h, dpi)
        }
    }
}

/// 基于 `QueryPerformanceCounter` 的单调微秒计时器（用于精确验证 ≤ 16ms 热呼出与弹簧帧间隔）
#[derive(Debug, Clone, Copy)]
pub struct QpcClock {
    freq: f64,
}

impl QpcClock {
    pub fn new() -> Self {
        let mut freq = 1i64;
        // SAFETY: QueryPerformanceFrequency 在 Windows XP+ 上恒成功。
        unsafe {
            let _ = QueryPerformanceFrequency(&raw mut freq);
        }
        Self {
            freq: freq.max(1) as f64,
        }
    }

    pub fn now(&self) -> i64 {
        let mut counter = 0i64;
        // SAFETY: QueryPerformanceCounter 写入局部栈变量。
        unsafe {
            let _ = QueryPerformanceCounter(&raw mut counter);
        }
        counter
    }

    pub fn elapsed_secs(&self, start: i64, end: i64) -> f32 {
        ((end - start).max(0) as f64 / self.freq) as f32
    }

    pub fn elapsed_ms(&self, start: i64, end: i64) -> f64 {
        ((end - start).max(0) as f64 * 1000.0) / self.freq
    }
}

/// 弹出 Windows 原生文件夹选择器（`IFileOpenDialog + FOS_PICKFOLDERS`），供设置中心安全迁移目录使用
pub fn pick_folder_dialog(owner: HWND, title: &str) -> Option<PathBuf> {
    // SAFETY: 在 UI STA 主线程通过 COM 创建并展示系统文件夹选择框，使用 CoTaskMemFree 释放系统分配的 PWSTR。
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().ok()?;
        dialog.SetOptions(opts | FOS_PICKFOLDERS).ok()?;
        let title_h = HSTRING::from(title);
        let _ = dialog.SetTitle(&title_h);
        if dialog.Show(Some(owner)).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path_str = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0.cast()));
        path_str.map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{GW_HWNDNEXT, GetWindow};

    /// 验证窗口 `upper` 在 Win32 Z 序中严格位于 `lower` 前方（从 upper 向 GW_HWNDNEXT 遍历能遇到 lower）
    fn is_strictly_above(upper: HWND, lower: HWND) -> bool {
        // SAFETY: 仅只读遍历系统顶层窗口链表。
        unsafe {
            let mut cur = GetWindow(upper, GW_HWNDNEXT).unwrap_or_default();
            let mut guard = 0usize;
            while !cur.0.is_null() && guard < 2048 {
                if cur == lower {
                    return true;
                }
                cur = GetWindow(cur, GW_HWNDNEXT).unwrap_or_default();
                guard += 1;
            }
            false
        }
    }

    #[test]
    fn toast_window_should_stay_above_main_window_in_z_order() {
        let mut toast = ToastWindow::create().expect("创建 ToastWindow 失败");
        // SAFETY: 创建与主交互窗同样带 WS_EX_TOPMOST 的测试窗口，测试结束后立即销毁。
        let main_hwnd = unsafe {
            let instance = GetModuleHandleW(None).expect("获取模块句柄失败");
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                TOAST_CLASS_NAME,
                w!("ZephBar Test Main"),
                WS_POPUP,
                -32000,
                -32000,
                40,
                40,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .expect("创建测试主窗失败")
        };

        // 1. 先把主窗提到 TOPMOST 最前（模拟用户已呼出设置页/主窗）
        // SAFETY: 仅把测试窗口提到顶层用于模拟主窗在前台。
        unsafe {
            let _ = SetWindowPos(
                main_hwnd,
                Some(HWND_TOPMOST),
                -32000,
                -32000,
                40,
                40,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }

        // 2. 弹出 ToastWindow，验证其严格排在主窗前方
        let (_, _, w, h, _) = toast.target_rect();
        toast.show_topmost_at(-32000, -32000, w, h);
        assert!(
            is_strictly_above(toast.hwnd, main_hwnd),
            "弹出 ToastWindow 后应严格位于主 TOPMOST 窗口前方"
        );

        // 3. 模拟主窗再次被置顶聚焦后，调用 raise_if_visible 应把 Toast 重新拉回最前
        // SAFETY: 再次将测试主窗提到最前。
        unsafe {
            let _ = SetWindowPos(
                main_hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        toast.raise_if_visible();
        assert!(
            is_strictly_above(toast.hwnd, main_hwnd),
            "主窗重新聚焦后 raise_if_visible 应保持 Toast 位于主窗前方"
        );

        toast.hide();
        // SAFETY: 销毁测试窗口。
        unsafe {
            let _ = DestroyWindow(main_hwnd);
        }
    }
}
