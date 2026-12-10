"""S18 / A10.1–A10.5 in the actual GTK SQL workspace and SQLite companion."""

from contextlib import contextmanager
import json
import os
import re
import signal
import sqlite3
from pathlib import Path

import pytest
from gi.repository import Gio, GLib

import adapter as A
import ops
from ops import expect, step
from test_10_layout import _backend_pidfd, client_size, group, layout_button, pressed, resize

pytestmark = pytest.mark.sql

PROBE = "--qa-sql-layout-probe"
TIERS = (
    ("compact", (840, 600)),
    ("comfortable", (1050, 750)),
    ("large", (1260, 900)),
)
RESULTS = "结果视图页签"
CLOSE = "关闭结果区"
FOCUS_EDITOR = "专注编辑"
FOCUS_RESULTS = "专注结果"
RESTORE = "恢复分屏"
SQL = "SELECT id, name, qty FROM widgets ORDER BY id;"
LONG_SQL = (
    "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n < 1701) "
    "SELECT 's18-' || n AS value FROM seq;"
)
INT_KEYS = (
    "available", "position", "usable", "min", "max", "target", "writes", "width", "height",
    "selection_start", "selection_end", "caret", "surface_x", "surface_y",
)


def _snapshot(inst):
    offset = len(inst.log_text())
    app_id = inst.env["SQARVO_QA_APP_ID"]
    path = "/" + app_id.replace(".", "/")
    connection = Gio.bus_get_sync(Gio.BusType.SESSION)
    parameters = GLib.Variant("(sava{sv})", ("qa-sql-layout-probe", [], {}))
    connection.call_sync(app_id, path, "org.gtk.Actions", "Activate", parameters, None,
                         Gio.DBusCallFlags.NONE, 8000)

    def latest():
        lines = re.findall(r"^\[qa\.sql-layout\] (.+)$", inst.log_text()[offset:], re.M)
        return lines[-1] if lines else None

    line = A.wait_until(latest, 5, "snapshot of the active product SQL workspace")
    fields = dict(field.split("=", 1) for field in line.split() if "=" in field)
    for key in INT_KEYS:
        fields[key] = int(fields[key])
    fields["preferred"] = float(fields["preferred"])
    return fields


def _wait_state(inst, description, check=lambda _: True, **expected):
    actual = {}

    def match():
        nonlocal actual
        actual = _snapshot(inst)
        return (actual if all(actual.get(k) == v for k, v in expected.items()) and check(actual)
                else None)

    try:
        return A.wait_until(match, 8, description)
    except A.UIError as err:
        raise A.UIError(f"{err}; expected {expected}; read {actual}") from err


def _settled(state):
    return (state["usable"] > 0 and state["surface_x"] >= 0 and state["surface_y"] >= 0
            and state["position"] == state["target"])


def _selection(editor):
    if A.Atspi.Text.get_n_selections(editor) == 1:
        selected = A.Atspi.Text.get_selection(editor, 0)
        bounds = selected.start_offset, selected.end_offset
    else:
        bounds = None
    return bounds, A.Atspi.Text.get_caret_offset(editor)


def _visible(root, name, *roles):
    return next((node for node in A.query(root, name=name, role_in=roles or None)
                 if "showing" in A.states(node)), None)


def _control(root, name, *roles, wait=8):
    return A.wait_until(lambda: _visible(root, name, *roles), wait, f"可见控件 {name}")


def _change_mode(inst, page, command, mode, **expected):
    """Reach a mode through the same cycle the toolbar offers."""
    layout = _control(page, "查询布局", "button")
    snapshot = _snapshot(inst)
    for _ in range(3):
        current = snapshot["mode"]
        if current == mode:
            break
        next_mode, next_action = {
            "split": ("editor", FOCUS_EDITOR),
            "editor": ("results", FOCUS_RESULTS) if snapshot["available"] else ("split", RESTORE),
            "results": ("split", RESTORE),
        }[current]
        A.wait_until(lambda: next_action in A.description(layout), 8,
                     f"查询布局提示下一步「{next_action}」")
        A.mouse_click(layout)
        snapshot = _wait_state(inst, next_action, mode=next_mode)
    return _wait_state(inst, command, mode=mode, **expected)


def _close_button(page):
    return _control(page, CLOSE, "button")


def _focus_editor(editor):
    A.mouse_click(editor)
    A.wait_until(lambda: "focused" in A.states(editor), 8, "SQL 编辑器实际获得焦点")


def _rpc(inst):
    # GTK can write a warning between the Rust log prefix and the RPC name.
    warning = r"(?:\n\(sqarvo-desktop:\d+\): Gtk-WARNING [^\n]*\n)?"
    return tuple(re.findall(r"^\[qa\.rpc\] dispatch " + warning + r"(\w+)$",
                            inst.log_text(), re.M))


def _record(inst, label, **values):
    """Record the measured functional values in this runner's evidence directory."""
    artifact = Path(os.environ["SQARVO_UI_ARTIFACTS"]) / f"{inst.tag}.jsonl"
    with artifact.open("a", encoding="utf-8") as evidence:
        evidence.write(json.dumps({"step": label, **values}, ensure_ascii=False) + "\n")


def _point(state):
    expect(_settled(state), "live native split and settled position", state)
    return state["surface_x"], state["surface_y"]


def _assert_preference(state, preferred):
    target = max(state["min"], min(state["max"], round(preferred * state["usable"])))
    expect(abs(state["position"] - target) <= 1 and state["preferred"] == preferred,
           "native divider realizes the saved relative ratio within its current bounds", state)


