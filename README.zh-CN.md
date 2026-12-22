<p align="center">
  <a href="README.md">English</a> · <b>简体中文</b>
</p>

<p align="center">
  <img src="docs/assets/brand/sqarvo-logo.svg" width="112" height="112" alt="Sqarvo logo">
</p>

<h1 align="center">Sqarvo</h1>

<p align="center">轻量、开源的 Linux 原生桌面数据库客户端</p>

<p align="center">
  <a href="https://github.com/jacketzc/Sqarvo/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/jacketzc/Sqarvo/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE"><kbd>Apache-2.0</kbd></a>
  <a href="https://github.com/jacketzc/Sqarvo/releases/latest"><kbd>Linux · amd64</kbd></a>
</p>

在同一款客户端中浏览五种数据库的表、编写 SQL、核对待提交的修改。Sqarvo 使用 GTK4 和 libadwaita 构建原生界面，搭配 Rust 后端，支持明暗主题，无需嵌入浏览器引擎。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/screenshots/s01-zh-dark.png">
  <img alt="浏览合成订单，查看字段类型、主键和索引" src="docs/assets/screenshots/s01-zh-light.png">
</picture>

## Linux 安装

**Ubuntu 26.04 amd64** 用户可从[最新正式版](https://github.com/jacketzc/Sqarvo/releases/latest)下载 `.deb` 和对应的 `.deb.sha256` 文件。
将示例版本号换成实际下载的版本，在下载目录用 Bash 执行。摘要仅校验文件一致性，发布者身份需另行验证。

```bash
version=0.2.3.5.1
(
  set -o pipefail
  pkg="sqarvo_${version}_amd64.deb"
  sha256sum -- "$pkg" | cmp - "$pkg.sha256" || { echo "SHA-256 verification failed" >&2; exit 1; }
  sudo apt install "./$pkg"
)
```

若该版本提供 Linux x86_64 `.tar.gz`，请先用配套的 SHA-256 文件校验，再解压到新建目录。进入解压后的版本目录，运行 `./bin/sqarvo-desktop`。系统依赖见 [Linux 安装说明](packaging/linux/README.md)。

[Nightly 测试版 DEB](https://github.com/jacketzc/Sqarvo/releases/tag/nightly) 仅供使用临时数据试用。

## 数据库支持

| 数据库 | 桌面功能 | 可选 MCP 访问 |
| --- | --- | --- |
| SQLite | 浏览和编辑文件，设计表和视图 | 读取、结构化写入及 `main` 上支持的 DDL |
| MariaDB | 浏览和编辑数据，设计表和视图 | 读取及符合条件的插入。更新、删除和写事务需要 DBA 配置 |
| MySQL | 跨库操作，设计表和视图 | 读取、结构化写入、事务和部分 DDL |
| PostgreSQL | 浏览 Schema、编辑行、执行原生 SQL。受管表和视图设计延期 | 读取、结构化写入和事务。受管 DDL 延期 |
| SQL Server | 跨库和 Schema 浏览及编辑数据。需单独安装 Microsoft ODBC Driver 18 | 只读，要求数据库为 `READ_ONLY` |

参阅[已验证版本与限制](docs/releases/v0.2.3.5.md)、[已保存查询与 DDL 查看](https://github.com/jacketzc/Sqarvo/releases/tag/v0.2.3.5.1)和[历版说明](docs/releases/)。

## 工作区功能

借助语法高亮和补全编写 SQL，分别查看每条语句的结果，在原数据库中重新打开已保存的查询。可以在检查器中查看字段和索引，核对待提交的更改，导出 CSV 或 SQL。

<details>
<summary>SQL 编辑器和查询结果</summary>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/screenshots/s02-zh-dark.png">
  <img alt="在 SQL 编辑器中查询合成订单并查看结果" src="docs/assets/screenshots/s02-zh-light.png">
</picture>

</details>

[浏览全部截图](docs/assets/screenshots/) · 英文截图 ([S01](docs/assets/screenshots/s01-en-light.png) · [S02](docs/assets/screenshots/s02-en-light.png))

<details>
<summary>网格快捷键与结构设计</summary>

表数据网格支持 TSV 复制和本地暂存粘贴。选中一格或矩形后可按 Ctrl+C 或 Ctrl+V。多格粘贴在暂存前预览，Ctrl+Z 撤销一笔本地操作。右击行号可复制整行，包含隐藏字段。

在 Objects 页选择**新建表**，或从表的右键菜单选择**设计表**。设计器在独立标签中打开，可编辑字段和撤销操作。更改以本地草稿保留在标签中。

在 Objects 页选择**新建视图**并输入 SELECT。支持预览时，可在创建前用**预览数据**以当前数据库账号读取最多 100 行。两种设计器都可用**保存**预览支持的变更对应的实际 SQL 和风险。符合条件的 SQLite 和 MariaDB 已有视图可以编辑，保留原有输出列名和顺序。MariaDB 会在派发 `ALTER VIEW` 前核对结构，其他客户端仍可能在这期间修改对象。只读视图会说明原因。可在右侧信息面板的 **DDL** 页查看或复制已有视图的数据库原文。见[结构管理契约](docs/api/schema-service.md)。

</details>

## MCP Server

`sqarvo-mcp` 是独立的 MCP Server，默认启用只读保护。MCP 客户端（Claude Desktop、Cherry Studio、Inspector、
各类 Agent 运行时）将其作为子进程启动，通过 stdio 通信。MCP 独立于 GUI 后端运行，
与 GTK 应用使用同一份本地连接档案。

- **只读工具与结构化写入**。开启访问后，Agent 可使用只读工具和资源。写入还需关闭只读保护，
  并且数据库账号须具备对应权限。MariaDB 更新、删除和显式写事务要求 DBA 受管部署。
  对符合条件的 InnoDB 表执行独立插入使用账号的 INSERT 权限。
- **MariaDB 与 SQLite**：两者均支持结构发现、只读查询和原生查询计划。
- **服务端查询限额**：默认 200 行（硬上限 1000）、单次 1 MiB、10 秒超时，每进程默认
  2 个并发调用。Agent 自己写的 `LIMIT` 无法提高服务端限额。

```bash
cd backend && cargo build -p sqarvo-mcp --release
./target/release/sqarvo-mcp access status
./target/release/sqarvo-mcp access on                  # 授权前确认
./target/release/sqarvo-mcp                           # stdio 服务
```

在客户端配置中指定服务启动命令。

```json
{
  "mcpServers": {
    "sqarvo": {
      "command": "/absolute/path/to/backend/target/release/sqarvo-mcp"
    }
  }
}
```

默认关闭访问、开启只读保护。保存连接档案后，可以在 GTK 的 MCP 管理页启用 **MCP 数据访问**，
或运行 `sqarvo-mcp access on`，授权当前和以后新增的全部档案。运行中的 MCP 在后续请求中读取
档案与权限变更。运行 `sqarvo-mcp access off` 即可撤销后续请求的访问权限。`mcp.json` 中的服务
配置变更在重启后生效。关闭只读保护后，V1 工具仍只提供只读功能。
查询结果可能包含敏感数据。请使用可信的 AI 客户端和专用只读数据库账号，或以只读模式
打开 SQLite 文件。

操作系统凭据库保存密码，共享档案保存凭据引用。`mcp.json` 存放可选的工具和限额设置。
本地审计记录工具调用和 SQL 指纹。[共享档案与迁移](docs/api/connection-profiles.md) ·
[MCP 架构](docs/architecture/mcp.md) · [工具与配置参考](docs/api/mcp-tools.md) ·
[第三方许可](docs/licenses.md)。

在 Linux 上，打开主菜单的 **MCP** 启动本地 Streamable HTTP 服务、管理授权并复制 Agent 配置提示词。服务默认地址为 `http://127.0.0.1:8765/mcp`，认证令牌由系统密钥环提供。现有 stdio 配置继续有效。

需要在同一连接上执行多次结构化写入时，使用 `begin_transaction`、
`execute_in_transaction` 和 `commit_transaction`，或用 `rollback_transaction` 撤销。
stdio 和认证 Streamable HTTP 均支持显式事务。原有写入工具仍按调用独立提交。
见[显式事务指南](docs/api/mcp-tools.md#v21-explicit-transactions)。

Agent 可预览和执行受支持的结构化表、字段及索引变更。MariaDB 普通实例支持建表和添加受限普通列。
破坏性变更、重命名和索引变更需要 MariaDB 11.8.6 受管实例。见[受控 DDL 指南](docs/api/mcp-tools.md#v22-controlled-ddl)。

通过 [Schema Intelligence 工具](docs/api/mcp-tools.md#v23-schema-intelligence) 分页读取结构、
约束、索引、原生 DDL 和引擎统计。

## 平台

Linux 是 Active 前端。旧 Windows C# 前端已退役，Windows 为
Rewriting，macOS 为 Planned。前端发布与 UI 验收只覆盖 Active 平台。Rust 后端与 MCP 保留 Windows 支持。
参见[平台配置](frontend/platforms.toml)与[退役决策](docs/decisions/0043-frontend-platform-scope.md)。

## 架构与目录结构

```text
proto/                 Proto 契约（前后端唯一事实来源）
backend/               Rust workspace：Driver SPI、内置数据库驱动、
                       查询与事务、元数据、凭据、本地传输、gRPC 服务
frontend/
  linux/               GTK4 + libadwaita + Rust（已接入后端）
  macos/               规划中的前端原型
docs/                  产品、规划、架构、API、驱动、UI 规范与决策记录
tests/                 契约 / 集成测试与测试数据
packaging/             各平台打包
```

GTK4 桌面端启动 Rust 伴生进程，并通过本机私有 gRPC 通信。后端通过 Driver SPI 接入上述五种数据库。
模块边界见 [AGENTS.md](AGENTS.md)。

## 构建与运行

需要 Rust 1.88+；**不需要**预装 `protoc`（构建脚本内置）。

```bash
cd backend
cargo build && cargo test
cargo clippy --all-targets && cargo fmt --check
```

运行后端（启动后写入含 token 的端点文件，权限 0600，正常退出时删除）：

```bash
cargo run -p sqarvo-backend-service
# --socket /tmp/sqarvo.sock   --listen 127.0.0.1:0（调试）   --log-filter debug
```

运行 Linux 前端需要 Rust 1.92+、GTK 4.16+、libadwaita 1.6+ 和 GtkSourceView 5.0+。
前端会自行启动后端并完成握手。

```bash
sudo apt install libgtk-4-dev libadwaita-1-dev libgtksourceview-5-dev build-essential pkg-config
cd frontend/linux && cargo run
```

MariaDB 集成测试需要真实数据库（未设置环境变量时用例跳过并打印原因）：

```bash
cd backend
SQARVO_MARIADB_URL='mysql://sqarvo_test:***@127.0.0.1:53306/sqarvo_test' \
  cargo test -p sqarvo-driver-mariadb --test integration
```

测试库启动方式见 [tests/integration/README.md](tests/integration/README.md)。

> Linux 是当前前端构建与发布目标。Windows 上构建后端或 MCP 时，使用 Windows Rust 工具链与同一 Cargo 工作区。

## 文档

- 产品：[愿景](docs/product/vision.md) · [定位](docs/product/positioning.md) ·
  [需求](docs/product/requirements.md) · [路线图](docs/product/roadmap.md)
- 规划：[开发计划](docs/planning/development-plan.md) · [里程碑](docs/planning/milestones.md) ·
  [发布计划](docs/planning/release-plan.md) · [风险](docs/planning/risk-register.md)
- 技术：[架构总览](docs/architecture/overview.md) · [本地 IPC](docs/architecture/local-ipc.md) ·
  [gRPC 约定](docs/api/grpc-conventions.md) · [Driver SPI](docs/database/driver-spi.md) ·
  [MCP Server](docs/architecture/mcp.md) · [MCP 工具与配置参考](docs/api/mcp-tools.md) ·
  [第三方许可](docs/licenses.md)
- UI：[设计原则](docs/ui-specification/design-principles.md) ·
  [区域与版式](docs/ui-specification/workspace-model.md) ·
  [行为契约与全局规则](docs/ui-specification/ui-behavior-contract.md) ·
  [组件注册表](docs/ui-specification/components/README.md) ·
  [缩放与窗口尺寸](docs/ui-specification/scaling-and-window-sizing.md)
- 决策：[ADR](docs/decisions/)

## 任务与进度

任务看板 [Sqarvo 开发路线](https://github.com/users/jacketzc/projects/2)，
任务列表 [Issues](https://github.com/jacketzc/Sqarvo/issues)。
长期规划随代码放在 `docs/`，GitHub 只保存动态执行状态。

## 安全

数据库客户端处理高度敏感的凭据与生产数据。请不要在 Issue、PR、日志或测试快照里提交真实密码、
连接串、库结构或数据。漏洞报告方式见 [SECURITY.md](SECURITY.md)。

## 参与贡献

见 [CONTRIBUTING.md](CONTRIBUTING.md)。提交前必须跑格式化、Clippy 与测试；任务要关联 Issue 与
里程碑，PR 使用仓库模板。

## 许可

[Apache License 2.0](LICENSE)。本项目为独立实现，与 Navicat 等商业产品无任何关联，不使用其代码、
图标、文案或界面资源。
