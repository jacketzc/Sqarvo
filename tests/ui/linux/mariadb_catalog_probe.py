"""Run explicitly against the disposable two-catalog MariaDB fixture on port 55306."""
import json

import adapter as A
import ops


def test_english_catalog_placeholder(ui_instance, monkeypatch):
    """tabs.query.database_picker: the first item follows the English UI language."""
    monkeypatch.setenv("SQARVO_S8_FIXTURE_PASSWORD", "sqarvo_ui_scope_test_only")
    inst = ui_instance("s8_english_catalog")
    profile = inst.home / "profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": 55306,
        "username": "sqarvo_ui_scope", "tls_mode": "disabled", "read_only": True,
    }))
    inst.start(extra_args=("--qa-profile", str(profile),
                           "--qa-password-env", "SQARVO_S8_FIXTURE_PASSWORD",
                           "--lang", "en", "--window-size", "1440x800"))
    frame = inst.frame()
    ops.wait_connected(frame, "127.0.0.1:55306", timeout=35, status="Connected")
    button = A.find_one(frame, role_in=("button",), name="New Query")
    A.wait_enabled(button, 15, "New Query is available")
    A.click(button)
    picker = A.find_one(frame, role_in=("combo box",), name="No database selected", timeout=15)
    A.wait_enabled(picker, 15, "Catalog picker is available")
    A.mouse_click(picker, horizontal_fraction=0.65, vertical_fraction=0.8)
    A.wait_until(lambda: "expanded" in A.states(picker), 8, "Catalog picker expanded")

    def entries():
        labels = [A.nm(label) for item in A.query(picker, role_in=("list item",))
                  for label in A.query(item, role_in=("label",)) if "showing" in A.states(label)]
        return labels if "sqarvo_test_b" in labels else None

    assert A.wait_until(entries, 12, "Catalog entries loaded")[0] == "No database selected"


