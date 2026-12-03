"""S28 constraints and table options through the real isolated GTK application."""

import json
from pathlib import Path
import sqlite3
import subprocess

import adapter as A
import ops
import pytest
from test_15_refresh_regressions import _objects_page, _wait_list_loaded
from test_30_completion_lifecycle import select_item
from test_40_table_design import (
    button, design_from_objects, designer, field_names, read_schema, rename_field_inline, undo_design,
)

pytestmark = pytest.mark.sql


def section(page, title):
    tab = A.find_one(page, role_in=("page tab", "toggle button", "button", "radio button"),
                     name=title, timeout=10)
    A.mouse_click(tab)
    return A.wait_until(lambda: next(
        (node for node in A.query(page, role_in=("grouping",), name=title)
         if "showing" in A.states(node)), None), 10, f"{title}页面已显示")


def cell(root, value):
    return A.find_one(root, role_in=("table cell",), name=value, timeout=10)


def label(root, value):
    return A.find_one(root, role_in=("label",), name=value, timeout=10)


def action(root, name):
    return A.find_one(root, role_in=("button", "toggle button"), name=name, timeout=10)


def assert_zero_ddl(inst):
    for method in ("ApplyPlan", "PreviewPlan", "ExecuteQuery"):
        assert method not in inst.log_text(), method


def start_sqlite(inst):
    inst.start(autoconnect=True, extra_args=("--qa-tree-expand", "main",
               "--qa-tree-select-group", "tables", "--window-size", "1440x850", "--lang", "zh"))
    _wait_list_loaded(inst)
    return inst.frame()


def test_sqlite_constraints_follow_fields_and_block_dependent_delete(ui_instance):
    """table_design.constraints, table_design.fields.grid, table_design.fields.actions."""
    inst = ui_instance("s28_sqlite_references")
    with sqlite3.connect(inst.db) as connection:
        connection.executescript("""
            CREATE TABLE design_parent (parent_a INTEGER, parent_b INTEGER,
                PRIMARY KEY(parent_b, parent_a));
            CREATE TABLE design_child (a INTEGER, b INTEGER, note TEXT,
                PRIMARY KEY(b, a), UNIQUE(a, note),
                FOREIGN KEY(b, a) REFERENCES design_parent(parent_b, parent_a)
                ON UPDATE CASCADE ON DELETE RESTRICT);
        """)
    before = read_schema(inst.db)
    frame = start_sqlite(inst)
    page = design_from_objects(frame, "design_child")
    A.wait_until(lambda: field_names(page) == ["a", "b", "note"], 10, "真实 SQLite 字段")
    with ops.step("ordered_primary_unique_fk_and_actions"):
        group = section(page, "约束")
        A.find_one(group, role_in=("filler", "label"), name="约束类型", timeout=10)
        cell(group, "b, a")
        cell(group, "a, note")
        A.mouse_click(cell(group, "FOREIGN KEY"))
        label(group, "b → parent_b, a → parent_a")
        label(group, "CASCADE")
        label(group, "RESTRICT")
    with ops.step("rename_and_reorder_keep_constraint_positions"):
        section(page, "字段")
        rename_field_inline(page, "a", "renameda")
        A.click(button(page, "下移字段"))
        A.wait_until(lambda: field_names(page)[:2] == ["b", "renameda"], 8, "网格字段已重排")
        group = section(page, "约束")
        cell(group, "b, renameda")
        cell(group, "renameda, note")
        A.mouse_click(cell(group, "FOREIGN KEY"))
        label(group, "b → parent_b, renameda → parent_a")
        section(page, "字段")
        remove = button(page, "移除字段")
        assert "sensitive" not in A.states(remove)
        undo_design(page)
        A.wait_until(lambda: field_names(page)[:2] == ["renameda", "b"], 8, "撤销字段重排")
        undo_design(page)
        A.wait_until(lambda: field_names(page)[:2] == ["a", "b"], 8, "撤销列改名")
        cell(section(page, "约束"), "a, note")
    assert read_schema(inst.db) == before
    assert_zero_ddl(inst)


