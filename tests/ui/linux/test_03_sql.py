"""SQL 编辑执行与结果校验（任务 §6.4、§6.5）。"""
from contextlib import closing
import json
import re
import sqlite3

import pytest

import adapter as A
import ops
from ops import expect, step
from test_22_data_page_grid import drag_edge, header

pytestmark = pytest.mark.sql

SQL = "SELECT id, name, qty FROM widgets ORDER BY id"


def _run_query(app, sql):
    frame = app.frame()
    with step("open_sql_page"):
        page = ops.open_sql_page(frame)
    with step("type_sql"):
        ops.write_sql(page, sql)
    with step("execute"):
        ops.execute_sql(page)
    return frame, page


def test_qa_execute_and_followup(ui_instance):
    """注册表组件: tabs.query.actions, tabs.query.editor。"""
    app = ui_instance("qa_sql")
    first = app.home / "first.sql"
    second = app.home / "second.sql"
    first.write_text("INSERT INTO widgets (name, qty) VALUES ('qa first', 71);")
    second.write_text("SELECT qty FROM widgets WHERE name = 'qa first';")
    app.start(autoconnect=True, extra_args=(
        "--qa-sql-file", str(first), "--qa-execute",
        "--qa-second-sql-file", str(second), "--qa-execute-again-after-ms", "1000",
    ))
    frame = app.frame()
    with step("qa_executes_on_ready_tab_and_then_runs_followup"):
        A.wait_until(lambda: ops.query_tab_names(frame), 10, "QA 查询标签")
        page = ops.active_query_page(frame, ops.query_tab_names(frame)[0])
        rows = ops.wait_query_done(page)
        expect(rows == [["1", "71"]], "第二条 SQL 能读取首轮写入的值", rows)
        expect(app.log_text().count("[query] SQL 共 ") == 2, "首轮与后续各执行一次", app.log_text())


def test_selection_rerun_after_commit(ui_instance):
    """注册表组件: tabs.query.actions, tabs.query.editor。"""
    app = ui_instance("selection_commit").start(autoconnect=True)
    frame = app.frame()
    ops.wait_connected(frame, "uitest.db")
    page = ops.open_sql_page(frame)
    try:
        with step("run_editable_selection"):
            before = "SELECT 'outside';\n"
            editor = ops.write_sql(page, before + SQL)
            _select_sql(editor, len(before), len(before + SQL))
            button = _execute_selected_button(page)
            A.wait_enabled(button, 10)
            edit_offset = len(app.log_text())
            A.click(button)
            ops.wait_query_done(page, min_rows=3)
            different = "SELECT 'different';"
            ops.write_sql(page, different)
            _select_sql(editor, 0, len(different))
        with step("apply_keeps_the_result_then_refresh_uses_last_executed_sql"):
            ops.wait_query_editable(app, edit_offset)
            quantity = A.find_one(page, role_in=("table cell",), name="10")
            A.mouse_click(quantity)
            A.press_keys("F2")
            field = A.find_one(page, role_in=("entry", "text"), name="格内值", timeout=8)
            A.set_text(field, "91")
            A.press_keys("Return")
            A.find_one(page, role_in=("table cell",), name="91", timeout=8)
            apply = A.find_one(frame, role_in=("button",), name="应用：提交所有脏行的变更")
            A.wait_enabled(apply, 10, "结果草稿可提交")
            A.click(apply)
            A.wait_until(lambda: "行变更已提交：影响 1 行" in app.log_text(), 12, "实际写入成功")
            with closing(sqlite3.connect(app.db)) as db:
                expect(db.execute("SELECT qty FROM widgets WHERE id=1").fetchone() == (91,),
                       "独立 SQLite 连接读取已提交值")
            expect(app.log_text().count("[query] SQL 共 ") == 1, "应用不自动重放 SQL")
            refresh = A.find_one(frame, role_in=("button",), name="刷新查询结果")
            A.wait_enabled(refresh, 10, "原结果刷新可用")
            A.click(refresh)
            A.wait_until(lambda: app.log_text().count("[query] SQL 共 ") == 2, 12, "显式执行原查询")
            A.wait_until(lambda: len(ops.data_rows(page)) == 3
                         and ops.data_rows(page)[0][-1] == "91", 15,
                         "从原执行快照重新读取的结果包含已提交的值")
            expect(A.text_value(editor) == different, "编辑器保留新的 SQL", A.text_value(editor))
    finally:
        _close(frame)


def edit_connection_action(frame):
    from test_40_table_design import object_menu

    def connection_label():
        row = ops.find_row(frame, "uitest.db", timeout=10)
        return A.find_one(row, role_in=("label",), name="uitest.db")

    menu = object_menu(frame, connection_label, "ctx.edit-connection")
    A.window_action(menu, "ctx.edit-connection")


def test_review_combined_close_keeps_sql_and_result_edits(ui_instance):
    """tabs.query.results.grid, tabs.strip.tab.close, tabs.close_dialog, shell.window,
    object_tree.ctx_menu.edit_connection, object_tree.ctx_menu.edit_connection.confirm.
    """
    from test_28_sql_workspace_layout import _paused_backend

    app = ui_instance("close_sql_result").start(autoconnect=True)
    frame = app.frame()
    ops.wait_connected(frame, "uitest.db")
    page = ops.open_sql_page(frame)
    editor = ops.write_sql(page, SQL)
    A.wait_enabled(A.find_one(page, role_in=("button",), name="执行全文"), 10)
    edit_offset = len(app.log_text())
    ops.execute_sql(page)
    with step("edit_result_through_its_native_cell"):
        ops.wait_query_editable(app, edit_offset)
        name = A.find_one(page, role_in=("table cell",), name="nut")
        label = A.find_one(name, role_in=("label",))
        A.mouse_click(label)
        A.wait_until(lambda: "selected" in A.states(label), 5, "结果单元格原生选中")
        A.press_keys("Escape")
        A.wait_until(lambda: "selected" not in A.states(label), 5, "Esc 清除结果选中")
        quantity = A.find_one(page, role_in=("table cell",), name="10")
        A.mouse_click(quantity)
        A.press_keys("F2")
        field = A.find_one(page, role_in=("entry", "text"), name="格内值", timeout=8)
        A.set_text(field, "91")
        A.press_keys("Return")
        A.find_one(page, role_in=("table cell",), name="91", timeout=8)
    apply = A.find_one(frame, role_in=("button",), name="应用：提交所有脏行的变更", timeout=10)
    A.wait_enabled(apply, 12)
    before = ops.data_rows(page)
    for action, heading, reasons in (
        ("win.close-tab", "关闭标签？", ("未保存 SQL", "结果中的待提交更改")),
        ("window.close", "有未提交的更改", ("未保存的 SQL", "待提交的结果更改")),
    ):
        A.window_action(frame, action)
        dialog = A.wait_dialog(app.app, heading)
        for reason in reasons:
            A.find_one(dialog, role_in=("label",), name_contains=reason)
        A.click(A.find_one(dialog, role_in=("button",), name="取消"))
        A.wait_gone(lambda: A.find_dialog(app.app, heading), 10, "放弃确认已取消")
        expect(A.text_value(editor) == SQL, "取消保留 SQL")
        expect("sensitive" in A.states(apply) and ops.data_rows(page) == before,
               "取消保留待提交结果和提交能力")
    expect("请求释放" not in app.log_text(), "取消没有申请释放会话")

    def edit_connection():
        edit_connection_action(frame)
        return A.wait_dialog(app.app, "编辑连接？")

    with step("cancel_connection_edit_preserves_sql_results_and_sessions"):
        dialog = edit_connection()
        for reason in ("未保存 SQL", "结果中的待提交更改"):
            A.find_one(dialog, role_in=("label",), name_contains=reason)
        A.press_keys("Escape")
        A.wait_gone(lambda: A.find_dialog(app.app, "编辑连接？"), 10, "编辑确认已取消")
        expect(A.text_value(editor) == SQL, "取消保留 SQL")
        expect("sensitive" in A.states(apply) and ops.data_rows(page) == before,
               "取消保留可提交的结果草稿")
        expect("请求释放" not in app.log_text(), "取消没有申请释放会话")

    with step("edit_waits_for_real_session_release_before_opening_profile"):
        with _paused_backend(app):
            pending = ops.open_sql_page(frame)
            ops.write_sql(pending, "SELECT 2")
            run = A.find_one(pending, role_in=("button",), name="执行全文")
            expect("sensitive" not in A.states(run), "第二个标签的连接尚未结算")
            dialog = edit_connection()
            A.find_one(dialog, role_in=("label",), name_contains=A.nm(pending))
            A.click(A.find_one(dialog, role_in=("button",), name="关闭并编辑"))
            A.wait_until(lambda: "请求释放" in app.log_text(), 8, "关闭已请求释放标签会话")
            expect(not A.find_dialog(app.app, "编辑连接"), "释放尚未确认时没有打开档案编辑器")
            expect("断开浏览会话：" not in app.log_text(), "标签会话尚未释放时不关闭浏览会话")
        A.wait_dialog(app.app, "编辑连接", timeout=15)
        log = app.log_text()
        expect(log.count("的会话已释放") == 2
               and log.rindex("的会话已释放") < log.index("的浏览会话已断开"),
               "先确认两个标签的会话释放，再确认浏览会话断开")
        expect(not A.find_dialog(app.app, "关闭标签？"), "已明确批准丢弃的标签没有再次确认")
        expect(not ops.query_tab_names(frame), "已关闭目标连接的查询标签")
        with closing(sqlite3.connect(f"{app.db.as_uri()}?mode=ro", uri=True)) as db:
            expect(db.execute("SELECT qty FROM widgets WHERE id=1").fetchone() == (10,),
                   "独立 SQLite 连接核对关闭没有写入草稿")


