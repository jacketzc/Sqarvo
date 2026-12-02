"""S21 result toolbar and compact menu using native controls and the SQLite companion."""

import pytest

import adapter as A
import ops
from ops import expect, step
from test_28_sql_workspace_layout import (
    LONG_SQL, TIERS, _control, _open, _paused_backend, _record, _rpc, _snapshot, _wait_first_batch,
)

pytestmark = pytest.mark.sql


def _toolbar(page):
    return _control(page, "查询结果工具栏", "tool bar")


def _showing(root, role, name):
    return any("showing" in A.states(node) for node in A.query(root, role_in=(role,), name=name))


def _submit(page, sql):
    ops.write_sql(page, sql)
    ops.execute_sql(page)


def test_result_picker_visibility_follows_confirmed_results(ui_instance):
    """tabs.query.results, tabs.query.results.views, tabs.query.results.result_picker (R2/R4)."""
    inst = ui_instance("r1_picker_visibility")
    _, page = _open(inst)
    cases = (
        ("CREATE TEMP TABLE r1_write (v INT);", "消息", False),
        ("SELECT 1 AS empty_col WHERE 0;", "结果", False),
        ("SELECT 1 AS empty_col WHERE 0; SELECT 2 AS real_col;", "结果", True),
    )
    for sql, active, picker_visible in cases:
        with step(f"confirmed_result_set_visibility_{active}_{picker_visible}"):
            before = inst.log_text().count("首批到达")
            _submit(page, sql)
            A.wait_until(lambda: inst.log_text().count("首批到达") == before + 1
                         and ops.active_results_tab(page) == active, 15, "真实首批与默认页")
            bar = _toolbar(page)
            expect(_showing(bar, ops.RESULT_PICKER_ROLE, "结果 1") == picker_visible,
                   "只有两个或以上已确认结果集显示选择器")
            expect(_showing(bar, "page tab", "结果") == (active == "结果"),
                   "可返回列定义的空查询也有结果页")


@pytest.mark.parametrize("tier", [name for name, _ in TIERS])
def test_result_toolbar_in_constrained_workspace_preserves_selection_and_fetch(ui_instance, tier):
    """tabs.query.results, tabs.query.results.views, tabs.query.results.result_picker, tabs.query.results.close (R1–R5)."""
    inst = ui_instance(f"r1_result_bar_{tier}")
    frame, page = _open(inst, tier=tier, size=(1480, 1000), constrained=True)
    _submit(page, "SELECT 'r1-first-result' AS marker; SELECT 'r1-second-result' AS marker;")
    first = A.find_one(page, role_in=("table cell",), name="r1-first-result", timeout=15)
    bar = _toolbar(page)
    with step("accessible_result_actions_share_one_semantic_toolbar"):
        expected = [(ops.RESULT_PICKER_ROLE, "结果 1"), ("page tab", "消息"), ("page tab", "摘要"),
                    ("page tab", "结果"), ("button", "没有未提交的更改"),
                    ("toggle button", "导出"), ("button", "关闭结果区")]
        ordered = [(A.role(node), A.nm(node)) for node in A.walk(bar)
                   if (A.role(node), A.nm(node)) in expected and "showing" in A.states(node)]
        expect(ordered == expected, "结果集、三页、导出和关闭有唯一且稳定的语义顺序", ordered)
        expect("showing" in A.states(first), "首个实际结果可读")

    with step("switching_views_and_themes_preserves_selected_result_and_never_queries"):
        before = _rpc(inst)
        for theme in ("light", "dark"):
            A.window_action(frame, f"win.theme-{theme}")
            for name in ("消息", "摘要"):
                ops.switch_results_tab(bar, name)
                expect(A.nm(ops.result_picker(bar)) == "结果 1", "非结果页保持原结果集身份")
            expect("showing" in A.states(_control(bar, "导出", "toggle button")), "窄窗导出可达")
            expect("showing" in A.states(_control(bar, "关闭结果区", "button")), "窄窗关闭可达")
            bounds = A.Atspi.Component.get_extents(bar, A.Atspi.CoordType.WINDOW)
            status = _control(page, "编辑器状态", "grouping")
            status_bounds = A.Atspi.Component.get_extents(status, A.Atspi.CoordType.WINDOW)
            _record(inst, "result toolbar in constrained workspace", tier=tier, theme=theme,
                    toolbar_window_bounds=[bounds.width, bounds.height],
                    editor_status_height=status_bounds.height, metrics=_snapshot(inst))
        expect(_rpc(inst) == before, "主题和结果视图切换没有额外 RPC", _rpc(inst)[len(before):])

    with step("select_a_different_result_from_summary_and_fetch_it_once"):
        before = len(_rpc(inst))
        picker = ops.result_picker(bar)
        A.mouse_click(picker, horizontal_fraction=0.65, vertical_fraction=0.8)
        ops.result_picker_menu(bar, timeout=8)
        _record(inst, "mapped result picker menu", tier=tier, metrics=_snapshot(inst))
        ops.pick_result(bar, "结果 2")
        A.wait_until(lambda: ops.active_results_tab(bar) == "结果", 8, "选中第二集自动回结果页")
        A.find_one(page, role_in=("table cell",), name="r1-second-result", timeout=12)
        calls = _rpc(inst)[before:]
        expect(calls.count("FetchBatch") == 1 and "Execute" not in calls,
               "第二个结果只首拉一次，没有重执行", calls)
        ops.switch_results_tab(bar, "消息")
        log = ops.messages_log_text(page)
        expect("r1-first-result" in log and "r1-second-result" in log, "消息仍覆盖完整运行轮次")
        expect(A.nm(ops.result_picker(bar)) == "结果 2", "消息页保留第二集选择")
        ops.switch_results_tab(bar, "结果")
        A.find_one(page, role_in=("table cell",), name="r1-second-result", timeout=10)
        expect(_rpc(inst)[before:].count("FetchBatch") == 1, "返回结果页不会重复首拉")

    with step("export_menu_and_close_are_operable_in_the_constrained_toolbar"):
        ops.switch_results_tab(bar, "摘要")
        exporter = _control(bar, "导出", "toggle button")
        A.wait_enabled(exporter, 8, "第二个结果已有可导出的行")
        A.click(exporter)
        root = ops._popup_root(bar)
        A.find_one(root, role_in=("button",), name="导出 CSV…", timeout=8)
        A.press_keys("Escape")
        A.wait_gone(lambda: _showing(root, "button", "导出 CSV…"), 8, "关闭导出弹层")
        expect(A.nm(ops.result_picker(bar)) == "结果 2", "导出菜单保留目标结果集身份")
        A.wait_until(lambda: "focused" in A.states(exporter), 8, "导出弹层归还焦点")
        close = _control(bar, "关闭结果区", "button")
        A.press_keys("Tab")
        A.wait_until(lambda: "focused" in A.states(close), 8, "Tab 从导出进入关闭结果区")
        A.press_keys("Return")
        A.wait_gone(lambda: _showing(page, "tool bar", "查询结果工具栏"), 8, "关闭结果区")


