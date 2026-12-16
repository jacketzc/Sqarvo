# Windows SQL Analysis C ABI v1

独立 Cargo 工程，目标为 Windows x64 MSVC。唯一算法来源是本仓库的
`backend/crates/sql-analysis`。DLL 不访问数据库，不执行 SQL。声明和常量见
[`sqarvo_sql_analysis.h`](sqarvo_sql_analysis.h)。只从应用自己的受信任目录加载
`sqarvo_windows_sql_analysis.dll`。首次调用先核对 `sqarvo_sql_abi_version() == 1`。
DLL 缺失、入口缺失或版本不符时停用相关分析并报告原因。不得猜测执行范围。

## 构建和复验

在本目录的 x64 VS Developer Command Prompt 运行。缓存齐备时 Cargo 构建、测试和
Clippy 命令均可追加 `--offline`（放在 `--` 前）。

```bat
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo test --locked --release
cargo build --locked
cargo build --locked --release
cl /nologo /std:c11 /utf-8 /W4 /WX /MD tests\abi.c target\release\sqarvo_windows_sql_analysis.dll.lib /Fo:target\release\abi.obj /Fe:target\release\abi.exe
dumpbin /exports target\release\sqarvo_windows_sql_analysis.dll
target\release\abi.exe
```

C 测试通过导入库调用同目录的实际 DLL。部署只取对应构建的 DLL，测试程序和导入库留在构建目录。

## 调用契约

- 使用 Cdecl 和精确入口名。P/Invoke 中 `uint32_t`、`int32_t`、`size_t` 分别对应
  `uint`、`int`、`nuint`。范围结构按顺序放两个 `nuint`，依次为起点和长度。
- 输入为同一份原文快照的严格 UTF-8 字节，无附加 BOM、终止符或换行转换。
  在托管端使用 `UTF8Encoding(false, true)`，遇到孤立代理项立即拒绝。
  每次输入至多 65536 字节。长度、容量和 `written` 均以字节计。
  光标和返回的替换或执行范围使用从零开始的 UTF-16 码元，范围为左闭右开。
  `convert_offset` 可在 UTF-8 字节、UTF-16 码元、Unicode 标量之间转换，
  允许文末，拒绝拆分字符、越界和无效编码。组合字符的各标量分别计数。
- 调用方持有所有存储。调用期间固定输入并保持只读，各输出必须可写、自然对齐且
  与输入及其他输出互不重叠。空输入可传 NULL 和 0。DLL 不保留指针，不返回堆地址或句柄，
  无需跨运行时释放。调用结束即可由原分配方复用或释放。不可传入失效指针或虚报容量。
- 文本输出可先用 NULL 和 0 查询大小。`SHORT_BUFFER` 仅写所需长度，不写部分结果。
  检查长度在 1 至 1048576 之间，分配相应字节，使用同一快照和参数重试，
  仅在 `OK` 时读取 `written` 字节，无尾零。其余错误保持所有输出不变，
  **不得复用上一次成功结果**。长度上限包括补全 JSON 和转义后的标识符。
- 同步、可重入，使用独立输出可并发。调用方在有界后台队列调度，派发前检查取消。
  v1 无在途抢占或取消句柄。取消后仍须等调用返回方可释放缓冲区。重试、展示、插入或
  执行前复核取消状态、标签、绑定代次和文档版本，丢弃迟到结果。
- Rust 展开型 panic 在边界转为 `PANIC`。panic hook 仍可能运行，禁止收集含原文的诊断。
  进程中止、内存耗尽和违反指针契约不在此恢复范围内。

## 方言、执行范围和只读展示

下文入口省略 `sqarvo_sql_` 前缀，状态省略 `SQARVO_SQL_`。

1. `profile_from_driver` 接收小写 `sqlite`、`postgresql`、`sqlserver`、`mysql`、
   `mariadb` 或显式 `ansi`。未知驱动返回 `DIALECT`。MySQL 和 MariaDB 初值为
   `MARIA_UNKNOWN`，此时拒绝推断当前语句。仅在已知该目标会话的实际 sql_mode 时调用
   `profile_from_maria_mode`，传入逗号分隔的原始模式串。空串表示已确认的默认规则。
   支持 ANSI_QUOTES 与 NO_BACKSLASH_ESCAPES 的组合。未知模式拒绝，切换会话后重新解析。
2. `current_statement` 仅在 `OK` 时返回原文范围，包含所属终止分号。语句之间的空白、
   注释和 SQL Server 批次分隔位置可能没有范围。失败时提示具体原因并停止，
   **绝不回退为执行全文**。选区和全文执行应由用户另行明确触发。
3. `format_ddl` 直接调用 `format_ddl_for_display`。仅成功时采用排版文本做只读展示。
   共享算法拒绝返回 `REFUSED`。任何失败或超限均展示原文。独立保留完整原文和可靠性警告，
   复制原始 DDL、导出和结构计划只使用原文，排版文本不得用于执行。

## 补全 JSON v1

`completion` 的 `explicit_request` 为 0（自动）或 1（手动）。例如在 PostgreSQL 的
`SELECT * FROM Sales.` 末尾手动请求，结果按字段名读取，顺序无关。

```json
{
  "start": 20, "length": 0, "prefix": "", "quote": 0,
  "leadingSpace": false, "adjacentWord": false,
  "local": {"kind": "none"},
  "scope": {"kind": "objects", "catalog": "sales"}
}
```

- 用 `start`、`length` 替换完整范围，`prefix` 是已输入前缀。`leadingSpace`
  表示需补前导空格，`adjacentWord` 表示替换范围后紧邻单词。将元数据名称、同一方言和
  `quote` 传给 `completion_identifier` 获取转义后的插入文本。0 表示自动选择引号，
  34、91、96 分别表示双引号、左方括号和反引号。
- `local.kind` 可为 `none`、`statement`、`expression`、`aggregateExpression`、
  `projection`（布尔值 `first`、`wildcard`）、`function`（布尔值 `aggregates`、
  `wildcardArgument`）、`clauses`（字符串数组 `items`）。
- `scope.kind` 为 `local`、`objects`（可空字符串 `catalog`）或 `fields`
  （布尔值 `dotted`、数值 `profile`、数组 `relations`）。每个关系含字符串 `name`
  及可空字符串 `catalog`、`alias`。原样保留共享库的限定名和大小写语义。
  这些字段仅描述候选范围，元数据仍由调用方按事务限制经公共 RPC 获取。

## 错误处理

| 状态 | 原因 |
|---|---|
| INVALID / INVALID_CARET | 参数、编码或位置无效 / 光标越界或拆分代理对 |
| TOO_LARGE | 输入、输出或当前语句分析预算超限 |
| DIALECT / COMPOUND | 方言或会话规则不确定 / 无法安全拆分复合语句 |
| NO_STATEMENT / SYNTAX | 无当前语句 / 共享解析器拒绝语法 |
| SPAN / DRIFT | 源范围不可验证 / 内容一致性检查失败 |
| NO_COMPLETION | 共享补全返回 None，含无候选或无法分析的上下文 |
| REFUSED | 共享 DDL 展示算法拒绝排版 |
| CANCELLED / PANIC | 共享分析取消状态（v1 未提供主动取消入口） / Rust 展开型 panic |

未知状态按失败处理。错误上报只用状态和操作名，不记录 SQL、元数据、补全结果或连接信息。
