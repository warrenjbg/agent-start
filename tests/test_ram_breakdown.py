"""Headless tests for ram_breakdown.py: grouping by executable, top-N + Other + System / kernel, the bar's slice
layout and the scan's engine split. Fake process lists only: scan() is always given `procs`, so nothing reads the
real process table and no process is started or touched.

Run:  .venv\\Scripts\\python.exe tests\\test_ram_breakdown.py      (exit code 0 = all checks passed)
"""
from __future__ import annotations

import os
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
# app modules may read the data folder: a throwaway one, set before any app module is imported
os.environ["AGENT_START_HOME"] = tempfile.mkdtemp(prefix="hc-ram-home-")

import ram_breakdown as rb  # noqa: E402

PASSES = 0
FAILS: list[str] = []
MB = 2 ** 20


def check(cond: bool, msg: str) -> None:
    global PASSES
    if cond:
        PASSES += 1
        print(f"[PASS] {msg}")
    else:
        FAILS.append(msg)
        print(f"[FAIL] {msg}")


def test_display_name() -> None:
    check([rb.display_name(n) for n in ("chrome.exe", "Code.EXE", r"C:\x\y\tool.exe", "  ", None, "System")]
          == ["chrome", "Code", "tool", "unknown", "unknown", "System"], "display_name: no .exe, no folder, fallback")


def test_group() -> None:
    g = rb.group([("chrome.exe", 100 * MB), ("Chrome.exe", 300 * MB), ("chrome.exe", 50 * MB),
                  ("Code.exe", 400 * MB), ("junk.exe", 0), ("junk.exe", -5), ("nan.exe", float("nan")),
                  ("bad.exe", "x"), ("inf.exe", float("inf")), ("a.exe", 400 * MB)])
    check([(a.name, round(a.mb), a.count) for a in g] == [("Chrome", 450, 3), ("a", 400, 1), ("Code", 400, 1)],
          f"group: case-insensitive, summed, biggest first, ties by name, the biggest member's spelling ({g})")
    check(rb.group([]) == [], "group: nothing -> []")


def _scan(groups: list[tuple[str, float, int]], engine_mb: float = 0.0) -> rb.RamScan:
    return rb.RamScan(tuple(rb.AppRam(n, mb, c) for n, mb, c in groups), engine_mb, 1 if engine_mb else 0, 0.0)


def test_breakdown() -> None:
    s = _scan([(f"app{i}", 1000.0 - 100 * i, 1) for i in range(10)], engine_mb=500.0)
    rows = rb.breakdown(s, used_mb=20000.0, engine_mb=8000.0, top=8)
    kinds = [r.kind for r in rows]
    check(kinds == ["app"] * 8 + ["other", "system"], f"breakdown: top 8, Other, System ({kinds})")
    check([r.rank for r in rows[:8]] == list(range(8)) and rows[8].rank == -1, "apps carry their rank (bar colour)")
    check(rows[8].label == "Other (2)" and abs(rows[8].mb - (200.0 + 100.0)) < 1e-9, f"Other sums the rest ({rows[8]})")
    total_apps = sum(1000.0 - 100 * i for i in range(10))
    check(abs(rows[9].mb - (20000.0 - 8000.0 - total_apps)) < 1e-9,
          f"System / kernel = used - engine - every group ({rows[9].mb})")
    rows = rb.breakdown(s, used_mb=20000.0, engine_mb=None, top=8)
    check(abs(rows[-1].mb - (20000.0 - 500.0 - total_apps)) < 1e-9, "no engine estimate: the scan's engine share")
    rows = rb.breakdown(s, used_mb=3000.0, engine_mb=0.0)
    check(rows[-1].kind == "other", "working sets above the used figure (shared pages): System clamps to nothing")
    check(rb.breakdown(s, used_mb=None, engine_mb=None)[-1].kind == "other", "used unknown: no System row")
    check(rb.breakdown(None, 1000.0, 0.0) == [], "no scan yet: no rows")
    few = rb.breakdown(_scan([("a", 10.0, 2)]), used_mb=None, engine_mb=None)
    check([(r.kind, r.label, r.count) for r in few] == [("app", "a", 2)], "fewer groups than TOP_N: no Other row")


