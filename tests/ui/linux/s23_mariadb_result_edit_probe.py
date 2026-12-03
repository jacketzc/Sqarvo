"""Opt-in S23 probe for the disposable native MariaDB fixture on loopback."""

import json
import os
from pathlib import Path
import subprocess

import adapter as A
import ops
from ops import expect, step
from test_22_data_page_grid import row_cell
from test_24_data_page_editing import entry
from test_28_sql_workspace_layout import PROBE, _record, _rpc, _wait_first_batch
from test_36_sql_result_editing import _button, _confirm_apply, _grid, _writes


CATALOG = "sqarvo_s23"
TABLE = "s23_product_rows"
WRITER_PASSWORD = "SQARVO_S23_MARIADB_WRITER_PASSWORD"
NATIVE_CLIENT = Path(
    "/tmp/sqarvo-s17-baseline.wW1LHjGG/mariadb/native/usr/bin/mariadb"
)


def _fixture(marker):
    marker = Path(marker)
    directory = Path(marker.read_text(encoding="utf-8").strip()).resolve()
    if (directory.parent != Path("/tmp")
            or not directory.name.startswith("sqarvo-s23-mariadb.")
            or directory.stat().st_uid != os.getuid()
            or directory.stat().st_mode & 0o077):
        raise RuntimeError("The disposable S23 MariaDB fixture is unavailable")
    socket = directory / "server.sock"
    credentials = directory / "fixture.env"
    if not socket.is_socket() or credentials.stat().st_mode & 0o077:
        raise RuntimeError("The disposable S23 MariaDB fixture is incomplete")
    config = dict(line.split("=", 1) for line in credentials.read_text(encoding="utf-8").splitlines())
    port = int(config["SQARVO_S23_MARIADB_PORT"])
    admin = (socket, config.get("SQARVO_S23_MARIADB_ADMIN_USER", "root"))
    return admin, port, config[WRITER_PASSWORD]


def _admin(connection, sql):
    socket, username = connection
    result = subprocess.run(
        [str(NATIVE_CLIENT), "--no-defaults", "--protocol=SOCKET", f"--socket={socket}",
         f"--user={username}", "--batch", "--skip-column-names", CATALOG],
        input=sql,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=6,
        check=False,
    )
    if result.returncode:
        raise RuntimeError(f"Synthetic MariaDB fixture operation failed ({result.returncode})")
    return result.stdout.strip()


def _reader_name(connection):
    return _admin(connection, f"SELECT name FROM {TABLE} WHERE id=1;")


def _stage_varchar(frame, grid, previous, updated):
    A.mouse_click(row_cell(grid, previous), count=2)
    field = entry(frame)
    expect(A.text_value(field) == previous, "原生格内编辑器保留初始值")
    A.set_text(field, updated)
    A.press_keys("Return")
    row_cell(grid, updated)


