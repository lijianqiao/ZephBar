//! ZephBar 持久化、引导重定向与配置模块
//!
//! 实现流程：
//! 1. 导出目录路径引导与迁移（`paths`）、TOML 热重载配置（`config`）和 SQLite WAL 存储（`db`）；
//! 2. 全模块保持 100% Safe Rust，供业务路由器与设置页复用。

#![allow(dead_code)]

pub mod config;
pub mod db;
pub mod paths;
