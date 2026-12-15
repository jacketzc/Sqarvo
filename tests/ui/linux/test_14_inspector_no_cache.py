"""Inspector 无缓存按需查询的请求与展示行为（功能验收，无截图/样式断言）。

注册表组件: inspector, inspector.object, inspector.pane_switch,
inspector.pane_switch.ddl, inspector.pane_switch.info, inspector.object.info。

验证真实请求而不是缓存命中信息：统计 MetadataHub 在真实提交边界打印的 `[qa.metadata] submit <kind> id=` 行，
并用 AT-SPI 读取面板上的列文案。每个实例独立配置 / 数据库 / 日志。
"""
from __future__ import annotations

import json
import os
import sqlite3
import time

import pytest

import adapter as A
import ops
import gi
from conftest import UiInstance
from ops import expect, step

pytestmark = pytest.mark.sql

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi  # noqa: E402

KINDS = ("ddl", "columns", "primary_key", "inspector.nodes")
EXPAND_ARGS = ("--qa-tree-expand", "main", "--qa-tree-expand", "Tables")


def _start(ui_instance, tag: str, *extra: str) -> UiInstance:
    inst = ui_instance(tag).start(autoconnect=True, extra_args=(*EXPAND_ARGS, *extra))
    ops.wait_connected(inst.frame(), "uitest.db", timeout=40)
    return inst


def _counts(inst: UiInstance) -> dict[str, int]:
    text = inst.log_text()
    return {kind: text.count(f"[qa.metadata] submit {kind} id=") for kind in KINDS}


def _wait_counts(inst: UiInstance, **minimum: int) -> dict[str, int]:
    def probe():
        counts = _counts(inst)
        return counts if all(counts[k] >= v for k, v in minimum.items()) else None
    return A.wait_until(probe, 25, f"请求计数达到 {minimum}")


def _select_tree_row(inst: UiInstance, name: str) -> None:
    """走对象树的单选模型（与用户点击行同一语义）。"""
    frame = inst.frame()
    navigation = A.find_one(frame, role_in=("grouping",), name="导航", timeout=15)

    def row():
        return ops.find_row(navigation, exact_name=name)

    def label():
        item = row()
        return A.find_one(item, role_in=("label",), name=name) if item else None

    def selected():
        item = row()
        return item and "selected" in A.states(item)

    ops.click_tree_until(label, selected, timeout=15, what=f"树已选中 {name}")


def _inspector(frame):
    return A.find_one(frame, role_in=("grouping",), name="信息面板", timeout=15)


def _pane_button(frame, name: str):
    buttons = A.query(_inspector(frame), role_in=("toggle button",), name=name)
    expect(bool(buttons), f"面板切换按钮 {name} 存在", len(buttons))
    return buttons[0]


def _labels(frame) -> list[str]:
    return [A.nm(x) for x in A.query(_inspector(frame), role_in=("label",)) if A.nm(x)]


def _clipboard_text():
    """Read the real clipboard from a separate client of the runner's private X11 display."""
    with A._xtest_display():
        gi.require_version("Gdk", "4.0")
        gi.require_version("Gtk", "4.0")
        from gi.repository import Gdk, Gio, GLib, Gtk

        expect(Gtk.init_check(), "初始化隔离 X11 的 GTK 剪贴板客户端")
        display = Gdk.Display.get_default()
        expect(display is not None and display.get_name() == os.environ["DISPLAY"],
               "连接隔离的剪贴板显示服务")
        loop = GLib.MainLoop()
        cancel = Gio.Cancellable()
        received = []

        def finish(clipboard, result):
            try:
                received.append(clipboard.read_text_finish(result))
            except GLib.Error:
                received.append(None)
            loop.quit()

        def timeout(*_):
            cancel.cancel()
            loop.quit()
            return GLib.SOURCE_REMOVE

        timer = GLib.timeout_source_new(5000)
        timer.set_callback(timeout)
        timer.attach()
        try:
            display.get_clipboard().read_text_async(cancel, finish)
            loop.run()
            return received[0] if received else ""
        finally:
            timer.destroy()


