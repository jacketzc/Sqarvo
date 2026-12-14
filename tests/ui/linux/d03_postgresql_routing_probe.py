"""Real PostgreSQL behavior through the repository's isolated Linux UI runner."""
import json
from pathlib import Path
import re
import signal
from shutil import which
from uuid import uuid4

import pytest

import adapter as A
import ops
from ops import expect, step
from test_10_layout import _backend_pidfd
from test_14_inspector_no_cache import _inspector, _pane_button
from test_19_workspace_tabs import tab
from test_22_data_page_grid import row_cell
from test_24_data_page_editing import entry
from test_29_sql_editor import _caret, _focus, _has_text
from test_40_table_design import object_menu
from test_49_sql_files import RUN, button, choose_sql_file, current_query, start_from_catalog, wait_messages
from test_21_data_page_top_toolbar import wait_export_confirmation
from test_49_saved_queries import _button as saved_query_button, _name, _queries


@pytest.fixture
def postgresql_ui(ui_instance, request, monkeypatch):
    path = request.config.getoption("--d03-pg-fixture")
    if not path:
        pytest.skip("pass --d03-pg-fixture for a preloaded disposable PostgreSQL server")
    with open(path, encoding="utf-8") as config:
        fixture = json.load(config)
    profile = dict(fixture["profile"])
    profile.setdefault("name", "D03 PostgreSQL")
    assert profile["driver"] == "postgresql" and profile["host"] == "127.0.0.1"
    assert profile["database"] != fixture["peer_database"]
    monkeypatch.setenv("SQARVO_D03_PG_PASSWORD", fixture["password"])
    if ca_file := fixture.get("ca_file"):
        ca_path = Path(ca_file)
        assert ca_path.is_absolute() and ca_path.is_file()
        monkeypatch.setenv("SSL_CERT_FILE", str(ca_path))
    if request.node.name in (
        "test_lost_peer_connect_reply_is_released_before_retry",
        "test_companion_exit_reclaims_unconfirmed_peer_connect",
    ):
        monkeypatch.setenv("SQARVO_QA_DROP_SUCCESS_REPLY", "DatabaseBrowseConnect")
    elif fixture.get("verify_release_retry"):
        monkeypatch.setenv("SQARVO_QA_DROP_SUCCESS_REPLY", "DatabaseBrowseDisconnect")

    inst = ui_instance("d03_postgresql")
    profile_path = inst.home / "postgresql.json"
    profile_path.write_text(json.dumps(profile), encoding="utf-8")
    inst.start(extra_args=("--qa-profile", str(profile_path),
                           "--qa-password-env", "SQARVO_D03_PG_PASSWORD",
                           "--qa-sql-editor-probe",
                           "--lang", "zh", "--window-size", "1440x800"))
    frame = inst.frame()
    navigation = A.find_one(frame, role_in=("grouping",), name="导航", timeout=30)
    return inst, frame, navigation, fixture


def tree_row(navigation, name):
    return ops.find_row(navigation, exact_name=name, showing=True, timeout=15)


def select(navigation, name):
    A.mouse_click(A.find_one(tree_row(navigation, name), role_in=("label",), name=name))


def query(page, sql, *values):
    ops.write_sql(page, sql)
    ops.execute_sql(page)
    A.wait_until(lambda: any(set(values) <= set(result) for result in ops.data_rows(page)),
                 20, f"native PostgreSQL values {values}")


