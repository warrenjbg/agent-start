//! The window's side of the engine: the real supervisor (core::server_manager on system::engine_sys) behind the
//! Turn on / Turn off button. Start, stop and status run on worker threads; their results come back to the UI thread
//! as [`Ev`] through a channel the window drains. Nothing here talks to a port or ends a process itself.

use std::cell::Cell;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_start_core::config_store;
use agent_start_core::detector::{App, ProcInfo};
use agent_start_core::engines::{Engine, Host, HttpReply, get_engine};
use agent_start_core::idle_watch::{self, IdleWatch};
use agent_start_core::ram_plan::{self, RamPlan};
use agent_start_core::sweep::{LaunchPlan, LaunchRecord, Seen, Target, classify, launch_plan, remember, select};
use agent_start_core::engines::llama_poller::{LlamaCppPoller, ReadSeek};
use agent_start_core::metrics_store::{MAX_REQUESTS, MetricsSample, MetricsStore, StrataPoller, WarnLimiter};
use agent_start_core::server_manager::{EndpointManager, Phase, ProcessIdentity, Status, StopResult};
use agent_start_system::WinHost;
use agent_start_system::engine_sys::{WinEngineSys, data_dir};
use agent_start_system::sweep::CloseResult;
use agent_start_core::toasts::ToastAction;
use agent_start_core::watch_controller::{HostState, Src, WatchController, WatchHost};
use agent_start_system::toasts::OnAction;

use agent_start_core::alias_controller::{AliasController, AliasView};

use crate::watchers::{WatchEv, Watchers, wall_now};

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

/// The list the user ticks before a start ("Free up RAM first?").
pub struct SweepChoice {
    pub seen: Seen,
    /// (pid, create time, name, RAM MB, ticked), biggest first
    pub rows: Vec<(u32, f64, String, f64, bool)>,
    /// each row's VRAM and whether it has windows (closing it may lose unsaved work)
    pub extras: Vec<SweepExtra>,
    /// the RAM plan the ticks were made from (the verdict line re-checks it as the user ticks), and whether the
    /// model's needs were measured (else no full-RAM promise: "May need SSD mode")
    pub plan: Option<RamPlan>,
    pub sure: bool,
}

/// What a row shows besides its name and RAM.
#[derive(Clone, Debug, PartialEq)]
pub struct SweepExtra {
    pub vram_mb: Option<f64>,
    pub unsaved: bool,
    /// the exe's path, for the list's display name only (read from its version info; never matched or run)
    pub exe: String,
}

impl SweepExtra {
    pub fn of(a: &App) -> Self {
        Self { vram_mb: a.vram_mb, unsaved: !a.hwnds.is_empty() || a.category == "window", exe: a.exe.clone() }
    }
}

impl SweepChoice {
    /// The close button states its cost ("Close 3 & start · 5.2 GB"; none ticked: off), and the one verdict line
    /// under the heading, from the corrected prediction as the user ticks: (text, warn).
    pub fn live(&self) -> (String, bool, Option<(String, bool)>) {
        let picked: Vec<_> = self.rows.iter().filter(|r| r.4).collect();
        let freed: f64 = picked.iter().map(|r| r.3).sum();
        let gb = |mb: f64| ram_plan::format_gb(Some(mb));
        let button = if picked.is_empty() {
            "Close & start".to_string()
        } else {
            format!("Close {} & start · {}", picked.len(), gb(freed))
        };
        let line = self.plan.as_ref().map(|r| {
            let short = r.need_mb - r.available_mb - freed;
            if short > 0.0 {
                (format!("~{} short: will read from SSD", gb(short)), true)
            } else if !self.sure {
                ("May need SSD mode".to_string(), true)
            } else if r.enough_now {
                ("Enough RAM for full speed".to_string(), false)
            } else {
                ("Enough RAM for full speed once these close".to_string(), false)
            }
        });
        (button, !picked.is_empty(), line)
    }
}

/// A preview scan while off runs at most this often (the window on screen only).
const PREVIEW_S: f64 = 30.0;

/// The Off block's "Closes … first" line: the apps Turn on would close (the RAM plan's ticks, else all that could
/// close) as (process name, exe path), their RAM in MB, and whether the scan's RAM plan found enough RAM free now
/// (None: no plan), which the start flow's own rule (EngineCtl::sweep_skipped) reads to tell whether Turn on closes
/// anything at all. Display only: never a close target (a close always works from the start's own fresh scan).
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewApps {
    pub apps: Vec<(String, String)>,
    pub mb: f64,
    pub enough_now: Option<bool>,
}

