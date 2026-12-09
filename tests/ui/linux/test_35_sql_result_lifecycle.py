"""S22 SQLite result target, backpressure and client read budgets."""
import re

import pytest

import adapter as A
import ops
from ops import expect, step
from test_28_sql_workspace_layout import (
    LONG_SQL, _open, _paused_backend, _record, _rpc, _snapshot, _vertical_bar,
    _wait_first_batch,
)
from test_33_sql_result_toolbar import _toolbar

pytestmark = pytest.mark.sql


def test_switch_while_fetch_is_in_flight_keeps_batch_target(ui_instance):
    """tabs.query.results.grid, tabs.query.results.result_picker, tabs.query.state."""
    inst = ui_instance("s22_fetch_target")
    _, page = _open(inst)
    ops.write_sql(page, LONG_SQL + "SELECT 'second-slot' AS value; SELECT 'third-slot' AS value")
    offset = len(inst.log_text())
    ops.execute_sql(page)
    _wait_first_batch(inst, offset, more=True)
    bar = _toolbar(page)
    grid = A.find_one(page, role_in=("tree table",), timeout=10)
    scroll = _vertical_bar(grid.get_parent())
    before = len(_rpc(inst))
    with step("switch_twice_while_first_result_batch_is_pending"):
        with _paused_backend(inst):
            maximum = A.Atspi.Value.get_maximum_value(scroll)
            expect(A.Atspi.Value.set_current_value(scroll, maximum), "滚动到已读记录尾部")
            A.wait_until(lambda: _rpc(inst)[before:].count("FetchBatch") == 1,
                         8, "第一结果续批已发出")
            ops.pick_result(bar, "结果 2")
            ops.pick_result(bar, "结果 3")
            expect(_rpc(inst)[before:].count("FetchBatch") == 1, "在途只允许一批")
        A.find_one(page, role_in=("table cell",), name="third-slot", timeout=15)
        expect(_rpc(inst)[before:].count("FetchBatch") == 2, "只为最后选中的未读结果首拉")
        ops.pick_result(bar, "结果 1")
        A.wait_until(lambda: _snapshot(inst)["rows"] == "1000", 10, "迟到批次归第一结果")
        ops.pick_result(bar, "结果 2")
        A.find_one(page, role_in=("table cell",), name="second-slot", timeout=15)
        expect(_rpc(inst)[before:].count("FetchBatch") == 3, "第二结果仅在再次选择后首拉")
        _record(inst, "explicit batch target", rpc_delta=_rpc(inst)[before:])


@pytest.mark.parametrize("env,limit,expected_rows,marker", [
    ("SQARVO_RESULT_ROW_LIMIT", "500", 500, "行数上限"),
    ("SQARVO_RESULT_BYTES_LIMIT", "900", None, "估算内存上限"),
])
def test_budget_closes_cursor_and_retains_prefix(ui_instance, monkeypatch, env, limit,
                                                expected_rows, marker):
    """tabs.query.results, tabs.query.results.summary, tabs.query.results.close."""
    monkeypatch.setenv(env, limit)
    inst = ui_instance("s22_limit")
    _, page = _open(inst)
    ops.write_sql(page, LONG_SQL)
    before = len(_rpc(inst))
    ops.execute_sql(page)
    with step("first_batch_limit_stops_fetch_and_closes_real_cursor"):
        A.wait_until(lambda: "已 Close 游标" in inst.log_text(), 12, "Close 回执")
        A.find_one(page, role_in=("table cell",), name="s18-1", timeout=10)
        candidates = re.findall(r"已保留 (\d+) 行（", inst.log_text())
        expect(bool(candidates), "上限日志有实际保留行数")
        actual = int(candidates[-1])
        expect(0 < actual <= 500 and (expected_rows is None or actual == expected_rows),
               "只保留预算内前缀", actual)
        expect(marker in inst.log_text(), "显示实际生效的预算")
        calls = _rpc(inst)[before:]
        expect(calls.count("Close") == 1 and "FetchBatch" not in calls,
               "首次达到限额立即停读并真正释放", calls)
        ops.switch_results_tab(_toolbar(page), "摘要")
        A.find_one(page, name="已加载记录", timeout=8)
        A.find_one(page, name="达到客户端读取上限", timeout=8)
        _record(inst, "client read budget", env=env, limit=limit, rows=actual, rpc_delta=calls)

    with step("new_execute_after_confirmed_close"):
        ops.write_sql(page, "SELECT 'new-run' AS marker")
        ops.execute_sql(page)
        A.find_one(page, role_in=("table cell",), name="new-run", timeout=12)


