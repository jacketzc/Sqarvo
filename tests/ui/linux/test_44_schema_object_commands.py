"""A14.11 and A15.15: common structure commands use exact, reviewed targets."""
from __future__ import annotations

import sqlite3

import adapter as A
import ops
import pytest
from ops import expect, step
from test_15_refresh_regressions import _objects_filter, _objects_grid, _start, _wait_list_loaded
from test_40_table_design import design_from_objects, field_names

pytestmark = pytest.mark.sql


def _cell(frame, name):
    return A.find_one(_objects_grid(frame), role_in=("label",), name=name, timeout=15)


def _command(frame, cell, action, label):
    menu = ops.click_tree_until(
        lambda: cell,
        lambda: next((menu for menu in A.query(frame, role_in=("menu",))
                      if f"ctx.{action}" in A.action_names(menu)), None),
        button=3, what=action)
    A.mouse_click(A.find_one(menu, role_in=("menu item",), name=label))


def _tables(inst):
    with sqlite3.connect(inst.db) as db:
        return {row[0] for row in db.execute("SELECT name FROM sqlite_schema WHERE type='table'")}


def test_rename_and_delete_exact_reviewed_selection(ui_instance):
    """object_tree.ctx_menu.commands, objects_page.table.row.menu."""
    def batch_fixture(tag):
        inst = ui_instance(tag)
        with sqlite3.connect(inst.db) as db:
            db.execute("CREATE TABLE widgets_batch (id INTEGER PRIMARY KEY)")
        return inst

    inst = _start(batch_fixture, "s29_objects", "--qa-tree-select-group", "tables",
                  "--window-size", "1440x850")
    frame = inst.frame()
    _wait_list_loaded(inst)

    with step("rename_previews_without_writing_then_preserves_data"):
        _command(frame, _cell(frame, "widgets_empty"), "rename-table", "重命名表")
        dialog = A.wait_dialog(inst.app, "重命名表")
        target = A.find_one(dialog, role_in=("label",), name_contains="widgets_empty")
        expect("main" in A.nm(target), "改名输入显示原始限定目标")
        A.find_one(dialog, role_in=("label",), name_contains="SQLite")
        A.set_text(A.find_one(dialog, role_in=("entry", "text"), name="新表名称"), "renamed_s29")
        A.click(A.find_one(dialog, role_in=("button",), name="预览计划"))
        A.wait_dialog(inst.app, "结构变更计划")
        expect("widgets_empty" in _tables(inst) and "renamed_s29" not in _tables(inst),
               "预览未写入")
        A.press_keys("Escape")
        expect("widgets_empty" in _tables(inst), "取消未改名")
        design = design_from_objects(frame, "widgets")
        A.wait_until(lambda: field_names(design) == ["id", "name", "qty"], 15,
                     "干净设计标签读取原表")
        A.window_action(frame, "win.tab-1")
        _command(frame, _cell(frame, "widgets"), "rename-table", "重命名表")
        dialog = A.wait_dialog(inst.app, "重命名表")
        A.set_text(A.find_one(dialog, role_in=("entry", "text"), name="新表名称"), "renamed_s29")
        A.click(A.find_one(dialog, role_in=("button",), name="预览计划"))
        dialog = A.wait_dialog(inst.app, "结构变更计划")
        A.click(A.find_one(dialog, role_in=("button",), name="确认执行"))
        A.wait_until(lambda: "renamed_s29" in _tables(inst), 15, "独立 SQLite 连接观察到改名")
        with sqlite3.connect(inst.db) as db:
            expect(db.execute("SELECT count(*) FROM renamed_s29").fetchone()[0] > 0,
                   "改名保留源表数据")
        _cell(frame, "renamed_s29")
        A.wait_until(lambda: any("renamed_s29" in A.nm(tab) and "设计" in A.nm(tab)
                                 for tab in A.query(frame, role_in=("page tab",))),
                     15, "已打开的设计标签迁移至已核查的新身份")
        expect(A.find_dialog(inst.app, "结构操作结算") is None, "正常改名完成后直接返回工作区")

    with step("filtered_rows_are_excluded_from_batch"):
        A.mouse_click(_cell(frame, "events"))
        A.mouse_click(_cell(frame, "widgets_empty"), modifiers=("Control_L",))
        A.mouse_click(_cell(frame, "widgets_batch"), modifiers=("Control_L",))
        A.set_text(_objects_filter(frame), "widgets")
        A.wait_until(lambda: not A.query(_objects_grid(frame), role_in=("label",), name="events"),
                     8, "选择中的 events 被筛掉")
        _command(frame, _cell(frame, "widgets_empty"), "drop-tables", "删除表")
        dialog = A.wait_dialog(inst.app, "结构变更计划")
        scope = A.find_one(dialog, role_in=("label",), name_contains="SQLite · 2 项变更")
        expect(all(f'"main"."{name}"' in A.nm(scope)
                   for name in ("widgets_empty", "widgets_batch")) and "events" not in A.nm(scope),
               "目标摘要列出全部且仅列出明确选择的限定对象", A.nm(scope))
        sql = A.text_value(A.find_one(dialog, role_in=("text", "entry"), name="计划 SQL"))
        expect("widgets_batch" in sql and "widgets_empty" in sql and "events" not in sql,
               "两条真实删除步骤准确覆盖可见选项", sql)
        expect({"events", "widgets_empty", "widgets_batch"}.issubset(_tables(inst)),
               "预览阶段三个真实对象都仍存在")
        A.click(A.find_one(dialog, role_in=("button",), name="确认执行"))
        A.wait_until(lambda: not {"widgets_empty", "widgets_batch"}.intersection(_tables(inst)),
                     15, "两个所选表落盘删除")
        expect("events" in _tables(inst) and "renamed_s29" in _tables(inst),
               "隐藏对象及未选对象仍存在")
        A.wait_gone(lambda: A.query(_objects_grid(frame), role_in=("label",), name="widgets_empty"),
                    15, "正常删除后自动刷新对象列表")
        expect(A.find_dialog(inst.app, "结构操作结算") is None, "正常删除完成后直接返回工作区")

    with step("objects_menu_has_no_standalone_recovery"):
        A.click(A.find_one(frame, role_in=("toggle button",), name="更多对象操作"))
        menu = A.find_one(frame, role_in=("menu",), timeout=10)
        expect("ctx.recover-schema" not in A.action_names(menu), "恢复从被阻止的操作引导")
        A.press_keys("Escape")


