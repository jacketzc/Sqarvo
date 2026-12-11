"""Isolated synthetic MariaDB V06: shell.toolbar.queries, objects_page.queries, tabs.query.saved_queries."""
import json
from pathlib import Path
import subprocess

import adapter as A
import ops
from test_40_table_design import object_menu
from test_49_saved_queries import _button, _name, _queries, _select_query


CATALOG_A = "v06_first"
CATALOG_B = "v06_second"


def _catalog(frame, name):
    row = ops.find_row(frame, exact_name=name, timeout=20)
    label = A.find_one(row, role_in=("label",), name=name)
    ops.click_tree_until(lambda: label, lambda: "selected" in A.states(row),
                         what=f"{name} database selected")


def _connection(frame, name, status):
    row = ops.find_row(frame, name, status, timeout=20)
    return A.find_one(row, role_in=("label",), name=name)


def _menu(frame, name, status, action):
    menu = object_menu(frame, lambda: _connection(frame, name, status), action)
    A.window_action(menu, action)


def _connected(frame, alias):
    ops.wait_connected(frame, alias, timeout=25)
    if ops.find_row(frame, exact_name=CATALOG_A) is None:
        ops.activate_connection_row(ops.find_row(frame, alias, "已连接", timeout=15))
    ops.find_row(frame, exact_name=CATALOG_A, timeout=20)


def _save(inst, page, name):
    _button(page, "查询另存为")
    _name(inst, name)
    A.find_one(page, role_in=("label",), name="查询已保存", timeout=15)


def test_mariadb_saved_queries_follow_verified_catalog_and_original_endpoint(ui_instance, pytestconfig, monkeypatch):
    """MariaDB USE while a run is in flight, same-name databases after endpoint edit, reopen and delete."""
    fixture = json.loads(Path(pytestconfig.getoption("--v06-mariadb-fixture")).read_text())
    ports = [server["port"] for server in fixture["servers"]]
    for server in fixture["servers"]:
        output = subprocess.check_output([
            fixture["client"], "--no-defaults", "--skip-ssl", "--user=root", f"--socket={server['socket']}",
            "--batch", "--skip-column-names", "-e",
            "SELECT @@bind_address, @@port, marker FROM v06_first.fixture_identity",
        ], text=True).strip()
        assert output == f"127.0.0.1\t{server['port']}\t{server['marker']}"
    assert ports[0] != ports[1] and all(1024 < port <= 65535 for port in ports)
    monkeypatch.setenv("SQARVO_V06_FIXTURE_PASSWORD", "v06-ui-fixture-only")
    inst = ui_instance("v06_mariadb")
    profile = inst.home / "maria.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": ports[0],
        "username": "sqarvo_v06_fixture", "database": CATALOG_A, "tls_mode": "disabled",
    }))
    inst.start(extra_args=("--qa-profile", str(profile), "--qa-password-env",
                           "SQARVO_V06_FIXTURE_PASSWORD", "--lang", "zh", "--window-size", "1440x800"))
    frame = inst.frame()
    original = f"127.0.0.1:{ports[0]}"
    _connected(frame, original)
    _catalog(frame, CATALOG_A)
    page = ops.open_sql_page(frame)
    ops.write_sql(page, "SELECT DATABASE()")
    _save(inst, page, "V06 server A first")

    ops.write_sql(page, f"USE {CATALOG_B}; SELECT SLEEP(5)")
    ops.execute_sql(page)
    for name in ("保存查询", "查询另存为"):
        control = A.find_one(page, role_in=("button",), name=name)
        A.wait_until(lambda: "sensitive" not in A.states(control), 3, "catalog truth is pending")
    A.find_one(frame, role_in=("label",), name=f"MariaDB · {CATALOG_B}", timeout=25)
    ops.write_sql(page, "SELECT DATABASE()")
    _save(inst, page, "V06 server A second")

    _catalog(frame, CATALOG_A)
    queries = _queries(frame)
    A.find_one(queries, name="V06 server A first", timeout=15)
    assert not A.query(queries, name="V06 server A second")
    _catalog(frame, CATALOG_B)
    queries = _queries(frame)
    A.find_one(queries, name="V06 server A second", timeout=15)
    assert not A.query(queries, name="V06 server A first")

    ops.close_window(frame)
    assert inst.proc.wait(timeout=20) == 0
    inst.stop()
    inst.start(extra_args=("--lang", "zh", "--window-size", "1440x800"))
    frame = inst.frame()
    _menu(frame, original, "未连接", "ctx.connect-saved")
    _connected(frame, original)
    _catalog(frame, CATALOG_B)
    queries = _queries(frame)
    _select_query(queries, "V06 server A second")
    _button(queries, "打开查询")
    A.wait_until(lambda: ops.query_tab_names(frame), 15, "reopen saved query")
    page = ops.active_query_page(frame, ops.query_tab_names(frame)[-1])
    assert A.text_value(ops.editor(page)) == "SELECT DATABASE()"
    ops.execute_sql(page)
    assert ops.wait_query_done(page) == [["1", CATALOG_B]]
    _catalog(frame, CATALOG_B)
    queries = _queries(frame)
    _select_query(queries, "V06 server A second")
    _button(queries, "删除查询")
    _button(A.wait_dialog(inst.app, "删除查询"), "删除")
    A.find_one(queries, name="此数据库暂无已保存查询。", timeout=15)

    profiles = inst.home / "config/sqarvo/connections.json"
    original_id = json.loads(profiles.read_text())["profiles"][0]["profile_id"]
    _menu(frame, original, "已连接", "ctx.edit-connection")
    _button(A.wait_dialog(inst.app, "编辑连接？"), "关闭并编辑")
    edit = A.wait_dialog(inst.app, "编辑连接")
    port = A.find_one(edit, role_in=("entry", "text", "spin button"), name="端口")
    A.set_text(port, str(ports[1]))
    moved = "V06 edited profile"
    A.set_text(A.find_one(edit, role_in=("entry", "text"), name="别名（可选）"), moved)
    _button(edit, "保存")
    _menu(frame, moved, "未连接", "ctx.connect-saved")
    _connected(frame, moved)
    _catalog(frame, CATALOG_A)
    queries = _queries(frame)
    A.find_one(queries, name="此数据库暂无已保存查询。", timeout=15)
    assert not A.query(queries, name="V06 server A first")
    assert json.loads(profiles.read_text())["profiles"][0]["profile_id"] == original_id

    page = ops.open_sql_page(frame)
    ops.write_sql(page, "SELECT marker FROM fixture_identity")
    ops.execute_sql(page)
    assert ops.wait_query_done(page) == [["1", fixture["servers"][1]["marker"]]]
    ops.close_current_query_tab(frame, discard_sql=True)

    _menu(frame, moved, "已连接", "ctx.delete-connection")
    _button(A.wait_dialog(inst.app, "删除连接？"), "删除连接")
    A.wait_gone(lambda: ops.find_row(frame, moved), 15, "edited profile deleted")
    inventory = inst.home / "config/sqarvo/Sqarvo/saved-queries.json"
    entries = json.loads(inventory.read_text())
    assert entries[0]["scope"]["server"]["port"] == ports[0]
    assert [(entry["name"], entry["sql"]) for entry in entries] == [
        ("V06 server A first", "SELECT DATABASE()"),
    ]
