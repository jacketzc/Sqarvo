"""S10 table toolbar scenarios exercising native controls against isolated SQLite."""

from contextlib import closing
import csv
import re
import sqlite3

import pytest

import adapter as A
import ops
from ops import expect, step

pytestmark = pytest.mark.sql


def button(frame, name):
    return A.find_one(frame, role_in=("button", "toggle button"), name=name, timeout=8)


def close_panel(frame):
    A.press_keys("Escape")
    A.wait_gone(lambda: A.query(frame, role_in=("button",), name="关闭面板"),
                8, "Esc 关闭当前面板")


def requests(inst):
    return inst.log_text().count("换排序/筛选：offset 重置为 0")


def filter_values(frame):
    return A.query(frame, role_in=("text", "entry"), name="值")


def enter_filter(frame, value):
    count = len(filter_values(frame))
    A.click(button(frame, "添加条件"))
    A.wait_until(lambda: len(filter_values(frame)) == count + 1, 8, "添加一行筛选条件")
    entry = A.wait_until(
        lambda: next((item for item in filter_values(frame) if "focused" in A.states(item)), None),
        8, "新条件的值输入获得焦点")
    set_filter_value(entry, value)
    return entry.get_parent()


def set_filter_value(entry, value):
    A.set_text(entry, value)
    A.wait_until(lambda: A.text_value(entry) == value, 8, "条件值已写入")


def tool_row(frame, selected_field):
    return A.find_one(frame, role_in=("toggle button",), name=selected_field,
                      timeout=8).get_parent().get_parent()


def sort_direction(row, direction):
    return A.find_one(row, role_in=("toggle button",), name=direction, timeout=8)


def test_filter_sort_publish_only_success_and_retry(ui_instance):
    """data_page.toolbar.filter, data_page.toolbar.sort, data_page.filter_panel,
    data_page.filter_panel.condition_composer, data_page.filter_panel.condition_row,
    data_page.sort_panel, data_page.filter_panel.sort_composer, data_page.filter_panel.sort_row,
    data_page.grid.header, status_bar.row2.sql. G17.05/G17.15.
    """
    inst = ui_instance("topbrowse")
    with closing(sqlite3.connect(inst.db)) as db:
        db.execute("CREATE TABLE s10_browse (id INTEGER PRIMARY KEY, name TEXT)")
        db.executemany("INSERT INTO s10_browse VALUES (?, ?)", [(1, "one"), (2, "two"), (3, "three")])
        db.commit()
        frame = ops.open_table_for_qa(inst, "s10_browse")

        with step("independent_drafts_and_native_escape"):
            A.mouse_click(button(frame, "筛选"))
            enter_filter(frame, "2")
            close_panel(frame)
            A.mouse_click(button(frame, "排序"))
            A.click(button(frame, "添加排序"))
            close_panel(frame)
            A.mouse_click(button(frame, "筛选"))
            cursor = A.find_one(frame, role_in=("table cell",), name="one", timeout=8)
            A.mouse_click(cursor)
            A.wait_gone(lambda: A.query(frame, role_in=("button",), name="关闭面板"),
                        8, "点击外部关闭面板")
            A.mouse_click(button(frame, "筛选"))
            A.wait_until(lambda: "无筛选条件" in ops.labels(frame),
                         8, "重开筛选从已生效条件恢复")
            expect(requests(inst) == 0, "关闭与切换草稿不查询", requests(inst))

        with step("typed_validation_and_real_filter"):
            enter_filter(frame, "invalid")
            A.wait_until(lambda: "已修改" in ops.labels(frame), 8, "编辑显示未应用状态")
            A.click(button(frame, "应用"))
            A.wait_until(lambda: any("invalid" in label for label in ops.labels(frame)),
                         8, "非法输入在面板中提示")
            expect(requests(inst) == 0, "无效整数不查询", requests(inst))
            set_filter_value(filter_values(frame)[0], "2")
            A.click(button(frame, "应用"))
            A.wait_until(lambda: requests(inst) == 1 and any("two" in row for row in ops.data_rows(frame))
                         and not any("one" in row for row in ops.data_rows(frame)),
                         15, "筛选后的真实 SQLite 数据")
            A.wait_until(lambda: "已应用 1 条条件" in ops.labels(frame), 8, "成功后更新已应用摘要")
            filtered = A.wait_until(
                lambda: next((sql for sql in ops.sql_summary(frame) if "WHERE" in sql), None),
                8, "状态栏摘要包含已读取数据的筛选条件")
            expect("ORDER BY" not in filtered, "未应用排序无摘要")

        with step("failed_sort_keeps_applied_filter_and_unlocks_retry"):
            close_panel(frame)
            A.mouse_click(button(frame, "排序"))
            A.click(button(frame, "添加排序"))
            db.execute("BEGIN EXCLUSIVE")
            try:
                A.click(button(frame, "应用"))
                A.wait_until(lambda: "浏览失败" in inst.log_text(), 20, "真实锁冲突的浏览失败")
                expect(any("two" in row for row in ops.data_rows(frame)), "失败后保留旧结果")
                expect(ops.sql_summary(frame) == [filtered], "失败排序保留旧数据对应的取数摘要")
            finally:
                db.rollback()
            A.wait_until(lambda: "sensitive" in A.states(button(frame, "应用")),
                         10, "失败后原草稿可重试")
            A.window_action(frame, "win.refresh-table")
            A.wait_until(
                lambda: any("主动刷新=true" in line and "排序键 0 个，筛选 1 条" in line
                            for line in inst.log_text().splitlines())
                and inst.log_text().count("数据页已就绪：offset=0，1 行") == 2,
                15, "worker 重读使用失败之前的有效条件")
            sort_direction(tool_row(frame, "id"), "ASC")
            A.click(button(frame, "应用"))
            A.wait_until(lambda: requests(inst) == 3
                         and "排序键 1 个，筛选 1 条" in inst.log_text(),
                         15, "重试仍携带原已生效筛选")
            A.wait_until(
                lambda: any("WHERE" in sql and "ORDER BY" in sql for sql in ops.sql_summary(frame)),
                8, "成功重试后摘要才同时包含筛选和排序")


