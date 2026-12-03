"""Table design sessions use the shared workspace lease and release paths."""
import json
from pathlib import Path
import signal
import sqlite3

import adapter as A
import ops
from test_10_layout import _backend_pidfd
from test_15_refresh_regressions import _objects_grid, _objects_page, _start, _wait_list_loaded
from test_40_table_design import button, design_from_objects, designer, field_names


def test_design_counts_towards_eight_sessions_and_pure_draft_does_not(ui_instance):
    """table_design.workspace, tabs.limit, objects_page.toolbar, tabs.strip.tab.close."""
    inst = _start(ui_instance, "s27_slots")
    frame = inst.frame()
    _wait_list_loaded(inst)
    for _ in range(7):
        page = ops.open_sql_page(frame)
        A.wait_enabled(A.find_one(page, role_in=("button",), name="执行全文"), 10)
    A.window_action(frame, "win.tab-1")
    page = design_from_objects(frame, "widgets")
    A.wait_until(lambda: field_names(page), 10, "第八个会话读取结构")
    with ops.step("structure_lease_shares_real_limit"):
        A.press_keys("Control_L", "t")
        limit = A.wait_dialog(inst.app, "无法新建标签")
        assert "8" in A.text_value(limit) or any("8" in A.nm(node) for node in A.query(limit))
        A.click(button(limit, "知道了"))
        A.window_action(frame, "win.tab-1")
        count = inst.log_text().count("[db-rpc] Connect")
        A.click(button(_objects_page(frame), "新建表"))
        draft = designer(frame)
        A.wait_enabled(button(draft, "添加字段"), 10)
        assert inst.log_text().count("[db-rpc] Connect") == count
    with ops.step("release_design_allows_another_workspace"):
        A.window_action(frame, "win.close-tab")
        tab = A.find_one(frame, role_in=("page tab",), name_contains="widgets · 设计")
        A.mouse_click(tab)
        released = inst.log_text().count("的会话已释放")
        A.window_action(frame, "win.close-tab")
        A.wait_until(lambda: inst.log_text().count("的会话已释放") > released,
                     15, "工作区实际收到结构会话释放回执")
        page = ops.open_sql_page(frame)
        A.wait_enabled(A.find_one(page, role_in=("button",), name="执行全文"), 10)


def test_close_opening_design_ignores_late_session(ui_instance):
    """table_design.workspace, object_tree.ctx_menu.commands, tabs.strip.tab.close."""
    inst = _start(ui_instance, "s27_late")
    frame = inst.frame()
    _wait_list_loaded(inst)
    endpoint = json.loads(Path(inst.env["SQARVO_ENDPOINT_FILE"]).read_text())
    # Pause only this runner's companion, then resume it to deliver the real Connect reply.
    with _backend_pidfd(endpoint["pid"], inst.proc.pid) as backend:
        signal.pidfd_send_signal(backend, signal.SIGSTOP)
        try:
            designs = inst.log_text().count("[db-rpc] Connect")
            reads = inst.log_text().count("[db-rpc] ReadSnapshot")
            design_from_objects(frame, "widgets")
            A.wait_until(lambda: inst.log_text().count("[db-rpc] Connect") > designs,
                         5, "实际结构 Connect 已发送")
            A.window_action(frame, "win.close-tab")
        finally:
            signal.pidfd_send_signal(backend, signal.SIGCONT)
    A.wait_until(lambda: "释放迟到的会话" in inst.log_text(), 15, "真实迟到的结构会话已转入释放")
    assert inst.log_text().count("[db-rpc] ReadSnapshot") == reads
    A.wait_gone(lambda: A.query(frame, role_in=("page tab",), name_contains="widgets · 设计"),
                10, "旧设计标签未因迟到响应复活")
    assert _objects_grid(frame) is not None


