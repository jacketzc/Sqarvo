"""S30-R1 MariaDB GUI and independent wire queries on a dedicated local fixture."""

from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import subprocess
import uuid

import adapter as A
import ops
from test_22_data_page_grid import row_cell
from test_15_refresh_regressions import _objects_grid, _wait_list_loaded
from test_28_sql_workspace_layout import _rpc
from test_40_table_design import button
from test_44_schema_designer import _preview, _sql
from test_45_view_design import design_view, formatted_view_query, inspector_view_ddl, single_view_editor, view_query
from test_46_view_data_preview import (
    PREVIEW_RPC, assert_no_ddl, new_view_draft, preview, preview_grid, wait_preview_lines,
    wait_visible_text,
)

DATABASE = "s30r1_view_ui"
PASSWORD = "s30r1_fixture_only"
OWNER = "s30r1_view_ui"
OWNER_AT_HOST = f"'{OWNER}'@'127.0.0.1'"
ALTER_ATTRIBUTES = "ALGORITHM=MERGE DEFINER=`s30r1_view_ui`@`127.0.0.1` SQL SECURITY INVOKER"
# Match the default collation of the dedicated MariaDB instance used by the desktop.
VIEW_CHARSET = "SET NAMES utf8mb4"


def fixture(request):
    settings = json.loads(Path(request.config.getoption("--s27-mariadb-fixture")).read_text())
    client = [settings["client"], "--no-defaults", "--skip-ssl", "--batch", "--raw", "--skip-column-names"]
    admin = [*client, f"--socket={settings['socket']}"]
    if user := settings.get("admin_user"):
        admin.append(f"--user={user}")

    def native(statement):
        return subprocess.check_output([*admin, "-e", statement], text=True, timeout=8).strip()

    port = settings["port"]
    assert native("SELECT @@bind_address, @@port") == f"127.0.0.1\t{port}"
    return port, native, client


def launch(ui_instance, monkeypatch, tag, port, user):
    inst = ui_instance(tag)
    profile = inst.home / "s30r1-mariadb-preview.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": port,
        "username": user, "database": DATABASE, "tls_mode": "disabled",
    }), encoding="utf-8")
    monkeypatch.setenv("SQARVO_S30R1_VIEW_PASSWORD", PASSWORD)
    inst.start(extra_args=(
        "--qa-profile", str(profile), "--qa-password-env", "SQARVO_S30R1_VIEW_PASSWORD",
        "--qa-tree-expand", DATABASE, "--qa-tree-select-group", "views",
        "--lang", "zh", "--window-size", "1440x850",
    ))
    frame = inst.frame()
    ops.wait_connected(frame, f"127.0.0.1:{port}", timeout=40)
    _wait_list_loaded(inst)
    return inst, frame


def tcp_statement(client, port, user, sql, *, check=True):
    transport = [*client, "--protocol=TCP", "--host=127.0.0.1", f"--port={port}", f"--user={user}"]
    return subprocess.run([*transport, DATABASE, "-e", sql], env={**os.environ, "MYSQL_PWD": PASSWORD},
                          text=True, capture_output=True, timeout=8, check=check)


@contextmanager
def writable_view(native):
    name = f"s30_edit_{uuid.uuid4().hex[:10]}"
    target = f"{DATABASE}.{name}"
    native(f"{VIEW_CHARSET}; CREATE {ALTER_ATTRIBUTES} VIEW {target} (saved_id) "
           f"AS SELECT id FROM {DATABASE}.sample WHERE id=7 WITH LOCAL CHECK OPTION")
    try:
        native(f"GRANT DROP ON {target} TO {OWNER_AT_HOST}")
        try:
            yield name
        finally:
            native(f"REVOKE DROP ON {target} FROM {OWNER_AT_HOST}")
    finally:
        native(f"DROP VIEW {target}")


def actual_definition(native, name):
    return native(f"USE {DATABASE}; SHOW CREATE VIEW {DATABASE}.{name}").split("\t")[1]


def metadata(native, name):
    return native("SELECT ALGORITHM, DEFINER, SECURITY_TYPE, CHECK_OPTION, "
                  "CHARACTER_SET_CLIENT, COLLATION_CONNECTION FROM information_schema.VIEWS "
                  f"WHERE TABLE_SCHEMA='{DATABASE}' AND TABLE_NAME='{name}'")


