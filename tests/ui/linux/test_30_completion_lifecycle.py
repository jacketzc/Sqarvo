"""tabs.query.editor, tabs.query.database_picker, tabs.query.connection_picker."""
import json
import sqlite3

import pytest

import adapter as A
import ops
from test_28_sql_workspace_layout import _paused_backend, _rpc
from test_29_sql_editor import _caret, _focus, _start
from test_30_sql_completion import _suggest


def pending(inst, page, sql):
    editor = ops.write_sql(page, sql)
    _focus(editor)
    _caret(editor, sql.index(" FROM"))
    before = _rpc(inst)
    A.press_keys("Control_L", "space")
    A.wait_until(lambda: "ListNodes" in _rpc(inst)[len(before):], 5, "标签元数据读取已发送")
    return editor


def select_item(page, current, target):
    picker = A.find_one(page, role_in=("combo box",), name=current)
    A.click(A.find_one(picker, role_in=("toggle button",)))
    A.wait_until(lambda: "expanded" in A.states(picker), 8, "选择器已展开")
    label = A.find_one(picker, role_in=("label",), name=target, timeout=8)
    item = label.get_parent()
    while item and A.role(item) != "list item":
        item = item.get_parent()
    assert item
    options = item.get_parent()
    assert A.Atspi.Selection.select_child(options, item.get_index_in_parent())
    activation = options.get_parent()
    while activation and "default.activate" not in A.action_names(activation):
        activation = activation.get_parent()
    if activation:
        A.click(activation, A.action_names(activation).index("default.activate"))
    else:
        A.press_keys("Return")


def test_rebind_and_close_during_editor_metadata(ui_instance):
    inst = ui_instance("assist_lifecycle")
    peer = inst.db.with_name("peer.db")
    for path, column in ((inst.db, "east_amount"), (peer, "west_amount")):
        with sqlite3.connect(path) as db:
            db.execute(f"CREATE TABLE orders({column} INTEGER)")
    legacy = inst.home / "config/sqarvo/Sqarvo/connections.json"
    legacy.parent.mkdir(parents=True)
    legacy.write_text(json.dumps({"version": 1, "connections": [{
        "name": "Peer", "alias": "Peer", "driver": "sqlite", "file_path": str(peer),
        "host": "", "port": 0, "database": "", "username": "", "read_only": True,
        "tls_mode": "disabled", "credential_ref": "",
    }]}))
    frame, page = _start(inst)
    sql = "SELECT o. FROM orders o"
    with _paused_backend(inst):
        pending(inst, page, sql)
        offset = len(inst.log_text())
        select_item(page, inst.db.name, "Peer")
        A.wait_until(lambda: "[tabs] 标签 tab-q1 重绑连接" in inst.log_text()[offset:],
                     5, "已开始切换连接")
    A.wait_until(lambda: "[tabs] 标签 tab-q1 重绑成功（会话" in inst.log_text()[offset:],
                 15, "已建立新会话")
    A.find_one(page, role_in=("combo box",), name="Peer", timeout=8)
    editor, _ = _suggest(inst, page, sql, sql.index(" FROM"), "west_amount")
    assert not [n for n in A.query(editor, name="east_amount") if "showing" in A.states(n)]
    A.press_keys("Escape")
    with _paused_backend(inst):
        pending(inst, page, "SELECT x. FROM orders x")
        ops.window_action(frame, "win.close-tab")
        dialog = A.find_one(frame, role_in=("dialog", "alert"), name="关闭标签？", timeout=8)
        A.click(A.find_one(dialog, role_in=("button",), name="放弃更改并关闭"))
    A.wait_until(lambda: not ops.query_tab_names(frame), 12, "会话及查询标签关闭")
    assert not {"Execute", "ExecuteQuery"}.intersection(_rpc(inst))


def test_sqlite_clause_fields_and_metadata_reuse(ui_instance):
    """tabs.query.editor. Stable relation identity survives edits to the field prefix."""
    inst = ui_instance("assist_cache")
    with sqlite3.connect(inst.db) as db:
        db.executescript("""
            CREATE TABLE invoices(invoice_id INTEGER, total_due DECIMAL);
            CREATE VIEW unpaid AS SELECT total_due FROM invoices;
        """)
    _, page = _start(inst)
    calls = _rpc(inst)
    for query, point in (("SELECT  FROM invoices", "SELECT "),
                         ("SELECT * FROM invoices WHERE tot", "WHERE tot"),
                         ("SELECT * FROM invoices ORDER BY total", "BY total")):
        editor, _ = _suggest(inst, page, query, query.index(point) + len(point), "total_due")
        A.press_keys("Escape")
        assert A.text_value(editor) == query
    field_reads = _rpc(inst)[len(calls):]
    assert field_reads.count("GetColumns") == 1, field_reads
    query = "SELECT * FROM invoices JOIN un"
    editor, _ = _suggest(inst, page, query, len(query), "unpaid")
    A.press_keys("Return")
    A.wait_until(lambda: A.text_value(editor) == query + "paid", 5, "JOIN 使用真实视图")
    assert not {"Execute", "ExecuteQuery", "Connect", "Cancel"}.intersection(_rpc(inst)[len(calls):])


