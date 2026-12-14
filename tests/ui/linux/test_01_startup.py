"""启动态与主窗口可访问性（任务 §6.1、§6.2）。"""
import json
import os
from pathlib import Path
import shlex
import signal
import subprocess

import pytest

import adapter as A
import ops
from ops import expect, step
from test_10_layout import _backend_pidfd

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


def test_handshake_stage_and_about(ui_instance, monkeypatch):
    """注册表组件: startup.loading.spinner, startup.loading.stage, dialogs.about,
    dialogs.about.app_info, dialogs.about.protocol, dialogs.about.diagnostics,
    dialogs.about.privacy_note, workspace.mcp_management。
    """
    inst = ui_instance("handshake_about")
    release_backend = inst.home / "start-backend"
    wrapper = inst.home / "backend-wrapper"
    backend = Path(os.environ["SQARVO_BACKEND_BIN"]).resolve()
    wrapper.write_text(
        "#!/bin/sh\n"
        f"while [ ! -e {shlex.quote(str(release_backend))} ]; do sleep 0.05; done\n"
        f"exec {shlex.quote(str(backend))} \"$@\"\n",
        encoding="utf-8",
    )
    wrapper.chmod(0o700)
    monkeypatch.setenv("SQARVO_BACKEND_BIN", str(wrapper))
    loading_title = "正在连接后端"
    about_title = "关于 Squarvo"
    handshake_pending = "后端：尚未握手完成"
    privacy = "本对话框只在本机显示，不含密码、凭据引用与 token。"

    def open_about(frame):
        A.window_action(frame, "win.about")
        return A.wait_dialog(inst.app, about_title)

    def close_about(dialog):
        close, = [button for button in A.query(dialog, role_in=("button",))
                  if A.nm(button) in ("关闭", "Close")]
        A.click(close)
        A.wait_gone(lambda: A.find_dialog(inst.app, about_title), 5, "关于对话框关闭")

    desktop = Path(os.environ["SQARVO_UI_BIN"])
    desktop_build = json.loads(subprocess.check_output(
        [desktop, "--build-info"], text=True, timeout=5,
    ))
    version = desktop_build["build_version"]
    expect(subprocess.check_output([desktop, "--version"], text=True, timeout=5).strip()
           == f"sqarvo-desktop {version}", "桌面自报版本与构建信息一致")
    backend_build = json.loads(subprocess.check_output(
        [backend, "--build-info"], text=True, timeout=5,
    ))
    expect(backend_build == desktop_build, "伴生后端和桌面来自同一构建")

    with step("stage_and_about_before_handshake"):
        inst.start(autoconnect=True, extra_args=("--lang", "zh"))
        frame = inst.frame()
        A.find_one(frame, role_in=("label",), name=loading_title, timeout=5)
        A.find_one(frame, role_in=("label",), name="等待后端就绪（最多 10 秒）…", timeout=5)
        spinner = A.find_one(frame, role_in=("progress bar",), name=loading_title)
        expect("busy" in A.states(spinner), "原生加载指示处于忙碌状态")
        connect = A.find_one(frame, role_in=("button",), name="连接")
        expect("sensitive" not in A.states(connect), "握手期间不可新建连接")
        dialog = open_about(frame)
        A.find_one(dialog, role_in=("label",), name=handshake_pending, timeout=3)
        A.find_one(dialog, role_in=("label",), name_contains="端点文件：")
        A.find_one(dialog, role_in=("label",), name=privacy)
        expect(not A.query(dialog, name_contains="后端版本："), "握手前没有后端版本")
        close_about(dialog)
        A.window_action(frame, "win.mcp-management")
        panel = A.wait_dialog(inst.app, "MCP 管理", timeout=3)
        A.find_one(panel, role_in=("label",), name="HTTP 服务状态不可用，后端未连接", timeout=3)
        ops.close_mcp_management(inst.app, panel)
        release_backend.touch()

    with step("about_reports_real_backend_and_no_token"):
        inst.wait_autoconnected()
        A.wait_gone(lambda: A.query(frame, name=loading_title), 5, "握手完成后退出加载页")
        dialog = open_about(frame)
        open_about(frame)
        expect(len(A.query(frame, role_in=("dialog",), name=about_title)) == 1,
               "再次触发关于动作时复用同一个对话框")
        for label in ("Sqarvo", f"版本 {version}", "后端诊断", privacy,
                      "轻量级原生数据库客户端（Linux 前端：GTK4 + libadwaita）"):
            A.find_one(dialog, role_in=("label",), name=label, timeout=3)
        endpoint = Path(inst.env["SQARVO_ENDPOINT_FILE"])
        info = json.loads(endpoint.read_text(encoding="utf-8"))
        expect(info["service_version"] == version and info["protocol_version"] == "v1",
               "后端握手保留 gRPC v1 并报告构建版本")
        A.find_one(dialog, role_in=("label",), name_contains=f"后端版本：{info['service_version']}（协议 v1，")
        A.find_one(dialog, role_in=("label",), name=f"后端进程：PID {info['pid']}（由前端启动：是）")
        A.find_one(dialog, role_in=("label",), name=f"端点文件：{endpoint}")
        A.find_one(dialog, role_in=("label",), name_contains="传输方式：")
        drivers = A.find_one(dialog, role_in=("label",), name_contains="已注册驱动：")
        expect(all(driver in A.nm(drivers) for driver in ("（sqlite）", "（mariadb）")),
               "显示后端返回的 SQLite 与 MariaDB 驱动", A.nm(drivers))
        A.find_one(dialog, role_in=("label",), name_contains="连接：")
        A.find_one(dialog, role_in=("label",), name_contains="标签会话（")
        expect(not A.query(dialog, name=handshake_pending), "握手后不显示等待提示")
        expect(all(info["token"] not in label for label in ops.labels(dialog)), "控件不展示端点令牌")
        close_about(dialog)


