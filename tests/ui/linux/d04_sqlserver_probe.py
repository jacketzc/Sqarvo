"""Native GTK behavior against a disposable, loopback SQL Server fixture."""
import json
from pathlib import Path
from uuid import uuid4

import pytest

import adapter as A
import ops
from test_01_startup import _select_form_option
from test_05_disconnect import disconnect_confirmation
from test_14_inspector_no_cache import _ddl_text, _inspector, _pane_button
from test_21_data_page_top_toolbar import pick_export_target, wait_export_confirmation
from test_22_data_page_grid import row_cell
from test_24_data_page_editing import entry
from test_19_workspace_tabs import tab
from test_28_sql_workspace_layout import _paused_backend
from test_30_completion_lifecycle import select_item
from test_30_sql_completion import _suggest
from test_40_table_design import object_menu
from test_49_saved_queries import _button, _name, _queries
from test_45_view_design import inspector_view_ddl


def _fixture(request):
    path = request.config.getoption("--d04-sqlserver-fixture")
    if not path:
        pytest.skip("pass --d04-sqlserver-fixture for a preloaded loopback SQL Server")
    fixture = json.loads(Path(path).read_text(encoding="utf-8"))
    profile = fixture["profile"]
    assert profile["driver"] == "sqlserver" and profile["host"] == "127.0.0.1"
    assert profile["database"].startswith("d04_")
    assert fixture["peer_database"].startswith("d04_")
    assert profile["database"] != fixture["peer_database"]
    return fixture


@pytest.fixture
def sqlserver_ui(ui_instance, request, monkeypatch):
    fixture = _fixture(request)
    profile = fixture["profile"]
    monkeypatch.setenv("SQARVO_D04_TEST_PASSWORD", fixture["password"])
    if request.node.name == "test_sqlserver_lost_picker_switch_releases_the_session":
        monkeypatch.setenv("SQARVO_QA_DROP_SUCCESS_REPLY", "CatalogPickerSwitch")
    inst = ui_instance("d04_sqlserver")
    profile_path = inst.home / "sqlserver.json"
    profile_path.write_text(json.dumps(profile), encoding="utf-8")
    inst.start(extra_args=("--qa-profile", str(profile_path),
                           "--qa-password-env", "SQARVO_D04_TEST_PASSWORD",
                           "--lang", "zh", "--window-size", "1440x800"))
    frame = inst.frame()
    ops.wait_connected(frame, profile["name"], timeout=35)
    navigation = A.find_one(frame, role_in=("grouping",), name="导航")
    return inst, frame, navigation, profile["database"], fixture["peer_database"]


def row(navigation, name):
    return ops.find_row(navigation, exact_name=name, showing=True, timeout=15)


def select(navigation, name):
    def selected():
        item = ops.find_row(navigation, exact_name=name, showing=True)
        return item and "selected" in A.states(item)

    ops.click_tree_until(lambda: A.find_one(row(navigation, name), role_in=("label",), name=name),
                         selected, timeout=15, what=f"selected SQL Server node {name}")


