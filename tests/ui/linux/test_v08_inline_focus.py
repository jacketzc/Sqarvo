"""V08. data_page.editor, data_page.query_edit, status_bar.row1.ops.apply."""

from contextlib import closing
import sqlite3

import pytest

import adapter as A
import ops
from test_21_data_page_top_toolbar import button
from test_22_data_page_grid import row_cell
from test_24_data_page_editing import entry
from test_28_sql_workspace_layout import _open
from test_36_sql_result_editing import _button, _grid, _writes

pytestmark = pytest.mark.sql


@pytest.mark.parametrize("workspace", ["table", "query"])
def test_inline_focus_and_apply(ui_instance, workspace):
    """data_page.editor, data_page.query_edit, status_bar.row1.ops.apply."""
    inst = ui_instance(f"inline_focus_{workspace}")
    with closing(sqlite3.connect(inst.db)) as db:
        db.execute("CREATE TABLE items (id INTEGER PRIMARY KEY, qty INTEGER, name VARCHAR(40))")
        db.execute("INSERT INTO items VALUES (1, 10, 'item-1')")
        db.commit()

    def read():
        with closing(sqlite3.connect(inst.db)) as db:
            return db.execute("SELECT qty, name FROM items").fetchone()

    if workspace == "query":
        frame, page = _open(inst)
        ops.write_sql(page, "SELECT id, qty, name FROM items")
        offset = len(inst.log_text())
        ops.execute_sql(page)
        grid = _grid(page)
        ops.wait_query_editable(inst, offset, timeout=8)
    else:
        frame = ops.open_table_for_qa(inst, "items")
        grid = A.find_one(frame, role_in=("tree table",), name="数据网格", timeout=8)
    before = _writes(inst)

    def apply_button():
        if workspace == "query":
            return _button(frame, "应用更改")
        return button(frame, "应用更改")

    def begin(value):
        A.mouse_click(row_cell(grid, value))
        A.press_keys("F2")
        return entry(grid)

    with ops.step("escape_enter_tab_and_blank_are_local"):
        A.set_text(begin("10"), "20")
        A.press_keys("Escape")
        row_cell(grid, "10")
        A.press_keys("F2")
        A.set_text(entry(grid), "30")
        A.press_keys("Return")
        row_cell(grid, "30")
        A.press_keys("F2")
        A.set_text(entry(grid), "40")
        A.press_keys("Tab")
        A.press_keys("F2")
        assert A.text_value(entry(grid)) == "item-1"
        A.set_text(entry(grid), "local-draft")
        A.mouse_click(grid, vertical_fraction=0.85)
        row_cell(grid, "local-draft")
        assert _writes(inst) == before and read() == (10, "item-1")
        undo = _button(frame, "撤销最近一次更改")
        for value in ("item-1", "30", "10"):
            A.click(undo)
            row_cell(grid, value)

    with ops.step("apply_validates_current_input_before_any_write"):
        field = begin("10")
        A.set_text(field, "invalid")
        apply = apply_button()
        A.wait_enabled(apply, 8, "应用可确认当前格内输入")
        A.click(apply)
        assert A.text_value(entry(grid)) == "invalid"
        A.wait_until(lambda: "invalid-entry" in A.states(entry(grid)), 8, "输入标记为无效")
        assert _writes(inst) == before and read() == (10, "item-1")
        A.set_text(entry(grid), "70")
        A.click(apply_button())
        A.wait_until(lambda: read() == (70, "item-1"), 12, "独立 SQLite 回读")
        assert _writes(inst) == before + 1
