"""Golden data for crates/core/src/detector.rs: build_apps over hand-made and seeded random process graphs, and the
path helpers (game_dir_match, game_install_key, under_dir). Synthetic data only: no process is read or touched."""
from __future__ import annotations

import os
import random

NAME = "detector"
MB = 1024 * 1024
CWD = "C:\\cwd"

GAME_DIRS = ["steamapps", "Epic Games", "Riot Games", " ", "", "/XboxGames/"]
EXES = [
    None, "",
    "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
    "C:\\Program Files (x86)\\Steam\\steam.exe",
    "C:\\Program Files (x86)\\Steam\\bin\\cef\\cef.win7x64\\steamwebhelper.exe",
    "D:\\SteamLibrary\\steamapps\\common\\Elden Ring\\Game\\eldenring.exe",
    "D:\\SteamLibrary\\steamapps\\common\\Elden Ring\\crash.exe",
    "D:\\SteamLibrary\\steamapps\\common\\game.exe",
    "D:\\SteamLibrary\\steamapps\\other.exe",
    "C:\\Program Files\\Epic Games\\Launcher\\Portal\\Binaries\\EpicGamesLauncher.exe",
    "C:\\Program Files\\Epic Games\\Launcher\\Engine\\EpicWebHelper.exe",
    "C:\\Program Files\\Epic Games\\Fortnite\\FortniteClient.exe",
    "C:\\Windows\\System32\\svchost.exe",
    "C:\\Windows\\explorer.exe",
    "C:\\WINDOWS\\system32\\notepad.exe",
    "C:\\Users\\me\\AppData\\Local\\Discord\\app-1.0\\Discord.exe",
    "C:\\Users\\me\\AppData\\Local\\Discord\\app-1.0\\modules\\helper.exe",
    "C:\\strata\\venv\\Scripts\\python.exe",
    "C:\\strata\\bin\\worker.exe",
    "C:\\Tools\\app.exe",
    "C:\\Tools\\sub\\helper.exe",
    "C:\\a.exe",
    "relative\\tool.exe",
    "C:/Mixed/Slashes/../Path/App.EXE",
    "C:\\Riot Games\\VALORANT\\live\\VALORANT.exe",
    "C:\\XboxGames\\Halo\\Content\\halo.exe",
    "C:\\Wallpaper\\wallpaper64.exe",
]
NAMES = ["chrome.exe", "Chrome.EXE", "steam.exe", "steamwebhelper.exe", "eldenring.exe", "crash.exe", "explorer.exe",
         "svchost.exe", "code.exe", "Code.exe", "cmd.exe", "python3.12.exe", "Discord.exe", "helper.exe", "app.exe",
         "notepad.exe", "worker.exe", "EpicGamesLauncher.exe", "wallpaper64.exe", "brave.exe", "System", "game"]


def _proc(pid, name, exe, ppid, ct, rss_mb, cmd=None):
    return {"pid": pid, "name": name, "exe": exe, "ppid": ppid, "ct": ct, "rss": int(rss_mb * MB), "cmd": cmd}


def _ctx(**kw):
    base = {"self": None, "extra": [], "released": [], "whitelist": [], "strata_dir": "", "system_root": "C:\\Windows",
            "game_dirs": ["steamapps", "Epic Games"], "game_exclude": ["wallpaper64"], "windows": {}, "vram": None,
            "cap": None, "foreign": []}
    base.update(kw)
    return base


def _hand_cases():
    P = _proc
    cases = []
    # a plain windowed app, a background hog, small noise
    cases.append(([P(10, "chrome.exe", EXES[2], 1, 100.0, 300), P(11, "chrome.exe", EXES[2], 10, 101.0, 400),
                   P(20, "app.exe", EXES[19], 1, 100.0, 1500), P(30, "a.exe", EXES[21], 1, 100.0, 10)],
                  _ctx(windows={"10": [7]})))
    # self, its ancestors and descendants; released child
    cases.append(([P(1, "explorer.exe", EXES[13], None, 1.0, 200), P(5, "app.exe", EXES[19], 1, 5.0, 2000),
                   P(6, "worker.exe", EXES[18], 5, 6.0, 2000), P(7, "helper.exe", EXES[20], 5, 7.0, 3000),
                   P(8, "notepad.exe", EXES[19], 7, 8.0, 3000)],
                  _ctx(self=5, released=[[7, 7.0]])))
    # Strata engine by cmdline and by folder; tree-protected terminal with children
    cases.append(([P(40, "python.exe", EXES[17], 1, 1.0, 5000, ["python", "C:\\strata\\serve\\server.py"]),
                   P(41, "worker.exe", EXES[18], 40, 2.0, 2000), P(42, "worker.exe", EXES[18], 1, 2.0, 2000),
                   P(50, "cmd.exe", "C:\\Windows\\System32\\cmd.exe", 1, 1.0, 5),
                   P(51, "app.exe", EXES[19], 50, 2.0, 3000), P(60, "brave.exe", EXES[19], 1, 1.0, 3000)],
                  _ctx(strata_dir="C:\\strata", whitelist=["brave"])))
    # games: Steam launching a game, helpers folding, game_exclude, epic helper folding
    cases.append(([P(70, "steam.exe", EXES[3], 1, 1.0, 400), P(71, "steamwebhelper.exe", EXES[4], 70, 2.0, 900),
                   P(72, "eldenring.exe", EXES[5], 70, 3.0, 8000), P(73, "crash.exe", EXES[6], 72, 4.0, 20),
                   P(80, "EpicGamesLauncher.exe", EXES[9], 1, 1.0, 600), P(81, "helper.exe", EXES[10], 80, 2.0, 700),
                   P(82, "game.exe", EXES[11], 80, 3.0, 4000), P(90, "wallpaper64.exe", EXES[26], 1, 1.0, 1200)],
                  _ctx(windows={"70": [1], "72": [2]}, vram={"72": 6000.0, "71": 300.0, "82": 250.0}, cap=5000.0)))
    # foreign session, unknown exe, no create time, pid reuse (parent newer than child), cycle
    cases.append(([P(100, "app.exe", EXES[19], 1, 1.0, 2000), P(101, "app.exe", None, 1, 1.0, 2000),
                   P(102, "app.exe", EXES[19], 1, None, 2000), P(103, "notepad.exe", EXES[19], 104, 1.0, 2000),
                   P(104, "chrome.exe", EXES[2], 1, 9.0, 2000), P(105, "chrome.exe", EXES[2], 106, 1.0, 1500),
                   P(106, "chrome.exe", EXES[2], 105, 1.0, 1500), P(107, "app.exe", EXES[19], 107, 1.0, 1200)],
                  _ctx(foreign=[100], extra=[999])))
    return cases


