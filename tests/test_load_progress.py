"""Unit test: Strata log -> phase/progress. Run: .venv\\Scripts\\python.exe tests\\test_load_progress.py"""
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import load_progress as lp  # noqa: E402

REAL = Path(__file__).resolve().parents[1] / "logs"
LINES = [
    "the vision encoder starts with the first picture (elastic) ...",
    "loading the model (the first start takes a minute or two) ...",
    "[strata] starting the engine: reading the model's weights ...",
    "[strata] loading the experts into RAM (about 45 GB) and locking part of them for the GPU.",
    "[strata] still starting (27 s) - please wait ...",
    "[strata] filling the GPU's expert cache (1095 experts, 2.11 GiB of VRAM) ...",
    "[strata] almost ready ...",
    "ready: http://127.0.0.1:8080/v1  (OpenAI: /v1/chat/completions ...)",
]
EXPECT = ["Launching", "Starting engine", "Reading weights", "Loading experts into RAM", "Loading experts into RAM",
          "Filling GPU cache", "Almost ready", "Ready"]
fails = 0
last = -1.0
for i, want in enumerate(EXPECT):
    text = "\n".join(LINES[: i + 1])
    label, frac, detail = lp.parse(text, elapsed_s=i * 8, expected_s=60)
    ok = label == want and frac >= last and 0 <= frac <= 1
    fails += not ok
    last = frac
    print(f"[{'PASS' if ok else 'FAIL'}] {want:26s} -> {label!r} {frac:.2f} {detail or ''}")
label, frac, detail = lp.parse("\n".join(LINES[:4]), 0, 60)
ok = detail == "about 45 GB" and frac == 0.25
fails += not ok
print(f"[{'PASS' if ok else 'FAIL'}] experts detail + phase floor ({detail}, {frac})")
label, frac, _ = lp.parse("\n".join(LINES[:4]), 600, 60)
ok = frac == 0.78
fails += not ok
print(f"[{'PASS' if ok else 'FAIL'}] long phase capped at next floor ({frac})")
ok = lp.fmt_elapsed(63) == "1:03" and lp.read_tail(None) == "" and lp.read_tail("C:/nope/x.log") == ""
fails += not ok
print(f"[{'PASS' if ok else 'FAIL'}] fmt_elapsed / read_tail edge cases")
# the newest real log whose load FINISHED (a line starting 'ready:'): a load that was stopped or is still running
# says nothing about the parser, so it is skipped instead of failing the suite
real = [p for p in sorted(REAL.glob("strata-*.log"), reverse=True)
        if any(ln.lstrip().lower().startswith("ready:") for ln in lp.read_tail(str(p)).splitlines())]
if real:
    label, frac, _ = lp.parse(lp.read_tail(str(real[0])), 61, 60)
    ok = label == "Ready" and frac == 1.0
    fails += not ok
    print(f"[{'PASS' if ok else 'FAIL'}] real log {real[0].name}: {label} {frac}")
else:
    print("[SKIP] no real Strata log of a finished load in logs/")
# PhaseTracker: a phase line that scrolled out of the 64 KB tail never sends the bar back
tr = lp.PhaseTracker()
full = "\n".join(LINES[:4])
_l1, f1, d1 = tr.parse(full, 20, 60)
scrolled = "\n".join(["[strata] still starting (40 s) - please wait ..."] * 50)   # the phase lines are gone
l2, f2, d2 = tr.parse(scrolled, 24, 60)
plain = lp.parse(scrolled, 24, 60)
ok = (plain[0] == "Launching" and l2 == "Loading experts into RAM" and f2 >= f1 and f2 >= 0.25
      and d2 == d1 == "about 45 GB")
fails += not ok
print(f"[{'PASS' if ok else 'FAIL'}] tracker keeps the furthest phase when its line scrolls out ({l2} {f2:.2f} {d2};"
      f" stateless: {plain[0]})")
l3, f3, _ = tr.parse("\n".join(LINES[:6]), 30, 60)
ok = l3 == "Filling GPU cache" and f3 >= 0.78
fails += not ok
print(f"[{'PASS' if ok else 'FAIL'}] tracker still moves forward ({l3} {f3:.2f})")
l4, f4, _ = tr.parse("\n".join(LINES[:2]), 1, 60)
ok = l4 == "Starting engine" and f4 == 0.04
fails += not ok
print(f"[{'PASS' if ok else 'FAIL'}] a new load (elapsed back to the start) begins again ({l4} {f4:.2f})")
tr.parse("\n".join(LINES[:5]), 5, 60)
tr.reset()
l5, _f5, _ = tr.parse("", 6, 60)
ok = l5 == "Launching" and tr.best == -1
fails += not ok
print(f"[{'PASS' if ok else 'FAIL'}] reset() forgets the load ({l5})")
ok = lp.phase_of("\n".join(LINES)) == (len(lp.PHASES) - 1, None) and lp.phase_of("") == (-1, None)
fails += not ok
print(f"[{'PASS' if ok else 'FAIL'}] phase_of: furthest phase index")
print("RESULT:", "all passed" if not fails else f"{fails} failed")
sys.exit(1 if fails else 0)