/// The preview's apps (see PreviewApps). None: nothing could close.
pub fn preview_row(apps: &[App], plan: Option<&RamPlan>) -> Option<PreviewApps> {
    let ticked: Vec<&App> = match plan {
        Some(p) => apps.iter().filter(|a| p.preticked_pids.contains(&i64::from(a.pid))).collect(),
        None => apps.iter().filter(|a| a.preselect).collect(),
    };
    let pool: Vec<&App> = if ticked.is_empty() { apps.iter().collect() } else { ticked };
    if pool.is_empty() {
        return None;
    }
    Some(PreviewApps {
        apps: pool.iter().map(|a| (a.name.clone(), a.exe.clone())).collect(),
        mb: pool.iter().map(|a| a.ram_mb).sum(),
        enough_now: plan.map(|p| p.enough_now),
    })
}

/// An app's name as the window says it: "Brave" for brave.exe (display text only, core::app_names).
fn shown_name(process: &str) -> String {
    agent_start_core::app_names::display_name(process, None, None)
}

/// "Brave" / "Brave, Discord" / "Brave, Discord +3 more": two names at most, each short, case kept.
pub fn names_row<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let all: Vec<&str> = names.collect();
    let shown: Vec<String> = all.iter().take(2).map(|n| agent_start_core::text_util::short(n, 20)).collect();
    let more = if all.len() > 2 { format!(" +{} more", all.len() - 2) } else { String::new() };
    format!("{}{more}", shown.join(", "))
}

/// app_workers.format_preview: "2 apps to close · 4.1 GB · Chrome, Discord" (the apps the RAM plan would tick, else
/// all that could close), the names cut to one line with "+2 more".
pub fn format_preview(apps: &[App], plan: Option<&RamPlan>) -> String {
    if apps.is_empty() {
        return "Nothing to close".into();
    }
    let ticked: Vec<&App> = match plan {
        Some(p) => apps.iter().filter(|a| p.preticked_pids.contains(&i64::from(a.pid))).collect(),
        None => apps.iter().filter(|a| a.preselect).collect(),
    };
    let s = |n: usize| if n == 1 { "" } else { "s" };
    let gb = |v: &[&App]| ram_plan::format_gb(Some(v.iter().map(|a| a.ram_mb).sum()));
    let all: Vec<&App> = apps.iter().collect();
    let (head, pool) = if ticked.is_empty() {
        (format!("{} app{} could close · {}", all.len(), s(all.len()), gb(&all)), all)
    } else {
        (format!("{} app{} to close · {}", ticked.len(), s(ticked.len()), gb(&ticked)), ticked)
    };
    let mut shown: Vec<String> = Vec::new();
    for a in &pool {
        let n = agent_start_core::text_util::short(&a.name, 20);
        if !shown.is_empty() && shown.join(", ").len() + n.len() + 10 > 46 {
            break;
        }
        shown.push(n);
    }
    let more = if pool.len() > shown.len() { format!(" +{} more", pool.len() - shown.len()) } else { String::new() };
    format!("{head} · {}{more}", shown.join(", "))
}

/// Metrics poll period while serving (Strata's own Monitor polls as often).
const LIVE_POLL_S: f64 = 1.0;
/// A poll after a longer gap asks for every finished request the engine keeps (the bars are complete again).
const CATCH_UP_GAP_S: f64 = 3.0;
/// A poll that keeps failing is logged at WARNING at most this often.
const WARN_EVERY_S: f64 = 60.0;
/// A stop for a game / memory waits until the model has been idle this long (main.IDLE_GRACE_S)...
const IDLE_GRACE_S: f64 = 6.0;
/// ...and runs anyway after this many failed polls (a game may have pushed the engine into swap).
const GAME_STOP_METRICS_FAILS: u32 = 5;
/// Without polls (an engine without a poller) a game stop the engine refused as busy is tried again this
/// often, from the status ticks.
const GAME_STOP_RETRY_S: f64 = 10.0;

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

/// The metrics reader of an engine: its speeds, live state and finished requests.
enum Poller {
    Strata(StrataPoller),
    Llama(LlamaCppPoller),
}

