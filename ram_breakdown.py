"""The Memory panel's per-app RAM breakdown: one psutil pass, grouped by executable.

The gauge's "Apps" segment is a memory-accounting figure (used minus the Strata estimate); this is the
per-process view answering "which ones". Groups are keyed by executable name (case-insensitive), RSS summed
per group, biggest total first. RSS counts shared pages in every app that maps them (browsers especially),
so the list adds up to MORE than the gauge segment: it answers "which ones", not "exactly how much of the
segment". Strata's own processes are left out - the gauge's Strata segment already covers them.

`scan()` is the only I/O (one detector pass) and runs on a worker thread; `group()` and `is_engine_proc()`
are pure.
"""
from __future__ import annotations

import logging
import os
from dataclasses import dataclass
from typing import Any, Iterable

log = logging.getLogger("agent_start")

TOP_N = 8                          # groups the list shows before the "other" row


@dataclass(frozen=True)
class AppRam:
    """One executable group: display spelling, summed RSS (MB), how many processes."""
    name: str
    mb: float
    count: int


def is_engine_proc(name: Any, exe: Any, cmdline: Any) -> bool:
    """Strata's own processes (the gauge's Strata segment covers them, the list must not double-count):
    the python that RUNS serve\\server.py (the strict kill-path identity, engines.strata.is_strata_cmd) and
    the engine's own exes (strata*.exe - the engine binary, its vision helper, ...)."""
    from engines.strata import is_strata_cmd
    if is_strata_cmd(str(name or ""), [str(t) for t in cmdline] if cmdline else None):
        return True
    base = os.path.basename(str(exe or name or "")).casefold()
    if base.endswith(".exe"):
        base = base[:-4]
    return base.startswith("strata")


def _display(info_exe: Any, info_name: Any) -> str:
    """The group's spelling: the executable's basename without .exe, else the process name."""
    base = os.path.basename(str(info_exe or "").strip()) or str(info_name or "").strip()
    if base.casefold().endswith(".exe"):
        base = base[:-4]
    return base or "unknown"


def group(procs: Iterable[Any]) -> list[AppRam]:
    """Group one process pass by executable name, biggest total first. `procs`: anything with .name/.exe/.rss
    (detector.ProcInfo or a stand-in). Junk (no size, a negative or NaN size) is skipped; the biggest member's
    spelling wins a merge."""
    buckets: dict[str, list[Any]] = {}               # key -> [display name, mb, count, biggest mb]
    for p in procs:
        try:
            mb = float(getattr(p, "rss", 0) or 0) / 1048576.0
        except (TypeError, ValueError):
            continue
        if mb <= 0 or mb != mb:                      # junk and NaN
            continue
        disp = _display(getattr(p, "exe", None), getattr(p, "name", None))
        key = disp.casefold()
        b = buckets.get(key)
        if b is None:
            buckets[key] = [disp, mb, 1, mb]
        else:
            b[1] += mb
            b[2] += 1
            if mb > b[3]:
                b[0], b[3] = disp, mb                # the biggest member's spelling wins
    out = [AppRam(name=b[0], mb=b[1], count=b[2]) for b in buckets.values()]
    out.sort(key=lambda a: (-a.mb, a.name.casefold()))
    return out


def scan(top: int = TOP_N, procs: "dict[int, Any] | None" = None) -> tuple[list[AppRam], list[AppRam]]:
    """One psutil pass -> (the `top` biggest groups, the rest), engine processes excluded. `procs` is a test
    seam ({pid: ProcInfo}); None runs detector.collect_processes()."""
    if procs is None:
        import detector
        procs = detector.collect_processes()
    kept = [p for p in procs.values()
            if not is_engine_proc(getattr(p, "name", None), getattr(p, "exe", None),
                                  getattr(p, "cmdline", None))]
    groups = group(kept)
    return groups[:top], groups[top:]
