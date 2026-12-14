"""可复用 UI 操作层：把 Sqarvo 的常见用户流程封装成确定性步骤。

只依赖 adapter（AT-SPI 语义选择器），不依赖 pytest。
测试通过 `step()` 记录当前步骤，失败时报告器输出 `Step:` 行。
控件名一律取自 docs/ui-specification/components/*.toml 的 a11y.name / l10n 文案。
"""
from __future__ import annotations

import contextlib
import time

from adapter import (
    PointerNotReady,
    UIError,
    description,
    click,
    find_dialog,
    find_one,
    mouse_click,
    press_keys,
    query,
    states,
    text_value,
    wait_dialog,
    wait_gone,
    wait_until,
    walk,
    window_action,
    wait_enabled,
    nm,
    role,
)
import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi  # noqa: E402

# 当前步骤（失败诊断用）。conftest 的报告器读取它。
CURRENT = {"step": None}


class StepFailure(AssertionError):
    def __init__(self, step, expected, actual):
        super().__init__(f"Step: {step}\nExpected: {expected}\nActual: {actual}")
        self.step, self.expected, self.actual = step, expected, actual


@contextlib.contextmanager
def step(name):
    CURRENT["step"] = name
    try:
        yield
    finally:
        CURRENT["step"] = name


def expect(cond, expected, actual=None):
    if not cond:
        raise StepFailure(CURRENT["step"], expected,
                          "<unavailable>" if actual is None else actual)


# ---------- 全局 ----------

def labels(frame):
    return [nm(x) for x in query(frame, role_in=("label",))]


def frame_of(app, timeout: float = 20):
    return wait_until(lambda: _frame(app), timeout, "main frame 'Sqarvo*'")


def _frame(app):
    from adapter import windows
    for w in windows(app):
        if role(w) == "frame" and (nm(w).startswith("Sqarvo") or nm(w).endswith("— Sqarvo")):
            return w
    return None


# ---------- 连接对话框 ----------

def open_connection_dialog(app, frame):
    """点主工具条「连接」→ 返回新建连接对话框。"""
    btn = find_one(frame, role_in=("button",), name="连接", timeout=15)
    wait_enabled(btn, 15)
    click(btn)
    return wait_dialog(app, "新建连接", timeout=15)


def close_connection_dialog_via_cancel(dlg):
    cancel = find_one(dlg, role_in=("button",), name="取消")
    click(cancel)
    wait_gone(lambda: find_one_or_none(dlg), 10, "连接对话框关闭")


def find_one_or_none(dlg):
    try:
        return dlg if "showing" in states(dlg) else None
    except Exception:
        return None


def dialog_driver_value(dlg):
    """驱动下拉当前值：ComboRow 的已实现列表项内嵌 label 文本。"""
    combo = find_one(dlg, role_in=("combo box",), name="驱动")
    for l in query(combo, role_in=("label",)):
        if "（" in nm(l) and "）" in nm(l):
            return nm(l)
    return ""


# ---------- 对象树 ----------


def tree_row_texts(row):
    """GTK resource name and accessible description carry row identity and status."""
    labels = query(row, role_in=("label",), max_depth=8)
    return [text for label in labels for text in (nm(label), description(label)) if text]


def tree_rows(frame):
    """侧栏对象树当前可见行（每行的全部 label 文本列表）。"""
    rows = []
    for li in query(frame, role_in=("list item",)):
        texts = tree_row_texts(li)
        rows.append(texts)
    return rows


def find_row(frame, *must_labels, timeout=0, exact_name=None, showing=False):
    def probe():
        for li in query(frame, role_in=("list item",)):
            if showing and "showing" not in states(li):
                continue
            if exact_name is not None:
                labels = query(li, role_in=("label",), name=exact_name)
                if not any(not showing or "showing" in states(label) for label in labels):
                    continue
            texts = tree_row_texts(li)
            if all(any(m in t for t in texts) for m in must_labels):
                return li
        return None
    if timeout > 0:
        return wait_until(probe, timeout, f"tree row {must_labels}")
    return probe()