def test_connection_edit_rechecks_same_prompt_after_earlier_release(ui_instance):
    """object_tree.ctx_menu.edit_connection.confirm, tabs.close_dialog, tabs.query.editor."""
    from test_28_sql_workspace_layout import _paused_backend

    app = ui_instance("edit_same_prompt").start(autoconnect=True)
    frame = app.wait_autoconnected()
    first = ops.open_sql_page(frame)
    A.wait_enabled(A.find_one(first, role_in=("button",), name="执行全文"), 10)
    second = ops.open_sql_page(frame)
    ops.write_sql(second, "SELECT 1")
    A.wait_enabled(A.find_one(second, role_in=("button",), name="执行全文"), 10)
    title = A.nm(second)

    with step("edit_an_already_dirty_tab_while_the_previous_release_is_pending"):
        with _paused_backend(app):
            edit_connection_action(frame)
            dialog = A.wait_dialog(app.app, "编辑连接？")
            A.find_one(dialog, role_in=("label",), name_contains="未保存 SQL")
            A.click(A.find_one(dialog, role_in=("button",), name="关闭并编辑"))
            A.wait_until(lambda: "标签 tab-q1 已移除" in app.log_text(), 8,
                         "首个标签已经摘页，释放回执仍在等待")
            A.window_action(frame, "win.tab-2")
            ops.write_sql(ops.active_query_page(frame, title), "SELECT 2")
        A.wait_until(lambda: "标签 tab-q1 的会话已释放" in app.log_text(), 15,
                     "首个标签收到真正的释放回执")
        A.find_one(frame, role_in=("label",), name_contains="相关标签或关闭影响已变化", timeout=10)
        expect(A.text_value(ops.editor(ops.active_query_page(frame, title))) == "SELECT 2",
               "仍是一个未保存 SQL 草稿，新的内容被保留")
        expect("断开浏览会话：" not in app.log_text(), "过期批量批准未断开浏览会话")


def test_connection_edit_rechecks_rebind_started_after_approval(ui_instance):
    """object_tree.ctx_menu.edit_connection.confirm, tabs.query.connection_picker, tabs.close_dialog."""
    from test_28_sql_workspace_layout import _paused_backend

    app = ui_instance("edit_then_rebind")
    peer = app.db.with_name("peer.sqlite")
    with closing(sqlite3.connect(peer)) as db, db:
        db.execute("CREATE TABLE rebind_probe (value TEXT)")
        db.execute("INSERT INTO rebind_probe VALUES ('peer-binding')")
    saved = app.home / "config" / "sqarvo" / "Sqarvo" / "connections.json"
    saved.parent.mkdir(parents=True)
    saved.write_text(json.dumps({"version": 1, "connections": [{
        "name": "Peer", "alias": "Peer", "driver": "sqlite", "file_path": str(peer),
        "host": "", "port": 0, "database": "", "username": "", "read_only": True,
        "tls_mode": "disabled", "credential_ref": "",
    }]}), encoding="utf-8")
    frame = app.start(autoconnect=True).wait_autoconnected()
    first = ops.open_sql_page(frame)
    A.wait_enabled(A.find_one(first, role_in=("button",), name="执行全文"), 10)
    second = ops.open_sql_page(frame)
    sql = "SELECT value FROM rebind_probe"
    ops.write_sql(second, sql)
    A.wait_enabled(A.find_one(second, role_in=("button",), name="执行全文"), 10)
    title = A.nm(second)

    with step("profile_change_while_an_earlier_tab_is_awaiting_release"):
        with _paused_backend(app):
            edit_connection_action(frame)
            dialog = A.wait_dialog(app.app, "编辑连接？")
            A.find_one(dialog, role_in=("label",), name_contains="未保存 SQL")
            A.click(A.find_one(dialog, role_in=("button",), name="关闭并编辑"))
            A.wait_until(lambda: "标签 tab-q1 已移除" in app.log_text(), 8,
                         "首个标签已摘页")
            A.window_action(frame, "win.tab-2")
            page = ops.active_query_page(frame, title)
            picker = A.find_one(page, role_in=("combo box",))
            A.click(A.find_one(picker, role_in=("toggle button",)))
            A.find_one(picker, role_in=("label",), name="Peer", timeout=5)
            options = [row for row in A.query(picker, role_in=("list item",))
                       if "showing" in A.states(row)]
            peer_index = next(index for index, row in enumerate(options)
                              if A.query(row, role_in=("label",), name="Peer"))
            A.press_keys("Home")
            for _ in range(peer_index):
                A.press_keys("Down")
            rebind_offset = len(app.log_text())
            A.press_keys("Return")
            A.wait_until(lambda: "[tabs] 标签 tab-q2 重绑连接"
                         in app.log_text()[rebind_offset:].splitlines(), 5,
                         "第二个标签已经提交重绑，旧回执尚未到达")
        A.find_one(frame, role_in=("label",), name_contains="相关标签或关闭影响已变化", timeout=10)
        page = ops.active_query_page(frame, title)
        expect(A.text_value(ops.editor(page)) == sql, "旧批准失效后保留原 SQL")
        ops.execute_sql(page)
        A.find_one(page, role_in=("table cell",), name="peer-binding", timeout=10)
        expect("断开浏览会话：" not in app.log_text(), "保留源档案的浏览会话")


