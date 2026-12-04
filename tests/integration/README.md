# 集成测试

## 当前状态

MariaDB 驱动集成测试已实现：`backend/crates/drivers/mariadb/tests/integration.rs`
（类型往返、分页游标、取消、catalog = database 的层级语义等）。
PostgreSQL 驱动尚未实现。

用例需要真实数据库：读取环境变量 `SQARVO_MARIADB_URL`。未设置时用例打印
`跳过：未设置 SQARVO_MARIADB_URL` 并直接返回——本地不带该变量跑 `cargo test` 属于预期行为，
但 CI 必须显式设置，且不允许静默跳过（见下文「CI」）。

`docker-compose.yml` 定义了驱动集成测试使用的本地数据库。**不要**连接到
真实生产数据库；只能使用这里定义的、带合成数据的测试实例。

## 运行 MariaDB 集成测试

```bash
cd backend
SQARVO_MARIADB_URL='mysql://sqarvo_test:sqarvo_test_only@127.0.0.1:53306/sqarvo_test' \
  cargo test -p sqarvo-driver-mariadb --test integration -- --nocapture
```

先列出用例（不执行，用于核对发现数）：

```bash
cd backend
cargo test -p sqarvo-driver-mariadb --test integration -- --list
```

跨库表数据用例（#140 / ADR 0024）在单独的测试二进制里，需要一个**第二个库**
`<DSN 里的库>_b`（`sqarvo_test` → `sqarvo_test_b`）并给测试账号全权限。
`docker-compose.yml` 通过 `mariadb-init/` 的入口脚本自动建库授权；已经初始化过的实例
需要手工执行 `mariadb-init/01-cross-catalog.sql`：

```bash
cd backend
SQARVO_MARIADB_URL='mysql://sqarvo_test:***@127.0.0.1:53306/sqarvo_test' \
  cargo test -p sqarvo-driver-mariadb --test cross_catalog -- --nocapture
```

## GTK 与 MCP 策略端到端（Linux）

构建 GTK 前端及后端二进制。以下命令使用仓库内的构建产物：

```bash
(cd backend && cargo build -p sqarvo-backend-service -p sqarvo-mcp)
(cd frontend/linux && cargo build)
scripts/run-ui-tests-isolated.sh --gtk-tests /usr/bin/python3 "$PWD/tests/integration/gtk_mcp_access.py" \
  --desktop "$PWD/frontend/linux/target/debug/sqarvo-desktop" \
  --backend "$PWD/backend/target/debug/sqarvo-backend" \
  --mcp "$PWD/backend/target/debug/sqarvo-mcp"
```

环境要求见 [Linux UI 测试说明](../ui/linux/README.md)。测试在隔离 scope 内使用
独立显示、D-Bus 会话、应用 ID、HOME 与 XDG 目录。
两个场景分别从旧档案合流和 GTK 新建档案开始。GTK 经真实后端请求更新策略，场景内始终
使用同一个 MCP 子进程。测试核对旧授权不继承、SQLite 查询结果、只读切换后仍拒绝写 SQL、
关停后工具和资源拒绝及审计、删除档案即时撤销与 SQLite 文件描述符释放。

## 启动测试数据库

```bash
cd tests/integration
docker compose up -d
```

没有 docker 权限时可用 rootless podman（本机已验证，2026-11-04）：

```bash
podman run -d --name sqarvo-mariadb-test \
  -e MARIADB_USER=sqarvo_test -e MARIADB_PASSWORD=sqarvo_test_only \
  -e MARIADB_DATABASE=sqarvo_test -e MARIADB_ROOT_PASSWORD=sqarvo_root_test_only \
  -p 127.0.0.1:53306:3306 docker.io/library/mariadb:11.4
```

镜像仓库不可直连时，podman 需要设置 `HTTPS_PROXY`（例如 `http://127.0.0.1:7890`），
或改用可用的镜像源。SQLite 用例不依赖任何服务，始终可运行。

## CI

CI 的 `mariadb-tests` 作业（`.github/workflows/ci.yml`）用 GitHub Actions 的
**服务容器**（`mariadb:11.4`，带 `healthcheck.sh --connect --innodb_initialized` 健康检查）
代替本地的 compose / podman，两者使用**同一套账号与同一个环境变量**，只有端口不同：

| 项 | CI（服务容器） | 本地（compose / podman） |
|---|---|---|
| 镜像 | `mariadb:11.4` | `mariadb:11.4` |
| 用户 / 密码 | `sqarvo_test` / `sqarvo_test_only` | 同左 |
| 数据库 | `sqarvo_test` | 同左 |
| 端口 | `3306` | `53306`（避免与本机 3306 冲突） |
| 环境变量 | `SQARVO_MARIADB_URL` | 同左 |

CI 中该变量为：

```text
mysql://sqarvo_test:sqarvo_test_only@127.0.0.1:3306/sqarvo_test
```

这些都是测试专用值，不是真实凭据，因此未使用任何 secret。

作业在跑用例前先做一次端口可达性探测，随后用 `set -o pipefail` + `tee mariadb-tests.log`
保留日志，并按下列规则断言（任一不满足即失败）：

1. 日志中不得出现 `跳过：未设置 SQARVO_MARIADB_URL`；
2. 日志中必须出现 `Running tests/integration.rs`（集成测试二进制确实被执行）；
3. 从 `test result: ok. N passed` 解析出的 `N` 必须大于 0；
4. `cargo test ... -- --list | grep -c ': test'` 得到的「发现数」必须与实际通过数相等，
   防止用例被过滤后仍显示成功。

