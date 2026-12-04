"""S14 clipboard and native context menus through the isolated X11 session."""

from contextlib import closing, contextmanager
import re
import select
import signal
import sqlite3
import subprocess
import sys

import pytest

import adapter as A
import ops
from ops import expect, step
from test_14_inspector_no_cache import _clipboard_text
from test_21_data_page_top_toolbar import button
from test_22_data_page_grid import close_panel, row_cell, rpc_count
from test_23_data_page_selection import cell_selected, selected_count, table_grid

pytestmark = pytest.mark.sql

OWNER = """
import sys
import gi
gi.require_version("Gdk", "4.0")
gi.require_version("Gtk", "4.0")
from gi.repository import Gdk, GLib, Gtk
Gtk.init()
provider = Gdk.ContentProvider.new_for_bytes("text/plain;charset=utf-8",
                                            GLib.Bytes.new(sys.stdin.buffer.read()))
display = Gdk.Display.get_default()
display.get_clipboard().set_content(provider)
display.sync()
print("ready", flush=True)
GLib.MainLoop().run()
"""


@contextmanager
def clipboard_text(text, *, stalled=False):
    """Offer text as an independent GTK client on the runner's private display."""
    with A._xtest_display(), subprocess.Popen(
        [sys.executable, "-c", OWNER], stdin=subprocess.PIPE, stdout=subprocess.PIPE
    ) as owner:
        try:
            owner.stdin.write(text.encode("utf-8"))
            owner.stdin.close()
            expect(bool(select.select([owner.stdout], [], [], 5)[0]), "剪贴板提供方就绪")
            expect(owner.stdout.readline() == b"ready\n", "独立 GTK 客户端拥有剪贴板")
            if stalled:
                owner.send_signal(signal.SIGSTOP)
            yield
        finally:
            if stalled:
                owner.send_signal(signal.SIGCONT)
            owner.terminate()
            owner.wait(timeout=5)


ROWS = [(1001, "a1", "h1", 11), (1002, "a2", "h2", 22), (1003, "a3", "h3", 33)]


def fixture(ui_instance):
    inst = ui_instance("table_clipboard")
    with closing(sqlite3.connect(inst.db)) as db:
        db.execute("CREATE TABLE cells (id INTEGER PRIMARY KEY, a TEXT, hidden TEXT, qty INTEGER NOT NULL)")
        db.executemany("INSERT INTO cells VALUES (?,?,?,?)", ROWS)
        db.execute("CREATE TABLE read_cells AS SELECT * FROM cells")
        db.commit()
    return inst, ops.open_table_for_qa(inst, "cells")


def hide_column(frame, field="hidden", other="a"):
    A.mouse_click(button(frame, "列显隐"))
    search = A.find_one(frame, role_in=("text", "entry", "search box"), name="搜索字段", timeout=5)
    A.set_text(search, field)
    A.wait_until(lambda: not any("showing" in A.states(check)
                                  for check in A.query(frame, role_in=("check box",), name=other)),
                 5, "列搜索完成")
    check = A.find_one(frame, role_in=("check box",), name=field, timeout=5)
    panel = button(frame, "关闭面板")
    while panel is not None and not A.query(panel, role_in=("check box",), name=field):
        panel = panel.get_parent()
    expect(panel is not None, "定位列显隐弹层语义容器")

    def focused():
        return next((node for node in A.walk(panel) if "focused" in A.states(node)), None)

    for _ in range(6):
        if "focused" in A.states(check):
            break
        previous = focused()
        A.press_keys("Tab")
        A.wait_until(lambda: focused() != previous, 3, "列面板焦点前进")
    expect("focused" in A.states(check), "键盘聚焦唯一筛选到的列")
    A.press_keys("space")
    A.wait_until(lambda: "checked" not in A.states(check), 5, "仅隐藏目标字段")
    close_panel(frame)


