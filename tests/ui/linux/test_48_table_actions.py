"""V07: object_tree.ctx_menu.commands, objects_page.table.row.menu."""
import sqlite3

import adapter as A
import ops
import pytest
from test_15_refresh_regressions import _start, _wait_list_loaded
from test_44_schema_object_commands import _cell, _command

pytestmark = pytest.mark.sql


@pytest.mark.parametrize("entry", ["objects", "tree"])
def test_sqlite_empty_table_cancel_then_confirm(ui_instance, entry):
    """object_tree.ctx_menu.commands, objects_page.table.row.menu."""
    inst = _start(ui_instance, "v07_empty", "--qa-tree-select-group", "tables",
                  "--window-size", "1440x850")
    frame = inst.frame()
    _wait_list_loaded(inst)

    def table_row():
        if entry == "objects":
            return _cell(frame, "widgets")
        row = ops.find_row(frame, "widgets", "表", timeout=15)
        return A.find_one(row, role_in=("label",), name="widgets")

    def row_count():
        with sqlite3.connect(inst.db) as db:
            return db.execute("SELECT count(*) FROM widgets").fetchone()[0]

    with ops.step("sqlite_offers_delete_only"):
        menu = ops.click_tree_until(
            table_row,
            lambda: next((menu for menu in A.query(frame, role_in=("menu",))
                          if "ctx.empty-table" in A.action_names(menu)), None),
            button=3, what="widgets table menu")
        assert "ctx.empty-table" in A.action_names(menu)
        assert "ctx.truncate-table" not in A.action_names(menu)
        A.press_keys("Escape")

    with ops.step("cancel_preserves_rows"):
        _command(frame, table_row(), "empty-table", "清空表")
        dialog = A.wait_dialog(inst.app, "清空表")
        A.find_one(dialog, role_in=("label",), name_contains="widgets")
        A.press_keys("Escape")
        assert row_count() > 0

    with ops.step("confirm_deletes_rows_and_preserves_table"):
        _command(frame, table_row(), "empty-table", "清空表")
        dialog = A.wait_dialog(inst.app, "清空表")
        if entry == "objects":
            with sqlite3.connect(inst.db) as observer:
                observer.execute("BEGIN IMMEDIATE")
                A.click(A.find_one(dialog, role_in=("button",), name="清空表"))
                progress = A.wait_dialog(inst.app, "正在执行表操作", timeout=4)
                assert "modal" not in A.states(progress)
                assert row_count() > 0
                observer.commit()
        else:
            A.click(A.find_one(dialog, role_in=("button",), name="清空表"))
        A.wait_until(lambda: row_count() == 0, 15, "widgets exists and has no rows")


def test_empty_table_preserves_drafts_and_refreshes_open_data(ui_instance):
    """objects_page.table.row.menu, data_page.grid."""
    from test_15_refresh_regressions import _browse_tables
    from test_24_data_page_editing import button, db_values, entry, fixture, row_cell

    inst, frame = fixture(ui_instance, rows=2)

    def request_empty():
        _browse_tables(frame)
        _wait_list_loaded(inst)
        _command(frame, _cell(frame, "edit_grid"), "empty-table", "清空表")
        dialog = A.wait_dialog(inst.app, "清空表")
        A.click(button(dialog, "清空表"))

    def check_result(text):
        dialog = A.wait_dialog(inst.app, "表操作结果")
        A.find_one(dialog, role_in=("label",), name_contains=text)
        A.click(button(dialog, "关闭"))
        A.window_action(frame, "win.tab-2")

    with ops.step("draft_blocks_delete_without_losing_the_edit"):
        A.mouse_click(row_cell(frame, "1001"))
        A.press_keys("F2")
        A.set_text(entry(frame), "987")
        A.press_keys("Return")
        row_cell(frame, "987")
        request_empty()
        check_result("数据更改")
        assert db_values(inst) == [(1001,), (1002,)]
        row_cell(frame, "987")
        ops.discard_table_drafts(inst, frame)

    with ops.step("active_transaction_blocks_delete"):
        A.click(button(frame, "开始事务"))
        A.find_one(frame, role_in=("button",), name="取消（不开始事务）", timeout=8)
        A.click(A.query(frame, role_in=("button",), name="开始事务")[-1])
        A.find_one(frame, role_in=("button",), name="回滚事务", timeout=10)
        request_empty()
        check_result("活动事务")
        assert db_values(inst) == [(1001,), (1002,)]
        A.click(button(frame, "回滚事务"))
        A.click(button(A.wait_dialog(inst.app, "回滚事务？"), "回滚"))
        A.find_one(frame, role_in=("button",), name="开始事务", timeout=10)

    with ops.step("confirmed_delete_refreshes_open_data_page"):
        request_empty()
        check_result("表操作已完成")
        A.find_one(frame, role_in=("label",), name="没有数据行", timeout=15)
        assert not ops.data_rows(frame)
        assert db_values(inst) == []


    with ops.step("fresh_browse_proof_allows_normal_update_after_delete"):
        with sqlite3.connect(inst.db) as db:
            db.execute("INSERT INTO edit_grid (id, qty) VALUES (1, 1001)")
        A.click(button(frame, "刷新当前页"))
        A.mouse_click(row_cell(frame, "1001"))
        A.press_keys("F2")
        A.set_text(entry(frame), "701")
        A.press_keys("Return")
        row_cell(frame, "701")
        A.press_keys("Control_L", "s")
        A.wait_until(lambda: db_values(inst) == [(701,)], 10,
                     "fresh browse proof permits a guided update after Empty Table")


