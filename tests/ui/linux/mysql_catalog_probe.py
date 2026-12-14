"""Exercise MySQL through the isolated Linux desktop and its companion backend."""
import json
import re
import subprocess
import uuid

import pytest

import adapter as A
import ops
from test_15_refresh_regressions import _objects_grid, _objects_page
from test_21_data_page_top_toolbar import button
from test_22_data_page_grid import row_cell
from test_24_data_page_editing import entry
from test_36_sql_result_editing import _grid
from test_40_table_design import design_from_objects, designer, field_names, object_menu, table_name
from test_42_design_indexes import choose_index, choose_index_value, show_section
from test_44_schema_designer import _preview, _sql
from test_45_view_design import design_view, inspector_view_ddl, view_query, view_workspace


@pytest.fixture
def mysql_ui(ui_instance, request, monkeypatch):
    config = request.config.getoption("--d02-mysql-fixture")
    if not config:
        pytest.skip("pass --d02-mysql-fixture for a disposable MySQL 8.0 or 8.4 server")
    with open(config, encoding="utf-8") as source:
        fixture = json.load(source)
    profile = fixture["profile"]
    primary = profile["database"]
    peer = fixture["peer_database"]
    assert (profile["driver"], profile["host"], profile["username"], profile["tls_mode"]) == (
        "mysql", "127.0.0.1", "d06_ui_fixture", "required",
    )
    assert {primary, peer} == {"d06_mysql_primary", "d06_mysql_peer"}

    monkeypatch.setenv("SQARVO_D02_MYSQL_UI_PASSWORD", fixture["password"])
    call = getattr(request.node, "callspec", None)
    release = call.params.get("release") if call else None
    if release == "lost-reply":
        monkeypatch.setenv("SQARVO_QA_DROP_SUCCESS_REPLY", "RejectedTabDisconnect")
    if release == "unsent":
        monkeypatch.setenv("SQARVO_QA_REJECTED_TAB_DISCONNECT_UNSENT", "1")
    if request.node.originalname == "test_mysql_established_tab_close_recovers_original_session":
        monkeypatch.setenv("SQARVO_QA_ESTABLISHED_TAB_DISCONNECT_UNSENT", "1")
    inst = ui_instance("d02_mysql")
    profile_file = inst.home / "mysql.json"
    profile_file.write_text(json.dumps(profile), encoding="utf-8")
    inst.start(extra_args=("--qa-profile", str(profile_file),
                           "--qa-password-env", "SQARVO_D02_MYSQL_UI_PASSWORD",
                           "--lang", "zh", "--window-size", "1440x800"))
    frame = inst.frame()
    ops.wait_connected(frame, f"127.0.0.1:{profile['port']}", timeout=40)
    navigation = A.find_one(frame, role_in=("grouping",), name="导航", timeout=30)

    def select_catalog(catalog):
        row = ops.find_row(navigation, "库", exact_name=catalog, timeout=15)
        A.mouse_click(A.find_one(row, role_in=("label",), name=catalog))
        A.wait_until(lambda: "selected" in A.states(row), 10, f"已选中 {catalog}")
        return row

    return inst, frame, fixture, select_catalog


def read_rows(inst, page, sql, *columns, count=1):
    """Read the completed query's displayed data by column name, excluding row numbers."""
    ops.write_sql(page, sql)
    offset = len(inst.log_text())
    ops.execute_sql(page)
    finished = A.wait_until(
        lambda: re.search(r"(?m)^\[query\].*结果读完，共 (\d+) 行$", inst.log_text()[offset:]),
        20, f"当前 SQL 完成并返回结果: {sql}",
    )
    assert int(finished[1]) == count
    grid = _grid(page)

    def result_rows():
        rows = A.query(grid, role_in=("table row",))
        for row in rows:
            headers = [A.nm(cell).split(" · ", 1)[0] for cell in A.children(row)
                       if A.role(cell) == "filler"]
            if headers == ["#", *columns]:
                break
        else:
            return None
        data = []
        for row in rows:
            cells = [cell for cell in A.children(row) if A.role(cell) == "table cell"]
            if not cells:
                continue
            if len(cells) != len(columns) + 1 or A.nm(cells[0]) != str(len(data) + 1):
                return None
            values = [A.text_value(A.find_one(cell, role_in=("label",))) for cell in cells[1:]]
            data.append(dict(zip(columns, values, strict=True)))
        return data if len(data) == count else None

    return A.wait_until(result_rows, 15, f"当前查询结果的列 {columns} 和 {count} 行数据")


