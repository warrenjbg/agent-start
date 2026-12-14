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


# ------------------------------------------------------------------------------------------------ held-back alerts

class Clock:
    def __init__(self) -> None:
        self.t = 5000.0

    def monotonic(self) -> float:
        return self.t


class FakeGames:
    """game_watch.GameWatcher as the controller reads it: seen_running(src) from the last pass."""

    def __init__(self, running: Any = True) -> None:
        self.running = running
        self.asked: list = []

    def seen_running(self, src: Any) -> Any:
        self.asked.append(src)
        return self.running


def mem_report(title: str = "Blender", ram: float = 6349.0) -> SimpleNamespace:
    return SimpleNamespace(title=title, name="blender.exe", pid=700, create_time=900.0, exe=r"C:\B\blender.exe",
                           ram_mb=ram, members=frozenset({(700, 900.0), (701, 901.0)}), why=lambda: "why")


def t_queued() -> None:
    real_time = wc.time
    clock = Clock()
    wc.time = clock  # type: ignore[assignment]
    try:
        # 1. a game during the load, closed before the model is ready: no stop (the reported bug)
        c, h = make("ask")
        c.games = FakeGames(running=False)
        h.state, h.phase = "STARTING", "server"
        c.on_game_started("Hades", 3000.0, game())
        check(c.game_queued == ("Hades", 3000.0), "a game during the load is held back (compares as its pair)",
              str(c.game_queued))
        clock.t += 90.0
        h.state = "ACTIVE"
        c.deliver_queued()
        check(not h.toasts and not h.stops and c.game_queued is None, "...the game closed meanwhile: dropped, no "
              "toast, no stop", f"{h.toasts} {h.stops}")
        c, h = make("off")
        c.games = FakeGames(running=False)
        h.blocked = True
        c.on_game_started("Hades", 3000.0, game())
        h.blocked = False
        clock.t += 5.0
        c.deliver_queued()
        check(not h.stops, "off: a game closed while a dialog was open never turns the engine off", str(h.stops))
        # 2. still running after a long load: delivered, whatever the age
        c, h = make("off")
        c.games = FakeGames(running=True)
        h.state, h.phase = "STARTING", "sweep"
        c.on_game_started("Hades", 3000.0, game())
        clock.t += 180.0
        h.state = "ACTIVE"
        c.deliver_queued()
        check(h.stops == [("Hades", "game")], "a game still running after a 3-minute load: turned off as set",
              str(h.stops))
        check(c.games.asked and c.games.asked[0].title == "Hades", "...checked through the watcher's last pass")
        # 3. another start meanwhile: dropped
        c, h = make("off")
        c.games = FakeGames(running=True)
        h.blocked = True
        c.on_game_started("Hades", 3000.0, game())
        h.blocked = False
        h.token += 1
        c.deliver_queued()
        check(not h.stops, "an alert from an earlier start is dropped", str(h.stops))
        # 4. nothing to re-check: only within QUEUED_MAX_AGE_S
        c, h = make("off")
        c.games = FakeGames(running=None)
        h.blocked = True
        c.on_game_started("Hades", 3000.0, game())
        h.blocked = False
        clock.t += wc.QUEUED_MAX_AGE_S + 1
        c.deliver_queued()
        check(not h.stops, "cannot be re-checked and older than the limit: dropped", str(h.stops))
        c, h = make("off")
        h.blocked = True
        c.on_game_started("Hades", 1.0)
        h.blocked = False
        clock.t += 10.0
        c.deliver_queued()
        check(h.stops == [("Hades", "game")], "no source, fresh: delivered as before", str(h.stops))
        c, h = make("off")
        h.blocked = True
        c.on_game_started("Hades", 1.0)
        h.blocked = False
        clock.t += wc.QUEUED_MAX_AGE_S + 1
        c.deliver_queued()
        check(not h.stops, "no source, stale: dropped", str(h.stops))
        # 5. memory alerts keep their RAM figure and source
        c, h = make("off", "ask")
        c.games = FakeGames(running=True)
        h.blocked = True
        c.on_memory_app("Blender", 6349.0, "why", mem_report())
        check(c.mem_queued == ("Blender", 6349.0), "a memory alert held back keeps its RAM", str(c.mem_queued))
        h.blocked = False
        clock.t += 5.0
        c.deliver_queued()
        check(len(h.toasts) == 1 and "6.2 GB" in h.toasts[0][1] and "0.0 GB" not in h.toasts[0][1],
              "...and the late toast names the real figure", str(h.toasts))
        c, h = make("off", "off")
        h.blocked = True
        c.stop_for("Blender", "memory", 6349.0, mem_report())
        check(c.mem_queued == ("Blender", 6349.0) and c.game_queued is None,
              "a blocked memory stop keeps its RAM and its own setting", str(c.mem_queued))
        # 6. memory: closed meanwhile, or too old even though it still runs
        c, h = make("off", "off")
        c.games = FakeGames(running=False)
        h.blocked = True
        c.on_memory_app("Blender", 6349.0, "why", mem_report())
        h.blocked = False
        c.deliver_queued()
        check(not h.stops, "a memory app closed meanwhile: dropped", str(h.stops))
        c, h = make("off", "off")
        c.games = FakeGames(running=True)
        forgotten: list = []
        c.memwatch = SimpleNamespace(forget=forgotten.append)
        rep = mem_report()
        h.blocked = True
        c.on_memory_app("Blender", 6349.0, "why", rep)
        h.blocked = False
        clock.t += wc.QUEUED_MAX_AGE_S + 1
        c.deliver_queued()
        check(not h.stops, "a memory alert older than the limit: dropped even though the app still runs",
              str(h.stops))
        check(forgotten == [rep], "...and the memory check is told to forget it, so it can report it fresh",
              str(forgotten))
        c, h = make("off", "off")
        c.games = FakeGames(running=True)
        h.blocked = True
        c.on_memory_app("Blender", 6349.0, "why", mem_report())
        h.blocked = False
        clock.t += 20.0
        c.deliver_queued()
        check(h.stops == [("Blender", "memory")], "a fresh memory alert, app still running: delivered", str(h.stops))
        # 7. a pair set by hand (tests of the app) still works
        c, h = make("off")
        c.game_queued = ("Doom", 0.0)
        c.deliver_queued()
        check(h.stops == [("Doom", "game")], "a plain (title, ram) pair is delivered as before", str(h.stops))
        q = wc.Queued("X", 2.5, 1.0, 3, None, "w")
        check(q == ("X", 2.5) and q.title == "X" and q.ram_mb == 2.5 and q.token == 3 and q.why == "w",
              "Queued: the pair plus its fields")
    finally:
        wc.time = real_time  # type: ignore[assignment]


