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
    text = json.dumps(data, ensure_ascii=False, allow_nan=False, separators=(",", ":"))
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


# --- ram_plan -----------------------------------------------------------------------------------------------------

def _app(pid, name, gb, cat="window", pre=None):
    return {"pid": pid, "name": name, "ram_mb": gb * 1024.0, "category": cat,
            "preselect": (cat == "game") if pre is None else pre}


@generator
def ram_plan():
    import ram_plan as R

    GB = 1024.0
    real = [_app(11, "Spotify.exe", 0.5, "background"), _app(12, "chrome.exe", 3.0), _app(13, "Game.exe", 6.0, "game"),
            _app(14, "Photos.exe", 0.4), _app(15, "PhoneExperienceHost.exe", 0.3, "background")]
    big = [_app(1, "a.exe", 1.0), _app(2, "big.exe", 9.0), _app(3, "c.exe", 2.0)]
    today = [_app(21, "brave.exe", 1.53), _app(22, "Spotify.exe", 1.40), _app(23, "steam.exe", 1.18, "gpu"),
             _app(24, "PhoneExperienceHost.exe", 0.46, "gpu")]
    tie = [_app(5, "win.exe", 4.1), _app(6, "tray.exe", 4.2, "background"), _app(7, "gpu.exe", 4.0, "gpu"),
           _app(8, "g.exe", 4.15, "game", pre=False), _app(9, "odd.exe", 4.05, "other")]
    prune = [_app(1, "x.exe", 5.0), _app(2, "y.exe", 4.9), _app(3, "z.exe", 0.3)]
    bad = [{"pid": 9, "name": "n.exe", "ram_mb": None, "category": "window"},
           {"pid": 8, "name": "m.exe", "ram_mb": "oops", "category": None},
           {"pid": 7, "name": "s.exe", "ram_mb": "2048", "category": "gpu"},
           {"pid": 6, "name": "neg.exe", "ram_mb": -500.0, "category": "gpu"}, _app(10, "ok.exe", 8.0)]
    prot = [_app(1, "Obsidian.exe", 20.0), _app(2, "b.exe", 3.0), _app(3, "OBSIDIAN.EXE", 1.0, "game")]
    buckets = [_app(i, f"b{i}.exe", mb / GB, ["window", "gpu", "background", "game"][i % 4], pre=False)
               for i, mb in enumerate([511.9, 512.0, 1023.99, 1024.0, 1535.5, 600.0, 3000.0, 2999.0, 256.0, 0.0])]
    sets = {"real": real, "big": big, "today": today, "tie": tie, "prune": prune, "bad": bad, "prot": prot,
            "buckets": buckets, "empty": []}
    data = {"sets": sets, "plan": [], "floordiv": []}
    avails = [30.0 * GB, 38.0 * GB, 39.0 * GB, 39.3 * GB, 40.0 * GB, 42.0 * GB, 44.0 * GB, 45.0 * GB, 46149.0,
              48.5 * GB, 60.0 * GB]
    for sname, cands in sets.items():
        for avail in avails:
            for arena in (None, 0.0, 39.97, 46.84):
                for headroom in (2.5, 0.0):
                    for base in (None, [13, 99, 2]):
                        for protected in ([], ["obsidian.exe", "Chrome.exe"]):
                            for order in (1, -1):
                                cs = cands[::order]
                                p = R.plan(cs, avail, arena, headroom_gib=headroom,
                                           baseline_preticked=None if base is None else set(base),
                                           protected_names=set(protected))
                                out = [float(p.need_mb), float(p.available_mb), float(p.short_mb),
                                       list(p.preticked_pids), float(p.freed_mb), p.reachable, p.enough_now,
                                       p.summary, p.detail, p.enough_with(0), p.enough_with(p.freed_mb)]
                                data["plan"].append({"name": sname, "rev": order < 0, "available": avail,
                                                     "arena": arena, "headroom": headroom, "baseline": base,
                                                     "protected": protected, "out": out})
    for v in [0.0, 1.0, 511.9, 512.0, 512.0000001, 1023.99, 1024.0, 1e9 + 0.5, 6963.2, 47962.11, 0.1 * 3 * 512]:
        data["floordiv"].append([v, float(v // 512.0)])
    return data


# --- fit_check ----------------------------------------------------------------------------------------------------

FC_DIR = r"C:\AI\llama b1"
FC_ENGINE = FC_DIR + r"\llama-server.exe"
FC_TOOL = FC_DIR + r"\llama-fit-params.exe"
NT_PATHS = [
    "", ".", "..", "x", r"\x", r"\\x", "C:", "C:x", r"C:\x", "C:/x", r"C:\..\x", r"C:\a\.\b\..\c\\d\\",
    r"\\srv\share\a\b", r"\\srv\share", r"\\srv", r"\\?\UNC\srv\share\x", r"\\?\C:\x\..\y", r"\\.\pipe\x",
    r"..\..\x", r"a\..\..\b", FC_TOOL, FC_DIR + r"\sub\..\llama-fit-params.exe", "C:/AI/llama b1/x.exe",
    r"C:\AI\llama b1.\x", "c:\\\u00c4I\\\u0130x", r"C:\x\\", r"/x/y",
]


@generator
def fit_check():
    import logging
    import ntpath
    from unittest import mock

    import fit_check as F
    from engines.base import FitCheck

    links: list[tuple[str, str]] = []

    def fake_real(p):
        n = ntpath.normpath(p)
        for frm, to in links:
            if n.lower() == frm.lower():
                return to
            pre = frm.lower() + "\\"
            if n.lower().startswith(pre):
                return to + "\\" + n[len(pre):]
        return n

    reasons: list[str] = []

    class Grab(logging.Handler):
        def emit(self, record):
            if record.msg.startswith("fit check refused"):
                reasons.append(record.args[0])

    logging.getLogger("agent_start").addHandler(Grab())
    j_links = [(r"C:\J", FC_DIR)]
    cases = [
        ("llama-fit-params.exe", (), 20.0, FC_ENGINE, []), (FC_DIR + r"\evil.exe", (), 20.0, FC_ENGINE, []),
        (FC_DIR + r"\llama-cli.exe", (), 20.0, FC_ENGINE, []),
        (r"llama b1\llama-fit-params.exe", (), 20.0, FC_ENGINE, []), (FC_DIR + r"\fit.bat", (), 20.0, FC_ENGINE, []),
        (FC_DIR + r"\fit.cmd", (), 20.0, FC_ENGINE, []), (FC_DIR + r"\fit.exe.bat", (), 20.0, FC_ENGINE, []),
        (FC_DIR + r"\fit.exe ", (), 20.0, FC_ENGINE, []), (FC_DIR + r"\fit", (), 20.0, FC_ENGINE, []),
        (r"C:\AI\llama-fit-params.exe", (), 20.0, FC_ENGINE, []),
        (FC_DIR + r"\sub\llama-fit-params.exe", (), 20.0, FC_ENGINE, []),
        (r"C:\AI\llama b2\llama-fit-params.exe", (), 20.0, FC_ENGINE, []),
        (r"D:\AI\llama b1\llama-fit-params.exe", (), 20.0, FC_ENGINE, []),
        (FC_DIR + r"\..\llama b1x\llama-fit-params.exe", (), 20.0, FC_ENGINE, []),
        (FC_ENGINE, ("-m", "x"), 20.0, FC_ENGINE, []),
        (FC_DIR.upper() + r"\LLAMA-SERVER.EXE", (), 20.0, FC_ENGINE, []),
        (FC_TOOL, (), 20.0, "llama-server.exe", []), (FC_TOOL, (), 20.0, "", []), (FC_TOOL, (), 20.0, None, []),
        (FC_TOOL, (), 20.0, "C:x\\llama-server.exe", []), (FC_TOOL, (), 20.0, FC_ENGINE + "\x00", []),
        (FC_TOOL, ("-m", "a\x00b"), 20.0, FC_ENGINE, []),
        (FC_TOOL, (), 0.0, FC_ENGINE, []), (FC_TOOL, (), -5.0, FC_ENGINE, []), (FC_TOOL, (), -1e20, FC_ENGINE, []),
        (FC_TOOL, (), -1e-7, FC_ENGINE, []), (FC_TOOL, (), float("nan"), FC_ENGINE, []),
        (FC_TOOL, (), float("inf"), FC_ENGINE, []), (FC_TOOL, (), float("-inf"), FC_ENGINE, []),
        (FC_TOOL + "\x00.exe", (), 20.0, FC_ENGINE, []), ("", (), 20.0, FC_ENGINE, []),
        (FC_TOOL, ("-m", r"C:\m.gguf", "-c", "8192", "-np", "1"), 20.0, FC_ENGINE, []),
        (FC_TOOL, (), 600.0, FC_ENGINE, []), (FC_TOOL, (), 0.5, FC_ENGINE, []), (FC_TOOL, (), 60.0, FC_ENGINE, []),
        (FC_DIR.upper() + r"\Llama-Fit-Params.EXE", (), 20.0, FC_ENGINE, []),
        (FC_DIR + r"\.\llama-fit-params.exe", (), 20.0, FC_ENGINE, []),
        ("C:/AI/llama b1/llama-fit-params.exe", (), 20.0, FC_ENGINE, []),
        (FC_DIR + r"\sub\..\llama-fit-params.exe", (), 20.0, FC_ENGINE, []),
        (FC_TOOL, (), 20.0, FC_DIR + r"\sub\..\llama-server.exe", []),
        (r"\\srv\share\llama-fit-params.exe", (), 20.0, r"\\srv\share\llama-server.exe", []),
        (r"\\srv\share\llama-fit-params.exe", (), 20.0, r"\\srv\other\llama-server.exe", []),
        (r"C:\J\llama-fit-params.exe", (), 20.0, FC_ENGINE, j_links),
        (r"C:\J\llama-fit-params.exe", (), 20.0, r"C:\J\llama-server.exe", j_links),
        (FC_TOOL, (), 20.0, FC_ENGINE, [(FC_TOOL, FC_ENGINE)]),
        (FC_TOOL, (), 20.0, FC_ENGINE, [(FC_DIR, r"C:\elsewhere")]),
        (FC_TOOL, (), 20.0, FC_ENGINE, [(FC_ENGINE, r"C:\elsewhere\llama-server.exe")]),
    ]
    data = {"gate": [], "ntpath": [], "tool_env": []}

    def num(t):
        return t if t == t and abs(t) != float("inf") else repr(t)

    with mock.patch.object(ntpath, "abspath", ntpath.normpath), mock.patch.object(ntpath, "realpath", fake_real):
        for prog, args, t, eng, lk in cases:
            for exists in (True, False):
                links[:] = lk
                reasons.clear()
                calls = []

                def popen(argv, **kw):
                    calls.append((argv, kw))
                    return mock.Mock(returncode=0, stdout=b"ok")

                F.run(FitCheck(prog, args, t), eng, popen=popen, exists=lambda p: exists)
                if calls:
                    argv, kw = calls[0]
                    out = {"argv": argv, "cwd": kw["cwd"], "timeout": kw["timeout"]}
                else:
                    out = {"refused": reasons[0]}
                data["gate"].append({"program": prog, "args": list(args), "timeout": num(t), "engine": eng,
                                     "links": lk, "exists": exists, "out": out})
    for p in NT_PATHS:
        data["ntpath"].append({"path": p, "out": [list(ntpath.splitroot(p)), ntpath.isabs(p), ntpath.normpath(p),
                                                  list(ntpath.split(p)), ntpath.normcase(p)]})
    envs = [[("PATH", "x"), ("LLAMA_ARG_HF_REPO", "r"), ("llama_log_file", "f"), ("HF_TOKEN", "t"),
             ("hf_token", "t"), ("LLAMA_ARG_CTX_SIZE", "8192"), ("LLAMA_ARG_MODEL_URL", "u"), ("LLAMA_RPC", "r"),
             ("LLAMA_API_KEY", "k"), ("LLAMA_DOCKER", "d"), ("OPENAI_API_KEY", "keep"), ("LLAMA_ARG_N_GPU_LAYERS", "1"),
             ("LLAMAX_TOKEN", "keep"), ("llama_arg_hf_file", "f")]]
    for env in envs:
        with mock.patch.dict(os.environ, dict(env), clear=True):
            got = F._tool_env()
        data["tool_env"].append({"env": env, "out": [[k, v] for k, v in got.items()]})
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