def test_main_window_accessibility(app_bare):
    """主窗口可访问性与未连接时的查询入口。

    注册表组件: shell, startup.workspace, shell.toolbar.new_query, tabs.strip.new。
    """
    frame = app_bare.frame()
    connect = A.find_one(frame, role_in=("button",), name="连接", timeout=20)
    A.wait_enabled(connect, 15, "握手后「连接」按钮可用")
    new_query = A.find_one(frame, role_in=("button",), name="新建查询", timeout=10)
    expect("sensitive" in A.states(new_query), "可创建未绑定查询")
    for name in ("Tables", "Views"):
        button = A.find_one(frame, role_in=("button",), name=name, timeout=10)
        expect("sensitive" not in A.states(button), f"「{name}」需要数据库目标")
    for name in ("Functions", "Queries"):
        expect(not A.query(frame, role_in=("button",), name=name), f"无数据库目标时隐藏 {name}")


def test_connection_dialog_open_and_cancel(app_bare):
    """点「连接」打开新建连接对话框：驱动默认值与按钮齐备；「取消」可关闭。

    注册表组件: dialogs.connection, dialogs.connection.header, dialogs.connection.driver,
    dialogs.connection.actions.cancel。
    """
    frame = app_bare.frame()
    with step("read_registered_drivers"):
        connect = A.find_one(frame, role_in=("button",), name="连接", timeout=15)
        A.wait_enabled(connect, 15, "握手后可新建连接")
        A.window_action(frame, "win.about")
        about = A.wait_dialog(app_bare.app, "关于 Squarvo")
        registry = A.find_one(about, role_in=("label",), name_contains="已注册驱动：")
        supported = {"mariadb", "mysql", "postgresql", "sqlserver", "sqlite"}
        registered = A.nm(registry).split("已注册驱动：", 1)[1].split("、")
        expected_options = {label for label in registered
                            if label.rsplit("（", 1)[-1].removesuffix("）") in supported}
        close, = [button for button in A.query(about, role_in=("button",))
                  if A.nm(button) in ("关闭", "Close")]
        A.click(close)
        A.wait_gone(lambda: A.find_dialog(app_bare.app, "关于 Squarvo"), 5, "关于对话框关闭")
    with step("open_dialog"):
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
    with step("registered_driver_options"):
        A.mouse_click(combo)

        def shown_options():
            return {A.nm(label) for row in A.query(combo, role_in=("list item",))
                    if "showing" in A.states(row)
                    for label in A.query(row, role_in=("label",))}

        A.wait_until(lambda: expected_options <= shown_options(), 5, "已注册驱动出现在下拉列表")
        expect(shown_options() == expected_options, "只列出已注册且有连接表单的驱动", shown_options())
        A.press_keys("Escape")
        A.wait_gone(lambda: "SQLite（sqlite）" in shown_options(), 5, "关闭驱动下拉列表")
    with step("cancel_closes"):
        host = A.find_one(dlg, role_in=("text", "entry"), name="主机")
        A.set_text(host, "localhost")
        ops.close_connection_dialog_via_cancel(dlg)
        expect(A.find_dialog(app_bare.app, "新建连接") is None,
               "取消后对话框关闭", A.find_dialog(app_bare.app, "新建连接"))
        dlg = ops.open_connection_dialog(app_bare.app, frame)
        host = A.find_one(dlg, role_in=("text", "entry"), name="主机")
        expect(A.text_value(host) == "127.0.0.1", "取消后新建对话框恢复默认值")
        A.press_keys("Escape")
        A.wait_gone(lambda: A.find_dialog(app_bare.app, "新建连接"), 5, "提交前可用 Escape 关闭")


