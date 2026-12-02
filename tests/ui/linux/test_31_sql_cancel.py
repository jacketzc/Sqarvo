"""S21 execution guards and server-confirmed cancellation on real SQLite."""

import pytest

import adapter as A
import ops
from ops import expect, step
from test_28_sql_workspace_layout import (
    LONG_SQL, _close_button, _control, _open, _paused_backend, _rpc, _wait_first_batch,
)

pytestmark = pytest.mark.sql


def test_cancel_before_id_preserves_natural_completion(ui_instance):
    """tabs.query.actions, tabs.query.state, tabs.query.results.close (A12.6–7)."""
    inst = ui_instance("s21natural")
    _, page = _open(inst)
    editor = ops.write_sql(page, "SELECT 's21-finished-first' AS truth;")
    run = _control(page, "执行全文", "button")
    stop = _control(page, "停止执行", "button")
    A.wait_enabled(run, 15, "SQLite 会话已确认")
    with step("stop_while_execute_id_is_unavailable"):
        before = len(_rpc(inst))
        with _paused_backend(inst):
            A.mouse_click(run)
            A.wait_until(lambda: "Execute" in _rpc(inst)[before:], 8, "查询已送出")
            A.mouse_click(stop)
            A.wait_until(lambda: "取消决策" in inst.log_text(), 8, "记录取消意图")
            expect("sensitive" not in A.states(run) and "sensitive" not in A.states(stop)
                   and "sensitive" not in A.states(_close_button(page)), "取消中锁定工具栏及关闭")
            A.mouse_click(editor)
            A.press_keys("Escape")
            expect("Cancel" not in _rpc(inst)[before:], "没有 query ID 时尚未发出 Cancel")
        A.find_one(page, role_in=("table cell",), name="s21-finished-first", timeout=15)
        A.wait_enabled(run, 8, "自然完成恢复执行")
        expect("Cancel" not in _rpc(inst)[before:], "结果已完整到达，无游标需要中断")


def test_stream_stop_keeps_first_batch_and_never_repeats_cancel(ui_instance):
    """tabs.query.actions, tabs.query.state, tabs.query.connection_picker (A12.6–8)."""
    inst = ui_instance("s21streamstop")
    frame, page = _open(inst)
    editor = ops.write_sql(page, LONG_SQL)
    run = _control(page, "执行全文", "button")
    stop = _control(page, "停止执行", "button")
    A.wait_enabled(run, 15, "SQLite 会话已确认")
    offset = len(inst.log_text())
    A.mouse_click(run)
    _wait_first_batch(inst, offset, more=True)
    A.find_one(page, role_in=("table cell",), name="s18-1", timeout=10)
    with step("cancel_stream_once"):
        before = len(_rpc(inst))
        with _paused_backend(inst):
            A.window_action(frame, "win.cancel")
            A.wait_until(lambda: _rpc(inst)[before:].count("Cancel") == 1, 8, "服务端取消在途")
            A.mouse_click(editor)
            A.press_keys("Escape")
            expect("sensitive" not in A.states(stop) and "sensitive" not in A.states(run),
                   "取消在途时 Stop 与 Execute 均禁用")
        A.wait_enabled(run, 15, "实际取消和关闭已落定")
        expect(_rpc(inst)[before:].count("Cancel") == 1, "重复 Esc 没有重复取消")
        A.find_one(page, role_in=("table cell",), name="s18-1", timeout=8)
        ops.write_sql(page, "SELECT 's21-new-run' AS truth;")
        A.mouse_click(_control(page, "执行全文", "button"))
        A.find_one(page, role_in=("table cell",), name="s21-new-run", timeout=10)