def clipboard_raw():
    """Read the offered UTF-8 MIME bytes directly, including embedded CR."""
    import gi
    gi.require_version("Gdk", "4.0")
    gi.require_version("Gtk", "4.0")
    from gi.repository import Gdk, Gio, GLib, Gtk

    with A._xtest_display():
        expect(Gtk.init_check(), "initialize isolated clipboard reader")
        clipboard = Gdk.Display.get_default().get_clipboard()
        loop = GLib.MainLoop()
        cancel = Gio.Cancellable()
        data = bytearray()
        errors = []

        def chunk(stream, result):
            try:
                part = stream.read_bytes_finish(result).get_data()
                if part:
                    data.extend(part)
                    stream.read_bytes_async(16384, 0, cancel, chunk)
                else:
                    loop.quit()
            except GLib.Error as error:
                errors.append(str(error))
                loop.quit()

        def ready(source, result):
            try:
                stream, _ = source.read_finish(result)
                stream.read_bytes_async(16384, 0, cancel, chunk)
            except GLib.Error as error:
                errors.append(str(error))
                loop.quit()

        def timeout(*_):
            errors.append("no clipboard response")
            cancel.cancel()
            loop.quit()
            return GLib.SOURCE_REMOVE

        source = GLib.timeout_source_new(5000)
        source.set_callback(timeout)
        source.attach()
        try:
            clipboard.read_async(["text/plain;charset=utf-8"], 0, cancel, ready)
            loop.run()
            expect(not errors, "raw clipboard bytes received", errors)
            return data.decode("utf-8")
        finally:
            source.destroy()


def select_cell(frame, value):
    cell = lambda: row_cell(frame, value)
    ops.click_tree_until(cell, lambda: cell_selected(cell()), what="所指数据格被选中")


def menu_item(frame, name):
    return A.wait_until(
        lambda: next((item for item in A.query(frame, role_in=("menu item",), name=name)
                      if "showing" in A.states(item)), None),
        5, f"可见菜单项 {name}",
    )


def current_preview(frame):
    app = frame.get_application()
    return A.find_window(app, "粘贴预览") or A.find_dialog(app, "粘贴预览")


def preview(frame):
    return A.wait_until(lambda: current_preview(frame), 8, "粘贴预览窗口")


def wait_preview_closed(frame):
    A.wait_gone(lambda: current_preview(frame), 5, "关闭粘贴预览")


def status(frame, text):
    return A.find_one(frame, role_in=("label",), name_contains=text, timeout=8)


def table_rpcs(inst):
    return tuple(method for method in re.findall(r"\[qa\.rpc\] dispatch ([A-Za-z]+)", inst.log_text())
                 if method not in ("GetColumns", "GetPrimaryKey", "ListNodes", "GetDdl"))


def no_writes(inst, before, *, switched_tabs=False):
    current = table_rpcs(inst) if switched_tabs else rpc_count(inst)
    expect(current == before, "本地操作无表业务 RPC", current)
    with closing(sqlite3.connect(inst.db)) as db:
        expect(db.execute("SELECT * FROM cells ORDER BY id").fetchall() == ROWS, "独立 SQLite 回读未写库")


