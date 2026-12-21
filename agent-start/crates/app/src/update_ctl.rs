//! The window's side of the update check: runs core::update_controller's schedule on the UI thread, the check itself
//! (system::updater::check) on a worker thread, and hands the window its update line. Only an installed build checks
//! (Inno Setup's uninstaller next to the exe); a build run from the workspace never contacts GitHub.
//! The "Check for updates daily" switch and the last check time are state.json's "update_check" and
//! "update_checked_at" (the Python app's keys), so a restart does not check again before the day is over.
//! Settings > About's "Check for updates" asks at once and shows the answer there.
//!
//! Install (update_controller.py install() / _downloaded()): the update line's "Install" link or Settings' "Install"
//! button re-checks GitHub on a worker (this minute's URL and digest, and the same version the user clicked), then
//! downloads into %LOCALAPPDATA%\AgentStart\updates through system::updater::download (size, sha256 and, when the
//! build carries release keys, the signature are checked; anything else never installs), with progress and Cancel.
//! The installer is started only at a quiet moment (no start, stop or app sweep under way, no file dialog waiting):
//! the window's once-a-second tick tries again, as Python's RETRY_INSTALL_MS. Then: state.json "update_pending", the
//! single-instance mutex let go, system::updater::launch_installer (the Python arguments), and the app exits
//! EXIT_AFTER_LAUNCH_MS later; the engine keeps running. If the installer does not start, the mutex is taken back
//! and the error shown. Only an installed build installs; a workspace build never downloads or starts anything.
//! The next start (update_controller.first_tick / report_result): state.json's "update_pending" is compared with the
//! running version, "Updated to X" or "Update to X did not install" (only within a week) goes to the window's note,
//! and the entry is cleared; an installed build with the daily check on then removes old downloaded installers
//! (system::updater::cleanup_old: only AgentStart-Setup-<v>.exe not newer than this version and our .part files,
//! directly in the updates folder, never through a link), on a worker.
//! The first click asks first (update_controller.install's yes/no: the version, about how many MB, that the app
//! restarts and the engine keeps running): the update line shows the question with "Install" / "Not now" for a
//! minute; only "Install" there downloads. A new version found by the daily check gets one Windows toast, as in
//! Python (a result shown in Settings, where the user clicked, gets none).

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use agent_start_core::pyjson::PyValue;
use agent_start_core::text_util::short;
use agent_start_core::update_controller::{CheckNow, Schedule};
use agent_start_core::updater::{Policy, Status, UpdateInfo};
use agent_start_system::singleton::Instance;
use agent_start_system::updater::{self as sys_updater, DownloadOpts, LaunchOpts};

/// A failed update is reported on the next start only within a week (update_controller.PENDING_REPORT_S).
pub const PENDING_REPORT_S: f64 = 7.0 * 86400.0;
/// The installer started: exit this long after (update_controller.EXIT_AFTER_LAUNCH_MS).
pub const EXIT_AFTER_LAUNCH_MS: u64 = 400;
/// The download worker's progress messages: at most this often (and the last one).
const PROGRESS_EVERY_S: f64 = 0.25;

type CheckResult = (Status, Option<UpdateInfo>);

/// Where the schedule's changes are remembered (state.json; a recorder in the tests).
pub type SaveState = Box<dyn Fn(&str, PyValue)>;
/// The check itself (GitHub, on a worker thread; a recorder in the tests).
pub type Checker = Box<dyn Fn(Sender<CheckResult>, String) -> bool>;

/// What the download worker reports.
#[derive(Debug)]
pub enum DlEvent {
    Progress(u64, u64),
    /// the verified installer, its release and the folder it is in
    Done(PathBuf, UpdateInfo, PathBuf),
    /// failed or cancelled ("cancelled" exactly); with the release GitHub lists now when it is another version
    Failed(String, Option<UpdateInfo>),
}

/// The installer's arguments besides the file (update_controller._downloaded).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchArgs {
    /// /DIR=: the running exe's folder (an installed build)
    pub install_dir: Option<String>,
    /// /LOG=: <updates folder>\install.log
    pub log_path: String,
    /// /WAITPID=: this process
    pub wait_pid: u32,
}

/// Starts the download worker: (the version the user clicked, the Cancel flag, where to report). False: no worker.
pub type Download = Box<dyn Fn(String, Arc<AtomicBool>, Sender<DlEvent>) -> bool>;
/// Starts the installer: (installer, its sha256, the updates folder, the arguments).
pub type Launch = Box<dyn Fn(&Path, &str, &Path, &LaunchArgs) -> Result<(), String>>;

