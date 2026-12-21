//! The [`Supervisor`] and [`Pc`] OS seams (plus [`WinPc`]), status and metrics polling workers, live GPU-fit
//! probing, usage/energy accounting, and [`WorkerView`] for [`EngineCtl`].

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_start_core::detector::{App, ProcInfo};
use agent_start_core::engines::llama_poller::{LlamaCppPoller, ReadSeek};
use agent_start_core::engines::{Engine, Host, HttpReply, get_engine};
use agent_start_core::metrics_store::{MetricsSample, StrataPoller, WarnLimiter};
use agent_start_core::ram_plan::{self, RamPlan};
use agent_start_core::server_manager::{EndpointManager, Phase, ProcessIdentity, Status, StopResult};
use agent_start_core::sweep::{LaunchPlan, Target};
use agent_start_core::toasts::ToastAction;
use agent_start_system::WinHost;
use agent_start_system::engine_sys::WinEngineSys;
use agent_start_system::sweep::CloseResult;
use agent_start_system::toasts::OnAction;

use crate::watchers::{WatchEv, Watchers};

use super::watch::app_env;
use super::{EngineCtl, Ev, Ui};

/// Metrics poll period while serving (Strata's own Monitor polls as often).
const LIVE_POLL_S: f64 = 1.0;
/// A poll after a longer gap asks for every finished request the engine keeps (the bars are complete again).
const CATCH_UP_GAP_S: f64 = 3.0;
/// A poll that keeps failing is logged at WARNING at most this often.
const WARN_EVERY_S: f64 = 60.0;
/// Serving time and the GPU energy are added to the history this often (metrics_worker.USAGE_FLUSH_S).
const USAGE_FLUSH_S: f64 = 60.0;

/// The supervisor as the window drives it: core's EndpointManager (the only place that ends a process); a recorder
/// in the tests.
pub trait Supervisor: Send + Sync {
    fn engine(&self) -> &dyn Engine;
    fn port(&self) -> u16;
    fn is_running(&self) -> bool;
    fn own_spawn_alive(&self) -> bool;
    fn start_endpoint(&self, on_ready: Box<dyn FnOnce() + Send>, on_error: Box<dyn FnOnce(String) + Send>) -> bool;
    fn stop_endpoint(&self, on_stopped: Box<dyn FnOnce(StopResult) + Send>, force: bool) -> bool;
    fn status(&self) -> Status;
    fn engine_pids(&self) -> HashSet<u32>;
    fn protected_pids(&self) -> HashSet<u32>;
    fn engine_memory_mb(&self) -> Option<f64>;
    fn engine_http(&self, method: &str, path: &str, timeout: f64) -> HttpReply;
    fn set_next_toast(&self, title: &str, msg: &str);
    fn clear_next_toast(&self);
    /// The engine process this app started has exited without a stop of ours: its exit code (read-only).
    fn spawn_exit(&self) -> Option<i64>;
    /// The engine process this app started, while the supervisor holds it (read-only).
    fn own_spawn(&self) -> Option<ProcessIdentity>;
}

