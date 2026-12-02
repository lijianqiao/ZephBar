//! 全局热键注册与全屏免打扰动态启停
//!
//! 实现流程：
//! 1. 使用 Win32 `RegisterHotKey` 注册默认 `Alt + Space`（附加 `MOD_NOREPEAT` 防止长按连续触发）；
//! 2. 注册冲突时返回显式 `ZephError::HotkeyConflict`，由上层托盘气泡提醒用户而非直接崩溃；
//! 3. 配合全屏免打扰提供 `suspend()` 与 `resume()`：进入全屏游戏/视频时彻底注销系统热键，
//!    确保误按快捷键时 100% 透传给前台游戏不吞键，退出全屏后无缝重新注册。

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VK_SPACE,
};

use crate::error::{ZephError, ZephResult};

/// 默认全局呼出热键 ID
pub const HOTKEY_ID_TOGGLE: i32 = 1;

/// 全局热键生命周期管理器（Drop 时自动释放热键）
pub struct GlobalHotkey {
    hwnd: HWND,
    id: i32,
    modifiers: HOT_KEY_MODIFIERS,
    vk: u32,
    registered: bool,
    suspended: bool,
}

impl GlobalHotkey {
    /// 为指定窗口注册默认 `Alt + Space` 热键
    pub fn register_default(hwnd: HWND) -> ZephResult<Self> {
        let mut hk = Self {
            hwnd,
            id: HOTKEY_ID_TOGGLE,
            modifiers: MOD_ALT | MOD_NOREPEAT,
            vk: VK_SPACE.0 as u32,
            registered: false,
            suspended: false,
        };
        hk.register_inner()?;
        Ok(hk)
    }

    /// 创建一个尚未激活的占位句柄（当初始热键已被占用时，仍允许程序通过托盘正常运行）
    pub fn inactive(hwnd: HWND) -> Self {
        Self {
            hwnd,
            id: HOTKEY_ID_TOGGLE,
            modifiers: MOD_ALT | MOD_NOREPEAT,
            vk: VK_SPACE.0 as u32,
            registered: false,
            suspended: false,
        }
    }

    /// 全屏免打扰进入时临时注销热键，保证游戏/全屏视频下绝不吞键
    pub fn suspend(&mut self) {
        if self.suspended {
            return;
        }
        self.suspended = true;
        if self.registered {
            // SAFETY: 句柄与热键 ID 均由本实例注册并由 UI 主线程管理。
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), self.id);
            }
            self.registered = false;
        }
    }

    /// 退出全屏后自动恢复热键注册
    pub fn resume(&mut self) -> ZephResult<()> {
        if !self.suspended && self.registered {
            return Ok(());
        }
        self.suspended = false;
        if !self.registered {
            self.register_inner()?;
        }
        Ok(())
    }

    pub fn is_registered(&self) -> bool {
        self.registered
    }

    fn register_inner(&mut self) -> ZephResult<()> {
        // SAFETY: hwnd 为当前 UI 线程创建的有效窗口，RegisterHotKey 按 Windows 规范注册系统级热键。
        let res = unsafe { RegisterHotKey(Some(self.hwnd), self.id, self.modifiers, self.vk) };
        match res {
            Ok(()) => {
                self.registered = true;
                Ok(())
            }
            Err(_) => Err(ZephError::HotkeyConflict {
                shortcut: "Alt + Space".to_string(),
            }),
        }
    }
}

impl Drop for GlobalHotkey {
    fn drop(&mut self) {
        if self.registered {
            // SAFETY: 与 RegisterHotKey 成对释放。
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), self.id);
            }
            self.registered = false;
        }
    }
}
