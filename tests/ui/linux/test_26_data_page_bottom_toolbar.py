"""FINAL-09 commands, pagination, and independent table workspace state."""

from contextlib import closing
import sqlite3

import pytest

import adapter as A
import ops
from ops import expect, step
from test_21_data_page_top_toolbar import button, rpc_count
from test_22_data_page_grid import row_cell
from test_24_data_page_editing import db_values, entry, fixture, write_browse_counts

pytestmark = pytest.mark.sql


def click_bottom(control, *, count=1):
    # GTK's X11 client shadow shifts the origin used by the shared adapter.
    # Target the lower-right part of these small buttons, inside their hit areas.
    A.mouse_click(control, count=count, horizontal_fraction=0.85, vertical_fraction=0.85)


def test_current_page_and_exact_fallback(ui_instance):
    """A09.4–A09.8. status_bar.row1.pager, status_bar.row1.position,
    status_bar.row1.ops.refresh, status_bar.row1.detail_toggle, status_bar.row2.sql,
    status_bar.row2.last_refresh. G17.04–05, G17.14–15."""
    inst, frame = fixture(ui_instance)
    with step("navigate_to_second_page_and_refresh_current_offset"):
        A.wait_enabled(button(frame, "下一页"), 10)
        A.click(button(frame, "下一页"))
        summary = A.find_one(frame, role_in=("label",), name="2 / 2", timeout=10)
        bar = A.find_one(frame, role_in=("grouping",), name="工作区操作")
        ranges = A.query(bar, role_in=("label",), name_contains="第 501–502 行")
        expect(len(ranges) == 1 or not ranges and "第 501–502 行" in summary.get_description(),
               "the row range appears once or is preserved in the compact readout")
        A.mouse_click(row_cell(frame, "1501"))
        A.click(button(frame, "只看选中行"))
        before = rpc_count(inst, "BrowseTable")
        with closing(sqlite3.connect(inst.db)) as db, db:
            db.execute("UPDATE edit_grid SET qty=2601 WHERE id=501")
        A.click(button(frame, "刷新当前页"))
        row_cell(frame, "2601")
        expect(rpc_count(inst, "BrowseTable") == before + 1, "refresh fetches one current page")
        expect("sensitive" not in A.states(button(frame, "只看选中行")),
               "successful refresh clears old selection and exits detail")
        A.find_one(frame, role_in=("label",), name="2 / 2", timeout=10)

    with step("failed_refresh_keeps_page_and_detail_until_success"):
        A.mouse_click(row_cell(frame, "2601"))
        A.click(button(frame, "只看选中行"))
        status_before = ops.sql_summary(frame)
        time_before = A.description(A.find_one(frame, role_in=("label",), name_contains="Last Refresh:"))
        expect(any("LIMIT 500," in text for text in status_before), "摘要来自第二页成功读取")
        before = rpc_count(inst, "BrowseTable")
        with closing(sqlite3.connect(inst.db)) as db:
            db.execute("BEGIN EXCLUSIVE")
            try:
                A.click(button(frame, "刷新当前页"))
                A.wait_until(lambda: rpc_count(inst, "BrowseTable") == before + 1
                             and "sensitive" not in A.states(button(frame, "上一页")),
                             8, "request is pending and repeated paging disabled")
                A.find_one(frame, role_in=("label",), name="2 / 2")
                A.wait_until(lambda: "浏览失败" in inst.log_text(), 18, "database read failed")
                A.find_one(frame, role_in=("label",), name="2 / 2")
                expect(ops.sql_summary(frame) == status_before, "G17.15 保留上次成功摘要")
                time_after = A.description(A.find_one(frame, role_in=("label",), name_contains="Last Refresh:"))
                expect(time_after.splitlines()[0] == time_before, "G17.15 保留上次成功读取的绝对时间")
                expect("pressed" in A.states(button(frame, "显示所有行")),
                       "failed refresh retains the real detail and selection")
                expect("sensitive" not in A.states(button(frame, "新增行：在当前表末尾新增一行")),
                       "editing is blocked until the current structure is verified")
            finally:
                db.rollback()
        A.wait_enabled(button(frame, "刷新当前页"), 8, "failed refresh can retry")

    with step("f5_reads_current_offset_then_returns_to_last_valid_page_once"):
        before = rpc_count(inst, "BrowseTable")
        with closing(sqlite3.connect(inst.db)) as db, db:
            db.execute("UPDATE edit_grid SET qty=2602 WHERE id=501")
        A.press_keys("F5")
        row_cell(frame, "2602")
        expect(rpc_count(inst, "BrowseTable") == before + 1, "F5 reads the same second page")
        before = rpc_count(inst, "BrowseTable")
        with closing(sqlite3.connect(inst.db)) as db, db:
            db.execute("DELETE FROM edit_grid WHERE id > 1")
        A.click(button(frame, "刷新当前页"))
        row_cell(frame, "1001")
        A.find_one(frame, role_in=("label",), name="1 / 1", timeout=10)
        expect(rpc_count(inst, "BrowseTable") == before + 2, "known out-of-range offset retries once")
        for name in ("首页（offset = 0）", "上一页", "下一页", "末页（需要总数）"):
            expect("sensitive" not in A.states(button(frame, name)), f"{name} disabled")

        with closing(sqlite3.connect(inst.db)) as db, db:
            db.execute("DELETE FROM edit_grid")
        A.click(button(frame, "刷新当前页"))
        A.wait_until(lambda: "数据页已就绪：offset=0，0 行" in inst.log_text(), 8, "empty result read")
        A.find_one(frame, role_in=("label",), name="1 / 1", timeout=8)
        expect(not any("1–0" in label for label in ops.labels(frame)), "empty table has no fake range")