impl Poller {
    fn for_engine(id: &str) -> Option<Poller> {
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

/// One change to config.json (a model or engine choice), applied inside config_store's locked read-modify-write.
pub type ConfigWrite = Arc<dyn Fn(&mut agent_start_core::pyjson::PyValue) + Send + Sync>;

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
            update_installing: Rc::default(),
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

    pub fn sweep_toggle(&mut self, i: usize) {
        if let Some(row) = self.sweep.as_mut().and_then(|s| s.rows.get_mut(i)) {
            row.4 = !row.4;
        }
    }

    /// The list's ×. Without a list it was answered already (the window drops it a moment later): nothing to cancel.
    pub fn sweep_cancel(&mut self) {
        if self.sweep.is_none() {
            return;
        }
        self.abandon_queued_switch(); // the start it waited for will not happen
        self.sweep = None;
        self.ui = Ui::Idle;
        if std::mem::take(&mut self.keep_records) {
            self.reopen(); // the start after a model switch was cancelled: the old model's closed apps come back
        }
    }

    /// Start without closing anything (a second answer does nothing, as above).
    pub fn sweep_skip(&mut self) {
        if self.sweep.take().is_none() {
            return;
        }
        self.keep_records = false; // nothing closed now: the kept records stay as they are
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
                    let mut r = me.pc.close(&targets);
                    r.failed.extend(refused.into_iter().map(|(n, why)| (n, 0, why)));
                    r
                }
                None => CloseResult {
                    failed: vec![("*".into(), 0, "the process list could not be read; nothing closed".into())],
                    ..Default::default()
                },
            };
            let _ = me.tx.send(Ev::Swept(res));
        });
    }

    /// After Turn off: start again what the last sweep closed (not games; never twice), one per second. The worker
    /// always reports back when it is done (an exit waits for it). With "Reopen closed apps" off, nothing starts by
    /// itself: the apps stay as the one-click Reopen offer, as do the games the worker leaves.
    fn reopen(&mut self) {
        if std::mem::take(&mut self.skip_reopen_once) || self.records.is_empty() || !self.reopen_after {
            return; // kept for the offer (a game / idle stop, or reopening is off)
        }
        let records = std::mem::take(&mut self.records);
        self.spawn_reopen(records, false);
    }

    /// main._request_preview: while off (and the window is on screen), at most every PREVIEW_S, a read-only scan
    /// on a worker says what Turn on would offer to close and what the engine needs. Nothing is closed or started.
    pub fn request_preview(&mut self) {
        if self.ui != Ui::Idle || self.preview_busy || self.mgr.is_none() || self.setup_action().is_some()
            || self.failed.is_some()
            || self.crashed.is_some()
            || self.preview_at.is_some_and(|t| t.elapsed().as_secs_f64() < PREVIEW_S)
        {
            return;
        }
        self.preview_at = Some(Instant::now());
        self.preview_busy = true;
        // the fit badge's figures for the configured model (read again only when its files changed)
        if let Some(src) = crate::fit_read::source_of(&self.cfg) {
            self.fits.refresh(vec![src], || {});
        }
        let me = self.worker_view();
        let spawned = std::thread::Builder::new().name("preview".into()).spawn(move || {
            let apps = me.scan().map(|(apps, _)| apps);
            let plan = apps.as_deref().and_then(|a| me.ram_plan(a));
            let need = me.pc.avail_mb().and_then(|a| crate::fit_read::strata_need_now(&me.cfg, a)).map(|n| n.0 * 1024.0);
            let closable = apps.as_ref().map(|a| a.iter().map(|a| a.ram_mb).sum::<f64>());
            let row = apps.as_deref().and_then(|a| preview_row(a, plan.as_ref()));
            let _ = me.tx.send(Ev::Preview(apps.map(|a| format_preview(&a, plan.as_ref())), need, closable, row));
        });
        if spawned.is_err() {
            self.preview_busy = false;
        }
    }

    /// The one-click Reopen offer (main._offer_text): "Reopen Discord" / "Reopen 3 closed apps", while off.
    pub fn reopen_offer(&self) -> Option<String> {
        if self.ui != Ui::Idle || self.reopening > 0 || self.records.is_empty() || self.exit_pending {
            return None;
        }
        // the apps a reopen would skip (elevated, system, gone) are not offered (Python leaves them out too)
        let host = self.pc.host();
        let (auto, manual, _) = classify(&self.records, host.as_ref());
        let first = auto.first().or(manual.first())?;
        Some(match auto.len() + manual.len() {
            1 => {
                let name = shown_name(&first.name);
                format!("Reopen {}", agent_start_core::text_util::short(&name, 26))
            }
            n => format!("Reopen {n} closed apps"),
        })
    }

    /// The "closed last time" card while off: (text, Reopen button shown). The apps the Reopen offer would start
    /// ("Brave was closed last time"), or the reopen's progress while it runs; None: nothing to say. No size: what
    /// the turn-off freed is the engine's memory, not these apps'.
    pub fn closed_row(&self) -> Option<(String, bool)> {
        if self.ui != Ui::Idle || self.exit_pending {
            return None;
        }
        if self.reopening > 0 {
            return self.reopen_progress.clone().map(|p| (p, false));
        }
        self.reopen_offer()?;
        let host = self.pc.host();
        let (auto, manual, _) = classify(&self.records, host.as_ref());
        let shown: Vec<String> = auto.iter().chain(manual.iter()).map(|r| shown_name(&r.name)).collect();
        let names = names_row(shown.iter().map(String::as_str));
        let verb = if auto.len() + manual.len() == 1 { "was" } else { "were" };
        Some((format!("{names} {verb} closed last time"), true))
    }

    /// The offer was clicked: exactly these apps start again, games included (the user asked), one per second.
    pub fn reopen_now(&mut self) {
        if self.reopen_offer().is_none() {
            return;
        }
        let records = std::mem::take(&mut self.records);
        let n = records.len();
        self.note = Some(format!("Reopening {n} app{}…", plural(n)));
        self.spawn_reopen(records, true);
    }

    /// The reopen worker: `all` starts every record (the click), else only the ones that are not games (those come
    /// back as the offer). "Reopening apps 2/3" as it goes; an app the user opened again already is skipped.
    fn spawn_reopen(&mut self, records: Vec<LaunchRecord>, all: bool) {
        self.reopening += 1;
        self.reopen_stop = Arc::new(AtomicBool::new(false)); // this worker's own stop
        let (me, stop, token) = (self.worker_view(), self.reopen_stop.clone(), self.start_token);
        std::thread::spawn(move || {
            let host = me.pc.host();
            let (auto, manual, skipped) = classify(&records, host.as_ref());
            let mut go: Vec<LaunchRecord> = auto.iter().map(|r| (*r).clone()).collect();
            let mut left: Vec<LaunchRecord> = manual.iter().map(|r| (*r).clone()).collect();
            if all {
                go.append(&mut left);
            }
            let running = me.pc.running_exes();
            let mut started = Vec::new();
            let mut lines = Vec::new();
            let total = go.len();
            for (k, r) in go.iter().enumerate() {
                if !r.exe.is_empty() && running.contains(&r.exe.to_lowercase()) {
                    continue; // the user opened it again already
                }
                if k > 0 {
                    std::thread::sleep(Duration::from_secs(1));
                }
                if stop.load(Ordering::SeqCst) {
                    break; // a new start: the rest are not started over the engine
                }
                match launch_plan(r, host.as_ref()).and_then(|p| me.pc.launch(&p)) {
                    Ok(id) => {
                        me.relaunched.lock().unwrap().push((id.pid, id.create_time));
                        started.push(r.name.clone());
                        if k + 1 < total {
                            let _ = me.tx.send(Ev::ReopenProgress(format!("Reopening apps {}/{total} · {} started",
                                                                          k + 1, r.name)));
                        }
                    }
                    Err(e) => lines.push(format!("{}: {e}", r.name)),
                }
            }
            if !started.is_empty() {
                lines.insert(0, format!("Reopened {}", started.join(", ")));
            }
            if !left.is_empty() {
                let names: Vec<&str> = left.iter().map(|r| r.name.as_str()).collect();
                lines.push(format!("Not reopened (games): {}", names.join(", ")));
            }
            for (r, why) in skipped {
                lines.push(format!("{}: {why}", r.name));
            }
            let _ = me.tx.send(Ev::Reopened(lines.join(" · "), left, token));
        });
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
    fn write_config(&mut self, write: &ConfigWrite, label: &str) -> bool {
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

    /// Settings: keep Hermes' alias in step (AliasController.set_pref); on while serving brings it in step now.
    /// Settings: keep Hermes' default model in step (on by default); on brings it in step now while serving.
    pub fn set_hermes_default(&mut self, on: bool) {
        self.hermes_default.set_pref(on);
        self.save_state("hermes_default", serde_json::Value::Bool(on));
        if on {
            self.alias_check();
        }
    }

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

    /// One poll of the live GPU-fit check (metrics_worker._FitProbe): llama.cpp only, while serving.
    fn fit_step(&mut self, epoch: u64) {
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

    /// What the watchers found, then arm / disarm them for the state now and deliver what was held back (main's
    /// tick: arm_memory + deliver_queued every second).
    fn drain_watch(&mut self) {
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
    fn drain_toasts(&mut self) {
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
    fn with_watch(&mut self, f: impl FnOnce(&mut WatchController, &mut EngineCtl)) {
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
    fn alias_check(&mut self) {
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
    fn new_start(&mut self) {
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
    fn clear_stop_toast(&self) {
        if let Some(m) = &self.mgr {
            m.clear_next_toast();
        }
    }

    /// Every poll while a game / memory stop waits: run it once the model has been idle for IDLE_GRACE_S (or the
    /// engine's longer grace), or at once when the polls keep failing (the game may have pushed it into swap).
    fn check_game_stop(&mut self) {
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

/// This app's environment as text (for finding hermes.exe; values that are not Unicode are read lossily).
fn app_env() -> Vec<(String, String)> {
    std::env::vars_os().map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())).collect()
}

/// state.json as JSON (the Python app's saved choices); Null when missing or unreadable.
fn saved_state(path: &Path) -> serde_json::Value {
    std::fs::read(path)
        .ok()
        .and_then(|b| agent_start_core::strata_tuning::parse_run_config(&b))
        .map_or(serde_json::Value::Null, |v| v.to_serde())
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

/// Serving time and the GPU energy are added to the history this often (metrics_worker.USAGE_FLUSH_S).
const USAGE_FLUSH_S: f64 = 60.0;

impl EngineCtl {
    /// One poll's usage steps (metrics_worker._extras): count the finished requests, the serving time (capped at
    /// 5 s a poll: sleep is not serving) and the card's energy while serving; once a minute, into usage.json.
    fn usage_step(&mut self, epoch: u64, sample: Option<&MetricsSample>) {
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
    fn usage_idle(&mut self) {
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

/// state.json's idle_off_min (the Python app's Settings choice), read once; 0 (never) when missing or odd.
fn idle_choice(path: &Path) -> i64 {
    let Ok(bytes) = std::fs::read(path) else { return 0 };
    let Some(state) = agent_start_core::strata_tuning::parse_run_config(&bytes) else { return 0 };
    state.get(idle_watch::STATE_KEY).map_or(0, |v| idle_watch::parse(&v.to_serde()))
}

/// What a worker thread may use: the supervisor, the config, the channel back, the released set.
struct WorkerView {
    mgr: Option<Arc<dyn Supervisor>>,
    cfg: serde_json::Value,
    tx: Sender<Ev>,
    relaunched: Arc<Mutex<Vec<(u32, f64)>>>,
    pc: Arc<dyn Pc>,
}

impl WorkerView {
    /// The scan the detector would show (protected: the engine's tree and launcher, this app's tree but the apps it
    /// started again).
    fn scan(&self) -> Option<(Vec<App>, BTreeMap<u32, ProcInfo>)> {
        let m = self.mgr.as_ref()?;
        let released = self.relaunched.lock().unwrap().clone();
        self.pc.scan(&self.cfg, m.engine(), m.protected_pids(), released)
    }

    /// Does the engine get its fast full-RAM mode, and which apps would get it there? None if unknown.
    fn ram_plan(&self, apps: &[App]) -> Option<RamPlan> {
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

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn load(path: &Path) -> Result<serde_json::Value, String> {
    if !path.is_file() {
        return Err(format!("No settings yet ({}) · set up the engine in the Python app first", path.display()));
    }
    config_store::load_config(path).map(|c| c.to_serde()).map_err(|e| format!("Settings unreadable: {e:?}"))
}

mod badges;
mod crash;
mod flow;
mod hermes_default;
pub use crash::Crash;
pub use flow::{Busy, Exit, ExitKind, StopAct};

#[cfg(test)]
mod tests;
