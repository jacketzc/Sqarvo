# Windows UI Automation

在已授权的交互测试桌面以 Windows PowerShell 5.1 STA 执行
`./window.ps1 -Exe <绝对路径> -IsolatedDesktop`。默认使用专用 Windows 测试账户。
参数表示已确认测试窗口和数据隔离。未声明隔离、没有交互桌面或检测到已有实例时退出 3。
每次运行的报告写在临时目录中的独立结果目录。仅覆盖主窗口语义和正常关闭，外观由维护者确认。

窗口启动同目录正式服务。显式指定全部三项显示参数跳过读取和写回 window.json。
加 `-Workspace` 检查布局、语言与主题切换、服务和关窗回收。在专用的无服务构建
目录追加 `-MissingService` 验证失败及重试入口。两种模式启动前均检查 Known Folders。
附加 `-Drafts` 验证两个未绑定查询页、语言切换、关闭顺序及固定 Objects 页。
工作区用例还执行原生最大化和还原。Release 构建后可在相同隔离桌面运行
`display/geometry.ps1 -IsolatedDesktop`，临时宿主不带服务程序，通过独立临时
`window.json` 连续创建两个真实主窗口，验证正常关闭、重启恢复最大化及还原状态写回。
可单独追加 `-ServiceExit` 做故障注入，仅限专用测试窗口。保留进程句柄并验证唯一子进程、
父进程、可执行文件和启动时间后，终止该测试服务，确认不会自动重启，手工命令恢复后草稿仍在。
与 `-Connection` 合用会在重启后通过新服务验证 SQLite 测试连接。
工作区模式还会切换当前屏幕可用的密度档，受工作区限制的档单列 BLOCKED。
附加 `-Connection` 用 Python 在本轮临时目录创建 SQLite 合成表和视图，检查 SQL Server
所需 ODBC 18 提示及 SQLite 空路径校验，再测试 SQLite 连接并取消，不保存档案。
只可在未配置连接的授权测试账户执行。
使用解决方案 x64 输出运行 `display/check.ps1`，验证无桌面的显示资源切换和矢量图标独立实例。
加 `-Tree` 检查连接重名与截断提示、树行命中、展开和无障碍名称，
以及多会话本地搜索、清词、重连和迟到回复。
在同一 Release x64 输出上运行以下无窗口用例，无需指定交互桌面。

- `window.ps1 -Exe <Sqarvo.exe 的绝对路径> -HeadlessConnection` 使用合成档案检查字段、
  凭据提示、窄窗按钮可达性、默认操作和组合输入事件，不启动应用或提交连接。
- `browser/browser.ps1 -Headless` 检查种类、选择、折叠、清空、搜索期间刷新及迟到响应，
  并验证 Objects 整行多选、键鼠模式切换、右键、双击、Enter 和行回收。

运行 `inspection/check.ps1 -AnalysisDll <正式 ABI>`，会在 STA 中加载主窗口菜单、对象浏览与
检查器，使用内存合成元数据验证反复切换主题、按下分类、快速往返和拒绝迟到响应。
同时验证主菜单与快捷命令、布局切换、筛选后的密度切换、标签列表、草稿选区和撤销。
目标用例覆盖同范围、跨库、仅连接、同名档案、未知 Schema、确认期间变更以及会话失效。
SQLite 合成场景按 `main.t_first → temp → temp 的表分组 → main → temp` 切换，
同时验证树选择、Objects 路径、库身份与已加载分组计数、新查询档案和独立目标。
表结构用例验证当前对象注释的刷新与清除、复合主键顺序、索引和触发器共用分页、
局部失败重试、能力变化和隐藏后的迟到回调。样本由内存 RPC 提供。
真实窗口中持续切换的布局、焦点提示和配色由维护者手验。
只读 DDL 验证首次加载、选择、刷新与切换对象。合成输入不使用系统剪贴板。
不显示窗口、不启动服务。真实窗口的主题菜单另由 `window.ps1 -Workspace` 验证。
仅复验主题菜单、字段列表和 Tables/Views 快速切换时，运行 `inspection/check.ps1 -SwitchesOnly`。
该子集使用合成元数据，只需 Release x64 Desktop 构建。DDL 格式化及 ABI 验证仍需完整用例。

在同样的隔离条件下运行 `browser/run.ps1 -Backend <正式服务> -AnalysisDll <正式 ABI> -IsolatedDesktop -Scenario Browse`。
该独立宿主以临时 SQLite 文件直接调用生产 RPC，验证对象树、表与视图切换、过滤及刷新。
将场景改为 `Paging` 验证由 101 张合成表组成的两页列表。两者均不保存连接，不进入产品包。
表和普通视图的数据页尚未开放时，默认打开命令隐藏。此时仅运行 `Browse` 与 `Paging`，
不把选中对象算作打开数据。独立 Inspector 用例验证只读展示和快照，不触碰剪贴板。
在维护者明确允许的本机测试中也只启动本轮合成测试窗口，人工操作优先。
进程环境变量无法重定向 Windows Known Folders。接入真实工作区前须重新检查
启动路径、配置边界与回收断言。独立控件宿主只接收合成数据，不连接数据库。

运行 `./build-controls.ps1 -OutputDirectory <新目录>` 构建自包含的内部验收包，
可选 `-NuGetConfig` 指定离线源。此命令仅运行无交互检查，手验步骤见
[manual.md](manual.md)。独立宿主永远不进入产品目录。