def test_visible_mapping_preview_atomic_undo(ui_instance):
    """A08.C2/C4–C7. data_page.paste_preview, data_page.paste_preview.stage,
    data_page.paste_preview.cancel, data_page.grid, data_page.cell_menu.paste,
    status_bar.row1.ops.undo (A09.3)."""
    inst, frame = fixture(ui_instance)
    hide_column(frame)
    before = rpc_count(inst)
    with step("single_value_stages_immediately"):
        with clipboard_text("single"):
            A.mouse_click(row_cell(frame, "a1"), button=3)
            A.click(menu_item(frame, "粘贴"))
            row_cell(frame, "single")
        A.press_keys("Control_L", "z")
        row_cell(frame, "a1")
    with step("visible_columns_preview_cancel_and_one_undo"):
        with clipboard_text("new-a\t101\r\nnew-b\t102"):
            A.press_keys("Control_L", "v")
            dialog = preview(frame)
            values = A.find_one(dialog, name="目标列及新旧值")
            expect('qty: "11" → "101"' in A.text_value(values), "预览列名和实际新旧值")
            A.click(button(dialog, "取消"))
        wait_preview_closed(frame)
        select_cell(frame, "a1")
        with clipboard_text("new-a\t101\r\nnew-b\t102"):
            A.press_keys("Control_L", "v")
            A.click(button(preview(frame), "暂存"))
            wait_preview_closed(frame)
            for value in ("new-a", "101", "new-b", "102"):
                row_cell(frame, value)
        A.wait_until(lambda: "focused" in A.states(row_cell(frame, "new-a").get_parent()),
                     5, "预览暂存后键盘焦点回到所选网格行")
        A.press_keys("Control_L", "z")
        for value in ("a1", "11", "a2", "22"):
            row_cell(frame, value)
        select_cell(frame, "a1")
        with clipboard_text("button-a\t301\nbutton-b\t302"):
            A.press_keys("Control_L", "v")
            A.click(button(preview(frame), "暂存"))
            wait_preview_closed(frame)
            row_cell(frame, "button-a")
            row_cell(frame, "button-b")
        A.click(button(frame, "撤销最近一次更改"))
        for value in ("a1", "11", "a2", "22"):
            row_cell(frame, value)
    with step("invalid_last_cell_leaves_whole_batch_unchanged"):
        select_cell(frame, "a1")
        with clipboard_text("changed\t101\nchanged-too\tnot-an-integer"):
            A.press_keys("Control_L", "v")
            status(frame, "，qty：")
        for value in ("a1", "11", "a2", "22"):
            row_cell(frame, value)
        no_writes(inst, before)
    with step("marked_delete_and_insert_placeholder_keep_existing_draft"):
        A.mouse_click(row_cell(frame, "2"), button=3)
        A.click(menu_item(frame, "删除行"))
        row_cell(frame, "×2")
        select_cell(frame, "a1")
        with clipboard_text("new-a\nnew-b"):
            A.press_keys("Control_L", "v")
            status(frame, "第 2 行，a：")
        row_cell(frame, "a1")
        row_cell(frame, "×2")
        A.press_keys("Control_L", "z")
        row_cell(frame, "2")

        A.window_action(frame, "win.add-row")
        def omitted_field():
            row = row_cell(frame, "+").get_parent()
            return A.find_one(row, role_in=("table cell",), name="省略 → 数据库决定")

        ops.click_tree_until(omitted_field,
                             lambda: A.query(frame, role_in=("menu",), name="单元格菜单"),
                             button=3, what="新增草稿格菜单")
        expect("sensitive" not in A.states(menu_item(frame, "粘贴")), "新增省略字段拒绝粘贴")
        A.press_keys("Escape")
        row_cell(frame, "+")
        row_cell(frame, "a3")
        no_writes(inst, before)


def test_real_right_click_and_complete_copy(ui_instance):
    """A08.C1/C3/C8–C11. data_page.grid.cell, data_page.grid.row_number,
    data_page.cell_menu, data_page.cell_menu.copy, data_page.row_menu,
    data_page.row_menu.copy, data_page.row_menu.copy_insert, data_page.row_menu.delete,
    data_page.detail, data_page.filter_panel."""
    inst, frame = fixture(ui_instance)
    before = rpc_count(inst)
    with step("unselected_cell_replaces_range_and_selected_cell_preserves_it"):
        A.mouse_click(row_cell(frame, "a1"))
        A.mouse_click(row_cell(frame, "a2"), modifiers=("Shift_L",))
        A.mouse_click(row_cell(frame, "a1"), button=3)
        selected_count(frame, 2)
        expect("sensitive" not in A.states(menu_item(frame, "编辑单元格")), "多格禁用单格编辑")
        A.click(menu_item(frame, "复制"))
        expect(_clipboard_text() == "a1\na2", "真实剪贴板的矩形 TSV")
        A.mouse_click(row_cell(frame, "a3"), button=3)
        selected_count(frame, 1)
        A.click(menu_item(frame, "按值筛选"))
        A.find_one(frame, role_in=("text",), name_contains="值", timeout=5)
        close_panel(frame)
    with step("row_menu_includes_hidden_values_and_reverts_delete_locally"):
        hide_column(frame)
        A.mouse_click(row_cell(frame, "1"), button=3)
        selected_count(frame, 1, rows=True)
        menu = A.find_one(frame, role_in=("menu",), name="数据行菜单")
        copy_rows = menu_item(menu, "复制行")
        copy_insert = menu_item(menu, "复制为 INSERT")
        print(f"{A.nm(menu)} → {A.nm(copy_rows)} / {A.nm(copy_insert)}")
        A.click(copy_rows)
        expect(_clipboard_text() == "1001\ta1\th1\t11", "行 TSV 包含隐藏列")
        A.mouse_click(row_cell(frame, "1"), button=3)
        menu = A.find_one(frame, role_in=("menu",), name="数据行菜单")
        A.click(menu_item(menu, "复制为 INSERT"))
        copied = _clipboard_text()
        expect("hidden" in copied and "h1" in copied, "INSERT 包含隐藏字段与值")
        A.mouse_click(row_cell(frame, "1"), button=3)
        A.click(menu_item(frame, "删除行"))
        A.mouse_click(row_cell(frame, "×1"), button=3)
        A.click(menu_item(frame, "还原更改"))
        row_cell(frame, "1")
        no_writes(inst, before)


