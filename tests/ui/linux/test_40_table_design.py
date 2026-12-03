"""S27 real SQLite table designer workflows on the isolated GTK runner."""

from __future__ import annotations

import sqlite3

import adapter as A
import ops
import pytest
from ops import expect, step
from test_14_inspector_no_cache import _inspector
from test_15_refresh_regressions import (
    _browse_tables, _objects_grid, _objects_page, _start, _wait_list_loaded,
)

pytestmark = pytest.mark.sql


def designer(frame):
    return A.find_one(frame, role_in=("grouping",), name="表结构设计器", timeout=15)


def button(root, name):
    return A.find_one(root, role_in=("button",), name=name, timeout=10)


def grid(page):
    return A.find_one(page, role_in=("tree table", "table"), name="字段网格", timeout=10)


def field_cells(page, column="名称"):
    rows = A.query(grid(page), role_in=("table row",))
    header = next(row for row in rows if A.query(row, role_in=("filler",), name=column))
    header_cells = [cell for cell in A.children(header) if A.role(cell) == "filler"]
    position = [A.nm(cell) for cell in header_cells].index(column)
    body_cells = [[cell for cell in A.children(row) if A.role(cell) == "table cell"]
                  for row in rows]
    return [cells[position] for cells in body_cells if len(cells) > position]


def field_names(page):
    return [A.text_value(node) or A.nm(node) for node in field_cells(page)]


def table_name(page):
    return A.find_one(page, role_in=("entry", "text"), name="表名称", timeout=10)


def properties(page):
    return A.find_one(page, role_in=("grouping",), name="字段属性", timeout=10)


def property_name(page):
    return A.find_one(properties(page), role_in=("entry", "text"), name="名称", timeout=10)


def rename_field(page, name):
    entry = property_name(page)
    A.mouse_click(entry)
    A.set_text(entry, name)
    A.press_keys("Return")
    A.wait_until(lambda: name in field_names(page), 10, f"字段名更改为 {name}")


def rename_field_inline(page, prior, name):
    cell = next(cell for cell in field_cells(page) if A.nm(cell) == prior)
    label = A.find_one(cell, role_in=("label",), name=prior)
    A.mouse_click(label)
    A.wait_gone(lambda: A.query(cell, role_in=("label",), name=prior),
                8, "原生网格名称已进入内联编辑")
    A.press_keys("Control_L", "a")
    for char in name:
        A.press_keys(char)
    A.press_keys("Return")
    A.wait_until(lambda: name in field_names(page), 10, f"内联字段名更改为 {name}")


def object_menu(frame, label, action):
    return ops.click_tree_until(
        label,
        lambda: next((menu for menu in A.query(frame, role_in=("menu",))
                      if action in A.action_names(menu)), None),
        button=3, what=f"对象菜单包含 {action}",
    )


def design_from_objects(frame, name):
    menu = object_menu(frame, lambda: A.find_one(_objects_grid(frame),
                                                 role_in=("label",), name=name),
                       "ctx.design-table")
    A.mouse_click(A.find_one(menu, role_in=("menu item",), name="设计表"))
    return designer(frame)


def read_schema(db):
    with sqlite3.connect(f"{db.as_uri()}?mode=ro", uri=True) as conn:
        return (conn.execute("PRAGMA schema_version").fetchone(),
                conn.execute("SELECT type, name, sql FROM sqlite_schema ORDER BY name").fetchall())


