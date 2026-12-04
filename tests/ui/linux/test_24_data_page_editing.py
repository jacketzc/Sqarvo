"""S13 editing and local Undo on the native table workspace."""

from contextlib import closing
import json
import sqlite3

import pytest

import adapter as A
import ops
from ops import expect, step
from test_21_data_page_top_toolbar import button, rpc_count as method_count
from test_22_data_page_grid import header, row_cell, rpc_count

pytestmark = pytest.mark.sql


def fixture(ui_instance, rows=502):
    inst = ui_instance("table_editing")
    with closing(sqlite3.connect(inst.db)) as db:
        for table in ("edit_grid", "edit_other"):
            db.execute(f"CREATE TABLE {table} (id INTEGER PRIMARY KEY, qty INT, name VARCHAR(40), memo TEXT)")
            db.executemany(f"INSERT INTO {table} VALUES (?,?,?,?)",
                           ((i, 1000 + i, f"name-{i}", f"memo-{i}") for i in range(1, rows + 1)))
        db.commit()
    return inst, ops.open_table_for_qa(inst, "edit_grid")


def entry(frame):
    return A.wait_until(lambda: next((item for item in A.query(
        frame, role_in=("entry", "text"), name="格内值") if "showing" in A.states(item)), None),
        8, "可见的格内编辑器")


def write_browse_counts(inst):
    return tuple(method_count(inst, method) for method in (
        "BrowseTable", "BeginTransaction", "CommitTransaction",
        "ApplyRowChanges", "InsertRows", "RollbackTransaction",
    ))


def db_values(inst):
    with closing(sqlite3.connect(inst.db)) as db:
        return db.execute("SELECT qty FROM edit_grid WHERE id IN (1,2) ORDER BY id").fetchall()


def test_read_only_connection_explains_blocked_cell_edit_in_toolbar(ui_instance):
    """data_page.banner, data_page.badges, data_page.toolbar.status_cluster."""
    inst = ui_instance("s30_read_only_connection")
    with closing(sqlite3.connect(inst.db)) as db:
        db.execute("CREATE TABLE read_sample (id INTEGER PRIMARY KEY, name TEXT)")
        db.execute("INSERT INTO read_sample VALUES (1, 'immutable-sample')")
        db.commit()
    profile = inst.home / "readonly.json"
    profile.write_text(json.dumps({
        "driver": "sqlite", "path": str(inst.db), "read_only": True,
    }), encoding="utf-8")
    inst.start(extra_args=("--qa-profile", str(profile), "--qa-tree-expand", "main",
                           "--qa-tree-activate", "read_sample"))
    frame = inst.frame()
    data = A.find_one(frame, role_in=("panel",), name="read_sample", timeout=20)
    chip = A.find_one(data, role_in=("label",), name="只读", timeout=10)
    assert "连接以只读方式打开" in A.description(chip)
    assert not A.query(data, role_in=("grouping",), name_contains="只读：")
    with step("real_read_only_profile_keeps_rows_and_blocks_edits"):
        before = write_browse_counts(inst)
        A.mouse_click(row_cell(data, "immutable-sample"))
        A.press_keys("F2")
        status = A.find_one(data, role_in=("grouping",), name="操作状态")
        A.find_one(status, role_in=("label",), name_contains="连接以只读方式打开")
        assert not A.query(data, role_in=("entry", "text"), name="格内值")
        assert write_browse_counts(inst) == before
        with closing(sqlite3.connect(inst.db)) as db:
            assert db.execute("SELECT * FROM read_sample").fetchall() == [(1, "immutable-sample")]


