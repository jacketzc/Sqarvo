# UI 行为契约与全局规则

本文件管两件事：**全局规则**（§8：快捷键、危险操作确认、五态、失败文案硬约束）与**已知偏差**
（§9）。逐组件的行为——动作、可用性条件、结果文案、源码依据、Active 平台同步状态——在**组件注册表**
[`components/`](components/README.md)；本文件 §1–§7 只是指向各功能区的指针。

## 定位、分工与优先级

| 文件 | 管什么 | 不管什么 |
|---|---|---|
| [`components/*.toml`](components/) | 组件存在性、层级、样式引用、交互、生命周期、Active 平台同步 —— **UI 行为的唯一真值** | 全局规则、版式算术 |
| **本文件** | 全局规则（§8）、已知偏差（§9）、各区指针 | 单个组件的动作细节 |
| [`ui-components.md`](ui-components.md) | 注册表的生成物（人读），禁止手改 | — |
| [`workspace-model.md`](workspace-model.md) | 区域划分、布局算术、平台映射、密度 | 具体动作语义 |

冲突时：单组件行为按注册表；全局规则按本文件；版式按 `workspace-model.md`。三者都不许与代码矛盾。

**维护规则**：

- 改某个组件的行为 → 改注册表对应组件并 `mark`（AGENTS.md §14.3）。
- 改全局规则（快捷键 / 危险操作 / 五态 / 失败文案）→ 改本文件 §8，并同步到受影响的组件。
- 发现代码与注册表不一致 → 记 §9（代码如此 / 文档如此 / 建议），能当场改的就改掉再删条目。
- 依据是代码，不是旧文档：注册表与本文都以已完成的 Linux 客户端为依据（`frontend/linux`，
  源码路径相对它）。前端范围见 [平台状态](../../frontend/platforms.toml)。
- QA 专用路径（`--qa-*`）不算用户可达行为。
- 发版前跑 `scripts/check-ui-sync.sh release-check`（门禁见 AGENTS.md §14.4）。

---

## 1. 窗口壳与主工具条

已迁入组件注册表 → [`components/shell.toml`](components/shell.toml)（24 个组件：窗口与标题、主工具条、
四个种类入口、菜单栏、密度档、错误页、后端失效恢复）。原 §1.1–§1.6 各小节都归到上面这个文件，
操作目标的显隐、完整 Tooltip 与确认条件见 `shell.toolbar.target`，当前平台偏差见 §9。

## 2. 对象树

组件行为见 [对象树注册表](components/object_tree.toml)，包括逻辑选择、主动浏览、异步定位、
本地筛选、显式远程搜索、资源状态与目标菜单。
顶层连接无箭头，二级及以下可展开资源保留独立箭头。展开、折叠和激活规则见
`object_tree.tree.row.conn` 与 `object_tree.tree.row.expander`。

## 3. Objects 固定页

已迁入组件注册表 → [`components/objects_page.toml`](components/objects_page.toml)（固定页签、检索框、三列表格、对象行菜单、状态行、分页与空态）。

## 4. 标签

已迁入组件注册表 → [`components/tabs.toml`](components/tabs.toml)（24 个组件：标签条、标签项、
关闭确认框、查询标签的动作行 / 编辑器 / 结果区 / 分隔把手 / 关闭结果区按钮）。原 §5.11（查询标签的版面收敛与不可用态）
也归 `tabs`。#189：查询标签编辑器 / 结果区改为可拖动 GtkPaned 分栏——新标签结果区（含把手）隐藏、
编辑器占满整页，任何 Execute 响应后显示；默认比例与最小高度见 metrics.toml 的 `query_*` 键；
结果区可主动关闭（释放游标，有脏行先确认丢弃）。 查询执行身份、读取状态、独立编辑资格及 Apply 守卫见 [SQL 查询结果的读取生命周期](../architecture/sql-result-lifecycle.md)。