def test_connection_edit_waits_for_detached_tab_release(ui_instance):
    """object_tree.ctx_menu.edit_connection, object_tree.ctx_menu.edit_connection.confirm, tabs.close_dialog."""
    from test_28_sql_workspace_layout import _paused_backend

    app = ui_instance("edit_pending_tab_close").start(autoconnect=True)
    frame = app.wait_autoconnected()
    page = ops.open_sql_page(frame)
    A.wait_enabled(A.find_one(page, role_in=("button",), name="执行全文"), 10)

    with step("ordinary_close_does_not_hide_an_outstanding_tab_release"):
        with _paused_backend(app):
            A.window_action(frame, "win.close-tab")
            A.wait_until(lambda: "标签 tab-q1 已移除" in app.log_text(), 8, "标签已摘页")
            edit_connection_action(frame)
            notice = A.wait_dialog(app.app, "请等待正在进行的连接或标签操作结束，再编辑连接。")
            A.click(A.find_one(notice, role_in=("button",), name="知道了"))
        A.wait_until(lambda: "标签 tab-q1 的会话已释放" in app.log_text(), 15, "已收到标签释放回执")


def test_connection_edit_retries_unknown_browse_release(ui_instance, monkeypatch):
    """object_tree.tree.row.conn, object_tree.ctx_menu.edit_connection, object_tree.ctx_menu.edit_connection.confirm."""
    from test_28_sql_workspace_layout import _paused_backend

    monkeypatch.setenv("SQARVO_QA_DROP_SUCCESS_REPLY", "BrowseDisconnect")
    app = ui_instance("edit_unknown_browse_close").start(autoconnect=True)
    frame = app.wait_autoconnected()

    with step("retry_waits_for_the_original_browse_session_receipt"):
        edit_connection_action(frame)
        dialog = A.wait_dialog(app.app, "编辑连接？")
        A.click(A.find_one(dialog, role_in=("button",), name="关闭并编辑"))
        notice = A.wait_dialog(app.app, "浏览会话断开尚未确认，无法继续编辑连接。", timeout=15)
        expect("[qa.reply] suppressed successful BrowseDisconnect" in app.log_text(),
               "真实断开成功回执已在工作区处理前抑制")
        A.click(A.find_one(notice, role_in=("button",), name="知道了"))
        ops.find_row(frame, "uitest.db", "断开未确认", timeout=5)
        with _paused_backend(app):
            edit_connection_action(frame)
            dialog = A.wait_dialog(app.app, "编辑连接？")
            A.find_one(dialog, role_in=("label",), name_contains="重试原浏览会话")
            A.click(A.find_one(dialog, role_in=("button",), name="关闭并编辑"))
            A.wait_until(lambda: app.log_text().count("断开浏览会话：") == 2,
                         5, "重试已发出断开请求")
            expect(not A.find_dialog(app.app, "编辑连接"), "重试也等待成功回执")
        A.wait_dialog(app.app, "编辑连接", timeout=15)
        requests = re.findall(r"断开浏览会话：[^\n]*（连接 ([^，]+)，请求", app.log_text())
        expect(len(requests) == 2 and requests[0] == requests[1],
               "两次请求都针对同一浏览会话", requests)


def test_execute_sql(app_connected):
    """执行 SELECT：结果网格按行返回，行数正确。

    注册表组件: tabs.query.editor, tabs.query.actions, tabs.query.results.grid。
    """
    frame, page = _run_query(app_connected, SQL)
    with step("verify_result"):
        rows = ops.wait_query_done(page, min_rows=3, timeout=20)
        expect(len(rows) == 3, "3 rows", f"{len(rows)} rows")


def test_query_result_values(app_connected):
    """结果值逐格核对：id/name/qty 与建库夹具一致。

    注册表组件: tabs.query.results.grid, tabs.query.results.header。
    """
    frame, page = _run_query(app_connected, SQL)
    with step("verify_values"):
        rows = ops.wait_query_done(page, min_rows=3, timeout=20)
        for title in ("id · INTEGER", "name · TEXT", "qty · INTEGER"):
            A.find_one(page, role_in=("column header", "filler"), name=title)
        cells = {c for r in rows for c in r}
        expect({"bolt", "nut", "gear"} <= cells,
               "结果包含 bolt/nut/gear 三行", sorted(cells)[:12])
        expect({"10", "20", "5"} <= cells,
               "qty 值 10/20/5 出现在结果里", sorted(cells)[:12])

    with step("query_preserves_typed_value_descriptions"):
        ops.write_sql(page, "SELECT NULL AS v UNION ALL SELECT '' UNION ALL SELECT 'NULL' "
                      "UNION ALL SELECT 123 UNION ALL SELECT x'00ff' "
                      "UNION ALL SELECT 'truncated-' || hex(zeroblob(35000))")
        ops.execute_sql(page)

        def description(cell):
            return A.find_one(cell, role_in=("label",)).get_description() or ""

        truncated = A.find_one(page, role_in=("table cell",), name_contains="truncated-", timeout=20)
        nulls = A.query(page, role_in=("table cell",), name="NULL")
        expect(sorted("SQL NULL" in description(cell) for cell in nulls) == [False, True],
               "结果网格区分 SQL NULL 与普通文本 NULL")
        empty = A.find_one(page, role_in=("table cell",), name='""')
        expect("空字符串" in description(empty), "结果网格保留空字符串语义")
        A.find_one(page, role_in=("table cell",), name="123")
        A.find_one(page, role_in=("table cell",), name_contains="0x00 FF")
        expect("被截断" in description(truncated), "结果网格保留服务端截断说明")


def test_query_result_scroll_loads_later_batches(ui_instance):
    """tabs.query.results.grid, tabs.query.results.more: follow-up results remain scrollable."""
    app = ui_instance("sql_stream")
    script = app.home / "stream.sql"
    script.write_text("WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL "
                      "SELECT n+1 FROM seq WHERE n < 1201) SELECT 'stream-' || n FROM seq;")
    app.start(autoconnect=True, extra_args=("--qa-sql-file", str(script), "--qa-execute",
                                          "--qa-scroll-to-row", "1200"))
    frame = app.frame()
    with step("stream_scroll_to_later_result"):
        A.wait_until(lambda: "已滚动到第 1200 行（已加载 1201 行）" in app.log_text(), 20,
                     "按批读取后滚到最后一个结果")
        A.find_one(frame, role_in=("table cell",), name="stream-1201", timeout=8)


