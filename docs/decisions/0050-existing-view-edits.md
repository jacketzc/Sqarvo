# ADR 0050 · 已有视图的受保护修改

状态为 S30 补充裁定的实现记录，更新 [ADR 0047](0047-guarded-view-ddl.md) 中的 SQLite 修改边界，沿用 [ADR 0049](0049-current-structure-operation.md) 的一次确认、一次派发及本次结算。

SQLite 普通视图位于持久主库且原生定义、权限、日志模式及有界依赖检查可证时，可以编辑 SELECT。一次计划包含两条实际 SQL。驱动取得 `BEGIN IMMEDIATE` 后按文件域和 catalog 序列复核基线、重编计划，在同一事务中删除并严格创建。原有显式列清单保留。提交前通过原生引擎解析新定义，核对原有的有序输出列名，保护其他连接中无法枚举的临时对象。依赖或触发器存在迹象、定义不可保真或读取超限时禁止修改。执行或提交失败按真实回滚回执结算。驱动使用文件域、限定名称和原生 catalog 序列关联视图版本。

MariaDB 11.8.6 在无锁保护时允许携带原生属性的 `ALTER VIEW`，合成库实测保留 `DEFINER`、`SQL SECURITY`、`ALGORITHM`、`CHECK OPTION` 以及依赖视图读取。引擎禁止在持有目标 `LOCK TABLES` 或 `BACKUP LOCK` 时执行该命令，分别返回 1192 和 1223。释放锁后会在基线观察与原生 DDL 之间留下竞争窗口，实测两个会话均成功且先提交的变更被旧计划覆盖。原生读事务也无法覆盖 `ALTER VIEW` 的隐式提交。驱动据此保留该引擎的修改限制，并区分已知权限不足、原生定义不完整和并发保护不可用。重新评估需要同一原生执行路径在观察后持续保护目标，并能无损保留属性及确定实际结算。 [MariaDB 11.8.6 源码](https://github.com/MariaDB/server/blob/mariadb-11.8.6/sql/sql_view.cc#L405-L415) · [隐式提交规则](https://mariadb.com/docs/server/reference/sql-statements/transactions/sql-statements-that-cause-an-implicit-commit)
