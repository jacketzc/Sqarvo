#!/usr/bin/env bash
# Install and verify on a disposable packaging runner.
set -euo pipefail

DEB="$(realpath -e "${1:?expected path to .deb}")"
VERSION="${2:?expected build version}"
SOURCE_COMMIT="${3:?expected source commit}"
ARCH="$(dpkg --print-architecture)"
PACKAGE=sqarvo

die() { printf 'verify-deb: %s\n' "$*" >&2; exit 1; }

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=packaging/linux/version.sh
source "$SCRIPT_DIR/version.sh"
valid_source_commit "$SOURCE_COMMIT" || die "期望的来源提交必须是完整 Git SHA"
EXPECTED_BUILD_INFO="$(build_info_json "$VERSION" "$SOURCE_COMMIT")"

[[ "${DEB##*/}" == "${PACKAGE}_${VERSION}_${ARCH}.deb" ]] || die "包文件名与版本或架构不一致"
dpkg-deb -I "$DEB"
dpkg-deb -c "$DEB"
[[ "$(dpkg-deb -f "$DEB" Package)" == "$PACKAGE" ]] || die "包名错误"
[[ "$(dpkg-deb -f "$DEB" Version)" == "$VERSION" ]] || die "包内版本错误"
[[ "$(dpkg-deb -f "$DEB" Architecture)" == "$ARCH" ]] || die "包内架构错误"
PACKAGE_BUILD_INFO="$(dpkg-deb --fsys-tarfile "$DEB" | tar -xOf - ".$BUILD_INFO_PATH")"
[[ "$PACKAGE_BUILD_INFO" == "$EXPECTED_BUILD_INFO" ]] || die "包内构建来源不匹配"

sudo apt-get install -y "$DEB"
dpkg -s "$PACKAGE"
[[ "$(dpkg-query -W -f='${Status}\n${Version}\n${Architecture}' "$PACKAGE")" == "install ok installed"$'\n'"$VERSION"$'\n'"$ARCH" ]] \
  || die "包没有按预期版本和架构安装"

FILES="$(dpkg -L "$PACKAGE")"
printf '%s\n' "$FILES"
grep -Fxq "$BUILD_INFO_PATH" <<< "$FILES" || die "安装包缺少构建来源文件"
[[ "$(cat "$BUILD_INFO_PATH")" == "$EXPECTED_BUILD_INFO" ]] || die "已安装的构建来源文件不匹配"
for bin in /usr/bin/sqarvo-desktop /usr/bin/sqarvo-backend /usr/bin/sqarvo-mcp; do
  grep -Fxq "$bin" <<< "$FILES" && [[ -x "$bin" ]] || die "缺少可执行文件 $bin"
  verify_program_build_info "$bin" "$VERSION" "$SOURCE_COMMIT" || die "$bin 的构建来源验收失败"
done
printf '已安装三个程序的构建来源：%s\n' "$EXPECTED_BUILD_INFO"
DESKTOP=/usr/share/applications/io.sqarvo.Sqarvo.desktop
ICON=/usr/share/icons/hicolor/scalable/apps/io.sqarvo.Sqarvo.svg
for file in "$DESKTOP" "$ICON"; do
  grep -Fxq "$file" <<< "$FILES" && [[ -s "$file" ]] || die "缺少桌面资源 $file"
done
grep -Fxq 'Exec=sqarvo-desktop %F' "$DESKTOP" || die "桌面入口的 Exec 不匹配"
grep -Fxq 'MimeType=application/vnd.sqlite3;' "$DESKTOP" || die "桌面入口缺少 SQLite MIME 关联"

RUNTIME="$(mktemp -d)"
ENDPOINT="$RUNTIME/sqarvo/backend-endpoint.json"
SOCKET="$RUNTIME/sqarvo/backend.sock"
PID=
cleanup() {
  if [[ -n "$PID" ]]; then
    kill -KILL "$PID" 2>/dev/null || true
    wait "$PID" 2>/dev/null || true
  fi
  rm -rf -- "$RUNTIME"
}
trap cleanup EXIT

XDG_RUNTIME_DIR="$RUNTIME" XDG_CONFIG_HOME="$RUNTIME/cfg" XDG_DATA_HOME="$RUNTIME/data" \
  /usr/bin/sqarvo-backend > "$RUNTIME/backend.log" 2>&1 &
PID=$!
for _ in {1..100}; do
  [[ -s "$ENDPOINT" ]] && break
  sleep 0.1
done
[[ -s "$ENDPOINT" ]] || die "后端 10 秒内未发布端点文件"
[[ "$(stat -c '%a' "$ENDPOINT")" == 600 ]] || die "端点文件权限须为 0600"
[[ -S "$SOCKET" ]] || die "后端未创建 Unix 域套接字"
python3 - "$ENDPOINT" "$VERSION" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as descriptor:
    endpoint = json.load(descriptor)
if endpoint.get("service_version") != sys.argv[2]:
    sys.exit("Installed backend endpoint reports an unexpected service version")
PY

kill -TERM "$PID"
for _ in {1..50}; do
  kill -0 "$PID" 2>/dev/null || break
  sleep 0.1
done
if kill -0 "$PID" 2>/dev/null; then
  die "后端在 SIGTERM 后 5 秒内未退出"
fi
if ! wait "$PID"; then
  PID=
  die "后端异常退出"
fi
PID=
[[ ! -e "$ENDPOINT" && ! -e "$SOCKET" ]] || die "退出后 IPC 文件未清理"
echo "安装校验通过，后端已干净退出并清理 IPC 文件"
