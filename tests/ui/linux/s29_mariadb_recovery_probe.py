"""Real MariaDB partial settlement, readback loss, and independent saves after restart."""

import json
from pathlib import Path
import sqlite3
import subprocess

import adapter as A
import ops
import pytest
from test_15_refresh_regressions import _browse_tables, _objects_page, _select_tree_row, _wait_list_loaded
from test_40_table_design import button, designer, field_names, table_name
from test_44_schema_object_commands import _cell, _command
from test_45_view_design import view_query, view_workspace


_DESKTOP_ARGS = ("--lang", "zh", "--window-size", "1440x850")
_UNCONFIRMED_TITLE = "无法确认本次保存"


def _fixture(request):
    fixture = json.loads(Path(request.config.getoption("--s27-mariadb-fixture")).read_text())
    command = [fixture["client"], "--no-defaults", "--skip-ssl", f"--socket={fixture['socket']}",
               "--batch", "--skip-column-names"]

    def native(statement):
        return subprocess.check_output([*command, "-e", statement], text=True, timeout=8)

    assert native("SELECT @@bind_address, @@port").strip() == f"127.0.0.1\t{fixture['port']}"
    return fixture, native


@pytest.fixture
def recovery_views(request):
    fixture, native = _fixture(request)
    created = []
    yield fixture, native, created
    for name in created:
        native(f"DROP VIEW IF EXISTS s29_recovery.`{name}`")


def _connected(ui_instance, monkeypatch, tag, port, username, database, *, group="tables"):
    inst = ui_instance(tag)
    monkeypatch.setenv("SQARVO_S29_FIXTURE_PASSWORD", "s29_fixture_only")
    profile = inst.home / "s29-profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": port,
        "username": username, "database": database, "tls_mode": "disabled",
    }))
    inst.start(extra_args=(*_DESKTOP_ARGS, "--qa-profile", str(profile),
                           "--qa-password-env", "SQARVO_S29_FIXTURE_PASSWORD",
                           "--qa-tree-expand", database, "--qa-tree-select-group", group))
    frame = inst.frame()
    display = f"127.0.0.1:{port}"
    ops.wait_connected(frame, display, timeout=40)
    _wait_list_loaded(inst)
    return inst, frame, display


def _new_table_draft(frame, name):
    A.click(button(_objects_page(frame), "新建表"))
    page = designer(frame)
    A.mouse_click(table_name(page))
    A.set_text(table_name(page), name)
    A.press_keys("Return")
    add = button(page, "添加字段")
    A.wait_enabled(add, 15)
    A.click(add)
    A.wait_until(lambda: field_names(page), 10, "已准备合成字段")
    return page


def _new_table_plan(inst, frame, name):
    page = _new_table_draft(frame, name)
    A.click(button(page, "保存结构"))
    return page, A.wait_dialog(inst.app, "结构变更计划")


def _new_view_plan(inst, frame, name):
    A.click(button(_objects_page(frame), "新建视图"))
    page = view_workspace(frame)
    editor = view_query(page)
    A.wait_until(lambda: "editable" in A.states(editor), 15, "视图查询可编辑")
    A.set_text(A.find_one(page, role_in=("entry", "text"), name="视图名称"), name)
    A.set_text(editor, "SELECT 7 AS `observed_value`")
    A.click(button(page, "保存"))
    return page, A.wait_dialog(inst.app, "结构变更计划")


def _journal_operation(inst, target):
    journal = Path(inst.env["XDG_DATA_HOME"]) / "sqarvo/schema/operations.sqlite"
    matching = []
    with sqlite3.connect(f"{journal.as_uri()}?mode=ro", uri=True) as db:
        records = db.execute("SELECT unsettled, body FROM operation WHERE driver='mariadb'")
        for pending, body in records:
            record = json.loads(body)
            if any(item["name"] == target for item in record["affected"]):
                matching.append((pending, record))
    assert len(matching) <= 1, "同一合成目标只应生成一份持久写操作"
    return matching[0] if matching else None


