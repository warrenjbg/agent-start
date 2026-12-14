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
