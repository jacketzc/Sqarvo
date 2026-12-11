"""Reconnect existing table tabs through the isolated companion and saved profile."""

from contextlib import closing
import sqlite3

import pytest

import adapter as A
import ops
from ops import expect, step
from test_19_workspace_tabs import cancel_close
from test_21_data_page_top_toolbar import button, rpc_count
from test_22_data_page_grid import row_cell
from test_24_data_page_editing import entry
from test_05_disconnect import disconnect_confirmation
from test_48_dispatch_settlement import (
    PROFILE, connect_saved, disconnect_companion, open_saved_table, restart_companion, start_saved_fixture,
)


def test_reconnect_reads_active_then_deferred_table(ui_instance):
    """data_page, data_page.grid: the original tabs read again without opening duplicate tabs."""
    inst = ui_instance("reconnect_tables")
    with closing(sqlite3.connect(inst.db)) as db, db:
        db.executescript("CREATE TABLE deferred (id INTEGER PRIMARY KEY, note TEXT);"
                         "INSERT INTO deferred VALUES (1, 'old-deferred');"
                         "CREATE TABLE foreground (id INTEGER PRIMARY KEY, note TEXT);"
                         "INSERT INTO foreground VALUES (1, 'old-foreground');")
    frame = start_saved_fixture(inst)
    open_saved_table(frame, "deferred")
    row_cell(frame, "old-deferred")
    open_saved_table(frame, "foreground")
    row_cell(frame, "old-foreground")

    with step("replace_companion_and_change_fixture_rows"):
        disconnect_companion(inst)
        restart = A.find_one(frame, role_in=("button",), name="重启 Sqarvo", timeout=20)
        row_cell(frame, "old-foreground")
        with closing(sqlite3.connect(inst.db)) as db, db:
            db.executescript("UPDATE foreground SET note='new-foreground';"
                             "UPDATE deferred SET note='new-deferred';")
        reads = rpc_count(inst, "BrowseTable")
        restart_companion(inst, restart)
        connect_saved(frame)
        row_cell(frame, "new-foreground")
        expect(rpc_count(inst, "BrowseTable") == reads + 1, "only the active tab reads on reconnect")
    with step("activate_deferred_tab"):
        A.window_action(frame, "win.tab-2")
        row_cell(frame, "new-deferred")
        expect(rpc_count(inst, "BrowseTable") == reads + 2, "deferred tab reads on activation")
        A.wait_enabled(button(frame, "新增行：在当前表末尾新增一行"), 8)
        expect(rpc_count(inst, "ApplyRowChanges") == 0, "reconnect sends no writes")


def test_reconnect_keeps_changed_baseline_draft_frozen(ui_instance):
    """data_page, data_page.grid, object_tree.ctx_menu.disconnect: changed rows freeze the draft."""
    inst = ui_instance("reconnect_dirty")
    frame = start_saved_fixture(inst)
    open_saved_table(frame, "widgets")
    stage_edit(frame, "10", "91")
    row_cell(frame, "91")
    with step("reconnect_with_conflicting_row"):
        disconnect_companion(inst)
        restart = A.find_one(frame, role_in=("button",), name="重启 Sqarvo", timeout=20)
        row_cell(frame, "91")
        with closing(sqlite3.connect(inst.db)) as db, db:
            db.execute("UPDATE widgets SET qty=12 WHERE id=1")
        restart_companion(inst, restart)
        connect_saved(frame)
        A.find_one(frame, role_in=("label",), name_contains="无法确认对象身份连续", timeout=15)
        row_cell(frame, "91")
        expect("sensitive" not in A.states(button(frame, "应用更改")), "conflicting draft is frozen")
        expect(rpc_count(inst, "ApplyRowChanges") == 0, "no automatic submission")
    with step("frozen_draft_has_no_save_and_close_action"):
        A.window_action(frame, "win.close-tab")
        dialog = A.wait_dialog(inst.app, "关闭标签？")
        expect(not A.query(dialog, role_in=("button",), name_contains="保存"),
               "unverified draft cannot be saved through the close dialog")
        cancel_close(inst)
        row_cell(frame, "91")
    with step("discard_frozen_draft_and_refresh_the_same_tab"):
        ops.discard_table_drafts(inst, frame)
        refresh = button(frame, "刷新当前页")
        A.wait_enabled(refresh, 8)
        A.click(refresh)
        row_cell(frame, "12")
        A.wait_enabled(button(frame, "新增行：在当前表末尾新增一行"), 8)


