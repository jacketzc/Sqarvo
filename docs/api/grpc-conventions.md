# gRPC / Protobuf 约定

## 事实来源

`proto/` 下的 `.proto` 文件是前后端契约的唯一事实来源。任何语言绑定必须由构建过程生成，
生成代码不提交、不手工修改。

### Windows C++ 绑定（重写工作线）

使用 VS 2022 Build Tools 的 x64 C++ 工具链、CMake、Ninja 和 vcpkg。
构建脚本要求 MSVC 14.44.35207 和 Windows SDK 10.0.26100.0，导入开发环境时
核对实际版本，任一不匹配即停止。从仓库根目录运行
`./frontend/windows/tools/build-rpc.ps1 -BuildDir <短构建目录> -Configuration Release`。
标准构建按 `frontend/windows/vcpkg.json` 的 baseline 安装依赖，可通过 `-VcpkgRoot`
指定 vcpkg 根目录。离线时可加 `-InstalledDir <预装根目录>`，例如 PoC 的
`build/audit-vcpkg`，只读复用含生成工具的 `x64-windows` 安装。切换依赖来源时使用新的构建目录。
CMake 从当前 `proto/` 生成并编译全部 C++ 消息和服务 stub，产物位于构建目录；
CTest 校验两个元数据请求的事务保护字段编号、缺省兼容和序列化往返。

## 命名与版本

- package 使用 `sqarvo.<domain>.v1`：`sqarvo.common.v1`、`sqarvo.services.v1`；
- 服务按业务域拆分：`SystemService`、`ConnectionService`、`CredentialService`、
  `ConnectionProfileService`、`MetadataService`、`QueryService`、`TransactionService`、
  `TableDataService`、`SchemaService`；
  不要把新操作堆进「万能服务」；
- 不删除或复用已发布的字段编号；删除字段时使用 `reserved`；
- 新增字段必须有合理默认语义（proto3 默认值必须被解释为「未设置」，不能与业务默认值冲突）。

## 类型映射

| Protobuf | 语义 |
|---|---|
| `VALUE_KIND_NULL` | SQL NULL，`value` oneof 为空 |
| `DecimalValue` | `unscaled_value * 10^-scale`，绝不使用 `double` |
| `DateTimeValue` | 本地日期/时间分量（DATE / TIME / DATETIME） |
| `TimestampValue` | UTC 纳秒 + 显示偏移（TIMESTAMPTZ） |
| `ColumnValue.truncated` | 大字段被截断，前端必须提示 |
| `ColumnValue.original_type_name` | 数据库原始类型名，始终保留 |

## 错误语义

- 错误通过 gRPC status 返回：状态码表示分类，`status message` 是**可直接展示**的中文文案；
- 稳定错误码放在 trailing metadata `sqarvo-error-code`，例如 `driver.not_found`、
  `query.limit_reached`、`transaction.failed`、`capability.unsupported`；
- `UNIMPLEMENTED` 表示「该能力尚未实现」，与「执行失败」严格区分；
- 错误信息禁止包含凭据、完整连接串、内部堆栈与私有路径。

凭据相关错误（ADR 0012 / 0015 / 0016）：

| 错误码 | gRPC 状态码 | 含义 |
|---|---|---|
| `credential.not_found` | `NOT_FOUND` | 配置里的引用在系统凭据库中不存在（密码已被用户删除） |
| `credential.unavailable` | `UNAVAILABLE` / `FAILED_PRECONDITION` | 系统凭据库不可用、已锁定或用户拒绝授权；**永不回退明文** |
| `config.invalid` | `INVALID_ARGUMENT` | 引用格式非法，或 `StoreCredential` 提交了空密码 |

`CredentialService.StoreCredential` 是唯一携带数据库密码的 RPC：密码只在请求体内存在，
不得写入日志、错误文案、端点文件或配置；连接配置只保存它返回的 `credential_ref`。

表数据与事务（ADR 0017）：

| 错误码 | gRPC 状态码 | 含义 |
|---|---|---|
| `table_data.no_primary_key` | `FAILED_PRECONDITION` | 表没有主键：无法稳定定位行，编辑被拒绝；浏览仍可用但为只读且无稳定排序 |
| `table_data.read_only` | `FAILED_PRECONDITION` | 目标对象只读（视图、驱动只读模式，或驱动未声明行编辑能力） |
| `table_data.cursor_invalid` | `INVALID_ARGUMENT` | 浏览游标非法、被篡改或与目标表/排序不匹配；**不得**回退到第一页 |
| `table_data.rows_affected_mismatch` | `FAILED_PRECONDITION` | 影响行数与 `expected_rows_affected` 不符（乐观并发冲突） |
| `table_data.row_deleted` | `NOT_FOUND` | 目标行已不存在（已被其它会话删除） |
| `table_data.confirmation_required` | `FAILED_PRECONDITION` | 预计影响行数超过风险阈值（默认 100 行）且请求未带 `acknowledge_risk` |
| `transaction.not_found` | `NOT_FOUND` | 写入指向的事务不存在或已结束；**不得**退化为自动提交 |
| `transaction.already_active` | `ALREADY_EXISTS` | 会话已有打开的事务（一个会话同时最多一个） |
| `transaction.failed` | `FAILED_PRECONDITION` | 事务处于失败态，只能回滚 |