/// What the install path does outside this file (the real one: [`InstallHost::real`]; recorders in the tests).
pub struct InstallHost {
    pub download: Download,
    pub launch: Launch,
    pub release_singleton: Box<dyn Fn()>,
    pub acquire_singleton: Box<dyn Fn()>,
    /// end the app after this many ms (the engine keeps running)
    pub exit_later: Box<dyn Fn(u64)>,
    /// /DIR= for the installer
    pub install_dir: Option<String>,
    /// removes old downloaded installers for this version, on a worker (the next start, once)
    pub cleanup: Box<dyn Fn(String)>,
    /// a Windows toast (title, message): a new version the daily check found
    #[allow(clippy::type_complexity)]
    pub toast: Box<dyn Fn(&str, &str)>,
}

/// The install question waits this long for an answer, then goes (update_controller.install's box, on one line).
pub const ASK_FOR_S: u64 = 60;

/// The update line's / Settings' action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateAction {
    None,
    /// an offer that may be installed
    Install,
    /// a download runs (or waits for a quiet moment)
    Cancel,
    /// the install question is up: "Install" downloads, "Not now" drops it
    Confirm,
}

pub struct UpdateCtl {
    sched: Schedule,
    tx: Sender<CheckResult>,
    rx: Receiver<CheckResult>,
    t0: Instant,
    save: SaveState,
    checker: Checker,
    /// Settings' "Check for updates" answer, shown where the user clicked
    pub manual_text: String,
    host: InstallHost,
    dl_tx: Sender<DlEvent>,
    dl_rx: Receiver<DlEvent>,
    /// the running download's Cancel flag (Some from the click until it fails, is cancelled or the installer starts)
    stop: Option<Arc<AtomicBool>>,
    /// downloaded and verified: waiting for a quiet moment to start the installer
    ready: Option<(PathBuf, UpdateInfo, PathBuf)>,
    /// the install path's line (progress, failure, "Installing"); "" while none
    install_text: String,
    /// shared with the engine controller: set once the installer has started, so nothing turns the engine on or
    /// off in the moment before the app exits
    installing_flag: Rc<Cell<bool>>,
    /// state.json's "update_pending" as the start found it (reported and cleared by the first tick)
    pending: Option<PyValue>,
    first_tick_done: bool,
    /// the install question on the update line: (the version asked about, since when)
    asking: Option<(String, Instant)>,
    /// the previous run's update result for the window's note ("Updated to X"); taken by the window
    start_note: Option<String>,
}

/// An installed build: Inno Setup put its uninstaller next to the exe. Debug builds never count, and neither does a
/// run on a throwaway data folder (AGENT_START_HOME): it holds no single-instance mutex, so it must never check,
/// download or start an installer beside the user's real copy.
pub fn installed() -> bool {
    if cfg!(debug_assertions) || std::env::var_os("AGENT_START_HOME").is_some_and(|v| !v.is_empty()) {
        return false;
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("unins000.exe").is_file()))
        .unwrap_or(false)
}

fn epoch() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

pub const VERSION: &str = env!("AGENT_START_VERSION");

/// The real download: GitHub re-checked, then system::updater::download into %LOCALAPPDATA%\AgentStart\updates, on
/// a thread of its own.
fn github_download(expected: String, stop: Arc<AtomicBool>, tx: Sender<DlEvent>) -> bool {
    std::thread::Builder::new()
        .name("update-download".into())
        .spawn(move || {
            let ev = match sys_updater::default_download_dir() {
                Ok(dir) => download_job(&Policy::app(), VERSION, &expected, &dir, &stop, &tx),
                Err(e) => DlEvent::Failed(format!("download failed: {e}"), None),
            };
            let _ = tx.send(ev);
        })
        .is_ok()
}

