"""Phase 2 acceptance across native commands and independent SQLite readbacks."""

from contextlib import closing
import sqlite3

import pytest
from gi.repository import Atspi, GLib

import adapter as A
import ops
from ops import expect, step
from test_21_data_page_top_toolbar import button, choose_dropdown, enter_filter, rpc_count
from test_22_data_page_grid import header, row_cell
from test_24_data_page_editing import entry
from test_25_data_page_clipboard import (
    ROWS, clipboard_text, fixture, hide_column, preview, select_cell, status, wait_preview_closed,
)

pytestmark = pytest.mark.sql


def query_fixture(inst, sql):
    with closing(sqlite3.connect(f"{inst.db.as_uri()}?mode=ro", uri=True)) as db:
        return db.execute(sql).fetchall()


def test_transaction_paste_undo_apply_and_commit(ui_instance):
    """X16.1: data_page.paste_preview, data_page.toolbar.commit_txn, status_bar.row1.ops."""
    inst, frame = fixture(ui_instance)
    A.click(button(frame, "专注模式"))
    A.click(button(frame, "开始事务"))
    button(frame, "取消（不开始事务）")
    A.click(A.query(frame, role_in=("button",), name="开始事务")[-1])
    A.wait_enabled(button(frame, "回滚事务"), 10)
    hide_column(frame)
    writes = "SELECT * FROM cells ORDER BY id"
    data = "tx-a\t61\ntx-b\t62"
    before_apply = rpc_count(inst, "ApplyRowChanges")
    before_commit = rpc_count(inst, "Commit")

    def stage_matrix():
        select_cell(frame, "a1")
        # Undo can disable its focused button while retaining the grid selection.
        # Focus the selected row before sending the grid-scoped paste shortcut.
        ops.click_tree_until(lambda: row_cell(frame, "a1"),
                             lambda: "focused" in A.states(row_cell(frame, "a1").get_parent()),
                             what="粘贴前选中的数据行获得键盘焦点")
        with clipboard_text(data):
            A.press_keys("Control_L", "v")
            A.click(button(preview(frame), "暂存"))
        wait_preview_closed(frame)
        for value in ("tx-a", "61", "tx-b", "62"):
            row_cell(frame, value)

    with step("stage_and_undo_one_atomic_operation"):
        stage_matrix()
        expect("sensitive" not in A.states(button(frame, "提交事务")),
               "unapplied matrix blocks explicit Commit")
        expect(query_fixture(inst, writes) == ROWS, "TSV staging writes nothing")
        A.click(button(frame, "撤销最近一次更改"))
        for value in ("a1", "11", "a2", "22"):
            row_cell(frame, value)
        expect(rpc_count(inst, "ApplyRowChanges") == before_apply, "Undo writes nothing")

    with step("apply_is_visible_in_transaction_only"):
        stage_matrix()
        A.click(button(frame, "应用更改"))
        A.wait_until(lambda: "提交完成：影响 2 行，逐行失败 0" in inst.log_text(), 10,
                     "SQLite applied the two edited rows")
        A.wait_enabled(button(frame, "提交事务"), 10)
        expect(query_fixture(inst, writes) == ROWS, "independent SQLite reader sees uncommitted values")
        expect(rpc_count(inst, "ApplyRowChanges") == before_apply + 1, "one Apply")
        expect(rpc_count(inst, "Commit") == before_commit, "Apply did not Commit")
        expect("sensitive" not in A.states(button(frame, "撤销最近一次更改")),
               "confirmed Apply retires the old TSV history")

    with step("commit_publishes_the_actual_values"):
        A.click(button(frame, "提交事务"))
        expected = [(1001, "tx-a", "h1", 61), (1002, "tx-b", "h2", 62), ROWS[2]]
        A.wait_until(lambda: query_fixture(inst, writes) == expected, 10, "commit visible outside session")
        A.wait_enabled(button(frame, "开始事务"), 10)
        expect(rpc_count(inst, "Commit") == before_commit + 1, "one explicit Commit")


