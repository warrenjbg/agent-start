"""Golden data for crates/core/src/strata_tuning.rs: the tuned copy strata_tuning.write_copy writes (its exact text),
tuning_of, stored, context_label and copy_path. Files only in a temporary folder; nothing is started."""
from __future__ import annotations

import itertools
import json
import os
import tempfile

NAME = "strata_tuning"
ARGS = ["--pack", "C:\\packs\\m", "--max-context", "262144", "--kv", "int8", "--vision", "--vram-reserve-mib", "700"]
RAWS = [
    json.dumps({"exe": "x", "args": ARGS, "model_name": "model-a", "port": 8080, "log": "C:\\logs\\engine.log",
                "args_written": ARGS, "vision": {"exe": "v.exe", "mmproj": "p.gguf"}}),
    json.dumps({"args": ARGS, "vision": {"a": 1}}, indent=4),
    json.dumps({"args": ["--pack", "p"]}),
    json.dumps({"args": ["--max-context", "1", "-x", "--max-context", "2", "--vision"], "vision": {}}),
    json.dumps({"z": 1, "args": ["--max-context", "x", 5, 1.5, True, None], "a": [1, 2.0, -0.0, 1e300]}),
    json.dumps({"args": ["--vision"], "vision": "no", "name": "Qwen 日本 ünï ™ \u007f\U0001F600",
                "n": 12345678901234567890}),
    "\ufeff" + json.dumps({"args": ["--max-context", "4096"], "bom": True}),
    json.dumps({"args": ["--max-context"]}),
    json.dumps({"args": ["--max-context", "0", "--max-context", "08192"]}),
    # not here: a context in non-ASCII digits ("\u0663"), read by Python, not by Rust (Strata writes ASCII)
    json.dumps({"args": "x"}), json.dumps([1, 2]), "not json", "", json.dumps({"vision": {}}),
    '{"args": ["a"], "args": ["b", "--vision"], "vision": {"k": NaN, "i": Infinity}}',
    json.dumps({"args": [], "esc": "tab\t nl\n quote\" back\\ ctl\u0001"}),
]
CHOICES = [(None, None), (131072, None), (None, False), (65536, False), (32768, True), (None, True)]


def generate():
    import strata_tuning as st
    tmp = tempfile.mkdtemp(prefix="agentstart-golden-tuning-")
    out_dir = os.path.join(tmp, "out")
    copies = []
    for i, (raw, (ctx, vis)) in enumerate(itertools.product(RAWS, CHOICES)):
        src = os.path.join(tmp, f"strata-{i}.json")
        with open(src, "w", encoding="utf-8", newline="") as fh:
            fh.write(raw)
        choice = {k: v for k, v in (("context", ctx), ("vision", vis)) if v is not None}
        try:
            path = st.write_copy(src, out_dir, choice)
            with open(path, encoding="utf-8", newline="") as fh:
                text = fh.read()
        except (OSError, ValueError):
            text = None
        t = st.tuning_of(st.read_json(src))
        copies.append({"raw": raw, "context": ctx, "vision": vis, "text": text,
                       "tuning": None if t is None else [t.context, t.vision, t.vision_possible]})
    p = "C:\\S\\strata-a.json"
    entries = [{"context": 131072}, {"context": 1023}, {"context": 4194304}, {"context": 4194305}, {"context": True},
               {"context": 8192.0}, {"context": "8192"}, {"vision": False}, {"vision": 0},
               {"context": 2048, "vision": True},
               {}, "x", None]
    stored = []
    paths = [p, "c:/s/strata-a.json", "C:\\S\\.\\strata-a.json", "C:\\S\\b.json", None, ""]
    for e, path in itertools.product(entries, paths):
        cfg = {st.TUNING_KEY: {st._key(p): e}}
        s = st.stored(cfg, path)
        stored.append({"cfg": cfg, "path": path, "stored": [s.get("context"), s.get("vision")]})
    for cfg in ({st.TUNING_KEY: "x"}, {st.TUNING_KEY: [1]}, {}):
        stored.append({"cfg": cfg, "path": p, "stored": [None, None]})
    labels = [[n, st.context_label(n)] for n in (None, 0, 32768, 65536, 131072, 262144, 48000, 1024, 1234567, 999)]
    copy_paths = [[a, b, st.copy_path(a, b)] for a, b in itertools.product(
        ["C:\\S\\strata-a.json", "C:\\S\\x.y.json", "C:\\S\\noext", "rel\\m.json"], ["C:\\Data\\strata", "D:\\d\\"])]
    return {"copies": copies, "stored": stored, "labels": labels, "copy_paths": copy_paths}