/// The download worker (update_controller._download_update_worker): re-check GitHub (the URL and digest used are
/// this minute's), refuse anything but the version the user clicked, download and verify into `dir`.
pub fn download_job(
    policy: &Policy,
    current: &str,
    expected: &str,
    dir: &Path,
    stop: &AtomicBool,
    tx: &Sender<DlEvent>,
) -> DlEvent {
    let info = match sys_updater::check(policy, current, 8.0) {
        (Status::Unsigned, _) => {
            return DlEvent::Failed("The update's signature could not be verified - not installed".into(), None);
        }
        (Status::Newer, Some(info)) => info,
        (Status::Error, _) => return DlEvent::Failed("GitHub did not confirm the update".into(), None),
        _ => return DlEvent::Failed("no newer version".into(), None),
    };
    if info.version != expected {
        return DlEvent::Failed(format!("{} is out now - click again", info.version), Some(info));
    }
    let mut last: Option<Instant> = None;
    let mut progress = |n: u64, total: u64| {
        if last.is_none_or(|t| t.elapsed().as_secs_f64() > PROGRESS_EVERY_S) || n >= total {
            last = Some(Instant::now());
            let _ = tx.send(DlEvent::Progress(n, total));
        }
    };
    let opts = DownloadOpts {
        current,
        allowed_hosts: Some(policy.download_hosts()),
        stop: Some(stop),
        ..Default::default()
    };
    match sys_updater::download(policy, &info, dir, &mut progress, &opts) {
        Ok(path) => DlEvent::Done(path, info, dir.to_path_buf()),
        Err(e) => DlEvent::Failed(e.0, None),
    }
}

/// The real clean-up (updater.cleanup_old on a worker): %LOCALAPPDATA%\AgentStart\updates, our own files only.
fn cleanup_real(current: String) {
    let _ = std::thread::Builder::new().name("update-clean".into()).spawn(move || {
        if let Ok(dir) = sys_updater::default_download_dir() {
            let n = sys_updater::cleanup_old(&dir, &current);
            if n > 0 {
                eprintln!("removed {n} old update file(s)");
            }
        }
    });
}

/// The real installer start: system::updater::launch_installer (re-hash through a write-denying handle, argv only).
fn launch_real(path: &Path, sha256: &str, dir: &Path, a: &LaunchArgs) -> Result<(), String> {
    let opts = LaunchOpts {
        install_dir: a.install_dir.as_deref(),
        log_path: Some(&a.log_path),
        wait_pid: Some(a.wait_pid),
    };
    sys_updater::launch_installer(path, sha256, dir, &opts, &sys_updater::spawn_detached).map_err(|e| e.0)
}

impl InstallHost {
    /// The app's: GitHub, the real installer, the single-instance mutex in `singleton`, the event loop's end.
    pub fn real(singleton: Rc<RefCell<Option<Instance>>>) -> InstallHost {
        let (rel, acq) = (singleton.clone(), singleton);
        InstallHost {
            download: Box::new(github_download),
            launch: Box::new(launch_real),
            release_singleton: Box::new(move || {
                if let Some(i) = rel.borrow_mut().as_mut() {
                    i.release_singleton();
                }
            }),
            acquire_singleton: Box::new(move || {
                if let Some(i) = acq.borrow_mut().as_mut() {
                    i.acquire_singleton();
                }
            }),
            exit_later: Box::new(|ms| {
                slint::Timer::single_shot(std::time::Duration::from_millis(ms), || {
                    let _ = slint::quit_event_loop();
                });
            }),
            install_dir: std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.to_string_lossy().into_owned())),
            cleanup: Box::new(cleanup_real),
            toast: Box::new(|title, msg| {
                agent_start_system::toasts::show(title, msg, "Agent Start", "", &[], "");
            }),
        }
    }
}

/// The real check: system::updater on a thread of its own.
fn github_check(tx: Sender<CheckResult>, version: String) -> bool {
    std::thread::Builder::new()
        .name("update-check".into())
        .spawn(move || {
            let _ = tx.send(agent_start_system::updater::check(&Policy::app(), &version, 8.0));
        })
        .is_ok()
}

impl UpdateCtl {
    /// The schedule as state.json left it; its changes go back there.
    /// `installing`: the engine controller's flag, set once the installer has started.
    pub fn new(singleton: Rc<RefCell<Option<Instance>>>, installing: Rc<Cell<bool>>) -> UpdateCtl {
        let path = agent_start_system::engine_sys::data_dir().join("state.json");
        let state = agent_start_core::config_store::load_state(&path);
        let save: SaveState = Box::new(move |k, v| {
            let _ = agent_start_core::config_store::save_state(&path, &[(k, v)]);
        });
        let mut u = Self::with(&state, installed(), save, Box::new(github_check), InstallHost::real(singleton));
        u.installing_flag = installing;
        u
    }