def test_postgresql_from_completion_uses_current_database_schemas(postgresql_ui):
    """tabs.query.editor. Complete FROM and resolve a qualified relation through GTK."""
    inst, frame, navigation, fixture = postgresql_ui
    database = fixture["profile"]["database"]
    select(navigation, database)
    page = ops.open_sql_page(frame)
    query(page, "SELECT current_database()", database)

    editor = ops.write_sql(page, "SELECT ")
    _focus(editor)
    _caret(editor, len("SELECT "))
    A.press_keys("Shift_L", "8")
    _has_text(editor, "SELECT *")
    A.find_one(editor, name="FROM", timeout=8)
    A.press_keys("Tab")
    _has_text(editor, "SELECT * FROM")

    sql = "SELECT * FRO"
    ops.write_sql(page, sql)
    _caret(editor, len(sql))
    A.press_keys("Shift_L", "m")
    _has_text(editor, "SELECT * FROM")
    schema = A.find_one(editor, name="d03_primary_schema", timeout=8)
    A.find_one(editor, name="d03_alternate_schema", timeout=8)
    assert not A.query(editor, name=fixture["peer_database"])
    A.mouse_click(schema)
    _has_text(editor, "SELECT * FROM d03_primary_schema")

    sql = "SELECT * FROM D03_PRIMARY_SCHEMA"
    ops.write_sql(page, sql)
    _caret(editor, len(sql))
    A.press_keys("period")
    A.mouse_click(A.find_one(editor, name="d03_same", timeout=8))
    _has_text(editor, "SELECT * FROM D03_PRIMARY_SCHEMA.d03_same")
    ops.execute_sql(page)
    A.wait_until(lambda: any("primary-schema" in row for row in ops.data_rows(page)),
                 20, "the completed relation belongs to the chosen Schema")

    sql = "SELECT * FROM"
    ops.write_sql(page, sql)
    _focus(editor)
    _caret(editor, len(sql))
    A.press_keys("space")
    A.find_one(editor, name="d03_primary_schema", timeout=8)
    assert not A.query(editor, name=fixture["peer_database"])

    query(page, "BEGIN; SELECT 'completion-transaction'", "completion-transaction")
    editor = ops.write_sql(page, "SELECT * FROM ")
    _focus(editor)
    _caret(editor, len("SELECT * FROM "))
    offset = len(inst.log_text())
    A.press_keys("Control_L", "space")
    A.wait_until(lambda: "[qa.sql-completion] proposals=0" in inst.log_text()[offset:],
                 8, "PostgreSQL only uses local completion during an open transaction")
    assert "[qa.rpc] dispatch ListNodes" not in inst.log_text()[offset:]
    assert "[qa.rpc] dispatch GetColumns" not in inst.log_text()[offset:]
    assert not A.query(editor, name="d03_primary_schema")
    query(page, "ROLLBACK; SELECT 'completion-transaction-closed'", "completion-transaction-closed")


def test_editing_saved_database_explains_password_requirement(postgresql_ui):
    """dialogs.connection.fields.password, dialogs.connection.status."""
    inst, frame, navigation, fixture = postgresql_ui
    profile = fixture["profile"]
    name = f"{profile['host']}:{profile['port']}"
    menu = object_menu(frame, lambda: A.find_one(
        tree_row(navigation, name), role_in=("label",), name=name,
    ), "ctx.edit-connection")
    A.window_action(menu, "ctx.edit-connection")
    confirmation = A.wait_dialog(inst.app, "编辑连接？")
    A.click(A.find_one(confirmation, role_in=("button",), name="关闭并编辑"))
    dialog = A.wait_dialog(inst.app, "编辑连接")
    password = A.find_one(dialog, role_in=("password text",), name="密码")
    test = A.find_one(dialog, role_in=("button",), name="测试连接")
    expect(A.text_value(password) == "", "saved password stays hidden")
    A.click(test)
    A.find_one(dialog, role_in=("label",), name_contains="连接成功", timeout=15)

    database = A.find_one(dialog, role_in=("text", "entry"), name="数据库（可选）")
    assert A.text_value(database) == profile["database"]
    A.set_text(database, "")
    A.click(test)
    A.find_one(dialog, role_in=("label",), name="数据库已更改，请重新输入密码。", timeout=5)
    expect(A.text_value(password) == "", "changing the database does not reveal the saved password")

    A.set_text(database, profile["database"])
    A.click(test)
    A.find_one(dialog, role_in=("label",), name_contains="连接成功", timeout=15)


