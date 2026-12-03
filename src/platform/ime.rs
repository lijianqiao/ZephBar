//! Windows IMM32 中文输入法桥接层
//!
//! 实现流程：
//! 1. 在无边框自绘窗口中，系统默认无法得知搜索框光标位于何处；
//! 2. 收到 `WM_IME_STARTCOMPOSITION` 或光标移动时，将 DirectWrite 计算出的精确物理像素光标坐标
//!    通过 `ImmSetCompositionWindow` 与 `ImmSetCandidateWindow` 同步给输入法，确保微软拼音、搜狗、
//!    微信输入法、小狼毫等候选框精准贴在光标下方；
//! 3. 收到 `WM_IME_COMPOSITION` 时分别提取未上屏的 `GCS_COMPSTR`（含内部光标）与已上屏的 `GCS_RESULTSTR`；
//! 4. 窗口失焦或按 `Esc` 隐藏前强制调用 `ImmNotifyIME(CPS_CANCEL)`，杜绝残留拼音污染下次呼出。

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::UI::Input::Ime::{
    CANDIDATEFORM, CFS_CANDIDATEPOS, CFS_EXCLUDE, CFS_POINT, COMPOSITIONFORM, CPS_CANCEL,
    GCS_COMPSTR, GCS_CURSORPOS, GCS_RESULTSTR, HIMC, IME_COMPOSITION_STRING,
    ImmGetCompositionStringW, ImmGetContext, ImmNotifyIME, ImmReleaseContext,
    ImmSetCandidateWindow, ImmSetCompositionWindow, NI_COMPOSITIONSTR,
};

/// IMM32 组合事件解析结果（供 Safe Rust 输入框状态机消费）
#[derive(Debug, Default)]
pub struct ImeUpdate {
    /// 本次消息携带的已上屏最终中文文本（来自 GCS_RESULTSTR）
    pub committed: Option<String>,
    /// 本次消息携带的实时拼写中预编辑串与内部光标位置（来自 GCS_COMPSTR）
    pub composition: Option<(String, usize)>,
}

/// 同步中文输入法的组合框与候选框锚点坐标（单位：窗口客户区物理像素）
pub fn sync_caret_position(hwnd: HWND, caret_x_px: i32, caret_y_px: i32, line_height_px: i32) {
    // SAFETY: ImmGetContext/ImmReleaseContext 必须成对调用且在 UI 主线程执行。
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.0.is_null() {
            return;
        }

        // 告知传统与现代输入法当前输入点位于搜索框光标处
        let comp = COMPOSITIONFORM {
            dwStyle: CFS_POINT,
            ptCurrentPos: POINT {
                x: caret_x_px,
                y: caret_y_px,
            },
            rcArea: RECT::default(),
        };
        let _ = ImmSetCompositionWindow(himc, &comp);

        // 同时设置候选框排除区域（避免候选框遮挡正在输入的文字行，提升搜狗/微信/微软拼音兼容性）
        let cand_exclude = CANDIDATEFORM {
            dwIndex: 0,
            dwStyle: CFS_EXCLUDE,
            ptCurrentPos: POINT {
                x: caret_x_px,
                y: caret_y_px + line_height_px,
            },
            rcArea: RECT {
                left: caret_x_px,
                top: caret_y_px,
                right: caret_x_px + 2,
                bottom: caret_y_px + line_height_px + 4,
            },
        };
        if !ImmSetCandidateWindow(himc, &cand_exclude).as_bool() {
            let cand_pos = CANDIDATEFORM {
                dwIndex: 0,
                dwStyle: CFS_CANDIDATEPOS,
                ptCurrentPos: POINT {
                    x: caret_x_px,
                    y: caret_y_px + line_height_px + 4,
                },
                rcArea: RECT::default(),
            };
            let _ = ImmSetCandidateWindow(himc, &cand_pos);
        }

        let _ = ImmReleaseContext(hwnd, himc);
    }
}

/// 在 `WM_IME_COMPOSITION` 中读取已上屏文本或实时预编辑拼音
pub fn read_composition(hwnd: HWND, lparam: LPARAM) -> ImeUpdate {
    let flags = lparam.0 as u32;
    let mut update = ImeUpdate::default();

    // SAFETY: 在 UI 线程中成对获取与释放当前窗口的 IME 上下文。
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.0.is_null() {
            return update;
        }

        if (flags & GCS_RESULTSTR.0) != 0 {
            update.committed = read_imm_string(himc, GCS_RESULTSTR);
        }

        if (flags & GCS_COMPSTR.0) != 0 {
            let text = read_imm_string(himc, GCS_COMPSTR).unwrap_or_default();
            let cursor_chars = if (flags & GCS_CURSORPOS.0) != 0 {
                let raw = ImmGetCompositionStringW(himc, GCS_CURSORPOS, None, 0);
                if raw >= 0 {
                    (raw as usize) & 0xFFFF
                } else {
                    text.chars().count()
                }
            } else {
                text.chars().count()
            };
            update.composition = Some((text, cursor_chars));
        }

        let _ = ImmReleaseContext(hwnd, himc);
    }

    update
}

/// 强制取消尚未上屏的输入法组合状态（用于失焦隐藏或 Esc 取消）
pub fn cancel_composition(hwnd: HWND) {
    // SAFETY: 成对调用 ImmGetContext/ImmReleaseContext 并取消当前预编辑串。
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.0.is_null() {
            return;
        }
        let _ = ImmNotifyIME(himc, NI_COMPOSITIONSTR, CPS_CANCEL, 0);
        let _ = ImmReleaseContext(hwnd, himc);
    }
}

/// 读取指定 `IME_COMPOSITION_STRING` 对应的 UTF-16 字符串
unsafe fn read_imm_string(himc: HIMC, index: IME_COMPOSITION_STRING) -> Option<String> {
    // 第一次调用传入 None 获取所需字节长度
    // SAFETY: 调用方已保证 himc 处于 ImmGetContext..ImmReleaseContext 有效生命周期内；首次传 None 只查询字节长度。
    let byte_len = unsafe { ImmGetCompositionStringW(himc, index, None, 0) };
    if byte_len <= 0 {
        return Some(String::new());
    }

    let u16_len = (byte_len as usize).div_ceil(2);
    let mut buf = vec![0u16; u16_len];
    // SAFETY: buf 已按查询到的字节长度向上取整分配足够连续 u16 空间，写入长度上限严格传 u16_len * 2。
    let written = unsafe {
        ImmGetCompositionStringW(
            himc,
            index,
            Some(buf.as_mut_ptr().cast()),
            (u16_len * 2) as u32,
        )
    };
    if written <= 0 {
        return Some(String::new());
    }
    let valid_u16 = ((written as usize) / 2).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..valid_u16]))
}
