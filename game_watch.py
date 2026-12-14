"""Game-start watcher for Agent Start (observe only: this module never kills, closes or signals anything).

While Strata is serving, the app arms a GameWatcher. It notices when the user STARTS a game (an exe under a
configured game dir, e.g. ...\\steamapps\\common\\<Game>\\game.exe) so the UI can offer to turn Strata off and
free its RAM.

  * arm()     -> O(1), safe from the Tk thread. The watcher thread takes the baseline on its next pass: every
                 game install with a process created at or before the arm() moment never alerts.
  * on_game   -> called on the 'game-watch' thread, at most ONCE per game install per arm().
  * disarm()  -> no further alerts; the thread then sleeps without scanning until armed again or stopped.

scan_once() is the pure core (fake process lists in tests); GameWatcher is the thread around it.

A co-scanner (mem_watch.MemWatcher, passed as co_scan=) shares the thread and the ONE process snapshot per pass:
begin(procs, now) -> game check -> decide(now) -> deliver(report) for each. Games reported by either side are kept
in one registry of install keys (claim_game_keys / game_key_claimed), so a game is reported once per session.
"""
from __future__ import annotations

import logging
import os
import threading
import time
from dataclasses import dataclass
from typing import Any, Callable, Iterable, Mapping, Protocol

import psutil

from detector import game_install_key, norm, norm_path, session_id_of

log = logging.getLogger("agent_start")

_MB = 1024.0 * 1024.0
_ITER_ATTRS = ["pid", "name", "exe", "create_time"]
_CT_TOLERANCE_S = 1.0            # (pid, create_time) match: psutil create_time jitter of the same process

# Launchers, store clients and helpers that live inside game dirs but are not "the user started a game".
# (A game they then launch lives in its own install folder and alerts normally.)
LAUNCHER_NAMES: frozenset[str] = frozenset({
    # Epic
    "epicgameslauncher", "epicwebhelper", "epiconlineservices", "epiconlineserviceshost",
    "epiconlineservicesuserhelper", "eosoverlayrenderer-win64-shipping", "eosoverlayrenderer-win32-shipping",
    "unrealcefsubprocess", "crashreportclient",
    # Riot
    "riotclientservices", "riotclientux", "riotclientuxrender", "riotclientcrashhandler",
    # Battle.net
    "battle.net", "battle.net launcher", "battle.net helper", "agent", "blizzardbrowser", "blizzarderror",
    # GOG Galaxy
    "galaxyclient", "galaxyclient helper", "galaxycommunication", "gog galaxy notifications renderer",
    "galaxyclientservice", "galaxyupdater",
    # generic crash reporters / redistributable installers
    "unitycrashhandler64", "unitycrashhandler32", "crashpad_handler", "vc_redist.x64", "vc_redist.x86",
    "vcredist_x64", "vcredist_x86", "dxsetup", "dotnetfx",
    # tools that live in game folders (SteamVR runtime, Unreal editor)
    "vrmonitor", "vrserver", "vrcompositor", "vrdashboard", "vrstartup", "unrealeditor", "unrealeditor-cmd",
})
# Install folders (casefolded) that are never a game; path segments that are never a game.
IGNORED_INSTALLS: frozenset[str] = frozenset({"steamworks shared", "wallpaper_engine", "steamvr"})
IGNORED_SEGMENTS: frozenset[str] = frozenset({"_commonredist"})
# Container folders that game_install_key may stop at (GOG Galaxy\\Games\\<Game>): go one level deeper.
_GENERIC_FOLDERS: frozenset[str] = frozenset({"games", "common"})