def test_compact_result_picker_dismissal_focus_and_keyboard_activation(ui_instance):
    """tabs.query.results.result_picker. S21-R3 F4 native focus and offset-free selection."""
    inst = ui_instance("r3_result_picker_focus")
    _, page = _open(inst)
    _submit(page, "SELECT 'r3-first' AS marker; SELECT 'r3-second' AS marker;")
    A.find_one(page, role_in=("table cell",), name="r3-first", timeout=15)
    bar = _toolbar(page)
    picker = ops.result_picker(bar)
    before = len(_rpc(inst))

    def open_with_mouse():
        A.mouse_click(picker, horizontal_fraction=0.65, vertical_fraction=0.8)
        return ops.result_picker_menu(bar)

    def wait_closed():
        A.wait_gone(lambda: ops.visible_result_picker_menu(bar), 8, "原生结果集菜单收起")

    with step("escape_outside_click_and_same_choice_do_not_consume_the_cursor"):
        menu = open_with_mouse()
        selected = A.find_one(menu, role_in=(ops.RESULT_CHOICE_ROLE,), name="结果 1")
        expect("checked" in A.states(selected), "现选结果集有真实可访问选中态")
        A.press_keys("Escape")
        wait_closed()
        A.wait_until(lambda: "focused" in A.states(picker), 8, "Escape 归还焦点至结果集按钮")

        open_with_mouse()
        A.mouse_click(ops.results_tab(bar, "消息"))
        wait_closed()
        menu = open_with_mouse()
        A.click(A.find_one(menu, role_in=(ops.RESULT_CHOICE_ROLE,), name="结果 1"))
        wait_closed()
        expect(_rpc(inst)[before:] == (), "打开、关闭和选择当前项无业务 RPC", _rpc(inst)[before:])

    with step("keyboard_navigation_activates_one_actual_unread_result"):
        A.wait_until(lambda: "focused" in A.states(picker), 8, "当前项关闭后还原按钮焦点")
        A.press_keys("Return")
        ops.result_picker_menu(bar)
        A.press_keys("Down")
        A.press_keys("Return")
        wait_closed()
        A.wait_until(lambda: A.nm(ops.result_picker(bar)) == "结果 2", 8, "键盘选择第二个结果集")
        A.find_one(page, role_in=("table cell",), name="r3-second", timeout=15)
        calls = _rpc(inst)[before:]
        expect(calls.count("FetchBatch") == 1 and "Execute" not in calls,
               "从键盘激活首次读取，既有语句不重跑", calls)


