"""WatchController: what Agent Start does about OTHER apps while the engine serves, moved out of AgentStartApp.

  * a game starts            -> turn the engine off safely / ask / nothing   (game_watch, Settings "When a game starts")
  * an app takes the memory  -> the same, with its own setting               (mem_watch, "When memory runs low")
  * that game / app closes   -> offer or do the turn-on                      (resume_watch, "When that app closes")

No Tk and no import of main: the app is reached only through WatchHost (plain callables), as UpdateController does.
Every method runs on the Tk thread; the watcher threads only post. This controller never stops or starts the engine
itself and never touches a process: it asks the host (request_stop / cancel_start / turn_on), which owns the stop
state machine. The watchers it creates only observe.
"""
from __future__ import annotations

import logging
import time
from dataclasses import dataclass
from typing import Any, Callable, Mapping

import idle_watch

log = logging.getLogger("agent_start")

IDLE, STARTING, ACTIVE = "IDLE", "STARTING", "ACTIVE"      # the host's state names this controller reads

GAME_ACTIONS = ("off", "ask", "none")    # "When a game starts" / "When memory runs low": turn off / ask / do nothing
GAME_ALERT_VALID_S = 1800.0              # the "Turn off" button of a game / memory toast works this long after it
RESUME_ACTIONS = ("ask", "on", "none")   # "When that app closes": ask / turn the engine back on / nothing
RESUME_ALERT_VALID_S = 1800.0            # the "Turn on" button of the "closed" toast works this long
RESUME_TARGETS_MAX = 8                   # remembered causes (game / app) of this session's alerts
RESUME_AUTO_GAP_S = 1800.0               # one automatic turn-on per app in this time; a repeat asks instead
QUEUED_MAX_AGE_S = 60.0                  # a held-back game / memory alert whose cause cannot be re-checked is
                                         # dropped after this long (a memory alert always: low memory is a moment)
PROTOCOL = "agentstart"                  # agentstart://game-off, ://resume-on (toast buttons)


def action_labels(engine_name: str) -> dict[str, str]:
    """The three choices of the "When a game starts" / "When memory runs low" settings, naming the engine."""
    return {"off": f"Turn {engine_name} off", "ask": "Ask me", "none": "Do nothing"}


def resume_labels(engine_name: str) -> dict[str, str]:
    """The three choices of the "When that app closes" setting, naming the engine."""
    return {"ask": "Ask me", "on": f"Turn {engine_name} back on", "none": "Do nothing"}


def _short(name: str, limit: int = 22) -> str:
    """Same as main._short (the toasts must read exactly as before)."""
    if name.lower().endswith(".exe"):
        name = name[:-4]
    return name if len(name) <= limit else name[: limit - 1] + "…"


class Queued(tuple):
    """A game / memory alert held back until it can be acted on (the engine was still loading, or a dialog / box /
    update was open). Compares equal to its (title, ram_mb) pair. Also carries when it was queued (monotonic), the
    start it belongs to (host.start_token()), what reported it (a game_watch.GameStart / mem_watch.MemReport, or
    None) and the memory check's reason, so it can be checked again before it is delivered."""
    at: float
    token: Any
    src: Any
    why: str

    def __new__(cls, title: str, ram_mb: float, at: float, token: Any, src: Any = None, why: str = "") -> Queued:
        self = super().__new__(cls, (str(title), float(ram_mb or 0.0)))
        self.at, self.token, self.src, self.why = float(at), token, src, str(why or "")
        return self

    @property
    def title(self) -> str:
        return str(self[0])

    @property
    def ram_mb(self) -> float:
        return float(self[1])