# Not everything under a game folder is a game (mod managers, map editors, dedicated servers, a game's own small
# launcher). Before an install is reported, its processes must together hold GAME_MIN_RAM_MB of RAM: a real game
# passes that within seconds of starting (graphics device, engine, first assets), a tool usually never does, and
# turning the engine off only helps something that needs memory. RAM rather than "has a visible window" because
# the watcher already measures it for every candidate on its own thread (no extra system call, none on the Tk
# thread), and because tools have windows too. An install still below it QUALIFY_S after it started is reported
# with small=True: the app then asks instead of turning the engine off.
GAME_MIN_RAM_MB = 400.0
QUALIFY_S = 30.0


@dataclass
class GameStart:
    name: str           # exe file name, e.g. 'eldenring.exe'
    title: str          # install folder name, e.g. 'ELDEN RING' (else exe stem)
    pid: int
    create_time: float
    exe: str
    ram_mb: float       # summed RSS of this install's reportable processes at report time
    small: bool = False  # still below the RAM floor when its wait ran out: maybe not a game (ask, never turn off)


# --------------------------------------------------------------------------------------------- pure helpers

def install_of(exe: str | None, game_dirs: Iterable[str]) -> tuple[str, str] | None:
    """(key, title) for a game-dir exe, else None.

    key is detector.game_install_key(exe) (normcased), refined so it identifies one game: one level deeper
    when the key stops at a generic container ('GOG Galaxy\\Games'), plus the exe name when the exe sits
    directly in the game dir. title keeps the original case of the folder (or the exe stem).
    """
    key = game_install_key(exe, game_dirs)
    if not key:
        return None
    try:
        orig = os.path.abspath(str(exe))
    except (OSError, ValueError):
        return None
    sep = os.sep
    parts = orig.split(sep)
    stem = os.path.splitext(parts[-1])[0] or parts[-1]
    if key.endswith(sep):                                  # exe directly in the game dir / 'common'
        return key + norm(parts[-1]), stem
    n = len(key.split(sep))
    if n >= len(parts):                                    # defensive: key must be a strict prefix dir
        return key, stem
    title = parts[n - 1]
    if title.casefold() in _GENERIC_FOLDERS:
        if n + 1 < len(parts):                             # a folder below the container exists
            return key + sep + os.path.normcase(parts[n]), parts[n]
        return key + sep + norm(parts[-1]), stem
    return key, title or stem


def _ignored(exe: str, key: str, title: str) -> bool:
    if title.casefold() in IGNORED_INSTALLS:
        return True
    segs = norm_path(exe).split(os.sep)
    return any(s in IGNORED_SEGMENTS for s in segs)


def _info_of(p) -> dict:
    """Normalise one process entry: psutil.Process (with .info) or a plain dict (tests)."""
    if isinstance(p, dict):
        return p
    i = getattr(p, "info", None) or {}
    return {"pid": p.pid, "name": i.get("name"), "exe": i.get("exe"), "create_time": i.get("create_time"),
            "proc": p}


def take_snapshot() -> list[dict] | None:
    """ONE psutil.process_iter pass -> [{'pid','name','exe','create_time','proc'}], or None when the enumeration
    itself failed (a partial list is never returned: it would make running games look new). Never raises."""
    out: list[dict] = []
    try:
        it = psutil.process_iter(_ITER_ATTRS, ad_value=None)
        for p in it:
            try:
                out.append(_info_of(p))
            except (psutil.NoSuchProcess, psutil.AccessDenied, psutil.ZombieProcess):
                continue
    except Exception as exc:  # pragma: no cover - psutil enumeration failure
        log.warning("game_watch: process_iter failed: %s", exc)
        return None
    return out


def snapshot() -> list[dict]:
    """take_snapshot() for callers that treat a failed enumeration like an empty table ([] then)."""
    return take_snapshot() or []


