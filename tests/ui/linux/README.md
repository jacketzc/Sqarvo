# UI 功能测试 — Linux（GTK4 / AT-SPI）

Active 前端共同规范见 `../README.md`（伞层）；本文件只写 Linux 端实现与环境限制。

用可重复的自动化功能测试替代 agent 反复交互式点界面。只验证**交互与功能**
（控件响应、状态流转、可访问性名称、真实数据），不做像素/样式/截图断言
（ADR 0029、前端 AGENTS §13）。

## 依赖与准备

- Linux 需有可访问的 systemd 254+ 用户管理器、cgroup v2 以及已下放的 CPU 和内存
  controller。默认允许用户级 runner 缺少 I/O controller。
- Ubuntu 26.04 的系统依赖见下方清单。现有开发机只缺 `xvfb`、`openbox` 时，
  由维护者执行 `sudo apt-get update && sudo apt-get install --no-install-recommends xvfb openbox`。
- 在已有 systemd 用户会话的 Ubuntu 主机上，可按同一清单检查全部系统依赖，
  并按需安装缺失的包：

```sh
dpkg -l bash coreutils grep util-linux systemd dbus-user-session dbus-daemon \
  xvfb openbox xauth x11-utils libglib2.0-bin at-spi2-core gnome-keyring \
  python3 python3-gi gir1.2-atspi-2.0 gir1.2-secret-1 libgtk-4-1 libadwaita-1-0 libgtksourceview-5-0
command -v Xvfb openbox xauth xdpyinfo xprop xwininfo dbus-run-session gdbus gnome-keyring-daemon flock
systemctl --user show -p ControlGroup -- -.slice
/usr/bin/python3 -c 'import gi; gi.require_version("Atspi", "2.0"); gi.require_version("Secret", "1")'
```

  `dpkg -l` 的 `ii` 表示已安装。`systemctl --user` 应返回用户管理器的 cgroup 路径。
  需要一次安装整套系统依赖时，用以下命令；`apt` 会解析传递依赖。

```sh
sudo apt-get update
sudo apt-get install --no-install-recommends bash coreutils grep util-linux systemd \
  dbus-user-session dbus-daemon xvfb openbox xauth x11-utils libglib2.0-bin \
  at-spi2-core gnome-keyring python3 python3-gi gir1.2-atspi-2.0 gir1.2-secret-1 \
  libgtk-4-1 libadwaita-1-0 libgtksourceview-5-0
```

- 在 scope 外构建前端和后端、执行 `just ui-test-env`（需 `uv`）。入口依次查找仓库
  release/debug 产物及已安装前端，可用 `SQARVO_UI_BIN`、`SQARVO_BACKEND_BIN`、
  `SQARVO_MCP_BIN` 明确选择。HTTP E2E 还需 PATH 上的 Codex CLI 和 MCP 二进制。
  安装系统包后，现有开发环境使用普通用户的 PATH 即可运行，无需添加临时工具目录。
  缺少必要依赖时，入口报告 BLOCKED 及安装指引。

## 命令

```sh
just ui-test-smoke
just ui-test-sql
just ui-test-all
scripts/run-ui-tests-isolated.sh tests/ui/linux/test_03_sql.py::test_execute_sql -q
scripts/run-ui-tests-isolated.sh -k 'inspector or refresh'
bash tests/integration/run_gtk_mcp_http.sh
```

入口把额外参数交给 pytest，无场景参数时按 `pytest.ini` 发现全量用例。可从仓库根传
`tests/ui/linux/…` 或传绝对路径。每个入口调用独立运行，支持并行，单次运行内按 pytest
默认顺序执行（夹具与 AT-SPI 选择器按单 worker 设计）。
默认发现排除 `results/` 运行产物目录。需单独运行的探针通过显式文件参数传入。

