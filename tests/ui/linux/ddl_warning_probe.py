"""Inspect a synthesized GetDdl response through the isolated Linux desktop."""
from __future__ import annotations

import os
import sqlite3
from pathlib import Path

import adapter as A
import ops
import pytest
from ops import expect, step
from test_14_inspector_no_cache import EXPAND_ARGS, _counts, _inspector, _pane_button


WARNING_PREFIX = "⚠ 这份 DDL 由客户端拼装，不是数据库原文；信息有损失 · "
WARNING_TEXT = (
    WARNING_PREFIX + "由合成表元数据拼装；不含 CHECK 约束（拼装器版本 ui-fixture/1）"
)
SYNTHESIZED_DDL = "CREATE TABLE ddl_lossy(id INTEGER PRIMARY KEY)"


def _check_warning(root):
    warning = A.find_one(root, role_in=("label",), name_contains=WARNING_PREFIX, timeout=15)
    A.wait_until(lambda: "showing" in A.states(warning), 10, "DDL 来源警示可见")
    name = A.nm(warning)
    expect(name == WARNING_TEXT, "警告可访问名称包含拼装依据、缺失的约束和生成器版本", name)


def _check_no_warning(root):
    warnings = A.query(root, role_in=("label",), name_contains=WARNING_PREFIX)
    expect(not warnings, "当前语义容器没有旧的 DDL 来源警示", [A.nm(w) for w in warnings])


def _check_ddl(root, name, expected):
    body = A.find_one(root, role_in=("text", "entry"), name=name, timeout=15)
    header, columns = expected[:-1].split("(", 1)
    formatted = header + " (\n    " + columns.replace(", ", ",\n    ") + "\n)"
    A.wait_until(lambda: A.text_value(body) == formatted, 15, "只读正文保留完整定义并缩进列")
    expect("editable" not in A.states(body), "DDL 正文只读", A.states(body))


def test_synthesized_ddl_warning_is_captured_and_cleared(ui_instance):
    """I16.27 / X4.08: inspector.object.ddl.warning, inspector.object.ddl.snapshot,
    inspector.object.ddl.enlarge, inspector.pane_switch.ddl.
    """
    if Path(os.environ["SQARVO_BACKEND_BIN"]).name != "ui_ddl_warning_fixture":
        pytest.exit("UI TEST: BLOCKED\nError: SQARVO_BACKEND_BIN must point to the DDL warning fixture",
                    returncode=3)

    inst = ui_instance("insp_ddl_warning")
    with sqlite3.connect(inst.db) as database:
        database.execute("CREATE TABLE ddl_lossy(id INTEGER PRIMARY KEY CHECK (id > 0))")
        exact_ddl = database.execute(
            "SELECT sql FROM sqlite_schema WHERE name = 'widgets_empty'"
        ).fetchone()[0]
    inst.start(autoconnect=True, extra_args=(*EXPAND_ARGS, "--qa-tree-open", "widgets_empty"))
    frame = inst.wait_autoconnected()
    panel = _inspector(frame)
    nav = A.find_one(frame, role_in=("grouping",), name="导航")
    identity = A.find_one(panel, role_in=("grouping",), name="对象身份")

    def lossy_table_label():
        row = ops.find_row(nav, exact_name="ddl_lossy")
        return A.find_one(row, role_in=("label",), name="ddl_lossy") if row else None

    def enlarge():
        A.click(A.find_one(panel, role_in=("button",), name="扩大查看 DDL", timeout=15))

    with step("I16.27: show warning for synthesized GetDdl in the Inspector"):
        A.wait_until(lambda: A.nm(frame) == "widgets_empty @ uitest.db — Sqarvo", 20,
                     "打开作为精确 DDL 对照的标签")
        ops.click_tree_until(lossy_table_label, lambda: A.nm(frame) == "ddl_lossy @ uitest.db — Sqarvo",
                             count=2, timeout=15, what="打开合成 DDL 对象")
        A.find_one(identity, role_in=("label",), name="ddl_lossy", timeout=15)
        A.click(_pane_button(frame, "DDL"))
        _check_ddl(panel, "DDL 正文", SYNTHESIZED_DDL)
        _check_warning(panel)

    with step("X4.08: capture warning, object identity and read-only DDL in a separate window"):
        before = _counts(inst)
        enlarge()
        snapshot = A.wait_window(inst.app, "DDL 只读快照")
        expect(snapshot != frame, "扩大查看打开独立窗口")
        source = "uitest.db / main / ddl_lossy"
        A.find_one(snapshot, role_in=("label",), name=source, timeout=10)
        _check_ddl(snapshot, "DDL 正文", SYNTHESIZED_DDL)
        _check_warning(snapshot)
        expect(_counts(inst) == before, "打开快照不重新读取元数据", _counts(inst))

    with step("X4.08: switch objects, clear the Inspector warning and preserve the old snapshot"):
        A.window_action(frame, "win.tab-2")
        A.wait_until(lambda: A.nm(frame) == "widgets_empty @ uitest.db — Sqarvo", 10,
                     "主工作区切到原生定义所在的标签")
        A.find_one(identity, role_in=("label",), name="widgets_empty", timeout=10)
        expect("pressed" in A.states(_pane_button(frame, "信息")), "新对象默认选中信息页")
        _check_no_warning(panel)
        A.click(_pane_button(frame, "DDL"))
        A.find_one(panel, role_in=("label",), name="原生定义", timeout=15)
        _check_ddl(panel, "原生定义", exact_ddl)
        _check_no_warning(panel)
        expect(snapshot in A.windows(inst.app), "切换对象后原快照窗口仍然存在")
        A.find_one(snapshot, role_in=("label",), name=source, timeout=10)
        _check_ddl(snapshot, "DDL 正文", SYNTHESIZED_DDL)
        _check_warning(snapshot)

    with step("X4.08: open the exact DDL snapshot without a warning"):
        enlarge()

        def exact_snapshot():
            return next((window for window in A.windows(inst.app)
                         if A.nm(window) == "DDL 只读快照" and window != snapshot), None)

        native = A.wait_until(exact_snapshot, 15, "原生定义有自己的只读快照窗口")
        A.find_one(native, role_in=("label",), name="uitest.db / main / widgets_empty", timeout=10)
        _check_ddl(native, "原生定义", exact_ddl)
        _check_no_warning(native)
