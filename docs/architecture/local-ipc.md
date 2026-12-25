# 本地 IPC 与访问控制

## 目标

前端与后端是两个进程，通信必须满足：

1. 只允许本机当前用户访问；
2. 不把数据库相关接口暴露到网络；
3. 传输实现可替换，业务层不感知 socket / pipe / TCP 差异；
4. 前端能可靠发现后端地址与凭据（启动顺序无关紧要）。

## 当前实现

### Linux / macOS：Unix 域套接字

- 路径：`$XDG_RUNTIME_DIR/sqarvo/backend.sock`（无 `XDG_RUNTIME_DIR` 时退化为数据目录 `run/`）；
- 应用运行目录权限 `0700`，socket 文件权限 `0600`。创建应用目录用显式私有模式，
  不依赖 shell 的默认 umask。外层目录未经受保护的祖先隔离且可被组或其他用户写入时
  拒绝使用，允许有 sticky bit 的可信公共父目录，例如系统 `/tmp`。
- 发布的 socket 路径使用 UTF-8，以便写入 JSON。启动前校验约 104 字节的路径长度限制。
- socket 和端点描述文件各有独立的进程锁。确认同用户 socket 已无监听时才回收。路径被
  活跃监听器、普通文件或符号链接占用时拒绝接管。
- 正常退出时，持锁进程核对文件身份后清理自己的 socket 和端点描述文件。
- Linux 前端检查描述文件和 socket 所在目录、文件类型、所有者及权限，并在 Unix 连接
  上核对内核提供的对端 UID 与描述文件中的 PID。认证 metadata 只发给通过检查的对端。

### Windows（回环 TCP + 显式 DACL）

- 绑定 `127.0.0.1:0`（随机端口），**拒绝任何非回环地址**；
- 端点信息写入用户运行时目录下的 JSON 文件（`ProjectDirs` 解析，通常位于
  `%LOCALAPPDATA%`，与 Linux 的运行时目录同位）；
- 会话 token 必填；
- IPC 文件创建时即附带当前用户所有者 SID 和受保护 DACL，唯一一条 ACE 授予当前用户
  完全控制。目录仍用 `SetNamedSecurityInfoW` 设置受保护 DACL，目录 ACE 带 `OI/CI`。
- 复用现有锁文件、读取端点以及清理端点或暂存文件前，通过打开的文件句柄核对所有者
  SID、受保护 DACL、唯一链接及常规文件类型。清理通过同一已验证句柄执行。
- 收紧失败返回可分类错误（`PermissionDenied` / `NotFound` / `Internal`）并让后端
  拒绝启动。端点文件里是 token，「先写出去、权限以后再说」等于把 token 交给同机
  其他用户。错误文案只保留分类与 Win32 错误码。
- 写入顺序为创建带私有 DACL 的空临时文件、写入 token、`sync_all` 和原子 rename。
- Windows 重写线的启动器使用显式的每实例端点路径。专属停机事件只用于请求
  本实例退出，不能用于 RPC 认证。内部参数 `--shutdown-event` 要求同时传入
  `--parent-pid`，句柄经继承白名单传递。详见
  [ADR 0058](../decisions/0058-windows-companion-stop.md)。
- WPF 启动器只启动应用目录中的 `sqarvo-backend.exe`。实例在当前用户的
  LocalApplicationData 下创建私有 `Sqarvo-IPC` 目录，独占空的
  `endpoint-N.json.owner` 文件直至子进程退出。该文件只分配槽位。Rust 仍独占
  对应端点的发布锁，核对既有端点并按原有归属规则回收，空锁文件可复用。
  Windows 的回环拒绝可能延迟数秒，探测最多等待五秒，超时不视为端口空闲。
  WPF 按句柄核对文件权限、硬链接数、路径、PID、实例时间与协议及服务版本，
  通过认证握手再派发请求。正常关闭还需确认进程成功退出、端点已移除。

Named Pipe + ACL 仍是目标方案（可省掉 token 文件与端口），但需要与 gRPC 传输层
组合验证。

**Windows 侧验证**：在带 Windows SDK 的本机运行
`cargo test --manifest-path backend/Cargo.toml -p sqarvo-local-store --lib endpoint::`，
覆盖发布权限、硬链接拒绝、保留未验证文件、按句柄清理和锁复用。启动器还须
单独验证并行实例、父进程异常退出与正常停机，不能用存储单测代替。

## 会话 token

- 每个后端进程启动时生成 64 位十六进制 token（两个 UUIDv4 拼接）。停止监听后该 token
  失效，替代实例使用新 token，拒绝旧实例的 token。
- [ADR 0055](../decisions/0055-ipc-runtime-token-policy.md) 记录根 §9 的运行时文件例外。
  仅本地伴生 gRPC 的进程级 token 可写入私有端点描述及其同目录暂存文件。
- 所有 RPC 必须携带 metadata `x-sqarvo-token`。服务端以固定长度、无提前返回的方式比较。
- token 不写入日志、错误或诊断输出。token 类型和端点描述的 `Debug` 隐去其原文。
- 数据库凭据、内部持久密钥及持久访问令牌继续使用系统凭据库。MCP HTTP 认证材料遵循
  [MCP 架构](mcp.md)的凭据库规则。

此机制验证调用方持有当前实例的令牌。本地监听、私有文件与连接对端检查共同保护令牌交接。

