//! `ZephIndexSvc` 安全命名管道服务端（仅本机、严格 ACL 与 4KB 请求上限）
//!
//! 实现流程：
//! 1. 创建命名管道 `\\.\pipe\ZephIndexSvc`，强制启用 `PIPE_REJECT_REMOTE_CLIENTS` 杜绝任何网络远程连接；
//! 2. 通过 `ConvertStringSecurityDescriptorToSecurityDescriptorW` 应用 SDDL `D:P(A;;GA;;;SY)(A;;GRGW;;;AU)`，
//!    保证 `LocalSystem` 拥有管理权，本机已认证交互用户（非匿名、非跨网）可读/发起查询请求；
//! 3. 对每个连接仅解析 `MAX_REQUEST_FRAME_BYTES (4096)` 以内的 `PING` / `QUERY` / `STATS` 指令并返回路径结果。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAGS_AND_ATTRIBUTES, FlushFileBuffers, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::core::{PCWSTR, w};

use crate::error::{ZephError, ZephResult};
use crate::ipc::protocol::{
    HEADER_LEN, IpcRequest, IpcResponse, MAX_REQUEST_FRAME_BYTES, OP_PING, OP_QUERY, OP_STATS,
};
use crate::service::usn::UsnIndex;

const SDDL_REVISION_1: u32 = 1;
const PIPE_NAME_W: PCWSTR = w!(r"\\.\pipe\ZephIndexSvc");
/// 仅允许 SYSTEM 全权 + 本机已登录认证用户读写，拒绝网络或匿名访问
const PIPE_SDDL_W: PCWSTR = w!("D:P(A;;GA;;;SY)(A;;GRGW;;;AU)");

struct SecurityDescriptorGuard(PSECURITY_DESCRIPTOR);

impl Drop for SecurityDescriptorGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            // SAFETY: 释放由 ConvertStringSecurityDescriptorToSecurityDescriptorW 分配的系统内存。
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0.0)));
            }
        }
    }
}

/// 启动命名管道服务端阻塞监听循环，直到 `stop` 被置位
pub fn serve_named_pipe(index: Arc<UsnIndex>, stop: Arc<AtomicBool>) -> ZephResult<()> {
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: 解析静态 SDDL 安全描述符字符串并由 Guard 配对 LocalFree。
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PIPE_SDDL_W,
            SDDL_REVISION_1,
            &raw mut sd,
            None,
        )
        .map_err(|e| ZephError::Init(format!("构建命名管道 ACL 失败: {e}")))?;
    }
    let _sd_guard = SecurityDescriptorGuard(sd);

    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };

    while !stop.load(Ordering::Acquire) {
        // SAFETY: 创建仅限本机访问的阻塞命名管道实例（显式 PIPE_REJECT_REMOTE_CLIENTS + 受限 DACL）。
        let pipe = unsafe {
            CreateNamedPipeW(
                PIPE_NAME_W,
                FILE_FLAGS_AND_ATTRIBUTES(PIPE_ACCESS_DUPLEX.0),
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                4,
                64 * 1024,
                MAX_REQUEST_FRAME_BYTES as u32,
                200,
                Some(&raw const sa),
            )
        };
        if pipe.is_invalid() {
            std::thread::sleep(std::time::Duration::from_millis(200));
            continue;
        }

        // SAFETY: 等待客户端接入；若在 Connect 前已有客户端排队则会返回 ERROR_PIPE_CONNECTED，同样视作已连接。
        let connected = unsafe {
            match ConnectNamedPipe(pipe, None) {
                Ok(()) => true,
                Err(err) => err.code() == ERROR_PIPE_CONNECTED.to_hresult(),
            }
        };

        if connected && !stop.load(Ordering::Acquire) {
            handle_client_connection(pipe, &index);
        }

        // SAFETY: 刷新、断开并释放本次管道实例句柄。
        unsafe {
            let _ = FlushFileBuffers(pipe);
            let _ = DisconnectNamedPipe(pipe);
            let _ = CloseHandle(pipe);
        }
    }

    Ok(())
}

fn handle_client_connection(pipe: HANDLE, index: &UsnIndex) {
    let mut req_buf = [0u8; MAX_REQUEST_FRAME_BYTES];
    let mut read_total = 0usize;

    // 先读取完整 12 字节帧头
    while read_total < HEADER_LEN {
        let mut n = 0u32;
        // SAFETY: 向栈缓冲剩余空间写入，长度不超过 MAX_REQUEST_FRAME_BYTES。
        let ok = unsafe {
            ReadFile(
                pipe,
                Some(&mut req_buf[read_total..HEADER_LEN]),
                Some(&raw mut n),
                None,
            )
        }
        .is_ok();
        if !ok || n == 0 {
            return;
        }
        read_total += n as usize;
    }

    let payload_len =
        u32::from_le_bytes([req_buf[8], req_buf[9], req_buf[10], req_buf[11]]) as usize;
    let total_len = HEADER_LEN.saturating_add(payload_len);
    if total_len > MAX_REQUEST_FRAME_BYTES {
        if let Ok(err_frame) = IpcResponse::Error("请求帧超出 4KB 上限".into()).encode() {
            write_all_pipe(pipe, &err_frame);
        }
        return;
    }

    while read_total < total_len {
        let mut n = 0u32;
        // SAFETY: read_total..total_len 严格落在 req_buf 4KB 范围内。
        let ok = unsafe {
            ReadFile(
                pipe,
                Some(&mut req_buf[read_total..total_len]),
                Some(&raw mut n),
                None,
            )
        }
        .is_ok();
        if !ok || n == 0 {
            return;
        }
        read_total += n as usize;
    }

    let resp = match IpcRequest::decode(&req_buf[..total_len]) {
        Ok(IpcRequest::Ping) => {
            let (count, _) = index.stats();
            IpcResponse::Pong {
                indexed_count: count,
                ready: index.is_ready(),
            }
        }
        Ok(IpcRequest::Stats) => {
            let (indexed_count, drive_count) = index.stats();
            IpcResponse::Stats {
                indexed_count,
                drive_count,
            }
        }
        Ok(IpcRequest::Query {
            filter,
            limit,
            query,
        }) => {
            let hits = index.search(&query, filter, (limit as usize).clamp(1, 200));
            IpcResponse::QueryHits(hits)
        }
        Err(err) => IpcResponse::Error(err.to_string()),
    };

    if let Ok(bytes) = resp.encode() {
        write_all_pipe(pipe, &bytes);
    }
    let _ = (OP_PING, OP_QUERY, OP_STATS);
}

fn write_all_pipe(pipe: HANDLE, mut data: &[u8]) {
    while !data.is_empty() {
        let mut written = 0u32;
        // SAFETY: data 为连续有效字节切片。
        let ok = unsafe { WriteFile(pipe, Some(data), Some(&raw mut written), None) }.is_ok();
        if !ok || written == 0 {
            break;
        }
        data = &data[written as usize..];
    }
}