def test_inline_validation_navigation_and_undo(ui_instance):
    """A08.E1–E3/E9. data_page.grid, data_page.grid.cell, data_page.editor."""
    inst, frame = fixture(ui_instance)
    before = rpc_count(inst)
    with step("f2_preserves_original_and_uses_native_text_shortcuts"):
        A.mouse_click(row_cell(frame, "1001"))
        A.mouse_click(row_cell(frame, "1002"), modifiers=("Control_L",))
        A.press_keys("F2")
        expect(not A.query(frame, role_in=("entry", "text"), name="格内值"), "multiselection cannot edit")
        A.mouse_click(row_cell(frame, "1001"))
        A.press_keys("F2")
        field = entry(frame)
        A.press_keys("9")
        expect(A.text_value(field) == "10019", "F2 preserves the original and puts the caret at the end")
        A.press_keys("Control_L", "z")
        expect(A.text_value(field) == "1001", "Ctrl+Z inside the editor affects entry text")
        A.press_keys("Control_L", "a")
        A.press_keys("Control_L", "c")
        A.press_keys("End")
        A.press_keys("Control_L", "v")
        A.wait_until(lambda: A.text_value(field) == "10011001", 5, "native text clipboard")
        A.set_text(field, "invalid")
        A.mouse_click(row_cell(frame, "1002"))
        expect(A.text_value(entry(frame)) == "invalid", "invalid input survives a click on another cell")
        expect("focused" in A.states(entry(frame)) or "invalid-entry" in A.states(entry(frame)),
               "invalid input remains the active target")
        A.press_keys("Escape")
        row_cell(frame, "1001")
    with step("enter_tab_backtab_stage_without_writes_and_grid_undo"):
        A.press_keys("Return")
        A.set_text(entry(frame), "501")
        A.press_keys("Return")
        row_cell(frame, "501")
        A.press_keys("F2")
        expect(A.text_value(entry(frame)) == "1002", "Enter moves to the next row in the same field")
        A.set_text(entry(frame), "502")
        A.press_keys("Tab")
        A.press_keys("F2")
        expect(A.text_value(entry(frame)) == "name-2", "Tab moves to the next eligible field")
        A.press_keys("Shift_L", "Tab")
        A.press_keys("F2")
        expect(A.text_value(entry(frame)) == "502", "Shift+Tab returns to the previous field")
        A.press_keys("Escape")
        A.press_keys("Control_L", "z")
        row_cell(frame, "1002")
        A.press_keys("Control_L", "z")
        row_cell(frame, "1001")
        expect(db_values(inst) == [(1001,), (1002,)] and rpc_count(inst) == before,
               "staging, navigation and Undo are local")


def test_inline_scroll_rebind_and_submit(ui_instance):
    """A08.E7–E10. data_page.grid.cell, data_page.editor, status_bar.row1.ops.apply."""
    inst, frame = fixture(ui_instance)
    before = rpc_count(inst)
    with step("scroll_rebind_preserves_active_identity"):
        A.mouse_click(row_cell(frame, "1001"), count=2)
        A.set_text(entry(frame), "701")
        A.mouse_scroll(header(frame, "qty · INT"), 160)
        A.wait_gone(lambda: A.query(frame, role_in=("entry", "text"), name="格内值"),
                    8, "active field released by virtualization")
        A.mouse_scroll(header(frame, "qty · INT"), -200)
        expect(A.text_value(entry(frame)) == "701", "rebind restores the same buffered input")
        A.press_keys("Return")
        row_cell(frame, "701")
        expect(rpc_count(inst) == before and db_values(inst) == [(1001,), (1002,)],
               "staging left SQLite unchanged")
    with step("real_apply_retires_undo_for_applied_row"):
        A.press_keys("Control_L", "s")
        A.wait_until(lambda: db_values(inst) == [(701,), (1002,)], 10, "real SQLite update")
        A.press_keys("Control_L", "z")
        row_cell(frame, "701")
        expect(db_values(inst) == [(701,), (1002,)], "Undo cannot resurrect a sent value")