def select_query(frame, catalog):
    page = ops.open_sql_page(frame)
    A.find_one(frame, role_in=("label",), name=f"MySQL · {catalog}", timeout=15)
    return page


def test_saved_queries_stay_with_the_mysql_database(mysql_ui):
    """tabs.query.saved_queries, shell.toolbar.queries, objects_page.queries."""
    from test_49_saved_queries import _button, _name, _queries

    inst, frame, fixture, select_catalog = mysql_ui
    databases = (fixture["profile"]["database"], fixture["peer_database"])
    names = ("D02 primary saved query", "D02 peer saved query")
    for index, (database, name) in enumerate(zip(databases, names, strict=True)):
        select_catalog(database)
        page = select_query(frame, database)
        [result] = read_rows(inst, page, "SELECT DATABASE() AS database_name", "database_name")
        assert result["database_name"] == database
        _button(page, "保存查询")
        _name(inst, name)
        A.find_one(page, role_in=("label",), name="查询已保存", timeout=15)
        ops.close_current_query_tab(frame)
        select_catalog(database)
        queries = _queries(frame)
        A.find_one(queries, role_in=("label",), name=name, timeout=15)
        assert not A.query(queries, role_in=("label",), name=names[1 - index])

    select_catalog(databases[0])
    queries = _queries(frame)
    label = A.find_one(queries, role_in=("label",), name=names[0], timeout=15)
    assert not A.query(queries, role_in=("label",), name=names[1])
    before = len(ops.query_tab_names(frame))
    A.mouse_click(label, count=2, horizontal_fraction=0.2)
    A.wait_until(lambda: len(ops.query_tab_names(frame)) > before, 15, "saved MySQL query opens")
    page = ops.active_query_page(frame, ops.query_tab_names(frame)[-1])
    assert A.text_value(ops.editor(page)) == "SELECT DATABASE() AS database_name"
    ops.execute_sql(page)
    A.wait_until(lambda: any(databases[0] in row for row in ops.data_rows(page)),
                 20, "saved query runs on its database")


def test_mysql_catalog_and_transaction_choices(mysql_ui):
    """object_tree.tree.row.catalog, object_tree.search.remote, object_tree.search.results,
    objects_page.table, data_page.txn_chooser, tabs.query.state.
    """
    inst, frame, fixture, select_catalog = mysql_ui
    primary = fixture["profile"]["database"]
    peer = fixture["peer_database"]

    with ops.step("mysql_uses_its_own_isolation_choices"):
        select_catalog(primary)
        objects = A.find_one(frame, role_in=("grouping",), name="Objects", timeout=15)
        table = A.find_one(objects, role_in=("label",), name="d06_same", timeout=15)
        A.mouse_click(table, count=2)
        A.find_one(frame, role_in=("table cell",), name="primary-fixture", timeout=20)
        A.click(button(frame, "开始事务"))
        cancel = button(frame, "取消（不开始事务）")
        names = [A.nm(choice).upper()
                 for choice in A.query(frame, role_in=("check box", "radio button"))
                 if "sensitive" in A.states(choice)]
        for level in ("READ UNCOMMITTED", "READ COMMITTED", "REPEATABLE READ", "SERIALIZABLE"):
            assert any(level in name for name in names), names
        A.click(cancel)

    with ops.step("mysql_reads_the_exact_native_catalog_and_version"):
        for catalog, payload in ((primary, "primary-fixture"), (peer, "peer-fixture")):
            select_catalog(catalog)
            page = select_query(frame, catalog)
            assert read_rows(inst, page, """
                SELECT DATABASE() AS catalog_name, VERSION() AS server_version, payload FROM d06_same
            """.strip(), "catalog_name", "server_version", "payload") == [
                {"catalog_name": catalog, "server_version": fixture["version"], "payload": payload},
            ]
            [tls] = read_rows(inst, page, "SHOW SESSION STATUS LIKE 'Ssl_cipher'",
                              "Variable_name", "Value")
            assert tls["Variable_name"] == "Ssl_cipher"
            assert tls["Value"].strip() not in {"", '""', "''"}

    with ops.step("remote_search_keeps_both_catalogs_for_the_same_name"):
        navigation = A.find_one(frame, role_in=("grouping",), name="导航")
        A.set_text(A.find_one(navigation, role_in=("entry", "text"), name="搜索资源…"), "d06_same")
        A.click(A.find_one(navigation, role_in=("toggle button",), name="更多"))
        menu = A.find_one(frame, role_in=("menu",), name="更多", timeout=10)
        remote = A.find_one(menu, role_in=("menu item",), name="搜索已连接的数据库")
        A.wait_enabled(remote, 10)
        A.click(remote)
        results = A.find_one(navigation, role_in=("list",), name="远程搜索结果", timeout=15)
        for catalog in (primary, peer):
            A.find_one(results, role_in=("label",), name=catalog, timeout=15)
        A.wait_until(lambda: len(A.query(results, role_in=("label",), name="d06_same")) == 2,
                     15, "两个库各有一个原生的同名远程结果")