def test_columns_search_bulk_visibility_is_local(ui_instance):
    """data_page.toolbar.columns, data_page.toolbar.columns.card, data_page.grid.row_number:
    searching cannot limit the bulk action, and all-hidden retains the current page.
    """
    inst = ui_instance("topcols")
    frame = ops.open_table_for_qa(inst, "widgets")
    A.wait_until(lambda: any("bolt" in row for row in ops.data_rows(frame)), 10, "源表已加载")
    before = inst.log_text().count("[qa.rpc] dispatch")
    with step("search_and_hide_all_data_columns"):
        A.mouse_click(button(frame, "列显隐"))
        search = A.find_one(frame, role_in=("text", "entry", "search box"), name="搜索字段")
        A.set_text(search, "name")
        check = A.find_one(frame, role_in=("check box",), name="name", timeout=8)
        A.mouse_click(A.find_one(check, role_in=("label",), name="name"))
        A.wait_until(lambda: "已显示 2 / 3 列" in ops.labels(frame), 8, "单列勾选即时更新")
        A.click(button(frame, "全部显示"))
        A.wait_until(lambda: "已显示 3 / 3 列" in ops.labels(frame), 8, "部分隐藏时批量恢复")
        A.click(button(frame, "全部隐藏"))
        A.wait_until(lambda: any(cells == ["1"] for cells in ops.data_rows(frame)),
                     10, "搜寻期间批量隐藏仍保留行号")
    with step("restore_unmatched_columns"):
        A.click(button(frame, "全部显示"))
        close_panel(frame)
        A.wait_until(lambda: any(len(cells) > 2 for cells in ops.data_rows(frame)),
                     10, "恢复包含搜索未命中的字段")
        expect(inst.log_text().count("[qa.rpc] dispatch") == before, "列显隐与搜索零数据库 RPC")