def test_discard_only_local_drafts_after_apply_in_transaction(ui_instance):
    """A09.1–A09.3/A09.7, X16.2. status_bar.row1.ops.undo,
    status_bar.row1.ops.discard, status_bar.row1.ops.discard.confirmation,
    status_bar.row1.ops.apply, data_page.toolbar.rollback_txn."""
    inst, frame = fixture(ui_instance, rows=4)
    A.click(button(frame, "专注模式"))
    with step("apply_inside_explicit_transaction_then_edit_again"):
        A.click(button(frame, "开始事务"))
        A.find_one(frame, role_in=("button",), name="取消（不开始事务）", timeout=8)
        A.click(A.query(frame, role_in=("button",), name="开始事务")[-1])
        A.wait_enabled(button(frame, "回滚事务"), 8)
        A.mouse_click(row_cell(frame, "1001"))
        A.press_keys("F2")
        A.set_text(entry(frame), "701")
        A.press_keys("Return")
        A.click(button(frame, "应用更改"))
        A.wait_until(lambda: rpc_count(inst, "ApplyRowChanges") == 1, 10, "real Apply")
        A.wait_enabled(button(frame, "回滚事务"), 10)
        row_cell(frame, "701")
        expect(db_values(inst) == [(1001,), (1002,)], "Apply remains inside explicit transaction")
        A.mouse_click(row_cell(frame, "1002"))
        A.press_keys("F2")
        A.set_text(entry(frame), "702")
        A.press_keys("Return")
        row_cell(frame, "702")
        A.click(button(frame, "撤销最近一次更改"))
        row_cell(frame, "1002")
        row = row_cell(frame, "1004").get_parent()
        expect(A.Atspi.Selection.select_child(row.get_parent(), row.get_index_in_parent()),
               "native row selection for pending deletion")
        A.click(button(frame, "删除选中行：标记为待删除（提交前可撤销）"))
        row_cell(frame, "×4")
        A.click(button(frame, "新增行：在当前表末尾新增一行"))
        row_cell(frame, "+")
        bar = A.find_one(frame, role_in=("grouping",), name="工作区操作")
        A.find_one(bar, role_in=("label",), name_contains="第 1–4 行", timeout=8)
        A.mouse_click(row_cell(frame, "1002"))
        A.press_keys("F2")
        A.set_text(entry(frame), "unconfirmed")
        before = write_browse_counts(inst)

    with step("discard_default_cancel_and_explicit_confirmation"):
        A.click(button(frame, "放弃全部更改"))
        dialog = A.wait_dialog(inst.app, "放弃全部本地更改？")
        A.press_keys("Return")
        A.wait_gone(lambda: A.find_dialog(inst.app, "放弃全部本地更改？"), 8, "cancel closes")
        expect(A.text_value(entry(frame)) == "unconfirmed", "default cancel preserves input")
        row_cell(frame, "+")
        row_cell(frame, "×4")
        A.click(button(frame, "放弃全部更改"))
        dialog = A.wait_dialog(inst.app, "放弃全部本地更改？")
        A.click(button(dialog, "放弃更改"))
        A.wait_gone(lambda: A.query(frame, role_in=("table cell",), name="+"), 8, "insert discarded")
        row_cell(frame, "701")
        row_cell(frame, "1004")
        expect(not A.query(frame, role_in=("table cell",), name="×4"), "deletion mark discarded")
        expect("sensitive" not in A.states(button(frame, "撤销最近一次更改")), "history discarded")
        expect("sensitive" in A.states(button(frame, "提交事务")), "transaction remains open")
        expect(write_browse_counts(inst) == before, "discard does not write, read, commit, or roll back")

    with step("rollback_cancel_then_confirm"):
        A.click(button(frame, "回滚事务"))
        dialog = A.wait_dialog(inst.app, "回滚事务？")
        A.press_keys("Return")
        A.wait_gone(lambda: A.find_dialog(inst.app, "回滚事务？"), 8, "rollback cancel closes")
        row_cell(frame, "701")
        expect(rpc_count(inst, "Rollback") == 0, "default cancel sends no rollback")
        A.click(button(frame, "回滚事务"))
        dialog = A.wait_dialog(inst.app, "回滚事务？")
        A.click(button(dialog, "回滚"))
        row_cell(frame, "1001")
        expect(rpc_count(inst, "Rollback") == 1 and db_values(inst) == [(1001,), (1002,)],
               "confirmed rollback restores the actual database value")