def test_sqlserver_native_form_and_saved_credential_reconnect(ui_instance, request):
    """dialogs.connection.driver, dialogs.connection.fields.port,
    dialogs.connection.fields.password, dialogs.connection.fields.tls,
    object_tree.ctx_menu.disconnect, object_tree.tree.row.conn.
    """
    fixture = _fixture(request)
    profile = fixture["profile"]
    inst = ui_instance("d04_native_form").start(extra_args=("--lang", "zh", "--window-size", "1440x800"))
    frame = inst.frame()
    dialog = ops.open_connection_dialog(inst.app, frame)
    driver = A.find_one(dialog, role_in=("combo box",), name="驱动")
    A.mouse_click(driver)
    option = A.wait_until(
        lambda: next((item for item in A.query(driver, role_in=("list item",))
                      if "showing" in A.states(item)
                      and A.query(item, role_in=("label",), name_contains="（sqlserver）")), None),
        10, "registered SQL Server driver option",
    )
    assert A.Atspi.Selection.select_child(option.get_parent(), option.get_index_in_parent())
    A.press_keys("Return")

    def field(label):
        return A.find_one(dialog, role_in=("entry", "text", "password text"), name=label)

    assert A.text_value(field("端口")) == "1433"
    tls = A.find_one(dialog, role_in=("combo box",), name="TLS 模式")
    A.find_one(tls, role_in=("label",), name_contains="verify-full")
    tls_mode = profile.get("tls_mode", "verify-full")
    if tls_mode == "required":
        _select_form_option(tls, "必需加密（required，不校验证书）")
    else:
        assert tls_mode == "verify-full"
    alias = "D04 saved SQL Server"
    for label, value in (("主机", profile["host"]), ("端口", str(profile.get("port", 1433))),
                         ("用户名", profile["username"]), ("数据库（可选）", profile["database"]),
                         ("别名（可选）", alias), ("密码", fixture["password"])):
        A.set_text(field(label), value)
    _button(dialog, "保存并连接")
    ops.wait_connected(frame, alias, timeout=35)

    store = Path(inst.env["XDG_CONFIG_HOME"]) / "sqarvo" / "connections.json"
    snapshot = store.read_text(encoding="utf-8")
    saved = next(item for item in json.loads(snapshot)["profiles"] if item["driver_id"] == "sqlserver")
    assert saved["credential_ref"] and "password" not in saved
    confirm = disconnect_confirmation(inst, frame, "已连接", name=alias)
    _button(confirm, "断开连接")
    disconnected = ops.find_row(frame, "未连接", exact_name=alias, timeout=15)
    A.mouse_click(A.find_one(disconnected, role_in=("label",), name=alias), count=2)
    ops.wait_connected(frame, alias, timeout=35)
    row(frame, profile["database"])


