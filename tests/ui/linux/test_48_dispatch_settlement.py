"""Lost successful replies from the real SQLite companion, through the isolated UI."""

from contextlib import closing
import json
from pathlib import Path
import signal
import sqlite3

import pytest

import adapter as A
import ops
from ops import expect, step
from test_10_layout import _backend_pidfd
from test_19_workspace_tabs import cancel_close, expect_active
from test_21_data_page_top_toolbar import button, rpc_count
from test_22_data_page_grid import row_cell
from test_28_sql_workspace_layout import _record, _rpc
from test_34_sql_execution_report import _summary
from test_47_global_status import QUERY, close_summary, open_summary

pytestmark = pytest.mark.sql
SUPPRESSED = "[qa.reply] suppressed successful "
WRITE_UNKNOWN = "写入结果无法确认。"
EXECUTE_UNKNOWN = "SQL 已派发，执行结果无法确认。"
PROFILE = "SettlementSQLite"


def disconnect_companion(inst):
    endpoint = Path(inst.env["SQARVO_ENDPOINT_FILE"])
    pid = json.loads(endpoint.read_text())["pid"]
    with _backend_pidfd(pid, inst.proc.pid) as backend:
        signal.pidfd_send_signal(backend, signal.SIGTERM)


def restart_companion(inst, restart):
    A.click(restart)
    dialog = A.wait_dialog(inst.app, "Sqarvo 需要重启")
    A.click(button(dialog, "重启 Sqarvo"))
    A.wait_until(lambda: inst.log_text().count("state=Connected") == 2, 25,
                 "new companion handshake completed")


def connect_saved(frame):
    row = ops.find_row(frame, PROFILE, "未连接", timeout=15)
    ops.activate_connection_row(row)
    ops.wait_connected(frame, PROFILE, timeout=20)


def edit_connected_profile(inst, frame):
    from test_40_table_design import object_menu

    def connection_label():
        row = ops.find_row(frame, PROFILE, "已连接", timeout=10)
        return A.find_one(row, role_in=("label",), name=PROFILE)

    menu = object_menu(frame, connection_label, "ctx.edit-connection")
    A.window_action(menu, "ctx.edit-connection")
    return A.wait_dialog(inst.app, "编辑连接？")


def start_saved_fixture(inst):
    legacy = inst.home / "config" / "sqarvo" / "Sqarvo" / "connections.json"
    legacy.parent.mkdir(parents=True)
    legacy.write_text(json.dumps({"version": 1, "connections": [{
        "name": PROFILE, "alias": PROFILE, "driver": "sqlite", "file_path": str(inst.db),
        "host": "", "port": 0, "database": "", "username": "", "read_only": False,
        "tls_mode": "disabled", "credential_ref": "",
    }]}), encoding="utf-8")
    # Enable the existing read-only QA RPC trace without replaying startup actions.
    frame = inst.start(extra_args=("--qa-sql-layout-probe",)).frame()
    connect_saved(frame)
    return frame


def open_saved_table(frame, name):
    main = ops.find_row(frame, exact_name="main", timeout=15)
    if ops.find_row(frame, exact_name="Tables") is None:
        ops.expand_tree_row(main)
    if ops.find_row(frame, exact_name=name) is None:
        ops.expand_tree_row(ops.find_row(frame, exact_name="Tables", timeout=15))
    ops.activate_connection_row(ops.find_row(frame, exact_name=name, timeout=15))
    expect_active(frame, name)


