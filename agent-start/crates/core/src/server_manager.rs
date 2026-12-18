//! Start / stop / monitor the local inference server (port of server_manager.py's EndpointManager).
//!
//! The engine-neutral supervisor and the only place that ends a process. Everything engine-specific comes from an
//! [`Engine`]; everything that touches the PC goes through [`EngineSys`] (the real one is system::engine_sys, tests
//! use a fake). Rules carried over from the Python review:
//! - the supervisor talks to 127.0.0.1:<port> only: [`EngineSys::http`] takes a port, never a host;
//! - a process is ended only as a [`ProcessIdentity`] (pid + create time) from the table the decision was made on,
//!   and only if it is the verified root, a member of its tree the engine claims, or the root's direct, older
//!   launcher parent;
//! - the probe proves identity only for an engine whose answer is its own (not llama.cpp): another app's
//!   llama-server is never adopted, unloaded or ended;
//! - a silent own spawn (alive, not listening) can still be stopped, and a second one is never started beside it;
//! - the child's environment drops the variables that only make sense inside this app ([`child_env`]).
//!
//! Slow work runs on worker threads; callbacks run on those threads.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::engines::{
    Engine, Host, HttpReply, LaunchError, ProcFacts, ServiceState, UNLOAD_BUSY, UNLOAD_UNSUPPORTED, cfg_list, cfg_str,
    norm_name,
};

const HEALTH_TIMEOUT_S: f64 = 2.0;
const PROBE_TIMEOUT_S: f64 = 1.0;
const PROBE_MIN_INTERVAL_S: f64 = 5.0;
const PROBE_VALID_S: f64 = 10.0;
pub const LOG_KEEP: usize = 5;

/// The only thing a kill accepts: a pid together with the create time the decision saw.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub create_time: f64,
}

/// Everything the supervisor needs from the PC.
pub trait EngineSys: Send + Sync {
    /// 127.0.0.1:<port> accepts a TCP connection.
    fn port_open(&self, port: u16) -> bool;
    /// pids with a listening socket on the port; None = the table could not be read.
    fn listener_pids(&self, port: u16) -> Option<Vec<u32>>;
    /// Every process: pid, ppid, create time, name, rss (exe / cmdline / cwd not read). None = unreadable.
    fn table(&self) -> Option<Vec<ProcFacts>>;
    /// The row with exe and command line read, if the process still has row.create_time; None = gone or reused.
    fn details(&self, row: &ProcFacts) -> Option<ProcFacts>;
    /// The process with this identity still runs.
    fn alive(&self, id: &ProcessIdentity) -> bool;
    /// End these processes in order (root first), each only if its create time still matches. Returns (ended
    /// pids, error texts).
    fn kill(&self, ids: &[ProcessIdentity]) -> (Vec<u32>, Vec<String>);
    /// Start cmd (cmd[0] an existing .exe) without a window, stdout + stderr into the log file.
    fn spawn(&self, cmd: &[String], cwd: &str, env: &[(String, String)], log: &str) -> Result<ProcessIdentity, String>;
    /// The exit code of a process this app spawned, once it ended.
    fn exit_code(&self, id: &ProcessIdentity) -> Option<i64>;
    /// One request to 127.0.0.1:<port>. Never fails: code None = no answer.
    fn http(&self, port: u16, method: &str, path: &str, timeout: f64, headers: &[(String, String)]) -> HttpReply;
    fn avail_mb(&self) -> Option<f64>;
    /// This app's environment (the base of the child's).
    fn env(&self) -> Vec<(String, String)>;
    /// A new, unused log file path <prefix>-<stamp>.log in the log folder (created if missing).
    fn new_log(&self, prefix: &str) -> Result<String, String>;
    /// Keep the newest LOG_KEEP <prefix>-*.log files (keep_path always among them); best effort.
    fn prune_logs(&self, prefix: &str, keep_path: &str);
    fn sleep(&self, secs: f64);
}

/// The environment for a program this app starts: ours, minus what only makes sense inside this app. The Rust build
/// is always the "installed build" here: the Python venv marker and the PyInstaller / Tcl variables (inherited when
/// the Python app started this one) are dropped, matched case-insensitively.
pub fn child_env(base: &[(String, String)]) -> Vec<(String, String)> {
    base.iter()
        .filter(|(k, _)| {
            let u = k.to_uppercase();
            !(u == "__PYVENV_LAUNCHER__"
                || u == "TCL_LIBRARY"
                || u == "TK_LIBRARY"
                || u.starts_with("_PYI_")
                || u.starts_with("_MEIPASS"))
        })
        .cloned()
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Phase {
    Idle,
    Starting,
    Stopping,
    Active,
}

/// What status() says (SPEC contract 2).
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub state: Phase,
    pub pid: Option<u32>,
    pub model_id: Option<String>,
    pub adopted: bool,
    pub log_path: Option<String>,
    pub loaded: Option<bool>,
}

/// A stop's outcome. `released`: the engine no longer holds the model.
#[derive(Debug, Clone, PartialEq)]
pub struct StopResult {
    pub ok: bool,
    pub released: bool,
    pub port_released: bool,
    pub killed_pids: Vec<u32>,
    pub ram_freed_mb: f64,
    pub unload: String,
    pub error: Option<String>,
    pub cancelled_start: bool,
}

impl StopResult {
    fn new(cancelling: bool) -> Self {
        Self {
            ok: false,
            released: false,
            port_released: false,
            killed_pids: Vec::new(),
            ram_freed_mb: 0.0,
            unload: "skipped".into(),
            error: None,
            cancelled_start: cancelling,
        }
    }
}

/// A one-shot event a worker waits on (threading.Event).
#[derive(Default)]
pub struct Abort {
    flag: Mutex<bool>,
    cv: Condvar,
}