def test_sqlserver_routes_objects_search_and_queries(sqlserver_ui):
    """dialogs.connection, dialogs.connection.driver, dialogs.connection.fields.port,
    dialogs.connection.fields.password, dialogs.connection.fields.tls,
    object_tree.tree.row.catalog, object_tree.tree.row.group, object_tree.tree.row.object,
    object_tree.search.remote, tabs.query.database_picker, tabs.query.editor,
    tabs.query.saved_queries, objects_page.queries, tabs.strip.tab.table,
    data_page.toolbar.export, data_page.export_menu, data_page.export_menu.csv,
    data_page.export_menu.insert, data_page.export_menu.dump,
    data_page.txn_chooser, object_tree.ctx_menu.dump_table.
    """
    inst, frame, nav, primary, peer = sqlserver_ui
    with ops.step("open_same_named_tables_using_catalog_and_schema"):
        for database, schema, marker in (
            (primary, "d04_first", "d04-primary"),
            (primary, "d04_second", "d04-alternate"),
            (peer, "d04_third", "d04-peer"),
        ):
            if database == peer:
                ops.expand_tree_row(row(nav, primary))
                A.mouse_scroll(nav, -12)
            if not ops.find_row(nav, exact_name=schema, showing=True):
                ops.expand_tree_row(row(nav, database))
            select(nav, schema)
            objects = A.find_one(frame, role_in=("grouping",), name="Objects", timeout=15)
            A.mouse_click(A.find_one(objects, role_in=("label",), name="d04_same"), count=2)
            A.find_one(frame, role_in=("table cell",), name=marker, timeout=20)

    with ops.step("read_only_transaction_and_snapshot_are_unavailable"):
        _button(frame, "开始事务")
        cancel = A.find_one(frame, role_in=("button",), name="取消（不开始事务）", timeout=10)
        assert not any("showing" in A.states(item) for item in
                       A.query(frame, role_in=("check box",), name="只读"))
        A.click(cancel)
        _button(frame, "导出")
        assert not any("showing" in A.states(item) for item in
                       A.query(frame, role_in=("button",), name="转储表 (.sql)"))
        _button(frame, "CSV (.csv)")
        target = inst.home / "d04-page.csv"
        pick_export_target(inst, "sqarvo-export.csv", target)
        confirm = wait_export_confirmation(inst, "导出已加载的 1 行为 CSV？")
        _button(confirm, "导出")
        A.wait_until(target.is_file, 12, "CSV written from the current page")
        assert "d04-peer" in target.read_text(encoding="utf-8")
        _button(A.wait_dialog(inst.app, "导出完成"), "关闭")
        _button(frame, "导出")
        _button(frame, "INSERT 语句 (.sql)")
        target = inst.home / "d04-page.sql"
        pick_export_target(inst, "sqarvo-insert.sql", target)
        confirm = wait_export_confirmation(inst, "导出已加载的 1 行为 INSERT 语句？")
        _button(confirm, "导出")
        A.wait_until(target.is_file, 12, "INSERT script written from the current page")
        sql = target.read_text(encoding="utf-8")
        assert f"INSERT INTO [{peer}].[d04_third].[d04_same]" in sql
        assert "N'd04-peer'" in sql
        _button(A.wait_dialog(inst.app, "导出完成"), "关闭")
        ops.expand_tree_row(row(nav, "d04_third"))
        row(nav, "Functions")
        row(nav, "Procedures")
        assert not ops.find_row(nav, exact_name="Triggers", showing=True)
        ops.expand_tree_row(row(nav, "Tables"))

        def table_label():
            return A.find_one(row(nav, "d04_same"), role_in=("label",), name="d04_same")

        menu = object_menu(frame, table_label, "ctx.open-object")
        assert not A.query(menu, role_in=("menu item",), name="转储表…")
        A.press_keys("Escape")

    with ops.step("search_returns_fully_qualified_matches"):
        entry = A.find_one(nav, role_in=("text", "entry"), name="搜索资源…")
        A.set_text(entry, "d04_same")
        A.click(A.find_one(nav, role_in=("toggle button",), name="更多"))
        menu = A.find_one(frame, role_in=("menu",), name="更多", timeout=10)
        remote = A.find_one(menu, role_in=("menu item",), name="搜索已连接的数据库")
        A.wait_enabled(remote, 10)
        A.click(remote)
        results = A.find_one(nav, role_in=("list",), name="远程搜索结果", timeout=15)
        for schema in ("d04_first", "d04_second", "d04_third"):
            A.find_one(results, role_in=("label",), name=schema, timeout=15)
        A.set_text(entry, "")

    with ops.step("tsql_batches_and_native_database_switch"):
        select(nav, "d04_third")
        page = ops.open_sql_page(frame)
        A.find_one(page, role_in=("combo box",), name=peer, timeout=15)
        ops.write_sql(page, "DECLARE @d04_value int = 17; SELECT @d04_value;\nGO\n"
                            "SELECT DB_NAME(), N'GO';")
        ops.execute_sql(page)
        A.find_one(page, role_in=("table cell",), name="17", timeout=20)
        ops.pick_result(page, "结果 2")
        A.find_one(page, role_in=("table cell",), name=peer, timeout=20)
        A.find_one(page, role_in=("table cell",), name="GO")

        ops.write_sql(page, "BEGIN TRANSACTION; SELECT @@TRANCOUNT;")
        ops.execute_sql(page)
        A.find_one(page, role_in=("table cell",), name="1", timeout=20)
        picker = A.find_one(page, role_in=("combo box",), name=peer)
        A.wait_until(lambda: "sensitive" not in A.states(picker), 15,
                     "switching is disabled while the native transaction is open")
        ops.write_sql(page, "ROLLBACK TRANSACTION; SELECT DB_NAME();")
        ops.execute_sql(page)
        A.wait_enabled(picker, 15, "database selection after rollback")
        select_item(page, peer, primary)
        A.find_one(page, role_in=("combo box",), name=primary, timeout=15)
        ops.write_sql(page, "SELECT DB_NAME(), marker FROM [d04_first].[d04_same]")
        ops.execute_sql(page)
        A.find_one(page, role_in=("table cell",), name="d04-primary", timeout=20)

    with ops.step("native_use_and_transaction_end_keep_the_original_session"):
        def run_for_row(sql, marker):
            ops.write_sql(page, sql)
            ops.execute_sql(page)
            return A.wait_until(
                lambda: next((r[r.index(marker):] for r in ops.data_rows(page) if marker in r), None),
                20, f"result {marker}",
            )

        primary_sql = primary.replace("]", "]]")
        peer_sql = peer.replace("]", "]]")
        marker = "d04-use-autocommit"
        before = run_for_row(f"USE [{peer_sql}]; SELECT N'{marker}', DB_NAME(), @@SPID;", marker)
        assert before[:2] == [marker, peer]
        A.find_one(page, role_in=("combo box",), name=peer)
        marker = "d04-follow-up"
        assert run_for_row(f"SELECT N'{marker}', DB_NAME(), @@SPID;", marker) == [
            marker, peer, before[2],
        ]
        absent = f"d04_absent_{uuid4().hex[:16]}"
        ops.write_sql(page, f"USE [{absent}];")
        ops.execute_sql(page)
        ops.switch_results_tab(page, "消息")
        A.wait_until(lambda: "> Error:" in ops.messages_log_text(page), 20,
                     "native USE refused a missing database")
        marker = "d04-after-rejected-use"
        assert run_for_row(f"SELECT N'{marker}', DB_NAME(), @@SPID;", marker) == [
            marker, peer, before[2],
        ]
        for database, quoted, command in (
            (primary, primary_sql, "ROLLBACK"),
            (peer, peer_sql, "COMMIT"),
        ):
            marker = f"d04-before-{command}"
            assert run_for_row(f"USE [{quoted}]; BEGIN TRANSACTION; "
                               f"SELECT N'{marker}', DB_NAME(), @@SPID, @@TRANCOUNT;", marker) == [
                marker, database, before[2], "1",
            ]
            picker = A.find_one(page, role_in=("combo box",), name=database, timeout=15)
            A.wait_until(lambda: "sensitive" not in A.states(picker), 15,
                         "picker follows the actual database and stays locked during the transaction")
            marker = f"d04-after-{command}"
            assert run_for_row(f"{command} TRANSACTION; "
                               f"SELECT N'{marker}', DB_NAME(), @@SPID, @@TRANCOUNT;", marker) == [
                marker, database, before[2], "0",
            ]
            A.wait_enabled(picker, 15, "verified transaction ended on the same session")
        select_item(page, peer, primary)
        A.find_one(page, role_in=("combo box",), name=primary, timeout=15)

    with ops.step("completion_resolves_schema_and_its_columns"):
        sql = "SELECT * FROM d04_first.d04_sa"
        editor, _ = _suggest(inst, page, sql, len(sql), "d04_same")
        A.press_keys("Return")
        assert "d04_first.d04_same" in A.text_value(editor)
        sql = "SELECT t.mar FROM d04_first.d04_same AS t"
        _suggest(inst, page, sql, sql.index(" FROM"), "marker")
        A.press_keys("Escape")

    with ops.step("saved_query_is_available_from_the_database_scope"):
        ops.write_sql(page, "SELECT marker FROM [d04_first].[d04_same]")
        _button(page, "保存查询")
        _name(inst, "D04 saved query")
        select(nav, primary)
        A.find_one(_queries(frame), role_in=("label",), name="D04 saved query", timeout=15)


