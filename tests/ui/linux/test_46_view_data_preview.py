"""S30-R1 real SQLite view preview, isolation and workspace behavior."""

from contextlib import closing
import json
from pathlib import Path
import re
import signal
import sqlite3

import adapter as A
import ops
import pytest
from ops import expect, step
from test_10_layout import client_size
from test_15_refresh_regressions import _objects_page, _select_tree_row, _wait_list_loaded
from test_22_data_page_grid import row_cell
from test_25_data_page_clipboard import clipboard_raw
from test_28_sql_workspace_layout import _backend_pidfd, _paused_backend, _record, _rpc, _visible
from test_29_sql_editor import _caret, _focus
from test_30_sql_completion import _suggest
from test_40_table_design import button, object_menu
from test_44_schema_designer import _preview, _sql
from test_45_structure_linkage import _run
from test_45_view_design import (
    design_view, formatted_view_query, inspector_view_ddl, single_view_editor, view_definition,
    view_query, view_workspace,
)

pytestmark = pytest.mark.sql
PREVIEW_RPC = "PreviewViewData"
CANCEL_RPC = "CancelViewPreview"
QUERY = "SELECT id AS preview_id, label AS preview_label FROM s30r1_source ORDER BY id"
SLOW_QUERY = (
    "WITH RECURSIVE ticks(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM ticks "
    "WHERE n < 1000000000) SELECT SUM(n) AS total FROM ticks"
)


def sqlite_preview_fixture(ui_instance, tag, *, tier="compact", theme="dark", extra_args=(),
                           attached_trigger=False,
                           existing_sql="SELECT id FROM S30R1_SOURCE WHERE id=7"):
    inst = ui_instance(tag)
    with closing(sqlite3.connect(inst.db)) as db:
        db.execute("CREATE TABLE s30r1_source(id INTEGER PRIMARY KEY, label TEXT, wide TEXT)")
        db.executemany("INSERT INTO s30r1_source VALUES (?, ?, ?)", (
            (n, f"source-{n:03}", "w" * 14000) for n in range(1, 146)
        ))
        db.execute(f"CREATE VIEW s30r1_existing (observed_id) AS {existing_sql}")
        if attached_trigger:
            db.execute("""CREATE TRIGGER s30r1_write_view INSTEAD OF DELETE ON s30r1_existing
                          BEGIN DELETE FROM s30r1_source WHERE id = OLD.observed_id; END""")
        db.execute("CREATE TABLE s30r1_parallel(id INTEGER PRIMARY KEY)")
        db.execute("INSERT INTO s30r1_parallel VALUES (321)")
        db.execute("CREATE VIEW s30r1_parallel_view AS SELECT id FROM s30r1_parallel")
        db.commit()
    inst.start(autoconnect=True, extra_args=(
        "--qa-tree-expand", "main", "--qa-tree-select-group", "views",
        "--tier", tier, "--theme", theme, "--window-size", "1440x850", *extra_args,
    ))
    frame = inst.frame()
    ops.wait_connected(frame, "uitest.db", timeout=40)
    _wait_list_loaded(inst)
    return inst, frame


def new_view_draft(frame, name, definition):
    A.click(button(_objects_page(frame), "新建视图"))
    page = view_workspace(frame)
    editor = view_query(page)
    A.wait_until(lambda: "editable" in A.states(editor), 15, "加载视图起草能力")
    A.set_text(A.find_one(page, role_in=("entry", "text"), name="视图名称"), name)
    A.set_text(editor, definition)
    return page, editor


def preview_results(page):
    return A.wait_until(
        lambda: next((result for result in A.query(page, role_in=("grouping",), name="预览结果")
                      if "showing" in A.states(result)), None),
        15, "视图真实数据预览区域",
    )


def preview_grid(results):
    return A.find_one(results, role_in=("tree table",), name="视图预览结果网格", timeout=15)


def wait_preview_lines(results, count):
    pattern = re.compile(rf"(?<!\d){count}\s*行")
    return A.wait_until(
        lambda: next((node for node in A.query(results, role_in=("label",))
                      if pattern.search(A.nm(node)) and "最多" not in A.nm(node)
                      and "showing" in A.states(node)), None),
        15, f"预览报告已返回 {count} 行",
    )


def wait_visible_text(root, pattern):
    return A.wait_until(
        lambda: next((node for node in A.query(root, role_in=("label",))
                      if re.search(pattern, A.nm(node)) and "showing" in A.states(node)), None),
        15, f"可见的状态反馈 {pattern}",
    )


def visible_button(root, label):
    return next((node for node in A.query(root, role_in=("button", "toggle button", "menu item"), name=label)
                 if "showing" in A.states(node) and A.action_names(node)), None)


def view_action(page, label):
    control = visible_button(page, label)
    if control is not None:
        return control
    A.click(A.wait_until(lambda: visible_button(page, "更多"), 8, "视图工具栏的更多动作"))
    return A.wait_until(lambda: visible_button(page, label), 8, f"更多菜单中的 {label}")


def preview(page):
    action = button(page, "预览数据")
    A.wait_enabled(action, 15, "已有可靠查询可以预览")
    A.click(action)
    return preview_results(page)


def sqlite_source(inst, query):
    with closing(sqlite3.connect(f"{inst.db.as_uri()}?mode=ro", uri=True)) as db:
        return db.execute(query).fetchall()


def assert_no_ddl(rpcs):
    assert not {"PreviewPlan", "ApplyPlan", "PrepareSave", "Execute", "SubmitTableChanges"}.intersection(rpcs)