def _select_group(frame, select_catalog, catalog, group):
    row = select_catalog(catalog)
    navigation = A.find_one(frame, role_in=("grouping",), name="导航")
    if not ops.find_row(navigation, exact_name=group):
        ops.expand_tree_row(row)
    group_row = ops.find_row(navigation, exact_name=group, timeout=15)
    A.mouse_click(A.find_one(group_row, role_in=("label",), name=group))
    A.wait_until(lambda: "selected" in A.states(group_row), 10, f"{catalog} 的 {group} 已选中")


def _object_cell(frame, name):
    grid = A.wait_until(lambda: _objects_grid(frame), 15, "Objects 列表")
    return A.find_one(grid, role_in=("label",), name=name, timeout=15)


def _planned_save(inst, page, label, catalog, name, verb):
    save = button(page, label)
    A.wait_enabled(save, 10)
    A.click(save)
    plan = _preview(inst)
    statement = A.text_value(_sql(plan))
    assert verb in statement.upper()
    assert f"`{catalog}`.`{name}`" in statement
    assert "editable" not in A.states(_sql(plan))
    return plan


def _apply_once(inst, page, plan):
    before = inst.log_text().count("[db-rpc] ApplyPlan")
    A.click(button(plan, "确认执行"))
    A.find_one(page, role_in=("label",), name_contains="保存成功", timeout=20)
    assert inst.log_text().count("[db-rpc] ApplyPlan") == before + 1


def native_fixture(fixture, sql):
    client = fixture.get("fixture_admin")
    if not client:
        pytest.skip("独立原生回读需要测试专用 MySQL 客户端")
    return subprocess.check_output(
        [client, str(fixture["profile"]["port"])], input=sql, text=True, timeout=12,
    ).strip()