def test_mixed_insert_update_delete_failure_then_retry(ui_instance):
    """S15 mixed Apply: data_page.editor, data_page.toolbar.status_cluster, status_bar.row1.ops.apply."""
    inst = ui_instance("mixed_apply_retry")
    with closing(sqlite3.connect(inst.db)) as db, db:
        db.executescript("""
            CREATE TABLE mixed_apply(id INTEGER PRIMARY KEY, label TEXT NOT NULL,
                                     qty INTEGER NOT NULL DEFAULT 41);
            INSERT INTO mixed_apply VALUES (1,'one',11), (2,'two',22), (3,'three',33);
            CREATE TABLE applied_event(kind TEXT, id INTEGER, qty INTEGER);
            CREATE TRIGGER log_insert AFTER INSERT ON mixed_apply BEGIN
                INSERT INTO applied_event VALUES ('insert', NEW.id, NEW.qty);
            END;
            CREATE TRIGGER log_update AFTER UPDATE ON mixed_apply BEGIN
                INSERT INTO applied_event VALUES ('update', NEW.id, NEW.qty);
            END;
            CREATE TRIGGER log_delete AFTER DELETE ON mixed_apply BEGIN
                INSERT INTO applied_event VALUES ('delete', OLD.id, OLD.qty);
            END;
            CREATE TRIGGER fail_delete BEFORE DELETE ON mixed_apply WHEN OLD.id=3 BEGIN
                SELECT RAISE(ABORT, 's16 synthetic write failure');
            END;
        """)
    frame = ops.open_table_for_qa(inst, "mixed_apply")
    apply = button(frame, "应用更改")
    source = "SELECT * FROM mixed_apply ORDER BY id"
    audit = "SELECT * FROM applied_event ORDER BY rowid"
    original = [(1, "one", 11), (2, "two", 22), (3, "three", 33)]

    def confirm_apply():
        A.wait_enabled(apply, 8)
        A.click(apply)
        dialog = A.wait_dialog(inst.app, "确认提交变更？")
        text = ops.labels(dialog)
        A.click(button(dialog, "确认提交"))
        return text

    with step("required_insert_failure_keeps_update_and_delete_drafts"):
        A.mouse_click(row_cell(frame, "11"))
        A.press_keys("F2")
        A.set_text(entry(frame), "71")
        A.press_keys("Return")
        row_cell(frame, "71")
        row = row_cell(frame, "three").get_parent()
        A.Atspi.Selection.select_child(row.get_parent(), row.get_index_in_parent())
        delete = button(frame, "删除选中行：标记为待删除（提交前可撤销）")
        A.wait_enabled(delete, 8)
        A.click(delete)
        A.click(button(frame, "新增行：在当前表末尾新增一行"))
        row_cell(frame, "+")
        confirmation = confirm_apply()
        expect(any("新增失败时，本次编辑和删除仍留在草稿中" in text for text in confirmation),
               "risk confirmation explains execution order", confirmation)
        status(frame, "本次更改未应用")
        status(frame, "列 label 不能为空")
        row_cell(frame, "71")
        row_cell(frame, "×3")
        expect(query_fixture(inst, source) == original and query_fixture(inst, audit) == [],
               "required-field failure applied nothing")
        expect(rpc_count(inst, "InsertRows") == 1 and rpc_count(inst, "ApplyRowChanges") == 0,
               "existing rows were not submitted when INSERT failed")

    with step("insert_commits_and_second_batch_really_fails"):
        draft = row_cell(frame, "+").get_parent()
        header(frame, "label · TEXT")
        label_cell = A.find_one(draft, role_in=("table cell",), name="省略 → 数据库决定")
        focused = []
        focus_event = "object:state-changed:focused"
        listener = Atspi.EventListener.new(lambda event: focused.append(event.source) if event.detail1 else None)
        expect(listener.register(focus_event), "subscribe to native editor focus")
        context = GLib.MainContext.default()

        def focused_omit():
            while context.pending():
                context.iteration(False)
            return next((node for node in reversed(focused)
                         if "省略该列" in A.nm(node) and "focused" in A.states(node)), None)

        try:
            A.mouse_click(label_cell, count=2, vertical_fraction=0.8)
            omitted = A.wait_until(focused_omit, 8, "draft editor focus")
        finally:
            listener.deregister(focus_event)
        card = omitted.get_parent().get_parent()
        A.find_one(card, role_in=("label",), name="新增行 · label", timeout=8)
        choice = A.find_one(card, role_in=("radio button", "check box"), name="值")
        A.press_keys("Up")
        A.press_keys("Up")
        A.wait_until(lambda: "checked" in A.states(choice), 8, "explicit Value mode")
        A.set_text(A.find_one(card, role_in=("entry", "text"), name="值"), "new-record")
        A.click(button(card, "应用"))
        row_cell(frame, "new-record")
        confirm_apply()
        A.wait_until(lambda: rpc_count(inst, "InsertRows") == 2 and query_fixture(inst, audit)
                     == [("insert", 4, 41)], 10, "independent SQLite sees only the inserted row")
        followup = A.wait_dialog(inst.app, "确认提交变更？")
        A.click(button(followup, "确认提交"))
        status(frame, "Failed to apply SQLite row changes [io.error]")
        A.find_one(frame, role_in=("button",), name_contains="待提交 2 条（含 1 个删除）", timeout=8)
        expect(query_fixture(inst, source) == original + [(4, "new-record", 41)],
               "the subsequent update/delete transaction rolled back")
        expect(query_fixture(inst, audit) == [("insert", 4, 41)], "exactly one real write so far")
        expect(not A.query(frame, role_in=("table cell",), name="+"), "committed new row is no longer a draft")
        for value in ("new-record", "71", "×3"):
            row_cell(frame, value)
        expect(rpc_count(inst, "ApplyRowChanges") == 1, "the second stage reached SQLite")

    with step("retry_only_updates_and_deletes_remaining_rows"):
        with closing(sqlite3.connect(inst.db)) as db, db:
            db.execute("DROP TRIGGER fail_delete")
        confirmation = confirm_apply()
        expect(not any("新增失败时" in text for text in confirmation), "retry excludes committed insert")
        A.wait_until(lambda: query_fixture(inst, source) == [(1, "one", 71), (2, "two", 22),
                                                              (4, "new-record", 41)],
                     10, "retry committed just the outstanding update and delete")
        status(frame, "已提交 2 行 · 失败 0 行 · 脏行 0")
        expect(query_fixture(inst, audit) == [("insert", 4, 41), ("update", 1, 71), ("delete", 3, 33)],
               "audit triggers prove there was no duplicate write")
        expect(rpc_count(inst, "InsertRows") == 2 and rpc_count(inst, "ApplyRowChanges") == 2,
               "retry only dispatched the row-change batch")