def test_sqlserver_lost_picker_switch_releases_the_session(sqlserver_ui):
    """tabs.query.database_picker keeps SQL disabled after an unconfirmed native switch."""
    inst, frame, nav, primary, peer = sqlserver_ui
    select(nav, primary)
    page = ops.open_sql_page(frame)
    sql = "SELECT DB_NAME(), N'd04 original database'"
    ops.write_sql(page, sql)
    ops.execute_sql(page)
    A.wait_until(lambda: any({primary, "d04 original database"} <= set(row)
                            for row in ops.data_rows(page)),
                 20, "the original SQL Server session is confirmed")
    execute = A.find_one(page, role_in=("button",), name="执行全文")
    A.wait_enabled(A.find_one(page, role_in=("combo box",), name=primary), 15,
                   "catalog picker is ready")
    offset = len(inst.log_text())
    select_item(page, primary, peer)
    A.wait_until(lambda: "[qa.reply] suppressed successful CatalogPickerSwitch" in inst.log_text()[offset:],
                 15, "the driver's successful switch reply was withheld")
    A.wait_until(lambda: "[qa.rpc] dispatch Disconnect" in inst.log_text()[offset:],
                 15, "the now ambiguous physical session is released")
    assert "sensitive" not in A.states(execute)
    assert A.text_value(ops.editor(page)) == sql
    assert "[db-rpc] ExecuteQuery" not in inst.log_text()[offset:]


