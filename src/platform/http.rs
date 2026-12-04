//! Windows 原生 `WinHTTP` 客户端封装（自动继承系统代理、零外部 TLS 依赖体积）
//!
//! 实现流程：
//! 1. 使用 `WinHttpOpen` + `WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY` 创建会话（自动继承系统/VPN 代理）；
//! 2. 经 `WinHttpCrackUrl` 解析 HTTP/HTTPS URL、端口与 Path+Query；
//! 3. 使用 RAII 句柄守卫严格管理 Session / Connect / Request 三个 `HINTERNET` 句柄生命周期；
//! 4. 提供 `http_request()` 文本请求与 `http_download_to_file()` 流式原子落盘下载，供在线翻译、汇率刷新与自动更新复用。

use std::fs;
use std::io::{BufWriter, Write};
use std::path::Path;

use windows::Win32::Networking::WinHttp::{
    URL_COMPONENTS, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE,
    WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

use crate::error::{ZephError, ZephResult};

struct HInternetGuard(*mut core::ffi::c_void);

impl HInternetGuard {
    fn from_raw(ptr: *mut core::ffi::c_void, err_msg: &str) -> ZephResult<Self> {
        if ptr.is_null() {
            Err(ZephError::Network(err_msg.to_string()))
        } else {
            Ok(Self(ptr))
        }
    }
}

impl Drop for HInternetGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: 每个句柄由 WinHttp* 创建且仅由唯一 HInternetGuard 关闭。
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// HTTP 响应包
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u32,
    pub body: String,
}

/// 通过系统原生 WinHTTP 发起同步 HTTP/HTTPS 请求（自动跟随系统代理，应在工作线程调用）
pub fn http_request(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    timeout_ms: i32,
) -> ZephResult<HttpResponse> {
    let url_wide: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    let mut host_buf = [0u16; 256];
    let mut path_buf = [0u16; 4096];
    let mut uc = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: PWSTR(host_buf.as_mut_ptr()),
        dwHostNameLength: host_buf.len() as u32,
        lpszUrlPath: PWSTR(path_buf.as_mut_ptr()),
        dwUrlPathLength: path_buf.len() as u32,
        ..Default::default()
    };

    // SAFETY: WinHttpCrackUrl 将拆解后的主机名与路径写入固定有效缓冲区。
    unsafe {
        WinHttpCrackUrl(&url_wide[..url_wide.len() - 1], 0, &raw mut uc)
            .map_err(|e| ZephError::Network(format!("解析 URL 失败: {e}")))?;
    }

    let is_https = uc.nScheme.0 == 2; // INTERNET_SCHEME_HTTPS == 2
    let port = uc.nPort;
    let host_len = host_buf.iter().position(|&c| c == 0).unwrap_or(0);
    let path_len = path_buf.iter().position(|&c| c == 0).unwrap_or(0);
    let host_str = String::from_utf16_lossy(&host_buf[..host_len]);
    let path_str = if path_len == 0 {
        "/".to_string()
    } else {
        String::from_utf16_lossy(&path_buf[..path_len])
    };

    let host_w = HSTRING::from(host_str.as_str());
    let path_w = HSTRING::from(path_str.as_str());
    let verb_w = HSTRING::from(method);

    // SAFETY: 三个 WinHTTP 句柄按 Session -> Connect -> Request 顺序创建，均受 HInternetGuard 托管释放。
    unsafe {
        let session = HInternetGuard::from_raw(
            WinHttpOpen(
                w!("ZephBar/1.0"),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            ),
            "WinHttpOpen 初始化失败",
        )?;
        let _ = WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms);

        let connect = HInternetGuard::from_raw(
            WinHttpConnect(session.0, &host_w, port, 0),
            "WinHttpConnect 连接失败",
        )?;

        let flags = if is_https {
            WINHTTP_FLAG_SECURE
        } else {
            Default::default()
        };
        let request = HInternetGuard::from_raw(
            WinHttpOpenRequest(
                connect.0,
                &verb_w,
                &path_w,
                PCWSTR::null(),
                PCWSTR::null(),
                core::ptr::null(),
                flags,
            ),
            "WinHttpOpenRequest 失败",
        )?;

        let mut header_text = String::new();
        for (k, v) in headers {
            header_text.push_str(k);
            header_text.push_str(": ");
            header_text.push_str(v);
            header_text.push_str("\r\n");
        }
        let header_w: Vec<u16> = header_text.encode_utf16().collect();
        let hdr_opt = (!header_w.is_empty()).then_some(header_w.as_slice());

        let (body_ptr, body_len) = match body {
            Some(b) if !b.is_empty() => {
                (Some(b.as_ptr().cast::<core::ffi::c_void>()), b.len() as u32)
            }
            _ => (None, 0),
        };

        WinHttpSendRequest(request.0, hdr_opt, body_ptr, body_len, body_len, 0)
            .map_err(|e| ZephError::Network(format!("发送 HTTP 请求失败: {e}")))?;
        WinHttpReceiveResponse(request.0, core::ptr::null_mut())
            .map_err(|e| ZephError::Network(format!("接收 HTTP 响应失败: {e}")))?;

        let mut status: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        let _ = WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status).cast()),
            &raw mut status_len,
            core::ptr::null_mut(),
        );

        let mut raw_body = Vec::new();
        loop {
            let mut avail = 0u32;
            if WinHttpQueryDataAvailable(request.0, &raw mut avail).is_err() || avail == 0 {
                break;
            }
            let chunk_size = avail.min(64 * 1024);
            let mut chunk = vec![0u8; chunk_size as usize];
            let mut read = 0u32;
            if WinHttpReadData(
                request.0,
                chunk.as_mut_ptr().cast(),
                chunk_size,
                &raw mut read,
            )
            .is_err()
                || read == 0
            {
                break;
            }
            raw_body.extend_from_slice(&chunk[..read as usize]);
            if raw_body.len() >= 1024 * 1024 {
                break;
            }
        }

        Ok(HttpResponse {
            status,
            body: String::from_utf8_lossy(&raw_body).into_owned(),
        })
    }
}