def _drag(inst, before, fraction):
    change = round(before["usable"] * fraction) - before["position"]
    expect(change != 0, "different native drag target", before)
    with A.mouse_drag(start_surface=_point(before)) as move:
        move(offset=(0, change // 2))
        move(offset=(0, change))
        _wait_state(inst, "原生拖动在放开前更新分隔位置",
                    lambda now: now["position"] != before["position"], writes=before["writes"],
                    preferred=before["preferred"])
    after = _wait_state(inst, "真实鼠标释放保存一个新比例",
                        lambda now: _settled(now) and now["preferred"] != before["preferred"],
                        writes=before["writes"] + 1)
    _assert_preference(after, after["preferred"])
    return after


def _go_to(inst, frame, page, tab_id, **state):
    # These fixtures contain Objects and the two query tabs. Activate the
    # native window action so this also works during an outstanding pointer grab.
    index = ops.query_tab_names(frame).index(A.nm(page)) + 2
    A.window_action(frame, f"win.tab-{index}")
    return _wait_state(inst, f"活动标签为 {A.nm(page)}", tab=tab_id, **state)


def _open(inst, *, autoconnect=True, tier="compact", size=(1280, 800), constrained=False):
    args = [PROBE, "--tier", tier, "--lang", "zh", "--window-size", f"{size[0]}x{size[1]}"]
    if constrained:
        args.append("--qa-sql-layout-container")
    inst.start(autoconnect=autoconnect, extra_args=args)
    frame = inst.wait_autoconnected() if autoconnect else inst.frame()
    return frame, ops.open_sql_page(frame)


@contextmanager
def _paused_backend(inst):
    endpoint = Path(inst.env["SQARVO_ENDPOINT_FILE"])
    pid = json.loads(endpoint.read_text())["pid"]
    with _backend_pidfd(pid, inst.proc.pid) as backend:
        signal.pidfd_send_signal(backend, signal.SIGSTOP)
        try:
            yield
        finally:
            signal.pidfd_send_signal(backend, signal.SIGCONT)


def _cancel_dialog(inst, heading):
    dialog = A.wait_dialog(inst.app, heading)
    A.click(A.find_one(dialog, role_in=("button",), name="取消"))
    A.wait_gone(lambda: A.find_dialog(inst.app, heading), 8, "确认框已取消")


def _wait_first_batch(inst, offset, *, more):
    marker = f"has_more={str(more).lower()}"
    return A.wait_until(
        lambda: next((line for line in inst.log_text()[offset:].splitlines()
                      if "首批到达：" in line and marker in line), None),
        20, "实际 SQLite 首批数据显示",
    )


def test_sql_workspace_native_divider_and_tab_isolation(ui_instance):
    """tabs.query, tabs.query.splitter, tabs.query.layout: native input and isolated ratios."""
    inst = ui_instance("s18divide")
    frame, first = _open(inst, size=(1280, 620))
    ops.write_sql(first, "SELECT 'first-s18' AS v;")
    ops.execute_sql(first)
    A.find_one(first, role_in=("table cell",), name="first-s18", timeout=15)

    with step("default_real_pointer_and_double_click"):
        initial = _wait_state(inst, "默认四成编辑器分配", _settled, mode="split", writes=0)
        _assert_preference(initial, 0.4)
        changed = _drag(inst, initial, 0.62)
        before_reset_rpcs = _rpc(inst)
        editor = ops.editor(first)
        A.mouse_click_surface(_point(changed))
        A.mouse_click(editor, vertical_fraction=0.15)
        A.wait_until(lambda: "focused" in A.states(editor), 8, "中间点击进入实际编辑器")
        A.mouse_click_surface(_point(changed))
        _wait_state(inst, "编辑器中的普通点击打断把手双击序列", _settled,
                    preferred=changed["preferred"], writes=changed["writes"])
        A.mouse_click(editor, vertical_fraction=0.15)
        A.mouse_click_surface(_point(changed), count=2)
        reset = _wait_state(inst, "真实双击将用户偏好恢复到四成", _settled,
                            preferred=0.4, writes=changed["writes"] + 1)
        _assert_preference(reset, 0.4)
        expect(_rpc(inst) == before_reset_rpcs, "分隔双击零业务 RPC", _rpc(inst))
        _record(inst, "drag and double-click", before=initial["position"], dragged=changed["position"],
                released_preference=changed["preferred"], reset=reset["preferred"], writes=reset["writes"])

    with step("native_keyboard_cancel_and_accept"):
        editor = ops.editor(first)
        A.mouse_click(editor, vertical_fraction=0.15)
        A.wait_until(lambda: "focused" in A.states(editor), 8, "原生编辑器获得焦点")
        A.press_keys("F8")
        _wait_state(inst, "F8 聚焦原生分隔", focused="splitter")
        A.press_keys("Down")
        _wait_state(inst, "方向键调整原生分隔预览",
                    lambda now: now["position"] > reset["position"], writes=reset["writes"])
        A.press_keys("Escape")
        _wait_state(inst, "Esc 放弃预览、恢复位置和编辑器焦点", _settled,
                    preferred=0.4, writes=reset["writes"], focused="editor",
                    position=reset["position"])
        A.press_keys("F8")
        _wait_state(inst, "再次聚焦原生分隔", focused="splitter")
        for _ in range(3):
            A.press_keys("Down")
        _wait_state(inst, "第二次原生键盘预览已移动",
                    lambda now: now["position"] > reset["position"], writes=reset["writes"])
        A.press_keys("Return")
        keyboard = _wait_state(inst, "Enter 保存原生方向键选择",
                               lambda now: _settled(now) and now["preferred"] > 0.4,
                               writes=reset["writes"] + 1, focused="editor")
        _assert_preference(keyboard, keyboard["preferred"])
        _record(inst, "native keyboard", cancelled=reset["position"], accepted=keyboard["position"],
                preferred=keyboard["preferred"], writes=keyboard["writes"])

    with step("two_tabs_and_stale_pointer_release"):
        second = ops.open_sql_page(frame)
        ops.write_sql(second, "SELECT 'second-s18' AS v;")
        ops.execute_sql(second)
        A.find_one(second, role_in=("table cell",), name="second-s18", timeout=15)
        b = _wait_state(inst, "新查询独立继承默认比例", _settled, preferred=0.4, writes=0)
        b = _drag(inst, b, 0.53)
        _change_mode(inst, second, FOCUS_EDITOR, "editor", preferred=b["preferred"], writes=b["writes"])
        stable = _rpc(inst)
        a = _go_to(inst, frame, first, keyboard["tab"], mode="split",
                   preferred=keyboard["preferred"], writes=keyboard["writes"])
        a = _wait_state(inst, "返回首标签，原生几何已应用", _settled, tab=a["tab"])
        with A.mouse_drag(start_surface=_point(a)) as move:
            move(offset=(0, round(a["usable"] * 0.17)))
            _wait_state(inst, "跨页前真实拖动预览确实改变位置",
                        lambda now: now["position"] != a["position"], writes=a["writes"])
            _go_to(inst, frame, second, b["tab"], mode="editor",
                   preferred=b["preferred"], writes=b["writes"])
        _go_to(inst, frame, first, a["tab"], preferred=a["preferred"], writes=a["writes"])
        restored = _wait_state(inst, "跨标签的释放不提交旧鼠标比例", _settled,
                               tab=a["tab"], position=a["position"], writes=a["writes"])
        _assert_preference(restored, a["preferred"])
        _go_to(inst, frame, second, b["tab"], preferred=b["preferred"], mode="editor")
        _change_mode(inst, second, RESTORE, "split", preferred=b["preferred"], writes=b["writes"])
        _go_to(inst, frame, first, a["tab"], preferred=a["preferred"], mode="split")
        expect(_rpc(inst) == stable, "切标签与专注切换不改变业务 RPC", _rpc(inst)[len(stable):])
        _record(inst, "tabs and stale release", first_ratio=a["preferred"], second_ratio=b["preferred"],
                first_writes=a["writes"], second_writes=b["writes"], rpc_delta=len(_rpc(inst)) - len(stable))

    with step("layout_constraints_and_invalidated_keyboard_preview"):
        a = _wait_state(inst, "首标签可再次拖动", _settled, tab=a["tab"])
        near_end = (a["max"] - 2) / a["usable"]
        preferred = _drag(inst, a, near_end)
        expand_height = 930
        resize(1280, expand_height)
        space = _wait_state(inst, "窗口扩大后从保存比例计算有效位置",
                            lambda now: _settled(now) and now["usable"] > preferred["usable"],
                            preferred=preferred["preferred"], writes=preferred["writes"])
        _assert_preference(space, preferred["preferred"])
        editor = ops.editor(first)
        A.mouse_click(editor, vertical_fraction=0.15)
        A.wait_until(lambda: "focused" in A.states(editor), 8, "编辑器聚焦以开始预览")
        A.press_keys("F8")
        _wait_state(inst, "原生键盘控制激活", focused="splitter")
        A.press_keys("Up")
        _wait_state(inst, "原生键盘尚未提交",
                    lambda now: now["position"] < space["position"], writes=space["writes"])
        resize(1280, 600)
        squeezed = _wait_state(inst, "尺寸分配作废旧键盘预览",
                               lambda now: _settled(now) and now["usable"] < space["usable"],
                               preferred=space["preferred"], writes=space["writes"])
        A.press_keys("Return")
        _wait_state(inst, "迟到的 Enter 无法覆写保存值", _settled,
                    preferred=space["preferred"], writes=space["writes"])
        _assert_preference(squeezed, space["preferred"])
        expect(squeezed["position"] != round(space["preferred"] * squeezed["usable"]),
               "实际缩小窗口触发临时下限约束", squeezed)
        preferences = inst.home / "config/sqarvo/Sqarvo/window.json"
        for tier, size in TIERS[1:] + TIERS[:1]:
            offset = len(inst.log_text())
            A.window_action(frame, f"win.tier-{tier}")

            def configured():
                geometry = re.search(r"窗口几何 (\d+)x(\d+).*已记入", inst.log_text()[offset:])
                return (geometry is not None and client_size(frame) == tuple(map(int, geometry.groups()))
                        and json.loads(preferences.read_text()).get("tier") == tier)

            A.wait_until(configured, 10, f"{tier} 密度的原生窗口配置已应用")
            resize(*size)
            A.wait_until(lambda: client_size(frame) == size, 8, f"{tier} 窗口达到规则下限")
            now = _wait_state(inst, f"{tier} 保留比例", _settled,
                              preferred=space["preferred"], writes=space["writes"])
            _assert_preference(now, space["preferred"])
        resize(1280, expand_height)
        restored = _wait_state(inst, "恢复空间按相同比例分配",
                               lambda now: _settled(now) and now["usable"] == space["usable"],
                               preferred=space["preferred"], writes=space["writes"])
        expect(restored["position"] == space["position"], "有效分隔位置恢复", (restored, space))
        expect(_rpc(inst) == stable, "尺寸、密度和键盘分隔不发业务 RPC", _rpc(inst)[len(stable):])
        _record(inst, "constraints and density", preferred=restored["preferred"],
                constrained_position=squeezed["position"], restored_position=restored["position"],
                writes=restored["writes"], rpc_delta=len(_rpc(inst)) - len(stable))


def test_sql_workspace_focus_keeps_live_result_and_drafts(ui_instance):
    """tabs.query.layout, tabs.query.editor, tabs.query.results.grid, tabs.query.results.close."""
    inst = ui_instance("s18drafts")
    frame, page = _open(inst)
    with step("no_result_guard_and_real_sqlite_query"):
        editor = ops.editor(page)
        A.wait_until(lambda: "focused" in A.states(editor), 8, "新查询直接聚焦编辑器")
        fresh = _wait_state(inst, "新标签仅有编辑器", mode="split", available=0, writes=0)
        expect(fresh["surface_x"] == -1 and not _visible(page, RESULTS), "新标签没有结果及把手", fresh)
        before = _rpc(inst)
        _change_mode(inst, page, FOCUS_EDITOR, "editor", available=0, focused="editor")
        _change_mode(inst, page, RESTORE, "split", available=0, focused="editor")
        expect(_visible(page, RESULTS) is None and _rpc(inst) == before,
               "无结果时循环跳过专注结果，布局操作没有 RPC")
        ops.write_sql(page, SQL)
        offset = len(inst.log_text())
        ops.execute_sql(page)
        rows = ops.wait_query_done(page, min_rows=3)
        expect(rows == [["1", "1", "bolt", "10"], ["2", "2", "nut", "20"], ["3", "3", "gear", "5"]],
               "SQLite 返回 fixture 的三条明细", rows)
        ops.wait_query_editable(inst, offset)
    with step("physical_draft_and_selection_survive_both_focus_modes"):
        quantity = A.find_one(page, role_in=("table cell",), name="10")
        A.mouse_click(A.find_one(quantity, role_in=("label",)), count=2)
        field = A.find_one(page, role_in=("entry", "text"), name="格内值", timeout=8)
        A.set_text(field, "91")
        A.press_keys("Return")
        edited = A.find_one(page, role_in=("table cell",), name="91", timeout=8)
        A.mouse_click(A.find_one(edited, role_in=("label",)))
        A.wait_until(lambda: "selected" in A.states(A.find_one(edited, role_in=("label",))),
                     8, "结果单元格已经选中")
        _focus_editor(editor)
        A.press_keys("End")
        A.press_keys("space")
        A.wait_until(lambda: A.text_value(editor) == SQL + " ", 8, "真实编辑操作建立撤销历史")
        A.press_keys("Home")
        A.wait_until(lambda: _selection(editor) == (None, 0), 8, "Home 清除选区并回到行首")
        for end in (1, 2):
            A.press_keys("Shift_L", "Right")
            selection = A.wait_until(
                lambda: value if (value := _selection(editor)) == ((0, end), end) else None,
                8, f"真实按键选中前 {end} 个字符",
            )
        before = _rpc(inst)
        expected = ops.data_rows(page)
        _change_mode(inst, page, FOCUS_RESULTS, "results")
        A.wait_gone(lambda: _visible(page, "SQL 编辑器", "text"), 8, "编辑器隐藏")
        _change_mode(inst, page, RESTORE, "split", focused="editor")
        A.wait_until(lambda: _selection(editor) == selection, 8, "恢复文本光标与选区")
        _change_mode(inst, page, FOCUS_EDITOR, "editor", focused="editor")
        A.wait_gone(lambda: _visible(page, RESULTS), 8, "结果区真正隐藏")
        expect(A.text_value(editor) == SQL + " " and _selection(editor) == selection,
               "专注编辑保留输入、选区和光标", _selection(editor))
        _change_mode(inst, page, RESTORE, "split")
        A.wait_until(lambda: ops.data_rows(page) == expected, 8, "草稿和结果集原样恢复")
        edited = A.find_one(page, role_in=("table cell",), name="91", timeout=8)
        expect("selected" in A.states(A.find_one(edited, role_in=("label",))), "恢复原结果选择")
        A.press_keys("Control_L", "z")
        A.wait_until(lambda: A.text_value(editor) == SQL, 8, "专注往返保留原生编辑器撤销历史")
        expect(_rpc(inst) == before, "隐藏结果及两种专注往返零业务 RPC",
               _rpc(inst)[len(before):])
        _record(inst, "focus roundtrip", selection=selection, edited_qty="91", selected_cells=1,
                rows=len(expected), rpc_delta=len(_rpc(inst)) - len(before))

    with step("blank_request_and_close_confirmation_preserve_existing_results"):
        A.set_text(editor, "  \n ")
        _focus_editor(editor)
        A.press_keys("Control_L", "Return")
        A.find_one(page, name_contains="SQL 不能为空", timeout=8)
        expect(ops.data_rows(page) == expected and _rpc(inst) == before,
               "空白 SQL 执行保留旧结果及草稿、无业务 RPC")
        A.set_text(editor, SQL)
        A.click(_close_button(page))
        _cancel_dialog(inst, "放弃未提交的更改？")
        expect(ops.data_rows(page) == expected and _rpc(inst) == before,
               "取消关闭结果保护脏行和资源")
        A.window_action(frame, "win.close-tab")
        dialog = A.wait_dialog(inst.app, "关闭标签？")
        for reason in ("未保存 SQL", "结果中的待提交更改"):
            A.find_one(dialog, role_in=("label",), name_contains=reason)
        _cancel_dialog(inst, "关闭标签？")
        expect(A.text_value(editor) == SQL and ops.data_rows(page) == expected,
               "取消关闭标签保留 SQL 和待提交结果")
        A.click(_close_button(page))
        dialog = A.wait_dialog(inst.app, "放弃未提交的更改？")
        A.click(A.find_one(dialog, role_in=("button",), name="放弃更改"))
        _wait_state(inst, "确认真实关闭后结果不可用", mode="split", available=0)
        expect(not _visible(page, RESULTS) and A.text_value(editor) == SQL,
               "关闭丢弃结果并保留编辑器", (ops.data_rows(page), A.text_value(editor)))
        with sqlite3.connect(inst.db) as conn:
            database_value = conn.execute("SELECT qty FROM widgets WHERE id=1").fetchone()
            expect(database_value == (10,),
                   "独立 SQLite 回读确认从未提交脏行")
        _record(inst, "discard dirty close", sqlite_qty=database_value[0], closed_ui=True)
    with step("explicit_close_releases_an_unread_sqlite_result"):
        multi = "SELECT 'retained-first'; " + LONG_SQL
        ops.write_sql(page, multi)
        ops.execute_sql(page)
        A.find_one(page, role_in=("table cell",), name="retained-first", timeout=10)
        expect(ops.result_picker_labels(page) == ["结果 1", "结果 2"],
               "后续结果集尚未取数但游标存在")
        _change_mode(inst, page, FOCUS_EDITOR, "editor", available=1)
        keep = _rpc(inst)
        _change_mode(inst, page, RESTORE, "split", available=1)
        expect(_rpc(inst) == keep, "恢复原结果不会领取未读结果集或关闭游标", _rpc(inst)[len(keep):])
        A.click(_close_button(page))
        A.wait_until(lambda: "Close" in _rpc(inst)[len(keep):], 10, "显式关闭发送真实 Close RPC")
        _wait_state(inst, "多结果显式关闭后编辑器可用", mode="split", available=0)
        expect(A.text_value(editor) == multi, "显式关闭真实未读游标后 SQL 仍保留")
        _record(inst, "explicit multi-result close", rpc_delta=_rpc(inst)[len(keep):])


def test_sql_workspace_unbound_draft_never_opens_results(ui_instance):
    """tabs.query, tabs.query.layout, tabs.query.actions: unbound execution is guarded."""
    inst = ui_instance("s18unbound")
    _, page = _open(inst, autoconnect=False)
    editor = ops.write_sql(page, "SELECT 'unbound';")
    run = _control(page, "执行全文", "button")
    before = _rpc(inst)
    expect("sensitive" not in A.states(run), "未绑定的真实执行控件禁用")
    A.mouse_click(editor)
    A.press_keys("Control_L", "Return")
    _wait_state(inst, "未绑定不能进入假执行或打开结果", mode="split", available=0)
    expect(A.text_value(editor) == "SELECT 'unbound';" and not _visible(page, RESULTS)
           and _rpc(inst) == before, "未绑定快捷键保留草稿且不执行")


def test_sql_workspace_start_and_cancel(ui_instance):
    """tabs.query.state, tabs.query.layout, tabs.query.results.close: accept, prefetch and cancel."""
    inst = ui_instance("s18cancel")
    frame, page = _open(inst)
    ops.write_sql(page, LONG_SQL)
    A.wait_enabled(_control(page, "执行全文", "button"), 15, "绑定 SQLite")
    A.wait_until(lambda: ops.catalog_updates(inst), 15, "连接初始化完成")
    with step("execute_enters_split_before_real_first_response"):
        offset = len(inst.log_text())
        with _paused_backend(inst):
            ops.execute_sql(page)
            A.wait_until(lambda: "[db-rpc] ExecuteQuery" in inst.log_text()[offset:],
                         5, "真实请求已发向隔离 companion")
            _wait_state(inst, "首批回执前结果区即进入可用状态", mode="split", available=1)
            _control(page, RESULTS, "page tab list")
            close = _close_button(page)
            expect("sensitive" not in A.states(close) and "首批到达：" not in inst.log_text()[offset:],
                   "请求已经进入执行状态、尚无回执、Close 已禁用", A.states(close))
            before = _rpc(inst)
            _change_mode(inst, page, FOCUS_EDITOR, "editor", available=1)
            expect(_rpc(inst) == before, "执行期间隐藏结果零新增业务 RPC", _rpc(inst)[len(before):])
        _wait_first_batch(inst, offset, more=True)

    with step("hidden_first_batch_scrollbar_and_layout_do_not_prefetch"):
        _wait_state(inst, "首批到达不打断主动专注编辑", mode="editor", available=1)
        expect(not _visible(page, RESULTS) and "FetchBatch" not in _rpc(inst)[len(before):],
               "隐藏结果收到首批后没有续拉", _rpc(inst)[len(before):])
        settled = _rpc(inst)
        A.window_action(frame, "window.toggle-maximized")
        _wait_state(inst, "后台尺寸更新保持专注编辑", mode="editor", available=1)
        _change_mode(inst, page, RESTORE, "split", available=1)
        A.find_one(page, role_in=("table cell",), name="s18-1", timeout=10)
        _change_mode(inst, page, FOCUS_RESULTS, "results", available=1)
        _change_mode(inst, page, RESTORE, "split", available=1)
        A.window_action(frame, "window.toggle-maximized")
        _wait_state(inst, "布局往返后仍是活动结果", _settled, mode="split", available=1)
        expect(_rpc(inst) == settled, "放大、恢复和专注结果不额外续拉或关闭游标",
               _rpc(inst)[len(settled):])
        _record(inst, "hidden stream and layout", rows_before_fetch=_snapshot(inst)["rows"],
                rpc_delta=len(_rpc(inst)) - len(settled))

    with step("real_still_live_cursor_cancel_and_close_guards"):
        grid = A.find_one(page, role_in=("tree table",), timeout=8)
        scrollbar = _vertical_bar(grid.get_parent())
        with _paused_backend(inst):
            expect(A.Atspi.Value.set_current_value(scrollbar, A.Atspi.Value.get_maximum_value(scrollbar)),
                   "结果表原生纵向滚动条接受末尾位置")
            A.wait_until(lambda: _rpc(inst).count("FetchBatch") == 1, 10,
                         "滚动条可访问操作触发真实续拉 FetchBatch")
        A.wait_until(lambda: "批次到达：" in inst.log_text()[offset:], 12, "游标可继续从服务端取数")
        close = _close_button(page)
        expect("sensitive" not in A.states(close), "流式状态 Close 持续禁用", A.states(close))
        with _paused_backend(inst):
            _focus_editor(ops.editor(page))
            A.press_keys("Escape")
            A.wait_until(lambda: _rpc(inst).count("Cancel") == 1, 10, "实际 CancelQuery RPC 在途")
            expect("sensitive" not in A.states(close), "取消仍在途时 Close 持续禁用", A.states(close))
            A.press_keys("Escape")
            expect(_rpc(inst).count("Cancel") == 1, "重复取消只发一次 RPC")
        A.wait_enabled(close, 10, "取消与游标释放真实结算后可关闭结果")
        expect(_visible(page, RESULTS) is not None, "取消保留已加载结果")
        expect(_rpc(inst).count("Cancel") == 1 and _rpc(inst).count("Close") == 1,
               "收到一次 Cancel 及对应 Close", _rpc(inst))
        _record(inst, "native result scroll and cancel", rpc_delta=_rpc(inst)[len(settled):])
        A.click(close)
        _wait_state(inst, "用户关闭后结果不可用且 SQL 保留", available=0, mode="split")
        expect(A.text_value(ops.editor(page)) == LONG_SQL, "取消、关闭不清 SQL 编辑器")


def _layout_hint(page, hint):
    return any(hint in A.description(node)
               for node in A.query(page, name="查询布局", role_in=("button",))
               if "showing" in A.states(node))


def test_sql_workspace_execute_respects_explicit_editor_focus(ui_instance):
    """tabs.query.layout, tabs.query.state: execution leaves the chosen editor focus in place."""
    inst = ui_instance("s18startfocused")
    _, page = _open(inst)
    editor = ops.write_sql(page, "SELECT 's18-focused-before-response';")
    A.wait_enabled(_control(page, "执行全文", "button"), 15, "绑定 SQLite")
    A.wait_until(lambda: ops.catalog_updates(inst), 15, "连接初始化完成")
    _change_mode(inst, page, FOCUS_EDITOR, "editor", available=0)
    with step("execution_enables_restore_with_editor_still_hidden"):
        offset = len(inst.log_text())
        with _paused_backend(inst):
            A.press_keys("Control_L", "Return")
            A.wait_until(lambda: "[db-rpc] ExecuteQuery" in inst.log_text()[offset:],
                         5, "真实请求已发出")
            _wait_state(inst, "执行立即成为可恢复的结果但保存编辑专注",
                        mode="editor", available=1)
            A.wait_until(lambda: _layout_hint(page, "查询执行中，结果区可恢复"), 8,
                         "布局提示真实运行和恢复入口")
            layout = _control(page, "查询布局", "button")
            expect("sensitive" in A.states(layout) and FOCUS_RESULTS in A.description(layout)
                   and not _visible(page, RESULTS)
                   and "首批到达：" not in inst.log_text()[offset:],
                   "恢复可达且不需要首批、无强制切到分屏")
            more = _control(page, "更多编辑操作", "toggle button")
            A.mouse_click(more)
            _control(page, "跳转到行", "button")
            A.press_keys("Escape")
            A.wait_gone(lambda: _visible(page, "跳转到行", "button"), 8, "Esc 仅退出更多操作")
            expect("点击取消" not in inst.log_text()[offset:], "关闭更多操作不会取消查询")
        _wait_first_batch(inst, offset, more=False)
        _wait_state(inst, "真实结果到达后仍专注编辑", mode="editor", available=1)
        A.wait_until(lambda: _layout_hint(page, "结果区可恢复"), 8, "完成后布局提示标出结果可恢复")
        _change_mode(inst, page, RESTORE, "split")
        A.find_one(page, role_in=("table cell",), name="s18-focused-before-response", timeout=8)
        expect(A.text_value(editor) == "SELECT 's18-focused-before-response';",
               "真实 SQLite 结果与原 SQL 保留")
        _record(inst, "before-response editor focus", had_recovery_while_in_flight=True,
                sqlite_result="s18-focused-before-response", cancelled=False)


def test_sql_workspace_cancel_before_query_id_protects_result_close(ui_instance):
    """tabs.query.state, tabs.query.results.close: guard until late cursor release."""
    inst = ui_instance("s18earlycancel")
    _, page = _open(inst)
    editor = ops.write_sql(page, LONG_SQL)
    A.wait_enabled(_control(page, "执行全文", "button"), 15, "绑定 SQLite")
    A.wait_until(lambda: ops.catalog_updates(inst), 15, "连接初始化完成")
    with step("asynchronous_cancel_before_query_id"):
        offset = len(inst.log_text())
        with _paused_backend(inst):
            ops.execute_sql(page)
            A.wait_until(lambda: "[db-rpc] ExecuteQuery" in inst.log_text()[offset:],
                         5, "真实请求已发出")
            close = _close_button(page)
            A.mouse_click(editor, vertical_fraction=0.1)
            A.press_keys("Escape")
            A.wait_until(lambda: "取消决策" in inst.log_text()[offset:], 5, "早期取消已登记")
            expect("sensitive" not in A.states(close) and "Cancel" not in _rpc(inst),
                   "等待真实查询 ID 时不能关闭结果、无错误 Cancel RPC", A.states(close))
        A.wait_until(lambda: _rpc(inst).count("Close") == 1, 15, "迟到的服务端游标被实际释放")
        A.wait_enabled(close, 10, "Close 回执后恢复关闭入口")
        expect(_rpc(inst).count("Cancel") == 1 and A.text_value(editor) == LONG_SQL,
               "有未读结果的服务器游标只取消一次，编辑器仍然完整", _rpc(inst))
        _record(inst, "early cancel and late close", cancel_count=_rpc(inst).count("Cancel"),
                close_count=_rpc(inst).count("Close"), late_rows=_snapshot(inst)["rows"])


def test_sql_workspace_rebind_settles_the_previous_cancel_guard(ui_instance):
    """tabs.query.results.close, tabs.query.connection_picker, status_bar.row2.sql. G17.06/G17.16."""
    inst = ui_instance("s18cancelrebind")
    peer = inst.db.with_name("peer-s18.db")
    with sqlite3.connect(peer) as conn:
        conn.execute("CREATE TABLE peer_only(id INTEGER)")
        conn.execute("INSERT INTO peer_only VALUES (99)")
    legacy = inst.home / "config/sqarvo/Sqarvo/connections.json"
    legacy.parent.mkdir(parents=True)
    legacy.write_text(json.dumps({
        "version": 1,
        "connections": [{
            "name": "Peer", "alias": "Peer", "driver": "sqlite", "file_path": str(peer),
            "host": "", "port": 0, "database": "", "username": "", "read_only": True,
            "tls_mode": "disabled", "credential_ref": "",
        }],
    }), encoding="utf-8")
    frame, page = _open(inst)
    editor = ops.write_sql(page, LONG_SQL)
    offset = len(inst.log_text())
    ops.execute_sql(page)
    _wait_first_batch(inst, offset, more=True)
    A.find_one(page, role_in=("table cell",), name="s18-1", timeout=10)
    close = _close_button(page)
    with step("rebind_after_previous_cancel_settles"):
        picker = A.find_one(page, role_in=("combo box",), name=inst.db.name, timeout=8)
        toggle = A.find_one(picker, role_in=("toggle button",))
        with _paused_backend(inst):
            _focus_editor(editor)
            A.press_keys("Escape")
            A.wait_until(lambda: _rpc(inst).count("Cancel") == 1, 8, "原 SQLite 会话取消在途")
            expect("sensitive" not in A.states(close), "旧游标销毁前继续保护关闭入口")
            A.wait_until(lambda: "sensitive" not in A.states(picker), 3,
                         "取消期间原生连接选择器禁用")
            A.mouse_click(toggle)
            expect("expanded" not in A.states(picker), "真实点击不能绕过禁用")
        A.wait_enabled(picker, 8, "取消及旧游标释放结算后恢复选择器")
        A.mouse_click(toggle)
        A.wait_until(lambda: "expanded" in A.states(picker), 8, "连接选择器已展开")
        item = _control(picker, "Peer", "label").get_parent()
        while item is not None and A.role(item) != "list item":
            item = item.get_parent()
        expect(item is not None, "Peer 属于原生连接列表")
        options = item.get_parent()
        expect(A.Atspi.Selection.select_child(options, item.get_index_in_parent()),
               "通过原生连接列表选择 Peer")
        activation = options.get_parent()
        while activation is not None and "default.activate" not in A.action_names(activation):
            activation = activation.get_parent()
        rebind_offset = len(inst.log_text())
        if activation is not None:
            A.click(activation, A.action_names(activation).index("default.activate"))
        else:
            A.press_keys("Return")
        A.wait_until(lambda: "[tabs] 标签 tab-q1 重绑连接" in inst.log_text()[rebind_offset:],
                     8, "已执行真实重绑入口")
        A.wait_until(lambda: "[tabs] 标签 tab-q1 重绑成功（会话" in inst.log_text()[rebind_offset:],
                     15, "新 SQLite 会话已建立")
        A.find_one(page, role_in=("combo box",), name="Peer", timeout=8)
        A.wait_enabled(close, 8, "旧会话真实释放后可关闭保留结果")
        A.find_one(page, role_in=("table cell",), name="s18-1", timeout=8)
        expect(A.text_value(editor) == LONG_SQL, "重绑和释放回执保留旧 SQL 和最近结果")
        expect(not ops.sql_summary(frame), "新连接不显示旧连接曾派发的 SQL")
        ops.write_sql(page, "SELECT id FROM peer_only;")
        ops.execute_sql(page)
        A.find_one(page, role_in=("table cell",), name="99", timeout=8)
        expect(any("peer_only" in text for text in ops.sql_summary(frame)), "新派发归属新连接")
        _record(inst, "cancel then rebind", previous_session_released=True, new_sqlite_row=99)


def _vertical_bar(root):
    return A.wait_until(lambda: next((bar for bar in A.query(root, role_in=("scroll bar",))
                                     if {"vertical", "showing"} <= A.states(bar)), None),
                        8, "可滚动区域自身的可访问纵向滚动条")


def _scroll_value(bar):
    return A.Atspi.Value.get_current_value(bar)


def _focus_is_visible(frame):
    return next((node for node in A.walk(frame)
                 if {"focused", "showing"} <= A.states(node) and A.role(node) != "frame"), None)


@pytest.mark.parametrize(("tier", "size"), TIERS, ids=[name for name, _ in TIERS])
@pytest.mark.parametrize("constrained", [False, True], ids=["full-window", "workspace-840x600"])
def test_sql_workspace_reachable_across_density(ui_instance, tier, size, constrained):
    """tabs.query.layout, tabs.query.editor, tabs.query.results, shell.layout, shell.density."""
    inst = ui_instance(f"s18reach{tier}{int(constrained)}")
    frame, page = _open(inst, tier=tier, size=size if not constrained else (1480, 1000),
                        constrained=constrained)
    with step("verify_fixture_allocation_and_both_panels_operable"):
        if constrained:
            _wait_state(inst, f"{tier} 使用实际 840×600 SQL 容器", width=840, height=600)
        else:
            A.wait_until(lambda: client_size(frame) == size, 10, f"{tier} 实际主窗口最小尺寸")
        for label in ("导航", "信息面板"):
            control = layout_button(frame, label)
            expect({"showing", "sensitive"} <= A.states(control), f"{label} 开关可达")
            if not pressed(frame, label):
                A.click(control)
            A.wait_until(lambda: pressed(frame, label), 8, f"{label} 可恢复")
            panel = group(frame, label)
            expect("showing" in A.states(panel), f"{label} 的语义区域可见", A.states(panel))
            if label == "导航":
                _focus_editor(ops.editor(page))
                more = _control(page, "更多编辑操作", "toggle button")
                A.press_keys("F6")
                A.wait_until(lambda: "focused" in A.states(more), 8,
                             "资源搜索由编辑器之外的焦点触发")
                A.press_keys("Control_L", "f")
                A.wait_until(lambda: any("focused" in A.states(entry) for entry in
                                         A.query(panel, role_in=("entry", "text"))),
                             8, "导航搜索获得焦点")
            A.click(control)
            A.wait_until(lambda: not pressed(frame, label), 8, f"{label} 可折叠")
            A.wait_until(lambda: _focus_is_visible(frame), 8, "折叠后键盘焦点仍可达")
            A.click(control)
            A.wait_until(lambda: pressed(frame, label), 8, f"{label} 可再次恢复")
    with step("toolbars_and_independent_scroll_by_keyboard_and_mouse"):
        A.window_action(frame, "win.tab-2")
        _wait_state(inst, "切回原查询标签", tab="tab-q1")
        editor = ops.write_sql(
            page, "\n".join(f"-- s18 independent editor line {line}" for line in range(120)) +
            "\nWITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n < 98) "
            "SELECT 's18-viewport-' || n AS value FROM seq;"
        )
        _focus_editor(editor)
        layout = _control(page, "查询布局", "button")
        run = _control(page, "执行全文", "button")
        A.wait_enabled(run, 15, "执行控件已就绪")
        _change_mode(inst, page, FOCUS_EDITOR, "editor", available=0)
        more = _control(page, "更多编辑操作", "toggle button")
        A.press_keys("F6")
        A.wait_until(lambda: "focused" in A.states(more), 8, "F6 聚焦更多操作")
        A.press_keys("Shift_L", "Tab")
        A.wait_until(lambda: "focused" in A.states(layout), 8, "真实 Shift+Tab 聚焦布局")
        A.press_keys("Return")
        _wait_state(inst, "回车循环到分屏并恢复编辑器焦点",
                    mode="split", available=0, focused="editor")
        A.press_keys("F6")
        A.wait_until(lambda: "focused" in A.states(more), 8, "重新聚焦更多操作")
        for _ in range(9):
            if "focused" in A.states(run):
                break
            previous_focus = _focus_is_visible(frame)
            A.press_keys("Shift_L", "Tab")
            A.wait_until(lambda: (current := _focus_is_visible(frame)) is not None
                         and current != previous_focus, 5, "Shift+Tab 已切换焦点")
        A.wait_until(lambda: "focused" in A.states(run), 8, "真实 Shift+Tab 进入执行控件")
        A.press_keys("Return")
        _control(page, RESULTS, "page tab list")
        A.find_one(page, role_in=("table cell",), name="s18-viewport-1", timeout=12)
        expect(pressed(frame, "信息面板"), "显示 Inspector 时核心 SQL 控件仍可键盘执行")
        for label in ("导航", "信息面板"):
            if pressed(frame, label):
                A.click(layout_button(frame, label))
                A.wait_until(lambda: not pressed(frame, label), 8, f"{label} 与工作区并列时可折叠")
        _focus_editor(editor)
        editor_bar = _vertical_bar(editor.get_parent())
        expect(A.Atspi.Value.set_current_value(editor_bar, A.Atspi.Value.get_minimum_value(editor_bar)),
               "编辑器自身的滚动条可以回到开头")
        grid = A.find_one(page, role_in=("tree table",), timeout=8)
        result_bar = _vertical_bar(grid.get_parent())
        before = _rpc(inst)
        result_pos, editor_pos = _scroll_value(result_bar), _scroll_value(editor_bar)
        A.mouse_scroll(editor, 4)
        A.wait_until(lambda: _scroll_value(editor_bar) > editor_pos, 8, "编辑器独立向下滚动")
        expect(_scroll_value(result_bar) == result_pos, "滚动编辑器不滚动结果区")
        editor_scrolled = _scroll_value(editor_bar)
        row = A.find_one(page, role_in=("table cell",), name="s18-viewport-1", timeout=8)
        A.mouse_scroll(A.find_one(row, role_in=("label",)), 4)
        A.wait_until(lambda: _scroll_value(result_bar) > result_pos, 8, "结果区独立向下滚动")
        expect(_scroll_value(editor_bar) == editor_scrolled, "滚动结果区不滚动编辑器")
        _change_mode(inst, page, FOCUS_RESULTS, "results")
        _change_mode(inst, page, RESTORE, "split")
        expect(_focus_is_visible(frame) is not None, "恢复分屏后焦点仍可用")
        for name in ("消息", "摘要", "结果"):
            ops.switch_results_tab(page, name)
            expect(ops.active_results_tab(page) == name, "结果顶栏动作可达", name)
        close = _close_button(page)
        expect({"showing", "sensitive"} <= A.states(close), "关闭按钮仍可达")
        expect(_rpc(inst) == before, "独立滚动、专注往返与结果视图切换均为本地操作",
               _rpc(inst)[len(before):])
        reached = _snapshot(inst)
        _record(inst, "window and independent scrolling", tier=tier, constrained=constrained,
                client_size=client_size(frame), workspace_size=(reached["width"], reached["height"]),
                editor_scroll=editor_scrolled, result_scroll=_scroll_value(result_bar),
                rpc_delta=len(_rpc(inst)) - len(before))
