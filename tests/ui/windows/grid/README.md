# W1.6 数据网格

覆盖 `data_page.grid` 与 `tabs.query.results`（网格子项 `tabs.query.results.grid`）。
仅使用合成数据。宿主链接正式 Grid 源码，沿用正式资源生成器和 Fluent 主题。
自动化进程用内存回调接收 TSV，不读写系统剪贴板。
鼠标位于网格内时，按住 Shift 向下滚动可查看右侧列，向上滚动返回左侧列；松开 Shift 后滚轮纵向滚动。
人工验收用 `GridTests.exe --manual 10000`，在 200 列上用触摸板往返横滚并拖动表头。
选左上四格后按 Ctrl+C，粘贴至空白文本核对两行两列。该入口仅在主动复制时写入
系统剪贴板，不读取剪贴板。可换成 1000 行以验证非连续整行复制。

## 运行

在本目录使用与正式工程一致的 .NET 10 Windows SDK、Python 3.11+ 和离线源。
先将 APPDATA、LOCALAPPDATA、DOTNET_CLI_HOME 设为独立目录。
将 DOTNET_ROOT 指向 SDK 根目录，并设置 PythonExe 环境变量或传入同名 MSBuild 属性。

```powershell
dotnet restore GridTests.csproj --locked-mode -r win-x64 --configfile $config
dotnet build GridTests.csproj -c Release -p:Platform=x64 -r win-x64 --no-restore "-p:PythonExe=$python"
$test = ".\bin\x64\Release\net10.0-windows\win-x64\GridTests.exe"
& $test --core
```


`--core` 不打开窗口。四档分别为 1k×20、100k×30、1M×20、10k×200。
隔离测试桌面上可单独执行 `GridTests.exe --wheel -IsolatedDesktop`，用 200 列合成数据验证原生水平滚轮与 Shift 加纵向滚轮的方向、边界、命中区域及焦点。
每档三轮检查首尾行、分页、回收、草稿与 TSV。另测编码、预算、取消、失败和销毁。
同一入口在内存中装配原生控件，核对 SQL NULL、空串、字面文本与截断前缀的展示和辅助说明，
以及切换密度和语言资源后的选区、输入、取消、草稿和内存复制。无窗口，不模拟设备输入。

`--uia` 默认只报告 BLOCKED 并退出 3。仅在获得授权的独立交互测试桌面、专用测试账户中，按上级 README 的隔离要求运行 `& $test --uia -IsolatedDesktop`。
使用 apphost 可执行文件启动，每档单独进程。报告路径见输出，详细结果在对应目录的 report.json。
外部 UIA 先展开表头语义树，再核对 R1C1 的 TableItem 关联和 Table 列头列表中的 C1。
按表头运行时边界发送指针操作，分别核对拖宽和反拖期间的捕获、宽度变化及松手释放。
Shift 选区核对 Selection 返回的四个逻辑坐标，Ctrl+C 验证内存 TSV。
翻页后首次 Shift 点击行头或单元格应只选中当前目标，随后 Shift 从该点扩展。
先选第 503 行，再用 Ctrl 加选第 501 行，复制按结果顺序输出。200 列超预算和
带空洞的单元格选区均不得写入。编辑测试用合成 ASCII 和中文整段替换编辑内容，
核对提交拒绝、原草稿保留及取消后重新编辑。
失败时查看报告目录下 logs/<行数>.log 的语义记录，包含表头关联、捕获、焦点和选区状态。
宿主检查双轴连续滚动、有限容器与复用、表头随动、选区焦点、草稿和反复创建释放。

## 接入边界

- GridPages 对应一个不可重排的结果快照。行身份为快照内绝对序号，列身份为原始下标。
  异步读取由调用方提供，必须先在来源限制行数和负载，响应取消并管理游标。
  每次只允许一个读取请求。缓存最多三页，每页最多 500 行、200 列和 8 MiB UTF-16 文本。
  数据页翻页由调用方显式触发，滚动不拉取下一页。切换对象或排序重建快照。
- 在 UI 线程创建 ResultGrid，传入自动化 ID、共享文案、表头和 NULL 显示值。
  表头保留调用方提供的名称、类型和标记。当前值模型没有数值类型或行修改状态，
  不从字符串推断类型、草稿或删除状态。空串仅在浏览时显示 `""`，
  SQL NULL 打开编辑器时为空白。未修改、撤销到初始值或取消均保留 NULL，输入后主动清空并确认则暂存空串。
  原生撤销历史有上限。若初始状态已被淘汰，撤销到主动清空处仍保留空串。`--core` 覆盖清空后再独立插入 98、99、100 次的边界。
  复制沿用 GridTsv 原值编码，NULL 为 `\N`，空串为 `""`。字面文本 `NULL` 的提示和辅助说明标明类型名未提供。
  读取完成核对快照身份后调用 ShowPage，失败时保留原页。默认只读。
  草稿仅用于验证显示文本暂存，真实写入资格、类型校验和脏页切换保护由后续业务层负责。
  调用方处理 CopyCompleted 和 DraftRejected，在页面关闭时释放控件及 GridPages。
- 横滚命中路由和分页缓存参考 archive/windows-wpf-r9 的 Experiments/R6/Grid。
  稳定地址与草稿预算参考 archive/windows-cpp-winui3-final 的 Core/Grid/GridModel.hpp。

## 已知限制

UIA 仅验证当前页面的原生 Provider 基础。合成水平滚轮消息不能证明实体触摸板手势有效。
需在获授权的测试桌面人工复验实体触摸板远列往返、边界与非网格区、竖滚互不干扰，
以及拖动中切出、松手、双击自适应和系统复制。控件样式另行人工确认。