def test_tsv_special_values_round_trip(ui_instance):
    """A08.C1/C2/C6. data_page.grid.cell, data_page.paste_preview, data_page.cell_menu."""
    inst = ui_instance("tsv_round_trip")
    special = (1, "source", None, r"\N", "", "NULL", 'tab\tcr\rlf\n"中', "end")
    destination = (2, "destination", "b2", "c2", "d2", "e2", "f2", "g2")
    with closing(sqlite3.connect(inst.db)) as db:
        db.execute("CREATE TABLE special (id INTEGER PRIMARY KEY, a TEXT, b TEXT, c TEXT, d TEXT, e TEXT, f TEXT, g TEXT)")
        db.executemany("INSERT INTO special VALUES (?,?,?,?,?,?,?,?)", [special, destination])
        db.commit()
    frame = ops.open_table_for_qa(inst, "special")
    before = rpc_count(inst)
    with step("copy_loaded_special_values_and_paste_through_native_clipboard"):
        A.mouse_click(row_cell(frame, "source"))
        A.mouse_click(row_cell(frame, "end"), modifiers=("Shift_L",))
        selected_count(frame, 7)
        A.press_keys("Control_L", "c")
        A.wait_until(lambda: "[qa.clipboard] copy" in inst.log_text(), 5, "网格快捷键完成复制")
        expected = 'source\t\\N\t"\\N"\t""\tNULL\t"tab\tcr\rlf\n""中"\tend'
        copied = clipboard_raw()
        expect(copied == expected, "复制保留 NULL、字面标记、空串、引号和换行", repr(copied))
        A.mouse_click(row_cell(frame, "destination"))
        A.press_keys("Control_L", "v")
        dialog = preview(frame)
        status(dialog, r"未加引号的 \N")
        A.click(button(dialog, "暂存"))
        row_cell(frame, "●2")
        A.mouse_click(row_cell(frame, "●2"))
        selected_count(frame, 1, rows=True)
        A.press_keys("Control_L", "c")
        A.wait_until(lambda: inst.log_text().count("[qa.clipboard] copy") == 2, 5, "整行复制完成")
        copied = clipboard_raw()
        expect(copied == "2\t" + expected, "粘贴后的真实整行复制逐字节往返", repr(copied))
        A.press_keys("Control_L", "z")
        row_cell(frame, "destination")
    with step("external_crlf_trailing_empty_and_explicit_single_null"):
        A.mouse_click(row_cell(frame, "f2"))
        with clipboard_text('value\t\r\n'):
            A.press_keys("Control_L", "v")
            A.click(button(preview(frame), "暂存"))
        A.mouse_click(row_cell(frame, "●2"))
        selected_count(frame, 1, rows=True)
        A.press_keys("Control_L", "c")
        A.wait_until(lambda: inst.log_text().count("[qa.clipboard] copy") == 3, 5, "第三次真实剪贴板写入")
        copied = clipboard_raw()
        expect(copied == '2\tdestination\tb2\tc2\td2\te2\tvalue\t""',
               "CRLF 记录末尾的空字段保留", repr(copied))
        A.press_keys("Control_L", "z")
        select_cell(frame, "b2")
        with clipboard_text(r"\N"):
            A.press_keys("Control_L", "v")
            dialog = preview(frame)
            status(dialog, "SQL NULL")
            A.click(button(dialog, "取消"))
        row_cell(frame, "b2")
    with step("malformed_and_ragged_paste"):
        wait_preview_closed(frame)
        select_cell(frame, "b2")
        for value, error in [('"bad', "有效的 UTF-8 TSV"), ("a\tb\nc", "字段数必须相同")]:
            with clipboard_text(value):
                A.press_keys("Control_L", "v")
                status(frame, error)
    expect(rpc_count(inst) == before, "真实剪贴板往返无 RPC")
    with closing(sqlite3.connect(inst.db)) as db:
        expect(db.execute("SELECT * FROM special ORDER BY id").fetchall() == [special, destination],
               "特殊值往返及撤销无数据库写入")


