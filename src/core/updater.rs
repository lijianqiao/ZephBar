//! ZephBar 原生自动更新与安全校验引擎（GitHub Releases + WinHTTP 流式下载 + SHA-256 强校验）
//!
//! 实现流程：
//! 1. 请求 GitHub Releases Latest API，通过 SemVer 三段式版本号对比当前 `CARGO_PKG_VERSION`；
//! 2. 根据运行模式（安装版 vs 便携版 `portable`）自动匹配对应的 `setup.exe` 或 `portable.zip` 资产，
//!    并同步提取同版本的 `SHA256SUMS.txt` 下载链接（强制仅允许 HTTPS）；
//! 3. 下载阶段采用原生 `WinHTTP` 流式写入 `.part` 后原子重命名，并通过纯 Rust `SHA-256` 逐字节校验完整性，
//!    若校验不通过立即删除污染文件并阻断安装；
//! 4. 校验通过后由用户点击一键升级：安装版启动 Inno Setup 安装程序并退出当前进程，
//!    便携版拉起无黑框更新脚本待当前进程退出后原子替换 `ZephBar.exe` 并重启。

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use crate::core::clipboard_mgr::sha256_hex;
use crate::error::{ZephError, ZephResult};
use crate::platform::http::{http_download_to_file, http_request, http_resolve_redirect_location};

/// 编译期当前应用版本号
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// GitHub 最新 Release 元数据 API 地址
pub const GITHUB_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/lijianqiao/ZephBar/releases/latest";

/// GitHub Releases 网页兜底与零限流 302 探测地址（不消耗 `api.github.com` 60 次/小时匿名配额）
pub const GITHUB_RELEASES_PAGE_URL: &str = "https://github.com/lijianqiao/ZephBar/releases/latest";
const GITHUB_RELEASES_DOWNLOAD_BASE: &str =
    "https://github.com/lijianqiao/ZephBar/releases/download";

/// 更新包最大安全体积上限（64 MB，当前 ZephBar 实际包体约 2~4 MB）
const MAX_UPDATE_PACKAGE_BYTES: u64 = 64 * 1024 * 1024;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 远端 Release 摘要信息
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    /// 规范化版本号（去除前导 `v`，如 `"0.3.0"`）
    pub version: String,
    /// 原始 Git Tag（如 `"v0.3.0"`）
    pub tag_name: String,
    /// Release 网页链接
    pub html_url: String,
    /// 匹配到的安装包/便携包文件名
    pub asset_name: String,
    /// 匹配到的安装包/便携包 HTTPS 下载地址
    pub asset_download_url: String,
    /// 同版本 `SHA256SUMS.txt` 校验文件 HTTPS 地址
    pub sha256sums_url: Option<String>,
    /// 该资产是否为便携版 ZIP（`false` 表示 Inno Setup `.exe` 安装包）
    pub is_portable_asset: bool,
}

/// 版本检查结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpToDate { current: String },
    Available(ReleaseInfo),
}

/// 配置中心展示的更新状态机
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateUiState {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Downloading {
        version: String,
    },
    Available {
        info: ReleaseInfo,
    },
    Ready {
        info: ReleaseInfo,
        package_path: PathBuf,
    },
    Failed(String),
}

/// 解析三段式 SemVer（允许前导 `v`/`V` 及 `-prerelease`/`+build` 后缀）
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

/// 判断 `latest` 是否严格高于 `current`
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    }
}

