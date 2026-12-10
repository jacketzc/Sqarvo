"""MariaDB table data capability against a disposable MyISAM fixture."""

import json

import adapter as A
import ops
from test_22_data_page_grid import row_cell
from test_24_data_page_editing import write_browse_counts


def test_myisam_data_browses_without_entering_edit_mode(ui_instance, monkeypatch):
    """data_page.badges, data_page.grid, data_page.toolbar.status_cluster."""
    port = 56311
    monkeypatch.setenv("SQARVO_Q1_MARIADB_PASSWORD", "sqarvo_test_only")
    inst = ui_instance("q1_myisam_table_data")
    profile = inst.home / "q1-myisam-profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "name": "Q1 MariaDB", "host": "127.0.0.1", "port": port,
        "database": "sqarvo_test", "username": "sqarvo_test", "tls_mode": "disabled",
    }), encoding="utf-8")
    inst.start(extra_args=(
        "--qa-profile", str(profile), "--qa-password-env", "SQARVO_Q1_MARIADB_PASSWORD",
        "--qa-tree-expand", "sqarvo_test", "--qa-tree-expand", "Tables",
        "--qa-tree-activate", "q1_ui_myisam", "--lang", "zh",
    ))
    frame = inst.frame()
    ops.wait_connected(frame, f"127.0.0.1:{port}", timeout=35)
    data = A.find_one(frame, role_in=("panel",), name="q1_ui_myisam", timeout=20)
    cell = row_cell(data, "q1-myisam-row")

    with ops.step("native_engine_read_only_prevents_local_and_remote_edits"):
        before = write_browse_counts(inst)
        badge = A.find_one(data, role_in=("label",), name="只读", timeout=10)
        assert "未声明支持行编辑" in A.description(badge)
        A.mouse_click(cell)
        A.press_keys("F2")
        status = A.find_one(data, role_in=("grouping",), name="操作状态")
        A.find_one(status, role_in=("label",), name_contains="未声明支持行编辑")
        assert not A.query(data, role_in=("entry", "text"), name="格内值")
        assert write_browse_counts(inst) == before


def test_catalog_picker_preserves_leading_space_in_native_catalog(ui_instance, monkeypatch):
    """tabs.query.database_picker: selection and Execute address the exact native catalog."""
    plain = "q1 catalog"
    padded = " " + plain
    monkeypatch.setenv("SQARVO_Q1_MARIADB_PASSWORD", "sqarvo_test_only")
    inst = ui_instance("q1_native_catalog")
    profile = inst.home / "q1-catalog-profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "name": "Q1 MariaDB", "host": "127.0.0.1", "port": 56311,
        "database": plain, "username": "sqarvo_test", "tls_mode": "disabled",
    }), encoding="utf-8")
    inst.start(extra_args=(
        "--qa-profile", str(profile), "--qa-password-env", "SQARVO_Q1_MARIADB_PASSWORD",
        "--lang", "zh", "--window-size", "1440x800",
    ))
    frame = inst.frame()
    ops.wait_connected(frame, "127.0.0.1:56311", timeout=35)
    page = ops.open_sql_page(frame)
    picker = A.find_one(page, role_in=("combo box",), name=plain, timeout=15)
    A.wait_enabled(picker, 15, "MariaDB catalog picker is ready")

    def native_readback(catalog, marker):
        ops.write_sql(page, "SELECT CONCAT('[', DATABASE(), ']'), owner FROM q1_catalog_ui")
        ops.execute_sql(page)
        A.find_one(page, role_in=("table cell",), name=marker, timeout=15)
        assert any({f"[{catalog}]", marker} <= set(row) for row in ops.wait_query_done(page))

    with ops.step("picker_switch_confirms_the_native_identifier_with_leading_space"):
        native_readback(plain, "plain-catalog-row")
        A.mouse_click(picker, horizontal_fraction=0.65, vertical_fraction=0.8)
        A.wait_until(lambda: "expanded" in A.states(picker), 8, "catalog popup expanded")

        def entries():
            names = [label.get_name() for item in A.query(picker, role_in=("list item",))
                     for label in A.query(item, role_in=("label",))
                     if "showing" in A.states(label)]
            return names if plain in names and padded in names else None

        names = A.wait_until(entries, 12, "two exact MariaDB catalog names in the popup")
        before = inst.log_text().count("执行切库（SetSessionContext）")
        A.press_keys("Home")
        for _ in range(names.index(padded)):
            A.press_keys("Down")
        A.press_keys("Return")
        A.wait_until(
            lambda: f"已切到库 {padded}（服务端真值：{padded}）" in inst.log_text()
            and picker.get_name() == padded,
            15, "picker and SetSessionContext response preserve the leading space",
        )
        assert inst.log_text().count("执行切库（SetSessionContext）") == before + 1
        native_readback(padded, "padded-catalog-row")

    with ops.step("execute_uses_exact_selection_after_sql_changes_the_server_catalog"):
        ops.write_sql(page, "USE `q1 catalog`")
        ops.execute_sql(page)
        A.wait_until(lambda: picker.get_name() == plain, 15, "server truth follows explicit USE")
        native_readback(padded, "padded-catalog-row")
        A.wait_until(lambda: picker.get_name() == padded, 15, "Execute restored the exact selection")