def test_refresh_invalidates_editor_column_cache(ui_instance):
    """tabs.query.editor. Explicit metadata refresh re-reads the current tab's schema."""
    inst = ui_instance("assist_refresh")
    with sqlite3.connect(inst.db) as db:
        db.execute("CREATE TABLE refresh_sample(old_field TEXT)")
    frame, page = _start(inst)
    sql = "SELECT s. FROM refresh_sample s"
    editor, _ = _suggest(inst, page, sql, sql.index(" FROM"), "old_field")
    before = _rpc(inst)
    with sqlite3.connect(inst.db) as db:
        db.execute("ALTER TABLE refresh_sample RENAME COLUMN old_field TO new_field")
    ops.window_action(frame, "win.refresh")
    A.wait_gone(lambda: [p for p in A.query(editor, name="old_field") if "showing" in A.states(p)],
                8, "元数据失效后关闭旧候选")
    editor, _ = _suggest(inst, page, sql, sql.index(" FROM"), "new_field")
    assert not [p for p in A.query(editor, name="old_field") if "showing" in A.states(p)]
    assert _rpc(inst)[len(before):].count("GetColumns") >= 1
    assert not {"Execute", "ExecuteQuery"}.intersection(_rpc(inst)[len(before):])


def test_context_characters_and_large_catalog(ui_instance):
    """tabs.query.editor. Actual space and dot input and a match past the first page."""
    inst = ui_instance("assist_context_symbols")
    with sqlite3.connect(inst.db) as db:
        db.executescript("".join(f"CREATE TABLE demo_{i:03d}(id INTEGER);" for i in range(505)))
        db.execute("CREATE TABLE zz_invoice(s20_amount NUMERIC)")
    _, page = _start(inst)
    editor = ops.write_sql(page, "SELECT * FROM")
    _focus(editor)
    _caret(editor, len("SELECT * FROM"))
    before = _rpc(inst)
    A.press_keys("space")
    A.find_one(editor, name="demo_000", timeout=8)
    A.press_keys("Escape")
    query = "SELECT * FROM zz_in"
    editor, _ = _suggest(inst, page, query, len(query), "zz_invoice")
    A.press_keys("Escape")
    query = "SELECT i FROM zz_invoice i"
    ops.write_sql(page, query)
    _focus(editor)
    _caret(editor, query.index(" FROM"))
    A.press_keys("period")
    A.find_one(editor, name="s20_amount", timeout=8)
    A.press_keys("Return")
    A.wait_until(lambda: A.text_value(editor) == "SELECT i.s20_amount FROM zz_invoice i",
                 5, "点号后精确接受真实列")
    assert not {"Execute", "ExecuteQuery", "Cancel", "Connect"}.intersection(_rpc(inst)[len(before):])


@pytest.mark.parametrize("tier", ("compact", "comfortable", "large"))
def test_completion_in_constrained_workspace_across_preferences(ui_instance, tier):
    """tabs.query.editor. Keyboard and pointer access at each supported density."""
    from test_28_sql_workspace_layout import _open

    inst = ui_instance(f"assist_constrained_{tier}")
    table = "order_" + "customer_history_" * 4 + "archive"
    with sqlite3.connect(inst.db) as db:
        db.execute(f'CREATE TABLE "{table}" (order_id INTEGER)')
    frame, page = _open(inst, tier=tier, constrained=True)
    A.wait_enabled(A.find_one(page, name="执行全文", role_in=("button",)), 12)
    before = _rpc(inst)
    for theme in ("light", "dark"):
        A.window_action(frame, f"win.theme-{theme}")
        sql = 'SELECT * FROM "main".order_c'
        editor, proposal = _suggest(inst, page, sql, len(sql), table)
        if theme == "light":
            A.press_keys("Tab")
        else:
            A.mouse_click(proposal, within=proposal.get_parent())
        A.wait_until(lambda: A.text_value(editor) == sql.replace("order_c", table),
                     5, "受限编辑区可用键鼠接受完整长名称")
        A.press_keys("Control_L", "z")
        A.wait_until(lambda: A.text_value(editor) == sql, 5, "一次撤销恢复前缀")
    calls = _rpc(inst)[len(before):]
    assert "ListNodes" in calls and set(calls) <= {"ListNodes"}, calls
