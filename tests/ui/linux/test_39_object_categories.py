"""A14.10: object_tree.tree.row.group, objects_page.table, shell.toolbar."""
import sqlite3

import adapter as A
import ops
from test_15_refresh_regressions import _objects_grid


def test_sqlite_exposes_trigger_category_without_routines(ui_instance):
    """object_tree.tree.row.group, objects_page.table, objects_page.table.row,
    objects_page.table.row.name, object_tree.ctx_menu.commands.ddl, inspector.object.ddl."""
    inst = ui_instance("s25_trigger_category")
    with sqlite3.connect(inst.db) as database:
        database.executescript("""
            CREATE TABLE s25_target(id INTEGER PRIMARY KEY);
            CREATE TRIGGER s25_target AFTER INSERT ON s25_target
            BEGIN SELECT NEW.id; END;
        """)
    inst.start(autoconnect=True, extra_args=("--qa-tree-expand", "main", "--lang", "zh"))
    frame = inst.frame()
    ops.wait_connected(frame, "uitest.db", timeout=40)
    nav = A.find_one(frame, role_in=("grouping",), name="导航")
    trigger = ops.find_row(nav, exact_name="Triggers", timeout=15)

    with ops.step("show_only_supported_sqlite_categories"):
        for name in ("Functions", "Procedures", "Queries"):
            assert not A.query(nav, role_in=("label",), name=name)

    with ops.step("browse_trigger_in_fixed_objects_tab"):
        A.mouse_click(A.find_one(trigger, role_in=("label",), name="Triggers"))
        A.wait_until(lambda: _objects_grid(frame) and A.query(
            _objects_grid(frame), role_in=("label",), name="触发器"),
            15, "对象列表读取真实触发器")
        cell = A.find_one(_objects_grid(frame), role_in=("label",), name="s25_target")
        assert "双击打开" in A.description(cell)
        expected = "CREATE TRIGGER s25_target\nAFTER INSERT ON s25_target\nBEGIN\n    SELECT NEW.id;\nEND"
        A.mouse_click(cell)
        panel = A.find_one(frame, role_in=("grouping",), name="信息面板")
        editor = A.find_one(panel, role_in=("text",), name="原生定义", timeout=10)
        A.wait_until(lambda: A.text_value(editor) == expected, 10, "Inspector 缩进触发器正文")
        A.press_keys("Return")
        dialog = A.find_one(frame, role_in=("dialog",), timeout=10)
        body = A.find_one(dialog, role_in=("text",), name="原生定义", timeout=10)
        A.wait_until(lambda: A.text_value(body) == expected, 10, "Enter 打开相同的只读定义")
        assert "editable" not in A.states(body)
