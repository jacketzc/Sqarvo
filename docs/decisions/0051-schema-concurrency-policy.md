# ADR 0051 · 结构操作的并发保护策略

状态为 S30 补充裁定。取代 [ADR 0050](0050-existing-view-edits.md) 对 MariaDB 既有视图修改的停用决定。继续采用 [ADR 0049](0049-current-structure-operation.md) 的当前状态、一次确认和独立结算。

`schema_inspect` 在实际结构会话上为当前类型化动作返回执行策略。`Atomicity` 描述整组事务或每步隐式提交，`ConcurrencyProtection` 描述事务内复核、原生锁内复核、乐观检查、原生冲突裁决或不支持。`schema_compile` 由会话驱动提供实际 SQL。公共层固定计划及每步策略，协调会话、权限、派发、结算与刷新。`schema_apply` 必须拒绝无法兑现或与当前动作不匹配的策略。确认窗口按计划的保护策略显示风险。

MariaDB 普通视图使用原生单步 `ALTER VIEW` 和乐观检查。保存前比对最新限定对象、当前定义和结构指纹，确认后在同一物理会话私有只读事务内复核原生定义、权限、会话模式和计划 SQL。退出私有事务后立即派发 `ALTER VIEW`。同一 Sqarvo 数据目录的结构操作仍受原有串行、过期和防重放约束。

持有目标保护锁时，原生 `ALTER VIEW` 会被引擎拒绝。乐观检查允许外部客户端在最终检查结束与实际 ALTER 取得服务器锁之间修改对象或来源。逻辑观察凭据基于数据库范围、限定名称和原生结构证据，无法区分原生可见结构完全相同的同名替换。该策略不提供原子比较并交换。 [MariaDB ALTER VIEW](https://mariadb.com/docs/server/server-usage/views/alter-view) · [隐式提交规则](https://mariadb.com/docs/server/reference/sql-statements/transactions/sql-statements-that-cause-an-implicit-commit)

驱动要求可证的原 DEFINER、当前账号及 `CREATE VIEW`、`DROP` 权限，保留原 `ALGORITHM`、`SQL SECURITY`、`CHECK OPTION` 及由原生元数据给出的已有输出列。原定义的字符集和排序规则须与当前执行会话匹配。`MERGE` 限于可证的同库普通源表和可合并 SELECT，防止正常执行时被服务器降级。若服务器带警告确认修改，成功回执仍有效，设计器提示核对刷新后的定义及属性。只读预览继续独立执行。

SQLite 保留 `BEGIN IMMEDIATE` 下校验及替换的事务保护。MariaDB 既有表写入继续使用原有锁保护，新建由数据库裁决命名冲突，删除视图仍不可用。以上策略不扩大 MCP 或普通 SQL 的授权范围。 [Driver SPI](../database/driver-spi.md#结构管理)