def test_cancel_does_not_end_sqlite_transaction_or_unlock_binding(ui_instance):
    """tabs.query.connection_picker, tabs.query.actions, tabs.query.state (A12.8–9)."""
    import sqlite3

    inst = ui_instance("s21transaction")
    _, page = _open(inst)
    run = _control(page, "执行全文", "button")
    stop = _control(page, "停止执行", "button")
    A.wait_enabled(run, 15, "SQLite 会话已确认")
    picker = A.find_one(page, role_in=("combo box",), name=inst.db.name)
    with step("server_reports_open_transaction_after_raw_sql"):
        ops.write_sql(page, "BEGIN; UPDATE widgets SET qty = 99 WHERE id = 1;")
        A.mouse_click(run)
        A.wait_until(lambda: "状态=Complete" in inst.log_text()
                     or "语句摘要：" in inst.log_text(), 10, "写入执行结束")
        A.wait_enabled(run, 10, "实际事务状态已读回")
        expect("sensitive" not in A.states(picker), "活动事务期间连接选择器不可操作")
        with sqlite3.connect(inst.db) as check:
            expect(check.execute("SELECT qty FROM widgets WHERE id = 1").fetchone() != (99,),
                   "另一 SQLite 会话看不到未提交值")

    with step("cancel_read_and_rollback_explicitly"):
        ops.write_sql(page, LONG_SQL)
        before = len(inst.log_text())
        A.mouse_click(run)
        _wait_first_batch(inst, before, more=True)
        A.mouse_click(stop)
        A.wait_enabled(run, 15, "取消后可以在同一事务内继续执行")
        expect("sensitive" not in A.states(picker), "停止读取后活动事务仍锁定重绑")
        ops.write_sql(page, "SELECT qty FROM widgets WHERE id = 1;")
        A.mouse_click(run)
        A.find_one(page, role_in=("table cell",), name="99", timeout=12)
        A.wait_enabled(run, 10, "读取后的会话状态已确认")
        ops.write_sql(page, "ROLLBACK;")
        A.mouse_click(run)
        A.wait_enabled(picker, 15, "真实回滚后恢复连接选择")


def test_editor_popovers_own_escape_before_query_stop(ui_instance):
    """tabs.query.editor, tabs.query.actions, tabs.query.state (A12.6 and S20)."""
    inst = ui_instance("s21transient")
    _, page = _open(inst, size=(1280, 800))
    editor = ops.write_sql(page, LONG_SQL)
    run = _control(page, "执行全文", "button")
    A.wait_enabled(run, 15, "SQLite 会话已确认")
    offset = len(inst.log_text())
    A.mouse_click(run)
    _wait_first_batch(inst, offset, more=True)
    with step("search_escape_only_dismisses_the_editor_panel"):
        before = len(_rpc(inst))
        A.mouse_click(editor)
        A.wait_until(lambda: "focused" in A.states(editor), 8, "SQL 编辑器获得实际焦点")
        A.press_keys("Control_L", "f")
        _control(page, "查找文本", "entry", "text")
        A.press_keys("Escape")
        A.wait_gone(lambda: any("showing" in A.states(node) for node in
                                A.query(page, name="查找文本")), 10, "查找面板先处理 Escape")
        expect("Cancel" not in _rpc(inst)[before:], "查找面板关闭时未触发取消")
    with step("search_closes_before_cancel_when_focus_leaves_the_editor"):
        A.wait_until(lambda: "focused" in A.states(editor), 8, "查找关闭后归还编辑器焦点")
        A.press_keys("Control_L", "f")
        _control(page, "查找文本", "entry", "text")
        more = _control(page, "更多编辑操作", "toggle button")
        A.click(more)
        _control(page, "自动折行", "check box")
        A.press_keys("Escape")
        A.wait_gone(lambda: any("showing" in A.states(node) for node in
                                A.query(page, name="自动折行")), 8, "当前菜单优先关闭")
        expect(any("showing" in A.states(node) for node in A.query(page, name="查找文本")),
               "一次 Escape 只关闭当前菜单")
        A.wait_until(lambda: "focused" in A.states(more), 8, "焦点在编辑器之外的 More")
        A.press_keys("Escape")
        A.wait_gone(lambda: any("showing" in A.states(node) for node in
                                A.query(page, name="查找文本")), 10, "查找仍先接收 Escape")
        expect("Cancel" not in _rpc(inst)[before:], "跨区域关闭查找仍未触发取消")
    with step("completion_escape_only_dismisses_candidates"):
        ops.write_sql(page, "")
        A.mouse_click(editor)
        A.press_keys("s")
        A.press_keys("e")
        A.find_one(editor, name="SELECT", timeout=8)
        A.press_keys("Escape")
        A.wait_gone(lambda: [n for n in A.query(editor, name="SELECT")
                             if "showing" in A.states(n)], 8, "补全先处理 Escape")
        expect("Cancel" not in _rpc(inst)[before:], "补全关闭时未触发取消")
        A.press_keys("Escape")
        A.wait_until(lambda: "Cancel" in _rpc(inst)[before:], 10, "再按 Esc 中断实际读取")
        A.wait_enabled(run, 10, "真实回执已结算")


