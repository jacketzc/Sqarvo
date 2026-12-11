"""V03 SQLite 文件打开。"""

import json
import os
import shlex
import subprocess
import sys

import pytest

import adapter as A
import ops
from conftest import _make_sqlite_db
from ops import expect, step


def _open_again(instance, *paths):
    subprocess.run(
        [instance.proc.args[0], "--qa-exit-after-ms", "30000", "--", *map(str, paths)],
        cwd=instance.home, env=instance.env, check=True, timeout=10,
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
    )


def _dialog(instance, name):
    return A.wait_dialog(instance.app, name)


def test_cold_and_running_file_open(ui_instance):
    """dialogs.connection, dialogs.connection.driver, dialogs.connection.fields.alias,
    dialogs.connection.fields.file_path, object_tree.tree
    """
    instance = ui_instance("SqliteOpen")
    path = instance.db.rename(instance.db.with_name("Open test.sqlite3"))
    before = path.read_bytes()
    instance.start(extra_args=(str(path),))
    with step("cold_open_prefill"):
        dialog = _dialog(instance, "新建连接")
        expect("SQLite" in ops.dialog_driver_value(dialog), "SQLite 已预选")
        for name, value in (("数据库文件", str(path)), ("别名（可选）", path.name)):
            entry = A.find_one(dialog, name=name, role_in=("text", "entry"))
            expect(A.text_value(entry) == value, f"{name} 已预填", A.text_value(entry))
        expect(ops.find_row(instance.frame(), path.name) is None, "打开时不保存连接")
        A.click(A.find_one(dialog, role_in=("button",), name="保存并连接"))
        expect(ops.find_row(instance.frame(), path.name, timeout=15) is not None,
               "显式保存后出现连接行")
    with step("running_open_duplicate"):
        frame = instance.frame()
        A.window_action(frame, "win.clear-selection")
        target = f"目标：{path.name}"
        A.wait_gone(lambda: A.query(frame, role_in=("label",), name=target),
                    timeout=5, what="清除原导航目标")
        link = path.with_name("alias.db")
        link.symlink_to(path)
        _open_again(instance, link)
        dialog = _dialog(instance, "打开 SQLite 文件")
        A.click(A.find_one(dialog, role_in=("push button", "button"), name="定位连接"))
        A.wait_gone(lambda: A.find_dialog(instance.app, "打开 SQLite 文件"),
               timeout=5, what="关闭重复提示")
        A.find_one(frame, role_in=("label",), name=target, timeout=5)
        expect(ops.find_row(instance.frame(), "alias.db") is None, "不生成重复连接")
        expect(path.read_bytes() == before, "快速打开不修改数据库")


def test_invalid_and_multiple_files(ui_instance):
    """dialogs.connection, object_tree.tree"""
    instance = ui_instance("InvalidSqlite")
    invalid = instance.db.with_name("invalid.sqlite")
    invalid.write_text("This is not a database.", encoding="utf-8")
    instance.start(extra_args=(str(invalid),))
    with step("invalid_header"):
        dialog = _dialog(instance, "打开 SQLite 文件")
        A.find_one(dialog, name="文件不是有效的 SQLite 数据库。")
        A.click(A.find_one(dialog, name="知道了", role_in=("push button", "button")))
        A.wait_gone(lambda: A.find_dialog(instance.app, "打开 SQLite 文件"), timeout=5,
                    what="关闭无效文件提示")
    with step("multiple_files"):
        _open_again(instance, instance.db, invalid)
        dialog = _dialog(instance, "打开 SQLite 文件")
        A.find_one(dialog, name="请逐个打开 SQLite 文件。", timeout=5)
        expect(invalid.read_text(encoding="utf-8") == "This is not a database.",
               "无效文件保持原样")