def test_unconfirmed_input_guards_and_two_table_tabs(ui_instance):
    """A06.7/E7–E9. data_page.toolbar.begin_txn, data_page.filter_panel, data_page.sort_panel,
    data_page.editor, data_page.detail, status_bar.row1.pager, status_bar.row1.ops.refresh,
    tabs.close_dialog, shell.window."""
    from test_19_workspace_tabs import expect_active, tab
    from test_21_data_page_top_toolbar import close_panel, enter_filter

    inst, frame = fixture(ui_instance)
    with step("open_second_independent_table"):
        other = ops.find_row(frame, "edit_other", "表", timeout=10)
        A.mouse_click(A.find_one(other, role_in=("label",), name="edit_other"), count=2)
        expect_active(frame, "edit_other")
        row_cell(frame, "1001")
        A.mouse_click(tab(frame, "edit_grid"), horizontal_fraction=0.25)
        expect_active(frame, "edit_grid")
    with step("guards_block_refresh_filter_sort_pager_and_begin"):
        before = write_browse_counts(inst)
        A.mouse_click(row_cell(frame, "1001"))
        A.press_keys("F2")
        A.set_text(entry(frame), "invalid first tab")
        for name in ("开始事务", "应用更改", "下一页",
                     "新增行：在当前表末尾新增一行",
                     "删除选中行：标记为待删除（提交前可撤销）"):
            expect("sensitive" not in A.states(button(frame, name)), f"{name} disabled")
        detail = A.find_one(frame, role_in=("toggle button",), name_contains="只看选中行")
        expect("sensitive" not in A.states(detail), "detail cannot change the active target")
        f5_counts = rpc_count(inst)
        A.press_keys("F5")
        A.find_one(frame, role_in=("label",), name="请先暂存或取消当前输入。")
        expect(rpc_count(inst) == f5_counts, "rejected F5 does not even query Inspector metadata")
        A.press_keys("Control_L", "s")
        A.click(button(frame, "筛选"))
        enter_filter(frame, "2")
        expect("sensitive" not in A.states(button(frame, "应用")), "Filter cannot replace active data")
        close_panel(frame)
        A.click(button(frame, "排序"))
        A.click(button(frame, "添加排序"))
        expect("sensitive" not in A.states(button(frame, "应用")), "Sort cannot replace active data")
        close_panel(frame)
        expect(write_browse_counts(inst) == before, "guards issue zero browse or write RPCs",
               (before, write_browse_counts(inst)))
    with step("columns_and_density_preserve_buffer"):
        A.mouse_click(button(frame, "列显隐"))
        check = A.find_one(frame, role_in=("check box",), name="qty", timeout=8)
        A.click(button(frame, "全部隐藏"))
        A.find_one(frame, role_in=("label",), name="已显示 4 / 4 列")
        expect("checked" in A.states(check), "the edited column stays visible")
        A.click(button(frame, "关闭面板"))
        A.wait_gone(lambda: A.query(frame, role_in=("button",), name="关闭面板"),
                    8, "closing Columns leaves the active editor intact")
        A.window_action(frame, "win.tier-comfortable")
        A.wait_until(lambda: "[tier] 界面密度：" in inst.log_text(), 8, "actual density change")
        expect(A.text_value(entry(frame)) == "invalid first tab", "density preserves buffer")
    with step("switch_tabs_and_undo_only_the_current_tab"):
        A.mouse_click(tab(frame, "edit_other"), horizontal_fraction=0.25)
        expect_active(frame, "edit_other")
        A.mouse_click(row_cell(frame, "1001"))
        A.press_keys("F2")
        A.set_text(entry(frame), "801")
        A.press_keys("Return")
        row_cell(frame, "801")
        A.press_keys("Control_L", "z")
        row_cell(frame, "1001")
        A.mouse_click(tab(frame, "edit_grid"), horizontal_fraction=0.25)
        expect_active(frame, "edit_grid")
        expect(A.text_value(entry(frame)) == "invalid first tab", "original tab retains input")
    with step("close_guards_offer_cancel_and_keep_invalid_text"):
        A.press_keys("Control_L", "w")
        dialog = A.wait_dialog(inst.app, "关闭标签？")
        A.find_one(dialog, role_in=("label",), name_contains="未确认的输入")
        expect(not A.query(dialog, role_in=("button",), name_contains="保存"), "invalid text is not eligible for Save")
        A.click(button(dialog, "取消"))
        A.wait_gone(lambda: A.find_dialog(inst.app, "关闭标签？"), 8, "tab close prompt closes")
        expect(A.text_value(entry(frame)) == "invalid first tab", "tab close cancellation preserves input")
        A.press_keys("Control_L", "Shift_L", "w")
        dialog = A.wait_dialog(inst.app, "有未提交的更改")
        A.find_one(dialog, role_in=("label",), name_contains="未确认的输入")
        A.click(button(dialog, "取消"))
        A.wait_gone(lambda: A.find_dialog(inst.app, "有未提交的更改"), 8, "window close prompt closes")
        expect(A.text_value(entry(frame)) == "invalid first tab", "window close cancellation preserves input")
        expect(db_values(inst) == [(1001,), (1002,)], "both dirty buffers remained local")
        A.press_keys("Control_L", "w")
        dialog = A.wait_dialog(inst.app, "关闭标签？")
        A.click(button(dialog, "放弃更改并关闭"))
        A.wait_gone(lambda: A.query(frame, role_in=("page tab",), name="edit_grid"),
                    10, "approved close discards only its own active edit")
        expect_active(frame, "edit_other")