def test_rectangles_limits_and_stale_preview(ui_instance):
    """A08.C3–C7. data_page.grid, data_page.paste_preview, data_page.cell_menu."""
    inst, frame = fixture(ui_instance)
    before = rpc_count(inst)
    cell = lambda name: row_cell(frame, name)
    with step("noncontiguous_rows_and_strict_rectangle"):
        A.mouse_click(cell("a1"))
        A.mouse_click(cell("h1"), modifiers=("Shift_L",))
        with clipboard_text("one"):
            A.press_keys("Control_L", "v")
            status(frame, "必须与矩形选区")
        A.mouse_click(cell("a1"))
        A.mouse_click(cell("11"), modifiers=("Control_L",))
        with clipboard_text("unchanged clipboard"):
            A.press_keys("Control_L", "c")
            status(frame, "连续的矩形")
            expect(_clipboard_text() == "unchanged clipboard", "拒绝复制保留已有剪贴板")
            A.press_keys("Control_L", "v")
            status(frame, "连续的矩形")
        A.mouse_click(cell("1"))
        A.press_keys("Control_L", "v")
        status(frame, "请选择要粘贴的单元格")
    with step("end_of_page_and_resources"):
        A.mouse_click(cell("a3"))
        with clipboard_text("a\nb"):
            A.press_keys("Control_L", "v")
            status(frame, "超出当前页")
        A.mouse_click(cell("a1"))
        for payload, error in [
            ("x" * (64 * 1024 + 1), "64 KiB"),
            ("x" * (1024 * 1024 + 1), "1 MiB"),
            ("x\n" * 501, "500 行"),
            ("\t" * 128, "128 列"),
            (("\t" * 127 + "\n") * 33, "4096 个单元格"),
        ]:
            reads = inst.log_text().count("[qa.clipboard] read")
            with clipboard_text(payload):
                A.press_keys("Control_L", "v")
                A.wait_until(lambda: inst.log_text().count("[qa.clipboard] read") > reads, 5, "超限数据的真实读取")
                status(frame, error)
    with step("page_refresh_makes_preview_stale"):
        A.mouse_click(cell("a2"))
        with clipboard_text("one\ttwo"):
            A.press_keys("Control_L", "v")
            dialog = preview(frame)
        A.window_action(frame, "win.refresh-table")
        A.wait_until(lambda: rpc_count(inst) > before, 8, "刷新派发表读取")
        selected_count(frame, 0)
        cell("a2")
        before = rpc_count(inst)
        A.click(button(dialog, "暂存"))
        status(frame, "操作目标已变化")
        cell("a2")
    with step("read_timeout_and_selection_cancels_pending_read"):
        A.mouse_click(cell("a1"))
        with clipboard_text("stalled", stalled=True):
            A.press_keys("Control_L", "v")
            status(frame, "读取剪贴板超时")
        with clipboard_text("stalled", stalled=True):
            A.press_keys("Control_L", "v")
            A.press_keys("Down")
            status(frame, "操作目标已变化")
        cell("a1")
        cell("a2")
        no_writes(inst, before)