用真实 MariaDB 补测查询目标时，使用专用合成实例，绑定本地回环端口 55306。按
[集成测试说明](../../integration/README.md) 建立测试账号 `sqarvo_test` 与两个测试库，
再向临时实例加载 `tests/integration/mariadb_ui_catalog_fixture.sql`。运行
`scripts/run-ui-tests-isolated.sh tests/ui/linux/mariadb_catalog_probe.py`，验证初始库确认、权限拒绝、
失败后的会话释放及同名表数据归属。

S25 对象分类用例使用独立的 55307 回环实例。用本地管理员在新夹具实例加载
[`mariadb_s25_objects_fixture.sql`](../../integration/mariadb_s25_objects_fixture.sql)，再运行
`scripts/run-ui-tests-isolated.sh tests/ui/linux/s25_mariadb_objects_probe.py`。
可使用 `--s25-mariadb-port` 选择另一个已加载同一夹具的回环实例。
两位合成账号分别验证真实函数、过程和触发器原文，以及能列出过程却无法读取其定义的权限状态。
SQLite 触发器目录用例使用 `tests/ui/linux/test_39_object_categories.py`。

第四批联合回归复用 55306 专用回环实例和 `sqarvo_test` 合成账号。先在该实例加载
[`mariadb_phase4_fixture.sql`](../../integration/mariadb_phase4_fixture.sql)。
然后运行 `scripts/run-ui-tests-isolated.sh tests/ui/linux/phase4_mariadb_probe.py`，
核对跨库同名表的 Inspector 预览、真实 DDL、恢复页面偏好和活动数据页状态栏的归属。

可一起运行 `test_14_inspector_no_cache.py` 与 `test_15_refresh_regressions.py`。
后者通过 SQL 编辑器执行 CREATE、RENAME、DROP，用独立 SQLite 连接只读确认提交，
再检查重入 Objects 的列表与请求次数。SQLite 场景从连接行建立 SQL 标签，再选回
Tables 作用域。

I16.27 / X4.08 使用测试专用伴生进程。在 scope 外构建夹具，再用统一入口运行：

```sh
cargo build --manifest-path backend/Cargo.toml -p sqarvo-rpc-server --example ui_ddl_warning_fixture
SQARVO_BACKEND_BIN="$PWD/backend/target/debug/examples/ui_ddl_warning_fixture" \
  scripts/run-ui-tests-isolated.sh tests/ui/linux/ddl_warning_probe.py
```

夹具只替换合成表的成功 `GetDdl` 响应。用例读取 Inspector 和独立快照的警告文本及只读正文，
再切到 SQLite 原生定义，核对 Inspector 中警告清除且旧快照保留。

Q1.2 和 G17.10 的 MariaDB 用例使用新建的专用回环实例。先加载
[`q1_mariadb_dispatch_fixture.sql`](../../integration/q1_mariadb_dispatch_fixture.sql)，再用
`scripts/run-ui-tests-isolated.sh tests/ui/linux/q1_mariadb_dispatch_probe.py --s27-mariadb-fixture=/path/to/fixture.json`
运行。夹具 JSON 提供 `client`、`socket` 和 `port`。INSERT 用例默认断言
`mariadb.transaction_lost`。使用旧后端对照时可在 JSON 中用 `insert_error_code`
指定预期错误码。每个用例启动独立回环应答代理，
记录被抑制的原生成功应答，用管理员 Unix socket 独立回读合成数据。

需要显示的 Rust 忽略测试也走同一入口。先在 scope 外构建并读取 Cargo 输出的测试二进制
绝对路径，再在 scope 内执行测试：

```sh
cargo test --manifest-path frontend/linux/Cargo.toml --bin sqarvo-desktop --no-run
scripts/run-ui-tests-isolated.sh --gtk-tests /绝对路径/测试二进制 --ignored --test-threads=1
```

### Scope 配置

| 环境变量 | 默认值 | 作用 |
|---|---:|---|
| `SQARVO_UI_CPU_QUOTA` | `200%` | CPU 时间上限 |
| `SQARVO_UI_CPU_WEIGHT` | `20` | CPU 相对权重 |
| `SQARVO_UI_MEMORY_HIGH` | `3G` | 内存回收与节流阈值 |
| `SQARVO_UI_MEMORY_MAX` | `5G` | 内存硬上限 |
| `SQARVO_UI_IO_WEIGHT` | `auto` | 有 I/O controller 时应用并读回权重 `20`；缺少 controller 时警告并继续。 |
| `SQARVO_UI_TIMEOUT` | `900` | 单次执行时限（秒，包含隔离启动） |

