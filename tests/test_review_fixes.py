"""Regression checks for the fixes that followed the v1.12 code review. Window test (not CI).

Fakes only: stub detector / endpoint, no engine process, no port, config.json writes captured, the relaunch replaced by
a recorder, reopen's launches replaced by recorders.
"""
from __future__ import annotations

import gc
import os
import sys
import threading
import time
from types import SimpleNamespace

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, ROOT)
sys.path.insert(0, os.path.join(ROOT, "tests"))
import test_ui_smoke as U  # noqa: E402  (first: it redirects the data dir)

import config_store  # noqa: E402
import main  # noqa: E402
import reopen  # noqa: E402
import sweep_dialog  # noqa: E402
from test_engine_switch import Env  # noqa: E402

PASSES = 0
FAILS: list[str] = []


def check(cond: object, msg: str) -> None:
    global PASSES
    if cond:
        PASSES += 1
    else:
        FAILS.append(msg)
        print(f"FAIL: {msg}")


def _app():
    app, det, ep = U.new_app()
    exits: list = []
    app._finish_exit = lambda: exits.append(1)
    app._can_relaunch = True
    return app, det, ep, exits


def _arm_recorder(app) -> list[bool]:
    calls: list[bool] = []
    app.watch.arm_memory = lambda want: calls.append(bool(want))
    return calls


# ------------------------------------------------------------------------------------------------ memory watch
def test_memory_watch_arming() -> None:
    app, det, ep = U.new_app()
    try:
        U.to_active(app, ep)
        U.pump(app, 0.2)
        check(app.state_name == main.ACTIVE and app.loaded is True, "serving, model loaded")
        calls = _arm_recorder(app)
        # the health check did not answer: loaded comes back as None
        ep.status_value = dict(U.active_status(), loaded=None)
        app.on_status(ep.status())
        U.pump(app, 0.1)
        check(app.loaded is True and app.state_name == main.ACTIVE,
              f"an unanswered health check does not change what is known (loaded={app.loaded})")
        check(False not in calls, f"...and never disarms the memory watch ({calls})")
        # a real change still gets through
        ep.status_value = U.active_status(loaded=False)
        app.on_status(ep.status())
        U.pump(app, 0.1)
        check(app.loaded is False and calls and calls[-1] is False, f"loaded False is a change: disarmed ({calls})")
        # unknown while NOT known (nothing to keep): stays unknown
        app.loaded = None
        app.on_status(dict(U.active_status(), loaded=None))
        check(app.loaded is None, "unknown stays unknown when nothing was known")

        # the tick arms only while serving, whatever a left-over `loaded` says
        calls.clear()
        app.loaded = True
        app.state_name = main.STOPPING
        app._tick()
        check(calls and calls[-1] is False, f"tick while STOPPING with loaded=True: not armed ({calls})")
        app.state_name = main.IDLE
        calls.clear()
        app._tick()
        check(calls and calls[-1] is False, f"tick while IDLE with a stale loaded=True: not armed ({calls})")
        app.state_name = main.ACTIVE
        calls.clear()
        app._tick()
        check(calls and calls[-1] is True, f"tick while serving and loaded: armed ({calls})")

        # start/stop returned False: nothing is known about the model any more
        app.loaded = True
        ep.status_value = dict(U.IDLE_STATUS)
        app._reconcile_now()
        check(app.loaded is None and app.state_name == main.IDLE, "reconcile: loaded is unknown again")
        U.pump(app, 0.4)
    finally:
        app.destroy()


# ------------------------------------------------------------------------------------------------ tick + gc
def test_tick_collects_after_an_error() -> None:
    app, det, ep = U.new_app()
    orig = main.gc.collect
    n = [0]
    try:
        def boom() -> None:
            raise RuntimeError("telemetry broke")
        app._update_telemetry = boom
        main.gc.collect = lambda *a, **k: (n.__setitem__(0, n[0] + 1), 0)[1]
        before = app._tick_id
        try:
            app._tick()
            raised = False
        except RuntimeError:
            raised = True
        check(raised and n[0] == 1, f"a tick step that raises: garbage is still collected ({raised}, {n[0]})")
        check(app._tick_id != before, "...and the next tick is still scheduled")
    finally:
        main.gc.collect = orig
        app.destroy()
        gc.collect()


