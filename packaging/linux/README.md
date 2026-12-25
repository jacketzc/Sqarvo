# Linux 打包

## 当前内容

- `io.sqarvo.Sqarvo.desktop`：桌面入口通过 `sqarvo-desktop %F` 接收本地文件，使用系统 `application/vnd.sqlite3` MIME 类型关联 SQLite 数据库。
  （由 `frontend/linux` 构建并以同名安装）。
- 图标源文件在 [`docs/assets/brand/sqarvo-logo.svg`](../../docs/assets/brand/sqarvo-logo.svg)，打包时装成 `io.sqarvo.Sqarvo.svg`（与 `.desktop` 的 `Icon=` 对应）。项目自绘，非第三方产品图标。
- `build-deb.sh`：一条命令产出 Debian / Ubuntu 安装包。

## 安装支持

当前 `.deb` 的构建和安装校验目标是 **Ubuntu 26.04 amd64**。下载对应版本的包和同名追加 `.sha256` 的清单。
先独立核对发布来源。摘要仅检查文件一致性，不能确认发布者身份。将版本号替换为实际版本，在下载目录用 Bash 执行。

```bash
version=0.2.3.5.1
(
  set -o pipefail
  pkg="sqarvo_${version}_amd64.deb"
  sha256sum -- "$pkg" | cmp - "$pkg.sha256" || { echo "SHA-256 verification failed" >&2; exit 1; }
  sudo apt install "./$pkg"
)
```

APT 按包里的
`Depends` 解析依赖。Ubuntu 24.04 自带的 GTK 和 libadwaita 低于构建要求。其他发行版、
架构和桌面环境需有各自的安装证据。候选版本状态见 [v0.2.3.5 候选说明](../../docs/releases/v0.2.3.5.md)。