def test_phase4_info_detail_and_ddl_snapshot(ui_instance):
    """inspector.header, inspector.field, inspector.object.info, inspector.object.info.columns.row,
    inspector.column, inspector.object.ddl, inspector.object.ddl.copy, inspector.object.ddl.enlarge,
    inspector.object.ddl.snapshot.
    """
    inst = _start(ui_instance, "insp_phase4_snapshot", "--qa-tree-open", "widgets_empty")
    frame = inst.frame()
    panel = _inspector(frame)
    A.wait_until(lambda: A.nm(frame) == "widgets_empty @ uitest.db — Sqarvo", 20,
                 "第二个快照目标已在主工作区打开")
    A.find_one(panel, role_in=("label",), name="已加载行数", timeout=20)
    nav = A.find_one(frame, role_in=("grouping",), name="导航")

    def widgets_label():
        row = ops.find_row(nav, exact_name="widgets")
        return A.find_one(row, role_in=("label",), name="widgets") if row else None

    ops.click_tree_until(widgets_label, lambda: A.nm(frame) == "widgets @ uitest.db — Sqarvo",
                         count=2, timeout=15, what="打开快照的源表")
    A.find_one(panel, role_in=("label",), name="已加载行数", timeout=20)

    def button(name, root=panel):
        return A.find_one(root, role_in=("button", "toggle button"), name=name, timeout=15)

    with step("I16.01–04 I16.09–10 I16.13–15: identity, default information and field drilldown"):
        A.find_one(panel, role_in=("label",), name="信息面板", timeout=15)
        identity = A.find_one(panel, role_in=("grouping",), name="对象身份", timeout=15)
        A.find_one(identity, role_in=("label",), name="widgets", timeout=15)
        A.find_one(identity, role_in=("label",), name="表 · main")
        A.find_one(identity, role_in=("image",), name="表")
        path = A.find_one(identity, role_in=("label",), name="uitest.db")
        expect(A.description(path) == "uitest.db / main", "可访问描述保留完整对象路径")
        A.find_one(panel, role_in=("grouping",), name="信息面板页面")
        A.find_one(panel, role_in=("grouping",), name="信息面板内容")
        basic = A.find_one(panel, role_in=("button",), name="基本信息", timeout=15)
        A.find_one(basic, role_in=("label",), name="已加载行数", timeout=15)
        expect(not A.query(basic, role_in=("label",), name="名称"),
               "表的基本信息不重复对象身份中的名称")
        fields = A.find_one(panel, role_in=("button",), name="列", timeout=15)
        A.find_one(fields, role_in=("label",), name="3", timeout=15)
        expect("expanded" in A.states(basic) and "expanded" in A.states(fields),
               "基本信息与列默认展开")
        field = button("qty · INTEGER")
        A.find_one(field, role_in=("label",), name="qty", timeout=15)
        A.find_one(field, role_in=("label",), name="INTEGER", timeout=15)
        expect("pressed" in A.states(_pane_button(frame, "信息")), "默认选中信息页")
        before = _counts(inst)
        A.mouse_click(field, horizontal_fraction=0.2)
        detail = A.find_one(panel, role_in=("button",), name="字段详情", timeout=10)
        A.find_one(detail, role_in=("label",), name="原始类型", timeout=10)
        expect(not A.query(panel, role_in=("toggle button",), name="DDL"),
               "字段详情只有信息时隐藏切换条")
        A.click(button("返回对象信息"))
        restored = A.find_one(panel, role_in=("button",), name="qty · INTEGER", timeout=10)
        A.wait_until(lambda: "focused" in A.states(restored), 5, "返回后恢复字段按钮焦点")
        A.press_keys("space")
        A.find_one(panel, role_in=("button",), name="字段详情", timeout=10)
        A.click(button("返回对象信息"))
        expect(_counts(inst) == before, "字段下钻和返回复用字段快照", _counts(inst))

        key = A.find_one(panel, role_in=("button",), name="主键", timeout=15)
        expect("expanded" not in A.states(key), "主键默认折叠")
        _wait_counts(inst, primary_key=1)
        key_field = button("id · INTEGER")
        A.find_one(key_field, role_in=("image",), name="主键", timeout=15)
        A.find_one(key, role_in=("label",), name="1", timeout=15)
        for group, empty in (("索引", "无索引"), ("触发器", "无触发器")):
            section = button(group)
            expect("expanded" not in A.states(section), f"{group}默认折叠")
            A.find_one(section, role_in=("label",), name="0", timeout=15)
            A.click(section)
            A.find_one(section, role_in=("label",), name=empty, timeout=15)
        expect(not A.query(button("qty · INTEGER"), role_in=("image",), name="主键"),
               "普通字段不显示主键标识")
        before = _counts(inst)
        A.mouse_click(key, horizontal_fraction=0.2)
        A.find_one(key, role_in=("label",), name="id（1）", timeout=15)
        expect(A.nm(key) == "主键" and "expanded" in A.states(key),
               "展开后保留主键分组的可访问名称和展开状态", A.nm(key))
        expect(_counts(inst) == before, "展开主键复用真实已读取的主键列")
        A.press_keys("Tab")
        A.wait_until(lambda: "focused" in A.states(key), 5, "Tab 导航到原生分组标题")
        A.press_keys("space")
        A.wait_until(lambda: "expanded" not in A.states(key), 5, "键盘折叠主键分组")

    with step("I16.23–26: copy and enlarge the native DDL"):
        A.click(_pane_button(frame, "DDL"))
        A.find_one(panel, role_in=("label",), name="原生定义", timeout=15)
        ddl = A.wait_until(lambda: _ddl_text(frame), 15, "DDL 显示")
        with sqlite3.connect(inst.db) as db:
            expected = db.execute("SELECT sql FROM sqlite_schema WHERE name='widgets'").fetchone()[0]
        expect(ddl == "CREATE TABLE widgets (\n    id INTEGER PRIMARY KEY,\n"
               "    name TEXT NOT NULL,\n    qty INTEGER NOT NULL\n)", "列按行缩进", ddl)
        before = _counts(inst)
        rpc_before = inst.log_text().count("[qa.rpc] dispatch ")
        A.click(button("复制 DDL"))
        A.wait_until(lambda: _clipboard_text() == expected, 10, "真实剪贴板保存完整原文")
        A.click(button("扩大查看 DDL"))
        snapshot = A.wait_window(inst.app, "DDL 只读快照")
        expect(snapshot != frame, "扩大查看独立于主工作区")
        source_path = "uitest.db / main / widgets"
        A.find_one(snapshot, role_in=("label",), name=source_path, timeout=10)
        editor = A.find_one(snapshot, role_in=("text", "entry"), name="原生定义", timeout=15)
        expect(A.text_value(editor) == ddl, "独立窗口保留格式化正文")
        expect("editable" not in A.states(editor), "快照编辑器只读")
        expect(_counts(inst) == before, "复制和扩大查看不提交元数据请求")
        expect(inst.log_text().count("[qa.rpc] dispatch ") == rpc_before,
               "扩大查看不建立会话或提交其他业务操作")
        # Invoke the main window's normal tab action while the snapshot remains open.
        A.window_action(frame, "win.tab-2")
        A.wait_until(lambda: A.nm(frame) == "widgets_empty @ uitest.db — Sqarvo", 10,
                     "主工作区切到已打开的第二张表")
        A.find_one(identity, role_in=("label",), name="widgets_empty", timeout=10)
        A.find_one(snapshot, role_in=("label",), name=source_path, timeout=10)
        expect(A.find_window(inst.app, "DDL 只读快照") == snapshot,
               "切换主工作区对象后仍是同一个快照窗口")
        expect(A.text_value(editor) == ddl, "更换对象后，快照保留原有排版")


