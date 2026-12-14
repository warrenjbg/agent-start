//! The window's side of the engine: the real supervisor (core::server_manager on system::engine_sys) behind the
//! Turn on / Turn off button. Start, stop and status run on worker threads; their results come back to the UI thread
//! as [`Ev`] through a channel the window drains. Nothing here talks to a port or ends a process itself.

use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_start_core::config_store;
use agent_start_core::engines::get_engine;
use agent_start_core::metrics_store::{MAX_REQUESTS, MetricsSample, MetricsStore, StrataPoller, WarnLimiter};
use agent_start_core::server_manager::{EndpointManager, Phase, Status, StopResult};
use agent_start_system::WinHost;
use agent_start_system::engine_sys::{WinEngineSys, data_dir};

/// What the workers report to the window.
pub enum Ev {
    Ready,
    StartFailed(String),
    Stopped(StopResult),
    Status { status: Status, engine_mb: Option<f64> },
    /// one metrics poll of the run `epoch` (None = no usable answer)
    Metrics { epoch: u64, sample: Option<MetricsSample> },
}

/// Metrics poll period while serving (Strata's own Monitor polls as often).
const LIVE_POLL_S: f64 = 1.0;
/// A poll after a longer gap asks for every finished request the engine keeps (the bars are complete again).
const CATCH_UP_GAP_S: f64 = 3.0;
/// A poll that keeps failing is logged at WARNING at most this often.
const WARN_EVERY_S: f64 = 60.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Ui {
    Idle,
    Starting(Instant),
    Serving,
    Stopping,
}

pub struct EngineCtl {
    mgr: Option<EndpointManager>,
    pub setup_error: Option<String>,
    pub ui: Ui,
    /// one line for the user (an error, "busy", a refused stop); cleared by the next action
    pub note: Option<String>,
    pub model: Option<String>,
    pub engine_mb: f64,
    pub name: String,
    busy_at: Option<Instant>,
    tx: Sender<Ev>,
    rx: Receiver<Ev>,
    /// the engine's pids for the RAM list (shared with the breakdown worker)
    pub pids: Arc<Mutex<Vec<u32>>>,
    /// the engine's monitoring data (UI thread only) and how many polls in a row failed
    pub metrics: MetricsStore,
    pub metrics_fails: u32,
    /// when the current run became ready (for "Up N min")
    pub ready_at: Option<Instant>,
    /// bumped per run: a late poll of the previous server is dropped
    epoch: Arc<AtomicU64>,
    /// the supervisor confirmed the engine's identity on its port (status Active): only then is it polled
    verified: Arc<AtomicBool>,
}

impl EngineCtl {
    /// Reads <data folder>\config.json (AGENT_START_HOME, else %APPDATA%\AgentStart). Without one the button stays
    /// off and says why: nothing is guessed.
    pub fn new() -> Self {
        let (tx, rx) = channel();
        let home = data_dir();
        let path = home.join("config.json");
        let (mgr, setup_error, name) = match load(&path) {
            Ok(cfg) => {
                let engine = get_engine(&cfg);
                let name = engine.name().to_string();
                let sys = Arc::new(WinEngineSys::new(home.join("logs")));
                let toast: agent_start_core::server_manager::Toast = Box::new(|title: &str, msg: &str| {
                    agent_start_system::toasts::show(title, msg, "Agent Start", "", &[], "")
                });
                let m = EndpointManager::with_options(cfg, engine, sys, Arc::new(WinHost), Some(toast), 1.0, 15.0);
                (Some(m), None, name)
            }
            Err(e) => (None, Some(e), "Strata".to_string()),
        };
        Self {
            mgr,
            setup_error,
            ui: Ui::Idle,
            note: None,
            model: None,
            engine_mb: 0.0,
            name,
            busy_at: None,
            tx,
            rx,
            pids: Arc::new(Mutex::new(Vec::new())),
            metrics: MetricsStore::new(MAX_REQUESTS),
            metrics_fails: 0,
            ready_at: None,
            epoch: Arc::new(AtomicU64::new(0)),
            verified: Arc::new(AtomicBool::new(false)),
        }
    }

    /// A new run is serving (our start, or an engine found running): fresh history, fresh poll counters.
    fn new_run(&mut self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.metrics.reset();
        self.metrics_fails = 0;
        self.ready_at = Some(Instant::now());
    }