/// 通过原生 WinHTTP 将二进制文件流式下载至 `.part` 临时文件后原子重命名落盘（自动跟随 302 重定向与系统代理）
pub fn http_download_to_file(
    url: &str,
    headers: &[(&str, &str)],
    dest_path: &Path,
    max_bytes: u64,
    timeout_ms: i32,
) -> ZephResult<u64> {
    let url_wide: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    let mut host_buf = [0u16; 256];
    let mut path_buf = [0u16; 4096];
    let mut uc = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: PWSTR(host_buf.as_mut_ptr()),
        dwHostNameLength: host_buf.len() as u32,
        lpszUrlPath: PWSTR(path_buf.as_mut_ptr()),
        dwUrlPathLength: path_buf.len() as u32,
        ..Default::default()
    };

    // SAFETY: WinHttpCrackUrl 将拆解后的主机名与路径写入固定有效缓冲区。
    unsafe {
        WinHttpCrackUrl(&url_wide[..url_wide.len() - 1], 0, &raw mut uc)
            .map_err(|e| ZephError::Network(format!("解析下载 URL 失败: {e}")))?;
    }

    let is_https = uc.nScheme.0 == 2; // INTERNET_SCHEME_HTTPS == 2
    if !is_https {
        return Err(ZephError::Network("拒绝通过非 HTTPS 协议下载更新包".into()));
    }
    let port = uc.nPort;
    let host_len = host_buf.iter().position(|&c| c == 0).unwrap_or(0);
    let path_len = path_buf.iter().position(|&c| c == 0).unwrap_or(0);
    let host_str = String::from_utf16_lossy(&host_buf[..host_len]);
    let path_str = if path_len == 0 {
        "/".to_string()
    } else {
        String::from_utf16_lossy(&path_buf[..path_len])
    };

    let host_w = HSTRING::from(host_str.as_str());
    let path_w = HSTRING::from(path_str.as_str());
    let verb_w = HSTRING::from("GET");

    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let part_path = dest_path.with_extension("part");
    let _ = fs::remove_file(&part_path);

    let download_result: ZephResult<u64> = (|| {
        // SAFETY: 三个 WinHTTP 句柄按 Session -> Connect -> Request 顺序创建，均受 HInternetGuard 托管释放。
        unsafe {
            let session = HInternetGuard::from_raw(
                WinHttpOpen(
                    w!("ZephBar/1.0"),
                    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    0,
                ),
                "WinHttpOpen 初始化失败",
            )?;
            let _ = WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms);

            let connect = HInternetGuard::from_raw(
                WinHttpConnect(session.0, &host_w, port, 0),
                "WinHttpConnect 连接失败",
            )?;
            let request = HInternetGuard::from_raw(
                WinHttpOpenRequest(
                    connect.0,
                    &verb_w,
                    &path_w,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    core::ptr::null(),
                    WINHTTP_FLAG_SECURE,
                ),
                "WinHttpOpenRequest 失败",
            )?;

            let mut header_text = String::new();
            for (k, v) in headers {
                header_text.push_str(k);
                header_text.push_str(": ");
                header_text.push_str(v);
                header_text.push_str("\r\n");
            }
            let header_w: Vec<u16> = header_text.encode_utf16().collect();
            let hdr_opt = (!header_w.is_empty()).then_some(header_w.as_slice());

            WinHttpSendRequest(request.0, hdr_opt, None, 0, 0, 0)
                .map_err(|e| ZephError::Network(format!("发送下载请求失败: {e}")))?;
            WinHttpReceiveResponse(request.0, core::ptr::null_mut())
                .map_err(|e| ZephError::Network(format!("接收下载响应失败: {e}")))?;

            let mut status: u32 = 0;
            let mut status_len = std::mem::size_of::<u32>() as u32;
            let _ = WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&raw mut status).cast()),
                &raw mut status_len,
                core::ptr::null_mut(),
            );
            if !(200..=299).contains(&status) {
                return Err(ZephError::Network(format!(
                    "下载服务器返回异常状态码 HTTP {status}"
                )));
            }

            let file = fs::File::create(&part_path)?;
            let mut writer = BufWriter::with_capacity(64 * 1024, file);
            let mut chunk = vec![0u8; 64 * 1024];
            let mut total_written: u64 = 0;

            loop {
                let mut avail = 0u32;
                WinHttpQueryDataAvailable(request.0, &raw mut avail)
                    .map_err(|e| ZephError::Network(format!("查询下载流失败: {e}")))?;
                if avail == 0 {
                    break;
                }
                let to_read = (avail as usize).min(chunk.len()) as u32;
                let mut read = 0u32;
                WinHttpReadData(request.0, chunk.as_mut_ptr().cast(), to_read, &raw mut read)
                    .map_err(|e| ZephError::Network(format!("读取下载流失败: {e}")))?;
                if read == 0 {
                    break;
                }
                total_written = total_written.saturating_add(read as u64);
                if total_written > max_bytes {
                    return Err(ZephError::Network(format!(
                        "更新包体积超出安全上限 ({} MB)",
                        max_bytes / (1024 * 1024)
                    )));
                }
                writer.write_all(&chunk[..read as usize])?;
            }

            writer.flush()?;
            writer.get_ref().sync_all()?;
            Ok(total_written)
        }
    })();

    match download_result {
        Ok(bytes) => {
            if dest_path.exists() {
                let _ = fs::remove_file(dest_path);
            }
            fs::rename(&part_path, dest_path)?;
            Ok(bytes)
        }
        Err(err) => {
            let _ = fs::remove_file(&part_path);
            Err(err)
        }
    }
}