def test_mysql_catalog_structure_and_native_ddl(mysql_ui):
    """object_tree.tree.row.catalog, inspector.object.ddl, table_design.workspace, table_design.save, table_design.indexes."""
    inst, frame, fixture, select_catalog = mysql_ui
    primary, peer = fixture["profile"]["database"], fixture["peer_database"]
    with ops.step("inspect_same_name_in_both_real_catalogs"):
        definitions = {}
        for catalog in (primary, peer):
            select_catalog(catalog)
            query = select_query(frame, catalog)
            [result] = read_rows(inst, query, "SHOW CREATE TABLE d06_structure",
                                 "Table", "Create Table")
            assert result["Table"] == "d06_structure"
            definitions[catalog] = result["Create Table"]
            ops.close_current_query_tab(frame, discard_sql=True)
        for catalog, field in ((primary, "primary_marker"), (peer, "peer_marker")):
            assert f"`{field}`" in definitions[catalog]
            select_catalog(catalog)
            A.mouse_click(_object_cell(frame, "d06_structure"))
            inspector_view_ddl(frame, definitions[catalog])
            page = design_from_objects(frame, "d06_structure")
            A.wait_until(lambda: field in field_names(page), 15, f"结构快照属于 {catalog}")
            assert ("peer_marker" if catalog == primary else "primary_marker") not in field_names(page)
            if catalog == primary:
                assert "sensitive" not in A.states(button(page, "添加字段"))
            A.window_action(frame, "win.close-tab")

    with ops.step("cancel_then_add_a_column_only_to_the_selected_peer_catalog"):
        select_catalog(peer)
        page = design_from_objects(frame, "d06_structure")
        add = button(page, "添加字段")
        A.wait_enabled(add, 15)
        A.click(add)
        A.wait_until(lambda: len(field_names(page)) == 3, 10, "新增字段保留当前库原字段")
        plan = _planned_save(inst, page, "保存结构", peer, "d06_structure", "ALTER TABLE")
        A.click(button(plan, "取消"))
        A.wait_gone(lambda: A.find_dialog(inst.app, "结构变更计划"), 10, "取消关闭计划")
        assert "[db-rpc] ApplyPlan" not in inst.log_text()
        assert len(field_names(page)) == 3
        plan = _planned_save(inst, page, "保存结构", peer, "d06_structure", "ALTER TABLE")
        _apply_once(inst, page, plan)
        fields = field_names(page)

    with ops.step("add_native_index_without_unlocking_the_existing_field"):
        name = f"d02_ix_{uuid.uuid4().hex[:10]}"
        indexes = show_section(page, "索引")
        A.click(button(indexes, "添加索引"))
        editor = A.find_one(page, role_in=("grouping",), name="索引属性", timeout=10)
        A.set_text(A.find_one(editor, role_in=("entry", "text"), name="索引名称"), name)
        choose_index_value(editor, "索引字段", "peer_marker")
        A.click(button(editor, "添加索引字段"))
        assert not A.query(editor, role_in=("combo box",), name="索引排序方向")
        apply = button(editor, "应用到草稿")
        A.wait_enabled(apply, 10)
        A.click(apply)
        A.wait_gone(lambda: any("showing" in A.states(editor) for editor in
                                A.query(page, role_in=("grouping",), name="索引属性")),
                    10, "索引草稿已接收")
        plan = _planned_save(inst, page, "保存结构", peer, "d06_structure", "CREATE INDEX")
        _apply_once(inst, page, plan)
        choose_index(indexes, name)
        assert "sensitive" not in A.states(button(indexes, "移除索引"))

    with ops.step("read_back_the_peer_changes_without_touching_the_primary_catalog"):
        select_catalog(peer)
        query = select_query(frame, peer)
        columns = read_rows(inst, query, f"""SELECT COLUMN_NAME FROM information_schema.COLUMNS
            WHERE TABLE_SCHEMA = '{peer}' AND TABLE_NAME = 'd06_structure'
            ORDER BY ORDINAL_POSITION""", "COLUMN_NAME", count=len(fields))
        assert columns == [{"COLUMN_NAME": field} for field in fields]
        assert read_rows(inst, query, f"""SELECT COLUMN_NAME FROM information_schema.STATISTICS
            WHERE TABLE_SCHEMA = '{peer}' AND TABLE_NAME = 'd06_structure' AND INDEX_NAME = '{name}'""",
                         "COLUMN_NAME") == [{"COLUMN_NAME": "peer_marker"}]
        assert read_rows(inst, query, f"SHOW CREATE TABLE `{primary}`.d06_structure",
                         "Table", "Create Table") == [
            {"Table": "d06_structure", "Create Table": definitions[primary]},
        ]
        assert read_rows(inst, query, "SELECT id, peer_marker FROM d06_structure",
                         "id", "peer_marker") == [{"id": "1", "peer_marker": "peer"}]