对象树、DDL 与插入行（ADR 0019，v0.2.2）：

| 错误码 | gRPC 状态码 | 含义 |
|---|---|---|
| `metadata.object_not_found` | `NOT_FOUND` | 目标对象不存在（表/视图/索引已删除或名字拼错） |
| `metadata.object_kind_unsupported` | `INVALID_ARGUMENT` | 对象种类不能用于该操作（对列取 DDL、把表当 schema 的父节点）；与「驱动尚未实现该层级」不同 |
| `metadata.permission_denied` | `PERMISSION_DENIED` | 数据库拒绝读取元数据（`information_schema` 里不可见）；**不得**降级成 `object_not_found` |
| `metadata.filter_invalid` | `INVALID_ARGUMENT` | 过滤条件非法：`contains` 与 `exact` 同时给、`kinds` 重复或含 `UNSPECIFIED`、匹配串为空 |
| `table_data.unique_violation` | `ALREADY_EXISTS` | 插入违反唯一约束/主键（逐行，不中断整批） |
| `table_data.not_null_violation` | `INVALID_ARGUMENT` | 显式 NULL 写进 NOT NULL 列 |
| `table_data.not_null_without_default` | `INVALID_ARGUMENT` | 省略 NOT NULL 列且该列没有默认值可兜底 |
| `table_data.column_not_insertable` | `INVALID_ARGUMENT` | 列由数据库生成（`GENERATED ALWAYS` 身份列、计算列）；普通 `AUTO_INCREMENT` 不在此列 |
| `table_data.permission_denied` | `PERMISSION_DENIED` | 缺少 INSERT 权限 |

两条 NOT NULL 错误**不能合并**：`not_null_violation` 的处置是「去掉这一列或改值」，
`not_null_without_default` 的处置是「补一个值」，前端提示必须不同。

「按行失败」与「整批失败」的分工：插入的逐行错误走 `InsertRowResult.error_code`（response 内），
只有**整批无法执行**的情形（无权限、对象不存在、事务不存在、驱动未实现）才用 `Err` 返回上面的码。

`BrowseTable.read_only_reason` 取值（枚举**只追加**，不复用数字、不重排）：

| 取值 | 数值 | 含义 | 前端处置 |
|---|---|---|---|
| `READ_ONLY_REASON_UNSPECIFIED` | 0 | 可编辑（`read_only = false`） | 单元格可进入编辑态 |
| `READ_ONLY_REASON_NO_PRIMARY_KEY` | 1 | 表/视图没有主键，无法稳定定位行；`row_order` 为 `ROW_ORDER_UNSTABLE` | 显示「无主键」文案，禁用编辑 |
| `READ_ONLY_REASON_DRIVER_UNSUPPORTED` | 2 | 驱动未声明行编辑能力（`capability.unsupported`） | 显示「驱动不支持」文案，禁用编辑 |
| `READ_ONLY_REASON_CONNECTION_READ_ONLY` | 3 | 连接以只读方式打开（SQLite `read_only`），写入必被拒 | 显示「连接只读」文案，禁用编辑；提示改用可写连接 |

每条原因都必须有**对应文案**，不能只说「只读」：三种原因的用户处置完全不同（换表 / 换驱动 /
换连接）。前端只翻译服务端给出的枚举，不自行猜测；旧客户端遇到不认识的取值会落到
`UNSPECIFIED`，此时仍以 `read_only = true` 为准禁用编辑，不会显示可编辑。

重复 `Commit` / `Rollback` 是幂等的：对已结束或未知事务返回 `OK`（见 ADR 0017 §3）。
「事务必须存在」的约束落在写入路径（`table_data` 的 `transaction_id`）上。

`RowChangeResult.rows_affected` 的取值（ADR 0017 补记，#68）：

| `outcome` | `rows_affected` | 说明 |
|---|---|---|
| `CHANGE_OUTCOME_APPLIED` | 应用行数（= `expected_rows_affected`） | 唯一算成功的取值 |
| `CHANGE_OUTCOME_CONFLICT` | 驱动**实际**影响的行数，可能 `> 1` | 判定为冲突；`> 1` 表示主键匹配到多行（主键定义损坏/不唯一） |
| `CHANGE_OUTCOME_ROW_NOT_FOUND` | `0` | 该分支的判定条件就是实际影响 0 行 |

`total_rows_affected` = Σ 逐行 `rows_affected`，**包含**冲突行（逐行冲突只改变 `outcome`，
不回滚已执行的 DML）。因此「成功与否」只能看 `outcome`，不能用 `rows_affected` 反推；
前端展示「已提交 N 行 · 失败 M 行」时，N 是驱动实际改动行数，M 是失败条数，两者不互斥。

