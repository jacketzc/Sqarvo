"""Native reply-loss probes for Q1.2 and G17.10 on a dedicated MariaDB fixture."""

from contextlib import contextmanager
import json
import os
from pathlib import Path
import socket
import subprocess
import sys

import pytest

import adapter as A
import ops
from ops import expect, step
from test_19_workspace_tabs import cancel_close
from test_21_data_page_top_toolbar import button, rpc_count
from test_22_data_page_grid import row_cell
from test_28_sql_workspace_layout import _record
from test_47_global_status import QUERY, close_summary, open_summary
from test_48_dispatch_settlement import EXECUTE_UNKNOWN, WRITE_UNKNOWN

pytestmark = pytest.mark.sql
PROXY = Path(__file__).resolve().parents[2] / "integration" / "mcp_mariadb_terminal_proxy.py"
DATABASE = "q1_dispatch"


@pytest.fixture
def native_fixture(request):
    path = Path(request.config.getoption("--s27-mariadb-fixture"))
    if not path.is_file():
        pytest.skip("BLOCKED: Q1 dedicated MariaDB fixture JSON is unavailable")
    fixture = json.loads(path.read_text())
    command = [fixture["client"], "--no-defaults", "--skip-ssl", f"--socket={fixture['socket']}",
               "--batch", "--skip-column-names"]

    def native(sql):
        return subprocess.check_output([*command, "-e", sql], text=True, timeout=8).strip()

    assert native("SELECT @@bind_address, @@port") == f"127.0.0.1\t{fixture['port']}"
    assert native("SELECT marker FROM q1_dispatch.fixture_identity") == "q1_dispatch_only"
    return fixture["port"], native, fixture.get("insert_error_code", "mariadb.transaction_lost")


@contextmanager
def reply_proxy(inst, upstream_port, *mode):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    log = Path(os.environ["SQARVO_UI_ARTIFACTS"]) / f"{inst.tag}-native-proxy.log"
    with log.open("w") as output:
        process = subprocess.Popen(
            [sys.executable, str(PROXY), *mode, "--upstream-port", str(upstream_port),
             "--listen-port", str(port)],
            stdout=output, stderr=subprocess.STDOUT,
        )
        try:
            def ready():
                assert process.poll() is None, log.read_text()
                with socket.socket() as check:
                    check.settimeout(0.2)
                    return check.connect_ex(("127.0.0.1", port)) == 0

            A.wait_until(ready, 8, "dedicated MariaDB reply proxy is listening")
            yield process, port, log
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=5)


def connect(inst, monkeypatch, port, *extra_args):
    profile = inst.home / "native-profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": port,
        "username": "q1_dispatch_writer", "database": DATABASE, "tls_mode": "disabled",
    }))
    monkeypatch.setenv("SQARVO_Q1_DISPATCH_PASSWORD", "q1_synthetic_dispatch_only")
    inst.start(extra_args=("--lang", "zh", "--qa-profile", str(profile), "--qa-password-env",
                           "SQARVO_Q1_DISPATCH_PASSWORD", *extra_args))
    frame = inst.frame()
    ops.wait_connected(frame, f"127.0.0.1:{port}", timeout=40)
    return frame


