//! The window's side of the update check: runs core::update_controller's schedule on the UI thread, the check itself
//! (system::updater::check) on a worker thread, and hands the window its update line. Only an installed build checks
//! (Inno Setup's uninstaller next to the exe); a build run from the workspace never contacts GitHub.
//! The "Check for updates daily" switch and the last check time are state.json's "update_check" and
//! "update_checked_at" (the Python app's keys), so a restart does not check again before the day is over.
//! Settings > About's "Check for updates" asks at once and shows the answer there.
//! Not wired yet: the confirm / download / install path and the toast.

use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use agent_start_core::pyjson::PyValue;
use agent_start_core::update_controller::{CheckNow, Schedule};
use agent_start_core::updater::{Policy, Status, UpdateInfo};

type CheckResult = (Status, Option<UpdateInfo>);

/// Where the schedule's changes are remembered (state.json; a recorder in the tests).
pub type SaveState = Box<dyn Fn(&str, PyValue)>;
/// The check itself (GitHub, on a worker thread; a recorder in the tests).
pub type Checker = Box<dyn Fn(Sender<CheckResult>, String) -> bool>;

pub struct UpdateCtl {
    sched: Schedule,
    tx: Sender<CheckResult>,
    rx: Receiver<CheckResult>,
    t0: Instant,
    save: SaveState,
    checker: Checker,
    /// Settings' "Check for updates" answer, shown where the user clicked
    pub manual_text: String,
}

/// An installed build: Inno Setup put its uninstaller next to the exe. Debug builds never count.
pub fn installed() -> bool {
    if cfg!(debug_assertions) {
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
    pub fn new() -> UpdateCtl {
        let path = agent_start_system::engine_sys::data_dir().join("state.json");
        let state = agent_start_core::config_store::load_state(&path);
        let save: SaveState = Box::new(move |k, v| {
            let _ = agent_start_core::config_store::save_state(&path, &[(k, v)]);
        });
        Self::with(&state, installed(), save, Box::new(github_check))
    }

    pub fn with(state: &PyValue, available: bool, save: SaveState, checker: Checker) -> UpdateCtl {
        let daily = state.get("update_check") != Some(&PyValue::Bool(false));
        let checked_at = match state.get("update_checked_at") {
            Some(PyValue::Int(s)) => s.parse::<f64>().ok(),
            Some(PyValue::Float(f)) => Some(*f),
            _ => None,
        };
        let (tx, rx) = mpsc::channel();
        UpdateCtl {
            sched: Schedule::new(VERSION, available, daily, checked_at),
            tx,
            rx,
            t0: Instant::now(),
            save,
            checker,
            manual_text: String::new(),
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

    /// Called from the window's once-a-second refresh: takes a finished check's result, starts a due one, and
    /// returns the update line ("" for none).
    pub fn tick(&mut self) -> String {
        let mono = self.mono();
        while let Ok((status, info)) = self.rx.try_recv() {
            let out = self.sched.on_checked(status, info, mono, epoch(), true);
            if let Some(at) = out.save_checked_at {
                (self.save)("update_checked_at", PyValue::Float(at));
            }
            if let Some((status, version)) = out.manual_result {
                self.manual_text = manual_text(status, version.as_deref());
            }
        }
        if self.sched.maybe_check(mono, epoch()) {
            self.start();
        }
        self.sched.note().unwrap_or_default()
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
        let mono = self.mono();
        if self.sched.set_daily(on, mono, epoch()) {
            self.start();
        }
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
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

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
        let u = UpdateCtl::with(&state, available, Box::new(move |k, v| s.borrow_mut().push((k.into(), v))), checker);
        (u, saved, calls)
    }

    #[test]
    fn the_daily_check_runs_once_and_its_time_is_saved() {
        let (mut u, saved, calls) = ctl("{}", true, Status::Current);
        assert!(u.daily());
        u.tick(); // due (never checked): starts
        u.tick(); // takes the answer
        assert_eq!(*calls.borrow(), 1);
        assert!(saved.borrow().iter().any(|(k, _)| k == "update_checked_at"));
        u.tick();
        assert_eq!(*calls.borrow(), 1, "not again within the day");
    }

    #[test]
    fn a_recent_check_time_and_the_switch_off_are_honoured() {
        let now = epoch();
        let (mut u, _, calls) = ctl(&format!(r#"{{"update_checked_at": {now}}}"#), true, Status::Current);
        u.tick();
        assert_eq!(*calls.borrow(), 0, "checked a minute ago (state.json): no check");
        let (mut off, saved, calls) = ctl(r#"{"update_check": false}"#, true, Status::Current);
        assert!(!off.daily());
        off.tick();
        assert_eq!(*calls.borrow(), 0, "switch off: no daily check");
        off.set_daily(true);
        assert_eq!(*calls.borrow(), 1, "switched on: looks at once");
        assert_eq!(saved.borrow()[0], ("update_check".to_string(), PyValue::Bool(true)));
    }

    #[test]
    fn check_now_shows_its_answer() {
        let (mut u, _, calls) = ctl(r#"{"update_check": false}"#, true, Status::Newer);
        u.check_now();
        assert_eq!(u.manual_text, "Checking…");
        u.tick();
        assert_eq!(*calls.borrow(), 1);
        assert_eq!(u.manual_text, "Version 99.0.0 is available");
        let (mut src, _, calls) = ctl("{}", false, Status::Current);
        src.check_now();
        src.tick();
        assert_eq!(*calls.borrow(), 0, "from the workspace: never");
        assert_eq!(src.manual_text, "Only the installed app checks for updates");
    }
}
