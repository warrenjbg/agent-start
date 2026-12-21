//! EngineCtl on recorders: a supervisor that only records start / stop and fires their callbacks when the test says
//! so, watchers with no threads behind them, and a PC whose scan, close, launch and toasts only record. Nothing is
//! started, closed, ended, contacted or shown; the data folder is a fresh temporary folder per test.
//!
//! The first tests pin the five problems the last review found in this file (8a5d43b, ca2d156); each was checked to
//! fail with its fix reverted.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_start_core::detector::{App, ProcInfo};
use agent_start_core::engines::{Engine, Host, HttpReply, get_engine};
use agent_start_core::game_watch::GameStart;
use agent_start_core::pyjson::{PyValue, from_serde};
use agent_start_core::resume_watch::target_for_game;
use agent_start_core::server_manager::{Phase, ProcessIdentity, Status, StopResult};
use agent_start_core::sweep::{LaunchPlan, LaunchRecord, Target};
use agent_start_core::toasts::ToastAction;
use agent_start_system::sweep::CloseResult;
use agent_start_system::toasts::OnAction;
use serde_json::{Value, json};

use super::{Busy, ConfigWrite, EngineCtl, Ev, INSTALLING_NOTE, Pc, Poller, StopAct, Supervisor, Ui};
use agent_start_core::metrics_store::RequestEnd;
use crate::watchers::{WatchEv, WatchProbe, Watchers};

const SRV: &str = r"C:\llama\llama-server.exe";
const MODEL_A: &str = r"C:\models\a.gguf";
const MODEL_B: &str = r"C:\models\b.gguf";
const PORT: u16 = 19931;

// ---------------------------------------------------------------- recorders

type Ready = (Box<dyn FnOnce() + Send>, Box<dyn FnOnce(String) + Send>);
type Stopped = Box<dyn FnOnce(StopResult) + Send>;
type Shown = (String, String, Vec<(String, ToastAction)>, OnAction);

/// The supervisor: start / stop are recorded and wait for the test to fire their callback.
struct FakeSup {
    engine: Box<dyn Engine>,
    /// something answers on the port / the old supervisor's own process is alive
    running: AtomicBool,
    own: AtomicBool,
    /// is_running() turns true from this call on (a program that takes the port between two checks)
    busy_from_call: AtomicUsize,
    running_calls: AtomicUsize,
    stop_ok: AtomicBool,
    starts: AtomicUsize,
    stops: Mutex<Vec<bool>>,
    ready: Mutex<Option<Ready>>,
    stopped: Mutex<Option<Stopped>>,
    next_toast: Mutex<Option<(String, String)>>,
    /// the supervisor's own child has exited with this code (crash recovery)
    exit: Mutex<Option<i64>>,
}

impl FakeSup {
    fn new(cfg: &Value) -> Self {
        Self {
            engine: get_engine(cfg),
            running: AtomicBool::new(false),
            own: AtomicBool::new(false),
            busy_from_call: AtomicUsize::new(usize::MAX),
            running_calls: AtomicUsize::new(0),
            stop_ok: AtomicBool::new(true),
            starts: AtomicUsize::new(0),
            stops: Mutex::new(Vec::new()),
            ready: Mutex::new(None),
            stopped: Mutex::new(None),
            next_toast: Mutex::new(None),
            exit: Mutex::new(None),
        }
    }
    fn fire_ready(&self) {
        let (ok, _) = self.ready.lock().unwrap().take().expect("no start waiting");
        ok();
    }
    fn fire_failed(&self, why: &str) {
        let (_, failed) = self.ready.lock().unwrap().take().expect("no start waiting");
        failed(why.to_string());
    }
    fn fire_stopped(&self, r: StopResult) {
        let cb = self.stopped.lock().unwrap().take().expect("no stop waiting");
        cb(r);
    }
    fn stop_count(&self) -> usize {
        self.stops.lock().unwrap().len()
    }
}

impl Supervisor for FakeSup {
    fn engine(&self) -> &dyn Engine {
        self.engine.as_ref()
    }
    fn port(&self) -> u16 {
        PORT
    }
    fn is_running(&self) -> bool {
        let n = self.running_calls.fetch_add(1, Ordering::SeqCst);
        self.running.load(Ordering::SeqCst) || n >= self.busy_from_call.load(Ordering::SeqCst)
    }
    fn own_spawn_alive(&self) -> bool {
        self.own.load(Ordering::SeqCst)
    }
    fn start_endpoint(&self, on_ready: Box<dyn FnOnce() + Send>, on_error: Box<dyn FnOnce(String) + Send>) -> bool {
        self.starts.fetch_add(1, Ordering::SeqCst);
        *self.ready.lock().unwrap() = Some((on_ready, on_error));
        true
    }
    fn stop_endpoint(&self, on_stopped: Box<dyn FnOnce(StopResult) + Send>, force: bool) -> bool {
        if !self.stop_ok.load(Ordering::SeqCst) {
            return false;
        }
        self.stops.lock().unwrap().push(force);
        *self.stopped.lock().unwrap() = Some(on_stopped);
        true
    }
    fn status(&self) -> Status {
        Status { state: Phase::Idle, pid: None, model_id: None, adopted: false, log_path: None, loaded: None }
    }
    fn engine_pids(&self) -> HashSet<u32> {
        HashSet::new()
    }
    fn protected_pids(&self) -> HashSet<u32> {
        HashSet::new()
    }
    fn engine_memory_mb(&self) -> Option<f64> {
        None
    }
    fn engine_http(&self, _method: &str, _path: &str, _timeout: f64) -> HttpReply {
        HttpReply::default() // never reached: the tests run no metrics worker
    }
    fn set_next_toast(&self, title: &str, msg: &str) {
        *self.next_toast.lock().unwrap() = Some((title.into(), msg.into()));
    }
    fn clear_next_toast(&self) {
        *self.next_toast.lock().unwrap() = None;
    }
    fn spawn_exit(&self) -> Option<i64> {
        *self.exit.lock().unwrap()
    }
    fn own_spawn(&self) -> Option<ProcessIdentity> {
        Some(ProcessIdentity { pid: 4242, create_time: 4242.0 }) // the run this app started (FakeSup never adopts)
    }
}

/// Files that "exist"; nothing is read from the disk.
struct TestHost {
    files: HashSet<String>,
}

impl Host for TestHost {
    fn cwd(&self) -> String {
        r"C:\cwd".into()
    }
    fn env(&self, _key: &str) -> Option<String> {
        None
    }
    fn is_file(&self, path: &str) -> bool {
        self.files.iter().any(|f| f.eq_ignore_ascii_case(path))
    }
    fn is_dir(&self, path: &str) -> bool {
        path.eq_ignore_ascii_case(r"C:\llama")
    }
}

/// One supervisor build: the supervisor, its watchers' state, and the watchers' channel.
struct Built {
    sup: Arc<FakeSup>,
    probe: WatchProbe,
    tx: Sender<WatchEv>,
}

struct FakePc {
    host: Arc<TestHost>,
    built: Mutex<Vec<Built>>,
    /// what the next scans show
    apps: Mutex<Vec<App>>,
    /// what the next close reports as closed
    close_records: Mutex<Vec<LaunchRecord>>,
    closed: Mutex<Vec<Vec<u32>>>,
    launched: Mutex<Vec<String>>,
    toasts: Mutex<Vec<Shown>>,
    /// the old supervisor's state is copied into the next one built (the PC does not change with the settings)
    carry: Mutex<Option<(bool, bool)>>,
    /// the GPU-fit pre-check's answer (a recorder: nothing is run) and how often it was asked
    fit: Mutex<Option<bool>>,
    fit_asked: AtomicUsize,
    /// hermes.exe as found (None: not there), the default-model updates asked for (model, url) and their answer
    hermes: Mutex<Option<String>>,
    hermes_jobs: Mutex<Vec<(String, String)>>,
    hermes_changes: AtomicBool,
    /// what hermes_default refuses with (None: it does not)
    hermes_refuses: Mutex<Option<String>>,
    /// the RAM free now (None: unknown, as the fit check then is)
    avail: Mutex<Option<f64>>,
}

impl FakePc {
    fn new() -> Arc<Self> {
        let files = [SRV, MODEL_A, MODEL_B, r"C:\Apps\editor.exe", r"C:\Apps\chat.exe"];
        Arc::new(Self {
            host: Arc::new(TestHost { files: files.iter().map(|s| s.to_string()).collect() }),
            built: Mutex::new(Vec::new()),
            apps: Mutex::new(Vec::new()),
            close_records: Mutex::new(Vec::new()),
            closed: Mutex::new(Vec::new()),
            launched: Mutex::new(Vec::new()),
            toasts: Mutex::new(Vec::new()),
            carry: Mutex::new(None),
            fit: Mutex::new(None),
            fit_asked: AtomicUsize::new(0),
            hermes: Mutex::new(Some(r"C:\hermes\hermes.exe".into())),
            hermes_jobs: Mutex::new(Vec::new()),
            hermes_changes: AtomicBool::new(false),
            hermes_refuses: Mutex::new(None),
            avail: Mutex::new(None),
        })
    }
    fn builds(&self) -> usize {
        self.built.lock().unwrap().len()
    }
    fn sup(&self) -> Arc<FakeSup> {
        self.built.lock().unwrap().last().expect("built").sup.clone()
    }
    fn with_last<R>(&self, f: impl FnOnce(&Built) -> R) -> R {
        f(self.built.lock().unwrap().last().expect("built"))
    }
    fn toast_titles(&self) -> Vec<String> {
        self.toasts.lock().unwrap().iter().map(|t| t.0.clone()).collect()
    }
    /// The last toast with this title: its message and buttons.
    fn toast(&self, title: &str) -> (String, Vec<(String, ToastAction)>) {
        let t = self.toasts.lock().unwrap();
        let t = t.iter().rev().find(|t| t.0 == title).unwrap_or_else(|| panic!("no toast {title:?}"));
        (t.1.clone(), t.2.clone())
    }
    /// Windows hands a click on that toast to its Activated handler (on one of its own threads).
    fn click(&self, title: &str, a: ToastAction) {
        let on = self.toasts.lock().unwrap().iter().rev().find(|t| t.0 == title).expect("toast").3.clone();
        std::thread::spawn(move || on(a)).join().unwrap();
    }
}

impl Pc for FakePc {
    fn find_hermes(&self) -> Option<String> {
        self.hermes.lock().unwrap().clone()
    }
    fn hermes_default(&self, _exe: &str, model: &str, url: &str) -> agent_start_core::hermes_alias::AliasResult {
        // a recorder: hermes.exe is never run, Hermes' config never written
        self.hermes_jobs.lock().unwrap().push((model.into(), url.into()));
        if let Some(note) = self.hermes_refuses.lock().unwrap().clone() {
            return agent_start_core::hermes_alias::AliasResult { ok: false, changed: false, note };
        }
        let changed = self.hermes_changes.load(Ordering::SeqCst);
        agent_start_core::hermes_alias::AliasResult { ok: true, changed, note: String::new() }
    }
    fn fit_precheck(&self, _cfg: &Value) -> Option<bool> {
        self.fit_asked.fetch_add(1, Ordering::SeqCst);
        *self.fit.lock().unwrap()
    }
    fn build(
        &self,
        _home: &std::path::Path,
        cfg: &Value,
        tx: Sender<WatchEv>,
        t0: Instant,
    ) -> (Arc<dyn Supervisor>, Watchers) {
        let sup = Arc::new(FakeSup::new(cfg));
        if let Some((running, own)) = *self.carry.lock().unwrap() {
            sup.running.store(running, Ordering::SeqCst);
            sup.own.store(own, Ordering::SeqCst);
        }
        let w = Watchers::inert(t0);
        self.built.lock().unwrap().push(Built { sup: sup.clone(), probe: w.probe(), tx });
        (sup, w)
    }
    fn host(&self) -> Arc<dyn Host> {
        self.host.clone()
    }
    fn scan(
        &self,
        _cfg: &Value,
        _engine: &dyn Engine,
        _protected: HashSet<u32>,
        _released: Vec<(u32, f64)>,
    ) -> Option<(Vec<App>, BTreeMap<u32, ProcInfo>)> {
        Some((self.apps.lock().unwrap().clone(), BTreeMap::new()))
    }
    fn avail_mb(&self) -> Option<f64> {
        *self.avail.lock().unwrap()
    }
    fn close(&self, targets: &[Target]) -> CloseResult {
        self.closed.lock().unwrap().push(targets.iter().map(|t| t.pid).collect());
        let records = std::mem::take(&mut *self.close_records.lock().unwrap());
        CloseResult { closed: records.iter().map(|r| r.name.clone()).collect(), records, ..Default::default() }
    }
    fn running_exes(&self) -> HashSet<String> {
        HashSet::new()
    }
    fn launch(&self, plan: &LaunchPlan) -> Result<ProcessIdentity, String> {
        self.launched.lock().unwrap().push(plan.program.clone());
        Ok(ProcessIdentity { pid: 1, create_time: 1.0 })
    }
    fn toast(&self, title: &str, msg: &str, buttons: &[(String, ToastAction)], on_action: OnAction) {
        self.toasts.lock().unwrap().push((title.into(), msg.into(), buttons.to_vec(), on_action));
    }
    fn workers(&self) -> bool {
        false
    }
}

// ---------------------------------------------------------------- set-up

/// A fresh data folder with a llama.cpp config.json serving MODEL_A, and state.json if given.
fn home(state: Option<Value>) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir()
        .join(format!("agent-start-engctl-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.json"), cfg_for(MODEL_A).to_string()).unwrap();
    if let Some(s) = state {
        std::fs::write(dir.join("state.json"), s.to_string()).unwrap();
    }
    dir
}

fn cfg_for(model: &str) -> Value {
    let port = PORT.to_string();
    json!({"backend": "llama_cpp", "port": PORT, "launch_cmd": [SRV, "-m", model, "--port", port]})
}

fn ctl(state: Option<Value>) -> (EngineCtl, Arc<FakePc>, PathBuf) {
    let pc = FakePc::new();
    let h = home(state);
    let c = EngineCtl::with(h.clone(), pc.clone());
    assert!(c.setup_error.is_none(), "set-up: {:?}", c.setup_error);
    (c, pc, h)
}

/// The model picker's choice: llama.cpp with this model.
fn model_write(model: &'static str) -> ConfigWrite {
    Arc::new(move |c: &mut PyValue| c.set("launch_cmd", from_serde(&cfg_for(model)["launch_cmd"])))
}

