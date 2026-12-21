//! Construction, config.json / state.json persistence, supervisor reloads, model/engine switching, and Settings
//! behaviour setters for [`EngineCtl`].

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use agent_start_core::alias_controller::AliasController;
use agent_start_core::config_store;
use agent_start_core::engines::get_engine;
use agent_start_core::idle_watch::{self, IdleWatch};
use agent_start_core::metrics_store::{MAX_REQUESTS, MetricsStore};
use agent_start_core::toasts::ToastAction;
use agent_start_core::watch_controller::{WatchController, WatchHost};
use agent_start_system::engine_sys::data_dir;

use super::{Behaviour, ConfigWrite, EngineCtl, INSTALLING_NOTE, Pc, StopAct, Ui, WinPc};

/// The settings in <home>\config.json: (settings, why there are none, engine name).
fn read_settings(home: &Path) -> (Option<serde_json::Value>, Option<String>, String) {
    match load(&home.join("config.json")) {
        Ok(cfg) => {
            let name = get_engine(&cfg).name().to_string();
            (Some(cfg), None, name)
        }
        Err(e) => (None, Some(e), "Strata".to_string()),
    }
}

/// state.json as JSON (the Python app's saved choices); Null when missing or unreadable.
fn saved_state(path: &Path) -> serde_json::Value {
    std::fs::read(path)
        .ok()
        .and_then(|b| agent_start_core::strata_tuning::parse_run_config(&b))
        .map_or(serde_json::Value::Null, |v| v.to_serde())
}

/// state.json's idle_off_min (the Python app's Settings choice), read once; 0 (never) when missing or odd.
fn idle_choice(path: &Path) -> i64 {
    let Ok(bytes) = std::fs::read(path) else { return 0 };
    let Some(state) = agent_start_core::strata_tuning::parse_run_config(&bytes) else { return 0 };
    state.get(idle_watch::STATE_KEY).map_or(0, |v| idle_watch::parse(&v.to_serde()))
}