def test_saved_queries_stay_with_the_postgresql_database(postgresql_ui):
    """tabs.query.saved_queries, shell.toolbar.queries, objects_page.queries."""
    inst, frame, navigation, fixture = postgresql_ui
    databases = (fixture["profile"]["database"], fixture["peer_database"])
    names = ("D03 primary saved query", "D03 peer saved query")
    for index, (database, name) in enumerate(zip(databases, names, strict=True)):
        select(navigation, database)
        page = ops.open_sql_page(frame)
        query(page, "SELECT current_database()", database)
        saved_query_button(page, "保存查询")
        _name(inst, name)
        A.find_one(page, role_in=("label",), name="查询已保存", timeout=15)
        ops.close_current_query_tab(frame)
        select(navigation, database)
        queries = _queries(frame)
        A.find_one(queries, role_in=("label",), name=name, timeout=15)
        assert not A.query(queries, role_in=("label",), name=names[1 - index])

    select(navigation, databases[0])
    queries = _queries(frame)
    label = A.find_one(queries, role_in=("label",), name=names[0], timeout=15)
    assert not A.query(queries, role_in=("label",), name=names[1])
    before = len(ops.query_tab_names(frame))
    A.mouse_click(label, count=2, horizontal_fraction=0.2)
    A.wait_until(lambda: len(ops.query_tab_names(frame)) > before, 15, "saved PostgreSQL query opens")
    page = ops.active_query_page(frame, ops.query_tab_names(frame)[-1])
    assert A.text_value(ops.editor(page)) == "SELECT current_database()"
    ops.execute_sql(page)
    A.wait_until(lambda: any(databases[0] in row for row in ops.data_rows(page)),
                 20, "saved query runs on its database")


def test_catalog_schema_objects_and_query_sessions(postgresql_ui):
    """object_tree.tree.row.catalog, object_tree.tree.row.group, object_tree.tree.row.object,
    object_tree.search.remote, objects_page.table, tabs.strip.new, tabs.strip.tab.table,
    tabs.query.state.
    """
    inst, frame, navigation, fixture = postgresql_ui
    primary = fixture["profile"]["database"]
    peer = fixture["peer_database"]

    def open_object(schema, object_name, value):
        select(navigation, schema)
        objects = A.find_one(frame, role_in=("grouping",), name="Objects", timeout=15)
        table = A.find_one(objects, role_in=("label",), name=object_name, timeout=15)
        A.mouse_click(table, count=2)
        A.find_one(frame, role_in=("table cell",), name=value, timeout=20)

    with step("discovery_does_not_open_peer_and_same_database_schemas_remain_distinct"):
        tree_row(navigation, peer)
        before = inst.log_text().count("[db-rpc] Connect")
        ops.expand_tree_row(tree_row(navigation, primary))
        tree_row(navigation, "d03_primary_schema")
        tree_row(navigation, "d03_alternate_schema")
        expect(inst.log_text().count("[db-rpc] Connect") == before,
               "the initial Database reuses the verified discovery session")
        expect(not A.query(navigation, role_in=("label",), name="d03_peer_schema"),
               "the peer Database has not been opened")
        open_object("d03_primary_schema", "d03_same", "primary-schema")
        open_object("d03_alternate_schema", "d03_same", "alternate-schema")

    with step("start_transaction_and_temp_state_on_primary"):
        select(navigation, "d03_primary_schema")
        page_a = ops.open_sql_page(frame)
        query(page_a, "SELECT current_database(), 'alpha'", primary, "alpha")
        ops.write_sql(page_a, "BEGIN; CREATE TEMP TABLE d03_local(id int); "
                      "INSERT INTO d03_local VALUES (73) RETURNING id;")
        ops.execute_sql(page_a)
        A.wait_until(lambda: any("73" in row for row in ops.data_rows(page_a)),
                     20, "temporary row inserted in the original transaction")
        ops.write_sql(page_a, "SELECT current_database(), id, pg_sleep(2) FROM pg_temp.d03_local")
        dispatches = inst.log_text().count("[db-rpc] ExecuteQuery")
        ops.execute_sql(page_a)
        A.wait_until(lambda: inst.log_text().count("[db-rpc] ExecuteQuery") > dispatches,
                     10, "primary query dispatched before changing the tree scope")

    with step("peer_catalog_opens_on_demand_and_routes_table_view_and_query"):
        before = inst.log_text().count("[db-rpc] Connect")
        ops.expand_tree_row(tree_row(navigation, peer))
        tree_row(navigation, "d03_peer_schema")
        expect(inst.log_text().count("[db-rpc] Connect") == before + 1,
               "expanding the second Database opens one browsing session")
        open_object("d03_peer_schema", "d03_same", "peer-schema")
        ops.expand_tree_row(tree_row(navigation, "d03_peer_schema"))
        views = tree_row(navigation, "Views")
        A.mouse_click(A.find_one(views, role_in=("label",), name="Views"))
        objects = A.find_one(frame, role_in=("grouping",), name="Objects", timeout=15)
        view = A.find_one(objects, role_in=("label",), name="d03_view", timeout=15)
        A.mouse_click(view, count=2)
        A.find_one(frame, role_in=("table cell",), name="peer-view", timeout=20)
        select(navigation, peer)
        page_b = ops.open_sql_page(frame)
        query(page_b, "SELECT current_database(), "
                      "(to_regclass('pg_temp.d03_local') IS NULL)::text", peer, "true")

    with step("remote_search_keeps_same_named_objects_under_their_catalog_and_schema"):
        entry = A.find_one(navigation, role_in=("text", "entry"), name="搜索资源…")
        A.set_text(entry, "d03_same")
        A.click(A.find_one(navigation, role_in=("toggle button",), name="更多"))
        menu = A.find_one(frame, role_in=("menu",), name="更多", timeout=10)
        A.click(A.find_one(menu, role_in=("menu item",), name="搜索已连接的数据库"))
        results = A.find_one(navigation, role_in=("list",), name="远程搜索结果", timeout=10)
        A.find_one(navigation, role_in=("label",), name_contains="3 个对象", timeout=20)
        for schema in ("d03_primary_schema", "d03_alternate_schema", "d03_peer_schema"):
            A.find_one(results, role_in=("label",), name=schema, timeout=10)
        A.set_text(entry, "")

    with step("in_flight_result_transaction_and_temp_table_stay_with_original_tab"):
        A.mouse_click(A.find_one(frame, role_in=("page tab",), name="查询 1", timeout=10))
        A.wait_until(lambda: any({primary, "73"} <= set(row) for row in ops.data_rows(page_a)),
                     20, "original in-flight query completed in the original tab")
        query(page_a, "ROLLBACK; SELECT current_database(), "
                      "(to_regclass('pg_temp.d03_local') IS NULL)::text", primary, "true")