fn saved_model(h: &std::path::Path) -> String {
    let v: Value = serde_json::from_slice(&std::fs::read(h.join("config.json")).unwrap()).unwrap();
    v["launch_cmd"][2].as_str().unwrap_or_default().to_string()
}

/// Drain until `f` holds (the scan / close / reopen workers are threads), at most 5 s.
fn pump(c: &mut EngineCtl, what: &str, f: impl Fn(&EngineCtl) -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        c.drain();
        if f(c) {
            return;
        }
        assert!(Instant::now() < until, "timed out waiting for: {what} (ui {:?}, note {:?})", c.ui, c.note);
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn released(freed_mb: f64) -> StopResult {
    StopResult {
        ok: true,
        released: true,
        port_released: true,
        killed_pids: Vec::new(),
        ram_freed_mb: freed_mb,
        unload: "skipped".into(),
        error: None,
        cancelled_start: false,
    }
}

fn busy() -> StopResult {
    StopResult { ok: false, released: false, error: Some("busy".into()), ..released(0.0) }
}

/// The status poll of a loaded, serving model (memory is watched only then).
fn loaded(c: &EngineCtl) {
    let status = Status {
        state: Phase::Active,
        pid: Some(4242),
        model_id: Some("a.gguf".into()),
        adopted: false,
        log_path: None,
        loaded: Some(true),
    };
    c.tx.send(Ev::Status { status, engine_mb: Some(1024.0) }).unwrap();
}

fn app(pid: u32, name: &str, exe: &str) -> App {
    App {
        pid,
        name: name.into(),
        exe: exe.into(),
        create_time: f64::from(pid),
        ram_mb: 900.0,
        vram_mb: None,
        reason: String::new(),
        category: "app",
        preselect: true,
        member_count: 1,
        member_pids: vec![pid],
        hwnds: Vec::new(),
    }
}

fn record(name: &str, exe: &str, aumid: Option<&str>) -> LaunchRecord {
    LaunchRecord {
        name: name.into(),
        exe: exe.into(),
        cmdline: if exe.is_empty() { Vec::new() } else { vec![exe.into()] },
        cwd: String::new(),
        category: "app".into(),
        create_time: 1.0,
        elevated: false,
        aumid: aumid.map(String::from),
        sealed: false,
    }
}

/// Turn on with nothing to close, until serving (model loaded).
fn serve(c: &mut EngineCtl, pc: &FakePc) {
    let starts = pc.sup().starts.load(Ordering::SeqCst);
    c.toggle();
    pump(c, "the start", |_| pc.sup().starts.load(Ordering::SeqCst) > starts);
    pc.sup().fire_ready();
    pump(c, "serving", |c| c.ui == Ui::Serving);
    loaded(c);
    pump(c, "loaded", |c| c.loaded == Some(true));
}

/// Turn on with `apps` shown and ticked, the close reporting `closed`: until serving.
fn serve_after_sweep(c: &mut EngineCtl, pc: &FakePc, apps: Vec<App>, closed: Vec<LaunchRecord>) {
    *pc.apps.lock().unwrap() = apps;
    *pc.close_records.lock().unwrap() = closed;
    c.toggle();
    pump(c, "the list", |c| c.sweep.is_some());
    let starts = pc.sup().starts.load(Ordering::SeqCst);
    c.sweep_go();
    pump(c, "the start", |_| pc.sup().starts.load(Ordering::SeqCst) > starts);
    pc.sup().fire_ready();
    pump(c, "serving", |c| c.ui == Ui::Serving);
}

fn game(title: &str) -> GameStart {
    GameStart {
        name: "game.exe".into(),
        title: title.into(),
        pid: 777,
        create_time: 777.0,
        exe: r"D:\Games\Game\game.exe".into(),
        ram_mb: 8000.0,
        small: false,
    }
}

// ---------------------------------------------------------------- the review's five problems

/// Review problem 1: A switch rebuilds the watchers disarmed: the controller must arm the new ones (it thought they
/// still were).
#[test]
fn game_and_memory_watch_armed_again_after_a_switch() {
    let (mut c, pc, h) = ctl(None);
    serve(&mut c, &pc);
    let first = pc.with_last(|b| (b.probe.games_armed(), b.probe.memory_armed()));
    assert_eq!(first, (true, true), "serving: games and memory watched");

    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    assert_eq!(c.ui, Ui::Stopping);
    pc.sup().fire_stopped(released(5000.0));
    pump(&mut c, "the new supervisor", |_| pc.builds() == 2);
    assert_eq!(saved_model(&h), MODEL_B);
    assert!(pc.built.lock().unwrap()[0].probe.stopped(), "the old watchers end");
    pump(&mut c, "the new start", |_| pc.sup().starts.load(Ordering::SeqCst) == 1);
    pc.sup().fire_ready();
    pump(&mut c, "serving the new model", |c| c.ui == Ui::Serving);
    loaded(&c);
    pump(&mut c, "loaded", |c| c.loaded == Some(true));
    let second = pc.with_last(|b| (b.probe.games_armed(), b.probe.memory_armed()));
    assert_eq!(second, (true, true), "the new watchers are armed too");
}

/// Review problem 2: The supervisor is never rebuilt while the old one still has its own process or something on its
/// port: the new one would not know that process and could never stop it.
#[test]
fn no_rebuild_while_the_old_supervisor_holds_its_process_or_port() {
    for holds in ["own spawn", "port"] {
        let (mut c, pc, h) = ctl(None);
        let sup = pc.sup();
        match holds {
            "own spawn" => sup.own.store(true, Ordering::SeqCst),
            _ => sup.running.store(true, Ordering::SeqCst),
        }
        *pc.carry.lock().unwrap() = Some((false, false));
        assert_eq!(c.ui, Ui::Idle);

        let err = c.apply_config(model_write(MODEL_B), "b".into()).unwrap_err();
        assert!(err.contains("still holds port"), "{holds}: {err}");
        assert_eq!(saved_model(&h), MODEL_A, "{holds}: nothing written");
        assert_eq!(pc.builds(), 1, "{holds}: not rebuilt");

        c.config_changed(); // Settings saved something: waits
        assert_eq!(pc.builds(), 1, "{holds}: Settings' change waits");
        assert!(c.reload_when_idle);
        c.reload_retry_at = None;
        c.drain();
        assert_eq!(pc.builds(), 1, "{holds}: still held: still waits");

        sup.own.store(false, Ordering::SeqCst);
        sup.running.store(false, Ordering::SeqCst);
        c.reload_retry_at = None; // ten seconds later
        c.drain();
        assert_eq!(pc.builds(), 2, "{holds}: rebuilt once the old engine let go");
        assert!(!c.reload_when_idle);
    }
}

/// Review problem 3: A switch keeps the apps closed for the old model (they come back at the next Turn off, with the
/// new model's), and brings them back when the switch does not go ahead.
#[test]
fn apps_closed_for_the_old_model_are_kept_across_a_switch() {
    let (mut c, pc, _h) = ctl(None);
    let editor = record("Editor", r"C:\Apps\editor.exe", None);
    serve_after_sweep(&mut c, &pc, vec![app(100, "Editor", r"C:\Apps\editor.exe")], vec![editor]);
    assert_eq!(pc.closed.lock().unwrap().clone(), vec![vec![100]]);

    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    *pc.apps.lock().unwrap() = vec![app(200, "Chat", r"C:\Apps\chat.exe")];
    *pc.close_records.lock().unwrap() = vec![record("Chat", r"C:\Apps\chat.exe", None)];
    pc.sup().fire_stopped(released(5000.0));
    pump(&mut c, "the list for the new model", |c| c.sweep.is_some());
    assert!(pc.launched.lock().unwrap().is_empty(), "nothing reopened by the switch");
    c.sweep_go();
    pump(&mut c, "the new start", |_| pc.sup().starts.load(Ordering::SeqCst) == 1);
    pc.sup().fire_ready();
    pump(&mut c, "serving the new model", |c| c.ui == Ui::Serving);

    c.toggle(); // Turn off
    pc.sup().fire_stopped(released(5000.0));
    pump(&mut c, "both reopened", |_| pc.launched.lock().unwrap().len() == 2);
    let mut got = pc.launched.lock().unwrap().clone();
    got.sort();
    assert_eq!(got, vec![r"C:\Apps\chat.exe".to_string(), r"C:\Apps\editor.exe".to_string()]);
}

#[test]
fn apps_closed_for_the_old_model_come_back_when_the_switch_is_cancelled() {
    let (mut c, pc, _h) = ctl(None);
    let editor = record("Editor", r"C:\Apps\editor.exe", None);
    serve_after_sweep(&mut c, &pc, vec![app(100, "Editor", r"C:\Apps\editor.exe")], vec![editor]);
    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    *pc.apps.lock().unwrap() = vec![app(200, "Chat", r"C:\Apps\chat.exe")];
    pc.sup().fire_stopped(released(5000.0));
    pump(&mut c, "the list for the new model", |c| c.sweep.is_some());
    c.sweep_cancel();
    pump(&mut c, "the old model's apps reopened", |_| !pc.launched.lock().unwrap().is_empty());
    assert_eq!(pc.launched.lock().unwrap().clone(), vec![r"C:\Apps\editor.exe".to_string()]);
    assert_eq!(c.ui, Ui::Idle);
}

#[test]
fn apps_closed_for_the_old_model_come_back_when_the_new_settings_cannot_be_written() {
    let (mut c, pc, _h) = ctl(None);
    let editor = record("Editor", r"C:\Apps\editor.exe", None);
    serve_after_sweep(&mut c, &pc, vec![app(100, "Editor", r"C:\Apps\editor.exe")], vec![editor]);
    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    pc.sup().running.store(true, Ordering::SeqCst); // the old engine still answers after its stop
    pc.sup().fire_stopped(released(5000.0));
    c.drain();
    assert!(c.note.as_deref().unwrap_or_default().contains("Not changed"), "{:?}", c.note);
    pump(&mut c, "the old model's apps reopened", |_| !pc.launched.lock().unwrap().is_empty());
    assert_eq!(pc.builds(), 1, "not rebuilt over a running engine");
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 1, "no new start");
}

/// Review problem 4: The watch for a closing game moves to the new watchers as it is: the same target and start time
/// (no fresh expiry, no automatic turn-on for a watch that was already cancelled).
#[test]
fn the_watch_for_a_closing_game_moves_to_the_new_watchers_as_it_is() {
    let (mut c, pc, _h) = ctl(None);
    let target = target_for_game(&game("Big Game"), &[], 1000.0, r"C:\cwd");
    c.watch.watchers.as_ref().unwrap().resume_watch(target);
    let before = pc.with_last(|b| b.probe.resume()).expect("watching");
    assert_eq!(before.0, "Big Game");

    c.config_changed();
    assert_eq!(pc.builds(), 2);
    assert_eq!(pc.with_last(|b| b.probe.resume()), Some(before), "same target, same watch (not a new one)");
    assert!(pc.built.lock().unwrap()[0].probe.resume().is_none(), "taken from the old watchers");

    // cancelled (a new start voids it): a rebuild must not bring it back
    c.watch.watchers.as_ref().unwrap().resume_cancel();
    c.config_changed();
    assert_eq!(pc.builds(), 3);
    assert_eq!(pc.with_last(|b| b.probe.resume()), None);
}

/// Review problem 5a: A "that app closed" report the old watcher threads already queued is handled before they are
/// replaced.
#[test]
fn a_queued_closed_report_is_handled_before_the_rebuild() {
    let (mut c, pc, _h) = ctl(None); // resume_action "ask": a toast offers the turn-on
    let target = target_for_game(&game("Big Game"), &[], 1000.0, r"C:\cwd");
    assert!(pc.with_last(|b| b.tx.send(WatchEv::Closed(target, 30.0)).is_ok()));
    c.config_changed();
    assert_eq!(pc.builds(), 2);
    assert_eq!(pc.toast_titles(), vec!["Big Game closed".to_string()]);
}

/// Review problem 5b: ...and when that report turned the engine back on, the rebuild waits until it is off again.
#[test]
fn a_queued_closed_report_that_turns_the_engine_on_defers_the_rebuild() {
    let (mut c, pc, _h) = ctl(Some(json!({"resume_action": "on"})));
    let target = target_for_game(&game("Big Game"), &[], 1000.0, r"C:\cwd");
    assert!(pc.with_last(|b| b.tx.send(WatchEv::Closed(target, 30.0)).is_ok()));
    c.config_changed();
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 1, "turned back on");
    assert_eq!(pc.builds(), 1, "not rebuilt under the start");
    assert!(c.reload_when_idle, "rebuilt later");
}

/// Review problem 5c: A config write whose rebuild lost a race for the port (taken between the check and the rebuild)
/// is rebuilt later, not forgotten.
#[test]
fn a_write_whose_rebuild_lost_the_race_for_the_port_is_rebuilt_later() {
    let (mut c, pc, h) = ctl(None);
    let sup = pc.sup();
    sup.busy_from_call.store(1, Ordering::SeqCst); // the write's own check passes, the rebuild's does not
    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    assert_eq!(saved_model(&h), MODEL_B, "written");
    assert_eq!(pc.builds(), 1, "the port was taken: not rebuilt now");
    assert!(c.reload_when_idle);

    sup.busy_from_call.store(usize::MAX, Ordering::SeqCst);
    c.reload_retry_at = None;
    c.drain();
    assert_eq!(pc.builds(), 2, "rebuilt once the port is free");
    assert!(c.cfg()["launch_cmd"][2] == MODEL_B, "the new supervisor has the new model");
}

