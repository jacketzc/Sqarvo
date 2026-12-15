"""A14.9: shared SQLite object commands and guarded scope refresh."""
from __future__ import annotations

import sqlite3

import adapter as A
import ops
import pytest
from ops import expect, step
from test_14_inspector_no_cache import _clipboard_text
from test_15_refresh_regressions import (
    _objects_filter, _objects_grid, _objects_labels, _start, _submit_count,
    _wait_list_loaded,
)

pytestmark = pytest.mark.sql


def test_tree_and_objects_share_read_commands(ui_instance):
    """objects_page.table.row.menu, object_tree.ctx_menu.open, object_tree.ctx_menu.commands,
    object_tree.ctx_menu.commands.ddl."""
    inst = _start(ui_instance, "s25_actions", "--qa-tree-select-group", "tables",
                  "--window-size", "1440x850")
    frame = inst.frame()
    _wait_list_loaded(inst)

    def cell(name):
        return A.find_one(_objects_grid(frame), role_in=("label",), name=name)

    def popup(label, action):
        return ops.click_tree_until(
            lambda: label,
            lambda: next((menu for menu in A.query(frame, role_in=("menu",))
                          if f"ctx.{action}" in A.action_names(menu)), None),
            button=3, what=f"对象菜单动作 {action}")

    def command(label, action):
        item_labels = {
            "copy-object-qualified-name": "复制限定名称",
            "copy-object-ddl": "复制 DDL",
            "view-object-ddl": "查看 DDL",
            "copy-object-name": "复制名称",
            "refresh-objects": "刷新",
            "open-object": "打开",
        }
        menu = popup(label, action)
        A.mouse_click(A.find_one(menu, role_in=("menu item",), name=item_labels[action]))

    with step("tree_and_objects_copy_same_full_identity"):
        row = ops.find_row(frame, "widgets", "表", timeout=15)
        tree_label = A.find_one(row, role_in=("label",), name="widgets")
        command(tree_label, "copy-object-qualified-name")
        A.wait_until(lambda: _clipboard_text() == '"main".widgets',
                     10, "树复制当前库的限定名称")
        command(cell("widgets"), "copy-object-qualified-name")
        A.wait_until(lambda: _clipboard_text() == '"main".widgets',
                     10, "Objects 复制同一限定名称")
        command(cell("widgets"), "copy-object-ddl")
        A.wait_until(lambda: "CREATE TABLE widgets" in (_clipboard_text() or ""), 10,
                     "剪贴板收到数据库 DDL")
        command(tree_label, "view-object-ddl")
        A.wait_until(lambda: any("CREATE TABLE widgets (\n    id INTEGER PRIMARY KEY," in A.text_value(text)
                                 for dialog in A.query(frame, role_in=("dialog",))
                                 for text in A.query(dialog, role_in=("text",))),
                     15, "查看 DDL 按列换行、缩进")
        A.press_keys("Escape")

    with step("multi_selection_copy_uses_only_visible_rows"):
        A.mouse_click(cell("events"))
        A.mouse_click(cell("widgets"), modifiers=("Control_L",))
        menu = popup(cell("widgets"), "copy-object-name")
        expect("ctx.open-object" not in A.action_names(menu)
               and "ctx.copy-object-ddl" not in A.action_names(menu),
               "多选隐藏单对象命令")
        A.mouse_click(A.find_one(menu, role_in=("menu item",), name="复制名称"))
        A.wait_until(lambda: _clipboard_text() == "events\nwidgets",
                     10, "右键已选对象复制当前全部选择")
        command(cell("widgets_empty"), "copy-object-name")
        A.wait_until(lambda: _clipboard_text() == "widgets_empty",
                     10, "右键未选对象切换为精确单选")
        stale = popup(cell("events"), "copy-object-name")
        A.set_text(_objects_filter(frame), "widgets")
        A.wait_until(lambda: "events" not in _objects_labels(frame), 10, "旧目标已隐藏")
        if "ctx.copy-object-name" in A.action_names(stale):
            A.window_action(stale, "ctx.copy-object-name")
        else:
            expect("showing" not in A.states(stale), "筛选已撤销旧菜单")
        expect(_clipboard_text() == "widgets_empty", "旧菜单无法把隐藏对象写入剪贴板")
        A.set_text(_objects_filter(frame), "")
        A.wait_until(lambda: "widgets" in _objects_labels(frame), 10, "恢复列表")

    with step("refresh_reloads_only_target_category"):
        with sqlite3.connect(inst.db) as con:
            con.execute("CREATE TABLE s25_refresh_demo(id INTEGER)")
        before_objects = _submit_count(inst, "objects.nodes")
        before_tree = _submit_count(inst, "nodes")
        command(cell("widgets"), "refresh-objects")
        A.find_one(_objects_grid(frame), role_in=("label",), name="s25_refresh_demo", timeout=20)
        _wait_list_loaded(inst)
        expect(_submit_count(inst, "objects.nodes") == before_objects + 1,
               "只请求 Objects 当前分类的首页")
        expect(_submit_count(inst, "nodes") == before_tree + 1,
               "只刷新树上对应分类")

    with step("tree_open_uses_shared_entry"):
        row = ops.find_row(frame, "widgets", "表", timeout=15)
        command(A.find_one(row, role_in=("label",), name="widgets"), "open-object")
        A.wait_until(lambda: "widgets @" in A.nm(frame), 15, "打开正确的表数据标签")


