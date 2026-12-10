"""Explicit S20 fixture: s20_reader sees east/west; has no grant on s20_hidden.orders."""
import json

import adapter as A
import ops
from test_28_sql_workspace_layout import _paused_backend, _record, _rpc
from test_29_sql_editor import _has_text
from test_30_completion_lifecycle import pending, select_item
from test_30_sql_completion import _candidate_case, _suggest


def start(ui_instance, monkeypatch, tag):
    inst = ui_instance(tag)
    profile = inst.home / "profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": 55420,
        "database": "s20_east", "username": "s20_reader", "read_only": True,
        "tls_mode": "disabled",
    }))
    monkeypatch.setenv("SQARVO_S20_FIXTURE_PASSWORD", "synthetic_s20_only")
    inst.start(extra_args=("--qa-profile", str(profile), "--qa-password-env",
                           "SQARVO_S20_FIXTURE_PASSWORD", "--qa-sql-editor-probe", "--lang", "zh"))
    frame = inst.frame()
    ops.wait_connected(frame, "127.0.0.1:55420", timeout=35)
    nav = A.find_one(frame, role_in=("grouping",), name="导航")
    row = ops.find_row(nav, "库", exact_name="s20_east")
    A.mouse_click(A.find_one(row, role_in=("label",), name="s20_east"))
    page = ops.open_sql_page(frame)
    A.find_one(frame, role_in=("label",), name="MariaDB · s20_east", timeout=12)
    return inst, frame, page


def test_mariadb_switch_discards_pending_field_response(ui_instance, monkeypatch):
    inst, frame, page = start(ui_instance, monkeypatch, "assist_catalog_late")
    # Load both confirmed catalogs while the companion can still reply.
    picker = A.find_one(page, role_in=("combo box",), name="s20_east")
    A.mouse_click(picker)
    A.find_one(frame, role_in=("label",), name="s20_west", timeout=8)
    A.press_keys("Escape")
    sql = "SELECT o. FROM orders AS o"
    before = _rpc(inst)
    with _paused_backend(inst):
        pending(inst, page, sql)
        offset = len(inst.log_text())
        select_item(page, "s20_east", "s20_west")
        A.wait_until(lambda: "[tabs] 标签 tab-q1 请求切库" in inst.log_text()[offset:], 8,
                     "旧元数据请求未返回时，实际查询页已开始切库")
    A.find_one(frame, role_in=("label",), name="MariaDB · s20_west", timeout=15)
    editor, _ = _suggest(inst, page, sql, sql.index(" FROM"), "west_amount")
    assert not [n for n in A.query(editor, name="east_amount") if "showing" in A.states(n)]
    A.press_keys("Escape")
    _has_text(editor, sql)
    calls = _rpc(inst)[len(before):]
    assert not {"Connect", "Execute", "ExecuteQuery", "Cancel"}.intersection(calls), calls
    _record(inst, "pending east metadata rejected, new catalog returns west_amount", rpc=calls)


def test_mariadb_hidden_metadata_and_explicit_permission_error(ui_instance, monkeypatch):
    inst, _, page = start(ui_instance, monkeypatch, "assist_permission")
    sql = "SELECT h. FROM s20_hidden.orders h"
    before = _rpc(inst)
    _candidate_case(inst, page, sql.replace("h.", "h.|"), (),
                    ("SELECT", "FROM", "s20_denied_marker"), exact=True)
    calls = _rpc(inst)[len(before):]
    assert "ListNodes" in calls and "GetColumns" not in calls, calls
    assert not {"Connect", "Execute", "ExecuteQuery", "Cancel"}.intersection(calls), calls
    _record(inst, "hidden relation returned zero proposals", rpc=calls)
    # Deliberate explicit Run on the restricted fixture, separate from completion.
    ops.write_sql(page, "SELECT s20_denied_marker FROM s20_hidden.orders")
    ops.execute_sql(page)
    A.wait_until(lambda: "[mariadb.permission_denied]" in ops.messages_log_text(page), 12,
                 "显式执行受限合成表读取获得服务器权限拒绝")
    _record(inst, "manual Execute returned mariadb.permission_denied", rpc=_rpc(inst)[len(before):])
