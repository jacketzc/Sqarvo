"""Explicit S22 acceptance against a disposable loopback MariaDB on port 55422."""

import json
from uuid import uuid4

import adapter as A
import ops
from ops import expect, step
from test_28_sql_workspace_layout import _record, _rpc
from test_34_sql_execution_report import _summary


def _connect(ui_instance, monkeypatch, tag):
    inst = ui_instance(tag)
    port = 55422
    profile = inst.home / "profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": port,
        "database": "s22_results", "username": "s22_probe", "tls_mode": "disabled",
    }))
    monkeypatch.setenv("SQARVO_S22_MARIADB_TEST_PASSWORD", "synthetic_s22_only")
    inst.start(extra_args=("--qa-profile", str(profile), "--qa-password-env",
                           "SQARVO_S22_MARIADB_TEST_PASSWORD", "--lang", "zh"))
    frame = inst.frame()
    ops.wait_connected(frame, f"127.0.0.1:{port}", timeout=35)
    page = ops.open_sql_page(frame)
    A.find_one(page, role_in=("combo box",), name="s22_results", timeout=12)
    A.wait_enabled(A.find_one(page, role_in=("button",), name="执行全文"), 12)
    return inst, page


def _execute(page, sql):
    ops.write_sql(page, sql)
    ops.execute_sql(page)


def test_mariadb_results_read_on_demand_and_keep_delivered_rows_after_cancel(ui_instance, monkeypatch):
    """tabs.query.results, tabs.query.results.summary, tabs.query.results.result_picker."""
    inst, page = _connect(ui_instance, monkeypatch, "s22_maria_lifecycle")
    sql = (
        "SELECT 's22-maria-first' AS marker;"
        " INSERT INTO samples(marker) VALUES ('s22-maria-mixed');"
        " SELECT CONCAT('s22-maria-', seq) AS marker FROM seq_1_to_700;"
    )
    with step("confirm_mixed_execution_and_defer_second_result"):
        _execute(page, sql)
        A.find_one(page, role_in=("table cell",), name="s22-maria-first", timeout=15)
        rpc = len(_rpc(inst))
        ops.switch_results_tab(page, "消息")
        message = ops.messages_log_text(page)
        expect("语句 3 · 结果 2" in message and "> Affected rows: 1" in message,
               "MariaDB 三条语句与两个实际结果集", message)
        ops.switch_results_tab(page, "摘要")
        keys = ("已确认结果集", "已加载记录", "已确认影响行数", "读取耗时")
        summary = _summary(page, *keys)
        expect(summary["已确认结果集"] == "2" and summary["已加载记录"] == "1"
               and summary["已确认影响行数"] == "1" and summary["读取耗时"] == "—",
               "只统计已加载的首个结果和已确认 DML", summary)
        expect(not {"Execute", "FetchBatch"}.intersection(_rpc(inst)[rpc:]),
               "消息、摘要切换不触发 FetchBatch", _rpc(inst)[rpc:])

    with step("select_first_batch_then_cancel_shared_query_cursor"):
        ops.pick_result(page, "结果 2")
        A.find_one(page, role_in=("table cell",), name="s22-maria-1", timeout=15)
        A.click(A.find_one(page, role_in=("button",), name="停止执行"))
        A.wait_until(lambda: "状态=Cancelled" in inst.log_text(), 15, "真实取消结算")
        ops.switch_results_tab(page, "摘要")
        summary = _summary(page, *keys)
        expect(summary["已加载记录"] == "501" and summary["已确认影响行数"] == "1",
               "取消已确认，当前运行保留两集已读行及独立影响行数", summary)
        calls = _rpc(inst)[rpc:]
        expect(calls.count("FetchBatch") == 1 and calls.count("Cancel") == 1
               and calls.count("Close") == 1 and "Execute" not in calls,
               "按需首拉、取消和资源关闭走实际 RPC", calls)
        ops.pick_result(page, "结果 1")
        A.find_one(page, role_in=("table cell",), name="s22-maria-first", timeout=10)
        expect(_rpc(inst)[rpc:].count("FetchBatch") == 1, "取消后允许查看原有批次")
        _record(inst, "s22 MariaDB mixed execution, demand fetch and cancellation", rpc=calls,
                summary=summary)


