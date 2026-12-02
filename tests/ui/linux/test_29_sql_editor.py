"""A11 core interactions through GTK, AT-SPI, XTEST, and the SQLite companion."""

import re
import sqlite3

import pytest
from gi.repository import Gio, GLib

import adapter as A
import ops
from ops import expect, step
from test_03_sql import _editor_menu_items, _open_editor_menu, _select_sql
from test_10_layout import group
from test_19_workspace_tabs import expect_active, tab
from test_22_data_page_grid import row_cell
from test_24_data_page_editing import db_values, entry, fixture as table_fixture
from test_28_sql_workspace_layout import _control, _record, _rpc, _selection, _visible

pytestmark = pytest.mark.sql
PROBE = "--qa-sql-editor-probe"


def _start(inst, *, connected=True):
    inst.start(autoconnect=connected, extra_args=[PROBE, "--lang", "zh"])
    frame = inst.wait_autoconnected() if connected else inst.frame()
    page = ops.open_sql_page(frame)
    if connected:
        A.wait_enabled(_control(page, "执行全文", "button"), 15, "查询会话已绑定")
    return frame, page


def _focus(editor):
    A.mouse_click(editor, vertical_fraction=0.15)
    A.wait_until(lambda: "focused" in A.states(editor), 5, "原生 SQL 编辑器获得焦点")


def _has_text(editor, expected):
    A.wait_until(lambda: A.text_value(editor) == expected, 5,
                 f"编辑器文本为 {expected!r}，当前 {A.text_value(editor)!r}")


def _caret(editor, offset):
    _select_sql(editor, offset, offset)
    A.wait_until(lambda: _selection(editor) == (None, offset), 5, "AT-SPI 光标位置已更新")


def _option_menu(page, *, keyboard=False):
    button = _control(page, "更多编辑操作", "toggle button")
    if keyboard:
        A.press_keys("F6")
        A.wait_until(lambda: "focused" in A.states(button), 5, "F6 移动焦点至更多编辑操作")
        A.press_keys("Return")
    else:
        A.mouse_click(button)


def _option_item(page, name):
    return _control(page, name, "check box")


def _close_options(page, name):
    A.press_keys("Escape")
    A.wait_gone(lambda: _visible(page, name, "check box"), 5, "Escape 关闭更多编辑操作")


def _option(page, name):
    _option_menu(page)
    option = _option_item(page, name)
    was_checked = "checked" in A.states(option)
    # GTK focuses the first check box as it opens the popover.
    if "focused" not in A.states(option):
        A.press_keys("Tab")
    A.wait_until(lambda: "focused" in A.states(option), 5, f"键盘导航到 {name}")
    A.press_keys("space")
    A.wait_until(lambda: ("checked" in A.states(option)) != was_checked, 5,
                 f"空格键切换 {name} 的选中状态")
    _close_options(page, name)


def _activate(inst, action):
    app_id = inst.env["SQARVO_QA_APP_ID"]
    path = "/" + app_id.replace(".", "/")
    connection = Gio.bus_get_sync(Gio.BusType.SESSION)
    params = GLib.Variant("(sava{sv})", (action, [], {}))
    connection.call_sync(app_id, path, "org.gtk.Actions", "Activate", params, None,
                         Gio.DBusCallFlags.NONE, 8000)


def _editor_state(inst):
    offset = len(inst.log_text())
    _activate(inst, "qa-sql-editor-probe")

    def latest():
        lines = re.findall(r"^\[qa\.sql-editor\] (.+)$", inst.log_text()[offset:], re.M)
        return lines[-1] if lines else None

    line = A.wait_until(latest, 5, "当前产品编辑器原生属性")
    return dict(field.split("=", 1) for field in line.split() if "=" in field)


def _wait_editor_state(inst, message, check):
    def matching():
        values = _editor_state(inst)
        return values if check(values) else None

    return A.wait_until(matching, 8, message)


