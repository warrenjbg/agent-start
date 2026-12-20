"""Records what Strata's own planning rules answer, for the Rust port of them (crates/core/src/strata_est).

Run by hand after a Strata update, never by a test:

    .venv\\Scripts\\python.exe agent-start\\xtask\\strata_rules.py
    .venv\\Scripts\\python.exe agent-start\\xtask\\strata_rules.py --control <folder of one Strata Control version>

It imports the rule modules of the installed Strata Control by path and calls their functions with fixed sizes. It
starts no program, reads no model and writes nothing into Strata's folder (no .pyc either). The answers go to
tests/fixtures/fit/strata_rules.json with the version they came from; when they change, change the Rust port and
RULES_VERSION with them.
"""

import argparse
import ast
import json
import os
import sys
from pathlib import Path

sys.dont_write_bytecode = True
ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "tests" / "fixtures" / "fit" / "strata_rules.json"


def active_control() -> Path:
    base = Path(os.environ["LOCALAPPDATA"]) / "Strata" / "components" / "control"
    return base / json.loads((base / "active.json").read_text(encoding="utf-8"))["folder"]


def nemochonk() -> list:
    from strata_control import nemochonk_family as family
    from strata_control import nemochonk_fit as fit
    out = []
    for build in ("Ultra", "Compact"):
        size = family.FILES[family.MODEL_FILES[build]][0]
        for vram in (5.0, 8.0, 15.89, 24.0, 80.0):
            for free, keep in ((20.0, 2.0), (49.1, 10.0), (90.0, 2.0)):
                for ctx in (4096, 131072, 262144, 1048576):
                    for dmtp5, vision in (("off", False), ("on", False), ("off", True)):
                        p = fit.plan(build, [vram], 64.0, ctx=ctx, vision=vision, dmtp5=dmtp5, ram_reserve_gib=keep,
                                     ram_available_gib=free)
                        out.append({"bytes": size, "vram": vram, "free": free, "keep": keep, "ctx": ctx,
                                    "dmtp5": dmtp5 == "on", "vision": p["vision_device"] or "",
                                    "experts_vram": p["experts_vram_gib"], "vram_use": p["vram_use_gib"],
                                    "ram_use": p["ram_use_gib"], "ssd": p["ssd_gib"], "fits": p["fits"],
                                    "need_more": p["need_more_gib"]})
    return out


def qwen4() -> list:
    from strata_control import qwen4_fit as fit
    out = []
    for build in ("UD-Q4_K_XL", "UD-Q6_K_XL", "UD-Q8_K_XL"):
        for vram in (8.0, 15.0, 24.0, 96.0):
            for ctx in (32768, 131072, 1048576):
                for kv in ("fp16", "int8", "k8v4", "q4_0"):
                    for mtp in (True, False):
                        need, ram, _mode = fit.gguf_plan(vram, 64.0, ctx=ctx, mtp=mtp, kv=kv, build=build)
                        out.append({"build": build, "vram": vram, "ctx": ctx, "kv": kv, "mtp": mtp, "need": need,
                                    "ram": ram})
    return out


def arena_gb(folder: Path, size: str) -> float:
    """MODELS[size]["arena_gb"] of Strata's setup.py, read from its text: that file is the installer, so it is never
    imported."""
    for node in ast.parse((folder / "setup.py").read_text(encoding="utf-8")).body:
        if isinstance(node, ast.Assign) and any(getattr(t, "id", "") == "MODELS" for t in node.targets):
            row = next(v for k, v in zip(node.value.keys, node.value.values) if ast.literal_eval(k) == size)
            return next(ast.literal_eval(v) for k, v in zip(row.keys, row.values) if ast.literal_eval(k) == "arena_gb")
    raise SystemExit("setup.py has no MODELS table")


def flash_next(folder: Path) -> dict:
    from strata_control import vram_fit as fit
    starts = []
    for vram in (6.0, 8.0, 15.0, 24.0):
        for ctx, window in ((131072, 0), (262144, 0), (262144, 20480), (131072, 4096), (4096, 8192)):
            for kv in ("fp16", "int8", "q4_0", "k8v4"):
                for reserve, prefill in ((700, "auto"), (300, "1024")):
                    for drafter in ("mtp", "none"):
                        slack = fit.slack_mib("qwen3.8-flash-next-iq3_s", vram, ctx, kv, reserve, prefill, "cuda", 0,
                                              window, drafter)
                        starts.append({"vram": vram, "ctx": ctx, "kv_resident": window, "kv": kv, "reserve": reserve,
                                       "prefill": prefill, "mtp": drafter == "mtp", "slack": slack})
    return {"needed": fit.needed_mib("qwen3.8-flash-next-iq3_s", 0, "cuda", "mtp"),
            "arena_gb": {k: arena_gb(folder, k) for k in ("IQ3_XXS", "IQ3_S")}, "starts": starts}


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--control", type=Path, help="a Strata Control version's folder (default: the active one)")
    folder = ap.parse_args().control or active_control()
    sys.path.insert(0, str(folder))
    version = (folder / "VERSION").read_text(encoding="utf-8").strip()
    data = {"control": version, "nemochonk": nemochonk(), "qwen4": qwen4(), "flash_next": flash_next(folder)}
    # one case a line: a change reads as the cases that changed
    text = json.dumps(data).replace("}, {", "},\n{").replace("[{", "[\n{")
    OUT.write_text(text + "\n", encoding="utf-8", newline="\n")
    print(f"Strata Control {version}: {OUT}")


if __name__ == "__main__":
    main()