作用域内会从 cgroup v2 读回并检查配置。`SQARVO_UI_IO_WEIGHT=off` 显式关闭 I/O
权重。设置 `1`–`10000` 启用严格模式，controller 不可用或读回不符均返回 BLOCKED。
`auto` 只在 I/O controller 未下放时继续，已下放但无法应用权重时仍返回 BLOCKED。
用户管理器、CPU、内存和会话隔离始终是必需项。测试入口使用用户级 scope 配置。

## 输出契约

成功（stdout 只有摘要，无树、无日志、无截图）：

```
UI TEST: PASS
Passed: 10
Failed: 0
Duration: 41.2s
```

失败（只展开失败项；可访问性子树与应用文本日志落盘到本次运行的 `logs/`）：

```
UI TEST: FAIL
Test: test_execute_sql
Step: verify_result
Expected: 3 rows
Actual: 0 rows
Error: Query result mismatch
Diagnostic: tests/ui/linux/results/run.…/logs/test_03_sql.py_test_execute_sql.txt
```

入口打印独立的 `tests/ui/linux/results/run.*/` 路径，其中 `report.json` 记录用例
outcome/duration/step/expected/actual，`runner.log` 记录资源读回与服务文本诊断。
启动失败或中断时可能只有诊断日志。退出码 0 为通过，1 为用例失败，3 为环境 BLOCKED，
124 为超时，130/143 分别为 SIGINT/SIGTERM。其余 pytest 退出码原样传递。

## 分层

| 层 | 文件 | 职责 |
|---|---|---|
| 自动化适配 | `adapter.py` | 按 role+name 语义定位、do_action 点击、EditableText 输入、状态读取、显式等待；失败诊断 dump |
| 可复用操作 | `ops.py` | 打开连接对话框、建 SQLite 连接、执行 SQL、读结果网格、树导航、关窗；`step()`/`expect()` 结构化失败 |
| 场景 | `test_*.py` | 组合 ops 断言用户可观察行为；夹具在 `conftest.py` |

选择器命名一律对齐 `docs/ui-specification/components/*.toml` 的 `a11y.name`；不依赖
硬编码坐标、颜色、字号、布局位置。鼠标手势用例从已定位控件的 AT-SPI 边界换算输入点。
SQL 分隔用例从产品页的公开子区边界和 GDK surface 变换取得当前把手输入点，再由私有 Xvfb
发送真实键鼠事件。`--qa-sql-layout-probe` 只读取状态和原生分配。

`scripts/run-ui-tests-isolated.sh tests/ui/linux/test_28_sql_workspace_layout.py` 运行 A10 验收。
三档分别验证完整主窗口和启用 `--qa-sql-layout-container` 后实际分配为 840×600 的同一 SQL
页面。分隔输入、有效比例、可访问性、业务 RPC 和独立 SQLite 回读均由场景记录。

`scripts/run-ui-tests-isolated.sh tests/ui/linux/test_29_sql_editor.py` 运行 S19 编辑器验收。
显式启用的 `--qa-sql-editor-probe` 读取产品编辑器的原生属性、光标和滚动状态，并允许
打开装载合成 SQL 的 View 和 ReadOnly 验证窗口。查询选区与本地编辑由 AT-SPI、XTEST、
业务 RPC 计数和独立 SQLite 回读验证。

## 隔离与确定性

- 每次运行自动分配 Xvfb DISPLAY，禁止监听 X11 TCP，使用运行专属 Xauthority。
  Openbox、GTK 和 AT-SPI 共用该 X11 显示，GTK 使用 Cairo，宿主 Wayland 与 D-Bus
  地址不进入测试环境。
