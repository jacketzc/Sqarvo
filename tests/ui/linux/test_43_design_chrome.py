"""S28-R1 native design navigation, splitter input, and workspace boundaries."""

import re

import adapter as A
import ops
import pytest
from ops import expect, step
from test_10_layout import resize
from test_15_refresh_regressions import _browse_tables, _objects_grid, _objects_page, _wait_list_loaded
from test_28_sql_workspace_layout import _record, _rpc
from test_40_table_design import button, designer, field_cells, field_names, read_schema, table_name

pytestmark = pytest.mark.sql
SECTIONS = ("字段", "索引", "约束", "选项")


def _nav(page, name):
    nav = A.find_one(page, role_in=("grouping",), name="表设计子页", timeout=10)
    return A.find_one(nav, role_in=("toggle button", "radio button"), name=name, timeout=10)


def _chosen(node):
    return bool({"checked", "pressed"} & A.states(node))


def _section(page, name, *, keyboard=False):
    target = _nav(page, name)
    if keyboard:
        A.press_keys("space")
    else:
        A.mouse_click(target)
    A.wait_until(lambda: _chosen(target), 8, f"已选中设计子页 {name}")
    expect([section for section in SECTIONS if _chosen(_nav(page, section))] == [name],
           "设计子页应单选")
    return target


def _start(inst):
    inst.start(autoconnect=True, extra_args=("--qa-tree-expand", "main",
               "--qa-tree-select-group", "tables", "--lang", "zh", "--window-size", "1440x850"))
    frame = inst.frame()
    _wait_list_loaded(inst)
    return frame


def _new_design(frame):
    A.click(button(_objects_page(frame), "新建表"))
    page = designer(frame)
    A.wait_enabled(button(page, "添加字段"), 15)
    return page


def _visible(root, name):
    return next((node for node in A.query(root, name=name)
                 if "showing" in A.states(node)), None)


def _split(inst, name, predicate=lambda _: True):
    def check():
        lines = re.findall(r"^\[qa\.design-split\] (.+)$", inst.log_text(), re.M)
        if not lines:
            return None
        current = dict(token.split("=", 1) for token in lines[-1].split(" ") if "=" in token)
        if current.get("section") != name:
            return None
        for key in ("position", "usable", "target", "writes", "surface_x", "surface_y"):
            current[key] = int(current[key])
        current["preferred"] = float(current["preferred"])
        return current if predicate(current) else None

    return A.wait_until(check, 10, f"{name} 分隔原生控件响应")


def _settled(state):
    return state["surface_x"] >= 0 and state["surface_y"] >= 0 and state["position"] == state["target"]


def _handle(state):
    return state["surface_x"], state["surface_y"]


