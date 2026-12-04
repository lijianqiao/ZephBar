//! Windows 原生系统控制、活动窗口枚举激活、TCP/UDP 端口查杀与系统随机源
//!
//! 实现流程：
//! 1. 系统快捷操作：直调 `LockWorkStation`、`SetSuspendState`、`SHEmptyRecycleBinW`、`SendInput(VK_VOLUME_MUTE)`
//!    及隐藏 `shutdown.exe`，零外部依赖且带安全防误触边界；
//! 2. 窗口快速切换（`/w`）：调用 `EnumWindows` 过滤可见顶层窗口并排除 `WS_EX_TOOLWINDOW` 与 Win11 `DWMWA_CLOAKED` 后台壳，
//!    选中后自动还原最小化窗口并前置聚焦；
//! 3. 端口占用查杀（`/port`）：调用 `GetExtendedTcpTable` 与 `GetExtendedUdpTable` 毫秒级反查占用端口的 PID 与进程名，
//!    `terminate_process_by_pid` 严格拒绝系统关键 PID (`<= 4`) 与本进程 PID；
//! 4. 封装 `BCryptGenRandom` 提供加密级随机字节与 `GetTimeZoneInformation` 提供本地时区偏移。

use std::os::windows::process::CommandExt;
use std::process::Command;

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::Globalization::WideCharToMultiByte;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, GetIpAddrTable, MIB_IPADDRTABLE,
    MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID, MIB_UDPROW_OWNER_PID, MIB_UDPTABLE_OWNER_PID,
    TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID,
};
use windows::Win32::Networking::WinSock::AF_INET;
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::Power::SetSuspendState;
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, TerminateProcess,
};
use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
    VK_VOLUME_MUTE,
};
use windows::Win32::UI::Shell::{
    SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHEmptyRecycleBinW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetWindowLongW, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, MB_ICONASTERISK, SW_RESTORE,
    SetForegroundWindow, ShowWindow, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PWSTR};

use crate::error::{ZephError, ZephResult};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 可切换的桌面可见窗口条目
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenWindowEntry {
    pub hwnd: isize,
    pub title: String,
    pub process_name: String,
}

/// 占用指定端口的进程条目
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortOwnerEntry {
    pub proto: &'static str,
    pub local_addr: String,
    pub port: u16,
    pub state: &'static str,
    pub pid: u32,
    pub process_name: String,
}

/// 锁定 Windows 工作站
pub fn lock_workstation() -> ZephResult<()> {
    // SAFETY: LockWorkStation 为标准无参数 Win32 系统调用。
    unsafe { LockWorkStation() }.map_err(|e| ZephError::Init(format!("锁屏失败: {e}")))
}

/// 进入系统睡眠状态
pub fn suspend_sleep() -> ZephResult<()> {
    // SAFETY: SetSuspendState(0, 0, 0) 请求常规睡眠且允许唤醒事件。
    let ok = unsafe { SetSuspendState(0, 0, 0) };
    if ok != 0 {
        Ok(())
    } else {
        Err(ZephError::Init("触发系统睡眠失败".to_string()))
    }
}