- 每次运行使用临时 HOME、XDG config/data/cache/state/runtime、私有会话 D-Bus 与
  专用 Secret Service。只启动所需的 AT-SPI 和凭据服务，凭据来自合成测试数据。
- 每个应用实例另有独立 XDG 配置层、合成 SQLite 库、显式 Unix Socket 端点和 QA 应用
  ID。连接档案随实例保存，后端由前端启动，MCP HTTP 用例在本地回环动态选择端口。
- 正常退出、失败、超时和信号中断均按本次 scope 停止进程并清除临时目录。外层入口
  被 SIGKILL 时，scope 有运行时限。后续启动会检查当前用户的旧运行目录，仅在取得
  实例锁、确认 scope 已结束且 cgroup 不存在后删除。无法确认的目录会保留并提示，
  包括旧版入口遗留、没有本版标记的目录。测试通过语义 API 定位控件。SQL 快捷键和鼠标手势
  通过同一私有 Xvfb 的 XTEST 发送，注入前核对运行作用域、DISPLAY 和 Xauthority，
  无 `/dev/uinput` 依赖。GTK 的 AT-SPI 提供窗口内边界，鼠标适配层通过
  `xprop` 和 `xwininfo` 获取私有显示上的活动窗口原点。

入口回归测试可用 `/usr/bin/python3 tests/ui/linux/runner_regression.py` 独立执行。
在依赖安装完成、systemd 用户会话可用的主机上，可加 `--host` 实测并行与 SIGKILL 回收。

## 现有用例限制

- 测试沿用 AT-SPI Action、EditableText 和 GAction。建 SQLite 档案走 `--qa-profile`，
  由同一控件回调处理。SQL 选区执行覆盖工具栏按钮和编辑器上下文菜单的鼠标路径。
  主动断开从隔离 X11 的真实指针右键打开资源菜单，并经确认框断开。关窗、会话回收及重启状态仍由独立用例验证。
- 新行编辑器用 X11 实际双击语义网格单元格，通过 AT-SPI 焦点事件定位弹层。用例核对
  默认省略状态、输入和取消，初始状态规则另由 Linux Rust 单测覆盖。
- 功能验收范围为交互、状态及可访问性语义。
- 全局状态栏的原文复制用例使用 `xclip` 回读隔离 X11 剪贴板。缺少该工具时显式跳过该用例。
- SQL 编辑器场景中的 Unicode 和组合码点是文本输入夹具。现有隔离入口使用 X11，不提供
  系统 IME 候选上屏、原生 Wayland、跨显示器或分数系统缩放专项。
- MCP HTTP 用例的端口由内核临时分配，释放后再交给应用绑定。并行时若被其他本机进程
  抢占，相关用例会报告失败。

## Agent 使用约定（任务 §9）

改 UI 功能后：优先复用 ops 里已有操作 → 增/改对应场景 → 跑最小相关子集 → 只看摘要；
失败时只读该用例的 `Diagnostic` 文件。已有测试覆盖的行为不要再手工点界面，
不要为测试截图或做视觉分析。

用例与组件的对应：每条用例在 docstring 标注对应注册表组件 `id`；改组件先按 `id`
grep 本目录找现有用例，该端缺失覆盖时**先补用例再验收**（根 AGENTS §13、
frontend/AGENTS §13）。

HTTP E2E 中，复制场景验收 GDK 接受内容后的界面反馈；实际复制文本另由 GTK 单测断言。

S23 MariaDB 查询结果编辑的显式用例 `s23_mariadb_result_edit_probe.py` 可接受
`--s23-mariadb-fixture-marker` 指定另一个私有合成夹具配置。标记指向专用目录，目录内的
`fixture.env` 记录回环端口和合成账号口令，可用 `SQARVO_S23_MARIADB_ADMIN_USER`
指定 Unix socket 所用的本地管理账号。
`server.sock` 指向同一实例。运行前用例从
Unix socket 核对实际绑定地址和端口。


## D02 MySQL 结构和跨库目标