def rpc_count(inst, method):
    # GLib can write a GTK warning to stderr in the middle of Rust's trace.
    log = re.sub(r"\n\([^\n]+:\d+\): Gtk-WARNING \*\*:[^\n]*\n", "", inst.log_text())
    return log.splitlines().count(f"[qa.rpc] dispatch {method}")


def test_tx_configuration_read_only_and_rollback_default(ui_instance):
    """data_page.toolbar.begin_txn, data_page.toolbar.commit_txn, data_page.toolbar.rollback_txn,
    data_page.toolbar.status_dot, data_page.toolbar.status_cluster, data_page.txn_chooser.
    """
    inst = ui_instance("toptx")
    frame = ops.open_table_for_qa(inst, "widgets")
    with step("tx_configuration_is_local_and_cancel_does_not_begin"):
        A.mouse_click(button(frame, "开始事务"))
        cancel = button(frame, "取消（不开始事务）")
        choices = A.query(frame, role_in=("check box", "radio button"))
        serializable = [choice for choice in choices if "SERIALIZABLE" in A.nm(choice).upper()]
        expect(any("sensitive" in A.states(choice) for choice in serializable),
               "SQLite 可选择 Serializable", [A.nm(choice) for choice in choices])
        expect(rpc_count(inst, "Begin") == 0, "打开配置零 Begin RPC")
        A.click(cancel)
        expect(rpc_count(inst, "Begin") == 0, "取消配置零 Begin RPC")

    with step("dirty_begin_guard_and_real_read_only_transaction"):
        A.click(button(frame, "新增行：在当前表末尾新增一行"))
        A.wait_until(lambda: "sensitive" not in A.states(button(frame, "开始事务")),
                     5, "新行阻止 Begin")
        ops.discard_table_drafts(inst, frame)
        A.wait_enabled(button(frame, "开始事务"), 8, "放弃后可配置事务")
        A.click(button(frame, "开始事务"))
        check = A.find_one(frame, role_in=("check box",), name="只读", timeout=8)
        A.wait_until(lambda: "focused" in A.states(check), 8, "配置将焦点交给只读选项")
        A.press_keys("space")
        A.wait_until(lambda: "checked" in A.states(check), 8, "选中只读事务")
        A.click(A.query(frame, role_in=("button",), name="开始事务")[-1])
        A.wait_until(lambda: "事务中（只读）" in inst.log_text(), 12, "实际驱动接受只读事务")
        button(frame, "提交事务")
        button(frame, "回滚事务")
        dot = [A.nm(widget) for widget in A.query(frame, role_in=("button",))
               if "待提交" in A.nm(widget) and "最近一次操作" in A.nm(widget)]
        expect(len(dot) == 1 and "只读" in dot[0], "单一状态圆点有只读、待提交和最近动作", dot)

    with step("rollback_uses_safe_default_then_real_rollback"):
        A.mouse_click(button(frame, "回滚事务"))
        dialog = A.wait_dialog(inst.app, "回滚事务？")
        A.press_keys("Return")
        A.wait_gone(lambda: A.find_dialog(inst.app, "回滚事务？"), 8, "默认取消关闭对话框")
        expect(rpc_count(inst, "Rollback") == 0, "默认取消零回滚请求", A.nm(dialog))
        A.click(button(frame, "回滚事务"))
        dialog = A.wait_dialog(inst.app, "回滚事务？")
        A.click(button(dialog, "回滚"))
        A.wait_until(lambda: rpc_count(inst, "Rollback") == 1
                     and A.query(frame, role_in=("button",), name="开始事务"),
                     15, "实际回滚后恢复 Tx")


    with step("dirty_draft_blocks_commit_and_requery"):
        A.wait_enabled(button(frame, "开始事务"), 10, "事务结束后重读完成")
        A.click(button(frame, "开始事务"))
        button(frame, "取消（不开始事务）")
        readonly = A.find_one(frame, role_in=("check box",), name="只读", timeout=8)
        if "checked" in A.states(readonly):
            A.press_keys("space")
            A.wait_until(lambda: "checked" not in A.states(readonly), 8, "改用读写事务")
        A.click(A.query(frame, role_in=("button",), name="开始事务")[-1])
        button(frame, "提交事务")
        A.click(button(frame, "新增行：在当前表末尾新增一行"))
        A.wait_until(lambda: "sensitive" not in A.states(button(frame, "提交事务")),
                     8, "新增草稿阻止提交事务")
        before = rpc_count(inst, "BrowseTable")
        for name in ("筛选", "排序"):
            A.click(button(frame, name))
            expect("sensitive" not in A.states(button(frame, "应用")),
                   "存在本地草稿时禁用重新查询")
            close_panel(frame)
        expect(rpc_count(inst, "Commit") == 0 and rpc_count(inst, "BrowseTable") == before,
               "阻止事务提交和查询时零 RPC")
        A.click(button(frame, "回滚事务"))
        dialog = A.wait_dialog(inst.app, "回滚事务？")
        expect(any("未提交" in label for label in ops.labels(dialog)), "回滚说明涵盖本地草稿")
        A.click(button(dialog, "回滚"))
        A.wait_until(lambda: inst.log_text().count("事务已回滚") == 2,
                     10, "草稿随真实回滚丢弃")


    with step("commit_with_no_local_draft_confirms_real_transaction"):
        A.wait_enabled(button(frame, "开始事务"), 12, "真实回滚和安全重读完成")
        A.click(button(frame, "开始事务"))
        button(frame, "取消（不开始事务）")
        A.click(A.query(frame, role_in=("button",), name="开始事务")[-1])
        commit = button(frame, "提交事务")
        A.wait_enabled(commit, 8, "活动事务可提交")
        A.click(commit)
        A.wait_until(lambda: "事务已提交" in inst.log_text(), 12, "实际 Commit 回执")