def test_result_column_widths_follow_stream_and_keep_manual_width(ui_instance):
    """tabs.query.results.grid, tabs.query.results.header, tabs.query.results.more."""
    app = ui_instance("sql_stream_width").start(
        autoconnect=True, extra_args=("--tier", "compact", "--window-size", "1440x850"),
    )
    ops.wait_connected(app.frame(), "uitest.db")
    _, page = _run_query(app, "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL "
                             "SELECT n+1 FROM seq WHERE n < 1201) "
                             "SELECT CASE WHEN n=1201 THEN hex(zeroblob(80)) "
                             "ELSE 'v-' || n END AS v, CASE WHEN n=1201 THEN hex(zeroblob(80)) "
                             "ELSE 'w' END AS w FROM seq")
    title = lambda: header(page, "v · unsupported")

    def scroll_to_end(end):
        pane = A.find_one(page, role_in=("tree table",), timeout=8).get_parent()
        scrollbar = A.wait_until(lambda: next((bar for bar in A.query(pane, role_in=("scroll bar",))
                                               if {"vertical", "showing"} <= A.states(bar)), None),
                                 8, "result scrollbar")
        limit = (A.Atspi.Value.get_maximum_value if end else A.Atspi.Value.get_minimum_value)
        expect(A.Atspi.Value.set_current_value(scrollbar, limit(scrollbar)),
               "the native scrollbar accepts the end position")

    with step("drag_while_streaming_then_load_a_long_value_offscreen"):
        initial = _wait_width(app, "v", "auto")
        initial_w = _wait_width(app, "w", "auto")
        before = _width_events(app, "v", "manual")
        drag_edge(title())
        manual = _wait_width(app, "v", "manual", len(before))
        expect(manual > initial, "native edge drag records a manual override", manual)
        for _ in range(4):
            if "结果读完，共 1201 行" in app.log_text():
                break
            previous = app.log_text().count("批次到达：语句")
            scroll_to_end(True)
            A.wait_until(lambda: app.log_text().count("批次到达：语句") > previous
                         or "结果读完，共 1201 行" in app.log_text(),
                         10, "native scroll loads one more batch")
        scroll_to_end(True)
        A.wait_until(lambda: "结果读完，共 1201 行" in app.log_text(), 12, "all batches loaded")
        A.find_one(page, role_in=("table cell",), name="1201", timeout=10)
        expect(_wait_width(app, "w", "auto", 1) > initial_w,
               "a later batch expands an automatic column")
        expect(_width_events(app, "v", "auto") == [initial],
               "a later batch leaves the manually resized column alone")

    with step("fit_uses_all_loaded_rows_and_never_fetches"):
        scroll_to_end(False)
        A.find_one(page, role_in=("table cell",), name="v-1", timeout=8)
        before = app.log_text().count("[qa.rpc] dispatch")
        # Use the adjacent title's left edge, which owns the shared boundary
        # even when the first column has been dragged far past the header text.
        A.mouse_click(header(page, "w · unsupported"), horizontal_fraction=0.0, count=2)
        fitted = _wait_width(app, "v", "fit")
        expect(fitted == _width_events(app, "w", "auto")[-1] > initial,
               "fit uses the long final row even when it is outside the viewport", fitted)
        expect(app.log_text().count("[qa.rpc] dispatch") == before, "fit makes no RPC")


def _width_events(app, column, event):
    pattern = rf"\[query\.width\] {event} {re.escape(column)}=(\d+)"
    return [int(width) for width in re.findall(pattern, app.log_text())]


def _wait_width(app, column, event, previous=0):
    return A.wait_until(lambda: _width_events(app, column, event)[previous:] or None,
                        12, f"{column} has a new {event} width")[-1]


def test_result_column_widths_are_isolated_and_restore_across_density(ui_instance):
    """tabs.query.results.grid, tabs.query.results.header, tabs.query.results.result_picker."""
    app = ui_instance("sql_width_identity").start(autoconnect=True, extra_args=("--tier", "compact"))
    ops.wait_connected(app.frame(), "uitest.db")
    frame, page = _run_query(app, "SELECT 'first' AS v, 'a' AS tail; "
                             "SELECT 'second' AS v, 'b' AS tail")
    with step("result_slots_own_their_manual_widths"):
        A.find_one(page, role_in=("table cell",), name="first", timeout=12)
        _wait_width(app, "v", "auto")
        drag_edge(header(page, "v · unsupported"))
        first = _wait_width(app, "v", "manual")
        ops.pick_result(page, "结果 2")
        A.find_one(page, role_in=("table cell",), name="second", timeout=12)
        _wait_width(app, "v", "auto", 1)
        count = len(_width_events(app, "v", "manual"))
        drag_edge(header(page, "v · unsupported"), delta=35)
        second = _wait_width(app, "v", "manual", count)
        expect(first != second, "identical column names can have independent overrides")
        ops.pick_result(page, "结果 1")
        expect(_wait_width(app, "v", "restore") == first, "restores the first result's override")

    with step("new_tab_and_density_round_trip"):
        other = ops.open_sql_page(frame)
        auto_count = len(_width_events(app, "v", "auto"))
        ops.write_sql(other, "SELECT 'separate tab' AS v, 'c' AS tail")
        ops.execute_sql(other)
        A.find_one(other, role_in=("table cell",), name="separate tab", timeout=12)
        _wait_width(app, "v", "auto", auto_count)
        A.window_action(frame, "win.tab-prev")
        A.find_one(page, role_in=("table cell",), name="first", timeout=12)
        # Different tiers exercise width state and operation routing without comparing geometry.
        for tier in ("comfortable", "large", "compact"):
            count = len(_width_events(app, "v", f"density-{tier}"))
            A.window_action(frame, f"win.tier-{tier}")
            current = _wait_width(app, "v", f"density-{tier}", count)
            if tier == "compact":
                expect(current == first, "round trip restores the user's original width", current)
        restored = len(_width_events(app, "v", "restore"))
        ops.pick_result(page, "结果 2")
        expect(_wait_width(app, "v", "restore", restored) == second,
               "inactive result kept its own original width across tier changes")


def test_error_query_shows_failure_state(app_connected):
    """错误 SQL：进入明确的失败态而不是假装成功（根 AGENTS §3 状态可见）。

    注册表组件: tabs.query.state, tabs.query.actions。
    """
    frame, page = _run_query(app_connected, "SELECT * FROM no_such_table_xyz")
    with step("verify_error_state"):
        def probe():
            texts = ops.labels(page)
            return [t for t in texts
                    if "失败" in t or "错误" in t]
        msgs = A.wait_until(probe, 15, "错误提示文案出现在界面")
        expect(bool(msgs), "查询失败时有可见的错误文案", msgs)
        rows = ops.data_rows(page)
        expect(len(rows) == 0, "失败查询不产生结果行", f"{len(rows)} rows")


# ---- #231：结果区定稿版式（消息 / 摘要 / 结果；无独立语句切换控件行） --------
#
# 版式真值：Issue #231 维护者「范围修订（确认 #2）」。行为真值：注册表
# tabs.query.results（默认页规则）、tabs.query.results.views（三页签）、
# tabs.query.results.message（逐语句日志）、tabs.query.results.summary（运行摘要）、
# tabs.query.results.result_picker（多结果集折叠）。
# tabs.query.results.statements（语句切换控件）已退役（status=removed）：结果区不再有
# 页签下方的独立控件行，「结果」页签恒为 1 枚，多结果集靠页内下拉折叠。
#
# 只断言交互与功能（可访问性名称、状态流转、行数、文本形态），不做样式断言（ADR 0029）。

MULTI_INSERT = "\n".join(
    f"INSERT INTO widgets (name, qty)\nVALUES ('m{i}', {i});" for i in range(20)
)

# 维护者 4 语句样例的等价脚本：2 条多行 INSERT + 2 条 SELECT（2 个结果集）。
FOUR_STATEMENTS = "\n".join([
    "INSERT INTO widgets (name, qty)\nVALUES ('qa1', 1);",
    "INSERT INTO widgets (name, qty)\nVALUES ('qa2', 2);",
    "SELECT id, name FROM widgets ORDER BY id LIMIT 1;",
    "SELECT id, name FROM widgets ORDER BY id LIMIT 2;",
])

