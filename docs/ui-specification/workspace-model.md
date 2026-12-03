# 工作区模型与区域规范

本文件只剩**版式与区域**：区域划分与布局算术（§2）、平台映射（§8）、不出现与禁用（§9）、
键盘指针（§10）、密度与可访问性（§11）、与原型的有意偏差（附录 A）。

> **行为与组件不在本文件。** 逐组件的行为、样式归属、生命周期与Active 平台同步状态在组件注册表
> [`components/`](components/README.md)（可读产物 [ui-components.md](ui-components.md)）；全局规则
> （快捷键、危险操作、失败文案）在 [ui-behavior-contract.md](ui-behavior-contract.md) §8。
> 冲突时行为按注册表、版式按本文件。

- 结构来源：Figma `v0.2 / Low-Fi / 1200×800`（node `12:1493`，1200×800）；同族帧
  `v0.2`（`7:171`）、`v0.2-backup`（`12:732`）、`oranginal`（`7:452`）不是本规范的依据。
- 配套决策：[ADR 0021](../decisions/0021-workspace-tab-session.md)（标签 ↔ 会话）、
  [ADR 0022](../decisions/0022-table-browse-pagination.md)（分页/排序/筛选/总数）、
  [ADR 0023](../decisions/0023-cross-platform-shell.md)（区域一致与原生控件）。
- 设计原则与六种状态的要求见 [design-principles.md](design-principles.md)；本文件只定义结构，
  不重复原则。

> 原型是低保真结构模型：`LO-FI` 徽章、`CN`/`NQ`/`TB`/`VW`/`ƒx`/`QR` 代号、右下角
> `appendinfo` 注释组都是图例，不是产品元素。附录 A 列出全部有意偏差。

## 1. 基准