def test_real_partial_apply_retires_only_nonlocal_undo(ui_instance):
    """A08.E9/E10. data_page.errors, data_page.grid.cell, status_bar.row1.ops.apply."""
    inst, frame = fixture(ui_instance)
    with step("stage_two_rows_and_make_one_missing_in_sqlite"):
        A.mouse_click(row_cell(frame, "1001"))
        A.press_keys("F2")
        A.set_text(entry(frame), "901")
        A.press_keys("Return")
        A.press_keys("F2")
        A.set_text(entry(frame), "902")
        A.press_keys("Return")
        row_cell(frame, "902")
        with closing(sqlite3.connect(inst.db)) as db, db:
            db.execute("DELETE FROM edit_grid WHERE id = 2")
    with step("real_partial_result_and_late_undo"):
        A.press_keys("Control_L", "s")
        A.wait_until(lambda: db_values(inst) == [(901,)], 10, "real SQLite update and missing row")
        row_cell(frame, "!2")
        A.find_one(frame, role_in=("label",), name_contains="[table_data.row_deleted]")
        A.press_keys("Control_L", "z")
        row_cell(frame, "901")
        expect(db_values(inst) == [(901,)], "successful or missing rows cannot be undone")


@pytest.mark.parametrize("missing_id", [1, 2], ids=["delete-missing", "update-missing"])
def test_mixed_apply_settles_by_operation_identity(ui_instance, missing_id):
    """data_page.errors, data_page.grid.cell, status_bar.row1.ops.apply."""
    inst, frame = fixture(ui_instance, rows=3)

    def read_rows():
        with closing(sqlite3.connect(inst.db)) as db:
            return db.execute("SELECT id, qty FROM edit_grid ORDER BY id").fetchall()

    with step("stage_delete_before_update_then_remove_one_target_in_sqlite"):
        A.mouse_click(row_cell(frame, "1"))
        A.click(button(frame, "删除选中行：标记为待删除（提交前可撤销）"))
        row_cell(frame, "×1")
        A.mouse_click(row_cell(frame, "1002"))
        A.press_keys("F2")
        A.set_text(entry(frame), "902")
        A.press_keys("Return")
        row_cell(frame, "902")
        expect(read_rows() == [(1, 1001), (2, 1002), (3, 1003)], "drafts are local")
        with closing(sqlite3.connect(inst.db)) as db, db:
            db.execute("DELETE FROM edit_grid WHERE id = ?", (missing_id,))

    with step("apply_only_settles_the_successful_operation"):
        apply = button(frame, "应用更改")
        A.click(apply)
        dialog = A.wait_dialog(inst.app, "确认提交变更？")
        A.click(button(dialog, "确认提交"))
        expected = [(2, 902), (3, 1003)] if missing_id == 1 else [(3, 1003)]
        failure = A.find_one(frame, role_in=("label",), name_contains="[table_data.row_deleted]", timeout=10)
        expect(read_rows() == expected, "independent SQLite read sees exactly the successful write")
        expect(A.nm(failure).startswith(f"第 {missing_id} 行："),
               f"failure identifies row {missing_id}", A.nm(failure))
        row_cell(frame, f"!{missing_id}")
        if missing_id == 2:
            row_cell(frame, "!1")
        row_cell(frame, "902")
        A.wait_enabled(apply, 8, "the failed change remains pending")
        expect(method_count(inst, "ApplyRowChanges") == 1, "one batch with no automatic retry")

    with step("discard_restores_only_the_failed_draft"):
        ops.discard_table_drafts(inst, frame)
        row_cell(frame, "902" if missing_id == 1 else "1002")
        expect(read_rows() == expected, "discard does not undo committed data")
        expect(method_count(inst, "ApplyRowChanges") == 1, "discard never writes")