def test_phase4_hidden_inspector_uses_latest_tree_target(ui_instance):
    """inspector, inspector.object, inspector.header, inspector.object.info.refresh. I16.16–18 I16.28–30."""
    inst = _start(ui_instance, "insp_phase4_hidden", "--qa-tree-select", "widgets")
    frame = inst.frame()
    panel = _inspector(frame)
    A.find_one(panel, role_in=("button",), name="qty · INTEGER", timeout=15)
    _wait_counts(inst, columns=1, primary_key=1, **{"inspector.nodes": 1})
    toggle = A.find_one(frame, role_in=("toggle button",), name="信息面板")
    expect("pressed" in A.states(toggle), "切换前信息面板已显示")
    A.click(toggle)
    A.wait_until(lambda: "pressed" not in A.states(toggle), 10, "信息面板隐藏")
    before = _counts(inst)
    log_start = len(inst.log_text())
    _select_tree_row(inst, "widgets_empty")
    A.wait_until(lambda: "[inspector] 面板隐藏，延迟读取 info"
                 in inst.log_text()[log_start:].splitlines(), 10, "面板已处理隐藏期间的树选中")
    expect(_counts(inst) == before, "隐藏时不为新目标发起元数据请求")
    A.click(toggle)
    A.wait_until(lambda: "pressed" in A.states(toggle), 10, "信息面板恢复显示")
    A.wait_until(lambda: "widgets_empty" in _labels(frame), 15, "重新显示最新目标")
    counts = _wait_counts(inst, columns=before["columns"] + 1,
                          primary_key=before["primary_key"] + 1,
                          **{"inspector.nodes": before["inspector.nodes"] + 1})
    expect(counts == {**before, "columns": before["columns"] + 1,
                      "primary_key": before["primary_key"] + 1,
                      "inspector.nodes": before["inspector.nodes"] + 1},
           "目标恢复只提交一次信息页请求", counts)
    panel = _inspector(frame)
    A.click(_pane_button(frame, "DDL"))
    A.wait_until(lambda: "widgets_empty" in _ddl_text(frame), 15, "新对象 DDL 已加载")
    before = _counts(inst)
    rpc_before = len(inst.log_text())
    _refresh_inspector(panel)
    counts = _wait_counts(inst, ddl=before["ddl"] + 1)
    A.wait_until(lambda: "widgets_empty" in _ddl_text(frame), 15, "当前 DDL 刷新完成")
    expect(counts == {**before, "ddl": before["ddl"] + 1}, "菜单刷新只请求当前页", counts)
    calls = [line.removeprefix("[qa.rpc] dispatch ") for line in
             inst.log_text()[rpc_before:].splitlines() if line.startswith("[qa.rpc] dispatch ")]
    expect(calls == ["GetDdl"], "菜单刷新只发送当前对象的 DDL 请求", calls)


def _expand_group(panel, label):
    group = A.find_one(panel, role_in=("button", "toggle button"), name=label, timeout=15)
    if "expanded" not in A.states(group) and "pressed" not in A.states(group):
        A.click(group)
    return group


def _visible_inspector_menu(panel):
    return next((menu for menu in A.query(panel, role_in=("menu",), name="信息面板更多操作")
                 if "showing" in A.states(menu)), None)


def _inspector_more(panel):
    A.click(A.find_one(panel, role_in=("toggle button",), name="信息面板更多操作", timeout=10))
    return A.wait_until(
        lambda: _visible_inspector_menu(panel),
        10, "信息面板更多菜单已打开",
    )


def _inspector_refresh_item(panel):
    expect(not A.query(panel, role_in=("button", "toggle button"), name="刷新信息面板"),
           "信息面板没有独立刷新按钮")
    menu = _inspector_more(panel)
    return menu, A.find_one(menu, role_in=("menu item",), name="刷新信息面板", timeout=10)


def _refresh_inspector(panel):
    _, item = _inspector_refresh_item(panel)
    A.wait_enabled(item, 5)
    A.click(item)


def test_phase4_preview_restore_and_more(ui_instance):
    """inspector.object, inspector.header.restore, inspector.object.info.more. I16.04–07, I16.09–10, I16.20–22."""
    inst = _start(ui_instance, "insp_phase4_restore", "--qa-tree-open", "widgets")
    frame = inst.frame()
    panel = _inspector(frame)
    A.wait_until(lambda: A.nm(frame) == "widgets @ uitest.db — Sqarvo", 20,
                 "活动表标签已打开")
    A.find_one(panel, role_in=("label",), name="已加载行数", timeout=20)
    A.click(_pane_button(frame, "DDL"))
    A.wait_until(lambda: "CREATE TABLE widgets" in _ddl_text(frame), 15, "活动表默认目标手动切到 DDL")

    _select_tree_row(inst, "widgets_empty")
    identity = A.find_one(panel, role_in=("grouping",), name="对象身份", timeout=15)
    A.find_one(identity, role_in=("label",), name="widgets_empty", timeout=15)
    A.find_one(identity, role_in=("label",), name="临时预览", timeout=15)
    expect("pressed" in A.states(_pane_button(frame, "信息")), "预览独立从信息页开始")
    menu = _inspector_more(panel)
    A.click(A.find_one(menu, role_in=("menu item",), name="折叠全部分组", timeout=10))
    A.wait_gone(lambda: any("showing" in A.states(row) for row in
                            A.query(panel, role_in=("button",), name="qty · INTEGER")),
                10, "折叠所有分组隐藏字段")
    menu = _inspector_more(panel)
    before = _counts(inst)
    A.click(A.find_one(menu, role_in=("menu item",), name="展开全部分组", timeout=10))
    A.wait_until(lambda: any("showing" in A.states(row) for row in
                            A.query(panel, role_in=("button",), name="qty · INTEGER")),
                 15, "展开全部后字段可见")
    expect(_counts(inst) == before, "展开组只展示已读取信息")

    menu = _inspector_more(panel)
    A.click(A.find_one(menu, role_in=("menu item",), name="复制限定名称", timeout=10))
    A.wait_until(lambda: _clipboard_text() == '"main".widgets_empty', 10,
                 "真实剪贴板收到 SQLite 限定名称")
    navigation = A.find_one(frame, role_in=("grouping",), name="导航")
    def target_selected():
        row = ops.find_row(navigation, exact_name="widgets_empty")
        return row and "selected" in A.states(row)

    A.window_action(frame, "win.clear-selection")
    A.wait_gone(target_selected, 10, "定位前先清除树选中")
    menu = _inspector_more(panel)
    A.click(A.find_one(menu, role_in=("menu item",), name="在导航树中定位", timeout=10))
    A.wait_until(target_selected, 10, "导航树定位目标已确认")
    expect(A.nm(frame) == "widgets @ uitest.db — Sqarvo", "定位保留中央数据标签", A.nm(frame))

    A.click(A.find_one(panel, role_in=("button",), name="返回当前对象"))
    A.wait_until(lambda: "CREATE TABLE widgets" in _ddl_text(frame)
                 and "widgets_empty" not in _ddl_text(frame), 15, "恢复原表及其 DDL 偏好")
    expect("临时预览" not in _labels(frame), "恢复后退出预览")


