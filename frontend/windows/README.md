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

## 本地 RPC 与 SQLite 联测

以下命令在 Windows PowerShell 中使用独立临时目录，默认按 vcpkg 清单安装依赖。
已有同一基线的安装目录时可向构建脚本传入 `-InstalledDir`，并将下方
`$installed` 改为该安装目录。使用较短的本机路径，避免 C++ 依赖构建路径超限。

```powershell
$rpc = Join-Path $env:TEMP ('sqRPC-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
& powershell.exe -NoProfile -File frontend/windows/tools/build-rpc.ps1 -BuildDir $rpc -Configuration Release
if ($LASTEXITCODE) { throw 'RPC build or CTest failed' }
$installed = Join-Path $rpc 'vcpkg_installed'
$oldPath = $env:PATH
$oldClient = $env:SQARVO_RPC_SMOKE_EXE
$oldQuery = $env:SQARVO_QUERY_TEST_EXE
try {
    $env:PATH = "$installed\x64-windows\bin;$oldPath"
    $env:SQARVO_RPC_SMOKE_EXE = Join-Path $rpc 'Rpc\Client\Release\sqarvo_rpc_smoke.exe'
    $env:SQARVO_QUERY_TEST_EXE = Join-Path $rpc 'Rpc\Query\Release\sqarvo_query_test.exe'
    cargo test --manifest-path backend/Cargo.toml --locked -p sqarvo-rpc-server --test grpc_sqlite_e2e -- --include-ignored --test-threads=2
    if ($LASTEXITCODE) { throw 'SQLite RPC verification failed' }
} finally {
    $env:PATH = $oldPath
    $env:SQARVO_RPC_SMOKE_EXE = $oldClient
    $env:SQARVO_QUERY_TEST_EXE = $oldQuery
}
```

Rust 用例负责启动独立回环测试服务并分配临时 SQLite 文件。测试实例认证材料
只经匿名管道传给本次构建的客户端。不得将变量指向其他软件、正式端点或用户数据库。
查询用例在服务端确认在途取数后取消，并在断开会话前核对查询登记已清空。
这组测试不启动产品窗口，也不包含实际 Windows 桌面的功能验收。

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
