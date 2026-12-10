# 界面缩放、窗口尺寸与显示器适配

本文件定义 Active 前端的**界面密度档、初始窗口尺寸、显示器识别与窗口几何持久化**。
共享数字以 [metrics.toml](metrics.toml) 为准。现行平台范围见 [平台状态](../../frontend/platforms.toml)。

配套决策：[ADR 0026](../decisions/0026-ui-scaling-window-sizing.md)。

## 分工

| 文件 | 管什么 |
|---|---|
| [`metrics.toml`](metrics.toml) | **数字**：三档密度下每一个尺寸的取值 |
| **本文件** | **规则**：三档怎么选、窗口选多大、换显示器时怎么重算、怎么持久化 |
| [`workspace-model.md`](workspace-model.md) | 版式：六区域结构、布局算术、参考窗口 1200×800 |
| [`ui-behavior-contract.md`](ui-behavior-contract.md) | 行为：缩放怎么触发、档位切换后发生什么、最小值怎么生效 |
| [`design-principles.md`](design-principles.md) | 取向：为什么不做像素级一致性、图标与密度的关系 |

冲突时：数字以 `metrics.toml` 为准；窗口与缩放规则以本文件为准；版式以 `workspace-model.md`
为准；行为以 `ui-behavior-contract.md` 为准。三份文档都不得与代码事实矛盾。

## 1. 先分清三个轴

「缩放」这个词在本项目里指三件互不相干的事，混在一起做必然出错。

| 轴 | 谁提供 | 应用侧怎么处理 | 会不会进代码 |
|---|---|---|---|
| **A 系统 DPI / 缩放因子** | 操作系统：GNOME 的缩放设置 | **不处理**。GTK 的逻辑像素是密度无关的单位，框架会把它换成物理像素 | **永远不乘进密度档**，否则双重缩放 |
| **B 界面密度档** | 本产品：`compact` / `comfortable` / `large` | 换一套 [`metrics.toml`](metrics.toml) 的数字 + 重载样式 | 是 |
| **C 字号（无障碍）** | 操作系统：`text-scaling-factor` | 跟随系统，**不另设应用内字号设置**（见 §3.3） | 否 |

GTK 的逻辑坐标：

- GTK 4 在 `GDK_SCALE=2` 下，应用侧读到的仍是 **1200×800 逻辑像素**（实测：布局日志与 1× 完全
  一致，`--qa-layout-audit` 也报 `窗口 1200x800`）。也就是说 A 轴对布局算术透明。

## 2. 密度档

三档，取值见 `metrics.toml`：

| 档位 id | 标签 | scale | 适用 |
|---|---|---:|---|
| `compact` | 紧凑（100%） | 1.0 | 默认值。1080p 及以下、以及习惯紧凑密度的用户 |
| `comfortable` | 舒适（125%） | 1.25 | 1080p / 2K |
| `large` | 大（150%） | 1.5 | 2K / 4K；1080p 上只在「操作系统缩放 100%」时可用 |

### 2.1 不提供小于 100% 的档位

不是没做，是**在现有基准值上做不出来**，理由记录在此以免以后重复讨论：

- 100% 档已经贴在下限上：`row_height_tree = min_target = icon_button_height = 24`，
  `font_data_cell = 13`（12px 渲染 CJK 会裁笔画，`layout.rs` 有实测注释）。
- 80% 会得到 19px 命中区与 10.4px 单元格字：同时违反 `workspace-model.md` §11 的最小点击区、
  `design-principles.md` 的图标描边下限、以及 `layout.rs` 的编译期断言与单测。
- 收益被高估：窗口固定 1200×800 时，80% 只是 17 行 → 23 行、表格宽 +17%。
- 真要「更密」的正确做法是先把基准字号抬上去再往下缩，那是一次视觉重构而不是一个缩放旋钮。

「屏幕太小装不下 1200×800」这个真实诉求由 §5 的分档规则解决（窗口跟着工作区走），不靠缩到 80%。

### 2.2 档位可用性守卫（必须实现）

选定档位 T 后，先判断它在当前显示器上是否可用：

    可用(T) ⟺ 工作区逻辑宽 ≥ min_window_width(T) 且 工作区逻辑高 ≥ min_window_height(T)

