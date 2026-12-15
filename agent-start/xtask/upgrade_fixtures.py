r"""Upgrade fixtures for crates/system/tests/upgrade_from_python.rs: the data files the last Python version
(1.13.x) leaves in %APPDATA%\AgentStart - config.json, state.json, usage.json - written by the Python app's own
writers (config_store.save_config / save_state, usage_history.UsageHistory.flush), never copied from a real PC.
Each also gets an ".after" twin: what the Python app writes after one ordinary change, so the Rust test can make the
same change and compare bytes.

    .venv\Scripts\python.exe agent-start\xtask\upgrade_fixtures.py          (re)write the fixtures
    .venv\Scripts\python.exe agent-start\xtask\upgrade_fixtures.py --check  exit 1 if a fixture is stale

AGENT_START_HOME points at a temporary folder before any app module is imported (AGENTS.md rule 3). The values are
made up to look like a real llama.cpp setup (paths with spaces, a non-ASCII model name, floats, nested lists and
objects, keys the Rust app does not know); api_key is empty.
"""
from __future__ import annotations

import json
import os
import shutil
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "agent-start" / "crates" / "system" / "tests" / "upgrade_from_python"

HOME = tempfile.mkdtemp(prefix="as-upgrade-fixtures-")
os.environ["AGENT_START_HOME"] = HOME
sys.path.insert(0, str(ROOT))

import config_store  # noqa: E402
import usage_history as uh  # noqa: E402
from engines.base import MetricsSample, RequestSample  # noqa: E402

# 2026-12-10 12:00 UTC: the "now" of the recorded usage; the local day of every time used is exported with it
T0 = 1765368000.0 + 365 * 86400.0

MODEL = "Qwen3-30B-A3B-Instruct-2507-Q4_K_M"
MODEL2 = "mistral-small-3.2-24b-instruct-ünïcode-Q5_K_M"
LLAMA_DIR = r"C:\Users\Some User\AI\llama.cpp b6200"
MODELS = r"D:\Models (GGUF)"


def config() -> dict:
    cfg = config_store.load_config(ROOT / "config.default.json")
    cfg.update({
        "backend": "llama",
        "model_name": MODEL,
        "strata_dir": r"C:\Users\Some User\AI\Strata",
        "launcher_bat": r"C:\Users\Some User\AI\llama.cpp b6200\run-qwen3 (fast).bat",
        "launch_cmd": [LLAMA_DIR + r"\llama-server.exe", "-m", MODELS + "\\" + MODEL + ".gguf", "--port", "8080",
                       "-ngl", "99", "-c", "32768", "--flash-attn", "on", "--jinja", "--alias", MODEL],
        "launch_cwd": LLAMA_DIR,
        "api_key": "",
        "fit_watch_vram_pct": 92.5,
        "resume_expire_s": 21600,
        "user_whitelist": cfg["user_whitelist"] + ["LM Studio.exe", "Spotify.exe"],
        "game_exclude": ["wallpaper32.exe", "wallpaper64.exe", "Überlay.exe"],
        "vision": {"mmproj": MODELS + r"\mmproj-F16.gguf", "enabled": False},
    })
    return cfg


def state() -> list[dict]:
    """The state.json updates of a few days of use, in the order the app makes them (each merged)."""
    return [
        {"tray_hint_shown": True},
        {"last_cold_load_s": 23.4},
        {"stats_expanded": True, "detail_open": False, "ram_list_open": True},
        {"pinned": ["speed", "ram"]},
        {"update_check": True, "update_checked_at": T0 - 3600.5},
        {"game_action": "off", "memory_action": "ask", "resume_action": "on"},
        {"idle_off_min": 30, "hermes_alias": True, "tray_enabled": True},
        {"reopen_after": "ask"},
        {"reopen": {"saved_at": T0 - 120.25, "records": [
            {"exe": r"C:\Program Files\Mozilla Firefox\firefox.exe", "args": ["-new-window"],
             "cwd": r"C:\Program Files\Mozilla Firefox", "title": "Firefox — Mozilla"}]}},
    ]