| 项 | 值 |
|---|---|
| 参考窗口 | 1200 × 800 |
| 默认窗口 | **按显示器逻辑工作区分四档**，规则与取值见 [scaling-and-window-sizing.md](scaling-and-window-sizing.md) §5.2；1200 × 800 只是参考窗口，不再是默认值（原 1100 × 720） |
| 最小窗口 | 840 × 600 / 1050 × 750 / 1260 × 900 为基准，按逻辑工作区收敛，实际下限受原生控件约束。见 [窗口尺寸 §5.4](scaling-and-window-sizing.md#54-最小窗口尺寸) |
| 界面密度档 | 三档 `compact` 100% / `comfortable` 125% / `large` 150%，数字唯一真值是 [metrics.toml](metrics.toml)；本表以下各行的数字按「compact / comfortable / large」三档给出（100% 档就是参考窗口那一套，原型与截图基线都用它）。切档的入口、可用性守卫与切换后的窗口变化见 [ui-behavior-contract.md](ui-behavior-contract.md) §1.5 |
| 侧栏宽度 | 首选、最小与最大取 `sidebar_width` / `sidebar_min` / `sidebar_max` |
| 信息面板宽度 | 首选、最小与最大取 `inspector_width` / `inspector_min` / `inspector_max` |
| 行高 | 树 24 / 30 / 36；数据行 32 / 40 / 48；表头内容高 `column_header_min_height` 26 / 33 / 39（100% 档实测总高 **30** = 26 内容 + 上下各 2px） |
| 字号 | 标题 13 / 16 / 20 semibold；界面 12 / 15 / 18；数据单元格 13 / 16 / 20；信息面板 10 / 13 / 15；状态栏 11 / 14 / 17 |

## 2. 区域

六个区域自外向内、自上而下：

| 区域 | 高度 | 内容 | GTK 载体 |
|---|---|---|---|
| 01 窗口外壳 | `header_height` | 全宽标题与菜单 | `AdwHeaderBar` |
| 02 主工具条 | `toolbar_height` | 全宽单行，左侧动作和分类，中间弹性目标区，右侧布局控制。控件行为见注册表 `shell.toolbar` | `GtkBox` + 原生按钮及弹出菜单 |
| 03 对象树 | 自适应 | 连接标题、固定搜索、反馈、独立滚动对象树 | 外层 `GtkPaned` 起始侧 |
| 04 工作区 | 自适应 | 标签、业务内容、行操作和分页 | 内层 `GtkPaned` 起始侧 |
| 05 状态栏 | `status_height` | 全宽 SQL 摘要、最后刷新、启动态连接摘要及 MCP 状态 | 窗口底部 `GtkBox` |
| 06 信息面板 | 自适应 | Inspector 内容 | 内层 `GtkPaned` 末端侧 |


### 2.1 布局算术

分栏以窗口内容实际可用宽度为输入。中央目标宽高、分隔把手及恢复余量见 [metrics.toml](metrics.toml)。
中央宽度等于可用宽度减去可见侧栏与其把手。紧凑档默认首选下，1440 宽分配左 260、中央 888、右 280。
宽 1092 时右栏恰可见，降至 1091 折叠，恢复宽度 1116。右栏折叠时左栏在 786 恰可见，降至
785 折叠，恢复宽度 810。原生控件的自然最小尺寸可限制实际可拖到的窗口大小。

分栏交互与状态见组件注册表 `shell.layout`，持久化见 [窗口尺寸 §7](scaling-and-window-sizing.md#7-持久化)。

## 3. 标签模型

组件与行为见 [`components/tabs.toml`](components/tabs.toml)。查询标签按动作行、SQL 编辑器、分隔把手、
结果区连续排列。编辑器将双向滚动区及局部状态行作为一个子区接入纵向 GtkPaned，分栏两端独立滚动。分栏可用高度为 GtkPaned
的分配减去原生把手，两端最小高度目标由 `query_editor_min_height` / `query_results_min_height`
给出。比例和布局操作分别见 `tabs.query.splitter` 与 `tabs.query.layout`。
查询结果区的单行工具栏左侧为 `tabs.query.results.result_picker` 及
`tabs.query.results.views`，右侧为状态、导出及关闭。两组间以弹性空间分配余量。
下方内容由原生 Stack 在消息、摘要及网格间切换。使用的尺寸令牌见缩放规范。
标签 ↔ 会话的模型见 [ADR 0021](../decisions/0021-workspace-tab-session.md)，`Objects` 固定页宽度在
[metrics.toml](metrics.toml)（`objects_min_width`）。本节不再维护第二份行为描述。

表结构设计标签依次排列名称行、子页导航行与内容区。名称行先为标签文字预留空间，其余宽度由
名称框与右对齐的库或 Schema 名按一比三分配。子页导航左侧排列字段、索引、约束和选项，右侧显示当前草稿状态。
三个列表页使用纵向 GtkPaned，上区包含独立滚动的轻网格及局部操作行，下区为独立滚动的详情。
有效高度从原生分配减去 `panel_handle`，默认列表比例使用 `design_split_list_percent`。
字段属性随可用宽度切换列数，选项以独立纵向滚动的紧凑表单呈现。交互见 [表结构设计器登记](components/table_design.toml)。

## 4. 对象树

见 [`components/object_tree.toml`](components/object_tree.toml)。侧栏宽度的算术在本文
§2.1，行为口径的指针见行为契约 §2。

## 5. 信息面板（Inspector）

见 [`components/inspector.toml`](components/inspector.toml)。表信息承接导航叶节点的索引与触发器分页、
刷新和 SQLite 触发器独立 DDL 操作。宽度与钳制规则在 §2.1 与 metrics.toml。

## 6. 表格浏览

见 [`components/data_page.toml`](components/data_page.toml)。列宽 / 行高 / 分页模型在
[metrics.toml](metrics.toml) 与 [ADR 0022](../decisions/0022-table-browse-pagination.md)；原 §6.1 的
导出细节已并入 `data_page.export_menu.*`。表顶部工具栏位于表标签内部、网格上方，
由事务组、可压缩的过程状态和工具组构成。工具组按工作区实时分配宽度将低频入口收纳到
更多菜单，尺寸使用 `table_top_*`，独立于全局工具栏、网格和底部操作区。

## 7. 状态栏

见 [`components/status_bar.toml`](components/status_bar.toml)。`status_height` 为全局状态行目标高度。
中央操作行与全局状态行分别布局。底栏使用 `table_bottom_*`，保留原生行动按钮和分页；读数和低频命令按中央区实际可用空间收纳。

## 8. 平台映射

区域与语义由公共规范维护，控件与外观遵循平台原生惯例。当前映射覆盖 [Active 前端](../../frontend/platforms.toml)。

| 区域 | Linux（GNOME / GTK4） |
|---|---|
|---|---|
| 窗口外壳 | `AdwHeaderBar` + `AdwWindowTitle` |
| 菜单行 | 不设；用 headerbar 主菜单 + 快捷键 |
| 窗口控制按钮 | 不实现，交给系统 |
| 主工具条 | `GtkBox` 分组按钮 |
| 标签条 | `AdwTabView` + `AdwTabBar`（chrome 行） |
| 状态栏 | 全宽 `GtkBox` |
| 信息面板 | `GtkPaned` 子控件 + `GtkStack` |

主菜单（Linux headerbar）只保留有实现支撑的集合：文件（新建连接 / 新建查询标签 /
退出）、表（导出 CSV）、帮助（关于 Squarvo，含后端版本 / 协议 / PID / 端点文件 / 驱动清单；
「查看日志」在 v0.2.3.2 由后端失效对话框提供）。视图与查询两个子菜单**整项不挂**（不留空菜单）；
「关闭标签」与表的事务 / 刷新 / 新增行 / 删除选中行也不在菜单里——这些动作仍由 `win.*` 注册，
有快捷键的照旧（`Ctrl+W` / `F5`），其余入口在工具条与状态栏。菜单与工具条的可用性走
同一个后端就绪状态：后端未握手时「新建连接 / 新建查询 / 执行 / 取消 / 表动作」全部禁用，
布局按钮在工作区外壳存在时可操作，重置布局位于「视图」菜单。
`Favorites`、`Tools`、`Window` 在 v0.2.3 不出现（无收藏、无工具集、无多窗口）。

## 9. 不出现与禁用

| 元素 | v0.2.3 处理 |
|---|---|
| 导入（`IN`） | 按钮禁用 + tooltip「导入在 v0.2.5 提供」，不弹假对话框 |
| 导出（`EX`） | CSV 已可用：查询结果导出**已加载的行**（不重跑 SQL）；表数据弹出范围选择：**当前页**（默认，只写本页已加载行）或**整张表**（按 offset 逐页取回、写进同一个文件，带进度与取消；取消 / 失败不留半截文件）。JSON / SQL 格式禁用并说明 |
| `More` 菜单 | 只放已实现项；空则隐藏 |
| 结构对比、ER 图、数据同步 | 不出现 |
| 视图切换（`▦ / ▥`） | 面板视图不实现，按钮隐藏 |
| 「断开后端」 | v0.2.3.2 移除（三处：表格工具条 / 查询页 / 启动页）。用户看不到前后端之分；后端失效时只提供「重启 Sqarvo」与「查看日志」 |
| 平铺列表、页脚 `DDL` 按钮 | v0.2.3.2 移除：对象树是唯一入口 |

## 10. 键盘

快捷键的完整语义以 [ui-behavior-contract.md](ui-behavior-contract.md) §8.1 为准（以 Linux
代码为依据）；本文件不再维护第二份列表，避免与实现漂移。

快捷键必须对应可用动作。

## 11. 密度与可访问性

- 三档密度使用同一工作区结构。控件尺寸取当前档的 [metrics.toml](metrics.toml)。
- 紧凑化不得破坏：焦点可达（键盘可走完树 → 标签 → 表格 → 面板）、可见的焦点环、
  最小点击区域 24×24、对比度 ≥ 4.5:1（正文）。
- 表格与树必须能用键盘完成选择与滚动。隐藏持有焦点的侧栏时，将焦点移到仍可操作的工作区。

## 附录 A：与原型的有意偏差

1. 不实现自绘窗口控制按钮，使用系统控件。
2. 不实现窗口内菜单行于 Linux。
3. 表格宽度按布局算术计算（§2.1），不沿用 772。
4. 搜索框与反馈位于导航上部，输入、清除及结果沿用对象树的处理。
5. ~~状态栏行 2 右侧增加「连接 · 事务 · 耗时」~~（v0.2.3.3 删除）：原型只有 SQL 摘要/记录数/
   刷新时间；会话级信息改由标签名 `对象 @ 库` 与表格工具条承担，状态栏行 2 只留 SQL 摘要与
   `Last Refresh`。
6. `LO-FI` 徽章、代号字形、`appendinfo` 注释组不实现。
7. 表头合并成**单行**「列名 · 原始类型」（12px semibold，中点分隔，底色取原类型提示条
   的窗口底色）：原来第二行的类型条带（11px 右对齐）删除，同一信息不再出现两处。
8. 表格工具条为**一行**。左侧是 Tx 和状态圆点，中间的过程消息随空间收缩，右侧依次是
   筛选、排序、列显隐、导出。直接入口与更多条目共用图标及状态样式。四个工具使用同系列的
   原生弹层，筛选和排序以可直接编辑的规则行呈现。尺寸见
   [缩放规范](scaling-and-window-sizing.md)，动作见组件注册表。
   行变更由中央底栏处理，显式事务沿用表格顶部入口。
   状态圆点的尺寸取 `status_dot`，活动状态及最近动作记录见 `data_page.toolbar.status_dot`。
   主动刷新从中央底栏或 F5 进入。
9. 原型里的「对象树 / 平铺列表」切换在 v0.2.3.2 **整体删除**（平铺列表没有不可替代的价值，
   且与 `Objects` 页的列表重复）。
10. 标签条使用 `tab_strip_height`。中央区高度由 GTK 按原生标签条与操作行的实际分配给出，
    原生最小高度的边界见 [行为契约 §9](ui-behavior-contract.md#9-已知偏差与存疑)。固定 `Objects` 页用
    `set_page_pinned(true)` 钉在最左，显示图标且无法关闭。