def _select_form_option(combo, label):
    A.mouse_click(combo)
    option = A.wait_until(
        lambda: next((row for row in A.query(combo, role_in=("list item",))
                      if "showing" in A.states(row)
                      and A.query(row, role_in=("label",), name=label)), None),
        5, f"驱动表单的下拉选项「{label}」",
    )
    expect(A.Atspi.Selection.select_child(option.get_parent(), option.get_index_in_parent()),
           f"选中下拉选项「{label}」")
    A.press_keys("Return")


def test_connection_form_switch_validation_and_pending(ui_instance):
    """注册表组件: dialogs.connection.fields, dialogs.connection.fields.host,
    dialogs.connection.fields.port, dialogs.connection.fields.username,
    dialogs.connection.fields.database, dialogs.connection.fields.password,
    dialogs.connection.fields.tls, dialogs.connection.fields.file_path,
    dialogs.connection.fields.read_only, dialogs.connection.credential_note,
    dialogs.connection.actions, dialogs.connection.actions.test, dialogs.connection.header。
    """
    inst = ui_instance("connection_form").start(extra_args=("--lang", "zh"))
    dialog = ops.open_connection_dialog(inst.app, inst.frame())
    store = Path(inst.env["XDG_CONFIG_HOME"]) / "sqarvo" / "connections.json"
    original_store = store.read_bytes() if store.exists() else None
    test = A.find_one(dialog, role_in=("button",), name="测试连接")
    save = A.find_one(dialog, role_in=("button",), name="保存并连接")
    driver = A.find_one(dialog, role_in=("combo box",), name="驱动")

    def entry(name):
        return A.find_one(dialog, role_in=("text", "entry", "password text"), name=name)

    def status(message):
        return A.find_one(dialog, role_in=("label",), name=message, timeout=3)

    with step("server_fields_and_local_validation"):
        host, port, username = (entry(name) for name in ("主机", "端口", "用户名"))
        database = entry("数据库（可选：留空则连接后浏览所有库）")
        expect(A.text_value(database) == "", "库名默认留空")
        expect(A.text_value(host) == "127.0.0.1" and A.text_value(port) == "3306",
               "服务器型驱动填入默认主机与端口")
        status("密码只写入系统凭据库")
        expect(not A.query(dialog, name="数据库文件"), "服务器型驱动隐藏文件行")
        for control, value, message in (
            (host, "", "请填写主机"),
            (host, "127.0.0.1", "请填写用户名"),
            (port, "", "端口必须是 1-65535 之间的数字"),
            (port, "70000", "端口必须是 1-65535 之间的数字（当前：70000）"),
            (port, "3306", "请填写用户名"),
            (username, "sqarvo_ui", "请输入密码"),
        ):
            A.set_text(control, value)
            A.click(test)
            status(message)
            expect("sensitive" in A.states(test), "本地校验失败后仍可更正表单并重试")
        tls = A.find_one(dialog, role_in=("combo box",), name="TLS 模式")
        A.find_one(tls, role_in=("label",), name_contains="优先")
        _select_form_option(tls, "校验 CA（verify-ca，本驱动等同 verify-full）")
        status("本驱动无法只校验证书链：仍会校验主机名")
        A.set_text(host, "")
        A.set_text(port, "")

    with step("sqlite_fields_and_connection_test"):
        _select_form_option(driver, "SQLite（sqlite）")
        status("SQLite")
        for name in ("主机", "端口", "用户名", "密码", "TLS 模式", "密码只写入系统凭据库"):
            expect(not A.query(dialog, name=name), f"文件型驱动隐藏「{name}」")
        A.click(test)
        status("请填写数据库文件路径（例如 /home/me/app.db）")
        path = entry("数据库文件")
        missing = inst.home / "missing.db"
        A.set_text(path, str(missing))
        A.wait_until(lambda: A.text_value(path) == str(missing), 5, "读回缺文件路径")
        A.click(test)
        status(f"数据库文件不存在：{missing}（请选择已有文件，或先用 sqlite3 创建）")
        A.set_text(path, ":memory:")
        read_only = A.wait_until(
            lambda: next((switch for switch in A.query(dialog, role_in=("switch",), name="只读打开")
                          if "toggle" in A.action_names(switch)), None),
            5, "可操作的「只读打开」开关",
        )
        A.click(read_only)
        A.wait_until(lambda: "checked" in A.states(read_only), 5, "只读开关已开启")
        A.click(test)
        status("内存数据库（:memory:）不支持只读模式")
        A.set_text(path, str(inst.db))

    with step("pending_disables_every_input_and_restores_form"):
        endpoint = Path(inst.env["SQARVO_ENDPOINT_FILE"])
        pid = json.loads(endpoint.read_text(encoding="utf-8"))["pid"]
        alias = entry("别名（可选）")
        alias_row, path_row = (
            A.find_one(dialog, role_in=("list item",), name_contains=A.nm(control))
            for control in (alias, path)
        )
        read_only_row = next(switch for switch in A.query(dialog, role_in=("switch",), name="只读打开")
                             if not A.action_names(switch))
        controls = (test, save, driver, alias_row, path_row, read_only_row)
        with _backend_pidfd(pid, inst.proc.pid) as backend:
            signal.pidfd_send_signal(backend, signal.SIGSTOP)
            try:
                A.click(test)
                status("正在测试连接…")
                status("正在与数据库握手…")

                def enabled_controls():
                    return [A.nm(control) for control in controls if "sensitive" in A.states(control)]

                try:
                    A.wait_until(lambda: not enabled_controls(), 5, "请求在途时所有输入已禁用")
                except A.UIError:
                    expect(False, "请求在途时所有输入已禁用", enabled_controls())

                original = (A.text_value(alias), A.text_value(path))
                for control in (alias, path):
                    A.mouse_click(control)
                    A.press_keys("x")
                A.mouse_click(read_only)
                expect((A.text_value(alias), A.text_value(path)) == original,
                       "在途时真实输入不能修改别名或数据库文件")
                expect("checked" in A.states(read_only), "在途时真实点击不能修改只读状态")
            finally:
                signal.pidfd_send_signal(backend, signal.SIGCONT)
        A.find_one(dialog, role_in=("label",), name_contains="连接成功：延迟", timeout=10)
        status("SQLite")
        for control in controls:
            A.wait_enabled(control, 5)
        navigation = A.find_one(inst.frame(), role_in=("grouping",), name="导航")
        A.find_one(navigation, role_in=("label",),
                   name="用工具条的「连接」保存一条连接。保存后可在导航中找到它。", timeout=5)
        expect((store.read_bytes() if store.exists() else None) == original_store,
               "测试连接未写入私有档案存储")

    with step("switch_back_restores_server_defaults"):
        _select_form_option(driver, "MariaDB（mariadb）")
        status("MariaDB")
        expect(A.text_value(entry("主机")) == "127.0.0.1", "切回服务器型驱动恢复空主机")
        expect(A.text_value(entry("端口")) == "3306", "切回服务器型驱动恢复空端口")
        tls = A.find_one(dialog, role_in=("combo box",), name="TLS 模式")
        status("本驱动无法只校验证书链：仍会校验主机名")
        _select_form_option(tls, "必需（required）")
        A.wait_gone(lambda: A.query(tls, name="本驱动无法只校验证书链：仍会校验主机名"),
                    5, "切换到其他 TLS 档位时清除证书链提示")
        status("密码只写入系统凭据库")
        ops.close_connection_dialog_via_cancel(dialog)


