"""What is using the RAM besides the engine: one psutil pass, grouped by executable, and the memory bar's layout.

The memory bar (main window, Memory panel) splits physical RAM into the engine (main.py's estimate: the free-RAM
drop since launch, because most of Strata's expert pages are not charged to its processes), the other apps, and
free. This module answers "which other apps": `scan()` reads every process's working set once (psutil
memory_info() only: no command lines, no handles kept) and `group()` folds them by executable name. The engine's own
processes (the pids the endpoint's identity check protects) are counted apart, so they are never listed as an app.

`breakdown()` turns one scan into the rows the panel lists: the TOP_N biggest groups, "Other" (every smaller group)
and "System / kernel" (the part of the apps' share that no process working set accounts for: kernel pools, drivers,
the file cache's locked pages; clamped at 0). Working sets count pages shared between processes once per process,
so the groups can add up to more than the apps' share; then System is 0 and the rows are scaled to fit the bar.

Everything except scan() and _processes() is pure and has a headless suite (tests/test_ram_breakdown.py). scan()
runs on a worker thread (main_view starts it: every SCAN_S while the window is visible) and never raises.
"""
from __future__ import annotations

import logging
import math
import time
from dataclasses import dataclass
from typing import Any, Iterable

log = logging.getLogger("agent_start")

TOP_N = 8                  # groups the panel names (each with its own colour) before "Other"
SCAN_S = 30.0              # seconds between two scans while the window is visible
MB = 1048576.0


@dataclass(frozen=True)
class AppRam:
    """One executable group: display spelling, summed working sets (MB), how many processes."""
    name: str
    mb: float
    count: int


@dataclass(frozen=True)
class RamScan:
    """One pass over the process table: every non-engine group (biggest first) and the engine's own share."""
    groups: tuple[AppRam, ...]
    engine_mb: float = 0.0
    engine_count: int = 0
    at: float = 0.0        # time.monotonic() of the scan


@dataclass(frozen=True)
class Row:
    """One line of the breakdown list (and one slice of the bar). kind: "app" | "other" | "system".
    rank: the app's place (0 = biggest; the bar colour), -1 for Other / System."""
    kind: str
    label: str
    mb: float
    count: int = 0
    rank: int = -1


def display_name(name: Any) -> str:
    """The group's spelling: the process name without ".exe"; "unknown" for nothing usable."""
    base = str(name or "").strip().replace("\\", "/").rsplit("/", 1)[-1]
    if base.casefold().endswith(".exe"):
        base = base[:-4]
    return base or "unknown"


def _mb(value: Any) -> float | None:
    """Bytes -> MB, or None for junk (not a number, NaN, infinite, zero or negative)."""
    try:
        mb = float(value) / MB
    except (TypeError, ValueError):
        return None
    return mb if math.isfinite(mb) and mb > 0 else None


def group(entries: Iterable[tuple[Any, Any]]) -> list[AppRam]:
    """Fold (process name, working-set bytes) pairs by executable name (case-insensitive), biggest total first
    (ties by name). Junk sizes are skipped; the spelling of a group's biggest process wins."""
    buckets: dict[str, list[Any]] = {}                 # key -> [display, mb, count, biggest member mb]
    for name, size in entries:
        mb = _mb(size)
        if mb is None:
            continue
        disp = display_name(name)
        key = disp.casefold()
        b = buckets.get(key)
        if b is None:
            buckets[key] = [disp, mb, 1, mb]
            continue
        b[1] += mb
        b[2] += 1
        if mb > b[3]:
            b[0], b[3] = disp, mb
    out = [AppRam(name=b[0], mb=b[1], count=b[2]) for b in buckets.values()]
    out.sort(key=lambda a: (-a.mb, a.name.casefold()))
    return out


def breakdown(result: RamScan | None, used_mb: float | None, engine_mb: float | None,
              top: int = TOP_N) -> list[Row]:
    """The list's rows for one scan: the `top` biggest groups, Other, then System / kernel.

    used_mb: physical RAM in use (total - available); engine_mb: what the bar books to the engine (None = the
    scan's own engine working sets). System = used - engine - every group, clamped at 0, and only when the used
    figure is known. No scan yet -> [].
    """
    if result is None:
        return []
    groups = list(result.groups)
    rows = [Row("app", g.name, g.mb, g.count, i) for i, g in enumerate(groups[:max(0, top)])]
    rest = groups[max(0, top):]
    if rest:
        rows.append(Row("other", f"Other ({len(rest)})", sum(g.mb for g in rest), sum(g.count for g in rest)))
    if used_mb is not None and math.isfinite(used_mb):
        eng = result.engine_mb if engine_mb is None else engine_mb
        system = used_mb - max(0.0, eng or 0.0) - sum(g.mb for g in groups)
        if system > 0.5:
            rows.append(Row("system", "System / kernel", system))
    return rows