def test_phase4_field_refresh_replaces_parent_snapshot(ui_instance):
    """inspector.column, inspector.column.back, inspector.object.info.columns.row, inspector.object.info.refresh."""
    inst = ui_instance("insp_phase4_field_gone")
    with sqlite3.connect(inst.db) as db:
        db.execute("ALTER TABLE widgets ADD COLUMN expires_s4 TEXT")
    inst.start(autoconnect=True, extra_args=(*EXPAND_ARGS, "--qa-tree-select", "widgets"))
    panel = _inspector(inst.frame())

    def button(name):
        return A.find_one(panel, role_in=("button",), name=name, timeout=15)

    A.click(button("expires_s4 · TEXT"))
    A.find_one(panel, role_in=("label",), name="原始类型", timeout=10)
    with sqlite3.connect(inst.db) as db:
        db.execute("ALTER TABLE widgets DROP COLUMN expires_s4")
        db.execute("ALTER TABLE widgets ADD COLUMN refreshed_s4 TEXT")
    before = _counts(inst)
    _refresh_inspector(panel)
    A.find_one(panel, role_in=("label",), name="这一列已不存在", timeout=15)
    _inspector_more(panel)
    A.click(button("返回对象信息"))
    button("refreshed_s4 · TEXT")
    A.wait_gone(lambda: _visible_inspector_menu(panel), 8, "返回父对象时关闭字段菜单")
    expect(not A.query(panel, role_in=("button",), name="expires_s4 · TEXT"),
           "返回时无法从父页重新打开已删除的字段")
    expect(_counts(inst) == {**before, "columns": before["columns"] + 1},
           "返回使用已经刷新的字段清单，不再请求元数据")


def test_phase4_restore_recovers_transaction_hint_for_displayed_scope(ui_instance):
    """inspector.connection, inspector.txn_hint, inspector.header.restore: profiles remain independent."""
    inst = ui_instance("insp_phase4_transaction_scope")
    peer = inst.db.with_name("peer.db")
    with sqlite3.connect(peer) as db:
        db.execute("CREATE TABLE peer_only(id INTEGER)")
    legacy = inst.home / "config" / "sqarvo" / "Sqarvo" / "connections.json"
    legacy.parent.mkdir(parents=True)
    legacy.write_text(json.dumps({
        "version": 1,
        "connections": [{
            "name": "Peer", "alias": "Peer", "driver": "sqlite", "file_path": str(peer),
            "host": "", "port": 0, "database": "", "username": "", "read_only": True,
            "tls_mode": "disabled", "credential_ref": "",
        }],
    }), encoding="utf-8")
    inst.start(autoconnect=True)
    frame = inst.frame()
    panel = _inspector(frame)
    nav = A.find_one(frame, role_in=("grouping",), name="导航")
    ops.wait_connected(frame, "uitest.db", timeout=40)

    def ensure_child(parent, child):
        if ops.find_row(nav, exact_name=child) is None:
            ops.expand_tree_row(ops.find_row(nav, exact_name=parent, timeout=10))
        return ops.find_row(nav, exact_name=child, timeout=15)

    ensure_child("uitest.db", "main")
    ensure_child("main", "Tables")
    ensure_child("Tables", "widgets")
    def table_label(name):
        row = ops.find_row(nav, exact_name=name)
        return A.find_one(row, role_in=("label",), name=name) if row else None

    ops.click_tree_until(lambda: table_label("widgets"),
                         lambda: A.nm(frame) == "widgets @ uitest.db — Sqarvo",
                         count=2, timeout=15, what="在连接 A 打开源表 widgets")
    A.find_one(panel, role_in=("label",), name="已加载行数", timeout=20)
    controls = ("button",)
    A.click(A.find_one(frame, role_in=controls, name="开始事务", timeout=20))
    A.find_one(frame, role_in=("check box",), name="只读", timeout=10)
    A.click(A.query(frame, role_in=controls, name="开始事务")[-1])
    A.find_one(frame, role_in=controls, name="回滚事务", timeout=15)

    ops.click_tree_until(lambda: table_label("widgets_empty"),
                         lambda: A.nm(frame) == "widgets_empty @ uitest.db — Sqarvo",
                         count=2, what="打开同范围的第二张表，原事务留在后台")
    def hint():
        return A.query(panel, role_in=("label",), name_contains="其它标签还有未提交事务")

    A.wait_until(hint, 15, "同一连接和范围显示后台事务提示")
    ops.activate_connection_row(ops.find_row(nav, "uitest.db", "已连接", timeout=10))
    A.wait_gone(lambda: ops.find_row(nav, "main", "库", exact_name="main"),
                10, "连接 A 的子树收起")
    ops.activate_connection_row(ops.find_row(nav, exact_name="Peer", timeout=10))
    ops.wait_connected(frame, "Peer", timeout=40)
    ensure_child("Peer", "main")
    ensure_child("main", "Tables")
    ensure_child("Tables", "peer_only")
    _select_tree_row(inst, "Peer")
    identity = A.find_one(panel, role_in=("grouping",), name="对象身份", timeout=15)
    A.find_one(identity, role_in=("label",), name="Peer", timeout=15)
    A.find_one(identity, role_in=("label",), name="连接", timeout=15)
    A.find_one(identity, role_in=("label",), name="临时预览", timeout=15)
    basic = A.find_one(panel, role_in=("button",), name="基本信息", timeout=15)
    A.find_one(basic, role_in=("label",), name="驱动", timeout=15)
    A.find_one(basic, role_in=("label",), name="sqlite", timeout=15)
    expect(not A.query(identity, role_in=("label",), name="sqlite"), "驱动仅在基本信息展示")
    expect(not A.query(panel, role_in=("toggle button",), name="DDL"),
           "连接信息不显示 DDL 切换")
    _select_tree_row(inst, "peer_only")
    A.find_one(identity, role_in=("label",), name="peer_only", timeout=15)
    path = A.find_one(identity, role_in=("label",), name="Peer", timeout=15)
    expect(A.description(path) == "Peer / main", "预览身份保留各自连接和库的完整路径")
    expect(not hint(), "另一连接的同名库不借用 A 的事务提示")
    A.click(A.find_one(panel, role_in=controls, name="返回当前对象"))
    A.wait_until(hint, 15, "恢复默认表时立即重算实际展示范围的事务提示")
    expect("selected" in A.states(ops.find_row(nav, exact_name="peer_only")),
           "恢复提示没有改变导航树的临时选中")

    A.window_action(frame, "win.tab-2")
    A.click(A.find_one(frame, role_in=controls, name="回滚事务", timeout=15))
    dialog = A.wait_dialog(inst.app, "回滚事务？")
    A.click(A.find_one(dialog, role_in=controls, name="回滚"))


