"""Phase 4 global status through native input, AT-SPI and disposable SQLite."""

import shutil
import subprocess

import pytest

import adapter as A
import ops
from ops import expect, step
from test_03_sql import _select_sql
from test_10_layout import client_size, group, resize
from test_26_data_page_bottom_toolbar import click_bottom
from test_28_sql_workspace_layout import TIERS, _paused_backend, _rpc
from test_32_sql_execution_range import REFUSED, _current

pytestmark = pytest.mark.sql

QUERY = "最近派发的 SQL"
BROWSE = "取数 SQL 摘要"


def status(frame):
    return group(frame, "全局状态栏")


def summary_button(frame):
    return A.find_one(status(frame), role_in=("button",), name_contains="SQL:", timeout=12)


def open_summary(frame, title, *, mouse=False):
    button = summary_button(frame)
    if mouse:
        click_bottom(button)
    else:
        A.click(button)
    popup = A.find_one(frame, role_in=("grouping",), name=title, timeout=8)
    text = A.find_one(popup, role_in=("text",), name="SQL 原文", timeout=8)
    expect("editable" not in A.states(text), "弹层中 SQL 原文只读")
    return popup, A.text_value(text)


def close_summary(frame, popup, title, *, method="button"):
    if method == "button":
        A.click(A.find_one(popup, role_in=("button",), name="关闭"))
    elif method == "escape":
        A.press_keys("Escape")
    else:
        A.mouse_click(group(frame, "导航"))
    A.wait_gone(lambda: A.query(frame, role_in=("grouping",), name=title), 8, "SQL 弹层关闭")


def expect_clipboard(expected):
    def read():
        completed = subprocess.run(
            ["xclip", "-selection", "clipboard", "-out"],
            capture_output=True, text=True, timeout=3,
        )
        return completed.returncode == 0 and completed.stdout == expected
    A.wait_until(read, 8, "剪贴板与 SQL 原文逐字相同")


def test_dispatched_sql_and_read_only_popover(ui_instance):
    """status_bar.row2.sql. G17.03, G17.06–13, G17.16."""
    inst = ui_instance("phase4_dispatched_sql").start(autoconnect=True)
    frame = inst.wait_autoconnected()
    page = ops.open_sql_page(frame)
    first = "SELECT 'phase4-first';\n"
    selected = "SELECT 'phase4-选区😀';"
    script = first + selected + "\n-- " + "long comment " * 90
    with step("full_script_exact_copy_and_draft_isolation"):
        expect(not ops.sql_summary(frame), "未派发时无摘要")
        ops.write_sql(page, script)
        ops.execute_sql(page)
        ops.wait_query_done(page)
        before = _rpc(inst)
        ops.write_sql(page, "SELECT 'draft only';")
        popup, actual = open_summary(frame, QUERY)
        expect(actual == script, "全文派发快照含第二语句及尾部，后续草稿未覆盖")
        close_summary(frame, popup, QUERY, method="escape")
        expect(_rpc(inst) == before, "查看、复制、关闭不发 RPC")

    with step("smart_selection_and_outside_dismissal"):
        editor = ops.write_sql(page, first + selected)
        _select_sql(editor, len(first), len(first + selected))
        smart = A.find_one(page, role_in=("button",), name="执行选区")
        A.wait_enabled(smart, 10)
        A.mouse_click(smart)
        A.find_one(page, role_in=("table cell",), name="phase4-选区😀", timeout=15)
        popup, actual = open_summary(frame, QUERY)
        expect(actual == selected, "智能执行记录精确选区")
        close_summary(frame, popup, QUERY, method="outside")

    with step("current_statement_dispatch"):
        A.wait_enabled(smart, 10)
        _current(page, first + selected, first.index("phase4"))
        A.find_one(page, role_in=("table cell",), name="phase4-first", timeout=15)
        popup, actual = open_summary(frame, QUERY)
        expect(actual == first.rstrip("\n"), "当前语句保持实际派发原文")
        close_summary(frame, popup, QUERY)

    with step("predispatch_rejection_preserves_snapshot"):
        run = A.find_one(page, role_in=("button",), name="执行全文")
        A.wait_enabled(run, 10)
        before = _rpc(inst).count("Execute")
        _current(page, "SELECT 'unclosed", 4)
        A.find_one(page, name=REFUSED, timeout=10)
        expect(_rpc(inst).count("Execute") == before, "拒绝未派发 Execute")
        popup, actual = open_summary(frame, QUERY)
        expect(actual == first.rstrip("\n"), "派发前拒绝保留上一条 SQL")
        A.window_action(frame, "win.tab-1")
        A.wait_gone(lambda: A.query(frame, role_in=("grouping",), name=QUERY), 8, "切标签关闭弹层")
        expect(not ops.sql_summary(frame), "Objects 无 SQL 摘要")
        A.window_action(frame, "win.tab-2")

    with step("failed_dispatch_still_shows_sql_beside_existing_error"):
        failed = "SELECT * FROM phase4_missing;"
        ops.write_sql(page, failed)
        ops.execute_sql(page)
        A.wait_until(lambda: any("失败" in label or "错误" in label for label in ops.labels(page)),
                     15, "查询页显示实际失败")
        popup, actual = open_summary(frame, QUERY)
        expect(actual == failed and not ops.data_rows(page), "派发快照与结果分别呈现")
        close_summary(frame, popup, QUERY)


