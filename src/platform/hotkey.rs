//! 全局热键注册、配置字符串解析、运行期热替换与全屏免打扰动态启停
//!
//! 实现流程：
//! 1. 解析用户配置的组合键字符串（如 `"Alt+Space"`、`"Ctrl+Shift+V"`、`"Alt+Q"`、`"F8"`），转为 Win32 `HOT_KEY_MODIFIERS + VK`；
//! 2. 通过 `RegisterHotKey` 注册主呼出热键与独立剪贴板热键（均附加 `MOD_NOREPEAT` 防止长按连发），冲突时清晰报错；
//! 3. 支持配置页按键录制后运行期零重启更新热键（冲突自动回滚旧热键），并配合全屏免打扰提供 `suspend()` 与 `resume()`。

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey, VK_CONTROL, VK_F1, VK_F12, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_MENU, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA,
    VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
    VK_SPACE, VK_TAB, VK_V,
};

use crate::error::{ZephError, ZephResult};

/// 默认全局呼出热键 ID（默认 `Alt + Space`）
pub const HOTKEY_ID_TOGGLE: i32 = 1;
/// 独立全局剪贴板流呼出热键 ID（默认 `Ctrl + Shift + V`）
pub const HOTKEY_ID_CLIPBOARD: i32 = 2;

/// 解析后的标准热键定义
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHotkey {
    pub modifiers: HOT_KEY_MODIFIERS,
    pub vk: u32,
    pub label: String,
}

/// 判断给定虚拟键码是否为纯修饰键（录制组合键时忽略单独按下 Ctrl/Alt/Shift/Win）
pub fn is_modifier_vk(vk: u16) -> bool {
    matches!(
        vk,
        x if x == VK_CONTROL.0
            || x == VK_LCONTROL.0
            || x == VK_RCONTROL.0
            || x == VK_MENU.0
            || x == VK_LMENU.0
            || x == VK_RMENU.0
            || x == VK_SHIFT.0
            || x == VK_LSHIFT.0
            || x == VK_RSHIFT.0
            || x == VK_LWIN.0
            || x == VK_RWIN.0
    )
}

/// 将用户按下的修饰键与主键格式化为标准配置串（如 `"Alt+Space"`）；单普通字母键无修饰键时拒绝防误触
pub fn format_hotkey_from_vk(
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
    vk: u16,
) -> Option<String> {
    if is_modifier_vk(vk) {
        return None;
    }
    let key_name = vk_to_key_name(vk)?;
    let is_fn_key = (VK_F1.0..=VK_F12.0).contains(&vk);
    if !ctrl && !alt && !shift && !win && !is_fn_key {
        return None;
    }
    // 禁止仅用 Shift + 字母/数字充当全局热键，防止影响正常打字
    if !ctrl && !alt && !win && shift && !is_fn_key && vk != VK_SPACE.0 {
        return None;
    }

    let mut parts: Vec<&str> = Vec::with_capacity(5);
    if ctrl {
        parts.push("Ctrl");
    }
    if alt {
        parts.push("Alt");
    }
    if shift {
        parts.push("Shift");
    }
    if win {
        parts.push("Win");
    }
    parts.push(&key_name);
    Some(parts.join("+"))
}

/// 将配置字符串（如 `"Alt+Space"`、`"ctrl + shift + v"`）解析为 Win32 热键参数与规范标签
pub fn parse_hotkey(spec: &str) -> Option<ParsedHotkey> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut win = false;
    let mut main_vk: Option<u16> = None;

    for raw_part in trimmed.split('+') {
        let token = raw_part.trim();
        if token.is_empty() {
            continue;
        }
        match token.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => ctrl = true,
            "alt" | "menu" => alt = true,
            "shift" => shift = true,
            "win" | "super" | "meta" => win = true,
            other => {
                if main_vk.is_some() {
                    return None;
                }
                main_vk = key_name_to_vk(other);
            }
        }
    }

    let vk = main_vk?;
    let label = format_hotkey_from_vk(ctrl, alt, shift, win, vk)?;
    let mut mods = MOD_NOREPEAT;
    if ctrl {
        mods |= MOD_CONTROL;
    }
    if alt {
        mods |= MOD_ALT;
    }
    if shift {
        mods |= MOD_SHIFT;
    }
    if win {
        mods |= MOD_WIN;
    }

    Some(ParsedHotkey {
        modifiers: mods,
        vk: vk as u32,
        label,
    })
}

