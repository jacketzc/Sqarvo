"""S12 mixed selection through real XTEST input and the native GTK grid."""

from contextlib import closing
import re
import sqlite3

import pytest

import adapter as A
import ops
from ops import expect, step
from test_21_data_page_top_toolbar import button, copy_row_menu_as_insert
from test_22_data_page_grid import close_panel, edit_value, header, row_cell, rpc_count

pytestmark = pytest.mark.sql


def open_fixture(ui_instance):
    inst = ui_instance("mixed_selection")
    with closing(sqlite3.connect(inst.db)) as db:
        db.execute("CREATE TABLE selection_grid (id INTEGER PRIMARY KEY, v TEXT, w TEXT)")
        db.executemany("INSERT INTO selection_grid VALUES (?,?,?)",
                       ((10000 + n, f"v-{n}", f"w-{n}") for n in range(1, 1006)))
        db.execute("CREATE TABLE selection_other AS SELECT * FROM selection_grid WHERE id=10001")
        db.commit()
    return inst, ops.open_table_for_qa(inst, "selection_grid")


def selected_count(frame, count, *, rows=False):
    if count:
        suffix = " 行" if rows else " 个单元格"
        return A.find_one(frame, role_in=("label",), name=f"已选中 {count}{suffix}", timeout=5)
    A.wait_gone(lambda: A.query(frame, role_in=("label",), name_contains="已选中 "),
                5, "无选中计数")


def wait_range_beyond_viewport(frame, *, rows=False):
    unit = "行" if rows else "个单元格"

    def expanded_count():
        for label in A.query(frame, role_in=("label",), name_contains=f" {unit}"):
            match = re.fullmatch(rf"已选中 (\d+) {unit}", A.nm(label))
            if match and int(match[1]) > 20:
                return int(match[1])
        return None

    A.wait_until(expanded_count, 8, "拖选范围扩展到初始视口以外")


def row_selected(node):
    return "selected" in A.states(node.get_parent())


def cell_selected(node):
    return "selected" in A.states(A.find_one(node, role_in=("label",)))


def table_grid(frame):
    return A.find_one(frame, role_in=("tree table",), name="数据网格", timeout=8)


