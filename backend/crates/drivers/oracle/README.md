# Oracle 运行时验证（D05／D01）

这个独立测试 crate 用于评估 `oracle 0.6.3` 和 `odpic-sys 0.1.1`（ODPI-C 5.4.1）。ODPI-C 在首次 Oracle 调用时动态加载 Oracle Client 库。v0.2.3.5 接受 Oracle 26ai Free `23.26.4.0.0` 的实验性验证，使用服务器随附的 full-client。Sqarvo 应用与 MCP 无 Oracle 连接入口。独立 Instant Client、Oracle 19c 和其余未验证能力属于本版限制。

`oracle`、`oracle_procmacro`、`odpic-sys` 和随 sys crate 编译的 ODPI-C 源码声明 UPL 1.0 或 Apache 2.0。Instant Client 适用 Oracle 单独的许可及分发条件。本工作包只构建开源依赖。后续打包仍需确认产品选用的客户端版本及其条款。[Rust oracle manifest](https://docs.rs/crate/oracle/0.6.3/source/Cargo.toml.orig) · [ODPI-C 安装与加载](https://oracle.github.io/odpi/doc/installation.html) · [Oracle Instant Client 许可](https://www.oracle.com/downloads/licenses/instant-client-lic.html)

## 缺少客户端

从仓库根目录执行。若要复用项目基线依赖，可先把 `backend/Cargo.lock` 复制到 `backend/crates/drivers/oracle/Cargo.lock`，再解析独立测试依赖。

```sh
cargo test --manifest-path backend/crates/drivers/oracle/Cargo.toml -- --nocapture
cargo clippy --manifest-path backend/crates/drivers/oracle/Cargo.toml --all-targets -- -D warnings
# 仅在没有 Oracle Client 的环境运行默认加载路径检查。
cargo test --manifest-path backend/crates/drivers/oracle/Cargo.toml --test runtime \
  default_search_path_reports_missing_client -- --ignored --nocapture
```

默认测试强制从空目录加载 OCI，核对两次 `DPI-1047`，并在同一进程用现有 Driver SPI 执行 SQLite 查询。MariaDB 检查覆盖内置注册。完整伴生进程启动和 MariaDB 真实实例仍需各自的验证证据。

## 已预置的临时 Oracle 实例

在批准的临时 Oracle 26ai Free 环境复跑，并记录客户端、服务端版本和平台。用预先提供的 Oracle Client 与客户端信任配置。只对本机的临时实例运行，在该实例新建普通账号 `SQARVO_D05_FIXTURE`，允许建立会话和执行 `DBMS_SESSION.SLEEP`。该账号自有的专用表 `SQARVO_D05_TX (ID NUMBER PRIMARY KEY)` 应为空。测试会写入、回滚、提交、观察并清理合成行。

使用数据库安装随附的 full-client 时，在启动测试前设置 `ORACLE_HOME` 和库搜索路径。保留该版本随附的 NLS、时区、消息数据及加密模块。OCI 可在这些文件缺失时于初始化或 TLS 握手阶段失败。[ODPI-C Oracle Client 加载](https://oracle.github.io/odpi/doc/installation.html)

- `SQARVO_D05_TCPS_PORT` 和 `SQARVO_D05_SERVICE` 指向同一个 TLS 监听器。证书身份应匹配 `localhost`，省略 `127.0.0.1`，服务名应与证书主体不同。
- 准备两份 `TNS_ADMIN` 配置，分别指向信任夹具证书的客户端钱包和可打开但缺少夹具信任锚的独立钱包。保持证书身份检查开启。可预先用 `orapki wallet create -wallet <目录> -auto_login_only` 生成空钱包。每条命令启动一个新进程，让 ODPI-C 按各自的 `TNS_ADMIN` 初始化。[Oracle 钱包管理](https://docs.oracle.com/en/database/oracle/oracle-database/26/dbseg/using-the-orapki-utility-to-manage-pki-elements.html)
- 将 `SQARVO_D05_DISPOSABLE` 设为 `1`。密码从终端无回显读取，记录只包含原生错误码和版本。

```sh
TNS_ADMIN="$trusted_tns_admin" timeout 120s cargo test --offline \
  --manifest-path backend/crates/drivers/oracle/Cargo.toml --test live \
  disposable_oracle_tcps_and_native_operations -- --ignored --exact --nocapture
TNS_ADMIN="$untrusted_tns_admin" timeout 120s cargo test --offline \
  --manifest-path backend/crates/drivers/oracle/Cargo.toml --test live \
  disposable_oracle_rejects_untrusted_certificate_chain -- --ignored --exact --nocapture
```

可信钱包用例核对服务端报告的 `tcps`、错名拒绝、执行中原生取消及另一会话继续运行。查询设置 32 行 fetch array 并关闭 prefetch，CLOB 通过 locator 读取 256 字节前缀，同时探测 38 位 NUMBER、RAW、空字符串和事务的原生语义。独立钱包用例使用成功用例的 `localhost` 身份并核对证书拒绝。描述符只有一个 TCPS 地址。离线用例覆盖描述符构造。[Oracle 19c TLS 客户端配置](https://docs.oracle.com/en/database/oracle/oracle-database/19/dbseg/configuring-database-client-connection.html) · [Oracle 26ai TLS 配置](https://docs.oracle.com/en/database/oracle/oracle-database/26/dbseg/configuring-transport-layer-security-encryption.html)

后续接入 Driver SPI 时，阻塞调用应放在有界会话 worker。取消通道需要核对当前 Query ID，通过连接句柄发出原生 break，并在下一条语句开始前完成结算。Fetch array 约束行数，单元格字节数、结果批字节数及 LOB locator 生命周期仍需由 SPI 实现和测试保证。真实实例通过后再核对 SID、会话上下文、异常事务、DDL 隐式提交、元数据、平台构建和发布矩阵。
