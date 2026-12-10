"""S29 table_design.workspace, table_design.plan, table_design.save: native SchemaService flow."""

from __future__ import annotations

import sqlite3

import adapter as A
import pytest
from ops import expect, step
from test_15_refresh_regressions import _objects_page, _start, _wait_list_loaded
from test_40_table_design import (
    button, design_from_objects, designer, field_names, read_schema, table_name, undo_design,
)

pytestmark = pytest.mark.sql


def _preview(inst):
    return A.wait_dialog(inst.app, "结构变更计划")


def _sql(dialog):
    return A.find_one(dialog, role_in=("text", "entry"), name="计划 SQL", timeout=10)


def _columns(db, table):
    with sqlite3.connect(f"{db.as_uri()}?mode=ro", uri=True) as conn:
        return [row[0] for row in conn.execute(
            "SELECT name FROM pragma_table_info(?) ORDER BY cid", (table,)
        )]


@pytest.mark.parametrize("tier", ["compact", "comfortable", "large"])
@pytest.mark.parametrize("theme", ["dark", "light"])
def test_schema_preview_keyboard_and_long_sql(ui_instance, tier, theme):
    """table_design.plan, table_design.save: native plan navigation and immutable SQL."""
    from test_10_layout import resize
    from test_14_inspector_no_cache import _clipboard_text
    from test_25_data_page_clipboard import clipboard_text
    from test_28_sql_workspace_layout import _record
    from test_29_sql_editor import _focus, _select_sql

    inst = _start(ui_instance, f"s29_r1_{tier}_{theme}", "--qa-tree-select-group", "tables",
                  "--window-size", "840x600", "--tier", tier, "--theme", theme)
    frame = inst.frame()
    _wait_list_loaded(inst)
    baseline = read_schema(inst.db)
    A.click(button(_objects_page(frame), "新建表"))
    page = designer(frame)
    name = table_name(page)
    table = "结构预览_" + "长限定表名" * 11 + "_终点"
    A.mouse_click(name)
    A.set_text(name, table)
    A.press_keys("Return")
    add = button(page, "添加字段")
    A.wait_enabled(add, 15)
    A.click(add)
    A.wait_until(lambda: field_names(page), 10, "草稿包含新字段")

    expect(not A.query(page, role_in=("button",), name="预览 SQL"), "表设计器只有一个保存入口")
    save = button(page, "保存结构")
    with step("long_sql_stays_full_and_read_only"):
        A.mouse_click(save)
        dialog = _preview(inst)
        A.wait_until(lambda: "focused" in A.states(button(dialog, "取消")), 8,
                     "计划窗口获得键盘焦点")
        if tier == "compact":
            resize(700, 465)
        A.find_one(dialog, role_in=("label",),
                   name=f'"main"."{table}" · SQLite · 1 项变更', timeout=10)
        editor = _sql(dialog)
        sql = A.text_value(editor)
        expect(table in sql and len(sql) > 95, "完整 Unicode SQL 保持在原生预览中", sql)
        expect("editable" not in A.states(editor), "计划编辑器只读")
        status = A.find_one(dialog, name="编辑器状态", timeout=10)
        labels = {A.nm(label) for label in A.query(status, role_in=("label",))}
        expect({"SQLite", "只读", "UTF-8"} <= labels, "预览状态包含方言、只读和编码", labels)
        expect(len(labels) == 3, "计划状态不含光标、缩进及编辑设置", labels)
        details = A.find_one(dialog, role_in=("button",), name_contains="变更详情", timeout=10)
        expect("expanded" in A.states(details), "变更详情默认展开")
        A.find_one(dialog, role_in=("label",), name_contains="新建表 · 新增", timeout=10)
        A.click(details)
        A.wait_gone(lambda: "expanded" in A.states(details), 8, "变更详情可以折叠")
        expect(A.text_value(editor) == sql, "折叠不影响完整的 SQL 预览")
        A.click(details)
        A.wait_until(lambda: "expanded" in A.states(details), 8, "变更详情可以重新展开")
        copy_sql = button(dialog, "复制 SQL")
        A.click(copy_sql)
        A.wait_until(lambda: _clipboard_text() == sql, 8, "系统剪贴板获得完整 SQL 原文")
        _focus(editor)
        start = sql.index("终点")
        _select_sql(editor, start, start + len("终点"))
        A.click(copy_sql)
        A.wait_until(lambda: _clipboard_text() == "终点", 8, "系统剪贴板保持实际 Unicode 选区")
        _focus(editor)
        with clipboard_text("ALTER TABLE replacement ADD COLUMN changed INTEGER;"):
            A.press_keys("Control_L", "a")
            A.press_keys("Control_L", "v")
        expect(A.text_value(editor) == sql, "粘贴不能编辑计划")

    with step("find_then_escape_stays_within_the_plan"):
        A.click(button(dialog, "查找"))
        A.find_one(dialog, role_in=("text", "entry"), name="查找文本", timeout=10)
        A.press_keys("Escape")
        A.wait_gone(lambda: any("showing" in A.states(node) for node in
                                A.query(dialog, role_in=("text", "entry"), name="查找文本")),
                    10, "查找按钮打开的局部面板可关闭")
        A.press_keys("Control_L", "f")
        find = A.find_one(dialog, role_in=("text", "entry"), name="查找文本", timeout=10)
        A.set_text(find, "终点")
        A.find_one(dialog, role_in=("label",), name="1 处匹配", timeout=10)
        A.press_keys("Escape")
        A.wait_gone(lambda: any("showing" in A.states(node) for node in
                                A.query(dialog, role_in=("text", "entry"), name="查找文本")),
                    10, "第一次 Escape 仅关闭局部查找")
        expect(A.find_dialog(inst.app, "结构变更计划") is not None, "关闭查找后原计划仍打开")
        A.press_keys("Escape")
        A.wait_gone(lambda: A.find_dialog(inst.app, "结构变更计划"), 10, "第二次 Escape 取消计划")
        A.wait_until(lambda: "focused" in A.states(save), 8, "关闭后焦点返回保存")

    with step("default_enter_never_dispatches_ddl"):
        A.click(save)
        dialog = _preview(inst)
        cancel = button(dialog, "取消")
        A.wait_until(lambda: "focused" in A.states(cancel), 8, "取消获得默认焦点")
        confirm = button(dialog, "确认执行")
        A.press_keys("Tab")
        A.wait_until(lambda: "focused" in A.states(confirm), 8, "Tab 可到达显式确认按钮")
        A.press_keys("Return")
        expect(A.find_dialog(inst.app, "结构变更计划") is not None, "确认按钮焦点上的 Enter 不会执行")
        A.press_keys("Shift_L", "Tab")
        A.wait_until(lambda: "focused" in A.states(cancel), 8, "Shift+Tab 返回取消")
        A.press_keys("Return")
        A.wait_gone(lambda: A.find_dialog(inst.app, "结构变更计划"), 10, "默认 Enter 取消计划")
        expect(read_schema(inst.db) == baseline, "预览、查找、复制、粘贴尝试与取消不写入数据库")
        expect("[db-rpc] ApplyPlan" not in inst.log_text(), "没有派发 ApplyPlan")
        _record(inst, "native structure plan allocations",
                allocations=[line for line in inst.log_text().splitlines()
                             if line.startswith("[qa.schema-dialog]")])


