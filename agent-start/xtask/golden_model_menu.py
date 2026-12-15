"""Golden data for the model menu: engine_profiles.switch, llama_models (with llama_finder's argument helpers),
LlamaCppEngine.switch_choices / apply_launcher / same_launch over fixed model lists, strata_tuning.store and the
label rules of app_workers._launcher_list. Pure: no file is read (the paths do not exist), nothing is run."""
from __future__ import annotations

import json
import random

NAME = "model_menu"

CFGS = [
    {}, {"backend": "strata"}, {"backend": "strata", "launch_cmd": [r"C:\S\.venv\Scripts\python.exe", "server.py"],
                                "port": 8080, "launcher_bat": r"C:\S\run-a.bat", "strata_dir": r"C:\S",
                                "model_name": "a", "endpoint_url": "http://127.0.0.1:8080/v1", "x": 1},
    {"launch_cmd": [r"C:\L\llama-server.exe", "-m", r"C:\M\a.gguf", "--port", "9931"], "port": 9931,
     "engine_profiles": {"strata": {"launch_cmd": ["py.exe"], "port": 8080}, "junk": 5}},
    {"engine_profiles": {"llama_cpp": {}}, "launch_cwd": "x", "api_key": "k"},
    {"engine_profiles": [], "port": "8080", "backend": "llama_cpp"},
    {"engine_profiles": {"llama_cpp": {"launch_cmd": ["a"], "other": 1, "port": 1}}, "launch_cmd": ["b"]},
]
DEFAULTS = {"backend": "strata", "model_name": "swift", "strata_dir": "", "launcher_bat": "", "launch_cmd": [],
            "launch_cwd": "", "endpoint_url": "http://127.0.0.1:8080/v1", "port": 8080, "x": 2}

ARGS = [
    [], ["-m", r"C:\M\a.gguf"], ["--model", "a.gguf", "--port", "9931", "-c", "8192"],
    ["--model=x.gguf", "-hf", "org/repo", "--port=8080", "--host", "127.0.0.1", "-ngl", "99"],
    ["-m", r'"C:\M\b c.gguf"', "--mmproj", r"C:\M\mmproj-b.gguf", "--alias", "b", "-c", "4096", "--jinja"],
    ["-hf", "org/r", "--hf_file", "f.gguf", "--ctx_size", "100", "--api-key", "k1,k2", "--api_key=k3"],
    ["-m"], ["--port"], ["-c", "x", "-c", "16384", "--ctx-size=32768"], ["--no-mmproj", "-mm", "p.gguf", "-mmu", "u"],
    ["-a", "alias", "--alias=z", "-m", "a.gguf", "-m", "b.gguf"], ["--mmproj=v.gguf", "--mmproj-url=u", "-m=x"],
    ["--api-key", "", "--port", "70000"], ["--port", "9931", "--port", "9932"], ["-m", "", "--temp", "0.7"],
]
MODELS = [r"C:\M\a.gguf", "a.gguf", r'"C:\M\b c.gguf"', r"C:\Other\a.gguf", r"C:\M\Qwen-00001-of-00003.gguf",
          r"C:\M\-bad.gguf", r"C:\M\x,y.gguf", "", "  ", r"C:/M/fwd.GGUF", r"C:\M\noext", r"\\nas\m\n.gguf"]


def _jd(v):
    return json.dumps(v, indent=2, ensure_ascii=False)


