"""Reconnect existing table tabs through the isolated companion and saved profile."""

from contextlib import closing
import sqlite3

import adapter as A
import ops
from ops import expect, step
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
        A.find_one(frame, role_in=("label",), name_contains="无法确认草稿基线", timeout=15)
        row_cell(frame, "91")
        expect("sensitive" not in A.states(button(frame, "应用更改")), "conflicting draft is frozen")
        expect(rpc_count(inst, "ApplyRowChanges") == 0, "no automatic submission")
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


def test_reconnect_revalidates_unchanged_draft_before_apply(ui_instance):
    """data_page, data_page.grid, status_bar.row1.ops.apply, object_tree.ctx_menu.disconnect."""
    inst = ui_instance("reconnect_clean_baseline")
    frame = start_saved_fixture(inst)
    open_saved_table(frame, "widgets")
    stage_edit(frame, "10", "77")
    row_cell(frame, "77")

    def data_value():
        with closing(sqlite3.connect(f"{inst.db.as_uri()}?mode=ro", uri=True)) as db:
            return db.execute("SELECT qty FROM widgets WHERE id=1").fetchone()[0]

    with step("disconnect_saved_profile_retains_confirmed_input"):
        disconnect_profile(inst, frame, PROFILE)
        row_cell(frame, "77")
        expect("sensitive" not in A.states(button(frame, "应用更改")), "offline Apply is disabled")
    with step("reconnect_reads_baseline_before_user_apply"):
        connect_saved(frame)
        A.wait_enabled(button(frame, "应用更改"), 15)
        row_cell(frame, "77")
        expect(data_value() == 10 and rpc_count(inst, "ApplyRowChanges") == 0,
               "fresh read retained the draft without submitting")
        A.click(button(frame, "应用更改"))
        A.wait_until(lambda: data_value() == 77, 15, "independent read after explicit Apply")
        expect(rpc_count(inst, "ApplyRowChanges") == 1, "one explicit submission")