def test_create_plan_is_readonly_until_explicit_confirmation(ui_instance):
    """table_design.workspace, table_design.plan, table_design.save, shell.window."""
    from test_28_sql_workspace_layout import _paused_backend
    from test_43_design_chrome import _record

    inst = _start(ui_instance, "s29_designer_create", "--qa-tree-select-group", "tables",
                  "--window-size", "1440x850")
    frame = inst.frame()
    _wait_list_loaded(inst)
    before = read_schema(inst.db)
    A.click(button(_objects_page(frame), "新建表"))
    page = designer(frame)
    name = table_name(page)
    A.mouse_click(name)
    A.set_text(name, "s29_initial")
    A.press_keys("Return")
    add = button(page, "添加字段")
    A.wait_enabled(add, 15)
    A.click(add)
    fields = A.wait_until(lambda: field_names(page), 10, "草稿字段已加入")

    with step("preview_cancel_preserves_database_and_draft"):
        A.click(button(page, "保存结构"))
        dialog = _preview(inst)
        editor = _sql(dialog)
        sql = A.text_value(editor)
        expect("CREATE TABLE" in sql and "s29_initial" in sql, "展示真实服务端 SQL", sql)
        expect("editable" not in A.states(editor), "公共计划 SQL 编辑器为只读")
        expect(read_schema(inst.db) == before, "预览未写入 SQLite")
        A.click(button(dialog, "取消"))
        A.wait_gone(lambda: A.find_dialog(inst.app, "结构变更计划"),
                    10, "取消计划")
        expect(field_names(page) == fields, "取消保留已编辑字段")
        _record(inst, "native plan allocations for a short target",
                allocations=[line for line in inst.log_text().splitlines()
                             if line.startswith("[qa.schema-dialog]")])

    with step("copy_opens_an_unbound_query_without_inheriting_plan_authority"):
        A.click(button(page, "保存结构"))
        dialog = _preview(inst)
        sql = A.text_value(_sql(dialog))
        A.click(button(dialog, "复制到新建查询"))
        editor = A.find_one(frame, role_in=("text", "entry"), name="SQL 编辑器", timeout=10)
        expect(A.text_value(editor) == sql, "只读计划 SQL 已复制到独立查询编辑器")
        expect("editable" in A.states(editor), "查询草稿可以独立编辑")
        expect(read_schema(inst.db) == before, "复制计划未写入数据库")
        expect("[db-rpc] ApplyPlan" not in inst.log_text(), "复制流程未提交原服务端计划")
        expect("[db-rpc] PrepareSave" not in inst.log_text(), "保存不依赖历史操作核查")
        draft = A.find_one(frame, role_in=("page tab",), name="s29_initial", timeout=10)
        A.mouse_click(draft)

    with step("save_confirms_latest_s29_plan_and_reads_real_identity"):
        A.mouse_click(name)
        A.set_text(name, "s29_committed")
        A.press_keys("Return")
        A.click(button(page, "保存结构"))
        dialog = _preview(inst)
        sql = A.text_value(_sql(dialog))
        expect("s29_committed" in sql, "保存预览绑定当前草稿", sql)
        expect(read_schema(inst.db) == before, "保存入口确认前未写入")
        confirm = button(dialog, "确认执行")
        A.wait_until(lambda: "focused" in A.states(button(dialog, "取消")), 8, "取消获得默认焦点")
        A.press_keys("Tab")
        A.wait_until(lambda: "focused" in A.states(confirm), 8, "Tab 可到达显式确认按钮")
        with _paused_backend(inst):
            A.press_keys("space")
            A.wait_until(lambda: "[db-rpc] ApplyPlan" in inst.log_text(), 8, "DDL 已派发并等待回执")
            A.wait_dialog(inst.app, "正在保存")
            A.window_action(frame, "window.close")
            guard = A.wait_dialog(inst.app, "正在保存并刷新当前表结构。", timeout=8)
            expect(inst.proc.poll() is None and read_schema(inst.db) == before,
                   "结构回执未到时阻止退出")
            A.click(button(guard, "知道了"))
        A.wait_until(lambda: _columns(inst.db, "s29_committed") == fields,
                     15, "独立 SQLite 连接读到已提交结构")
        expect(inst.log_text().count("[db-rpc] ApplyPlan") == 1, "明确确认只派发一次 ApplyPlan")
        expect(_columns(inst.db, "s29_initial") == [], "旧名称没有被执行")
        A.wait_until(lambda: any("s29_committed" in A.nm(tab) and "设计" in A.nm(tab)
                                 for tab in A.query(frame, role_in=("page tab",))),
                     15, "正式设计标签采用回读后的表身份")
        expect("editable" not in A.states(table_name(page)), "正式表名沿用只读名称框")
        A.find_one(page, role_in=("label",), name_contains="保存成功", timeout=15)
        expect(A.find_dialog(inst.app, "结构操作结算") is None,
               "普通成功在设计页自动结算，无须再确认")