def native_export_picker(inst):
    return next((item for item in A.windows(inst.app) if "导出为" in A.nm(item)), None)


def pick_export_target(inst, initial_name, target):
    picker = A.wait_until(lambda: native_export_picker(inst), 12, "原生保存对话框")
    filename = A.wait_until(
        lambda: next((entry for entry in A.query(picker, role_in=("text", "entry"))
                      if "editable" in A.states(entry) and A.text_value(entry) == initial_name), None),
        8, "文件名输入")
    A.set_text(filename, str(target))
    save = A.wait_until(
        lambda: next((node for node in A.query(picker, role_in=("button",))
                      if {"showing", "sensitive"} <= A.states(node)
                      and any(label in A.nm(node) for label in ("保存", "Save"))), None),
        8, "系统语言的保存按钮",
    )
    A.click(save)


def wait_export_confirmation(inst, title):
    # Find the alert before visiting the potentially hundreds of grid rows.
    def visible_alert():
        layer = A.windows(inst.app)
        while layer:
            for node in layer:
                if A.role(node) in ("dialog", "alert") and A.nm(node) == title and "showing" in A.states(node):
                    return node
            layer = [child for node in layer for child in A.children(node)]
        return None

    return A.wait_until(visible_alert, 35, f"导出确认框 {title}")