def click_tree_until(find_label, check, *, button=1, count=1, timeout=10, what):
    """Wait for a real pointer action on a re-resolved virtual row to take effect."""
    last_click = float("-inf")

    def probe():
        nonlocal last_click
        if result := check():
            return result
        now = time.monotonic()
        if now - last_click >= 0.5:
            if label := find_label():
                try:
                    mouse_click(label, button=button, count=count, horizontal_fraction=0.2)
                except PointerNotReady:
                    return None
                last_click = now
        return None

    return wait_until(probe, timeout, what)


def expand_tree_row(row):
    """点行内展开按钮（与用户点三角箭头同一路径）。返回动作名。"""
    btn = find_one(row, role_in=("button",), name="展开或折叠")
    return click(btn)


def activate_connection_row(row=None, *, lookup=None):
    """Focus a top-level connection and activate it with Enter."""
    def current_row():
        return lookup() if lookup is not None else row

    def label():
        if candidate := current_row():
            return find_one(candidate, role_in=("label",))

    def focused():
        return (candidate := current_row()) is not None and "focused" in states(candidate)

    click_tree_until(label, focused, timeout=8, what="连接行已获得键盘焦点")
    press_keys("Return")


def open_table_for_qa(inst, name, *, extra_args=()):
    """走与双击 / 回车同一个 GtkListView::activate 信号准备表数据页。"""
    inst.start(autoconnect=True, extra_args=(
        "--qa-tree-expand", "UITestDB",
        "--qa-tree-expand", "main",
        "--qa-tree-expand", "main",
        "--qa-tree-activate", name,
        *extra_args,
    ))
    frame = inst.frame()
    find_one(frame, role_in=("button",), name="开始事务", timeout=15)
    return frame


def discard_table_drafts(inst, frame):
    """Confirm the active table's local discard through its native dialog."""
    click(find_one(frame, role_in=("button",), name="放弃全部更改", timeout=8))
    dialog = wait_dialog(inst.app, "放弃全部本地更改？")
    click(find_one(dialog, role_in=("button",), name="放弃更改"))
    wait_gone(lambda: find_dialog(inst.app, "放弃全部本地更改？"), 8, "discard confirmed")


# ---------- SQL 页 ----------

def query_tab_names(frame):
    return [nm(t) for t in query(frame, role_in=("page tab",))
            if nm(t).startswith("查询")]


def active_query_page(frame, title: str):
    """标题为「查询 N」的页面板（每个标签一个；名与标签条一致，语义锚点）。"""
    def probe():
        hits = [p for p in walk(frame)
                if role(p) == "panel" and nm(p) == title
                and any(role(x) == "button" and nm(x) in ("执行全文", "执行选区")
                        for x in query(p, role_in=("button",)))]
        return hits[0] if hits else None
    return wait_until(probe, 15, f"query page panel '{title}'")


def open_sql_page(frame):
    """点工具条「新建查询」开新标签，返回该页面板容器。"""
    before = query_tab_names(frame)
    btn = find_one(frame, role_in=("button",), name="新建查询", timeout=10)
    wait_until(lambda: "sensitive" in states(btn), 15, "握手后「新建查询」可用")
    click(btn)
    wait_until(lambda: len(query_tab_names(frame)) > len(before), 15,
               "新查询标签出现")
    return active_query_page(frame, query_tab_names(frame)[-1])


def editor(page):
    """页内 SQL 编辑器：editable 的多行 text 节点。"""
    def probe():
        for a in query(page, role_in=("text",)):
            if "editable" in states(a):
                return a
        return None
    return wait_until(probe, 15, "SQL editor (editable text)")


def write_sql(page, sql):
    ed = editor(page)
    Atspi.EditableText.set_text_contents(ed, sql)
    expect(text_value(ed) == sql, "SQL 写入编辑器", repr(text_value(ed)[:80]))
    return ed


