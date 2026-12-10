"""S11 native GTK table grid behavior against isolated SQLite."""

from contextlib import closing
import re
import sqlite3

import pytest
from gi.repository import Atspi, GLib

import adapter as A
import ops
from ops import expect, step
from test_21_data_page_top_toolbar import button, enter_filter

pytestmark = pytest.mark.sql


def header(frame, title):
    return A.find_one(frame, role_in=("column header", "filler"), name=title, timeout=8)


def row_cell(frame, value):
    return A.find_one(frame, role_in=("table cell",), name=value, timeout=8)


def rpc_count(inst):
    # GTK can emit a diagnostic between Rust stderr fragments in a QA trace line.
    log = re.sub(r"\([^\n]+:\d+\): Gtk-WARNING \*\*:[^\n]*", "", inst.log_text())
    return len(re.findall(r"\[qa\.rpc\]\s+dispatch\b", log))


def widths(inst, field, action):
    pattern = rf"列宽变化：{field} 列宽=(\d+)（{action}）"
    return [int(width) for width in re.findall(pattern, inst.log_text())]


def close_panel(frame):
    A.click(button(frame, "关闭面板"))
    A.wait_gone(lambda: A.query(frame, role_in=("button",), name="关闭面板"),
                8, "关闭当前数据工具弹层")