def test_export_menu_table_and_empty_table_paths(ui_instance):
    """data_page.toolbar.export, data_page.export_menu, data_page.export_menu.csv,
    data_page.export_menu.insert, data_page.export_menu.dump.
    """
    inst = ui_instance("topexport")
    frame = ops.open_table_for_qa(inst, "widgets")
    with step("format_selection_opens_original_scope_and_cancel"):
        for name in ("CSV (.csv)", "INSERT 语句 (.sql)"):
            before = inst.log_text().count("[qa.rpc] dispatch")
            A.mouse_click(button(frame, "导出"))
            expect(not A.find_dialog(inst.app, "导出范围"), "打开菜单时不启动导出")
            A.click(button(frame, name))
            dialog = A.wait_dialog(inst.app, "导出范围")
            button(dialog, "当前页")
            button(dialog, "整张表")
            A.click(button(dialog, "取消"))
            A.wait_gone(lambda: A.find_dialog(inst.app, "导出范围"), 8, "取消范围选择")
            expect(inst.log_text().count("[qa.rpc] dispatch") == before,
                   "打开格式和取消范围没有读取数据库")

    with step("empty_table_dump_reaches_file_chooser"):
        empty = ui_instance("topexportempty")
        # The AT-SPI fixture has a single active process.
        inst.dispose()
        frame = ops.open_table_for_qa(empty, "widgets_empty")
        A.wait_enabled(button(frame, "导出"), 8, "空表可转储")
        A.click(button(frame, "导出"))
        expect("sensitive" not in A.states(button(frame, "CSV (.csv)")), "空表无可导出 CSV 行")
        A.click(button(frame, "转储表 (.sql)"))
        A.wait_until(lambda: native_export_picker(empty), 12, "空表转储进入原生文件选择")
        A.press_keys("Escape")
        A.wait_gone(lambda: native_export_picker(empty), 10, "取消原生文件选择")
        expect(not list(empty.home.glob("*.sql")), "取消文件选择未创建转储文件")

        A.click(button(frame, "导出"))
        A.click(button(frame, "转储表 (.sql)"))
        target = empty.home / "s10-empty.sql"
        pick_export_target(empty, "widgets_empty.sql", target)
        confirm = A.wait_dialog(empty.app, "转储表 widgets_empty？")
        A.click(button(confirm, "导出"))
        A.wait_until(target.is_file, 12, "空表转储写出真实 SQL")
        dumped = target.read_text()
        expect("CREATE TABLE" in dumped and "widgets_empty" in dumped and "INSERT INTO" not in dumped,
               "空表转储包含 DDL", dumped)


def test_browse_reply_stays_with_background_workspace(ui_instance):
    """data_page.toolbar.filter, data_page.filter_panel, data_page.toolbar.status_dot:
    a real delayed response publishes to its initiating table while SQL remains active.
    """
    inst = ui_instance("topbackground")
    frame = ops.open_table_for_qa(inst, "widgets")
    query = ops.open_sql_page(frame)
    query_title = A.nm(query)
    A.window_action(frame, "win.tab-2")
    A.wait_until(lambda: A.nm(frame).startswith("widgets"), 8, "表标签活动")
    with closing(sqlite3.connect(inst.db)) as db:
        db.execute("BEGIN EXCLUSIVE")
        try:
            with step("switch_while_candidate_query_is_in_flight"):
                previous_browse = rpc_count(inst, "BrowseTable")
                A.click(button(frame, "筛选"))
                enter_filter(frame, "2")
                apply = button(frame, "应用")
                A.click(apply)
                A.wait_until(lambda: rpc_count(inst, "BrowseTable") == previous_browse + 1,
                             5, "候选请求已经发出")
                expect("sensitive" not in A.states(apply), "在途查询禁用重复应用")
                close_panel(frame)
                A.window_action(frame, "win.tab-3")
                A.wait_until(lambda: A.nm(frame).startswith(query_title), 8, "切换独立 SQL 工作区")
        finally:
            db.rollback()
    with step("background_response_never_switches_or_populates_sql"):
        A.wait_until(lambda: "数据页已就绪：offset=0，1 行" in inst.log_text(), 15, "后台真实回执")
        expect(A.nm(frame).startswith(query_title), "后台响应不夺取活动标签")
        expect(not ops.data_rows(query), "后台表行不进入 SQL 结果")
        A.window_action(frame, "win.tab-2")
        A.wait_until(lambda: any("nut" in cells for cells in ops.data_rows(frame))
                     and not any("bolt" in cells for cells in ops.data_rows(frame)),
                     10, "回到表页看到对应生效结果")


    with closing(sqlite3.connect(inst.db)) as db:
        db.execute("BEGIN EXCLUSIVE")
        try:
            with step("close_in_flight_table_drops_its_reply"):
                before = rpc_count(inst, "BrowseTable")
                A.click(button(frame, "筛选"))
                entry = A.find_one(frame, role_in=("text", "entry"), name="值", timeout=8)
                set_filter_value(entry, "1")
                A.click(button(frame, "应用"))
                A.wait_until(lambda: rpc_count(inst, "BrowseTable") == before + 1,
                             5, "关页前第二条候选请求在途")
                close_panel(frame)
                A.window_action(frame, "win.close-tab")
                A.wait_until(lambda: "标签 tab-t1 已移除" in inst.log_text(), 8, "关闭发起查询的表页")
        finally:
            db.rollback()
    A.wait_until(lambda: "标签 tab-t1 的会话已释放" in inst.log_text(),
                 12, "迟到结果或清理不会阻止释放")
    A.wait_until(lambda: A.nm(frame).startswith(query_title), 8, "回到仍存活的 SQL 标签")
    expect(inst.log_text().count("标签 tab-t1 已加载表 widgets") == 2,
           "已关闭表页不会发布迟到候选结果")


