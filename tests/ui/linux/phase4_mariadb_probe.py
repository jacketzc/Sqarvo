"""Fourth-batch regression against the disposable two-catalog MariaDB fixture."""

import json

import adapter as A
import ops
from test_14_inspector_no_cache import (
    _clipboard_text, _ddl_text, _inspector, _pane_button, _refresh_inspector,
)


def test_mariadb_preview_keeps_data_and_native_ddl_separate(ui_instance, monkeypatch):
    """inspector.object, inspector.object.ddl, inspector.object.info.refresh,
    status_bar.row2.sql, status_bar.row2.last_refresh.
    """
    monkeypatch.setenv("SQARVO_PHASE4_FIXTURE_PASSWORD", "sqarvo_test_only")
    inst = ui_instance("phase4_mariadb")
    profile = inst.home / "phase4-profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "name": "Phase 4 MariaDB", "host": "127.0.0.1", "port": 55306,
        "database": "sqarvo_test", "username": "sqarvo_test",
        "tls_mode": "disabled", "read_only": True,
    }), encoding="utf-8")
    inst.start(extra_args=(
        "--qa-profile", str(profile), "--qa-password-env", "SQARVO_PHASE4_FIXTURE_PASSWORD",
        "--qa-tree-expand", "sqarvo_test", "--qa-tree-expand", "Tables",
        "--lang", "zh", "--window-size", "1500x850",
    ))
    frame = inst.frame()
    ops.wait_connected(frame, "127.0.0.1:55306", timeout=35)
    nav = A.find_one(frame, role_in=("grouping",), name="导航")
    panel = _inspector(frame)
    status = A.find_one(frame, role_in=("grouping",), name="全局状态栏")

    def read_time():
        return A.description(A.find_one(status, role_in=("label",), name_contains="Last Refresh:"))

    def row(name, *, timeout=15):
        return ops.find_row(nav, exact_name=name, timeout=timeout)

    def choose(name, count=1):
        A.mouse_click(A.find_one(row(name), role_in=("label",), name=name), count=count)

    def ddl_definition(column):
        A.click(_pane_button(frame, "DDL"))
        return A.wait_until(
            lambda: text if (text := _ddl_text(frame)) and column in text else None,
            15, f"MariaDB returns DDL for {column}",
        )

    with ops.step("primary_table_data_and_definition"):
        choose("customers", 2)
        A.wait_until(
            lambda: any("MariaDB demo 1" in cells for cells in ops.data_rows(frame)),
            15, "primary MariaDB rows are present",
        )
        primary_ddl = ddl_definition("`name` varchar(80)")
        assert "Phase 4 synthetic primary catalog" in primary_ddl
        summary = A.wait_until(lambda: ops.sql_summary(frame), 12, "successful table summary")
        stamp = read_time()
        assert stamp
        title = A.nm(frame)

    with ops.step("same_named_catalog_preview"):
        ops.expand_tree_row(row("sqarvo_test"))
        A.wait_gone(lambda: row("customers", timeout=0), 10, "primary tree rows collapsed")
        ops.expand_tree_row(row("sqarvo_test_b"))
        ops.expand_tree_row(row("Tables"))
        choose("customers")
        restore = A.find_one(panel, role_in=("button",), name="返回当前对象", timeout=12)
        assert "pressed" in A.states(_pane_button(frame, "信息"))
        assert A.nm(frame) == title and ops.sql_summary(frame) == summary
        assert any("MariaDB demo 1" in cells for cells in ops.data_rows(frame))
        peer_ddl = ddl_definition("`peer_only` varchar(80)")
        assert "Phase 4 synthetic peer catalog" in peer_ddl and peer_ddl != primary_ddl
        A.find_one(panel, role_in=("label",), name="原生定义", timeout=15)
        A.click(A.find_one(panel, role_in=("button",), name="复制 DDL"))
        original = A.wait_until(_clipboard_text, 10, "copy native MariaDB DDL")
        assert "\n  `peer_only`" in original and "\n    `peer_only`" in peer_ddl
        assert original.replace("\n  ", "\n    ") == peer_ddl.replace(" = ", "=")

    with ops.step("refresh_inspector_without_reloading_the_active_table"):
        before = len(inst.log_text())
        _refresh_inspector(panel)
        A.wait_until(
            lambda: "exact=true" in inst.log_text()[before:] and _ddl_text(frame) == peer_ddl,
            15, "refresh completes a real read of the preview DDL",
        )
        calls = [line for line in inst.log_text()[before:].splitlines()
                 if line.startswith("[qa.rpc] dispatch ")]
        assert calls == ["[qa.rpc] dispatch GetDdl"]
        assert ops.sql_summary(frame) == summary and read_time() == stamp

    with ops.step("restore_primary_object_and_its_ddl_preference"):
        A.click(restore)
        A.wait_until(lambda: _ddl_text(frame) == primary_ddl, 15, "restore primary DDL page")
        assert A.nm(frame) == title and ops.sql_summary(frame) == summary
