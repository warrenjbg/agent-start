//! Game, memory, and idle auto-off watchers, toast action dispatch, [`WatchHost`] implementation, and Hermes alias
//! sync for [`EngineCtl`].

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use agent_start_core::alias_controller::AliasView;
use agent_start_core::config_store;
use agent_start_core::idle_watch;
use agent_start_core::metrics_store::MetricsSample;
use agent_start_core::server_manager::StopResult;
use agent_start_core::toasts::ToastAction;
use agent_start_core::watch_controller::{HostState, Src, WatchController, WatchHost};
use agent_start_system::toasts::OnAction;

use crate::watchers::{WatchEv, wall_now};

use super::{EngineCtl, Ev, Ui};

/// A stop for a game / memory waits until the model has been idle this long (main.IDLE_GRACE_S)...
pub(super) const IDLE_GRACE_S: f64 = 6.0;
/// ...and runs anyway after this many failed polls (a game may have pushed the engine into swap).
pub(super) const GAME_STOP_METRICS_FAILS: u32 = 5;
/// Without polls (an engine without a poller) a game stop the engine refused as busy is tried again this
/// often, from the status ticks.
pub(super) const GAME_STOP_RETRY_S: f64 = 10.0;

/// This app's environment as text (for finding hermes.exe; values that are not Unicode are read lossily).
pub(super) fn app_env() -> Vec<(String, String)> {
    std::env::vars_os().map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())).collect()
}

impl EngineCtl {
    /// What the watchers found, then arm / disarm them for the state now and deliver what was held back (main's
    /// tick: arm_memory + deliver_queued every second).
    pub(super) fn drain_watch(&mut self) {
        let evs: Vec<WatchEv> = self.watch_rx.as_ref().map(|rx| rx.try_iter().collect()).unwrap_or_default();
        for ev in evs {
            self.with_watch(|w, h| match ev {
                WatchEv::Game(g) => {
                    let (title, ram) = (g.title.clone(), g.ram_mb);
                    w.on_game_started(h, &title, ram, Some(Src::Game(g)));
                }
                WatchEv::Mem(r) => {
                    let (title, ram, why) = (r.title.clone(), r.ram_mb, r.why());
                    w.on_memory_app(h, &title, ram, &why, Some(Src::App(r)));
                }
                WatchEv::Closed(t, _secs) => {
                    w.on_resume_closed(h, &t)
                }
            });
        }
        if self.ui != Ui::Serving {
            self.game_stop = None; // a game stop belongs to the serving run it was asked in
        }
        if !matches!(self.ui, Ui::Serving | Ui::Stopping) {
            self.clear_busy_state(); // the busy question and a waiting stop belong to the run too
        }
        self.with_watch(|w, h| {
            w.arm(h);
            w.deliver_queued(h);
        });
    }

    /// What was clicked on a toast (only [`ToastAction`]s ever arrive): the watch controller decides, as for
    /// Python's agentstart:// buttons; a button of an old toast only opens the window.
    pub(super) fn drain_toasts(&mut self) {
        while let Ok(a) = self.toast_rx.try_recv() {
            match a {
                ToastAction::GameOff => self.with_watch(|w, h| w.game_off_requested(h)),
                ToastAction::ResumeOn => self.with_watch(|w, h| w.resume_on_requested(h)),
                ToastAction::NotGame => {
                    let mut exe = None;
                    self.with_watch(|w, h| exe = w.take_not_game(h));
                    if let Some(exe) = exe {
                        self.not_a_game(&exe);
                    }
                }
                ToastAction::Open => self.show_window_req = true,
                ToastAction::Restart => {
                    self.show_window_req = true;
                    self.restart_after_crash(false);
                }
            }
        }
    }

    /// The game toast's "Not a game": that program goes on the not-a-game list (config.json, as Settings writes
    /// it), and the running game watch uses the new list from its next pass (as Python's live config).
    fn not_a_game(&mut self, exe: &str) {
        let write = crate::settings_ctl::not_game_write(exe.to_string(), true);
        let res = config_store::update::<config_store::ConfigError>(&self.home.join("config.json"), |c| {
            write(c);
            Ok(())
        });
        let short = agent_start_core::watch_controller::short(exe, 30);
        match res {
            Ok(_) => {
                self.note = Some(format!("{short} is not treated as a game any more"));
                self.config_changed();
            }
            Err(e) => self.note = Some(format!("Not saved ({short} is not a game): {e:?}")),
        }
    }