# ------------------------------------------------------------------------------------------------ ready
def test_ready_status_off_the_tk_thread() -> None:
    app, det, ep = U.new_app()
    try:
        threads: list[str] = []
        orig_status = ep.status

        def status() -> dict:
            threads.append(threading.current_thread().name)
            return orig_status()
        ep.status = status
        det.cands = []                                   # nothing to close: Turn on goes straight to the server
        app.on_toggle()
        check(U.pump_until(app, lambda: len(ep.start_calls) == 1, 4.0), "the start was requested")
        threads.clear()
        ep.status_value = dict(U.active_status(), adopted=True)
        app._gpu_fit_pre = True
        U.fire(ep.start_calls[-1][0])                    # on_ready, from a worker as the manager does
        check(U.pump_until(app, lambda: app.state_name == main.ACTIVE and app.model_id == "swift-test-1", 4.0),
              f"ready -> serving, model id from the status ({app.state_name}, {app.model_id})")
        check(threads and "MainThread" not in threads, f"status() ran on workers only ({threads})")
        check(app._gpu_fit_pre is False, "an adopted server: the GPU pre-check's answer is dropped")
        app._gpu_fit_pre = True
        app._ready_status(U.active_status())
        check(app._gpu_fit_pre is True, "a server we started: the answer is kept")
    finally:
        app.destroy()


# ------------------------------------------------------------------------------------------------ engine switch
def test_switch_waits_for_pending_stop() -> None:
    with Env() as env:
        app, det, ep, exits = _app()
        try:
            U.to_active(app, ep)
            U.pump(app, 0.3)
            app._stop_pending, app._idle_since = ("off", None), None      # "Turns off after this reply"
            app._apply_state()
            stops = len(ep.stop_calls)
            note = app.set_backend("llama_cpp")
            U.pump(app, 0.6)
            check(isinstance(note, str) and len(ep.stop_calls) == stops and app.state_name == main.ACTIVE
                  and app._stop_pending == ("off", None) and app._switch_to == "llama_cpp",
                  f"the switch waits with the pending turn off: no stop yet, nothing forced "
                  f"({len(ep.stop_calls) - stops} stops, pending {app._stop_pending})")
            app._switch_at -= 10.0
            app._engine_switch_check()
            check(app._switch_to == "llama_cpp" and not env.saved, "still waiting after the grace: not dropped")
            app._run_pending(force=False)                # the reply finished
            check(U.pump_until(app, lambda: len(ep.stop_calls) == stops + 1, 3.0) and ep.stop_calls[-1][1] is False,
                  "the reply finished: the normal (not forced) Turn off")
            ep.status_value = dict(U.IDLE_STATUS)
            U.fire(ep.stop_calls[-1][0], U.stop_result())
            check(U.pump_until(app, lambda: bool(exits), 8.0) and len(env.saved) == 1
                  and env.saved[0]["backend"] == "llama_cpp" and env.relaunched == 1,
                  f"then saved and restarted ({len(env.saved)}, {env.relaunched}, {exits})")
        finally:
            app.destroy()
    # a queued MODEL switch is replaced by a plain turn off; cancelling the wait drops the engine switch
    with Env() as env:
        app, det, ep, exits = _app()
        try:
            U.to_active(app, ep)
            U.pump(app, 0.3)
            app._stop_pending, app._idle_since = ("switch", object()), None
            app._apply_state()
            stops = len(ep.stop_calls)
            app.set_backend("llama_cpp")
            U.pump(app, 0.6)
            check(app._stop_pending == ("off", None) and len(ep.stop_calls) == stops,
                  f"a queued model switch becomes a turn off, still waiting ({app._stop_pending})")
            app.cancel_pending_stop()
            app._switch_at -= 10.0
            app._engine_switch_check()
            check(app._switch_to is None and app.state_name == main.ACTIVE and not env.saved and not exits,
                  "Cancel on the waiting line: the engine switch is dropped, still serving")
        finally:
            app.destroy()