fn key_name_to_vk(token: &str) -> Option<u16> {
    if token.len() == 1 {
        let b = token.as_bytes()[0].to_ascii_uppercase();
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            return Some(b as u16);
        }
        return match b {
            b';' => Some(VK_OEM_1.0),
            b'/' => Some(VK_OEM_2.0),
            b'`' => Some(VK_OEM_3.0),
            b'[' => Some(VK_OEM_4.0),
            b'\\' => Some(VK_OEM_5.0),
            b']' => Some(VK_OEM_6.0),
            b'\'' => Some(VK_OEM_7.0),
            b',' => Some(VK_OEM_COMMA.0),
            b'-' => Some(VK_OEM_MINUS.0),
            b'.' => Some(VK_OEM_PERIOD.0),
            b'=' => Some(VK_OEM_PLUS.0),
            _ => None,
        };
    }

    match token {
        "space" | "spacebar" => Some(VK_SPACE.0),
        "tab" => Some(VK_TAB.0),
        "f1" => Some(VK_F1.0),
        "f2" => Some(VK_F1.0 + 1),
        "f3" => Some(VK_F1.0 + 2),
        "f4" => Some(VK_F1.0 + 3),
        "f5" => Some(VK_F1.0 + 4),
        "f6" => Some(VK_F1.0 + 5),
        "f7" => Some(VK_F1.0 + 6),
        "f8" => Some(VK_F1.0 + 7),
        "f9" => Some(VK_F1.0 + 8),
        "f10" => Some(VK_F1.0 + 9),
        "f11" => Some(VK_F1.0 + 10),
        "f12" => Some(VK_F12.0),
        _ => None,
    }
}

fn vk_to_key_name(vk: u16) -> Option<String> {
    if (b'A' as u16..=b'Z' as u16).contains(&vk) || (b'0' as u16..=b'9' as u16).contains(&vk) {
        return Some((vk as u8 as char).to_string());
    }
    if (VK_F1.0..=VK_F12.0).contains(&vk) {
        return Some(format!("F{}", vk - VK_F1.0 + 1));
    }
    let name = match vk {
        x if x == VK_SPACE.0 => "Space",
        x if x == VK_TAB.0 => "Tab",
        x if x == VK_OEM_1.0 => ";",
        x if x == VK_OEM_2.0 => "/",
        x if x == VK_OEM_3.0 => "`",
        x if x == VK_OEM_4.0 => "[",
        x if x == VK_OEM_5.0 => "\\",
        x if x == VK_OEM_6.0 => "]",
        x if x == VK_OEM_7.0 => "'",
        x if x == VK_OEM_COMMA.0 => ",",
        x if x == VK_OEM_MINUS.0 => "-",
        x if x == VK_OEM_PERIOD.0 => ".",
        x if x == VK_OEM_PLUS.0 => "=",
        _ => return None,
    };
    Some(name.to_string())
}

struct HotkeySlot {
    id: i32,
    modifiers: HOT_KEY_MODIFIERS,
    vk: u32,
    label: String,
    registered: bool,
    enabled: bool,
}

impl HotkeySlot {
    fn from_parsed(id: i32, parsed: ParsedHotkey, enabled: bool) -> Self {
        Self {
            id,
            modifiers: parsed.modifiers,
            vk: parsed.vk,
            label: parsed.label,
            registered: false,
            enabled,
        }
    }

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