def usage(path: Path) -> list[str]:
    """Write usage.json the way the app does over three days; returns the local days used."""
    now = [T0 - 2 * 86400.0]
    h = uh.UsageHistory(path, clock=lambda: now[0])
    days = []
    for d in range(3):
        now[0] = T0 - (2 - d) * 86400.0
        days.append(uh.day_key(now[0]))
        h.begin_session(MODEL)
        reqs = tuple(RequestSample(key=f"{d}-{i}", time=now[0] + i * 7.5, decode_tps=41.25 + i,
                                   prompt_tokens=1200 + 37 * i, generated_tokens=350 + 11 * i) for i in range(4))
        h.record(MetricsSample(model=MODEL, requests=reqs), now=now[0] + 40, metered=d > 0)
        # a request without sizes, and one of the second model
        h.record(MetricsSample(model=MODEL, requests=reqs + (RequestSample(key=f"{d}-x", time=now[0] + 50),)),
                 now=now[0] + 60)
        h.add_served(MODEL, 612.75, now=now[0] + 61)
        if d > 0:
            h.add_energy(MODEL, 4.125, 3.0625, now=now[0] + 61)
        h.begin_session(MODEL2)
        h.record(MetricsSample(model=MODEL2, requests=(RequestSample(key=f"{d}-m2", time=now[0] + 90,
                                                                     decode_tps=18.5, prompt_tokens=96,
                                                                     generated_tokens=40),)), now=now[0] + 95)
        h.add_served(MODEL2, 30.0, now=now[0] + 96)
        h.flush()
    return days


def generate() -> dict[str, bytes]:
    home = Path(HOME)
    files: dict[str, bytes] = {}
    # config.json: the user's settings, then one change through config_store.update (what Settings does)
    cfg_path = home / "config.json"
    config_store.save_config(config(), cfg_path)
    files["config.json"] = cfg_path.read_bytes()
    config_store.update(lambda c: c.update({"model_name": MODEL2, "port": 8081}), path=cfg_path)
    files["config.after.json"] = cfg_path.read_bytes()
    # state.json: merged saves, then one more (a Settings choice)
    for upd in state():
        config_store.save_state(upd)
    files["state.json"] = config_store.STATE_PATH.read_bytes()
    config_store.save_state({"idle_off_min": 0, "models_dir": MODELS})
    files["state.after.json"] = config_store.STATE_PATH.read_bytes()
    # usage.json: three days of use, then one more minute served on the last day
    u_path = home / "usage.json"
    days = usage(u_path)
    files["usage.json"] = u_path.read_bytes()
    now = T0 + 3600.0
    h = uh.UsageHistory(u_path, clock=lambda: now)
    h.add_served(MODEL, 60.0, now=now)
    h.flush()
    files["usage.after.json"] = u_path.read_bytes()
    meta = {"today": uh.day_key(now), "after_day": uh.day_key(now), "after_model": MODEL, "after_served_s": 60.0,
            "days": days, "config_after": {"model_name": MODEL2, "port": 8081},
            "state_after": {"idle_off_min": 0, "models_dir": MODELS}}
    files["fixture.json"] = (json.dumps(meta, indent=2, ensure_ascii=False) + "\n").replace("\n", "\r\n").encode()
    return files


def main(argv: list[str]) -> int:
    try:
        files = generate()
    finally:
        shutil.rmtree(HOME, ignore_errors=True)
    if "--check" in argv:
        stale = [n for n, b in files.items() if not (OUT / n).is_file() or (OUT / n).read_bytes() != b]
        if stale:
            print("stale: " + ", ".join(stale), file=sys.stderr)
            return 1
        print("upgrade fixtures up to date")
        return 0
    OUT.mkdir(parents=True, exist_ok=True)
    for name, data in files.items():
        (OUT / name).write_bytes(data)
    print(f"wrote {len(files)} files to {OUT}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
