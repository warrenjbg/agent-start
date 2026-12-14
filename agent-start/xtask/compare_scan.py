"""Read-only parity check of the Rust detector scan against the Python one on this PC (rust-port-plan Phase 2 gate).

Run from the repository root with the project's interpreter, the engine OFF:
    cargo build --offline --manifest-path agent-start\\Cargo.toml -p agent-start-system --example scan_apps
    .venv\\Scripts\\python.exe agent-start\\xtask\\compare_scan.py [--no-whitelist]

--no-whitelist empties user_whitelist (a copy of the config under agent-start\\target), so more apps are compared.

Both sides use config.default.json (never the user's config), scan the process table once and print what they would
offer; nothing is closed, started or contacted. Refuses to run while strata.exe or llama-server.exe runs
(AGENTS.md rule 2). Exit 0 when both lists name the same apps with the same category and members.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
EXE = ROOT / "agent-start" / "target" / "debug" / "examples" / "scan_apps.exe"
CONFIG = ROOT / "config.default.json"
os.environ["AGENT_START_HOME"] = tempfile.mkdtemp(prefix="agentstart-compare-")
sys.path.insert(0, str(ROOT))


def engine_running() -> list[str]:
    found = []
    for image in ("strata.exe", "llama-server.exe"):
        r = subprocess.run(["tasklist", "/FI", f"IMAGENAME eq {image}", "/NH"], capture_output=True, text=True,
                           check=False)
        out = r.stdout or ""
        if r.returncode != 0 or not out.strip():
            # fail closed: if the process list cannot be read, act as if the engine runs (the scan is refused)
            found.append(f"{image} (process list unreadable)")
        elif image.lower() in out.lower():
            found.append(image)
    return found


def rust_scan() -> dict:
    out = subprocess.run([str(EXE), str(CONFIG)], capture_output=True, text=True, check=True, encoding="utf-8")
    return json.loads(out.stdout)


def python_scan() -> list[dict]:
    import detector

    cfg = json.loads(CONFIG.read_text(encoding="utf-8"))
    from engines import get_engine
    det = detector.ProcessDetector(config=cfg, engine=get_engine(cfg))   # the engine's own sweep rule, as the app
    try:
        apps, _procs = det._build(ignore_user_whitelist=False)
    finally:
        det.close()
    return [{"pid": a.pid, "name": a.name, "category": a.category, "reason": a.reason, "ram_mb": a.ram_mb,
             "vram_mb": a.vram_mb, "member_count": a.member_count, "member_pids": a.member_pids} for a in apps]


def main() -> int:
    global CONFIG
    if "--no-whitelist" in sys.argv[1:]:
        cfg = json.loads(CONFIG.read_text(encoding="utf-8"))
        cfg["user_whitelist"] = []
        cfg.pop("api_key", None)                     # the copy is written to disk: no secret goes with it
        CONFIG = ROOT / "agent-start" / "target" / "compare_scan_config.json"
        CONFIG.write_text(json.dumps(cfg), encoding="utf-8")
    running = engine_running()
    if running:
        print(f"refused: {', '.join(running)} is running (turn the engine off first)")
        return 2
    if not EXE.is_file():
        print(f"build the Rust side first: {EXE} is missing")
        return 2
    rust = rust_scan()
    py = python_scan()
    r = {a["pid"]: a for a in rust["apps"]}
    p = {a["pid"]: a for a in py}
    print(f"Rust: {len(r)} apps from {rust['processes']} processes;  Python: {len(p)} apps")
    print(f"{'app':28} {'pid':>7}  {'Rust':24} {'Python':24} note")
    bad = 0
    for pid in sorted(set(r) | set(p), key=lambda x: -(r.get(x) or p.get(x))["ram_mb"]):
        a, b = r.get(pid), p.get(pid)
        name = (a or b)["name"][:28]
        col = lambda x: f"{x['category']:10} {x['ram_mb']:8.1f} MB x{x['member_count']}" if x else "-"  # noqa: E731
        note = ""
        if a is None or b is None:
            note, bad = "ONLY " + ("Python" if a is None else "Rust"), bad + 1
        elif a["category"] != b["category"] or a["member_pids"] != b["member_pids"]:
            note, bad = "MISMATCH", bad + 1
        elif abs(a["ram_mb"] - b["ram_mb"]) > max(50.0, 0.1 * b["ram_mb"]):
            note = "ram moved between the two scans"
        print(f"{name:28} {pid:>7}  {col(a):24} {col(b):24} {note}")
    print("parity: MATCH" if bad == 0 else f"parity: {bad} difference(s)")
    return 0 if bad == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