## 端点描述文件

```json
{
  "transport": "unix",
  "socket_path": "/run/user/1000/sqarvo/backend.sock",
  "token": "……64 位十六进制……",
  "pid": 12345,
  "protocol_version": "v1",
  "service_version": "0.1.0",
  "created_at": "2026-11-04T02:00:00Z"
}
```

### 发布、复用与清理

1. 后端先获取端点描述文件的独占锁，再绑定监听器。Unix socket 路径有单独的锁，
   因此不同端点名称也不能接管同一个活跃 socket。描述文件发布前会探测已有地址，
   以保留旧版后端仍在监听的端点。回环 TCP 探测限于回环 IP 字面量。
2. 在同目录以独占创建方式打开 `<端点文件名>.sqarvo-pending`，设置私有权限，写入
   并 `sync_all`，最后原子 rename。两个 IPC 文件的 `.sqarvo-lock` 后缀和端点的
   `.sqarvo-pending` 后缀保留给后端使用。
3. Linux 前端以监听状态识别残留，活跃端点须校验 `protocol_version`。两个启动者
   争用时，失败的后端以状态 `75` 退出，前端在本次握手时限内可继续等待获胜者发布
   端点。同用户的 Unix 监听器 PID 与文件记录不符时，前端在握手时限内重读端点。
   若身份持续不符，前端报错。复用的一方只建立连接，原启动者仍拥有其子进程的退出职责。
4. Unix 正常退出时清理本进程拥有的 socket。关闭会话后清理本进程发布的端点。若进程
   被强制终止，内核关闭监听器并释放锁。下次启动在锁内识别和回收残留。空锁文件
   保留在运行目录中，避免并发打开的进程分别锁住不同文件身份。空锁文件不含 token。
   旧版留下的按 PID 命名的临时文件不属于新暂存路径，需要按旧后端状态人工确认清理。

旧版使用相对 `--socket` 时，端点描述可能记录相对路径。新版无法确认旧进程的工作目录，
会保留该端点并拒绝接管。升级时先用原来的启动方式正常停止旧后端。若旧后端已经崩溃，
请从其原工作目录核对 socket 的归属及监听状态，并在确认旧实例退出后移走残留端点描述。
重新启动时使用默认路径或给 `--socket` 传绝对路径。

锁命名只协调用同一文件系统路径发布资源的后端。旧二进制的无条件清理行为及其余取舍见
[ADR 0052](../decisions/0052-ipc-path-ownership.md)。

Unix 文件权限为 `0600`，父目录为 `0700`。Windows IPC 文件与父目录采用仅当前
用户完全控制的受保护 DACL。任一平台的权限设置或验证失败都会阻止发布端点。

路径来源按优先级：显式 `--endpoint-file <PATH>`、环境变量 `SQARVO_ENDPOINT_FILE`
（Unix 兼容口径）、默认运行时目录。Linux 前端启动时传显式参数。环境变量覆盖仍沿用
`<runtime_root>/sqarvo/backend-endpoint.json` 布局来推导子进程 socket 的运行目录。
Windows 前端应使用显式参数。

凭据（数据库密码）**不在此文件中**：配置里只有引用 `sqarvo:conn/<uuid-v4>`，密码存
系统凭据库（Linux Secret Service / Windows Credential Manager，见
`crates/local-store/src/credentials/` 与 ADR 0012）。Windows 侧条目是
`CRED_TYPE_GENERIC`、target name 为引用原文、`UserName` 固定 `Sqarvo`、blob 为密码
的 UTF-8 字节、`CRED_PERSIST_LOCAL_MACHINE`，单条上限 2560 字节。

`ConnectionProfileService` 的档案读写与 MCP 策略管理沿用同一套本地传输和逐请求 token 校验。
MCP Agent 的 stdio 接口提供工具与资源，策略管理由本地 GUI 或 CLI 发起。
[共享连接档案接口](../api/connection-profiles.md)。

## 威胁模型

| 威胁 | 缓解 |
|---|---|
| 同机其他用户直接连接 socket | 目录 0700 + socket 0600 |
| 同机其他用户读取端点文件 | 文件 0600；Windows 显式 DACL（仅当前用户、断开继承） |
| 同机其他用户抢先创建 runtime 目录/文件 | 目录 0700；Windows 目录 DACL + `OI/CI`，子对象继承「仅当前用户」 |
| 权限被误放宽后调用后端 | token 拦截器 |
| 误配监听 `0.0.0.0` | `bind_tcp` 拒绝非回环地址 |
| 并发启动或崩溃残留干扰活跃实例 | 按路径锁定，检查监听状态和文件身份，Linux 校验 Unix 对端进程 |
| 日志泄露 token | 启动日志仅记录传输方式与 PID；端点和 token 的 Debug 脱敏；读取与清理错误不回显描述文件内容 |
| 日志泄露数据库密码 | 凭据只在系统凭据库；`Secret` 的 Debug 固定 `<redacted>`；错误链只带 Win32/D-Bus 错误码 |

## 待办

- Windows Named Pipe（DACL 已落地，管道化未做）；
- Windows 实机复核：显式 DACL 读回、凭据管理器往返（清单见
  `backend/crates/local-store/src/credentials/mod.rs` 模块文档）；
- macOS 是否改用 Unix socket 以外的机制（评估 XPC）；
- 前端崩溃后后端会话的租约回收。