def _game_procs(procs: Iterable, game_dirs: list[str], excl: frozenset[str],
                session_ok: Callable[[int], bool] | None):
    """Yield (info, key, title) for in-session, non-excluded game-dir processes."""
    for raw in procs:
        try:
            info = _info_of(raw)
            exe, name = info.get("exe"), info.get("name") or ""
            if not exe:
                continue
            if not name:
                name = os.path.basename(str(exe))
            if norm(name) in excl or norm(os.path.basename(str(exe))) in excl:
                continue
            inst = install_of(exe, game_dirs)
            if inst is None:
                continue
            key, title = inst
            if _ignored(str(exe), key, title):
                continue
            pid = info.get("pid")
            if pid is None:
                continue
            if session_ok is not None and not session_ok(int(pid)):
                continue
            yield info, key, title
        except Exception as exc:  # one bad entry never breaks the scan
            log.debug("game_watch: skipped a process entry: %s", exc)


def _exclusions(game_exclude: Iterable[str] | None) -> frozenset[str]:
    return frozenset(norm(n) for n in (game_exclude or ()) if isinstance(n, str) and n) | LAUNCHER_NAMES


def _exclude_list(cfg: Mapping[str, Any] | None) -> list[str]:
    v = cfg.get("game_exclude") if isinstance(cfg, Mapping) else None
    return [n for n in v if isinstance(n, str) and n.strip()] if isinstance(v, (list, tuple)) else []


def _exe_name(exe_name: str | None) -> str:
    """The file name of an exe name or path ('C:\\x\\Tool.exe' -> 'Tool.exe'); '' when there is none."""
    raw = str(exe_name or "").strip().strip('"').strip()
    return os.path.basename(raw.replace("/", os.sep)).strip()


def exclude_add(cfg: Mapping[str, Any], exe_name: str) -> dict:
    """A copy of cfg whose "game_exclude" ("not a game" list) also names exe_name. Pure: cfg is not changed.

    Only the file name is kept (a path is cut to it). Names match like every exclude: case-insensitive, '.exe'
    optional, so a name already listed in any spelling is not added twice. A blank name changes nothing. The
    caller puts the result's "game_exclude" into the live config and saves it; the watchers read it on their next
    pass."""
    out = dict(cfg) if isinstance(cfg, Mapping) else {}
    cur = _exclude_list(cfg)
    name = _exe_name(exe_name)
    if name and norm(name) not in {norm(n) for n in cur}:
        cur.append(name)
    out["game_exclude"] = cur
    return out


def exclude_remove(cfg: Mapping[str, Any], exe_name: str) -> dict:
    """A copy of cfg whose "game_exclude" no longer names exe_name in any spelling (case, '.exe', a path). Pure."""
    out = dict(cfg) if isinstance(cfg, Mapping) else {}
    key = norm(_exe_name(exe_name))
    out["game_exclude"] = [n for n in _exclude_list(cfg) if not key or norm(n) != key]
    return out


def current_session_filter() -> Callable[[int], bool]:
    """pid -> True iff pid is in this process's terminal-services session (unknown session -> False)."""
    ours = session_id_of(os.getpid())

    def ok(pid: int) -> bool:
        if ours is None:
            return False
        sid = session_id_of(pid)
        return sid is not None and sid == ours
    return ok


def baseline_keys(game_dirs: list[str], game_exclude: Iterable[str] = (), before: float | None = None,
                  procs: Iterable | None = None,
                  session_ok: Callable[[int], bool] | None = None) -> set[str]:
    """Install keys of game processes created at or before `before` (None = all). Unknown create_time counts
    as 'before' (conservative: never alert on something we cannot date). Fake procs: no session filter
    unless session_ok is given; real snapshot (procs=None): current-session filter by default."""
    if procs is None:
        procs = snapshot()
        if session_ok is None:
            session_ok = current_session_filter()
    out: set[str] = set()
    for info, key, _title in _game_procs(procs, list(game_dirs or []), _exclusions(game_exclude), session_ok):
        ct = info.get("create_time")
        if before is None or ct is None or float(ct) <= before:
            out.add(key)
    return out


