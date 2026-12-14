"""S28 table designer index reads, local operations, and field dependency safety."""

import adapter as A
import pytest
from ops import expect, step
from test_15_refresh_regressions import _wait_list_loaded
from test_40_table_design import (
    button, design_from_objects, field_names, read_schema, rename_field, undo_design,
)
from test_42_design_dependencies import open_table, select_field, switch

pytestmark = pytest.mark.sql


def show_section(page, name):
    switch(page, name)
    return A.wait_until(
        lambda: next((item for item in A.query(page, role_in=("grouping",), name=name)
                      if "showing" in A.states(item)), None),
        10, f"已切换到{name}子页",
    )


def index_grid(section):
    return A.find_one(section, role_in=("tree table", "table"), name="索引列表", timeout=10)


def index_cell(section, text):
    return A.find_one(index_grid(section), role_in=("table cell",), name=text, timeout=10)


def choose_index(section, name):
    cell = index_cell(section, name)
    labels = A.query(cell, role_in=("label",), name=name)
    A.mouse_click(labels[0] if labels else cell)
    row = cell.get_parent()
    A.wait_until(lambda: "selected" in A.states(row), 8, f"已选择索引 {name}")


def choose_index_value(parent, label, value):
    picker = A.find_one(parent, role_in=("combo box",), name=label, timeout=10)
    trigger = A.find_one(picker, role_in=("toggle button",))
    current = A.find_one(trigger, role_in=("label",), timeout=10)
    if A.nm(current) == value:
        return
    A.click(trigger)
    A.wait_until(lambda: "expanded" in A.states(picker), 8, f"已展开 {label}")
    menu = A.find_one(picker, role_in=("list box",), timeout=10)

    def choices():
        return [A.nm(text) for text in A.query(menu, role_in=("label",))
                if "showing" in A.states(text)]

    A.wait_until(lambda: value in choices(), 8, f"弹层包含 {value}")
    search = A.query(menu, role_in=("entry", "text"))
    if search:
        A.wait_until(lambda: "focused" in A.states(search[0]), 8, "搜索输入已获得焦点")
        for key in value:
            if key == "_":
                A.press_keys("Shift_L", "minus")
            else:
                A.press_keys(key)
        A.wait_until(lambda: choices() == [value], 8, f"筛选出 {value}")
        A.press_keys("Down")
    else:
        names = choices()
        expect(names[-1] == value, f"{value} 是当前菜单的最后一个选项", names)
        A.press_keys("End")
        option = A.find_one(menu, role_in=("label",), name=value, timeout=10)
        row = option.get_parent()
        while A.role(row) != "list item":
            row = row.get_parent()
        A.wait_until(lambda: "focused" in A.states(row), 8, f"End 聚焦 {value}")
    A.press_keys("Return")
    A.wait_until(
        lambda: "expanded" not in A.states(picker)
        and A.query(trigger, role_in=("label",), name=value),
        8, f"{label} 已选中 {value}",
    )