    /// Run `f` with the controller and this app as its host (the controller is out of `self` meanwhile).
    pub(super) fn with_watch(&mut self, f: impl FnOnce(&mut WatchController, &mut EngineCtl)) {
        let mut w = std::mem::replace(&mut self.watch, WatchController::new(&serde_json::Value::Null));
        w.now_wall = wall_now();
        f(&mut w, self);
        self.watch = w;
        if std::mem::take(&mut self.watch_reset) {
            self.watch.new_session();
        }
    }

    /// Every status poll while serving: bring Hermes' alias in step when the served model or port is new this run
    /// (hermes_alias decides how hermes runs; this only starts the one worker).
    pub(super) fn alias_check(&mut self) {
        self.default_check();
        let supported = self.mgr.as_ref().is_some_and(|m| m.engine().id() == "llama_cpp");
        let view = AliasView {
            active: self.ui == Ui::Serving,
            loaded: self.loaded,
            model_id: self.model.as_deref(),
            port: self.cfg.get("port").and_then(serde_json::Value::as_i64),
            supported,
            destroyed: false,
        };
        let find = || agent_start_core::hermes_alias::find_hermes(&app_env(), &|p| Path::new(p).is_file());
        if self.hermes_default.busy {
            return; // one hermes writer at a time: the alias waits for the default model's update
        }
        let Some(job) = self.alias.check(&view, &find) else { return };
        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name("hermes-alias".into())
            .spawn(move || {
                use agent_start_core::hermes_alias::{Ctx, TIMEOUT_S, sync_alias};
                let env = app_env();
                let cwd = std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
                let exists = |p: &str| Path::new(p).is_file();
                let ctx = Ctx {
                    runner: &agent_start_system::hermes::WinRunner,
                    exists: &exists,
                    env: &env,
                    timeout_s: TIMEOUT_S,
                    cwd: &cwd,
                };
                let res = sync_alias(&job.model, &job.url, Some(&job.exe), &ctx);
                let _ = tx.send(Ev::Alias(job.model, res));
            })
            .expect("hermes-alias thread");
    }

    /// A start (ours, or an engine found running): a new serving session for the alerts.
    pub(super) fn new_start(&mut self) {
        self.start_token += 1;
        self.watch_reset = true;
        self.game_stop = None;
        self.loaded = None; // the last run's "loaded" says nothing about this one
        // a start discards the apps kept closed by a game / idle stop (Python: the Reopen offer goes), and a reopen
        // still running stops: the apps it has not started yet would take the memory back from the engine
        self.records.clear();
        self.reopen_stop.store(true, Ordering::SeqCst);
    }

    /// A stop that did not release the model leaves no toast wording behind for the user's own next Turn off.
    pub(super) fn clear_stop_toast(&self) {
        if let Some(m) = &self.mgr {
            m.clear_next_toast();
        }
    }

    /// Every poll while a game / memory stop waits: run it once the model has been idle for IDLE_GRACE_S (or the
    /// engine's longer grace), or at once when the polls keep failing (the game may have pushed it into swap).
    pub(super) fn check_game_stop(&mut self) {
        if self.game_stop.is_none() || self.ui != Ui::Serving {
            return;
        }
        if !self.polled {
            // no idle signal: a stop refused as busy is tried again after GAME_STOP_RETRY_S
            if self.game_idle_since.is_none_or(|t| t.elapsed().as_secs_f64() >= GAME_STOP_RETRY_S) {
                self.run_game_stop();
            }
            return;
        }
        if self.metrics_fails > 0 {
            if self.metrics_fails >= GAME_STOP_METRICS_FAILS {
                self.run_game_stop();
            }
            return;
        }
        if self.metrics.activity().is_some() {
            self.game_idle_since = None; // busy (again): keep waiting
            return;
        }
        let grace = self.mgr.as_ref().map_or(IDLE_GRACE_S, |m| m.engine().idle_grace_s().unwrap_or(IDLE_GRACE_S));
        match self.game_idle_since {
            None => self.game_idle_since = Some(Instant::now()),
            Some(t) if t.elapsed().as_secs_f64() >= grace => self.run_game_stop(),
            Some(_) => {}
        }
    }