def test_unknown_receipt_does_not_block_unrelated_save_after_restart(recovery_views, ui_instance, monkeypatch):
    """table_design.save: real lost reply and one save for a separate qualified target."""
    fixture, native, created = recovery_views
    assert native("SHOW TABLES IN s29_recovery LIKE 'ddl_ack_unknown'") == ""
    assert native("SHOW TABLES IN s29_recovery LIKE 'ddl_other_after_loss'") == ""
    assert native("SHOW FULL TABLES IN s29_recovery LIKE 'ddl_view_after_loss'") == ""
    created.append("ddl_view_after_loss")
    inst, frame, display = _connected(ui_instance, monkeypatch, "s29_maria_restart",
                                      fixture["reply_loss_port"], "s29_recovery", "s29_recovery")

    with ops.step("real_server_reply_lost_after_commit"):
        page, plan = _new_table_plan(inst, frame, "ddl_ack_unknown")
        A.click(button(plan, "确认执行"))
        notice = A.wait_dialog(inst.app, _UNCONFIRMED_TITLE, timeout=40)
        assert not A.query(notice, role_in=("button",), name="确认执行")
        A.click(button(notice, "关闭"))
        assert "CREATE TABLE" in native("SHOW CREATE TABLE s29_recovery.ddl_ack_unknown")
        pending, operation = _journal_operation(inst, "ddl_ack_unknown")
        assert pending == 1 and operation["state"] == "Unknown" and operation["resolved"] is None
        assert inst.log_text().count("[db-rpc] ApplyPlan") == 1

    with ops.step("unrelated_save_in_the_same_workspace"):
        A.window_action(frame, "win.tab-1")
        page, plan = _new_table_plan(inst, frame, "ddl_other_after_loss")
        A.click(button(plan, "确认执行"))
        A.find_one(page, role_in=("label",), name_contains="保存成功", timeout=25)
        assert "field_1" in native("SHOW CREATE TABLE s29_recovery.ddl_other_after_loss")
        assert _journal_operation(inst, "ddl_ack_unknown") == (pending, operation)
        assert inst.log_text().count("[db-rpc] ApplyPlan") == 2
        assert "[db-rpc] PrepareSave" not in inst.log_text()
        A.window_action(frame, "win.tab-1")
        _select_tree_row(frame, "Views")
        _wait_list_loaded(inst)
        view, view_plan = _new_view_plan(inst, frame, "ddl_view_after_loss")
        A.click(button(view_plan, "确认执行"))
        A.find_one(view, role_in=("label",), name_contains="保存成功", timeout=25)
        assert native("SELECT observed_value FROM s29_recovery.ddl_view_after_loss").strip() == "7"
        assert _journal_operation(inst, "ddl_ack_unknown") == (pending, operation)
        assert inst.log_text().count("[db-rpc] ApplyPlan") == 3

    with ops.step("unrelated_save_confirms_without_rewriting_previous_receipt"):
        first_companion = json.loads(Path(inst.env["SQARVO_ENDPOINT_FILE"]).read_text())["pid"]
        inst.stop()
        inst.start(extra_args=_DESKTOP_ARGS)
        frame = inst.frame()
        A.mouse_click(ops.find_row(frame, display, "未连接", timeout=15), count=2)
        ops.wait_connected(frame, display, timeout=25)
        assert json.loads(Path(inst.env["SQARVO_ENDPOINT_FILE"]).read_text())["pid"] != first_companion
        catalog = ops.find_row(frame, exact_name="s29_recovery", timeout=15)
        if ops.find_row(frame, exact_name="Tables") is None:
            ops.expand_tree_row(catalog)
        _browse_tables(frame)
        _wait_list_loaded(inst)
        page, plan = _new_table_plan(inst, frame, "ddl_pending_after_recovery")
        assert _journal_operation(inst, "ddl_ack_unknown") == (pending, operation)
        assert native("SHOW TABLES IN s29_recovery LIKE 'ddl_pending_after_recovery'") == ""
        assert "[db-rpc] ApplyPlan" not in inst.log_text()
        A.click(button(plan, "确认执行"))
        A.wait_until(lambda: "editable" not in A.states(table_name(page)), 25, "新建草稿转为正式设计")
        A.find_one(frame, role_in=("page tab",), name_contains="ddl_pending_after_recovery · 设计")
        assert "field_1" in native("SHOW CREATE TABLE s29_recovery.ddl_pending_after_recovery")
        assert _journal_operation(inst, "ddl_ack_unknown") == (pending, operation)
        assert inst.log_text().count("[db-rpc] ApplyPlan") == 1
        assert "[db-rpc] PrepareSave" not in inst.log_text()
        assert A.find_dialog(inst.app, _UNCONFIRMED_TITLE) is None


