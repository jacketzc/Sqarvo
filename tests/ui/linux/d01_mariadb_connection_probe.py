"""Run explicitly with --d01-mariadb-fixture against a disposable loopback server."""

import json
from pathlib import Path

import adapter as A
import ops
from ops import expect, step
from test_40_table_design import object_menu


def test_mariadb_saved_credential_reuse_and_auth_failure(ui_instance, request, monkeypatch):
    """dialogs.connection, dialogs.connection.fields.password, dialogs.connection.status,
    dialogs.connection.actions.test, dialogs.connection.actions.save.
    """
    fixture = json.loads(Path(request.config.getoption("--d01-mariadb-fixture")).read_text())
    assert fixture["host"] == "127.0.0.1"
    inst = ui_instance("d01_mariadb_profile")
    profile = inst.home / "profile.json"
    host = fixture["host"]
    port = fixture["port"]
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": host, "port": port,
        "username": fixture["username"], "database": fixture["database"], "tls_mode": "disabled",
    }))
    common_args = ("--lang", "zh", "--window-size", "1440x800")
    store = inst.home / "config" / "sqarvo" / "connections.json"

    with step("save_and_connect_to_mariadb"):
        monkeypatch.setenv("SQARVO_D01_FIXTURE_PASSWORD", fixture["password"])
        inst.start(extra_args=(*common_args, "--qa-profile", str(profile),
                               "--qa-password-env", "SQARVO_D01_FIXTURE_PASSWORD"))
        ops.wait_connected(inst.frame(), f"{host}:{port}", timeout=30)
        before = json.loads(store.read_text())["profiles"][0]
        expect(bool(before["credential_ref"]), "已保存系统凭据引用")
        expect(fixture["password"] not in store.read_text(), "档案中没有密码")
        inst.stop()
        monkeypatch.delenv("SQARVO_D01_FIXTURE_PASSWORD")

    with step("open_saved_profile_and_test_with_empty_password"):
        inst.start(extra_args=common_args)
        frame = inst.frame()
        label = f"{host}:{port}"

        def connection_label():
            row = ops.find_row(frame, label, "未连接", timeout=10)
            return A.find_one(row, role_in=("label",), name=label)

        menu = object_menu(frame, connection_label, "ctx.edit-connection")
        A.window_action(menu, "ctx.edit-connection")
        dialog = A.wait_dialog(inst.app, "编辑连接")
        A.find_one(dialog, role_in=("label",), name="已填入保存的连接：密码将从系统凭据库读取")
        password = A.find_one(dialog, role_in=("password text",), name="密码")
        expect(A.text_value(password) == "", "编辑表单密码留空")
        test = A.find_one(dialog, role_in=("button",), name="测试连接")
        A.click(test)
        A.find_one(dialog, role_in=("label",), name_contains=fixture["version"], timeout=15)

    with step("changed_endpoint_requires_password"):
        host_input = A.find_one(dialog, role_in=("text", "entry"), name="主机")
        A.set_text(host_input, "localhost")
        A.click(test)
        A.find_one(dialog, role_in=("label",), name="请输入密码", timeout=5)
        A.set_text(host_input, host)

    with step("wrong_password_reports_native_auth_failure"):
        A.set_text(password, "d01-synthetic-wrong-password")
        A.click(test)
        A.find_one(dialog, role_in=("label",), name_contains="[mariadb.auth_failed]", timeout=15)
        expect(json.loads(store.read_text())["profiles"][0] == before, "测试失败保留档案")
        A.set_text(password, "")
        A.click(test)
        A.find_one(dialog, role_in=("label",), name_contains=fixture["version"], timeout=15)

    with step("save_edit_preserves_credential_and_connection_parameters"):
        alias = A.find_one(dialog, role_in=("text", "entry"), name="别名（可选）")
        A.set_text(alias, "D01 MariaDB")
        A.click(A.find_one(dialog, role_in=("button",), name="保存"))
        A.wait_gone(lambda: A.find_dialog(inst.app, "编辑连接"), 10, "保存后关闭编辑对话框")
        updated = json.loads(store.read_text())["profiles"][0]
        for key in sorted(before.keys() - {"revision", "display_name", "name", "last_used"}):
            expect(updated[key] == before[key], f"编辑别名保留 {key}")
        expect(updated["revision"] == before["revision"] + 1, "同档案修订号递增")