impl Supervisor for EndpointManager {
    fn engine(&self) -> &dyn Engine {
        EndpointManager::engine(self)
    }
    fn port(&self) -> u16 {
        EndpointManager::port(self)
    }
    fn is_running(&self) -> bool {
        EndpointManager::is_running(self)
    }
    fn own_spawn_alive(&self) -> bool {
        EndpointManager::own_spawn_alive(self)
    }
    fn start_endpoint(&self, on_ready: Box<dyn FnOnce() + Send>, on_error: Box<dyn FnOnce(String) + Send>) -> bool {
        EndpointManager::start_endpoint(self, on_ready, on_error)
    }
    fn stop_endpoint(&self, on_stopped: Box<dyn FnOnce(StopResult) + Send>, force: bool) -> bool {
        EndpointManager::stop_endpoint(self, on_stopped, force)
    }
    fn status(&self) -> Status {
        EndpointManager::status(self)
    }
    fn engine_pids(&self) -> HashSet<u32> {
        EndpointManager::engine_pids(self)
    }
    fn protected_pids(&self) -> HashSet<u32> {
        EndpointManager::protected_pids(self)
    }
    fn engine_memory_mb(&self) -> Option<f64> {
        EndpointManager::engine_memory_mb(self)
    }
    fn engine_http(&self, method: &str, path: &str, timeout: f64) -> HttpReply {
        EndpointManager::engine_http(self, method, path, timeout)
    }
    fn set_next_toast(&self, title: &str, msg: &str) {
        EndpointManager::set_next_toast(self, title, msg)
    }
    fn clear_next_toast(&self) {
        EndpointManager::clear_next_toast(self)
    }
    fn spawn_exit(&self) -> Option<i64> {
        EndpointManager::spawn_exit(self)
    }
    fn own_spawn(&self) -> Option<ProcessIdentity> {
        EndpointManager::own_spawn(self)
    }
}

/// Everything the controller does to the PC besides the supervisor: the scan and close of a sweep, starting closed
/// apps again, toasts and the watcher threads. [`WinPc`] is the real one; the tests use recorders that start, close
/// and show nothing.
pub trait Pc: Send + Sync {
    /// The supervisor for these settings and its watcher threads (reporting to `tx`).
    fn build(&self, home: &Path, cfg: &serde_json::Value, tx: Sender<WatchEv>, t0: Instant)
    -> (Arc<dyn Supervisor>, Watchers);
    fn host(&self) -> Arc<dyn Host>;
    /// The apps that could be closed (detector), and the process facts the choice was made on.
    fn scan(
        &self,
        cfg: &serde_json::Value,
        engine: &dyn Engine,
        protected: HashSet<u32>,
        released: Vec<(u32, f64)>,
    ) -> Option<(Vec<App>, BTreeMap<u32, ProcInfo>)>;
    fn avail_mb(&self) -> Option<f64>;
    fn close(&self, targets: &[Target]) -> CloseResult;
    fn running_exes(&self) -> HashSet<String>;
    fn launch(&self, plan: &LaunchPlan) -> Result<ProcessIdentity, String>;
    /// A toast whose buttons (and the toast itself) come back to `on_action` when clicked while the app runs.
    fn toast(&self, title: &str, msg: &str, buttons: &[(String, ToastAction)], on_action: OnAction);
    /// The status / metrics polling threads run (off in the tests: they drive the events themselves).
    fn workers(&self) -> bool {
        true
    }
    /// The engine processes' CPU seconds so far, summed (the live GPU-fit check); None: not read.
    fn cpu_seconds(&self, _pids: &[u32]) -> Option<f64> {
        None
    }
    /// The GPU-fit pre-check before a start (blocking, bounded; on a worker). None: no answer. The default runs
    /// nothing (the test PCs); the real PC runs the engine's read-only fit tool.
    fn fit_precheck(&self, _cfg: &serde_json::Value) -> Option<bool> {
        None
    }
    /// hermes.exe (file checks only; nothing is started). The default finds none (the test PCs).
    fn find_hermes(&self) -> Option<String> {
        None
    }
    /// Keep Hermes' default model in step (core::hermes_alias::sync_default: blocking, on a worker). The default
    /// runs nothing.
    fn hermes_default(&self, _exe: &str, _model: &str, _url: &str) -> agent_start_core::hermes_alias::AliasResult {
        agent_start_core::hermes_alias::AliasResult { ok: false, changed: false, note: String::new() }
    }
}

/// The PC itself.
pub struct WinPc;