def test_view_source_completion_omits_existing_views(ui_instance):
    """view_design.workspace. Saved views remain candidates in tabs.query.editor."""
    inst, frame = sqlite_preview_fixture(ui_instance, "s30r1_preview_completion")
    sql = "SELECT * FROM s30r1_"
    _, editor = new_view_draft(frame, "s30r1_completion_draft", sql)

    with step("design_from_shows_tables_but_not_views"):
        for definition in (sql, "SELECT * FROM main.s30r1_"):
            A.set_text(editor, definition)
            _focus(editor)
            _caret(editor, len(definition))
            A.press_keys("Control_L", "space")
            A.wait_until(lambda: _visible(editor, "s30r1_source"), 8, "表来源候选已显示")
            assert not _visible(editor, "s30r1_existing")
            assert not _visible(editor, "s30r1_parallel_view")
            A.press_keys("Escape")
            A.wait_gone(lambda: _visible(editor, "s30r1_source"), 5, "关闭来源候选")

    with step("regular_query_from_still_shows_views"):
        page = ops.open_sql_page(frame)
        A.wait_enabled(button(page, "执行全文"), 15, "查询会话已绑定")
        _suggest(inst, page, sql, len(sql), "s30r1_existing")


def test_open_view_data_explains_why_rows_are_read_only(ui_instance):
    """data_page.banner, data_page.toolbar.status_cluster, data_page.badges, status_bar.row2.sql. G17.05."""
    _, frame = sqlite_preview_fixture(ui_instance, "s30r1_read_only_view_data")
    entry = A.find_one(_objects_page(frame), role_in=("label",), name="s30r1_existing", timeout=10)
    A.mouse_click(entry, count=2)
    data = A.find_one(frame, role_in=("panel",), name="s30r1_existing", timeout=15)
    row_cell(data, "7")
    A.wait_until(lambda: any("s30r1_existing" in text for text in ops.sql_summary(frame)),
                 10, "视图数据读取后显示对应摘要")

    with step("view_has_its_own_read_only_reason"):
        chip = A.find_one(data, role_in=("label",), name="只读", timeout=10)
        assert "只读：视图数据" in A.description(chip)
        assert "可以浏览和复制" in A.description(chip)
        assert "该表没有主键" not in A.description(chip)
        assert not A.query(data, role_in=("grouping",), name_contains="只读：")
        assert _visible(data, "视图", "label")
        assert not _visible(data, "无主键", "label")
        assert "sensitive" not in A.states(button(frame, "应用更改"))


def test_draft_preview_then_save_has_independent_receipts(ui_instance):
    """F1/F8 view_design.workspace, view_design.toolbar, view_design.preview_results, table_design.save."""
    inst, frame = sqlite_preview_fixture(ui_instance, "s30r1_real_preview")
    name = "s30r1_uncreated"
    query = QUERY + " LIMIT 2"
    before = len(_rpc(inst))
    page, editor = new_view_draft(frame, name, query)
    assert PREVIEW_RPC not in _rpc(inst)[before:]

    with step("real_data_before_view_exists"):
        results = preview(page)
        wait_preview_lines(results, 2)
        grid = preview_grid(results)
        expect(sqlite_source(inst, query) == [(1, "source-001"), (2, "source-002")],
               "独立只读连接得到列和值对应的真实数据")
        for field in ("preview_id", "preview_label"):
            A.find_one(grid, role_in=("column header", "filler"), name_contains=field, timeout=8)
        row_cell(grid, "source-001")
        row_cell(grid, "source-002")
        assert view_definition(inst, name) is None
        assert A.text_value(editor) == query
        rpcs = _rpc(inst)[before:]
        assert rpcs.count(PREVIEW_RPC) == 1
        assert rpcs.count("Connect") == 1
        assert_no_ddl(rpcs)
        _record(inst, "normal preview geometry", window=client_size(frame), workspace=client_size(page))

    with step("data_preview_does_not_authorize_a_save"):
        assert not A.query(page, role_in=("button",), name="SQL 预览")
        A.click(button(page, "保存"))
        dialog = _preview(inst)
        assert query in A.text_value(_sql(dialog))
        A.click(button(dialog, "取消"))
        A.wait_gone(lambda: A.find_dialog(inst.app, "结构变更计划"), 8, "取消保存计划回到原草稿")
        assert view_definition(inst, name) is None
        assert _rpc(inst)[before:].count("ApplyPlan") == 0

        A.click(button(page, "保存"))
        dialog = _preview(inst)
        assert name in A.text_value(_sql(dialog))
        assert view_definition(inst, name) is None
        A.wait_until(lambda: "focused" in A.states(button(dialog, "取消")), 8,
                     "共享保存确认默认焦点留在取消")
        A.click(button(dialog, "确认执行"))
        A.find_one(page, role_in=("label",), name_contains="保存成功", timeout=20)
        A.find_one(frame, role_in=("page tab",), name=f"{name} · 设计", timeout=15)
        assert sqlite_source(inst, f"SELECT preview_id, preview_label FROM {name}") == [(1, "source-001"), (2, "source-002")]
        assert _rpc(inst)[before:].count("ApplyPlan") == 1
        assert _rpc(inst)[before:].count(PREVIEW_RPC) == 1
        assert "PrepareSave" not in _rpc(inst)[before:]