def test_query_export_menu_and_shortcut_reuse_loaded_results(ui_instance):
    """tabs.query.results.export, data_page.export_menu: native file chooser, no query rerun."""
    inst = ui_instance("topquery").start(autoconnect=True)
    frame = inst.frame()
    ops.wait_connected(frame, "uitest.db")
    query = ops.open_sql_page(frame)
    ops.write_sql(query, "SELECT id, name FROM widgets")
    ops.execute_sql(query)
    ops.wait_query_done(query, min_rows=3)

    def file_chooser():
        return next((item for item in A.windows(inst.app) if "导出为" in A.nm(item)), None)

    with step("query_menu_two_formats_and_csv_shortcut"):
        before = rpc_count(inst, "ExecuteQuery")
        for name in ("导出 CSV…", "导出为 INSERT 语句…"):
            export = A.find_one(query, role_in=("toggle button",),
                                name="导出", timeout=8)
            A.click(export)
            expect(not A.query(query, role_in=("button",), name="转储表…"), "查询无转储表入口")
            A.click(button(frame, name))
            A.wait_until(file_chooser, 12, "查询导出直接进入文件选择")
            A.press_keys("Escape")
            A.wait_gone(file_chooser, 10, "文件选择可取消")
        A.press_keys("Control_L", "Shift_L", "e")
        A.wait_until(file_chooser, 12, "Ctrl+Shift+E 直达 CSV 文件选择")
        A.press_keys("Escape")
        A.wait_gone(file_chooser, 10, "取消快捷键打开的文件选择")
        expect(rpc_count(inst, "ExecuteQuery") == before, "导出不重跑 SQL")


    with step("sql_cancel_still_uses_the_current_query"):
        before = len(inst.log_text())
        ops.write_sql(query, "WITH RECURSIVE numbers(n) AS (VALUES(1) UNION ALL "
                      "SELECT n+1 FROM numbers WHERE n < 1701) SELECT n FROM numbers")
        ops.execute_sql(query)
        A.wait_until(lambda: "首批到达：" in inst.log_text()[before:]
                     and "has_more=true" in inst.log_text()[before:],
                     8, "SQLite 已返回首批且仍有未读结果")
        A.window_action(frame, "win.cancel")
        A.wait_until(lambda: "状态=Cancelled" in inst.log_text(), 15, "SQL 取消获回执")


def choose_dropdown(frame, current, target, down=1):
    toggle = A.find_one(frame, role_in=("toggle button",), name=current, timeout=8)
    A.click(toggle)
    combo = toggle.get_parent()
    A.wait_until(lambda: "expanded" in A.states(combo), 8, f"展开 {current}")
    A.press_keys("Home")
    for _ in range(down):
        A.press_keys("Down")
    A.press_keys("Return")
    A.find_one(frame, role_in=("toggle button",), name=target, timeout=8)