def test_sqlserver_cancel_during_database_verification(sqlserver_ui):
    """tabs.query.actions settles cancellation before SQL dispatch and reuses the session."""
    inst, frame, nav, primary, _ = sqlserver_ui
    select(nav, primary)
    page = ops.open_sql_page(frame)

    def read_spid(marker):
        ops.write_sql(page, f"SELECT N'{marker}', CAST(@@SPID AS int)")
        ops.execute_sql(page)
        return A.wait_until(
            lambda: next((row[-1] for row in ops.data_rows(page) if marker in row), None),
            15, "the original SQL Server session returns its SPID",
        )

    spid = read_spid("d04 before preflight cancel")
    picker = A.find_one(page, role_in=("combo box",), name=primary)
    A.wait_enabled(picker, 15, "previous query and context refresh have settled")
    execute = A.find_one(page, role_in=("button",), name="执行全文")
    editor = ops.write_sql(page, "SELECT N'd04 must not execute'")
    offset = len(inst.log_text())
    with _paused_backend(inst):
        ops.execute_sql(page)
        A.wait_until(lambda: "[qa.rpc] dispatch GetSessionContext" in inst.log_text()[offset:],
                     8, "native Database verification is in flight")
        assert "[db-rpc] ExecuteQuery" not in inst.log_text()[offset:]
        A.mouse_click(editor)
        A.press_keys("Escape")
        A.wait_until(lambda: "取消决策" in inst.log_text()[offset:], 8, "cancel is registered")
    A.wait_enabled(execute, 15, "the query settles after the verification reply")
    assert "[db-rpc] ExecuteQuery" not in inst.log_text()[offset:]
    assert read_spid("d04 after preflight cancel") == spid