impl Pc for WinPc {
    fn find_hermes(&self) -> Option<String> {
        agent_start_core::hermes_alias::find_hermes(&app_env(), &|p| Path::new(p).is_file())
    }
    fn hermes_default(&self, exe: &str, model: &str, url: &str) -> agent_start_core::hermes_alias::AliasResult {
        use agent_start_core::hermes_alias::{Ctx, TIMEOUT_S, sync_default};
        let env = app_env();
        let cwd = std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
        let exists = |p: &str| Path::new(p).is_file();
        let ctx = Ctx { runner: &agent_start_system::hermes::WinRunner, exists: &exists, env: &env, timeout_s: TIMEOUT_S,
                        cwd: &cwd };
        sync_default(model, url, Some(exe), &ctx)
    }
    fn cpu_seconds(&self, pids: &[u32]) -> Option<f64> {
        agent_start_system::engine_sys::cpu_seconds(pids)
    }
    fn fit_precheck(&self, cfg: &serde_json::Value) -> Option<bool> {
        if agent_start_core::engines::backend_of(cfg) != "llama_cpp" {
            return None;
        }
        agent_start_system::fit_run::precheck(&agent_start_core::pyjson::from_serde(cfg))
    }
    fn build(&self, home: &Path, cfg: &serde_json::Value, tx: Sender<WatchEv>, t0: Instant)
    -> (Arc<dyn Supervisor>, Watchers) {
        let sys = Arc::new(WinEngineSys::new(home.join("logs")));
        let toast: agent_start_core::server_manager::Toast = Box::new(|title: &str, msg: &str| {
            agent_start_system::toasts::show(title, msg, "Agent Start", "", &[], "")
        });
        let (engine, host) = (get_engine(cfg), Arc::new(WinHost));
        let m = EndpointManager::with_options(cfg.clone(), engine, sys, host, Some(toast), 1.0, 15.0);
        let w = Watchers::start(Arc::new(cfg.clone()), m.clone(), tx, t0);
        (Arc::new(m), w)
    }
    fn host(&self) -> Arc<dyn Host> {
        Arc::new(WinHost)
    }
    fn scan(
        &self,
        cfg: &serde_json::Value,
        engine: &dyn Engine,
        protected: HashSet<u32>,
        released: Vec<(u32, f64)>,
    ) -> Option<(Vec<App>, BTreeMap<u32, ProcInfo>)> {
        agent_start_system::scan::scan_apps(cfg, engine, protected, released)
    }
    fn avail_mb(&self) -> Option<f64> {
        agent_start_system::Memory::status(&agent_start_system::WinMemory).map(|s| s.avail_mb)
    }
    fn close(&self, targets: &[Target]) -> CloseResult {
        agent_start_system::sweep::close(targets)
    }
    fn running_exes(&self) -> HashSet<String> {
        agent_start_system::sweep::running_exes()
    }
    fn launch(&self, plan: &LaunchPlan) -> Result<ProcessIdentity, String> {
        agent_start_system::sweep::launch(plan)
    }
    fn toast(&self, title: &str, msg: &str, buttons: &[(String, ToastAction)], on_action: OnAction) {
        let (title, msg, buttons) = (title.to_string(), msg.to_string(), buttons.to_vec());
        std::thread::spawn(move || {
            let b: Vec<(&str, ToastAction)> = buttons.iter().map(|(l, a)| (l.as_str(), *a)).collect();
            // The AUMID names no shortcut, so a click after the app exited starts nothing. Never use the installer's
            // "warrenjbg.AgentStart" here: Windows could then start the Python exe for these toasts.
            agent_start_system::toasts::show_actions(&title, &msg, "Agent Start", &b, on_action);
        });
    }
}

/// The metrics reader of an engine: its speeds, live state and finished requests.
pub(super) enum Poller {
    Strata(StrataPoller),
    Llama(LlamaCppPoller),
}

impl Poller {
    pub(super) fn for_engine(id: &str) -> Option<Poller> {
        match id {
            "strata" => Some(Poller::Strata(StrataPoller::default())),
            // Basalt's server answers GET /metrics with Strata's document (serve/service_status.py); its idle /status
            // drops the phase, so the request's ending comes from the live polls only
            "basalt" => Some(Poller::Strata(StrataPoller::basalt())),
            "llama_cpp" => Some(Poller::Llama(LlamaCppPoller::default())),
            _ => None,
        }
    }
}

