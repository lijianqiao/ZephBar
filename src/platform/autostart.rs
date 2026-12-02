//! 当前用户免管理员开机自启动管理（`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`）
//!
//! 实现流程：
//! 1. 读取 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 下的 `"ZephBar"` 字符串值，判断是否已开启开机自启；
//! 2. 开启时写入带引号的当前 `ZephBar.exe` 完整路径（`REG_SZ`），关闭时删除该键值，无需管理员 UAC。

use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, RegCloseKey, RegDeleteValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::{PCWSTR, w};

use crate::error::{ZephError, ZephResult};

const RUN_SUBKEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const VALUE_NAME: PCWSTR = w!("ZephBar");

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: RegCloseKey 与成功打开的 HKEY 成对关闭。
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

/// 查询当前用户是否已配置 ZephBar 开机自启动
pub fn is_autostart_enabled() -> bool {
    let mut hkey = HKEY::default();
    // SAFETY: 只读查询 HKCU\...\Run 下的 ZephBar 值是否存在。
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, None, KEY_READ, &raw mut hkey).0 != 0 {
            return false;
        }
        let _guard = RegKeyGuard(hkey);
        let mut size = 0u32;
        RegQueryValueExW(hkey, VALUE_NAME, None, None, None, Some(&raw mut size)).0 == 0 && size > 2
    }
}

/// 开启或关闭当前用户开机自启动（写入/删除 HKCU Run，不需要管理员权限）
pub fn set_autostart_enabled(enable: bool) -> ZephResult<()> {
    let mut hkey = HKEY::default();
    // SAFETY: 打开当前用户的自启动注册表项用于增删键值。
    unsafe {
        let err = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            None,
            KEY_WRITE,
            &raw mut hkey,
        );
        if err.0 != 0 {
            return Err(ZephError::Init(format!(
                "打开自启动注册表失败 (code={})",
                err.0
            )));
        }
        let _guard = RegKeyGuard(hkey);

        if enable {
            let exe = std::env::current_exe()
                .map_err(|e| ZephError::Init(format!("获取当前程序路径失败: {e}")))?;
            let cmd = format!("\"{}\"", exe.display());
            let wide: Vec<u16> = cmd.encode_utf16().chain(Some(0)).collect();
            let mut bytes = Vec::with_capacity(wide.len() * 2);
            for w in wide {
                bytes.extend_from_slice(&w.to_le_bytes());
            }
            let set_err = RegSetValueExW(hkey, VALUE_NAME, None, REG_SZ, Some(&bytes));
            if set_err.0 != 0 {
                return Err(ZephError::Init(format!(
                    "写入开机自启动失败 (code={})",
                    set_err.0
                )));
            }
        } else {
            let del_err = RegDeleteValueW(hkey, VALUE_NAME);
            if del_err.0 != 0 && del_err != ERROR_FILE_NOT_FOUND {
                return Err(ZephError::Init(format!(
                    "关闭开机自启动失败 (code={})",
                    del_err.0
                )));
            }
        }
    }
    Ok(())
}
