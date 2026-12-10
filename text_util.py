"""Small text helpers shared by the app window and its controllers (moved out of main.py unchanged)."""
from __future__ import annotations


def gb(mb: float | None, digits: int = 1) -> str:
    return f"{(mb or 0.0) / 1024.0:.{digits}f} GB"


def tail(path: str, n: int) -> str:
    """The end of a path, which is the informative part ("…\\Strata-main\\Strata-0.2.10")."""
    path = str(path or "")
    return path if len(path) <= n else "…" + path[-(n - 1):]


def short(name: str, limit: int = 22) -> str:
    """Keep the preview to two lines: long exe names (EOSOverlayRenderer-Win64-Shipping.exe) get an ellipsis."""
    if name.lower().endswith(".exe"):
        name = name[:-4]
    return name if len(name) <= limit else name[: limit - 1] + "…"


# ----------------------------------------------------------------- context indicator (tokens)
CONTEXT_AMBER = 0.60      # warn zone: auto-compression territory, and prompt + max_tokens + 8 <= n_ctx can bite early
CONTEXT_RED = 0.80        # above this the window rule really can reject a request before 100%


def fmt_tokens(n: float | None) -> str:
    """Token counts in K/M: 512920 -> '513K', 524288 -> '524K', 1048576 -> '1M', 1500000 -> '1.5M', 999 -> '999'."""
    if n is None:
        return "?"
    n = float(n)
    if n >= 1_000_000:
        s = f"{n / 1_000_000:.1f}"
        return (s[:-2] if s.endswith(".0") else s) + "M"
    if n >= 1_000:
        return f"{n / 1_000:.0f}K"
    return f"{n:.0f}"


def context_level(frac: float | None) -> str:
    """'normal' | 'amber' | 'red' for a used/window fraction of the context indicator."""
    if frac is None:
        return "normal"
    if frac > CONTEXT_RED:
        return "red"
    if frac >= CONTEXT_AMBER:
        return "amber"
    return "normal"


def context_readout(used: float | None, window: float | None) -> str | None:
    """'Context: 513K / 1M (49%)' - held tokens over the engine's window; None when either figure is missing."""
    if used is None or window is None or window <= 0:
        return None
    return f"Context: {fmt_tokens(used)} / {fmt_tokens(window)} ({100 * used / window:.0f}%)"
