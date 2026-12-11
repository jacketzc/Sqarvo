"""Replay a Sqarvo MariaDB dump through its native Run SQL File command."""

import json
from pathlib import Path
import subprocess

import adapter as A
import ops
from test_15_refresh_regressions import _wait_list_loaded
from test_21_data_page_top_toolbar import button, wait_export_confirmation
from test_47_whole_table_export import confirm_whole_export
from test_49_sql_files import RUN, choose_sql_file, current_query, start_from_catalog, wait_messages

SOURCE = "sqarvo_v04_source"
TARGET = "sqarvo_v04_restore"


def test_run_own_mariadb_dump(ui_instance, request, monkeypatch):
    """object_tree.ctx_menu.run_sql_file, shell.menu.run_sql_file.confirm,
    tabs.query.results.message."""
    fixture = json.loads(Path(request.config.getoption("--s27-mariadb-fixture")).read_text())
    socket = Path(fixture["socket"]).resolve()
    assert socket.parent.name.startswith("sqarvo-v04-maria.")
    cli = [fixture["client"], "--no-defaults", "--protocol=SOCKET", f"--socket={socket}",
           "--user=root", "--batch", "--skip-column-names"]

    def native(sql, database):
        return subprocess.run(
            [*cli, f"--database={database}"], input=sql, check=True,
            capture_output=True, text=True, timeout=10).stdout

    port = fixture["port"]
    observed = native("SELECT @@bind_address, @@port, @@datadir", SOURCE).strip().split("\t")
    assert observed[:2] == ["127.0.0.1", str(port)]
    assert Path(observed[2]).resolve() == socket.parent / "data"
    original = native("SELECT id, HEX(payload) FROM export_sample ORDER BY id", SOURCE)
    assert original
    assert native("SHOW TABLES LIKE 'export_sample'", TARGET) == ""

    inst = ui_instance("mariav04")
    profile = inst.home / "maria-v04.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": port,
        "username": "v04_fixture", "database": SOURCE, "tls_mode": "disabled",
    }))
    monkeypatch.setenv("SQARVO_V04_FIXTURE_PASSWORD", "v04_synthetic_fixture_only")
    inst.start(extra_args=(
        "--qa-profile", str(profile), "--qa-password-env", "SQARVO_V04_FIXTURE_PASSWORD",
        "--qa-tree-expand", SOURCE, "--qa-tree-select-group", "tables",
        "--lang", "zh", "--window-size", "1440x850",
    ))
    frame = inst.frame()
    ops.wait_connected(frame, f"127.0.0.1:{port}", timeout=40)
    _wait_list_loaded(inst)
    dump = confirm_whole_export(inst, frame, "export_sample", "tree")
    A.click(button(A.wait_dialog(inst.app, "导出完成", timeout=30), "关闭"))

    start_from_catalog(frame, TARGET)
    choose_sql_file(inst, RUN, dump)
    confirm = wait_export_confirmation(inst, "运行 SQL 文件？")
    A.find_one(confirm, role_in=("label",), name_contains=TARGET, timeout=10)
    A.click(button(confirm, "运行"))
    query = A.wait_until(lambda: current_query(frame), 15, "MariaDB 恢复查询标签")
    wait_messages(query, "SQL 文件执行结束")
    ops.expect(native("SELECT id, HEX(payload) FROM export_sample ORDER BY id", TARGET) == original,
               "独立连接读回 MariaDB 自身导出的全部数据")