表结构设计器的逐组件行为见 [表结构设计器注册表](components/table_design.toml)。
视图定义、预览工具栏和结果区的逐组件行为见 [视图设计器注册表](components/view_design.toml)。

## 5. 表数据页

已迁入组件注册表 → [`components/data_page.toml`](components/data_page.toml)（工具条、
事务、筛选 / 排序 / 列显隐、网格与编辑、分页、导出、行右键、展示形式切换、查询结果单表编辑）。
原 §5.1–§5.10 各小节都归到上面这个文件。

## 6. 信息面板（Inspector）

见组件注册表 [`components/inspector.toml`](components/inspector.toml)，涵盖对象身份、临时预览、
信息分组、字段详情、顶部刷新与 DDL 快照。

## 7. 状态栏

见组件注册表 [`components/status_bar.toml`](components/status_bar.toml)（全局状态行与中央行操作、分页器）
和 [`components/workspace.toml`](components/workspace.toml)（MCP 权限及管理入口）。

## 8. 全局规则

### 8.1 快捷键（以代码为准）

| 动作 | 快捷键 | 语义 | 源码依据 |
|---|---|---|---|
| 新建连接 | `Ctrl+N` | 打开连接对话框（后端未握手时忽略） | `src/ui.rs:293`、`src/ui.rs:4505` |
| 新建查询标签 | `Ctrl+T` | 与加号、工具条和菜单共用 `win.new-tab`，执行同一目标保护 | `src/ui.rs::request_new_query_tab`、`src/tabs.rs::TabSet::new_query_tab` |
| 关闭当前标签 | `Ctrl+W` | 非 `Objects`；存在需保护内容或活动会话操作时先确认。与标签右键菜单及关闭按钮共用关闭守卫 | `src/ui.rs:301`、`src/ui.rs:4522`（`win.close-tab`） |
| 关闭窗口 | `Ctrl+Shift+W` | 与标题栏关闭按钮同一清理路径 | `src/ui.rs:190-195` |
| 退出应用 | `Ctrl+Q` | 走关窗守卫：先 `window.close()` 主窗口（与标题栏关闭 / `Ctrl+Shift+W` 同一条 `close-request`），有未提交更改时先弹「有未提交的更改」（取消 / 放弃更改并退出），窗口关完后 GApplication 自然退出；只有没有窗口时才直接 `app.quit()` | `src/main.rs:297-320`、`src/ui.rs:377` |
| 下一个标签 | `Ctrl+Tab` | 选中 `AdwTabView` 的下一个标签；最后一个再往后**回绕到第一个**（`Objects` 也在循环里）。`AdwTabView` 自带的同名快捷键已摘掉，只剩这一条路径 | `src/ui.rs:305`、`src/ui.rs:4535`、`src/tabs.rs:2004` |
| 上一个标签 | `Ctrl+Shift+Tab` | 与上一行反向：第一个再往前回绕到最后一个 | `src/ui.rs:306`、`src/ui.rs:4544`、`src/tabs.rs:2004` |
| 直选第 N 个标签 | `Alt+1`…`Alt+9` | 选中第 N 个标签（1 起，`Objects` 算第 1 个）；超出当前标签数时**什么都不做**（不弹框、不崩），只记一行 `[tabs] Alt+3：只有 2 个标签，忽略` | `src/ui.rs:307-309`、`src/ui.rs:4554-4566`、`src/tabs.rs:2024` |
| 刷新当前表 / 对象树 | `F5` | 当前标签是表数据页 → 读取当前有效页（保持已应用排序 / 筛选，每页大小与列视图；操作受阻时表与 Inspector 均不刷新）；否则刷整棵对象树；Objects 活动时也刷新其当前范围。**菜单里已不列「视图 → 刷新」**，只保留这条快捷键 | `src/ui.rs:296`、`src/ui.rs:2422-2457`、`src/ui.rs:4582` |
| 查找与导航搜索 | `Ctrl+F` | SQL 编辑器打开局部悬浮查找，查找面板内聚焦已有查找输入。其余区域沿用导航搜索。 | `src/sql_editor/panel.rs`、`src/ui.rs`（`win.focus-search`） |
| 聚焦 Objects 检索 | `Ctrl+Shift+F` | 固定 Objects 页活动时聚焦页内检索框 | `src/ui.rs`（`win.focus-objects-filter`） |
| 清除 Objects 检索 | `Esc` | 检索框内清空关键词，保持输入焦点 | `src/tabs.rs::ObjectsPage::new` |
| 导出当前标签 | `Ctrl+Shift+E` | CSV（表标签先选范围） | `src/ui.rs:329`、`src/ui.rs:4702` |
| 执行 SQL | `Ctrl+Enter`、`Ctrl+Shift+Enter` | 智能执行按当前选区或全文取原文。后者只执行光标所在、边界和会话模式可确认的当前语句。各入口共用执行守卫。输入法组合及局部弹层优先处理按键。见 `tabs.query.actions`。 | `src/sql_page.rs`、`src/ui.rs`（`win.execute`） |
| 取消查询 | `Esc` | 输入法组合或原生弹层优先处理。查询工具栏和结果区的原生菜单先收起，再由后续 Esc 处理查询取消。查询取消幂等，工具栏 Stop、快捷键和状态栏取消按钮共用动作。结算取实际响应，已加载行保留，查询取消不改变事务语义。 | `src/sql_page.rs`、`src/ui.rs`（`win.cancel`） |
| 编辑辅助弹层 | `Ctrl+Space`、`Ctrl+Alt+F`、`Ctrl+H`、`Ctrl+G`、`Escape` | Ctrl+Alt+F 保留局部查找，Ctrl+H 查找替换，Ctrl+G 跳行。输入法、当前原生候选及局部弹层先处理 Escape，其后沿用查询取消。一次 Escape 只处理最高优先级动作。 | `tabs.query.editor` |
| SQL 编辑缓冲区命令 | `Tab`、`Shift+Tab`、`Ctrl+/`、`Ctrl+Z`、`Ctrl+Shift+Z`、`F6` | 焦点在 SQL 编辑器时使用本实例的缩进、行注释、历史和选项焦点。网格撤销仍归网格，有效的窗口导航和 Objects 检索快捷键保持原作用域。见 `tabs.query.editor`、`tabs.query.editor.options`。 | `src/sql_editor.rs` |
| 关闭表格工具面板 | `Esc` | 关闭当前原生弹层并放弃未应用草稿；下拉选项展开时先收起下拉选项。 | `src/data_page.rs::connect_top_toolbar` |
| 表数据网格选择 | 方向键、`Shift`+方向键、`Ctrl+A`、`Esc` | 仅表数据网格浏览焦点，移动、扩展、全选当前页或清选区。文本输入保留原生快捷键，普通 Tab 沿用原生焦点链。 | `src/data_page/selection.rs::grid_key` |
| 表数据编辑 | `F2`、`Enter`、`Tab`、`Shift+Tab`、`Esc` | 详见 `data_page.editor`。输入法组合与文本自身的快捷键由原生控件处理。 | `src/data_page/selection.rs::grid_key` |
| 表数据剪贴板与右键菜单 | `Ctrl+C`、`Ctrl+V`、`Shift+F10` 或菜单键 | 表网格浏览焦点中按当前 Cells / Rows 选择调用共享命令。编辑器及 SQL 输入维持原生文本快捷键。 | `src/data_page/selection.rs::grid_key` |
| 表数据撤销与应用 | `Ctrl+Z`、`Ctrl+S` | 网格浏览焦点中撤销本地工作区操作或应用已确认草稿。显式事务由 Commit 提交。 | `src/data_page/selection.rs::grid_key` |
| 表结构草稿撤销 | `Ctrl+Z` | 表设计工作区焦点下撤销共享草稿中的最近一次修改。编辑文本时由原生文本缓冲处理。 | `src/table_design.rs::TableDesignPage` |
| 表设计和视图预览分隔 | `F8`、方向键、`Enter`、`Esc` | 从分栏子区聚焦原生把手，调整比例、确认或取消。表设计可用 `Ctrl+Home` 恢复当前子页的默认比例。 | `src/table_design/chrome.rs`、`src/sql_page/split.rs`、`view_design.splitter` |
| 列表移动 / 激活 | `↑` `↓` / `Enter` | GTK 默认；`Enter` 等同双击（树与 `Objects` 页三列表格） | `src/tree.rs:1813`、`src/tabs.rs:909-925` |
| 界面密度升一档 | `Ctrl+Plus`（`Ctrl+KP_Add`、`Ctrl+=`） | 见组件 `shell.density`：目标档在当前显示器放不下时忽略并记日志，已在最高档时同样忽略 | `src/ui.rs:357-366`、`src/ui.rs:4859` |
| 界面密度降一档 | `Ctrl+minus`（`Ctrl+KP_Subtract`） | 见组件 `shell.density`；已在 `compact` 时忽略 | `src/ui.rs:365`、`src/ui.rs:4868` |
| 界面密度重置 | `Ctrl+0` | 直接回到 `compact`（不是「回退一个可用档」） | `src/ui.rs:366`、`src/ui.rs:4877` |

