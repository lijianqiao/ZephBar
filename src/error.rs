//! ZephBar 统一错误模型
//!
//! 实现流程：
//! 1. 集中定义主程序与可选服务运行期的语义化错误分支，支持 `#[from]` 自动转换；
//! 2. 精确区分“热键冲突”“单实例已运行”“Direct2D 设备丢失”与“网络/配置/存储/服务”错误，
//!    避免把运行期在线翻译、配置热载或 SCM 服务操作统一报错为不透明的“初始化失败”。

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

    /// 标准文件系统读写错误
    #[error("文件读写失败: {0}")]
    Io(#[from] std::io::Error),

    /// SQLite 本地持久化操作失败
    #[error("本地存储操作失败: {0}")]
    Db(#[from] rusqlite::Error),

    /// 配置文件解析、落盘或校验错误
    #[error("配置错误: {0}")]
    Config(String),

    /// 在线翻译或汇率请求等网络错误
    #[error("网络请求失败: {0}")]
    Network(String),

    /// Windows 索引服务注册、卸载或状态控制错误
    #[error("索引服务操作失败: {0}")]
    Service(String),

    /// 模块初始化或系统环境就绪失败
    #[error("初始化失败: {0}")]
    Init(String),

    /// Windows 原生 Win32 / COM / WinRT 调用失败
    #[error("Windows 系统调用失败: {0}")]
    Windows(#[from] windows::core::Error),
}

/// 项目统一 Result 别名
pub type ZephResult<T> = Result<T, ZephError>;