def test_mariadb_catalog_and_permission_refusal_preserve_sql_target(ui_instance, monkeypatch):
    """shell.title, shell.toolbar.target, tabs.query.database_picker, tabs.query.state, objects_page.table."""
    monkeypatch.setenv("SQARVO_S8_FIXTURE_PASSWORD", "sqarvo_ui_scope_test_only")
    inst = ui_instance("s8_mariadb_permissions")
    profile = inst.home / "profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": 55306,
        "username": "sqarvo_ui_scope", "tls_mode": "disabled", "read_only": True,
    }))
    inst.start(extra_args=("--qa-profile", str(profile),
                            "--qa-password-env", "SQARVO_S8_FIXTURE_PASSWORD",
                            "--lang", "zh", "--window-size", "1440x800"))
    frame = inst.frame()
    ops.wait_connected(frame, "127.0.0.1:55306", timeout=35)
    nav = A.find_one(frame, role_in=("grouping",), name="导航")
    database = ops.find_row(nav, "库", exact_name="sqarvo_test_b", timeout=12)
    A.mouse_click(A.find_one(database, role_in=("label",), name="sqarvo_test_b"))
    objects = A.find_one(frame, role_in=("grouping",), name="Objects", timeout=10)
    A.find_one(objects, role_in=("label",), name="s6_orders", timeout=15)
    toolbar = A.find_one(frame, role_in=("grouping", "tool bar"), name="主工具条")
    for category in ("Tables", "Views", "Functions"):
        A.find_one(toolbar, role_in=("button", "toggle button"), name=category, timeout=8)
    assert not A.query(toolbar, role_in=("button", "toggle button"), name="Queries")

    page = ops.open_sql_page(frame)
    A.find_one(frame, role_in=("label",), name="MariaDB · sqarvo_test_b", timeout=12)
    title = A.nm(frame)
    ops.write_sql(page, "SELECT id FROM sqarvo_s8_denied.denied")
    ops.execute_sql(page)

    def permission_error():
        message = ops.messages_log_text(page)
        return any(line.startswith("> Error:") and "[mariadb.permission_denied]" in line
                   for line in message.splitlines())

    A.wait_until(permission_error, 12, "真实 MariaDB 权限拒绝")
    assert not ops.data_rows(page)
    assert A.nm(frame) == title

    ops.write_sql(page, "SELECT DATABASE(), owner FROM s6_orders")
    ops.execute_sql(page)
    assert any({"sqarvo_test_b", "peer-fixture"} <= set(row)
               for row in ops.wait_query_done(page))
    assert A.nm(frame) == title
    A.find_one(frame, role_in=("label",), name="MariaDB · sqarvo_test_b")

    # Open and dismiss the SQL catalog popup before explicitly selecting its other real catalog.
    picker = A.find_one(page, role_in=("combo box",), name="sqarvo_test_b", timeout=8)
    toggle = A.find_one(picker, role_in=("toggle button",))
    dispatch = "执行切库（SetSessionContext）"
    before_switch = inst.log_text().count(dispatch)
    A.mouse_click(picker, horizontal_fraction=0.65, vertical_fraction=0.8)
    A.wait_until(lambda: "expanded" in A.states(picker), 8, "真实鼠标打开库下拉")
    A.press_keys("Escape")
    A.wait_until(lambda: "expanded" not in A.states(picker) and "focused" in A.states(toggle),
                 8, "Esc 关闭库下拉并归还焦点")
    assert inst.log_text().count(dispatch) == before_switch
    A.press_keys("Return")
    A.wait_until(lambda: "expanded" in A.states(picker), 8, "键盘重开库下拉")
    entries = A.wait_until(lambda: [
        A.nm(label) for item in A.query(picker, role_in=("list item",))
        for label in A.query(item, role_in=("label",)) if "showing" in A.states(label)
    ], 8, "读取真实库选项")
    A.press_keys("Home")
    for _ in range(entries.index("sqarvo_test")):
        A.press_keys("Down")
    A.press_keys("Return")
    A.find_one(frame, role_in=("label",), name="MariaDB · sqarvo_test", timeout=12)
    ops.write_sql(page, "SELECT DATABASE(), owner FROM s6_orders")
    ops.execute_sql(page)
    A.find_one(page, role_in=("table cell",), name="primary-fixture", timeout=15)
    assert any({"sqarvo_test", "primary-fixture"} <= set(row)
               for row in ops.wait_query_done(page))
    assert inst.log_text().count(dispatch) == before_switch + 1

    # The fixture grants visibility of the database name but denies access to it.
    denied = ops.find_row(nav, "库", exact_name="sqarvo_s8_denied", timeout=12)
    A.mouse_click(A.find_one(denied, role_in=("label",), name="sqarvo_s8_denied"))
    before = inst.log_text().count("[db-rpc] ExecuteQuery")
    blocked = ops.open_sql_page(frame)
    A.wait_until(lambda: "标签 tab-q2 的会话失效" in inst.log_text(),
                 15, "目标库权限拒绝时关闭标签会话")
    execute = A.find_one(blocked, role_in=("button",), name="执行全文")
    assert "sensitive" not in A.states(execute)
    ops.write_sql(blocked, "SELECT DATABASE()")
    A.press_keys("Control_L", "Return")
    A.wait_until(lambda: "标签 tab-q2 的会话已释放" in inst.log_text(),
                 15, "等候拒绝会话的真实释放回执")
    A.wait_until(lambda: A.nm(frame) == "查询 2 — Sqarvo",
                 10, "目标库被拒绝后保留未绑定草稿")
    assert inst.log_text().count("[db-rpc] ExecuteQuery") == before
    assert A.text_value(ops.editor(blocked)) == "SELECT DATABASE()"