/// 解析 GitHub `/releases/latest` JSON 响应，并按运行模式挑选目标更新资产与校验和地址
pub fn parse_github_release_json(json_text: &str, is_portable: bool) -> ZephResult<ReleaseInfo> {
    let root: Value = serde_json::from_str(json_text)
        .map_err(|e| ZephError::Network(format!("解析版本元数据 JSON 失败: {e}")))?;

    let tag_name = root
        .get("tag_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ZephError::Network("远端 Release 缺少 tag_name 字段".into()))?
        .to_string();

    if parse_semver(&tag_name).is_none() {
        return Err(ZephError::Network(format!("无法识别的版本号: {tag_name}")));
    }
    let version = tag_name.trim_start_matches(['v', 'V']).to_string();

    let html_url = root
        .get("html_url")
        .and_then(Value::as_str)
        .filter(|u| u.starts_with("https://"))
        .unwrap_or(GITHUB_RELEASES_PAGE_URL)
        .to_string();

    let assets = root
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| ZephError::Network("远端 Release 缺少 assets 列表".into()))?;

    let mut setup_asset: Option<(String, String)> = None;
    let mut portable_asset: Option<(String, String)> = None;
    let mut sha256sums_url: Option<String> = None;

    for item in assets {
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(url) = item.get("browser_download_url").and_then(Value::as_str) else {
            continue;
        };
        if !url.starts_with("https://") {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if lower == "sha256sums.txt" {
            sha256sums_url = Some(url.to_string());
        } else if lower.ends_with(".exe") && lower.contains("setup") {
            setup_asset = Some((name.to_string(), url.to_string()));
        } else if lower.ends_with(".zip") && lower.contains("portable") {
            portable_asset = Some((name.to_string(), url.to_string()));
        }
    }

    let (asset_name, asset_download_url, is_portable_asset) = if is_portable {
        if let Some((n, u)) = portable_asset {
            (n, u, true)
        } else if let Some((n, u)) = setup_asset {
            (n, u, false)
        } else {
            return Err(ZephError::Network(
                "该版本暂未找到可用的 Windows 更新包".into(),
            ));
        }
    } else if let Some((n, u)) = setup_asset {
        (n, u, false)
    } else if let Some((n, u)) = portable_asset {
        (n, u, true)
    } else {
        return Err(ZephError::Network(
            "该版本暂未找到可用的 Windows 更新包".into(),
        ));
    };

    Ok(ReleaseInfo {
        version,
        tag_name,
        html_url,
        asset_name,
        asset_download_url,
        sha256sums_url,
        is_portable_asset,
    })
}

/// 从 `SHA256SUMS.txt` 文本中提取指定资产对应的 64 位小写 SHA-256 十六进制摘要
pub fn parse_sha256sums_for_asset(sums_text: &str, asset_name: &str) -> Option<String> {
    let target_lower = asset_name.trim().to_ascii_lowercase();
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let rest = parts.next()?;
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let file_entry = rest.trim_start_matches('*');
        let base_name = file_entry
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(file_entry)
            .to_ascii_lowercase();
        if base_name == target_lower {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// 逐字节计算本地文件 SHA-256 并与期望摘要比对；不匹配时立即删除文件防篡改
pub fn verify_file_sha256(path: &Path, expected_hex: &str) -> ZephResult<()> {
    let bytes = fs::read(path)?;
    let actual = sha256_hex(&bytes);
    if actual.eq_ignore_ascii_case(expected_hex.trim()) {
        Ok(())
    } else {
        let _ = fs::remove_file(path);
        Err(ZephError::Network(
            "更新包 SHA-256 校验失败，已拦截并清除文件".into(),
        ))
    }
}

/// 从 `https://github.com/lijianqiao/ZephBar/releases/tag/vX.Y.Z` 重定向地址推导确定性 Release 资产信息
pub fn release_info_from_latest_redirect(location: &str, is_portable: bool) -> Option<ReleaseInfo> {
    let trimmed = location.trim();
    if !trimmed.starts_with("https://github.com/lijianqiao/ZephBar/releases/tag/") {
        return None;
    }
    let clean = trimmed.split(['?', '#']).next()?;
    let tag_name = clean.rsplit('/').next()?.trim();
    parse_semver(tag_name)?;
    let version = tag_name.trim_start_matches(['v', 'V']).to_string();
    let asset_name = if is_portable {
        format!("ZephBar-v{version}-windows-x64-portable.zip")
    } else {
        format!("ZephBar-v{version}-windows-x64-setup.exe")
    };
    let asset_download_url = format!("{GITHUB_RELEASES_DOWNLOAD_BASE}/{tag_name}/{asset_name}");
    let sha256sums_url = Some(format!(
        "{GITHUB_RELEASES_DOWNLOAD_BASE}/{tag_name}/SHA256SUMS.txt"
    ));

    Some(ReleaseInfo {
        version,
        tag_name: tag_name.to_string(),
        html_url: clean.to_string(),
        asset_name,
        asset_download_url,
        sha256sums_url,
        is_portable_asset: is_portable,
    })
}

/// 检查 GitHub Releases 最新版本（优先走 `releases/latest` 302 零限流探测，失败时兜底 REST API）
pub fn check_latest_release(is_portable: bool) -> ZephResult<UpdateCheckOutcome> {
    // 1. 优先走网页 302 重定向探测：完全不受 `api.github.com` 共享 IP 每小时 60 次匿名限流影响
    if let Ok(Some(location)) = http_resolve_redirect_location(GITHUB_RELEASES_PAGE_URL, 8000)
        && let Some(info) = release_info_from_latest_redirect(&location, is_portable)
    {
        return if is_newer_version(CURRENT_VERSION, &info.version) {
            Ok(UpdateCheckOutcome::Available(info))
        } else {
            Ok(UpdateCheckOutcome::UpToDate {
                current: CURRENT_VERSION.to_string(),
            })
        };
    }

    // 2. 若代理改写 HEAD 重定向，自动回退至 GitHub REST API
    let resp = http_request(
        "GET",
        GITHUB_LATEST_RELEASE_URL,
        &[
            ("Accept", "application/vnd.github+json"),
            ("User-Agent", "ZephBar-Updater/1.0"),
        ],
        None,
        8000,
    )?;

    if resp.status == 403 {
        return Err(ZephError::Network(
            "GitHub API 请求频率受限，请稍后再试".into(),
        ));
    }
    if resp.status == 404 {
        return Ok(UpdateCheckOutcome::UpToDate {
            current: CURRENT_VERSION.to_string(),
        });
    }
    if !(200..=299).contains(&resp.status) {
        return Err(ZephError::Network(format!(
            "检查更新失败（HTTP {}）",
            resp.status
        )));
    }

    let info = parse_github_release_json(&resp.body, is_portable)?;
    if is_newer_version(CURRENT_VERSION, &info.version) {
        Ok(UpdateCheckOutcome::Available(info))
    } else {
        Ok(UpdateCheckOutcome::UpToDate {
            current: CURRENT_VERSION.to_string(),
        })
    }
}

/// 下载并强制校验更新包完整性，返回本地已校验更新包路径（若本地缓存已存在且哈希一致则秒级复用）
pub fn download_and_verify_release(info: &ReleaseInfo, updates_dir: &Path) -> ZephResult<PathBuf> {
    let sums_url = info.sha256sums_url.as_deref().ok_or_else(|| {
        ZephError::Network("该版本缺少 SHA256SUMS.txt 校验清单，请手动前往发布页下载".into())
    })?;

    if !is_safe_single_filename(&info.asset_name) {
        return Err(ZephError::Network("更新包文件名非法，已拦截下载".into()));
    }

    let sums_resp = http_request(
        "GET",
        sums_url,
        &[("User-Agent", "ZephBar-Updater/1.0")],
        None,
        10_000,
    )?;
    if !(200..=299).contains(&sums_resp.status) {
        return Err(ZephError::Network(format!(
            "获取 SHA256SUMS.txt 失败（HTTP {}）",
            sums_resp.status
        )));
    }

    let expected_hash =
        parse_sha256sums_for_asset(&sums_resp.body, &info.asset_name).ok_or_else(|| {
            ZephError::Network(format!(
                "SHA256SUMS.txt 中未找到 {} 的校验摘要，已取消自动安装",
                info.asset_name
            ))
        })?;

    fs::create_dir_all(updates_dir)?;
    let dest_path = updates_dir.join(&info.asset_name);

    // 若上次已下载完成且哈希吻合，直接复用缓存免重复下载
    if dest_path.is_file() && verify_file_sha256(&dest_path, &expected_hash).is_ok() {
        return Ok(dest_path);
    }

    let _ = http_download_to_file(
        &info.asset_download_url,
        &[("User-Agent", "ZephBar-Updater/1.0")],
        &dest_path,
        MAX_UPDATE_PACKAGE_BYTES,
        60_000,
    )?;

    verify_file_sha256(&dest_path, &expected_hash)?;
    Ok(dest_path)
}

/// 启动已校验更新包：安装版直接运行 Inno Setup 安装程序；便携版通过后台脚本原子替换可执行文件并重启
pub fn launch_update_installer(package_path: &Path, is_portable_asset: bool) -> ZephResult<()> {
    if !package_path.is_file() {
        return Err(ZephError::Network(
            "本地更新包不存在，请重新检查更新".into(),
        ));
    }

    if !is_portable_asset {
        Command::new(package_path)
            .args(["/CLOSEAPPLICATIONS", "/FORCECLOSEAPPLICATIONS"])
            .spawn()
            .map_err(|e| ZephError::Network(format!("启动安装程序失败: {e}")))?;
        return Ok(());
    }

    let current_exe = std::env::current_exe()
        .map_err(|e| ZephError::Network(format!("获取当前程序路径失败: {e}")))?;
    let exe_dir = current_exe
        .parent()
        .ok_or_else(|| ZephError::Network("无法解析当前程序目录".into()))?;
    let pid = std::process::id();

    let script_path = std::env::temp_dir().join(format!("zephbar_portable_update_{pid}.ps1"));
    let zip_escaped = escape_ps_single_quoted(&package_path.display().to_string());
    let dir_escaped = escape_ps_single_quoted(&exe_dir.display().to_string());
    let exe_escaped = escape_ps_single_quoted(&current_exe.display().to_string());
    let script_body = format!(
        concat!(
            "$ErrorActionPreference = 'Stop'\r\n",
            "try {{ Wait-Process -Id {pid} -Timeout 15 -ErrorAction SilentlyContinue }} catch {{}}\r\n",
            "Start-Sleep -Milliseconds 350\r\n",
            "$stage = Join-Path $env:TEMP 'zephbar_stage_{pid}'\r\n",
            "if (Test-Path $stage) {{ Remove-Item -Recurse -Force $stage }}\r\n",
            "Expand-Archive -Path '{zip_escaped}' -DestinationPath $stage -Force\r\n",
            "$newExe = Get-ChildItem -Path $stage -Filter 'ZephBar.exe' -Recurse | Select-Object -First 1\r\n",
            "if ($null -ne $newExe) {{\r\n",
            "  Copy-Item -Path $newExe.FullName -Destination '{exe_escaped}' -Force\r\n",
            "}}\r\n",
            "Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue\r\n",
            "Start-Process -FilePath '{exe_escaped}' -WorkingDirectory '{dir_escaped}'\r\n",
            "Remove-Item -Path $MyInvocation.MyCommand.Path -Force -ErrorAction SilentlyContinue\r\n",
        ),
        pid = pid,
        zip_escaped = zip_escaped,
        exe_escaped = exe_escaped,
        dir_escaped = dir_escaped,
    );
    fs::write(&script_path, script_body)?;

    Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-WindowStyle",
            "Hidden",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&script_path)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| ZephError::Network(format!("启动便携版更新脚本失败: {e}")))?;

    Ok(())
}

fn is_safe_single_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.contains(':')
}

