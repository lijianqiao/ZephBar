//! 本地进程间通信（IPC）模块
//!
//! 实现流程：
//! 1. 定义 `ZephIndexSvc` 命名管道精简只读协议 `ZIPC`；
//! 2. 供服务侧（`service/pipe_server`）与普通权限客户端侧（`core/files/usn_client`）共享同一套编解码与长度限制校验。

pub mod protocol;