def test_switch_restarts_after_reopen() -> None:
    with Env() as env:
        app, det, ep, exits = _app()
        try:
            U.to_active(app, ep)
            U.pump(app, 0.3)
            started: list = []
            app._reopen_worker = lambda auto_reopen=True: started.append(auto_reopen)   # a reopen still running
            app.set_backend("llama_cpp")
            U.pump_until(app, lambda: app.state_name == main.STOPPING, 3.0)
            ep.status_value = dict(U.IDLE_STATUS)
            U.fire(ep.stop_calls[-1][0], U.stop_result())
            U.pump_until(app, lambda: bool(started), 3.0)
            U.pump(app, 2.0)
            check(started and not env.saved and not exits and app._switch_after_reopen,
                  f"while the closed apps are still being reopened: no save, no restart ({len(env.saved)}, {exits})")
            app._reopen_done([], [])
            check(U.pump_until(app, lambda: bool(exits), 6.0) and len(env.saved) == 1 and env.relaunched == 1
                  and not app._switch_after_reopen, f"reopen finished: saved and restarted ({len(env.saved)}, {exits})")
        finally:
            app.destroy()


# ------------------------------------------------------------------------------------------------ reopen
def test_reopen_keeps_what_was_not_started() -> None:
    app, det, ep = U.new_app()
    orig = (reopen.load_pending, reopen.classify, reopen.reopen, reopen.save_pending, reopen.clear_pending)
    saved: list[list[str]] = []
    cleared = [0]
    done: list[tuple] = []
    try:
        recs = [reopen.LaunchRecord(name=n, exe=f"C:\\Apps\\{n}.exe") for n in ("a", "b", "c")]
        game = reopen.LaunchRecord(name="g", exe="C:\\Games\\g.exe", category="game")
        reopen.load_pending = lambda: recs + [game]
        reopen.classify = lambda records: (list(recs), [game], [])
        reopen.save_pending = lambda rs: saved.append([r.name for r in rs])
        reopen.clear_pending = lambda: cleared.__setitem__(0, cleared[0] + 1)
        app._reopen_done = lambda results, manual: done.append((results, manual))
        # interrupted after the first app (Quit / restart sets the stop event)
        reopen.reopen = lambda records, **k: [
            {"name": "a", "ok": True, "reason": "started", "status": "started"},
            {"name": "b", "ok": False, "reason": "cancelled", "status": "cancelled"},
            {"name": "c", "ok": False, "reason": "cancelled", "status": "cancelled"}]
        app._reopen_worker(True)
        U.pump(app, 0.2)
        check(saved == [["b", "c", "g"]] and not cleared[0],
              f"interrupted: the apps not started yet stay pending, with the game ({saved}, cleared {cleared[0]})")
        check(done and [d["name"] for d in done[-1][1]] == ["b", "c", "g"], "...and are offered")
        # a finished run with no game leaves nothing
        saved.clear()
        reopen.classify = lambda records: (list(recs), [], [])
        reopen.reopen = lambda records, **k: [{"name": n, "ok": True, "reason": "started", "status": "started"}
                                              for n in ("a", "b", "c")]
        app._reopen_worker(True)
        U.pump(app, 0.2)
        check(not saved and cleared[0] == 1, f"finished: the pending file is cleared ({saved}, {cleared[0]})")
    finally:
        (reopen.load_pending, reopen.classify, reopen.reopen, reopen.save_pending, reopen.clear_pending) = orig
        del app._reopen_done
        app.destroy()


