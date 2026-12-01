"""S20 editor-local find, replace, go-to and format in the shipped GTK widget."""
import pytest

import adapter as A
import ops
from test_03_sql import _select_sql
from test_28_sql_workspace_layout import _control, _rpc, _selection
from test_29_sql_editor import _focus, _has_text, _start, _option_menu

pytestmark = pytest.mark.sql


def test_editor_panel_replacement_and_navigation(ui_instance):
    inst = ui_instance("s20find")
    _, page = _start(inst, connected=False)
    sql = "cat CAT scatter\ncat"
    editor = ops.write_sql(page, sql)
    _focus(editor)
    before = _rpc(inst)
    A.press_keys("Control_L", "h")
    find = _control(page, "查找文本", "text", "entry")
    A.set_text(find, "cat")
    _control(page, "4 处匹配", "label")
    A.mouse_click(_control(page, "全词", "check box"))
    _control(page, "3 处匹配", "label")
    A.mouse_click(_control(page, "区分大小写", "check box"))
    _control(page, "2 处匹配", "label")
    A.click(_control(page, "下一处", "button"))
    first = A.wait_until(lambda: _selection(editor)[0], 5, "下一处选择第一个命中")
    A.click(_control(page, "上一处", "button"))
    A.wait_until(lambda: _selection(editor)[0] and _selection(editor)[0] != first, 5,
                 "上一处回绕到另一个命中")
    A.set_text(_control(page, "替换文本", "text", "entry"), "lion")
    A.click(_control(page, "替换", "button"))
    A.wait_until(lambda: A.text_value(editor).count("lion") == 1, 5, "单次替换")
    A.press_keys("Escape")
    A.press_keys("Control_L", "z")
    _has_text(editor, sql)
    A.press_keys("Control_L", "h")
    A.click(_control(page, "全部替换", "button"))
    _has_text(editor, "lion CAT scatter\nlion")
    A.press_keys("Escape")
    A.press_keys("Control_L", "z")
    _has_text(editor, sql)
    A.press_keys("Control_L", "Alt_L", "f")
    A.mouse_click(_control(page, "正则", "check box"))
    A.set_text(_control(page, "查找文本", "text", "entry"), "(")
    A.wait_until(lambda: A.query(page, role_in=["label"], name_contains="正则错误"), 5,
                 "显示原生正则错误")
    _has_text(editor, sql)
    A.set_text(_control(page, "查找文本", "text", "entry"), "^")
    _control(page, "0 处匹配", "label")
    A.press_keys("Escape")
    A.press_keys("Control_L", "g")
    line = _control(page, "逻辑行号", "text", "entry")
    A.set_text(line, "2")
    A.press_keys("Return")
    A.wait_until(lambda: _selection(editor)[1] == sql.index("\n")+1, 5, "跳到逻辑行 2")
    assert _rpc(inst) == before


def test_editor_format_and_undo(ui_instance):
    inst = ui_instance("s20format")
    _, page = _start(inst)
    sql = "SELECT '汉; 😀' AS title FROM widgets WHERE id = 1;"
    editor = ops.write_sql(page, sql)
    _focus(editor)
    before = _rpc(inst)
    _option_menu(page)
    A.click(_control(page, "格式化 SQL", "button"))
    A.wait_until(lambda: "\n" in A.text_value(editor), 5, "格式化保留原始文字并换行")
    assert "'汉; 😀' AS title" in A.text_value(editor)
    A.press_keys("Control_L", "z")
    _has_text(editor, sql)
    assert _rpc(inst) == before


def test_editor_selection_format_and_rejection(ui_instance):
    inst = ui_instance("s20section")
    _, page = _start(inst)
    prefix = "SELECT '前缀' FROM widgets;\n"
    middle = "SELECT id FROM widgets WHERE id = 1;"
    suffix = "\nSELECT id FROM widgets LIMIT 1;"
    sql = prefix + middle + suffix
    editor = ops.write_sql(page, sql)
    before = _rpc(inst)
    for start, end, accepted in [(len(prefix),len(prefix+middle),True),
                                 (len(prefix)+1,len(prefix+middle),False)]:
        _focus(editor)
        _select_sql(editor, start, end)
        _option_menu(page)
        A.click(_control(page,"格式化 SQL","button"))
        if accepted:
            expected = middle.replace(" FROM","\nFROM").replace(" WHERE","\nWHERE")
            _has_text(editor,prefix+expected+suffix)
            A.press_keys("Control_L","z")
        else:
            A.wait_until(lambda:A.query(page,role_in=["label"],name_contains="无法安全格式化"),5,
                         "选区跨越 token 时显示拒绝原因")
        _has_text(editor,sql)
    assert _rpc(inst)==before


def test_editor_panel_reachable_in_density_theme_and_narrow_workspace(ui_instance):
    inst = ui_instance("s20tiers")
    inst.start(autoconnect=False,extra_args=["--lang","zh","--qa-sql-layout-container"])
    frame = inst.frame()
    page = ops.open_sql_page(frame)
    editor = ops.write_sql(page,"SELECT 1;")
    for tier in ("compact","comfortable","large"):
        A.window_action(frame, f"win.tier-{tier}")
        for theme in ("light","dark"):
            A.window_action(frame, f"win.theme-{theme}")
            _focus(editor)
            A.press_keys("Control_L","Alt_L","f")
            A.set_text(_control(page,"查找文本","entry","text"),"SELECT")
            _control(page,"1 处匹配","label")
            A.click(_control(page,"下一处","button"))
            A.wait_until(lambda:_selection(editor)[0]==(0,6),5,"受限空间键鼠可访问查找")
            A.press_keys("Escape")
