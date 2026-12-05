"""新增行单元格编辑器的默认状态与取消。"""

from contextlib import closing
import sqlite3

import pytest
from gi.repository import Atspi, GLib

import adapter as A
import ops
from ops import expect, step

pytestmark = pytest.mark.sql


@pytest.mark.parametrize("seed_rows", [0, 501], ids=["empty", "full_page"])
def test_insert_editor_preserves_default_and_cancel(ui_instance, seed_rows):
    """data_page.editor、status_bar.row1.ops.add：新增后无需手动滚动即可双击编辑。"""
    inst = ui_instance("insert_editor")
    with closing(sqlite3.connect(inst.db)) as db, db:
        db.execute("CREATE TABLE insert_probe (id INTEGER PRIMARY KEY, note TEXT DEFAULT 'probe_default')")
        db.executemany("INSERT INTO insert_probe VALUES (?, ?)",
                       ((idx, f"row-{idx}") for idx in range(1, seed_rows + 1)))

    with step("open_table_and_add_row"):
        frame = ops.open_table_for_qa(inst, "insert_probe")
        add = A.find_one(frame, role_in=("button",), name="新增行：在当前表末尾新增一行")
        apply = A.find_one(frame, role_in=("button",), name="应用更改")
        A.wait_enabled(add, 10)
        A.click(add)
        A.wait_enabled(apply, 10)

    def draft_cell():
        return A.find_one(frame, role_in=("table cell",), name="默认：'probe_default'", timeout=10)

    omit_name = "省略该列（交给数据库默认值 / 自增）"

    def open_editor(mode="value"):
        previous_location = None

        def settled_cell():
            nonlocal previous_location
            cell = draft_cell()
            bounds = Atspi.Component.get_extents(cell, Atspi.CoordType.WINDOW)
            location = (bounds.x, bounds.y, bounds.width, bounds.height)
            settled = (location == previous_location and bounds.width > 0 and bounds.height > 0
                       and "showing" in A.states(cell))
            previous_location = location
            return cell if settled else None

        focused = []
        event = "object:state-changed:focused"
        listener = Atspi.EventListener.new(
            lambda change: focused.append(change.source) if change.detail1 else None
        )
        expect(listener.register(event), "订阅编辑器输入焦点")
        context = GLib.MainContext.default()

        def focused_omit():
            while context.pending():
                context.iteration(False)
            return next((node for node in reversed(focused)
                         if A.nm(node) == omit_name and "focused" in A.states(node)), None)

        try:
            cell = A.wait_until(settled_cell, 8, "新行单元格的指针目标已稳定")
            A.mouse_click(cell, count=2, vertical_fraction=0.8)
            omit = A.wait_until(focused_omit, 8, "新行完整编辑器的省略模式取得焦点")
        finally:
            listener.deregister(event)
        editor = omit.get_parent().get_parent()
        A.find_one(editor, role_in=("label",), name="新增行 · note", timeout=8)
        expect("checked" in A.states(omit), "从数据库默认态打开时明确选中省略", A.states(omit))
        if mode == "default":
            return editor, None
        target_name = "显式 NULL（SQL 空值）" if mode == "null" else "值"
        target = A.find_one(editor, role_in=("check box", "radio button"), name=target_name, timeout=8)
        A.press_keys("Up")
        if mode == "value":
            A.press_keys("Up")
        A.wait_until(lambda: "checked" in A.states(target) or "focused" in A.states(target),
                     8, f"键盘移到 {target_name} 模式")
        if "checked" not in A.states(target):
            A.press_keys("space")
        A.wait_until(lambda: "checked" in A.states(target), 8, f"选中 {target_name} 模式")
        if mode == "null":
            return editor, None
        field = A.find_one(editor, role_in=("entry", "text"), name="值", timeout=8)
        expect({"sensitive", "editable"} <= A.states(field), "选择 Value 后可编辑", A.states(field))
        expect(A.text_value(field) == "", "省略草稿从空输入开始", A.text_value(field))
        return editor, field

    def cancel_editor(editor):
        A.click(A.find_one(editor, role_in=("button",), name="取消"))
        A.wait_gone(lambda: any("showing" in A.states(check) for check in
                                A.query(editor, role_in=("check box", "radio button"), name=omit_name)),
                    8, "取消后编辑器收起")

    with step("double_click_cell_opens_editor"):
        editor, field = open_editor()
        A.set_text(field, "discard this edit")
        expect(A.text_value(field) == "discard this edit", "输入框接受文本", A.text_value(field))

    with step("cancel_preserves_the_unsubmitted_row"):
        cancel_editor(editor)
        draft_cell()
        A.wait_enabled(apply, 8)
        editor, _ = open_editor()
        cancel_editor(editor)
        with closing(sqlite3.connect(f"{inst.db.as_uri()}?mode=ro", uri=True)) as db:
            rows = db.execute("SELECT note FROM insert_probe WHERE id > ?", (seed_rows,)).fetchall()
        expect(not rows, "取消编辑保留界面草稿且没有写库", rows)

    def load_notes():
        with closing(sqlite3.connect(inst.db)) as db:
            return db.execute("SELECT note FROM insert_probe WHERE id > ? ORDER BY id", (seed_rows,)).fetchall()

    def apply_editor_and_commit(editor, expected):
        A.click(A.find_one(editor, role_in=("button",), name="应用"))
        A.wait_enabled(apply, 8)
        A.click(apply)
        A.wait_until(lambda: load_notes() == expected, 10, "SQLite 收到实际 INSERT")
        A.wait_enabled(add, 8)

    with step("real_default_null_and_explicit_empty_are_distinct"):
        editor, _ = open_editor("default")
        apply_editor_and_commit(editor, [("probe_default",)])

        A.click(add)
        editor, _ = open_editor("null")
        apply_editor_and_commit(editor, [("probe_default",), (None,)])

        A.click(add)
        editor, _ = open_editor()
        apply_editor_and_commit(editor, [("probe_default",), (None,), ("",)])
