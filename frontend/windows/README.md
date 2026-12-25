# Sqarvo Windows 开发与验证

Windows 处于 Rewriting。主窗口异步启动同目录正式服务，校验协议与版本，
关窗等待所属实例回收。历史实现和实验不参与构建。架构见
[ADR 0059](../../docs/decisions/0059-windows-wpf.md)。

## Windows UI 开发与复审约定

已有页面、新功能、移植和修正均按以下约定执行。维护者明确决定的 Windows 差异优先。
旧稿、现状和试验不能作为例外依据。委派实现与复审时一并传递本节。

1. 实现前查 `frontend/linux/src` 同功能及相近控件的布局、事件、显隐、状态与异常分支，
   追溯图标原件、主题和尺寸，对照 `docs/ui-specification`、`docs/assets/screenshots`。
   记录提交、路径和关键符号。截图无法证明键盘、焦点、窄窗或异步行为，工具受限也不能推断缺少实现。
2. 对应实现沿用同源资源、信息层级、文案语义和交互状态。WPF 适配须保持可观察结果，
   保留原生窗口、输入法、键盘、无障碍与高对比度。无法等效时先说明差异，禁止擅换样式、布局或提示。
3. 查遍同类仍无先例时，仅可为单控件做独立可撤销的最小补足，不影响邻项、共享资源、交互或数据语义。
   记录查找位置、缺口和理由，限该处使用。
4. 未确认的跨页或全局布局、顺序与显隐、主题密度、成套图标、依赖、导航焦点、快捷键、
   查询绑定、确认与写入等重大差异或影响不清时，暂停该项。说明 Linux 做法、限制、方案影响、
   建议和待决点，取得明确同意再做。沉默或笼统继续不算同意，独立工作照常进行。
5. 点击、悬停、选择、移焦、键盘导航、搜索、空态、加载和迟到反馈只更新既有区域，
   保留确认与无障碍反馈。不得增删横幅、留空行、改变边框占位、强制重置滚动或引起重排、遮挡。
   主动展开折叠、切换面板、拖动分隔条、改变窗口或密度时仅在预期范围内调整。
6. 交付报告逐项列明 Linux 来源、Windows 落点、差异依据及验证或待验项。
   复审独立核对源码、资源与状态路径。偏离可复用实现、普通操作引起跳动、缺依据或重大差异未获同意均不通过。
   自动化只验证功能，视觉由维护者人工验收。

## 当前工作区

工具栏、文件菜单或 Ctrl+N 新建连接。测试连接不会保存档案。新建时选择“保存并连接”。
已保存的连接可双击或按 Enter 打开，右键可断开、重连，断开后可编辑或删除。
编辑后保存不会自动重连。连接和凭据由正式服务管理。
验证保存和删除时仅使用独立测试账户及合成文件。

连接标题下的搜索框只匹配本地档案名、别名与各连接已加载的资源。输入和清空不会连接数据库或加载更多对象。
固定 Objects 页独立筛选当前范围，支持刷新和翻页。工具栏切换对象种类时保留树选择。
选中对象后可在检查器查看信息及 DDL，检查器标题旁的更多菜单可刷新当前页。
表信息页按服务端报告的主键位置显示列名。索引和触发器共用分页，全部读取且未截断时才显示总数。
Ctrl+T 或标签栏新建按钮打开独立查询草稿，页内选择目标。可从标签列表切回已有草稿。
Ctrl+W 关闭当前草稿，未保存 SQL 需确认。
当前工作区未接入执行、结果网格、表和视图数据页。不会自动重放 SQL。

## 工具与构建

Windows 11 x64、MSVC x64 构建工具与 Windows SDK、Rust stable MSVC、
Python 3.11+、本目录 global.json 指定的 .NET SDK。Python 用于构建期资源生成，
运行时不加载 Python。使用仓库根的 VERSION，程序集信息版本保留全部分段。