/// Review problem 5d: The apps kept across a switch are one each by exe, else app id, else name (two packaged apps with
/// no exe are not the same app).
#[test]
fn kept_apps_are_matched_by_exe_else_app_id_else_name() {
    let (mut c, pc, _h) = ctl(None);
    let mail = record("Mail", "", Some("Microsoft.Mail_8wekyb3d8bbwe!App"));
    let photos = record("Photos", "", Some("Microsoft.Photos_8wekyb3d8bbwe!App"));
    let editor = record("Editor", r"C:\Apps\editor.exe", None);
    serve_after_sweep(&mut c, &pc, vec![app(100, "Mail", "")], vec![mail.clone(), editor.clone()]);

    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    *pc.apps.lock().unwrap() = vec![app(200, "Photos", "")];
    let editor_again = LaunchRecord { name: "Editor 2".into(), exe: r"c:\apps\EDITOR.exe".into(), ..editor.clone() };
    *pc.close_records.lock().unwrap() = vec![photos.clone(), editor_again, mail.clone()];
    pc.sup().fire_stopped(released(5000.0));
    pump(&mut c, "the list for the new model", |c| c.sweep.is_some());
    c.sweep_go();
    pump(&mut c, "the new start", |_| pc.sup().starts.load(Ordering::SeqCst) == 1);
    let names: Vec<String> = c.records.iter().map(|r| r.name.clone()).collect();
    assert_eq!(names, vec!["Mail", "Editor", "Photos"]);
}

// ---------------------------------------------------------------- the normal paths

#[test]
fn turn_on_and_off_closes_the_ticked_apps_and_opens_them_again() {
    let (mut c, pc, _h) = ctl(None);
    let editor = record("Editor", r"C:\Apps\editor.exe", None);
    serve_after_sweep(&mut c, &pc, vec![app(100, "Editor", r"C:\Apps\editor.exe")], vec![editor]);
    assert_eq!(pc.closed.lock().unwrap().clone(), vec![vec![100]], "only the ticked app, from the shown list");
    assert!(c.note.as_deref().unwrap_or_default().starts_with("Closed Editor"), "{:?}", c.note);

    c.toggle();
    assert_eq!(c.ui, Ui::Stopping);
    assert_eq!(pc.sup().stops.lock().unwrap().clone(), vec![false], "the normal stop, not forced");
    pc.sup().fire_stopped(released(6144.0));
    pump(&mut c, "reopened", |_| !pc.launched.lock().unwrap().is_empty());
    assert_eq!(c.ui, Ui::Idle);
    assert_eq!(pc.launched.lock().unwrap().clone(), vec![r"C:\Apps\editor.exe".to_string()]);
    pump(&mut c, "the reopen note", |c| c.note.as_deref() == Some("Reopened Editor"));
}

#[test]
fn unticked_apps_are_not_closed_and_skip_starts_without_closing() {
    let (mut c, pc, _h) = ctl(None);
    let mut a = app(100, "Editor", r"C:\Apps\editor.exe");
    a.preselect = false;
    *pc.apps.lock().unwrap() = vec![a];
    c.toggle();
    pump(&mut c, "the list", |c| c.sweep.is_some());
    assert!(!c.sweep.as_ref().unwrap().rows[0].4, "not ticked");
    c.sweep_go();
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 1);
    assert!(pc.closed.lock().unwrap().is_empty(), "nothing ticked: nothing closed");

    let (mut c, pc, _h) = ctl(None);
    *pc.apps.lock().unwrap() = vec![app(100, "Editor", r"C:\Apps\editor.exe")];
    c.toggle();
    pump(&mut c, "the list", |c| c.sweep.is_some());
    c.sweep_skip();
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 1);
    assert!(pc.closed.lock().unwrap().is_empty(), "skipped: nothing closed");
}

/// The list goes from the window a moment after it is answered: a second answer in between does nothing.
#[test]
fn a_second_answer_to_the_close_list_does_nothing() {
    for late in [EngineCtl::sweep_cancel, EngineCtl::sweep_skip] {
        let (mut c, pc, _h) = ctl(None);
        *pc.apps.lock().unwrap() = vec![app(100, "Editor", r"C:\Apps\editor.exe")];
        *pc.close_records.lock().unwrap() = vec![record("Editor", r"C:\Apps\editor.exe", None)];
        c.toggle();
        pump(&mut c, "the list", |c| c.sweep.is_some());
        c.sweep_go(); // the close's answer is not drained yet
        late(&mut c);
        assert_eq!(c.ui, Ui::Preparing, "the apps are still being closed");
        assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 0, "not started before they are");
        pump(&mut c, "the start", |c| matches!(c.ui, Ui::Starting(_)));
        late(&mut c);
        assert!(matches!(c.ui, Ui::Starting(_)), "{:?}", c.ui);
        assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 1, "one start");
        assert_eq!(c.records.len(), 1, "the closed app is kept for the reopen");
    }
    // while a model switch is queued or closed apps from the previous model are kept for reopening
    for late in [EngineCtl::sweep_cancel, EngineCtl::sweep_skip] {
        let (mut c, pc, _h) = ctl(None);
        let editor = record("Editor", r"C:\Apps\editor.exe", None);
        let chat = record("Chat", r"C:\Apps\chat.exe", None);
        serve_after_sweep(&mut c, &pc, vec![app(100, "Editor", r"C:\Apps\editor.exe")], vec![editor]);
        *pc.apps.lock().unwrap() = vec![app(101, "Chat", r"C:\Apps\chat.exe")];
        *pc.close_records.lock().unwrap() = vec![chat];
        c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
        pc.sup().fire_stopped(released(0.0));
        pump(&mut c, "the switch's list", |c| c.sweep.is_some());
        c.sweep_go(); // close worker running; keep_records is true
        c.apply_config(model_write(MODEL_A), "a".into()).unwrap(); // queued while closing
        late(&mut c);
        assert!(c.queued_switch.is_some(), "late answer does not drop a queued switch");
        assert!(pc.launched.lock().unwrap().is_empty(), "kept apps were not reopened early");
        assert_eq!(c.records.len(), 1, "the previous model's closed app is still kept");
    }
}

#[test]
fn a_failed_start_goes_back_to_off_with_its_reason_and_its_log() {
    let (mut c, pc, h) = ctl(None);
    c.toggle();
    pump(&mut c, "the start", |_| pc.sup().starts.load(Ordering::SeqCst) == 1);
    // the supervisor names the run's own log while it starts
    std::fs::create_dir_all(h.join("logs")).unwrap();
    let log = h.join("logs").join("llama-1.log");
    std::fs::write(&log, "x").unwrap(); // made by this start's launch (a file older than the launch is ignored)
    let log = log.to_string_lossy().into_owned();
    let status = Status { state: Phase::Starting, pid: None, model_id: None, adopted: false,
                          log_path: Some(log.clone()), loaded: None };
    c.tx.send(Ev::Status { status, engine_mb: None }).unwrap();
    pc.sup().fire_failed("llama-server.exe ended (exit code 1)");
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    let (why, log_shown) = c.failed.clone().expect("the failure is shown");
    assert_eq!(why, "llama-server.exe ended (exit code 1)");
    assert_eq!(log_shown.as_deref(), Some(log.as_str()), "its log can be opened");
    c.toggle();
    assert!(c.failed.is_none(), "a new start clears it");
}

#[test]
fn nothing_turns_the_engine_on_or_off_once_the_update_installer_has_started() {
    // off: the button does not start it, and a "game closed" turn-on does not either
    let (mut c, pc, _h) = ctl(Some(json!({"resume_action": "on"})));
    c.update_installing.set(true);
    c.toggle();
    std::thread::sleep(Duration::from_millis(50));
    c.drain();
    assert_eq!(c.ui, Ui::Idle);
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 0, "not started");
    assert_eq!(c.note.as_deref(), Some(INSTALLING_NOTE));
    let target = target_for_game(&game("Big Game"), &[], 1000.0, r"C:\cwd");
    assert!(pc.with_last(|b| b.tx.send(WatchEv::Closed(target, 30.0)).is_ok()));
    std::thread::sleep(Duration::from_millis(50));
    c.drain();
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 0, "a closing game does not start it either");
    assert!(c.apply_config(model_write(MODEL_B), "b".into()).is_err(), "no model switch");

    // serving: neither the button nor the game toast's "Turn off" button stops it
    let (mut c, pc, _h) = ctl(Some(json!({"game_action": "ask"})));
    serve(&mut c, &pc);
    assert!(pc.with_last(|b| b.tx.send(WatchEv::Game(game("Big Game"))).is_ok()));
    c.drain();
    c.update_installing.set(true);
    c.toggle();
    pc.click("Game started", ToastAction::GameOff);
    c.drain();
    assert_eq!(c.ui, Ui::Serving);
    assert_eq!(pc.sup().stop_count(), 0, "not stopped");

    // ... nor a game that starts (game_action "off")
    let (mut c, pc, _h) = ctl(None);
    serve(&mut c, &pc);
    c.update_installing.set(true);
    assert!(pc.with_last(|b| b.tx.send(WatchEv::Game(game("Big Game"))).is_ok()));
    std::thread::sleep(Duration::from_millis(50));
    c.drain();
    assert_eq!(c.ui, Ui::Serving);
    assert_eq!(pc.sup().stop_count(), 0, "not stopped for the game");

    // ... nor a game stop that was already waiting for the reply, nor the idle time running out
    c.game_stop = Some(("Big Game".into(), "game".into()));
    c.check_game_stop(); // what the status ticks do while a game stop waits
    c.idle_off();
    assert_eq!(c.ui, Ui::Serving);
    assert_eq!(pc.sup().stop_count(), 0, "not stopped by a waiting game stop or the idle watch");
}

#[test]
fn a_stop_refused_as_busy_asks_and_only_now_forces() {
    // changed on purpose (busy_dialog.py parity): a refused stop asks "when it's done / now / keep running"
    // instead of "click Turn off again"
    let (mut c, pc, _h) = ctl(None);
    serve(&mut c, &pc);
    c.toggle();
    pc.sup().fire_stopped(busy());
    pump(&mut c, "serving again", |c| c.ui == Ui::Serving);
    assert!(c.busy_ask.as_ref().is_some_and(StopAct::is_off), "the question is open");
    assert!(c.show_window_req, "the question needs the window");
    c.busy_decide(Busy::Keep);
    assert!(c.busy_ask.is_none());
    assert_eq!(pc.sup().stops.lock().unwrap().clone(), vec![false], "keep running stops nothing");
    c.toggle();
    pc.sup().fire_stopped(busy());
    pump(&mut c, "asked again", |c| c.busy_ask.is_some());
    c.busy_decide(Busy::Now);
    assert_eq!(pc.sup().stops.lock().unwrap().clone(), vec![false, false, true], "only Now forces");
    assert_eq!(c.ui, Ui::Stopping);
}

/// One metrics poll of this run: the model generating (with a tool call when `tool`), or idle; `end` is how the last
/// request ended.
fn poll(c: &mut EngineCtl, state: &str, tool: Option<&str>, end: Option<RequestEnd>) {
    use agent_start_core::metrics_store::{LiveSample, MetricsSample};
    let live = LiveSample {
        state: Some(state.into()),
        generated: (state == "generating").then_some(312.0),
        in_tool_call: tool.is_some(),
        tool: tool.map(String::from),
        phase: tool.map(|_| "writing a tool call".into()),
        ..Default::default()
    };
    let sample = MetricsSample { live: Some(live), last_end: end, ..Default::default() };
    let epoch = c.epoch.load(Ordering::SeqCst);
    c.tx.send(Ev::Metrics { epoch, sample: Some(sample) }).unwrap();
    c.drain();
}

#[test]
fn turn_off_while_a_reply_runs_asks_and_when_done_waits_for_the_model_to_be_idle() {
    let (mut c, pc, _h) = ctl(None);
    serve(&mut c, &pc);
    c.polled = true; // the metrics worker runs (the tests drive its polls)
    poll(&mut c, "generating", None, None);
    c.toggle();
    assert_eq!(pc.sup().stop_count(), 0, "a running reply is not cut off by Turn off");
    assert!(c.busy_ask.is_some());
    assert!(c.busy_line().starts_with("Writing a reply · 312 tokens"), "{}", c.busy_line());
    c.busy_decide(Busy::WhenDone);
    assert_eq!(c.pending_texts().map(|p| p.1), Some("Stop now"));
    poll(&mut c, "generating", None, None);
    poll(&mut c, "idle", None, None);
    assert_eq!(pc.sup().stop_count(), 0, "idle, but not for the grace time yet");
    c.pending_idle_since = Some(Instant::now() - Duration::from_secs(60));
    poll(&mut c, "generating", None, None);
    assert_eq!(pc.sup().stop_count(), 0, "a new reply keeps it waiting");
    poll(&mut c, "idle", None, None);
    c.pending_idle_since = Some(Instant::now() - Duration::from_secs(60));
    poll(&mut c, "idle", None, None);
    assert_eq!(pc.sup().stops.lock().unwrap().clone(), vec![false], "the normal, unforced stop");
    let toast = pc.sup().next_toast.lock().unwrap().clone().unwrap_or_default();
    assert!(toast.1.contains("after the reply finished"), "{toast:?}");
    // a reply slipped in just then: it waits again, without asking
    pc.sup().fire_stopped(busy());
    pump(&mut c, "serving again", |c| c.ui == Ui::Serving);
    assert!(c.busy_ask.is_none() && c.stop_pending.is_some(), "waits again");
    // Stop now: that stop, forced
    c.toggle();
    assert_eq!(pc.sup().stops.lock().unwrap().clone(), vec![false, true]);
}

#[test]
fn an_agent_between_tool_calls_counts_as_busy_and_cancel_keeps_the_engine() {
    let (mut c, pc, _h) = ctl(None);
    serve(&mut c, &pc);
    c.polled = true;
    poll(&mut c, "generating", Some("web_search"), None);
    poll(&mut c, "idle", None, Some(RequestEnd { tool_call: true, tool: None }));
    assert_eq!(c.tool_running(), Some("web_search"), "the sampled tool name");
    c.toggle();
    assert!(c.busy_ask.is_some(), "the agent comes back with the tool's result");
    assert_eq!(c.busy_line(), "Agent is running web_search");
    c.busy_decide(Busy::WhenDone);
    assert!(c.pending_texts().is_some_and(|p| p.0.contains("the agent's reply")));
    c.pending_idle_since = Some(Instant::now() - Duration::from_secs(60));
    poll(&mut c, "idle", None, None);
    assert_eq!(pc.sup().stop_count(), 0, "not while the agent runs its tool");
    c.cancel_pending_stop();
    assert!(c.stop_pending.is_none() && c.pending_texts().is_none());
    // the answer came back, and ended the turn: idle now
    poll(&mut c, "generating", None, None);
    poll(&mut c, "idle", None, Some(RequestEnd::default()));
    assert!(c.tool_running().is_none());
    c.toggle();
    assert_eq!(pc.sup().stop_count(), 1, "idle: Turn off stops at once");
}