def test_sqlite_self_fk_references_follow_remote_field_identity(ui_instance):
    """table_design.constraints, table_design.fields.grid."""
    inst = ui_instance("s28_self_reference")
    with sqlite3.connect(inst.db) as connection:
        connection.executescript("""
            CREATE TABLE self_entries (
                a INTEGER, b INTEGER,
                parent_a INTEGER, parent_b INTEGER, alt_a INTEGER, alt_b INTEGER,
                PRIMARY KEY(b, a),
                FOREIGN KEY(parent_b, parent_a) REFERENCES self_entries(b, a),
                FOREIGN KEY(alt_b, alt_a) REFERENCES self_entries
            );
        """)
    before = read_schema(inst.db)
    page = design_from_objects(start_sqlite(inst), "self_entries")
    A.wait_until(lambda: "parent_b" in field_names(page), 10, "已加载自引用表")
    with ops.step("implicit_fk_protects_primary_key_and_order"):
        group = section(page, "约束")
        edit_primary = A.query(group, role_in=("button",), name="编辑主键")
        assert not any("sensitive" in A.states(control) for control in edit_primary)
        A.mouse_click(cell(group, "alt_b, alt_a"))
        label(group, "alt_b → 隐式主键, alt_a → 隐式主键")
    with ops.step("explicit_self_reference_renames_remote_field"):
        section(page, "字段")
        rename_field_inline(page, "b", "renamedb")
        group = section(page, "约束")
        A.mouse_click(cell(group, "parent_b, parent_a"))
        label(group, "parent_b → renamedb, parent_a → a")
        undo_design(page)
        label(group, "parent_b → b, parent_a → a")
    assert read_schema(inst.db) == before
    assert_zero_ddl(inst)


def test_sqlite_special_table_options_and_check_remain_read_only(ui_instance):
    """table_design.constraints, table_design.options, table_design.workspace."""
    inst = ui_instance("s28_sqlite_special")
    with sqlite3.connect(inst.db) as connection:
        connection.executescript("""
            CREATE TABLE design_flags (
                a INTEGER, b INTEGER, payload TEXT,
                computed TEXT GENERATED ALWAYS AS (lower(payload)) VIRTUAL,
                PRIMARY KEY(b, a), CONSTRAINT payload_check CHECK(length(payload) > 0)
            ) STRICT, WITHOUT ROWID;
        """)
    before = read_schema(inst.db)
    page = design_from_objects(start_sqlite(inst), "design_flags")
    A.wait_until(lambda: "computed" in field_names(page), 10, "已读取 SQLite 生成列")
    with ops.step("strict_without_rowid_and_check_raw_definition"):
        group = section(page, "约束")
        A.mouse_click(cell(group, "payload_check"))
        label(group, "length(payload) > 0")
        assert not A.query(group, name="添加唯一约束")
        group = section(page, "选项")
        A.click(action(group, "原生属性与定义"))
        label(group, "STRICT")
        label(group, "WITHOUT ROWID")
        assert not A.query(group, role_in=("entry", "text"), name="表备注")
        original = A.find_one(group, role_in=("text", "label"), name="表原生定义", timeout=10)
        raw = A.text_value(original)
        assert "STRICT, WITHOUT ROWID" in raw and "GENERATED ALWAYS AS (lower(payload))" in raw
    assert read_schema(inst.db) == before
    assert_zero_ddl(inst)


def test_new_key_edits_share_one_undo_and_close_guard(ui_instance):
    """table_design.constraints, table_design.workspace, table_design.fields.grid, tabs.close_dialog."""
    inst = ui_instance("s28_new_keys")
    frame = start_sqlite(inst)
    before = read_schema(inst.db)
    A.click(button(_objects_page(frame), "新建表"))
    page = designer(frame)
    add = button(page, "添加字段")
    A.wait_enabled(add, 10)
    A.click(add)
    A.wait_until(lambda: field_names(page) == ["field_1"], 8, "新草稿已有首个字段")
    A.click(add)
    A.wait_until(lambda: field_names(page) == ["field_1", "field_2"], 8, "新草稿已有两字段")

    with ops.step("ordered_primary_and_unique_apply_one_undo_each"):
        group = section(page, "约束")
        label(group, "尚无约束")
        A.click(action(group, "编辑主键"))
        A.find_one(group, role_in=("combo box",), name="约束字段", timeout=10)
        select_item(group, "约束字段", "field_2")
        ordering = A.find_one(group, role_in=("list",), name="键字段顺序", timeout=8)
        A.click(action(group, "添加键字段"))
        label(ordering, "field_2")
        A.click(action(group, "添加键字段"))
        label(ordering, "field_1")
        A.click(action(group, "应用到草稿"))
        cell(group, "field_2, field_1")
        A.click(action(group, "添加唯一约束"))
        A.click(action(group, "添加键字段"))
        A.click(action(group, "应用到草稿"))
        cell(group, "UNIQUE")
        section(page, "字段")
        undo_design(page)
        group = section(page, "约束")
        A.wait_gone(lambda: A.query(group, role_in=("table cell",), name="UNIQUE"),
                    8, "从字段页撤销唯一约束")
        cell(group, "field_2, field_1")

    with ops.step("constraint_edit_uses_existing_workspace_close_guard"):
        A.window_action(frame, "win.close-tab")
        dialog = A.wait_dialog(inst.app, "关闭标签？")
        A.click(button(dialog, "取消"))
        A.wait_gone(lambda: A.find_dialog(inst.app, "关闭标签？"), 8, "取消关闭")
        cell(group, "field_2, field_1")
        undo_design(page)
        A.wait_gone(lambda: A.query(group, role_in=("table cell",), name="PRIMARY KEY"),
                    8, "同一历史再撤销主键")
    assert read_schema(inst.db) == before
    assert_zero_ddl(inst)