def test_mouse_keyboard_and_virtualized_drag(ui_instance):
    """A08.S1–S4. data_page.grid, data_page.grid.cell, data_page.grid.row_number,
    status_bar.row1.selected."""
    inst, frame = open_fixture(ui_instance)
    before = rpc_count(inst)
    cell = lambda label: row_cell(frame, label)
    with step("cell_click_toggle_rectangle_and_anchor"):
        A.mouse_click(cell("v-1"))
        selected_count(frame, 1)
        expect(cell_selected(cell("v-1")) and not row_selected(cell("v-1")),
               "只发布单元格可访问选中态")
        A.mouse_click(cell("w-3"), modifiers=("Control_L",))
        selected_count(frame, 2)
        A.mouse_click(cell("w-3"), modifiers=("Control_L",))
        selected_count(frame, 1)
        A.mouse_click(cell("w-3"), modifiers=("Shift_L",))
        selected_count(frame, 6)
        expect(cell_selected(cell("w-3")) and not row_selected(cell("w-3")), "矩形仍是 Cells")

    with step("keyboard_grid_scoped_and_native_tab"):
        A.press_keys("Right")
        selected_count(frame, 1)
        A.press_keys("Shift_L", "Up")
        selected_count(frame, 2)
        A.press_keys("Control_L", "a")
        selected_count(frame, 1500)
        A.press_keys("Escape")
        selected_count(frame, 0)
        A.press_keys("Tab")
        A.press_keys("Control_L", "a")
        selected_count(frame, 0)

    with step("cell_drag_across_virtual_bindings"):
        with A.mouse_drag(cell("v-2"), horizontal_fraction=0.5) as drag:
            drag(cell("w-5"))
            selected_count(frame, 8)
            drag(offset=(0, 800))
            A.wait_until(lambda: not A.query(table_grid(frame), role_in=("table cell",), name="v-1"),
                         8, "矩形拖选越过初始绑定区")
            wait_range_beyond_viewport(frame)
        A.mouse_scroll(header(frame, "v · TEXT"), -245)
        A.wait_until(lambda: cell_selected(cell("v-2")), 8, "滚回重新绑定后恢复矩形起点")
        expect(not cell_selected(cell("v-1")), "矩形没有挪到另一个绑定行")

    with step("rows_interval_and_autoscroll_drag"):
        A.mouse_click(cell("2"))
        selected_count(frame, 1, rows=True)
        expect(row_selected(cell("2")), "行号选择原生整行")
        A.mouse_click(cell("5"), modifiers=("Control_L",))
        selected_count(frame, 2, rows=True)
        A.mouse_click(cell("5"), modifiers=("Control_L",))
        selected_count(frame, 1, rows=True)
        A.mouse_click(cell("4"), modifiers=("Shift_L",))
        selected_count(frame, 3, rows=True)
        A.press_keys("Shift_L", "Down")
        selected_count(frame, 4, rows=True)
        with A.mouse_drag(cell("2"), horizontal_fraction=0.5) as drag:
            drag(cell("5"))
            selected_count(frame, 4, rows=True)
            drag(offset=(0, 800))
            A.wait_until(lambda: not A.query(frame, role_in=("table cell",), name="v-1"),
                         8, "拖动越过初始虚拟化绑定区")
            wait_range_beyond_viewport(frame, rows=True)
        A.press_keys("Control_L", "a")
        selected_count(frame, 500, rows=True)
        A.mouse_scroll(header(frame, "v · TEXT"), -245)
        A.wait_until(lambda: row_selected(cell("v-1")), 8, "滚回保留稳定行选择")
        expect(rpc_count(inst) == before, "选择及自动滚动不查询、不翻页")


