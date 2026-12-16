# tabs.query.editor 独立宿主

宿主链接本工作树的适配器与 SqlDocument，使用 Windows 工程锁定的 AvalonEdit 版本。
不启动产品窗口、伴生进程或数据库。从仓库根目录用 Windows 工程指定的 x64 SDK 运行，
离线环境预先设置独立的 APPDATA、LOCALAPPDATA、DOTNET_CLI_HOME 和包缓存。

```powershell
$project = 'tests/ui/windows/editor'
dotnet restore $project --configfile $offlineConfig
dotnet build $project -c Release --no-restore
dotnet "$project/bin/Release/net10.0-windows/EditorHost.dll" --check
```

`--check` 只使用未显示的控件、合成文本、合成组合事件和本地自动化对等对象。
它不操作系统剪贴板或桌面。按页创建 SqlEditor，传入本地化可访问名称，挂载 View。
宿主在执行或补全前检查 CanExecuteQuery / CanComplete，监听 InputStateChanged 收起补全，
用 PasteRejected 展示粘贴失败原因。遇到 PreviewRequired 保留原页，在独立只读页按段
显示 SqlDocument.Segments。只有用户明确接受后才用 acceptLongLines 加载完整原文。
关闭页面时 Dispose。

## 隔离桌面与已知限制

仅在 [Windows UIA 说明](../README.md) 要求的专用账户、已授权的独立交互桌面，
使用 Windows PowerShell 5.1 STA、英文键盘布局。脚本会向已核对进程和焦点的宿主发送按键，
正常关闭窗口。省略隔离开关返回 BLOCKED（3）。报告在临时目录的 sqarvo-editor-*/report.json。

```powershell
$exe = (Resolve-Path "$project/bin/Release/net10.0-windows/EditorHost.exe").Path
& "$project/editor.ps1" -Exe $exe -IsolatedDesktop
```

同等隔离条件下，可用 `EditorHost.exe --isolated-ui` 手验。标题计数只记录获准的执行手势，
不执行 SQL。F6 切页，分别用微软拼音输入“中文测试”，检查候选跟随、单次提交、Esc 取消、
撤销重做。组合期间方向键、空格、Enter、Ctrl+Enter 和 F5 不增加计数。结束组合后
Ctrl+Enter 和 F5 各加一。用合成内容核对选择复制、混合换行粘贴、最小化恢复、跨屏 DPI
和 Narrator。真实输入法、剪贴板和辅助技术需要实机复核，生产补全、查找和模态层叠待接线后验证。
