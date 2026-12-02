"""Objects 列宽和本地适配功能。"""

from pathlib import Path
import tomllib

import adapter as A
import pytest
from ops import expect, step
from test_15_refresh_regressions import (
    _expect_filter_rpc,
    _objects_grid,
    _rpc_counts,
    _start,
    _submit_count,
    _wait_list_loaded,
)
from test_22_data_page_grid import header

pytestmark = pytest.mark.sql


def separator_fraction(title):
    metrics_path = Path(__file__).resolve().parents[3] / "docs/ui-specification/metrics.toml"
    with metrics_path.open("rb") as metrics:
        padding = tomllib.load(metrics)["tier"]["compact"]["table_grid_cell_padding"]
    bounds = A.Atspi.Component.get_extents(title, A.Atspi.CoordType.WINDOW)
    # GTK uses the full allocation for resizing. The sortable title exposes the
    # padded accessible bounds, so aim just inside the native separator hit area.
    return (bounds.width + padding - 2) / bounds.width


def test_objects_native_column_drag_and_fit(ui_instance):
    """A14.4: objects_page.table, objects_page.table.row.name."""
    inst = _start(ui_instance, "s24_width")
    frame = inst.frame()
    _wait_list_loaded(inst)
    ddl_before = _submit_count(inst, "ddl")
    name = "widgets_empty"

    def selected_row():
        return next((row for row in A.query(_objects_grid(frame), role_in=("table row",))
                     if name in A.nm(row).split() and "selected" in A.states(row)), None)

    A.mouse_click(A.find_one(_objects_grid(frame), role_in=("label",), name=name))
    A.wait_until(selected_row, 8, "列宽调整前的当前对象")
    A.wait_until(lambda: _submit_count(inst, "ddl") > ddl_before, 8, "单选预览已提交")
    for label in ("导航", "信息面板"):
        toggle = A.find_one(frame, role_in=("toggle button",), name=label)
        if "pressed" in A.states(toggle):
            A.click(toggle)
            A.wait_until(lambda: "pressed" not in A.states(toggle), 5, f"折叠{label}")

    before = _rpc_counts(inst)
    with step("drag_and_fit_native_separator"):
        title = header(_objects_grid(frame), "表名")
        with A.mouse_drag(title, horizontal_fraction=separator_fraction(title)) as drag:
            drag(offset=(15, 0))
            drag(offset=(30, 0))
        A.wait_until(lambda: "[objects.width] user 表名" in inst.log_text(), 8,
                     "原生拖动更新列宽")

        title = header(_objects_grid(frame), "表名")
        A.mouse_click(title, horizontal_fraction=separator_fraction(title), count=2)
        A.wait_until(lambda: "[objects.width] fit 表名" in inst.log_text(), 8,
                     "双击列头分隔线触发本地适配")
        expect(selected_row(), "拖动与适配保留选中对象")
        _expect_filter_rpc(inst, before, "调整列宽与适配")