def test_table_info_pages_retry_and_refresh(ui_instance):
    """inspector.object.info, inspector.object.info.more, inspector.object.info.refresh, inspector.object.info.children,
    inspector.object.info.children.load_more, inspector.object.info.children.retry."""
    inst = ui_instance("inspector_child_pages")
    with sqlite3.connect(inst.db) as db:
        for index in range(501):
            db.execute(f"CREATE INDEX idx_s4_{index:04d} ON widgets(qty)")
        db.execute("CREATE TRIGGER trg_s4_tail AFTER INSERT ON widgets BEGIN SELECT 1; END")
    inst.start(autoconnect=True, extra_args=(*EXPAND_ARGS, "--qa-tree-select", "widgets", "--lang", "zh"))
    frame = inst.frame()
    ops.wait_connected(frame, "uitest.db", timeout=40)
    _wait_counts(inst, columns=1)
    panel = _inspector(frame)
    indexes = _expand_group(panel, "索引")
    triggers = A.find_one(panel, role_in=("button",), name="触发器", timeout=15)
    expect(not A.query(panel, role_in=("button",), name="索引与触发器"),
           "独立索引和触发器分组没有重复标题")

    def button(name):
        return A.find_one(panel, role_in=("button",), name=name, timeout=15)

    def has_name(name):
        return any(name in label for label in _labels(frame))

    with step("first_page_then_explicit_retry"):
        more = button("加载更多索引和触发器")
        A.wait_until(lambda: has_name("idx_s4_0000"), 15, "第一批索引已显示")
        expect(not has_name("idx_s4_0500") and not has_name("trg_s4_tail"), "后续页尚未读取")
        for group in (indexes, triggers):
            expect(not any(A.nm(label).isdecimal() for label in A.query(group, role_in=("label",))),
                   "分页中的数量不作为分组总数显示", A.nm(group))
        expect(not A.query(indexes, role_in=("label",), name="无索引"),
               "已知部分结果从索引组操作共用分页")
        before = _counts(inst)
        with sqlite3.connect(inst.db) as lock:
            lock.execute("BEGIN EXCLUSIVE")
            A.click(more)
            button("重试读取索引和触发器")
            expect(has_name("idx_s4_0000"), "读取失败保留第一批索引")
            expect(has_name("读取失败"), "显示失败状态")
            expect(_counts(inst)["inspector.nodes"] == before["inspector.nodes"] + 1,
                   "一次手动分页只提交一个请求")
        A.click(indexes)
        _expand_group(panel, "触发器")
        expect("expanded" not in A.states(indexes), "仅展开触发器也能重试共用分页")
        A.click(button("重试读取索引和触发器"))
        A.find_one(panel, role_in=("button",), name="查看触发器 DDL", timeout=10)
        _expand_group(panel, "索引")
        A.wait_until(lambda: has_name("idx_s4_0500"), 15, "重试后可见后续索引")
        A.find_one(indexes, role_in=("label",), name="501", timeout=10)
        A.find_one(triggers, role_in=("label",), name="1", timeout=10)
        expect(_counts(inst)["inspector.nodes"] == before["inspector.nodes"] + 2,
               "手动重试只提交一个请求，后续触发器已可操作")

    with step("refresh_replaces_the_current_details"):
        with sqlite3.connect(inst.db) as db:
            db.execute("DROP INDEX idx_s4_0000")
            db.execute("DROP TRIGGER trg_s4_tail")
            db.execute("CREATE TRIGGER trg_s4_refreshed AFTER INSERT ON widgets BEGIN SELECT 2; END")
            db.execute("ALTER TABLE widgets ADD COLUMN refreshed_s4 TEXT")
        before = _counts(inst)
        expect(not A.query(panel, role_in=("button",), name="刷新表信息"),
               "表信息区域没有常驻刷新按钮")
        rpc_before = len(inst.log_text())
        _refresh_inspector(panel)
        button("refreshed_s4 · TEXT")
        A.wait_until(lambda: has_name("idx_s4_0500") and not has_name("idx_s4_0000"),
                     15, "按当前表的新定义刷新索引")
        indexes = button("索引")
        expect("expanded" in A.states(indexes), "刷新索引保留分组名称和展开状态")
        expect("expanded" in A.states(button("触发器")), "刷新保留触发器分组展开状态")
        expect(not A.query(indexes, role_in=("label",), name="501"), "刷新时不保留旧总数")
        after = _counts(inst)
        expect(after == {**before, "columns": before["columns"] + 1,
                         "primary_key": before["primary_key"] + 1,
                         "inspector.nodes": before["inspector.nodes"] + 1},
               "显式刷新只读取表信息", (before, after))
        calls = [line.removeprefix("[qa.rpc] dispatch ") for line in
                 inst.log_text()[rpc_before:].splitlines() if line.startswith("[qa.rpc] dispatch ")]
        expect(sorted(calls) == ["GetColumns", "GetPrimaryKey", "ListNodes"],
               "显式刷新只发送当前表信息的三个业务请求", calls)
        A.click(indexes)
        expect("expanded" not in A.states(indexes), "仅展开触发器也能加载下一页")
        A.click(button("加载更多索引和触发器"))
        A.find_one(panel, role_in=("label",), name="trg_s4_refreshed", timeout=15)
        A.find_one(indexes, role_in=("label",), name="500", timeout=10)
        expect(not has_name("trg_s4_tail"), "刷新后的分页只显示当前触发器")

    with step("late_page_cannot_replace_another_table"):
        _refresh_inspector(panel)
        more = button("加载更多索引和触发器")
        before = _counts(inst)["inspector.nodes"]
        with sqlite3.connect(inst.db) as lock:
            lock.execute("BEGIN EXCLUSIVE")
            A.click(more)
            _wait_counts(inst, **{"inspector.nodes": before + 1})
            _select_tree_row(inst, "widgets_empty")
            A.wait_until(lambda: "widgets_empty" in _labels(frame), 10, "切到另一个表")
        _expand_group(panel, "触发器")
        A.wait_until(lambda: "无触发器" in _labels(frame), 15, "新表的元数据已返回")
        expect(not has_name("idx_s4_0500") and not has_name("trg_s4_refreshed"),
               "旧分页的数据没有写入新表")

    with step("changing_the_target_dismisses_more_menu"):
        _inspector_more(panel)
        before = _counts(inst)
        rpc_before = inst.log_text().count("[qa.rpc] dispatch ")
        A.window_action(frame, "win.clear-selection")
        A.wait_gone(lambda: _visible_inspector_menu(panel), 8, "清除预览目标后关闭旧操作菜单")
        expect(_counts(inst) == before, "失效的菜单不发送元数据请求")

    with step("no_more_or_refresh_when_there_is_no_target"):
        expect(not A.query(panel, role_in=("button", "toggle button", "menu button"),
                           name="信息面板更多操作"), "空态隐藏更多按钮")
        expect(not A.query(panel, role_in=("button", "toggle button", "menu item"),
                           name="刷新信息面板"), "空态没有刷新入口")
        expect(_counts(inst) == before, "进入空态不发送元数据请求")
        expect(inst.log_text().count("[qa.rpc] dispatch ") == rpc_before,
               "进入空态不发送业务请求")


