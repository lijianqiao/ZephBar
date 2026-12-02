//! ZephBar 统一错误模型
//!
//! 实现流程：
//! 1. 集中定义主程序运行期可能遇到的可恢复业务提示与系统底层错误；
//! 2. 区分“热键冲突”“单实例已运行”“Direct2D 设备丢失”等可精细处理的分支，
//!    避免把所有失败混成不透明字符串，确保上层能够给出托盘提示或自动重建图形资源。

use thiserror::Error;

/// ZephBar 全局统一错误类型
#[derive(Debug, Error)]
pub enum ZephError {
    /// 已有 ZephBar 实例正在运行（单实例 Mutex 拦截）
    #[error("ZephBar 已在后台运行")]
    AlreadyRunning,

    /// 全局热键已被系统或其他软件占用（可恢复：托盘提示用户调整）
    #[error("全局热键 {shortcut} 已被其他程序占用")]
    HotkeyConflict { shortcut: String },

    /// Direct2D / DXGI 设备丢失（锁屏、切换显示器或驱动重置时触发，需自动重建资源）
    #[error("图形渲染设备已丢失，需要重建资源")]
    GraphicsDeviceLost,

    /// 模块初始化或配置错误
    #[error("初始化失败: {0}")]
    Init(String),

    /// Windows 原生 Win32 / COM / WinRT 调用失败
    #[error("Windows 系统调用失败: {0}")]
    Windows(#[from] windows::core::Error),
}

/// 项目统一 Result 别名
pub type ZephResult<T> = Result<T, ZephError>;
