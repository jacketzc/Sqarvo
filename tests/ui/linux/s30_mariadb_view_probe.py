"""Real MariaDB view design and native definition through the isolated runner."""

import json
from pathlib import Path
import subprocess
import uuid

import adapter as A
import ops
from test_15_refresh_regressions import _objects_page, _wait_list_loaded
from test_40_table_design import button
from test_44_schema_designer import _preview, _sql
from test_45_view_design import design_view, formatted_view_query, inspector_view_ddl, view_query, view_workspace


def test_mariadb_view_create_and_readback(ui_instance, request, monkeypatch):
    """view_design.workspace, table_design.plan, table_design.save, objects_page.toolbar.new_view."""
    fixture = json.loads(Path(request.config.getoption("--s27-mariadb-fixture")).read_text())
    cli = [fixture["client"], "--no-defaults", "--skip-ssl", f"--socket={fixture['socket']}",
           "--batch", "--raw", "--skip-column-names"]
    if user := fixture.get("admin_user"):
        cli.append(f"--user={user}")

    def native(statement):
        return subprocess.check_output([*cli, "-e", statement], text=True, timeout=8).strip()

    port = fixture["port"]
    created = "s30_created_" + uuid.uuid4().hex[:10]
    assert native("SELECT @@bind_address, @@port") == f"127.0.0.1\t{port}"
    assert native("SELECT id FROM s30_view_ui.s30_present") == "7"
    assert native(f"SHOW FULL TABLES IN s30_view_ui LIKE '{created}'") == ""
    inst = ui_instance("s30_view_mariadb")
    profile = inst.home / "s30-view-profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": port,
        "username": "s30_view_ui", "database": "s30_view_ui", "tls_mode": "disabled",
    }))
    monkeypatch.setenv("SQARVO_S30_VIEW_PASSWORD", "s30_view_fixture_only")
    inst.start(extra_args=("--qa-profile", str(profile), "--qa-password-env", "SQARVO_S30_VIEW_PASSWORD",
                           "--qa-tree-expand", "s30_view_ui", "--qa-tree-select-group", "views",
                           "--lang", "zh", "--window-size", "1440x850"))
    frame = inst.frame()
    ops.wait_connected(frame, f"127.0.0.1:{port}", timeout=40)
    _wait_list_loaded(inst)

    with ops.step("loads_native_definition_and_explains_missing_permission"):
        page = design_view(frame, "s30_present")
        ddl = native("USE s30_view_ui; SHOW CREATE VIEW s30_view_ui.s30_present").split("\t")[1]
        editor = formatted_view_query(page)
        inspector_view_ddl(frame, ddl)
        A.find_one(page, role_in=("label",), name_contains="没有修改此视图的权限", timeout=15)
        assert "editable" not in A.states(editor)
        assert not any("showing" in A.states(node)
                       for node in A.query(page, role_in=("button",), name="保存"))

    with ops.step("one_confirm_creates_native_view_and_migrates_tab_identity"):
        A.window_action(frame, "win.tab-1")
        A.click(button(_objects_page(frame), "新建视图"))
        page = view_workspace(frame)
        editor = view_query(page)
        A.wait_until(lambda: "editable" in A.states(editor), 15, "新建草稿采用查询编辑器")
        A.set_text(A.find_one(page, role_in=("text", "entry"), name="视图名称"), created)
        A.set_text(editor, "SELECT id AS visible_id FROM s30_view_ui.sample")
        A.click(button(page, "保存"))
        dialog = _preview(inst)
        sql = A.text_value(_sql(dialog))
        assert "CREATE" in sql and "VIEW" in sql and created in sql
        assert "SQL SECURITY INVOKER" in sql
        assert "DROP" not in sql and "OR REPLACE" not in sql
        assert native(f"SHOW FULL TABLES IN s30_view_ui LIKE '{created}'") == ""
        A.click(button(dialog, "确认执行"))
        A.find_one(page, role_in=("label",), name_contains="保存成功", timeout=20)
        assert inst.log_text().count("[db-rpc] ApplyPlan") == 1
        assert native(f"SELECT visible_id FROM s30_view_ui.{created}") == "7"
        A.find_one(frame, role_in=("page tab",), name=f"{created} · 设计", timeout=15)