def test_connection_edit_discloses_dirty_data_and_rollback(ui_instance):
    """object_tree.ctx_menu.edit_connection.confirm, tabs.close_dialog, tabs.close_dialog.save."""
    inst = ui_instance("edit_connection_data_transaction")
    frame = start_saved_fixture(inst)
    open_saved_table(frame, "widgets")
    row_cell(frame, "10")
    with step("stage_data_inside_a_real_transaction"):
        begin = button(frame, "开始事务")
        A.wait_enabled(begin, 8)
        A.click(begin)
        A.find_one(frame, role_in=("button",), name="取消（不开始事务）", timeout=10)
        A.click(A.query(frame, role_in=("button",), name="开始事务")[-1])
        A.wait_enabled(button(frame, "回滚事务"), 15)
        A.click(button(frame, "新增行：在当前表末尾新增一行"))
        row_cell(frame, "+")

    with step("both_close_paths_disclose_data_and_transaction"):
        A.window_action(frame, "win.close-tab")
        close = A.wait_dialog(inst.app, "关闭标签？")
        A.find_one(close, role_in=("button",), name_contains="保存")
        cancel_close(inst)
        edit = edit_connected_profile(inst, frame)
        for consequence in ("1 行未提交的更改", "回滚该标签的事务"):
            A.find_one(edit, role_in=("label",), name_contains=consequence)
        A.click(button(edit, "取消"))
        A.wait_gone(lambda: A.find_dialog(inst.app, "编辑连接？"), 10, "取消编辑连接")
        row_cell(frame, "+")
        A.wait_enabled(button(frame, "回滚事务"), 8)
        expect("请求释放" not in inst.log_text(), "取消保留事务、草稿及会话")

    with step("confirm_closes_without_dispatched_writes"):
        edit = edit_connected_profile(inst, frame)
        A.click(button(edit, "关闭并编辑"))
        A.wait_dialog(inst.app, "编辑连接", timeout=15)
        expect(rpc_count(inst, "InsertRows") == 0, "并未发送新增行")
        with closing(sqlite3.connect(f"{inst.db.as_uri()}?mode=ro", uri=True)) as db:
            expect(db.execute("SELECT count(*) FROM widgets").fetchone() == (3,),
                   "放弃本地草稿后数据库保持原有三行")


def test_connection_edit_rechecks_an_already_dirty_data_row(ui_instance):
    """object_tree.ctx_menu.edit_connection.confirm, tabs.close_dialog, data_page.grid.cell."""
    from test_24_data_page_editing import entry
    from test_28_sql_workspace_layout import _paused_backend

    inst = ui_instance("edit_changed_dirty_data")
    frame = start_saved_fixture(inst)
    first = ops.open_sql_page(frame)
    A.wait_enabled(button(first, "执行全文"), 10)
    open_saved_table(frame, "widgets")

    def stage_value(before, after):
        A.mouse_click(row_cell(frame, before))
        A.press_keys("F2")
        A.set_text(entry(frame), after)
        A.press_keys("Return")
        row_cell(frame, after)

    stage_value("10", "91")

    with step("replace_the_value_without_changing_the_dirty_row_count"):
        with _paused_backend(inst):
            edit = edit_connected_profile(inst, frame)
            A.find_one(edit, role_in=("label",), name_contains="1 行未提交的更改")
            A.click(button(edit, "关闭并编辑"))
            A.wait_until(lambda: "标签 tab-q1 已移除" in inst.log_text(), 8,
                         "首个标签关闭并等待真实回执")
            stage_value("91", "92")
        A.find_one(frame, role_in=("label",), name_contains="相关标签或关闭影响已变化", timeout=12)
        row_cell(frame, "92")
        expect("断开浏览会话：" not in inst.log_text(), "相同脏行数没有覆盖较新的编辑")
        with closing(sqlite3.connect(f"{inst.db.as_uri()}?mode=ro", uri=True)) as db:
            expect(db.execute("SELECT qty FROM widgets WHERE id=1").fetchone() == (10,),
                   "本地草稿未写入 SQLite")