def test_filter_sort_and_column_change_invalidate_pending_paste(ui_instance):
    """X16.4: data_page.filter_panel, data_page.sort_panel, data_page.paste_preview, status_bar.row1.pager."""
    inst = ui_instance("browse_paste_identity")
    with closing(sqlite3.connect(inst.db)) as db, db:
        db.execute("CREATE TABLE cells (id INTEGER PRIMARY KEY, a TEXT, hidden TEXT, qty INTEGER)")
        db.executemany("INSERT INTO cells VALUES (?,?,?,?)",
                       ((i, f"row-{i}", f"hidden-{i}", i + 1000) for i in range(1, 505)))
    frame = ops.open_table_for_qa(inst, "cells")
    A.click(button(frame, "专注模式"))
    with step("combine_filter_and_sort_then_go_to_page_two"):
        A.click(button(frame, "排序"))
        A.click(button(frame, "添加排序"))
        choose_dropdown(frame, "ASC", "DESC")
        A.click(button(frame, "应用"))
        row_cell(frame, "row-504")
        A.click(button(frame, "关闭面板"))
        A.click(button(frame, "筛选"))
        condition = enter_filter(frame, "1")
        choose_dropdown(condition, "=", ">", 4)
        A.click(button(frame, "应用"))
        A.wait_until(lambda: "排序键 1 个，筛选 1 条" in inst.log_text(), 10, "combined SQLite request")
        A.click(button(frame, "关闭面板"))
        A.wait_enabled(button(frame, "下一页"), 8)
        A.click(button(frame, "下一页"))
        row_cell(frame, "row-4")
        hide_column(frame)

    with step("column_layout_invalidates_preview_and_refresh_keeps_page"):
        before = rpc_count(inst, "BrowseTable")
        select_cell(frame, "row-4")
        with clipboard_text("would-change\t921"):
            A.press_keys("Control_L", "v")
            dialog = preview(frame)
            contents = A.find_one(dialog, name="目标列及新旧值")
            expect("qty" in A.text_value(contents), "paste mapped past the hidden column")
        A.click(button(frame, "列显隐"))
        A.click(button(frame, "全部显示"))
        A.click(button(frame, "关闭面板"))
        header(frame, "hidden · TEXT")
        A.click(button(dialog, "暂存"))
        wait_preview_closed(frame)
        status(frame, "操作目标已变化")
        row_cell(frame, "row-4")
        expect(rpc_count(inst, "BrowseTable") == before, "layout and stale preview are local")
        select_cell(frame, "row-4")
        with clipboard_text("another-local-draft"):
            A.press_keys("Control_L", "v")
            row_cell(frame, "another-local-draft")
        ops.discard_table_drafts(inst, frame)
        row_cell(frame, "row-4")
        A.click(button(frame, "刷新当前页"))
        A.wait_until(lambda: rpc_count(inst, "BrowseTable") == before + 1
                     and "offset=500，主动刷新=true，计数=true，排序键 1 个，筛选 1 条" in inst.log_text(),
                     10, "refresh preserves second page and applied options")
        row_cell(frame, "row-4")
        expect(query_fixture(inst, "SELECT id, a, qty FROM cells WHERE id=4") == [(4, "row-4", 1004)],
               "stale preview left SQLite unchanged")