def test_save_and_connect_creates_another_profile_for_the_same_target(ui_instance):
    """注册表组件: dialogs.connection.actions.save, dialogs.connection.actions.cancel。"""
    inst = ui_instance("duplicate_connection")
    legacy = inst.home / "config" / "sqarvo" / "Sqarvo" / "connections.json"
    legacy.parent.mkdir(parents=True)
    legacy.write_text(json.dumps({"version": 1, "connections": [{
        "name": inst.db.name, "driver": "sqlite", "host": "", "port": 0,
        "database": "", "username": "", "file_path": str(inst.db), "read_only": False,
        "tls_mode": "disabled", "credential_ref": "",
    }]}), encoding="utf-8")
    store = legacy.parent.parent / "connections.json"

    with step("test_existing_target_from_new_dialog"):
        inst.start(extra_args=("--lang", "zh"))
        frame = inst.frame()
        ops.find_row(frame, inst.db.name, exact_name=inst.db.name, timeout=15)
        original, = json.loads(store.read_text(encoding="utf-8"))["profiles"]
        dialog = ops.open_connection_dialog(inst.app, frame)
        driver = A.find_one(dialog, role_in=("combo box",), name="驱动")
        _select_form_option(driver, "SQLite（sqlite）")
        path = A.find_one(dialog, role_in=("text", "entry"), name="数据库文件", timeout=5)
        A.set_text(path, str(inst.db))
        A.click(A.find_one(dialog, role_in=("button",), name="测试连接"))
        A.find_one(dialog, role_in=("label",), name_contains="连接成功：延迟", timeout=15)
        expect(json.loads(store.read_text(encoding="utf-8"))["profiles"] == [original],
               "测试连接后私有存储仍只有原档案")

    with step("save_duplicate_target"):
        alias = A.find_one(dialog, role_in=("text", "entry"), name="别名（可选）")
        A.set_text(alias, "同目标连接")
        cancel = A.find_one(dialog, role_in=("button",), name="取消")
        endpoint = Path(inst.env["SQARVO_ENDPOINT_FILE"])
        pid = json.loads(endpoint.read_text(encoding="utf-8"))["pid"]
        with _backend_pidfd(pid, inst.proc.pid) as backend:
            signal.pidfd_send_signal(backend, signal.SIGSTOP)
            try:
                A.click(A.find_one(dialog, role_in=("button",), name="保存并连接"))
                A.find_one(dialog, role_in=("label",), name="正在保存密码并建立会话…", timeout=5)
                expect("sensitive" not in A.states(cancel), "保存结果未确认期间禁用取消")
                A.mouse_click(cancel)
                A.press_keys("Escape")
                with pytest.raises(A.UIError, match="timeout waiting for disappearance"):
                    A.wait_gone(lambda: A.find_dialog(inst.app, "新建连接"), 1, "在途保存关闭")
                expect(json.loads(store.read_text(encoding="utf-8"))["profiles"] == [original],
                       "伴生进程尚未结算时仍只有原档案")
            finally:
                signal.pidfd_send_signal(backend, signal.SIGCONT)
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