def test_undo_insert_and_delete_and_discard_inside_transaction(ui_instance):
    """A08.E8–E10. data_page.editor, status_bar.row1.ops.add, status_bar.row1.ops.delete,
    status_bar.row1.ops.discard, data_page.toolbar.commit_txn."""
    inst, frame = fixture(ui_instance)
    with step("real_begin_then_mark_delete_and_undo"):
        A.click(button(frame, "开始事务"))
        A.find_one(frame, role_in=("button",), name="取消（不开始事务）", timeout=8)
        A.click(A.query(frame, role_in=("button",), name="开始事务")[-1])
        A.find_one(frame, role_in=("button",), name="回滚事务", timeout=10)
        before = write_browse_counts(inst)
        A.mouse_click(row_cell(frame, "1001"))
        A.press_keys("F2")
        A.set_text(entry(frame), "invalid while in transaction")
        expect("sensitive" not in A.states(button(frame, "提交事务")), "Commit is blocked while editing")
        expect("sensitive" not in A.states(button(frame, "回滚事务")), "Rollback protects active input")
        A.press_keys("Escape")
        row = row_cell(frame, "1")
        # Name "1" is shared with the PK. The first matching cell is the row number.
        A.mouse_click(row)
        A.click(button(frame, "删除选中行：标记为待删除（提交前可撤销）"))
        A.mouse_click(row_cell(frame, "×1"))
        A.press_keys("Control_L", "z")
        row_cell(frame, "1")
        expect(not A.query(frame, role_in=("table cell",), name="×1"), "Undo restores the row")
    with step("undo_new_insert_and_discard_keeps_transaction"):
        A.click(button(frame, "新增行：在当前表末尾新增一行"))
        new = row_cell(frame, "+")
        A.mouse_click(new)
        A.press_keys("Control_L", "z")
        A.wait_gone(lambda: A.query(frame, role_in=("table cell",), name="+"), 8, "Undo removes new row")
        A.click(button(frame, "新增行：在当前表末尾新增一行"))
        row_cell(frame, "+")
        ops.discard_table_drafts(inst, frame)
        A.wait_gone(lambda: A.query(frame, role_in=("table cell",), name="+"), 8, "Discard removes drafts")
        expect("sensitive" in A.states(button(frame, "提交事务")), "explicit transaction remains active")
        expect(write_browse_counts(inst) == before, "Undo and Discard never write or roll back SQLite")


