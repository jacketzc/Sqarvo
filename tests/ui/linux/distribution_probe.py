"""Manual, isolated compatibility test of two same-build Linux installation layouts."""
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess

import adapter as A
import ops
from test_10_layout import _backend_pidfd


def test_shared_installations(ui_instance, monkeypatch):
    """shell.window, tabs.query.editor, workspace.status.mcp_indicator."""
    inst = ui_instance("distribution")
    source = Path(os.environ["SQARVO_UI_BIN"]).parent
    portable = inst.home / "portable copy/bin"
    portable.mkdir(parents=True)
    for name in ("sqarvo-desktop", "sqarvo-backend", "sqarvo-mcp"):
        shutil.copy2(source / name, portable / name)
    monkeypatch.delenv("SQARVO_BACKEND_BIN")
    monkeypatch.delenv("SQARVO_MCP_BIN", raising=False)
    monkeypatch.setenv("SQARVO_UI_BIN", str(portable / "sqarvo-desktop"))
    sql = inst.home / "orders.sql"
    sql.write_text("UPDATE widgets SET qty = 83 WHERE id = 1;")
    inst.start(autoconnect=True, extra_args=("--lang", "zh", "--qa-sql-file", str(sql), "--qa-execute"))
    frame = inst.wait_autoconnected()
    with sqlite3.connect(inst.db) as db:
        A.wait_until(lambda: db.execute("SELECT qty FROM widgets WHERE id=1").fetchone() == (83,),
                     15, "synthetic SQLite update persisted")
    endpoint = Path(inst.env["SQARVO_ENDPOINT_FILE"])
    pid = json.loads(endpoint.read_text())["pid"]
    with _backend_pidfd(pid, inst.proc.pid):
        assert Path(f"/proc/{pid}/exe").resolve() == portable / "sqarvo-backend"
        # Same application ID on the same private session bus must forward activation.
        subprocess.run([source / "sqarvo-desktop", "--qa-report-monitor", "--qa-exit-after-ms", "30000"],
                       env=inst.env, cwd=inst.home, timeout=8, check=True)
        assert inst.app_alive() and json.loads(endpoint.read_text())["pid"] == pid
    A.find_one(frame, role_in=("button",), name="MCP · 已禁用", timeout=10)
    profiles = inst.home / "config/sqarvo/connections.json"
    original = json.loads(profiles.read_text())
    inst.stop()
    A.wait_gone(endpoint.exists, 8, "portable backend endpoint removed")
    inst.runtime.cleanup()
    monkeypatch.setenv("SQARVO_UI_BIN", str(source / "sqarvo-desktop"))
    inst.start(extra_args=("--lang", "zh"))
    A.find_one(inst.frame(), role_in=("label",), name=inst.db.name, timeout=15)
    A.find_one(inst.frame(), role_in=("button",), name="MCP · 已禁用", timeout=10)
    assert json.loads(profiles.read_text())["mcp"] == original["mcp"]


def test_policy_survives_switch(ui_instance, monkeypatch):
    """workspace.status.mcp_indicator, dialogs.connection: preserve identity and explicit policy."""
    from test_06_mcp_access import READABLE, WRITABLE, DISABLED, policy_status, respond

    inst = ui_instance("policy_switch")
    source = Path(os.environ["SQARVO_UI_BIN"]).parent
    for caption in (READABLE, WRITABLE):
        # Only this disposable profile is ever authorized. No HTTP server is started.
        inst.start(autoconnect=caption == READABLE, extra_args=("--lang", "zh"))
        frame = inst.frame()
        if caption == READABLE:
            inst.wait_autoconnected()
            policy_status(frame, DISABLED)
            A.window_action(frame, "win.mcp-access")
            respond(A.wait_dialog(inst.app, "启用 MCP 数据访问？"), "启用 MCP 数据访问")
        else:
            policy_status(frame, READABLE)
            A.window_action(frame, "win.mcp-read-only")
            respond(A.wait_dialog(inst.app, "关闭 MCP 只读模式？"), "关闭 MCP 只读")
        policy_status(frame, caption)
        profiles = inst.home / "config/sqarvo/connections.json"
        original = json.loads(profiles.read_text())
        inst.stop()
        inst.runtime.cleanup()

        target = inst.home / caption
        target.mkdir()
        for name in ("sqarvo-desktop", "sqarvo-backend", "sqarvo-mcp"):
            shutil.copy2(source / name, target / name)
        monkeypatch.setenv("SQARVO_UI_BIN", str(target / "sqarvo-desktop"))
        monkeypatch.delenv("SQARVO_BACKEND_BIN", raising=False)
        monkeypatch.delenv("SQARVO_MCP_BIN", raising=False)
        inst.start(extra_args=("--lang", "zh"))
        policy_status(inst.frame(), caption)
        current = json.loads(profiles.read_text())
        assert current["profiles"] == original["profiles"]
        assert current["mcp"] == original["mcp"]
        inst.stop()
        inst.runtime.cleanup()
