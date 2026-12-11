"""隔离 X11 中验证主动断开菜单及正常退出的会话回收。"""
import json
from pathlib import Path
import re
import signal

import pytest

import adapter as A
import ops
from conftest import UiInstance
from ops import expect, step
from test_10_layout import _backend_pidfd

pytestmark = pytest.mark.smoke


def test_window_close_disposes_session():
    """已连接实例经「关闭」按钮退出：清理路径完整、重启后为未连接。

    注册表组件: shell.header, object_tree.tree.row.conn, startup。
    """
    inst = UiInstance("disc").start(autoconnect=True)
    reopened = None
    try:
        frame = inst.frame()
        ops.wait_connected(frame, "uitest.db", timeout=40)
        with step("close_window"):
            # 此按钮来自 GTK 原生窗口装饰，采用桌面会话的语言。
            close_btn = A.wait_until(
                lambda: next((button for button in A.query(frame, role_in=("button",))
                              if A.nm(button) in {"Close", "关闭"}), None),
                15, "原生窗口关闭按钮")
            A.click(close_btn)
        with step("clean_exit"):
            rc = inst.proc.wait(timeout=20)
            expect(rc == 0, "退出码 0（正常清理路径）", f"rc={rc}")
            inst.proc = None  # 已自行退出
        inst.stop()  # 只回收进程，保留隔离目录（连接配置要留给重启）

        # 重启（保留隔离配置目录）：连接已保存、但未自动连接。
        reopened = UiInstance("disc", fresh=False, db=False).start(autoconnect=False)
        frame = reopened.frame()
        with step("reopened_disconnected"):
            # 启动态连接行显示数据库文件路径；名称在 tooltip。按路径定位。
            row = A.wait_until(lambda: reopened_frame_has_row(frame), 30,
                               "重启后对象树仍列出保存的连接")
            texts = ops.tree_row_texts(row)
            expect("未连接" in texts, "重启后连接行显示未连接", texts)
    finally:
        if reopened is not None:
            reopened.dispose()
        inst.dispose()


def reopened_frame_has_row(frame):
    return ops.find_row(frame, "uitest.db")


def disconnect_confirmation(inst, frame, status, *, name="uitest.db"):
    row = ops.find_row(frame, status, exact_name=name, timeout=10)
    A.mouse_click(A.find_one(row, role_in=("label",), name=name), button=3)
    menu = A.wait_until(
        lambda: next((menu for menu in A.query(frame, role_in=("menu",))
                      if "ctx.edit-connection" in A.action_names(menu)), None),
        10, "资源右键菜单")
    actions = A.action_names(menu)
    expect("ctx.disconnect" in actions and "ctx.connect-saved" not in actions,
           "菜单提供断开原会话", actions)
    A.window_action(menu, "ctx.disconnect")
    return A.wait_dialog(inst.app, "断开连接？")


def test_menu_driven_active_disconnect(app_connected):
    """object_tree.ctx_menu.disconnect: 真实右键菜单和确认框关闭浏览会话。"""
    frame = app_connected.frame()
    dialog = disconnect_confirmation(app_connected, frame, "已连接")
    A.click(A.find_one(dialog, role_in=("button",), name="断开连接"))
    ops.find_row(frame, "uitest.db", "未连接", timeout=15)
    expect(ops.find_row(frame, "main") is None, "主动断开移除该会话的树层")
    with step("double_click_reconnects"):
        row = ops.find_row(frame, "uitest.db", "未连接", timeout=15)
        A.mouse_click(row, count=2)
        ops.wait_connected(frame, "uitest.db", timeout=20)


