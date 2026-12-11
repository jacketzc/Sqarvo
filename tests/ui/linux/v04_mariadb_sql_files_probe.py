"""Replay a Sqarvo MariaDB dump through its native Run SQL File command."""

import json
from pathlib import Path
import subprocess

import adapter as A
import ops
import pytest
from test_15_refresh_regressions import _wait_list_loaded
from test_21_data_page_top_toolbar import button, wait_export_confirmation
from test_47_whole_table_export import confirm_whole_export
from test_49_sql_files import RUN, choose_sql_file, current_query, start_from_catalog, wait_messages

SOURCE = "sqarvo_v04_source"
TARGET = "sqarvo_v04_restore"
EPHEMERAL = "sqarvo_v04_ephemeral"


@pytest.mark.parametrize("scenario", ["restore", "call_error", "wide_results", "cancel", "lost_reply", "target_removed"])
def test_run_mariadb_file(ui_instance, request, monkeypatch, scenario):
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
    if scenario == "restore":
        assert native("SHOW TABLES LIKE 'export_sample'", TARGET) == ""

    inst = ui_instance("mariav04")
    profile = inst.home / "maria-v04.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": port,
        "username": "v04_fixture", "database": SOURCE, "tls_mode": "disabled",
    }))
    monkeypatch.setenv("SQARVO_V04_FIXTURE_PASSWORD", "v04_synthetic_fixture_only")
    if scenario == "lost_reply":
        monkeypatch.setenv("SQARVO_QA_DROP_SUCCESS_REPLY", "Execute")
    inst.start(extra_args=(
        "--qa-profile", str(profile), "--qa-password-env", "SQARVO_V04_FIXTURE_PASSWORD",
        "--qa-tree-expand", SOURCE, "--qa-tree-select-group", "tables",
        "--lang", "zh", "--window-size", "1440x850",
    ))
    frame = inst.frame()
    ops.wait_connected(frame, f"127.0.0.1:{port}", timeout=40)
    _wait_list_loaded(inst)
    if scenario == "restore":
        script = confirm_whole_export(inst, frame, "export_sample", "tree")
        A.click(button(A.wait_dialog(inst.app, "导出完成", timeout=30), "关闭"))
    else:
        script = inst.home / f"{scenario}.sql"
        if scenario == "call_error":
            script.write_text(
                "CALL v04_result_sets(); INSERT INTO settlement_probe VALUES (1); "
                "INSERT INTO v04_missing_table VALUES (2); "
                "INSERT INTO settlement_probe VALUES (3);", encoding="utf-8")
        elif scenario == "cancel":
            script.write_text(
                "INSERT INTO settlement_probe VALUES (6); SELECT SLEEP(60); "
                "INSERT INTO settlement_probe VALUES (7);", encoding="utf-8")
        elif scenario in ("lost_reply", "target_removed"):
            row_id = 8 if scenario == "lost_reply" else 9
            script.write_text(f"INSERT INTO settlement_probe VALUES ({row_id});", encoding="utf-8")
        else:
            script.write_text(
                "SELECT REPEAT('a', 65536) FROM seq_1_to_768; "
                "SELECT REPEAT('b', 65536) FROM seq_1_to_768; "
                "START TRANSACTION; INSERT INTO settlement_probe VALUES (4); ROLLBACK; "
                "START TRANSACTION; INSERT INTO settlement_probe VALUES (5); COMMIT;",
                encoding="utf-8")

    target = EPHEMERAL if scenario == "target_removed" else TARGET
    start_from_catalog(frame, target)
    choose_sql_file(inst, RUN, script)
    confirm = wait_export_confirmation(inst, "运行 SQL 文件？")
    A.find_one(confirm, role_in=("label",), name_contains=target, timeout=10)
    if scenario == "target_removed":
        native(f"DROP DATABASE {EPHEMERAL}", SOURCE)
    A.click(button(confirm, "运行"))
    query = A.wait_until(lambda: current_query(frame), 15, "MariaDB 恢复查询标签")
    if scenario == "target_removed":
        wait_messages(query, "SQL 文件未运行")
        ops.expect("[db-rpc] ExecuteQuery" not in inst.log_text(), "失效目标阻止下发脚本")
        ops.expect(native("SELECT COUNT(*) FROM settlement_probe WHERE id=9", TARGET).strip() == "0",
                   "失去已确认目标时没有回落到其他库")
    elif scenario == "cancel":
        A.wait_until(lambda: "SLEEP" in native(
            "SELECT INFO FROM information_schema.PROCESSLIST WHERE USER='v04_fixture' "
            "AND COMMAND='Query' AND STATE='User sleep'", TARGET),
            10, "MariaDB 正在执行文件中的可中断语句")
        A.window_action(frame, "win.cancel")
        wait_messages(query, "无法确认实际执行范围")
        A.wait_until(lambda: "会话已释放" in inst.log_text(), 10, "专用执行会话已释放")
        ops.expect(native("SELECT id FROM settlement_probe WHERE id IN (6,7)", TARGET).strip() == "6",
                   "取消保留已提交前缀并阻止后续写入")
    elif scenario == "lost_reply":
        note = wait_messages(query, "无法确认实际执行范围")
        ops.expect("SQL 文件执行结束" not in note, "写入回执丢失不报告成功")
        ops.expect(native("SELECT COUNT(*) FROM settlement_probe WHERE id=8", TARGET).strip() == "1",
                   "独立回读确认数据库接受了唯一一次写入")
        ops.expect(inst.log_text().count("[db-rpc] ExecuteQuery") == 1, "意图不确定时不重放")
    elif scenario == "call_error":
        note = wait_messages(query, "无法确认实际执行范围")
        ops.expect("SQL 文件执行结束" not in note and "SQL 执行失败" in note,
                   "CALL 的协议结果不掩盖后续语句失败")
        ops.expect(native("SELECT id FROM settlement_probe WHERE id IN (1,3)", TARGET).strip() == "1",
                   "CALL 后的有效写入保留，错误后的写入没有执行")
    else:
        note = wait_messages(query, "SQL 文件执行结束")
        ops.expect("已收到" not in note, "消息不把协议结果数当作成功语句数")
        if scenario == "restore":
            ops.expect(native("SELECT id, HEX(payload) FROM export_sample ORDER BY id", TARGET) == original,
                       "独立连接读回 MariaDB 自身导出的全部数据")
        else:
            ops.expect(native("SELECT id FROM settlement_probe WHERE id IN (4,5)", TARGET).strip() == "5",
                       "宽结果排空后，脚本事务按原生 COMMIT 和 ROLLBACK 执行")