def test_rejected_database_does_not_fall_back(postgresql_ui):
    """object_tree.tree.row.catalog, object_tree.tree.row.placeholder,
    tabs.strip.new, tabs.query.state.
    """
    inst, frame, navigation, fixture = postgresql_ui
    rejected = fixture.get("rejected_database")
    if not rejected:
        pytest.skip("fixture has no discoverable Database configured to reject Connect")

    with step("a_rejected_database_has_a_retryable_tree_error"):
        ops.expand_tree_row(tree_row(navigation, rejected))
        A.wait_until(lambda: any("重试" in A.nm(item)
                                for item in A.query(navigation, role_in=("label",))),
                     15, "rejected Database schema load can be retried")

    with step("query_from_rejected_database_stays_disconnected"):
        select(navigation, rejected)
        page = ops.open_sql_page(frame)
        A.wait_until(lambda: "重绑失败" in inst.log_text(), 15,
                     "PostgreSQL rejected the query connection")
        A.find_one(page, role_in=("label",), name="请先选择并绑定连接，再执行 SQL", timeout=10)
        button = A.find_one(page, role_in=("button",), name="执行全文")
        expect("sensitive" not in A.states(button), "failed query tab cannot execute")
        expect("[db-rpc] ExecuteQuery" not in inst.log_text(), "no SQL ran in the initial Database")


def test_peer_structure_is_viewable_without_managed_ddl(postgresql_ui):
    """object_tree.ctx_menu.commands, table_design.workspace, view_design.workspace, inspector.object.ddl."""
    _, frame, navigation, fixture = postgresql_ui
    ops.expand_tree_row(tree_row(navigation, fixture["peer_database"]))
    ops.expand_tree_row(tree_row(navigation, "d03_peer_schema"))
    objects = A.find_one(frame, role_in=("grouping",), name="Objects", timeout=15)
    for group, name, design, create, native_definition in (
        ("Tables", "d03_same", "设计表", "新建表", "peer_only"),
        ("Views", "d03_view", "设计视图", "新建视图", "d03_view"),
        ("Views", "d03_materialized", "设计视图", "新建视图", "physical_peer"),
    ):
        select(navigation, group)
        def label():
            return A.find_one(objects, role_in=("label",), name=name, timeout=15)

        menu = object_menu(frame, label, "ctx.view-object-ddl")
        assert not A.query(menu, role_in=("menu item",), name=design)
        assert not A.query(objects, role_in=("button",), name=create)
        A.press_keys("Escape")
        A.mouse_click(label())
        A.click(_pane_button(frame, "DDL"))
        ddl = A.find_one(_inspector(frame), role_in=("text",), name="DDL 正文", timeout=15)

        def definition_loaded():
            text = A.text_value(ddl)
            return native_definition in text and "d03_peer_schema" in text

        A.wait_until(
            definition_loaded, 20, f"the displayed definition comes from the peer schema of {name}",
        )