桌面启动器启动 `sqarvo-desktop`，前端从同一目录启动伴生后端。包也提供独立的
`sqarvo-mcp` stdio 入口。保存数据库密码、MCP HTTP 认证和执行 MCP 受控 DDL 均要求
Secret Service 可用并已解锁。受控 DDL 使用它保护本地去重密钥，即使通过 stdio 操作无密码的
SQLite 档案也需要该服务。[MCP 受控 DDL](../../docs/api/mcp-tools.md#v22-controlled-ddl)

## 构建 .deb

```bash
packaging/linux/build-deb.sh            # 先 cargo build --release，再打包
BUILD=0 packaging/linux/build-deb.sh    # 复用版本与完整来源 SHA 均匹配的 release 二进制
```

仓库根 `VERSION` 提供产品版本。Nightly 在此基础上追加当前提交的 UTC 提交时间和
Git 短 SHA。打包前工作树须干净，包括暂存区、已追踪文件和未忽略的新增文件。
三个程序的 `--build-info` 都报告 `build_version` 和完整的 `source_commit`，包内
`/usr/share/sqarvo/build-info.json` 及安装后的程序均须与本次打包的来源匹配。
普通 Cargo 开发构建的来源为 `unknown`。需要预构建可复用的二进制时，在干净工作树
编译两个 workspace 时均设置 `SQARVO_EXPECTED_SOURCE_COMMIT="$(git rev-parse HEAD)"`，
并使用与打包相同的构建版本。

构建依赖 `unixodbc-dev`。打包使用 `binutils` 的 `readelf` 分别确认伴生后端和 MCP 均链接
unixODBC，APT 安装时解析 `libodbc2`。使用 `BUILD=0` 时，在 `backend/` 构建两个程序：

```bash
cargo build --locked --release -p sqarvo-backend-service -p sqarvo-mcp \
  --features sqarvo-backend-service/odbc18,sqarvo-mcp/odbc18
```

随后在 `frontend/linux/` 构建桌面端。Linux 的 MCP HTTP 认证使用桌面会话中已解锁的 Secret Service。

产物 `dist/sqarvo_<VERSION>_<ARCH>.deb`（`dist/` 已在 `.gitignore` 里）。
依赖由 `dpkg-shlibdeps` 从二进制实际链接的库算出，打包时会确认 GtkSourceView 依赖。
包声明 GTK ≥ 4.16、libadwaita ≥ 1.6 和 GtkSourceView ≥ 5.0。链接符号需要更高版本的
GtkSourceView 时，保留该版本要求。

安装：

```bash
sudo apt install ./dist/sqarvo_0.2.3.3_amd64.deb   # 会一并装依赖
```

不装系统级也可以只解包到用户目录试跑（布局相同，前端会在自己所在目录找到后端）：

```bash
dpkg-deb -x dist/sqarvo_0.2.3.3_amd64.deb /tmp/sqarvo-pkg
install -m755 /tmp/sqarvo-pkg/usr/bin/sqarvo-* ~/.local/bin/
```

## 手动运行的 x86_64 压缩包

`packaging/linux/build-tar.sh` 单独构建，`BUILD=0` 复用已验证的 release 三程序。
同时生成两种格式时，可从仓库根执行一次共用构建，再独立执行两条打包命令。
须使用新暂存目录。工作树、产品版本、来源和锁文件规则与 DEB 一致。

```bash
mkdir -p dist
stage="$PWD/dist/stage"
packaging/linux/stage.sh "$stage"
BUILD=0 SQARVO_STAGE_DIR="$stage" packaging/linux/build-deb.sh
BUILD=0 SQARVO_STAGE_DIR="$stage" packaging/linux/build-tar.sh
```

`SQARVO_STAGE_DIR` 默认未设置，仅本次进程有效，限可信暂存输入，配合 `BUILD=0`
使用。两种格式均重新校验公共文件及程序来源。暂存目录中的 `payload.sha256`
覆盖七个公共文件，`abi.log` 记录 ELF、实际动态库与版本符号。打包使用 Bash、
Python 3.11+、binutils、GNU tar/coreutils、gzip，DEB 另需 dpkg-dev。
`packaging/linux/test-packaging.sh` 在 Ubuntu 上以合成 ELF 和元数据离线测试，
不调用 Cargo 或安装程序。生成的测试包不用于分发。

压缩包和同名 `.sha256` 在 `dist/`。下载正式资产时先核对下文的来源和摘要。
在下载目录用 Bash 执行，替换示例版本号。目标已存在时换一个新的目录名，并相应调整启动路径。

```bash
version=0.2.3.5.1
(
  set -o pipefail
  pkg="sqarvo-${version}-linux-x86_64.tar.gz"
  sha256sum -- "$pkg" | cmp - "$pkg.sha256" || { echo "SHA-256 verification failed" >&2; exit 1; }
  dest="Sqarvo-${version}-portable"
  mkdir -- "$dest" || { echo "Choose a new destination directory" >&2; exit 1; }
  tar -xzf "$pkg" -C "$dest"
)
```

解压成功后，从下载目录运行 `env -u SQARVO_BACKEND_BIN "./Sqarvo-${version}-portable/sqarvo-${version}-linux-x86_64/bin/sqarvo-desktop"`。

根目录包含 README、LICENSE、THIRD-PARTY-NOTICES，bin 和 share 对应下列
DEB 布局去掉 /usr 前缀，不含 Debian 专用文档。MCP 可直接用 `bin/sqarvo-mcp`
启动 stdio。依赖兼容的系统 glibc、GTK、libadwaita、GtkSourceView、unixODBC
和桌面 Secret Service，详见包内 README。SQLite 已内置，微软驱动需另装。
手动集成时将绝对 bin 目录和 share 目录分别置于桌面会话 PATH 和 XDG_DATA_DIRS
前端，保留原值后重新登录。不要同时注册两个相同 ID 的入口。切换版本前退出已有实例，
复核单实例和同目录后端选择。卸载只撤回环境改动和解压目录，不清除档案、凭据、
MCP 授权、查询、界面设置和日志。回退仅限已验证兼容的版本。

[Arch 验收及人工投递](arch/README.md) 单独记录。当前 Ubuntu 目标不变。
Arch x86_64 待独立验收，其他架构和发行版未验证。

## SQL Server 客户端

在 Ubuntu 26.04 amd64 上，`libodbc2` 提供 unixODBC 运行库。连接 SQL Server 还需要由用户独立安装
Microsoft 的 `msodbcsql18`。按发行版配置官方软件源，在安装时审阅 Microsoft 的许可条款。
Sqarvo 安装包仅携带 Sqarvo 程序。[Microsoft 官方安装说明](https://learn.microsoft.com/en-us/sql/connect/odbc/linux-mac/installing-the-microsoft-odbc-driver-for-sql-server)

可用 `odbcinst -q -d` 检查是否列出 `[ODBC Driver 18 for SQL Server]`。如果系统缺少
`odbcinst` 命令，可以从发行版安装同名软件包。驱动未注册或动态库无法加载时，Sqarvo 返回
`sqlserver.odbc_missing`。用 `odbcinst -j` 查找当前注册配置，确认注册项和驱动文件均可读取。
MariaDB、SQLite、MySQL 和 PostgreSQL 可独立连接。[Microsoft unixODBC 排查说明](https://learn.microsoft.com/en-us/sql/connect/odbc/linux-mac/frequently-asked-questions-faq-for-odbc-linux)

## 安装布局

```text
/usr/bin/sqarvo-desktop
/usr/bin/sqarvo-backend
/usr/bin/sqarvo-mcp
/usr/share/applications/io.sqarvo.Sqarvo.desktop
/usr/share/icons/hicolor/scalable/apps/io.sqarvo.Sqarvo.svg
/usr/share/metainfo/io.sqarvo.Sqarvo.metainfo.xml
/usr/share/sqarvo/build-info.json
/usr/share/doc/sqarvo/{copyright,changelog.Debian.gz,NOTICE,THIRD-PARTY-NOTICES}
```

## CI（`.github/workflows/packaging.yml`）

作业名 **`打包（Linux .deb）` / `Linux .deb 打包与安装校验`**（作业 id `deb`），
`runs-on: ubuntu-26.04`（与 `ci.yml` 的前端作业同因：GTK ≥ 4.16、libadwaita ≥ 1.6、GtkSourceView ≥ 5.0）。

触发条件：

| 事件 | 条件 |
|---|---|
| `push` | 分支 `main` 先经过变更范围检查，仅官网、普通文档及检查脚本可跳过，Logo、metrics.toml、docs/licenses.md 或混合代码变更须构建；标签 `v*` 一律打包 |
| `workflow_dispatch` | 手动触发 |

**不在 `pull_request` 上跑**：release 构建两个 workspace 各一次，约 5 分钟；PR 阶段的编译
与测试已由 `ci.yml` 的 `后端（Linux）` / `前端（Linux）` 覆盖，这个作业要验证的是
「打包脚本 + 安装布局 + 装完能跑」。改动打包脚本的 PR 请用 `workflow_dispatch` 手动跑一次。

Stable 和 Nightly 都调用 [Linux .deb 构建与验收工作流](../../.github/workflows/linux-deb.yml)。
工作流在 Ubuntu 26.04 amd64 上安装并校验开发库，通过仓库脚本构建三个 Release 程序，
然后校验包元数据、完整来源、文件清单及 SHA-256。实际 APT 安装后核对三个程序的版本、来源和桌面入口，
并验证伴生后端发布私有 IPC 端点及正常退出后的清理。GUI 功能使用仓库的 Linux 隔离测试入口单独验收。

普通构建和 Stable 共用一次编译及暂存，DEB 与 tar 分别在新 runner 恢复同一份
已校验输入，单独打包和验收。DEB 执行低版本 control 夹具模拟升级与卸载，tar
在两个新目录含空格路径验证解压、程序来源、IPC 和 MCP。真实旧版升级、配置保留、
桌面关联和单实例仍需在隔离环境独立验收。tar 通过后触发 Arch 快速检查。
公共门禁或来源失败阻止全部相关正式资产，DEB 故障仅阻止 DEB，tar 故障同时阻止
Arch，Arch 失败只暂停 Arch。单渠道失败时按各自工件、证明和验收记录核实。
设计依据见 [ADR 0057](../../docs/decisions/0057-linux-distribution.md)。

### Stable 候选与正式发布

1. 维护者确认候选提交并按授权创建对应的版本标签。标签名必须为 `v` 加根 `VERSION`。
   工作流单独获取远端标签引用并核对其对象 ID，解析后的提交必须与检出提交一致。触发事件的 SHA
   必须等于该提交或远端标签对象 ID。候选清单的 `tag_object` 记录远端对象 ID，注解标签保留其标签对象 ID。
2. 标签构建必须找到 `docs/releases/<标签>.md`，并成功运行
   `scripts/check-ui-sync.sh release-check --release <标签> --full`。门禁失败会阻止生成 Stable 产物。
3. 下载该标签工作流的 `sqarvo-deb-<标签>` 和 `sqarvo-tar-<标签>` Artifact 到独立目录。核对 `candidate.txt` 中的标签对象、
   完整提交号、产品版本、构建版本和运行编号，并校验其中的包、发布说明、门禁日志和安装日志摘要。
   从各自 Artifact 目录使用下方 Bash 命令校验包字节，`NAME` 按正式版本和渠道确定。展开文件清单 `payload.sha256` 仅在解压后的包根目录或 DEB 解包的 usr 目录校验。
4. 维护者验收相同提交及产物后，按正式发布授权使用已有标签、验证过的包、校验文件及发布说明创建 Release。
   发布前再次核对远端标签对象和解析后的提交与验收清单一致。发布完成后回读标签指向、Release 资产名与下载内容摘要。
   构建工作流对合格标签包生成 GitHub Artifact Attestations，无 Release 写权限。

对照两份 `candidate.txt`，各字段必须唯一，标签对象和提交分别对应远端 ref 和剥离后的 commit。

- `run_id`、`run_attempt` 记录公共构建。核对 `linux-stage-<run_id>-<run_attempt>` 和构建日志，比较两渠道的 `payload.sha256` 与 `abi.log`，确认公共载荷相同。
- `channel` 为 `deb` 或 `tar`。`verification_run_id`、`verification_run_attempt` 记录该渠道通过验收的运行和轮次，分别核对对应作业、包摘要和 `install-check.log`。
- 例如首次构建后仅重跑 DEB，复用原载荷时两个清单的 `run_attempt` 都是 1，DEB 的 `verification_run_attempt` 为 2，tar 仍为 1。普通分支和 Nightly 不生成标签候选清单。

发布前及正式发布后对固定版本 URL 的回读
均验证来源，禁止覆盖已发布同名资产。以下命令从候选目录执行，NAME 为该包文件名，
TAG 和 COMMIT 来自独立审核过的标签和完整 SHA。回读步骤仅适用于已获授权的正式发布。

```bash
set -euo pipefail
sha256sum -c candidate.txt
sha256sum -- "$NAME" | cmp - "$NAME.sha256"
verify_origin() {
  gh attestation verify "$1" --repo jacketzc/Sqarvo \
    --signer-workflow jacketzc/Sqarvo/.github/workflows/packaging.yml \
    --source-ref "refs/tags/$TAG" --source-digest "$COMMIT"
}
verify_origin "$NAME"
mkdir readback
for asset in "$NAME" "$NAME.sha256"; do
  curl --fail --location --proto '=https' --proto-redir '=https' \
    "https://github.com/jacketzc/Sqarvo/releases/download/$TAG/$asset" -o "readback/$asset"
  cmp "$asset" "readback/$asset"
done
(cd readback && sha256sum -- "$NAME" | cmp - "$NAME.sha256")
verify_origin "readback/$NAME"
```

先用本地候选验收 Arch，公开后只用回读匹配的 tar 重新生成最终包装并复验。
按开发、候选、上线分别记录结果，未经授权不创建标签、发布或投递。

产品版本取自仓库根 `VERSION`。三程序对外报告构建版本，Stable 与产品版本相同，
Nightly 含提交时间和短 SHA。Cargo crate 内部版本、gRPC 主协议版本及 MCP 协议日期各自演进。
Stable 候选的完整提交号和结果见 Artifact 的 `candidate.txt`。

## Nightly（`.github/workflows/nightly.yml`）

每天 10:00 北京时间（UTC 02:00，cron `0 2 * * *`）从 `main` 最新提交构建
Linux amd64 `.deb`，通过全部验证后发布/刷新到固定的 **pre-release**
（tag `nightly`，名称 `Sqarvo Nightly`）；也支持 `workflow_dispatch` 手动触发
（带 `force_republish` 布尔输入）。工作流只监听 `schedule` 与 `workflow_dispatch`，
不挂 push/PR/tags；`ci.yml`、`packaging.yml` 与正式发版互不影响。整个工作流一个
concurrency 组串行执行（不取消在跑的构建），发布环节不会并发竞态。

Nightly 与普通打包均调用 `linux-deb.yml`。Nightly 在共用验收中增加版本排序断言，
打包脚本还会核对版本后缀是否由当前来源提交生成。版本和校验文件的规则如下。

1. **版本计算**：`<VERSION 文件基线>~nightly.<main 头提交的 UTC 时间 YYYYMMDDHHMMSS>.<短SHA 7 位>`，
   例如 `0.2.3.3~nightly.20261118020000.abcdef0`。用「提交时间 + 提交号」而不是构建时间：
   同一 commit 重复构建得到同一版本（幂等，发布守卫可判）、同日多个 commit 按提交时间升序、
   跨天按日期升序、同刻并列的 commit 靠短 SHA 后缀保持互不相等。Debian 语义下 `~` 排在
   一切之前，所以 Nightly 严格低于对应正式版 `0.2.3.3`、又高于已发布的 `0.2.3.2`
   （stable 用户可直接升级到 Nightly）。发布前用 `dpkg --compare-versions` 把这五类
   排序断言逐条跑一遍，失败即不发。
2. **SHA-256**：`.deb` 与 `.sha256` 一起生成、一起发布。GitHub 会把 Release 资产文件名
   里的 `~` 转义成 `.`（包内 `Version` 字段不受影响），因此校验文件按**转义后的资产名**
   生成。下载后按实际资产名称逐字节比对单行清单。发布前工作流先比对 hash 值。

发布策略（发布只用内置 `GITHUB_TOKEN` + 预装的 `gh`；构建与门禁作业只读，
写权限仅 `publish` 作业持有且只在 `main` 上运行）：

- 工作流通过固定入口 `releases/tag/nightly` 提供 Nightly。
- 构建验收并上传 `sqarvo-nightly-deb` Artifact 后，`main` 上的门禁检出本次构建的完整提交 SHA，
  以该提交的根 `VERSION` 运行 `scripts/check-ui-sync.sh release-check --full --release v<产品版本>`。
  门禁成功后才进入发布作业。门禁失败时，现有 Release 和 tag 原样保留，本轮 Artifact 仍可下载（保留 14 天）。
- 发布作业先删除已有 Release，再检查并删除遗留的 `nightly` tag，随后用本次 commit
  创建新 Release 并上传产物，创建失败重试一次。
- 两道守卫：`nightly` tag 已指向本次 commit → 幂等跳过（不重复发布相同 commit）；
  已发布 Nightly 的提交时间不比本次旧 → 跳过并保留旧 Nightly（旧构建/重跑的 run
  绝不覆盖新 Nightly）。`force_republish` 只越过这两道守卫，仍须通过发版门禁。
- 发布后**回读断言**：Release 存在且为 pre-release、资产恰好是 `.deb` + `.sha256`
  两个、tag `nightly` 指向本次构建的 commit；任一不符作业失败。
- 失败恢复：本 run 的 `sqarvo-nightly-deb` artifact（14 天保留）就是完整产物。若门禁已通过，
  但发布时删旧成功、建新失败（日志有明确 `::error::` 提示），下载 artifact 后手工恢复，
  或直接对该 commit 重跑一次 workflow_dispatch：

  ```bash
  gh release create nightly sqarvo_<version>_amd64.deb sqarvo_<version>_amd64.deb.sha256 \
    --repo jacketzc/Sqarvo --target <commit-sha> --title "Sqarvo Nightly" \
    --prerelease --notes-file notes.md
  ```

Release 说明由工作流自动生成：构建时间（UTC）、commit 链接、Debian 包版本、
支持平台、SHA-256、安装命令、实验性提示与 Issue 入口；不做自动 changelog。

本地自检（2026-11-18）：`nightly.yml` PyYAML 6.0.3 解析通过，触发键/作业/权限结构如预期，
全部 `run:` 块 `bash -n` 通过；版本公式与「五类排序断言」在本机 `dpkg --compare-versions`
全部通过；`VERSION=0.2.3.3~nightly.20261118094549.eb5c4e1 BUILD=0 packaging/linux/build-deb.sh`
实际产出 `.deb`（元数据 `Package/Version/Architecture/Depends` 正确），`dpkg-deb -x` 解包后用
包内 `sqarvo-backend` 跑通与 CI 同款的启动冒烟（端点 0600 / 套接字 0600 / SIGTERM 后清理），
`sha256sum -c` 匹配；发布步骤的 `notes.md` 模板经离线渲染核对。

历史远端发布 run `44283050136` 未通过完整发布校验。GitHub 将资产文件名中的 `~` 改写为
`.`，旧校验文件仍引用原名。旧发布脚本又因使用了 `gh api` 不支持的 `--quiet` 而跳过
tag 删除，新 Release 挂到了旧 tag。提交 `2b75de3` 统一了下载资产名称与校验文件，
`3625561` 修正了 tag 存在性检查。修复后的完整远端发布链和最终候选仍需各自的验证记录。
[Nightly 工作流](../../.github/workflows/nightly.yml)

## 本地验证记录（2026-11-06，Ubuntu 26.04）

环境：Ubuntu 26.04（resolute）、GTK 4.22.4、libadwaita 1.9.1、cargo 1.99.1、16 核 / 24 GiB，
基线 `main` fee2c34。

### 构建与包内容

```bash
CARGO_BUILD_JOBS=8 BUILD=1 packaging/linux/build-deb.sh   # 退出码 0
```

- 产物：`dist/sqarvo_0.2.2_amd64.deb`，6,212,836 字节（约 5.9 MiB），
  sha256 `3cc9cb410762b8134fea95f2b837bd4faa863f87e63781f2bf4463eb61cee64d`；
- `dpkg-deb -I` 关键字段：`Package: sqarvo`、`Version: 0.2.2`、`Architecture: amd64`、
  `Installed-Size: 25188`、
  `Depends: libadwaita-1-0 (>= 1.6), libc6 (>= 2.39), libgcc-s1 (>= 4.2), libglib2.0-0t64 (>= 2.54.0), libgraphene-1.0-0 (>= 1.5.4), libgtk-4-1 (>= 4.16)`、
  `Recommends: gnome-keyring`；
- `dpkg-deb -c`：`/usr/bin/sqarvo-backend`（19,359,728 字节）、`/usr/bin/sqarvo-desktop`
  （6,367,248 字节）均为 `root/root 0755`，另有 `.desktop`、SVG 图标与
  `usr/share/doc/sqarvo/{copyright,changelog.Debian.gz}`。

### 干净前缀安装 + 启动（不装进 `/usr`）

```bash
PREFIX=/tmp/pkg104-root
dpkg-deb -x dist/sqarvo_0.2.2_amd64.deb "$PREFIX"
flock -w 900 /tmp/sqarvo-agent-gui.lock -c '
  env -i \
    PATH=/tmp/pkg104-root/usr/bin:/usr/bin:/bin \
    HOME=/tmp/pkg104-home \
    DISPLAY=:0 WAYLAND_DISPLAY=wayland-0 XDG_RUNTIME_DIR=/run/user/1000 \
    XDG_CONFIG_HOME=/tmp/pkg104-cfg \
    SQARVO_ENDPOINT_FILE=/tmp/pkg104/sqarvo/backend-endpoint.json \
    /tmp/pkg104-root/usr/bin/sqarvo-desktop \
      --screenshot /tmp/pkg104/connected.png --screenshot-delay-ms 4000 \
      --qa-exit-after-ms 6000'
```

`env -i` 只保留这些变量，没有保留 `DBUS_SESSION_BUS_ADDRESS`——于是系统凭据库不可用，
日志里出现 `凭据操作将如实报错：无法与系统凭据服务通信 [credential.unavailable]`；
握手与界面不受影响，这正好顺带验证了「凭据库不可用时不阻塞启动」的降级路径。

三类证据：

- **日志**：`[sqarvo-desktop] 后端已就绪：transport=Unix pid=… protocol=v1 service=0.1.0`、
  `[sqarvo-desktop] 握手完成：后端版本 0.1.0，协议 v1，构建 release`、
  `[bench] t=+438ms state=Connected`、`[qa] 界面截图已写入 /tmp/pkg104/connected.png`；
  截图（1100×720 PNG）显示「已连接」页：后端版本 0.1.0、协议 v1（release 构建）、
  传输方式 Unix 域套接字 `/tmp/pkg104/sqarvo/backend.sock`、已注册驱动 MariaDB / SQLite；
- **权限**：运行时目录 `drwx------`（0700），`backend-endpoint.json` `-rw-------`
  （`mode=600 owner=jack:jack`），`backend.sock` `srw-------`（`mode=600`）；
- **清理**：前端退出码 0；退出后没有引用 `/tmp/pkg104-root` 的进程残留（`pgrep -af
  'sqarvo-(desktop|backend)'` 也无匹配）；`backend.sock` 与 `backend-endpoint.json` 都被删除，
  只留下空的 0700 目录 `/tmp/pkg104/sqarvo`。

### 自检

- `bash -n packaging/linux/build-deb.sh`：通过；
- `.github/workflows/packaging.yml`：用 PyYAML 6.0.3（`python3 -m venv` + `pip install pyyaml`，
  系统 Python 没有 `yaml` 模块）解析通过，触发键/作业/步骤结构如预期；每个 `run:` 块
  `bash -n` 通过；第 10 步的冒烟脚本用**包内的** `sqarvo-backend` 实际执行过一次，
  输出「运行时目录 700 / 端点文件 600 / 套接字 600 / token 打码 / 后端已退出并清理」。
- `actionlint` 未安装，**没有**运行。

## 已知限制

- 本页的历史桌面启动记录来自 Ubuntu 26.04；候选包的构建、安装和启动结果以候选验证为准；
- 没有 Flatpak / AppImage 清单；
- 后端由前端以子进程方式拉起与回收（见 `frontend/linux/README.md`「启动顺序」
  与「退出清理」），包内不含 systemd 单元或 D-Bus 服务；
- Nightly 新旧 Release 交替期间，固定入口可能暂时缺失。创建或回读失败时，先核对实际
  Release、资产和 tag，再根据工作流产物决定恢复方式。当次 run 的 Artifact 保留 14 天；
- 自动化模拟升级只验证包管理流程，真实旧版本升级、配置兼容和桌面行为仍需候选证据；
- 后端退出时删除 socket 与端点文件，但保留运行时目录本身（`$XDG_RUNTIME_DIR/sqarvo/`
  为空目录 0700）——实测行为，不是打包问题。

打包产物必须在目标发行版上实际安装并启动验证后才能标记为可用。

## Ubuntu 26.04 amd64 Snap

在干净的源码提交上，使用同提交的 Linux tar 和同目录的 SHA-256 清单。
构建机需要 snapd、libodbc2、libltdl7 和上述 tar 验证环境。脚本通过
`snap pack` 生成 strict 包，运行时使用 core26、gnome-core26 和 mesa-2604。

```bash
packaging/linux/build-tar.sh
packaging/linux/build-snap.sh local "dist/sqarvo-$(cat VERSION)-linux-x86_64.tar.gz"
```

local 仅供隔离测试。正式输入须从本仓库对应的正式 Release 获取 tar 和清单，
在对应标签提交上运行 `packaging/linux/build-snap.sh release <tar.gz>`。
此模式额外使用支持 attestation 的 GitHub CLI 核验正式 Release 资产摘要、构建工作流、标签和提交。
不要投递本地候选或缺少 Snap 凭据隔离的旧包。

桌面命令为 `sqarvo`，外部 MCP 客户端的 stdio 命令为 `/snap/bin/sqarvo.mcp`。
Snap 和原生版可以同时运行。再次打开 SQLite 文件时，所选版本会复用自己的窗口。
Snap 配置与原生安装分开，密码不会迁移。仅在信任应用访问桌面密钥环时手动执行

```bash
sudo snap connect sqarvo:password-manager-service
```

随后完全退出并重启桌面程序和 MCP 进程，确保密钥环已解锁。
未授权时不能保存密码、使用 MCP HTTP 认证或受控 DDL。SQLite 文件建议放在
主目录的非隐藏可写目录，WAL 需要在同目录创建辅助文件。
未捆绑 Microsoft ODBC Driver 18，此包不提供 SQL Server 支持。
