"""Explicit S21 acceptance against a disposable loopback MariaDB fixture."""

import json
import os
from time import monotonic

import adapter as A
import ops
from ops import expect, step
from test_28_sql_workspace_layout import _record, _rpc
from test_32_sql_execution_range import REFUSED, _current
from test_33_sql_result_toolbar import _toolbar
from test_47_global_status import QUERY, close_summary, open_summary


def _mariadb_query_page(ui_instance, monkeypatch, tag):
    inst = ui_instance(tag)
    port = int(os.environ.get("SQARVO_S21_MARIADB_PORT", "55421"))
    profile = inst.home / "profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": port,
        "database": "s21_ranges", "username": "s21_probe", "tls_mode": "disabled",
    }))
    monkeypatch.setenv("SQARVO_S21_FIXTURE_PASSWORD", "synthetic_s21_only")
    inst.start(extra_args=("--qa-profile", str(profile), "--qa-password-env",
                           "SQARVO_S21_FIXTURE_PASSWORD", "--lang", "zh"))
    frame = inst.frame()
    ops.wait_connected(frame, f"127.0.0.1:{port}", timeout=35)
    page = ops.open_sql_page(frame)
    A.find_one(frame, role_in=("label",), name="MariaDB · s21_ranges", timeout=12)
    return inst, page


def _execute_and_wait(inst, page, sql):
    ops.write_sql(page, sql)
    before = _rpc(inst).count("Execute")
    ops.execute_sql(page)
    A.wait_until(lambda: _rpc(inst).count("Execute") == before + 1, 10, "SQL dispatched")
    A.wait_enabled(A.find_one(page, role_in=("button",), name="执行全文"), 10, "SQL and context settled")


def test_current_statement_uses_the_bound_mariadb_session_mode(ui_instance, monkeypatch):
    """tabs.query.actions, tabs.query.editor, tabs.query.database_picker, status_bar.row2.sql. G17.06/G17.08/X4.06."""
    inst, page = _mariadb_query_page(ui_instance, monkeypatch, "s21_maria_range")

    def set_mode(mode):
        _execute_and_wait(inst, page, f"SET SESSION sql_mode = '{mode}';")

    with step("current_statement_matches_same_session_no_backslash_mode"):
        set_mode("NO_BACKSLASH_ESCAPES")
        query = "SELECT 'guard-before';\nSELECT '\\' AS slash, ';' AS semi;\nSELECT 'guard-after';"
        before = len(_rpc(inst))
        _current(page, query, query.index(" AS slash"))
        A.find_one(page, role_in=("table cell",), name="\\", timeout=12)
        A.find_one(page, role_in=("table cell",), name=";", timeout=12)
        calls = _rpc(inst)[before:]
        expect(calls.count("Execute") == 1 and "GetSessionContext" in calls,
               "current execution sends one slice after fetching actual session mode", calls)
        expect(not A.query(page, role_in=("table cell",), name="guard-before"), "neighbor was not run")
        frame = inst.frame()
        before_popover = _rpc(inst)
        popup, actual = open_summary(frame, QUERY)
        expect(actual == query.splitlines()[1], "现有 MariaDB 会话模式下实际派发的原文")
        close_summary(frame, popup, QUERY)
        expect(_rpc(inst) == before_popover, "只读弹层无需 MariaDB 请求")
        _record(inst, "actual NO_BACKSLASH_ESCAPES", rpc=calls, values=ops.data_rows(page))

    with step("current_statement_matches_ansi_quoted_identifier_mode"):
        set_mode("ANSI_QUOTES")
        query = ('SELECT 0;\nSELECT "quoted;col" FROM '
                 '(SELECT \'s21-ansi-identifier\' AS "quoted;col") AS src;\nSELECT 1;')
        _current(page, query, query.index("quoted;col"))
        A.find_one(page, role_in=("table cell",), name="s21-ansi-identifier", timeout=12)

    with step("unsupported_oracle_mode_refuses_current_without_execution"):
        set_mode("ORACLE")
        before = len(_rpc(inst))
        _current(page, "SELECT 1; SELECT 2;", 5)
        A.find_one(page, name=REFUSED, timeout=10)
        calls = _rpc(inst)[before:]
        expect(calls.count("Execute") == 0 and "GetSessionContext" in calls,
               "the observed unsupported grammar cannot issue SQL", calls)
        _record(inst, "actual compatibility grammar refusal", rpc=calls)

    with step("raw_sql_transaction_gates_catalog_until_actual_rollback"):
        set_mode("")
        picker = A.find_one(page, role_in=("combo box",), name="s21_ranges", timeout=8)
        A.wait_enabled(picker, 8, "catalog can be changed before raw SQL transaction")
        _execute_and_wait(inst, page, "START TRANSACTION;")
        expect("sensitive" not in A.states(picker), "physical transaction disables catalog picker")
        _execute_and_wait(inst, page, "ROLLBACK;")
        A.wait_enabled(picker, 8, "physical rollback restores catalog picker")
        _record(inst, "physical MariaDB transaction guarded catalog and rollback restored it", rpc=_rpc(inst))