@pytest.mark.parametrize("recovery", ("reconnect", "refresh"))
def test_insert_only_lost_commit_reply_freezes_draft(ui_instance, monkeypatch, recovery):
    """status_bar.row1.ops.apply, status_bar.row1.ops.refresh, data_page.toolbar.status_cluster,
    tabs.close_dialog, tabs.close_dialog.save, object_tree.ctx_menu.edit_connection.confirm.
    """
    monkeypatch.setenv("SQARVO_QA_DROP_SUCCESS_REPLY", "InsertRows")
    inst = ui_instance("insert_reply_lost")
    with closing(sqlite3.connect(inst.db)) as db, db:
        db.execute("CREATE TABLE receipt_probe (id INTEGER PRIMARY KEY, "
                   "note TEXT NOT NULL DEFAULT 'committed-once')")
    frame = start_saved_fixture(inst)
    open_saved_table(frame, "receipt_probe")

    def read_rows():
        with closing(sqlite3.connect(f"{inst.db.as_uri()}?mode=ro", uri=True)) as db:
            return db.execute("SELECT id, note FROM receipt_probe ORDER BY id").fetchall()

    with step("insert_only_real_success_reply_suppressed"):
        expect(read_rows() == [], "dedicated table starts empty")
        add = button(frame, "新增行：在当前表末尾新增一行")
        A.wait_enabled(add, 8)
        A.click(add)
        row_cell(frame, "+")
        apply = button(frame, "应用更改")
        A.wait_enabled(apply, 8)
        A.click(apply)
        A.wait_until(lambda: SUPPRESSED + "InsertRows" in inst.log_text(), 10,
                     "real successful InsertRows reply suppressed")
        rows = read_rows()
        expect(rows == [(1, "committed-once")], "independent reader sees exactly one committed row", rows)
        expect(rpc_count(inst, "ApplyRowChanges") == 0, "no existing rows were submitted")
        _record(inst, "insert_reply_suppressed", committed_rows=rows)

    with step("switch_tabs_and_try_to_redispatch_frozen_draft"):
        A.find_one(frame, role_in=("label",), name_contains=WRITE_UNKNOWN, timeout=10)
        A.window_action(frame, "win.tab-1")
        A.window_action(frame, "win.tab-2")
        row_cell(frame, "+")
        expect("sensitive" not in A.states(button(frame, "应用更改")), "frozen draft cannot Apply")
        A.press_keys("Control_L", "w")
        dialog = A.wait_dialog(inst.app, "关闭标签？")
        expect(any(WRITE_UNKNOWN in label for label in ops.labels(dialog)),
               "close dialog explains the unknown write outcome")
        expect(not A.query(dialog, role_in=("button",), name_contains="保存"),
               "close dialog has no Save and Close action for an unsettled draft")
        cancel_close(inst)
        A.press_keys("Control_L", "s")
        A.find_one(frame, role_in=("label",), name_contains=WRITE_UNKNOWN, timeout=8)
        rows = read_rows()
        calls = rpc_count(inst, "InsertRows")
        expect(calls == 1 and rows == [(1, "committed-once")],
               "redispatch blocked; still exactly one committed row", (calls, rows))
        _record(inst, "insert_redispatch_blocked", insert_requests=calls, committed_rows=rows)

    if recovery == "refresh":
        with step("cancel_profile_edit_keeps_the_unconfirmed_insert"):
            dialog = edit_connected_profile(inst, frame)
            A.find_one(dialog, role_in=("label",), name_contains=WRITE_UNKNOWN)
            A.click(button(dialog, "取消"))
            A.wait_gone(lambda: A.find_dialog(inst.app, "编辑连接？"), 10, "取消编辑连接")
            row_cell(frame, "+")
            expect(rpc_count(inst, "InsertRows") == 1, "确认框未重试写入")
        with step("explicit_discard_and_refresh_do_not_reapply_the_draft"):
            ops.discard_table_drafts(inst, frame)
            expect("sensitive" not in A.states(button(frame, "应用更改")),
                   "discard does not resend data")
            refresh = button(frame, "刷新当前页")
            A.wait_enabled(refresh, 8)
            A.click(refresh)
            row_cell(frame, "committed-once")
            A.wait_enabled(button(frame, "新增行：在当前表末尾新增一行"), 8)
            rows = read_rows()
            calls = rpc_count(inst, "InsertRows")
            expect(calls == 1 and rows == [(1, "committed-once")],
                   "fresh read settled the page without another write", (calls, rows))
            _record(inst, "insert_discard_refresh", insert_requests=calls, committed_rows=rows)
        return

    with step("companion_disconnect_and_reconnect_do_not_clear_the_draft"):
        disconnect_companion(inst)
        restart = A.find_one(frame, role_in=("button",), name="重启 Sqarvo", timeout=20)
        row_cell(frame, "+")
        expect(WRITE_UNKNOWN in A.description(restart), "disconnection explains the unknown write")
        restart_companion(inst, restart)
        connect_saved(frame)
        A.window_action(frame, "win.tab-2")
        expect_active(frame, "receipt_probe")
        row_cell(frame, "+")
        expect("sensitive" not in A.states(button(frame, "应用更改")),
               "restoring the connection did not enable Apply on the original tab")
        A.press_keys("Control_L", "s")
        rows = read_rows()
        calls = rpc_count(inst, "InsertRows")
        expect(calls == 1 and rows == [(1, "committed-once")],
               "reconnect and tab activation did not resend the draft", (calls, rows))
        _record(inst, "insert_reconnect", insert_requests=calls, committed_rows=rows)