在独立的 MySQL 8.0 与 8.4 LTS 回环实例准备现有 `d06-mysql80-ui-fixture.json` 与
`d06-mysql84-ui-fixture.json` 夹具。每次完整验收使用新建的合成库，并在基础夹具后
通过该实例的本地管理员连接加载 [结构增量夹具](mysql_structure_fixture.sql)。
增量夹具只给合成账号在 peer 库授予结构写权限。该账号另外需要 MySQL 的 `PROCESS` 权限
以读取 InnoDB 对象身份。测试修改 peer 库的合成数据及结构，运行结束后由夹具管理方回收。

```sh
SQARVO_UI_BIN=/absolute/path/to/sqarvo-desktop SQARVO_BACKEND_BIN=/absolute/path/to/sqarvo-backend \
  scripts/run-ui-tests-isolated.sh tests/ui/linux/mysql_catalog_probe.py \
  --d02-mysql-fixture=/absolute/path/to/d06-mysql80-ui-fixture.json
```

用 8.4 LTS 的 JSON 重复运行。探针核对实际版本及 TLS、同名表的原生定义与跨库路由、
计划取消、确认后保存和独立查询会话读回，以及系统库、不可用 DDL 和不完整主键的保护。
已保存查询用例核对两库的独立列表、重开 SQL 及执行的实际数据库。
仅运行原基础用例 `test_mysql_catalog_and_transaction_choices` 时可沿用基础夹具。

验证过期计划、失败切库和首次视图读取失败时，在两份私有 JSON 中填写 `fixture_admin`。
该值是专用于对应一次性实例的可执行客户端绝对路径。客户端接收回环端口作为首个参数，
从标准输入读取 SQL，以无列标题的批处理模式返回原生结果。探针仅修改合成表并撤销结构增量
夹具中两个负向库的 `SELECT` 权限。缺少客户端时这三个场景会跳过，完整验收需要执行。
失败切库的断开回执用例需使用 Debug 前端。它关闭结构标签并观察按原连接重试成功，随后核对原生会话数。

## S27 表结构设计器

`scripts/run-ui-tests-isolated.sh tests/ui/linux/test_40_table_design.py tests/ui/linux/test_41_design_workspace_lease.py tests/ui/linux/test_41_table_design_properties.py`
验证 SQLite 快照与草稿编辑、关闭、实际会话额度和重绑保护。MariaDB 用同一入口显式执行
`tests/ui/linux/s27_mariadb_designer_probe.py`。在专用回环实例加载
[合成夹具](../../integration/mariadb_s27_designer_fixture.sql)，用 `--s27-mariadb-fixture`
传入私有 JSON，字段为 `client`（MariaDB CLI 的绝对路径）、`socket`（专用实例管理员 Unix socket）
和 `port`（回环端口）。用例先核对实例监听范围，再通过独立客户端回读真实结构。

## S28 索引、约束和表选项

在同一专用 MariaDB 实例依次加载 S27 夹具和
[`mariadb_s28_designer_fixture.sql`](../../integration/mariadb_s28_designer_fixture.sql)，
保留已有 `--s27-mariadb-fixture` 私有配置。通过隔离入口验证两种数据库的快照、结构草稿和跨页撤销。


```sh
scripts/run-ui-tests-isolated.sh tests/ui/linux/test_42_design_dependencies.py \
  tests/ui/linux/test_42_design_indexes.py tests/ui/linux/test_42_design_constraints_options.py \
  --s27-mariadb-fixture=/path/to/disposable-fixture.json
```

SQLite 用例各自创建独立样本。人工复核可用
[`sqlite_s28_designer_fixture.sql`](../../integration/sqlite_s28_designer_fixture.sql)
填充新的专用 SQLite 文件。

S28-R1 的 `test_43_design_chrome.py` 和 `test_43_design_details.py` 验证原生导航、
分隔拖动与复位、底栏恢复、列宽调整和字段输入保留。原有 S28 功能用例使用 `Ctrl+Z`
撤销。 `test_40_table_design.py` 通过 `--qa-design-layout-container` 将设计内容分配到
紧凑档的真实工作区尺寸，三档主窗口规则照常生效。测试报告附只读原生分配记录
`s28-r1-allocations.jsonl`，供人工复核。