def test_sqlite_file_chooser_cancel_and_select(ui_instance):
    """注册表组件: dialogs.connection.fields.file_path。"""
    inst = ui_instance("sqlite_chooser").start(extra_args=("--lang", "zh"))
    form = ops.open_connection_dialog(inst.app, inst.frame())
    driver = A.find_one(form, role_in=("combo box",), name="驱动")
    _select_form_option(driver, "SQLite（sqlite）")
    row = A.find_one(form, role_in=("list item",), name_contains="数据库文件", timeout=5)
    path = A.find_one(row, role_in=("text", "entry"), name="数据库文件")
    browse = A.find_one(row, role_in=("button",))
    previous = str(inst.home / "unchanged.db")
    A.set_text(path, previous)
    title = "选择 SQLite 数据库文件"

    with step("cancel_does_not_change_database_file"):
        A.click(browse)
        A.wait_window(inst.app, title, timeout=10)
        A.press_keys("Escape")
        A.wait_gone(lambda: A.find_window(inst.app, title), 10, "取消关闭文件选择器")
        expect(A.text_value(path) == previous, "取消时保留原路径", A.text_value(path))

    with step("select_populates_database_file"):
        A.click(browse)
        chooser = A.wait_window(inst.app, title, timeout=10)
        A.press_keys("Control_L", "l")
        location = A.wait_until(
            lambda: next((control for control in A.query(chooser, role_in=("text", "entry"))
                          if {"focused", "editable"} <= A.states(control)), None),
            5, "文件选择器地址栏可编辑",
        )
        A.set_text(location, str(inst.db))
        A.press_keys("Return")
        A.wait_gone(lambda: A.find_window(inst.app, title), 10, "选择已有文件后关闭")
        A.wait_until(lambda: A.text_value(path) == str(inst.db), 5, "选择的文件回填表单")
        expect("选择数据库文件失败" not in inst.log_text(), "取消和选择均未记录错误")


