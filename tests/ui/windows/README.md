# Windows UI Automation

在已授权的交互测试桌面以 Windows PowerShell 5.1 STA 执行
`./window.ps1 -Exe <绝对路径> -IsolatedDesktop`。默认使用专用 Windows 测试账户。
参数表示已确认测试窗口和数据隔离。未声明隔离、没有交互桌面或检测到已有实例时退出 3。
每次运行的报告写在临时目录中的独立结果目录。仅覆盖主窗口语义和正常关闭，外观由维护者确认。

本阶段窗口不启动服务。显式指定全部三项显示参数可跳过读取 window.json。
在维护者明确允许的本机测试中也只启动本轮合成测试窗口，人工操作优先。
进程环境变量无法重定向 Windows Known Folders。接入真实工作区前须重新检查
启动路径、配置边界与回收断言。独立控件宿主只接收合成数据，不连接数据库。

运行 `./build-controls.ps1 -OutputDirectory <新目录>` 构建自包含的内部验收包，
可选 `-NuGetConfig` 指定离线源。此命令仅运行无交互检查，手验步骤见
[manual.md](manual.md)。独立宿主永远不进入产品目录。
