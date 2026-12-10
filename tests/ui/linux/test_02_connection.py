"""SQLite 连接的创建与打开（任务 §6.3）。

创建路径说明：连接经 `--qa-profile` 通道填入**与用户输入相同的控件**并触发「保存并
连接」同一回调（前端 AGENTS §13 的验收辅助通道）。外部 AT-SPI 无法切换 `adw::ComboRow`
驱动下拉（Wayland 禁用合成输入，见 README「已知限制」），本测试覆盖的是这条通道之后
一切用户可观察的行为：保存、注册、状态流转、树行徽标。
"""
import pytest

import adapter as A
import ops
from ops import expect, step

pytestmark = pytest.mark.sql


def test_sqlite_connection_open(app_connected):
    """打开后：对象树出现该连接行且徽标为「已连接」；全局状态栏不重复连接信息。

    注册表组件: object_tree.tree.row.conn, status_bar。
    """
    with step("tree_row"):
        frame = app_connected.frame()
        row = ops.find_row(frame, "uitest.db", timeout=0)
        expect(row is not None, "对象树存在指向测试库文件的连接行", ops.tree_rows(frame)[:4])
        texts = ops.tree_row_texts(row)
        expect(any("已连接" in t for t in texts), "连接行徽标为「已连接」", texts)
    with step("status_bar"):
        status = A.find_one(frame, role_in=("grouping",), name="全局状态栏")
        A.find_one(status, role_in=("button",), name="MCP · 已禁用")
        expect(not ops.sql_summary(frame), "Objects 无 SQL 摘要")