@pytest.mark.parametrize("large_row", [False, True], ids=["complete", "incomplete"])
def test_browse_update_uses_the_new_generated_key(postgresql_ui, large_row):
    """data_page.editor, data_page.row_menu.delete, status_bar.row1.ops.delete."""
    inst, frame, navigation, fixture = postgresql_ui
    peer = fixture["peer_database"]
    ops.expand_tree_row(tree_row(navigation, peer))
    ops.expand_tree_row(tree_row(navigation, "d03_peer_schema"))
    select(navigation, "d03_peer_schema")
    reader = ops.open_sql_page(frame)
    reader_title = ops.query_tab_names(frame)[-1]
    table = f"d03_rekey_{uuid4().hex[:10]}"
    qualified = f"d03_peer_schema.{table}"
    size = 69632 if large_row else 8
    query(reader, f"CREATE TABLE {qualified} ("
                  "id int GENERATED ALWAYS AS (quantity * 10) STORED PRIMARY KEY, "
                  "marker varchar(40) NOT NULL, quantity int NOT NULL, "
                  f"payload text GENERATED ALWAYS AS (repeat('x', CASE WHEN quantity = 3 THEN {size} ELSE 8 END)) STORED); "
                  f"INSERT INTO {qualified} (marker, quantity) VALUES ('pg-first', 1), ('pg-neighbor', 2); "
                  "SELECT 'ready'", "ready")
    select(navigation, "Tables")
    objects = A.find_one(frame, role_in=("grouping",), name="Objects", timeout=15)
    A.mouse_click(A.find_one(objects, role_in=("label",), name=table, timeout=15), count=2)
    tab(frame, table)

    def cells(marker):
        return A.query(row_cell(frame, marker).get_parent(), role_in=("table cell",))

    for marker, quantity in (("pg-first", "3"), ("pg-neighbor", "1")):
        A.mouse_click(cells(marker)[3])
        A.press_keys("F2")
        A.set_text(entry(frame), quantity)
        A.press_keys("Return")
    saved_query_button(frame, "应用更改")
    A.find_one(frame, role_in=("label",), name_contains="已提交 2 行", timeout=15)
    A.mouse_click(cells("pg-first")[0])
    delete = A.find_one(frame, role_in=("button",), name="删除选中行：标记为待删除（提交前可撤销）")
    if large_row:
        reason = "请刷新当前页后再编辑或删除该行"
        assert "sensitive" not in A.states(delete)
        assert A.description(delete) == reason
        A.mouse_click(cells("pg-first")[0], button=3)
        menu = A.find_one(frame, role_in=("menu",), name="数据行菜单")
        assert "sensitive" not in A.states(A.find_one(menu, role_in=("menu item",), name="删除行"))
        A.find_one(menu, role_in=("menu item",), name=reason)
        A.press_keys("Escape")
    else:
        A.wait_enabled(delete, 15)
        A.click(delete)
        saved_query_button(frame, "应用更改")
        confirm = A.wait_dialog(inst.app, "确认提交变更？")
        saved_query_button(confirm, "确认提交")
        A.find_one(frame, role_in=("label",), name_contains="已提交 1 行", timeout=15)

    A.mouse_click(tab(frame, reader_title), horizontal_fraction=0.25)
    query(reader, f"SELECT id, marker, length(payload) FROM {qualified} ORDER BY id", "pg-neighbor")
    rows = ops.wait_query_done(reader, min_rows=2 if large_row else 1)
    expected = [["10", "pg-neighbor", "8"]]
    if large_row:
        expected.append(["30", "pg-first", str(size)])
    assert [values[-3:] for values in rows] == expected