#[test]
fn a_switch_while_off_is_saved_and_rebuilds_without_starting() {
    let (mut c, pc, h) = ctl(None);
    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    assert_eq!(saved_model(&h), MODEL_B);
    assert_eq!(pc.builds(), 2);
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 0, "not started");
    assert!(c.note.as_deref().unwrap_or_default().contains("Turn on to start it"), "{:?}", c.note);
    assert!(pc.built.lock().unwrap()[0].probe.stopped(), "the old watchers end");
}

#[test]
fn a_switch_to_a_model_that_cannot_start_stops_nothing() {
    let (mut c, pc, h) = ctl(None);
    serve(&mut c, &pc);
    let err = c.apply_config(model_write(r"C:\models\missing.gguf"), "missing".into()).unwrap_err();
    assert!(err.contains("Model file not found"), "{err}");
    assert_eq!(pc.sup().stop_count(), 0, "the serving model is not stopped");
    assert_eq!(c.ui, Ui::Serving);
    assert_eq!(saved_model(&h), MODEL_A);
}

#[test]
fn a_switch_refused_by_a_running_reply_keeps_the_old_model() {
    let (mut c, pc, h) = ctl(None);
    serve(&mut c, &pc);
    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    pc.sup().fire_stopped(busy());
    pump(&mut c, "serving again", |c| c.ui == Ui::Serving);
    // changed on purpose: the refused switch asks (when it's done / now / keep running) instead of a note
    assert!(matches!(c.busy_ask, Some(StopAct::Switch(..))), "the switch is asked about");
    assert_eq!(saved_model(&h), MODEL_A, "nothing written");
    assert_eq!(pc.builds(), 1);
    assert!(c.pending_switch.is_none(), "the switch is not carried into a later stop");
    c.busy_decide(Busy::Keep);
    c.toggle();
    pc.sup().fire_stopped(released(0.0));
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    assert_eq!(saved_model(&h), MODEL_A, "a later Turn off switches nothing");
}

/// Restart on the Models page (restart.rs), followed over the engine's own steps.
#[test]
fn a_restart_is_followed_until_it_serves_again() {
    let (mut c, pc, h) = ctl(None);
    serve(&mut c, &pc);
    let mut r = crate::restart::Restart::new(h.join("state.json"));
    let said = |r: &crate::restart::Restart| r.line().map_or(String::new(), |l| l.text.clone());
    // a reply runs: asked, kept running; nothing is left to read
    let old = c.ready_at;
    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    r.begin("b", old);
    r.follow(&mut c);
    assert!(said(&r).contains("Turning llama.cpp off"), "{}", said(&r));
    pc.sup().fire_stopped(busy());
    pump(&mut c, "serving again", |c| c.ui == Ui::Serving);
    r.follow(&mut c);
    assert!(r.asked(&c) && said(&r).contains("working on a reply"), "{}", said(&r));
    c.busy_decide(Busy::WhenDone);
    r.follow(&mut c);
    assert!(r.waits(&c) && r.active());
    let said_there = crate::restart::pending(&c, Some("b · 256K")).unwrap();
    assert_eq!(said_there, ("Restarts after this reply".into(), "Restart now"));
    assert_eq!(crate::restart::pending(&c, Some("a")).unwrap().1, "Switch now", "another model: a switch");
    c.cancel_pending_stop();
    r.follow(&mut c);
    assert_eq!(said(&r), "", "kept running");
    // now: off, loading, serving
    let old = c.ready_at;
    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    r.begin("b", old);
    pc.sup().fire_stopped(released(0.0));
    pump(&mut c, "starting", |c| matches!(c.ui, Ui::Starting(_)));
    r.follow(&mut c);
    assert!(said(&r) == "Starting llama-server" && r.under_way(), "{}", said(&r));
    assert_eq!(saved_model(&h), MODEL_B);
    pc.sup().fire_ready();
    pump(&mut c, "serving", |c| c.ui == Ui::Serving);
    r.follow(&mut c);
    assert!(r.done(), "{}", said(&r));
}

#[test]
fn engine_switches_wait_while_starting_and_model_switches_wait_for_a_game_stop() {
    let (mut c, pc, _h) = ctl(None);
    c.toggle();
    pump(&mut c, "starting", |c| matches!(c.ui, Ui::Starting(_)));
    // a model pick while it starts is kept for when it serves (Switch when ready; its own tests below); dropped
    // here so this test's start just serves
    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    assert!(c.queued_line().is_some() && c.switch_waiting());
    c.cancel_queued_switch();
    let err = c.switch_engine(model_write(MODEL_B), "llama.cpp").unwrap_err();
    assert!(err.contains("Wait until"), "not while it starts: {err}");
    pc.sup().fire_ready();
    pump(&mut c, "serving", |c| c.ui == Ui::Serving);

    c.game_stop = Some(("Big Game".into(), "game".into()));
    let err = c.apply_config(model_write(MODEL_B), "b".into()).unwrap_err();
    assert!(err.contains("waiting to turn off for Big Game"), "{err}");
    assert_eq!(pc.sup().stop_count(), 0);
}

#[test]
fn an_engine_switch_rebuilds_with_the_new_engines_settings() {
    let (mut c, pc, h) = ctl(None);
    assert_eq!(c.name, "llama.cpp");
    assert!(c.behaviour().alias_supported, "Hermes' alias: llama.cpp only");
    let to_strata: ConfigWrite = Arc::new(|c: &mut PyValue| c.set("backend", from_serde(&json!("strata"))));
    c.switch_engine(to_strata, "Strata").unwrap();
    assert_eq!(pc.builds(), 2);
    assert_eq!(c.name, "Strata");
    assert_eq!(pc.sup().engine().id(), "strata");
    assert!(!c.behaviour().alias_supported, "nothing of llama.cpp's carries over");
    let v: Value = serde_json::from_slice(&std::fs::read(h.join("config.json")).unwrap()).unwrap();
    assert_eq!(v["backend"], "strata");
}

/// Use on another engine's model: checked before anything is turned off.
#[test]
fn a_model_of_another_engine_that_cannot_start_leaves_the_running_one_on() {
    let (mut c, pc, h) = ctl(None);
    c.toggle();
    pump(&mut c, "starting", |c| matches!(c.ui, Ui::Starting(_)));
    pc.sup().fire_ready();
    pump(&mut c, "serving", |c| c.ui == Ui::Serving);
    let before = std::fs::read(h.join("config.json")).unwrap();
    let broken: ConfigWrite = Arc::new(|c: &mut PyValue| {
        c.set("backend", from_serde(&json!("basalt")));
        c.set("launch_cmd", from_serde(&json!([])));
    });
    let err = c.switch_engine_model(broken, "Basalt", "Nano").unwrap_err();
    assert!(err.starts_with("Can't switch to Nano: "), "{err}");
    assert_eq!((pc.sup().stop_count(), c.ui == Ui::Serving), (0, true), "nothing was turned off");
    assert_eq!(std::fs::read(h.join("config.json")).unwrap(), before);
    // one that can start: the safe stop first, the change only after it
    assert!(!c.switch_waiting());
    c.switch_engine_model(model_write(MODEL_B), "llama.cpp", "b").unwrap();
    assert!(c.switch_waiting(), "b is not in config.json yet: its file must stay");
    assert_eq!((pc.sup().stop_count(), c.ui == Ui::Stopping), (1, true));
    assert_eq!(std::fs::read(h.join("config.json")).unwrap(), before);
    pc.sup().fire_stopped(released(0.0));
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    assert_eq!(saved_model(&h), MODEL_B);
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 0, "the new one is not started");
    assert!(!c.switch_waiting());
}

#[test]
fn a_game_stops_the_engine_and_its_closing_offers_the_turn_on() {
    let (mut c, pc, _h) = ctl(None); // game_action "off", resume_action "ask"
    let editor = record("Editor", r"C:\Apps\editor.exe", None);
    serve_after_sweep(&mut c, &pc, vec![app(100, "Editor", r"C:\Apps\editor.exe")], vec![editor]);
    // no metrics worker: the stop runs at once
    assert!(pc.with_last(|b| b.tx.send(WatchEv::Game(game("Big Game"))).is_ok()));
    pump(&mut c, "the game stop", |c| c.ui == Ui::Stopping);
    let toast = pc.sup().next_toast.lock().unwrap().clone().expect("the stop's own toast wording");
    assert!(toast.1.contains("were not reopened"), "{toast:?}");
    pc.sup().fire_stopped(released(6000.0));
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    std::thread::sleep(Duration::from_millis(50));
    c.drain();
    assert!(pc.launched.lock().unwrap().is_empty(), "nothing reopened over the game");
    assert_eq!(pc.with_last(|b| b.probe.resume()).map(|r| r.0), Some("Big Game".into()), "its closing is watched");

    let target = target_for_game(&game("Big Game"), &[], 1000.0, r"C:\cwd");
    assert!(pc.with_last(|b| b.tx.send(WatchEv::Closed(target, 30.0)).is_ok()));
    c.drain();
    assert!(pc.toast_titles().contains(&"Big Game closed".to_string()), "{:?}", pc.toast_titles());
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 1, "asked, not started");
}

#[test]
fn a_new_start_voids_the_last_sessions_closing_watch() {
    let (mut c, pc, _h) = ctl(None);
    let target = target_for_game(&game("Big Game"), &[], 1000.0, r"C:\cwd");
    c.watch.watchers.as_ref().unwrap().resume_watch(target);
    c.toggle(); // the user's own Turn on
    pump(&mut c, "the start", |_| pc.sup().starts.load(Ordering::SeqCst) == 1);
    assert_eq!(pc.with_last(|b| b.probe.resume()), None, "no stale turn-on offer for an engine already on");
}

// ---------------------------------------------------------------- toast buttons

#[test]
fn the_game_toasts_turn_off_button_stops_the_engine() {
    let (mut c, pc, _h) = ctl(Some(json!({"game_action": "ask"})));
    serve(&mut c, &pc);
    assert!(pc.with_last(|b| b.tx.send(WatchEv::Game(game("Big Game"))).is_ok()));
    c.drain();
    let (msg, buttons) = pc.toast("Game started");
    assert_eq!(buttons, vec![("Turn off llama.cpp".to_string(), ToastAction::GameOff),
                             ("Not a game".to_string(), ToastAction::NotGame)]);
    assert!(!msg.contains("Open Agent Start"), "the buttons do it: {msg}");
    assert_eq!(c.ui, Ui::Serving, "asked, not stopped");

    pc.click("Game started", ToastAction::GameOff);
    c.drain();
    assert_eq!(c.ui, Ui::Stopping);
    assert_eq!(pc.sup().stops.lock().unwrap().clone(), vec![false], "the normal stop, not forced");
}

#[test]
fn an_old_game_toasts_button_only_opens_the_window() {
    let (mut c, pc, _h) = ctl(Some(json!({"game_action": "ask"})));
    serve(&mut c, &pc);
    assert!(pc.with_last(|b| b.tx.send(WatchEv::Game(game("Big Game"))).is_ok()));
    c.drain();
    c.toggle(); // the user turned it off and on again: that toast belongs to the last session
    pc.sup().fire_stopped(released(5000.0));
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    serve(&mut c, &pc);
    pc.click("Game started", ToastAction::GameOff);
    pc.click("Game started", ToastAction::NotGame);
    c.drain();
    assert_eq!(c.ui, Ui::Serving, "not stopped by an old toast");
    assert_eq!(pc.sup().stop_count(), 1, "only the user's own Turn off");
    assert!(c.show_window_req, "the window opens instead");
}

#[test]
fn not_a_game_goes_on_the_list_and_drops_the_alert() {
    let (mut c, pc, h) = ctl(Some(json!({"game_action": "ask"})));
    serve(&mut c, &pc);
    assert!(pc.with_last(|b| b.tx.send(WatchEv::Game(game("Big Game"))).is_ok()));
    c.drain();
    pc.click("Game started", ToastAction::NotGame);
    c.drain();
    let v: Value = serde_json::from_slice(&std::fs::read(h.join("config.json")).unwrap()).unwrap();
    let list = v["game_exclude"].as_array().unwrap();
    assert_eq!(list.last(), Some(&json!("game.exe")), "added to the list (after its defaults): {list:?}");
    assert_eq!(v["launch_cmd"][2], MODEL_A, "nothing else changed");
    assert_eq!(c.note.as_deref(), Some("game is not treated as a game any more"));
    assert_eq!(c.ui, Ui::Serving);
    assert!(c.reload_when_idle, "the watchers read it after Turn off");
    pc.click("Game started", ToastAction::GameOff); // the alert is gone
    c.drain();
    assert_eq!(pc.sup().stop_count(), 0);
}

#[test]
fn the_closed_toasts_turn_on_button_starts_the_normal_turn_on() {
    let (mut c, pc, _h) = ctl(None);
    serve(&mut c, &pc);
    assert!(pc.with_last(|b| b.tx.send(WatchEv::Game(game("Big Game"))).is_ok()));
    pump(&mut c, "the game stop", |c| c.ui == Ui::Stopping);
    pc.sup().fire_stopped(released(6000.0));
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    let target = target_for_game(&game("Big Game"), &[], 1000.0, r"C:\cwd");
    assert!(pc.with_last(|b| b.tx.send(WatchEv::Closed(target, 30.0)).is_ok()));
    c.drain();
    let (_, buttons) = pc.toast("Big Game closed");
    assert_eq!(buttons, vec![("Turn on llama.cpp".to_string(), ToastAction::ResumeOn)]);
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 1, "asked, not started");

    pc.click("Big Game closed", ToastAction::ResumeOn);
    pump(&mut c, "the turn-on", |_| pc.sup().starts.load(Ordering::SeqCst) == 2);
    assert!(c.show_window_req);
}

#[test]
fn a_click_on_the_toast_itself_opens_the_window_and_after_exit_reaches_nothing() {
    let (mut c, pc, _h) = ctl(Some(json!({"game_action": "ask"})));
    serve(&mut c, &pc);
    assert!(pc.with_last(|b| b.tx.send(WatchEv::Game(game("Big Game"))).is_ok()));
    c.drain();
    pc.click("Game started", ToastAction::Open);
    c.drain();
    assert!(c.show_window_req);
    assert_eq!(c.ui, Ui::Serving);
    drop(c); // the app exited: a click goes nowhere and nothing breaks
    pc.click("Game started", ToastAction::GameOff);
    assert_eq!(pc.sup().stop_count(), 0);
}