def test_sql_editor_native_indentation_comments_and_history(ui_instance):
    """tabs.query.editor. A11.4 compares native input revisions and Unicode selection."""
    inst = ui_instance("s19edit")
    _, page = _start(inst)
    editor = ops.editor(page)
    A.wait_until(lambda: "focused" in A.states(editor), 8, "新查询自动聚焦 SQL 编辑器")
    expect(A.nm(editor) == "SQL 编辑器", "原生输入控件的可访问名称", A.nm(editor))
    before = _rpc(inst)
    base = "SELECT '汉字e\u0301😀';"
    with step("tab_and_return_native_auto_indent"):
        ops.write_sql(page, base)
        _focus(editor)
        _caret(editor, 0)
        A.press_keys("Tab")
        _has_text(editor, "    " + base)
        _caret(editor, len(base) + 4)
        A.press_keys("Return")
        _has_text(editor, "    " + base + "\n    ")
    with step("reverse_multiline_and_final_line_exclusion"):
        sql = base + "\nSELECT 2;\nSELECT 3;"
        ops.write_sql(page, sql)
        end = len(base + "\nSELECT 2;\n")
        _caret(editor, end)
        for line_start in (len(base) + 1, 0):
            A.press_keys("Shift_L", "Up")
            A.wait_until(lambda: _selection(editor) == ((line_start, end), line_start), 5,
                         f"原生反向选择移动到逻辑行首 {line_start}")
        A.press_keys("Tab")
        indented = "    " + base + "\n    SELECT 2;\nSELECT 3;"
        _has_text(editor, indented)
        bounds, active = _selection(editor)
        expect(bounds is not None and active == bounds[0], "多行缩进后保留反向选择",
               _selection(editor))
        A.press_keys("Shift_L", "Tab")
        _has_text(editor, sql)
    with step("comment_one_undo_one_redo"):
        A.press_keys("Control_L", "slash")
        commented = "-- " + base + "\n-- SELECT 2;\nSELECT 3;"
        _has_text(editor, commented)
        A.press_keys("Control_L", "slash")
        _has_text(editor, sql)
        A.press_keys("Control_L", "z")
        _has_text(editor, commented)
        A.press_keys("Control_L", "Shift_L", "z")
        _has_text(editor, sql)
        expect(_rpc(inst) == before, "原生本地编辑没有额外业务 RPC", _rpc(inst))
        _record(inst, "native indentation/comment history", rpc=before, caret=_selection(editor))