def test_external_ddl_invalidates_existing_designer_plan(ui_instance):
    """table_design.plan, table_design.save: external DDL preserves the unsupported stale draft."""
    inst = _start(ui_instance, "s29_designer_stale", "--qa-tree-select-group", "tables",
                  "--window-size", "1440x850")
    frame = inst.frame()
    _wait_list_loaded(inst)
    page = design_from_objects(frame, "widgets")
    A.wait_until(lambda: field_names(page) == ["id", "name", "qty"], 15, "已读取原始结构快照")
    A.click(button(page, "添加字段"))
    draft = A.wait_until(lambda: fields if len(fields := field_names(page)) == 4 else None,
                         10, "本地字段已加入")

    with step("unsupported_combination_preserves_all_local_edits"):
        before = read_schema(inst.db)
        A.click(button(page, "添加字段"))
        attempted = A.wait_until(lambda: fields if len(fields := field_names(page)) == 5 else None,
                                 10, "本地结构保留两个新增字段")
        A.click(button(page, "保存结构"))
        A.find_one(page, role_in=("label",), name_contains="只支持对同一个表提交一项变更", timeout=10)
        expect(field_names(page) == attempted, "拒绝组合后两项本地编辑都保留")
        expect(read_schema(inst.db) == before, "不受支持组合未变更数据库")
        undo_design(page)
        A.wait_until(lambda: field_names(page) == draft, 10, "撤销第二条变更，保留第一项")

    with step("stale_plan_cannot_apply_after_external_ddl"):
        offset = len(inst.log_text())
        A.click(button(page, "保存结构"))
        dialog = _preview(inst)
        rpc_log = inst.log_text()[offset:]
        expect("[db-rpc] ReadSnapshot" in rpc_log
               and rpc_log.index("[db-rpc] ReadSnapshot") < rpc_log.index("[db-rpc] PreviewPlan"),
               "保存先核对原始基线并为当前草稿取得新快照")
        with sqlite3.connect(inst.db) as external:
            external.execute("ALTER TABLE widgets ADD COLUMN from_external INTEGER")
        A.click(button(dialog, "确认执行"))
        result = A.wait_dialog(inst.app, "保存失败")
        A.find_one(result, role_in=("label",), name_contains="请核对当前结构后重新保存并确认新计划")
        expect(inst.log_text().count("[db-rpc] ApplyPlan") == 1,
               "失效计划不自动生成并派发第二份执行计划")
        A.click(button(result, "关闭"))
        A.wait_until(
            lambda: any("结构变更失败" in A.nm(node) or "结构计划已失效" in A.nm(node)
                        for node in A.query(page, role_in=("label",))),
            15, "显示过期基线或实际执行失败",
        )
        expect(_columns(inst.db, "widgets") == ["id", "name", "qty", "from_external"],
               "独立读取只包含外部 DDL 的效果")
        expect(field_names(page) == draft, "冲突后的本地草稿仍然在设计标签")

    with step("new_preview_after_external_change_keeps_draft_stale"):
        offset = len(inst.log_text())
        A.click(button(page, "保存结构"))
        A.wait_until(
            lambda: "[db-rpc] ReadSnapshot" in inst.log_text()[offset:]
            and A.query(page, role_in=("label",), name_contains="结构计划已失效"),
            15, "新快照发现外部修改，拒绝原草稿",
        )
        expect("[db-rpc] PreviewPlan" not in inst.log_text()[offset:],
               "结构变化后没有签发替代计划")
        expect(field_names(page) == draft, "复核冲突保留本地草稿")