_DRAG_SOURCE = """
import sys
import gi
gi.require_version("Gtk", "4.0")
gi.require_version("Gdk", "4.0")
from gi.repository import Gdk, Gio, GLib, Gtk

app = Gtk.Application()
def activate(app):
    window = Gtk.ApplicationWindow(application=app, title="SQLite fixture")
    window.set_default_size(260, 100)
    label = Gtk.Label(label="Drag SQLite fixture")
    uri = Gio.File.new_for_path(sys.argv[1]).get_uri()
    data = GLib.Bytes.new((uri + chr(13) + chr(10)).encode())
    content = Gdk.ContentProvider.new_for_bytes("text/uri-list", data)
    pointer = Gtk.GestureClick(propagation_phase=Gtk.PropagationPhase.CAPTURE)

    def begin(controller, *_):
        # Begin a native file-manager drag on the private X11 display.
        device = controller.get_current_event_device()
        drag = Gdk.Drag.begin(window.get_surface(), device, content, Gdk.DragAction.COPY, 0, 0)
        if drag is None:
            print("drag could not begin", flush=True)
            return
        window.drag = drag
        Gtk.DragIcon.get_for_drag(drag).set_child(Gtk.Label(label="SQLite fixture"))
        print("drag-begin", flush=True)
        drag.connect("notify::selected-action", lambda drag, _: print(
            f"selected={int(drag.get_selected_action())}", flush=True))
        drag.connect("dnd-finished", lambda *_: print("drag-end", flush=True))
        drag.connect("cancel", lambda _drag, reason: print(f"drag-cancel {reason}", flush=True))

    pointer.connect("pressed", begin)
    window.add_controller(pointer)
    window.set_child(label)
    window.present()
app.connect("activate", activate)
app.run([])
"""


def _seed_profile(instance, profile_path):
    legacy = instance.home / "config" / "sqarvo" / "Sqarvo" / "connections.json"
    legacy.parent.mkdir(parents=True)
    legacy.write_text(json.dumps({"version": 1, "connections": [{
        "name": "URI profile", "alias": "URI profile", "driver": "sqlite",
        "host": "", "port": 0, "database": "", "username": "",
        "file_path": profile_path,
        "read_only": False, "tls_mode": "disabled", "credential_ref": "",
    }]}), encoding="utf-8")


@pytest.mark.parametrize("profile_path", [
    None,
    "file::memory:?cache=shared",
    "file:drop-fixture?mode=memory&cache=shared",
], ids=["empty-tree", "uri-memory", "uri-named-memory"])
def test_drop_file_onto_object_tree(ui_instance, profile_path):
    """object_tree.tree, dialogs.connection, dialogs.connection.fields.file_path"""
    instance = ui_instance("DropSqlite")
    if profile_path is not None:
        _seed_profile(instance, profile_path)
    before = instance.db.read_bytes()
    instance.start()
    if profile_path is None:
        tree = A.find_one(instance.frame(), name="还没有保存的连接", role_in=("grouping",),
                          timeout=15)
    else:
        tree = ops.find_row(instance.frame(), "URI profile", exact_name="URI profile", timeout=15)
    tree_origin = A._pointer_origin()
    log = instance.home / "drag-source.log"
    with log.open("w") as output, subprocess.Popen(
        [sys.executable, "-c", _DRAG_SOURCE, str(instance.db)],
        env=instance.env, stdout=output, stderr=output,
    ) as source:
        source_origin = target = None
        try:
            with step("drop_sqlite_file"):
                app = A.wait_app("", pid=source.pid)
                window = A.wait_window(app, "SQLite fixture")
                label = A.find_one(window, role_in=("label",), name="Drag SQLite fixture")
                A.wait_until(lambda: "active" in A.states(window), 5, "夹具窗口已激活")
                x, y = target = A._pointer_target(tree, 0.5, client_origin=tree_origin)
                sx, sy = source_origin = A._pointer_origin()
                with A.mouse_drag(label) as move:
                    A.wait_until(lambda: "drag-begin" in log.read_text(), 5, "GTK 开始文件拖放")
                    move(offset=(100, 0))
                    offset = 0

                    def accepted():
                        # Xdnd exchanges position and status over separate X11 events.
                        nonlocal offset
                        offset = 2 - offset
                        move(surface_point=(x - sx, y - sy + offset))
                        return "selected=1" in log.read_text()

                    A.wait_until(accepted, 5, "对象树接受 COPY")
                A.wait_until(lambda: "drag-end" in log.read_text(), 5, "GTK 完成文件拖放")
                dialog = _dialog(instance, "新建连接")
                entry = A.find_one(dialog, name="数据库文件", role_in=("text", "entry"))
                expect(A.text_value(entry) == str(instance.db), "拖放预填数据库路径")
                expect(instance.db.read_bytes() == before, "拖放不修改数据库")
                if profile_path is not None:
                    store = instance.home / "config" / "sqarvo" / "connections.json"
                    profiles = json.loads(store.read_text())["profiles"]
                    expect([profile["file_path"] for profile in profiles] == [profile_path],
                           "保留原 URI，预填不自动建档")
        except A.UIError as error:
            expect(False, str(error), f"{log.read_text()}source={source_origin} target={target}")
        finally:
            source.terminate()


