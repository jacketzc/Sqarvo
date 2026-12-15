# Windows 原生前端重写

平台状态见 [platforms.toml](../platforms.toml)，工程边界见
[ADR 0057](../../docs/decisions/0057-windows-native-rewrite.md)。
当前常规配置启动独立 SQL 编辑器。网格验收配置只显示合成数据，两个入口均不打开数据库。

## 本机构建

使用 Windows 11 x64、VS 2022 C++ Build Tools、Windows SDK 和 Windows PowerShell 5.1。
版本见 [Dependencies.props](Dependencies.props)。准备本地 NuGet 源，以及
[构建脚本](tools/build-editor-libs.ps1)列出的 Scintilla 和 Lexilla 发布归档。
在仓库根目录的 x64 Native Tools 环境中运行下列命令。

```powershell
$tools = Join-Path $PWD 'frontend/windows/tools'
$work = Join-Path $PWD ('build/editor-' + [guid]::NewGuid().ToString('N'))
& "$tools/build-editor-libs.ps1" -ArchiveDirectory $archives -IntermediateDirectory $work
$editor = Join-Path $work 'out'
& "$tools/build-app.ps1" -Configuration Release -PackageSource $feed -EditorRoot $editor
```

将 `$archives` 和 `$feed` 分别设为归档目录和离线 NuGet 源。
每次构建使用独立的中间目录和包缓存。将输出的 `Build evidence` 目录保存为
`$build`，在已获授权的交互式测试会话中运行
`tests/ui/windows/run-editor.ps1 -AppPath "$build/x64/Release/Sqarvo.exe"`。
Debug 配置相应替换构建参数和路径。网格构建及语义用例见
[网格验收](../../tests/ui/windows/README-grid.md)。

## 基础控件验收包

在干净的专用工作树中，独立保存经核对的编辑器依赖清单。清单为 UTF-8 JSON，
键为相对于 `$editor` 的正斜杠路径，值为对应文件的 SHA-256，覆盖所有文件。
清单须放在编辑器输出目录和工作树之外。

```powershell
& "$tools/build-app.ps1" -Configuration Release -PackageSource $feed -EditorRoot $editor -ControlsAcceptance -EditorManifest $manifest
& "$tools/package-controls.tests.ps1" -BuildDir $build -EditorRoot $editor -EditorManifest $manifest -OutputDirectory $out
```

打包前把 `$build` 更新为此次验收构建输出，`$out` 指向已有的独立本地目录。
确认 `msbuild-exit-code.txt` 和 `exit-code.txt` 均为零，核对 ZIP 旁的摘要及包内
`manifest.json`。包内只有独立编辑器和运行所需的文件、许可证及清单。
产品级发行仍需完整依赖许可核查、干净系统实测和维护者批准。