def test_execute_lost_reply_keeps_dispatch_summary_without_results(ui_instance, monkeypatch):
    """G17.10: status_bar.row2.sql, tabs.query.actions, tabs.query.state, tabs.query.results,
    tabs.query.results.message, tabs.query.results.summary, tabs.query.results.close,
    tabs.close_dialog, object_tree.ctx_menu.edit_connection.confirm.
    """
    monkeypatch.setenv("SQARVO_QA_DROP_SUCCESS_REPLY", "Execute")
    inst = ui_instance("execute_reply_lost")
    frame = start_saved_fixture(inst)
    page = ops.open_sql_page(frame)
    sql = "SELECT 'reply-that-must-not-render' AS marker;"
    ops.write_sql(page, sql)
    expect(not ops.sql_summary(frame), "no dispatch summary before Execute")

    with step("execute_dispatched_once_and_success_reply_suppressed"):
        ops.execute_sql(page)
        A.wait_until(lambda: SUPPRESSED + "Execute" in inst.log_text(), 10,
                     "real successful Execute reply suppressed")
        A.find_one(page, role_in=("label",), name=EXECUTE_UNKNOWN, timeout=10)
        expect(not ops.data_rows(page), "unknown Execute has no result rows")
        expect(not any("reply-that-must-not-render" in A.nm(cell)
                       for cell in A.query(page, role_in=("table cell",))),
               "withheld result never reaches the grid")
        expect(not A.query(page, role_in=("label",), name="正在执行…"),
               "terminal outcome clears the executing message")
        message = ops.messages_log_text(page)
        expect("执行结论尚未确认" in message and "> OK" not in message and "Affected rows" not in message,
               "report contains only the unconfirmed outcome", message)
        expect("sensitive" not in A.states(button(page, "关闭结果区")),
               "result close cannot bypass the unsettled-session guard")
        ops.switch_results_tab(page, "摘要")
        summary = _summary(page, "未确认", "已确认影响行数")
        expect(summary["已确认影响行数"] == summary["成功"] == "—",
               "unconfirmed Execute has no success or affected-row counts", summary)

    with step("dispatch_snapshot_visible_and_no_execute_redispatch"):
        popup, actual = open_summary(frame, QUERY)
        expect(actual == sql, "summary contains the exact dispatched SQL")
        close_summary(frame, popup, QUERY)
        run = button(page, "执行全文")
        expect("sensitive" not in A.states(run), "Execute is locked on the unsettled session")
        A.press_keys("Control_L", "Return")
        calls = _rpc(inst).count("Execute")
        expect(calls == 1, "no retry from shortcuts, summary interactions or the worker", calls)
        _record(inst, "execute_reply_suppressed", execute_requests=calls,
                summary=actual, displayed_rows=ops.data_rows(page))

    with step("both_close_paths_disclose_the_unconfirmed_execute"):
        A.window_action(frame, "win.close-tab")
        dialog = A.wait_dialog(inst.app, "关闭标签？")
        A.find_one(dialog, role_in=("label",), name_contains=EXECUTE_UNKNOWN)
        cancel_close(inst)
        dialog = edit_connected_profile(inst, frame)
        A.find_one(dialog, role_in=("label",), name_contains=EXECUTE_UNKNOWN)
        A.click(button(dialog, "取消"))
        A.wait_gone(lambda: A.find_dialog(inst.app, "编辑连接？"), 10, "取消编辑连接")
        expect(A.text_value(ops.editor(page)) == sql and _rpc(inst).count("Execute") == 1,
               "取消保留 SQL，且没有重试执行")

    with step("binding_loss_clears_the_dispatch_summary_without_resending"):
        disconnect_companion(inst)
        A.wait_gone(lambda: ops.sql_summary(frame), 20, "summary cleared on loss of its binding")
        expect(A.text_value(ops.editor(page)) == sql, "editor draft survives binding loss")
        expect(not ops.data_rows(page) and _rpc(inst).count("Execute") == 1,
               "no row presentation or resend on disconnect")
        restart_companion(inst, A.find_one(page, role_in=("button",), name="重启 Sqarvo", timeout=20))
        A.click(A.find_one(page, role_in=("button",), name="重新连接", timeout=20))
        A.wait_enabled(run, 15)
        calls_after_rebind = _rpc(inst).count("Execute")
        rebound_summary = ops.sql_summary(frame)
        expect(not rebound_summary and calls_after_rebind == 1,
               "rebound session starts with no dispatch summary and did not replay the SQL")
        ops.write_sql(page, "SELECT 'new-session-ok';")
        ops.execute_sql(page)
        A.find_one(page, role_in=("table cell",), name="new-session-ok", timeout=15)
        calls_after_explicit_run = _rpc(inst).count("Execute")
        expect(calls_after_explicit_run == 2, "one explicit new execution succeeds after rebind")
        _record(inst, "execute_rebound", calls_after_rebind=calls_after_rebind,
                rebound_summary=rebound_summary, calls_after_explicit_run=calls_after_explicit_run)