def test_stop_real_batch_and_keeps_query_cancel(ui_instance):
    """A09.1/A09.2/A09.13. status_bar.row1.ops.cancel, status_bar.row1.ops.apply,
    status_bar.row1.ops.delete, status_bar.row2.sql."""
    import re

    from test_23_data_page_selection import selected_count, table_grid

    inst, frame = fixture(ui_instance)
    with closing(sqlite3.connect(inst.db)) as db, db:
        db.execute("CREATE TABLE discard_audit (n INTEGER)")
        db.execute("""CREATE TRIGGER slow_delete BEFORE DELETE ON edit_grid BEGIN
            INSERT INTO discard_audit
            SELECT sum(n) FROM (WITH RECURSIVE nums(n) AS (
                SELECT 1 UNION ALL SELECT n+1 FROM nums WHERE n < 40000
            ) SELECT n FROM nums);
        END""")

    with step("delete_requires_explicit_confirmation_and_stop_waits_for_receipt"):
        A.click(button(frame, "专注模式"))
        grid = table_grid(frame)
        first = row_cell(grid, "1").get_parent()
        expect(A.Atspi.Selection.select_all(first.get_parent()), "select loaded rows through native selection")
        selected_count(frame, 500, rows=True)
        A.wait_enabled(button(frame, "删除选中行：标记为待删除（提交前可撤销）"), 8)
        A.click(button(frame, "删除选中行：标记为待删除（提交前可撤销）"))
        apply = button(frame, "应用更改")
        stop = button(frame, "停止")
        A.wait_enabled(apply, 8)
        expect("sensitive" not in A.states(stop), "no batch can be stopped yet")
        A.click(apply)
        A.wait_dialog(inst.app, "确认提交变更？")
        A.press_keys("Return")
        A.wait_gone(lambda: A.find_dialog(inst.app, "确认提交变更？"), 8, "risk default cancelled")
        expect(rpc_count(inst, "ApplyRowChanges") == 0, "risk cancellation writes nothing")
        A.click(apply)
        dialog = A.wait_dialog(inst.app, "确认提交变更？")
        A.click(button(dialog, "确认提交"))
        A.wait_gone(lambda: A.find_dialog(inst.app, "确认提交变更？"), 8, "risk dialog closed")
        A.wait_enabled(stop, 8)
        expect("sensitive" not in A.states(apply), "Apply cannot stop a running batch")
        click_bottom(stop, count=2)
        A.wait_until(lambda: "已取消=true" in inst.log_text(), 15, "real terminal cancel receipt")
        A.wait_until(lambda: "sensitive" not in A.states(stop), 8, "Stop settles disabled")
        expect(rpc_count(inst, "ApplyRowChanges") == 1 and rpc_count(inst, "CancelRowChanges") == 1,
               "double Stop dispatches exactly one cancel RPC")
        executed = re.search(r"已取消=true，已执行 (\d+) 条", inst.log_text())
        expect(executed and 0 < int(executed[1]) < 500, "stop reached a real mid-batch row boundary")
        with closing(sqlite3.connect(inst.db)) as db:
            expect(db.execute("SELECT count(*) FROM edit_grid").fetchone() == (502,)
                   and db.execute("SELECT count(*) FROM discard_audit").fetchone() == (0,),
                   "SQLite rolled back the entire cancelled batch and its triggers")

    with step("stop_and_escape_dispatch_to_active_query"):
        page = ops.open_sql_page(frame)
        sql = ("WITH RECURSIVE numbers(n) AS (VALUES(1) UNION ALL "
               "SELECT n+1 FROM numbers WHERE n < 1701) SELECT n FROM numbers")
        stop = button(frame, "取消当前查询（Esc）")
        expect("sensitive" not in A.states(stop), "SQL idle Stop disabled")
        ops.write_sql(page, sql)
        for i in range(2):
            offset = len(inst.log_text())
            ops.execute_sql(page)
            A.wait_until(lambda: "首批到达：" in inst.log_text()[offset:]
                         and "has_more=true" in inst.log_text()[offset:], 10,
                         "实际查询仍有未读游标")
            A.wait_enabled(stop, 8)
            if i == 0:
                click_bottom(stop)
            else:
                A.mouse_click(ops.editor(page))
                A.press_keys("Escape")
            A.wait_until(lambda: inst.log_text().count("状态=Cancelled") >= i + 1,
                         15, "query cancellation received")
            expect(rpc_count(inst, "CancelRowChanges") == 1, "query Stop never targets table batch")
            expect(rpc_count(inst, "Cancel") == i + 1, "one actual Cancel for each query")