def test_index_save_and_drop_keep_independent_data(ui_instance):
    """table_design.indexes, table_design.plan, table_design.save: actual simple indexes."""
    from test_42_design_dependencies import open_table
    from test_42_design_indexes import choose_index, choose_index_value, index_cell, show_section

    inst, page, before = open_table(ui_instance, "s29_designer_index", "indexed_items", """
        CREATE TABLE indexed_items(a INTEGER, b INTEGER, c TEXT);
        INSERT INTO indexed_items VALUES (1, 2, 'S29');
    """, ["a", "b", "c"])

    def indexes_in_database():
        with sqlite3.connect(f"{inst.db.as_uri()}?mode=ro", uri=True) as conn:
            expect(conn.execute("SELECT * FROM indexed_items").fetchall() == [(1, 2, "S29")],
                   "独立数据库连接确认原表数据保留")
            return [row[0] for row in conn.execute(
                "SELECT name FROM pragma_index_list('indexed_items') ORDER BY name"
            )]

    with step("simple_index_has_real_preview_and_commit"):
        indexes = show_section(page, "索引")
        A.click(button(indexes, "添加索引"))
        editor = A.find_one(page, role_in=("grouping",), name="索引属性", timeout=10)
        name = A.find_one(editor, role_in=("entry", "text"), name="索引名称", timeout=10)
        A.set_text(name, "ix_s29")
        choose_index_value(editor, "索引字段", "c")
        A.click(button(editor, "添加索引字段"))
        A.find_one(editor, role_in=("grouping",), name="索引字段 c", timeout=10)
        apply = button(editor, "应用到草稿")
        A.wait_enabled(apply, 10)
        A.click(apply)
        index_cell(indexes, "ix_s29")
        A.click(button(page, "保存结构"))
        dialog = _preview(inst)
        sql = A.text_value(_sql(dialog))
        expect("CREATE INDEX" in sql and "ix_s29" in sql, "索引计划保存服务端 SQL", sql)
        expect(read_schema(inst.db) == before, "索引预览不会修改实际结构")
        A.click(button(dialog, "确认执行"))
        A.wait_until(lambda: indexes_in_database() == ["ix_s29"], 15, "独立读到真实索引")
        A.find_one(page, role_in=("label",), name_contains="保存成功", timeout=15)

    with step("drop_index_uses_newly_read_back_baseline"):
        choose_index(indexes, "ix_s29")
        A.click(button(indexes, "移除索引"))
        A.wait_gone(lambda: A.query(indexes, role_in=("table cell",), name="ix_s29"),
                    10, "索引已从本地草稿移除")
        save = button(page, "保存结构")
        A.wait_enabled(save, 10)
        A.click(save)
        dialog = _preview(inst)
        expect("DROP INDEX" in A.text_value(_sql(dialog)), "显示真实删除索引语句")
        expect(indexes_in_database() == ["ix_s29"], "确认前真实索引未删除")
        A.click(button(dialog, "确认执行"))
        A.wait_until(lambda: indexes_in_database() == [], 15, "独立读取确认已移除索引")
