"""Exercise MySQL through the isolated Linux desktop and its companion backend."""
import json

import pytest

import adapter as A
import ops
from test_21_data_page_top_toolbar import button


def test_mysql_catalog_and_transaction_choices(ui_instance, request, monkeypatch):
    """object_tree.tree.row.catalog, objects_page.table, data_page.txn_chooser, tabs.query.state."""
    config = request.config.getoption("--d02-mysql-fixture")
    if not config:
        pytest.skip("pass --d02-mysql-fixture for a disposable MySQL 8.0 or 8.4 server")
    with open(config, encoding="utf-8") as source:
        fixture = json.load(source)
    profile = fixture["profile"]
    primary = profile["database"]
    peer = fixture["peer_database"]
    assert profile["driver"] == "mysql" and profile["host"] == "127.0.0.1"
    assert primary != peer

    monkeypatch.setenv("SQARVO_D02_MYSQL_UI_PASSWORD", fixture["password"])
    inst = ui_instance("d02_mysql")
    profile_file = inst.home / "mysql.json"
    profile_file.write_text(json.dumps(profile), encoding="utf-8")
    inst.start(extra_args=("--qa-profile", str(profile_file),
                           "--qa-password-env", "SQARVO_D02_MYSQL_UI_PASSWORD",
                           "--lang", "zh", "--window-size", "1440x800"))
    frame = inst.frame()
    navigation = A.find_one(frame, role_in=("grouping",), name="导航", timeout=30)

    def select_catalog(catalog):
        row = ops.find_row(navigation, "库", exact_name=catalog, timeout=15)
        A.mouse_click(A.find_one(row, role_in=("label",), name=catalog))

    with ops.step("mysql_uses_its_own_isolation_choices"):
        select_catalog(primary)
        objects = A.find_one(frame, role_in=("grouping",), name="Objects", timeout=15)
        table = A.find_one(objects, role_in=("label",), name="d06_same", timeout=15)
        A.mouse_click(table, count=2)
        A.find_one(frame, role_in=("table cell",), name="primary-fixture", timeout=20)
        A.click(button(frame, "开始事务"))
        cancel = button(frame, "取消（不开始事务）")
        names = [A.nm(choice).upper()
                 for choice in A.query(frame, role_in=("check box", "radio button"))
                 if "sensitive" in A.states(choice)]
        for level in ("READ UNCOMMITTED", "READ COMMITTED", "REPEATABLE READ", "SERIALIZABLE"):
            assert any(level in name for name in names), names
        A.click(cancel)

    with ops.step("mysql_reads_the_exact_native_catalog_and_version"):
        for catalog, payload in ((primary, "primary-fixture"), (peer, "peer-fixture")):
            select_catalog(catalog)
            page = ops.open_sql_page(frame)
            A.find_one(frame, role_in=("label",), name=f"MySQL · {catalog}", timeout=15)
            ops.write_sql(page, "SELECT DATABASE(), VERSION(), payload FROM d06_same")
            ops.execute_sql(page)
            assert any({catalog, fixture["version"], payload} <= set(row)
                       for row in ops.wait_query_done(page))
