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

ARCH="${ARCH:-amd64}"
BUILD="${BUILD:-1}"

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
OUT_DIR="${OUT_DIR:-$REPO_ROOT/dist}"

FRONTEND_BIN="$REPO_ROOT/frontend/linux/target/release/sqarvo-desktop"
BACKEND_BIN="$REPO_ROOT/backend/target/release/sqarvo-backend"
MCP_BIN="$REPO_ROOT/backend/target/release/sqarvo-mcp"

step() { printf '\n== %s ==\n' "$*"; }
die() { printf 'build-deb: %s\n' "$*" >&2; exit 1; }

# shellcheck source=packaging/linux/version.sh
source "$SCRIPT_DIR/version.sh"
SOURCE_COMMIT="$(checked_source_commit "$REPO_ROOT")" || die "无法确认打包工作树的来源"
if [[ "${SQARVO_EXPECTED_SOURCE_COMMIT-$SOURCE_COMMIT}" != "$SOURCE_COMMIT" ]]; then
  die "期望的来源提交与当前 HEAD 不一致"
fi
PRODUCT_VERSION="$(read_product_version "$REPO_ROOT/VERSION")"
if [[ -n "${SQARVO_BUILD_VERSION:-}" && -n "${VERSION:-}" && "$SQARVO_BUILD_VERSION" != "$VERSION" ]]; then
  die "SQARVO_BUILD_VERSION 与 VERSION 不一致"
fi
VERSION="${SQARVO_BUILD_VERSION-${VERSION:-$PRODUCT_VERSION}}"
valid_build_version "$PRODUCT_VERSION" "$VERSION" || die "构建版本必须为产品版本或其 Nightly"
if [[ "$VERSION" != "$PRODUCT_VERSION" ]]; then
  NIGHTLY_VERSION="$(nightly_build_version "$REPO_ROOT" "$PRODUCT_VERSION" "$SOURCE_COMMIT")"
  [[ "$VERSION" == "$NIGHTLY_VERSION" ]] || die "Nightly 版本后缀与当前来源提交不一致"
fi
export SQARVO_BUILD_VERSION="$VERSION"
export SQARVO_EXPECTED_SOURCE_COMMIT="$SOURCE_COMMIT"
[[ "$ARCH" =~ ^[a-z0-9][a-z0-9-]*$ ]] || die "无效的 Debian 架构"

command -v dpkg-deb >/dev/null || die "缺少 dpkg-deb（apt install dpkg）"
command -v dpkg-shlibdeps >/dev/null || die "缺少 dpkg-shlibdeps（apt install dpkg-dev）"
command -v readelf >/dev/null || die "缺少 readelf（apt install binutils）"

if [ "$BUILD" = "1" ]; then
  step "构建后端（release）"
  ( cd "$REPO_ROOT/backend" && cargo build --locked --release \
      -p sqarvo-backend-service -p sqarvo-mcp \
      --features sqarvo-backend-service/odbc18,sqarvo-mcp/odbc18 )
  step "构建前端（release）"
  ( cd "$REPO_ROOT/frontend/linux" && cargo build --locked --release )
elif [ "$BUILD" = "0" ]; then
  step "跳过构建（BUILD=0）"
else
  die "BUILD 必须为 0 或 1"
fi

