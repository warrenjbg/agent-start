//! The window's side of the engine: the real supervisor (core::server_manager on system::engine_sys) behind the
//! Turn on / Turn off button. Start, stop and status run on worker threads; their results come back to the UI thread
//! as [`Ev`] through a channel the window drains. Nothing here talks to a port or ends a process itself.

use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_start_core::config_store;
use agent_start_core::detector::App;
use agent_start_core::engines::get_engine;
use agent_start_core::idle_watch::{self, IdleWatch};
use agent_start_core::ram_plan::{self, RamPlan};
use agent_start_core::sweep::{LaunchRecord, Seen, classify, launch_plan, remember, select};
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
    /// the scan before a start: what could be closed, as shown, and the RAM plan's ticks
    Scanned { apps: Vec<App>, seen: Seen, plan: Option<RamPlan> },
    /// the ticked apps were closed (or not): then the engine starts
    Swept(agent_start_system::sweep::CloseResult),
    /// after Turn off: what was opened again, for the note
    Reopened(String),
}

/// The list the user ticks before a start (the sweep dialog).
pub struct SweepChoice {
    pub seen: Seen,
    /// (pid, create time, name, RAM MB, ticked), biggest first
    pub rows: Vec<(u32, f64, String, f64, bool)>,
    pub title: String,
    pub note: String,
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
    /// scanning for apps to close, waiting for the user's choice, or closing them (before the start)
    Preparing,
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
    /// the open sweep dialog
    pub sweep: Option<SweepChoice>,
    /// how to start again what the last sweep closed (this run only, in memory), and whether to
    records: Vec<LaunchRecord>,
    pub reopen_after: bool,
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
}

