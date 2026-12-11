# SchemaService v1

SchemaService 使用现有本地认证 IPC。原始接口与授权依据见 [ADR 0045](../decisions/0045-schema-service.md)，现行保存与结算流程见 [ADR 0049](../decisions/0049-current-structure-operation.md)。动作以实际连接返回的 [驱动能力](../database/driver-spi.md#结构管理) 为准。

## 调用约定

| 调用 | 服务端行为 |
| --- | --- |
| `ReadSnapshot` | 使用确切的会话、catalog、schema、种类与名称读取可信结构。返回原生定义、类型、默认值、主键、索引、约束、依赖、属性及覆盖度，附结构指纹和短期快照 ID。缺席快照表示驱动在该会话确认可用于新建的命名空间观察，最终冲突由引擎裁决。 |
| `GetFieldCapabilities` | 读取已登记会话的驱动本地编辑能力。纯新建草稿复用浏览会话，无需占用工作区租约。 |
| `PreviewPlan` | 采用同一结构会话签发的快照 ID 与类型化草稿，限制输入和依赖大小并复核现状。按请求顺序返回 SQL、风险、数据影响、逐步目标和原子性。重命名使用单独计划。批量删除最多 8 个同一命名空间、同类且彼此独立的对象。 |
| `ApplyPlan` | 提交同一会话的 plan ID、operation ID 及草稿 revision。重复提交可读原结算或得到失效错误。类型化编译和派发均在服务端完成。 |
| `GetOperation` | 读取当前执行、逐步回执及可能的数据库回读。原会话身份可查原操作，或用验证过的同一档案及数据库范围查看历史。 |
| `ListUnsettledOperations` | 只读诊断。从已验证的结构会话发现同一档案及真实引擎作用域的保留记录。 |
| `PrepareSave` | 旧客户端兼容入口。校验当前结构会话与档案后返回空响应。 |
| `InspectRecovery`、`ResolveRecovery` | 旧端点和字段保留在线协议中。返回 `UNIMPLEMENTED`。 |

只有 `ConnectRequest.schema_binding` 通过服务端验证的结构用途会话可以计划和执行。此增量使用字段 3，现有两个字段和 RPC 语义保留。新服务和消息沿用 `sqarvo.services.v1`，主版本保持 v1。已有客户端忽略新增消息，旧服务端对新服务返回 UNIMPLEMENTED。后端与 GTK 客户端都从同一 Protobuf 目录构建生成。普通会话可读取已经证明可信的结构。结构用途会话沿用正常的连接登记与租约，QueryService、TransactionService 和 TableDataService 等通用入口不能使用这个会话。MCP 进程不参与。

对每个 Database 需要独立物理连接的驱动，同一已保存档案可连接指定 Database。请求只可覆盖 `ConnectionParams.database`。服务端核对档案修订及其余连接参数，并在登记会话前确认引擎实际报告的 Database。结构计划、执行和结算采用原档案修订和本次结构会话的真实引擎作用域。

`ConnectRequest.schema_binding` 的 `PROFILE` 用途用于普通查询、浏览及事务会话。它验证并保留相同的档案和实际 Database 身份。需要独立物理连接的驱动执行已确认 SQL 文件时，服务端还会在派发前核对会话绑定的档案 ID、修订及实际 Database。

快照和计划有效期为 5 分钟。结构快照上限 1 MiB，每组最多 512 项。草稿单动作上限 32 KiB，单计划最多 8 步，总输入和生成 SQL 分别至多 128 KiB。现有编译器另有单条生成 SQL 16 KiB 限额。引用和类型的信息保真，例如空串、SQL NULL、无默认值、未知各自表达。权限及原生语法只覆盖部分字段时按组描述缺口。对已有表写操作，需要相应驱动证明相关字段与依赖完整。统计数据与引擎并发凭据独立于结构指纹。

## 本地结构设计

`ReadSnapshotResponse.field_capabilities`（字段 14）是可选增量。字段描述包含驱动支持的类型与属性、每个类型的可编辑属性及已知只读状态。缺少描述时按只读处理。已有表结合快照覆盖、属性可靠性和对象状态降级。标准化的 `design_locked`、`identity` 和 `identity_alias` 属性补充原生列元数据。生成列、未知属性和原始定义继续随快照保留。

S27 设计器读取可信快照及字段能力，维护独立的本地差异和撤销历史。字段可编辑性描述本地草稿能力。执行资格仍由快照动作、服务端预检及数据库授权确定。纯新建草稿用 GetFieldCapabilities 读取类型，待正式流程为真实名称取得可信缺席快照。已有表通过已登记的结构用途会话读取。

S28 添加 `SchemaFieldCapabilities.structure_capabilities`（字段 4）。缺省为空，旧客户端继续读取字段描述。快照的 `read_only` 与分组覆盖约束本地操作。各能力只描述草稿行为，快照的 `actions` 继续描述独立的 DDL 资格。

| 能力 ID | 草稿语义 |
| --- | --- |
| `index.edit` | 添加和修改可识别的独立普通索引，字段部件依原生顺序返回。原生表达式、索引前缀及约束支撑索引继续保留。 |
| `index.descending`、`index.collation` | 可设置降序键及驱动已知的键部件排序规则。 |
| `index.prefix_for_large_values`、`constraint.key_requires_indexable_type` | 本地简单键排除需要前缀的 TEXT/BLOB 字段。 |
| `constraint.primary_key`、`constraint.unique` | 已知安全的主键及新建表的 UNIQUE 草稿。外键和 CHECK 按驱动元数据和原文读取。 |
| `constraint.unique_names_share_indexes` | UNIQUE 约束与索引在同一张表共享名称空间。 |
| `option.comment` | 本地编辑表备注。 |

SQLite 分别报告 `primary_key`、`constraints` 投影覆盖和 `constraint_declarations` 原生声明覆盖。MariaDB 从实际表排序规则读取相应字符集。原生定义和未覆盖属性随原始快照保留。设计器的本地操作调用范围为 `ReadSnapshot` 和 `GetFieldCapabilities`。

提交时由本地稳定字段 ID 生成服务端认可的类型化差分。已有表的设计草稿在预览前用原物理会话读取新快照，并核对原始结构指纹与身份凭据。匹配后用新快照 ID 生成计划。结构或身份变化时保留原草稿并拒绝签发计划。一个设计计划提交一项经验证的表变更。组合改动、有依赖的原生对象及无法准确表示的属性保持草稿，以明确理由拒绝生成计划。公共对象命令可对一个表改名，或将当前可见的明确选择生成同一命名空间的删表批次。两者都只对最后确认的服务端计划调用一次 Apply。把 SQL 复制到新查询时只传递文本。

`ReadSnapshotResponse.identity_evidence`（字段 15）和 `SchemaRecoveryEvidence.identity_evidence`（字段 4）是可选原生观察凭据。凭据不含数据库路径或原生内部 ID。它与结构指纹独立，用于核对重命名后读回的目的表仍是原对象。SQLite 普通表以文件域和根页身份为基础，并要求单步表改名使 catalog 序列增加一次。MariaDB 使用同一引擎域内的 InnoDB 表身份。缺少连续证据时，数据库成功回执仍保留，身份迁移等待可靠回读。

SQLite 主库视图使用文件域、限定对象名称和原生 catalog 序列生成逻辑观察凭据。表重命名的身份验证继续使用物理证据。

## 普通视图

`ReadSnapshotResponse.view_query`（字段 16）携带驱动能够从原生定义安全分离的 SELECT 正文。无可验证的正文时，客户端仍可显示 `native_definition`。结构能力 `view.create` 描述本地起草能力。实际执行资格由限定目标的 `actions` 决定。视图草稿使用 `SchemaDraftStep` 字段 10 至 12。新建和修改各提供一个 SELECT，删除使用类型化标记。已有视图不可修改时使用 `PermissionDenied` 或快照 `options.alter_view_reason` 对应的原因 `native_definition`、`dependencies`、`session`、`concurrency`。

视图新建只接受严格创建。驱动处理限定名称、语法、权限和提交边界，并返回真正派发的 SQL。保存直接生成计划和确认。SQLite 新建成功使用写事务后的 catalog 序列关联读回。MariaDB 在真实成功回执后观察当前限定视图的完整结构和 INVOKER 语义，再将其作为逻辑基线，物理身份仍为空。读回缺失时保留已提交结算并有限重读。未知回执记录用于诊断，继续读取当前结构不会改写该记录的结算。

SQLite 持久主库中的普通视图可使用单步 `alter_view`。计划展示实际的严格删除和创建，两条 SQL 在同一 `BEGIN IMMEDIATE` 内复核、派发并验证。保留显式列名，事务内校验有序输出列名。投影不兼容且已确认回滚时，步骤返回 `schema.view_projection_changed`。读回使用提交后的 catalog 序列和逻辑观察凭据。 [ADR 0050](../decisions/0050-existing-view-edits.md)

MariaDB 普通视图使用原生单步 `ALTER VIEW`。观察凭据绑定真实数据库范围及限定视图的定义和结构指纹。最终保护为乐观检查，外部客户端在最终检查和派发之间仍可能改变视图或来源。完整 `SHOW CREATE VIEW` 用于保留原生属性，预览只使用可验证的 SELECT 正文。带原生警告的确认回执保留成功，读回反映数据库当前状态。 [ADR 0051](../decisions/0051-schema-concurrency-policy.md)

## 执行、结算和读回

### 视图数据预览

`PreviewViewData` 使用结构用途 `session_id`、客户端请求 UUID、会话当前 catalog 和单条查询正文。响应独立报告真实只读列元数据、至多 100 行和完成、行上限、载荷上限、已取消或已超时状态。未建立可信列元数据时省略该字段。与列元数据同时返回的 `source_tables` 记录驱动核对过的同库底表，用于精确失效，空列表表示没有底表。只有实际读取到第 101 行才报告有更多证据，缺少总数时保持未知。协议不交付可继续读取的游标。

`CancelViewPreview` 只为同会话和请求 UUID 记录停止意图。是否实际取消由预览终态决定。会话代次或档案修订失效时拒绝当前授权。预览请求遵循读预算，无 Plan ID、Operation ID 或写入资格。驱动通过 `view.preview` 和 `view.preview.cancel` 报告起草环境的预览能力，已有对象另在快照报告 `preview_view`、`cancel_view_preview`。执行仍以实际数据库权限、绑定和语法校验为准。 [ADR 0048](../decisions/0048-view-data-preview.md)

### 结构写入

`PreviewPlanResponse.atomicity` 描述事务边界，`SchemaPlanStep.concurrency_protection`（字段 8）独立描述该步的保护策略。驱动按实际会话和动作声明策略。确认仍只提交原 Plan ID、Operation ID 与草稿版本。执行前验证驱动仍可兑现确认时的策略，不允许换成更弱的策略。乐观检查的提示针对最终观测后仍可能发生的外部变更。

| 条件 | gRPC 或结算 |
| --- | --- |
| 快照、会话、档案、草稿或计划失效 | FAILED_PRECONDITION，`schema.stale`，或已登记操作的对应步骤码 |
| 未知依赖、事务、游标、会话绑定或当前原生保护无法验证 | FAILED_PRECONDITION，`schema.blocked` |
| 驱动不支持 | UNIMPLEMENTED，`capability.unsupported` |
| 引擎有相应概念，驱动流程尚未实现 | UNIMPLEMENTED，`schema.not_implemented` |
| 数据库权限不足 | PERMISSION_DENIED 或实际逐步数据库权限码 |
| 请求超限 | RESOURCE_EXHAUSTED，`schema.limit` |
| 当前同驱动结构工作者占用或数据库原生锁争用 | FAILED_PRECONDITION，`schema.conflict_busy`，或驱动实际锁错误 |
| 严格创建名称已被占用 | ALREADY_EXISTS，`schema.name_conflict`，或已登记回执的对应步骤码 |
| 数据库明确回执 | 整体成功、失败或部分成功，逐步确认、拒绝、回滚或未派发 |
| 派发应答丢失、伴生进程退出 | 未确认。保留已经确认的步骤，按同一 operation ID 查询原回执。 |

Apply 请求返回或超时与数据库最终提交分别处理。最终回执可含当时可读的结构回读，回读失败不会覆盖已知的数据库结算。读取失败最多尝试三次，合计受服务端读取时限约束。失效范围包含准确的对象身份及重命名两端。发生部分提交后，为新的操作重新读取现状并生成独立计划。

SQLite 在严格创建事务内取得创建凭据，提交成功后由原生会话保留。原连接在一致的结构快照内检查外部提交版本，并核对事务中取得的对象身份和结构指纹。可验证连续性时，结构快照返回 `ReadSnapshotResponse.creation_evidence`（字段 17），本次操作的回读可将该凭据记录在 `SchemaRecoveryEvidence.creation_evidence`（字段 5）。外部提交、本连接上的潜在写入或原会话结束均可使凭据在后续快照中失效。成功回执可先于凭据持久化，客户端可用相同操作 ID 通过 `GetOperation` 读取稍后发布的凭据，并与原会话的当前结构快照核对。

同一 Sqarvo 数据目录内，GUI SchemaService 按驱动串行登记当前工作者。执行前复核档案、结构用途会话及原生条件。现有持久记录的状态不参与准入。SQLite 的写事务覆盖结构重验与派发。MariaDB 既有表继续使用原生锁和同会话重验，既有视图修改使用乐观检查。MariaDB 严格创建由数据库裁决同名冲突，仍受原生权限与锁约束。MCP、普通 SQL、外部客户端以及使用不同本地数据目录的应用遵循其各自原生授权和锁。

计划 ID 只在签发进程的有界内存中有效，消费、过期、进程重启或历史回收均不能恢复旧授权。已有 `recovery_confirmed` 只表示旧版本曾登记核查。保留的历史记录仍按原档案与实际数据库范围限定可见性。已结算记录保留最近 256 条，未知或失去本地工作者的诊断记录每个驱动保留最近 64 条，容量回收不产生派发资格。

## S30-R2 验收矩阵

以下验证使用独立 SQLite 与 MariaDB 合成数据、真实数据库独立回读和冻结 release 的隔离功能入口。原 S30 A11.13、A14.12、A15.17 已开放路径、A15.18 与 S30-R1 F1–F10 的相关能力继续验收。

| 编号 | 可观察结果 |
| --- | --- |
| R2.1 | 丢失数据库 DDL 回执并从独立连接确认写入后，仍可新建无关表和视图。通过不同档案验证相同驱动的历史记录与权限互不阻塞。 |
| R2.2 | 分别为严格建表和建视图生成计划，在确认前由外部会话建立同名对象。只确认一次，输的一方得到占用结果，现有结构和数据仍属于外部对象。 |
| R2.3 | 当前关联对象重新读取后从新快照签发并确认新计划。并发替换、依赖不确定和旧基线被拒绝。 |
| R2.4 | 使用实际原生锁及在途工作者验证冲突派发受控，核对未确认或被拒的 DDL 无重复生效。 |
| R2.5 | 真实伴生进程重启后读取历史诊断，并执行新的无关操作。原计划及操作标识不获得重复派发资格。达到历史记录容量仍可新建。 |
| R2.6 | 历史结算与步骤回执受读回保护。已确认成功但读取失败时，界面有限重读，最终状态仍为成功，Apply 派发一次。 |
| R2.7 | 表、视图均从保存打开实际 SQL、风险、复制、取消与确认。取消及复制无写入。新建成功后工作区采用正式身份，保留已有视图的格式化定义。 |
| R2.8 | 隔离复验 S23 行编辑和脏草稿保护、S29 部分提交和结构提交、S30 预览取消、精确失效及真实数据库权限。 |

### 已有视图修改补充验收

| 环境 | 可观察结果 |
| --- | --- |
| SQLite 普通视图 | 编辑格式化 SELECT，预览独立返回真实数据。保存确认显示实际 SQL，两条语句在一个写事务内提交。同标签复用当前定义，已打开的数据页刷新，独立连接核对显式列清单和结果。 |
| SQLite 安全边界 | 核对文件只读、原生定义缺失、可见触发器和引用、同名并发替换、无效 SELECT、改变输出列名和提交锁争用。检查禁止派发或确认回滚，并独立读取旧定义与数据。 |
| MariaDB 普通视图 | 合成库核对原生 `ALTER VIEW`、独立数据预览和刷新。比较前后 DEFINER、SQL SECURITY、ALGORITHM、CHECK OPTION、列及依赖结果。覆盖权限拒绝、已检测的并发变化，以及最后检查与派发之间的剩余竞争。 |
| 驱动策略 | 分别核对事务边界与每步并发保护。以真实 SQLite 和 MariaDB 夹具提交伪造策略，验证派发前拒绝及原定义留存。 |
