//! 全局热键注册与全屏免打扰动态启停
//!
//! 实现流程：
//! 1. 使用 Win32 `RegisterHotKey` 注册默认 `Alt + Space` 呼出热键与 `Ctrl + Shift + V` 独立剪贴板热键（均附加 `MOD_NOREPEAT` 防止长按连发）；
//! 2. 主热键冲突时返回显式 `ZephError::HotkeyConflict`，由上层托盘气泡提醒用户而非直接崩溃；剪贴板热键冲突则静默降级为托盘/前缀 `cc ` 呼出；
//! 3. 配合全屏免打扰提供 `suspend()` 与 `resume()`：进入全屏游戏/视频时同步彻底注销全部系统热键，
//!    确保误按快捷键时 100% 透传给前台游戏不吞键，退出全屏后无缝重新注册。

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey,
    UnregisterHotKey, VK_SPACE, VK_V,
};

use crate::error::{ZephError, ZephResult};

/// 默认全局呼出热键 ID（Alt + Space）
pub const HOTKEY_ID_TOGGLE: i32 = 1;
/// 独立全局剪贴板流呼出热键 ID（Ctrl + Shift + V）
pub const HOTKEY_ID_CLIPBOARD: i32 = 2;

struct HotkeySlot {
    id: i32,
    modifiers: HOT_KEY_MODIFIERS,
    vk: u32,
    registered: bool,
    enabled: bool,
}

impl HotkeySlot {
    fn unregister(&mut self, hwnd: HWND) {
        if self.registered {
            // SAFETY: hwnd 与热键 ID 均由本实例在 UI 主线程注册。
            unsafe {
                let _ = UnregisterHotKey(Some(hwnd), self.id);
            }
            self.registered = false;
        }
    }

    fn try_register(&mut self, hwnd: HWND) -> bool {
        if !self.enabled || self.registered {
            return self.registered;
        }
        // SAFETY: hwnd 为当前 UI 线程创建的有效窗口，RegisterHotKey 按 Win32 规范注册系统级热键。
        let ok = unsafe { RegisterHotKey(Some(hwnd), self.id, self.modifiers, self.vk) }.is_ok();
        self.registered = ok;
        ok
    }
}

/// 全局热键生命周期管理器（Drop 时自动释放全部热键）
pub struct GlobalHotkey {
    hwnd: HWND,
    toggle: HotkeySlot,
    clipboard: HotkeySlot,
    suspended: bool,
}

impl GlobalHotkey {
    /// 为指定窗口注册默认 `Alt + Space` 与 `Ctrl + Shift + V` 热键
    pub fn register_default(hwnd: HWND) -> ZephResult<Self> {
        let mut mgr = Self {
            hwnd,
            toggle: HotkeySlot {
                id: HOTKEY_ID_TOGGLE,
                modifiers: MOD_ALT | MOD_NOREPEAT,
                vk: VK_SPACE.0 as u32,
                registered: false,
                enabled: true,
            },
            clipboard: HotkeySlot {
                id: HOTKEY_ID_CLIPBOARD,
                modifiers: MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT,
                vk: VK_V.0 as u32,
                registered: false,
                enabled: true,
            },
            suspended: false,
        };

        if !mgr.toggle.try_register(hwnd) {
            return Err(ZephError::HotkeyConflict {
                shortcut: "Alt + Space".to_string(),
            });
        }
        // 独立剪贴板热键尽力注册；若被系统或其他工具占用则降级，不阻断主程序启动
        let _ = mgr.clipboard.try_register(hwnd);
        Ok(mgr)
    }

    /// 创建一个尚未激活的占位句柄（当初始热键已被占用时，仍允许程序通过托盘正常运行）
    pub fn inactive(hwnd: HWND) -> Self {
        Self {
            hwnd,
            toggle: HotkeySlot {
                id: HOTKEY_ID_TOGGLE,
                modifiers: MOD_ALT | MOD_NOREPEAT,
                vk: VK_SPACE.0 as u32,
                registered: false,
                enabled: false,
            },
            clipboard: HotkeySlot {
                id: HOTKEY_ID_CLIPBOARD,
                modifiers: MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT,
                vk: VK_V.0 as u32,
                registered: false,
                enabled: true,
            },
            suspended: false,
        }
    }

    /// 全屏免打扰进入时临时注销全部热键，保证游戏/全屏视频下绝不吞键
    pub fn suspend(&mut self) {
        if self.suspended {
            return;
        }
        self.suspended = true;
        self.toggle.unregister(self.hwnd);
        self.clipboard.unregister(self.hwnd);
    }

    /// 退出全屏后自动恢复热键注册
    pub fn resume(&mut self) -> ZephResult<()> {
        if !self.suspended && self.toggle.registered {
            return Ok(());
        }
        self.suspended = false;
        if self.toggle.enabled && !self.toggle.try_register(self.hwnd) {
            return Err(ZephError::HotkeyConflict {
                shortcut: "Alt + Space".to_string(),
            });
        }
        let _ = self.clipboard.try_register(self.hwnd);
        Ok(())
    }
}

impl Drop for GlobalHotkey {
    fn drop(&mut self) {
        self.toggle.unregister(self.hwnd);
        self.clipboard.unregister(self.hwnd);
    }
}
