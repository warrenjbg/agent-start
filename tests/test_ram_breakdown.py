"""The RAM breakdown behind the Memory panel: grouping by executable, engine exclusion, the top/other split.

Run: .venv\\Scripts\\python.exe tests\\test_ram_breakdown.py
No psutil walk: scan() gets a fake {pid: proc} mapping.
"""
from __future__ import annotations

import sys
from pathlib import Path
from types import SimpleNamespace

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import ram_breakdown as rb  # noqa: E402

PASSES, FAILS = 0, []
MB = 1048576


def check(cond: bool, msg: str) -> None:
    global PASSES
    if cond:
        PASSES += 1
        print(f"[PASS] {msg}")
    else:
        FAILS.append(msg)
        print(f"[FAIL] {msg}")


def proc(name: str, mb: float, exe: str | None = None, cmdline=None) -> SimpleNamespace:
    rss = mb if mb != mb else int(mb * MB)          # NaN passes through: grouping must skip it
    return SimpleNamespace(name=name, exe=exe, rss=rss, cmdline=cmdline)


# ------------------------------------------------------------------------------------------ grouping
def test_grouping() -> None:
    procs = [proc("Brave.exe", 300, r"C:\Program Files\Brave\brave.exe"),
             proc("chrome.exe", 100, r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
             proc("Brave.exe", 200, r"C:\Users\x\AppData\Local\Brave\brave.exe"),
             proc("Discord.exe", 400, r"C:\Users\x\AppData\Local\Discord\app\Discord.exe")]
    groups = rb.group(procs)
    check([g.name for g in groups] == ["brave", "Discord", "chrome"],
          f"sorted by size, merged by exe basename ({[g.name for g in groups]})")
    brave = next(g for g in groups if g.name == "brave")
    check(brave.mb == 500 and brave.count == 2, f"two Brave installs merge: 500 MB over 2 processes ({brave})")
    check(groups[0].mb == 500 and groups[1].mb == 400 and groups[2].mb == 100, "sizes in MB")

    # the display name is the biggest member's spelling
    groups = rb.group([proc("X.exe", 900, r"C:\a\Chrome.exe"), proc("X.exe", 100, r"C:\b\chrome.exe")])
    check(len(groups) == 1 and groups[0].name == "Chrome" and groups[0].mb == 1000,
          f"the biggest member's spelling wins ({groups[0]})")

    # no exe (access denied / system): the process name stands in, .exe stripped
    groups = rb.group([proc("SVCHOST.exe", 50, None)])
    check(len(groups) == 1 and groups[0].name == "SVCHOST" and groups[0].mb == 50,
          f"exe-less proc falls back to its name without .exe ({groups[0]})")

    # junk is skipped, never crashes
    groups = rb.group([proc("A.exe", 100, r"\a.exe"), proc("B.exe", 0, r"\b.exe"),
                       proc("C.exe", -5, r"\c.exe"), proc("D.exe", float("nan"), r"\d.exe"),
                       SimpleNamespace(name=None, exe=None, rss=None, cmdline=None),
                       SimpleNamespace(name="", exe="", rss=10 * MB, cmdline=None)])
    names = {g.name for g in groups}
    check(names == {"a", "unknown"},
          f"zero/negative/NaN/missing rss skipped; only real readings grouped ({names})")


# ------------------------------------------------------------------------------------------ engine exclusion
SERVER_PY = ("C:\\Strata\\terminal\\current\\serve\\server.py",)


def test_engine_exclusion() -> None:
    procs = {
        1: proc("python.exe", 20000, r"C:\Py\python.exe", ["python.exe", *SERVER_PY, "--port", "8080"]),
        2: proc("strata-q4-lite.exe", 15000, r"C:\Strata\components\engines\q4\strata-q4-lite.exe",
                ["strata-q4-lite.exe", "--serve"]),
        3: proc("Discord.exe", 400, r"C:\Discord\Discord.exe", ["Discord.exe"]),
        # a hermes command line that merely MENTIONS serve\server.py is not the server
        4: proc("hermes.exe", 150, r"C:\hermes\hermes.exe", ["hermes.exe", "chat", "-q", f"read {SERVER_PY[0]}"]),
        5: proc("pythonw.exe", 30, r"C:\Py\pythonw.exe", ["pythonw.exe", "-m", "idlelib"]),
    }
    top, rest = rb.scan(procs=procs)
    kept = {g.name for g in top + rest}
    check("python" not in kept and "strata-q4-lite" not in kept,
          f"the engine's python + strata exe are excluded ({kept})")
    check(kept == {"Discord", "hermes", "pythonw"},
          f"everything else stays, mentions of server.py in an argument do not exclude ({kept})")


# ------------------------------------------------------------------------------------------ top / other
def test_top_and_other() -> None:
    procs = {i: proc(f"App{i}.exe", 100.0 + i, rf"\app{i}\App{i}.exe") for i in range(12)}
    top, rest = rb.scan(procs=procs)
    check(len(top) == rb.TOP_N and len(rest) == 12 - rb.TOP_N,
          f"the scan splits into the top {rb.TOP_N} and the rest ({len(top)}/{len(rest)})")
    check(top[0].name == "App11" and top[-1].mb >= rest[0].mb,
          "the biggest are in top, the rest are all smaller")
    check(sum(g.mb for g in top + rest) == sum(100.0 + i for i in range(12)), "nothing is lost by the split")


def main() -> int:
    for fn in (test_grouping, test_engine_exclusion, test_top_and_other):
        print(f"-- {fn.__name__}")
        try:
            fn()
        except Exception:  # noqa: BLE001
            import traceback
            FAILS.append(f"{fn.__name__} raised:\n{traceback.format_exc()}")
            print(FAILS[-1])
    print(f"\nRESULT: {PASSES} passed, {len(FAILS)} failed")
    return 1 if FAILS else 0


if __name__ == "__main__":
    sys.exit(main())