def test_disconnect_in_flight_disables_saved_connection(ui_instance):
    """object_tree.ctx_menu.connect_saved: 断开在途时禁用重连并说明原因。"""
    inst = ui_instance("disconnect_pending_menu").start(autoconnect=True, extra_args=("--lang", "zh"))
    frame = inst.wait_autoconnected()
    dialog = disconnect_confirmation(inst, frame, "已连接")
    endpoint = Path(inst.env["SQARVO_ENDPOINT_FILE"])
    pid = json.loads(endpoint.read_text(encoding="utf-8"))["pid"]
    connect_calls = inst.log_text().splitlines().count("[db-rpc] Connect")

    def disconnecting_label():
        row = ops.find_row(frame, "断开中", exact_name=inst.db.name)
        return A.find_one(row, role_in=("label",), name=inst.db.name) if row else None

    with step("disconnecting_menu_disables_connect_with_reason"):
        with _backend_pidfd(pid, inst.proc.pid) as backend:
            signal.pidfd_send_signal(backend, signal.SIGSTOP)
            try:
                A.click(A.find_one(dialog, role_in=("button",), name="断开连接"))
                menu = ops.click_tree_until(
                    disconnecting_label,
                    lambda: next((menu for menu in A.query(frame, role_in=("menu",))
                                  if "ctx.edit-connection" in A.action_names(menu)), None),
                    button=3, timeout=5, what="打开断开在途时的资源菜单",
                )
                expect("ctx.connect-saved" not in A.action_names(menu),
                       "断开在途时禁用重新连接动作")
                expect(A.description(menu) == "连接（使用已保存的凭据） · 断开中…",
                       "原生菜单的可访问描述说明断开中的禁用原因", A.description(menu))
                disabled, = [item for item in A.query(menu, role_in=("menu item",))
                             if "sensitive" not in A.states(item)]
                A.mouse_click(disabled, within=menu)
                A.press_keys("Escape")
            finally:
                signal.pidfd_send_signal(backend, signal.SIGCONT)
        ops.find_row(frame, "未连接", exact_name=inst.db.name, timeout=15)
        expect(inst.log_text().splitlines().count("[db-rpc] Connect") == connect_calls,
               "点击禁用的重连项未派发新连接")


def test_menu_disconnect_retries_original_browse_session_without_closing_tabs(ui_instance, monkeypatch):
    """object_tree.ctx_menu.disconnect, object_tree.tree.row.conn, tabs.query.editor."""
    monkeypatch.setenv("SQARVO_QA_DROP_SUCCESS_REPLY", "BrowseDisconnect")
    inst = ui_instance("disconnect_retry_keeps_sql").start(autoconnect=True)
    frame = inst.wait_autoconnected()
    page = ops.open_sql_page(frame)
    sql = "SELECT 'query-kept'"
    editor = ops.write_sql(page, sql)
    A.wait_enabled(A.find_one(page, role_in=("button",), name="执行全文"), 10)

    with step("cancel_and_retry_an_unconfirmed_ordinary_disconnect"):
        dialog = disconnect_confirmation(inst, frame, "已连接")
        A.click(A.find_one(dialog, role_in=("button",), name="断开连接"))
        ops.find_row(frame, "uitest.db", "断开未确认", timeout=10)
        expect("[qa.reply] suppressed successful BrowseDisconnect" in inst.log_text(),
               "真实断开成功，前端未收到回执")

        dialog = disconnect_confirmation(inst, frame, "断开未确认")
        A.find_one(dialog, role_in=("label",), name_contains="重试原浏览会话")
        A.click(A.find_one(dialog, role_in=("button",), name="取消"))
        A.wait_gone(lambda: A.find_dialog(inst.app, "断开连接？"), 8, "取消重试")
        expect(inst.log_text().count("断开浏览会话：") == 1, "取消不发出重试请求")

        dialog = disconnect_confirmation(inst, frame, "断开未确认")
        A.click(A.find_one(dialog, role_in=("button",), name="断开连接"))
        ops.find_row(frame, "uitest.db", "未连接", timeout=15)
        requests = re.findall(r"断开浏览会话：[^\n]*（连接 ([^，]+)，请求", inst.log_text())
        expect(len(requests) == 2 and requests[0] == requests[1],
               "重试仍关闭原浏览会话", requests)
        expect(A.text_value(editor) == sql, "保留 SQL 草稿和编辑器")
        expect(not A.find_dialog(inst.app, "编辑连接"), "普通断开没有进入档案编辑器")
        ops.execute_sql(page)
        A.find_one(page, role_in=("table cell",), name="query-kept", timeout=10)