def _random_cases(n, seed):
    rnd = random.Random(seed)
    out = []
    for _ in range(n):
        k = rnd.randint(3, 40)
        pids = rnd.sample(range(1, 200), k)
        procs = []
        for pid in pids:
            par = rnd.choice(pids + [None, 0, 500]) if rnd.random() < 0.85 else None
            ct = None if rnd.random() < 0.05 else float(rnd.randint(0, 30))
            name = rnd.choice(NAMES)
            exe = rnd.choice(EXES)
            cmd = ["python", "C:\\strata\\serve\\server.py"] if rnd.random() < 0.03 else None
            procs.append(_proc(pid, name, exe, par, ct, rnd.choice([0, 5, 60, 300, 900, 1500, 4000]) + rnd.random(),
                               cmd))
        wins = {str(p): [p * 10 + j for j in range(rnd.randint(1, 2))] for p in rnd.sample(pids, k // 3)}
        vram = None if rnd.random() < 0.3 else {str(p): float(rnd.choice([10, 150, 400, 3000])) for p in
                                                 rnd.sample(pids, k // 4)}
        ctx = _ctx(self=rnd.choice(pids + [None, 777]), extra=rnd.sample(pids, rnd.randint(0, 2)),
                   whitelist=rnd.sample(["chrome", "brave", "discord", "steam"], rnd.randint(0, 2)),
                   strata_dir=rnd.choice(["", "C:\\strata", "C:\\strata\\", "strata"]),
                   game_dirs=rnd.sample(GAME_DIRS, rnd.randint(0, 4)), windows=wins, vram=vram,
                   cap=rnd.choice([None, 2000.0]), foreign=rnd.sample(pids, rnd.randint(0, 2)),
                   min_ram=None)
        if ctx["self"] in pids and rnd.random() < 0.5:
            kids = [p["pid"] for p in procs if p["ppid"] == ctx["self"] and p["ct"] is not None]
            ctx["released"] = [[c, next(p["ct"] for p in procs if p["pid"] == c)] for c in kids[:1]]
        ctx.pop("min_ram")
        out.append((procs, ctx))
    return out


def _run(det, procs, c):
    infos = {p["pid"]: det.ProcInfo(pid=p["pid"], name=p["name"], exe=p["exe"], ppid=p["ppid"], create_time=p["ct"],
                                    rss=p["rss"], cmdline=p["cmd"]) for p in procs}
    foreign = set(c["foreign"])
    ctx = det.GraphContext(
        self_pid=c["self"], extra_hard_pids=set(c["extra"]), released={(a, b) for a, b in c["released"]},
        tree_protected=det.TREE_PROTECTED | {det.norm(n) for n in c["whitelist"]},
        strata_dir=c["strata_dir"], system_root=c["system_root"], game_dirs=list(c["game_dirs"]),
        game_exclude=frozenset(det.norm(n) for n in c["game_exclude"]),
        windows={int(k): v for k, v in c["windows"].items()},
        vram_mb=None if c["vram"] is None else {int(k): v for k, v in c["vram"].items()},
        vram_cap_mb=c["cap"], session_ok=lambda pid: pid not in foreign)
    apps = det.build_apps(infos, ctx)
    return [{"pid": a.pid, "category": a.category, "reason": a.reason, "ram_mb": a.ram_mb, "vram_mb": a.vram_mb,
             "preselect": a.preselect, "member_pids": a.member_pids, "hwnds": a.hwnds} for a in apps]


def generate():
    import detector as det

    old = os.getcwd()
    os.makedirs(os.environ["AGENT_START_HOME"], exist_ok=True)
    cases = []
    try:
        # abspath of a relative path reads the working folder; the Rust side is handed the same one
        os.chdir(os.environ["AGENT_START_HOME"])
        cwd = os.getcwd()
        for i, (procs, c) in enumerate(_hand_cases() + _random_cases(250, 20261215)):
            cases.append({"id": i, "procs": procs, "ctx": c, "apps": _run(det, procs, c)})
        helpers = []
        for exe in EXES:
            for dirs in (GAME_DIRS, ["steamapps"], ["Epic Games"], ["XboxGames"], []):
                for d in ("C:\\Program Files", "C:\\strata\\", "C:\\Windows", "D:\\SteamLibrary\\steamapps", "",
                          "relative"):
                    helpers.append({"exe": exe, "dirs": dirs, "dir": d, "match": det.game_dir_match(exe, dirs),
                                    "key": det.game_install_key(exe, dirs), "under": det.under_dir(exe, d)})
    finally:
        os.chdir(old)
    return {"cwd": cwd, "cases": cases, "helpers": helpers}