def test_mysql_native_change_rejects_stale_structure_plan(mysql_ui):
    """table_design.plan, table_design.save, table_design.settlement."""
    inst, frame, fixture, select_catalog = mysql_ui
    peer = fixture["peer_database"]
    table = f"d02_stale_{uuid.uuid4().hex[:10]}"
    qualified = f"`{peer}`.`{table}`"
    native_fixture(fixture, f"CREATE TABLE {qualified} (id INT NOT NULL PRIMARY KEY) ENGINE=InnoDB;")
    select_catalog(peer)
    page = design_from_objects(frame, table)
    add = button(page, "添加字段")
    A.wait_enabled(add, 15)
    A.click(add)
    draft = A.wait_until(lambda: fields if len(fields := field_names(page)) == 2 else None,
                         10, "等候独立的结构草稿")
    plan = _planned_save(inst, page, "保存结构", peer, table, "ALTER TABLE")
    native_fixture(fixture, f"ALTER TABLE {qualified} ADD COLUMN external_value INT;")
    A.click(button(plan, "确认执行"))
    failure = A.wait_dialog(inst.app, "保存失败", timeout=25)
    A.click(button(failure, "关闭"))
    result = native_fixture(fixture, f"""SELECT COLUMN_NAME FROM information_schema.COLUMNS
        WHERE TABLE_SCHEMA = '{peer}' AND TABLE_NAME = '{table}' ORDER BY ORDINAL_POSITION;""")
    assert result.splitlines() == ["id", "external_value"]
    assert field_names(page) == draft
    assert inst.log_text().count("[db-rpc] ApplyPlan") == 1


@pytest.mark.parametrize("release", ["confirmed", "lost-reply", "unsent"])
def test_mysql_failed_catalog_binding_releases_session_without_fallback(mysql_ui, release, request):
    """object_tree.tree.row.catalog, table_design.workspace, table_design.save."""
    inst, frame, fixture, select_catalog = mysql_ui
    primary = fixture["profile"]["database"]
    denied = "d02_ui_revoked"
    table = "d06_structure"
    if not fixture.get("fixture_admin"):
        pytest.skip("失败切库用例需要测试专用 MySQL 客户端")
    select_catalog(denied)
    _object_cell(frame, table)
    original = native_fixture(fixture, f"SHOW CREATE TABLE `{primary}`.`{table}`;")
    native_fixture(fixture, "REVOKE SELECT ON d02_ui_revoked.* FROM 'd06_ui_fixture'@'%';")
    request.addfinalizer(lambda: native_fixture(
        fixture, "GRANT SELECT ON d02_ui_revoked.* TO 'd06_ui_fixture'@'%';",
    ))
    sessions = "SELECT ID FROM information_schema.PROCESSLIST WHERE USER = 'd06_ui_fixture' ORDER BY ID;"
    before = set(native_fixture(fixture, sessions).splitlines())
    offset = len(inst.log_text())
    page = design_from_objects(frame, table)
    uncertain = release != "confirmed"
    A.find_one(page, role_in=("label",),
               name_contains="会话释放尚未确认" if uncertain else "所选资源已不可用", timeout=25)
    assert not any("sensitive" in A.states(save) and "showing" in A.states(save)
                   for save in A.query(page, role_in=("button",), name="保存结构"))
    if release == "lost-reply":
        assert "[qa.reply] suppressed successful RejectedTabDisconnect" in inst.log_text()[offset:]
    if release == "unsent":
        assert "[qa.reply] rejected tab Disconnect was not dispatched" in inst.log_text()[offset:]
        unreleased = set(native_fixture(fixture, sessions).splitlines()) - before
        assert len(unreleased) == 1, "failed switch must leave exactly one known physical session until recovery"
    if uncertain:
        A.window_action(frame, "win.close-tab")
        A.wait_until(lambda: "已确认释放未能绑定的会话" in inst.log_text()[offset:],
                     15, "关闭标签后按原连接重试释放")
    A.wait_until(lambda: set(native_fixture(fixture, sessions).splitlines()) <= before,
                 15, "失败会话已经释放")
    changes = inst.log_text()[offset:]
    assert ("[transport.unconfirmed]" if uncertain else "[tab.context_unavailable]") in changes
    assert "[db-rpc] ApplyPlan" not in changes
    assert "[db-rpc] PreviewPlan" not in changes
    assert native_fixture(fixture, f"SHOW CREATE TABLE `{primary}`.`{table}`;") == original


