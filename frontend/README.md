# 前端

Linux 的 GTK4 + libadwaita 客户端是主线活跃前端，构建与运行见 [Linux 前端](linux/README.md)。
各平台的开发范围以 [platforms.toml](platforms.toml) 为准。旧 Windows C# 前端已归档，重写独立开发。
macOS 保留规划。归档与重写接入条件见 [ADR 0043](../docs/decisions/0043-frontend-platform-scope.md)。

共同约束：

- 禁止 Electron / Chromium / CEF / WebView 作为 UI 运行时；
- 不实现数据库协议，不直连数据库；一切数据库操作经 gRPC 调用后端；
- 后端地址与 token 从端点描述文件读取（见 `docs/architecture/local-ipc.md`）；
- UI 线程禁止阻塞操作；必须能表达 Loading / Empty / Success / Error / Cancelled / Disconnected；
- 未实现功能必须明确标注，不得用占位数据伪装成可用。

后端启动顺序见 [Linux 开发说明](linux/README.md#启动顺序)，端点复用与清理见
[本地 IPC](../docs/architecture/local-ipc.md)。