def test_same_sqlite_file_via_symlink_protects_draft_and_refreshes(ui_instance):
    """object_tree.ctx_menu.commands, objects_page.table.row.menu, data_page.grid."""
    from test_01_startup import _select_form_option
    from test_24_data_page_editing import button, db_values, entry, fixture, row_cell

    inst, frame = fixture(ui_instance, rows=2)
    alias = inst.home / "v07-alias.db"
    alias.symlink_to(inst.db)
    form = ops.open_connection_dialog(inst.app, frame)
    _select_form_option(A.find_one(form, role_in=("combo box",), name="驱动"), "SQLite（sqlite）")
    A.set_text(A.find_one(form, role_in=("text", "entry"), name="数据库文件", timeout=6), str(alias))
    A.set_text(A.find_one(form, role_in=("text", "entry"), name="别名（可选）"), "V07 Alias")
    A.click(button(form, "保存并连接"))
    A.wait_gone(lambda: A.find_dialog(inst.app, "新建连接"), 15, "alias saved")
    ops.wait_connected(frame, "V07 Alias", timeout=20)

    # The alias's catalog and categories follow its connection in the tree.
    tree = A.find_one(frame, role_in=("list",), name="对象树", timeout=10)

    def alias_row(name):
        in_alias = False
        for row in A.query(tree, role_in=("list item",)):
            if in_alias and A.query(row, role_in=("label",), name=name):
                return row
            if A.query(row, role_in=("label",), name="V07 Alias"):
                in_alias = True
        return None

    if alias_row("Tables") is None:
        ops.expand_tree_row(A.wait_until(lambda: alias_row("main"), 10, "alias main catalog"))
    if alias_row("edit_grid") is None:
        ops.expand_tree_row(A.wait_until(lambda: alias_row("Tables"), 10, "alias Tables category"))

    def empty_from_alias():
        row = A.wait_until(lambda: alias_row("edit_grid"), 10, "alias edit_grid table")
        table = A.find_one(row, role_in=("label",), name="edit_grid")
        _command(frame, table, "empty-table", "清空表")
        confirm = A.wait_dialog(inst.app, "清空表")
        A.find_one(confirm, role_in=("label",), name_contains="V07 Alias")
        A.click(button(confirm, "清空表"))
        return A.wait_dialog(inst.app, "表操作结果")

    with ops.step("symlink_alias_cannot_clear_a_table_with_a_draft"):
        A.window_action(frame, "win.tab-2")
        A.mouse_click(row_cell(frame, "1001"))
        A.press_keys("F2")
        A.set_text(entry(frame), "987")
        A.press_keys("Return")
        row_cell(frame, "987")
        result = empty_from_alias()
        A.find_one(result, role_in=("label",), name_contains="数据更改")
        A.click(button(result, "关闭"))
        assert db_values(inst) == [(1001,), (1002,)]
        A.window_action(frame, "win.tab-2")
        row_cell(frame, "987")
        ops.discard_table_drafts(inst, frame)

    with ops.step("symlink_alias_refreshes_original_tab_after_clear"):
        result = empty_from_alias()
        A.find_one(result, role_in=("label",), name_contains="表操作已完成")
        A.click(button(result, "关闭"))
        A.window_action(frame, "win.tab-2")
        A.find_one(frame, role_in=("label",), name="没有数据行", timeout=15)
        assert not ops.data_rows(frame)
        assert db_values(inst) == []


