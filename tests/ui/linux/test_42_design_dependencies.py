"""Real SQLite checks for the table designer's shared draft and field references."""

import sqlite3

import adapter as A
import pytest
from ops import step
from test_15_refresh_regressions import _wait_list_loaded
from test_40_table_design import (
    button, design_from_objects, field_cells, field_names, read_schema, rename_field, undo_design,
)

pytestmark = pytest.mark.sql


def switch(page, name):
    tab = A.find_one(page, role_in=("page tab", "toggle button", "radio button", "button"),
                     name=name, timeout=10)
    A.mouse_click(tab)


def select_field(page, name):
    cell = next(cell for cell in field_cells(page) if A.nm(cell) == name)
    row = cell.get_parent()
    number = next(label for label in A.query(row, role_in=("label",)) if A.nm(label).isdigit())
    A.mouse_click(number)
    A.wait_until(lambda: "selected" in A.states(row), 10, f"选择字段 {name}")


def open_table(ui_instance, tag, table, ddl, fields):
    inst = ui_instance(tag)
    with sqlite3.connect(inst.db) as conn:
        conn.executescript(ddl)
    before = read_schema(inst.db)
    inst.start(autoconnect=True, extra_args=("--qa-tree-expand", "main", "--qa-tree-select-group",
               "tables", "--lang", "zh", "--window-size", "1440x850"))
    frame = inst.frame()
    _wait_list_loaded(inst)
    page = design_from_objects(frame, table)
    A.wait_until(lambda: field_names(page) == fields, 15, "加载实际字段")
    return inst, page, before


def test_field_rename_reorder_and_remove_share_structure_draft(ui_instance):
    """table_design.workspace, table_design.fields.actions, table_design.indexes, table_design.constraints."""
    inst, page, before = open_table(
        ui_instance, "s28_references", "s28_references",
        "CREATE TABLE s28_references(a INTEGER NOT NULL, b INTEGER NOT NULL, c TEXT, "
        "PRIMARY KEY(b,a)); CREATE INDEX s28_ordered ON s28_references(b DESC, a ASC);",
        ["a", "b", "c"],
    )
    with step("field_removal_protects_keys_and_field_reorder_is_independent"):
        select_field(page, "b")
        remove = button(page, "移除字段")
        A.wait_until(lambda: "sensitive" not in A.states(remove), 10, "依赖字段不能删除")
        A.click(button(page, "上移字段"))
        A.wait_until(lambda: field_names(page) == ["b", "a", "c"], 10, "移动 b 只改变字段顺序")
        rename_field(page, "b_renamed")
        switch(page, "约束")
        A.find_one(page, name="b_renamed, a", timeout=10)
        undo_design(page)
        A.find_one(page, name="b, a", timeout=10)
        switch(page, "字段")
        A.wait_until(lambda: field_names(page) == ["b", "a", "c"], 10, "跨页撤销仅撤销改名")
        undo_design(page)
        A.wait_until(lambda: field_names(page) == ["a", "b", "c"], 10, "第二次撤销恢复字段顺序")
    assert read_schema(inst.db) == before
    assert all(f"[db-rpc] {method}" not in inst.log_text()
               for method in ("PreviewPlan", "ApplyPlan", "ExecuteQuery"))


def test_opaque_expression_protects_ordinary_field(ui_instance):
    """table_design.fields.actions, table_design.indexes."""
    inst, page, before = open_table(
        ui_instance, "s28_opaque_index", "s28_opaque_index",
        "CREATE TABLE s28_opaque_index(id INTEGER, payload TEXT);"
        "CREATE INDEX s28_expr ON s28_opaque_index(lower(payload)) WHERE id > 0;",
        ["id", "payload"],
    )
    select_field(page, "payload")
    A.wait_until(lambda: "sensitive" not in A.states(button(page, "移除字段")),
                 10, "表达式与部分索引使移除不安全")
    assert read_schema(inst.db) == before
