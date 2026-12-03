//! Windows 应用程序索引与原生启动器（.lnk 快捷方式 + PATH + 微软商店 UWP）
//!
//! 实现流程：
//! 1. 后台线程初始化独立 COM STA 上下文后并行扫描三类应用来源：
//!    - 用户与公共开始菜单、桌面 `.lnk` 快捷方式（通过 `IShellLinkW` + `IPersistFile` 解析目标路径并过滤卸载项）；
//!    - 系统 `PATH` 目录中的 `.exe` 命令行工具；
//!    - Windows 商店与系统 UWP 应用（经 `SHGetKnownFolderItem(&FOLDERID_AppsFolder)` 枚举显示名与 `AUMID`）；
//! 2. 按名称与唯一 ID 去重后返回 `AppEntry` 列表；
//! 3. 提供统一原生启动接口：普通应用与文件走 `ShellExecuteW`（支持 `"open"` / `"runas"` / `"explorer.exe /select"`），
//!    UWP 应用走 `IApplicationActivationManager::ActivateApplication`。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use windows::Win32::System::Com::{
    CLSCTX_ALL, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IPersistFile, STGM_READ,
};
use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
use windows::Win32::UI::Shell::{
    AO_NONE, ApplicationActivationManager, FOLDERID_AppsFolder, IApplicationActivationManager,
    IEnumIDList, IShellFolder, IShellItem, IShellLinkW, KF_FLAG_DEFAULT, SHCONTF_FOLDERS,
    SHCONTF_NONFOLDERS, SHGDN_FORPARSING, SHGDN_NORMAL, SHGetKnownFolderItem, ShellExecuteW,
    ShellLink, StrRetToBufW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, Interface, PCWSTR, w};

use crate::core::fuzzy::extract_initials;
use crate::error::{ZephError, ZephResult};

/// 应用启动目标类型
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppLaunchTarget {
    /// 传统桌面可执行文件或快捷方式路径
    Path(PathBuf),
    /// 微软商店 / 系统 UWP 应用 AUMID
    UwpAumid(String),
}

/// 索引到的单个应用条目（扫描阶段即预计算小写名与拼音首字母，按键匹配时零堆分配）
#[derive(Debug, Clone)]
pub struct AppEntry {
    pub id: String,
    pub name: String,
    pub name_lower: String,
    pub initials: String,
    pub launch: AppLaunchTarget,
    pub subtitle: String,
}

impl AppEntry {
    pub fn new(id: String, name: String, subtitle: String, launch: AppLaunchTarget) -> Self {
        let name_lower = name.to_lowercase();
        let initials = extract_initials(&name);
        Self {
            id,
            name,
            name_lower,
            initials,
            launch,
            subtitle,
        }
    }
}

/// 扫描全部本机已安装应用（应在后台线程调用，内部独立初始化并释放 COM）
pub fn scan_installed_apps() -> Vec<AppEntry> {
    // SAFETY: 后台线程独立初始化 COM STA，退出函数前配对释放。
    let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
    let mut entries = Vec::new();
    let mut seen_keys = HashSet::new();

    // 1. 扫描开始菜单与桌面快捷方式（优先展示用户最常双击的应用）
    for dir in start_menu_and_desktop_dirs() {
        scan_shortcuts_dir(&dir, 0, &mut entries, &mut seen_keys);
    }

    // 2. 扫描微软商店 / 系统 UWP 应用
    if com_ok {
        scan_uwp_apps(&mut entries, &mut seen_keys);
    }

    // 3. 扫描 PATH 中的常见命令行工具（避免与开始菜单重复）
    scan_path_executables(&mut entries, &mut seen_keys);

    if com_ok {
        // SAFETY: 与上方 CoInitializeEx 成对调用。
        unsafe {
            CoUninitialize();
        }
    }

    entries
}

