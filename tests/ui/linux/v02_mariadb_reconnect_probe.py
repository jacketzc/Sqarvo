"""V02 through a dedicated loopback-only MariaDB instance and a saved GUI profile."""

import json
from pathlib import Path
import subprocess

import adapter as A
import ops
from ops import expect, step
from test_15_refresh_regressions import _wait_list_loaded
from test_21_data_page_top_toolbar import button
from test_22_data_page_grid import row_cell
from test_49_table_reconnect import disconnect_profile, stage_edit

DATABASE = "v02_reconnect"
TABLE = "reconnect_items"


def test_mariadb_table_session_reconnect(ui_instance, request, monkeypatch):
    """data_page, data_page.grid, object_tree.ctx_menu.disconnect, status_bar.row1.ops.apply."""
    fixture = json.loads(Path(request.config.getoption("--s27-mariadb-fixture")).read_text())
    socket = Path(fixture["socket"])
    assert socket.parent.name.startswith("v02-maria.")
    port = fixture["port"]
    cli = [fixture["client"], "--no-defaults", "--skip-ssl", "--protocol=SOCKET", f"--socket={socket}",
           "--user=root", "--batch", "--skip-column-names", f"--database={DATABASE}"]

    def native(sql):
        return subprocess.run(cli, input=sql, check=True, capture_output=True,
                              text=True, timeout=10).stdout.strip()

    expect(native("SELECT @@bind_address, @@port") == f"127.0.0.1\t{port}",
           "dedicated loopback MariaDB fixture")
    expect(native(f"SELECT qty FROM {TABLE} WHERE id=1") == "10", "fresh fixture row")
    inst = ui_instance("v02maria")
    profile = inst.home / "maria-reconnect.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": port,
        "username": "v02_fixture", "database": DATABASE, "tls_mode": "disabled",
    }))
    monkeypatch.setenv("SQARVO_V02_FIXTURE_PASSWORD", "v02_fixture_only")
    inst.start(extra_args=("--qa-profile", str(profile), "--qa-password-env",
                          "SQARVO_V02_FIXTURE_PASSWORD", "--qa-tree-expand", DATABASE,
                          "--qa-tree-select-group", "tables", "--lang", "zh"))
    frame = inst.frame()
    label = f"127.0.0.1:{port}"
    ops.wait_connected(frame, label, timeout=40)
    _wait_list_loaded(inst)
    table = ops.find_row(frame, TABLE, "表", timeout=20)
    ops.activate_connection_row(table)
    row_cell(frame, "10")

    with step("disconnect_and_keep_draft_frozen_on_the_original_tab"):
        stage_edit(frame, "10", "88")
        row_cell(frame, "88")
        disconnect_profile(inst, frame, label)
        expect("sensitive" not in A.states(button(frame, "应用更改")), "offline Apply is disabled")
        ops.activate_connection_row(ops.find_row(frame, label, "未连接", timeout=10))
        ops.wait_connected(frame, label, timeout=25)
        A.find_one(frame, role_in=("label",), name_contains="无法确认对象身份连续", timeout=15)
        row_cell(frame, "88")
        expect("sensitive" not in A.states(button(frame, "应用更改")), "unverified Apply is disabled")
        expect(native(f"SELECT qty FROM {TABLE} WHERE id=1") == "10", "reconnect executed no write")
        ops.discard_table_drafts(inst, frame)

    with step("manual_refresh_and_new_edit_use_the_new_session"):
        A.wait_enabled(button(frame, "刷新当前页"), 15)
        native(f"UPDATE {TABLE} SET qty=99 WHERE id=1")
        A.click(button(frame, "刷新当前页"))
        row_cell(frame, "99")
        stage_edit(frame, "99", "100")
        A.wait_enabled(button(frame, "应用更改"), 15)
        A.click(button(frame, "应用更改"))
        A.wait_until(lambda: native(f"SELECT qty FROM {TABLE} WHERE id=1") == "100",
                     15, "new edit applied to a row read on the new session")

    with step("browse_timeout_retires_table_session_before_explicit_reconnect"):
        locker = subprocess.Popen(
            [*cli, "--unbuffered"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
        )
        try:
            locker.stdin.write(f"LOCK TABLES {TABLE} WRITE; SELECT 'locked';\n")
            locker.stdin.flush()
            expect(locker.stdout.readline().strip() == "locked", "native table lock is held")
            A.click(button(frame, "刷新当前页"))
            A.find_one(frame, role_in=("label",), name_contains="表数据页已断开", timeout=25)
            row_cell(frame, "100")
        finally:
            locker.stdin.close()
            locker.wait(timeout=10)
        native(f"UPDATE {TABLE} SET qty=111 WHERE id=1")
        disconnect_profile(inst, frame, label)
        ops.activate_connection_row(ops.find_row(frame, label, "未连接", timeout=10))
        ops.wait_connected(frame, label, timeout=25)
        row_cell(frame, "111")
        A.wait_enabled(button(frame, "刷新当前页"), 15)
