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
import re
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


# The recorded data must not carry this PC's user name: the repository is public. Generators that resolve relative
# paths work inside the temporary AGENT_START_HOME, which lies in the user's profile, so its path ends up in the data.
# write() swaps the user name in such paths for "guest" (any case, any separator); the Rust tests read the same text,
# so input and expected answer change together. A user name left over afterwards stops the write.
_USER = os.path.basename(os.path.expanduser("~"))
_USER_PATH = re.compile(r"(?i)(users(?:\\\\|\\|/))" + re.escape(_USER) + r"(?=\\|/|\"|$)")


def _without_user(text: str) -> str:
    if not _USER or _USER.lower() == "guest":
        return text
    text = _USER_PATH.sub(lambda m: m.group(1) + "guest", text)
    left = re.search(r"(?i)users(?:\\\\|\\|/)" + re.escape(_USER) + r"\b", text)
    if left:
        raise SystemExit(f"the user name is still in the data near: {text[max(0, left.start() - 40):left.end() + 40]}")
    return text


def write(name: str, data) -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    text = _without_user(json.dumps(data, ensure_ascii=False, allow_nan=False, separators=(",", ":")))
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

                def popen(argv, calls=calls, **kw):
                    calls.append((argv, kw))
                    return mock.Mock(returncode=0, stdout=b"ok")

                F.run(FitCheck(prog, args, t), eng, popen=popen, exists=lambda p, exists=exists: exists)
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


# --- watchers: the pure decide() halves ---------------------------------------------------------------------------

CFG_VALUES = [None, True, False, "9", 0, -1, 1, 2.5, 7, 15, 1e9, 10**30, [], {}]


def _cfg_cases(keys: list[str], from_config, fields):
    import random

    rnd = random.Random(7)
    cases = [None, [], {}, {"x": 1}]
    for k in keys:
        for v in CFG_VALUES:
            cases.append({k: v})
    for _ in range(40):
        cases.append({k: rnd.choice(CFG_VALUES) for k in keys if rnd.random() < 0.7})
    out = []
    for c in cases:
        cfg = from_config(c)
        out.append([c, [float(getattr(cfg, f)) for f in fields]])
    return out


@generator
def idle_watch():
    import random

    import idle_watch as I

    vals = [0, 15, 30, 60, 120, 7, -15, True, False, None, 15.0, "15", "Keep running", "Off after 15 min",
            "Off after 1 hour", "Off after 2 hours", "off after 1 hour", [15]]
    data = {"parse": [[v, I.parse(v)] for v in vals], "runs": []}
    rnd = random.Random(3)
    for run in range(20):
        w = I.IdleWatch()
        t = rnd.uniform(0, 1e6)
        steps = []
        minutes = rnd.choice([15, 30, "Off after 15 min", 0, 7, None])
        pool = [f"r{i}" for i in range(6)]
        for _ in range(rnd.choice([50, 200, 600])):
            r = rnd.random()
            if r < 0.01:
                w.reset()
                steps.append({"reset": True})
                continue
            t += (rnd.choice([0.5, 1.0, 2.0, 2.0, 3.25, 4.9, 5.0, 5.01, 30.0, -1.0, 0.0]) if run % 2
                  else rnd.choice([2.0, 3.3, 4.9, 5.0, 1.7, 0.1]))
            now = t if rnd.random() > 0.03 else rnd.choice([None, "x", True])
            quiet = run % 2 == 0
            known = rnd.random() > (0.0005 if quiet else 0.05)
            busy = rnd.random() < (0.0005 if quiet else 0.05)
            ids = rnd.sample(pool, rnd.randint(0, 2)) if rnd.random() < (0.002 if quiet else 0.1) else []
            if rnd.random() < (0.0005 if quiet else 0.02):
                pool.append(f"r{len(pool)}")
            out = w.observe(now, minutes=minutes, known=known, busy=busy, request_ids=ids)
            steps.append({"now": now if not isinstance(now, bool) else None, "minutes": minutes, "known": known,
                          "busy": busy, "ids": ids, "out": out, "idle": w.idle_s})
        data["runs"].append(steps)
    for minutes, dt, t0 in ((15, 2.5, 0.1), ("Off after 15 min", 4.9, 1e6 + 0.37), (30, 1.7, 12.3)):
        w = I.IdleWatch()
        steps = []
        t = t0
        for k in range(1400):
            t += dt
            ids = ["late"] if k == 700 else []
            out = w.observe(t, minutes=minutes, known=True, busy=False, request_ids=ids)
            steps.append({"now": t, "minutes": minutes, "known": True, "busy": False, "ids": ids, "out": out,
                          "idle": w.idle_s})
        data["runs"].append(steps)
    return data


