"""SQL file open and run through the native workspace against a disposable SQLite file."""

from contextlib import closing
import csv
import sqlite3

import adapter as A
import ops
import pytest
from ops import expect
from test_15_refresh_regressions import _select_tree_row, _start, _wait_list_loaded
from test_21_data_page_top_toolbar import button, pick_export_target, wait_export_confirmation
from test_34_sql_execution_report import _summary
from test_47_whole_table_export import confirm_whole_export

pytestmark = pytest.mark.sql
OPEN = "打开 SQL 文件…"
RUN = "运行 SQL 文件…"
DISCARDED = "脚本执行结束，未保留结果集"


def visible_labels(page):
    return [A.nm(item) for item in A.query(page, role_in=("label",)) if "showing" in A.states(item)]



def choose_sql_file(inst, title, path):
    picker = A.wait_until(
        lambda: next((w for w in A.windows(inst.app) if A.nm(w) == title
                      and "active" in A.states(w)), None),
        15, f"原生文件选择器 {title}")
    A.press_keys("Control_L", "l")
    entry = A.wait_until(
        lambda: next((e for e in A.query(picker, role_in=("text", "entry"))
                      if {"editable", "focused"} <= A.states(e)), None),
        10, "文件位置输入")
    A.set_text(entry, str(path))
    expect(A.text_value(entry) == str(path), "选择器已输入合成文件路径")
    accept = A.wait_until(
        lambda: next((b for b in A.query(picker, role_in=("button",))
                      if A.nm(b) in ("Open", "打开")
                      and {"sensitive", "showing"} <= A.states(b)), None),
        10, "文件选择器打开按钮")
    A.click(accept)
    A.wait_gone(lambda: A.find_window(inst.app, title), 10, "文件选择器关闭")


def current_query(frame):
    names = ops.query_tab_names(frame)
    return next((p for p in A.query(frame, role_in=("panel",), name=names[-1])
                 if "showing" in A.states(p)), None) if names else None


def start_from_catalog(frame, catalog="main"):
    def catalog_label():
        row = ops.find_row(frame, exact_name=catalog, timeout=15)
        return A.find_one(row, role_in=("label",), name=catalog)

    menu = ops.click_tree_until(
        catalog_label,
        lambda: next((m for m in A.query(frame, role_in=("menu",))
                      if "ctx.run-sql-file" in A.action_names(m)), None),
        button=3, what="库菜单的运行 SQL 文件动作")
    A.window_action(menu, "ctx.run-sql-file")


def test_open_sql_then_run_stops_on_error(ui_instance):
    """shell.menu, shell.menu.open_sql_file, shell.menu.run_sql_file, shell.menu.run_sql_file.confirm,
    tabs.query.results.message."""
    inst = _start(ui_instance, "sqlfiles")
    frame = inst.frame()
    path = inst.home / "bounded.sql"
    sql = ("CREATE TABLE sql_file_probe(value TEXT);\n"
           "INSERT INTO sql_file_probe VALUES ('a;b');\n"
           "INSERT INTO absent_table VALUES ('failure');\n"
           "INSERT INTO sql_file_probe VALUES ('must not execute');\n")
    path.write_text(sql, encoding="utf-8-sig")

    A.window_action(frame, "win.open-sql-file")
    choose_sql_file(inst, OPEN, path)
    page = A.wait_until(lambda: current_query(frame), 15, "打开文件创建编辑器")
    expect(A.text_value(ops.editor(page)) == sql, "编辑器载入 UTF-8 BOM 文件")
    with closing(sqlite3.connect(inst.db)) as db:
        expect(not db.execute(
            "SELECT 1 FROM sqlite_schema WHERE name='sql_file_probe'").fetchone(),
            "打开文件没有执行")

    _select_tree_row(frame, "main")
    A.window_action(frame, "win.run-sql-file")
    choose_sql_file(inst, RUN, path)
    confirm = wait_export_confirmation(inst, "运行 SQL 文件？")
    A.find_one(confirm, role_in=("label",), name_contains="main", timeout=10)
    A.click(button(confirm, "运行"))
    page = A.wait_until(
        lambda: current_query(frame) if len(ops.query_tab_names(frame)) == 2 else None,
        15, "独立运行标签")
    messages = A.wait_until(
        lambda: next((A.text_value(t) for t in A.query(page, role_in=("text",))
                      if "read-only" in A.states(t) and "SQL 执行失败" in A.text_value(t)), None),
        30, "Messages 报告出错语句")
    assert DISCARDED not in visible_labels(page)
    expect("absent_table" in messages and "must not execute" in messages,
           "Messages 保留完整输入，独立回读核对已执行范围")
    with closing(sqlite3.connect(inst.db)) as db:
        expect(db.execute("SELECT value FROM sql_file_probe").fetchall() == [("a;b",)],
               "保留已执行语句，遇错停止")