def test_turn_on_stops_reopen() -> None:
    """Review finding: Turn on while the apps closed for the engine are still being reopened stops the reopening
    before the next app (they would take back the RAM the load needs); the rest stay pending for the next Turn off
    and no Reopen offer is put over the start."""
    app, det, ep = U.new_app()
    orig = (reopen.load_pending, reopen.classify, reopen.reopen, reopen.save_pending, reopen.clear_pending)
    saved: list[list[str]] = []
    seen: dict = {}
    try:
        recs = [reopen.LaunchRecord(name=n, exe=f"C:\\Apps\\{n}.exe") for n in ("a", "b", "c")]
        reopen.load_pending = lambda *a, **k: list(recs)
        reopen.classify = lambda records: (list(recs), [], [])
        reopen.save_pending = lambda rs: saved.append([r.name for r in rs])
        reopen.clear_pending = lambda: saved.append([])

        def slow(records, stop_evt=None, **k):           # 'a' started, then waits before 'b' (the stagger)
            seen["evt"] = stop_evt
            stopped = stop_evt is not None and stop_evt.wait(5.0)
            rest = {"ok": False, "reason": "cancelled", "status": "cancelled"} if stopped else \
                {"ok": True, "reason": "started", "status": "started"}
            return [{"name": "a", "ok": True, "reason": "started", "status": "started"},
                    dict(rest, name="b"), dict(rest, name="c")]
        reopen.reopen = slow
        app._reopen_stop = threading.Event()             # as _on_stopped does for each reopen run
        app._reopening = True
        app._run_worker("t-reopen", app._reopen_worker, True)
        check(U.pump_until(app, lambda: "evt" in seen, 3.0), "the reopen run is under way")
        n = len(ep.start_calls)
        app.turn_on(skip_sweep=True)
        check(seen["evt"] is not None and seen["evt"].is_set() and not app._stop_evt.is_set(),
              "Turn on sets this reopen run's stop event (not the app's)")
        check(U.pump_until(app, lambda: not app._reopening, 5.0), "the reopen run ends")
        check(saved == [["b", "c"]], f"the apps not reopened yet stay pending ({saved})")
        check(app._reopen_offer == [] and app.state_name == main.STARTING and len(ep.start_calls) == n + 1,
              f"no Reopen offer over the start; the start goes on ({app._reopen_offer}, {app.state_name})")
        fresh = app._reopen_stop
        app._reopen_done([], [{"name": "late", "exe": "C:\\x.exe"}])
        check(app._reopen_offer == [], "an offer that arrives while not idle is not set")
        check(fresh is app._reopen_stop, "the run's event is replaced only when the next reopen run begins")
    finally:
        (reopen.load_pending, reopen.classify, reopen.reopen, reopen.save_pending, reopen.clear_pending) = orig
        app.destroy()


def test_system_reads_off_the_tk_thread() -> None:
    """Review finding: the port probe + process scan behind a pending launcher, the launcher-file parsing of the
    automatic model-menu refresh and the pending-reopen file read no longer run on the Tk thread."""
    app, det, ep = U.new_app()
    tk_thread = threading.current_thread()
    asked: list[str] = []
    real = (ep.is_running, ep.protected_pids, app.engine.apply_launcher, reopen.load_pending)
    applied: list = []
    def ask(result):                       # the RAM breakdown's own worker (hc-ram) also reads the pids: not counted
        if threading.current_thread().name != "hc-ram":
            asked.append(threading.current_thread().name)
        return result
    try:
        ep.is_running = lambda: ask(real[0]())
        ep.protected_pids = lambda: ask({4242})
        app.engine.apply_launcher = lambda cfg, info: applied.append(info.file_name)
        info = SimpleNamespace(file_name="run-x.bat", path=r"C:\x\run-x.bat", model_name="m", port=8081,
                               summary=lambda: "m · port 8081")
        # 1. IDLE with a pending launcher: asked on a worker, applied when the answer lands
        app._pending_launcher = info
        app._set_state("ERROR")
        check(not applied and app._pending_launcher is info, "nothing applied inside _set_state itself")
        check(U.pump_until(app, lambda: bool(applied), 3.0) and app._pending_launcher is None
              and asked and tk_thread.name not in asked, f"asked on a worker, then applied ({asked}, {applied})")
        # 2. a stale answer (the state changed meanwhile) is dropped; Strata on the old port: it waits
        applied.clear()
        app._pending_launcher = info
        app._set_state("IDLE")
        app._state_seq += 1                               # as if the state changed before the answer landed
        U.pump(app, 0.5)
        check(not applied and app._pending_launcher is info, "an answer for an earlier state is not used")
        ep.status_value = U.active_status()
        app._set_state("ERROR")
        U.pump(app, 0.5)
        check(not applied and app._pending_launcher is info, "Strata on the old port: the launcher waits")
        ep.status_value = dict(U.IDLE_STATUS)
        # 3. a stop that released the port applies it at once, without asking
        asked.clear()
        app.state_name = main.STOPPING
        app._set_state(main.IDLE, port_free=True)
        check(applied == ["run-x.bat"] and app._pending_launcher is None and not asked,
              f"a released stop: applied at once, nothing probed ({asked})")
        # 4. Turn on with a launcher still pending: the check runs on a worker, the scan follows its answer
        applied.clear()
        asked.clear()
        app._pending_launcher = info
        app.turn_on(skip_sweep=True)
        # (the worker may already have asked by now - it runs at once on its own thread - but never this thread)
        check(app.state_name == main.STARTING and not applied and tk_thread.name not in asked,
              f"Turn on returns before the check ({app.state_name}, {applied}, {asked})")
        check(U.pump_until(app, lambda: bool(applied), 3.0) and tk_thread.name not in asked,
              f"...which runs on a worker; applied before the start ({asked})")
        app._start_token += 1
        app._start_phase = None
        app._set_state("IDLE")
        U.pump(app, 0.3)
        # 5. the automatic model-menu refresh parses on a worker; an older answer never overwrites a newer one
        parsed: list[str] = []
        app.engine.list_launchers = lambda cfg: ["run-a.bat", "run-b.bat"]
        app.engine.read_launcher = lambda p: (parsed.append(threading.current_thread().name),
                                              SimpleNamespace(model_name=p[4], file_name=p))[1]
        try:
            app._launchers = []
            app._refresh_launchers(wait=False)
            seq = app._launchers_seq
            check(app._launchers == [], "wait=False returns before the list is read")
            check(U.pump_until(app, lambda: len(app._launchers) == 2, 3.0) and parsed and tk_thread.name not in parsed,
                  f"read on a worker ({parsed})")
            app._launchers_seq = seq + 5                  # a newer request: the late answer must be dropped
            app._launchers = []
            app._refresh_launchers(wait=False)
            app._launchers_seq += 1
            U.pump(app, 0.5)
            check(app._launchers == [], "a stale list answer is dropped")
        finally:
            del app.engine.list_launchers, app.engine.read_launcher
        # 6. idle auto-off and a game stop say whether closed apps wait without reading state.json
        def no_read(*a, **k):
            raise AssertionError("state.json read on the Tk thread")
        reopen.load_pending = no_read
        app._reopen_pending = True
        U.to_active(app, ep)
        app._busy_activity = lambda: None
        app._metrics_fails = 0
        check(app._idle_off(30) and app._stop_toast is None and "(Reopen)" in str(ep.next_toast or ""),
              f"idle auto-off: the toast names the waiting apps, no file read ({getattr(ep, 'next_toast', None)!r})")
        del app._busy_activity
    finally:
        ep.is_running, ep.protected_pids, app.engine.apply_launcher, reopen.load_pending = real
        app._pending_launcher = None
        app.destroy()