# 全写脚本（没有结果集 → 页签条上不出现「结果」）。
ALL_WRITE = "\n".join([
    "INSERT INTO widgets (name, qty) VALUES ('w1', 1);",
    "INSERT INTO widgets (name, qty) VALUES ('w2', 2);",
])

# 消息页耗时行形态：`> Query Time: 0.004 seconds`（三位小数秒，整数运算出值）。
MESSAGE_TIME_RE = re.compile(r"^> Query Time: \d+\.\d{3} seconds$")
CLOCK_RE = re.compile(r"^\d{2}:\d{2}:\d{2}$")
DURATION_RE = re.compile(r"^\d+\.\d{3} s$")


def _close(frame):
    """用例用完关掉自己开的查询标签（模块共用实例，有会话标签上限 8）。"""
    try:
        ops.close_current_query_tab(frame, discard_sql=True)
    except Exception:
        pass


def _require_width(acc, what):
    """控件外框宽；AT-SPI 接口拿不到时按 BLOCKED skip（不把缺失当通过）。"""
    width = ops.widget_width(acc)
    if width is None:
        pytest.skip(f"BLOCKED：AT-SPI Component.get_extents 在本环境拿不到{what}宽度")
        raise RuntimeError("unreachable")  # pytest.skip 已抛出；仅为类型收窄
    return int(width)


def test_results_view_tabs_exist_and_switch(app_connected):
    """三枚页签存在、可切；「结果」页回到网格时行数与 SELECT 一致；N=1 无结果集下拉。

    注册表组件: tabs.query.results、tabs.query.results.views（a11y 组名「结果视图页签」）、
    tabs.query.results.message、tabs.query.results.summary、
    tabs.query.results.result_picker（单个结果集时不出现）。
    """
    frame, page = _run_query(app_connected, SQL)
    with step("tabs_exist"):
        ops.results_tab_group(frame)
        for name in ops.RESULTS_TABS:
            ops.results_tab(page, name)
        # 单语句 SELECT：默认页 =「结果」（tabs.query.results 的 default_tab_for 规则）
        A.wait_until(lambda: ops.active_results_tab(page) == "结果", 15,
                     "单语句 SELECT 默认落「结果」页")
    with step("single_result_set_has_no_picker"):
        triggers = [A.nm(control) for control in A.query(page, role_in=(ops.RESULT_PICKER_ROLE,))
                    if "showing" in A.states(control)]
        expect(not any(name.startswith(ops.RESULT_PICKER_PREFIX) for name in triggers),
               "只有 1 个结果集时没有「结果 N」下拉", triggers)
    with step("switch_summary"):
        ops.switch_results_tab(page, "摘要")
        A.wait_until(lambda: ops.summary_pairs(page).get("已执行语句") == "1", 15,
                     "摘要页收到一条语句的真实回执")
        pairs = ops.summary_pairs(page)
        expect(pairs.get("成功") == "1" and pairs.get("失败") == "0",
               "摘要：成功 1 / 失败 0（单语句 SELECT）", pairs)
    with step("switch_messages"):
        ops.switch_results_tab(page, "消息")
        text = ops.messages_log_text(page)
        lines = [l for l in text.splitlines() if l.strip()]
        expect(lines[0].strip() == SQL,
               "消息页首段是完整 SQL（不再是「1 · SELECT · …」摘要行）", lines[0])
        expect(any(l.strip() == "> OK" for l in lines),
               "查询类语句的结论行是「> OK」", lines[:4])
    with step("switch_back_results"):
        ops.switch_results_tab(page, "结果")
        rows = ops.wait_query_done(page, min_rows=3, timeout=15)
        # AT-SPI 子树唯一枚举：换原生 gtk::Stack 后每个节点恰好 1 份（不再有
        # AdwViewStack 时代的 3 份重复），故按去重后行数断言功能事实。
        distinct = {tuple(r) for r in rows}
        expect(len(distinct) == 3, "回到「结果」页网格去重后 3 行",
               f"{len(distinct)} distinct of {len(rows)}")


def test_multi_insert_message_and_summary(app_connected):
    """20 条多行 INSERT：默认落「消息」；消息 20 段（逐段结论+耗时）；摘要 20 · 20 · 0。

    注册表组件: tabs.query.results（默认页规则）、tabs.query.results.message、
    tabs.query.results.summary、tabs.query.results.views（全写脚本无「结果」页签）。
    """
    frame, page = _run_query(app_connected, MULTI_INSERT)
    try:
        with step("default_tab_messages"):
            A.wait_until(lambda: "selected" in A.states(ops.results_tab(page, "消息")), 30,
                         "全写脚本默认页签=消息")
            expect(ops.active_results_tab(page) == "消息",
                   "默认落「消息」页（default_tab_for：无结果集全写 → messages）",
                   ops.active_results_tab(page))
            tabs = [A.nm(t) for t in A.query(page, role_in=("page tab",))]
            expect(tabs == ["消息", "摘要"],
                   "全写脚本页签只有「消息」「摘要」（没有结果集就没有「结果」页签）",
                   tabs)
        with step("messages_20_blocks"):
            text = A.wait_until(
                lambda: log if (log := ops.messages_log_text(page)).count("> Affected rows: 1") == 20
                else None,
                25, "二十条写入的真实回执",
            )
            blocks = text.split("\n\n")
            expect(len(blocks) == 20, "消息页 20 段（语句之间空一行）",
                   f"{len(blocks)} blocks")
            lines = text.splitlines()
            affected = [l.strip() for l in lines if l.strip() == "> Affected rows: 1"]
            times = [l.strip() for l in lines if l.strip().startswith("> Query Time:")]
            expect(len(affected) == 20,
                   "20 条写语句各一行「> Affected rows: 1」", len(affected))
            expect(len(times) == 20 and all(MESSAGE_TIME_RE.match(t) for t in times),
                   "20 行「> Query Time: N.NNN seconds」（三位小数秒）", times[:3])
            expect([line for line in lines if line.startswith("语句 ")]
                   == [f"语句 {number}" for number in range(1, 21)],
                   "20 个可靠语句序号，顺序与服务端响应一致")
            expect(not any("> Error:" in l for l in lines),
                   "成功脚本没有「> Error:」行",
                   [l for l in lines if "> Error:" in l][:3])
        with step("summary_counts"):
            ops.switch_results_tab(page, "摘要")
            A.wait_until(lambda: ops.summary_pairs(page).get("已执行语句") == "20", 15,
                         "运行摘要收到真实执行计数")
            pairs = ops.summary_pairs(page)
            expect(pairs.get("已执行语句") == "20", "已执行语句 = 20", pairs)
            expect(pairs.get("成功") == "20", "成功 = 20", pairs)
            expect(pairs.get("失败") == "0", "失败 = 0", pairs)
            expect(pairs.get("结束时间") not in (None, "—"),
                   "结束时间已写入（终态到达）", pairs)
            expect(pairs.get("总耗时", "").endswith(" s"),
                   "总耗时为「N.NNN s」格式", pairs)
            notes = [t for t in ops.labels(page) if "客户端计时" in t]
            expect(bool(notes), "摘要页底部有计时口径行", notes)
    finally:
        _close(frame)


