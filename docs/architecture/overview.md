# 架构总览

[前端平台状态](../../frontend/platforms.toml)只决定主线开发与发布范围。Windows 重写独立推进，
macOS 保留规划。Rust 后端和 MCP 的跨操作系统兼容性独立维护。

## 进程模型（Phase 1）

```text
┌──────────────────────────┐        gRPC over 本地 IPC        ┌──────────────────────────┐
│ 原生前端（Active：Linux） │  ──────────────────────────────► │ 后端进程 sqarvo-backend   │
│ 原生 UI（当前 GTK4）      │  ◄────────────────────────────── │ Rust + Tokio + tonic      │
└──────────────────────────┘   token: x-sqarvo-token         └────────────┬─────────────┘
        │                                                                  │ Driver SPI
        └── 系统能力：文件选择、通知                                      ▼
                                                              ┌──────────────────────┐
                                                              │ 数据库驱动（内置 crate）│
                                                              └──────────────────────┘

┌──────────────────────────┐   spawn 子进程 + stdio（JSON-RPC）  ┌──────────────────────────┐
│ MCP 客户端（AI Agent 宿主）│ ───────────────────────────────► │ sqarvo-mcp（独立进程）    │
└──────────────────────────┘ ◄── stdout 只归协议 / stderr 日志 ── └────────────┬─────────────┘
                                                                              │ 同一套 Driver SPI
                                                                              ▼
                                                                      数据库（MariaDB / SQLite）
```

- 前端负责窗口、编辑器、结果网格、平台集成与后端生命周期；
- 后端负责连接、会话、执行、取消、元数据、事务与结果集管理；
- 前端**不实现**任何数据库协议，也不直连数据库；
- 后端**不包含**任何平台 UI 依赖；
- MCP 客户端启动独立的 `sqarvo-mcp` 进程。该进程自行持有数据库会话，stdin 关闭时释放会话并退出。
  GTK 经 `ConnectionProfileService`，MCP 与管理 CLI 直接经 `ProfileStore`，访问同一份共享档案文档。
  [MCP 架构](mcp.md) · [共享档案与接口](../api/connection-profiles.md)。

## 后端 crate 依赖方向

```text
rpc-server ──► connection ──► drivers ──► driver-api ──► common
     │              └──► local-store
     ├──► local-store（档案/策略、凭据写入）
     ├──► query-engine
     ├──► schema-engine ──► driver-api
     └──► transaction ──► driver-api / common

apps/sqarvo-mcp ──► connection / query-engine / local-store / drivers / driver-api / common
                └─► rmcp（stdio 传输与 tools/resources 协议面）
```

约束：

- `driver-api` 不依赖 tonic、tokio 之外的业务 crate，不泄露第三方驱动类型；
- `rpc-server` 负责协议翻译、请求校验、错误映射与 RPC 生命周期协调，数据库访问经 Driver SPI；
- `sqarvo-mcp` **不得**依赖 `rpc-server`，也不得把 prost/tonic 生成类型带进工具接口
  （ADR 0032）；
- 具体驱动以 workspace crate 形式编译进后端，暂不引入 Rust 动态库 ABI。

## 数据流：执行一次查询

1. 前端提交 SQL 编辑器的本次执行范围，调用 `QueryService.Execute(session_id, sql)`；
2. 后端 `QueryRegistry` 登记查询（并发上限、批次上限），获取 `query_id`；
3. `SessionManager` 找到对应 `DriverSession`，由驱动执行；
4. 驱动返回首批行 + 游标；后端返回语句摘要和第一组结果的首批行；
5. 前端用 `FetchBatch(query_id, statement_index, page_token)` 按需领取该结果组的行；
6. 用户请求取消时先登记意图，已有查询 ID 且仍需停止时才发幂等的 `Cancel(query_id)`，
   这一分支以成功的 Cancel 与 Close 回执确认取消。Execute 也可能直接返回已取消。
   自然完成可以先结算，回执不足时保持未确认；
7. 整轮读完或确认 `Close(query_id)` 后释放驱动游标与内存。多结果、取消与关闭回执见 [查询结果读取生命周期](sql-result-lifecycle.md)。

## 类型与结果集原则

- `NULL`、空字符串、零值三者必须可区分；
- Decimal 以「未缩放整数 + 标度」传输，绝不转 `double`；
- 时间戳区分「带时区」与「无时区」；
- 二进制与超大文本默认截断或延迟加载，并明确标注 `truncated`；
- 无法无损映射的类型保留原始类型名与文本表示，前端标注「未完全支持」。

## 错误模型

统一错误包含稳定错误码与分类。gRPC 层把分类映射为状态码，并把错误码放入
trailing metadata `sqarvo-error-code`；前端据此分支处理，而不是解析文案。
详见 [gRPC 约定](../api/grpc-conventions.md)。

## 生命周期与清理

- 每个查询、会话、游标都必须有清理路径；
- 后端退出、前端关闭与崩溃残留回收遵循 [本地 IPC 实例归属规则](local-ipc.md#发布复用与清理)；
- 前端启动后端时追加内部参数 `--parent-pid <前端 pid>`：后端据此监视父进程
  （Linux：`PR_SET_PDEATHSIG` + 500 ms `getppid()` 轮询；Windows：`OpenProcess` +
  进程创建时间校验 + `WaitForSingleObject`，实现见 `backend/crates/parent-watch`，
  语义见 ADR 0002 附记），前端被 `SIGKILL`（来不及清理）时后端自行退出；
  没有该参数的后端（手工启动、多前端共用）**不**监视父进程，因此不会被误杀；
- 前端断开后，后端仍需回收未释放的查询与会话（后续阶段实现租约）。

当前数据库支持范围与验证证据见 [发布计划的支持矩阵](../planning/release-plan.md#支持矩阵v0233)。
传输实现的各平台状态见 [本地 IPC](local-ipc.md#当前实现)。

## 相关文档

- MCP 通道（进程、传输、授权及协议兼容矩阵）：[mcp.md](mcp.md)、
  [工具与配置参考](../api/mcp-tools.md)。
- 第三方依赖的署名与许可义务（含 `sqlparser-rs` 的 NOTICE）：[licenses.md](../licenses.md)。

## 公共结构变更

SchemaService 经正常会话登记使用平台中立结构引擎与 Driver SPI。数据库回执独立于结构读回保留，MCP 沿用独立的授权与审计。详见 [ADR 0045](../decisions/0045-schema-service.md)、[ADR 0049](../decisions/0049-current-structure-operation.md) 与 [RPC 约定](../api/schema-service.md)。

Linux 的表设计器、视图设计器和公共对象命令共用 SchemaService 类型化计划。保存直接打开实际 SQL 确认。设计标签与对象命令通过工作区租约登记真实结构会话，并计入八会话额度。提交前，工作区协调器按连接档案及完整对象身份检查数据和结果草稿、其它设计标签、事务和游标。服务端在原会话内复核权限、当前结构、依赖及原生资源冲突。历史记录可用于诊断和防重放，其结算与新计划独立。

回执携带有序步骤、影响对象及可证实的结构观察。表重命名需要源身份消失且目的名称沿用原物理对象。已打开的干净设计标签重新读取并核对该观察后迁移。树与 Objects 走原有作用域刷新入口，供后续统一失效机制使用的范围和结算已由回执给出。
