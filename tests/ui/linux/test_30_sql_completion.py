"""A11.8 native provider input and history through the product editor."""

import pytest

import adapter as A
import ops
from test_28_sql_workspace_layout import _record, _rpc, _visible
from test_29_sql_editor import _caret, _focus, _has_text, _start

pytestmark = pytest.mark.sql


def test_completion_unbound_keyboard_and_history(ui_instance):
    inst = ui_instance("s20local")
    _, page = _start(inst, connected=False)
    editor = ops.editor(page)
    sql = "-- 字段\nSEL 42;"
    ops.write_sql(page, sql)
    _focus(editor)
    _caret(editor, sql.index(" 42"))
    before = _rpc(inst)
    A.press_keys("Control_L", "space")
    A.find_one(inst.frame(), name="SELECT", timeout=5)
    A.press_keys("Tab")
    _has_text(editor, sql.replace("SEL", "SELECT"))
    A.press_keys("Control_L", "z")
    _has_text(editor, sql)
    assert _rpc(inst) == before


def _suggest(inst, page, sql, caret, name):
    editor = ops.write_sql(page, sql)
    _focus(editor)
    _caret(editor, caret)
    A.press_keys("Control_L", "space")
    suggestion = A.find_one(editor, name=name, timeout=8)
    return editor, suggestion


def test_sqlite_real_objects_alias_and_mouse(ui_instance):
    """tabs.query.editor. The object and column exist solely in this SQLite fixture."""
    import sqlite3

    inst = ui_instance("s20sqlite")
    with sqlite3.connect(inst.db) as db:
        db.executescript("""
            CREATE TABLE s20_invoice(invoice_id INTEGER, due_total NUMERIC);
            CREATE VIEW s20_summary AS SELECT due_total FROM s20_invoice;
        """)
    _, page = _start(inst)
    before = _rpc(inst)
    sql = "SELECT * FROM s20_sum"
    editor, _ = _suggest(inst, page, sql, len(sql), "s20_summary")
    A.press_keys("Return")
    _has_text(editor, "SELECT * FROM s20_summary")
    sql = "SELECT i.due_ FROM s20_invoice AS i"
    editor, _ = _suggest(inst, page, sql, sql.index(" FROM"), "due_total")
    metadata_calls = _rpc(inst)
    A.press_keys("t")
    sql = sql.replace("i.due_", "i.due_t")
    _has_text(editor, sql)
    # The earlier revision has the same visible proposal name. Ensure the native
    # popup closes and publishes the requested revision before clicking that row.
    A.press_keys("Escape")
    A.wait_gone(lambda: _visible(editor, "due_total"), 5, "关闭旧前缀的候选")
    published = inst.log_text().count("[qa.sql-completion] proposals=")
    A.press_keys("Control_L", "space")
    A.wait_until(lambda: inst.log_text().count("[qa.sql-completion] proposals=") > published,
                 8, "新前缀的候选发布完成")
    item = A.wait_until(lambda: _visible(editor, "due_total"), 8, "新前缀的候选可点击")
    A.mouse_click(item)
    _has_text(editor, sql.replace("i.due_t", "i.due_total"))
    assert _rpc(inst) == metadata_calls, "同一会话/对象的前缀细化应复用实际元数据"
    A.press_keys("Control_L", "z")
    _has_text(editor, sql)
    sql = "SELECT i FROM s20_invoice AS i"
    ops.write_sql(page, sql)
    _focus(editor)
    _caret(editor, sql.index(" FROM"))
    A.press_keys("period")
    A.find_one(editor, name="due_total", timeout=8)
    A.press_keys("Escape")
    _has_text(editor, sql.replace("i FROM", "i. FROM"))
    after = _rpc(inst)[len(before):]
    assert not {"Execute", "ExecuteQuery", "Connect", "Cancel"}.intersection(after), after


