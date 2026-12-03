"""S27 driver-driven field properties exercised through native GTK controls."""

import adapter as A
import pytest
from ops import expect, step
from test_15_refresh_regressions import _objects_page, _start, _wait_list_loaded
from test_30_completion_lifecycle import select_item
from test_40_table_design import button, designer, field_names, grid, properties, read_schema

pytestmark = pytest.mark.sql


def set_property_text(page, name, value):
    entry = A.find_one(properties(page), role_in=("entry", "text"), name=name, timeout=10)
    A.mouse_click(entry)
    A.set_text(entry, value)
    A.press_keys("Return")


def choose(page, property_name, current, target):
    panel = properties(page)
    combo = A.find_one(panel, role_in=("combo box",), name=property_name, timeout=10)
    A.find_one(combo, role_in=("label",), name=current, timeout=10)
    select_item(panel, property_name, target)


def grid_value(page, value):
    return A.find_one(grid(page), role_in=("table cell",), name=value, timeout=10)


def test_sqlite_draft_type_default_and_nullability(ui_instance):
    """table_design.fields.grid, table_design.fields.properties, table_design.fields.actions."""
    inst = _start(ui_instance, "s27_properties", "--qa-tree-select-group", "tables",
                  "--window-size", "1440x900")
    frame = inst.frame()
    _wait_list_loaded(inst)
    before = read_schema(inst.db)
    A.click(button(_objects_page(frame), "新建表"))
    page = designer(frame)
    add = button(page, "添加字段")
    A.wait_enabled(add, 15)
    A.click(add)
    A.wait_until(lambda: field_names(page) == ["field_1"], 10, "添加一列 SQLite 草稿")

    with step("sqlite_type_parameters_and_non_null"):
        choose(page, "数据类型", "INTEGER", "DECIMAL")
        set_property_text(page, "精度", "12")
        grid_value(page, "DECIMAL(12)")
        set_property_text(page, "小数位", "3")
        grid_value(page, "DECIMAL(12,3)")
        checkbox = A.find_one(properties(page), role_in=("check box",), name="非空")
        expect("checked" not in A.states(checkbox), "新建字段初始允许 NULL")
        A.mouse_click(checkbox)
        A.wait_until(
            lambda: "checked" in A.states(
                A.find_one(properties(page), role_in=("check box",), name="非空")
            ),
            10, "非空属性已勾选",
        )
        expect(not A.query(properties(page), role_in=("entry", "text"), name="备注"),
               "SQLite 草稿不提供不支持的字段备注编辑")

    with step("default_null_constant_expression_are_distinct_and_undoable"):
        grid_value(page, "无默认值")
        choose(page, "默认值", "无默认值", "NULL")
        grid_value(page, "NULL")
        choose(page, "默认值", "NULL", "常量")
        set_property_text(page, "默认值内容", "NULL")
        grid_value(page, "'NULL'")
        choose(page, "默认值", "常量", "表达式")
        set_property_text(page, "默认值内容", "CURRENT_TIMESTAMP")
        grid_value(page, "CURRENT_TIMESTAMP")
        A.click(button(page, "撤销设计编辑"))
        grid_value(page, "表达式")
        A.click(button(page, "撤销设计编辑"))
        grid_value(page, "'NULL'")
        expect(read_schema(inst.db) == before, "独立 SQLite 连接确认本地字段编辑期间未改结构")