impl Abort {
    pub fn set(&self) {
        *self.flag.lock().unwrap() = true;
        self.cv.notify_all();
    }
    pub fn is_set(&self) -> bool {
        *self.flag.lock().unwrap()
    }
    /// Wait up to secs or until set.
    pub fn wait(&self, secs: f64) {
        let g = self.flag.lock().unwrap();
        let _ = self.cv.wait_timeout_while(g, Duration::from_secs_f64(secs.max(0.0)), |f| !*f);
    }
}

pub type Toast = Box<dyn Fn(&str, &str) -> bool + Send + Sync>;

struct State {
    phase: Phase,
    abort: Arc<Abort>,
    start_thread: Option<JoinHandle<()>>,
    spawn: Option<ProcessIdentity>,
    log_path: Option<String>,
    model_id: Option<String>,
    adopted: bool,
    loaded: Option<bool>,
    last_pid: Option<u32>,
}

#[derive(Default)]
struct ProbeCache {
    at: Option<Instant>,
    confirmed: Option<Instant>,
    pid: Option<u32>,
    model: Option<String>,
    loaded: Option<bool>,
}

struct Inner {
    sys: Arc<dyn EngineSys>,
    host: Arc<dyn Host>,
    engine: Box<dyn Engine>,
    cfg: Value,
    toast: Option<Toast>,
    poll_s: f64,
    nudge_s: f64,
    st: Mutex<State>,
    probe: Mutex<ProbeCache>,
    probe_run: Mutex<()>,
    next_toast: Mutex<Option<(String, String)>>,
    last_toast: Mutex<Option<String>>,
}

/// Owns the lifecycle of one engine server on cfg["port"]. Cheap to clone (shared state).
#[derive(Clone)]
pub struct EndpointManager {
    inner: Arc<Inner>,
}

/// A process table read once, with details read on demand (each at most once).
struct Snap<'a> {
    sys: &'a dyn EngineSys,
    rows: HashMap<u32, ProcFacts>,
    full: Mutex<HashMap<u32, Option<ProcFacts>>>,
}

impl<'a> Snap<'a> {
    fn new(sys: &'a dyn EngineSys) -> Option<Self> {
        let rows = sys.table()?.into_iter().map(|p| (p.pid, p)).collect();
        Some(Self { sys, rows, full: Mutex::new(HashMap::new()) })
    }
    /// The process with exe and command line; None when it is not in the table or changed since.
    fn get(&self, pid: u32) -> Option<ProcFacts> {
        let mut full = self.full.lock().unwrap();
        full.entry(pid).or_insert_with(|| self.rows.get(&pid).and_then(|r| self.sys.details(r))).clone()
    }
    /// The direct parent, only when it is older than (or as old as) the child: a newer one is a reused pid.
    fn parent(&self, p: &ProcFacts) -> Option<ProcFacts> {
        let par = self.get(p.ppid?)?;
        match (par.create_time, p.create_time) {
            (Some(a), Some(b)) if a <= b && par.pid != p.pid => Some(par),
            _ => None,
        }
    }
    /// root and its descendants (children created after their parent only, like psutil), each with its details;
    /// one whose details cannot be read is left out with its subtree (for kill decisions).
    fn tree(&self, root: &ProcFacts) -> Vec<ProcFacts> {
        self.walk(root, true)
    }

    /// The same tree from the table alone: for protection, where an unreadable member still counts.
    fn tree_rows(&self, root: &ProcFacts) -> Vec<ProcFacts> {
        self.walk(root, false)
    }

    fn walk(&self, root: &ProcFacts, details: bool) -> Vec<ProcFacts> {
        let mut kids: HashMap<u32, Vec<&ProcFacts>> = HashMap::new();
        for r in self.rows.values() {
            if let Some(pp) = r.ppid {
                if pp != r.pid {
                    kids.entry(pp).or_default().push(r);
                }
            }
        }
        let mut out = vec![root.clone()];
        let mut seen: HashSet<u32> = HashSet::from([root.pid]);
        let mut stack = vec![(root.pid, root.create_time)];
        while let Some((pid, ct)) = stack.pop() {
            let mut ch: Vec<&&ProcFacts> = kids.get(&pid).map(|v| v.iter().collect()).unwrap_or_default();
            ch.sort_by_key(|c| c.pid);
            for c in ch {
                let ok = matches!((ct, c.create_time), (Some(a), Some(b)) if a <= b);
                if ok && seen.insert(c.pid) {
                    let row = if details { self.get(c.pid) } else { Some((*c).clone()) };
                    if let Some(full) = row {
                        stack.push((c.pid, c.create_time));
                        out.push(full);
                    }
                }
            }
        }
        out
    }
}

fn label(p: &ProcFacts) -> String {
    p.name.clone().unwrap_or_else(|| "unknown process".into())
}

impl EndpointManager {
    pub fn new(cfg: Value, engine: Box<dyn Engine>, sys: Arc<dyn EngineSys>, host: Arc<dyn Host>) -> Self {
        Self::with_options(cfg, engine, sys, host, None, 1.0, 15.0)
    }

    pub fn with_options(
        cfg: Value,
        engine: Box<dyn Engine>,
        sys: Arc<dyn EngineSys>,
        host: Arc<dyn Host>,
        toast: Option<Toast>,
        poll_s: f64,
        nudge_s: f64,
    ) -> Self {
        let st = State {
            phase: Phase::Idle,
            abort: Arc::new(Abort::default()),
            start_thread: None,
            spawn: None,
            log_path: None,
            model_id: None,
            adopted: false,
            loaded: None,
            last_pid: None,
        };
        Self {
            inner: Arc::new(Inner {
                sys,
                host,
                engine,
                cfg,
                toast,
                poll_s: poll_s.max(0.01),
                nudge_s: nudge_s.max(0.0),
                st: Mutex::new(st),
                probe: Mutex::new(ProbeCache::default()),
                probe_run: Mutex::new(()),
                next_toast: Mutex::new(None),
                last_toast: Mutex::new(None),
            }),
        }
    }

