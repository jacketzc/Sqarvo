"""Run explicitly with the isolated runner and the disposable MariaDB catalog fixture."""
import json

import adapter as A
import ops
from test_10_layout import client_size, layout_button, pressed, resize
from test_15_refresh_regressions import (
    _expect_filter_rpc, _objects_filter, _objects_grid, _objects_page, _rpc_counts,
    _status_texts, _wait_list_loaded,
)


def test_mariadb_objects_batch_columns_and_scope(ui_instance, monkeypatch):
    """A14.2–A14.7: objects_page.table, objects_page.table.columns,
    objects_page.table.row, objects_page.filter, shell.window, shell.layout, shell.toolbar.layout.
    """
    monkeypatch.setenv("SQARVO_S24_FIXTURE_PASSWORD", "sqarvo_ui_scope_test_only")
    inst = ui_instance("s24_mariadb_objects")
    profile = inst.home / "profile.json"
    profile.write_text(json.dumps({
        "driver": "mariadb", "host": "127.0.0.1", "port": 55306,
        "username": "sqarvo_ui_scope", "tls_mode": "disabled", "read_only": True,
    }))
    inst.start(extra_args=("--qa-profile", str(profile),
                           "--qa-password-env", "SQARVO_S24_FIXTURE_PASSWORD",
                           "--lang", "zh", "--window-size", "1440x800"))
    frame = inst.frame()
    ops.wait_connected(frame, "127.0.0.1:55306", timeout=35)
    nav = A.find_one(frame, role_in=("grouping",), name="导航")

    def browse(catalog):
        database = ops.find_row(nav, "库", exact_name=catalog, timeout=12)
        A.mouse_click(A.find_one(database, role_in=("label",), name=catalog))
        _wait_list_loaded(inst)

    def columns_button():
        return A.find_one(_objects_page(frame), role_in=("button", "toggle button", "menu button"),
                          name="列显隐", timeout=12)

    def sample_row():
        grid = _objects_grid(frame)
        return next((row for row in A.query(grid, role_in=("table row",))
                     if "s24_sample" in _status_texts(row)), None) if grid else None

    def sample_texts():
        row = sample_row()
        return _status_texts(row) if row else []

    browse("sqarvo_test_b")
    A.find_one(_objects_grid(frame), role_in=("label",), name="s24_sample", timeout=15)
    before = _rpc_counts(inst)
    with ops.step("batch_columns_are_optional_and_local"):
        A.mouse_click(columns_button())
        for label in ("行数", "存储大小", "创建时间", "修改时间", "备注"):
            option = A.find_one(frame, role_in=("check box",), name=label)
            assert "checked" not in A.states(option), label
            A.mouse_click(option)
            A.wait_until(lambda: "checked" in A.states(option), 8, f"显示可选列 {label}")
        A.press_keys("Escape")
        A.wait_until(lambda: "Peer S24 fixture" in sample_texts()
                     and any(value.startswith("约 ") for value in sample_texts()),
                     12, "显示真实备注和明确标记的估算行数")
        _expect_filter_rpc(inst, before, "MariaDB 列显隐")

    with ops.step("focus_restore_and_shrink_with_all_optional_columns"):
        focus, nav_label, inspector = "专注模式", "导航", "信息面板"
        A.click(layout_button(frame, focus))
        A.wait_until(lambda: pressed(frame, focus) and not pressed(frame, nav_label)
                     and not pressed(frame, inspector), 10, "进入专注模式后折叠两栏")
        resize(1500, 850)
        A.wait_until(lambda: client_size(frame) == (1500, 850), 10, "专注模式扩宽窗口")
        A.click(layout_button(frame, inspector))
        A.wait_until(lambda: not pressed(frame, focus) and pressed(frame, nav_label)
                     and pressed(frame, inspector), 10, "宽窗退出专注时恢复两栏")
        for panel in (nav_label, inspector):
            A.wait_until(lambda: any("showing" in A.states(region) for region in
                                     A.query(frame, role_in=("grouping",), name=panel)),
                         10, f"恢复后的{panel}可访问")

        resize(840, 600)
        A.wait_until(lambda: client_size(frame) == (840, 600), 10, "窗口从宽窗缩回正常最小尺寸")
        A.wait_until(lambda: pressed(frame, nav_label) and not pressed(frame, inspector),
                     10, "窄窗仍按布局策略折叠信息面板")
        A.click(layout_button(frame, focus))
        A.wait_until(lambda: pressed(frame, focus) and not pressed(frame, nav_label), 10,
                     "窄窗进入专注模式")
        A.mouse_click(columns_button())
        A.find_one(frame, role_in=("check box",), name="备注")
        A.press_keys("Escape")

        resize(1440, 800)
        A.wait_until(lambda: client_size(frame) == (1440, 800), 10, "窄窗可以再次扩宽")
        A.click(layout_button(frame, nav_label))
        A.wait_until(lambda: not pressed(frame, focus) and pressed(frame, nav_label)
                     and pressed(frame, inspector), 10, "导航按钮退出专注并恢复两栏")
        _expect_filter_rpc(inst, before, "MariaDB 专注、恢复和缩放")

    with ops.step("filtered_visible_selection"):
        A.press_keys("Control_L", "Shift_L", "f")
        A.set_text(_objects_filter(frame), "S24_SAMPLE")
        A.wait_until(lambda: "s24_sample" in sample_texts(), 12, "匹配已加载对象")
        A.press_keys("Down")
        A.press_keys("Control_L", "a")
        A.wait_until(lambda: sample_row() and "selected" in A.states(sample_row()), 12, "选中当前库的对象")

    with ops.step("same_name_in_another_catalog_is_not_selected"):
        browse("sqarvo_test")
        A.wait_until(lambda: "Primary S24 fixture" in sample_texts(), 12,
                     "同名对象使用当前库的真实批量元数据")
        assert "selected" not in A.states(sample_row())
        assert A.text_value(_objects_filter(frame)) == ""

    with ops.step("views_use_real_category_and_do_not_offer_table_columns"):
        browse("sqarvo_test_b")
        toolbar = A.find_one(frame, role_in=("grouping", "tool bar"), name="主工具条")
        A.click(A.find_one(toolbar, role_in=("button", "toggle button", "menu button"), name="Views"))
        A.find_one(_objects_grid(frame), role_in=("label",), name="s24_summary", timeout=15)
        assert "s24_sample" not in _status_texts(_objects_grid(frame))
        assert "备注" not in _status_texts(_objects_grid(frame))
