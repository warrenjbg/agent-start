"""Golden data for crates/core/src/engines: the identity and sweep rules of engines/strata.py and the identity half
of engines/llama_cpp.py, plus build_apps with the engine's sweep rule (ProcessDetector._engine_protects).

Synthetic data only: no process is read, started or ended, no port is contacted. Links are not resolved
(os.path.realpath is abspath here, as the Rust fake host does), the environment the wide-folder rule reads is fixed,
and "which files exist" is a fixed set.
"""
from __future__ import annotations

import importlib.util
import itertools
import os
import random
from pathlib import Path

NAME = "engines"

ENV = {"USERPROFILE": r"C:\Users\me", "SystemRoot": r"C:\Windows", "windir": r"C:\Windows",
       "ProgramFiles": r"C:\Program Files", "ProgramFiles(x86)": r"C:\Program Files (x86)",
       "ProgramW6432": r"C:\Program Files", "ProgramData": r"C:\ProgramData", "PUBLIC": r"C:\Users\Public",
       "APPDATA": r"C:\Users\me\AppData\Roaming", "LOCALAPPDATA": r"C:\Users\me\AppData\Local"}
S = r"C:\AI\Strata"
PY = S + r"\.venv\Scripts\python.exe"
SERVE = S + r"\serve\server.py"
FILES = {PY, r"C:\Py\python.exe", r"C:\AI\Strata\run-x.bat", r"C:\llama\llama-server.exe", r"C:\x\pythonw.exe",
         r"C:\x\py.exe", r"C:\x\python3.14.exe", r"C:\llama\a.gguf", r"C:\m\x.gguf", r"C:\llama\models\rel.gguf",
         r"C:\llama\start.bat", r"C:\llama\llama-server.exe.bak"}
DIRS = {S, S + r"\serve", r"C:\AI", r"C:\x", r"C:\llama", r"C:\llama\models", r"C:\m"}

STRATA_DIRS = ["", S, S + "\\", "c:/ai/strata", "C:\\", "c:", r"C:\Users\me", r"C:\Users", r"C:\Users\me\Downloads",
               r"C:\Users\me\Strata", r"C:\Program Files\Strata", r"\\nas\share", r"\\nas\share\Strata", "relative",
               '"C:\\AI\\Strata"', r"C:\AI\Strata\..\Strata", r"C:\Windows\System32",
               "C:\\AI\\Strata.", "C:\\AI\\Strata. . ", r"C:\Users\me\Downloads. "]
CMDS = [
    None, [], [PY, SERVE], [PY, SERVE, "--port", "9000"], [PY, SERVE, "--port=8080"], ["python", r"serve\server.py"],
    ["python", "serve/server.py", "--port", "8080"], [PY, "-u", "-X", "utf8", SERVE], [PY, "-Xutf8", SERVE],
    [PY, "-m", "serve.server"], [PY, "-Bm", SERVE], [PY, "-c", "print(1)", SERVE], [PY, "--version", SERVE],
    ["py", "-3.14", SERVE], [PY, '"' + SERVE + '"'], [PY, SERVE + ".bak"], [PY, r"C:\x\myserve\server.py"],
    [PY, r"C:\x\serve\server.pyc"], [r"C:\VSCode\Code.exe", SERVE], ["bash", "-c", "python serve/server.py"],
    ["hermes", "chat", "-q", r"fix C:\x\serve\server.py"], ["x.exe"], ["X.EXE"], [PY, r"C:\Other\serve\server.py"],
    [PY, r"C:\Other\serve\server.py", "--port", "8080"], [PY, "-W", "ignore", SERVE, "--port", " 8080 "],
    [PY, SERVE, "--port", "+80_80"], [PY, SERVE, "--port", "x"], [PY, SERVE, "--port", "99999999999999999999"],
    [PY, SERVE, "--port=-99999999999999999999"], [PY, "-"], [PY, "-X"], [PY, SERVE, "--port"],
    [r"C:\llama\llama-server.exe", "-m", "a.gguf", "--port", "9931"],
    [r"C:\llama\llama-server.exe", "--model", "a.gguf", "--port", "9931", "--port", "9932"],
    [r"C:\llama\llama-server.exe", "--port", "9931"], [r"C:\llama\llama-server.exe", "-m", " ", "--port", "9931"],
    [r"C:\llama\llama-server.exe", "-hf", "org/x", "--port=9931"], ['"C:\\llama\\LLAMA-SERVER.exe"', "-m", "x"],
    [r"C:\llama\llama-server.exe", "--hf_repo", "org/x", "--port", "065535"], [r"C:\llama\llama-server.exe", "-m"],
]
NAMES = [None, "python.exe", "pythonw.exe", "py.exe", "python3.14.exe", "pythonista.exe", "Code.exe", "bash.exe",
         "llama-server.exe", "LLAMA-SERVER.EXE", " llama-server.exe ", "cmd.exe"]
