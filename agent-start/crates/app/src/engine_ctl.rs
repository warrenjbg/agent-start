//! The window's side of the engine: the real supervisor (core::server_manager on system::engine_sys) behind the
//! Turn on / Turn off button. Start, stop and status run on worker threads; their results come back to the UI thread
//! as [`Ev`] through a channel the window drains. Nothing here talks to a port or ends a process itself.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_start_core::alias_controller::AliasController;
use agent_start_core::detector::App;
use agent_start_core::idle_watch::IdleWatch;
use agent_start_core::metrics_store::{MetricsSample, MetricsStore};
use agent_start_core::ram_plan::RamPlan;
use agent_start_core::server_manager::{Phase, ProcessIdentity, Status, StopResult};
use agent_start_core::sweep::{LaunchRecord, Seen, remember};
use agent_start_core::toasts::ToastAction;
use agent_start_core::watch_controller::{WatchController, WatchHost};

use crate::watchers::WatchEv;

use reopen::shown_name;
#[cfg(test)]
use watch::GAME_STOP_METRICS_FAILS;
use watch::{GAME_STOP_RETRY_S, IDLE_GRACE_S};
#[cfg(test)]
use workers::Poller;
use workers::WorkerView;

/// What the workers report to the window.
#[allow(clippy::large_enum_variant)]
pub enum Ev {
    Ready,
    StartFailed(String),
    /// the GPU-fit pre-check of start `token` answered (fits; None = no answer): the launch follows
    FitPre(u64, Option<bool>),
    Stopped(StopResult),
    Status { status: Status, engine_mb: Option<f64> },
    /// one metrics poll of the run `epoch` (None = no usable answer)
    Metrics { epoch: u64, sample: Option<MetricsSample> },
    /// the scan before a start: what could be closed, as shown, and the RAM plan's ticks
    /// (`sure`: the model's log measured what a load takes; else the plan promises no full-RAM mode)
    Scanned { apps: Vec<App>, seen: Seen, plan: Option<RamPlan>, sure: bool },
    /// the ticked apps were closed (or not): then the engine starts
    Swept(agent_start_system::sweep::CloseResult),
    /// after Turn off (or the Reopen offer): what was opened again, for the note, and the games it left (offered)
    Reopened(String, Vec<LaunchRecord>, u64),
    /// "Reopening apps 2/3 · Discord started"
    ReopenProgress(String),
    /// the read-only preview while off: what Turn on would offer to close, what the engine needs (MB), how much
    /// the apps that could close hold (MB; None: no scan), and those apps for the "Closes … first" line
    Preview(Option<String>, Option<f64>, Option<f64>, Option<PreviewApps>),
    /// one Hermes alias update finished: (the model it was for, its result)
    Alias(String, agent_start_core::hermes_alias::AliasResult),
    /// one update of Hermes' default model finished: (the model it was for, its result)
    HermesDefault(String, agent_start_core::hermes_alias::AliasResult),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Ui {
    Idle,
    /// scanning for apps to close, waiting for the user's choice, or closing them (before the start)
    Preparing,
    Starting(Instant),
    Serving,
    Stopping,
}

/// Turn on / off while the update's installer has started (main.turn_on's note while updating).
pub const INSTALLING_NOTE: &str = "Installing an update · try again after the restart";

pub struct EngineCtl {
    mgr: Option<Arc<dyn Supervisor>>,
    /// the data folder (config.json, state.json, usage.json) and what the controller does to the PC
    home: PathBuf,
    pc: Arc<dyn Pc>,
    pub setup_error: Option<String>,
    pub ui: Ui,
    /// one line for the user (an error, "busy", a refused stop); cleared by the next action
    pub note: Option<String>,
    /// set by the update controller once the installer has started (the app exits a moment later): from then on
    /// nothing turns the engine on or off, neither the button nor the watchers
    pub update_installing: Rc<Cell<bool>>,
    pub model: Option<String>,
    pub engine_mb: f64,
    pub name: String,
    /// the busy question (a stop asked for while a reply runs), open in the window: what the stop is for
    pub busy_ask: Option<StopAct>,
    /// "when it's done": the stop waiting for the model to be idle, and since when it is idle
    pub stop_pending: Option<StopAct>,
    pending_idle_since: Option<Instant>,
    /// the running stop is that waiting stop: refused as busy, it waits again instead of asking
    pending_retry: bool,
    /// the agent runs a tool between two requests (tool name, since), and how the running request looked
    tool_wait: Option<(String, Instant)>,
    req_end: Option<agent_start_core::metrics_store::RequestEnd>,
    was_busy: bool,
    /// the app exits once the running stop (or cancelled start) has finished and the apps closed for the engine were
    /// started again; the exit question is open; the window is asked to quit the app
    exit_pending: bool,
    pub exit_ask: bool,
    pub quit_req: bool,
    /// how many reopen workers run (an exit waits for them), and the running ones' stop (set by a new start)
    reopening: u32,
    reopen_stop: Arc<AtomicBool>,
    /// the running stop is the idle auto-off's: refused as busy, it gives up quietly (main._on_stopped's idle_stop)
    idle_stop: bool,
    /// the load progress and the engine log's verdict (main._log_reader), when this start was launched, whether the
    /// reading still runs, and the usual cold-load time (state.json last_cold_load_s)
    load: crate::load_watch::LoadWatch,
    launched_at: Option<Instant>,
    launched_wall: Option<std::time::SystemTime>,
    load_reading: bool,
    expected_s: f64,
    /// the last start failed: why, and the run's own log (main.show_error's "Open <file>.log")
    pub failed: Option<(String, Option<String>)>,
    /// the engine this app started stopped by itself while serving (crash recovery): what the window shows
    pub crashed: Option<Crash>,
    /// Settings: after a crash, one automatic restart (state.json "crash_restart_once", off by default); and the
    /// running start is that automatic restart (a crash of its run is never restarted automatically again)
    pub crash_restart_once: bool,
    auto_restart_run: bool,
    auto_restart_due: bool,
    /// the process this app started for the run now serving (set when it became ready; none for an adopted run,
    /// and dropped once a stop of ours ended it): only its exit is a crash. When a stop was last asked for: an
    /// exit right after it is never restarted automatically.
    run_spawn: Option<ProcessIdentity>,
    pub(super) stop_asked_at: Option<Instant>,
    /// Settings: "Reply finished" toast for a long reply while the window is not in front (state.json
    /// "reply_toast", on by default); the window is in front (main's tick sets it); the reply being timed
    pub reply_toast: bool,
    pub window_front: bool,
    reply: agent_start_core::reply_notice::ReplyWatch,
    /// the newest finished request's generated tokens, from the poll that added it (for the reply toast)
    reply_tokens: Option<i64>,
    /// the fit badge: the models' needs as read (one short-lived worker) and what the apps that could close hold
    pub fits: crate::fit_read::FitCache,
    pub closable_mb: Option<f64>,
    /// while off: what Turn on would close (the preview scan's apps and RAM plan), and the reopen's progress line
    pub preview_apps: Option<PreviewApps>,
    reopen_progress: Option<String>,
    /// a launcher or program saved in Settings while the engine runs: it applies at the next start (the file name)
    pub applies_next: Option<String>,
    /// while off: what Turn on would close ("2 apps to close · 4.1 GB · Chrome, Discord"), what the engine needs
    /// for its fast mode (MB, Strata's arena), when the last preview ran and whether one runs
    pub preview: Option<String>,
    pub need_mb: Option<f64>,
    preview_at: Option<Instant>,
    preview_busy: bool,
    tx: Sender<Ev>,
    rx: Receiver<Ev>,
    /// clicks on this run's toasts (their buttons, or the toast itself), from Windows' threads
    toast_tx: Sender<ToastAction>,
    toast_rx: Receiver<ToastAction>,
    /// the engine's pids for the RAM list (shared with the breakdown worker)
    pub pids: Arc<Mutex<Vec<u32>>>,
    /// the engine's whole tree as the supervisor knows it (its protected pids: the engine root's tree, its launcher
    /// and this app's own spawn) while it starts, runs or stops; empty while off. The breakdown worker books these
    /// and their descendants to the engine, never as apps. Read-only: display only.
    pub tree_pids: Arc<Mutex<Vec<u32>>>,
    /// the engine's monitoring data (UI thread only) and how many polls in a row failed
    pub metrics: MetricsStore,
    pub metrics_fails: u32,
    /// when the current run became ready (for "Up N min")
    pub ready_at: Option<Instant>,
    /// bumped per run: a late poll of the previous server is dropped
    epoch: Arc<AtomicU64>,
    /// the supervisor confirmed the engine's identity on its port (status Active): only then is it polled
    verified: Arc<AtomicBool>,
    /// the open sweep dialog
    pub sweep: Option<SweepChoice>,
    /// how to start again what the last sweep closed (this run only, in memory), and whether to
    records: Vec<LaunchRecord>,
    pub reopen_after: bool,
    /// Settings: Turn on skips the close-apps list when the fit check is sure the model fits (state.json
    /// "skip_sweep_when_fits", on by default)
    pub skip_sweep_fits: bool,
    /// (pid, create time) of apps this app started again: the detector offers them again (released set)
    relaunched: Arc<Mutex<Vec<(u32, f64)>>>,
    cfg: serde_json::Value,
    /// idle auto-off: the minutes chosen in the Python app's settings (state.json idle_off_min; 0 = never), and
    /// the idle time of this serving run
    idle_minutes: i64,
    idle: IdleWatch,
    t0: Instant,
    /// the next stop does not reopen (an idle auto-off: nobody is at the PC); the records are kept
    skip_reopen_once: bool,
    /// the supervisor's "a model is loaded" (None = unknown)
    loaded: Option<bool>,
    /// what happens about games / memory / "that app closed" (watch_controller), and its watcher threads' channel
    watch: WatchController,
    watch_rx: Option<Receiver<WatchEv>>,
    /// changes with every start: an alert belongs to one serving session
    start_token: u64,
    /// a new start or an adopted engine: the controller's alerts of the last session are void
    watch_reset: bool,
    /// a stop for a game / memory, waiting for the model to be idle: (title, reason) and since when it is idle
    game_stop: Option<(String, String)>,
    game_idle_since: Option<Instant>,
    /// the (title, reason) a running stop was made for (then watched for closing)
    last_stop_game: Option<(String, String)>,
    /// the metrics worker runs (only then can a game stop wait for the reply to finish)
    polled: bool,
    /// a toast button / the controller asked for the window
    pub show_window_req: bool,
    /// keeps Hermes' "llama" alias in step with the served model (state.json "hermes_alias", off by default)
    alias: AliasController,
    /// keeps Hermes' default model (model.default, provider, base_url) in step with the served model (state.json
    /// "hermes_default", on by default); and whether "Hermes not found" was told in this app run
    pub hermes_default: AliasController,
    hermes_missing_told: bool,
    /// bumped by every reload: the status / metrics workers of an older supervisor stop
    generation: Arc<AtomicU64>,
    /// a model switch asked for while serving: written to config.json once the engine stopped, then started again
    pending_switch: Option<(ConfigWrite, String)>,
    /// a model picked while the engine starts ("Switch when ready"): switched to, the normal way, once the start
    /// reaches Serving; dropped (and said so) when the start fails or is cancelled. A second pick replaces it.
    pub(crate) queued_switch: Option<(ConfigWrite, String)>,
    /// a queued pick the user's cancel (or exit) dropped: said once the engine is off (the stop's own note would
    /// overwrite it sooner)
    queued_dropped: Option<String>,
    /// an engine switch waiting for the running engine's safe stop (main.set_backend): (the change, the new name)
    pending_engine: Option<(ConfigWrite, String)>,
    /// the start after a switch adds to the apps closed for the old model (they stay closed, as in Python)
    keep_records: bool,
    /// Settings changed config.json while the engine ran: reload once it is off
    reload_when_idle: bool,
    /// usage history (usage.json) and the GPU energy meter: the joules come from the VRAM worker
    pub usage: Option<agent_start_system::usage_file::UsageFile>,
    pub energy_j: Arc<Mutex<Option<f64>>>,
    /// the VRAM worker's last reading (when, used MB, total MB) and the live GPU-fit check (llama.cpp only)
    pub vram_now: Arc<Mutex<Option<(Instant, f64, f64)>>>,
    fit: crate::fit_probe::FitProbe,
    /// the start waiting for its GPU-fit pre-check (its token), and that check's verdict: will not fully fit
    fit_pending: Option<u64>,
    fit_token: u64,
    gpu_fit_pre: bool,
    /// test switch: the pre-check runs (off for the stub-built app the tests use; the real app turns it on)
    pub fit_precheck_on: bool,
    meter: agent_start_core::usage_history::EnergyMeter,
    /// serving seconds not yet in the history, the poll they were last counted at, the model they belong to
    served_acc: f64,
    served_last: Option<f64>,
    served_model: Option<String>,
    served_epoch: u64,
    /// the watcher threads' resume watch: handed to the next set when the supervisor is rebuilt
    resume_handle: Option<crate::watchers::ResumeHandle>,
    /// the running watchers' not-a-game list (set when it is saved; they read it each pass)
    live_exclude: Option<crate::watchers::LiveExclude>,
    /// when a refused reload was last retried (Settings changed config.json while the old engine still held on)
    reload_retry_at: Option<Instant>,
}

/// The Behaviour rows' values (Settings).
pub struct Behaviour {
    pub game_action: &'static str,
    pub memory_action: &'static str,
    pub resume_action: &'static str,
    pub idle_minutes: i64,
    pub reopen_after: bool,
    pub alias: bool,
    pub alias_supported: bool,
    /// the engine reports the model's activity and its finished requests: the idle auto-off can work
    pub idle_supported: bool,
    pub engine: String,
}

/// One change to config.json (a model or engine choice), applied inside config_store's locked read-modify-write.
pub type ConfigWrite = Arc<dyn Fn(&mut agent_start_core::pyjson::PyValue) + Send + Sync>;

impl EngineCtl {
    /// Turn on, first step: scan for apps to close (worker), then the dialog or the start.
    fn begin_turn_on(&mut self) {
        self.ui = Ui::Preparing;
        self.note = None;
        self.failed = None;
        self.crashed = None;
        self.auto_restart_run = false; // restart_after_crash marks its own start after this
        self.new_start();
        let me = self.worker_view();
        std::thread::spawn(move || {
            let (apps, seen) = match me.scan() {
                Some((apps, procs)) => {
                    let seen = remember(&apps, &procs);
                    (apps, seen)
                }
                None => (Vec::new(), Seen::new()),
            };
            let plan = me.ram_plan(&apps);
            let sure = me.pc.avail_mb().and_then(|a| crate::fit_read::strata_need_now(&me.cfg, a)).is_some_and(|n| n.1);
            let _ = me.tx.send(Ev::Scanned { apps, seen, plan, sure });
        });
    }

