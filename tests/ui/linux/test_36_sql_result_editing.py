"""S23: local grid edits coexist with cursor reads on isolated SQLite."""

from contextlib import closing
import json
import sqlite3

import pytest

import adapter as A
import ops
from ops import expect, step
from test_22_data_page_grid import edit_value, header, open_value_editor, row_cell
from test_23_data_page_selection import cell_selected, selected_count
from test_25_data_page_clipboard import clipboard_raw, clipboard_text, preview
from test_28_sql_workspace_layout import (
    _open, _paused_backend, _rpc, _snapshot, _vertical_bar, _wait_first_batch,
)

from test_49_saved_queries import _name

pytestmark = pytest.mark.sql


def open_result(ui_instance, label, *, limit=None, extra_env=None):
    env = dict(extra_env or {})
    if limit:
        env["SQARVO_RESULT_ROW_LIMIT"] = str(limit)
    inst = ui_instance(label)
    with closing(sqlite3.connect(inst.db)) as db:
        db.execute("CREATE TABLE s23_users (id INTEGER PRIMARY KEY, name TEXT, marker TEXT)")
        db.executemany("INSERT INTO s23_users VALUES (?, ?, ?)",
                       ((n, f"name-{n}", f"marker-{n}") for n in range(1, 2501)))
        db.commit()
    with pytest.MonkeyPatch.context() as patch:
        for key, value in env.items():
            patch.setenv(key, value)
        frame, page = _open(inst)
    return inst, frame, page


def _grid(page):
    return A.find_one(page, role_in=("tree table",), name="查询结果", timeout=8)


def _button(root, name):
    if name == "应用更改" and A.role(root) == "frame":
        name = "应用：提交所有脏行的变更"
    return A.find_one(root, role_in=("button", "toggle button"), name_contains=name, timeout=8)


def _writes(inst):
    return sum(method in {"ApplyRowChanges", "SubmitTableChanges", "InsertRows", "CommitTransaction", "RollbackTransaction"}
               for method in _rpc(inst))


@pytest.mark.parametrize("destination", ["SQL editor", "消息", "摘要"])
def test_inline_edit_stages_on_blur(ui_instance, destination):
    """data_page.query_edit: clicking outside the grid stages input and lights the status dot."""
    inst = ui_instance("s23_inline_blur")
    with closing(sqlite3.connect(inst.db)) as db:
        db.execute("CREATE TABLE items (id INTEGER PRIMARY KEY, qty INTEGER)")
        db.execute("INSERT INTO items VALUES (1, 10)")
        db.commit()
    frame, page = _open(inst)
    sql_editor = ops.editor(page)
    ops.write_sql(page, "SELECT id, qty FROM items")
    offset = len(inst.log_text())
    ops.execute_sql(page)
    grid = _grid(page)
    ops.wait_query_editable(inst, offset, timeout=8)
    before = _writes(inst)
    with step("stage_inline_value_when_clicking_outside_the_grid"):
        A.mouse_click(row_cell(grid, "10"))
        A.press_keys("F2")
        field = A.find_one(grid, role_in=("entry", "text"), name="格内值")
        A.set_text(field, "42")
        expect(_snapshot(inst)["dirty_rows"] == "0", "格内编辑尚未暂存")
        if destination == "SQL editor":
            A.mouse_click(sql_editor)
        else:
            A.mouse_click(ops.results_tab(page, destination), vertical_fraction=0.8)
            A.wait_until(lambda: ops.active_results_tab(page) == destination, 8, "结果页签已切换")
        A.find_one(page, role_in=("button",), name_contains="脏行 1 · 待提交 1 条", timeout=8)
        A.wait_enabled(_button(frame, "应用更改"), 8, "修改可应用")
        if destination != "SQL editor":
            ops.switch_results_tab(page, "结果")
        row_cell(grid, "42")
        with closing(sqlite3.connect(inst.db)) as db:
            expect(_writes(inst) == before and db.execute("SELECT qty FROM items").fetchone() == (10,),
                   "失焦仅暂存，无数据库写入")