def test_compact_result_picker_can_reach_offscreen_choices(ui_instance):
    """tabs.query.results.result_picker. A real long result list remains keyboard-operable."""
    inst = ui_instance("r3_result_picker_scroll")
    _, page = _open(inst)
    _submit(page, "; ".join(f"SELECT 'r3-choice-{number}' AS marker" for number in range(1, 19)))
    A.find_one(page, role_in=("table cell",), name="r3-choice-1", timeout=15)
    bar = _toolbar(page)
    picker = ops.result_picker(bar)
    before = len(_rpc(inst))
    with step("native_scroll_reaches_and_activates_a_result_beyond_the_first_viewport"):
        A.mouse_click(picker, horizontal_fraction=0.65, vertical_fraction=0.8)
        menu = ops.result_picker_menu(bar)
        A.press_keys("End")
        A.find_one(menu, role_in=(ops.RESULT_CHOICE_ROLE,), name="结果 18", timeout=8)
        _record(inst, "mapped long result picker menu", metrics=_snapshot(inst))
        expect(_rpc(inst)[before:] == (), "菜单滚动不读取其它结果集")
        A.press_keys("Return")
        A.wait_gone(lambda: ops.visible_result_picker_menu(bar), 8, "选择末项后收起菜单")
        A.find_one(page, role_in=("table cell",), name="r3-choice-18", timeout=15)
        expect(A.nm(ops.result_picker(bar)) == "结果 18", "触发器指向同一实际结果集")
        calls = _rpc(inst)[before:]
        expect(calls.count("FetchBatch") == 1 and "Execute" not in calls,
               "滚动后只读取选中的结果集", calls)


def test_first_response_respects_the_view_selected_during_execution(ui_instance):
    """tabs.query.results, tabs.query.results.views. Late first batch preserves explicit view choice (R5)."""
    inst = ui_instance("r1_keep_view")
    _, page = _open(inst)
    ops.write_sql(page, "SELECT 'r1-background-finish' AS marker;")
    run = _control(page, "执行全文", "button")
    A.wait_enabled(run, 15, "真实 SQLite 查询会话已就绪")
    with step("first_real_result_does_not_replace_selected_summary"):
        before = len(_rpc(inst))
        with _paused_backend(inst):
            A.mouse_click(run)
            A.wait_until(lambda: "Execute" in _rpc(inst)[before:], 8, "查询已发出，首批未回")
            _control(page, "执行中…", "label")
            _record(inst, "result toolbar and separate status allocations while loading",
                    metrics=_snapshot(inst))
            ops.switch_results_tab(_toolbar(page), "摘要")
        A.wait_enabled(run, 15, "真实首批与会话读回均完成")
        A.wait_gone(lambda: _showing(page, "label", "执行中…"), 8,
                    "查询完成后隐藏执行中状态")
        expect(ops.active_results_tab(_toolbar(page)) == "摘要", "后台首批停在用户选定的摘要")
        ops.switch_results_tab(_toolbar(page), "结果")
        A.find_one(page, role_in=("table cell",), name="r1-background-finish", timeout=8)
        expect("FetchBatch" not in _rpc(inst)[before:], "查看已加载的首批没有新查询")


def test_view_switches_do_not_fetch_from_a_live_sqlite_cursor(ui_instance):
    """tabs.query.results, tabs.query.results.views, tabs.query.results.more (R5/S18)."""
    inst = ui_instance("r1_live_cursor_views")
    _, page = _open(inst)
    offset = len(inst.log_text())
    _submit(page, LONG_SQL)
    _wait_first_batch(inst, offset, more=True)
    bar = _toolbar(page)
    A.find_one(page, role_in=("table cell",), name="s18-1", timeout=8)
    with step("switch_views_while_a_real_cursor_still_has_more_rows"):
        before = len(_rpc(inst))
        for view in ("摘要", "消息", "结果"):
            ops.switch_results_tab(bar, view)
        A.find_one(page, role_in=("table cell",), name="s18-1", timeout=8)
        state = _snapshot(inst)
        calls = _rpc(inst)[before:]
        expect(state["result_state"] == "streaming", "真实游标仍可按需续拉", state["result_state"])
        expect(not {"Execute", "FetchBatch", "Close", "Cancel"}.intersection(calls),
               "视图切换保留真实游标及已加载首批，不请求后续数据", calls)
