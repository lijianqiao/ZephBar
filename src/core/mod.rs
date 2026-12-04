//! ZephBar 核心业务引擎层
//!
//! 实现流程：
//! 1. 汇总拼音模糊匹配（`fuzzy`）、计算与单位换算（`calc`）、闪念快捕（`quick_note`）等核心功能；
//! 2. 后续逐步挂载应用/文件索引、剪贴板管理、脚本与翻译模块，并统一经由 `router` 聚合输出。

pub mod apps;
pub mod calc;
pub mod clipboard_mgr;
pub mod commands;
pub mod converter;
pub mod devtools;
pub mod files;
pub mod fuzzy;
pub mod pinyin_data;
pub mod query;
pub mod quick_note;
pub mod router;
pub mod scripts;
pub mod translate;
pub mod updater;
