"""A14.10. Run explicitly with the isolated runner and dedicated S25 fixture."""
import json

import adapter as A
import ops
from test_10_layout import pressed, resize
from test_14_inspector_no_cache import _clipboard_text, _expand_group, _inspector
from test_15_refresh_regressions import _objects_grid, _objects_page


NARROW_CATALOG = "s25_peer_" + "窄窗复核" * 12


def _connect(ui_instance, monkeypatch, account, port):
    monkeypatch.setenv("SQARVO_S25_FIXTURE_PASSWORD", "s25_test_only")
    inst = ui_instance(account)
    profile = inst.home / "profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": port,
        "username": account, "tls_mode": "disabled", "read_only": True,
    }))
    inst.start(extra_args=("--qa-profile", str(profile),
                           "--qa-password-env", "SQARVO_S25_FIXTURE_PASSWORD",
                           "--qa-tree-expand", "s25_review",
                           "--lang", "zh", "--window-size", "1500x850"))
    frame = inst.frame()
    ops.wait_connected(frame, f"127.0.0.1:{port}", timeout=40)
    return frame


def _group(frame, name):
    nav = A.find_one(frame, role_in=("grouping",), name="导航")
    return A.find_one(ops.find_row(nav, exact_name=name, timeout=15),
                      role_in=("label",), name=name)


def _activate(frame, widget, action, label):
    A.mouse_click(widget, button=3)
    menu = A.wait_until(lambda: next((menu for menu in A.query(frame, role_in=("menu",))
                                    if f"ctx.{action}" in A.action_names(menu)), None),
                        10, f"对象菜单动作 {action}")
    actions = A.action_names(menu)
    A.mouse_click(A.find_one(menu, role_in=("menu item",), name=label))
    return actions


def test_mariadb_catalog_stored_object_commands(ui_instance, monkeypatch, request):
    """object_tree.tree.row.group, objects_page.table, objects_page.table.row.menu,
    shell.toolbar.procedures, shell.toolbar.triggers, inspector.object.info.children.view_ddl,
    inspector.object.info.trigger_ddl, inspector.object.ddl, objects_page.table.row,
    object_tree.ctx_menu.commands.ddl."""
    frame = _connect(ui_instance, monkeypatch, "s25_owner", request.config.getoption("--s25-mariadb-port"))
    for category, kind, definition in (
        ("Functions", "函数", "RETURN 29"),
        ("Procedures", "存储过程", "SELECT 31"),
        ("Triggers", "触发器", "SET NEW.id = NEW.id + 1"),
    ):
        with ops.step(f"browse_and_copy_native_{category}"):
            if category == "Functions":
                A.mouse_click(_group(frame, category))
            else:
                toolbar = A.find_one(frame, role_in=("grouping",), name="主工具条")
                A.click(A.find_one(toolbar, role_in=("button",), name=category))
            A.wait_until(lambda: _objects_grid(frame) and A.query(
                _objects_grid(frame), role_in=("label",), name=kind),
                15, f"读取 {category} 真实对象")
            cell = A.find_one(_objects_grid(frame), role_in=("label",), name="s25_check")
            A.mouse_click(cell, count=2)
            dialog = A.find_one(frame, role_in=("dialog",), timeout=10)
            body = A.find_one(dialog, role_in=("text",), name="原生定义", timeout=10)
            A.wait_until(lambda: "\n    " + definition in A.text_value(body),
                         10, f"{category} 双击打开缩进的定义")
            assert "editable" not in A.states(body)
            formatted = A.text_value(body)
            A.press_keys("Escape")
            A.wait_gone(lambda: A.query(frame, role_in=("dialog",)), 10, "关闭 DDL 对话框")
            editor = A.find_one(_inspector(frame), role_in=("text",), name="原生定义", timeout=10)
            A.wait_until(lambda: A.text_value(editor) == formatted, 10, "Inspector 与对话框排版一致")
            actions = _activate(frame, cell, "copy-object-ddl", "复制 DDL")
            assert "ctx.open-object" not in actions
            A.wait_until(lambda: definition in (_clipboard_text() or ""), 10,
                         f"{category} 剪贴板收到原文")
    with ops.step("table_inspector_uses_the_same_native_trigger_definition"):
        row = ops.find_row(frame, "s25_disposable", "表", timeout=15)
        A.mouse_click(A.find_one(row, role_in=("label",), name="s25_disposable"))
        panel = _inspector(frame)
        _expand_group(panel, "触发器")
        A.click(A.find_one(panel, role_in=("button",), name="查看触发器 DDL", timeout=15))
        A.wait_until(lambda: any("SET NEW.id = NEW.id + 1" in A.text_value(text)
                                 for text in A.query(panel, role_in=("text",))),
                     15, "表信息读取真实 MariaDB 触发器正文")