/// 发起禁止自动重定向的 `HEAD` 请求并提取 HTTP 3xx `Location` 响应头（用于 GitHub `releases/latest` 零限流版本探测）
pub fn http_resolve_redirect_location(url: &str, timeout_ms: i32) -> ZephResult<Option<String>> {
    let url_wide: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    let mut host_buf = [0u16; 256];
    let mut path_buf = [0u16; 4096];
    let mut uc = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: PWSTR(host_buf.as_mut_ptr()),
        dwHostNameLength: host_buf.len() as u32,
        lpszUrlPath: PWSTR(path_buf.as_mut_ptr()),
        dwUrlPathLength: path_buf.len() as u32,
        ..Default::default()
    };

    // SAFETY: WinHttpCrackUrl 将拆解后的主机名与路径写入固定有效缓冲区。
    unsafe {
        WinHttpCrackUrl(&url_wide[..url_wide.len() - 1], 0, &raw mut uc)
            .map_err(|e| ZephError::Network(format!("解析 URL 失败: {e}")))?;
    }

    if uc.nScheme.0 != 2 {
        return Err(ZephError::Network("仅支持 HTTPS 重定向探测".into()));
    }
    let port = uc.nPort;
    let host_len = host_buf.iter().position(|&c| c == 0).unwrap_or(0);
    let path_len = path_buf.iter().position(|&c| c == 0).unwrap_or(0);
    let host_str = String::from_utf16_lossy(&host_buf[..host_len]);
    let path_str = if path_len == 0 {
        "/".to_string()
    } else {
        String::from_utf16_lossy(&path_buf[..path_len])
    };

    let host_w = HSTRING::from(host_str.as_str());
    let path_w = HSTRING::from(path_str.as_str());
    let verb_w = HSTRING::from("HEAD");

    // SAFETY: 三个 WinHTTP 句柄均受 HInternetGuard 托管释放，WinHttpSetOption 传入固定 u32 策略值。
    unsafe {
        let session = HInternetGuard::from_raw(
            WinHttpOpen(
                w!("ZephBar/1.0"),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            ),
            "WinHttpOpen 初始化失败",
        )?;
        let _ = WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms);

        let connect = HInternetGuard::from_raw(
            WinHttpConnect(session.0, &host_w, port, 0),
            "WinHttpConnect 连接失败",
        )?;
        let request = HInternetGuard::from_raw(
            WinHttpOpenRequest(
                connect.0,
                &verb_w,
                &path_w,
                PCWSTR::null(),
                PCWSTR::null(),
                core::ptr::null(),
                WINHTTP_FLAG_SECURE,
            ),
            "WinHttpOpenRequest 失败",
        )?;

        let never_redirect: u32 = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        let opt_bytes = core::slice::from_raw_parts(
            (&raw const never_redirect).cast::<u8>(),
            std::mem::size_of::<u32>(),
        );
        WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(opt_bytes),
        )
        .map_err(|e| ZephError::Network(format!("设置重定向策略失败: {e}")))?;

        WinHttpSendRequest(request.0, None, None, 0, 0, 0)
            .map_err(|e| ZephError::Network(format!("发送探测请求失败: {e}")))?;
        WinHttpReceiveResponse(request.0, core::ptr::null_mut())
            .map_err(|e| ZephError::Network(format!("接收探测响应失败: {e}")))?;

        let mut status: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        let _ = WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status).cast()),
            &raw mut status_len,
            core::ptr::null_mut(),
        );
        if !(300..=399).contains(&status) {
            return Ok(None);
        }

        let mut loc_buf = [0u16; 1024];
        let mut loc_bytes = (loc_buf.len() * std::mem::size_of::<u16>()) as u32;
        if WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_LOCATION,
            PCWSTR::null(),
            Some(loc_buf.as_mut_ptr().cast()),
            &raw mut loc_bytes,
            core::ptr::null_mut(),
        )
        .is_err()
        {
            return Ok(None);
        }
        let u16_len = (loc_bytes as usize / 2).min(loc_buf.len());
        let loc = String::from_utf16_lossy(&loc_buf[..u16_len])
            .trim_end_matches('\0')
            .trim()
            .to_string();
        if loc.is_empty() {
            Ok(None)
        } else {
            Ok(Some(loc))
        }
    }
}