    pub fn with(state: &PyValue, available: bool, save: SaveState, checker: Checker, host: InstallHost) -> UpdateCtl {
        let daily = state.get("update_check") != Some(&PyValue::Bool(false));
        let checked_at = match state.get("update_checked_at") {
            Some(PyValue::Int(s)) => s.parse::<f64>().ok(),
            Some(PyValue::Float(f)) => Some(*f),
            _ => None,
        };
        let (tx, rx) = mpsc::channel();
        let (dl_tx, dl_rx) = mpsc::channel();
        UpdateCtl {
            sched: Schedule::new(VERSION, available, daily, checked_at),
            tx,
            rx,
            t0: Instant::now(),
            save,
            checker,
            manual_text: String::new(),
            host,
            dl_tx,
            dl_rx,
            stop: None,
            ready: None,
            install_text: String::new(),
            installing_flag: Rc::default(),
            pending: state.get("update_pending").cloned(),
            first_tick_done: false,
            asking: None,
            start_note: None,
        }
    }

    fn mono(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }

    fn start(&mut self) {
        if !(self.checker)(self.tx.clone(), self.sched.version.clone()) {
            let mono = self.mono();
            let _ = self.sched.on_checked(Status::Error, None, mono, epoch(), true);
            self.manual_text = "The check could not start · try again later".into();
        }
    }

    /// Called from the window's once-a-second refresh: takes a finished check's result, starts a due one, takes the
    /// download's progress, starts a downloaded installer when `quiet` (no start, stop or sweep under way, no
    /// dialog waiting for an answer; else the next tick tries again), and returns the update line ("" for none).
    pub fn tick(&mut self, quiet: bool) -> String {
        if !std::mem::replace(&mut self.first_tick_done, true) {
            // the first tick (update_controller.first_tick): the previous run's update, then old installers
            self.report_result(epoch());
            if !self.sched.no_check() {
                (self.host.cleanup)(self.sched.version.clone());
            }
        }
        let mono = self.mono();
        while let Ok((status, info)) = self.rx.try_recv() {
            let out = self.sched.on_checked(status, info, mono, epoch(), true);
            if self.stop.is_none() && self.ready.is_none() && !self.sched.installing {
                // a new answer: an old "Update failed…" / "Update waits until…" / "cancelled" line is stale
                self.install_text.clear();
            }
            if let Some(at) = out.save_checked_at {
                (self.save)("update_checked_at", PyValue::Float(at));
            }
            if let Some((status, version)) = out.manual_result {
                self.manual_text = manual_text(status, version.as_deref());
            }
            if let Some((title, msg)) = out.toast {
                (self.host.toast)(&title, &msg); // the daily check's news (a manual result is shown in Settings)
            }
        }
        if self.sched.maybe_check(mono, epoch()) {
            self.start();
        }
        while let Ok(ev) = self.dl_rx.try_recv() {
            self.on_download(ev);
        }
        if quiet && self.ready.is_some() {
            self.launch();
        }
        let stale = self.asking.as_ref().is_some_and(|(v, at)| {
            at.elapsed().as_secs() >= ASK_FOR_S || self.sched.offer.as_ref().is_none_or(|o| o.version != *v)
        });
        if stale {
            self.decline(); // unanswered (or the offer changed): the question goes, nothing is downloaded
        }
        self.line()
    }

    /// The update line: the install path's text, else the offer (or the refused release), else "".
    pub fn line(&self) -> String {
        if !self.install_text.is_empty() {
            return self.install_text.clone();
        }
        self.sched.note().unwrap_or_default()
    }

    /// The GitHub page of a release that was refused because its signature did not verify (open_unsigned_page):
    /// only a page of this app's own repository.
    pub fn unsigned_page(&self) -> Option<String> {
        let page = &self.sched.unsigned.as_ref()?.page_url;
        page.starts_with(&release_prefix()).then(|| page.clone())
    }

    /// Settings > About's text: the install path's, else the "Check for updates" answer.
    pub fn about_text(&self) -> String {
        if self.install_text.is_empty() { self.manual_text.clone() } else { self.install_text.clone() }
    }

    /// What the update line's link and Settings' button do now.
    pub fn action(&self) -> UpdateAction {
        if self.sched.installing {
            UpdateAction::None
        } else if self.asking.is_some() {
            UpdateAction::Confirm
        } else if self.stop.is_some() {
            UpdateAction::Cancel
        } else if self.sched.available && !self.sched.updating && self.sched.offer.is_some() {
            UpdateAction::Install
        } else {
            UpdateAction::None
        }
    }