def test_unverified_result_edit_reports_reason_in_existing_result_status(ui_instance):
    """data_page.query_edit, tabs.query.results.grid, tabs.query.state."""
    inst, frame, page = open_result(ui_instance, "s30_readonly_result_feedback")
    ops.write_sql(page, "SELECT upper(name) AS label FROM s23_users WHERE id = 1")
    ops.execute_sql(page)
    grid = _grid(page)
    cell = row_cell(grid, "NAME-1")
    before = _writes(inst)
    with step("read_only_edit_stays_in_the_result_area"):
        assert "sensitive" not in A.states(_button(frame, "应用更改"))
        A.mouse_click(cell)
        A.press_keys("F2")
        A.find_one(page, role_in=("label",), name_contains="结果仅供查看", timeout=8)
        assert not A.query(page, role_in=("grouping",), name_contains="结果仅供查看")
        assert not A.query(grid, role_in=("text",), name="编辑值")
        assert _writes(inst) == before and _read_name(inst) == ("name-1",)


@pytest.mark.parametrize("limit", [None, 550])
def test_loaded_draft_survives_another_batch(ui_instance, limit):
    """data_page.query_edit, tabs.query.results.grid, status_bar.row1.ops.undo."""
    inst, frame, page = open_result(ui_instance, "s23_incremental", limit=limit)
    ops.write_sql(page, "SELECT id, name, marker FROM s23_users ORDER BY id")
    offset = len(inst.log_text())
    ops.execute_sql(page)
    _wait_first_batch(inst, offset, more=True)
    grid = _grid(page)
    ops.wait_query_editable(inst, offset, timeout=8)
    writes = _writes(inst)

    with step("edit_before_any_fetch_and_preserve_cell_identity"):
        edit_value(frame, "name-1", "draft-1", editor_title="编辑 name", grid=grid)
        cell = row_cell(grid, "draft-1")
        A.mouse_click(cell)
        selected_count(frame, 1)
        expect("FetchBatch" not in _rpc(inst), "首批即可形成本地草稿")
        expect(_writes(inst) == writes, "本地编辑不发送写入 RPC")

    with step("append_keeps_the_same_local_draft_and_undo"):
        bar = _vertical_bar(grid.get_parent())
        A.Atspi.Value.set_current_value(bar, A.Atspi.Value.get_maximum_value(bar))
        total = str(limit or 1000)
        A.wait_until(lambda: _snapshot(inst)["rows"] == total, 12, f"已加载 {total} 行")
        A.Atspi.Value.set_current_value(bar, 0)
        A.wait_until(lambda: cell_selected(row_cell(grid, "draft-1")), 8, "追加保留原草稿与选择")
        A.click(_button(frame, "撤销最近一次更改"))
        row_cell(grid, "name-1")
        edit_value(frame, "name-1", "again-1", editor_title="编辑 name", grid=grid)
        row_cell(grid, "again-1")
        expect(_writes(inst) == writes, "续批、Undo 和再次编辑均不写库")
        with closing(sqlite3.connect(inst.db)) as db:
            expect(db.execute("SELECT name FROM s23_users WHERE id=1").fetchone() == ("name-1",),
                   "独立连接仍见原始值")


def test_query_selection_clipboard_and_detail(ui_instance):
    """tabs.query.results.grid, data_page.paste_preview, data_page.detail, status_bar.row1.selected."""
    inst, frame, page = open_result(ui_instance, "s23_clipboard")
    ops.write_sql(page, "SELECT id, name, marker FROM s23_users WHERE id <= 5 ORDER BY id")
    offset = len(inst.log_text())
    ops.execute_sql(page)
    grid = _grid(page)
    ops.wait_query_editable(inst, offset, timeout=8)
    before = _writes(inst)
    with step("rectangle_copy_then_focus_detail"):
        A.mouse_click(row_cell(grid, "name-1"))
        A.mouse_click(row_cell(grid, "marker-2"), modifiers=("Shift_L",))
        selected_count(frame, 4)
        A.press_keys("Control_L", "c")
        expect(clipboard_raw() == "name-1\tmarker-1\nname-2\tmarker-2", "按可见字段顺序复制矩形")
        A.click(_button(frame, "只看选中行"))
        details = A.find_one(page, role_in=("tree table",), name="字段 / 值视图", timeout=8)
        row_cell(details, "marker-2")
        A.click(_button(frame, "显示所有行"))

    with step("paste_two_cells_is_one_undo"):
        A.mouse_click(row_cell(grid, "name-1"))
        with clipboard_text('s23-name\t""'):
            A.press_keys("Control_L", "v")
            A.click(_button(preview(frame), "暂存"))
        row_cell(grid, "s23-name")
        row_cell(grid, '""')
        A.click(_button(frame, "撤销最近一次更改"))
        row_cell(grid, "name-1")
        row_cell(grid, "marker-1")
        expect(_writes(inst) == before, "选择、详情、粘贴和 Undo 都保持本地")

    with step("all_columns_hidden_keeps_row_selection_and_complete_copy"):
        A.mouse_click(header(grid, "marker · TEXT"), button=3)
        A.click(_button(frame, "全部隐藏"))
        A.press_keys("Escape")
        A.wait_gone(lambda: A.query(grid, role_in=("table cell",), name="marker-1"),
                    8, "隐藏的数据列不再出现")
        A.mouse_click(row_cell(grid, "1"))
        selected_count(frame, 1, rows=True)
        A.press_keys("Control_L", "c")
        expect(clipboard_raw() == "1\tname-1\tmarker-1", "行复制包含已经隐藏的字段")
        A.press_keys("Control_L", "a")
        selected_count(frame, 5, rows=True)
        expect(_writes(inst) == before, "当前加载范围内的选取与复制不写库")