def _drag(inst, name, before):
    with A.mouse_drag(start_surface=_handle(before)) as move:
        move(offset=(0, -before["usable"] // 7))
        _split(inst, name, lambda state: state["position"] != before["position"]
               and state["preferred"] == before["preferred"])
    return _split(inst, name, lambda state: _settled(state)
                  and state["writes"] == before["writes"] + 1
                  and state["preferred"] != before["preferred"])


def test_design_navigation_and_native_undo(ui_instance):
    """table_design.workspace, table_design.fields.actions, table_design.indexes, table_design.options."""
    inst = ui_instance("s28_r1_nav")
    frame = _start(inst)
    original_schema = read_schema(inst.db)
    page = _new_design(frame)
    stable = _rpc(inst)
    expect(_chosen(_nav(page, "字段")), "字段是打开设计标签时的活动子页")

    with step("workspace_undo_from_native_tab_focus"):
        for count in (1, 2):
            A.click(button(page, "添加字段"))
            A.wait_until(lambda: len(field_names(page)) == count, 8, "字段草稿已更新")
        A.find_one(page, name="未保存草稿", timeout=10)
        assert not A.query(page, role_in=("button",), name="撤销设计编辑")
        selected = _section(page, "索引")
        A.wait_until(lambda: "focused" in A.states(selected), 8, "点击子页按钮后保留焦点")
        # Tab reaches the next native control. Space activates it without a pointer.
        A.press_keys("Tab")
        A.wait_until(lambda: "focused" in A.states(_nav(page, "约束")), 8, "原生 Tab 聚焦约束")
        _section(page, "约束", keyboard=True)
        A.press_keys("Control_L", "z")
        _section(page, "字段")
        A.wait_until(lambda: len(field_names(page)) == 1, 8, "跨页撤销一次字段草稿操作")

    with step("text_undo_stays_inside_the_table_name"):
        name = table_name(page)
        baseline = A.text_value(name)
        A.mouse_click(name)
        A.press_keys("End")
        A.press_keys("x")
        A.wait_until(lambda: A.text_value(name) == baseline + "x", 8, "名称原生文本已编辑")
        A.press_keys("Control_L", "z")
        A.wait_until(lambda: A.text_value(name) == baseline, 8, "名称框撤销原生文本")
        assert len(field_names(page)) == 1
        _section(page, "选项")
        A.press_keys("Control_L", "z")
        _section(page, "字段")
        A.wait_until(lambda: not field_names(page), 8, "还原本地字段编辑")
    assert _rpc(inst) == stable
    assert read_schema(inst.db) == original_schema


def test_design_native_splitter_restores_each_preference(ui_instance, monkeypatch):
    """table_design.workspace, table_design.fields, table_design.indexes, table_design.constraints."""
    inst = ui_instance("s28_r1_split")
    monkeypatch.setenv("SQARVO_QA_DESIGN_SPLIT", "1")
    frame = _start(inst)
    page = _new_design(frame)
    stable = _rpc(inst)

    with step("mouse_drag_and_section_isolation"):
        initial = _split(inst, "字段", _settled)
        fields = _drag(inst, "字段", initial)
        for name in ("索引", "约束"):
            _section(page, name)
            untouched = _split(inst, name, _settled)
            assert untouched["preferred"] == initial["preferred"]
            assert untouched["writes"] == 0
        _section(page, "字段")
        _split(inst, "字段", lambda state: _settled(state) and state["instance"] == fields["instance"]
               and state["preferred"] == fields["preferred"])
        resize(1440, 705)
        squeezed = _split(inst, "字段", lambda state: _settled(state)
                          and state["usable"] < fields["usable"])
        assert squeezed["preferred"] == fields["preferred"]
        assert squeezed["writes"] == fields["writes"]
        current = _split(inst, "字段", _settled)
        A.mouse_click_surface(_handle(current), count=2)
        reset = _split(inst, "字段", lambda state: _settled(state)
                       and state["preferred"] == initial["preferred"]
                       and state["writes"] == fields["writes"] + 1)
        _record(inst, "split preference and resize", initial=initial, dragged=fields,
                squeezed=squeezed, reset=reset)

    with step("keyboard_native_handle_move_and_reset"):
        add = button(page, "添加字段")
        A.mouse_click(add)
        A.wait_until(lambda: field_names(page) == ["field_1"] and "focused" in A.states(add),
                     8, "实点局部动作聚焦分屏中的控件")
        A.press_keys("F8")
        focused = _split(inst, "字段", lambda state: state["focused"] == "true")
        A.press_keys("Up")
        _split(inst, "字段", lambda state: state["position"] != focused["position"]
               and state["writes"] == reset["writes"])
        A.press_keys("Return")
        accepted = _split(inst, "字段", lambda state: _settled(state)
                          and state["writes"] == reset["writes"] + 1)
        assert accepted["preferred"] != initial["preferred"]
        A.press_keys("F8")
        _split(inst, "字段", lambda state: state["focused"] == "true")
        A.press_keys("Control_L", "Home")
        keyboard_reset = _split(inst, "字段", lambda state: _settled(state)
                                and state["preferred"] == initial["preferred"])
        expect(field_names(page) == ["field_1"] and "selected" in A.states(field_cells(page)[0].get_parent()),
               "分隔键盘操作保留草稿与当前字段选区")
        _record(inst, "native keyboard split actions", accepted=accepted, reset=keyboard_reset,
                rpc_delta=len(_rpc(inst)) - len(stable))
    assert _rpc(inst) == stable

    with step("independent_design_tab_preference"):
        A.window_action(frame, "win.tab-1")
        _wait_list_loaded(inst)
        _new_design(frame)
        second = _split(inst, "字段", lambda state: _settled(state)
                        and state["instance"] != initial["instance"])
        expect(second["preferred"] == initial["preferred"] and second["writes"] == 0,
               "第二个草稿使用各自的初始分隔偏好", second)
        moved = _drag(inst, "字段", second)
        stable = _rpc(inst)
        for tab_index, profile in ((2, initial), (3, moved)):
            A.window_action(frame, f"win.tab-{tab_index}")
            _split(inst, "字段", lambda state: _settled(state)
                   and state["instance"] == profile["instance"]
                   and state["preferred"] == profile["preferred"])
        assert _rpc(inst) == stable
        _record(inst, "independent design tab split preferences",
                first=keyboard_reset["preferred"], second=moved["preferred"], rpc_delta=0)


def test_design_isolates_data_sql_and_objects_page_bars(ui_instance):
    """table_design.workspace, status_bar.row1, status_bar.row2.sql, data_page, tabs.query.results.toolbar, objects_page.footer."""
    inst = ui_instance("s28_r1_bars")
    frame = _start(inst)
    A.mouse_click(A.find_one(_objects_grid(frame), role_in=("label",), name="widgets"), count=2)
    A.wait_until(lambda: _visible(frame, "下一页"), 15, "实际数据页有分页操作")
    query = ops.open_sql_page(frame)
    ops.write_sql(query, "SELECT 1 AS s28_bar_probe;")
    ops.execute_sql(query)
    A.wait_until(lambda: _visible(frame, "查询结果工具栏"), 15, "SQL 返回结果工具栏")
    _browse_tables(frame)
    _wait_list_loaded(inst)
    A.wait_until(lambda: _visible(frame, "对象列表状态"), 15, "对象页面状态可见")
    _new_design(frame)
    design_tab = 4
    states = ((2, "下一页"), (3, "查询结果工具栏"), (1, "对象列表状态"))
    with step("independent_page_controls_restore_on_tab_switch"):
        for tab_index, expected in states:
            for _, bar in states:
                assert not _visible(frame, bar)
            global_status = A.find_one(frame, role_in=("grouping",), name="全局状态栏", timeout=10)
            A.find_one(global_status, role_in=("button",), name="MCP · 已禁用", timeout=8)
            assert not ops.sql_summary(frame)
            assert set(ops.labels(global_status)) <= {"MCP · 已禁用"}
            A.window_action(frame, f"win.tab-{tab_index}")
            A.wait_until(lambda: _visible(frame, expected), 15, f"切换返回恢复 {expected}")
            if tab_index == 1:
                assert not ops.sql_summary(frame)
            else:
                A.wait_until(lambda: ops.sql_summary(frame), 8, "数据或查询摘要已恢复")
            A.window_action(frame, f"win.tab-{design_tab}")
            A.wait_until(lambda: _visible(frame, "表设计子页"), 10, "返回设计工作区")