/// 执行系统关机或重启（调用前须经 UI 二次确认）
pub fn shutdown_or_restart(restart: bool) -> ZephResult<()> {
    let flag = if restart { "/r" } else { "/s" };
    Command::new("shutdown.exe")
        .args([flag, "/t", "0"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| ZephError::Init(format!("调用 shutdown.exe 失败: {e}")))
}

/// 静默清空 Windows 回收站（调用前须经 UI 二次确认）
pub fn empty_recycle_bin() -> ZephResult<()> {
    // SAFETY: SHEmptyRecycleBinW(None, None, flags) 清空所有盘符回收站且不弹重复系统确认框。
    let hr = unsafe {
        SHEmptyRecycleBinW(
            None,
            None,
            SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND,
        )
    };
    if hr.is_ok() {
        Ok(())
    } else {
        Err(ZephError::Init("回收站已为空或清空失败".to_string()))
    }
}

/// 切换系统静音状态（模拟多媒体静音键并唤起原生音量指示条）
pub fn toggle_system_mute() {
    let make_key = |vk: VIRTUAL_KEY, flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let inputs = [
        make_key(VK_VOLUME_MUTE, Default::default()),
        make_key(VK_VOLUME_MUTE, KEYEVENTF_KEYUP),
    ];
    // SAFETY: inputs 为栈上有效数组，长度与结构体字节大小匹配 Win32 SendInput 契约。
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// 播放轻柔系统通知提示音（供 `/timer` 灵动岛倒计时到点提醒）
pub fn play_timer_chime() {
    // SAFETY: MessageBeep 为无状态系统声音提示 API。
    unsafe {
        let _ = MessageBeep(MB_ICONASTERISK);
    }
}

/// 获取当前系统本地时区相对 UTC 的秒数偏移（例如东八区返回 `+28800`）
pub fn local_utc_offset_secs() -> i64 {
    let mut tzi = TIME_ZONE_INFORMATION::default();
    // SAFETY: GetTimeZoneInformation 写入有效局部结构体，返回值 2 表示夏令时生效。
    let state = unsafe { GetTimeZoneInformation(&raw mut tzi) };
    let bias_mins = if state == 2 {
        tzi.Bias + tzi.DaylightBias
    } else {
        tzi.Bias + tzi.StandardBias
    };
    -(bias_mins as i64) * 60
}

/// 使用系统加密随机源 `BCryptGenRandom` 填充随机字节（用于 UUID v4 与强密码）
pub fn fill_os_random(buf: &mut [u8]) -> ZephResult<()> {
    // SAFETY: buf 指向有效可写切片，使用系统首选 CSPRNG 无需手工打开算法句柄。
    let status = unsafe { BCryptGenRandom(None, buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if status.is_ok() {
        Ok(())
    } else {
        Err(ZephError::Init("获取系统安全随机数失败".to_string()))
    }
}

/// 将单个汉字转换为 GB2312 / CP936 双字节码位（仅返回一级常用汉字区 `0xB0A1..=0xD7F9`）
#[inline]
pub fn char_to_gb2312_level1_code(ch: char) -> Option<u16> {
    let cp = ch as u32;
    if !(0x4E00..=0x9FFF).contains(&cp) {
        return None;
    }
    let wide = [cp as u16];
    let mut out = [0u8; 4];
    // SAFETY: wide 为栈上 1 个 BMP UTF-16 码元，out 为有效 4 字节可写缓冲区，CP936 为系统内置简体中文代码页。
    let n = unsafe { WideCharToMultiByte(936, 0, &wide, Some(&mut out), None, None) };
    if n == 2 {
        let code = u16::from_be_bytes([out[0], out[1]]);
        if (0xB0A1..=0xD7F9).contains(&code) {
            return Some(code);
        }
    }
    None
}

/// 枚举本机全部非回环 IPv4 地址（零外部网络请求，毫秒级返回）
pub fn query_local_ipv4_addresses() -> Vec<String> {
    let mut size: u32 = 0;
    // SAFETY: 首次调用探测 GetIpAddrTable 所需缓冲区大小。
    unsafe {
        let _ = GetIpAddrTable(None, &raw mut size, false);
    }
    if size == 0 || size > 4 * 1024 * 1024 {
        return Vec::new();
    }
    let mut buf = vec![0u8; size as usize];
    // SAFETY: buf 长度 >= size 且按指针读取 MIB_IPADDRTABLE 头部及紧随其后的连续表项。
    unsafe {
        let table_ptr = buf.as_mut_ptr().cast::<MIB_IPADDRTABLE>();
        if GetIpAddrTable(Some(table_ptr), &raw mut size, false) != 0 {
            return Vec::new();
        }
        let count = (*table_ptr).dwNumEntries as usize;
        let max_fit = (buf.len().saturating_sub(std::mem::size_of::<u32>()))
            / std::mem::size_of::<windows::Win32::NetworkManagement::IpHelper::MIB_IPADDRROW_XP>();
        let entries = core::slice::from_raw_parts((*table_ptr).table.as_ptr(), count.min(max_fit));
        let mut ips = Vec::new();
        for row in entries {
            let octets = row.dwAddr.to_ne_bytes();
            let ip = format!("{}.{}.{}.{}", octets[0], octets[1], octets[2], octets[3]);
            if octets[0] != 127 && octets != [0, 0, 0, 0] && !ips.contains(&ip) {
                ips.push(ip);
            }
        }
        ips
    }
}

/// 枚举当前桌面所有可切换的顶层可见窗口（过滤工具窗、无标题窗与 UWP 挂起窗）
pub fn enumerate_switchable_windows(exclude_hwnd: HWND) -> Vec<OpenWindowEntry> {
    struct EnumCtx {
        exclude_raw: isize,
        out: Vec<OpenWindowEntry>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam 在 EnumWindows 同步调用期间指向栈上有效 EnumCtx。
        let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx) };
        if hwnd.0 as isize == ctx.exclude_raw {
            return BOOL(1);
        }
        // SAFETY: 只读查询窗口可见性与扩展样式。
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
                return BOOL(1);
            }
            let mut cloaked: u32 = 0;
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&raw mut cloaked).cast(),
                std::mem::size_of::<u32>() as u32,
            )
            .is_ok()
                && cloaked != 0
            {
                return BOOL(1);
            }

            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return BOOL(1);
            }
            let mut title_buf = vec![0u16; (len as usize).min(256) + 1];
            let copied = GetWindowTextW(hwnd, &mut title_buf);
            if copied <= 0 {
                return BOOL(1);
            }
            let title = String::from_utf16_lossy(&title_buf[..copied as usize])
                .trim()
                .to_string();
            if title.is_empty() || title == "Program Manager" {
                return BOOL(1);
            }

            let mut pid: u32 = 0;
            let _ = GetWindowThreadProcessId(hwnd, Some(&raw mut pid));
            let process_name = query_process_basename(pid).unwrap_or_default();
            ctx.out.push(OpenWindowEntry {
                hwnd: hwnd.0 as isize,
                title,
                process_name,
            });
        }
        BOOL(1)
    }

    let mut ctx = EnumCtx {
        exclude_raw: exclude_hwnd.0 as isize,
        out: Vec::new(),
    };
    // SAFETY: EnumWindows 同步回调 enum_proc，ctx 在整个调用栈内保持有效。
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&raw mut ctx as isize));
    }
    ctx.out
}