def test_catalog_run_restores_own_dump(ui_instance):
    """object_tree.ctx_menu.run_sql_file, shell.menu.run_sql_file.confirm, tabs.query.results.message."""
    inst = _start(ui_instance, "sqlfilerestore", "--qa-tree-select-group", "tables")
    frame = inst.frame()
    dump = confirm_whole_export(inst, frame, "widgets", "tree")
    A.click(button(A.wait_dialog(inst.app, "导出完成", timeout=30), "关闭"))
    with closing(sqlite3.connect(inst.db)) as db:
        original = db.execute("SELECT * FROM widgets ORDER BY id").fetchall()
        db.execute("DROP TABLE widgets")
        db.commit()

    start_from_catalog(frame)
    choose_sql_file(inst, RUN, dump)
    confirm = wait_export_confirmation(inst, "运行 SQL 文件？")
    A.click(button(confirm, "取消"))
    with closing(sqlite3.connect(inst.db)) as db:
        expect(not db.execute("SELECT 1 FROM sqlite_schema WHERE name='widgets'").fetchone(),
               "取消确认没有执行")

    start_from_catalog(frame)
    choose_sql_file(inst, RUN, dump)
    A.click(button(wait_export_confirmation(inst, "运行 SQL 文件？"), "运行"))
    page = A.wait_until(lambda: current_query(frame), 15, "库菜单创建运行标签")
    note = wait_messages(page, "SQL 文件执行结束。")
    expect(note.splitlines()[0] == "SQL 文件执行结束。", "成功提示只确认脚本已执行")
    with closing(sqlite3.connect(inst.db)) as db:
        expect(db.execute("SELECT * FROM widgets ORDER BY id").fetchall() == original,
               "通过 Sqarvo 恢复自身导出的 SQLite SQL")


def wait_messages(page, text):
    return A.wait_until(
        lambda: next((A.text_value(node) for node in A.query(page, role_in=("text",))
                      if "read-only" in A.states(node) and text in A.text_value(node)), None),
        30, f"Messages 状态 {text}")


def test_cancel_sql_file_keeps_committed_prefix(ui_instance):
    """shell.menu.run_sql_file.confirm, object_tree.ctx_menu.run_sql_file,
    tabs.query.results.message."""
    inst = _start(ui_instance, "sqlfilecancel")
    _wait_list_loaded(inst)
    frame = inst.frame()
    path = inst.home / "cancel.sql"
    path.write_text(
        "CREATE TABLE cancel_probe(id INT);\n"
        "WITH RECURSIVE seq(n) AS (SELECT 0 UNION ALL SELECT n+1 FROM seq "
        "WHERE n<1000000000) SELECT sum(n) FROM seq;\n"
        "INSERT INTO cancel_probe VALUES (1);\n",
        encoding="utf-8")
    start_from_catalog(frame)
    choose_sql_file(inst, RUN, path)
    A.click(button(wait_export_confirmation(inst, "运行 SQL 文件？"), "运行"))
    page = A.wait_until(lambda: current_query(frame), 15, "脚本标签")
    wait_messages(page, "正在运行 SQL 文件")
    with closing(sqlite3.connect(inst.db, timeout=1)) as db:
        A.wait_until(lambda: db.execute(
            "SELECT 1 FROM sqlite_schema WHERE name='cancel_probe'").fetchone(),
            10, "取消前首条 DDL 已提交")
        A.window_action(frame, "win.cancel")
        messages = wait_messages(page, "无法确认实际执行范围")
        assert DISCARDED not in visible_labels(page)
        expect("取消" in messages, "Messages 报告取消，实际执行范围需核对")
        A.wait_until(lambda: "会话已释放" in inst.log_text(), 10, "脚本独立会话确认释放")
        expect(db.execute("SELECT * FROM cancel_probe").fetchall() == [],
               "后续 INSERT 在取消后没有运行")


