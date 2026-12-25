# UI 组件总览

> 本文件由 `scripts/check-ui-sync.sh gen` 生成，源是
> [`components/*.toml`](components/)，**不要手改**。
> 字段与规则见 [`components/README.md`](components/README.md)、
> [ADR 0027](../decisions/0027-ui-component-registry.md)。

前端状态（源：[frontend/platforms.toml](../../frontend/platforms.toml)）：Linux Active、Windows Rewriting、macOS Planned。同步列仅显示 Active 平台。

共 305 个组件 / 13 个功能区。同步列：`done` 已实现并按本规范核对过，
`partial` 部分实现（差异见组件明细的「平台」），`—` 未实现，`na` 该平台不做，
`blocked` 平台能力做不到；`已清` / `待清` 只用于退役组件，是该端「代码删了 / 界面隐藏了」
与「还留着」的清理进度（见文末「待清理」）。旧平台的实现描述仅供历史参考。

## 表数据页（`data_page`）

表数据页（含查询标签复用同一套编辑态）：单行工具条与事务、筛选与排序面板、列显隐、数据网格与就地编辑、脏行标记与批量提交、offset 分页、导出 CSV / INSERT / 转储表、数据行右键菜单、按行浏览与单行「字段 · 值」两种展示形式，以及只读 / 空 / 错误 / 断连四态。

| 组件 | 名称 | kind | 状态 | Linux |
|---|---|---|---|---|
| `data_page` | 表数据页（整页） | area | active | done |
| `data_page.toolbar` | 　单行工具条 | container | active | done |
| `data_page.toolbar.commit` | 　　「提交」按钮（已移除；提交由状态栏「应用」承担） | control | removed | 已清 |
| `data_page.toolbar.begin_txn` | 　　Tx（开始事务）按钮 | control | active | done |
| `data_page.toolbar.commit_txn` | 　　「提交事务」按钮 | control | active | done |
| `data_page.toolbar.rollback_txn` | 　　「回滚事务」按钮 | control | active | done |
| `data_page.toolbar.status_cluster` | 　　工具条状态簇（spinner · 过程消息） | container | active | done |
| `data_page.toolbar.status_dot` | 　　事务状态圆点 | control | active | done |
| `data_page.toolbar.filter` | 　　「筛选」（漏斗）按钮 | control | active | done |
| `data_page.toolbar.columns` | 　　「列显隐」按钮 | control | active | done |
| `data_page.toolbar.columns.card` | 　　　列显隐弹层（搜索 · 复选 · 批量操作） | container | active | done |
| `data_page.toolbar.export` | 　　「导出」按钮 | control | active | done |
| `data_page.export_menu` | 　导出菜单（三项出口） | container | active | done |
| `data_page.export_menu.csv` | 　　CSV (.csv) | item | active | done |
| `data_page.export_menu.insert` | 　　INSERT 语句 (.sql) | item | active | done |
| `data_page.export_menu.dump` | 　　转储表 (.sql) | item | active | done |
| `data_page.badges` | 　表头上方徽标行 | container | active | done |
| `data_page.grid` | 　数据网格（表格外框 · 行号列 · 表头 · 数据行） | container | active | done |
| `data_page.grid.header` | 　　列头（列名 · 原始类型 · 排序标记） | row | active | done |
| `data_page.grid.row_number` | 　　行号列（行号 / 脏行 / 标删 / 新行） | cell | active | done |
| `data_page.grid.cell` | 　　数据单元格（值 · NULL / 空串 · 脏色） | cell | active | done |
| `data_page.editor` | 　单元格编辑器（格内输入 · 完整编辑弹层） | container | active | done |
| `data_page.cell_menu` | 　单元格右键菜单 | container | active | done |
| `data_page.paste_preview` | 　粘贴预览 | container | active | done |
| `data_page.row_menu` | 　数据行右键菜单 | container | active | done |
| `data_page.row_menu.delete` | 　　「删除行」 | item | active | done |
| `data_page.row_menu.copy_insert` | 　　「复制为 INSERT」 | item | active | done |
| `data_page.detail` | 　单行「字段 · 值」展示形式 | container | active | done |
| `data_page.filter_panel` | 　独立筛选面板（草稿 · 清空 · 应用） | container | active | done |
| `data_page.filter_panel.condition_composer` | 　　添加筛选条件 | container | active | done |
| `data_page.filter_panel.condition_row` | 　　条件行（字段 · 算子 · 值 · 删除） | row | active | done |
| `data_page.filter_panel.sort_composer` | 　　添加排序规则 | container | active | done |
| `data_page.filter_panel.sort_row` | 　　排序键行（列名 · asc / desc · 上移 / 下移 / 删除） | row | active | done |
| `data_page.toolbar.sort` | 　　「排序」按钮 | control | active | done |
| `data_page.toolbar.more` | 　　更多表格工具 | control | active | done |
| `data_page.sort_panel` | 　独立排序面板（草稿 · 清空 · 应用） | container | active | done |
| `data_page.txn_chooser` | 　「开始事务」卡片（隔离级别 · 只读） | container | active | done |
| `data_page.placeholder` | 　占位页（尚未打开 / 正在读取） | container | active | done |
| `data_page.banner` | 　页首横幅（只读 / 断连 / 错误） | control | removed | 已清 |
| `data_page.errors` | 　逐行提交失败列表 | container | active | done |
| `data_page.query_edit` | 　查询结果的单表编辑（复用网格交互与提交流程） | container | active | done |
| `data_page.cell_menu.copy` | 　　「复制」 | item | active | done |
| `data_page.cell_menu.paste` | 　　「粘贴」 | item | active | done |
| `data_page.cell_menu.edit` | 　　「编辑单元格」 | item | active | done |
| `data_page.cell_menu.open_editor` | 　　「打开编辑器」 | item | active | done |
| `data_page.cell_menu.set_null` | 　　「设为 NULL」 | item | active | done |
| `data_page.cell_menu.filter` | 　　「按值筛选」 | item | active | done |
| `data_page.cell_menu.revert` | 　　「还原单元格」 | item | active | done |
| `data_page.row_menu.copy` | 　　「复制行」 | item | active | done |
| `data_page.row_menu.details` | 　　「行详情」 | item | active | done |
| `data_page.row_menu.revert` | 　　「还原更改」 | item | active | done |
| `data_page.paste_preview.cancel` | 　　「取消」 | control | active | done |
| `data_page.paste_preview.stage` | 　　「暂存」 | control | active | done |

### `data_page` 表数据页（整页）

kind `area` · status `active`

- 样式：槽位 `workspace.content`；尺寸 `table_top_height`、`row_height_data`、`grid_padding_start`
- 同步：Linux done（隔离 test_open_view_data_explains_why_rows_are_read_only 和 GTK workspace_root_starts_with_the_existing_toolbar 核对页首工具栏、只读原因及可浏览内容。 v0.2.5 Linux 客户端；§5.1–§5.10 逐条对照 data_page.rs（begin_open / show_open / 四态） 隔离 test_49_table_reconnect.py 核对 SQLite 活动页和后台页的 BrowseTable 次数、同名同数据替换后的草稿冻结、子会话失败后再次激活恢复，以及无草稿时保留旧事务的未知结果。隔离 v02_mariadb_reconnect_probe.py 通过真实表锁触发超时，并用独立 MariaDB 连接核对重连和新编辑的显式提交。）
- 实现备注：自上而下：单行工具条 → 表头上方徽标行 → 逐行错误列表 → 表格外框（网格 / 字段 · 值）→ 占位页。页内保留开始事务配置；筛选、排序、列显隐和导出使用各自的原生工具弹层。表格外框与 Objects 列表共用同一份 .sqarvo-table-frame（外框线宽 frame_border_width、圆角 radius_lg），圆角靠 overflow=hidden 真正裁到内容。行号列 32、表头 26、数据行 32 都只来自 metrics；页面本身不另存一份数字。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 打开表 / 换表 | 清空上一屏的草稿、选中、逐行错误与「最近一次操作」注记，退回按行浏览，占位页写「正在读取表数据」+「等待服务端返回第一页…」，工具条消息同步「正在读取表数据…」 | `src/data_page.rs:4304、src/data_page.rs:4339` |
| load | 同一工作区重新查询，且无未保存数据编辑 | 保留最后成功结果直到新页成功；匹配回执一次更新数据、分页和有效条件。失败保留已加载数据和有效条件 | `src/data_page.rs::show_browse / show_browse_failure` |
| load | 原绑定断开后重新连接同一有效连接档案 | 保留表标签、已加载结果、未提交草稿与浏览条件。活动页立即重读，后台页首次切回时恢复。子会话建立失败后下次激活重试。只有可靠的对象连续身份及原始行基线均确认后才可应用旧草稿。SQLite 和 MariaDB 的现有浏览契约无法证明对象连续性，草稿冻结并显示原因，放弃后可重读。旧事务、过期回执与在途写入不会迁入新会话；即使无草稿，旧事务结果未确认的提示仍随原标签保留。 | `src/tabs/reconnect.rs、src/data_page/reconnect.rs、src/backend/worker.rs` |

### `data_page.toolbar` 单行工具条

kind `container` · status `active` · parent `data_page`

- 样式：槽位 `workspace.content`；尺寸 `table_top_height`、`table_top_button`、`table_top_tx_width`、`table_top_item_gap`、`table_top_group_gap`、`table_top_padding`、`table_tool_button_radius`、`icon_box`
- 同步：Linux done（tests/ui/linux/test_21_data_page_top_toolbar.py：原生工具入口、配置、草稿及格式操作；隔离 GTK data_page::top_toolbar_tests::native_more_reuses_each_tool_and_its_anchor：三档工具可达。）
- 实现备注：直接入口和更多菜单条目复用批准的 symbolic 图标、轮廓、圆角及悬停、按下、已应用和禁用状态。工具栏为单行。左侧是 Tx、状态圆点与事务动作，中间显示加载进度或错误，右侧依次是筛选、排序、列显隐、导出。过程消息随工作区变窄而省略。宽度不足时按导出、列显隐、排序、筛选的顺序收纳到更多表格工具。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 表数据工作区打开 | 保持事务动作与状态可达，工具可以直接打开或经更多入口打开 | `src/data_page.rs::update_tool_overflow` |

### `data_page.toolbar.commit` 「提交」按钮（已移除；提交由状态栏「应用」承担）

kind `control` · status `removed` · parent `data_page.toolbar` · → `status_bar.row1.ops.apply`

- 样式：槽位 `workspace.content`；尺寸 `row_height_data`
- 无障碍：可访问名「提交」；Tab （已移除）原为工具条内第一枚动作按钮
- 同步：Linux removed（工具条提交按钮已从 data_page.rs 删除；提交走 status_bar.row1.ops.apply（RowOp::Apply → on_commit_clicked），在途取消走 status_bar.row1.ops.cancel。）
- 实现备注：本条目已退役，下面记录的是移除前的行为真值：文案随待提交条数变化（提交（N），N = 脏行 + 新行草稿 + 标记删除）；在途时同一按钮变「取消提交」，取消中变「正在取消…」——文案由批次状态决定，不在视图层拼。现在这套文案只作为 QA 观测量由纯函数 `submit_batch::commit_button_label` 计算，不再对应可见控件。可用性现在由数据页显式谓词 `data_page::commit_available()` 给出，状态栏「应用（✓）」读同一谓词（不再读页内按钮的 sensitive）；在途可点即取消、取消中不可点，只读 / 失败 / 断连原因最后覆盖。只读原因一旦成立，提交入口恒禁用，并把原因写进过程消息的 tooltip（不能只靠置灰暗示）。提交顺序：有新行时 `InsertRows` **先行**（整批原子，任一行失败则整批回滚），成功后才提交脏行；插入失败则一条脏行都不提交——避免库里留下半套状态。单批上限 500 行：超出时只执行前 N 条，其余留待下次，工具栏状态详情说明已执行及剩余条数、从状态栏「应用」续传；逐行失败的行留在草稿里，可改完再提交。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 可编辑、有待提交变更、没有 RPC 在途 | 走风险判定后提交：逐行更新与删除按主键定位；按钮文案「提交（N）」，状态行「正在提交 M 条变更（批次 …）：点「取消提交」可在行边界中止」 | `src/data_page.rs:5193、src/data_page.rs:5254、src/submit_batch.rs:436` |
| click | 变更超过 100 行或含删除（本地判定） | 弹「确认提交变更？」：正文给更新 / 删除行数，超过 100 行时追加「变更数超过 100 行的风险阈值…」；按钮 取消 / 确认提交（破坏性，默认取消）；取消则「已取消提交（未发送任何变更）」。服务端要求 acknowledge_risk 时再走同一个对话框 | `src/table_data.rs:535、src/table_data.rs:566、src/data_page.rs:5309` |
| click | 提交在途 | 同一按钮变成「取消提交」且可点：请求取消后显示「正在取消…」，整批回滚、界面保留脏行与编辑文本（不采信任何部分结果），可再次点「提交」重试；取消中 / 已结束的重复点击幂等 | `src/data_page.rs:5222、src/submit_batch.rs:414、src/submit_batch.rs:454` |
| load | 只读 / 已断开 / RPC 在途 / 没有待提交变更 | 按钮禁用（不弹错误）；只读与断连时过程消息的 tooltip 给同一句原因 | `src/data_page.rs:6743、src/data_page.rs:4289` |

### `data_page.toolbar.begin_txn` Tx（开始事务）按钮

kind `control` · status `active` · parent `data_page.toolbar`

- 样式：槽位 `workspace.content`；尺寸 `table_top_tx_width`、`table_top_button`、`icon_box`
- 无障碍：可访问名「开始事务」；Tab 工具条内第一枚动作按钮（「提交」移除后）
- 图标：`transaction.begin`
- 同步：Linux done（隔离 test_unconfirmed_input_guards_and_two_table_tabs 验证 Tx 禁用及零 Begin 请求。test_tx_configuration_read_only_and_rollback_default 验证原生隔离级别、只读事务和回执。隔离 GTK settlement_blocks_row_actions_until_a_fresh_browse 验证 PostgreSQL Read Committed 事务重读后恢复新增、编辑和删除，固定快照事务保持只读。）
- 实现备注：正文显示 Tx，工具提示与可访问名称说明开始事务。事务活动时以 Tx 状态标识及提交、回滚按钮替代。使用当前驱动的事务能力与隔离级别，保留只读选项。待处理的本地变更和在途操作会阻止开始事务。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 有效会话支持事务，当前无事务、无未提交更改及在途操作 | 打开开始事务配置。确认后才发送 BeginTransaction，取消关闭配置。PostgreSQL 开启事务后重新核对网格的写入资格，等当前页重读后再显示可用的行操作。 | `src/data_page.rs::open_txn_chooser` |
| load | 有尚未确认的编辑输入 | 禁用 Tx。处理输入后按现有事务资格恢复。 | `src/data_page.rs::update_buttons` |

### `data_page.toolbar.commit_txn` 「提交事务」按钮

kind `control` · status `active` · parent `data_page.toolbar`

- 样式：槽位 `workspace.content`；尺寸 `table_top_button`、`icon_box`
- 无障碍：可访问名「提交事务」；Tab 有事务时出现在工具条动作区
- 图标：`transaction.commit`
- 同步：Linux done（隔离 test_undo_insert_and_delete_and_discard_inside_transaction 实际 Begin 后验证未确认输入禁用 Commit，Discard 后显式事务仍开启。）
- 实现备注：活动事务显示短文案「提交」，完整可访问名称为「提交事务」。失败时只允许回滚。提交事务要求先处理全部本地变更，包括新增草稿。状态栏「应用」用于将本地编辑发送到会话。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 事务可提交、无本地待处理更改或在途操作 | 发出提交事务请求，收到成功回执后更新状态并安全重读 | `src/data_page.rs::commit_transaction` |
| load | 有未确认输入、本地草稿或写入结果不确定 | 禁用 Commit，保留原会话与可恢复的编辑状态。 | `src/data_page.rs::commit_transaction / update_buttons` |

### `data_page.toolbar.rollback_txn` 「回滚事务」按钮

kind `control` · status `active` · parent `data_page.toolbar`

- 样式：槽位 `workspace.content`；尺寸 `table_top_button`、`icon_box`
- 无障碍：可访问名「回滚事务」；Tab 有事务时出现在「提交事务」右侧
- 图标：`transaction.rollback`
- 同步：Linux done（隔离 test_undo_insert_and_delete_and_discard_inside_transaction 验证未确认输入禁用回滚。test_tx_configuration_read_only_and_rollback_default 验证取消回滚确认与实际回滚。隔离 GTK settlement_blocks_row_actions_until_a_fresh_browse 核对重读失败后保留旧页且禁用删除，成功重读后恢复行操作。）
- 实现备注：活动或失败事务显示短文案「回滚」。回滚使用警示颜色并通过既有风险对话框，默认取消。有本地草稿时说明放弃范围。收到成功回执后丢弃草稿和旧行身份。重读失败时仍可查看旧页，成功重读后才可继续编辑或删除。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 有活动事务（含失败态） | 先确认「回滚事务？」（有脏行时正文写「回滚事务将丢弃数据库侧的变更，并放弃 N 行未提交的界面更改。」），按钮 取消 / 回滚（破坏性，默认取消）；确认后回滚，圆点回到灰 | `src/data_page.rs:5526、src/data_page.rs:4694` |
| load | 有未确认输入 | 先处理正在编辑的内容，再使用原有回滚确认。 | `src/data_page.rs::rollback_transaction` |

### `data_page.toolbar.status_cluster` 工具条状态簇（spinner · 过程消息）

kind `container` · status `active` · parent `data_page.toolbar`

- 样式：槽位 `workspace.content`；尺寸 `table_top_height`、`table_top_group_gap`
- 无障碍：可访问名「操作状态」
- 同步：Linux done（隔离 test_read_only_connection_explains_blocked_cell_edit_in_toolbar、test_losing_workspace_session_preserves_unconfirmed_input、test_insert_failure_hint_is_in_status_cluster_process_message 核对拒绝原因、恢复详情、原输入及真实 SQLite 零写入。 tests/ui/linux/test_09_data_page_status_cluster.py：最近操作留在状态圆点；tests/ui/linux/test_21_data_page_top_toolbar.py：旧结果与失败提示、状态解锁。 单独新增与混合草稿回滚均在过程消息点名必填列，混合草稿明确本次更改未应用并保留新增与待删除行。tests/ui/linux/results/run.UekT3ERw/report.json Q1 隔离 test_48_dispatch_settlement.py 核对丢成功回执时状态簇显示未确认，断开后的恢复入口保留解释。 隔离 q1_mariadb_dispatch_probe.py 核对原生 COMMIT 成功应答丢失后，带驱动错误码的回执显示写入未确认。 隔离 q1_mariadb_dispatch_probe.py 用 Q1.3 后端丢弃 MariaDB 原生 COMMIT OK，核对 mariadb.transaction_lost 显示写入未确认。）
- 实现备注：工具栏中间承载加载 spinner、过程消息与适用的后端恢复按钮。状态圆点位于事务组。加载新页时显示正在查询，旧数据保留并注明。失败显示错误及保留上次成功结果的说明。只读原因在状态 tooltip、徽标和被阻止的操作反馈中可查。已完成操作的简报进入状态圆点或过程状态。断开时恢复按钮的 tooltip 和可访问描述提供会话、输入及事务详情。普通读写失败只显示具体原因及原有逐行错误。仅新增一行也要等待写入回执。驱动报告下游连接中断、响应超时或事务丢失时，过程消息提示写入结果无法确认。断开后恢复入口的可访问描述保留该提示。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 有 RPC 在途 | spinner 可见并转动，消息写「正在读取表数据…」/「正在提交 M 条变更（批次 …）：点「取消提交」可在行边界中止」/「正在取消提交（批次 …）：等驱动在行边界停下，已执行的行会整批回滚…」 | `src/data_page.rs:6570、src/submit_batch.rs:454` |
| load | 读取完成 | 擦掉「正在读取…」，消息位留空（不写行数 / 页码）；最近一次读取摘要只进状态栏那格的 tooltip | `src/data_page.rs:6585、src/data_page.rs:6637` |
| load | 普通操作完成（筛选或排序成功、新增行、更改或放弃草稿、开始事务） | 提示写进圆点 tooltip 末段「最近一次操作：…」，可见过程消息位保持为空（note_action 先清空）；只有「正在…」进行中与 warning / error 才占可见文案 | `src/data_page.rs:6663、src/data_page.rs:2844、src/data_page.rs:3241` |
| load | 新增行提交失败（NOT NULL 字段留空，整批回滚） | 过程消息写全文「插入失败：列 X 不能为空；整批已回滚，库里 0 行变化（错误码）· 草稿保留可重试」（error 色调）。同次应用还有编辑或删除时，消息以「本次更改未应用。」开头。窄时省略号缩略、悬停该文本给全文；不在工具条与编辑器之间新增横幅 / 逐行错误列表，不给「重启 Sqarvo」 | `src/data_page.rs::show_inserted` |

### `data_page.toolbar.status_dot` 事务状态圆点

kind `control` · status `active` · parent `data_page.toolbar`

- 样式：槽位 `workspace.content`；尺寸 `status_dot_diameter`；颜色 `warning_color`、`accent_bg_color`、`error_color`
- 无障碍：可访问名「事务与未提交更改的状态」；Tab 不可聚焦（不占 Tab 位），仍在无障碍树里
- 自绘：没有原生等价物：GTK / Adw 没有「状态圆点」控件；用 GtkBox 与 CSS 按 status_dot_diameter 和主题 token 画圆，外层 GtkButton 提供命中区及可访问说明。
- 同步：Linux done（tests/ui/linux/test_21_data_page_top_toolbar.py::test_tx_configuration_read_only_and_rollback_default：唯一、只读、待提交与最近动作；隔离 GTK data_page::top_toolbar_tests::native_more_reuses_each_tool_and_its_anchor：未确认回执文案。V02 隔离 test_49_table_reconnect.py 核对真实 SQLite 提交成功回执被抑制后，重连及手动刷新均保留上一会话事务结果未确认提示。）
- 实现备注：事务组仅一枚状态圆点，未开启时在 Tx 旁，活动时在 Tx 状态标识前。事务失败优先警示，其后是本地待提交编辑、活动事务及常态。完整可访问名称和提示包含实际事务状态、待提交条数及最近一次操作。重连后仍提示上一会话未确认的事务结果，新的读取和事务状态变化不清除该提示。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| hover | 已打开表 | tooltip 三段：第一段写事务状态 + 脏行 N · 待提交 M 条（含 K 个删除）· 新行 1 行，第二段是事务说明（「自动提交：每条语句自成一个事务」/「事务中：提交事务之前，改动只在当前会话可见」/「事务失败：只能回滚」/「已断开：事务已由后端回滚」），有已发生结果时第三段「最近一次操作：…」（如「第 2 行已标记删除（提交前可撤销）」「已放弃未提交的更改（含新增行）」） | `src/data_page.rs:6883、src/data_page.rs:6671` |
| load | 状态变化（开始 / 提交 / 回滚 / 失败 / 标记删除 / 放弃） | 圆点按失败、草稿、活动事务、常态更新；状态变化本身**不**在过程消息位写任何可见文字 | `src/data_page.rs:6883、src/data_page.rs:4694` |

### `data_page.toolbar.filter` 「筛选」（漏斗）按钮

kind `control` · status `active` · parent `data_page.toolbar`

- 样式：槽位 `workspace.content`；尺寸 `table_top_button`、`table_tool_button_radius`、`icon_box`
- 无障碍：可访问名「筛选」；Tab 工具条次要动作组内第一枚
- 图标：`action.filter`
- 同步：Linux done（tests/ui/linux/test_21_data_page_top_toolbar.py::test_filter_sort_publish_only_success_and_retry：真实 SQLite 筛选、应用与失败重试；tests/ui/linux/mariadb_catalog_probe.py：MariaDB 筛选。 隔离 GTK native_more_reuses_each_tool_and_its_anchor：v2 内嵌资源解析及实际控件图标引用。）
- 实现备注：原生筛选弹层从工具按钮或更多入口锚定。应用成功后入口提示条件数量和摘要。驱动不支持筛选时隐藏入口。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 驱动支持筛选且已加载字段 | 打开独立筛选草稿，保留最后成功的排序 | `src/data_page.rs::open_tool` |

### `data_page.toolbar.columns` 「列显隐」按钮

kind `control` · status `active` · parent `data_page.toolbar`

- 样式：槽位 `workspace.content`；尺寸 `table_top_button`、`table_tool_button_radius`、`icon_box`
- 无障碍：可访问名「列显隐」；Tab 工具组内第三枚，或经更多入口访问
- 图标：`action.columns`
- 同步：Linux done（tests/ui/linux/test_21_data_page_top_toolbar.py::test_columns_search_bulk_visibility_is_local：搜索、恢复与零 RPC；隔离 GTK data_page::top_toolbar_tests::native_more_reuses_each_tool_and_its_anchor：不依赖过滤排序。 隔离 GTK native_more_reuses_each_tool_and_its_anchor：v2 内嵌资源解析及实际控件图标引用。）
- 实现备注：当前工作区有字段即可使用，筛选、排序和写入能力不影响可用性。入口提示可见列总数，隐藏任何数据列时标出当前状态。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 当前表有字段 | 打开原生列显隐弹层 | `src/data_page.rs::open_tool` |

### `data_page.toolbar.columns.card` 列显隐弹层（搜索 · 复选 · 批量操作）

kind `container` · status `active` · parent `data_page.toolbar.columns`

- 样式：槽位 `overlay`；尺寸 `table_tool_panel_width`、`table_tool_panel_radius`、`table_tool_button_radius`、`table_top_button`、`column_list_max_height`、`gap_xl`、`icon_box`；颜色 `popover_bg_color`、`popover_fg_color`、`sqarvo_separator`、`sqarvo_brand_mid`、`sqarvo_brand_on_mid`
- 无障碍：可访问名「列显隐」
- 图标：`action.columns`
- 原生控件：gtk:GtkPopover
- 同步：Linux done（隔离 test_unconfirmed_input_guards_and_two_table_tabs 验证编辑期间拒绝全部隐藏并保留缓冲。test_columns_search_bulk_visibility_is_local 验证原生搜索、单列和全部显隐。）
- 实现备注：与筛选、排序、导出共用原生弹层外框和标题。字段名与勾选在左，类型在右，底栏显示可见总数与批量动作。搜索只匹配已加载字段的名称或原始类型。勾选立即更新网格。全部可见时按钮为「全部隐藏」，部分或全部隐藏时为「全部显示」。批量操作始终作用于所有字段。保留行号、当前页、列顺序及手动宽度。当前单元格选区随可见字段变化而失效，仍有效的整行选区保留。整行复制、INSERT 和导出仍包含完整字段。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 面板打开 | 勾选更新单列。批量按钮按当前状态更新所有数据列。可见字段变动清除单元格选择并保留仍有效的整行选择。列显隐零 RPC。 | `src/data_page.rs::toggle_all_columns` |
| click | 当前字段有活动输入 | 拦下隐藏该字段或全部隐藏的请求，并提示先暂存或取消；其他字段可正常显隐。 | `src/data_page.rs::on_column_choice_toggled` |

### `data_page.toolbar.export` 「导出」按钮

kind `control` · status `active` · parent `data_page.toolbar`

- 样式：槽位 `workspace.content`；尺寸 `table_top_button`、`table_tool_button_radius`、`icon_box`
- 无障碍：可访问名「导出」；Tab 工具组最后一枚，或经更多入口访问
- 图标：`action.export`
- 同步：Linux done（tests/ui/linux/test_21_data_page_top_toolbar.py::test_export_menu_table_and_empty_table_paths：格式入口、空表状态、取消并写出空表 SQL。 隔离 GTK native_more_reuses_each_tool_and_its_anchor：v2 内嵌资源解析及实际控件图标引用。 隔离 d04_sqlserver_probe.py 在 SQL Server 2022 与 2025 通过原生导出入口写出当前页 CSV 和 INSERT。）
- 实现备注：工具入口只打开格式菜单。表分页与查询结果沿用原导出流程。支持已验证快照的驱动可从已加载的空表转储 DDL。SQL Server 允许导出已加载行。在途操作禁用导出。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 当前工作区有可导出数据或是已加载的空表 | 打开格式菜单。文件流程从选择格式开始 | `src/data_page.rs::open_tool` |

### `data_page.export_menu` 导出菜单（三项出口）

kind `container` · status `active` · parent `data_page`

- 样式：槽位 `overlay`；尺寸 `table_tool_panel_width`、`table_tool_panel_radius`、`table_tool_button_radius`、`table_top_button`、`column_list_max_height`、`gap_xl`、`icon_box`
- 图标：`action.export`
- 原生控件：gtk:GtkPopover
- 同步：Linux done（tests/ui/linux/test_21_data_page_top_toolbar.py::test_export_menu_table_and_empty_table_paths、test_query_export_menu_and_shortcut_reuse_loaded_results：三格式入口及原 SQL 两出口。 隔离 GTK native_more_reuses_each_tool_and_its_anchor：v2 内嵌资源解析及实际控件图标引用。 隔离 d04_sqlserver_probe.py 在 SQL Server 2022 与 2025 验证 CSV 和 INSERT 直达文件选择，整表转储隐藏。）
- 实现备注：表数据导出使用顶部工具的原生弹层外框、标题及关闭按钮。原生弹层列出 CSV (.csv)、INSERT 语句 (.sql)、转储表 (.sql)，每行左侧使用批准的导出图标和格式名，右侧独立显示扩展名与前进图标。支持快照的驱动提供范围选择及整表转储。SQL Server 仅导出当前页，选格式后直接进入文件及确认流程。查询结果维持原有 CSV 与 INSERT 两项，范围为已加载结果。

### `data_page.export_menu.csv` CSV (.csv)

kind `item` · status `active` · parent `data_page.export_menu`

- 样式：尺寸 `font_ui`、`font_status`、`table_top_button`、`table_tool_button_radius`、`icon_box`
- 无障碍：可访问名「CSV (.csv)」
- 图标：`action.export`
- 同步：Linux done（tests/ui/linux/test_47_whole_table_export.py：整表 CSV 三页回读、无主键与截断拒绝。test_21_data_page_top_toolbar.py::test_hidden_columns_still_export_all_fields：当前页保留全部列和取消清理。 MariaDB 隔离用例 csv-cancel_in_flight：取消锁住的导出，从对象树重开同一标签并独立回读。 隔离 d04_sqlserver_probe.py 在 SQL Server 2022 与 2025 从第二个 Database 的当前页写出 CSV，并回读样本值。）
- 实现备注：支持快照时可在当前页与整张表中选择，默认当前页。SQL Server 直接导出当前页。确认标题「导出已加载的 N 行为 CSV？」/「导出整张表为 CSV？」；正文给写出口径（空字段 = SQL NULL、空字符串写成空引号串、二进制写占位 (BLOB n bytes)、Decimal 保留原文、日期时间 ISO 8601）与截断警告。公式注入防护开关**只给 CSV**（文本值以等号 / 加号 / 减号 / at 号 / 制表符 / 回车开头时前置单引号），默认开启。文件对话框标题「导出为CSV」、过滤 *.csv、默认 sqarvo-export.csv；目标已存在时再确认一次，默认不覆盖。整表 CSV 按当前排序与筛选读取同一个已提交快照。缺少稳定主键、无法验证排序或筛选的稳定性、无法验证快照或遇到截断值时明确失败。确认框说明在线导出的适用范围。取消和失败保留原目标。当前页导出的数据口径：写页面当前的值，含未提交编辑（对话框里写明）。取消时等待快照释放确认。若原数据页会话已关闭，数据页进入断开状态。从对象树再次打开表可重建该标签的会话。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 有已加载行 | 选范围 → 选文件 → 确认「导出已加载的 N 行为 CSV？」→ 写文件；完成提示写已写行数、截断数与防护开关状态；在文件对话框取消则不写文件、不报错 | `src/export_ui.rs::choose_range、src/export_ui.rs::confirm、src/export_ui.rs::run_whole_table_export` |
| click | 当前页计划为空 | 提示「没有可导出的行」，不进入文件选择器（转储表例外：空表也允许，只写建表语句） | `src/export_ui.rs::choose_range` |

### `data_page.export_menu.insert` INSERT 语句 (.sql)

kind `item` · status `active` · parent `data_page.export_menu`

- 样式：尺寸 `font_ui`、`font_status`、`table_top_button`、`table_tool_button_radius`、`icon_box`
- 无障碍：可访问名「INSERT 语句 (.sql)」
- 图标：`action.export`
- 同步：Linux done（tests/ui/linux/test_47_whole_table_export.py::test_whole_table_export_uses_complete_snapshot[insert-keyed]：按实际原生流程保存并在另一连接重放三页 INSERT。insert-binary 核对二进制拒绝和临时文件清理。 与整表 CSV 共用取消与标签重连路径。用例见 q1_mariadb_export_probe.py::test_mariadb_whole_table_export[csv-cancel_in_flight]。 隔离 d04_sqlserver_probe.py 在 SQL Server 2022 与 2025 核对实际导出文件的三段式表名和 Unicode 字符串。）
- 实现备注：范围同样问当前页 / 整张表；确认标题「导出已加载的 N 行为 INSERT 语句？」/「导出整张表为 INSERT 语句？」。写出口径：一行一条 INSERT INTO 目标表 (列清单) VALUES (值清单);（LF 行尾）；NULL 写 NULL、空串写空引号串；数字 / Decimal 原文；日期时间加引号 ISO 8601；BLOB 写 NULL（客户端拿不到原始字节），文件末尾注释写明数量。整表 INSERT 按当前排序与筛选读已提交快照，要求稳定主键、可验证的一致性与未截断的值。遇到二进制值时停止发布。确认框说明在线导出的适用范围。标识符与字符串按驱动：SQLite 双引号，MariaDB 反引号 + 反斜杠转义。SQL Server 当前页使用 Database、Schema、表的三段式名称、方括号、Unicode 字符串和 BIT 字面量。文件对话框标题「导出为INSERT 语句」、过滤 *.sql、默认 sqarvo-insert.sql。目标表名（查询结果导出时才需要推导）：只接受**唯一一个**顶层 FROM（跳过字符串 / 注释 / 括号）并取 `[库.]表` 的最后一段；JOIN 外的第二个 FROM、`FROM (`、没有 FROM 时推断不出，写占位名 `result` 并在文件头加注释「结果集不携带来源表名：目标表写成占位名 result，导入前请替换成真实表名。」。取消时等待快照释放确认。若原数据页会话已关闭，数据页进入断开状态。从对象树再次打开表可重建该标签的会话。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 有已加载行 | 选范围 → 选文件 → 确认 → 写 SQL 脚本；不做公式注入防护（SQL 不经过表格软件）；当前页有截断单元格时在文件末尾追加注释。SQL 文件头的来源名将回车和换行转义为可读文本，INSERT 的限定标识符保留原值。 | `src/export_ui.rs::choose_range、src/export_ui.rs::confirm、src/export.rs::sql_literal` |

### `data_page.export_menu.dump` 转储表 (.sql)

kind `item` · status `active` · parent `data_page.export_menu`

- 样式：尺寸 `font_ui`、`font_status`、`table_top_button`、`table_tool_button_radius`、`icon_box`
- 无障碍：可访问名「转储表 (.sql)」
- 图标：`action.export`
- 同步：Linux done（tests/ui/linux/test_47_whole_table_export.py::test_whole_table_export_uses_complete_snapshot[dump-keyed]：在另一连接执行原生定义并重放三页。test_21_data_page_top_toolbar.py::test_export_menu_table_and_empty_table_paths：空表写出实际 DDL。 数据页整表导出共同取消与重连路径见 MariaDB 隔离用例 csv-cancel_in_flight。 隔离 d04_sqlserver_probe.py 在 SQL Server 2022 与 2025 校验已加载表仍隐藏无快照能力的转储格式。）
- 实现备注：**不问范围**（天然整表）：确认标题「转储表 <表名>？」。文件内容：文件头注释（Sqarvo 导出：表名与列数）→ 可选注释 → 建表语句（原生完整定义）→ 每行一条 INSERT。定义、列名及符合当前筛选的行来自同一快照。空表也允许导出，只写建表语句；默认文件名 <表名>.sql，文件对话框标题「导出为SQL 脚本」。无稳定主键、无法验证快照、遇到截断值或二进制值时明确失败。确认框说明在线导出的适用范围。树中表节点右键转储与数据页转储共用后台快照读取和原子发布流程。取消时等待快照释放确认。若原数据页会话已关闭，数据页进入断开状态。从对象树再次打开表可重建该标签的会话。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 已打开表且驱动支持已验证快照。SQL Server 当前隐藏此项 | 选文件 → 确认「转储表 <表名>？」→ 进度对话框（已写行数）与「取消」；仅完成后原子发布 | `src/export_ui.rs::begin、src/export_ui.rs::confirm、src/export_ui.rs::run_whole_table_export` |

### `data_page.badges` 表头上方徽标行

kind `container` · status `active` · parent `data_page`

- 样式：槽位 `workspace.content`；尺寸 `row_height_data`、`gap_sm`；颜色 `sqarvo_brand_soft`、`sqarvo_brand_on_soft`
- 无障碍：可访问名「表状态徽标」
- 同步：Linux done（隔离 q1_mariadb_table_data_probe.py 用真实 MyISAM 表验证能浏览、只读徽标有解释、F2 不打开编辑器且零写入请求。隔离 test_open_view_data_explains_why_rows_are_read_only、test_read_only_and_preview_isolated_by_tab、test_read_only_connection_explains_blocked_cell_edit_in_toolbar 核对视图、无主键及只读连接的独立说明。 §5.1 表头上方徽标行 / §5.6 权限不足；update_badges + show_failure。隔离 test_open_view_data_explains_why_rows_are_read_only 验证真实 SQLite 视图没有无主键徽标。 隔离 GTK postgresql_system_catalog_explains_object_read_only 验证已声明行编辑能力的 PostgreSQL 系统表仍显示对象级只读原因。）
- 实现备注：六类徽标：只读 / 无主键 / 视图（写种类名）/ 无权限 / 未统计 / 驱动不支持排序筛选；每枚带解释性 tooltip 和可访问描述，有任意一枚时整行可见。「无主键」徽标用于无主键表。视图和物化视图使用对象类型徽标。不随状态变化消失：用户不用去看禁用的按钮猜为什么不能编辑。「无权限」在读取或提交返回 permission 类错误码时置上，不只靠一句状态行。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 打开表（可叠加权限 / 统计 / 能力位结果） | 按条件逐枚追加：只读（tooltip 给具体原因；PostgreSQL 系统目录显示「只读：系统目录」）、无主键（「无主键表：不能稳定定位行，因此只读；浏览、排序、筛选与计数仍可用」）、视图（「视图：数据来自查询定义，编辑受限…」）、无权限（「当前账号对该对象没有权限…」）、未统计（「精确计数超过预算，已跳过…」）、驱动不支持排序/筛选。有主键的 MariaDB 非事务表显示只读徽标并阻止行编辑。 | `src/data_page.rs:4476` |
| load | 读取 / 提交返回 permission 类错误 | 置上「无权限」徽标并常驻，直到重新打开表 | `src/data_page.rs:4609` |

### `data_page.grid` 数据网格（表格外框 · 行号列 · 表头 · 数据行）

kind `container` · status `active` · parent `data_page`

- 样式：槽位 `workspace.content`；尺寸 `table_grid_row_height`、`table_grid_header_height`、`table_grid_row_number_width`、`table_grid_column_min`、`table_grid_column_max`、`table_grid_line`、`table_grid_inset`；颜色 `theme_bg_color`、`theme_fg_color`、`sqarvo_data_grid_line`
- 无障碍：可访问名「数据网格」
- 原生控件：gtk:GtkColumnView + GtkMultiSelection + GListModel
- 同步：Linux done（隔离 test_25_data_page_clipboard.py 验证网格 Ctrl+C/V、Shift+F10、Esc 与整批暂存后原生焦点和单次 Ctrl+Z。test_23_data_page_selection.py 验证选区、拖动、翻页、详情与双标签。 S30 test_45_structure_linkage.py 核对脚本部分执行、脏草稿保护、已确认改名复用标签和删除留存失效标签。 V02 隔离 test_49_table_reconnect.py 与 v02_mariadb_reconnect_probe.py 核对草稿值留在原网格，同名且同数据时仍禁止应用旧草稿，放弃后可刷新并编辑新读回的行。）
- 实现备注：原生单行表头、普通行号首列、虚拟化数据行。横纵分隔线用弱主题 token，网格独立度量。各表工作区独立持有 None / Cells / Rows、焦点和 Shift 锚点。选中目标绑定当前会话、表、页代次、稳定行列身份；原生 GtkMultiSelection 只呈现整行选择。工厂重绑恢复当前格状态。成功替换数据页、换表或断连时清除旧目标。列显隐变动使 Cells 失效，仍有效的 Rows 保留。已加载的无主键行与本地新行均有独立的页内身份，写入资格由草稿与原有写入保护决定。会话失效时已加载值和草稿仍可查看。新会话重读原页后，只有可靠的对象连续身份和行基线均确认后才可提交。无法证明对象连续性时，保留草稿并禁止提交，即使同名对象的结构和数据完全相同。精确结构变更使旧列与主键证据失效。干净页重新读取，含未提交草稿的页保留原数据并停止写入。已确认改名迁移原数据标签，已确认删除保留失效标签及其草稿。首载与双击列边界均按当前完整加载页的表头与单元格呈现文本、内距测量，在 table_grid_column_min 和 table_grid_column_max 内取值。拖动可以超过自动宽度上限。拖动和双击设置的用户宽度在翻页、排序、筛选、刷新和列显隐时保留。表身份或列定义变化时重建。切档从用户设定的原始档位换算。横向滚动条常驻可见（关掉 overlay 自动淡出），宽表只横向滚动、不挤压右侧信息面板；窗口最大化后横向滚动位置回到第一列。滚动到底**不**自动取下一页（与 offset 分页互斥），翻页只由状态栏分页器驱动。页码与总数只在状态栏分页器出现一次（status_bar.row1.pager / .summary）：三态是「共 N 行」/「约 N 行」（估计值必须带「约」）/「共 ? 行」（总数未知或计数超时写问号，不编造数字；Linux 未知时只写页码，Windows 写「共 ? 行」）；计数超预算时写「未统计（超出计数预算）」并出现「未统计」徽标。每页 500 行（TABLE_PAGE_SIZE，实际 page_size 随第一页返回）；翻页 = 整页替换 + 回到顶部。刷新（状态栏 ⟳ / 表菜单）走**同一条** dirty_guard：有脏行 / 标删 / 新行时被拒绝并说明原因，按钮禁用时 tooltip 附同一句——数据页只给谓词与文案，按钮本身在 status_bar。末页需要总页数：总数未知时 can_last = false（按钮禁用），点了也不发请求，状态行写「<动作>不可用（没有对应页）」；驱动不声明 totals 与非精确计数同一写法（不显示总数）。新行占位行是**网格里的最后一行**（行号列写 +，行号 0 = 尚未落库）：提交成功后按返回的主键定位再赋真实行号；整批全部省略时提交即 INSERT DEFAULT VALUES（自增 / 默认值列由数据库填）。空表、筛选无结果和深页返回空结果时照常显示表头，并分别提示「没有数据行」「没有匹配的数据行」或带 offset 的空页。新增草稿出现时收起提示。读取错误和断连沿用真实状态。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 第一页 0 行（空表 / 筛选无结果 / offset 越界） | 保留表头和网格，按结果显示空态文案。可编辑时点「新增行」出现 + 草稿行并收起空态文案 | `src/data_page.rs::show_open / empty_grid_message` |
| click | 可编辑且没有待插入行（入口：状态栏行操作组 +，工具条与菜单里都没有） | 在末尾追加一行草稿并进入可编辑态：有默认值的列显示数据库默认值原文、自增 / 无默认列写「省略（交给数据库默认值）」；已有待插入行时先选中它并写「已经有一行待插入的新行：先提交或放弃它」，不再追加；每格双击填值，点「提交」才发 InsertRows | `src/data_page.rs::begin_insert / insert_cells / open_editor` |
| load | 打开表 / 翻页 / 刷新（无未提交更改） | 整页替换并写「正在读取 offset N …（<动作>）」；成功后回到第一行；翻页中再翻页写「上一页仍在读取：稍候再翻页」，不发第二次请求 | `src/data_page.rs::navigate / show_open / scroll_to_top` |
| load | 有未确认输入、脏行、标记删除或新行草稿 | 翻页、排序、筛选和刷新拒绝发出请求。未确认输入先提示暂存或取消，已暂存草稿提示提交或放弃。 | `src/data_page.rs::dirty_guard / navigate / apply_browse_options` |
| scroll | 滚到本页最后一行 | 不自动取下一页（offset 分页互斥），页脚不出现「加载更多」 | `src/data_page.rs::build_columns / navigate` |
| key Up / Down / Left / Right / Shift+方向键 / Ctrl+A / Esc / Tab | 表数据网格获得焦点 | 方向键移动单元格焦点或整行模式的行焦点，Shift 扩展连续范围。Ctrl+A 按当前模式选满本页。无选区时默认选可见数据格，全隐藏时使用整行。Esc 清选区。普通 Tab 使用原生焦点导航。 | `src/data_page/selection.rs::grid_key` |
| key Ctrl+C / Ctrl+V / Shift+F10 / Menu | 表数据网格浏览焦点，当前有相应的选择 | 复制跟随 Cells 或 Rows 语义，粘贴只接受 Cells，右键菜单键打开当前逻辑焦点对应的原生菜单。编辑器和 SQL 输入控件保留自己的键盘命令。 | `src/data_page/selection.rs::grid_key` |
| key Ctrl+Z | 表数据网格浏览焦点且存在可撤销的本地操作 | Ctrl+Z 撤销当前工作区最后一笔有效操作。编辑、标删、新增、恢复格、恢复行和整批粘贴分别保留差量；每标签最多 100 笔或 8 MiB，应用合计 32 MiB，超限淘汰最旧记录。数据库已应用或结果不确定的变更不能通过本地撤销恢复。 | `src/data_page/history.rs::undo_local` |
| key Ctrl+S | 表数据网格浏览焦点且有可应用的本地草稿 | Ctrl+S 走应用本地草稿入口及风险确认；显式事务仍需独立 Commit。 | `src/data_page/selection.rs::grid_key` |

### `data_page.grid.header` 列头（列名 · 原始类型 · 排序标记）

kind `row` · status `active` · parent `data_page.grid`

- 样式：尺寸 `table_grid_header_height`、`table_grid_resize_hit`、`table_grid_font`、`table_grid_cell_padding`、`font_weight_title`；状态 hover=`sqarvo_brand_soft`
- 无障碍：可访问名「（列名 · 原始类型及已生效排序）」
- 同步：Linux done（test_22_data_page_grid.py::test_full_page_fit_and_inspector：真实点击、拖宽、双击、横滚、零 RPC。test_21_data_page_top_toolbar.py::test_browse_multi_key_and_filter_return_to_first_page：已生效排序的值与优先级。）
- 实现备注：表头只有**一行**：标题文本是「列名 · 原始类型」（类型为空时只写列名）；整个标题可点，不是只有文字。主键标记只出现在声明了它的实现里（Windows 写「· PK」）；Linux 的表头不带主键标记，主键进信息面板的列页与徽标。拖动和双击把手由 GTK 原生处理。列头点击避开 table_grid_resize_hit 两侧边缘，避免边界操作触发 Inspector。排序标记跟在标题末尾（↑ / ↓ / ↑2），取独立排序面板最后一次查询成功的排序；表头点击仍打开列属性。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 该列存在（按下和松开均在表头正文） | 信息面板切到该列的列页（与树上列节点同一个页面，不重发 RPC）；**不改排序** | `src/data_page.rs::refresh_header_tooltips / publish_column_info` |
| load | 打开表 / 排序成功生效 / 列显隐变化 | 标题写「列名 · 原始类型」，有排序键时追加 ↑ / ↓ / ↑2（多键时每键均带优先级）；tooltip「点击查看列属性：<完整表头>」 | `src/data_page.rs::refresh_header_titles / refresh_header_tooltips` |
| drag | 指针落在列右缘的拖宽把手 | 改列宽并记为**用户宽度**（翻页 / 刷新 / 自动列宽都不再覆写）；双击把手按完整当前加载页自适应，同样记为用户宽度 | `src/data_page.rs::on_column_width_changed / fitted_width` |

### `data_page.grid.row_number` 行号列（行号 / 脏行 / 标删 / 新行）

kind `cell` · status `active` · parent `data_page.grid`

- 样式：尺寸 `table_grid_row_number_width`、`table_grid_cell_padding`、`font_status`、`font_weight_heading`；颜色 `accent_bg_color`
- 无障碍：可访问名「（行号或状态标记，说明含具体状态）」
- 同步：Linux done（隔离 test_25_data_page_clipboard.py 实际右击未选及已选行号，保留多行、切换行目标、零表请求。test_23_data_page_selection.py 验证原生整行选择、全隐藏和滚动。）
- 实现备注：标题 #，右对齐等宽。宽度按当前有效页最大实际行号及所有标记预留，至少为 table_grid_row_number_width。同页稳定，无额外计数，不可拖宽，横滚时随其他列滚动。状态依次为服务端行不可用 !N、新行 +、本地标删 ×N、脏行 ●N、普通位置 N。行号使用有效页 offset 与页内位置，不使用主键。放弃本地改动会清除 ●N 和 ×N，并移除 + 草稿行。服务端报告行不存在时保留错误与草稿信息，提示该行已删除。●N 的颜色是系统强调色（语义色），脏单元格的浅底是品牌浅档——两者刻意不同：一个是「有未提交的更改」，一个是「改过的格子」。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 行已加载 | 普通行写行号（tooltip「第 N 行」）；脏行写「●N」（「第 N 行 · 有未提交的更改」）；标删写「×N」（「第 N 行 · 已标记删除（提交前可撤销）」）；新行写「+」（「新行 · 尚未提交（双击单元格填值）」）；服务端报告该行已经不存在时写「!N」，提供不同的可访问说明，并禁止继续编辑 | `src/data_page.rs::build_columns / size_row_number / show_applied` |
| hover | 行号格有标记 | tooltip 说明这一格为什么不是普通数字（有未提交的更改 / 已标记删除（提交前可撤销）/ 已删除 / 新行尚未提交） | `src/data_page.rs::build_columns` |
| click | 真实可见行号 | 单击选一整行。Ctrl 可增减非连续的行，Shift 扩展连续区间，左键拖动可在当前页自动滚动继续扩展。选整行时清除单元格选择。全隐藏数据列时仍可选择行。 | `src/data_page/selection.rs::install_grid_selection` |
| right_click | 右击当前绑定的行号 | 未选行号先单选所在行，已选行号继续保留多行选区，然后打开数据行菜单。空白区域保持选择。 | `src/data_page/selection.rs::install_grid_selection` |

### `data_page.grid.cell` 数据单元格（值 · NULL / 空串 · 脏色）

kind `cell` · status `active` · parent `data_page.grid`

- 样式：尺寸 `table_grid_row_height`、`table_grid_font`、`table_grid_cell_padding`、`font_weight_cell`；颜色 `sqarvo_brand_soft`、`sqarvo_brand_on_soft`、`accent_bg_color`、`accent_fg_color`、`accent_color`；状态 selected=`sqarvo_brand_soft`、focus=`accent_color`
- 无障碍：可访问名「（行内容：单元格值）」
- 同步：Linux done（隔离 test_25_data_page_clipboard.py 实际右击选区内和未选格、拒绝截断复制粘贴；test_23_data_page_selection.py 验证原生格选择和右击焦点带入详情。）
- 实现备注：Cells 选区底色与焦点描边覆盖原生单元格容器及其内边距。标签保留值内容与可访问选中态。SQL NULL 写「NULL」并提供弱色斜体及可访问说明；文本 NULL 按普通文本显示并提供类型说明。空串显示一对双引号。新增行的默认表达式、显式 NULL 与省略状态分开。数值右对齐，文本左对齐，二进制沿用摘要。单行显示可省略，实际精度和类型保留在值模型。可编辑文本可在已有编辑器查看已加载全文。可用时也可按实际值导出。脏单元格是品牌浅档实底 + 对应深色前景（成对写，选中行里也不继承白字）；标记删除的行整行删除线 + 压暗。服务端截断的值在 Tooltip 与可访问说明追加「该值被截断：不能编辑（提交截断值会写坏数据）」，且不允许进入编辑。工厂解绑重置文本、说明、提示和状态类。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 行存在 | 单击只选择该格。Ctrl 增减单格，Shift 按可见字段顺序扩展矩形。左键拖选可滚动当前页。选择不改数据、不发数据库请求。 | `src/data_page/selection.rs::install_grid_selection / grid_hit` |
| double_click | 明确单一单元格且可编辑 | 打开编辑（见 data_page.editor）；不可编辑时状态行给具体原因：「该行已标记删除：撤销删除后才能编辑」「列 X 的值被服务端截断…」等，不弹空编辑器 | `src/data_page/selection.rs::install_grid_selection + src/data_page.rs::open_editor / edit_block_reason` |
| right_click | 真实可见数据格 | 右击选区外的格时只选该格。右击当前 Cells 选区内保留原范围并把该格设为焦点。数据格不会弹出整行命令菜单。 | `src/data_page/selection.rs::install_grid_selection` |
| right_click | 右击当前绑定的数据单元格且没有未确认的编辑输入 | 未选格清除旧选择并单选该格，选区内保留整个 Cells 选区并将右击格设为焦点。打开单元格菜单，零数据修改和查询。 | `src/data_page/selection.rs::install_grid_selection` |

### `data_page.editor` 单元格编辑器（格内输入 · 完整编辑弹层）

kind `container` · status `active` · parent `data_page`

- 样式：槽位 `overlay`；尺寸 `table_grid_font`、`font_weight_cell`、`table_grid_cell_padding`、`table_grid_line`、`table_tool_panel_width`、`table_tool_panel_radius`、`column_list_max_height`；颜色 `accent_color`、`error_color`
- 无障碍：可访问名「编辑单元格」
- 原生控件：gtk:GtkText / GtkCheckButton / GtkPopover + GtkEntry + GtkTextView + GtkCalendar + GtkSpinButton
- 自绘：GTK 没有完整的日期时间编辑控件。复用原生 GtkCalendar 和时分秒 GtkSpinButton 组成选择器（L2）。
- 同步：Linux done（隔离 test_24_data_page_editing.py 验证 Native Entry、Boolean、长文本、日期秒与手输精度、输入保护及 SQLite 实写。test_10_data_page_insert_editor.py 验证 Value/NULL/Default 与真实 SQLite 三态写入。test_13_data_page_datetime_picker.py 验证原值警告。隔离 GTK 验证强类型 JSON 多行与切出回挂。 格内文本改用原生 GtkText 后，run.IRdD6MQa 复验可访问文本框、鼠标与键盘、非法输入保留、滚动重绑、密度切换及关闭守卫。 V08 隔离 test_v08_inline_focus.py 核对 Enter、Esc、Tab、网格空白、非法输入保留和本地撤销。隔离回归核对滚动回挂、两表页隔离和完整编辑器取消。见 tests/ui/linux/results/run.tLFI2pkf/report.json。 最终导航复验见 tests/ui/linux/results/run.C72y90eY/report.json。 SQL Server 2022、2025 独立回读同批计算键重用和长字段截断，核对回读不完整的原行不能继续写，邻行保留实际键和值。 PostgreSQL 隔离浏览探针核对生成主键同批转移、完整原生回读及长字段回读不足。MySQL 临时库探针使用真实触发器改写主键，核对更新结算后刷新。）
- 实现备注：每个工作区只有一个活动编辑目标。文本使用「格内值」可访问名称。编辑器按稳定的工作区、加载页、行和字段身份回挂；虚拟化控件不持有业务状态。格内文本占用原值的内容区，沿用网格字体和对齐，整格描边承载焦点。完整弹层使用统一工具弹层主题，分开显示字段标题和原始类型。长文本和 JSON 用原生多行输入。原有 SQL 结果编辑器沿用既有呈现及相同类型转换、资格和草稿模型。新行打开时显示实际 Value / NULL / Default 状态。选 Value 后空字符串也可明确暂存；Default 继续省略字段，由数据库计算默认、自增或隐式值。NULL 仅可空列可用。日期时间字段（强类型 Date/Time/Datetime/Timestamp，以及 SQLite 声明为这些类型、实际以 Text 返回的列）用 `GtkEntry` + `GtkMenuButton`（`linked` 组合）：点日历按钮弹出独立 `GtkPopover`，面板里 `GtkCalendar` 选年月日、分隔线下三个带 Hour / Minute / Second 标题的 `GtkSpinButton` 选时分秒、底部「现在 / 应用」。面板打开时按输入框文本同步控件；旋钮显示两位、范围 0–23/0–59；手动输入格式不合法时输入框就地标红（空文本例外，保留新行省略语义）。它只是文本框的另一入口，写回文本按字段投影 Date=YYYY-MM-DD / Time=HH:MM:SS / Datetime·Timestamp=YYYY-MM-DD HH:MM:SS，NULL / 省略 / 提交路径完全不变。面板没有额外说明文字；日历保持自然宽度并居中，时间行旋钮等宽，两者左右对齐。选择器精度到秒：原值带小数秒或时区时仍可直接编辑文本框保留；无法解析为日期时间的原值（SQLite 列里存了任意文本）会以当前时间初始化，并显示点名原值的警告说明应用会覆盖；新行空初值只初始化选择器、不写文本框，「省略该列」的默认语义不变。选择 NULL 或 Default 时选择器与文本框同步禁用。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| double_click | 单一可编辑格 | 短 CHAR/VARCHAR 文本与简单数值格进入单行原生编辑，Boolean 使用紧凑原生复选控件。长文本、JSON、NULL、日期时间、新行和其他支持的复杂值打开完整弹层。初始文本保留，光标在末尾。MySQL 更新后须刷新当前页确认数据库端主键。PostgreSQL 或 SQL Server 缺少完整回读时保留已提交状态，刷新当前页后才可继续编辑或删除该行。 | `src/data_page/editing.rs::start_grid_editor` |
| key F2 / Enter | 网格浏览且只有一个明确格 | F2 或 Enter 走同一个混合编辑入口。多选保持浏览。 | `src/data_page/selection.rs::grid_key` |
| key Enter / Tab / Shift+Tab / Esc | 格内编辑且输入法当前没有正在组合的文本 | Enter 校验并暂存，下一行保持同字段；Tab 和 Shift+Tab 在本页向后或向前到可操作格，边界退出编辑并交还原生焦点导航。失败保留输入和焦点并说明原因。Esc 取消本次输入。 | `src/data_page/selection.rs::grid_key / advance_edit` |
| click | 正在格内编辑，单击其他格、网格空白或将焦点移到其他控件 | 合法输入先校验再暂存。非法输入保留在当前格并标记错误。网格虚拟化回收或工作区切换时继续保留活动输入。暂存是本地操作。 | `src/data_page/editing.rs::finish_inline` |
| click | 完整弹层内应用合法输入 | 重新核对工作区、页、稳定行列、草稿资格，然后暂存。取消、Esc 和点击外部网格时放弃本次输入。切到其他标签仍保留原工作区编辑。 | `src/data_page/editing.rs::FullEditor / src/data_page/selection.rs::resolve_full_target` |
| load | 日期时间字段打开，含新增行 | 日历和时分秒选择器写回到编辑文本。手输小数秒与时区按原有转换处理；无法解析的现存值显示覆盖警告。 | `src/datetime_picker.rs::attach` |

### `data_page.cell_menu` 单元格右键菜单

kind `container` · status `active` · parent `data_page`

- 样式：槽位 `overlay`
- 无障碍：可访问名「单元格菜单」
- 原生控件：gtk:GtkPopoverMenu
- 同步：Linux done（隔离 test_25_data_page_clipboard.py 实际右击及 Shift+F10 打开原生菜单，读可访问项与禁用态，Esc 保留选区；空白不弹。同文件 test_read_only_and_preview_isolated_by_tab 验证对应只读菜单仅显示一条简明原因，且表页仍提供完整说明。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| right_click | 当前页绑定的数据格，无未确认的输入 | 打开原生菜单。两组依序为「复制」「粘贴」「编辑单元格」「打开编辑器」「设为 NULL」和「按值筛选」「还原单元格」。不可用项显示禁用原因。只读原因在菜单中以简明标题显示一次，详细说明由表页状态提供。回调复核打开时的工作区、会话、表、页、布局、选择和草稿版本。 | `src/data_page/selection.rs::install_grid_selection + src/data_page/clipboard.rs::show_grid_menu` |
| key Shift+F10 / Menu / Esc | 表数据网格有单元格逻辑焦点，或菜单已经打开 | 菜单键按逻辑焦点打开原生菜单。Esc 关闭菜单并保留选区。 | `src/data_page/selection.rs::grid_key` |

### `data_page.paste_preview` 粘贴预览

kind `container` · status `active` · parent `data_page`

- 样式：槽位 `dialogs`；尺寸 `gap_sm`、`table_grid_row_height`
- 无障碍：可访问名「粘贴预览」
- 原生控件：gtk:GtkWindow + GtkScrolledWindow + GtkTextView
- 原生选型说明：GTK 没有自带的批量数据粘贴预览，使用原生窗口、只读文本视图和按钮组合。
- 同步：Linux done（隔离 test_25_data_page_clipboard.py 的可访问性读取验证实际目标列、新旧值、范围、NULL 提示、取消，以及页替换和双标签失效。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 粘贴已捕获当前工作区目标且全部候选通过本地校验；有多个值或包含未加引号的 NULL 标记 | 显示行范围、矩阵尺寸、实际目标列、原值和新值、变更数量与 SQL NULL 转换说明。目标变更时确认拒绝旧预览。 | `src/data_page/clipboard.rs::show_paste_preview + src/data_page/history.rs::validate_cell_candidates` |

### `data_page.row_menu` 数据行右键菜单

kind `container` · status `active` · parent `data_page`

- 样式：槽位 `overlay`
- 无障碍：可访问名「数据行菜单」
- 原生控件：gtk:GtkPopoverMenu
- 同步：Linux done（隔离 test_25_data_page_clipboard.py::test_real_right_click_and_complete_copy 实际右击行号，按 AT-SPI 名称定位「数据行菜单」及其中的「复制行」「复制为 INSERT」，核对含隐藏列的剪贴板结果、仅本地标删和还原。隔离 GTK stale_grid_commands_reject_reused_positions 验证旧菜单随滚动、切表、显隐、会话替换失效。test_read_only_and_preview_isolated_by_tab 验证只读菜单的简明原因。）
- 实现备注：从行号的当前工厂绑定读取稳定行身份。全部列隐藏时仍可打开。使用原生 GtkPopoverMenu 和 gio::SimpleAction。动作再次核对捕获的工作区、表和会话、页及列布局、选择与草稿版本。滚动、切换选择或离开当前页后，旧动作失效。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| right_click | 当前已加载页的行号，进入 Rows 模式 | 分组依序为「复制行」「复制为 INSERT」，「行详情」「还原更改」，「删除行」。无法执行的项保持禁用并显示具体原因。只读可用合法复制与行详情，并在菜单中显示一次简明的只读原因。详细说明由表页状态提供。 | `src/data_page/selection.rs::install_grid_selection + src/data_page/clipboard.rs::show_grid_menu` |
| click | 菜单打开中 | 点击外部或按 Esc，原生菜单收起，保持当前选择。 | `src/context_menu.rs:77` |

### `data_page.row_menu.delete` 「删除行」

kind `item` · status `active` · parent `data_page.row_menu`

- 样式：尺寸 `font_ui`
- 无障碍：可访问名「删除行」
- 同步：Linux done（隔离 test_23_data_page_selection.py::test_actions_detail_and_page_identity：行号菜单真实激活后仅形成待删除草稿。Cells 下底栏和共享动作禁用，Delete 键无标删。只读限制见同文件第二表标签用例。 SQL Server 临时库回读不完整回归验证行菜单禁用删除，提示先刷新当前页。 PostgreSQL 生成主键长字段回读探针实际打开行菜单，核对删除禁用与刷新原因。）
- 实现备注：状态栏、窗口共享删除动作、行菜单共用 Rows 选择和现有写入资格。Delete 键不执行行删除。只标记待删除，不立刻写库；新行占位行不在删除范围。MySQL、PostgreSQL 或 SQL Server 行已提交且缺少完整回读时，仅选中该行会禁用删除，菜单提示刷新当前页。结果不占可见文案，只写状态圆点 tooltip 末段「最近一次操作：…」。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 当前为 Rows，选区内有具备既有写入资格的数据行，无在途请求 | 把选中行标记为待删除：行号变「✕N」、整行删除线 + 压暗；圆点注记「第 N 行已标记删除（提交前可撤销）」或「已标记删除 N 行（批量提交前可撤销）」，一次「提交」才真正写库 | `src/data_page.rs::delete_available / delete_selected_row` |

### `data_page.row_menu.copy_insert` 「复制为 INSERT」

kind `item` · status `active` · parent `data_page.row_menu`

- 样式：尺寸 `font_ui`
- 无障碍：可访问名「复制为 INSERT」
- 同步：Linux done（隔离 test_25_data_page_clipboard.py 验证系统剪贴板实际 INSERT 含隐藏字段与当前值，截断时禁用；test_23_data_page_selection.py 验证无主键只读表，test_21_data_page_top_toolbar.py 验证全隐藏。）
- 实现备注：复制仍包含完整字段，包括隐藏列。全隐藏时可通过行号进入相同菜单。把选中行合成**一条多值** INSERT（目标表 + 列清单 + 多组 VALUES，行间换行）写进系统剪贴板，用选中行的**当前值**（含未提交编辑）。BLOB / 非有限浮点写 NULL，并在末尾附一行 sqarvo 注释；标识符按该连接驱动引号。只读也要能导出数据：本条目在只读连接下仍可用。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 当前为 Rows，有可用于 INSERT 的已加载数据行 | 合成多值 INSERT 写入系统剪贴板。服务端截断值或超出剪贴板预算时拒绝并说明原因；保留原有 BLOB 和非有限数的文件注释语义。 | `src/data_page/clipboard.rs::copy_grid + src/export.rs::multi_row_insert` |

### `data_page.detail` 单行「字段 · 值」展示形式

kind `container` · status `active` · parent `data_page`

- 样式：槽位 `workspace.content`；尺寸 `table_grid_row_height`、`table_grid_header_height`、`table_grid_font`、`font_weight_cell`、`font_weight_title`、`table_grid_cell_padding`、`table_grid_column_max`、`table_grid_line`、`table_grid_inset`；颜色 `theme_bg_color`、`theme_fg_color`、`sqarvo_data_grid_line`
- 无障碍：可访问名「字段 / 值视图」
- 同步：Linux done（X16.5：右击行和格、字段/值编辑、读写和只读往返及零表 RPC。另验全部隐藏、SQL NULL 和截断值。tests/ui/linux/results/run.xqdLSFiJ/report.json。tests/ui/linux/results/run.5BWoPTC4/report.json S15-R2：三档往返、数值格内编辑与撤销、完整弹层、草稿与只读保护、特殊值、标删保护及零额外 RPC 通过。tests/ui/linux/results/run.6sZRyalz/report.json）
- 实现备注：与普通数据网格共用 S11 外围留白、背景、字体、表头、行高、单元格内距和分隔线；同一视图栈内切换。字段列为普通文本，默认取 table_grid_column_max；值列自适应。两列均可调整列宽。每行对应记录的一个字段，值列读取同一 CellView，含数值对齐、NULL、空字符串、截断、当前草稿和标记删除状态。单格取所属行，多格取有效焦点行，单行取该行，多行取结果顺序首个选中行。隐列仍显示当前值，切换零新增 RPC。入口包括状态栏分页器前的 toggle（status_bar.row1.detail_toggle）与原生行菜单的「行详情」（data_page.row_menu.details），共用同一动作。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 选择能解析出有效行、当前是按行浏览 | 表格外框内换成「字段 | 值」两列，显示该行的全部字段；按钮呈按下态（选中态由数据页快照推回，不在按钮自己记） | `src/data_page.rs:2074、src/data_page.rs:2114、src/data_page.rs:1309` |
| click | 已在「字段 / 值」视图 | 再按一次同一按钮切回按行浏览（同一动作幂等切换），网格原样回来，选中与脏行不变 | `src/data_page.rs:2074、src/data_page.rs:2094` |
| double_click | 「值」列、该值可改（不是只读连接 / 只读事务 / 截断列 / 已标记删除的行） | 按页内行身份和字段打开普通网格同款格内编辑器或完整弹层，应用时复核目标。确认输入、Undo 和标记删除后，值列更新当前草稿及状态，应用由现有草稿守卫控制。 | `src/data_page.rs::detail_cell_factory / fill_detail；src/data_page/editing.rs::start_grid_editor` |
| load | 无选区 / 换表 / 成功刷新或翻页 / 旧目标失效 | 没有有效目标时禁用切换，旧目标失效时回到按行浏览并清空详情；读取失败保留最近一次有效详情 | `src/data_page.rs:2074、src/data_page.rs:4304` |
| load | 网格或详情有未确认输入 | 处理当前输入后再切换展示形式。 | `src/data_page.rs::toggle_detail_view` |
| click | 行菜单的选区有有效已加载行 | 打开同一个字段 / 值视图，目标为结果顺序中首个选中行，只读可用。 | `src/data_page/clipboard.rs::run_grid_command + src/data_page.rs::toggle_detail_view` |

### `data_page.filter_panel` 独立筛选面板（草稿 · 清空 · 应用）

kind `container` · status `active` · parent `data_page`

- 样式：槽位 `overlay`；尺寸 `table_tool_panel_width`、`table_tool_panel_radius`、`table_tool_button_radius`、`table_top_button`、`column_list_max_height`、`gap_xl`、`icon_box`
- 无障碍：可访问名「筛选」
- 图标：`action.filter`
- 原生控件：gtk:GtkPopover
- 同步：Linux done（隔离 test_25_data_page_clipboard.py 真实菜单操作填入普通值与 SQL NULL 草稿，读回 IS NULL，计数证明零表请求。）
- 实现备注：标题右侧提示已应用或已修改，底部左侧显示实际生效条件数量，右侧为清空和应用。打开从已生效筛选复制草稿。关闭时丢弃未应用修改。只清空本面板草稿。条件按 AND 组合。Apply 校验类型、算子及值，组合最后生效的排序，目标为第一页。浏览成功后一起更新条件、结果、分页和状态；失败保留旧结果、有效条件与打开面板中的重试草稿。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 有合法筛选草稿，且没有未保存表编辑及在途操作 | 仅发送一次候选查询。成功后应用筛选并回第一页，失败保留可重试草稿 | `src/data_page.rs::apply_browse_options` |
| click | 筛选面板打开 | 清空只作用于筛选草稿，关闭放弃草稿，两者均不发查询 | `src/data_page.rs::clear_browse_draft` |
| load | 有未确认输入 | 弹层仍可修改条件草稿，「应用」禁用并说明原因。 | `src/data_page.rs::browse_block_reason` |
| click | 单元格菜单的「按值筛选」可用 | 打开筛选面板并加入单格实际值的一条筛选草稿。NULL 使用 IS NULL，其他值使用等于。查询由面板的「应用」触发。 | `src/data_page/clipboard.rs::filter_by_cell + src/data_page.rs::append_condition_row` |

### `data_page.filter_panel.condition_composer` 添加筛选条件

kind `container` · status `active` · parent `data_page.filter_panel`

- 样式：尺寸 `table_top_button`、`table_tool_button_radius`、`gap_xs`
- 无障碍：可访问名「添加条件」
- 同步：Linux done（tests/ui/linux/test_21_data_page_top_toolbar.py：筛选类型校验、非法输入零请求与多条件 AND。）
- 实现备注：「添加条件」位于条件清单下方，左侧加号配文字。新增一行草稿并聚焦值输入。字段随可用宽度收缩，下拉展开可读取完整列名。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 筛选弹层打开且草稿可编辑 | 在清单末尾追加可直接编辑的条件行。只更新草稿 | `src/data_page.rs::add_filter_condition` |

### `data_page.filter_panel.condition_row` 条件行（字段 · 算子 · 值 · 删除）

kind `row` · status `active` · parent `data_page.filter_panel`

- 样式：尺寸 `table_top_button`、`table_tool_button_radius`、`gap_xs`
- 无障碍：可访问名「（字段及算子控件、值、删除条件）」
- 同步：Linux done（tests/ui/linux/test_21_data_page_top_toolbar.py::test_filter_sort_publish_only_success_and_retry、test_browse_multi_key_and_filter_return_to_first_page：直接编辑、类型校验、多条件和删除。）
- 实现备注：每行直接提供字段、算子、值与删除，控件排列与排序规则一致。IS NULL 与 IS NOT NULL 禁用并清空值输入。校验错误在弹层内提示，保留草稿。同字段同算子的重复条件采用最后一行的值。应用成功后显示实际生效的条件。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 条件行存在且草稿可编辑 | 直接修改该条件草稿，或用行尾按钮删除。Apply 成功后影响数据 | `src/data_page.rs::append_condition_row` |
| key Enter | 值输入获得焦点 | 在当前弹层校验输入。错误就地提示，无数据库请求 | `src/data_page.rs::condition_draft` |

### `data_page.filter_panel.sort_composer` 添加排序规则

kind `container` · status `active` · parent `data_page.filter_panel`

- 样式：尺寸 `table_top_button`、`table_tool_button_radius`、`gap_xs`
- 无障碍：可访问名「添加排序」
- 同步：Linux done（tests/ui/linux/test_21_data_page_top_toolbar.py::test_browse_multi_key_and_filter_return_to_first_page：字段选择及 ASC 与 DESC。）
- 实现备注：控件位于独立排序面板。保留历史组件 ID。「添加排序」位于规则清单下方，左侧加号配文字，依次使用尚未排序的字段，默认升序。全部字段已使用时停用追加入口。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 排序弹层草稿可编辑且还有可用字段 | 追加一个可直接编辑的排序草稿，列表顺序为排序优先级 | `src/data_page.rs::add_sort_key` |

### `data_page.filter_panel.sort_row` 排序键行（列名 · asc / desc · 上移 / 下移 / 删除）

kind `row` · status `active` · parent `data_page.filter_panel`

- 样式：尺寸 `table_top_button`、`table_tool_button_radius`、`gap_xs`
- 无障碍：可访问名「（优先级、字段、方向）」
- 同步：Linux done（tests/ui/linux/test_21_data_page_top_toolbar.py::test_browse_multi_key_and_filter_return_to_first_page：多键与移动后的优先级和结果。）
- 实现备注：控件位于独立排序面板。保留历史组件 ID。排序键显示从一开始的优先级、字段和方向。控件直接编辑字段与方向，行尾可以上移、下移或删除。表头只标记对应请求成功之后的生效排序。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 排序键行存在 | 下拉选择当前字段或尚未排序的字段，以及 ASC / DESC；直接更新草稿并刷新标题状态 | `src/data_page.rs::render_sort_keys` |
| click | 该键不是第一条 / 不是最后一条 | 上移 / 下移把它在列表里挪一位，列表顺序即 SQL 的排序优先级 | `src/data_page.rs::move_sort_key` |
| click | 排序键行存在 | 点 ✕ 删除这个排序键（仍需「应用」才生效） | `src/data_page.rs::render_sort_keys` |

### `data_page.toolbar.sort` 「排序」按钮

kind `control` · status `active` · parent `data_page.toolbar`

- 样式：尺寸 `table_top_button`、`table_tool_button_radius`、`icon_box`
- 无障碍：可访问名「排序」
- 图标：`action.sort`
- 同步：Linux done（tests/ui/linux/test_21_data_page_top_toolbar.py::test_browse_multi_key_and_filter_return_to_first_page：多键优先级、真实回第一页及表头标记；tests/ui/linux/mariadb_catalog_probe.py：MariaDB 排序。 隔离 GTK native_more_reuses_each_tool_and_its_anchor：v2 内嵌资源解析及实际控件图标引用。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 驱动支持排序且字段已加载 | 打开独立排序草稿面板 | `src/data_page.rs::open_tool` |

### `data_page.toolbar.more` 更多表格工具

kind `control` · status `active` · parent `data_page.toolbar`

- 样式：尺寸 `table_top_button`、`table_top_group_gap`、`table_tool_button_radius`、`table_tool_panel_radius`、`icon_box`
- 无障碍：可访问名「更多表格工具」
- 图标：`tree.more`、`action.filter`、`action.sort`、`action.columns`、`action.export`
- 同步：Linux done（scripts/run-ui-tests-isolated.sh --gtk-tests <当前测试二进制> data_page::top_toolbar_tests::native_more_reuses_each_tool_and_its_anchor --ignored --exact：三档实际分配、原生锚定、四工具可达。 隔离 GTK native_more_reuses_each_tool_and_its_anchor：v2 内嵌资源解析及实际控件图标引用。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 可用宽度不足以显示所有表格工具 | 显示收纳的工具；选择条目后沿用对应工具弹层及可用性 | `src/data_page.rs::update_tool_overflow` |

### `data_page.sort_panel` 独立排序面板（草稿 · 清空 · 应用）

kind `container` · status `active` · parent `data_page`

- 样式：槽位 `overlay`；尺寸 `table_tool_panel_width`、`table_tool_panel_radius`、`table_tool_button_radius`、`table_top_button`、`column_list_max_height`、`gap_xl`、`icon_box`
- 无障碍：可访问名「排序」
- 图标：`action.sort`
- 原生控件：gtk:GtkPopover
- 同步：Linux done（隔离 test_unconfirmed_input_guards_and_two_table_tabs 验证未确认格内输入拦下排序应用。test_browse_reply_stays_with_background_workspace 验证迟到回执仍归原标签。）
- 实现备注：排序复用筛选标题、原生规则控件和底栏布局。标题右侧提示草稿状态，底部左侧显示已生效规则数量，右侧为清空和应用。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 有合法排序草稿，且没有未保存表编辑及在途操作 | 结合已生效筛选请求第一页。成功后更新排序与表头，失败时保留旧排序及可重试草稿 | `src/data_page.rs::apply_browse_options` |
| click | 排序面板打开 | 清空只作用于排序草稿，关闭放弃草稿，两者均不发查询 | `src/data_page.rs::clear_browse_draft` |
| load | 有未确认输入 | 弹层仍可修改条件草稿，「应用」禁用并说明原因。 | `src/data_page.rs::browse_block_reason` |

### `data_page.txn_chooser` 「开始事务」卡片（隔离级别 · 只读）

kind `container` · status `active` · parent `data_page`

- 样式：槽位 `overlay`；尺寸 `radius_lg`
- 无障碍：可访问名「开始事务」
- 同步：Linux done（隔离 X11 test_21_data_page_top_toolbar.py::test_tx_configuration_read_only_and_rollback_default 和 mariadb_catalog_probe.py 覆盖驱动隔离级别、只读键盘操作及真实回执。隔离 GTK registered_mysql_and_postgresql_have_native_isolation_options 校验两种新驱动的隔离级别和 PostgreSQL 不可用原因。 SQL Server 2022/2025 隔离 GTK 核对能力级隐藏只读选项，查询页验证显式原生提交和回滚。）
- 实现备注：隔离级别选项可滚动，只读选项获得初始键盘焦点；取消及确认保持可达。页内模态卡片（不是独立窗口，也不是 popover）：标题「开始事务」+ 隔离级别选项 +「只读」勾选 + 底部 取消 / 开始事务。不支持的隔离级别**在开始前**就禁用并标「· 不可用」，说明行给原因——不让用户点完才知道不支持。MySQL 和 SQL Server 提供 READ UNCOMMITTED、READ COMMITTED、REPEATABLE READ、SERIALIZABLE。PostgreSQL 提供后三档。三者保留默认级别。SQL Server 隐藏只读选项，默认级别获得焦点。每次打开都按当前驱动重建选项（换库 / 换驱动后不能沿用旧能力表）；卡片宽 460 是代码常量，未进 metrics。打开卡片前已经过 begin_transaction 的自检（无事务、未断开、无未提交更改），被挡住时根本不打开。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 工具条「开始事务」可用 | 卡片显示隔离级别（默认选中第一个可用项）、受支持时显示「只读」勾选，以及「开始事务」和「取消」按钮。 | `src/data_page.rs:3710、src/data_page.rs:3719` |
| click | 已选可用隔离级别 | 「开始事务」按所选级别（及只读勾选）发 RPC；在途提示「开始事务：<隔离级别> · 读写」，事务状态落定后清除，圆点转棕 | `src/data_page.rs:3821、src/data_page.rs:1762` |
| click | 卡片已打开 | 「取消」或 ✕ 收起卡片，不开始事务、不发 RPC | `src/data_page.rs:1766` |

### `data_page.placeholder` 占位页（尚未打开 / 正在读取）

kind `container` · status `active` · parent `data_page`

- 样式：槽位 `workspace.content`
- 无障碍：可访问名「数据页占位」
- 同步：Linux done（隔离 test_existing_table_design_keeps_browse_and_reuses_workspace 与 test_insert_failure_hint_is_in_status_cluster_process_message 核对网格保留和既有错误反馈。 §5.6 打开表（加载中）；begin_open 的占位页分支）
- 实现备注：两段文案互斥：尚未打开表 / 正在读取表数据；表一旦打开（含 0 行）就走 data_page.grid，空表不再占这一页。「空」与「错」严格区分：0 行照常画表头、只是没有数据行；错误由工具栏过程状态和适用的逐行错误列表说明。图标与说明只用 dim 文字，不放大色块。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 打开表 / 翻页请求已发出 | 「正在读取表数据」+「等待服务端返回第一页…」 | `src/data_page.rs:4339、src/data_page.rs:1331` |

### `data_page.banner` 页首横幅（只读 / 断连 / 错误）

kind `control` · status `removed` · parent `data_page`

- 同步：Linux removed（隔离 test_open_view_data_explains_why_rows_are_read_only 验证只读徽标有完整原因，页内无横幅。）

### `data_page.errors` 逐行提交失败列表

kind `container` · status `active` · parent `data_page`

- 样式：槽位 `workspace.content`；尺寸 `row_height_data`、`gap_xs`
- 无障碍：可访问名「提交失败的行」
- 同步：Linux done（隔离 test_insert_failure_hint_is_in_status_cluster_process_message 核对整批回滚显示具体原因、保留草稿和零写入；本组件逐行列表规则沿用。 隔离 test_real_partial_apply_retires_only_nonlocal_undo 实测 SQLite 部分结果、逐行已删除错误和 Undo。test_mixed_apply_settles_by_operation_identity 分别验证更新和删除失败时的错误行号、草稿保留与独立 SQLite 回读。隔离 GTK 正常取消与未知回执注入单列验证。）
- 实现备注：位置在工具条下方、表格上方；一行一条「第 N 行：[错误码] 原因」，可选中复制。只列**这一次提交里失败的行**。按回执的操作下标定位提交时冻结的草稿行，更新在前，删除在后。成功的行变干净，失败的草稿留在对应行可重试。没有失败时整块隐藏（不占高度）；取消提交后整块清空（不采信任何部分结果）。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 提交批次里有失败行 | 逐行列出「第 N 行：[code] 原因」（如 table_data.row_deleted / table_data.rows_affected_mismatch）；块可见、已加载行保留；工具栏和状态栏提供汇总 | `src/data_page.rs:6991、src/data_page.rs:4573` |
| load | 收到批次应用结果 | 成功和已经不存在的行退出本地撤销；明确整批回滚时保留本地历史。结果不确定时停止写入和撤销，等待核对并重新读取。 | `src/data_page.rs::show_applied / show_failure` |

### `data_page.query_edit` 查询结果的单表编辑（复用网格交互与提交流程）

kind `container` · status `active` · parent `data_page`

- 无障碍：可访问名「查询结果编辑态」
- 同步：Linux done（隔离 test_unverified_result_edit_reports_reason_in_existing_result_status 核对真实结果的编辑拒绝、显示原因与零写入。test_loaded_draft_survives_another_batch、test_structure_change_retires_query_result_write_evidence 核对仍可暂存合格行和失效保护。 S23 最终 release 隔离功能用例 tests/ui/linux/results/run.nnIvHhIv/report.json，11 项通过。真实键鼠、草稿、续拉、确认、零写入及独立 SQLite 回读。 真实 MariaDB 结果见 tests/ui/linux/results/run.MyHg29Mg/report.json。 第 4 行真实鼠标取消及 Escape 后重新双击，零草稿、零写入，见 tests/ui/linux/results/run.OeR0D7fz/report.json。 test_inline_edit_stages_on_blur 隔离用例 3 项通过（run.kRhiZMON），核对真实鼠标点击 SQL 编辑区、消息及摘要后圆点读出待提交数量、草稿保留与 SQLite 原值。 V08 隔离 test_v08_inline_focus.py 核对查询结果暂存零写入、非法输入阻止应用、修正后单次写入和独立 SQLite 回读。见 tests/ui/linux/results/run.tLFI2pkf/report.json。 最终导航复验见 tests/ui/linux/results/run.C72y90eY/report.json。）
- 实现备注：服务端验证实际 SQL 的单表直接列投影、限定对象、完整原始主键、会话与事务。首批、续拉期间及达到读取上限后均按已加载行的真实资格暂存。已加载完整行使用共享行库。编辑仅写稀疏草稿与公共 Undo 记录。续批保留草稿、编辑目标与选择。格内编辑沿用 data_page.editor 的确认、取消和焦点规则。Tab 按当前可见列顺序跳过不可编辑的格。改动暂存后更新结果工具栏状态圆点。同一时间保留一笔新行。新行使用已有 Value、NULL、Default 三态。删除要求完整基表投影；只通过显式的整行选择标删。明确只读禁止本地编辑。未观察到的外部撤权由实际写入判定，失败保留草稿。已确认写入更新相应记录和删除状态。只读或在途保护使用既有工具栏、状态栏与结果详情。尝试编辑、粘贴或应用时显示当前具体原因。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| double_click | 结果与该行具有编辑资格 | 原生格内或完整编辑器验证字段，成功时仅暂存本地变更。取消完整编辑器后焦点返回结果，仍可双击原单元格或其他单元格。 | `src/results/grid.rs` |
| click | 存在可应用的草稿或活动格内输入，入口为应用更改或网格焦点下 Ctrl+S | 先确认活动格内输入，校验失败则保留输入并提示，当前草稿不会写入。校验成功后冻结实际草稿。需停止读取时确认影响整轮剩余结果，等在途批次和游标结算后才写入。关闭未确认则保留草稿，写入失败或结算未知不自动重试。 | `src/sql_page.rs::request_apply` |
| click | 刷新原结果且已处理未提交输入与草稿 | 显式重跑不可变执行快照。不能确认可安全重复时需确认。 | `src/sql_page.rs::refresh_snapshot` |

### `data_page.cell_menu.copy` 「复制」

kind `item` · status `active` · parent `data_page.cell_menu`

- 无障碍：可访问名「复制」
- 同步：Linux done（隔离 test_25_data_page_clipboard.py 真实菜单复制矩形，以独立 GDK 客户端核对剪贴板。拒绝非连续或服务端截断值。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 连续的单格或矩形 Cells 选区，可读到完整值 | 按结果顺序与可见列顺序写 TSV，无列标题或行号。SQL NULL 为未加引号的 \N；字面 \N、空串和含双引号、Tab、CR、LF 的值加引号，双引号成对转义。普通 NULL 文本保持文本。禁止输出不连续区间或伪造截断值。 | `src/data_page/clipboard.rs::copy_grid + src/data_page/clipboard/tsv.rs` |

### `data_page.cell_menu.paste` 「粘贴」

kind `item` · status `active` · parent `data_page.cell_menu`

- 无障碍：可访问名「粘贴」
- 同步：Linux done（隔离 test_25_data_page_clipboard.py 从真实剪贴板原生菜单单格暂存；验证外部输入、矩形严格匹配、超限、超时、隐藏列及新行拒绝。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 单格或连续矩形 Cells，当前页有可编辑的已加载目标 | 先捕获表与会话、可见列映射、稳定目标、选区和草稿版本，再异步读取 UTF-8 TSV。单格按可见列向后扩展；矩形严格同尺寸。兼容 CRLF，保留尾随空字段。非法值、越界、新行省略草稿或格式错误拒绝整批。读写各最多 1 MiB，500 行、128 列、4096 格、每字段 64 KiB，读取超时 5 秒。合法单值直接暂存，多值及未加引号的 \N 经预览确认。 | `src/data_page/clipboard.rs::start_paste + src/data_page/clipboard/tsv.rs` |

### `data_page.cell_menu.edit` 「编辑单元格」

kind `item` · status `active` · parent `data_page.cell_menu`

- 无障碍：可访问名「编辑单元格」
- 同步：Linux done（隔离 test_25_data_page_clipboard.py 从原生菜单打开原生格内数值输入，读取原值；多格动作禁用。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 恰有一个可编辑格 | 与 F2 共用入口，按现有类型规则选择格内直接编辑或完整编辑器。 | `src/data_page/clipboard.rs::run_grid_command + src/data_page/editing.rs::start_grid_editor` |

### `data_page.cell_menu.open_editor` 「打开编辑器」

kind `item` · status `active` · parent `data_page.cell_menu`

- 无障碍：可访问名「打开编辑器」
- 同步：Linux done（隔离 test_25_data_page_clipboard.py 通过真实鼠标右击和菜单动作唤起已有完整编辑器，读取焦点输入及编辑 qty 标题。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 恰有一个可编辑格 | 打开已有完整编辑器。 | `src/data_page/clipboard.rs::run_grid_command + src/data_page.rs::open_editor` |

### `data_page.cell_menu.set_null` 「设为 NULL」

kind `item` · status `active` · parent `data_page.cell_menu`

- 无障碍：可访问名「设为 NULL」
- 同步：Linux done（隔离 test_25_data_page_clipboard.py 验证显式暂存 SQL NULL 与 NOT NULL 的禁用态，独立 SQLite 回读无修改。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 恰有一个允许写 NULL 的可编辑格 | 在本地草稿暂存 SQL NULL，成为一笔可撤销的变更。 | `src/data_page/clipboard.rs::run_grid_command + src/data_page/history.rs` |

### `data_page.cell_menu.filter` 「按值筛选」

kind `item` · status `active` · parent `data_page.cell_menu`

- 无障碍：可访问名「按值筛选」
- 同步：Linux done（隔离 test_25_data_page_clipboard.py 验证仅填筛选草稿，SQL NULL 的实际 IS NULL 算子，表业务请求计数不变。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 恰有一个完整可读格，驱动支持筛选 | 打开筛选面板，将实际值加入筛选草稿。SQL NULL 使用 IS NULL。此动作零查询。 | `src/data_page/clipboard.rs::filter_by_cell` |

### `data_page.cell_menu.revert` 「还原单元格」

kind `item` · status `active` · parent `data_page.cell_menu`

- 无障碍：可访问名「还原单元格」
- 同步：Linux done（隔离 test_25_data_page_clipboard.py 验证经原生菜单复原格值并保持数据库不变。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 恰有一个可编辑且有本地变更的格 | 恢复该格的已加载或已确认值，一笔本地差量可用 Undo 恢复。 | `src/data_page/history.rs::revert_cell` |

### `data_page.row_menu.copy` 「复制行」

kind `item` · status `active` · parent `data_page.row_menu`

- 无障碍：可访问名「复制行」
- 同步：Linux done（隔离 test_25_data_page_clipboard.py 复制实际整行 TSV，包含隐藏列，写入超限保留旧剪贴板。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 当前为 Rows，所选数据行有完整可读值 | 按结果顺序复制 TSV，包含所有数据字段和隐藏字段，无行号和列标题。使用与单元格相同的编码和资源预算。 | `src/data_page/clipboard.rs::copy_grid` |

### `data_page.row_menu.details` 「行详情」

kind `item` · status `active` · parent `data_page.row_menu`

- 无障碍：可访问名「行详情」
- 同步：Linux done（隔离 test_25_data_page_clipboard.py 只读表的原生行菜单实际进入现有字段 / 值视图，零表请求。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 当前为 Rows，有可查看的有效行 | 进入首条选中行的现有字段 / 值视图。只读可用，零查询。 | `src/data_page/clipboard.rs::run_grid_command + src/data_page.rs::toggle_detail_view` |

### `data_page.row_menu.revert` 「还原更改」

kind `item` · status `active` · parent `data_page.row_menu`

- 无障碍：可访问名「还原更改」
- 同步：Linux done（隔离 test_25_data_page_clipboard.py 原生多行菜单还原两条待删行。一次 Ctrl+Z 恢复整组待删标记，独立 SQLite 回读无修改。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 当前为 Rows，选中行中有可还原的本地变更 | 仅恢复明确选中行的本地草稿及删除标记，整批为一笔 Undo。预算超限时整批保持原状。 | `src/data_page/history.rs::revert_rows` |

### `data_page.paste_preview.cancel` 「取消」

kind `control` · status `active` · parent `data_page.paste_preview`

- 无障碍：可访问名「取消」
- 同步：Linux done（隔离 test_25_data_page_clipboard.py 验证多格预览及单格 NULL 预览实际按取消，数据草稿保持原值。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 粘贴预览打开 | 关闭预览，草稿和撤销历史保持原状。 | `src/data_page/clipboard.rs::show_paste_preview` |

### `data_page.paste_preview.stage` 「暂存」

kind `control` · status `active` · parent `data_page.paste_preview`

- 无障碍：可访问名「暂存」
- 同步：Linux done（隔离 test_25_data_page_clipboard.py 验证实际确认原子暂存、单次 Undo、末格非法或只读拒绝、已标删行、列映射、页代次及双标签失效，独立 SQLite 回读无修改。S16-R2 真实 MariaDB 预览存续时由独立会话撤销 UPDATE，确认只生成两条本地草稿且零写入 RPC。tests/ui/linux/results/run.aG5ujgfz/report.json）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 预览的工作区、会话、目标、可见列、选择和草稿版本仍有效 | 复核客户端当前已知的可编辑状态和全部候选。已知不可编辑、校验失败或预览过期时拒绝整批；取消时保留原草稿。外部撤权尚未被感知时，允许将有效预览原子暂存为一笔本地 Undo，零数据库写入 RPC。实际写入遵循 status_bar.row1.ops.apply 的服务端权限校验。 | `src/data_page/clipboard.rs::show_paste_preview + src/data_page/history.rs::apply_cell_candidates` |

## MCP 策略确认（`dialog`）

两个风险确认框，由主菜单中的策略开关触发。

| 组件 | 名称 | kind | 状态 | Linux |
|---|---|---|---|---|
| `dialog` | MCP 策略确认 | area | active | done |
| `dialog.mcp_enable_confirm` | 　启用 MCP 数据访问确认 | control | active | done |
| `dialog.mcp_readonly_disable_confirm` | 　关闭 MCP 只读确认 | control | active | done |

### `dialog` MCP 策略确认

kind `area` · status `active`

- 同步：Linux done（tests/ui/linux/test_06_mcp_access.py：两个真实确认框的标题、档案数、取消及确认。）

### `dialog.mcp_enable_confirm` 启用 MCP 数据访问确认

kind `control` · status `active` · parent `dialog`

- 样式：槽位 `dialogs`
- 无障碍：可访问名「启用 MCP 数据访问？」；Tab 默认落在取消，确认按钮紧随其后
- 原生控件：gtk:AdwAlertDialog
- 同步：Linux done（tests/ui/linux/test_06_mcp_access.py::test_mcp_access_menu_and_live_status 验证确认和取消。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 在主菜单启用 MCP 数据访问 | 显示当前档案数和授权范围（现有及将来新增的档案），确认后写入策略并回读，取消不写入。 | `src/mcp_access.rs:226` |

### `dialog.mcp_readonly_disable_confirm` 关闭 MCP 只读确认

kind `control` · status `active` · parent `dialog`

- 样式：槽位 `dialogs`
- 无障碍：可访问名「关闭 MCP 只读模式？」；Tab 默认落在取消，确认按钮紧随其后
- 原生控件：gtk:AdwAlertDialog
- 同步：Linux done（tests/ui/linux/test_06_mcp_access.py::test_mcp_read_only_confirmation 验证风险提示和取消。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 数据访问已启用，并在主菜单关闭 MCP 只读 | 显示当前档案数，说明授权 Agent 可执行受控插入、更新和删除，仍受数据库权限和写入限额约束。确认后写入策略并回读，取消不写入。 | `src/mcp_access.rs:226` |

## 对话框（`dialogs`）

连接对话框（新建 / 编辑两种模式共用一张表面）与关于对话框。连接对话框是唯一配置连接参数、测试连接、把密码交给系统凭据库的入口；关于对话框只陈述版本、协议与后端诊断，不依赖后端可用。

| 组件 | 名称 | kind | 状态 | Linux |
|---|---|---|---|---|
| `dialogs` | 对话框区 | area | active | done |
| `dialogs.connection` | 　连接对话框（新建 / 编辑） | container | active | done |
| `dialogs.connection.header` | 　　标题与副标题 | control | active | done |
| `dialogs.connection.driver` | 　　驱动下拉 | control | active | done |
| `dialogs.connection.fields` | 　　连接参数表单（按驱动族显隐） | container | active | done |
| `dialogs.connection.fields.host` | 　　　主机 | control | active | done |
| `dialogs.connection.fields.alias` | 　　　别名（可选） | control | active | done |
| `dialogs.connection.fields.port` | 　　　端口 | control | active | done |
| `dialogs.connection.fields.username` | 　　　用户名 | control | active | done |
| `dialogs.connection.fields.database` | 　　　数据库（可选） | control | active | done |
| `dialogs.connection.fields.password` | 　　　密码 | control | active | done |
| `dialogs.connection.fields.tls` | 　　　TLS 模式 | control | active | done |
| `dialogs.connection.fields.file_path` | 　　　数据库文件（含「浏览」） | control | active | done |
| `dialogs.connection.fields.read_only` | 　　　「只读打开」 | control | active | done |
| `dialogs.connection.credential_note` | 　　凭据说明行（「密码只写入系统凭据库」） | control | active | done |
| `dialogs.connection.status` | 　　状态行（校验 / 测试结果 / 失败） | control | active | done |
| `dialogs.connection.actions` | 　　底部操作条（状态行 + 两个按钮） | container | active | done |
| `dialogs.connection.actions.test` | 　　　「测试连接」 | control | active | done |
| `dialogs.connection.actions.save` | 　　　保存动作（新建：「保存并连接」/ 编辑：「保存」） | control | active | done |
| `dialogs.connection.actions.cancel` | 　　　「取消」 | control | active | done |
| `dialogs.about` | 　关于对话框 | container | active | done |
| `dialogs.about.app_info` | 　　名称 / 版本 / 一句说明 | control | active | done |
| `dialogs.about.protocol` | 　　后端版本与协议 | control | active | done |
| `dialogs.about.diagnostics` | 　　后端诊断字段 | control | active | done |
| `dialogs.about.privacy_note` | 　　保密说明行 | control | active | done |

### `dialogs` 对话框区

kind `area` · status `active`

- 样式：槽位 `dialogs`；尺寸 `gap_page`
- 同步：Linux done（dialog.rs（AdwDialog + AdwPreferencesPage）与 ui.rs show_about 逐条对照）
- 实现备注：只收独立于某个动作、有自己生命周期的表面：新建 / 编辑连接对话框、关于对话框。确认框跟随触发它的区：关闭标签确认在 tabs，删除 / 断开连接确认在 object_tree，后端重启确认在 shell —— 它们不是本区的组件。两个对话框都是 Attached Modal 表面（AdwDialog 附着主窗口呈现），不新开顶层窗口；同一时刻各只有一个实例。

### `dialogs.connection` 连接对话框（新建 / 编辑）

kind `container` · status `active` · parent `dialogs`

- 样式：槽位 `dialogs`；尺寸 `gap_md`、`gap_page`
- 无障碍：可访问名「新建连接 / 编辑连接」；Tab Enter 触发当前对话框的默认保存动作
- 原生控件：gtk:AdwDialog + AdwPreferencesPage
- 同步：Linux done（隔离 X11 test_01_startup.py 核对新建、取消、保存并连接。test_06_mcp_access.py::test_edit_profile_preserves_id_and_increments_revision 核对 SQLite 编辑保留 UUID。test_02_connection.py::test_saved_connection_without_form_reports_driver 核对启动页的具体驱动错误。d01_mariadb_connection_probe.py 核对真实 MariaDB 档案的凭据复用、目标变化、认证失败及保存。test_48_sqlite_file_open.py 核对冷启动、显式保存、重复定位和无效文件提示。application_id_tests 核对原生版与 Snap 的单实例标识及 QA 覆盖。）
- 实现备注：宽度 560 是代码常量，未进 metrics（P1 补齐）。新建和编辑各用自己的标题与保存动作。编辑已有档案时保留 UUID；编辑保存仅更新档案，不发起连接。标题栏左侧只有「取消」；主体是「连接参数」表单 + 凭据说明两块；底部是状态行与两个提交按钮。表单映射集中在 driver_form。服务器型驱动复用同一组输入行，SQLite 使用已有的文件表单。系统凭据库不可用或密码写入失败时如实报错，不回退明文保存；对话框只收集输入与展示结果，RPC 在 worker 线程执行。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 后端已握手（未握手时工具条「连接」与菜单项禁用；动作本身也直接返回，只记日志「后端尚未连接，忽略「新建连接」」，不发任何请求） | 打开「新建连接」。驱动下拉只列出后端已注册且有连接表单的驱动，默认选中 MariaDB（存在时）；副标题显示当前驱动或「未选择驱动」。已打开时将其前置。 | `src/ui.rs::open_connection_dialog_for、src/dialog.rs::ConnectionDialog::build` |
| load | 从对象树右键「编辑连接…」进入，或按保存凭据连接时发现缺密码 | 打开「编辑连接」并预填已保存的非敏感字段。文件型驱动无需凭据。服务器档案先显示空密码行；提交时，仅当驱动、主机、端口、数据库和用户名都与档案一致才复用保存的凭据。用户可测试连接或保存档案，保存编辑只更新档案。 | `src/dialog.rs::ConnectionDialog::apply_saved、src/ui.rs::submit` |
| load | 从对象树 / 启动态按保存的凭据连接时凭据缺失（配置里没有引用，或后端回 credential.not_found） | 打开预填对话框，状态行写「这条连接缺少密码，请编辑后重试（<原因>）」。引用缺失时先验证配置并跳过连接请求；引用已失效时显示本次连接返回的 credential.not_found | `src/browse.rs::saved_click_action、src/ui.rs::prompt_for_saved_credentials` |
| load | 对象树拖放或文件管理器打开单个本地 SQLite 文件 | 从文件管理器打开时，Linux 原生版与 Snap 各自复用本版实例，连接对话框只在所选版本中预填。已有磁盘档案时可定位连接；SQLite 确认为内存库的 URI 档案不参与磁盘查重。驱动读取实际 schema 后才可预填。对格式损坏、多文件或无法核对已有档案身份分别提示，用户显式保存才建档。 | `src/main.rs::desktop_application_id、src/ui/sqlite_file_open.rs` |

### `dialogs.connection.header` 标题与副标题

kind `control` · status `active` · parent `dialogs.connection`

- 样式：槽位 `dialogs`；尺寸 `font_title`、`font_panel`
- 无障碍：可访问名「连接对话框标题」
- 同步：Linux done（隔离 X11 test_01_startup.py::test_connection_form_switch_validation_and_pending 读取驱动副标题和在途握手提示，并验证回包恢复驱动名；test_06_mcp_access.py::test_edit_profile_preserves_id_and_increments_revision 核对编辑标题。）
- 实现备注：副标题只说「当前驱动是谁」，不写主机 / 用户：那两样在表单里本身可见。标题字号由 AdwWindowTitle 决定，未进 metrics。标题按入口变：工具条「连接」是「新建连接」，对象树「编辑连接…」是「编辑连接」（同时改窗口标题与标题栏）。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 对话框构建或驱动切换 | 副标题 = 当前驱动的显示名（后端 ListDrivers 返回的 display_name）；没有可选驱动时写「未选择驱动」 | `src/dialog.rs::ConnectionDialog::apply_selection` |
| load | 从「编辑连接…」进入 | 标题改「编辑连接」；对话框标题属性与标题栏同步改 | `src/dialog.rs::ConnectionDialog::set_editing` |
| load | 「测试连接」「保存并连接」或「保存」的请求在途 | 副标题改为「正在与数据库握手…」；回包后恢复为驱动显示名 | `src/dialog.rs::ConnectionDialog::set_pending` |

### `dialogs.connection.driver` 驱动下拉

kind `control` · status `active` · parent `dialogs.connection`

- 样式：槽位 `dialogs`；尺寸 `font_ui`、`secondary_min_height`
- 无障碍：可访问名「驱动」；Tab 可聚焦；↑ / ↓ 换驱动
- 同步：Linux done（隔离 X11 test_01_startup.py::test_connection_dialog_open_and_cancel 对照诊断与下拉选项。隔离 GTK dialog::tests::registered_server_drivers_use_their_own_connection_parameters 核对独立 ID、注册子集和各驱动的输入。unsupported_only_registry_cannot_prefill_or_submit 验证没有可用表单时禁用提交。隔离 X11 test_02_connection.py::test_saved_connection_without_form_reports_driver 核对启动页驱动错误，test_48_sqlite_file_open.py 核对 SQLite 文件预填。）
- 实现备注：驱动 ID、显示名和能力来自 SystemService.ListDrivers。下拉标签形如「显示名（driver_id）」。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 对话框构建 | 列出已注册且有连接表单的驱动，可选 MySQL、MariaDB、PostgreSQL、SQL Server 和 SQLite 中已注册的项。优先选中 MariaDB，否则选中第一个。没有符合条件的驱动时显示「（没有可配置的驱动）」，禁用下拉和提交按钮，并提示「没有可配置的已注册驱动：无法新建连接」。 | `src/dialog.rs::ConnectionDialog::build、src/driver_form.rs::FormDriver::for_id` |
| load | 切换驱动或预填已保存档案 | 按当前驱动更新字段、端口和 TLS 档位标签。预填档案时使用原驱动和保存的参数。档案驱动没有可用表单时，包括从启动页进入的情形，显示「无法编辑连接」和原因「已保存连接的驱动「<驱动 ID>」没有可用的连接表单」。 | `src/dialog.rs::ConnectionDialog::apply_selection、src/dialog.rs::ConnectionDialog::apply_saved、src/ui.rs::open_connection_dialog_with_file` |
| load | 快速打开已有 SQLite 文件 | 自动选择 SQLite；本次新建表单固定驱动。 | `src/dialog.rs::ConnectionDialog::apply_sqlite_file` |

### `dialogs.connection.fields` 连接参数表单（按驱动族显隐）

kind `container` · status `active` · parent `dialogs.connection`

- 样式：槽位 `dialogs`；尺寸 `gap_xs`、`gap_md`
- 同步：Linux done（隔离 X11 test_01_startup.py::test_connection_form_switch_validation_and_pending 核对服务器与文件字段显隐。隔离 GTK dialog::tests::registered_server_drivers_use_their_own_connection_parameters 核对服务器字段按驱动恢复、TLS 保持有效及凭据绑定档案目标。）
- 实现备注：驱动与别名为公共行。服务器型驱动显示主机 / 端口 / 库 / 用户名 / TLS / 密码；文件型驱动显示数据库文件与只读打开。隐藏的字段不进入 ConnectionParams：不是「显示了但不填」。分组标题「连接参数」；顺序固定，不随驱动重排。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 打开表单或切换驱动 | MariaDB、MySQL、PostgreSQL 与 SQL Server 共用服务器参数行，各驱动保留各自的主机、端口、库名、用户名和 TLS 输入。首次切入时主机与端口使用默认值，库名和用户名为空。SQLite 的文件路径与只读开关独立于服务器输入。 | `src/dialog.rs::ConnectionDialog::apply_selection、src/driver_form.rs::FormDriver::fields` |

### `dialogs.connection.fields.host` 主机

kind `control` · status `active` · parent `dialogs.connection.fields`

- 样式：槽位 `dialogs`；尺寸 `font_ui`、`secondary_min_height`
- 无障碍：可访问名「主机」
- 同步：Linux done（隔离 X11 test_01_startup.py::test_connection_form_switch_validation_and_pending 验证空主机提示、默认值及切换驱动后恢复。）
- 实现备注：新建时的初值与切回服务器型驱动时的补值是 127.0.0.1；文件型驱动下不显示。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 切到服务器型驱动且主机为空 | 主机补回 127.0.0.1（用户改过就不动） | `src/dialog.rs:166、src/dialog.rs:436` |
| click | 提交时主机为空 | 状态行写「请填写主机」，不发任何 RPC | `src/driver_form.rs:169、src/dialog.rs:738` |

### `dialogs.connection.fields.alias` 别名（可选）

kind `control` · status `active` · parent `dialogs.connection.fields`

- 样式：槽位 `dialogs`；尺寸 `font_ui`、`secondary_min_height`
- 无障碍：可访问名「别名（可选）」；Tab 驱动下拉之后、主机之前
- 同步：Linux done（tests/ui/linux/test_06_mcp_access.py::test_edit_profile_preserves_id_and_increments_revision 验证编辑别名与档案修订。 隔离 X11 test_48_sqlite_file_open.py 核对冷启动预填、显式保存、重复定位和无效文件提示。）
- 实现备注：用作对象树连接行显示名及共享档案的名称；留空时对象树显示连接目标。编辑保留档案 UUID，修改名称不会创建新档案。迁移时旧档案有别名则沿用，缺失则使用原有名称。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 打开新建 / 编辑连接对话框 | 编辑时填入保存的别名；新建时留空 | `src/dialog.rs:180、src/dialog.rs:632` |
| click | 点「保存并连接」且校验通过 | trim 后作为 SaveProfile 的档案名称和可选显示名。 | `src/config.rs:222` |
| load | 快速打开已有 SQLite 文件 | 文件名预填为连接别名，用户可以修改。 | `src/dialog.rs::ConnectionDialog::apply_sqlite_file` |

### `dialogs.connection.fields.port` 端口

kind `control` · status `active` · parent `dialogs.connection.fields`

- 样式：槽位 `dialogs`；尺寸 `font_ui`、`secondary_min_height`
- 无障碍：可访问名「端口」
- 同步：Linux done（隔离 X11 test_01_startup.py::test_connection_form_switch_validation_and_pending 核对端口校验。隔离 GTK dialog::tests::registered_server_drivers_use_their_own_connection_parameters 核对新驱动默认端口与档案自定义端口。sqlite_profile_does_not_overwrite_server_fields 核对已保存 SQLite 的端口 0 和重新选中服务器时的默认端口。）
- 实现备注：服务器型驱动的端口输入行使用原生数字输入用途。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 首次选中服务器型驱动或切回某服务器型驱动 | 默认端口为 MariaDB / MySQL 3306、PostgreSQL 5432、SQL Server 1433。预填档案使用保存的端口，切回时恢复该驱动的输入值，空值补默认端口。SQLite 档案的端口 0 只用于文件型连接参数。 | `src/dialog.rs::ConnectionDialog::apply_server_selection、src/dialog.rs::ConnectionDialog::apply_saved、src/driver_form.rs::FormDriver::default_port` |
| click | 提交时端口不是数字，或不在 1-65535 之间 | 状态行写「端口必须是 1-65535 之间的数字（当前：<输入>）」（空值或 0 写不带当前值的同一句），不发任何 RPC | `src/driver_form.rs:176、src/driver_form.rs:181` |

### `dialogs.connection.fields.username` 用户名

kind `control` · status `active` · parent `dialogs.connection.fields`

- 样式：槽位 `dialogs`；尺寸 `font_ui`、`secondary_min_height`
- 无障碍：可访问名「用户名」
- 同步：Linux done（隔离 X11 test_01_startup.py::test_connection_form_switch_validation_and_pending 验证缺少用户名时的提示及输入后的校验推进。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 提交时用户名为空（服务器型驱动） | 状态行写「请填写用户名」，不发任何 RPC | `src/driver_form.rs:193、src/dialog.rs:738` |

### `dialogs.connection.fields.database` 数据库（可选）

kind `control` · status `active` · parent `dialogs.connection.fields`

- 样式：槽位 `dialogs`；尺寸 `font_ui`、`secondary_min_height`
- 无障碍：可访问名「数据库（可选：留空则连接后浏览所有库） / 数据库（可选）」
- 同步：Linux done（隔离 X11 test_01_startup.py::test_connection_form_switch_validation_and_pending 验证 MariaDB 的空库名可继续校验。隔离 GTK dialog::tests::registered_server_drivers_use_their_own_connection_parameters 核对新驱动的数据库标签，空库名和已保存库名的传递。）
- 实现备注：MariaDB 和 MySQL 保留浏览所有库的说明。PostgreSQL 和 SQL Server 使用「数据库（可选）」并提示默认数据库规则。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 服务器型驱动且库名留空 | 空值原样传给驱动，默认会话名为「用户@主机」。MariaDB 和 MySQL 可以连接后浏览所有库；PostgreSQL 和 SQL Server 按各自的默认规则选择初始连接库。 | `src/dialog.rs::ConnectionDialog::apply_selection、src/driver_form.rs::build_draft、src/driver_form.rs::default_name` |

### `dialogs.connection.fields.password` 密码

kind `control` · status `active` · parent `dialogs.connection.fields`

- 样式：槽位 `dialogs`；尺寸 `font_ui`、`secondary_min_height`
- 无障碍：可访问名「密码」
- 同步：Linux done（隔离 X11 d01_mariadb_connection_probe.py::test_mariadb_saved_credential_reuse_and_auth_failure 核对 MariaDB 11.4.13 凭据复用、修改目标要求重新输入密码及 mariadb.auth_failed。隔离 GTK dialog::tests::registered_server_drivers_use_their_own_connection_parameters 验证密码不回显，凭据引用仅用于未更改的档案目标。隔离 d03_postgresql_routing_probe.py::test_editing_saved_database_explains_password_requirement 核对清空库名的提示，以及恢复原库后继续复用凭据。）
- 实现备注：输入框是密码专用的输入行（自带显示 / 隐藏切换），内容不进日志、不进配置。密码永不回显：没有「读出旧密码」的路径，编辑模式下这一行一定是空的。密码随草稿交给 worker 后即被对话框丢弃，本模块不保存它。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 编辑模式（有已保存连接） | 密码行留空，并复用已有的 credential_ref：后端从操作系统凭据库取密码，界面不展示任何已存密码；引用为空时状态行提示「已填入保存的连接；请输入密码后连接」 | `src/dialog.rs:638、src/dialog.rs:643` |
| load | 切换到另一服务器型驱动 | 清空输入的密码。切回档案原驱动会恢复该驱动的参数输入；只有主机、端口、库名和用户名仍与档案一致时，才会提交已有凭据引用。 | `src/dialog.rs::ConnectionDialog::apply_server_selection、src/dialog.rs::ConnectionDialog::draft` |
| click | 提交时密码为空且没有 credential_ref | 沿用已保存档案的驱动、主机、端口和用户名，且原档案存有凭据时，改动数据库会显示「数据库已更改，请重新输入密码。」。其余情形写「请输入密码」。本地校验失败不发 RPC。 | `src/dialog.rs::ConnectionDialog::draft、src/driver_form.rs::build_draft` |

### `dialogs.connection.fields.tls` TLS 模式

kind `control` · status `active` · parent `dialogs.connection.fields`

- 样式：槽位 `dialogs`；尺寸 `font_ui`、`secondary_min_height`
- 无障碍：可访问名「TLS 模式」
- 同步：Linux done（隔离 X11 test_01_startup.py::test_connection_form_switch_validation_and_pending 核对 MariaDB 默认「优先」、证书链限制提示及切换档位。隔离 GTK registered_server_drivers_use_their_own_connection_parameters 核对首次从禁用 TLS 的驱动切入 PostgreSQL 默认完整校验、可主动选择禁用、切回原驱动恢复 TLS 设置。sqlite_profile_does_not_overwrite_server_fields 验证预填 SQLite 不影响服务器 TLS。 SQL Server 2022、2025 隔离 GTK 实测默认 verify-full、主动选择 required、使用保存凭据重新连接。严格证书与错误 CA 由 ODBC 实库用例验证。）
- 实现备注：支持五档的驱动按禁用（disabled）/ 优先（preferred）/ 必需（required）/ 校验 CA（verify-ca）/ 完整校验（verify-full）排列，默认「优先」。PostgreSQL 提供完整校验和禁用。SQL Server 提供完整校验和必需加密，明确标注必需加密档不校验证书。两者默认完整校验。标签随驱动能力重建：驱动做不到只校链时，第四档写「校验 CA（verify-ca，本驱动等同 verify-full）」并给副标题「本驱动无法只校验证书链：仍会校验主机名」。文件型驱动没有 TLS：不显示该行，落盘的 tls_mode 是 disabled，不写一个假的安全策略。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 服务器型驱动 | 按驱动可用的模式重建列表与标签。首次切入 PostgreSQL 或 SQL Server 使用完整校验。SQL Server 支持用户主动选择必需加密。回到编辑档案的原驱动时恢复该驱动的 TLS 输入；切入其他服务器驱动时保留已有输入与上一个驱动中较严格的有效档位。源驱动的校验 CA 已经验证主机名时，切到只校链的驱动会保留完整校验。SQLite 的文件参数不改变服务器表单的 TLS 档位。 | `src/dialog.rs::ConnectionDialog::apply_server_selection、src/dialog.rs::effective_tls_mode` |
| load | 选中「校验 CA」且驱动不支持只校链 | 该行副标题写「本驱动无法只校验证书链：仍会校验主机名」；切到别的档位时副标题立刻消失 | `src/dialog.rs:502、src/dialog.rs:788` |

### `dialogs.connection.fields.file_path` 数据库文件（含「浏览」）

kind `control` · status `active` · parent `dialogs.connection.fields`

- 样式：槽位 `dialogs`；尺寸 `font_ui`、`secondary_min_height`
- 无障碍：可访问名「数据库文件」
- 同步：Linux done（隔离 X11 test_01_startup.py::test_connection_form_switch_validation_and_pending 验证空路径与缺文件提示和真实 SQLite 连接。test_sqlite_file_chooser_cancel_and_select 验证原生选择器取消保留路径且无错误日志，接受已有文件后回填路径。 隔离 X11 test_48_sqlite_file_open.py 核对冷启动预填、显式保存、重复定位和无效文件提示。 隔离 X11 test_replaced_file_cannot_be_tested_or_saved 校验同路径替换被拒绝，档案保持空白。）
- 实现备注：路径可手输，也可点行尾「浏览」用系统文件选择器（标题「选择 SQLite 数据库文件」，过滤 *.db、*.sqlite、*.sqlite3）。文件选择器取消不算错误：不写行、不记错误日志。:memory: 是合法路径：不要求文件存在。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 文件型驱动 | 打开系统文件选择器；选中后只把路径写进输入行，其余流程与手输完全相同（取消则什么都不改） | `src/dialog.rs:197、src/dialog.rs:801` |
| click | 提交时路径为空或文件不存在 | 状态行写「请填写数据库文件路径（例如 /home/me/app.db）」或「数据库文件不存在：<路径>（请选择已有文件，或先用 sqlite3 创建）」，不发任何 RPC | `src/driver_form.rs:210、src/driver_form.rs:217` |
| load | 快速打开已有 SQLite 文件 | 预填已经校验的本地文件路径。本次表单固定路径，测试连接和正式连接核对 SQLite 实际打开的文件身份。原路径被替换时提示重新打开，阻止建立错误档案。 | `src/dialog.rs::ConnectionDialog::apply_sqlite_file` |

### `dialogs.connection.fields.read_only` 「只读打开」

kind `control` · status `active` · parent `dialogs.connection.fields`

- 样式：槽位 `dialogs`；尺寸 `font_ui`、`min_target`
- 无障碍：可访问名「只读打开」
- 同步：Linux done（隔离 X11 test_01_startup.py::test_connection_form_switch_validation_and_pending 验证原生只读开关、只读内存库的拒绝提示及只读打开实际合成 SQLite 文件。）
- 实现备注：副标题「以只读方式连接：数据库会拒绝任何写入（数据页会显示只读原因）」；只对文件型驱动显示。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 已勾选只读且路径是 :memory: | 状态行写「内存数据库（:memory:）不支持只读模式」，不发任何 RPC（与后端同一条规则，提前在界面说清） | `src/driver_form.rs:225、src/dialog.rs:205` |

### `dialogs.connection.credential_note` 凭据说明行（「密码只写入系统凭据库」）

kind `control` · status `active` · parent `dialogs.connection`

- 样式：槽位 `dialogs`；尺寸 `font_status`
- 无障碍：可访问名「密码只写入系统凭据库」
- 同步：Linux done（隔离 X11 test_01_startup.py::test_connection_form_switch_validation_and_pending 验证凭据说明在 MariaDB 表单出现，切为 SQLite 时消失，切回 MariaDB 时恢复。）
- 实现备注：只说事实，不说安全承诺以外的内容：配置里只有一个随机引用。不需要密码的驱动隐藏这一行（说了也没有含义）。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 当前驱动需要密码 | 显示两行：「密码只写入系统凭据库」与「连接配置只保存一个随机引用；系统凭据库不可用时如实报错，不会回退明文保存」 | `src/dialog.rs:228、src/dialog.rs:430` |

### `dialogs.connection.status` 状态行（校验 / 测试结果 / 失败）

kind `control` · status `active` · parent `dialogs.connection`

- 样式：槽位 `dialogs`；尺寸 `font_status`
- 无障碍：可访问名「连接状态」
- 同步：Linux done（单测 timeouts_are_recognised_by_code_and_status 核对超时原码。Arch 隔离入口 d01_mariadb_connection_probe.py、d04_sqlserver_probe.py::test_missing_odbc_driver 通过，拒绝端口保留驱动错误码，同表单改回服务端口成功。§7.1 失败三段文案口径。隔离原生 GTK save_reply_unlocks_only_the_new_dialog_that_submitted_it 读取原窗口的 backend.unavailable，并核对后打开的凭据提示文本。late_test_reply_preserves_the_current_dialog_operation 验证迟到测试结果对当前操作的隔离。 隔离 X11 test_replaced_file_cannot_be_tested_or_saved 核对身份变化状态文案。隔离 d04_sqlserver_probe.py::test_missing_odbc_driver 读取安装提示和 sqlserver.odbc_missing。）
- 实现备注：单行区，失败时按两行显示三段：分类主标题、后端文案、稳定错误码（形如「认证失败：用户名或密码错误」/「<detail> [<code>]」），可换行、左对齐、占满可用宽度。成功 / 失败 / 说明三种语义只靠样式类区分，不换控件。状态行只在对话框里，不落到状态栏、不弹第二个提示框。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 保存前本地校验不通过 | 显示具体校验原因。已有凭据因数据库变更无法复用且密码为空时，显示「数据库已更改，请重新输入密码。」。测试或保存的本地校验失败时无 RPC，对话框保持打开。 | `src/driver_form.rs::build_draft、src/dialog.rs::ConnectionDialog::request` |
| load | 「测试连接」成功 | 写「连接成功：延迟 <N> ms · 服务端版本 <version>」；后端未返回版本时写「未知（后端未返回版本）」，并把返回的凭据引用留在对话框里复用 | `src/dialog.rs:537、src/ui.rs:612` |
| load | 测试或保存失败 | 在仍打开的发起对话框显示两行：分类主标题（如「认证失败：用户名或密码错误」「系统凭据库不可用（不会回退明文保存）」「连接超时」），下一行是后端文案加「[稳定错误码]」（如 mariadb.auth_failed / credential.not_found / timeout）。数据库连接失败保留 mariadb.connection_failed 等驱动码。连接超时保留服务端原码，缺少原码时使用 timeout。只有明确的凭据错误码才提示凭据故障，不能仅凭通用 RPC 状态推断。 | `src/dialog.rs::ConnectionDialog::finish_test、src/dialog.rs::ConnectionDialog::show_failure、src/ui.rs::PendingConnectionSave::finish` |
| load | SQL Server 连接返回 sqlserver.odbc_missing | 提示安装并注册 Microsoft ODBC Driver 18 for SQL Server，保留驱动错误码，避免误报系统凭据库不可用。 | `src/backend/connection.rs::ConnectionFailure::from_status` |
| load | 切换驱动，或上一次的错误已不适用 | 状态行收起，旧驱动的错误不留在屏幕上 | `src/dialog.rs:457、src/dialog.rs:599` |
| load | 快速打开预填的 SQLite 文件已经被替换，再测试或保存连接 | 显示「所选 SQLite 文件已更换。请关闭此窗口并重新打开文件。」并保留表单 | `src/backend/connection.rs::ConnectionFailure::sqlite_file_changed` |

### `dialogs.connection.actions` 底部操作条（状态行 + 两个按钮）

kind `container` · status `active` · parent `dialogs.connection`

- 样式：槽位 `dialogs`；尺寸 `gap_md`、`gap_xl`、`fs_button_min_height`、`min_target`
- 同步：Linux done（隔离 X11 test_01_startup.py::test_connection_form_switch_validation_and_pending 暂停本用例伴生进程，验证提交按钮与输入行在途禁用、真实键鼠无法改变输入，回包后恢复。）
- 实现备注：「测试连接」靠起始侧，保存动作靠末侧；状态行显示时在两按钮之间左对齐。底栏上下留白 gap_md、左右留白 gap_xl。对话框本身没有「断开中」这一态：连接 / 断开中的重复点击由连接注册表忽略（见 object_tree 连接行），本对话框只在请求在飞期间整体禁用。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 「测试连接」「保存并连接」或「保存」的请求在途 | 两个提交按钮、驱动下拉与全部输入行（包含别名）一并禁用，避免重复提交或编辑。回包后按驱动与能力恢复可用性 | `src/dialog.rs::ConnectionDialog::set_pending` |

### `dialogs.connection.actions.test` 「测试连接」

kind `control` · status `active` · parent `dialogs.connection.actions`

- 样式：槽位 `dialogs`；尺寸 `fs_button_min_height`、`min_target`
- 无障碍：可访问名「测试连接」
- 同步：Linux done（隔离 X11 test_01_startup.py::test_connection_form_switch_validation_and_pending 与 test_save_and_connect_creates_another_profile_for_the_same_target 验证校验、在途禁用、结果及私有档案未变。原生 GTK test_reply 验证按 UUID 恢复原窗口，迟到回包不改变当前保存或测试。）
- 实现备注：测试不会保存档案或建立持久会话。输入了新密码时，worker 临时写入系统凭据库，收到测试结果后尝试清理该临时引用；已有凭据按引用读取。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 有可用驱动（ListDrivers 非空且前端认识该驱动），请求不在飞 | 先做本地校验，通过后整体置为禁用、状态行写「正在测试连接…」，调 TestConnection。只有仍打开且等待该次测试的发起对话框收到结果后恢复可用性并更新状态行；成功回「连接成功：延迟 … ms · 服务端版本 …」，失败回分类错误两行。 | `src/dialog.rs::request、src/dialog.rs::finish_test、src/ui.rs 的 Event::Tested 分支` |
| click | 没有可用驱动（后端未返回驱动，或前端没有该驱动的表单） | 按钮禁用，点不动：不发测试请求，也不退回一份写死的 MariaDB 表单 | `src/dialog.rs::ConnectionDialog::apply_selection` |

### `dialogs.connection.actions.save` 保存动作（新建：「保存并连接」/ 编辑：「保存」）

kind `control` · status `active` · parent `dialogs.connection.actions`

- 样式：槽位 `dialogs`；尺寸 `fs_action_min_height`、`min_target`；颜色 `sqarvo_brand_deep`、`sqarvo_brand_on_deep`
- 无障碍：可访问名「保存并连接（新建）/ 保存（编辑）」
- 同步：Linux done（隔离原生 GTK save_reply（run.eKet17J6，3 PASS）验证原窗口结算、标签与档案配对、派发失败解锁、迟到成功仍发布档案和会话且当前窗口保持在途。隔离 AT-SPI run.Rzb5A92v 验证普通新建并连接、取消与 Escape 守卫、同目标新档案及编辑保留 UUID 并递增 revision。）
- 实现备注：建议动作：实底用品牌深档 + 深档前景（与工具条「连接」同一条 token），hover / active 只叠半透明，不退回系统强调色。两种入口两种语义：新建 = 保存并立即连接；编辑 = **只保存**（写配置与凭据，不建会话、不重连），下次连接时生效。档案由 SaveProfile 写入，密码保存在系统凭据库；档案仅保存凭据引用。新建保存成功建立会话并进入工作区；编辑保存成功刷新连接树对应行。结果的窗口反馈由发起实例消费。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 新建态（工具条「连接」进入）、本地校验通过、驱动可用 | 整体置为禁用，状态行写「正在保存密码并建立会话…」。保存请求结算前禁止取消和普通原生关闭。密码写入系统凭据库，档案仅保存凭据引用。每次新建成功都保存一个独立 UUID，即使目标或别名相同；连接新档案后关闭发起对话框并进入工作区。失败时在发起对话框恢复可用性并显示原因。 | `src/dialog.rs::request、src/config.rs::save_request、src/backend/worker.rs::run_save_and_connect、src/ui.rs::finish_save_and_connect` |
| click | 编辑态（「编辑连接…」进入）、本地校验通过 | 按钮文案是「保存」。按 UUID 与 revision 更新所选档案，允许与其它档案指向同一目标。保存结算前禁止取消和普通原生关闭。成功后关闭发起对话框并刷新连接行，失败则在发起对话框显示原因并恢复关闭操作。普通编辑不建立会话；从标签补录凭据时，成功后按发起对话框记录的档案与标签完成重绑。 | `src/config.rs::save_request、src/backend/worker.rs::run_save_only、src/ui.rs::finish_connection_save` |
| click | 本地校验不通过 | 不提交：状态行给原因，对话框保持打开，用户改正后可再点 | `src/dialog.rs:739` |
| click | 保存请求无法派发到后端 worker | 状态行写「本地后端未连接」（错误码 backend.unavailable），提交按钮和关闭操作恢复可用 | `src/ui.rs::submit_save、src/backend/connection.rs::ConnectionFailure::backend_unavailable` |

### `dialogs.connection.actions.cancel` 「取消」

kind `control` · status `active` · parent `dialogs.connection.actions`

- 样式：槽位 `dialogs`；尺寸 `fs_button_min_height`、`min_target`
- 无障碍：可访问名「取消」
- 同步：Linux done（隔离 AT-SPI run.Rzb5A92v 验证提交前可点取消或按 Escape 关闭，保存请求在途时两个入口均不能关闭。隔离原生 GTK save_reply（run.eKet17J6）验证凭据提示打开后原窗口仍能单独关闭或解锁，派发失败恢复关闭。）
- 实现备注：在标题栏左侧，不在底部操作条里：破坏性为零的出口不需要挤在提交按钮旁边。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 对话框已打开，且没有已派发、尚未结算的保存请求 | 点击取消或使用 Escape 可关闭对话框。提交前关闭只丢弃表单输入，新建对话框重开时从默认值开始 | `src/dialog.rs::ConnectionDialog::build、src/dialog.rs::ConnectionDialog::request` |
| load | 「保存并连接」或「保存」已派发，尚未结算 | 禁用取消和普通原生关闭（包括 Escape）。保存结果只结算发起对话框的关闭状态，成功时自动关闭该对话框。 | `src/dialog.rs::ConnectionDialog::request、src/ui.rs::PendingConnectionSave::finish` |

### `dialogs.about` 关于对话框

kind `container` · status `active` · parent `dialogs`

- 样式：槽位 `dialogs`；尺寸 `gap_page`、`gap_md`、`gap_lg`
- 无障碍：可访问名「关于 Squarvo」
- 原生控件：gtk:AdwDialog（自绘内容）
- 同步：Linux done（隔离 X11 test_01_startup.py::test_handshake_stage_and_about 验证握手前和握手后均可打开、重复触发只有一个关于对话框，以及原生关闭。）
- 实现备注：自绘对话框：宽度 620、高度 520 是代码常量，未进 metrics（P1 补齐）。不依赖后端：后端未握手时照样能打开，诊断区块改写端点文件与「后端：尚未握手完成」。内容顺序固定：应用名与版本 → 「后端诊断」标题 → 诊断逐行 → 保密说明。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 帮助 → 关于 Squarvo（任意状态，不依赖后端） | 打开对话框；已打开时只把它前置，不叠第二个 | `src/ui.rs::show_about、src/ui.rs（win.about）` |
| load | 内容高于可视区 | 纵向滚动，横向永不滚动；长路径按字符折行，不让一个没有空格的长字符串把对话框顶宽 | `src/ui.rs::show_about（ScrolledWindow、WrapMode::WordChar）` |

### `dialogs.about.app_info` 名称 / 版本 / 一句说明

kind `control` · status `active` · parent `dialogs.about`

- 样式：槽位 `dialogs`；尺寸 `font_panel`
- 无障碍：可访问名「Sqarvo 版本」
- 同步：Linux done（隔离 X11 test_01_startup.py::test_handshake_stage_and_about 读取应用名、与桌面 --version 和 --build-info 一致的构建版本及应用说明。）
- 实现备注：版本号取编译期产品构建版本，和桌面程序的自报版本一致；字号来自 Adw 的 title-1 与 dim-label，未进 metrics。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 对话框打开 | 三行：「Sqarvo」、「版本 <构建版本>」、「轻量级原生数据库客户端（Linux 前端：GTK4 + libadwaita）」 | `src/ui.rs::show_about（BUILD_VERSION）` |

### `dialogs.about.protocol` 后端版本与协议

kind `control` · status `active` · parent `dialogs.about`

- 样式：槽位 `dialogs`；尺寸 `font_status`
- 无障碍：可访问名「后端版本与协议」
- 同步：Linux done（隔离 X11 test_01_startup.py::test_handshake_stage_and_about 验证等待时无版本行，真实后端握手后显示实际服务版本与协议 v1。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 后端已握手 | 写「后端版本：<service_version>（协议 <protocol_version>，<build_profile> 构建）」 | `src/ui.rs::backend_diagnostic_lines` |
| load | 后端未握手 | 不写版本与协议行，诊断区块改写「端点文件：<路径>」与「后端：尚未握手完成」——不编造版本号 | `src/ui.rs::show_about` |

### `dialogs.about.diagnostics` 后端诊断字段

kind `control` · status `active` · parent `dialogs.about`

- 样式：槽位 `dialogs`；尺寸 `font_status`、`gap_lg`
- 无障碍：可访问名「后端诊断」
- 同步：Linux done（隔离 X11 test_01_startup.py::test_handshake_stage_and_about 对照本次伴生进程的 PID、端点、传输、已注册驱动及工作区会话行。）
- 实现备注：逐行一个标签，全部可选中复制（对报障有用），逐字折行。版本不一致必须显式写出来，不能静默：可能连到了旧版本后端或读到了过期端点文件。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 后端已握手 | 逐行给：传输方式、后端进程 PID（由前端启动：是 / 否）、端点文件、版本不一致时「注意：端点记录的后端版本 … 与 GetVersion 返回的 … 不一致。」、已注册驱动「显示名（driver_id）」清单（无驱动时写「已注册驱动：（后端未返回任何驱动）」） | `src/ui.rs::backend_diagnostic_lines` |
| load | 有工作区 | 有连接名或初始会话时追加相应信息（初始会话只展示短 ID）；展示标签会话总数及逐条会话行 | `src/ui.rs::show_about、src/tabs.rs::session_lines` |

### `dialogs.about.privacy_note` 保密说明行

kind `control` · status `active` · parent `dialogs.about`

- 样式：槽位 `dialogs`；尺寸 `font_status`
- 无障碍：可访问名「保密说明」
- 同步：Linux done（隔离 X11 test_01_startup.py::test_handshake_stage_and_about 读取握手前后的保密说明，断言所有关于标签均未包含本次隔离端点的令牌。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 对话框打开 | 写「本对话框只在本机显示，不含密码、凭据引用与 token。」（诊断字段里也确实没有这三样） | `src/ui.rs::show_about、src/ui.rs::backend_diagnostic_lines` |

## 信息面板（`inspector`）

右侧信息面板。固定标题、对象身份、按能力显示的切换区与独立滚动内容；跟随活动工作区，并可临时预览对象、下钻字段或查看只读 DDL 快照。

| 组件 | 名称 | kind | 状态 | Linux |
|---|---|---|---|---|
| `inspector` | 信息面板 | area | active | done |
| `inspector.header` | 　信息面板标题与对象身份 | container | active | done |
| `inspector.empty` | 　空态（内容区留白） | container | active | done |
| `inspector.connection` | 　连接信息 | container | active | done |
| `inspector.field` | 　双列属性行 | row | active | done |
| `inspector.catalog` | 　库与 Schema 信息 | container | active | done |
| `inspector.object` | 　表与视图信息 | container | active | done |
| `inspector.pane_switch` | 　信息／DDL 切换条 | container | active | done |
| `inspector.pane_switch.ddl` | 　　「DDL」按钮 | control | active | done |
| `inspector.pane_switch.info` | 　　「信息」按钮 | control | active | done |
| `inspector.object.info` | 　　对象信息分组 | container | active | done |
| `inspector.object.info.children` | 　　　索引、触发器与共同分页 | container | active | done |
| `inspector.object.info.children.trigger_picker` | 　　　　触发器选择 | control | active | done |
| `inspector.object.info.children.load_more` | 　　　　加载更多索引和触发器 | control | active | done |
| `inspector.object.info.children.retry` | 　　　　重试读取索引和触发器 | control | active | done |
| `inspector.object.info.children.view_ddl` | 　　　　查看触发器 DDL | control | active | done |
| `inspector.object.info.refresh` | 　　　刷新信息面板 | control | active | done |
| `inspector.object.info.more` | 　　　信息面板更多操作 | control | active | done |
| `inspector.object.info.trigger_ddl` | 　　　触发器 DDL 正文 | container | active | done |
| `inspector.object.info.trigger_ddl.copy` | 　　　　复制触发器 DDL | control | active | done |
| `inspector.object.info.trigger_ddl.back` | 　　　　返回表信息 | control | active | done |
| `inspector.object.info.trigger_ddl.retry` | 　　　　重试读取触发器 DDL | control | active | done |
| `inspector.object.info.columns` | 　　　字段与输出字段 | container | active | done |
| `inspector.object.info.columns.row` | 　　　　字段入口 | control | active | done |
| `inspector.object.info.pk` | 　　　主键分组 | container | active | done |
| `inspector.object.ddl` | 　　DDL 正文 | container | active | done |
| `inspector.object.ddl.warning` | 　　　DDL 琥珀警示（exact=false） | control | active | done |
| `inspector.column` | 　列详情 | container | active | done |
| `inspector.state` | 　对象信息状态 | container | active | done |
| `inspector.txn_hint` | 　跨标签事务提示行 | control | active | done |
| `inspector.object.info.status` | 　　　信息读取状态 | container | active | done |
| `inspector.header.restore` | 　　返回当前对象 | control | active | done |
| `inspector.column.back` | 　　返回对象信息 | control | active | done |
| `inspector.object.ddl.copy` | 　　　复制 DDL | control | active | done |
| `inspector.object.ddl.enlarge` | 　　　扩大查看 DDL | control | active | done |
| `inspector.object.ddl.snapshot` | 　　　DDL 只读快照 | container | active | done |

### `inspector` 信息面板

kind `area` · status `active`

- 样式：槽位 `inspector`；尺寸 `inspector_width`、`inspector_min`、`inspector_max`、`inspector_gap`
- 无障碍：可访问名「信息面板」
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_hidden_inspector_uses_latest_tree_target 验证隐藏停发请求、恢复最新目标。）
- 实现备注：区域 06，宽度与显隐继续由 shell.layout 及窗口状态管理。隐藏时记录最新目标并暂停面板主动读取。重新出现时加载尚未读取的最新目标和页。数据标签默认对应实际表／视图；SQL 对应真实绑定库／Schema，未绑定显示空态；已有设计器以数据库对象为准，草稿不作为对象；Objects 保留范围和选择语义。用户主动选择树对象或网格列头可临时预览，预览不打开中央标签、不改变绑定。标签或绑定变化结束预览和字段下钻。对象引用和浏览会话用于隔离请求响应与行数。重复标签状态事件不触发读取，后台完成不能抢占目标。当前会话失效则作废相关请求；仅当活动标签的默认目标仍有有效会话时恢复。全局断连清理当前内容。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| drag | 面板可见 | 拖动调整并保存该侧首选宽度，双击恢复默认宽度 | `src/shell.rs` |
| load | 隐藏时目标发生变化 | 停止面板主动元数据请求，重新显示时读取最新目标 | `src/inspector.rs::set_panel_visible` |

### `inspector.header` 信息面板标题与对象身份

kind `container` · status `active` · parent `inspector`

- 样式：槽位 `inspector`；尺寸 `navigation_header_height`、`navigation_header_button`、`font_weight_heading`、`gap_xl`、`gap_sm`、`gap_xs`、`gap_xxs`、`font_inspector_identity`、`font_ui`、`font_weight_title`、`font_weight_ui`、`icon_box`；颜色 `sqarvo_status_fg`
- 无障碍：可访问名「对象身份」
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_info_detail_and_ddl_snapshot 断言固定身份、完整路径说明和切换语义；test_phase4_preview_restore_and_more 验证临时预览恢复。）
- 实现备注：固定标题栏复用连接面板的高度、顶边和基线、横向内缩、标题字重和更多操作按钮规格，有适用动作时才显示更多操作。面板正文保留统一横向内缩。对象名和导航树的对象图标同行。次级行显示类型与已知库或父表，下面单列连接及剩余路径。没有值的行省略。连接驱动在基本信息中展示一次。长名称和路径省略并保留完整 tooltip 和可访问说明。临时预览显示独立提示；有有效默认对象时可恢复。

### `inspector.empty` 空态（内容区留白）

kind `container` · status `active` · parent `inspector`

- 样式：槽位 `inspector`；尺寸 `gap_xl`
- 同步：Linux done（test_14_inspector_no_cache.py::test_table_info_pages_retry_and_refresh 清除选择后的空态外壳与菜单关闭。）
- 实现备注：空页的内容区留白，保留「信息面板」标题。没有可操作的对象时隐藏更多操作。启动态还没有连上任何数据库时也走这一页，与连接态共用同一份实现，不存在「启动态无面板」这一档。分组行被选中时同样落到这一页：分组没有对象信息，面板不另立一套空白文案。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 选中分组行，或树里没有任何选中对象 | 无有效展示目标且无适用动作时，保留「信息面板」标题，隐藏更多操作，内容区留白。 | `src/inspector.rs::show_empty` |

### `inspector.connection` 连接信息

kind `container` · status `active` · parent `inspector`

- 样式：槽位 `inspector`
- 原生控件：gtk:GtkExpander
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_restore_recovers_transaction_hint_for_displayed_scope 验证连接会话和身份归属。）
- 实现备注：基本信息默认展开；已知连接参数和服务端信息分组默认折叠。双列属性省略缺失值，用户名、库与地址各自展示。刷新重新读取当前已有连接状态，沿用注册表现有快照，不建立会话。连接名更新使用稳定档案键。

### `inspector.field` 双列属性行

kind `row` · status `active` · parent `inspector`

- 样式：槽位 `inspector`；尺寸 `font_ui`、`font_weight_ui`、`gap_sm`、`gap_xxs`；颜色 `sqarvo_status_fg`
- 无障碍：可访问名「（行内容：字段标签 + 值）」
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_info_detail_and_ddl_snapshot 核对真实行数和字段详情；test_15_refresh_regressions.py::test_catalog_overview_shows_loaded_counts 核对已知库属性。）
- 实现备注：属性名与值在无底板的双列行内对齐。属性名弱化，值可选中复制。长名称和长值均可换行。值是长 token（如凭据引用）时按字符折行：按词折行会把面板的最小宽度顶大，面板就拖不回 inspector_width。值为空白时整行不渲染，所以「拿不到」表现为这一行不出现（§5），不用占位符号冒充。连接、库、表与列详情共用行模板，保持属性在分组内的顺序。

### `inspector.catalog` 库与 Schema 信息

kind `container` · status `active` · parent `inspector`

- 样式：槽位 `inspector`
- 原生控件：gtk:GtkExpander
- 同步：Linux done（test_15_refresh_regressions.py::test_catalog_overview_shows_loaded_counts 验证展开后可读到已知计数；test_query_catalog_tracks_rebind_and_disconnect 验证未知计数、重绑回滚、断连和重连。）
- 实现备注：库名只在对象身份区显示。存在已知计数时显示默认折叠的「对象概况」分组，双列属性中的计数与树的已展开分组一致，标明分页或部分读取。未知数量省略，已成功读取的零数量保留；刷新复用已加载分组，不扫描全库。

### `inspector.object` 表与视图信息

kind `container` · status `active` · parent `inspector`

- 样式：槽位 `inspector`
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_info_detail_and_ddl_snapshot 断言表的图标、名称、类型、路径及语义容器。）
- 实现备注：信息与 DDL 均适用时显示切换条。新进入的默认对象或临时预览从信息页开始。默认目标的手动切页按标签实例记忆且核对对象身份，临时预览切页不写标签偏好。关闭标签清理记忆。面板不保存跨访问元数据缓存。

### `inspector.pane_switch` 信息／DDL 切换条

kind `container` · status `active` · parent `inspector`

- 样式：槽位 `inspector`；尺寸 `gap_xs`、`gap_xxs`、`font_ui`、`font_weight_ui`、`font_weight_title`、`min_target`、`tab_radius`、`radius_sm`；颜色 `sqarvo_navigation_fill`、`sqarvo_inspector_switch_selected`、`sqarvo_overlay`、`sqarvo_frame`、`window_fg_color`
- 无障碍：可访问名「信息面板页面」
- 原生控件：gtk:GtkBox + GtkToggleButton
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_info_detail_and_ddl_snapshot 验证默认信息，切换 DDL，字段下钻时隐藏切换区。）
- 实现备注：顺序为信息、DDL。两页均适用才出现，单一适用内容直接展示。切到不同页只读取该页所需数据。两个原生互斥按钮满宽等分同一轨道并共用文字基线。选中页沿用中央活动标签的中性填充和字重，高对比度下增加描边。

### `inspector.pane_switch.ddl` 「DDL」按钮

kind `control` · status `active` · parent `inspector.pane_switch`

- 样式：槽位 `inspector`
- 无障碍：可访问名「DDL」
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_info_detail_and_ddl_snapshot 断言 SQLite 正文源和按需展示。）
- 实现备注：按现有会话能力显示。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 同时存在信息和 DDL | 按需读取当前对象 DDL 并在独立滚动内容区展示 | `src/inspector.rs::set_pane` |

### `inspector.pane_switch.info` 「信息」按钮

kind `control` · status `active` · parent `inspector.pane_switch`

- 样式：槽位 `inspector`
- 无障碍：可访问名「信息」
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_preview_restore_and_more 验证预览默认信息与恢复默认对象的记忆页。）
- 实现备注：目标信息的分组式展示；新目标默认选中。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 同时存在信息和 DDL | 显示信息页，按当前目标读取元数据 | `src/inspector.rs::set_pane` |

### `inspector.object.info` 对象信息分组

kind `container` · status `active` · parent `inspector.object`

- 样式：槽位 `inspector`；尺寸 `font_title`、`font_weight_title`、`font_ui`、`font_weight_ui`、`min_target`、`gap_sm`、`gap_xxs`、`icon_box`；颜色 `sqarvo_separator`、`sqarvo_status_fg`、`sqarvo_navigation_fill`
- 原生控件：gtk:GtkExpander
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_info_detail_and_ddl_snapshot 核对分组名称、列与主键计数及下钻；test_table_info_pages_retry_and_refresh 核对分页期间省略总数和完整读取后显示真实总数。）
- 实现备注：基本信息及列或输出字段默认展开，主键、索引与触发器分别默认折叠。保留指针、键盘和菜单的展开折叠语义。各信息页共用 GtkExpander。整行标题透明，左侧为标题，右侧依次为已知数量和固定图标槽。正式 symbolic Chevron 右向表示折叠、下向表示展开，使用同一 icon_box。未知数量省略，可靠零数量显示，空说明用次级前景。分隔线只用于表信息的概览与结构分组之间。基本信息展示现有注释和行数，有事实时才显示分组；名称由身份区提供。已加载行数来自匹配完整引用的有效数据标签，包含读取成功返回零行；后台数据读取、关闭与失效只更新相关行数，不读元数据。列和主键分别结算；索引与触发器共用一次分页读取。读取失败留住其他成功数据，页内反馈错误并可刷新或重试。

### `inspector.object.info.children` 索引、触发器与共同分页

kind `container` · status `active` · parent `inspector.object.info`

- 样式：槽位 `inspector`
- 无障碍：可访问名「索引与触发器」
- 同步：Linux done（test_14_inspector_no_cache.py::test_table_info_pages_retry_and_refresh 核对两组各自展开时的共用分页、失败保留、重试、完整计数及迟到响应；s25_mariadb_objects_probe.py::test_mariadb_catalog_stored_object_commands 核对独立触发器分组中的真实 MariaDB DDL。）
- 实现备注：索引与触发器各有独立标题，默认折叠。两组共用一个分页、状态及重试入口，任一组展开时均可访问该入口。触发器选择和 DDL 查看保留在触发器分组内。进一步分页由用户明确触发。仅完整成功读取后各自显示真实总数，空列表使用次级说明。

### `inspector.object.info.children.trigger_picker` 触发器选择

kind `control` · status `active` · parent `inspector.object.info.children`

- 样式：槽位 `inspector`
- 无障碍：可访问名「选择触发器」
- 原生控件：gtk:GtkDropDown
- 同步：Linux done（tests/ui/linux/test_14_inspector_no_cache.py::test_trigger_ddl_view_copy_and_object_isolation）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 已读取一个或多个触发器 | 选中带完整对象引用的触发器。仅改变选择，不发元数据请求。 | `src/inspector.rs::ChildControls::new` |

### `inspector.object.info.children.load_more` 加载更多索引和触发器

kind `control` · status `active` · parent `inspector.object.info.children`

- 样式：槽位 `inspector`
- 无障碍：可访问名「加载更多索引和触发器」
- 原生控件：gtk:GtkButton
- 同步：Linux done（tests/ui/linux/test_14_inspector_no_cache.py::test_table_info_pages_retry_and_refresh）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 索引或触发器分组已展开，当前对象还有有效分页令牌 | 显式读取一页索引与触发器，追加到当前表的结果。正在读取时禁止重复派发。 | `src/inspector.rs::Inspector::continue_info_children` |

### `inspector.object.info.children.retry` 重试读取索引和触发器

kind `control` · status `active` · parent `inspector.object.info.children`

- 样式：槽位 `inspector`
- 无障碍：可访问名「重试读取索引和触发器」
- 原生控件：gtk:GtkButton
- 同步：Linux done（tests/ui/linux/test_14_inspector_no_cache.py::test_table_info_pages_retry_and_refresh）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 索引或触发器分组已展开，当前对象的共同分页读取失败 | 重试失败页。分页状态失效时从第一页重读，成功前保留已显示数据。 | `src/inspector.rs::Inspector::continue_info_children` |

### `inspector.object.info.children.view_ddl` 查看触发器 DDL

kind `control` · status `active` · parent `inspector.object.info.children`

- 样式：槽位 `inspector`
- 无障碍：可访问名「查看触发器 DDL」
- 原生控件：gtk:GtkButton
- 同步：Linux done（test_14_inspector_no_cache.py::test_trigger_ddl_view_copy_and_object_isolation 与 s25_mariadb_objects_probe.py::test_mariadb_catalog_stored_object_commands 验证实际原文。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 当前浏览会话声明触发器定义能力且已选中触发器 | 按选中对象的完整引用请求一次 GetDdl，在表信息中打开触发器正文。 | `src/inspector.rs::Inspector::open_trigger_ddl` |

### `inspector.object.info.refresh` 刷新信息面板

kind `control` · status `active` · parent `inspector.object.info`

- 样式：槽位 `inspector`
- 无障碍：可访问名「刷新信息面板」
- 原生控件：gtk:GtkPopoverMenu + GSimpleAction
- 同步：Linux done（test_14_inspector_no_cache.py::test_table_info_pages_retry_and_refresh 从菜单触发刷新并断言仅派发 GetColumns、GetPrimaryKey、ListNodes；test_phase4_hidden_inspector_uses_latest_tree_target 核对只读取当前 DDL；phase4_mariadb_probe.py 验证跨库预览且中央数据不重读。）
- 实现备注：适用时出现在标题栏的「信息面板更多操作」菜单。无父表的结果集列仍可使用其他适用动作，菜单的可访问说明为「当前内容无需重新读取」。有有效父表的列读取失败时，现有错误页说明原因，并可通过刷新重试。按当前对象和页刷新。字段重读父对象必要列信息；连接和库复用本地可得信息。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 当前展示可刷新；否则菜单省略此项 | 仅重读面板，显示读取状态或错误。保留独立的失败重试。中央数据页、绑定、树和全局状态栏保持独立 | `src/inspector.rs::force_reload` |

### `inspector.object.info.more` 信息面板更多操作

kind `control` · status `active` · parent `inspector.object.info`

- 样式：槽位 `inspector`；尺寸 `icon_box`、`icon_button_width`、`icon_button_height`、`radius_sm`
- 无障碍：可访问名「信息面板更多操作」
- 原生控件：gtk:GtkMenuButton + GtkPopoverMenu
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_preview_restore_and_more 断言展开折叠、精确复制和导航定位；test_table_info_pages_retry_and_refresh 验证空态隐藏菜单；test_column_load_error_dismisses_more_menu 验证异步失效关闭旧菜单并保留适用的刷新。）
- 实现备注：按当前对象及页面的适用性依次提供刷新信息面板、复制名称、复制限定名称、在导航树中定位、展开全部分组、折叠全部分组。限定名称依现有方言与引用工具生成。定位复用树的 Reveal，不打开中央标签或修改绑定。触发器正文的操作使用实际触发器。不适用动作省略。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 信息面板可见且至少一项动作适用 | 展开针对当前实际页面的菜单。切换目标或页面、离开字段详情及异步进入错误页均关闭旧菜单。 | `src/inspector.rs::attach_actions` |

### `inspector.object.info.trigger_ddl` 触发器 DDL 正文

kind `container` · status `active` · parent `inspector.object.info`

- 样式：槽位 `inspector`；尺寸 `font_data_cell`、`font_weight_ui`、`gap_md`、`gap_sm`、`gap_xs`、`radius_sm`；颜色 `sqarvo_frame`
- 无障碍：可访问名「触发器 DDL」
- 原生控件：gtk:GtkStack + GtkSourceView
- 同步：Linux done（隔离用例 test_14_inspector_no_cache.py 验证复用只读面板中的真实触发器原文、复制、隔离及重试。 test_trigger_ddl_view_copy_and_object_isolation 断言触发器缩进、原文复制和切换隔离。）
- 实现备注：使用同一紧凑工具栏、来源标题与带边框的只读编辑器。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 已明确请求当前 SQLite 或 MariaDB 触发器的 DDL | 复用公共只读 DDL 面板，分行显示触发时机、所属表和缩进后的正文。切换对象或离开正文使在途结果失效。 | `src/ddl.rs::DdlPanel::show_trigger` |

### `inspector.object.info.trigger_ddl.copy` 复制触发器 DDL

kind `control` · status `active` · parent `inspector.object.info.trigger_ddl`

- 样式：槽位 `inspector`；尺寸 `icon_box`、`icon_button_width`、`icon_button_height`、`radius_sm`
- 无障碍：可访问名「复制触发器 DDL」
- 原生控件：gtk:GtkButton
- 同步：Linux done（tests/ui/linux/test_14_inspector_no_cache.py::test_trigger_ddl_view_copy_and_object_isolation）
- 实现备注：复制符号按钮保留可访问名称，提示说明操作或不可用原因。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 当前触发器已取得 DDL | 复制当前触发器的完整正文到系统剪贴板，不发请求。 | `src/ddl.rs::DdlPanel::build` |

### `inspector.object.info.trigger_ddl.back` 返回表信息

kind `control` · status `active` · parent `inspector.object.info.trigger_ddl`

- 样式：槽位 `inspector`；尺寸 `font_ui`、`font_weight_ui`、`min_target`、`gap_xs`
- 无障碍：可访问名「返回表信息」
- 原生控件：gtk:GtkButton
- 同步：Linux done（tests/ui/linux/test_14_inspector_no_cache.py::test_trigger_ddl_view_copy_and_object_isolation）
- 实现备注：采用平面按钮，沿用原生焦点和点击状态。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 显示触发器 DDL | 返回当前表信息和已读页面，不重复读取元数据。 | `src/inspector.rs::Inspector::close_trigger_ddl` |

### `inspector.object.info.trigger_ddl.retry` 重试读取触发器 DDL

kind `control` · status `active` · parent `inspector.object.info.trigger_ddl`

- 样式：槽位 `inspector`；尺寸 `font_ui`、`font_weight_ui`、`min_target`、`gap_xs`
- 无障碍：可访问名「重试读取触发器 DDL」
- 原生控件：gtk:GtkButton
- 同步：Linux done（tests/ui/linux/test_14_inspector_no_cache.py::test_trigger_ddl_view_copy_and_object_isolation）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 当前触发器 DDL 读取失败 | 按原触发器引用重试一次 GetDdl。 | `src/ddl.rs::DdlPanel::show_trigger` |

### `inspector.object.info.columns` 字段与输出字段

kind `container` · status `active` · parent `inspector.object.info`

- 样式：槽位 `inspector`
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_info_detail_and_ddl_snapshot 验证字段快照与分组计数；test_phase4_field_refresh_replaces_parent_snapshot 验证删除后的父页更新。）
- 实现备注：默认展开。列表及标题数量以实际 GetColumns 元数据生成，空结果和读取错误分别表达。

### `inspector.object.info.columns.row` 字段入口

kind `control` · status `active` · parent `inspector.object.info.columns`

- 样式：槽位 `inspector`；尺寸 `font_ui`、`font_weight_ui`、`min_target`、`gap_sm`、`gap_xs`、`icon_box`；颜色 `sqarvo_status_fg`
- 无障碍：可访问名「（字段名 · 原生类型）」
- 原生控件：gtk:GtkButton
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_info_detail_and_ddl_snapshot 字段下钻和返回均无额外请求。）
- 实现备注：透明原生按钮整行可操作，左列为字段名，右列末端对齐原始类型，右向正式 symbolic Chevron 与分组共用固定尾槽。已确认主键标识紧邻字段名。组合可访问名称和 tooltip 保持「字段名 · 原生类型」。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 已有该对象的字段信息 | 复用当前字段快照进入字段详情，不重复 GetColumns | `src/inspector.rs::open_field_detail` |

### `inspector.object.info.pk` 主键分组

kind `container` · status `active` · parent `inspector.object.info`

- 样式：槽位 `inspector`
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_info_detail_and_ddl_snapshot 核对主键列数量、真实主键列 id（1）、默认折叠及展开零额外请求。）
- 实现备注：默认折叠。主键列按驱动报告位置排序，标题显示已确认的主键列数，包含零。真实空主键与读取失败分别表达。

### `inspector.object.ddl` DDL 正文

kind `container` · status `active` · parent `inspector.object`

- 样式：槽位 `inspector`；尺寸 `font_data_cell`、`font_weight_ui`、`font_weight_cell`、`gap_md`、`gap_sm`、`gap_xs`；颜色 `sqarvo_separator`
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_info_detail_and_ddl_snapshot 验证原文与 SQLite 独立读取一致，只读复制。 PostgreSQL 隔离 d03_postgresql_routing_probe.py 核对第二个 Database 的物化视图定义读取。 test_phase4_info_detail_and_ddl_snapshot 和 test_existing_sqlite_view_shows_readonly_select_and_inspector_ddl 验证排版和复制原文。）
- 实现备注：紧凑工具栏显示当前定义标题与两个操作符号，用细线与正文分隔。只读 GtkSourceView 与对象 DDL 对话框、快照共用等宽字号。保留语法高亮、选择和横纵滚动，Ctrl+C 复制所选排版文本。加载、空响应、权限不足、不支持、对象失效和无会话分别表达。非精确结果附可靠性警告。DDL 和 Definition 按方言分行展示表列、查询子句和存储对象正文，嵌套层级缩进四个空格。保留标识符、字面量和注释。超出分析上限或无法可靠分词时展示完整原文。PostgreSQL 物化视图使用同一入口查看重建定义。

### `inspector.object.ddl.warning` DDL 琥珀警示（exact=false）

kind `control` · status `active` · parent `inspector.object.ddl`

- 样式：槽位 `inspector`；尺寸 `font_ui`、`font_weight_ui`、`gap_sm`；颜色 `warning_color`
- 无障碍：可访问名「（完整可见警示文本，含来源说明）」
- 同步：Linux done（scripts/run-ui-tests-isolated.sh tests/ui/linux/ddl_warning_probe.py：合成 exact=false 的警示全文、正文、来源与只读快照可访问；切换 exact=true 对象时 Inspector 清除警示，旧快照保留。Ubuntu 26.04 隔离用例 1 PASS。）
- 实现备注：警示行在正文上方、可折行，颜色只走 @warning_color（与状态行的警告文字同源）。Inspector 与独立快照使用相同的警示文本和可访问名称。拼装正文的可访问名称为「DDL 正文」。exact=true（数据库原文）时整行不出现：原文不再另写来源说明。文案里带来源说明（拼装器版本与缺失项），用户能看出这份 DDL 缺了什么。切换对象时清除 Inspector 的旧警示。已打开的独立快照保留创建时的身份、正文和警示。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | GetDdl 返回非空正文且 exact=false（客户端拼装） | 正文上方出现一行琥珀警示「⚠ 这份 DDL 由客户端拼装，不是数据库原文；信息有损失 · <来源说明>」。可访问名称读取全文，扩大查看时一并捕获。 | `src/ddl.rs::set_warning、DdlPanel::finish、DdlPanel::open_snapshot` |

### `inspector.column` 列详情

kind `container` · status `active` · parent `inspector`

- 样式：槽位 `inspector`
- 原生控件：gtk:GtkExpander
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_info_detail_and_ddl_snapshot 和 test_phase4_field_refresh_replaces_parent_snapshot 验证详情来源、返回、删除失效。）
- 实现备注：来自对象字段的下钻和数据网格列头均复用已获取的列元数据。字段详情、类型属性及约束属性分组以双列展示实际可获得属性。保留默认值语义，以小数位数、主键位置、字符集、排序规则补充可用属性。缺失或不适用属性省略。父对象已知时允许顶部刷新。成功重读列清单会同时更新父页快照；该列已不存在则显示明确状态。内部下钻返回原表信息并保留分组状态。

### `inspector.state` 对象信息状态

kind `container` · status `active` · parent `inspector`

- 样式：槽位 `inspector`
- 同步：Linux done（test_14_inspector_no_cache.py::test_disconnect_clears_display_and_invalidates_requests 验证断连及在途响应丢弃。）
- 实现备注：按当前对象和会话展示缺失、无会话及不支持；断连使在途响应作废。只接受当前对象和请求代次响应。

### `inspector.txn_hint` 跨标签事务提示行

kind `control` · status `active` · parent `inspector`

- 样式：槽位 `inspector`；尺寸 `font_ui`、`font_weight_ui`、`gap_sm`
- 无障碍：可访问名「未提交事务提示」
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_restore_recovers_transaction_hint_for_displayed_scope 验证不同连接预览及恢复原对象的后台事务提示。）
- 实现备注：一行可折行的 caption，没有未提交事务时整行隐藏（不占位）。位置在标题块与分隔线之间：读面板内容之前先看到「别处还有没提交的事务」。当前挂的 sqarvo-inspector-warning 类在 theme.rs 里还没有对应规则，颜色随正文色——警示色待补（未进 theme.rs 的 token）。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 实际展示对象所在的同一连接与数据库或 Schema 范围内，其它标签有未提交事务 | 面板顶部显示「此范围的其它标签还有未提交事务：<标签名…>」。预览与返回时按实际展示对象重算。 | `src/inspector.rs:847、src/ui.rs:1832` |

### `inspector.object.info.status` 信息读取状态

kind `container` · status `active` · parent `inspector.object.info`

- 样式：槽位 `inspector`
- 同步：Linux done（test_14_inspector_no_cache.py::test_table_info_pages_retry_and_refresh 断言索引读取错误、部分内容保留与重试。）
- 实现备注：读取中、错误与成功独立结算，成功的列、主键与子对象分组不会被其他读取失败清除。

### `inspector.header.restore` 返回当前对象

kind `control` · status `active` · parent `inspector.header`

- 样式：槽位 `inspector`；尺寸 `icon_box`、`icon_button_width`、`icon_button_height`、`radius_sm`
- 无障碍：可访问名「返回当前对象」
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_preview_restore_and_more 断言恢复对象及页偏好、树选中与活动工作区。）
- 实现备注：有有效默认对象的临时预览才显示。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 正在临时预览 | 恢复活动标签默认对象与该标签记忆的子页，保留树选中和中央工作区 | `src/ui.rs` |

### `inspector.column.back` 返回对象信息

kind `control` · status `active` · parent `inspector.column`

- 样式：槽位 `inspector`；尺寸 `font_ui`、`font_weight_ui`、`min_target`、`gap_xs`、`icon_box`；颜色 `sqarvo_separator`
- 无障碍：可访问名「返回对象信息」
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_info_detail_and_ddl_snapshot 和字段删除后返回用例断言字段快照复用和已删字段清理。）
- 实现备注：仅对象的字段下钻显示，采用带返回符号的平面按钮，工具条与字段详情分组以细线分隔。回到该父对象的信息页并保留分组、尽可能恢复字段焦点与滚动位置。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 正在查看内部字段详情 | 返回父对象信息页，复用已读取数据 | `src/inspector.rs::finish_field_detail` |

### `inspector.object.ddl.copy` 复制 DDL

kind `control` · status `active` · parent `inspector.object.ddl`

- 样式：槽位 `inspector`；尺寸 `icon_box`、`icon_button_width`、`icon_button_height`、`radius_sm`
- 无障碍：可访问名「复制 DDL」
- 原生控件：gtk:GtkButton
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_info_detail_and_ddl_snapshot 断言真实剪贴板与原文完全一致且零 RPC。）
- 实现备注：复制符号按钮保留可访问名称，提示说明操作或不可用原因。就绪时将数据库返回的完整原文写入剪贴板。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | DDL 正文已就绪 | 复制排版前的完整定义，不读取数据库 | `src/ddl.rs::snapshot` |

### `inspector.object.ddl.enlarge` 扩大查看 DDL

kind `control` · status `active` · parent `inspector.object.ddl`

- 样式：槽位 `inspector`；尺寸 `icon_box`、`icon_button_width`、`icon_button_height`、`radius_sm`
- 无障碍：可访问名「扩大查看 DDL」
- 原生控件：gtk:GtkButton
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_info_detail_and_ddl_snapshot 验证独立窗口、只读和零额外 RPC。）
- 实现备注：扩大查看符号按钮保留可访问名称，提示说明操作或不可用原因。正文就绪时打开独立原生窗口，捕获当前身份、排版文本、DDL 原文和可靠性警告。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | DDL 正文已就绪 | 打开只读快照；操作不创建会话、发请求或改变中央标签 | `src/ddl.rs::open_snapshot` |

### `inspector.object.ddl.snapshot` DDL 只读快照

kind `container` · status `active` · parent `inspector.object.ddl`

- 样式：槽位 `inspector`；尺寸 `workspace_target_width`、`workspace_target_height`、`font_data_cell`、`font_weight_ui`、`gap_md`、`gap_xs`
- 无障碍：可访问名「DDL 只读快照」
- 同步：Linux done（test_14_inspector_no_cache.py::test_phase4_info_detail_and_ddl_snapshot 验证快照完整身份及切换工作区后旧身份和正文不变。 test_phase4_info_detail_and_ddl_snapshot 比对只读快照与面板排版。）
- 实现备注：独立原生只读窗口沿用打开时的排版和字号。Ctrl+C 复制所选文本，复制 DDL 按钮复制完整原文。对象切换、面板刷新和断连不改变已打开快照。

## 对象树（`object_tree`）

左侧导航包含连接标题、本地筛选及显式远程搜索、资源树、右键菜单与反馈。只有主动浏览会改变固定 Objects 的范围。

| 组件 | 名称 | kind | 状态 | Linux |
|---|---|---|---|---|
| `object_tree` | 对象树侧栏 | area | active | done |
| `object_tree.tree` | 　树本体 | container | active | done |
| `object_tree.tree.row` | 　　行模板（箭头 · 图标 · 名称 · 状态） | row | active | done |
| `object_tree.tree.row.expander` | 　　　行首箭头 | control | active | done |
| `object_tree.tree.row.conn` | 　　　连接行 | row | active | done |
| `object_tree.tree.row.catalog` | 　　　库 / Schema 行 | row | active | done |
| `object_tree.tree.row.group` | 　　　资源分类行 | row | active | done |
| `object_tree.tree.row.object` | 　　　资源对象行 | row | active | done |
| `object_tree.tree.row.field` | 　　　列 / 索引 / 触发器行 | row | removed | 已清 |
| `object_tree.tree.row.placeholder` | 　　　辅助行（读取中 / 加载更多 / 重试 / 空说明） | row | active | done |
| `object_tree.search` | 　对象树搜索区 | container | active | done |
| `object_tree.search.box` | 　　搜索输入框 | control | active | done |
| `object_tree.search.status` | 　　搜索状态行 | control | active | done |
| `object_tree.search.results` | 　　远程搜索结果列表 | container | active | done |
| `object_tree.ctx_menu` | 　右键菜单 | container | active | done |
| `object_tree.ctx_menu.connect_saved` | 　　「连接（使用已保存的凭据）」 | item | active | done |
| `object_tree.ctx_menu.disconnect` | 　　「断开连接」 | item | active | done |
| `object_tree.ctx_menu.refresh_connection` | 　　「刷新连接」 | item | active | done |
| `object_tree.ctx_menu.refresh_catalog` | 　　「刷新库」 | item | active | done |
| `object_tree.ctx_menu.refresh_group` | 　　「刷新这一组」 | item | active | done |
| `object_tree.ctx_menu.edit_connection` | 　　「编辑连接…」 | item | active | done |
| `object_tree.ctx_menu.edit_connection.confirm` | 　　　编辑连接前的关闭确认框 | container | active | done |
| `object_tree.ctx_menu.delete_connection` | 　　「删除连接」 | item | active | done |
| `object_tree.ctx_menu.open` | 　　「打开」 | item | active | done |
| `object_tree.ctx_menu.dump_table` | 　　「转储表…」 | item | active | done |
| `object_tree.hint` | 　侧栏底部临时提示行 | control | active | done |
| `object_tree.header` | 　连接标题 | container | active | done |
| `object_tree.header.collapse_all` | 　　全部折叠 | control | active | done |
| `object_tree.header.more` | 　　导航更多菜单 | control | active | done |
| `object_tree.header.more.clear_selection` | 　　　清除选择 | item | active | done |
| `object_tree.search.remote` | 　　搜索已连接的数据库 | item | active | done |
| `object_tree.ctx_menu.commands` | 　　公共对象命令 | item | active | done |
| `object_tree.ctx_menu.commands.ddl` | 　　　对象 DDL 对话框 | container | active | done |
| `object_tree.ctx_menu.commands.recovery` | 　　　结构操作恢复 | container | removed | 已清 |
| `object_tree.ctx_menu.run_sql_file` | 　　库菜单 → 运行 SQL 文件… | item | active | done |

### `object_tree` 对象树侧栏

kind `area` · status `active`

- 样式：槽位 `sidebar`；尺寸 `sidebar_width`、`sidebar_min`、`sidebar_max`；颜色 `window_bg_color`
- 同步：Linux done（tests/ui/linux/test_04_tree.py::test_navigation_pointer_and_filter：固定导航容器、真实动作和筛选；tests/ui/linux/test_16_workspace_context.py::test_navigation_target_and_clear_selection：F5 列表变化拒绝旧菜单。）
- 实现备注：顶部标题和搜索区固定，资源树独立纵向滚动。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| key F5 | 工作区外壳存在，当前页为 Objects 或查询 | 重读已加载的导航层。对象列表沿用原范围；表数据页的 F5 继续刷新该表。 | `src/tree.rs::TreePanel::reload、src/ui.rs` |

### `object_tree.tree` 树本体

kind `container` · status `active` · parent `object_tree`

- 样式：槽位 `sidebar`；尺寸 `navigation_row_height`；颜色 `window_bg_color`
- 无障碍：可访问名「对象树」；Tab 可聚焦，方向键移动或展开，Enter 激活
- 原生控件：gtk:GtkListView + GtkTreeListModel
- 同步：Linux done（tests/ui/linux/test_04_tree.py::test_navigation_pointer_and_filter：真实方向键、Enter、筛选与清词恢复当前选择；tests/ui/linux/test_16_workspace_context.py::test_navigation_target_and_clear_selection：隐藏目标、失效资源与固定页；隔离 GTK reveal_failure_preserves_search_and_newer_explicit_selection、reveal_distinguishes_page_limit_complete_absence_and_incomplete_data。 S30 test_15_refresh_regressions.py::test_sql_editor_ddl_refreshes_objects_on_reentry 核对实库创建、改名、删除和脚本部分执行后同一树分类单次重读。 隔离 X11 test_48_sqlite_file_open.py 验证空树接收 text/uri-list 拖放、预填路径以及重复档案定位。 隔离 X11 test_relative_sqlite_path_and_hardlink_locate_existing_profile 从硬链接定位由后端工作目录解析的普通相对路径和 SQLite URI，覆盖 unix-none、原 URI 保留和不可验证 VFS 的提示。）
- 实现备注：层级为连接 → 库 → 可选 Schema → 分类 → 对象。GTK 虚拟化列表复用会话内缓存。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| key ↑ / ↓ / ← / → | 树有焦点 | 上下键移动逻辑选择；左右键展开、收起或移向父子资源。顶层连接即使没有箭头，已连接时仍可用左右键开合。方向键不改变固定 Objects 范围。 | `src/tree.rs::TreePanel::install_handlers` |
| key Enter | 资源或可操作的辅助行有焦点 | 库、Schema、分类主动浏览固定 Objects；其他行激活其对应动作。 | `src/tree.rs::TreePanel::activate_row` |
| load | 显示的模型折叠、过滤或重建 | 保留逻辑选择。失效目标持续拦截动作；明确重新选择或清除后更新目标。 | `src/tree.rs::TreePanel::restore_visible_selection` |
| load | 显式定位命令给出完整资源身份 | 在捕获档案的现有浏览会话内沿目标路径每层最多追加两页。成功后定位并在必要时清词；失败保留选择、检索词和搜索模式。达到上限、完整路径找不到资源与读取未完成分别提示。后续定位、主动选择或更改搜索使旧定位失效。 | `src/tree.rs::TreePanel::reveal_target` |
| load | 当前档案和浏览会话收到结构变更范围 | 只重读命中的已展开分类或对象子层。未加载层等待首次展开，过期响应由原加载代次丢弃。 | `src/tree.rs::TreePanel::refresh_object_scope` |
| load | 在对象树上放下本地文件 | 与文件管理器打开共用单文件 schema 校验及预填流程。用实际文件身份查重，可定位硬链接、普通相对路径或 SQLite URI（含 mode=rwc 和 unix-none）的已有档案。SQLite 确认为内存库的 URI 档案不参与磁盘查重；无法验证磁盘身份时提示并停止新建。 | `src/ui/sqlite_file_open.rs::install_drop` |

### `object_tree.tree.row` 行模板（箭头 · 图标 · 名称 · 状态）

kind `row` · status `active` · parent `object_tree.tree`

- 样式：槽位 `sidebar`；尺寸 `navigation_row_height`、`gap_xs`、`radius_sm`、`navigation_indent`、`gap_sm`、`icon_box`；颜色 `sqarvo_brand_soft`、`sqarvo_brand_mid`、`sqarvo_brand_on_mid`、`sqarvo_brand_on_soft`；状态 hover=`sqarvo_brand_soft`、selected=`sqarvo_brand_mid`
- 无障碍：可访问名「对象树行」
- 同步：Linux done（tests/ui/linux/test_04_tree.py::test_navigation_pointer_and_filter：数据库和分类与连接选择事件各自分派；tests/ui/linux/test_10_layout.py::test_layout_preference_survives_first_connection、test_bottom_state_follows_active_workspace：真实单击后 Enter 激活连接及表；tests/ui/linux/test_05_disconnect.py::test_menu_driven_active_disconnect：连接状态可访问描述。）
- 实现备注：名称单行尾截断，完整名称和连接状态保留在 Tooltip 与可访问属性。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 主动单击资源正文 | 选择资源并将键盘焦点交给该行。库、Schema 与分类同时主动浏览；连接和对象保留当前工作区，后续 Enter 激活所选资源。 | `src/tree.rs::TreePanel::install_handlers` |

### `object_tree.tree.row.expander` 行首箭头

kind `control` · status `active` · parent `object_tree.tree.row`

- 样式：尺寸 `tree_arrow_box`、`navigation_arrow_icon`
- 无障碍：可访问名「展开或折叠」；Tab 不可聚焦（不占 Tab 位）
- 同步：Linux done（test_04_tree.py::test_tree_navigation 验证三档密度下顶层无独立箭头操作、库箭头不浏览 Objects；test_navigation_pointer_and_filter 验证子层箭头及筛选。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 数据库或更深层级的行可展开 | 仅控制该行的展开与收起，保留逻辑选择和当前工作区。二级及以下叶子沿用同层图标与文字基线。顶层连接不提供箭头或预留槽位。 | `src/tree.rs::TreePanel::toggle_branch` |

### `object_tree.tree.row.conn` 连接行

kind `row` · status `active` · parent `object_tree.tree.row`

- 样式：尺寸 `status_dot_diameter`、`icon_box`、`gap_xs`、`gap_sm`；颜色 `sqarvo_status_fg`
- 无障碍：可访问名「（行内容：连接显示名；可访问描述：连接状态、已连接时的展开或折叠状态）」
- 图标：`tree.connection`、`tree.connection.local`、`tree.connection.generic`
- 同步：Linux done（test_04_tree.py::test_tree_navigation 验证三档密度的离线单击、双击指定档案、缓存开合、方向键、Enter、全部折叠及实时可访问描述。隔离 test_05_disconnect.py::test_menu_driven_active_disconnect 验证主动断开及复连。隔离 test_03_sql.py::test_connection_edit_retries_unknown_browse_release 读取「断开未确认」并核对原浏览会话身份。）
- 实现备注：连接行省略整个箭头槽，图标和名称与导航搜索框共用基线。状态圆点只反映浏览会话状态。驱动使用系统符号图标，未知驱动使用通用图标。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 连接行 | 仅选择连接并更新原有预览。 | `src/tree.rs::TreePanel::install_handlers` |
| double_click | 连接行 | 已连接时切换展开或折叠。未连接时建立指定档案的浏览会话，连接成功后展开。缺凭据走原对话框。断开结果未确认时显示「断开未确认」并保留原浏览会话身份。 | `src/tree.rs::TreePanel::activate_row` |
| key ← / → / Enter | 连接行获得键盘焦点 | 已连接时左键折叠、右键展开，方向键不建立连接。Enter 执行连接行的标准激活动作。 | `src/tree.rs::TreePanel::install_handlers、TreePanel::activate_row` |
| load | 首次展开已连接的档案 | 读该连接的目录页，后续分页由用户显式触发。 | `src/tree.rs::TreePanel::level_for` |

### `object_tree.tree.row.catalog` 库 / Schema 行

kind `row` · status `active` · parent `object_tree.tree.row`

- 无障碍：可访问名「（行内容：库或 Schema 名）」
- 图标：`object.catalog`、`object.schema`
- 同步：Linux done（tests/ui/linux/test_04_tree.py::test_navigation_pointer_and_filter：库单击与 Enter 浏览固定页；tests/ui/linux/test_04_tree.py::test_tree_navigation：独立展开；objects_target_follows_the_selected_node_kind 单测核对 Schema 作用域。 临时组合的 PostgreSQL 16.16 与 18.7 隔离 test_peer_schema_ddl_refreshes_the_loaded_tree 核对第二库新增和删除 Schema 即时反映、主库仍可浏览、原会话复用。 PostgreSQL 16.16 与 18.7 隔离 GTK 实测按需建立 Database 会话、拒绝切换不回落及原生 Schema DDL 后的同会话重读。SQL Server 2022/2025 实测展开 Database 和 Schema。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 主动单击正文 | 选择完整库或 Schema 范围。PostgreSQL 和 SQL Server 的 Database 行选择数据库。Schema 行按实际浏览会话和完整库及 Schema 名列出固定 Objects 的表。其他驱动按各自层级浏览固定 Objects。 | `src/ui.rs::objects_target` |
| double_click | 主动双击正文 | 第一击选择行并在适用时浏览 Objects，第二击展开或收起。 | `src/tree.rs::TreePanel::activate_row` |
| load | 展开库或 Schema | 无 Schema 层的库与 Schema 节点创建支持的分组。PostgreSQL 展开 Database 才按需建立该库的浏览会话并分页读取 Schema。SQL Server Database 在同一浏览会话内分页读取各库的 Schema。连接、读取失败或达到额外浏览会话上限时显示可重试的错误。已确认的 PostgreSQL 库级 DDL 作废该库已加载的旧 Schema 页，并从同一物理会话重读。 | `src/tree.rs::TreePanel::child_source` |

### `object_tree.tree.row.group` 资源分类行

kind `row` · status `active` · parent `object_tree.tree.row`

- 无障碍：可访问名「（行内容：分组名）」
- 图标：`tree.group.tables`、`tree.group.views`、`object.function`、`object.trigger`
- 同步：Linux done（test_39_object_categories.py 与 s25_mariadb_objects_probe.py 验证两种驱动的分类能力、真实分类及数据库权限范围。 PostgreSQL 16.16 与 18.7 的组合探针核对实际 Tables、Views 和完整 Schema。SQL Server 2022/2025 核对原生分类及大小写变体 DDL 后的原引用重读。）
- 实现备注：按 Tables、Views、Functions、Procedures、Triggers 顺序列出当前连接支持的分类。SQLite 包含触发器，MariaDB 包含函数、过程和触发器。PostgreSQL 在 Schema 下提供 Tables 和 Views，元数据请求保留 Database、Schema 和会话。SQL Server 在 Schema 下按描述符显示 Tables、Views、Functions 和 Procedures。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 主动单击分类正文 | 选择该分类并按精确范围浏览固定 Objects。 | `src/tree.rs::TreePanel::update_navigation` |
| double_click | 主动双击分类正文 | 一次浏览，同一手势的第二击无额外请求。 | `src/tree.rs::TreePanel::activate_row` |
| load | 通过独立箭头展开分类 | 逐组使用已有 ListNodes 请求和分页，并校验分组、完整对象范围及会话；空列表保留分组，权限或读取失败保留重试入口。SQL Server 的 SQL 结构提示可让同一浏览会话中大小写变体的已有 Database 和 Schema 范围失效，重读始终使用各行原有的对象引用。 | `src/tree.rs::TreePanel::finish_page` |

### `object_tree.tree.row.object` 资源对象行

kind `row` · status `active` · parent `object_tree.tree.row`

- 无障碍：可访问名「（行内容：对象名；可访问描述：种类）」
- 图标：`object.table`、`object.view`、`object.function`、`object.trigger`
- 同步：Linux done（s25_mariadb_objects_probe.py 验证同名函数、过程、触发器归属及实际 DDL，test_16_workspace_context.py 验证同名表的工作区归属。 SQL Server 2022/2025 隔离 GTK 打开两个 Database 和三个 Schema 的同名表，并核对各自真实内容。）
- 实现备注：表、视图、函数、过程和触发器在导航分类中均为叶节点。表信息在 Inspector 中显示字段、索引和触发器，数据网格列菜单提供字段详情。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 具体对象 | 更新选择和原有 Inspector 预览，保留当前工作区与 Objects 范围。 | `src/tree.rs::TreePanel::update_navigation` |
| double_click | 可打开的对象 | 按完整资源身份打开或复用数据工作区。SQL Server 同名对象按档案、Database、Schema 和类型区分。 | `src/tree.rs::TreePanel::activate_row` |

### `object_tree.tree.row.field` 列 / 索引 / 触发器行

kind `row` · status `removed` · parent `object_tree.tree.row` · → `inspector.object.info`

- 无障碍：可访问名「（行内容：列 / 索引 / 触发器名）」
- 图标：`object.column`、`object.index`、`object.trigger`、`object.type`
- 同步：Linux removed
- 实现备注：叶子对象：没有子层、没有菜单、不发请求。

### `object_tree.tree.row.placeholder` 辅助行（读取中 / 加载更多 / 重试 / 空说明）

kind `row` · status `active` · parent `object_tree.tree.row`

- 样式：尺寸 `navigation_row_height`、`font_status`
- 无障碍：可访问名「（行内容：加载状态或可用操作）」
- 图标：`tree.note.loading`、`tree.note.warning`、`tree.note.info`
- 同步：Linux done（tests/ui/linux/test_04_tree.py::test_filter_can_page_without_matches 核对无匹配时手动分页。test_local_refresh_error_can_retry_while_filtered 与 page_failure_keeps_loaded_rows_and_only_unsupported_hides_a_group 核对读取失败后的重试。PostgreSQL 16.16 与 18.7 的联合隔离用例 d03_postgresql_routing_probe.py 验证失效后移除旧 Schema、回执丢失后的原连接释放与重试，以及伴生进程退出后回收额度。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 当前层有加载更多或重试 | 显式读取相应页。辅助动作保留原逻辑选择。普通刷新失败保留已读取数据。PostgreSQL 浏览会话失效时移除旧 Schema；重试在原伴生进程核对并释放该次请求的会话，再建立目标库会话。原进程退出得到确认后回收其浏览额度。 | `src/tree.rs::TreePanel::activate_row` |
| load | 读取中、空数据、读取失败或权限不足 | 按真实结果显示不同状态。只有分页和重试行可以主动激活。 | `src/tree.rs::TreePanel::finish_page` |
| right_click | 辅助行 | 保持当前逻辑选择和工作区。 | `src/tree.rs::TreePanel::install_handlers` |

### `object_tree.search` 对象树搜索区

kind `container` · status `active` · parent `object_tree`

- 样式：槽位 `sidebar`；尺寸 `sidebar_width`、`objects_filter_height`、`gap_sm`；颜色 `window_bg_color`
- 同步：Linux done（test_04_tree.py::test_navigation_pointer_and_filter：在导航容器找到搜索与状态，远程操作从更多菜单访问。）
- 实现备注：导航标题下保留固定搜索框，搜索区下沿以 gap_sm 与资源列表留出间距。搜索反馈按需显示；远程操作位于标题的更多菜单。

### `object_tree.search.box` 搜索输入框

kind `control` · status `active` · parent `object_tree.search`

- 样式：槽位 `sidebar`；尺寸 `font_ui`、`objects_filter_height`、`radius_sm`、`gap_xs`、`gap_sm`、`icon_box`；颜色 `window_bg_color`、`sqarvo_navigation_fill`
- 无障碍：可访问名「搜索资源…」；Tab 焦点在 SQL 编辑器及查找面板之外时，Ctrl+F 显示导航并聚焦；Esc 清词
- 原生控件：gtk:GtkSearchEntry
- 同步：Linux done（test_04_tree.py::test_navigation_pointer_and_filter 与 test_10_layout.py::test_focus_and_navigation：Ctrl+F 聚焦，Enter 保持本地，输入、改词和清词业务计数不变。 S21-R1 test_30_editor_panel.py::test_control_f_routes_by_focus_and_reuses_local_panel 核对编辑器、面板及其他焦点地址，test_10_layout.py 保留其他区域的导航搜索。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| key 输入 / Esc | 输入、修改或清除关键词 | 按名称或别名匹配已加载资源，大小写不敏感。保留祖先与匹配父节点的已加载子树、可用分页和重试。输入和清词零数据库请求；退出恢复普通树展开与当前逻辑选择。 | `src/tree.rs::TreePanel::refresh_local_filter` |
| key Enter | 搜索框有焦点 | Enter 保留当前搜索模式。通过导航标题的更多菜单显式发起远程搜索。 | `src/tree.rs::TreePanel::install_handlers` |
| key Ctrl+F | 工作区存在，焦点在 SQL 编辑器及其面板之外 | 请求显示导航并聚焦输入框。 | `src/ui.rs` |

### `object_tree.search.status` 搜索状态行

kind `control` · status `active` · parent `object_tree.search`

- 样式：槽位 `sidebar`；尺寸 `font_status`
- 无障碍：可访问名「搜索状态」
- 同步：Linux done（tests/ui/linux/test_04_tree.py::test_navigation_pointer_and_filter：本地无匹配及远程第一页范围；tests/ui/linux/test_04_tree.py::test_filter_can_page_without_matches：无匹配可继续分页。）
- 实现备注：可见文本单行省略，完整提示保留在 Tooltip。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 存在筛选关键词或远程结果 | 本地提示仅筛选已加载资源或没有匹配。远程显示加载、结果、空、权限或失败及既有取数限制。 | `src/tree.rs::TreePanel::set_remote_status` |

### `object_tree.search.results` 远程搜索结果列表

kind `container` · status `active` · parent `object_tree.search`

- 样式：槽位 `sidebar`；颜色 `window_bg_color`
- 无障碍：可访问名「远程搜索结果」
- 原生控件：gtk:GtkListView
- 同步：Linux done（tests/ui/linux/test_04_tree.py::test_navigation_pointer_and_filter：具名远程结果列表、库行定位成功后清词；隔离 GTK late_remote_responses_leave_new_local_projection_untouched、retired_session_pages_cannot_publish_results_or_replace_new_cache；单测 remote_search_keeps_same_named_resources_in_distinct_scopes。）
- 实现备注：按远程代次、每条请求的档案会话及发布时整轮会话快照校验结果。按完整对象引用合并重复结果，保留不同范围的同名资源；列表虚拟化，按捕获身份打开或定位。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 表或视图结果 | 打开数据工作区，保留结果和关键词。 | `src/tree.rs::TreePanel::install_handlers` |
| click | 库或 Schema 结果 | 使用捕获资源身份定位；成功后更新逻辑选择和必要的搜索状态。 | `src/tree.rs::TreePanel::reveal_target` |
| click | 连接结果 | 明确激活该连接。 | `src/tree.rs::TreePanel::install_handlers` |
| click | 结果分支箭头 | 只控制当前远程结果分支。 | `src/tree.rs::TreePanel::install_remote_factory` |

### `object_tree.ctx_menu` 右键菜单

kind `container` · status `active` · parent `object_tree`

- 样式：槽位 `overlay`
- 原生控件：gtk:GtkPopoverMenu
- 同步：Linux done（test_39_object_commands.py 验证树与 Objects 使用同源菜单及真实剪贴板，test_16_workspace_context.py 验证捕获旧菜单后按完整对象身份执行或拒绝。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| right_click | 资源行有可用动作 | 先更新逻辑选择，再用捕获的档案、会话及完整资源路径显示相应菜单，不切换固定 Objects。对象行使用与 Objects 相同的命令及能力判断；执行与异步回执均重新校验目标。 | `src/tree.rs::TreePanel::show_context_menu` |

### `object_tree.ctx_menu.connect_saved` 「连接（使用已保存的凭据）」

kind `item` · status `active` · parent `object_tree.ctx_menu`

- 样式：尺寸 `font_ui`
- 无障碍：可访问名「连接（使用已保存的凭据）」
- 同步：Linux done（隔离 X11 test_15_refresh_regressions.py::test_query_catalog_tracks_rebind_and_disconnect[Peer] 和 test_05_disconnect.py::test_disconnect_in_flight_disables_saved_connection 分别验证连接中和断开中的原生菜单描述。真实点击禁用项后，核对 Connect RPC 派发数不增加。）
- 实现备注：只读 credential_ref，不读也不写明文密码。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 连接未连接 / 失败 | 与左键双击共用 connect_saved；以档案的凭据引用建立浏览会话，缺少必要凭据时打开预填的编辑对话框，其他失败显示可读原因 | `src/tree.rs::TreePanel::menu_action、src/ui.rs::connect_saved、src/browse.rs::saved_click_action` |
| load | 连接中或断开中 | 保留原生菜单项并禁用动作。显示文案在动作名后附「连接中…」或「断开中…」，原生菜单的可访问描述提供同一文案 | `src/tree.rs::TreePanel::show_context_menu、src/context_menu.rs::ContextMenu::popup` |

### `object_tree.ctx_menu.disconnect` 「断开连接」

kind `item` · status `active` · parent `object_tree.ctx_menu`

- 样式：尺寸 `font_ui`
- 无障碍：可访问名「断开连接」
- 同步：Linux done（隔离 test_05_disconnect.py::test_menu_driven_active_disconnect 验证右击确认及双击复连。隔离 test_05_disconnect.py::test_menu_disconnect_retries_original_browse_session_without_closing_tabs 核对取消零请求、重试同一会话、保留草稿及原查询会话可执行。历史隔离 test_41_design_workspace_lease.py 验证断开冻结结构草稿。 V02 隔离 test_49_table_reconnect.py 与 v02_mariadb_reconnect_probe.py 核对真实右键断开和复连后在原表标签读写。）
- 实现备注：关闭该连接的浏览会话（树 / 搜索 / DDL）。设计工作区释放依赖此浏览身份的结构会话，并保留冻结草稿。用户确认断开后，表标签释放各自的会话并保留已加载数据和草稿。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 该连接已连接或浏览会话断开未确认 | 先用「断开连接？」说明影响范围，默认取消。确认时复核原浏览会话。断开结果未确认时保留原会话身份并显示原因，仍可用此菜单项重新确认并重试。重试针对原浏览会话。再次连接同一档案后可恢复已有表标签。 | `src/ui.rs::confirm_disconnect、src/browse.rs::ConnectionRegistry::dispatch、src/tabs/reconnect.rs` |

### `object_tree.ctx_menu.refresh_connection` 「刷新连接」

kind `item` · status `active` · parent `object_tree.ctx_menu`

- 样式：尺寸 `font_ui`
- 无障碍：可访问名「刷新连接」
- 同步：Linux done（隔离 X11 test_04_tree.py::test_connection_and_catalog_refresh_read_external_changes 从对象树触发「刷新连接」，核对已展开的表列表出现独立 SQLite 连接创建的新表。现有 test_local_refresh_error_can_retry_while_filtered 覆盖共享的保留旧数据和重试路径。）
- 实现备注：重读已经加载的层，失败时保留有效旧数据并提供重试。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 该连接已连接 | 重读这条连接已经建立的层；一层都没有时侧栏底部提示行写「这条连接还没有展开过：展开时会重新读取」 | `src/tree.rs::TreePanel::reload_connection、src/tree.rs::TreePanel::reload_level` |

### `object_tree.ctx_menu.refresh_catalog` 「刷新库」

kind `item` · status `active` · parent `object_tree.ctx_menu`

- 样式：尺寸 `font_ui`
- 无障碍：可访问名「刷新库」
- 同步：Linux done（隔离 X11 test_04_tree.py::test_connection_and_catalog_refresh_read_external_changes 核对无已加载子层时的提示，以及从对象树触发「刷新库」后出现新表且旧表仍可见。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 库 / schema 节点 | 重读该库或 Schema 已加载的资源层。没有已加载层时给出提示；失败时保留有效旧数据。 | `src/tree.rs::TreePanel::reload_container、src/tree.rs::TreePanel::reload_level` |

### `object_tree.ctx_menu.refresh_group` 「刷新这一组」

kind `item` · status `active` · parent `object_tree.ctx_menu`

- 样式：尺寸 `font_ui`
- 无障碍：可访问名「刷新这一组」
- 同步：Linux done（tests/ui/linux/test_04_tree.py::test_local_refresh_error_can_retry_while_filtered：隔离 X11 真实分类菜单，SQLite 锁失败后保留已加载结果，解锁后手动重试。）
- 实现备注：读取失败保留旧数据，从相应错误行可重试。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 分组节点 | 已展开（层已建立）→ 重读该组第一页；未展开过 → 不发请求，提示行写「这个分组还没展开：展开时会重新读取」（4 秒后自行收起）并记日志 | `src/tree.rs:3422、src/tree.rs:1949` |

### `object_tree.ctx_menu.edit_connection` 「编辑连接…」

kind `item` · status `active` · parent `object_tree.ctx_menu`

- 样式：尺寸 `font_ui`
- 无障碍：可访问名「编辑连接…」
- 同步：Linux done（隔离 test_16_workspace_context.py::test_navigation_target_and_clear_selection 验证原档案目标。隔离 test_03_sql.py::test_review_combined_close_keeps_sql_and_result_edits 核对释放顺序。test_connection_edit_waits_for_detached_tab_release 核对已摘页释放。test_connection_edit_retries_unknown_browse_release 核对原浏览会话重试。）
- 实现备注：密码永不回显：已有 credential_ref 时密码行留空、复用引用；不会自动连接。按 saved_key 重建对话框：对已关闭的 AdwDialog 调 present() 是空操作，复用旧实例会让这个条目「点了没反应」（#175）。档案不存在或其驱动不可用时提示目标失效，编辑对话框只接收原档案。编辑期间不留旧会话：配置改动只在下次连接时生效，留着旧标签会让人误以为已经生效。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 连接存在于配置里 | 已连接时先确认关闭影响。确认释放该连接的标签会话与浏览会话后才打开预填的编辑器。未连接且相关释放已结算时直接打开。仍在等待或无法确认标签会话释放时提示原因。浏览断开未确认时可重新确认并重试原会话。 | `src/ui.rs::confirm_edit_saved、src/ui.rs::edit_after_tabs_closed` |

### `object_tree.ctx_menu.edit_connection.confirm` 编辑连接前的关闭确认框

kind `container` · status `active` · parent `object_tree.ctx_menu.edit_connection`

- 样式：槽位 `overlay`
- 无障碍：可访问名「编辑连接？」
- 原生控件：gtk:AdwAlertDialog
- 同步：Linux done（隔离 test_03_sql.py::test_connection_edit_rechecks_rebind_started_after_approval 核对等待前一标签释放期间，新换绑使旧批准失效，保留 SQL 并在新连接执行。test_connection_edit_rechecks_same_prompt_after_earlier_release 核对相同提示下保留 SQL 新草稿。历史隔离 test_48_dispatch_settlement.py 核对同一脏行的新值、事务和草稿。）
- 实现备注：使用 tabs.close_dialog 的关闭守卫，覆盖已绑定或正在绑定该连接的标签，逐个列出 SQL 文本、查询结果更改、表数据更改与未确认输入、结构草稿、活动事务、在途查询及未确认结果。存在挡住普通关标签的写入或结构操作时显示原因。取消、Esc、关闭确认框均保留连接、标签和本地编辑。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 连接已连接或浏览会话断开未确认，且没有待结算的标签会话释放 | 「关闭并编辑」复核原浏览会话、目标标签、标签连接绑定版本、关闭影响和草稿版本。经普通标签关闭路径依次放弃并确认释放，随后断开浏览会话。即使确认文案相同，草稿变化或发起新的换绑也会使批准失效。浏览断开未确认时保留原会话，重新确认后重试。 | `src/ui.rs::confirm_edit_saved、src/tabs/close_order.rs::TabSet::close_tabs_for_connection` |

### `object_tree.ctx_menu.delete_connection` 「删除连接」

kind `item` · status `active` · parent `object_tree.ctx_menu`

- 样式：尺寸 `font_ui`
- 无障碍：可访问名「删除连接」
- 同步：Linux done（tests/integration/gtk_mcp_access.py 验证 GTK 删除档案后同一 MCP 子进程拒绝查询并释放 SQLite 文件描述符。）
- 实现备注：档案删除失败提示「删除连接失败」；系统凭据引用可以被其他档案共用，删除档案时保留凭据。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 连接存在于配置里 | 二次确认「删除连接？」后按 UUID 与 revision 删除共享档案，移除树节点并清理该连接的浏览会话。保留凭据。 | `src/ui.rs:1796、src/ui.rs:701` |

### `object_tree.ctx_menu.open` 「打开」

kind `item` · status `active` · parent `object_tree.ctx_menu`

- 样式：尺寸 `font_ui`
- 无障碍：可访问名「打开」
- 同步：Linux done（test_39_object_commands.py 与 test_16_workspace_context.py 验证同一对象重复打开复用、跨档案同名和旧对象拒绝。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 表 / 视图节点 | 树、Objects、双击和回车经共享命令打开或复用完整对象身份对应的数据标签。 | `src/object_commands.rs::Commands::execute` |

### `object_tree.ctx_menu.dump_table` 「转储表…」

kind `item` · status `active` · parent `object_tree.ctx_menu`

- 样式：尺寸 `font_ui`
- 无障碍：可访问名「转储表…」
- 同步：Linux done（tests/ui/linux/test_47_whole_table_export.py：树中 SQLite 转储回放、无主键、截断和二进制拒绝。q1_mariadb_export_probe.py：树中 MariaDB 转储在独立库回放、无主键拒绝和第二页取消清理。 MariaDB 隔离用例 tree-cancel_in_flight：取消锁住的导出，重连后从树重试，独立脚本回读。 隔离 d04_sqlserver_probe.py 在 SQL Server 2022 与 2025 验证 SQL Server 表菜单隐藏整表转储。）
- 实现备注：在支持已验证快照的驱动上仅为表节点提供。SQL Server 当前没有该入口。建表语句、列名和行来自浏览会话上同一个已提交快照。确认框说明在线导出的适用范围。无稳定主键、无法验证快照、遇到截断值或二进制值时明确失败。取消或失败不留半截文件；SQL 引号按该连接驱动（MariaDB 反引号 / SQLite 双引号）。取消时等待快照释放确认。若原浏览会话已关闭，清除该连接的浏览绑定，重新连接后可再次转储。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 表节点且该连接有支持整表快照的浏览会话 | 选文件（默认 <表名>.sql，过滤 *.sql）→ 确认「转储表 <表名>？」→ 进度与取消，完成后原子发布；无需打开数据标签 | `src/tree.rs::MenuItem::DumpTable、src/export_ui.rs::begin_object_dump` |

### `object_tree.hint` 侧栏底部临时提示行

kind `control` · status `active` · parent `object_tree`

- 样式：槽位 `sidebar`；尺寸 `font_status`、`gap_xs`
- 无障碍：可访问名「侧栏提示」
- 同步：Linux done（tests/ui/linux/test_16_workspace_context.py::test_navigation_target_and_clear_selection：AT-SPI 读到选择库及明确目标不可用提示；隔离 GTK reveal_failure_preserves_search_and_newer_explicit_selection、reveal_distinguishes_page_limit_complete_absence_and_incomplete_data。）
- 实现备注：用于刷新、命令目标与定位的临时反馈；4 秒后自行收起。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 刷新被跳过 | 写一行说明（例如「这个分组还没展开：展开时会重新读取」），4 秒后自行收起 | `src/tree.rs:1949` |
| load | 工作区命令缺少必要的目标，或明确目标已不可用 | 提示选择所需资源，或重新选择、清除已失效的选择 | `src/tree.rs::TreePanel::show_hint、src/ui.rs::show_objects_for_kind、src/tabs.rs::TabSet::new_query_tab` |
| load | 有限定位未找到目标 | 区分分页上限、目标路径已读完但无资源、目标列表未读完或不可用；达到分页上限时提示可手动加载更多。 | `src/tree.rs::TreePanel::reveal_object` |

### `object_tree.header` 连接标题

kind `container` · status `active` · parent `object_tree`

- 样式：槽位 `sidebar`；尺寸 `navigation_header_height`；颜色 `window_bg_color`
- 无障碍：可访问名「连接」
- 同步：Linux done（tests/ui/linux/test_04_tree.py::test_navigation_pointer_and_filter：顶部搜索、全部折叠、更多菜单位于导航语义容器。）

### `object_tree.header.collapse_all` 全部折叠

kind `control` · status `active` · parent `object_tree.header`

- 样式：槽位 `sidebar`；尺寸 `navigation_header_button`
- 无障碍：可访问名「全部折叠」
- 图标：`tree.collapse_all`
- 同步：Linux done（tests/ui/linux/test_04_tree.py::test_navigation_pointer_and_filter：搜索内全部折叠、改词保持折叠，清词恢复普通树。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 导航可用 | 收起当前视图的资源分支，保留逻辑选择与普通树在搜索前的展开状态。 | `src/tree.rs::TreePanel::collapse_all` |

### `object_tree.header.more` 导航更多菜单

kind `control` · status `active` · parent `object_tree.header`

- 样式：槽位 `sidebar`；尺寸 `navigation_header_button`
- 无障碍：可访问名「更多」
- 图标：`tree.more`
- 同步：Linux done（test_04_tree.py::test_navigation_pointer_and_filter：从具名更多菜单显式搜索、返回本地和用键盘清除选择。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 导航可用 | 打开包含清除选择及远程搜索操作的原生菜单。远程模式期间原位提供返回本地筛选。 | `src/tree.rs::TreePanel::new` |

### `object_tree.header.more.clear_selection` 清除选择

kind `item` · status `active` · parent `object_tree.header.more`

- 样式：槽位 `sidebar`
- 无障碍：可访问名「清除选择」
- 同步：Linux done（tests/ui/linux/test_04_tree.py::test_navigation_pointer_and_filter：从具名原生更多菜单清除隐藏逻辑选择。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 更多菜单打开 | 通过全局清除选择命令清空逻辑选择。固定 Objects 范围保持。 | `src/tree.rs::TreePanel::clear_selection` |

### `object_tree.search.remote` 搜索已连接的数据库

kind `item` · status `active` · parent `object_tree.search`

- 样式：槽位 `sidebar`
- 无障碍：可访问名「搜索已连接的数据库 / 返回本地筛选」；Tab 从 Connections 的更多菜单进入
- 同步：Linux done（test_04_tree.py::test_navigation_pointer_and_filter：空关键词禁用，显式菜单操作才派发 MetadataHub 请求，返回本地保留关键词。隔离 GTK 的 late_remote_responses_leave_new_local_projection_untouched 验证迟到回包。PostgreSQL 16.16 与 18.7 临时集成的隔离用例 d03_postgresql_routing_probe.py 读取完整 Database/Schema 命中，关闭一个会话后保留其他 Database 的命中。 PostgreSQL 16.16、18.7 和 SQL Server 2022、2025 的联合隔离探针核对实际跨库和跨 Schema 同名搜索结果。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 更多菜单打开且有非空白关键词；空白时禁用并提示输入关键词 | 本地模式下执行显式远程搜索。Tooltip 与状态说明仅取首页。PostgreSQL 在已打开的 Database 内按 Schema 搜索表和视图，SQL Server 在浏览会话中按各 Database 的 Schema 搜索当前描述符允许的分类。两者每库最多搜索前 16 个 Schema，返回完整 Database 与 Schema 路径。远程模式下返回本地并保留关键词。返回本地、改词或清词会使旧请求失效。参与搜索的 PostgreSQL 浏览会话失效时移除该库旧结果。读取仍在进行时作废该轮请求并返回本地筛选。 | `src/tree.rs::TreePanel::search_now` |

### `object_tree.ctx_menu.commands` 公共对象命令

kind `item` · status `active` · parent `object_tree.ctx_menu`

- 样式：槽位 `overlay`；尺寸 `font_ui`
- 无障碍：可访问名「设计表 / 新建表 / 设计视图 / 新建视图 / 查看 DDL / 复制名称 / 复制限定名称 / 复制 DDL / 重命名表 / 清空表 / 截断表 / 删除表 / 删除视图 / 刷新」
- 同步：Linux done（维护者批准 v0.2.3.5 延期 PostgreSQL 受管表和视图操作及专属回执恢复。普通 SQL 和只读结构查看保留。）
- 实现备注：按稳定的档案、会话、库、Schema、种类和原始对象名派发。DDL 命令随能力开放，实际读取由数据库权限控制。批量复制仅使用 Objects 当前可见的已选行。限定名称按连接方言引用标识符。异步复制时验证捕获目标和最新复制动作，剪贴板超限时保留原值。设计表与新建表进入独立的本地设计工作区。只有声明表设计能力的表或 Tables 分组提供相应操作。普通视图以独立标签读取或设计。新建和删除入口按驱动及连接能力开放，删除仍由作用域快照复核。重命名通过小型桌面模态输入目标名称。表与视图批量删除分别限于当前可见、同一命名空间且明确选中的同种对象，缺少驱动安全能力时隐藏。各动作使用只读计划核对服务端确切目标，默认取消。MySQL 系统库保留实际浏览与元数据读取入口，省略托管结构、清空与截断命令。MySQL 用户库省略驱动未提供安全依赖覆盖的表改名、删表，以及未声明能力的删视图。PostgreSQL 在 v0.2.3.5 提供真实名称及重建定义的查看与复制，隐藏受管结构变更入口。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 对象身份仍有效；查看 DDL 或复制 DDL 需要单一对象及读取能力 | 复制真实名称或 DDL，打开只读 DDL 对话框，或刷新该范围的 Objects、已展开树分类和相关 Inspector。实际权限拒绝保留原有剪贴板。表设计命令打开或复用独立设计标签。PostgreSQL 按浏览会话的 Database 和完整 Schema 查看对象定义。表改名与删除先展示完整计划，再校验草稿、结构身份、事务和游标。明确确认后派发。成功、部分生效及未知按实际结算范围刷新。失败或无法继续时显示原因。 | `src/object_commands.rs::Commands::execute` |
| click | 单选表且驱动声明能力。SQLite 仅清空；MariaDB 支持清空和截断。只读连接显示禁用原因。 | 一次确认显示连接、完整限定表名、DELETE 触发器、外键、自增值和隐式提交语义。取消不写入。根据服务端验证的物理域保护相关连接的活动事务、游标与草稿。断线草稿按最后可验证的表和物理域判断。异域可继续。同域无关表仅在断线标签只剩本地草稿、游标已关闭且写入与事务状态均已确认时放行。派发前在原生锁内复核同域无关表。可能受影响或无法验证时保留草稿并阻止操作。执行进度窗口为非模态。操作结果使用随内容调整的原生提示框。受影响数据库域的旧编辑证明在派发和结算期间锁定。锁内复核明确拒绝且未派发时保留原证明。确认成功后刷新相关数据页，旧可编辑查询结果变为只读。未确认终态时提示核对数据库和重新打开工作区。 | `src/tabs/table_actions.rs::TabSet::confirm_table_action` |

### `object_tree.ctx_menu.commands.ddl` 对象 DDL 对话框

kind `container` · status `active` · parent `object_tree.ctx_menu.commands`

- 样式：槽位 `dialogs`；尺寸 `workspace_target_width`、`workspace_target_height`、`font_data_cell`、`font_weight_ui`、`gap_md`
- 无障碍：可访问名「查看 DDL」
- 原生控件：gtk:AdwDialog / GtkSourceView（公共只读 SqlEditor）
- 同步：Linux done（test_39_object_commands.py 验证 SQLite DDL 原文，s25_mariadb_objects_probe.py 验证 MariaDB 受限账号查看 DDL 的真实拒绝。 S30 test_39_object_commands.py 使用对象菜单实际读取 SQLite 原文并验证复制；test_45_view_design.py 核对原生只读 SQL 编辑器。 PostgreSQL 隔离 d03_postgresql_routing_probe.py 验证物化视图的查看 DDL 入口可用。 test_tree_and_objects_share_read_commands 核对右键查看表列缩进。test_mariadb_catalog_stored_object_commands 比对弹窗和 Inspector 的分行正文。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 从树或 Objects 明确请求查看单个对象的 DDL。支持的种类包括 PostgreSQL 物化视图。 | 使用与 Inspector 相同字号的只读等宽 SQL 编辑器，按同一规则换行和缩进定义。支持选择、复制和查找。加载、无内容及读取失败保留真实状态，过期回执不展示。 | `src/object_commands.rs::Commands::view_ddl` |

### `object_tree.ctx_menu.commands.recovery` 结构操作恢复

kind `container` · status `removed` · parent `object_tree.ctx_menu.commands` · → `table_design.save`

- 同步：Linux removed（test_44_schema_object_commands.py 验证更多菜单已移除独立入口。）

### `object_tree.ctx_menu.run_sql_file` 库菜单 → 运行 SQL 文件…

kind `item` · status `active` · parent `object_tree.ctx_menu`

- 无障碍：可访问名「运行 SQL 文件…」；Tab 在菜单内用方向键选择，Enter 打开
- 原生控件：gtk:GtkPopoverMenu
- 同步：Linux done（用例 tests/ui/linux/test_49_sql_files.py 与 v04_mariadb_sql_files_probe.py 覆盖库菜单。临时组合的 PostgreSQL 16.16 与 18.7 隔离 d03_postgresql_routing_probe.py 核对跨库菜单、当前 Database 与脚本完成状态。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 右键菜单捕获了可用库或 schema | 以右键库或 Schema 行作为目标打开 SQL 文件选择器。PostgreSQL 的 Schema 行使用其所属 Database，读取成功后走 shell.menu.run_sql_file.confirm。 | `src/tree.rs::TreePanel::menu_action、src/ui/sql_files.rs::choose` |

## Objects 固定页（`objects_page`）

工作区最左侧的固定页。页首提供对象操作、列显隐和本地检索，底部单行整合计数、状态和分页。主动 Browse 决定连接、库、Schema 与分类；列表使用现有浏览会话并独立持有分页 token。

| 组件 | 名称 | kind | 状态 | Linux |
|---|---|---|---|---|
| `objects_page` | Objects 固定页 | area | active | done |
| `objects_page.tab` | 　固定页页签（pinned，无关闭按钮） | control | active | done |
| `objects_page.toolbar` | 　对象工具栏 | container | active | done |
| `objects_page.toolbar.new_table` | 　　新建表 | control | active | done |
| `objects_page.toolbar.refresh` | 　　刷新对象范围 | control | active | done |
| `objects_page.toolbar.more` | 　　更多对象操作 | control | active | done |
| `objects_page.filter` | 　Objects 检索框 | control | active | done |
| `objects_page.table` | 　三列表格（行号 · 表名 · 类型） | container | active | done |
| `objects_page.table.columns` | 　　列显隐 | control | active | done |
| `objects_page.table.row` | 　　行模板（行号 · 图标 + 名称 · 类型） | row | active | done |
| `objects_page.table.row.menu` | 　　　对象行菜单 | container | active | done |
| `objects_page.table.row.menu.open` | 　　　　打开 | control | active | done |
| `objects_page.table.row.number` | 　　　行号格 | cell | active | done |
| `objects_page.table.row.name` | 　　　表名格（图标 + 名称） | cell | active | done |
| `objects_page.table.row.kind` | 　　　类型格 | cell | active | done |
| `objects_page.status` | 　状态行 | control | active | done |
| `objects_page.more` | 　「加载更多…」与「重试」 | control | active | done |
| `objects_page.empty` | 　空态页 | control | active | done |
| `objects_page.queries` | 　已保存查询 | control | active | done |

### `objects_page` Objects 固定页

kind `area` · status `active`

- 样式：槽位 `workspace.content`；尺寸 `gap_xl`、`gap_md`
- 无障碍：可访问名「Objects」
- 同步：Linux done（test_15_refresh_regressions.py::test_objects_filter_at_each_density_in_narrow_workspace，三档恢复侧栏后缩窗，仍可打开更多菜单、刷新和使用搜索。）
- 实现备注：页首是对象工具栏，列表独立滚动，列表下方单行呈现分页和状态。页面没有自己的数据库会话：列表读这条连接的浏览会话（MetadataHub），与标签会话无关；关掉标签也不会动它。启动态（未连接）用同一个 ObjectsPage 实现，只换空态文案（见 objects_page.empty）。页内距和元素间距分别取 gap_xl 与 gap_md。

### `objects_page.tab` 固定页页签（pinned，无关闭按钮）

kind `control` · status `active` · parent `objects_page`

- 样式：槽位 `workspace.tabstrip`；尺寸 `objects_min_width`、`tab_strip_height`、`tab_height`、`tab_radius`；状态 hover=`window_fg_color`、selected=`window_fg_color`、active=`sqarvo_overlay`
- 无障碍：可访问名「Objects」；Tab 可聚焦；固定在标签条首位
- 图标：`tab.objects`
- 同步：Linux done（test_19_workspace_tabs.py 验证固定 Objects 不可拖拽，支持键盘位次和溢出列表，显式 Browse 参与 MRU。test_15_refresh_regressions.py 验证普通重入保留列表和检索，F5 和已知失效才刷新。test_18_unbound_query.py 覆盖未绑定草稿和会话额度。）
- 实现备注：固定页独立持有已确认的浏览范围和当前请求范围。普通标签激活和树的被动选择不会改动浏览范围。AdwTabPage:pinned = true：固定在最左、紧凑（只显示图标）、没有关闭按钮，界面上不存在可点的 × —— 比「点关闭时拒绝」更贴近固定页语义。页签文本「Objects」，图标 view-grid-symbolic（与主工具条种类入口同一枚）。不占标签名额：8 个上限只数「有会话的标签」，Objects 不在其中，开满 8 个仍能切回本页。握手后的启动态与连接态复用 TabSet 和同一固定页。页签 id 固定 OBJECTS_TAB_ID，由 TabSet::new 在其它标签之前建一次（add_objects_page），工作区里不会出现第二个 Objects 页。重入保留有效列表、检索词与行选择。F5 和已知元数据失效才重读第一页。与当前代次匹配的成功首页响应确认范围。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 工作区建立 / 启动态落地 | 在标签条首位建出本页：标题「Objects」、图标 view-grid-symbolic、pinned（最左、紧凑、无关闭按钮、不占 8 个标签名额）；首屏是空态页，不是空白列表 | `src/tabs.rs::TabSet::add_objects_page` |
| click | 页签可见 | 切回固定页，恢复原浏览范围、已有分页列表和检索词，并登记一次真实激活。范围已待刷新且没有在途请求时重读其第一页。固定页不可关闭或拖动，在标签列表中始终可选。 | `src/tabs.rs::TabSet::enter_objects` |
| key Ctrl+W | 当前页是 Objects | 拒绝关闭（Propagation::Stop）并记一行「Objects 页固定存在，不可关闭」；页面不动、没有确认框 | `src/tabs.rs:2674、src/tabs.rs:2686` |
| click | 中键点页签，或任何程序化 close_page 请求（当前页是 Objects） | 与 Ctrl+W 同一条 on_close_page：拒绝（Propagation::Stop）并记同一句日志；页面不动、不弹确认框——关闭请求的来源不影响结论 | `src/tabs.rs:1393、src/tabs.rs:2684` |

### `objects_page.toolbar` 对象工具栏

kind `container` · status `active` · parent `objects_page`

- 样式：槽位 `workspace.content`；尺寸 `table_top_height`、`table_top_button`、`icon_box`、`table_top_padding`、`query_toolbar_item_gap`、`query_toolbar_icon_text_gap`、`table_tool_button_radius`
- 无障碍：可访问名「对象操作」
- 图标：`objects.create`
- 原生控件：gtk:GtkBox
- 同步：Linux done（test_49_saved_queries.py 验证 Queries 的新建查询和刷新同属对象工具栏，返回 Tables 时移除查询入口。 test_15_refresh_regressions.py 验证工具栏、刷新与列显隐。S27 隔离验证表作用域进入新建。test_44_schema_object_commands.py 验证结构结算和更多菜单。 S30 test_45_view_design.py 在 Views 选中源验证新建视图按钮及独立设计标签。）
- 实现备注：左侧依次为当前分类支持的新建操作、刷新和更多操作。右侧为对象检索，元数据分类另有列显隐。弹性留白吸收宽度变化，检索框可在首选宽度与最小宽度间收缩。动作使用查询工具栏的中性按钮表面，图文间距和圆角沿用同一套度量。表作用域按驱动能力显示新建表，视图作用域按连接能力显示新建视图。Queries 在刷新左侧显示新建查询，沿用同一新建图标和按钮。更多菜单沿用公共对象命令，提供表重命名、表删除及驱动可安全执行的视图删除。

### `objects_page.toolbar.new_table` 新建表

kind `control` · status `active` · parent `objects_page.toolbar`

- 样式：尺寸 `table_top_button`、`query_toolbar_item_gap`、`query_toolbar_icon_text_gap`
- 无障碍：可访问名「新建表」
- 图标：`objects.create`
- 原生控件：gtk:GtkButton
- 同步：Linux done（test_40_table_design.py::test_new_drafts_are_independent_editable_and_guarded，原生按钮打开独立草稿；test_41_design_workspace_lease.py 核对 8 会话满额仍可新建。）
- 实现备注：MySQL 仅在有效的用户库作用域提供新建结构入口。选择系统库时仍可浏览其对象。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 已确认表作用域，驱动提供表设计能力 | 在独立工作区新建本地表结构草稿。 | `src/tabs.rs::ObjectsPage::install_toolbar` |

### `objects_page.toolbar.refresh` 刷新对象范围

kind `control` · status `active` · parent `objects_page.toolbar`

- 无障碍：可访问名「刷新」
- 图标：`action.refresh`
- 原生控件：gtk:GtkButton
- 同步：Linux done（test_15_refresh_regressions.py::test_objects_filter_at_each_density_in_narrow_workspace，工具栏刷新发出当前范围首页请求；test_39_object_commands.py::test_tree_and_objects_share_read_commands，同一公共动作精确刷新对象范围。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 存在当前浏览范围且已无在途列表请求 | 刷新当前浏览范围和分类的首页，保留同范围检索、有效选择及失败前已加载的数据。元数据分类经公共对象命令核对浏览会话；Queries 读取同一数据库的本地查询。 | `src/tabs.rs::ObjectsPage::install_toolbar` |

### `objects_page.toolbar.more` 更多对象操作

kind `control` · status `active` · parent `objects_page.toolbar`

- 样式：尺寸 `table_tool_panel_radius`、`table_top_button`、`gap_xxs`、`gap_xs`、`table_top_padding`
- 无障碍：可访问名「更多对象操作」
- 图标：`workspace.more`
- 原生控件：gtk:GtkMenuButton
- 同步：Linux done（test_49_saved_queries.py 验证选中查询后可从更多对象操作重命名。 test_15_refresh_regressions.py 验证选中对象后出现复制名称。test_44_schema_object_commands.py 验证范围级菜单只提供当前对象逻辑，并核对事务、游标和草稿保护。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 存在有效浏览范围 | 原生紧凑菜单呈现当前选择的公共命令和范围命令。Queries 选中一行后提供打开查询、重命名查询和删除查询，和行右键菜单一致。选择、检索、范围或代次变化使旧命令失效。 | `src/tabs.rs::ObjectsPage::install_toolbar` |

### `objects_page.filter` Objects 检索框

kind `control` · status `active` · parent `objects_page`

- 样式：槽位 `workspace.content`；尺寸 `objects_filter_width`、`objects_filter_min_width`、`objects_filter_height`、`font_ui`、`radius_sm`、`icon_box`、`gap_xs`、`gap_sm`、`gap_md`；颜色 `sqarvo_navigation_fill`
- 无障碍：可访问名「筛选对象…」；Tab 页首可聚焦，随后可进入列表
- 原生控件：gtk:GtkSearchEntry
- 同步：Linux done（test_15_refresh_regressions.py::test_objects_filter_at_each_density_in_narrow_workspace，三档缩窗后聚焦、检索、清词和零 RPC。）
- 实现备注：Linux 与导航检索共用原生搜索框的字号、内距、图标尺寸、圆角与背景规则。Linux 搜索框在页首右侧按自然高度居中，objects_filter_width 同时是首选宽度和上限。工作区变窄时可收至 objects_filter_min_width。可见的列显隐按钮紧邻检索框。页首增宽时由弹性留白吸收空余宽度，控件测量与上次窗口分配独立。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | Objects 固定页活动 | 页首右侧显示检索框及可用的列显隐按钮，列表独立滚动。非空时提供原生清除入口。 | `src/tabs.rs::ObjectsPage::new` |
| key 文本输入 | 输入、改词或删除关键词 | 按对象或本地已保存查询的名称做不区分大小写的普通子串匹配。当前范围的所有已加载页应用同一条件，继承原序、保留源行和分页 token。过滤和由此产生的选中变化发出零业务 RPC，导航选择和其他工作区绑定保持原样。 | `src/tabs.rs::ObjectsPage::apply_filter` |
| click | 检索词非空 | 原生清除入口恢复全部已加载行与原顺序，业务 RPC 增量为零。 | `src/tabs.rs::ObjectsPage::apply_filter` |
| key Ctrl+Shift+F | Objects 固定页活动 | 聚焦检索框。Ctrl+F 继续聚焦导航搜索。 | `src/ui.rs（win.focus-objects-filter）` |
| key Esc / ↓ | 检索框有焦点 | Esc 清词；有匹配行时按 ↓ 进入列表。输入框中的 Enter 不打开对象。 | `src/tabs.rs::ObjectsPage::new` |
| load | 重入、重复 Browse、刷新、分页或布局改变 | 同一连接、库、Schema 和分类保留关键词；作用域变更、失效并清空或重启时清词。纯显示名称变化保留关键词。 | `src/tabs.rs::ObjectsPage::show、TabSet::browse_objects` |

### `objects_page.table` 三列表格（行号 · 表名 · 类型）

kind `container` · status `active` · parent `objects_page`

- 样式：槽位 `workspace.content`；尺寸 `table_grid_row_height`、`table_grid_header_height`、`table_grid_font`、`table_grid_cell_padding`、`table_grid_line`、`table_grid_row_number_width`、`column_width`、`gap_xl`、`font_weight_title`；颜色 `theme_bg_color`、`theme_fg_color`、`sqarvo_data_grid_line`
- 无障碍：可访问名「对象列表」；Tab 可聚焦；Tab 进入后用方向键访问对象
- 原生控件：gtk:GtkColumnView
- 自绘：WinUI 3 没有等价的列式表格控件：GridView 不支持「虚拟化 + 可拖列宽 + 行号列」三者组合，ItemsControl 的虚拟化不带列宽状态；这里按 Linux 同口径自绘虚拟化三列表格（§7.1）。
- 平台差异：Linux：PostgreSQL 对象列表和行操作使用当前 Schema 的完整限定名与 Database 浏览会话。
- 同步：Linux done（test_15_refresh_regressions.py::test_objects_sorted_visible_row_selection_and_inspector：本地排序、选择、刷新、Enter 与 RPC 增量。test_objects_filter_at_each_density_in_narrow_workspace 验证三档检索。test_38_objects_width.py 验证原生列头拖动和双击适配。 S30 test_15_refresh_regressions.py::test_sql_editor_ddl_refreshes_objects_on_reentry 验证 SQL DDL 联动单次重载。 PostgreSQL 16.16 与 18.7 的联合隔离探针从各 Schema 的 Objects 页读取同名表和视图。SQL Server 2022/2025 核对 GO 后受影响 Objects 列表更新。 test_39_object_categories.py 验证单选触发器后 Enter 打开相同定义。）
- 实现备注：GtkColumnView 复用公共网格呈现与 Rows 选择语义。初次加载和切换作用域时从空选择开始。选择以浏览会话、库、Schema、类型及名称核对。默认列序「行号 → 表名 → 类型」，列顺序固定。驱动按作用域支持的可选元数据列位于默认列后方。行号列使用 table_grid_row_number_width，固定且不可拖；表名列扩展、可拖，初值 column_width；类型列沿用 OBJECTS_KIND_COLUMN_WIDTH。Linux 复用 S11 网格的背景、行高、表头、字体、内距、分隔线和选中态。网格无独立外框，沿用页面根容器的 gap_xl 左右边距，与页首及统计信息对齐。横竖滚动条常驻可见（overlay_scrolling(false)）：把「表名」拖宽后仍能滚回行号列。切换密度时按当前档恢复列宽，保留列显隐、对象与选择，本地操作零额外 RPC。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| key ↑ / ↓ | 表格有焦点且已有行 | 移动网格焦点或选择，主动单选更新右侧信息面板 | `src/tabs/objects_grid.rs::ObjectsPage::install_grid_input` |
| key Enter | 恰有一个可见的选中对象 | 与双击同一行一致。表和普通视图打开或复用数据标签，函数、存储过程、触发器和物化视图查看只读 DDL。多选时保持当前页面。 | `src/tabs/objects_grid.rs::ObjectsPage::install_grid_input` |
| load | 单击库、Schema 或表分类正文，或主动点击 Tables 入口 | 列出该库的表（filter.kinds=[TABLE]）；页面自己请求，树没展开过也能看到完整列表 | `src/ui.rs:1346、src/ui.rs:1357、src/ui.rs:2093` |
| load | 单击 Views 分组正文，或主动点击 Views 入口 | 列出该库的视图（[VIEW, MATERIALIZED_VIEW]） | `src/ui.rs:1354、src/ui.rs:1360、src/ui.rs:1366` |
| load | 只选择连接、具体对象、辅助行或显式清除选择 | 维持已有的 Objects 浏览范围。单纯选择、程序化定位或重建不派发列表请求 | `src/ui.rs:1377、src/tabs.rs:1016` |
| load | 重复主动浏览已加载的同一个库或 Schema 及分类 | 有效范围沿用已加载行、检索词与选中项。在途的相同请求不会叠加。 | `src/tabs.rs:1035、src/tabs.rs:1047、src/tabs.rs:1050` |
| load | 从别的标签切回本页 | 保留有效列表、检索及仍可见的选择。非结果集 SQL（含提交、回滚）或已执行部分语句的失败脚本可能使同连接的元数据失效。重新进入时请求该范围的首页，在途时复用，成功后清除待刷新标记。右侧信息面板仍按现有工作区和导航契约更新。 | `src/tabs.rs::TabSet::enter_objects、TabSet::route_query` |
| key F5 | 当前页是 Objects | 强制重查当前范围第一页并保留检索词。成功后替换数据，选择与当前可见完整身份取交集。旧分页响应按请求代次丢弃。对象树与 Inspector 沿用 F5 原有刷新路径。 | `src/ui.rs::Workspace::refresh、src/tabs.rs::ObjectsPage::reload` |
| click | 单击名称或类型列头 | 对当前已加载对象做本地排序。保留选择身份与手动分页，标题排序不派发请求。 | `src/tabs.rs::ObjectsPage` |
| key Ctrl+A / Esc | 网格有焦点 | Ctrl+A 选择当前筛选后全部已加载对象；Esc 清除选择。搜索框内 Esc 沿用清词。 | `src/tabs.rs::ObjectsPage` |
| load | 结构变更命中已保存的档案、库、Schema 和分类 | 活动时重读该范围首页，后台页在重入时读取。保留检索及仍有效的选择，拒收失效代次，失败保留最后有效数据并可重试。 | `src/tabs.rs::TabSet::invalidate_objects_scope` |

### `objects_page.table.columns` 列显隐

kind `control` · status `active` · parent `objects_page.table`

- 样式：槽位 `workspace.content`；尺寸 `query_toolbar_item_gap`、`table_top_button`、`icon_box`、`table_tool_button_radius`、`table_tool_panel_radius`
- 无障碍：可访问名「列显隐」
- 图标：`action.columns`
- 原生控件：gtk:GtkMenuButton + GtkPopover + GtkCheckButton
- 同步：Linux done（test_15_refresh_regressions.py::test_objects_columns_at_each_density_and_theme 对三档深浅主题验证列显隐与零 RPC，s24_mariadb_objects_probe.py 检查真实列能力。）
- 实现备注：行号与名称固定可见。类型默认可见，可在原生弹层切换。存在同页批量能力时提供行数、存储大小、创建时间、修改时间和备注。未知属性显示「未知」，估算行数标注「约」。可选属性列初始隐藏。按钮位于工具栏右侧，与检索框相邻。按钮复用中性工具栏表面，弹层应用数据表的紧凑主题和交互语义。显隐、列宽拖动与双击适配使用已加载数据。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 正在浏览对象列表 | 切换可用列的本地显隐，不请求数据库。 | `src/tabs.rs::ObjectsPage` |

### `objects_page.table.row` 行模板（行号 · 图标 + 名称 · 类型）

kind `row` · status `active` · parent `objects_page.table`

- 样式：槽位 `workspace.content`；尺寸 `table_grid_row_height`、`table_grid_cell_padding`、`table_grid_line`、`gap_md`、`icon_box`；颜色 `sqarvo_brand_soft`、`sqarvo_brand_on_soft`、`accent_bg_color`、`accent_fg_color`；状态 hover=`sqarvo_brand_soft`、selected=`sqarvo_brand_soft`
- 无障碍：可访问名「（行内容：行号 + 对象名 + 种类）」
- 同步：Linux done（test_15_refresh_regressions.py::test_objects_sorted_visible_row_selection_and_inspector，按名称与类型排序，Ctrl / Shift / Ctrl+A / Esc、Enter 和 Inspector 状态；test_objects_filter_keeps_selection_and_scope_local 验证双击。 s25_mariadb_objects_probe.py::test_mariadb_catalog_stored_object_commands 验证双击函数、存储过程和触发器打开只读定义。）
- 实现备注：Linux 沿用 S11 网格的悬停与选中状态，高对比度使用系统强调色与对应前景。行只由可见行创建控件（GtkColumnView 虚拟化），几百行也不卡主线程；模型里只放数据。S11 网格的单元格上下内距为零，左右内距由 table_grid_cell_padding 提供。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 行存在 | 单击整行，Ctrl 切换当前行，Shift 选择当前排序中从锚点到目标的可见行。主动单选可沿用 Inspector 预览，多选只显示数量。 | `src/tabs/objects_grid.rs::ObjectsPage::select_row` |
| double_click | 命中当前唯一选中的可见对象，且当前会话支持相应命令 | 核对对象完整身份。表和普通视图打开或复用数据标签，函数、存储过程、触发器和物化视图复用「查看 DDL」对话框，不执行定义。 | `src/tabs/objects_grid.rs::ObjectsPage::install_grid_input` |
| hover | 行存在 | 使用 S11 网格的悬停底色，已选中的行保留网格的选中状态。 | `src/theme.rs::stylesheet_for` |

### `objects_page.table.row.menu` 对象行菜单

kind `container` · status `active` · parent `objects_page.table.row`

- 无障碍：可访问名「对象菜单」
- 原生控件：gtk:GtkPopoverMenu
- 同步：Linux done（test_15_refresh_regressions.py 验证右键维持已选集合。test_39_object_commands.py 验证只对当前可见目标执行命令。S29 release 隔离 test_44_schema_object_commands.py 验证过滤后删除计划排除隐藏对象，独立实库回读显示其它表保留。 S30 test_45_view_design.py 从对象菜单进入视图设计及驱动确认的删除。 V07 隔离 test_48_table_actions.py 验证确认、草稿保留、活动事务阻止、提交后数据页自动刷新及独立 SQLite 回读。 同文件符号链接的档案用例验证草稿阻止派发及原标签刷新。 断线查询草稿用例经两个菜单验证本地删除标记保留、同文件别名及触发器保护，以及清空同域无关和异域表。Objects 入口另验证无结算回执时阻止同域无关操作，并独立回读 SQLite。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| right_click | 可见对象行 | 右键未选中对象时改为单选，右键已选对象保留选择。菜单呈现公共命令。单选可查看 DDL、复制名称、独立设计普通视图或对表计划改名。删除计划只接收当前可见且选中的同种对象，每步列出准确目标。刷新使用捕获的范围与分类。 | `src/tabs.rs::ObjectsPage::open_row_menu` |
| click | 单选表且驱动声明能力。SQLite 仅清空；MariaDB 支持清空和截断。只读连接显示禁用原因。 | 一次确认显示连接、完整限定表名、DELETE 触发器、外键、自增值和隐式提交语义。取消不写入。根据服务端验证的物理域保护相关连接的活动事务、游标与草稿。断线草稿按最后可验证的表和物理域判断。异域可继续。同域无关表仅在断线标签只剩本地草稿、游标已关闭且写入与事务状态均已确认时放行。派发前在原生锁内复核同域无关表。可能受影响或无法验证时保留草稿并阻止操作。执行进度窗口为非模态。操作结果使用随内容调整的原生提示框。受影响数据库域的旧编辑证明在派发和结算期间锁定。锁内复核明确拒绝且未派发时保留原证明。确认成功后刷新相关数据页，旧可编辑查询结果变为只读。未确认终态时提示核对数据库和重新打开工作区。 | `src/tabs/table_actions.rs::TabSet::confirm_table_action` |

### `objects_page.table.row.menu.open` 打开

kind `control` · status `active` · parent `objects_page.table.row.menu`

- 无障碍：可访问名「打开」
- 同步：Linux done（test_39_object_commands.py::test_tree_and_objects_share_read_commands；test_16_workspace_context.py::test_navigation_target_and_clear_selection 验证同名跨库对象按正确身份打开。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 对象菜单打开 | 使用共享对象打开命令，沿用数据标签复用规则，并在执行前核对完整对象身份、会话、范围、代次与当前可见选择。 | `src/object_commands.rs、src/tabs.rs::ObjectsPage::capture_target` |

### `objects_page.table.row.number` 行号格

kind `cell` · status `active` · parent `objects_page.table.row`

- 样式：尺寸 `table_grid_row_number_width`、`table_grid_cell_padding`、`font_status`、`font_weight_ui`
- 无障碍：可访问名「（行内容：第 N 行）」
- 同步：Linux done（§3 行内容（行号列）；number_factory 的 bind 与 tooltip）
- 实现备注：以模型位置从一开始编号，复用 S11 右对齐、弱化的等宽行号样式，保留行号提示。回收的行控件可能还挂着旧行：item() 为空时清空文本，不显示上一行的行号。

### `objects_page.table.row.name` 表名格（图标 + 名称）

kind `cell` · status `active` · parent `objects_page.table.row`

- 样式：尺寸 `column_width`、`icon_box`、`gap_md`、`table_grid_cell_padding`、`table_grid_font`、`font_weight_cell`
- 无障碍：可访问名「（行内容：图标 + 对象名）」
- 同步：Linux done（test_38_objects_width.py::test_objects_native_column_drag_and_fit 验证可访问名称和原生列宽交互；test_39_object_categories.py 验证触发器名称、类型和菜单。 test_39_object_categories.py 读取触发器名称的双击提示。）
- 实现备注：GtkBox（图标 + Label）：图标与对象树共用 kind_icon 映射（表 view-grid、视图 view-reveal），尺寸取 icon_box；名称 xalign 0、hexpand、过长省略号。左右内距由 S11 网格的 table_grid_cell_padding 提供，图标与名称间距使用 gap_md。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| hover | 行存在 | 整格悬停显示「<名称>（<种类>）」。支持打开数据或查看定义的对象附「双击打开」，可访问描述同步提示。 | `src/tabs.rs::ObjectsPage::new` |

### `objects_page.table.row.kind` 类型格

kind `cell` · status `active` · parent `objects_page.table.row`

- 样式：尺寸 `table_grid_font`、`font_weight_cell`、`table_grid_cell_padding`
- 无障碍：可访问名「（行内容：对象类型）」
- 同步：Linux done（test_39_object_categories.py 与 s25_mariadb_objects_probe.py 实库读回并断言语义类型；test_15_refresh_regressions.py::test_objects_sorted_visible_row_selection_and_inspector 验证类型排序。）
- 实现备注：类型格与导航树共用本地化对象类型，包含表、视图、物化视图、函数、存储过程和触发器。过长时省略显示，排序使用同一套类型名称。

### `objects_page.status` 状态行

kind `control` · status `active` · parent `objects_page`

- 样式：槽位 `workspace.content`；尺寸 `font_status`、`gap_sm`、`query_result_toolbar_button_height`
- 无障碍：可访问名「对象列表状态」
- 同步：Linux done（test_15_refresh_regressions.py::test_objects_filter_manual_pagination_and_retry，对象列表状态分组包含真实计数与重试，SQLite 锁测试保留失败前行数。）
- 实现备注：已加载计数、列表状态、分页和重试共用单行区域。未匹配提示只说明已加载集合，分页在途或失败时仍保留有效计数。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 作用域已变、请求在飞 | 写「正在读取…」（首次首页与「加载更多…」续页都写这一句） | `src/tabs.rs:1070、src/tabs.rs:1083` |
| load | 首页或续页返回、有行 | 显示「显示 X / Y 个已加载对象」；X 是匹配数，Y 是已加载数。有分页 token 时显示「（还有更多）」。关键词非空且 X 为零时显示「已加载的对象中没有匹配项」。 | `src/tabs.rs:1131` |
| load | 请求成功但 0 条（本页与累计都是空） | 累计无行且没有更多页时显示「（当前范围没有这类对象）」。 | `src/tabs.rs:1135、src/tabs.rs:1136` |
| load | 请求失败 | 显示「读取失败：<headline>（<code>）」和「重试」。保留已有行。分页失败使用原 token 重试；已加载列表的首页刷新失败后保留待刷新状态，可点击「重试」，也可离开后重新进入。检索输入仍只投影已有行。 | `src/tabs.rs::ObjectsPage::finish_page` |
| load | 该连接没有浏览会话（展开连接前 / 已断开） | 写「这条连接没有浏览会话：展开连接后重试」，不发请求 | `src/tabs.rs:1065、src/tabs.rs:1067` |

### `objects_page.more` 「加载更多…」与「重试」

kind `control` · status `active` · parent `objects_page`

- 样式：槽位 `workspace.content`；尺寸 `query_result_toolbar_button_height`、`query_result_button_padding`、`font_ui`、`gap_sm`
- 无障碍：可访问名「加载更多」
- 同步：Linux done（test_15_refresh_regressions.py::test_objects_filter_manual_pagination_and_retry，无匹配仍可分页，失败保留数据，重试仅发一个分页请求。）
- 实现备注：默认隐藏。有下一页 token 时显示「加载更多…」，请求失败时显示「重试」。分页是「接着取」而不是翻页：新行接在现有行后面，不跳页、不清已加载行、不改变滚动位置以外的状态。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 按钮可见（还有下一页） | 按当前范围和分页 token 读取下一页或重试失败页。续页成功后追加数据并应用当前过滤和排序。在途同一 token 只提交一次。即使没有匹配，仍可使用适用的分页或重试入口。 | `src/tabs.rs::ObjectsPage::load` |
| load | 首页或续页返回 | 成功时按是否还有下一页显示或隐藏；失败时保留重试入口。后到的旧范围或旧代次响应不更新当前列表。 | `src/tabs.rs::ObjectsPage::finish_page` |

### `objects_page.empty` 空态页

kind `control` · status `active` · parent `objects_page`

- 样式：槽位 `workspace.content`；尺寸 `font_title`、`font_panel`
- 无障碍：可访问名「对象列表空态」
- 同步：Linux done（test_01_startup.py：握手后的空态工作区。test_16_workspace_context.py::test_navigation_target_and_clear_selection：浏览会话断开后清词并回到空态，不读取其它连接。）
- 实现备注：adw::StatusPage，与「列表 + 状态行」在同一个 GtkStack 里互斥：要么列表，要么空态页，不存在半截。启动态与连接态共用同一个空态控件。断开当前浏览范围后恢复对应的引导文案。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 没有已浏览范围，或其浏览会话已断开 | 标题「没有选中对象」，引导选择一个库或分类。仅选中连接或辅助行会保留已有效浏览范围；范围失效时清空关键词和旧数据。 | `src/tabs.rs::ObjectsPage::show_empty、TabSet::clear_objects_for_session` |
| load | 启动态（未连接） | 标题「没有选中对象」，说明「从左侧选择一个连接开始：双击一条已保存的连接即可连接。」 | `src/tabs.rs::TabSet::set_initial_objects_hint、src/ui.rs::show_startup_workspace` |
| load | 当前范围已失效，页面回到空态 | 恢复默认文案，并清空状态行与「加载更多…」。 | `src/tabs.rs::ObjectsPage::show_empty` |

### `objects_page.queries` 已保存查询

kind `control` · status `active` · parent `objects_page`

- 样式：尺寸 `table_grid_row_height`、`table_grid_header_height`、`table_grid_font`、`table_grid_cell_padding`、`table_grid_line`、`table_grid_row_number_width`、`column_width`
- 无障碍：可访问名「已保存查询」
- 原生控件：gtk:GtkColumnView
- 同步：Linux done（test_49_saved_queries.py 验证三列表头与行号、检索刷新、新建、双击打开、菜单重命名与删除、保留草稿和档案隔离。 隔离用例 test_49_saved_queries.py 与 v06_mariadb_saved_queries_probe.py 核对 SQLite 生命周期、MariaDB 同档案跨库隔离、USE 执行中禁用保存、重开回读及改址和删档案后的 SQL 保留。 SQL Server 2022/2025 打开 Database 的已保存查询。MySQL 8.0/8.4 与 PostgreSQL 16/18 验证跨库列表隔离与重开 SQL 后的原生数据库回读。）
- 实现备注：与 Tables 共用原生网格、行号、图标和名称单元格及状态行样式。行号按筛选后的位置连续编号，查询名称和修改时间可调整列宽。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 从已确认的数据库目标进入 Queries | 按连接档案、驱动、原服务器端点和数据库列出本地查询名称及修改时间。选择 PostgreSQL 或 SQL Server Schema 时列出所属 Database 的查询。沿用 Objects 工具栏的检索、刷新和新建查询，底部显示匹配数和总数、空态或错误。新建查询打开对应数据库的空白编辑器。双击行或选择「打开查询」载入 SQL 并核对原数据库上下文，不执行。选中行后通过更多对象操作或右键菜单可重命名或确认删除。同名、过期或存储错误有提示，打开的编辑器保留草稿。 | `src/tabs/saved_queries.rs` |

## 窗口壳与主工具条（`shell`）

窗口本身（最小尺寸、几何恢复、关闭守卫）、标题与副标题、主菜单、主工具条（连接、新建查询、分类、目标和布局控制）、深色模式三档、界面密度三档，以及握手期的 Loading、握手失败错误页与后端失效后的重启入口。

| 组件 | 名称 | kind | 状态 | Linux |
|---|---|---|---|---|
| `shell` | 窗口外壳 | area | active | done |
| `shell.window` | 　主窗口（最小尺寸 · 几何恢复 · 关闭守卫入口） | container | active | done |
| `shell.header` | 　标题栏（窗口外壳） | container | active | done |
| `shell.title` | 　标题与副标题 | control | active | done |
| `shell.menu` | 　主菜单 | control | active | done |
| `shell.menu.new_connection` | 　　文件 → 新建连接 | item | active | done |
| `shell.menu.new_tab` | 　　文件 → 新建查询标签 | item | active | done |
| `shell.menu.clear_selection` | 　　视图 → 清除选择 | item | active | done |
| `shell.menu.quit` | 　　文件 → 退出 | item | active | done |
| `shell.menu.export_csv` | 　　表 → 导出 CSV | item | removed | 已清 |
| `shell.menu.open_log_directory` | 　　帮助 → 打开日志目录 | item | active | done |
| `shell.menu.about` | 　　帮助 → 关于 Squarvo | item | active | done |
| `shell.toolbar` | 　主工具条 | container | active | done |
| `shell.toolbar.connect` | 　　「连接」 | control | active | done |
| `shell.toolbar.new_query` | 　　「新建查询」 | control | active | done |
| `shell.toolbar.tables` | 　　种类入口「Tables」 | control | active | done |
| `shell.toolbar.views` | 　　种类入口「Views」 | control | active | done |
| `shell.toolbar.functions` | 　　种类入口「Functions」 | control | active | done |
| `shell.toolbar.procedures` | 　　种类入口「Procedures」 | control | active | done |
| `shell.toolbar.triggers` | 　　种类入口「Triggers」 | control | active | done |
| `shell.toolbar.queries` | 　　种类入口「Queries」 | control | active | done |
| `shell.toolbar.target` | 　　操作目标 | control | active | done |
| `shell.toolbar.more` | 　　更多分类 | control | active | done |
| `shell.theme` | 　深色模式（跟随系统 / 浅色 / 深色） | container | active | done |
| `shell.theme.system` | 　　「跟随系统」单选项 | item | active | done |
| `shell.theme.light` | 　　「浅色」单选项 | item | active | done |
| `shell.theme.dark` | 　　「深色」单选项 | item | active | done |
| `shell.density` | 　界面密度档（紧凑 / 舒适 / 大） | container | active | done |
| `shell.density.compact` | 　　「紧凑（100%）」单选项 | item | active | done |
| `shell.density.comfortable` | 　　「舒适（125%）」单选项 | item | active | done |
| `shell.density.large` | 　　「大（150%）」单选项 | item | active | done |
| `shell.error` | 　错误页（握手失败 / 无工作区断开） | container | active | done |
| `shell.error.retry` | 　　「重试」/「重新连接」 | control | active | done |
| `shell.backend_failure` | 　后端失效恢复（「重启 Sqarvo」对话框与重启流程） | container | active | done |
| `shell.menu.mcp` | 　　MCP | item | active | done |
| `shell.layout` | 　窗口三栏布局 | container | active | done |
| `shell.toolbar.layout` | 　　导航、专注模式、信息面板 | control | active | done |
| `shell.menu.reset_layout` | 　　视图 → 重置布局 | control | active | done |
| `shell.menu.open_sql_file` | 　　文件 → 打开 SQL 文件… | item | active | done |
| `shell.menu.run_sql_file` | 　　文件 → 运行 SQL 文件… | item | active | done |
| `shell.menu.run_sql_file.confirm` | 　　　运行 SQL 文件确认 | control | active | done |

### `shell` 窗口外壳

kind `area` · status `active`

- 样式：尺寸 `header_height`、`toolbar_height`、`status_height`、`min_window_width`、`min_window_height`
- 同步：Linux done（test_01_startup.py 启动及主菜单，test_10_layout.py 两种外壳布局入口。 tests/ui/linux/results/run.9ME2GefI/report.json）
- 实现备注：自外向内 = 标题栏（区域 01）+ 主工具条（区域 02）+ 页面槽位；工具条挂在标题栏之下、不随工作区重建。Linux 没有独立菜单行：菜单收进标题栏右侧的主菜单按钮（workspace-model 附录 A 第 2 条）；Windows 同样没有独立菜单行——菜单收进自绘标题行右侧的汉堡按钮（v0.2.5 起）。页面槽位轮流承载 Loading / 启动态外壳 / 工作区 / 错误页。两种工作区外壳共用 shell.layout。

### `shell.window` 主窗口（最小尺寸 · 几何恢复 · 关闭守卫入口）

kind `container` · status `active` · parent `shell`

- 样式：尺寸 `min_window_width`、`min_window_height`
- 无障碍：可访问名「Sqarvo 主窗口」
- 同步：Linux done（隔离 test_unconfirmed_input_guards_and_two_table_tabs 使用 Ctrl+Shift+W 真实关窗，核对未确认输入列出、取消后输入保留。test_05_disconnect.py 验证正常退出资源回收。 test_41_design_workspace_lease.py::test_window_close_guard_lists_local_design_draft 验证关窗列出草稿及取消后保留。 test_36_sql_result_editing.py、test_46_view_data_preview.py 核对回执未到时阻止关窗并保留原有保护。test_07_mcp_http.py::test_managed_mcp_drains_before_desktop_exit 验证关窗和 Ctrl+Q 在真实 MariaDB 延迟期间保持停止状态可读，退出前回收受管 MCP 和后端、释放会话锁并保留终态审计。）
- 实现备注：最小尺寸由 window_size::relayout 算出后交给 set_size_request，GTK 转成 toplevel 的最小尺寸（Wayland 走 xdg_toplevel.set_min_size，X11 走 WM normal hints）。位置不恢复是平台事实：GTK4 没有读写 toplevel 位置的 API，window_x / window_y 照常写入与校验但不拿来挪窗口（blocked 的替代口径见 README「同步」一节）。关闭是一次性的：确认过一次（`close_confirmed`）后再关不二次弹窗，已进入关闭流程时，重复请求继续等待同一次 worker 清理完成。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 窗口创建 / 每次重排 | 最小窗口按显示器逻辑工作区收敛：min(该档最小宽, 工作区宽-32) × min(该档最小高, 工作区高-48)（该档基准取值来自 metrics.toml）；`--window-size` 给更小的值时被抬到当次下限并记 `[monitor] 目标窗口 … 低于最小窗口 …` | `src/window_size.rs:205、src/window_size.rs:136、src/ui.rs:171` |
| load | window.json 里有记忆的尺寸 / 最大化 | 尺寸与最大化恢复、**位置不恢复**；记忆矩形不落在任何当前显示器几何内（±32 容差）时丢弃几何、改用分档推荐并记 `[monitor] 几何越界已丢弃：…` | `src/window_size.rs:365、src/window_state.rs:209` |
| load | window.json 记的几何属于旧档（记忆尺寸的档位 ≠ 当前档） | 按当前档重算窗口并记 `[monitor] 档位导致窗口放大：1200x800 → 1888x1000（记忆尺寸属于 compact，当前 large）`；记忆矩形越界的校验规则不变（±32 容差内才恢复，否则丢弃改推荐尺寸） | `src/window_size.rs:365、src/window_size.rs:429` |
| click | 点标题栏的关闭按钮 | 窗口关闭、应用退出和语言切换重启共用关闭守卫。正在等待结构保存、数据预览停止或查询写入结算时，主窗口显示等待提示并阻止退出。逐表列出脏行和未确认输入，逐标签列出未保存的结构草稿、SQL 及活动事务、待提交结果或执行中的查询。选「取消」保留工作区和编辑；选「放弃更改并退出」才继续。主窗口显示停止中，由 worker 等候自建后端完成托管 MCP 回收。等 worker 回报 `ShutdownComplete` 后销毁窗口 | `src/ui.rs、src/backend/supervisor.rs` |
| key Ctrl+Shift+W | 窗口存在 | 与标题栏关闭按钮同一条 `window.close()` → 同一个 close_request（脏行守卫照旧） | `src/ui.rs:204、src/ui.rs:414` |

### `shell.header` 标题栏（窗口外壳）

kind `container` · status `active` · parent `shell`

- 样式：槽位 `header`；尺寸 `header_height`、`font_ui`、`gap_md`；颜色 `sqarvo_separator`
- 原生控件：gtk:AdwHeaderBar
- 自绘：WinUI 3 的系统标题栏不能承载自绘内容：标题行用 ExtendsContentIntoTitleBar + SetTitleBar(拖拽区) 把自绘行注册为拖拽区（图标 / 标题 / 副标题 / 汉堡按钮），窗口控制按钮仍用系统按钮；没有等价的原生「可拖拽自绘标题行」控件（§1.1）。
- 同步：Linux done（tests/ui/linux/results/run.cmSUm8oW/report.json：真实拖动、双击最大化、标题栏右键菜单、最小化、还原和关闭。）
- 实现备注：Linux 使用 AdwHeaderBar 居中承载 AdwWindowTitle，主菜单位于结束侧。原生装饰负责拖动、双击、窗口菜单和窗口控制按钮。

### `shell.title` 标题与副标题

kind `control` · status `active` · parent `shell`

- 样式：尺寸 `font_title`、`font_status`、`font_weight_title`、`font_weight_ui`、`gap_xxs`
- 无障碍：可访问名「窗口标题」
- 原生控件：gtk:AdwWindowTitle
- 同步：Linux done（tests/ui/linux/results/run.cmSUm8oW/report.json：SQLite 实际库、长名称无障碍描述、原生 Tooltip 查询及零 RPC；tests/ui/linux/results/run.TJeqNMo1/report.json：双连接归属；隔离 GTK qa_query_target_tracks_the_original_tab_session：失败重绑保留原绑定。 tests/ui/linux/results/run.kEQx6EUw/report.json：原标题、安全描述与无导航失连；system_title_appends_the_brand_once 校验品牌后缀。）
- 实现备注：标题读取活动工作区的原始名称和实际连接显示名，副标题取友好数据库类型和实际数据库名，缺少的字段省略。Objects 分类使用实际分类名称，数据库级使用 Objects。无有效范围或无活动工作区时只显示 Sqarvo；未绑定 SQL 只显示查询名。全名、实际 Schema、安全端点、已有版本和状态按可用性补入原生 tooltip 与可访问描述。断开的存续工作区保留实际身份；在途及失败重绑不改标题。启动、重试与失连的状态继续在业务区域显示。没有业务工作区时，标题为 Sqarvo，启动状态放入 tooltip。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 活动工作区或该工作区实际绑定变化 | 更新居中主副标题。系统标题保留单个 Sqarvo 品牌后缀，空工作区使用单独的 Sqarvo。长名截断，完整名称经原生 tooltip 和无障碍读取。 | `src/tabs.rs TabSet::window_title_and_subtitle；src/ui.rs TabContext::on_title` |

### `shell.menu` 主菜单

kind `control` · status `active` · parent `shell`

- 样式：槽位 `menubar`；尺寸 `min_target`、`icon_box`、`font_weight_menu`
- 无障碍：可访问名「主菜单（文件 / 视图 / MCP / 帮助）」；Tab 可聚焦；Enter / Space 展开菜单，Esc 收起
- 图标：`menu.open`
- 原生控件：gtk:MenuButton(GMenu → PopoverMenu)
- 同步：Linux done（tests/ui/linux/results/run.x16Mog9W/report.json：草稿创建、编辑、关闭与退出取消、语言重启取消、服务恢复。 隔离 test_01_startup.py::test_open_log_directory_unavailable 核对动作与提示；cargo test mcp_management_has_a_top_level_menu_item 核对帮助子菜单。）
- 实现备注：图标是 `open-menu-symbolic` 的扁平按钮，tooltip 原文是「主菜单（文件 / 视图 / MCP / 帮助）」。「查询」子菜单整项不挂（不留空菜单）；「表」也整项不挂——唯一条目「导出 CSV」暂时隐藏（改动确认单 #1 / #198，见 shell.menu.export_csv）。「关闭标签」与表的事务 / 刷新 / 行列操作只保留 `win.*` 动作与快捷键，菜单里不重复一份。「视图」下是三个三级小节（深色模式 / 界面密度 / 语言），都是真子菜单：条目绑 stateful `win.*`，当前值打勾、不可用项由该条动作 `enabled=false` 置灰；不再有自绘占位小节。「语言」小节（#199，ADR 0031 决策 6）：三个 stateful 单选项（跟随系统 / 简体中文 / English，动作 `win.lang-system/lang-zh/lang-en`），当前偏好打勾；与主题不同，**切换重启生效**——点选会改生效值时弹「切换语言需要重启」确认框（「重启」= 先走窗口关闭守卫；获准退出后才保存语言偏好并起新进程；「稍后」只回滚勾选、不落盘）；生效值不变的点选（如中文系统上从「跟随系统」改点「简体中文」）直接更新勾选并写 `window.json`，不打扰用户。外壳区条目文字与 tooltip 自 #199 起经 `l10n/shell.toml` 生成 catalog（`l10n::t`）取值：zh 与登记的中文原文逐字节相同，英文界面显示对应译文；「视图 → 语言」的条目文字在英文界面下仍按自译名显示（简体中文 / English）。弹层条目文字的规则只有一条：`popover label, menuitem label { font-weight: font_weight_menu }`。400 时「色」的细撇在 1x 屏只剩 1px 宽（暗底上读成缺一笔），500 让它变实；字号不动 —— 弹层按系统 11pt 渲染，不跟窗口的 12px（改动确认单 #2）。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 窗口存在 | 展开主菜单：文件（新建连接 / 新建查询标签 / 打开 SQL 文件… / 运行 SQL 文件… / 退出）、视图（清除选择 / 深色模式 ▸ 跟随系统 / 浅色 / 深色、界面密度 ▸ 紧凑 / 舒适 / 大、语言 ▸ 跟随系统 / 简体中文 / English）、MCP（管理页）、帮助（打开日志目录 / 关于 Squarvo）；弹出时刷新界面密度的勾选、条目文字（放不下时追加「，放不下」）与逐项可用性；语言的勾选反映当前偏好，点选改生效值时弹重启确认；在重启确认或关闭守卫中取消时保留当前语言及工作区 | `src/ui.rs:4945、src/ui.rs:321` |

### `shell.menu.new_connection` 文件 → 新建连接

kind `item` · status `active` · parent `shell.menu`

- 样式：尺寸 `font_ui`
- 无障碍：可访问名「新建连接」
- 同步：Linux done（§1.4 文件 → 新建连接；open_connection_dialog_for 的未就绪兜底与「只前置」分支）
- 实现备注：与工具条「连接」、`Ctrl+N` 同一条判定与同一个动作（`win.new-connection`）。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 后端已握手 | 打开连接对话框；对话框已打开时只把它前置（不叠第二个）。未就绪时该项禁用，处理器里还有一条兜底日志「后端尚未连接，忽略「新建连接」」 | `src/ui.rs:4751、src/ui.rs:1103` |
| key Ctrl+N | 后端已握手 | 与菜单项同一个动作 `win.new-connection` | `src/ui.rs:320` |

### `shell.menu.new_tab` 文件 → 新建查询标签

kind `item` · status `active` · parent `shell.menu`

- 样式：尺寸 `font_ui`
- 无障碍：可访问名「新建查询标签」
- 同步：Linux done（test_18_unbound_query.py：win.new-tab 共用入口及未绑定可用；tests/ui/linux/results/run.cmSUm8oW/report.json：真实 Ctrl+T 与加号共用目标确认。 tests/ui/linux/results/run.kEQx6EUw/report.json：win.new-tab 统一确认及失效保护。）
- 实现备注：与工具条新建查询、标签栏加号和 Ctrl+T 共用 win.new-tab。目标摘要截断时通过同一确认流程。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 后端已握手且工作区存在（`set_workspace_ready` 统一开关） | 按导航逻辑选择新建独立查询；只有无逻辑选择时使用活动工作区的实际绑定。只选连接时不借用工作区的库。两者均无目标时新建未绑定 SQL 草稿；目标不可用或确认期间变更时提示原因并拒绝执行。成功时聚焦编辑器；握手前禁用入口 | `src/ui.rs::request_toolbar_command、src/tabs.rs::TabSet::new_query_tab_for_target` |
| key Ctrl+T | 后端已握手且工作区存在 | 与菜单项同一个动作 `win.new-tab` | `src/ui.rs:327` |

### `shell.menu.clear_selection` 视图 → 清除选择

kind `item` · status `active` · parent `shell.menu`

- 样式：尺寸 `font_ui`
- 无障碍：可访问名「清除选择」
- 同步：Linux done（test_16_workspace_context.py::test_navigation_target_and_clear_selection：失效导航阻止查询，win.clear-selection 后新查询从活动 A 读到合成数据。GTK 菜单模型断言该条目及动作。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 主菜单的视图子菜单可用 | 清除树的逻辑与可见选择，保留活动标签和 Objects 范围。下一次全局命令可以使用活动工作区。 | `src/ui.rs::install_window_actions、src/tree.rs::TreePanel::clear_selection` |

### `shell.menu.quit` 文件 → 退出

kind `item` · status `active` · parent `shell.menu`

- 样式：尺寸 `font_ui`
- 无障碍：可访问名「退出」
- 同步：Linux done（tests/ui/linux/results/run.x16Mog9W/report.json：草稿创建、编辑、关闭与退出取消、语言重启取消、服务恢复。）
- 实现备注：菜单项走 `app.quit`，与 `Ctrl+Q`、D-Bus 同一个入口；有窗口时先关窗，因此 SQL 草稿、脏行和活动会话的关闭守卫照常生效。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 任意 | 有窗口时先 `window.close()`（存在需要保护的内容或会话操作时弹确认框），最后一个窗口关完后 GApplication 自然退出；没有窗口时才直接 `app.quit()`。两种情况 `connect_shutdown` 都会停后端并 join 子进程，不留孤儿进程 | `src/ui.rs:4596、src/main.rs:353` |
| key Ctrl+Q | 任意 | `app.quit` 加速度器；与菜单项、D-Bus 走同一条 `quit_app` | `src/main.rs:76` |

### `shell.menu.export_csv` 表 → 导出 CSV

kind `item` · status `removed` · parent `shell.menu`

- 样式：尺寸 `font_ui`
- 无障碍：可访问名「导出 CSV」
- 同步：Linux removed（build_main_menu 不再挂「表」子菜单（src/ui.rs:4945-4953）；菜单按钮 tooltip 已改「主菜单（文件 / 视图 / 帮助）」（src/ui.rs:208）；win.export-csv 与 Ctrl+Shift+E 保留（src/ui.rs:5328、377））
- 实现备注：与表工具条 `导出 ▾` 菜单的「导出 CSV…」、`Ctrl+Shift+E` 同一条导出入口；固定 CSV。INSERT 语句与转储表只在表工具条 / 结果区 / 树右键菜单里，菜单不重复。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 后端已握手且工作区存在；当前标签有没有可导出内容由动作自己判定 | 导出当前结果页 / 当前页为 CSV；当前标签没有可导出的结果页时只写日志「当前标签没有可导出的结果页」，不弹空对话框 | `src/ui.rs:5328（win.export-csv 动作；菜单条目已随改动确认单 #1 不挂）` |
| key Ctrl+Shift+E | 同上 | 直接导出 CSV（与菜单项同一个 `win.export-csv`） | `src/ui.rs:377` |

### `shell.menu.open_log_directory` 帮助 → 打开日志目录

kind `item` · status `active` · parent `shell.menu`

- 样式：尺寸 `font_ui`
- 无障碍：可访问名「打开日志目录」
- 同步：Linux done（隔离 test_01_startup.py::test_open_log_directory_uses_file_manager 与 test_open_log_directory_unavailable 通过，核对默认处理器收到隔离日志目录和路径不可用时的提示。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 窗口存在 | 用系统文件管理器打开配置的日志所在目录；目录不可用或启动文件管理器失败时显示原因。 | `src/logs.rs、src/ui.rs` |

### `shell.menu.about` 帮助 → 关于 Squarvo

kind `item` · status `active` · parent `shell.menu`

- 样式：尺寸 `font_ui`
- 无障碍：可访问名「关于 Squarvo」
- 同步：Linux done（§1.4 帮助 → 关于 Squarvo；show_about 的「已打开只前置」与诊断行）
- 实现备注：不依赖后端：握手前也能打开（诊断字段会写「未连接」/ 空）。对话框本体（版本、协议、后端诊断字段的排版）归 dialogs 区；这里只登记入口。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 任意 | 打开「关于 Squarvo」对话框：版本、协议、后端诊断字段（不含密码、凭据引用与 token）；已打开时只前置，不叠第二个 | `src/ui.rs:4623、src/ui.rs:5289、src/ui.rs:4957` |

### `shell.toolbar` 主工具条

kind `container` · status `active` · parent `shell`

- 样式：槽位 `toolbar`；尺寸 `toolbar_height`、`toolbar_padding_h`、`toolbar_button_height`、`gap_xxs`、`gap_xs`、`gap_sm`、`gap_lg`、`gap_xl`、`min_target`、`font_ui`、`icon_box`；颜色 `sqarvo_separator`
- 无障碍：可访问名「主工具条」
- 自绘：GTK 提供独立按钮与原生弹出菜单。此工具条组合了这些控件，以同一行呈现动作、响应式分类、目标和右侧布局控制。
- 同步：Linux done（tests/ui/linux/results/run.cmSUm8oW/report.json：Compact 840×600 可达、原生 More、目标摘要与 零额外业务 RPC。 tests/ui/linux/results/run.kEQx6EUw/report.json：中英文三档可达，反复缩放无新增业务 RPC。）
- 实现备注：窗口级单行工具条，位于标题栏下。左侧为连接、新建查询和分隔后的对象分类；弹性空间内显示实际目标，右侧为导航、专注、信息面板三个布局控制。GTK 原生按钮与标签的自然宽度决定分类收纳和动作图标化；始终保留实际可用范围内的关键入口。分类按 Tables、Views、Functions、Procedures、Triggers、Queries 排列。元数据入口由 Action Context 和浏览会话能力决定；Queries 使用同一数据库目标读取本地资源。高亮读取活动工作区类型或 Objects 实际分类；普通 SQL 无分类高亮。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 窗口空间或动作上下文变化 | 以实际文字与原生控件测量重排工具条。分类按固定顺序恢复；布局控制延用工作区外壳的实际布局状态。 | `src/shell.rs Toolbar::reflow；src/ui.rs schedule_toolbar_refresh` |

### `shell.toolbar.connect` 「连接」

kind `control` · status `active` · parent `shell.toolbar`

- 样式：尺寸 `min_target`、`font_ui`、`icon_box`、`gap_sm`、`gap_xxs`
- 无障碍：可访问名「连接」
- 图标：`tree.connection`
- 同步：Linux done（tests/ui/linux/results/run.TJeqNMo1/report.json：原生连接对话框打开和取消；test_18_unbound_query.py::test_reconnect_from_objects_only_startup：后端丢失时入口禁用。）
- 实现备注：左侧强调动作，使用图标和文字。空间不足时保留图标、可访问名称和 tooltip。与新建查询共用居中的图文布局，文字用 gap_xxs 补偿与符号图标的视觉中线。后端握手前禁用并说明原因；就绪后打开既有连接对话框。入口含义与数据库在线状态无关。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 后端已握手 | 打开连接对话框；对话框已打开时只把它前置，不叠第二个。禁用时不发动作，只在处理器里留一条日志兜底 | `src/shell.rs:721、src/ui.rs:1096、src/ui.rs:1103` |

### `shell.toolbar.new_query` 「新建查询」

kind `control` · status `active` · parent `shell.toolbar`

- 样式：尺寸 `min_target`、`font_ui`、`icon_box`、`gap_sm`、`gap_xxs`
- 无障碍：可访问名「新建查询」
- 图标：`action.new_query`
- 同步：Linux done（tests/ui/linux/results/run.TJeqNMo1/report.json：双连接、仅选连接、失效与清除选择；tests/ui/linux/results/run.cmSUm8oW/report.json：截断目标时加号与 Ctrl+T 共用确认。 tests/ui/linux/results/run.kEQx6EUw/report.json：加号和工具条目标文本一致，确认时目标变化拒绝创建；toolbar_target_rejects_lost_and_replaced_sessions 覆盖失效、重连和档案修订。）
- 实现备注：中性动作，使用图标和文字。空间不足时保留图标与可访问名称。与连接共用居中的图文布局，底色沿用原生普通按钮。后端握手后可用，无目标时可创建未绑定查询。tooltip 包含实际动作目标，与标签栏加号相同。工具条、加号、菜单与 Ctrl+T 共用 win.new-tab。仅连接不借用其他标签的数据库，失效目标不给回退。目标摘要被截断时先显示可读的目标确认。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 后端已握手且工作区存在 | 按导航逻辑选择新建独立查询；只有无逻辑选择时使用活动工作区的实际绑定。只选连接时不借用工作区的库。两者均无目标时新建未绑定 SQL 草稿；目标不可用或确认期间变更时提示原因并拒绝执行。成功时聚焦编辑器；握手前禁用入口 | `src/ui.rs::request_toolbar_command、src/tabs.rs::TabSet::new_query_tab_for_target` |

### `shell.toolbar.tables` 种类入口「Tables」

kind `control` · status `active` · parent `shell.toolbar`

- 样式：尺寸 `min_target`、`font_ui`、`gap_xxs`、`gap_lg`、`radius_sm`；颜色 `sqarvo_brand_mid`、`sqarvo_brand_on_mid`；状态 selected=`sqarvo_brand_mid`
- 无障碍：可访问名「Tables」
- 同步：Linux done（tests/ui/linux/results/run.TJeqNMo1/report.json：目标 B 浏览固定 Objects 且保持查询 A；隔离 GTK page_failure_keeps_loaded_rows_and_only_unsupported_hides_a_group：只有明确能力不支持才隐藏。）
- 实现备注：纯文字分类入口。只有 Action Context 支持且软件已有实现时出现；空列表、权限错误或读取失败保留分类。缺少可用数据库范围时禁用，tooltip 说明原因。活动工作区的 Tables 类别使用圆角高亮；当入口收纳时由 More 标记该分类。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 后端已握手，Action Context 有可用的数据库或 Schema | 切到固定 Objects 页，按解析出的目标数据库或 Schema 列出 Tables，高亮来自 Objects 当前种类。树逻辑选择保留 | `src/ui.rs:1078、src/ui.rs:1909、src/shell.rs:958` |
| load | 工作区没有可用数据库或 Schema，或目标已失效 | 分类保留并禁用。tooltip 提供原因，当前工作区保持原样。 | `src/ui.rs::show_objects_for_kind` |

### `shell.toolbar.views` 种类入口「Views」

kind `control` · status `active` · parent `shell.toolbar`

- 样式：尺寸 `min_target`、`font_ui`、`gap_xxs`、`gap_lg`、`radius_sm`；颜色 `sqarvo_brand_mid`、`sqarvo_brand_on_mid`；状态 selected=`sqarvo_brand_mid`
- 无障碍：可访问名「Views」
- 同步：Linux done（tests/ui/linux/results/run.cmSUm8oW/report.json：More 中打开唯一的固定 Objects、空 Views、活动菜单项可读；tests/ui/linux/results/run.TJeqNMo1/report.json：目标 B 视图。）
- 实现备注：纯文字分类入口。只有 Action Context 支持且软件已有实现时出现；空列表、权限错误或读取失败保留分类。缺少可用数据库范围时禁用，tooltip 说明原因。活动工作区的 Views 类别使用圆角高亮；当入口收纳时由 More 标记该分类。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 后端已握手，Action Context 有可用的数据库或 Schema | 切到固定 Objects 页，按解析出的目标数据库或 Schema 列出 Views，高亮来自 Objects 当前种类。树逻辑选择保留 | `src/ui.rs:1078、src/ui.rs:1904、src/ui.rs:1920` |
| load | 工作区没有可用数据库或 Schema，或目标已失效 | 分类保留并禁用。tooltip 提供原因，当前工作区保持原样。 | `src/ui.rs::show_objects_for_kind` |

### `shell.toolbar.functions` 种类入口「Functions」

kind `control` · status `active` · parent `shell.toolbar`

- 样式：槽位 `toolbar`；尺寸 `toolbar_button_height`、`font_ui`
- 无障碍：可访问名「Functions」
- 原生控件：gtk:GtkButton / GtkPopoverMenu
- 同步：Linux done（s25_mariadb_objects_probe.py::test_mariadb_global_more_preserves_narrow_window_target 验证窄窗口中的同名跨库函数读取；test_39_object_categories.py 验证 SQLite 隐藏例程分类。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | MariaDB 已连接且会话声明函数元数据能力；当前目标有数据库或 Schema 作用域 | 在固定 Objects 列出目标范围的 Functions。空间不足时从全局 More 进入同一指令；无会话能力不显示。 | `src/ui.rs::execute_toolbar_command` |

### `shell.toolbar.procedures` 种类入口「Procedures」

kind `control` · status `active` · parent `shell.toolbar`

- 样式：槽位 `toolbar`；尺寸 `toolbar_button_height`、`font_ui`
- 无障碍：可访问名「Procedures」
- 原生控件：gtk:GtkButton / GtkPopoverMenu
- 同步：Linux done（s25_mariadb_objects_probe.py::test_mariadb_catalog_stored_object_commands 从主工具条进入过程分类并复制真实定义。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | MariaDB 已连接且会话声明存储过程元数据能力；当前目标有数据库或 Schema 作用域 | 在固定 Objects 列出目标范围的 Procedures。空间不足时从全局 More 进入同一指令；无会话能力不显示。 | `src/ui.rs::execute_toolbar_command` |

### `shell.toolbar.triggers` 种类入口「Triggers」

kind `control` · status `active` · parent `shell.toolbar`

- 样式：槽位 `toolbar`；尺寸 `toolbar_button_height`、`font_ui`
- 无障碍：可访问名「Triggers」
- 原生控件：gtk:GtkButton / GtkPopoverMenu
- 同步：Linux done（s25_mariadb_objects_probe.py 从主工具条读取 MariaDB 触发器；test_39_object_categories.py 验证 SQLite 触发器分类与定义。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | SQLite 或 MariaDB 已连接且会话声明触发器元数据能力；当前目标有数据库或 Schema 作用域 | 在固定 Objects 列出目标范围的 Triggers。空间不足时从全局 More 进入同一指令；无会话能力不显示。 | `src/ui.rs::execute_toolbar_command` |

### `shell.toolbar.queries` 种类入口「Queries」

kind `control` · status `active` · parent `shell.toolbar`

- 样式：槽位 `toolbar`；尺寸 `toolbar_button_height`、`font_ui`
- 无障碍：可访问名「Queries」
- 原生控件：gtk:GtkButton
- 同步：Linux done（隔离 test_49_saved_queries.py 验证 SQLite 保存、重开和删除。隔离 d04_sqlserver_probe.py 在 SQL Server 2022 和 2025 从 Database 作用域打开原生已保存查询列表。 MySQL 8.0/8.4 与 PostgreSQL 16/18 隔离探针核对从各自 Database 入口打开独立列表。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 当前操作目标为已连接档案的数据库 | 在固定 Objects 页打开目标数据库的本地已保存查询列表。PostgreSQL 和 SQL Server 的 Database 目标可直接打开该列表。空间不足时从全局 More 进入。 | `src/ui.rs::execute_toolbar_command` |

### `shell.toolbar.target` 操作目标

kind `control` · status `active` · parent `shell.toolbar`

- 样式：尺寸 `font_ui`
- 无障碍：可访问名「目标」
- 原生控件：gtk:GtkLabel
- 同步：Linux done（test_20_header_toolbar.py 验证同范围在导航隐藏后保持隐藏、完整 Tooltip、截断确认和旧目标拦截；test_16_workspace_context.py 验证折叠和过滤、不同档案、仅连接和失效；toolbar_scope_uses_exact_profile_catalog_and_schema 覆盖不同库及 Schema。）
- 实现备注：连接级选择省略数据库值，Tooltip 注明仅选连接。安全全名、附加标识和失效原因可由 Tooltip 和可访问描述读取。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 工作区或逻辑导航目标变化 | 两者为有效且同档案、同库和 Schema 的实际命令作用域时隐藏常驻摘要，折叠、筛选及侧栏隐藏均遵循该规则。选择不一致、仅选连接、活动工作区无库归属或明确目标失效时保留相应提示。目标的完整信息仍可从命令 Tooltip 读取；展示空间不足时先确认，继续前复核目标、工作区、档案版本和会话身份。 | `src/ui.rs::target_copy、same_toolbar_scope、request_toolbar_command` |

### `shell.toolbar.more` 更多分类

kind `control` · status `active` · parent `shell.toolbar`

- 样式：尺寸 `min_target`、`icon_box`、`gap_xxs`、`radius_sm`；颜色 `sqarvo_brand_mid`、`sqarvo_brand_on_mid`
- 无障碍：可访问名「更多分类」
- 图标：`tree.more`
- 原生控件：gtk:GtkMenuButton + GtkPopoverMenu
- 同步：Linux done（tests/ui/linux/results/run.cmSUm8oW/report.json：溢出及恢复、项目唯一、活动项可读、旧菜单关闭、从菜单浏览固定 Objects；重排与展合零业务 RPC。 tests/ui/linux/results/run.kEQx6EUw/report.json：More 活动态、子项标记、旧目标菜单关闭及反复缩放；tests/ui/linux/results/run.WBo2vd51/runner.log：切到不支持当前分类的目标后清除高亮，空菜单隐藏。）
- 实现备注：以分类的自然宽度和当前可分配空间决定收纳，项目按工具条顺序排列且只出现一次。没有项目时隐藏。活动分类被收纳时同时标记 More 和对应的菜单项。空间恢复后分类回到原顺序。打开时捕获 Action Context 及相应档案版本与会话身份。目标改变、失效或后端离线时关闭旧菜单，触发时再核对捕获目标。

### `shell.theme` 深色模式（跟随系统 / 浅色 / 深色）

kind `container` · status `active` · parent `shell`

- 样式：槽位 `overlay`；尺寸 `font_ui`、`font_weight_menu`
- 无障碍：可访问名「深色模式」；Tab 菜单里三档为一组单选项，Tab 进入、↑ / ↓ 切换、Space 选择
- 同步：Linux done（test_10_layout.py::test_startup_theme_defaults_to_dark_without_explicit_preference 验证首次启动、缺字段、无效值、保存的浅色和跟随系统。）
- 实现备注：位置：「视图 → 深色模式」的三级子菜单（与「界面密度」同级，排在它上面），三项各绑一个 stateful `win.theme-*` 动作，当前偏好打勾。生效方式是 `AdwStyleManager::set_color_scheme`：跟随系统 = `Default`，浅色 / 深色 = `ForceLight` / `ForceDark`（用户明确点了选择，不再被系统偏好改回去）。`dark` 通知重载样式表，四套 CSS 不各自监听主题。偏好写 `window.json` 的 `theme`（`system` / `light` / `dark`，与 Windows 同键同值）；启动优先级 `--theme`（QA）→ `window.json` 中有效的主题偏好 → 深色，并在 `theme::install()` 之前设定，避免先浅色再闪成深色。不做的事：不提供「浅色 / 深色 跟随系统但覆盖强调色」这类组合；系统强调色仍归平台（Windows 的强调色只用于系统绘制的部件）。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 窗口存在 | 展开「视图 → 深色模式」：跟随系统 / 浅色 / 深色；无有效偏好时启动为深色，已保存的跟随系统、浅色或深色优先；点任一项即切换主题、写 `window.json` 并打勾，日志 `[theme] 主题偏好：浅色（light）` 与 `[theme] 主题偏好 light 已记入 <path>`；无后端依赖，握手前后都可用 | `src/ui.rs:5164、src/ui.rs:5315、src/theme.rs:239` |

### `shell.theme.system` 「跟随系统」单选项

kind `item` · status `active` · parent `shell.theme`

- 样式：尺寸 `font_ui`、`font_weight_menu`
- 无障碍：可访问名「跟随系统」
- 同步：Linux done（§1.5 三档之一；apply_theme_choice → theme::set_scheme）
- 实现备注：默认档：不写 `color-scheme`（`Default`），深浅色完全由系统 / libadwaita 决定；系统切换时 `dark` 通知重载样式表。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 窗口存在 | 把偏好设回跟随系统（`AdwStyleManager::set_color_scheme(Default)`），`window.json` 的 `theme` 写 `system`，本项打勾 | `src/ui.rs:5247、src/ui.rs:5188` |

### `shell.theme.light` 「浅色」单选项

kind `item` · status `active` · parent `shell.theme`

- 样式：尺寸 `font_ui`、`font_weight_menu`
- 无障碍：可访问名「浅色」
- 同步：Linux done（§1.5 三档之一；--theme light 与菜单同一落点）
- 实现备注：`ForceLight`：系统是深色时也强制浅色。样式表由 `dark` 通知重载，不重建控件。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 窗口存在 | 强制浅色（`ForceLight`），`window.json` 的 `theme` 写 `light`，本项打勾；日志同上 | `src/ui.rs:5188、src/theme.rs:246` |

### `shell.theme.dark` 「深色」单选项

kind `item` · status `active` · parent `shell.theme`

- 样式：尺寸 `font_ui`、`font_weight_menu`
- 无障碍：可访问名「深色」
- 同步：Linux done（§1.5 三档之一；--theme dark 与菜单同一落点）
- 实现备注：`ForceDark`：系统是浅色时也强制深色。深色色板是浅色同一组色相的提亮版（`theme.rs` 的 `DARK_PALETTE`），不是第二套色相。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 窗口存在 | 强制深色（`ForceDark`），`window.json` 的 `theme` 写 `dark`，本项打勾；日志同上 | `src/ui.rs:5188、src/theme.rs:246` |

### `shell.density` 界面密度档（紧凑 / 舒适 / 大）

kind `container` · status `active` · parent `shell`

- 样式：槽位 `overlay`；尺寸 `font_ui`、`font_weight_menu`、`font_status`、`gap_xs`
- 无障碍：可访问名「界面密度」；Tab 菜单里三档为一组单选项，Tab 进入、↑ / ↓ 切换、Space 选择
- 同步：Linux done（隔离 X11 test_10_layout.py::test_density_shortcuts_and_saved_preference 验证快捷键升降、上下限禁用、重置和从记忆恢复。test_40_table_design.py::test_design_live_view_changes_keep_draft_and_split 验证三档切换保留设计草稿，未发结构请求。）
- 实现备注：位置：「视图 → 界面密度」的三级子菜单（紧接「深色模式」），三个 stateful `win.tier-*` 动作，当前档打勾。GMenu 没有逐项 tooltip：某档在当前工作区放不下时，条目文字追加「，放不下」，完整原因（需要 W×H、当前工作区多大）进日志 `[tier] … 不可用`；该档动作同时 `enabled=false`。换文字只能重填这一节 —— GMenu 在 append 时就把条目属性复制进模型，之后再改 MenuItem 不生效。三档的数字唯一真值是 metrics.toml（每个尺寸 / 字号 / 行高 / 图标盒都直接取当前档的写死整数，不做「基准 × 倍率」）。不做的事：不用 `Ctrl+滚轮`（滚轮在数据网格与 SQL 编辑器里已有语义）；不提供小于 100% 的档位；切档不重建标签（未提交编辑与滚动位置保留）；系统 DPI 与系统字号不乘进档位。切档后「表格区优先保留 600」是代码常量，未进 metrics。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| key Ctrl+Plus / Ctrl+KP_Add / Ctrl+= | 窗口存在 | 升一档（`win.tier-up`）。到达「大（150%）」或下一档在当前工作区放不下时，禁用该动作 | `src/ui.rs::refresh_tier_actions、src/density.rs::switch` |
| key Ctrl+minus / Ctrl+KP_Subtract | 窗口存在 | 降一档（`win.tier-down`）。已在「紧凑（100%）」或下一档在当前工作区放不下时，禁用该动作 | `src/ui.rs::refresh_tier_actions、src/density.rs::switch` |
| key Ctrl+0 | 窗口存在 | 直接切到「紧凑（100%）」（`win.tier-reset`，不是「回退一个可用档」）；已经是紧凑时该项禁用 | `src/ui.rs::refresh_tier_actions、src/density.rs::switch` |
| load | 启动 | 启动档位优先级：`--tier`（QA，取证用）→ `window.json` 的 `tier` → 紧凑（100%）；日志 `[tier] 启动档位 …（来源=默认/记忆/QA）`。已保存的档位当前放不下时**回退到下一个可用档**并记 `[tier] … 在当前工作区 … 不可用（需要 W×H），回退 …`，不静默钳到紧凑；连紧凑都放不下时保留紧凑、窗口收敛到工作区 | `src/ui.rs、src/density.rs::ensure_startup_tier、src/window_size.rs::first_available_from` |
| load | 切档成功 | 在原工作区内应用新档的样式与控件尺寸，按工作区重新计算窗口和面板的有效尺寸。保留打开的标签、草稿及面板首选设置，将新档写入 `window.json` | `src/density.rs::switch、src/shell.rs::Shell::reapply_tier、src/tabs.rs::Tabs::reapply_tier` |

### `shell.density.compact` 「紧凑（100%）」单选项

kind `item` · status `active` · parent `shell.density`

- 样式：尺寸 `font_ui`、`font_weight_menu`
- 无障碍：可访问名「紧凑（100%）」
- 同步：Linux done（§1.5 菜单入口；build_main_menu 的密度子菜单与 apply_tier_choice）
- 实现备注：当前档打勾：勾选来自 stateful action 的 state，点击后由 `refresh_tier_actions` 写回。是 `Ctrl+0` 的目标档，也是 `Ctrl+minus` 的下界。条目文字就是 `tier.label()`；放不下时由 `fill_density_section` 改成「紧凑（100%），放不下」并禁用。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 该档在当前显示器可用 | 切到紧凑档（走 shell.density 记的同一套切档流程）；已经是当前档时不重复重排并记「[tier] 已经是 compact 档（100%），不重复重排」 | `src/ui.rs:5183、src/ui.rs:5303、src/density.rs:104` |

### `shell.density.comfortable` 「舒适（125%）」单选项

kind `item` · status `active` · parent `shell.density`

- 样式：尺寸 `font_ui`、`font_weight_menu`
- 无障碍：可访问名「舒适（125%）」
- 同步：Linux done（§1.5 菜单入口、逐项禁用与「放不下」条目文字；refresh_tier_actions 与 fill_density_section）
- 实现备注：与其它两档同一组单选；本档放不下时动作 `enabled=false`（菜单里灰掉）、条目文字追加「，放不下」。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 该档在当前显示器可用 | 切到「舒适（125%）」（窗口按档位一起放大 / 收小）；目标档在当前显示器放不下时不切换、不写盘（该项此时也已禁用，条目文字为「舒适（125%），放不下」），完整原因记「[tier] … 不可用（需要 W×H）」 | `src/ui.rs:5183、src/ui.rs:5303、src/window_size.rs:230` |

### `shell.density.large` 「大（150%）」单选项

kind `item` · status `active` · parent `shell.density`

- 样式：尺寸 `font_ui`、`font_weight_menu`
- 无障碍：可访问名「大（150%）」
- 同步：Linux done（§1.5 升一档上界与菜单禁用；refresh_tier_actions 的 available 判定）
- 实现备注：本档的最小窗口最大，因此最容易被禁用：这是「不静默钳到 100%」的直接表现（菜单里灰掉 + 文字标「放不下」）。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 该档在当前显示器可用 | 切到「大（150%）」（窗口按档位一起放大 / 收小）；放不下时动作禁用、条目文字为「大（150%），放不下」，完整原因进日志；已是本档时点击不重复重排 | `src/ui.rs:5183、src/ui.rs:5303` |

### `shell.error` 错误页（握手失败 / 无工作区断开）

kind `container` · status `active` · parent `shell`

- 样式：槽位 `workspace.content`；尺寸 `font_title`、`font_status`、`gap_page`
- 无障碍：可访问名「无法连接后端」
- 同步：Linux done（test_18_unbound_query.py：Objects 单页失连回到恢复页，存续查询保留实际标题及 SQL。）
- 实现备注：同一张 StatusPage 承载两种状态：握手失败「无法连接后端」与无工作区时的「已断开连接」；有工作区时断开**不**换页（保留已加载的行并标失连）。工具条保留在错误页上方，依赖后端的命令禁用。工作区外壳已建立时，布局命令继续使用其当前状态。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 后端握手失败 | 主区域显示「无法连接后端」、安全错误说明与「重试」按钮；标题栏显示 Sqarvo，连接失败状态进入 tooltip。工具条继续呈现其可用状态 | `src/ui.rs::show_error` |
| load | 后端断开且没有普通业务标签可提供页内恢复入口 | 状态页显示断开原因与「重新连接」。标题栏显示 Sqarvo，断开状态进入 tooltip | `src/ui.rs::show_disconnected` |

### `shell.error.retry` 「重试」/「重新连接」

kind `control` · status `active` · parent `shell.error`

- 样式：尺寸 `min_target`、`font_ui`
- 无障碍：可访问名「重试」
- 同步：Linux done（test_18_unbound_query.py::test_reconnect_from_objects_only_startup：恢复入口成功重新握手并保留运行期专注状态。）
- 实现备注：同一枚按钮：握手失败页写「重试」，断开页写「重新连接」，走同一个回调。强调色 + pill 外形；点击后回到 Loading，而不是停在原地重试。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 错误页 / 断开页可见 | 回到 Loading「准备连接本地后端…」；若之前是就绪状态，工具条与菜单先回未就绪（保持后端命令禁用），然后重新握手 | `src/ui.rs:369、src/ui.rs:3786` |

### `shell.backend_failure` 后端失效恢复（「重启 Sqarvo」对话框与重启流程）

kind `container` · status `active` · parent `shell`

- 样式：槽位 `overlay`；尺寸 `min_target`、`font_ui`
- 无障碍：可访问名「Sqarvo 需要重启」
- 同步：Linux done（隔离 test_forced_service_exit_releases_capacity_and_allows_explicit_retry 核对查询工具栏入口、已有确认对话框、真实服务重启、原会话恢复与 SQL 保留。 tests/ui/linux/results/run.DmA8Fxr9/report.json：Objects 单页恢复、草稿编辑器保留、旧服务强制回收及原档案显式重连，SQL 未自动执行。）
- 实现备注：查询和数据页从现有工具栏的「重启 Sqarvo」按钮打开窗口级的恢复对话框。对话框文案不写「后端进程已退出」这类内部细节，只说「本地服务已失效」—— 进程死活不是用户能判断的事。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 点查询或数据页工具栏的「重启 Sqarvo」 | 弹 AdwAlertDialog「Sqarvo 需要重启」+「本地服务已失效，Sqarvo 无法继续读写数据库。重启本地服务会保留当前标签和 SQL 草稿。」；按钮：取消 / 查看日志 / 重启 Sqarvo（破坏性，默认取消） | `src/ui.rs:1379、src/sql_page.rs:128` |
| click | 对话框里选「重启 Sqarvo」 | 在原窗口重启本地服务并重新握手。保留已有工作区、标签、布局与编辑缓冲区；失效的会话禁用。确认退出的旧进程释放其会话额度；结果未知时保留额度。已绑定查询可在服务恢复后显式重新连接本档案。 | `src/ui.rs:1403` |
| click | 对话框里选「查看日志」 | 打开日志窗口；不重启、不改会话状态 | `src/ui.rs:1393` |

### `shell.menu.mcp` MCP

kind `item` · status `active` · parent `shell.menu`

- 样式：槽位 `menubar`
- 无障碍：可访问名「MCP」；Tab 与视图、帮助同级，位于两者之间
- 原生控件：gtk:GMenu + GSimpleAction
- 同步：Linux done（GTK 单测 mcp_management_has_a_top_level_menu_item 核对一级菜单模型；AT-SPI test_06_mcp_access.py 打开 MCP 管理页。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 主菜单可用 | 打开 MCP 管理页 | `frontend/linux/src/ui.rs、frontend/linux/src/mcp_management.rs` |

### `shell.layout` 窗口三栏布局

kind `container` · status `active` · parent `shell`

- 样式：尺寸 `workspace_target_width`、`workspace_target_height`、`panel_handle`、`panel_recovery`、`sidebar_width`、`sidebar_min`、`sidebar_max`、`inspector_width`、`inspector_min`、`inspector_max`；颜色 `window_bg_color`、`sqarvo_separator`
- 原生控件：gtk:GtkPaned
- 同步：Linux done（test_10_layout.py 自动折叠恢复、两侧拖拽及双击、偏好持久化，活动事务与未保存编辑下 gRPC 派发计数零增加；layout 单测覆盖精确阈值。test_15_refresh_regressions.py 复验同一导航选择、Objects 范围、标题和业务 RPC 计数，证据 tests/ui/linux/results/run.zZWok5oY/report.json。 tests/ui/linux/results/run.9ME2GefI/report.json 收尾用例覆盖隐藏侧栏后的焦点转移、主动隐藏后扩宽、事务与 Objects 的业务 RPC 计数。 tests/ui/linux/results/run.FlRhTuGR/report.json。 s24_mariadb_objects_probe.py 覆盖启用可选列后两侧布局入口、实际缩窗和恢复可访问区域。）
- 实现备注：左中把手以窗口底色衔接标签栏，由分隔 token 绘制居中线。首选宽度和主动显示偏好持久化。实际分配和运行期专注、优先请求及折叠历史不落盘。优先留出中央目标宽度。先缩右再隐藏右，再缩左再隐藏左。仅可见侧栏占用把手，自动恢复须满足恢复余量。主动展开自动折叠栏时给予临时优先，必要时隐藏另一侧；重新容纳两侧时恢复正常优先级。显隐即时生效，保留导航选择、Objects 范围、会话、编辑与事务。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| drag | 该侧栏及其分隔把手可见 | 调整该侧首选宽度；必要时压缩另一栏到下限，保持另一栏可见及其首选宽度。 | `src/layout.rs PanelLayout::drag` |
| double_click | 该侧栏及其分隔把手可见 | 恢复该侧默认首选宽度，按当前可用宽度重新求解。 | `src/shell.rs Shell::install_handle_gestures` |

### `shell.toolbar.layout` 导航、专注模式、信息面板

kind `control` · status `active` · parent `shell.toolbar`

- 样式：尺寸 `min_target`、`toolbar_layout_icon`、`gap_xxs`、`gap_lg`
- 无障碍：可访问名「导航 / 专注模式 / 信息面板」
- 图标：`layout.navigation`、`layout.focus`、`layout.inspector`
- 原生控件：gtk:GtkToggleButton
- 同步：Linux done（tests/ui/linux/results/run.TJeqNMo1/report.json：三档密度、无数据库连接仍可用、临时优先、专注和布局零 RPC；tests/ui/linux/results/run.cmSUm8oW/report.json：Compact 的三枚布局按钮。 tests/ui/linux/results/run.kEQx6EUw/report.json：两种语言、三档密度均可访问五个关键入口。）
- 实现备注：主工具栏最右侧的三个图标按钮依次为导航、专注模式、信息面板；工作区外壳建立后可用，与数据库连接无关。选中态沿用原生平面切换按钮的中性底色，与新建查询同系。按下状态来自实际可见侧栏或专注状态。空间不足、专注覆盖与可主动显示状态各有工具提示。专注期间点击任一侧栏按钮退出专注并请求显示该栏。按钮调用 shell.layout 的既有布局命令及临时优先求解。

### `shell.menu.reset_layout` 视图 → 重置布局

kind `control` · status `active` · parent `shell.menu`

- 无障碍：可访问名「重置布局」
- 同步：Linux done（test_10_layout.py 通过菜单绑定的 win.reset-layout 恢复偏好和运行状态，保留窗口、密度、主题和语言。 tests/ui/linux/results/run.9ME2GefI/report.json）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 工作区外壳存在 | 恢复两侧栏默认首选宽度和主动显示，清除专注、临时优先和自动折叠历史，以现有窗口宽度重新求解。 | `src/ui.rs win.reset-layout` |

### `shell.menu.open_sql_file` 文件 → 打开 SQL 文件…

kind `item` · status `active` · parent `shell.menu`

- 无障碍：可访问名「打开 SQL 文件…」；Tab 在文件菜单内用方向键选择，Enter 打开
- 原生控件：gtk:GMenuItem → GtkFileDialog
- 同步：Linux done（用例 tests/ui/linux/test_49_sql_files.py 验证通过窗口动作打开原生选择器，载入编辑器且不会执行。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 工作区已就绪 | 用原生文件选择器选择本机 .sql 文件，后台读取 UTF-8（允许 BOM，最大 1 MiB），在新建的未绑定编辑器中打开。取消或文件无效时不创建标签。 | `src/ui/sql_files.rs::choose` |

### `shell.menu.run_sql_file` 文件 → 运行 SQL 文件…

kind `item` · status `active` · parent `shell.menu`

- 无障碍：可访问名「运行 SQL 文件…」；Tab 在文件菜单内用方向键选择，Enter 打开
- 原生控件：gtk:GMenuItem → GtkFileDialog
- 同步：Linux done（用例 tests/ui/linux/test_49_sql_files.py 验证选定目标、确认并遇错停止。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 工作区已就绪 | 按当前导航或工作区绑定捕获可用的数据库，打开原生文件选择器；缺少目标时提示先选数据库。成功读取后展示目标确认框。 | `src/ui/sql_files.rs::choose` |

### `shell.menu.run_sql_file.confirm` 运行 SQL 文件确认

kind `control` · status `active` · parent `shell.menu.run_sql_file`

- 样式：槽位 `dialogs`
- 无障碍：可访问名「运行 SQL 文件？」；Tab 默认取消，Tab 切到运行，Escape 取消
- 原生控件：gtk:AdwAlertDialog
- 同步：Linux done（用例 tests/ui/linux/test_49_sql_files.py 与 v04_mariadb_sql_files_probe.py 覆盖确认、取消确认和自身导出恢复。后端 query_execute_ownership 并发用例覆盖运行、取消结算及退役等待期间保存其他档案。 临时组合的 PostgreSQL 16.16 与 18.7 隔离 test_peer_sql_file_uses_the_confirmed_physical_database 核对确认的第二库、脚本内 current_database() 守卫和完成状态。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 已读取有效 SQL 文件和捕获目标连接及数据库 | 展示文件、连接、数据库、结果行丢弃及写入和部分执行风险。确认后创建独立查询会话。PostgreSQL 建连按捕获的档案与修订绑定 PROFILE，并核对实际 Database。后端在执行租约内复核实际默认库，在共享档案锁内复核原档案修订并派发，入队后即可保存其他档案。对象树或活动标签切换不重定向。取消、上下文核实失败时不执行。 | `src/ui/sql_files.rs::confirm、src/tabs/sql_files.rs::TabSet::dispatch_sql_file` |

## 启动态外壳（`startup`）

握手期间的 Loading 页，以及握手成功后、还没有连接数据库时的六区域外壳：侧栏是与连接态同一个对象树（全部「未连接」）、主区域是固定 Objects 页的空态、信息面板常驻留白、状态栏写「未连接」。这里登记的是「启动态」这一档表面，不重复登记表结构。

| 组件 | 名称 | kind | 状态 | Linux |
|---|---|---|---|---|
| `startup` | 启动态外壳 | area | active | done |
| `startup.loading` | 　Loading 页（标题 + 握手阶段文案 + 居中 spinner） | container | active | done |
| `startup.loading.spinner` | 　　加载 spinner | control | active | done |
| `startup.loading.stage` | 　　握手阶段文案 | control | active | done |
| `startup.workspace` | 　启动态工作区外壳（侧栏 + Objects + 信息面板 + 状态栏） | container | active | done |

### `startup` 启动态外壳

kind `area` · status `active`

- 样式：槽位 `startup`；尺寸 `sidebar_width`、`inspector_width`、`status_height`
- 同步：Linux done（tests/ui/linux/results/run.TJeqNMo1/report.json：后端握手后的工作区外壳、导航空态、无绑定查询。）
- 实现备注：握手成功后工作区外壳挂载同一套 Shell、对象树、固定 Objects 和信息面板。首个数据库连接更新已有实例。后端诊断信息（版本、协议、PID 和端点文件）在关于对话框。启动阶段先挂标题栏、工具条和页面槽位。在页面槽位显示 Loading、后端握手、再挂工作区。状态文案留在 Loading 页面及标题栏 tooltip。

### `startup.loading` Loading 页（标题 + 握手阶段文案 + 居中 spinner）

kind `container` · status `active` · parent `startup`

- 样式：槽位 `startup`；尺寸 `spinner_px`、`gap_xl`
- 同步：Linux done（test_01_startup.py::test_startup_readiness 与 test_18_unbound_query.py::test_reconnect_from_objects_only_startup：启动和重新握手由同一入口恢复，业务入口在未就绪时禁用。）
- 实现备注：AdwStatusPage：标题「正在连接后端」，说明行 = 当前握手阶段文案，子控件是 spinner（居中、上方留 gap_xl）。页面只占窗口的页面槽位：Loading 期间侧栏、标签条、信息面板、状态栏都还不存在（窗口根是 headerbar + 主工具条 + 页面槽位）。窗口标题和启动状态 tooltip 归 shell 的标题组件，本区不登记；后端握手失败后的错误页同样归 shell。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 应用启动 / 重新握手（worker 尚未回报 Connected） | 页面槽位换成居中 StatusPage：标题「正在连接后端」、说明行写当前阶段文案、spinner 同时开始旋转；主工具条已挂载，依赖后端的入口在握手前禁用 | `src/ui.rs::show_loading` |

### `startup.loading.spinner` 加载 spinner

kind `control` · status `active` · parent `startup.loading`

- 样式：尺寸 `spinner_px`
- 无障碍：可访问名「正在连接后端」
- 同步：Linux done（隔离 X11 test_01_startup.py::test_handshake_stage_and_about 读取名为「正在连接后端」的原生 progress bar，断言忙碌及握手成功后退出加载页。）
- 实现备注：GtkSpinner：边长取 spinner_px（请求值，由 GTK 决定实际绘制），构造后立即 start()。阶段推进时 show_loading 重新创建 StatusPage 与原生 spinner，并在呈现前启动它。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | Loading 页出现 | 加载页呈现时原生 spinner 已启动，可访问名称是「正在连接后端」，状态为忙碌。握手结束后移除加载指示 | `src/ui.rs::show_loading、src/ui.rs::show_startup_workspace` |

### `startup.loading.stage` 握手阶段文案

kind `control` · status `active` · parent `startup.loading`

- 无障碍：可访问名「握手阶段」
- 同步：Linux done（隔离 X11 test_01_startup.py::test_handshake_stage_and_about 暂缓真实伴生进程发布端点，读取等待阶段本地化文案，并断言握手完成后进入可连接的工作区。）
- 实现备注：阶段文案是六条固定原文，由后端 supervisor 的握手阶段枚举给；worker 以 Event::Stage 只推枚举本身，界面在显示边界按「枚举 → l10n catalog key」映射取文案（#199，ADR 0031）：中文仍是逐字节不变的六条原文，界面不拼接；英文界面显示 startup.stage_* 的对应译文。六条原文（`l10n/startup.toml` key `startup.stage_*`）：「读取端点描述文件…」「校验协议版本与后端进程…」「启动后端进程 sqarvo-backend…」「等待后端就绪（最多 10 秒）…」「建立 gRPC 通道并附带本地会话 token…」「调用 SystemService.GetVersion 核对版本…」。说明行不总是阶段原文：show_loading 的说明还有三条调用方给的固定文案（同样进 catalog）——首帧 / 重新握手「准备连接本地后端…」（startup.desc_preparing）、重启「正在重启 Sqarvo…」（startup.desc_restarting）、关窗前「正在停止后端并清理端点文件…」（startup.desc_stopping）；标题恒为「正在连接后端」（startup.loading_title），界面只换说明行。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 收到 Event::Stage（握手推进） | 说明行改写为当前语言的阶段文案（zh = 六条原文之一，界面不拼接）；只有文本变化，不出现进度百分比、不加按钮、不改标题 | `src/backend/supervisor.rs::Stage::message、src/ui.rs::show_loading` |

### `startup.workspace` 启动态工作区外壳（侧栏 + Objects + 信息面板 + 状态栏）

kind `container` · status `active` · parent `startup`

- 样式：槽位 `startup`；尺寸 `sidebar_width`、`inspector_width`、`status_height`、`tab_strip_height`
- 同步：Linux done（test_01_startup.py、test_02_connection.py：启动态和首次连接后的常驻 MCP 与无 SQL 占位。）
- 实现备注：握手成功即整体替换 Loading，不再停在旧版诊断页；窗口标题为 `Sqarvo` 且副标题为空（标题归 shell 区）。侧栏是与连接态同一个对象树（同一份连接注册表）：启动态所有连接都处于「未连接」，点一下即按保存的凭据连接（行级语义见 object_tree 区）。握手完成创建一个 Workspace、TabSet 和 Shell；首次数据库连接更新同一实例。保留布局、标签顺序、活动页和草稿的未绑定状态。握手完成后可从标签行、工具条、菜单和快捷键新建草稿。主区域落地就是固定 Objects 页的空态：标题「没有选中对象」，说明「从左侧选择一个连接开始：双击一条已保存的连接即可连接。」。页面本体（页签、三列表格、状态行）与这一档文案已由 objects_page 区登记（objects_page.tab / objects_page.empty），本区保证无普通标签时显示这一页。由 TabSet 建立单个固定 Objects 页，首次连接保留这一页。信息面板是同一套外壳：未选中对象时内容区留白；选中一条已保存的连接时按 inspector 区显示连接卡片，只是没有服务端版本 / 延迟两行（未连接时省略）。启动态没有表标签，全局状态栏显示常驻 MCP 访问状态。中央操作行继续禁用行操作，并说明「未连接：从左侧选择一个连接开始」。共享连接档案加载失败时，导航可见则在导航提示，导航隐藏则用窗口提示说明失败。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 握手成功（Event::Connected） | 外壳落地：侧栏换成对象树（已保存连接全部「未连接」）、主区域放固定 Objects 页、信息面板按布局状态显隐，未选中对象时内容区留白、全局状态栏仅显示 MCP 访问状态；连上数据库前不存在表标签 | `src/ui.rs::show_startup_workspace` |
| load | 主工具条是窗口级控件（不随外壳重建） | 握手后可连接或新建未绑定查询；分类需要可用数据库目标。三个布局按钮随工作区可用 | `src/ui.rs::show_startup_workspace、src/shell.rs::Toolbar::set_backend_ready` |
| load | 连接注册表为空（没有已保存的连接） | 侧栏不列行，显示状态页：标题「还没有保存的连接」，说明「用工具条的「连接」保存一条连接。保存后可在导航中找到它。」；树状态行写「连接注册表为空」。树本体与行模板不在本区重复登记，本条目只记启动态会看到什么 | `src/tree.rs:1520、src/tree.rs:3179` |
| load | 后端已握手但没有可用浏览目标 | 可适用的分类入口保持禁用，tooltip 说明需要选择数据库或 Schema | `src/shell.rs::Toolbar::update_buttons` |

## 状态栏（`status_bar`）

窗口底部为全宽状态栏，中央操作行承载行操作和分页。读数与可用性跟随当前标签。

| 组件 | 名称 | kind | 状态 | Linux |
|---|---|---|---|---|
| `status_bar` | 状态栏 | area | active | done |
| `status_bar.gutter` | 　左边沟（分栏线左侧整块） | container | removed | 已清 |
| `status_bar.row1` | 　工作区底栏（行操作 · 读数 · 单行详情 · 分页） | container | active | done |
| `status_bar.row1.ops` | 　　行操作按钮组 | container | active | done |
| `status_bar.row1.ops.add` | 　　　新增行 | control | active | done |
| `status_bar.row1.ops.delete` | 　　　删除行 | control | active | done |
| `status_bar.row1.ops.apply` | 　　　应用更改 | control | active | done |
| `status_bar.row1.ops.undo` | 　　　撤销最近一次更改 | control | active | done |
| `status_bar.row1.ops.discard` | 　　　放弃全部更改 | control | active | done |
| `status_bar.row1.ops.discard.confirmation` | 　　　　放弃全部本地更改确认 | container | active | done |
| `status_bar.row1.ops.refresh` | 　　　刷新当前页 | control | active | done |
| `status_bar.row1.ops.cancel` | 　　　停止（表提交或 SQL 查询） | control | active | done |
| `status_bar.row1.ops.more` | 　　　更多行操作 | control | active | done |
| `status_bar.row1.position` | 　　当前实际行范围与总数 | control | active | done |
| `status_bar.row1.selected` | 　　选择读数 | control | active | done |
| `status_bar.row1.detail_toggle` | 　　展示形式切换（按行浏览 / 字段 · 值） | control | active | done |
| `status_bar.row1.pager` | 　　分页器（首页 / 上页 / 只读页码 / 下页 / 末页） | container | active | done |
| `status_bar.row1.pager.first` | 　　　首页 | control | active | done |
| `status_bar.row1.pager.previous` | 　　　上一页 | control | active | done |
| `status_bar.row1.pager.next` | 　　　下一页 | control | active | done |
| `status_bar.row1.pager.last` | 　　　末页 | control | active | done |
| `status_bar.row1.pager.summary` | 　　　只读页码摘要 | control | active | done |
| `status_bar.row2` | 　全局状态行（SQL 摘要 · Last Refresh · MCP） | container | active | done |
| `status_bar.row2.sql` | 　　SQL 摘要（左段） | control | active | done |
| `status_bar.row2.last_refresh` | 　　Last Refresh（右段） | control | active | done |
| `status_bar.row2.session` | 　　空态摘要（连接名 / 驱动数 / 会话数） | control | removed | 已清 |

### `status_bar` 状态栏

kind `area` · status `active`

- 样式：尺寸 `status_height`、`row_height_tree`；颜色 `sqarvo_separator`、`sqarvo_status_fg`、`window_fg_color`
- 同步：Linux done（test_10_layout.py、test_26_data_page_bottom_toolbar.py：中央操作、分页及状态跟随活动页。）
- 实现备注：全宽贴窗口底部，含当前工作区的 SQL 摘要、最近成功读取时间及 MCP 访问状态。行操作和分页属于中央工作区，保留原有控件与命令。导航搜索及反馈归 object_tree.search。

### `status_bar.gutter` 左边沟（分栏线左侧整块）

kind `container` · status `removed` · parent `status_bar`

- 同步：Linux removed（Shell::mount_search 将原搜索控件挂到导航顶部。）

### `status_bar.row1` 工作区底栏（行操作 · 读数 · 单行详情 · 分页）

kind `container` · status `active` · parent `status_bar`

- 样式：槽位 `workspace.content`；尺寸 `table_bottom_height`、`table_bottom_padding`、`table_bottom_item_gap`、`table_bottom_group_gap`
- 同步：Linux done（test_43_design_chrome.py 验证设计标签隐藏中央操作行，切回数据页、SQL 与 Objects 时原有入口恢复。历史三档表数据功能证据见 tests/ui/linux/results/run.fVuUB5po/report.json。）
- 实现备注：中央工作区底部单行。左侧为行操作，右侧依次为范围与总数、选择读数、单行详情、分页。按中央区实际分配先收纳范围与总数，再收纳选择读数；仍不足时启用更多行操作。表结构设计标签活跃时隐藏中央操作行。切回数据页、查询或 Objects 时恢复该页适用的操作。全局状态行独立保留。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 中央工作区宽度或当前密度变化 | 保持应用、停止、单行详情与分页的直接入口，读数收纳时在页码的提示与无障碍说明保留全文。 | `src/shell/workspace_operations.rs::reflow` |

### `status_bar.row1.ops` 行操作按钮组

kind `container` · status `active` · parent `status_bar.row1`

- 样式：尺寸 `table_bottom_button`、`table_bottom_icon`、`table_bottom_item_gap`、`table_bottom_group_gap`；颜色 `sqarvo_status_fg`、`sqarvo_brand_soft`、`sqarvo_brand_on_soft`、`warning_color`
- 同步：Linux done（S23 最终 release 隔离功能用例 tests/ui/linux/results/run.nnIvHhIv/report.json，11 项通过。真实键鼠、草稿、续拉、确认、零写入及独立 SQLite 回读。 原生 GTK 三档收纳复用 RowOp，命令及读数跟随标签。tests/ui/linux/results/run.BMEb1oFj/runner.log；tests/ui/linux/results/run.fVuUB5po/report.json S15-R1：七枚直接与 More 图标的 GTK 资源名、GResource URI、symbolic 标识以及命令分派通过。tests/ui/linux/results/run.zNbgzwkp/runner.log。tests/ui/linux/results/run.CBrTYHG4/report.json 三档均解析到七枚正式 GResource symbolic 图标，More 操作分派通过。tests/ui/linux/results/run.WAfTGHYJ/runner.log。三档窄窗口控件可达与详情切换通过。tests/ui/linux/results/run.XIcqUXic/report.json）
- 实现备注：表标签按 2 / 3 / 2 分组：新增、删除 / 应用、撤销、全部放弃 / 刷新、停止。组间用自然留白。应用可用时使用主题品牌强调，停止可用时用警示 token 强调。禁用保留名称并提供原因。直接按钮与更多条目读取同一 S15-R1 v2 symbolic 图标，分派同一 RowOp，读活动标签快照。v2 使用正式闭合填充轮廓，修正 GTK symbolic 对旧开放描边的渲染偏差。Linux 让原生布局按 table_bottom_icon 的自然尺寸居中分配图标，避免舒适档在 table_bottom_button 内绘制时产生半像素偏移。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | Objects 或未绑定工作区 | 禁用行操作，提供当前状态原因。 | `src/shell/workspace_operations.rs::apply_shared` |
| load | 查询标签 | 查询标签对当前网格提供行操作、选中数与 Field/Value 切换。续读期间按行身份允许本地编辑，等待显式 Apply。查询结果不显示传统分页器。 | `src/sql_page.rs::SqlPage::row_ops` |

### `status_bar.row1.ops.add` 新增行

kind `control` · status `active` · parent `status_bar.row1.ops`

- 样式：尺寸 `table_bottom_button`、`table_bottom_icon`
- 无障碍：可访问名「新增行：在当前表末尾新增一行」；Tab 按当前直接按钮顺序，或经更多行操作到达
- 图标：`action.add`
- 同步：Linux done（实际新增本地草稿，未确认输入期间禁用新增。tests/ui/linux/results/run.fVuUB5po/report.json；tests/ui/linux/results/run.xqdLSFiJ/report.json S15-R1：Add Row 控件解析 sqarvo-data-add-row-symbolic，直接与 More 同源。tests/ui/linux/results/run.zNbgzwkp/runner.log S15-R1：单页满 500 行时新增草稿后直接双击即可编辑，空表及事务内撤销通过。tests/ui/linux/results/run.Sv5FGjgX/report.json 隔离 GTK settlement_blocks_row_actions_until_a_fresh_browse 用重读错误回调验证新增禁用，并核对重读后恢复。）
- 实现备注：表页只保留一行新增草稿。事务边界使旧页的写入资格失效时，新增等待成功重读；重读失败后提示刷新当前页。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 可编辑且无在途操作、未确认输入或新行草稿 | 新增一行本地草稿。表格视图自动滚动，使页尾草稿行完整可见，逐格编辑后可应用。 | `src/data_page.rs::begin_insert` |

### `status_bar.row1.ops.delete` 删除行

kind `control` · status `active` · parent `status_bar.row1.ops`

- 样式：尺寸 `table_bottom_button`、`table_bottom_icon`
- 无障碍：可访问名「删除选中行：标记为待删除（提交前可撤销）」；Tab 按当前直接按钮顺序，或经更多行操作到达
- 图标：`action.delete`
- 同步：Linux done（真实 Rows 按钮标删、Apply 风险确认和批次取消；Cells 禁用。tests/ui/linux/results/run.fVuUB5po/report.json；tests/ui/linux/results/run.xqdLSFiJ/report.json S15-R1：Delete Rows 控件解析 sqarvo-data-delete-rows-symbolic，标删及下游批次回归通过。tests/ui/linux/results/run.zNbgzwkp/runner.log。tests/ui/linux/results/run.CBrTYHG4/report.json SQL Server 临时库回读不完整回归验证行号选择后的删除按钮禁用和可访问性描述。 PostgreSQL 长字段与 MySQL 触发器改键的隔离浏览探针核对刷新提示及已确认键的删除。）
- 实现备注：与行菜单和共享删除命令使用同一判定。MySQL、PostgreSQL 或 SQL Server 选中行已提交且缺少完整回读时，按钮禁用提示刷新当前页。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 可编辑且明确选中可删除的整行，无在途操作或未确认输入 | 批量标记待删除，可一次撤销。 | `src/data_page.rs::delete_selected_row` |

### `status_bar.row1.ops.apply` 应用更改

kind `control` · status `active` · parent `status_bar.row1.ops`

- 样式：尺寸 `table_bottom_button`、`table_bottom_icon`
- 无障碍：可访问名「应用更改」；Tab 按当前直接按钮顺序，或经更多行操作到达
- 图标：`action.apply`
- 同步：Linux done（真实 SQLite 行变更、风险确认默认取消以及批次在途时 Apply 禁用。tests/ui/linux/results/run.fVuUB5po/report.json S15-R1：Apply Changes 控件解析 sqarvo-data-apply-changes-symbolic，提交与风险确认回归通过。tests/ui/linux/results/run.zNbgzwkp/runner.log。tests/ui/linux/results/run.CBrTYHG4/report.json 混合提交确认框说明新增失败时保留待删草稿，SQLite 查询确认失败后原数据保留。独立删除确认与在途取消通过。tests/ui/linux/results/run.UekT3ERw/report.json。S16-R2 真实 MariaDB 外部撤权后 Apply 收到 mariadb.permission_denied，两条草稿保留，独立管理会话回读原值及零审计。tests/ui/linux/results/run.aG5ujgfz/report.json Q1 隔离 test_48_dispatch_settlement.py 核对独立 SQLite 回读一行，切换标签、再按提交和重连后始终只记录一次 InsertRows。 隔离 q1_mariadb_dispatch_probe.py 核对代理截获 MariaDB 的 COMMIT OK 后，真实断连冻结草稿，独立连接回读一行且只派发一次 InsertRows。 隔离 q1_mariadb_dispatch_probe.py 组合后端实际返回 mariadb.transaction_lost，草稿保留且 Ctrl+S、关闭保存都不能重派发。独立 MariaDB 回读一行。 V08 隔离 test_v08_inline_focus.py 用状态栏应用操作核对表页和查询结果的活动输入校验、零写入保护、修正后单次写入及独立 SQLite 回读。见 tests/ui/linux/results/run.tLFI2pkf/report.json。 最终导航复验见 tests/ui/linux/results/run.C72y90eY/report.json。）
- 实现备注：提交中与取消中禁用，提示显示待应用项数。新增行的写入回执无法确认时保留草稿，禁用再次应用。连接恢复和切换标签都不会重新派发该草稿。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 有可应用的草稿或活动格内输入，无完整编辑弹层、在途操作或写入结果未确认状态 | 先校验并暂存活动格内输入。校验失败保留输入并显示原因，整次应用停止。随后按服务端实际权限应用到当前数据库会话，保留显式事务。权限拒绝显示真实错误，保留尚未成功应用的草稿。任意删除、超过风险阈值或服务端要求时确认，默认取消。确认框含新增时说明先提交新增行，新增失败则本次编辑和删除留在草稿中。 | `src/data_page.rs::on_commit_clicked` |

### `status_bar.row1.ops.undo` 撤销最近一次更改

kind `control` · status `active` · parent `status_bar.row1.ops`

- 样式：尺寸 `table_bottom_button`、`table_bottom_icon`
- 无障碍：可访问名「撤销最近一次更改」；Tab 按当前直接按钮顺序，或经更多行操作到达
- 图标：`action.undo`
- 同步：Linux done（最近一次更改和多格粘贴可用底栏按钮及 Ctrl+Z 一次恢复，数据库未写入。tests/ui/linux/results/run.xqdLSFiJ/report.json S15-R1：Undo Last Change 控件解析 sqarvo-data-undo-change-symbolic，上一笔撤销通过。tests/ui/linux/results/run.zNbgzwkp/runner.log。tests/ui/linux/results/run.CBrTYHG4/report.json）
- 实现备注：使用表页已有历史与可用性谓词。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 有当前表页有效的本地撤销历史，无未确认输入或冲突在途 | 与 Ctrl+Z 同源，撤销最近一笔操作，整批粘贴一次恢复，无确认。 | `src/data_page.rs::undo_local` |

### `status_bar.row1.ops.discard` 放弃全部更改

kind `control` · status `active` · parent `status_bar.row1.ops`

- 样式：尺寸 `table_bottom_button`、`table_bottom_icon`
- 无障碍：可访问名「放弃全部更改」；Tab 按当前直接按钮顺序，或经更多行操作到达
- 图标：`action.discard`
- 同步：Linux done（X16.2：清除本地输入、标删及新增草稿并保留显式事务；SQLite 回读。tests/ui/linux/results/run.fVuUB5po/report.json S15-R1：Discard All Changes 控件解析 sqarvo-data-discard-all-symbolic，More 分派及对话框回归通过。tests/ui/linux/results/run.zNbgzwkp/runner.log。tests/ui/linux/results/run.CBrTYHG4/report.json）
- 实现备注：关闭工作区使用自己的关闭确认。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 有本地编辑、标删、新行或未确认输入，且无在途操作 | 显示默认取消的确认框。确认清除本地草稿、输入及历史，保留已应用的数据库更改及当前显式事务。 | `src/data_page.rs::confirm_discard` |

### `status_bar.row1.ops.discard.confirmation` 放弃全部本地更改确认

kind `container` · status `active` · parent `status_bar.row1.ops.discard`

- 无障碍：可访问名「放弃全部本地更改？」
- 同步：Linux done（S23 最终 release 隔离功能用例 tests/ui/linux/results/run.nnIvHhIv/report.json，11 项通过。真实键鼠、草稿、续拉、确认、零写入及独立 SQLite 回读。 原生对话框默认取消保留原缓冲，显式确认执行放弃，事务仍可回滚。tests/ui/linux/results/run.fVuUB5po/report.json）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 表页或查询结果存在可放弃的本地更改 | 取消为默认与关闭响应，原样保留编辑。确认仅丢弃当前表页或结果的本地更改和历史，保留已应用的会话更改与事务。 | `src/data_page.rs::confirm_discard_all` |

### `status_bar.row1.ops.refresh` 刷新当前页

kind `control` · status `active` · parent `status_bar.row1.ops`

- 样式：尺寸 `table_bottom_button`、`table_bottom_icon`
- 无障碍：可访问名「刷新当前页」；Tab 按当前直接按钮顺序，或经更多行操作到达
- 图标：`action.refresh`
- 同步：Linux done（底栏和 F5 在第二、第三页读取当前偏移，核对实际 Filter/Sort、失败与回退、列显隐及手动宽度。tests/ui/linux/results/run.fVuUB5po/report.json；tests/ui/linux/results/run.G9udmaLT/report.json S15-R1：Refresh Current Page 控件解析 sqarvo-data-refresh-page-symbolic，当前页读和失败恢复回归通过。tests/ui/linux/results/run.zNbgzwkp/runner.log。tests/ui/linux/results/run.CBrTYHG4/report.json。S31 隔离 test_26_data_page_bottom_toolbar.py::test_current_page_and_exact_fallback 实际 SQLite 独占锁中保留第 2 页和详情、禁用新增，锁释放后 F5 在原偏移读取独立写入的新值，截短数据后按精确总行数最多回退一次。tests/ui/linux/results/run.bPv77XHs/report.json Q1 隔离 test_48_dispatch_settlement.py 核对明确放弃草稿后刷新回读已提交行，恢复编辑且 InsertRows 仍只有一次。）
- 实现备注：F5 沿用 Inspector 联动；底栏只读取当前数据页。首次打开及事务结束后的重读为独立入口。写入结果未确认时，先核对数据库并明确放弃本地草稿。有效会话可刷新，成功读回后恢复编辑。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 表已绑定，状态安全且无正在处理的输入、草稿或冲突请求 | 重读当前有效偏移，保留已应用筛选排序与每页大小、显隐及手动列宽。成功后清旧选区和详情并回页顶；失败保留上次有效页。SQLite 读锁冲突时保留当前页和选区，重试验证同一偏移的结构和数据。在重新核验前禁用编辑。已知结构变化时读取当前结构。 | `src/data_page.rs::refresh_current_page` |

### `status_bar.row1.ops.cancel` 停止（表提交或 SQL 查询）

kind `control` · status `active` · parent `status_bar.row1.ops`

- 样式：尺寸 `table_bottom_button`、`table_bottom_icon`
- 无障碍：可访问名「停止 / 取消当前查询（Esc）」；Tab 按当前直接按钮顺序，或经更多行操作到达
- 图标：`action.cancel`
- 同步：Linux done（真实 SQLite 批次重复 Stop 只发一次取消，回读触发器和目标行确认回滚；SQL Stop 和 Esc 获终态。tests/ui/linux/results/run.fVuUB5po/report.json S15-R1：Stop 控件解析 sqarvo-data-stop-symbolic，SQLite 批次和 SQL 取消回归通过。tests/ui/linux/results/run.zNbgzwkp/runner.log。tests/ui/linux/results/run.CBrTYHG4/report.json S21 test_26_data_page_bottom_toolbar.py 与 test_31_sql_cancel.py 核对表数据与查询取消各自目标、实库回执与去重。）
- 实现备注：表页在途取消入口为停止，Apply 保持应用语义。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 表页存在可取消的提交批次，或查询在当前标签执行中 | 表页请求取消当前批次，等待真实终态；取消中禁用，重复停止幂等。查询页与工具栏 Stop、Esc 共用查询取消。取消中禁用，等待该轮次的实际回执。 | `src/data_page.rs::request_cancel_submit、src/sql_page.rs::SqlPage::request_cancel` |

### `status_bar.row1.ops.more` 更多行操作

kind `control` · status `active` · parent `status_bar.row1.ops`

- 样式：尺寸 `table_bottom_button`、`table_bottom_icon`
- 无障碍：可访问名「更多行操作」；Tab 经行操作组到达，展开后可访问各条目
- 图标：`tree.more`
- 同步：Linux done（隔离 GTK 三档核对读数先收起，More 中丢弃命令可用且复用原 RowOp，宽度恢复后回到直接按钮。tests/ui/linux/results/run.BMEb1oFj/runner.log S15-R1：所有收纳入口取与直接按钮相同的资源并按原 RowOp 分派。tests/ui/linux/results/run.zNbgzwkp/runner.log）
- 实现备注：依次将全部放弃、撤销、刷新、删除和新增收入原生弹层，按需要收纳。收纳条目使用与直接按钮相同的 S15-R1 v2 symbolic 图标。同一动作只有一个可见入口，展开期间保持条目，收起后按当前分配重新计算。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 已收纳低频按钮 | 展示被收纳命令，并沿用当前标签的同一可用性、名称及原因。 | `src/shell/workspace_operations.rs::reflow` |

### `status_bar.row1.position` 当前实际行范围与总数

kind `control` · status `active` · parent `status_bar.row1`

- 样式：尺寸 `font_status`、`table_bottom_group_gap`
- 无障碍：可访问名「当前实际行范围与总数」
- 同步：Linux done（第二页范围与总数一次呈现或进入摘要说明，新增草稿不计入，精确空表未编造区间。tests/ui/linux/results/run.fVuUB5po/report.json）
- 实现备注：范围使用已读数据库行数和有效偏移，不包含新增草稿。总数来源可能为精确、估计或未知，空页不构造行范围。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 活动表页已经成功读取 | 显示范围与总数；空间不足时并入页码摘要的 Tooltip 和无障碍说明。 | `src/shell/workspace_operations.rs::apply_table` |

### `status_bar.row1.selected` 选择读数

kind `control` · status `active` · parent `status_bar.row1`

- 样式：尺寸 `font_status`、`table_bottom_group_gap`
- 无障碍：可访问名「已选中 N 行 / 已选中 N 个单元格 / 第 N 行」
- 同步：Linux done（选择模式、数量、无选和双标签隔离经 AT-SPI 验证。tests/ui/linux/results/run.xqdLSFiJ/report.json）
- 实现备注：Cells 与 Rows 数量互斥，无选择时隐藏，详情可读真实结果行号。范围与总数收纳后仍不足时，选择读数合并到页码提示及无障碍说明。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 当前表标签有选区 | 按当前标签快照更新，切换后显示该标签自身的模式与数量。 | `src/shell/workspace_operations.rs::apply_table` |

### `status_bar.row1.detail_toggle` 展示形式切换（按行浏览 / 字段 · 值）

kind `control` · status `active` · parent `status_bar.row1`

- 样式：尺寸 `table_bottom_button`、`table_bottom_icon`
- 无障碍：可访问名「只看选中行 / 显示所有行」；Tab 在行操作组之后、分页器之前
- 图标：`view.detail_toggle`
- 同步：Linux done（S15-R5 隔离 GTK detail_toggle_keeps_the_symbolic_resource_for_each_density 核对三档独立 GResource URI、同一切换控件和两种 Tooltip。tests/ui/linux/results/run.LzbPGtwU/runner.log。隔离 UI 实测三档切换、跨标签独立、只读详情、失败保留和成功刷新复位、全部列隐藏时往返及零重新浏览。tests/ui/linux/results/run.ok5VuZJ8/report.json）
- 实现备注：详情活动态及文案来自当前表页快照；窄窗口保留直接入口。Linux 同一切换按钮的两种状态共用 view.detail_toggle。切档按 table_bottom_icon 选用原生 symbolic 资源，沿用底栏行操作的整数定位。按下态和提示区分当前模式与返回操作。只读页仍可查看，未确认编辑按现有输入保护规则处理。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 选区可解析有效目标，或详情已打开 | 在当前表标签的网格与字段／值视图间切换，保留有效选区与本地草稿。 | `src/data_page.rs::toggle_detail_view` |
| load | 成功重读、换表、清选或旧目标失效 | 回到网格，更新同一切换入口。 | `src/data_page/selection.rs::sync_selection_detail` |

### `status_bar.row1.pager` 分页器（首页 / 上页 / 只读页码 / 下页 / 末页）

kind `container` · status `active` · parent `status_bar.row1`

- 样式：尺寸 `table_bottom_button`、`table_bottom_icon`、`table_bottom_item_gap`、`pager_font`
- 同步：Linux done（GTK 控件顺序正确，真实 SQLite 和 MariaDB 页面及状态守卫通过。tests/ui/linux/results/run.BMEb1oFj/runner.log；tests/ui/linux/results/run.fVuUB5po/report.json；tests/ui/linux/results/run.5tRI2qsn/report.json）
- 实现备注：顺序：首页、上一页、只读页码、下一页、末页。无任意页码跳转。真实 has_more 决定下一页；末页仅能由精确总数定位。无表页时保留禁用按钮并隐藏摘要。主动刷新遇到最新精确总数确认越界时最多回退一次；估计或未知总数不增加计数或试探。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 浏览请求尚在途或未确认输入、草稿、失败事务、断连 | 禁用危险导航。页码保持上一有效响应；失败允许在安全状态下重试。 | `src/data_page.rs::status_snapshot` |

### `status_bar.row1.pager.first` 首页

kind `control` · status `active` · parent `status_bar.row1.pager`

- 样式：尺寸 `table_bottom_button`、`table_bottom_icon`
- 无障碍：可访问名「首页（offset = 0）」；Tab 在分页器内按顺序到达
- 图标：`pager.first`
- 同步：Linux done（有效偏移的首页入口可访问；已回首页时禁用，实测 SQLite 当前页回退。tests/ui/linux/results/run.fVuUB5po/report.json；PagerState 单测。）
- 实现备注：无安全目标时保留按钮并说明禁用原因。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 当前有效页偏移大于零，且状态允许翻页 | 请求偏移零，沿用已应用的筛选排序与每页大小。 | `src/data_page.rs::navigate` |

### `status_bar.row1.pager.previous` 上一页

kind `control` · status `active` · parent `status_bar.row1.pager`

- 样式：尺寸 `table_bottom_button`、`table_bottom_icon`
- 无障碍：可访问名「上一页」；Tab 在分页器内按顺序到达
- 图标：`pager.previous`
- 同步：Linux done（MariaDB 估计总数下当前页空，按上一页恢复到真实首行。tests/ui/linux/results/run.5tRI2qsn/report.json）
- 实现备注：无安全目标时保留按钮并说明禁用原因。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 当前有效页偏移大于零，且状态允许翻页 | 请求前一有效偏移，沿用已应用的筛选排序与每页大小。 | `src/data_page.rs::navigate` |

### `status_bar.row1.pager.next` 下一页

kind `control` · status `active` · parent `status_bar.row1.pager`

- 样式：尺寸 `table_bottom_button`、`table_bottom_icon`
- 无障碍：可访问名「下一页」；Tab 在分页器内按顺序到达
- 图标：`pager.next`
- 同步：Linux done（SQLite/MariaDB 真实下一页，未确认输入和无 has_more 时禁用。tests/ui/linux/results/run.fVuUB5po/report.json；tests/ui/linux/results/run.5tRI2qsn/report.json；tests/ui/linux/results/run.xqdLSFiJ/report.json）
- 实现备注：无安全目标时保留按钮并说明禁用原因。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 最近有效响应的 has_more 为 true，且状态允许翻页 | 按实际每页大小请求下一页；估计页数不限制下一页。 | `src/data_page.rs::navigate` |

### `status_bar.row1.pager.last` 末页

kind `control` · status `active` · parent `status_bar.row1.pager`

- 样式：尺寸 `table_bottom_button`、`table_bottom_icon`
- 无障碍：可访问名「末页（需要总数）」；Tab 在分页器内按顺序到达
- 图标：`pager.last`
- 同步：Linux done（SQLite 实际第三页，MariaDB 估计禁末页；未知和估计状态由分页单测验证。tests/ui/linux/results/run.fVuUB5po/report.json；tests/ui/linux/results/run.5tRI2qsn/report.json）
- 实现备注：无安全目标时保留按钮并说明禁用原因。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 有精确总数、当前还可前进，且状态允许翻页 | 按精确总数定位最后一页；估计和未知总数禁用。 | `src/data_page.rs::navigate` |

### `status_bar.row1.pager.summary` 只读页码摘要

kind `control` · status `active` · parent `status_bar.row1.pager`

- 样式：尺寸 `pager_font`
- 无障碍：可访问名「当前页 / 总页数」
- 同步：Linux done（AT-SPI 读取精确、估计、空表、浏览失败的最后有效页；GTK 确认页码位于上页和下页之间。tests/ui/linux/results/run.fVuUB5po/report.json；tests/ui/linux/results/run.5tRI2qsn/report.json；tests/ui/linux/results/run.BMEb1oFj/runner.log）
- 实现备注：精确、估计和未知页数分别显示 P / M、P / ≈M、P / ?；精确空表显示 1 / 1。首次打开未成功时显示读取中或读取失败，断开时显示已断开。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 有效表页响应 | 更新只读页码；提示和无障碍说明保留当前读数。 | `src/shell/workspace_operations.rs::apply_table` |

### `status_bar.row2` 全局状态行（SQL 摘要 · Last Refresh · MCP）

kind `container` · status `active` · parent `status_bar`

- 样式：槽位 `status_bar.row2`；尺寸 `status_height`、`row_height_tree`、`gap_xl`、`gap_md`
- 无障碍：可访问名「全局状态栏」
- 同步：Linux done（test_47_global_status.py、test_43_design_chrome.py：三档最小窗口的控制可达性与设计器、数据页、查询的切换。）
- 实现备注：全宽单行，独立于中央操作区。左侧仅显示活动工作区的有效 SQL 摘要，右侧显示适用的 Last Refresh 和 MCP 访问状态。无有效 SQL 或时间时各自隐藏。MCP 权限文字保留完整，按实际宽度先省略 SQL 摘要，空间仍不足时把时间收纳到摘要提示和弹层。界面上的连接、查询和写入异常仍在对应工作区反馈，应用服务异常沿用已有提示、恢复与日志入口。

### `status_bar.row2.sql` SQL 摘要（左段）

kind `control` · status `active` · parent `status_bar.row2`

- 样式：尺寸 `font_status`、`schema_dialog_small_width`、`schema_dialog_sql_min_height`、`query_editor_status_height`、`gap_sm`、`gap_md`
- 无障碍：可访问名「SQL: <当前摘要>」
- 原生控件：gtk:GtkButton + GtkPopover + GtkSourceView
- 同步：Linux done（test_47_global_status.py、test_31_sql_toolbar.py、s21_mariadb_execution_probe.py：精确原文、复制、关闭及零额外 RPC。test_19_workspace_tabs.py 验证批量关闭等待真实回执时恢复当前标签摘要，并立即显示同一活动页新派发的 SQL。 Q1 隔离 test_48_dispatch_settlement.py 核对原样显示最近派发的 SQL，断开和重绑清除快照，计数验证无重新派发。 隔离 q1_mariadb_dispatch_probe.py 核对原生 DDL 成功应答丢失后，普通 Execute 仍显示原始派发 SQL。）
- 实现备注：表或视图只有成功读取后才显示取数摘要，零行同样有效，失败保留旧数据时仍使用旧摘要。查询使用已经派发进入执行流程的原文。编辑和选区变化、派发前拒绝或取消不改快照，派发后的执行结果继续在查询页表达。普通 Execute 未收到执行回执时仍显示原派发快照。只要原绑定有效，摘要入口不变。绑定失效或重绑后清除旧快照。无读取或派发记录、Objects、未连接和结构设计页没有摘要。按标签实例和实际绑定归属，Inspector 的临时目标不改变归属。批量关闭等待回执期间，状态栏随活动标签和该标签的新快照更新；旧弹层在来源变化时收起。弹层编辑器状态行中，只读、方言、光标位置、缩进和编码共用文本基线。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 有适用的 SQL 摘要 | 打开原生弹层「取数 SQL 摘要」或「最近派发的 SQL」，显示相应完整可用文本，支持选中及一键复制。表或视图弹层注明摘要的展示语义。查看、复制与关闭均为本地操作。 | `src/shell/status_bar.rs::StatusBar::summary_content` |
| key Esc | 弹层打开 | Esc、外部点击、关闭按钮、切换标签或快照失效时收起。 | `src/shell/status_bar.rs::StatusBar::set_summary` |

### `status_bar.row2.last_refresh` Last Refresh（右段）

kind `control` · status `active` · parent `status_bar.row2`

- 样式：尺寸 `font_status`、`gap_md`
- 无障碍：可访问名「Last Refresh: <相对时间>」
- 同步：Linux done（test_10_layout.py、test_26_data_page_bottom_toolbar.py、test_47_global_status.py：成功零行、失败保留、三档最小窗口可访问。隔离 GTK 用例 compressed_status_keeps_the_read_time_in_the_sql_entry 验证极窄时的时间收纳。）
- 实现备注：仅代表活动数据页当前保留数据的最后一次成功读取，包含成功读取零行。未成功读取时隐藏。每 30 秒更新相对显示，提示给出记录时的准确本地时间和偏移分页说明。失败及断开后仍保留旧数据时说明数据仍是上次成功读取的结果。其他标签读取和 Inspector 刷新不改变当前值。批量关闭期间切换标签时，有效时间随当前数据页的摘要立即恢复。空间不足时可通过 SQL 摘要的提示、可访问说明和弹层查看。

### `status_bar.row2.session` 空态摘要（连接名 / 驱动数 / 会话数）

kind `control` · status `removed` · parent `status_bar.row2`

- 同步：Linux removed（test_01_startup.py、test_43_design_chrome.py：空态和设计器的全局状态栏仅显示 MCP。）

## 表结构设计器（`table_design`）

独立工作区中的表结构草稿、服务端 SQL 计划、确认与真实结算。

| 组件 | 名称 | kind | 状态 | Linux |
|---|---|---|---|---|
| `table_design` | 表结构设计器 | area | active | done |
| `table_design.workspace` | 　表设计标签 | container | active | done |
| `table_design.fields` | 　字段 | container | active | done |
| `table_design.fields.grid` | 　　字段网格 | container | active | done |
| `table_design.fields.actions` | 　　字段操作 | container | active | done |
| `table_design.fields.properties` | 　　字段属性 | container | active | done |
| `table_design.indexes` | 　索引 | container | active | done |
| `table_design.constraints` | 　约束 | container | active | done |
| `table_design.options` | 　选项 | container | active | done |
| `table_design.plan` | 　结构变更计划 | container | active | done |
| `table_design.save` | 　保存结构 | control | active | done |
| `table_design.settlement` | 　结构操作结算 | container | active | done |
| `table_design.recovery` | 　无法确认结构变更结果 | container | removed | 已清 |

### `table_design` 表结构设计器

kind `area` · status `active`

- 样式：槽位 `workspace.content`
- 无障碍：可访问名「表结构设计器」
- 同步：Linux done（test_40_table_design.py 全组通过，覆盖 SQLite 实际快照、原生字段网格与三档深浅主题的功能可达。）

### `table_design.workspace` 表设计标签

kind `container` · status `active` · parent `table_design`

- 样式：槽位 `workspace.content`；尺寸 `table_top_height`、`table_top_button`、`query_toolbar_item_gap`、`query_toolbar_icon_text_gap`、`table_top_padding`、`table_tool_button_radius`
- 无障碍：可访问名「表结构设计器」
- 图标：`objects.design`
- 原生控件：gtk:GtkBox
- 同步：Linux done（维护者批准 v0.2.3.5 延期 PostgreSQL 表设计与结构租约。）
- 实现备注：v0.2.3.5 的表设计入口仅向具备受管能力的驱动开放。PostgreSQL 受管表结构工作区延期，保留只读结构查看。表名称行随工作区宽度调整，按 workspace-model.md §3 分配名称框与库或 Schema 名的空间。名称框在名称行内垂直居中，沿用数据表字段输入的中性填充与焦点反馈。可编辑名称使用主题前景，已有表等名称只读状态可聚焦和选取文字。已有表与数据浏览身份独立。重复设计同一档案、库、Schema 和原名时复用标签。新建使用独立草稿身份。已有表通过统一租约建立用途受限的结构会话；纯新建草稿借现有浏览会话读取驱动能力。关闭在途标签仍等待释放回执。MySQL 的独立结构会话保留档案参数，并在读取快照前向服务端确认当前库与捕获的目标一致。失败时释放会话并显示目标不可用。断开未确认时显示占用状态，关闭标签按原连接重试。保留原始结构快照。档案修订、浏览会话更换或断开时保留草稿并标示失效。迟到响应校验归属。标题、脏标、邻近标签回退、窗口退出和 Inspector 复用工作区逻辑。状态与子页导航同行。依次排列独立的字段、索引、约束和选项按钮，字段默认选中。键鼠可切换子页，保留各页选中项及共享草稿。设计焦点中的 Ctrl+Z 撤销上次本地草稿操作，文本焦点使用原生撤销。设计页使用各列表的局部操作行；数据、SQL、Objects 的底栏归各自页面。全局状态栏保留。数据库可提交能力单独由驱动和结构服务判定。任意子页的本地修改受标签和窗口关闭保护。四个子页与表名称框使用同一草稿。状态行提供保存结构动作。新建草稿开始保存时申请结构租约，计入实际会话额度。提交成功后回读 SchemaService 结构作为下一版可信基线。SQLite 新建草稿仅在本次操作的创建凭据与原会话的结构回读匹配后转为正式设计身份。已提交但回读未确认时提供重新回读动作。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 浏览作用域有效，连接声明表设计能力 | 在独立标签进入表设计，状态说明读取中、失败、只读或断开。任意子页产生的脏草稿在关闭前需确认。 | `src/tabs/design.rs::TabSet::open_design` |

### `table_design.fields` 字段

kind `container` · status `active` · parent `table_design`

- 样式：槽位 `workspace.content`；尺寸 `panel_handle`、`design_split_list_percent`、`table_top_height`、`table_grid_row_height`
- 无障碍：可访问名「字段」
- 原生控件：gtk:GtkPaned
- 同步：Linux done（test_43_design_chrome.py 验证真实鼠标拖动、双击复位、F8 和键盘调整及复位，隔离子页与设计标签偏好。test_40_table_design.py 复验三档深浅下原生子页和字段编辑可达。）
- 实现备注：上方独立滚动的字段网格及局部操作行与下方属性区使用原生 GtkPaned。拖动或键盘调整分隔，双击分隔或聚焦后 Ctrl+Home 复位。比例按设计标签和子页分别保留。窗口、主题与密度变化只约束当前分配。

### `table_design.fields.grid` 字段网格

kind `container` · status `active` · parent `table_design.fields`

- 样式：槽位 `workspace.content`；尺寸 `table_grid_row_height`、`table_grid_header_height`、`table_grid_row_number_width`
- 无障碍：可访问名「字段网格」
- 原生控件：gtk:GtkColumnView
- 同步：Linux done（test_40_table_design.py 复验字段网格与内联编辑。test_42_design_dependencies.py 验证改名与复合键顺序。s27_mariadb_designer_probe.py 复验点击受保护字段名称后可读取实际属性。）
- 实现备注：按草稿顺序显示行号、名称、数据类型、主键次序、非空、自增和默认值。行以独立字段身份跟踪。可在网格内编辑具备充分依赖证据的字段名称，索引和约束引用由稳定字段身份同步。生成列、未知类型和特殊字段保留原定义。

### `table_design.fields.actions` 字段操作

kind `container` · status `active` · parent `table_design.fields`

- 样式：槽位 `workspace.content`；尺寸 `table_top_height`、`table_top_button`、`query_toolbar_item_gap`、`query_toolbar_icon_text_gap`、`table_tool_button_radius`、`icon_box`
- 无障碍：可访问名「字段操作」
- 原生控件：gtk:GtkBox
- 同步：Linux done（test_40_table_design.py、test_42_design_dependencies.py 和 test_43_design_chrome.py 验证原生局部动作、依赖拒绝、Ctrl+Z、本地草稿与零 DDL。）
- 实现备注：添加、移除、上移和下移作用于当前标签的本地草稿。字段、组合索引和组合主键次序分别记录。图标和短文字动作紧邻网格下方，窄时在操作行内滚动。动作按驱动能力和当前选择启用。字段被索引、主键或约束引用时，移除操作说明依赖并拒绝移除。依赖未知时保留原定义，禁止可能破坏关联的动作。工作区 Undo 跨子页使用同一按标签隔离的有界历史。草稿编辑期间没有 DDL 调用。

### `table_design.fields.properties` 字段属性

kind `container` · status `active` · parent `table_design.fields`

- 样式：槽位 `workspace.content`；尺寸 `design_property_row_gap`、`design_property_col_gap`、`design_property_padding`、`design_property_label_width`、`design_property_control_max`、`design_two_column_min_width`、`table_top_button`
- 无障碍：可访问名「字段属性」
- 原生控件：gtk:GtkGrid
- 同步：Linux done（test_43_design_details.py 验证尺寸变化保留原生编辑焦点和在途输入。test_41_table_design_properties.py 和 s27_mariadb_designer_probe.py 验证实际属性、只读状态、备注、默认值及撤销。）
- 实现备注：驱动声明类型名称和每种类型的可编辑属性。可靠值可编辑，特殊列原生定义及未知属性按真实信息只读展示。短属性随可用宽度重排为双列或单列，长值可跨列。重排保留控件身份、焦点与未完成输入。分别显示无默认、SQL NULL、类型化常量、表达式、未知及仅有原文的默认值。支持的长度、精度、非空、主键次序、自增、字符集、排序规则和备注按驱动呈现。已有表的基础快照与本地差异分别保存。无法可靠分析的依赖限制改名及类型相关属性。字段修改和撤销均不派发预览、提交或 SQL。

### `table_design.indexes` 索引

kind `container` · status `active` · parent `table_design`

- 样式：槽位 `workspace.content`；尺寸 `table_grid_row_height`、`table_grid_header_height`、`design_grid_name_min`、`design_grid_parts_min`、`design_grid_kind_min`、`table_top_height`、`panel_handle`、`design_split_list_percent`
- 无障碍：可访问名「索引」
- 原生控件：gtk:GtkColumnView
- 同步：Linux done（test_43_design_details.py 验证真实拖动与双击适配、索引详情及零新增 RPC。test_42_design_indexes.py 复验实际键部件顺序、驱动差异、本地增删与撤销及零 DDL。）
- 实现备注：索引列表显示名称、有序字段、唯一性和索引来源。详情包含键部件方向、受支持的附加属性和连接返回的原始索引定义。选择索引后详情分组显示基本属性与有序键部件。列宽由文本测量，支持拖动调整和双击适配。列表、局部操作行和详情共享设计器的原生分屏操作。区分独立索引和约束支撑索引。表达式、部分索引和缺乏可靠投影的定义保留，受保护的索引只读。支持的独立索引经原生弹层选择字段和顺序，显式应用到本地草稿。按连接能力提供排序方向及排序规则。MySQL 允许服务端确认有新增索引权限的快照引用受支持的现有字段，字段定义仍锁定。现有表的结构计划创建升序索引，编辑器只提供该计划可保存的方向。已保存索引能否移除取决于当前结构快照中的移除能力。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 索引元数据已读取或正在编辑新建表，且驱动提供所选本地能力 | 添加、编辑或移除索引更新共享草稿。字段引用保持独立身份。 | `src/table_design/indexes.rs::IndexPage` |

### `table_design.constraints` 约束

kind `container` · status `active` · parent `table_design`

- 样式：槽位 `workspace.content`；尺寸 `table_grid_row_height`、`table_grid_header_height`、`table_top_height`、`panel_handle`、`design_split_list_percent`、`design_property_label_width`
- 无障碍：可访问名「约束」
- 原生控件：gtk:GtkColumnView
- 同步：Linux done（test_42_design_constraints_options.py 复验约束类型及真值、已知与未知引用、复合主键、UNIQUE、外键映射、CHECK、零 DDL 及共享 Undo。test_43_design_chrome.py 验证独立分屏。）
- 实现备注：约束网格分别呈现主键、UNIQUE、外键和 CHECK。详情保留外键有序映射、更新与删除规则及 CHECK 表达式。原生声明覆盖不足时说明可在选项页查看原定义。类型列显示「约束类型」。选中后在独立滚动的详情区按实际约束类型展示。局部操作行及分屏与字段、索引页一致。按能力编辑可安全重排的主键和新建表的 UNIQUE。现有原生约束及不具备类型化编辑能力的项保留只读。移除或重排键字段须显式应用到同一草稿。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 驱动支持所选本地键操作且字段及依赖可识别 | 组合键顺序按显式选择更新，外键和 CHECK 的原生值保留。 | `src/table_design/constraints.rs::ConstraintPage` |

### `table_design.options` 选项

kind `container` · status `active` · parent `table_design`

- 样式：槽位 `workspace.content`；尺寸 `design_options_form_max`、`design_section_gap`、`design_property_row_gap`、`design_property_col_gap`、`design_property_label_width`、`table_top_button`、`query_menu_max_height`
- 无障碍：可访问名「选项」
- 原生控件：gtk:GtkGrid
- 同步：Linux done（test_42_design_constraints_options.py 复验 SQLite 特殊原生选项与定义、MariaDB 真实属性和备注就地编辑、折叠保真及跨页撤销。独立回读原始结构一致。）
- 实现备注：紧凑表单展示实际读取的引擎、字符集、排序规则、行格式与备注。原生属性与定义默认折叠，展开后可读取及复制，包括 SQLite STRICT、WITHOUT ROWID 和无法解读的原生定义。仅在连接能力及覆盖支持时就地编辑表备注，按 Enter 或离开输入框更新本地草稿。引擎及字符集、排序规则等转换只读展示。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| key Enter | 连接声明表备注编辑能力，且表选项覆盖充分 | 更新本地备注，统一撤销恢复原值。折叠原生属性保留当前草稿。 | `src/table_design/options.rs::OptionsPage` |

### `table_design.plan` 结构变更计划

kind `container` · status `active` · parent `table_design`

- 样式：尺寸 `schema_dialog_plan_width`、`schema_dialog_plan_height`、`schema_dialog_parent_margin`、`schema_dialog_content_padding`、`schema_dialog_title_size`、`gap_xs`、`schema_dialog_item_gap`、`schema_dialog_step_height`、`schema_dialog_steps_max_height`、`schema_dialog_sql_min_height`、`schema_dialog_sql_status_height`、`schema_dialog_button_height`、`schema_dialog_button_radius`
- 无障碍：可访问名「结构变更计划 / 变更详情 / SQL 预览 / 计划 SQL / 查找 / 复制 SQL / 复制到新建查询 / 取消 / 确认执行」
- 图标：`schema.preview.find`
- 原生控件：gtk:GtkWindow / GtkExpander / GtkScrolledWindow / GtkSourceView
- 同步：Linux done（隔离 runner 的 test_44_schema_designer.py 验证长限定名、驱动与步数、长 Unicode SQL、预览专用状态、折叠、只读拒绝粘贴、完整复制、查找与 Escape、默认 Enter 取消、独立查询草稿与预览零写入。test_44_schema_object_commands.py 核对批量计划摘要的确切可见目标。MariaDB 实库 test_mariadb_existing_view_edit_previews_saves_and_refreshes 核对真实 ALTER 和乐观并发提示。）
- 实现备注：表与视图设计器从保存打开此窗口，对象结构命令共用相同窗口。SchemaService PreviewPlan 生成只读计划。确认前数据库结构保持未修改。公共 SQL 编辑器完整呈现服务端 SQL。设计器核对快照、计划主目标和计划受影响的完整限定目标。目标不一致时停止保存。相对于父窗口的原生可调整模态窗口。真实限定目标、驱动及步骤数优先同行显示，使用正常前景色并可自然换行、滚动和选择。标题、目标信息和风险说明采用 schema_dialog_item_gap。事务边界与并发保护分别表达。计划包含乐观检查步骤时，提示最终结构检查后仍可能发生外部变更。变更详情可独立滚动与折叠，辅助说明使用主题次级前景。破坏性目标始终可核对。预览工具与共享只读编辑器组成同一区域，获得正文剩余高度并独立滚动。预览专用状态行只显示方言、只读和编码。查找由编辑器局部处理，Escape 先关闭查找。底部左侧复制到新建查询，右侧取消及确认。默认动作和关闭响应为取消。确认依赖明确激活，生成的独立查询草稿只接收 SQL 文本。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 当前设计草稿可转换为类型化变更，保存档案和实际结构会话匹配 | 核对结构身份及原始指纹后显示可调整的只读计划。查找、折叠、选择与复制保留原 SQL 与确认授权。取消保留草稿并恢复父窗口焦点。 | `src/tabs/design/submission.rs::TabSet::request_design_plan` |

### `table_design.save` 保存结构

kind `control` · status `active` · parent `table_design`

- 样式：尺寸 `table_top_button`、`query_toolbar_item_gap`
- 无障碍：可访问名「保存结构」
- 原生控件：gtk:GtkButton
- 同步：Linux done（隔离 runner 的 test_44_schema_designer.py 验证确认后真实新建与身份转换、简单索引建立与删除、数据库数据保留、同表不支持组合与外部 DDL 导致旧计划拒绝。test_committed_sqlite_creation_rejects_replacement_with_restored_cookie 核对同名同定义对象恢复目录版本后仍保留成功回执，重新读取派发快照且无二次写入。）
- 实现备注：保存读取当前数据库结构并展示绑定当前草稿的实际计划。历史操作记录不参与普通保存准入。确认后按当前结构、对象、权限和工作区保护复核，单次派发固定计划。计划失效时保留草稿，下次保存重新生成并明确确认。成功后自动有界回读，更新设计器和受影响的对象信息。SQLite 新建的成功回执独立保留。重新读取可查询本次操作迟到的创建凭据，并在原会话中核对凭据和结构指纹。替代对象即使复用目录版本也不会接管原草稿。MySQL 新建根据原会话、档案修订及确切目标的成功回执回读，目标的原生身份和结构指纹匹配后采用正式设计标签。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 用户确认确切计划，档案、会话、草稿修订和工作区保护均复核成功 | 按基线校验后的原计划单次派发。窗口生命周期与数据库执行结算独立。SQLite 新建回执确认保存成功，原会话回读匹配本次操作的创建凭据和结构指纹后才转为正式设计标签。 | `src/tabs/design/submission.rs::TabSet::confirm_design_plan` |

### `table_design.settlement` 结构操作结算

kind `container` · status `active` · parent `table_design`

- 样式：槽位 `dialogs`；尺寸 `schema_dialog_settlement_width`、`schema_dialog_settlement_height`、`schema_dialog_section_gap`、`schema_dialog_item_gap`、`schema_dialog_step_height`
- 无障碍：可访问名「正在保存 / 保存成功 / 保存失败 / 无法确认本次保存 / 无法继续保存 / 关闭」
- 原生控件：gtk:GtkWindow / GtkListBox / AdwSpinner
- 同步：Linux done（隔离 runner 的 test_44_schema_designer.py 和 test_44_schema_object_commands.py 覆盖真实执行及明确失败。s29_mariadb_recovery_probe.py 核对实际部分成功、丢回执、已提交后回读失败及独立数据库读回。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 真实结构操作正在派发、等待回执或已结算 | 按本次回执报告保存成功、失败或无法确认。部分生效时重新读取当前结构并显示未完成原因。已知保存成功但结构无法加载时保留成功，在工作区可再次读取。刷新反映当前结构，历史结果独立记录。 | `src/schema_settlement.rs` |

### `table_design.recovery` 无法确认结构变更结果

kind `container` · status `removed` · parent `table_design` · → `table_design.save`

- 同步：Linux removed

## 标签条与查询标签（`tabs`）

工作区顶部的标签条，以及查询标签页里的动作行、编辑器与结果区：标签的新建 / 复用 / 上限 / 关闭守卫，查询的执行 / 取消、五态、结果表头与续拉。

| 组件 | 名称 | kind | 状态 | Linux |
|---|---|---|---|---|
| `tabs` | 标签条与查询标签工作区 | area | active | done |
| `tabs.strip` | 　标签条容器 | container | active | blocked |
| `tabs.strip.tab` | 　　标签项（标题 · 关闭 ×） | row | active | done |
| `tabs.strip.tab.table` | 　　　表数据标签（标题与 tooltip） | item | active | done |
| `tabs.strip.tab.query` | 　　　查询标签（标题与 tooltip） | item | active | done |
| `tabs.strip.tab.close` | 　　　标签关闭按钮（×） | control | active | done |
| `tabs.strip.new` | 　　「＋」新建查询标签 | control | active | done |
| `tabs.strip.menu` | 　　标签右键菜单 | control | active | done |
| `tabs.strip.list` | 　　可搜索标签列表 | control | active | done |
| `tabs.limit` | 　「无法新建标签」提示 | control | active | done |
| `tabs.query` | 　查询标签页 | container | active | done |
| `tabs.query.actions` | 　　查询执行工具栏 | control | active | done |
| `tabs.query.connection_picker` | 　　查询标签的连接选择器 | control | active | done |
| `tabs.query.connection_picker.cancel_binding` | 　　　「取消绑定」 | control | active | done |
| `tabs.query.database_picker` | 　　查询标签的库选择器 | control | active | done |
| `tabs.query.layout` | 　　查询布局 | control | active | done |
| `tabs.query.editor` | 　　SQL 编辑器 | control | active | done |
| `tabs.query.editor.status` | 　　　编辑器状态 | control | active | done |
| `tabs.query.editor.options` | 　　　编辑器选项 | control | active | done |
| `tabs.query.state` | 　　结果区状态行 | control | active | done |
| `tabs.query.results` | 　　结果区 | container | active | done |
| `tabs.query.results.views` | 　　　结果区页签（消息 / 摘要 / 结果） | control | active | done |
| `tabs.query.results.message` | 　　　消息页（语句日志） | control | active | done |
| `tabs.query.results.summary` | 　　　摘要页（执行摘要） | container | active | done |
| `tabs.query.results.header` | 　　　结果表头（列名 · 原始类型） | control | active | done |
| `tabs.query.results.grid` | 　　　结果行区（虚拟化表格） | control | active | done |
| `tabs.query.results.more` | 　　　续拉（滚动到末尾自动续拉 / 「加载更多」） | control | active | done |
| `tabs.query.results.statements` | 　　　语句切换控件（多语句脚本） | control | removed | 已清 |
| `tabs.query.results.result_picker` | 　　　结果集选择（多结果集折叠） | control | active | done |
| `tabs.query.splitter` | 　　查询分隔把手 | control | active | done |
| `tabs.query.results.close` | 　　　关闭结果区按钮 | control | active | done |
| `tabs.close_dialog` | 　关闭标签确认框 | control | active | done |
| `tabs.close_dialog.discard` | 　　「放弃更改并关闭」/「回滚事务并关闭」 | item | active | done |
| `tabs.close_dialog.save` | 　　「保存并关闭」/「保存、提交事务并关闭」 | item | active | done |
| `tabs.close_dialog.cancel` | 　　「取消」 | item | active | done |
| `tabs.query.saved_queries` | 　　保存查询 | control | active | done |

### `tabs` 标签条与查询标签工作区

kind `area` · status `active`

- 样式：槽位 `workspace.tabstrip`；尺寸 `tab_strip_height`
- 同步：Linux done（隔离 UI test_window_local_sort_and_cancellation、test_sort_during_transaction_edits_and_running_query 与 test_close_receipt_during_sort_preserves_surviving_order：真实排序、越界和 Escape 后实例、草稿、事务、在途查询及会话归属保持。）
- 实现备注：标签条在最上，下面是当前标签的内容区。`Objects` 固定页钉在最左、没有会话、不占「有会话标签」的 8 个名额。标签与内容同属一个 AdwTabView。关闭保护完成后，关闭请求对该 AdwTabPage 确认销毁；临时页面转移保留工作区记录和会话。新标签追加在末尾。拖动会修改 AdwTabView 的页面顺序，标签位次读取 pages()。

### `tabs.strip` 标签条容器

kind `container` · status `active` · parent `tabs`

- 样式：槽位 `workspace.tabstrip`；尺寸 `tab_strip_height`、`gap_xs`、`gap_xxs`、`min_target`、`objects_min_width`；颜色 `sqarvo_separator`、`window_bg_color`
- 原生控件：gtk:AdwTabBar + AdwTabView
- 平台差异：Linux：AdwTabBar 的非扩张模式限制整排扩张，仍统一分配普通标签宽度。公开 API 无逐标签宽度或逐档间距设置，间距沿用原生常量，实际高度还受原生子控件与主题最小尺寸约束。见行为契约 §9。
- 同步：Linux blocked（test_search_lists_all_tabs_and_filters_locally 验证 840 宽窗口下的边缘自动滚动、手动位置保留、Objects 与两个入口可达，以及显式激活定位。）
- 实现备注：固定 Objects 和原生普通标签滚动区分开。加号位于普通标签区末端的原生动作槽，右侧列表入口常驻。滚动区溢出时两项操作仍可访问。滚动、缩放与拖拽使用同一个 AdwTabView 页面模型。手动滚动保留用户的位置，主动激活会定位对应标签。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| scroll | 普通标签宽度超过当前工作区 | 可单行横向滚动，Objects、加号和所有标签入口保持可达。 | `src/tabs.rs::TabSet::new、src/tabs/strip_input.rs::TabSet::reveal_strip_page` |

### `tabs.strip.tab` 标签项（标题 · 关闭 ×）

kind `row` · status `active` · parent `tabs.strip`

- 样式：尺寸 `tab_min_width`、`tab_max_width`、`tab_height`、`tab_radius`、`tab_padding_h`、`gap_xs`、`gap_xxs`、`status_dot_diameter`、`min_target`、`font_ui`；颜色 `window_fg_color`、`accent_bg_color`、`sqarvo_navigation_fill`、`sqarvo_status_fg`、`sqarvo_overlay`、`sqarvo_frame`；状态 hover=`window_fg_color`、selected=`window_fg_color`、active=`sqarvo_overlay`
- 无障碍：可访问名「（按实例生成的完整标签名称）」；Tab 可聚焦；Ctrl+Tab / Ctrl+Shift+Tab 循环切换，Alt+1..9 直选第 N 个
- 图标：`tab.unsaved`
- 同步：Linux done（test_19_workspace_tabs.py 验证两标签轻微移动仍单击、短水平移动启动拖拽后才换位、三标签及溢出排序、越界和 Escape 恢复、固定 Objects、零业务请求与零原生摘页。取消后可激活、执行和关闭。原生宽度分配限制见 tabs.strip。 test_40_table_design.py 验证结构草稿脏标、标签名称、关闭与 MRU。）
- 实现备注：业务类型图标与未保存标记分别来自页面图标和原生 indicator。未保存状态来自 SQL、表数据、查询结果编辑及结构草稿，执行 SQL 或失败的保存不会清除编辑标记。原生标签在可访问名称和 Tooltip 暴露完整名称。右键菜单捕获实例 ID，关闭活动标签按 MRU 恢复，缺少有效历史时首先尝试右邻。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 标签存在且不是当前页 | 切到该标签：不重建会话、不发请求；窗口标题、状态栏、工具条高亮按新标签刷新；其它标签的筛选与排序面板被收起 | `src/tabs.rs:1372、src/tabs.rs:2184、src/tabs.rs:2300、src/tabs.rs:2313` |
| load | 当前页面的关闭请求已经过保护流程并确认销毁 | 销毁该页面的工作区记录并收起筛选面板，释放其独占会话（Cancel 在途查询 → Close 游标 → Disconnect），会话名额在释放得到确认后更新。纯草稿没有待释放的会话。 | `src/tabs.rs::TabSet::finish_approved_close、src/tabs.rs::TabSet::on_page_detached` |
| drag | 按下主按钮时立即反馈。轻微移动仍可单击。普通标签的水平移动达到独立启动阈值且水平分量不小于垂直分量时进入拖拽。 | 进入拖拽即显示轮廓和抓取光标。实际水平移动或主动边缘滚动使移动边缘进入相邻标签的尺寸相关交换区后，通过原生模型换位并标出插入侧。反方向另有换位回差。保持活动页和历史。Escape、越界或手势取消恢复存续实例的相对顺序，须重新起拖。排序零业务请求、零页面转移。 | `src/tabs/strip_input.rs` |

### `tabs.strip.tab.table` 表数据标签（标题与 tooltip）

kind `item` · status `active` · parent `tabs.strip.tab`

- 无障碍：可访问名「（对象名及必要的消歧义上下文）」
- 图标：`tab.data`
- 同步：Linux done（test_16_workspace_context.py 验证默认短名、双连接同名、工作区类型、长名可达、别名刷新、限定信息保留和外部重命名。隔离 MariaDB 探针 run.IrirBlo2 验证同一连接下的同名表各自加载正确数据，并保留限定名和完整可访问描述。 PostgreSQL 16.16、18.7 与 SQL Server 2022、2025 的联合隔离探针均从不同 Database 和 Schema 打开同名对象，核对独立标签的真实读值。）
- 实现备注：默认显示工作区原始名称。同名组按 catalog、Schema、连接或工作区类型消歧义。已增加的限定保留至该实例关闭，档案别名按实际归属刷新。Tooltip 提供完整对象名、实际库或 Schema 和安全连接名。窗口标题继续读取工作区原始名称。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| double_click | 在对象树 / Objects 页双击表或视图，且没有同表标签、未达上限 | 追加并激活表数据标签，按完整资源身份建立独占会话。PostgreSQL 用目标 Database 建立并核对物理会话，读写保留原始 Schema 与对象名。打开期间可复用同一实例，后台完成保留用户当前活动页。 | `src/tabs.rs:1806、src/tabs.rs:1843、src/tabs.rs:1914、src/tabs.rs:1947` |
| double_click | 已有档案、catalog、Schema、对象种类和对象身份完全一致的表数据工作区 | 只切到已有标签：不新建标签、不新建会话、不重载数据；复用检查在标签上限之前，已开满 8 个仍可切过去 | `src/tabs.rs:1815、src/tabs.rs:128、src/tabs.rs:1599` |
| load | 该标签的会话已建立 | tooltip 保留原始名、所属库或 Schema 与连接显示名，会话建立后阶段显示「会话 <id 前 8 位>」 | `src/tabs.rs:2563、src/tabs.rs:2273` |

### `tabs.strip.tab.query` 查询标签（标题与 tooltip）

kind `item` · status `active` · parent `tabs.strip.tab`

- 无障碍：可访问名「（查询 N 及同名时的必要上下文）」
- 图标：`tab.query`
- 同步：Linux done（test_19_workspace_tabs.py::test_sql_tab_unsaved_indicator_survives_execution：草稿编辑显示可访问状态，执行成功保留，清空后移除。test_18_unbound_query.py 覆盖实际绑定和迟到回执。）
- 实现备注：原始名称为「查询 N」，序号从 1 递增，已经关闭的序号保留不用。库与连接放 Tooltip。每次新建分配独立序号；出现与数据工作区同名时按类型和实际上下文消歧义。窗口标题及 tooltip 都采用实际绑定，重绑在途时沿用此前已确认的归属。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 新建查询标签 | 标题写「查询 N」，序号自 1 起递增。tooltip 只显示已结算的绑定，未确定库时写「未指定」。未绑定草稿的窗口标题只有查询名。 | `src/tabs.rs:101、src/tabs.rs:1888、src/tabs.rs:1895、src/tabs.rs:2273` |
| load | 该查询标签的会话已建立 | tooltip 的阶段换成「会话 <id 前 8 位>」，库与连接仍在后两段 | `src/tabs.rs:2563` |

### `tabs.strip.tab.close` 标签关闭按钮（×）

kind `control` · status `active` · parent `tabs.strip.tab`

- 样式：尺寸 `min_target`
- 无障碍：可访问名「关闭标签」
- 图标：`action.close_tab`
- 同步：Linux done（test_window_local_sort_and_cancellation 通过真实关闭按钮、中键与快捷键验证 SQL 守卫和释放回执；qa_query_target_tracks_the_original_tab_session 验证原生转移、迟到结果与批量释放失败。）
- 实现备注：×、中键、`Ctrl+W`、标签菜单和批量关闭统一进入 close-page 守卫。钉住的 Objects 不显示关闭按钮，关闭守卫拒绝针对它的请求。确认框已在显示时再点 × 只记日志，不叠第二个框。后台关闭保留活动页。活动关闭按对象页在内的 MRU 恢复；最后一个普通关闭后回到 Objects。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 非 Objects 页，未在转移，且无需要保护的内容或活动会话操作 | 确认该实例销毁后摘页面，释放其独占会话（Cancel 在途查询 → Close 游标 → Disconnect）。重绑期间关闭时摘除该标签的请求归属，晚到的会话由 worker 释放，收到真实结果才更新额度。 | `src/tabs.rs::TabSet::on_close_page、src/tabs.rs::TabSet::finish_approved_close` |
| click | 非 Objects 页，含未保存 SQL、脏行、待提交结果、活动事务或执行中的查询 | 先弹关闭确认（tabs.close_dialog），在用户答完之前保留标签和编辑状态 | `src/tabs.rs::TabSet::on_close_page、src/tabs.rs::TabSet::present_close_dialog` |
| load | 已受理受保护的关闭，处理结果在原生页面转移期间返回 | 等待页面转移结束后，按该关闭请求的结果继续。转移期间的摘页保留工作区及会话。 | `src/tabs.rs::TabSet::finish_close_page` |
| click | 该标签的确认框已在显示 | 忽略这次请求并记一行「关闭标签 `<id>` 的确认框已在显示」，不叠第二个框；答完（或关掉）那个框后再点才会重新弹 | `src/tabs.rs:2685` |
| click | 该标签是固定 `Objects` 页 | 不关闭，记一行「Objects 页固定存在，不可关闭」 | `src/tabs.rs:2668` |
| key Ctrl+W | 存在当前标签 | 关闭当前标签，统一走 close-page 守卫。若关闭有效，按实际存续工作区恢复活动标签。 | `src/ui.rs:328、src/tabs.rs:2867` |

### `tabs.strip.new` 「＋」新建查询标签

kind `control` · status `active` · parent `tabs.strip`

- 样式：尺寸 `min_target`
- 无障碍：可访问名「新建查询标签」
- 图标：`action.new_query`
- 平台差异：Linux：加号使用原生末端动作槽。行为契约 §9 允许非溢出时槽位与最后标签之间留白。
- 同步：Linux done（隔离 X11 test_18_unbound_query.py::test_unbound_queries_and_close_guards 验证加号与 Ctrl+T 创建未绑定草稿且不申请会话。test_20_header_toolbar.py::test_truncated_target_requires_confirmation_for_the_plus 验证可访问描述、确认/取消、失效目标保护与 Ctrl+T 绑定。非溢出时原生动作槽的留白按行为契约 §9 验收。 PostgreSQL 16.16 与 18.7 联合 GTK 核对新查询按目标 Database 建立物理会话，实际返回原生库名，拒绝连接时保持不可执行。）
- 实现备注：四个入口同一条路径，没有旁路：工具条「新建查询」、标签条 ＋、`Ctrl+T`、菜单「文件 → 新建查询标签」；成功后把焦点交给编辑器。使用与工具条相同的目标 tooltip 和可访问描述，摘要截断时显示同一目标确认，继续时校验捕获的目标。普通标签末端的原生动作槽。溢出时位于滚动视口之外。超限时弹 tabs.limit，连点保持单个提示框。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 后端就绪、工作区已建立 | 按导航优先、活动工作区回退解析目标。两者均无目标时可新建独立草稿，无需会话额度；明确不可用时提示。申请独立会话时检查 tabs.limit。PostgreSQL 根据目标的 Database 建立并核对新会话，Schema 名保持独立，SQL 采用新会话的原生名称解析。建立失败时查询不可执行。新建后聚焦编辑器。 | `src/tabs.rs、src/ui.rs（win.new-tab）` |
| key Ctrl+T | 后端就绪、工作区已建立 | 与点 ＋ 同一条 `win.new-tab`：新建「查询 N」并聚焦编辑器；需要申请会话且超限时提示 | `src/ui.rs（Ctrl+T → win.new-tab）、src/tabs.rs` |

### `tabs.strip.menu` 标签右键菜单

kind `control` · status `active` · parent `tabs.strip`

- 无障碍：可访问名「标签右键菜单」
- 原生控件：gtk:AdwTabView setup-menu + GtkPopoverMenu
- 同步：Linux done（test_batch_cancel_stops_at_dirty_instance 与 test_reveal_background_tab_uses_captured_object：真实右键捕获后台实例、定位完整资源、剪贴板复制名称、取消停止批量。隔离 GTK 验证视觉目标集合与异步失败保留额度。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| right_click | 指向标签 | 捕获该实例且保留当前活动页。支持关闭本页、其他、左侧、右侧、全部。批量按视觉顺序捕获固定目标，排除 Objects。取消或关闭失败时停止后续操作，已完成的关闭保留。批量结束按实际存续页恢复活动状态，也保留等待回执期间对存续页的显式激活。 | `src/tabs/strip_menu.rs、src/tabs/close_order.rs` |
| click | 菜单已捕获一个标签实例 | 复制名称使用该实例的原始完整名称。在导航中定位使用捕获的完整目标，未绑定查询没有可执行的定位命令。 | `src/tabs/strip_menu.rs::TabSet::install_strip_menu` |

### `tabs.strip.list` 可搜索标签列表

kind `control` · status `active` · parent `tabs.strip`

- 样式：尺寸 `min_target`
- 无障碍：可访问名「所有标签」
- 图标：`tab.list`
- 原生控件：gtk:GtkMenuButton + GtkPopover + GtkSearchEntry + GtkListView
- 同步：Linux done（test_search_lists_all_tabs_and_filters_locally：列表包含 Objects 和普通实例，按名称或连接上下文过滤、改词和清空，派发计数无变化，选中结果激活指定实例。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 标签栏可用 | 按实际原生页顺序列出全部已打开实例，含 Objects、类型、完整名称、连接和库上下文、活动及未保存状态。输入名称或上下文子串在本地筛选；选择结果按稳定实例激活并定位。 | `src/tabs/strip_menu.rs::TabSet::tab_list_button` |

### `tabs.limit` 「无法新建标签」提示

kind `control` · status `active` · parent `tabs`

- 样式：槽位 `dialogs`；尺寸 `badge_min_height`
- 无障碍：可访问名「无法新建标签」
- 同步：Linux done（tests/ui/linux/results/run.DmA8Fxr9/report.json：8 会话、关闭及申请中占额、满额重绑先释放旧会话、旧服务确认退出后恢复额度。tests/ui/linux/results/run.TIP6OYEv/runner.log：重复与旧进程回执。）
- 实现备注：上限为 8 个独立标签会话。申请中、已建立和关闭待确认均占额；Objects、未绑定草稿与已确认失效的会话不占额。旧进程确认退出后只释放该进程的额度。同一段文案不重复弹：连点 ＋ / Ctrl+T 只留一个框，日志里仍每次记一行拒绝原因。文案不是静默失败：必须同时给出上限、当前占用数量和释放后重试的建议。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 8 个独立会话名额已占用时申请新会话 | 拒绝申请并显示上限和当前占用。保留已有工作区与草稿，已打开对象仍可复用。同一提示已在显示时不重复弹 | `src/tabs.rs:2895、src/tabs.rs:72、src/tabs.rs:59` |
| click | 提示框在显示 | 「知道了」关闭提示框；本次请求不新建任何标签 | `src/tabs.rs:2895` |

### `tabs.query` 查询标签页

kind `container` · status `active` · parent `tabs`

- 样式：槽位 `workspace.content`；尺寸 `gap_page`
- 同步：Linux done（隔离 test_18_unbound_query.py 核对草稿、会话限制、断开与恢复。test_error_query_shows_failure_state 核对查询错误详情。 tests/ui/linux/test_18_unbound_query.py：草稿零 Connect/ExecuteQuery、首次连接后同一实例、SQLite 成功及失败、绑定取消、额度与真实释放。tests/ui/linux/mariadb_catalog_probe.py：首个查询确认目标库，初始库验证失败保留未绑定草稿。 S18 test_28_sql_workspace_layout.py：新建标签、独立比例与专注状态，实际产品三档工作区可用。 S21 隔离运行验证真实 SQLite 查询守卫、MariaDB 会话上下文，以及查询完成才解锁重绑。）
- 实现备注：页内连续排列：查询动作行 → 原生滚动 SQL 编辑器 → 纵向原生分栏的水平把手 → 结果区。查询动作行承载本标签的查询布局入口。全局标题、导航、标签、信息面板和状态栏仍承担各自职责。编辑器与结果各自滚动。每个查询标签独立保留分栏比例、有效分配和专注模式，关闭标签或重启后由新标签默认值重建。动作行最左端是两枚下拉框：连接选择器（`tabs.query.connection_picker`）在前、库选择器（`tabs.query.database_picker`）在后；两枚都**没有可见文字**，可访问名分别是「当前连接」「当前库」。绑定请求可从连接选择器旁取消。查询工具栏 Stop、状态栏行 1 的取消与 Esc 共用查询取消入口。标签提示中的库名和连接名取实际会话上下文。库确认、请求值和选择器见 tabs.query.database_picker。本区只登记查询标签里的编辑器与结果区；表数据页的工具条、筛选、网格、分页、导出归 data_page。查询标签可以先以草稿编辑 SQL，显式绑定成功后使用自己的独立会话；查询执行、取消未结算或事务活动时禁止重绑；允许重绑时依次关游标、断开旧会话、再连接目标，关标签时由 worker 先 Cancel 在途查询、再 Close 游标、最后 Disconnect（§7.1 游标的 Close 时机同口径）。绑定提示、执行前拒绝和断开恢复使用既有查询工具栏。执行进度与结果详情保留在结果区及状态栏。游标的关停时机（§7.1 六条）：重新执行前先关上一个、取消后关、关页后关、读到底由服务端释放、切换标签保留执行归属及游标，隐藏结果不会预取、页面重建 / 窗口关闭时逐个关。8 个独立标签会话限制并发游标的数量。

### `tabs.query.actions` 查询执行工具栏

kind `control` · status `active` · parent `tabs.query`

- 样式：尺寸 `table_top_height`、`table_top_button`、`icon_box`、`table_top_padding`、`table_top_group_gap`、`query_toolbar_item_gap`、`query_toolbar_icon_text_gap`、`query_toolbar_scope_width`、`table_tool_button_radius`、`table_tool_panel_radius`、`gap_xs`；颜色 `window_fg_color`、`popover_bg_color`、`popover_fg_color`、`sqarvo_separator`
- 无障碍：可访问名「查询动作」
- 图标：`query.execute`、`action.cancel`、`query.format`、`query.layout.split`、`workspace.more`
- 原生控件：gtk:GtkButton + GtkMenuButton + GtkPopover + GtkBox
- 同步：Linux done（隔离 test_forced_service_exit_releases_capacity_and_allows_explicit_retry 核对查询操作行的恢复与断开详情。test_whitespace_selection_and_tab_independence 核对执行范围。 tests/ui/linux/results/run.3jtK5EPM/report.json：已绑定 SQL 与行操作；tests/ui/linux/results/run.x16Mog9W/report.json：零连接和未绑定执行禁用；tests/ui/linux/results/run.d98WgmUQ/report.json 状态栏与断连用例通过。 S18 test_28_sql_workspace_layout.py：实际执行请求首批返回前开放结果，空白和未绑定不发送执行请求，专注编辑保留恢复入口。 S21 test_31_sql_toolbar.py、test_31_sql_cancel.py、test_32_sql_execution_range.py、s21_mariadb_execution_probe.py：动态可访问名、真实键鼠和四种执行范围、不可变原文、同会话模式与取消。 S21-R1 test_31_sql_toolbar.py 最终候选核对带文案执行、停止及格式化、真实独立执行范围、三档长名控制和一键布局。 S21-R2 tests/ui/linux/results/run.j794buvm/report.json 核对四种执行范围、Stop 和三档布局，tests/ui/linux/results/run.7uLddtcR/report.json 核对 Escape 和真实取消。 S21-R3 tests/ui/linux/results/run.fqOo1FZG/report.json 核对四种范围、真实鼠标、Scope 与 More Escape、Stop 和三档可达。 Q1 隔离 test_48_dispatch_settlement.py 核对未确认 Execute 禁用原会话重发，重绑后通过手动执行得到新结果。 隔离 q1_mariadb_dispatch_probe.py 核对原生对象不存在的明确拒绝后仍可执行，真实下游断连后禁止重派发。 SQL Server 2022、2025 的隔离 GTK 在真实 GetSessionContext 在途时取消。恢复伴生进程后未派发 SQL，原 SPID 可继续查询。）
- 实现备注：连接与数据库为一组。执行、停止、格式化、布局为同一等间距动作组，按内容自然定宽并垂直居中。组间留白，More 位于最右侧。共享数据页事务工具栏的高度、按钮和图标尺寸。窄窗通过截断长名称与原生横向空间分配保留入口。执行两片共用一个中性圆角外形与细分隔。主按钮显示三角形与「执行」，按智能范围切换可访问名称及 Tooltip。窄下拉拥有独立点击区域、可访问名与 Tooltip。下拉含智能执行、执行全文、执行选区、执行当前语句。主按钮每次按新选区判定。格式化以原有图标和「格式化」文本直达。撤销、重做保留原生键盘操作与 More，查找主要经局部 Ctrl+F；More 保留查找、查找替换、跳行、行注释、折行和行号等局部操作。四个动作共用低强调的圆角、字号、普通、悬停、按下、禁用和原生键盘焦点样式。执行范围与 More 沿用表数据工具弹层的紧凑样式。所有执行入口先检查标签会话、运行状态、脏结果及在途提交。全文和选区的 SQL 原样发送。当前语句基于同一会话的实际方言和原文边界。范围不明确、选区为空白或无法确认会话时保留旧结果。执行接受后保存标签、会话代次、运行序号、实际与请求库、执行原文和原缓冲区字符区间。后续编辑、续拉、跨标签、消息及编辑提交后重跑始终使用该运行归属。「停止」使用已冻结的实心方块与本地化文本，沿用普通主题按钮状态。执行中禁用执行主按钮和下拉，Stop 可用。取消中三者均禁用，等待该轮次的实际结算。普通 Execute 已派发但执行结论未确认时，当前会话的执行按钮和快捷键均不可再派发。补建会话后恢复手动执行。绑定反馈、空 SQL 等操作提示和适用的重启或重新连接入口与操作按钮同一行，tooltip 提供全文。禁用的执行入口保留会话原因。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 会话就绪、空闲且无待提交结果 | 默认按选区或全文执行，或从下拉选择四种范围。执行通过校验后即开放结果区。专注编辑保留恢复入口。 | `src/sql_toolbar.rs、src/sql_page.rs::SqlPage::execute_editor_sql` |
| key Ctrl+Enter | 局部输入未占用此快捷键 | 智能执行。选区存在时发出选区原文，其他情况下发出全文。空白范围被拒绝。 | `src/sql_page.rs::SqlPage::execute_editor_sql` |
| key Ctrl+Shift+Enter | 局部输入未占用此快捷键 | 仅执行光标所在、完整且边界可确认的语句。按当前物理会话的驱动方言分析。MySQL 协议族使用会话确认的 SQL Mode。复杂体、未知模式或无明确范围时保留旧结果并提示。 | `src/backend/execution.rs::RunRequest::resolve` |
| key Esc | 查询在途且局部输入、弹层和分隔控件未处理该键 | 和 Stop、状态栏取消共用同一动作。取消意图只登记一次。断定 Execute 尚未发送时，按已取消结算该次运行并保留原会话；已发送的轮次依真实响应确认完成、取消、失败或未知。空闲时清除当前结果选择。 | `src/sql_page.rs::SqlPage::request_cancel` |

### `tabs.query.connection_picker` 查询标签的连接选择器

kind `control` · status `active` · parent `tabs.query`

- 样式：尺寸 `gap_xs`、`min_target`、`table_top_button`、`table_tool_button_radius`、`table_tool_panel_radius`
- 无障碍：可访问名「当前连接」
- 原生控件：gtk:GtkDropDown
- 同步：Linux done（隔离 test_first_connection_preserves_drafts_and_explicit_binding 和 test_forced_service_exit_releases_capacity_and_allows_explicit_retry 核对原档案绑定、恢复和 SQL 草稿。 tests/ui/linux/results/run.cmSUm8oW/report.json：超长已绑定名可读且窗口仍可缩至 840×600；test_18_unbound_query.py：原生下拉绑定和取消流程。 S21 test_31_sql_toolbar.py 通过三档长连接语义操作；test_28_sql_workspace_layout.py 断言取消中拒绝真实重绑，结算后绑定并独立回读新会话。 S21-R2 tests/ui/linux/results/run.j794buvm/report.json 核对长名与真实绑定，tests/ui/linux/results/run.7uLddtcR/report.json 核对取消期间的绑定守卫。 S21-R3 tests/ui/linux/results/run.Z9pTX62i/report.json 核对原生连接菜单的鼠标打开、Escape、焦点返回及真实重绑。）
- 实现备注：摆放位置是 `tabs.query.actions` 那一行的**最左端**（库选择器之前、会话信息之前）：`parent` 记 `tabs.query` 与 `tabs.query.database_picker` 同一原因（id 已按 `tabs.query.connection_picker` 报备）。原生下拉沿用表数据筛选及排序字段的中性触发区。紧凑弹层沿用普通表工具的框与行高，当前项在末端呈现原生选中标记。**没有可见文字**（改动确认单 #7）：未绑定显示「选择连接…」，下拉框列出已保存档案。绑定在途显示「取消绑定」。列表 = 注册表里**已保存的连接**（连接键 + 公共显示名）；显示名随注册表更新。当前值 = 本标签已结算的连接（`QueryBinding::bound`），由标签写进来。选中**同一条**连接是 no-op：不重建会话、不发任何 RPC（连点也不会多出会话）。目标档案缺少凭据时打开该档案的现有编辑对话框；取消保留草稿及此前的绑定。绑定在途时下拉框置灰并在 tooltip 写「正在把本标签的会话切到「<连接名>」…」：连点不会触发两轮 Connect。连接名空间不足时截断，原生 tooltip 和可访问文本仍提供完整名称。执行、取消中及活动事务时禁用并说明原因。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 当前标签是查询标签，且选中了**另一条**已保存的连接 | 执行或取消未结算时拒绝重绑。重绑本标签的会话，顺序固定：关游标（Close）→ 断开旧会话（Disconnect）→ 用目标连接参数 Connect（与新建标签同一条 `open_tab_session` 路径）。成功后刷新 `GetSessionContext`、把标签请求库**清空**（= 不改会话库）、tooltip 与窗口标题跟随新连接、库下拉候选按目标连接重新取；日志「[tabs] 标签 tab-q1 重绑连接：<旧名> → <新名>」「[tabs] 标签 tab-q1 重绑成功：…」 | `src/sql_page.rs:1581、src/sql_page.rs:1699、src/tabs.rs:3356、src/tabs.rs:2998、src/tabs.rs:563` |
| click | 同上，但目标连接的 Connect 失败（凭据缺失 / 连不上 / 驱动不存在） | **保留原绑定**并按原连接重新建立会话；结果区给出失败原因。恢复原会话或原库失败时保留原归属并标为失连，禁止执行；日志「[tabs] 标签 tab-q1 重绑失败（保留 <旧名>）：<code>」 | `src/tabs.rs:3399、src/sql_page.rs:766、src/sql_page.rs:1699` |
| click | 选中了当前绑定的那条连接 | no-op：不重建会话、不发 RPC，显示回写到绑定值；日志「[tabs] 标签 tab-q1 的连接选择器选中「<名>」= 当前绑定：不重建会话」 | `src/sql_page.rs:1581、src/tabs.rs:3356` |
| click | 有待提交的查询结果变更或活动事务时尝试切换连接 | 提示先处理待提交的结果或活动事务，保留当前会话和已有编辑 | `src/tabs.rs::TabSet::rebind_connection、src/sql_page.rs::SqlPage::has_pending_result_edits` |
| click | 已绑定查询的会话已失效，服务就绪且原会话额度已确认释放 | 查询工具栏「重新连接」可申请该标签原档案的会话，按服务端真值恢复库上下文。保留 SQL，需要用户显式执行。 | `src/sql_page.rs::SqlPage::set_reconnect_available、src/tabs.rs::TabSet::rebind_connection` |

### `tabs.query.connection_picker.cancel_binding` 「取消绑定」

kind `control` · status `active` · parent `tabs.query.connection_picker`

- 样式：尺寸 `table_top_button`、`table_top_padding`、`table_tool_button_radius`
- 无障碍：可访问名「取消绑定」
- 原生控件：gtk:GtkButton
- 同步：Linux done（tests/ui/linux/results/run.x16Mog9W/report.json：取消与关闭申请中的标签均会释放真实迟到的 SQLite 会话。 S21-R3 tests/ui/linux/results/run.Z9pTX62i/report.json 复验经过连接弹层的绑定失败保护与草稿保留。）
- 实现备注：可显示时使用查询工具栏的低强调按钮。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 标签正在申请或切换会话 | 保留 SQL、未保存状态与此前的绑定。回收取消后迟到的会话，清理获确认前保留会话额度。 | `src/tabs.rs::TabSet::cancel_binding、src/backend/worker.rs::TaskUpdate::TabConnected` |

### `tabs.query.database_picker` 查询标签的库选择器

kind `control` · status `active` · parent `tabs.query`

- 样式：尺寸 `gap_xs`、`min_target`、`table_top_button`、`table_tool_button_radius`、`table_tool_panel_radius`
- 无障碍：可访问名「当前库」
- 原生控件：gtk:GtkDropDown
- 同步：Linux done（隔离 q1_mariadb_table_data_probe.py 使用两个原生库名只差一个前导空格的合成库，核对选择器、实际切库回执与 Execute 在 SQL USE 改变会话后的目标。 tests/ui/linux/mariadb_catalog_probe.py：由无默认库档案打开指定库，执行前标题展示已确认的库，SELECT DATABASE() 与同名表数据核对实际目标。隔离 GTK qa_query_target_tracks_the_original_tab_session 验证旧回执不能覆盖实际上下文。 S21 s21_mariadb_execution_probe.py：真实 START TRANSACTION 锁定库选择器，ROLLBACK 复原，并核对物理 SQL 模式。 S21-R2 tests/ui/linux/results/run.yxUJ32u8/report.json 核对真实库选择可达、活动事务禁用及回滚后恢复。 S21-R3 tests/ui/linux/results/run.oueCXu0Z/report.json 核对真实库下拉键鼠、回焦、切库回读及事务禁用。 test_english_catalog_placeholder（run.I6pmoV1h）通过隔离 MariaDB 双库夹具读取未指定时的选中项及实际列表首项，均为 No database selected。 SQL Server 2022/2025 的隔离 GTK 核对原生 USE 成功与失败、同物理 SPID 和事务状态。选择器的原生切库成功回执被扣留时，界面请求释放原物理会话、保留 SQL 草稿并禁止执行。）
- 实现备注：摆放位置是 `tabs.query.actions` 那一行的左端、**连接选择器之后**（会话信息之前）：`parent` 记 `tabs.query` 是因为 id 的层级规则要求 `tabs.query.actions.*` 前缀，而本组件的 id 已按 `tabs.query.database_picker` 报备、不再改名。原生下拉沿用表数据筛选及排序字段的中性触发区。紧凑弹层沿用普通表工具的框与行高，当前项在末端呈现原生选中标记。**没有可见文字**（改动确认单 #7）：原来那行「库」caption 已删，界面上只有下拉框本身；层名（库 / Schema）只出现在 tooltip 与可访问名「当前库」里。显示以 `ConnectionService` 返回的实际库上下文为准。没有默认库时显示「未指定库」（ADR 0030 §7）。SQL Server 在同一会话回读后同步显示与执行目标。其他驱动保留原请求库（§8）。列表首项「未指定库」及当前库未指定时的显示和提示跟随界面语言，文案见 `tabs.picker_catalog_unspecified`。能力级不可用：驱动未在 `ConnectResponse.capabilities` 里声明 `session_catalog_switch` 时**整枚不渲染**（SQLite 的 main / temp / ATTACH 没有「切当前库」这个概念）——不是灰块、不是禁用，是根本没有这枚控件。会话未就绪、执行中、取消未结算或有未提交事务时**可见但禁用**，并用 tooltip 说明原因（「会话尚未建立：等标签会话就绪后才能切换库」/「事务已打开：先提交或回滚，再切换库」）。事务中切库由服务端返回 FAILED_PRECONDITION（`mariadb.catalog_switch_in_transaction`）。选中后走 `SetSessionContext`，用返回的上下文回读真值并刷新选择器与标签 tooltip。服务端拒绝切换时，查询页显示原生错误并恢复选择器此前的值（§6）。列表项 = 可见库，来源于既有 `MetadataService.ListNodes`（目录层：`parent.kind = CATALOG` 且不带名字，一页 500；SQL Server 从空根读取 Database），首次需要时取一次并**按连接键**缓存（同一条连接的多个查询标签共用一份）。取不到时浮层里只给一行说明，不编造条目。标签 tooltip 的库段同步改成真值（无真值写「未指定」），不再写死「默认」；库名不进状态栏（v0.2.3.3）。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 新建查询命令捕获了明确的库或 Schema | 支持切换的驱动通过 SetSessionContext 应用目标。SQL Server 从 Schema 打开时使用所属 Database。其他驱动读取会话当前上下文并核对目标。服务端确认目标后才启用查询操作，并以实际库更新选择器、标题和标签提示。 | `src/tabs.rs::TabSet::on_session、TabSet::update_catalog_context` |
| load | SQL Server 查询标签从原生 T-SQL 取得库上下文 | 手写 USE 生效后，以原物理会话的回读更新选择器、请求库和事务状态。关闭旧游标后，执行前重新核对同一会话的数据库和事务状态。核验失败时保留原会话并提示重试。核验成功后直接在当前库执行，事务提交和回滚沿用该会话。 | `src/tabs.rs::TabSet::update_catalog_context、src/backend/worker.rs::dispatch_accepted_run` |
| click | 会话已就绪、没有未提交事务，驱动声明了 session_catalog_switch，且用户在下拉里选中了另一个库 | 发 `SetSessionContext` 时原样传递目录返回的库名，保留有效前导空白。切换在途期间暂停会话操作。确认回执与请求逐字一致后，才以原始库名刷新选择器、标签提示和后续执行目标。回执指向另一库时释放该标签会话并保留草稿。 | `src/tabs.rs::TabSet::select_catalog、src/backend/query.rs::set_session_context_request、src/backend/query.rs::execute_request` |
| click | 同上，但服务端拒绝切换（事务中 / 无权限 / 库不存在 / 后端未实现） | 查询页显示该失败（`QueryFailure` 的结论 + 后端错误码）；选择器显示恢复成原值（服务端真值），标签请求用的 catalog 不变。SQL Server 须重新核对同一会话的原 Database 后才能恢复执行，无法核对时释放标签会话并保留草稿。 | `src/tabs.rs:3076、src/sql_page.rs:1411、src/sql_page.rs:982` |
| click | 选择器已渲染且可用，下拉首次展开（该连接还没有库列表缓存） | 按连接取一次 `ListNodes`（目录层）并缓存；取到后把库名填进列表，取不到就在浮层里留一行「取不到库列表：<原因>」，不摆假库名 | `src/tabs.rs:2943、src/tabs.rs:2975、src/sql_page.rs:1371、src/backend/metadata.rs:545` |

### `tabs.query.layout` 查询布局

kind `control` · status `active` · parent `tabs.query`

- 样式：槽位 `workspace.content`；尺寸 `table_top_button`、`icon_box`、`query_toolbar_item_gap`、`table_tool_button_radius`
- 无障碍：可访问名「查询布局」；Tab 查询工具栏编辑组，位于格式化之后
- 图标：`query.layout.split`、`query.layout.editor`、`query.layout.results`
- 原生控件：gtk:GtkButton
- 同步：Linux done（S18 与 S18-R1 的 test_28_sql_workspace_layout.py：三档通过 AT-SPI 名称「查询布局」定位，原生鼠标和键盘打开同一菜单，执行中与可恢复状态有无障碍描述。真实 SQLite 覆盖无结果禁用原因、两种专注和恢复、SQL 选区与撤销、已加载行和编辑草稿保留、布局零业务 RPC。 S21-R1 test_28_sql_workspace_layout.py 最终候选核对三态循环、无结果跳过、分栏比例、焦点及草稿保留和零额外查询。 S21-R2 tests/ui/linux/results/run.j794buvm/report.json 核对三档的布局三态、无结果跳过和零额外 RPC。 S21-R3 tests/ui/linux/results/run.fqOo1FZG/report.json 和 tests/ui/linux/results/run.Z9pTX62i/report.json 核对三态、无结果跳过、状态恢复及零额外 RPC。）
- 实现备注：纯图标表达当前布局，Tooltip 说明下一次点击目标。中性圆角背景持续可见。保持独立于编辑器及结果区的挂载状态，结果专注时顶部入口仍可达。复用本标签原生分隔组件与已有焦点、比例和可用性状态。切换时保留 SQL、选区、光标、滚动、撤销、结果和草稿；同一查询标签的状态独立。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 当前标签是查询标签 | 单次点击在上下分屏、专注编辑、专注结果之间按此顺序循环。无可展示的结果区时跳过专注结果并继续让编辑器独占可用区域；返回分屏时恢复原比例。切换没有动画、业务 RPC 或自动续拉。 | `src/sql_toolbar.rs、src/sql_page.rs::SqlPage::set_layout_mode` |

### `tabs.query.editor` SQL 编辑器

kind `control` · status `active` · parent `tabs.query`

- 样式：尺寸 `gap_md`、`gap_sm`、`font_data_cell`、`font_weight_ui`、`query_editor_min_height`、`query_editor_status_height`、`query_editor_ratio`、`query_completion_row_height`、`query_completion_name_chars`、`query_completion_detail_chars`、`font_status`、`icon_box`、`gap_xs`、`gap_xxs`、`radius_sm`、`table_top_button`、`table_tool_button_radius`；颜色 `popover_bg_color`、`popover_fg_color`、`sqarvo_overlay`、`sqarvo_brand_soft`、`sqarvo_brand_on_soft`、`accent_bg_color`、`accent_fg_color`
- 无障碍：可访问名「SQL 编辑器」；Tab 新建查询标签后自动获得焦点
- 原生控件：gtk:GtkSourceView
- 平台差异：Linux：字体族跟随 GTK 系统等宽字体。SQL 语法色由 GtkSourceView 原生 StyleScheme 资源提供，编辑反馈继承底层方案，细则见设计原则的 SQL 编辑器一节。
- 同步：Linux done（隔离 runner 的 test_29_sql_editor.py：原生键盘缩进、反缩进、行注释和撤销重做，反向逻辑行选择，独立横纵滚动，三档与深浅方案，查询标签历史隔离，ReadOnly 键鼠和 AT-SPI 拒绝编辑。Ctrl+Enter 与真实右键分别执行正反 Unicode 选区，独立 SQLite 回读仅命中两条选中语句，且本地编辑零额外业务 RPC。 S19-R1 定向复验原生编辑、深浅状态切换、双向滚动、真实 Unicode 选区执行及分屏专注恢复。 S20 隔离 test_30_sql_completion.py、test_30_completion_lifecycle.py、test_30_editor_panel.py 和两个 MariaDB probe 核对原生键鼠与撤销、两类真实数据库、元数据迟到/失效、局部查找替换和跳行。S20-R1 在真实 SQLite 和 MariaDB 逐页对比原生候选名称与数量，核对投影、限定库及别名、JOIN ON 作用域、DISTINCT 替换边界、非首行鼠标接受和一次撤销。 S21-R1 test_30_editor_panel.py 和 test_31_sql_cancel.py 核对 Ctrl+F 焦点分派、已有查找回焦、Esc 先处理局部对象及 S20 保真格式化。 S21-R2 tests/ui/linux/results/run.7uLddtcR/report.json 核对查找默认折叠、鼠标导航、正则及替换、焦点及 Escape。 S21-R3 tests/ui/linux/results/run.Z9pTX62i/report.json 复验 Ctrl+F 焦点分派、查找 Escape 与格式化撤销。 S30 test_45_structure_linkage.py::test_other_query_tabs_get_fresh_completion_after_structure_change 核对 SQL 改列后另一查询标签取得新字段；completion_invalidation_respects_qualified_relations_and_view_dependencies 验证跨库限定、同库其它表及依赖视图匹配。 SQL Server 2022/2025 实测 Schema 补全、GO 批次结构变更、同作用域缓存先命中再失效及树与 Objects 重读。 隔离 d03_postgresql_routing_probe.py::test_postgresql_from_completion_uses_current_database_schemas 验证 FROM、当前库的 Schema、限定表及查询结果。 PostgreSQL 18.7 同用例验证未加引号的大写 Schema 和事务期间无 ListNodes 或 GetColumns 派发。 隔离 s20_mariadb_completion_probe.py::test_mysql_family_from_completion 在 MariaDB 11.4.13、MySQL 8.4.13 核对 FROM、对象候选及库名前缀。）
- 实现备注：连续式原生滚动编辑区，局部状态与选项属于编辑器一侧。分栏最小高度目标使用 query_editor_min_height。每实例拥有专用缓冲区和撤销历史。公共组件提供 Query、View、ReadOnly 三种配置，查询页使用 Query。ReadOnly 提供选择与复制，程序化加载走受控入口。实际绑定驱动提供方言身份。优先使用已安装的驱动语言定义，MariaDB 可采用 MySQL 定义。缺少适用定义时使用通用 SQL 高亮，状态栏保留真实方言并说明回退。高亮只用于编辑显示。SQL Server 使用 T-SQL 高亮和既有 GO 批次边界。默认查找行依次显示高级选项展开图标、查找输入、匹配计数、上一处、下一处、关闭。搜索选项默认折叠，展开、替换或跳行各按当前操作显示所需控件。浮层从编辑器上沿及尾侧内缩 gap_md。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 已收到同连接的受影响结构范围 | 按元数据请求的库、限定对象和已解析视图依赖淘汰旧候选，忽略过期回包。SQL Server 按 GO 批次的执行结果更新受影响的资源树、Inspector、已打开数据页和补全缓存。条件 DDL 的候选范围保守失效。Schema 限定的候选用当前 Database 和 Schema 匹配。其它连接、库及已证实不受影响的关系保持原缓存。 | `src/tabs/structure.rs、src/tabs/assist.rs` |
| load | 新建查询标签成功 | 键盘焦点直接落在编辑器上。默认显示逻辑行号、当前行高亮和括号匹配，关闭自动折行，可独立横滚与纵滚。未绑定时采用通用 SQL。 | `src/sql_page.rs:SqlPage::new、src/sql_editor.rs:SqlEditor::new` |
| key Ctrl+Enter | 编辑器有焦点 | 有选区仅执行精确原文，无选区执行全文；与动作行共用状态校验。原生编辑弹层和输入法组合优先处理按键。 | `src/sql_page.rs:SqlPage::execute` |
| right_click | 编辑器存在非空文本选区 | 首项显示「执行选中内容」，原生编辑项保持原顺序；纯空白选区或不能执行时首项禁用。动作触发时重新读取选区，若选区已失效则忽略。无选区时不显示该项。 | `src/sql_page.rs:SqlPage::connect_execute_controls` |
| key Tab / Shift+Tab / Enter | 可编辑的 SQL 缓冲区有焦点 | Tab 按四空格的制表位缩进，Shift+Tab 反缩进，选区操作作用于相交的逻辑行并保留选区方向。Enter 沿用当前行缩进。 | `src/sql_editor.rs` |
| key Ctrl+/ / Ctrl+Z / Ctrl+Shift+Z | 可编辑的 SQL 缓冲区有焦点 | 当前逻辑行或选中的逻辑行切换行注释，整次切换可撤销。撤销和重做作用于当前编辑器的原生历史。 | `src/sql_editor.rs` |
| load | 新建查询标签（尚无可用结果） | 编辑器占满整个内容区：结果区与分隔把手隐藏（GtkPaned 对隐藏子节点不测量也不绘制把手） | `src/sql_page.rs:SqlPage::apply_workspace_layout` |
| key Ctrl+Space / Up / Down / Enter / Tab / Escape | 当前查询编辑器有焦点，光标处于可分析的 SQL 文本 | 普通输入两字符或显式请求显示原生候选；点号及关键子句后的空格按上下文触发。依据光标的语法位置筛选候选：语句起始给相符的关键字，SELECT 投影给通配符、适用的修饰词、函数及可靠字段，FROM/JOIN 给适用的库、Schema、表和视图，谓词与排序按表达式位置提供候选。限定库后只列该库可见的对象。PostgreSQL、MariaDB 和 MySQL 的 SELECT * 后提示 FROM。完整输入 FROM 后，PostgreSQL 提示当前数据库可见的 Schema，输入 Schema 和点号后提示该 Schema 内可见的表和视图。PostgreSQL 补全按原生大小写规则解析标识符，事务打开或状态未确认时仅提供本地候选。MariaDB 和 MySQL 按当前会话提示可用库、表和视图。SQL Server 两段式对象名按当前 Database 的 Schema 查找表、视图及可靠字段。别名点号后只列可靠对应字段；上下文不足时不猜测远端对象。候选名称与次要的种类或字段类型说明分列，已明确的作用域不重复显示；方向键选择，Enter、Tab 或鼠标接受，一次撤销恢复原输入。弹层先处理 Escape。 | `src/sql_editor/completion.rs、src/tabs/assist.rs` |
| key Ctrl+F / Ctrl+Alt+F / Ctrl+H / Ctrl+G / Escape | 编辑器内操作 | 编辑器内 Ctrl+F 打开右上角悬浮查找，面板内 Ctrl+F 聚焦现有查找输入，Ctrl+Alt+F 保持兼容。面板不挤占编辑区域，提供查找、替换和逻辑行跳转。查找支持大小写、全词、正则、计数和前后导航；可单次或全部替换。错误正则显示引擎原因，全部替换可一次撤销。关闭按钮和 Escape 关闭面板并归还焦点；每次 Escape 只作用于当前最高优先级。 | `src/sql_editor/panel.rs` |

### `tabs.query.editor.status` 编辑器状态

kind `control` · status `active` · parent `tabs.query.editor`

- 样式：尺寸 `query_editor_status_height`、`font_status`、`gap_sm`、`gap_md`
- 无障碍：可访问名「编辑器状态」；Tab 状态标签不接受键盘焦点
- 原生控件：gtk:GtkBox + GtkLabel
- 同步：Linux done（隔离 runner 的 test_29_sql_editor.py：AT-SPI 读取分组「编辑器状态」及通用 SQL / SQLite、光标第 2 行第 41 列、Spaces:4 和 UTF-8，确认 SQLite 使用通用高亮时的可访问描述。 S19-R1 定向复验 SQLite 状态组、各字段及实际光标行列的可访问读取。隔离 GTK 功能用例 sql_dialect_status_tracks_the_bound_driver 验证连接驱动变化后编辑器显示 MySQL、PostgreSQL、SQL Server、SQLite，以及解绑后显示通用 SQL。）
- 实现备注：状态栏两侧内容垂直居中，局部选项按钮的纵向自然尺寸受整行度量约束。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 编辑器可见 | 显示实际方言、以一为起点的逻辑光标行列、Spaces:4、UTF-8。切到 MySQL、PostgreSQL 或 SQL Server 会话后使用对应引擎名称，安装的 GtkSourceView 无法载入对应语法时，状态说明使用通用 SQL 高亮。UTF-8 表示内存缓冲区编码。 | `src/sql_editor.rs` |

### `tabs.query.editor.options` 编辑器选项

kind `control` · status `active` · parent `tabs.query.editor`

- 样式：尺寸 `query_editor_status_height`、`table_tool_panel_radius`、`table_tool_button_radius`、`table_top_button`、`table_top_padding`、`gap_xs`、`gap_xxs`、`font_weight_menu`
- 无障碍：可访问名「更多编辑操作 / 编辑器选项」；Tab 查询编辑器使用工具栏 More，编辑器有焦点时可按 F6 聚焦
- 原生控件：gtk:GtkMenuButton + GtkPopover + GtkCheckButton
- 同步：Linux done（隔离 runner 的 test_29_sql_editor.py：真实鼠标和 F6、Enter 均可进入选项，原生键盘操作 AT-SPI 命名的勾选控件，Escape 返回。折行收回横向滚动范围，行号可切换，逻辑行数与 SQL 内容保持，选项按标签独立。 S19-R1 定向复验三档可达，键盘与鼠标打开、原生选项切换及焦点恢复。 S20 隔离 test_30_editor_panel.py 通过格式化选区、全文、整次撤销和边界拒绝。 S21 test_31_sql_toolbar.py、test_30_editor_panel.py、test_29_sql_editor.py：三档 More 与编辑工具，沿用 SQL 编辑器原生选项，键鼠可达。 S21-R1 test_31_sql_toolbar.py 与 test_29_sql_editor.py 核对最右 More、原有撤销重做键及局部选项。 S21-R2 tests/ui/linux/results/run.j794buvm/report.json 核对 More 的键鼠入口和查找/跳行，tests/ui/linux/results/run.7uLddtcR/report.json 复验格式化与撤销。 S21-R3 tests/ui/linux/results/run.fqOo1FZG/report.json 核对三档 More、键盘与鼠标入口、Escape 及焦点。）
- 实现备注：查询页 More 使用普通表工具弹层的紧凑样式。动作行和勾选行共享菜单行高、水平内距及圆角，原生选中状态与焦点保留。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 编辑器可见 | 查询页右端 More 提供撤销、重做、查找、查找替换、跳行、行注释、折行及行号。其他模式的局部选项包含原生折行、行号勾选选项。更改仅作用于当前编辑器，保留 SQL、选区和撤销历史。 | `src/sql_editor.rs` |
| click | 可编辑的 SQL 缓冲区 | 工具栏「格式化」优先处理选区，否则处理全文。基于完整原文检查边界，保留每个有效 token、字面、注释与相邻关系，验证成功且编辑上下文仍一致才执行一次可撤销替换。 | `src/sql_editor/format.rs` |

### `tabs.query.state` 结果区状态行

kind `control` · status `active` · parent `tabs.query`

- 样式：尺寸 `font_status`、`gap_xl`、`spinner_px`；颜色 `warning_color`
- 无障碍：可访问名「查询状态」
- 同步：Linux done（隔离 test_unverified_result_edit_reports_reason_in_existing_result_status 与 test_error_query_shows_failure_state 核对结果区原因、运行错误与零编辑写入。 S22 tests/ui/linux/test_35_sql_result_lifecycle.py 与 test_31_sql_cancel.py：真实续批错误、限额、取消竞争、确认释放前的守卫及保留记录。 历史证据。 tests/ui/linux/test_18_unbound_query.py：绑定失败后 SQL 保留。tests/ui/linux/test_03_sql.py：查询错误、执行及结果状态。tests/ui/linux/mariadb_catalog_probe.py：拒绝库保留草稿、禁止执行，收到实际会话释放回执。 S21 test_31_sql_cancel.py：实库自然完成和失败、流式取消、取消期间动作禁用、事务存续与编辑器弹层优先。 S21-R2 tests/ui/linux/results/run.jz3FWLX7/report.json 核对等待首批时显示执行中、完成后消失，tests/ui/linux/results/run.7uLddtcR/report.json 核对取消状态。 Q1 隔离 test_48_dispatch_settlement.py 核对AT-SPI 读取执行未确认文案，执行中提示消失。 隔离 q1_mariadb_dispatch_probe.py 核对真实 MariaDB 带代码的连接中断显示执行结论未确认。）
- 实现备注：执行结论、全轮读取与当前结果的读取状态各有依据。触顶及读取失败后等待确认关闭。未确认关闭时保留数据和执行守卫，可重试关闭。状态具有稳定文案。执行中显示进度，取消中等待实际回执。取消无法确认时阻止继续执行，断开独立呈现。已取到的行保持可读。普通 Execute 缺少执行回执时（含带驱动代码的连接中断或响应超时），状态行写「SQL 已派发，执行结果无法确认。」并结束执行中状态。收到查询 ID 前登记取消意图。完整自然完成时保留实际结果；若仍有未读结果则对该 ID 发一次 Cancel，再等待游标关闭。同一轮次迟到回执只能更新该轮次。取消查询不回滚事务。正常完成不再常驻「已完成 · 已加载 N 行 · 共 N 行」（v0.2.5 去掉）：只有失败 / 触顶 / 取消 / 断连 / 执行中需要一句话时才对用户显示。状态或反馈更新可以从隐藏状态重新显示该行。状态行紧接单行工具栏，工具栏高度不受状态切换影响。结果不可编辑时，状态栏编辑入口保留具体原因。尝试编辑格子或粘贴后，结果区既有状态详情显示当前原因。Error / Cancelled 下保留已加载行——状态说「失败」不等于把数据抹掉；触顶（客户端结果集上限）单独一态，不能显示成「查询失败」。Linux 同一状态集合的措辞：「执行中…」/「空结果集 · 共 0 行」/「错误 · 已保留 N 行」/「已取消 · 已保留 N 行」/「已达客户端上限 · 已保留 N 行」/「已断开 · 已保留 N 行」。多语句脚本（#190 / #231）：失败且 trailing metadata 两键齐全时，错误说明前加「前 N-1 条已执行，第 N 条失败」口径（失败语句的错误行写在消息页，见 tabs.query.results.message）；已执行但结果未返回的语句用独立占位态「已执行 · 结果未返回」（Undelivered，与「无结果集」区分：前者本有结果集但后端未保留游标）。每条语句的状态独立回写，切换结果集时状态行随当前呈现的那一个变。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 结果区状态变化（含连接申请失败） | 显示执行进度、结果为空、具体失败、取消回执、断开或用户尝试编辑时的只读原因。错误与取消下保留已加载行。连接申请失败的原因进入查询工具栏，保留原 SQL、未保存状态与此前确认的绑定。收到真实关闭回执后归还会话额度。 | `src/results.rs:1370、src/sql_page.rs:617、src/sql_page.rs:643` |
| load | 语句没有结果集（UPDATE / INSERT / DDL） | 已确认 DML 影响行数时显示「影响 N 行」。其他无结果集语句显示已完成的执行结论。 | `src/sql_page.rs:551、src/sql_page.rs:555` |

### `tabs.query.results` 结果区

kind `container` · status `active` · parent `tabs.query`

- 样式：槽位 `workspace.content`；尺寸 `gap_xl`、`gap_sm`、`table_grid_inset`、`query_results_min_height`、`query_result_toolbar_height`、`query_result_toolbar_padding`、`table_top_padding`、`query_result_toolbar_gap`、`query_result_button_padding`、`table_tool_panel_radius`、`gap_xs`
- 无障碍：可访问名「结果区」
- 同步：Linux done（Arch 隔离入口 test_49_sql_files.py 验证脚本成功与真实零行、同页执行和 CSV、结果切换、失败及取消；独立只读连接确认 INSERT 一次。 S22 tests/ui/linux/test_33_sql_result_toolbar.py 与 test_35_sql_result_lifecycle.py：独立网格、零行结果保留列头、延迟首拉和跨槽批次。 历史证据。 §5.11 版面收敛；ResultsView::new 的装配（src/results.rs:730）与 `.sqarvo-table-frame`；#189 显隐 src/sql_page.rs:2252（show_results）/ 2265（hide_results）；#231 定稿版式由编排者亲跑 tests/ui/linux/test_03_sql.py 10/10 PASSED（dbus-run-session 私有会话总线 + SQARVO_UI_BIN=worktree debug 二进制 + SQARVO_BACKEND_BIN=backend debug 二进制 + GDK_BACKEND=x11 DISPLAY=:0，隔离 XDG；本次复核再跑一次仍 10/10 PASS）：4 语句脚本可见页签 ["messages","summary","results"]、「结果」页签只 1 枚、默认页 results；20 条多行 INSERT 可见页签 ["messages","summary"]（没有「结果」）、默认页 messages、窗口外框宽 1400 → 1400（`[layout-audit] 1200x800` 与 `960x640` 均「14 项中 0 项超限」，修复前基线 3472）；AT-SPI 子树每个节点恰好 1 份（换原生 gtk::Stack 后 3 refs / 3 distinct）；单测 cargo test 494 passed / clippy --all-targets -- -D warnings 0 警告 / fmt 通过 S15-R2：结果区显示，消息、摘要和结果页可切换，结果网格返回后保留行。tests/ui/linux/results/run.vO4zDNJo/report.json S18 test_28_sql_workspace_layout.py：首批返回前可用、显隐与焦点、真实 SQL 查询、取消保留结果、未读结果显式 Close。 S21-R1 test_33_sql_result_toolbar.py 最终候选在三档深浅主题按语义核对查询结果工具栏、按钮、状态圆点、可用导出及关闭。 S21-R2 tests/ui/linux/results/run.jz3FWLX7/report.json 核对三档原生工具栏、状态行、导出及活动游标。 S21-R3 tests/ui/linux/results/run.eSQcLe8p/report.json 核对真实分屏、结果状态行、三档主题及导出和关闭。 Q1 隔离 test_48_dispatch_settlement.py 核对真实成功回执被截断后无结果行，摘要不显示成功和影响行数。 隔离 q1_mariadb_dispatch_probe.py 核对原生 DDL 已生效但应答丢失时结果区不出现成功结果。）
- 实现备注：每组保存独立行库、列定义、读取状态和呈现状态。在途批次使用发起时的结果身份、查询代次和游标；不随当前选择漂移。参见 docs/architecture/sql-result-lifecycle.md。查询导出持有原结果身份。目标文件确认或导出批次发现结果已换成其他轮次或结果集时停止并清理临时文件。运行 SQL 文件只有在收到成功回执后才在状态行显示「脚本执行结束，未保留结果集」，不显示空结果集或零行总数。后续普通查询按本轮结果显示，真实空结果仍显示零行。查询结果工具栏是单行语义分组。左侧依次为结果集下拉、消息、摘要、结果，右侧为状态圆点、导出与关闭。弹性空间分隔两组；结果集文字可省略，工具栏保持单行。特殊状态和反馈可在内容上方显示。工具栏高度包含上下留白，外沿无额外边框或空行。结果状态及反馈只在有内容时独立显示。导出弹层沿用表数据工具弹层的紧凑样式。「结果」页显示原生网格或对应占位内容。取消、错误、断连之后已加载的行仍可查看；表头与网格尺寸沿用原规则。普通 Execute 已派发但缺少回执时，结果区保留，默认显示消息，没有该轮结果网格或确认的影响行数。结果页网格使用与表数据页一致的 S11 轻量外部布局及 table_grid_inset。不摆 `图例：NULL=…` 这类常驻说明（v0.2.5 去掉）：NULL 由单元格自己渲染（斜体 + 降透明度），不靠图例解释。逐语句文本只进入当前执行消息页。诊断日志记录摘要数量和内部查询 ID。新标签结果区隐藏。实际执行开始即开放，普通模式显示分栏，专注编辑模式保留用户选择并提供恢复入口。隐藏结果保留资源与编辑状态，关闭结果走 tabs.query.results.close。显示后按默认页规则落页，续批不改用户手动选择。最小高度随密度档（query_results_min_height）；显示时编辑器:结果区默认 query_editor_ratio（0.4），可拖动调整（见 tabs.query.splitter）。「结果」页签按**有无结果集**显隐（#231）：任一语句带结果集才出现；全写脚本 / 脚本失败时整页 set_visible(false)，页签条上只剩 消息 / 摘要（不摆一枚永远空的页签）。「结果」页签**恒为 1 枚**，不按结果集拆页签——多结果集通过共用工具栏的下拉访问（tabs.query.results.result_picker）。多语句脚本（#190 / #231）：每个结果集一份独立网格状态（行模型 / 列 / 已加载行数 / 截断计数 / 游标），换入换出时已加载行不丢；续拉（FetchBatch）跟当前选中的结果集走。默认呈现**第一个**结果集（#190 的「最后一条 SELECT」在定稿版式下退役）。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 查询通过校验并开始执行 | 立即使结果区可用。分屏模式同时显示编辑器和结果，专注模式保持并可随时恢复。空白或未绑定请求保留已有结果。 | `src/sql_page.rs:SqlPage::execute_sql` |
| load | 新建标签，或「关闭结果区」完成 | 结果区隐藏：把手不可见也不可交互（GtkPaned 原生行为），编辑器占满整页；三页签与页内容随整体隐藏 | `src/sql_page.rs:376、src/sql_page.rs:2265、src/sql_page.rs:2378` |
| load | Execute 终态响应到达（首批到达 / 单语句读完 / 写语句完成 / 失败）；取消（mark_cancelled）与触顶（show_limited）只刷新内容、不抢用户当前页 | 按 default_tab_for 落默认页：任意语句有结果集 → 「结果」；全写脚本 → 「消息」；执行失败 → 「消息」并写错误行；还没有任何逐语句结论（防御路径）→ 「结果」。默认页是「结果」但没有结果集时改落「消息」（「结果」页签此时不出现，不能把用户送到不可达的页）。本轮用户已主动选择的可用视图保留 | `src/sql_page.rs:274、src/sql_page.rs:1241、src/sql_page.rs:871、src/sql_page.rs:914、src/sql_page.rs:933、src/sql_page.rs:1036、src/sql_page.rs:1072` |
| click | 结果区可见（视图按钮位于工具栏左侧） | 外层 gtk::Stack 换页（消息 / 摘要 / 结果）；只换显示内容，不触发查询、不改显隐、不动网格状态 | `src/results.rs:690、src/results.rs:723、src/results.rs:1489、src/results.rs:1495` |
| load | 多语句脚本执行成功且没有任何结果集（全是写语句） | 默认落「消息」页：日志逐条给完整 SQL + `> OK` / `> Affected rows: N` + `> Query Time:`；「结果」页签整页隐藏（页签条只剩 消息 / 摘要），不摆「无结果集」空页签 | `src/sql_page.rs:274、src/sql_page.rs:1241、src/sql_page.rs:1391、src/statements.rs:486` |
| load | 脚本里一个结果集都没有（全写 / 多语句失败） | 「结果」页签 set_visible(false)：页签条上不出现这一枚；若当前正停在「结果」页先把用户放回「消息」，不留不可达的当前页 | `src/results.rs:1377、src/sql_page.rs:886、src/sql_page.rs:1391、src/sql_page.rs:1444` |

### `tabs.query.results.views` 结果区页签（消息 / 摘要 / 结果）

kind `control` · status `active` · parent `tabs.query.results`

- 样式：尺寸 `query_result_toolbar_button_height`、`query_result_toolbar_gap`、`query_result_button_padding`、`query_result_icon_label_gap`、`icon_box`、`table_tool_button_radius`
- 无障碍：可访问名「结果视图页签」
- 原生控件：gtk:GtkStack + GtkToggleButton
- 同步：Linux done（AT-SPI 只读实测（d781576 换原生容器后复测，本轮定稿版式再验）：1 组 page tab list name='结果视图页签' + 三枚 page tab「消息 / 摘要 / 结果」（selected / pressed 态随当前页），未复现 AdwViewSwitcher 窄/宽两枚同名对象；tests/ui/linux/test_03_sql.py 10/10 PASSED（编排者复跑，跑法见 tabs.query.results evidence）：test_results_view_tabs_exist_and_switch（三页签都在、单语句默认 results、切摘要读到键值、切消息读到完整 SQL + `> OK`、回结果页 3 行）、test_no_results_tab_when_all_writes（全写脚本 page tab 列表恰为 ['消息','摘要']） S21-R1 test_33_sql_result_toolbar.py：真实独立可选按钮、唯一选中、首批保持用户选页、结果身份及活跃游标零额外续拉。 S21-R2 tests/ui/linux/results/run.jz3FWLX7/report.json 核对互斥视图、首批尊重用户选择及零额外查询。 S21-R3 tests/ui/linux/results/run.eSQcLe8p/report.json 核对互斥选择与消息/摘要的结果集身份、活动游标零额外 RPC。）
- 实现备注：同一横向工具栏中依次提供「消息」「摘要」「结果」独立图文圆角按钮，按内容自然定宽。和结果选择器共用中线、控件高度、圆角和相邻间距，当前视图采用较深的中性选中填充。原生 GtkStack 是当前页的唯一状态。三个按钮形成互斥的逻辑视图组；可访问性名称与 Tooltip 独立，当前页同步暴露选中状态。消息和摘要针对当前整个执行轮次。切回结果页保留本轮此前所选结果。初次响应及后续批次保留用户已主动选择的可用视图。真值不存在结果集时隐藏结果按钮。具有列定义的空结果集也可打开结果视图。每个可访问内容节点只枚举一次。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 结果区可见（按钮与结果工具栏同显隐） | 外层 gtk::Stack 切到「消息 / 摘要 / 结果」；功能断言只读当前可见页（实测口径：结果区子树里每个可访问节点恰好枚举一次，3 refs / 3 distinct D-Bus path，见 tabs.query.results evidence） | `src/results.rs:723、src/results.rs:1489、src/results.rs:1495` |
| load | Execute 响应后结果区显示 | 按默认页规则落页（有任意结果集 → 「结果」；全写 / 失败 → 「消息」；取消与触顶不抢用户当前页；默认页是「结果」但没有结果集时改落「消息」） | `src/sql_page.rs:274、src/sql_page.rs:1241、src/results.rs:1489` |
| load | 本轮脚本有没有结果集发生变化（首批 / 多语句首批 / 多语句失败） | 「结果」页 set_visible(有结果集)：没有结果集时页签条上不出现这枚（只有 消息 / 摘要）；当前正停在「结果」页时先切回「消息」 | `src/results.rs:1377、src/sql_page.rs:886、src/sql_page.rs:1391、src/sql_page.rs:1444` |

### `tabs.query.results.message` 消息页（语句日志）

kind `control` · status `active` · parent `tabs.query.results`

- 样式：尺寸 `gap_sm`、`gap_xl`
- 无障碍：可访问名「语句日志」
- 原生控件：gtk:GtkTextView（只读、等宽）∈ GtkScrolledWindow（横向策略 Never）
- 同步：Linux done（Arch 隔离入口 test_49_sql_files.py 验证脚本成功与真实零行、同页执行和 CSV、结果切换、失败及取消；独立只读连接确认 INSERT 一次。 S22 tests/ui/linux/test_34_sql_execution_report.py 与 test_33_sql_result_toolbar.py：不可变原文、可靠序号与结果关联、完整错误、Ctrl+F 和 Escape。 历史证据。 tests/ui/linux/test_03_sql.py::test_message_page_format PASS：4 语句脚本（2 多行 INSERT + 2 SELECT）消息页 4 段 / 17 行，首段逐字『INSERT INTO widgets (name, qty)\nVALUES ('qa1', 1)\n> Affected rows: 1\n> Query Time: 0.008 seconds』；断言「> Affected rows: 1」2 处、「> OK」2 处、「> Query Time:」4 处且全部匹配 `^> Query Time: \d+\.\d{3} seconds$`、段间正好 3 处空行、首段是完整 SQL 且全文无「（预览）」；tests/ui/linux/test_03_sql.py::test_multi_insert_message_and_summary PASS：20 条多行 INSERT → 20 段、20 行「> Affected rows: 1」、20 行耗时全部合规；QA 只读探针 `[qa] 消息页全文：…`；纯函数 message_log_text / seconds_text / split_statements 的单测在 src/statements.rs（cargo test 494 passed，编排者复核）；test_execute_selection 的按钮、快捷键和菜单用例均断言消息页只含实际执行的选中语句。 Q1 隔离 test_48_dispatch_settlement.py 核对消息显示执行结论未确认，无成功记录及影响行数。 隔离 q1_mariadb_dispatch_probe.py 核对实时下游断连保留未确认文案，缺少成功与影响行数条目。 隔离 test_03_sql.py::test_messages_scroll_to_latest 与 test_multi_insert_message_and_summary 通过，核对日志末端、手动翻阅和逐条写入回执。 组合候选隔离 test_49_sql_files.py 和 v04_mariadb_sql_files_probe.py 核对脚本结算、未知范围、停止和自有转储恢复。）
- 实现备注：基于执行快照及服务端摘要。共享分析范围、服务端序号和预览逐项吻合时显示语句原文；否则标记服务端预览。失败位置无逐条原文证据时显示完整提交原文及确认序号。逐条显示结论、已确认的结果编号、可验证的影响行数与已测驱动耗时。错误保留稳定错误码与安全展示文本，告警按返回内容展示。读取失败不改写已经确认的语句执行结论。普通 Execute 缺少回执时，消息写「执行结论尚未确认」，等待已有会话释放。没有成功条目或影响行数。只读可选文本在页内换行。原生复制保留；焦点位于消息内容时 Ctrl+F 打开本地查找，Enter 前进，Escape 收起。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| key Ctrl+F | 消息页的只读日志拥有焦点 | 查找当前执行日志，保留编辑器自己的 Ctrl+F 作用域 | `src/results/messages.rs` |
| scroll | 本轮消息已显示 | 新执行默认跟随日志末尾；向上翻阅时保留阅读位置，返回末尾后恢复跟随。切换及执行完成沿用结果区既有规则。 | `src/results/messages.rs` |
| load | 已确认并提交运行 SQL 文件 | 默认进入 Messages，显示执行和取消进度、整份脚本的结论、错误与可确认的执行范围；消息首行只确认脚本执行结束，状态行说明结果未保留。逐行丢弃结果，完成回执不含结果集或成功语句计数；首个回执前停止时释放独立 SQL 文件会话；没有可靠回执时明确标出范围未知，等待用户核对数据库。尊重用户随后选择的结果页签。 | `src/sql_page/sql_files.rs、src/sql_page.rs::SqlPage::accept_run` |

### `tabs.query.results.summary` 摘要页（执行摘要）

kind `container` · status `active` · parent `tabs.query.results`

- 样式：尺寸 `gap_sm`、`gap_md`、`gap_xl`
- 无障碍：可访问名「执行摘要」
- 原生控件：gtk:键值行 Box（键 Label + 值 selectable Label）∈ GtkScrolledWindow（横向策略 Never）
- 同步：Linux done（隔离入口 test_file_run_then_execute_on_same_page 确认脚本读取状态与后续查询。S22 tests/ui/linux/test_34_sql_execution_report.py 与 s22_mariadb_results_probe.py：整轮记录、已确认 DML、读取耗时及部分失败未知占位。 历史证据。 tests/ui/linux/test_03_sql.py::test_summary_two_columns PASS：4 语句脚本摘要六项 {已执行语句=4, 成功=4, 失败=0, 开始时间=12:08:21, 结束时间=12:08:21, 总耗时=0.017 s}；断言三行计数 4/4/0、开始/结束匹配 `^\d{2}:\d{2}:\d{2}$`、总耗时匹配 `^\d+\.\d{3} s$`，并用可访问性父容器 path 断言「已执行语句/成功/失败」同属一列、「开始时间/结束时间/总耗时」同属另一列（两列不同）；tests/ui/linux/test_03_sql.py::test_multi_insert_message_and_summary PASS：20 条 INSERT → 20 · 20 · 0、结束时间已写、总耗时「N.NNN s」、底部「客户端计时」口径行在；QA 只读探针 `[qa] 摘要取值：…`；纯函数 totals 的单测在 src/statements.rs（cargo test 494 passed，编排者复核）；test_execute_selection 的按钮、快捷键和菜单用例均断言消息页只含实际执行的选中语句。）
- 实现备注：整个执行轮次的已执行、成功、失败、取消、未确认、已确认结果集、已加载记录和已确认影响行数。未知显示「—」。结果记录与 DML 影响行数分别统计。保留开始、结束及客户端 Execute 观察耗时。另列服务端逐语句报告耗时、FetchBatch 累计观察耗时及当前读取状态。后台续拉仅更新对应读取数据。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 接收 Execute、FetchBatch、Cancel 或 Close 的实际状态 | 更新当前执行轮次的摘要；切换结果不重置计数，也不请求 COUNT 或其他业务 SQL。已确认成功的 SQL 文件在读取状态显示「未保留结果集」，保留实际执行摘要。 | `src/statements.rs::summary_values` |

### `tabs.query.results.header` 结果表头（列名 · 原始类型）

kind `control` · status `active` · parent `tabs.query.results`

- 样式：尺寸 `table_grid_header_height`、`table_grid_font`、`font_weight_title`、`table_grid_cell_padding`、`table_grid_line`、`table_grid_column_min`、`table_grid_column_max`；颜色 `theme_bg_color`、`theme_fg_color`、`sqarvo_data_grid_line`
- 无障碍：可访问名「结果列头」
- 同步：Linux done（S22 tests/ui/linux/test_33_sql_result_toolbar.py：具名原生列显隐选项、空结果列头及两个结果独立恢复。 历史证据。 tests/ui/linux/test_03_sql.py::test_query_result_values 核对类型化表头；S15-R3 test_result_column_widths_follow_stream_and_keep_manual_width 以原生边缘拖宽和双击验证 1201 行 SQLite 结果完整测宽和零额外 RPC。tests/ui/linux/results/run.xv9whUaG/report.json；最终候选复验见 tests/ui/linux/results/run.StK4AQvW/report.json）
- 实现备注：原生表头菜单控制当前结果的列显隐，包含可用于恢复全部列的行号表头。空结果保留已确认列头。一列一个字头「列名 · 原始类型」；没有类型信息时只写列名，不编造类型。点击列头不改变排序。列名、原始类型及内距纳入与数据表共用的列宽测量。多语句脚本（#190）：v0.1「只显示第 1 段」限制两端都已退役——表头随当前呈现结果集的列元数据重建，逐语句切换走 tabs.query.results.result_picker；Windows 说明位只保留「结果集 K 段」（见 platform_notes.windows）。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 首批数据到达 | 按列元数据重建列：每列一个表头「列名 · 原始类型」（无类型信息时只写列名）；多语句脚本按当前呈现结果集的列重建（Linux 见 tabs.query.results.result_picker） | `src/results.rs::ResultsView::set_columns、src/sql_page.rs::SqlPage::apply_selected_slot` |
| drag | Linux 当前结果集存在数据列表头 | 拖动列头边缘设置该结果集的手动列宽。 | `src/results/widths.rs::ResultsView::watch_column_width` |
| double_click | Linux 当前结果集存在数据列表头 | 双击列头边缘按当前已加载的所有行和表头自适应，不拉取额外数据。 | `src/results/widths.rs::ResultsView::watch_column_width` |

### `tabs.query.results.grid` 结果行区（虚拟化表格）

kind `control` · status `active` · parent `tabs.query.results`

- 样式：尺寸 `table_grid_row_height`、`table_grid_font`、`font_status`、`font_weight_cell`、`table_grid_cell_padding`、`table_grid_line`、`table_grid_inset`、`table_grid_row_number_width`、`table_grid_column_min`、`table_grid_column_max`；颜色 `theme_bg_color`、`theme_fg_color`、`sqarvo_data_grid_line`
- 无障碍：可访问名「查询结果」；Tab 可聚焦；Esc 优先结束编辑或清空网格选区
- 自绘：WinUI 3 的 GridView 不支持「虚拟化 + 列宽 + 行号」三者组合，ItemsControl 的虚拟化不带列宽拖动；结果区用自绘虚拟化网格，只建视口内的行、行号跨批次连续（§7.1）。
- 同步：Linux done（S23 最终 release 隔离功能用例 tests/ui/linux/results/run.nnIvHhIv/report.json，11 项通过。真实键鼠、草稿、续拉、确认、零写入及独立 SQLite 回读。 S22 tests/ui/linux/test_33_sql_result_toolbar.py 及 test_03_sql.py 的两项宽度用例：真实滚动、原生选择、列显隐持久化及流式宽度回归。 历史证据。 S15-R3 tests/ui/linux/test_03_sql.py::test_result_column_widths_follow_stream_and_keep_manual_width：续拉后自动列响应完整本地数据，手动列保留，回首行双击使用离屏值；test_result_column_widths_are_isolated_and_restore_across_density：跨标签、结果集和三档独立保留。最终候选两项均通过，见 tests/ui/linux/results/run.StK4AQvW/report.json。S15-R2 原生选择、编辑、关闭保护、特殊值和取消证据见 tests/ui/linux/results/run.GvNMNvvn/report.json 与 tests/ui/linux/results/run.vO4zDNJo/report.json。 第 4 行取消编辑及虚拟化行号对应关系复验见 tests/ui/linux/results/run.OeR0D7fz/report.json。 S30 test_45_structure_linkage.py::test_structure_change_retires_query_result_write_evidence 校验列改名后草稿保留、旧主键证据停止派发和独立 SQLite 读回。）
- 实现备注：结果切换保存并恢复已有行选择、滚动位置和列显隐。恢复滚动位置不发送续拉。虚拟化：只建视口内的行，滚动时不把整批行都做成控件；行号列跨批次连续（1 起、右对齐），宽表靠横向滚动而不是把列压碎。Linux 与普通数据网格共用行号、表头和类型化单元格测量。行号按已加载行的最大编号保留空间，滚动复用控件时重新绑定当前行号及右对齐。Linux 自动宽度按已加载结果分批增量测量，每次扫描完成后只更新发生变化的列。拖宽和双击自适应后的宽度由各结果集独立保留，续拉不覆盖，切档从用户设定时的档位重新换算。取消 / 错误 / 断连之后不清空行区：已加载的行保留，状态行说明为什么停在这里。单元格与行号提供互斥的 Cells、Rows 选择；支持 Ctrl、Shift、键盘选择与导航。Ctrl+A 仅选择当前已加载范围。复制、TSV 及原生编辑按 data_page.grid、data_page.editor 和 data_page.paste_preview 的公共规则。整行复制含隐藏列。列表与 Field/Value 详情沿用当前结果及局部草稿。切换呈现方式不清除草稿。结果网格沿用普通表的脏单元格与待删除语义。行写入资格见 data_page.query_edit。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 查询结果的实际编辑目标收到结构失效 | 保留现有结果及其未提交草稿，撤销旧列及主键证据，禁止继续派发行写入。再次尝试编辑显示具体结构失效原因。 | `src/sql_page.rs::invalidate_result_structure` |
| key F2 | 结果列或会话不满足编辑条件，当前网格单元格有焦点 | 保留网格、选择和草稿。在结果区现有状态详情显示原因，并通过 tooltip 提供全文。 | `src/results/grid/inline.rs::ResultsView::start_grid_editor` |
| key Esc | 焦点在网格且有选区 | 清除网格选区；查询页的其它焦点域沿用停止执行快捷键。 | `src/results.rs::ResultsView::new` |

### `tabs.query.results.more` 续拉（滚动到末尾自动续拉 / 「加载更多」）

kind `control` · status `active` · parent `tabs.query.results`

- 样式：尺寸 `min_target`
- 无障碍：可访问名「加载更多」
- 同步：Linux done（§7.1 续拉口径的 Linux 实现（滚动预取 + 单批在飞）；maybe_prefetch S18 test_28_sql_workspace_layout.py 与 test_03_sql.py::test_result_column_widths_follow_stream_and_keep_manual_width：隐藏与纯布局零 FetchBatch，原生滚动条可继续真实续拉。）
- 实现备注：每批行数由服务端分批返回；同一时刻最多一批在飞，触顶（客户端结果集上限）之后不再续拉。Linux 只有「滚动到接近末尾就自动续拉」这一条路径（没有单独的「加载更多」按钮）；§7.1 记录 Windows 另有可点按的「加载更多」入口。续拉只针对正在显示的结果。真实向下滚动至末尾附近可续拉，新批次可填充未满的可见视口。隐藏、恢复、缩放和分栏布局动作不触发续拉。多语句脚本（#190 / #231）：续拉按当前呈现的结果集（FetchBatch 带 statement_index）；每个结果集独立游标（page_token / has_more / 已加载行数），切走再切回从各自的游标继续；尚未首拉的结果集语句在选中时以空 page_token 发起第一批；整查询的 Close 等 FetchBatchResponse.complete（#187 语义：整查询交付完毕）。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| scroll | 结果区及其网格可见，结果仍在分批读取（has_more），用户向下滚动到接近末尾 | 自动发一次 FetchBatch 续拉下一批；同一时刻最多一批在飞，触顶后不再拉（暂停原因写日志） | `src/results.rs:ResultsView::connect_scroll_prefetch` |
| load | 服务端返回的批次读到底（has_more=false） | 不再续拉：行区留在「已完成」，状态行回到正常态（不再常驻「已加载 N 行」） | `src/results.rs:1370、src/sql_page.rs:589` |

### `tabs.query.results.statements` 语句切换控件（多语句脚本）

kind `control` · status `removed` · parent `tabs.query.results`

- 样式：尺寸 `gap_sm`、`gap_xl`、`min_target`、`column_width`
- 无障碍：可访问名「语句切换行」
- 原生控件：gtk:—（v0.2.3.4 起不再渲染）
- 同步：Linux removed（代码已删：src/statements.rs 现在只剩纯规则（split_statements / entries_from_statements / message_log_text / totals），无 GTK 依赖；`StatementSwitcher` 与 results.rs 的切换控件槽位一并移除。tests/ui/linux/test_03_sql.py::test_multi_statement_does_not_widen_window 断言结果页面板里没有任何列出语句的 combo box（`[A.nm(c) for c in A.query(page, role_in=('combo box',))]` 里没有 INSERT 条目），且页签组宽在窗口宽之内）
- 实现备注：生命周期：v0.2.3.4 起退役。结果区不再有「页签下方那一行」——说明行（detail_row）下方直接是三页内容；多语句脚本的逐语句信息全部改由「消息」页承载（tabs.query.results.message：完整 SQL + `> OK` / `> Affected rows: N` / `> Query Time: …`），结果集切换改由结果页内的下拉承担（tabs.query.results.result_picker）。退役原因（保留记录）：该控件是 #231 撑宽缺陷的根因载体——按钮行既没有省略也没有横向滚动，多行语句条目把最小宽度经 GtkPaned 上抛成窗口最小宽度（基线实测把窗口撑到 3472）。改成固定宽度下拉后不再撑宽，但定稿版式进一步把它整行删掉：语句条目不需要任何独立行。曾用形态（历史）：Linux 先是 GtkBox + GtkToggleButton 按钮行，后改固定宽度 GtkDropDown + GtkStringList（宽高必须在同一次 set_size_request 里给全）；Windows 是 #190 的 ScrollViewer + StackPanel + Button 按钮行，且仍在代码里（sync.windows = present，待清理）。行为去向：条目文案「序号 · 类型词 · 行数/影响行数/状态」不再出现；同样的事实改在消息页按语句分段给出（失败语句写 `> Error: …`、影响行数写 `> Affected rows: N`）；「已执行 · 结果未返回」等占位态仍由结果页占位页表达（见 tabs.query.state）。

### `tabs.query.results.result_picker` 结果集选择（多结果集折叠）

kind `control` · status `active` · parent `tabs.query.results`

- 样式：尺寸 `query_result_toolbar_button_height`、`query_result_toolbar_gap`、`query_result_picker_max_chars`、`query_result_button_padding`、`table_tool_button_radius`、`table_tool_panel_radius`、`table_top_button`、`table_top_padding`、`gap_xs`、`gap_xxs`、`query_menu_min_width`、`query_menu_max_width`、`query_menu_max_height`
- 无障碍：可访问名「结果集」
- 原生控件：gtk:GtkMenuButton + GtkPopover + GtkListView
- 同步：Linux done（S22 tests/ui/linux/test_33_sql_result_toolbar.py、test_35_sql_result_lifecycle.py、s22_mariadb_results_probe.py：三视图联动、乱序空结果、快速切换与只为可见目标首拉。 历史证据。 tests/ui/linux/test_03_sql.py::test_result_picker_folds_multiple_result_sets PASS（4 语句脚本 = 2 INSERT + 2 SELECT）：结果页出现 combo box「结果 1」，弹层条目恰为 ['结果 1', '结果 2']，默认结果 1 网格 1 行；切到「结果 2」后下拉 name='结果 2'、网格 2 行；切回「结果 1」仍只有它自己那 1 行（各自网格状态保留）。test_results_view_tabs_exist_and_switch 另断言单个结果集时没有这枚下拉。QA 只读探针 `[qa] 结果区版式：… 结果集下拉=True（2 项，选中 Some(1)）…`；AT-SPI 实测 name=选中条目文本、description 为空、combo box 无 action（换条目靠弹层 list 的 Selection + default.activate），定位口径与偏差见 impl_notes 与契约 §9.1 S21 test_31_sql_cancel.py 验证已取消的未读结果不再续拉，已加载的其他结果仍能切回。 S21-R1 test_33_sql_result_toolbar.py 与 s21_mariadb_execution_probe.py：真实结果集含空集计数、三视图始终保留选择、从消息或摘要点选新结果后仅按需首拉。 S21-R2 tests/ui/linux/results/run.jz3FWLX7/report.json 核对真实鼠标下拉、已确认结果集与按需续批。tests/ui/linux/results/run.yxUJ32u8/report.json 复验零行结果集。 S21-R3 tests/ui/linux/results/run.eSQcLe8p/report.json 核对真实选中态、键鼠、Escape、外部关闭、长列表与按需首拉。tests/ui/linux/results/run.oueCXu0Z/report.json 复验真实零行结果。）
- 实现备注：弹层条目保留结果名称，补充语句位置、已加载行数与读取状态。快速切换时最多一批在途，结算后只读取仍被选择的首批。位于共用结果工具栏最左侧。消息、摘要、结果三视图共用同一实例和当前选择，限制名称宽度并允许省略。原生紧凑选择浮层共用表数据工具弹层表面、描边、圆角和 More 内距。即选即关，标签靠起始侧，末端预留固定宽度的单色选中标记。支持键盘导航、Escape、外部关闭和焦点恢复。只在本轮已确认的真实结果集至少两组时呈现。具有列定义的零行结果计入，写语句及尚未返回的未来结果不计。条目可访问名称「结果 {number}」按实际结果集顺序编号，描述提供服务器确认的语句位置及当前读取进度。菜单虚拟化呈现。默认选中第一个结果集（#231 定稿版式；#190 的「最后一条 SELECT」已退役）。程序化同步选中带防回环标志，不触发用户回调。换入换出：每个结果集一份独立网格状态（行模型 / 列 / 列头 / 已加载行数 / 截断计数 / 游标），切换时换入换出、已加载行不丢；续拉（FetchBatch）带当前结果集的 statement_index，切走再切回从各自游标继续；尚未首拉的结果集选中时以空 page_token 发起第一批。可访问性口径：原生菜单按钮的触发区以当前结果名称标识，弹层命名「结果集」，条目为有选中状态的单选菜单项。Windows：结果集折叠未接入（见 #232）——Windows 仍是 #190 的独立按钮行（tabs.query.results.statements，sync.windows = present 待清理）。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | Execute 首批到达，结果集个数 N ≥ 2 | 下拉出现并选中「结果 1」（默认呈现第一个结果集）；N == 1 时不出现，N == 0 时结果选择器与结果视图入口都隐藏 | `src/results.rs:1314、src/results.rs:1332、src/sql_page.rs:1391、src/sql_page.rs:1392` |
| click | 执行准备与取消均已结算，在下拉里选中另一个结果集（弹层点选或键盘选择） | 先切到结果视图，再换入该结果集的行模型与列（已加载行不丢），状态行随选中结果集；仍可读取且尚未首拉的结果集立即发起第一批（空 page_token + statement_index）；取消结束后，尚未读完的结果集保留已取到的行并停止续拉；续拉跟当前选中结果集；日志「[query] 结果集下拉：选中结果 k」 | `src/results.rs:796、src/sql_page.rs:433、src/sql_page.rs:1459、src/sql_page.rs:1474、src/sql_page.rs:1506` |
| load | 程序化同步（换入换出 / 重建条目后回写选中） | 下拉选中跟着当前呈现的结果集走，防回环标志挡住回调：不重复换模型、不重复发请求 | `src/results.rs:1336、src/sql_page.rs:1541` |

### `tabs.query.splitter` 查询分隔把手

kind `control` · status `active` · parent `tabs.query`

- 样式：尺寸 `query_splitter_width`、`query_editor_min_height`、`query_results_min_height`、`query_editor_ratio`；颜色 `sqarvo_separator`
- 无障碍：可访问名「查询编辑器与结果区分栏」
- 原生控件：gtk:GtkPaned（vertical）
- 平台差异：Linux：原生 GtkPaned 公开分隔位置和范围，AT-SPI 桥可能仅暴露原生 separator 角色。
- 同步：Linux done（S18 test_28_sql_workspace_layout.py：私有 Xvfb 真实拖动及双击、原生 F8/方向键/Enter/Escape、跨标签释放、三档、临时约束与空间恢复。）
- 实现备注：只有编辑器与结果同时可见才有分隔把手。普通主题使用原生调整光标，高对比主题使用分隔色。可用高度扣除原生分隔把手。两端以各档最小高度为首选约束，可用空间不足时临时收缩，空间恢复时重新应用该标签的用户比例。窗口尺寸、密度、显隐和程序化恢复只改变有效分配。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| drag | 两端可见且分隔把手可命中 | 原生拖动调整编辑器与结果分配。真实拖动完成后，将相对比例保存到当前标签内存。 | `src/sql_page/split.rs` |
| double_click | 两端可见且双击实际分隔把手 | 立即恢复并保存默认比例 query_editor_ratio（编辑器 40%，结果 60%）。 | `src/sql_page/split.rs` |
| key F8 / Up / Down / Enter / Escape | 分栏可见，焦点位于其中一个子区 | F8 进入原生分隔焦点，方向键调整，Enter 确认，Escape 回到原比例。 | `src/sql_page/split.rs` |
| load | 进入分屏或可用分配发生变化 | 按标签首选比例计算有效分配，首次使用默认比例，可用空间临时约束不覆盖首选。 | `src/sql_page/split.rs` |

### `tabs.query.results.close` 关闭结果区按钮

kind `control` · status `active` · parent `tabs.query.results`

- 样式：尺寸 `query_result_toolbar_button_height`、`table_tool_button_radius`、`icon_box`
- 无障碍：可访问名「关闭结果区」
- 原生控件：gtk:GtkButton（window-close-symbolic）
- 同步：Linux done（S22 tests/ui/linux/test_35_sql_result_lifecycle.py、test_31_sql_toolbar.py、test_28_sql_workspace_layout.py：Close 在 Execute 之前，取消准备不派发新 SQL，旧记录保留并正确释放。 历史证据。 src/results.rs:450-457（按钮构造 + a11y）；src/sql_page.rs:1277（执行中置灰）/ 1377（丢弃确认）/ 1424（关闭）；#189 隔离 QA AT-SPI 只读遍历 name='关闭结果区' role=button + 截图 189-04（说明行右端 ×） S18 test_28_sql_workspace_layout.py：脏行确认及真实 SQLite 回读，正式 Close RPC，执行及取消在途禁用，迟到查询 ID 经服务端 Close 释放后解锁。 S21 test_28_sql_workspace_layout.py 和 test_31_sql_cancel.py：结算前禁用、已加载结果与脏行保留、确认后关闭、实际 RPC。 S21-R1 test_33_sql_result_toolbar.py 复验由查询结果工具栏真实键盘关闭。 S21-R3 tests/ui/linux/results/run.eSQcLe8p/report.json 核对从导出菜单回焦后键盘关闭当前结果区。 Q1 隔离 test_48_dispatch_settlement.py 核对执行未确认期间关闭结果区按钮禁用。）
- 实现备注：仍持有游标时等待 Close 确认后隐藏结果。失败保留结果和游标守卫，并允许重试释放。已完整读取的结果可直接关闭。位于结果工具栏右端导出右侧。使用低强调原生图标按钮，图标 window-close-symbolic，可访问名「关闭结果区」，tooltip「关闭结果区（释放查询资源）」。语义 = Close RPC（幂等，复用既有客户端路径）+ 清 query_id + 重置编辑态 + 重置结果区 + 隐藏并让编辑器占满整页；编辑器里的 SQL 文本保留。结果可见时保留关闭入口。执行、普通 Execute 未确认、当前结果流式读取、取消待确认或 Close 在途时禁用并说明原因。关闭失败保留状态并提供重试。专注编辑只改变可见性。有脏行（dirty_rows()>0）先弹丢弃确认：「放弃未提交的更改？」正文「关闭结果区将丢弃 N 行未提交的更改。」，按钮 取消 / 放弃更改（破坏性、默认取消、关闭=取消），只接受第一次 response——与数据页 AlertDialog 同一口径；QA 自动应答复用 respond_dialog（只在 QA 参数下启用，不是产品路径的后门）。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 结果区可见、非执行中、无脏行 | 存在待交付结果时发送幂等 Close 并等待服务端确认。游标结算后隐藏结果，编辑器占满整页。 | `src/sql_page.rs:1421、src/sql_page.rs:1468、src/sql_page.rs:1482` |
| click | 有脏行（dirty_rows()>0） | 先弹「放弃未提交的更改？」（取消 / 放弃更改，破坏性、默认取消）；确认放弃才关闭，取消则保留结果区 | `src/sql_page.rs:1421、src/results.rs:1202、src/data_page.rs:5345` |
| load | 查询执行中或取消尚未结算 | 关闭禁用并说明原因；执行结束或取消得到确认后可再次关闭。 | `src/sql_page.rs:1321` |

### `tabs.close_dialog` 关闭标签确认框

kind `control` · status `active` · parent `tabs`

- 样式：槽位 `dialogs`；尺寸 `badge_min_height`
- 无障碍：可访问名「关闭标签？」
- 同步：Linux done（隔离 test_unconfirmed_input_guards_and_two_table_tabs 验证 Ctrl+W 后取消保留输入。隔离 test_03_sql.py 核对普通关闭与编辑连接均说明 SQL 及待提交结果，已摘页的释放仍挡住编辑。隔离 GTK qa_query_target_tracks_the_original_tab_session 核对释放失败后仍阻止该档案重试，并保留其他标签与连接。test_40_table_design.py 验证结构草稿取消保留。隔离 test_48_dispatch_settlement.py 核对事务仍可保存，未确认的执行或写入显示原因。历史隔离 q1_mariadb_dispatch_probe.py 核对原生 COMMIT 应答丢失后不提供保存。隔离 test_49_table_reconnect.py 核对当前未知结果触发关闭确认，以及重连后保留历史提示时可保存新草稿。）
- 实现备注：结构草稿使用相同关闭守卫，提供放弃与取消响应。在有未保存 SQL、结构草稿、脏行、待提交结果、活动事务、执行中的查询或结果未确认时出现。默认响应与关闭响应都是「取消」。正文列出关闭的实际影响；未绑定 SQL 的放弃确认只说明将丢失草稿。被 `close-page` 信号拦下的那次关闭必须由 `close_page_finish(page, confirm)` 收尾：不回话页面会停在「正在关闭」，之后再点关闭毫无反应。表数据写入或事务操作、查询结果提交、结构应用正在等待回执时先阻止关页。当前写入或事务结果未确认、或重连前的草稿基线无法确认时，关闭确认说明原因，提供放弃与取消。旧事务的历史提示仍可见，新会话中可应用的草稿可保存并关闭。编辑连接复用同一关闭判断。摘页后仍按原档案跟踪会话释放，直到收到回执或确认后端已释放该会话。按钮的破坏性 / 建议档：放弃（或回滚）是破坏性、保存是建议、取消是默认；数据页只有事务没有脏行时只给「回滚事务并关闭」+「取消」。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 关闭有需要保护的内容或活动会话操作的标签 | 标题「关闭标签？」。查询页列出未保存 SQL、结果更改、事务、执行影响和未确认结果，提供取消与放弃。表数据页列出未确认输入、写入或事务结果，提供取消与放弃。已确认的表数据草稿与事务按原有分支提供保存、放弃或回滚。 | `src/tabs.rs::TabSet::close_workspace_prompt` |

### `tabs.close_dialog.discard` 「放弃更改并关闭」/「回滚事务并关闭」

kind `item` · status `active` · parent `tabs.close_dialog`

- 无障碍：可访问名「放弃更改并关闭」
- 同步：Linux done（隔离 test_unconfirmed_input_guards_and_two_table_tabs 真实 Ctrl+W 后确认放弃，只关闭发起的标签并保留另一标签。）
- 实现备注：有脏行或需放弃 SQL 时文案是「放弃更改并关闭」；只有事务没有脏行时是「回滚事务并关闭」（关闭 = 回滚，不用「放弃」吓人）。两个文案都是破坏性档（destructive），默认焦点不落在它们上。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 确认框在显示 | 丢弃未确认输入、本地草稿与新增行（有事务时随会话断开由后端回滚），再关页面：被拦下的那次关闭用 `close_page_finish(page, true)` 收尾 | `src/tabs.rs:2790、src/tabs.rs:2802、src/tabs.rs:2806、src/tabs.rs:2713` |

### `tabs.close_dialog.save` 「保存并关闭」/「保存、提交事务并关闭」

kind `item` · status `active` · parent `tabs.close_dialog`

- 无障碍：可访问名「保存并关闭」
- 同步：Linux done（§4 保存并关闭；advance_close 的两段相位与失败保留 Q1 隔离 test_48_dispatch_settlement.py 核对未确认新增的关闭对话框没有保存入口。隔离 test_49_table_reconnect.py 核对保存新草稿后独立回读 SQLite 并确认原标签关闭，冻结草稿不提供保存入口。）
- 实现备注：有事务时文案写「保存、提交事务并关闭」：在事务里只提交脏行就断开，服务端会把事务回滚 —— 用户以为「保存了」，实际什么都没留下。顺序固定：先提交脏行 → 若标签有未提交事务再提交事务 → 最后才摘页面；任一步失败都保留标签并在页内说明原因。建议档（suggested），但不做默认响应（默认是取消）。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 确认框在显示且只有可应用的本地草稿，没有未确认输入、当前写入或事务结果未确认的状态 | 先提交脏行 → 再提交标签自己的事务 → 最后摘页面；提交失败时标签保留，页内提示「保存失败：事务处于「<标签>」，标签未关闭。请处理事务后再关闭。」 | `src/tabs.rs:2808、src/tabs.rs:2359、src/tabs.rs:2401` |

### `tabs.close_dialog.cancel` 「取消」

kind `item` · status `active` · parent `tabs.close_dialog`

- 无障碍：可访问名「取消」
- 同步：Linux done（tests/ui/linux/results/run.DmA8Fxr9/report.json：草稿关闭取消。tests/ui/linux/results/run.ID18uRL0/report.json：关闭取消后同时保留 SQL、待提交结果行及提交能力。tests/ui/linux/results/run.TIP6OYEv/runner.log：延期重绑的取消交接。）
- 实现备注：默认响应与窗口关闭响应都是它：误按 Esc / 点框外不会丢掉未提交的更改。取消同样要给被拦下的关闭收尾（`close_page_finish(page, false)`），否则页面停在「正在关闭」、后续关闭请求全部失效。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 确认框在显示 | 标签与会话都保留，SQL、脏行与事务原样；这次被拦下的关闭请求收尾为「不关」（`close_page_finish(page, false)`） | `src/tabs.rs:2790、src/tabs.rs:2799、src/tabs.rs:2713` |

### `tabs.query.saved_queries` 保存查询

kind `control` · status `active` · parent `tabs.query`

- 样式：尺寸 `table_top_button`、`query_toolbar_item_gap`
- 无障碍：可访问名「保存查询」
- 原生控件：gtk:GtkButton
- 同步：Linux done（隔离用例 test_49_saved_queries.py 核对编辑器仅显示保存查询、SQLite 保存及更新生命周期与未绑定保存保护；v06_mariadb_saved_queries_probe.py 核对 MariaDB 同档案跨库隔离、USE 执行中禁用保存、重开回读及改址和删档案后的 SQL 保留。test_36_sql_result_editing.py::test_apply_with_fetch_in_flight_after_rejected_stop 核对行变更落定后恢复保存及实际归属。 MySQL 8.0/8.4、PostgreSQL 16/18 和 SQL Server 2022/2025 经隔离 GTK 验证保存查询。MySQL 与 PostgreSQL 核对跨库隔离及重开后的实际数据库。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 编辑器会话已确认连接档案和数据库 | 缺少已确认数据库、执行后上下文待核对或档案目标与当前会话不一致时，按钮禁用并提供原因。为应用流式结果的行编辑而停止读取时，待行变更落定后重新确认数据库。首次保存需输入名称；保存现有查询检查归属和版本。MySQL、PostgreSQL 和 SQL Server 按档案、驱动、服务器端点和确认过的数据库保存。连接或数据库变更后须切回原数据库才能保存已有查询。成功保存后仅后续修改视为草稿；存储失败保留编辑内容。 | `src/tabs/saved_queries.rs` |

## 视图设计器（`view_design`）

独立工作区中的视图查询草稿、原生定义、真实数据预览和结构保存。

| 组件 | 名称 | kind | 状态 | Linux |
|---|---|---|---|---|
| `view_design` | 视图设计器 | area | active | done |
| `view_design.workspace` | 　视图设计器 | container | active | done |
| `view_design.toolbar` | 　视图设计器工具栏 | container | active | done |
| `view_design.preview_results` | 　视图预览结果 | container | active | done |
| `view_design.splitter` | 　视图预览分隔栏 | control | active | done |

### `view_design` 视图设计器

kind `area` · status `active`

- 样式：槽位 `workspace.content`
- 无障碍：可访问名「视图设计器」
- 同步：Linux done（test_45_view_design.py 与 s30_mariadb_view_probe.py 通过隔离功能测试，独立数据库连接核对两种驱动的原文与真实提交。）

### `view_design.workspace` 视图设计器

kind `container` · status `active` · parent `view_design`

- 样式：尺寸 `table_grid_inset`、`table_top_height`、`table_top_button`、`table_top_padding`、`table_tool_button_radius`、`query_editor_status_height`
- 无障碍：可访问名「视图设计器 / 视图名称 / 视图查询」
- 原生控件：gtk:AdwTabView / GtkEntry / GtkSourceView / GtkPaned
- 同步：Linux done（维护者批准 v0.2.3.5 延期 PostgreSQL 视图设计与结构租约。）
- 实现备注：v0.2.3.5 的视图设计入口仅向具备受管能力的驱动开放。PostgreSQL 受管视图工作区延期，保留定义查看。普通视图数据页与设计标签各自独立。正式视图设计标签按连接档案、浏览会话和完整对象身份复用。SQLite 新建草稿独立建标签，仅在本次操作的创建凭据和结构指纹与原会话的回读匹配后采用正式身份。新建草稿在需要结构会话时才申请工作区额度。已有视图设计沿用独占结构会话、标签脏标记和关闭保护。名称行与表设计器共用原生控件、度量和名称及连接范围的排列。新建和已有视图共用一个 SQL 编辑器。已有视图默认显示格式化 SELECT，名称保持原样。工作区使用同一套界面结构，局部状态与重试沿用工具栏。已有视图按当前对象和会话判断编辑资格。不能修改时显示只读 SELECT。无法可靠提取 SELECT 时，同一编辑器只读显示原生 DDL。原因见工具栏及编辑器 tooltip。MySQL 表和视图设计共用目标库确认。若快照所示权限、定义或原生身份不足，保留现有视图的只读状态。右侧 Inspector 的 DDL 显示数据库返回的完整原文。保存确认窗口显示即将执行的 SQL。补全使用当前连接浏览会话和目标范围内的元数据缓存。结构变更后失效，迟到候选不得进入已更换目标的编辑器。视图设计器的 FROM 对象候选省略现有视图，包括库名限定的候选。来源是否可预览由后端执行时校验。保存使用公共结构计划与确认窗口。按本次回执结算，可信回读和失效通知沿用结构设计工作区。数据库带警告确认修改时，保存仍按成功结算，并提示核对刷新后的定义与属性。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 在所选视图范围新建，或设计选中的普通视图 | 在独立标签读取能力和真实定义，在同一编辑器显示可编辑或只读的 SELECT。无法可靠提取时显示只读原文。 | `src/tabs/design.rs::TabSet::open_design、src/tabs/design/view.rs::ViewDesignPage` |
| click | 视图草稿有可提交的查询，驱动和实际会话支持该目标动作 | 保存显示实际 SQL，确认后自动执行、读取真实结果并刷新。SQLite 新建成功但未验证归属时保留草稿标签，重新读取可查询本次操作迟到的创建凭据并核对原会话。已有视图修改成功后复用当前设计标签并刷新已打开的数据页。失败保留草稿。确认删除后原标签保留内容，显示对象已不存在并释放会话。重建的同名视图另开标签。 | `src/tabs/design/submission.rs::TabSet::request_design_plan` |

### `view_design.toolbar` 视图设计器工具栏

kind `container` · status `active` · parent `view_design`

- 样式：尺寸 `table_top_height`、`table_top_button`、`query_toolbar_item_gap`、`query_toolbar_icon_text_gap`、`table_tool_button_radius`、`icon_box`
- 无障碍：可访问名「视图设计操作 / 预览数据 / 停止 / 格式化 / 保存 / 更多」
- 原生控件：gtk:GtkBox / GtkButton / GtkMenuButton / GtkPopover / GtkScrolledWindow
- 同步：Linux done（隔离 test_45_view_design.py 核对只读原因位于工具栏。test_narrow_view_toolbar_actions_are_reachable 在三档验证原生动作、真实预览和一次保存确认。MariaDB s30r1_mariadb_preview_probe.py 核对原生属性、预览权限、保存与自动刷新。 test_46_view_data_preview.py 验证唯一保存入口、三档深浅中的格式化入口、撤销及 SQLite 真实停止。test_existing_sqlite_view_edits_previews_saves_and_refreshes 验证旧定义受预览约束时仍可独立预览新的 SELECT，保存仅派发一次。MariaDB 实库探针验证数据预览与一次 SQL 确认分离。）
- 实现备注：预览数据、停止、格式化和保存均用中性图文按钮。空间不足时格式化归入更多，必要时操作行可横向滚动。只读定义可按真实能力预览。具备预览能力但缺少可验证 SELECT 定义时，预览不可用并提供原因。驱动缺少视图数据预览能力时隐藏预览和停止入口。执行期间只能对支持有效取消的会话请求停止，等待额度的预览可在发出前撤销。已有视图的可编辑草稿采用当前结构会话的预览能力。原定义不可预览时，修改后的可验证 SELECT 可独立发起预览。读写限制、保存反馈及适用的重试入口位于原有单行工具栏。状态文本可省略，tooltip 给全文。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 当前草稿有可用的查询且后端报告支持预览 | 捕获当前定义和范围，使用该设计标签的结构会话预览数据。新草稿在首次使用会话时占用共享八槽额度。 | `src/tabs/design/view_data.rs::TabSet::start_view_data_preview` |
| click | 预览待派发，或已派发且驱动支持有效取消 | 撤销待派发请求，或请求取消当前预览并等到服务端结算。 | `src/tabs/design/view_data.rs::TabSet::stop_view_data_preview` |
| click | SELECT 定义可编辑且 SQL 编辑器允许格式化 | 格式化当前定义并可一步撤销。 | `src/sql_editor/format.rs` |
| click | 当前草稿具备所选结构操作能力 | 保存显示实际 SQL、风险、复制、取消与确认执行。确认后按同一计划单次派发，完成后自动刷新结构。 | `src/tabs/design/submission.rs::TabSet::request_design_plan` |

### `view_design.preview_results` 视图预览结果

kind `container` · status `active` · parent `view_design`

- 样式：尺寸 `query_result_toolbar_height`、`query_result_toolbar_button_height`、`query_result_toolbar_gap`、`query_results_min_height`、`table_grid_row_height`、`table_grid_header_height`
- 无障碍：可访问名「预览结果 / 视图预览结果网格 / 关闭预览结果 / 显示预览结果」
- 原生控件：gtk:GtkBox / GtkStack / GtkColumnView / GtkButton
- 同步：Linux done（冻结 release 的 test_46_view_data_preview.py 与 s30r1_mariadb_preview_probe.py 验证真实值、空列头、行与载荷预算、只读复制、无关对象结构保持、依赖失效及跨标签隔离。）
- 实现备注：真实列和值沿用 SQL 查询的只读结果网格，可选择和复制。空结果保留元数据；界面区分运行、完成、截断、失败、取消、超时及结果过期。每次执行最多显示 100 行，后端也按读取字节和时间预算结算。结果为执行当时的快照，未取得总行数时仅报告返回或已显示的数量。查询定义、名称或已确认来源表的结构变更后保留旧结果，显示过期并等待用户主动重跑。预览仍在执行或结构目标只能定位到数据库时，按当前数据库范围判定。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 已有预览结果 | 关闭可收起结果区。工具栏更多中的显示预览结果恢复现有快照及分栏位置，关闭和恢复均只操作本地工作区。 | `src/tabs/design/view/chrome.rs::PreviewPane` |

### `view_design.splitter` 视图预览分隔栏

kind `control` · status `active` · parent `view_design`

- 样式：尺寸 `query_splitter_width`、`query_editor_min_height`、`query_results_min_height`、`query_editor_ratio`；颜色 `sqarvo_separator`
- 无障碍：可访问名「视图预览分隔栏」
- 原生控件：gtk:GtkPaned（vertical）
- 同步：Linux done（隔离 test_46_view_data_preview.py 原生功能验证实际拖动、F8 键盘、双击复位、关闭恢复的标签内偏好和主题切换无业务 RPC。）
- 实现备注：沿用查询分栏的原生把手。编辑器与结果同时可见才显示把手，默认编辑器与结果比例为 40:60。将手动首选比例记在当前标签，临时空间约束和关闭结果保留首选比例。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| drag | 编辑器与结果区同时可见 | 调整编辑器与结果区的垂直分配并记录该标签的首选比例。 | `src/sql_page/split.rs::WorkspaceSplit` |
| double_click | 编辑器与结果区同时可见，双击实际分隔把手 | 恢复并记录默认分屏比例。 | `src/sql_page/split.rs::WorkspaceSplit` |
| key F8 / Up / Down / Enter / Escape | 分栏可见，焦点位于分栏子区或把手 | F8 聚焦把手。方向键调整，Enter 确认，Escape 回到调整前的比例。 | `src/sql_page/split.rs::WorkspaceSplit` |

## 工作区 MCP 策略（`workspace`）

MCP 管理页的服务器、策略和 Agent 接入，以及启动态和已连接工作区状态栏指示。

| 组件 | 名称 | kind | 状态 | Linux |
|---|---|---|---|---|
| `workspace` | 工作区 MCP 策略 | area | active | done |
| `workspace.manage.menu.mcp_access` | 　　　MCP 数据访问 | item | active | done |
| `workspace.manage.menu.mcp_readonly` | 　　　MCP 只读 | item | active | done |
| `workspace.status.mcp_indicator` | 　　MCP 访问状态 | control | active | done |
| `workspace.mcp_management` | 　MCP 管理 | container | active | done |
| `workspace.mcp_management.service` | 　　HTTP 服务 | control | active | done |
| `workspace.mcp_management.agent` | 　　Agent 接入 | control | active | done |
| `workspace.mcp_management.token` | 　　访问令牌管理 | item | active | done |

### `workspace` 工作区 MCP 策略

kind `area` · status `active`

- 同步：Linux done（tests/ui/linux/test_06_mcp_access.py 和 GTK --qa-mcp-* 验证真实交互。）

### `workspace.manage.menu.mcp_access` MCP 数据访问

kind `item` · status `active` · parent `workspace`

- 无障碍：可访问名「MCP 数据访问」；Tab MCP 管理页的权限管理组首项
- 原生控件：gtk:AdwActionRow + GtkSwitch
- 同步：Linux done（tests/ui/linux/test_06_mcp_access.py::test_mcp_access_menu_and_live_status 验证确认、revision 与安全默认值；test_07_mcp_http.py 通过管理页按钮启用与撤销。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 后端已连接，策略读取成功，当前没有策略操作在途 | 启用时先显示档案数与授权范围，须确认。关闭时恢复安全默认值。勾选态以 gRPC 回读为准。取消不写入。 | `src/mcp_management.rs、src/mcp_access.rs` |

### `workspace.manage.menu.mcp_readonly` MCP 只读

kind `item` · status `active` · parent `workspace`

- 无障碍：可访问名「MCP 只读」；Tab MCP 管理页的 MCP 数据访问之后
- 原生控件：gtk:AdwActionRow + GtkSwitch
- 同步：Linux done（tests/ui/linux/test_06_mcp_access.py::test_mcp_read_only_confirmation 验证确认、取消、回读；test_07_mcp_http.py 验证管理页只读按钮唤起确认框。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 数据访问已启用，策略读取成功，当前没有策略操作在途 | 关闭只读时先显示档案数与风险，须确认。恢复只读直接提交。勾选态以 gRPC 回读为准。访问关闭时保留禁用项，原因见状态提示。 | `src/mcp_management.rs、src/mcp_access.rs` |

### `workspace.status.mcp_indicator` MCP 访问状态

kind `control` · status `active` · parent `workspace`

- 样式：槽位 `status_bar.row2`
- 无障碍：可访问名「MCP · 已禁用 / MCP · 只读 / MCP · 读写 / MCP · 不可用」；Tab 位于全局状态栏可用的 SQL 摘要之后
- 原生控件：gtk:GtkButton
- 同步：Linux done（test_06_mcp_access.py：权限四态、确认及取消、HTTP 停止时的权限语义、CLI 修改后自动读回，以及进入管理时策略与 revision 保持不变。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 启动态或已连接工作区 | 使用服务确认的全局数据库访问策略显示四种权限文字。共享档案的原生变更通知触发服务策略读回。策略未能确认时显示不可用。HTTP 服务状态独立于访问策略。 | `src/shell/status_bar.rs、src/mcp_access.rs::indicator_key` |
| click | 全局状态栏可用 | 打开现有 MCP 管理并查询策略。访问权限修改仍走管理页或主菜单及既有风险确认。 | `src/mcp_management.rs::install` |

### `workspace.mcp_management` MCP 管理

kind `container` · status `active` · parent `workspace`

- 无障碍：可访问名「MCP 管理」；Tab 打开后依次浏览 HTTP 服务、权限管理、Agent 接入、访问令牌管理
- 原生控件：gtk:AdwDialog + AdwPreferencesPage
- 同步：Linux done（统一隔离入口 --gtk-tests 下使用 GNOME Shell 50.1 私有 Wayland compositor（禁用 XWayland）。AT-SPI 读取 MCP 管理对话框和唯一可用的原生 Close 按钮，点击关闭。验证后端握手前的不可用文案和握手后从状态栏重开、读取 HTTP 停止及访问关闭状态并关闭。客户端完成 Wayland registry 与 xdg_wm_base 协商。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| load | 从 MCP 一级入口打开 | 回读管理配置、服务状态与数据库权限。后端断开时展示状态不可用。 | `frontend/linux/src/mcp_management.rs` |
| click | MCP 管理页已打开，点击标题栏原生关闭按钮 | 关闭 MCP 管理页。标题栏仅提供一个关闭按钮。 | `frontend/linux/src/mcp_management.rs` |

### `workspace.mcp_management.service` HTTP 服务

kind `control` · status `active` · parent `workspace.mcp_management`

- 样式：尺寸 `gap_sm`、`gap_xxl`
- 无障碍：可访问名「HTTP 端口 / 复制 MCP 地址 / 保存端口 / 启动 HTTP 服务 / 停止 HTTP 服务」；Tab 管理页第一组，端口和地址复制同一设置行
- 原生控件：gtk:AdwActionRow + GtkEntry + GtkButton + GtkLabel
- 同步：Linux done（AT-SPI test_06_mcp_access.py 验证端口冲突；test_07_mcp_http.py 验证端口保存、启停、停服时禁用地址复制和受管进程直接 SIGTERM 后显示已停止。）
- 实现备注：状态与回环地址使用同一原生设置行的标题和副标题。服务状态、端口图标与行内控件使用原生设置行对齐。

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 后端连接已就绪。保存端口需要已停止。 | 服务按后端确认展示启动中、运行、停止中、已停止或失败，并展示回环地址和端口冲突原因。启停只显示当前对应操作，操作在途时不可重复提交。端口有效且变化才可保存。地址复制仅在后端返回实际监听 URL 时可用。 | `frontend/linux/src/mcp_management.rs` |

### `workspace.mcp_management.agent` Agent 接入

kind `control` · status `active` · parent `workspace.mcp_management`

- 无障碍：可访问名「复制提示词（http方式） / 复制提示词（stdio方式）」；Tab 管理页第三组
- 原生控件：gtk:AdwActionRow + GtkButton + AdwToastOverlay
- 同步：Linux done（AT-SPI test_06_mcp_access.py 验证旧入口移除；test_07_mcp_http.py 验证两种提示词与复制 Toast。GTK 单测 clipboard_output_uses_actual_listener_and_secret_reference 断言载荷。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 已回读后端状态和配置 | 复制 HTTP 或 stdio 提示词并展示 Toast。HTTP 使用实际监听 URL，stdio 使用验证过的命令。剪贴板不含凭据。 | `frontend/linux/src/mcp_management.rs` |

### `workspace.mcp_management.token` 访问令牌管理

kind `item` · status `active` · parent `workspace.mcp_management`

- 无障碍：可访问名「访问令牌管理」；Tab 管理页第四组
- 原生控件：gtk:AdwActionRow + AdwAlertDialog
- 同步：Linux done（test_07_mcp_http.py 验证管理入口、取消保留旧令牌、确认后重新生成和撤销。）

| 触发 | 前置状态与可用性 | 结果（含文案/错误/取消） | 源码依据 |
|---|---|---|---|
| click | 后端已就绪 | 选择重新生成或撤销，再在独立确认框中确认。取消不发送操作。界面不展示或复制令牌。 | `frontend/linux/src/mcp_management.rs` |

## 待清理（按版本）

退役组件待所有 Active 平台清理或标明不适用后归档。

| 版本 | 组件 | 名称 | status | Linux | 理由 |
|---|---|---|---|---|---|
| v0.2.3.4 | `data_page.toolbar.commit` | 「提交」按钮（已移除；提交由状态栏「应用」承担） | removed | 已清 | 提交入口收敛到状态栏行 1「应用（✓）」（status_bar.row1.ops.apply，与 Ctrl+S 同一路径），工具条不再放第二个提交按钮；在途取消也由状态栏「取消」承担。条目保留到三端清理完成。 |
| v0.2.3.4 | `tabs.query.results.statements` | 语句切换控件（多语句脚本） | removed | 已清 | 整体并入消息页：逐条语句的完整 SQL + 结论行 + 耗时行写在「消息」页，结果集切换改由结果页内的下拉承担，独立控件行随之删除，避免额外一行与横向撑宽风险（维护者范围修订「确认 #2」，Issue #231） |
| v0.2.4 | `status_bar.gutter` | 左边沟（分栏线左侧整块） | removed | 已清 | 导航搜索已移入导航侧栏，状态栏全宽。 |
| v0.2.5 | `data_page.banner` | 页首横幅（只读 / 断连 / 错误） | removed | 已清 | S30 全局裁定移除通栏容器，原因由工具栏、状态栏和徽标详情提供。 |
| v0.2.5 | `object_tree.ctx_menu.commands.recovery` | 结构操作恢复 | removed | 已清 | S29-R2 结构提交直接引导用户核查，退役对象菜单的独立恢复入口。 |
| v0.2.5 | `object_tree.tree.row.field` | 列 / 索引 / 触发器行 | removed | 已清 | 表和视图保留为导航叶节点。字段详情仍从数据表列头打开。索引和触发器的分页、重试和 SQLite 触发器原文 DDL 的查看与复制迁入 Inspector 表信息；原单组刷新由显式刷新表信息承接。 |
| v0.2.5 | `shell.menu.export_csv` | 表 → 导出 CSV | removed | 已清 | 主菜单暂时隐藏（改动确认单 #1 / #198）：导出入口收敛到表工具条「导出 ▾」与 Ctrl+Shift+E；条目保留，恢复时翻回 active |
| v0.2.5 | `status_bar.row2.session` | 空态摘要（连接名 / 驱动数 / 会话数） | removed | 已清 | 第四批全局状态栏移除内部状态和重复的连接摘要。 |
| v0.2.5 | `table_design.recovery` | 无法确认结构变更结果 | removed | 已清 | S29-R3 将核查内置于保存前，前端只反馈无法继续的具体原因。 |
