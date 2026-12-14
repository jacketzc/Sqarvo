//! MariaDB 与 MySQL 驱动，共享 MySQL 协议实现。
//!
//! 设计依据见 ADR 0011：
//!
//! - 使用 `mysql_async` 的文本协议执行，值以字节返回，由本 crate 按列类型解析；
//! - 结果集以行流读取，SPI 的 `fetch(max_rows)` 由驱动累积成批（游标由驱动持有，ADR 0005）；
//! - MySQL 协议没有独立取消通道，取消通过**另一条控制连接**执行 `KILL QUERY <id>`，
//!   取消幂等，被中断的会话连接可以继续复用；
//! - 多语句脚本（ADR 0006 修订，#188）：`multiple_statements = true`，整段直发由
//!   服务端切分，按序消费多结果集并全量缓冲（合计超 `MULTI_STATEMENT_ROW_BUDGET`
//!   报 `query.script_too_large`）；遇错即停、不隐式回滚，错误附 `StatementFailure`；
//!   单语句路径保持流式不变；
//! - 显式事务在同一会话连接上执行 `START TRANSACTION` / `COMMIT` / `ROLLBACK`；
//!   事务中会隐式提交的 DDL / `TRUNCATE` 等语句在发送前拒绝（脚本逐条套用守卫），
//!   绝不静默提交（见 `docs/database/mariadb.md`「事务」）；
//! - 元数据（#45、#82、#83）：表/视图/序列列表、列、主键、DDL（`SHOW CREATE ...` 原文）
//!   全部读 `information_schema` / `SHOW CREATE`；索引与触发器没有独立 DDL，明确报
//!   `metadata.object_kind_unsupported`（见 `docs/database/mariadb.md`）。

#![warn(missing_docs)]

mod config;
mod ddl;
mod driver;
mod engine;
pub mod error;
mod metadata;
mod native_close;
mod query_edit;
mod schema;
mod session;
mod sql;
mod table_action;
mod table_data;
mod value;

pub use driver::{DRIVER_ID, MYSQL_DRIVER_ID, MariaDbDriver};

#[cfg(test)]
mod tests;