/// What a worker thread may use: the supervisor, the config, the channel back, the released set.
pub(super) struct WorkerView {
    pub(super) mgr: Option<Arc<dyn Supervisor>>,
    pub(super) cfg: serde_json::Value,
    pub(super) tx: Sender<Ev>,
    pub(super) relaunched: Arc<Mutex<Vec<(u32, f64)>>>,
    pub(super) pc: Arc<dyn Pc>,
}

impl WorkerView {
    /// The scan the detector would show (protected: the engine's tree and launcher, this app's tree but the apps it
    /// started again).
    pub(super) fn scan(&self) -> Option<(Vec<App>, BTreeMap<u32, ProcInfo>)> {
        let m = self.mgr.as_ref()?;
        let released = self.relaunched.lock().unwrap().clone();
        self.pc.scan(&self.cfg, m.engine(), m.protected_pids(), released)
    }

    /// Does the engine get its fast full-RAM mode, and which apps would get it there? None if unknown.
    pub(super) fn ram_plan(&self, apps: &[App]) -> Option<RamPlan> {
        let avail = self.pc.avail_mb()?;
        // what a full load needs now (core::fit_badge, from the model's own log: arena, keep or floor, what the run
        // takes before the arena, the PLE table when it would be locked), so the plan's headroom is already in it
        let (need, _) = crate::fit_read::strata_need_now(&self.cfg, avail)?;
        let cands: Vec<ram_plan::Candidate> = apps
            .iter()
            .map(|a| ram_plan::Candidate {
                pid: i64::from(a.pid),
                name: a.name.clone(),
                ram_mb: Some(a.ram_mb),
                category: Some(a.category.to_string()),
                preselect: a.preselect,
            })
            .collect();
        let wl = agent_start_core::engines::cfg_list(&self.cfg, "user_whitelist");
        let protected: Vec<&str> = wl.iter().map(String::as_str).collect();
        Some(ram_plan::plan(&cands, avail, Some(need), 0.0, None, &protected))
    }
}

impl EngineCtl {
    /// The metrics worker: every LIVE_POLL_S, only while the supervisor confirms the engine on its port, one poll
    /// through the supervisor's engine_http (127.0.0.1:<port>; the engine's headers only to a port that identified
    /// itself). Each result goes to the window first; a failing poll is logged at WARNING at most once a minute.
    /// llama.cpp's finished requests come from the log of the run this app started (none for one it adopted).
    pub fn start_metrics_worker(&mut self) {
        let Some(m) = self.mgr.clone().filter(|_| self.pc.workers()) else { return };
        // an engine without a poller: no polls (a busy game stop is retried from the status ticks)
        let Some(mut poller) = Poller::for_engine(m.engine().id()) else { return };
        self.polled = true;
        let (tx, epoch, verified) = (self.tx.clone(), self.epoch.clone(), self.verified.clone());
        let (generation, mine) = (self.generation.clone(), self.generation.load(Ordering::SeqCst));
        std::thread::Builder::new()
            .name("engine-metrics".into())
            .spawn(move || {
                let t0 = Instant::now();
                let mut warn = WarnLimiter::default();
                let mut last: Option<(u64, f64)> = None; // (epoch, when) of the last poll
                let open = |p: &str| -> Option<Box<dyn ReadSeek>> {
                    // read only: the log of the run this app started, in the app's own data folder
                    std::fs::File::open(p).ok().map(|f| Box::new(f) as Box<dyn ReadSeek>)
                };
                loop {
                    std::thread::sleep(Duration::from_secs_f64(LIVE_POLL_S));
                    if generation.load(Ordering::SeqCst) != mine {
                        return; // the settings were reloaded: a newer worker polls the new supervisor
                    }
                    if !verified.load(Ordering::SeqCst) {
                        continue;
                    }
                    let ep = epoch.load(Ordering::SeqCst);
                    let now = t0.elapsed().as_secs_f64();
                    let new_run = last.is_none_or(|(e, _)| e != ep);
                    let catch_up = new_run || last.is_some_and(|(_, t)| now - t > CATCH_UP_GAP_S);
                    let http = |meth: &str, path: &str, t: f64| m.engine_http(meth, path, t);
                    let sample = match &mut poller {
                        Poller::Strata(p) => {
                            if new_run {
                                p.reset();
                            }
                            p.poll(&http, catch_up)
                        }
                        Poller::Llama(p) => {
                            if new_run {
                                // metrics_worker.run_log_path: the run's log, None for an adopted server
                                let st = m.status();
                                p.reset(if st.adopted { None } else { st.log_path.as_deref() });
                            }
                            p.poll(Some(&http), &open, catch_up)
                        }
                    };
                    last = Some((ep, now));
                    if sample.is_none() && warn.should_warn("poll", now, WARN_EVERY_S) {
                        eprintln!("metrics worker: the metrics poll failed (repeats within 60 s are not logged)");
                    }
                    if tx.send(Ev::Metrics { epoch: ep, sample }).is_err() {
                        return;
                    }
                }
            })
            .expect("engine-metrics thread");
    }

