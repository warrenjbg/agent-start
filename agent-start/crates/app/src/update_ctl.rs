//! The window's side of the update check: runs core::update_controller's schedule on the UI thread, the check itself
//! (system::updater::check) on a worker thread, and hands the window its update line. Only an installed build checks
//! (Inno Setup's uninstaller next to the exe); a build run from the workspace never contacts GitHub.
//! Not wired yet: the confirm / download / install path, the toast, and remembering the check time in state.json
//! (kept in memory here), so a restart checks again.

use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use agent_start_core::update_controller::Schedule;
use agent_start_core::updater::{Policy, Status, UpdateInfo};

type CheckResult = (Status, Option<UpdateInfo>);

pub struct UpdateCtl {
    sched: Schedule,
    tx: Sender<CheckResult>,
    rx: Receiver<CheckResult>,
    t0: Instant,
}

/// An installed build: Inno Setup put its uninstaller next to the exe. Debug builds never count.
fn installed() -> bool {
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

impl UpdateCtl {
    pub fn new() -> UpdateCtl {
        let (tx, rx) = mpsc::channel();
        UpdateCtl { sched: Schedule::new(env!("AGENT_START_VERSION"), installed(), true, None), tx, rx, t0: Instant::now() }
    }

    /// Called from the window's once-a-second refresh: takes a finished check's result, starts a due one, and
    /// returns the update line ("" for none).
    pub fn tick(&mut self) -> String {
        let mono = self.t0.elapsed().as_secs_f64();
        while let Ok((status, info)) = self.rx.try_recv() {
            let _ = self.sched.on_checked(status, info, mono, epoch(), false);
        }
        if self.sched.maybe_check(mono, epoch()) {
            let (tx, version) = (self.tx.clone(), self.sched.version.clone());
            let started = std::thread::Builder::new().name("update-check".into()).spawn(move || {
                let _ = tx.send(agent_start_system::updater::check(&Policy::app(), &version, 8.0));
            });
            if started.is_err() {
                let _ = self.sched.on_checked(Status::Error, None, mono, epoch(), false);
            }
        }
        self.sched.note().unwrap_or_default()
    }
}