@pytest.mark.parametrize(("tier", "minimum"), TIERS)
def test_status_controls_at_narrow_window(ui_instance, tier, minimum):
    """status_bar.row2, status_bar.row2.sql, status_bar.row2.last_refresh,
    workspace.status.mcp_indicator. G17.05, G17.14, G17.20–22.
    """
    inst = ui_instance(f"phase4_status_{tier}")
    frame = ops.open_table_for_qa(inst, "widgets", extra_args=("--tier", tier, "--window-size", "1480x1000"))
    A.find_one(status(frame), role_in=("button",), name="MCP · 已禁用")
    A.wait_until(lambda: ops.sql_summary(frame), 15, "表首次成功后有摘要")
    resize(650, 600)
    A.wait_until(lambda: client_size(frame) == minimum, 8, "三档既有最小窗口规则")
    A.find_one(status(frame), role_in=("button",), name="MCP · 已禁用")
    popup, actual = open_summary(frame, BROWSE, mouse=True)
    expect("widgets" in actual and "LIMIT 0," in actual, "取数弹层显示完整表和分页摘要")
    metadata = group(popup, "编辑器状态")
    for name in ("只读", "SQLite", "Spaces:4", "UTF-8"):
        A.find_one(metadata, role_in=("label",), name=name)
    A.find_one(metadata, role_in=("label",), name_contains="第 1 行，第")
    A.find_one(popup, name_contains="上次读取时间", timeout=8)
    close_summary(frame, popup, BROWSE)

def test_background_query_keeps_the_active_data_read(ui_instance):
    """status_bar.row2.sql, status_bar.row2.last_refresh. G17.16/X4.03."""
    inst = ui_instance("phase4_status_background")
    frame = ops.open_table_for_qa(inst, "widgets")
    original = A.nm(summary_button(frame))
    stamp = A.description(A.find_one(status(frame), role_in=("label",), name_contains="Last Refresh:"))
    page = ops.open_sql_page(frame)
    sql = "SELECT 'phase4-background' AS marker;"
    ops.write_sql(page, sql)
    run = A.find_one(page, role_in=("button",), name="执行全文")
    A.wait_enabled(run, 15, "查询会话就绪")
    before = _rpc(inst).count("Execute")
    offset = len(inst.log_text())

    with step("background_query_does_not_own_visible_status"):
        with _paused_backend(inst):
            A.click(run)
            A.wait_until(lambda: _rpc(inst).count("Execute") == before + 1, 8, "查询已派发")
            A.window_action(frame, "win.tab-2")
            A.wait_until(lambda: original in ops.sql_summary(frame), 8, "切回已成功读取的数据页")
        A.wait_until(lambda: "首批到达：" in inst.log_text()[offset:], 15, "后台查询返回结果")
        expect(ops.sql_summary(frame) == [original], "后台结果不覆盖当前的取数摘要")
        refresh = A.find_one(status(frame), role_in=("label",), name_contains="Last Refresh:")
        expect(A.description(refresh) == stamp, "后台结果不改变当前读取时间")
        A.window_action(frame, "win.tab-3")
        A.find_one(page, role_in=("table cell",), name="phase4-background", timeout=10)
        expect(not A.query(status(frame), role_in=("label",), name_contains="Last Refresh:"),
               "查询页不显示数据页时间")
        popup, actual = open_summary(frame, QUERY)
        expect(actual == sql, "后台实例返回后仍保留本标签的派发记录")
        close_summary(frame, popup, QUERY)

def test_status_popover_copies_exact_sql(ui_instance):
    """status_bar.row2.sql. G17.12/G17.13 through the isolated X11 clipboard."""
    if not shutil.which("xclip"):
        pytest.skip("SQL 原文剪贴板回读需要 xclip")
    inst = ui_instance("phase4_status_clipboard")
    frame = ops.open_table_for_qa(inst, "widgets")
    with step("copy_browse_sql_and_close"):
        before = _rpc(inst)
        popup, actual = open_summary(frame, BROWSE)
        A.click(A.find_one(popup, role_in=("button",), name="复制 SQL"))
        expect_clipboard(actual)
        close_summary(frame, popup, BROWSE)
        expect(_rpc(inst) == before, "取数摘要的查看、复制和关闭无 RPC")
    page = ops.open_sql_page(frame)
    sql = "SELECT '复制😀' AS marker;\n-- keep trailing spaces  "
    ops.write_sql(page, sql)
    ops.execute_sql(page)
    A.find_one(page, role_in=("table cell",), name="复制😀", timeout=15)
    before = _rpc(inst)
    with step("whole_and_selected_read_only_copy"):
        popup, actual = open_summary(frame, QUERY)
        expect(actual == sql, "弹层原文保留换行和尾部空格")
        A.click(A.find_one(popup, role_in=("button",), name="复制 SQL"))
        expect_clipboard(sql)
        text = A.find_one(popup, role_in=("text",), name="SQL 原文")
        selection = "SELECT"
        _select_sql(text, 0, len(selection))
        A.click(text, A.action_names(text).index("clipboard.copy"))
        expect_clipboard(selection)
        close_summary(frame, popup, QUERY, method="escape")
        expect(_rpc(inst) == before, "查看、两种复制和关闭无 RPC")
