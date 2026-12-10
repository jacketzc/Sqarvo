"""S21 SQL toolbar actions through GTK, XTEST, AT-SPI and the SQLite companion."""

import json

import pytest

import adapter as A
import ops
from ops import expect, step
from test_03_sql import _select_sql
from test_28_sql_workspace_layout import (
    FOCUS_EDITOR, FOCUS_RESULTS, LONG_SQL, RESTORE, TIERS,
    _change_mode, _control, _open, _paused_backend, _record, _rpc, _snapshot, _visible,
)

from test_47_global_status import QUERY, close_summary, open_summary

pytestmark = pytest.mark.sql

FULL = "执行全文"
SELECTION = "执行选区"
SCOPES = "执行范围"
MORE = "更多编辑操作"
STOP = "停止执行"


def test_execute_scope_menu_and_smart_action_are_independent(ui_instance):
    """tabs.query.actions, tabs.query.editor, status_bar.row2.sql. A12.1/G17.08."""
    inst = ui_instance("s21smart")
    frame, page = _open(inst, size=(1480, 1000), constrained=True)
    prefix = "SELECT 'whole-before';\n"
    selected = "SELECT '选区😀';"
    editor = ops.write_sql(page, prefix + selected)
    run = _control(page, FULL, "button")
    A.wait_enabled(run, 12, "智能执行以全文就绪")
    A.wait_until(lambda: ops.catalog_updates(inst), 12, "SQLite 初始化完成")
    _control(run, "执行", "label")

    with step("four_scope_actions"):
        before = _rpc(inst)
        scope_button = _control(page, SCOPES, "toggle button")
        A.mouse_click(scope_button)
        for name in ("智能执行", FULL, SELECTION, "执行当前语句"):
            item = _control(page, name, "menu item")
            if name == SELECTION:
                expect("sensitive" not in A.states(item), "没有选区时明确禁用选区入口")
        A.press_keys("Escape")
        A.wait_gone(lambda: _visible(page, "智能执行", "menu item"), 8, "执行范围菜单关闭")
        A.wait_until(lambda: "focused" in A.states(scope_button), 8,
                     "Escape 返回执行范围按钮")
        A.press_keys("Return")
        _control(page, "执行当前语句", "menu item")
        A.mouse_click(editor, vertical_fraction=0.75)
        A.wait_gone(lambda: _visible(page, "智能执行", "menu item"), 8, "点选菜单外关闭")
        expect(_rpc(inst) == before, "打开和关闭菜单没有执行或追加请求", _rpc(inst))

    with step("explicit_full_then_smart_selection"):
        _select_sql(editor, len(prefix), len(prefix + selected))
        run = _control(page, SELECTION, "button")
        A.wait_enabled(run, 8, "主按钮反映真正的智能执行范围")
        _control(run, "执行", "label")
        A.mouse_click(_control(page, SCOPES, "toggle button"))
        A.mouse_click(_control(page, FULL, "menu item"))
        A.wait_until(lambda: ops.data_rows(page) == [["1", "whole-before"]], 12,
                     "显式全文忽略有效选区")
        A.wait_enabled(run, 8, "已结算时保留原有选区按钮")
        before_reexecute = len(_rpc(inst))
        A.mouse_click(run)
        A.wait_until(lambda: ops.data_rows(page) == [["1", "选区😀"]], 12,
                     "主按钮依然智能执行所选原文")
        expect(_rpc(inst).count("Execute") == 2, "两次动作分别产生一次 Execute", _rpc(inst))
        expect(_rpc(inst)[before_reexecute:][:2] == ("Close", "Execute"),
               "重新执行先关闭上一轮未读结果", _rpc(inst)[before_reexecute:])

    with step("explicit_selection_and_current_menu_actions"):
        _select_sql(editor, 0, len(prefix) - 1)
        A.mouse_click(_control(page, SCOPES, "toggle button"))
        A.mouse_click(_control(page, SELECTION, "menu item"))
        A.wait_until(lambda: ops.data_rows(page) == [["1", "whole-before"]], 12,
                     "下拉选区执行只处理该段原文")
        A.wait_enabled(_control(page, SELECTION, "button"), 8, "下一轮执行已就绪")
        popup, actual = open_summary(frame, QUERY)
        expect(actual == prefix.rstrip("\n"), "显式执行选区的状态栏显示精确派发原文")
        close_summary(frame, popup, QUERY)
        caret = len(prefix) + selected.index("选")
        _select_sql(editor, caret, caret)
        A.mouse_click(_control(page, SCOPES, "toggle button"))
        A.mouse_click(_control(page, "执行当前语句", "menu item"))
        A.wait_until(lambda: ops.data_rows(page) == [["1", "选区😀"]], 12,
                     "下拉当前语句执行光标所在语句")
        expect(_rpc(inst).count("Execute") == 4, "每个范围仅派发一个实际 Execute", _rpc(inst))

    with step("smart_menu_action_uses_the_current_selection"):
        A.wait_enabled(_control(page, FULL, "button"), 8, "当前语句已结算")
        _select_sql(editor, 0, len(prefix) - 1)
        A.wait_enabled(_control(page, SELECTION, "button"), 8, "智能执行识别新选区")
        offset = len(inst.log_text())
        A.mouse_click(_control(page, SCOPES, "toggle button"))
        A.mouse_click(_control(page, "智能执行", "menu item"))
        A.wait_until(lambda: ops.data_rows(page) == [["1", "whole-before"]], 12,
                     "菜单智能执行仅处理新选区")
        expect(_rpc(inst).count("Execute") == 5, "主按钮与四个菜单动作各派发一次",
               _rpc(inst))
        A.wait_until(lambda: ops.catalog_updates(inst, offset), 12,
                     "最后一次执行后的会话上下文已确认")

    with step("scope_remains_operable_with_live_density_and_theme_changes"):
        before = _rpc(inst)
        for tier in ("comfortable", "large", "compact"):
            offset = len(inst.log_text())
            A.window_action(frame, f"win.tier-{tier}")
            A.wait_until(lambda: f"→ {tier}（" in inst.log_text()[offset:], 10,
                         "实际密度切换完成")
            for theme in ("light", "dark"):
                A.window_action(frame, f"win.theme-{theme}")
                A.wait_enabled(_control(page, SELECTION, "button"), 8,
                               "密度和主题切换后主执行键仍可达")
                _control(page, STOP, "button")
                A.mouse_click(_control(page, SCOPES, "toggle button"))
                _control(page, "执行当前语句", "menu item")
                A.press_keys("Escape")
                A.wait_gone(lambda: _visible(page, "智能执行", "menu item"), 8,
                            "密度和主题切换后仍可关闭执行范围")
                A.mouse_click(_control(page, MORE, "toggle button"))
                _control(page, "跳转到行", "button")
                A.press_keys("Escape")
                A.wait_gone(lambda: _visible(page, "跳转到行", "button"), 8,
                            "受限工作区仍可关闭更多菜单")
                scope_sample = _snapshot(inst)
                top_sample = {key: int(value) for key, value in scope_sample.items()
                              if key.startswith("top_")}
                _record(inst, "live density and theme measurement sample", tier=tier,
                        theme=theme, workspace_width=scope_sample["width"],
                        workspace_height=scope_sample["height"], **top_sample)
        expect(_rpc(inst) == before, "主题、密度、弹层开关没有业务 RPC", _rpc(inst))