def _staged_stream(ui_instance, label, env=None):
    inst, frame, page = open_result(ui_instance, label, extra_env=env)
    ops.write_sql(page, "SELECT id, name, marker FROM s23_users ORDER BY id")
    offset = len(inst.log_text())
    ops.execute_sql(page)
    _wait_first_batch(inst, offset, more=True)
    ops.wait_query_editable(inst, offset, timeout=8)
    grid = _grid(page)
    edit_value(frame, "name-1", "s23-applied", editor_title="编辑 name", grid=grid)
    row_cell(grid, "s23-applied")
    return inst, frame, page, grid


def _confirm_apply(inst, frame, *, accept):
    apply = _button(frame, "应用：提交所有脏行的变更")
    A.wait_enabled(apply, 8, "已加载的可靠记录可以应用")
    A.click(apply)
    dialog = A.wait_dialog(inst.app, "应用更改")
    A.find_one(dialog, role_in=("label",), name_contains="继续将停止本轮查询的剩余读取")
    A.click(_button(dialog, "应用更改" if accept else "取消"))
    A.wait_gone(lambda: A.find_dialog(inst.app, "应用更改"), 8, "结束确认")


def _read_name(inst, id=1):
    with closing(sqlite3.connect(inst.db)) as db:
        return db.execute("SELECT name FROM s23_users WHERE id=?", (id,)).fetchone()


