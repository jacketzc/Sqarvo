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
用 ClipboardFailed 展示复制或剪切失败原因，用 PasteRejected 展示粘贴失败或原生编辑触发的长行预警。
遇到 PreviewRequired 保留原页，在独立只读页按段
显示 SqlDocument.Segments。文件载入经用户明确接受后才用 acceptLongLines 加载完整原文。
粘贴、键入、IME 提交、缩进或删除换行触发预警时，保留本次 PendingPaste，
按其 Segments 读取合并后的原文，取消时调用 CancelPaste。
仅在用户明确接受长行停顿后调用 AcceptPaste 并传回同一预览，避免重新读取剪贴板。
过期的版本、选区或已取消的预览不能提交。普通多行粘贴跨过轻量阈值时应向用户说明
DocumentMode 变化和补全限制。原生编辑和撤销重做按改动片段更新字节数与长行计数。
两个 UIA ValuePattern 提供原文读取，拒绝同步整文写入。可编辑页仍支持键盘输入。
复制和剪切使用所选原文以及下述剪贴板预算，剪切仅在写入成功且目标未变化时才允许删除。
无窗口用例注入内存写入函数，覆盖写失败和重入，真实剪贴板往返仍需在隔离桌面复验。
关闭页面时 Dispose。

## 粘贴资源预算

按 W1.5 验收的 5 MiB ASCII 压力样本，每次最多接受 10 MiB 的 UTF-16 剪贴板正文
（5,242,880 个码元，终止符另计）。按块查找终止符，超过预算整次拒绝并返回
PasteTooLarge，保留原文、选区和历史。该上限单独约束一次粘贴的输入，已有文档通过
不可变快照分段参与预检，不限制在 1 MiB 内。长行仍由 SqlDocument 判定。
`--check` 用合成内存块验证终止符边界；`paste-api` 输出同长度的多行粘贴、全文比对和
撤销合计耗时及进程托管分配增量，包含测试用字符串，不代表峰值内存或桌面输入延迟。

## 隔离桌面与已知限制

仅在 [Windows UIA 说明](../README.md) 要求的专用账户、已授权的独立交互桌面，
使用 Windows PowerShell 5.1 STA、英文键盘布局。脚本会向已核对进程和焦点的宿主发送按键，
正常关闭窗口。省略隔离开关返回 BLOCKED（3）。报告在临时目录的 sqarvo-editor-*/report.json。
失败时先看焦点所属进程、输入区角色与标识匹配结果、编辑器祖先和宿主激活状态。
原文按 UTF-16 序列比较，仅输出首个差异索引、码元数和 CRLF、独立 CR、独立 LF 数量。

```powershell
$exe = (Resolve-Path "$project/bin/Release/net10.0-windows/EditorHost.exe").Path
& "$project/editor.ps1" -Exe $exe -IsolatedDesktop
```

同等隔离条件下，可用 `EditorHost.exe --manual` 手验，无自动化时限。标题计数只记录获准的执行手势，
不执行 SQL。F6 切页，分别用微软拼音输入“中文测试”，检查候选跟随、单次提交、Esc 取消、
撤销重做。组合期间方向键、空格、Enter、Ctrl+Enter 和 F5 不增加计数。结束组合后
Ctrl+Enter 和 F5 各加一。用合成内容核对选择复制、混合换行粘贴、最小化恢复、跨屏 DPI
和 Narrator。真实输入法、剪贴板和辅助技术需要实机复核，生产补全、查找和模态层叠待接线后验证。
