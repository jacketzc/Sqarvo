# Windows UI Automation

仅在已授权的独立交互测试桌面以 Windows PowerShell 5.1 STA 执行
`./window.ps1 -Exe <绝对路径> -IsolatedDesktop`。使用新建的专用 Windows 测试账户，
无真实 Sqarvo 配置、凭据或运行实例。参数表示已确认环境隔离。进程环境变量
无法重定向 Windows Known Folders。无隔离桌面时退出 3。每次运行的报告写在
临时目录中的独立结果目录。仅覆盖主窗口语义和正常关闭，外观由维护者确认。