def scan_once(baseline_keys: Iterable[str], game_dirs: list[str], game_exclude: Iterable[str],
              now: float, min_age_s: float, procs: Iterable | None = None, *,
              session_ok: Callable[[int], bool] | None = None,
              pending: list | None = None, arm_time: float | None = None,
              min_ram_mb: float = 0.0, qualify_s: float = 0.0, present: set | None = None) -> list[GameStart]:
    """Games to report now: one GameStart per install key not in baseline_keys whose earliest live process
    is at least min_age_s old (now - create_time). Pure for fake procs (dicts with pid/name/exe/create_time
    and optional 'ram_mb' / 'proc').

    * arm_time (wall clock, like create_time): an install whose earliest dated process started at or before it
      is never reported - it was running before the watch began, whatever the baseline missed.
    * min_ram_mb: an install whose live processes hold less RAM in total waits (counted as pending) until it does,
      or until qualify_s more seconds than min_age_s have passed since its first process started; then it is
      reported with small=True.

    * procs=None -> one real psutil snapshot, current-session filter by default.
    * Fake procs -> no session filter unless session_ok is given.
    * Entries with a 'proc' (psutil.Process) are re-checked: if it died (NoSuchProcess) it is not reported;
      ram_mb comes from its RSS. Plain dicts use their 'ram_mb' (default 0).
    * If `pending` is a list, the keys of candidates that are still too young are appended to it.
    * If `present` is a set, the install key of every game process in this snapshot is added to it (baseline
      ones too): what is running now, for GameWatcher.seen_running.
    Sorted by create_time. The caller adds the reported keys to its baseline (once per install per arm).
    """
    if procs is None:
        procs = snapshot()
        if session_ok is None:
            session_ok = current_session_filter()
    base = set(baseline_keys or ())
    groups: dict[str, list[tuple[dict, str]]] = {}
    for info, key, title in _game_procs(procs, list(game_dirs or []), _exclusions(game_exclude), session_ok):
        if present is not None:
            present.add(key)
        if key in base:
            continue
        groups.setdefault(key, []).append((info, title))

    out: list[GameStart] = []
    for key, members in groups.items():
        dated = [(float(i["create_time"]), i, t) for i, t in members if i.get("create_time") is not None]
        if not dated:
            continue
        if arm_time is not None and min(d[0] for d in dated) <= arm_time:
            continue                                       # started before the arm moment: never a new game
        old = [(ct, i, t) for ct, i, t in dated if now - ct >= min_age_s]
        if not old:
            if pending is not None:
                pending.append(key)
            continue
        old.sort(key=lambda x: (x[0], int(x[1].get("pid") or 0)))
        alive: list[tuple[float, dict, str, float]] = []
        for ct, info, title in old:
            ram = _ram_mb(info)
            if ram is None:                                # died since the snapshot
                continue
            alive.append((ct, info, title, ram))
        if not alive:
            continue
        total = sum(a[3] for a in alive)
        small = total < min_ram_mb
        if small and now - min(d[0] for d in dated) < min_age_s + qualify_s:
            if pending is not None:
                pending.append(key)                        # maybe a game still loading: measure again next pass
            continue
        ct, info, title, _ = alive[0]
        exe = str(info.get("exe"))
        name = info.get("name") or os.path.basename(exe)
        out.append(GameStart(name=name, title=title, pid=int(info["pid"]), create_time=ct, exe=exe,
                             ram_mb=round(total, 1), small=small))
    out.sort(key=lambda g: (g.create_time, g.pid))
    return out


def _ram_mb(info: dict) -> float | None:
    """RSS in MB; None if the process is gone. Plain dicts: their 'ram_mb' (default 0)."""
    proc = info.get("proc")
    if proc is None:
        if info.get("alive") is False:
            return None
        try:
            return float(info.get("ram_mb") or 0.0)
        except (TypeError, ValueError):
            return 0.0
    try:
        return proc.memory_info().rss / _MB
    except (psutil.NoSuchProcess, psutil.ZombieProcess):
        return None
    except psutil.AccessDenied:
        try:
            return 0.0 if proc.is_running() else None
        except psutil.Error:
            return None
    except Exception:
        return None