def test_cancel_start_waits_for_the_arm() -> None:
    """Review finding: cancelling a start (a game started) while the start dialog has only just opened must not
    close it in its first 0.4 s; it closes once armed, and its late answer does not touch a newer dialog."""
    app, det, ep = U.new_app()
    real_arm = sweep_dialog.ARM_S
    try:
        sweep_dialog.ARM_S = 0.4
        app.turn_on()
        check(U.pump_until(app, lambda: isinstance(app.dialog, sweep_dialog.SweepDialog), 3.0), "the start dialog")
        dlg = app.dialog
        dlg._armed_at = time.monotonic() + 0.4                  # as if it had just opened
        app.cancel_start()
        check(app.state_name == main.IDLE and not dlg._decided and dlg.winfo_exists(),
              "cancelled at once, but the fresh dialog is not closed inside its first 0.4 s")
        newer = SimpleNamespace(winfo_exists=lambda: True, lift=lambda: None, focus_force=lambda: None)
        app.dialog = newer                                       # e.g. a dialog opened meanwhile
        check(U.pump_until(app, lambda: dlg._decided, 2.0), "it closes once armed")
        U.pump(app, 0.2)
        check(app.dialog is newer, "its late answer leaves the newer dialog alone")
        app.dialog = None
    finally:
        sweep_dialog.ARM_S = real_arm
        app.destroy()