def test_sqlite_preview_empty_boundary_and_payload_budget(ui_instance):
    """F2 view_design.preview_results presents real metadata and a bounded result prefix."""
    inst, frame = sqlite_preview_fixture(ui_instance, "s30r1_preview_budget")
    before = len(_rpc(inst))
    page, editor = new_view_draft(
        frame, "s30r1_budget_draft",
        "SELECT id AS empty_id FROM s30r1_source WHERE 0",
    )
    with step("empty_preserves_the_real_header"):
        results = preview(page)
        wait_preview_lines(results, 0)
        assert sqlite_source(inst, A.text_value(editor)) == []
        grid = preview_grid(results)
        A.find_one(grid, role_in=("column header", "filler"), name_contains="empty_id", timeout=8)
        assert not A.query(grid, role_in=("table cell",), name="source-001")

    with step("row_limit_and_wide_prefix"):
        for size in (100, 101):
            A.set_text(editor, QUERY + f" LIMIT {size}")
            assert len(sqlite_source(inst, A.text_value(editor))) == size
            results = preview(page)
            wait_preview_lines(results, 100)
            assert not A.query(preview_grid(results), role_in=("table cell",), name="source-101")
            if size == 100:
                wait_visible_text(results, r"^已显示 100 行$")
                assert not any("达到预览上限" in A.nm(node) and "showing" in A.states(node)
                               for node in A.query(results, role_in=("label",)))
            else:
                wait_visible_text(results, r"^已显示 100 行.*达到预览上限$")
        A.set_text(editor, "SELECT id, wide AS wide_text FROM s30r1_source ORDER BY id")
        assert sum(len(row[1]) for row in sqlite_source(inst, A.text_value(editor))) > 1048576
        result = preview(page)
        wait_visible_text(result, "数据量|字节|载荷")
        row_cell(preview_grid(result), "1")
        assert not A.query(result, role_in=("button",), name_contains="下一页")
        assert _rpc(inst)[before:].count(PREVIEW_RPC) == 4
        assert "FetchBatch" not in _rpc(inst)[before:]
        assert_no_ddl(_rpc(inst)[before:])
        assert view_definition(inst, "s30r1_budget_draft") is None


def test_sqlite_preview_rejects_unsafe_sql_and_keeps_draft(ui_instance):
    """F3/F7 view_design.preview_results rejects unsafe database operations and keeps the draft."""
    inst, frame = sqlite_preview_fixture(ui_instance, "s30r1_preview_guard")
    before = len(_rpc(inst))
    page, editor = new_view_draft(frame, "s30r1_rejected", "SELECT 1; DELETE FROM s30r1_source")
    previous = sqlite_source(inst, "SELECT id, label FROM s30r1_source ORDER BY id")
    with step("server_rejections_do_not_execute_or_clear_the_query"):
        for call, definition in enumerate((
            "SELECT 1; DELETE FROM s30r1_source",
            "CREATE VIEW s30r1_rejected AS SELECT 1",
            "SELECT load_extension('s30r1_missing')",
        ), 1):
            A.set_text(editor, definition)
            results = preview(page)
            A.wait_until(lambda: _rpc(inst)[before:].count(PREVIEW_RPC) == call, 8,
                         "本次反例已实际派发给伴生进程")
            wait_visible_text(results, r"view_preview\.unsupported")
            A.wait_enabled(button(page, "预览数据"), 8, "本次拒绝已结算")
            assert A.text_value(editor) == definition
        assert _rpc(inst)[before:].count(PREVIEW_RPC) == 3
        assert_no_ddl(_rpc(inst)[before:])
        assert sqlite_source(inst, "SELECT id, label FROM s30r1_source ORDER BY id") == previous
        assert view_definition(inst, "s30r1_rejected") is None


def test_sqlite_preview_stop_then_retry_isolated_from_ddl(ui_instance):
    """view_design.toolbar, view_design.preview_results, shell.window. Real preview cancellation."""
    inst, frame = sqlite_preview_fixture(ui_instance, "s30r1_preview_stop")
    before = len(_rpc(inst))
    page, editor = new_view_draft(frame, "s30r1_stop_draft", SLOW_QUERY)
    with step("cancel_physical_preview_then_reuse_the_same_lease"):
        results = preview(page)
        stop = button(page, "停止")
        A.wait_enabled(stop, 4, "真实只读查询仍在途")
        A.click(stop)
        wait_visible_text(results, "已停止|已取消")
        assert A.text_value(editor) == SLOW_QUERY
        assert _rpc(inst)[before:].count(CANCEL_RPC) == 1
        A.set_text(editor, QUERY + " LIMIT 1")
        results = preview(page)
        wait_preview_lines(results, 1)
        row_cell(preview_grid(results), "source-001")
        assert _rpc(inst)[before:].count(PREVIEW_RPC) == 2
        assert _rpc(inst)[before:].count("Connect") == 1
        assert_no_ddl(_rpc(inst)[before:])

    with step("window_close_waits_for_the_preview_cancellation_receipt"):
        A.set_text(editor, SLOW_QUERY)
        with _paused_backend(inst):
            results = preview(page)
            A.wait_until(lambda: _rpc(inst)[before:].count(PREVIEW_RPC) == 3, 8,
                         "预览请求已发送，测试伴生进程尚未应答")
            assert "sensitive" not in A.states(button(results, "关闭预览结果"))
            A.press_keys("Control_L", "Shift_L", "w")
            notice = A.wait_dialog(inst.app, "等待数据预览完成或停止后再关闭标签。")
            assert inst.proc.poll() is None
            assert A.text_value(editor) == SLOW_QUERY
            A.click(button(notice, "知道了"))
            A.wait_gone(lambda: A.find_dialog(inst.app, "等待数据预览完成或停止后再关闭标签。"),
                        8, "关窗等待提示已经关闭")
            A.wait_until(lambda: _rpc(inst)[before:].count(CANCEL_RPC) == 2, 8,
                         "关窗请求只派发一次预览停止")
        wait_visible_text(results, "已停止|已取消")
        assert _rpc(inst)[before:].count("Connect") == 1
        A.window_action(frame, "window.close")
        guard = A.wait_dialog(inst.app, "有未提交的更改")
        A.click(button(guard, "取消"))
        A.wait_gone(lambda: A.find_dialog(inst.app, "有未提交的更改"), 8, "结算后保留草稿保护")
        assert A.text_value(editor) == SLOW_QUERY