/// 启动应用或打开快捷方式
pub fn launch_app(target: &AppLaunchTarget, as_admin: bool) -> ZephResult<()> {
    match target {
        AppLaunchTarget::Path(path) => open_path(path, as_admin),
        AppLaunchTarget::UwpAumid(aumid) => activate_uwp_app(aumid),
    }
}

/// 使用默认程序打开文件/目录（`as_admin = true` 时走 UAC `"runas"`）
pub fn open_path(path: &Path, as_admin: bool) -> ZephResult<()> {
    let op = if as_admin { w!("runas") } else { w!("open") };
    let file = HSTRING::from(path.as_os_str());
    // SAFETY: ShellExecuteW 传入有效空结尾字符串并校验返回值 > 32。
    let hinst = unsafe {
        ShellExecuteW(
            None::<HWND>,
            op,
            &file,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (hinst.0 as usize) <= 32 {
        return Err(ZephError::Init(format!("无法打开 {}", path.display())));
    }
    Ok(())
}

/// 在资源管理器中打开并高亮定位目标文件/文件夹
pub fn reveal_in_explorer(path: &Path) -> ZephResult<()> {
    let args = HSTRING::from(format!("/select,\"{}\"", path.display()));
    // SAFETY: 启动资源管理器高亮指定文件。
    let hinst = unsafe {
        ShellExecuteW(
            None::<HWND>,
            w!("open"),
            w!("explorer.exe"),
            &args,
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (hinst.0 as usize) <= 32 {
        return Err(ZephError::Init(format!("定位失败 {}", path.display())));
    }
    Ok(())
}

fn activate_uwp_app(aumid: &str) -> ZephResult<()> {
    // SAFETY: 若当前线程尚未初始化 COM，临时初始化并在退出时释放。
    unsafe {
        let com_inited = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let res: ZephResult<()> = (|| {
            let activator: IApplicationActivationManager =
                CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)?;
            let app_id = HSTRING::from(aumid);
            let _pid = activator.ActivateApplication(&app_id, &HSTRING::new(), AO_NONE)?;
            Ok(())
        })();
        if com_inited {
            CoUninitialize();
        }
        res
    }
}

fn start_menu_and_desktop_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA") {
        dirs.push(
            PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    if let Some(prog_data) = std::env::var_os("ProgramData") {
        dirs.push(
            PathBuf::from(prog_data)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    if let Some(user_profile) = std::env::var_os("USERPROFILE") {
        dirs.push(PathBuf::from(user_profile).join("Desktop"));
    }
    if let Some(pub_dir) = std::env::var_os("PUBLIC") {
        dirs.push(PathBuf::from(pub_dir).join("Desktop"));
    }
    dirs
}

fn scan_shortcuts_dir(
    dir: &Path,
    depth: usize,
    out: &mut Vec<AppEntry>,
    seen: &mut HashSet<String>,
) {
    if depth > 4 || !dir.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            scan_shortcuts_dir(&path, depth + 1, out, seen);
            continue;
        }
        if !ft.is_file() {
            continue;
        }

        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if ext != "lnk" && ext != "exe" && ext != "appref-ms" {
            continue;
        }

        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if is_noise_shortcut(stem) {
            continue;
        }

        let resolved = if ext == "lnk" {
            resolve_lnk_target(&path).unwrap_or_else(|| path.clone())
        } else {
            path.clone()
        };

        let key = format!("app:{}", stem.to_lowercase());
        if !seen.insert(key.clone()) {
            continue;
        }

        out.push(AppEntry::new(
            key,
            stem.to_string(),
            resolved.display().to_string(),
            AppLaunchTarget::Path(path),
        ));
    }
}

fn resolve_lnk_target(lnk_path: &Path) -> Option<PathBuf> {
    // SAFETY: 在已初始化 STA 的线程上通过 ShellLink COM 接口读取 .lnk 目标路径。
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_ALL).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        let wide_path = HSTRING::from(lnk_path.as_os_str());
        persist.Load(&wide_path, STGM_READ).ok()?;

        let mut buf = [0u16; 512];
        let mut fd = WIN32_FIND_DATAW::default();
        if link.GetPath(&mut buf, &raw mut fd, 0).is_ok() {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            if end > 0 {
                let target = String::from_utf16_lossy(&buf[..end]);
                return Some(PathBuf::from(target));
            }
        }
        None
    }
}

fn scan_uwp_apps(out: &mut Vec<AppEntry>, seen: &mut HashSet<String>) {
    // SAFETY: 遍历系统虚拟文件夹 FOLDERID_AppsFolder，严格释放每个返回的 PIDL。
    unsafe {
        let Ok(apps_item): Result<IShellItem, _> =
            SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)
        else {
            return;
        };
        let Ok(folder): Result<IShellFolder, _> = apps_item.BindToHandler(None, &IShellFolder::IID)
        else {
            return;
        };

        let mut enum_list: Option<IEnumIDList> = None;
        let flags = (SHCONTF_NONFOLDERS.0 | SHCONTF_FOLDERS.0) as u32;
        if folder
            .EnumObjects(HWND::default(), flags, &raw mut enum_list)
            .is_err()
        {
            return;
        }
        let Some(enum_list) = enum_list else {
            return;
        };

        let mut pidls: [*mut ITEMIDLIST; 1] = [core::ptr::null_mut()];
        let mut fetched = 0u32;
        while enum_list.Next(&mut pidls, Some(&raw mut fetched)).is_ok() && fetched == 1 {
            let pidl = pidls[0];
            if !pidl.is_null() {
                if let (Some(name), Some(aumid)) = (
                    pidl_display_name(&folder, pidl, SHGDN_NORMAL),
                    pidl_display_name(&folder, pidl, SHGDN_FORPARSING),
                ) && !name.is_empty()
                    && !aumid.is_empty()
                    && !is_noise_shortcut(&name)
                {
                    let key = format!("uwp:{}", name.to_lowercase());
                    if seen.insert(key.clone()) {
                        out.push(AppEntry::new(
                            key,
                            name,
                            format!("Windows 应用 · {aumid}"),
                            AppLaunchTarget::UwpAumid(aumid),
                        ));
                    }
                }
                CoTaskMemFree(Some(pidl.cast()));
            }
            pidls[0] = core::ptr::null_mut();
            fetched = 0;
        }
    }
}

