# ADR 0059 — Windows 正式前端采用 WPF

状态：已接受，2026-12-16。延续 [ADR 0043](0043-frontend-platform-scope.md) 和
[ADR 0029](0029-ui-acceptance-boundary.md)。编号避开预研工作线的 0057、0058。

## 背景与选择

维护者接受 R9 整体体验并结束预研。旧 C# / WinUI 3 已退役，C++ / WinUI 3
预研线和 WPF 实验分别以本地引用 `archive/windows-cpp-winui3-final`
（`b4ae02349e2fd110635e79d110851915f7900f5a`）和 `archive/windows-wpf-r9`
（`4190205e36a46af8f3cc5d2616d212a6b9f227f0`）保留。继续维护两套 UI
会重复投入文本输入、虚拟化、可访问性与部署验证。直接继承实验工程还会引入
测试服务、临时库、样例和诊断分支。自 v0.2.3.5.1 的 main 新建正式工作线，
按职责提取并复验。仅维护一套 Windows 产品 UI。

## 决定与理由

- Windows 11 x64 采用 C#、.NET 10 LTS、WPF 内置 Fluent 和轻量 MVVM。
  Desktop 是组合入口，承载视图和适配器。Core 只定义状态、流程和接口。
  Infrastructure 依赖 Core，封装生成的 gRPC .NET 客户端、进程与平台服务。
  禁止 Web UI、私有编辑器分叉与额外美化框架。
- 采用原生 DataGrid 的双轴虚拟化和容器回收，服务端分页独立有界。
  AvalonEdit 6.3.1.120 经窄接口接入。长文本在控件外预检，超长行默认只读
  分段预览，明确选择后才整篇编辑。保留原文、换行和选区，执行需独立明确指令。
- 共享 SQL Analysis 通过一个版本化 C ABI 提供方言、语句范围、补全与只读 DDL
  排版。范围不确定时拒绝执行，展示排版失败时保留原文。五驱动、事务、写入守卫
  与取消仍由同一 Rust 服务和公共 proto 承载。查询页明确显示目标及连接前提，
  不自动改绑或重放。使用正式档案、Windows Credential Manager、
  [本地 IPC](../architecture/local-ipc.md) 和按实例的进程回收。
- 共享注册表、文案、主题及三档度量。优先原始 SVG，无原件时采用确认的系统字形。
  独立 Windows CI 验证锁定构建、契约与自包含包。UIA 只验功能，视觉由维护者确认。
  预研证据不能替代正式控件、实库、设备与离线部署验收。

## 权衡和复评

自包含分发增加包体及运行时补丁重发成本。更新 SDK 或编辑器需复核依赖、
许可证、文本保真、IME、DPI、无障碍、资源回收和交互性能。LTS 结束前半年复评。
若控件在真实设备存在无法局部修复的关键问题，记录证据与替换成本后重新决策。
Windows 保持 Rewriting，工程、控件、核心工作区、功能对齐和发布五道门禁
分别留证。恢复 Active 仍须满足 ADR 0043 且经维护者明确批准。