def _disconnect_query_session(inst):
    """Retire only the SQL tab session in this runner's private companion."""
    import json
    import re
    from pathlib import Path
    import subprocess

    endpoint_path = Path(inst.env["SQARVO_ENDPOINT_FILE"])
    endpoint = json.loads(endpoint_path.read_text())
    socket = Path(endpoint["socket_path"])
    assert Path(inst.env["XDG_RUNTIME_DIR"]) in socket.parents
    session = re.findall(r"当前标签：tab-q1（(sess_[0-9a-f-]{36}) /", inst.log_text())
    assert session, "the active SQL tab has a session"
    sql_session = session[-1].encode()

    def rpc(method, payload=b""):
        request = inst.home / "disconnect-query-session.grpc"
        request.write_bytes(b"\0" + len(payload).to_bytes(4, "big") + payload)
        reply = subprocess.run(
            ["curl", "--silent", "--fail", "--max-time", "5", "--http2-prior-knowledge",
             "--unix-socket", str(socket), "--header", "@-", "--data-binary", f"@{request}",
             f"http://localhost/sqarvo.services.v1.ConnectionService/{method}"],
            input=f"content-type: application/grpc\nx-sqarvo-token: {endpoint['token']}\n".encode(),
            capture_output=True, timeout=8)
        assert reply.returncode == 0, f"private companion {method} failed"
        return reply.stdout

    # The generated SessionSummary encodes connection_id (field 1) followed by session_id (field 2).
    sessions = rpc("ListSessions")
    connection = re.search(rb"\x0a.(conn_[0-9a-f-]{36})\x12."
                           + re.escape(sql_session), sessions)
    assert connection is not None, "the isolated SQL session was registered"
    identifier = connection[1]
    assert rpc("Disconnect", b"\x0a" + bytes([len(identifier)]) + identifier) == b"\0" * 5
    assert sql_session not in rpc("ListSessions"), "the isolated SQL session was retired"


