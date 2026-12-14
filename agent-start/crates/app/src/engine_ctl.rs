//! The window's side of the engine: the real supervisor (core::server_manager on system::engine_sys) behind the
//! Turn on / Turn off button. Start, stop and status run on worker threads; their results come back to the UI thread
//! as [`Ev`] through a channel the window drains. Nothing here talks to a port or ends a process itself.

use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_start_core::config_store;
use agent_start_core::engines::get_engine;
use agent_start_core::server_manager::{EndpointManager, Phase, Status, StopResult};
use agent_start_system::WinHost;
use agent_start_system::engine_sys::{WinEngineSys, data_dir};

/// What the workers report to the window.
pub enum Ev {
    Ready,
    StartFailed(String),
    Stopped(StopResult),
    Status { status: Status, engine_mb: Option<f64> },
}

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
        }
    }

    /// The status worker: every 2 s, off the UI thread (the identity probe is HTTP), status + the engine's RAM.
    pub fn start_status_worker(&self) {
        let Some(m) = self.mgr.clone() else { return };
        let tx = self.tx.clone();
        let pids = self.pids.clone();
        std::thread::Builder::new()
            .name("engine-status".into())
            .spawn(move || {
                loop {
                    let status = m.status();
                    let active = status.state == Phase::Active;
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
                Ev::Ready => self.ui = Ui::Serving,
                Ev::StartFailed(e) => {
                    self.ui = Ui::Idle;
                    self.note = Some(e);
                }
                Ev::Stopped(r) => {
                    if r.released || r.cancelled_start && r.ok {
                        self.ui = Ui::Idle;
                        self.model = None;
                        self.engine_mb = 0.0;
                        self.note = (r.ram_freed_mb >= 100.0).then(|| format!("Freed {:.1} GB", r.ram_freed_mb / 1024.0));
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
                            self.ui = Ui::Serving;
                            self.model = status.model_id;
                            self.engine_mb = engine_mb.unwrap_or(0.0);
                        }
                        Phase::Idle => {
                            if self.ui == Ui::Serving {
                                self.note = Some(format!("{} is no longer running", self.name));
                            }
                            self.ui = Ui::Idle;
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