def test_mariadb_first_batch_apply_and_revoked_write(ui_instance, monkeypatch, request):
    """data_page.query_edit, tabs.query.results.grid, status_bar.row1.ops.apply."""
    connection, port, password = _fixture(request.config.getoption("--s23-mariadb-fixture-marker"))
    expect(_admin(connection, "SELECT @@bind_address, @@port;") == f"127.0.0.1\t{port}",
           "确认真实合成 MariaDB 只监听约定回环端口")
    _admin(connection, f"""
        DROP TABLE IF EXISTS {TABLE};
        CREATE TABLE {TABLE} (
          id INT NOT NULL PRIMARY KEY, name VARCHAR(64) NOT NULL
        ) ENGINE=InnoDB;
        INSERT INTO {TABLE} SELECT seq, CONCAT('maria-', seq) FROM seq_1_to_2500;
        GRANT UPDATE ON {CATALOG}.{TABLE} TO 's23_writer'@'127.0.0.1';
    """)
    expect(_admin(connection, f"SELECT COUNT(*) FROM {TABLE};") == "2500", "准备 2500 条记录")
    monkeypatch.setenv(WRITER_PASSWORD, password)
    inst = ui_instance("s23_mariadb")
    profile = inst.home / "profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": port,
        "username": "s23_writer", "database": CATALOG, "tls_mode": "disabled",
    }), encoding="utf-8")
    inst.start(extra_args=(
        "--qa-profile", str(profile), "--qa-password-env", WRITER_PASSWORD,
        "--lang", "zh", "--window-size", "1440x800", PROBE,
    ))
    frame = inst.frame()
    ops.wait_connected(frame, f"127.0.0.1:{port}", timeout=35)
    page = ops.open_sql_page(frame)
    A.find_one(frame, role_in=("label",), name=f"MariaDB · {CATALOG}", timeout=12)

    with step("mariadb_stage_on_first_batch"):
        ops.write_sql(page, f"SELECT id, name FROM {TABLE}")
        offset = len(inst.log_text())
        ops.execute_sql(page)
        batch = _wait_first_batch(inst, offset, more=True)
        expect("首批到达：500 行" in batch, "首批正好 500 行", batch)
        A.wait_until(lambda: f"结果可编辑：表 {TABLE}" in inst.log_text(), 12, "首批已可编辑")
        grid = _grid(page)
        before = len(_rpc(inst))
        writes = _writes(inst)
        _stage_varchar(frame, grid, "maria-1", "maria-s23-applied")
        expect(_writes(inst) == writes and _reader_name(connection) == "maria-1",
               "独立连接确认首批暂存前后数据库值一致")
        expect("FetchBatch" not in _rpc(inst), "首批编辑无需续拉")

    with step("mariadb_confirm_close_then_apply"):
        _confirm_apply(inst, frame, accept=False)
        row_cell(grid, "maria-s23-applied")
        expect(_writes(inst) == writes and "Close" not in _rpc(inst)[before:],
               "取消确认不停止读取也不写入")
        _confirm_apply(inst, frame, accept=True)
        A.wait_until(lambda: _reader_name(connection) == "maria-s23-applied", 15, "独立 MariaDB 回读已写入值")
        ordered = _rpc(inst)[before:]
        write = next(method for method in ordered if method in ("SubmitTableChanges", "ApplyRowChanges"))
        expect("Close" in ordered and ordered.index("Close") < ordered.index(write),
               "真实关闭路径先于唯一写入", ordered)
        expect(_writes(inst) == writes + 1, "应用只发送一次写入")
        A.wait_until(lambda: "sensitive" not in A.states(_button(frame, "应用：提交所有脏行的变更")),
                     10, "确认成功后清理草稿")
        _record(inst, "mariadb_commit_readback", configured_rows=2500, initial_rows=500,
                rpcs=ordered, independent_value=_reader_name(connection))

    with step("mariadb_revoke_after_loading_preserves_local_draft"):
        ops.write_sql(page, f"SELECT id, name FROM {TABLE} WHERE id=1")
        offset = len(inst.log_text())
        ops.execute_sql(page)
        _wait_first_batch(inst, offset, more=False)
        grid = _grid(page)
        A.wait_until(lambda: f"结果可编辑：表 {TABLE}" in inst.log_text()[offset:], 12, "新结果身份及权限快照已确认")
        _admin(connection, f"REVOKE UPDATE ON {CATALOG}.{TABLE} FROM 's23_writer'@'127.0.0.1';")
        writes = _writes(inst)
        _stage_varchar(frame, grid, "maria-s23-applied", "maria-s23-denied")
        expect(_writes(inst) == writes, "外部撤权后仍可本地暂存且暂存零写入")
        A.click(_button(frame, "应用：提交所有脏行的变更"))
        A.find_one(page, role_in=("label",), name_contains="mariadb.permission_denied", timeout=15)
        row_cell(grid, "maria-s23-denied")
        expect(_writes(inst) == writes + 1 and _reader_name(connection) == "maria-s23-applied",
               "MariaDB 拒绝写入，独立回读保持已确认值")
        _record(inst, "mariadb_revoked_write", returned_code="mariadb.permission_denied",
                independent_value=_reader_name(connection), draft="maria-s23-denied")