def test_mariadb_table_toolbar_reads_and_read_only_transaction(ui_instance, monkeypatch):
    """data_page.toolbar.begin_txn, data_page.txn_chooser, data_page.toolbar.filter,
    data_page.toolbar.sort, data_page.toolbar.columns: real read-only fixture connection.
    """
    from test_21_data_page_top_toolbar import button, close_panel, enter_filter, requests

    monkeypatch.setenv("SQARVO_S10_FIXTURE_PASSWORD", "sqarvo_ui_scope_test_only")
    inst = ui_instance("s10_mariadb_toolbar")
    profile = inst.home / "profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": 55306,
        "username": "sqarvo_ui_scope", "tls_mode": "disabled", "read_only": True,
    }))
    inst.start(extra_args=("--qa-profile", str(profile),
                           "--qa-password-env", "SQARVO_S10_FIXTURE_PASSWORD",
                           "--lang", "zh", "--window-size", "1440x800"))
    frame = inst.frame()
    ops.wait_connected(frame, "127.0.0.1:55306", timeout=35)
    nav = A.find_one(frame, role_in=("grouping",), name="导航")
    database = ops.find_row(nav, "库", exact_name="sqarvo_test_b", timeout=12)
    A.mouse_click(A.find_one(database, role_in=("label",), name="sqarvo_test_b"))
    objects = A.find_one(frame, role_in=("grouping",), name="Objects", timeout=10)
    A.mouse_click(A.find_one(objects, role_in=("label",), name="s6_orders", timeout=15), count=2)
    A.wait_until(lambda: any("peer-fixture" in cells for cells in ops.data_rows(frame)),
                 15, "真实 MariaDB 表已经打开")
    with ops.step("mariadb_sort_filter_on_read_only_connection"):
        A.click(button(frame, "排序"))
        A.click(button(frame, "添加排序"))
        A.click(button(frame, "应用"))
        A.wait_until(lambda: "排序键 1 个，筛选 0 条" in inst.log_text()
                     and inst.log_text().count("数据页已就绪：offset=0，1 行") >= 2,
                     15, "MariaDB 实际排序回执")
        close_panel(frame)
        A.click(button(frame, "筛选"))
        enter_filter(frame, "1")
        A.click(button(frame, "应用"))
        A.wait_until(lambda: requests(inst) == 2
                     and "排序键 1 个，筛选 1 条" in inst.log_text()
                     and inst.log_text().count("数据页已就绪：offset=0，1 行") >= 3,
                     15, "MariaDB 筛选保留排序并返回实际数据")
        close_panel(frame)
        A.click(button(frame, "列显隐"))
        A.click(button(frame, "全部隐藏"))
        A.wait_until(lambda: ["1"] in ops.data_rows(frame), 8, "只读连接保留行号")
        close_panel(frame)
    with ops.step("mariadb_isolation_matrix_and_read_only_begin"):
        A.click(button(frame, "开始事务"))
        button(frame, "取消（不开始事务）")
        choices = [A.nm(choice).upper() for choice in A.query(frame, role_in=("check box", "radio button"))
                   if "sensitive" in A.states(choice)]
        assert all(any(level in name for name in choices)
                   for level in ("SERIALIZABLE", "REPEATABLE READ", "READ COMMITTED", "READ UNCOMMITTED"))
        readonly = A.find_one(frame, role_in=("check box",), name="只读", timeout=8)
        if "checked" not in A.states(readonly):
            A.wait_until(lambda: "focused" in A.states(readonly), 8, "只读选项已聚焦")
            A.press_keys("space")
            A.wait_until(lambda: "checked" in A.states(readonly), 8, "选中只读事务")
        A.click(A.query(frame, role_in=("button",), name="开始事务")[-1])
        A.wait_until(lambda: "事务中（只读）" in inst.log_text(), 12, "MariaDB 真实只读事务")
        A.click(button(frame, "回滚事务"))
        dialog = A.wait_dialog(inst.app, "回滚事务？")
        A.click(button(dialog, "回滚"))
        A.wait_until(lambda: "事务已回滚" in inst.log_text(), 12, "MariaDB 实际回滚")


def test_mariadb_grid_preserves_decimal_date_and_json(ui_instance, monkeypatch):
    """data_page.grid.cell, data_page.grid.header: real DECIMAL, DATE and MariaDB JSON alias."""
    monkeypatch.setenv("SQARVO_S11_FIXTURE_PASSWORD", "sqarvo_ui_scope_test_only")
    inst = ui_instance("s11_mariadb_grid")
    profile = inst.home / "profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": 55306,
        "username": "sqarvo_ui_scope", "tls_mode": "disabled", "read_only": True,
    }))
    inst.start(extra_args=("--qa-profile", str(profile), "--qa-password-env",
                           "SQARVO_S11_FIXTURE_PASSWORD", "--lang", "zh",
                           "--window-size", "1440x800"))
    frame = inst.frame()
    ops.wait_connected(frame, "127.0.0.1:55306", timeout=35)
    nav = A.find_one(frame, role_in=("grouping",), name="导航")
    database = ops.find_row(nav, "库", exact_name="sqarvo_test_b", timeout=12)
    A.mouse_click(A.find_one(database, role_in=("label",), name="sqarvo_test_b"))
    objects = A.find_one(frame, role_in=("grouping",), name="Objects", timeout=10)
    A.mouse_click(A.find_one(objects, role_in=("label",), name="s11_grid_types", timeout=15), count=2)
    with ops.step("read_actual_decimal_date_and_mariadb_json_alias"):
        for value in ("12345678901234567890.1234567890", "2025-02-03", '{"ok":true}'):
            A.find_one(frame, role_in=("table cell",), name=value, timeout=12)
        descriptions = [
            x.get_description() for x in A.query(frame, role_in=("label",),
                                                  name="12345678901234567890.1234567890")
        ]
        A.find_one(frame, role_in=("filler", "column header"), name="amount · decimal(30,10)")
        ops.expect(any("精确十进制" in text and "scale=10" in text for text in descriptions),
                   "DECIMAL 说明保留值的种类与标度", descriptions)
        A.find_one(frame, role_in=("filler", "column header"), name="payload · longtext")
    with ops.step("real_read_only_transaction_disables_add"):
        from test_21_data_page_top_toolbar import button

        A.click(button(frame, "开始事务"))
        readonly = A.find_one(frame, role_in=("check box",), name="只读", timeout=8)
        A.wait_until(lambda: "focused" in A.states(readonly), 8, "只读选项获得焦点")
        if "checked" not in A.states(readonly):
            A.press_keys("space")
            A.wait_until(lambda: "checked" in A.states(readonly), 8, "选择只读事务")
        A.click(A.query(frame, role_in=("button",), name="开始事务")[-1])
        A.wait_until(lambda: "事务中（只读）" in inst.log_text(), 12, "MariaDB 接受只读事务")
        add = button(frame, "新增行：在当前表末尾新增一行")
        A.wait_until(lambda: "sensitive" not in A.states(add), 8, "只读事务不可新增")


