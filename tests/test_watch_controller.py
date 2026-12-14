"""Headless tests for watch_controller.py (what the app does when a game starts, memory runs low or that app
closes), driven through a stand-in WatchHost: no window, no Tk root, no watcher thread, no process, no network, no
engine. The controller is built with enabled=False, so it never starts a watcher; fake watchers are set by hand.
The data folder is a temp folder.

Run:  .venv\\Scripts\\python.exe tests\\test_watch_controller.py
"""
from __future__ import annotations

import os
import sys
import tempfile
from pathlib import Path
from types import SimpleNamespace
from typing import Any

os.environ["AGENT_START_HOME"] = tempfile.mkdtemp(prefix="agentstart-watchctl-test-")   # before any app module
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import watch_controller as wc  # noqa: E402
from watch_controller import WatchController, WatchHost  # noqa: E402

PASSED = FAILED = 0


def check(cond: bool, name: str, detail: str = "") -> None:
    global PASSED, FAILED
    if cond:
        PASSED += 1
    else:
        FAILED += 1
    print(f"[{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if detail and not cond else ""))


class Host:
    """The app as the controller sees it: plain values the test sets, and recorders for every action."""

    def __init__(self) -> None:
        self.state = "ACTIVE"
        self.loaded: Any = True
        self.phase: Any = None
        self.token = 1
        self.blocked = False
        self.cfg: dict = {"game_dirs": ["steamapps"], "game_exclude": []}
        self.toasts: list[tuple[str, str, list]] = []
        self.stops: list[tuple[str, str]] = []
        self.cancels = 0
        self.turn_ons: list[dict] = []
        self.saved: dict = {}

    def watch_host(self) -> WatchHost:
        return WatchHost(
            post=lambda fn, *a: fn(*a), toast=lambda t, m, b: self.toasts.append((t, m, b)),
            toast_buttons=lambda: True, save_state=lambda k, v: self.saved.__setitem__(k, v),
            cfg=lambda: self.cfg, state=lambda: self.state, loaded=lambda: self.loaded,
            start_phase=lambda: self.phase, start_token=lambda: self.token, exit_pending=lambda: False,
            destroyed=lambda: False, blocked=lambda: self.blocked, engine_name=lambda: "Strata",
            engine_configured=lambda: True, engine_mb=lambda: 48000.0, reopen_waiting=lambda: False,
            request_stop=lambda title, reason: self.stops.append((title, reason)),
            cancel_start=self._cancel, turn_on=lambda **kw: self.turn_ons.append(kw), show_window=lambda: None,
            protected_pids=lambda: [], engine_protects=lambda i: False)

    def _cancel(self) -> None:
        self.cancels += 1


def make(game_action: str = "off", mem_action: str = "ask") -> tuple[WatchController, Host]:
    h = Host()
    c = WatchController(h.watch_host(), {"game_action": game_action, "memory_action": mem_action}, enabled=False)
    return c, h


def game(title: str = "Hades", ram: float = 3000.0, small: bool = False, pid: int = 500, ct: float = 1000.0,
         exe: str = r"C:\Steam\steamapps\common\Hades\Hades.exe") -> SimpleNamespace:
    return SimpleNamespace(title=title, name=os.path.basename(exe), pid=pid, create_time=ct, exe=exe, ram_mb=ram,
                           small=small)


# ------------------------------------------------------------------------------------------------ small games

def t_small_game() -> None:
    check(wc.GAME_ACTIONS == ("off", "ask", "none"), "the three game / memory choices")
    c, h = make("off")
    c.on_game_started("Hades", 3000.0, game())
    check(h.stops == [("Hades", "game")] and not h.toasts, "off: a game above the RAM floor turns the engine off",
          f"{h.stops} {h.toasts}")
    c, h = make("off")
    c.on_game_started("ModTool", 120.0, game("ModTool", 120.0, small=True))
    check(h.stops == [], "off: an exe still below the RAM floor never turns the engine off by itself", str(h.stops))
    check(len(h.toasts) == 1 and h.toasts[0][0] == "Game started" and h.toasts[0][2], "...it asks instead (with "
          "the Turn off button)", str(h.toasts))
    check(c.game_alert is not None and c.game_alert[2] == "ModTool", "...and the button works for it",
          str(c.game_alert))
    c.game_off_requested()
    check(h.stops == [("ModTool", "game")], "the user's Turn off still stops for it", str(h.stops))
    c, h = make("off")
    h.state, h.phase = "STARTING", "server"
    c.on_game_started("ModTool", 120.0, game("ModTool", 120.0, small=True))
    check(h.cancels == 0, "a small exe during the load never cancels the start", str(h.cancels))
    c, h = make("off")
    h.state, h.phase = "STARTING", "server"
    c.on_game_started("Hades", 3000.0, game())
    check(h.cancels == 1, "a real game during the load still cancels it", str(h.cancels))
    c, h = make("off")
    c.on_game_started("Hades", 1.0)
    check(h.stops == [("Hades", "game")], "no source (older callers): unchanged, turns off", str(h.stops))
    c, h = make("ask")
    c.on_game_started("ModTool", 120.0, game("ModTool", 120.0, small=True))
    check(len(h.toasts) == 1 and not h.stops, "ask: unchanged for a small exe", str(h.toasts))
    c, h = make("none")
    c.on_game_started("ModTool", 120.0, game("ModTool", 120.0, small=True))
    check(not h.toasts and not h.stops, "do nothing: unchanged")


def main() -> int:
    for fn in (t_small_game,):
        try:
            fn()
        except Exception as exc:  # noqa: BLE001
            import traceback
            traceback.print_exc()
            check(False, f"{fn.__name__} raised", repr(exc))
    print(f"\nRESULT: {PASSED} passed, {FAILED} failed")
    return 1 if FAILED else 0


if __name__ == "__main__":
    sys.exit(main())
