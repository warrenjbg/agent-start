"""Golden data for the Settings arguments box and port: engines.base.split_args / join_args, llama_finder.port_of /
with_port (crates/core/src/llama_models.rs) and engine_profiles.port_choices (crates/core/src/engine_profiles.rs)."""
from __future__ import annotations

NAME = "settings_args"


def generate():
    import engine_profiles
    import llama_finder
    from engines.base import join_args, split_args

    texts = ["", "   ", "-m a.gguf --port 9931", '-m "C:\\My Models\\a.gguf" -c 8192', '""', 'a "" b', '"a b"c d',
             'x"y z"w', '"unclosed arg', "tab\there\nnew", "  lead trail  ", '"a" "b"', "\u00a0nbsp\u3000ideo"]
    argsets = [[], ["-m", "a.gguf"], ["-m", "a b.gguf", ""], ["--port", "8080"], ["--port=8080"], ["--port", "x"],
               ["--port"], ["-c", "4096", "--port", "1", "--port", "65535"], ["--port", "080"], ["--port", ""]]
    cfgs = [
        {},
        {"engine_profiles": {"strata": {"port": 8085}}},
        {"engine_profiles": {"strata": {"port": True}}},
        {"engine_profiles": {"strata": {"port": 70000}}},
        {"engine_profiles": {"strata": {"port": 9931}}},
        {"engine_profiles": {"strata": "junk"}},
        {"engine_profiles": "junk"},
    ]
    installed = [("strata", "Strata", 8080), ("llama_cpp", "llama.cpp", 9931)]
    return {
        "split": [[t, split_args(t)] for t in texts],
        "join": [[a, join_args(a)] for a in argsets],
        "port_of": [[a, llama_finder.port_of(a)] for a in argsets],
        "with_port": [[a, p, list(llama_finder.with_port(a, p))] for a in argsets for p in (1, 9931)],
        "port_choices": [[c, engine_profiles.port_choices(c, "llama_cpp", 9931, installed)] for c in cfgs],
    }
