//! 普通权限命名管道客户端（连接 `\\.\pipe\ZephIndexSvc` 实现第 1 级全盘秒搜）
//!
//! 实现流程：
//! 1. 通过 `WaitNamedPipeW(..., 80)` 快速探活（服务未安装时 < 0.1ms 立刻失败，绝不拖慢搜索）；
//! 2. 普通权限主程序经只读 `ZIPC` 协议发送 `PING` 与 `QUERY`，零提权获取全盘 MFT/USN 命中结果。

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, OPEN_EXISTING, ReadFile, WriteFile,
};
use windows::Win32::System::Pipes::WaitNamedPipeW;
use windows::core::{PCWSTR, w};

use crate::core::files::{FileFilter, FileMatch, FileSearchBackend};
use crate::ipc::protocol::{
    HEADER_LEN, IpcRequest, IpcResponse, MAX_RESPONSE_FRAME_BYTES, OP_PING, OP_QUERY,
};

const PIPE_NAME_W: PCWSTR = w!(r"\\.\pipe\ZephIndexSvc");
const GENERIC_RW_ACCESS: u32 = 0x8000_0000 | 0x4000_0000;

/// 第 1 优先级全盘引擎：自有 `ZephIndexSvc` 只读 USN 服务客户端
#[derive(Debug, Default)]
pub struct UsnServiceBackend;

impl UsnServiceBackend {
    pub fn new() -> Self {
        Self
    }

    fn call_pipe(&self, req: &IpcRequest, op_hint: u16) -> Option<IpcResponse> {
        let frame = req.encode().ok()?;
        // SAFETY: WaitNamedPipeW 按超短 80ms 超时判断本机服务管道是否可用。
        if unsafe { !WaitNamedPipeW(PIPE_NAME_W, 80).as_bool() } {
            return None;
        }

        // SAFETY: 以读写只连模式打开本地命名管道并在 PipeHandleGuard Drop 时关闭句柄。
        let handle = unsafe {
            CreateFileW(
                PIPE_NAME_W,
                GENERIC_RW_ACCESS,
                Default::default(),
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        }
        .ok()?;
        if handle.is_invalid() {
            return None;
        }
        let guard = PipeHandleGuard(handle);

        let mut sent = 0usize;
        while sent < frame.len() {
            let mut written = 0u32;
            // SAFETY: frame 为连续有效字节切片。
            let ok =
                unsafe { WriteFile(guard.0, Some(&frame[sent..]), Some(&raw mut written), None) }
                    .is_ok();
            if !ok || written == 0 {
                return None;
            }
            sent += written as usize;
        }

        let mut hdr = [0u8; HEADER_LEN];
        if !read_exact_pipe(guard.0, &mut hdr) {
            return None;
        }
        let payload_len = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]) as usize;
        let total = HEADER_LEN.saturating_add(payload_len);
        if total > MAX_RESPONSE_FRAME_BYTES {
            return None;
        }
        let mut resp_buf = vec![0u8; total];
        resp_buf[..HEADER_LEN].copy_from_slice(&hdr);
        if payload_len > 0 && !read_exact_pipe(guard.0, &mut resp_buf[HEADER_LEN..]) {
            return None;
        }

        IpcResponse::decode(&resp_buf, op_hint).ok()
    }
}

impl FileSearchBackend for UsnServiceBackend {
    fn backend_name(&self) -> &'static str {
        "ZephIndexSvc USN 服务"
    }

    fn is_available(&self) -> bool {
        matches!(
            self.call_pipe(&IpcRequest::Ping, OP_PING),
            Some(IpcResponse::Pong { ready: true, .. })
        )
    }

    fn search(&self, query: &str, filter: FileFilter, limit: usize) -> Vec<FileMatch> {
        let filter_code = match filter {
            FileFilter::All => 0,
            FileFilter::FilesOnly => 1,
            FileFilter::DirsOnly => 2,
        };
        let req = IpcRequest::Query {
            filter: filter_code,
            limit: limit.clamp(1, 200) as u32,
            query: query.to_string(),
        };
        match self.call_pipe(&req, OP_QUERY) {
            Some(IpcResponse::QueryHits(hits)) => hits
                .into_iter()
                .map(|h| FileMatch {
                    name: h.name,
                    full_path: h.full_path,
                    is_dir: h.is_dir,
                    mtime_sec: h.mtime_sec,
                })
                .collect(),
            _ => Vec::new(),
        }
    }
}

struct PipeHandleGuard(HANDLE);

impl Drop for PipeHandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: CloseHandle 关闭管道客户端句柄。
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn read_exact_pipe(pipe: HANDLE, mut dst: &mut [u8]) -> bool {
    while !dst.is_empty() {
        let mut n = 0u32;
        // SAFETY: dst 为有效可写切片。
        let ok = unsafe { ReadFile(pipe, Some(dst), Some(&raw mut n), None) }.is_ok();
        if !ok || n == 0 {
            return false;
        }
        dst = &mut dst[n as usize..];
    }
    true
}
