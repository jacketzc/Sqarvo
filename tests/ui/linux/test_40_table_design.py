"""S27 real SQLite table designer workflows on the isolated GTK runner."""

from __future__ import annotations

import json
import os
from pathlib import Path
import sqlite3

import adapter as A
import ops
import pytest
from ops import expect, step
from test_14_inspector_no_cache import _inspector
from test_15_refresh_regressions import (
    _browse_tables, _objects_grid, _objects_page, _start, _wait_list_loaded,
)

pytestmark = pytest.mark.sql


def designer(frame):
    return A.find_one(frame, role_in=("grouping",), name="表结构设计器", timeout=15)


def button(root, name):
    return A.find_one(root, role_in=("button",), name=name, timeout=10)


def design_navigation(page):
    return A.find_one(page, role_in=("grouping", "page tab list"), name="表设计子页", timeout=10)


def design_section(page, name):
    tab = A.find_one(design_navigation(page),
                     role_in=("toggle button", "radio button", "page tab"), name=name, timeout=10)
    A.mouse_click(tab)
    A.wait_until(lambda: {"checked", "pressed", "selected"} & A.states(tab),
                 8, f"选中 {name} 子页")
    return A.wait_until(lambda: next((
        node for node in A.query(page, role_in=("grouping",), name=name)
        if "showing" in A.states(node)
    ), None), 10, f"可访问 {name} 子页")


def undo_design(page):
    tabs = design_navigation(page)
    active = A.wait_until(lambda: next((
        node for node in A.query(tabs, role_in=("toggle button", "radio button", "page tab"))
        if {"checked", "pressed", "selected"} & A.states(node)
    ), None), 8, "找到选中的设计子页")
    A.mouse_click(active)
    A.wait_until(lambda: "focused" in A.states(active), 8, "焦点回到设计工作区")
    A.press_keys("Control_L", "z")


def grid(page):
    return A.find_one(page, role_in=("tree table", "table"), name="字段网格", timeout=10)


def field_cells(page, column="名称"):
    rows = A.query(grid(page), role_in=("table row",))
    header = next(row for row in rows if A.query(row, role_in=("filler",), name=column))
    header_cells = [cell for cell in A.children(header) if A.role(cell) == "filler"]
    position = [A.nm(cell) for cell in header_cells].index(column)
    body_cells = [[cell for cell in A.children(row) if A.role(cell) == "table cell"]
                  for row in rows]
    return [cells[position] for cells in body_cells if len(cells) > position]


def field_names(page):
    return [A.text_value(node) or A.nm(node) for node in field_cells(page)]


def table_name(page):
    return A.find_one(page, role_in=("entry", "text"), name="表名称", timeout=10)


def properties(page):
    return A.find_one(page, role_in=("grouping",), name="字段属性", timeout=10)


def property_name(page):
    return A.find_one(properties(page), role_in=("entry", "text"), name="名称", timeout=10)


def rename_field(page, name):
    entry = property_name(page)
    A.mouse_click(entry)
    A.set_text(entry, name)
    A.press_keys("Return")
    A.wait_until(lambda: name in field_names(page), 10, f"字段名更改为 {name}")


def rename_field_inline(page, prior, name):
    cell = next(cell for cell in field_cells(page) if A.nm(cell) == prior)
    label = A.find_one(cell, role_in=("label",), name=prior)
    A.mouse_click(label)
    A.wait_gone(lambda: A.query(cell, role_in=("label",), name=prior),
                8, "原生网格名称已进入内联编辑")
    A.press_keys("Control_L", "a")
    for char in name:
        A.press_keys(char)
    A.press_keys("Return")
    A.wait_until(lambda: name in field_names(page), 10, f"内联字段名更改为 {name}")


def object_menu(frame, label, action):
    return ops.click_tree_until(
        label,
        lambda: next((menu for menu in A.query(frame, role_in=("menu",))
                      if action in A.action_names(menu)), None),
        button=3, what=f"对象菜单包含 {action}",
    )


def design_from_objects(frame, name):
    menu = object_menu(frame, lambda: A.find_one(_objects_grid(frame),
                                                 role_in=("label",), name=name),
                       "ctx.design-table")
    A.mouse_click(A.find_one(menu, role_in=("menu item",), name="设计表"))
    return designer(frame)