def test_actions_detail_and_page_identity(ui_instance):
    """A08.S4–S7, A09.9–A09.11, X16.5. data_page.row_menu, data_page.row_menu.delete,
    data_page.row_menu.copy_insert, data_page.detail, status_bar.row1.ops.delete,
    status_bar.row1.detail_toggle."""
    inst, frame = open_fixture(ui_instance)
    cell = lambda label: row_cell(frame, label)
    delete = lambda: A.find_one(frame, role_in=("button",), name_contains="删除选中行")
    def detail():
        return next(node for node in A.query(frame, role_in=("toggle button",))
                    if A.nm(node).startswith(("只看选中行", "显示所有行")))
    def detail_value(value):
        view = A.find_one(frame, role_in=("tree table",), name="字段 / 值视图", timeout=8)
        return row_cell(view, value)
    def wait_view_closed():
        A.wait_gone(lambda: [node for node in A.query(frame, role_in=("tree table",), name="字段 / 值视图")
                            if "showing" in A.states(node)], 5, "详情切换动画结束")
    before = rpc_count(inst)
    with step("cell_right_click_and_row_action_guards"):
        A.mouse_click(cell("1"))
        A.wait_enabled(delete(), 5, "显式 Rows 可删除")
        A.mouse_click(cell("v-1"), button=3)
        selected_count(frame, 1)
        expect(not row_selected(cell("v-1")), "右击数据格从 Rows 切到 Cells")
        expect("sensitive" not in A.states(delete()), "Cells 禁用底栏删除")
        expect("win.delete-row" not in A.action_names(frame), "Cells 禁用共享删除动作")
        A.press_keys("Escape")
        A.press_keys("Delete")
        expect(not A.query(frame, role_in=("table cell",), name="×1"), "共享动作及 Delete 未标删")
        A.mouse_click(cell("w-2"), modifiers=("Shift_L",))
        selected_count(frame, 4)
        A.mouse_click(cell("v-1"), button=3)
        selected_count(frame, 4)
        A.find_one(frame, role_in=("menu",), name="单元格菜单")
        expect(not A.query(frame, role_in=("menu",), name="数据行菜单"), "数据格无行操作菜单")
        A.press_keys("Escape")

    with step("detail_follows_cell_focus_or_first_result_row"):
        A.click(detail())
        detail_value("v-1")
        A.click(detail())
        wait_view_closed()
        selected_count(frame, 4)
        A.mouse_move(header(frame, "w · TEXT"))
        ops.click_tree_until(
            lambda: cell("w-2"),
            lambda: any("showing" in A.states(menu)
                        for menu in A.query(frame, role_in=("menu",), name="单元格菜单")),
            button=3, what="详情返回后右击选区中的焦点格",
        )
        A.press_keys("Escape")
        A.wait_gone(lambda: A.query(frame, role_in=("menu",), name="单元格菜单"),
                    5, "退出原生单元格菜单，保留详情焦点")
        A.click(detail())
        detail_value("v-2")
        A.click(detail())
        wait_view_closed()
        A.mouse_click(cell("4"))
        A.mouse_click(cell("2"), modifiers=("Control_L",))
        A.click(detail())
        detail_value("v-2")
        A.click(detail())
        wait_view_closed()
        A.mouse_click(cell("v-3"))
        A.click(detail())
        detail_value("v-3")
        view = A.find_one(frame, role_in=("tree table",), name="字段 / 值视图")
        edit_value(frame, "v-3", "detail-draft", editor_title="编辑 v", grid=view)
        detail_value("detail-draft")
        A.click(detail())
        wait_view_closed()
        row_cell(table_grid(frame), "detail-draft")
        ops.discard_table_drafts(inst, frame)
        row_cell(table_grid(frame), "v-3")
        expect(rpc_count(inst) == before, "选择和详情切换零 RPC")

    with step("real_row_menu_delete_uses_explicit_rows"):
        A.mouse_click(cell("4"), button=3)
        selected_count(frame, 1, rows=True)
        menu = A.find_one(frame, role_in=("menu",), name="数据行菜单", timeout=8)
        A.click(A.find_one(menu, role_in=("menu item",), name="删除行"))
        cell("×4")
        expect(rpc_count(inst) == before, "行菜单只写本地待删除草稿")
        ops.discard_table_drafts(inst, frame)
        row_cell(table_grid(frame), "4")

    with step("column_and_page_invalidation"):
        A.mouse_click(cell("v-1"))
        A.click(button(frame, "列显隐"))
        A.click(button(frame, "全部隐藏"))
        close_panel(frame)
        selected_count(frame, 0)
        A.mouse_click(cell("1"))
        A.press_keys("Escape")
        selected_count(frame, 0)
        A.press_keys("Control_L", "a")
        selected_count(frame, 500, rows=True)
        A.click(detail())
        detail_value("v-1")
        detail_value("w-1")
        A.click(detail())
        wait_view_closed()
        selected_count(frame, 500, rows=True)
        A.click(button(frame, "列显隐"))
        A.click(button(frame, "全部显示"))
        close_panel(frame)
        selected_count(frame, 500, rows=True)
        A.click(detail())
        A.click(button(frame, "末页（需要总数）"))
        cell("v-1001")
        selected_count(frame, 0)
        expect("sensitive" not in A.states(detail()), "新页详情退回并禁用")
        A.mouse_click(cell("v-1001"))
        A.window_action(frame, "win.refresh-table")
        A.wait_until(lambda: rpc_count(inst) >= before + 2, 8, "刷新请求已派发")
        cell("v-1001")
        selected_count(frame, 0)