def execute_sql(page):
    """点页内「执行」按钮；成功返回后由调用方等待结果。"""
    btn = find_one(page, role_in=("button",), name="执行全文", timeout=10)
    wait_enabled(btn, 15, "查询会话就绪后「执行」可用")
    click(btn)


def data_rows(page):
    """结果网格数据行：table row 名首段是行号；返回单元格 label 列表。"""
    out = []
    for r in query(page, role_in=("table row",)):
        name = nm(r)
        if name and name.split(" ")[0].isdigit():
            cells = [nm(c) for c in query(r, role_in=("table cell",)) if nm(c)]
            out.append(cells)
    return out


def wait_query_done(page, min_rows=1, timeout=20):
    rows = wait_until(
        lambda: data_rows(page) if len(data_rows(page)) >= min_rows else None,
        timeout, f"result grid with >= {min_rows} data rows")
    return rows


def wait_query_editable(inst, offset, timeout=12):
    """Wait for edit eligibility from the execution started at this log offset."""
    wait_until(lambda: "[query] 结果可编辑" in inst.log_text()[offset:].splitlines(),
               timeout, "结果编辑已就绪")


def catalog_updates(inst, offset=0):
    """Count catalog confirmations without matching catalog names."""
    return sum(line.startswith("[tabs] 标签 ") and
               (" 库上下文已更新" in line or " 库上下文：" in line)
               for line in inst.log_text()[offset:].splitlines())


def sql_summary(frame):
    """窗口状态栏「SQL: …」摘要（活动页专属表面）。"""
    return [nm(button) for group in query(frame, role_in=("grouping",), name="全局状态栏")
            for button in query(group, role_in=("button",))
            if "showing" in states(button) and nm(button).startswith("SQL:")]


# ---------- 连接状态 / 窗口 ----------

def wait_connected(frame, display_label: str, timeout=30, *, status="已连接"):
    """Wait for the resolved tree label to report its exact connection status."""
    def probe():
        matches = [label for row in query(frame, role_in=("list item",))
                   for label in query(row, role_in=("label",), name=display_label, max_depth=8)
                   if description(label) == status]
        expect(len(matches) <= 1, "连接行显示名唯一", len(matches))
        return bool(matches)
    wait_until(probe, timeout, f"tree shows '{display_label}' with status '{status}'")


def close_window(frame):
    window_action(frame, "window.close")


def open_query_page_via_action(frame):
    """Ctrl+T 同一个 GAction（win.new-tab 是「新建查询标签」快捷键的动作本体）。"""
    window_action(frame, "win.new-tab")


# ---------- 查询结果区三页签（#231，组件 tabs.query.results.views/.message/.summary） ----------
# 选择器取自注册表 a11y.name；隐藏页不进 AT-SPI 树（实现口径见 tabs.query.results.views
# impl_notes），读页内容前必须先切到该页。

RESULTS_TABS = ("消息", "摘要", "结果")
SUMMARY_KEYS = ("已执行语句", "成功", "失败", "开始时间", "结束时间", "总耗时")


def results_tab_group(frame, timeout=25):
    """页签组容器（page tab list，name='结果视图页签'）；出现即结果区可见。"""
    return find_one(frame, role_in=("page tab list",), name="结果视图页签",
                    timeout=timeout)


def results_tab(page, name, timeout=25):
    """结果区一枚页签（page tab；selected 态 = 当前页）。"""
    return find_one(page, role_in=("page tab",), name=name, timeout=timeout)


def switch_results_tab(page, name):
    """点击切到指定页签，并等 selected 生效（只读可访问性状态，不做样式断言）。"""
    click(results_tab(page, name))
    wait_until(lambda: "selected" in states(results_tab(page, name)), 15,
               f"results tab '{name}' selected")


def active_results_tab(page):
    """当前页签名（三枚都没 selected 时返回空串）。"""
    for t in query(page, role_in=("page tab",)):
        if "selected" in states(t):
            return nm(t)
    return ""