def test_complete_editors_keep_null_multiline_and_datetime(ui_instance):
    """A08.E4/E5. data_page.editor and data_page.grid.cell through real pointer input."""
    from test_22_data_page_grid import open_value_editor

    inst = ui_instance("edit_types")
    with closing(sqlite3.connect(inst.db)) as db, db:
        db.execute("CREATE TABLE edit_types (id INTEGER PRIMARY KEY, flag BOOLEAN, "
                   "memo TEXT, document TEXT, happened DATETIME NOT NULL)")
        db.execute("INSERT INTO edit_types VALUES (?, ?, ?, ?, ?)",
                   (81, True, "first\nsecond", '{"hello":"world"}', "2026-11-05 10:30:00"))
    frame = ops.open_table_for_qa(inst, "edit_types")
    A.click(button(frame, "专注模式"))
    before = write_browse_counts(inst)
    with step("native_boolean_and_multiline"):
        row = row_cell(frame, "81").get_parent()
        flag = A.query(row, role_in=("table cell",), name="1")[-1]
        A.mouse_click(flag)
        A.press_keys("F2")
        check = A.find_one(frame, role_in=("check box",), name="格内值")
        expect("checked" in A.states(check), "Boolean opens the compact native control")
        A.press_keys("space")
        A.press_keys("Return")
        row_cell(frame, "0")
        card, field = open_value_editor(frame, "first second", editor_title="编辑 memo", use_f2=True)
        expect(A.text_value(field) == "first\nsecond", "multiline value preserved in full editor")
        A.set_text(field, "discard\nthis")
        A.press_keys("Escape")
        row_cell(frame, "first second")
        card, field = open_value_editor(frame, '{"hello":"world"}', editor_title="编辑 document", use_f2=True)
        expect(A.text_value(field) == '{"hello":"world"}', "JSON input preserves original formatting")
        A.set_text(field, '{\n  "hello": "edited"\n}')
        A.click(button(card, "应用"))
        A.find_one(frame, role_in=("table cell",), name_contains='"edited"', timeout=8)
    with step("date_seconds_and_manual_precision_then_real_apply"):
        card, field = open_value_editor(frame, "2026-11-05 10:30:00", editor_title="编辑 happened", use_f2=True)
        null = A.find_one(card, role_in=("check box",), name_contains="设为 NULL")
        expect("sensitive" not in A.states(null), "NOT NULL date field forbids setting NULL")
        # The entry's native focus chain reaches the menu button immediately.
        A.press_keys("Tab")
        A.press_keys("space")
        seconds = A.find_one(card, role_in=("spin button",), name="秒", timeout=8)
        expect(A.Atspi.Value.set_current_value(seconds, 56.0), "native seconds adjustment accepts 56")
        panel = seconds.get_parent()
        while panel and not A.query(panel, role_in=("button",), name="现在", max_depth=2):
            panel = panel.get_parent()
        expect(panel is not None, "locate the nested date picker actions")
        A.click(button(panel, "应用"))
        A.wait_until(lambda: A.text_value(field).endswith(":56"), 8, "picker writes seconds")
        A.set_text(field, "2026-11-05 10:30:56.123456789")
        A.click(button(card, "应用"))
        row_cell(frame, "2026-11-05 10:30:56.123456789")
        expect(write_browse_counts(inst) == before, "all editor changes are still local")
        A.click(button(frame, "应用更改"))

        def read_back():
            with closing(sqlite3.connect(inst.db)) as db:
                return db.execute("SELECT flag, memo, document, happened FROM edit_types").fetchone()

        def boolean_write_visible():
            row = read_back()
            return row if row[0] == 0 else None

        saved = A.wait_until(boolean_write_visible, 10, "real SQLite Apply")
        expect(saved[1:3] == ("first\nsecond", '{\n  "hello": "edited"\n}'), "raw multiline and JSON stored")
        expect(str(saved[3]).endswith(".123456789"), "subsecond precision stored", saved[3])


def test_losing_workspace_session_preserves_unconfirmed_input(ui_instance):
    """A08.E7. data_page.editor, data_page.toolbar.status_cluster, shell.backend_failure."""
    from pathlib import Path
    import signal
    from test_10_layout import _backend_pidfd

    inst, frame = fixture(ui_instance)
    with step("real_session_loss_keeps_input_and_blocks_writes"):
        A.mouse_click(row_cell(frame, "1001"))
        A.press_keys("F2")
        A.set_text(entry(frame), "keep this while disconnected")
        meta = json.loads(Path(inst.env["SQARVO_ENDPOINT_FILE"]).read_text())
        with _backend_pidfd(meta["pid"], inst.proc.pid) as backend:
            signal.pidfd_send_signal(backend, signal.SIGTERM)
        toolbar_status = A.find_one(frame, role_in=("grouping",), name="操作状态", timeout=25)
        recovery = A.find_one(toolbar_status, role_in=("button",), name="重启 Sqarvo", timeout=25)
        assert "当前输入仍保留在此标签" in A.description(recovery)
        assert not A.query(frame, role_in=("grouping",), name_contains="当前输入仍保留在此标签")
        expect(A.text_value(entry(frame)) == "keep this while disconnected", "same unconfirmed input after loss")
        A.press_keys("Return")
        expect(A.text_value(entry(frame)) == "keep this while disconnected", "session loss blocks staging")
        expect(db_values(inst) == [(1001,), (1002,)], "the database received no write")
