#!/usr/bin/env bash
# 构建 Linux .deb 安装包（Debian / Ubuntu，GTK4 + libadwaita 前端 + 本地后端）。
#
# 用法：
#   packaging/linux/build-deb.sh              # 先 cargo build --release，再打包
#   BUILD=0 packaging/linux/build-deb.sh      # 复用已有 release 二进制，只打包
#
# 产品版本来自仓库根 VERSION。SQARVO_BUILD_VERSION 为该版本或其 Nightly，
# 同时传给 Cargo 和 .deb；兼容旧的 VERSION 环境变量。
# 打包只接受干净工作树及由其 HEAD 构建的二进制。
#
# 产物：dist/sqarvo_<VERSION>_<ARCH>.deb
#
# 安装布局（与 packaging/linux/README.md 一致）：
#   /usr/bin/sqarvo-desktop
#   /usr/bin/sqarvo-mcp                  （可由后端监督启动，也支持独立 stdio）
#   /usr/bin/sqarvo-backend              （前端在同目录找到它，无需 SQARVO_BACKEND_BIN）
#   /usr/share/applications/io.sqarvo.Sqarvo.desktop
#   /usr/share/icons/hicolor/scalable/apps/io.sqarvo.Sqarvo.svg
set -euo pipefail

# shellcheck source=packaging/linux/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"
[[ "$ARCH" =~ ^[a-z0-9][a-z0-9-]*$ ]] || die "无效的 Debian 架构"

command -v dpkg-deb >/dev/null || die "缺少 dpkg-deb（apt install dpkg）"
command -v dpkg-shlibdeps >/dev/null || die "缺少 dpkg-shlibdeps（apt install dpkg-dev）"
command -v readelf >/dev/null || die "缺少 readelf（apt install binutils）"

make_work_dir
PKG="$WORK/pkg"
prepare_payload "$PKG/usr"
mkdir -p "$PKG/DEBIAN" "$PKG/usr/share/doc/sqarvo"
for file in NOTICE THIRD-PARTY-NOTICES; do
  install -m644 "$WORK/$file" "$PKG/usr/share/doc/sqarvo/$file"
done

cat > "$PKG/usr/share/doc/sqarvo/copyright" <<'EOF'
Sqarvo — 开源、轻量的原生数据库客户端
Copyright (c) Sqarvo contributors

Licensed under the Apache License, Version 2.0 (the "License");
you may not use this file except in compliance with the License.
You may obtain a copy of the License at

    http://www.apache.org/licenses/LICENSE-2.0

On Debian systems the full text of the Apache-2.0 license is available at
/usr/share/common-licenses/Apache-2.0.

See /usr/share/doc/sqarvo/NOTICE and THIRD-PARTY-NOTICES for dependencies.
EOF
chmod 644 "$PKG/usr/share/doc/sqarvo/copyright"

{
  printf 'sqarvo (%s) unstable; urgency=low\n\n' "$VERSION"
  printf '  * 本地构建的试用包（commit %s）。\n' "$SOURCE_COMMIT"
  printf '\n -- Sqarvo contributors <noreply@sqarvo.invalid>  %s\n' "$(LC_ALL=C date -R)"
} > "$WORK/changelog"
gzip -9n -c "$WORK/changelog" > "$PKG/usr/share/doc/sqarvo/changelog.Debian.gz"
chmod 644 "$PKG/usr/share/doc/sqarvo/changelog.Debian.gz"

step "计算运行时依赖（dpkg-shlibdeps）"
mkdir -p "$WORK/shlibs/debian"
printf 'Source: sqarvo\n\nPackage: sqarvo\nArchitecture: any\n' > "$WORK/shlibs/debian/control"
SHLIBS=$( cd "$WORK/shlibs" && dpkg-shlibdeps -O \
  "$PKG/usr/bin/sqarvo-desktop" "$PKG/usr/bin/sqarvo-backend" "$PKG/usr/bin/sqarvo-mcp" 2>/dev/null \
  | sed -n 's/^shlibs:Depends=//p' )

[ -n "$SHLIBS" ] || die "dpkg-shlibdeps 未给出依赖"
[[ ",$SHLIBS," =~ ,[[:space:]]*libodbc2([[:space:]]|,) ]] \
  || die "dpkg-shlibdeps 未解析出 unixODBC 的 libodbc2 包依赖"

# Raise lower bounds without losing stronger symbol requirements from dpkg-shlibdeps.
DEPS=$SHLIBS
require_library() {
  local package=$1 minimum=$2 detected
  detected=$(tr ',' '\n' <<< "$SHLIBS" | sed -nE "s/^ *$package \(>= ([^)]+)\)$/\1/p")
  if [[ -z "$detected" ]]; then
    tr ',' '\n' <<< "$SHLIBS" | grep -Eq "^ *$package$" || die "缺少 $package"
    DEPS=${DEPS/"$package"/"$package (>= $minimum)"}
  elif dpkg --compare-versions "$detected" lt "$minimum"; then
    DEPS=${DEPS/"$package (>= $detected)"/"$package (>= $minimum)"}
  fi
}
require_library libgtk-4-1 4.16
require_library libadwaita-1-0 1.6
require_library libgtksourceview-5-0 5.0

INSTALLED_SIZE=$(du -sk --exclude=DEBIAN "$PKG" | cut -f1)

# 高对比（无障碍）依赖 `gnome-accessibility-themes` 提供的 HighContrast 主题：
# 应用侧只负责在 `is_high_contrast()` 为真时加强描边与前景（theme.rs 的 Palette::high），
# 完整的黑底白框外观来自系统主题。GNOME 的「高对比」开关只翻转
# `org.gnome.desktop.a11y.interface high-contrast`，不会自己装主题，所以这里用
# Recommends（不是 Depends）：Ubuntu 桌面默认已带，最小安装环境才会由用户补装。
step "写 control"
cat > "$PKG/DEBIAN/control" <<EOF
Package: sqarvo
Version: $VERSION
Section: database
Priority: optional
Architecture: $ARCH
Maintainer: Sqarvo contributors <noreply@sqarvo.invalid>
Installed-Size: $INSTALLED_SIZE
Depends: $DEPS
Recommends: gnome-keyring, gnome-accessibility-themes
Description: 轻量原生数据库客户端（GTK4 + libadwaita）
 Sqarvo is an open-source, lightweight, native desktop database client.
 The Linux frontend uses GTK4, libadwaita and GtkSourceView, and talks to a local
 Rust backend over a Unix domain socket (gRPC).
 .
 本包安装桌面端、伴生后端与 MCP 服务。各数据库的功能范围见版本说明。
 使用 SQL Server 需要独立安装并注册 Microsoft ODBC Driver 18。
EOF

step "打包"
assert_source
mkdir -p "$OUT_DIR"
DEB="$OUT_DIR/sqarvo_${VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group -Zxz --build "$PKG" "$DEB" >/dev/null

printf '\n产物：%s\n' "$DEB"
dpkg-deb -f "$DEB" Package Version Architecture Depends