def test_deep_refresh_keeps_applied_options_and_manual_column_state(ui_instance):
    """A09.4/A09.8. status_bar.row1.position, status_bar.row1.pager, data_page.grid."""
    from test_21_data_page_top_toolbar import (
        choose_dropdown, close_panel, enter_filter, tool_row,
    )
    from test_22_data_page_grid import header, widths
    from test_25_data_page_clipboard import hide_column

    inst, frame = fixture(ui_instance, rows=1006)
    with step("apply_filter_sort_and_view_state"):
        A.click(button(frame, "筛选"))
        condition = enter_filter(frame, "0")
        choose_dropdown(condition, "=", ">", 4)
        A.click(button(frame, "应用"))
        A.wait_until(lambda: "已应用 1 条条件" in ops.labels(frame), 8, "real filter applied")
        close_panel(frame)
        A.click(button(frame, "排序"))
        A.click(button(frame, "添加排序"))
        choose_dropdown(tool_row(frame, "id"), "ASC", "DESC")
        A.click(button(frame, "应用"))
        row_cell(frame, "2006")
        close_panel(frame)

        # GTK owns the resize handle at the shared boundary of the two titles.
        next_title = header(frame, "name · VARCHAR(40)")
        with A.mouse_drag(next_title, horizontal_fraction=0.0) as drag:
            drag(offset=(30, 0))
            drag(offset=(90, 0))
        manual = A.wait_until(lambda: widths(inst, "qty", "用户调整"), 8, "manual width")[-1]
        hide_column(frame, "memo", "id")
        expect(not A.query(frame, role_in=("column header", "filler"), name="memo · TEXT"),
               "the grid column is hidden")

        before_detail = rpc_count(inst, "BrowseTable")
        A.mouse_click(row_cell(frame, "2006"))
        A.click(button(frame, "只看选中行"))
        detail = A.find_one(frame, role_in=("tree table",), name="字段 / 值视图", timeout=8)
        row_cell(detail, "memo-1006")
        A.click(button(frame, "显示所有行"))
        expect(rpc_count(inst, "BrowseTable") == before_detail, "hidden field is shown locally in detail")

    with step("deep_page_refresh_and_f5_keep_the_same_spec_and_layout"):
        A.click(button(frame, "末页（需要总数）"))
        row_cell(frame, "1006")
        center = A.find_one(frame, role_in=("grouping",), name="工作区操作")
        A.find_one(center, role_in=("label",), name="3 / 3", timeout=8)
        for index, refresh in enumerate((
            lambda: A.click(button(frame, "刷新当前页")),
            lambda: A.press_keys("F5"),
        ), start=1):
            before = rpc_count(inst, "BrowseTable")
            with closing(sqlite3.connect(inst.db)) as db, db:
                db.execute("UPDATE edit_grid SET qty=? WHERE id=6", (3000 + index,))
            A.mouse_click(row_cell(frame, str(1006 if index == 1 else 3001)))
            refresh()
            row_cell(frame, str(3000 + index))
            expect(rpc_count(inst, "BrowseTable") == before + 1, "single active read")
            expect("offset=1000，主动刷新=true，计数=true，排序键 1 个，筛选 1 条" in inst.log_text(),
                   "deep read kept applied Filter and Sort")
            A.find_one(center, role_in=("label",), name="3 / 3", timeout=8)
            expect(widths(inst, "qty", "保留")[-1] == manual, "manual width retained")
            expect(not A.query(frame, role_in=("column header", "filler"), name="memo · TEXT"),
                   "grid column visibility retained")
            expect("sensitive" not in A.states(button(frame, "只看选中行")),
                   "successful read cleared the selected target")