def test_sqlserver_go_refreshes_schema_tree_and_cached_completion(sqlserver_ui):
    """object_tree.tree.row.catalog, object_tree.tree.row.group,
    object_tree.tree.row.object, objects_page.table, tabs.query.editor.
    """
    inst, frame, nav, primary, _ = sqlserver_ui
    ops.expand_tree_row(row(nav, primary))
    ops.expand_tree_row(row(nav, "d04_first"))
    ops.expand_tree_row(row(nav, "Tables"))
    row(nav, "d04_same")
    select(nav, "d04_first")
    objects = A.find_one(frame, role_in=("grouping",), name="Objects")
    A.find_one(objects, role_in=("label",), name="d04_same")
    first = ops.open_sql_page(frame)
    first_title = ops.query_tab_names(frame)[-1]
    second = ops.open_sql_page(frame)
    upper_db = primary.upper().replace("'", "''")
    ops.write_sql(second, f"SELECT IIF(DB_ID(N'{upper_db}') = DB_ID(), 1, 0), "
                          "IIF(SCHEMA_ID(N'D04_FIRST') = SCHEMA_ID(N'd04_first'), 1, 0);")
    ops.execute_sql(second)
    db_variant, schema_variant = ops.wait_query_done(second)[0][-2:]
    database = (primary.upper() if db_variant == "1" else primary).replace("]", "]]")
    schema = "D04_FIRST" if schema_variant == "1" else "d04_first"
    created = f"d04_same_{uuid4().hex[:10]}"
    # Give the first editor time to populate its cache after it is mapped
    # again. The assertions below establish the actual order of events.
    offset = len(inst.log_text())
    ops.write_sql(second, "WAITFOR DELAY '00:00:07'; SELECT 31; SELECT 32;\nGO\n"
                          f"IF 1 = 1 BEGIN CREATE TABLE [{database}].[{schema}].{created}(id int); END;")
    ops.execute_sql(second)
    A.wait_until(lambda: "[db-rpc] ExecuteQuery" in inst.log_text()[offset:],
                 15, "delayed DDL run has been dispatched")
    A.mouse_click(tab(frame, first_title), horizontal_fraction=0.25)
    sql = "SELECT * FROM d04_first.d04_sa"
    offset = len(inst.log_text())
    editor, _ = _suggest(inst, first, sql, len(sql), "d04_same")
    assert not A.query(editor, name=created)
    A.press_keys("Escape")
    A.wait_gone(lambda: any("showing" in A.states(node)
                            for node in A.query(editor, name="d04_same")),
                5, "dismiss the first completion popup before reading the same cached scope")
    _suggest(inst, first, sql, len(sql), "d04_same")
    A.press_keys("Escape")
    row(nav, created)
    first_id = f"tab-q{first_title.rsplit(' ', 1)[-1]}"
    trace = inst.log_text()[offset:]
    assert 0 <= trace.find(f"[qa.sql-completion] cache hit {first_id}") < trace.find(
        f"[qa.sql-completion] cache invalidated {first_id}"
    ), "the mapped editor must reuse its original cache before the DDL invalidates it"
    offset = len(inst.log_text())
    # Refine the visible proposals while retaining the same metadata lookup.
    # Shared fixtures can contain more matches than the popup shows at once.
    narrowed = f"SELECT * FROM d04_first.{created[:-1]}"
    _suggest(inst, first, narrowed, len(narrowed), created)
    assert f"[qa.sql-completion] cache miss {first_id}" in inst.log_text()[offset:]
    A.press_keys("Escape")
    A.window_action(frame, "win.tab-1")
    A.find_one(objects, role_in=("label",), name=created, timeout=15)


def test_sqlserver_inspector_distinguishes_reconstructed_and_native_ddl(sqlserver_ui):
    """inspector.object.ddl, inspector.object.ddl.warning, inspector.pane_switch.ddl."""
    _, frame, nav, primary, _ = sqlserver_ui
    ops.expand_tree_row(row(nav, primary))
    ops.expand_tree_row(row(nav, "d04_first"))
    ops.expand_tree_row(row(nav, "Tables"))
    select(nav, "d04_same")
    panel = _inspector(frame)
    A.find_one(panel, role_in=("label",), name="d04_same", timeout=15)
    A.click(_pane_button(frame, "DDL"))
    A.find_one(panel, role_in=("label",), name_contains="客户端拼装", timeout=15)
    reconstructed = A.wait_until(lambda: _ddl_text(frame), 15, "reconstructed CREATE TABLE")
    assert "[d04_first].[d04_same]" in reconstructed
    ops.expand_tree_row(row(nav, "Views"))
    select(nav, "d04_native_view")
    inspector_view_ddl(frame, "CREATE VIEW d04_first.d04_native_view AS SELECT id FROM d04_first.d04_same")
    assert not any("showing" in A.states(item) for item in
                   A.query(panel, role_in=("label",), name_contains="客户端拼装"))