unsafe fn pidl_display_name(
    folder: &IShellFolder,
    pidl: *const ITEMIDLIST,
    flags: windows::Win32::UI::Shell::SHGDNF,
) -> Option<String> {
    let mut strret = STRRET::default();
    // SAFETY: 调用方已保证 folder 与刚由 EnumObjects.Next 产出的非空 pidl 有效，StrRetToBufW 写入栈上 512 宽字符数组并自动释放 STRRET 内部缓冲。
    unsafe {
        folder.GetDisplayNameOf(pidl, flags, &raw mut strret).ok()?;
        let mut buf = [0u16; 512];
        StrRetToBufW(&raw mut strret, Some(pidl), &mut buf).ok()?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

fn scan_path_executables(out: &mut Vec<AppEntry>, seen: &mut HashSet<String>) {
    let Some(path_var) = std::env::var_os("PATH") else {
        return;
    };
    for dir in std::env::split_paths(&path_var) {
        // 跳过 Windows\WinSxS 等底层噪音目录，只扫常规可执行目录
        let dir_str = dir.to_string_lossy().to_lowercase();
        if dir_str.contains("\\winsxs") || !dir.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.eq_ignore_ascii_case("exe"))
                != Some(true)
            {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if is_noise_shortcut(stem) {
                continue;
            }
            let key = format!("app:{}", stem.to_lowercase());
            if !seen.insert(key.clone()) {
                continue;
            }
            out.push(AppEntry::new(
                key,
                stem.to_string(),
                path.display().to_string(),
                AppLaunchTarget::Path(path),
            ));
        }
    }
}

fn is_noise_shortcut(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.contains("uninstall")
        || lower.contains("卸载")
        || lower.contains("帮助")
        || lower.contains("readme")
}