def read_schema(db):
    with sqlite3.connect(f"{db.as_uri()}?mode=ro", uri=True) as conn:
        return (conn.execute("PRAGMA schema_version").fetchone(),
                conn.execute("SELECT type, name, sql FROM sqlite_schema ORDER BY name").fetchall())


def test_existing_table_design_keeps_browse_and_reuses_workspace(ui_instance):
    """table_design.workspace, table_design.fields, table_design.fields.grid, object_tree.ctx_menu.commands, tabs.strip.tab, inspector.object.info."""
    inst = _start(ui_instance, "s27_existing", "--qa-tree-select-group", "tables",
                  "--window-size", "1440x850")
    frame = inst.frame()
    _wait_list_loaded(inst)
    before = read_schema(inst.db)

    with step("browse_and_design_are_independent"):
        A.mouse_click(A.find_one(_objects_grid(frame), role_in=("label",), name="widgets"), count=2)
        A.wait_until(lambda: "widgets @" in A.nm(frame), 15, "已有表的数据标签")
        _browse_tables(frame)
        _wait_list_loaded(inst)
        page = design_from_objects(frame, "widgets")
        A.wait_until(lambda: field_names(page) == ["id", "name", "qty"], 15,
                     "真实 SQLite 字段顺序")
        section = A.find_one(page, role_in=("grouping",), name="字段", timeout=10)
        expect(A.query(section, role_in=("tree table",), name="字段网格"), "字段容器包含原生网格")
        expect(A.query(section, role_in=("grouping",), name="字段属性"), "字段容器包含当前字段属性")
        name = table_name(page)
        expect(A.text_value(name) == "widgets", "设计标签显示真实表名")
        expect("editable" not in A.states(name), "已有表名称为只读")
        A.mouse_click(name)
        A.wait_until(lambda: "focused" in A.states(name), 8, "只读表名称仍可获得焦点")
        A.press_keys("End")
        A.press_keys("x")
        expect(A.text_value(name) == "widgets", "已有表名称不接受键盘修改")
        expect(any(A.nm(tab) == "widgets" for tab in A.query(frame, role_in=("page tab",))),
               "数据标签仍存在")
        inspector = _inspector(frame)
        A.find_one(inspector, role_in=("label",), name="widgets", timeout=10)
        A.find_one(inspector, role_in=("button",), name="qty · INTEGER", timeout=10)

    with step("reopen_same_table_from_tree"):
        row = ops.find_row(frame, "widgets", "表", timeout=15)
        menu = object_menu(frame, lambda: A.find_one(row, role_in=("label",), name="widgets"),
                           "ctx.design-table")
        A.mouse_click(A.find_one(menu, role_in=("menu item",), name="设计表"))
        A.wait_until(lambda: field_names(designer(frame)) == ["id", "name", "qty"], 15,
                     "重复打开后同一设计页保有结构")
        design_tabs = [A.nm(tab) for tab in A.query(frame, role_in=("page tab",))
                       if "widgets" in A.nm(tab) and "设计" in A.nm(tab)]
        expect(len(design_tabs) == 1, "同一实际对象只打开一个设计标签", design_tabs)
        expect(read_schema(inst.db) == before, "读取设计前后真实 SQLite 结构一致")


