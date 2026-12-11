# SQL Server 驱动验证

此 crate 提供 T-SQL `GO [count]` 分批、事务观测解读和精确十进制映射。当前阶段只验证了这些本地逻辑。连接、查询执行、SPI 注册和 MCP 能力仍待真实数据库验证。

## D04 / D01 依赖检查

| 顺序 | 源码证据 | 当前结论 |
| --- | --- | --- |
| `tiberius` 0.13.0 | 声明 Rust 1.88、MIT 或 Apache-2.0。`cancel_query` 发送原生 Attention。上游 #459 记录确认消息独立到达时取消失败且连接仍有待处理响应。`MONEY` 经 `f64` 解码。PLP 解码先把值读入内存。 [清单](https://github.com/tiberius-rs/tiberius/blob/v0.13.0/Cargo.toml) · [取消问题](https://github.com/tiberius-rs/tiberius/issues/459) · [货币解码](https://github.com/tiberius-rs/tiberius/blob/v0.13.0/src/tds/codec/column_data/money.rs#L216) · [PLP 解码](https://github.com/tiberius-rs/tiberius/blob/v0.13.0/src/tds/codec/column_data/plp.rs) | 需复核包含取消修复、精确货币解码和可用字段内存限制的版本。 |
| `tiberius-ng` 0.13.2 | 声明相同 MSRV 和双许可。原生取消读到 token stream 结束即报缺少确认，跨消息确认仍需验证。`MONEY` 仍经 `f64` 解码。PLP 累积单个字段，源码设定上限为 `i32::MAX` 字节。 [清单](https://github.com/MattJackson/tiberius-ng/blob/v0.13.2/Cargo.toml) · [取消读取](https://github.com/MattJackson/tiberius-ng/blob/v0.13.2/src/tds/stream/token.rs#L87) · [货币解码](https://github.com/MattJackson/tiberius-ng/blob/v0.13.2/src/tds/codec/column_data/money.rs#L25) · [字段上限](https://github.com/MattJackson/tiberius-ng/blob/v0.13.2/src/tds/codec/column_data.rs) | 有行流接口。需用同一套验收验证取消、货币精度及单字段内存上限。 |
| ODBC | Microsoft ODBC Driver 18 支持强制加密及证书验证。ODBC 提供 `SQLCancelHandle` 和分块 `SQLGetData`。 [TLS 配置](https://learn.microsoft.com/en-us/sql/connect/odbc/linux-mac/connection-string-keywords-and-data-source-names-dsns?view=sql-server-ver17) · [取消 API](https://learn.microsoft.com/en-us/sql/odbc/reference/syntax/sqlcancelhandle-function?view=sql-server-ver17) · [分块 API](https://learn.microsoft.com/en-us/sql/odbc/reference/syntax/sqlgetdata-function?view=sql-server-ver17) | 后备方案。当前环境只有 ODBC Driver Manager。需要 Microsoft 驱动、线程和句柄生命周期验证，以及各平台运行时依赖和许可检查。 |

本轮三个候选的离线 Cargo 解析均缺少对应包。Docker 套接字无法访问，现有 Podman 存储没有 SQL Server 镜像。候选库的构建、安全公告检查和运行时验证仍受阻，尚未锁定依赖。

## 临时实例复验

用 SQL Server 2022、2025 各跑完整验收，2019 跑基础兼容性。记录镜像摘要、`SERVERPROPERTY('ProductVersion')`、候选库精确版本、TLS backend 和平台。官方 Linux SQL Server 容器要求 x86-64 宿主。客户端跨平台构建另用项目的原生 CI 矩阵，依赖锁定后检查许可和安全公告。 [容器要求](https://learn.microsoft.com/en-us/sql/linux/install-upgrade/quickstart-install-docker?view=sql-server-linux-ver17)

1. **TLS 和登录。** 用临时账号、指定库和非默认 TCP 端口连接。可信 CA 与正确主机名必须成功，未知 CA 和主机名不匹配必须各自失败。验证成功会话的 `sys.dm_exec_connections.encrypt_option` 为 `TRUE`。该 DMV 所需的诊断权限只授予临时观测账号。使用测试客户端的安全凭据输入。 [DMV 与权限](https://learn.microsoft.com/en-us/sql/relational-databases/system-dynamic-management-objects/sys-dm-exec-connections-transact-sql?view=sql-server-ver17)
2. **原生取消。** 在目标会话执行 `WAITFOR DELAY '00:00:30'; SELECT 1;`，从另一临时会话确认目标请求在执行后触发取消。再测 `SELECT 1; WAITFOR DELAY '00:00:30'; SELECT 2;` 读完首个结果后取消。记录取消延迟、服务端请求结束、重复取消结果和无关会话的查询结果。成功取消后在原物理连接核对 `@@SPID` 及后续结果无旧响应。缺失确认或协议状态无法核实时使原会话失效，保留事务结果未知的语义。
3. **分批与精度。** 用 [results.sql](tests/sql/results.sql) 验证执行一个原生批，按 128 行拉取时首个结果顺序为 1 至 100000，第二个结果保留 GUID、`DATETIMEOFFSET(7)` 的偏移和精度、`MONEY` 两端点、`DECIMAL(38,38)`、Unicode、空串、NULL 及二进制。另用大于单字段预算的 `NVARCHAR(MAX)` 和 `VARBINARY(MAX)` 验证解码阶段的内存上限，记录峰值及取消后的资源回收。行流测试应覆盖拉取暂停和恢复，混合 DML 与结果集的测试应核对每个原生影响行数。
4. **事务结算。** 在同一临时物理会话执行 [transactions.sql](tests/sql/transactions.sql)，分别确认 `(1,1)`、`(-1,1)`、`(0,0)` 和最终写入。再在驱动事务接口验证 rollback-only 的提交拒绝、嵌套深度、显式及自动回滚、取消后的状态读取，以及连接中断时提交结果未知且写入不会自动重放。 [SQL Server 事务状态](https://learn.microsoft.com/en-us/sql/t-sql/functions/xact-state-transact-sql?view=sql-server-ver17)

SQL 样本仅使用合成值和连接私有的临时表。数据库和驱动可用后，把上述断言加到驱动的真实集成测试并复用 `driver-testkit`。TLS 反例、取消、背压和传输失败需要从驱动入口触发。