@generator
def fit_watch():
    import random

    import fit_watch as W

    keys = list(W.CONFIG_DEFAULTS)
    data = {"config": _cfg_cases(keys, W.FitConfig.from_config, ["vram_pct", "cpu_pct", "sustain_s", "clear_s"]),
            "runs": []}
    rnd = random.Random(5)
    for _ in range(20):
        cfg = rnd.choice([None, {"fit_watch_sustain_s": 3, "fit_watch_clear_s": 4}, {"fit_watch_vram_pct": 95}])
        gap = rnd.choice([5.0, 2.0])
        c = W.FitConfig.from_config(cfg)
        s = W.FitState()
        t = rnd.uniform(0, 1e5)
        steps = []
        mode = rnd.random()
        for _ in range(300):
            t += rnd.choice([1.0, 1.0, 1.0, 0.7, 1.3, 2.0, 6.0, -0.5])
            now = t if rnd.random() > 0.02 else rnd.choice([None, float("nan")])
            gen = rnd.random() < (0.97 if mode < 0.5 else 0.5)
            hot = rnd.random() < ((0.97 if mode < 0.5 else 0.7) if (int(t) // 40) % 2 == 0 else 0.03)
            used = rnd.choice([15800.0, 16100.0, 14000.0]) if hot else rnd.choice([12000.0, 15000.0])
            cpu = rnd.choice([30.0, 45.0, 25.0]) if hot else rnd.choice([6.0, 24.9])
            total = 16303.0
            if rnd.random() < 0.03:
                used, total, cpu = rnd.choice([(None, total, cpu), (used, 0.0, cpu), (used, total, -1.0)])
            ch, s = W.decide(s, now, generating=gen, vram_used_mb=used, vram_total_mb=total, cpu_share_pct=cpu,
                             cfg=c, max_gap_s=gap)
            steps.append({"now": now if now == now else None, "gen": gen, "used": used, "total": total, "cpu": cpu,
                          "out": [ch, [s.slow, s.slow_s, s.clear_s, s.last_t, s.last_kind]]})
        data["runs"].append({"cfg": cfg, "gap": gap, "steps": steps})
    for t0 in (0.0, 1e5 + 0.123, 777.77, 3.3e7 + 0.01, 12.345):
        for dts in ((0.7, 1.3), (0.9, 1.1), (0.3, 0.6, 1.1)):
            c = W.FitConfig()
            s = W.FitState()
            t, steps = t0, []
            for k in range(120):
                t += dts[k % len(dts)]
                hot = (k // 30) % 2 == 0
                ch, s = W.decide(s, t, generating=True, vram_used_mb=16000.0 if hot else 9000.0,
                                 vram_total_mb=16303.0, cpu_share_pct=40.0 if hot else 5.0, cfg=c)
                steps.append({"now": t, "gen": True, "used": 16000.0 if hot else 9000.0, "total": 16303.0,
                              "cpu": 40.0 if hot else 5.0,
                              "out": [ch, [s.slow, s.slow_s, s.clear_s, s.last_t, s.last_kind]]})
            data["runs"].append({"cfg": None, "gap": 5.0, "steps": steps})
    return data


@generator
def resume_watch():
    import random

    import resume_watch as R

    data = {"config": _cfg_cases(list(R.CONFIG_DEFAULTS), R.ResumeConfig.from_config, ["confirm_s", "expire_s"]),
            "runs": []}
    rnd = random.Random(9)
    for _ in range(60):
        confirm, gap, expire = rnd.choice([(10.0, 15.0, 6 * 3600.0), (3.0, 4.0, 60.0), (30.0, 15.0, 600.0)])
        start = rnd.uniform(0, 1e5)
        s = R.ResumeState(start=start)
        t = start + rnd.choice([0.0, 0.5, 2.0])
        steps = []
        for _ in range(rnd.choice([20, 80, 200])):
            t += rnd.choice([5.0, 5.0, 4.9, 2.5, 16.0, -3.0, 0.0, 400.0 if rnd.random() < 0.05 else 5.0])
            running = rnd.random() < 0.3
            closed, s = R.decide(s, running, t, confirm_s=confirm, max_gap_s=gap, expire_s=expire)
            steps.append({"running": running, "now": t,
                          "out": [closed, s.seen_running, s.missing_since, s.last_obs, s.closed_for, s.done]})
        data["runs"].append({"confirm": confirm, "gap": gap, "expire": expire, "start": start, "steps": steps})
    return data


def _mem_step(t, a_now, total, cur, private, live_idx, apps, reps, st):
    def keys(it):
        return sorted([list(k) for k in it])

    out_reps = [[r.name, r.title, r.pid, r.create_time, r.exe, float(r.ram_mb), r.member_count,
                 float(r.avail_mb), float(r.avail_eff_mb), float(r.floor_mb), float(r.baseline_avail_mb),
                 float(r.app_threshold_mb), float(r.sustained_s), r.reason, keys(r.members),
                 r.strata_mb, r.strata_peak_mb, r.why()] for r in reps]
    state = [st.baseline_avail_mb, st.baseline_strata_mb, st.peak_strata_mb, st.evict_since, st.evict_last,
             st.evict_reported, sorted([[k[0], k[1], v] for k, v in st.since.items()]),
             sorted([[k[0], k[1], v] for k, v in st.last_seen.items()]), keys(st.reported),
             keys(st.reported_members)]
    return {"now": t, "avail": a_now, "total": total, "strata": cur, "private": private,
            "apps": [[idx, a.ram_mb] for idx, a in zip(live_idx, apps)], "out": [out_reps, state]}


@generator
def mem_watch():
    import random

    import mem_watch as M

    fields = ["app_mb", "sustain_s", "floor_baseline_pct", "floor_total_pct", "evict_pct", "evict_sustain_s",
              "evict_app_mb"]
    data = {"config": _cfg_cases(list(M.CONFIG_DEFAULTS), M.MemConfig.from_config, fields), "runs": []}
    rnd = random.Random(11)
    GB = 1024.0
    for _ in range(24):
        arm = 1_700_000_000.0 + rnd.uniform(0, 1000)
        cfg = rnd.choice([None, {"mem_watch_sustain_s": 3, "mem_watch_evict_sustain_s": 3},
                          {"mem_watch_app_mb": 1024, "mem_watch_evict_app_mb": 64}])
        c = M.MemConfig.from_config(cfg)
        gap = rnd.choice([10.0, 4.0])
        claimed = rnd.choice([[], ["c:\\games\\elden"]])
        st = M.MemState(arm_time=arm)
        pool = []
        for i in range(8):
            pid = 100 + i
            ct = arm + rnd.choice([-500.0, 0.0, 10.5, 60.25, 120.0, 300.0])
            pool.append({"pid": pid, "ct": ct, "ram": rnd.choice([300.0, 700.0, 2048.5, 4096.0, 6000.25, 12000.0]),
                         "games": rnd.choice([[], [], ["c:\\games\\elden"], ["c:\\games\\other"]]),
                         "members": [[pid, ct]] + [[1000 + pid * 10 + k, ct + k] for k in range(rnd.randint(0, 2))]})
        if rnd.random() < 0.3:                          # an app that shares a process with another (regrouped)
            pool.append(dict(pool[0], pid=999, ct=pool[0]["ct"] + 5.0,
                             members=[[999, pool[0]["ct"] + 5.0]] + pool[0]["members"][1:]))
        t = rnd.uniform(0, 1e4)
        total = rnd.choice([65536.0, 0.0, 32768.0])
        strata = rnd.choice([None, 46000.0, 30000.0])
        unload = rnd.random() < 0.4
        avail = rnd.uniform(3, 20) * GB
        steps = []
        for k in range(120):
            t += rnd.choice([3.0, 3.0, 3.0, 2.5, 11.0, -1.0])
            phase = (k // 30) % 4
            if strata is not None and phase == 2 and unload:
                cur = strata * 0.1
            elif strata is not None and phase == 2 and rnd.random() < 0.5:
                cur = strata * rnd.choice([0.2, 0.45, 0.9])
            else:
                cur = strata if strata is None else strata + rnd.choice([0.0, 500.0, -300.0])
            private = None if cur is None or rnd.random() < 0.5 else cur * 0.98
            a_now = max(100.0, avail * rnd.choice([0.1, 0.15, 0.5, 1.0, 1.2]) if phase in (1, 2) else avail)
            if phase == 2 and (unload or rnd.random() < 0.2):
                a_now = avail + 40000.0                  # an unload gives the memory back
            live_idx = [i for i in range(len(pool)) if rnd.random() < 0.85]
            live = [pool[i] for i in live_idx]
            apps = []
            for p in live:
                ram = p["ram"] * rnd.choice([1.0, 1.0, 0.5, 1.5])
                apps.append(M.AppView(key=(p["pid"], p["ct"]), pid=p["pid"], create_time=p["ct"],
                                      name=f"app{p['pid']}.exe", title=f"App {p['pid']}",
                                      exe=f"c:\\apps\\app{p['pid']}.exe", ram_mb=ram,
                                      members=frozenset(tuple(m) for m in p["members"]),
                                      game_keys=frozenset(p["games"])))
            reps, st = M.decide(st, apps, t, a_now, total, c, strata_mb=cur, engine_private_mb=private,
                                game_claimed=claimed, max_gap_s=gap)

            steps.append(_mem_step(t, a_now, total, cur, private, live_idx, apps, reps, st))
        data["runs"].append({"arm": arm, "cfg": cfg, "gap": gap, "claimed": claimed, "pool": pool, "steps": steps})
    for unload in (True, False):                     # scripted: Strata loses its RAM, given back (unload) or not
        arm = 1_700_000_000.0
        pool = [{"pid": 7, "ct": arm + 30.5, "ram": 2048.0, "games": [], "members": [[7, arm + 30.5]]},
                {"pid": 8, "ct": arm + 31.5, "ram": 900.0, "games": [], "members": [[8, arm + 31.5], [80, arm + 32.0]]}]
        st = M.MemState(arm_time=arm)
        c = M.MemConfig()
        t, steps = 50.0, []
        for k in range(20):
            t += 3.0
            cur = 46000.0 if k < 4 else 4600.0
            a_now = 10000.0 if (k < 4 or not unload) else 50000.0
            apps = [M.AppView(key=(p["pid"], p["ct"]), pid=p["pid"], create_time=p["ct"], name=f"app{p['pid']}.exe",
                              title=f"App {p['pid']}", exe=f"c:\\apps\\app{p['pid']}.exe", ram_mb=p["ram"],
                              members=frozenset(tuple(m) for m in p["members"]), game_keys=frozenset())
                    for p in pool]
            reps, st = M.decide(st, apps, t, a_now, 65536.0, c, strata_mb=cur, engine_private_mb=None)
            steps.append(_mem_step(t, a_now, 65536.0, cur, None, list(range(len(pool))), apps, reps, st))
        data["runs"].append({"arm": arm, "cfg": None, "gap": 10.0, "claimed": [], "pool": pool, "steps": steps})
    return data


# --- metrics_store ------------------------------------------------------------------------------------------------

@generator
def metrics_store():
    import contextlib
    import copy
    import io
    import random

    import metrics_store as ms

    sys.path.insert(0, str(ROOT / "tests"))
    import test_metrics_sample as tm

    def out(s):
        if s is None:
            return None
        lv = s.live
        live = None if lv is None else [lv.state, lv.queued, lv.phase, lv.in_tool_call, lv.tool, lv.prompt_read,
                                        lv.prompt_total, lv.prompt_tokens, lv.generated, lv.max_tokens, lv.decode_tps,
                                        lv.decode_tps_mean, lv.prompt_tps_mean]
        end = None if s.last_end is None else [s.last_end.tool_call, s.last_end.tool]
        return [s.model, [[r.key, r.time, r.decode_tps, r.prompt_tps, r.prompt_tokens, r.generated_tokens]
                          for r in s.requests], live, s.clock, list(s.vram_mb) if s.vram_mb else None, end,
                s.context_tokens, s.context_window]

    docs: list = []
    real = ms.strata_sample

    def record(doc):
        try:                                   # only what parsed JSON can hold (no NaN / inf / tuples)
            text = json.dumps(doc, allow_nan=False)
        except (TypeError, ValueError):
            text = None
        if text is not None and json.loads(text) == doc:
            docs.append(copy.deepcopy(doc))
        return real(doc)

    ms.strata_sample = tm.strata_sample = record     # harvest the documents the Python suite feeds it
    try:
        with contextlib.redirect_stdout(io.StringIO()):
            for fn in (tm.test_strata_sample_mapping, tm.test_strata_sample_garbage, tm.test_context_indicator,
                       tm.test_ingest_equivalence):
                fn()
    finally:
        ms.strata_sample = tm.strata_sample = real
    rnd = random.Random(13)
    vals = [None, True, False, 0, -1, 3, 15, 16, 17, 255.5, 256, 300, 2000, 1.5e6, "12", "", [], {}, 49.9, 50, 1e15]
    ids = [None, "", "r1", 7, 7.0, 0, False, True, [1, "a"], {"k": "it's"}, "a'b", 'q"\'', "tab\there", -0.0, 1e20]
    phases = [None, 5, "thinking", "writing a tool call", "writing a tool call: web_search",
              "writing a tool call:  ", "writing a tool call: a: b ", "tool call complete", "tool call complete: x",
              "Writing a tool call", "writing a tool calls: zz"]
    states = [None, "idle", "reading", "generating", "GENERATING", 3]
    for _ in range(400):
        reqs = []
        for k in range(rnd.randint(0, 6)):
            r = {}
            for key in ("prompt_tokens", "prompt_total", "prompt_read", "reused", "output_tokens", "engine_generated",
                        "prompt_ms", "decode_tok_s"):
                if rnd.random() < 0.7:
                    r[key] = rnd.choice(vals)
            if rnd.random() < 0.8:
                r["id"] = rnd.choice(ids)
            if rnd.random() < 0.8:
                r["time"] = rnd.choice([1000.0, 1000.0 - k * 50, 880.0, 879.9, 1e9 + 0.25, "t", None, 5])
            reqs.append(r if rnd.random() > 0.05 else rnd.choice([3, "x", None]))
        live = {k: rnd.choice(vals) for k in ("queued", "prompt_read", "prompt_total", "prompt_tokens", "generated",
                                              "max_tokens", "tok_s", "tok_s_mean", "prefill_tok_s_mean")
                if rnd.random() < 0.6}
        live["state"] = rnd.choice(states)
        live["phase"] = rnd.choice(phases)
        doc = {"engine": rnd.choice([{"model": "m", "max_context": rnd.choice(vals)}, {"model": 5}, "x", None]),
               "live": live if rnd.random() > 0.1 else rnd.choice([None, [], "idle"]),
               "requests": reqs if rnd.random() > 0.05 else rnd.choice([None, {}, "x"]),
               "hardware": rnd.choice([{"gpu_mem_used": 8.0 * 2**30, "gpu_mem_total": 16.0 * 2**30},
                                       {"gpu_mem_used": 1, "gpu_mem_total": 0}, {"gpu_mem_total": 5}, None, []]),
               "time": rnd.choice([5000.0, None, True, "x", 12])}
        if rnd.random() < 0.3:
            doc["_last_end"] = rnd.choice([{"phase": rnd.choice(phases), "tool": rnd.choice([None, "", "t", 3])},
                                           None, "x"])
        docs.append(doc)
    docs += [None, [], "x", 5, True]
    data = {"sample": [{"doc": d, "out": out(real(d))} for d in docs], "end": [], "visible": []}
    for p in phases:
        for t in (None, "", "named", 3):
            e = ms.strata_request_end(p, t)
            data["end"].append({"phase": [p], "tool": [t], "out": [e.tool_call, e.tool]})
    for st in (None, "ACTIVE", "active", "OFF"):
        for f in (0, 1, 3):
            data["visible"].append([st, f, ms.context_visible(st, f)])
    return data


# --- config_store -------------------------------------------------------------------------------------------------

@generator
def config_store():
    import config_store as cs

    files: list[bytes] = [
        (ROOT / "config.default.json").read_bytes(),
        b"{}", b"{}\n", b"\xef\xbb\xbf{\"port\": 9931}", b"{\r\n  \"port\": 9931,\r\n  \"x\": [1, 2]\r\n}\r\n",
        b"[1]", b"null", b"5", b"\"x\"", b"", b"{nope", b"{\"a\": 1,}", b"{\"a\": \xff}", b"\xef\xbb\xbf",
        "{\"name\": \"\u00e9\u4e2d\U0001f600\", \"esc\": \"\\u00e9\\ud83d\\ude00\\/\\b\\f\\n\\r\\t\\u0001\\u001f\"}"
        .encode("utf-8"),
        "{\"raw\": \"\x7f\u2028\u00a0 \"}".encode("utf-8"),
        b"{\"f\": [0.1, 1.0, -0.0, 1e16, 1E-7, 1.5e300, 1e400, -1e400, 2.675, 100.0, 123456789.123456789]}",
        b"{\"i\": [0, -0, 12345678901234567890123, -5, 9223372036854775808]}",
        b"{\"n\": NaN, \"p\": Infinity, \"m\": -Infinity}",
        b"{\"a\": 1, \"b\": 2, \"a\": 3}", b"{\"x\": {\"a\": 1, \"b\": 2, \"a\": 3}}",
        b"{\"port\": \"9931\", \"game_dirs\": [], \"user_whitelist\": {\"x\": {\"y\": [[], {}, [{}]]}}}",
        b"{\"t\": true, \"f\": false, \"z\": null, \"s\": \"\"}",
        b"{\"lone\": \"\\ud800\"}",
        b"{\"tab\": \"a\tb\"}",
        b"  \t\r\n{\"ws\"  :  [ 1 ,2 ] }  \n\n",
        b"{\"a\": 1} x",
        b"{\"deep\": [[[[[[[[[[\"x\"]]]]]]]]]]}",
        b"{\"q\": \"\\\"quoted\\\" \\\\ back\"}",
        b"{\"k\\u00e9y\": 1, \"\": 2}",
        b"{\"num\": 01}",
        b"{\"num\": 1.}",
        b"{\"num\": -}",
    ]

    def change(cfg):
        cfg["port"] = 9931
        cfg.pop("user_whitelist", None)
        cfg["new_key"] = ["\u00e9\x01\"", 0.1, None]

    data = {"files": [], "server_root": [], "temp_names": []}
    with tempfile.TemporaryDirectory() as d:
        for n, raw in enumerate(files):
            p = Path(d) / f"c{n}.json"
            q = Path(d) / f"s{n}.json"
            p.write_bytes(raw)
            try:
                cs.save_config(cs.load_config(p), q)
                saved = q.read_bytes().hex()
            except Exception:  # noqa: BLE001 - any failure: the Rust side must fail too
                saved = None
            try:
                cs.update(change, path=p)
                updated = p.read_bytes().hex()
            except Exception:  # noqa: BLE001
                updated = None
                assert p.read_bytes() == raw
            data["files"].append({"in": raw.hex(), "saved": saved, "updated": updated})
    for u in ["http://127.0.0.1:8080/v1", "http://127.0.0.1:8080/v1/", "http://h:1", "http://h:1/v1//", "/v1", "",
              "http://h/v10", "http://h/V1"]:
        data["server_root"].append([u, cs.server_root(u)])
    for nm in [".config-abcdefgh.json", ".config-ab_d1234.json", ".config-ABCDEFGH.json", ".config-dir1234.json",
               ".config-dir12345.json", "config-abcdefgh.json", ".config-abcdefgh.json.bak",
               ".config-abcdefg\u00e9.json"]:
        data["temp_names"].append([nm, bool(cs.CONFIG_TEMP_RE.fullmatch(nm))])
    return data


def load_plugins() -> None:
    """Generators kept in their own file: xtask/golden_<module>.py defining NAME and generate() -> data."""
    import importlib.util

    for path in sorted(Path(__file__).parent.glob("golden_*.py")):
        spec = importlib.util.spec_from_file_location(path.stem, path)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        GENERATORS[mod.NAME] = mod.generate


def main(argv: list[str]) -> int:
    load_plugins()
    names = argv or list(GENERATORS)
    for n in names:
        if n not in GENERATORS:
            print(f"unknown module {n}; known: {', '.join(GENERATORS)}")
            return 2
        write(n, GENERATORS[n]())
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