#[test]
fn an_engine_switch_while_serving_stops_safely_first() {
    let (mut c, pc, h) = ctl(None);
    serve(&mut c, &pc);
    let to_strata: ConfigWrite = Arc::new(|c: &mut PyValue| c.set("backend", from_serde(&json!("strata"))));
    c.switch_engine(to_strata.clone(), "Strata").unwrap();
    assert_eq!(c.ui, Ui::Stopping);
    assert_eq!(pc.sup().stop_count(), 1, "the normal stop, not forced");
    assert!(c.switch_engine(to_strata.clone(), "Strata").is_err(), "one switch at a time");
    let v: Value = serde_json::from_slice(&std::fs::read(h.join("config.json")).unwrap()).unwrap();
    assert_eq!(v["backend"], "llama_cpp", "nothing written before the engine is off");
    pc.sup().fire_stopped(released(0.0));
    pump(&mut c, "the switch", |c| c.ui == Ui::Idle && c.name == "Strata");
    assert_eq!(c.note.as_deref(), Some("Engine set to Strata"));
    assert_eq!(pc.builds(), 2, "the new engine's supervisor");
    let v: Value = serde_json::from_slice(&std::fs::read(h.join("config.json")).unwrap()).unwrap();
    assert_eq!(v["backend"], "strata");
    assert_eq!(c.ui, Ui::Idle, "the new engine is not started (as in Python)");
}

#[test]
fn an_engine_switch_refused_by_a_running_reply_keeps_the_engine() {
    let (mut c, pc, h) = ctl(None);
    serve(&mut c, &pc);
    let to_strata: ConfigWrite = Arc::new(|c: &mut PyValue| c.set("backend", from_serde(&json!("strata"))));
    c.switch_engine(to_strata, "Strata").unwrap();
    pc.sup().fire_stopped(busy());
    pump(&mut c, "serving again", |c| c.ui == Ui::Serving);
    assert!(matches!(c.busy_ask, Some(StopAct::Engine(..))), "asked about (changed on purpose: was a note)");
    let v: Value = serde_json::from_slice(&std::fs::read(h.join("config.json")).unwrap()).unwrap();
    assert_eq!(v["backend"], "llama_cpp");
    assert!(c.pending_engine.is_none(), "not carried into a later stop");
}

#[test]
fn the_gpu_fit_precheck_runs_before_the_launch_and_its_verdict_shows() {
    let (mut c, pc, _h) = ctl(None); // llama.cpp
    c.fit_precheck_on = true;
    *pc.fit.lock().unwrap() = Some(false);
    serve(&mut c, &pc);
    assert_eq!(pc.fit_asked.load(Ordering::SeqCst), 1, "asked once, before the launch");
    assert!(c.gpu_fit_slow(), "won't fully fit: the serving line says so");
    // cancelled while the check runs: nothing is launched, its late answer is dropped
    let (mut c, pc, _h) = ctl(None);
    c.fit_precheck_on = true;
    *pc.fit.lock().unwrap() = Some(true);
    c.start_engine();
    assert!(matches!(c.ui, Ui::Starting(_)) && c.fit_pending.is_some());
    c.toggle();
    assert_eq!(c.ui, Ui::Idle);
    std::thread::sleep(Duration::from_millis(100));
    c.drain();
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 0, "nothing launched");
    assert_eq!(c.ui, Ui::Idle);
    // switched off (the stub-built app): never asked
    let (mut c, pc, _h) = ctl(None);
    serve(&mut c, &pc);
    assert_eq!(pc.fit_asked.load(Ordering::SeqCst), 0);
    assert!(!c.gpu_fit_slow());
}

#[test]
fn a_game_during_the_gpu_fit_precheck_launches_nothing() {
    let (mut c, pc, _h) = ctl(None);
    c.fit_precheck_on = true;
    *pc.fit.lock().unwrap() = Some(true);
    c.start_engine();
    assert!(c.fit_pending.is_some());
    use agent_start_core::watch_controller::WatchHost;
    assert!(WatchHost::cancel_start(&mut c), "the start is cancelled (it never launched)");
    pump(&mut c, "the cancelled start", |c| c.ui == Ui::Idle);
    std::thread::sleep(Duration::from_millis(100));
    c.drain();
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 0, "the pre-check's answer launches nothing");
    assert_eq!(pc.sup().stop_count(), 0, "nothing to stop");
    assert_eq!(c.ui, Ui::Idle);
}

// ---------------------------------------------------------------- Exit (main.quit_app)

#[test]
fn exit_while_off_quits_at_once_and_while_stopping_waits() {
    let (mut c, pc, _h) = ctl(None);
    c.request_exit();
    assert!(c.quit_req && !c.exit_ask, "off: nothing to ask");
    c.quit_req = false;
    serve(&mut c, &pc);
    c.toggle();
    assert_eq!(c.ui, Ui::Stopping);
    c.request_exit();
    assert!(!c.exit_ask && !c.quit_req, "not while it stops");
    assert!(c.note.as_deref().unwrap_or_default().starts_with("Stopping"), "{:?}", c.note);
}

#[test]
fn exit_while_serving_asks_and_leave_keeps_the_engine_running() {
    let (mut c, pc, _h) = ctl(None);
    serve(&mut c, &pc);
    c.request_exit();
    assert!(c.exit_ask && !c.quit_req, "asked first");
    c.exit_decide(super::Exit::Cancel, super::ExitKind::Serving);
    assert!(!c.exit_ask && !c.quit_req, "Cancel: nothing");
    c.request_exit();
    c.exit_decide(super::Exit::Leave, super::ExitKind::Serving);
    assert!(c.quit_req, "exit");
    assert_eq!(pc.sup().stop_count(), 0, "the engine keeps running");
}

#[test]
fn turn_off_and_exit_stops_safely_reopens_the_apps_then_quits() {
    let (mut c, pc, _h) = ctl(None);
    let editor = record("Editor", r"C:\Apps\editor.exe", None);
    serve_after_sweep(&mut c, &pc, vec![app(100, "Editor", r"C:\Apps\editor.exe")], vec![editor]);
    c.request_exit();
    c.exit_decide(super::Exit::Stop, super::ExitKind::Serving);
    assert_eq!(pc.sup().stops.lock().unwrap().clone(), vec![false], "the normal stop, not forced");
    pc.sup().fire_stopped(released(2048.0));
    pump(&mut c, "quit", |c| c.quit_req);
    assert_eq!(pc.launched.lock().unwrap().clone(), vec![r"C:\Apps\editor.exe".to_string()], "reopened first");
}

#[test]
fn turn_off_and_exit_while_a_reply_runs_asks_and_keep_running_stays() {
    let (mut c, pc, _h) = ctl(None);
    serve(&mut c, &pc);
    c.polled = true;
    poll(&mut c, "generating", None, None);
    c.request_exit();
    c.exit_decide(super::Exit::Stop, super::ExitKind::Serving);
    assert!(c.busy_ask.is_some(), "the busy question");
    assert_eq!(pc.sup().stop_count(), 0);
    c.busy_decide(Busy::Keep);
    c.toggle(); // the busy question again (the reply still runs); the exit is not waiting any more
    c.busy_decide(Busy::Now);
    pc.sup().fire_stopped(released(0.0));
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    assert!(!c.quit_req, "Keep running dropped the exit");
}

#[test]
fn exit_while_loading_cancels_the_start_then_quits() {
    let (mut c, pc, _h) = ctl(None);
    c.toggle();
    pump(&mut c, "starting", |c| matches!(c.ui, Ui::Starting(_)));
    c.request_exit();
    assert!(c.exit_ask);
    c.exit_decide(super::Exit::Stop, super::ExitKind::Loading);
    assert_eq!(c.ui, Ui::Stopping);
    let r = StopResult { cancelled_start: true, released: false, ..released(0.0) };
    pc.sup().fire_stopped(r);
    pump(&mut c, "quit", |c| c.quit_req);
}

#[test]
fn an_exit_answer_to_a_question_that_went_stale_asks_again() {
    let (mut c, pc, _h) = ctl(None);
    c.toggle();
    pump(&mut c, "starting", |c| matches!(c.ui, Ui::Starting(_)));
    c.request_exit(); // asked while loading
    pc.sup().fire_ready();
    pump(&mut c, "serving", |c| c.ui == Ui::Serving);
    c.exit_decide(super::Exit::Stop, super::ExitKind::Loading); // "cancel the start" - but it is serving now
    assert_eq!(pc.sup().stop_count(), 0, "nothing stopped on a stale answer");
    assert!(c.exit_ask, "asked again, about the serving engine");
}

#[test]
fn an_exit_whose_stop_failed_does_not_quit_later() {
    let (mut c, pc, _h) = ctl(None);
    serve(&mut c, &pc);
    c.request_exit();
    c.exit_decide(super::Exit::Stop, super::ExitKind::Serving);
    let failed = StopResult { ok: false, released: false, error: Some("access denied".into()), ..released(0.0) };
    pc.sup().fire_stopped(failed);
    pump(&mut c, "serving again", |c| c.ui == Ui::Serving);
    assert!(!c.quit_req);
    c.toggle(); // the user's own Turn off later
    pc.sup().fire_stopped(released(0.0));
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    assert!(!c.quit_req, "the failed exit's stop is not carried into this one");
}

// ---------------------------------------------------------------- load progress, Low-RAM serving (main._progress_tick)

#[test]
fn the_load_progress_shows_while_loading_and_the_usual_time_learns_from_a_cold_load() {
    let (mut c, pc, h) = ctl(None);
    assert!(c.load_view().is_none(), "off: no bar");
    c.toggle();
    pump(&mut c, "starting", |c| matches!(c.ui, Ui::Starting(_)));
    let v = c.load_view().expect("loading: a bar");
    assert_eq!(v.label, "Starting llama-server");
    assert!(v.line.is_empty(), "no usual time yet: {}", v.line);
    c.launched_at = Some(Instant::now() - Duration::from_secs(40));
    pc.sup().fire_ready();
    pump(&mut c, "serving", |c| c.ui == Ui::Serving);
    assert!(c.load_view().is_none());
    let state: Value = serde_json::from_slice(&std::fs::read(h.join("state.json")).unwrap()).unwrap();
    assert_eq!(state["last_cold_load_s"].as_f64().map(f64::round), Some(40.0));
    // the next start says how long it usually takes
    c.toggle();
    pc.sup().fire_stopped(released(0.0));
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    c.toggle();
    pump(&mut c, "starting", |c| matches!(c.ui, Ui::Starting(_)));
    assert_eq!(c.load_view().map(|v| v.line), Some("usually 0:40".to_string()));
}

#[test]
fn low_ram_mode_and_still_loading_show_while_serving() {
    use agent_start_core::engine_log::{EngineLoad, Mode};
    let (mut c, pc, _h) = ctl(None);
    serve(&mut c, &pc);
    assert!(c.low_ram_line().is_none() && !c.still_loading());
    c.load.report = Some(EngineLoad { mode: Mode::LowRam, short_gib: Some(3.24), ..Default::default() });
    assert_eq!(c.low_ram_line().as_deref(), Some("Reading from SSD (slower) · ~3.2 GB short"));
    let status = Status { state: Phase::Active, pid: Some(4242), model_id: None, adopted: false, log_path: None,
                          loaded: Some(false) };
    c.tx.send(Ev::Status { status, engine_mb: None }).unwrap();
    c.drain();
    assert!(c.still_loading());
    assert!(c.low_ram_line().is_none(), "not loaded: the load comes first");
    c.toggle();
    pc.sup().fire_stopped(released(0.0));
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    assert!(c.load.report().is_none(), "the verdict belongs to its run");
}

// ---------------------------------------------------------------- review fixes (busy / exit)

#[test]
fn an_idle_auto_off_refused_as_busy_asks_nothing_and_keeps_serving() {
    let (mut c, pc, _h) = ctl(None);
    serve(&mut c, &pc);
    c.idle_off();
    assert_eq!(c.ui, Ui::Stopping);
    pc.sup().fire_stopped(busy());
    pump(&mut c, "serving again", |c| c.ui == Ui::Serving);
    assert!(c.busy_ask.is_none() && !c.show_window_req, "nobody is at the PC: no question, no window");
    // nor does it run under a question or a waiting stop
    c.busy_ask = Some(StopAct::Off);
    c.idle_off();
    assert_eq!(pc.sup().stop_count(), 1, "not under an open question");
    (c.busy_ask, c.stop_pending) = (None, Some(StopAct::Off));
    c.idle_off();
    assert_eq!(pc.sup().stop_count(), 1, "not while a stop waits for the reply");
}

#[test]
fn without_polls_a_waiting_stop_refused_as_busy_is_not_retried_at_the_next_tick() {
    let (mut c, pc, _h) = ctl(None);
    serve(&mut c, &pc);
    assert!(!c.polled);
    c.stop_pending = Some(StopAct::Off);
    c.check_pending_stop();
    assert_eq!(pc.sup().stop_count(), 1);
    pc.sup().fire_stopped(busy());
    pump(&mut c, "serving again", |c| c.ui == Ui::Serving);
    assert!(c.stop_pending.is_some(), "waits again");
    c.check_pending_stop();
    c.check_pending_stop();
    assert_eq!(pc.sup().stop_count(), 1, "not before GAME_STOP_RETRY_S");
}

#[test]
fn exit_while_apps_are_reopened_waits_for_them() {
    let (mut c, _pc, _h) = ctl(None);
    c.reopening = 1;
    c.request_exit();
    assert!(!c.quit_req && c.exit_pending, "waits for the reopen worker");
    c.tx.send(Ev::Reopened(String::new(), Vec::new(), c.start_token)).unwrap();
    c.drain();
    assert!(c.quit_req);
}

#[test]
fn an_open_exit_question_is_not_answered_by_a_game_stop() {
    let (mut c, pc, _h) = ctl(None);
    serve(&mut c, &pc);
    c.request_exit();
    c.request_stop_for_test("Big Game");
    pc.sup().fire_stopped(released(0.0));
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    assert!(!c.quit_req && c.exit_ask, "the question stays, in its new words");
    c.exit_decide(super::Exit::Stop, super::ExitKind::Serving);
    assert!(!c.quit_req && c.exit_ask, "a stale answer asks again");
    c.exit_decide(super::Exit::Stop, super::ExitKind::Off);
    assert!(c.quit_req);
}