def test_sqlite_preview_timeout_completion_and_disconnect_keep_the_draft(ui_instance):
    """F4 view_design.preview_results preserve a snapshot across native timeout and transport loss."""
    inst, frame = sqlite_preview_fixture(ui_instance, "s30r1_timeout_disconnect")
    page, editor = new_view_draft(frame, "s30r1_timeout_draft", SLOW_QUERY)
    before = len(_rpc(inst))

    with step("timeout_and_natural_completion_each_release_execution"):
        results = preview(page)
        wait_visible_text(results, "预览已超时")
        assert A.text_value(editor) == SLOW_QUERY
        A.set_text(editor, QUERY + " LIMIT 1")
        results = preview(page)
        wait_preview_lines(results, 1)
        row_cell(preview_grid(results), "source-001")
        assert "sensitive" not in A.states(button(page, "停止"))
        assert CANCEL_RPC not in _rpc(inst)[before:]
        assert _rpc(inst)[before:].count(PREVIEW_RPC) == 2
        assert _rpc(inst)[before:].count("Connect") == 1

    with step("companion_disconnect_does_not_claim_success_or_clear_the_sql"):
        A.set_text(editor, SLOW_QUERY)
        results = preview(page)
        A.wait_until(lambda: _rpc(inst)[before:].count(PREVIEW_RPC) == 3, 8, "本地预览请求已派发")
        endpoint = Path(inst.env["SQARVO_ENDPOINT_FILE"])
        pid = json.loads(endpoint.read_text())["pid"]
        with _backend_pidfd(pid, inst.proc.pid) as backend:
            signal.pidfd_send_signal(backend, signal.SIGKILL)
        wait_visible_text(results, "断开|数据预览失败|无法确认")
        assert A.text_value(editor) == SLOW_QUERY
        assert not A.query(results, role_in=("table cell",), name="source-001")
        assert_no_ddl(_rpc(inst)[before:])
        assert view_definition(inst, "s30r1_timeout_draft") is None


def test_view_preview_uses_shared_eight_slot_limit(ui_instance):
    """F4 view_design.toolbar, view_design.workspace, tabs.limit share physical leases."""
    inst, frame = sqlite_preview_fixture(ui_instance, "s30r1_preview_eight_slots")
    page, _ = new_view_draft(frame, "s30r1_lease", QUERY + " LIMIT 1")
    wait_preview_lines(preview(page), 1)
    for _ in range(7):
        sql = ops.open_sql_page(frame)
        A.wait_enabled(A.find_one(sql, role_in=("button",), name="执行全文"), 10)

    with step("unleased_draft_cannot_open_a_ninth_connection"):
        A.window_action(frame, "win.tab-1")
        count = _rpc(inst).count("Connect")
        draft, editor = new_view_draft(frame, "s30r1_ninth", QUERY + " LIMIT 2")
        assert _rpc(inst).count("Connect") == count
        A.click(button(draft, "预览数据"))
        wait_visible_text(draft, "独立会话上限.*8")
        assert _rpc(inst).count("Connect") == count
        assert _rpc(inst).count(PREVIEW_RPC) == 1
        assert A.text_value(editor).endswith("LIMIT 2")

    with step("release_confirmation_allows_preview_on_the_queued_draft"):
        A.window_action(frame, "win.tab-2")
        released = inst.log_text().count("的会话已释放")
        A.window_action(frame, "win.close-tab")
        dialog = A.wait_dialog(inst.app, "关闭标签？")
        A.click(button(dialog, "放弃更改并关闭"))
        A.wait_until(lambda: inst.log_text().count("的会话已释放") > released,
                     15, "原结构会话收到释放回执")
        draft_tab = A.find_one(frame, role_in=("page tab",), name_contains="s30r1_ninth", timeout=10)
        A.mouse_click(draft_tab)
        wait_preview_lines(preview(view_workspace(frame)), 2)
        assert _rpc(inst).count(PREVIEW_RPC) == 2
        assert _rpc(inst).count("Connect") == count + 1


def test_view_preview_preserves_other_workspaces_user_transaction(ui_instance):
    """F4/F5 view_design.preview_results, data_page.toolbar.rollback_txn preserve independent sessions."""
    from test_44_schema_object_commands import _cell, _command
    from test_15_refresh_regressions import _browse_tables

    inst, frame = sqlite_preview_fixture(ui_instance, "s30r1_preview_txn")
    page, editor = new_view_draft(frame, "s30r1_preview_iso", QUERY + " LIMIT 1")
    A.window_action(frame, "win.tab-1")
    _browse_tables(frame)
    _wait_list_loaded(inst)
    _command(frame, _cell(frame, "s30r1_source"), "open-object", "打开")
    row_cell(frame, "source-001")
    with step("preview_does_not_commit_or_roll_back_other_tab"):
        A.click(button(frame, "开始事务"))
        A.find_one(frame, role_in=("button",), name="取消（不开始事务）", timeout=8)
        A.click(A.query(frame, role_in=("button",), name="开始事务")[-1])
        A.wait_enabled(button(frame, "回滚事务"), 10)
        before = len(_rpc(inst))
        A.window_action(frame, "win.tab-2")
        wait_preview_lines(preview(page), 1)
        assert A.text_value(editor) == QUERY + " LIMIT 1"
        A.window_action(frame, "win.tab-3")
        A.wait_enabled(button(frame, "回滚事务"), 10, "用户事务仍在原标签活动")
        assert not {"CommitTransaction", "RollbackTransaction"}.intersection(_rpc(inst)[before:])


