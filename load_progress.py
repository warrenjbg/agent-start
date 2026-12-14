"""Turn Strata's startup log into a phase label + progress fraction for the UI.

Phases verified against Strata 0.2.10 logs (logs\\strata-*.log written by EndpointManager):
    loading the model (the first start takes a minute or two) ...
    [strata] starting the engine: reading the model's weights ...
    [strata] loading the experts into RAM (about 45 GB) and locking part of them for the GPU.
    [strata] filling the GPU's expert cache (1095 experts, 2.11 GiB of VRAM) ...
    [strata] almost ready ...
    ready: http://127.0.0.1:8080/v1 ...
Progress blends the phase floor with elapsed time against the last measured cold load, so the bar keeps moving
inside a long phase but never passes the next phase's floor.
"""
from __future__ import annotations

import os
import re

# (regex, label, floor, ceiling) — floor is where the bar jumps when the phase line appears.
PHASES: list[tuple[re.Pattern, str, float, float]] = [
    (re.compile(r"loading the model", re.I), "Starting engine", 0.04, 0.12),
    (re.compile(r"reading the model's weights", re.I), "Reading weights", 0.12, 0.25),
    (re.compile(r"loading the experts into RAM(?: \(about ([\d.]+) GB\))?", re.I), "Loading experts into RAM",
     0.25, 0.78),
    (re.compile(r"filling the GPU's expert cache", re.I), "Filling GPU cache", 0.78, 0.92),
    (re.compile(r"almost ready", re.I), "Almost ready", 0.92, 0.98),
    (re.compile(r"^ready:", re.I | re.M), "Ready", 1.0, 1.0),
]
DEFAULT_EXPECTED_S = 60.0
_TAIL_BYTES = 64 * 1024


def read_tail(path: str | None) -> str:
    """Last 64 KB of the log (the start sequence is short); '' if unreadable."""
    if not path:
        return ""
    try:
        with open(path, "rb") as f:
            f.seek(0, os.SEEK_END)
            size = f.tell()
            f.seek(max(0, size - _TAIL_BYTES))
            return f.read().decode("utf-8", errors="replace")
    except OSError:
        return ""


def phase_of(text: str) -> tuple[int, str | None]:
    """(index into PHASES of the furthest phase the text shows, -1 for none; its detail, e.g. "about 45 GB")."""
    idx, detail = -1, None
    for i, (rx, _name, _lo, _hi) in enumerate(PHASES):
        m = rx.search(text)
        if m:
            idx, detail = i, None
            if m.groups() and m.group(1):
                detail = f"about {m.group(1)} GB"
    return idx, detail


def _result(idx: int, detail: str | None, elapsed_s: float, expected_s: float | None) -> tuple[str, float, str | None]:
    expected = expected_s if expected_s and expected_s > 5 else DEFAULT_EXPECTED_S
    label, floor, ceil = ("Launching", 0.0, 0.04) if idx < 0 else PHASES[idx][1:]
    time_frac = min(0.99, max(0.0, elapsed_s / expected))
    frac = min(ceil, max(floor, time_frac))
    return label, frac, detail


def parse(text: str, elapsed_s: float, expected_s: float | None = None) -> tuple[str, float, str | None]:
    """Return (phase label, fraction 0..1, detail) for the log text so far.

    detail carries the expert size when the log states it ("about 45 GB"). Stateless: when an early phase line has
    scrolled out of the 64 KB tail, the result can go back; a caller that polls one load uses a PhaseTracker.
    """
    idx, detail = phase_of(text)
    return _result(idx, detail, elapsed_s, expected_s)


class PhaseTracker:
    """parse() for one load polled again and again: never goes back to an earlier phase. The engine's log tail
    (read_tail, the last 64 KB) can lose a phase line once progress lines push it out; the bar then stays at the
    furthest phase seen instead of jumping back.

    Hold one per engine (or per start) and call tracker.parse(text, elapsed_s, expected_s) on every poll in place
    of load_progress.parse. A new load is noticed by itself (elapsed_s going back, as every start begins at 0);
    reset() does it explicitly."""

    def __init__(self) -> None:
        self.best = -1
        self.detail: str | None = None
        self._elapsed = -1.0

    def reset(self) -> None:
        self.best, self.detail, self._elapsed = -1, None, -1.0

    def parse(self, text: str, elapsed_s: float, expected_s: float | None = None) -> tuple[str, float, str | None]:
        if elapsed_s < self._elapsed:
            self.reset()                                 # a new load
        self._elapsed = elapsed_s
        idx, detail = phase_of(text)
        if idx > self.best:
            self.best, self.detail = idx, detail
        elif idx == self.best and detail:
            self.detail = detail
        return _result(self.best, self.detail, elapsed_s, expected_s)


def fmt_elapsed(seconds: float) -> str:
    s = max(0, int(seconds))
    return f"{s // 60}:{s % 60:02d}"
