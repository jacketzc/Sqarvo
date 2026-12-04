"""S30 confirmed structure linkage and invalidation of stale write evidence."""

import sqlite3

import pytest

import adapter as A
import ops
from ops import step
from test_19_workspace_tabs import expect_active, tab
from test_22_data_page_grid import header, row_cell
from test_24_data_page_editing import button, entry, fixture
from test_21_data_page_top_toolbar import rpc_count

pytestmark = pytest.mark.sql


def _run(frame, page, sql):
    A.mouse_click(tab(frame, ops.query_tab_names(frame)[-1]), horizontal_fraction=0.25)
    ops.write_sql(page, sql)
    A.wait_enabled(A.find_one(page, role_in=("button",), name="执行全文"), 15)
    ops.execute_sql(page)
    ops.switch_results_tab(page, "消息")
    A.wait_until(lambda: sql in ops.messages_log_text(page), 15, "本次 SQL 已结算")


def test_sql_ddl_retains_draft_without_stale_write_and_refreshes_clean_tab(ui_instance):
    """A14.12/A15.18. data_page.grid, tabs.query.editor, status_bar.row1.ops.apply."""
    inst, frame = fixture(ui_instance, rows=2)
    row_cell(frame, "1001")
    A.mouse_click(row_cell(frame, "1001"))
    A.press_keys("F2")
    A.set_text(entry(frame), "987")
    A.press_keys("Return")
    row_cell(frame, "987")
    other = ops.find_row(frame, "edit_other", "表", timeout=15)
    A.mouse_click(A.find_one(other, role_in=("label",), name="edit_other"), count=2)
    row_cell(frame, "1001")
    page = ops.open_sql_page(frame)

    with step("partial_sql_preserves_drafts_and_refreshes_only_matching_table"):
        sql = "ALTER TABLE edit_other ADD COLUMN s30_added TEXT; SELECT * FROM s30_absent"
        _run(frame, page, sql)
        A.mouse_click(tab(frame, "edit_other"), horizontal_fraction=0.25)
        header(frame, "s30_added · TEXT")
        A.mouse_click(tab(frame, "edit_grid"), horizontal_fraction=0.25)
        row_cell(frame, "987")
        assert "sensitive" in A.states(button(frame, "应用更改"))

    with step("related_sql_invalidates_write_evidence_but_keeps_draft"):
        _run(frame, page, "ALTER TABLE edit_grid RENAME COLUMN qty TO revised_qty")
        A.mouse_click(tab(frame, "edit_grid"), horizontal_fraction=0.25)
        row_cell(frame, "987")
        A.wait_until(lambda: "sensitive" not in A.states(button(frame, "应用更改")),
                     10, "过期的列和主键证据禁止提交")
        before = rpc_count(inst, "ApplyRowChanges")
        A.press_keys("Control_L", "s")
        assert rpc_count(inst, "ApplyRowChanges") == before
        with sqlite3.connect(inst.db) as con:
            assert con.execute("SELECT revised_qty FROM edit_grid WHERE id = 1").fetchone() == (1001,)


def test_confirmed_rename_reuses_data_workspace_and_confirmed_drop_invalidates_it(ui_instance):
    """A14.12/A15.18. object_tree.ctx_menu.commands, objects_page.table.row.menu,
    objects_page.table, data_page.grid, inspector.object.
    """
    from test_15_refresh_regressions import _browse_tables, _wait_list_loaded
    from test_44_schema_object_commands import _cell, _command

    inst, frame = fixture(ui_instance, rows=2)
    row_cell(frame, "1001")
    _browse_tables(frame)
    _wait_list_loaded(inst)

    with step("confirmed_rename_migrates_data_identity"):
        _command(frame, _cell(frame, "edit_grid"), "rename-table", "重命名表")
        rename = A.wait_dialog(inst.app, "重命名表")
        A.set_text(A.find_one(rename, role_in=("entry", "text"), name="新表名称"), "s30_renamed")
        A.click(button(rename, "预览计划"))
        A.click(button(A.wait_dialog(inst.app, "结构变更计划"), "确认执行"))
        _cell(frame, "s30_renamed")
        tab(frame, "s30_renamed")
        with sqlite3.connect(inst.db) as con:
            assert con.execute("SELECT qty FROM s30_renamed ORDER BY id").fetchall() == [(1001,), (1002,)]
        original_count = len(A.query(frame, role_in=("page tab",), name="s30_renamed"))
        _command(frame, _cell(frame, "s30_renamed"), "open-object", "打开")
        expect_active(frame, "s30_renamed")
        assert len(A.query(frame, role_in=("page tab",), name="s30_renamed")) == original_count
        row_cell(frame, "1001")

    with step("confirmed_drop_retires_evidence_and_preserves_tab"):
        _browse_tables(frame)
        _wait_list_loaded(inst)
        _command(frame, _cell(frame, "s30_renamed"), "drop-tables", "删除表")
        A.click(button(A.wait_dialog(inst.app, "结构变更计划"), "确认执行"))
        from test_15_refresh_regressions import _objects_labels
        A.wait_until(lambda: "s30_renamed" not in _objects_labels(frame), 15, "删除后对象列表刷新")
        A.mouse_click(tab(frame, "s30_renamed"), horizontal_fraction=0.25)
        A.find_one(frame, role_in=("label",), name_contains="对象已不存在", timeout=12)
        with sqlite3.connect(inst.db) as con:
            assert con.execute("SELECT count(*) FROM sqlite_schema WHERE name='s30_renamed'").fetchone() == (0,)

    with step("recreation_does_not_rebind_retired_data_tab"):
        page = ops.open_sql_page(frame)
        _run(frame, page, "CREATE TABLE s30_renamed AS SELECT 'new identity' AS fresh")
        A.mouse_click(tab(frame, "s30_renamed"), horizontal_fraction=0.25)
        A.find_one(frame, role_in=("label",), name_contains="对象已不存在", timeout=12)
        _browse_tables(frame)
        _wait_list_loaded(inst)
        _command(frame, _cell(frame, "s30_renamed"), "open-object", "打开")
        row_cell(frame, "new identity")


