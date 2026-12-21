"""Which files of a change need a second, stronger reviewer?

    .venv\\Scripts\\python.exe tools\\protected_changes.py            changes since main (committed or not)
    .venv\\Scripts\\python.exe tools\\protected_changes.py v1.13.0    ... since another branch, tag or commit
    .venv\\Scripts\\python.exe tools\\protected_changes.py --strict   exit 1 when there is any

PROTECTED is the one list (AGENTS.md shows it; tests/test_protected_changes.py keeps the two in step). A file is on
it when a plausible-looking mistake there ends the wrong process, deletes a file the app did not make, runs
something it was only meant to read, or installs something nobody signed. The tool only reads git; it changes
nothing and decides nothing: it tells the person (or model) merging a change what to read line by line.
"""
from __future__ import annotations

import argparse
import fnmatch
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

# (pattern, why). Patterns are fnmatch on the path with forward slashes.
PROTECTED: tuple[tuple[str, str], ...] = (
    ("detector.py", "decides which processes may be closed, and closes them"),
    ("server_manager.py", "starts the engine and decides which process is the engine before stopping it"),
    ("engines/*.py", "each engine's identity check for the stop path, and its launch plan"),
    ("launcher_bat.py", "reads a launcher file the user picked; it must be parsed, never run"),
    ("reopen.py", "starts apps again after a turn off"),
    ("mem_watch.py", "acts by itself when memory runs low"),
    ("game_watch.py", "acts by itself when a game starts or closes"),
    ("idle_watch.py", "turns the engine off by itself"),
    ("watch_controller.py", "carries out what the watchers decide"),
    ("updater.py", "downloads and starts an installer"),
    ("update_sig.py", "decides whether a release is signed by the publisher"),
    ("update_controller.py", "drives the in-app update"),
    ("hf_download.py", "writes, resumes and deletes files in a folder the user also uses"),
    ("model_files.py", "deletes model files the user picked"),
    ("folder_flow.py", "decides which file is handed to model_files.delete, and when"),
    ("hermes_alias.py", "the one place that runs hermes.exe and changes its configuration"),
    ("toasts.py", "passes text to PowerShell"),
    ("tools/sign_release.py", "signs a release"),
    ("tools/check_release_keys.py", "the build's guard against shipping without release keys"),
    ("build.bat", "builds what users install"),
    ("installer/*.iss", "what the installer does on a user's PC"),
    (".github/workflows/*", "what runs on every push"),
    # The Rust app: the same concerns in their Rust homes (a name on the list is protected in every crate).
    ("agent-start/crates/*/detector.rs", "decides which processes may be closed"),
    ("agent-start/crates/system/src/scan.rs",
     "reads the process table, exe paths, command lines, windows and GPU memory for the detector"),
    ("agent-start/crates/*/sweep.rs", "closes apps before a start and starts them again after a turn off"),
    ("agent-start/crates/*/server_manager.rs",
     "starts the engine and decides which process is the engine before stopping it"),
    ("agent-start/crates/core/src/engines/*.rs", "each engine's identity check for the stop path, and its launch plan"),
    ("agent-start/crates/system/src/engine_sys.rs", "starts the engine's processes and ends them"),
    ("agent-start/crates/app/src/engine_ctl.rs", "carries out turn on, turn off, switch, reopen and exit"),
    ("agent-start/crates/app/src/engine_ctl/flow.rs",
     "decides when a stop or switch may go ahead while the engine is busy"),
    ("agent-start/crates/app/src/engine_ctl/crash.rs",
     "decides whether the engine is started again after it stopped by itself"),
    ("agent-start/crates/*/launcher_bat.rs", "reads a launcher file the user picked; it must be parsed, never run"),
    ("agent-start/crates/*/mem_watch.rs", "acts by itself when memory runs low"),
    ("agent-start/crates/*/game_watch.rs", "acts by itself when a game starts or closes"),
    ("agent-start/crates/*/idle_watch.rs", "turns the engine off by itself"),
    ("agent-start/crates/*/watch_controller.rs", "carries out what the watchers decide"),
    ("agent-start/crates/*/updater.rs", "downloads and starts an installer"),
    ("agent-start/crates/*/update_sig.rs", "decides whether a release is signed by the publisher"),
    ("agent-start/crates/*/update_controller.rs", "drives the in-app update"),
    ("agent-start/crates/app/src/update_ctl.rs", "hands the app over to the installer"),
    ("agent-start/crates/system/src/singleton.rs", "lets the installer replace the running app"),
    ("agent-start/crates/*/hf_download.rs", "writes, resumes and deletes files in a folder the user also uses"),
    ("agent-start/crates/*/model_files.rs", "deletes model files the user picked"),
    ("agent-start/crates/*/folder_flow.rs", "decides which file is handed to the model files delete, and when"),
    ("agent-start/crates/*/strata_delete.rs", "decides which files of a Strata launcher may be deleted"),
    ("agent-start/crates/*/hermes_alias.rs", "decides what is written to Hermes' configuration"),
    ("agent-start/crates/system/src/hermes.rs", "the one place that runs hermes.exe"),
    ("agent-start/crates/system/src/hermes_link.rs", "holds a Hermes ticket and talks to Hermes' gateway"),
    ("agent-start/crates/*/hermes_ctx.rs", "decides what is sent to Hermes' gateway and judges the ticket"),
    ("agent-start/crates/*/fit_check.rs", "decides whether a GPU-fit tool may run, and with what arguments"),
    ("agent-start/crates/system/src/fit_run.rs", "runs the GPU-fit tool"),
    ("agent-start/crates/*/basalt_plan.rs", "decides what Basalt's planner is asked, and reads its answer"),
    ("agent-start/crates/core/src/basalt_launch.rs", "builds and edits Basalt's launch command line"),
    ("agent-start/crates/system/src/job.rs", "ends a planner and every process it started"),
    ("agent-start/crates/app/src/fit_ctl.rs", "decides when Check fit may run a planner"),
    ("agent-start/crates/*/strata_trust.rs", "decides whether a Strata install nobody picked may be offered"),
    ("agent-start/crates/system/src/strata_finder.rs", "reads what the Strata trust rules judge"),
    ("agent-start/crates/*/toasts.rs", "builds and shows notifications whose buttons act"),
    ("agent-start/crates/system/src/open_log.rs", "opens a file in another program"),
    ("agent-start/crates/system/src/autostart.rs", "makes the app start with Windows"),
    ("agent-start/crates/app/build.rs", "runs a program while the app is built"),
    ("build_rust.bat", "builds what users install of the Rust app"),
    ("tools/check_rust_keys.py", "the Rust build's guard against shipping without release keys"),
)