def test_new_drafts_are_independent_editable_and_guarded(ui_instance):
    """table_design.workspace, table_design.fields.grid, table_design.fields.actions, table_design.fields.properties, objects_page.toolbar, objects_page.toolbar.new_table, tabs.close_dialog."""
    inst = _start(ui_instance, "s27_new", "--qa-tree-select-group", "tables",
                  "--window-size", "1440x850")
    frame = inst.frame()
    _wait_list_loaded(inst)
    before = read_schema(inst.db)

    with step("add_reorder_remove_and_undo_local_fields"):
        A.click(button(_objects_page(frame), "新建表"))
        page = designer(frame)
        name = table_name(page)
        A.mouse_click(name)
        A.set_text(name, "s27_local_only")
        A.press_keys("Return")
        add = button(page, "添加字段")
        A.wait_enabled(add, 15)
        A.click(add)
        first = A.wait_until(lambda: field_names(page), 10, "首列已经加入草稿")
        A.click(add)
        original = A.wait_until(lambda: fields if len(fields := field_names(page)) == 2 else None,
                                10, "新增第二列")
        expect(original[0] == first[0] and original[0] != original[1], "新增列拥有独立名称")
        A.click(button(page, "上移字段"))
        A.wait_until(lambda: field_names(page) == original[::-1], 10, "上移改变字段顺序")
        A.click(button(page, "移除字段"))
        A.wait_until(lambda: field_names(page) == original[:1], 10, "移除选中列")
        undo_design(page)
        A.wait_until(lambda: field_names(page) == original[::-1], 10, "撤销移除")
        undo_design(page)
        A.wait_until(lambda: field_names(page) == original, 10, "撤销上移")
        rename_field(page, "local_field")
        undo_design(page)
        A.wait_until(lambda: field_names(page) == original, 10, "撤销字段属性修改")
        rename_field_inline(page, original[0], "inlinefield")
        undo_design(page)
        A.wait_until(lambda: field_names(page) == original, 10, "撤销字段内联修改")
        A.find_one(page, role_in=("label", "status"), name="未保存草稿", timeout=10)
        tab = A.find_one(frame, role_in=("page tab",), name="s27_local_only", timeout=10)
        A.wait_until(lambda: "有未保存的更改" in A.description(tab), 8, "草稿标签语义暴露未保存状态")

    with step("new_draft_does_not_replace_and_cancel_close_keeps_changes"):
        _browse_tables(frame)
        _wait_list_loaded(inst)
        A.click(button(_objects_page(frame), "新建表"))
        fresh = designer(frame)
        expect(A.text_value(table_name(fresh)) != "s27_local_only", "另建标签不继承旧草稿")
        expect(field_names(fresh) == [], "另建草稿初始字段独立")
        A.press_keys("Control_L", "w")
        A.wait_gone(lambda: A.query(frame, role_in=("page tab",), name="新建表"),
                    10, "关闭空白草稿无需确认")
        _objects_page(frame)
        old = A.find_one(frame, role_in=("page tab",), name_contains="s27_local_only", timeout=10)
        A.mouse_click(old)
        page = designer(frame)
        expect(field_names(page) == original, "切换后保留旧草稿的字段顺序")
        A.press_keys("Control_L", "w")
        dialog = A.wait_dialog(inst.app, "关闭标签？")
        A.click(button(dialog, "取消"))
        A.wait_gone(lambda: A.find_dialog(inst.app, "关闭标签？"), 10, "取消关闭已生效")
        expect(field_names(page) == original, "取消关闭保留字段和表名")
        expect(A.text_value(table_name(page)) == "s27_local_only", "草稿表名没有更换")
        A.press_keys("Control_L", "w")
        dialog = A.wait_dialog(inst.app, "关闭标签？")
        A.click(button(dialog, "放弃更改并关闭"))
        A.wait_gone(lambda: A.query(frame, role_in=("page tab",), name_contains="s27_local_only"),
                    10, "明确放弃后关闭设计标签")
        expect(read_schema(inst.db) == before, "本地设计编辑、撤销和关页均未派发 DDL")
        dispatched = inst.log_text()
        expect(all(f"[qa.rpc] dispatch {method}" not in dispatched
                   for method in ("ApplyPlan", "PreviewPlan", "Execute")),
               "新建表本地设计从未请求 SQL 或结构计划")