def test_table_detail_and_toolbar_commands_across_density(ui_instance):
    """A06.11/A09.12: data_page.toolbar, data_page.detail, status_bar.row1, shell.toolbar.layout."""
    from test_10_layout import resize

    inst, frame = fixture(ui_instance)
    before = rpc_count(inst, "BrowseTable")
    for tier, size in (("comfortable", (1050, 750)), ("large", (1260, 900)), ("compact", (840, 600))):
        with step(f"workspace_commands_{tier}"):
            offset = len(inst.log_text())
            A.window_action(frame, f"win.tier-{tier}")
            A.wait_until(lambda: f"[tier] 档位 {tier} 已记入" in inst.log_text()[offset:],
                         10, "density action is applied")
            resize(*size)
            bar = A.find_one(frame, role_in=("grouping",), name="工作区操作")
            for name in ("应用更改", "停止", "首页（offset = 0）", "上一页", "下一页", "末页（需要总数）"):
                expect("showing" in A.states(button(bar, name)), f"{name} remains reachable")
            node = A.query(frame, role_in=("button",), name="列显隐")
            if not any("showing" in A.states(control) for control in node):
                A.click(button(frame, "更多表格工具"))
            A.click(button(frame, "列显隐"))
            A.find_one(frame, role_in=("entry", "text", "search box"), name="搜索字段", timeout=8)
            A.click(button(frame, "关闭面板"))
            select_cell(frame, "a1")
            A.click(button(bar, "只看选中行"))
            detail = A.find_one(frame, role_in=("tree table",), name="字段 / 值视图", timeout=8)
            row_cell(detail, "a1")
            A.click(button(bar, "显示所有行"))
            row_cell(frame, "a1")
    expect(rpc_count(inst, "BrowseTable") == before, "view and density transitions do not re-read the page")


def test_sqlite_count_timeout_renders_unknown_total_and_allows_next_page(ui_instance):
    """A09.5/A09.6 X16.6: status_bar.row1.pager, data_page.grid and data_page.badges."""
    inst = ui_instance("sqlite_unknown_total")
    with closing(sqlite3.connect(inst.db)) as db, db:
        db.executescript("""
            CREATE TABLE count_base(id INTEGER PRIMARY KEY);
            WITH RECURSIVE seq(id) AS (VALUES(1) UNION ALL SELECT id+1 FROM seq WHERE id < 50000)
            INSERT INTO count_base SELECT id FROM seq;
            CREATE VIEW slow_count AS
                SELECT 'row-' || a.id || '-' || b.id AS label FROM count_base a CROSS JOIN count_base b;
        """)
    frame = ops.open_table_for_qa(inst, "slow_count")
    with step("real_count_times_out_but_rows_still_navigate"):
        row_cell(frame, "row-1-1")
        A.find_one(frame, role_in=("label",), name="1 / ?", timeout=8)
        expect("sensitive" not in A.states(button(frame, "末页（需要总数）")),
               "the unknown total cannot locate a last page")
        next_page = button(frame, "下一页")
        A.wait_enabled(next_page, 8)
        A.click(next_page)
        row_cell(frame, "row-1-501")
        A.find_one(frame, role_in=("label",), name="2 / ?", timeout=8)
        expect(rpc_count(inst, "BrowseTable") == 2, "next page does not request extra counts")