def test_sqlite_composite_index_and_cross_page_undo(ui_instance):
    """table_design.indexes, table_design.workspace, table_design.fields.actions, tabs.close_dialog."""
    inst, page, before = open_table(ui_instance, "s28_indexes", "index_samples", """
        CREATE TABLE index_samples(a INTEGER, b INTEGER, c TEXT, PRIMARY KEY (a,b));
        CREATE UNIQUE INDEX ux_combo ON index_samples(b DESC, a ASC);
        CREATE INDEX ix_text ON index_samples(c COLLATE NOCASE ASC);
    """, ["a", "b", "c"])

    with step("ordered_keys_are_independent_of_field_grid_and_follow_rename"):
        indexes = show_section(page, "索引")
        index_cell(indexes, "ux_combo")
        index_cell(indexes, "b 降序, a 升序")
        fields = show_section(page, "字段")
        select_field(page, "b")
        A.click(button(fields, "下移字段"))
        A.wait_until(lambda: field_names(page) == ["a", "c", "b"], 10, "字段已下移")
        indexes = show_section(page, "索引")
        index_cell(indexes, "b 降序, a 升序")
        fields = show_section(page, "字段")
        select_field(page, "b")
        rename_field(page, "renamed")
        indexes = show_section(page, "索引")
        index_cell(indexes, "renamed 降序, a 升序")
        undo_design(page)
        index_cell(indexes, "b 降序, a 升序")

    with step("index_changes_are_atomic_local_draft_operations"):
        A.click(button(indexes, "添加索引"))
        editor = A.find_one(page, role_in=("grouping",), name="索引属性", timeout=10)
        name = A.find_one(editor, role_in=("entry", "text"), name="索引名称", timeout=10)
        A.set_text(name, "ux_local")
        unique = A.find_one(editor, role_in=("check box",), name="唯一索引", timeout=10)
        A.press_keys("Tab")
        A.wait_until(lambda: "focused" in A.states(unique), 8, "Tab 可进入唯一索引复选框")
        A.press_keys("space")
        A.wait_until(lambda: "checked" in A.states(unique), 8, "唯一索引已勾选")
        for field in ("c", "a"):
            choose_index_value(editor, "索引字段", field)
            A.click(button(editor, "添加索引字段"))
        part_a = A.find_one(editor, role_in=("grouping",), name="索引字段 a", timeout=10)
        choose_index_value(part_a, "索引排序方向", "降序")
        A.click(button(part_a, "上移索引字段"))
        A.click(button(editor, "应用到草稿"))
        added = index_cell(indexes, "ux_local")
        A.find_one(added.get_parent(), role_in=("table cell",), name="是", timeout=10)
        index_cell(indexes, "a 降序, c 升序")
        choose_index(indexes, "ux_local")
        A.click(button(indexes, "移除索引"))
        A.wait_gone(lambda: A.query(index_grid(indexes), role_in=("table cell",), name="ux_local"),
                    10, "移除索引只影响本地草稿")
        undo_design(page)
        index_cell(indexes, "ux_local")

        fields = show_section(page, "字段")
        select_field(page, "c")
        remove = button(fields, "移除字段")
        expect("sensitive" not in A.states(remove), "有索引依赖的字段不可直接删除")
        undo_design(page)
        indexes = show_section(page, "索引")
        A.wait_gone(lambda: A.query(index_grid(indexes), role_in=("table cell",), name="ux_local"),
                    10, "从字段页撤销上一条索引编辑")
        undo_design(page)
        show_section(page, "字段")
        A.wait_until(lambda: field_names(page) == ["a", "b", "c"], 10,
                     "撤销字段重排只恢复网格顺序")

    with step("index_draft_close_guard_and_zero_ddl"):
        indexes = show_section(page, "索引")
        choose_index(indexes, "ix_text")
        A.click(button(indexes, "编辑索引"))
        editor = A.find_one(page, role_in=("grouping",), name="索引属性", timeout=10)
        entry = A.find_one(editor, role_in=("entry", "text"), name="索引名称", timeout=10)
        A.set_text(entry, "ix_local_text")
        part_c = A.find_one(editor, role_in=("grouping",), name="索引字段 c", timeout=10)
        choose_index_value(part_c, "排序规则", "RTRIM")
        A.click(button(editor, "应用到草稿"))
        index_cell(indexes, "ix_local_text")
        A.find_one(indexes, role_in=("label",), name_contains="排序规则 = RTRIM", timeout=10)
        A.press_keys("Control_L", "w")
        dialog = A.wait_dialog(inst.app, "关闭标签？")
        A.click(button(dialog, "取消"))
        A.wait_gone(lambda: A.find_dialog(inst.app, "关闭标签？"), 10, "取消关闭保留设计")
        index_cell(indexes, "ix_local_text")
        expect(read_schema(inst.db) == before, "SQLite 实际索引、名称、定义和 schema_version 均未改变")
        log = inst.log_text()
        expect(all(f"[db-rpc] {method}" not in log
                   for method in ("ApplyPlan", "PreviewPlan", "ExecuteQuery")),
               "索引草稿完全没有派发结构写入")


def test_sqlite_expression_and_partial_indexes_preserve_native_dependency(ui_instance):
    """table_design.indexes, table_design.fields.grid, table_design.fields.actions."""
    inst, page, before = open_table(ui_instance, "s28_opaque_indexes", "index_samples", """
        CREATE TABLE index_samples(a INTEGER, b INTEGER, c TEXT);
        CREATE INDEX ix_expression ON index_samples(lower(c));
        CREATE INDEX ix_partial ON index_samples(a DESC) WHERE b > 0;
    """, ["a", "b", "c"])

    with step("special_index_expressions_are_visible_but_read_only"):
        indexes = show_section(page, "索引")
        choose_index(indexes, "ix_expression")
        A.find_one(indexes, role_in=("label", "text"), name_contains="lower(c)", timeout=10)
        expect("sensitive" not in A.states(button(indexes, "编辑索引")),
               "表达式索引不可转换为普通索引")
        choose_index(indexes, "ix_partial")
        A.find_one(indexes, role_in=("label", "text"), name_contains="WHERE b > 0", timeout=10)
        expect("sensitive" not in A.states(button(indexes, "移除索引")),
               "部分索引不能从普通索引草稿移除")
        fields = show_section(page, "字段")
        select_field(page, "b")
        expect("sensitive" not in A.states(button(fields, "移除字段")),
               "原生索引谓词依赖阻止不安全的字段删除")
        expect(read_schema(inst.db) == before, "特殊索引及真实结构未变")