def test_object_reads_preserve_related_transaction_and_draft(ui_instance):
    """object_tree.ctx_menu.commands, objects_page.toolbar, data_page.toolbar.commit_txn."""
    from test_24_data_page_editing import button, db_values, entry, fixture, row_cell
    from test_15_refresh_regressions import _browse_tables, _objects_page

    inst, frame = fixture(ui_instance)
    with step("stage_data_in_real_transaction"):
        A.click(button(frame, "开始事务"))
        A.find_one(frame, role_in=("button",), name="取消（不开始事务）", timeout=8)
        A.click(A.query(frame, role_in=("button",), name="开始事务")[-1])
        A.find_one(frame, role_in=("button",), name="回滚事务", timeout=10)
        A.mouse_click(row_cell(frame, "1001"))
        A.press_keys("F2")
        A.set_text(entry(frame), "987")
        A.press_keys("Return")
        row_cell(frame, "987")

    with step("readonly_commands_do_not_settle_related_workspace"):
        _browse_tables(frame)
        _wait_list_loaded(inst)
        page = _objects_page(frame)
        target = A.find_one(_objects_grid(frame), role_in=("label",), name="edit_grid")
        menu = ops.click_tree_until(
            lambda: target,
            lambda: A.query(frame, role_in=("menu",), name="对象菜单"),
            button=3, what="活动事务中对象菜单仍可读取")
        menu = menu[0]
        labels = {A.nm(item) for item in A.query(menu, role_in=("menu item",))}
        expect({"查看 DDL", "复制名称", "刷新", "设计表"} <= labels
               and not {"保存设计", "删除", "重命名"} & labels,
               "活动事务保留读取与本地设计命令", labels)
        A.mouse_click(A.find_one(menu, role_in=("menu item",), name="复制名称"))
        A.wait_until(lambda: _clipboard_text() == "edit_grid", 10, "活动事务中仍可复制名称")
        before = _submit_count(inst, "objects.nodes")
        refresh = A.find_one(page, role_in=("button",), name="刷新")
        A.mouse_click(refresh)
        A.wait_until(lambda: _submit_count(inst, "objects.nodes") == before + 1,
                     10, "工具栏真实刷新当前对象分类")
        A.window_action(frame, "win.tab-2")
        row_cell(frame, "987")
        A.find_one(frame, role_in=("button",), name="回滚事务", timeout=10)
        expect(db_values(inst) == [(1001,), (1002,)],
               "独立 SQLite 回读保持已提交内容")
        ops.discard_table_drafts(inst, frame)
        A.click(button(frame, "回滚事务"))
        dialog = A.wait_dialog(inst.app, "回滚事务？")
        A.click(button(dialog, "回滚"))
        A.find_one(frame, role_in=("button",), name="开始事务", timeout=10)