EXES = [None, "", PY, r"C:\Py\python.exe", S + r"\engine\strata.exe", S + r"\engine\helper.exe",
        S + r"\strata-vision.exe", S + r"\bin\strata-vision.exe", S + r"\.venv\Scripts\pythonw.exe",
        S + r"\tools\other.exe", S + r"\enginex\strata2.exe", S + r"\enginex\x.exe", r"C:\AI\StrataX\engine\strata.exe",
        r"C:\AI\StrataX\x.exe", r"C:\Other\x.exe", S, S.upper() + r"\ENGINE\X.EXE", r"C:\engine\x.exe",
        r"C:\tools\python.exe", r"C:\Users\me\engine\strata.exe", r"C:\llama\llama-server.exe",
        r"C:\llama\llama-connect.exe", r"C:\llama\sub\llama-connect.exe", r"C:\other\llama-server.exe",
        r"C:\llama\x.exe", r"C:\llama-server.exe", r"C:\x.exe", "C:\\x\\llama-\u017ferver.exe", S + r"\engine\x.exe. ",
        "C:\\AI\\Strata.\\engine\\strata.exe", r"relative\llama-connect.exe", '"' + PY + '"']
CWDS = [None, "", S, r"C:\Other"]
LLAMA_CFGS = [{}, {"launch_cmd": [r"C:\llama\llama-server.exe", "-m", "a.gguf"], "port": 9931},
              {"launch_cmd": [r"C:\llama\llama-server.exe"], "port": "9931"},
              {"launch_cmd": [r"C:\llama\llama-server.exe"], "port": 9931.7},
              {"launch_cmd": [r"C:\llama-server.exe"], "port": 9931},
              {"launch_cmd": ["llama-server.exe"], "port": 9931}, {"launch_cmd": [PY, SERVE], "port": 9931},
              {"launch_cmd": [r"C:\llama\llama-server.exe"], "port": True},
              {"launch_cmd": [r"C:\llama\llama-server.exe"], "port": 0},
              {"launch_cmd": [r" C:\llama\llama-server.exe "], "port": 9931, "api_key": " k "},
              {"launch_cmd": [r"C:\llama\llama-server.exe"], "port": 9931, "api_key": "a\nb"}]
PAR_CMDS = [["cmd.exe", "/c", '"' + S + r'\run-swift.bat"'], ["cmd.exe", "/c", S + r"\run-swift.bat"],
            ["cmd.exe", "/c", "run-swift.bat"], ["cmd.exe", "/k", '"' + S + r'\run-swift.bat"'], ["cmd.exe"],
            ["cmd.exe", "/c", r"C:\Other\run-x.bat"], ["cmd.exe", "/c", r"C:\AI\StrataX\run-x.bat"],
            ["cmd.exe", "/c", r"C:\Mine\run-own.bat"], ["cmd.exe", "/C", S + r"\myrun-a.bat.bat x"],
            ["cmd.exe", "/c", '"' + S + r'\sub dir\run-a b.bat"'], ["cmd.exe", "/c", S + r"\run.bat"],
            ["cmd.exe", "/c", '"' + S + r'\run-a.bat" && "' + S + r'\run-b.bat"'], ["cmd.exe", "/c", r"C:\run-x.bat"],
            ["cmd.exe", "/cx", S + r"\run-x.bat"], ["cmd", "/c", "x run-a.bat\trun-b.BAT"],
            ["cmd.exe", "/c", "a/run-x.bat"],
            ["cmd.exe", "/c", '"' + S + r'\run-x.bat.txt"'], None]