def test_sql_file_drains_wide_sqlite_results(ui_instance):
    """object_tree.ctx_menu.run_sql_file, shell.menu.run_sql_file.confirm,
    tabs.query.results.message."""
    inst = _start(ui_instance, "sqlfilewide")
    _wait_list_loaded(inst)
    frame = inst.frame()
    path = inst.home / "wide.sql"
    query = ("WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n<768) "
             "SELECT hex(zeroblob(32768)) FROM seq;\n")
    path.write_text(
        "CREATE TABLE wide_probe(id INT);\n" + query * 2 +
        "BEGIN; INSERT INTO wide_probe VALUES (1); ROLLBACK; "
        "BEGIN; INSERT INTO wide_probe VALUES (2); COMMIT;\n", encoding="utf-8")
    start_from_catalog(frame)
    choose_sql_file(inst, RUN, path)
    A.click(button(wait_export_confirmation(inst, "运行 SQL 文件？"), "运行"))
    page = A.wait_until(lambda: current_query(frame), 15, "宽结果脚本标签")
    note = wait_messages(page, "SQL 文件执行结束")
    expect("已收到" not in note, "消息只确认脚本终态")
    with closing(sqlite3.connect(inst.db)) as db:
        expect(db.execute("SELECT id FROM wide_probe").fetchall() == [(2,)],
               "累计宽结果之后仍保持原生事务语义")


def run_review_file(inst, sql):
    path = inst.home / "Review.sql"
    path.write_text(sql, encoding="utf-8")
    frame = inst.frame()
    _select_tree_row(frame, "main")
    A.window_action(frame, "win.run-sql-file")
    choose_sql_file(inst, RUN, path)
    A.click(button(wait_export_confirmation(inst, "运行 SQL 文件？"), "运行"))
    page = A.wait_until(lambda: current_query(frame), 15, "脚本标签")
    wait_messages(page, "SQL 文件执行结束。")
    labels = visible_labels(page)
    assert DISCARDED in labels
    assert not any("空结果集" in text or "共 0 行" in text for text in labels)
    return page


def test_file_run_then_execute_on_same_page(ui_instance):
    """tabs.query.results, tabs.query.results.summary, tabs.query.results.result_picker."""
    inst = ui_instance("reviewfile").start(autoconnect=True, extra_args=("--qa-tree-expand", "main"))
    inst.wait_autoconnected()
    with closing(sqlite3.connect(inst.db)) as db:
        db.executescript("CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT, qty INTEGER);"
                         "INSERT INTO items VALUES(1,'Tea',7),(2,'Coffee',12),(3,'Water',18);")
    page = run_review_file(inst, "SELECT id, name, qty FROM items ORDER BY id;\n")
    assert not ops.data_rows(page)
    ops.switch_results_tab(page, "摘要")
    assert _summary(page, "读取状态")["读取状态"] == "未保留结果集"
    ops.switch_results_tab(page, "消息")
    ops.execute_sql(page)
    rows = ops.wait_query_done(page, min_rows=3)
    expected = [["1", "Tea", "7"], ["2", "Coffee", "12"], ["3", "Water", "18"]]
    assert [row[1:] for row in rows] == expected
    assert DISCARDED not in visible_labels(page)

    A.press_keys("Control_L", "Shift_L", "e")
    target = inst.home / "review.csv"
    pick_export_target(inst, "sqarvo-export.csv", target)
    A.click(button(wait_export_confirmation(inst, "导出已加载的 3 行为 CSV？"), "导出"))
    A.click(button(A.wait_dialog(inst.app, "导出完成"), "关闭"))
    with target.open(encoding="utf-8-sig", newline="") as stream:
        assert list(csv.reader(stream)) == [["id", "name", "qty"], *expected]

    ops.write_sql(page, "SELECT id FROM items WHERE 0")
    ops.execute_sql(page)
    A.wait_until(lambda: "空结果集 · 共 0 行" in visible_labels(page), 15, "真实空结果")
    assert DISCARDED not in visible_labels(page)
    ops.write_sql(page, "SELECT 11; SELECT 22;")
    ops.execute_sql(page)
    assert ops.wait_query_done(page) == [["1", "11"]]
    ops.pick_result(page, "结果 2")
    A.wait_until(lambda: ops.data_rows(page) == [["1", "22"]], 15, "第二个结果集")


def test_file_insert_runs_once(ui_instance):
    """tabs.query.results.message: check effects outside the script session."""
    inst = _start(ui_instance, "insertfile")
    run_review_file(inst, "INSERT INTO widgets(name, qty) VALUES ('run once', 42);")
    with closing(sqlite3.connect(inst.db.as_uri() + "?mode=ro", uri=True)) as db:
        assert db.execute("SELECT count(*) FROM widgets WHERE name='run once'").fetchone() == (1,)