    /// The first click on Install (update_controller.install's question): the update line asks, with the version,
    /// about how many MB, that the app restarts and that the engine keeps running. Nothing is downloaded yet.
    pub fn ask(&mut self, engine_busy: bool, engine_running: Option<&str>, engine: &str) {
        if !self.sched.available || self.sched.updating || self.sched.installing || self.stop.is_some() {
            return;
        }
        let Some(info) = self.sched.offer.clone() else { return };
        if engine_busy {
            self.install_text = format!("Update waits until {engine} has started or stopped");
            return;
        }
        let mb = (info.size as f64 / 1e6).round();
        let keeps = engine_running.map(|e| format!("; {e} keeps running")).unwrap_or_default();
        self.install_text = format!("Install v{} ({mb:.0} MB)? The app restarts{keeps}", info.version);
        self.asking = Some((info.version, Instant::now()));
    }

    /// "Not now" (or no answer): the question goes.
    pub fn decline(&mut self) {
        if self.asking.take().is_some() {
            self.install_text.clear();
        }
    }

    /// "Install" on the question: the download starts (install()), for the version asked about only.
    pub fn confirm(&mut self, engine_busy: bool, engine: &str) {
        let Some((v, at)) = self.asking.take() else { return };
        self.install_text.clear();
        if at.elapsed().as_secs() < ASK_FOR_S && self.sched.offer.as_ref().is_some_and(|o| o.version == v) {
            self.install(engine_busy, engine);
        }
    }

