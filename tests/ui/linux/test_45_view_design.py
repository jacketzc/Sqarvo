"""S30 view_design.workspace, inspector.object.ddl and table_design.plan on SQLite."""

import re
import sqlite3

import adapter as A
import ops
import pytest
from ops import StepFailure, expect, step
from test_14_inspector_no_cache import _inspector, _pane_button
from test_15_refresh_regressions import _objects_grid, _objects_page, _wait_list_loaded
from test_25_data_page_clipboard import clipboard_raw
from test_40_table_design import button, object_menu
from test_44_schema_designer import _preview, _sql
from test_44_schema_object_commands import _cell, _command

pytestmark = pytest.mark.sql


def view_workspace(frame):
    return A.wait_until(
        lambda: next((page for page in A.query(frame, role_in=("grouping",), name="视图设计器")
                      if "showing" in A.states(page)), None),
        15, "当前视图设计标签",
    )


def view_query(page):
    return A.find_one(page, role_in=("text", "entry"), name="视图查询", timeout=15)


def single_view_editor(page):
    editor = view_query(page)
    for label in ("视图查询", "视图定义 SQL", "DDL 原文"):
        assert not A.query(page, role_in=("button", "toggle button", "radio button", "page tab"), name=label)
    assert not A.query(page, role_in=("text", "entry"), name="视图定义 SQL")
    assert not A.query(page, role_in=("text", "entry"), name="DDL 原文")
    return editor


def formatted_view_query(page):
    editor = view_query(page)
    A.wait_until(lambda: re.search(r"(?im)^from\s", A.text_value(editor)),
                 10, "已有视图打开时自动将 FROM 放到新行")
    assert A.text_value(editor).lstrip().lower().startswith("select ")
    return single_view_editor(page)


def inspector_view_ddl(frame, native):
    ddl = _pane_button(frame, "DDL")
    if "checked" not in A.states(ddl):
        A.click(ddl)
    panel = _inspector(frame)
    A.find_one(panel, role_in=("label",), name="原生定义", timeout=15)
    editor = A.find_one(panel, role_in=("text", "entry"), name="DDL 原文", timeout=15)
    A.wait_until(lambda: A.text_value(editor) == native, 15, "Inspector 显示真实原生定义")
    assert "editable" not in A.states(editor)
    return editor


def start_views(ui_instance, tag, *, attached_trigger=False, query="SELECT id AS original_id FROM widgets"):
    inst = ui_instance(tag)
    with sqlite3.connect(inst.db) as db:
        db.execute(f"CREATE VIEW s30_present AS {query}")
        if attached_trigger:
            db.execute("""CREATE TRIGGER s30_write_view INSTEAD OF INSERT ON s30_present
                          BEGIN INSERT INTO widgets (name, qty) VALUES ('from view', NEW.original_id); END""")
    inst.start(autoconnect=True, extra_args=("--qa-tree-expand", "main",
                                           "--qa-tree-select-group", "views"))
    ops.wait_connected(inst.frame(), "uitest.db", timeout=40)
    _wait_list_loaded(inst)
    return inst


def view_definition(inst, name):
    with sqlite3.connect(f"{inst.db.as_uri()}?mode=ro", uri=True) as db:
        row = db.execute("SELECT sql FROM sqlite_schema WHERE type = 'view' AND name = ?",
                         (name,)).fetchone()
        return row[0] if row else None


def design_view(frame, name):
    menu = object_menu(frame, lambda: A.find_one(_objects_grid(frame),
                                                role_in=("label",), name=name),
                       "ctx.design-view")
    A.mouse_click(A.find_one(menu, role_in=("menu item",), name="设计视图"))
    return view_workspace(frame)