def test_sqlserver_grid_writes_read_back_on_a_separate_session(sqlserver_ui):
    """data_page.grid, data_page.editor, status_bar.row1.ops.add,
    status_bar.row1.ops.apply, status_bar.row1.ops.delete.
    """
    inst, frame, nav, primary, _ = sqlserver_ui
    ops.expand_tree_row(row(nav, primary))
    ops.expand_tree_row(row(nav, "d04_first"))
    ops.expand_tree_row(row(nav, "Tables"))
    select(nav, "d04_first")
    reader = ops.open_sql_page(frame)
    reader_title = ops.query_tab_names(frame)[-1]
    table = f"d04_grid_{uuid4().hex[:10]}"
    qualified = f"d04_first.{table}"
    ops.write_sql(reader, f"CREATE TABLE {qualified} (id int IDENTITY PRIMARY KEY, "
                          "marker nvarchar(40) NOT NULL DEFAULT N'd04-initial');")
    ops.execute_sql(reader)
    select(nav, table)
    A.press_keys("Return")
    tab(frame, table)

    def read_back(expected, step):
        A.mouse_click(tab(frame, reader_title), horizontal_fraction=0.25)
        receipt = f"d04-{step}"
        ops.write_sql(reader, f"SELECT N'{receipt}', COUNT(*), COALESCE(MAX(id), 0), "
                              f"COALESCE(MAX(marker), N'empty') FROM {qualified};")
        ops.execute_sql(reader)
        assert A.wait_until(
            lambda: next((r[r.index(receipt) + 1:] for r in ops.data_rows(reader) if receipt in r), None),
            20, f"independent SQL read after {step}",
        ) == expected
        A.mouse_click(tab(frame, table), horizontal_fraction=0.25)

    def apply(receipt, requires_confirmation=False):
        _button(frame, "应用更改")
        if requires_confirmation:
            confirm = A.wait_dialog(inst.app, "确认提交变更？")
            _button(confirm, "确认提交")
        A.find_one(frame, role_in=("label",), name_contains=receipt, timeout=15)

    _button(frame, "新增行：在当前表末尾新增一行")
    apply("已插入 1 行")
    _button(frame, "刷新当前页")
    row_cell(frame, "d04-initial")
    read_back(["1", "1", "d04-initial"], "insert")

    A.mouse_click(row_cell(frame, "d04-initial"))
    A.press_keys("F2")
    A.set_text(entry(frame), "d04-updated")
    A.press_keys("Return")
    apply("已提交 1 行 · 失败 0 行 · 脏行 0")
    _button(frame, "刷新当前页")
    row_cell(frame, "d04-updated")
    read_back(["1", "1", "d04-updated"], "update")

    updated_row = row_cell(frame, "d04-updated").get_parent()
    A.mouse_click(A.query(updated_row, role_in=("table cell",), name="1")[0])
    _button(frame, "删除选中行：标记为待删除（提交前可撤销）")
    apply("已提交 1 行 · 失败 0 行 · 脏行 0", requires_confirmation=True)
    row_cell(frame, "!1")
    read_back(["0", "0", "empty"], "delete")
    _button(frame, "刷新当前页")
    grid = A.find_one(frame, role_in=("tree table",), name="数据网格", timeout=10)
    A.wait_gone(lambda: A.query(grid, role_in=("table cell",), name="d04-updated"),
                15, "the refreshed grid no longer contains the deleted row")


