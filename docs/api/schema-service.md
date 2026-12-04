# SchemaService v1

SchemaService 使用现有本地认证 IPC。接口与授权依据见 [ADR 0045](../decisions/0045-schema-service.md)，动作以实际连接返回的 [驱动能力](../database/driver-spi.md#结构管理) 为准。

## 调用约定

| 调用 | 服务端行为 |
| --- | --- |
| `ReadSnapshot` | 使用确切的会话、catalog、schema、种类与名称读取可信结构。返回原生定义、类型、默认值、主键、索引、约束、依赖、属性及覆盖度，附结构指纹和短期快照 ID。缺席快照表示驱动在该会话确认可用于新建的命名空间观察，最终冲突由引擎裁决。 |
| `GetFieldCapabilities` | 读取已登记会话的驱动本地编辑能力。纯新建草稿复用浏览会话，无需占用工作区租约。 |
| `PreviewPlan` | 采用同一结构会话签发的快照 ID 与类型化草稿，限制输入和依赖大小并复核现状。按请求顺序返回 SQL、风险、数据影响、逐步目标和原子性。重命名使用单独计划；批量删除最多 8 张同一命名空间内的独立表。 |
| `ApplyPlan` | 提交同一会话的 plan ID、operation ID 及草稿 revision。重复提交可读原结算或得到失效错误。类型化编译和派发均在服务端完成。 |
| `GetOperation` | 读取当前执行、逐步回执及可能的数据库回读。原会话身份可查原操作，或用验证过的同一档案及数据库范围查看历史。 |
| `ListUnsettledOperations` | 从新验证的结构会话发现同一档案、实际引擎作用域的未结算操作。无需原 operation ID。 |
| `InspectRecovery` | 在确认原工作者已停止后读取实际数据库结构，返回短期核查令牌以及目标存在性与指纹。客户端可通过 ReadSnapshot 查看原生定义，以指纹核对同一次结构观察。 |
| `ResolveRecovery` | 需要明确确认及核查令牌。再次核对停止证据、当前档案和结构指纹，通过后保存恢复记录并清除屏障，保留未知结算与原有逐步回执。 |

只有 `ConnectRequest.schema_binding` 通过服务端验证的结构用途会话可以计划和执行。此增量使用字段 3，现有两个字段和 RPC 语义保留。新服务和消息沿用 `sqarvo.services.v1`，主版本保持 v1。已有客户端忽略新增消息，旧服务端对新服务返回 UNIMPLEMENTED。后端与 GTK 客户端都从同一 Protobuf 目录构建生成。普通会话可读取已经证明可信的结构。结构用途会话沿用正常的连接登记与租约，QueryService、TransactionService 和 TableDataService 等通用入口不能使用这个会话。MCP 进程不参与。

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

`ReadSnapshotResponse.identity_evidence`（字段 15）和 `SchemaRecoveryEvidence.identity_evidence`（字段 4）是可选原生观察凭据。凭据不含数据库路径或原生内部 ID。它与结构指纹独立，用于核对重命名后读回的目的表仍是原对象，以及恢复时展示的结构仍与核查时一致。SQLite 普通表以文件域和根页身份为基础，并要求单步表改名使 catalog 序列增加一次。MariaDB 使用同一引擎域内的 InnoDB 表身份。缺少连续证据时，数据库成功回执仍保留，身份迁移等待可靠回读。

## 失败、结算和恢复

| 条件 | gRPC 或结算 |
| --- | --- |
| 快照、会话、档案、草稿或计划失效 | FAILED_PRECONDITION，`schema.stale`，或已登记操作的对应步骤码 |
| 未知依赖、事务、游标、绑定或恢复证据无效 | FAILED_PRECONDITION，`schema.blocked` |
| 驱动不支持 | UNIMPLEMENTED，`capability.unsupported` |
| 引擎有相应概念，驱动流程尚未实现 | UNIMPLEMENTED，`schema.not_implemented` |
| 数据库权限不足 | PERMISSION_DENIED 或实际逐步数据库权限码 |
| 请求超限 | RESOURCE_EXHAUSTED，`schema.limit` |
| 同驱动作用域需要人工恢复 | FAILED_PRECONDITION，`schema.unsettled` |
| 数据库明确回执 | 整体成功、失败或部分成功，逐步确认、拒绝、回滚或未派发 |
| 派发应答丢失、伴生进程退出 | 未确认。保留已经确认的步骤，查询同一 operation ID 或在重启后发现未结算。 |

Apply 请求返回或超时与数据库最终提交分别处理。最终回执可含当时可读的结构回读，回读失败不会覆盖已知的数据库结算。失效范围包含准确的对象身份及重命名两端。发生部分提交或恢复后，为新的操作重新读取结构并生成计划。

同一用户 Sqarvo 数据目录内，GUI SchemaService 按驱动串行取得派发和恢复所有权。未结算屏障对同驱动其它档案和别名同样生效。授权可见性按原档案及实际数据库范围判断，权限不足或数据库无法证明原工作者停止时保持屏障。MCP、普通 SQL、外部客户端以及使用不同本地数据目录的应用遵循其各自原生授权和锁。MariaDB 的单步原生名称检查不能排除其它客户端在预检与派发之间替换整个 catalog，S26 严格建表的影响限于当前数据库裁定的新对象创建。

恢复需要新验证的同档案物理会话、停止证明、引擎回读和显式确认。未知状态不会按结构猜测原请求的提交结果，已确认恢复保留该结果和非重放记录。计划 ID 只在签发进程的有界内存中有效，消费、过期、进程重启或历史回收均不能恢复旧授权。

S29-R3 桌面在明确保存时调用 `PrepareSave`。借用同一 verified structure session 的资格，匹配历史操作的原档案及修订、验证引擎范围和原工作者已停止，并读取完整的精确目标结构。证据不足、其它档案或仍活动的原工作者阻止后续派发。通过时持久化自动核查来源，失效相关计划，并保留原 UNKNOWN 及步骤回执。RPC 只更新本地登记，不执行数据库 DDL、不签发计划；`ApplyPlan` 仍独立校验全部保护。原有显式授权接口保留原令牌和确认条件。`recovery_confirmed` 表示核查已经持久接受，来源保存在私有登记内。