def test_read_only_and_preview_isolated_by_tab(ui_instance):
    """A08.C5/C7/C10. data_page.row_menu, data_page.row_menu.details, data_page.detail,
    data_page.paste_preview, data_page.cell_menu, data_page.banner, data_page.badges."""
    from test_15_refresh_regressions import _browse_tables
    from test_19_workspace_tabs import expect_active

    def read_only_hint(menu_name):
        menu = A.find_one(frame, role_in=("menu",), name=menu_name, timeout=5)
        items = [A.nm(item) for item in A.query(menu, role_in=("menu item",))
                 if "showing" in A.states(item)]
        reasons = [item for item in items if "该表没有主键" in item]
        expect(reasons == ["只读：该表没有主键"], "菜单只显示一次简明的只读原因", reasons)
        status(frame, "无法稳定定位行")

    inst, frame = fixture(ui_instance)
    _browse_tables(frame)
    objects = A.find_one(frame, role_in=("grouping",), name="Objects", timeout=10)
    other = A.find_one(objects, role_in=("label",), name="read_cells", timeout=10)
    A.mouse_click(other, count=2)
    expect_active(frame, "read_cells @")
    row_cell(frame, "a1")
    data = A.find_one(frame, role_in=("panel",), name="read_cells", timeout=10)
    chip = A.find_one(data, role_in=("label",), name="只读", timeout=8)
    assert "无法稳定定位行" in A.description(chip)
    assert not A.query(data, role_in=("grouping",), name_contains="只读：")
    before = rpc_count(inst)
    with step("readonly_copies_and_opens_details"):
        A.mouse_click(row_cell(frame, "1"), button=3)
        expect("sensitive" not in A.states(menu_item(frame, "删除行")), "只读行禁用删除")
        read_only_hint("数据行菜单")
        A.click(menu_item(frame, "行详情"))
        A.find_one(frame, role_in=("tree table",), name="字段 / 值视图")
        A.click(A.find_one(frame, role_in=("toggle button",), name_contains="显示所有行"))
        A.wait_gone(lambda: [view for view in A.query(frame, role_in=("tree table",), name="字段 / 值视图")
                             if "showing" in A.states(view)], 5, "详情回到网格")
        A.mouse_move(row_cell(frame, "1"))
        ops.click_tree_until(lambda: row_cell(frame, "a1"),
                             lambda: A.query(frame, role_in=("menu",), name="单元格菜单"),
                             button=3, what="只读数据格菜单")
        expect("sensitive" not in A.states(menu_item(frame, "粘贴")), "只读格禁用粘贴")
        read_only_hint("单元格菜单")
        A.click(menu_item(frame, "复制"))
        expect(_clipboard_text() == "a1", "只读格仍可复制")
    with step("preview_stays_bound_to_original_tab"):
        expect(rpc_count(inst) == before, "只读本地菜单零 RPC")
        before = table_rpcs(inst)
        A.press_keys("Alt_L", "2")
        expect_active(frame, "cells @")
        A.mouse_click(row_cell(frame, "a1"))
        with clipboard_text("one\ttwo"):
            A.press_keys("Control_L", "v")
            dialog = preview(frame)
        A.window_action(frame, "win.tab-3")
        expect_active(frame, "read_cells @")
        A.click(button(dialog, "暂存"))
        row_cell(frame, "a1")
        wait_preview_closed(frame)
        A.window_action(frame, "win.tab-2")
        expect_active(frame, "cells @")
        status(frame, "操作目标已变化")
        row_cell(frame, "a1")
        no_writes(inst, before, switched_tabs=True)


def test_cell_menu_drafts_native_editors_and_blank_hit(ui_instance):
    """A08.C5/C8/C9/C11. data_page.cell_menu.edit, data_page.cell_menu.open_editor,
    data_page.cell_menu.set_null, data_page.cell_menu.filter, data_page.cell_menu.revert,
    data_page.cell_menu.paste, data_page.row_menu.revert."""
    from test_22_data_page_grid import open_value_editor
    from test_24_data_page_editing import entry

    inst, frame = fixture(ui_instance)
    before = rpc_count(inst)
    with step("keyboard_menu_and_real_blank_hit_keep_selection"):
        select_cell(frame, "a1")
        A.press_keys("Shift_L", "F10")
        A.find_one(frame, role_in=("menu",), name="单元格菜单", timeout=5)
        A.press_keys("Escape")
        A.wait_gone(lambda: A.query(frame, role_in=("menu",), name="单元格菜单"), 5, "Esc 关闭菜单")
        A.mouse_click(table_grid(frame), button=3, vertical_fraction=0.9)
        selected_count(frame, 1)
        expect(not A.query(frame, role_in=("menu",), name="单元格菜单"), "网格下方空白不弹菜单")

    with step("explicit_null_filter_and_cell_revert_use_local_deltas"):
        A.mouse_click(row_cell(frame, "a1"), button=3)
        A.click(menu_item(frame, "设为 NULL"))
        null = row_cell(frame, "NULL")
        A.mouse_click(null, button=3)
        A.click(menu_item(frame, "按值筛选"))
        status(frame, "IS NULL")
        close_panel(frame)
        ops.click_tree_until(lambda: row_cell(frame, "NULL"),
                             lambda: A.query(frame, role_in=("menu item",), name="还原单元格"),
                             button=3, what="NULL 单元格的原生菜单")
        A.click(menu_item(frame, "还原单元格"))
        row_cell(frame, "a1")
        A.mouse_click(row_cell(frame, "11"), button=3)
        expect("sensitive" not in A.states(menu_item(frame, "设为 NULL")), "NOT NULL 列禁用设置 NULL")
        A.click(menu_item(frame, "编辑单元格"))
        numeric = entry(frame)
        expect(A.text_value(numeric) == "11", "菜单使用与 F2 相同的原生格内编辑")
        A.press_keys("Escape")
        A.wait_gone(lambda: A.query(frame, name="格内值"), 5, "退出格内编辑")
        def open_from_menu(node):
            A.mouse_click(node, button=3)
            A.click(menu_item(frame, "打开编辑器"))

        _, full = open_value_editor(frame, "11", editor_title="编辑 qty", activate=open_from_menu)
        expect(A.text_value(full) == "11", "完整编辑器打开正确的值")
        A.press_keys("Escape")
        row_cell(frame, "11")

    with step("row_range_revert_is_one_undo_and_never_updates_db"):
        A.mouse_click(row_cell(frame, "1"))
        A.mouse_click(row_cell(frame, "2"), modifiers=("Shift_L",))
        A.mouse_click(row_cell(frame, "1"), button=3)
        selected_count(frame, 2, rows=True)
        A.click(menu_item(frame, "删除行"))
        row_cell(frame, "×1")
        row_cell(frame, "×2")
        A.mouse_click(row_cell(frame, "×1"), button=3)
        A.click(menu_item(frame, "还原更改"))
        row_cell(frame, "1")
        row_cell(frame, "2")
        A.press_keys("Control_L", "z")
        row_cell(frame, "×1")
        row_cell(frame, "×2")
        A.press_keys("Control_L", "z")
        row_cell(frame, "1")
        row_cell(frame, "2")
        no_writes(inst, before)


