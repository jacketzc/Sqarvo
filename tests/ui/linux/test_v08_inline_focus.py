"""V08. data_page.editor, data_page.query_edit, status_bar.row1.ops.apply."""

from contextlib import closing
import sqlite3

import pytest

import adapter as A
import ops
from test_21_data_page_top_toolbar import button
from test_22_data_page_grid import row_cell
from test_24_data_page_editing import entry
from test_26_data_page_bottom_toolbar import click_bottom
from test_28_sql_workspace_layout import _open, _record, _rpc
from test_36_sql_result_editing import _button, _grid, _writes

pytestmark = pytest.mark.sql


@pytest.mark.parametrize("workspace", ["table", "query", "table-transaction"])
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
    explicit_transaction = workspace == "table-transaction"
    if explicit_transaction:
        A.click(button(frame, "开始事务"))
        button(frame, "取消（不开始事务）")
        A.click(A.query(frame, role_in=("button",), name="开始事务")[-1])
        A.wait_enabled(button(frame, "回滚事务"), 8, "显式事务已开始")
    before = _writes(inst)
    rpc_start = len(_rpc(inst))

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

    with ops.step("mouse_apply_rejects_invalid_input_without_a_draft"):
        A.set_text(begin("10"), "invalid")
        apply = apply_button()
        A.wait_enabled(apply, 8, "单个活动输入可尝试应用")
        click_bottom(apply)
        A.wait_until(lambda: "invalid-entry" in A.states(entry(grid)), 8, "点击后输入标记为无效")
        assert A.text_value(entry(grid)) == "invalid"
        assert _writes(inst) == before and read() == (10, "item-1")
        A.press_keys("Escape")
        row_cell(grid, "10")

    with ops.step("mouse_apply_rejects_invalid_input_even_with_a_valid_draft"):
        A.set_text(begin("item-1"), "staged-name")
        A.press_keys("Return")
        row_cell(grid, "staged-name")
        field = begin("10")
        A.set_text(field, "invalid")
        A.wait_until(lambda: "focused" in A.states(field), 8, "点击前格内输入仍有焦点")
        apply = apply_button()
        A.wait_enabled(apply, 8, "应用可确认当前格内输入")
        click_bottom(apply)
        A.wait_until(lambda: "invalid-entry" in A.states(entry(grid)), 8, "点击后输入标记为无效")
        assert A.text_value(entry(grid)) == "invalid"
        row_cell(grid, "staged-name")
        assert _writes(inst) == before and read() == (10, "item-1")
        _record(inst, "invalid_apply", workspace=workspace, current="invalid",
                retained_draft="staged-name", writes=_writes(inst) - before, database=read())

    with ops.step("mouse_apply_stages_current_cell_and_dispatches_once"):
        field = entry(grid)
        A.set_text(field, "70")
        A.wait_until(lambda: "focused" in A.states(field), 8, "点击前修正值仍在格内输入")
        apply = apply_button()
        if explicit_transaction:
            click_bottom(apply, count=2)
        else:
            # Match click_bottom's X11 hit point while holding the press
            # long enough to observe blur before the button activation.
            with A.mouse_drag(apply, horizontal_fraction=0.85, vertical_fraction=0.85):
                row_cell(grid, "70")
                assert _writes(inst) == before and read() == (10, "item-1")
                _record(inst, "apply_pressed", workspace=workspace, staged_value="70",
                        writes=_writes(inst) - before, database=read())
        A.wait_gone(lambda: A.query(grid, role_in=("entry", "text"), name="格内值"),
                    8, "格内输入已暂存")
        row_cell(grid, "70")
        A.wait_until(lambda: "sensitive" not in A.states(apply), 8, "应用入口在派发或收尾后禁用")
        if explicit_transaction:
            commit = button(frame, "提交事务")
            A.wait_enabled(commit, 8, "两次应用点击处理后，事务仍待单独提交")
            assert read() == (10, "item-1")
            assert _writes(inst) == before + 1
            assert _rpc(inst)[rpc_start:].count("ApplyRowChanges") == 1
            _record(inst, "before_transaction_commit", workspace=workspace,
                    dispatched=_rpc(inst)[rpc_start:], database=read())
            A.click(commit)
        A.wait_until(lambda: read() == (70, "staged-name"), 12, "独立 SQLite 回读两处改动")
        assert _writes(inst) == before + 1
        assert _rpc(inst)[rpc_start:].count("Commit") == int(explicit_transaction)
        _record(inst, "apply_settled", workspace=workspace,
                dispatched=_rpc(inst)[rpc_start:], database=read())