def test_browse_reconnect_keeps_old_design_draft_frozen(ui_instance):
    """table_design.workspace, object_tree.ctx_menu.disconnect, object_tree.ctx_menu.edit_connection.confirm, tabs.close_dialog."""
    from test_15_refresh_regressions import _browse_tables
    from test_40_table_design import object_menu

    inst = _start(ui_instance, "s27_rebind")
    frame = inst.frame()
    _wait_list_loaded(inst)
    page = design_from_objects(frame, "widgets")
    add = button(page, "添加字段")
    A.wait_enabled(add, 10)
    A.click(add)
    edited = A.wait_until(lambda: names if len(names := field_names(page)) == 4 else None,
                          10, "原设计新增本地字段")

    with ops.step("disconnect_and_preserve_frozen_design"):
        def connection(connected):
            row = ops.find_row(frame, "uitest.db", connected, timeout=10)
            return A.find_one(row, role_in=("label",), name="uitest.db")

        menu = object_menu(frame, lambda: connection("已连接"), "ctx.edit-connection")
        A.window_action(menu, "ctx.edit-connection")
        edit_dialog = A.wait_dialog(inst.app, "编辑连接？")
        A.find_one(edit_dialog, name_contains="本地结构草稿", timeout=10)
        A.click(button(edit_dialog, "取消"))
        A.wait_gone(lambda: A.find_dialog(inst.app, "编辑连接？"), 10, "取消档案编辑")
        assert field_names(designer(frame)) == edited

        menu = object_menu(frame, lambda: connection("已连接"), "ctx.disconnect")
        A.window_action(menu, "ctx.disconnect")
        dialog = A.wait_dialog(inst.app, "断开连接？")
        A.click(button(dialog, "断开连接"))
        old = designer(frame)
        A.wait_until(lambda: "sensitive" not in A.states(button(old, "添加字段")),
                     15, "旧草稿冻结")
        assert field_names(old) == edited
        A.mouse_click(connection("未连接"), count=2)
        ops.wait_connected(frame, "uitest.db", timeout=20)
        if ops.find_row(frame, exact_name="Tables") is None:
            ops.expand_tree_row(ops.find_row(frame, "main", "库", timeout=10))
        _browse_tables(frame)
        _wait_list_loaded(inst)
        current = design_from_objects(frame, "widgets")
        A.wait_until(lambda: field_names(current) == ["id", "name", "qty"], 15,
                     "新会话建立的独立设计回到实际数据库结构")
        assert len(A.query(frame, role_in=("page tab",), name_contains="widgets · 设计")) == 2
        old_tab = next(tab for tab in A.query(frame, role_in=("page tab",),
                                             name_contains="widgets · 设计")
                       if "selected" not in A.states(tab))
        A.mouse_click(old_tab)
        assert field_names(designer(frame)) == edited


def test_window_close_guard_lists_local_design_draft(ui_instance):
    """shell.window, table_design.workspace, tabs.close_dialog."""
    inst = _start(ui_instance, "s27_window")
    frame = inst.frame()
    _wait_list_loaded(inst)
    A.click(button(_objects_page(frame), "新建表"))
    page = designer(frame)
    add = button(page, "添加字段")
    A.wait_enabled(add, 10)
    A.click(add)
    A.wait_until(lambda: len(field_names(page)) == 1, 10, "草稿编辑已进入本地模型")
    A.press_keys("Control_L", "Shift_L", "w")
    dialog = A.wait_dialog(inst.app, "有未提交的更改")
    A.find_one(dialog, name_contains="本地结构草稿", timeout=10)
    A.click(button(dialog, "取消"))
    A.wait_gone(lambda: A.find_dialog(inst.app, "有未提交的更改"), 10, "取消关闭窗口")
    assert len(field_names(designer(frame))) == 1



def test_strict_sqlite_table_degrades_to_read_only(ui_instance):
    """table_design.workspace, table_design.fields.grid, table_design.fields.properties."""
    inst = ui_instance("s27_strict")
    with sqlite3.connect(inst.db) as db:
        db.execute("CREATE TABLE strict_sample (id INTEGER PRIMARY KEY, native ANY) STRICT")
    inst.start(autoconnect=True, extra_args=("--qa-tree-expand", "main",
               "--qa-tree-select-group", "tables", "--window-size", "1440x850"))
    frame = inst.frame()
    _wait_list_loaded(inst)
    page = design_from_objects(frame, "strict_sample")
    A.wait_until(lambda: field_names(page) == ["id", "native"], 10, "STRICT 表保留原结构")
    A.find_one(page, name="当前结构只读", timeout=10)
    assert "sensitive" not in A.states(button(page, "添加字段"))
    assert "sensitive" not in A.states(button(page, "移除字段"))
    A.find_one(page, role_in=("table cell",), name="ANY")