## S29 结构计划、对象命令与恢复

SQLite 功能用例使用各自的合成数据库，并通过独立 SQLite 连接回读结构和行数据。

```sh
scripts/run-ui-tests-isolated.sh tests/ui/linux/test_44_schema_designer.py \
  tests/ui/linux/test_44_schema_object_commands.py
```

MariaDB 结算与回读验证需要一个新建的专用回环实例。通过本地管理员加载
[`mariadb_s29_recovery_fixture.sql`](../../integration/mariadb_s29_recovery_fixture.sql)，
用 `tests/integration/mcp_mariadb_terminal_proxy.py --ddl --upstream-port <port> --listen-port <reply_loss_port>`
启动回环回执丢失代理。fixture JSON 沿用 S27 的字段，再添加 `reply_loss_port`。

```sh
scripts/run-ui-tests-isolated.sh tests/ui/linux/s29_mariadb_recovery_probe.py \
  --s27-mariadb-fixture=/path/to/disposable-fixture.json
```

代理抑制合成表 `ddl_ack_unknown` 的真实服务端成功回执。探针独立回读已提交结构、重启 GUI 和伴生进程，
验证无关表和视图在同一工作区都能一次保存与确认，重启后可继续操作，旧记录在保存和刷新前后相同。
另验证真正部分生效，以及表或视图收到成功回执后连接失效时的有界重新读取、正式标签转换和单次 DDL 派发。

## S30 视图与结构失效

SQLite 使用每条用例的独立夹具，验证新建视图、原生定义、删除、失败回滚、SQL 部分执行和受影响标签的写入保护。

```sh
scripts/run-ui-tests-isolated.sh tests/ui/linux/test_45_view_design.py \
  tests/ui/linux/test_45_structure_linkage.py
```

MariaDB 在专用回环实例加载 [合成夹具](../../integration/mariadb_s30_view_fixture.sql)，
通过现有 `--s27-mariadb-fixture` 传入 `client`（专用 CLI）、`socket`、`port` 及可选的 `admin_user`。
探针用普通账号提交唯一命名的视图，通过本地管理员连接核对原文和实际可查询结果。

```sh
scripts/run-ui-tests-isolated.sh tests/ui/linux/s30_mariadb_view_probe.py \
  --s27-mariadb-fixture=/path/to/disposable-fixture.json
```

### S30-R1 视图真实数据预览

SQLite 功能用例各自创建独立的真实源表及视图。使用冻结 release 前后端运行。
停止与超时用例执行有预算的递归查询。断连用例只操作当前隔离用例的伴生进程。
分隔栏与受限工作区用例通过原生输入和可访问树验证操作，记录实际尺寸供人工核对。

```sh
scripts/run-ui-tests-isolated.sh tests/ui/linux/test_46_view_data_preview.py \
  tests/ui/linux/test_45_view_design.py tests/ui/linux/test_45_structure_linkage.py
```

MariaDB 在专用回环实例加载 [预览夹具](../../integration/mariadb_s30r1_preview_fixture.sql)。
正向账号在该库具有锁表权限，受限账号能读取测试 DEFINER 视图，但没有底层私有源表的读取权限。
使用上文相同的私有夹具 JSON。用例独立核对读取权限、源表值、原生定义和确认保存。

```sh
scripts/run-ui-tests-isolated.sh tests/ui/linux/s30r1_mariadb_preview_probe.py \
  --s27-mariadb-fixture=/path/to/disposable-fixture.json
```

## 整表在线导出

`scripts/run-ui-tests-isolated.sh tests/ui/linux/test_47_whole_table_export.py` 验证 SQLite 的数据页和树入口、整表三页回读、无主键拒绝，以及在后续页遇到截断值时清理临时文件。