def bar_parts(rows: list[Row], apps_frac: float, min_frac: float = 0.0) -> list[tuple[Row, float]]:
    """The apps zone of the bar (apps_frac of its width) split over the rows, by their share of the rows' total.

    A slice narrower than min_frac is folded into Other (made when missing) so every drawn slice is readable;
    Other and System keep their place at the end. Returns (row, fraction of the whole bar) pairs that add up to
    apps_frac; [] when there is nothing to split.
    """
    apps_frac = max(0.0, float(apps_frac or 0.0))
    total = sum(max(0.0, r.mb) for r in rows)
    if apps_frac <= 0 or total <= 0:
        return []
    apps: list[tuple[Row, float]] = []
    other: Row | None = None
    other_f = 0.0
    tail: list[tuple[Row, float]] = []
    for r in rows:
        f = apps_frac * max(0.0, r.mb) / total
        if r.kind == "app" and f >= min_frac:
            apps.append((r, f))
        elif r.kind == "app" or r.kind == "other":
            other = r if r.kind == "other" else other
            other_f += f
        elif f > 0:
            tail.append((r, f))
    out = list(apps)
    if other_f > 0:
        out.append((other or Row("other", "Other", 0.0), other_f))
    return out + tail


def segments(width: float, parts: list[tuple[Any, float]], gap: float = 0.0) -> list[tuple[float, float, Any]]:
    """Pixel spans for consecutive bar parts: (x0, x1, payload) from x = 0, each part `frac * width` wide, with a
    `gap` taken off the right end of every part (the gap shows the card behind, so neighbours never touch). A part
    narrower than its gap is dropped; the fractions are clamped so the parts never run past `width`."""
    out: list[tuple[float, float, Any]] = []
    x = 0.0
    for payload, frac in parts:
        w = max(0.0, float(frac)) * width
        x1 = min(width, x + w)
        if x1 - gap > x:
            out.append((x, x1 - gap, payload))
        x = x1
        if x >= width:
            break
    return out


def fmt_mb(mb: float) -> str:
    """The list's size label: GB with one decimal from 1 GB up, whole MB below."""
    return f"{mb / 1024.0:.1f} GB" if mb >= 1024 else f"{max(0.0, mb):.0f} MB"


def _processes() -> list[tuple[int, str, int]]:
    """(pid, name, working-set bytes) of every process this user may read. One process_iter() pass, direct calls
    (not attrs/.info, which a concurrent detector scan could overwrite on psutil's shared Process objects)."""
    import psutil
    out: list[tuple[int, str, int]] = []
    for p in psutil.process_iter():
        try:
            pid = p.pid
            if pid == 0:                                # System Idle Process: no memory of its own
                continue
            rss = p.memory_info().rss
            name = p.name()
        except (psutil.Error, OSError):                 # gone, access denied, zombie
            continue
        out.append((pid, name, rss))
    return out


def scan(engine_pids: Iterable[int] = (), procs: Iterable[tuple[int, Any, Any]] | None = None) -> RamScan | None:
    """One pass: every process grouped by executable, the engine's pids counted apart. `procs` is a test seam
    ((pid, name, bytes) triples); None reads the process table. Never raises: None when the pass failed."""
    try:
        eng = {int(p) for p in engine_pids}
        rows = _processes() if procs is None else list(procs)
        entries: list[tuple[Any, Any]] = []
        eng_mb, eng_n = 0.0, 0
        for pid, name, size in rows:
            if pid in eng:
                eng_mb += _mb(size) or 0.0
                eng_n += 1
            else:
                entries.append((name, size))
        return RamScan(tuple(group(entries)), eng_mb, eng_n, time.monotonic())
    except Exception:  # noqa: BLE001 - an extra: it must never cost the memory panel
        log.debug("ram breakdown scan failed", exc_info=True)
        return None
