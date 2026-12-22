"""Opt-in promotional captures in the private Xvfb session only."""
import json
import os
from pathlib import Path
import subprocess
import sys
import threading

import adapter as A
import ops
import pytest
from conftest import RESULTS_DIR
from test_40_table_design import object_menu
from test_49_saved_queries import _button

DEMO = Path(__file__).resolve().parents[3] / "tools/demo"


def commerce(inst):
    inst.db = inst.home / "data/Northwind Commerce.sqlite"
    subprocess.run([sys.executable, DEMO / "generate.py", inst.db], check=True)
    return inst


def prepare(inst, scene):
    if scene == 3:
        profiles = inst.home / "config/sqarvo/Sqarvo/connections.json"
        profiles.write_text(json.dumps({"version": 1, "connections": [
            dict(name=name, alias=name, driver=driver, file_path="", host="localhost",
                 port=port, database="commerce", username="demo", read_only=True,
                 tls_mode="disabled", credential_ref="")
            for name, driver, port in [
                ("Analytics", "postgresql", 5432), ("Catalog", "mysql", 3306),
                ("Fulfillment", "mariadb", 3306), ("Reporting", "sqlserver", 1433)]
        ]}))
    if scene in (2, 8):
        query = inst.home / "Recent orders.sql"
        query.write_text((DEMO / "queries.sql").read_text().split(";")[0] + ";")
        return ["--qa-sql-file", str(query), "--qa-execute"]
    if scene == 5:
        return ["--qa-data-table", "products", "--qa-data-edit", "2:name:Willow Morning Blend"]
    if scene == 6:
        return ["--qa-tree-select", "orders", "--qa-inspector", "ddl"]
    if scene in (1, 3, 7):
        return ["--qa-tree-open", "orders"]
    return ["--qa-tree-select-group", "tables"]


def show(inst, frame, scene, en):
    if scene in (2, 8):
        A.wait_until(lambda: "结果读完，共 25 行" in inst.log_text(), 15, "orders query")
        if scene == 2:
            A.find_one(frame, role_in=("column header", "filler"), name="total_cents · INTEGER", timeout=10)
        if scene == 8:
            _button(frame, "Save Query")
            dialog = A.wait_dialog(inst.app, "Query Name")
            A.set_text(A.find_one(dialog, role_in=("entry", "text"), name="Query Name"), "Recent orders")
            _button(dialog, "Save")
            A.find_one(frame, role_in=("label",), name="Query saved", timeout=10)
    elif scene == 4:
        def label():
            return next((l for grid in A.query(frame, role_in=("tree table",))
                         for l in A.query(grid, role_in=("label",), name="orders")), None)
        A.wait_until(label, 15, "orders")
        menu = object_menu(frame, label, "ctx.design-table")
        A.mouse_click(A.find_one(menu, role_in=("menu item",), name="Design Table" if en else "设计表"))
        A.find_one(frame, name="Table Designer" if en else "表结构设计器", timeout=10)
        A.find_one(frame, name="customer_id", timeout=10)
    elif scene == 5:
        A.find_one(frame, role_in=("table cell",), name="Willow Morning Blend", timeout=15)
    elif scene == 6:
        A.wait_until(lambda: any("CREATE TABLE orders" in A.text_value(node)
                                 for node in A.query(frame, role_in=("text", "entry"))), 15, "orders DDL")
    else:
        A.wait_until(lambda: "已加载表 orders" in inst.log_text() and
                     "数据页已就绪" in inst.log_text(), 15, "orders table")
        if scene == 3:
            A.find_one(frame, name="Analytics", timeout=10)
        if scene == 7:
            _button(frame, "MCP · Disabled")
            A.wait_dialog(inst.app, "MCP Management")


@pytest.mark.parametrize("scene,lang", [(i, "en") for i in range(1, 9)] +
                         [(i, "zh") for i in (1, 2, 4)])
def test_capture(ui_instance, scene, lang):
    """tabs.query.editor, object_tree, table_design.workspace, workspace.mcp_management."""
    from PIL import ImageGrab
    assert os.environ.get("SQARVO_UI_SCREEN") == "1920x1280x24"
    inst = commerce(ui_instance(f"demo{scene}{lang}"))
    prefs = inst.home / "config/sqarvo/Sqarvo/window.json"
    prefs.parent.mkdir(parents=True)
    prefs.write_text(json.dumps(dict(version=2, tier="comfortable", language=lang,
                                     window_width=1200, window_height=800, maximized=True)))
    inst.start(autoconnect=True, extra_args=["--lang", lang, "--qa-tree-expand", "main",
                                           *prepare(inst, scene)])
    frame = inst.frame()
    ops.wait_connected(frame, inst.db.name, status="Connected" if lang == "en" else "已连接")
    show(inst, frame, scene, lang == "en")
    # The initial pointer and the Design Table menu both leave the pointer over
    # grid cells. Park it on the static sidebar heading, outside the data grid.
    if scene in (1, 2, 3, 4, 5):
        heading = A.find_one(frame, role_in=("label",),
                             name="连接" if lang == "zh" else "Connections", timeout=10)
        A.mouse_move(heading)
        A.press_keys("Control_L")  # Dismiss any tooltip left by the previous hover.
    for theme in ("dark", "light"):
        A.window_action(frame, f"win.theme-{theme}")
        A.wait_until(lambda: json.loads(prefs.read_text()).get("theme") == theme, 8, theme)
        # Allow the compositor to present the frame after the preference is persisted.
        threading.Event().wait(0.6)
        A.wait_gone(lambda: any("showing" in A.states(tip) for tip in
                                A.query(inst.app, role_in=("tool tip", "tooltip"))),
                    5, "no active tooltip")
        ImageGrab.grab(xdisplay=os.environ["DISPLAY"]).save(RESULTS_DIR / f"s{scene:02}-{lang}-{theme}.png")