def test_column_load_error_dismisses_more_menu(ui_instance):
    """inspector.column, inspector.state, inspector.object.info.more, inspector.object.info.refresh."""
    inst = _start(ui_instance, "inspector_column_menu_error", "--qa-data-table", "widgets",
                  "--qa-column-info", "qty")
    frame = inst.frame()
    panel = _inspector(frame)
    A.find_one(panel, role_in=("label",), name="原始类型", timeout=20)

    with step("open_more_while_the_column_request_is_pending"):
        before = _counts(inst)
        log_start = len(inst.log_text())
        with sqlite3.connect(inst.db) as lock:
            lock.execute("BEGIN EXCLUSIVE")
            lock.execute("ALTER TABLE widgets RENAME COLUMN qty TO renamed_qty")
            _refresh_inspector(panel)
            A.wait_until(lambda: "[qa.rpc] dispatch GetColumns" in inst.log_text()[log_start:],
                         10, "列刷新已派发，被 SQLite 写锁暂时阻挡")
            menu = _inspector_more(panel)
            A.find_one(menu, role_in=("menu item",), name="复制名称", timeout=5)
            lock.commit()

    with step("column_error_dismisses_the_previous_menu"):
        A.find_one(panel, role_in=("label",), name="这一列已不存在", timeout=15)
        A.wait_gone(lambda: _visible_inspector_menu(panel), 8, "列失效后关闭旧操作菜单")
        menu, retry = _inspector_refresh_item(panel)
        A.wait_enabled(retry, 5)
        expect(not A.query(menu, role_in=("menu item",), name="复制名称"),
               "错误页保留可重试的刷新入口，隐藏失效列的复制操作")
        calls = [line.removeprefix("[qa.rpc] dispatch ") for line in
                 inst.log_text()[log_start:].splitlines() if line.startswith("[qa.rpc] dispatch ")]
        expect(calls == ["GetColumns"], "仅发送一次列刷新请求", calls)
        expect(_counts(inst) == {**before, "columns": before["columns"] + 1},
               "错误页和菜单不额外读取元数据")