    /// The status worker: every 2 s, off the UI thread (the identity probe is HTTP), status + the engine's RAM.
    pub fn start_status_worker(&self) {
        let Some(m) = self.mgr.clone().filter(|_| self.pc.workers()) else { return };
        let tx = self.tx.clone();
        let pids = self.pids.clone();
        let tree_pids = self.tree_pids.clone();
        let verified = self.verified.clone();
        let (generation, mine) = (self.generation.clone(), self.generation.load(Ordering::SeqCst));
        std::thread::Builder::new()
            .name("engine-status".into())
            .spawn(move || {
                loop {
                    if generation.load(Ordering::SeqCst) != mine {
                        return;
                    }
                    let status = m.status();
                    let active = status.state == Phase::Active;
                    if generation.load(Ordering::SeqCst) != mine {
                        return; // reloaded while this status was read: it describes the old settings
                    }
                    verified.store(active, Ordering::SeqCst);
                    let engine_mb = if active { m.engine_memory_mb() } else { None };
                    let p: Vec<u32> = if active { m.engine_pids().into_iter().collect() } else { Vec::new() };
                    *pids.lock().unwrap() = p;
                    let tree: Vec<u32> =
                        if status.state == Phase::Idle { Vec::new() } else { m.protected_pids().into_iter().collect() };
                    *tree_pids.lock().unwrap() = tree;
                    if tx.send(Ev::Status { status, engine_mb }).is_err() {
                        return;
                    }
                    std::thread::sleep(Duration::from_secs(2));
                }
            })
            .expect("engine-status thread");
    }

    /// One poll of the live GPU-fit check (metrics_worker._FitProbe): llama.cpp only, while serving.
    pub(super) fn fit_step(&mut self, epoch: u64) {
        if agent_start_core::engines::backend_of(&self.cfg) != "llama_cpp" {
            return;
        }
        let generating = self.metrics.activity().is_some_and(|a| a.kind == "generating");
        let vram = self
            .vram_now
            .lock()
            .unwrap()
            .filter(|(at, _, total)| at.elapsed().as_secs_f64() <= crate::fit_probe::VRAM_FRESH_S && *total > 0.0)
            .map(|(_, used, total)| (used, total));
        let pids = self.pids.lock().unwrap().clone();
        let cpu_s = if generating && !pids.is_empty() { self.pc.cpu_seconds(&pids) } else { None };
        let ncpu = std::thread::available_parallelism().map_or(1, |n| n.get());
        let now = self.t0.elapsed().as_secs_f64();
        let obs = crate::fit_probe::Obs { epoch, now, generating, vram, cpu_s, pids: &pids, ncpu };
        let cfg = agent_start_core::fit_watch::FitConfig::from_config(&self.cfg);
        let _ = self.fit.observe(&obs, &cfg);
    }