def test_sql_editor_properties_theme_and_independent_scroll(ui_instance):
    """tabs.query.editor, tabs.query.editor.options. A11.2/A11.3 native options and scroll."""
    inst = ui_instance("s19scroll")
    frame, page = _start(inst)
    editor = ops.write_sql(page, "SELECT (" + "1234 + " * 340 + "0);\n" +
                           "\n".join("-- 行" + str(line) for line in range(170)))
    sql = A.text_value(editor)
    _focus(editor)
    before = _rpc(inst)
    with step("native_properties_and_independent_scroll"):
        initial = _wait_editor_state(inst, "横向与纵向均有滚动内容", lambda state:
                                     float(state["h_upper"]) > float(state["h_page"])
                                     and float(state["v_upper"]) > float(state["v_page"]))
        for key in ("line_numbers", "highlight_current_line", "match_brackets", "monospace"):
            expect(initial[key] == "true", f"{key} 行为已开启", initial)
        expect(initial["wrap"] == "none" and initial["logical_lines"] == "171",
               "初始关闭折行且行号基于 171 个逻辑行", initial)
        _caret(editor, 0)
        A.mouse_scroll(editor, 4, horizontal=True)
        horizontal = _wait_editor_state(inst, "真实鼠标横向滚动",
                                        lambda state: float(state["h_scroll"]) > 0)
        A.mouse_scroll(editor, 4)
        both = _wait_editor_state(inst, "真实鼠标纵向滚动不复位横向",
                                  lambda state: float(state["v_scroll"]) > 0
                                  and float(state["h_scroll"]) == float(horizontal["h_scroll"]))
        _record(inst, "independent scroll", start=initial, horizontal=horizontal, both=both)
    with step("wrap_and_logical_gutter_options"):
        _focus(editor)
        _option_menu(page, keyboard=True)
        item = _option_item(page, "自动折行")
        A.wait_until(lambda: "focused" in A.states(item), 5, "自动折行选项取得键盘焦点")
        A.press_keys("space")
        A.wait_until(lambda: "checked" in A.states(item), 5, "空格键打开自动折行")
        _close_options(page, "自动折行")
        _has_text(editor, sql)
        _wait_editor_state(inst, "已开启折行并收回横向滚动范围",
                           lambda state: state["wrap"] == "word-char" and state["logical_lines"] == "171"
                           and float(state["h_upper"]) <= float(state["h_page"]))
        _option(page, "显示行号")
        _wait_editor_state(inst, "行号显隐动作已应用",
                           lambda state: state["line_numbers"] == "false")
        _option(page, "显示行号")
        _option(page, "自动折行")
        _wait_editor_state(inst, "行号恢复并关闭折行",
                           lambda state: state["line_numbers"] == "true" and state["wrap"] == "none")
    with step("live_theme_and_density_switches_preserve_document"):
        schemes = {}
        for theme in ("light", "dark"):
            A.window_action(frame, f"win.theme-{theme}")
            state = _wait_editor_state(inst, f"{theme} 源编辑器已有语法主题",
                                       lambda state: state["scheme_dark"] == str(theme == "dark").lower())
            schemes[theme] = state["scheme"]
        expect(all(schemes.values()) and schemes["light"] != schemes["dark"],
               "深浅主题切换使用实际不同的原生语法主题", schemes)
        for tier in ("comfortable", "large", "compact"):
            A.window_action(frame, f"win.tier-{tier}")
            _wait_editor_state(inst, f"{tier} 当前密度", lambda state: state["tier"] == tier)
            _control(page, "更多编辑操作", "toggle button")
            _has_text(editor, sql)
        expect(_rpc(inst) == before, "折行、行号、滚动和主题切换是纯本地操作", _rpc(inst))
        _record(inst, "theme and density", schemes=schemes, rpc=before)