impl EngineCtl {
    /// Reads <data folder>\config.json (AGENT_START_HOME, else %APPDATA%\AgentStart). Without one the button stays
    /// off and says why: nothing is guessed.
    pub fn new() -> Self {
        let (tx, rx) = channel();
        let home = data_dir();
        let path = home.join("config.json");
        let mut cfg_copy = serde_json::Value::Null;
        let (mgr, setup_error, name) = match load(&path) {
            Ok(cfg) => {
                cfg_copy = cfg.clone();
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
            sweep: None,
            records: Vec::new(),
            reopen_after: true,
            relaunched: Arc::new(Mutex::new(Vec::new())),
            cfg: cfg_copy,
            idle_minutes: idle_choice(&home.join("state.json")),
            idle: IdleWatch::new(),
            t0: Instant::now(),
            skip_reopen_once: false,
            loaded: None,
        }
    }

    /// Turn on, first step: scan for apps to close (worker), then the dialog or the start.
    fn begin_turn_on(&mut self) {
        self.ui = Ui::Preparing;
        self.note = None;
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
            let _ = me.tx.send(Ev::Scanned { apps, seen, plan });
        });
    }

    /// A view of what the workers need (they never touch the window's state).
    fn worker_view(&self) -> WorkerView {
        WorkerView {
            mgr: self.mgr.clone(),
            cfg: self.cfg.clone(),
            tx: self.tx.clone(),
            relaunched: self.relaunched.clone(),
        }
    }

    fn start_engine(&mut self) {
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
        } else {
            self.ui = Ui::Idle;
        }
    }

    pub fn sweep_toggle(&mut self, i: usize) {
        if let Some(row) = self.sweep.as_mut().and_then(|s| s.rows.get_mut(i)) {
            row.4 = !row.4;
        }
    }

    pub fn sweep_cancel(&mut self) {
        self.sweep = None;
        self.ui = Ui::Idle;
    }

    pub fn sweep_skip(&mut self) {
        self.sweep = None;
        self.start_engine();
    }

    /// Close the ticked apps (only what the shown list had), then start.
    pub fn sweep_go(&mut self) {
        let Some(choice) = self.sweep.take() else { return };
        let ticked: Vec<(u32, f64)> = choice.rows.iter().filter(|r| r.4).map(|r| (r.0, r.1)).collect();
        if ticked.is_empty() {
            self.start_engine();
            return;
        }
        let me = self.worker_view();
        std::thread::spawn(move || {
            let res = match me.scan() {
                Some((fresh, procs)) => {
                    let (targets, refused) = select(&fresh, &procs, &ticked, &choice.seen);
                    let mut r = agent_start_system::sweep::close(&targets);
                    r.failed.extend(refused.into_iter().map(|(n, why)| (n, 0, why)));
                    r
                }
                None => agent_start_system::sweep::CloseResult {
                    failed: vec![("*".into(), 0, "the process list could not be read; nothing closed".into())],
                    ..Default::default()
                },
            };
            let _ = me.tx.send(Ev::Swept(res));
        });
    }

    /// After Turn off: start again what the last sweep closed (not games; never twice), one per second.
    fn reopen(&mut self) {
        if std::mem::take(&mut self.skip_reopen_once) {
            return;
        }
        let records = std::mem::take(&mut self.records);
        if records.is_empty() || !self.reopen_after {
            return;
        }
        let me = self.worker_view();
        std::thread::spawn(move || {
            let host = WinHost;
            let (auto, manual, skipped) = classify(&records, &host);
            let running = agent_start_system::sweep::running_exes();
            let mut started = Vec::new();
            let mut lines = Vec::new();
            for (k, r) in auto.iter().enumerate() {
                if running.contains(&r.exe.to_lowercase()) {
                    continue; // the user opened it again already
                }
                if k > 0 {
                    std::thread::sleep(Duration::from_secs(1));
                }
                match launch_plan(r, &host).and_then(|p| agent_start_system::sweep::launch(&p)) {
                    Ok(id) => {
                        me.relaunched.lock().unwrap().push((id.pid, id.create_time));
                        started.push(r.name.clone());
                    }
                    Err(e) => lines.push(format!("{}: {e}", r.name)),
                }
            }
            if !started.is_empty() {
                lines.insert(0, format!("Reopened {}", started.join(", ")));
            }
            if !manual.is_empty() {
                let names: Vec<&str> = manual.iter().map(|r| r.name.as_str()).collect();
                lines.push(format!("Not reopened (games): {}", names.join(", ")));
            }
            for (r, why) in skipped {
                lines.push(format!("{}: {why}", r.name));
            }
            if !lines.is_empty() {
                let _ = me.tx.send(Ev::Reopened(lines.join(" · ")));
            }
        });
    }

    /// A new run is serving (our start, or an engine found running): fresh history, fresh poll counters.
    fn new_run(&mut self) {
        self.idle.reset();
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
            Ui::Idle => self.begin_turn_on(),
            Ui::Preparing => {
                if self.sweep.is_some() {
                    self.sweep_cancel(); // the main button while the list is open: cancel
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
                Ev::Scanned { apps, seen, plan } => {
                    if self.ui != Ui::Preparing {
                        continue;
                    }
                    if apps.is_empty() {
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
                    let n = apps.len();
                    self.sweep = Some(SweepChoice {
                        seen,
                        rows,
                        title: format!("{n} app{} could be closed before {} starts", plural(n), self.name),
                        note: plan
                            .map(|p| [p.summary, p.detail].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>())
                            .map(|v| v.join(" · "))
                            .unwrap_or_default(),
                    });
                }
                Ev::Swept(res) => {
                    let mut parts = Vec::new();
                    if !res.closed.is_empty() {
                        let gb = res.freed_mb / 1024.0;
                        parts.push(format!("Closed {} · freed {gb:.1} GB", res.closed.join(", ")));
                    }
                    for (name, _pid, why) in &res.failed {
                        parts.push(format!("{name}: {why}"));
                    }
                    self.records = res.records;
                    self.start_engine();
                    if !parts.is_empty() {
                        self.note = Some(parts.join(" · "));
                    }
                }
                Ev::Reopened(text) => self.note = Some(text),
                Ev::Metrics { epoch, sample } => {
                    if epoch != self.epoch.load(Ordering::SeqCst) || self.ui != Ui::Serving {
                        continue; // a late poll of another run, or the engine is no longer serving
                    }
                    // the window's figures first; nothing optional runs here yet (usage history, GPU fit: not
                    // ported), so nothing can cost the sample
                    match &sample {
                        Some(s) => {
                            self.metrics.ingest(Some(s), None);
                            self.metrics_fails = 0;
                        }
                        None => {
                            self.metrics_fails += 1;
                            self.metrics.clear_live();
                        }
                    }
                    // then the idle auto-off (it acts only through the normal, safe Turn off)
                    self.idle_check(sample.as_ref());
                }
                Ev::StartFailed(e) => {
                    self.ui = Ui::Idle;
                    self.note = Some(e);
                }
                Ev::Stopped(r) => {
                    if r.released || r.cancelled_start && r.ok {
                        self.ui = Ui::Idle;
                        self.reopen();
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
                    if matches!(self.ui, Ui::Starting(_) | Ui::Stopping | Ui::Preparing) {
                        continue;
                    }
                    match status.state {
                        Phase::Active => {
                            if self.ui != Ui::Serving {
                                self.new_run(); // found running (adopted): a run of its own
                            }
                            self.ui = Ui::Serving;
                            self.model = status.model_id;
                            self.loaded = status.loaded;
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

impl EngineCtl {
    /// Every poll while serving (main._idle_check): count idle time; turn off once the chosen time is up. Anything
    /// unknown (no answer, no live state) counts as activity.
    fn idle_check(&mut self, sample: Option<&MetricsSample>) {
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
    fn idle_off(&mut self) {
        let running = self.metrics.activity().is_some();
        if self.ui != Ui::Serving || self.metrics_fails != 0 || running || self.sweep.is_some() {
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
            self.ui = Ui::Stopping;
            self.note = Some(format!("No requests for {span}: turning {name} off"));
        }
    }
}

/// state.json's idle_off_min (the Python app's Settings choice), read once; 0 (never) when missing or odd.
fn idle_choice(path: &Path) -> i64 {
    let Ok(bytes) = std::fs::read(path) else { return 0 };
    let Some(state) = agent_start_core::strata_tuning::parse_run_config(&bytes) else { return 0 };
    state.get(idle_watch::STATE_KEY).map_or(0, |v| idle_watch::parse(&v.to_serde()))
}

/// What a worker thread may use: the supervisor, the config, the channel back, the released set.
struct WorkerView {
    mgr: Option<EndpointManager>,
    cfg: serde_json::Value,
    tx: Sender<Ev>,
    relaunched: Arc<Mutex<Vec<(u32, f64)>>>,
}

impl WorkerView {
    /// The scan the detector would show (protected: the engine's tree and launcher, this app's tree but the apps it
    /// started again).
    fn scan(&self) -> Option<(Vec<App>, std::collections::BTreeMap<u32, agent_start_core::detector::ProcInfo>)> {
        let m = self.mgr.as_ref()?;
        let released = self.relaunched.lock().unwrap().clone();
        agent_start_system::scan::scan_apps(&self.cfg, m.engine(), m.protected_pids(), released)
    }

    /// Does the engine get its fast full-RAM mode, and which apps would get it there? None if unknown.
    fn ram_plan(&self, apps: &[App]) -> Option<RamPlan> {
        let arena = memory_need_gib(&self.cfg)?;
        let avail = agent_start_system::Memory::status(&agent_start_system::WinMemory)?.avail_mb;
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
        Some(ram_plan::plan(&cands, avail, Some(arena), ram_plan::DEFAULT_HEADROOM_GIB, None, &protected))
    }
}

/// The expert arena the engine log recorded for this model (StrataEngine.memory_need_gib): the run config's "log",
/// its last 4 MB. Strata only; None when unknown.
fn memory_need_gib(cfg: &serde_json::Value) -> Option<f64> {
    use std::io::{Read, Seek, SeekFrom};
    if get_engine(cfg).id() != "strata" {
        return None;
    }
    let run_cfg = agent_start_core::engines::strata::config_path(cfg)?;
    let parsed = agent_start_core::strata_tuning::parse_run_config(&std::fs::read(run_cfg).ok()?)?;
    let log = match parsed.get("log")? {
        agent_start_core::pyjson::PyValue::Str(s) if !s.is_empty() => s.clone(),
        _ => return None,
    };
    const MAX: u64 = 4_000_000;
    let mut f = std::fs::File::open(log).ok()?;
    let size = f.seek(SeekFrom::End(0)).ok()?;
    f.seek(SeekFrom::Start(size.saturating_sub(MAX))).ok()?;
    let mut raw = Vec::new();
    f.read_to_end(&mut raw).ok()?;
    let cut = raw.len() as u64 == MAX && size > MAX;
    agent_start_core::engine_log::learned_arena_gib(&agent_start_core::engine_log::tail_text(&raw, cut))
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn load(path: &Path) -> Result<serde_json::Value, String> {
    if !path.is_file() {
        return Err(format!("No settings yet ({}) · set up the engine in the Python app first", path.display()));
    }
    config_store::load_config(path).map(|c| c.to_serde()).map_err(|e| format!("Settings unreadable: {e:?}"))
}