def test_completion_automatic_and_escape(ui_instance):
    inst = ui_instance("s20auto")
    _, page = _start(inst, connected=False)
    editor = ops.editor(page)
    _focus(editor)
    ops.write_sql(page, "")
    A.press_keys("s")
    A.press_keys("e")
    A.find_one(editor, name="SELECT", timeout=5)
    A.press_keys("Escape")
    A.wait_gone(lambda: [n for n in A.query(editor, name="SELECT")
                         if "showing" in A.states(n)], 5, "候选已关闭")
    _has_text(editor, "se")
    A.press_keys("Control_L", "space")
    A.find_one(editor, name="SET", timeout=5)
    A.press_keys("Down")
    A.press_keys("Return")
    _has_text(editor, "SET")
    A.press_keys("Control_L", "z")
    _has_text(editor, "se")
    A.press_keys("Control_L", "space")
    A.find_one(editor, name="SELECT", timeout=5)
    A.press_keys("Down")
    A.press_keys("Up")
    A.press_keys("Tab")
    _has_text(editor, "SELECT")
    ops.write_sql(page, "")
    for key in ("s", "e", "l"):
        A.press_keys(key)
    A.find_one(editor, name="SELECT", timeout=5)
    A.press_keys("Return")
    _has_text(editor, "SELECT")


def test_two_sqlite_connections_same_named_objects(ui_instance):
    """tabs.query.connection_picker, tabs.query.editor. Same SQL across two bound tabs."""
    import json
    import sqlite3

    inst = ui_instance("s20connections")
    paths = [inst.home / "east" / "shared.db", inst.home / "west" / "shared.db"]
    profiles = []
    for path, origin in zip(paths, ("east", "west")):
        path.parent.mkdir()
        with sqlite3.connect(path) as db:
            db.execute(f"CREATE TABLE orders({origin}_amount REAL)")
        profiles.append({
            "name": origin, "alias": origin, "driver": "sqlite", "file_path": str(path),
            "host": "", "port": 0, "database": "", "username": "", "read_only": True,
            "tls_mode": "disabled", "credential_ref": "",
        })
    legacy = inst.home / "config/sqarvo/Sqarvo/connections.json"
    legacy.parent.mkdir(parents=True)
    legacy.write_text(json.dumps({"version": 1, "connections": profiles}))
    inst.start(extra_args=("--lang", "zh"))
    frame = inst.frame()
    for origin, other in (("east", "west"), ("west", "east")):
        row = ops.find_row(frame, origin, timeout=12)
        A.mouse_click(A.find_one(row, name=origin), count=2)
        ops.wait_connected(frame, origin)
        page = ops.open_sql_page(frame)
        A.wait_enabled(A.find_one(page, name="执行全文", role_in=("button",)), 12)
        sql = "SELECT o. FROM orders o"
        editor, _ = _suggest(inst, page, sql, sql.index(" FROM"), f"{origin}_amount")
        assert not [p for p in A.query(editor, name=f"{other}_amount")
                    if "showing" in A.states(p)]
        A.press_keys("Escape")
        _has_text(editor, sql)


def test_late_metadata_after_edit(ui_instance):
    """tabs.query.editor. Hold the actual companion until the revision has changed."""
    import sqlite3
    from test_28_sql_workspace_layout import _paused_backend

    inst = ui_instance("s20late")
    with sqlite3.connect(inst.db) as db:
        db.execute("CREATE TABLE s20_late_column_table(id INTEGER)")
    _, page = _start(inst)
    editor = ops.write_sql(page, "SELECT * FROM s20_late")
    _focus(editor)
    _caret(editor, len("SELECT * FROM s20_late"))
    before = _rpc(inst)
    with _paused_backend(inst):
        A.press_keys("Control_L", "space")
        A.wait_until(lambda: "ListNodes" in _rpc(inst)[len(before):], 5, "真实元数据请求已发出")
        ops.write_sql(page, "SEL")
        _caret(editor, 3)
    A.press_keys("Control_L", "space")
    A.find_one(editor, name="SELECT", timeout=8)
    assert not [n for n in A.query(editor, name="s20_late_column_table")
                if "showing" in A.states(n)]
    A.press_keys("Return")
    _has_text(editor, "SELECT")
    assert not {"Execute", "ExecuteQuery", "Connect", "Cancel"}.intersection(_rpc(inst)[len(before):])


