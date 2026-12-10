"""Positive SQLite late-create proof recovery with the isolated Debug backend."""

from contextlib import closing
import json
from pathlib import Path
import sqlite3

import adapter as A
import pytest
from ops import expect, step
from test_15_refresh_regressions import _objects_page
from test_28_sql_workspace_layout import _record
from test_40_table_design import button
from test_44_schema_designer import _preview
from test_45_view_design import start_views, view_query, view_workspace

pytestmark = pytest.mark.sql


def test_confirmed_sqlite_create_promotes_with_late_original_proof(ui_instance, monkeypatch):
    """view_design.workspace, table_design.save: confirmed CREATE recovers on its original session."""
    monkeypatch.setenv("SQARVO_QA_SCHEMA_EARLY_RECEIPT", "1")
    inst = start_views(ui_instance, "q2_sqlite_late_proof")
    frame = inst.frame()
    target = "q2_late_create"
    journal_path = Path(inst.env["XDG_DATA_HOME"]) / "sqarvo/schema/operations.sqlite"

    def journal_record():
        try:
            with closing(sqlite3.connect(f"{journal_path.as_uri()}?mode=ro", uri=True)) as db:
                row = db.execute("SELECT body FROM operation ORDER BY serial DESC LIMIT 1").fetchone()
                return json.loads(row[0]) if row else None
        except sqlite3.OperationalError:
            return None

    def submitted():
        record = journal_record()
        return record and record["steps"][0]["state"] == "Unconfirmed"

    def confirmed():
        record = journal_record()
        return record if record and record["state"] == "Succeeded" else None

    with step("prepare_create_and_hold_native_execution"):
        A.click(button(_objects_page(frame), "新建视图"))
        page = view_workspace(frame)
        editor = view_query(page)
        A.wait_until(lambda: "editable" in A.states(editor), 15, "视图查询可编辑")
        name = A.find_one(page, role_in=("entry", "text"), name="视图名称")
        A.set_text(name, target)
        A.set_text(editor, "SELECT id AS visible_id FROM widgets")
        A.click(button(page, "保存"))
        confirm = button(_preview(inst), "确认执行")
        offset = len(inst.log_text())

    with closing(sqlite3.connect(inst.db, isolation_level=None, timeout=0.25)) as native:
        with step("designer_receives_confirmed_create_without_proof"):
            sequence = native.execute("PRAGMA schema_version").fetchone()[0]
            native.execute("BEGIN IMMEDIATE")
            A.click(confirm)
            A.wait_until(submitted, 4, "结构操作已持久记录并等待原生写锁")
            with closing(sqlite3.connect(journal_path, isolation_level=None)) as journal:
                # Park settlement after the real CREATE so an EXCLUSIVE readback
                # barrier can be acquired before releasing the journal writer.
                journal.execute("BEGIN IMMEDIATE")
                native.execute("ROLLBACK")
                A.wait_until(
                    lambda: native.execute("SELECT sql FROM sqlite_schema WHERE name = ?", (target,)).fetchone(),
                    1, "独立连接读到已提交的 CREATE")
                native.execute("BEGIN EXCLUSIVE")
                journal.execute("ROLLBACK")

            early = A.wait_until(confirmed, 2, "持久回执已确认成功")
            expect(early["steps"][0]["state"] == "Confirmed" and not early.get("readback"),
                   "首份成功回执尚无回读凭据", early)
            # The designer starts this snapshot only after handling a terminal
            # receipt and attempting to fetch its proof.
            A.wait_until(lambda: "[db-rpc] ReadSnapshot" in inst.log_text()[offset:],
                         2, "设计器接到已确认回执并开始结构回读")
            expect("[db-rpc] GetOperation" in inst.log_text()[offset:],
                   "设计器尝试读取原操作")
            expect(not A.query(frame, role_in=("page tab",), name=f"{target} · 设计"),
                   "凭据尚未发布时草稿仍未绑定")
            expect(not confirmed().get("readback"), "设计器已接收回执时仍未发布凭据")
            _record(inst, "confirmed_without_proof", operation_id=early["id"], session_id=early["session"],
                    state=early["state"], step_state=early["steps"][0]["state"], proof=False,
                    has_formal_tab=False)
            before_recovery = inst.log_text()[offset:].count("[db-rpc] GetOperation")
            native.execute("ROLLBACK")

        with step("late_original_proof_promotes_without_another_apply"):
            A.find_one(frame, role_in=("page tab",), name=f"{target} · 设计", timeout=15)
            A.find_one(page, role_in=("label",), name_contains="保存成功", timeout=10)
            late = confirmed()
            expect((late["id"], late["session"]) == (early["id"], early["session"]),
                   "迟到凭据属于同一操作和原会话")
            expect(late["readback"][0]["target"]["name"] == target
                   and bool(late["readback"][0].get("creation_evidence")),
                   "同一操作随后发布了目标视图的创建凭据")
            sql_requests = inst.log_text()[offset:]
            expect(sql_requests.count("[db-rpc] GetOperation") > before_recovery,
                   "恢复实际再次查询原操作")
            expect(inst.log_text().count("[db-rpc] ApplyPlan") == 1, "全程只派发一次 ApplyPlan")
            expect(native.execute("PRAGMA schema_version").fetchone()[0] == sequence + 1,
                   "SQLite 仅执行一次结构变更")
            expect(native.execute("SELECT visible_id FROM q2_late_create ORDER BY visible_id").fetchall()
                   == [(1,), (2,), (3,)], "独立连接查询新视图的真实数据")
            expect("editable" not in A.states(name), "正式设计标签采用只读视图名称")
            _record(inst, "promotion_after_late_proof", operation_id=late["id"], session_id=late["session"],
                    proof=True, has_formal_tab=True, apply_dispatches=1,
                    get_operation_calls=sql_requests.count("[db-rpc] GetOperation"))