def test_browse_multi_key_and_filter_return_to_first_page(ui_instance):
    """data_page.filter_panel, data_page.sort_panel, data_page.filter_panel.sort_row,
    data_page.filter_panel.condition_row, data_page.grid.header, status_bar.row1.pager.
    """
    inst = ui_instance("topmulti")
    with closing(sqlite3.connect(inst.db)) as db:
        db.executemany("INSERT INTO widgets(name, qty) VALUES (?, ?)",
                       [(f"fixture-{n}", n) for n in range(501)])
        db.commit()
    frame = ops.open_table_for_qa(inst, "widgets")

    with step("sort_on_second_page_then_move_second_key_up"):
        next_page = button(frame, "下一页")
        A.wait_enabled(next_page, 8, "第二页可用")
        A.click(next_page)
        A.wait_until(lambda: "数据页已就绪：offset=500，4 行" in inst.log_text(), 12, "真实第二页")
        A.click(button(frame, "排序"))
        A.click(button(frame, "添加排序"))
        sort_direction(tool_row(frame, "id"), "ASC")
        A.click(button(frame, "添加排序"))
        choose_dropdown(frame, "name", "qty")
        choose_dropdown(frame, "qty", "name", 0)
        row = tool_row(frame, "name")
        choose_dropdown(row, "ASC", "DESC")
        up = A.find_one(row, role_in=("button",),
                        name_contains="上移", timeout=8)
        A.click(up)
        sort_direction(tool_row(frame, "name"), "DESC")
        A.click(button(frame, "应用"))
        A.wait_until(lambda: inst.log_text().count("数据页已就绪：offset=0，500 行") == 2,
                     12, "成功后才回到第一页")
        A.wait_until(lambda: any("nut" in cells for cells in ops.data_rows(frame)),
                     8, "name DESC 的真实首行数据")
        close_panel(frame)
        headers = [A.nm(widget) for widget in A.query(frame, role_in=("column header", "filler", "button", "label"))]
        expect(any("name · TEXT ↓1" in heading for heading in headers)
               and any("id · INTEGER ↑2" in heading for heading in headers),
               "表头排序标志与已生效优先级一致", headers[:30])
        full_title = A.find_one(frame, role_in=("column header", "filler"), name="name · TEXT ↓1")
        expect(full_title.get_description() == "点击查看列属性：name · TEXT ↓1",
               "列头说明保留完整名称、类型和排序优先级")

    with step("filter_and_keeps_applied_sort"):
        A.click(button(frame, "筛选"))
        first = enter_filter(frame, "0")
        choose_dropdown(first, "=", ">", 4)
        second = enter_filter(frame, "3")
        choose_dropdown(second, "=", "<", 2)
        A.click(button(frame, "应用"))
        A.wait_until(lambda: "排序键 2 个，筛选 2 条" in inst.log_text()
                     and any("nut" in cells for cells in ops.data_rows(frame))
                     and all("gear" not in cells for cells in ops.data_rows(frame)),
                     12, "两个 AND 条件与已生效的两个排序键共同查询")
        values = [row[2] for row in ops.data_rows(frame) if len(row) >= 3]
        expect(values == ["nut", "bolt"], "真实 AND 结果保持 name DESC", values)
        second = filter_values(frame)[1].get_parent()
        remove = A.find_one(second, role_in=("button",), name_contains="删除这条条件", timeout=8)
        A.click(remove)
        A.wait_until(lambda: len(filter_values(frame)) == 1, 8, "删除条件立即更新草稿行")
        A.click(button(frame, "清空"))
        A.wait_until(lambda: "已应用 2 条条件" in ops.labels(frame), 8, "清空后摘要仍显示已应用条件")
        expect(requests(inst) == 2, "删除和清空筛选草稿零查询")
        close_panel(frame)
        A.click(button(frame, "排序"))
        row = tool_row(frame, "name")
        remove = A.find_one(row, role_in=("button",), name_contains="删掉这个排序键", timeout=8)
        A.click(remove)
        sort_direction(tool_row(frame, "id"), "ASC")
        A.click(button(frame, "清空"))
        A.wait_until(lambda: "默认排序（主键）" in ops.labels(frame), 8, "清空排序草稿")
        expect(requests(inst) == 2, "编辑和清空排序草稿均零查询")
        A.click(button(frame, "关闭面板"))
        A.wait_gone(lambda: A.query(frame, role_in=("button",), name="关闭面板"), 8, "关闭入口丢弃草稿")
        A.click(button(frame, "排序"))
        sort_direction(tool_row(frame, "name"), "DESC")