# --------------------------------------------------------------------------------------------- watcher

class CoScanner(Protocol):
    """A second check on the game-watch thread over the same snapshot (mem_watch.MemWatcher)."""

    @property
    def armed(self) -> bool: ...
    def attach(self, watcher: GameWatcher) -> None: ...
    def begin(self, procs: list[dict], now: float) -> None: ...      # now: time.monotonic() (timers only)
    def decide(self, now: float) -> list[Any]: ...
    def deliver(self, report: Any) -> None: ...


NameList = Iterable[str] | Callable[[], Iterable[str]]


def _names(src: NameList | None) -> list[str]:
    """A list of non-blank strings from a value or a zero-argument callable (read live); [] on any failure."""
    try:
        v = src() if callable(src) else src
        return [str(n) for n in (v or ()) if isinstance(n, str) and n.strip()]
    except Exception:  # noqa: BLE001 - a settings provider never breaks the watcher
        log.debug("game_watch: settings provider failed", exc_info=True)
        return []


class GameWatcher:
    """Background 'game-watch' thread around scan_once(). Observe only.

    game_dirs / game_exclude may be values or zero-argument callables, read once per pass (so a Settings edit of
    the game folders or the "not a game" list applies from the next pass, like ResumeWatcher)."""

    def __init__(self, game_dirs: NameList, game_exclude: NameList = (), interval_s: float = 3.0,
                 on_game: Callable[[GameStart], None] | None = None, min_age_s: float = 2.0,
                 co_scan: CoScanner | None = None, min_ram_mb: float = GAME_MIN_RAM_MB,
                 qualify_s: float = QUALIFY_S) -> None:
        self._dirs_src = game_dirs
        self.min_ram_mb = max(0.0, float(min_ram_mb))
        self.qualify_s = max(0.0, float(qualify_s))
        self._exclude_src = game_exclude
        self.interval_s = max(0.2, float(interval_s))
        self.min_age_s = max(0.0, float(min_age_s))
        self.on_game = on_game
        self._lock = threading.Lock()
        self._wake = threading.Event()
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._armed = False
        self._gen = 0                       # bumped by every arm()/disarm()
        self._arm_time = 0.0
        self._seen: set[str] | None = None  # baseline + reported keys for the current arm (None = no baseline yet)
        self._small: set[str] = set()       # install keys reported as small this arm (asked once, still watched)
        # the last good pass, for seen_running(): (monotonic time, {pid: create_time}, install keys present - None
        # when the game check did not run -, the game dirs it used)
        self._last: tuple[float, dict[int, float], set[str] | None, list[str]] | None = None
        self._session_ok = current_session_filter()
        self.last_scan_ms: float | None = None
        self.scans = 0
        # install keys reported this serving session, by this watcher or claimed by the co-scanner. Cleared when a
        # session starts from fully idle (arm() / co_armed() while the other side is not armed).
        self._claimed: set[str] = set()
        self.co_scan = co_scan
        if co_scan is not None:
            co_scan.attach(self)

    # ---- public API ---------------------------------------------------------------------------------

    @property
    def armed(self) -> bool:
        return self._armed

    @property
    def game_dirs(self) -> list[str]:
        """The game folders now (read from the provider each time)."""
        return _names(self._dirs_src)

    @property
    def game_exclude(self) -> frozenset[str]:
        """The user's "not a game" exe names now, normalised (read from the provider each time)."""
        return frozenset(norm(n) for n in _names(self._exclude_src))

    def start(self) -> None:
        with self._lock:
            if self._thread is not None and self._thread.is_alive():
                return
            self._stop.clear()
            self._thread = threading.Thread(target=self._run, name="game-watch", daemon=True)
            self._thread.start()

    def stop(self, timeout: float = 2.0) -> None:
        with self._lock:
            t = self._thread
            self._stop.set()
            self._wake.set()
        if t is not None and t.is_alive() and t is not threading.current_thread():
            t.join(timeout)
            if t.is_alive():
                log.warning("game_watch: thread did not stop within %.1fs", timeout)

    def arm(self) -> None:
        """Start alerting on games started from now on; anything running now never alerts. O(1)."""
        co_on = self._co_on()
        with self._lock:
            if not co_on and not self._armed:
                self._claimed.clear()                   # a new serving session
            self._gen += 1
            self._armed = True
            self._arm_time = time.time()
            self._seen = None
            self._small = set()
            self._wake.set()
        log.info("game_watch: armed")

    def disarm(self) -> None:
        with self._lock:
            was = self._armed
            self._gen += 1
            self._armed = False
            self._seen = None
            self._small = set()
            self._wake.set()
        if was:
            log.info("game_watch: disarmed")

    def seen_running(self, src: Any, max_age_s: float | None = None) -> bool | None:
        """Was the game / app `src` still running at the last pass? Reads only what that pass recorded (no process
        scan, O(size of src): safe on the Tk thread).

        src: a GameStart (its install - any of its game processes - or its own process) or a MemReport (its root
        or any recorded (pid, create_time) member; a reused pid never counts). True / False, or None when there
        is no pass younger than max_age_s (default: three intervals, at least 10 s) or src names nothing to
        check."""
        with self._lock:
            last = self._last
        if last is None:
            return None
        at, alive, present, dirs = last
        limit = max(10.0, 3.0 * self.interval_s) if max_age_s is None else float(max_age_s)
        if time.monotonic() - at > limit:
            return None
        wanted: list[tuple[int, float]] = []
        for m in [(getattr(src, "pid", None), getattr(src, "create_time", None)),
                  *list(getattr(src, "members", None) or ())]:
            try:
                pid, ct = m
            except (TypeError, ValueError):
                continue
            if isinstance(pid, int) and isinstance(ct, (int, float)) and not isinstance(ct, bool):
                wanted.append((pid, float(ct)))
        checked = bool(wanted)
        for pid, ct in wanted:
            seen = alive.get(pid)
            if seen is not None and abs(seen - ct) <= _CT_TOLERANCE_S:
                return True
        exe = getattr(src, "exe", None)
        if present is not None and exe:
            inst = install_of(str(exe), dirs)
            if inst is not None:
                checked = True
                if inst[0] in present:
                    return True
        return False if checked else None

    # ---- co-scanner support --------------------------------------------------------------------------

    def _co_on(self) -> bool:
        co = self.co_scan
        try:
            return co is not None and bool(co.armed)
        except Exception:  # noqa: BLE001
            return False

    def co_armed(self) -> None:
        """The co-scanner was armed: a fresh registry if games are not armed either (new session); wake the thread."""
        with self._lock:
            if not self._armed:
                self._claimed.clear()
            self._wake.set()

    def claim_game_keys(self, keys: Iterable[str]) -> None:
        with self._lock:
            self._claimed.update(k for k in keys if k)

    def game_key_claimed(self, key: str) -> bool:
        with self._lock:
            return key in self._claimed

    # ---- thread -------------------------------------------------------------------------------------

    def _run(self) -> None:
        while not self._stop.is_set():
            try:
                if not self._armed and not self._co_on():
                    self._wake.wait()                       # idle: no scanning while disarmed
                    self._wake.clear()
                    continue
                delay = self._tick()
            except Exception:
                log.exception("game_watch: scan failed")
                delay = self.interval_s
            if self._stop.is_set():
                break
            self._wake.wait(delay)
            self._wake.clear()

    def _tick(self) -> float:
        """One armed pass: ONE snapshot for the game check and the co-scanner. Returns the delay before the next."""
        co = self.co_scan if self._co_on() else None
        with self._lock:
            games_on = self._armed
            gen, arm_time, seen = self._gen, self._arm_time, self._seen
        if not games_on and co is None:
            return 0.0
        t0 = time.perf_counter()
        procs = take_snapshot()
        if not procs:
            # A failed or empty process table is no observation: a baseline taken from it would make every game
            # already running look new on the next pass, and the memory check would baseline without the engine.
            log.debug("game_watch: process snapshot failed or empty; pass skipped")
            return self.interval_s
        if co is not None:
            try:
                co.begin(procs, time.monotonic())       # groups apps; re-claims games inside apps it reported
            except Exception:
                log.exception("game_watch: co-scanner pass failed")
        pending: list[str] = []
        games: list[GameStart] = []
        present: set[str] | None = None
        dirs: list[str] = []
        if games_on:
            present = set()
            dirs, excl = self.game_dirs, self.game_exclude     # read live, once per pass
            if seen is None:
                seen = baseline_keys(dirs, excl, before=arm_time, procs=procs,
                                     session_ok=self._session_ok)
                with self._lock:
                    if self._gen != gen:
                        return 0.0
                    self._seen = seen
                log.info("game_watch: baseline %d game install(s)", len(seen))
            found = scan_once(seen, dirs, excl, time.time(), self.min_age_s, procs,
                              session_ok=self._session_ok, pending=pending, arm_time=arm_time,
                              min_ram_mb=self.min_ram_mb, qualify_s=self.qualify_s, present=present)
            for g in found:
                key = install_of(g.exe, dirs)
                with self._lock:
                    if self._gen != gen or not self._armed or self._stop.is_set() or self._seen is None:
                        games = []                      # disarmed / re-armed meanwhile: no game alerts this pass
                        break
                    if key is not None and g.small:
                        # a small report only asks; the install stays unseen and unclaimed, so it is measured
                        # again every pass and reported once more (not small) if it grows past min_ram_mb, and
                        # the memory check can still act on it meanwhile
                        if key[0] in self._small:
                            continue
                        self._small.add(key[0])
                    elif key is not None:
                        if key[0] in self._seen:
                            continue
                        self._seen.add(key[0])
                        if key[0] in self._claimed:     # inside an app the memory check already reported
                            log.info("game_watch: %s already reported by the memory check", g.title)
                            continue
                        self._claimed.add(key[0])
                games.append(g)
        reports: list[Any] = []
        if co is not None:
            try:
                reports = list(co.decide(time.monotonic()))   # after the game claims; monotonic: timers only
            except Exception:
                log.exception("game_watch: co-scanner decision failed")
        alive: dict[int, float] = {}
        for p in procs:
            pid, ct = p.get("pid"), p.get("create_time")
            if isinstance(pid, int) and isinstance(ct, (int, float)) and not isinstance(ct, bool):
                alive[pid] = float(ct)
        with self._lock:
            self._last = (time.monotonic(), alive, present, list(dirs))
        self.last_scan_ms = (time.perf_counter() - t0) * 1000.0
        self.scans += 1
        for g in games:
            with self._lock:
                if self._gen != gen or not self._armed or self._stop.is_set():
                    break
            log.info("game_watch: game started: %s (%s, pid %d, %.0f MB%s)", g.title, g.name, g.pid, g.ram_mb,
                     ", below the game RAM floor" if g.small else "")
            cb = self.on_game
            if cb is not None:
                try:
                    cb(g)
                except Exception:
                    log.exception("game_watch: on_game callback failed")
        if co is not None:
            for r in reports:
                if self._stop.is_set():
                    break
                try:
                    co.deliver(r)                       # checks its own arm generation
                except Exception:
                    log.exception("game_watch: co-scanner report failed")
        if pending:                                         # re-check young candidates as soon as they age
            return max(0.25, min(self.interval_s, self.min_age_s + 0.1))
        return self.interval_s
