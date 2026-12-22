# Arch x86_64 候选验收与人工投递

目前仅验证方案，尚无正式支持承诺。衍生版只考虑社区兼容。首发只准备
`sqarvo-bin`，不发布 `sqarvo` 或 `sqarvo-git`。CI 不接触 AUR 写入密钥。

## L1 本地候选

在临时 Arch x86_64 环境中，以普通用户使用 `base-devel`、`python`、`devtools`，
另安装模板所列运行依赖。检出与候选相同的干净提交。将 tar 和 .sha256 放在
`dist/`，从独立审核的候选清单取得 `ACCEPTED_SHA256` 和完整 `COMMIT`。
以下命令从仓库根执行，使用新目录。生成器本身不下载或推送。

```bash
set -euo pipefail
version=$(cat VERSION)
name="sqarvo-$version-linux-x86_64"
file="$PWD/dist/$name.tar.gz"
[[ "$(sha256sum < "$file")" == "$ACCEPTED_SHA256  -" ]]
packaging/linux/verify-tar.sh "$file" "$version" "$COMMIT"
packaging/linux/arch/generate.sh "$file" "$ACCEPTED_SHA256" dist/aur
cp "$file" dist/aur/
(
  cd dist/aur
  sha256sum -c SHA256SUMS
  makepkg --printsrcinfo | cmp - .SRCINFO
  makepkg --verifysource
  makepkg --cleanbuild
  pacman -Qip ./*.pkg.tar.zst
  pacman -Qlp ./*.pkg.tar.zst
)
```

已有版本时第 4 个参数传上次已发布包装的目录，内含 PKGBUILD 和 .SRCINFO。
只改包装时必须保持原始摘要，pkgrel 递增，产品版本更新则回到 1。
核对 `vercmp 新pkgver-pkgrel 旧pkgver-pkgrel` 输出为 1，保存实际输出和
`review.diff`。首版可用相同 tar 及第 4 参数 `dist/aur` 再生成一份测试包装，
模拟 1 升 2，记录为模拟，勿将 2 当成首发版本。

[快速工作流](../../../.github/workflows/arch.yml) 在容器中检查运行库、符号、
MCP、IPC、安装清单、模拟升级和卸载。另用独立干净 chroot 验证依赖完整性。
例如在一次性 Arch 主机上选磁盘新目录 `CHROOT`，依次执行以下命令。

```bash
mkdir "$CHROOT"
sudo mkarchroot "$CHROOT/root" base-devel
mkdir dist/clean
cp dist/aur/{PKGBUILD,.SRCINFO} "$file" dist/clean/
(cd dist/clean && makechrootpkg -c -r "$CHROOT")
```

在另一台干净的测试机或临时 VM 用 `pacman -U` 安装 chroot 的包，核对实际依赖。
用 `packaging/linux/arch/check-installed.sh "$COMMIT" 1 解压后的版本根目录`
检查三程序和公共文件，按实际 pkgrel 调整参数。用 `pacman -R sqarvo-bin` 测试
卸载，核对包文件移除和临时用户数据保留。保留系统版本、库清单、命令和摘要。

## L2 / L3

只用合成数据和临时配置。验证应用与同目录后端启动、IPC 权限与退出清理、
SQLite 读写与 SQL、MariaDB、MySQL、PostgreSQL、MCP stdio 及缺少微软驱动时
SQL Server 报 `sqlserver.odbc_missing` 且其他库可用。Arch 上 SQL Server 仅尽力兼容。
桌面自动化遵循 [Linux 隔离入口](../../../tests/ui/linux/README.md)。

在临时 GNOME Wayland VM 分项记录 A01 菜单、A02 图标与窗口身份、A03 双击 SQLite、
A04 拖入、A05 临时凭据恢复、A06 明暗主题、A07 导出、A08 升级、A09 配置保留、
A10 外部 MCP 客户端。视觉人工确认。缺少 VM 或服务时写明阻塞项和复验条件。
不得从容器结果推断桌面通过。

## 经授权后的正式复验

1. 先查 AUR 包名及重复项目。确认正式 Release 已公开，按上级文档回读
   `https://github.com/jacketzc/Sqarvo/releases/download/v<VERSION>/sqarvo-<VERSION>-linux-x86_64.tar.gz`，
   核对来源证明和已验收摘要。任何字节变化都暂停投递，重新验收。
2. 用回读文件和原验收摘要在新目录重复 L1，检查 .SRCINFO、来源 URL、差异和摘要，
   确认三个程序无二次 strip，同版本 provides、conflicts 正确，不设 replaces。
3. 单独取得投递授权后，由维护者人工投递 PKGBUILD 和 .SRCINFO。只在公开包回装、
   版本、摘要与桌面检查通过后展示安装入口。失败暂停该渠道，保留其余合格资产。