失败时作业会上传 `backend/mariadb-tests.log` 作为证据。SQLite 覆盖仍由独立的 `backend`
作业在**不启动任何外部服务**的前提下执行，两个作业互不依赖。

## 计划

- MariaDB 11.4 LTS：已实现，见上文；
- PostgreSQL 16：类型往返（numeric、timestamptz、uuid、jsonb、数组）、取消、分页游标；
- SQLite：文件数据库、只读模式、无网络依赖的快速回归。

## 约定

- 测试数据必须可重复生成（种子脚本），不得依赖人工准备；
- 测试账号只拥有测试库权限；
- 连接参数通过环境变量传入，禁止硬编码密码；
- 清理：测试结束后关闭连接池、删除临时表；容器可保留供反复运行。

## MCP V2.2 受控 DDL 定向验收

在隔离 MariaDB 11.8.6 实例上加载 `mcp-ddl-mariadb-fixture.sql`，仅绑定回环
53429。使用 `python3 tests/integration/mcp_mariadb_terminal_proxy.py --ddl` 启动
回环 53431 的合成应答丢失和取消代理，将 stdout 写入 `SQARVO_MCP_DDL_PROXY_LOG`。
在 Linux 隔离、解锁的测试 Secret Service 会话中设置
`SQARVO_MCP_DDL_MARIADB_FIXTURE=1`、`SQARVO_MCP_DDL_PROXY_FIXTURE=1`、
`SQARVO_MCP_DDL_KEYRING_FIXTURE=1`，从 `backend/` 运行：

```sh
cargo test --locked -p sqarvo-mcp --test shared_access ddl_stdio -- --nocapture --test-threads=1
cargo test --locked -p sqarvo-mcp --lib ddl
cargo test --locked -p sqarvo-mcp --lib authenticated_http_transaction_isolation_and_delete
cargo test --locked -p sqarvo-driver-sqlite --lib ddl
```

隐藏外键场景单独执行。在合成 MariaDB 实例中用 DBA 创建
`sqarvo_mcp_ddl_other.hidden_child`，令其外键引用 `sqarvo_mcp_ddl_fixture.locked_table(id)`。
在同样的隔离密钥环环境置 `SQARVO_MCP_DDL_GUARD_REJECTION_FIXTURE=1`，运行
`cargo test --locked -p sqarvo-mcp --test shared_access ddl_mariadb_hidden_dependency`。
测试结束丢弃夹具。MCP 工具测试中的合成数据库账户与权限仅用于该回环实例。

### SchemaService 实库与重启

使用本机回环的专用 MariaDB 11.8.6 测试实例，由本地管理员加载
[`mariadb_s26_schema_fixture.sql`](mariadb_s26_schema_fixture.sql)，使两个规范测试库与合成账号独立于其他用例。
以下以测试实例端口 55326、回执代理端口 55327 为例。

```sh
cargo test --locked --manifest-path backend/Cargo.toml -p sqarvo-rpc-server \
  --test schema_contract --test grpc_schema_e2e
SQARVO_S26_MARIADB_PORT=55326 cargo test --locked --manifest-path backend/Cargo.toml \
  -p sqarvo-driver-mariadb --test schema_service
cargo build --locked --manifest-path backend/Cargo.toml -p sqarvo-backend-service
python3 tests/integration/mcp_mariadb_terminal_proxy.py --ddl --upstream-port 55326 --listen-port 55327
```

代理运行期间在独立终端执行。测试关闭并重新启动专用伴生进程，复用本次测试的私有本地数据目录。
S26 重启用例由回执代理丢弃合成表 `ddl_ack_unknown` 的建表成功应答。

```sh
SQARVO_SCHEMA_TEST_BACKEND="$PWD/backend/target/debug/sqarvo-backend" \
  SQARVO_SCHEMA_MARIA_PORT=55326 SQARVO_SCHEMA_PROXY_PORT=55327 \
  cargo test --locked --manifest-path backend/Cargo.toml -p sqarvo-rpc-server \
  --test grpc_schema_e2e mariadb_real_partial_loss_and_process_restart_recovery -- --ignored
```

### S29 现存表 DDL

在专用 MariaDB 11.8.6 实例运行驱动验证。测试通过回环使用该测试实例的本地管理员准备
合成库、表和权限，并用独立连接回读结构和行数据。测试环境需要允许该合成管理员无密码连接。
不要与同时创建用户视图、触发器、例程或事件的测试共享实例。

```sh
SQARVO_S29_MARIADB_PORT=55326 cargo test --locked --manifest-path backend/Cargo.toml \
  -p sqarvo-driver-mariadb --test schema_existing
SQARVO_S29_MARIADB_PORT=55326 SQARVO_S29_MARIADB_PROXY_PORT=55327 \
  cargo test --locked --manifest-path backend/Cargo.toml -p sqarvo-driver-mariadb \
  --test schema_existing lost_existing_table_ddl_acknowledgment_reports_unknown -- --ignored
```

第二条命令复用上文的 `--ddl` 代理，丢弃合成表 `s29_alter_ack_unknown` 的
`ALTER TABLE` 成功应答，验证同一操作不被重放并独立读取新增字段。
