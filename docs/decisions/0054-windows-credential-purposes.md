# ADR 0054 · 隔离 Windows 连接凭据与 MCP DDL 账本密钥

本决策更新 [ADR 0012](0012-credential-reference.md) 的 Windows target 映射和
[ADR 0039](0039-mcp-controlled-ddl.md) 的账本密钥兼容规则。

## 背景

Windows Credential Manager 历史上以引用原文作为 target，并忽略调用者指定的档案名。
数据库密码与 MCP DDL 的固定 HMAC 密钥因此共用一个可读写的 target 空间。
旧账本的已存摘要依赖原密钥。更换密钥会使相同操作无法通过重放校验。

## 决定

- 所有 Windows 公共连接档案继续使用 `sqarvo:conn/<uuid-v4>`，同一档案可以按原引用
  读、写、删现有普通凭据。历史 DDL 固定引用保留给专用读取入口，公共连接档案拒绝
  访问该引用。
- MCP DDL 经专用入口使用 `sqarvo:mcp-ddl/<完整引用>`。应用先校验引用，再构造 target。
  前缀与连接引用原文在 Win32 的大小写不敏感匹配下仍然不同。Linux Secret Service
  沿用已有的独立 `mcp-ddl` 档案及引用。[Microsoft CREDENTIALW 文档](https://learn.microsoft.com/en-us/windows/win32/api/wincred/ns-wincred-credentialw)
- 账本逐行记录摘要所用的密钥。已有记录按记录来源校验摘要。Windows 的历史密钥
  仅用于验证已存在的历史记录，入口只读且只接受固定引用。新预留始终使用 MCP
  专用凭据。任何记录仍依赖同一物理密钥时，密钥缺失将阻止新预留及对应重放。
  Linux 的历史记录和新记录共用系统库条目。
- 持有跨进程槽时，在首次成功提交新预留的 SQLite 事务中升级账本。预留失败、
  重放和人工核对均保留既有格式。版本 0 的行标为历史密钥，先前
  使用版本 1 标记的账本行标为专用密钥。升级保留摘要、响应、时钟及未确认执行
  屏障。原 `operations` 名称保留为只读视图，旧版本可以读状态，但其新预留、
  清理过期记录及终态更新都会失败。探测系统凭据库在获取跨进程槽之前完成。

## 备选和权衡

移动旧凭据需要同时协调操作系统凭据库与 SQLite 的提交。逐行选择密钥能核验旧
摘要，同时防止历史 target 中被替换的值为新请求签名。仅设置数据库版本号无法拦截
旧版本的写入，因此用只读视图保持旧状态查询可用。操作者应使用新版解除执行屏障。

公开连接档案沿用同一原始命名空间，避免命名档案失去既有凭据。若第三方手工把历史
DDL 固定引用用于数据库连接，条目仍保留在系统库中，公共连接入口会拒绝该引用。

## 重新评估条件

需要轮换密钥、跨数据目录共享账本，或确认旧 Windows 账本已退出支持范围时，重新
评估密钥的生命周期与历史读取入口。

## Windows 实机验证

在测试用户的 Windows 会话可用以下命令验证。用例使用随机引用和合成值，并清理
本次创建的条目。

```powershell
cd backend
cargo test -p sqarvo-local-store --test credential_store windows_credential_manager_preserves_public_profiles_and_isolates_ddl -- --ignored
```
