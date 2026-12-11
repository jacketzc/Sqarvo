# Linux 前端（GTK4 + libadwaita）

## 范围与文档入口

Linux 是当前 Active 前端。已交付能力与验证范围见 [发布说明](../../docs/releases/v0.2.3.3.md)
及 [数据库支持矩阵](../../docs/planning/release-plan.md#支持矩阵v0233)。逐组件行为见
[UI 注册表](../../docs/ui-specification/components/README.md)，全局交互规则见
[行为契约](../../docs/ui-specification/ui-behavior-contract.md)。

## 依赖

```bash
sudo apt install libgtk-4-dev libadwaita-1-dev libgtksourceview-5-dev build-essential pkg-config
```

`build.rs` 还会调用 `glib-compile-resources`（`libglib2.0-dev`，装 GTK 开发包时已一并装上）
把 `resources/icons/*.svg` 编成 `.gresource` 嵌进二进制；缺这个工具时构建会直接报出可读原因。

Linux 前端的锁定依赖要求 Rust 1.92 及以上。系统库要求 GTK 4.16 及以上（`gtk4` 的
`v4_16` feature）、libadwaita 1.6 及以上、GtkSourceView 5.0 及以上。

构建时**不需要**系统安装 `protoc`：`build.rs` 使用 `protoc-bin-vendored` 提供
的 protoc 生成描述符，再交给 `tonic-prost-build` 生成客户端代码到 `OUT_DIR`。
生成文件不得手工提交或修改，契约以 `proto/` 为准。

## 构建与运行

```bash
cd frontend/linux
cargo build
cargo run
```

[CI 的前端作业](../../.github/workflows/ci.yml) 在 Ubuntu 26.04 上执行
`cargo fmt --all -- --check`、`cargo clippy --locked --all-targets -- -D warnings` 和
`cargo test --locked`。Ubuntu 24.04 的系统 GTK 和 libadwaita 低于构建要求。
需要显示的功能验证从 [Linux UI 隔离入口](../../tests/ui/linux/README.md) 运行。

## 启动顺序

1. 读取端点描述文件（默认 `$XDG_RUNTIME_DIR/sqarvo/backend-endpoint.json`，
   由 `directories::ProjectDirs::from("io", "sqarvo", "Sqarvo")` 推导，与后端一致）；
2. 校验端点文件权限和监听状态。Unix 连接核对内核提供的对端 UID 和描述中的 PID。
   活跃端点的 `protocol_version` 主版本不兼容时，进入 Error 并提示升级或降级；
3. 端点不存在或监听已退出时启动 `sqarvo-backend`，等待子进程发布同 PID 的端点文件
   （10 秒超时，100 ms 一次）；
4. 两个进程争用同一端点时，由后端文件锁保留获胜者。启动失败的一方可复用获胜者，
   退出时只关闭自己启动的后端；
5. 建立 gRPC Channel（核对 Unix 对端身份，或使用回环 TCP），每个请求携带
   `x-sqarvo-token`；
6. 调用 `SystemService.GetVersion`，用返回值再次校验协议主版本，并与端点里的
   `service_version` 对照；不一致时在界面上明确标注（不静默）；
7. 进入 Connected 后每 5 秒调用一次 `GetHealth`，失败即转为 Disconnected。

## 后端可执行文件查找顺序

1. 环境变量 `SQARVO_BACKEND_BIN` 指向的路径；
2. 与前端可执行文件同目录的 `sqarvo-backend`；
3. 仓库相对路径 `backend/target/debug/sqarvo-backend`：依次尝试可执行文件目录与
   当前工作目录的上若干层（覆盖 `cargo run` 在 `frontend/linux` 下的场景）。

显式设置了 `SQARVO_BACKEND_BIN` 但文件不可用时**不会**回退到其他候选，而是直接报错。
全部候选都找不到时，界面提示设置 `SQARVO_BACKEND_BIN`，或先在 `backend/` 下执行
`cargo build -p sqarvo-backend-service`。

## 环境变量

| 变量 | 作用 |
|---|---|
| `SQARVO_BACKEND_BIN` | 指定后端可执行文件，优先于所有自动查找 |
| `SQARVO_ENDPOINT_FILE` | 覆盖端点描述文件路径（测试/自定义部署） |
| `XDG_CONFIG_HOME` | 配置目录基准。窗口偏好在 `sqarvo/Sqarvo/window.json`，共享连接档案在 `sqarvo/connections.json`，后者由伴生后端管理。 |
| `SQARVO_RESULT_ROW_LIMIT` | 结果集行数上限（默认 500000；正整数，非法值回默认并打印警告） |
| `SQARVO_RESULT_BYTES_LIMIT` | 结果集估算字节上限（默认 512 MiB；同上） |

`SQARVO_ENDPOINT_FILE` 的约束：后端也认这个变量（优先级低于显式的 `--endpoint-file`），
该变量只覆盖端点文件。本前端通过 `--endpoint-file` 把端点路径传给后端，同时把
**子进程**的 `XDG_RUNTIME_DIR` 设为 `<runtime_root>`，让后端把 socket 与端点写到同一目录；因此覆盖路径必须保持
`<runtime_root>/sqarvo/backend-endpoint.json` 布局，不符合该布局时前端直接报错说明原因，
而不是空等超时。

## SQLite 连接

连接表单打开已有的 SQLite 文件。创建新库时，先用 `sqlite3` 初始化数据库文件，再在表单中选择该文件。
使用 `:memory:` 时须关闭只读开关。详见 [SQLite 只读连接](../../docs/database/sqlite.md#只读连接read_only)。

## 实现导航

| 位置 | 职责 |
|---|---|
| `src/main.rs`、`src/ui.rs`、`src/shell.rs` | 应用动作、窗口、事件泵、工作区外壳 |
| `src/backend/`、`src/proto.rs` | 伴生进程监管、带认证的 gRPC 客户端和后台命令队列。生成绑定位于 `OUT_DIR` |
| `src/config.rs`、`src/window_state.rs` | 通过 gRPC 使用[共享连接档案](../../docs/api/connection-profiles.md)，以及本地窗口偏好 |
| `src/dialog.rs`、`src/driver_form.rs` | 连接表单、驱动字段集和输入预校验 |
| `src/sql_editor/`、`src/sql_page/`、`src/results/` | 原生编辑器、查询页及虚拟化结果网格。执行与资源释放见[结果读取生命周期](../../docs/architecture/sql-result-lifecycle.md) |
| `src/tree.rs`、`src/browse_view.rs`、`src/inspector.rs` | 对象树、Objects 页面与 Inspector |
| `src/data_page/`、`src/table_data/`、`src/result_edit.rs` | 表数据页、编辑草稿及可编辑结果 |
| `src/table_design/`、`src/schema_settlement.rs` | 结构草稿与保存结算，协议见 [SchemaService](../../docs/api/schema-service.md) |
| `src/layout.rs`、`src/theme.rs`、`src/l10n.rs` | 布局、主题及共享文案。规格见[工作区模型](../../docs/ui-specification/workspace-model.md)、[metrics](../../docs/ui-specification/metrics.toml) 与[文案目录](../../l10n/README.md) |

GTK 主线程处理控件和状态更新。后台 worker 处理 gRPC、端点检查以及伴生进程生命周期。
凭据和退出清理遵循 [安全策略](../../SECURITY.md) 与 [本地 IPC](../../docs/architecture/local-ipc.md)。

## SQL 文件

在「文件」菜单中选择「打开 SQL 文件…」可把内容载入新编辑器。
选择「运行 SQL 文件…」前先选中目标库，也可从库行右键直接启动。确认框显示文件与连接、数据库，
并说明已有语句可能生效。脚本在独立查询会话中执行，派发前由后端复核档案修订及实际默认库。
脚本派发完成后可继续修改共享档案。脚本沿用数据库原生事务语义，默认遇错停止；
执行进度、错误和取消状态在 Messages 中查看。脚本产生的结果行会逐行丢弃。在执行回执到达前停止时会关闭脚本会话并回滚该会话未提交的事务。
取消、断线或结果回执丢失时，已提交的写入可能仍然生效。
核对数据库状态后再决定是否重试。

支持本机 UTF-8 `.sql` 文件（允许 UTF-8 BOM，最大 1 MiB）。按当前驱动执行原生 SQL。
MariaDB 客户端的 `DELIMITER`、`SOURCE`、SQLite 命令行的点命令及其他客户端脚本格式不受支持。
可在兼容目标库运行 Sqarvo 的单表 SQL 转储，范围以导出的表定义和数据为准。
原脚本的限定名称或切换库语句仍使用数据库原生语义。

## 验证

从仓库根目录通过 [Linux UI 隔离入口](../../tests/ui/linux/README.md#命令) 运行界面功能用例。

| 验证范围 | 用例入口 |
|---|---|
| SQLite SQL 执行 | [`test_03_sql.py`](../../tests/ui/linux/test_03_sql.py) |
| MariaDB 查询目标和表数据事务 | [`mariadb_catalog_probe.py`](../../tests/ui/linux/mariadb_catalog_probe.py)，夹具准备见[隔离入口说明](../../tests/ui/linux/README.md#命令) |
| 对象树、DDL 与插入 | [对象树](../../tests/ui/linux/test_04_tree.py)、[DDL 警告探针](../../tests/ui/linux/ddl_warning_probe.py)、[插入编辑器](../../tests/ui/linux/test_10_data_page_insert_editor.py)和[插入回滚](../../tests/ui/linux/test_12_data_page_insert_rollback_banner.py) |
| 整表导出 | [SQLite 场景](../../tests/ui/linux/test_47_whole_table_export.py)与 [MariaDB 探针](../../tests/ui/linux/q1_mariadb_export_probe.py)，夹具准备见[整表在线导出](../../tests/ui/linux/README.md#整表在线导出) |

### 基准与历史证据

- SQL 查询基准的历史结果见 [v0.2 debug 性能基准](../../docs/releases/v0.2.md#性能基准)和
  [v0.2.2 release 性能实测](../../docs/releases/v0.2.2.md#性能实测release-构建)。
  历史脚本 [`bench.sh`](scripts/bench.sh) 需要已构建的伴生后端和专用 MariaDB 测试库，
  会按进程名终止应用和后端，并删除 Sqarvo 运行时目录。宿主桌面上勿执行该脚本。
- 10 万行导出使用[无界面 Rust 基准](src/export.rs)。在 `frontend/linux` 执行
  `cargo test --locked export_100k_benchmark -- --ignored --nocapture`。
  基线历史记录为 0.418 秒、峰值 RSS 增量 824 KiB，行按需生成。
- 旧版 SQL 的 `--qa-sql-file` / `--qa-execute`、对象树与 DDL、插入与隔离级别、表数据编辑
  以及 10 万行导出记录，可用
  `git show 1780409188ef9382fcd39efb48c35bc4067ae7a7:frontend/linux/README.md` 查阅。
  这些记录对应各自的历史版本，当前交互验收使用上表的隔离用例。

## README 展示图

从仓库根目录构建当前前后端，然后以普通用户启动 [演示环境](../../scripts/readme-demo.py)。
运行依赖 MariaDB 服务端及客户端工具、Xvfb、Openbox、xauth、xdpyinfo、xprop、D-Bus、
AT-SPI、GNOME Keyring、Python 3 和系统 Python 的 GI/Secret 1.0 绑定。

```bash
(cd backend && cargo build --locked -p sqarvo-backend-service --bin sqarvo-backend)
(cd frontend/linux && cargo build --locked)
/usr/bin/python3 scripts/readme-demo.py --icon-theme Yaru-dark
```

脚本在独立的临时 HOME 和 XDG 目录中生成 MariaDB 与 SQLite 数据、三份连接档案和凭据。
`--icon-theme` 在该会话中使用指定的系统图标主题，本组截图使用 Ubuntu 的 Yaru-dark。
MariaDB 只在随机回环端口接受连接，管理操作通过私有 Unix Socket 执行。
`--mariadb-basedir` 和 `--mariadb-libdir` 可指定解包的 MariaDB。
`--print-seed-sql` 只输出固定种子 SQL，适合检验生成结果。关闭 Sqarvo 或在脚本前台按
Ctrl+C 会停止隔离会话并删除其临时目录。

README 使用浅色和深色的两种场景。数据表图展示合成订单和 Inspector，SQL 图展示编辑器和查询结果。
使用 `--wayland-capture` 时，脚本在私有 GNOME Wayland 会话中使用 GTK 自身的窗口渲染取图，
保留窗口圆角。该选项需要 `gnome-shell`。普通 `--capture` 仍可通过私有 Xvfb 会话运行。

```bash
for theme in light dark; do
  suffix=
  [[ "$theme" == dark ]] && suffix=-dark
  /usr/bin/python3 scripts/readme-demo.py --wayland-capture --theme "$theme" --view table \
    --icon-theme Yaru-dark --capture "docs/assets/screenshots/linux-main-window${suffix}.png"
  /usr/bin/python3 scripts/readme-demo.py --wayland-capture --theme "$theme" --view query \
    --icon-theme Yaru-dark --capture "docs/assets/screenshots/linux-sql-query${suffix}.png"
done
```

为候选版本取图时，用 `--desktop` 和 `--backend` 选择同次候选构建的两个程序。
