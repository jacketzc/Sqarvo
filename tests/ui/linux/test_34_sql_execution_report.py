"""S22 execution snapshots and whole-run accounting through SQLite and AT-SPI."""

import sqlite3

import pytest

import adapter as A
import ops
from ops import expect, step
from test_28_sql_workspace_layout import _open, _rpc

pytestmark = pytest.mark.sql


def _summary(page, *keys):
    def ready():
        pairs = ops.summary_pairs(page)
        for key in keys:
            nodes = A.query(page, role_in=("label",), name=key)
            if not nodes:
                return None
            row = nodes[0].get_parent()
            values = [A.nm(label) for label in A.query(row, role_in=("label",))
                      if A.nm(label) != key]
            if not values:
                return None
            pairs[key] = values[0]
        return pairs

    return A.wait_until(ready, 12, "摘要的运行级键值")


def test_messages_use_snapshot_and_summary_tracks_all_results(ui_instance):
    """tabs.query.results.message, tabs.query.results.summary, tabs.query.results.result_picker."""
    inst = ui_instance("s22_execution_report")
    _, page = _open(inst)
    sql = (
        "SELECT 's22-original;first' AS marker;"
        " INSERT INTO widgets (name, qty) VALUES ('s22-report-write', 42);"
        " SELECT 's22-original-second' AS marker UNION ALL SELECT 's22-original-third';"
    )
    with step("execute_mixed_script_and_edit_the_buffer"):
        ops.write_sql(page, sql)
        ops.execute_sql(page)
        A.find_one(page, role_in=("table cell",), name="s22-original;first", timeout=15)
        ops.write_sql(page, "SELECT 's22-edited-after-run';")
        with sqlite3.connect(inst.db) as db:
            count = db.execute("SELECT count(*) FROM widgets WHERE name = ?",
                               ("s22-report-write",)).fetchone()[0]
        expect(count == 1, "独立 SQLite 读取确认故意写入一次", count)

    with step("immutable_message_order_and_result_ordinals"):
        ops.switch_results_tab(page, "消息")
        message = ops.messages_log_text(page)
        first, write, second = message.split("\n\n")
        expect("s22-original;first" in first and "语句 1" in first and "结果 1" in first,
               "第一个结果对应语句一", first)
        expect("s22-report-write" in write and "> Affected rows: 1" in write and "语句 2" in write,
               "第二条语句是单独的 DML 结论", write)
        expect("s22-original-second" in second and "语句 3" in second and "结果 2" in second,
               "结果序号与语句序号分别呈现", second)
        expect("s22-edited-after-run" not in message and "（预览）" not in message,
               "消息读取已执行原文，含字面分号，不用编辑后的文本", message)

    with step("summary_updates_loaded_rows_without_touching_dml_counts"):
        before = len(_rpc(inst))
        ops.switch_results_tab(page, "摘要")
        keys = ("已确认结果集", "已加载记录", "已确认影响行数", "取消", "未确认", "读取耗时")
        summary = _summary(page, *keys)
        expect({key: summary[key] for key in ("成功", "失败", *keys[:-1])} == {
            "成功": "3", "失败": "0", "已确认结果集": "2", "已加载记录": "1",
            "已确认影响行数": "1", "取消": "0", "未确认": "0",
        }, "首批后摘要区分执行结论、已加载记录与 DML 影响行数", summary)
        expect(summary["读取耗时"] == "—"
               and not {"Execute", "FetchBatch"}.intersection(_rpc(inst)[before:]),
               "未读取另一结果时耗时未知，摘要不新增 RPC", _rpc(inst)[before:])
        ops.pick_result(page, "结果 2")
        A.find_one(page, role_in=("table cell",), name="s22-original-second", timeout=15)
        ops.switch_results_tab(page, "摘要")
        summary = _summary(page, *keys)
        expect(summary["已加载记录"] == "3" and summary["已确认影响行数"] == "1"
               and summary["读取耗时"].endswith(" s"),
               "读取另一个结果后累计三行，写入统计不变", summary)
        expect(_rpc(inst)[before:].count("FetchBatch") == 1
               and "Execute" not in _rpc(inst)[before:],
               "选择第二个结果只按需读取", _rpc(inst)[before:])


def test_partial_failure_reports_only_confirmed_statement_outcomes(ui_instance):
    """tabs.query.results.message, tabs.query.results.summary. A13.5–A13.8."""
    inst = ui_instance("s22_partial_execution_report")
    _, page = _open(inst)
    sql = (
        "INSERT INTO widgets (name, qty) VALUES ('s22-prefix-write', 19);"
        " SELECT * FROM s22_missing_object;"
        " INSERT INTO widgets (name, qty) VALUES ('s22-after-error', 21);"
    )
    with step("partial_failure_only_attributes_server_confirmed_prefix"):
        ops.write_sql(page, sql)
        ops.execute_sql(page)
        A.wait_until(lambda: ops.active_results_tab(page) == "消息"
                     and "> Error:" in ops.messages_log_text(page),
                     15, "部分失败默认消息")
        log = ops.messages_log_text(page)
        expect("执行原文" in log and sql in log and "> Error:" in log,
               "回显整段执行快照及真实错误", log)
        expect("语句 1" in log and "语句 2" in log and "语句 3" not in log,
               "只报告服务端确认的前缀及失败序号", log)
        with sqlite3.connect(inst.db) as db:
            written = db.execute("SELECT name FROM widgets WHERE name LIKE 's22-%'").fetchall()
        expect(written == [("s22-prefix-write",)],
               "独立读取确认前缀已执行、后续未写入", written)

    with step("partial_failure_keeps_unknown_values"):
        ops.switch_results_tab(page, "摘要")
        summary = _summary(page, "已确认结果集", "已确认影响行数", "服务端语句耗时")
        expect(summary["已执行语句"] == "2" and summary["成功"] == "1"
               and summary["失败"] == "1", "摘要仅统计确认为执行的前缀和失败点", summary)
        expect(summary["已确认结果集"] == "—" and summary["已确认影响行数"] == "—"
               and summary["服务端语句耗时"] == "—",
               "失败回执未包含结果、影响行数及逐条计时", summary)