WORK=$(mktemp -d "${TMPDIR:-/tmp}/sqarvo-deb.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
PKG="$WORK/pkg"
mkdir -p "$PKG/DEBIAN" \
         "$PKG/usr/bin" \
         "$PKG/usr/share/applications" \
         "$PKG/usr/share/icons/hicolor/scalable/apps" \
         "$PKG/usr/share/doc/sqarvo"

step "安装文件到暂存目录"
for bin in "$FRONTEND_BIN" "$BACKEND_BIN" "$MCP_BIN"; do
  [[ -x "$bin" ]] || die "找不到可执行文件：$bin"
  staged="$PKG/usr/bin/${bin##*/}"
  install -Dm755 "$bin" "$staged"
  verify_program_build_info "$staged" "$VERSION" "$SOURCE_COMMIT" || die "构建来源验收失败，请重新构建"
done
for program in sqarvo-backend sqarvo-mcp; do
  dynamic_section=$(LC_ALL=C readelf -d "$PKG/usr/bin/$program") || die "无法读取 $program 的动态依赖"
  grep -Eq '\(NEEDED\).*\[libodbc\.so\.2\]$' <<< "$dynamic_section" \
    || die "$program 没有实际链接 unixODBC（libodbc.so.2），请启用对应的 odbc18 feature 重建"
done
mkdir -p "$(dirname -- "$PKG$BUILD_INFO_PATH")"
build_info_json "$VERSION" "$SOURCE_COMMIT" > "$PKG$BUILD_INFO_PATH"
chmod 644 "$PKG$BUILD_INFO_PATH"
install -Dm644 "$SCRIPT_DIR/io.sqarvo.Sqarvo.desktop" \
  "$PKG/usr/share/applications/io.sqarvo.Sqarvo.desktop"
install -Dm644 "$SCRIPT_DIR/../../docs/assets/brand/sqarvo-logo.svg" \
  "$PKG/usr/share/icons/hicolor/scalable/apps/io.sqarvo.Sqarvo.svg"

cat > "$PKG/usr/share/doc/sqarvo/copyright" <<'EOF'
Sqarvo — 开源、轻量的原生数据库客户端
Copyright (c) Sqarvo contributors

Licensed under the Apache License, Version 2.0 (the "License");
you may not use this file except in compliance with the License.
You may obtain a copy of the License at

    http://www.apache.org/licenses/LICENSE-2.0

On Debian systems the full text of the Apache-2.0 license is available at
/usr/share/common-licenses/Apache-2.0.

The sourceview5 and sourceview5-sys Rust bindings are MIT licensed.
Upstream: https://gitlab.gnome.org/World/Rust/sourceview5-rs/

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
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

# shlibs 只声明库 ABI 的最低版本；这里按实际编译期要求抬到 GTK 4.16 / libadwaita 1.6
# （见 frontend/linux/README.md「依赖」），其余保持 shlibs 的结果。
DEPS=$(printf '%s' "$SHLIBS" \
  | sed -E 's/libgtk-4-1 \(>= [^)]*\)/libgtk-4-1 (>= 4.16)/; s/libadwaita-1-0 \(>= [^)]*\)/libadwaita-1-0 (>= 1.6)/')
case "$DEPS" in
  *"libgtk-4-1 (>= 4.16)"*) ;;
  *) DEPS="$DEPS, libgtk-4-1 (>= 4.16)" ;;
esac
case "$DEPS" in
  *"libadwaita-1-0 (>= 1.6)"*) ;;
  *) DEPS="$DEPS, libadwaita-1-0 (>= 1.6)" ;;
esac

# GtkSourceView must be in the real ELF dependency set. Keep a stronger
# requirement inferred from linked symbols if the implementation needs one.
SOURCEVIEW_MIN=$(tr ',' '\n' <<< "$SHLIBS" \
  | sed -nE 's/^ *libgtksourceview-5-0 \(>= ([^)]+)\)$/\1/p')
if [ -z "$SOURCEVIEW_MIN" ]; then
  SOURCEVIEW_DEP=$(tr ',' '\n' <<< "$SHLIBS" | sed -nE 's/^ *(libgtksourceview-5-0)$/\1/p')
  [ -n "$SOURCEVIEW_DEP" ] || die "前端没有实际链接 libgtksourceview-5-0"
  DEPS=${DEPS/libgtksourceview-5-0/libgtksourceview-5-0 (>= 5.0)}
elif dpkg --compare-versions "$SOURCEVIEW_MIN" lt 5.0; then
  DEPS=${DEPS/"libgtksourceview-5-0 (>= $SOURCEVIEW_MIN)"/libgtksourceview-5-0 (>= 5.0)}
fi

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
[[ "$(checked_source_commit "$REPO_ROOT")" == "$SOURCE_COMMIT" ]] || die "打包期间工作树或来源提交发生变化"
mkdir -p "$OUT_DIR"
DEB="$OUT_DIR/sqarvo_${VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group -Zxz --build "$PKG" "$DEB" >/dev/null

printf '\n产物：%s\n' "$DEB"
dpkg-deb -f "$DEB" Package Version Architecture Depends