    pub fn engine(&self) -> &dyn Engine {
        self.inner.engine.as_ref()
    }

    /// cfg["port"] as Python's int(); the engine's default when missing or unusable.
    pub fn port(&self) -> u16 {
        let i = &self.inner;
        let n = match i.cfg.get("port") {
            None => None,
            Some(Value::Number(n)) => {
                n.as_i64().or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64))
            }
            Some(Value::String(s)) => crate::engines::py_int(s),
            Some(Value::Bool(b)) => Some(i64::from(*b)),
            _ => None,
        };
        match n {
            Some(n) if (1..=65535).contains(&n) => n as u16,
            // a number out of range is no port at all (Python would look at it and find nothing): never a guess
            Some(_) => 0,
            None => i.engine.default_port(),
        }
    }

    /// A timeout from the config, clamped to 0..1 day (an inf or a huge value must not overflow a deadline).
    fn timeout_cfg(&self, key: &str, dflt: f64) -> f64 {
        let v = match self.inner.cfg.get(key) {
            Some(Value::Number(n)) => n.as_f64().unwrap_or(dflt),
            Some(Value::String(s)) => crate::pyutil::py_float(s).unwrap_or(dflt),
            _ => dflt,
        };
        if v.is_nan() { dflt } else { v.clamp(0.0, 86_400.0) }
    }

    /// One-shot wording for the next stop's toast: (title, message); "{freed}" and "{model}" are filled in.
    pub fn set_next_toast(&self, title: &str, msg: &str) {
        *self.inner.next_toast.lock().unwrap() = Some((title.into(), msg.into()));
    }

    /// Drop the one-shot wording again (the stop it was meant for did not start).
    pub fn clear_next_toast(&self) {
        *self.inner.next_toast.lock().unwrap() = None;
    }

    pub fn last_toast(&self) -> Option<String> {
        self.inner.last_toast.lock().unwrap().clone()
    }

    // ------------------------------------------------------------------ public API
    /// 127.0.0.1:<port> accepts a TCP connection. No HTTP.
    pub fn is_running(&self) -> bool {
        self.inner.sys.port_open(self.port())
    }

    pub fn start_endpoint(
        &self,
        on_ready: Box<dyn FnOnce() + Send>,
        on_error: Box<dyn FnOnce(String) + Send>,
    ) -> bool {
        let mut st = self.inner.st.lock().unwrap();
        if matches!(st.phase, Phase::Starting | Phase::Stopping) {
            return false;
        }
        st.phase = Phase::Starting;
        st.abort = Arc::new(Abort::default());
        st.model_id = None;
        st.adopted = false;
        st.loaded = None;
        let me = self.clone();
        let abort = st.abort.clone();
        st.start_thread = Some(std::thread::spawn(move || me.start_worker(abort, on_ready, on_error)));
        true
    }

    pub fn stop_endpoint(&self, on_stopped: Box<dyn FnOnce(StopResult) + Send>, force: bool) -> bool {
        let mut st = self.inner.st.lock().unwrap();
        if st.phase == Phase::Stopping {
            return false;
        }
        let cancelling = st.phase == Phase::Starting;
        // our own spawn counts as running even when it does not listen: it holds memory, only a stop ends it
        if !cancelling && !self.is_running() && !self.spawn_alive(st.spawn) {
            return false;
        }
        if cancelling {
            st.abort.set();
        }
        st.phase = Phase::Stopping;
        let start_thread = st.start_thread.take();
        let me = self.clone();
        std::thread::spawn(move || me.stop_worker(on_stopped, force, cancelling, start_thread));
        true
    }

    pub fn status(&self) -> Status {
        let (phase, spawn, last_pid, model_id, adopted, log_path, loaded) = {
            let st = self.inner.st.lock().unwrap();
            (st.phase, st.spawn, st.last_pid, st.model_id.clone(), st.adopted, st.log_path.clone(), st.loaded)
        };
        if matches!(phase, Phase::Starting | Phase::Stopping) {
            return Status { state: phase, pid: spawn.map(|s| s.pid).or(last_pid), model_id, adopted, log_path, loaded };
        }
        let mut out = Status { state: Phase::Idle, pid: None, model_id: None, adopted: false, log_path, loaded: None };
        if !self.is_running() {
            return out;
        }
        self.identity_probe();
        let (confirmed, pid, model, ploaded) = {
            let p = self.inner.probe.lock().unwrap();
            let c = p.confirmed.is_some_and(|t| t.elapsed().as_secs_f64() <= PROBE_VALID_S);
            (c, p.pid, p.model.clone(), p.loaded)
        };
        if !confirmed {
            return out;
        }
        let ours = self.own_spawn_alive();
        out.state = Phase::Active;
        out.pid = pid;
        out.model_id = if ours && model_id.is_some() { model_id } else { model.or(model_id) };
        out.adopted = if ours { adopted } else { true };
        out.loaded = ploaded;
        out
    }

    /// True while the engine process this app started is alive - also when it does not answer on its port.
    pub fn own_spawn_alive(&self) -> bool {
        let sp = self.inner.st.lock().unwrap().spawn;
        self.spawn_alive(sp)
    }

    /// The engine process this app started (pid, create time) while the supervisor still holds it: none after a
    /// stop of ours (which forgets it) or before any start. Read-only.
    pub fn own_spawn(&self) -> Option<ProcessIdentity> {
        self.inner.st.lock().unwrap().spawn
    }

    /// Crash recovery: our own spawn has exited by itself (no stop of ours ran: a stop forgets the spawn) - its exit
    /// code; None while it runs, while a start or stop is under way, or when there is no spawn of ours. Read-only:
    /// the exit code comes from the child handle the spawn keeps.
    pub fn spawn_exit(&self) -> Option<i64> {
        let (phase, sp) = {
            let st = self.inner.st.lock().unwrap();
            (st.phase, st.spawn)
        };
        if phase != Phase::Idle {
            return None;
        }
        self.inner.sys.exit_code(&sp?)
    }

    fn spawn_alive(&self, sp: Option<ProcessIdentity>) -> bool {
        sp.is_some_and(|id| self.inner.sys.alive(&id))
    }

    /// The pids a stop would end right now (read-only, for measuring the engine's own CPU). Never fails.
    pub fn engine_pids(&self) -> HashSet<u32> {
        let Some(snap) = Snap::new(self.inner.sys.as_ref()) else { return HashSet::new() };
        match self.locate_root(&snap, false).0 {
            Some(root) => self.kill_targets(&snap, &root, false).iter().map(|p| p.pid).collect(),
            None => HashSet::new(),
        }
    }

    /// Pids the sweep must never offer (the detector's extra_hard_pids): the engine root's whole tree, its launcher
    /// and our own spawn's tree. Never fails.
    pub fn protected_pids(&self) -> HashSet<u32> {
        let Some(snap) = Snap::new(self.inner.sys.as_ref()) else { return HashSet::new() };
        let mut pids = HashSet::new();
        if let Some(root) = self.locate_root(&snap, false).0 {
            pids.extend(snap.tree_rows(&root).iter().map(|p| p.pid));
            if let Some(cmd) = self.launcher_cmd(&snap, &root) {
                pids.insert(cmd.pid);
            }
        }
        if let Some(row) = self.own_spawn_row(&snap) {
            pids.extend(snap.tree_rows(&row).iter().map(|p| p.pid));
        }
        pids
    }

    /// Physical RAM held by the running engine tree (sum of working sets), MB; None when no engine server is found.
    pub fn engine_memory_mb(&self) -> Option<f64> {
        let snap = Snap::new(self.inner.sys.as_ref())?;
        let root = self.locate_root(&snap, false).0?;
        Some(rss_mb(&snap.tree(&root)))
    }

    // ------------------------------------------------------------------ HTTP
    /// One request to the engine's port (loopback, the configured port). The engine's own headers only go to a
    /// port that identified itself.
    pub fn engine_http(&self, method: &str, path: &str, timeout: f64) -> HttpReply {
        self.http_id(method, path, timeout)
    }

    fn http(&self, method: &str, path: &str, timeout: f64) -> HttpReply {
        self.inner.sys.http(self.port(), method, path, timeout, &[])
    }

    fn http_id(&self, method: &str, path: &str, timeout: f64) -> HttpReply {
        let mut extra = self.inner.engine.request_headers(&self.inner.cfg);
        if !extra.is_empty() && !self.probe(PROBE_TIMEOUT_S).is_engine {
            extra.clear(); // verified from process facts while something else answers: the key stays home
        }
        if !extra.is_empty() && !self.inner.engine.probe_proves_identity() {
            // "a llama-server answers" is not "the user's own": the key goes only to our spawn or a verified root
            let ok = Snap::new(self.inner.sys.as_ref())
                .and_then(|s| self.locate_root(&s, false).0)
                .is_some_and(|r| self.verified_engine(&r, None, false));
            if !ok {
                extra.clear();
            }
        }
        self.inner.sys.http(self.port(), method, path, timeout, &extra)
    }

    fn probe(&self, timeout: f64) -> ServiceState {
        self.inner.engine.probe(&|m, p, t| self.http(m, p, t), timeout)
    }

    fn fetch_model_id(&self, state: &ServiceState) -> Option<String> {
        self.inner.engine.fetch_model_id(&|m, p, t| self.http_id(m, p, t), state).filter(|m| !m.is_empty())
    }

    fn unload(&self, force: bool) -> String {
        if !self.inner.engine.can_unload() {
            return UNLOAD_UNSUPPORTED.into();
        }
        self.inner.engine.unload(&|m, p, t| self.http_id(m, p, t), force).into()
    }

    fn engine_busy(&self) -> bool {
        self.inner.engine.is_busy(&|m, p, t| self.http_id(m, p, t)) == Some(true)
    }

    fn cfg_model_name(&self) -> String {
        if self.inner.engine.has_launcher_files() { cfg_str(&self.inner.cfg, "model_name") } else { String::new() }
    }

    // ------------------------------------------------------------------ process helpers
    /// STRICT process identity; anything unreadable = no.
    fn is_engine_proc(&self, p: &ProcFacts) -> bool {
        match (p.name.as_deref(), p.cmdline.as_deref()) {
            (Some(n), Some(c)) => self.inner.engine.is_server_process(Some(n), Some(c)),
            _ => false,
        }
    }

    fn topmost_engine(&self, snap: &Snap, p: ProcFacts) -> ProcFacts {
        let mut cur = p;
        for _ in 0..64 {
            match snap.parent(&cur) {
                Some(par) if self.is_engine_proc(&par) => cur = par,
                _ => break,
            }
        }
        cur
    }

    fn own_spawn_row(&self, snap: &Snap) -> Option<ProcFacts> {
        let sp = self.inner.st.lock().unwrap().spawn?;
        let full = snap.get(sp.pid)?;
        (full.create_time.is_some_and(|ct| (ct - sp.create_time).abs() <= crate::detector::CREATE_TIME_TOLERANCE))
            .then_some(full)
    }

    fn is_own_spawn(&self, p: &ProcFacts) -> bool {
        let sp = self.inner.st.lock().unwrap().spawn;
        sp.is_some_and(|sp| {
            sp.pid == p.pid
                && p.create_time.is_some_and(|ct| (ct - sp.create_time).abs() <= crate::detector::CREATE_TIME_TOLERANCE)
        })
    }

    /// The server above a listener the engine names as its server's helper (Engine::listener_helper): the nearest
    /// older ancestor that is a server process, at most 64 levels up. None for any other listener, or when no
    /// server is above it (then the listener stays foreign).
    fn helper_server(&self, snap: &Snap, p: &ProcFacts) -> Option<ProcFacts> {
        if !self.inner.engine.listener_helper(p, &self.inner.cfg, self.inner.host.as_ref()) {
            return None;
        }
        let mut cur = p.clone();
        for _ in 0..64 {
            let par = snap.parent(&cur)?;
            if self.is_engine_proc(&par) {
                return Some(par);
            }
            cur = par;
        }
        None
    }

    /// (top-most engine server process for our port, None) or (None, foreign-listener message).
    fn locate_root(&self, snap: &Snap, fallback: bool) -> (Option<ProcFacts>, Option<String>) {
        let port = self.port();
        if let Some(pids) = self.inner.sys.listener_pids(port).filter(|p| !p.is_empty()) {
            let mut first_foreign = None;
            let mut sorted = pids;
            sorted.sort_unstable();
            sorted.dedup();
            for pid in sorted {
                let Some(p) = snap.get(pid) else { continue };
                if self.is_engine_proc(&p) {
                    return (Some(self.topmost_engine(snap, p)), None);
                }
                if let Some(server) = self.helper_server(snap, &p) {
                    return (Some(self.topmost_engine(snap, server)), None);
                }
                first_foreign.get_or_insert(p);
            }
            if let Some(f) = first_foreign {
                return (None, Some(self.not_engine_msg(port, &f)));
            }
        }
        if !fallback {
            return (None, None);
        }
        if let Some(own) = self.own_spawn_row(snap) {
            if self.own_spawn_alive() {
                return (Some(own), None);
            }
        }
        let mut roots: HashMap<u32, ProcFacts> = HashMap::new();
        let mut pids: Vec<u32> = snap.rows.keys().copied().collect();
        pids.sort_unstable();
        for pid in pids {
            let Some(p) = snap.get(pid) else { continue };
            if !self.is_engine_proc(&p) {
                continue;
            }
            let cmd = p.cmdline.clone().unwrap_or_default();
            if self.inner.engine.claims_port(&cmd, port, &self.inner.cfg, self.inner.host.as_ref()) {
                let r = self.topmost_engine(snap, p);
                roots.insert(r.pid, r);
            }
        }
        let best = roots.into_values().min_by(|a, b| {
            a.create_time.unwrap_or(f64::INFINITY).total_cmp(&b.create_time.unwrap_or(f64::INFINITY))
        });
        (best, None)
    }

    fn whitelist(&self) -> HashSet<String> {
        cfg_list(&self.inner.cfg, "user_whitelist")
            .iter()
            .filter(|n| !crate::pyutil::py_strip(n).is_empty())
            .map(|n| norm_name(n))
            .collect()
    }

    /// The part of root's tree a stop may end: root, server processes, helpers the engine claims, and a conhost of
    /// a kept process. A user_whitelist name is spared (unless it is the server itself). The engine only answers
    /// yes or no about members of root's tree.
    fn kill_targets(&self, snap: &Snap, root: &ProcFacts, log_skips: bool) -> Vec<ProcFacts> {
        let tree = snap.tree(root);
        let wl = self.whitelist();
        let mut kept: HashSet<u32> = HashSet::from([root.pid]);
        let mut pending: Vec<&ProcFacts> = Vec::new();
        for p in &tree[1..] {
            if self.is_engine_proc(p) {
                kept.insert(p.pid);
                continue;
            }
            if wl.contains(&norm_name(p.name.as_deref().unwrap_or(""))) {
                if log_skips {
                    eprintln!("stop: leaving {} (pid {}) running - user_whitelist", label(p), p.pid);
                }
                continue;
            }
            if self.inner.engine.owns_child(p, &self.inner.cfg, self.inner.host.as_ref()) {
                kept.insert(p.pid);
                continue;
            }
            pending.push(p);
        }
        let mut changed = true;
        while changed && !pending.is_empty() {
            changed = false;
            pending.retain(|p| {
                let con = norm_name(p.name.as_deref().unwrap_or("")) == "conhost";
                if con && p.ppid.is_some_and(|pp| kept.contains(&pp)) {
                    kept.insert(p.pid);
                    changed = true;
                    return false;
                }
                true
            });
        }
        if log_skips {
            for p in &pending {
                eprintln!("stop: leaving {} (pid {}) running - not {}", label(p), p.pid, self.inner.engine.name());
            }
        }
        tree.into_iter().filter(|p| kept.contains(&p.pid)).collect()
    }

    /// Kill/unload-grade identity: our own spawn, OR proof from process facts, OR (for an engine whose answer is
    /// its own) the port's answer.
    fn verified_engine(&self, root: &ProcFacts, state: Option<&ServiceState>, probe: bool) -> bool {
        if self.is_own_spawn(root) {
            return true;
        }
        if self.inner.engine.verified_by_process(root, &self.inner.cfg, self.inner.host.as_ref()) {
            return true;
        }
        if !self.inner.engine.probe_proves_identity() {
            return false;
        }
        match state {
            Some(s) => s.is_engine,
            None if probe => self.probe(HEALTH_TIMEOUT_S).is_engine,
            None => false,
        }
    }

    fn not_engine_msg(&self, port: u16, p: &ProcFacts) -> String {
        format!("port {port} held by {} (pid {}), not {}", label(p), p.pid, self.inner.engine.name())
    }

    fn unverified_msg(&self, port: u16, p: &ProcFacts) -> String {
        format!("port {port} held by {} (pid {}), {}", label(p), p.pid, self.inner.engine.unverified_text())
    }

    /// root's direct, older parent when the engine names it as the launcher that ends with root.
    fn launcher_cmd(&self, snap: &Snap, root: &ProcFacts) -> Option<ProcFacts> {
        let par = snap.parent(root)?;
        self.inner
            .engine
            .launcher_process(root, &par, &self.inner.cfg, self.inner.host.as_ref())
            .then_some(par)
    }

    /// End the processes (root first). Only (pid, create time) pairs reach the kill.
    fn kill(&self, procs: &[ProcFacts]) -> (Vec<u32>, Vec<String>) {
        let mut ids = Vec::new();
        let mut errors = Vec::new();
        for p in procs {
            match p.create_time {
                Some(ct) => ids.push(ProcessIdentity { pid: p.pid, create_time: ct }),
                None => errors.push(format!("pid {}: no create time, not ended", p.pid)),
            }
        }
        let (killed, mut errs) = self.inner.sys.kill(&ids);
        errors.append(&mut errs);
        (killed, errors)
    }

    fn kill_own_spawn(&self) -> (Vec<u32>, Vec<String>, f64) {
        let Some(snap) = Snap::new(self.inner.sys.as_ref()) else {
            return (Vec::new(), vec!["the process table could not be read".into()], 0.0);
        };
        match self.own_spawn_row(&snap) {
            Some(row) => {
                let procs = self.kill_targets(&snap, &row, true);
                let mb = rss_mb(&procs);
                let (k, e) = self.kill(&procs);
                (k, e, mb)
            }
            None => (Vec::new(), Vec::new(), 0.0),
        }
    }

    fn wait_port_released(&self, timeout: f64) -> bool {
        let deadline = Instant::now() + Duration::from_secs_f64(timeout.max(0.0));
        loop {
            if !self.is_running() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            self.inner.sys.sleep(0.2);
        }
    }

    // ------------------------------------------------------------------ start
    fn start_worker(
        &self,
        abort: Arc<Abort>,
        on_ready: Box<dyn FnOnce() + Send>,
        on_error: Box<dyn FnOnce(String) + Send>,
    ) {
        let outcome = self.do_start(&abort);
        let suppressed = {
            let mut st = self.inner.st.lock().unwrap();
            let s = abort.is_set() || outcome.is_none();
            if !s {
                st.phase = Phase::Idle;
            }
            s
        };
        if suppressed {
            return;
        }
        match outcome {
            Some(Ok(())) => on_ready(),
            Some(Err(msg)) => on_error(msg),
            None => {}
        }
    }

    /// None = cancelled (no callback); Ok = ready; Err = the message for the user.
    pub(crate) fn do_start(&self, abort: &Abort) -> Option<Result<(), String>> {
        let name = self.inner.engine.name();
        let sp = self.inner.st.lock().unwrap().spawn;
        if let Some(sp) = sp.filter(|s| self.inner.sys.alive(s)) {
            if !self.is_running() {
                return Some(Err(format!(
                    "{name} started earlier (pid {}) is still running but not answering on port {} · turn it off \
                     first",
                    sp.pid,
                    self.port()
                )));
            }
        }
        if self.is_running() {
            return self.adopt(abort);
        }
        let plan = match self.inner.engine.plan_launch(&self.inner.cfg, self.inner.host.as_ref()) {
            Ok(p) => p,
            Err(LaunchError(e)) => return Some(Err(e)),
        };
        let program = plan.cmd.first().cloned().unwrap_or_default();
        let plan = match self.inner.engine.before_launch(&self.inner.cfg, plan, self.inner.host.as_ref()) {
            Ok(p) => p,
            Err(LaunchError(e)) => return Some(Err(e)),
        };
        if plan.cmd.first() != Some(&program) {
            return Some(Err("the engine changed the program to start".into()));
        }
        let cmd = plan.cmd;
        let first = cmd.first().map(String::as_str).unwrap_or("");
        // whatever the engine planned: only an existing .exe, given by its full path, reaches CreateProcess
        if first.is_empty()
            || !crate::pyutil::py_strip(first).to_lowercase().ends_with(".exe")
            || !crate::ntpath::isabs(first)
            || !self.inner.host.is_file(first)
        {
            let shown = if first.is_empty() { "(empty)" } else { first };
            return Some(Err(format!("launch command is not an existing .exe: {shown}")));
        }
        let log_path = match self.inner.sys.new_log(self.inner.engine.log_prefix()) {
            Ok(p) => p,
            Err(e) => return Some(Err(format!("cannot create the {name} log: {e}"))),
        };
        let mut env = child_env(&self.inner.sys.env());
        for (k, v) in plan.env {
            env.retain(|(ek, _)| !ek.eq_ignore_ascii_case(&k));
            env.push((k, v));
        }
        let id = {
            let mut st = self.inner.st.lock().unwrap();
            if abort.is_set() {
                return None;
            }
            match self.inner.sys.spawn(&cmd, &plan.cwd, &env, &log_path) {
                Ok(id) => {
                    st.spawn = Some(id);
                    st.log_path = Some(log_path.clone());
                    st.last_pid = Some(id.pid);
                    id
                }
                Err(e) => return Some(Err(format!("failed to launch {name}: {e}"))),
            }
        };
        self.inner.sys.prune_logs(self.inner.engine.log_prefix(), &log_path);

        let timeout = self.timeout_cfg("ready_timeout_s", 180.0);
        let deadline = Instant::now() + Duration::from_secs_f64(timeout.max(0.0));
        let mut unloaded_since: Option<Instant> = None;
        let mut nudged = false;
        loop {
            if abort.is_set() {
                return None;
            }
            if let Some(rc) = self.inner.sys.exit_code(&id) {
                return Some(Err(format!("{name} exited (code {rc}) — see {log_path}")));
            }
            let h = self.probe(HEALTH_TIMEOUT_S);
            if h.is_engine {
                let loaded = h.loaded == Some(true);
                self.inner.st.lock().unwrap().loaded = Some(loaded);
                if loaded {
                    let model = self.fetch_model_id(&h);
                    let cfg_name = self.cfg_model_name();
                    let mid = model.or_else(|| (!cfg_name.is_empty()).then_some(cfg_name));
                    {
                        let mut st = self.inner.st.lock().unwrap();
                        st.model_id = mid.clone();
                        st.adopted = false;
                    }
                    self.prime_probe(mid);
                    return Some(Ok(()));
                }
                let now = Instant::now();
                match unloaded_since {
                    None => unloaded_since = Some(now),
                    Some(t)
                        if !nudged
                            && (now - t).as_secs_f64() > self.inner.nudge_s
                            && self.inner.engine.can_nudge_load() =>
                    {
                        nudged = true;
                        let _ = self.inner.engine.nudge_load(&|m, p, t| self.http_id(m, p, t));
                    }
                    _ => {}
                }
            }
            if Instant::now() >= deadline {
                if abort.is_set() {
                    return None;
                }
                let (killed, errs, _) = self.kill_own_spawn();
                eprintln!("ready timeout: killed {killed:?} {errs:?}");
                return Some(Err(format!("{name} not ready after {timeout} s — see {log_path}")));
            }
            abort.wait(self.inner.poll_s);
        }
    }

    pub(crate) fn adopt(&self, abort: &Abort) -> Option<Result<(), String>> {
        let port = self.port();
        let name = self.inner.engine.name();
        let timeout = self.timeout_cfg("ready_timeout_s", 180.0);
        let deadline = Instant::now() + Duration::from_secs_f64(timeout.max(0.0));
        let ours = {
            let sp = self.inner.st.lock().unwrap().spawn;
            let ours = self.spawn_alive(sp); // the port is our own earlier spawn's: it stays ours
            if !ours {
                self.inner.st.lock().unwrap().spawn = None;
            }
            ours
        };
        loop {
            if abort.is_set() {
                return None;
            }
            if !self.is_running() {
                return Some(Err(format!("port {port} stopped listening while waiting for {name}")));
            }
            let h = self.probe(HEALTH_TIMEOUT_S);
            let mut health_engine = h.is_engine;
            let (root, foreign) = match Snap::new(self.inner.sys.as_ref()) {
                Some(snap) => self.locate_root(&snap, false),
                None => (None, None),
            };
            if health_engine && !self.inner.engine.probe_proves_identity() {
                // llama.cpp: the answer says "a llama-server", not "the configured one": another app's bundled
                // server is never adopted (nor sent the API key by the model lookup below)
                match &root {
                    Some(r) if !self.verified_engine(r, Some(&h), false) => {
                        return Some(Err(self.unverified_msg(port, r)));
                    }
                    None => health_engine = false, // unproven: wait for the listener to be found
                    _ => {}
                }
            }
            if let Some(f) = foreign.filter(|_| !health_engine) {
                return Some(Err(f));
            }
            if let Some(r) = &root {
                if h.answered && !health_engine && !self.verified_engine(r, Some(&h), false) {
                    return Some(Err(self.not_engine_msg(port, r)));
                }
                self.inner.st.lock().unwrap().last_pid = Some(r.pid);
            }
            if health_engine {
                let loaded = h.loaded == Some(true);
                self.inner.st.lock().unwrap().loaded = Some(loaded);
                if loaded {
                    let model = self.fetch_model_id(&h);
                    {
                        let mut st = self.inner.st.lock().unwrap();
                        st.model_id = model.clone();
                        st.adopted = !ours;
                    }
                    self.prime_probe(model);
                    return Some(Ok(()));
                }
            }
            if Instant::now() >= deadline {
                return Some(Err(format!(
                    "{name} already running on port {port} but not ready after {timeout} s (left running)"
                )));
            }
            abort.wait(self.inner.poll_s);
        }
    }

    // ------------------------------------------------------------------ stop
    fn stop_worker(
        &self,
        cb: Box<dyn FnOnce(StopResult) + Send>,
        force: bool,
        cancelling: bool,
        start_thread: Option<JoinHandle<()>>,
    ) {
        let mut result = StopResult::new(cancelling);
        if cancelling {
            self.do_cancel(&mut result, start_thread);
        } else {
            self.do_stop(&mut result, force);
        }
        result.released = result.port_released;
        self.inner.st.lock().unwrap().phase = Phase::Idle;
        eprintln!("stop result: {result:?}");
        cb(result);
    }

    fn forget_run(&self) {
        let mut st = self.inner.st.lock().unwrap();
        st.spawn = None;
        st.model_id = None;
        st.adopted = false;
        st.loaded = None;
    }

    fn do_cancel(&self, result: &mut StopResult, start_thread: Option<JoinHandle<()>>) {
        if let Some(t) = start_thread {
            // the start worker sees the abort within one poll (or one probe timeout)
            let _ = t.join();
        }
        let mut errors = Vec::new();
        if self.own_spawn_alive() {
            let (killed, errs, mb) = self.kill_own_spawn();
            result.ram_freed_mb = mb;
            result.killed_pids = killed;
            errors = errs;
            result.port_released = self.wait_port_released(self.timeout_cfg("stop_timeout_s", 20.0));
        } else {
            // nothing of ours alive: a server that ran before the start is left as it was
            result.port_released = !self.is_running();
        }
        self.forget_run();
        result.ok = errors.is_empty();
        result.error = (!errors.is_empty()).then(|| errors.join("; "));
    }

    pub(crate) fn do_stop(&self, result: &mut StopResult, force: bool) {
        let name = self.inner.engine.name();
        let port = self.port();
        let Some(snap) = Snap::new(self.inner.sys.as_ref()) else {
            result.error = Some("the process table could not be read; nothing was stopped".into());
            return;
        };
        let (root, foreign) = self.locate_root(&snap, true);
        let unverified = root.as_ref().is_some_and(|r| !self.verified_engine(r, None, true));
        if (foreign.is_some() || unverified) && self.own_spawn_alive() {
            // the server THIS app started is hung while another program holds the port: end ours only
            let (killed, errs, _) = self.kill_own_spawn();
            result.killed_pids = killed;
            result.unload = "unavailable".into();
            result.port_released = !self.is_running();
            result.ok = errs.is_empty();
            result.error = (!errs.is_empty()).then(|| errs.join("; "));
            eprintln!("stopped this app's own hung {name}; port {port} is held by another program");
            return;
        }
        if let Some(f) = foreign {
            result.error = Some(f);
            return;
        }
        if let Some(r) = root.as_ref().filter(|_| unverified) {
            // a look-alike: never unload or end it
            result.error = Some(self.unverified_msg(port, r));
            result.port_released = !self.is_running();
            return;
        }
        // measure BEFORE the unload: the unload itself releases the model
        let pre_unload_mb = root.as_ref().map_or(0.0, |r| rss_mb(&self.kill_targets(&snap, r, false)));
        let avail_before = self.inner.sys.avail_mb();
        if root.is_none() && !(self.inner.engine.probe_proves_identity() && self.probe(HEALTH_TIMEOUT_S).is_engine) {
            // no process found: only talk to a port whose own answer says it IS the engine
            result.unload = "unavailable".into();
            result.port_released = !self.is_running();
            result.ok = result.port_released;
            if !result.ok {
                result.error = Some(format!("could not identify a {name} server on port {port}"));
            }
            return;
        }
        result.unload = self.unload(force);
        if result.unload == UNLOAD_UNSUPPORTED && !force && self.engine_busy() {
            result.unload = UNLOAD_BUSY.into();
        }
        if result.unload == UNLOAD_BUSY && !force {
            result.error = Some("busy".into());
            return;
        }
        let stop_timeout = self.timeout_cfg("stop_timeout_s", 20.0);
        let mut errors: Vec<String> = Vec::new();
        match &root {
            Some(r) => {
                let mut procs = self.kill_targets(&snap, r, true);
                result.ram_freed_mb = pre_unload_mb.max(rss_mb(&procs));
                if let Some(cmd) = self.launcher_cmd(&snap, r) {
                    procs.push(cmd);
                }
                let (killed, errs) = self.kill(&procs);
                result.killed_pids = killed;
                errors = errs;
            }
            None => errors.push(format!("could not locate the {name} process for port {port}")),
        }
        let released = self.wait_port_released(stop_timeout);
        result.port_released = released;
        if released {
            if let Some(before) = avail_before {
                // much of the model's memory is not charged to the server's own working set: count the system-wide
                // change as well
                self.inner.sys.sleep(1.0);
                if let Some(after) = self.inner.sys.avail_mb() {
                    result.ram_freed_mb = crate::pyutil::py_round(result.ram_freed_mb.max(after - before), 1);
                }
            }
        }
        let model = {
            let st = self.inner.st.lock().unwrap();
            st.model_id.clone()
        }
        .or_else(|| self.inner.probe.lock().unwrap().model.clone())
        .or_else(|| Some(self.cfg_model_name()).filter(|m| !m.is_empty()))
        .unwrap_or_else(|| "model".into());
        self.forget_run();
        {
            let mut p = self.inner.probe.lock().unwrap();
            p.confirmed = None;
            p.at = None;
        }
        if released {
            result.ok = true;
            result.error = None;
            if !errors.is_empty() {
                eprintln!("stop: port released but: {}", errors.join("; "));
            }
            let note = self.inner.next_toast.lock().unwrap().take();
            self.show_toast(&model, note, result.ram_freed_mb);
        } else {
            result.ok = false;
            errors.push(format!("port {port} still in use after {stop_timeout} s"));
            result.error = Some(errors.join("; "));
        }
    }

    fn show_toast(&self, model: &str, note: Option<(String, String)>, freed_mb: f64) {
        let Some(toast) = self.inner.toast.as_ref() else { return };
        let name = self.inner.engine.name();
        let mut title = format!("{name} stopped");
        let mut msg = format!("{name} stopped: {model} unloaded and memory freed.");
        if let Some((t, m)) = note {
            let freed = if freed_mb > 0.0 { format!("{:.1} GB", freed_mb / 1024.0) } else { "its memory".into() };
            title = t;
            msg = m.replace("{freed}", &freed).replace("{model}", model);
        }
        if toast(&title, &msg) {
            *self.inner.last_toast.lock().unwrap() = Some(msg);
        }
    }

    // ------------------------------------------------------------------ status probe
    fn prime_probe(&self, model: Option<String>) {
        let root = Snap::new(self.inner.sys.as_ref()).and_then(|s| self.locate_root(&s, false).0);
        let now = Instant::now();
        let mut p = self.inner.probe.lock().unwrap();
        p.confirmed = Some(now);
        p.at = Some(now);
        p.loaded = Some(true);
        if let Some(r) = root {
            p.pid = Some(r.pid);
        }
        if model.is_some() {
            p.model = model;
        }
    }

    fn identity_probe(&self) {
        let _one = self.inner.probe_run.lock().unwrap();
        {
            let mut p = self.inner.probe.lock().unwrap();
            if p.at.is_some_and(|t| t.elapsed().as_secs_f64() < PROBE_MIN_INTERVAL_S) {
                return;
            }
            p.at = Some(Instant::now());
        }
        let h = self.probe(PROBE_TIMEOUT_S);
        let root = Snap::new(self.inner.sys.as_ref()).and_then(|s| self.locate_root(&s, false).0);
        let engine = h.is_engine || root.as_ref().is_some_and(|r| self.verified_engine(r, Some(&h), false));
        let mut p = self.inner.probe.lock().unwrap();
        if engine {
            p.confirmed = Some(Instant::now());
            p.pid = root.map(|r| r.pid);
            p.model = h.model.clone().filter(|m| !m.is_empty());
            p.loaded = if h.answered { Some(h.loaded == Some(true)) } else { None };
        } else {
            p.confirmed = None;
        }
    }
}

fn rss_mb(procs: &[ProcFacts]) -> f64 {
    crate::pyutil::py_round(procs.iter().map(|p| p.rss).sum::<u64>() as f64 / (1024.0 * 1024.0), 1)
}

#[cfg(test)]
mod tests;