def test_sql_editor_unicode_selection_sqlite_and_local_status(ui_instance):
    """tabs.query.editor, tabs.query.editor.status, tabs.query.actions. A11.4/A11.6."""
    inst = ui_instance("s19range")
    frame, page = _start(inst)
    # Verify the database effects outside the product via a separate connection.
    with sqlite3.connect(inst.db) as db:
        db.execute("CREATE TABLE s19_ranges (v TEXT NOT NULL)")
    prefix = "INSERT INTO s19_ranges VALUES ('边界前');\n"
    forward = "INSERT INTO s19_ranges VALUES ('正向甲😀e\u0301');"
    reverse = "INSERT INTO s19_ranges VALUES ('逆向乙🧪e\u0301');"
    suffix = "\nINSERT INTO s19_ranges VALUES ('边界后');"
    sql = prefix + forward + "\n" + reverse + suffix
    editor = ops.write_sql(page, sql)
    with step("status_actual_dialect_utf8_and_logical_line_column"):
        _focus(editor)
        offset = len(prefix) + forward.index(";")
        _caret(editor, offset)
        status = _control(page, "编辑器状态", "grouping")
        for label in ("SQLite", "Spaces:4", "UTF-8", f"第 2 行，第 {forward.index(';') + 1} 列"):
            _control(status, label, "label")
        state = _editor_state(inst)
        expect(state["dialect"] == "sqlite" and state["language"] != "none",
               "真实 SQLite 查询会话及已加载的 SQL 高亮定义", state)
        if state["language"] == "sql":
            dialect = _control(status, "SQLite", "label")
            expect(A.description(dialect) == "使用通用 SQL 语法高亮",
                   "语法高亮回退在真实 SQLite 方言旁可访问", A.description(dialect))
    with step("execute_exact_forward_and_reverse_ranges"):
        for direction, statement, value in (
            ("forward", forward, "正向甲😀e\u0301"),
            ("reverse", reverse, "逆向乙🧪e\u0301"),
        ):
            start = sql.index(statement)
            end = start + len(statement)
            if direction == "forward":
                _select_sql(editor, start, end)
            else:
                _caret(editor, end)
                A.press_keys("Shift_L", "Home")
            A.wait_until(lambda: _selection(editor)[0] == (start, end), 5, "实际选区边界已更新")
            if direction == "reverse":
                expect(_selection(editor)[1] == start, "真实按键建立反向选区", _selection(editor))
                menu_items = _open_editor_menu(editor, mouse=True)
                expect(_selection(editor) == ((start, end), start), "右键保留反向选区", _selection(editor))
                popup = A.find_one(editor, role_in=("menu",))
                A.mouse_click(menu_items[0], within=popup)
                A.wait_gone(lambda: _editor_menu_items(editor), 5, "关闭鼠标打开的原生菜单")
            else:
                A.press_keys("Control_L", "Return")

            def rows():
                with sqlite3.connect(inst.db) as db:
                    return [row[0] for row in db.execute("SELECT v FROM s19_ranges ORDER BY rowid")]

            A.wait_until(lambda: value in rows(), 15, f"独立 SQLite 读到 {value!r}")
            A.wait_enabled(_control(page, "执行选区", "button"), 15, "查询完成")
            expect(rows() == (["正向甲😀e\u0301"] if direction == "forward"
                              else ["正向甲😀e\u0301", "逆向乙🧪e\u0301"]),
                   "SQLite 只写入选区的原文，未执行两侧语句", rows())
            _has_text(editor, sql)
        _record(inst, "independent SQLite selection readback", rows=rows(), sql_state=state)
    with step("scoped_control_f_and_frozen_objects_search"):
        _focus(editor)
        A.press_keys("Control_L", "f")
        find = _control(page, "查找文本", "entry", "text")
        A.wait_until(lambda: "focused" in A.states(find), 8, "Ctrl+F 打开 SQL 局部查找")
        A.press_keys("Escape")
        A.wait_until(lambda: "focused" in A.states(editor), 8, "关闭查找归还焦点")
        A.press_keys("F6")
        more = _control(page, "更多编辑操作", "toggle button")
        A.wait_until(lambda: "focused" in A.states(more), 8, "More 焦点位于编辑器之外")
        A.press_keys("Control_L", "f")
        nav = group(frame, "导航")
        A.wait_until(lambda: any("focused" in A.states(entry) for entry in
                                 A.query(nav, role_in=("entry", "text"))),
                     8, "编辑器之外 Ctrl+F 聚焦资源导航搜索")
        _focus(editor)
        _caret(editor, 0)
        A.press_keys("Control_L", "Shift_L", "f")
        # The existing Objects accelerator focuses the filter only on its own tab.
        A.press_keys("End")
        A.wait_until(lambda: _selection(editor) == (None, len(prefix) - 1),
                     5, "查询标签仍使用编辑器按键")
        expect("focused" in A.states(editor), "Ctrl+Shift+F 在查询页不抢占查询焦点")
        A.window_action(frame, "win.tab-1")
        objects = _control(frame, "Objects", "grouping")
        search = _control(objects, "筛选对象…", "entry", "text")
        A.press_keys("Control_L", "Shift_L", "f")
        A.wait_until(lambda: "focused" in A.states(search), 5, "Objects 页仍可用全局搜索快捷键")