def test_structure_commands_preserve_pending_rows_and_transaction(ui_instance):
    """object_tree.ctx_menu.commands, objects_page.table.row.menu, data_page.toolbar."""
    from test_15_refresh_regressions import _browse_tables
    from test_24_data_page_editing import button, db_values, entry, fixture, row_cell

    inst, frame = fixture(ui_instance)
    A.click(button(frame, "开始事务"))
    A.find_one(frame, role_in=("button",), name="取消（不开始事务）", timeout=8)
    A.click(A.query(frame, role_in=("button",), name="开始事务")[-1])
    A.find_one(frame, role_in=("button",), name="回滚事务", timeout=10)
    A.mouse_click(row_cell(frame, "1001"))
    A.press_keys("F2")
    A.set_text(entry(frame), "987")
    A.press_keys("Return")
    row_cell(frame, "987")
    _browse_tables(frame)
    _wait_list_loaded(inst)

    def rejected(reason):
        _command(frame, _cell(frame, "edit_grid"), "drop-tables", "删除表")
        plan = A.wait_dialog(inst.app, "结构变更计划")
        A.click(button(plan, "确认执行"))
        result = A.wait_dialog(inst.app, "无法继续保存")
        A.find_one(result, role_in=("label",), name_contains=reason)
        A.click(button(result, "关闭"))
        expect("edit_grid" in _tables(inst) and db_values(inst) == [(1001,), (1002,)],
               "独立实库确认保护阻止任何删除或行写入")
        expect("[db-rpc] ApplyPlan" not in inst.log_text(), "冲突不派发 ApplyPlan")

    with step("pending_rows_block_schema_write_without_discarding"):
        rejected("数据更改")
        A.window_action(frame, "win.tab-2")
        row_cell(frame, "987")
        ops.discard_table_drafts(inst, frame)

    with step("active_transaction_alone_blocks_schema_write"):
        _browse_tables(frame)
        _wait_list_loaded(inst)
        rejected("活动事务")
        A.window_action(frame, "win.tab-2")
        A.click(button(frame, "回滚事务"))
        A.click(button(A.wait_dialog(inst.app, "回滚事务？"), "回滚"))
        A.find_one(frame, role_in=("button",), name="开始事务", timeout=10)


def test_structure_commands_check_query_drafts_and_cursors(ui_instance):
    """object_tree.ctx_menu.commands, tabs.query.results.grid."""
    from test_15_refresh_regressions import _browse_tables
    from test_22_data_page_grid import edit_value, row_cell
    from test_28_sql_workspace_layout import _wait_first_batch
    from test_36_sql_result_editing import _button, _grid

    inst = _start(ui_instance, "s29_results", "--qa-tree-select-group", "tables",
                  "--window-size", "1440x850")
    frame = inst.frame()
    _wait_list_loaded(inst)
    query = ops.open_sql_page(frame)

    def rejected(reason):
        _browse_tables(frame)
        _wait_list_loaded(inst)
        _command(frame, _cell(frame, "widgets"), "drop-tables", "删除表")
        A.click(_button(A.wait_dialog(inst.app, "结构变更计划"), "确认执行"))
        result = A.wait_dialog(inst.app, "无法继续保存")
        A.find_one(result, role_in=("label",), name_contains=reason)
        A.click(_button(result, "关闭"))
        assert "[db-rpc] ApplyPlan" not in inst.log_text()
        with sqlite3.connect(inst.db) as db:
            assert db.execute("SELECT name FROM widgets WHERE id=1").fetchone() == ("bolt",)
        A.window_action(frame, "win.tab-2")

    with step("pending_result_carries_exact_base_table_identity"):
        ops.write_sql(query, "SELECT id, name, qty FROM widgets WHERE id=1")
        ops.execute_sql(query)
        grid = _grid(query)
        edit_value(frame, "bolt", "draft-bolt", editor_title="编辑 name", grid=grid)
        row_cell(grid, "draft-bolt")
        rejected("结果更改")
        row_cell(grid, "draft-bolt")
        A.click(_button(frame, "放弃全部"))
        A.click(_button(A.wait_dialog(inst.app, "放弃全部本地更改？"), "放弃更改"))
        row_cell(grid, "bolt")

    with step("unreleased_cursor_blocks_structure_dispatch"):
        ops.write_sql(query, "WITH RECURSIVE n(x) AS (VALUES (1) UNION ALL "
                             "SELECT x+1 FROM n WHERE x<3000) "
                             "SELECT x, name FROM n CROSS JOIN widgets")
        offset = len(inst.log_text())
        ops.execute_sql(query)
        _wait_first_batch(inst, offset, more=True)
        rejected("游标")