def test_native_insert_commit_reply_loss_freezes_single_row_draft(
    native_fixture, ui_instance, monkeypatch,
):
    """status_bar.row1.ops.apply, data_page.toolbar.status_cluster, tabs.close_dialog."""
    upstream_port, native, expected_tag = native_fixture
    assert native("SELECT COUNT(*) FROM q1_dispatch.insert_receipt") == "0"
    inst = ui_instance("q1_native_insert")
    with reply_proxy(inst, upstream_port) as (proxy, port, trace):
        frame = connect(inst, monkeypatch, port, "--qa-tree-expand", DATABASE,
                        "--qa-tree-expand", DATABASE, "--qa-tree-activate", "insert_receipt")
        add = A.find_one(frame, role_in=("button",), name="新增行：在当前表末尾新增一行", timeout=30)
        apply = button(frame, "应用更改")
        with step("commit_ack_withheld_on_the_native_connection"):
            A.wait_enabled(add, 10)
            A.click(add)
            row_cell(frame, "+")
            A.wait_enabled(apply, 10)
            A.click(apply)
            ack = "withheld COMMIT server OK"
            A.wait_until(lambda: ack in trace.read_text(), 8, "real native COMMIT OK withheld")
            # The existing fixture holds the reply. Closing this dedicated proxy now
            # makes the pending commit and cleanup fail on the lost connection.
            proxy.terminate()
            proxy.wait(timeout=5)
            rows = native("SELECT id, note FROM q1_dispatch.insert_receipt ORDER BY id")
            expect(rows == "1\tcommitted-once", "independent native reader sees the first commit", rows)
            _record(inst, "native_insert_commit", native_ack=ack, rows=rows.splitlines())

        with step("tagged_insert_error_freezes_draft_and_blocks_retry"):
            A.wait_until(lambda: f"[{expected_tag}]" in inst.log_text(), 8,
                         f"desktop received the actual {expected_tag} reply")
            A.find_one(frame, role_in=("label",), name_contains=WRITE_UNKNOWN, timeout=8)
            row_cell(frame, "+")
            expect("sensitive" not in A.states(apply), "unknown write disables Apply")
            expect("sensitive" not in A.states(add), "unknown write disables Add Row")
            expect("sensitive" not in A.states(button(frame, "开始事务")),
                   "unknown write disables Begin Transaction")
            expect("sensitive" not in A.states(button(frame, "刷新当前页")),
                   "refresh cannot replace the unsettled draft")
            A.press_keys("Control_L", "w")
            dialog = A.wait_dialog(inst.app, "关闭标签？")
            expect(any(WRITE_UNKNOWN in text for text in ops.labels(dialog)),
                   "the close dialog explains why the draft cannot be saved")
            expect(not A.query(dialog, role_in=("button",), name_contains="保存"),
                   "the close path cannot save the unsettled draft")
            cancel_close(inst)
            ops.click_tree_until(
                lambda: row_cell(frame, "+"),
                lambda: "focused" in A.states(row_cell(frame, "+").get_parent()),
                what="NEW row has grid focus before Ctrl+S",
            )
            browse_calls = rpc_count(inst, "BrowseTable")
            A.press_keys("Control_L", "s")
            A.press_keys("F5")
            row_cell(frame, "+")
            rows = native("SELECT id, note FROM q1_dispatch.insert_receipt ORDER BY id")
            calls = rpc_count(inst, "InsertRows")
            expect(calls == 1 and rows == "1\tcommitted-once",
                   "retry attempts leave one request and one committed row", (calls, rows))
            expect(rpc_count(inst, "BrowseTable") == browse_calls,
                   "the refresh shortcut does not replace the unsettled draft")
            _record(inst, "native_insert_retry_blocked", error_code=expected_tag,
                    insert_requests=calls, rows=rows.splitlines())


def test_native_execute_tagged_reply_loss_keeps_only_dispatch_summary(
    native_fixture, ui_instance, monkeypatch,
):
    """G17.10: tabs.query.actions, tabs.query.state, tabs.query.results,
    tabs.query.results.message, status_bar.row2.sql.
    """
    upstream_port, native, _ = native_fixture
    assert native("SHOW TABLES IN q1_dispatch LIKE 'ddl_ack_unknown'") == ""
    inst = ui_instance("q1_native_execute")
    with reply_proxy(inst, upstream_port, "--ddl") as (_, port, trace):
        frame = connect(inst, monkeypatch, port)
        page = ops.open_sql_page(frame)
        run = button(page, "执行全文")
        with step("definitive_server_rejection_leaves_execute_available"):
            ops.write_sql(page, "SELECT * FROM q1_missing_fixture_table;")
            ops.execute_sql(page)
            A.wait_until(lambda: "mariadb.object_not_found" in ops.messages_log_text(page), 10,
                         "native missing object remains a definitive error")
            A.wait_enabled(run, 10)

        with step("dispatched_execute_loses_its_real_native_acknowledgment"):
            sql = "CREATE TABLE `q1_dispatch`.`ddl_ack_unknown` (id INT PRIMARY KEY) ENGINE=InnoDB;"
            ops.write_sql(page, sql)
            ops.execute_sql(page)
            ack = "withheld DDL server OK"
            A.wait_until(lambda: ack in trace.read_text(), 8, "real native DDL OK withheld")
            expect(native("SHOW TABLES IN q1_dispatch LIKE 'ddl_ack_unknown'") == "ddl_ack_unknown",
                   "independent native reader sees the executed DDL")
            A.wait_until(lambda: "[mariadb.connection_failed]" in inst.log_text(), 8,
                         "desktop received the actual downstream connection tag")
            A.find_one(page, role_in=("label",), name=EXECUTE_UNKNOWN, timeout=8)
            message = ops.messages_log_text(page)
            expect(not ops.data_rows(page) and "执行结论尚未确认" in message
                   and "> OK" not in message and "Affected rows" not in message,
                   "no successful result or bogus affected-row count", message)
            popup, actual = open_summary(frame, QUERY)
            expect(actual == sql, "summary preserves the current dispatch", actual)
            close_summary(frame, popup, QUERY)
            expect("sensitive" not in A.states(run), "unconfirmed session cannot execute again")
            A.press_keys("Control_L", "Return")
            calls = rpc_count(inst, "Execute")
            expect(calls == 2 and trace.read_text().count(ack) == 1,
                   "one definite rejection plus one unconfirmed Execute, with no rerun", calls)
            _record(inst, "native_execute_unknown", execute_requests=calls, native_ack=ack,
                    summary=actual, displayed_rows=ops.data_rows(page))