def test_sqlite_preview_marks_old_rows_stale_without_automatic_query(ui_instance):
    """F5/F6 view_design.preview_results, view_design.workspace preserve preview identity and rows."""
    inst, frame = sqlite_preview_fixture(ui_instance, "s30r1_preview_stale")
    before = len(_rpc(inst))
    page, editor = new_view_draft(frame, "s30r1_stale", QUERY + " LIMIT 2")
    results = preview(page)
    wait_preview_lines(results, 2)
    with step("copy_and_revision_stale_are_local"):
        recorded = _rpc(inst)
        cell = row_cell(preview_grid(results), "source-001")
        A.mouse_click(cell)
        A.press_keys("Control_L", "c")
        A.wait_until(lambda: "source-001" in clipboard_raw(), 8, "只读结果值可复制")
        A.mouse_click(cell, button=3)
        menu = A.find_one(frame, role_in=("menu",), name="单元格菜单", timeout=5)
        A.wait_enabled(A.find_one(menu, role_in=("menu item",), name="复制"), 5)
        forbidden = {"编辑单元格", "粘贴", "设为 NULL", "删除行", "提交更改", "还原单元格"}
        assert forbidden.isdisjoint(A.nm(item) for item in A.query(menu, role_in=("menu item",)))
        A.press_keys("Escape")
        A.wait_gone(lambda: A.query(frame, role_in=("menu",), name="单元格菜单"), 5, "关闭只读菜单")

        grid = preview_grid(results)
        header = A.find_one(grid, role_in=("column header", "filler"), name_contains="preview_id", timeout=8)
        A.mouse_click(header, button=3)
        column = A.find_one(frame, role_in=("check box",), name_contains="preview_id", timeout=5)
        A.wait_until(lambda: "focused" in A.states(column), 5, "列面板聚焦首列")
        A.press_keys("space")
        wait_visible_text(frame, "已显示 1 / 2 列")
        A.wait_gone(lambda: A.query(grid, role_in=("column header", "filler"), name_contains="preview_id"),
                    5, "网格隐藏首列表头")
        A.press_keys("space")
        wait_visible_text(frame, "已显示 2 / 2 列")
        A.find_one(grid, role_in=("column header", "filler"), name_contains="preview_id", timeout=5)
        A.press_keys("Escape")
        row_cell(grid, "source-001")
        assert _rpc(inst) == recorded

        A.set_text(editor, QUERY + " LIMIT 1")
        wait_visible_text(results, "过期")
        row_cell(preview_grid(results), "source-002")
        assert _rpc(inst).count(PREVIEW_RPC) == recorded.count(PREVIEW_RPC)

    with step("other_tab_structure_change_marks_this_preview_stale"):
        wait_preview_lines(preview(page), 1)
        sql = ops.open_sql_page(frame)
        _run(frame, sql, "ALTER TABLE s30r1_source ADD COLUMN s30r1_changed TEXT")
        A.window_action(frame, "win.tab-2")
        page = view_workspace(frame)
        results = preview_results(page)
        wait_visible_text(results, "过期")
        row_cell(preview_grid(results), "source-001")
        assert A.text_value(view_query(page)) == QUERY + " LIMIT 1"
        assert _rpc(inst)[before:].count(PREVIEW_RPC) == 2
        A.click(button(results, "关闭预览结果"))
        A.wait_gone(lambda: any("showing" in A.states(node) for node in A.query(
            page, role_in=("grouping",), name="预览结果")), 8, "关闭预览回到编辑器")
        assert _rpc(inst)[before:].count(PREVIEW_RPC) == 2
        before_restore = _rpc(inst)
        A.click(view_action(page, "显示预览结果"))
        restored = preview_results(page)
        wait_visible_text(restored, "过期")
        row_cell(preview_grid(restored), "source-001")
        assert _rpc(inst) == before_restore
        assert view_definition(inst, "s30r1_stale") is None


def test_sqlite_readonly_view_reuses_native_definition_and_previews_as_invoker(ui_instance):
    """F1/F7 view_design.workspace, view_design.preview_results preserve native readonly definitions."""
    inst, frame = sqlite_preview_fixture(ui_instance, "s30r1_native_preview", attached_trigger=True)
    page = design_view(frame, "s30r1_existing")
    native = view_definition(inst, "s30r1_existing")
    editor = formatted_view_query(page)
    assert "editable" not in A.states(editor)
    assert "(observed_id)" in native
    before = len(_rpc(inst))
    results = preview(page)
    wait_preview_lines(results, 1)
    assert sqlite_source(inst, "SELECT id FROM s30r1_source WHERE id=7") == [(7,)]
    row_cell(preview_grid(results), "7")
    assert view_definition(inst, "s30r1_existing") == native
    assert_no_ddl(_rpc(inst)[before:])