def messages_log_text(page, timeout=20):
    """消息页日志全文：只读多行 text 节点（编辑器带 editable，据此区分）。"""
    def probe():
        for a in query(page, role_in=("text",)):
            st = states(a)
            if "read-only" in st and "multi-line" in st and "editable" not in st:
                value = text_value(a)
                if value:
                    return value
        return None
    return wait_until(probe, timeout, "messages page log text (read-only multi-line text)")


def summary_pairs(page):
    """摘要页键值对 {键: 值}（值取同一行盒里另一个 label；需先切到摘要页）。"""
    pairs = {}
    for a in query(page, role_in=("label",)):
        key = nm(a)
        if key in SUMMARY_KEYS:
            row = a.get_parent()
            others = [nm(x) for x in query(row, role_in=("label",)) if nm(x) != key]
            if others:
                pairs.setdefault(key, others[0])
    return pairs


def window_width(frame):
    """窗口外框宽（AT-SPI Component.get_extents）。接口不可用 / 值无效时返回
    None——调用方按 BLOCKED（skip + 原因）处理，不得当成通过。"""
    try:
        ext = Atspi.Component.get_extents(frame, Atspi.CoordType.SCREEN)
    except Exception:
        return None
    return ext.width if ext.width > 0 else None


def widget_width(acc):
    """控件外框宽（同上，None = 拿不到）。"""
    try:
        ext = Atspi.Component.get_extents(acc, Atspi.CoordType.SCREEN)
    except Exception:
        return None
    return ext.width if ext.width > 0 else None


# ---------- 结果集菜单与摘要（tabs.query.results.result_picker / summary） ----------

RESULT_PICKER_PREFIX = "结果 "
RESULT_PICKER_ROLE = "toggle button"
RESULT_CHOICE_ROLE = "radio menu item"


def result_picker(page, timeout=15):
    """结果集触发器以当前结果命名，只有多个已确认结果时可见。"""
    def probe():
        for a in query(page, role_in=(RESULT_PICKER_ROLE,)):
            if nm(a).startswith(RESULT_PICKER_PREFIX) and "showing" in states(a):
                return a
        return None
    return wait_until(probe, timeout, "result set menu trigger '结果 N'")


def visible_result_picker_menu(page):
    return next((node for node in query(_popup_root(page), role_in=("menu",), name="结果集")
                 if "showing" in states(node)), None)


def result_picker_menu(page, timeout=10):
    return wait_until(lambda: visible_result_picker_menu(page), timeout, "结果集菜单展开")


def result_picker_labels(page, timeout=15):
    """读取结果集菜单显示的条目，按调用前状态还原菜单。"""
    picker = result_picker(page, timeout=timeout)
    opened = visible_result_picker_menu(page) is None
    if opened:
        click(picker)
    try:
        menu = result_picker_menu(page, timeout=timeout)
        return [nm(node) for node in query(menu, role_in=(RESULT_CHOICE_ROLE,))
                if "showing" in states(node)]
    finally:
        if opened and visible_result_picker_menu(page) is not None:
            click(picker)
            wait_until(lambda: visible_result_picker_menu(page) is None, 10, "结果集菜单收起")


def pick_result(page, label, timeout=15):
    """在下拉里选 `label`（如「结果 2」）并等选中生效。"""
    picker = result_picker(page, timeout=timeout)
    if nm(picker).strip() == label:
        return nm(picker)
    if visible_result_picker_menu(page) is None:
        click(picker)
    menu = result_picker_menu(page, timeout=timeout)
    click(find_one(menu, role_in=(RESULT_CHOICE_ROLE,), name=label, timeout=timeout))
    wait_until(lambda: visible_result_picker_menu(page) is None, timeout, "结果集菜单收起")
    return wait_until(lambda: nm(result_picker(page)).strip() == label, timeout,
                      f"结果集下拉切到「{label}」")


def _popup_root(page):
    """弹层不在页面的静态子树里也有可能在窗口层：从 page 向上找到 frame。"""
    node = page
    while node is not None and role(node) != "frame":
        node = node.get_parent()
    return node if node is not None else page


