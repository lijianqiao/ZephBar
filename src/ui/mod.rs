//! ZephBar 纯逻辑界面层（100% Safe Rust）
//!
//! 实现流程：
//! 1. 导出弹簧物理引擎（`spring`）、输入框与 IME 状态机（`input`）、
//!    灵动岛状态机（`state`）、液态玻璃主题（`theme`）与布局计算（`layout`）；
//! 2. 所有子模块完全不依赖 Win32/Direct2D，确保核心交互逻辑可通过 `cargo test` 快速回归验证。

pub mod input;
pub mod layout;
pub mod settings;
pub mod spring;
pub mod state;
pub mod theme;