    /// The live check's verdict for the window: serving, the model loaded, and running partly on the CPU.
    pub fn gpu_fit_slow(&self) -> bool {
        self.ui == Ui::Serving && self.loaded != Some(false) && (self.fit.slow() || self.gpu_fit_pre)
    }

    /// The pre-check said this start will not fully fit on the GPU (shown while it loads).
    pub fn gpu_fit_loading(&self) -> bool {
        matches!(self.ui, Ui::Starting(_)) && self.gpu_fit_pre
    }

    /// One poll's usage steps (metrics_worker._extras): count the finished requests, the serving time (capped at
    /// 5 s a poll: sleep is not serving) and the card's energy while serving; once a minute, into usage.json.
    pub(super) fn usage_step(&mut self, epoch: u64, sample: Option<&MetricsSample>) {
        if self.usage.is_none() {
            return;
        }
        if epoch != self.served_epoch {
            self.flush_served(); // another server run: its model is not the last one's
            (self.served_epoch, self.served_model) = (epoch, None);
        }
        let now = self.t0.elapsed().as_secs_f64();
        let wall = agent_start_system::usage_file::now_s();
        let today = agent_start_system::usage_file::today();
        let metered = self.meter.metering();
        let mut fresh = 0;
        if let Some(u) = self.usage.as_mut() {
            fresh = u.hist.record(sample, wall, metered, &today, &agent_start_system::usage_file::day_of);
        }
        if let Some(m) = sample.and_then(|s| s.model.clone()).filter(|m| !m.is_empty()) {
            self.served_model = Some(m);
        }
        let serving = self.ui == Ui::Serving && self.loaded != Some(false);
        if serving {
            if let Some(last) = self.served_last {
                self.served_acc += (now - last).clamp(0.0, 5.0);
            }
            self.served_last = Some(now);
        } else {
            self.served_last = None;
        }
        let live = sample.and_then(|s| s.live.as_ref()).and_then(|l| l.state.as_deref());
        let busy = fresh > 0 || matches!(live, Some("reading" | "generating"));
        let joules = *self.energy_j.lock().unwrap();
        self.meter.step(joules, now, serving, busy);
        if self.served_acc >= USAGE_FLUSH_S {
            self.flush_served();
            if let Some(u) = self.usage.as_mut() {
                u.flush();
            }
        }
    }

    /// Move the serving seconds and energy collected so far into the history (metrics_worker.flush_served).
    fn flush_served(&mut self) {
        let acc = std::mem::take(&mut self.served_acc);
        let (wh, busy) = self.meter.take();
        let model = self.served_model.clone().or_else(|| self.model.clone());
        let Some(u) = self.usage.as_mut() else { return };
        let day = agent_start_system::usage_file::today();
        if acc > 0.0 {
            u.hist.add_served(model.as_deref(), acc, &day);
        }
        if wh > 0.0 {
            u.hist.add_energy(model.as_deref(), wh, busy, &day);
        }
    }

    /// Not serving any more (a stop, the engine gone): book what was collected and save; the meter pauses.
    pub(super) fn usage_idle(&mut self) {
        self.served_last = None;
        self.meter.pause();
        self.flush_served();
        if let Some(u) = self.usage.as_mut() {
            u.flush();
        }
    }

    /// Windows signs out or shuts down (main_tray._end_session_save): what was collected is booked and usage.json
    /// saved now; serving goes on being counted (a cancelled sign-out loses nothing). state.json needs nothing here:
    /// every choice is written when it is made.
    pub fn session_save(&mut self) {
        self.flush_served();
        if let Some(u) = self.usage.as_mut() {
            u.flush();
        }
    }

    /// The app is closing: the last minute of serving time and energy.
    pub fn final_flush(&mut self) {
        self.usage_idle();
    }
}