def test_read_failure_keeps_delivered_rows_and_releases_cursor(ui_instance):
    """tabs.query.state, tabs.query.results.grid, tabs.query.results.message."""
    inst = ui_instance("s22_read_failure")
    _, page = _open(inst)
    sql = (
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1200) "
        "SELECT CASE WHEN i = 751 THEN abs(-9223372036854775808) ELSE i END AS marker FROM n"
    )
    ops.write_sql(page, sql)
    offset = len(inst.log_text())
    ops.execute_sql(page)
    _wait_first_batch(inst, offset, more=True)
    grid = A.find_one(page, role_in=("tree table",), timeout=10)
    scroll = _vertical_bar(grid.get_parent())
    before = len(_rpc(inst))
    with step("fail_during_second_batch_after_real_first_batch"):
        expect(A.Atspi.Value.set_current_value(scroll, A.Atspi.Value.get_maximum_value(scroll)),
               "滚动触发读取")
        A.wait_until(lambda: "已 Close 游标" in inst.log_text()[offset:],
                     12, "出错后真正收到 Close 回执")
        A.wait_until(lambda: ops.active_results_tab(page) == "消息"
                     and "> Error:" in ops.messages_log_text(page), 10, "读取错误在消息可见")
        ops.switch_results_tab(_toolbar(page), "摘要")
        summary = ops.summary_pairs(page)
        expect((summary.get("已执行语句"), summary.get("成功"), summary.get("失败"))
               == ("1", "1", "0"), "读取失败保留已确认的执行成功", summary)
        ops.switch_results_tab(_toolbar(page), "结果")
        A.wait_until(lambda: _snapshot(inst)["rows"] == "500", 10, "仍保留已交付的 500 行")
        calls = _rpc(inst)[before:]
        expect(calls.count("FetchBatch") == 1 and calls.count("Close") == 1,
               "失败批次不重试并释放游标一次", calls)
        _record(inst, "stream read failure", rows=500, rpc_delta=calls)


def test_stop_while_reexecute_waits_for_prior_cursor_close(ui_instance):
    """tabs.query.actions, tabs.query.results.close, tabs.query.results.result_picker, status_bar.row2.sql. G17.09."""
    inst = ui_instance("s22_close_before_run")
    frame, page = _open(inst)
    ops.write_sql(page, "SELECT 's22-old-first'; SELECT 's22-old-unread'")
    ops.execute_sql(page)
    A.find_one(page, role_in=("table cell",), name="s22-old-first", timeout=12)
    old_bar = _toolbar(page)
    previous_sql = ops.sql_summary(frame)
    expect(any("s22-old-first" in text for text in previous_sql), "首轮派发已记录")
    before = len(_rpc(inst))
    run = A.find_one(page, role_in=("button",), name="执行全文", timeout=10)
    stop = A.find_one(page, role_in=("button",), name="停止执行", timeout=10)
    with step("cancelling_before_prior_close_ack_never_sends_new_sql"):
        ops.write_sql(page, "SELECT 's22-new-after-release'")
        A.wait_enabled(run, 10, "当前结果已交付，允许明确重新执行")
        with _paused_backend(inst):
            A.mouse_click(run)
            A.wait_until(lambda: "Close" in _rpc(inst)[before:], 10, "旧游标正在确认关闭")
            A.mouse_click(stop)
            A.wait_until(lambda: "取消决策" in inst.log_text(), 10, "记录取消意图")
            expect("Execute" not in _rpc(inst)[before:], "关闭确认前未下发新 SQL")
        A.wait_enabled(run, 12, "旧游标关闭后完成取消准备")
        A.find_one(page, role_in=("table cell",), name="s22-old-first", timeout=10)
        ops.pick_result(old_bar, "结果 2")
        A.find_one(page, role_in=("label",), name="已执行 · 结果未返回", timeout=10)
        expect(ops.sql_summary(frame) == previous_sql, "派发前取消保留旧 SQL 摘要")
        calls = _rpc(inst)[before:]
        expect(calls == ("Close",), "旧行保留，未读集失去游标，新 SQL 未执行", calls)
        _record(inst, "stop before prior cursor close", rpc_delta=calls)