def test_other_query_tabs_get_fresh_completion_after_structure_change(ui_instance):
    """A14.12/A15.18. tabs.query.editor: other SQL workspaces reject cached fields."""
    from test_28_sql_workspace_layout import _rpc
    from test_29_sql_editor import _start
    from test_30_sql_completion import _suggest

    inst = ui_instance("s30_assist_change")
    with sqlite3.connect(inst.db) as con:
        con.execute("CREATE TABLE s30_completion(id INTEGER PRIMARY KEY, old_field TEXT)")
    frame, first = _start(inst)
    sql = "SELECT s. FROM s30_completion s"
    _suggest(inst, first, sql, sql.index(" FROM"), "old_field")
    A.press_keys("Escape")
    second = ops.open_sql_page(frame)
    _run(frame, second, "ALTER TABLE s30_completion RENAME COLUMN old_field TO new_field")
    A.mouse_click(tab(frame, ops.query_tab_names(frame)[0]), horizontal_fraction=0.25)
    before = _rpc(inst)
    editor, _ = _suggest(inst, first, sql, sql.index(" FROM"), "new_field")
    assert not [node for node in A.query(editor, name="old_field") if "showing" in A.states(node)]
    assert _rpc(inst)[len(before):].count("GetColumns") >= 1


def test_structure_change_retires_query_result_write_evidence(ui_instance):
    """A14.12/A15.18. tabs.query.results.grid, status_bar.row1.ops.apply."""
    from test_22_data_page_grid import edit_value
    from test_28_sql_workspace_layout import _wait_first_batch
    from test_36_sql_result_editing import _button, _grid, _writes, open_result

    inst, frame, first = open_result(ui_instance, "s30_sql_result")
    writer = ops.open_sql_page(frame)
    A.mouse_click(tab(frame, ops.query_tab_names(frame)[0]), horizontal_fraction=0.25)
    ops.write_sql(first, "SELECT id, name, marker FROM s23_users WHERE id=1")
    offset = len(inst.log_text())
    ops.execute_sql(first)
    _wait_first_batch(inst, offset, more=False)
    grid = _grid(first)
    edit_value(frame, "name-1", "saved-local", editor_title="编辑 name", grid=grid)
    row_cell(grid, "saved-local")
    assert "sensitive" in A.states(_button(frame, "应用更改"))

    _run(frame, writer, "ALTER TABLE s23_users RENAME COLUMN name TO revised_name")
    A.mouse_click(tab(frame, ops.query_tab_names(frame)[0]), horizontal_fraction=0.25)
    stale_cell = row_cell(grid, "saved-local")
    A.wait_until(lambda: "sensitive" not in A.states(_button(frame, "应用更改")),
                 10, "旧列和主键证据不能提交 SQL 结果草稿")
    before = _writes(inst)
    A.mouse_click(stale_cell)
    A.press_keys("F2")
    A.find_one(first, role_in=("label",), name_contains="结构已更改", timeout=8)
    A.press_keys("Control_L", "s")
    assert _writes(inst) == before
    with sqlite3.connect(inst.db) as con:
        assert con.execute("SELECT revised_name FROM s23_users WHERE id=1").fetchone() == ("name-1",)