def stage_edit(frame, old, new):
    A.mouse_click(row_cell(frame, old))
    A.press_keys("F2")
    A.set_text(entry(frame), new)
    A.press_keys("Return")


def disconnect_profile(inst, frame, profile):
    dialog = disconnect_confirmation(inst, frame, "已连接", name=profile)
    A.click(button(dialog, "断开连接"))
    ops.find_row(frame, profile, "未连接", timeout=15)


@pytest.mark.parametrize("replace_table", (False, True), ids=("unchanged", "same-name-replacement"))
def test_reconnect_freezes_draft_without_continuous_object_identity(ui_instance, replace_table):
    """data_page, data_page.grid, status_bar.row1.ops.apply, object_tree.ctx_menu.disconnect."""
    inst = ui_instance("reconnect_identity")
    frame = start_saved_fixture(inst)
    open_saved_table(frame, "widgets")
    stage_edit(frame, "10", "77")
    row_cell(frame, "77")

    with step("disconnect_and_optionally_replace_with_identical_columns_and_rows"):
        disconnect_profile(inst, frame, PROFILE)
        row_cell(frame, "77")
        expect("sensitive" not in A.states(button(frame, "应用更改")), "offline Apply is disabled")
        if replace_table:
            with closing(sqlite3.connect(inst.db)) as db, db:
                db.executescript("""
                    CREATE TABLE replacement(id INTEGER PRIMARY KEY, name TEXT NOT NULL, qty INTEGER NOT NULL);
                    INSERT INTO replacement SELECT * FROM widgets;
                    DROP TABLE widgets;
                    ALTER TABLE replacement RENAME TO widgets;
                """)

    with step("reconnect_keeps_unverified_draft_and_never_submits"):
        connect_saved(frame)
        A.find_one(frame, role_in=("label",), name_contains="无法确认对象身份连续", timeout=15)
        row_cell(frame, "77")
        expect("sensitive" not in A.states(button(frame, "应用更改")), "Apply remains disabled")
        A.press_keys("Control_L", "s")
        with closing(sqlite3.connect(f"{inst.db.as_uri()}?mode=ro", uri=True)) as db:
            expect(db.execute("SELECT qty FROM widgets WHERE id=1").fetchone() == (10,),
                   "original database value survived reconnect and Ctrl+S")
        expect(rpc_count(inst, "ApplyRowChanges") == 0, "no write dispatched")