def test_mariadb_stop_before_query_id_preserves_natural_completion_and_transaction(ui_instance, monkeypatch):
    """tabs.query.actions, tabs.query.state, tabs.query.database_picker. A12.6/A12.7/A12.9."""
    inst, page = _mariadb_query_page(ui_instance, monkeypatch, "s21_maria_early_stop")
    picker = A.find_one(page, role_in=("combo box",), name="s21_ranges")
    _execute_and_wait(inst, page, "START TRANSACTION;")
    expect("sensitive" not in A.states(picker), "raw MariaDB transaction is open before execution")
    ops.write_sql(page, "SELECT SLEEP(3), 's21-maria-natural-finish' AS marker;")
    execute = A.find_one(page, role_in=("button",), name="执行全文")
    stop = A.find_one(page, role_in=("button",), name="停止执行")

    with step("real_mariadb_query_finishes_after_stop_without_a_query_id"):
        start = monotonic()
        text_offset = len(inst.log_text())
        rpc_offset = len(_rpc(inst))
        A.mouse_click(execute)
        A.wait_until(lambda: "Execute" in _rpc(inst)[rpc_offset:], 8, "MariaDB query sent")
        A.mouse_click(stop)
        A.wait_until(lambda: "取消决策：mark-only" in inst.log_text()[text_offset:], 5,
                     "Stop marked before server assigned an available query ID")
        stop_after = round(monotonic() - start, 3)
        expect("sensitive" not in A.states(execute) and "sensitive" not in A.states(stop),
               "both execution controls disabled while cancellation is waiting")
        expect("首批到达" not in inst.log_text()[text_offset:], "server response has yet to arrive")
        A.find_one(page, role_in=("table cell",), name="s21-maria-natural-finish", timeout=12)
        A.wait_enabled(execute, 8, "natural completion and session truth settled")
        completed_after = round(monotonic() - start, 3)
        calls = _rpc(inst)[rpc_offset:]
        expect(calls.count("Execute") == 1 and "Cancel" not in calls,
               "natural completion needs no cancel RPC", calls)
        expect("sensitive" not in A.states(picker), "catalog remains guarded after early Stop")
        _record(inst, "MariaDB natural completion after early Stop", stop_after_seconds=stop_after,
                completed_after_seconds=completed_after, rpc=calls, values=ops.data_rows(page))

    with step("verify_transaction_survived_and_only_explicit_rollback_releases_it"):
        _execute_and_wait(inst, page,
                          "SELECT IF(@@SESSION.in_transaction, 'txn-survived', 'txn-ended');")
        A.find_one(page, role_in=("table cell",), name="txn-survived", timeout=8)
        _execute_and_wait(inst, page, "ROLLBACK;")
        A.wait_enabled(picker, 8, "explicit rollback restores catalog operation")
        _record(inst, "transaction still open on server after early Stop, rollback confirmed")


def test_mariadb_result_toolbar_keeps_empty_result_and_switches_from_other_views(ui_instance, monkeypatch):
    """tabs.query.results, tabs.query.results.views, tabs.query.results.result_picker (R4/R5)."""
    inst, page = _mariadb_query_page(ui_instance, monkeypatch, "r1_maria_result_toolbar")
    ops.write_sql(page, "SELECT 'r1-maria-first' AS marker; SELECT 2 AS empty_col WHERE FALSE; "
                        "SELECT 'r1-maria-third' AS marker;")
    ops.execute_sql(page)
    A.find_one(page, role_in=("table cell",), name="r1-maria-first", timeout=15)
    bar = _toolbar(page)
    with step("real_maria_empty_result_counts_and_remains_available_outside_results"):
        before = len(_rpc(inst))
        expect(ops.result_picker_labels(bar) == ["结果 1", "结果 2", "结果 3"],
               "empty SELECT with columns counts as a genuine result")
        ops.switch_results_tab(bar, "消息")
        expect("r1-maria-first" in ops.messages_log_text(page) and
               "r1-maria-third" in ops.messages_log_text(page), "messages include the entire run")
        expect(A.nm(ops.result_picker(bar)) == "结果 1", "Messages retains the active result")
        expect(_rpc(inst)[before:] == (), "opening the picker and switching views only affect UI")

        ops.pick_result(bar, "结果 2")
        A.wait_until(lambda: ops.active_results_tab(bar) == "结果", 8, "empty result switches to Results")
        A.find_one(page, role_in=("label",), name="空结果集 · 共 0 行", timeout=10)
        ops.switch_results_tab(bar, "摘要")
        expect(A.nm(ops.result_picker(bar)) == "结果 2", "Summary retains the empty result identity")
        ops.pick_result(bar, "结果 3")
        A.find_one(page, role_in=("table cell",), name="r1-maria-third", timeout=15)
        calls = _rpc(inst)[before:]
        expect(calls.count("FetchBatch") == 2 and "Execute" not in calls,
               "only the two previously unread result sets are fetched", calls)
        _record(inst, "MariaDB result toolbar scope and empty result", rpc=calls,
                selected=A.nm(ops.result_picker(bar)), rows=ops.data_rows(page))