def test_existing_sqlite_view_edits_previews_saves_and_refreshes(ui_instance):
    """view_design.workspace, view_design.preview_results, inspector.object.ddl and data_page.grid."""
    inst, frame = sqlite_preview_fixture(
        ui_instance, "s30_existing_view_edit",
        existing_sql="SELECT id /* original definition */ FROM s30r1_source WHERE id=7",
    )
    name = "s30r1_existing"
    original = view_definition(inst, name)
    entry = A.find_one(_objects_page(frame), role_in=("label",), name=name, timeout=10)
    A.mouse_click(entry, count=2)
    row_cell(frame, "7")
    A.window_action(frame, "win.tab-1")
    page = design_view(frame, name)
    editor = view_query(page)
    A.wait_until(lambda: "editable" in A.states(editor), 15, "已有视图的 SELECT 可编辑")
    A.wait_until(lambda: re.search(r"(?im)^from\s", A.text_value(editor)),
                 10, "现有 SELECT 默认以保真格式显示")
    single_view_editor(page)
    inspector_view_ddl(frame, original)
    assert "sensitive" not in A.states(button(page, "保存"))
    assert "sensitive" not in A.states(button(page, "预览数据"))
    assert "editable" not in A.states(A.find_one(page, role_in=("text", "entry"), name="视图名称"))

    with step("edited_existing_view_previews_without_changing_live_definition"):
        query = "SELECT id FROM s30r1_source WHERE id=12"
        A.set_text(editor, query)
        previewed = preview(page)
        wait_preview_lines(previewed, 1)
        row_cell(preview_grid(previewed), "12")
        assert sqlite_source(inst, f"SELECT observed_id FROM {name}") == [(7,)]
        assert view_definition(inst, name) == original

    with step("one_confirm_safely_replaces_existing_view_and_refreshes_its_data_tab"):
        before = _rpc(inst)
        A.click(button(page, "保存"))
        dialog = _preview(inst)
        plan = A.text_value(_sql(dialog))
        assert "DROP VIEW" in plan and "CREATE VIEW" in plan and query in plan
        assert view_definition(inst, name) == original
        A.click(button(dialog, "确认执行"))
        wait_visible_text(page, "保存成功")
        assert sqlite_source(inst, f"SELECT observed_id FROM {name}") == [(12,)]
        assert query in view_definition(inst, name)
        inspector_view_ddl(frame, view_definition(inst, name))
        assert _rpc(inst)[len(before):].count("ApplyPlan") == 1
        assert len(A.query(frame, role_in=("page tab",), name=f"{name} · 设计")) == 1
        A.wait_until(lambda: "editable" in A.states(view_query(page)), 10, "保存后可继续编辑")
        assert "sensitive" not in A.states(button(page, "保存"))
        A.window_action(frame, "win.tab-2")
        row_cell(frame, "12")


def test_preview_results_stay_with_their_own_view_drafts(ui_instance):
    """F5 view_design.workspace, view_design.preview_results distinguish two live design tabs."""
    inst, frame = sqlite_preview_fixture(ui_instance, "s30r1_preview_tabs")
    first, _ = new_view_draft(frame, "s30r1_first", QUERY + " LIMIT 2")
    wait_preview_lines(preview(first), 2)
    A.window_action(frame, "win.tab-1")
    second_query = "SELECT label FROM s30r1_source WHERE id=7"
    second, _ = new_view_draft(frame, "s30r1_second", second_query)
    wait_preview_lines(preview(second), 1)
    row_cell(preview_grid(preview_results(second)), "source-007")
    calls = _rpc(inst).count(PREVIEW_RPC)

    A.window_action(frame, "win.tab-2")
    first = view_workspace(frame)
    first_result = preview_results(first)
    row_cell(preview_grid(first_result), "source-002")
    A.set_text(view_query(first), QUERY + " LIMIT 1")
    wait_visible_text(first_result, "过期")
    A.window_action(frame, "win.tab-3")
    second = view_workspace(frame)
    second_result = preview_results(second)
    wait_preview_lines(second_result, 1)
    row_cell(preview_grid(second_result), "source-007")
    assert A.text_value(view_query(second)) == second_query
    assert _rpc(inst).count(PREVIEW_RPC) == calls == 2


def test_edit_during_preview_marks_the_late_snapshot_stale(ui_instance):
    """F5 view_design.preview_results may retain only the rows bound to the old revision."""
    inst, frame = sqlite_preview_fixture(ui_instance, "s30r1_late_preview")
    original = QUERY + " LIMIT 2"
    edited = QUERY + " LIMIT 1"
    page, editor = new_view_draft(frame, "s30r1_late", original)
    wait_preview_lines(preview(page), 2)
    with _paused_backend(inst):
        results = preview(page)
        A.wait_until(lambda: _rpc(inst).count(PREVIEW_RPC) == 2, 8, "旧快照请求已发出，伴生进程尚未应答")
        A.set_text(editor, edited)
    wait_visible_text(results, "过期")
    row_cell(preview_grid(results), "source-002")
    assert A.text_value(editor) == edited
    assert _rpc(inst).count(PREVIEW_RPC) == 2


def test_confirmed_structure_changes_only_stale_the_dependent_preview(ui_instance):
    """F5 view_design.preview_results use real source and target identity within one catalog."""
    inst, frame = sqlite_preview_fixture(ui_instance, "s30r1_precise_preview_scope")
    first = design_view(frame, "s30r1_existing")
    wait_preview_lines(preview(first), 1)
    row_cell(preview_grid(preview_results(first)), "7")
    A.window_action(frame, "win.tab-1")
    second = design_view(frame, "s30r1_parallel_view")
    wait_preview_lines(preview(second), 1)
    row_cell(preview_grid(preview_results(second)), "321")
    calls = _rpc(inst).count(PREVIEW_RPC)
    sql = ops.open_sql_page(frame)

    def check_preview(index, value, *, stale):
        A.window_action(frame, f"win.tab-{index}")
        page = view_workspace(frame)
        result = preview_results(page)
        if stale:
            wait_visible_text(result, "过期")
        else:
            wait_preview_lines(result, 1)
        row_cell(preview_grid(result), value)

    with step("unrelated_view_create_keeps_both_native_previews_current"):
        _run(frame, sql, "CREATE VIEW s30r1_unrelated AS SELECT 99 AS unrelated_value")
        assert sqlite_source(inst, "SELECT unrelated_value FROM s30r1_unrelated") == [(99,)]
        check_preview(2, "7", stale=False)
        check_preview(3, "321", stale=False)

    with step("base_table_ddl_stales_only_its_dependent_preview"):
        _run(frame, sql, "ALTER TABLE s30r1_source ADD COLUMN s30r1_base_change TEXT")
        assert sqlite_source(inst, "SELECT s30r1_base_change FROM s30r1_source WHERE id=7") == [(None,)]
        check_preview(2, "7", stale=True)
        check_preview(3, "321", stale=False)
        assert _rpc(inst).count(PREVIEW_RPC) == calls

    with step("existing_view_drop_stales_its_own_preview"):
        A.window_action(frame, "win.tab-2")
        wait_preview_lines(preview(view_workspace(frame)), 1)
        _run(frame, sql, "DROP VIEW s30r1_parallel_view")
        assert view_definition(inst, "s30r1_parallel_view") is None
        check_preview(3, "321", stale=True)
        check_preview(2, "7", stale=False)
        assert _rpc(inst).count(PREVIEW_RPC) == calls + 1


