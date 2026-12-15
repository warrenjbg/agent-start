//! The watcher threads (game_watch.GameWatcher / ResumeWatcher's threads in Python): "game-watch" runs the game
//! check and the memory check over ONE process snapshot per pass; "resume-watch" watches for the game / app a stop
//! was made for to close. Both observe only: they read the process table (and exe paths / command lines with query
//! rights) and post what they found to the window's channel. Neither runs a pass while disarmed.

use std::collections::HashMap;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_start_core::game_watch::{GameStart, GameWatcher, WProc};
use agent_start_core::mem_watch::{MemEnv, MemReport, MemWatcher};
use agent_start_core::resume_watch::{self, ResumeTarget, ResumeWatcher, RunOpts};
use agent_start_core::server_manager::EndpointManager;
use agent_start_core::watch_controller::{Src, WatcherPort};
use agent_start_system::scan::{self, WatchSnapshot};
use agent_start_system::{Memory, WinHost, WinMemory};

/// What the watcher threads report to the window.
pub enum WatchEv {
    Game(GameStart),
    Mem(MemReport),
    Closed(ResumeTarget, f64),
}

pub fn wall_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

struct GameCore {
    games: GameWatcher,
    mem: MemWatcher,
    stop: bool,
}

struct ResumeCore {
    resume: ResumeWatcher,
    stop: bool,
}

/// Handles to both threads (the controller's WatcherPort). Clone-free: the window owns one.
pub struct Watchers {
    game: Arc<(Mutex<GameCore>, Condvar)>,
    resume: Arc<(Mutex<ResumeCore>, Condvar)>,
    t0: Instant,
    exclude: LiveExclude,
}

fn strs(cfg: &serde_json::Value, key: &str) -> Vec<String> {
    match cfg.get(key) {
        Some(serde_json::Value::Array(a)) => {
            a.iter().filter_map(|v| v.as_str()).filter(|s| !s.trim().is_empty()).map(String::from).collect()
        }
        _ => Vec::new(),
    }
}

/// The not-a-game list as the app has it now, one per set of watchers. Python's watchers read the live config's
/// game_exclude on every pass, so a toast's "Not a game" or a Settings change applies at once; here the app sets it
/// when the list is saved (EngineCtl) and both watch threads read it each pass. None: the list they started with.
#[derive(Clone, Default)]
pub struct LiveExclude(Arc<Mutex<Option<Vec<String>>>>);

impl LiveExclude {
    /// The not-a-game list changed (written to config.json): the running watchers use it from their next pass.
    pub fn set(&self, list: Vec<String>) {
        if let Ok(mut l) = self.0.lock() {
            *l = Some(list);
        }
    }

    /// The list a pass uses: the live one, else the config the threads were started with.
    fn get(&self, cfg: &serde_json::Value) -> Vec<String> {
        self.0.lock().ok().and_then(|l| l.clone()).unwrap_or_else(|| strs(cfg, "game_exclude"))
    }
}

/// pid -> session from one snapshot: only processes in this app's session count.
fn session_filter(procs: &[WProc]) -> impl Fn(u32) -> bool + use<> {
    let me = std::process::id();
    let sessions: HashMap<u32, Option<u32>> = procs.iter().map(|p| (p.pid, p.session_id)).collect();
    let ours = sessions.get(&me).copied().flatten();
    move |pid| ours.is_some() && sessions.get(&pid).copied().flatten() == ours
}

impl Watchers {
    /// Start both threads (idle until armed). `mgr` supplies the engine's identity rule and protected pids.
    pub fn start(cfg: Arc<serde_json::Value>, mgr: EndpointManager, tx: Sender<WatchEv>, t0: Instant) -> Self {
        let game = Arc::new((
            Mutex::new(GameCore { games: GameWatcher::default(), mem: MemWatcher::default(), stop: false }),
            Condvar::new(),
        ));
        let resume =
            Arc::new((Mutex::new(ResumeCore { resume: ResumeWatcher::default(), stop: false }), Condvar::new()));
        let cwd = std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
        let system_root = std::env::var("SystemRoot").or_else(|_| std::env::var("windir")).unwrap_or_default();
        let exclude = LiveExclude::default();
        {
            let (game, cfg, tx, ex) = (game.clone(), cfg.clone(), tx.clone(), exclude.clone());
            let (cwd, system_root) = (cwd.clone(), system_root.clone());
            std::thread::Builder::new()
                .name("game-watch".into())
                .spawn(move || game_thread(&game, &cfg, &ex, &mgr, &tx, t0, &cwd, &system_root))
                .expect("game-watch thread");
        }
        {
            let (resume, ex) = (resume.clone(), exclude.clone());
            std::thread::Builder::new()
                .name("resume-watch".into())
                .spawn(move || resume_thread(&resume, &cfg, &ex, &tx, t0, &cwd, &system_root))
                .expect("resume-watch thread");
        }
        Self { game, resume, t0, exclude }
    }