    /// A view of what the workers need (they never touch the window's state).
    fn worker_view(&self) -> WorkerView {
        WorkerView {
            mgr: self.mgr.clone(),
            cfg: self.cfg.clone(),
            tx: self.tx.clone(),
            relaunched: self.relaunched.clone(),
            pc: self.pc.clone(),
        }
    }

    /// A start: llama.cpp's GPU-fit pre-check first (main._start_server: side by side, the tool and the server
    /// would each see the other's video memory), at most FIT_PRECHECK_WAIT_S; the launch follows its answer.
    fn start_engine(&mut self) {
        if self.mgr.is_none() {
            return;
        }
        self.gpu_fit_pre = false;
        if self.fit_precheck_on && agent_start_core::engines::backend_of(&self.cfg) == "llama_cpp" {
            self.fit_token += 1;
            let (token, pc, cfg, tx) = (self.fit_token, self.pc.clone(), self.cfg.clone(), self.tx.clone());
            let spawned = std::thread::Builder::new().name("fit-precheck".into()).spawn(move || {
                let _ = tx.send(Ev::FitPre(token, pc.fit_precheck(&cfg)));
            });
            if spawned.is_ok() {
                self.fit_pending = Some(token);
                self.ui = Ui::Starting(Instant::now());
                return;
            }
        }
        self.launch_engine();
    }