def test_multi_statement_does_not_widen_window(app_connected):
    """回归条款（#231 缺陷存在的理由）：20 条多行 INSERT 执行不得撑宽窗口。

    注册表组件: tabs.query.results.views（页签在说明行内、不新增行）、
    tabs.query.results.message（长 SQL 在只读日志里换行，宽度不顶窗口）、
    tabs.query.results.statements（v0.2.3.4 退役：结果页内不应再有独立切换控件）。
    """
    frame = app_connected.frame()
    with step("prepare"):
        page = ops.open_sql_page(frame)
        ops.write_sql(page, MULTI_INSERT)
    try:
        before = _require_width(frame, "窗口执行前")
        with step("execute"):
            ops.execute_sql(page)
        with step("run_finished"):
            A.wait_until(lambda: "selected" in A.states(ops.results_tab(page, "消息")), 30,
                         "20 条 INSERT 执行完成（默认页签=消息）")
        width_after = ops.window_width(frame)
        print(f"[231] 窗口外框宽：前 {before} → 后 {width_after}（断言后 ≤ 前 + 1px）")
        with step("window_width_not_increased"):
            after = _require_width(frame, "窗口执行后")
            expect(after <= before + 1,
                   f"执行后窗口宽度不增大（前 {before}px，容差 1px）",
                   f"前 {before} → 后 {after}")
        with step("tabs_within_window"):
            # 页签组是结果区里唯一的语句导航控件（独立切换控件已退役）：
            # 它必须在窗口宽度之内。
            group_width = _require_width(ops.results_tab_group(frame), "页签组")
            expect(group_width <= before,
                   f"页签组宽 {group_width} 在窗口宽 {before} 之内",
                   f"页签组 {group_width} vs 窗口 {before}")
        with step("no_statement_switcher"):
            combos = [A.nm(c) for c in A.query(page, role_in=("combo box",))]
            expect(not any("INSERT" in n for n in combos),
                   "语句切换控件已退役：结果页里没有列出语句的独立下拉",
                   combos)
    finally:
        _close(frame)


# ---- #231 定稿版式：消息页逐语句形态 / 摘要两列 / 全写无「结果」/ 结果集下拉 ----


def test_messages_scroll_to_latest(app_connected):
    """注册表组件: tabs.query.results.message。"""
    frame, page = _run_query(app_connected, MULTI_INSERT)
    try:
        ops.messages_log_text(page)
        log, = [node for node in A.query(page, role_in=("text",))
                if {"read-only", "multi-line"}.issubset(A.states(node))]
        scroll_pane = log.get_parent()
        while scroll_pane is not None and A.role(scroll_pane) != "scroll pane":
            scroll_pane = scroll_pane.get_parent()
        expect(scroll_pane is not None, "只读消息可滚动")
        bar = A.find_one(scroll_pane, role_in=("scroll bar",), timeout=10)
        value = A.Atspi.Value
        with step("latest_messages"):
            initial = value.get_current_value(bar)
            expect(value.set_current_value(bar, value.get_maximum_value(bar)),
                   "原生滚动条允许进入日志末尾")
            end = value.get_current_value(bar)
            expect(end > 0 and abs(initial - end) <= 1, "日志默认滚动到底部",
                   f"initial={initial}, end={end}")
        with step("manual_history_and_follow"):
            A.mouse_scroll(scroll_pane, -3)
            A.wait_until(lambda: value.get_current_value(bar) < end - 1,
                         5, "允许向上翻阅日志")
            A.mouse_scroll(scroll_pane, 100)
            A.wait_until(lambda: abs(value.get_current_value(bar) - end) <= 1,
                         5, "用户可返回最新消息")
        with step("rerun_follows_by_default"):
            A.mouse_scroll(scroll_pane, -3)
            A.wait_until(lambda: value.get_current_value(bar) < end - 1,
                         5, "重新执行前停在历史位置")
            ops.write_sql(page, MULTI_INSERT.replace("VALUES ('m", "VALUES ('r"))
            ops.execute_sql(page)
            A.wait_until(lambda: "VALUES ('r19'" in ops.messages_log_text(page), 10,
                         "重新执行后收到本轮最后一条消息")
            initial = value.get_current_value(bar)
            expect(value.set_current_value(bar, value.get_maximum_value(bar)), "定位本轮日志末尾")
            end = value.get_current_value(bar)
            expect(end > 0 and abs(initial - end) <= 1, "新执行恢复默认跟随",
                   f"initial={initial}, end={end}")
    finally:
        _close(frame)


def test_message_page_format(app_connected):
    """4 语句脚本：消息页逐条语句「完整 SQL + 结论行 + 耗时行」，语句间空一行。

    注册表组件: tabs.query.results.message。
    """
    frame, page = _run_query(app_connected, FOUR_STATEMENTS)
    try:
        with step("default_tab_results"):
            A.wait_until(lambda: ops.active_results_tab(page) == "结果", 20,
                         "有结果集的脚本默认落「结果」页")
        with step("messages_blocks"):
            ops.switch_results_tab(page, "消息")
            A.wait_until(lambda: "> Query" in ops.messages_log_text(page), 20,
                         "消息页出现逐语句结论/耗时行")
            text = ops.messages_log_text(page)
            lines = text.splitlines()
            blocks = text.split("\n\n")
            print(f"[231] 消息页 {len(blocks)} 段 / {len(lines)} 行；首段：\n{blocks[0]}")
            expect(len(blocks) == 4, "4 条语句 → 消息页 4 段（语句之间空一行）",
                   f"{len(blocks)} blocks")
            expect(text.count("\n\n") == 3, "语句段之间正好 3 处空行", text.count("\n\n"))
            expect([line for line in lines if line.startswith("语句 ")] == [
                "语句 1", "语句 2", "语句 3 · 结果 1", "语句 4 · 结果 2",
            ], "语句编号与结果编号对齐", lines)
            affected = [l.strip() for l in lines if l.strip() == "> Affected rows: 1"]
            expect(len(affected) == 2, "两条 INSERT 各一行「> Affected rows: 1」",
                   len(affected))
            oks = [l.strip() for l in lines if l.strip() == "> OK"]
            expect(len(oks) == 2, "两条 SELECT 各一行「> OK」", len(oks))
            times = [l.strip() for l in lines if l.strip().startswith("> Query Time:")]
            expect(len(times) == 4, "4 条语句各一行「> Query Time:」", times)
            expect(all(MESSAGE_TIME_RE.match(t) for t in times),
                   "耗时形如「> Query Time: 0.001 seconds」（三位小数）", times)
        with step("full_sql_text"):
            expect(blocks[0].startswith("INSERT INTO widgets (name, qty)"),
                   "首段是完整 SQL（不是「序号 · 类型词」摘要，也没有「（预览）」前缀）",
                   blocks[0].splitlines()[:2])
            expect("（预览）" not in text,
                   "切分条数与后端一致，没有退回后端预览", blocks[0].splitlines()[:2])
    finally:
        _close(frame)