    /// Install the offered release (update_controller.install, after the user's click): re-check GitHub, download
    /// and verify on a worker. `engine_busy`: the engine starts or stops (or an app sweep runs); then nothing starts
    /// and the line says to wait. Never in a workspace build.
    pub fn install(&mut self, engine_busy: bool, engine: &str) {
        if !self.sched.available {
            return; // a build run from the workspace never downloads or starts an installer
        }
        let Some(info) = self.sched.offer.clone() else { return };
        if self.sched.updating || self.sched.installing || self.stop.is_some() {
            return;
        }
        if engine_busy {
            self.install_text = format!("Update waits until {engine} has started or stopped");
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        if !(self.host.download)(info.version.clone(), stop.clone(), self.dl_tx.clone()) {
            self.install_text = "Update failed · the download could not start".into();
            return;
        }
        self.sched.updating = true;
        self.stop = Some(stop);
        self.install_text = format!("Downloading update {}…", info.version);
    }

    /// Cancel: a running download stops (its .part is removed); a downloaded installer waiting for a quiet moment
    /// is not started.
    pub fn cancel(&mut self) {
        if let Some(s) = &self.stop {
            s.store(true, Ordering::SeqCst);
        }
        if self.ready.take().is_some() {
            self.stop = None;
            self.sched.updating = false;
            self.install_text = "Update cancelled".into();
        }
    }

    fn on_download(&mut self, ev: DlEvent) {
        match ev {
            DlEvent::Progress(done, total) => {
                if self.sched.updating && self.ready.is_none() && total > 0 {
                    self.install_text = format!("Downloading update · {:.0}%", 100.0 * done as f64 / total as f64);
                }
            }
            DlEvent::Failed(err, newer) => {
                self.stop = None;
                self.sched.updating = false;
                if let Some(i) = newer {
                    self.sched.offer = Some(i); // another version than the one clicked: offer that one
                }
                self.install_text = if err == "cancelled" {
                    "Update cancelled".into()
                } else {
                    format!("Update failed · {}", short(&err, 40))
                };
            }
            DlEvent::Done(path, info, dir) => {
                if self.stop.as_ref().is_some_and(|s| s.load(Ordering::SeqCst)) {
                    // cancelled after the last byte: never started
                    self.stop = None;
                    self.sched.updating = false;
                    self.install_text = "Update cancelled".into();
                    return;
                }
                self.ready = Some((path, info, dir));
            }
        }
    }

    /// The installer, at a quiet moment (update_controller._downloaded): update_pending saved, the mutex let go,
    /// the installer started; exit soon after. If it did not start: the mutex taken back, the pending entry cleared.
    fn launch(&mut self) {
        let Some((path, info, dir)) = self.ready.take() else { return };
        let log_path = dir.join("install.log").to_string_lossy().into_owned();
        let pending = PyValue::Dict(vec![
            ("version".into(), PyValue::Str(info.version.clone())),
            ("from".into(), PyValue::Str(self.sched.version.clone())),
            ("at".into(), PyValue::Float(epoch())),
            ("log".into(), PyValue::Str(log_path.clone())),
        ]);
        (self.save)("update_pending", pending);
        (self.host.release_singleton)(); // the installer's AppMutex check must not see us; it waits for our pid
        let args = LaunchArgs { install_dir: self.host.install_dir.clone(), log_path, wait_pid: std::process::id() };
        self.stop = None;
        match (self.host.launch)(&path, &info.sha256, &dir, &args) {
            Err(e) => {
                self.sched.updating = false;
                (self.host.acquire_singleton)(); // we keep running: be the single instance again
                (self.save)("update_pending", PyValue::Null);
                self.install_text = format!("Update failed · {}", short(&e, 40));
            }
            Ok(()) => {
                self.sched.installing = true;
                self.installing_flag.set(true); // no Turn on / off, no watcher action until the exit
                self.install_text = "Installing update · Agent Start restarts in a moment".into();
                (self.host.exit_later)(EXIT_AFTER_LAUNCH_MS); // the engine (if running) keeps running
            }
        }
    }

    /// Did the update the previous run started go in (update_controller.report_result)? The entry is cleared
    /// whatever it holds; a damaged one is cleared silently.
    fn report_result(&mut self, now: f64) {
        let Some(pend @ PyValue::Dict(_)) = self.pending.take() else { return };
        (self.save)("update_pending", PyValue::Null);
        let version = pend.get("version");
        if version == Some(&PyValue::Str(self.sched.version.clone())) {
            self.start_note = Some(format!("Updated to {}", self.sched.version));
        } else if now - pending_at(pend.get("at")) < PENDING_REPORT_S {
            let v = match version {
                Some(PyValue::Str(s)) => s.clone(),
                Some(v) => agent_start_core::pyjson::dumps_compact(v),
                None => "None".into(),
            };
            self.start_note = Some(format!("Update to {v} did not install · Details: updates\\install.log"));
        }
    }

    /// The previous run's update result, once, for the window's note.
    pub fn take_start_note(&mut self) -> Option<String> {
        self.start_note.take()
    }

    /// Settings > About > Check for updates: now, whatever the schedule says.
    pub fn check_now(&mut self) {
        match self.sched.check_now() {
            CheckNow::Started => {
                self.manual_text = "Checking…".into();
                self.start();
            }
            CheckNow::Joined => self.manual_text = "Checking…".into(),
            CheckNow::Busy => self.manual_text = "An update is being installed".into(),
            CheckNow::Unavailable => self.manual_text = "Only the installed app checks for updates".into(),
        }
    }

    /// The "Check for updates daily" switch (saved at once; on looks again now when a check is due).
    pub fn set_daily(&mut self, on: bool) {
        (self.save)("update_check", PyValue::Bool(on));
        if !on && self.stop.is_none() && !self.sched.installing {
            self.install_text.clear(); // the offer is withdrawn: so is an old failure line about it
        }
        let mono = self.mono();
        if self.sched.set_daily(on, mono, epoch()) {
            self.start();
        }
    }

    /// The offered version (None while none, or while one installs).
    pub fn offer_version(&self) -> Option<String> {
        self.sched.offer_version().map(str::to_string)
    }

    pub fn daily(&self) -> bool {
        self.sched.daily
    }

    pub fn available(&self) -> bool {
        self.sched.available
    }

    pub fn checking(&self) -> bool {
        self.sched.checking
    }
}

/// "update_pending"'s "at" as update_controller._number reads it: a number, else 0 (a damaged entry never raises).
fn pending_at(v: Option<&PyValue>) -> f64 {
    match v {
        Some(PyValue::Int(s)) => s.parse::<f64>().unwrap_or(0.0),
        Some(PyValue::Float(f)) => *f,
        Some(PyValue::Bool(b)) => f64::from(u8::from(*b)),
        Some(PyValue::Str(s)) if !s.is_empty() => s.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// The answer where the user clicked (settings_dialog.CHECK_TEXTS).
fn manual_text(status: Status, version: Option<&str>) -> String {
    let v = version.unwrap_or("");
    match status {
        Status::Current => format!("Up to date · v{v}"),
        Status::Newer => format!("Version {v} is available"),
        Status::Unsigned => format!("Version {v}: signature not valid · not installed"),
        _ => "No answer from GitHub · try again later".into(),
    }
}

#[cfg(test)]
mod install_tests;

/// Where this app's own release pages are.
pub fn release_prefix() -> String {
    format!("https://github.com/{}/", agent_start_core::updater::REPO)
}

#[cfg(test)]
mod tests {
    use super::*;

    type Saved = Rc<RefCell<Vec<(String, PyValue)>>>;

    /// A schedule whose checks answer `answer` at once and whose saves are recorded (no network, no file).
    fn ctl(state: &str, available: bool, answer: Status) -> (UpdateCtl, Saved, Rc<RefCell<u32>>) {
        let saved: Saved = Rc::default();
        let calls = Rc::new(RefCell::new(0u32));
        let (s, c) = (saved.clone(), calls.clone());
        let checker: Checker = Box::new(move |tx, _| {
            *c.borrow_mut() += 1;
            let info = (answer == Status::Newer).then(|| UpdateInfo { version: "99.0.0".into(), ..Default::default() });
            tx.send((answer, info)).is_ok()
        });
        let state = agent_start_core::pyjson::loads(state).unwrap();
        let save: SaveState = Box::new(move |k, v| s.borrow_mut().push((k.into(), v)));
        let u = UpdateCtl::with(&state, available, save, checker, install_tests::inert_host());
        (u, saved, calls)
    }

    #[test]
    fn a_new_version_found_by_the_daily_check_gets_one_toast() {
        let shown: Rc<RefCell<Vec<String>>> = Rc::default();
        let sh = shown.clone();
        let checker: Checker = Box::new(|tx, _| {
            tx.send((Status::Newer, Some(UpdateInfo { version: "99.0.0".into(), ..Default::default() }))).is_ok()
        });
        let mut host = install_tests::inert_host();
        host.toast = Box::new(move |_, msg| sh.borrow_mut().push(msg.to_string()));
        let state = agent_start_core::pyjson::loads("{}").unwrap();
        let mut u = UpdateCtl::with(&state, true, Box::new(|_, _| {}), checker, host);
        u.tick(true);
        u.tick(true);
        assert_eq!(shown.borrow().len(), 1, "{:?}", shown.borrow());
        assert!(shown.borrow()[0].starts_with("Version 99.0.0 is available."));
        // a check asked for in Settings shows its answer there: no toast
        u.check_now();
        u.tick(true);
        assert_eq!(shown.borrow().len(), 1);
    }

    #[test]
    fn the_daily_check_runs_once_and_its_time_is_saved() {
        let (mut u, saved, calls) = ctl("{}", true, Status::Current);
        assert!(u.daily());
        u.tick(true); // due (never checked): starts
        u.tick(true); // takes the answer
        assert_eq!(*calls.borrow(), 1);
        assert!(saved.borrow().iter().any(|(k, _)| k == "update_checked_at"));
        u.tick(true);
        assert_eq!(*calls.borrow(), 1, "not again within the day");
    }

    #[test]
    fn a_recent_check_time_and_the_switch_off_are_honoured() {
        let now = epoch();
        let (mut u, _, calls) = ctl(&format!(r#"{{"update_checked_at": {now}}}"#), true, Status::Current);
        u.tick(true);
        assert_eq!(*calls.borrow(), 0, "checked a minute ago (state.json): no check");
        let (mut off, saved, calls) = ctl(r#"{"update_check": false}"#, true, Status::Current);
        assert!(!off.daily());
        off.tick(true);
        assert_eq!(*calls.borrow(), 0, "switch off: no daily check");
        off.set_daily(true);
        assert_eq!(*calls.borrow(), 1, "switched on: looks at once");
        assert_eq!(saved.borrow()[0], ("update_check".to_string(), PyValue::Bool(true)));
    }

    /// An UpdateCtl on `state` whose saves and clean-up calls are recorded.
    fn started(state: &str, available: bool) -> (UpdateCtl, Saved, Rc<RefCell<Vec<String>>>) {
        let saved: Saved = Rc::default();
        let cleaned: Rc<RefCell<Vec<String>>> = Rc::default();
        let (s, c) = (saved.clone(), cleaned.clone());
        let save: SaveState = Box::new(move |k, v| s.borrow_mut().push((k.into(), v)));
        let mut host = install_tests::inert_host();
        host.cleanup = Box::new(move |v| c.borrow_mut().push(v));
        let state = agent_start_core::pyjson::loads(state).unwrap();
        let u = UpdateCtl::with(&state, available, save, Box::new(|_, _| false), host);
        (u, saved, cleaned)
    }

    fn pending(version: &str, at: &str) -> String {
        let entry = format!(r#"{{"version": {version}, "from": "1.0.0", "at": {at}, "log": "x"}}"#);
        format!(r#"{{"update_check": false, "update_pending": {entry}}}"#)
    }

    fn cleared(saved: &Saved) -> bool {
        saved.borrow().iter().filter(|(k, _)| k == "update_pending").collect::<Vec<_>>()
            == [&("update_pending".to_string(), PyValue::Null)]
    }

    #[test]
    fn the_next_start_reports_the_update_once_and_clears_it() {
        let now = epoch();
        let (mut u, saved, _) = started(&pending(&format!("\"{VERSION}\""), &now.to_string()), true);
        u.tick(true);
        assert_eq!(u.take_start_note(), Some(format!("Updated to {VERSION}")));
        assert!(cleared(&saved));
        u.tick(true);
        assert_eq!(u.take_start_note(), None, "once");
        assert!(cleared(&saved), "cleared once");

        let (mut u, saved, _) = started(&pending(r#""99.0.0""#, &now.to_string()), true);
        u.tick(true);
        assert_eq!(u.take_start_note().as_deref(),
                   Some("Update to 99.0.0 did not install · Details: updates\\install.log"));
        assert!(cleared(&saved));

        let week_ago = now - 8.0 * 86400.0;
        let (mut u, saved, _) = started(&pending(r#""99.0.0""#, &week_ago.to_string()), true);
        u.tick(true);
        assert_eq!(u.take_start_note(), None, "older than a week: cleared silently");
        assert!(cleared(&saved));
        for bad in [r#""abc""#, r#"{"x": 1}"#, "[1]", "null"] {
            let (mut u, saved, _) = started(&pending(r#""99.0.0""#, bad), true);
            u.tick(true);
            assert_eq!(u.take_start_note(), None, "a damaged 'at' ({bad}): cleared silently");
            assert!(cleared(&saved), "{bad}");
        }
        let (mut u, saved, _) = started(&pending(r#""99.0.0""#, &format!("\"{now}\"")), true);
        u.tick(true);
        assert!(u.take_start_note().is_some(), "'at' as text that is a number counts (float(value))");
        assert!(cleared(&saved));

        for nothing in [r#"{"update_check": false}"#, r#"{"update_check": false, "update_pending": null}"#,
                        r#"{"update_check": false, "update_pending": "x"}"#] {
            let (mut u, saved, _) = started(nothing, true);
            u.tick(true);
            assert_eq!(u.take_start_note(), None, "{nothing}");
            assert!(!saved.borrow().iter().any(|(k, _)| k == "update_pending"), "nothing to clear: {nothing}");
        }
    }

    #[test]
    fn old_installers_are_cleaned_once_only_by_an_installed_build_with_the_daily_check_on() {
        let (mut u, _, cleaned) = started("{}", true);
        u.tick(true);
        u.tick(true);
        assert_eq!(*cleaned.borrow(), [VERSION.to_string()], "once, for this version");
        let (mut u, _, cleaned) = started("{}", false);
        u.tick(true);
        assert!(cleaned.borrow().is_empty(), "a workspace build never touches the updates folder");
        let (mut u, _, cleaned) = started(r#"{"update_check": false}"#, true);
        u.tick(true);
        assert!(cleaned.borrow().is_empty(), "daily check off: no clean-up (update_controller.first_tick)");
    }

    #[test]
    fn a_new_check_result_clears_an_old_failure_or_wait_line() {
        let (mut u, _, _) = ctl(r#"{"update_check": false}"#, true, Status::Newer);
        u.check_now();
        u.tick(true);
        assert_eq!(u.line(), "Update available · v99.0.0");
        u.install(true, "Strata"); // the engine starts: the update waits
        assert_eq!(u.line(), "Update waits until Strata has started or stopped");
        u.check_now();
        u.tick(true);
        assert_eq!(u.line(), "Update available · v99.0.0", "the new answer replaces the wait line");
        u.install_text = "Update failed · sha256 mismatch".into();
        u.check_now();
        u.tick(true);
        assert_eq!(u.line(), "Update available · v99.0.0", "... and an old failure line");
    }

    #[test]
    fn check_now_shows_its_answer() {
        let (mut u, _, calls) = ctl(r#"{"update_check": false}"#, true, Status::Newer);
        u.check_now();
        assert_eq!(u.manual_text, "Checking…");
        u.tick(true);
        assert_eq!(*calls.borrow(), 1);
        assert_eq!(u.manual_text, "Version 99.0.0 is available");
        let (mut src, _, calls) = ctl("{}", false, Status::Current);
        src.check_now();
        src.tick(true);
        assert_eq!(*calls.borrow(), 0, "from the workspace: never");
        assert_eq!(src.manual_text, "Only the installed app checks for updates");
    }
}