- 不可用时不写入偏好，菜单里该项禁用，tooltip 写明「当前显示器放不下 150%：需要 1260×900 逻辑工作区」。
- 已保存的偏好不可用时，回退到下一个可用档位并记一行日志；**不静默钳制到 100%**（用户会以为设置丢了）。
- 最小窗口本身也要按工作区收敛（§5.3），但「可用性守卫」用的是**未收敛**的
  `min_window_width/height(T)`——否则任何屏幕都能声称自己支持 150%。

### 2.3 切换档位时窗口跟着放大（关键，别漏）

切档后，window_size 依 §5 调整窗口，Shell 按新档指标与最新可用宽度重新分配侧栏。
首选宽度在内存和磁盘都保留紧凑档归一值。自动压缩、折叠和密度往返仅改变实际分配。
系统 DPI 由 GTK 统一处理。

### 2.4 触发入口与快捷键

| 动作 | 键 | 行为 |
|---|---|---|
| 密度档 + | `Ctrl+Plus` / `Ctrl+KeyPadAdd` | 提升一档（到顶禁用） |
| 密度档 − | `Ctrl+minus` / `Ctrl+KeyPadSubtract` | 降低一档（到底禁用） |
| 密度档重置 | `Ctrl+0` | 回到 `compact` |
| 菜单 | 视图 → 界面缩放（三个单选项 + 当前项打勾） | 与快捷键同一 action |

不用 `Ctrl+滚轮`：滚轮在数据网格与 SQL 编辑器里已有语义（滚动、编辑器内字号是另一件事）。

## 3. 度量真值的使用方式

### 3.1 各端只读、不计算

`metrics.toml` 里三档的每一个值都是**写死的整数**。各端不要在运行时用「基准 × scale」算：

    Rust `12.5f64.round()` → 13     (half-away-from-zero)
    C#   `Math.Round(12.5)`  → 12    (half-to-even，默认)
    Swift `12.5.rounded()`   → 13

不同运行时会静默漂移 1px，而这种偏差只在特定档位出现、肉眼几乎发现不了。接入方式：

| 端 | 方式 |
|---|---|
| Linux（Rust） | `include_str!("../../docs/ui-specification/metrics.toml")` + `toml` 解析，启动时解析一次；单测断言不变量（§3.3）与「与 baseline 完全一致」 |