def test_summary_two_columns(app_connected):
    """4 语句脚本：摘要页保留两列（执行计数与计时）并等待真实回执。

    注册表组件: tabs.query.results.summary。
    """
    frame, page = _run_query(app_connected, FOUR_STATEMENTS)
    try:
        with step("open_summary"):
            A.wait_until(lambda: ops.results_tab_group(frame) is not None, 20,
                         "结果区出现")
            ops.switch_results_tab(page, "摘要")
            A.wait_until(lambda: ops.summary_pairs(page).get("已执行语句") == "4", 20,
                         "摘要收到四条实际语句的执行结果")
            pairs = ops.summary_pairs(page)
            print(f"[231] 摘要取值：{pairs}")
            expect(set(pairs) >= set(ops.SUMMARY_KEYS),
                   "六个键齐全（已执行语句/成功/失败/开始时间/结束时间/总耗时）",
                   pairs)
            expect((pairs.get("已执行语句"), pairs.get("成功"), pairs.get("失败"))
                   == ("4", "4", "0"),
                   "计数 4 / 4 / 0", (pairs.get("已执行语句"), pairs.get("成功"),
                                     pairs.get("失败")))
        with step("time_values"):
            expect(CLOCK_RE.match(pairs.get("开始时间", "")),
                   "开始时间是 HH:MM:SS", pairs.get("开始时间"))
            expect(CLOCK_RE.match(pairs.get("结束时间", "")),
                   "结束时间是 HH:MM:SS", pairs.get("结束时间"))
            expect(DURATION_RE.match(pairs.get("总耗时", "")),
                   "总耗时是「N.NNN s」", pairs.get("总耗时"))
        with step("two_columns"):
            cols = ops.summary_columns(page)
            left = {cols.get(k) for k in ("已执行语句", "成功", "失败")}
            right = {cols.get(k) for k in ("开始时间", "结束时间", "总耗时")}
            expect(len(left) == 1 and None not in left,
                   "左列三行（已执行语句/成功/失败）在同一个列容器里", cols)
            expect(len(right) == 1 and None not in right,
                   "右列三行（开始时间/结束时间/总耗时）在同一个列容器里", cols)
            expect(left != right, "计数与时间分成两列（不是一列六行）",
                   (left, right))
    finally:
        _close(frame)


def test_no_results_tab_when_all_writes(app_connected):
    """全写脚本：没有结果集 → 页签只有「消息」「摘要」，默认页「消息」。

    注册表组件: tabs.query.results.views、tabs.query.results.summary。
    """
    frame, page = _run_query(app_connected, ALL_WRITE)
    try:
        with step("wait_terminal"):
            A.wait_until(lambda: ops.active_results_tab(page) == "消息"
                         and ops.messages_log_text(page).count("> Affected rows: 1") == 2, 25,
                         "全写脚本收到真实回执并默认落消息")
        with step("no_results_tab"):
            tabs = [A.nm(t) for t in A.query(page, role_in=("page tab",))]
            print(f"[231] 全写脚本可见页签：{tabs}")
            expect(tabs == ["消息", "摘要"],
                   "页签只有「消息」「摘要」两枚", tabs)
            expect(ops.active_results_tab(page) == "消息",
                   "默认页是「消息」", ops.active_results_tab(page))
        with step("messages_have_blocks"):
            text = ops.messages_log_text(page)
            expect(text.count("> Affected rows: 1") == 2,
                   "两条写语句各一行「> Affected rows: 1」", text.splitlines())
        with step("summary_reports_no_result_set_to_read"):
            ops.switch_results_tab(page, "摘要")
            status = A.find_one(page, role_in=("label",), name="读取状态")
            A.find_one(status.get_parent(), role_in=("label",), name="无结果集")
    finally:
        _close(frame)


def test_result_picker_folds_multiple_result_sets(app_connected):
    """2 个结果集：结果工具栏一枚下拉「结果 1 / 结果 2」，切到结果 2 后网格行数变。

    注册表组件: tabs.query.results.result_picker（a11y 名称「结果集」、条目
    「结果 {number}」、N<2 不出现、切换换入换出各自网格状态）。
    """
    frame, page = _run_query(app_connected, FOUR_STATEMENTS)
    try:
        with step("picker_present"):
            A.wait_until(lambda: ops.active_results_tab(page) == "结果", 20,
                         "有结果集的脚本默认落「结果」页")
            picker = ops.result_picker(page)
            expect(A.nm(picker).startswith("结果 1"),
                   "结果集下拉当前值是「结果 1」", A.nm(picker))
            labels = ops.result_picker_labels(page)
            expect(labels == ["结果 1", "结果 2"],
                   "下拉条目「结果 1 / 结果 2」（结果集按脚本顺序编号）", labels)
            print(f"[231] 结果集下拉：name={A.nm(picker)!r} 条目={labels}")
        with step("first_result_one_row"):
            rows = ops.wait_query_done(page, min_rows=1, timeout=20)
            expect(len(rows) == 1,
                   "结果 1（LIMIT 1）网格 1 行", f"{len(rows)} rows: {rows[:3]}")
        with step("switch_to_result_two"):
            ops.pick_result(page, "结果 2")
            A.wait_until(lambda: len(ops.data_rows(page)) == 2, 20,
                         "切到结果 2 后网格 2 行")
            rows2 = ops.data_rows(page)
            expect(len(rows2) == 2,
                   "结果 2（LIMIT 2）网格 2 行", f"{len(rows2)} rows: {rows2}")
            expect(A.nm(ops.result_picker(page)).strip() == "结果 2",
                   "下拉选中「结果 2」", A.nm(ops.result_picker(page)))
            print(f"[231] 切到「结果 2」：网格 {len(rows2)} 行 {rows2}")
        with step("switch_back_keeps_state"):
            ops.pick_result(page, "结果 1")
            A.wait_until(lambda: ops.data_rows(page) and len(ops.data_rows(page)) == 1, 20,
                         "切回结果 1 仍只有 1 行（各自网格状态保留）")
            expect([tuple(r) for r in ops.data_rows(page)] == [tuple(rows[0])],
                   "切回后仍是结果 1 自己的那一行", ops.data_rows(page))
    finally:
        _close(frame)

def _select_sql(editor, start, end):
    text = A.Atspi.Text
    if start == end:
        assert text.set_caret_offset(editor, start)
    elif text.get_n_selections(editor):
        assert text.set_selection(editor, 0, start, end)
    else:
        assert text.add_selection(editor, start, end)


def _execute_selected_button(page):
    return A.find_one(page, role_in=("button",), name="执行选区", timeout=5)


@pytest.mark.parametrize("entry", ["button", "shortcut", "menu", "mouse-button", "mouse-menu"])
def test_execute_selection(app_connected, entry):
    """注册表组件: tabs.query.actions, tabs.query.editor。"""
    _execute_selection(app_connected, entry)