def test_copy_budget_and_truncated_target(ui_instance):
    """A08.C3/C5/C7. data_page.row_menu.copy, data_page.row_menu.copy_insert,
    data_page.cell_menu.copy, data_page.cell_menu.paste."""
    from test_22_data_page_grid import cell_description, header

    inst = ui_instance("clipboard_budget")
    with closing(sqlite3.connect(inst.db)) as db:
        db.execute("CREATE TABLE clip_budget (id INTEGER PRIMARY KEY, val TEXT)")
        db.executemany("INSERT INTO clip_budget VALUES (?,?)",
                       [(n, f"large-{n}-" + "x" * 63_000) for n in range(100, 117)])
        db.execute("INSERT INTO clip_budget VALUES (?,?)", (117, "truncated-" + "z" * 70_000))
        db.commit()
    frame = ops.open_table_for_qa(inst, "clip_budget")
    before = rpc_count(inst)
    with step("oversize_write_refuses_and_keeps_old_clipboard"):
        # Select the first 17 rows, each available in full, for >1 MiB.
        A.mouse_click(row_cell(frame, "1"))
        A.mouse_click(row_cell(frame, "17"), modifiers=("Shift_L",))
        selected_count(frame, 17, rows=True)
        with clipboard_text("sentinel"):
            A.press_keys("Control_L", "c")
            status(frame, "1 MiB")
            expect(_clipboard_text() == "sentinel", "写入超限保留原剪贴板")
    with step("real_truncated_value_refuses_exact_copy_insert_and_paste"):
        truncated = A.find_one(frame, role_in=("table cell",), name_contains="truncated-", timeout=5)
        expect("被截断" in cell_description(truncated), "服务端确实标记值被截断")
        A.mouse_move(header(frame, "val · TEXT"))
        A.mouse_click(truncated, button=3, vertical_fraction=0.8)
        expect("sensitive" not in A.states(menu_item(frame, "复制")), "截断格禁用复制")
        expect("sensitive" not in A.states(menu_item(frame, "粘贴")), "截断格禁用粘贴")
        A.press_keys("Escape")
        A.wait_gone(lambda: A.query(frame, role_in=("menu",), name="单元格菜单"), 5, "退出单元格菜单")
        A.mouse_click(row_cell(frame, "18"), button=3)
        expect("sensitive" not in A.states(menu_item(frame, "复制行")), "含截断列时拒绝整行 TSV")
        expect("sensitive" not in A.states(menu_item(frame, "复制为 INSERT")), "截断值拒绝合成 INSERT")
        expect(rpc_count(inst) == before, "预算和截断拒绝没有发送 RPC")