def protected(paths) -> list[tuple[str, str]]:
    """(path, why) for every path that matches PROTECTED, in the order given, each path once."""
    out: list[tuple[str, str]] = []
    seen: set[str] = set()
    for raw in paths:
        p = str(raw).strip().replace("\\", "/")
        if not p or p in seen:
            continue
        seen.add(p)
        for pattern, why in PROTECTED:
            if fnmatch.fnmatchcase(p, pattern):
                out.append((p, why))
                break
    return out


def _git(*args: str) -> list[str]:
    r = subprocess.run(["git", "-C", str(ROOT), *args], capture_output=True, text=True, timeout=30)
    if r.returncode != 0:
        raise SystemExit(f"git {' '.join(args)} failed: {r.stderr.strip()[:200]}")
    return [ln for ln in r.stdout.splitlines() if ln.strip()]


def changed_since(base: str) -> list[str]:
    """Paths that differ from the point where HEAD left `base`: committed, staged, unstaged and new files."""
    paths = _git("diff", "--name-only", f"{base}...HEAD")
    paths += _git("diff", "--name-only", "HEAD")
    paths += _git("ls-files", "--others", "--exclude-standard")
    return paths


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=(__doc__ or "").split("\n\n")[0])
    ap.add_argument("base", nargs="?", default="main", help="branch, tag or commit to compare with (default: main)")
    ap.add_argument("--strict", action="store_true", help="exit 1 when a protected file changed")
    args = ap.parse_args(argv)
    hits = protected(changed_since(args.base))
    if not hits:
        print(f"No protected file changed since {args.base}.")
        return 0
    print(f"{len(hits)} protected file(s) changed since {args.base}; each needs a line-by-line review by a stronger"
          " reviewer before it is merged:")
    for path, why in hits:
        print(f"  {path}: {why}")
    return 1 if args.strict else 0


if __name__ == "__main__":
    sys.exit(main())