def test_confirmed_commit_with_lost_structure_readback(ui_instance, request, monkeypatch):
    """table_design.save, object_tree.ctx_menu.commands: successful commit survives readback loss."""
    fixture, native = _fixture(request)
    assert native("SELECT id FROM s29_recovery.recovery_seed").strip() == "7"
    assert native("SHOW TABLES IN s29_recovery LIKE 'ddl_readback_failure'") == ""
    inst, frame, _ = _connected(ui_instance, monkeypatch, "s29_maria_readback",
                                  fixture["reply_loss_port"], "s29_recovery", "s29_recovery")
    with ops.step("server_ok_reaches_client_before_connection_loses_readback"):
        page, plan = _new_table_plan(inst, frame, "ddl_readback_failure")
        assert native("SHOW TABLES IN s29_recovery LIKE 'ddl_readback_failure'") == ""
        reads_before = inst.log_text().count("[db-rpc] ReadSnapshot")
        A.click(button(plan, "确认执行"))
        A.find_one(page, role_in=("label",), name_contains="保存成功", timeout=40)
        A.find_one(frame, role_in=("page tab",), name="ddl_readback_failure · 设计", timeout=25)
        assert "CREATE TABLE" in native("SHOW CREATE TABLE s29_recovery.ddl_readback_failure")
        assert "editable" not in A.states(table_name(page))
        assert inst.log_text().count("[db-rpc] ReadSnapshot") > reads_before + 1
        assert A.find_dialog(inst.app, "当前数据库表结构") is None
        pending, record = _journal_operation(inst, "ddl_readback_failure")
        assert pending == 0 and record["state"] == "Succeeded"
        assert record["steps"][0]["state"] == "Confirmed"
        assert inst.log_text().count("[db-rpc] ApplyPlan") == 1


def test_confirmed_view_commit_with_lost_structure_readback(recovery_views, ui_instance, monkeypatch):
    """S30-R2 view_design.workspace, view_design.toolbar and table_design.settlement."""
    fixture, native, created = recovery_views
    name = "ddl_view_readback_failure"
    assert native(f"SHOW FULL TABLES IN s29_recovery LIKE '{name}'") == ""
    created.append(name)
    inst, frame, _ = _connected(ui_instance, monkeypatch, "s30r2_maria_view_readback",
                                  fixture["reply_loss_port"], "s29_recovery", "s29_recovery",
                                  group="views")
    with ops.step("confirmed_view_resumes_with_a_fresh_current_definition"):
        page, plan = _new_view_plan(inst, frame, name)
        reads_before = inst.log_text().count("[db-rpc] ReadSnapshot")
        A.click(button(plan, "确认执行"))
        A.find_one(page, role_in=("label",), name_contains="保存成功", timeout=40)
        A.find_one(frame, role_in=("page tab",), name=f"{name} · 设计", timeout=25)
        entry = A.find_one(page, role_in=("entry", "text"), name="视图名称")
        assert "editable" not in A.states(entry)
        assert native(f"SELECT observed_value FROM s29_recovery.{name}").strip() == "7"
        assert inst.log_text().count("[db-rpc] ReadSnapshot") > reads_before + 1
        pending, record = _journal_operation(inst, name)
        assert pending == 0 and record["state"] == "Succeeded"
        assert record["steps"][0]["state"] == "Confirmed"
        assert inst.log_text().count("[db-rpc] ApplyPlan") == 1


def test_partial_batch_keeps_confirmed_prefix_and_rejects_stale_target(ui_instance, request, monkeypatch):
    """object_tree.ctx_menu.commands, objects_page.table.row.menu: actual MariaDB partial receipt."""
    fixture, native = _fixture(request)
    inst, frame, _ = _connected(ui_instance, monkeypatch, "s29_maria_partial",
                                  fixture["port"], "s29_partial_writer", "s29_partial")
    with ops.step("only_the_first_reviewed_drop_is_confirmed"):
        A.mouse_click(_cell(frame, "partial_first"))
        A.mouse_click(_cell(frame, "partial_second"), modifiers=("Control_L",))
        _command(frame, _cell(frame, "partial_first"), "drop-tables", "删除表")
        plan = A.wait_dialog(inst.app, "结构变更计划")
        editor = A.find_one(plan, role_in=("text", "entry"), name="计划 SQL")
        sql = A.text_value(editor)
        assert sql.count("DROP TABLE") == 2
        assert sql.index("partial_first") < sql.index("partial_second")
        assert "keep_table" not in sql
        native("ALTER TABLE s29_partial.partial_second ADD COLUMN changed INT NULL")
        A.click(button(plan, "确认执行"))
        receipt = A.wait_dialog(inst.app, "保存失败", timeout=40)
        A.find_one(receipt, role_in=("label",), name_contains="部分变更已生效")
        assert native("SHOW TABLES IN s29_partial LIKE 'partial_first'") == ""
        assert native("SELECT id FROM s29_partial.partial_second").strip() == "23"
        assert native("SELECT id FROM s29_partial.keep_table").strip() == "47"
        A.click(button(receipt, "关闭"))
        A.wait_gone(lambda: A.query(_objects_page(frame), role_in=("label",), name="partial_first"),
                    15, "刷新后移除已确认删除的对象")
        _cell(frame, "partial_second")
        pending, record = _journal_operation(inst, "partial_first")
        assert pending == 0 and record["state"] == "Partial"
        assert [step["state"] for step in record["steps"]] == ["Confirmed", "NotRun"]
        assert record["steps"][1]["error"] == "schema.stale"
        assert inst.log_text().count("[db-rpc] ApplyPlan") == 1