def test_mysql_established_tab_close_recovers_original_session(mysql_ui):
    """tabs.strip.tab.query releases the physical session after the first close fails."""
    inst, frame, fixture, select_catalog = mysql_ui
    if not fixture.get("fixture_admin"):
        pytest.skip("连接释放用例需要测试专用 MySQL 客户端")
    primary = fixture["profile"]["database"]
    select_catalog(primary)
    page = select_query(frame, primary)
    [result] = read_rows(inst, page, "SELECT CONNECTION_ID() AS connection_id", "connection_id")
    connection = int(result["connection_id"])
    statement = f"SELECT COUNT(*) FROM information_schema.PROCESSLIST WHERE ID = {connection};"
    assert native_fixture(fixture, statement).strip() == "1"
    offset = len(inst.log_text())
    ops.close_current_query_tab(frame, discard_sql=True)
    A.wait_until(lambda: native_fixture(fixture, statement).strip() == "0", 15,
                 "the original established session has closed")
    A.wait_until(
        lambda: (
            "[qa.reply] established tab Disconnect was not dispatched" in inst.log_text()[offset:]
            and "已按原连接确认关闭现有会话" in inst.log_text()[offset:]
        ),
        15,
        "the worker confirms disconnect on the original connection",
    )


def test_mysql_view_preview_hidden_when_initial_catalog_binding_fails(mysql_ui):
    """view_design.workspace, view_design.toolbar."""
    inst, frame, fixture, select_catalog = mysql_ui
    denied = "d02_ui_view_revoked"
    view = "d02_initial_failure"
    if not fixture.get("fixture_admin"):
        pytest.skip("首次读取失败用例需要测试专用 MySQL 客户端")
    before = native_fixture(fixture, f"SHOW FULL TABLES FROM `{denied}` LIKE '{view}';")
    assert before.startswith(view), "须先加载合成视图夹具"
    row = select_catalog(denied)
    navigation = A.find_one(frame, role_in=("grouping",), name="导航")
    if not ops.find_row(navigation, exact_name="Views"):
        ops.expand_tree_row(row)
    views = ops.find_row(navigation, exact_name="Views", timeout=15)
    A.mouse_click(A.find_one(views, role_in=("label",), name="Views"))
    _object_cell(frame, view)
    native_fixture(fixture, "REVOKE SELECT ON d02_ui_view_revoked.* FROM 'd06_ui_fixture'@'%';")
    page = design_view(frame, view)
    A.find_one(page, role_in=("label",), name_contains="所选资源已不可用", timeout=25)
    for name in ("预览数据", "停止"):
        assert not any("showing" in A.states(button)
                       for button in A.query(page, role_in=("button",), name=name))
    assert "[db-rpc] ApplyPlan" not in inst.log_text()


def test_mysql_peer_create_table_and_manage_view(mysql_ui):
    """objects_page.toolbar.new_table, view_design.workspace, table_design.plan, table_design.save."""
    inst, frame, fixture, select_catalog = mysql_ui
    primary, peer = fixture["profile"]["database"], fixture["peer_database"]
    suffix = uuid.uuid4().hex[:10]
    name, view = f"d02_table_{suffix}", f"d02_view_{suffix}"
    with ops.step("create_a_fully_qualified_table_in_the_peer_catalog"):
        select_catalog(peer)
        A.click(button(_objects_page(frame), "新建表"))
        page = designer(frame)
        entry = table_name(page)
        A.mouse_click(entry)
        A.set_text(entry, name)
        A.press_keys("Return")
        add = button(page, "添加字段")
        A.wait_enabled(add, 15)
        A.click(add)
        A.wait_until(lambda: field_names(page), 10, "本地草稿包含新字段")
        plan = _planned_save(inst, page, "保存结构", peer, name, "CREATE TABLE")
        _apply_once(inst, page, plan)
        A.find_one(frame, role_in=("page tab",), name=f"{name} · 设计", timeout=15)
        A.window_action(frame, "win.close-tab")

    with ops.step("create_and_alter_view_using_the_same_confirmed_peer_target"):
        _select_group(frame, select_catalog, peer, "Views")
        A.click(button(_objects_page(frame), "新建视图"))
        page = view_workspace(frame)
        editor = view_query(page)
        A.wait_until(lambda: "editable" in A.states(editor), 15, "视图草稿可编辑")
        A.set_text(A.find_one(page, role_in=("text", "entry"), name="视图名称"), view)
        A.set_text(editor, f"SELECT id FROM `{peer}`.d06_same WHERE id = 1")
        plan = _planned_save(inst, page, "保存", peer, view, "CREATE")
        assert "SQL SECURITY INVOKER" in A.text_value(_sql(plan))
        _apply_once(inst, page, plan)
        A.find_one(frame, role_in=("page tab",), name=f"{view} · 设计", timeout=15)
        A.window_action(frame, "win.close-tab")
        _select_group(frame, select_catalog, peer, "Views")
        page = design_view(frame, view)
        editor = view_query(page)
        A.wait_until(lambda: "editable" in A.states(editor), 15, "服务端允许修改视图")
        for action in ("预览数据", "停止"):
            assert not any("showing" in A.states(control) for control in
                           A.query(page, role_in=("button",), name=action))
        A.set_text(editor, f"SELECT id FROM `{peer}`.d06_same WHERE id = 2")
        plan = _planned_save(inst, page, "保存", peer, view, "ALTER")
        _apply_once(inst, page, plan)

    with ops.step("read_back_view_and_table_in_fresh_query_session"):
        select_catalog(peer)
        query = select_query(frame, peer)
        [result] = read_rows(inst, query, f"SHOW CREATE VIEW `{view}`",
                             "View", "Create View", "character_set_client", "collation_connection")
        assert result["View"] == view
        assert "SQL SECURITY INVOKER" in result["Create View"]
        assert read_rows(inst, query, f"SELECT COUNT(*) AS row_count FROM `{view}`",
                         "row_count") == [{"row_count": "0"}]
        assert read_rows(inst, query, f"SELECT COUNT(*) AS row_count FROM `{name}`",
                         "row_count") == [{"row_count": "0"}]
        assert read_rows(inst, query, f"""SELECT COUNT(*) AS row_count FROM information_schema.TABLES
            WHERE TABLE_SCHEMA = '{primary}' AND TABLE_NAME IN ('{name}', '{view}')""",
                         "row_count") == [{"row_count": "0"}]