def test_open_log_directory_unavailable(ui_instance):
    """注册表组件: shell.menu, shell.menu.open_log_directory。"""
    inst = ui_instance("missing_log_directory")
    (inst.home / "state" / "sqarvo").touch()
    inst.start(extra_args=("--lang", "zh"))
    frame = inst.frame()
    with step("log_directory_unavailable"):
        A.window_action(frame, "win.open-log-directory")
        dialog = A.wait_dialog(inst.app, "无法打开日志目录")
        A.find_one(dialog, role_in=("label",), name="日志目录不可用。", timeout=5)


def test_open_log_directory_uses_file_manager(ui_instance):
    """注册表组件: shell.menu.open_log_directory。"""
    inst = ui_instance("open_log_directory")
    desktop_id = "sqarvo-test-file-manager.desktop"
    applications = inst.home / "data" / "applications"
    applications.mkdir()
    received = inst.home / "received-uri"
    handler = inst.home / "file-manager"
    handler.write_text(
        "#!/bin/sh\n"
        f"printf '%s\\n' \"$1\" > {shlex.quote(str(received))}\n",
        encoding="utf-8",
    )
    handler.chmod(0o700)
    (applications / desktop_id).write_text(
        "[Desktop Entry]\nType=Application\nName=Test file manager\n"
        f"Exec=\"{handler}\" %u\nMimeType=inode/directory;\n",
        encoding="utf-8",
    )
    (inst.home / "config" / "mimeapps.list").write_text(
        f"[Default Applications]\ninode/directory={desktop_id};\n",
        encoding="utf-8",
    )
    inst.start(extra_args=("--lang", "zh"))
    frame = inst.frame()
    directory = inst.home / "state" / "sqarvo"
    with step("open_log_directory_in_file_manager"):
        A.wait_until(directory.is_dir, 5, "日志目录已创建")
        A.window_action(frame, "win.open-log-directory")
        A.wait_until(lambda: received.exists() and received.read_text().strip(), 5,
                     "默认文件管理器收到目录")
        actual = received.read_text().strip()
        expect(actual in (str(directory), directory.as_uri()), "打开本次实例的日志目录", actual)