MariaDB 用例使用专用回环实例。将管理员 socket 放在前缀为 `q1-export-maria.` 的独立目录，在该实例加载 [合成夹具](../../integration/mariadb_q1_export_fixture.sql)。沿用 S27 的 JSON 配置运行 `scripts/run-ui-tests-isolated.sh tests/ui/linux/q1_mariadb_export_probe.py --s27-mariadb-fixture=/path/to/disposable-fixture.json`。用例使用仅有读取权限的合成账号导出，在另一个合成库执行实际转储脚本并独立回读。原生元数据锁夹具还覆盖数据页和对象树在等待数据库时取消，验证原绑定断开、重连后再次导出和独立回读。

## V02 表数据页重连

SQLite 用例使用独立的合成数据库和现有伴生进程恢复入口。场景核对活动页重读、
后台页延迟重读、同名同数据替换后草稿冻结、放弃后刷新、无草稿时保留上一会话的未知事务结果，
以及子会话建立失败后切回原标签重试。

```sh
scripts/run-ui-tests-isolated.sh tests/ui/linux/test_49_table_reconnect.py
```

MariaDB 用例使用新建的专用回环实例，管理员 Unix socket 的父目录名称以 `v02-maria.` 开头。
加载 [V02 合成夹具](../../integration/mariadb_v02_reconnect_fixture.sql)，以现有
`--s27-mariadb-fixture` 参数传入包含 `client`、`socket` 和 `port` 的 JSON。
用例从该 socket 验证实例只监听回环地址，独立回读重连、放弃冻结草稿后提交新编辑，以及手动刷新和表锁超时恢复结果。

```sh
scripts/run-ui-tests-isolated.sh tests/ui/linux/v02_mariadb_reconnect_probe.py --s27-mariadb-fixture=/path/to/disposable-fixture.json
```

## 打开和运行 SQL 文件

`scripts/run-ui-tests-isolated.sh tests/ui/linux/test_49_sql_files.py` 使用独立 SQLite 文件，
覆盖打开不执行、确认与取消、按原生语句边界遇错停止、宽结果逐行丢弃及恢复 Sqarvo 自身转储。验证通过独立
SQLite 连接回读数据。

MariaDB 用另一份全新的专用回环实例。其管理 socket 位于 `sqarvo-v04-maria.*` 目录，
数据目录为同目录的 `data`。通过管理连接加载
[`mariadb_v04_sql_files_fixture.sql`](../../integration/mariadb_v04_sql_files_fixture.sql)，
然后运行 `scripts/run-ui-tests-isolated.sh tests/ui/linux/v04_mariadb_sql_files_probe.py --s27-mariadb-fixture=/path/to/disposable-fixture.json`。
探针使用只获源库读取和目标库所需权限的合成账号，并用独立连接回读自身转储恢复、CALL 后遇错停止、宽结果、事务、取消及回执丢失的写入结论。

## 清空表的断线草稿保护

`scripts/run-ui-tests-isolated.sh tests/ui/linux/test_48_table_actions.py` 验证两个菜单入口。
断线草稿场景用支持 HTTP/2 的 `curl`，只向本用例的私有 Unix socket 发请求以结束原查询会话。
本地断线的 `objects-local` 和 `tree-local` 参数用例需通过 `SQARVO_UI_BIN` 指定 debug 前端。
它们通过启动日志确认隔离 runner 内的 `SQARVO_QA_VERIFY_FETCH_SESSION_LOSS` 测试钩子已启用。
发布版或安装包会跳过这两个参数用例，并继续运行 `objects-unconfirmed`。
缺少 `curl` 时跳过该场景。用例通过独立 SQLite 连接回读同文件别名和异域表，并核对原草稿保留。

## D03 PostgreSQL 多数据库路由

使用专用回环 PostgreSQL 16 或 18 和普通合成账号。该账号可访问两个临时 Database，并可创建测试
Schema、表和临时表。分别用同一账号向主库和第二个库加载
[d03_postgresql_fixture.sql](d03_postgresql_fixture.sql)，主库传 `psql -v primary=1`，第二个库传
`psql -v primary=0`。

