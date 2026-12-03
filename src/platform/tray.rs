//! 系统托盘图标、轻量右键菜单与冲突气泡提示
//!
//! 实现流程：
//! 1. 使用 `Shell_NotifyIconW` 注册常驻系统托盘图标，按系统 DPI 加载内嵌于 `ZephBar.exe` PE 资源的自定义液态玻璃图标（测试或无资源环境下自动回退系统默认图标）；
//! 2. 响应托盘左键单击唤出主搜索条、右键弹出极简原生菜单（唤出、设置、重建索引、打开目录、全屏免打扰、退出）；
//! 3. 当 `Alt + Space` 被其他软件占用时，通过 `NIF_INFO` 气泡清晰提示用户，Drop 时成对注销图标并释放 `HICON` 句柄。

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, HICON, IDI_APPLICATION,
    LoadIconW, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, PostMessageW,
    SetForegroundWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TrackPopupMenu, WM_NULL,
};
use windows::core::PCWSTR;

use crate::error::ZephResult;
use crate::platform::load_embedded_app_icon;

/// 托盘回调自定义消息
pub const WM_APP_TRAY: u32 = 0x8000 + 0x20;

const TRAY_UID: u32 = 1;
const CMD_SETTINGS: u32 = 1000;
const CMD_TOGGLE: u32 = 1001;
const CMD_REBUILD_INDEX: u32 = 1002;
const CMD_OPEN_CONFIG_DIR: u32 = 1003;
const CMD_TOGGLE_DND: u32 = 1004;
const CMD_EXIT: u32 = 1005;

/// 托盘菜单选中动作
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ToggleLauncher,
    OpenSettings,
    RebuildIndex,
    OpenConfigDir,
    ToggleFullscreenDnd,
    Exit,
}

/// 系统托盘图标守卫（Drop 时自动移除并释放自有图标句柄，防止残留幽灵图标或资源泄漏）
pub struct TrayIcon {
    hwnd: HWND,
    added: bool,
    owned_icon: Option<HICON>,
}

impl TrayIcon {
    /// 创建并注册系统托盘图标
    pub fn create(hwnd: HWND) -> ZephResult<Self> {
        let mut nid = build_base_nid(hwnd);
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_APP_TRAY;
        let owned_icon = load_embedded_app_icon(true);
        nid.hIcon = match owned_icon {
            Some(icon) => icon,
            // SAFETY: 仅在未嵌入 PE 资源的测试环境中回退系统内置标准图标。
            None => unsafe { LoadIconW(None, IDI_APPLICATION)? },
        };
        write_wide_slice(&mut nid.szTip, "ZephBar (闪念) — Alt + Space 呼出");

        // SAFETY: nid.cbSize 与各字段均已完整初始化。
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
        Ok(Self {
            hwnd,
            added: ok,
            owned_icon,
        })
    }

    /// 弹出系统托盘气泡提示（例如热键冲突提醒）
    pub fn show_warning_balloon(&self, title: &str, body: &str) {
        if !self.added {
            return;
        }
        let mut nid = build_base_nid(self.hwnd);
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = NIIF_WARNING;
        write_wide_slice(&mut nid.szInfoTitle, title);
        write_wide_slice(&mut nid.szInfo, body);

        // SAFETY: 仅修改已注册托盘图标的气泡字段。
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    /// 基于窗口句柄弹出模态右键菜单（允许调用方在进入 `TrackPopupMenu` 嵌套消息循环前先释放状态借用）
    pub fn show_context_menu_for_hwnd(
        hwnd: HWND,
        dnd_enabled: bool,
        fullscreen_active: bool,
    ) -> Option<TrayAction> {
        // SAFETY: 在 UI 线程中创建、展示并立即销毁弹出菜单，遵守 Win32 托盘菜单规范（SetForegroundWindow + WM_NULL）。
        unsafe {
            let menu = CreatePopupMenu().ok()?;

            let toggle_label = encode_wide("呼出闪念 (Alt + Space)");
            let settings_label = encode_wide("设置中心...");
            let rebuild_label = encode_wide("重建全盘文件索引");
            let open_dir_label = encode_wide("打开配置与脚本目录");
            let dnd_text = if fullscreen_active {
                "全屏免打扰（当前全屏已暂停热键）"
            } else {
                "全屏免打扰（游戏/视频不吞键）"
            };
            let dnd_label = encode_wide(dnd_text);
            let exit_label = encode_wide("退出 ZephBar");

            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_TOGGLE as usize,
                PCWSTR(toggle_label.as_ptr()),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_SETTINGS as usize,
                PCWSTR(settings_label.as_ptr()),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_REBUILD_INDEX as usize,
                PCWSTR(rebuild_label.as_ptr()),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_OPEN_CONFIG_DIR as usize,
                PCWSTR(open_dir_label.as_ptr()),
            );
            let dnd_flags = MF_STRING
                | if dnd_enabled {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };
            let _ = AppendMenuW(
                menu,
                dnd_flags,
                CMD_TOGGLE_DND as usize,
                PCWSTR(dnd_label.as_ptr()),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_EXIT as usize,
                PCWSTR(exit_label.as_ptr()),
            );

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD,
                pt.x,
                pt.y,
                Some(0),
                hwnd,
                None,
            );
            let _ = PostMessageW(Some(hwnd), WM_NULL, Default::default(), Default::default());
            let _ = DestroyMenu(menu);

            match cmd.0 as u32 {
                CMD_TOGGLE => Some(TrayAction::ToggleLauncher),
                CMD_SETTINGS => Some(TrayAction::OpenSettings),
                CMD_REBUILD_INDEX => Some(TrayAction::RebuildIndex),
                CMD_OPEN_CONFIG_DIR => Some(TrayAction::OpenConfigDir),
                CMD_TOGGLE_DND => Some(TrayAction::ToggleFullscreenDnd),
                CMD_EXIT => Some(TrayAction::Exit),
                _ => None,
            }
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        if self.added {
            let nid = build_base_nid(self.hwnd);
            // SAFETY: 与 NIM_ADD 成对注销。
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.added = false;
        }
        if let Some(icon) = self.owned_icon.take() {
            // SAFETY: owned_icon 由 LoadImageW 独立实例化，注销托盘后立即释放防止 GDI 句柄泄漏。
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
    }
}

fn build_base_nid(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        ..Default::default()
    }
}

fn encode_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn write_wide_slice(dst: &mut [u16], text: &str) {
    dst.fill(0);
    let max_chars = dst.len().saturating_sub(1);
    for (slot, unit) in dst.iter_mut().take(max_chars).zip(text.encode_utf16()) {
        *slot = unit;
    }
}
