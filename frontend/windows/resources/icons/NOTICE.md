# 图标来源和接入说明

`adwaita/` 为 31 个原样复制的 GNOME Adwaita symbolic SVG。其中 30 个来自 Linux 环境的 `/usr/share/icons/Adwaita/symbolic/`。归属 [GNOME Project](https://www.gnome.org/)，[上游发布目录](https://download.gnome.org/sources/adwaita-icon-theme/)。原发行包的版权和许可信息见同目录 `COPYRIGHT`，随原件保留。本机没有可追溯的精确主题包版本，不能由文件名保证与维护者的 Linux 桌面逐字节相同。树图按状态着色展示所附图标。项目自有 SVG 使用 Sqarvo 仓库的原版本。

搜索图标 `action.search` 来自 Windows W2-UI R5 参考包提供的 Adwaita `symbolic/actions/system-search-symbolic.svg`，随附的 `GNOME-COPYRIGHT.txt` 与本目录 `COPYRIGHT` 逐字节相同。Linux 的导航搜索和 Objects 检索均使用原生 `GtkSearchEntry`，应用未指定图标文件。Windows 在构建时将该原件转换为 WPF 矢量资源，沿用宿主前景色和共享的 `icon_box` 度量。

## 按用途查找

- `map.tsv` 以 Linux main 提交 `65b478fb3566eccc5ca83fc3fea52d5ca0052282` 为核对点。62 项来自 `docs/ui-specification/icons.toml`，另有 11 条实际控件用法。带 context only 的名称仅指场景，不直接新增语义 ID。表中 28 项项目资源直接引用仓库路径，按原有尺寸变体规则解析。其余多项可共用同一枚原件。SHA-256 对应包内字节。
- 先核对同一控件的 Linux 调用点、项目内覆盖、实际图标主题及同名解析结果。若可取得 Linux 基准机实际使用的文件，以该原件为准，更新来源与散列。不可用 Windows 字形或临摹图形兜底。有未解决的来源或明显外观差异，单列待确认。图标缺失不等于 Linux 没有设计。
- 注册表 `tree.group.functions` 写作 `system-run-symbolic`，但 `tree.rs` 的 Functions 和 Procedures 走 `kind_icon`，实际为 `application-x-executable-symbolic`。Triggers 才走 `system-run-symbolic`。这里按调用点记录差异，不改共享注册表或 Linux。DDL 的扩大查看使用 `view-fullscreen-symbolic`，不能据此替换用途不同的所有新窗口命令。表中角色相同但调用点不同时先做逐处核实。
- `action.save`、`sort.ascending`、`mcp.protection` 是 PR 字形映射中本表尚未指认对应原件的三项。用到时查实际 Linux 页面及相近控件，勿将未收录理解为允许自由设计。本包不扩展当前开发范围。
- `Tree.png` 说明选中几何和颜色。标题、色号、双栏对照、字形渲染均为说明用途，不作为新增产品组件或字体规范。

## 构建阶段验证

当前版本在 `frontend/windows` 运行 `python -B -m unittest discover -s tools -v`，核对原件散列和三档资源转换。下文记录最初 30 枚原件的历史验证，R5 搜索图标未参与旧版转换器测试。

以 PR #273 的 `8a19850` 中 `frontend/windows/tools/svg_to_wpf.py` 的 vector 函数直接试读。19 枚可转换，11 枚因普通 g 没有 transform 属性而被拒，其中 3 枚含 fill-opacity。结果逐项见 map.tsv 最后一列。原件不直接放进 Segoe 字形表，不修改 Linux 资源目录来适配 Windows。

在临时副本中试验了以下最小处理，30 枚均能产生矢量节点，核对了 49 条原始 path 的 d 以及 3 处局部透明度。未编译 WPF 或验证实际屏幕渲染。此包没有向仓库应用补丁。

1. 普通 g 未声明变换时，沿用父节点坐标和合并后的绘制属性，递归绘制。显式变换继续按现有白名单处理。
2. 对只有填充、无描边的 path，支持 0 至 1 的有限 fill-opacity，映射到该 Path 的 Opacity。保留路径精度、填充规则、层次及绑定的前景色。不将透明度应用到整个图标。其他不支持的输入明确报错，不能吞掉属性。
3. 在现有 `generate_resources.py` 语义映射里明确区分项目原件与已核实的主题原件。原件使用固定目录、来源与许可记录，离线构建。保留密度槽、资源唯一性、主题前景、图标非共享实例和原有安全校验。无需新的运行时依赖。不要把解压目录或特定机器路径硬编码进产品。