def test_dialog_does_not_hide_a_dead_engine() -> None:
    """Review finding: with a dialog open the monitor's readings were ignored, so an engine that crashed under
    Settings kept saying Serving; and the engine switch assumed Settings closed when it was asked to."""
    app, det, ep = U.new_app()
    alive = [True]
    closes = [0]

    def close() -> None:                                     # the first close is deferred (still arming)
        closes[0] += 1
        if closes[0] >= 2:
            alive[0] = False
    fake = SimpleNamespace(winfo_exists=lambda: alive[0], close=close, lift=lambda: None, focus_force=lambda: None)
    try:
        U.to_active(app, ep)
        app.dialog = fake
        app.on_status(U.active_status(model="other-model"))
        check(app.state_name == main.ACTIVE and app.model_id != "other-model",
              "under a dialog a serving engine's changes still wait for it")
        app.on_status(dict(U.IDLE_STATUS))
        app.on_status(dict(U.IDLE_STATUS))
        check(app.state_name == main.IDLE, f"...but an engine that went away is shown as off ({app.state_name})")
        saves: list = []
        app._engine_switch_save = lambda: saves.append(1)
        app._switch_to, app._switch_at = "llama_cpp", time.monotonic()
        app._engine_switch_begin()
        check(not saves and closes[0] == 1, "Settings did not close yet: the switch waits for it")
        check(U.pump_until(app, lambda: bool(saves), 3.0) and closes[0] >= 2, "it goes on once Settings has closed")
    finally:
        app.dialog = None
        app._switch_to = None
        del app._engine_switch_save
        app.destroy()


def test_launcher_save_is_one_locked_update() -> None:
    """Review finding: saving a launcher did load -> change -> save of config.json by hand, so a save by another
    thread in between was overwritten. It now goes through config_store.update (one locked step), on a worker."""
    app, det, ep = U.new_app()
    calls: list = []
    got: list = []
    had = hasattr(config_store, "update")
    real_update = getattr(config_store, "update", None)

    def update(fn, **k):
        disk = {"other_key": "kept"}
        fn(disk)
        calls.append((disk, threading.current_thread().name))
        return disk
    config_store.update = update
    info = SimpleNamespace(path="run-x.bat", file_name="run-x.bat")
    try:
        app.engine.apply_launcher = lambda d, i: d.update(launcher_bat=i.path)
        app._launcher_saved = lambda *a: got.append(a)
        app.save_launcher(info, lambda err: None)
        check(U.pump_until(app, lambda: bool(got), 3.0), "the save reports back")
        check(len(calls) == 1 and calls[0][0] == {"other_key": "kept", "launcher_bat": "run-x.bat"}
              and calls[0][1] != "MainThread", f"one config_store.update, on a worker, keeps the other keys ({calls})")
        check(got and got[0][1] is None, f"no error ({got[:1]})")
    finally:
        if had:
            config_store.update = real_update
        else:
            del config_store.update
        del app.engine.apply_launcher
        del app._launcher_saved
        app.destroy()


def test_not_a_game_button() -> None:
    """The game toast's "Not a game" button (agentstart://not-game): a fresh alert's exe goes on the not-a-game list,
    live and in config.json (one config_store.update on a worker); a stale one only opens the window."""
    app, det, ep = U.new_app()
    calls: list = []
    had = hasattr(config_store, "update")
    real_update = getattr(config_store, "update", None)

    def update(fn, **k):
        disk = {"game_exclude": ["Other.exe"], "port": 1}
        fn(disk)
        calls.append((disk, threading.current_thread().name))
        return disk
    config_store.update = update
    try:
        U.to_active(app, ep)
        app.cfg["game_exclude"] = []
        app.watch.game_alert = (time.monotonic(), app._start_token, "ModTool", "game", "ModTool.exe")
        app.not_game_requested()
        check(app.cfg["game_exclude"] == ["ModTool.exe"] and app.watch.game_alert is None,
              f"live list has it, the alert is dropped ({app.cfg['game_exclude']})")
        check(U.pump_until(app, lambda: bool(calls), 3.0) and calls[0][1] != "MainThread"
              and calls[0][0] == {"game_exclude": ["Other.exe", "ModTool.exe"], "port": 1},
              f"saved on a worker, added to what is on disk ({calls})")
        check("ModTool" in U.status(app) and "not treated as a game" in U.status(app), f"said so ({U.status(app)!r})")
        app.watch.game_alert = (time.monotonic(), app._start_token + 9, "Doom", "game", "Doom.exe")
        app.not_game_requested()
        U.pump(app, 0.3)
        check(len(calls) == 1 and "Doom.exe" not in app.cfg["game_exclude"], "another session's toast: nothing")
    finally:
        if had:
            config_store.update = real_update
        else:
            del config_store.update
        app.destroy()