def test_same_name_view_previews_remain_bound_across_connections(ui_instance):
    """F5 view_design.workspace, tabs and object_tree keep catalog/profile identity for equal names."""
    inst = ui_instance("s30r1_same_view_identity")
    peer = inst.db.with_name("s30r1-peer.db")
    for path, value in ((inst.db, "primary-row"), (peer, "peer-row")):
        with closing(sqlite3.connect(path)) as db:
            db.execute("CREATE TABLE s30r1_source(label TEXT)")
            db.execute("INSERT INTO s30r1_source VALUES (?)", (value,))
            db.execute("CREATE VIEW s30r1_same AS SELECT label FROM s30r1_source")
            db.commit()
    legacy = inst.home / "config/sqarvo/Sqarvo/connections.json"
    legacy.parent.mkdir(parents=True)
    legacy.write_text(json.dumps({"version": 1, "connections": [{
        "name": "Preview Peer", "alias": "Preview Peer", "driver": "sqlite", "file_path": str(peer),
        "host": "", "port": 0, "database": "", "username": "", "read_only": True,
        "tls_mode": "disabled", "credential_ref": "",
    }]}), encoding="utf-8")
    inst.start(autoconnect=True, extra_args=("--qa-tree-expand", "main", "--qa-tree-select-group", "views"))
    frame = inst.frame()
    ops.wait_connected(frame, "uitest.db", timeout=40)
    _wait_list_loaded(inst)

    with step("same_name_uses_the_selected_database_only"):
        first = design_view(frame, "s30r1_same")
        first_results = preview(first)
        wait_preview_lines(first_results, 1)
        row_cell(preview_grid(first_results), "primary-row")
        ops.activate_connection_row(ops.find_row(frame, "uitest.db", "已连接", timeout=10))
        A.wait_gone(lambda: ops.find_row(frame, "main", "库"), 10, "原库从树折叠")
        ops.activate_connection_row(ops.find_row(frame, "Preview Peer", "未连接", timeout=10))
        ops.wait_connected(frame, "Preview Peer", timeout=20)
        _select_tree_row(frame, "main", "库")
        A.click(button(frame, "Views"))
        _wait_list_loaded(inst)
        second = design_view(frame, "s30r1_same")
        second_results = preview(second)
        wait_preview_lines(second_results, 1)
        row_cell(preview_grid(second_results), "peer-row")
        assert not A.query(preview_grid(second_results), role_in=("table cell",), name="primary-row")
        assert _rpc(inst).count(PREVIEW_RPC) == 2

    with step("disconnect_only_stales_the_original_owner"):
        def peer_label():
            connected = ops.find_row(frame, "Preview Peer", "已连接", timeout=10)
            return A.find_one(connected, role_in=("label",), name="Preview Peer")

        menu = object_menu(frame, peer_label, "ctx.disconnect")
        A.window_action(menu, "ctx.disconnect")
        dialog = A.wait_dialog(inst.app, "断开连接？")
        A.click(button(dialog, "断开连接"))
        wait_visible_text(second_results, "过期")
        row_cell(preview_grid(second_results), "peer-row")
        assert "sensitive" not in A.states(button(second, "预览数据"))
        A.window_action(frame, "win.tab-2")
        first_results = preview_results(view_workspace(frame))
        wait_preview_lines(first_results, 1)
        row_cell(preview_grid(first_results), "primary-row")
        assert _rpc(inst).count(PREVIEW_RPC) == 2


def test_view_formats_once_and_does_not_run_sql(ui_instance):
    """F7 view_design.toolbar, view_design.workspace use lossless formatting and Undo."""
    inst, frame = sqlite_preview_fixture(ui_instance, "s30r1_view_format")
    original = "select id as summary_id from s30r1_source where id=7"
    page, editor = new_view_draft(frame, "s30r1_format_draft", original)
    before = len(_rpc(inst))
    A.click(view_action(page, "格式化"))
    A.wait_until(lambda: A.text_value(editor) != original, 8, "保真格式化产生一处编辑")
    assert sqlite_source(inst, A.text_value(editor)) == [(7,)]
    A.mouse_click(editor)
    A.press_keys("Control_L", "z")
    A.wait_until(lambda: A.text_value(editor) == original, 8, "一次 Undo 恢复整条查询")
    assert PREVIEW_RPC not in _rpc(inst)[before:]
    assert_no_ddl(_rpc(inst)[before:])


def view_split_state(inst, condition, reason):
    def read():
        lines = re.findall(r"^\[qa\.view-split\] (.+)$", inst.log_text(), re.M)
        if not lines:
            return None
        raw = dict(item.split("=", 1) for item in lines[-1].split())
        state = {key: int(raw[key]) for key in
                 ("position", "min", "max", "writes", "surface_x", "surface_y")}
        state["preferred"] = float(raw["preferred"])
        state["focused"] = raw["focused"] == "true"
        if min(state["surface_x"], state["surface_y"]) < 0:
            return None
        return state if condition(state) else None

    return A.wait_until(read, 12, reason)