正常启动恢复 `%LOCALAPPDATA%\Sqarvo\window.json` 的 v2 显示与侧栏偏好。
正常退出只在原文件没有变化时保存，保留未知字段。保存正常窗口的虚拟桌面坐标、逻辑宽高
及最大化状态。恢复时校验目标工作区，记忆位置越界时使用推荐布局。
服务意外退出时保留草稿，点重新连接只重启服务并刷新档案列表，仍需显式连接数据库。
显式启动参数不回写。可指定
`--theme=dark|light|system`、`--lang=zh|en|system` 和
`--qa-tier=compact|comfortable|large`。三项均有效时跳过配置读取。
系统语言为中文时使用中文，其余使用英语。WPF 10 对 Fluent 主题的代码设置入口
标记了 WPF0001，局限于显示服务。无效或缺失的主题默认深色。

从本目录执行。空缓存首次还原需要可信的 NuGet 源。离线源可追加
`--configfile <NuGet.Config>`。使用非默认 SDK 时，将其目录放到当前进程 PATH
首位并设置 DOTNET_ROOT。勿使用旧工作树的产物。

```powershell
dotnet restore Sqarvo.slnx --locked-mode
python -B -m unittest discover -s tools -v
dotnet build Sqarvo.slnx --no-restore --no-incremental -p:Platform=x64 -c Debug
dotnet build Sqarvo.slnx --no-restore --no-incremental -p:Platform=x64 -c Release
dotnet tests/Sqarvo.CoreTests/bin/Release/net10.0/Sqarvo.CoreTests.dll
cargo build --manifest-path native/Cargo.toml --locked --release
cargo build --manifest-path ../../backend/Cargo.toml --locked --release -p sqarvo-backend-service -p sqarvo-mcp --features odbc18
```

## 进程与契约测试

下例假设使用默认 Cargo 目标目录。指定 CARGO_TARGET_DIR 时使用实际构建目录。
无参数运行离线契约和状态检查。用 `--metadata` 单独检查主键顺序、表子项分页、身份与取消。`--abi` 调用真实 DLL，见
[ABI v1](native/README.md)。`--sqlite` 会启动正式进程，包含主动终止专用测试父进程、
验证 Job 回收、占用旧端口及正常重启。该用例只能使用无既有档案的测试环境。
默认使用独立账户。启动前核对系统 Known Folders，发现既有档案、历史来源或临时档案时
停止。只使用临时新建的 SQLite 文件，测试不保存连接，不传真实凭据。
服务在正式配置路径创建的锁和本机 IPC 空锁可复用。不得手动删除共享锁。

```powershell
$suite = 'tests/Sqarvo.IntegrationTests/bin/Release/net10.0-windows'
Copy-Item native/target/release/sqarvo_windows_sql_analysis.dll $suite
Copy-Item ../../backend/target/release/sqarvo-backend.exe $suite
dotnet "$suite/Sqarvo.IntegrationTests.dll" --abi
dotnet "$suite/Sqarvo.IntegrationTests.dll" --sqlite-scopes
```

`--sqlite-scopes` 包含 `--sqlite` 的全部测试，另需同目录正式 SQL 分析 DLL。
用合成文档经真实服务核对智能范围、选区、当前语句、全文和多个结果集。
准备阶段拒绝空白选区、过期文档或会话、取消和无法确认的当前语句。
这条测试只覆盖执行准备与 RPC，工作区的执行命令仍待控件专项通过。

控件交互需要实际的 Windows 交互桌面，见 [UIA 说明](../../tests/ui/windows/README.md)。
CI 只覆盖非交互检查，不能证明设备兼容、视觉效果或系统部署。

## 内部验证包

在干净、已提交的工作树执行 `../../packaging/windows/build-portable.ps1 -OutputDirectory <新目录>`。
可选 `-NuGetConfig` 指向离线源。脚本不会启动服务或访问数据库。
保留源码提交、逐文件摘要和 ZIP 哈希。便携输出仅用于本机工程验证。
外部分发前仍需逐项核对 NuGet 与 Rust 传递许可、AvalonEdit 声明、VC 运行库、
ODBC 18 外部依赖和干净系统离线启动。