/// 还原最小化窗口并前置聚焦
pub fn activate_window(hwnd_raw: isize) -> ZephResult<()> {
    let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
    if hwnd.0.is_null() {
        return Err(ZephError::Init("无效的目标窗口句柄".to_string()));
    }
    // SAFETY: hwnd 来自刚枚举的桌面顶层窗口；若处于最小化则先 SW_RESTORE 再 SetForegroundWindow。
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(())
}

/// 查询指定端口号上的全部 TCP / UDP 占用进程（毫秒级返回）
pub fn find_port_owners(port: u16) -> Vec<PortOwnerEntry> {
    let mut out = Vec::new();
    collect_tcp_port_owners(port, &mut out);
    collect_udp_port_owners(port, &mut out);
    // 监听状态优先置顶，同 PID + 协议去重
    out.sort_by(|a, b| {
        (b.state == "LISTENING")
            .cmp(&(a.state == "LISTENING"))
            .then_with(|| a.pid.cmp(&b.pid))
    });
    out.dedup_by(|a, b| a.pid == b.pid && a.proto == b.proto && a.port == b.port);
    out
}

fn collect_tcp_port_owners(target_port: u16, out: &mut Vec<PortOwnerEntry>) {
    let mut size: u32 = 0;
    // SAFETY: 首次调用探测 GetExtendedTcpTable 所需字节长度。
    unsafe {
        let _ = GetExtendedTcpTable(
            None,
            &raw mut size,
            false,
            AF_INET.0 as u32,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        );
    }
    if size == 0 || size > 16 * 1024 * 1024 {
        return;
    }
    let mut buf = vec![0u8; size as usize];
    // SAFETY: buf 长度满足 size 要求，按 MIB_TCPTABLE_OWNER_PID 结构布局安全切片读取。
    unsafe {
        let status = GetExtendedTcpTable(
            Some(buf.as_mut_ptr().cast()),
            &raw mut size,
            false,
            AF_INET.0 as u32,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        );
        if status != 0 {
            return;
        }
        let table = &*(buf.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>());
        let max_fit = (buf.len().saturating_sub(std::mem::size_of::<u32>()))
            / std::mem::size_of::<MIB_TCPROW_OWNER_PID>();
        let rows = core::slice::from_raw_parts(
            table.table.as_ptr(),
            (table.dwNumEntries as usize).min(max_fit),
        );
        for row in rows {
            let local_port = u16::from_be((row.dwLocalPort & 0xFFFF) as u16);
            if local_port != target_port {
                continue;
            }
            let octets = row.dwLocalAddr.to_ne_bytes();
            let local_addr = format!("{}.{}.{}.{}", octets[0], octets[1], octets[2], octets[3]);
            let state = match row.dwState {
                2 => "LISTENING",
                5 => "ESTABLISHED",
                8 => "CLOSE_WAIT",
                11 => "TIME_WAIT",
                _ => "ACTIVE",
            };
            let process_name =
                query_process_basename(row.dwOwningPid).unwrap_or_else(|| "未知进程".to_string());
            out.push(PortOwnerEntry {
                proto: "TCP",
                local_addr,
                port: local_port,
                state,
                pid: row.dwOwningPid,
                process_name,
            });
        }
    }
}