def test_trigger_ddl_view_copy_and_object_isolation(ui_instance):
    """inspector.object.info.children, inspector.object.info.children.view_ddl,
    inspector.object.info.children.trigger_picker,
    inspector.object.info.trigger_ddl, inspector.object.info.trigger_ddl.copy,
    inspector.object.info.trigger_ddl.back, inspector.object.info.trigger_ddl.retry,
    object_tree.tree.row.object."""
    first = "CREATE TRIGGER trg_s4_a AFTER INSERT ON widgets BEGIN SELECT 17; END"
    second = "CREATE TRIGGER trg_s4_b AFTER INSERT ON widgets_empty BEGIN SELECT 42; END"
    first_display = "CREATE TRIGGER trg_s4_a\nAFTER INSERT ON widgets\nBEGIN\n    SELECT 17;\nEND"
    second_display = "CREATE TRIGGER trg_s4_b\nAFTER INSERT ON widgets_empty\nBEGIN\n    SELECT 42;\nEND"
    inst = ui_instance("inspector_trigger_ddl")
    with sqlite3.connect(inst.db) as db:
        db.execute("CREATE TRIGGER trg_s4_0 AFTER INSERT ON widgets BEGIN SELECT 8; END")
        db.execute(first)
        db.execute(second)
    inst.start(autoconnect=True, extra_args=(*EXPAND_ARGS, "--qa-tree-select", "widgets", "--lang", "zh"))
    frame = inst.frame()
    ops.wait_connected(frame, "uitest.db", timeout=40)
    _wait_counts(inst, columns=1)
    navigation = A.find_one(frame, role_in=("grouping",), name="导航")
    panel = _inspector(frame)

    def button(name):
        return A.find_one(panel, role_in=("button",), name=name, timeout=15)

    def texts():
        return [A.text_value(control) for control in A.query(panel, role_in=("text",))]

    def rpc_count():
        return inst.log_text().count("[qa.rpc] dispatch")

    with step("table_stays_a_leaf_and_trigger_ddl_is_explicit"):
        row = ops.find_row(navigation, exact_name="widgets", timeout=10)
        expect(not A.query(row, role_in=("button",), name="展开或折叠"),
               "表保持叶节点")
        _expand_group(panel, "触发器")
        view = button("查看触发器 DDL")
        before = _counts(inst)
        picker = A.find_one(panel, role_in=("combo box",), timeout=10)
        A.click(A.find_one(picker, role_in=("toggle button",)))
        A.wait_until(lambda: "expanded" in A.states(picker), 10, "展开触发器选择")
        option = A.wait_until(lambda: next(
            (item for item in A.query(frame, role_in=("list item",))
             if A.query(item, role_in=("label",), name="trg_s4_a", max_depth=3)), None),
            10, "触发器下拉包含非首个条目")
        listing = option.get_parent()
        expect(Atspi.Selection.select_child(listing, option.get_index_in_parent()),
               "从原生下拉选择触发器 trg_s4_a")
        popup = listing.get_parent()
        while popup is not None and "default.activate" not in A.action_names(popup):
            popup = popup.get_parent()
        expect(popup is not None, "原生下拉提供提交选择的操作")
        A.window_action(popup, "default.activate")
        A.wait_until(lambda: "expanded" not in A.states(picker)
                     and bool(A.query(picker, role_in=("label",), name="trg_s4_a")),
                     10, "提交非首个触发器的选择")
        A.click(view)
        A.wait_until(lambda: first_display in texts(), 15, "显示带缩进的 widgets 触发器定义")
        menu = _inspector_more(panel)
        A.click(A.find_one(menu, role_in=("menu item",), name="复制名称", timeout=10))
        A.wait_until(lambda: _clipboard_text() == "trg_s4_a", 10, "More 复制正文所属的触发器")
        menu = _inspector_more(panel)
        A.click(A.find_one(menu, role_in=("menu item",), name="复制限定名称", timeout=10))
        A.wait_until(lambda: _clipboard_text() == '"main".trg_s4_a', 10, "More 使用触发器的限定名称")
        expect(_counts(inst) == {**before, "ddl": before["ddl"] + 1},
               "查看触发器只提交一个 GetDdl", (_counts(inst), before))

    with step("more_reveals_the_trigger_instead_of_its_parent"):
        title = A.nm(frame)
        menu = _inspector_more(panel)
        A.click(A.find_one(menu, role_in=("menu item",), name="在导航树中定位", timeout=10))

        def trigger_selected():
            row = ops.find_row(navigation, exact_name="trg_s4_a")
            return row and "selected" in A.states(row)

        A.wait_until(trigger_selected, 15, "定位选中正在显示 DDL 的触发器")
        expect(A.nm(frame) == title and first_display in texts(), "定位保留工作区和触发器正文")

    with step("copy_and_passive_actions_have_no_rpc"):
        before = rpc_count()
        A.click(button("复制触发器 DDL"))
        A.wait_until(lambda: _clipboard_text() == first, 10,
                     "系统剪贴板包含选中触发器的完整原文")
        A.window_action(frame, "win.focus-search")
        entry = A.find_one(navigation, role_in=("entry",), name="搜索资源…")
        A.set_text(entry, "s4_no_match")
        A.find_one(navigation, role_in=("label",), name="已加载的资源中没有匹配项", timeout=10)
        A.set_text(entry, "")
        A.wait_gone(lambda: A.query(navigation, role_in=("label",),
                                   name="已加载的资源中没有匹配项"), 10, "清词恢复普通导航")
        A.window_action(frame, "win.toggle-sidebar")
        A.window_action(frame, "win.toggle-sidebar")
        focus = A.find_one(frame, role_in=("toggle button",), name="专注模式")
        A.click(focus)
        A.wait_until(lambda: "pressed" in A.states(focus), 10, "进入专注模式")
        A.click(focus)
        A.wait_until(lambda: "pressed" not in A.states(focus), 10, "退出专注模式")
        A.wait_until(lambda: first_display in texts(), 10, "恢复布局后仍是原触发器")
        expect(rpc_count() == before, "复制、导航过滤和布局变化新增零业务 RPC",
               (before, rpc_count()))

    with step("late_trigger_response_cannot_replace_another_object"):
        before = _counts(inst)
        A.click(button("返回表信息"))
        view = button("查看触发器 DDL")
        expect(_counts(inst) == before, "返回表信息复用已读分页，新增零请求")
        with sqlite3.connect(inst.db) as lock:
            lock.execute("BEGIN EXCLUSIVE")
            before = _counts(inst)["ddl"]
            A.click(view)
            _wait_counts(inst, ddl=before + 1)
            _select_tree_row(inst, "widgets_empty")
            A.wait_until(lambda: "widgets_empty" in _labels(frame), 10, "切到另一个表")
        _expand_group(panel, "触发器")
        A.click(button("查看触发器 DDL"))
        A.wait_until(lambda: second_display in texts(), 15, "只显示新表触发器的定义")
        expect(first_display not in texts(), "旧表触发器的迟到响应未覆盖新目标")

    with step("retry_failed_trigger_ddl"):
        A.click(button("返回表信息"))
        with sqlite3.connect(inst.db) as lock:
            lock.execute("BEGIN EXCLUSIVE")
            A.click(button("查看触发器 DDL"))
            retry = button("重试读取触发器 DDL")
            expect(first_display not in texts() and second_display not in texts(), "失败时旧正文已经清除")
        before = _counts(inst)
        A.click(retry)
        A.wait_until(lambda: second_display in texts(), 15, "手动重试后恢复同一触发器正文")
        expect(_counts(inst) == {**before, "ddl": before["ddl"] + 1}, "重试只发一个 GetDdl")


def test_first_visit_is_on_demand_and_pane_switches_requery(ui_instance):
    """inspector.pane_switch: 首次只查信息，切换只请求当前子页。"""
    inst = _start(ui_instance, "insp_demand", "--qa-tree-select", "widgets")
    frame = inst.frame()
    with step("first_visit_only_info"):
        counts = _wait_counts(inst, columns=1, primary_key=1, **{"inspector.nodes": 1})
        expect(counts == {"ddl": 0, "columns": 1, "primary_key": 1, "inspector.nodes": 1},
               "首次选中 widgets 只读取信息页", counts)

    with step("switch_to_ddl"):
        A.click(_pane_button(frame, "DDL"))
        counts = _wait_counts(inst, ddl=1)
        expect(counts == {"ddl": 1, "columns": 1, "primary_key": 1, "inspector.nodes": 1},
               "切到 DDL 不重发表信息请求", counts)
        A.wait_until(lambda: "CREATE TABLE widgets" in _ddl_text(frame), 15, "DDL 已加载")
        A.click(_pane_button(frame, "DDL"))
        expect(_counts(inst) == counts, "重复点已选中的子页不重复请求", _counts(inst))

    with step("reenter_info"):
        A.click(_pane_button(frame, "信息"))
        A.find_one(_inspector(frame), role_in=("button",), name="qty · INTEGER", timeout=15)
        counts = _counts(inst)
        expect(counts == {"ddl": 1, "columns": 2, "primary_key": 2, "inspector.nodes": 2},
               "重新进入信息页只提交各一个元数据请求", counts)


