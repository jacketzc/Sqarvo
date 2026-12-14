"""Run explicitly against disposable s20_east/west databases on port 55420."""

import json
from pathlib import Path

import pytest

import adapter as A
import ops
from test_28_sql_workspace_layout import _record, _rpc
from test_29_sql_editor import _caret, _focus, _has_text
from test_30_sql_completion import _suggest


@pytest.mark.parametrize("driver", ("mariadb", "mysql"))
def test_mysql_family_from_completion(ui_instance, request, monkeypatch, driver):
    """tabs.query.editor. Show FROM and database candidates on both real protocol drivers."""
    option = "--d01-mariadb-fixture" if driver == "mariadb" else "--d02-mysql-fixture"
    path = request.config.getoption(option)
    if not path:
        pytest.skip(f"pass {option} for a disposable loopback server")
    fixture = json.loads(Path(path).read_text(encoding="utf-8"))
    profile = fixture.get("profile") or {
        **{key: fixture[key] for key in ("host", "port", "database", "username")},
        "driver": "mariadb",
        "tls_mode": "disabled",
    }
    assert profile["driver"] == driver and profile["host"] == "127.0.0.1"
    catalog = profile["database"]
    inst = ui_instance(f"from_completion_{driver}")
    profile_path = inst.home / "profile.json"
    profile_path.write_text(json.dumps(profile), encoding="utf-8")
    monkeypatch.setenv("SQARVO_FROM_FIXTURE_PASSWORD", fixture["password"])
    inst.start(extra_args=("--qa-profile", str(profile_path),
                           "--qa-password-env", "SQARVO_FROM_FIXTURE_PASSWORD", "--lang", "zh"))
    frame = inst.frame()
    ops.wait_connected(frame, f"127.0.0.1:{profile['port']}", timeout=30)
    page = ops.open_sql_page(frame)
    display_driver = "MariaDB" if driver == "mariadb" else "MySQL"
    A.find_one(frame, role_in=("label",), name=f"{display_driver} · {catalog}", timeout=15)

    editor = ops.write_sql(page, "SELECT ")
    _focus(editor)
    _caret(editor, len("SELECT "))
    A.press_keys("Shift_L", "8")
    _has_text(editor, "SELECT *")
    A.find_one(editor, name="FROM", timeout=8)
    A.press_keys("Tab")
    _has_text(editor, "SELECT * FROM")

    ops.write_sql(page, "SELECT * FRO")
    _caret(editor, len("SELECT * FRO"))
    A.press_keys("Shift_L", "m")
    A.find_one(editor, role_in=("list item",), timeout=8)
    A.press_keys("Tab")
    assert A.text_value(editor).startswith("SELECT * FROM ")

    ops.write_sql(page, "SELECT * FROM")
    _focus(editor)
    _caret(editor, len("SELECT * FROM"))
    A.press_keys("space")
    A.find_one(editor, role_in=("list item",), timeout=8)
    A.press_keys("Escape")

    sql = f"SELECT * FROM {catalog[:-1]}"
    editor, candidate = _suggest(inst, page, sql, len(sql), catalog)
    A.mouse_click(candidate)
    _has_text(editor, f"SELECT * FROM {catalog}")


def test_real_mariadb_catalog_context(ui_instance, monkeypatch):
    inst = ui_instance("s20mariadb")
    profile = inst.home / "profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": 55420,
        "database": "s20_east", "username": "s20_reader", "read_only": True,
        "tls_mode": "disabled",
    }))
    monkeypatch.setenv("SQARVO_S20_FIXTURE_PASSWORD", "synthetic_s20_only")
    inst.start(extra_args=("--qa-profile", str(profile), "--qa-password-env",
                           "SQARVO_S20_FIXTURE_PASSWORD", "--lang", "zh"))
    frame = inst.frame()
    ops.wait_connected(frame, "127.0.0.1:55420", timeout=35)
    nav = A.find_one(frame, role_in=("grouping",), name="导航")
    for catalog, field, other in (("s20_east", "east_amount", "west_amount"),
                                  ("s20_west", "west_amount", "east_amount")):
        row = ops.find_row(nav, "库", exact_name=catalog)
        A.mouse_click(A.find_one(row, role_in=("label",), name=catalog))
        page = ops.open_sql_page(frame)
        A.find_one(frame, role_in=("label",), name=f"MariaDB · {catalog}", timeout=12)
        before = _rpc(inst)
        sql = "SELECT o. FROM orders AS o"
        editor, _ = _suggest(inst, page, sql, sql.index(" FROM"), field)
        assert not [n for n in A.query(editor, name=other) if "showing" in A.states(n)]
        A.press_keys("Escape")
        _has_text(editor, sql)
        sql = f"SELECT * FROM {catalog}.ord"
        editor, _ = _suggest(inst, page, sql, len(sql), "orders")
        A.press_keys("Return")
        _has_text(editor, sql + "ers")
        calls = _rpc(inst)[len(before):]
        assert not {"Execute", "ExecuteQuery", "Connect", "Cancel"}.intersection(calls), calls


def test_mariadb_candidate_grammar_and_quoted_scopes(ui_instance, monkeypatch):
    """tabs.query.editor. Exact typed proposals across two real MariaDB catalogs."""
    from s20_mariadb_lifecycle_probe import start
    from test_30_sql_completion import _candidate_case

    inst, _, page = start(ui_instance, monkeypatch, "r1_mariadb")
    calls = _rpc(inst)
    clauses = ("SELECT", "FROM", "WHERE", "JOIN")
    _candidate_case(inst, page, 'SELECT * FROM `s20_east`.|', ("orders", "v_orders"),
                    clauses + ("s20_east", "ORDER", "NOW"), exact=True)
    _candidate_case(inst, page, 'SELECT * FROM `s20_west`.|', ("orders",),
                    clauses + ("v_orders",), exact=True)
    _candidate_case(inst, page, 'SELECT o.| FROM `s20_east`.orders AS o',
                    ("east_amount", "order_id"), clauses + ("west_amount", "o"), exact=True)
    _candidate_case(inst, page, 'SELECT o.| FROM `s20_west`.orders AS o',
                    ("west_amount", "order_id"), clauses + ("east_amount", "o"), exact=True)
    _candidate_case(inst, page, 'SELECT no| FROM orders', ("NOW",), clauses)
    _candidate_case(inst, page, 'SELECT * FROM orders WHERE ord|', ("order_id",), ("ORDER",),
                    exact=True)
    _candidate_case(inst, page, 'SELECT * FROM orders ORDER BY ord|', ("order_id",), ("ORDER",),
                    exact=True)
    metadata_calls = _rpc(inst)[len(calls):]
    assert set(metadata_calls) <= {"ListNodes", "GetColumns"}, metadata_calls
    _record(inst, "completion RPC", rpc=metadata_calls)