fn collect_udp_port_owners(target_port: u16, out: &mut Vec<PortOwnerEntry>) {
    let mut size: u32 = 0;
    // SAFETY: 首次调用探测 GetExtendedUdpTable 所需字节长度。
    unsafe {
        let _ = GetExtendedUdpTable(
            None,
            &raw mut size,
            false,
            AF_INET.0 as u32,
            UDP_TABLE_OWNER_PID,
            0,
        );
    }
    if size == 0 || size > 16 * 1024 * 1024 {
        return;
    }
    let mut buf = vec![0u8; size as usize];
    // SAFETY: buf 长度满足 size 要求，按 MIB_UDPTABLE_OWNER_PID 结构布局安全切片读取。
    unsafe {
        let status = GetExtendedUdpTable(
            Some(buf.as_mut_ptr().cast()),
            &raw mut size,
            false,
            AF_INET.0 as u32,
            UDP_TABLE_OWNER_PID,
            0,
        );
        if status != 0 {
            return;
        }
        let table = &*(buf.as_ptr().cast::<MIB_UDPTABLE_OWNER_PID>());
        let max_fit = (buf.len().saturating_sub(std::mem::size_of::<u32>()))
            / std::mem::size_of::<MIB_UDPROW_OWNER_PID>();
        let rows = core::slice::from_raw_parts(
            table.table.as_ptr(),
            (table.dwNumEntries as usize).min(max_fit),
        );
        for row in rows {
            let local_port = u16::from_be((row.dwLocalPort & 0xFFFF) as u16);
            if local_port != target_port {
                continue;
            }
            let octets = row.dwLocalAddr.to_ne_bytes();
            let local_addr = format!("{}.{}.{}.{}", octets[0], octets[1], octets[2], octets[3]);
            let process_name =
                query_process_basename(row.dwOwningPid).unwrap_or_else(|| "未知进程".to_string());
            out.push(PortOwnerEntry {
                proto: "UDP",
                local_addr,
                port: local_port,
                state: "BOUND",
                pid: row.dwOwningPid,
                process_name,
            });
        }
    }
}

/// 终止指定 PID 进程（拒绝关键系统 PID <= 4 及当前 ZephBar 自身进程）
pub fn terminate_process_by_pid(pid: u32) -> ZephResult<()> {
    if pid <= 4 || pid == std::process::id() {
        return Err(ZephError::Init(
            "拒绝终止系统关键进程或自身进程".to_string(),
        ));
    }
    // SAFETY: 打开目标进程终止句柄后立刻终止并关闭句柄。
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, false, pid)
            .map_err(|_| ZephError::Init(format!("无权限结束 PID {pid}（可能需管理员权限）")))?;
        let res = TerminateProcess(handle, 1);
        let _ = CloseHandle(handle);
        res.map_err(|e| ZephError::Init(format!("结束 PID {pid} 失败: {e}")))
    }
}

fn query_process_basename(pid: u32) -> Option<String> {
    if pid == 0 {
        return Some("System Idle".to_string());
    }
    if pid == 4 {
        return Some("System".to_string());
    }
    // SAFETY: 以最低受限查询权限打开进程获取可执行文件名并立即关闭句柄。
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &raw mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        full.rsplit(['\\', '/']).next().map(str::to_string)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_random_and_port_protection_should_work() {
        let mut buf = [0u8; 16];
        fill_os_random(&mut buf).unwrap();
        assert!(buf.iter().any(|&b| b != 0));
        assert!(terminate_process_by_pid(0).is_err());
        assert!(terminate_process_by_pid(4).is_err());
        assert!(terminate_process_by_pid(std::process::id()).is_err());
    }
}