    fn launch_engine(&mut self) {
        self.fit_pending = None; // a pre-check left from another start never stands for this one
        let Some(m) = self.mgr.clone() else { return };
        let (t1, t2) = (self.tx.clone(), self.tx.clone());
        let ready = Box::new(move || {
            let _ = t1.send(Ev::Ready);
        });
        let failed = Box::new(move |e: String| {
            let _ = t2.send(Ev::StartFailed(e));
        });
        if m.start_endpoint(ready, failed) {
            self.ui = Ui::Starting(Instant::now());
            // the progress: the run's log, and the engine log from where it ends now (this run's verdict only)
            self.launched_at = Some(Instant::now());
            self.launched_wall = Some(std::time::SystemTime::now());
            self.load.start(crate::load_watch::strata_engine_log(&self.cfg), true);
            self.load_reading = true;
        } else {
            self.ui = Ui::Idle;
        }
    }

    /// The settings read at start (Null without a config.json).
    pub fn cfg(&self) -> &serde_json::Value {
        &self.cfg
    }

    /// A new run is serving (our start, or an engine found running): fresh history, fresh poll counters.
    fn new_run(&mut self) {
        self.idle.reset();
        self.clear_busy_state(); // nothing of the last run's busy question or waiting stop
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.metrics.reset();
        self.metrics_fails = 0;
        self.ready_at = Some(Instant::now());
    }