def test_existing_table_design_keeps_browse_and_reuses_workspace(ui_instance):
    """table_design.workspace, table_design.fields, table_design.fields.grid, object_tree.ctx_menu.commands, tabs.strip.tab, inspector.object.info."""
    inst = _start(ui_instance, "s27_existing", "--qa-tree-select-group", "tables",
                  "--window-size", "1440x850")
    frame = inst.frame()
    _wait_list_loaded(inst)
    before = read_schema(inst.db)

    with step("browse_and_design_are_independent"):
        A.mouse_click(A.find_one(_objects_grid(frame), role_in=("label",), name="widgets"), count=2)
        A.wait_until(lambda: "widgets @" in A.nm(frame), 15, "已有表的数据标签")
        _browse_tables(frame)
        _wait_list_loaded(inst)
        page = design_from_objects(frame, "widgets")
        A.wait_until(lambda: field_names(page) == ["id", "name", "qty"], 15,
                     "真实 SQLite 字段顺序")
        section = A.find_one(page, role_in=("grouping",), name="字段", timeout=10)
        expect(A.query(section, role_in=("tree table",), name="字段网格"), "字段容器包含原生网格")
        expect(A.query(section, role_in=("grouping",), name="字段属性"), "字段容器包含当前字段属性")
        expect(A.text_value(table_name(page)) == "widgets", "设计标签显示真实表名")
        expect(any(A.nm(tab) == "widgets" for tab in A.query(frame, role_in=("page tab",))),
               "数据标签仍存在")
        inspector = _inspector(frame)
        A.find_one(inspector, role_in=("label",), name="widgets", timeout=10)
        A.find_one(inspector, role_in=("label",), name="qty · INTEGER", timeout=10)

    with step("reopen_same_table_from_tree"):
        row = ops.find_row(frame, "widgets", "表", timeout=15)
        menu = object_menu(frame, lambda: A.find_one(row, role_in=("label",), name="widgets"),
                           "ctx.design-table")
        A.mouse_click(A.find_one(menu, role_in=("menu item",), name="设计表"))
        A.wait_until(lambda: field_names(designer(frame)) == ["id", "name", "qty"], 15,
                     "重复打开后同一设计页保有结构")
        design_tabs = [A.nm(tab) for tab in A.query(frame, role_in=("page tab",))
                       if "widgets" in A.nm(tab) and "设计" in A.nm(tab)]
        expect(len(design_tabs) == 1, "同一实际对象只打开一个设计标签", design_tabs)
        expect(read_schema(inst.db) == before, "读取设计前后真实 SQLite 结构一致")


def test_new_drafts_are_independent_editable_and_guarded(ui_instance):
    """table_design.workspace, table_design.fields.grid, table_design.fields.actions, table_design.fields.properties, objects_page.toolbar, objects_page.toolbar.new_table, tabs.close_dialog."""
    inst = _start(ui_instance, "s27_new", "--qa-tree-select-group", "tables",
                  "--window-size", "1440x850")
    frame = inst.frame()
    _wait_list_loaded(inst)
    before = read_schema(inst.db)

    with step("add_reorder_remove_and_undo_local_fields"):
        A.click(button(_objects_page(frame), "新建表"))
        page = designer(frame)
        name = table_name(page)
        A.mouse_click(name)
        A.set_text(name, "s27_local_only")
        A.press_keys("Return")
        add = button(page, "添加字段")
        A.wait_enabled(add, 15)
        A.click(add)
        first = A.wait_until(lambda: field_names(page), 10, "首列已经加入草稿")
        A.click(add)
        original = A.wait_until(lambda: fields if len(fields := field_names(page)) == 2 else None,
                                10, "新增第二列")
        expect(original[0] == first[0] and original[0] != original[1], "新增列拥有独立名称")
        A.click(button(page, "上移字段"))
        A.wait_until(lambda: field_names(page) == original[::-1], 10, "上移改变字段顺序")
        A.click(button(page, "移除字段"))
        A.wait_until(lambda: field_names(page) == original[:1], 10, "移除选中列")
        A.click(button(page, "撤销设计编辑"))
        A.wait_until(lambda: field_names(page) == original[::-1], 10, "撤销移除")
        A.click(button(page, "撤销设计编辑"))
        A.wait_until(lambda: field_names(page) == original, 10, "撤销上移")
        rename_field(page, "local_field")
        A.click(button(page, "撤销设计编辑"))
        A.wait_until(lambda: field_names(page) == original, 10, "撤销字段属性修改")
        rename_field_inline(page, original[0], "inlinefield")
        A.click(button(page, "撤销设计编辑"))
        A.wait_until(lambda: field_names(page) == original, 10, "撤销字段内联修改")
        A.find_one(page, role_in=("label", "status"), name="未保存草稿", timeout=10)
        tab = A.find_one(frame, role_in=("page tab",), name="s27_local_only", timeout=10)
        A.wait_until(lambda: "有未保存的更改" in A.description(tab), 8, "草稿标签语义暴露未保存状态")

    with step("new_draft_does_not_replace_and_cancel_close_keeps_changes"):
        _browse_tables(frame)
        _wait_list_loaded(inst)
        A.click(button(_objects_page(frame), "新建表"))
        fresh = designer(frame)
        expect(A.text_value(table_name(fresh)) != "s27_local_only", "另建标签不继承旧草稿")
        expect(field_names(fresh) == [], "另建草稿初始字段独立")
        A.press_keys("Control_L", "w")
        A.wait_gone(lambda: A.query(frame, role_in=("page tab",), name="新建表"),
                    10, "关闭空白草稿无需确认")
        _objects_page(frame)
        old = A.find_one(frame, role_in=("page tab",), name_contains="s27_local_only", timeout=10)
        A.mouse_click(old)
        page = designer(frame)
        expect(field_names(page) == original, "切换后保留旧草稿的字段顺序")
        A.press_keys("Control_L", "w")
        dialog = A.wait_dialog(inst.app, "关闭标签？")
        A.click(button(dialog, "取消"))
        A.wait_gone(lambda: A.find_dialog(inst.app, "关闭标签？"), 10, "取消关闭已生效")
        expect(field_names(page) == original, "取消关闭保留字段和表名")
        expect(A.text_value(table_name(page)) == "s27_local_only", "草稿表名没有更换")
        A.press_keys("Control_L", "w")
        dialog = A.wait_dialog(inst.app, "关闭标签？")
        A.click(button(dialog, "放弃更改并关闭"))
        A.wait_gone(lambda: A.query(frame, role_in=("page tab",), name_contains="s27_local_only"),
                    10, "明确放弃后关闭设计标签")
        expect(read_schema(inst.db) == before, "本地设计编辑、撤销和关页均未派发 DDL")
        dispatched = inst.log_text()
        expect(all(f"[qa.rpc] dispatch {method}" not in dispatched
                   for method in ("ApplyPlan", "PreviewPlan", "Execute")),
               "新建表本地设计从未请求 SQL 或结构计划")


