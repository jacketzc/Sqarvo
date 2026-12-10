"""Whole-table export through the data page and the object tree."""
from contextlib import closing
import csv
import sqlite3

import adapter as A
import ops
import pytest
from ops import expect, step
from test_21_data_page_top_toolbar import button, pick_export_target, wait_export_confirmation
from test_15_refresh_regressions import _start, _wait_list_loaded

pytestmark = pytest.mark.sql


def confirm_whole_export(inst, frame, name, entry):
    if entry == "tree":
        row = ops.find_row(frame, name, "表", timeout=15)
        label = A.find_one(row, role_in=("label",), name=name)
        menu = ops.click_tree_until(
            lambda: label,
            lambda: next((menu for menu in A.query(frame, role_in=("menu",))
                          if "ctx.dump-table" in A.action_names(menu)), None),
            button=3, what="树的转储表动作")
        A.mouse_click(A.find_one(menu, role_in=("menu item",), name="转储表…"))
        target = inst.home / "whole.sql"
        pick_export_target(inst, f"{name}.sql", target)
        confirm = wait_export_confirmation(inst, f"转储表 {name}？")
    else:
        A.click(button(frame, "导出"))
        label, filename, title = {
            "csv": ("CSV (.csv)", "sqarvo-export.csv", "导出整张表为 CSV？"),
            "insert": ("INSERT 语句 (.sql)", "sqarvo-insert.sql", "导出整张表为 INSERT 语句？"),
            "dump": ("转储表 (.sql)", f"{name}.sql", f"转储表 {name}？"),
        }[entry]
        A.click(button(frame, label))
        if entry != "dump":
            A.click(button(A.wait_dialog(inst.app, "导出范围"), "整张表"))
        target = inst.home / f"whole.{filename.rsplit('.', 1)[1]}"
        pick_export_target(inst, filename, target)
        confirm = wait_export_confirmation(inst, title)
    scope_note = A.find_one(confirm, role_in=("label",), name_contains="在线导出", timeout=10)
    expect("备份" in A.nm(scope_note), "确认框说明在线导出的适用范围", A.nm(scope_note))
    A.click(button(confirm, "导出"))

    return target


@pytest.mark.parametrize("entry,seed", [
    ("csv", "keyed"), ("insert", "keyed"), ("dump", "keyed"), ("tree", "keyed"),
    ("csv", "no_key"), ("tree", "no_key"), ("csv", "truncated"), ("tree", "truncated"),
    ("insert", "binary"), ("tree", "binary"),
])
def test_whole_table_export_uses_complete_snapshot(ui_instance, entry, seed):
    """data_page.export_menu.csv, data_page.export_menu.insert,
    data_page.export_menu.dump, object_tree.ctx_menu.dump_table.
    """
    inst = ui_instance(f"whole{entry}{seed.replace('_', '')}")
    name = "export_sample"
    expected = [(i, f"value {i}") for i in range(1, 1103)]
    with closing(sqlite3.connect(inst.db)) as db:
        value_type = "BLOB NOT NULL" if seed == "binary" else "TEXT"
        db.execute(f"CREATE TABLE {name}(id INTEGER{' PRIMARY KEY' if seed != 'no_key' else ''}, value {value_type})")
        db.executemany(f"INSERT INTO {name} VALUES (?, ?)", expected)
        if seed == "truncated":
            # The failure must come after two successful pages have been written.
            db.execute(f"UPDATE {name} SET value = ? WHERE id = 1100", ("x" * 70_000,))
        if seed == "binary":
            db.execute(f"UPDATE {name} SET value = ? WHERE id = 1100", (b"\x00\xff\x82",))
        db.commit()

    with step("choose_real_whole_table_export"):
        if entry == "tree":
            _start(lambda _: inst, inst.tag, "--qa-tree-select-group", "tables")
            _wait_list_loaded(inst)
            frame = inst.frame()
        else:
            frame = ops.open_table_for_qa(inst, name)
        target = confirm_whole_export(inst, frame, name, entry)

    with step("verify_result_and_independent_readback"):
        if seed != "keyed":
            failure = A.wait_dialog(inst.app, "导出失败", timeout=20)
            reason = {"no_key": "主键", "truncated": "截断", "binary": "二进制"}[seed]
            A.find_one(failure, role_in=("label",), name_contains=reason, timeout=10)
            expect(not target.exists() and not list(inst.home.glob("*.sqarvo-tmp")),
                   "拒绝后没有发布文件或遗留临时文件")
        else:
            A.wait_dialog(inst.app, "导出完成", timeout=20)
            if entry != "csv":
                with closing(sqlite3.connect(":memory:")) as restored:
                    if entry == "insert":
                        restored.execute(f"CREATE TABLE {name}(id INTEGER PRIMARY KEY, value TEXT)")
                    restored.executescript(target.read_text())
                    actual = restored.execute(f"SELECT * FROM {name} ORDER BY id").fetchall()
            else:
                with target.open(encoding="utf-8-sig", newline="") as stream:
                    reader = csv.reader(stream)
                    expect(next(reader) == ["id", "value"], "文件使用快照列名")
                    actual = [(int(row[0]), row[1]) for row in reader]
            expect(actual == expected, "独立读取拿到完整三页和原始顺序", len(actual))