### 8.2 危险操作确认规则

总原则：**可能改动数据或不可逆的操作，按风险给确认；普通查询不加确认**。满足以下任一条件
就必须确认：变更行数 **> 100**，或**包含任何删除**（删除单独警告）。

| 操作 | 触发条件 | 对话框与按钮 | 源码依据 |
|---|---|---|---|
| 提交行变更 | 变更 > 100 行，或含删除（本地判定）；服务端要求 `acknowledge_risk` 时**再次**走同一个对话框 | 标题「确认提交变更？」；正文给更新 / 删除行数与删除警告，>100 行时追加「变更数超过 100 行的风险阈值…」；按钮 取消 / 确认提交（破坏性，默认取消）；取消 →「已取消提交（未发送任何变更）」 | `src/table_data.rs:30`、`src/table_data.rs:481-517`、`src/data_page.rs:4286-4331` |
| 回滚事务 | 有活动事务 | 标题「回滚事务？」；有脏行时正文写明会丢弃数据库侧变更与 N 行界面更改；按钮 取消 / 回滚（破坏性，默认取消） | `src/data_page.rs:4485-4530` |
| 断开连接 | 已连接 | 标题「断开连接？」；说明只关浏览会话、数据页另一条会话仍可看已加载数据；按钮 取消 / 断开连接（破坏性，默认取消） | `src/ui.rs:2954-3009` |
| 删除已保存连接 | 连接在配置里 | 标题「删除连接？」；按钮 取消 / 删除连接（破坏性，默认取消） | `src/ui.rs:1310-1389` |
| 关闭单个标签 | 未保存 SQL、未确认输入、脏行、待提交的结果行、活动事务或执行中的查询 | 标题「关闭标签？」。按实际影响和可执行动作显示确认按钮，默认取消。逐组件行为见 `tabs.close_dialog` | `src/tabs.rs::TabSet::on_close_page` |
| 关闭窗口、退出应用或换语言重启 | 任何标签有需保护的 SQL、未提交更改、活动事务或执行中的查询 | 标题「有未提交的更改」。逐表列出数据编辑及未确认输入，逐标签列出未保存 SQL 和会话操作。取消保留工作区，放弃后才继续退出或换语言。 | `src/ui.rs::confirm_close_with_dirty` |
| 覆盖已存在的导出文件 | 目标路径存在 | 再确认一次；默认**不覆盖**（默认取消） | `src/export_ui.rs:607-668` |
| 重启本地服务 | 后端失效 | 使用「Sqarvo 需要重启」对话框，恢复在原窗口保留现有工作区和 SQL 缓冲区，失效会话禁用。 | `src/ui.rs::restart_software` |

