"""Whole-table exports through the isolated GTK runner on a private MariaDB fixture."""

import csv
import json
from pathlib import Path
import subprocess

import adapter as A
import ops
import pytest
from test_15_refresh_regressions import _wait_list_loaded
from test_21_data_page_top_toolbar import button
from test_47_whole_table_export import confirm_whole_export

DATABASE = "sqarvo_q1_export_gui"
REPLAY = "sqarvo_q1_export_replay"


@pytest.mark.parametrize("entry,seed", [
    ("csv", "keyed"), ("tree", "keyed"), ("csv", "no_key"),
    ("tree", "no_key"), ("tree", "cancel"),
    ("csv", "cancel_in_flight"), ("tree", "cancel_in_flight"),
])
def test_mariadb_whole_table_export(ui_instance, request, monkeypatch, entry, seed):
    """object_tree.ctx_menu.dump_table, data_page.export_menu.csv."""
    fixture = json.loads(Path(request.config.getoption("--s27-mariadb-fixture")).read_text())
    socket = Path(fixture["socket"])
    assert socket.parent.name.startswith("q1-export-maria.")
    cli = [fixture["client"], "--no-defaults", "--protocol=SOCKET", f"--socket={socket}",
           "--user=root", "--batch", "--skip-column-names"]

    def native(sql, database=DATABASE):
        return subprocess.run([*cli, f"--database={database}"], input=sql, check=True,
                              capture_output=True, text=True, timeout=10).stdout

    port = fixture["port"]
    assert native("SELECT @@bind_address, @@port").strip() == f"127.0.0.1\t{port}"
    name = "export_no_key" if seed == "no_key" else "export_keyed"
    replay = f"{REPLAY}_recovery" if seed == "cancel_in_flight" else REPLAY
    expected = [(int(i), value) for i, value in
                (line.split("\t") for line in native(f"SELECT * FROM {name} ORDER BY id").splitlines())]
    assert len(expected) == 1102
    inst = ui_instance(f"maria{entry}{seed.replace('_', '')}")
    profile = inst.home / "maria-export.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": port, "username": "q1_export_gui",
        "database": DATABASE, "tls_mode": "disabled",
    }))
    monkeypatch.setenv("SQARVO_Q1_EXPORT_GUI_PASSWORD", "q1_export_fixture_only")
    args = ("--qa-profile", str(profile), "--qa-password-env", "SQARVO_Q1_EXPORT_GUI_PASSWORD",
            "--qa-tree-expand", DATABASE, "--qa-tree-select-group", "tables",
            "--lang", "zh", "--window-size", "1440x850")
    if seed == "cancel":
        args += ("--qa-export-cancel-after-rows", "501")
    inst.start(extra_args=args)
    frame = inst.frame()
    ops.wait_connected(frame, f"127.0.0.1:{port}", timeout=40)
    _wait_list_loaded(inst)

    with ops.step("export_from_the_real_mariadb_table"):
        if entry == "csv":
            row = ops.find_row(frame, name, "表", timeout=15)
            label = A.find_one(row, role_in=("label",), name=name)
            A.mouse_click(label, count=2)
            A.wait_enabled(button(frame, "导出"), 15, "MariaDB 表数据页已加载")
        if seed == "cancel_in_flight":
            # Hold a native lock only after the data tab or tree is open.
            locker = subprocess.Popen([*cli, "--unbuffered", f"--database={DATABASE}"],
                                      stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
            try:
                locker.stdin.write(f"LOCK TABLES {name} WRITE; SELECT 'locked';\n")
                locker.stdin.flush()
                assert locker.stdout.readline().strip() == "locked"
                target = confirm_whole_export(inst, frame, name, entry)
                A.wait_until(lambda: native(
                    "SELECT ID FROM information_schema.PROCESSLIST "
                    "WHERE USER = 'q1_export_gui' AND STATE = 'Waiting for table metadata lock'"
                ).strip(), 8, "导出正在等待自己的元数据锁")
                progress = A.wait_dialog(inst.app,
                                         "正在转储表…" if entry == "tree" else "正在导出整张表为 CSV…")
                A.click(button(progress, "取消"))
                result = A.wait_dialog(inst.app, "已取消导出", timeout=12)
                A.click(button(result, "关闭"))
                ops.expect(not target.exists(), "取消未发布旧会话的目标文件")
            finally:
                locker.stdin.close()
                locker.wait(timeout=10)

            if entry == "tree":
                A.wait_until(lambda: "整表导出结束后，浏览会话" in inst.log_text(),
                             12, "树移除了旧会话的精确绑定")
                nav = A.find_one(frame, role_in=("grouping",), name="导航")
                connection = ops.find_row(nav, "127.0.0.1", timeout=12)
                label = A.find_one(connection, role_in=("label",), name_contains="127.0.0.1")
                menu = ops.click_tree_until(lambda: label,
                    lambda: next((menu for menu in A.query(frame, role_in=("menu",))
                                  if "ctx.connect-saved" in A.action_names(menu)), None),
                    button=3, what="已作废的浏览连接可以重新连接")
                A.window_action(menu, "ctx.connect-saved")
                ops.wait_connected(frame, f"127.0.0.1:{port}", timeout=40)
                # A reconnected tree may need its catalog and table group expanded again.
                if not ops.find_row(frame, name, "表"):
                    database = ops.find_row(frame, exact_name=DATABASE, timeout=15)
                    ops.expand_tree_row(database)
                    ops.expand_tree_row(ops.find_row(frame, exact_name="Tables", timeout=15))
            else:
                A.find_one(frame, role_in=("label",), name_contains="已断开 · 已加载", timeout=12)
                row = ops.find_row(frame, name, "表", timeout=15)
                label = A.find_one(row, role_in=("label",), name=name)
                ops.click_tree_until(lambda: label,
                    lambda: "sensitive" in A.states(button(frame, "开始事务")),
                    count=2, what="重新激活表标签，通过新会话加载数据")
            target = confirm_whole_export(inst, frame, name, entry)
            seed = "keyed"
        else:
            target = confirm_whole_export(inst, frame, name, entry)

    with ops.step("verify_native_file_and_terminal_state"):
        dialogs = {"keyed": "导出完成", "no_key": "导出失败", "cancel": "已取消导出"}
        dialog = A.wait_dialog(inst.app, dialogs[seed], timeout=20)
        if seed != "keyed":
            reason = "主键" if seed == "no_key" else "501"
            A.find_one(dialog, role_in=("label",), name_contains=reason, timeout=10)
            ops.expect(not target.exists() and not list(inst.home.glob("*.sqarvo-tmp")),
                       "拒绝或取消后均无目标与临时文件")
        else:
            if entry == "csv":
                with target.open(encoding="utf-8-sig", newline="") as stream:
                    reader = csv.reader(stream)
                    assert next(reader) == ["id", "payload"]
                    actual = [(int(i), value) for i, value in reader]
            else:
                native(f"CREATE DATABASE IF NOT EXISTS `{replay}`")
                native(target.read_text(), replay)
                actual = [(int(i), value) for i, value in
                          (line.split("\t") for line in native(f"SELECT * FROM {name} ORDER BY id", replay).splitlines())]
            ops.expect(actual == expected, "独立读回三页的全部 MariaDB 行", len(actual))