def test_selection_isolated_by_tab_and_read_only_row_menu(ui_instance):
    """A08.S3/S5/S7, A09.9/A09.10. tabs.strip, data_page.grid, data_page.row_menu.copy_insert,
    status_bar.row1.detail_toggle."""
    from test_14_inspector_no_cache import _clipboard_text
    from test_15_refresh_regressions import _browse_tables
    from test_19_workspace_tabs import expect_active

    inst, frame = open_fixture(ui_instance)
    A.mouse_click(row_cell(table_grid(frame), "v-1"))
    selected_count(frame, 1)
    with step("open_same_positions_in_a_second_table_tab"):
        _browse_tables(frame)
        objects = A.find_one(frame, role_in=("grouping",), name="Objects", timeout=10)
        other = A.find_one(objects, role_in=("label",), name="selection_other", timeout=10)
        A.mouse_click(other, count=2)
        expect_active(frame, "selection_other @")
        row_cell(table_grid(frame), "v-1")
        selected_count(frame, 0)

    with step("read_only_rows_can_copy_insert_but_never_delete"):
        before = rpc_count(inst)
        A.mouse_click(row_cell(table_grid(frame), "1"), button=3)
        selected_count(frame, 1, rows=True)
        expect("win.delete-row" not in A.action_names(frame), "无主键表的共享删除动作不可用")
        copy_row_menu_as_insert(frame)
        copied = _clipboard_text()
        expect(all(value in copied for value in ('"selection_other"', '"v"', "'v-1'")),
               "无主键表仍按实际选中行复制完整 INSERT", copied)
        expect(rpc_count(inst) == before, "只读行选择和剪贴板复制均零 RPC")

    with step("tab_shortcuts_keep_independent_modes"):
        def table_requests():
            return tuple(inst.log_text().count(f"[qa.rpc] dispatch {method}")
                         for method in ("BrowseTable", "OpenSession", "CloseSession",
                                        "ApplyRowChanges", "Commit", "Rollback"))
        existing_table_requests = table_requests()
        A.press_keys("Control_L", "Shift_L", "Tab")
        expect_active(frame, "selection_grid @")
        selected_count(frame, 1)
        expect(cell_selected(row_cell(table_grid(frame), "v-1")), "首标签仍是 Cells")
        A.press_keys("Control_L", "Tab")
        expect_active(frame, "selection_other @")
        selected_count(frame, 1, rows=True)
        expect(row_selected(row_cell(table_grid(frame), "1")), "第二标签仍是 Rows")
        A.click(button(frame, "只看选中行"))
        view = A.find_one(frame, role_in=("tree table",), name="字段 / 值视图", timeout=8)
        row_cell(view, "v-1")
        A.press_keys("Control_L", "Shift_L", "Tab")
        expect_active(frame, "selection_grid @")
        expect("pressed" not in A.states(button(frame, "只看选中行")),
               "first tab stays in its grid view")
        A.press_keys("Control_L", "Tab")
        expect_active(frame, "selection_other @")
        expect("pressed" in A.states(button(frame, "显示所有行")),
               "second tab kept its own read-only detail")
        A.click(button(frame, "显示所有行"))
        row_cell(table_grid(frame), "v-1")
        expect(table_requests() == existing_table_requests, "切换不重读数据、不新开会话或改变事务")

    with step("search_and_sql_keep_native_text_selection"):
        A.press_keys("Control_L", "f")
        search = A.find_one(frame, role_in=("entry",), name="搜索资源…", timeout=8)
        A.set_text(search, "selection")
        A.press_keys("Control_L", "a")
        A.wait_until(lambda: A.Atspi.Text.get_n_selections(search) == 1, 5, "搜索框原生选全文")
        selected_count(frame, 1, rows=True)
        page = ops.open_sql_page(frame)
        editor = ops.write_sql(page, "SELECT 123;")
        A.press_keys("Control_L", "a")
        A.wait_until(lambda: A.Atspi.Text.get_n_selections(editor) == 1, 5, "SQL 编辑器原生选全文")
        selection = A.Atspi.Text.get_selection(editor, 0)
        expect((selection.start_offset, selection.end_offset) == (0, len("SELECT 123;")),
               "网格快捷键没有进入 SQL 编辑域")
        selected_count(frame, 0)