def test_mariadb_index_order_prefix_and_local_capabilities(ui_instance, monkeypatch, request):
    """table_design.indexes, table_design.workspace."""
    import json
    from pathlib import Path
    import subprocess

    import ops
    from test_15_refresh_regressions import _browse_tables

    path = request.config.getoption("--s27-mariadb-fixture")
    if not path:
        pytest.skip("需要隔离 MariaDB 合成夹具")
    fixture = json.loads(Path(path).read_text())
    port = fixture["port"]
    admin = [fixture["client"], "--no-defaults", f"--socket={fixture['socket']}",
             "--batch", "--skip-column-names"]

    def readback(sql):
        return subprocess.check_output([*admin, "-e", sql], text=True, timeout=10)

    assert readback("SELECT @@bind_address, @@port").strip() == f"127.0.0.1\t{port}"
    existing = "SHOW CREATE TABLE s27_design.design_structures"
    special = "SHOW CREATE TABLE s27_design.design_index_samples"
    before = (readback(existing), readback(special))

    monkeypatch.setenv("SQARVO_S28_FIXTURE_PASSWORD", "s27_fixture_only")
    inst = ui_instance("s28_mariadb_indexes")
    profile = inst.home / "s28-index-profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": port,
        "username": "s27_designer", "database": "s27_design", "tls_mode": "disabled",
    }))
    inst.start(extra_args=("--qa-profile", str(profile),
                           "--qa-password-env", "SQARVO_S28_FIXTURE_PASSWORD",
                           "--qa-tree-expand", "s27_design", "--qa-tree-select-group", "tables",
                           "--lang", "zh", "--window-size", "1440x850"))
    frame = inst.frame()
    ops.wait_connected(frame, f"127.0.0.1:{port}", timeout=40)
    _wait_list_loaded(inst)

    with step("mariadb_regular_index_edit_keeps_order_and_capability_boundary"):
        page = design_from_objects(frame, "design_structures")
        A.wait_until(lambda: field_names(page)[:3] == ["a", "b", "payload"], 15, "MariaDB 实际字段")
        indexes = show_section(page, "索引")
        choose_index(indexes, "idx_s28_normal")
        index_cell(indexes, "payload 降序, a 升序")
        A.click(button(indexes, "编辑索引"))
        editor = A.find_one(page, role_in=("grouping",), name="索引属性", timeout=10)
        entry = A.find_one(editor, role_in=("entry", "text"), name="索引名称", timeout=10)
        expect(not A.query(editor, role_in=("combo box",), name="排序规则"),
               "MariaDB 索引编辑不提供 SQLite 每键排序规则")
        A.set_text(entry, "idx_mariadb_local")
        A.click(button(editor, "应用到草稿"))
        index_cell(indexes, "idx_mariadb_local")
        undo_design(page)
        index_cell(indexes, "idx_s28_normal")

    with step("mariadb_unique_constraint_backing_and_prefix_stay_read_only"):
        _browse_tables(frame)
        _wait_list_loaded(inst)
        page = design_from_objects(frame, "design_index_samples")
        A.wait_until(lambda: field_names(page)[:3] == ["a", "b", "payload"], 15, "MariaDB 前缀样本已读")
        indexes = show_section(page, "索引")
        choose_index(indexes, "uq_s28_pair")
        index_cell(indexes, "b 降序, a 升序")
        index_cell(indexes, "UNIQUE 约束索引")
        expect("sensitive" not in A.states(button(indexes, "编辑索引")),
               "UNIQUE 约束的支撑索引受到保护")
        choose_index(indexes, "idx_s28_prefix")
        A.find_one(indexes, role_in=("label",), name_contains="prefix_length = 12", timeout=10)
        expect("sensitive" not in A.states(button(indexes, "编辑索引")),
               "MariaDB 前缀索引原生属性保留并受保护")
        A.click(button(indexes, "添加索引"))
        editor = A.find_one(page, role_in=("grouping",), name="索引属性", timeout=10)
        picker = A.find_one(editor, role_in=("combo box",), name="索引字段", timeout=10)
        A.click(A.find_one(picker, role_in=("toggle button",)))
        A.wait_until(lambda: "expanded" in A.states(picker), 8, "MariaDB 索引字段选择器展开")
        expect(not A.query(picker, role_in=("label",), name="body"),
               "TEXT 字段需要前缀时不出现在整个字段索引的选择器")
        A.press_keys("Escape")
        A.click(button(editor, "取消"))
        expect((readback(existing), readback(special)) == before,
               "真实 MariaDB 结构和索引定义从未修改")
        expect(all(method not in inst.log_text() for method in ("PreviewPlan", "ApplyPlan", "ExecuteQuery")),
               "MariaDB 索引草稿只使用结构读取")
