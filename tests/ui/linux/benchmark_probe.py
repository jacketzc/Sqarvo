"""Manual B01–B08 measurement. Never part of test discovery or a performance gate."""
import json
import os
from pathlib import Path
import re
from statistics import median
import threading
import time

import adapter as A
import ops
from conftest import RESULTS_DIR
from demo_probe import commerce

IDLE = 3
PERIOD = .05


def memory(pid):
    """Sum smaps_rollup for the app and its own companion processes only (KiB)."""
    pending = [pid]
    found = {}
    while pending:
        process = Path("/proc") / str(pending.pop())
        try:
            for children in process.glob("task/*/children"):
                pending.extend(children.read_text().split())
            name = os.readlink(process / "exe").split("/")[-1]
            if name in ("sqarvo-desktop", "sqarvo-backend", "sqarvo-mcp"):
                values = dict(re.findall(r"^(Pss|Rss):\s+(\d+)", (process / "smaps_rollup").read_text(), re.M))
                found[name] = (int(values["Pss"]), int(values["Rss"]))
        except ProcessLookupError:
            continue
    assert {"sqarvo-desktop", "sqarvo-backend"} <= found.keys()
    return dict(pss=sum(x for x, y in found.values()), rss=sum(y for x, y in found.values()),
                processes=sorted(found))


def idle(inst):
    # Defined measurement interval after semantic readiness, never a UI readiness check.
    threading.Event().wait(IDLE)
    return memory(inst.proc.pid)


def startup(inst):
    start = time.monotonic()
    frame = inst.start(extra_args=("--lang", "zh")).frame()
    A.wait_enabled(A.find_one(frame, role_in=("button",), name="连接", timeout=15), 15)
    return round(1000 * (time.monotonic() - start), 1)


def stream(inst):
    page = ops.open_sql_page(inst.frame())
    ops.write_sql(page, "SELECT * FROM orders ORDER BY id")
    samples = []
    stop = threading.Event()

    def sample():
        while not stop.is_set():
            samples.append(memory(inst.proc.pid))
            stop.wait(PERIOD)

    monitor = threading.Thread(target=sample)
    monitor.start()
    try:
        start = time.monotonic()
        ops.execute_sql(page)
        A.find_one(page, role_in=("table cell",), name="1", timeout=15)
        first = time.monotonic()
        pane = A.find_one(page, role_in=("tree table",), timeout=8).get_parent()
        bar = A.wait_until(lambda: next((b for b in A.query(pane, role_in=("scroll bar",))
                                        if {"vertical", "showing"} <= A.states(b)), None), 8, "scrollbar")
        done = "结果读完，共 10000 行"
        last = 0
        for _ in range(100):
            if done in inst.log_text():
                break
            count = inst.log_text().count("批次到达：语句")
            A.wait_until(lambda: A.Atspi.Value.get_maximum_value(bar) > last, 8, "new scroll extent")
            last = A.Atspi.Value.get_maximum_value(bar)
            assert A.Atspi.Value.set_current_value(bar, last)
            A.wait_until(lambda: inst.log_text().count("批次到达：语句") > count
                         or done in inst.log_text(), 10, "next batch")
        assert done in inst.log_text()
        end = time.monotonic()
        return dict(first_ms=round((first-start)*1000, 1), full_ms=round((end-start)*1000, 1),
                    rows=10000, peak_pss=max(s["pss"] for s in samples),
                    peak_rss=max(s["rss"] for s in samples), samples=len(samples))
    finally:
        stop.set()
        monitor.join()


def run(ui_instance, n):
    inst = ui_instance(f"startup{n}")
    result = {"B01": dict(ms=startup(inst))}
    ops.close_window(inst.frame())
    inst.proc.wait(timeout=15)
    inst.stop()
    inst.runtime.cleanup()
    result["B02"] = dict(ms=startup(inst))
    result["B03"] = idle(inst)
    inst.stop()

    inst = commerce(ui_instance(f"orders{n}"))
    inst.start(autoconnect=True, extra_args=("--lang", "zh"))
    ops.wait_connected(inst.frame(), inst.db.name)
    result["B04"] = idle(inst)
    result["B06"] = stream(inst)
    inst.stop()

    inst = commerce(ui_instance(f"tabs{n}"))
    script = inst.home / "tabs.txt"
    tables = ["customers", "products", "categories", "orders", "payments"]
    script.write_text("expand main\n" + "".join(f"open-table {table}\n" for table in tables))
    inst.start(autoconnect=True, extra_args=("--lang", "zh", "--qa-tabs-file", str(script)))
    frame = inst.frame()
    A.wait_until(lambda: all(f"已加载表 {t}" in inst.log_text() for t in tables), 30, "five tables")
    result["B05"] = idle(inst)
    inst.stop()

    # Bound session limit is eight. Measure ten independent unbound editors.
    inst = ui_instance(f"drafts{n}").start(extra_args=("--lang", "zh"))
    frame = inst.frame()
    for _ in range(10):
        ops.open_sql_page(frame)
    assert len(ops.query_tab_names(frame)) == 10
    result["B07"] = idle(inst)
    for _ in range(10):
        ops.close_current_query_tab(frame)
    assert not ops.query_tab_names(frame)
    result["B08"] = idle(inst)
    inst.stop()
    return result


def test_measure(ui_instance):
    """shell.toolbar, tabs.strip.tab, tabs.query.results.grid."""
    runs = []
    for n in range(5):
        runs.append(run(ui_instance, n))
        (RESULTS_DIR / "samples.json").write_text(json.dumps(runs, indent=2))
    summary = {key: {field: median(r[key][field] for r in runs)
                     for field in row if field != "processes"} for key, row in runs[0].items()}
    (RESULTS_DIR / "median.json").write_text(json.dumps(summary, indent=2))
