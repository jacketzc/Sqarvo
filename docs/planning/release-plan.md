# 发布计划

- 本文件定义版本范围与退出标准；阶段与依赖见 [development-plan.md](development-plan.md)。
- 0.2 线以 `0.2.x` 增量交付，已使用 `0.2.3.x` 四段号交付补丁。兼容策略见文末
  「兼容与弃用」。
- **不承诺发布日期**；版本以能力与质量门槛为准。
- 版本与阶段的对应关系由 [milestones.md](milestones.md) 维护（M0–M8 ↔ S0–S8 ↔ v0.x）；
  本文件只定义每个版本的范围与退出标准。

## 版本概览

| 版本 | 主题 | 包含能力 | 不包含 |
|---|---|---|---|
| v0.1 | 基础架构与数据库连接（后端） | 本地 IPC + token、gRPC 契约、Driver SPI、SQLite 连接/执行/分批/取消 | 前端可用界面、网络数据库（MariaDB/PostgreSQL）、元数据浏览、事务 UI |
| v0.2 | SQL 编辑器与查询结果 | Linux 前端接入（握手、连接对话框、SQL 执行/取消/结果虚拟化）；凭据存储（Linux Secret Service）；MariaDB 驱动 | 数据编辑、对象管理、导入导出 |
| v0.2.1 | 数据浏览与编辑 | 表数据浏览、安全编辑、事务控制与状态展示 | 对象管理、结构对比、ER 图 |
| v0.2.2 | 数据库对象管理 | 对象树、列信息、DDL 查看、对象搜索 | 导入导出、结构同步 |
| v0.2.3 | 工作区 UI 重构 | 六区域外壳、多连接对象树、标签工作区（一标签一会话）、表格排序/筛选/分页、对象信息面板、导出当前结果 CSV | 导入、结构对比与迁移脚本、整表导出、语法高亮 |
| v0.2.3.3 | Linux 工作区与本地后端硬化 | Linux amd64 桌面、伴生后端及 MCP，支持 SQLite 与 MariaDB | PostgreSQL、Windows/macOS 前端、远程 Sqarvo 服务、数据导入和结构对比 |
| v0.2.3.5 | Linux 多数据库候选 | MariaDB、SQLite、MySQL、PostgreSQL、SQL Server，详见[本版支持矩阵](../releases/v0.2.3.5.md#数据库支持矩阵) | PostgreSQL 受管 DDL 及专属回执恢复、Oracle 产品接入 |
| v0.2.4 | 多驱动与主线硬化 | Active 前端、多驱动（SQLite/MariaDB/PostgreSQL）、性能与安全验收、打包 | 远程后端、团队协作 |
| v0.2.5 | 导入导出与结构管理 | CSV/JSON/SQL 导入导出、结构对比与迁移脚本 | ER 图、数据同步 |

> 版本内容会随需求评审调整；调整必须同步 `roadmap.md`、`milestones.md` 与本文件。

## 各版本退出标准

### v0.1

- M0、M1、M2 完成；
- 后端可通过真实 gRPC 客户端连接 SQLite 并完成执行、分批、取消、关闭；
- 所有检查（fmt/clippy/test/doc）通过；
- 明确声明「无前端、无网络数据库支持」。

完成记录（2026-11-04，Linux）：以上四条全部满足。`cargo test` 95 通过，
`fmt --check` / `clippy -D warnings` / release 构建通过，CI 作业 41786163030 成功，
真实二进制运行的权限、日志脱敏与退出清理已实测。发布说明见
[v0.1](../releases/v0.1.md)。

### v0.2

- 至少一个平台前端可启动后端、完成 token 握手并执行 SQL；
- MariaDB 驱动通过 testkit；
- 凭据存储可用且缺失时明确报错；
- 结果集虚拟化与分批拉取在 10 万行场景可用（有基准记录）。

完成记录（2026-11-04，Linux）：以上四条全部满足，逐条证据如下。范围仅 Linux 前端；
Windows / macOS 前端仍是窗口骨架，未构建、未验证。

| 退出标准 | 证据 |
|---|---|
| 至少一个平台前端可启动后端、完成 token 握手并执行 SQL | Linux 前端（GTK4）：PR #36 / `d4d278d`（握手与进程生命周期，CI run `41809894166`）、PR #37 / `409dcbb`（连接对话框与凭据写入，run `41811993419`）、PR #38 / `835373f`（执行/取消/虚拟化，run `41815806079`）；`cd frontend/linux && cargo test` → 66 通过；真实 MariaDB 上的 SQL 执行历史证据来自 10 万行 / 200 列基准及 `--qa-sql-file` / `--qa-execute`。历史记录和现行隔离用例分别见 [Linux 基准与历史证据](../../frontend/linux/README.md#基准与历史证据)和 [Linux 验证](../../frontend/linux/README.md#验证) |
| MariaDB 驱动通过 testkit | `SQARVO_MARIADB_URL=… cargo test -p sqarvo-driver-mariadb --test integration` → 21 通过，含 `driver_passes_testkit_smoke` 与 `driver_passes_testkit_invariants`（五项不变量） |
| 凭据存储可用且缺失时明确报错 | `cargo test -p sqarvo-local-store`（33 单测 + 4 集成）、`cargo test -p sqarvo-rpc-server --test grpc_credential`（11 通过）；缺失 → `credential.not_found`，存储不可用 → `credential.unavailable`，无回退明文路径；Windows / macOS 凭据库未实现（装配为不可用） |
| 结果集虚拟化与分批拉取在 10 万行场景可用（有基准记录） | 历史实测：10 万行首批 500 行 953 ms、全量 2808 ms、RSS 191.6 MB；不滚动 3 秒仍 500 行 / 0 批（背压）。完整数值与测量口径见 [v0.2 发布说明](../releases/v0.2.md) |

口径与未验证项：性能数值来自 **debug** 构建（Ryzen 7 8745H / 24.8 GiB），release 构建未测量；
真实 TLS 握手与 MySQL 8.x 兼容性未验证；Windows / macOS 无任何构建或运行验证。
逐条已知限制见 [v0.2 发布说明](../releases/v0.2.md)。

### v0.2.1

- 表数据浏览与编辑可提交/回滚，脏数据可见；
- 事务状态在 UI 中可见，断连时事务被清理；
- 编辑操作的风险提示与只读模式可验证。

完成记录（2026-11-05，Linux）：以上三条全部满足，逐条证据如下。范围仍是 Linux 前端 + 本地后端 +
SQLite / MariaDB 两个驱动；Windows / macOS 前端未构建、未验证。证据基线 main `47da472`
（其后只有发布文档提交 `3796915`，未改任何代码）。

| 退出标准 | 证据 |
|---|---|
| 表数据浏览与编辑可提交/回滚，脏数据可见 | **驱动层**：`cd backend && cargo test -p sqarvo-driver-sqlite --test row_edits` → 10 通过（含 `edits_round_trip_every_scalar_type_bit_for_bit`、`batch_inside_explicit_transaction_uses_savepoint_and_leaves_tx_usable`、`missing_row_and_mismatched_expectation_are_explicit`、`read_only_targets_and_invalid_keys_are_rejected_before_writing`）、`--test table_data` → 9 通过；`SQARVO_MARIADB_URL=… cargo test -p sqarvo-driver-mariadb --test integration` → 48 通过（含 `row_edits_detect_conflicts_and_roll_back_failed_batches`、`row_edits_inside_explicit_transaction_use_savepoint`、`row_edits_preserve_mariadb_types_bit_for_bit`）。**gRPC**：`cargo test -p sqarvo-rpc-server --test grpc_table_data_e2e` → 2 通过（`browse_table_pages_over_grpc_without_duplicates` 轮询翻页无重复行、`apply_row_changes_edits_rows_and_enforces_guards` 含类型化编辑、截断值拒绝、空批次拒绝等 35+ 断言）。**前端（真实后端 + MariaDB `sqarvo_test_48`）**：`sqarvo-desktop --qa-profile … --qa-data-table demo_items --qa-data-edit "2:name:beta-hermes" --qa-data-commit --qa-data-reload` → 日志「提交批次：1 更新 / 0 删除」「行变更已提交：影响 1 行，失败 0 行」「剩余脏行 0」，外部 `SELECT` 复核 id=3 的 name 由 gamma 变为 beta-hermes；回滚：`--qa-data-begin-txn --qa-data-edit "0:name:should-not-persist" --qa-data-rollback --qa-data-reload --qa-auto-confirm-risk` → 「事务已回滚」「事务结束后丢弃 1 行未提交的界面更改」，外部复核 id=1 仍为 alpha-committed。**脏数据可见**：截图 `data-page-dirty-txn.png`（行首红点脏标记、右上「脏行 1 · 待提交 1 条」、「提交更改 (1)」高亮） |
| 事务状态在 UI 中可见，断连时事务被清理 | **UI**：右上徽标四态（自动提交 / 事务中 / 失败态 / 已断开），`data-page-dirty-txn.png` 显示「事务中」高亮、`data-page-readonly.png` 显示「自动提交」。**gRPC**：`cargo test -p sqarvo-rpc-server --test grpc_transactions_e2e` → 8 通过，其中 `disconnect_forces_rollback_and_clears_registry` 断言 `active_count()==0`、`forced_rollback_count()==1`、`cleanup_failure_count()==0`，并用新会话读到 0 行证明驱动侧真回滚。**真实进程**：后端退出日志「会话清理已强制回滚打开的事务 transaction=txn_6585cc8f… reason="后端退出"」（前端 e2e 实际触发；前端日志「断连清理：丢弃 1 行未提交变更，事务由后端回滚」）。**未验证**：前端进程崩溃（gRPC 流断开）不触发自动回滚——会话与传输流解耦，只有显式 `Disconnect` 与后端退出走强制回滚 |
| 编辑操作的风险提示与只读模式可验证 | **风险提示**：>100 行或含删除必须显式确认（`DEFAULT_RISK_CONFIRMATION_ROWS = 100`），服务端以 `table_data.confirmation_required` 兜底；实测不加 `--qa-auto-confirm-risk` 时点「回滚事务」停在确认对话框、事务确实未回滚，加上后才回滚；gRPC e2e 中删除单行弹出确认对话框，确认后影响 1 行。**只读**：无主键表 `demo_notes` → 「已打开 demo_notes：1 行，只读=true（NoPrimaryKey），排序=Unstable，主键=[]」，尝试编辑 → 「编辑失败：只读：该表没有主键…」，三个编辑按钮在代码层被禁用（`frontend/linux/src/data_page.rs:2092-2095`），截图 `data-page-readonly.png`。**服务端拒绝**：`table_data.no_primary_key` / `table_data.read_only` / 会话只读事务写入被拒均有用例（SQLite `read_only_targets_and_invalid_keys_are_rejected_before_writing`、`read_only_transaction_rejects_row_edits`；MariaDB `row_edits_reject_read_only_targets_and_invalid_keys`） |

交付顺序（全部 squash 合并进 main，Issue 已关闭；每个 PR 的两个作业 `后端（Linux）` 与
`MariaDB 集成测试（服务容器）` 均 pass）：

| Issue | 交付物 | PR | squash 提交 | CI run |
|---|---|---|---|---|
| #41 | ADR 0017 + proto + 参数化 SPI 类型 | #50 | `76ce23d` | `41954735456` |
| #42 | SQLite 显式事务 | #51 | `fa2e747` | `41955959769` |
| #43 | MariaDB 显式事务 | #52 | `b24eef9` | `41957364237` |
| #44 | 事务生命周期接线与 `TransactionService` | #53 | `79ae6fd` | `41958744849` |
| #45 | 两驱动元数据最小子集 | #54 | `100f43d` | `41960916141` |
| #46 | 表数据浏览（主键序游标） | #55 | `8775dda` | `41963333169` |
| #47 | 行编辑提交（参数化 DML） | #56 | `cdd3142` | `41965284410` |
| #48 | Linux 数据页 | #57 | `47da472` | `41968317577` |

同日收尾批次（#41–#48 合并后复核发现的工程债，同样逐条关 Issue）：

| Issue | 交付物 | PR | squash 提交 | CI run |
|---|---|---|---|---|
| #59 | `ColumnMeta` 补默认值/字符集/排序规则 + 驱动能力位 `row_editing`/`parameterized_statements` | #64 | `c78d6b6` | `41975329411` |
| #60 | `ReadOnlyReason` 增加「连接只读」，SQLite 只读连接不再误报可编辑 | #63 | `c99a313` | `41975913097` |
| #61 | 表数据写入路径持会话执行锁（校验事务 → 写批次 → 失败态观察同处一锁） | #65 | `afd2827` | `41976832129` |
| #62 | 测试债：逐行失败面板 / 截断列 e2e、失败态徽标、数据页三态截图 | #66 | `b4cc9a1` | `41978029512` |

收尾批次后的基线（main `b4cc9a1`）：`cargo test --workspace` → **408 passed / 0 failed**
（#41–#48 时为 382）；`cd frontend/linux && cargo test` → **98 passed**（原 94）；
fmt 与 clippy 仍干净；`scripts/check-tracking.sh --state all` 仍「失败 0 项，警告 0 项」。

配套基线（证据基线 main `47da472`，Linux；其后的 `3796915` 只改文档）：`cd backend && cargo fmt --all -- --check` 无输出 / exit 0；
`cargo clippy --all-targets -- -D warnings` 无警告 / exit 0；
`SQARVO_MARIADB_URL=… cargo test --workspace` → **382 passed / 0 failed / 0 ignored**（v0.2 基线 219）；
`cd frontend/linux && cargo fmt --all -- --check` exit 0、`cargo test` → **94 passed / 0 failed**
（v0.2 基线 66）；`bash scripts/check-tracking.sh --state all` → 「39 个 Issue：失败 0 项，警告 0 项」。

口径与未验证项：性能数字来自 **debug** 构建（Ryzen 7 8745H / 24.8 GiB），release 构建未测量；
10 万行翻页耗时（SQLite 全表 200 页 100.8 ms、MariaDB 499.0 ms）只是同机观察值，**不是发布承诺**。
真实 TLS 握手、MySQL 8.x、MariaDB < 10.6 未验证；Windows / macOS 前端未构建、未运行。
前端进程崩溃（gRPC 流断开）不触发自动回滚；逐行失败面板（`ROW_NOT_FOUND` / `CONFLICT`）只有单元测试，
事务「失败态」徽标未用 e2e 触发，截断列禁编只有代码判定 + 单元测试，数据页 Loading / Empty / Error
三态未逐态截图。本版**不包含**插入新行、对象树全量、DDL 查看、导入导出与非主键排序。
逐条已知限制与问题清单见 [v0.2.1 发布说明](../releases/v0.2.1.md)。

### v0.2.2

范围（对应 Issue #81–#90）：对象树上层与跨库、DDL 查看、对象搜索、插入新行，以及 Linux 前端的对象树/DDL 面板/列面板/插入行/隔离级别入口。

- 对象树可逐层展开且分页稳定：两驱动下库（SQLite 为 `main`/`temp`）、表、视图、索引可取；
  翻页无重复无遗漏；**不支持的层级必须显式报错，不得返回空列表冒充**。
- DDL 可查看且来源可信：表/视图/索引的 DDL 可取，`exact` 标志与真实来源一致
  （数据库原文为 true，客户端拼装为 false）；权限不足、对象不存在、不支持的对象种类各有明确错误码；
  `GetDdl` 必须与并发写入串行（纳入会话执行锁）。
- 对象搜索可用：按名称片段搜索，大小写差异在文档中写清，`%`/`_` 正确转义；
  结果分页与非过滤列表共用同一套 token 语义，换过滤条件后旧 token 被拒。
- 插入行可用且安全：自增主键、显式主键、全默认值三条路径正确；唯一冲突与 NOT NULL 无默认值有明确错误码；
  批量插入的原子性与现有行编辑一致；**值一律参数化绑定，有 grep 证据证明无字符串拼接**。
- Linux 前端闭环：能用界面完成「展开对象树 → 查看 DDL → 搜索对象 → 插入一行」，
  并有 `--qa-*` 无人值守证据与 GTK 自渲染截图。

完成记录（2026-11-06，Linux）：以上五条全部满足，逐条证据如下。范围仍是 Linux 前端 + 本地后端 +
SQLite / MariaDB 两个驱动；Windows / macOS 前端未构建、未验证。证据基线 main `ca0df3c`（#89 的合并提交 `9f3d2ce` 之后又合入三个发布前修正：
`9f7fec8` 修正 `query_id` 前缀注释、`43a18e5` 让 MariaDB 分页用例在共享库并发变更时重试更稳、
`ca0df3c` 修正 `ListNodesRequest.parent` 注释；三者都不改协议字段与错误码语义）。

| 退出标准 | 证据 |
|---|---|
| 对象树可逐层展开且分页稳定 | **SQLite**：`cargo test -p sqarvo-driver-sqlite --test metadata_hierarchy` → 8 通过（含 `nodes_from_another_database_round_trip_to_columns_and_primary_key`、`catalog_names_with_quotes_spaces_and_cjk_are_quoted`、`mixed_kinds_with_duplicate_names_page_without_gaps`）；`--test metadata` → 13 通过。**MariaDB**：`SQARVO_MARIADB_URL=… cargo test -p sqarvo-driver-mariadb --test integration` → 69 通过，含 `metadata_catalog_layer_lists_every_visible_database`、`metadata_catalog_children_are_scoped_to_that_database`、`metadata_table_children_include_columns_indexes_and_triggers`、`metadata_hierarchy_pagination_has_no_duplicates_or_gaps`。**前端（真机 UI）**：SQLite `--qa-tree-expand main` → 日志「level=2 main 返回 4 条（耗时 2 ms，累计 4 条，has_more=false）」，打开 `orders` 后「已打开 orders：2 行…主键=["id"]」，断言 `health=Ready`、`selected=orders`；MariaDB `--qa-tree-expand sqarvo_test_90` 同一路径 exit 0（截图 `90-tree-ddl.png`、`90-tree-ddl-mariadb.png`）。**口径**：schema 层两个数据库都不存在，显式 `capability.unsupported`；MariaDB 受限账号无法区分「库不存在 / 无权限」 |
| DDL 可查看且来源可信 | **SQLite**：`--test metadata` 的 5 个 `ddl_*` 用例通过（`ddl_returns_sqlite_master_text_verbatim`、`ddl_is_not_truncated_at_cell_limits`、`ddl_reads_attached_database_by_catalog` 等）；`sqlite_autoindex_*` 无原文 → `capability.unsupported`。**MariaDB**：集成 69 通过中含 `metadata_ddl_returns_show_create_table_text`、`metadata_ddl_picks_the_ddl_column_for_views`、`metadata_ddl_supports_sequences`、`metadata_ddl_reports_unsupported_kinds_and_missing_objects`。**执行锁**：`cargo test -p sqarvo-rpc-server --test grpc_session_locks_e2e` → 8 通过，含 `ddl_holds_lock_against_apply`、`ddl_waits_for_apply`。**gRPC**：`--test grpc_metadata_e2e` → 1 通过（断言 `exact=true`、`source=DDL_SOURCE_DATABASE`、正文以 `CREATE TABLE` 开头）。**前端**：两驱动均以 `--qa-tree-ddl` 打开面板并断言 `provenance=原文 / state=ready / copy=on`；日志「exact=true，source_detail=sqlite_master.sql（数据库 main，对象种类 table）」与「source_detail=SHOW CREATE TABLE（sqarvo_test_90.sqarvo_t_smoke）」（v0.2.3.2 起 `--qa-tree-ddl` 已移除，DDL 改在信息面板 `[DDL]` 页；v0.2.3.3 起面板只留正文，`provenance` / `detail_contains` / `copy` 断言随控件删除，等价断言改为 `state=ready` + `contains=CREATE TABLE`） |
| 对象搜索可用 | **SQLite**：`cargo test -p sqarvo-driver-sqlite --test metadata_filter` → 13 通过 / 1 ignored（`underscore_is_a_literal_not_a_wildcard`、`filter_applies_before_the_page_is_cut`、`changing_the_filter_rejects_the_old_token` 等）。**MariaDB**：`--test metadata_filter` → 9 通过 / 1 ignored（含 `permission_denied_is_not_reported_as_an_empty_search`、`changing_the_filter_rejects_the_old_token`）。**前端**：`--qa-tree-search ord` → 日志「搜索「ord」返回 3 个结果」「跳转成功：main.order_items」，断言 `search=results`、`first=order_items`、`selected=order_items`、`page=tree`（截图 `90-search-jump.png`）。**性能**：SQLite 10 万对象 9.3 ms、MariaDB 1 万对象 7.2 ms（均来自 #84 的 release `#[ignore]` 基准，本轮未重跑夹具；MariaDB 10 万未实测） |
| 插入行可用且安全 | **SQLite**：`cargo test -p sqarvo-driver-sqlite --test insert_rows` → 9 通过（自增/显式/复合主键、省略列 vs 显式 NULL、唯一冲突整批回滚、savepoint、类型位级往返、500 行钳制）。**MariaDB**：集成 69 通过中含 8 个 `insert_rows_*`（`insert_rows_return_autoincrement_and_apply_defaults`、`insert_rows_unique_conflict_and_length_error_are_per_row_and_atomic`、`insert_rows_savepoint_keeps_the_outer_transaction_usable` 等）。**gRPC**：`cargo test -p sqarvo-rpc-server --test grpc_insert_rows_e2e` → 2 通过。**参数化**：`grep -rn 'push_str("INSERT\|format!("INSERT' backend/crates/drivers backend/crates/connection` 的生产路径只有 `INSERT INTO … VALUES (?1..?n)` / `DEFAULT VALUES` / `INSERT INTO t () VALUES ()` 模板，其余命中全在 `tests/` 夹具；没有把值拼进 SQL 的路径。**前端（SQLite 真机）**：`--qa-data-insert --qa-data-insert-set code:qa-new-1 --qa-data-insert-null amount --qa-data-commit --qa-data-reload --qa-expect-row code=qa-new-1` → 「整批回滚=false」「新行主键：id=1」，外部 `sqlite3` 复核 1 行、`created_at` 由默认值生成、`amount` 为 NULL；重复写同一 `code` → 「整批回滚=true」「`table_data.unique_violation`」「库里 0 行变化」，外部计数仍为 1（截图 `90-insert-row.png`、`90-insert-rollback.png`） |
| Linux 前端闭环 | 本轮在 SQLite（`/tmp/qa90.db`）上按「展开 `main` → 打开 `orders` → 查看 DDL → 搜索 `ord` → 跳转 `order_items` → 插入一行并回读」跑通四条 `--qa-*` 序列，退出码均为 0，断言读取控件文本；MariaDB 另跑「展开 `sqarvo_test_90` → 打开 `sqarvo_t_smoke` → 查看 DDL」，同样 exit 0。隔离级别卡片（`--qa-isolation-dialog`）在 SQLite 上输出「可用 2 项（默认、可序列化）；禁用 3 项（附原因）」。截图（GTK 自渲染，仓库外）：`~/sqarvo-v022-shots/90-tree-ddl.png`、`90-tree-ddl-mariadb.png`、`90-search-jump.png`、`90-insert-row.png`、`90-insert-rollback.png`、`90-isolation-sqlite.png`。**限制**：Wayland 下无 OS 级截屏与真实指针注入，点击走控件几何 + 同一处理函数；搜索与插入的 UI 闭环只在 SQLite 上跑，MariaDB 的 UI 证据只覆盖对象树/DDL |

交付顺序（全部 squash 合并进 main，Issue 已关闭）：

| Issue | 交付物 | PR | squash 提交 | CI run |
|---|---|---|---|---|
| #81 | 契约增量（proto + driver-api + 错误码） | #91 | `b59bad7` | `42044516828` |
| #87 | 前端列面板（默认值/字符集/排序规则） | #92 | `bcb12c4` | `42047837242` |
| #82 | 上层层级与跨库浏览 | #94 | `43373e7` | `42049499508` |
| #85 | 插入新行（两驱动 + gRPC） | #93 | `8c7316b` | `42050177579` |
| #83 | DDL 查看（两驱动 + 执行锁） | #95 | `0a8e21f` | `42052752392` |
| #84 | 对象搜索与过滤下推 | #96 | `8e7c661` | `42059959553` |
| #86 | 前端对象树、搜索与 DDL 面板 | #98 | `a6008c1` | `42063985353` |
| #88 | 前端插入行与隔离级别入口 | #97 | `a59d78d` | `42065190556`（MariaDB 作业失败，见下） |
| #89 | 前端在途批次登记与取消提交 | #99 | `9f3d2ce` | `42067912917` |

> #88 的合并提交 run `42065190556`：`后端（Linux）` 与 `前端（Linux）` 作业 success，
> `MariaDB 集成测试（服务容器）` 作业 1 例失败——`metadata_lists_tables_and_views_with_stable_pagination`
> 翻页时得到 `config.invalid`「分页 token 超出数据范围」（68 passed / 1 failed）；该提交未重跑。
> 随后合入的 #89 合并提交 run `42067912917` 三个作业全绿；本轮本地在同一测试库复跑 `--test integration`
> 69 通过，失败未复现。原因已定位为：集成用例并行执行时共用同一个库，其它用例在翻页途中 `CREATE`/`DROP`
> 对象，会把「根节点列表」的分页窗口打脏；实现此时可能返回 `metadata.snapshot_changed`，也可能因为旧
> offset 已越过新长度而返回 `config.invalid`「分页 token 超出数据范围」。
> **发布前修正 `43a18e5`（PR #101）**：只改测试的重试策略（5 → 20 次、间隔 50 ms，并把上述两种「需要重读」
> 的结果都视为窗口不干净），本地连续跑 3 次均 69/69 通过；产品侧错误码语义**未改**——「集合变小且 offset
> 越界」到底该报哪个码仍无定论，留给后续版本收敛（见「口径与未验证项」）。

配套基线（2026-11-06，Linux，证据基线 main `ca0df3c`）：`cd backend && cargo fmt --all -- --check` → exit 0；
`cargo clippy --all-targets -- -D warnings` → 0 warning；
`SQARVO_MARIADB_URL='mysql://sqarvo_test:***@127.0.0.1:53306/sqarvo_test_90' cargo test --workspace`
→ **539 passed / 0 failed / 2 ignored**（54 个测试块；基线 v0.2.1 为 382，v0.2.2 前的 #84 已是 539）；
MariaDB 集成 **69 passed**，日志中「跳过：未设置 SQARVO_MARIADB_URL」出现 **0** 次；
`cd frontend/linux && cargo fmt --all -- --check` exit 0、`cargo clippy --all-targets -- -D warnings` 0 warning、
`cargo test` → **192 passed / 0 failed**（v0.2.1 基线 94）；
`bash scripts/check-tracking.sh --state all` → 「60 个 Issue：失败 0 项，警告 0 项」。

口径与未验证项：

- **TLS 已逐档实测（2026-11-06，#106）；证书档的两处实现已按 ADR 0020 收敛**：在
  `mariadb:11.4` 测试容器上完成了 `disabled` / `preferred` / `required` / `verify-ca` /
  `verify-full` 五档真实握手（判据是会话变量 `Ssl_cipher`），并验证了 `preferred` 对无 TLS
  监听端的回退与 `mariadb.tls_fallback` 告警；`verify-ca` 因上游 `mysql_async` 的错误字符串
  匹配拿不到「只校链、不校名」，按 **ADR 0020 归一化为 `verify-full`** 并以驱动能力位
  `tls_verify_ca_chain_only` 声明（MariaDB 为 `false`，前端据此在连接对话框标注）；证书失败
  文案（主机名不匹配 / 证书不受信或已失效 / 其他 TLS 错误三档）与 `required` 的错误分类
  （`Internal` → `Unavailable`）同批修正。客户端证书（双向 TLS）与 MySQL 8.x 仍未验证。
  证据见 [`docs/database/mariadb.md`](../database/mariadb.md)「TLS 逐档验证」与发布说明
  已知限制第 20 条（该条现按 ADR 0020 定为设计决定；发布说明 append-only，正文不改）。
- **release 构建性能已补测（2026-11-06，#105）**：冷启动、空闲内存、10 万行与 200 列宽表四组
  场景均有 release 数值并与 debug 对照（见发布说明「性能实测（release 构建）」）；宽表内存
  偏高仍未定位，估算字节不含 GTK 渲染开销。
- **Windows / macOS 前端仍是窗口骨架**：未接后端、未构建、未运行验证、CI 无对应作业。
- **MariaDB 10 万对象搜索未实测**：只跑 1 万对象（7.18 ms，release）；SQLite 10 万表为 9.28 ms。数据库侧建表夹具成本高（MariaDB 约 41 ms/张），不作为发布承诺。
- **无权限（`metadata.permission_denied`）的前端真实场景未跑**：测试账号权限过全，只有前端单测与驱动集成用例（MariaDB 侧用测试账号读 `mysql` 库）。
- **自增列在 UI 只能「默认留空 + 说明」**：契约缺 `ColumnMeta.auto_increment`，无法禁止用户显式填写自增值（数据库仍会接受）。
- **插入成功后省略列不回读真实值**：协议没有「按主键回读单行」RPC，界面显示「数据库生成」，需手动刷新。
- **前端截图是 GTK 自渲染**：Wayland 下不是 OS 级截屏，也没有真实指针注入；点击取证走控件几何与同一处理函数。
- **取消提交（#89）本轮未重跑**：其取消语义的证据来自 #89 的日志与截图（`CancelRowChanges` 往返、`executed_changes=128 < 500`、外部 SQL 0 行变化），不计入本轮独立复跑。
- **搜索范围**：Linux 只搜当前库根层、只展示首页 500 条；`contains` 与 `exact` 的大小写语义不对称（跟随数据库）。
- **仍不支持**：跨库表数据浏览/行编辑（元数据可跨库）、MariaDB 索引/触发器 DDL、`InsertRows` 批次取消、`Snapshot` 隔离级别、schema 层。
- **分页 token 的边界错误码未定口径**：对象集合变小、旧 offset 同时越界时，当前实现返回 `config.invalid`（「分页 token 超出数据范围」）而不是 `metadata.snapshot_changed`；两者对客户端都意味着「从第一页重读」，但语义不同。改它会影响既有用例与文档，需要先定口径，本版不动。
- 逐条已知限制见 [v0.2.2 发布说明](../releases/v0.2.2.md)。

### v0.2.3

范围（M7，界面结构见 [workspace-model.md](../ui-specification/workspace-model.md)，
决策见 ADR 0021–0023）：

- 工作区结构就位：外壳、主工具条、对象树、标签工作区、状态栏、信息面板六区域在
  1200×800 下可见且可拖拽，无控件裁切；三端映射按 ADR 0023 记录；
- 多连接与多标签可用：对象树并列多个连接并按种类分组；表数据标签与查询标签各自持有
  独立会话（ADR 0021），关闭脏标签有三选，超限有明确错误；
- 表格浏览可用于日常：行号列、类型行、多选、列显隐、筛选与排序面板、offset 分页器
  与总数三态（ADR 0022），翻页不再依赖滚动到底；
- 信息面板按选中对象切换（连接 / 库 / 表），表与视图可在面板内切 DDL 与表信息；
- 导出当前结果或当前页为 CSV：流式写出、路径校验、默认不覆盖，10 万行有基准记录；
- 未实现能力在界面显式禁用并说明（导入、结构对比、ER 图、Functions/Queries 分组）。

退出标准：

- 六区域在 1200×800 与 960×640 两档下无裁切，键盘可走完「树 → 标签 → 表格 → 面板」；
- 关闭有脏行的标签会进入三选，选择取消时标签与会话都不被销毁；
- 超过标签上限时新建被拒绝并有可读原因（含上限与关闭建议）；
- 排序/筛选的列名走白名单校验，值全部参数化绑定（有 grep 证据证明无拼接）；
- 总数在 `ESTIMATE` 时界面标注「约」，不得显示为精确值；
- 导出中途取消后不产生半截文件，路径穿越与覆盖未确认均被拒绝，有测试；
- 一标签一会话的证据：两个标签的事务互不可见（一个提交前后，另一个读到旧值），有记录；
- 证据为 `--qa-*` 无人值守序列 + GTK 自渲染截图，不得用描述代替。

完成记录（2026-11-07，Linux，证据基线 `a74ca8f`）：以上 8 条全部满足，发布说明见
[v0.2.3](../releases/v0.2.3.md)。

| 退出标准 | 证据 |
|---|---|
| 六区域 1200×800 / 960×640 两档无裁切 | `--qa-layout-audit` 两档各 19 项 0 超限；折叠省 280px 有反证截图 |
| 键盘可走完「树 → 标签 → 表格 → 面板」 | 验收链的焦点断言（`win.focus-search` 经产品动作）+ 各控件 Tab 顺序；完整屏幕阅读器验证未做 |
| 关闭有脏行标签进入三选，取消不销毁 | 关标签三选：选「取消」后标签 2 / 会话 2 保留；选「放弃」后 1/1 |
| 超限拒绝并给出可读原因 | 第 9 个标签被拒：「标签上限 8 个（当前已开 8 个）：请先关闭一个标签再新建」 |
| 排序/筛选列名白名单 + 值全参数化 | 两驱动在发 SQL 前 `config.invalid`（有用例）；共享 testkit 不变量 #112 |
| 总数 ESTIMATE 标「约」 | MariaDB 25 万行「约 250149 行」；计数超时「未统计（超出计数预算）」 |
| 导出取消不留半截、路径穿越与未确认覆盖被拒 | 取消后目标不存在、无 `.sqarvo-tmp`；`../` 被拒；`RENAME_NOREPLACE` |
| 一标签一会话：两标签事务互不可见 | A 标签事务内 `name=txn-locked`，B 读到已提交值；A 回滚后 B 不变 |
| 证据为 `--qa-*` + 自渲染截图 | `scripts/v023-acceptance.sh` 86 项断言全过（两库各一遍），证据目录在仓库外 |

配套基线（2026-11-07）：backend `cargo test --workspace`（带 DSN）**619 passed / 0 failed / 2 ignored**；
frontend `cargo test` **311 passed / 0 failed / 1 ignored**；`fmt --check` 与 `clippy -D warnings` 均通过；
CI（`a74ca8f`）三作业 success；`scripts/check-tracking.sh --state all` 无失败无警告。

口径与未验证项（本版开始时如实记录，发布时更新）：

- Windows / macOS 前端仍是窗口骨架，本版只提供映射口径，不提供实现与验证；
- 对象详情中的字符集、表大小、行数估计未实现（需 `DescribeNode`，REQ-META-006）；
- 大 offset 跳转不提供；跨页重复/漏行是 offset 分页的固有属性，界面只提示不修复；
- SQLite 多会话的写冲突靠 `busy_timeout` 兜底，不做 WAL 自动切换。

### v0.2.3.3

在 v0.2.3 增量线上交付 Linux SQL 工作区、结果与表数据操作、表和视图设计、整表快照导出、
本地 IPC 稳定性与 MCP 接入。数据库与场景范围见[支持矩阵](#支持矩阵v0233)，新增能力、升级
注意事项和实际验证记录见 [v0.2.3.3 发布说明](../releases/v0.2.3.3.md)。

退出标准沿用本页发布检查清单。按最终候选核对 Linux amd64 包的安装和启动、适用的 SQLite
与 MariaDB 实库、MCP 限制及本地安全回归。Active 前端只包含 Linux，后端与 MCP 的
跨操作系统验证按影响独立记录。未执行的环境或数据库版本保留未验证状态。

### v0.2.4

- Active 前端构建、安装与基本查询流程可用（每个 Active 平台有验证记录）；
- 三驱动能力矩阵完成，未支持项明确标注；
- 冷启动、空闲内存、大结果集基准数据入库；
- 安全清单（凭据、日志、IPC、错误信息、路径）全部通过；
- 无 P0/P1 未解决缺陷；已知限制写入发布说明。

### v0.2.5

范围（M8，原 v0.2.3 的范围整体顺延）：

- 导入导出流式处理，路径校验与覆盖保护；
- 结构对比只生成脚本、不自动执行；
- 大文件场景有内存上限与错误处理。

退出标准：

- 10 万行 CSV 导入与导出在内存上限内完成，有基准记录，不一次性读入内存；
- 导入/导出中途取消生效，临时文件与游标被清理；
- 路径穿越、覆盖已有文件、超过大小上限三类输入均被明确拒绝，并有测试；
- 结构对比只产出脚本，任何代码路径都不会自动执行 DDL；
- 不支持参数化执行的驱动返回 `capability.unsupported`，不静默降级。

## 发布检查清单

每次发布前逐项确认，结果写入 PR 或发布说明：

1. `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test` 通过；
2. 目标平台完成真实构建与启动验证（无法验证的平台明确标注）；
3. **UI 行为同步门禁**：`scripts/check-ui-sync.sh release-check --release <版本> --full` 通过。每个 [Active 前端](../../frontend/platforms.toml)的 `active` / `deprecated` 组件都是 `done`，或 `na` / `blocked` 已说明；该版本要删的组件已清干净。
   未通过时不得发版，除非按 AGENTS.md §14.4 在发布说明里列出「未同步的 UI 行为」并取得维护者批准；
4. `docs/product/requirements.md` 的状态列与实现一致；
5. 支持矩阵（数据库 × 能力）更新，未支持项写明错误语义；
6. 安全复核：日志无 token/密码、端点权限符合[本地 IPC 规范](../architecture/local-ipc.md)、IPC 仅本机、错误信息无敏感内容；
7. 升级/兼容：proto 无破坏性变更，或有主版本升级说明；
8. 打包产物与安装步骤在干净环境验证；
9. 发布说明包含：新增能力、行为变化、已知限制、升级注意事项。

## 支持矩阵（v0.2.3.3）

源码基线为 `a8301acd`。下表记录实现范围和已有证据所覆盖的版本，候选的运行结果单独见
[发布说明](../releases/v0.2.3.3.md#验证记录)。

| 能力 | SQLite | MariaDB |
|---|---|---|
| 驱动版本与基础集成 | 描述符最低 3.35.0；Linux CI 和集成测试用 Cargo 构建的 bundled SQLite。外部系统库及最低版本需独立取证。 | 描述符声明 10.6–11.4。常规 CI 使用 `mariadb:11.4`，历史类型映射与基础集成覆盖 11.4.13。10.6（含声明下限）无实测证据。11.8.6 仅有下列特定路径的证据。MySQL 8.x 未验证。 |
| 连接和凭据 | 本地文件、可选只读连接。 | 网络连接和系统凭据库。11.4 的历史 TLS 握手、回退与主机名校验见[驱动文档](../database/mariadb.md)。`verify-ca` 按 `verify-full` 执行，双向 TLS 未验证。 |
| 查询、元数据和原生 DDL | 单语句分批及有界多语句结果，表、视图、列、主键、索引与触发器等元数据。独立 schema 层和无原文的自动索引 DDL 返回 `capability.unsupported`。 | 单语句分批及有界多语句结果，支持列、主键、索引等元数据。表、视图、序列、函数、过程与触发器可通过 `SHOW CREATE` 读取数据库原文，受账号权限约束。独立 schema 层返回 `capability.unsupported`，索引单独请求 DDL 返回 `metadata.object_kind_unsupported`，索引定义可在所属表的 DDL 中查看。 |
| 表数据浏览、编辑和整表导出 | 支持分页筛选、行编辑、插入、显式事务。无主键浏览为只读，整表快照要求具有稳定主键的普通表。 | 支持分页筛选、行编辑、插入、显式事务。无主键浏览为只读，整表快照要求能够证明稳定顺序的 InnoDB 基表。 |
| 桌面结构管理 | 支持持久主库中的受控表和普通视图操作；既有证据使用 bundled SQLite 3.54.1。 | 既有结构设计与有界视图预览证据使用 11.8.6。按实际对象、角色、原生权限及锁决定资格，普通视图修改仍有乐观检查窗口。 |
| MCP | 结构发现、单条只读查询与原生计划；按授权支持结构化 DML、显式事务和普通文件主库的受控 DDL。 | 结构发现、单条只读查询与原生计划。普通实例可按权限独立插入、建表和添加受限普通列。更新、删除和显式写事务需要受管 DML 部署；其余受控 DDL 需要独立的 11.8.6 受管部署。 |

PostgreSQL 驱动尚未注册，`Connect` 和 `TestConnection` 返回 `driver.not_found`。
驱动细节见 [SQLite](../database/sqlite.md) 与 [MariaDB](../database/mariadb.md)。
整表流与错误语义见 [gRPC 约定](../api/grpc-conventions.md#结果集与分页)，桌面结构能力见
[Driver SPI](../database/driver-spi.md#结构管理)，MCP 授权和部署条件见 [MCP 工具参考](../api/mcp-tools.md)。

## 支持矩阵（v0.2.2）

只填写「已实现并有测试」的能力；未实现的能力必须写明错误语义，不允许空白或「部分支持」。
本表的 SQLite / MariaDB 列按 v0.2.2（main `9f3d2ce`）的代码与测试校正；驱动细节见
`docs/database/sqlite.md`、`docs/database/mariadb.md` 与 `docs/database/driver-spi.md`。

| 能力 | SQLite（v0.1 起；事务 / 元数据 / 表数据自 v0.2.1，对象树 / DDL / 搜索 / 插入自 v0.2.2） | MariaDB（v0.2 新增；事务 / 元数据 / 表数据自 v0.2.1，对象树 / DDL / 搜索 / 插入自 v0.2.2） | PostgreSQL |
|---|---|---|---|
| 连接 / 测试连接 | 已实现并有测试：本地文件、`read_only` 模式、`SELECT sqlite_version()` 作为版本探测 | 已实现并有测试：真实 MariaDB 11.4 连接与测试连接（延迟 + 服务端版本）；5 档 TLS 模式映射，`preferred` 在服务端无 TLS 时回退并给出 `mariadb.tls_fallback` 告警；五档真实握手已于 2026-11-06 逐档实测（#106，判据 `Ssl_cipher`），`verify-ca` 归一化为 `verify-full`（ADR 0020，驱动能力位 `tls_verify_ca_chain_only` 声明，MariaDB 为 `false`） | 未实现：未注册驱动，`Connect` / `TestConnection` 返回 `driver.not_found` |
| 执行 / 分批结果 | 已实现并有测试：单语句、prepared statement 游标分批、服务端批次上限 5000 行 | 已实现并有测试：`execute` 交付摘要 + 首批行，`max_rows` 钳制 `1..=5000`；游标 = 已交付行数、多读一行判 `has_more`、不用 `OFFSET` 重查；游标不匹配 → `mariadb.cursor_invalid`，游标未读完再 `execute` → `mariadb.query_active` | 未实现：`driver.not_found` |
| 类型映射 | 已实现并有测试：NULL/INTEGER/REAL/TEXT/BLOB 按实际存储类映射；NUMERIC 与 DATE/DATETIME 保留原始类型名、不伪造 Decimal 与时间戳；非法 UTF-8 按字节返回 | 已实现并有测试：有/无符号整数、`DECIMAL` 精度与标度（不经 `f64`）、`DATE`/`DATETIME`/`TIMESTAMP`（会话时区语义、0–6 位微秒）、`TIME`、`BIT`、`ENUM`/`SET`、`YEAR`、TEXT/BLOB 系列、`JSON`→`Text`（longtext 别名，不声明原生 JSON）；零日期与超范围 `TIME` 为值级 `Unsupported`，保留原始文本 | 未实现：`driver.not_found` |
| 大字段截断 | 已实现并有测试：单格 64 KiB、文本按字符边界截断并置 `truncated`；延迟加载未实现 | 已实现并有测试：64 KiB、UTF-8 字符边界回退、恰好等于上限不标记；延迟加载未实现 | 未实现：`driver.not_found` |
| 取消 | 已实现并有测试：`InterruptHandle` 中断、幂等、2 秒内生效 | 已实现并有测试：独立控制连接 `KILL QUERY`、幂等、2 秒内生效；批次之间的取消在下一次 `fetch` 立即返回 `query.cancelled`；`PROCESSLIST` 断言无残留执行 | 未实现：`driver.not_found` |
| 多语句 | 未实现：单语句，第二条语句返回 `capability.unsupported`（ADR 0006） | 未实现：能力声明 `multiple_statements=false`，发送前拒绝，返回 `capability.unsupported`，第二条语句不产生副作用 | 未实现：`driver.not_found` |
| 事务 | 已实现并有测试：`BEGIN IMMEDIATE`（读写）/ `BEGIN DEFERRED` + `PRAGMA query_only`（只读）；表数据写入路径持会话执行锁（#61）；一个会话最多一个事务（重复 `Begin` → `transaction.already_active`），失败态只允许回滚，重复提交/回滚与未知事务 ID 按 ADR 0017 处置；`--test transactions` 9 通过 | 已实现并有测试：`START TRANSACTION [READ ONLY]` / `COMMIT` / `ROLLBACK`；四档隔离级别逐档下发并有 `@@transaction_isolation` 断言，`Snapshot` 明确拒绝；事务中 DDL / `TRUNCATE` 等隐式提交语句**发送前**拒绝（`mariadb.implicit_commit_rejected`）；死锁 → 失败态，断连 → `mariadb.transaction_lost`；集成用例覆盖提交可见、回滚丢弃、断连回滚 | 未实现：`driver.not_found` |
| 元数据（表/视图列表、列、主键、默认值） | 已实现并有测试：`sqlite_master` 的表/视图、`pragma_table_info` 的列与主键（`pk` 即主键内顺序）、默认值四态（无默认 / 默认 NULL / 未求值表达式，SQLite 无列级字符集故留空）；分页 token 带对象名集合指纹，非法 token → `config.invalid`，集合变化 → `metadata.snapshot_changed`；`--test metadata` 13 通过 | 已实现并有测试：`information_schema` 的 `TABLES` / `COLUMNS` / `KEY_COLUMN_USAGE`；原始类型取 `COLUMN_TYPE`（含长度与 `unsigned`）、精度/标度/可空性、默认值、字符集与排序规则；`metadata_*` 集成用例覆盖分页、跨 catalog 拒绝、缺库与缺表分类 | 未实现：`driver.not_found`（请以「对象树」行的层级说明为准） |
| 表数据浏览 / 行编辑 | 已实现并有测试：主键升序 + 不透明游标（禁止 `OFFSET`），`--test table_data` 10 通过；行编辑走参数化 DML + 影响行数核对 + 批内 savepoint，`--test row_edits` 11 通过；无主键表只读（`table_data.no_primary_key`） | 已实现并有测试：同一游标语义与只读态；`row_edits_preserve_mariadb_types_bit_for_bit`（逐类型位级往返）、`row_edits_detect_conflicts_and_roll_back_failed_batches`、`row_edits_inside_explicit_transaction_use_savepoint`、`row_edits_reject_read_only_targets_and_invalid_keys` | 未实现：`driver.not_found` |
| 对象树（逐层展开 / 跨库） | 已实现并有测试：根 = `main` 的表/视图；目录层 `main` / `temp` / `ATTACH`；表 → 列/索引/触发器；视图 → 列；schema / sequence 层显式 `capability.unsupported`；跨库必须显式 catalog；每层按（种类, 名字）分页，`--test metadata_hierarchy` 8 通过、`--test metadata` 13 通过 | 已实现并有测试：database 即 catalog（`SCHEMATA`）；表 → 列/索引（含 `PRIMARY`）/触发器；序列作为叶子（`TABLE_TYPE='SEQUENCE'`）；schema 层显式 `capability.unsupported`；集成 69 通过（含 `metadata_catalog_*` / `metadata_hierarchy_*` 等层级与跨库用例） | 未实现：`driver.not_found` |
| DDL 查看 | 已实现并有测试：表/视图/索引/触发器读 `sqlite_master.sql` 原文（`exact=true`、`source=DDL_SOURCE_DATABASE`）；`sqlite_autoindex_*` 无原文 → `capability.unsupported`；`--test metadata` 含 5 个 `ddl_*` 用例，不截断 | 已实现并有测试：表/视图/序列 `SHOW CREATE` 原文（第 2 列，校验 `CREATE` 前缀）；索引/触发器 → `metadata.object_kind_unsupported`；4 个 `metadata_ddl_*` 集成用例，不截断 | 未实现：`driver.not_found` |
| 对象搜索 | 已实现并有测试：`LIKE … ESCAPE '\'` 下推、`%` / `_` / `\` 字面量；`--test metadata_filter` 13 通过 / 1 ignored；10 万对象 9.3 ms（release，`#[ignore]`，非承诺值） | 已实现并有测试：`LIKE CONCAT('%', ?, '%')` 下推、`Rows_sent` 增量断言；`--test metadata_filter` 9 通过 / 1 ignored；1 万对象 7.2 ms；10 万未实测 | 未实现：`driver.not_found` |
| 插入行 | 已实现并有测试：省略列 / 显式 NULL 区分、自增与复合主键回传、整批原子、`WITHOUT ROWID` 或省略非自增主键 → `capability.unsupported`；`--test insert_rows` 9 通过、`grpc_insert_rows_e2e` 2 通过；批次不可取消 | 已实现并有测试：`LAST_INSERT_ID` 回传、savepoint 原子性、唯一冲突 / NOT NULL 逐行码；8 个 `insert_rows_*` 集成用例；批次不可取消 | 未实现：`driver.not_found` |

> 驱动能力位（#59）：`ListDrivers` 现在会列出 `row_editing` 与 `parameterized_statements`，两个驱动均为 true 且有断言；未实现能力的驱动不会出现这两项。

> TLS 说明：五档模式已于 2026-11-06 在 `mariadb:11.4` 测试容器上逐档实测（#106，
> `cargo test -p sqarvo-driver-mariadb --test tls_handshake`，判据是会话变量 `Ssl_cipher`），
> 含 `preferred` 对无 TLS 监听端的回退告警。**`verify-ca` 归一化为 `verify-full`**（ADR 0020）：
> 上游 `mysql_async` 0.37.1 用错误字符串匹配判断「只跳过主机名」，参数在 rustls 0.23 下不生效；
> 驱动因此按 `verify-full` 执行并以能力位 `tls_verify_ca_chain_only = false` 显式声明，前端在
> 连接对话框标注「本驱动等同 verify-full」。证书失败文案（三档）与 `required` 的分类
> 已同批修正为 `Unavailable`，发布说明已知限制第 20 条仍按 v0.2.2 发布时的状态记录
> （[`docs/releases/v0.2.2.md`](../releases/v0.2.2.md)，append-only）。
> 客户端证书（双向 TLS）与 MySQL 8.x 兼容性仍未验证（`docs/database/mariadb.md` 未支持清单）。

### 验证方式（v0.2.2）

矩阵中的每一格都能用下列命令复核（TLS 一档见 `--test tls_handshake`，其余按下方命令）：

```bash
cd backend
# SQLite：类型映射、截断、取消、分批、testkit 五项不变量
cargo test -p sqarvo-driver-sqlite
cargo test -p sqarvo-driver-sqlite --test type_mapping
cargo test -p sqarvo-rpc-server --test grpc_sqlite_e2e

# v0.2.1 / v0.2.2：事务、元数据、对象树、DDL、搜索、插入、表数据与行编辑（SQLite，无需外部数据库）
cargo test -p sqarvo-driver-sqlite --test transactions   # 9 通过
cargo test -p sqarvo-driver-sqlite --test metadata       # 13 通过（含 5 个 ddl_*）
cargo test -p sqarvo-driver-sqlite --test metadata_hierarchy  # 8 通过
cargo test -p sqarvo-driver-sqlite --test metadata_filter     # 13 通过 / 1 ignored
cargo test -p sqarvo-driver-sqlite --test insert_rows         # 9 通过
cargo test -p sqarvo-driver-sqlite --test table_data     # 10 通过
cargo test -p sqarvo-driver-sqlite --test row_edits      # 11 通过
cargo test -p sqarvo-rpc-server --test grpc_transactions_e2e  # 8 通过
cargo test -p sqarvo-rpc-server --test grpc_table_data_e2e    # 2 通过
cargo test -p sqarvo-rpc-server --test grpc_metadata_e2e      # 1 通过（含 GetDdl exact/source 断言）
cargo test -p sqarvo-rpc-server --test grpc_session_locks_e2e # 8 通过（含 DDL 执行锁两例）
cargo test -p sqarvo-rpc-server --test grpc_insert_rows_e2e   # 2 通过

# MariaDB：连接/测试连接/分批/取消/错误分类/testkit/事务/元数据/行编辑（需要真实实例）
SQARVO_MARIADB_URL='mysql://sqarvo_test:***@127.0.0.1:53306/sqarvo_test' \
  cargo test -p sqarvo-driver-mariadb --test integration   # 69 通过
SQARVO_MARIADB_URL='mysql://sqarvo_test:***@127.0.0.1:53306/sqarvo_test' \
  cargo test -p sqarvo-driver-mariadb --test metadata_filter  # 9 通过 / 1 ignored

# 凭据：Store/Delete、缺失与不可用语义（内存存储 + 真实 MariaDB）
cargo test -p sqarvo-rpc-server --test grpc_credential
SQARVO_MARIADB_URL='mysql://sqarvo_test:***@127.0.0.1:53306/sqarvo_test' \
  cargo test -p sqarvo-rpc-server --test grpc_mariadb_credentials
```

前端 UI 逻辑单测。对象树、DDL、插入和表数据事务的现行入口见 [Linux 验证](../../frontend/linux/README.md#验证)，旧版取证见 [基准与历史证据](../../frontend/linux/README.md#基准与历史证据)。

```bash
cd frontend/linux && cargo test    # 192 通过
```

CI 对应作业（`.github/workflows/ci.yml`）：`后端（Linux）`（fmt / clippy / `cargo test` /
SQLite 类型映射 / SQLite UDS 端到端）、`MariaDB 集成测试（服务容器）`（断言发现用例数 ≠ 0、
通过数 = 发现数、未进入跳过分支）与 `前端（Linux）`（fmt / clippy / `cargo test`）。
v0.2.2 的 9 个合并提交中 8 个三作业全绿；#88 的合并提交 run `42065190556` 的 MariaDB 作业
1 例失败（见上「交付顺序」脚注）。最后一个 PR #99 → run `42067912917`（squash 提交 `9f3d2ce`）。

## 兼容与弃用

- `0.x` 期间允许破坏性变更，但必须在发布说明中列出迁移方式；
- gRPC 字段编号一旦发布不得复用；删除字段使用 `reserved`；
- 端点文件格式变更必须提升 `protocol_version`，前端需能识别不兼容并提示升级；
- 配置格式变更需要迁移逻辑或明确的手动步骤。