def test_snapshot_ignores_editor_changes_after_dispatch(ui_instance):
    """tabs.query.actions, tabs.query.results.message (A12.4)."""
    inst = ui_instance("s21snapshot")
    _, page = _open(inst)
    frozen = "SELECT 's21-frozen-snapshot' AS sample;"
    replacement = "SELECT 's21-edited-after-dispatch';"
    editor = ops.write_sql(page, frozen)
    run = _control(page, "执行全文", "button")
    A.wait_enabled(run, 15, "SQLite 会话已确认")
    with step("execute_and_edit_while_the_companion_is_paused"):
        offset = len(inst.log_text())
        with _paused_backend(inst):
            A.mouse_click(run)
            A.wait_until(lambda: "[db-rpc] ExecuteQuery" in inst.log_text()[offset:], 8,
                         "原 SQL 已提交其会话")
            ops.write_sql(page, replacement)
            expect(A.text_value(editor) == replacement, "运行中允许编辑后续草稿")
        A.find_one(page, role_in=("table cell",), name="s21-frozen-snapshot", timeout=15)
        expect(A.text_value(editor) == replacement, "完成回执没有覆盖新草稿")


def test_cancel_before_id_does_not_replace_a_definitive_failure(ui_instance):
    """tabs.query.actions, tabs.query.state (A12.7)."""
    inst = ui_instance("s21cancelerror")
    _, page = _open(inst)
    ops.write_sql(page, "SELECT * FROM absent_s21_fixture;")
    run = _control(page, "执行全文", "button")
    stop = _control(page, "停止执行", "button")
    A.wait_enabled(run, 15, "SQLite 会话已确认")
    with step("actual_sql_error_wins_against_early_cancel"):
        before = len(_rpc(inst))
        with _paused_backend(inst):
            A.mouse_click(run)
            A.wait_until(lambda: "Execute" in _rpc(inst)[before:], 8, "查询已送出")
            A.mouse_click(stop)
            A.wait_until(lambda: "取消决策" in inst.log_text(), 8, "挂起取消意图")
        A.wait_until(lambda: "查询失败：" in inst.log_text(), 12, "SQLite 实际返回错误")
        A.wait_enabled(run, 12, "失败完成后会话仍可用")
        expect("Cancel" not in _rpc(inst)[before:] and "状态=Cancelled" not in inst.log_text(),
               "实际 SQL 错误保留为错误")


def test_switching_to_unread_cancelled_result_publishes_no_fetch(ui_instance):
    """tabs.query.state, tabs.query.results.result_picker (A12.7)."""
    inst = ui_instance("s21multistop")
    _, page = _open(inst)
    ops.write_sql(page, "SELECT 's21-complete-slot'; " + LONG_SQL + " SELECT 's21-unread-slot';")
    run = _control(page, "执行全文", "button")
    stop = _control(page, "停止执行", "button")
    A.wait_enabled(run, 15, "SQLite 会话已确认")
    A.mouse_click(run)
    A.find_one(page, role_in=("table cell",), name="s21-complete-slot", timeout=12)
    with step("cancel_active_result_and_visit_an_unread_one"):
        ops.pick_result(page, "结果 2")
        A.find_one(page, role_in=("table cell",), name="s18-1", timeout=12)
        A.mouse_click(stop)
        A.wait_enabled(run, 15, "已有结果的取消已结算")
        before = _rpc(inst).count("FetchBatch")
        ops.pick_result(page, "结果 3")
        A.find_one(page, name_contains="已取消", timeout=8)
        A.wait_enabled(run, 8, "未读结果不会把状态恢复成执行中")
        expect(_rpc(inst).count("FetchBatch") == before, "已取消的未读结果不再续拉")
        ops.pick_result(page, "结果 1")
        A.find_one(page, role_in=("table cell",), name="s21-complete-slot", timeout=8)