def test_sqlite_native_and_generated_fields_are_protected(ui_instance):
    """table_design.fields.grid, table_design.fields.actions, table_design.fields.properties."""
    inst = ui_instance("s27_generated")
    with sqlite3.connect(inst.db) as conn:
        conn.execute("CREATE TABLE s27_native (id INTEGER, source TEXT, "
                     "generated TEXT GENERATED ALWAYS AS (lower(source)) STORED, "
                     "native custom_type DEFAULT (random()))")
    before = read_schema(inst.db)
    inst.start(autoconnect=True, extra_args=("--qa-tree-expand", "main",
               "--qa-tree-select-group", "tables", "--window-size", "1440x850"))
    frame = inst.frame()
    _wait_list_loaded(inst)
    page = design_from_objects(frame, "s27_native")
    A.wait_until(lambda: field_names(page) == ["id", "source", "generated", "native"], 15,
                 "投影生成列及原生声明类型列")

    with step("immutable_native_columns_do_not_lose_definition"):
        for protected in ("generated", "native"):
            selected = next(cell for cell in field_cells(page)
                            if (A.text_value(cell) or A.nm(cell)) == protected)
            row = selected
            while A.role(row) != "table row":
                row = row.get_parent()
            number = next(cell for cell in A.query(row, role_in=("label",)) if A.nm(cell).isdigit())
            A.mouse_click(number)
            A.wait_until(lambda: "selected" in A.states(row), 10, f"选中受保护列 {protected}")
            remove = button(page, "移除字段")
            A.wait_until(lambda: "sensitive" not in A.states(remove), 10,
                         f"{protected} 显式禁止删除")
        expect(read_schema(inst.db) == before, "生成列及原生默认表达式仍由 SQLite 原样回读")


@pytest.mark.parametrize(("tier", "size", "theme"), (
    ("compact", "840x600", "dark"),
    ("compact", "840x600", "light"),
    ("comfortable", "1050x750", "dark"),
    ("comfortable", "1050x750", "light"),
    ("large", "1260x900", "dark"),
    ("large", "1260x900", "light"),
))
def test_design_edit_reachable_in_narrow_workspaces(ui_instance, tier, size, theme):
    """table_design.workspace, table_design.fields.actions, table_design.fields.properties."""
    inst = _start(ui_instance, "s27_narrow", "--qa-tree-select-group", "tables",
                  "--tier", tier, "--window-size", size, "--theme", theme)
    frame = inst.frame()
    _wait_list_loaded(inst)
    A.click(button(_objects_page(frame), "新建表"))
    page = designer(frame)
    add = button(page, "添加字段")
    A.wait_enabled(add, 15)
    name = table_name(page)
    A.mouse_click(name)
    A.set_text(name, "usable_table_name_in_narrow_workspaces")
    A.press_keys("Return")
    A.find_one(frame, role_in=("page tab",), name="usable_table_name_in_narrow_workspaces",
               timeout=10)
    A.mouse_click(add)
    A.wait_until(lambda: field_names(page), 10, "窄工作区可添加一列")
    rename_field(page, "usable_in_narrow_workspaces")
    A.mouse_click(button(page, "撤销设计编辑"))
    A.wait_until(lambda: "usable_in_narrow_workspaces" not in field_names(page), 10,
                 "窄工作区可操作字段属性并撤销")