def test_reconnect_keeps_unknown_commit_without_local_draft(ui_instance, monkeypatch):
    """data_page, data_page.toolbar.status_dot, tabs.close_dialog, tabs.close_dialog.save."""
    monkeypatch.setenv("SQARVO_QA_DROP_SUCCESS_REPLY", "CommitTransaction")
    inst = ui_instance("reconnect_unknown_commit")
    frame = start_saved_fixture(inst)
    open_saved_table(frame, "widgets")
    A.click(button(frame, "开始事务"))
    A.find_one(frame, role_in=("button",), name="取消（不开始事务）", timeout=10)
    A.click(A.query(frame, role_in=("button",), name="开始事务")[-1])
    A.wait_enabled(button(frame, "回滚事务"), 15)
    stage_edit(frame, "10", "74")
    A.click(button(frame, "应用更改"))

    with step("lose_real_commit_success_after_the_local_draft_was_applied"):
        commit = button(frame, "提交事务")
        A.wait_enabled(commit, 15)
        expect("sensitive" not in A.states(button(frame, "应用更改")), "local draft settled")
        A.click(commit)
        A.wait_until(lambda: "[qa.reply] suppressed successful CommitTransaction" in inst.log_text(),
                     15, "real Commit success suppressed before delivery")
        with closing(sqlite3.connect(f"{inst.db.as_uri()}?mode=ro", uri=True)) as db:
            expect(db.execute("SELECT qty FROM widgets WHERE id=1").fetchone() == (74,),
                   "independent reader saw the committed write")
        A.find_one(frame, role_in=("label",), name_contains="上一会话的事务结果未确认", timeout=15)

    with step("current_unknown_transaction_requires_close_confirmation"):
        A.window_action(frame, "win.close-tab")
        dialog = A.wait_dialog(inst.app, "关闭标签？")
        A.find_one(dialog, role_in=("label",), name_contains="事务结果未确认")
        expect(not A.query(dialog, role_in=("button",), name_contains="保存"),
               "unsettled current transaction cannot be saved through the dialog")
        cancel_close(inst)

    with step("new_session_reads_and_refresh_keeps_previous_outcome"):
        disconnect_profile(inst, frame, PROFILE)
        connect_saved(frame)
        A.wait_enabled(button(frame, "新增行：在当前表末尾新增一行"), 15)
        row_cell(frame, "74")
        dot = lambda: A.find_one(frame, name_contains="上一会话的事务结果未确认", timeout=15)
        dot()
        reads = rpc_count(inst, "BrowseTable")
        A.click(button(frame, "刷新当前页"))
        A.wait_until(lambda: rpc_count(inst, "BrowseTable") == reads + 1, 10,
                     "fresh read on new session")
        A.wait_enabled(button(frame, "刷新当前页"), 10)
        dot()
        expect(rpc_count(inst, "Commit") == 1
               and rpc_count(inst, "ApplyRowChanges") == 1, "neither transaction nor row write replayed")

    with step("new_draft_can_save_and_close_while_old_outcome_is_still_visible"):
        stage_edit(frame, "74", "81")
        row_cell(frame, "81")
        dot()
        A.window_action(frame, "win.close-tab")
        dialog = A.wait_dialog(inst.app, "关闭标签？")
        save = A.find_one(dialog, role_in=("button",), name="保存并关闭")
        A.find_one(dialog, role_in=("label",), name_contains="上一会话的事务结果未确认")
        A.click(save)
        A.wait_until(lambda: "标签 tab-t1 已移除" in inst.log_text(), 15,
                     "the original tab closed after saving")
        with closing(sqlite3.connect(f"{inst.db.as_uri()}?mode=ro", uri=True)) as db:
            expect(db.execute("SELECT qty FROM widgets WHERE id=1").fetchone() == (81,),
                   "new draft was persisted before the original tab closed")
        expect(rpc_count(inst, "Commit") == 1
               and rpc_count(inst, "ApplyRowChanges") == 2, "only the new draft was submitted")



def test_reconnect_retries_failed_table_session_on_next_activation(ui_instance, monkeypatch):
    """data_page: a failed child session is retried once on activation of the existing tab."""
    monkeypatch.setenv("SQARVO_QA_FAIL_FIRST_TABLE_RECONNECT", "1")
    inst = ui_instance("reconnect_retry")
    frame = start_saved_fixture(inst)
    open_saved_table(frame, "widgets")
    row_cell(frame, "10")

    with step("one_recovery_attempt_fails_and_the_active_tab_keeps_its_last_rows"):
        disconnect_profile(inst, frame, PROFILE)
        with closing(sqlite3.connect(inst.db)) as db, db:
            db.execute("UPDATE widgets SET qty=63 WHERE id=1")
        reads = rpc_count(inst, "BrowseTable")
        connect_saved(frame)
        A.wait_until(lambda: "qa.table_reconnect_rejected" in inst.log_text(), 15,
                     "first table reconnect was rejected")
        row_cell(frame, "10")
        expect(rpc_count(inst, "BrowseTable") == reads, "failed child session sent no read")

    with step("reenter_original_tab_and_recover"):
        A.window_action(frame, "win.tab-1")
        A.window_action(frame, "win.tab-2")
        row_cell(frame, "63")
        expect(rpc_count(inst, "BrowseTable") == reads + 1, "one fresh read on reactivation")
        expect(rpc_count(inst, "ApplyRowChanges") == 0, "recovery sent no writes")