def test_sql_editor_unbound_and_tab_local_history(ui_instance):
    """tabs.query.editor, tabs.query.editor.status, tabs.query.editor.options. A11.5/A11.6."""
    inst = ui_instance("s19tabs")
    frame, first = _start(inst, connected=False)
    first_editor = ops.editor(first)
    before = _rpc(inst)
    with step("unbound_can_edit_but_cannot_execute"):
        status = _control(first, "编辑器状态", "grouping")
        for label in ("通用 SQL", "第 1 行，第 1 列", "Spaces:4", "UTF-8"):
            _control(status, label, "label")
        first_state = _editor_state(inst)
        expect(first_state["dialect"] == "generic" and first_state["language"] == "sql",
               "未绑定时使用通用 SQL", first_state)
        expect("sensitive" not in A.states(_control(first, "执行全文", "button")),
               "未绑定查询保持不可执行")
        _focus(first_editor)
        A.press_keys("a")
        _has_text(first_editor, "a")
        _option(first, "自动折行")
    with step("independent_buffers_options_and_undo"):
        second = ops.open_sql_page(frame)
        second_editor = ops.editor(second)
        _focus(second_editor)
        A.press_keys("Control_L", "z")
        A.press_keys("b")
        _has_text(second_editor, "b")
        A.press_keys("Control_L", "z")
        _has_text(second_editor, "")
        second_state = _editor_state(inst)
        expect(second_state["wrap"] == "none", "新标签使用默认折行设置", second_state)
        A.window_action(frame, "win.tab-2")
        A.wait_until(lambda: "showing" in A.states(first_editor), 8, "返回第一查询标签")
        _has_text(first_editor, "a")
        _focus(first_editor)
        A.press_keys("Control_L", "z")
        _has_text(first_editor, "")
        A.press_keys("Control_L", "Shift_L", "z")
        _has_text(first_editor, "a")
        first_state = _editor_state(inst)
        expect(first_state["wrap"] == "word-char", "折行设置随查询标签保留", first_state)
        expect(_rpc(inst) == before, "未绑定编辑和新增草稿不会请求业务 RPC", _rpc(inst))
        _record(inst, "query tab isolation", first=first_state, second=second_state, rpc=before)


def test_sql_editor_read_only_and_view_real_native_input(ui_instance):
    """tabs.query.editor. A11.5 uses the actual component in the product QA window."""
    inst = ui_instance("s19modes")
    _, page = _start(inst, connected=False)
    query = ops.write_sql(page, "CLIPBOARD")
    _focus(query)
    A.press_keys("Control_L", "a")
    A.press_keys("Control_L", "c")
    with step("read_only_keyboard_and_accessibility_reject_text_mutation"):
        _activate(inst, "qa-sql-editor-read-only")
        dialog = A.wait_window(inst.app, "SQL 编辑器能力验证")
        editor = _control(dialog, "SQL 编辑器", "text")
        original = "SELECT '只读🧪';\nSELECT 2;"
        _has_text(editor, original)
        expect("editable" not in A.states(editor), "ReadOnly 不声明 AT-SPI 编辑能力")
        _focus(editor)
        A.press_keys("Control_L", "Home")
        A.wait_until(lambda: _selection(editor) == (None, 0), 5, "只读可移动光标")
        for keys in [("x",), ("Delete",), ("Return",), ("Control_L", "v"),
                     ("Control_L", "slash"), ("Control_L", "z"),
                     ("Control_L", "Shift_L", "z")]:
            A.press_keys(*keys)
        A.press_keys("Control_L", "End")
        A.wait_until(lambda: _selection(editor) == (None, len(original)), 5, "只读持续接收原生导航")
        _has_text(editor, original)
        for change in (
            lambda: A.Atspi.EditableText.set_text_contents(editor, "blocked"),
            lambda: A.Atspi.EditableText.insert_text(editor, 0, "x", 1),
            lambda: A.Atspi.EditableText.delete_text(editor, 0, 1),
            lambda: A.Atspi.EditableText.paste_text(editor, 0),
        ):
            try:
                changed = change()
            except GLib.Error:
                changed = False
            expect(not changed, "只读缓冲区拒绝 AT-SPI 编辑动作")
        _has_text(editor, original)
        A.press_keys("Control_L", "a")
        A.wait_until(lambda: _selection(editor)[0] == (0, len(original)), 5, "只读可全选原文")
        A.press_keys("Control_L", "c")
        A.press_keys("Alt_L", "F4")
        A.wait_gone(lambda: A.find_window(inst.app, "SQL 编辑器能力验证"), 8, "关闭只读验收窗口")
        _focus(query)
        A.press_keys("Control_L", "a")
        A.press_keys("Control_L", "v")
        _has_text(query, original)
    with step("view_configuration_accepts_native_edit_and_has_own_undo"):
        _activate(inst, "qa-sql-editor-view")
        dialog = A.wait_window(inst.app, "SQL 编辑器能力验证")
        editor = _control(dialog, "SQL 编辑器", "text")
        original = "SELECT '视图🧪';\nSELECT 2;"
        _has_text(editor, original)
        expect("editable" in A.states(editor), "视图定义配置具有编辑能力")
        _focus(editor)
        A.press_keys("Control_L", "End")
        A.press_keys("x")
        _has_text(editor, original + "x")
        A.press_keys("Control_L", "z")
        _has_text(editor, original)
        A.press_keys("Alt_L", "F4")
        A.wait_gone(lambda: A.find_window(inst.app, "SQL 编辑器能力验证"), 8, "关闭视图验收窗口")
        _has_text(query, "SELECT '只读🧪';\nSELECT 2;")