def test_revisit_refresh_and_idle_do_not_reuse_history(ui_instance):
    """A → B → A 每次重查；主动刷新即使对象不变也重查；闲置不产生轮询。"""
    inst = _start(ui_instance, "insp_revisit", "--qa-tree-select", "widgets")
    _wait_counts(inst, columns=1)

    with step("a_to_b_to_a"):
        _select_tree_row(inst, "widgets_empty")
        counts = _wait_counts(inst, columns=2)
        expect(counts["columns"] == 2, "切到 B 重新查一次", counts)
        _select_tree_row(inst, "widgets")
        counts = _wait_counts(inst, columns=3)
        expect(counts["columns"] == 3, "回到 A 再查一次（不复用历史结果）", counts)

    with step("explicit_refresh"):
        A.window_action(inst.frame(), "win.refresh")
        counts = _wait_counts(inst, columns=4)
        expect(counts["columns"] == 4, "F5 主动刷新重查当前对象", counts)

    with step("idle_has_no_background_requests"):
        before = _counts(inst)
        time.sleep(2.5)
        expect(_counts(inst) == before, "没有用户操作时不应有元数据查询",
               (before, _counts(inst)))


def _ddl_text(frame) -> str:
    for acc in A.walk(_inspector(frame), max_depth=40):
        text = A.text_value(acc)
        if "CREATE TABLE" in text:
            return text
    return ""


def test_fast_a_b_a_switch_keeps_the_last_request(ui_instance):
    """inspector.object.ddl: A 的迟到 DDL 无法覆盖 B 或最后一次 A。"""
    inst = _start(ui_instance, "insp_fast", "--qa-tree-select", "widgets")
    frame = inst.frame()
    _wait_counts(inst, columns=1)
    with sqlite3.connect(inst.db) as lock:
        lock.execute("BEGIN EXCLUSIVE")
        A.click(_pane_button(frame, "DDL"))
        _wait_counts(inst, ddl=1)
        _select_tree_row(inst, "widgets_empty")
        A.wait_until(lambda: "widgets_empty" in _labels(frame), 10, "切换到 B")
        expect("pressed" in A.states(_pane_button(frame, "信息")), "新对象 B 从信息页开始")
    _select_tree_row(inst, "widgets")
    _wait_counts(inst, ddl=2)
    A.wait_until(lambda: "CREATE TABLE widgets" in _ddl_text(frame)
                 and "widgets_empty" not in _ddl_text(frame), 15, "最后一轮 A 的 DDL")


def test_disconnect_clears_display_and_invalidates_requests(ui_instance):
    """inspector.object.ddl, inspector.header.restore, inspector.object.info.refresh: 断连后旧响应须作废。"""
    inst = _start(ui_instance, "insp_disc", "--qa-tree-open", "widgets")
    frame = inst.frame()
    panel = _inspector(frame)
    A.find_one(panel, role_in=("label",), name="已加载行数", timeout=20)
    _select_tree_row(inst, "widgets_empty")
    A.find_one(panel, role_in=("button",), name="返回当前对象", timeout=10)
    A.click(_pane_button(frame, "DDL"))
    A.wait_until(lambda: "CREATE TABLE widgets_empty" in _ddl_text(frame), 15,
                 "断连前该预览确实已有 DDL 正文")

    def connection_label():
        tree = A.find_one(frame, role_in=("grouping",), name="导航")
        row = ops.find_row(tree, "uitest.db", "已连接")
        return A.find_one(row, role_in=("label",), name="uitest.db") if row else None

    def disconnect_menu():
        return next((menu for menu in A.query(frame, role_in=("menu",))
                     if "ctx.disconnect" in A.action_names(menu)), None)

    with step("disconnect_while_ddl_pending"):
        with sqlite3.connect(inst.db) as lock:
            lock.execute("BEGIN EXCLUSIVE")
            before = _counts(inst)
            log_start = len(inst.log_text())
            _refresh_inspector(panel)
            _wait_counts(inst, ddl=before["ddl"] + 1)
            A.wait_until(lambda: "[qa.rpc] dispatch GetDdl" in inst.log_text()[log_start:],
                         10, "DDL 刷新请求已真实派发")
            menu = ops.click_tree_until(connection_label, disconnect_menu, button=3,
                                        what="连接右键菜单可断开")
            A.window_action(menu, "ctx.disconnect")
            dialog = A.wait_dialog(inst.app, "断开连接？")
            A.click(A.find_one(dialog, role_in=("button",), name="断开连接"))
            A.wait_until(lambda: "[inspector] 会话断开" in inst.log_text()[log_start:],
                         10, "已有请求的会话失效")
        A.wait_until(lambda: "[ddl] 丢弃过期响应" in inst.log_text()[log_start:],
                     15, "真实 DDL 响应到达后被丢弃")
        A.wait_until(lambda: "浏览会话已断开" in inst.log_text()[log_start:],
                     20, "浏览会话已断开")
        expect(not _ddl_text(frame), "断连后旧 DDL 正文无法回填")
        expect(not {"widgets", "widgets_empty"}.intersection(_labels(frame)),
               "断连不恢复同连接的失效默认表")
        expect(_counts(inst) == {**before, "ddl": before["ddl"] + 1},
               "发出在途刷新后，断连不再请求已失效的对象", _counts(inst))


def test_external_ddl_change_is_visible_on_next_visit(ui_instance):
    """外部 ALTER TABLE 加列后，主动刷新按新会话状态重新查列并展示。"""
    inst = _start(ui_instance, "insp_ddl_change", "--qa-tree-select", "widgets")
    with step("load_columns"):
        _wait_counts(inst, columns=1)
        A.find_one(_inspector(inst.frame()), role_in=("button",), name="qty · INTEGER", timeout=15)
        before = _counts(inst)

    with step("alter_table_externally"):
        con = sqlite3.connect(inst.db)
        try:
            con.execute("ALTER TABLE widgets ADD COLUMN new_marker TEXT")
            con.commit()
        finally:
            con.close()

    with step("refresh_and_read_new_column"):
        A.window_action(inst.frame(), "win.refresh")
        _wait_counts(inst, columns=before["columns"] + 1)
        panel = _inspector(inst.frame())
        A.find_one(panel, role_in=("button",), name="new_marker · TEXT", timeout=15)
        A.find_one(panel, role_in=("button",), name="qty · INTEGER", timeout=15)
        expected = {kind: count + (kind != "ddl") for kind, count in before.items()}
        expect(_counts(inst) == expected, "F5 各提交一个表信息请求", _counts(inst))