def t_not_game() -> None:
    """The game toast's "Not a game" button: the alert carries the exe; take_not_game hands it over once, only for a
    fresh alert of this serving session."""
    import time as _t
    c, h = make("ask")
    shown: list = []
    c.host.show_window = lambda: shown.append(1)
    c.on_game_started("ModTool", 120.0, game("ModTool", 120.0, exe=r"C:\Steam\steamapps\common\Mod\ModTool.exe"))
    check(len(h.toasts) == 1 and h.toasts[0][2] == [("Turn off Strata", "agentstart://game-off"),
                                                    ("Not a game", "agentstart://not-game")],
          "ask: the game toast has a Not a game button", str(h.toasts))
    check(c.game_alert is not None and c.game_alert[3:] == ("game", "ModTool.exe"), "the alert carries the exe",
          str(c.game_alert))
    check(c.take_not_game() == "ModTool.exe" and c.game_alert is None and not shown, "the button: the exe, alert dropped")
    check(c.take_not_game() is None and shown == [1], "a second press: nothing, the window opens")
    c.on_game_started("ModTool", 120.0, game("ModTool", 120.0))
    h.token = 2
    check(c.take_not_game() is None and c.game_alert is not None, "another serving session's toast: nothing")
    h.token = 1
    c.game_alert = (_t.monotonic() - wc.GAME_ALERT_VALID_S - 1, 1, "ModTool", "game", "ModTool.exe")
    check(c.take_not_game() is None, "an old toast: nothing")
    c, h = make("ask")
    c.on_game_started("Hades", 1.0)
    check(h.toasts and h.toasts[-1][2] == [("Turn off Strata", "agentstart://game-off")]
          and c.take_not_game() is None, "no exe known (older callers): no Not a game button", str(h.toasts))
    c, h = make("ask", "ask")
    c.on_memory_app("Chrome", 9000.0)
    check(h.toasts and all("not-game" not in u for _l, u in h.toasts[-1][2]) and c.take_not_game() is None,
          "the memory toast has no Not a game button", str(h.toasts))


def main() -> int:
    for fn in (t_small_game, t_queued, t_not_game):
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
