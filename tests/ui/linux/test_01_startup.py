"""启动态与主窗口可访问性（任务 §6.1、§6.2）。"""
import json

import pytest

import adapter as A
import ops
from ops import expect, step

pytestmark = pytest.mark.smoke


def test_startup_readiness(app_bare):
    """G17.01–03. 应用启动后仅显示 MCP 权限。

    注册表组件: startup, startup.workspace, status_bar。
    """
    with step("startup_ready"):
        expect(app_bare.app is not None, "应用出现在 AT-SPI 总线", app_bare.app)
        frame = app_bare.frame()
        expect(A.nm(frame).startswith("Sqarvo"), "主窗口标题以 Sqarvo 开头", A.nm(frame))
        status = A.find_one(frame, role_in=("grouping",), name="全局状态栏", timeout=30)
        A.find_one(status, role_in=("button",), name="MCP · 已禁用", timeout=15)
        expect(set(ops.labels(status)) <= {"MCP · 已禁用"}, "未连接时状态栏仅显示 MCP", ops.labels(status))
        expect(not ops.sql_summary(frame), "未连接时 SQL 摘要自然留白")
        navigation = A.find_one(frame, role_in=("grouping",), name="导航", timeout=10)
        A.find_one(navigation, role_in=("label",), name="连接")
        A.find_one(navigation, role_in=("label",),
                   name="用工具条的「连接」保存一条连接。保存后可在导航中找到它。", timeout=10)


def test_main_window_accessibility(app_bare):
    """主窗口可访问性与未连接时的查询入口。

    注册表组件: shell, startup.workspace, shell.toolbar.new_query, tabs.strip.new。
    """
    frame = app_bare.frame()
    connect = A.find_one(frame, role_in=("button",), name="连接", timeout=20)
    expect("sensitive" in A.states(connect), "「连接」按钮可用", A.states(connect))
    new_query = A.find_one(frame, role_in=("button",), name="新建查询", timeout=10)
    expect("sensitive" in A.states(new_query), "可创建未绑定查询")
    for name in ("Tables", "Views"):
        button = A.find_one(frame, role_in=("button",), name=name, timeout=10)
        expect("sensitive" not in A.states(button), f"「{name}」需要数据库目标")
    for name in ("Functions", "Queries"):
        expect(not A.query(frame, role_in=("button",), name=name), f"隐藏未实现的 {name}")


def test_connection_dialog_open_and_cancel(app_bare):
    """点「连接」打开新建连接对话框：驱动默认值与按钮齐备；「取消」可关闭。

    注册表组件: dialogs.connection, dialogs.connection.driver,
    dialogs.connection.actions.cancel。
    """
    with step("open_dialog"):
        frame = app_bare.frame()
        dlg = ops.open_connection_dialog(app_bare.app, frame)
        expect("新建连接" in A.nm(dlg), "对话框标题为「新建连接」", A.nm(dlg))
    with step("dialog_controls"):
        combo = A.find_one(dlg, role_in=("combo box",), name="驱动")
        expect(combo is not None, "存在「驱动」下拉", None)
        value = ops.dialog_driver_value(dlg)
        expect("MariaDB" in value or "mariadb" in value,
               "驱动默认预选 MariaDB（dialog.rs 默认值）", value)
        for name in ("测试连接", "保存并连接", "取消"):
            b = A.find_one(dlg, role_in=("button",), name=name)
            expect("sensitive" in A.states(b), f"「{name}」按钮可用", A.states(b))
    with step("cancel_closes"):
        ops.close_connection_dialog_via_cancel(dlg)
        expect(A.find_dialog(app_bare.app, "新建连接") is None,
               "取消后对话框关闭", A.find_dialog(app_bare.app, "新建连接"))


def test_save_and_connect_creates_another_profile_for_the_same_target(ui_instance):
    """注册表组件: dialogs.connection.actions.save。"""
    inst = ui_instance("duplicate_connection")
    legacy = inst.home / "config" / "sqarvo" / "Sqarvo" / "connections.json"
    legacy.parent.mkdir(parents=True)
    legacy.write_text(json.dumps({"version": 1, "connections": [{
        "name": inst.db.name, "driver": "sqlite", "host": "", "port": 0,
        "database": "", "username": "", "file_path": str(inst.db), "read_only": False,
        "tls_mode": "disabled", "credential_ref": "",
    }]}), encoding="utf-8")
    profile = inst.home / "profile.json"
    profile.write_text(json.dumps({"driver": "sqlite", "path": str(inst.db)}), encoding="utf-8")
    store = legacy.parent.parent / "connections.json"

    with step("test_existing_target_from_new_dialog"):
        inst.start(extra_args=("--qa-profile", str(profile), "--qa-action", "test"))
        frame = inst.frame()
        dialog = A.wait_dialog(inst.app, "新建连接")
        A.find_one(dialog, role_in=("label",), name_contains="连接成功：延迟", timeout=15)

    with step("save_duplicate_target"):
        original, = json.loads(store.read_text(encoding="utf-8"))["profiles"]
        alias = A.find_one(dialog, role_in=("text", "entry"), name="别名（可选）")
        A.set_text(alias, "同目标连接")
        A.click(A.find_one(dialog, role_in=("button",), name="保存并连接"))
        A.wait_gone(lambda: A.find_dialog(inst.app, "新建连接"), 15, "新档案保存后关闭对话框")
        ops.wait_connected(frame, "同目标连接")
        ops.find_row(frame, inst.db.name, exact_name=inst.db.name, timeout=10)
        profiles = json.loads(store.read_text(encoding="utf-8"))["profiles"]
        expect(len(profiles) == 2, "同一目标保存为两份档案", len(profiles))
        expect(original in profiles, "已有档案保留原 UUID 和内容")
        saved = next(item for item in profiles if item.get("display_name") == "同目标连接")
        expect(saved["profile_id"] != original["profile_id"] and saved["revision"] == 1,
               "新档案使用独立 UUID，初始 revision 为 1")
        expect(saved["host"] == original["host"], "两份档案指向同一 SQLite 文件")
