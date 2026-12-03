"""Real MariaDB field designer through the isolated UI runner."""
import json
from pathlib import Path
import select
import subprocess

import adapter as A
import ops
from test_15_refresh_regressions import _objects_page, _wait_list_loaded
from test_40_table_design import button, design_from_objects, designer, field_names, grid, undo_design


def test_mariadb_schema_snapshot_and_local_draft(ui_instance, monkeypatch, request):
    """table_design.workspace, table_design.fields.grid, table_design.fields.properties, objects_page.toolbar."""
    path = Path(request.config.getoption("--s27-mariadb-fixture"))
    fixture = json.loads(path.read_text())
    port = fixture["port"]

    command = [fixture["client"], "--no-defaults", f"--socket={fixture['socket']}",
               "--batch", "--skip-column-names"]

    def readback(statement):
        return subprocess.check_output([*command, "-e", statement], text=True, timeout=10)

    assert readback("SELECT @@bind_address, @@port").strip() == f"127.0.0.1\t{port}"
    before = readback("SHOW CREATE TABLE s27_design.field_samples")
    tables_before = readback("SHOW TABLES IN s27_design")
    monkeypatch.setenv("SQARVO_S27_FIXTURE_PASSWORD", "s27_fixture_only")
    monkeypatch.setenv("SQARVO_QA_DESIGN_SPLIT", "1")
    inst = ui_instance("s27_mariadb")
    profile = inst.home / "s27-profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": port,
        "username": "s27_designer", "database": "s27_design", "tls_mode": "disabled",
    }))
    inst.start(extra_args=("--qa-profile", str(profile),
                           "--qa-password-env", "SQARVO_S27_FIXTURE_PASSWORD",
                           "--qa-tree-expand", "s27_design", "--qa-tree-select-group", "tables",
                           "--lang", "zh", "--window-size", "1440x850"))
    frame = inst.frame()
    ops.wait_connected(frame, f"127.0.0.1:{port}", timeout=40)
    _wait_list_loaded(inst)
    with ops.step("open_real_snapshot_and_show_mariadb_fields"):
        page = design_from_objects(frame, "field_samples")
        A.wait_until(lambda: field_names(page)[:4] == ["id", "label", "amount", "flag"],
                     15, "MariaDB 快照返回前四个实际字段")
        pane = grid(page).get_parent()
        def visible_scrollbar():
            return next((bar for bar in A.query(pane, role_in=("scroll bar",))
                         if {"vertical", "showing"} <= A.states(bar)), None)

        if not visible_scrollbar():
            # The new default list pane can show the whole small fixture.
            # Create a real scroll range with the native divider before testing it.
            from test_43_design_chrome import _handle, _settled, _split
            state = _split(inst, "字段", _settled)
            with A.mouse_drag(start_surface=_handle(state)) as move:
                move(offset=(0, -state["position"] // 2))
        scrollbar = A.wait_until(visible_scrollbar, 8, "字段网格滚动条")
        assert A.Atspi.Value.set_current_value(scrollbar, A.Atspi.Value.get_maximum_value(scrollbar))
        A.wait_until(lambda: field_names(page)[-2:] == ["created_at", "computed"],
                     10, "末尾可滚动到表达式默认和生成列")
        assert A.Atspi.Value.set_current_value(scrollbar, A.Atspi.Value.get_minimum_value(scrollbar))
        A.wait_until(lambda: field_names(page)[:2] == ["id", "label"], 10, "回到前两列")
        cells = A.query(page, role_in=("label",), name="label")
        A.mouse_click(next(cell for cell in cells if "showing" in A.states(cell)))
        detail = A.find_one(page, role_in=("grouping",), name="字段属性", timeout=10)
        A.find_one(detail, name="字符集", timeout=10)
        comment = A.find_one(detail, role_in=("entry", "text"), name="备注", timeout=10)
        assert A.text_value(comment) == "Synthetic label"
        A.mouse_click(comment)
        A.set_text(comment, "Local comment")
        A.press_keys("Return")
        A.find_one(page, name="未保存草稿", timeout=10)
        undo_design(page)
        A.wait_until(lambda: any(
            A.text_value(entry) == "Synthetic label"
            for entry in A.query(detail, role_in=("entry", "text"), name="备注")
        ), 10, "撤销 MariaDB 字段备注")
    with ops.step("new_mariadb_draft_has_no_ddl_or_hidden_connection"):
        A.window_action(frame, "win.tab-1")
        count = inst.log_text().count("[db-rpc] Connect")
        A.click(button(_objects_page(frame), "新建表"))
        fresh = designer(frame)
        add = button(fresh, "添加字段")
        A.wait_enabled(add, 10)
        A.click(add)
        A.wait_until(lambda: len(field_names(fresh)) == 1, 10, "新增字段只写本地草稿")
        log = inst.log_text()
        assert log.count("[db-rpc] Connect") == count
        assert "PreviewPlan" not in log and "ApplyPlan" not in log and "ExecuteQuery" not in log
        assert readback("SHOW CREATE TABLE s27_design.field_samples") == before
        assert readback("SHOW TABLES IN s27_design") == tables_before


    with ops.step("close_waiting_snapshot_and_release_actual_structure_session"):
        A.window_action(frame, "win.tab-1")
        late_before = readback("SHOW CREATE TABLE s27_design.late_sample")
        reads = inst.log_text().count("[db-rpc] ReadSnapshot")
        released = inst.log_text().count("的会话已释放")
        with subprocess.Popen([*command, "--unbuffered"], stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, text=True) as lock:
            try:
                lock.stdin.write("LOCK TABLES s27_design.late_sample WRITE; SELECT 'locked';\n")
                lock.stdin.flush()
                assert select.select([lock.stdout], [], [], 6)[0]
                assert lock.stdout.readline().strip() == "locked"
                waiting = design_from_objects(frame, "late_sample")
                A.wait_until(lambda: inst.log_text().count("[db-rpc] ReadSnapshot") > reads,
                             5, "独立结构会话已经发起快照读取")
                assert A.query(waiting, role_in=("label",), name="正在读取表结构…")
                A.window_action(frame, "win.close-tab")
            finally:
                lock.stdin.close()
                if lock.poll() is None:
                    try:
                        lock.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        lock.terminate()
                        lock.wait(timeout=5)
        A.wait_until(lambda: inst.log_text().count("的会话已释放") > released,
                     15, "取消读取后仍等待真实会话释放")
        A.wait_gone(lambda: A.query(frame, role_in=("page tab",), name_contains="late_sample · 设计"),
                    10, "迟到的快照没有重建旧标签")
        assert readback("SHOW CREATE TABLE s27_design.late_sample") == late_before