    fn mono(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }

    #[cfg(test)]
    /// The same handles without any thread behind them (the tests' watchers): arming, the resume watch and its
    /// hand-over behave as in the app, but nothing reads the process table and nothing is ever reported.
    pub fn inert(t0: Instant) -> Self {
        let game = Arc::new((
            Mutex::new(GameCore { games: GameWatcher::default(), mem: MemWatcher::default(), stop: false }),
            Condvar::new(),
        ));
        let resume =
            Arc::new((Mutex::new(ResumeCore { resume: ResumeWatcher::default(), stop: false }), Condvar::new()));
        Self { game, resume, t0, exclude: LiveExclude::default() }
    }

    #[cfg(test)]
    /// A read-only view of these watchers' state (tests).
    pub fn probe(&self) -> WatchProbe {
        WatchProbe { game: self.game.clone(), resume: self.resume.clone() }
    }
}

#[cfg(test)]
/// What a set of watchers is doing: armed or not, the resume target and its generation, stopped or not.
pub struct WatchProbe {
    game: Arc<(Mutex<GameCore>, Condvar)>,
    resume: Arc<(Mutex<ResumeCore>, Condvar)>,
}

#[cfg(test)]
impl WatchProbe {
    pub fn games_armed(&self) -> bool {
        self.game.0.lock().unwrap().games.armed()
    }
    pub fn memory_armed(&self) -> bool {
        self.game.0.lock().unwrap().mem.armed()
    }
    /// (title, generation) of the closing watch, None when not watching
    pub fn resume(&self) -> Option<(String, u64)> {
        let c = self.resume.0.lock().unwrap();
        c.resume.target().map(|t| (t.title.clone(), c.resume.generation()))
    }
    /// the handles were dropped (the threads, if any, end)
    pub fn stopped(&self) -> bool {
        self.game.0.lock().unwrap().stop && self.resume.0.lock().unwrap().stop
    }
}

/// The resume watch's state, handed from one set of watcher threads to the next when the supervisor is rebuilt:
/// the same target with its original start time (both sets share one clock), or nothing if it was not watching.
pub struct ResumeHandle(Arc<(Mutex<ResumeCore>, Condvar)>);

impl ResumeHandle {
    pub fn take(&self) -> ResumeWatcher {
        let w = std::mem::take(&mut self.0.0.lock().unwrap().resume);
        self.0.1.notify_all();
        w
    }

    pub fn put(&self, w: ResumeWatcher) {
        self.0.0.lock().unwrap().resume = w;
        self.0.1.notify_all();
    }
}

impl Watchers {
    /// Where the app hands these watchers a newly saved not-a-game list.
    pub fn exclude_handle(&self) -> LiveExclude {
        self.exclude.clone()
    }

    pub fn resume_handle(&self) -> ResumeHandle {
        ResumeHandle(self.resume.clone())
    }
}

/// The engine's settings changed (a model or engine switch rebuilt the supervisor): both threads end at their next
/// wake-up instead of watching for an engine that is gone. Nothing they hold is acted on after this.
impl Drop for Watchers {
    fn drop(&mut self) {
        if let Ok(mut c) = self.game.0.lock() {
            c.stop = true;
        }
        self.game.1.notify_all();
        if let Ok(mut c) = self.resume.0.lock() {
            c.stop = true;
        }
        self.resume.1.notify_all();
    }
}

impl WatcherPort for Watchers {
    fn arm_games(&self, on: bool) {
        let mut c = self.game.0.lock().unwrap();
        if on {
            let co_on = c.mem.armed();
            c.games.arm(wall_now(), co_on);
        } else {
            c.games.disarm();
        }
        self.game.1.notify_all();
    }

    fn arm_memory(&self, on: bool) {
        let mut c = self.game.0.lock().unwrap();
        if on {
            c.mem.arm(None, wall_now());
            c.games.co_armed();
        } else {
            c.mem.disarm();
        }
        self.game.1.notify_all();
    }

    fn seen_running(&self, src: &Src) -> Option<bool> {
        let c = self.game.0.lock().unwrap();
        c.games.seen_running(src, self.mono(), None)
    }

    fn forget(&self, report: &MemReport) {
        self.game.0.lock().unwrap().mem.forget(report);
    }

    fn resume_watch(&self, target: ResumeTarget) {
        let mono = self.mono();
        self.resume.0.lock().unwrap().resume.watch(target, mono);
        self.resume.1.notify_all();
    }

    fn resume_cancel(&self) {
        self.resume.0.lock().unwrap().resume.cancel();
        self.resume.1.notify_all();
    }
}