def test_view_split_drag_keyboard_restore_and_reset_are_local(ui_instance, monkeypatch):
    """F6 view_design.splitter, view_design.preview_results handle and ratio preferences."""
    monkeypatch.setenv("SQARVO_QA_VIEW_SPLIT", "1")
    inst, frame = sqlite_preview_fixture(ui_instance, "s30r1_preview_split")
    page, editor = new_view_draft(frame, "s30r1_split", QUERY + " LIMIT 2")
    results = preview(page)
    wait_preview_lines(results, 2)
    A.find_one(page, role_in=("grouping",), name="视图预览分隔栏", timeout=8)
    initial = view_split_state(inst, lambda _: True, "读取原生分隔输入点")
    before = _rpc(inst)

    with step("drag_then_restore_without_another_query"):
        room = initial["max"] - initial["position"]
        change = room // 2 if room >= initial["position"] - initial["min"] else (initial["min"] - initial["position"]) // 2
        with A.mouse_drag(start_surface=(initial["surface_x"], initial["surface_y"])) as move:
            move(offset=(0, change // 2))
            move(offset=(0, change))
        dragged = view_split_state(inst, lambda state: state["writes"] == initial["writes"] + 1
                                   and state["preferred"] != initial["preferred"], "真实分隔拖动保存新偏好")
        A.click(button(results, "关闭预览结果"))
        A.wait_gone(lambda: any("showing" in A.states(node) for node in A.query(
            page, role_in=("grouping",), name="预览结果")), 8, "关闭后预览隐藏")
        A.click(view_action(page, "显示预览结果"))
        restored = preview_results(page)
        wait_preview_lines(restored, 2)
        view_split_state(inst, lambda state: state["writes"] == dragged["writes"]
                         and state["preferred"] == dragged["preferred"], "恢复结果区沿用标签偏好")
        row_cell(preview_grid(restored), "source-002")

    with step("native_keyboard_and_double_click_reset"):
        A.mouse_click(editor)
        A.press_keys("F8")
        view_split_state(inst, lambda state: state["focused"], "F8 聚焦视图分隔栏")
        A.press_keys("Down")
        A.press_keys("Return")
        keyboard = view_split_state(inst, lambda state: state["writes"] == dragged["writes"] + 1
                                     and state["preferred"] != dragged["preferred"], "键盘确认新偏好")
        A.mouse_click(editor)
        keyboard = view_split_state(inst, lambda state: state["writes"] == keyboard["writes"],
                                     "读取键盘调整后的原生分隔输入点")
        A.mouse_click_surface((keyboard["surface_x"], keyboard["surface_y"]), count=2)
        reset = view_split_state(inst, lambda state: state["writes"] == keyboard["writes"] + 1
                                  and state["preferred"] == initial["preferred"], "双击恢复初始偏好")
        offset = len(inst.log_text())
        A.window_action(frame, "win.theme-light")
        A.wait_until(lambda: "[theme] 样式重载：dark=false" in inst.log_text()[offset:],
                     8, "原生窗口使用新主题")
        row_cell(preview_grid(restored), "source-002")
        assert _rpc(inst) == before
        _record(inst, "S30-R1 native preview split", initial=initial, dragged=dragged, keyboard=keyboard, reset=reset)


@pytest.mark.parametrize("tier,theme", [
    ("compact", "dark"), ("compact", "light"),
    ("comfortable", "dark"), ("comfortable", "light"),
    ("large", "dark"), ("large", "light"),
])
def test_narrow_view_toolbar_actions_are_reachable(ui_instance, tier, theme):
    """F7/F9 view_design.workspace, view_design.toolbar allow input in a constrained window."""
    inst, frame = sqlite_preview_fixture(
        ui_instance, f"s30r1_preview_controls_{tier}_{theme}", tier=tier, theme=theme,
        extra_args=("--qa-design-layout-container",),
    )
    query = ("select id as preview_id\nfrom s30r1_source\nwhere id = 7 "
             + "and label = 'source-007' " * 24).rstrip()
    page, editor = new_view_draft(frame, "s30r1_name_" + "wide_name_" * 5, query)
    A.mouse_click(editor)
    A.press_keys("Control_L", "f")
    find = A.find_one(page, role_in=("entry", "text"), name="查找文本", timeout=8)
    A.set_text(find, "preview_id")
    A.find_one(page, role_in=("label",), name="1 处匹配", timeout=8)
    A.press_keys("Escape")
    for label in ("预览数据", "停止", "保存"):
        A.wait_until(lambda: "showing" in A.states(button(page, label)), 8, f"主要动作可达 {label}")
    assert "sensitive" not in A.states(button(page, "停止"))
    format_direct = visible_button(page, "格式化") is not None
    A.wait_enabled(view_action(page, "格式化"), 8, "原生或更多中的低频格式化动作可达")
    if not format_direct:
        A.press_keys("Escape")
        A.wait_gone(lambda: visible_button(page, "格式化"), 8, "更多菜单关闭")
    assert not A.query(page, role_in=("button",), name="SQL 预览")
    A.click(button(page, "保存"))
    dialog = _preview(inst)
    plan = A.text_value(_sql(dialog))
    assert "s30r1_name_" + "wide_name_" * 5 in plan
    assert query in plan
    A.press_keys("Escape")
    A.wait_gone(lambda: A.find_dialog(inst.app, "结构变更计划"), 8, "取消计划回到原视图草稿")
    A.wait_until(lambda: (origin := visible_button(page, "保存"))
                 and "focused" in A.states(origin), 8, "关闭确认后焦点返回保存")
    wait_preview_lines(preview(page), 1)
    assert _rpc(inst).count(PREVIEW_RPC) == 1
    assert "ApplyPlan" not in _rpc(inst)
    _record(inst, "constrained preview geometry", tier=tier, theme=theme,
            window=client_size(frame), workspace=client_size(page))