fn escape_ps_single_quoted(raw: &str) -> String {
    raw.replace('\'', "''")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_and_comparison_should_handle_prefixes_and_suffixes() {
        assert_eq!(parse_semver("0.2.0"), Some((0, 2, 0)));
        assert_eq!(parse_semver("v0.3.0"), Some((0, 3, 0)));
        assert_eq!(parse_semver("V1.10.2-beta.1+build"), Some((1, 10, 2)));
        assert_eq!(parse_semver("invalid"), None);

        assert!(is_newer_version("0.2.0", "v0.3.0"));
        assert!(is_newer_version("0.2.0", "0.2.1"));
        assert!(is_newer_version("0.9.9", "1.0.0"));
        assert!(!is_newer_version("0.2.0", "v0.2.0"));
        assert!(!is_newer_version("0.3.0", "v0.2.9"));
    }

    #[test]
    fn parse_github_release_json_should_select_asset_by_install_mode() {
        let sample = r#"{
            "tag_name": "v0.3.0",
            "html_url": "https://github.com/lijianqiao/ZephBar/releases/tag/v0.3.0",
            "assets": [
                {
                    "name": "ZephBar-v0.3.0-windows-x64-setup.exe",
                    "browser_download_url": "https://github.com/lijianqiao/ZephBar/releases/download/v0.3.0/ZephBar-v0.3.0-windows-x64-setup.exe"
                },
                {
                    "name": "ZephBar-v0.3.0-windows-x64-portable.zip",
                    "browser_download_url": "https://github.com/lijianqiao/ZephBar/releases/download/v0.3.0/ZephBar-v0.3.0-windows-x64-portable.zip"
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.com/lijianqiao/ZephBar/releases/download/v0.3.0/SHA256SUMS.txt"
                }
            ]
        }"#;

        let setup = parse_github_release_json(sample, false).unwrap();
        assert_eq!(setup.version, "0.3.0");
        assert!(!setup.is_portable_asset);
        assert_eq!(setup.asset_name, "ZephBar-v0.3.0-windows-x64-setup.exe");
        assert!(setup.sha256sums_url.is_some());

        let portable = parse_github_release_json(sample, true).unwrap();
        assert!(portable.is_portable_asset);
        assert_eq!(
            portable.asset_name,
            "ZephBar-v0.3.0-windows-x64-portable.zip"
        );
    }

    #[test]
    fn sha256sums_parser_and_tamper_rejection_should_work() {
        let dir = std::env::temp_dir().join(format!("zephbar_upd_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let pkg = dir.join("ZephBar-v0.3.0-windows-x64-setup.exe");
        fs::write(&pkg, b"zephbar-release-payload").unwrap();
        let good_hash = sha256_hex(b"zephbar-release-payload");

        let sums = format!(
            "0000000000000000000000000000000000000000000000000000000000000000  other.zip\n{good_hash}  *dist/ZephBar-v0.3.0-windows-x64-setup.exe\n"
        );
        let parsed =
            parse_sha256sums_for_asset(&sums, "ZephBar-v0.3.0-windows-x64-setup.exe").unwrap();
        assert_eq!(parsed, good_hash);
        assert!(verify_file_sha256(&pkg, &parsed).is_ok());

        // 篡改后校验必须失败并删除污染文件
        let bad_hash = "f".repeat(64);
        assert!(verify_file_sha256(&pkg, &bad_hash).is_err());
        assert!(!pkg.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn redirect_location_parser_should_build_deterministic_release_info() {
        let loc = "https://github.com/lijianqiao/ZephBar/releases/tag/v0.2.3";
        let setup = release_info_from_latest_redirect(loc, false).unwrap();
        assert_eq!(setup.version, "0.2.3");
        assert_eq!(setup.tag_name, "v0.2.3");
        assert_eq!(setup.asset_name, "ZephBar-v0.2.3-windows-x64-setup.exe");
        assert_eq!(
            setup.asset_download_url,
            "https://github.com/lijianqiao/ZephBar/releases/download/v0.2.3/ZephBar-v0.2.3-windows-x64-setup.exe"
        );
        assert_eq!(
            setup.sha256sums_url.as_deref(),
            Some("https://github.com/lijianqiao/ZephBar/releases/download/v0.2.3/SHA256SUMS.txt")
        );

        let portable = release_info_from_latest_redirect(loc, true).unwrap();
        assert!(portable.is_portable_asset);
        assert_eq!(
            portable.asset_name,
            "ZephBar-v0.2.3-windows-x64-portable.zip"
        );
        assert!(
            release_info_from_latest_redirect("https://evil.example/tag/v9.9.9", false).is_none()
        );
    }
}