    /// The game / memory stop itself: the normal Turn off (not forced). The game is not covered by apps started
    /// again: the closed apps stay closed this time.
    fn run_game_stop(&mut self) {
        if self.update_installing.get() {
            return; // the installer runs and the app exits in a moment
        }
        let Some((title, reason)) = self.game_stop.take() else { return };
        self.game_idle_since = None;
        // the game's stop replaces a stop waiting for the reply, the busy question and an exit waiting on them (a
        // waiting switch is dropped)
        (self.stop_pending, self.busy_ask, self.pending_idle_since) = (None, None, None);
        self.exit_pending = false;
        let Some(m) = self.mgr.clone() else { return };
        let name = self.name.clone();
        let what = if reason == "memory" { "needed the memory" } else { "started" };
        let tail = if !self.records.is_empty() && self.reopen_after {
            format!(" The apps closed for {name} were not reopened.")
        } else {
            String::new()
        };
        let short = agent_start_core::watch_controller::short(&title, 40);
        m.set_next_toast(&format!("{name} turned off"), &format!("{short} {what} · freed {{freed}} for it.{tail}"));
        let tx = self.tx.clone();
        let started = m.stop_endpoint(
            Box::new(move |r| {
                let _ = tx.send(Ev::Stopped(r));
            }),
            false,
        );
        if !started {
            m.clear_next_toast();
            self.note = Some(format!("{name} could not be turned off for {short}"));
            return;
        }
        self.skip_reopen_once = true;
        self.last_stop_game = Some((title, reason));
        self.ui = Ui::Stopping;
        self.note = Some(format!("{short} {what}: turning {name} off"));
    }

    /// Every poll while serving (main._idle_check): count idle time; turn off once the chosen time is up. Anything
    /// unknown (no answer, no live state) counts as activity.
    pub(super) fn idle_check(&mut self, sample: Option<&MetricsSample>) {
        let live = sample.and_then(|s| s.live.as_ref());
        // a model that is not loaded (adopted mid-load, unloaded) is not "idle": unknown
        let known = live.is_some_and(|l| l.state.is_some()) && self.metrics_fails == 0 && self.loaded != Some(false);
        let busy = known
            && (live.is_some_and(|l| l.state.as_deref() != Some("idle") || l.queued != 0)
                || self.metrics.activity().is_some());
        let ids: Vec<&str> = sample.map(|s| s.requests.iter().map(|r| r.key.as_str()).collect()).unwrap_or_default();
        let now = self.t0.elapsed().as_secs_f64();
        if self.idle.observe(Some(now), self.idle_minutes, known, busy, ids) {
            self.idle_off();
        }
    }

    /// The idle time is up: the normal Turn off (not forced), not while a reply runs or the list is open. Nobody is
    /// at the PC, so the apps closed for the engine are not started again by this stop.
    pub(super) fn idle_off(&mut self) {
        // not while a reply (or an agent's tool) runs, a question waits for the user, a stop waits for the reply,
        // or the app exits (main._idle_off)
        let running = self.metrics.activity().is_some() || self.tool_wait.is_some();
        if self.ui != Ui::Serving || self.metrics_fails != 0 || running || self.sweep.is_some()
            || self.update_installing.get() || self.busy_ask.is_some() || self.stop_pending.is_some()
            || self.exit_pending || self.exit_ask
        {
            return;
        }
        let Some(m) = self.mgr.clone() else { return };
        let name = self.name.clone();
        let span = idle_watch::span(self.idle_minutes);
        let closed = !self.records.is_empty();
        let tail = if closed { format!(" The apps closed for {name} were not reopened.") } else { String::new() };
        m.set_next_toast(&format!("{name} turned off"), &format!("No requests for {span} · freed {{freed}}.{tail}"));
        self.idle.reset();
        let tx = self.tx.clone();
        let started = m.stop_endpoint(
            Box::new(move |r| {
                let _ = tx.send(Ev::Stopped(r));
            }),
            false,
        );
        if !started {
            m.clear_next_toast(); // the user's own next Turn off keeps its own wording and reopens as usual
            return;
        }
        {
            self.skip_reopen_once = true;
            self.idle_stop = true;
            self.ui = Ui::Stopping;
            self.note = Some(format!("No requests for {span}: turning {name} off"));
        }
    }
}

/// The app as the watch controller sees it (UI thread only).
impl WatchHost for EngineCtl {
    fn now(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }

    /// The controller's buttons are agentstart:// URLs (Python's protocol, registered for the Python exe): here each
    /// becomes its [`ToastAction`], which the running app receives itself; any other URL is no button.
    fn toast(&mut self, title: &str, msg: &str, buttons: Vec<(String, String)>) {
        let b: Vec<(String, ToastAction)> =
            buttons.into_iter().filter_map(|(l, u)| ToastAction::from_button(&u).map(|a| (l, a))).collect();
        let tx = self.toast_tx.clone();
        let on_action: OnAction = Arc::new(move |a| {
            let _ = tx.send(a); // the app has exited: nothing receives it
        });
        self.pc.toast(title, msg, &b, on_action);
    }