def _candidate_case(inst, page, marked_sql, present, absent, *, exact=False, details=()):
    """Use | for the caret and inspect every row of the native proposal model."""
    import re

    caret = marked_sql.index("|")
    sql = marked_sql.replace("|", "", 1)
    editor = ops.write_sql(page, sql)
    _focus(editor)
    _caret(editor, caret)
    offset = len(inst.log_text())
    A.press_keys("Control_L", "space")
    if present:
        A.find_one(editor, name=present[0], timeout=8)
        visible = {A.nm(n) for n in A.walk(editor) if A.role(n) == "label"}
        assert not visible.intersection(absent), (marked_sql, visible.intersection(absent))
    count = A.wait_until(
        lambda: re.findall(r"^\[qa\.sql-completion\] proposals=(\d+)$",
                           inst.log_text()[offset:], re.M),
        8, "当前原生候选模型已返回",
    )[-1]
    total = int(count)
    for detail in details:
        A.find_one(editor, name=detail, timeout=5)

    def page_names():
        names = set()
        for row in A.query(editor, role_in=("list item",)):
            labels = A.query(row, role_in=("label",))
            if labels and "showing" in A.states(labels[0]):
                names.add(A.nm(labels[0]))
        return names

    names = set()
    if total:
        names.update(A.wait_until(page_names, 5, "候选首屏已经填入"))
    # These fixtures contain distinct proposal names. GtkSourceView virtualizes
    # later rows. Traverse until the collected names account for the whole model.
    while len(names) < total:
        A.press_keys("Page_Down")
        names.update(A.wait_until(lambda: page_names() - names, 5, "翻页读取新的候选名称"))
    assert len(names) == total and set(present) <= names, (marked_sql, names, total)
    assert not names.intersection(absent), (marked_sql, names.intersection(absent))
    if exact:
        assert names == set(present), (marked_sql, names, present)
    _record(inst, marked_sql, present=present, absent=absent, details=details,
            candidates=sorted(names), model_count=total, exact=exact)
    if total:
        A.press_keys("Escape")
        A.wait_gone(lambda: [n for n in A.query(editor, role_in=("list item",))
                             if "showing" in A.states(n)], 5, "关闭本次补全")
    _has_text(editor, sql)