def test_apply_with_fetch_in_flight_after_rejected_stop(ui_instance):
    """data_page.query_edit, tabs.query.results.more, status_bar.row1.ops.apply,
    shell.window, tabs.query.saved_queries.
    """
    inst, frame, page, grid = _staged_stream(ui_instance, "s23_apply_fetch")
    save = _button(page, "保存查询")
    save_as = _button(page, "查询另存为")
    writes = _writes(inst)
    before = len(_rpc(inst))
    with step("decline_stopping_keeps_cursor_draft_and_database"):
        _confirm_apply(inst, frame, accept=False)
        row_cell(grid, "s23-applied")
        expect(_writes(inst) == writes and _read_name(inst) == ("name-1",),
               "拒绝停止后保留草稿，零写入")
        expect("Close" not in _rpc(inst)[before:], "拒绝关闭保留剩余读取")
    with step("confirm_while_fetch_pending_and_check_independent_database"):
        bar = _vertical_bar(grid.get_parent())
        with _paused_backend(inst):
            A.Atspi.Value.set_current_value(bar, A.Atspi.Value.get_maximum_value(bar))
            A.wait_until(lambda: "FetchBatch" in _rpc(inst)[before:], 8, "FetchBatch 在途")
            _confirm_apply(inst, frame, accept=True)
            expect(_writes(inst) == writes, "在途请求尚无释放回执，不能写入")
            expect(all("sensitive" not in A.states(button) for button in (save, save_as)),
                   "库上下文尚未确认时保持两个保存按钮禁用")
            offset = len(inst.log_text())
            active_sql = ops.sql_summary(frame)
            expect(bool(active_sql), "本标签保留实际派发的 SQL")
            A.press_keys("Control_L", "Shift_L", "w")
            notice = A.wait_dialog(inst.app, "正在确认游标释放或写入结果", timeout=8)
            expect(inst.proc.poll() is None and _writes(inst) == writes,
                   "查询提交保护在释放回执前阻止关窗及写入")
            A.click(A.find_one(notice, role_in=("button",), name="知道了"))
            expect(ops.sql_summary(frame) == active_sql, "关窗等待提示不覆盖派发快照")
        A.wait_until(lambda: _read_name(inst) == ("s23-applied",), 15, "独立 SQLite 回读已落库修改")
        after = _rpc(inst)[before:]
        expect(after.count("FetchBatch") == 1 and "Close" in after, "停止后无后续 FetchBatch", after)
        expected_write = next(method for method in after if method in ("SubmitTableChanges", "ApplyRowChanges"))
        expect(after.index("Close") < after.index(expected_write), "关闭回执后才发 DML", after)
        expect(_writes(inst) == writes + 1, "单次真实写入")
        A.press_keys("Control_L", "Shift_L", "w")
        guard = A.wait_dialog(inst.app, "有未提交的更改", timeout=12)
        A.click(A.find_one(guard, role_in=("button",), name="取消"))
        A.wait_gone(lambda: A.find_dialog(inst.app, "有未提交的更改"), 8, "回执落定后恢复常规关窗保护")
    with step("confirm_catalog_and_save_after_write_ack"):
        A.wait_until(lambda: ops.catalog_updates(inst, offset), 10, "行变更落定后重新确认数据库")
        A.wait_enabled(save, 8, "落定后恢复保存")
        A.wait_enabled(save_as, 8, "落定后恢复另存为")
        A.click(save)
        _name(inst, "Saved after applying rows")
        A.find_one(page, role_in=("label",), name="查询已保存", timeout=15)
        config = inst.home / "config/sqarvo"
        profile = json.loads((config / "connections.json").read_text())["profiles"][0]
        saved = json.loads((config / "Sqarvo/saved-queries.json").read_text())[0]
        expect(saved["scope"]["profile"] == profile["profile_id"]
               and saved["scope"]["name"] == "main"
               and saved["scope"]["sqlite_file"] == str(inst.db),
               "保存的 SQL 属于实际执行的 SQLite 档案与 main 数据库", saved["scope"])
        expect(saved["sql"] == "SELECT id, name, marker FROM s23_users ORDER BY id",
               "保存的是原编辑器 SQL")



@pytest.mark.parametrize("fault", ["fail", "lost"])
def test_apply_unconfirmed_close_keeps_draft(ui_instance, fault):
    """data_page.query_edit, tabs.query.state, status_bar.row1.ops.apply."""
    inst, frame, page, grid = _staged_stream(ui_instance, f"s23_close_{fault}",
                                           {"SQARVO_QA_QUERY_CLOSE": fault})
    writes = _writes(inst)
    before = len(_rpc(inst))
    with step("close_without_ack_preserves_draft_and_blocks_write"):
        _confirm_apply(inst, frame, accept=True)
        A.find_one(page, role_in=("label",), name_contains="无法确认游标释放或原执行会话", timeout=15)
        row_cell(grid, "s23-applied")
        expect("Close" in _rpc(inst)[before:] and _writes(inst) == writes,
               "尝试 Close，确认缺失时零写入", _rpc(inst)[before:])
        expect(_read_name(inst) == ("name-1",), "独立连接确认原始值")


def test_draft_add_and_mark_delete_can_each_be_undone(ui_instance):
    """data_page.query_edit, data_page.grid.row_number, status_bar.row1.ops.undo."""
    inst, frame, page = open_result(ui_instance, "s23_insert_delete")
    ops.write_sql(page, "SELECT * FROM s23_users WHERE id <= 5 ORDER BY id")
    offset = len(inst.log_text())
    ops.execute_sql(page)
    grid = _grid(page)
    ops.wait_query_editable(inst, offset, timeout=8)
    before = _writes(inst)
    undo = _button(frame, "撤销最近一次更改")
    with step("undo_insert_draft_without_writing"):
        A.click(_button(frame, "新增行"))
        row_cell(grid, "+")
        A.click(undo)
        A.wait_gone(lambda: A.query(grid, role_in=("table cell",), name="+"), 8, "撤销新增草稿")
    with step("undo_delete_marker_without_writing"):
        row = row_cell(grid, "name-2").get_parent()
        number = A.query(row, role_in=("table cell",), name="2")[0]
        A.mouse_click(number)
        A.click(_button(frame, "删除选中行"))
        row_cell(grid, "×2")
        A.click(undo)
        A.wait_gone(lambda: A.query(grid, role_in=("table cell",), name="×2"), 8, "撤销待删除")
        expect(_writes(inst) == before and _read_name(inst, 2) == ("name-2",),
               "未提交的新增和删除没有写入")