#[test]
fn a_game_stop_drops_an_exit_waiting_for_the_reply() {
    let (mut c, pc, _h) = ctl(None);
    serve(&mut c, &pc);
    c.polled = true;
    poll(&mut c, "generating", None, None);
    c.request_exit();
    c.exit_decide(super::Exit::Stop, super::ExitKind::Serving);
    c.busy_decide(Busy::WhenDone);
    assert!(c.pending_texts().is_some_and(|p| p.0.contains("exits")));
    c.request_stop_for_test("Big Game");
    c.metrics_fails = super::GAME_STOP_METRICS_FAILS; // the game stop runs now
    c.check_game_stop();
    pc.sup().fire_stopped(busy());
    pump(&mut c, "serving again", |c| c.ui == Ui::Serving);
    c.request_exit();
    assert!(c.exit_ask, "Exit works again: no exit left hanging");
}

#[test]
fn a_corrupt_config_is_moved_aside_and_reset_and_a_missing_one_gets_the_defaults() {
    let h = home(None);
    std::fs::write(h.join("config.json"), b"{\"backend\": \"strata\", oops").unwrap();
    let note = super::check_config(&h).expect("the user is told");
    assert!(note.contains("config.bad.json"), "{note}");
    assert_eq!(std::fs::read(h.join("config.bad.json")).unwrap(), b"{\"backend\": \"strata\", oops", "kept as it was");
    let fresh = agent_start_core::config_store::load_config(&h.join("config.json")).expect("readable again");
    assert_eq!(fresh.to_serde()["backend"], "strata");
    assert!(super::check_config(&h).is_none(), "a good file is left alone");
    std::fs::remove_file(h.join("config.json")).unwrap();
    assert!(super::check_config(&h).is_none());
    assert!(h.join("config.json").is_file(), "the defaults are written");
}

#[test]
fn with_no_engine_set_up_the_button_asks_for_a_launcher_or_model() {
    let (c, _pc, _h) = ctl(None);
    assert_eq!(c.setup_action(), None, "llama.cpp with its program: Turn on");
    let h = home(None);
    std::fs::write(h.join("config.json"), json!({"backend": "strata", "launch_cmd": []}).to_string()).unwrap();
    let c = EngineCtl::with(h, FakePc::new());
    assert_eq!(c.setup_action(), Some("Choose launcher"));
    let h = home(None);
    std::fs::write(h.join("config.json"), json!({"backend": "llama_cpp", "launch_cmd": []}).to_string()).unwrap();
    let c = EngineCtl::with(h, FakePc::new());
    assert_eq!(c.setup_action(), Some("Choose model"));
}

#[test]
fn with_reopen_off_the_closed_apps_wait_as_a_one_click_offer() {
    let (mut c, pc, _h) = ctl(None);
    let editor = record("Editor", r"C:\Apps\editor.exe", None);
    let chat = record("chat.exe", r"C:\Apps\chat.exe", None);
    serve_after_sweep(&mut c, &pc, vec![app(100, "Editor", r"C:\Apps\editor.exe"), app(101, "Chat", r"C:\Apps\chat.exe")],
                      vec![editor, chat]);
    c.set_reopen_after(false);
    c.toggle();
    pc.sup().fire_stopped(released(0.0));
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    assert!(pc.launched.lock().unwrap().is_empty(), "nothing starts by itself");
    assert_eq!(c.reopen_offer().as_deref(), Some("Reopen 2 closed apps"));
    c.reopen_now();
    assert!(c.reopen_offer().is_none(), "one click");
    pump(&mut c, "both back", |_| pc.launched.lock().unwrap().len() == 2);
    pump(&mut c, "done", |c| c.reopening == 0);
    assert!(c.reopen_offer().is_none() && c.note.as_deref().unwrap_or_default().starts_with("Reopened"));
}

#[test]
fn a_new_start_drops_the_offer() {
    let (mut c, pc, _h) = ctl(None);
    c.records = vec![record("chat.exe", r"C:\Apps\chat.exe", None)];
    assert_eq!(c.reopen_offer().as_deref(), Some("Reopen Chat"));
    serve(&mut c, &pc);
    assert!(c.records.is_empty() && c.reopen_offer().is_none());
}

#[test]
fn the_close_list_states_its_cost_and_follows_the_ticks() {
    use agent_start_core::ram_plan::RamPlan;
    let plan = RamPlan { need_mb: 10240.0, available_mb: 6144.0, short_mb: 4096.0, preticked_pids: vec![1],
                         freed_mb: 3072.0, reachable: true, enough_now: false, summary: String::new(),
                         detail: String::new() };
    let mut sw = super::SweepChoice {
        seen: Default::default(),
        rows: vec![(1, 1.0, "Chrome".into(), 3072.0, true), (2, 2.0, "Discord".into(), 2048.0, false)],
        extras: Vec::new(),
        plan: Some(plan),
        sure: true,
    };
    // the close-apps screen's one verdict line (item 8; worded on purpose, was "Still ~1.0 GB short → ...")
    let (button, on, line) = sw.live();
    assert_eq!((button.as_str(), on), ("Close 1 & start · 3.0 GB", true));
    assert_eq!(line, Some(("~1.0 GB short: will read from SSD".to_string(), true)));
    sw.rows[1].4 = true;
    let (button, _, line) = sw.live();
    assert_eq!(button, "Close 2 & start · 5.0 GB");
    assert_eq!(line, Some(("Enough RAM for full speed once these close".to_string(), false)));
    sw.sure = false;
    assert_eq!(sw.live().2, Some(("May need SSD mode".to_string(), true)), "never measured: no promise");
    sw.rows.iter_mut().for_each(|r| r.4 = false);
    let (button, on, _) = sw.live();
    assert!(!on && button == "Close & start", "nothing ticked: the close button is off");
    let mut a = app(5, "Chrome", r"C:\c.exe");
    a.hwnds = vec![42];
    assert!(super::SweepExtra::of(&a).unsaved, "an app with windows may lose unsaved work");
    a.hwnds.clear();
    a.category = "background";
    assert!(!super::SweepExtra::of(&a).unsaved);
}

#[test]
fn the_preview_while_off_says_what_turn_on_would_close_and_closes_nothing() {
    let (mut c, pc, _h) = ctl(None);
    *pc.apps.lock().unwrap() = vec![app(100, "Google Chrome", r"C:\c.exe"), app(101, "Discord", r"C:\d.exe")];
    c.request_preview();
    pump(&mut c, "the preview", |c| c.preview.is_some());
    assert_eq!(c.preview.as_deref(), Some("2 apps to close · 1.8 GB · Google Chrome, Discord"));
    assert!(pc.closed.lock().unwrap().is_empty(), "read-only");
    c.request_preview();
    assert!(!c.preview_busy, "not again within 15 s");
    let many: Vec<App> = (0..6).map(|i| app(200 + i, &format!("Some App {i}"), r"C:\x.exe")).collect();
    assert!(super::format_preview(&many, None).ends_with("more"), "{}", super::format_preview(&many, None));
    assert_eq!(super::format_preview(&[], None), "Nothing to close");
}

#[test]
fn the_offer_leaves_out_what_a_reopen_would_skip_and_a_second_reset_keeps_the_first_backup() {
    let (mut c, _pc, _h) = ctl(None);
    c.records = vec![record("chat.exe", r"C:\Apps\chat.exe", None), record("gone.exe", r"C:\Apps\gone.exe", None)];
    assert_eq!(c.reopen_offer().as_deref(), Some("Reopen Chat"), "the missing program is not offered");
    let h = home(None);
    std::fs::write(h.join("config.json"), b"not json").unwrap();
    super::check_config(&h).unwrap();
    std::fs::write(h.join("config.json"), b"broken again").unwrap();
    let note = super::check_config(&h).unwrap();
    assert!(note.contains("config.bad-1.json"), "{note}");
    assert_eq!(std::fs::read(h.join("config.bad.json")).unwrap(), b"not json", "the first backup is kept");
}

#[test]
fn turn_on_stops_a_reopen_that_is_still_starting_apps() {
    let (mut c, pc, _h) = ctl(None);
    c.records = vec![record("Editor", r"C:\Apps\editor.exe", None), record("chat.exe", r"C:\Apps\chat.exe", None)];
    c.reopen_now();
    pump(&mut c, "the first is back", |_| pc.launched.lock().unwrap().len() == 1);
    c.toggle(); // Turn on, a second before the next app would start
    let until = Instant::now() + Duration::from_secs(3);
    while c.reopening > 0 && Instant::now() < until {
        c.drain();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(c.reopening, 0, "the worker ended");
    assert_eq!(pc.launched.lock().unwrap().len(), 1, "the rest are not started over the engine");
}

// ---------------------------------------------------------------- crash recovery, reply toast, fit badge

/// The status poll after the engine went away (its port closed), naming the run's own log.
fn gone(c: &EngineCtl, log: Option<&std::path::Path>) {
    let status = Status {
        state: Phase::Idle,
        pid: None,
        model_id: None,
        adopted: false,
        log_path: log.map(|p| p.to_string_lossy().into_owned()),
        loaded: None,
    };
    c.tx.send(Ev::Status { status, engine_mb: None }).unwrap();
}

#[test]
fn a_crash_while_serving_says_so_offers_restart_and_keeps_the_apps_closed() {
    let (mut c, pc, h) = ctl(None);
    let editor = record("Editor", r"C:\Apps\editor.exe", None);
    serve_after_sweep(&mut c, &pc, vec![app(100, "Editor", r"C:\Apps\editor.exe")], vec![editor]);
    let log = h.join("llama-run.log");
    std::fs::write(&log, "srv  load_model: model loaded\nGGML_ASSERT failed: out of memory\nbye\n").unwrap();
    *pc.sup().exit.lock().unwrap() = Some(-1073741819);
    let starts = pc.sup().starts.load(Ordering::SeqCst);
    gone(&c, Some(&log));
    pump(&mut c, "the crash", |c| c.crashed.is_some());
    assert_eq!(c.ui, Ui::Idle);
    let cr = c.crashed.clone().unwrap();
    assert_eq!(cr.title, "llama.cpp stopped unexpectedly");
    assert_eq!(cr.lines, vec!["GGML_ASSERT failed: out of memory".to_string()]);
    assert_eq!(cr.code, -1073741819);
    assert_eq!(c.problem_log().as_deref(), Some(log.to_string_lossy().as_ref()), "Open log opens the run's log");
    let (msg, buttons) = pc.toast("llama.cpp stopped unexpectedly");
    assert_eq!(msg, "GGML_ASSERT failed: out of memory");
    assert_eq!(buttons, vec![("Restart".to_string(), ToastAction::Restart)]);
    // nothing restarts or reopens by itself; the closed app stays a one-click offer
    for _ in 0..20 {
        c.drain();
    }
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), starts, "no restart without the user");
    assert!(pc.launched.lock().unwrap().is_empty(), "closed apps are not reopened on a crash");
    assert_eq!(c.reopen_offer().as_deref(), Some("Reopen Editor"));
    assert!(c.fit_badge().is_none() && c.preview.is_none(), "no badge or preview over the crash");
    // the toast's Restart: a normal start (scan, then the launch), the closed app still listed
    pc.apps.lock().unwrap().clear(); // the editor is closed: the restart's scan finds nothing to close
    pc.click("llama.cpp stopped unexpectedly", ToastAction::Restart);
    pump(&mut c, "the restart", |_| pc.sup().starts.load(Ordering::SeqCst) == starts + 1);
    assert!(c.crashed.is_none() && c.show_window_req);
    assert!(c.records.iter().any(|r| r.name == "Editor"), "the apps closed before stay listed");
    pc.sup().fire_ready();
    pump(&mut c, "serving again", |c| c.ui == Ui::Serving);
}

#[test]
fn an_engine_that_was_not_ours_going_away_is_no_crash() {
    let (mut c, pc, _h) = ctl(None);
    serve(&mut c, &pc);
    gone(&c, None); // no exit code: adopted, or ours alive but silent
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    assert!(c.crashed.is_none());
    assert_eq!(c.note.as_deref(), Some("llama.cpp is no longer running"));
    assert!(pc.toast_titles().is_empty());
}

#[test]
fn restart_automatically_once_tries_once_per_crash() {
    let (mut c, pc, _h) = ctl(Some(json!({"crash_restart_once": true})));
    assert!(c.crash_restart_once);
    serve(&mut c, &pc);
    *pc.sup().exit.lock().unwrap() = Some(1);
    gone(&c, None);
    pump(&mut c, "the automatic restart", |_| pc.sup().starts.load(Ordering::SeqCst) == 2);
    let (msg, buttons) = pc.toast("llama.cpp stopped unexpectedly");
    assert!(buttons.is_empty() && msg.contains("Restarting it once"), "{msg:?}");
    pc.sup().fire_ready();
    pump(&mut c, "serving", |c| c.ui == Ui::Serving);
    loaded(&c);
    pump(&mut c, "loaded", |c| c.loaded == Some(true));
    // the restarted run crashes too: no second try, the user decides
    gone(&c, None);
    pump(&mut c, "the second crash", |c| c.crashed.is_some());
    for _ in 0..20 {
        c.drain();
    }
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 2, "never a loop");
    assert_eq!(pc.toast("llama.cpp stopped unexpectedly").1, vec![("Restart".to_string(), ToastAction::Restart)]);
    // the window's Restart (the main button): a start the user asked for
    c.toggle();
    pump(&mut c, "the user's restart", |_| pc.sup().starts.load(Ordering::SeqCst) == 3);
    // a crash of the user's own restart may be tried once again
    pc.sup().fire_ready();
    pump(&mut c, "serving", |c| c.ui == Ui::Serving);
    gone(&c, None);
    pump(&mut c, "one more try", |_| pc.sup().starts.load(Ordering::SeqCst) == 4);
}

#[test]
fn a_stop_of_ours_is_never_a_crash() {
    let (mut c, pc, _h) = ctl(Some(json!({"crash_restart_once": true})));
    serve(&mut c, &pc);
    c.toggle();
    *pc.sup().exit.lock().unwrap() = Some(1); // even if the child's code were still readable
    pc.sup().fire_stopped(released(0.0));
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    gone(&c, None);
    for _ in 0..10 {
        c.drain();
    }
    assert!(c.crashed.is_none() && pc.sup().starts.load(Ordering::SeqCst) == 1);
}

