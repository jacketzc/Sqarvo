# ADR 0056：PostgreSQL 原生驱动

## 背景

v0.2.3.5 经维护者确认的多数据库方案要求独立驱动身份、原生 Database 与 Schema、严格 TLS，以及由实际能力控制操作入口。既有 MariaDB 与 SQLite 档案继续使用原驱动 ID。

## 决定

PostgreSQL 实现位于 `backend/crates/drivers/postgresql/`，通过原有 Driver SPI 静态注册为 `postgresql`。驱动使用 `tokio-postgres` 和 `rustls`。启用 TLS 时使用 CA 和服务器名称验证。可以为私有 CA 提供 `tls_ca_pem`。该属性保存公开的 CA 证书，连接密码仍由系统凭据库持有。

一次 PostgreSQL 连接固定属于一个 Database。切换 Database 需要另一个物理会话，Schema 继续作为该 Database 的对象命名空间。替代做法是在原会话中使用 SQL 改变数据库上下文。PostgreSQL 不提供这样的数据库切换命令，`search_path` 只能影响当前 Database 内的名称解析。

## 权衡与复核条件

按需建立物理会话会增加连接开销，也使浏览、事务和临时状态有明确的持有者。取消和关闭须在原物理会话及其同服务器控制路径中结算。新增能力需以驱动、应用及真实数据库的证据分别验收。

若现有驱动库无法维持严格 TLS、原生类型精度、取消或有界结果读取，须重新验证相关依赖和受影响的能力。