def test_create_view_uses_real_plan_readback_and_close_guard(ui_instance):
    """view_design.workspace, objects_page.toolbar.new_view, table_design.plan, table_design.save, tabs.close_dialog."""
    inst = start_views(ui_instance, "s30_view_create")
    frame = inst.frame()
    with step("view_draft_has_local_edits_and_close_guard"):
        A.click(button(_objects_page(frame), "新建视图"))
        page = view_workspace(frame)
        name = A.find_one(page, role_in=("text", "entry"), name="视图名称", timeout=15)
        editor = view_query(page)
        A.wait_until(lambda: "editable" in A.states(editor), 15, "视图编辑器可编辑")
        single_view_editor(page)
        A.set_text(name, "s30_created")
        query = "SELECT id AS visible_id FROM widgets"
        A.set_text(editor, query)
        A.press_keys("Control_L", "w")
        dialog = A.wait_dialog(inst.app, "关闭标签？")
        A.click(button(dialog, "取消"))
        expect(A.text_value(editor) == query, "取消关闭保留视图 SQL 草稿")
        expect(view_definition(inst, "s30_created") is None, "本地草稿没有修改数据库")

    with step("explicit_confirmation_creates_view_once_and_reads_back"):
        A.click(button(page, "保存"))
        dialog = _preview(inst)
        sql = A.text_value(_sql(dialog))
        expect("CREATE VIEW" in sql and "s30_created" in sql and query in sql,
               "共用计划弹窗显示驱动编译的 CREATE VIEW", sql)
        expect(view_definition(inst, "s30_created") is None, "确认前没有修改数据库")
        A.click(button(dialog, "确认执行"))
        A.find_one(page, role_in=("label",), name_contains="保存成功", timeout=20)
        expect(inst.log_text().count("[db-rpc] ApplyPlan") == 1, "确认只派发一次 ApplyPlan")
        expect(query in view_definition(inst, "s30_created"), "独立连接读取原生视图定义")
        with sqlite3.connect(f"{inst.db.as_uri()}?mode=ro", uri=True) as db:
            expect(db.execute("SELECT visible_id FROM s30_created LIMIT 1").description[0][0]
                   == "visible_id", "独立连接可实际查询创建的视图")
        A.find_one(frame, role_in=("page tab",), name="s30_created · 设计", timeout=15)


def test_existing_sqlite_view_shows_readonly_select_and_inspector_ddl(ui_instance):
    """view_design.workspace, view_design.toolbar, objects_page.table.row.menu, inspector.object.ddl."""
    inst = start_views(ui_instance, "s30_view_readonly", attached_trigger=True)
    frame = inst.frame()
    native = view_definition(inst, "s30_present")
    with step("sqlite_attached_trigger_requires_readonly_view"):
        page = design_view(frame, "s30_present")
        query = formatted_view_query(page)
        expect("editable" not in A.states(query), "带触发器的视图在单一编辑器显示只读 SELECT")
        actions = A.find_one(page, role_in=("tool bar",), name="视图设计操作", timeout=10)
        A.find_one(actions, role_in=("label",), name_contains="依赖", timeout=10)
        assert view_definition(inst, "s30_present") == native

    with step("copy_native_ddl_from_the_inspector_while_designing"):
        editor = inspector_view_ddl(frame, native)
        A.mouse_click(editor)
        A.press_keys("Control_L", "a")
        A.wait_until(lambda: A.Atspi.Text.get_n_selections(editor) == 1, 5, "原生编辑器已选中原文")
        A.press_keys("Control_L", "c")

        def copied_original():
            try:
                return clipboard_raw() == native
            except StepFailure as error:
                # The X11 clipboard owner advertises its MIME types asynchronously.
                if (error.expected == "raw clipboard bytes received"
                        and "Format text/plain;charset=utf-8 not supported" in str(error.actual)):
                    return False
                raise

        A.wait_until(copied_original, 8, "复制真实原始字节")
        expect(A.text_value(query).lower().startswith("select "), "Inspector 不切换设计器内容")
        expect(not any("showing" in A.states(node) for node in A.query(page, role_in=("button",), name="保存")),
               "无法安全替换的视图没有保存入口")
        expect(inst.log_text().count("[db-rpc] ApplyPlan") == 0, "读取视图无派发")

    with step("reopening_existing_view_reuses_the_design_tab"):
        A.window_action(frame, "win.tab-1")
        design_view(frame, "s30_present")
        expect(len(A.query(frame, role_in=("page tab",), name="s30_present · 设计")) == 1,
               "同一连接、视图和当前作用域复用原设计标签")


def test_view_without_select_definition_uses_readonly_editor(ui_instance):
    """view_design.workspace, view_design.toolbar. SQLite VALUES has no verified SELECT body."""
    inst = start_views(ui_instance, "s30_view_opaque", query="VALUES (7)")
    frame = inst.frame()
    page = design_view(frame, "s30_present")
    editor = single_view_editor(page)
    native = view_definition(inst, "s30_present")
    A.wait_until(lambda: A.text_value(editor) == native, 10, "单一编辑器显示原生定义")
    actions = A.find_one(page, role_in=("tool bar",), name="视图设计操作")
    A.find_one(actions, role_in=("label",), name_contains="无法可靠提取 SELECT")
    assert "editable" not in A.states(editor)
    assert "sensitive" not in A.states(button(page, "预览数据"))
    A.mouse_click(editor)
    A.press_keys("Control_L", "a")
    A.press_keys("x")
    assert A.text_value(editor) == native
    inspector_view_ddl(frame, native)
    assert inst.log_text().count("[db-rpc] ApplyPlan") == 0