def test_mariadb_global_more_preserves_narrow_window_target(ui_instance, monkeypatch, request):
    """shell.toolbar.functions, shell.toolbar.more, shell.toolbar.target."""
    frame = _connect(ui_instance, monkeypatch, "s25_owner", request.config.getoption("--s25-mariadb-port"))
    nav = A.find_one(frame, role_in=("grouping",), name="导航")
    toolbar = A.find_one(frame, role_in=("grouping",), name="主工具条")
    A.mouse_click(_group(frame, "Functions"))
    A.wait_until(lambda: _objects_grid(frame) and A.query(
        _objects_grid(frame), role_in=("label",), name="s25_check"),
        15, "初始范围 s25_review 函数可达")

    with ops.step("narrow_global_categories_use_the_confirmed_peer_catalog"):
        peer = ops.find_row(nav, exact_name=NARROW_CATALOG, timeout=15)
        A.mouse_click(A.find_one(peer, role_in=("label",), name=NARROW_CATALOG), button=3)
        A.wait_until(lambda: "selected" in A.states(peer), 10, "保留活动页，选择另一个库")
        A.press_keys("Escape")
        resize(840, 600)
        A.wait_until(lambda: not pressed(frame, "信息面板"), 10, "窄窗口已折叠 Inspector")
        overflow = A.find_one(toolbar, role_in=("toggle button",), name="更多分类", timeout=15)
        A.click(overflow)
        A.mouse_click(A.find_one(frame, role_in=("menu item", "check menu item", "radio menu item"),
                                 name="Functions", timeout=10))
        confirm = A.find_one(frame, role_in=("button",), name="继续", timeout=10)
        A.click(confirm)
        A.wait_until(lambda: _objects_grid(frame) and A.query(
            _objects_grid(frame), role_in=("label",), name="s25_check"),
            15, "更多分类切换到已确认的目标")
        cell = A.find_one(_objects_grid(frame), role_in=("label",), name="s25_check")
        _activate(frame, cell, "copy-object-ddl", "复制 DDL")
        A.wait_until(lambda: "RETURN 59" in (_clipboard_text() or ""), 10,
                     "溢出菜单按另一个库的完整身份读取原文")


def test_mariadb_routine_definition_permission_denied(ui_instance, monkeypatch, request):
    """object_tree.tree.row.group, objects_page.table.row.menu, object_tree.ctx_menu.commands."""
    frame = _connect(ui_instance, monkeypatch, "s25_limited", request.config.getoption("--s25-mariadb-port"))
    with ops.step("visible_routine_keeps_database_ddl_permissions"):
        A.mouse_click(_group(frame, "Procedures"))
        grid = A.wait_until(lambda: _objects_grid(frame), 15, "存储过程列表")
        cell = A.find_one(grid, role_in=("label",), name="s25_check", timeout=15)
        _activate(frame, cell, "copy-object-name", "复制名称")
        A.wait_until(lambda: _clipboard_text() == "s25_check", 10, "可复制对象名称")
        _activate(frame, cell, "copy-object-ddl", "复制 DDL")
        nav = A.find_one(frame, role_in=("grouping",), name="导航")
        A.find_one(nav, role_in=("label",),
                   name="没有读取元数据的权限 (metadata.permission_denied)", timeout=10)
        assert _clipboard_text() == "s25_check"
        _activate(frame, cell, "view-object-ddl", "查看 DDL")
        A.wait_until(lambda: any("metadata.permission_denied" in A.nm(text)
                                 for dialog in A.query(frame, role_in=("dialog",))
                                 for text in A.query(dialog, role_in=("label",))),
                     15, "显示服务器拒绝定义读取")
        assert _clipboard_text() == "s25_check"
        A.press_keys("Escape")
        A.mouse_click(_group(frame, "Triggers"))
        A.find_one(_objects_page(frame), role_in=("label",),
                   name="（当前范围没有这类对象）", timeout=15)