def drag_edge(title, delta=90):
    # The native handle is centered on the boundary between two titles.
    bounds = A.Atspi.Component.get_extents(title, A.Atspi.CoordType.WINDOW)
    with A.mouse_drag(title, horizontal_fraction=(bounds.width - 2) / bounds.width) as drag:
        drag(offset=(delta // 3, 0))
        drag(offset=(delta, 0))


def fit_edge(title):
    bounds = A.Atspi.Component.get_extents(title, A.Atspi.CoordType.WINDOW)
    A.mouse_click(title, horizontal_fraction=(bounds.width - 2) / bounds.width, count=2)


def test_full_page_fit_and_inspector(ui_instance):
    """data_page.grid, data_page.grid.header, data_page.grid.row_number."""
    inst = ui_instance("grid_width")
    with closing(sqlite3.connect(inst.db)) as db:
        db.execute("CREATE TABLE grid_width (id INTEGER PRIMARY KEY, v TEXT, tail TEXT, c1 TEXT,"
                   "c2 TEXT, c3 TEXT, c4 TEXT, last_field TEXT)")
        db.executemany("INSERT INTO grid_width VALUES (?,?,?,?,?,?,?,?)", (
            (10000 + n, "W" * 60 if n == 499 else "short", "x", *("M" * 60,) * 4,
             f"last-{n}") for n in range(1, 1006)
        ))
        db.execute("CREATE TABLE grid_width_other AS SELECT * FROM grid_width WHERE id=10001")
        db.commit()
    frame = ops.open_table_for_qa(inst, "grid_width")
    title = lambda: header(frame, "v · TEXT")
    column_opened = "[inspector] 列页：来自表头点击"
    with step("real_resize_and_fit_from_different_viewports"):
        expect(title().get_description() == "点击查看列属性：v · TEXT",
               "原生列头提供完整可访问说明")
        automatic = A.wait_until(lambda: widths(inst, "v", "自动适配"), 8, "已测量完整页")[-1]
        before = rpc_count(inst)
        offset = len(inst.log_text())
        drag_edge(title())
        dragged = A.wait_until(lambda: widths(inst, "v", "用户调整"), 8, "GTK 拖动更新列宽")[-1]
        fit_edge(title())
        fitted = A.wait_until(lambda: widths(inst, "v", "双击自适应"), 8, "GTK 双击更新列宽")[-1]
        expect(automatic == fitted < dragged, "自动列宽与双击相同，拖动可超过两者",
               (automatic, fitted, dragged))
        A.mouse_scroll(title(), 245)
        A.wait_until(lambda: any(r[0] == "499" for r in ops.data_rows(frame)),
                     8, "滚到含本页最长值的行")
        fit_edge(title())
        A.wait_until(lambda: len(widths(inst, "v", "双击自适应")) == 2, 8, "再次双击边缘")
        expect(widths(inst, "v", "双击自适应") == [fitted, fitted],
               "两次自适应使用完整同一页")
        expect(column_opened not in inst.log_text()[offset:], "边缘手势不触发 Inspector")
        expect(rpc_count(inst) == before, "滚动和列宽调整零 RPC")

    with step("native_header_and_horizontal_scroll"):
        A.mouse_click(title())
        inspector = A.find_one(frame, role_in=("grouping",), name="信息面板")
        A.find_one(inspector, role_in=("label",), name="v", timeout=8)
        A.find_one(inspector, role_in=("label",), name="原始类型")
        expect(rpc_count(inst) == before, "列 Inspector 单击不发 RPC")
        A.mouse_scroll(title(), 55, horizontal=True)
        last = header(frame, "last_field · TEXT")
        A.mouse_click(last)
        A.find_one(inspector, role_in=("label",), name="last_field", timeout=8)
        offset = len(inst.log_text())
        drag_edge(last, delta=-30)
        A.wait_until(lambda: widths(inst, "last_field", "用户调整"), 8, "最末真实列也能拖宽")
        expect(column_opened not in inst.log_text()[offset:], "最末列边缘拖动不触发 Inspector")
        expect(rpc_count(inst) == before, "横滚与最末列表头操作零 RPC")

    with step("deep_page_and_hide_restore"):
        before_jump = rpc_count(inst)
        A.click(button(frame, "末页（需要总数）"))
        A.wait_until(lambda: "数据页已就绪：offset=1000，5 行" in inst.log_text(), 12, "加载深页")
        expect(rpc_count(inst) == before_jump + 1, "深页仅有现有 BrowseTable 请求")
        A.click(button(frame, "列显隐"))
        A.click(button(frame, "全部隐藏"))
        close_panel(frame)
        row = row_cell(frame, "1001")
        before = rpc_count(inst)
        target = row.get_parent()
        expect(Atspi.Selection.select_child(target.get_parent(), target.get_index_in_parent()),
               "全隐藏仍可用原生选择模型选中整行")
        A.wait_until(lambda: "selected" in A.states(target), 8, "深页实际行已选中")
        A.click(button(frame, "列显隐"))
        A.click(button(frame, "全部显示"))
        close_panel(frame)
        expect(rpc_count(inst) == before, "全隐藏、选行与恢复不查询")
        expect(widths(inst, "v", "保留")[-1] == fitted, "换页保留双击设定的用户宽度")

    with step("manual_width_survives_density_filter_sort_and_refresh"):
        for tier in ("comfortable", "large", "compact"):
            A.window_action(frame, f"win.tier-{tier}")
            A.wait_until(lambda: widths(inst, "v", f"密度 {tier}"), 8, "复用手动宽度")
        expect(widths(inst, "v", "密度 compact")[-1] == fitted, "跨三档往返不累乘")
        A.click(button(frame, "排序"))
        A.click(button(frame, "添加排序"))
        A.click(button(frame, "应用"))
        A.wait_until(lambda: len(widths(inst, "v", "保留")) >= 2, 12, "排序后重读")
        close_panel(frame)
        A.click(button(frame, "筛选"))
        enter_filter(frame, "10001")
        A.click(button(frame, "应用"))
        A.wait_until(lambda: len(widths(inst, "v", "保留")) >= 3, 12, "筛选后重读")
        close_panel(frame)
        A.window_action(frame, "win.refresh-table")
        A.wait_until(lambda: len(widths(inst, "v", "保留")) >= 4, 12, "刷新后重读")
        expect(widths(inst, "v", "保留") == [fitted] * 4, "每次重读都保留用户宽度")

    with step("another_table_starts_with_its_own_widths"):
        from test_15_refresh_regressions import _browse_tables

        previous = len(widths(inst, "v", "自动适配"))
        _browse_tables(frame)
        objects = A.find_one(frame, role_in=("grouping",), name="Objects", timeout=10)
        table = A.find_one(objects, role_in=("label",), name="grid_width_other", timeout=10)
        A.mouse_click(table, count=2)
        A.wait_until(lambda: "grid_width_other @" in A.nm(frame)
                     and len(widths(inst, "v", "自动适配")) > previous,
                     12, "另一张表使用自己的内容测量")
        expect(widths(inst, "v", "自动适配")[-1] < fitted, "换表没有继承手动宽度")


def test_filtered_empty_and_real_overflow(ui_instance):
    """data_page.grid: empty, filtered-empty and offset-out-of-range are distinct."""
    inst = ui_instance("grid_empty")
    with closing(sqlite3.connect(inst.db)) as db:
        db.execute("CREATE TABLE grid_empty (id INTEGER PRIMARY KEY, value TEXT)")
        db.executemany("INSERT INTO grid_empty VALUES (?, 'value')", ((i,) for i in range(502)))
        db.commit()
        frame = ops.open_table_for_qa(inst, "grid_empty")
        with step("stale_total_navigates_to_empty_offset"):
            A.wait_enabled(button(frame, "下一页"), 10, "已读首页且有下一页")
            db.execute("DELETE FROM grid_empty WHERE id >= 500")
            db.commit()
            A.click(button(frame, "下一页"))
            A.find_one(frame, role_in=("label",), name="本页无数据（offset 500）", timeout=12)
            header(frame, "value · TEXT")
        with step("filters_produce_distinct_empty_result"):
            A.click(button(frame, "筛选"))
            enter_filter(frame, "-1")
            A.click(button(frame, "应用"))
            A.find_one(frame, role_in=("label",), name="没有匹配的数据行", timeout=12)
            close_panel(frame)
            header(frame, "value · TEXT")


def cell_description(cell):
    label = A.find_one(cell, role_in=("label",))
    return label.get_description()


def open_value_editor(frame, name, *, editor_title="编辑 value", grid=None, use_f2=False,
                      activate=None):
    focused = []
    event = "object:state-changed:focused"
    listener = Atspi.EventListener.new(
        lambda change: focused.append(change.source) if change.detail1 else None
    )
    expect(listener.register(event), "订阅原生编辑弹层的输入焦点")
    context = GLib.MainContext.default()

    def focused_entry():
        while context.pending():
            context.iteration(False)
        return next((item for item in reversed(focused)
                     if A.role(item) in ("entry", "text") and "focused" in A.states(item)), None)

    try:
        node = row_cell(grid or frame, name)
        previous = None
        consecutive = 0

        def settled_hit_target():
            nonlocal previous, consecutive
            bounds = Atspi.Component.get_extents(node, Atspi.CoordType.WINDOW)
            current = (bounds.x, bounds.y, bounds.width, bounds.height)
            consecutive = consecutive + 1 if previous == current else 0
            previous = current
            return bounds.width > 0 and bounds.height > 0 and consecutive >= 2

        A.wait_until(settled_hit_target, 5, "编辑单元格的指针目标已就绪")
        if activate is not None:
            activate(node)
        else:
            A.mouse_click(node, count=1 if use_f2 else 2, vertical_fraction=0.8)
            if use_f2:
                A.press_keys("F2")
        field = A.wait_until(focused_entry, 8, "编辑输入框取得焦点")
    finally:
        listener.deregister(event)
    # The multiline editor wraps the native text view in a scroller. Locate
    # its semantic heading by walking the editor's ancestors.
    card = field.get_parent()
    while card and not A.query(card, role_in=("label",), name=editor_title, max_depth=2):
        card = card.get_parent()
    expect(card is not None, f"完整编辑器标题 {editor_title}")
    return card, field


def edit_value(frame, name, value, *, editor_title="编辑 value", grid=None):
    card, field = open_value_editor(frame, name, editor_title=editor_title, grid=grid)
    A.set_text(field, value)
    A.click(button(card, "应用"))


def test_special_values_and_virtualized_rebinding(ui_instance):
    """A09.10. data_page.grid.cell, data_page.grid.row_number, data_page.editor, data_page.detail."""
    inst = ui_instance("grid_values")
    with closing(sqlite3.connect(inst.db)) as db:
        db.execute("CREATE TABLE grid_values (id INTEGER PRIMARY KEY, value TEXT, qty INT, raw BLOB)")
        db.executemany("INSERT INTO grid_values VALUES (?,?,?,?)", [
            (1, None, 0, b"\x00\xFF"),
            (2, "", 2, None),
            (3, "NULL", 3, None),
            (4, "truncated-" + "z" * 70_000, 4, None),
            (5, "edit-me", 5, None),
        ])
        db.executemany("INSERT INTO grid_values VALUES (?, ?, 9, NULL)",
                       ((n, f"clean-{n}",) for n in range(6, 501)))
        db.commit()
    frame = ops.open_table_for_qa(inst, "grid_values")

    def row_with(value):
        return row_cell(frame, value).get_parent()

    with step("null_empty_literal_zero_blob_and_server_truncation"):
        null = A.find_one(row_with("0"), role_in=("table cell",), name="NULL")
        expect("SQL NULL" in cell_description(null), "SQL NULL 的可访问说明")
        empty = row_cell(frame, '""')
        expect("空字符串" in cell_description(empty), "空字符串的可访问说明")
        literal = A.find_one(row_with("3"), role_in=("table cell",), name="NULL")
        expect("TEXT" in cell_description(literal) and "SQL NULL" not in cell_description(literal),
               "文本 NULL 和 SQL NULL 保持区分")
        A.find_one(row_with("0"), role_in=("table cell",), name_contains="0x00 FF")
        before = rpc_count(inst)
        truncated = A.find_one(frame, role_in=("table cell",), name_contains="truncated-")
        expect("被截断" in cell_description(truncated), "真实服务端截断通过可访问说明显示")
        A.mouse_click(truncated, count=2, vertical_fraction=0.8)
        A.find_one(frame, role_in=("label",), name_contains="被服务端截断")
        expect(rpc_count(inst) == before, "截断保护零 RPC")
        # Move through the header to dismiss the truncated cell's native tooltip
        # before clicking the next row underneath it on X11.
        A.mouse_move(header(frame, "value · TEXT"))

    with step("detail_uses_the_same_null_and_truncation_guards"):
        A.mouse_click(row_cell(frame, "0"))
        A.click(button(frame, "只看选中行"))
        view = A.find_one(frame, role_in=("tree table",), name="字段 / 值视图", timeout=8)
        expect("SQL NULL" in cell_description(row_cell(view, "NULL")), "详情说明 SQL NULL")
        A.find_one(view, role_in=("table cell",), name_contains="0x00 FF")
        A.mouse_click(row_cell(view, "0"), count=2, vertical_fraction=0.8)
        editor = A.find_one(view, role_in=("entry", "text"), name="格内值", timeout=8)
        A.set_text(editor, "7")
        A.press_keys("Return")
        expect("尚未提交" in cell_description(row_cell(view, "7")), "详情数字格形成草稿")
        A.click(button(frame, "撤销最近一次更改"))
        expect("尚未提交" not in cell_description(row_cell(view, "0")), "详情同步撤销后的值")
        A.click(button(frame, "显示所有行"))
        A.wait_gone(lambda: A.query(frame, role_in=("tree table",), name="字段 / 值视图"),
                    8, "return to the grid")
        truncated = A.find_one(frame, role_in=("table cell",), name_contains="truncated-")
        A.mouse_click(truncated, vertical_fraction=0.8)
        A.click(button(frame, "只看选中行"))
        view = A.find_one(frame, role_in=("tree table",), name="字段 / 值视图", timeout=8)
        value = A.find_one(view, role_in=("table cell",), name_contains="truncated-", timeout=8)
        expect("被截断" in cell_description(value), "详情说明服务端截断")
        A.mouse_click(value, count=2, vertical_fraction=0.8)
        A.find_one(frame, role_in=("label",), name_contains="被服务端截断", timeout=8)
        A.click(button(frame, "显示所有行"))
        A.wait_gone(lambda: A.query(frame, role_in=("tree table",), name="字段 / 值视图"),
                    8, "return to the grid")
        expect(rpc_count(inst) == before, "special-value detail round trip is entirely local")

    with step("dirty_and_pending_delete_survive_virtual_rebind"):
        edit_value(frame, "edit-me", "edited-locally")
        row_cell(frame, "●5")
        edited = row_cell(frame, "edited-locally")
        expect("尚未提交" in cell_description(edited), "脏格说明")
        A.mouse_click(edited)
        expect("尚未提交" in cell_description(row_cell(frame, "edited-locally")),
               "选中后仍保留脏格说明")
        A.mouse_click(row_cell(frame, "2"))
        A.click(A.find_one(frame, role_in=("button",), name_contains="删除选中行"))
        pending = row_cell(frame, "×2")
        expect("已标记删除" in cell_description(pending), "标删说明")
        A.click(button(frame, "只看选中行"))
        view = A.find_one(frame, role_in=("tree table",), name="字段 / 值视图", timeout=8)
        empty = row_cell(view, '""')
        expect("空字符串" in cell_description(empty), "详情区分空字符串与 NULL")
        A.mouse_click(empty, count=2, vertical_fraction=0.8)
        A.find_one(frame, role_in=("label",), name_contains="撤销删除后才能编辑", timeout=8)
        A.click(button(frame, "显示所有行"))
        A.wait_gone(lambda: A.query(frame, role_in=("tree table",), name="字段 / 值视图"),
                    8, "return to the grid without discarding drafts")
        A.mouse_scroll(header(frame, "value · TEXT"), 245)
        clean = row_cell(frame, "clean-499")
        expect("尚未提交" not in cell_description(clean) and "被截断" not in cell_description(clean),
               "虚拟化重绑后普通格无旧脏标或截断提示")
        expect(not A.query(frame, role_in=("table cell",), name="●5"),
               "滚动后早期数据行未常驻工厂")
        A.mouse_scroll(header(frame, "value · TEXT"), -245)
        expect("尚未提交" in cell_description(row_cell(frame, "edited-locally")),
               "滚回后正确恢复原行脏格说明")
        expect("已标记删除" in cell_description(row_cell(frame, "×2")), "滚回后恢复标删")
        expect(rpc_count(inst) == before, "本地编辑、标删和滚动零 RPC")
        with closing(sqlite3.connect(inst.db)) as db:
            expect(db.execute("SELECT id,value FROM grid_values WHERE id IN (2,5)").fetchall()
                   == [(2, ""), (5, "edit-me")], "未提交操作保留原数据库值")

    with step("missing_row_reported_by_real_database"):
        ops.discard_table_drafts(inst, frame)
        row_cell(frame, "edit-me")
        edit_value(frame, "edit-me", "no-longer-present")
        with closing(sqlite3.connect(inst.db)) as db:
            db.execute("DELETE FROM grid_values WHERE id=5")
            db.commit()
        row_cell(frame, "●5")
        apply = button(frame, "应用更改")
        A.wait_enabled(apply, 8, "可提交当前行的变更")
        A.click(apply)
        missing = row_cell(frame, "!5")
        expect("已删除" in cell_description(missing) and "标记删除" not in cell_description(missing),
               "服务端已不存在与本地标删使用不同标记和说明")
        A.mouse_click(row_cell(frame, "no-longer-present"), count=2, vertical_fraction=0.8)
        A.find_one(frame, role_in=("label",), name="该行已删除", timeout=8)