def test_external_create_of_same_view_name_preserves_winner_and_draft(ui_instance):
    """S30-R2 view_design.workspace, view_design.toolbar, table_design.settlement."""
    inst = start_views(ui_instance, "s30r2_same_view_name")
    frame = inst.frame()
    A.click(button(_objects_page(frame), "新建视图"))
    page = view_workspace(frame)
    editor = view_query(page)
    A.wait_until(lambda: "editable" in A.states(editor), 15, "视图草稿可编辑")
    name = "s30r2_duplicate"
    sql = "SELECT id AS draft_column FROM widgets"
    A.set_text(A.find_one(page, role_in=("entry", "text"), name="视图名称", timeout=10), name)
    A.set_text(editor, sql)
    A.click(button(page, "保存"))
    dialog = _preview(inst)
    plan = A.text_value(_sql(dialog))
    assert "CREATE VIEW" in plan and "IF NOT EXISTS" not in plan and "OR REPLACE" not in plan
    with sqlite3.connect(inst.db) as independent:
        independent.execute(f"CREATE VIEW {name} AS SELECT qty AS external_column FROM widgets")
    A.click(button(dialog, "确认执行"))
    error = A.wait_dialog(inst.app, "保存失败", timeout=25)
    A.find_one(error, role_in=("label",), name_contains="目标名称已经存在", timeout=10)
    A.click(button(error, "关闭"))
    assert "external_column" in view_definition(inst, name)
    assert A.text_value(editor) == sql
    assert inst.log_text().count("[db-rpc] ApplyPlan") == 1


def test_drop_sqlite_view_uses_exact_target_and_refreshes_objects(ui_instance):
    """view_design.workspace, objects_page.table.row.menu and table_design.plan."""
    inst = start_views(ui_instance, "s30_view_drop")
    frame = inst.frame()
    native = view_definition(inst, "s30_present")
    with step("drop_view_rechecks_real_target_and_refreshes_objects"):
        _command(frame, _cell(frame, "s30_present"), "drop-views", "删除视图")
        dialog = _preview(inst)
        sql = A.text_value(_sql(dialog))
        expect("DROP VIEW" in sql and "s30_present" in sql, "计划显示确定的视图目标", sql)
        expect(view_definition(inst, "s30_present") == native, "确认前原视图仍存在")
        A.click(button(dialog, "确认执行"))
        A.wait_until(lambda: view_definition(inst, "s30_present") is None, 15,
                     "独立连接确认视图已移除")
        A.wait_gone(lambda: A.query(_objects_grid(frame), role_in=("label",), name="s30_present"),
                    15, "Objects 自动刷新精确类别")


def test_sqlite_view_projection_failure_rolls_back_and_keeps_draft(ui_instance):
    """view_design.workspace and table_design.save preserve a rejected view draft."""
    inst = start_views(ui_instance, "s30_view_invalid_projection")
    frame = inst.frame()
    A.click(button(_objects_page(frame), "新建视图"))
    page = view_workspace(frame)
    editor = view_query(page)
    A.wait_until(lambda: "editable" in A.states(editor), 15, "加载真实驱动能力")
    A.set_text(A.find_one(page, role_in=("text", "entry"), name="视图名称"), "s30_invalid")
    query = "SELECT missing_column FROM widgets"
    A.set_text(editor, query)
    A.click(button(page, "保存"))
    dialog = _preview(inst)
    expect(query in A.text_value(_sql(dialog)), "确认前显示实际失败输入对应的 SQL")
    A.click(button(dialog, "确认执行"))
    error = A.wait_dialog(inst.app, "保存失败")
    A.click(button(error, "关闭"))
    expect(view_definition(inst, "s30_invalid") is None, "无法解析的列导致整个 DDL 回滚")
    expect(A.text_value(editor) == query, "数据库回滚后保留原查询草稿")
    expect(inst.log_text().count("[db-rpc] ApplyPlan") == 1, "失败后未自动重放 DDL")