@pytest.mark.parametrize(("tier", "size"), TIERS, ids=[name for name, _ in TIERS])
def test_toolbar_action_reachability_and_more(ui_instance, tier, size):
    """tabs.query.actions, tabs.query.layout, tabs.query.editor.options. A12.5/A12.10."""
    inst = ui_instance(f"s21toolbar{tier}")
    name = "s21-" + "long-connection-" * 10 + "sqlite"
    legacy = inst.home / "config/sqarvo/Sqarvo/connections.json"
    legacy.parent.mkdir(parents=True)
    legacy.write_text(json.dumps({"version": 1, "connections": [{
        "name": name, "alias": name, "driver": "sqlite", "file_path": str(inst.db),
        "host": "", "port": 0, "database": "", "username": "", "read_only": True,
        "tls_mode": "disabled", "credential_ref": "",
    }]}), encoding="utf-8")
    args = ["--qa-sql-layout-probe", "--tier", tier, "--lang", "zh",
            "--window-size", f"{size[0]}x{size[1]}"]
    inst.start(autoconnect=False, extra_args=args)
    frame = inst.frame()
    row = ops.find_row(frame, name, timeout=12)
    A.mouse_click(A.find_one(row, name=name), count=2)
    ops.wait_connected(frame, name, timeout=12)
    A.click(_control(frame, "新建查询", "button"))
    dialog = A.wait_dialog(inst.app, "新建查询")
    A.click(_control(dialog, "继续", "button"))
    page = ops.active_query_page(frame, "查询 1")
    editor = ops.write_sql(page, "SELECT 's21-toolbar';")
    A.wait_until(lambda: ops.catalog_updates(inst), 12, "SQLite 初始化完成")
    before = _rpc(inst)
    with step("critical_and_editor_actions_reachable"):
        run = _control(page, FULL, "button")
        A.wait_enabled(run, 12, "绑定后窄工作区可执行")
        connection = A.find_one(page, role_in=("combo box",), name=name, timeout=8)
        expect({"showing", "sensitive"} <= A.states(connection), "超长连接选项仍可达")
        expect(name in A.description(connection), "可访问说明保留完整连接名",
               A.description(connection))
        expect(len(list(A.query(page, role_in=("combo box",)))) == 1,
               "SQLite 仅显示连接选择器")
        stop = _control(page, STOP, "button")
        _control(stop, "停止", "label")
        _control(_control(page, "格式化 SQL", "button"), "格式化", "label")
        A.mouse_click(_control(page, SCOPES, "toggle button"))
        _control(page, "智能执行", "menu item")
        A.press_keys("Escape")
        A.wait_gone(lambda: _visible(page, "智能执行", "menu item"), 8,
                    "独立执行下拉可打开和关闭")
        _change_mode(inst, page, FOCUS_EDITOR, "editor", available=0)
        _change_mode(inst, page, RESTORE, "split", available=0)
        for name in ("撤销", "重做", "查找"):
            expect(_visible(page, name, "button") is None, f"{name} 不占顶部工具栏")

        A.mouse_click(editor)
        A.press_keys("F6")
        more = _control(page, MORE, "toggle button")
        A.wait_until(lambda: "focused" in A.states(more), 8, "F6 聚焦更多编辑操作")
        A.press_keys("Return")
        for name in ("撤销", "重做", "查找", "查找替换", "跳转到行", "切换行注释"):
            _control(page, name, "button")
        for name in ("自动折行", "显示行号"):
            _control(page, name, "check box")
        for name in ("撤销", "重做", "格式化 SQL", "查找"):
            controls = [node for node in A.query(page, name=name, role_in=("button",))
                        if "showing" in A.states(node)]
            expect(len(controls) == 1, f"打开 More 后只有一个可见的 {name} 入口", len(controls))
        A.click(_control(page, "跳转到行", "button"))
        _control(page, "逻辑行号", "text", "entry")
        A.wait_gone(lambda: _visible(page, "跳转到行", "button"), 8, "动作完成时关闭 More")
        A.press_keys("Escape")
        A.wait_gone(lambda: _visible(page, "逻辑行号", "text", "entry"), 8, "Escape 关闭跳行面板")
        expect(_rpc(inst) == before, "访问工具与编辑动作不触发数据库操作", _rpc(inst))
        sample = {key: int(value) for key, value in _snapshot(inst).items()
                  if key.startswith("top_") or key == "editor_status_h"}
        _record(inst, "query toolbar measurement sample", tier=tier, **sample)

    with step("execute_mouse_reaches_sqlite"):
        offset = len(inst.log_text())
        A.mouse_click(run)
        expect(ops.wait_query_done(page) == [["1", "s21-toolbar"]], "真实鼠标执行到达 SQLite")
        A.wait_until(lambda: ops.catalog_updates(inst, offset), 12,
                     "实际执行后的会话上下文读取已完成")
        before = _rpc(inst)
        _change_mode(inst, page, FOCUS_EDITOR, "editor", available=1)
        _change_mode(inst, page, FOCUS_RESULTS, "results", available=1)
        _change_mode(inst, page, RESTORE, "split", available=1)
        expect(ops.data_rows(page) == [["1", "s21-toolbar"]] and _rpc(inst) == before,
               "真实鼠标循环三态保留结果，且不另发 RPC")

    with step("stop_mouse_reaches_sqlite"):
        ops.write_sql(page, LONG_SQL)
        offset = len(inst.log_text())
        A.wait_enabled(run, 12, "确认数据库会话可执行")
        with _paused_backend(inst):
            A.mouse_click(run)
            A.wait_enabled(stop, 8, "等待查询回执时可停止")
            A.mouse_click(stop)
            A.wait_until(lambda: "取消决策" in inst.log_text()[offset:], 8,
                         "实际 Stop 点击已处理")
            expect("sensitive" not in A.states(run) and "sensitive" not in A.states(stop),
                   "取消期间 Execute 和 Stop 均禁用")
        A.wait_enabled(run, 15, "取消及游标已真实结算")
