#!/usr/bin/env bash
# Headless smoke for a trusted package in an isolated runner.
set -euo pipefail
BIN=$(realpath -e "${1:?expected bin directory}")
VERSION=${2:?expected version}
die() { printf 'smoke: %s\n' "$*" >&2; exit 1; }
isolated() {
  exec env -i PATH=/usr/bin:/bin HOME="$RUNTIME" XDG_RUNTIME_DIR="$RUNTIME" \
    XDG_CONFIG_HOME="$RUNTIME/cfg" XDG_DATA_HOME="$RUNTIME/data" "$@"
}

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

isolated "$BIN/sqarvo-backend" > "$RUNTIME/backend.log" 2>&1 &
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

(isolated timeout 15 python3 - "$BIN/sqarvo-mcp" <<'PY'
import json
import subprocess
import sys

with subprocess.Popen([sys.argv[1]], text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as server:
    def send(method, **params):
        print(json.dumps(dict(jsonrpc="2.0", method=method, **params)), file=server.stdin, flush=True)

    send("initialize", id=1, params=dict(protocolVersion="2025-11-25", capabilities={},
                                        clientInfo=dict(name="package-test", version="1")))
    response = json.loads(server.stdout.readline())
    if response.get("id") != 1 or response["result"]["protocolVersion"] != "2025-11-25":
        sys.exit("MCP initialize failed")
    send("notifications/initialized")
    send("tools/list", id=2)
    response = json.loads(server.stdout.readline())
    if response.get("id") != 2 or not isinstance(response["result"]["tools"], list):
        sys.exit("MCP tools/list failed")
    server.stdin.close()
    if server.wait(timeout=5) != 0:
        sys.exit("MCP shutdown failed")
print("MCP stdio initialize + tools/list OK")
PY
)