@pytest.mark.parametrize("action", ["测试连接", "保存并连接"], ids=["test", "save"])
def test_replaced_file_cannot_be_tested_or_saved(ui_instance, action):
    """dialogs.connection, dialogs.connection.fields.file_path, dialogs.connection.status"""
    instance = ui_instance("ReplacedSqlite")
    instance.start(extra_args=(str(instance.db),))
    dialog = _dialog(instance, "新建连接")
    with step("replace_after_prefill"):
        replacement = instance.db.with_name("replacement.db")
        _make_sqlite_db(replacement)
        original = instance.db.rename(instance.db.with_name("original.db"))
        replacement.rename(instance.db)
        before = instance.db.read_bytes()
        A.click(A.find_one(dialog, role_in=("button",), name=action))
        A.find_one(dialog, role_in=("label",),
                   name_contains="所选 SQLite 文件已更换", timeout=10)
        store = instance.home / "config" / "sqarvo" / "connections.json"
        expect(not store.exists() or not json.loads(store.read_text())["profiles"], "替换文件未建档")
        expect(original.exists() and instance.db.read_bytes() == before, "两个文件均保持原样")


def test_corrupt_sqlite_signature_rejected_at_open(ui_instance):
    """dialogs.connection, object_tree.tree"""
    instance = ui_instance("CorruptSqlite")
    content = bytearray(instance.db.read_bytes())
    content[100] = 0xff  # Corrupt the schema B-tree page data with a valid SQLite header.
    instance.db.write_bytes(content)
    instance.start(extra_args=(str(instance.db),))
    with step("corrupt_schema_disclosed_before_prefill"):
        dialog = _dialog(instance, "打开 SQLite 文件")
        A.find_one(dialog, name="文件不是有效的 SQLite 数据库。")
        expect(A.find_dialog(instance.app, "新建连接") is None, "损坏数据库不预填")
        expect(instance.db.read_bytes() == content, "损坏文件保持原样")


@pytest.mark.parametrize("profile_path", [
    "file:uitest%2Edb?mode=ro",
    "file:uitest%2Edb?cache=private&%6dode=r%77c",
    "file:uitest%2Edb?mode=ro&%76fs=unix%2Dnone",
    "file:uitest%2Edb?mode=ro&vfs=memdb",
    "uitest.db",
], ids=["uri-ro", "uri-rwc", "uri-unix-none", "uri-unverified", "literal"])
def test_relative_sqlite_path_and_hardlink_locate_existing_profile(ui_instance, monkeypatch, profile_path):
    """dialogs.connection, object_tree.tree"""
    instance = ui_instance("RelativeSqliteUri")
    _seed_profile(instance, profile_path)
    # Put the backend in a different working directory from the desktop.
    backend_cwd = instance.db.parent
    assert not (instance.home / instance.db.name).exists()
    wrapper = instance.home / "backend-fixture"
    backend = shlex.quote(os.environ["SQARVO_BACKEND_BIN"])
    wrapper.write_text(
        f'#!/bin/sh\ncd {shlex.quote(str(backend_cwd))} || exit 1\nexec {backend} "$@"\n',
        encoding="utf-8",
    )
    wrapper.chmod(0o700)
    monkeypatch.setenv("SQARVO_BACKEND_BIN", str(wrapper))
    hardlink = instance.db.with_name("hardlink.sqlite3")
    hardlink.hardlink_to(instance.db)
    instance.start(extra_args=(str(hardlink),))
    with step("relative_path_matches_hardlink"):
        dialog = _dialog(instance, "打开 SQLite 文件")
        if profile_path.endswith("vfs=memdb"):
            A.find_one(dialog, name_contains="无法确认已有 SQLite 档案是否指向此文件。")
            expect(A.find_dialog(instance.app, "新建连接") is None, "身份未验证时停止查重")
            return
        A.click(A.find_one(dialog, role_in=("button",), name="定位连接"))
        frame = instance.frame()
        row = ops.find_row(frame, "URI profile", exact_name="URI profile", timeout=5)
        A.wait_until(lambda: "selected" in A.states(row), 5, "定位已有的离线连接行")
        expect(A.find_dialog(instance.app, "新建连接") is None, "命中已有档案")

        store = instance.home / "config" / "sqarvo" / "connections.json"
        expect(json.loads(store.read_text())["profiles"][0]["file_path"] == profile_path,
               "定位后仍保留已有档案的原始 URI 或路径")