def test_sqlite_native_and_generated_fields_are_protected(ui_instance):
    """table_design.fields.grid, table_design.fields.actions, table_design.fields.properties."""
    inst = ui_instance("s27_generated")
    with sqlite3.connect(inst.db) as conn:
        conn.execute("CREATE TABLE s27_native (id INTEGER, source TEXT, "
                     "generated TEXT GENERATED ALWAYS AS (lower(source)) STORED, "
                     "native custom_type DEFAULT (random()))")
    before = read_schema(inst.db)
    inst.start(autoconnect=True, extra_args=("--qa-tree-expand", "main",
               "--qa-tree-select-group", "tables", "--window-size", "1440x850"))
    frame = inst.frame()
    _wait_list_loaded(inst)
    page = design_from_objects(frame, "s27_native")
    A.wait_until(lambda: field_names(page) == ["id", "source", "generated", "native"], 15,
                 "投影生成列及原生声明类型列")

    with step("immutable_native_columns_do_not_lose_definition"):
        for protected in ("generated", "native"):
            selected = next(cell for cell in field_cells(page)
                            if (A.text_value(cell) or A.nm(cell)) == protected)
            row = selected
            while A.role(row) != "table row":
                row = row.get_parent()
            number = next(cell for cell in A.query(row, role_in=("label",)) if A.nm(cell).isdigit())
            A.mouse_click(number)
            A.wait_until(lambda: "selected" in A.states(row), 10, f"选中受保护列 {protected}")
            remove = button(page, "移除字段")
            A.wait_until(lambda: "sensitive" not in A.states(remove), 10,
                         f"{protected} 显式禁止删除")
        expect(read_schema(inst.db) == before, "生成列及原生默认表达式仍由 SQLite 原样回读")


def record_design_allocations(inst, page, tier, theme, viewport, selected=None):
    """Record native allocations for manual review without geometry assertions."""
    def measure(node):
        bounds = A.Atspi.Component.get_extents(node, A.Atspi.CoordType.WINDOW)
        return {
            "role": A.role(node), "name": A.nm(node), "x": bounds.x, "y": bounds.y,
            "width": bounds.width, "height": bounds.height,
            "center_y": bounds.y + bounds.height / 2,
        }

    requested_roles = (
        "grouping", "panel", "scroll pane", "split pane", "toggle button",
        "radio button", "page tab", "tool bar", "toolbar", "button", "entry", "text", "combo box",
        "check box", "label", "tree table", "table",
    )
    nodes = {}
    for name in ("字段", "索引", "约束", "选项"):
        content = design_section(page, name)
        if selected and name in selected:
            cell = A.find_one(content, role_in=("table cell",), name=selected[name], timeout=8)
            A.mouse_click(cell)
            A.wait_until(lambda: "selected" in A.states(cell.get_parent()), 8,
                         f"选中 {name} 原生记录")
        nodes[name] = [measure(content)] + [
            measure(node) for node in A.query(content, role_in=requested_roles)
            if "showing" in A.states(node) and (A.nm(node) or A.role(node) in ("scroll pane", "split pane"))
        ]
    navigation = design_navigation(page)
    row = navigation.get_parent()
    record = {
        "tier": tier, "theme": theme, "viewport": viewport,
        "workspace": measure(page), "name": measure(table_name(page)),
        "name_row": measure(table_name(page).get_parent().get_parent()),
        "navigation_row": measure(row), "navigation": [
            measure(node) for node in A.query(navigation, role_in=("toggle button", "radio button", "page tab"))
        ],
        "pages": nodes,
        "split": [line for line in inst.log_text().splitlines() if line.startswith("[qa.design-split]")][-12:],
    }
    target = Path(os.environ["SQARVO_UI_ARTIFACTS"]) / "s28-r1-allocations.jsonl"
    with target.open("a", encoding="utf-8") as stream:
        stream.write(json.dumps(record, ensure_ascii=False) + "\n")


@pytest.mark.parametrize("tier", ("compact", "comfortable", "large"))
@pytest.mark.parametrize("theme", ("dark", "light"))
def test_design_edit_reachable_in_narrow_workspaces(ui_instance, monkeypatch, tier, theme):
    """table_design.workspace, table_design.fields.actions, table_design.fields.properties, table_design.indexes, table_design.constraints, table_design.options."""
    monkeypatch.setenv("SQARVO_QA_DESIGN_SPLIT", "1")
    inst = _start(ui_instance, "s27_narrow", "--qa-tree-select-group", "tables",
                  "--tier", tier, "--window-size", "1560x940", "--theme", theme,
                  "--qa-design-layout-container")
    frame = inst.frame()
    _wait_list_loaded(inst)
    A.click(button(_objects_page(frame), "新建表"))
    page = designer(frame)
    add = button(page, "添加字段")
    A.wait_enabled(add, 15)
    name = table_name(page)
    expect("editable" in A.states(name), "新建草稿表名称可编辑")
    A.mouse_click(name)
    A.set_text(name, "usable_table_name_in_narrow_workspaces")
    A.press_keys("Return")
    A.find_one(frame, role_in=("page tab",), name="usable_table_name_in_narrow_workspaces",
               timeout=10)
    A.mouse_click(add)
    A.wait_until(lambda: field_names(page), 10, "窄工作区可添加一列")
    rename_field(page, "usable_in_narrow_workspaces")
    undo_design(page)
    A.wait_until(lambda: "usable_in_narrow_workspaces" not in field_names(page), 10,
                 "窄工作区可操作字段属性并撤销")
    record_design_allocations(inst, page, tier, theme, "compact-workspace")