def _load_detector_cases():
    spec = importlib.util.spec_from_file_location("golden_detector", Path(__file__).parent / "golden_detector.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class FakeProc:
    def __init__(self, pid, name, cmd, exe, cwd=None, ctime=None, ppid=None):
        self.pid, self._name, self._cmd, self._exe, self._cwd = pid, name, cmd, exe, cwd
        self._ctime = float(pid) if ctime is None else ctime

    def _get(self, v):
        if v is None:
            import psutil
            raise psutil.AccessDenied(self.pid)
        return v

    def name(self): return self._get(self._name)
    def cmdline(self): return self._get(self._cmd)
    def exe(self): return self._get(self._exe)
    def cwd(self): return self._get(self._cwd)
    def create_time(self): return self._ctime


def generate():
    old_env = {k: os.environ.get(k) for k in ENV}
    old = (os.path.realpath, os.path.isfile, os.path.isdir, os.getcwd())
    os.makedirs(os.environ["AGENT_START_HOME"], exist_ok=True)
    import detector  # noqa: F401  - every import first: loaders look for their files with os.path.isfile
    import load_progress  # noqa: F401
    import psutil  # noqa: F401
    from engines import base, llama_cpp, strata  # noqa: F401
    try:
        os.environ.update(ENV)
        os.path.realpath = os.path.abspath
        os.path.isfile = lambda p: str(p) in FILES
        os.path.isdir = lambda p: str(p) in DIRS
        os.chdir(os.environ["AGENT_START_HOME"])
        return _generate(os.getcwd())
    finally:
        os.path.realpath, os.path.isfile, os.path.isdir = old[:3]
        os.chdir(old[3])
        for k, v in old_env.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v


def _generate(cwd):
    from engines import base
    from engines import llama_cpp as lc
    from engines import strata as st
    se, le = st.StrataEngine(), lc.LlamaCppEngine()

    wide = [{"d": d, "wide": base.wide_dir(d), "prefix": base.dir_prefix(d),
             "ident": st.identity_prefix({"strata_dir": d})}
            for d in STRATA_DIRS + [r"C:\Users\me\AppData", r"C:\ProgramData\x", r"C:\Users\Public\x", "  ", "C:/"]]

    cmd_rows = []
    for cmd in CMDS:
        row = {"cmd": cmd, "run_i": st.run_script_index(cmd), "explicit": base.explicit_port(cmd or []),
               "eff": lc.effective_port((cmd or [])[1:]), "has_model": lc.has_model((cmd or [])[1:]),
               "strict": {n or "": st.is_strata_cmd(n, cmd) for n in NAMES},
               "llama": {n or "": le.is_server_process(n, cmd) for n in NAMES}}
        cmd_rows.append(row)

    proc_rows = []
    for cmd, exe, sdir in itertools.product(CMDS, EXES, STRATA_DIRS):
        cfg = {"strata_dir": sdir}
        proc_rows.append({"c": CMDS.index(cmd), "e": EXES.index(exe), "s": STRATA_DIRS.index(sdir),
                          "protects": se.protects_process(cmd, exe, cfg),
                          "owns": se.owns_child(FakeProc(7, "x.exe", cmd, exe), cfg)})

    claim_rows = []
    for cmd, sdir, port in itertools.product([c for c in CMDS if c is not None], STRATA_DIRS, (8080, 9000, 9931)):
        cfg = {"strata_dir": sdir}
        claim_rows.append({"c": CMDS.index(cmd), "s": STRATA_DIRS.index(sdir), "port": port,
                           "strata": se.claims_port(cmd, port, cfg),
                           "llama": le.claims_port(cmd, port, cfg)})

    verify_rows = []
    for cmd, sdir, wd in itertools.product(CMDS, STRATA_DIRS, CWDS):
        verify_rows.append({"c": CMDS.index(cmd), "s": STRATA_DIRS.index(sdir), "cwd": wd,
                            "v": se.verified_by_process(FakeProc(1, "python.exe", cmd, PY, wd), {"strata_dir": sdir})})

    llama_rows = []
    for i, cfg in enumerate(LLAMA_CFGS):
        lexes = [e for e in EXES if e is None or "llama" in e or e in ("", PY, r"C:\x.exe", r"C:\Other\x.exe")]
        for cmd, exe, name in itertools.product(CMDS, lexes, ("llama-server.exe", None, "x.exe")):
            llama_rows.append({"cfg": i, "c": CMDS.index(cmd), "e": EXES.index(exe), "name": name,
                               "p": le.protects_process(cmd, exe, cfg),
                               "v": le.verified_by_process(FakeProc(1, name, cmd, exe), cfg),
                               "o": le.owns_child(FakeProc(1, name, cmd, exe), cfg)})

    launcher_rows = []
    for pcmd, wd, sdir, bat, pct, pname in itertools.product(
            PAR_CMDS, (None, S, r"C:\Other"), ("", S, "C:\\"),
            ("", r"C:\Mine\run-own.bat", "run-own.bat", S + r"\run-swift.bat"),
            (50.0, 500.0), ("cmd.exe", "CMD", "powershell.exe", None)):
        par = FakeProc(50, pname, pcmd, r"C:\Windows\System32\cmd.exe", wd, ctime=pct)
        root = FakeProc(100, "python.exe", [PY, SERVE], PY, ctime=100.0)
        par_of = par
        root.parent = lambda p=par_of: p  # type: ignore[attr-defined]
        cfg = {"strata_dir": sdir, "launcher_bat": bat}
        launcher_rows.append({"pcmd": pcmd, "cwd": wd, "sdir": sdir, "bat": bat, "pct": pct, "pname": pname,
                              "launcher": se.launcher_process(root, cfg) is par})

    class R:  # HttpReply factory
        pass
    replies = [(None, None, {}), (200, {"service": "strata", "loaded": True, "model": "swift"}, {}),
               (200, {"service": "strata", "loaded": False}, {}), (200, {"service": "other", "loaded": True}, {}),
               (200, {"service": "strata", "loaded": 1, "model": 5}, {}), (200, [1], {}),
               (500, {"service": "strata"}, {}),
               (200, {"service": "strata", "model": ""}, {}), (200, None, {}),
               (200, {"status": "ok"}, {"server": "llama.cpp"}), (200, {"status": "ok"}, {"server": " llama.cpp "}),
               (200, {"status": "ok"}, {"server": "nginx"}), (200, {"status": "no"}, {"server": "llama.cpp"}),
               (503, {"error": {"message": "Loading model", "type": "x"}}, {"server": "llama.cpp"}),
               (503, {"error": {"message": "busy", "type": "unavailable_error"}}, {"server": "llama.cpp"}),
               (503, {"error": "Loading model"}, {"server": "llama.cpp"}), (404, {}, {"server": "llama.cpp"})]
    probe_rows = []
    for code, body, hdrs in replies:
        rep = base.HttpReply(code, body, hdrs)
        http = (lambda r: (lambda m, p, t: r))(rep)
        s1, s2 = se.probe(http, 1.0), le.probe(http, 1.0)
        probe_rows.append({"code": code, "body": body, "headers": hdrs,
                           "strata": [s1.answered, s1.is_engine, s1.loaded, s1.model],
                           "llama": [s2.answered, s2.is_engine, s2.loaded, s2.model]})

    plan_rows = []
    for cmd, sdir, lcwd in itertools.product(
            ([], [PY, SERVE], [r"C:\AI\Strata\run-x.bat"], [r"C:\gone\python.exe"],
             [r"C:\llama\llama-server.exe", "-m", "x"],
             [r"C:\x\pythonw.exe"], [r"C:\x\py.exe", SERVE], [r"C:\x\python3.14.exe"], [" " + PY], [""], ["run"]),
            ("", S, r"C:\nope"), ("", S + r"\serve", r"C:\gone")):
        cfg = {"launch_cmd": cmd, "strata_dir": sdir, "launch_cwd": lcwd}
        try:
            p = se.plan_launch(cfg)
            out = {"cmd": p.cmd, "cwd": p.cwd, "env": p.env}
        except base.LaunchError as e:
            out = {"error": str(e)}
        plan_rows.append({"cfg": cfg, "out": out, "configured": se.is_configured(cfg)})

    # llama.cpp's plan_launch (engines/llama_cpp.py): the command as typed, or the message that says what to fix
    L = r"C:\llama\llama-server.exe"
    A = r"C:\llama\a.gguf"
    largs = [
        ["-m", A, "--port", "9931"], ["-m", "a.gguf", "--port", "9931"], ["-m", r"models\rel.gguf", "--port", "9931"],
        ["-m", '"' + A + '"', "--port", "9931"], ["--model", r"C:\m\x.gguf", "--port", "9931", "-c", "8192"],
        ["-hf", "org/x", "--port", "9931"], ["--hf_repo", "org/x", "--port", "9931"], ["-dr", "x", "--port", "9931"],
        ["-m", A], ["-m", A, "--port=9931"], ["-m", A, "--port", "9931", "--port", "9932"], ["-m", A, "--port"],
        ["-m", A, "--port", "abc"], ["-m", A, "--port", "0"], ["-m", A, "--port", "65536"],
        ["-m", A, "--port", " 9931 "], ["-m", A, "--port", "09931"], ["-m", A, "--port", "8080"],
        ["--port", "9931"], ["--port", "9931", "--models-dir", r"C:\m"], ["--port", "9931", "-m"],
        ["--port", "9931", "-m", " "], ["-m", r"C:\llama\missing.gguf", "--port", "9931"],
        ["-m", A, "--port", "9931", "-m", r"C:\m\x.gguf"], ["-m", A, "--port", "9931", "--model"],
        ["-m", A, "--port", "9931", "--host", "192.168.1.5"], ["-m", A, "--port", "9931", "--host", "0.0.0.0"],
        ["-m", A, "--port", "9931", "--host", "127.0.0.1,192.168.1.5"],
        ["-m", A, "--port", "9931", "--host", "LOCALHOST"],
        ["-m", A, "--port", "9931", "--host", " , "], ["-m", A, "--port", "9931", "--host"],
        ["-m", A, "--port", "9931", "--host", "/tmp/llama.sock"], ["-m", A, "--port", "9931", "--api-prefix", "/v2"],
        ["-m", A, "--port", "9931", "--api_prefix", "/v2"], ["-m", A, "--Port", "9931"], ["-m", A, "--port", 9931],
        ["-hf", "org/x", "-m", r"C:\llama\missing.gguf", "--port", "9931"], [],
    ]
    lports = [None, 9931, 8080, "9931", 9931.7, True, 0, "x"]
    lcwds = [None, r"C:\llama\models", r"C:\gone", r"C:\m", ""]
    good = [L, '"' + L + '"', " " + L + " "]
    bad = ["", " ", "llama-server.exe", r"C:\gone\llama-server.exe", PY, r"C:\llama\start.bat",
           r"C:\llama\llama-server.exe.bak", r"C:\llama\LLAMA-SERVER.EXE",
           "C:llama-server.exe", r"\llama\llama-server.exe"]
    llama_plan = []

    def lplan(cfg):
        try:
            pl = le.plan_launch(cfg)
            out = {"cmd": pl.cmd, "cwd": pl.cwd, "env": pl.env}
        except base.LaunchError as exc:
            out = {"error": str(exc)}
        llama_plan.append({"cfg": cfg, "out": out})
    for prog, args, port, lcwd in itertools.product(good, largs, lports, lcwds):
        cfg = {"launch_cmd": [prog, *args]}
        if port is not None:
            cfg["port"] = port
        if lcwd is not None:
            cfg["launch_cwd"] = lcwd
        lplan(cfg)
    for prog, args, port in itertools.product(bad, largs[:2], (None, 9931)):
        cfg = {"launch_cmd": [prog, *args]}
        if port is not None:
            cfg["port"] = port
        lplan(cfg)
    for cfg in ({}, {"launch_cmd": []}, {"launch_cmd": L}, {"launch_cmd": None}, {"launch_cmd": [None, "-m", A]},
                {"launch_cmd": [5]}):
        lplan(cfg)

    labels = [{"id": m, "label": lc.model_label(m)} for m in
              ("", "x", r"C:\m\Qwen.gguf", "C:/m/Q.GGUF", "org/model", ".gguf", "  a.gguf ", "m.gguf.bak")]
    headers = [{"cfg": i, "h": le.request_headers(c)} for i, c in enumerate(LLAMA_CFGS)]

    # build_apps with the engine's own sweep rule, on the detector's graphs (ProcessDetector._engine_protects)
    gd = _load_detector_cases()
    import detector as det
    graphs = []
    rnd = random.Random(7)
    lcfg = {"launch_cmd": [r"C:\Tools\llama-server.exe", "-m", "x.gguf"], "port": 9931}
    for i, (procs, c) in enumerate(gd._hand_cases() + gd._random_cases(120, 20261216)):
        infos = {p["pid"]: det.ProcInfo(pid=p["pid"], name=p["name"], exe=p["exe"], ppid=p["ppid"], create_time=p["ct"],
                                        rss=p["rss"], cmdline=p["cmd"]) for p in procs}
        foreign = set(c["foreign"])
        eng_name = ("strata", "llama_cpp")[rnd.randrange(2)]
        eng = se if eng_name == "strata" else le
        cfg = {"strata_dir": c["strata_dir"]} if eng_name == "strata" else lcfg
        ctx = det.GraphContext(
            self_pid=c["self"], extra_hard_pids=set(c["extra"]), released={(a, b) for a, b in c["released"]},
            tree_protected=det.TREE_PROTECTED | {det.norm(n) for n in c["whitelist"]},
            strata_dir=c["strata_dir"], system_root=c["system_root"], game_dirs=list(c["game_dirs"]),
            game_exclude=frozenset(det.norm(n) for n in c["game_exclude"]),
            windows={int(k): v for k, v in c["windows"].items()},
            vram_mb=None if c["vram"] is None else {int(k): v for k, v in c["vram"].items()},
            vram_cap_mb=c["cap"], session_ok=lambda pid, f=foreign: pid not in f,
            engine_protects=lambda info, e=eng, g=cfg: bool(e.protects_process(info.cmdline, info.exe, g)))
        apps = det.build_apps(infos, ctx)
        graphs.append({"id": i, "engine": eng_name, "cfg": cfg, "procs": procs, "ctx": c,
                       "apps": [{"pid": a.pid, "member_pids": a.member_pids, "reason": a.reason} for a in apps]})

    return {"CMDS": CMDS, "EXES": EXES, "SDIRS": STRATA_DIRS, "cwd": cwd, "env": ENV, "files": sorted(FILES),
            "dirs": sorted(DIRS), "wide": wide, "cmds": cmd_rows,
            "procs": proc_rows, "claims": claim_rows, "verify": verify_rows, "llama_cfgs": LLAMA_CFGS,
            "llama": llama_rows, "launcher": launcher_rows, "probe": probe_rows, "plan": plan_rows,
            "labels": labels, "headers": headers, "graphs": graphs, "llama_plan": llama_plan}