def test_sqlserver_incomplete_key_refresh_cannot_edit_the_neighbor(sqlserver_ui):
    """data_page.editor, data_page.row_menu.delete, status_bar.row1.ops.delete."""
    _, frame, nav, primary, _ = sqlserver_ui
    ops.expand_tree_row(row(nav, primary))
    ops.expand_tree_row(row(nav, "d04_first"))
    ops.expand_tree_row(row(nav, "Tables"))
    select(nav, "d04_first")
    reader = ops.open_sql_page(frame)
    reader_title = ops.query_tab_names(frame)[-1]
    table = f"d04_rekey_{uuid4().hex[:10]}"
    qualified = f"d04_first.{table}"
    ops.write_sql(reader, f"CREATE TABLE {qualified} ("
                          "id AS (quantity * 10) PERSISTED PRIMARY KEY, "
                          "marker nvarchar(40) NOT NULL, quantity int NOT NULL, "
                          "payload AS CONVERT(varbinary(max), REPLICATE(CONVERT(varchar(max),'x'), "
                          "CASE WHEN quantity = 3 THEN 69632 ELSE 8 END)) PERSISTED); "
                          f"INSERT INTO {qualified} (marker, quantity) "
                          "VALUES (N'd04-first', 1), (N'd04-neighbor', 2);")
    ops.execute_sql(reader)
    select(nav, table)
    A.press_keys("Return")
    tab(frame, table)

    def stage_quantity(marker, value):
        row_widget = row_cell(frame, marker).get_parent()
        cells = A.query(row_widget, role_in=("table cell",))
        A.mouse_click(cells[3])
        A.press_keys("F2")
        A.set_text(entry(frame), value)
        A.press_keys("Return")

    stage_quantity("d04-first", "3")
    stage_quantity("d04-neighbor", "1")
    _button(frame, "应用更改")
    A.find_one(frame, role_in=("label",), name_contains="已提交 2 行", timeout=15)
    A.mouse_click(row_cell(frame, "d04-first"))
    A.press_keys("F2")
    refresh_reason = "请刷新当前页后再编辑或删除该行"
    A.find_one(frame, role_in=("label",), name_contains=refresh_reason, timeout=15)
    first_row = row_cell(frame, "d04-first").get_parent()
    row_number = A.query(first_row, role_in=("table cell",))[0]
    A.mouse_click(row_number, button=3)
    menu = A.find_one(frame, role_in=("menu",), name="数据行菜单")
    command = A.find_one(menu, role_in=("menu item",), name="删除行")
    assert "sensitive" not in A.states(command)
    A.find_one(menu, role_in=("menu item",), name=refresh_reason)
    A.press_keys("Escape")
    delete = A.find_one(frame, role_in=("button",), name="删除选中行：标记为待删除（提交前可撤销）")
    assert "sensitive" not in A.states(delete)
    assert A.description(delete) == refresh_reason

    A.mouse_click(tab(frame, reader_title), horizontal_fraction=0.25)
    ops.write_sql(reader, f"SELECT id, marker, DATALENGTH(payload) FROM {qualified} ORDER BY id")
    ops.execute_sql(reader)
    rows = ops.wait_query_done(reader, min_rows=2)
    assert [values[-3:] for values in rows] == [["10", "d04-neighbor", "8"],
                                                ["30", "d04-first", "69632"]]


def test_missing_odbc_driver(ui_instance, monkeypatch):
    """dialogs.connection.status distinguishes a missing driver from a locked keyring."""
    inst = ui_instance("missing_odbc")
    monkeypatch.setenv("ODBCSYSINI", str(inst.home))
    (inst.home / "odbcinst.ini").touch()
    monkeypatch.setenv("SQARVO_D04_TEST_PASSWORD", uuid4().hex)
    profile = inst.home / "driver.json"
    profile.write_text(json.dumps(dict(driver="sqlserver", host="127.0.0.1", port=1433,
                                       username="demo", database="commerce", tls_mode="required")))
    inst.start(extra_args=("--lang", "zh", "--qa-profile", str(profile),
                           "--qa-password-env", "SQARVO_D04_TEST_PASSWORD"))
    message = A.find_one(inst.app, role_in=("label",), name_contains="[sqlserver.odbc_missing]", timeout=15)
    assert "Microsoft ODBC Driver 18" in A.nm(message)
    assert "凭据库" not in A.nm(message)