def generate():
    import engine_profiles as ep
    import llama_finder as lf
    import llama_models as lm
    import strata_tuning as st
    from engines.llama_cpp import FoundLlama, LlamaCppEngine, LlamaLaunch
    from llama_finder import Model

    rnd = random.Random(20261215)
    data: dict = {}
    prof = []
    for cfg in CFGS:
        for old, new in [("strata", "llama_cpp"), ("llama_cpp", "strata"), ("strata", "strata"), ("x", "llama_cpp")]:
            for d in (None, DEFAULTS):
                prof.append([_jd(cfg), old, new, None if d is None else _jd(d), _jd(ep.switch(cfg, old, new, d))])
    data["profiles"] = prof

    toks = sorted({t for a in ARGS for t in a}) + ["--alias", "-c", "--mmproj", "-m", "--port", "--api-key"]
    rand_args = [[rnd.choice(toks) for _ in range(rnd.randrange(0, 9))] for _ in range(400)]
    all_args = ARGS + rand_args
    flags_sets = [["-c", "--ctx-size"], ["--alias", "-a"], ["--port"], ["--mmproj", "-mm"]]
    data["args"] = [{
        "args": a,
        "split": list(map(lambda p: p if not isinstance(p, tuple) else list(p), lm.split(a).__dict__.values())),
        "with_model": list(lf.with_model(a, r"C:\N\n.gguf")),
        "option_value": [lf.option_value(a, f) for f in flags_sets],
        "with_option": [list(lf.with_option(a, f, v)) for f in flags_sets for v in (None, "V")],
        "context_of": lf.context_of(a), "with_context": [list(lf.with_context(a, t)) for t in (None, 0, 65536)],
        "vision_of": lf.vision_of(a), "with_vision": [list(lf.with_vision(a, p)) for p in (None, r"C:\M\mm.gguf")],
        "first_visit": list(lm.first_visit(a)),
        "with_short_name": list(lm.with_short_name(a, r"C:\M\Short-00002-of-00002.gguf")),
    } for a in all_args]
    data["names"] = [{"m": m, "key": lm.model_key(m, r"C:\L"), "key0": lm.model_key(m, ""), "short": lm.short_name(m),
                      "model_name": list(lf._model_name(m.split("\\")[-1]))} for m in MODELS]

    tables = [None, {}, {r"c:\m\a.gguf": {"args": ["-c", "4096", "--alias", "a"], "alias": True,
                                          "fit_context": 4096}},
              {r"c:\m\b c.gguf": {"args": ["--mmproj", r"C:\gone\mm.gguf", "-c", "1"], "fit_context": 2},
               r"c:\other\a.gguf": {"args": [1]}, "": {"args": []}, r"c:\l\a.gguf": {"args": ["-ngl", "9"]}},
              "junk"]
    sw = []
    for t in tables:
        cfg = {} if t is None else {"llama_models": t}
        for a in all_args[:25]:
            for m in MODELS[:6]:
                args, snap = lm.switch_args(cfg, a, m, r"C:\L")
                snap_d = [[k, json.loads(v)] for k, v in snap]
                new_cfg = json.loads(json.dumps(cfg))
                lm.apply(new_cfg, a, args, snap, r"C:\L")
                sw.append([_jd(cfg), a, m, list(args), snap_d, _jd(new_cfg)])
    data["switch"] = sw
    fs = []
    for t in tables[:3]:
        cfg = {} if t is None else {"llama_models": t}
        for m in MODELS[:5]:
            args, snap = lm.Session(cfg, r"C:\L").first_setup(m, 9931), None
            s = lm.Session(cfg, r"C:\L")
            args = s.first_setup(m, 9931)
            fs.append([_jd(cfg), m, list(args), [[k, json.loads(v)] for k, v in s.touched()]])
    data["first_setup"] = fs

    models = [Model(r"C:\M\a.gguf", "a", 5 * 1024 ** 3, r"C:\M"), Model(r"C:\N\a.gguf", "a", 5 * 1024 ** 3, r"C:\N"),
              Model(r"C:\M\b c.gguf", "b c", 300 * 1024 ** 2, r"C:\M"),
              Model(r"D:\x\M\a.gguf", "a", 5 * 1024 ** 3, r"D:\x\M"), Model(r"C:\M\tiny.gguf", "tiny", 1, r"C:\M"),
              Model(r"C:\M\half.gguf", "half", int(2.5 * 1024 ** 2), r"C:\M")]
    data["labels"] = [[[m.__dict__ for m in ms], lf.unique_labels(ms, lf.model_label)]
                      for ms in (models, models[:3], models[2:], models * 2, [])]
    eng = LlamaCppEngine()
    choices = []
    cfgs = [{"launch_cmd": [r"C:\L\llama-server.exe", "-m", r"C:\M\a.gguf", "--port", "9931", "-c", "8192",
                            "--api-key", "s1, s2"], "port": 9931, "endpoint_url": "http://127.0.0.1:9931/v1"},
            {"launch_cmd": [r"C:\L\llama-server.exe", "-m", "a.gguf", "--port=1", "--mmproj", r"C:\M\mm.gguf"],
             "launch_cwd": r"C:\nope", "llama_models": tables[3]},
            {"launch_cmd": [r"C:\S\python.exe", "server.py"]}, {},
            {"launch_cmd": [r"C:\L\LLAMA-SERVER.EXE", "--port", "8080", "--port", "8081"], "port": "8081"}]
    for cfg in cfgs:
        for ms in (models[:3], models):
            found = FoundLlama((), tuple(ms), None)
            out = []
            for label, info, same in eng.switch_choices(found, cfg):
                c2 = json.loads(json.dumps(cfg))
                eng.apply_launcher(c2, info)
                out.append([label, info.program, list(info.args), [[k, json.loads(v)] for k, v in info.models],
                            same, info.model_name, _jd(c2), eng.same_launch(c2, info), eng.same_launch(cfg, info)])
            choices.append([_jd(cfg), [m.__dict__ for m in ms], out])
    data["choices"] = choices
    data["vision_files"] = [[m, lf.vision_files(m, lambda _f: ["mmproj-z.gguf", "a.gguf", "MMPROJ-A.GGUF", "x"])]
                            for m in (r"C:\M\a.gguf", r"C:\M\..\N\a.gguf")]
    data["label_of"] = [[x, __import__("engines.llama_cpp", fromlist=["model_label"]).model_label(x)]
                        for x in [r"C:\M\a.gguf", "org/model", "a.GGUF", ".gguf", "", "  x  ", "C:/m/b.gguf"]]

    # strata_tuning.store
    store = []
    for cfg in ({}, {"strata_tuning": {r"c:\s\cfg.json": {"context": 9}}, "a": 1}, {"strata_tuning": "x"}):
        for ft in (None, st.Tuning(context=32768, vision=True, vision_possible=True),
                   st.Tuning(context=None, vision=False, vision_possible=False)):
            for ctx in (None, 0, 32768, 65536):
                for vis in (None, True, False):
                    c2 = json.loads(json.dumps(cfg))
                    st.store(c2, r"C:\S\Cfg.json", ft, ctx, vis)
                    store.append([_jd(cfg), None if ft is None else [ft.context, ft.vision, ft.vision_possible],
                                  ctx, vis, _jd(c2)])
    data["store"] = store

    # app_workers._launcher_list's labels (Strata: launcher files)
    import app_workers

    class Info:
        def __init__(self, model, file):
            self.model_name, self.file_name = model, file

    class Eng:
        def __init__(self, rows, cur):
            self.rows, self.cur = rows, cur

        def can(self, _cap):
            return True

        def is_configured(self, _cfg):
            return True

        def current_launcher(self, _cfg):
            return self.cur

        def list_launchers(self, _cfg):
            return [p for p, _i in self.rows]

        def read_launcher(self, path):
            info = dict(self.rows)[path]
            if info is None:
                raise ValueError("bad")
            return Info(*info)

    rows_sets = [
        [(r"C:\S\run-a.bat", ("A", "run-a.bat")), (r"C:\S\run-b.bat", ("B", "run-b.bat"))],
        [(r"C:\S\run-a.bat", ("A", "run-a.bat")), (r"C:\T\run-a.bat", ("A", "run-a.bat")),
         (r"C:\S\run-x.bat", None)],
        [(r"C:\run-a.bat", ("A", "run-a.bat")), (r"D:\run-a.bat", ("A", "run-a.bat"))], [],
    ]
    labels = []
    for rows in rows_sets:
        for cur in (None, r"C:\S\run-a.bat", r"c:\s\RUN-B.bat", r"C:\T\..\T\run-a.bat"):
            out, _infos = app_workers._launcher_list(Eng(rows, cur), {}, None)
            labels.append([[[p, None if i is None else list(i)] for p, i in rows], cur, [list(x) for x in out]])
    data["launcher_labels"] = labels
    data["launcher_names"] = [[names, sorted((n for n in names if __import__("fnmatch").fnmatch(n, "run-*.bat")),
                                              key=str.casefold)]
                              for names in (["run-b.bat", "RUN-A.BAT", "run-.bat", "xrun-a.bat", "run-a.bat.txt",
                                             "run-c.BAT", "Run-Z.bat"], [])]
    return data