    /// Off with no engine set up (Strata without a launcher, llama.cpp without its program): the main button's
    /// words (engine.setup_action), which open the model picker instead of starting anything.
    pub fn setup_action(&self) -> Option<&'static str> {
        let m = self.mgr.as_ref().filter(|_| self.ui == Ui::Idle)?;
        if m.engine().is_configured(&self.cfg) {
            return None;
        }
        Some(if matches!(m.engine().id(), "llama_cpp" | "basalt") { "Choose model" } else { "Choose launcher" })
    }

    /// Off and nothing in between (the picker may change the engine itself only then).
    pub fn is_idle(&self) -> bool {
        self.ui == Ui::Idle
    }

    /// Turn on / Turn off. While a reply runs, Turn off asks first (busy_ask); while a stop waits for the reply to
    /// finish, the button is "Stop now" / "Switch now": that stop, forced.
    pub fn toggle(&mut self) {
        if self.update_installing.get() {
            self.note = Some(INSTALLING_NOTE.into());
            return; // the installer runs and the app exits in a moment: nothing starts or stops now
        }
        let Some(m) = self.mgr.clone() else { return };
        if matches!(self.ui, Ui::Starting(_)) {
            // the main button cancels the start: a pick waiting for it is dropped now, before a late Ready could
            // still be read as "it serves"
            self.abandon_queued_switch();
        }
        match self.ui {
            Ui::Idle if self.crashed.is_some() => self.restart_after_crash(false),
            Ui::Idle => self.begin_turn_on(),
            Ui::Preparing => {
                if self.sweep.is_some() {
                    self.sweep_cancel(); // the main button while the list is open: cancel
                }
            }
            Ui::Starting(_) if self.fit_pending.is_some() => {
                // cancelled during the GPU-fit pre-check: nothing was launched (its answer is dropped); the apps
                // closed for this start come back, as after a cancelled start
                self.fit_pending = None;
                self.ui = Ui::Idle;
                self.note = None;
                self.reopen();
            }
            Ui::Serving => {
                self.exit_pending = false; // the user's own Turn off from here on
                if let Some(act) = self.stop_pending.take() {
                    self.pending_idle_since = None;
                    if !self.execute(act.clone(), true) {
                        self.stop_pending = Some(act); // still waiting
                        self.note = Some(format!("{} could not be turned off now", self.name));
                    }
                } else if let Err(e) = self.request_stop(StopAct::Off) {
                    self.note = Some(e);
                }
            }
            Ui::Starting(_) => {
                let tx = self.tx.clone();
                if m.stop_endpoint(Box::new(move |r| {
                    let _ = tx.send(Ev::Stopped(r));
                }), false)
                {
                    self.ui = Ui::Stopping;
                    self.note = None;
                }
            }
            Ui::Stopping => {}
        }
    }

