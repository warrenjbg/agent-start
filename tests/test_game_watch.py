"""Self-check for game_watch.py. Run: .venv\\Scripts\\python.exe tests\\test_game_watch.py

Safe by construction:
  * game_watch only observes; this test never kills anything except the dummy `fakegame.exe` processes it
    starts itself: TEMP COPIES of the venv's python.exe redirector placed under
    <tmp>\\agentstart-test-games\\common\\<Game>\\, running a sleep script whose command line carries this run's unique
    MARKER. Cleanup kills only processes with that marker. No windows, no GUI, no network.
  * The watcher's game dir is the unique '<tmpname>\\agentstart-test-games' segment, so a real game the user
    starts meanwhile cannot leak into the assertions.
  * The dummies do NOT live in a folder named like a real game library (steamapps, Epic Games, ...): an installed
    Agent Start that is serving watches those names, took the dummies for games and turned the user's real
    engine off. A check in the real-thread test pins that.
"""
from __future__ import annotations

import logging
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import traceback
import types
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

import psutil  # noqa: E402

import game_watch  # noqa: E402
from game_watch import GameStart, GameWatcher, baseline_keys, install_of, scan_once  # noqa: E402

RESULTS: list[tuple[str, bool, str]] = []
CREATE_NO_WINDOW = 0x08000000
MARKER = f"hc-gamewatch-test-{uuid.uuid4().hex[:12]}"
TMP = Path(tempfile.mkdtemp(prefix=MARKER + "-"))
VENV = ROOT / ".venv"
GAME_FOLDER = "agentstart-test-games"          # where the dummy games live; never a real library folder name
TEST_DIR = TMP.name + "\\" + GAME_FOLDER       # unique game-dir segment for the real-thread tests
DIRS = ["steamapps", "Epic Games", "Riot Games", "XboxGames", "GOG Galaxy", "Battle.net"]