def test_mariadb_real_constraints_and_comment_draft(ui_instance, monkeypatch, request):
    """table_design.constraints, table_design.options, table_design.workspace."""
    fixture = json.loads(Path(request.config.getoption("--s27-mariadb-fixture")).read_text())
    port = fixture["port"]
    client = [fixture["client"], "--no-defaults", f"--socket={fixture['socket']}",
              "--batch", "--skip-column-names"]

    def readback(query):
        return subprocess.check_output([*client, "-e", query], text=True, timeout=10)

    assert readback("SELECT @@bind_address, @@port").strip() == f"127.0.0.1\t{port}"
    statement = "SHOW CREATE TABLE s27_design.design_structures"
    before = readback(statement)
    monkeypatch.setenv("SQARVO_S27_FIXTURE_PASSWORD", "s27_fixture_only")
    inst = ui_instance("s28_maria_options")
    profile = inst.home / "s28-profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": port,
        "username": "s27_designer", "database": "s27_design", "tls_mode": "disabled",
    }))
    inst.start(extra_args=("--qa-profile", str(profile),
                           "--qa-password-env", "SQARVO_S27_FIXTURE_PASSWORD",
                           "--qa-tree-expand", "s27_design", "--qa-tree-select-group", "tables",
                           "--lang", "zh", "--window-size", "1440x850"))
    frame = inst.frame()
    ops.wait_connected(frame, f"127.0.0.1:{port}", timeout=40)
    _wait_list_loaded(inst)
    page = design_from_objects(frame, "design_structures")
    A.wait_until(lambda: field_names(page)[:2] == ["a", "b"], 10, "MariaDB 实际结构已加载")

    with ops.step("mariadb_ordered_fk_and_native_table_options"):
        group = section(page, "约束")
        cell(group, "b, a")
        A.mouse_click(cell(group, "FOREIGN KEY"))
        label(group, "b → parent_b, a → parent_a")
        label(group, "CASCADE")
        label(group, "RESTRICT")
        A.mouse_click(cell(group, "ck_s28_payload"))
        label(group, "char_length(`payload`) > 0")
        group = section(page, "选项")
        for value in ("InnoDB", "字符集", "utf8mb4", "排序规则", "utf8mb4_bin"):
            label(group, value)
        editor = A.find_one(group, role_in=("entry", "text"), name="表备注", timeout=10)
        assert A.text_value(editor) == "Synthetic S28 table"

    with ops.step("comment_changes_remain_local_and_undo_from_fields"):
        A.mouse_click(editor)
        A.set_text(editor, "Local S28 comment")
        A.wait_until(lambda: A.text_value(editor) == "Local S28 comment", 8, "备注输入完成")
        A.press_keys("Return")
        A.find_one(page, role_in=("label",), name="未保存草稿", timeout=10)
        native = action(group, "原生属性与定义")
        A.click(native)
        original = A.find_one(group, role_in=("text",), name="表原生定义", timeout=10)
        assert "Synthetic S28 table" in A.text_value(original)
        A.click(native)
        assert A.text_value(editor) == "Local S28 comment"
        section(page, "字段")
        undo_design(page)
        options = section(page, "选项")
        A.wait_until(lambda: A.text_value(A.find_one(options, role_in=("entry", "text"),
                                                   name="表备注")) == "Synthetic S28 table",
                     8, "从字段页撤销已应用的表备注")
    assert readback(statement) == before
    assert_zero_ddl(inst)
