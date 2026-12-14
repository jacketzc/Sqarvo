# SQL Server ODBC 18 驱动

`sqarvo-driver-sqlserver` 通过 `odbc18` feature 接入 v0.2.3.5 Linux 桌面伴生进程与只读 MCP。
Linux/macOS 的启用构建需要支持宽字符的 unixODBC 开发链接库，Windows 使用系统 ODBC Driver Manager。
连接时由系统查找 `ODBC Driver 18 for SQL Server`，并校验实际加载的文件名及主版本。
Microsoft 客户端由用户独立安装。下文保留历次探针及依赖考察的原始范围。
[Linux 客户端安装](../../../../packaging/linux/README.md#sql-server-客户端) · [本版支持矩阵](../../../../docs/releases/v0.2.3.5.md#数据库支持矩阵)

## SPI 语义

- 普通 SQL 登录使用 TCP、自定义端口及可选默认数据库。连接测试从 `SERVERPROPERTY('ProductVersion')` 读取完整版本。默认启用加密并校验证书链及名称，`VerifyCa` 收紧为完整校验，`Required` 保留 SPI 明确要求的加密但跳过证书验证语义。`HostNameInCertificate` 支持将证书名称与 TCP 地址分开。禁用自动重连和重放。 [Microsoft Driver 18 TLS 选项](https://learn.microsoft.com/en-us/sql/connect/odbc/dsn-connection-string-attribute?view=sql-server-ver17)
- 最多 16 个阻塞会话，每会话一个工作队列和一条物理连接。查询执行、拉取、原生结果切换沿用同一 Query ID。跨线程取消只借用在途调用的语句句柄，释放句柄前等待取消调用退出。收到原生取消确认后在同一物理会话检查事务状态。无法确认时使会话失效。 [SQLCancel](https://learn.microsoft.com/en-us/sql/odbc/reference/syntax/sqlcancel-function?view=sql-server-2017)
- 可确认的单条 SELECT 按需拉取，每批最多 512 行、1 MiB，并保留一行前瞻。单元格最多 64 KiB，宽结果集按 256 KiB 的单行字段数据预算收紧。使用有界 `SQLGetData` 缓冲和原生截断信号，UTF-16 前缀按 UTF-8 完整字符边界落入 SPI。仅在 `SQLMoreResults` 到达终态后报告流已结束。SQL Server 自身通过 SQL 表达式或会话设置改变的值按服务器返回值处理。 [SQLMoreResults](https://learn.microsoft.com/en-us/sql/odbc/reference/syntax/sqlmoreresults-function?view=sql-server-ver17)
- 保留 T-SQL 原生批次，复用共享 `GO` splitter，最多解析 64 KiB SQL 文本。交互复合批次在 8,192 行、4 MiB 行缓冲和 128 个原生结果的预算内返回所有摘要。超限返回 `query.script_too_large`，成功执行过的原生语句按 SQL Server 的事务语义结算。SQL 文件入口可消费并丢弃各批结果。批间遇错停止，批内错误后的行为遵循 SQL Server。查询超时以 ODBC 原生语句为单位，向上取整到秒。
- 事务在同一连接上读取 `XACT_STATE()`、`@@TRANCOUNT` 和原生事务 ID。SPI 临时设置的隔离级别在会话回到无事务状态后恢复。禁止通过旧的 SPI 事务 ID 提交手工 SQL 新开的事务。不可提交和嵌套事务仍可回滚。会话回收或断线导致无法确认已派发的提交时，事务回执仍报告结果未知。 [CURRENT_TRANSACTION_ID](https://learn.microsoft.com/en-us/sql/t-sql/functions/current-transaction-id-transact-sql?view=sql-server-ver15)
- 支持 Database/Schema 树、下推名称与种类过滤、列、主键、索引、外键、模块原文及表列定义重建。元数据查询在原生批次内清除 `ROWCOUNT` 的限制，返回后保留用户会话的设置。元数据续页使用当前数据库中的名称边界，页间变更可能反映在后续页。表浏览下推排序、筛选和偏移，续页使用同一物理游标。计数超时且原会话可继续使用时，返回本页及 `Unknown`、`total_skipped = true`。该会话启动另一条原生操作时，旧浏览游标过期。表结构重建来源标为 `Synthesized`，范围为列定义。结构化行编辑与 Identity 写入回执仍待实现。 [SET 语句作用域](https://learn.microsoft.com/en-us/sql/t-sql/statements/set-statements-transact-sql?view=sql-server-ver17)

## Proxy 真实 SPI 复验

用含 unixODBC 和 Microsoft ODBC 18 的私有环境构建，与后文依赖探针复用同一组临时数据库环境变量。先分别运行六个 `#[ignore]` 用例，使 LOB 内存峰值来自独立测试进程。元数据及浏览用例需要可在**专用临时数据库**增删测试表及索引的账号。记录 SQL Server 实际版本、ODBC 驱动和 Driver Manager 版本、证书环境及退出码。

```sh
cargo test --locked -p sqarvo-driver-sqlserver --features odbc18
cargo test --locked -p sqarvo-driver-sqlserver --features odbc18 --test odbc_spi -- \
  reads_and_discards_large_fields_with_bounded_buffers --ignored --exact --nocapture
```

[真实 SPI 用例](tests/odbc_spi.rs)覆盖 TLS 登录和错误分类、十万行分批、原生多结果及影响行数、精确值与绑定、取消、事务、LOB、元数据及浏览。事务用例用原生会话观测核对隔离级别恢复。元数据和浏览用例核对 `ROWCOUNT 1` 下的续页、完整列和复合主键，以及写锁下 COUNT 超时后同一连接仍能返回数据页。Proxy 另在隔离环境复核 SPI 未知 CA 拒绝、普通连接加密 DMV、同名对象跨库与跨架构隔离，以及 COMMIT 派发后断线并由独立连接核对实际写入。后文的原生探针结果只代表依赖层。

## D04 / D01 依赖检查

| 顺序 | 源码证据 | 当前结论 |
| --- | --- | --- |
| `tiberius` 0.13.0 | 声明 Rust 1.88、MIT 或 Apache-2.0。`cancel_query` 发送原生 Attention。上游 #459 记录确认消息独立到达时取消失败且连接仍有待处理响应。`MONEY` 经 `f64` 解码。PLP 解码先把值读入内存。 [清单](https://github.com/tiberius-rs/tiberius/blob/v0.13.0/Cargo.toml) · [取消问题](https://github.com/tiberius-rs/tiberius/issues/459) · [货币解码](https://github.com/tiberius-rs/tiberius/blob/v0.13.0/src/tds/codec/column_data/money.rs#L216) · [PLP 解码](https://github.com/tiberius-rs/tiberius/blob/v0.13.0/src/tds/codec/column_data/plp.rs) | 需复核包含取消修复、精确货币解码和可用字段内存限制的版本。 |
| `tiberius-ng` 0.13.2 | 声明相同 MSRV 和双许可。原生取消读到 token stream 结束即报缺少确认，跨消息确认仍需验证。`MONEY` 仍经 `f64` 解码。PLP 累积单个字段，源码设定上限为 `i32::MAX` 字节。 [清单](https://github.com/MattJackson/tiberius-ng/blob/v0.13.2/Cargo.toml) · [取消读取](https://github.com/MattJackson/tiberius-ng/blob/v0.13.2/src/tds/stream/token.rs#L87) · [货币解码](https://github.com/MattJackson/tiberius-ng/blob/v0.13.2/src/tds/codec/column_data/money.rs#L25) · [字段上限](https://github.com/MattJackson/tiberius-ng/blob/v0.13.2/src/tds/codec/column_data.rs) | 有行流接口。需用同一套验收验证取消、货币精度及单字段内存上限。 |
| ODBC | `odbc-api` 30.1.0 和 `odbc-sys` 0.31.3 的 Cargo 源均声明 MIT，均未声明 MSRV。`SQLCancel` 可取消在途语句，`SQLGetData` 提供应用缓冲区分块。FreeTDS 1.5.5 的 `tds72_get_varmax` 在应用层分块之前分配并解码整个字段。 [odbc-api](https://docs.rs/crate/odbc-api/30.1.0) · [odbc-sys](https://docs.rs/crate/odbc-sys/0.31.3) · [FreeTDS 解码](https://github.com/FreeTDS/freetds/blob/v1.5.5/src/tds/data.c) | FreeTDS 使用临时解包的开源软件包完成实测。若后续有获准使用的 Microsoft ODBC Driver 18 环境，需按相同门槛验证其解码内存上限。 [Driver 18 TLS 配置](https://learn.microsoft.com/en-us/sql/connect/odbc/linux-mac/connection-string-keywords-and-data-source-names-dsns?view=sql-server-ver17) |

在线 Cargo 获取了三种候选的发布源码及传递依赖。三套探针可在 Linux x86-64 的 Rust 1.99.1 上构建，并通过 Windows GNU 目标的 `cargo check`。Tiberius 两个发布包均声明 MSRV 1.88。ODBC 本轮使用私有目录解包的 Ubuntu FreeTDS 和 unixODBC 动态库。候选尚未完成锁定依赖图的安全公告和许可证门禁。

### SQL Server 定向实测

临时实例为 SQL Server 2019 Developer `15.0.4520.7`、2022 Developer `16.0.4335.5` 和 2025 Enterprise Developer `17.0.5075.4`。各候选在三个版本上均验证了正确证书下的普通登录、10 万行有序迭代、绑定参数过滤架构元数据和异常事务。复审复跑分别确认了主机名不匹配、未知 CA 和原生认证错误 `18456`。TLS 反例要求预期的证书诊断，网络或认证错误会使反例失败。普通探针会话的 `encrypt_option` 核对仍需要有权限的观测连接。以下依赖失败在三个版本上均复现。

初次复审中普通登录无权读取加密 DMV。之后用独立观测账号确认三版 FreeTDS 普通会话的原生 `encrypt_option=TRUE`，保留早期拒绝记录。[SQL Server DMV 权限](https://learn.microsoft.com/en-us/sql/relational-databases/system-dynamic-management-objects/sys-dm-exec-connections-transact-sql?view=sql-server-ver17)

| 候选 | 取消 | 精确值 | 32 MiB `VARBINARY(MAX)` |
| --- | --- | --- | --- |
| `tiberius` 0.13.0 | 首行之前、两个结果之间均无法消化 Attention 确认 | `MONEY` 为 `F64` | 峰值常驻内存增长 32,840 KiB |
| `tiberius-ng` 0.13.2 | 同样两处无法消化 Attention 确认 | `MONEY` 为 `F64` | 峰值常驻内存增长 32,840–32,920 KiB |
| FreeTDS ODBC `1.5.5+ds-1` / unixODBC `2.3.14-1` | 跨线程 `SQLCancel` 约 750 ms 结算，原连接可复用且独立会话保持正常 | `MONEY` 端点、最大标度十进制、偏移时间、Unicode、NULL 和二进制通过 | `SQLGetData` 仅给 128 字节缓冲区时，峰值常驻内存仍增长 32,736–32,800 KiB |

FreeTDS 探针核对 `Servername=d04_fixture` 实际配置段中的回环地址、端口、CA 和名称校验。证书失败原因来自单次连接的 FreeTDS 原生错误日志。该日志临时保存在私有目录，探针输出仅保留识别出的类别与 SQLSTATE。直连 `Server=` 的历史探针曾接受未知 CA。

FreeTDS 在三个版本上均将 `SQL_ATTR_MAX_LENGTH=128` 改回 `0` 并返回 `01S02`。用户批次中放宽 `TEXTSIZE` 后，32 MiB 字段依旧在原生层完整分配。单用 `SET TEXTSIZE 128` 会把 1024 字节源值的 128 字节返回值报告为完整字段，后续用户 SQL 可以再修改该会话设置。这两条路径均未满足可识别截断和端到端内存限制。 [ODBC 截断语义](https://learn.microsoft.com/en-us/sql/odbc/reference/syntax/sqlgetdata-function?view=sql-server-ver17)

维护者授权后，在隔离 Ubuntu 26.04 amd64 容器安装 Microsoft ODBC Driver `18.7.2.1-1` 与 unixODBC `2.3.14-1`。复验先逐实例断言 `ProductVersion`。SQL Server Developer `15.0.4520.7`、`16.0.4335.5`、`17.0.5075.4` 均通过未知 CA 与错名拒绝、普通会话 `encrypt_option=TRUE`、查询取消、十万行顺序读取、精确 MONEY/DECIMAL、Unicode 和事务夹具。Wide ODBC 调用保留 Unicode，DECIMAL 文本可省略前导零且保留 38 位小数。两类 LOB 的原生长度均为 32 MiB，前缀明确标记截断。读取 VARBINARY 的 128 字节前缀后，RSS 峰值增加 392–456 KiB。读取 NVARCHAR 的有界前缀并前进到下一结果集，峰值增加 520–548 KiB。初轮 2025 标签误用 2019 端口，原日志留存，仅使用精确复验作为三版本证据。`SQL_ATTR_MAX_LENGTH=128` 在已观测的初轮返回 `01S02` 并改为 8000。应用路径需读取原生截断标志并自行限制输出缓冲。此证据覆盖原生依赖，Driver SPI 和应用验收另行验证。[Microsoft ODBC 安装说明](https://learn.microsoft.com/en-us/sql/connect/odbc/linux/installing-the-microsoft-odbc-driver-for-sql-server-on-linux)

结果行迭代通过后仍需用 Driver SPI 验证分页、背压及中断。当前证据不足以开放任一候选。

## 原生探针入口

[`tests/native/prepare.py`](tests/native/prepare.py) 从已存在的共享提交 `e8b21c7` 生成私有 Cargo workspace。三套探针固定候选版本，使用临时锁文件。Linux 测试若使用解包的 unixODBC，把它的库目录分别加入 `LIBRARY_PATH` 和 `LD_LIBRARY_PATH`。以下命令从 `backend/crates/drivers/sqlserver/` 运行。

```sh
scratch=$(mktemp -d)
python3 tests/native/prepare.py "$scratch/probe"
cd "$scratch/probe"
cargo test -p d04-original-probe -p d04-fork-probe -p d04-odbc-probe
```

真实用例默认忽略。用临时账号的环境变量 `D04_SQLSERVER_PORT`、`D04_SQLSERVER_USER`、`D04_SQLSERVER_PASSWORD`、`D04_SQLSERVER_DATABASE`、`D04_SQLSERVER_TLS_NAME`、`D04_SQLSERVER_CA` 运行 `cargo test -p <probe> --test native -- <case> --ignored --exact --nocapture`。`verifies_exact_fixture_version` 使用 `D04_SQLSERVER_VERSION` 核对 `ProductVersion`。`verifies_encryption_on_ordinary_probe_session` 读取普通连接的 `@@SPID` 和该 SPID 在 DMV 中的原生加密状态。普通账号缺少 DMV 权限时，提供已授权的独立观测账号 `D04_SQLSERVER_OBSERVER_USER` 和 `D04_SQLSERVER_OBSERVER_PASSWORD`。观测连接只执行该 SPID 的只读查验，普通连接在查验前后保持开启并再次核对 SPID。

FreeTDS 探针另需 `D04_ODBC_DRIVER` 指向解包驱动及 `FREETDSCONF` 指向私有配置。配置段 `[d04_fixture]` 的 `host` 应为 `127.0.0.1`，`port` 为临时端口，`ca file` 为测试 CA，`check certificate hostname` 为 `yes`。未知 CA 测试单独改用系统根证书。大字段测试单独执行以便采集进程峰值常驻内存。

## 临时实例复验

用 SQL Server 2022、2025 各跑完整验收，2019 跑基础兼容性。记录镜像摘要、`SERVERPROPERTY('ProductVersion')`、候选库精确版本、TLS backend 和平台。官方 Linux SQL Server 容器要求 x86-64 宿主。客户端跨平台构建另用项目的原生 CI 矩阵，依赖锁定后检查许可和安全公告。 [容器要求](https://learn.microsoft.com/en-us/sql/linux/install-upgrade/quickstart-install-docker?view=sql-server-linux-ver17)

1. **TLS 和登录。** 用临时账号、指定库和非默认 TCP 端口连接。可信 CA 与正确主机名必须成功，未知 CA 和主机名不匹配必须各自失败。验证成功会话的 `sys.dm_exec_connections.encrypt_option` 为 `TRUE`。该 DMV 所需的诊断权限只授予临时观测账号。使用测试客户端的安全凭据输入。 [DMV 与权限](https://learn.microsoft.com/en-us/sql/relational-databases/system-dynamic-management-objects/sys-dm-exec-connections-transact-sql?view=sql-server-ver17)
2. **原生取消。** 在目标会话执行 `WAITFOR DELAY '00:00:30'; SELECT 1;`，从另一临时会话确认目标请求在执行后触发取消。再测 `SELECT 1; WAITFOR DELAY '00:00:30'; SELECT 2;` 读完首个结果后取消。记录取消延迟、服务端请求结束、重复取消结果和无关会话的查询结果。成功取消后在原物理连接核对 `@@SPID` 及后续结果无旧响应。缺失确认或协议状态无法核实时使原会话失效，保留事务结果未知的语义。
3. **分批与精度。** 用 [results.sql](tests/sql/results.sql) 验证执行一个原生批，按 128 行拉取时首个结果顺序为 1 至 100000，第二个结果保留 GUID、`DATETIMEOFFSET(7)` 的偏移和精度、`MONEY` 两端点、`DECIMAL(38,38)`、Unicode、空串、NULL 及二进制。另用大于单字段预算的 `NVARCHAR(MAX)` 和 `VARBINARY(MAX)` 验证解码阶段的内存上限，记录峰值及取消后的资源回收。行流测试应覆盖拉取暂停和恢复，混合 DML 与结果集的测试应核对每个原生影响行数。
4. **事务结算。** 在同一临时物理会话执行 [transactions.sql](tests/sql/transactions.sql)，分别确认 `(1,1)`、`(-1,1)`、`(0,0)` 和最终写入。再在驱动事务接口验证 rollback-only 的提交拒绝、嵌套深度、显式及自动回滚、取消后的状态读取，以及连接中断时提交结果未知且写入不会自动重放。 [SQL Server 事务状态](https://learn.microsoft.com/en-us/sql/t-sql/functions/xact-state-transact-sql?view=sql-server-ver17)

SQL 样本仅使用合成值和连接私有的临时表。候选满足原生门槛后，按实际 `DriverSession` 执行 `driver-testkit` 的 `smoke`、`batch_drain_has_no_loss`、`oversized_cell_is_truncated`、取消与关闭幂等性、事务不变量，并从驱动入口复核 TLS 反例、在途取消、背压和断线结算。
