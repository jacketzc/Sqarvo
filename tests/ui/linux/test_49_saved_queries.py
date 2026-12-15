"""shell.toolbar.queries, objects_page.queries, tabs.query.saved_queries."""
import json
import sqlite3

import adapter as A
import ops
from test_15_refresh_regressions import _browse_tables, _objects_filter, _objects_page
from test_40_table_design import object_menu


SQL = "CREATE TABLE v06_must_not_run(id INTEGER)"


def _button(root, name):
    button = A.find_one(root, role_in=("button",), name=name, timeout=15)
    A.wait_until(lambda: "sensitive" in A.states(button), 15, name)
    A.click(button)


def _name(inst, name):
    dialog = A.wait_dialog(inst.app, "查询名称")
    entry = A.find_one(dialog, role_in=("entry", "text"), name="查询名称")
    A.set_text(entry, name)
    _button(dialog, "保存")
    A.wait_gone(lambda: A.find_dialog(inst.app, "查询名称"), 15, "name dialog closes")


def _queries(frame):
    _button(frame, "Queries")
    return A.find_one(frame, role_in=("grouping", "panel"), name="已保存查询", timeout=15)


def _query_action(frame, queries, name, action):
    menu = ops.click_tree_until(
        lambda: A.find_one(queries, role_in=("label",), name=name, timeout=15),
        lambda: next(iter(A.query(frame, role_in=("menu",), name="已保存查询")), None),
        button=3, what=f"saved query row {name} context menu opens",
    )
    A.mouse_click(A.find_one(menu, role_in=("menu item",), name=action))


def test_saved_query_lifecycle(ui_instance):
    """objects_page.queries grid and row menu support the saved query lifecycle."""
    inst = ui_instance("v06_saved_queries")
    inst.start(autoconnect=True, extra_args=("--qa-tree-expand", "main", "--lang", "zh"))
    frame = inst.frame()
    ops.wait_connected(frame, "uitest.db", timeout=40)
    _browse_tables(frame)
    page = ops.open_sql_page(frame)
    ops.write_sql(page, "SELECT 101")
    assert not A.query(page, role_in=("button",), name="查询另存为")
    _button(page, "保存查询")
    _name(inst, "V06 original")
    ops.write_sql(page, SQL)
    _button(page, "保存查询")
    page = ops.open_sql_page(frame)
    ops.write_sql(page, SQL)
    _button(page, "保存查询")
    _name(inst, "V06 copy")
    A.find_one(page, role_in=("label",), name="查询已保存", timeout=15)
    queries = _queries(frame)
    grid = A.find_one(queries, role_in=("tree table",), name="已保存查询", timeout=15)
    for label in ("行号", "查询名称", "修改时间", "1", "2"):
        A.find_one(grid, role_in=("label",), name=label, timeout=10)
    # objects_page.toolbar.more keeps row actions accessible without a right click.
    toolbar = A.find_one(_objects_page(frame), role_in=("tool bar",), name="对象操作")
    more = A.find_one(toolbar, role_in=("button", "toggle button", "menu button"), name="更多对象操作")
    A.mouse_click(A.find_one(grid, role_in=("label",), name="V06 copy"))
    A.wait_enabled(more, 5)
    A.mouse_click(more)
    menu = A.find_one(frame, role_in=("menu",), name="更多对象操作", timeout=5)
    A.find_one(menu, role_in=("menu item",), name="重命名查询", timeout=5)
    A.window_action(menu, "ctx.rename-query")
    _name(inst, "V06 renamed")
    A.find_one(queries, role_in=("label",), name="V06 renamed", timeout=15)
    entry = _objects_filter(frame)
    A.set_text(entry, "renamed")
    A.wait_until(lambda: not A.query(queries, role_in=("label",), name="V06 original"),
                 15, "Objects filter narrows saved queries")
    _button(_objects_page(frame), "刷新")
    A.find_one(queries, role_in=("label",), name="V06 renamed", timeout=15)
    assert A.text_value(entry) == "renamed"
    A.set_text(entry, "")
    ops.close_window(frame)
    assert inst.proc.wait(timeout=20) == 0
    inst.stop()
    inst.start(extra_args=("--lang", "zh"))
    frame = inst.frame()
    def saved_label():
        row = ops.find_row(frame, "uitest.db", "未连接", timeout=15)
        return A.find_one(row, role_in=("label",), name="uitest.db")

    menu = object_menu(frame, saved_label, "ctx.edit-connection")
    A.window_action(menu, "ctx.edit-connection")
    edit = A.wait_dialog(inst.app, "编辑连接")
    alias = A.find_one(edit, role_in=("entry", "text"), name="别名（可选）")
    A.set_text(alias, "V06 alias")
    _button(edit, "保存")
    saved = ops.find_row(frame, "V06 alias", "未连接", timeout=15)
    A.mouse_click(saved, count=2)
    ops.wait_connected(frame, "V06 alias", timeout=20)
    if ops.find_row(frame, exact_name="main") is None:
        ops.activate_connection_row(ops.find_row(frame, "V06 alias", "已连接", timeout=10))
    main = ops.find_row(frame, exact_name="main", timeout=10)
    if ops.find_row(frame, exact_name="Tables") is None:
        ops.expand_tree_row(main)
    _browse_tables(frame)
    queries = _queries(frame)
    label = A.find_one(queries, role_in=("label",), name="V06 original", timeout=15)
    A.mouse_click(label, count=2, horizontal_fraction=0.2)
    A.wait_until(lambda: ops.query_tab_names(frame), 15, "saved SQL opens a tab")
    page = ops.active_query_page(frame, ops.query_tab_names(frame)[-1])
    assert A.text_value(ops.editor(page)) == SQL
    A.wait_enabled(A.find_one(page, role_in=("button",), name="执行全文"), 15,
                   "restored database context is ready")
    with sqlite3.connect(inst.db) as database:
        assert not database.execute(
            "SELECT 1 FROM sqlite_master WHERE name = 'v06_must_not_run'"
        ).fetchall()

    queries = _queries(frame)
    before = len(ops.query_tab_names(frame))
    _query_action(frame, queries, "V06 renamed", "打开查询")
    A.wait_until(lambda: len(ops.query_tab_names(frame)) > before, 15, "context menu opens saved SQL")
    copy_title = ops.query_tab_names(frame)[-1]
    copy_page = ops.active_query_page(frame, copy_title)
    assert A.text_value(ops.editor(copy_page)) == SQL
    ops.write_sql(copy_page, "SELECT 555")
    queries = _queries(frame)
    _query_action(frame, queries, "V06 renamed", "删除查询")
    dialog = A.wait_dialog(inst.app, "删除查询")
    _button(dialog, "删除")
    A.wait_until(lambda: not A.query(queries, role_in=("label",), name="V06 renamed"),
                 15, "deleted saved query disappears")
    A.find_one(queries, role_in=("label",), name="V06 original", timeout=15)

    A.window_action(frame, "win.tab-3")
    assert A.text_value(ops.editor(ops.active_query_page(frame, copy_title))) == "SELECT 555"