def test_bottom_controls_reachable_at_each_shell_minimum(ui_instance):
    """A09.12. status_bar.row1, status_bar.row1.ops, status_bar.row1.pager."""
    from test_10_layout import client_size, resize

    inst, frame = fixture(ui_instance)
    with step("reachable_core_controls_at_existing_shell_minimum"):
        # The same populated workspace on S14 already reaches a native minimum
        # of 1186x750 at Comfortable on the isolated GTK/X11 runner.
        for tier, size, baseline_width in (
            ("compact", (840, 600), 840),
            ("comfortable", (1050, 750), 1186),
            ("large", (1260, 900), 1260),
        ):
            A.window_action(frame, f"win.tier-{tier}")
            if tier != "compact":
                A.wait_until(lambda: f"[tier] 档位 {tier} 已记入" in inst.log_text(),
                             8, f"{tier} configure completed")
            resize(*size)
            A.wait_until(lambda: client_size(frame)[0] <= baseline_width
                         and client_size(frame)[1] == size[1], 10,
                         f"{tier} fits the existing populated workspace minimum")
            bar = A.find_one(frame, role_in=("grouping",), name="工作区操作")
            for name in ("应用更改", "停止", "首页（offset = 0）", "上一页", "下一页",
                         "末页（需要总数）", "只看选中行"):
                expect("showing" in A.states(button(bar, name)), f"{name} at {tier}")
            A.mouse_click(row_cell(frame, "1001"))
            toggle = button(bar, "只看选中行")
            A.wait_enabled(toggle, 8)
            click_bottom(toggle)
            detail = A.find_one(frame, role_in=("tree table",), name="字段 / 值视图", timeout=8)
            row_cell(detail, "1001")
            click_bottom(button(bar, "显示所有行"))
            row_cell(frame, "1001")
        expect(rpc_count(inst, "BrowseTable") == 1, "density and detail transitions never browse")