#[allow(clippy::too_many_arguments)]
fn game_thread(
    core: &(Mutex<GameCore>, Condvar),
    cfg: &serde_json::Value,
    exclude: &LiveExclude,
    mgr: &EndpointManager,
    tx: &Sender<WatchEv>,
    t0: Instant,
    cwd: &str,
    system_root: &str,
) {
    let mut snap = WatchSnapshot::default();
    let (lock, cv) = core;
    let dirs = strs(cfg, "game_dirs");
    let host = WinHost;
    let rule = agent_start_core::engines::sweep_rule(mgr.engine(), cfg, &host);
    let protected = || Some(mgr.protected_pids());
    let read_cmdline = |pid: u32| scan::cmdline(pid);
    let avail = || WinMemory.status().map(|m| (m.avail_mb, m.total_mb));
    loop {
        // idle (no scanning) while neither check is armed
        let generation = {
            let mut c = lock.lock().unwrap();
            while !c.stop && !c.games.armed() && !c.mem.armed() {
                c = cv.wait(c).unwrap();
            }
            if c.stop {
                return;
            }
            c.games.generation()
        };
        let procs = snap.take();
        let excl = exclude.get(cfg); // read each pass: "Not a game" applies at once
        let mono = t0.elapsed().as_secs_f64();
        let session_ok = session_filter(procs.as_deref().unwrap_or(&[]));
        let env = MemEnv {
            cfg,
            self_pid: std::process::id(),
            system_root,
            cwd,
            engine_protects: Some(&rule),
            protected_pids: &protected,
            read_cmdline: &read_cmdline,
            avail: &avail,
            now_mono: mono,
        };
        let mut c = lock.lock().unwrap();
        if c.stop {
            return;
        }
        let GameCore { games, mem, .. } = &mut *c;
        let co = mem.armed().then_some((mem, &env));
        let out = games.tick(generation, procs.as_deref(), &dirs, &excl, wall_now(), mono, &session_ok, cwd, co);
        drop(procs);
        for g in out.games {
            let _ = tx.send(WatchEv::Game(g));
        }
        for r in out.reports {
            let _ = tx.send(WatchEv::Mem(r));
        }
        // wait for the next pass (an arm / disarm / stop wakes it early)
        let delay = Duration::from_secs_f64(out.delay_s.max(0.0));
        if !delay.is_zero() {
            let _unused = cv.wait_timeout(c, delay).unwrap();
        }
    }
}

fn resume_thread(
    core: &(Mutex<ResumeCore>, Condvar),
    cfg: &serde_json::Value,
    exclude: &LiveExclude,
    tx: &Sender<WatchEv>,
    t0: Instant,
    cwd: &str,
    system_root: &str,
) {
    let mut snap = WatchSnapshot::default();
    let (lock, cv) = core;
    let dirs = strs(cfg, "game_dirs");
    loop {
        let (generation, parents_wanted) = {
            let mut c = lock.lock().unwrap();
            while !c.stop && !c.resume.watching() {
                c = cv.wait(c).unwrap();
            }
            if c.stop {
                return;
            }
            (c.resume.generation(), c.resume.wants_parents(system_root))
        };
        let procs = snap.take();
        let excl = exclude.get(cfg);
        let session_ok = session_filter(procs.as_deref().unwrap_or(&[]));
        let parents = parents_wanted.then(|| resume_watch::parents_of(procs.as_deref().unwrap_or(&[])));
        let me = std::process::id();
        let o = RunOpts {
            game_exclude: &excl,
            session_ok: Some(&session_ok),
            self_pid: Some(me),
            parents: parents.as_ref(),
            system_root,
            cwd,
        };
        let mono = t0.elapsed().as_secs_f64();
        let mut c = lock.lock().unwrap();
        if c.stop {
            return;
        }
        let (closed, delay) =
            c.resume.tick(generation, procs.as_deref(), &dirs, cfg, resume_watch::INTERVAL_S, mono, &o);
        if let Some((target, secs)) = closed {
            let _ = tx.send(WatchEv::Closed(target, secs));
        }
        if delay > 0.0 {
            let _unused = cv.wait_timeout(c, Duration::from_secs_f64(delay)).unwrap();
        }
    }
}

#[cfg(test)]
mod live_exclude_tests {
    use super::*;

    /// A "Not a game" saved while the watchers run is what their next pass uses (Python reads the live config).
    #[test]
    fn the_watchers_read_the_saved_not_a_game_list_each_pass() {
        let cfg = serde_json::json!({"game_exclude": ["old.exe"]});
        let w = Watchers::inert(Instant::now());
        let live = w.exclude_handle();
        assert_eq!(live.get(&cfg), ["old.exe"], "nothing saved yet: the list they started with");
        w.exclude_handle().set(vec!["old.exe".into(), "Launcher.exe".into()]);
        assert_eq!(live.get(&cfg), ["old.exe", "Launcher.exe"], "the threads' handle sees the saved list");
    }
}