将临时环境的连接参数放在私有 JSON 的 `profile` 字段，内容与 `--qa-profile` 相同，包含
`driver = postgresql`、回环地址、端口、主库、账号和适用的 TLS 设置。另设 `peer_database` 和
`password`。私有 CA 可用 `ca_file` 的绝对路径传给隔离应用。只用可丢弃测试密码。
要测连接拒绝，在同一专用实例中另备可发现的 Database，
给普通账号 `CONNECT` 权限并设 `CONNECTION LIMIT 0`，将库名填入 `rejected_database`。

```sh
scripts/run-ui-tests-isolated.sh tests/ui/linux/d03_postgresql_routing_probe.py \
  --d03-pg-fixture=/path/to/private-fixture.json
```

场景核对按需连接、同名跨库和跨 Schema 表、视图、远程搜索、查询实际数据库、事务与临时表隔离，
以及连接失败时查询保持不可执行。结构用例核对第二个 Database 的表设计能读取独有字段。
已保存查询用例从两个 Database 保存并分别检查列表，重开后执行 SQL 确认原库。
会话失效用例通过私有伴生进程释放第二个库的浏览会话并检查旧 Schema 移除、主库保留和明确重试。
使用 debug 构建时可在私有夹具 JSON 中设 `verify_release_retry` 为 `true`，
使隔离用例验证丢失断开回执后重试同一连接。该场景需要支持 HTTP/2 的 `curl`。

## D04 SQL Server Database 与 Schema

在仅绑定回环的临时 SQL Server 2022 或 2025 实例中建立 `d04_primary` 和 `d04_peer` 两个专用数据库，
分别加载 [合成夹具](d04_sqlserver_fixture.sql)。普通测试账号须能访问这两个数据库和各自的样本表，
并可在 `d04_primary.d04_first` 创建、读取和修改合成表，在该 Schema 读取夹具视图定义。
隔离伴生进程须启用 SQL Server 注册并可加载 ODBC Driver 18。

私有 JSON 包含 `profile`、`peer_database` 和 `password`。其中 `profile` 采用
`--qa-profile` 格式，指定 `name`、`driver = sqlserver`、`host = 127.0.0.1`、
实例端口、账号和 `database = d04_primary`，`peer_database` 设为 `d04_peer`。
优先使用受信证书的 `tls_mode = verify-full`。仅对明确使用临时自签名证书的专用回环夹具，
可选择 `tls_mode = required`。密码由隔离环境经凭据库使用。

```sh
SQARVO_UI_BIN=/absolute/path/to/debug/sqarvo-desktop \
  scripts/run-ui-tests-isolated.sh tests/ui/linux/d04_sqlserver_probe.py \
  --d04-sqlserver-fixture=/path/to/private-fixture.json
```

用例核对跨库和跨 Schema 同名表、远程搜索、当前页 CSV 和限定目标的 INSERT SQL、按能力隐藏的快照与只读事务选项、
T-SQL 的 GO 批次、事务期间的切库门控、原生切库后实际数据库、Schema 内补全和保存查询。
手写 USE 后比较 `DB_NAME()`、`@@SPID` 与选择器，并在原会话分别验证回滚和提交。
使用 Debug 前端时，选择器回执测试扣留真实成功回执，检查草稿保留、原会话释放请求和执行保护。
执行前取消用例暂停并恢复隔离伴生进程，验证等待 Database 核验时取消不会派发 SQL，原会话可以继续查询。
第二个查询标签在 GO 之后用条件语句创建唯一命名的合成表。首个编辑器重新映射后先读取并命中自己的候选缓存，
用例核对命中、结构失效、重新请求的顺序，并检查原树与固定 Objects 列表。仅在数据库自身确认别名可用时，
才用大小写变体的 Database 和 Schema 执行 DDL。
另有原生连接表单与保存凭据重连、Inspector 原生及重建 DDL 来源、网格增删改和独立查询会话回读场景。
计算主键用例让同批第二行取得第一行的旧键，检查第一行回读被截断时禁止编辑和删除，并通过独立查询核对两行的实际键和值。
