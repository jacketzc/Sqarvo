# 社区推广草稿

## 中文社区

**Sqarvo，在 Linux 上用一个原生客户端处理五种数据库**

排查一笔订单时，我想先看表结构，再跑几条 SQL，对照结果改一行数据。Sqarvo 把这几步放在同一个工作区。检查器能看字段、索引和 DDL，每条语句有独立的结果集，表格里的修改可以在提交前逐项核对。

Sqarvo 用 GTK4、libadwaita 和 Rust 构建，支持明暗主题，按 Apache 2.0 协议开源。它可以连接 SQLite、MariaDB、MySQL、PostgreSQL 和 SQL Server。前面三种支持表和视图设计，PostgreSQL 的结构变更目前用原生 SQL。SQL Server 需要另装 Microsoft ODBC Driver 18。

可选的 MCP 服务默认关闭数据访问。启用后授权覆盖现有和未来的所有连接档案，默认开启只读保护。SQL Server 的 MCP 仅支持只读。

欢迎用合成数据试试 [Ubuntu 26.04 amd64 版](https://github.com/jacketzc/Sqarvo/releases/latest)。如果有一条常用查询不容易写，或者某一步操作不顺手，欢迎带上数据库版本和脱敏后的复现步骤到 [GitHub](https://github.com/jacketzc/Sqarvo/issues) 反馈。

## English-speaking communities

**Sqarvo, a lightweight native SQL client for Linux**

When an order total looks wrong, it helps to see the table definition, compare query results and review the proposed edit before committing. Sqarvo puts those steps in one GTK4 and libadwaita workspace. It has a Rust backend, light and dark themes and an Apache 2.0 license.

You can design tables and views for SQLite, MariaDB and MySQL. PostgreSQL supports everyday queries and data editing, with native SQL for schema changes. SQL Server needs Microsoft ODBC Driver 18.

There’s also an optional MCP server. Data access is off by default. Turning it on covers all current and future profiles, with read-only protection enabled by default. SQL Server MCP access is read-only.

Try the [Ubuntu 26.04 amd64 package](https://github.com/jacketzc/Sqarvo/releases/latest) with sample data. Which part of your SQL workflow takes too many steps? [Feedback](https://github.com/jacketzc/Sqarvo/issues) with a database version and a sanitized example is welcome.