def test_mariadb_estimated_page_refresh_does_not_probe_for_last_page(ui_instance, monkeypatch):
    """A09.5/A09.6. status_bar.row1.pager, status_bar.row1.ops.refresh."""
    from test_19_workspace_tabs import tab
    from test_21_data_page_top_toolbar import button, rpc_count
    from test_22_data_page_grid import row_cell

    monkeypatch.setenv("SQARVO_S15_FIXTURE_PASSWORD", "sqarvo_test_only")
    inst = ui_instance("s15_mariadb_pager")
    profile = inst.home / "profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": 55306,
        "username": "sqarvo_test", "tls_mode": "disabled",
    }))
    inst.start(extra_args=("--qa-profile", str(profile), "--qa-password-env",
                           "SQARVO_S15_FIXTURE_PASSWORD", "--lang", "zh",
                           "--window-size", "1440x800"))
    frame = inst.frame()
    ops.wait_connected(frame, "127.0.0.1:55306", timeout=35)
    nav = A.find_one(frame, role_in=("grouping",), name="导航")
    database = ops.find_row(nav, "库", exact_name="sqarvo_test_b", timeout=12)
    A.mouse_click(A.find_one(database, role_in=("label",), name="sqarvo_test_b"))
    objects = A.find_one(frame, role_in=("grouping",), name="Objects", timeout=10)
    A.mouse_click(A.find_one(objects, role_in=("label",), name="s15_pager", timeout=15), count=2)

    with ops.step("real_estimate_disables_last_but_allows_next"):
        row_cell(frame, "pager-1")
        A.find_one(frame, role_in=("label",), name_contains="1 / ≈", timeout=8)
        ops.expect("sensitive" not in A.states(button(frame, "末页（需要总数）")), "estimate cannot locate last")
        A.click(button(frame, "下一页"))
        row_cell(frame, "pager-501")
        A.find_one(frame, role_in=("label",), name_contains="2 / ≈", timeout=8)

    with ops.step("estimated_page_shrinks_externally_and_refresh_reads_once"):
        query = ops.open_sql_page(frame)
        ops.write_sql(query, "DELETE FROM sqarvo_test_b.s15_pager WHERE id > 1")
        ops.execute_sql(query)
        A.wait_until(lambda: "100509" in ops.messages_log_text(query), 15, "real fixture shrink")
        A.mouse_click(tab(frame, "s15_pager"), horizontal_fraction=0.25)
        row_cell(frame, "pager-501")
        before = rpc_count(inst, "BrowseTable")
        A.click(button(frame, "刷新当前页"))
        A.find_one(frame, role_in=("label",), name="本页无数据（offset 500）", timeout=12)
        A.find_one(frame, role_in=("label",), name_contains="2 / ≈", timeout=8)
        ops.expect(rpc_count(inst, "BrowseTable") == before + 1
                   and "offset=500，主动刷新=true，计数=false" in inst.log_text(),
                   "estimated refresh reads this offset once without counting")
        ops.expect("sensitive" not in A.states(button(frame, "下一页")), "has_more is false")
        A.click(button(frame, "上一页"))
        row_cell(frame, "pager-1")