def test_byte_budget_keeps_complete_rows_editable(ui_instance):
    """data_page.query_edit, tabs.query.results.grid, tabs.query.state."""
    inst, frame, page = open_result(ui_instance, "s23_byte_limit",
                                   extra_env={"SQARVO_RESULT_BYTES_LIMIT": "80000"})
    ops.write_sql(page, "SELECT id, name, marker FROM s23_users ORDER BY id")
    offset = len(inst.log_text())
    ops.execute_sql(page)
    grid = _grid(page)
    ops.wait_query_editable(inst, offset, timeout=8)
    A.wait_until(lambda: 0 < int(_snapshot(inst)["rows"]) < 500,
                 8, "字节预算只接纳首批前缀")
    writes = _writes(inst)
    edit_value(frame, "name-1", "byte-limited-draft", editor_title="编辑 name", grid=grid)
    row_cell(grid, "byte-limited-draft")
    expect(_writes(inst) == writes and _read_name(inst) == ("name-1",),
           "保留完整行可以暂存，暂存零写入")


@pytest.mark.parametrize("dismiss", ["button", "escape"])
def test_cancel_full_editor_releases_grid_and_preserves_row_identity(ui_instance, dismiss):
    """tabs.query.results.grid, data_page.query_edit. Reopen after cancelling on row 4."""
    inst = ui_instance("s23_editor_cancel")
    with closing(sqlite3.connect(inst.db)) as db:
        db.execute("CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT NOT NULL, "
                   "quantity INTEGER NOT NULL DEFAULT 1, note TEXT)")
        db.executemany("INSERT INTO items VALUES (?,?,?,?)",
                       ((n, f"项目 {n}", n % 17, None if n % 3 == 0 else f"备注 {n}")
                        for n in range(1, 2501)))
        db.commit()
    frame, page = _open(inst, size=(1440, 900))
    ops.write_sql(page, "SELECT id, name, quantity, note FROM items ORDER BY id")
    offset = len(inst.log_text())
    ops.execute_sql(page)
    _wait_first_batch(inst, offset, more=True)
    grid = _grid(page)
    ops.wait_query_editable(inst, offset, timeout=8)
    before = _writes(inst)

    def ordered_row(n):
        row = row_cell(grid, f"项目 {n}").get_parent()
        labels = [A.nm(cell) for cell in A.query(row, role_in=("table cell",))]
        expect(labels[:3] == [str(n), str(n), f"项目 {n}"], "行号、主键与名称对应", labels)

    def cancel(card, column):
        if dismiss == "button":
            A.mouse_click(_button(card, "取消"))
        else:
            A.press_keys("Escape")
        A.wait_gone(lambda: any("showing" in A.states(title) for title in
                               A.query(frame, role_in=("label",), name=f"编辑 {column}")),
                    5, "编辑弹层已关闭")

    with step("cancel_on_row_four_and_edit_other_field_then_original_field"):
        card, field = open_value_editor(frame, "备注 4", editor_title="编辑 note", grid=grid)
        A.set_text(field, "discarded input")
        cancel(card, "note")
        for n in (2, 4, 5):
            ordered_row(n)
        card, field = open_value_editor(frame, "项目 4", editor_title="编辑 name", grid=grid)
        expect(A.text_value(field) == "项目 4", "重新编辑同一行的 name")
        cancel(card, "name")
        card, field = open_value_editor(frame, "备注 4", editor_title="编辑 note", grid=grid)
        expect(A.text_value(field) == "备注 4", "重新编辑 note 时仍是原值")
        cancel(card, "note")
        ordered_row(4)
        expect(_snapshot(inst)["dirty_rows"] == "0" and _writes(inst) == before,
               "取消输入无草稿与写入")

    with step("recycling_rows_keeps_numbers_bound_to_the_same_records"):
        bar = _vertical_bar(grid.get_parent())
        A.Atspi.Value.set_current_value(bar, A.Atspi.Value.get_maximum_value(bar) / 2)
        A.wait_gone(lambda: any("showing" in A.states(cell) for cell in
                               A.query(grid, role_in=("table cell",), name="项目 4")),
                    8, "第 4 行移出视口")
        A.Atspi.Value.set_current_value(bar, 0)
        ordered_row(4)
        ordered_row(5)
