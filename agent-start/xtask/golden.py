"""Golden files for the Rust port: run the Python modules on recorded inputs and write what they return.

Run from the repository root with the project's interpreter:
    .venv\\Scripts\\python.exe agent-start\\xtask\\golden.py            (every module)
    .venv\\Scripts\\python.exe agent-start\\xtask\\golden.py ram_plan   (one module)

Writes agent-start/crates/core/tests/golden/<module>.json; the Rust tests in crates/core compare against them.
Pure functions only: nothing is started, no port is contacted, and AGENT_START_HOME points at a temporary folder
before any app module is imported (AGENTS.md rule 3).
"""
from __future__ import annotations

import json
import os
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "agent-start" / "crates" / "core" / "tests" / "golden"
os.environ["AGENT_START_HOME"] = tempfile.mkdtemp(prefix="agentstart-golden-")
sys.path.insert(0, str(ROOT))

GENERATORS = {}


def generator(fn):
    GENERATORS[fn.__name__] = fn
    return fn


def write(name: str, data) -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    text = json.dumps(data, indent=1, ensure_ascii=False, allow_nan=False)
    (OUT / f"{name}.json").write_text(text + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {name}.json")


# --- load_progress ------------------------------------------------------------------------------------------------

LP_LINES = [
    "the vision encoder starts with the first picture (elastic) ...",
    "loading the model (the first start takes a minute or two) ...",
    "[strata] starting the engine: reading the model's weights ...",
    "[strata] loading the experts into RAM (about 45 GB) and locking part of them for the GPU.",
    "[strata] still starting (27 s) - please wait ...",
    "[strata] filling the GPU's expert cache (1095 experts, 2.11 GiB of VRAM) ...",
    "[strata] almost ready ...",
    "ready: http://127.0.0.1:8080/v1  (OpenAI: /v1/chat/completions ...)",
]
LP_EXTRA = [
    "",
    "LOADING THE EXPERTS INTO ram (About 12.5 gb) ...",
    "loading the experts into RAM (about  GB)",
    "loading the experts into RAM (about 4x GB)",
    "loading the experts into RAM\nloading the experts into RAM (about 9 GB)",
    "x ready: no\nReady: yes",
    "not ready: yet",
    "\r\nready:",
    "almost ready ... loading the model",
    "[strata] still starting (40 s) - please wait ...\n" * 30,
]


@generator
def load_progress():
    import load_progress as lp

    texts = ["\n".join(LP_LINES[: i + 1]) for i in range(len(LP_LINES))] + LP_EXTRA
    elapsed = [-3.0, 0.0, 1.0, 7.5, 24.0, 61.0, 600.0]
    expected = [None, 0.0, 5.0, 5.5, 60.0, 312.25]
    data = {"parse": [], "phase_of": [], "tracker": [], "fmt_elapsed": []}
    for t in texts:
        data["phase_of"].append({"text": t, "out": list(lp.phase_of(t))})
        for e in elapsed:
            for x in expected:
                data["parse"].append({"text": t, "elapsed": e, "expected": x, "out": list(lp.parse(t, e, x))})
    scrolled = "\n".join(["[strata] still starting (40 s) - please wait ..."] * 50)
    seqs = [
        [("\n".join(LP_LINES[:4]), 20, 60), (scrolled, 24, 60), ("\n".join(LP_LINES[:6]), 30, 60),
         ("\n".join(LP_LINES[:2]), 1, 60), ("\n".join(LP_LINES[:5]), 5, 60), None, ("", 6, 60)],
        [("\n".join(LP_LINES[:3]), 2, None), ("loading the experts into RAM", 3, None),
         ("loading the experts into RAM (about 7 GB)", 4, None), (scrolled, 4, None), ("", 4, 0)],
    ]
    for seq in seqs:
        tr = lp.PhaseTracker()
        steps = []
        for s in seq:
            if s is None:
                tr.reset()
                steps.append({"reset": True})
                continue
            t, e, x = s
            steps.append({"text": t, "elapsed": float(e), "expected": None if x is None else float(x),
                          "out": list(tr.parse(t, e, x))})
        data["tracker"].append(steps)
    data["fmt_elapsed"] = [[s, lp.fmt_elapsed(s)] for s in [0.0, 0.9, 59.0, 60.0, 63.0, 3599.7, 3600.0, -5.0]]
    return data


# --- engine_log ---------------------------------------------------------------------------------------------------

EL_FX = ROOT / "tests" / "fixtures" / "engine_logs"
EL_FILES = ["full_ram_iq3_s.log", "full_ram_iq3_xxs.log", "low_ram_iq3_s.log", "low_ram_iq3_xxs.log"]
EL_TEXTS = [
    "",
    "[strata] 2026-11-12 06:12:42 engine started: x --mmap-experts\nresident RAM mode: 3.5 GiB of experts in RAM",
    "[strata] 2026-11-12 06:12:42 engine started: --mmap-experts\nnothing else",
    "[strata] 2026-11-12 06:12:42 engine started: --mmap-experts\nexperts via mmap",
    "[strata] 2026-11-12 06:12:42 engine started: --mmap-experts\nloaded 4.5 GiB at 2.0 GiB/s",
    "[strata] 2026-02-29 06:12:42 engine started: a\n[strata] 2024-02-29 23:59:61 engine started: b",
    "[strata] 2026-13-01 06:12:42 engine started:",
    " [strata] 2026-11-12 06:12:42 engine started: not at line start",
    "memory guard: x available 1.0 GiB\nmemory guard: y available 2.5 GiB",
    "memory guard: x available nope available 3.25 GiB, available 9 GiB",
    "memory guard: x\navailable 3.25 GiB",
    "not enough RAM for the expert arena (it needs 10.5 GiB and 4.25 GiB is available, no short figure",
    "not enough RAM for the expert arena (it needs 0.1 GiB and 0.3 GiB is available",
    "not enough RAM for the expert arena (it needs 46.84 GiB and 39.31 GiB is available (7.53 GiB short",
    "expert arena needs 5 GiB of RAM and 4 GiB is available; waiting\nexpert arena needs 6 GiB of RAM and 3 GiB"
    " is available; waiting",
    "unloaded 9.0 GiB at 1 GiB/s",
    "_loaded 9.0 GiB at 1 GiB/s",
    "(loaded 9.0 GiB at 1 GiB/s) loaded 8.0 GiB at 1 GiB/s",
    "éloaded 9.0 GiB at 1 GiB/s",
    "loaded 9.0 GiB at x GiB/s",
    "expert cache 12 slots, 0.5 GiB of VRAM; expert cache 30 slots, 0.75 GiB of VRAM; shrinking the expert cache",
    "expert arena needs 7 GiB it needs 8 GiB and loaded 9 GiB at",
    "it needs 8 GiB andloaded 1 GiB at",
]


@generator
def engine_log():
    import time

    import engine_log as E

    def out(e):
        st = list(time.localtime(e.started_at)[:6]) if e.started_at is not None else None
        return [e.mode, e.arena_gib, e.available_gib, e.short_gib, e.resident_gib, e.gpu_slots, e.gpu_cache_gib,
                e.gpu_shrunk, st]

    def text(name):
        with open(EL_FX / name, encoding="utf-8", errors="replace") as fh:
            return fh.read()

    data = {"fixture_len": [], "parse_prefix": [], "parse_text": [], "read_run": []}
    for name in EL_FILES:
        t = text(name)
        data["fixture_len"].append([name, len(t)])
        lines = t.split("\n")
        for i in range(len(lines) + 1):
            block = "\n".join(lines[:i])
            data["parse_prefix"].append({"file": name, "lines": i, "out": out(E.parse(block))})
    mm = text("low_ram_iq3_s.log").replace("engine started: ", "engine started: --mmap-experts ", 1)
    for t in EL_TEXTS + [mm]:
        arena = None
        for m in E._ARENA_ANY.finditer(t):       # learned_arena_gib's loop on text (the function reads a file)
            arena = float(next(x for x in m.groups() if x))
        data["parse_text"].append({"text": t, "out": out(E.parse(t)), "arena": arena})
    with tempfile.TemporaryDirectory() as d:
        p = os.path.join(d, "eng.log")
        combos = [(EL_FILES, ""), (["full_ram_iq3_s.log", "low_ram_iq3_s.log"], "\xff garbage\n"),
                  (["low_ram_iq3_xxs.log"], ""), ([], "no runs here\n")]
        for files, extra in combos:
            raw = b"".join((EL_FX / f).read_bytes() for f in files) + extra.encode("utf-8")
            with open(p, "wb") as fh:
                fh.write(raw)
            for mb in [100, 3000, 10_000, 2_000_000]:
                data["read_run"].append({"files": files, "extra": extra, "max_bytes": mb,
                                         "run": E.read_run(p, max_bytes=mb),
                                         "arena": E.learned_arena_gib(p, max_bytes=mb)})
    return data


def main(argv: list[str]) -> int:
    names = argv or list(GENERATORS)
    for n in names:
        if n not in GENERATORS:
            print(f"unknown module {n}; known: {', '.join(GENERATORS)}")
            return 2
        write(n, GENERATORS[n]())
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