def test_bar_parts() -> None:
    rows = [rb.Row("app", "a", 600.0, 1, 0), rb.Row("app", "b", 300.0, 1, 1), rb.Row("app", "tiny", 5.0, 1, 2),
            rb.Row("other", "Other (3)", 45.0), rb.Row("system", "System / kernel", 50.0)]
    parts = rb.bar_parts(rows, 0.5, min_frac=0.01)
    labels = [r.label for r, _f in parts]
    check(labels == ["a", "b", "Other (3)", "System / kernel"], f"a slice under min_frac folds into Other ({labels})")
    check(abs(sum(f for _r, f in parts) - 0.5) < 1e-9, "the parts fill exactly the apps' share of the bar")
    check(abs(parts[0][1] - 0.5 * 600 / 1000) < 1e-9 and abs(parts[2][1] - 0.5 * 50 / 1000) < 1e-9,
          "each part is its row's share of the rows' total")
    folded = rb.bar_parts([rb.Row("app", "a", 900.0, 1, 0), rb.Row("app", "b", 1.0, 1, 1)], 0.4, min_frac=0.05)
    check([r.kind for r, _f in folded] == ["app", "other"] and folded[1][0].label == "Other",
          "an Other part is made when only folded slices need it")
    check(rb.bar_parts(rows, 0.0) == [] and rb.bar_parts([], 0.5) == [], "nothing to split -> []")


def test_segments() -> None:
    seg = rb.segments(300.0, [("g", 0.1), ("a", 0.2), ("b", 0.003), ("c", 0.3)], gap=2.0)
    check([p for _x0, _x1, p in seg] == ["g", "a", "c"], f"a part narrower than its gap is dropped ({seg})")
    r1 = [(round(x0, 6), round(x1, 6), p) for x0, x1, p in seg]
    check(r1[0] == (0.0, 28.0, "g") and r1[1] == (30.0, 88.0, "a"),
          f"each part ends a gap before the next starts ({seg[:2]})")
    check(abs(seg[2][0] - 90.9) < 1e-9 and abs(seg[2][1] - 178.9) < 1e-9, "positions keep their fractions")
    over = rb.segments(100.0, [("a", 0.8), ("b", 0.8), ("c", 0.5)], gap=0.0)
    check([(round(x0, 6), round(x1, 6), p) for x0, x1, p in over] == [(0.0, 80.0, "a"), (80.0, 100.0, "b")],
          f"fractions past the end are clamped ({over})")


def test_fmt_mb() -> None:
    check([rb.fmt_mb(v) for v in (512.4, 1023.9, 1024.0, 3584.0, -3)] == ["512 MB", "1024 MB", "1.0 GB", "3.5 GB",
                                                                         "0 MB"], "fmt_mb: MB below 1 GB, then GB")


def test_scan_split() -> None:
    procs = [(10, "strata.exe", 900 * MB), (11, "python.exe", 300 * MB), (12, "python.exe", 200 * MB),
             (20, "chrome.exe", 2048 * MB), (21, "chrome.exe", 1024 * MB), (30, "Code.exe", "junk")]
    s = rb.scan(engine_pids=[10, 11], procs=procs)
    check(s is not None and abs(s.engine_mb - 1200.0) < 1e-9 and s.engine_count == 2,
          "the engine's pids are counted apart (working sets summed)")
    names = [(g.name, round(g.mb), g.count) for g in s.groups] if s else []
    check(names == [("chrome", 3072, 2), ("python", 200, 1)],
          f"every other process is grouped; a python that is not the engine is an app ({names})")
    check(rb.scan(engine_pids=[], procs=[(1, "a.exe")]) is None, "a broken pass returns None, never raises")


def main() -> int:
    for fn in (test_display_name, test_group, test_breakdown, test_bar_parts, test_segments, test_fmt_mb,
               test_scan_split):
        try:
            fn()
        except Exception as exc:  # noqa: BLE001
            FAILS.append(f"{fn.__name__} raised {exc!r}")
            print(f"[FAIL] {fn.__name__} raised {exc!r}")
    print(f"\n{PASSES} checks passed, {len(FAILS)} failed")
    return 1 if FAILS else 0


if __name__ == "__main__":
    sys.exit(main())