def test_peer_sql_file_uses_the_confirmed_physical_database(postgresql_ui):
    """object_tree.ctx_menu.run_sql_file, shell.menu.run_sql_file.confirm, tabs.query.results.message."""
    inst, frame, _, fixture = postgresql_ui
    peer = fixture["peer_database"]
    path = inst.home / "peer-read-only.sql"
    expected = peer.replace("'", "''")
    path.write_text(
        f"SELECT 1 / (current_database() = '{expected}')::int "
        "FROM d03_peer_schema.d03_same;\n", encoding="utf-8"
    )
    start_from_catalog(frame, peer)
    choose_sql_file(inst, RUN, path)
    confirm = wait_export_confirmation(inst, "运行 SQL 文件？")
    A.find_one(confirm, role_in=("label",), name_contains=peer, timeout=10)
    A.click(button(confirm, "运行"))
    page = A.wait_until(lambda: current_query(frame), 15, "peer Database script query tab")
    wait_messages(page, "SQL 文件执行结束。")


def test_retired_peer_removes_old_schemas_and_retries_release(postgresql_ui):
    """object_tree.tree.row.catalog, object_tree.tree.row.group,
    object_tree.tree.row.placeholder, object_tree.search.remote, objects_page.table.
    """
    if which("curl") is None:
        pytest.skip("curl with HTTP/2 is required to retire the isolated browse session")
    inst, frame, navigation, fixture = postgresql_ui
    primary = fixture["profile"]["database"]
    peer = fixture["peer_database"]
    ops.expand_tree_row(tree_row(navigation, primary))
    tree_row(navigation, "d03_primary_schema")
    offset = len(inst.log_text())
    ops.expand_tree_row(tree_row(navigation, peer))
    tree_row(navigation, "d03_peer_schema")
    sessions = re.findall(r"\[browse\] 浏览会话已建立：驱动 postgresql，连接 [^，]+，会话 (sess_[0-9a-f-]{36})",
                          inst.log_text()[offset:])
    assert len(sessions) == 1, "one independently opened peer browse session"
    entry = A.find_one(navigation, role_in=("text", "entry"), name="搜索资源…")
    A.set_text(entry, "d03_same")
    A.click(A.find_one(navigation, role_in=("toggle button",), name="更多"))
    menu = A.find_one(frame, role_in=("menu",), name="更多", timeout=10)
    A.click(A.find_one(menu, role_in=("menu item",), name="搜索已连接的数据库"))
    results = A.find_one(navigation, role_in=("list",), name="远程搜索结果", timeout=10)
    A.find_one(results, role_in=("label",), name="d03_peer_schema", timeout=20)

    ops.disconnect_private_session(inst, sessions[0])
    A.window_action(frame, "win.refresh")
    A.wait_gone(lambda: A.query(results, role_in=("label",), name="d03_peer_schema"),
                15, "retired Database's remote Search result disappears")
    A.find_one(results, role_in=("label",), name="d03_primary_schema", timeout=10)
    A.set_text(entry, "")
    A.wait_gone(lambda: ops.find_row(navigation, exact_name="d03_peer_schema"), 15,
                "retired Database's schema row disappears")
    tree_row(navigation, "d03_primary_schema")
    if fixture.get("verify_release_retry"):
        A.wait_until(lambda: "数据库浏览会话释放未确认" in inst.log_text(), 15,
                     "debug runner suppressed the release receipt")
    retry = A.find_one(navigation, role_in=("button",), name_contains="重试", timeout=15)
    before = inst.log_text().count("[db-rpc] Connect")
    A.click(retry)
    tree_row(navigation, "d03_peer_schema")
    expect(inst.log_text().count("[db-rpc] Connect") == before + 1,
           "retry settles the old handle before opening a single replacement")