def _execute_selection(app_connected, entry):
    frame = app_connected.frame()
    page = ops.open_sql_page(frame)
    try:
        before = "SELECT 'unselected-before';\n"
        selected = "SELECT\n '选中';\nSELECT 'second';"
        sql = before + selected + "\nSELECT 'unselected-after';"
        editor = ops.write_sql(page, sql)
        with step("selection_changes_button_name"):
            _select_sql(editor, len(before), len(before + selected))
            _execute_selected_button(page)
            _select_sql(editor, 0, 0)
            A.find_one(page, role_in=("button",), name="执行全文", timeout=5)
            mouse_menu = entry == "mouse-menu"
            if entry in ("menu", "mouse-menu"):
                items = _open_editor_menu(editor, mouse=mouse_menu)
                native_item_count = len(items)
                _close_editor_menu(editor)
            _select_sql(editor, len(before), len(before + selected))
        with step("execute_only_selection"):
            button = _execute_selected_button(page)
            A.wait_enabled(button, 15)
            if entry == "button":
                A.click(button)
            elif entry == "mouse-button":
                A.mouse_click(button)
            elif entry == "shortcut":
                A.wait_until(lambda: "focused" in A.states(editor), 5, "编辑器获得焦点")
                A.press_keys("Control_L", "Return")
            else:
                items = _open_editor_menu(editor, mouse=mouse_menu, alternate=True)
                if mouse_menu:
                    for reopen in range(2):
                        expect(len(items) == native_item_count + 1,
                               "每次打开只加一个选区执行项", len(items))
                        _close_editor_menu(editor)
                        items = _open_editor_menu(editor, mouse=True, alternate=bool(reopen))
                    bounds = A.Atspi.Text.get_selection(editor, 0)
                    expect((bounds.start_offset, bounds.end_offset) == (len(before), len(before + selected)),
                           "右击后选区边界不变", (bounds.start_offset, bounds.end_offset))
                # GTK does not expose model-item names in AT-SPI. The extra item
                # must be first: click it and verify it executes the selected SQL.
                expect(len(items) == native_item_count + 1,
                       "有选区时比原生菜单多一项", len(items))
                if mouse_menu:
                    popup = A.find_one(editor, role_in=("menu",))
                    A.mouse_click(items[0], within=popup)
                    A.wait_gone(lambda: _editor_menu_items(editor), 5, "真实点击后菜单关闭")
                else:
                    A.click(items[0])
            rows = ops.wait_query_done(page)
            expect(rows == [["1", "选中"]], "第一条选中语句的结果", rows)
            expect(ops.result_picker_labels(page) == ["结果 1", "结果 2"],
                   "仅有选区内两条语句的结果", ops.result_picker_labels(page))
            ops.pick_result(page, "结果 2")
            A.wait_until(lambda: ops.data_rows(page) == [["1", "second"]], 10, "第二条选中语句")
            ops.switch_results_tab(page, "消息")
            messages = ops.messages_log_text(page)
            expect("unselected" not in messages and "选中" in messages and "second" in messages,
                   "只记录实际执行的 SQL", messages)
            expect(A.text_value(editor) == sql and A.Atspi.Text.get_n_selections(editor) == 1,
                   "原文和选区保留", A.text_value(editor))
            if mouse_menu:
                _select_sql(editor, 0, 0)
                items = _open_editor_menu(editor, mouse=True)
                expect(len(items) == native_item_count, "取消选区后恢复原生菜单", len(items))
                _close_editor_menu(editor)
    finally:
        _close(frame)


def _open_editor_menu(editor, *, mouse=False, alternate=False):
    if mouse:
        # Two successive presses at one point can be interpreted as a double-click.
        A.mouse_click(editor, button=3, horizontal_fraction=0.7 if alternate else 0.3)
    else:
        actions = A.action_names(editor)
        assert A.Atspi.Action.do_action(editor, actions.index("menu.popup"))
    return A.wait_until(lambda: _editor_menu_items(editor), 5, "编辑器原生上下文菜单")


def _editor_menu_items(editor):
    return [item for item in A.query(editor, role_in=("menu item",))
            if "showing" in A.states(item)]


def _close_editor_menu(editor):
    A.press_keys("Escape")
    A.wait_gone(lambda: _editor_menu_items(editor), 5, "编辑器上下文菜单关闭")


def test_whitespace_selection_and_tab_independence(app_connected):
    """注册表组件: tabs.query.actions, tabs.query.editor。"""
    frame = app_connected.frame()
    page = ops.open_sql_page(frame)
    try:
        editor = ops.write_sql(page, "SELECT 'must not run';\n  ")
        _select_sql(editor, 0, 6)
        _execute_selected_button(page)
        _select_sql(editor, len(A.text_value(editor)) - 2, len(A.text_value(editor)))
        with step("whitespace_does_not_execute"):
            items = _open_editor_menu(editor)
            expect("sensitive" not in A.states(items[0]),
                   "纯空白选区的菜单首项禁用", A.states(items[0]))
            _close_editor_menu(editor)
            count = app_connected.log_text().count("[query] SQL 共 ")
            button = _execute_selected_button(page)
            A.wait_enabled(button, 15)
            A.click(button)
            A.find_one(page, name="SQL 不能为空：请输入后按 Ctrl+Enter", timeout=5)
            expect(app_connected.log_text().count("[query] SQL 共 ") == count,
                   "没有发送查询请求", app_connected.log_text().count("[query] SQL 共 "))
        with step("independent_query_tabs"):
            other = ops.open_sql_page(frame)
            try:
                A.find_one(other, role_in=("button",), name="执行全文", timeout=5)
            finally:
                _close(frame)
            _execute_selected_button(page)
    finally:
        _close(frame)


def test_execute_selection_ignores_duplicate_requests(app_connected):
    """注册表组件: tabs.query.actions, tabs.query.editor。"""
    import sqlite3

    frame = app_connected.frame()
    page = ops.open_sql_page(frame)
    try:
        with sqlite3.connect(app_connected.db) as lock:
            lock.execute("CREATE TABLE IF NOT EXISTS selection_runs (label TEXT)")
            lock.execute("BEGIN IMMEDIATE")
            before = "INSERT INTO selection_runs VALUES ('outside');\n"
            selected = "INSERT INTO selection_runs VALUES ('inside');"
            editor = ops.write_sql(page, before + selected)
            _select_sql(editor, len(before), len(before + selected))
            button = _execute_selected_button(page)
            A.wait_enabled(button, 15)
            count = app_connected.log_text().count("[query] SQL 共 ")
            with step("ignore_execute_while_running"):
                A.click(button)
                def busy():
                    return "sensitive" not in A.states(button) and "win.execute" not in A.action_names(frame)

                A.wait_until(lambda: busy() and app_connected.log_text().count("[query] SQL 共 ") == count + 1,
                             5, "第一次请求已发出且执行控件禁用")
                A.wait_until(lambda: "focused" in A.states(editor), 5, "编辑器获得焦点")
                A.press_keys("Control_L", "Return")
                expect(lock.in_transaction and busy(), "真实快捷键输入期间 SQLite 写锁仍在且查询仍在执行")
                lock.rollback()
                A.wait_enabled(button, 15)
                A.wait_until(lambda: "win.execute" in A.action_names(frame), 5, "窗口执行动作恢复可用")
                expect(app_connected.log_text().count("[query] SQL 共 ") == count + 1,
                       "只有一次提交", app_connected.log_text().count("[query] SQL 共 "))
                values = lock.execute("SELECT label FROM selection_runs").fetchall()
                expect(values == [("inside",)], "仅执行一次选中 INSERT", values)
    finally:
        _close(frame)


@pytest.mark.parametrize(("selection", "value"), [("reverse_partial", "7"), ("all", "18")])
def test_execute_selection_exact_bounds(app_connected, selection, value):
    """注册表组件: tabs.query.actions, tabs.query.editor。"""
    frame = app_connected.frame()
    page = ops.open_sql_page(frame)
    try:
        sql = "SELECT 7 + 11"
        editor = ops.write_sql(page, sql)
        if selection == "all":
            _select_sql(editor, 0, len(sql))
        else:
            _select_sql(editor, len("SELECT 7"), len("SELECT 7"))
            A.wait_until(lambda: "focused" in A.states(editor), 5, "编辑器获得焦点")
            # Select back to the start from the middle of the statement.
            A.press_keys("Shift_L", "Home")
        button = _execute_selected_button(page)
        A.wait_enabled(button, 15)
        A.click(button)
        rows = ops.wait_query_done(page)
        expect(rows == [["1", value]], "严格按选区边界执行", rows)
    finally:
        _close(frame)
