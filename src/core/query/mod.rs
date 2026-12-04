//! 轻量级结构化文件查询解析器（Query Parser）、AST 成本重排优化与分级求值引擎
//!
//! 实现流程：
//! 1. `parser`：支持空格 `AND`、`|` `OR`、`!` `NOT`、`"..."` 精确短语、`<...>`/`(...)` 优先级分组、
//!    `*`/`?` 通配符、`regex:` 正则、7 类文件类型宏（`doc:`/`img:`/`video:`/`audio:`/`zip:`/`exe:`/`folder:`）、
//!    物理元数据过滤（`dm:`/`dc:`/`size:`/`empty:`/`ext:`/`path:`/`content:`）及可叠加修饰符（`case:`/`ww:`/`pinyin:`）；
//! 2. `optimize`：解析 AST 后按计算代价从低到高自动重排：`Cost 0 纯内存元数据 → Cost 1 内存文件名/拼音 → Cost 2 路径回溯 → Cost 3 磁盘 content: I/O`；
//! 3. `eval`：惰性路径拼接 + 线性时间通配符 + 有界流式 `content:` 磁盘扫描（带大小上限、二进制跳过与取消令牌），
//!    并对无特殊语法的普通查询直接回退至 `compact_index` 的 10ms SIMD 快路径。

pub mod eval;
pub mod parser;

pub use eval::{ContentScanBudget, EvalContext, FileMetaView, evaluate_query};
pub use parser::{CompiledQuery, QueryExpr, has_structured_syntax, parse_query};
