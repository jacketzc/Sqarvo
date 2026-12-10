"""GTK → management gRPC → real local MCP → SQLite, with an isolated keyring."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import http.client
import json
import os
import signal
from queue import Empty, SimpleQueue
from pathlib import Path
import shutil
import socket
import sqlite3
import subprocess
from threading import Thread
from time import monotonic, time_ns
import uuid

import pytest

import adapter as A
import ops
from ops import expect, step


def read_token():
    # The suite itself runs on the private session bus. Read directly into memory.
    import gi

    gi.require_version("Secret", "1")
    from gi.repository import Secret

    token = Secret.password_lookup_sync(None, {
        "application": "io.sqarvo.Sqarvo",
        "profile": "mcp-http",
        "reference": "sqarvo:conn/c13ba28f-5b41-4d45-b28b-fb7397db84d4",
    }, None)
    expect(bool(token), "隔离密钥环中存在 MCP HTTP 凭据")
    return token


class HttpClient:
    def __init__(self, port, token):
        self.port = port
        self.token = token
        self.session = None
        self.sequence = 0

    def exchange(self, method, body=None, *, headers=None, path="/mcp"):
        connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=10)
        values = {
            "Accept": "application/json, text/event-stream",
            "Content-Type": "application/json",
        }
        if self.token:
            values["Authorization"] = f"Bearer {self.token}"
        if self.session:
            values.update({"Mcp-Session-Id": self.session, "MCP-Protocol-Version": "2025-11-25"})
        values.update(headers or {})
        try:
            connection.request(method, path, json.dumps(body) if body else None, values)
            response = connection.getresponse()
            data = None
            if method == "POST" and response.status == 200:
                if response.headers.get_content_type() == "text/event-stream":
                    for line in response:
                        if line.startswith(b"data:") and line[5:].strip():
                            data = json.loads(line[5:])
                            break
                else:
                    data = json.load(response)
            return response.status, response.headers, data
        finally:
            connection.close()

    def initialize(self, *, wait_for_credentials=False):
        status, headers, body = self.exchange("POST", {
            "jsonrpc": "2.0", "id": 0, "method": "initialize",
            "params": {"protocolVersion": "2025-11-25", "capabilities": {},
                       "clientInfo": {"name": "sqarvo-http-test", "version": "1"}},
        })
        if wait_for_credentials and status == 503:
            return False
        assert status == 200 and body["result"]["protocolVersion"] == "2025-11-25"
        self.session = headers["Mcp-Session-Id"]
        assert self.session
        assert self.exchange("POST", {"jsonrpc": "2.0", "method": "notifications/initialized"})[0] == 202
        return True

    def request(self, method, params=None):
        self.sequence += 1
        return self.exchange("POST", {
            "jsonrpc": "2.0", "id": self.sequence, "method": method, "params": params or {},
        })


def codex_mcp(binary, port, env, tool_call=None):
    # Exercise the actual credential launcher and Codex MCP client without a
    # model request. The client configuration and ephemeral thread are isolated.
    codex_home = Path(env["XDG_CONFIG_HOME"]) / "codex"
    codex_home.mkdir(exist_ok=True)
    env = dict(env, CODEX_HOME=str(codex_home))
    with subprocess.Popen(
        [binary, "http-auth", "launch", "codex", "--app-server", "--port", str(port)],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        text=True, env=env, cwd=env["XDG_DATA_HOME"],
    ) as process:
        messages = SimpleQueue()

        def read_messages():
            for line in process.stdout:
                messages.put(json.loads(line))
            messages.put(None)

        reader = Thread(target=read_messages, daemon=True)
        reader.start()
        next_id = 0

        def invoke(method, params=None):
            nonlocal next_id
            request = {"method": method}
            if params is not None:
                next_id += 1
                request.update(id=next_id, params=params)
            process.stdin.write(json.dumps(request) + "\n")
            process.stdin.flush()
            if params is None:
                return None
            while True:
                try:
                    reply = messages.get(timeout=15)
                except Empty:
                    pytest.fail(f"Codex app-server did not answer {method}")
                assert reply is not None, "Codex app-server stopped"
                if reply.get("id") == next_id:
                    assert "result" in reply, reply
                    return reply["result"]

        invoke("initialize", {"clientInfo": {"name": "sqarvo-ui-test", "version": "1"}})
        invoke("initialized")
        servers = invoke("mcpServerStatus/list", {})["data"]
        entry = next(item for item in servers if item["name"] == "sqarvo")
        assert entry["authStatus"] == "bearerToken"
        assert entry["toolsError"] is None
        result = None
        if tool_call is not None:
            thread = invoke("thread/start", {"ephemeral": True, "sandbox": "read-only"})["thread"]
            result = invoke("mcpServer/tool/call", {
                "threadId": thread["id"],
                "server": "sqarvo",
                "tool": tool_call["name"],
                "arguments": tool_call["arguments"],
            })
        process.stdin.close()
        process.wait(timeout=12)
        reader.join(timeout=2)
    return set(entry["tools"]), result


def managed_child_pid(backend_pid):
    # Tokio may have spawned MCP from any backend runtime thread.
    child_ids = {
        int(pid) for path in Path(f"/proc/{backend_pid}/task").glob("*/children")
        for pid in path.read_text().split()
    }
    [mcp_pid] = [pid for pid in child_ids if Path(f"/proc/{pid}/comm").read_text().strip() == "sqarvo-mcp"]
    return mcp_pid


@pytest.mark.parametrize("entry", ["close", "quit"])
def test_managed_mcp_drains_before_desktop_exit(ui_instance, request, entry):
    """shell.window: close and quit wait responsively for the owned MCP database session."""
    fixture_path = request.config.getoption("--mcp-stop-mariadb-fixture")
    if fixture_path is None:
        pytest.skip("requires the disposable MariaDB and slow-reply proxy fixture")
    fixture = json.loads(Path(fixture_path).read_text())
    mcp = os.environ["SQARVO_MCP_BIN"]
    inst = ui_instance(f"mcp_slow_{entry}")
    config_dir = inst.home / "config" / "sqarvo"
    config_dir.mkdir()
    with socket.socket() as reserve:
        reserve.bind(("127.0.0.1", 0))
        port = reserve.getsockname()[1]
    (config_dir / "mcp-http-port").write_text(f"{port}\n")
    (config_dir / "mcp.json").write_text(json.dumps({"connections": [{
        "alias": "slow_fixture", "driver_id": "mariadb", "host": "127.0.0.1",
        "database": "native_b", "port": int(fixture["proxy_port"]), "tls": "disabled",
        "username": "native_writer", "enabled": True,
    }]}))
    inst.start(autoconnect=True)
    frame = inst.wait_autoconnected()
    endpoint = Path(inst.env["SQARVO_ENDPOINT_FILE"])
    A.wait_until(endpoint.exists, 10, "后端已发布端点")
    backend_pid = json.loads(endpoint.read_text())["pid"]
    for args in (["on", "--yes"], ["read-only", "off", "--yes"]):
        subprocess.run([mcp, "access", *args], env=inst.env, check=True, capture_output=True)

    A.window_action(frame, "win.mcp-management")
    panel = A.wait_dialog(inst.app, "MCP 管理")
    start = A.find_one(panel, role_in=("button",), name="启动 HTTP 服务", timeout=10)
    A.wait_enabled(start, 10)
    A.click(start)
    A.find_one(panel, role_in=("label",), name="HTTP 服务正在运行", timeout=12)
    mcp_pid = managed_child_pid(backend_pid)
    client = HttpClient(port, read_token())
    client.initialize()
    table = f"managed_stop_probe_{entry}"
    operation_bytes = bytearray(uuid.uuid4().bytes)
    operation_bytes[:6] = (time_ns() // 1_000_000).to_bytes(6, "big")
    operation_bytes[6] = (operation_bytes[6] & 0x0F) | 0x70
    op_id = str(uuid.UUID(bytes=bytes(operation_bytes)))
    proxy_log = Path(fixture["proxy_log"])
    with ThreadPoolExecutor(max_workers=1) as executor:
        ddl = executor.submit(client.request, "tools/call", {
            "name": "create_table", "arguments": {
                "connection_alias": "slow_fixture", "database": "native_b", "table": table,
                "operation_id": op_id, "columns": [{"name": "id", "type": "integer"}],
            },
        })
        with step("database_acknowledged_before_exit"):
            A.wait_until(lambda: f"held {table} server OK" in proxy_log.read_text(), 10,
                         "MariaDB 已执行实际 DDL，应答留在代理")
        ops.close_mcp_management(inst.app, panel)
        with step("desktop_waits_responsively_for_owned_database_cleanup"):
            started = monotonic()
            if entry == "close":
                ops.close_window(frame)
            else:
                A.press_keys("Control_L", "q")
            A.find_one(frame, role_in=("label",), name="正在停止后端并清理端点文件…", timeout=5)
            A.wait_until(lambda: monotonic() - started >= 5.25, 8, "超过此前 5 秒后端终止宽限")
            expect(inst.app_alive() and Path(f"/proc/{backend_pid}").exists(),
                   "桌面和后端仍在等待数据库清理")
            expect(Path(f"/proc/{mcp_pid}").exists(), "托管 MCP 仍由后端持有")
            A.find_one(frame, role_in=("label",), name="正在停止后端并清理端点文件…", timeout=1)
            expect(inst.proc.wait(timeout=18) == 0, "清理后桌面正常退出")
            expect(not Path(f"/proc/{mcp_pid}").exists(), "后端已回收 MCP")
            expect(not Path(f"/proc/{backend_pid}").exists(), "桌面已回收后端")
            expect(not endpoint.exists(), "端点描述文件已清理")
            # The HTTP response may have ended with the transport while DDL still drained.
            assert ddl.done()
        with step("independent_database_and_audit_readback"):
            query = f"SELECT COLUMN_NAME FROM information_schema.COLUMNS WHERE TABLE_SCHEMA='native_b' AND TABLE_NAME='{table}'; SELECT IS_FREE_LOCK('sqarvo_managed_ddl_v1');"
            readback = subprocess.check_output(
                [fixture["client"], "--no-defaults", f"--socket={fixture['socket']}", "-N", "-e", query],
                text=True,
            )
            expect(readback.splitlines() == ["id", "1"], "独立连接确认 DDL 已生效且会话锁已释放")
            audit = inst.home / "data" / "sqarvo" / "mcp" / "audit.jsonl"
            records = [json.loads(line) for line in audit.read_text().splitlines()]
            expect(any(row.get("operation_id") == op_id and row.get("ddl_state") == "outcome_unknown"
                       and row.get("execution_phase") == "terminal" for row in records),
                   "退出前已持久化未知 DDL 终态")


@pytest.mark.smoke
def test_managed_mcp_http(ui_instance):
    """注册表组件: shell.menu.mcp, workspace.mcp_management, workspace.mcp_management.service/agent。"""
    if os.environ.get("SQARVO_UI_PRIVATE_MCP_KEYRING") != "1":
        pytest.skip("requires an isolated, unlocked Secret Service test session")
    mcp = os.environ.get("SQARVO_MCP_BIN")
    if not mcp or not shutil.which("codex"):
        pytest.skip("requires the MCP companion and Codex CLI")
    inst = ui_instance("mcp_http")
    inst.start(autoconnect=True)
    frame = inst.wait_autoconnected()
    with socket.socket() as reserve:
        reserve.bind(("127.0.0.1", 0))
        port = reserve.getsockname()[1]
    config = inst.home / "config" / "sqarvo" / "mcp-http-port"

    def open_panel():
        A.window_action(frame, "win.mcp-management")
        return A.wait_dialog(inst.app, "MCP 管理")

    def press(container, name):
        button = A.find_one(container, role_in=("button",), name=name, timeout=10)
        A.wait_enabled(button, 10)
        A.click(button)

    with step("start_managed_http"):
        panel = open_panel()
        A.find_one(panel, role_in=("label",), name="HTTP 服务已停止", timeout=10)
        save = A.find_one(panel, role_in=("button",), name="保存端口", timeout=10)
        copy_url = A.find_one(panel, role_in=("button",), name="复制 MCP 地址", timeout=10)
        expect("sensitive" not in A.states(save), "未修改端口时禁止保存")
        expect("sensitive" not in A.states(copy_url), "停止时禁止复制实际监听地址")
        entry = A.find_one(panel, role_in=("text", "entry"), name="HTTP 端口", timeout=10)
        A.set_text(entry, str(port))
        press(panel, "保存端口")
        A.find_one(panel, role_in=("label",), name=f"http://127.0.0.1:{port}/mcp", timeout=10)
        expect(config.read_text(encoding="ascii").strip() == str(port), "后端保存实际端口")
        press(panel, "启动 HTTP 服务")
        A.find_one(panel, role_in=("label",), name="HTTP 服务正在运行", timeout=15)

    with step("authenticate_and_discover"):
        token = read_token()
        client = HttpClient(port, token)
        anonymous = HttpClient(port, None)
        invalid = HttpClient(port, "0" * 64)
        expect(anonymous.request("tools/list")[0] == 401, "缺失令牌返回 401")
        expect(invalid.request("tools/list")[0] == 401, "错误令牌返回 401")
        expect(client.exchange("POST", headers={"Host": "invalid.example"})[0] == 403,
               "拒绝不匹配的 Host")
        expect(client.exchange("POST", headers={"Origin": "https://invalid.example"})[0] == 403,
               "拒绝其他 Origin")
        other = HttpClient(port, token)
        with ThreadPoolExecutor(max_workers=2) as pool:
            handshakes = [pool.submit(peer.initialize) for peer in (client, other)]
            for handshake in handshakes:
                handshake.result(timeout=10)
        expect(client.session != other.session, "并发客户端使用独立会话")
        expect(other.exchange("DELETE")[0] == 202, "客户端可以关闭自己的会话")
        expect(other.request("tools/list")[0] == 404, "已关闭的会话不可复用")
        expect(client.exchange("GET")[0] == 200, "GET SSE 建立并断开")
        tools = client.request("tools/list")[2]["result"]["tools"]
        tool_names = {tool["name"] for tool in tools}
        expect(len(tools) == len(tool_names) == 27,
               "8 个查询、4 个写入、4 个事务、6 个 DDL 与 5 个结构感知工具",
               sorted(tool_names))
        expect(codex_mcp(mcp, port, inst.env)[0] == tool_names,
               "真实 Codex 经本机凭据启动器读取同一工具清单")
        resources = client.request("resources/list")[2]["result"]["resources"]
        templates = client.request("resources/templates/list")[2]["result"]["resourceTemplates"]
        expect(len(resources) + len(templates) == 4, "四类现有资源")

    with step("copy_agent_configuration"):
        for name, confirmation in [
            ("复制 MCP 地址", "已复制 MCP 地址"),
            ("复制提示词（http方式）", "已复制 Agent 配置提示词"),
            ("复制提示词（stdio方式）", "已复制 stdio 配置提示词"),
        ]:
            press(panel, name)
            A.find_one(panel, role_in=("label",), name=confirmation, timeout=10)

    with step("live_database_authorization"):
        def policy_toggle():
            return next(
                (node for node in A.query(panel, role_in=("toggle button", "switch"), name="MCP 数据访问") if A.action_names(node)),
                None,
            )

        A.click(A.wait_until(policy_toggle, 10, "管理页的 MCP 数据访问开关"))
        press(A.wait_dialog(inst.app, "启用 MCP 数据访问？"), "启用 MCP 数据访问")
        A.find_one(panel, role_in=("label",), name="MCP：仅允许读取", timeout=10)
        readonly = A.find_one(panel, role_in=("toggle button", "switch"), name="MCP 只读", timeout=10)
        A.click(readonly)
        press(A.wait_dialog(inst.app, "关闭 MCP 只读模式？"), "取消")
        A.find_one(panel, role_in=("label",), name="MCP：仅允许读取", timeout=10)
        request = {"name": "execute_readonly_query",
                   "arguments": {"connection_alias": "uitestdb", "sql": "SELECT 42 AS value"}}
        listed = client.request("tools/call", {"name": "list_connections", "arguments": {}})[2]
        request["arguments"]["connection_alias"] = listed["result"]["structuredContent"]["connections"][0]["alias"]
        result = client.request("tools/call", request)[2]["result"]
        expect(not result.get("isError") and "42" in json.dumps(result), "通过 MCP 查询 SQLite")
        _, codex_result = codex_mcp(mcp, port, inst.env, request)
        expect(not codex_result.get("isError") and "42" in json.dumps(codex_result),
               "真实 Codex 客户端通过 HTTP 调用已授权的 SQLite 工具")
        resource = client.request("resources/read", {"uri": "database://connections"})[2]
        expect("result" in resource and resource["result"]["contents"], "通过 HTTP 读取共享连接资源")
        request["arguments"]["sql"] = "DELETE FROM widgets"
        result = client.request("tools/call", request)[2]["result"]
        expect(result["structuredContent"]["error"]["code"] == "mcp.readonly_violation", "HTTP 延用只读策略")
        target = {"connection_alias": request["arguments"]["connection_alias"],
                  "database": "main", "table": "widgets"}

        def write(name, **arguments):
            return client.request("tools/call", {
                "name": name, "arguments": {**target, **arguments},
            })[2]["result"]["structuredContent"]

        rows = [{"id": 41, "name": "http_fixture", "qty": 1}]
        expect(write("insert_rows", rows=rows)["error"]["code"] == "mcp.connection_denied",
               "HTTP 只读模式拒绝结构化写入")
        A.click(readonly)
        press(A.wait_dialog(inst.app, "关闭 MCP 只读模式？"), "关闭 MCP 只读")
        A.find_one(panel, role_in=("label",), name="MCP：只读已关闭", timeout=10)
        preview = write("preview_write", operation="insert", rows=rows)
        expect(preview["estimated_rows"] == 1 and preview["can_execute"], "HTTP 支持插入预览", preview)
        request["arguments"]["sql"] = "SELECT count(*) FROM widgets WHERE id=41"
        result = client.request("tools/call", request)[2]["result"]
        expect(result["structuredContent"]["rows"] == [[0]], "HTTP 预览没有修改数据")
        expect(write("insert_rows", rows=rows)["transaction_state"] == "committed",
               "HTTP 提交插入")
        conditions = [{"column": "id", "operator": "eq", "value": 41}]
        expect(write("update_rows", changes={"qty": 3}, conditions=conditions)["affected_rows"] == 1,
               "HTTP 提交更新")
        expect(write("delete_rows", conditions=conditions)["affected_rows"] == 1, "HTTP 提交删除")
        abandoned = HttpClient(port, token)
        abandoned.initialize()
        abandoned.sequence = 1000
        audit_path = inst.home / "data" / "sqarvo" / "mcp" / "audit.jsonl"

        def abandoned_phases():
            try:
                records = [json.loads(line) for line in audit_path.read_text().splitlines()]
            except (FileNotFoundError, json.JSONDecodeError):
                return set()
            return {row.get("transaction_state") for row in records
                    if row["request_id"] == "1001" and row["tool_name"] == "insert_rows"}

        with closing(sqlite3.connect(inst.db, timeout=3)) as locker:
            locker.execute("BEGIN IMMEDIATE")
            with ThreadPoolExecutor(max_workers=1) as pool:
                pending = pool.submit(abandoned.request, "tools/call", {
                    "name": "insert_rows", "arguments": {**target, "rows": rows},
                })
                try:
                    A.wait_until(lambda: "intent" in abandoned_phases(), 5,
                                 "写请求到达服务器且写锁仍由夹具持有")
                    expect(abandoned.exchange("DELETE")[0] == 202, "关闭在途写入的 HTTP 会话")
                finally:
                    locker.rollback()
                try:
                    pending.result(timeout=10)
                except (OSError, http.client.HTTPException):
                    pass
        A.wait_until(lambda: abandoned_phases() & {"rolled_back", "not_started"}, 5,
                     "断开的写事务已清理")
        request["arguments"]["sql"] = "SELECT count(*) FROM widgets WHERE id=41"
        result = client.request("tools/call", request)[2]["result"]
        expect(result["structuredContent"]["rows"] == [[0]], "HTTP 断开后没有残留写入")

        A.click(readonly)
        A.find_one(panel, role_in=("label",), name="MCP：仅允许读取", timeout=10)
        expect(write("insert_rows", rows=rows)["error"]["code"] == "mcp.connection_denied",
               "恢复只读后 HTTP 立即拒绝写入")
        request["arguments"]["sql"] = "SELECT 42"
        A.click(A.wait_until(policy_toggle, 10, "管理页的 MCP 数据访问开关"))
        A.find_one(panel, role_in=("label",), name="MCP：访问关闭", timeout=10)
        result = client.request("tools/call", request)[2]["result"]
        expect(result["structuredContent"]["error"]["code"] == "mcp.connection_denied", "无需重启即撤销访问")

    with step("rotate_revoke_and_stop"):
        confirmation_title = "重新生成访问令牌？"
        press(panel, "访问令牌管理")
        press(A.wait_dialog(inst.app, "访问令牌管理"), "重新生成访问令牌")
        press(A.wait_dialog(inst.app, confirmation_title), "取消")
        A.wait_gone(lambda: A.find_dialog(inst.app, confirmation_title), 10, "已取消的令牌轮换确认关闭")
        expect(client.request("tools/list")[0] == 200, "取消后原令牌仍有效")
        press(panel, "访问令牌管理")
        press(A.wait_dialog(inst.app, "访问令牌管理"), "重新生成访问令牌")
        press(A.wait_dialog(inst.app, confirmation_title), "重新生成访问令牌")
        A.wait_gone(lambda: A.find_dialog(inst.app, confirmation_title), 10, "已提交的令牌轮换确认关闭")
        A.find_one(panel, role_in=("label",), name="认证凭据已更新。请重新启动已配置的客户端。", timeout=10)
        expect(client.request("tools/list")[0] == 401, "旧令牌立即被拒绝")
        replacement = HttpClient(port, read_token())
        A.wait_until(lambda: replacement.initialize(wait_for_credentials=True), 10,
                     "新凭据的会话可初始化")
        press(panel, "访问令牌管理")
        press(A.wait_dialog(inst.app, "访问令牌管理"), "撤销访问令牌")
        press(A.wait_dialog(inst.app, "撤销访问令牌？"), "撤销访问令牌")
        A.wait_until(lambda: replacement.request("tools/list")[0] == 401, 10, "撤销后拒绝认证")
        stop = A.find_one(panel, role_in=("button",), name="停止 HTTP 服务", timeout=10)
        A.wait_enabled(stop, 10)
        A.click(stop)
        A.find_one(panel, role_in=("label",), name="HTTP 服务已停止", timeout=10)
        with socket.socket() as released:
            released.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            released.bind(("127.0.0.1", port))

    with step("direct_sigterm_reports_confirmed_stop"):
        press(panel, "启动 HTTP 服务")
        A.find_one(panel, role_in=("label",), name="HTTP 服务正在运行", timeout=15)
        endpoint = Path(inst.env["SQARVO_ENDPOINT_FILE"])
        backend_pid = json.loads(endpoint.read_text())["pid"]
        descriptor = os.pidfd_open(managed_child_pid(backend_pid))
        try:
            signal.pidfd_send_signal(descriptor, signal.SIGTERM)
            A.find_one(panel, role_in=("label",), name="HTTP 服务已停止", timeout=12)
        finally:
            os.close(descriptor)

    with step("shutdown_owned_process_only"):
        press(panel, "启动 HTTP 服务")
        A.find_one(panel, role_in=("label",), name="HTTP 服务正在运行", timeout=15)
        client = HttpClient(port, read_token())
        client.initialize()
        with socket.socket() as reserve:
            reserve.bind(("127.0.0.1", 0))
            manual_port = reserve.getsockname()[1]
        with subprocess.Popen(
            [mcp, "serve", "--port", str(manual_port)], env=inst.env,
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        ) as manual, closing(http.client.HTTPConnection("127.0.0.1", port, timeout=10)) as active:
            try:
                def manual_ready():
                    try:
                        return HttpClient(manual_port, None).request("tools/list")[0] == 401
                    except ConnectionRefusedError:
                        return False

                A.wait_until(manual_ready, 10, "独立 CLI 服务在运行")
                active.request("GET", "/mcp", headers={
                    "Accept": "text/event-stream", "Mcp-Session-Id": client.session,
                    "MCP-Protocol-Version": "2025-11-25", "Authorization": f"Bearer {client.token}",
                })
                stream = active.getresponse()
                expect(stream.status == 200, "退出前保持一个活动 SSE 流")
                ops.close_mcp_management(inst.app, panel)
                inst.proc.terminate()
                expect(inst.proc.wait(timeout=20) == 0, "GTK 正常退出")
                # A blocked shutdown would leave the SSE stream open until the socket timeout.
                stream.read()
                def managed_port_released():
                    with socket.socket() as probe:
                        probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                        try:
                            probe.bind(("127.0.0.1", port))
                        except OSError:
                            return False
                    return True

                A.wait_until(managed_port_released, 8, "GUI 退出后托管端口释放")
                expect(manual_ready(), "独立 CLI 服务不随 GUI 退出")
            finally:
                manual.terminate()
                manual.wait(timeout=8)