def copy_row_menu_as_insert(frame):
    menu = A.find_one(frame, role_in=("menu",), name="数据行菜单", timeout=8)
    A.click(A.find_one(menu, role_in=("menu item",), name="复制为 INSERT", timeout=8))


def test_hidden_columns_still_export_all_fields(ui_instance):
    """data_page.toolbar.columns.card, data_page.export_menu.csv, data_page.row_menu,
    data_page.row_menu.copy_insert: native CSV output and clipboard still use all fields.
    """
    inst = ui_instance("topcsvfile")
    frame = ops.open_table_for_qa(inst, "widgets")
    with step("hide_all_fields_and_save_real_current_page_csv"):
        A.click(button(frame, "列显隐"))
        A.click(button(frame, "全部隐藏"))
        A.wait_until(lambda: "已显示 0 / 3 列" in ops.labels(frame), 8, "全部隐藏已生效")
        close_panel(frame)
        A.click(button(frame, "导出"))
        A.click(button(frame, "CSV (.csv)"))
        A.click(button(A.wait_dialog(inst.app, "导出范围"), "当前页"))
        target = inst.home / "s10-current.csv"
        pick_export_target(inst, "sqarvo-export.csv", target)
        confirm = A.wait_dialog(inst.app, "导出已加载的 3 行为 CSV？")
        expect(not target.exists(), "确认前没有输出文件")
        A.click(button(confirm, "导出"))
        A.wait_until(target.is_file, 12, "确认后真实 CSV 已写入")
        with target.open(encoding="utf-8-sig", newline="") as stream:
            rows = list(csv.reader(stream))
        expect(rows == [["id", "name", "qty"], ["1", "bolt", "10"],
                        ["2", "nut", "20"], ["3", "gear", "5"]],
               "列显隐不改变 CSV 字段顺序及行数据", rows)

    with step("copy_insert_with_no_visible_data_columns"):
        from test_14_inspector_no_cache import _clipboard_text

        A.wait_dialog(inst.app, "导出完成")
        A.press_keys("Escape")
        A.wait_gone(lambda: A.find_dialog(inst.app, "导出完成"), 8, "关闭完成对话框")
        row_number = A.find_one(frame, role_in=("table cell",), name="1", timeout=8)
        A.mouse_click(row_number, button=3)
        copy_row_menu_as_insert(frame)
        copied = _clipboard_text()
        expect(copied and all(value in copied for value in ('"id"', '"name"', '"qty"', "'bolt'")),
               "全隐藏仍按完整字段复制 INSERT", copied)

    with step("cancel_live_whole_table_export_and_clean_temp_file"):
        A.click(button(frame, "导出"))
        A.click(button(frame, "CSV (.csv)"))
        A.click(button(A.wait_dialog(inst.app, "导出范围"), "整张表"))
        directory = inst.home / "cancelled"
        directory.mkdir()
        target = directory / "cancelled.csv"
        pick_export_target(inst, "sqarvo-export.csv", target)
        confirm = wait_export_confirmation(inst, "导出整张表为 CSV？")
        with closing(sqlite3.connect(inst.db)) as db:
            db.execute("BEGIN EXCLUSIVE")
            try:
                A.click(button(confirm, "导出"))
                progress = A.wait_dialog(inst.app, "正在导出整张表为 CSV…", timeout=8)
                A.click(button(progress, "取消"))
                A.wait_until(lambda: "用户取消整表导出" in inst.log_text(), 5, "取消已登记")
            finally:
                db.rollback()
        A.wait_dialog(inst.app, "已取消导出", timeout=12)
        expect(not list(directory.iterdir()), "取消后目标文件和临时文件均已清理")