def test_sqlite_candidate_grammar_and_quoted_scopes(ui_instance):
    """tabs.query.editor. Compare the model with the actual SQLite schema and SQL position."""
    import sqlite3

    inst = ui_instance("r1_sqlite")
    with sqlite3.connect(inst.db) as db:
        db.executescript("""
            CREATE TABLE orders(select_tax REAL, "金额" NUMERIC);
            CREATE VIEW order_view AS SELECT select_tax FROM orders;
        """)
        objects = tuple(row[0] for row in db.execute(
            "SELECT name FROM sqlite_schema WHERE type IN ('table', 'view') ORDER BY name"))
    _, page = _start(inst)
    calls = _rpc(inst)
    clauses = ("SELECT", "FROM", "JOIN", "WHERE")
    editor = ops.write_sql(page, "SELECT")
    _focus(editor)
    _caret(editor, len("SELECT"))
    A.press_keys("space")
    A.find_one(editor, name="*", timeout=8)
    A.find_one(editor, name="DISTINCT", timeout=5)
    labels = {A.nm(n) for n in A.walk(editor) if A.role(n) == "label"}
    assert not labels.intersection(clauses), labels
    A.press_keys("Escape")
    _has_text(editor, "SELECT ")
    _candidate_case(inst, page, 'SELECT * FROM "main".ord|', ("orders", "order_view"),
                    clauses + ("ORDER", "SUM", "main"), exact=True, details=("表", "视图"))
    _candidate_case(inst, page, 'SELECT * FROM "main".|', objects, clauses + ("SUM", "main"),
                    exact=True)
    _candidate_case(inst, page, 'SELECT * FROM "r1_missing".|', (),
                    clauses + ("orders", "order_view"), exact=True)
    _candidate_case(inst, page, "seL|", ("SELECT",), ("FROM", "SET"), exact=True)
    _candidate_case(inst, page, 'SELECT se| FROM orders', ("select_tax",), clauses, exact=True)
    _candidate_case(inst, page, 'SELECT di| FROM orders', ("DISTINCT",), clauses, exact=True)
    _candidate_case(inst, page, 'SELECT su| FROM orders', ("SUM",), clauses)
    _candidate_case(inst, page, 'SELECT | FROM orders', ("select_tax", "*"), clauses)
    _candidate_case(inst, page, 'SELECT * FROM ord|', ("orders", "order_view"),
                    clauses + ("ORDER",), exact=True)
    _candidate_case(inst, page, 'SELECT * FROM widgets JOIN ord|', ("orders", "order_view"),
                    clauses + ("ORDER",), exact=True)
    _candidate_case(inst, page, 'SELECT "账".| FROM orders AS "账"', ("select_tax", "金额"),
                    clauses + ("orders", "账", "SUM"), exact=True)
    _candidate_case(inst, page, 'SELECT CO|UNT(*) FROM orders', ("COUNT",),
                    clauses + ("COALESCE", "select_tax"), exact=True)
    _candidate_case(inst, page, 'SELECT * FROM widgets w JOIN events e ON o.| JOIN orders o ON 1=1',
                    (), clauses + ("金额", "select_tax"), exact=True)
    for fragment in ("WHERE ", "ORDER BY "):
        _candidate_case(inst, page, "SELECT * FROM orders " + fragment + "se|",
                        ("select_tax",), clauses, exact=True)
    _candidate_case(inst, page, "SELECT * FROM orders WHERE sum|", (), ("SUM", "SELECT"),
                    exact=True)
    _candidate_case(inst, page, 'SELECT q.| FROM orders o', (), clauses + ("select_tax",),
                    exact=True)
    # Replacing the untouched modifier or negation would change the user's SQL.
    for marked in ("SELECT |DISTINCT select_tax FROM orders", "SELECT |ALL select_tax FROM orders",
                   "SELECT * FROM orders WHERE |NOT select_tax"):
        original = marked.replace("|", "")
        editor = ops.write_sql(page, original)
        _focus(editor)
        _caret(editor, marked.index("|"))
        offset = len(inst.log_text())
        A.press_keys("Control_L", "space")
        A.wait_until(lambda: "[qa.sql-completion] no-batch" in inst.log_text()[offset:],
                     5, "在语义关键字起点主动补全受到保护")
        assert not [n for n in A.query(editor, role_in=("list item",)) if "showing" in A.states(n)]
        _has_text(editor, original)
        _record(inst, marked, rejected=True)
    for original, caret, chosen, result in (
        ('SELECT "账".金旧 FROM orders AS "账";', '旧', '金额', 'SELECT "账".金额 FROM orders AS "账";'),
        ('SELECT o."金旧" FROM orders o;', '旧', '金额', 'SELECT o."金额" FROM orders o;'),
        ('SELECT o.wrong FROM orders o;', 'wrong', '金额', 'SELECT o.金额 FROM orders o;'),
    ):
        editor, _ = _suggest(inst, page, original, original.index(caret), chosen)
        proposal = A.find_one(editor, name=chosen)
        A.mouse_click(proposal, within=proposal.get_parent())
        _has_text(editor, result)
        A.press_keys("Control_L", "z")
        _has_text(editor, original)
    metadata_calls = _rpc(inst)[len(calls):]
    assert set(metadata_calls) <= {"ListNodes", "GetColumns"}, metadata_calls
    _record(inst, "completion RPC", rpc=metadata_calls)


def test_sqlite_keyword_named_object_keeps_its_type_and_quotes(ui_instance):
    """tabs.query.editor. A real object spelled like a keyword remains a typed object."""
    import sqlite3

    inst = ui_instance("r1_reserved")
    with sqlite3.connect(inst.db) as db:
        db.execute('CREATE TABLE "SELECT"("FROM" INTEGER)')
    _, page = _start(inst)
    before = _rpc(inst)
    sql = 'SELECT * FROM "main".sel'
    _candidate_case(inst, page, sql + '|', ('SELECT',), ('FROM', 'SET'), exact=True,
                    details=('表',))
    editor, _ = _suggest(inst, page, sql, len(sql), "SELECT")
    A.press_keys("Return")
    _has_text(editor, 'SELECT * FROM "main"."SELECT"')
    A.press_keys("Control_L", "z")
    _has_text(editor, sql)
    _candidate_case(inst, page, 'SELECT s.| FROM "SELECT" AS s', ('FROM',),
                    ('SELECT', 'JOIN', 'WHERE'), exact=True, details=('INTEGER',))
    assert set(_rpc(inst)[len(before):]) <= {"ListNodes", "GetColumns"}