#[test]
fn a_long_reply_tells_when_the_window_is_not_in_front() {
    let (mut c, pc, _h) = ctl(None);
    serve(&mut c, &pc);
    c.polled = true;
    let back = |c: &mut EngineCtl, s: f64| {
        let now = c.t0.elapsed().as_secs_f64();
        c.reply.busy(now - s, None); // the reply began s seconds ago
    };
    // in front: nothing
    c.window_front = true;
    back(&mut c, 30.0);
    poll(&mut c, "generating", None, None);
    poll(&mut c, "idle", None, Some(RequestEnd::default()));
    assert!(pc.toast_titles().is_empty());
    // behind another window: told, with the tokens
    c.window_front = false;
    back(&mut c, 42.0);
    poll(&mut c, "generating", None, None);
    poll(&mut c, "idle", None, Some(RequestEnd::default()));
    assert_eq!(pc.toast_titles(), vec!["Reply finished · 312 tokens in 42 s".to_string()]);
    // a short reply: nothing
    poll(&mut c, "generating", None, None);
    poll(&mut c, "idle", None, Some(RequestEnd::default()));
    assert_eq!(pc.toast_titles().len(), 1);
    // a tool call: the agent comes back, the reply is not finished
    back(&mut c, 42.0);
    poll(&mut c, "generating", Some("web_search"), None);
    poll(&mut c, "idle", None, Some(RequestEnd { tool_call: true, tool: None }));
    assert_eq!(pc.toast_titles().len(), 1);
    // switched off in Settings
    c.set_reply_toast(false);
    back(&mut c, 42.0);
    poll(&mut c, "generating", None, None);
    poll(&mut c, "idle", None, Some(RequestEnd::default()));
    assert_eq!(pc.toast_titles().len(), 1);
}

#[test]
fn the_fit_badge_shows_while_off_from_what_was_read() {
    use crate::fit_read::{Need, Source};
    use agent_start_core::fit_badge::Fit;
    let (c, _pc, _h) = ctl(None);
    // the FakePc knows no free RAM: no badge rather than a guess
    let src = crate::fit_read::source_of(c.cfg()).unwrap();
    assert_eq!(src, Source::Llama { model: MODEL_A.into(), args: vec!["-m".into(), MODEL_A.into(), "--port".into(),
                                                                         PORT.to_string()] });
    c.fits.put(src.clone(), Need::Llama(Some(9.0)));
    assert_eq!(c.fit_badge(), None, "free RAM unknown");
    assert_eq!(Need::Llama(Some(9.0)).fit(4096.0, Some(2048.0), Some(1024.0)), Fit::Ssd);
    assert_eq!(Need::Llama(Some(9.0)).fit(8192.0, Some(2048.0), None), Fit::Fits);
}

#[test]
fn an_adopted_engine_never_counts_as_a_crash_and_clears_an_old_one() {
    let (mut c, pc, _h) = ctl(Some(json!({"crash_restart_once": false})));
    serve(&mut c, &pc);
    *pc.sup().exit.lock().unwrap() = Some(1);
    gone(&c, None);
    pump(&mut c, "the crash", |c| c.crashed.is_some());
    // the user starts the engine outside the app: adopted, the crash panel and its Restart go
    loaded(&c);
    pump(&mut c, "adopted", |c| c.ui == Ui::Serving);
    assert!(c.crashed.is_none());
    // its exit (the old child's code still readable) is no crash
    gone(&c, None);
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    assert!(c.crashed.is_none() && c.note.as_deref() == Some("llama.cpp is no longer running"));
    let starts = pc.sup().starts.load(Ordering::SeqCst);
    pc.click("llama.cpp stopped unexpectedly", ToastAction::Restart);
    for _ in 0..10 {
        c.drain();
    }
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), starts, "an old toast's Restart starts nothing");
}

#[test]
fn a_stop_that_ended_our_process_but_failed_is_no_crash_and_a_wanted_stop_is_never_restarted() {
    let (mut c, pc, _h) = ctl(Some(json!({"crash_restart_once": true})));
    serve(&mut c, &pc);
    c.toggle();
    *pc.sup().exit.lock().unwrap() = Some(1);
    // our hung process was ended, but the port stayed held: the stop reports failure
    let r = StopResult { ok: false, released: false, killed_pids: vec![4242], error: Some("port held".into()),
                         ..released(0.0) };
    pc.sup().fire_stopped(r);
    pump(&mut c, "serving again", |c| c.ui == Ui::Serving);
    gone(&c, None);
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    assert!(c.crashed.is_none(), "our stop ended it");
    // a crash right after a stop was asked for (it refused: nothing ran) is shown, never restarted by itself
    serve(&mut c, &pc);
    pc.sup().stop_ok.store(false, Ordering::SeqCst);
    c.toggle();
    gone(&c, None);
    pump(&mut c, "the crash", |c| c.crashed.is_some());
    for _ in 0..10 {
        c.drain();
    }
    assert!(!c.crashed.as_ref().unwrap().auto && c.ui == Ui::Idle, "no automatic restart against a wanted stop");
}

#[test]
fn hermes_default_model_follows_the_served_model_once_per_model() {
    let (mut c, pc, h) = ctl(None);
    assert!(c.hermes_default.pref, "on by default");
    pc.hermes_changes.store(true, Ordering::SeqCst);
    serve(&mut c, &pc);
    pump(&mut c, "the update", |c| c.note.as_deref() == Some("Hermes now uses a.gguf"));
    let want = vec![("a.gguf".to_string(), format!("http://127.0.0.1:{PORT}/v1"))];
    assert_eq!(pc.hermes_jobs.lock().unwrap().clone(), want);
    loaded(&c);
    for _ in 0..10 {
        c.drain();
    }
    assert_eq!(pc.hermes_jobs.lock().unwrap().len(), 1, "once per (model, address)");
    // switched off in Settings: nothing more; the choice is saved
    c.set_hermes_default(false);
    let saved: Value = serde_json::from_slice(&std::fs::read(h.join("state.json")).unwrap()).unwrap();
    assert_eq!(saved["hermes_default"], json!(false));
}

#[test]
fn hermes_left_alone_is_said_in_settings_and_not_on_the_overview() {
    let (mut c, pc, _h) = ctl(None);
    let why = "Hermes uses the openai-codex provider, not this PC's server";
    *pc.hermes_refuses.lock().unwrap() = Some(format!("Hermes' default model not changed: {why}"));
    serve(&mut c, &pc);
    pump(&mut c, "the refusal", |c| c.hermes_default.why_not.is_some());
    assert_eq!(c.hermes_default.why_not.as_deref(), Some(why));
    assert!(!c.note.as_deref().unwrap_or_default().contains("Hermes"), "{:?}", c.note);
    assert!(!c.hermes_default.busy);
    c.set_hermes_default(false);
    assert_eq!(c.hermes_default.why_not, None, "switched off: nothing to explain");
}

#[test]
fn hermes_not_found_is_told_once_and_nothing_runs() {
    let (mut c, pc, _h) = ctl(None);
    *pc.hermes.lock().unwrap() = None;
    serve(&mut c, &pc);
    loaded(&c);
    for _ in 0..10 {
        c.drain();
    }
    assert_eq!(pc.toast_titles(), vec!["Hermes not found".to_string()]);
    assert!(pc.hermes_jobs.lock().unwrap().is_empty());
}

#[test]
fn the_apps_section_rows_while_off() {
    let names = |v: &[&str]| super::names_row(v.iter().copied());
    assert_eq!(names(&["Brave"]), "Brave", "the case as the source gives it");
    assert_eq!(names(&["Brave", "Discord", "Spotify", "Steam"]), "Brave, Discord +2 more");
    let apps = vec![app(1, "Cyberpunk2077", r"C:\g.exe"), app(2, "Chat", r"C:\Apps\chat.exe")];
    let row = super::preview_row(&apps, None).unwrap();
    let names: Vec<&str> = row.apps.iter().map(|a| a.0.as_str()).collect();
    assert!(names == ["Cyberpunk2077", "Chat"] && (row.mb - 1800.0).abs() < 0.1);
    assert_eq!(row.apps[1].1, r"C:\Apps\chat.exe", "the exe, for the display name");
    assert_eq!(super::preview_row(&[], None), None, "no apps: no row");
    // after a turn-off that freed RAM and left an app closed: "Closed last time" with Reopen
    let (mut c, pc, _h) = ctl(None);
    serve_after_sweep(&mut c, &pc, vec![app(100, "Editor", r"C:\Apps\editor.exe")],
                      vec![record("Editor", r"C:\Apps\editor.exe", None)]);
    c.set_reopen_after(false);
    c.toggle();
    pc.sup().fire_stopped(released(3686.4));
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    let row = Some(("Editor was closed last time".to_string(), true));
    assert_eq!(c.closed_row(), row, "no size: the 3.6 GB was the engine's");
    c.reopen_now();
    pump(&mut c, "reopened", |c| c.reopening == 0);
    assert_eq!(c.closed_row(), None, "nothing left closed: the row goes");
}

#[test]
fn closed_apps_are_named_as_people_write_them() {
    // the sweep and the records carry the process name ("editor.exe", as "brave.exe"): the window says "Editor"
    let (mut c, pc, _h) = ctl(None);
    serve_after_sweep(&mut c, &pc, vec![app(100, "editor.exe", r"C:\Apps\editor.exe")],
                      vec![record("editor.exe", r"C:\Apps\editor.exe", None)]);
    let note = c.note.clone().unwrap_or_default();
    assert!(note.starts_with("Closed Editor · freed"), "{note:?}");
    c.set_reopen_after(false);
    c.toggle();
    pc.sup().fire_stopped(released(3686.4));
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    assert_eq!(c.closed_row(), Some(("Editor was closed last time".to_string(), true)));
    assert_eq!(c.reopen_offer().as_deref(), Some("Reopen Editor"));
}

// ---------------------------------------------------------------- Switch when ready

/// Turn on, until the engine's start runs (not yet ready).
fn starting(c: &mut EngineCtl, pc: &FakePc) {
    let starts = pc.sup().starts.load(Ordering::SeqCst);
    c.toggle();
    pump(c, "the start", |_| pc.sup().starts.load(Ordering::SeqCst) > starts);
    assert!(matches!(c.ui, Ui::Starting(_)), "{:?}", c.ui);
}

#[test]
fn a_model_picked_while_starting_is_switched_to_once_it_serves() {
    let (mut c, pc, h) = ctl(None);
    starting(&mut c, &pc);
    // the pick is kept, nothing stops or is written; a second pick replaces the first
    c.apply_config(model_write(MODEL_A), "a".into()).unwrap();
    assert_eq!(c.queued_line().as_deref(), Some("When ready, switches to a"));
    c.apply_config(model_write(MODEL_B), "b · 6.8 GB".into()).unwrap();
    c.drain();
    assert_eq!(c.queued_line().as_deref(), Some("When ready, switches to b"));
    assert_eq!(pc.sup().stop_count(), 0, "the start that runs is left alone");
    assert_eq!(saved_model(&h), MODEL_A, "nothing written yet");
    // ready: the normal switch (the safe stop, then the new model)
    pc.sup().fire_ready();
    pump(&mut c, "the switch's stop", |c| c.ui == Ui::Stopping);
    assert!(c.queued_line().is_none());
    assert_eq!(pc.sup().stop_count(), 1);
    pc.sup().fire_stopped(released(5000.0));
    pump(&mut c, "the new supervisor", |_| pc.builds() == 2);
    assert_eq!(saved_model(&h), MODEL_B, "the last pick, not the first");
}

#[test]
fn a_queued_switch_is_dropped_when_the_start_fails_or_is_cancelled_and_says_so() {
    // the start fails: the failure's message says the switch did not happen; nothing written
    let (mut c, pc, h) = ctl(None);
    starting(&mut c, &pc);
    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    pc.sup().fire_failed("port in use");
    pump(&mut c, "failed", |c| c.ui == Ui::Idle);
    assert!(c.queued_line().is_none());
    let (why, _) = c.failed.clone().expect("the failure");
    assert!(why.starts_with("port in use") && why.ends_with("Not switched to b: the start failed"), "{why}");
    assert_eq!(saved_model(&h), MODEL_A);
    // the start is cancelled (the main button): dropped, said in the note
    let (mut c, pc, h) = ctl(None);
    starting(&mut c, &pc);
    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    c.toggle();
    c.drain();
    assert_eq!(c.ui, Ui::Stopping);
    assert!(c.queued_line().is_none(), "the line goes at the cancel");
    pc.sup().fire_stopped(StopResult { cancelled_start: true, ..released(0.0) });
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    assert_eq!(c.note.as_deref(), Some("Not switched to b: the start was cancelled"), "said once off, and kept");
    assert_eq!(saved_model(&h), MODEL_A);
    assert_eq!(pc.builds(), 1, "no switch ran");
}

/// Review of 1dba9bf: the start was cancelled (or Exit asked) just as it became ready: the late Ready must not
/// run the queued switch (it would cancel the exit and stop the engine a second time).
#[test]
fn a_late_ready_after_a_cancel_runs_no_queued_switch() {
    for exit in [false, true] {
        let (mut c, pc, h) = ctl(None);
        starting(&mut c, &pc);
        c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
        if exit {
            c.exit_ask = true;
            c.exit_decide(super::Exit::Stop, super::ExitKind::Loading);
            assert!(c.exit_pending, "exit: {:?}", c.ui);
        } else {
            c.toggle();
        }
        assert_eq!(c.ui, Ui::Stopping);
        let stops = pc.sup().stop_count();
        pc.sup().fire_ready(); // the start's Ready was already on its way
        c.drain();
        assert_eq!(pc.sup().stop_count(), stops, "exit {exit}: no second stop");
        assert!(c.queued_line().is_none());
        assert_eq!(c.exit_pending, exit, "an exit stays an exit");
        assert_eq!(saved_model(&h), MODEL_A);
    }
}

#[test]
fn a_queued_switch_can_be_cancelled_and_stopping_still_refuses() {
    let (mut c, pc, h) = ctl(None);
    starting(&mut c, &pc);
    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    c.cancel_queued_switch();
    assert!(c.queued_line().is_none());
    assert_eq!(c.note.as_deref(), Some("Not switching to b"));
    pc.sup().fire_ready();
    pump(&mut c, "serving", |c| c.ui == Ui::Serving);
    assert_eq!(pc.sup().stop_count(), 0, "the start goes on, nothing stops");
    assert_eq!(saved_model(&h), MODEL_A);
    // stopping: a pick is refused (not queued)
    c.toggle();
    pump(&mut c, "stopping", |c| c.ui == Ui::Stopping);
    let err = c.apply_config(model_write(MODEL_B), "b".into()).unwrap_err();
    assert!(err.contains("stopping"), "{err}");
    assert!(c.queued_line().is_none());
}