@pytest.mark.parametrize(("entry", "unconfirmed"), [
    ("objects", False), ("tree", False), ("objects", True),
], ids=["objects-local", "tree-local", "objects-unconfirmed"])
def test_disconnected_query_draft_only_blocks_conflicting_scope(ui_instance, monkeypatch, entry, unconfirmed):
    """object_tree.ctx_menu.commands, objects_page.table.row.menu, data_page.query_edit."""
    from contextlib import closing
    from shutil import which

    from test_01_startup import _select_form_option
    from test_22_data_page_grid import edit_value, row_cell
    from test_28_sql_workspace_layout import _open, _vertical_bar, _wait_first_batch
    from test_36_sql_result_editing import _button, _grid, _writes

    if which("curl") is None:
        pytest.skip("curl with HTTP/2 is required to retire the private query session")
    inst = ui_instance(f"v07_disconnected_draft_{entry}_{int(unconfirmed)}")
    peer = inst.db.with_name("peer.db")
    alias = inst.db.with_name("alias.db")
    alias.symlink_to(inst.db)
    for path, table in ((inst.db, "draft_source"), (inst.db, "safe_local_table"),
                        (inst.db, "trigger_source"), (peer, "unrelated_table"),
                        (peer, "draft_source")):
        with closing(sqlite3.connect(path)) as db, db:
            db.execute(f"CREATE TABLE {table} (id INTEGER PRIMARY KEY, value TEXT)")
            db.execute(f"INSERT INTO {table} VALUES (1, 'original-value')")

    with closing(sqlite3.connect(inst.db)) as db, db:
        db.execute("""CREATE TRIGGER touches_draft AFTER DELETE ON trigger_source
                      BEGIN DELETE FROM draft_source; END""")

    if not unconfirmed:
        monkeypatch.setenv("SQARVO_QA_VERIFY_FETCH_SESSION_LOSS", "1")

    frame, page = _open(inst, size=(1440, 850))
    if not unconfirmed:
        if "[qa.capability] verify_fetch_session_loss" not in inst.log_text().splitlines():
            pytest.skip("local-disconnect draft coverage requires an isolated debug frontend")
        with closing(sqlite3.connect(inst.db)) as db, db:
            db.executemany("INSERT INTO draft_source VALUES (?, 'other-row')",
                           ((ident,) for ident in range(2, 2502)))

    def connect(path, label):
        form = ops.open_connection_dialog(inst.app, frame)
        _select_form_option(A.find_one(form, role_in=("combo box",), name="驱动"), "SQLite（sqlite）")
        A.set_text(A.find_one(form, role_in=("text", "entry"), name="数据库文件"), str(path))
        A.set_text(A.find_one(form, role_in=("text", "entry"), name="别名（可选）"), label)
        A.click(A.find_one(form, role_in=("button",), name="保存并连接"))
        A.wait_gone(lambda: A.find_dialog(inst.app, "新建连接"), 15, "connection saved")
        ops.wait_connected(frame, label, timeout=20)

    def scoped_row(connection, name):
        tree = A.find_one(frame, role_in=("list",), name="对象树")
        in_scope = False
        for row in A.query(tree, role_in=("list item",)):
            if any(text in {"uitest.db", "V07 Peer", "V07 Alias"}
                   for text in ops.tree_row_texts(row)):
                in_scope = connection in ops.tree_row_texts(row)
            if in_scope and A.query(row, role_in=("label",), name=name):
                return row
        return None

    def wait_row(connection, name):
        return A.wait_until(lambda: scoped_row(connection, name), 10, f"{connection}/{name}")

    def tree_label(connection, name):
        return A.find_one(wait_row(connection, name), role_in=("label",), name=name)

    def clear(connection, table, expected):
        if scoped_row(connection, "Tables") is None:
            ops.expand_tree_row(wait_row(connection, "main"))
        if entry == "tree":
            if scoped_row(connection, table) is None:
                ops.expand_tree_row(wait_row(connection, "Tables"))
            node = tree_label(connection, table)
        else:
            ops.click_tree_until(
                lambda: tree_label(connection, "Tables"),
                lambda: "selected" in A.states(scoped_row(connection, "Tables"))
                and A.query(frame, role_in=("grouping",), name="Objects"),
                what=f"show {connection} tables in Objects")
            _wait_list_loaded(inst)
            node = _cell(frame, table)
        _command(frame, node, "empty-table", "清空表")
        confirm = A.wait_dialog(inst.app, "清空表")
        A.find_one(confirm, role_in=("label",), name_contains=connection)
        A.click(A.find_one(confirm, role_in=("button",), name="清空表"))
        result = A.wait_dialog(inst.app, "表操作结果")
        A.find_one(result, role_in=("label",), name_contains=expected)
        A.click(A.find_one(result, role_in=("button",), name="关闭"))

    def values(path, table):
        with closing(sqlite3.connect(path)) as db:
            return db.execute(f"SELECT value FROM {table} ORDER BY id").fetchall()

    source_rows = values(inst.db, "draft_source")
    with ops.step("stage_verified_result_then_disconnect_its_connection"):
        ops.write_sql(page, "SELECT id, value FROM draft_source ORDER BY id")
        offset = len(inst.log_text())
        ops.execute_sql(page)
        ops.wait_query_editable(inst, offset, timeout=10)
        _wait_first_batch(inst, offset, more=not unconfirmed)
        A.wait_until(lambda: "标签 tab-q1 库上下文" in inst.log_text()[offset:], 10,
                     "query transaction state verified before the session is retired")
        grid = _grid(page)
        if unconfirmed:
            edit_value(frame, "original-value", "local-draft", editor_title="编辑 value", grid=grid)
        else:
            row = row_cell(grid, "original-value").get_parent()
            number = A.query(row, role_in=("table cell",), name="1")[0]
            A.mouse_click(number)
            A.click(_button(frame, "删除选中行"))
        draft_marker = "local-draft" if unconfirmed else "×1"
        row_cell(grid, draft_marker)
        writes = _writes(inst)
        _disconnect_query_session(inst)
        if unconfirmed:
            apply = _button(frame, "应用更改")
            A.wait_enabled(apply, 8, "submit starts before the client observes session loss")
            A.click(apply)
        else:
            bar = _vertical_bar(grid.get_parent())
            assert A.Atspi.Value.set_current_value(bar, A.Atspi.Value.get_maximum_value(bar))
        A.wait_until(lambda: "状态=Disconnected" in inst.log_text(), 15, "draft tab disconnected")
        assert _writes(inst) == writes + int(unconfirmed)
        if not unconfirmed:
            A.Atspi.Value.set_current_value(bar, A.Atspi.Value.get_minimum_value(bar))
        row_cell(grid, draft_marker)
        connect(peer, "V07 Peer")
        connect(alias, "V07 Alias")

    with ops.step("same_physical_source_remains_protected"):
        clear("V07 Alias", "draft_source", "结果更改")
        assert values(inst.db, "draft_source") == source_rows

    with ops.step("same_file_unrelated_table_requires_settled_editor"):
        clear("V07 Alias", "trigger_source", "结果更改")
        assert values(inst.db, "trigger_source") == [("original-value",)]
        if unconfirmed:
            clear("V07 Alias", "safe_local_table", "尚未完成的数据库操作")
            assert values(inst.db, "safe_local_table") == [("original-value",)]
        else:
            clear("V07 Alias", "safe_local_table", "表操作已完成")
            assert values(inst.db, "safe_local_table") == []

    with ops.step("different_physical_database_allows_unrelated_and_same_named_tables"):
        for table in ("unrelated_table", "draft_source"):
            clear("V07 Peer", table, "表操作已完成")
            assert values(peer, table) == []
        A.window_action(frame, "win.tab-2")
        row_cell(_grid(page), draft_marker)
        assert values(inst.db, "draft_source") == source_rows
