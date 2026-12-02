"""S23 release checks on synthetic SQLite and the native result grid."""

import json
from pathlib import Path
import signal

import pytest

import adapter as A
import ops
from ops import expect, step
from test_10_layout import _backend_pidfd
from test_22_data_page_grid import edit_value, row_cell
from test_28_sql_workspace_layout import _rpc, _snapshot, _wait_first_batch, _vertical_bar
from test_36_sql_result_editing import (
    _button, _confirm_apply, _grid, _read_name, _staged_stream, _writes, open_result,
)


pytestmark = pytest.mark.sql


def test_result_byte_limit_allows_guarded_write(ui_instance):
    """data_page.query_edit, tabs.query.results.grid, status_bar.row1.ops.apply."""
    inst, frame, page = open_result(
        ui_instance, "s23_byte_budget", extra_env={"SQARVO_RESULT_BYTES_LIMIT": "80000"}
    )
    ops.write_sql(page, "SELECT id, name, marker FROM s23_users ORDER BY id")
    ops.execute_sql(page)
    with step("edit_a_complete_row_after_automatic_budget_close"):
        A.wait_until(lambda: "Close" in _rpc(inst) and "达到客户端结果集上限" in inst.log_text(),
                     15, "字节上限自动停止")
        rows = int(_snapshot(inst)["rows"])
        expect(0 < rows < 500, "估算字节上限只接纳首批前缀", str(rows))
        grid = _grid(page)
        edit_value(frame, "name-1", "byte-budget-edited", editor_title="编辑 name", grid=grid)
        before = _writes(inst)
        expect(_read_name(inst) == ("name-1",), "未应用的本地值不写库")
        apply = _button(frame, "应用更改")
        A.wait_enabled(apply, 8, "触顶后的可靠行可应用")
        A.click(apply)
        A.wait_until(lambda: _read_name(inst) == ("byte-budget-edited",), 12,
                     "独立 SQLite 连接读到已提交值")
        expect(_writes(inst) == before + 1, "只在 Apply 发送一次写入")


def test_result_row_limit_allows_guarded_write(ui_instance):
    """data_page.query_edit, tabs.query.results.more, status_bar.row1.ops.apply."""
    inst, frame, page = open_result(ui_instance, "s23_row_budget", limit=550)
    ops.write_sql(page, "SELECT id, name, marker FROM s23_users ORDER BY id")
    offset = len(inst.log_text())
    ops.execute_sql(page)
    _wait_first_batch(inst, offset, more=True)
    grid = _grid(page)
    with step("apply_after_second_batch_reaches_550"):
        bar = _vertical_bar(grid.get_parent())
        A.Atspi.Value.set_current_value(bar, A.Atspi.Value.get_maximum_value(bar))
        A.wait_until(lambda: _snapshot(inst)["rows"] == "550" and "Close" in _rpc(inst),
                     12, "到 550 行并关闭读取")
        A.Atspi.Value.set_current_value(bar, 0)
        row_cell(grid, "name-1")
        edit_value(frame, "name-1", "row-budget-edited", editor_title="编辑 name", grid=grid)
        apply = _button(frame, "应用更改")
        A.wait_enabled(apply, 8, "行上限后的可靠行可应用")
        A.click(apply)
        A.wait_until(lambda: _read_name(inst) == ("row-budget-edited",), 12,
                     "独立 SQLite 连接读到已提交值")


def test_discard_confirmation_preserves_or_releases_query_draft(ui_instance):
    """data_page.query_edit, status_bar.row1.ops.discard.confirmation."""
    inst, frame, page = open_result(ui_instance, "s23_discard")
    ops.write_sql(page, "SELECT * FROM s23_users WHERE id=1")
    ops.execute_sql(page)
    grid = _grid(page)
    baseline = _writes(inst)
    edit_value(frame, "name-1", "local-discard", editor_title="编辑 name", grid=grid)
    with step("cancel_then_discard_local_changes"):
        discard = _button(frame, "放弃全部")
        for response, expected in (("取消", "local-discard"), ("放弃更改", "name-1")):
            A.wait_enabled(discard, 8, "草稿放弃入口可用")
            A.click(discard)
            dialog = A.wait_dialog(inst.app, "放弃全部本地更改？")
            A.click(_button(dialog, response))
            A.wait_gone(lambda: A.find_dialog(inst.app, "放弃全部本地更改？"), 8, "放弃提示已关闭")
            row_cell(grid, expected)
        expect(_writes(inst) == baseline and _read_name(inst) == ("name-1",),
               "放弃和取消都不会写库")

def test_apply_never_writes_after_actual_backend_disconnect(ui_instance):
    """data_page.query_edit, tabs.query.state, status_bar.row1.ops.apply."""
    inst, frame, _, grid = _staged_stream(ui_instance, "s23_disconnect")
    writes = _writes(inst)
    endpoint = Path(inst.env["SQARVO_ENDPOINT_FILE"])
    pid = json.loads(endpoint.read_text())["pid"]
    with step("disconnect_only_the_isolated_backend_during_apply"):
        bar = _vertical_bar(grid.get_parent())
        with _backend_pidfd(pid, inst.proc.pid) as backend:
            signal.pidfd_send_signal(backend, signal.SIGSTOP)
            try:
                A.Atspi.Value.set_current_value(bar, A.Atspi.Value.get_maximum_value(bar))
                A.wait_until(lambda: "FetchBatch" in _rpc(inst), 8, "续批在途")
                _confirm_apply(inst, frame, accept=True)
                signal.pidfd_send_signal(backend, signal.SIGTERM)
            finally:
                signal.pidfd_send_signal(backend, signal.SIGCONT)
        A.wait_until(lambda: "状态=Disconnected" in inst.log_text(), 20, "真实后端断连")
        A.Atspi.Value.set_current_value(bar, 0)
        row_cell(grid, "s23-applied")
        expect(_writes(inst) == writes and _read_name(inst) == ("name-1",),
               "断连时保留草稿，未发写入 RPC")