@dataclass
class WatchHost:
    """How the controller reaches the app. Everything is called on the Tk thread unless noted."""
    post: Callable[..., Any]                      # post(fn, *args): run fn on the Tk thread (from watcher threads)
    toast: Callable[[str, str, list], Any]        # toast(title, message, buttons)
    toast_buttons: Callable[[], bool]             # toast buttons work (installed app + protocol registered)
    save_state: Callable[[str, Any], Any]         # save_state(key, value) -> state.json, debounced
    cfg: Callable[[], dict]                       # the live config dict (also read on the watcher threads)
    state: Callable[[], str]                      # "IDLE" | "STARTING" | "ACTIVE" | ...
    loaded: Callable[[], Any]                     # True / False / None: the model is loaded
    start_phase: Callable[[], Any]                # "server" while the engine process is loading
    start_token: Callable[[], int]                # changes with every start (an alert belongs to one session)
    exit_pending: Callable[[], bool]
    destroyed: Callable[[], bool]
    blocked: Callable[[], bool]                   # a dialog / message box / update is in the way
    engine_name: Callable[[], str]
    engine_configured: Callable[[], bool]         # there is something to start
    engine_mb: Callable[[], Any]                  # the engine's memory in MB (for the toast), or None
    reopen_waiting: Callable[[], bool]            # a "Reopen" offer is waiting (a start would discard it)
    request_stop: Callable[[str, str], Any]       # request_stop(title, reason): the safe turn-off for that app
    cancel_start: Callable[[], Any]
    turn_on: Callable[..., Any]                   # turn_on(skip_sweep=False)
    show_window: Callable[[], Any]
    protected_pids: Callable[[], Any]             # the engine's pids (mem_watch never reports them)
    engine_protects: Callable[[Any], bool]        # the engine's own sweep-protection rule (mem_watch)
    idle_supported: Callable[[], bool] = lambda: True   # the engine says what the model is doing (idle auto-off)