    /// Apply what the workers reported (UI thread).
    pub fn drain(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                Ev::Ready => {
                    self.ui = Ui::Serving;
                    self.run_spawn = self.mgr.as_ref().and_then(|m| m.own_spawn());
                    self.new_run();
                    // the usual load time learns from this cold load (main._on_ready)
                    let elapsed = self.launched_at.take().map_or(0.0, |t| t.elapsed().as_secs_f64());
                    if let Some(e) = crate::load_watch::learn_expected(self.expected_s, elapsed) {
                        self.expected_s = e;
                        self.save_state("last_cold_load_s", serde_json::json!((e * 10.0).round() / 10.0));
                    }
                }
                Ev::Scanned { apps, seen, plan, sure } => {
                    if self.ui != Ui::Preparing {
                        continue;
                    }
                    if self.exit_pending {
                        self.ui = Ui::Idle; // exit asked while the apps were scanned: nothing is shown or started
                        self.keep_records = false;
                        self.reopen(); // the kept apps of a model switch come back
                        continue;
                    }
                    if self.switch_before_launch() {
                        continue; // a model picked during the scan: its own turn-on (and scan) began instead
                    }
                    if !apps.is_empty() && self.sweep_skipped(plan.as_ref()) {
                        // the fit check is sure the model fits as things are: no list, nothing closed
                        self.keep_records = false; // the kept records stay as they are
                        self.start_engine();
                        continue;
                    }
                    if apps.is_empty() {
                        self.keep_records = false; // nothing to close: the kept records stay as they are
                        if plan.as_ref().is_some_and(|p| !p.enough_now) {
                            let name = &self.name;
                            self.note =
                                Some(format!("{name} will run in its slower Low-RAM mode: not enough free RAM"));
                        }
                        self.start_engine();
                        continue;
                    }
                    let ticks: Vec<u32> = match &plan {
                        Some(p) => p.preticked_pids.iter().map(|&p| p as u32).collect(),
                        None => apps.iter().filter(|a| a.preselect).map(|a| a.pid).collect(),
                    };
                    let rows = apps
                        .iter()
                        .map(|a| (a.pid, a.create_time, a.name.clone(), a.ram_mb, ticks.contains(&a.pid)))
                        .collect();
                    self.sweep = Some(SweepChoice {
                        seen,
                        rows,
                        extras: apps.iter().map(SweepExtra::of).collect(),
                        plan,
                        sure,
                    });
                }
                Ev::Swept(res) => {
                    let mut parts = Vec::new();
                    if !res.closed.is_empty() {
                        let gb = res.freed_mb / 1024.0;
                        let names: Vec<String> = res.closed.iter().map(|n| shown_name(n)).collect();
                        parts.push(format!("Closed {} · freed {gb:.1} GB", names.join(", ")));
                    }
                    for (name, _pid, why) in &res.failed {
                        parts.push(format!("{}: {why}", shown_name(name)));
                    }
                    if std::mem::take(&mut self.keep_records) {
                        // a model switch: the old model's closed apps stay listed (each exe once)
                        for r in res.records {
                            // one app once: by exe, else its app id, else its name (Python's key)
                            let key = |x: &agent_start_core::sweep::LaunchRecord| {
                                if !x.exe.is_empty() {
                                    x.exe.to_lowercase()
                                } else if let Some(a) = x.aumid.as_ref().filter(|a| !a.is_empty()) {
                                    a.to_lowercase()
                                } else {
                                    x.name.to_lowercase()
                                }
                            };
                            if !self.records.iter().any(|k| key(k) == key(&r)) {
                                self.records.push(r);
                            }
                        }
                    } else {
                        self.records = res.records;
                    }
                    if self.exit_pending {
                        // exit asked while the ticked apps were closed: nothing starts, they come back, then it quits
                        self.ui = Ui::Idle;
                        self.reopen();
                        continue;
                    }
                    if self.switch_before_launch() {
                        // a model picked while the apps closed: they stay closed, its turn-on begins (and says what
                        // was closed, as the start would have)
                        if self.ui == Ui::Preparing && !parts.is_empty() {
                            self.note = Some(parts.join(" · "));
                        }
                        continue;
                    }
                    self.start_engine();
                    if !parts.is_empty() {
                        self.note = Some(parts.join(" · "));
                    }
                }
                Ev::Reopened(text, left, token) => {
                    self.reopening = self.reopening.saturating_sub(1);
                    self.reopen_progress = None;
                    if !text.is_empty() && self.ui == Ui::Idle {
                        self.note = Some(text);
                    }
                    // the games it left are offered, unless a start came in between (that run's offer is void)
                    if self.ui == Ui::Idle && !self.exit_pending && token == self.start_token {
                        self.records.extend(left); // the games: one click away (started meanwhile: dropped)
                    }
                }
                Ev::Preview(text, need, closable, row) => {
                    self.preview_busy = false;
                    (self.preview, self.need_mb) = if self.ui == Ui::Idle { (text, need) } else { (None, None) };
                    self.closable_mb = closable;
                    self.preview_apps = row.filter(|_| self.ui == Ui::Idle);
                }
                Ev::ReopenProgress(text) => {
                    if self.ui == Ui::Idle {
                        self.reopen_progress = Some(text.clone());
                        self.note = Some(text);
                    }
                }
                Ev::Alias(model, res) => {
                    if let Some(n) = self.alias.result(&model, &res, false) {
                        self.note = Some(n.replace('\n', " · "));
                    }
                    self.alias_check(); // the model may have changed while hermes ran
                }
                Ev::HermesDefault(model, res) => {
                    self.hermes_default.busy = false;
                    if res.changed {
                        self.note = Some(format!("Hermes now uses {}", agent_start_core::text_util::short(&model, 40)));
                    }
                    // left alone: usually because Hermes is set to use something else, so Settings says it, not a note
                    self.hermes_default.why_not = agent_start_core::alias_controller::why_not(&res);
                    self.alias_check(); // the model may have changed while hermes ran
                }
                Ev::Metrics { epoch, sample } => {
                    if epoch != self.epoch.load(Ordering::SeqCst) || self.ui != Ui::Serving {
                        continue; // a late poll of another run, or the engine is no longer serving
                    }
                    // the window's figures first; nothing optional runs here yet (usage history, GPU fit: not
                    // ported), so nothing can cost the sample
                    match &sample {
                        Some(s) => {
                            let added = self.metrics.ingest(Some(s), None);
                            self.metrics_fails = 0;
                            if added > 0 {
                                self.reply_tokens = s.requests.last().and_then(|r| r.generated_tokens);
                            }
                        }
                        None => {
                            self.metrics_fails += 1;
                            self.metrics.clear_live();
                        }
                    }
                    self.usage_step(epoch, sample.as_ref());
                    self.fit_step(epoch);
                    self.track_request_end(sample.as_ref().and_then(|s| s.last_end.as_ref()));
                    // then a stop waiting for a game / memory or for the reply to finish, and the idle auto-off (all
                    // only through the normal, safe Turn off)
                    self.check_game_stop();
                    self.check_pending_stop();
                    self.idle_check(sample.as_ref());
                }
                Ev::FitPre(token, fits) => {
                    if self.fit_pending != Some(token) || !matches!(self.ui, Ui::Starting(_)) {
                        continue; // cancelled meanwhile: nothing is launched
                    }
                    self.fit_pending = None;
                    self.gpu_fit_pre = fits == Some(false);
                    if self.update_installing.get() {
                        // the installer runs now: nothing starts (the app exits in a moment; the apps closed for this
                        // start are not reopened, as with any start the installer cuts short)
                        self.ui = Ui::Idle;
                        continue;
                    }
                    self.launch_engine();
                }
                Ev::StartFailed(e) => {
                    self.ui = Ui::Idle;
                    self.note = None;
                    self.failed = Some((e, self.load.run_log()));
                }
                Ev::Stopped(r) => {
                    if r.error.as_deref() != Some("busy") {
                        // a stop of ours ran (whatever it reports): an exit of that run is never a crash
                        self.run_spawn = None;
                    }
                    let stop_game = self.last_stop_game.take();
                    let was_pending = std::mem::take(&mut self.pending_retry);
                    let was_idle_stop = std::mem::take(&mut self.idle_stop);
                    let cancel_game = self.watch.take_cancel_game();
                    if r.released || r.cancelled_start && r.ok {
                        // stopped (or a load cancelled) for a game / an app: offer the turn-on once it closes
                        let stopped_for = stop_game.as_ref().map(|g| g.0.as_str());
                        let cause = if r.cancelled_start { cancel_game.as_deref() } else { stopped_for };
                        self.watch.arm_resume(cause);
                        self.ui = Ui::Idle;
                        self.loaded = None;
                        if self.exit_pending {
                            // stopped for the exit: no switch follows; the apps come back, then the app quits
                            (self.pending_switch, self.pending_engine) = (None, None);
                        }
                        let switch = self.pending_switch.take();
                        let engine_switch = self.pending_engine.take();
                        if switch.is_none() {
                            self.reopen(); // an engine switch too: the apps come back, as Python's switch does
                        }
                        self.ready_at = None;
                        self.metrics.clear_live(); // the bars stay as "last"; nothing live outlives the engine
                        self.usage_idle();
                        self.model = None;
                        self.engine_mb = 0.0;
                        let freed = r.ram_freed_mb / 1024.0;
                        self.note = (r.ram_freed_mb >= 100.0).then(|| format!("Freed {freed:.1} GB"));
                        if let Some((write, label)) = switch {
                            // a model switch: the closed apps stay closed, the new model starts (main._switch_start)
                            if self.write_config(&write, &label) {
                                let kept = std::mem::take(&mut self.records);
                                self.begin_turn_on(); // a new start clears the records: the old model's come back
                                self.records = kept;
                                self.keep_records = true;
                            } else {
                                self.reopen(); // not switched: the apps closed for the old model come back
                            }
                        }
                        if let Some((write, name)) = engine_switch
                            && self.write_config(&write, &name)
                        {
                            self.note = Some(format!("Engine set to {name}"));
                        }
                    } else if r.error.as_deref() == Some("busy") && stop_game.is_some() {
                        // a request arrived just as the game stop ran: wait for it again, no box over the game
                        // (without polls: tried again from the status ticks)
                        self.clear_stop_toast();
                        self.skip_reopen_once = false;
                        self.ui = Ui::Serving;
                        self.game_stop = stop_game;
                        self.game_idle_since = (!self.polled).then(Instant::now);
                    } else if r.error.as_deref() == Some("busy") && was_idle_stop {
                        // a request arrived just as the idle auto-off ran: nobody is at the PC to ask; it keeps
                        // serving and the idle time counts from now
                        self.clear_stop_toast();
                        self.skip_reopen_once = false;
                        self.ui = Ui::Serving;
                        self.note = None;
                        self.idle.reset();
                    } else if r.error.as_deref() == Some("busy") {
                        // a reply arrived just as the stop ran: nothing was switched or written. A stop that waited
                        // for the reply waits again; any other asks (when it's done / now / keep running)
                        self.clear_stop_toast();
                        self.skip_reopen_once = false;
                        self.ui = Ui::Serving;
                        self.note = None;
                        let act = if let Some((w, n)) = self.pending_engine.take() {
                            StopAct::Engine(w, n)
                        } else if let Some((w, l)) = self.pending_switch.take() {
                            StopAct::Switch(w, l)
                        } else {
                            StopAct::Off
                        };
                        if was_pending {
                            // without polls it is tried again after GAME_STOP_RETRY_S, not at the next tick
                            (self.stop_pending, self.pending_idle_since) = (Some(act), (!self.polled).then(Instant::now));
                        } else {
                            self.busy_ask = Some(act);
                            self.show_window_req = true;
                        }
                    } else {
                        self.clear_stop_toast();
                        self.skip_reopen_once = false;
                        self.pending_switch = None;
                        self.pending_engine = None;
                        self.exit_pending = false; // it did not stop: the app does not exit over it
                        self.ui = Ui::Serving;
                        self.note = r.error.or(Some("The engine did not stop".into()));
                    }
                }
                Ev::Status { status, engine_mb } => {
                    // the workers' own results win while a start or a stop runs; a start's own log is read for its
                    // progress once the supervisor names it
                    // (not the last run's log, which the status may still name until the new one exists)
                    if matches!(self.ui, Ui::Starting(_)) && status.state == Phase::Starting {
                        let at = self.launched_wall.map(|t| t - Duration::from_secs(2));
                        let fresh = |p: &&String| {
                            let m = std::fs::metadata(p.as_str()).and_then(|m| m.modified()).ok();
                            at.is_none_or(|at| m.is_some_and(|m| m >= at))
                        };
                        self.load.set_run_log(status.log_path.as_ref().filter(fresh).map(String::as_str));
                    }
                    if matches!(self.ui, Ui::Starting(_) | Ui::Stopping | Ui::Preparing) {
                        continue;
                    }
                    match status.state {
                        Phase::Active => {
                            if self.ui != Ui::Serving {
                                self.new_run(); // found running (adopted): a run of its own
                                // not ours: its exit is no crash, and an earlier crash's panel and Restart go
                                (self.run_spawn, self.crashed, self.auto_restart_due) = (None, None, false);
                                self.new_start();
                                self.gpu_fit_pre = false; // not this app's start: its pre-check says nothing
                                // how it loaded: the engine log's latest run
                                self.load.start(crate::load_watch::strata_engine_log(&self.cfg), false);
                                self.load_reading = true;
                            }
                            self.ui = Ui::Serving;
                            self.model = status.model_id;
                            self.loaded = status.loaded;
                            self.engine_mb = engine_mb.unwrap_or(0.0);
                            if !self.polled {
                                // no polls: a busy game stop, or a stop waiting for the reply, is retried from here
                                self.check_game_stop();
                                self.check_pending_stop();
                            }
                            self.alias_check();
                        }
                        Phase::Idle => {
                            if self.ui == Ui::Serving {
                                // the engine this app started exited and nobody stopped it: a crash (an adopted
                                // engine, or ours still alive but silent, keeps the plain note)
                                let ours = self.run_spawn.is_some()
                                    && self.mgr.as_ref().and_then(|m| m.own_spawn()) == self.run_spawn;
                                match self.mgr.as_ref().filter(|_| ours).and_then(|m| m.spawn_exit()) {
                                    Some(code) => self.engine_crashed(code, status.log_path.clone()),
                                    None => self.note = Some(format!("{} is no longer running", self.name)),
                                }
                            }
                            if self.ui == Ui::Serving {
                                self.usage_idle();
                            }
                            self.ui = Ui::Idle;
                            self.ready_at = None;
                            self.metrics.clear_live();
                            self.model = None;
                            self.engine_mb = 0.0;
                        }
                        Phase::Starting | Phase::Stopping => {}
                    }
                }
            }
        }
        self.drain_watch();
        self.drain_toasts();
        // the load reading ends a little after the model is ready, or with the run
        let reading_over = match self.ui {
            Ui::Starting(_) | Ui::Preparing => false,
            Ui::Serving => crate::load_watch::reading_done(self.ready_at),
            Ui::Idle | Ui::Stopping => true,
        };
        if self.load_reading && reading_over {
            self.load_reading = false;
            self.load.stop();
        }
        if self.ui == Ui::Idle {
            self.load.report = None; // a verdict belongs to its run
        }
        // an exit waiting for the engine: it is off, and the apps closed for it were started again
        if self.exit_pending && self.ui == Ui::Idle && self.reopening == 0 {
            self.quit_req = true;
        }
        // a Settings change waiting for the engine to be off: retried at most every 10 s (the check probes the port)
        if self.reload_when_idle
            && self.ui == Ui::Idle
            && self.reload_retry_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(10))
        {
            self.reload_retry_at = Some(Instant::now());
            self.reload();
        }
        // a model picked while it started: switched to now that it serves, or dropped now that the start is over
        self.settle_queued_switch();
        // a crash with "Restart automatically once" on: the one try, now that the run's state is cleared (after a
        // Settings change that waited for the engine to be off)
        if self.auto_restart_due && self.ui == Ui::Idle {
            self.restart_after_crash(true);
        }
    }
}

mod badges;
mod config;
mod crash;
mod flow;
mod hermes_default;
mod reopen;
mod watch;
mod workers;

#[cfg(test)]
pub use config::check_config;
pub use crash::Crash;
pub use flow::{Busy, Exit, ExitKind, StopAct};
#[cfg(test)]
pub use reopen::{format_preview, names_row, preview_row};
pub use reopen::{PreviewApps, SweepChoice, SweepExtra};
pub use workers::{Pc, Supervisor, WinPc};

#[cfg(test)]
mod tests;