    /// The metrics worker: every LIVE_POLL_S, only while the supervisor confirms the engine on its port, one poll
    /// through the supervisor's engine_http (127.0.0.1:<port>; the engine's headers only to a port that identified
    /// itself). Each result goes to the window first; a failing poll is logged at WARNING at most once a minute.
    pub fn start_metrics_worker(&self) {
        let Some(m) = self.mgr.clone() else { return };
        if m.engine().id() != "strata" {
            return; // the other engines' pollers are not ported yet
        }
        let (tx, epoch, verified) = (self.tx.clone(), self.epoch.clone(), self.verified.clone());
        std::thread::Builder::new()
            .name("engine-metrics".into())
            .spawn(move || {
                let t0 = Instant::now();
                let mut poller = StrataPoller::default();
                let mut warn = WarnLimiter::default();
                let mut last: Option<(u64, f64)> = None; // (epoch, when) of the last poll
                loop {
                    std::thread::sleep(Duration::from_secs_f64(LIVE_POLL_S));
                    if !verified.load(Ordering::SeqCst) {
                        continue;
                    }
                    let ep = epoch.load(Ordering::SeqCst);
                    let now = t0.elapsed().as_secs_f64();
                    let new_run = last.is_none_or(|(e, _)| e != ep);
                    if new_run {
                        poller.reset();
                    }
                    let catch_up = new_run || last.is_some_and(|(_, t)| now - t > CATCH_UP_GAP_S);
                    let sample = poller.poll(&|meth, path, t| m.engine_http(meth, path, t), catch_up);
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
        let Some(m) = self.mgr.clone() else { return };
        let tx = self.tx.clone();
        let pids = self.pids.clone();
        let verified = self.verified.clone();
        std::thread::Builder::new()
            .name("engine-status".into())
            .spawn(move || {
                loop {
                    let status = m.status();
                    let active = status.state == Phase::Active;
                    verified.store(active, Ordering::SeqCst);
                    let engine_mb = if active { m.engine_memory_mb() } else { None };
                    let p: Vec<u32> = if active { m.engine_pids().into_iter().collect() } else { Vec::new() };
                    *pids.lock().unwrap() = p;
                    if tx.send(Ev::Status { status, engine_mb }).is_err() {
                        return;
                    }
                    std::thread::sleep(Duration::from_secs(2));
                }
            })
            .expect("engine-status thread");
    }

    /// Turn on / Turn off. A stop the engine refused as busy is forced by a second click within 30 s.
    pub fn toggle(&mut self) {
        let Some(m) = self.mgr.clone() else { return };
        match self.ui {
            Ui::Idle => {
                let (t1, t2) = (self.tx.clone(), self.tx.clone());
                let ready = Box::new(move || {
                    let _ = t1.send(Ev::Ready);
                });
                let failed = Box::new(move |e: String| {
                    let _ = t2.send(Ev::StartFailed(e));
                });
                if m.start_endpoint(ready, failed) {
                    self.ui = Ui::Starting(Instant::now());
                    self.note = None;
                }
            }
            Ui::Starting(_) | Ui::Serving => {
                let force = self.busy_at.is_some_and(|t| t.elapsed() < Duration::from_secs(30));
                let tx = self.tx.clone();
                if m.stop_endpoint(Box::new(move |r| {
                    let _ = tx.send(Ev::Stopped(r));
                }), force)
                {
                    self.ui = Ui::Stopping;
                    self.note = None;
                    self.busy_at = None;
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
                    self.new_run();
                }
                Ev::Metrics { epoch, sample } => {
                    if epoch != self.epoch.load(Ordering::SeqCst) || self.ui != Ui::Serving {
                        continue; // a late poll of another run, or the engine is no longer serving
                    }
                    // the window's figures first; nothing optional runs here yet (usage history, GPU fit: not
                    // ported), so nothing can cost the sample
                    match sample {
                        Some(s) => {
                            self.metrics.ingest(Some(&s), None);
                            self.metrics_fails = 0;
                        }
                        None => {
                            self.metrics_fails += 1;
                            self.metrics.clear_live();
                        }
                    }
                }
                Ev::StartFailed(e) => {
                    self.ui = Ui::Idle;
                    self.note = Some(e);
                }
                Ev::Stopped(r) => {
                    if r.released || r.cancelled_start && r.ok {
                        self.ui = Ui::Idle;
                        self.ready_at = None;
                        self.metrics.clear_live(); // the bars stay as "last"; nothing live outlives the engine
                        self.model = None;
                        self.engine_mb = 0.0;
                        let freed = r.ram_freed_mb / 1024.0;
                        self.note = (r.ram_freed_mb >= 100.0).then(|| format!("Freed {freed:.1} GB"));
                    } else if r.error.as_deref() == Some("busy") {
                        self.ui = Ui::Serving;
                        self.busy_at = Some(Instant::now());
                        self.note = Some("A reply is running · click Turn off again to stop anyway".into());
                    } else {
                        self.ui = Ui::Serving;
                        self.note = r.error.or(Some("The engine did not stop".into()));
                    }
                }
                Ev::Status { status, engine_mb } => {
                    // the workers' own results win while a start or a stop runs
                    if matches!(self.ui, Ui::Starting(_) | Ui::Stopping) {
                        continue;
                    }
                    match status.state {
                        Phase::Active => {
                            if self.ui != Ui::Serving {
                                self.new_run(); // found running (adopted): a run of its own
                            }
                            self.ui = Ui::Serving;
                            self.model = status.model_id;
                            self.engine_mb = engine_mb.unwrap_or(0.0);
                        }
                        Phase::Idle => {
                            if self.ui == Ui::Serving {
                                self.note = Some(format!("{} is no longer running", self.name));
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
    }
}

fn load(path: &Path) -> Result<serde_json::Value, String> {
    if !path.is_file() {
        return Err(format!("No settings yet ({}) · set up the engine in the Python app first", path.display()));
    }
    config_store::load_config(path).map(|c| c.to_serde()).map_err(|e| format!("Settings unreadable: {e:?}"))
}