/// Review of aac2053: a cancel whose stop did not happen leaves no "start was cancelled" for a later turn-off.
#[test]
fn a_dropped_pick_says_nothing_later_when_the_start_went_on_serving() {
    let (mut c, pc, _h) = ctl(None);
    starting(&mut c, &pc);
    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    pc.sup().stop_ok.store(false, Ordering::SeqCst);
    c.toggle(); // the stop is refused: the start goes on
    assert!(matches!(c.ui, Ui::Starting(_)), "{:?}", c.ui);
    pc.sup().fire_ready();
    pump(&mut c, "serving", |c| c.ui == Ui::Serving);
    pc.sup().stop_ok.store(true, Ordering::SeqCst);
    c.toggle();
    pc.sup().fire_stopped(released(0.0));
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    assert_ne!(c.note.as_deref(), Some("Not switched to b: the start was cancelled"));
}

// ---------------------------------------------------------------- a pick while the start is prepared

/// The owner's request: a pick while the close-apps list is open (nothing launched) is no "Switch when ready": the
/// old turn-on is dropped and the new model's begins at once, with its own list.
#[test]
fn a_model_picked_while_the_close_list_is_open_switches_at_once() {
    let (mut c, pc, h) = ctl(None);
    *pc.apps.lock().unwrap() = vec![app(100, "Editor", r"C:\Apps\editor.exe")];
    c.toggle();
    pump(&mut c, "the list", |c| c.sweep.is_some());
    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    assert_eq!(saved_model(&h), MODEL_B, "written now, not when ready");
    assert!(c.queued_line().is_none(), "nothing waits");
    assert_eq!(c.ui, Ui::Preparing, "the new model's turn-on runs");
    assert!(c.sweep.is_none(), "the old list is gone");
    pump(&mut c, "the new list", |c| c.sweep.is_some());
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 0, "nothing launched for the old model");
    assert_eq!(pc.builds(), 2, "the new model's supervisor");
    assert!(pc.closed.lock().unwrap().is_empty(), "nothing closed");
    c.sweep_skip();
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 1, "the new model starts");
}

/// A pick that lands while the scan runs waits only for that scan; one that lands while the ticked apps close
/// keeps them closed (and kept for the reopen) and begins the new model's turn-on.
#[test]
fn a_model_picked_during_the_scan_or_the_close_begins_its_own_turn_on() {
    // during the scan: the old list never opens, nothing starts for the old model
    let (mut c, pc, h) = ctl(None);
    *pc.apps.lock().unwrap() = vec![app(100, "Editor", r"C:\Apps\editor.exe")];
    c.toggle(); // the scan's answer is not drained yet
    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    assert_eq!(c.queued_line().as_deref(), Some("Switching to b…"), "not 'when ready'");
    pump(&mut c, "written", |_| saved_model(&h) == MODEL_B);
    pump(&mut c, "the new list", |c| c.sweep.is_some());
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 0);

    // during the close: the apps stay closed, the new model gets its own list, and a cancel brings them back
    let (mut c, pc, h) = ctl(None);
    *pc.apps.lock().unwrap() = vec![app(100, "Editor", r"C:\Apps\editor.exe")];
    *pc.close_records.lock().unwrap() = vec![record("Editor", r"C:\Apps\editor.exe", None)];
    c.toggle();
    pump(&mut c, "the list", |c| c.sweep.is_some());
    c.sweep_go(); // the close's answer is not drained yet
    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    pump(&mut c, "written", |_| saved_model(&h) == MODEL_B);
    assert_eq!(pc.closed.lock().unwrap().clone(), vec![vec![100]]);
    pump(&mut c, "the new list", |c| c.sweep.is_some());
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 0, "the old model never launched");
    assert_eq!(c.records.len(), 1, "the closed app is kept for the reopen");
    c.sweep_cancel();
    pump(&mut c, "reopened", |_| !pc.launched.lock().unwrap().is_empty());
    assert_eq!(pc.launched.lock().unwrap().clone(), vec![r"C:\Apps\editor.exe".to_string()]);
}

/// A pick while the start is prepared is never queued past an exit.
#[test]
fn an_exit_during_the_close_list_drops_a_pick() {
    let (mut c, pc, h) = ctl(None);
    *pc.apps.lock().unwrap() = vec![app(100, "Editor", r"C:\Apps\editor.exe")];
    c.toggle();
    c.exit_ask = true;
    c.exit_decide(super::Exit::Stop, super::ExitKind::Loading); // the scan runs: exits after it
    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    assert_eq!(saved_model(&h), MODEL_A, "the exit wins");
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 0);
}

// ---------------------------------------------------------------- skip the list when the model fits

/// The owner's request: with "Skip choosing apps when the model fits" on (the default) and the fit check sure the
/// model fits, Turn on starts at once and closes nothing; not sure, or the setting off: the list as before.
#[test]
fn turn_on_skips_the_close_list_only_when_the_model_surely_fits() {
    use crate::fit_read::{Need, source_of};
    for (need_gib, on, skips) in [(Some(4.0), true, true), (Some(4.0), false, false), (Some(100.0), true, false),
                                   (None, true, false)] {
        let (mut c, pc, h) = ctl(None);
        assert!(c.skip_sweep_fits, "on by default (no key in state.json)");
        if !on {
            c.set_skip_sweep_fits(false);
            let saved: Value = serde_json::from_slice(&std::fs::read(h.join("state.json")).unwrap()).unwrap();
            assert_eq!(saved["skip_sweep_when_fits"], json!(false), "saved with the other settings");
            assert!(!EngineCtl::with(h.clone(), pc.clone()).skip_sweep_fits, "read back off");
        }
        *pc.avail.lock().unwrap() = Some(64.0 * 1024.0);
        c.fits.put(source_of(c.cfg()).expect("a llama.cpp model"), Need::Llama(need_gib));
        *pc.apps.lock().unwrap() = vec![app(100, "Editor", r"C:\Apps\editor.exe")];
        // while off, the block's "Closes … first" line follows the same rule as the start below (the preview
        // reads the model's files again, which the test has not got: its need is put back once that read is done)
        let generation = c.fits.generation();
        c.request_preview();
        pump(&mut c, "the preview", |c| c.preview_apps.is_some() && c.fits.generation() > generation);
        c.fits.put(source_of(c.cfg()).expect("a llama.cpp model"), Need::Llama(need_gib));
        assert_eq!(c.turn_on_closes().is_none(), skips, "the line agrees with Turn on: need {need_gib:?}, on {on}");
        if skips {
            // the scan's RAM plan short of RAM refuses the skip at start: the line stays too
            let kept = c.preview_apps.clone();
            c.preview_apps.as_mut().unwrap().enough_now = Some(false);
            assert!(c.turn_on_closes().is_some(), "a plan that says 'not enough' keeps the line");
            c.preview_apps = kept;
        }
        c.toggle();
        if skips {
            pump(&mut c, "the start", |_| pc.sup().starts.load(Ordering::SeqCst) == 1);
            assert!(c.sweep.is_none(), "no list");
            assert!(pc.closed.lock().unwrap().is_empty(), "nothing closed");
        } else {
            pump(&mut c, "the list", |c| c.sweep.is_some());
            assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 0, "need {need_gib:?}, on {on}");
        }
    }
}

/// Review of the pick-while-preparing change: a choice that cannot be written ends the old turn-on as a cancel
/// does (nothing starts, the closed apps come back) and says why once; a plan that says "not enough" keeps the list
/// even when the model's own need would fit; a pick during the GPU-fit pre-check (launched) still waits.
#[test]
fn a_pick_that_cannot_be_written_ends_the_turn_on_and_the_plan_can_refuse_the_skip() {
    let (mut c, pc, h) = ctl(None);
    *pc.apps.lock().unwrap() = vec![app(100, "Editor", r"C:\Apps\editor.exe")];
    *pc.close_records.lock().unwrap() = vec![record("Editor", r"C:\Apps\editor.exe", None)];
    c.toggle();
    pump(&mut c, "the list", |c| c.sweep.is_some());
    c.sweep_go();
    pc.sup().running.store(true, Ordering::SeqCst); // something holds the old supervisor's port: no rebuild
    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    pump(&mut c, "off", |c| c.ui == Ui::Idle);
    let note = c.note.clone().unwrap_or_default();
    assert!(note.starts_with("Not switched to b: ") && !note.contains("Not changed"), "{note}");
    pump(&mut c, "reopened", |_| !pc.launched.lock().unwrap().is_empty());
    assert_eq!(saved_model(&h), MODEL_A);
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 0, "nothing started");

    use agent_start_core::ram_plan::RamPlan;
    let (c, pc, _h) = ctl(None);
    *pc.avail.lock().unwrap() = Some(64.0 * 1024.0);
    c.fits.put(crate::fit_read::source_of(c.cfg()).unwrap(), crate::fit_read::Need::Llama(Some(4.0)));
    let plan = |enough_now| RamPlan { need_mb: 0.0, available_mb: 0.0, short_mb: 0.0, preticked_pids: vec![],
                                      freed_mb: 0.0, reachable: true, enough_now, summary: String::new(),
                                      detail: String::new() };
    assert!(c.surely_fits(Some(&plan(true))) && c.surely_fits(None));
    assert!(!c.surely_fits(Some(&plan(false))), "the scan's plan says not enough: the list");

    let (mut c, pc, _h) = ctl(None);
    c.fit_precheck_on = true;
    c.toggle();
    pump(&mut c, "the pre-check", |c| matches!(c.ui, Ui::Starting(_)));
    c.apply_config(model_write(MODEL_B), "b".into()).unwrap();
    assert_eq!(c.queued_line().as_deref(), Some("When ready, switches to b"));
    assert_eq!(pc.builds(), 1, "nothing rebuilt under a launched start");
}

/// Review of 7de16ed: a "that app closed" report the old watchers still held acts while the switch rebuilds (the
/// engine reads as off for that moment) and turns the old model on: no second turn-on over it, the apps closed for
/// the old start stay kept for the reopen, and the note says the pick waits for the next start.
#[test]
fn a_watcher_start_during_the_rebuild_gets_no_turn_on_over_it() {
    let (mut c, pc, h) = ctl(Some(json!({"resume_action": "on"})));
    *pc.apps.lock().unwrap() = vec![app(100, "Editor", r"C:\Apps\editor.exe")];
    *pc.close_records.lock().unwrap() = vec![record("Editor", r"C:\Apps\editor.exe", None)];
    c.toggle();
    pump(&mut c, "the list", |c| c.sweep.is_some());
    c.sweep_go(); // the close's answer is not drained yet
    let target = target_for_game(&game("Big Game"), &[], 1000.0, r"C:\cwd");
    assert!(pc.with_last(|b| b.tx.send(WatchEv::Closed(target, 30.0)).is_ok()));
    c.apply_config(model_write(MODEL_B), "b".into()).unwrap(); // queued: the close still runs
    pump(&mut c, "the watcher's start", |_| pc.sup().starts.load(Ordering::SeqCst) == 1);
    for _ in 0..20 {
        c.drain();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(matches!(c.ui, Ui::Starting(_)), "{:?}", c.ui);
    assert!(c.sweep.is_none(), "no second list over the start");
    assert_eq!(pc.sup().starts.load(Ordering::SeqCst), 1, "one start");
    assert_eq!(c.records.len(), 1, "the closed app is kept for the reopen");
    assert_eq!(c.note.as_deref(), Some("b is saved · applies at the next start"));
    assert_eq!(saved_model(&h), MODEL_B);
    assert!(c.reload_when_idle, "rebuilt once it is off");
}

#[test]
fn each_engine_with_a_metrics_document_gets_its_reader() {
    assert!(matches!(Poller::for_engine("strata"), Some(Poller::Strata(_))));
    let Some(Poller::Strata(basalt)) = Poller::for_engine("basalt") else { panic!("Basalt serves Strata's /metrics") };
    assert!(format!("{basalt:?}").contains("basalt: true"), "Basalt's own reader: {basalt:?}");
    let Some(Poller::Strata(strata)) = Poller::for_engine("strata") else { panic!() };
    assert!(format!("{strata:?}").contains("basalt: false"), "Strata's own reader");
    assert!(matches!(Poller::for_engine("llama_cpp"), Some(Poller::Llama(_))));
    assert!(Poller::for_engine("other").is_none());
}

/// The Models page as the app opens it, drawn offscreen, with its own timer running: the handlers of main.rs borrow
/// the page and the engine as they do in the app (a second borrow there ends the app).
#[test]
fn the_models_page_opens_and_its_timer_runs() {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use slint::ComponentHandle;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    let h = home(None);
    // the page reads its data folder from here; no test reads the real one
    if std::env::var_os("AGENT_START_HOME").is_none_or(|v| v.is_empty()) {
        // SAFETY: a value is only set where there was none, before this test's page starts a thread
        unsafe { std::env::set_var("AGENT_START_HOME", &h) };
    }
    let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(crate::shots::Offscreen(win))).unwrap();
    let ui = crate::AppWindow::new().unwrap();
    let ctl = Rc::new(RefCell::new(EngineCtl::with(h.clone(), FakePc::new())));
    let restart = Rc::new(RefCell::new(crate::restart::Restart::new(h.join("state.json"))));
    let slot = crate::ModelsSlot::default();
    crate::open_models(&ui, &slot, &ctl, &Rc::new(Cell::new(0)), &restart, &Rc::default());
    ui.show().unwrap();
    let run = |ms: u64| {
        let t0 = std::time::Instant::now();
        while t0.elapsed() < Duration::from_millis(ms) {
            slint::platform::update_timers_and_animations();
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    run(350);
    // with an engine on its way, too: Check fit waits
    ctl.borrow_mut().ui = Ui::Starting(Instant::now());
    run(250);
    ctl.borrow_mut().ui = Ui::Idle;
    ui.global::<crate::ModelsData>().invoke_check_fit("not a row".into());
    ui.global::<crate::ModelsData>().invoke_cancel_fit();
    run(150);
    assert!(slot.borrow().is_some());
    ui.hide().unwrap();
}
