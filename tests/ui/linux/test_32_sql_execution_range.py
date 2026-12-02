"""S21 execution boundaries verified through native input and a separate SQLite connection."""

import sqlite3

import pytest

import adapter as A
import ops
from ops import expect, step
from test_03_sql import _select_sql
from test_28_sql_workspace_layout import _record, _rpc, _selection
from test_29_sql_editor import _focus

pytestmark = pytest.mark.sql

REFUSED = "无法可靠识别当前语句的范围"


def _current(page, sql, cursor):
    editor = ops.write_sql(page, sql)
    if "focused" not in A.states(editor):
        _focus(editor)
    exact = (None, cursor)
    try:
        _select_sql(editor, cursor, cursor)
        A.wait_until(lambda: _selection(editor) == exact, 1.5, "AT-SPI 设置指定执行光标")
    except (A.UIError, AssertionError):
        # Native tab navigation can consume modified Home/End. Move from the
        # live caret with plain editor arrows and verify each delivered event.
        for _ in range(len(sql) + 1):
            previous = _selection(editor)
            if previous == exact:
                break
            expect("focused" in A.states(editor), "原生光标移动由仍聚焦的编辑器处理")
            A.press_keys("Left" if previous[1] > cursor else "Right")
            A.wait_until(lambda: _selection(editor) != previous, 5, "原生编辑器收到一次光标移动")
        A.wait_until(lambda: _selection(editor) == exact, 5, f"原生光标精确到达字符 {cursor}")
    A.press_keys("Control_L", "Shift_L", "Return")


def test_current_statement_preserves_original_sql_and_rejects_ambiguous_boundaries(ui_instance):
    """tabs.query.actions, tabs.query.editor. A12.3 uses the actual shortcut and SQL effects."""
    inst = ui_instance("s21_sqlite_range").start(autoconnect=True, extra_args=("--lang", "zh"))
    frame = inst.wait_autoconnected()
    page = ops.open_sql_page(frame)
    A.wait_enabled(A.find_one(page, role_in=("button",), name="执行全文"), 15, "查询会话已绑定")
    with sqlite3.connect(inst.db) as db:
        db.execute("CREATE TABLE ranges(value TEXT NOT NULL)")

    def saved():
        with sqlite3.connect(inst.db) as db:
            return db.execute("SELECT value FROM ranges ORDER BY rowid").fetchall()

    first = "INSERT INTO ranges VALUES ('不应执行一');\n"
    second = "INSERT /* ; 注释 */ INTO ranges VALUES ('分号;引号''😀e\u0301\\');"
    third = "\nINSERT INTO ranges VALUES ('不应执行二');"
    sql = first + second + third
    with step("execute_only_the_unicode_current_statement"):
        before = _rpc(inst).count("Execute")
        _current(page, sql, sql.index("😀"))
        expected = [("分号;引号'😀e\u0301\\",)]
        A.wait_until(lambda: saved() == expected, 12, "独立 SQLite 会话确认执行内容和 UTF-8")
        expect(_rpc(inst).count("Execute") == before + 1, "只派发一条用户 SQL")

    with step("refuse_complex_or_ambiguous_cursor_without_executing_neighbors"):
        unsafe_inputs = [
            (first + " -- gap\n   " + third, len(first) + 2),
            (first + "CREATE TRIGGER r AFTER INSERT ON ranges BEGIN "
             "SELECT 1; END;" + third, len(first) + 53),
            (first + "SELECT 'unclosed", 4),
        ]
        for index, (sql, cursor) in enumerate(unsafe_inputs):
            previous_cell = f"s21-retained-{index}"
            previous_result = f"SELECT '{previous_cell}' AS value"
            _current(page, previous_result, len(previous_result))
            A.find_one(page, role_in=("table cell",), name=previous_cell, timeout=12)
            before = _rpc(inst).count("Execute")
            _current(page, sql, cursor)
            A.find_one(page, name=REFUSED, timeout=10)
            expect(_rpc(inst).count("Execute") == before, "拒绝后无 SQL RPC", _rpc(inst))
            A.find_one(page, role_in=("table cell",), name=previous_cell, timeout=5)
        expect(saved() == expected, "无法可靠识别语句时数据库没有写入", saved())
        _record(inst, "current statement exact UTF-8 and compound refusal", sqlite=saved(), rpc=_rpc(inst))