def test_sql_editor_and_data_grid_native_undo_are_scoped(ui_instance):
    """tabs.query.editor, data_page.grid.cell, data_page.editor. Ctrl+Z follows focus."""
    inst, frame = table_fixture(ui_instance, rows=3)
    with step("stage_grid_draft_and_edit_query"):
        A.mouse_click(row_cell(frame, "1001"))
        A.press_keys("F2")
        A.set_text(entry(frame), "619")
        A.press_keys("Return")
        row_cell(frame, "619")
        query = ops.open_sql_page(frame)
        editor = ops.write_sql(query, "SELECT 1;")
        _focus(editor)
        A.press_keys("Control_L", "End")
        A.press_keys("space")
        _has_text(editor, "SELECT 1; ")

    with step("editor_undo_leaves_grid_draft"):
        before_editor_undo = _rpc(inst)
        A.press_keys("Control_L", "z")
        _has_text(editor, "SELECT 1;")
        A.press_keys("Control_L", "Shift_L", "z")
        _has_text(editor, "SELECT 1; ")
        expect(_rpc(inst) == before_editor_undo, "SQL 文本撤销和重做没有业务 RPC", _rpc(inst))
        A.mouse_click(tab(frame, "edit_grid"), horizontal_fraction=0.25)
        expect_active(frame, "edit_grid")
        row_cell(frame, "619")

    with step("grid_undo_leaves_sql_and_database"):
        ops.click_tree_until(
            lambda: row_cell(frame, "619"),
            lambda: "focused" in A.states(row_cell(frame, "619").get_parent()),
            what="撤销前数据网格行实际获得焦点",
        )
        before_grid_undo = _rpc(inst)
        A.press_keys("Control_L", "z")
        row_cell(frame, "1001")
        expect(_rpc(inst) == before_grid_undo, "网格撤销没有业务 RPC", _rpc(inst))
        expect(db_values(inst) == [(1001,), (1002,)], "SQLite 独立回读始终为初始值")
        A.mouse_click(tab(frame, A.nm(query)), horizontal_fraction=0.25)
        expect_active(frame, A.nm(query))
        _has_text(editor, "SELECT 1; ")
        _record(inst, "undo scopes", editor_rpc_delta=0, grid_rpc_delta=0, values=db_values(inst))