    /// 原子替换单个热键槽：若新热键注册冲突则回滚旧热键，避免用户陷入无热键状态
    fn replace(&mut self, hwnd: HWND, next: ParsedHotkey, suspended: bool) -> ZephResult<String> {
        let prev_mods = self.modifiers;
        let prev_vk = self.vk;
        let prev_label = self.label.clone();
        let prev_enabled = self.enabled;
        let was_registered = self.registered;

        self.unregister(hwnd);
        self.modifiers = next.modifiers;
        self.vk = next.vk;
        self.label = next.label.clone();
        self.enabled = true;

        if suspended {
            return Ok(next.label);
        }

        if self.try_register(hwnd) {
            Ok(next.label)
        } else {
            self.modifiers = prev_mods;
            self.vk = prev_vk;
            self.label = prev_label;
            self.enabled = prev_enabled;
            if was_registered {
                let _ = self.try_register(hwnd);
            }
            Err(ZephError::HotkeyConflict {
                shortcut: next.label,
            })
        }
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
    fn default_toggle_parsed() -> ParsedHotkey {
        ParsedHotkey {
            modifiers: MOD_ALT | MOD_NOREPEAT,
            vk: VK_SPACE.0 as u32,
            label: "Alt+Space".to_string(),
        }
    }

    fn default_clipboard_parsed() -> ParsedHotkey {
        ParsedHotkey {
            modifiers: MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT,
            vk: VK_V.0 as u32,
            label: "Ctrl+Shift+V".to_string(),
        }
    }

    /// 按配置字符串注册主呼出热键与独立剪贴板热键（配置异常时回退默认值）
    pub fn register_from_config(
        hwnd: HWND,
        toggle_spec: &str,
        clipboard_spec: &str,
    ) -> ZephResult<Self> {
        let toggle_parsed = parse_hotkey(toggle_spec).unwrap_or_else(Self::default_toggle_parsed);
        let clip_parsed =
            parse_hotkey(clipboard_spec).unwrap_or_else(Self::default_clipboard_parsed);

        let mut mgr = Self {
            hwnd,
            toggle: HotkeySlot::from_parsed(HOTKEY_ID_TOGGLE, toggle_parsed.clone(), true),
            clipboard: HotkeySlot::from_parsed(HOTKEY_ID_CLIPBOARD, clip_parsed, true),
            suspended: false,
        };

        if !mgr.toggle.try_register(hwnd) {
            return Err(ZephError::HotkeyConflict {
                shortcut: toggle_parsed.label,
            });
        }
        // 独立剪贴板热键尽力注册；若被系统或其他工具占用则降级，不阻断主程序启动
        let _ = mgr.clipboard.try_register(hwnd);
        Ok(mgr)
    }

    /// 创建一个尚未激活的占位句柄（当初始热键已被占用时，仍允许程序通过托盘正常运行）
    pub fn inactive(hwnd: HWND, toggle_spec: &str, clipboard_spec: &str) -> Self {
        let toggle_parsed = parse_hotkey(toggle_spec).unwrap_or_else(Self::default_toggle_parsed);
        let clip_parsed =
            parse_hotkey(clipboard_spec).unwrap_or_else(Self::default_clipboard_parsed);
        Self {
            hwnd,
            toggle: HotkeySlot::from_parsed(HOTKEY_ID_TOGGLE, toggle_parsed, false),
            clipboard: HotkeySlot::from_parsed(HOTKEY_ID_CLIPBOARD, clip_parsed, true),
            suspended: false,
        }
    }

    /// 运行期更新全局呼出热键（返回规范化热键名称；冲突时自动恢复旧热键）
    pub fn update_toggle_hotkey(&mut self, spec: &str) -> ZephResult<String> {
        let parsed = parse_hotkey(spec)
            .ok_or_else(|| ZephError::Config(format!("无效的热键组合: {spec}")))?;
        if parsed.modifiers == self.clipboard.modifiers && parsed.vk == self.clipboard.vk {
            return Err(ZephError::HotkeyConflict {
                shortcut: format!("{}（与剪贴板热键重复）", parsed.label),
            });
        }
        self.toggle.replace(self.hwnd, parsed, self.suspended)
    }

    /// 运行期更新剪贴板历史热键（返回规范化热键名称；冲突时自动恢复旧热键）
    pub fn update_clipboard_hotkey(&mut self, spec: &str) -> ZephResult<String> {
        let parsed = parse_hotkey(spec)
            .ok_or_else(|| ZephError::Config(format!("无效的热键组合: {spec}")))?;
        if parsed.modifiers == self.toggle.modifiers && parsed.vk == self.toggle.vk {
            return Err(ZephError::HotkeyConflict {
                shortcut: format!("{}（与主呼出热键重复）", parsed.label),
            });
        }
        self.clipboard.replace(self.hwnd, parsed, self.suspended)
    }

    pub fn toggle_label(&self) -> &str {
        &self.toggle.label
    }

    /// 全屏免打扰进入或按键录制时临时注销全部热键，保证绝不吞键或误触
    pub fn suspend(&mut self) {
        if self.suspended {
            return;
        }
        self.suspended = true;
        self.toggle.unregister(self.hwnd);
        self.clipboard.unregister(self.hwnd);
    }

    /// 退出全屏或结束按键录制后自动恢复热键注册
    pub fn resume(&mut self) -> ZephResult<()> {
        if !self.suspended && self.toggle.registered {
            return Ok(());
        }
        self.suspended = false;
        if self.toggle.enabled && !self.toggle.try_register(self.hwnd) {
            return Err(ZephError::HotkeyConflict {
                shortcut: self.toggle.label.clone(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_format_hotkey_should_roundtrip_common_shortcuts() {
        let p1 = parse_hotkey("alt + space").unwrap();
        assert_eq!(p1.label, "Alt+Space");
        assert_eq!(p1.vk, VK_SPACE.0 as u32);
        assert_eq!(p1.modifiers, MOD_ALT | MOD_NOREPEAT);

        let p2 = parse_hotkey("Ctrl+Shift+v").unwrap();
        assert_eq!(p2.label, "Ctrl+Shift+V");
        assert_eq!(p2.vk, VK_V.0 as u32);
        assert_eq!(p2.modifiers, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT);

        let p3 = parse_hotkey("F9").unwrap();
        assert_eq!(p3.label, "F9");

        // 无修饰键的普通字母或仅 Shift+字母必须拒绝，避免影响正常打字
        assert!(parse_hotkey("K").is_none());
        assert!(parse_hotkey("Shift+K").is_none());
        assert!(format_hotkey_from_vk(false, false, false, false, b'A' as u16).is_none());
        assert!(format_hotkey_from_vk(false, false, true, false, b'A' as u16).is_none());
        assert_eq!(
            format_hotkey_from_vk(true, true, false, false, b'K' as u16).as_deref(),
            Some("Ctrl+Alt+K")
        );
        assert!(is_modifier_vk(VK_CONTROL.0));
        assert!(is_modifier_vk(VK_MENU.0));
        assert!(!is_modifier_vk(VK_SPACE.0));
    }
}