/// main._check_config: a config.json that cannot be read as settings (not UTF-8, not JSON, not an object) is moved
/// to config.bad.json and fresh default settings are written, and the user is told where the old file went; a
/// missing one gets the defaults (config_store.ensure_data_dir). Only this app's own files are touched. A file that
/// could not be read for another reason (locked, no permission) is left alone: the window says why it cannot start.
pub fn check_config(home: &Path) -> Option<String> {
    use config_store::ConfigError;
    let path = home.join("config.json");
    // only a file that is known not to be there is seeded (a file held by another program a moment is left alone)
    if let Ok(false) = path.try_exists() {
        let _ = std::fs::create_dir_all(home);
        return config_store::save_config(&config_store::defaults(), &path)
            .err()
            .map(|e| format!("Settings could not be created ({}): {e}", path.display()));
    }
    match config_store::load_config(&path) {
        Ok(_) | Err(ConfigError::Io(_)) => None,
        Err(first) => {
            // an earlier backup is kept: the next free name
            let mut bad = home.join("config.bad.json");
            let mut n = 1;
            while bad.try_exists().unwrap_or(true) && n < 100 {
                bad = home.join(format!("config.bad-{n}.json"));
                n += 1;
            }
            if let Err(e) = std::fs::rename(&path, &bad) {
                return Some(format!("Your settings file cannot be read ({first:?}) and could not be moved aside: {e}"));
            }
            match config_store::save_config(&config_store::defaults(), &path) {
                Ok(()) => Some(format!("Your settings file could not be read and was reset · the old file is {}",
                                       bad.display())),
                Err(e) => Some(format!("Your settings file could not be read and not reset: {e}")),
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

impl EngineCtl {
    /// Reads <data folder>\config.json (AGENT_START_HOME, else %APPDATA%\AgentStart). Without one the button stays
    /// off and says why: nothing is guessed.
    pub fn new() -> Self {
        let reset = check_config(&data_dir());
        let mut me = Self::with(data_dir(), Arc::new(WinPc));
        me.fit_precheck_on = true; // the real app runs the GPU-fit pre-check before a llama.cpp start
        if let Some(n) = reset {
            me.note = Some(n);
        }
        me
    }

    /// The controller for the data folder `home`, acting on the PC through `pc`.
    pub fn with(home: PathBuf, pc: Arc<dyn Pc>) -> Self {
        let (tx, rx) = channel();
        let (toast_tx, toast_rx) = channel();
        let t0 = Instant::now();
        let (cfg, setup_error, name) = read_settings(&home);
        let saved = saved_state(&home.join("state.json"));
        let alias = AliasController::new(saved.get("hermes_alias") == Some(&serde_json::Value::Bool(true)), true);
        let mut watch = WatchController::new(&saved);
        watch.cwd = std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
        let (mut mgr, mut watch_rx, mut resume_handle) = (None, None, None);
        let mut live_exclude = None;
        if let Some(cfg) = &cfg {
            let (wtx, wrx) = channel();
            let (m, w) = pc.build(&home, cfg, wtx, t0);
            mgr = Some(m);
            resume_handle = Some(w.resume_handle());
            live_exclude = Some(w.exclude_handle());
            watch.watchers = Some(Box::new(w));
            watch_rx = Some(wrx);
        }
        let cfg_copy = cfg.unwrap_or(serde_json::Value::Null);
        Self {
            mgr,
            setup_error,
            ui: Ui::Idle,
            note: None,
            update_installing: Rc::new(Cell::new(false)),
            model: None,
            engine_mb: 0.0,
            name,
            busy_ask: None,
            stop_pending: None,
            pending_idle_since: None,
            pending_retry: false,
            tool_wait: None,
            req_end: None,
            was_busy: false,
            exit_pending: false,
            exit_ask: false,
            quit_req: false,
            reopening: 0,
            reopen_stop: Arc::new(AtomicBool::new(false)),
            idle_stop: false,
            load: Default::default(),
            launched_at: None,
            launched_wall: None,
            load_reading: false,
            failed: None,
            crashed: None,
            crash_restart_once: saved.get("crash_restart_once").and_then(serde_json::Value::as_bool).unwrap_or(false),
            auto_restart_run: false,
            auto_restart_due: false,
            run_spawn: None,
            stop_asked_at: None,
            reply_toast: saved.get("reply_toast").and_then(serde_json::Value::as_bool).unwrap_or(true),
            window_front: false,
            reply: Default::default(),
            reply_tokens: None,
            fits: Default::default(),
            closable_mb: None,
            preview_apps: None,
            reopen_progress: None,
            applies_next: None,
            preview: None,
            need_mb: None,
            preview_at: None,
            preview_busy: false,
            expected_s: saved.get("last_cold_load_s").and_then(serde_json::Value::as_f64).unwrap_or(0.0),
            tx,
            rx,
            toast_tx,
            toast_rx,
            pids: Arc::new(Mutex::new(Vec::new())),
            tree_pids: Arc::new(Mutex::new(Vec::new())),
            metrics: MetricsStore::new(MAX_REQUESTS),
            metrics_fails: 0,
            ready_at: None,
            epoch: Arc::new(AtomicU64::new(0)),
            verified: Arc::new(AtomicBool::new(false)),
            sweep: None,
            records: Vec::new(),
            reopen_after: saved.get("reopen_after").and_then(serde_json::Value::as_bool).unwrap_or(true),
            skip_sweep_fits: saved.get("skip_sweep_when_fits").and_then(serde_json::Value::as_bool).unwrap_or(true),
            relaunched: Arc::new(Mutex::new(Vec::new())),
            cfg: cfg_copy,
            idle_minutes: idle_choice(&home.join("state.json")),
            idle: IdleWatch::new(),
            t0,
            skip_reopen_once: false,
            loaded: None,
            watch,
            watch_rx,
            start_token: 0,
            watch_reset: false,
            game_stop: None,
            game_idle_since: None,
            last_stop_game: None,
            polled: false,
            show_window_req: false,
            alias,
            hermes_default: AliasController::new(
                saved.get("hermes_default").and_then(serde_json::Value::as_bool).unwrap_or(true),
                true,
            ),
            hermes_missing_told: false,
            generation: Arc::new(AtomicU64::new(0)),
            pending_switch: None,
            queued_switch: None,
            queued_dropped: None,
            pending_engine: None,
            keep_records: false,
            reload_when_idle: false,
            resume_handle,
            live_exclude,
            reload_retry_at: None,
            usage: Some(agent_start_system::usage_file::UsageFile::open(
                home.join(agent_start_core::usage_history::FILE_NAME),
            )),
            home,
            pc,
            energy_j: Arc::new(Mutex::new(None)),
            vram_now: Arc::new(Mutex::new(None)),
            fit: crate::fit_probe::FitProbe::default(),
            fit_pending: None,
            fit_token: 0,
            gpu_fit_pre: false,
            fit_precheck_on: false,
            meter: Default::default(),
            served_acc: 0.0,
            served_last: None,
            served_model: None,
            served_epoch: 0,
        }
    }

    /// The settings changed on disk (a model or engine choice): build the supervisor again from config.json, with
    /// fresh watchers and workers. Only while nothing runs (Idle): a running engine is never left without the
    /// supervisor that knows it.
    pub fn reload(&mut self) -> bool {
        if self.reload_blocked().is_some() {
            return false;
        }
        self.drain_watch(); // a "that app closed" already reported by the old threads is handled, not dropped
        if self.reload_blocked().is_some() {
            return false; // that report turned the engine back on: the rebuild waits until it is off again
        }
        let (cfg, setup_error, name) = read_settings(&self.home);
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.verified.store(false, Ordering::SeqCst);
        self.pids.lock().unwrap().clear();
        self.tree_pids.lock().unwrap().clear();
        // the new threads start disarmed: the controller must know that, or it never arms them again
        self.watch.arm_games(false);
        self.watch.arm_memory(false);
        let resume = self.resume_handle.take().map(|h| h.take()); // the watch for a closing game, as it is
        self.watch.watchers = None; // ends the old watcher threads
        self.watch_rx = None;
        self.reload_when_idle = false;
        self.applies_next = None; // the saved launcher / program is the one the new supervisor starts
        self.mgr = None;
        self.setup_error = setup_error;
        self.name = name;
        self.cfg = cfg.clone().unwrap_or(serde_json::Value::Null);
        if let Some(cfg) = &cfg {
            let (wtx, wrx) = channel();
            let (m, w) = self.pc.build(&self.home, cfg, wtx, self.t0);
            self.mgr = Some(m);
            let handle = w.resume_handle();
            if let Some(r) = resume {
                handle.put(r); // same target, same start time (one clock): expiry and cancel carry over
            }
            self.resume_handle = Some(handle);
            self.live_exclude = Some(w.exclude_handle());
            self.watch.watchers = Some(Box::new(w));
            self.watch_rx = Some(wrx);
        }
        self.metrics = MetricsStore::new(MAX_REQUESTS);
        self.metrics_fails = 0;
        self.polled = false;
        self.model = None;
        self.loaded = None;
        self.start_status_worker();
        self.start_metrics_worker();
        true
    }

    /// Why the supervisor may not be rebuilt now: something runs, or the old one still has a process of its own or
    /// something on its port (a start that never answered, an identity it could not confirm). A new supervisor would
    /// not know that process and could never stop it.
    fn reload_blocked(&self) -> Option<String> {
        if self.ui != Ui::Idle {
            return Some(format!("{} is not off", self.name));
        }
        let m = self.mgr.as_ref()?;
        let (name, port) = (&self.name, m.port());
        (m.own_spawn_alive() || m.is_running())
            .then(|| format!("{name} still holds port {port} · turn it off (or wait for it to end) first"))
    }

    /// The change would leave something the engine cannot start (engine.plan_launch on the result; Python's
    /// switch_model runs the same check before it stops a serving model).
    fn trial(&self, write: &ConfigWrite) -> Result<(), String> {
        let path = self.home.join("config.json");
        let mut cfg = config_store::load_config(&path).map_err(|e| format!("Settings unreadable: {e:?}"))?;
        write(&mut cfg);
        let cfg = cfg.to_serde();
        get_engine(&cfg).plan_launch(&cfg, self.pc.host().as_ref()).map(|_| ()).map_err(|e| e.0)
    }

    /// Write one change to config.json (locked read-modify-write, the Python app's format) and reload. Refused,
    /// with nothing written, when the supervisor may not be rebuilt now.
    pub(super) fn write_config(&mut self, write: &ConfigWrite, label: &str) -> bool {
        if let Some(why) = self.reload_blocked() {
            self.note = Some(format!("Not changed: {why}"));
            return false;
        }
        let path = self.home.join("config.json");
        let res = config_store::update::<config_store::ConfigError>(&path, |c| {
            write(c);
            Ok(())
        });
        match res {
            Ok(_) => {
                if !self.reload() {
                    self.reload_when_idle = true; // the port was taken between the check and now: retried
                    self.reload_retry_at = Some(Instant::now());
                }
                self.note = Some(format!("Model set to {label}"));
                true
            }
            Err(e) => {
                self.note = Some(format!("Save failed: {e:?}"));
                false
            }
        }
    }

    /// The model picker's choice. Off: saved now. Serving: the engine is turned off (the normal, safe stop), then
    /// the choice is saved and the new model started; a running reply keeps the old model. Starting: kept for when
    /// it serves ("Switch when ready", flow::queue_switch). Preparing (the scan or the close-apps step; nothing
    /// launched): the new model's turn-on replaces it now (flow::switch_before_launch). Stopping: refused.
    pub fn apply_config(&mut self, write: ConfigWrite, label: String) -> Result<(), String> {
        if self.update_installing.get() {
            return Err(INSTALLING_NOTE.into());
        }
        if let Some((game, _)) = &self.game_stop {
            return Err(format!("{} is waiting to turn off for {game} · switch after that", self.name));
        }
        self.trial(&write).map_err(|e| format!("Can't switch to {label}: {e}"))?;
        match self.ui {
            Ui::Idle => {
                if self.write_config(&write, &label) {
                    self.note = Some(format!("Model set to {label} · Turn on to start it"));
                    Ok(())
                } else {
                    Err(self.note.clone().unwrap_or_default())
                }
            }
            Ui::Serving => {
                if self.mgr.is_none() {
                    return Err("No engine is set up".into());
                }
                // a running reply asks first (when it's done / now / keep running); a waiting exit gives way
                self.exit_pending = false;
                self.request_stop(StopAct::Switch(write, label))
            }
            Ui::Starting(_) => {
                self.queue_switch(write, label);
                Ok(())
            }
            Ui::Preparing => {
                // nothing launched yet: the new model's turn-on begins now. With the close-apps list open that is
                // at once; while the scan or the closing runs, as soon as that worker reports (switch_before_launch)
                self.queue_switch(write, label);
                if self.sweep.is_some() {
                    self.switch_before_launch();
                }
                Ok(())
            }
            Ui::Stopping => Err(format!("{} is stopping · try again in a moment", self.name)),
        }
    }

    /// The picker's engine choice (main.set_backend). Off: saved and the supervisor rebuilt now. Serving: the
    /// running engine is turned off first (the normal, safe stop; the apps closed for it come back), then the
    /// change is saved and the new engine's supervisor built; the new engine is not started (as in Python, which
    /// restarts into it). A running reply keeps the engine. Starting or stopping: refused.
    pub fn switch_engine(&mut self, write: ConfigWrite, name: &str) -> Result<(), String> {
        if self.update_installing.get() {
            return Err(INSTALLING_NOTE.into());
        }
        if let Some((game, _)) = &self.game_stop {
            return Err(format!("{} is waiting to turn off for {game}", self.name));
        }
        if self.ui == Ui::Serving {
            if self.pending_switch.is_some() || self.pending_engine.is_some() {
                return Err(format!("Wait until {} has finished", self.name));
            }
            if self.mgr.is_none() {
                return Err("No engine is set up".into());
            }
            self.exit_pending = false;
            return self.request_stop(StopAct::Engine(write, name.to_string()));
        }
        if self.ui != Ui::Idle {
            return Err(format!("Wait until {} has finished", self.name));
        }
        if self.write_config(&write, name) {
            self.note = Some(format!("Engine set to {name}"));
            Ok(())
        } else {
            Err(self.note.clone().unwrap_or_default())
        }
    }

    /// A switch of model or engine is on its way (stopping for it, waiting for a reply, asked, or queued): the model
    /// it goes to is not in config.json yet, so no model file may be deleted now.
    pub fn switch_waiting(&self) -> bool {
        let act = |a: &Option<StopAct>| a.as_ref().is_some_and(|a| !a.is_off());
        self.pending_switch.is_some() || self.pending_engine.is_some() || self.queued_switch.is_some()
            || act(&self.stop_pending) || act(&self.busy_ask)
    }

    /// The Models page's Use on another engine's model: [`Self::switch_engine`] with a change that also picks the
    /// model, checked first (as `apply_config` does) so a model that cannot start never turns the running one off.
    pub fn switch_engine_model(&mut self, write: ConfigWrite, engine: &str, model: &str) -> Result<(), String> {
        self.trial(&write).map_err(|e| format!("Can't switch to {model}: {e}"))?;
        self.switch_engine(write, &format!("{model} ({engine})"))
    }

    /// The Behaviour choices as they are now (for the Settings window).
    pub fn behaviour(&self) -> Behaviour {
        Behaviour {
            game_action: self.watch.game_action,
            memory_action: self.watch.mem_action,
            resume_action: self.watch.resume_action,
            idle_minutes: self.idle_minutes,
            reopen_after: self.reopen_after,
            alias: self.alias.pref,
            alias_supported: self.mgr.as_ref().is_some_and(|m| m.engine().id() == "llama_cpp"),
            idle_supported: self.mgr.as_ref().is_some_and(|m| matches!(m.engine().id(), "strata" | "llama_cpp")),
            engine: self.name.clone(),
        }
    }

    /// Settings: one Behaviour choice, applied now and saved to state.json (watch_controller's own setters for the
    /// three app choices). `what`: games / memory / resume (an action id) or idle (minutes as text).
    pub fn set_choice(&mut self, what: &str, value: &str) {
        match what {
            "games" => self.with_watch(|w, h| w.set_game_action(h, value)),
            "memory" => self.with_watch(|w, h| w.set_memory_action(h, value)),
            "resume" => self.with_watch(|w, h| w.set_resume_action(h, value)),
            "idle" => {
                self.idle_minutes = idle_watch::parse(&serde_json::Value::from(value.parse::<i64>().unwrap_or(0)));
                self.idle.reset(); // counts from now
                self.save_state(idle_watch::STATE_KEY, serde_json::Value::from(self.idle_minutes));
            }
            _ => {}
        }
    }

    /// Settings: one automatic restart after a crash (off by default).
    pub fn set_crash_restart_once(&mut self, on: bool) {
        self.crash_restart_once = on;
        self.save_state("crash_restart_once", serde_json::Value::Bool(on));
    }

    /// Settings: the "Reply finished" toast (on by default).
    pub fn set_reply_toast(&mut self, on: bool) {
        self.reply_toast = on;
        self.save_state("reply_toast", serde_json::Value::Bool(on));
    }

    /// Settings: reopen the apps closed for the engine after Turn off (main.set_reopen_pref).
    pub fn set_reopen_after(&mut self, on: bool) {
        self.reopen_after = on;
        self.save_state("reopen_after", serde_json::Value::Bool(on));
    }

    /// Settings: skip the close-apps list when the model surely fits (on by default).
    pub fn set_skip_sweep_fits(&mut self, on: bool) {
        self.skip_sweep_fits = on;
        self.save_state("skip_sweep_when_fits", serde_json::Value::Bool(on));
    }

    /// Settings: keep Hermes' default model in step (on by default); on brings it in step now while serving.
    pub fn set_hermes_default(&mut self, on: bool) {
        self.hermes_default.set_pref(on);
        self.save_state("hermes_default", serde_json::Value::Bool(on));
        if on {
            self.alias_check();
        }
    }

    /// Settings: keep Hermes' alias in step (AliasController.set_pref); on while serving brings it in step now.
    pub fn set_alias(&mut self, on: bool) {
        self.alias.set_pref(on);
        self.save_state("hermes_alias", serde_json::Value::Bool(on));
        if on {
            self.alias_check();
        }
    }

    /// Settings saved a change to config.json that the supervisor reads (protected apps, not-a-game, the engine's
    /// files): the copy the watchers and the next start use is read again. While the engine runs, the supervisor is
    /// kept and the change applies after Turn off.
    pub fn config_changed(&mut self) {
        self.live_game_exclude();
        if !self.reload() {
            self.reload_when_idle = true; // after Turn off (or once the old engine's port is free)
            self.reload_retry_at = Some(Instant::now());
        }
    }

    /// The not-a-game list as saved now, handed to the running watchers (they read it each pass).
    fn live_game_exclude(&self) {
        let Ok(cfg) = config_store::load_config(&self.home.join("config.json")) else { return };
        let list = match cfg.to_serde().get("game_exclude") {
            Some(serde_json::Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
            _ => Vec::new(),
        };
        if let Some(l) = &self.live_exclude {
            l.set(list);
        }
    }

    /// Where a second start's request goes (core::protocol: the same handling as a click on this run's toasts).
    pub fn toast_sender(&self) -> Sender<ToastAction> {
        self.toast_tx.clone()
    }

    /// Settings' "Add a running app": the apps the detector would offer for closing, with the protected list
    /// ignored (detector.list_whitelist_candidates), as a job for a worker thread. A read-only scan: nothing is
    /// closed. Empty when no supervisor is built (no settings).
    pub fn running_apps_job(&self) -> impl FnOnce() -> Vec<String> + Send + 'static {
        let mut view = self.worker_view();
        if let Some(m) = view.cfg.as_object_mut() {
            m.insert("user_whitelist".into(), serde_json::Value::Array(Vec::new()));
        }
        move || view.scan().map(|(apps, _)| apps.into_iter().map(|a| a.name).collect()).unwrap_or_default()
    }
}
