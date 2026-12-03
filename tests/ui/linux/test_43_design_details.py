"""S28-R1 native detail readouts and index header actions."""

import adapter as A
import pytest
from ops import step
from test_10_layout import pressed, resize
from test_22_data_page_grid import header
from test_28_sql_workspace_layout import _record
from test_38_objects_width import separator_fraction
from test_40_table_design import field_names, properties, read_schema
from test_42_design_constraints_options import assert_zero_ddl
from test_42_design_dependencies import open_table
from test_42_design_indexes import choose_index, index_grid, show_section

pytestmark = pytest.mark.sql


def test_index_ordered_detail_and_native_column_fit(ui_instance):
    """V28.7, table_design.indexes. Native resize and fit preserve the current index."""
    inst, page, before = open_table(
        ui_instance, "s28r1_index_detail", "index_choices",
        "CREATE TABLE index_choices(a INTEGER, b TEXT, PRIMARY KEY(a,b));"
        "CREATE INDEX ix_combo ON index_choices(b COLLATE NOCASE DESC, a ASC);",
        ["a", "b"],
    )
    indexes = show_section(page, "索引")
    choose_index(indexes, "ix_combo")
    with step("ordered_index_details_preserve_metadata"):
        detail = A.find_one(indexes, role_in=("grouping",), name="索引详情", timeout=8)
        parts = A.find_one(detail, role_in=("grouping",), name="键部件", timeout=8)
        A.find_one(parts, role_in=("label",), name="b", timeout=8)
        A.find_one(parts, role_in=("label",), name="降序", timeout=8)
        A.find_one(parts, role_in=("label",), name="a", timeout=8)
        A.find_one(parts, role_in=("label",), name="升序", timeout=8)
        A.find_one(detail, role_in=("label",), name_contains="NOCASE", timeout=8)

    with step("native_drag_and_fit_keep_selected_details"):
        def title():
            return header(index_grid(indexes), "名称")

        rpc_before = inst.log_text().count("[db-rpc]")
        column = title()
        with A.mouse_drag(column, horizontal_fraction=separator_fraction(column)) as drag:
            drag(offset=(15, 0))
            drag(offset=(45, 0))
        A.wait_until(lambda: "[design.index-width] user 名称" in inst.log_text(), 8,
                     "GTK 原生列分隔线响应拖动")
        column = title()
        A.mouse_click(column, horizontal_fraction=separator_fraction(column), count=2)
        A.wait_until(lambda: "[design.index-width] fit 名称" in inst.log_text(), 8,
                     "GTK 原生列分隔线双击适配")
        A.find_one(parts, role_in=("label",), name="b", timeout=8)
        assert inst.log_text().count("[db-rpc]") == rpc_before
        assert read_schema(inst.db) == before
        assert_zero_ddl(inst)


def test_field_resize_keeps_pending_text_and_focus(ui_instance):
    """V28.2, table_design.fields.properties. Window changes keep the in-flight edit."""
    inst, page, before = open_table(
        ui_instance, "s28r1_property_resize", "resize_fields",
        "CREATE TABLE resize_fields(a INTEGER, b TEXT);",
        ["a", "b"],
    )
    frame = inst.frame()
    A.wait_until(lambda: pressed(frame, "信息面板"), 10, "宽窗显示信息面板")
    editor = A.find_one(properties(page), role_in=("entry", "text"), name="名称", timeout=8)
    rpc_before = inst.log_text().count("[db-rpc]")

    def observe_form(stage):
        form = properties(page)
        boxes = {"form": form, "name": editor}
        for title in ("数据类型", "主键", "非空"):
            boxes[title] = A.find_one(form, role_in=("label",), name=title, timeout=8)
        allocations = {}
        for name, node in boxes.items():
            bounds = A.Atspi.Component.get_extents(node, A.Atspi.CoordType.WINDOW)
            allocations[name] = [bounds.x, bounds.y, bounds.width, bounds.height]
        _record(inst, "field property native allocation", stage=stage, allocations=allocations)

    with step("resize_preserves_the_native_property_editor"):
        A.mouse_click(editor)
        A.set_text(editor, "pendingname")
        A.wait_until(lambda: "focused" in A.states(editor), 8, "字段属性持有输入焦点")
        assert field_names(page) == ["a", "b"]
        observe_form("initial")
        for stage, width, height, inspector_visible in (
            ("compact", 840, 600, False), ("restored", 1440, 850, True)
        ):
            resize(width, height)
            A.wait_until(lambda: pressed(frame, "信息面板") == inspector_visible, 10,
                         "窗口缩放后信息面板状态已恢复")
            assert "focused" in A.states(editor)
            assert A.text_value(editor) == "pendingname"
            assert field_names(page) == ["a", "b"]
            observe_form(stage)
        A.press_keys("Return")
        A.wait_until(lambda: field_names(page) == ["pendingname", "b"], 10,
                     "输入提交后才改变草稿字段")
        assert inst.log_text().count("[db-rpc]") == rpc_before
        assert read_schema(inst.db) == before
        assert_zero_ddl(inst)