@pytest.mark.parametrize("tier", ("compact", "comfortable", "large"))
def test_design_record_wide_native_allocations(ui_instance, monkeypatch, tier):
    """table_design.workspace remains functional in the normal viewport at each density."""
    monkeypatch.setenv("SQARVO_QA_DESIGN_SPLIT", "1")
    inst = ui_instance("s28r1_wide")
    with sqlite3.connect(inst.db) as db:
        db.executescript(
            "CREATE TABLE design_allocations (a INTEGER, b INTEGER, c VARCHAR(48), "
            "PRIMARY KEY (b,a)); CREATE INDEX design_allocation_key ON design_allocations (a,b DESC);"
        )
    inst.start(autoconnect=True, extra_args=(
        "--qa-tree-expand", "main", "--qa-tree-select-group", "tables", "--tier", tier,
        "--window-size", "1560x940", "--theme", "dark",
    ))
    frame = inst.frame()
    _wait_list_loaded(inst)
    page = design_from_objects(frame, "design_allocations")
    A.wait_until(lambda: field_names(page)[:3] == ["a", "b", "c"], 10, "已读取实际表结构")
    record_design_allocations(inst, page, tier, "dark", "normal-workspace",
                              {"索引": "design_allocation_key", "约束": "主键"})


def test_design_live_view_changes_keep_draft_and_split(ui_instance, monkeypatch):
    """table_design.workspace, table_design.fields, shell.density, shell.theme, shell.layout."""
    from test_10_layout import layout_button, pressed
    from test_28_sql_workspace_layout import _rpc
    from test_43_design_chrome import _drag, _settled, _split

    monkeypatch.setenv("SQARVO_QA_DESIGN_SPLIT", "1")
    inst = _start(ui_instance, "s28r1_view_changes", "--qa-tree-select-group", "tables",
                  "--window-size", "1440x850", "--theme", "dark", "--tier", "compact")
    frame = inst.frame()
    _wait_list_loaded(inst)
    original = read_schema(inst.db)
    A.click(button(_objects_page(frame), "新建表"))
    page = designer(frame)
    add = button(page, "添加字段")
    A.wait_enabled(add, 15)
    A.click(add)
    names = A.wait_until(lambda: field_names(page), 10, "本地草稿已更新")
    _split(inst, "字段", _settled)
    before = _rpc(inst)
    changed = _drag(inst, "字段", _split(inst, "字段", _settled))

    def verify_draft():
        _split(inst, "字段", lambda state: _settled(state)
               and state["preferred"] == changed["preferred"] and state["writes"] == changed["writes"])
        assert field_names(page) == names

    with step("live_density_and_theme_do_not_reload_the_design"):
        for theme, dark in (("light", "false"), ("dark", "true")):
            offset = len(inst.log_text())
            A.window_action(frame, f"win.theme-{theme}")
            A.wait_until(lambda: f"[theme] 样式重载：dark={dark}" in inst.log_text()[offset:],
                         10, "原生主题状态已切换")
            verify_draft()
        for tier in ("comfortable", "large", "compact"):
            offset = len(inst.log_text())
            A.window_action(frame, f"win.tier-{tier}")
            A.wait_until(lambda: f"[tier] 档位 {tier} 已记入" in inst.log_text()[offset:],
                         10, "原生密度状态已切换")
            verify_draft()
        focus = layout_button(frame, "专注模式")
        for active in (True, False):
            A.click(focus)
            A.wait_until(lambda: pressed(frame, "专注模式") == active, 10, "工作区布局已切换")
            verify_draft()
    assert _rpc(inst) == before
    assert read_schema(inst.db) == original