def test_mariadb_existing_view_edit_previews_saves_and_refreshes(ui_instance, request, monkeypatch):
    """view_design.workspace, view_design.toolbar, inspector.object.ddl, data_page.grid."""
    port, native, _ = fixture(request)
    with writable_view(native) as name:
        target = f"{DATABASE}.{name}"
        initial_definition = actual_definition(native, name)
        initial_metadata = metadata(native, name)
        assert initial_metadata.startswith(f"MERGE\t{OWNER}@127.0.0.1\tINVOKER\tLOCAL\t")
        inst, frame = launch(ui_instance, monkeypatch, "s30_maria_existing", port, OWNER)
        A.mouse_click(A.find_one(_objects_grid(frame), role_in=("label",), name=name), count=2)
        row_cell(frame, "7")
        A.window_action(frame, "win.tab-1")
        page = design_view(frame, name)
        editor = view_query(page)
        A.wait_until(lambda: "editable" in A.states(editor), 15, "已有视图的 SELECT 可编辑")
        A.wait_until(lambda: re.search(r"(?im)^from\s", A.text_value(editor)), 10,
                     "已有 SELECT 以格式化文本打开")
        single_view_editor(page)
        inspector_view_ddl(frame, initial_definition)
        assert "sensitive" not in A.states(button(page, "保存"))
        assert "editable" not in A.states(A.find_one(page, role_in=("text", "entry"), name="视图名称"))

        with ops.step("preview_uses_the_edited_select_before_altering_the_view"):
            query = f"SELECT id AS saved_id FROM {DATABASE}.sample WHERE id=12"
            A.set_text(editor, query)
            before = len(_rpc(inst))
            result = preview(page)
            wait_preview_lines(result, 1)
            row_cell(preview_grid(result), "12")
            assert _rpc(inst)[before:].count(PREVIEW_RPC) == 1
            assert_no_ddl(_rpc(inst)[before:])
            assert actual_definition(native, name) == initial_definition
            assert native(f"SELECT saved_id FROM {target}") == "7"

        with ops.step("confirm_one_native_alter_then_auto_refresh_existing_data"):
            A.click(button(page, "保存"))
            dialog = _preview(inst)
            A.find_one(dialog, role_in=("label",), name_contains="其他客户端仍可能")
            plan = A.text_value(_sql(dialog))
            single_line_plan = " ".join(plan.upper().split())
            assert single_line_plan.startswith("ALTER ")
            assert all(term in single_line_plan for term in (
                "MERGE", "DEFINER", "SQL SECURITY INVOKER", "WITH LOCAL CHECK OPTION",
            ))
            assert "(`SAVED_ID`) AS " in single_line_plan
            assert name in plan and query in plan
            assert "DROP VIEW" not in single_line_plan and "CREATE VIEW" not in single_line_plan
            assert actual_definition(native, name) == initial_definition
            A.click(button(dialog, "确认执行"))
            wait_visible_text(page, "保存成功")
            assert _rpc(inst)[before:].count("ApplyPlan") == 1
            assert actual_definition(native, name) != initial_definition
            inspector_view_ddl(frame, actual_definition(native, name))
            assert metadata(native, name) == initial_metadata
            assert native(f"SELECT saved_id FROM {target}") == "12"
            assert len(A.query(frame, role_in=("page tab",), name=f"{name} · 设计")) == 1
            assert "sensitive" not in A.states(button(page, "保存"))
            A.window_action(frame, "win.tab-2")
            row_cell(frame, "12")


def test_mariadb_existing_view_rejects_observed_concurrent_change(ui_instance, request, monkeypatch):
    """view_design.workspace, view_design.toolbar and table_design.settlement keep a stale draft."""
    port, native, client = fixture(request)
    with writable_view(native) as name:
        target = f"{DATABASE}.{name}"
        inst, frame = launch(ui_instance, monkeypatch, "s30_maria_view_conflict", port, OWNER)
        page = design_view(frame, name)
        editor = view_query(page)
        A.wait_until(lambda: "editable" in A.states(editor), 15, "已有视图的 SELECT 可编辑")
        draft = f"SELECT id AS saved_id FROM {DATABASE}.sample WHERE id=21"
        A.set_text(editor, draft)
        A.click(button(page, "保存"))
        plan = _preview(inst)
        assert draft in A.text_value(_sql(plan))
        before = len(_rpc(inst))

        with ops.step("another_owner_session_changes_the_view_before_confirmation"):
            tcp_statement(client, port, OWNER,
                          f"{VIEW_CHARSET}; ALTER {ALTER_ATTRIBUTES} VIEW {target} (saved_id) "
                          f"AS SELECT id FROM {DATABASE}.sample WHERE id=9 WITH LOCAL CHECK OPTION")
            winner = actual_definition(native, name)
            assert native(f"SELECT saved_id FROM {target}") == "9"
            A.click(button(plan, "确认执行"))
            failure = A.wait_dialog(inst.app, "保存失败", timeout=25)
            A.find_one(failure, role_in=("label",), name_contains="结构计划已失效")
            A.click(button(failure, "关闭"))
            assert actual_definition(native, name) == winner
            assert native(f"SELECT saved_id FROM {target}") == "9"
            assert A.text_value(editor) == draft
            assert _rpc(inst)[before:].count("ApplyPlan") == 1