def test_sqlite_view_output_name_change_rolls_back_and_keeps_draft(ui_instance):
    """view_design.workspace and table_design.settlement preserve the original existing view."""
    inst = start_views(ui_instance, "s30_view_projection_change")
    page = design_view(inst.frame(), "s30_present")
    original = view_definition(inst, "s30_present")
    editor = view_query(page)
    A.wait_until(lambda: "editable" in A.states(editor), 15, "已有视图可编辑")
    query = "SELECT id AS revised FROM widgets"
    A.set_text(editor, query)
    A.click(button(page, "保存"))
    dialog = _preview(inst)
    expect(query in A.text_value(_sql(dialog)), "确认对应本次投影修改")
    A.click(button(dialog, "确认执行"))
    failed = A.wait_dialog(inst.app, "保存失败", timeout=25)
    A.find_one(failed, role_in=("label",), name_contains="保留视图原有的输出列名称和顺序")
    A.click(button(failed, "关闭"))
    expect(view_definition(inst, "s30_present") == original, "投影不兼容时事务回滚原定义")
    with sqlite3.connect(f"{inst.db.as_uri()}?mode=ro", uri=True) as db:
        expect(db.execute("SELECT original_id FROM s30_present ORDER BY original_id").fetchall()
               == [(1,), (2,), (3,)], "原列名和值继续可查")
    expect(A.text_value(editor) == query, "回滚后保留修改草稿")
    expect(inst.log_text().count("[db-rpc] ApplyPlan") == 1, "失败后未自动重放 DDL")


def test_external_definition_change_rejects_pending_view_alteration(ui_instance):
    """view_design.workspace, view_design.toolbar, table_design.settlement."""
    inst = start_views(ui_instance, "s30_view_concurrent_alter")
    frame = inst.frame()
    page = design_view(frame, "s30_present")
    editor = view_query(page)
    A.wait_until(lambda: "editable" in A.states(editor), 15, "已有视图可编辑")
    query = "SELECT qty AS original_id FROM widgets"
    A.set_text(editor, query)
    A.click(button(page, "保存"))
    dialog = _preview(inst)
    expect(query in A.text_value(_sql(dialog)), "计划匹配本次修改草稿")
    with sqlite3.connect(inst.db) as db:
        db.execute("BEGIN IMMEDIATE")
        db.execute("DROP VIEW s30_present")
        db.execute("CREATE VIEW s30_present AS SELECT id + 100 AS independent_id FROM widgets")
    winner = view_definition(inst, "s30_present")
    A.click(button(dialog, "确认执行"))
    failed = A.wait_dialog(inst.app, "保存失败", timeout=25)
    A.click(button(failed, "关闭"))
    expect(view_definition(inst, "s30_present") == winner, "当前数据库定义由外部修改保留")
    expect(A.text_value(editor) == query, "拒绝过期计划后保留本地草稿")
    expect(inst.log_text().count("[db-rpc] ApplyPlan") == 1, "同一修改只派发一次")


def test_recreated_view_does_not_reuse_the_retired_design(ui_instance):
    """A14.12 and A15.18. view_design.workspace and objects_page.table.row.menu."""
    from test_45_structure_linkage import _run

    inst = start_views(ui_instance, "s30_view_recreated")
    frame = inst.frame()
    page = design_view(frame, "s30_present")
    original = formatted_view_query(page)
    original_text = A.text_value(original)
    sql = ops.open_sql_page(frame)
    _run(frame, sql, "DROP VIEW s30_present")
    A.wait_until(lambda: view_definition(inst, "s30_present") is None, 15, "视图真实删除")
    A.window_action(frame, "win.tab-2")
    A.find_one(view_workspace(frame), role_in=("label",), name_contains="视图已不存在", timeout=15)
    expect(A.text_value(original) == original_text, "失效标签保留原定义供核对")

    _run(frame, sql, "CREATE VIEW s30_present AS SELECT qty AS new_qty FROM widgets")
    A.window_action(frame, "win.tab-1")
    updated = design_view(frame, "s30_present")
    current = view_definition(inst, "s30_present")
    assert "new_qty" in A.text_value(formatted_view_query(updated))
    expect("new_qty" in current, "数据库返回重建后的列定义")
    A.window_action(frame, "win.tab-2")
    retired = view_workspace(frame)
    A.find_one(retired, role_in=("label",), name_contains="视图已不存在", timeout=15)
    old_editor = formatted_view_query(retired)
    expect(A.text_value(old_editor) == original_text, "同名视图重建后旧标签仍保留自己的原定义")