def test_mysql_system_catalog_and_unsupported_structure_commands(mysql_ui):
    """object_tree.ctx_menu.commands, object_tree.ctx_menu.commands.ddl, objects_page.toolbar.new_table."""
    _, frame, fixture, select_catalog = mysql_ui
    with ops.step("system_catalog_is_real_and_has_no_managed_structure_entry"):
        select_catalog("information_schema")
        assert not any("showing" in A.states(action) for action in
                       A.query(_objects_page(frame), role_in=("button",), name="新建表"))
        _select_group(frame, select_catalog, "information_schema", "Views")
        _object_cell(frame, "COLUMNS")
        assert not any("showing" in A.states(action) for action in
                       A.query(_objects_page(frame), role_in=("button",), name="新建视图"))

    with ops.step("unsupported_renames_and_drops_are_not_offered"):
        select_catalog(fixture["peer_database"])
        menu = object_menu(frame, lambda: _object_cell(frame, "d06_structure"), "ctx.design-table")
        assert "ctx.rename-table" not in A.action_names(menu)
        assert "ctx.drop-tables" not in A.action_names(menu)


def test_mysql_browser_does_not_reuse_a_key_rewritten_by_a_trigger(mysql_ui):
    """data_page.editor, data_page.row_menu.delete, status_bar.row1.ops.delete."""
    inst, frame, fixture, select_catalog = mysql_ui
    peer = fixture["peer_database"]
    name = f"d02_rekey_{uuid.uuid4().hex[:10]}"
    qualified = f"`{peer}`.`{name}`"
    native_fixture(fixture, f"CREATE TABLE {qualified} (id int PRIMARY KEY, marker varchar(24), qty int) ENGINE=InnoDB; "
                            f"INSERT INTO {qualified} VALUES (10, 'mysql-first', 1), (20, 'mysql-neighbor', 2); "
                            f"CREATE TRIGGER `{peer}`.`{name}_key` BEFORE UPDATE ON {qualified} "
                            "FOR EACH ROW SET NEW.id = NEW.qty * 10;")
    _select_group(frame, select_catalog, peer, "Tables")
    A.mouse_click(_object_cell(frame, name), count=2)

    def cells(marker):
        return A.query(row_cell(frame, marker).get_parent(), role_in=("table cell",))

    for marker, quantity in (("mysql-first", "3"), ("mysql-neighbor", "1")):
        A.mouse_click(cells(marker)[3])
        A.press_keys("F2")
        A.set_text(entry(frame), quantity)
        A.press_keys("Return")
    A.click(button(frame, "应用更改"))
    A.find_one(frame, role_in=("label",), name_contains="已提交 2 行", timeout=15)
    A.mouse_click(cells("mysql-first")[0])
    label = "删除选中行：标记为待删除（提交前可撤销）"
    delete = button(frame, label)
    assert "sensitive" not in A.states(delete)
    assert A.description(delete) == "请刷新当前页后再编辑或删除该行"
    sql = f"SELECT id, marker FROM {qualified} ORDER BY id;"
    assert native_fixture(fixture, sql) == "10\tmysql-neighbor\n30\tmysql-first"

    offset = len(inst.log_text())
    A.click(button(frame, "刷新当前页"))
    A.wait_until(lambda: "id=30 marker=mysql-first" in inst.log_text()[offset:],
                 15, "refresh reads the new key")
    A.mouse_click(cells("mysql-first")[0])
    delete = button(frame, label)
    A.wait_enabled(delete, 10)
    A.click(delete)
    apply = button(frame, "应用更改")
    A.wait_enabled(apply, 10)
    A.click(apply)
    confirmation = A.wait_dialog(inst.app, "确认提交变更？")
    A.click(button(confirmation, "确认提交"))
    A.find_one(frame, role_in=("label",), name_contains="已提交 1 行", timeout=15)
    assert native_fixture(fixture, sql) == "10\tmysql-neighbor"


