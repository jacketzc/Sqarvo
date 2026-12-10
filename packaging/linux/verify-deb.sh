#!/usr/bin/env bash
# Install and verify on a disposable packaging runner.
set -euo pipefail

DEB="$(realpath -e "${1:?expected path to .deb}")"
VERSION="${2:?expected build version}"
ARCH="$(dpkg --print-architecture)"
PACKAGE=sqarvo

die() { printf 'verify-deb: %s\n' "$*" >&2; exit 1; }

[[ "${DEB##*/}" == "${PACKAGE}_${VERSION}_${ARCH}.deb" ]] || die "包文件名与版本或架构不一致"
dpkg-deb -I "$DEB"
dpkg-deb -c "$DEB"
[[ "$(dpkg-deb -f "$DEB" Package)" == "$PACKAGE" ]] || die "包名错误"
[[ "$(dpkg-deb -f "$DEB" Version)" == "$VERSION" ]] || die "包内版本错误"
[[ "$(dpkg-deb -f "$DEB" Architecture)" == "$ARCH" ]] || die "包内架构错误"

sudo apt-get install -y "$DEB"
dpkg -s "$PACKAGE"
[[ "$(dpkg-query -W -f='${Status}\n${Version}\n${Architecture}' "$PACKAGE")" == "install ok installed"$'\n'"$VERSION"$'\n'"$ARCH" ]] \
  || die "包没有按预期版本和架构安装"

FILES="$(dpkg -L "$PACKAGE")"
printf '%s\n' "$FILES"
for bin in /usr/bin/sqarvo-desktop /usr/bin/sqarvo-backend /usr/bin/sqarvo-mcp; do
  grep -Fxq "$bin" <<< "$FILES" && [[ -x "$bin" ]] || die "缺少可执行文件 $bin"
  reported="$(timeout 10 "$bin" --version)" || die "无法读取 $bin 的构建版本"
  [[ "$reported" == "${bin##*/} $VERSION" ]] || die "$bin 的版本错误"
done
DESKTOP=/usr/share/applications/io.sqarvo.Sqarvo.desktop
ICON=/usr/share/icons/hicolor/scalable/apps/io.sqarvo.Sqarvo.svg
for file in "$DESKTOP" "$ICON"; do
  grep -Fxq "$file" <<< "$FILES" && [[ -s "$file" ]] || die "缺少桌面资源 $file"
done
grep -Fxq 'Exec=sqarvo-desktop %F' "$DESKTOP" || die "桌面入口的 Exec 不匹配"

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