class WatchController:
    def __init__(self, host: WatchHost, saved: Mapping[str, Any] | None = None, enabled: bool = True) -> None:
        saved = saved or {}
        self.host = host
        self.enabled = bool(enabled)             # False: no watcher threads (tests / --no-extras)
        ga = saved.get("game_action")
        if ga not in GAME_ACTIONS:               # v1.8.0 had an on/off switch ("game_alert")
            ga = "none" if saved.get("game_alert") is False else "off"
        self.game_action: str = ga
        self.game_pref = ga != "none"
        ma = saved.get("memory_action")          # a state.json without it means "ask"
        self.mem_action: str = ma if ma in GAME_ACTIONS else "ask"
        ra = saved.get("resume_action")          # a state.json without it means "ask"
        self.resume_action: str = ra if ra in RESUME_ACTIONS else "ask"
        # idle auto-off: minutes without a request before the app turns the engine off; 0 = never (the default)
        self.idle_minutes: int = idle_watch.parse(saved.get(idle_watch.STATE_KEY))
        self.games: Any = None                   # game_watch.GameWatcher
        self.memwatch: Any = None                # mem_watch.MemWatcher; runs inside the game scan
        self.resume: Any = None                  # resume_watch.ResumeWatcher
        self.games_armed = False
        self.mem_armed = False
        self.game_queued: tuple[str, float] | None = None   # a game started while the engine was still loading
        self.mem_queued: tuple[str, float] | None = None    # reported while a dialog / box was open
        self._requeue_at: float | None = None    # deliver_queued: a re-queued alert keeps its first queue time
        self.game_alert: tuple | None = None     # (monotonic, token, title[, "memory" | "game", exe]): last "Ask me"
        self.resume_targets: dict[str, Any] = {}             # alert title -> ResumeTarget (what to watch for)
        self.resume_alert: tuple[float, str] | None = None   # (monotonic, title) of the last "closed" toast
        self.resume_auto_at: dict[str, float] = {}           # title -> monotonic time of its automatic turn-on
        self.cancel_game: str | None = None      # the game a still-loading start was cancelled for

    # ------------------------------------------------------------------ watchers
    def start(self) -> None:
        """Create and start the watcher threads (once). Each is optional: the app works without any of them."""
        h = self.host
        if not self.enabled or self.games is not None:
            return
        try:
            import game_watch
            post = h.post

            # The live config, read on the watcher threads on every pass (a plain dict read): Settings edits of the
            # game folders, the "not a game" list and the protected list apply from the next pass.
            def game_dirs() -> list:
                return list(h.cfg().get("game_dirs") or [])

            def game_exclude() -> list:
                return list(h.cfg().get("game_exclude") or [])

            try:
                # the memory check rides on the game watcher's thread and its one process snapshot per pass
                import mem_watch
                self.memwatch = mem_watch.MemWatcher(
                    h.cfg,                             # the dict the detector reads: protected-list edits apply live
                    on_app=lambda r: post(self.on_memory_app, r.title, r.ram_mb, r.why(), r),
                    protected_pids=h.protected_pids,
                    engine_protects=h.engine_protects)
            except Exception:  # noqa: BLE001
                self.memwatch = None
                log.exception("memory watcher unavailable")
            self.games = game_watch.GameWatcher(game_dirs, game_exclude,
                                                on_game=lambda g: post(self.on_game_started, g.title, g.ram_mb, g),
                                                co_scan=self.memwatch)
            self.games.start()
            try:
                import resume_watch
                self.resume = resume_watch.ResumeWatcher(
                    game_dirs,
                    on_closed=lambda t, s: post(self.on_resume_closed, t, s),   # watcher thread: only post
                    game_exclude=game_exclude, cfg=h.cfg)
                self.resume.start()
            except Exception:  # noqa: BLE001
                self.resume = None
                log.exception("resume watcher unavailable")
        except Exception:  # noqa: BLE001
            self.games = None
            self.memwatch = None
            log.exception("game watcher unavailable")
        self.arm()

    def stop(self) -> None:
        """App exit: stop the watcher threads."""
        games, self.games = self.games, None
        if games is not None:
            try:
                games.stop()
            except Exception:  # noqa: BLE001
                log.debug("game watcher stop failed", exc_info=True)
        resume, self.resume = self.resume, None
        if resume is not None:
            try:
                resume.stop()
            except Exception:  # noqa: BLE001
                log.debug("resume watcher stop failed", exc_info=True)

    def arm(self) -> None:
        """Arm / disarm both checks for the host's current state."""
        st = self.host.state()
        self.arm_games(st in (STARTING, ACTIVE))
        self.arm_memory(st == ACTIVE and self.host.loaded() is True)

    def arm_games(self, want: bool) -> None:
        """Watch for game launches only while the engine serves (games already running when it started never
        alert)."""
        want = bool(want and self.game_pref and self.games is not None)
        if want == self.games_armed:
            return
        self.games_armed = want
        if not want:
            self.game_queued = None
        try:
            if want:
                self.games.arm()
            elif self.games is not None:
                self.games.disarm()
        except Exception:  # noqa: BLE001
            log.debug("game watcher arm/disarm failed", exc_info=True)

    def arm_memory(self, want: bool) -> None:
        """Watch for memory pressure from READY (model loaded) until the stop: the baseline of available memory is
        taken then, and only apps started after it can be reported."""
        want = bool(want and self.mem_action != "none" and self.memwatch is not None and self.games is not None)
        if want == self.mem_armed:
            return
        self.mem_armed = want
        if not want:
            self.mem_queued = None
        try:
            if want:
                self.memwatch.arm()
            elif self.memwatch is not None:
                self.memwatch.disarm()
        except Exception:  # noqa: BLE001
            log.debug("memory watcher arm/disarm failed", exc_info=True)

    # ------------------------------------------------------------------ session hooks (called by the host)
    def new_session(self) -> None:
        """The engine is coming up (a start, or an adopted server): alerts of the last session are void."""
        self.game_alert = None
        self.cancel_resume()

    def has_queued(self) -> bool:
        return self.game_queued is not None or self.mem_queued is not None

    def take_cancel_game(self) -> str | None:
        game, self.cancel_game = self.cancel_game, None
        return game

    def _buttons(self, label: str, verb: str) -> list[tuple[str, str]]:
        return [(label, f"{PROTOCOL}://{verb}")] if self.host.toast_buttons() else []

    # ------------------------------------------------------------------ a game started / memory runs low
    def stop_for(self, title: str, reason: str = "game", ram_mb: float = 0.0, src: Any = None) -> None:
        """Safe Turn off because a game started (reason "game") or an app took the memory the engine needs
        (reason "memory"). Waits here while a dialog / box / update is in the way; the host does the rest.
        ram_mb / src: what the watcher reported (kept with a held-back alert, which is checked again later)."""
        h = self.host
        if h.state() != ACTIVE:
            return
        if h.blocked():                          # retried from the tick once the dialog / box / update is gone
            self._queue(reason, title, ram_mb, src)   # a memory stop waits under its own setting, not the game one
            return
        h.request_stop(title, reason)

    def _queue(self, kind: str, title: str, ram_mb: float = 0.0, src: Any = None, why: str = "") -> None:
        at = time.monotonic() if self._requeue_at is None else self._requeue_at
        q = Queued(title, ram_mb, at, self.host.start_token(), src, why)
        if kind == "memory":
            self.mem_queued = q
        else:
            self.game_queued = q

    def _source_running(self, src: Any) -> bool | None:
        """Is the game / app behind an alert still running? From the game watcher's last pass (no process scan on
        the Tk thread); None when that cannot be told (no source, no watcher, no recent pass)."""
        if src is None:
            return None
        fn = getattr(self.games, "seen_running", None)
        if not callable(fn):
            return None
        try:
            r = fn(src)
        except Exception:  # noqa: BLE001
            log.debug("seen_running failed", exc_info=True)
            return None
        return r if isinstance(r, bool) else None

    def _still_due(self, q: Any, kind: str) -> bool:
        """A held-back alert is delivered only while its cause still stands: same start, and the game / app still
        running. A game alert whose game was seen running is delivered however long the load took; any alert that
        cannot be re-checked, and every memory alert, only within QUEUED_MAX_AGE_S."""
        if not isinstance(q, Queued):
            return True                          # set by hand (tests, older code): as before
        h = self.host
        title = q.title
        if q.token != h.start_token():
            log.info("held-back %s alert for %s dropped: it belongs to an earlier start", kind, title)
            return False
        age = time.monotonic() - q.at
        running = self._source_running(q.src)
        if running is False:
            log.info("held-back %s alert for %s dropped: it closed meanwhile (%.0f s)", kind, title, age)
            return False
        if age > QUEUED_MAX_AGE_S and (kind == "memory" or running is None):
            log.info("held-back %s alert for %s dropped: %.0f s old%s", kind, title, age,
                     "" if running else ", and it cannot be checked again")
            if kind == "memory" and self.memwatch is not None:
                self.memwatch.forget(q.src)      # reported once per arm: let it be reported fresh, not lost
            return False
        return True

    def deliver_queued(self) -> None:
        h = self.host
        if h.state() != ACTIVE or h.loaded() is False or h.blocked():
            return
        q = self.game_queued
        if q is not None:
            self.game_queued = None
            if self._still_due(q, "game"):
                self._requeue_at = getattr(q, "at", None)
                try:
                    self.on_game_started(q[0], q[1], getattr(q, "src", None))
                finally:
                    self._requeue_at = None
        q = self.mem_queued
        if q is not None and not h.blocked():
            self.mem_queued = None
            if self._still_due(q, "memory"):
                self._requeue_at = getattr(q, "at", None)
                try:
                    self.on_memory_app(q[0], q[1], getattr(q, "why", ""), getattr(q, "src", None))
                finally:
                    self._requeue_at = None

    def on_memory_app(self, title: str, ram_mb: float = 0.0, why: str = "", src: Any = None) -> None:
        """mem_watch reported an app started while serving that holds a lot of memory while the PC runs short.
        Same safe turn-off as for a game (reply / tool call first, no dialog, closed apps become a Reopen offer),
        with its own setting. src: the MemReport (so the app can be watched for closing after the stop)."""
        h = self.host
        self.remember_target(title, src, "app")
        if self.mem_action == "none" or h.destroyed() or h.state() != ACTIVE or h.loaded() is False:
            return
        if h.blocked():
            self._queue("memory", title, ram_mb, src, why)
            return
        log.info("memory needed while serving: %s, %.0f MB (action: %s) %s", title, ram_mb, self.mem_action, why)
        if self.mem_action == "off":
            self.stop_for(title, "memory", ram_mb, src)   # the stop's own toast says why
            return
        name = h.engine_name()
        self.game_alert = (time.monotonic(), h.start_token(), title, "memory")
        buttons = self._buttons(f"Turn off {name}", "game-off")
        h.toast("Memory is running low",
                f"{_short(title, 40)} is using {ram_mb / 1024:.1f} GB while {name} is running."
                + ("" if buttons else " Open Agent Start to turn it off."), buttons)

    def on_game_started(self, title: str, ram_mb: float = 0.0, src: Any = None) -> None:
        h = self.host
        if not self.game_pref or h.destroyed():
            return
        self.remember_target(title, src, "game")
        st = h.state()
        name = h.engine_name()
        action = self.game_action
        if action == "off" and getattr(src, "small", False) is True:
            # below game_watch's RAM floor long after it started: maybe a tool in a game folder, not a game. The
            # engine is never turned off for that by itself; the user is asked (the toast's button still works).
            log.info("game started: %s holds only %.0f MB; asking instead of turning %s off", title, ram_mb, name)
            action = "ask"
        if st == STARTING and h.start_phase() == "server" and action == "off" and not h.exit_pending():
            log.info("game started during the load (%s): cancelling the start", title)
            h.toast(f"{name} start cancelled",
                    f"{_short(title, 40)} started, so {name} stopped loading and left the memory to it.", [])
            self.cancel_game = title             # the cancelled load is offered again once the game closes
            h.cancel_start()
            return
        if st == STARTING or (st == ACTIVE and h.loaded() is False):
            self._queue("game", title, ram_mb, src)   # tell once the engine is ready
            return
        if st != ACTIVE:
            return
        if h.blocked():
            self._queue("game", title, ram_mb, src)
            return
        mb = h.engine_mb()
        free = f"~{mb / 1024:.0f} GB" if mb else "its memory"
        log.info("game started while serving: %s (action: %s)", title, action)
        if action == "off":
            self.stop_for(title, "game", ram_mb, src)   # the stop's own toast says why
            return
        # ask: a real Windows toast (tray balloons are not shown on Windows 11, and during a full-screen game toasts
        # wait in the notification centre) with a button that works from there
        exe = str(getattr(src, "name", "") or "")   # the game's exe file name (game_watch.GameStart), for "Not a game"
        self.game_alert = (time.monotonic(), h.start_token(), title, "game", exe)
        buttons = self._buttons(f"Turn off {name}", "game-off")
        if buttons and exe:
            buttons += self._buttons("Not a game", "not-game")
        h.toast("Game started",
                f"{_short(title, 40)} started while {name} is running ({free})."
                + ("" if buttons else " Open Agent Start to turn it off."), buttons)

    def game_off_requested(self) -> None:
        """The game toast's "Turn off" button (agentstart://game-off, via a second launch). Only for the alert of
        this serving session and within GAME_ALERT_VALID_S - an old notification-centre entry only opens the
        window."""
        h = self.host
        alert = self.game_alert
        fresh = alert is not None and time.monotonic() - alert[0] < GAME_ALERT_VALID_S and alert[1] == h.start_token()
        if not fresh or h.state() != ACTIVE:
            log.info("game toast button: %s; opening the window", "stale" if alert else "no alert")
            h.show_window()
            return
        if h.blocked():
            h.show_window()                      # a question is open: answer it; the button works again after
            return
        assert alert is not None
        self.game_alert = None
        self.stop_for(alert[2], reason=alert[3] if len(alert) > 3 else "game")

    def take_not_game(self) -> str | None:
        """The game toast's "Not a game" button (agentstart://not-game): the exe name of the alert it belongs to,
        which is dropped - only for a game alert of this serving session within GAME_ALERT_VALID_S (else None and
        the window opens). The caller puts the name on the not-a-game list (game_watch.exclude_add)."""
        h = self.host
        alert = self.game_alert
        fresh = alert is not None and time.monotonic() - alert[0] < GAME_ALERT_VALID_S and alert[1] == h.start_token()
        if not fresh or alert is None or len(alert) < 5 or not alert[4]:
            log.info("not-a-game button: %s; opening the window", "stale" if alert else "no alert")
            h.show_window()
            return None
        self.game_alert = None
        return str(alert[4])

    # ------------------------------------------------------------------ back on when that app closes
    def remember_target(self, title: str, src: Any, kind: str) -> None:
        """Keep what to watch for (the game's install / the app's processes) under the alert's title."""
        if src is None or self.host.destroyed():
            return
        try:
            import resume_watch
            if kind == "game":
                target = resume_watch.target_for_game(src, list(self.host.cfg().get("game_dirs") or []))
            else:
                target = resume_watch.target_for_app(src)
        except Exception:  # noqa: BLE001
            log.debug("resume target unavailable for %s", title, exc_info=True)
            return
        self.resume_targets.pop(title, None)
        self.resume_targets[title] = target
        while len(self.resume_targets) > RESUME_TARGETS_MAX:
            self.resume_targets.pop(next(iter(self.resume_targets)))

    def arm_resume(self, title: str | None) -> None:
        """A stop made for `title` (a game / a memory-hungry app) released the model: watch for it to close."""
        if not title or self.resume_action == "none" or self.resume is None:
            return
        target = self.resume_targets.get(title)
        if target is None:
            return
        try:
            self.resume.watch(target)
            log.info("watching for %s to close (then: %s)", title, self.resume_action)
        except Exception:  # noqa: BLE001
            log.exception("resume watch failed")

    def cancel_resume(self) -> None:
        self.resume_alert = None
        if self.resume is not None:
            try:
                self.resume.cancel()
            except Exception:  # noqa: BLE001
                log.debug("resume cancel failed", exc_info=True)

    def on_resume_closed(self, target: Any, closed_for_s: float = 0.0) -> None:
        """The game / app a stop was made for has closed: turn the engine back on, or offer it (Settings)."""
        h = self.host
        if h.destroyed() or self.resume_action == "none" or h.state() != IDLE:
            return
        title = str(getattr(target, "title", "") or "The app")
        name = h.engine_name()
        log.info("%s closed (%.0f s ago); when that app closes: %s", title, closed_for_s, self.resume_action)
        now = time.monotonic()
        last_auto = self.resume_auto_at.get(title)
        repeat = last_auto is not None and now - last_auto < RESUME_AUTO_GAP_S
        # Automatic only when nothing else needs the user: no dialog / box / update, no "Reopen" offer waiting (a
        # start would discard it unseen), the engine is set up, and this app did not already get one automatic
        # turn-on a moment ago (a game that keeps restarting must not load and unload the model in a loop).
        if self.resume_action == "on" and not h.blocked() and not h.reopen_waiting() and not repeat \
                and h.engine_configured():
            self.resume_auto_at.pop(title, None)
            self.resume_auto_at[title] = now
            while len(self.resume_auto_at) > RESUME_TARGETS_MAX:
                self.resume_auto_at.pop(next(iter(self.resume_auto_at)))
            h.turn_on(skip_sweep=True)
            if h.state() == STARTING:
                h.toast(f"{name} is starting",
                        f"{_short(title, 40)} closed, so {name} is turning back on. No apps were closed for it.", [])
                return
        if repeat:
            log.info("%s closed again soon after an automatic turn-on: asking instead", title)
        self.resume_alert = (time.monotonic(), title)
        buttons = self._buttons(f"Turn on {name}", "resume-on")
        h.toast(f"{_short(title, 40)} closed",
                f"Turn {name} back on?" + ("" if buttons else " Open Agent Start to turn it on."), buttons)

    def resume_on_requested(self) -> None:
        """The "closed" toast's button (agentstart://resume-on, via a second launch): the normal Turn on, with its
        start dialog. An old notification-centre entry only opens the window."""
        h = self.host
        alert = self.resume_alert
        fresh = alert is not None and time.monotonic() - alert[0] < RESUME_ALERT_VALID_S
        if not fresh or h.state() != IDLE or h.blocked():
            log.info("resume toast button: %s; opening the window", "not now" if fresh else "no fresh alert")
            h.show_window()
            return
        self.resume_alert = None
        h.show_window()
        h.turn_on()

    # ------------------------------------------------------------------ settings
    def set_game_action(self, action: str) -> bool:
        if action not in GAME_ACTIONS:
            action = {v: k for k, v in action_labels(self.host.engine_name()).items()}.get(action, "off")
        self.game_action = action
        self.host.save_state("game_action", action)
        return self.set_game_pref(action != "none")

    def set_game_pref(self, on: bool) -> bool:
        self.game_pref = bool(on)
        self.arm_games(self.host.state() in (STARTING, ACTIVE))
        log.info("game launch alert: %s", "on" if on else "off")
        return True

    def set_memory_action(self, action: str) -> bool:
        if action not in GAME_ACTIONS:
            action = {v: k for k, v in action_labels(self.host.engine_name()).items()}.get(action, "ask")
        self.mem_action = action
        self.host.save_state("memory_action", action)
        self.arm_memory(self.host.state() == ACTIVE and self.host.loaded() is True)
        log.info("when memory runs low: %s", action)
        return True

    def set_resume_action(self, action: str) -> bool:
        if action not in RESUME_ACTIONS:
            action = {v: k for k, v in resume_labels(self.host.engine_name()).items()}.get(action, "ask")
        self.resume_action = action
        self.host.save_state("resume_action", action)
        if action == "none":
            self.cancel_resume()
        log.info("when that app closes: %s", action)
        return True

    def set_idle_minutes(self, choice: Any) -> bool:
        """Settings: turn the engine off after this long without a request (a number of minutes or the row's
        entry; anything else means never). Applies to the running engine from the next poll."""
        self.idle_minutes = idle_watch.parse(choice)
        self.host.save_state(idle_watch.STATE_KEY, self.idle_minutes)
        log.info("idle auto-off: %s", idle_watch.span(self.idle_minutes) if self.idle_minutes else "never")
        return True

    def settings_rows(self, enabled: bool) -> list[dict]:
        """The choice rows for the Settings dialog."""
        name = self.host.engine_name()
        labels, rlabels = action_labels(name), resume_labels(name)
        return [
            {"key": "games", "label": "When a game starts", "choices": [labels[a] for a in GAME_ACTIONS],
             "value": labels[self.game_action], "on_change": self.set_game_action, "enabled": enabled},
            {"key": "memory", "label": "When memory runs low", "choices": [labels[a] for a in GAME_ACTIONS],
             "value": labels[self.mem_action], "on_change": self.set_memory_action, "enabled": enabled},
            {"key": "resume", "label": "When that app closes", "choices": [rlabels[a] for a in RESUME_ACTIONS],
             "value": rlabels[self.resume_action], "on_change": self.set_resume_action, "enabled": enabled},
            {"key": "idle", "label": "Idle with no requests", "choices": idle_watch.labels(),
             "value": idle_watch.label(self.idle_minutes), "on_change": self.set_idle_minutes,
             "enabled": enabled and bool(self.host.idle_supported())},
        ]