表与视图结构保存准备实际服务端计划，展示 SQL、风险及复制、取消和确认。默认 Enter 走取消或由当前输入控件处理，显式激活确认才可经当前守卫派发一次。
保存按当前真实结构、实际权限及资源冲突判断。数据库回执决定结算，历史诊断不作为前置条件。
成功和部分成功自动读取当前结构。已确认成功时读回可有界重试，耗尽后仍保留成功结论，提供只读刷新动作。回执丢失时保留已经取得的结算证据，界面显示本次结果无法确认，禁止自动重发原 DDL。


### 8.3 加载 / 空 / 错误 / 取消 / 断开 五态

工作区状态的布局与详情入口遵循 [UI 设计原则](design-principles.md#自解释优先不靠文字说明)。

| 状态 | 对象树 | `Objects` 页 | 表数据页 | 查询标签 | 外壳 / 状态栏 |
|---|---|---|---|---|---|
| **加载** | 占位行「读取中…」/「加载中…」 | 状态行「正在读取…」 | 占位页「正在读取表数据…」+ 工具条 spinner 与「正在读取表数据…」 | 结果区「正在执行…」、取消按钮可点 | 启动/握手：居中 spinner + 阶段文案；分页摘要「读取中…」 |
| **空** | 空分组说明行；注册表为空 → 状态页「还没有保存的连接」 | 空态页（「没有选中对象」+ 说明）或「（这个库里没有这类对象）」 | 按结果区分「没有数据行」「没有匹配的数据行」与带 offset 的空页。已知字段保留表头。新增草稿出现时收起空态提示。 | 空 SQL 提示「SQL 不能为空：请输入后按 Ctrl+Enter」 | 行操作全禁用 + 原因 tooltip |
| **错误** | 占位行「读取失败…」+ 状态行错误码 | 「读取失败：<headline>（<code>）」 | 工具栏过程状态、状态栏及适用的逐行错误列表。已加载行保留 | 失败态（保留已加载行），区分「客户端上限」与「查询失败」 | 后端四态错误页 + 「重试」 |
| **取消** | 不适用 | 不适用 | 取消提交 = 整批回滚，脏行与编辑文本保留；分页取消由新一轮读取覆盖 | 取消后状态 `Cancelled`，保留已加载行 | 导出取消 → 无半截文件 |
| **断开** | 该连接的层全部作废；其它连接不受影响 | 页面保留，下一轮请求报「这条连接没有浏览会话」 | 工具栏和状态栏标注断开。恢复入口提供会话和输入保留详情，已加载行保留为只读 | 工具栏标注失连并提供适用的恢复动作，执行 / 取消禁用 | 存续的普通标签保留实际标题归属，业务区显示失连；没有工作区时外壳展示断开状态 |

### 8.4 失败文案的硬约束

| 约束 | 具体要求 | 源码依据 |
|---|---|---|
| 不泄露凭据 | 界面与日志都不得出现密码、`credential_ref` 指向的密钥值、会话 token；`ConnectionDraft` 的 `Debug` 把密码打成 `<redacted>`；错误类型模块明确「不得包含会话 token 或任何凭据」 | `src/backend/connection.rs:7`、`src/backend/connection.rs:243`、`src/backend/error.rs:1-7` |
| 不回显已保存密码 | 编辑已保存连接时密码行永远留空；有 `credential_ref` 就复用引用，提示「密码将从系统凭据库读取」 | `src/dialog.rs:579-613` |
| 不展示堆栈 | 界面只写可操作文案（下一步做什么），不出现 panic / backtrace / 内部结构体；日志可以更详细，但也不含凭据 | `src/backend/error.rs:1-9`、`src/backend/table.rs:792-794` |
| 稳定错误码 | 失败文案形如「<headline>（<code>）」或「<headline>：<detail> [<code>]」；分类不合并成一句「失败」 | `src/backend/table.rs:792-794`、`src/tabs.rs:962-966` |
| 不编造字段 | 拿不到的值不出现；不写 `—` / `N/A` / 空占位冒充；估计值必须写「约」 | `src/inspector.rs:349-359`、`src/browse_view.rs:635-646` |
| 不假装成功 | 资源导航隐藏未实现能力；服务端错误按实际原因反馈；删除配置成功但密钥未删时如实提示 | `src/tree.rs:302-310`、`src/ui.rs:454-472` |

### 8.5 编辑权限与数据库写入

客户端已知目标不可编辑时，必须拒绝编辑和确认粘贴预览。外部数据库撤权尚未被客户端感知时，
有效的预览仍可确认并形成草稿。本地暂存不发送数据库写入 RPC。执行「应用更改」时，以服务端的
实际权限校验为准。权限拒绝须显示真实错误，并保留尚未成功应用的草稿。本规则沿用现有权限状态
与回执，不引入权限轮询、额外权限探测 RPC 或新的权限缓存。

2026-12-01，维护者确认上述 A08.C7 验收口径。原要求将撤权与其他预览失效条件并列。S16-R2
在预览打开期间实测 MariaDB 表级撤权，确认后的草稿只存在本地，Apply 返回
`mariadb.permission_denied`，独立会话读到原值，更新审计为零。组件行为见
[`data_page.paste_preview.stage`](components/data_page.toml) 和
[`status_bar.row1.ops.apply`](components/status_bar.toml)。

---

## 9. 已知偏差与存疑

**本节只列仍未收口的项**：代码与产品口径尚未一致、或实现留有已知边界的地方。已收口的条目
已从本节删除，其口径直接写在本文件正文相应小节；历史核验快照见 git 历史（`32b049c`
的 `ui-behavior-contract.review.md`，已删除，只作为那次核验的记录存在）。

**共享档案与 MCP 策略界面**。Linux GTK 提供共享档案的加载、保存与删除，MCP 管理页
提供两项策略、状态指示、风险确认、回环 HTTP 服务管理和 Agent 接入。行为见 [策略组件](components/workspace.toml)
及 [风险确认框](components/dialog.toml)。旧 WinUI 交互差异见 [ADR 0043](../decisions/0043-frontend-platform-scope.md)
所指归档。

**主动断开与 ADR 0021 的历史口径**。ADR 0021 决策 6 曾描述断开连接时关闭所有关联页。
主动断开会结束该档案的浏览会话。数据页和查询页继续使用各自的会话。依赖原浏览身份的
结构会话进入释放，设计工作区仍保留冻结草稿。现行确认文案见 §8.2，后端失效按 §8.3 处理。

**独立标签会话释放不确定**。建立请求超时且未取得连接 ID，或断开结果无法确认时，名额继续占用。
同一个仍存活的外部伴生进程重新握手不会清除此状态。旧进程已经回收，或恢复时可确认旧 PID
已退出，才释放对应名额。可由拥有该外部伴生进程的调用方正常停止它，再通过现有恢复入口重新握手。

**PostgreSQL Database 与 Schema**。数据库树为每个已打开的额外 Database 建立一个浏览会话，
窗口内额外会话总数上限为 8，断开档案时释放。新建查询或表数据标签使用各自的物理会话。
v0.2.3.5 延后 PostgreSQL 受管表和视图设计、MCP 受管 DDL 与相关结构租约和回执恢复。
对象结构查看、Inspector 与 SQL 编辑器的原生 DDL 继续可用。受管入口按驱动能力隐藏。
参见[本版范围](../releases/v0.2.3.5.md#维护者授权延期)。
数据库浏览会话失效时移除其 Schema 与旧搜索结果。释放回执不确定时保留额度，已知连接可重试释放。
现有对象引用无法区分重载例程和不同表上的同名触发器，Linux 对象树当前提供 Tables 与 Views。
查询保留会话原生 Schema 搜索路径，可用 Schema 限定名访问具体对象。

**Linux 标签指针排序边界**（[tabs.strip.tab](components/tabs.toml)）。GTK 4.22.4 /
libadwaita 1.9.1 在 X11 的原生桌面拖放路径上曾复现 Escape 后页面仍临时摘下，日志见 S6-A
隔离用例 `run.RQhVMOwj`。当前 Linux 在原生手势收到主按钮前捕获标签操作，通过公开的
AdwTabView 排序 API 实现同窗口重排。越界、Escape 或手势取消恢复当前存续的原始实例顺序；
重新移入时须重新起拖。原生标签移动动画期间，可访问性子节点枚举采用原生绘制排序，标签列表、
位置键及关闭目标均使用 AdwTabView 的页面模型。隔离 X11 已用真实 `Alt+数字` 验证重排后的位次。

**Linux 原生标签布局**（[标签条](components/tabs.toml)）。libadwaita 1.9.1 的
`expand-tabs=false` 限制整排扩张，不过原生布局仍统一分配普通标签宽度。名称和控件用于计算
每项的内容宽度请求，实际分配可偏离单项请求及三档宽度目标。普通标签之间沿用原生固定间距，
公开 API 没有逐档间距设置。标签和搜索框的实际高度仍可能受系统主题的自然最小尺寸影响。
加号使用原生末端动作槽，非溢出时允许加号与最后普通标签之间留白。

已知边界（不是偏差，列在这里方便检索；「正文」列的 § 是已退役章节的编号，对应组件见 §1–§7 指针）：

| 边界 | 现状 | 正文 |
|---|---|---|
| 多显示器、高 DPI、Wayland | 隔离 X11 已覆盖标题栏拖动、双击最大化、原生窗口按钮与菜单。跨显示器迁移、系统高 DPI 和 Wayland 合成器行为需要相应的隔离会话补测。 | 窗口尺寸与布局 |
| 快捷键验收方式 | 当前隔离 X11 runner 可通过 XTEST 注入按键。部分既有用例复用 GApplication 绑定的同一动作 | §8.1 |
| 表数据事务失败与未确认状态 | 使用事务状态和回执语义。Linux 隔离 GTK 功能用例验证失败时只有回滚可用，缺少确定回执时工作区停用事务动作。 | §5 |
| 表数据行号与表头（Linux） | 行号是原生第一列，随横向滚动，因为 GtkColumnView 的公开 API 未提供固定列。列宽手势使用 GTK 自带命中区，列头 Inspector 避开两侧边缘。GTK 4.22 的 AT-SPI 将原生列头导出为 filler，完整名称与说明仍可读取。 | §5 |
| 表数据顶部工具可达性 | 按中央工作区分配宽度压缩过程消息并收纳工具。Linux 隔离 GTK 功能用例覆盖三档 More 锚定，外观由人工确认。 | §5 |
| MariaDB 11.8.6 已有视图修改 | 普通视图使用乐观并发检查和原生 `ALTER VIEW`。确认窗口提示最终检查与派发之间仍可能发生外部变更。 | [ADR 0051](../decisions/0051-schema-concurrency-policy.md) |
| 远程资源搜索的取数上限 | 用户显式触发后，目录层与每个库的搜索都只取第一页（`NODE_PAGE_SIZE = 500`），不翻页；库数量或单个库的命中数超过一页时结果不完整（日志写明「目录层还有下一页」），后续需要按库翻页或服务端子树搜索 | §2.4 |

查询结果选择器的可访问名称、角色和选中反馈见组件 `tabs.query.results.result_picker`。