def test_mariadb_partial_failure_reports_service_prefix_and_session_reuse(ui_instance, monkeypatch):
    """tabs.query.results.message, tabs.query.results.summary. A13.5–A13.8."""
    inst, page = _connect(ui_instance, monkeypatch, "s22_maria_partial_failure")
    suffix = uuid4().hex[:8]
    prefix = f"s22-maria-prefix-{suffix}"
    later = f"s22-maria-later-{suffix}"
    sql = (
        f"INSERT INTO samples(marker) VALUES ('{prefix}');"
        " SELECT * FROM s22_nonexistent;"
        f" INSERT INTO samples(marker) VALUES ('{later}');"
    )
    with step("preserve_actual_error_and_confirmed_prefix"):
        _execute(page, sql)
        A.wait_until(lambda: ops.active_results_tab(page) == "消息"
                     and "> Error:" in ops.messages_log_text(page, timeout=4),
                     15, "真实 MariaDB 中途失败")
        message = ops.messages_log_text(page)
        expect(sql in message and "语句 1" in message and "语句 2" in message
               and "语句 3" not in message and "[mariadb." in message,
               "后端返回前缀、失败序号和稳定错误码，整段原文单独显示", message)
        ops.switch_results_tab(page, "摘要")
        summary = _summary(page, "已确认结果集", "已确认影响行数")
        expect(summary["成功"] == "1" and summary["失败"] == "1"
               and summary["已确认影响行数"] == "—",
               "驱动无逐语句详情的回执不伪造计数", summary)
        _record(inst, "s22 MariaDB partial execution report", summary=summary)

    with step("explicit_followup_uses_same_session_and_prior_effects"):
        _execute(page, f"SELECT marker FROM samples WHERE marker IN ('{prefix}', '{later}')")
        A.find_one(page, role_in=("table cell",), name=prefix, timeout=15)
        expect(ops.wait_query_done(page) == [["1", prefix]],
               "真实数据库回读确认错误前的写入保留，后续写入未执行")


def test_mariadb_unread_empty_result_survives_out_of_order_fetch(ui_instance, monkeypatch):
    """tabs.query.results.grid, tabs.query.results.summary, tabs.query.results.result_picker."""
    inst, page = _connect(ui_instance, monkeypatch, "s22_maria_empty_last")
    _execute(page, "SELECT 's22-maria-before'; SELECT 'empty' AS empty_col WHERE 0; "
                   "SELECT 's22-maria-after';")
    A.find_one(page, role_in=("table cell",), name="s22-maria-before", timeout=15)
    rpc = len(_rpc(inst))
    with step("fetch_third_result_before_second"):
        ops.pick_result(page, "结果 3")
        A.find_one(page, role_in=("table cell",), name="s22-maria-after", timeout=15)
        expect(_rpc(inst)[rpc:].count("FetchBatch") == 1, "只按需读取第三个结果")

    with step("receive_real_empty_batch_with_columns"):
        ops.pick_result(page, "结果 2")
        A.find_one(page, role_in=("label",), name="空结果集 · 共 0 行", timeout=15)
        calls = _rpc(inst)[rpc:]
        expect(calls.count("FetchBatch") == 2 and "Execute" not in calls,
               "剩余空结果在游标完成前实际返回", calls)
        ops.switch_results_tab(page, "摘要")
        summary = _summary(page, "已确认结果集", "已加载记录", "读取状态")
        expect(summary["已确认结果集"] == "3" and summary["已加载记录"] == "2"
               and summary["读取状态"] == "读取完成",
               "零行结果计入结果集但不增加记录", summary)
        _record(inst, "s22 MariaDB out-of-order and zero-row cursor release", rpc=calls, summary=summary)
