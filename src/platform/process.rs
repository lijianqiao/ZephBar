//! 无黑框脚本子进程执行器（Job Object 超时进程树回收 + UTF-8/GBK 编码适配）
//!
//! 实现流程：
//! 1. 使用 `creation_flags(CREATE_NO_WINDOW)` 启动 `.bat`/`.ps1`/`.py` 等外部脚本，彻底杜绝黑框闪烁；
//! 2. 创建匿名 Windows Job Object 并配置 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`，将子进程句柄绑定入 Job：
//!    一旦脚本执行超时或本进程退出，关闭 Job 句柄即可由内核清理整棵子进程树，绝不留僵尸进程；
//! 3. 收集 stdout/stderr 原始字节流后，采用 `UTF-8 优先 → MultiByteToWideChar(CP_ACP) 回退 GBK` 解码，
//!    彻底解决中文 Windows 下 `.bat` / `.ps1` 输出乱码问题。

#![allow(dead_code)]

use std::io::Read;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Globalization::{CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_LIMIT_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows::core::PCWSTR;

use crate::error::{ZephError, ZephResult};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 脚本执行结果
#[derive(Debug, Clone)]
pub struct ProcessOutput {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

struct JobGuard(HANDLE);

impl JobGuard {
    fn create_kill_on_close() -> ZephResult<Self> {
        // SAFETY: 创建匿名 Job Object 并配置关闭句柄即终止全部关联进程。
        unsafe {
            let job = CreateJobObjectW(None, PCWSTR::null())?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
                BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                    LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                    ..Default::default()
                },
                ..Default::default()
            };
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw mut info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )?;
            Ok(Self(job))
        }
    }

    fn assign(&self, raw_proc_handle: *mut core::ffi::c_void) {
        // SAFETY: raw_proc_handle 为有效存活子进程句柄，绑定失败（如父进程已在受限 Job 内）时忽略仍继续监控超时。
        unsafe {
            let _ = AssignProcessToJobObject(self.0, HANDLE(raw_proc_handle));
        }
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: 关闭 Job 句柄时内核自动终止该 Job 内仍在运行的整个进程树。
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// 隐藏黑框执行命令并限定最长执行时间，自动绑定 Job Object 回收整棵子进程树
pub fn run_hidden_process(
    program: &str,
    args: &[String],
    working_dir: Option<&Path>,
    timeout_ms: u64,
) -> ZephResult<ProcessOutput> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = working_dir {
        cmd.current_dir(dir);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| ZephError::Init(format!("启动脚本进程 {program} 失败: {e}")))?;

    let job = JobGuard::create_kill_on_close().ok();
    if let Some(j) = &job {
        j.assign(child.as_raw_handle());
    }

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let out_handle = thread::spawn(move || read_pipe_bytes(stdout_pipe));
    let err_handle = thread::spawn(move || read_pipe_bytes(stderr_pipe));

    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(200));
    let mut timed_out = false;
    let mut status_opt = None;

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                status_opt = Some(status);
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    drop(job);
                    let _ = child.wait();
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break,
        }
    }

    let out_bytes = out_handle.join().unwrap_or_default();
    let err_bytes = err_handle.join().unwrap_or_default();

    Ok(ProcessOutput {
        success: !timed_out && status_opt.is_some_and(|s| s.success()),
        exit_code: status_opt.and_then(|s| s.code()),
        stdout: decode_utf8_or_ansi(&out_bytes),
        stderr: decode_utf8_or_ansi(&err_bytes),
        timed_out,
    })
}

/// 优先按 UTF-8 解析，失败时自动调用 Win32 `MultiByteToWideChar(CP_ACP)` 回退 GBK/CP936
pub fn decode_utf8_or_ansi(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.trim_start_matches('\u{feff}').to_string();
    }

    // SAFETY: MultiByteToWideChar 使用系统默认 ANSI 代码页（中文 Windows 为 CP936/GBK）转换有效切片。
    unsafe {
        let len = MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None);
        if len <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut wide = vec![0u16; len as usize];
        let written = MultiByteToWideChar(
            CP_ACP,
            MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
            bytes,
            Some(&mut wide),
        );
        if written <= 0 {
            String::from_utf8_lossy(bytes).into_owned()
        } else {
            String::from_utf16_lossy(&wide[..written as usize])
        }
    }
}

fn read_pipe_bytes<R: Read>(pipe: Option<R>) -> Vec<u8> {
    let mut buf = Vec::new();
    if let Some(mut r) = pipe {
        // 单次输出最多保留 256KB，防止失控脚本撑爆内存
        let _ = r.by_ref().take(256 * 1024).read_to_end(&mut buf);
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_utf8_or_ansi_should_handle_utf8_and_cp936_bytes() {
        let utf8 = "闪念 ZephBar".as_bytes();
        assert_eq!(decode_utf8_or_ansi(utf8), "闪念 ZephBar");

        // GBK 编码 "中文" = [0xD6, 0xD0, 0xCE, 0xC4]，非合法 UTF-8，中文 Windows 下回退 CP_ACP 应得原文或不崩溃
        let gbk = [0xD6u8, 0xD0, 0xCE, 0xC4];
        let decoded = decode_utf8_or_ansi(&gbk);
        assert!(!decoded.is_empty());
    }
}