def test_peer_schema_ddl_refreshes_the_loaded_tree(postgresql_ui):
    """object_tree.tree.row.catalog, object_tree.tree.row.group, tabs.query.state."""
    inst, frame, navigation, fixture = postgresql_ui
    primary = fixture["profile"]["database"]
    peer = fixture["peer_database"]
    ops.expand_tree_row(tree_row(navigation, primary))
    tree_row(navigation, "d03_primary_schema")
    ops.expand_tree_row(tree_row(navigation, peer))
    tree_row(navigation, "d03_peer_schema")
    select(navigation, peer)
    page = ops.open_sql_page(frame)
    schema = f"d03_r2_{uuid4().hex}"
    query(page, "SELECT current_database(), 'peer-ready'", peer, "peer-ready")
    before = inst.log_text().count("[db-rpc] Connect")
    query(page, f"CREATE SCHEMA {schema}; SELECT current_database(), 'created'", peer, "created")
    try:
        tree_row(navigation, schema)
        tree_row(navigation, "d03_primary_schema")
    finally:
        query(page, f"DROP SCHEMA {schema}; SELECT current_database(), 'dropped'", peer, "dropped")
    A.wait_gone(lambda: ops.find_row(navigation, exact_name=schema), 15,
                "peer Schema disappears after SQL DDL without a manual refresh")
    tree_row(navigation, "d03_primary_schema")
    expect(inst.log_text().count("[db-rpc] Connect") == before,
           "schema DDL refresh reused the exact peer browsing session")


def test_lost_peer_connect_reply_is_released_before_retry(postgresql_ui):
    """object_tree.tree.row.catalog, object_tree.tree.row.placeholder."""
    if which("curl") is None:
        pytest.skip("curl with HTTP/2 is required to verify the companion's live sessions")
    inst, _, navigation, fixture = postgresql_ui
    primary = fixture["profile"]["database"]
    peer = fixture["peer_database"]
    ops.expand_tree_row(tree_row(navigation, primary))
    tree_row(navigation, "d03_primary_schema")
    original_sessions = ops.private_session_ids(inst)
    ops.expand_tree_row(tree_row(navigation, peer))
    retry = A.find_one(navigation, role_in=("button",), name_contains="重试", timeout=15)
    expect("suppressed successful DatabaseBrowseConnect" in inst.log_text(),
           "debug runner lost a successful Connect reply from the real companion")
    expect(not A.query(navigation, role_in=("label",), name="d03_peer_schema"),
           "an unconfirmed Connect has no live Schema rows")
    unconfirmed = ops.private_session_ids(inst) - original_sessions
    expect(len(unconfirmed) == 1, "the missing receipt left one live native session")
    before = inst.log_text().count("[db-rpc] Connect")
    A.click(retry)
    tree_row(navigation, "d03_peer_schema")
    tree_row(navigation, "d03_primary_schema")
    expect(inst.log_text().count("[db-rpc] Connect") == before + 1,
           "the old Connect is released and exactly one replacement is opened")
    after = ops.private_session_ids(inst)
    expect(after.isdisjoint(unconfirmed) and len(after - original_sessions) == 1,
           "the old native session is absent and the replacement is live")


def test_companion_exit_reclaims_unconfirmed_peer_connect(postgresql_ui):
    """object_tree.tree.row.catalog, object_tree.tree.row.placeholder."""
    inst, frame, navigation, fixture = postgresql_ui
    peer = fixture["peer_database"]
    ops.expand_tree_row(tree_row(navigation, peer))
    A.find_one(navigation, role_in=("button",), name_contains="重试", timeout=15)
    expect("suppressed successful DatabaseBrowseConnect" in inst.log_text(),
           "a native Connect has an unconfirmed receipt before companion exit")

    endpoint = Path(inst.env["SQARVO_ENDPOINT_FILE"])
    old_pid = json.loads(endpoint.read_text())["pid"]
    with _backend_pidfd(old_pid, inst.proc.pid) as backend:
        signal.pidfd_send_signal(backend, signal.SIGTERM)
    A.wait_until(lambda: "伴生进程退出，释放 1 个浏览会话额度" in inst.log_text(),
                 20, "the old process's exit settled exactly one unconfirmed slot")

    A.click(A.find_one(frame, role_in=("button",), name="重新连接", timeout=20))
    A.wait_until(lambda: inst.log_text().count("state=Connected") == 2, 25,
                 "companion reconnected")
    expect(json.loads(endpoint.read_text())["pid"] != old_pid,
           "the replacement companion has a different process identity")
    navigation = A.find_one(frame, role_in=("grouping",), name="导航", timeout=20)
    ops.expand_tree_row(tree_row(navigation, peer))
    tree_row(navigation, "d03_peer_schema")