    /// Toast buttons reach this app through the toast's own Activated event while it runs.
    fn toast_buttons(&self) -> bool {
        true
    }

    /// A choice made in Settings goes to state.json (merged, the Python app's format); a failed write only loses it.
    fn save_state(&mut self, key: &str, value: serde_json::Value) {
        let path = self.home.join("state.json");
        if let Err(e) = config_store::save_state(&path, &[(key, agent_start_core::pyjson::from_serde(&value))]) {
            eprintln!("state.json: could not save {key}: {e}");
        }
    }

    fn game_dirs(&self) -> Vec<String> {
        agent_start_core::engines::cfg_list(&self.cfg, "game_dirs")
    }

    fn state(&self) -> HostState {
        match self.ui {
            Ui::Idle => HostState::Idle,
            Ui::Preparing | Ui::Starting(_) => HostState::Starting,
            Ui::Serving => HostState::Active,
            Ui::Stopping => HostState::Other,
        }
    }

    fn loaded(&self) -> Option<bool> {
        self.loaded
    }

    fn start_phase_server(&self) -> bool {
        matches!(self.ui, Ui::Starting(_))
    }

    fn start_token(&self) -> u64 {
        self.start_token
    }

    fn exit_pending(&self) -> bool {
        self.exit_pending
    }

    fn destroyed(&self) -> bool {
        false
    }

    fn blocked(&self) -> bool {
        self.sweep.is_some() || self.update_installing.get()
    }

    fn engine_name(&self) -> String {
        self.name.clone()
    }

    fn engine_configured(&self) -> bool {
        self.mgr.is_some()
    }

    fn engine_mb(&self) -> Option<f64> {
        (self.engine_mb > 0.0).then_some(self.engine_mb)
    }

    /// The apps the last sweep closed were kept (a game / idle stop): a start without the user would lose them.
    fn reopen_waiting(&self) -> bool {
        // with "Reopen closed apps" off the kept apps are the one-click offer, which a start would drop too
        self.ui == Ui::Idle && !self.records.is_empty()
    }

    /// The safe Turn off for that game / app: the current reply finishes first, no dialog (the user is in the
    /// game). Without polls there is no idle signal to wait for: it runs at once.
    fn request_stop(&mut self, title: &str, reason: &str) {
        if self.ui != Ui::Serving || self.game_stop.is_some() {
            return;
        }
        self.game_stop = Some((title.to_string(), reason.to_string()));
        self.game_idle_since = None;
        if !self.polled || self.metrics_fails > 0 {
            self.run_game_stop();
            return;
        }
        let name = &self.name;
        let what = if reason == "memory" { "needs the memory" } else { "started" };
        let short = agent_start_core::watch_controller::short(title, 26);
        self.note = Some(format!("{short} {what}: turning {name} off when the reply finishes"));
    }

    /// A game started while the engine was still loading: cancel the load (the normal stop of a start).
    fn cancel_start(&mut self) -> bool {
        let Some(m) = self.mgr.clone() else { return false };
        if !matches!(self.ui, Ui::Starting(_)) {
            return false;
        }
        self.abandon_queued_switch();
        if self.fit_pending.take().is_some() {
            // still in the GPU-fit pre-check: nothing was launched, and its answer now launches nothing (Python's
            // cancel_start bumps the start token). It ends as a cancelled start does (the next drain): the turn-on
            // is offered once the game closes, and the closed apps are not started again over the game.
            self.ui = Ui::Stopping;
            self.skip_reopen_once = true;
            let r = StopResult { ok: true, released: false, port_released: true, killed_pids: Vec::new(),
                                 ram_freed_mb: 0.0, unload: "skipped".into(), error: None, cancelled_start: true };
            let _ = self.tx.send(Ev::Stopped(r));
            return true;
        }
        let tx = self.tx.clone();
        let started = m.stop_endpoint(
            Box::new(move |r| {
                let _ = tx.send(Ev::Stopped(r));
            }),
            false,
        );
        if started {
            self.ui = Ui::Stopping;
            self.skip_reopen_once = true; // the closed apps are not started again over the game
        }
        started
    }

    /// Turn on again after the game / app closed: without the sweep (skip_sweep) or the normal Turn on.
    fn turn_on(&mut self, skip_sweep: bool) {
        if self.ui != Ui::Idle || self.mgr.is_none() {
            return;
        }
        if skip_sweep {
            self.note = None;
            self.new_start();
            self.start_engine();
        } else {
            self.begin_turn_on();
        }
    }

    fn show_window(&mut self) {
        self.show_window_req = true;
    }
}