def test_mariadb_previews_the_current_query_then_saves_once(ui_instance, request, monkeypatch):
    """F1/F2/F3/F7/F8 view_design.workspace, view_design.toolbar, view_design.preview_results, table_design.save."""
    port, native, client = fixture(request)
    inst, frame = launch(ui_instance, monkeypatch, "s30r1_maria_preview", port, "s30r1_view_ui")
    name = f"s30r1_{uuid.uuid4().hex[:10]}"
    before = len(_rpc(inst))

    with ops.step("native_attributes_and_invoker_query_are_independent"):
        page = design_view(frame, "observed")
        expected = native(f"USE {DATABASE}; SHOW CREATE VIEW {DATABASE}.observed").split("\t")[1]
        definition = formatted_view_query(page)
        assert all(word in expected.upper() for word in ("ALGORITHM=MERGE", "DEFINER=", "SQL SECURITY INVOKER", "WITH LOCAL CHECK OPTION"))
        assert "editable" not in A.states(definition)
        inspector_view_ddl(frame, expected)
        A.window_action(frame, "win.tab-1")
        ordinary = design_view(frame, "observed_query")
        results = preview(ordinary)
        wait_preview_lines(results, 1)
        row_cell(preview_grid(results), "7")
        assert native(f"SELECT saved_id FROM {DATABASE}.observed") == "7"
        assert_no_ddl(_rpc(inst)[before:])

    with ops.step("independent_readback_confirms_new_view_has_not_been_created"):
        A.window_action(frame, "win.tab-1")
        query = f"SELECT id AS preview_id, label FROM {DATABASE}.sample ORDER BY id"
        page, editor = new_view_draft(frame, name, query)
        results = preview(page)
        wait_preview_lines(results, 100)
        row_cell(preview_grid(results), "maria-001")
        assert native(f"SELECT COUNT(*) FROM {DATABASE}.sample") == "145"
        assert native(f"SELECT id, label FROM {DATABASE}.sample WHERE id = 1") == "1\tmaria-001"
        assert native(f"SHOW FULL TABLES IN {DATABASE} LIKE '{name}'") == ""
        assert A.text_value(editor) == query
        assert_no_ddl(_rpc(inst)[before:])

    with ops.step("mariadb_native_function_spelling_cannot_invoke_a_stored_routine"):
        ambiguous = "SELECT COUNT (1) AS local_count"
        assert tcp_statement(client, port, "s30r1_view_ui", ambiguous).stdout.strip() == "914"
        A.set_text(editor, ambiguous)
        rejected = preview(page)
        wait_visible_text(rejected, "失败|拒绝|支持|无法")
        assert not A.query(rejected, role_in=("table cell",), name="914")
        assert _rpc(inst)[before:].count(PREVIEW_RPC) == 3
        A.set_text(editor, query)

    with ops.step("explicit_save_uses_actual_ddl_and_current_values"):
        A.click(button(page, "保存"))
        dialog = _preview(inst)
        sql = A.text_value(_sql(dialog))
        assert name in sql and query in sql and "SQL SECURITY INVOKER" in sql
        assert native(f"SHOW FULL TABLES IN {DATABASE} LIKE '{name}'") == ""
        A.click(button(dialog, "确认执行"))
        A.find_one(page, role_in=("label",), name_contains="保存成功", timeout=20)
        assert native(f"SELECT preview_id, label FROM {DATABASE}.{name} ORDER BY preview_id LIMIT 1") == "1\tmaria-001"
        assert _rpc(inst)[before:].count(PREVIEW_RPC) == 3
        assert _rpc(inst)[before:].count("ApplyPlan") == 1


def test_mariadb_preview_does_not_inherit_view_definer_privileges(ui_instance, request, monkeypatch):
    """F3/F7 view_design.workspace, view_design.preview_results use invoker connection permissions."""
    port, native, client = fixture(request)
    name = f"{DATABASE}.observed_definer"
    assert native(f"SELECT id, label FROM {name}") == "77\tprivate-fixture-value"
    permitted = tcp_statement(client, port, "s30r1_limited", f"SELECT id FROM {name}")
    assert permitted.stdout.strip() == "77"
    refused = tcp_statement(client, port, "s30r1_limited", f"SELECT id FROM {DATABASE}.private_sample", check=False)
    assert refused.returncode != 0 and "denied" in refused.stderr.lower()

    inst, frame = launch(ui_instance, monkeypatch, "s30r1_maria_definer", port, "s30r1_limited")
    page = design_view(frame, "observed_definer")
    native_ddl = native(f"USE {DATABASE}; SHOW CREATE VIEW {name}").split("\t")[1]
    formatted_view_query(page)
    assert "SQL SECURITY DEFINER" in A.text_value(inspector_view_ddl(frame, native_ddl))
    before = len(_rpc(inst))
    results = preview(page)
    wait_visible_text(results, "失败|拒绝|权限|无法")
    assert not A.query(results, role_in=("table cell",), name="private-fixture-value")
    assert PREVIEW_RPC in _rpc(inst)[before:]
    assert_no_ddl(_rpc(inst)[before:])
    assert native(f"SELECT id, label FROM {name}") == "77\tprivate-fixture-value"