def test_hung_own_engine_offers_turn_off() -> None:
    """Review finding (kill path): our own spawned engine alive but not answering made status() say idle, so the
    window offered Turn on (which the supervisor refuses) instead of Turn off (which it accepts)."""
    app, det, ep = U.new_app()
    alive = [True]
    ep.own_spawn_alive = lambda: alive[0]
    try:
        ep.status_value = dict(U.IDLE_STATUS)
        tick = main.TICK_MS / 1000.0                         # the monitor reads the status once per tick
        check(U.pump_until(app, lambda: app.state_name == main.ACTIVE, tick + 3.0),
              f"our engine alive but silent: not shown as off ({app.state_name})")
        check(app.loaded is False and app.toggle.cget("text") == "Turn off" and "not answering" in U.status(app),
              f"shown as loading, the button offers Turn off, the line says why ({U.status(app)!r})")
        n = len(ep.stop_calls)
        app._toggle_at = 0.0
        app.on_toggle()
        check(U.pump_until(app, lambda: len(ep.stop_calls) > n, main.IDLE_GRACE_S + 3), "Turn off stops it")
        alive[0] = False                                     # the stop ended it
        U.fire(ep.stop_calls[-1][0], U.stop_result())
        check(U.pump_until(app, lambda: app.state_name == main.IDLE, 4.0) and app.toggle.cget("text") == "Turn on",
              f"gone: off again ({app.state_name})")
        U.pump(app, tick + 1.0)
        check(app.state_name == main.IDLE, "a dead engine stays off")
    finally:
        del ep.own_spawn_alive
        app.destroy()


# ------------------------------------------------------------------------------------------------ sweep dialog
def test_sweep_dialog_clicks() -> None:
    app, det, ep = U.new_app()
    try:
        rec: list = []
        dlg = sweep_dialog.SweepDialog(app, [dict(c) for c in U.CANDS], lambda d, t: rec.append((d, t)))
        U.pump(app, 0.05)
        dlg.tk.call(dlg.protocol("WM_DELETE_WINDOW"))
        dlg._close_btn.invoke()
        U.pump(app, 0.1)
        check(not rec and dlg.winfo_exists(), f"clicks in the first {sweep_dialog.ARM_S} s are ignored ({rec})")
        U.pump(app, sweep_dialog.ARM_S + 0.2)
        dlg.tk.call(dlg.protocol("WM_DELETE_WINDOW"))
        check(not rec, "the decision does not run inside the click itself")
        dlg._close_btn.invoke()                          # a second click before the first one ran
        U.pump(app, 0.2)
        check(rec == [("cancel", [])], f"one loop turn later: decided exactly once, the first click wins ({rec})")
        # called by the app itself (cancel during a start): at once, as before
        rec.clear()
        dlg = sweep_dialog.SweepDialog(app, [dict(c) for c in U.CANDS], lambda d, t: rec.append((d, t)))
        U.pump(app, 0.6)
        dlg._decide("start_only")
        check(rec == [("start_only", [])], f"_decide() from code is immediate ({rec})")
        U.pump(app, 0.2)
    finally:
        app.destroy()


def run() -> int:
    for t in (test_memory_watch_arming, test_tick_collects_after_an_error, test_ready_status_off_the_tk_thread,
              test_switch_waits_for_pending_stop, test_switch_restarts_after_reopen,
              test_reopen_keeps_what_was_not_started, test_turn_on_stops_reopen,
              test_system_reads_off_the_tk_thread, test_cancel_start_waits_for_the_arm,
              test_dialog_does_not_hide_a_dead_engine, test_launcher_save_is_one_locked_update, test_not_a_game_button,
              test_hung_own_engine_offers_turn_off,
              test_sweep_dialog_clicks):
        print(f"-- {t.__name__}")
        try:
            t()
        except Exception as exc:  # noqa: BLE001
            import traceback
            traceback.print_exc()
            FAILS.append(f"{t.__name__}: {type(exc).__name__}: {exc}")
    print(f"\n{PASSES} checks passed, {len(FAILS)} failed")
    return 1 if FAILS else 0


if __name__ == "__main__":
    os.chdir(ROOT)
    assert config_store.DATA_DIR is not None
    sys.exit(run())