def summary_columns(page):
    """摘要页两列结构：{键: 列容器 path}（键 → 该键所在行的父容器）。

    用于断言「两列三行」的结构事实（左 计数 / 右 时间），不做样式断言。
    """
    out = {}
    for a in query(page, role_in=("label",)):
        key = nm(a)
        if key not in SUMMARY_KEYS:
            continue
        row = a.get_parent()
        column = row.get_parent() if row is not None else None
        if column is None:
            continue
        try:
            out.setdefault(key, tuple(column.path))
        except Exception:
            out.setdefault(key, None)
    return out


def close_current_query_tab(frame, timeout=15, *, discard_sql=False):
    """关当前查询标签（`win.close-tab`，与 Ctrl+W 同一动作）：用例用完关页，
    避免模块内累计到「有会话标签」上限 8。"""
    before = query_tab_names(frame)
    window_action(frame, "win.close-tab")
    if discard_sql:
        dialog = wait_until(
            lambda: len(query_tab_names(frame)) < len(before)
            or next(iter(query(frame, role_in=("dialog", "alert"), name="关闭标签？")), None),
            timeout, "关闭确认或空白查询关闭",
        )
        if dialog is not True:
            click(find_one(dialog, role_in=("button",), name="放弃更改并关闭"))
    wait_until(lambda: len(query_tab_names(frame)) < len(before), timeout,
               "当前查询标签关闭")


def close_mcp_management(app, panel):
    """Dismiss MCP Management through its single native close button."""
    close_buttons = [
        button
        for name in ("关闭", "Close")
        for button in query(panel, role_in=("button",), name=name)
    ]
    expect(len(close_buttons) == 1, "MCP 管理页只有一个关闭按钮", len(close_buttons))
    click(close_buttons[0])
    wait_gone(lambda: find_dialog(app, "MCP 管理"), 10, "管理页关闭")


def _private_connection_rpc(inst, method, payload=b""):
    """Call the current test instance's private connection service."""
    import json
    from pathlib import Path
    import subprocess

    endpoint_path = Path(inst.env["SQARVO_ENDPOINT_FILE"])
    endpoint = json.loads(endpoint_path.read_text())
    socket = Path(endpoint["socket_path"])
    assert Path(inst.env["XDG_RUNTIME_DIR"]) in socket.parents
    request = inst.home / "private-connection.grpc"
    request.write_bytes(b"\0" + len(payload).to_bytes(4, "big") + payload)
    reply = subprocess.run(
        ["curl", "--silent", "--fail", "--max-time", "5", "--http2-prior-knowledge",
         "--unix-socket", str(socket), "--header", "@-", "--data-binary", f"@{request}",
         f"http://localhost/sqarvo.services.v1.ConnectionService/{method}"],
        input=f"content-type: application/grpc\nx-sqarvo-token: {endpoint['token']}\n".encode(),
        capture_output=True, timeout=8)
    assert reply.returncode == 0, f"private companion {method} failed"
    return reply.stdout


def private_session_ids(inst):
    """Read the IDs independently from the isolated companion's session list."""
    import re

    return set(re.findall(rb"\x12.(sess_[0-9a-f-]{36})",
                          _private_connection_rpc(inst, "ListSessions")))


def disconnect_private_session(inst, session_id):
    """Release one known session in this UI instance's private companion."""
    import re

    session_id = session_id.encode()
    # The generated SessionSummary encodes connection_id (field 1) followed by session_id (field 2).
    sessions = _private_connection_rpc(inst, "ListSessions")
    connection = re.search(rb"\x0a.(conn_[0-9a-f-]{36})\x12."
                           + re.escape(session_id), sessions)
    assert connection is not None, "the isolated session was registered"
    identifier = connection[1]
    assert _private_connection_rpc(inst, "Disconnect", b"\x0a" + bytes([len(identifier)]) + identifier) == b"\0" * 5
    assert session_id not in private_session_ids(inst), "the isolated session was retired"