def check(name: str, cond: bool, detail: str = "") -> bool:
    RESULTS.append((name, bool(cond), detail))
    print(f"  [{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if detail and not cond else ""))
    return bool(cond)


def section(title: str) -> None:
    print(f"\n=== {title} ===")


NOW = 1_000_000.0


def fp(pid: int, exe: str, age: float = 10.0, name: str | None = None, ram: float = 100.0, **kw) -> dict:
    d = {"pid": pid, "name": name if name is not None else exe.replace("/", "\\").split("\\")[-1],
         "exe": exe, "create_time": NOW - age, "ram_mb": ram}
    d.update(kw)
    return d


STEAM = r"C:\Program Files (x86)\Steam\steamapps\common"


# ----------------------------------------------------------------------------------------- pure tests

def test_pure() -> None:
    section("1. scan_once with fake process lists")
    elden = fp(10, STEAM + r"\ELDEN RING\Game\eldenring.exe", ram=900)
    other = fp(11, r"C:\Program Files\Mozilla Firefox\firefox.exe")
    res = scan_once(set(), DIRS, [], NOW, 2.0, [elden, other])
    check("new game reported", len(res) == 1 and isinstance(res[0], GameStart), str(res))
    if res:
        g = res[0]
        check("fields: name/title/pid/create_time/exe/ram_mb",
              (g.name, g.title, g.pid, g.create_time, g.exe, g.ram_mb)
              == ("eldenring.exe", "ELDEN RING", 10, NOW - 10.0, elden["exe"], 900.0), str(g))

    key = install_of(elden["exe"], DIRS)[0]
    check("baseline game not reported", scan_once({key}, DIRS, [], NOW, 2.0, [elden]) == [])
    check("baseline_keys() picks it up", baseline_keys(DIRS, [], None, [elden, other]) == {key})
    check("baseline_keys(before=) excludes later processes",
          baseline_keys(DIRS, [], NOW - 20.0, [elden]) == set() and baseline_keys(DIRS, [], NOW - 5.0, [elden])
          == {key})

    wp = fp(12, STEAM + r"\wallpaper_engine\wallpaper64.exe")
    wp2 = fp(13, STEAM + r"\Other\Wallpaper32.EXE")
    check("excluded names not reported (case-insensitive, .exe stripped)",
          scan_once(set(), DIRS, ["wallpaper64.exe", "WALLPAPER32"], NOW, 2.0, [wp, wp2]) == [])

    check("non-game dir not reported", scan_once(set(), DIRS, [], NOW, 2.0, [
        other, fp(14, r"C:\Games\MyGame\game.exe"), fp(15, r"C:\steamapps_backup\x\y.exe")]) == [])

    a = fp(20, STEAM + r"\Cyberpunk 2077\bin\x64\Cyberpunk2077.exe", age=8, ram=3000)
    b = fp(21, STEAM + r"\Cyberpunk 2077\REDprelauncher.exe", age=9, ram=50)
    res = scan_once(set(), DIRS, [], NOW, 2.0, [a, b])
    check("two exes of the same install -> one alert", len(res) == 1, str(res))
    if res:
        check("... earliest process represents it, RAM summed",
              res[0].pid == 21 and res[0].title == "Cyberpunk 2077" and res[0].ram_mb == 3050.0, str(res[0]))

    y = fp(30, STEAM + r"\Hades\Hades.exe", age=0.5)
    pend: list = []
    check("too young -> not yet", scan_once(set(), DIRS, [], NOW, 2.0, [y], pending=pend) == [])
    check("... young key reported via pending", pend == [install_of(y["exe"], DIRS)[0]], str(pend))
    later = scan_once(set(), DIRS, [], NOW + 3.0, 2.0, [y])
    check("... reported on a later scan", [g.pid for g in later] == [30], str(later))
    mixed = scan_once(set(), DIRS, [], NOW, 2.0, [y, fp(31, STEAM + r"\Hades\x64\Hades2.exe", age=5)])
    check("young + old exe of same install -> one alert now (old one)", [g.pid for g in mixed] == [31], str(mixed))

    up = fp(32, r"D:\SteamLibrary\STEAMAPPS\COMMON\Portal 2\portal2.exe")
    res = scan_once(set(), ["SteamApps"], [], NOW, 2.0, [up])
    check("case-insensitive game dirs, title keeps original case",
          [g.title for g in res] == ["Portal 2"], str(res))
    res = scan_once(set(), ["/steamapps/", "", "  "], [], NOW, 2.0, [up])
    check("slashes stripped, blank dirs ignored", len(res) == 1, str(res))
    check("no game dirs -> nothing", scan_once(set(), [], [], NOW, 2.0, [up]) == [])

    check("dead process (alive False) not reported",
          scan_once(set(), DIRS, [], NOW, 2.0, [fp(40, STEAM + r"\Dead\dead.exe", alive=False)]) == [])
    check("session_ok filter applied",
          scan_once(set(), DIRS, [], NOW, 2.0, [elden], session_ok=lambda pid: pid != 10) == [])
    check("exe None / create_time None skipped", scan_once(set(), DIRS, [], NOW, 2.0, [
        {"pid": 41, "name": "x.exe", "exe": None, "create_time": NOW - 9},
        {"pid": 42, "name": "y.exe", "exe": STEAM + r"\Y\y.exe", "create_time": None}]) == [])
    check("garbage entries never raise", scan_once(set(), DIRS, [], NOW, 2.0, [
        {}, {"pid": None, "exe": STEAM + r"\Z\z.exe"}, {"pid": 5, "exe": 123, "create_time": "x"}]) == [])

    epic = r"C:\Program Files\Epic Games"
    launchers = [fp(50, epic + r"\Launcher\Portal\Binaries\Win64\EpicGamesLauncher.exe"),
                 fp(51, epic + r"\Launcher\Engine\Binaries\Win64\EpicWebHelper.exe"),
                 fp(52, r"C:\Riot Games\Riot Client\RiotClientServices.exe"),
                 fp(53, r"C:\Program Files (x86)\Battle.net\Battle.net.exe"),
                 fp(54, STEAM + r"\Steamworks Shared\_CommonRedist\DirectX\Jun2010\DXSETUP.exe"),
                 fp(55, STEAM + r"\SomeGame\_CommonRedist\vcredist\2019\VC_redist.x64.exe")]
    check("launchers / redist installers never alert", scan_once(set(), DIRS, [], NOW, 2.0, launchers) == [])
    fort = fp(56, epic + r"\Fortnite\FortniteGame\Binaries\Win64\FortniteClient-Win64-Shipping.exe")
    res = scan_once(set(), DIRS, [], NOW, 2.0, launchers + [fort])
    check("game launched from Epic alerts with its folder title", [g.title for g in res] == ["Fortnite"], str(res))

    gog = r"C:\Program Files (x86)\GOG Galaxy\Games"
    res = scan_once(set(), DIRS, [], NOW, 2.0, [fp(60, gog + r"\Witcher 3\bin\x64\witcher3.exe"),
                                                  fp(61, gog + r"\Cyberpunk\bin\x64\cp.exe")])
    check("GOG 'Games' container: one alert per game folder", sorted(g.title for g in res)
          == ["Cyberpunk", "Witcher 3"], str(res))
    res = scan_once(set(), ["MyGames"], [], NOW, 2.0, [fp(62, r"D:\MyGames\tetris.exe")])
    check("exe directly in the game dir -> exe stem title", [g.title for g in res] == ["tetris"], str(res))
    res = scan_once(set(), DIRS, [], NOW, 2.0, [fp(63, r"C:\XboxGames\Halo Infinite\Content\HaloInfinite.exe")])
    check("Xbox install folder title", [g.title for g in res] == ["Halo Infinite"], str(res))

    res = scan_once(set(), DIRS, [], NOW, 2.0, [fp(71, STEAM + r"\B\b.exe", age=3), fp(70, STEAM + r"\A\a.exe", age=6)])
    check("several games -> sorted by create_time", [g.title for g in res] == ["A", "B"], str(res))

    # arm_time: a game whose earliest process started at or before the arm moment is never new, even when the
    # baseline missed it
    pre = fp(80, STEAM + r"\Pre\pre.exe", age=30)
    res = scan_once(set(), DIRS, [], NOW, 2.0, [pre], arm_time=NOW - 20)
    check("arm_time: a game started before the arm moment is not reported", res == [], str(res))
    res = scan_once(set(), DIRS, [], NOW, 2.0, [pre, fp(81, STEAM + r"\Pre\bin\pre_x64.exe", age=5)], arm_time=NOW - 20)
    check("arm_time: a new process of an install that ran before arm -> still not reported", res == [], str(res))
    res = scan_once(set(), DIRS, [], NOW, 2.0, [fp(82, STEAM + r"\Post\post.exe", age=10)], arm_time=NOW - 20)
    check("arm_time: a game started after the arm moment is reported", [g.title for g in res] == ["Post"], str(res))
    res = scan_once(set(), DIRS, [], NOW, 2.0, [fp(83, STEAM + r"\Edge\edge.exe", age=20)], arm_time=NOW - 20)
    check("arm_time: started exactly at the arm moment counts as before (like the baseline)", res == [], str(res))


def test_failed_snapshot() -> None:
    section("1b. a failed or empty first snapshot never becomes the baseline")
    real = game_watch.take_snapshot
    feed: list = []
    try:
        game_watch.take_snapshot = lambda: feed.pop(0) if feed else None  # type: ignore[assignment]
        alerts: list[GameStart] = []
        w = GameWatcher(DIRS, on_game=alerts.append, min_age_s=0.0, min_ram_mb=0.0)
        w._session_ok = lambda pid: True
        w.arm()
        arm = w._arm_time
        running = fp(90, STEAM + r"\Running\running.exe")
        running["create_time"] = arm - 60.0              # the user was already playing when the engine started
        feed[:] = [None, []]
        w._tick()
        w._tick()
        check("failed / empty snapshot: no baseline taken, no pass counted", w._seen is None and w.scans == 0,
              f"seen={w._seen} scans={w.scans}")
        feed[:] = [[running]]
        w._tick()
        check("first good snapshot: the running game is baseline, not new", alerts == [] and w._seen is not None
              and install_of(running["exe"], DIRS)[0] in w._seen, f"{alerts} {w._seen}")
        # a partial first snapshot (the game missing) still cannot make it new: its create_time is before arm
        w.arm()
        arm = w._arm_time
        running["create_time"] = arm - 60.0
        feed[:] = [[fp(91, r"C:\Windows\explorer.exe")], [running]]
        w._tick()
        w._tick()
        check("partial first snapshot: a game started before arm is still not reported", alerts == [],
              str([g.title for g in alerts]))
        new = fp(92, STEAM + r"\NewGame\new.exe")
        new["create_time"] = arm + 0.001
        time.sleep(0.01)
        feed[:] = [[running, new]]
        w._tick()
        check("...while a game started after arm is", [g.title for g in alerts] == ["NewGame"],
              str([g.title for g in alerts]))
    finally:
        game_watch.take_snapshot = real  # type: ignore[assignment]
    check("snapshot() keeps returning a list when the enumeration fails",
          isinstance(game_watch.snapshot(), list))


def test_live_settings() -> None:
    section("1c. game folders and the 'not a game' list are read live on every pass")
    real = game_watch.take_snapshot
    procs: list = []
    try:
        game_watch.take_snapshot = lambda: [dict(p) for p in procs]  # type: ignore[assignment]
        cfg: dict = {"game_dirs": ["steamapps"], "game_exclude": []}
        alerts: list[GameStart] = []
        w = GameWatcher(lambda: cfg["game_dirs"], lambda: cfg["game_exclude"], on_game=alerts.append,
                        min_age_s=0.0, min_ram_mb=0.0)
        w._session_ok = lambda pid: True
        check("providers: game_dirs / game_exclude read through the callables",
              w.game_dirs == ["steamapps"] and w.game_exclude == frozenset())
        procs[:] = [fp(1, r"C:\Windows\explorer.exe")]
        w.arm()
        arm = w._arm_time
        w._tick()                                            # baseline
        tool = fp(2, STEAM + r"\ModTool\modtool.exe")
        tool["create_time"] = arm + 0.001
        cfg["game_exclude"] = ["ModTool.exe"]                # the user marks it "not a game" while serving
        time.sleep(0.01)
        procs.append(tool)
        w._tick()
        check("an exe added to game_exclude after start is not reported", alerts == [],
              str([g.title for g in alerts]))
        other = fp(3, r"D:\MyGames\Quake\quake.exe")
        other["create_time"] = arm + 0.002
        procs.append(other)
        w._tick()
        check("a game in a folder not (yet) configured is not reported", alerts == [], str([g.title for g in alerts]))
        cfg["game_dirs"] = ["steamapps", "MyGames"]          # the user adds a game folder while serving
        w._tick()
        check("a game folder added after start applies from the next pass", [g.title for g in alerts] == ["Quake"],
              str([g.title for g in alerts]))
        cfg["game_dirs"] = None
        check("a broken provider value reads as empty", w.game_dirs == [])
        w2 = GameWatcher(lambda: 1 / 0, lambda: 1 / 0)
        check("a raising provider reads as empty", w2.game_dirs == [] and w2.game_exclude == frozenset())
        check("plain lists still work", GameWatcher(["a", "", " "], ["X.exe"]).game_dirs == ["a"]
              and GameWatcher(["a"], ["X.exe"]).game_exclude == frozenset({"x"}))
    finally:
        game_watch.take_snapshot = real  # type: ignore[assignment]


def test_ram_floor() -> None:
    section("1d. RAM floor: a small exe in a game folder waits, then is reported as 'small'")
    tool = fp(1, STEAM + r"\ModTool\modtool.exe", age=5, ram=120)
    pend: list = []
    res = scan_once(set(), DIRS, [], NOW, 2.0, [tool], pending=pend, min_ram_mb=400, qualify_s=30)
    check("below the floor within the wait: not reported, still pending", res == [] and len(pend) == 1, str(res))
    game = fp(2, STEAM + r"\Hades\Hades.exe", age=5, ram=900)
    res = scan_once(set(), DIRS, [], NOW, 2.0, [game], min_ram_mb=400, qualify_s=30)
    check("at or above the floor: reported at once, not small", [(g.title, g.small) for g in res] == [("Hades", False)],
          str(res))
    parts = [fp(3, STEAM + r"\Two\a.exe", age=5, ram=250), fp(4, STEAM + r"\Two\b.exe", age=4, ram=200)]
    res = scan_once(set(), DIRS, [], NOW, 2.0, parts, min_ram_mb=400, qualify_s=30)
    check("the floor is the install's summed RAM", [(g.title, g.small) for g in res] == [("Two", False)], str(res))
    old_tool = fp(5, STEAM + r"\ModTool\modtool.exe", age=32.5, ram=120)
    res = scan_once(set(), DIRS, [], NOW, 2.0, [old_tool], min_ram_mb=400, qualify_s=30)
    check("still below the floor after min_age + the wait: reported with small=True",
          [(g.title, g.small, g.ram_mb) for g in res] == [("ModTool", True, 120.0)], str(res))
    res = scan_once(set(), DIRS, [], NOW, 2.0, [tool])
    check("no floor given (pure default): reported as before", [g.small for g in res] == [False], str(res))
    w = GameWatcher(DIRS)
    check("the watcher uses the module floor and wait by default",
          w.min_ram_mb == game_watch.GAME_MIN_RAM_MB and w.qualify_s == game_watch.QUALIFY_S)
    real = game_watch.take_snapshot
    procs: list = []
    try:
        game_watch.take_snapshot = lambda: [dict(p) for p in procs]  # type: ignore[assignment]
        alerts: list[GameStart] = []
        w = GameWatcher(DIRS, on_game=alerts.append, min_age_s=0.0, min_ram_mb=400.0, qualify_s=30.0)
        w._session_ok = lambda pid: True
        procs[:] = [fp(9, r"C:\Windows\explorer.exe")]
        w.arm()
        w._tick()
        loading = fp(10, STEAM + r"\Slow\slow.exe", ram=150)
        loading["create_time"] = w._arm_time + 0.001
        time.sleep(0.01)
        procs.append(loading)
        w._tick()
        check("watcher: a game still small is not reported yet", alerts == [], str(alerts))
        loading["ram_mb"] = 2500
        w._tick()
        check("watcher: reported once it holds the floor", [(g.title, g.small) for g in alerts] == [("Slow", False)],
              str(alerts))
        # a launcher that stays small past the wait is reported small (ask), then grows: reported again, not small,
        # and it is not claimed while small (the memory check can still act on it)
        alerts.clear()
        w2 = GameWatcher(DIRS, on_game=alerts.append, min_age_s=0.0, min_ram_mb=400.0, qualify_s=0.0)
        w2._session_ok = lambda pid: True
        procs[:] = [fp(9, r"C:\Windows\explorer.exe")]
        w2.arm()
        w2._tick()
        lnch = fp(11, STEAM + r"\Grow\launcher.exe", ram=150)
        lnch["create_time"] = w2._arm_time + 0.001
        time.sleep(0.01)
        procs.append(lnch)
        w2._tick()
        w2._tick()
        check("watcher: a launcher still small is reported once, small",
              [(g.title, g.small) for g in alerts] == [("Grow", True)], str(alerts))
        check("watcher: a small report does not claim the install", not any(w2.game_key_claimed(k) for k in
              [game_watch.install_of(lnch["exe"], DIRS)[0]]))
        lnch["ram_mb"] = 20000
        w2._tick()
        w2._tick()
        check("watcher: the same install grown past the floor is reported again, not small, once",
              [(g.title, g.small) for g in alerts] == [("Grow", True), ("Grow", False)], str(alerts))
    finally:
        game_watch.take_snapshot = real  # type: ignore[assignment]


def test_seen_running() -> None:
    section("1f. seen_running(): is the alert's game / app still there? (last pass only, no scan)")
    real = game_watch.take_snapshot
    procs: list = []
    calls: list[int] = []
    try:
        game_watch.take_snapshot = lambda: calls.append(1) or [dict(p) for p in procs]  # type: ignore[assignment]
        w = GameWatcher(DIRS, min_age_s=0.0, min_ram_mb=0.0)
        w._session_ok = lambda pid: True
        g = GameStart(name="hades.exe", title="Hades", pid=10, create_time=NOW - 10, exe=STEAM + r"\Hades\Hades.exe",
                      ram_mb=900.0)
        check("no pass yet -> unknown", w.seen_running(g) is None)
        procs[:] = [fp(10, g.exe)]
        w.arm()
        w._tick()
        n = len(calls)
        check("its own process alive -> running", w.seen_running(g) is True)
        check("seen_running takes no snapshot", len(calls) == n)
        procs[:] = [fp(11, STEAM + r"\Hades\x64\Hades2.exe")]
        w._tick()
        check("another process of the same install (a relaunch) -> running", w.seen_running(g) is True)
        procs[:] = [fp(12, r"C:\Windows\explorer.exe"), fp(10, r"C:\Other\reused.exe", age=1)]
        w._tick()
        check("gone (its pid reused by another start) -> not running", w.seen_running(g) is False)
        rep = types.SimpleNamespace(pid=700, create_time=NOW - 50, exe=r"C:\B\blender.exe",
                                    members=frozenset({(700, NOW - 50), (701, NOW - 49)}))
        procs[:] = [fp(12, r"C:\Windows\explorer.exe"), {"pid": 701, "name": "b.exe", "exe": r"C:\B\b.exe",
                                                          "create_time": NOW - 49}]
        w._tick()
        check("memory report: a recorded member alive -> running", w.seen_running(rep) is True)
        procs[:] = [fp(12, r"C:\Windows\explorer.exe")]
        w._tick()
        check("memory report: none left -> not running", w.seen_running(rep) is False)
        check("nothing to check -> unknown", w.seen_running(types.SimpleNamespace(title="x")) is None)
        check("a stale pass -> unknown", w.seen_running(g, max_age_s=-1.0) is None)
    finally:
        game_watch.take_snapshot = real  # type: ignore[assignment]


def test_exclude_helpers() -> None:
    section("1e. exclude_add / exclude_remove (the 'not a game' list)")
    cfg = {"game_dirs": ["steamapps"], "game_exclude": ["Wallpaper64.exe"]}
    out = game_watch.exclude_add(cfg, "ModTool.exe")
    check("add: a copy with the name appended", out["game_exclude"] == ["Wallpaper64.exe", "ModTool.exe"]
          and out["game_dirs"] == ["steamapps"], str(out))
    check("add: the input config is not changed", cfg["game_exclude"] == ["Wallpaper64.exe"], str(cfg))
    check("add: a path is cut to its file name",
          game_watch.exclude_add({}, STEAM + r"\ModTool\ModTool.exe")["game_exclude"] == ["ModTool.exe"])
    check("add: the same name in another spelling is not added twice",
          game_watch.exclude_add(cfg, "WALLPAPER64")["game_exclude"] == ["Wallpaper64.exe"])
    check("add: blank / None changes nothing",
          game_watch.exclude_add(cfg, "  ")["game_exclude"] == ["Wallpaper64.exe"]
          and game_watch.exclude_add(cfg, None)["game_exclude"] == ["Wallpaper64.exe"])  # type: ignore[arg-type]
    check("add: a missing / broken list starts a new one",
          game_watch.exclude_add({"game_exclude": "x"}, "a.exe")["game_exclude"] == ["a.exe"]
          and game_watch.exclude_add({}, "a.exe")["game_exclude"] == ["a.exe"])
    out = game_watch.exclude_remove({"game_exclude": ["ModTool.exe", "Other.exe", "MODTOOL"]}, "modtool")
    check("remove: every spelling of the name goes, the rest stays", out["game_exclude"] == ["Other.exe"], str(out))
    check("remove: a name not listed changes nothing",
          game_watch.exclude_remove(cfg, "nope.exe")["game_exclude"] == ["Wallpaper64.exe"])
    check("remove: blank changes nothing", game_watch.exclude_remove(cfg, "")["game_exclude"] == ["Wallpaper64.exe"])
    added = game_watch.exclude_add(cfg, "ModTool.exe")
    res = scan_once(set(), DIRS, added["game_exclude"], NOW, 2.0, [fp(1, STEAM + r"\ModTool\modtool.exe")])
    check("an added name is honoured by the scan", res == [], str(res))


# ----------------------------------------------------------------------------------------- dummy processes

def game_exe(game: str, exe_name: str) -> str:
    """Copy of the venv redirector at <tmp>\\<GAME_FOLDER>\\common\\<game>\\<exe_name> (+ pyvenv.cfg next to it)."""
    d = TMP / GAME_FOLDER / "common" / game
    exe = d / exe_name
    if not exe.exists():
        d.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(VENV / "pyvenv.cfg", d / "pyvenv.cfg")
        shutil.copyfile(VENV / "Scripts" / "python.exe", exe)
    return str(exe)


def sleep_script() -> str:
    s = TMP / "sleep.py"
    if not s.exists():
        s.write_text("import sys, time\ntime.sleep(float(sys.argv[2]))\n", encoding="utf-8")
    return str(s)


SPAWNED: list[subprocess.Popen] = []


def spawn(game: str, exe_name: str, seconds: float = 60.0) -> subprocess.Popen:
    p = subprocess.Popen([game_exe(game, exe_name), sleep_script(), MARKER, str(seconds)], cwd=str(TMP),
                         stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                         creationflags=CREATE_NO_WINDOW)
    SPAWNED.append(p)
    return p


def ours() -> list[psutil.Process]:
    """Processes started by this run: our Popen pids (+ their descendants) and anything carrying MARKER."""
    me = os.getpid()
    out: dict[int, psutil.Process] = {}
    for p in psutil.process_iter(["cmdline", "exe"], ad_value=None):
        if p.pid == me:
            continue
        cl = p.info.get("cmdline") or []
        exe = str(p.info.get("exe") or "")
        if any(MARKER in str(c) for c in cl) or MARKER in exe:
            out[p.pid] = p
    return list(out.values())


def kill_ours() -> int:
    procs = ours()
    for p in procs:
        try:
            p.kill()
        except psutil.Error:
            pass
    psutil.wait_procs(procs, timeout=5)
    return len(procs)


def wait_for(cond, timeout: float, step: float = 0.05) -> bool:
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if cond():
            return True
        time.sleep(step)
    return bool(cond())


# ----------------------------------------------------------------------------------------- thread tests

def test_thread_lifecycle() -> None:
    section("2. thread lifecycle (no processes)")
    w = GameWatcher([TEST_DIR], interval_s=0.2, min_age_s=0.5)
    w.start()
    t1 = w._thread
    w.start()
    check("start(): daemon thread named 'game-watch', idempotent",
          t1 is not None and t1.is_alive() and t1.daemon and t1.name == "game-watch" and w._thread is t1)
    time.sleep(0.6)
    check("disarmed: no scanning", w.scans == 0, f"scans={w.scans}")
    w.arm()
    check("armed scans", wait_for(lambda: w.scans >= 2, 3.0), f"scans={w.scans}")
    check("armed property", w.armed)
    w.disarm()
    time.sleep(0.3)
    n = w.scans
    time.sleep(0.8)
    check("disarm stops scanning", w.scans == n and not w.armed, f"{n} -> {w.scans}")
    t = time.monotonic()
    w.stop()
    el = time.monotonic() - t
    check("stop() joins within 2 s", not t1.is_alive() and el < 2.0, f"{el:.2f}s")
    w.stop()
    check("stop() idempotent", True)
    w2 = GameWatcher([TEST_DIR], interval_s=5.0)
    w2.start()
    w2.arm()
    time.sleep(0.3)
    t = time.monotonic()
    w2.stop()
    check("stop() interrupts a long armed interval promptly", time.monotonic() - t < 1.0 and not w2._thread.is_alive())
    w3 = GameWatcher([TEST_DIR])
    w3.stop()
    check("stop() before start() is harmless", True)


def test_real_thread() -> None:
    section("3. real thread with dummy game processes")
    alerts: list[GameStart] = []
    cb_threads: list[str] = []
    lock = threading.Lock()

    def on_game(g: GameStart) -> None:
        with lock:
            alerts.append(g)
            cb_threads.append(threading.current_thread().name)

    pre = spawn("PreGame", "pregame.exe")
    try:
        pre_ps = psutil.Process(pre.pid)
        check("dummy game runs from the test game folder", MARKER in pre_ps.exe(), pre_ps.exe())
        import config_store
        real_names = sorted(set(DIRS) | set(config_store.DEFAULTS.get("game_dirs") or []))
        check("the dummy is no game for the real library folder names (an installed, serving app ignores it)",
              install_of(pre_ps.exe(), real_names) is None and install_of(pre_ps.exe(), [TEST_DIR]) is not None,
              pre_ps.exe())
    except psutil.Error as exc:
        check("dummy game runs from the test game folder", False, repr(exc))
    time.sleep(1.0)
    # min_ram_mb=0: the dummies are tiny interpreters; the RAM floor has its own checks in section 1d
    w = GameWatcher([TEST_DIR], game_exclude=["excluded.exe"], interval_s=0.4, on_game=on_game, min_age_s=1.5,
                    min_ram_mb=0.0)
    w.start()
    w.arm()
    time.sleep(0.2)
    t0 = time.monotonic()
    spawn("FakeGame", "fakegame.exe")
    time.sleep(0.3)
    spawn("FakeGame", "fakegame_helper.exe")           # same install: must not alert twice
    spawn("Updater", "updater.exe", seconds=0.1)        # short-lived: exits before min_age
    spawn("Excluded", "excluded.exe")                   # excluded name
    got = wait_for(lambda: len(alerts) >= 1, 8.0)
    el = time.monotonic() - t0
    time.sleep(2.5)                                     # give it time to (wrongly) report more
    titles = [g.title for g in alerts]
    check("exactly one GameStart, title 'FakeGame'", got and titles == ["FakeGame"], f"{titles}")
    check("alert within a few seconds", got and el < 5.0, f"{el:.2f}s")
    if alerts:
        g = alerts[0]
        check("GameStart fields are real", g.name.lower() in ("fakegame.exe", "fakegame_helper.exe")
              and psutil.pid_exists(g.pid) and MARKER in g.exe and g.ram_mb > 0 and g.create_time > 0, str(g))
    check("on_game ran on the 'game-watch' thread", cb_threads[:1] == ["game-watch"], str(cb_threads))
    check("pre-arm game never alerts", "PreGame" not in titles)
    check("short-lived updater never alerts", "Updater" not in titles)
    check("excluded exe never alerts", "Excluded" not in titles)
    check("scan cost recorded", w.last_scan_ms is not None and w.last_scan_ms < 200, f"{w.last_scan_ms}")

    w.disarm()
    alerts.clear()
    spawn("LaterGame", "latergame.exe")
    time.sleep(2.5)
    check("disarmed: a new game does not alert", alerts == [], str(alerts))
    w.arm()                                             # LaterGame is running now -> baseline
    time.sleep(2.5)
    check("re-arm: games already running are baseline", alerts == [], str(alerts))

    def boom(g: GameStart) -> None:
        alerts.append(g)
        raise RuntimeError("callback failure (expected in test)")
    w.on_game = boom
    spawn("CrashCb", "crashcb.exe")
    got = wait_for(lambda: len(alerts) >= 1, 8.0)
    spawn("AfterCrash", "aftercrash.exe")
    got2 = wait_for(lambda: len(alerts) >= 2, 8.0)
    check("raising on_game is logged, thread keeps running",
          got and got2 and w._thread.is_alive() and [g.title for g in alerts] == ["CrashCb", "AfterCrash"],
          str([g.title for g in alerts]))
    t = time.monotonic()
    w.stop()
    check("stop() joins within 2 s", not w._thread.is_alive() and time.monotonic() - t < 2.0)


def test_real_scan_cost() -> None:
    section("4. scan cost on this PC")
    game_watch.snapshot()                               # warm psutil's per-process cache, like the thread does
    ok = game_watch.current_session_filter()
    ts = []
    for _ in range(10):
        t = time.perf_counter()
        scan_once(set(), DIRS, [], time.time(), 2.0, session_ok=ok)
        ts.append((time.perf_counter() - t) * 1000)
    ts.sort()
    med = ts[len(ts) // 2]
    print(f"  scan_once (real, warm): median {med:.1f} ms, max {ts[-1]:.1f} ms, {len(psutil.pids())} processes")
    check("typical scan < 60 ms", med < 60.0, f"{med:.1f} ms")


def main() -> int:
    logging.basicConfig(level=logging.WARNING, format="  log %(levelname)s %(message)s")
    try:
        for fn in (test_pure, test_failed_snapshot, test_live_settings, test_ram_floor, test_seen_running, test_exclude_helpers,
                   test_thread_lifecycle, test_real_thread, test_real_scan_cost):
            try:
                fn()
            except Exception:
                traceback.print_exc()
                check(f"{fn.__name__} raised", False, "exception")
    finally:
        left = kill_ours()
        time.sleep(0.2)
        check("no dummy processes left behind", not ours(), f"killed {left} at exit")
        shutil.rmtree(TMP, ignore_errors=True)
    passed = sum(1 for _, ok, _ in RESULTS if ok)
    failed = [n for n, ok, _ in RESULTS if not ok]
    print(f"\nRESULT: {passed} passed, {len(failed)} failed")
    for n in failed:
        print(f"  FAILED: {n}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