def test_mysql_query_edits_need_the_full_key_and_keep_the_exact_target(mysql_ui):
    """data_page.query_edit, tabs.query.results.grid, status_bar.row1.ops.apply."""
    inst, frame, fixture, select_catalog = mysql_ui
    primary, peer = fixture["profile"]["database"], fixture["peer_database"]
    select_catalog(peer)
    page = select_query(frame, peer)
    with ops.step("projection_without_entire_primary_key_is_read_only"):
        offset = len(inst.log_text())
        assert read_rows(inst, page, "SELECT id,payload FROM d06_edit WHERE tenant=1",
                         "id", "payload") == [{"id": "1", "payload": "peer-edit"}]
        assert "[query] 结果可编辑" not in inst.log_text()[offset:]
        apply = A.find_one(frame, role_in=("button",), name_contains="应用：提交所有脏行的变更", timeout=10)
        assert "sensitive" not in A.states(apply)
        A.mouse_click(row_cell(_grid(page), "peer-edit"))
        A.press_keys("F2")
        A.find_one(page, role_in=("label",), name_contains="结果仅供查看", timeout=8)

    with ops.step("only_the_verified_peer_row_is_updated"):
        offset = len(inst.log_text())
        assert read_rows(inst, page, "SELECT id,tenant,payload FROM d06_edit WHERE tenant=1",
                         "id", "tenant", "payload") == [
            {"id": "1", "tenant": "1", "payload": "peer-edit"},
        ]
        ops.wait_query_editable(inst, offset)
        value = f"peer-{uuid.uuid4().hex[:10]}"
        A.mouse_click(row_cell(_grid(page), "peer-edit"), count=2)
        field = entry(frame)
        assert A.text_value(field) == "peer-edit"
        A.set_text(field, value)
        A.press_keys("Return")
        row_cell(_grid(page), value)
        apply = A.find_one(frame, role_in=("button",), name_contains="应用：提交所有脏行的变更", timeout=10)
        A.wait_enabled(apply, 10)
        A.click(apply)
        A.find_one(page, role_in=("label",), name="已应用 1 行，剩余 0 项草稿。", timeout=15)
        select_catalog(peer)
        observer = select_query(frame, peer)
        sql = ("SELECT payload FROM d06_edit WHERE id=1 AND tenant=1",
               "SELECT payload FROM d06_edit WHERE id=1 AND tenant=2",
               f"SELECT payload FROM `{primary}`.d06_edit WHERE id=1 AND tenant=1")
        assert [read_rows(inst, observer, statement, "payload") for statement in sql] == [
            [{"payload": value}], [{"payload": "peer-other"}], [{"payload": "primary-edit"}],
        ]