会话上的事务状态通过既有 `ConnectionService.ListSessions` 暴露（#44）：
`SessionSummary.transaction`（`TransactionStatus`：`transaction_id` / `isolation` /
`read_only` / `state`）在每次读取时现取，未打开事务时为空。该字段与
`TransactionInfo.state` 都是**追加**字段，不改动既有字段号与语义；前端据此展示事务状态，
不需要新增独立 RPC。断连由后端强制回滚，清理结果计入进程内计数并以日志记录。

分类映射（后端 `ErrorCategory` → gRPC code）：

| 分类 | gRPC 状态码 |
|---|---|
| invalid_argument | `INVALID_ARGUMENT` |
| not_found | `NOT_FOUND` |
| already_exists | `ALREADY_EXISTS` |
| failed_precondition | `FAILED_PRECONDITION` |
| unsupported | `UNIMPLEMENTED` |
| unauthenticated | `UNAUTHENTICATED` |
| permission_denied | `PERMISSION_DENIED` |
| resource_exhausted | `RESOURCE_EXHAUSTED` |
| cancelled | `CANCELLED` |
| timeout | `DEADLINE_EXCEEDED` |
| unavailable | `UNAVAILABLE` |
| internal | `INTERNAL` |

## 认证

所有 RPC 必须携带 metadata `x-sqarvo-token`；缺失或错误返回 `UNAUTHENTICATED`。
token 来自私有端点描述文件，各平台权限见 [本地 IPC](../architecture/local-ipc.md#端点描述文件)。

## 结果集与分页

- `QueryService.Execute` 返回语句摘要和第一组结果的首批数据（服务端默认 200 行，单批上限 5000 行）；
- `QueryService.ExecuteScript` 接收最多 1 MiB 的 UTF-8 原生 SQL，在独占的会话执行租约中按数据库语义执行，
  遇错停止并逐行丢弃结果。请求携带已确认的档案 ID、修订和默认库。取得会话租约后，
  服务端核对原生默认库，并在共享档案锁下核对修订与物理连接参数。共享锁涵盖向原生会话非阻塞入队，
  使档案写入与脚本派发有确定的先后顺序。等待执行结果和清理会话时已释放共享锁。
  成功响应只有查询 ID，语句摘要、行和分页令牌均为空。
  SQLite 失败时可返回已完成的语句前缀。MariaDB 完整消费协议响应，存储过程可以产生多组结果，
  因此不以结果组推断语句位置。缺少回执时保留执行范围未知。该新增 RPC 不改变普通 Execute。
- 后续批次通过 `FetchBatch(query_id, statement_index, page_token)` 拉取，token 不透明；
- `ExecuteQueryRequest.timeout_millis` 为执行超时，0 表示由服务端默认策略决定；
- `FetchBatchRequest.statement_index` 标识结果集所属语句。首次领取非首组结果使用空 token，
  有列定义的空结果也需要一次领取。`has_more` 只描述该组，`complete` 确认整轮交付并释放。
- 同一个 `query_id` 的 Cancel 与 Close 都覆盖整个查询。Close 确认驱动释放或游标已不存在。仍登记的查询如果无法访问原会话则返回错误，调用方保持释放守卫。
- `StatementSummary.elapsed_millis`（6 号，#238）是该语句**在数据库连接上执行**的毫秒数：
  从语句下发到该语句终态（结果集首批可读 / update count 已知），逐条分别计时，不含
  IPC、序列化与前端渲染；未知/未测量为 `0`，客户端按「不显示」处理（不得当 0 秒）。
  服务端对真实测量值下限取 1ms（向下取整后非零），因此 `0` 只可能表示未测量；
- 元数据浏览使用 `PageRequest`/`PageInfo`，单页默认 100、上限 500；
- 表数据浏览（`TableDataService.BrowseTable`）默认按主键升序，v0.2.3 起使用 **offset 分页**
  （`offset` / `sort` / `filter` / `include_total`，ADR 0022）；不透明 `page_token` 只保留
  v0.2.2 的 cursor 兼容路径，与 `sort` 或 `offset > 0` 并用返回 `config.invalid`；无主键表返回
  `read_only=true` + `ordering=ROW_ORDER_UNSTABLE`（排序 / 筛选仍可用）；
- 行变更单批上限 500 行，超限由服务端钳制并在响应里给出 `clamped` / `deferred_changes`；
- 不允许通过提高 gRPC message 大小上限来解决大结果集问题。

`TableDataService.ReadTableSnapshot` 流式读取单张基表，用于在线导出。请求须提供原生表名和所属 catalog。服务在原会话的执行锁内使用驱动验证的只读事务。SQLite 要求普通表和稳定主键。MariaDB 只接受 InnoDB 基表，在检查存储引擎前持有表的原生元数据锁，并用 REPEATABLE READ 读取行。请求排序的并列项按主键分开，筛选只作用于行。MariaDB 拒绝无法证明稳定的虚拟生成列参与排序或筛选。请求 DDL 时，第一页附带同一快照下的完整原生定义。

页数据仅为待发布结果。客户端须先收到 `completed`，它确认已读取末页且已释放事务。无主键预览、无法验证的隔离级别或定义，以及预先打开的事务会返回错误。带客户端 UUID 的请求可用 `CancelTableSnapshot` 幂等取消，并保留流读取结算结果。丢弃流也会停止读取。服务为每次原生调用和回滚设置期限。空闲阶段取消后回滚并保留原会话，向显式取消客户端返回稳定错误码 `query.cancelled`。读取或清理未结算时，驱动关闭原物理连接，服务在确认原生连接退出后释放执行锁及导出名额，并从会话注册表移除该会话。流的稳定错误码 `table_data.snapshot_session_retired` 指示客户端应作废原绑定，重连后再试。标准 `BrowseTable` 仍用于数据页浏览。整表 SQL 导出遇到二进制值会停止发布。CSV 的二进制占位格式沿用已加载结果导出规则。

`ReadTableSnapshot` 和 `CancelTableSnapshot` 追加在现有一元 RPC 之后。旧客户端可继续调用原有方法。驱动缺少快照能力时，服务以 `UNIMPLEMENTED` 和 `capability.unsupported` 结束快照流。旧伴生后端缺少该 RPC 时会在流打开前返回 `UNIMPLEMENTED`。两种情况都使整表导出失败并保留目标文件原状。普通浏览继续使用 `BrowseTable`。

## 查询结果的写入证明

- `ExecuteQueryResponse.edit_target` 为可选增量字段。它携带本会话内的限定基表、按结果顺序排列的原始列定义、按数据库顺序排列的完整主键与删除资格。缺字段表示驱动无法验证，包括旧服务端返回的结果。旧客户端忽略新增字段。
- SQLite 使用已准备语句的原生库、表和列来源、`main` 的结构版本与同一连接上的表定义。普通基表须与直接投影匹配。临时、附加库、虚表和含生成列的表保守拒绝。MariaDB 使用结果协议的 schema、org_table、org_name，结合传输相同物理连接上锁定的 InnoDB 表 ID 和原生定义。需可读 `INNODB_SYS_TABLES`（MariaDB 的 PROCESS 权限）。无法证明表身份的实例、账号或存储引擎降级为只读查询结果。
- `ApplyRowChangesRequest.source_query_id` 和 `InsertRowsRequest.source_query_id` 引用该会话最后签发的查询证明。传入后不得回退到普通表浏览的写入语义。缺失该字段保留既有表数据调用。更新和删除分别用 `original_values` 按输出顺序携带有类型的完整原值，使用原始主键定位。基表名、会话、事务代次、游标与命中列不匹配时拒绝。
- 驱动在实际写入事务或保存点内验证结构与行原值。SQLite 使用带存储类型的二进制比较，MariaDB 用 `FOR UPDATE` 保护原值核对与写入。比较冲突的记录保持草稿。插入失败按现有整批回滚语义结算，更新/删除依据明确的逐行回执结算。分先后提交的新增和行变更分别结算。原值比较无法检测改回完全相同值的变化，部分投影的更新只核对可见于该投影的值。

## 对象树与搜索（v0.2.2，ADR 0019）

- `ListNodes` **逐层懒加载**：`parent` 为空表示根（当前连接库的对象）；一次只返回直接子节点，
  禁止一次拉整棵树；
- **目录层怎么请求**（v0.2.2，#82）：`parent.kind = OBJECT_KIND_CATALOG` 且不带名字
  （`catalog` / `schema` / `name` 全空）表示「列出全部 Catalog」；带名字表示展开该目录。
  目录节点的 `catalog` 与 `name` **都**是库名，客户端把节点引用原样回传即可展开。
  ⚠️ 这是本版实现取的读法：冻结的 `ObjectKind` 注释只写了「根 → 表/视图/序列」与
  「CATALOG → 表/视图/序列」，没有给「列出全部 Catalog」的独立表达方式；细节见 PR「待定」；
- **子节点顺序**：先按种类（`ObjectKind` 声明顺序）、再按名字。v0.2.1 的纯字母序不再是契约，
  客户端按原始回执顺序消费 token；Objects 可以对已加载页的合并结果做本地投影和排序。
- Objects 对象页通过 `ListNodesRequest.include_list_metadata` 读取同页批量属性。`ListNodesResponse.list_capabilities` 按作用域声明表属性和统计能力，`ObjectNode.list_metadata` 携带能力范围内的实际返回值。旧客户端默认沿用原来的对象树请求。SQLite 不提供这些表级批量属性。MariaDB 的表属性来自批量目录读取。统计在服务端允许安全读取时提供。MyISAM 报告精确行数，其他引擎的报告值以估算量标记。单个值缺失代表未知，视图条目不使用表统计。
- PostgreSQL SQL 编辑器的后台补全在 `ListNodes` 和 `GetColumns` 请求中设置 `require_no_transaction`。服务端持有会话执行锁检查物理会话的事务状态，只有确认处于事务外才派发元数据读取。旧请求默认沿用现有行为。
- `ConnectResponse.capabilities` 中的 `metadata_functions`、`metadata_procedures`、
  `metadata_triggers` 声明原生目录列表与定义读取能力。MariaDB 声明三项，SQLite 声明触发器。
  目录级列表通过 `filter.kinds` 显式请求这些种类，无种类过滤时保留既有默认列表。
  目录对象按种类和名称扫描快照，驱动只保留请求页。续页对集合变化和过滤条件变化仍使用已有错误语义。
- 层级由 `ObjectKind` + `ObjectRef(catalog, schema, name)` 共同表达，展开规则写在
  `proto/services/v1/metadata.proto` 的 `ObjectKind` 注释里（CATALOG → SCHEMA/TABLE…，
  SCHEMA → TABLE/VIEW/…，TABLE → COLUMN/INDEX/TRIGGER，VIEW → COLUMN，其余为叶子）；
- **跨库/跨 schema 必须显式**：`catalog` / `schema` 为空只表示「该数据库没有这一层」，
  服务端不得隐式切到连接默认库；
- 未实现的层级返回 `capability.unsupported`（`UNIMPLEMENTED`），**不得**返回空列表：
  空列表的唯一含义是「这一层确实没有对象」；
- 过滤字段（`ListNodesRequest.filter`，新增 3 号）：

| 条件 | 表达 | 说明 |
|---|---|---|
| 名称包含 | `filter.name.contains` | `%` / `_` 按字面量匹配（驱动转义），客户端不拼通配符 |
| 名称精确 | `filter.name.exact` | 与 `contains` 互斥（同一 oneof） |
| 种类 | `filter.kinds` | 集合语义，顺序无关；空表示不过滤 |

- 名称与种类取交集；过滤**必须下推**到数据库（SQLite `LIKE ... ESCAPE`、MariaDB
  `information_schema` 的 `LIKE`），不做「全量读进内存再过滤」；
- **大小写敏感性跟随数据库**，契约不提供开关：同一关键词在 SQLite 与 MariaDB 上可能给出不同
  结果，前端不得再叠加一层过滤来「统一」；
- 过滤条件的规范化字符串（`name=<contains|exact>:<原文>` + `kinds=<排序后的种类>`）进入分页
  token 的指纹：换条件后旧 token 必须失效（`config.invalid`），不得拿旧 token 继续翻页；
- **服务端不得静默忽略非空过滤**：驱动未实现下推时返回 `capability.unsupported`。
  #82 起 rpc-server 已把非空 `filter` 接线到 SPI 的 `list_children_filtered`：结构非法的过滤
  （空匹配串、`kinds` 重复或含 `OBJECT_KIND_UNSPECIFIED`、未知枚举值）先报
  `metadata.filter_invalid`；**未实现下推的驱动**（例如将来新增的）返回
  `UNIMPLEMENTED` + `capability.unsupported`，绝不静默返回未过滤列表。两个内置驱动自
  #84 起已下推（SQLite `LIKE ... ESCAPE`、MariaDB `information_schema` 的 `LIKE`）；
- **过滤结果的分页 token** 是 `v2:<offset>:<集合指纹>:<过滤标签>`（不透明字符串，客户端
  只回传）。标签来自 `ObjectFilter::fingerprint_input()` 的规范化字符串：换关键词、换
  `contains`/`exact`、增删 `kinds` 都会让旧 token 报 `config.invalid`（`INVALID_ARGUMENT`），
  客户端必须从第一页重搜；结果集自身变化仍是 `metadata.snapshot_changed`。
  空 `filter` 走与 `list_children` 相同的路径（token 仍是 `v1:`）。

## DDL 查看（v0.2.2，ADR 0019）

`GetDdl(GetDdlRequest) → GetDdlResponse{ddl, exact, source, source_detail, generator_version}`：

| 来源 | `exact` | `source` | `source_detail` | `generator_version` |
|---|---|---|---|---|
| SQLite `sqlite_master.sql` | `true` | `DDL_SOURCE_DATABASE` | 必有，例如 `sqlite_master.sql` | 空 |
| MariaDB `SHOW CREATE TABLE/VIEW/SEQUENCE/FUNCTION/PROCEDURE/TRIGGER` | `true` | `DDL_SOURCE_DATABASE` | 必有，例如 `SHOW CREATE PROCEDURE` | 空 |
| 服务端按元数据拼装 | `false` | `DDL_SOURCE_SYNTHESIZED` | **必有**：说明缺了什么 | **必有**：生成器版本 |

- 不变式：`exact == (source == DDL_SOURCE_DATABASE)`；拼装却说不清来源/版本的结果，rpc-server
  以 `internal.error` 拒绝返回（不能把「看不出是拼装的 DDL」当原文交给用户）；
- `source = DDL_SOURCE_UNSPECIFIED` 表示**未说明**，客户端只能退回看 `exact`，不得假定原文；
- 只有数据库给不出原文时才拼装；能拿到原文就必须给原文（拼装永远有信息损失）；
- **当前驱动实现只返回原文**：`exact` 恒为 `true`，`generator_version` 恒为空。
  拿不到原文的对象（SQLite 隐式索引、MariaDB 索引）
  返回 `metadata.object_kind_unsupported` 或 `capability.unsupported`，**不返回空串、
  不伪造 DDL**——`Ddl::synthesized` 目前只有契约层用例覆盖；
- MariaDB 函数、过程和触发器以目录、种类及名称读原文。列表按服务器权限返回可见对象。
  服务器返回不可见的定义（如仅有 `EXECUTE` 权限时的空值）按 `metadata.permission_denied`
  结算。服务器以不存在回应时保留其 `metadata.object_not_found` 语义。
- **不截断**：`GetDdlResponse` 没有 `truncated` 字段，截断后调用方无法判断（不能截了还说
  `exact = true` 全量），因此 DDL 原样返回。ADR 0007 的 64 KiB 上限只约束单元格；
  实际可用长度由 gRPC 消息上限（tonic 默认 4 MiB）决定，超限时请求失败而非返回半截文本；
- 错误码：对象不存在 → `metadata.object_not_found`（`NOT_FOUND`）；种类不适用
  （例如列、MariaDB 独立索引 DDL）→ `metadata.object_kind_unsupported`（`INVALID_ARGUMENT`）；
  数据库拒绝读取 → `metadata.permission_denied`（`PERMISSION_DENIED`）；
- `GetDdl` 纳入会话执行锁（ADR 0008），与浏览、写入共用同一条物理连接。

## 插入新行（v0.2.2，ADR 0019）

`TableDataService.InsertRows(InsertRowsRequest) → InsertRowsResponse`：

- **单行插入 = `rows` 只有一条**，不另立 RPC：单行与批量必须共用风险阈值与原子性；
- **省略列 ≠ NULL**：不在 `values` 里的列交给数据库默认值（自增、`DEFAULT` 表达式、
  `DEFAULT NULL`）；`VALUE_KIND_NULL` 是显式写 SQL NULL。服务端不把「省略」改写成默认值字面量；
- **主键回传**：`InsertRowResult.key` 是插入后的**完整**主键值（自增/默认值生成的主键列取真实值），
  顺序同 `GetPrimaryKey`；驱动拿不到完整主键就不能声明支持插入（不得部分回传）；
- **原子性**：与 `ApplyRowChanges` 同一信封——无 `transaction_id` 时整批成功才提交（一个隐式
  事务），指定事务时用 `SAVEPOINT`；任一行失败 → 继续执行完其余行以报全失败，然后整批回滚，
  `rolled_back = true`、`total_rows_affected = 0`、逐行结果仍然返回；
- 前端判成功**必须**看 `rolled_back`，不能只看逐行 `INSERT_OUTCOME_INSERTED`；
  `inserted_rows` 是「语句层成功了几行」，`total_rows_affected` 是「库里的净变化」；
- **风险阈值**：沿用 `acknowledge_risk` 与 `DEFAULT_RISK_CONFIRMATION_ROWS = 100`；
  预计影响行数 = 本批行数（插入恒 1 行/行）。超过阈值未确认 → `table_data.confirmation_required`
  （整批拒绝，一行都不执行）。**不另立插入专用阈值**；
- **批次上限 500**（与行变更同值）：超限钳制，回 `clamped` / `deferred_rows`，客户端必须续传；
- **本版不可取消**：没有 `query_id` 字段；后续需要时追加字段并复用 `CancelRowChanges`；
- 事务指向不存在/已结束的事务 → `transaction.not_found`，绝不退化成自动提交；
- 驱动未实现插入 → `capability.unsupported`（`UNIMPLEMENTED`），绝不返回「插入了 0 行」。

## 单元格与截断

- 每个单元格带 `truncated` 标记；文本/二进制默认上限 64 KiB（ADR 0007）；
- 截断值仍是原类型（TEXT/BLOB），前端必须显示「已截断」状态；
- 无法无损映射的数据库类型使用 `VALUE_KIND_UNSUPPORTED` 并保留原始类型名，
  不得伪装成 TEXT 或其它类型。

## 取消与幂等

- `Cancel` 必须幂等：重复取消不报错；
- 已完成、已取消或不存在的查询返回成功（`OK`），避免前端重复取消变成错误提示；
- 取消后仍可能收到最后一批已产生的数据，前端应忽略。

## 库上下文与切库（ADR 0030）

会话当前落在哪个库**只有一个真值来源**：服务端。

- `ConnectionService.GetSessionContext(session_id)` → `GetSessionContextResponse`：

| 字段 | 语义 |
|---|---|
| `default_catalog` | 服务端实际生效的库；**空串 = 这条会话没有默认库**。不得用连接配置里的 `database` 顶替 |
| `catalog_kind` | 「库」这一层叫什么：`CATALOG_KIND_DATABASE`（MariaDB / SQLite）或 `CATALOG_KIND_SCHEMA`（将来的 PostgreSQL）。客户端据此决定文案，不按驱动名硬编码 |
| `session_id` / `driver_id` | 回显，便于客户端确认回包属于哪条会话 |

- 未知会话 → `NOT_FOUND` + `session.not_found`；驱动没有声明 `session_context` 能力
  → `UNIMPLEMENTED` + `capability.unsupported`，不伪造空库名。
- `ExecuteQueryRequest.catalog` 是**用户显式选库**，不是服务端替客户端做主：

| 取值 | 行为 |
|---|---|
| 空串（旧客户端） | **不改变**会话当前库，行为与 v0.3 之前完全一致 |
| 非空 | 在该会话上切到该库后再执行；切换与执行在同一把会话执行锁内 |
| 事务打开且目标库不同 | `FAILED_PRECONDITION` + 驱动的 `*.catalog_switch_in_transaction`，不隐式提交 |
| 驱动未声明 `session_catalog_switch` | `UNIMPLEMENTED` + `capability.unsupported`，不静默忽略 |
| 库不存在 / 无权限 | `NOT_FOUND` / `PERMISSION_DENIED`，语句**不发送**，绝不回落旧库 |

- `ConnectionService.SetSessionContext(session_id, catalog)` → `GetSessionContextResponse`：
  **只切库、不执行语句**的入口，返回切完之后的上下文，客户端不必再调一次
  `GetSessionContext`。

| `catalog` | 行为 |
|---|---|
| 空串 | **不改变**会话当前库：直接返回当前上下文，不报错，也不做切库能力检查（不切库就用不到该能力） |
| 非空 | 在该会话上切库，语义与 `ExecuteQueryRequest.catalog` **完全一致** |

两处共用驱动的 `use_catalog`，因此下列语义也一致，不存在第二套切库规则：

- **幂等**：已经在该库时不重复发 `USE`（驱动缓存会话当前库）；
- **事务中拒绝**：目标库与会话当前库不同 → `FAILED_PRECONDITION` + `*.catalog_switch_in_transaction`，
  不隐式提交；
- **失败不回落**：库不存在 / 无权限 → `NOT_FOUND` / `PERMISSION_DENIED`，不按旧库继续；
- **不支持就明说**：驱动未声明 `session_catalog_switch` → `UNIMPLEMENTED` + `capability.unsupported`，
  不静默忽略；
- 未知会话 → `NOT_FOUND` + `session.not_found`。

- 这条不改「不隐式切库」的口径：请求没给出库归属时服务端仍然不替客户端选库；请求给出时
  照办，是因为那是用户的显式意图。
- 显示与请求分离：客户端刷新 `GetSessionContext` 只更新显示，不改写标签请求用的 `catalog`。
  否则用户自己在 SQL 里写的 `USE` 会把标签状态来回拉扯。

`GetSessionContextResponse.sql_mode`（可选字段 5）是 MariaDB 驱动在同一条物理会话上读取的
实际 `@@SESSION.sql_mode`。存在但为空表示服务器确认没有模式标志。旧服务端、不提供模式的驱动、
无法读取模式或客户端字符集无法可靠分析时省略字段，仍可报告实际库。执行当前语句前读取该值，
模式无法确认或超出分析库支持范围时拒绝该入口。全文和选区仍按原文提交。

`GetSessionContextResponse.transaction_open`（可选字段 6）表示同一条物理会话的事务状态。
SQLite 读取引擎 autocommit 标志，MariaDB 读取 `@@SESSION.in_transaction`。字段缺失表示
状态未知，`false` 表示已确认没有打开的事务。客户端可以据此保护由编辑器中 SQL 发起的事务。

## 列元数据的存在性语义

`common.v1.ColumnMeta` 的扩展字段（`default_value` / `character_set` / `collation`）
用 proto3 的 presence 表达「未设置」，它**不等于**「值为空」：

| 字段状态 | 含义 | 前端必须 |
|---|---|---|
| `default_value` 未设置 | 未知：老服务端不提供，或该列来自结果集（结果集没有默认值信息） | 显示「未知」，不得显示为「无默认值」 |
| `default_value.kind = COLUMN_DEFAULT_NONE` | 明确没有默认值 | 显示「无默认值」 |
| `default_value.kind = COLUMN_DEFAULT_NULL` | 默认值是 SQL NULL | 显示「默认 NULL」，与空串区分 |
| `default_value.kind = COLUMN_DEFAULT_EXPRESSION` | 未求值的默认值文本（`expression`） | 当表达式展示，不求值、不推断类型 |
| `character_set` / `collation` 未设置 | 不适用（例如 SQLite 没有列级字符集）或未知 | 显示「不适用」，不得显示空字符集 |

理由：默认值、字符集、排序规则在数据库之间的可读性差异很大（AGENTS.md §6.2）。用空串
顶替「没有默认值」会让「默认空串」与「没有默认值」不可区分；用空串顶替「不适用」
会让前端把 SQLite 显示成「字符集为空」，两者都是伪造事实。

## 协议演进

- 前端启动时校验 `SystemService.GetVersion.protocol_version` 主版本；
- 破坏性变更必须提升主版本并提供迁移说明；
- 新增字段/服务必须补充契约测试与文档。

## 结构管理

`SchemaService` 与可选连接用途绑定的 v1 增量、短期快照、类型化计划、回执及恢复见
[SchemaService](schema-service.md)。现有 MetadataService 继续服务普通对象浏览。

### 整表数据操作

`TableDataService.ExecuteTableAction` 要求当前会话的完整限定基表引用、显式操作和一次风险确认。
客户端从驱动能力列表读取 `table_empty` 和 `table_truncate`。SQLite 实现 `DELETE FROM`，
MariaDB 另实现原生 `TRUNCATE TABLE`。服务端在会话执行锁内验证事务，再由同一物理连接核对
目标和原生权限。连接已关闭外键检查时拒绝派发。MariaDB 的 DELETE 只接受已锁定的永久
InnoDB 基表。其显式结算使用 `NO CHAIN NO RELEASE`，回滚告警意味着可能保留非事务副作用。
TRUNCATE 要求有权限取得数据库原生的表级 WRITE 锁，并持锁核对及截断同一个基表。
DELETE 保留数据库的触发器、外键与自增语义，TRUNCATE 不触发 DELETE 触发器、
重置自增值并隐式提交。活动事务必须先结束。

确认前取消不发送请求。接受写入后，客户端断开不会取消已经开始的结算。只有收到驱动成功回执
才返回成功。MariaDB 驱动从进入执行阶段起最多等待 40 秒，服务端执行租约最多等待 45 秒。
未确认终态时退役发起会话，只暂停对应数据库域的引导式编辑，直到用户核对该数据库并重新打开工作区。
SQLite 按操作实际指向且已验证的物理文件隔离，包括通过 ATTACH 命名的文件库。附加文件库的引导式更新和插入要求
当前浏览证明，无法验证文件身份时拒绝该目标。SQLite 整表清空仍以主库为目标。
MariaDB 按服务器标识隔离，因为触发器和级联可能写入同服务器的其他库。
`ResolveTableActionImpact` 根据会话和编辑对象返回同域、异域、同域无关表或不可验证。
断线编辑器可在 `disconnected_query_ids` 中按编辑对象下标传入原查询 ID 或浏览证明，并保留原会话与对象引用。
服务端在本实例的有界历史中核对原对象和物理域。证明缺失、已淘汰或与当前可验证范围冲突时，返回不可验证。
响应不包含物理路径或服务器标识。

只有原会话完成释放，且请求指定操作、驱动能验证无关时，才返回 `UNRELATED_TABLE`。执行时在
`unrelated_editors` 传回这些原对象及证明。服务端重新核对历史和当前物理域，再在实际派发的原生锁内复核。
SQLite 在写事务内检查主库普通表、查询时的 schema generation，以及目标相关触发器和外键。附加库的历史浏览证明
可用于识别物理域，同域时仍按可能受影响处理。MariaDB 原生 TRUNCATE 仅对可以排除大小写歧义的名称预判异表，
派发前在目标锁内核对原草稿与目标的 InnoDB 表 ID。任一身份不可见时拒绝派发。MariaDB 同域 DELETE 继续保守处理触发器、级联和不可见元数据。
无法验证数据库身份时不提供整表操作。MariaDB 拒绝无法证明未持有调用者表锁的会话。
MariaDB 截断还要求启用 InnoDB 表锁，账号需已拥有原生 DROP 与 LOCK TABLES 权限。

受影响数据库域在派发和结算期间锁定旧编辑证明。原生锁内复核明确拒绝且未派发时保留原证明，其余派发结果均使旧证明失效。`BrowseTableResponse.browse_edit_proof` 是本次可编辑结果的不透明凭据，
应由该页草稿的 `ApplyRowChanges` 或 `InsertRows` 原样回传。重新浏览取得新的凭据，旧请求不能借新浏览恢复写入。
受保护的浏览写入确认后可通过 `ApplyRowChangesResponse.browse_edit_proof` 返回同页的新凭据。
客户端收到非空值后以它替换原凭据。迟到的旧凭据请求会被拒绝，避免覆盖刚提交的修改。
PostgreSQL 浏览页写入必须携带当前凭据。允许旧客户端省略凭据的驱动，在原会话所处的数据库域未发生整表操作时仍可写入。旧 SQL 结果需重新执行查询。
客户端不得自动重试未知结果。