工作区标签栏使用 `tab_strip_height`，普通标签采用 `tab_height`、
`tab_min_width` / `tab_max_width`、`tab_radius`、`tab_padding_h` 与 `tab_close_icon`。
内容宽度请求按标题测量、类型图标、未保存圆点的预留空间及关闭控件计算。
固定 Objects 使用 `objects_min_width`，与普通标签共用高度和圆角。
`gap_xs` 是三档标签间距目标；当前 GTK 标签间距沿用原生值，
实际宽高分配限制见[行为契约 §9](ui-behavior-contract.md#9-已知偏差与存疑)。
左中接缝使用 `panel_handle` 命中区和居中细线，标签栏的边缘留白使用 `gap_xxs`。

表设计器的名称、导航与局部操作行复用 `table_top_height`、`table_top_button` 和
`query_toolbar_item_gap`。名称框在行内垂直居中，使用 `table_top_padding` 作为水平内距，
圆角使用 `table_tool_button_radius`。局部操作的图标与文字使用 `query_toolbar_icon_text_gap`，
分隔手柄复用 `panel_handle`。
字段属性使用 `design_property_*` 控制间距和短控件宽度，并用 `design_two_column_min_width`
根据可用宽度重排属性。选项表单上限为 `design_options_form_max`，索引初始列宽结合
`design_grid_*` 与实际文字测量。分屏当前分配可钳制，每个设计标签内各列表页的首选比例保存在内存中。

视图设计器与表设计器共用名称行的三档度量。局部操作按钮沿用 `table_top_button`、
`query_toolbar_item_gap` 和 `query_toolbar_icon_text_gap`。结果区沿用查询结果操作行的
`query_result_toolbar_*`、编辑器和结果区最小高度及 `query_splitter_width`。
首次展开时按 `query_editor_ratio` 分配编辑器和预览网格，拖动得到的首选比例由各标签在内存中保存。

### 3.2 不随档位缩放的量

- **1px 描边**：`border: 1px` 在所有档位保持 1px。1.5× 的 1.5px 细线会被舍入成 1px 或 2px，
  要么消失要么变粗，两头都难看得明显。
- **图标描边**：符号图标来自 16px 网格（描边约 1.6px），图标**盒**按档位缩放（16 / 20 / 24），
  但描边不单独调。
- **图标光学补偿**（`icons.rs` 的 `OPTICAL_PX`）：必须**按比例**缩放而不是加固定像素。18px 的
  「取消 ■」在 1.5× 下应是 27 而不是 34，否则比基准盒（24）还大一圈，`icons.rs` 的
  `-6..=+2` 断言会直接失败。

### 3.3 不变量（每档都必须成立，写成测试）

| 不变量 | 200% 档 |
|---|---|
| `row_height_tree = min_target = icon_button_height` | 命中区不低于最小点击区 |
| `font_title > font_ui` | 标题层级还在 |
| `font_data_cell ≥ 13` 且 `font_data_cell ≥ font_ui` | CJK 笔画不裁、网格比界面醒目 |
| `font_panel ≤ font_ui` | 信息面板不抢注意力 |
| `icon_button_width - icon_box ≥ 4` | 图标两侧各留 2px |
| `icon_button_height ≤ row_height_tree` | 24 高的行里装得下按钮 |
| `sidebar_min < sidebar_width < sidebar_max` | 默认值在可拖区间内 |
| `inspector_min < inspector_width < inspector_max` | 同上 |
| `row_height_data > row_height_tree` | 数据行比树行松 |

全宽标题和工具条分别使用 `header_height` 与 `toolbar_height`。工具条取
`toolbar_padding_h`、`toolbar_button_height`、`gap_*`、`min_target`、`font_ui`、`icon_box`、
`toolbar_layout_icon` 与 `radius_sm`。
连接与新建查询的图文组居中，图文间距使用 `gap_sm`，文字以 `gap_xxs` 补偿视觉中线。
空间分配取当前档位的实际控件测量与文字宽度，规则见 `shell.toolbar.more`。

表数据 Tx 所在工具栏与 SQL 执行工具栏共用 `table_top_height`、`table_top_button`、`icon_box`。
表数据 Tx 的起始按钮另使用 `table_top_tx_width`。
工具组间距由 `table_top_item_gap`、`table_top_group_gap`、`table_top_padding` 提供，
按当前档位及中央工作区实际分配收纳工具。工具按钮与 More 条目共用
`table_tool_button_radius` 和 `icon_box`。筛选、排序、列显隐、导出四个弹层共用
`table_tool_panel_width` 与 `table_tool_panel_radius`，外框两侧使用 `gap_xl`。
三档内容宽分别为 332 / 415 / 498，Compact 外框目标约 358 个逻辑像素；工作区变窄时
按可用空间收缩，字段名称可省略显示，选项保留完整名称。

SQL 工具栏共享 `table_top_padding` 与 `table_top_group_gap`，组内使用
`query_toolbar_item_gap`，图文组使用 `query_toolbar_icon_text_gap`。组合执行按钮的独立
下拉使用 `query_toolbar_scope_width`。连接组之后的执行、停止、格式化、布局为同一动作组，
相邻动作等距，图文按钮按内容定宽，More 固定在右端。组合执行两片在普通态共用中性背景，
以一条细线分隔点击区域。动作和选择器沿用 `table_tool_button_radius`、`font_ui`、
`font_weight_ui` 与普通表工具的中性色阶。执行、格式化、More 和三种查询布局按档使用
[图标表](icons.toml) 的原始 symbolic 资源，停止复用普通表的实心方块。

结果区单行工具栏使用 `query_result_toolbar_height`、`query_result_toolbar_button_height`、
`query_result_toolbar_padding`、`table_top_padding` 和 `query_result_toolbar_gap`，
图标共用 `icon_box`。图文水平内距和间距分别用 `query_result_button_padding`、
`query_result_icon_label_gap`。
上下留白计入总高度，结果状态行单独分配且无上沿额外留白。消息、摘要、结果维持
图标文字与独立圆角按钮，按文字自然定宽。三个视图和结果选择器共用高度、圆角、
相邻间距及中线，当前视图用轻量中性选中填充。
结果选择器在可用空间不足时按 `query_result_picker_max_chars` 限制文本。
结果、连接和数据库下拉沿用普通表筛选、排序字段的圆角与轮廓；
这些下拉和 SQL 执行范围、More、导出的弹层共用普通表工具弹层的主题、边框和
`table_tool_panel_radius`。菜单的紧凑内距、行高、行间距及水平内距依次取
`gap_xs`、`table_top_button`、`gap_xxs` 和 `table_top_padding`。
结果列表按内容在 `query_menu_min_width`、`query_menu_max_width` 范围内取宽，
达到 `query_menu_max_height` 时可滚动。选中标记固定在行末。
编辑器状态栏继续取 `query_editor_status_height`，结果网格尺寸按原令牌。

右上角查找悬浮层用 `gap_md` 设置与编辑器上沿、尾侧的距离。默认单行提供展开、查找输入、
计数、上一处、下一处与关闭，操作图标使用 `icon_box`，高级选项展开后显示在下一行。

表数据工作区底栏独立使用 `table_bottom_height`、`table_bottom_button`、`table_bottom_icon`
及 `table_bottom_item_gap`、`table_bottom_group_gap`、`table_bottom_padding`。底栏三档高度为
32 / 40 / 48，按钮盒为 28 / 35 / 42，图标为 16 / 20 / 24。按中央区域实际分配先收纳读数，
再将低频按钮移入更多行操作。行为见 [组件注册表](components/status_bar.toml)。
单行详情切换图标按档选择 [图标表](icons.toml) 中的独立 symbolic SVG。GtkImage 沿用底栏
行操作的整数逻辑坐标定位，按 `table_bottom_icon` 请求原生逻辑尺寸。显示缩放由 GTK 处理。

表数据工作区的按行网格单独使用 `table_grid_row_height`、`table_grid_header_height`、
`table_grid_font`、`table_grid_line` 和 `table_grid_inset`。行号基础宽度取
`table_grid_row_number_width`，根据当前有效页的最大行号和状态前缀预留空间。
自动列宽按 `table_grid_column_min` / `table_grid_column_max` 钳制并计入
`table_grid_cell_padding`。`table_grid_resize_hit` 划定标题点击应避开的边缘区域，
实际拖宽由 GTK 原生命中区处理。手动列宽可超过自动宽度上限，档位切换以最后一次
用户设定的宽度及其原始档位为基准，切回原档恢复原值。

普通数据网格、单行字段／值和 SQL 查询结果共用上述 S11 网格的外围留白、表头、行高、字体、
单元格内距和分隔线度量及主题 token。单行详情的字段列默认宽度取 `table_grid_column_max`。
SQL 查询结果与普通数据网格共用自动列宽与行号测量。续拉时增量测量已加载的行，保留手动宽度。
原生列头边缘双击基于当时已加载的完整结果，不请求下一批。手动宽度独立保存在所属结果集中，切档
以最后一次调整的宽度和档位为基准。
Objects 三列表格也使用 S11 网格的背景、行高、表头、字号、内距、分隔线和选中态。
Objects 页的左右留白来自根容器的 `gap_xl`，工具栏、网格和统计信息共用该边距。

普通数据网格和单行详情的格内文本编辑沿用同一单元格的 `table_grid_font`、`font_weight_cell`、
`table_grid_cell_padding` 与对齐规则，焦点仍用 `table_grid_line` 勾勒整格。

导航标题、标题按钮与资源行使用 `navigation_header_height`、`navigation_header_button`、
`navigation_row_height`。导航与 Objects 共用搜索框视觉规则，使用 `font_ui`、
`objects_filter_height`、`radius_sm`、`icon_box`、水平内距 `gap_xs` 和图文间距 `gap_sm`。
导航搜索区外侧与下沿使用 `gap_sm`。
连接标题、搜索区和两种资源列表共用 `window_bg_color`。
顶层连接行以 `gap_xs` 行外缩和 `gap_sm` 起始内距对应搜索框的外距与内距，双方共用
`icon_box` 图标列和 `gap_sm` 图文间距。顶层无箭头槽，子层仍按 `navigation_indent` 递进。
缩进、行内缩、圆角、箭头与状态圆点分别取 `navigation_indent`、
`gap_xs`、`radius_sm`、`tree_arrow_box`、
`navigation_arrow_icon`、`status_dot_diameter`。箭头命中尺寸遵循 `min_target`。

信息面板的对象名称使用 `font_inspector_identity` 与 `font_weight_title`，在各档均高于
面板标题的字号层级。分组标题使用 `font_title` 与 `font_weight_title`，字段名称、类型与
分组数量使用 `font_ui` 与 `font_weight_ui`。分组与字段行复用 `min_target`，尾部箭头共用
`icon_box` 和 `gap_sm`，沿用冻结的符号图标原件。

Objects 工具栏使用 `table_top_height`、`table_top_button`、`icon_box`、
`query_toolbar_item_gap` 和 `query_toolbar_icon_text_gap`，按钮与下拉复用
`table_tool_button_radius` 和 `table_tool_panel_radius`。
列显隐和检索在工具栏右端垂直居中。检索以 `objects_filter_width` 为首选宽度及上限，
空间不足时收至 `objects_filter_min_width`。底部单行状态使用 `gap_sm`，
分页按钮共用 `query_result_toolbar_button_height` 和 `query_result_button_padding`。

三档之外不许新增档位；要新增必须先满足上表并回填 `metrics.toml`。

## 4. 字号（C 轴）的处理

- 界面上跟随系统字号缩放，不自建「应用内字号」设置——两个来源会让「到底是谁在放大」无法解释。
- 系统字号放大后，行高必须跟着走，否则 24px 行里塞 16px 字会把 CJK 底横裁掉（项目踩过：
  `layout.rs` 的 `FONT_DATA_CELL` 注释）。具体做法：行高 = `max(档位行高, 系统字号 × 1.9)` 向上取整到 4 的倍数。
- 数据网格另有一条独立的公制要求：数字列统一 `font-variant-numeric: tabular-nums`，等宽字体取自
  系统偏好（Linux 用 `adw::StyleManager::monospace_font_name()`），不写死字体族。

## 5. 初始窗口尺寸

### 5.1 轴是「逻辑工作区」，不是分辨率

4K@200% 的逻辑工作区取自平台适配层。GTK 以 `GdkMonitor::geometry()` 减去平台顶栏估算。

### 5.2 基准推荐尺寸（100% 档）

按逻辑工作区宽 W 分四档取 `(宽度, 高度)`：

    W < 1200        → (W - 32, H - 48)                     # 塞满（与上限钳制同一口径）
    1200 ≤ W < 1700 → (W - 56, min(0.84·H, 860))
    1700 ≤ W < 2200 → (min(W - 120, 1400), min(0.80·H, 900))
    W ≥ 2200        → (min(W - 160, 1680), min(0.78·H, 1000))

再按下限收敛：`w ≥ min(840, W - 32)`、`h ≥ min(600, H - 48)`。

> **2026-11-11 修正**：`W < 1200` 原来写 `(W-24, H-24)`（「塞满」只留 12 的边距），与 §5.3 的
> 上限钳制 `(W-32, H-48)`、§9 #2 的验收「`w ≤ W-32` 且 `h ≤ H-48`」冲突：同一个工作区算出两个
> 结果（`W=1199` 时 1175×976 与 1167×952）。统一按钳制口径取 `(W-32, H-48)`；代码
> （`window_size::recommended`）与单测（`window_size::tests::recommendation_switches_at_the_four_boundaries`）
> 已是这个值。

| 逻辑工作区 | 100% 档推荐 |
|---|---|
| 1366×736 | 1310×618 |
| 1280×698 | 1224×600 |
| 1536×838 | 1480×704 |
| 1920×1048 | 1400×838 |
| 2048×1120 | 1400×896 |
| 2560×1408 | 1680×1000 |

实际工作区宽度由当前可见侧栏及其把手决定。数据网格可见列数和行数随原生控件分配变化。

### 5.3 其它档位 = 基准 × scale，再钳到工作区

    recommended(T) = clamp(base_recommendation(W, H) × T, 下限, (W-32, H-48))

例如 1920×1048 工作区中，三档建议窗口分别为 1400×838、1750×1000、1888×1000。
档位可用性按 §2.2 计算。

### 5.4 最小窗口按工作区收敛（P0，现在就是坏的）

`min_window = (min(该档最小宽, W-32), min(该档最小高, H-48))`。

三档基准由 metrics 显式分配为 840×600、1050×750、1260×900。工作区不足时先按现有余量收敛，
原生内容最低尺寸仍由 GTK 和窗口管理器执行。

查询工作区验收（D10.8 / A10.5）有两组。第一组在三档各自的主窗口最小尺寸下验证导航、
Inspector、侧栏折叠与恢复、查询工具栏、各区独立滚动和键盘焦点流转。第二组在每一档将实际
SQL 工作区放入可用尺寸为 840×600 逻辑像素的受限容器，验证查询、分屏及专注操作可达。
两组均以操作和无障碍状态验收，主窗口及档位仍按本节与 §2.2 的规则计算。

SQL 编辑器正文沿用 `font_data_cell` 的三档字号与 `font_weight_ui`。文字大小由密度直接选择，
系统等宽字体由 GTK 提供。局部状态栏整行分配按 `query_editor_status_height` 取值，文字用
`font_status`，水平留白用 `gap_sm` 和 `gap_md`。两侧内容垂直居中，More 按钮的纵向尺寸
受整行约束。最小高度目标 `query_editor_min_height` 包含该状态栏。

SQL 补全沿用 GtkSourceView 光标旁的原生候选弹层。表面采用主题浮层背景、细描边与共享圆角 `radius_sm`，
选中行采用网格选中态的前景和背景。对象类型图标、左对齐名称、次要说明各占一列；已限定库或
对象时，说明只保留辨识当前候选所需的信息。名称与说明之间使用 `gap_md`（三档 8 / 10 / 12）。
行最小高度来自 `query_completion_row_height`（24 / 30 / 36）。两列最大自然宽度分别按
`query_completion_name_chars`、`query_completion_detail_chars` 个当前字体字符宽计算；
较长文本以单行省略显示，候选保留完整名称供确认写入及辅助技术读取。

### 5.5 参考窗口不变

`workspace-model.md` §1 的「参考窗口 1200×800」继续作为原型、截图基线与布局算术的基准，
**不改**。改的只是「默认窗口」——它现在由 §5.2 的规则决定。

### 5.6 结构管理模态窗口

结构计划采用可调整的原生桌面模态窗口，三档首选 760×520、950×650、1140×780
逻辑像素。重命名和结算分别使用 `schema_dialog_small_*` 和 `schema_dialog_settlement_*`。
窗口请求按父窗口及当前显示器逻辑工作区收敛，边缘留白取 `schema_dialog_parent_margin`。
计划标题上方使用 `gap_xs`。标题、目标摘要和风险说明之间使用 `schema_dialog_item_gap`。
目标、驱动和步数优先同行，过长时自然换行。标题与底部操作保持可达。
正文缩小时独立滚动，步骤详情可折叠。SQL 区优先使用剩余高度，
其首选最小区和局部状态行分别取 `schema_dialog_sql_min_height` 和 `schema_dialog_sql_status_height`。
对应交互见 [结构变更计划](components/table_design.toml)。

## 6. 显示器识别与重算

### 6.1 GTK 取值方式

| 需要的东西 | Linux（GTK4） |
|---|---|
| 窗口所在显示器 | `display.monitor_at_surface(&surface)` |
| 工作区 | **`GdkMonitor` 没有 `workarea()`**（gdk4 0.11.5 全量方法已核）：用 `geometry()` 减平台顶栏估算 |
| 栅格化比例 | `GdkMonitor::scale_factor()`（整数）/ `scale()`（f64，GNOME 分数缩放） |
| DPI / 缩放变化 | surface 的 `notify::scale-factor` |
| 分辨率 / 热插拔 | `GdkMonitor::connect_invalidate` + `connect_geometry_notify` |

### 6.2 一个入口：`relayout(work_area, scale, tier)`

换显示器、改分辨率、系统缩放变化、切档位，**全部**走同一个函数：重算窗口尺寸、重载样式、
重设面板钳制区间。给它们各写一套逻辑，早晚会出现「拖到另一块屏后窗口没变、CSS 变了」。

### 6.3 顺序

启动时先在默认尺寸下 `present()`，拿到 surface 之后才做第一次 `relayout`——
surface 未就绪时读不到显示器。第一次 `relayout` 会改窗口尺寸，允许有一帧的跳动；不要为了
消掉这一帧去猜显示器（猜错后跳得更狠）。

## 7. 持久化

窗口级偏好写入 GTK 的 `$XDG_CONFIG_HOME/sqarvo/Sqarvo/window.json`。

```json
{
  "version": 2,
  "tier": "compact",
  "theme": "system",
  "last_inspector_width": 280,
  "last_sidebar_width": 260,
  "sidebar_shown": true,
  "inspector_shown": true,
  "window_width": 1400,
  "window_height": 838,
  "window_x": 260,
  "window_y": 120,
  "maximized": false
}
```

规则：

1. 宽度类字段一律存 **`compact` 档的归一化值**（实际值 ÷ 档位 scale，四舍五入）。读的时候乘以当前档位。
   不归一化就会在切档时来回钳制（§2.3 最后一条）。
2. `version` 从 1 升到 2：v1 只有 `version` / `last_inspector_width` / 旧版 `inspector_width`。
   读 v1 时按原逻辑迁移，写回时升到 v2。
   两个显示偏好字段可缺，旧文件按主动显示读取。运行时自动折叠、临时优先与专注状态不写入。
   重置布局只更新侧栏首选宽度与显示偏好。
3. 恢复几何前**必须校验**：保存的矩形要落在某块当前显示器的几何内（允许 ±32 的容差），
   否则丢弃几何、回退到 §5.2 的推荐尺寸（显示器被拔掉是最常见的场景）。
   **位置（`window_x` / `window_y`）按平台能力实现**：能力清单见下表，平台没有「设置 toplevel
   位置」的能力时，字段照常写入与校验，但恢复时**只恢复尺寸与最大化**，位置交给窗口管理器；
   不要为了「凑齐 schema」去用 shell 外部命令（`xdotool` 之类）挪窗口。

   | 平台 | 读位置 | 设位置 | 恢复策略 |
   |---|---|---|---|
   | Linux（GTK4） | **无 API** | **无 API**（Wayland 明确不允许；X11 后端同样未暴露 `gtk_window_move` 的替代） | 尺寸 + 最大化；位置不恢复 |
4. 写入用「临时文件 + rename」，进程崩溃不留半个 JSON；读失败一律回退默认值，不报错弹窗。
5. 文件里不含任何凭据（这条与连接配置分离的原则见 `window_state.rs` 模块注释）。
6. `theme`（`system` / `light` / `dark`）记主题偏好；**可缺**，缺失或无效时默认深色。
   它是加法字段，不升 `version`：读侧按「缺 = 默认」处理，写回时原样保留。启动优先级是
   `--theme`（QA）→ `window.json` 中有效的 `theme` → 深色，且在装样式表之前定下来（否则先浅色再闪
   成深色）。入口与行为见组件 `shell.theme`。

## 8. 平台适配

平台引用见 [工作区模型 §8](workspace-model.md#8-平台映射)；重新接入条件见
[ADR 0043](../decisions/0043-frontend-platform-scope.md)。

## 9. 验收

| # | 检查 | 方式 |
|---|---|---|
| 1 | 三档 `metrics.toml` 解析成功且不变量全成立 | Linux 单测（Rust 解析） |
| 2 | 每档窗口不超出工作区 | `--qa-report-monitor` 打印工作区、档位、最终窗口；断言 `w ≤ W-32 且 h ≤ H-48` |
| 3 | 小逻辑工作区内窗口与关键命令仍可达 | 用各档当前的 `min_window_width` / `min_window_height` 核对窗口状态与关键命令 |
| 4 | 档位切换后表格仍 ≥ 3 列 | `--qa-layout-audit` 在 1.0 / 1.25 / 1.5 各跑一次，记录「需求 ≤ 分配」与列数 |
| 5 | 最小窗口 = `min(该档最小宽, W-32)` | X11 实测窗口尺寸；Wayland 只验证 `set_size_request` 已下发 |
| 6 | 面板宽度跨档来回切换不漂移 | 在 1.5× 设 630 → 切回 1.0× → 再切 1.5×，宽度仍是 630 |
| 7 | 几何恢复的越界回退 | 手改 `window.json` 的 `window_x = 99999`，启动后窗口落在主显示器内 |
| 8 | 暗色 / 高对比下三档都无对比度回归 | 三档的浅色、暗色和高对比样式由人工确认 |

`--qa-layout-audit` 的断言比的是「控件需求 ≤ 分配」，两者都随档位放大，因此**断言本身在每档
都成立**；但契约里贴的具体数字（如「需求 409 ≤ 分配 417」「17 项 0 超限」）是 100% 档的实测值，
换档要重取并写明档位。

MCP 管理页使用 `meta.mcp_dialog_width` 作为原生对话框的首选逻辑宽度。对话框随父窗口调适，内容可滚动。

## 10. 已知边界

| 边界 | 现状 | 处置 |
|---|---|---|
| Wayland 下的最小尺寸 | 合成器如何应用现行三档的最小尺寸仍需在隔离 Wayland 会话复核 | [行为契约 §9](ui-behavior-contract.md#9-已知偏差与存疑) |
| 小工作区的密度档菜单 | 按当前 `min_window_width` / `min_window_height` 禁用不可用档位。真实多显示器跨屏仍待补测 | §2.2 / §5.3 |
| GNOME 分数缩放 | `GdkMonitor::scale()` 是 f64（1.25 等）；`geometry()` 给整数逻辑像素 | 允许 ±1px 误差，验收按「不超工作区」判定，不按精确像素 |
| 窗口位置恢复（Linux） | GTK4 没有读写 toplevel 位置的 API（Wayland 不允许、X11 后端未暴露），`window.json` 里的 `window_x/y` 只写不读 | 按平台能力实现：字段与校验保留，恢复只做尺寸与最大化（§7 规则 3 的能力表） |
| 系统字号放大 | 本机 `text-scaling-factor = 1.0`，未实测 1.5 下的行高自适应 | §4 的公式先落地，实测后回填 |
| 高对比（Linux） | 已接入（#161）：`AdwStyleManager::is_high_contrast()` 决定分隔线 / 外框 / 浮层描边 / 状态栏前景的强度，并接 `connect_high_contrast_notify` 重载样式表。本机已装 `gnome-accessibility-themes`（`/usr/share/themes/HighContrast` 存在），但 GNOME 42+ 的「高对比」开关只翻转 `a11y.interface high-contrast`，不会把 `gtk-theme` 从 Yaru 切成 HighContrast——**完整 HC 主题观感**需 `GTK_THEME=HighContrast` 或系统里改 `gtk-theme`，未复核 | `theme.rs` 的 `Palette::high` |

## 变更记录

| 日期 | 变更 |
|---|---|
| 2026-11-10 | 首次成文：三轴拆分、三档密度、按逻辑工作区分档的窗口尺寸、最小窗口收敛、`metrics.toml` 成为数字唯一真值 |
| 2026-11-11 | 修正 §5.2 `W<1200` 档：由 `(W-24, H-24)` 改为与 §5.3 上限钳制 / §9 #2 验收一致的 `(W-32, H-48)`（两者在窄屏上差 8 / 24px，同一工作区会算出两个结果） |
| 2026-11-11 | 修正 §5.3 表：1536×838 的 125% 档由「不可用」改为可用（1504×790 · 12 行）——守卫按该档自己的 `min_window` 1200×800 判定，838 ≥ 800 |
| 2026-11-11 | §10 更新高对比现状（#161 已接入，`0 命中` 那条已过期） |
| 2026-11-12 | §7 规则 3 补「位置按平台能力实现」的能力表与处置：Linux GTK4 无位置 API，字段与校验保留、恢复只做尺寸与最大化（不引入外部命令挪窗口） |