def test_saved_queries_are_isolated_between_profiles(ui_instance):
    """objects_page.toolbar opens a new editor bound to the objects_page.queries scope."""
    inst = ui_instance("v06_two_profiles")
    peer = inst.db.with_name("peer.db")
    with sqlite3.connect(peer) as connection:
        connection.execute("CREATE TABLE peers(id INTEGER)")
    legacy = inst.home / "config/sqarvo/Sqarvo/connections.json"
    legacy.parent.mkdir(parents=True)
    legacy.write_text(json.dumps({
        "version": 1,
        "connections": [{
            "name": "Peer", "alias": "Peer", "driver": "sqlite", "file_path": str(peer),
            "host": "", "port": 0, "database": "", "username": "", "read_only": True,
            "tls_mode": "disabled", "credential_ref": "",
        }],
    }), encoding="utf-8")
    inst.start(autoconnect=True, extra_args=("--qa-tree-expand", "main", "--lang", "zh"))
    frame = inst.frame()
    ops.wait_connected(frame, "uitest.db", timeout=40)
    _browse_tables(frame)
    _queries(frame)
    toolbar = A.find_one(_objects_page(frame), role_in=("tool bar",), name="对象操作")
    A.find_one(toolbar, role_in=("button",), name="刷新")
    for name in ("新建已保存查询", "打开查询", "重命名查询", "删除查询"):
        assert not A.query(_objects_page(frame), role_in=("button",), name=name)
    _button(toolbar, "新建查询")
    A.wait_until(lambda: ops.query_tab_names(frame), 15, "New Query opens an editor")
    page = ops.active_query_page(frame, ops.query_tab_names(frame)[-1])
    assert A.text_value(ops.editor(page)) == ""
    ops.write_sql(page, "SELECT 11")
    _button(page, "保存查询")
    _name(inst, "Scope A")
    A.find_one(page, role_in=("label",), name="查询已保存", timeout=15)

    primary = ops.find_row(frame, "uitest.db", "已连接", timeout=10)
    ops.activate_connection_row(primary)
    A.wait_gone(lambda: ops.find_row(frame, exact_name="main"), 10, "primary scope is collapsed")
    def peer_label():
        row = ops.find_row(frame, "Peer", "未连接", timeout=15)
        return A.find_one(row, role_in=("label",), name="Peer")

    peer_menu = object_menu(frame, peer_label, "ctx.connect-saved")
    A.window_action(peer_menu, "ctx.connect-saved")
    ops.wait_connected(frame, "Peer", timeout=25)
    peer_row = ops.find_row(frame, "Peer", "已连接", timeout=10)
    if ops.find_row(frame, exact_name="main") is None:
        ops.activate_connection_row(peer_row)
    main = ops.find_row(frame, exact_name="main", timeout=10)
    if ops.find_row(frame, exact_name="Tables") is None:
        ops.expand_tree_row(main)
    _browse_tables(frame)
    queries = _queries(frame)
    A.find_one(queries, role_in=("label",), name="此数据库暂无已保存查询。", timeout=15)
    assert not A.query(queries, role_in=("label",), name="Scope A")
    _button(frame, "Tables")
    A.find_one(_objects_page(frame), role_in=("label",), name="peers", timeout=15)
    assert not A.query(_objects_page(frame), role_in=("button",), name="新建查询")


def test_unbound_query_cannot_be_saved(app_bare):
    """tabs.query.saved_queries requires an explicitly confirmed database scope."""
    page = ops.open_sql_page(app_bare.frame())
    button = A.find_one(page, role_in=("button",), name="保存查询", timeout=15)
    assert "sensitive" not in A.states(button)
    assert "选择可用的连接和数据库" in A.description(button)
    assert not A.query(page, role_in=("button",), name="查询另存为")
